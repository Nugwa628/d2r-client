//! Per-frame overlays of the mod layer in the window: retained HUD layers and floats, open mod panels, and the opt-in
//! controls of the client feature packages (vendor reroll button, belt refill indicator, developer menu entry).
//!
//! The window wiring owns one [`ModOverlays`], calls [`ModOverlays::draw`] once per frame after the panels it laid out
//! (the open panel rectangles go in as [`PanelRects`]) and routes keys and early pointer checks through
//! [`ModOverlays::input`]. Panel pointer input is immediate mode like every other panel: it is processed inside `draw`,
//! which reports whether the overlays took the pointer (it also sets `Ui::consumed`). `D2R_CLIENT_MOD_HUD=0` turns the
//! whole layer off: `draw` and `input` return at once and nothing is synced, drawn or dispatched.
#![allow(dead_code)] // called by the window wiring lane

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use d2_mod::ui_abi::{Anchor, PanelEvent, PanelNode};
use d2_mod::HookRegistry;
use d2r_ui::assets::Face;
use d2r_ui::draw::Rect;
use d2r_ui::mod_hud::AnchorRects;
use d2r_ui::mod_panel::{ModPanelState, CHUNK_ROWS, MAX_CHUNKS};
use d2r_ui::search_list::Key;
use d2r_ui::text::{HAlign, Style, VAlign};
use d2r_ui::ui::{id, Input, Resp, Ui};

use crate::mods::belt_refill::BeltRefillPlugin;
use crate::mods::dev_menu::DevMenu;
use crate::mods::vendor_refresh::VendorRefreshHandle;
use crate::ui::mod_hud_bridge::{global_host, HudFrame, HudHost};
use crate::ui::mod_panel_bridge::PanelHost;

/// Environment switch of the whole overlay layer; `0` turns it off.
pub(super) const KILL_SWITCH_ENV: &str = "D2R_CLIENT_MOD_HUD";

/// Whether the layer runs for the raw value of [`KILL_SWITCH_ENV`] (`None` while unset).
pub(super) fn enabled_by(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

// Geometry in layout units (times `Ui::scale`).
const BUTTON_W: f32 = 190.;
const BUTTON_H: f32 = 52.;
const DEV_BUTTON_W: f32 = 110.;
const GAP: f32 = 12.;
/// The vendor grid's left edge (91 layout units) as a share of the panel's width (1162 units).
const VENDOR_GRID_LEFT: f32 = 91. / 1162.;
const SCREEN_MARGIN: f32 = 24.;
const INDICATOR_W: f32 = 240.;
const INDICATOR_H: f32 = 36.;
const BUTTON_PT: f32 = 24.;
const INDICATOR_PT: f32 = 20.;
const EDGE: f32 = 2.;

const FACE: Face = Face::BlizzardGlobal;
const TEXT: [f32; 4] = [0.90, 0.90, 0.90, 1.];
const TEXT_DISABLED: [f32; 4] = [0.55, 0.55, 0.55, 1.];
const INDICATOR_TEXT: [f32; 4] = [0.50, 0.85, 0.50, 0.85];
const SHADOW: ([f32; 4], [f32; 2]) = ([0., 0., 0., 200. / 255.], [3., 3.]);
const BUTTON_FILL: [f32; 4] = [0.07, 0.07, 0.07, 0.85];
const BUTTON_HOVER: [f32; 4] = [0.18, 0.16, 0.12, 0.92];
const BUTTON_PRESSED: [f32; 4] = [0.30, 0.25, 0.14, 0.95];
const BUTTON_OFF: [f32; 4] = [0.05, 0.05, 0.05, 0.7];
const BUTTON_EDGE: [f32; 4] = [0.45, 0.38, 0.22, 1.];

/// The rectangles (output pixels) of the panels the window has open this frame; `None` while a panel is closed.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct PanelRects {
    pub automap_info: Option<Rect>,
    pub inventory: Option<Rect>,
    pub stash: Option<Rect>,
    pub vendor: Option<Rect>,
    pub character: Option<Rect>,
    pub belt: Option<Rect>,
}

impl PanelRects {
    /// The anchors HUD layers resolve against: the whole `screen` and the open panels.
    pub fn anchors(&self, screen: Rect) -> AnchorRects {
        [
            (Anchor::AutomapInfo, self.automap_info),
            (Anchor::Inventory, self.inventory),
            (Anchor::Stash, self.stash),
            (Anchor::Vendor, self.vendor),
            (Anchor::Character, self.character),
            (Anchor::Belt, self.belt),
        ]
        .into_iter()
        .fold(AnchorRects::new(screen), |anchors, (anchor, rect)| match rect {
            Some(rect) => anchors.with_panel(anchor, rect),
            None => anchors,
        })
    }
}

/// What the window knows about this frame.
pub(super) struct OverlayFrame<'a> {
    pub panels: PanelRects,
    /// The vendor whose store is open (unit id); `None` while no store is open.
    pub vendor_npc: Option<u32>,
    pub area_id: u32,
    pub now: Instant,
    /// Maps a float's world anchor (server subtile) to output pixels.
    pub project: &'a dyn Fn(f32, f32) -> Option<[f32; 2]>,
    pub reproject_units: bool,
    pub hovered_unit_id: Option<u32>,
    pub modal_open: bool,
}

/// One input event for [`ModOverlays::input`].
pub(super) enum OverlayInput<'a> {
    /// A key press: open panels see it first.
    Key(&'a Key),
    /// Whether the pointer is over something the overlays drew last frame (a panel window or a button).
    Pointer([f32; 2]),
}

struct PanelSlot {
    state: ModPanelState,
    /// Host revision the state was last synced to; `None` before the first sync.
    synced: Option<u64>,
}

/// The mod overlays of the window; see the module note.
pub(super) struct ModOverlays {
    enabled: bool,
    hooks: Arc<HookRegistry>,
    panels: PanelHost,
    hud: &'static HudHost,
    started: Instant,
    frame_index: u64,
    slots: BTreeMap<String, PanelSlot>,
    vendor: Option<VendorRefreshHandle>,
    belt: Option<BeltRefillPlugin>,
    dev_menu: Option<DevMenu>,
    vendor_has_native_refresh: bool,
    /// Rectangles that took the pointer in the last drawn frame.
    hits: Vec<Rect>,
}

impl ModOverlays {
    /// Overlays over the process-wide hook registry and HUD host; reads [`KILL_SWITCH_ENV`].
    pub fn new(panels: PanelHost) -> Self {
        Self::with_hosts(Arc::clone(d2_mod::global_hooks()), panels, global_host())
    }

    /// Overlays over explicit hosts; reads [`KILL_SWITCH_ENV`].
    pub fn with_hosts(hooks: Arc<HookRegistry>, panels: PanelHost, hud: &'static HudHost) -> Self {
        Self {
            enabled: enabled_by(std::env::var(KILL_SWITCH_ENV).ok().as_deref()),
            hooks,
            panels,
            hud,
            started: Instant::now(),
            frame_index: 0,
            slots: BTreeMap::new(),
            vendor: None,
            belt: None,
            dev_menu: None,
            vendor_has_native_refresh: false,
            hits: Vec::new(),
        }
    }

    /// Overrides the environment switch.
    pub fn with_enabled(mut self, enabled: bool) -> Self {
        self.set_enabled(enabled);
        self
    }

    pub fn is_enabled(&self) -> bool {
        self.enabled
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.slots.clear();
            self.hits.clear();
        }
    }

    /// The `vendor-refresh` handle while that package is active; `None` hides the reroll button.
    pub fn set_vendor_refresh(&mut self, handle: Option<VendorRefreshHandle>) {
        self.vendor = handle;
    }

    /// The `belt-refill` plugin handle while that package is active; `None` hides the indicator.
    pub fn set_belt_refill(&mut self, plugin: Option<BeltRefillPlugin>) {
        self.belt = plugin;
    }

    /// The `dev-menu` handle while that package is active; the entry still needs a host seat.
    pub fn set_dev_menu(&mut self, menu: Option<DevMenu>) {
        self.dev_menu = menu;
    }

    /// Suppresses the overlay reroll button while the vendor panel provides a native footer refresh button.
    pub fn set_vendor_has_native_refresh(&mut self, active: bool) {
        self.vendor_has_native_refresh = active;
    }

    /// Whether a focused panel text box owns the keyboard, so game hotkeys must stay quiet.
    pub fn captures_keyboard(&self) -> bool {
        self.enabled && self.slots.values().any(|s| s.state.captures_keyboard())
    }

    /// Whether the developer menu entry is on screen: the package is active and this seat owns the session.
    fn dev_entry_visible(&self) -> bool {
        self.dev_menu.as_ref().is_some_and(DevMenu::is_available)
    }

    /// Routes one input event; whether the overlays took it. Keys go to the open panels first.
    pub fn input(&mut self, input: OverlayInput<'_>) -> bool {
        if !self.enabled {
            return false;
        }
        match input {
            OverlayInput::Pointer(p) => self.hits.iter().any(|r| r.contains(p)),
            OverlayInput::Key(key) => self.route_key(key),
        }
    }

    fn route_key(&mut self, key: &Key) -> bool {
        let focused = self.slots.iter().find(|(_, s)| s.state.captures_keyboard()).map(|(id, _)| id.clone());
        let target = focused.or_else(|| self.slots.iter().rev().find(|(_, s)| s.state.is_open()).map(|(id, _)| id.clone()));
        let Some(slot) = target.and_then(|id| self.slots.get_mut(&id)) else { return false };
        let taken = slot.state.key(key);
        let events = slot.state.take_events();
        self.dispatch(events);
        taken
    }

    fn dispatch(&self, events: Vec<PanelEvent>) {
        for event in events {
            self.panels.dispatch_event(&self.hooks, event);
        }
    }

    /// Draws one frame of the overlays and takes their pointer input; whether the pointer was taken.
    pub fn draw(&mut self, ui: &mut Ui<'_>, frame: &OverlayFrame<'_>) -> bool {
        self.draw_hud_layer(ui, frame);
        self.draw_controls(ui, frame)
    }

    /// Draws the HUD layers and world-projected floats (drawn before open game panels).
    pub fn draw_hud_layer(&mut self, ui: &mut Ui<'_>, frame: &OverlayFrame<'_>) {
        if !self.enabled {
            return;
        }
        let screen = ui.viewport();
        let anchors = frame.panels.anchors(screen);
        self.draw_hud(ui, frame, &anchors);
    }

    /// Draws open mod panels and overlay controls over the game panels; returns whether the pointer was taken.
    pub fn draw_controls(&mut self, ui: &mut Ui<'_>, frame: &OverlayFrame<'_>) -> bool {
        if !self.enabled {
            return false;
        }
        self.hits.clear();
        let screen = ui.viewport();
        let anchors = frame.panels.anchors(screen);
        self.sync_panels();
        let over_panel = self.draw_panels(ui);
        let panel_hit_end = self.hits.len();
        let mut taken = over_panel;
        ui.with_pointer_blocked(over_panel, |ui| {
            taken |= self.draw_vendor_button(ui, frame, &anchors);
            self.draw_belt_indicator(ui, &anchors);
            taken |= self.draw_dev_entry(ui, frame, screen, panel_hit_end);
        });
        taken
    }

    fn draw_hud(&mut self, ui: &mut Ui<'_>, frame: &OverlayFrame<'_>, anchors: &AnchorRects) {
        if frame.reproject_units && self.hud.has_active_work() {
            self.hud.sync_frame_units(frame.project, frame.hovered_unit_id);
        }
        let now_ms = u64::try_from(frame.now.saturating_duration_since(self.started).as_millis()).unwrap_or(u64::MAX);
        self.frame_index += 1;
        let hud_frame = HudFrame { frame_index: self.frame_index, screen_w: ui.w as u32, screen_h: ui.h as u32, area_id: frame.area_id };
        self.hud.tick(now_ms, Duration::from_secs_f32(ui.input.dt.max(0.)), hud_frame);
        if self.hud.has_active_work() {
            let ratio = hd_ratio(ui);
            let clip_classic = ui.mode.is_classic();
            if clip_classic {
                ui.push_clip(ui.viewport());
            }
            ui.scaled(ratio, |ui| {
                self.hud.draw_projected(ui, anchors, frame.project, frame.hovered_unit_id, frame.reproject_units, now_ms);
            });
            if clip_classic {
                ui.pop_clip();
            }
        }
    }

    /// Mirrors the host's open panels into retained states: new ones appear, closed ones go, changed ones reload tree and rows.
    fn sync_panels(&mut self) {
        let open = self.panels.all_open_panels();
        self.slots.retain(|id, _| open.binary_search(id).is_ok());
        for id in open {
            let slot = self.slots.entry(id.clone()).or_insert_with(|| {
                let mut state = ModPanelState::new(id.clone());
                state.open();
                PanelSlot { state, synced: None }
            });
            self.panels.with_panel(&id, |view| {
                if slot.synced == Some(view.revision()) {
                    return;
                }
                if let Some(tree) = view.tree() {
                    if slot.state.tree() != Some(tree) {
                        slot.state.set_tree(tree.clone());
                    }
                    let mut lists = Vec::new();
                    list_ids(tree, &mut lists);
                    for list in lists {
                        let first = slot.state.list(list).map_or(0, |l| l.first_visible());
                        let reach = CHUNK_ROWS * (MAX_CHUNKS as u32 / 2);
                        let range = first.saturating_sub(reach)..first.saturating_add(reach);
                        let rows = view.rows(list, range).cloned().collect();
                        slot.state.set_rows(list, rows);
                    }
                }
                slot.synced = Some(view.revision());
            });
        }
    }

    /// Draws the open panels back to front (sorted by id) and forwards their events; whether one took the pointer.
    fn draw_panels(&mut self, ui: &mut Ui<'_>) -> bool {
        let mut taken = false;
        let mut events = Vec::new();
        for slot in self.slots.values_mut() {
            let drawn = slot.state.draw(ui);
            taken |= drawn.consumed;
            self.hits.extend(drawn.window);
            events.extend(slot.state.take_events());
        }
        self.dispatch(events);
        taken
    }

    fn draw_vendor_button(&mut self, ui: &mut Ui<'_>, frame: &OverlayFrame<'_>, anchors: &AnchorRects) -> bool {
        if self.vendor_has_native_refresh {
            return false;
        }
        let (Some(handle), Some(vendor), Some(npc)) = (&self.vendor, anchors.vendor, frame.vendor_npc) else { return false };
        let rect = vendor_button_rect(vendor, anchors.screen, ui.scale * hd_ratio(ui));
        let remaining = handle.cooldown_remaining_at(frame.now);
        let ready = handle.can_reroll_at(frame.now);
        let label = if remaining.is_zero() { "Reroll".to_owned() } else { format!("Reroll {:.1}s", remaining.as_secs_f32()) };
        // A disabled button still swallows the click, so it never reaches the world behind it.
        let resp = ui.interact(id(&["mod-overlay", "vendor-reroll"]), rect, true);
        paint_button(ui, rect, &label, resp, ready);
        if resp.clicked && ready {
            let _ = handle.request_reroll_at(npc, frame.now);
        }
        self.hits.push(rect);
        swallowed(resp, ui.input)
    }

    fn draw_belt_indicator(&mut self, ui: &mut Ui<'_>, anchors: &AnchorRects) {
        let Some(belt) = anchors.belt else { return };
        if !self.belt.as_ref().is_some_and(BeltRefillPlugin::enabled) {
            return;
        }
        let ratio = hd_ratio(ui);
        let rect = belt_indicator_rect(belt, anchors.screen, ui.scale * ratio);
        let shadow = (SHADOW.0, [SHADOW.1[0] * ratio, SHADOW.1[1] * ratio]);
        let style = Style { shadow: Some(shadow), ..Style::new(FACE, INDICATOR_PT * ratio, INDICATOR_TEXT).align(HAlign::Left, VAlign::Center) };
        ui.text("Auto-Refill", &style, rect);
    }

    fn draw_dev_entry(&mut self, ui: &mut Ui<'_>, frame: &OverlayFrame<'_>, screen: Rect, panel_hit_end: usize) -> bool {
        if !self.dev_entry_visible() || frame.modal_open {
            return false;
        }
        let Some(menu) = &self.dev_menu else { return false };
        let rect = dev_button_rect(screen, ui.scale * hd_ratio(ui));
        let panel_blocks_dev = self.slots.keys().any(|id| id != crate::mods::dev_menu::PANEL_ID)
            || self.hits[..panel_hit_end].iter().any(|&w| rects_overlap(w, rect) || w.h >= screen.h * 0.75);
        if panel_blocks_dev {
            return false;
        }
        let resp = ui.interact(id(&["mod-overlay", "dev-menu"]), rect, true);
        paint_button(ui, rect, "Dev", resp, true);
        if resp.clicked {
            let _ = menu.toggle();
        }
        self.hits.push(rect);
        swallowed(resp, ui.input)
    }
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y
}

fn list_ids<'a>(node: &'a PanelNode, out: &mut Vec<&'a str>) {
    match node {
        PanelNode::List { id, .. } => out.push(id),
        PanelNode::Window { children, .. } | PanelNode::Row { children, .. } => children.iter().for_each(|c| list_ids(c, out)),
        _ => {}
    }
}

/// Whether `resp` took this frame's pointer.
fn swallowed(resp: Resp, input: &Input) -> bool {
    resp.clicked || resp.held || (resp.hovered && input.pressed)
}

/// `rect` moved so it lies inside `screen` (a rect larger than the screen keeps its top-left corner).
fn clamp_into(rect: Rect, screen: Rect) -> Rect {
    let x = rect.x.min(screen.right() - rect.w).max(screen.x);
    let y = rect.y.min(screen.bottom() - rect.h).max(screen.y);
    Rect::new(x, y, rect.w, rect.h)
}

/// The vendor reroll button: in the frame's footer, flush above its bottom edge and aligned with the grid's left edge.
pub(super) fn vendor_button_rect(vendor: Rect, screen: Rect, k: f32) -> Rect {
    let x = vendor.x + vendor.w * VENDOR_GRID_LEFT;
    clamp_into(Rect::new(x, vendor.bottom() - (BUTTON_H + GAP) * k, BUTTON_W * k, BUTTON_H * k), screen)
}

/// The belt refill indicator: a text line right above the belt's left edge.
pub(super) fn belt_indicator_rect(belt: Rect, screen: Rect, k: f32) -> Rect {
    let (w, h) = (INDICATOR_W * k, INDICATOR_H * k);
    clamp_into(Rect::new(belt.x, belt.y - h - GAP * k, w, h), screen)
}

/// The developer menu entry: the top-left corner of the screen.
pub(super) fn dev_button_rect(screen: Rect, k: f32) -> Rect {
    let m = SCREEN_MARGIN * k;
    Rect::new(screen.x + m, screen.y + m, DEV_BUTTON_W * k, BUTTON_H * k)
}

fn hd_ratio(ui: &Ui<'_>) -> f32 {
    ui.mode.layout_height() / d2r_ui::ui::LAYOUT_HEIGHT
}

fn paint_button(ui: &mut Ui<'_>, rect: Rect, label: &str, resp: Resp, enabled: bool) {
    let fill = match (enabled, resp) {
        (false, _) => BUTTON_OFF,
        (_, r) if r.held => BUTTON_PRESSED,
        (_, r) if r.hovered => BUTTON_HOVER,
        _ => BUTTON_FILL,
    };
    let ratio = hd_ratio(ui);
    let edge = (EDGE * ui.scale * ratio).round().max(1.);
    ui.fill(rect, fill);
    for b in [
        Rect::new(rect.x, rect.y, rect.w, edge),
        Rect::new(rect.x, rect.bottom() - edge, rect.w, edge),
        Rect::new(rect.x, rect.y, edge, rect.h),
        Rect::new(rect.right() - edge, rect.y, edge, rect.h),
    ] {
        ui.fill(b, BUTTON_EDGE);
    }
    let color = if enabled { TEXT } else { TEXT_DISABLED };
    ui.text(label, &Style::new(FACE, BUTTON_PT * ratio, color).align(HAlign::Center, VAlign::Center), rect);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    use d2_mod::net::builtin_wire::belt_refill::encode_status;
    use d2_mod::ui_abi::{AnchoredPos, HudCommand, PanelEventKind, PanelRow, SetPanelTree};
    use d2_mod::{LogLevel, ModContext, ModLogger, ModNetSender, ModNetTarget, ModPlugin, PluginId, SessionPolicy};
    use d2r_ui::assets::Assets;
    use d2r_ui::draw::DrawList;
    use d2r_ui::mod_panel::{PanelScale, PanelTheme, Placed};
    use d2r_ui::text::Fonts;
    use d2r_ui::ui::UiState;

    use crate::mods::dev_menu::PANEL_ID as DEV_PANEL;
    use crate::mods::{belt_refill, vendor_refresh};

    const W: u32 = 960;
    const H: u32 = 1080;
    const K: f32 = 0.5;
    const OWNER: &str = "tester";
    const PANEL: &str = "tester.panel";
    const CHANNEL: u16 = 7;
    const NPC: u32 = 77;
    /// The panel text size in panel units (the engine keeps its unit table private).
    const PANEL_TEXT_PT: f32 = 26.;

    /// A TrueType font with one square glyph per printable ASCII character, so the tests need no installed game files.
    fn box_font() -> Vec<u8> {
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

    #[derive(Default)]
    struct Recorder {
        sent: Mutex<Vec<Vec<u8>>>,
    }

    impl ModNetSender for Recorder {
        fn send_mod_message(&self, _target: ModNetTarget, _channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.sent.lock().unwrap().push(payload.to_vec());
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == vendor_refresh::MOD_ID).then_some(CHANNEL)
        }
    }

    struct Silent;

    impl ModLogger for Silent {
        fn log(&self, _plugin_id: &str, _level: LogLevel, _message: &str) {}
    }

    struct Rig {
        assets: Assets,
        fonts: Fonts,
        st: UiState,
        hooks: Arc<HookRegistry>,
        panels: PanelHost,
        hud: &'static HudHost,
        overlays: ModOverlays,
        t0: Instant,
    }

    impl Rig {
        fn new() -> Self {
            let assets = Assets::synthetic(Default::default(), vec![box_font()], HashMap::new());
            let fonts = Fonts::new(&assets).expect("synthetic font");
            let hooks = Arc::new(HookRegistry::new());
            let panels = PanelHost::new();
            let hud: &'static HudHost = Box::leak(Box::new(HudHost::new(Arc::clone(&hooks))));
            let overlays = ModOverlays::with_hosts(Arc::clone(&hooks), panels.clone(), hud).with_enabled(true);
            Self { assets, fonts, st: UiState::default(), hooks, panels, hud, overlays, t0: Instant::now() }
        }

        /// One frame at `t0 + at`; the drawn quads and whether the overlays took the pointer.
        fn frame_at(&mut self, input: &Input, rects: PanelRects, npc: Option<u32>, at: Duration) -> (DrawList, bool) {
            let mut ui = Ui::new(&self.assets, &mut self.fonts, input, &mut self.st, W, H);
            let project = |_: f32, _: f32| None;
            let frame = OverlayFrame { panels: rects, vendor_npc: npc, area_id: 1, now: self.t0 + at, project: &project, reproject_units: false, hovered_unit_id: None, modal_open: false };
            let taken = self.overlays.draw(&mut ui, &frame);
            assert_eq!(ui.consumed, taken, "Ui::consumed follows the overlays' verdict");
            (ui.finish().0, taken)
        }

        fn frame(&mut self, input: &Input, rects: PanelRects, npc: Option<u32>) -> (DrawList, bool) {
            self.frame_at(input, rects, npc, Duration::ZERO)
        }

        fn idle(&mut self) -> (DrawList, bool) {
            self.frame(&hover([0., 0.]), PanelRects::default(), None)
        }

        /// A press and a release at `p`, drawn as two frames; the verdict of the release frame.
        fn click_at(&mut self, p: [f32; 2], rects: PanelRects, npc: Option<u32>, at: Duration) -> bool {
            let press = Input { cursor: p, down: true, pressed: true, ..Input::default() };
            let release = Input { cursor: p, released: true, ..Input::default() };
            self.frame_at(&press, rects, npc, at);
            self.frame_at(&release, rects, npc, at).1
        }

        fn open_panel(&self, search: bool) {
            self.panels.open(OWNER, PANEL).unwrap();
            let root = PanelNode::Window {
                id: "w".into(),
                title: "Test".into(),
                w: 400.,
                h: 300.,
                children: vec![
                    PanelNode::List { id: "l".into(), virtual_count: 5, search, row_height: 16. },
                    PanelNode::Button { id: "b".into(), label: "Go".into(), enabled: true },
                ],
            };
            self.panels.set_tree(OWNER, SetPanelTree { panel_id: PANEL.into(), root }).unwrap();
            let rows = (0..5).map(|i| PanelRow { index: i, text: format!("row {i}"), sprite: None, rgba: 0 }).collect();
            self.panels.replace_list(OWNER, PANEL, "l", rows).unwrap();
        }

        /// The laid-out panel as the overlays draw it (same measure as `ModPanelState::draw`).
        fn layout(&mut self) -> d2r_ui::mod_panel::PanelLayout {
            let input = Input::default();
            let ui = Ui::new(&self.assets, &mut self.fonts, &input, &mut self.st, W, H);
            let k = PanelScale::Hd.px_per_unit(ui.h);
            let style = Style::new(PanelTheme::default().face, PANEL_TEXT_PT * k / ui.scale, [1.; 4]);
            let measure = |s: &str| ui.text_width(s, &style);
            self.overlays.slots[PANEL].state.layout([ui.w, ui.h], &measure).expect("tree set")
        }

        fn button_center(&mut self) -> [f32; 2] {
            let layout = self.layout();
            match layout.item("b") {
                Some(Placed::Button { rect, .. }) => [rect.x + rect.w * 0.5, rect.y + rect.h * 0.5],
                other => panic!("no button: {other:?}"),
            }
        }

        fn search_center(&mut self) -> [f32; 2] {
            let layout = self.layout();
            match layout.item("l") {
                Some(Placed::List { geom, .. }) => {
                    let r = geom.search.expect("search box");
                    [r.x + r.w * 0.5, r.y + r.h * 0.5]
                }
                other => panic!("no list: {other:?}"),
            }
        }

        fn events(&self) -> Vec<PanelEventKind> {
            self.panels.drain_events(OWNER).into_iter().map(|e| e.kind).collect()
        }
    }

    fn hover(p: [f32; 2]) -> Input {
        Input { cursor: p, ..Input::default() }
    }

    fn center(r: Rect) -> [f32; 2] {
        [r.x + r.w * 0.5, r.y + r.h * 0.5]
    }

    fn vendor_rect() -> Rect {
        Rect::new(40., 100., 400., 500.)
    }

    fn store_open() -> PanelRects {
        PanelRects { vendor: Some(vendor_rect()), ..PanelRects::default() }
    }

    fn secs(s: u64) -> Duration {
        Duration::from_secs(s)
    }

    fn sent(recorder: &Recorder) -> usize {
        recorder.sent.lock().unwrap().len()
    }

    fn attached_vendor(rig: &mut Rig) -> (VendorRefreshHandle, Arc<Recorder>) {
        let (_plugin, handle) = vendor_refresh::VendorRefreshPlugin::new();
        let recorder = Arc::new(Recorder::default());
        handle.attach_sender(recorder.clone());
        rig.overlays.set_vendor_refresh(Some(handle.clone()));
        (handle, recorder)
    }

    fn belt_plugin(enabled: bool) -> BeltRefillPlugin {
        let mut plugin = BeltRefillPlugin::new(None);
        let mut ctx = ModContext::new(PluginId::from(belt_refill::MOD_ID), Arc::new(HookRegistry::new()), None, Arc::new(Silent), None);
        plugin.on_net_message(&mut ctx, 0, 0, &encode_status(enabled)).unwrap();
        assert_eq!(plugin.enabled(), enabled);
        plugin
    }

    fn dev_menu_with(rig: &mut Rig, policy: SessionPolicy) -> DevMenu {
        let menu = DevMenu::new(rig.panels.clone());
        menu.set_session_policy(policy);
        rig.overlays.set_dev_menu(Some(menu.clone()));
        menu
    }

    #[test]
    fn anchors_follow_the_open_panels() {
        let screen = Rect::new(0., 0., 1920., 1080.);
        assert_eq!(PanelRects::default().anchors(screen), AnchorRects::new(screen));

        let (inv, stash, vendor) = (Rect::new(1.0, 2., 3., 4.), Rect::new(5., 6., 7., 8.), Rect::new(9., 10., 11., 12.));
        let rects = PanelRects { inventory: Some(inv), stash: Some(stash), vendor: Some(vendor), ..PanelRects::default() };
        let anchors = rects.anchors(screen);
        assert_eq!(anchors.inventory, Some(inv));
        assert_eq!(anchors.stash, Some(stash));
        assert_eq!(anchors.vendor, Some(vendor));
        assert_eq!((anchors.automap_info, anchors.character, anchors.belt), (None, None, None));
        assert_eq!(anchors.point(Anchor::Vendor), Some([9., 10.]));
        assert_eq!(anchors.point(Anchor::Belt), None);

        let all = PanelRects {
            automap_info: Some(Rect::new(1., 1., 1., 1.)),
            inventory: Some(inv),
            stash: Some(stash),
            vendor: Some(vendor),
            character: Some(Rect::new(2., 2., 2., 2.)),
            belt: Some(Rect::new(3., 3., 3., 3.)),
        };
        let anchors = all.anchors(screen);
        assert_eq!(anchors.screen, screen);
        assert_eq!(anchors.automap_info, all.automap_info);
        assert_eq!(anchors.character, all.character);
        assert_eq!(anchors.belt, all.belt);
    }

    #[test]
    fn hud_layers_resolve_against_the_open_panel_and_inactive_draws_nothing() {
        let mut rig = Rig::new();
        assert_eq!(rig.idle().0.quads.len(), 0, "no work, no quads");

        let layer = vec![HudCommand::Rect { pos: AnchoredPos::new(Anchor::Vendor, 0., 0.), w: 100., h: 100., fill: 0xFF0000FF, border: 0, border_width: 0. }];
        rig.hud.set_layer("p", "l", 0, layer).unwrap();
        assert_eq!(rig.frame(&hover([0., 0.]), PanelRects::default(), None).0.quads.len(), 0, "anchor panel closed");
        assert_eq!(rig.frame(&hover([0., 0.]), store_open(), None).0.quads.len(), 1, "anchor panel open");

        rig.hud.clear_layer("p", "l");
        assert_eq!(rig.frame(&hover([0., 0.]), store_open(), None).0.quads.len(), 0);
    }

    #[test]
    fn an_area_level_line_anchored_to_the_automap_info_block_draws_only_with_its_place() {
        let mut rig = Rig::new();
        let line = vec![HudCommand::Text { pos: AnchoredPos::new(Anchor::AutomapInfo, 0., 0.), text: "Area Level 3".into(), rgba: 0xFFFFFFFF, pt: 16., align: d2_mod::ui_abi::TextAlign::Right }];
        rig.hud.set_layer("qol", "qol.area_level", 0, line).unwrap();
        assert_eq!(rig.frame(&hover([0., 0.]), PanelRects::default(), None).0.quads.len(), 0, "without the info block's rect the line is skipped");
        let place = PanelRects { automap_info: Some(Rect::new(W as f32 - 50., 80., 0., 50.)), ..PanelRects::default() };
        assert!(rig.frame(&hover([0., 0.]), place, None).0.quads.len() >= 12, "the glyphs of the line are drawn");
    }

    #[test]
    fn kill_switch_parses_the_env_value() {
        assert!(enabled_by(None));
        assert!(enabled_by(Some("1")));
        assert!(enabled_by(Some("")));
        assert!(!enabled_by(Some("0")));
        assert!(!enabled_by(Some(" 0 ")));
        assert_eq!(KILL_SWITCH_ENV, "D2R_CLIENT_MOD_HUD");
    }

    #[test]
    fn kill_switch_off_draws_nothing_takes_nothing_and_dispatches_nothing() {
        let mut rig = Rig::new();
        rig.open_panel(true);
        let (_, recorder) = attached_vendor(&mut rig);
        rig.overlays.set_belt_refill(Some(belt_plugin(true)));
        dev_menu_with(&mut rig, SessionPolicy::SinglePlayer);
        rig.hud
            .set_layer("p", "l", 0, vec![HudCommand::Rect { pos: AnchoredPos::new(Anchor::TopLeft, 0., 0.), w: 50., h: 50., fill: 0xFFFFFFFF, border: 0, border_width: 0. }])
            .unwrap();
        let rects = PanelRects { belt: Some(Rect::new(300., 900., 200., 60.)), ..store_open() };
        let (on, _) = rig.frame(&hover([480., 540.]), rects, Some(NPC));
        assert!(!on.quads.is_empty());

        rig.overlays.set_enabled(false);
        assert!(!rig.overlays.is_enabled());
        let (off, taken) = rig.frame(&hover([480., 540.]), rects, Some(NPC));
        assert!(off.quads.is_empty());
        assert!(!taken);
        assert!(!rig.overlays.input(OverlayInput::Key(&Key::Escape)));
        assert!(!rig.overlays.input(OverlayInput::Pointer([480., 540.])));
        assert!(!rig.overlays.captures_keyboard());
        assert!(rig.panels.is_open(PANEL), "the host panel is left alone");
        assert!(rig.events().is_empty());
        assert_eq!(sent(&recorder), 0);
    }

    #[test]
    fn pointer_inside_a_panel_is_taken_and_outside_is_not() {
        let mut rig = Rig::new();
        rig.open_panel(false);
        assert!(rig.frame(&hover([480., 540.]), PanelRects::default(), None).1, "centre of the window");
        assert!(!rig.frame(&hover([2., 2.]), PanelRects::default(), None).1, "far corner");
        assert!(rig.overlays.input(OverlayInput::Pointer([480., 540.])));
        assert!(!rig.overlays.input(OverlayInput::Pointer([2., 2.])));
        let press = Input { cursor: [480., 540.], down: true, pressed: true, ..Input::default() };
        assert!(rig.frame(&press, PanelRects::default(), None).1);
    }

    #[test]
    fn panel_button_click_reaches_the_owner_and_closing_drops_the_state() {
        let mut rig = Rig::new();
        rig.open_panel(false);
        rig.idle();
        let at = rig.button_center();
        assert!(rig.click_at(at, PanelRects::default(), None, Duration::ZERO));
        assert_eq!(rig.events(), vec![PanelEventKind::ButtonClick { node_id: "b".into() }]);

        assert!(rig.overlays.input(OverlayInput::Key(&Key::Escape)), "Escape closes the topmost panel");
        assert_eq!(rig.events(), vec![PanelEventKind::Close]);
        assert!(!rig.panels.is_open(PANEL), "the owner's panel closed on the host");
        rig.idle();
        assert!(rig.overlays.slots.is_empty(), "the retained state followed");
        assert!(!rig.overlays.input(OverlayInput::Key(&Key::Escape)));
    }

    #[test]
    fn keyboard_belongs_to_the_focused_search_box() {
        let mut rig = Rig::new();
        rig.open_panel(true);
        rig.idle();
        assert!(!rig.overlays.captures_keyboard());
        assert!(!rig.overlays.input(OverlayInput::Key(&Key::Char('a'))), "no search focus, no typing");

        let at = rig.search_center();
        rig.click_at(at, PanelRects::default(), None, Duration::ZERO);
        assert!(rig.overlays.captures_keyboard());
        assert!(rig.overlays.input(OverlayInput::Key(&Key::Char('a'))));
        assert_eq!(rig.events(), vec![PanelEventKind::SearchChange { node_id: "l".into(), text: "a".into() }]);
        assert!(rig.panels.is_open(PANEL), "typing keeps the panel open");
    }

    #[test]
    fn panel_rows_follow_host_revisions() {
        let mut rig = Rig::new();
        rig.open_panel(false);
        rig.idle();
        let rows = |rig: &Rig| rig.overlays.slots[PANEL].state.rows("l").unwrap().len();
        assert_eq!(rows(&rig), 5);
        rig.panels.replace_list(OWNER, PANEL, "l", vec![PanelRow { index: 0, text: "only".into(), sprite: None, rgba: 0 }]).unwrap();
        rig.idle();
        assert_eq!(rows(&rig), 1, "a changed revision reloads the rows");
        assert!(rig.panels.close(OWNER, PANEL).unwrap());
        rig.idle();
        assert!(rig.overlays.slots.is_empty());
    }

    #[test]
    fn the_vendor_reroll_button_sits_inside_the_frame_footer_aligned_with_the_grid() {
        let screen = Rect::new(0., 0., 960., 1080.);
        let vendor = Rect::new(98., 100., 484., 628.);
        let button = vendor_button_rect(vendor, screen, K);
        assert!(vendor.contains([button.x, button.y]) && button.right() <= vendor.right() && button.bottom() <= vendor.bottom(), "{button:?} inside {vendor:?}");
        assert_eq!((button.w, button.h), (BUTTON_W * K, BUTTON_H * K));
        assert!((button.x - (vendor.x + 91. / 1162. * vendor.w)).abs() < 0.01, "left edge on the grid's left edge");
        assert!((vendor.bottom() - button.bottom() - GAP * K).abs() < 0.01, "flush above the bottom edge");
        let low = vendor_button_rect(Rect::new(98., 700., 484., 628.), screen, K);
        assert_eq!(low.bottom(), screen.bottom(), "a low panel pulls it up into the screen");
    }

    #[test]
    fn vendor_reroll_button_needs_an_open_store() {
        let mut rig = Rig::new();
        let (_, recorder) = attached_vendor(&mut rig);
        let at = center(vendor_button_rect(vendor_rect(), Rect::new(0., 0., 960., 1080.), K));

        let (quads, _) = rig.frame(&hover([0., 0.]), store_open(), Some(NPC));
        assert!(!quads.quads.is_empty(), "the button is drawn while a store is open");
        assert!(!rig.click_at([5., 5.], store_open(), Some(NPC), Duration::ZERO));
        assert_eq!(rig.frame(&hover([0., 0.]), PanelRects::default(), None).0.quads.len(), 0, "no store, no button");
        assert!(!rig.click_at(at, PanelRects::default(), None, Duration::ZERO), "store closed: the click is not taken");
        assert!(!rig.click_at(at, store_open(), None, Duration::ZERO), "no vendor unit: no button");
        assert_eq!(sent(&recorder), 0);

        assert!(rig.click_at(at, store_open(), Some(NPC), Duration::ZERO));
        assert_eq!(sent(&recorder), 1, "a click asks the server to reroll the open vendor");
    }

    #[test]
    fn vendor_reroll_respects_the_cooldown() {
        let mut rig = Rig::new();
        let (handle, recorder) = attached_vendor(&mut rig);
        let at = center(vendor_button_rect(vendor_rect(), Rect::new(0., 0., 960., 1080.), K));

        assert!(rig.click_at(at, store_open(), Some(NPC), Duration::ZERO));
        assert_eq!(sent(&recorder), 1);
        assert!(!handle.can_reroll_at(rig.t0 + Duration::from_millis(500)));

        assert!(rig.click_at(at, store_open(), Some(NPC), Duration::from_millis(500)), "the disabled button still swallows the click");
        assert_eq!(sent(&recorder), 1, "inside the cooldown nothing is sent");

        assert!(handle.cooldown_remaining_at(rig.t0 + secs(3)).is_zero());
        assert!(rig.click_at(at, store_open(), Some(NPC), secs(3)));
        assert_eq!(sent(&recorder), 2, "after the cooldown the next click goes out");
    }

    #[test]
    fn vendor_reroll_stays_hidden_without_the_package_and_idle_without_a_sender() {
        let mut rig = Rig::new();
        let at = center(vendor_button_rect(vendor_rect(), Rect::new(0., 0., 960., 1080.), K));
        assert!(rig.frame(&hover(at), store_open(), Some(NPC)).0.quads.is_empty(), "package inactive");
        assert!(!rig.click_at(at, store_open(), Some(NPC), Duration::ZERO));

        let (_plugin, handle) = vendor_refresh::VendorRefreshPlugin::new();
        rig.overlays.set_vendor_refresh(Some(handle));
        assert!(!rig.frame(&hover(at), store_open(), Some(NPC)).0.quads.is_empty(), "drawn, but disabled");
        assert!(rig.click_at(at, store_open(), Some(NPC), Duration::ZERO), "swallowed");
    }

    #[test]
    fn belt_indicator_shows_only_while_refill_is_enabled() {
        let mut rig = Rig::new();
        let rects = PanelRects { belt: Some(Rect::new(300., 900., 200., 60.)), ..PanelRects::default() };
        assert!(rig.frame(&hover([0., 0.]), rects, None).0.quads.is_empty(), "package inactive");

        rig.overlays.set_belt_refill(Some(belt_plugin(false)));
        assert!(rig.frame(&hover([0., 0.]), rects, None).0.quads.is_empty(), "refill off");

        rig.overlays.set_belt_refill(Some(belt_plugin(true)));
        assert!(!rig.frame(&hover([0., 0.]), rects, None).0.quads.is_empty(), "refill on");
        assert!(rig.frame(&hover([0., 0.]), PanelRects::default(), None).0.quads.is_empty(), "no belt rect to anchor to");
        assert!(!rig.frame(&hover([310., 870.]), rects, None).1, "the indicator never takes the pointer");

        let screen = Rect::new(0., 0., 960., 1080.);
        let tip = belt_indicator_rect(Rect::new(300., 900., 200., 60.), screen, K);
        assert!(tip.bottom() <= 900., "above the belt");
        let low = belt_indicator_rect(Rect::new(900., 10., 200., 60.), screen, K);
        assert!(low.x >= 0. && low.right() <= 960. && low.y >= 0., "kept on screen: {low:?}");
    }

    #[test]
    fn dev_menu_entry_needs_a_host_seat() {
        let mut rig = Rig::new();
        let at = center(dev_button_rect(Rect::new(0., 0., 960., 1080.), K));
        let menu = dev_menu_with(&mut rig, SessionPolicy::ServerManaged);
        assert!(rig.idle().0.quads.is_empty(), "hidden under a server-managed session");
        assert!(!rig.click_at(at, PanelRects::default(), None, Duration::ZERO));
        assert!(!rig.panels.is_open(DEV_PANEL));

        for policy in [SessionPolicy::SinglePlayer, SessionPolicy::LanHost] {
            menu.set_session_policy(policy);
            assert!(!rig.idle().0.quads.is_empty(), "{policy:?} shows the entry");
        }

        menu.set_session_policy(SessionPolicy::ServerManaged);
        assert!(rig.idle().0.quads.is_empty(), "the seat lost its host role");
    }

    #[test]
    fn dev_menu_entry_toggles_the_panel() {
        let mut rig = Rig::new();
        let at = center(dev_button_rect(Rect::new(0., 0., 960., 1080.), K));
        dev_menu_with(&mut rig, SessionPolicy::SinglePlayer);

        assert!(rig.click_at(at, PanelRects::default(), None, Duration::ZERO));
        assert!(rig.panels.is_open(DEV_PANEL), "the click opened the menu panel");
        rig.idle();
        assert!(rig.overlays.slots.contains_key(DEV_PANEL), "and the overlays draw it");
        assert!(rig.overlays.input(OverlayInput::Pointer(at)), "the entry is a hit area");

        assert!(rig.click_at(at, PanelRects::default(), None, secs(1)));
        assert!(!rig.panels.is_open(DEV_PANEL), "a second click closes it");
    }

    #[test]
    fn a_panel_over_a_button_takes_the_click_first() {
        let mut rig = Rig::new();
        rig.open_panel(false);
        let (_, recorder) = attached_vendor(&mut rig);
        rig.idle();
        let window = rig.layout().window;
        let target = [window.x + 8., window.y + 8.];
        let screen = Rect::new(0., 0., 960., 1080.);
        let at = vendor_button_rect(Rect::new(0., 0., 100., 50.), screen, K).center();
        let vendor = Rect::new(target[0] - at[0], target[1] - at[1], 100., 50.);
        let rects = PanelRects { vendor: Some(vendor), ..PanelRects::default() };
        let button = vendor_button_rect(vendor, screen, K);
        assert!(button.contains(target) && window.contains(target));
        assert!(rig.click_at(target, rects, Some(NPC), Duration::ZERO));
        assert_eq!(sent(&recorder), 0, "the window is on top, the button below it stays blocked");
    }

    #[test]
    fn vendor_reroll_controls_paint_on_top_of_vendor_panel_and_receive_clicks() {
        let mut rig = Rig::new();
        let (_, recorder) = attached_vendor(&mut rig);
        let vendor = vendor_rect();
        let screen = Rect::new(0., 0., W as f32, H as f32);
        let button = vendor_button_rect(vendor, screen, K);
        assert!(button.w > 0. && button.h > 0.);
        assert!(vendor.contains([button.x, button.y]) && button.right() <= vendor.right() && button.bottom() <= vendor.bottom());
        let at = center(button);
        let panels = store_open();
        let project = |_: f32, _: f32| None;
        for (pressed, down, released) in [(true, true, false), (false, false, true)] {
            let input = Input { cursor: at, pressed, down, released, ..Input::default() };
            let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &input, &mut rig.st, W, H);
            let frame = OverlayFrame { panels, vendor_npc: Some(NPC), area_id: 1, now: rig.t0, project: &project, reproject_units: false, hovered_unit_id: None, modal_open: false };
            rig.overlays.draw_hud_layer(&mut ui, &frame);
            ui.interact(id(&["vendor", "click_catcher"]), vendor, true);
            ui.fill(vendor, [0.1, 0.1, 0.1, 1.]);
            let after_vendor = ui.list.quads.len();
            assert!(rig.overlays.draw_controls(&mut ui, &frame));
            assert!(ui.list.quads.len() > after_vendor, "Reroll quads must emit after the vendor panel");
        }
        assert_eq!(sent(&recorder), 1, "Reroll click fires even after vendor click_catcher ran first");
    }

    #[test]
    fn classic_viewport_places_and_scales_overlays_inside_pillarbox() {
        let mut rig = Rig::new();
        let (_, recorder) = attached_vendor(&mut rig);
        rig.overlays.set_belt_refill(Some(belt_plugin(true)));
        dev_menu_with(&mut rig, SessionPolicy::SinglePlayer);
        rig.hud
            .set_layer("p", "l", 0, vec![HudCommand::Rect { pos: AnchoredPos::new(Anchor::TopLeft, 20., 10.), w: 100., h: 40., fill: 0xFFFFFFFF, border: 0, border_width: 0. }])
            .unwrap();

        let viewport = Rect::new(240., 0., 1440., 1080.);
        let mode = d2r_ui::assets::UiMode::classic(viewport, [800., 600.]);
        let hd_ratio = 600. / d2r_ui::ui::LAYOUT_HEIGHT;
        let k = mode.scale() * hd_ratio;
        assert!((k - 0.5).abs() < 1e-4, "expected 1080p-proportional scale, got {k}");

        let vendor = Rect::new(384., 108., 576., 778.);
        let belt = Rect::new(1000., 1000., 230., 58.);
        let panels = PanelRects { vendor: Some(vendor), belt: Some(belt), ..PanelRects::default() };
        let project = |_: f32, _: f32| None;
        let input = hover([0., 0.]);
        let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &input, &mut rig.st, 1920, 1080).with_mode(mode);
        let frame = OverlayFrame { panels, vendor_npc: Some(NPC), area_id: 1, now: rig.t0, project: &project, reproject_units: false, hovered_unit_id: None, modal_open: false };
        rig.overlays.draw(&mut ui, &frame);
        let (list, _, _) = ui.finish();
        assert!(!list.quads.is_empty());
        for q in &list.quads {
            assert!(
                q.dst[0] >= viewport.x - 1e-2 && q.dst[0] + q.dst[2] <= viewport.right() + 1e-2 && q.dst[1] >= viewport.y - 1e-2 && q.dst[1] + q.dst[3] <= viewport.bottom() + 1e-2,
                "overlay quad {:?} escaped classic viewport {viewport:?}",
                q.dst
            );
        }
        assert!(
            list.quads.iter().any(|q| (q.dst[0] - 250.).abs() < 0.05 && (q.dst[1] - 5.).abs() < 0.05 && (q.dst[2] - 50.).abs() < 0.05 && (q.dst[3] - 20.).abs() < 0.05),
            "HUD layer rect must anchor to viewport origin and scale by hd_ratio"
        );

        let expected_reroll = vendor_button_rect(vendor, viewport, k);
        let expected_dev = dev_button_rect(viewport, k);
        let expected_belt = belt_indicator_rect(belt, viewport, k);
        assert_eq!(rig.overlays.hits, vec![expected_reroll, expected_dev]);
        assert!((expected_dev.x - 252.).abs() < 0.05 && (expected_dev.w - 55.).abs() < 0.05 && (expected_dev.h - 26.).abs() < 0.05, "{expected_dev:?}");
        assert!((expected_reroll.w - 95.).abs() < 0.05 && (expected_reroll.h - 26.).abs() < 0.05, "{expected_reroll:?}");
        assert!((expected_belt.w - 120.).abs() < 0.05 && (expected_belt.h - 18.).abs() < 0.05, "{expected_belt:?}");
        assert!(expected_belt.x >= viewport.x && expected_belt.right() <= viewport.right() && expected_belt.y >= viewport.y && expected_belt.bottom() <= belt.y);

        // Clicking the left pillarbox bar never hits Dev; clicking inside the Classic viewport hits Reroll.
        let bar_click = Input { cursor: [20., 20.], pressed: true, down: true, ..Input::default() };
        let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &bar_click, &mut rig.st, 1920, 1080).with_mode(mode);
        assert!(!rig.overlays.draw(&mut ui, &frame));

        let reroll_at = center(expected_reroll);
        for (pressed, down, released) in [(true, true, false), (false, false, true)] {
            let click = Input { cursor: reroll_at, pressed, down, released, ..Input::default() };
            let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &click, &mut rig.st, 1920, 1080).with_mode(mode);
            assert!(rig.overlays.draw(&mut ui, &frame));
        }
        assert_eq!(sent(&recorder), 1);
    }

    #[test]
    fn vendor_reroll_suppressed_when_native_footer_refresh_is_active() {
        let mut rig = Rig::new();
        let (_, recorder) = attached_vendor(&mut rig);
        let viewport = Rect::new(240., 0., 1440., 1080.);
        let mode = d2r_ui::assets::UiMode::classic(viewport, [800., 600.]);
        let k = mode.scale() * (600. / d2r_ui::ui::LAYOUT_HEIGHT);
        let vendor = Rect::new(384., 108., 576., 778.);
        let panels = PanelRects { vendor: Some(vendor), ..PanelRects::default() };
        let at = center(vendor_button_rect(vendor, viewport, k));
        let project = |_: f32, _: f32| None;

        rig.overlays.set_vendor_has_native_refresh(true);
        for (pressed, down, released) in [(true, true, false), (false, false, true)] {
            let input = Input { cursor: at, pressed, down, released, ..Input::default() };
            let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &input, &mut rig.st, 1920, 1080).with_mode(mode);
            let frame = OverlayFrame { panels, vendor_npc: Some(NPC), area_id: 1, now: rig.t0, project: &project, reproject_units: false, hovered_unit_id: None, modal_open: false };
            assert!(!rig.overlays.draw(&mut ui, &frame));
            assert!(ui.finish().0.quads.is_empty());
        }
        assert!(rig.overlays.hits.is_empty());
        assert_eq!(sent(&recorder), 0);

        rig.overlays.set_vendor_has_native_refresh(false);
        for (pressed, down, released) in [(true, true, false), (false, false, true)] {
            let input = Input { cursor: at, pressed, down, released, ..Input::default() };
            let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &input, &mut rig.st, 1920, 1080).with_mode(mode);
            let frame = OverlayFrame { panels, vendor_npc: Some(NPC), area_id: 1, now: rig.t0, project: &project, reproject_units: false, hovered_unit_id: None, modal_open: false };
            assert!(rig.overlays.draw(&mut ui, &frame));
        }
        assert_eq!(sent(&recorder), 1);
    }

    #[test]
    fn dev_entry_suppressed_when_ref_panel_or_mod_panel_is_open() {
        let mut rig = Rig::new();
        dev_menu_with(&mut rig, SessionPolicy::SinglePlayer);
        let screen = Rect::new(0., 0., W as f32, H as f32);
        let dev_rect = dev_button_rect(screen, K);
        let at = center(dev_rect);
        let project = |_: f32, _: f32| None;

        let input = hover([0., 0.]);
        let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &input, &mut rig.st, W, H);
        let frame_modal = OverlayFrame { panels: PanelRects::default(), vendor_npc: None, area_id: 1, now: rig.t0, project: &project, reproject_units: false, hovered_unit_id: None, modal_open: true };
        assert!(!rig.overlays.draw(&mut ui, &frame_modal));
        assert!(ui.finish().0.quads.is_empty(), "RefPanel modal suppresses Dev button quads");
        assert!(!rig.overlays.hits.contains(&dev_rect), "RefPanel modal suppresses Dev button hit rect");

        let click = Input { cursor: at, pressed: true, down: true, ..Input::default() };
        let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &click, &mut rig.st, W, H);
        assert!(!rig.overlays.draw(&mut ui, &frame_modal));
        assert!(!rig.panels.is_open(DEV_PANEL));

        rig.open_panel(false);
        let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &input, &mut rig.st, W, H);
        let frame_open = OverlayFrame { panels: PanelRects::default(), vendor_npc: None, area_id: 1, now: rig.t0, project: &project, reproject_units: false, hovered_unit_id: None, modal_open: false };
        rig.overlays.draw(&mut ui, &frame_open);
        assert!(!rig.overlays.hits.contains(&dev_rect), "open ModPanel suppresses Dev button");
    }

    #[test]
    fn classic_legacy_hud_draws_unit_bars_and_floating_damage_inside_viewport() {
        use d2_mod::ui_abi::{FloatAnchor, FloatText, HudUnitSnapshot, UnitBarMode, UnitBarRule};

        let mut rig = Rig::new();
        let viewport = Rect::new(100., 0., 600., 450.);
        let mode = d2r_ui::assets::UiMode::classic(viewport, [800., 600.]);
        rig.hud.publish_unit_snapshot(vec![HudUnitSnapshot {
            unit_id: 99,
            unit_type: 1,
            class_id: 1,
            rarity: 0,
            flags: d2_mod::binary::WORLD_UNIT_FLAG_ALIVE,
            hp: 64,
            max_hp: 128,
            world_x: 150,
            world_y: 90,
            screen_x: 9999.,
            screen_y: 9999.,
            hovered: false,
            name: "Skeleton".into(),
        }]);
        rig.hud.set_layer("enemy-health-bars", "bars", 0, vec![HudCommand::UnitBarRule(UnitBarRule {
            mode: UnitBarMode::Hovered,
            rarity_mask: 0x3F,
            w: 64.,
            h: 8.,
            up: 60.,
            colours: [0xC83232FF; 6],
        })]).unwrap();
        rig.hud.spawn_float("floating-damage", FloatText {
            anchor: FloatAnchor::World { x: 150., y: 90. },
            text: "42".into(),
            rgba: 0xFFFF00FF,
            pt: 24.,
            ttl_ms: 1400,
            rise: 80.,
        });

        let project = |x: f32, y: f32| {
            let sx = 400. + (x - 150.) * 12.;
            let sy = 225. + (y - 90.) * 6.;
            (viewport.x..=viewport.right()).contains(&sx).then_some([sx, sy])
        };
        let input = hover([0., 0.]);
        let mut ui = Ui::new(&rig.assets, &mut rig.fonts, &input, &mut rig.st, 800, 450).with_mode(mode);
        let frame = OverlayFrame {
            panels: PanelRects::default(),
            vendor_npc: None,
            area_id: 2,
            now: rig.t0,
            project: &project,
            reproject_units: true,
            hovered_unit_id: Some(99),
            modal_open: false,
        };
        rig.overlays.draw_hud_layer(&mut ui, &frame);
        let (list, _, _) = ui.finish();
        assert!(!list.quads.is_empty(), "legacy unit bar and floating damage should emit quads");
        for q in &list.quads {
            assert!(
                q.dst[0] >= viewport.x - 1e-2 && q.dst[0] + q.dst[2] <= viewport.right() + 1e-2
                    && q.dst[1] >= viewport.y - 1e-2 && q.dst[1] + q.dst[3] <= viewport.bottom() + 1e-2,
                "combat overlay quad {:?} escaped classic viewport {viewport:?}",
                q.dst
            );
        }
    }
}
