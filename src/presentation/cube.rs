//! Show the shared `d2r_ui::horadric_cube_panel` while the snapshot carries a server-opened cube
//! ([`super::CubeView`], built by `crate::cube_view`).
//!
//! Rules:
//! - Open state comes only from the snapshot: the game state owner's `CubeSession` (server 0x77 21 opens, 0x77 12 or
//!   the host closes, D2R parity unconfirmed). No key opens it. The
//!   cube is opened by right-clicking it in the bag, the existing [`super::Action::UseItem`] (installed `misc.txt`
//!   `box`: useable 1, pSpell 7).
//! - Items: only the local character's own cube page items (`Place::Cube`, the bag view's rules); drawn at their cube
//!   cells on the installed 3 x 4 grid.
//! - It takes the left panel's place (`panel_slots` Cube: Left, priority 10, installed layout) and opens the
//!   inventory beside it. Closing the inventory closes it (HYPOTHESIS, the stash pairing).
//! - Close button, Esc, Clear Screen or another left panel close it locally until the next server open
//!   (`CubeView::opened`) or until the snapshot drops it.
//! - Requests only while the view allows them (`CubeView::requests`, true from the product while published; false =
//!   display only, `CubePanel::set_requests`). A panel move becomes [`super::Action::MoveCubeItem`], a cube cell click
//!   with a server cursor item [`super::Action::PlaceCursorInCube`]; the game state owner plans both with the shared
//!   planner (`crate::cube_actions`) and the item moves only with the server's item packets.
//! - Transmute is armed only by the view (`CubeView::transmute_ready`: the game state owner's
//!   `crate::cube_actions::CubeButtons::transmute_ready` of the confirmed state). An armed click becomes
//!   [`super::Action::CubeTransmute`]; the owner checks it again and sends client 0x4F 24. The result is shown only by
//!   the server's own updates (item packets and the 0x2C event sound). A missing recipe shows nothing.
//! - A local close of a shown server open becomes [`super::Action::CloseCube`] once per server open: the game state
//!   owner ends the server's item interaction with client 0x4F button 23 (`CubeCommand::Close`, gated by
//!   `CubeGuard::close`, D2R parity unconfirmed).

use d2r_ui::assets::{Assets, UiMode};
use d2r_ui::draw::Rect;
use d2r_ui::horadric_cube_panel::{CubeEvent, CubeFrame, CubeLayout, CubePanel};
use d2r_ui::inventory::{Inventory, Item, ServerCursor};
use d2r_ui::inventory_layout::InventoryLayout;
use d2r_ui::ui::Ui;

use super::{Action, CubeView};
use super::model::{panel_item_for, socket_pictures_for};

/// The published cube as the shared panel's `Inventory`: the server grid, the items at their cube cells by the bag's
/// picture rule, no equipment slots.
pub struct CubeParts<'a> {
    size: [u8; 2],
    items: Vec<Item<'a>>,
}

impl<'a> CubeParts<'a> {
    pub fn new(view: &'a CubeView) -> Self {
        Self::new_for(view, UiMode::Hd)
    }

    pub fn new_for(view: &'a CubeView, mode: UiMode) -> Self {
        Self { size: view.size, items: view.items.iter().map(|i| panel_item_for(i, mode)).collect() }
    }

    pub fn inventory(&self) -> Inventory<'_> {
        Inventory { size: self.size, equipment: &[], items: &self.items }
    }
}

/// The window's cube state (module note).
#[derive(Default)]
pub struct CubePresenter {
    /// None: the installed layout could not be read (logged); the cube stays closed.
    layout: Option<CubeLayout>,
    panel: CubePanel,
    /// The server open the user closed locally; None once the snapshot drops the cube.
    dismissed: Option<(u32, u32)>,
    /// The server open whose local close is not yet requested (module note).
    unsent_close: Option<u32>,
    /// This frame's panel moves and Transmute clicks, in order (module note).
    moves: Vec<Action>,
}

impl CubePresenter {
    pub fn load(assets: &Assets) -> Self {
        Self::load_for(assets, UiMode::Hd)
    }

    pub fn load_for(assets: &Assets, mode: UiMode) -> Self {
        let layout = CubeLayout::load_for(assets, mode).map_err(|e| eprintln!("d2r-client presentation: cube layout not read: {e}")).ok();
        Self { layout, ..Self::default() }
    }

    /// Reload cube layout live when Large Font Mode toggles.
    pub fn reload_layout(&mut self, assets: &Assets) {
        self.reload_layout_for(assets, UiMode::Hd);
    }

    pub fn reload_layout_for(&mut self, assets: &Assets, mode: UiMode) {
        if let Ok(layout) = CubeLayout::load_for(assets, mode) {
            self.layout = Some(layout);
        }
    }

    pub fn is_open(&self) -> bool {
        self.panel.is_open()
    }

    /// Frame start: follow the snapshot. True when the cube opened this frame; the caller then makes room in the left
    /// place and opens the inventory.
    pub fn follow(&mut self, view: Option<&CubeView>) -> bool {
        let opened = view.map(|v| v.opened);
        if opened.is_none() {
            self.dismissed = None;
        }
        let want = opened.is_some() && opened != self.dismissed.map(|(open, _)| open) && self.layout.is_some();
        let shown = match (want, self.panel.is_open()) {
            (true, false) => {
                self.panel.set_open(true);
                true
            }
            // The product dropped the cube (0x77 12, the host's close): nothing to send.
            (false, true) => {
                self.panel.set_open(false);
                false
            }
            _ => false,
        };
        // The view's switches, after the open state (the panel ignores an arming while closed).
        self.panel.set_requests(view.is_some_and(|v| v.requests));
        self.panel.set_transmute_ready(view.is_some_and(|v| v.transmute_ready));
        shown
    }

    /// Restore a matching dismissed open after a clean local write deferral.
    pub fn restore_deferred_close(&mut self, view: Option<&CubeView>) -> bool {
        let recover = self.dismissed.zip(view).is_some_and(|((opened, deferrals), view)| {
            view.opened == opened && view.close_deferrals != deferrals
        });
        if !recover {
            return false;
        }
        self.dismissed = None;
        self.follow(view)
    }

    /// A local close (Esc, Clear Screen, another left panel, the inventory closing): stays closed until the next
    /// server open.
    pub fn dismiss(&mut self, view: Option<&CubeView>) {
        if self.panel.is_open() {
            self.panel.set_open(false);
            self.closed(view);
        }
    }

    /// Cleanly dismisses the Horadric Cube when the player walks away from the current interaction,
    /// queueing a single server close (`0x4F 23`) if it was open.
    pub fn dismiss_on_walk(&mut self, view: Option<&CubeView>) -> bool {
        if !self.panel.is_open() {
            return false;
        }
        self.dismiss(view);
        true
    }

    /// Identifies the Horadric Cube item (`box`) across locales, using confirmed `base_code` first and falling
    /// back to label/art only when `base_code` is absent.
    pub fn is_cube_item(base_code: Option<&str>, label: &str, art: Option<&str>) -> bool {
        if let Some(code) = base_code {
            return code.trim().eq_ignore_ascii_case("box");
        }
        label.to_ascii_lowercase().contains("cube")
            || art.is_some_and(|a| a.to_ascii_lowercase().contains("cube") || a.to_ascii_lowercase().contains("box"))
    }

    /// The panel is closed locally: remember the open and the unsent server close (once per server open).
    fn closed(&mut self, view: Option<&CubeView>) {
        let opened = view.map(|v| v.opened);
        if opened.is_some() && opened != self.dismissed.map(|(open, _)| open) {
            self.unsent_close = opened;
        }
        self.dismissed = view.map(|v| (v.opened, v.close_deferrals));
    }

    pub fn bounds(&self, u: &Ui<'_>) -> Option<Rect> {
        self.layout.as_ref().filter(|_| self.panel.is_open()).map(|l| CubePanel::bounds(u, l))
    }

    /// The drop gold dialog's or the shop notice's modal: the cube draws but takes no clicks or hover.
    pub fn block_input(&mut self, blocked: bool) {
        self.panel.block_input(blocked);
    }

    /// The server's confirmed cursor item (one cursor, `inventory::cursor_item` note).
    pub fn set_server_cursor(&mut self, item: Option<ServerCursor>) {
        self.panel.set_server_cursor(item);
    }

    /// The shared placement feedback colours (`None` draws nothing; the panel records the verdict either way).
    pub fn set_feedback_style(&mut self, style: Option<d2r_ui::inventory::FeedbackStyle>) {
        self.panel.set_feedback_style(style);
    }

    /// Follow the confirmed act palette for cube stored/unusable/hover cell fills.
    pub fn follow_act_palette(&mut self, assets: &Assets, act: Option<u8>) {
        self.panel.follow_act_palette(assets, act);
    }

    /// Cube items drawn with the unusable crimson backdrop this frame.
    pub fn set_red_items(&mut self, ids: Vec<u32>) {
        self.panel.set_red_items(ids);
    }

    /// Per-item ethereal translucency and quantity badges for cube items this frame.
    pub fn set_item_visuals(&mut self, visuals: d2r_ui::inventory::ItemVisuals) {
        self.panel.set_item_visuals(visuals);
    }

    /// True while a cube item is carried (never while the view is display only).
    pub fn carrying(&self, view: Option<&CubeView>) -> bool {
        self.panel.is_open() && view.is_some_and(|v| self.panel.carrying(&CubeParts::new(v).inventory()))
    }

    pub fn hovered_item(&self) -> Option<u32> {
        self.panel.hovered_item()
    }

    pub fn hovered_tooltip_anchor(&self, item_id: u32) -> Option<Rect> {
        self.panel.hovered_tooltip_anchor(item_id).filter(|_| self.panel.is_open())
    }

    /// Draws the open cube with the published items.
    pub fn draw(
        &mut self,
        u: &mut Ui<'_>,
        view: Option<&CubeView>,
        carried: Option<Item<'_>>,
        inventory: Option<(&InventoryLayout, &Inventory<'_>)>,
    ) -> Option<CubeEvent> {
        let (Some(l), Some(v)) = (self.layout.as_ref(), view) else { return None };
        if !self.panel.is_open() {
            return None;
        }
        let parts = CubeParts::new_for(v, u.mode);
        let cube = parts.inventory();
        self.panel.draw(u, l, &CubeFrame { cube: &cube, carried, inventory })
    }

    pub fn draw_sockets(&self, u: &mut Ui<'_>, view: Option<&CubeView>) {
        let (Some(layout), Some(view), Some(id)) = (self.layout.as_ref(), view, self.hovered_item()) else { return };
        let Some(item) = view.items.iter().find(|item| item.id == id) else { return };
        let parts = CubeParts::new_for(view, u.mode);
        self.panel.draw_sockets(u, layout, &parts.inventory(), id, &socket_pictures_for(item, u.mode));
    }

    /// The cube's event after the frame (module note): a move is queued for [`Self::take_requests`].
    pub fn on_event(&mut self, event: CubeEvent, view: Option<&CubeView>, trace: bool) {
        match event {
            // The panel closed itself before it returned Close, so `dismiss` would not see it open.
            CubeEvent::Close => self.closed(view),
            // Only while the view allows requests (the panel's gate); the game state owner plans it again.
            CubeEvent::Move(m) => self.moves.push(Action::MoveCubeItem(m)),
            // Only while the view arms it (the panel's gate, used up per click); the game state owner checks it again.
            CubeEvent::Transmute => {
                if trace {
                    eprintln!("d2r-client ui: transmute requested");
                }
                self.moves.push(Action::CubeTransmute);
            }
        }
    }

    /// The server open whose local close is not yet requested (module note), once.
    fn take_unsent_close(&mut self) -> Option<u32> {
        self.unsent_close.take()
    }

    /// Frame end: this frame's moves and Transmute clicks, the page 3 cursor place (only while requests are on) and the local close of a
    /// shown server open (once per open), in that order, for the game state owner.
    pub fn take_requests(&mut self, trace: bool) -> Vec<Action> {
        let mut out = std::mem::take(&mut self.moves);
        out.extend(self.panel.take_cursor_place().map(|p| Action::PlaceCursorInCube { item_id: p.item_id, column: p.column, row: p.row }));
        if let Some(opened) = self.take_unsent_close() {
            if trace {
                eprintln!("d2r-client ui: cube closed locally (server open {opened})");
            }
            out.push(Action::CloseCube { opened });
        }
        out
    }
}

#[cfg(test)]
mod tests {
    //! AUTHORED views (no game data): open state, local closes, the request queue and the display-only gate.
    use super::*;
    use crate::presentation::{ItemHover, ItemView};
    use d2r_ui::inventory::Location;

    fn view(opened: u32) -> CubeView {
        view_with(opened, false)
    }

    fn view_with(opened: u32, requests: bool) -> CubeView {
        armed(opened, requests, false)
    }

    fn armed(opened: u32, requests: bool, transmute_ready: bool) -> CubeView {
        let item = ItemView {
            id: 10,
            label: "Eye".into(),
            size: [1, 1],
            location: Location::Bag { column: 0, row: 0 },
            art: None,
            classic_art: None,
            usable: false,
            hover: ItemHover::default(),
        };
        CubeView { size: [3, 4], items: vec![item], opened, close_deferrals: 0, requests, transmute_ready }
    }

    /// A presenter whose panel is open as `follow` would open it with a layout.
    fn shown() -> CubePresenter {
        let mut p = CubePresenter::default();
        p.panel.set_open(true);
        p
    }

    #[test]
    fn without_the_installed_layout_the_cube_stays_closed() {
        let mut p = CubePresenter::default();
        assert!(!p.follow(Some(&view(1))) && !p.is_open());
    }

    #[test]
    fn a_dropped_view_closes_without_a_close() {
        let mut p = shown();
        assert!(!p.follow(None));
        assert!(!p.is_open());
        assert_eq!(p.take_requests(false), vec![], "the product closed it: nothing to send");
    }

    #[test]
    fn a_local_close_is_recorded_once_per_server_open() {
        let v = view(1);
        let mut p = shown();
        p.dismiss(Some(&v));
        assert!(!p.is_open());
        assert_eq!(p.take_requests(false), vec![Action::CloseCube { opened: 1 }]);
        p.dismiss(Some(&v));
        assert_eq!(p.take_requests(false), vec![], "already closed");
        assert!(!p.follow(Some(&v)) && !p.is_open(), "stays closed for the same server open");
        // The panel's own close button closes it before the event.
        let mut p = shown();
        p.panel.set_open(false);
        p.on_event(CubeEvent::Close, Some(&view(2)), false);
        assert_eq!(p.take_requests(false), vec![Action::CloseCube { opened: 2 }]);
        p.on_event(CubeEvent::Close, Some(&view(2)), false);
        assert_eq!(p.take_requests(false), vec![], "one per server open");
    }

    #[test]
    fn a_requesting_view_queues_moves_and_cursor_places() {
        use d2r_ui::horadric_cube_panel::{CubeMove, CubePlace};
        let v = view_with(1, true);
        let mut p = CubePresenter::default();
        p.follow(Some(&v));
        assert!(p.panel.requests());
        p.panel.set_open(true);
        let m = CubeMove { item_id: 10, from: CubePlace::Cube { column: 0, row: 0 }, to: CubePlace::Cube { column: 2, row: 3 } };
        p.on_event(CubeEvent::Move(m), Some(&v), false);
        p.set_server_cursor(Some(ServerCursor { id: 50, size: Some([1, 1]) }));
        let parts = CubeParts::new(&v);
        assert_eq!(p.panel.activate_cube(&parts.inventory(), None, (1, 0)), None, "the cursor place is taken separately");
        assert_eq!(p.panel.activate_transmute(), None, "not armed by this view");
        assert_eq!(
            p.take_requests(false),
            vec![Action::MoveCubeItem(m), Action::PlaceCursorInCube { item_id: 50, column: 1, row: 0 }],
            "no Transmute without the view's arming"
        );
        assert_eq!(p.take_requests(false), vec![], "each request once");
    }

    #[test]
    fn an_armed_view_requests_one_transmute_per_click() {
        let v = armed(1, true, true);
        let mut p = CubePresenter::default();
        p.follow(Some(&v));
        // No installed layout here: open the panel as `follow` would with one, then apply the view's arming.
        p.panel.set_open(true);
        p.panel.set_transmute_ready(v.transmute_ready);
        assert!(p.panel.transmute_ready());
        let e = p.panel.activate_transmute().expect("armed");
        p.on_event(e, Some(&v), false);
        assert_eq!(p.panel.activate_transmute(), None, "the arming is used up until the next published view");
        assert_eq!(p.take_requests(false), vec![Action::CubeTransmute]);
        assert_eq!(p.take_requests(false), vec![], "once");
    }

    #[test]
    fn a_display_only_view_requests_nothing() {
        let v = view(1);
        let mut p = CubePresenter::default();
        p.follow(Some(&v));
        assert!(!p.panel.requests(), "the view's switch applies even before the panel shows");
        p.panel.set_open(true);
        p.panel.set_transmute_ready(v.transmute_ready);
        assert!(!p.panel.requests() && !p.panel.transmute_ready());
        let parts = CubeParts::new(&v);
        let cube = parts.inventory();
        assert_eq!(p.panel.activate_cube(&cube, None, (0, 0)), None);
        assert!(!p.carrying(Some(&v)), "no pick");
        assert_eq!(p.panel.activate_transmute(), None, "never armed");
        p.set_server_cursor(Some(ServerCursor { id: 50, size: Some([1, 1]) }));
        p.panel.activate_cube(&cube, None, (1, 0));
        assert_eq!(p.take_requests(false), vec![], "no page 3 place");
    }

    #[test]
    fn walk_away_dismisses_open_cube_once_and_cube_detection_prefers_base_code() {
        let v = armed(3, true, true);
        let mut p = shown();
        assert!(p.dismiss_on_walk(Some(&v)));
        assert!(!p.is_open());
        assert_eq!(p.take_requests(false), vec![Action::CloseCube { opened: 3 }]);
        assert!(!p.dismiss_on_walk(Some(&v)), "already closed");
        assert_eq!(p.take_requests(false), vec![]);

        // Locale-independent `box` detection wins over translated names; non-box codes are never misidentified.
        assert!(CubePresenter::is_cube_item(Some("box "), "Horadrim-Wuerfel", None));
        assert!(!CubePresenter::is_cube_item(Some("cap"), "Horadric Cube", Some("invbox")));
        assert!(CubePresenter::is_cube_item(None, "Horadric Cube", None));
        assert!(CubePresenter::is_cube_item(None, "Unknown", Some("items/misc/horadric_cube")));
        assert!(!CubePresenter::is_cube_item(None, "Small Charm", Some("items/misc/charm_small")));
    }

    #[test]
    fn reload_layout_for_switches_mode_and_preserves_cube_state() {
        use d2r_ui::horadric_cube_panel::{CLASSIC_LAYOUT_FILE, LAYOUT_FILE};
        use d2r_ui::jsonc;

        let assets = Assets::synthetic(Default::default(), vec![], Default::default());
        assets.insert_layout(
            LAYOUT_FILE,
            jsonc::parse(r#"{
                "type": "HoradricCubePanel",
                "fields": {"rect": {"x": 236, "y": -651, "width": 1162, "height": 1507}},
                "children": [
                    {"name": "grid", "fields": {"rect": {"x": 431, "y": 534}, "cellCount": {"x": 3, "y": 4}, "cellSize": {"x": 98, "y": 98}}}
                ]
            }"#).unwrap(),
        );
        assets.insert_layout(
            CLASSIC_LAYOUT_FILE,
            jsonc::parse(r#"{
                "type": "HoradricCubePanel",
                "fields": {"rect": {"x": 80, "y": 60, "width": 320, "height": 432}},
                "children": [
                    {"name": "grid", "fields": {"rect": {"x": 118, "y": 139}, "cellCount": {"x": 3, "y": 4}, "cellSize": {"x": 29, "y": 29}}}
                ]
            }"#).unwrap(),
        );

        let v = armed(4, true, true);
        let mut p = CubePresenter::load(&assets);
        assert_eq!(p.layout.as_ref().unwrap().rect.w, 1162.);
        assert!(p.follow(Some(&v)));
        assert!(p.is_open() && p.panel.requests() && p.panel.transmute_ready());

        let classic = UiMode::classic(Rect::new(0., 0., 800., 600.), UiMode::CLASSIC_REF_SIZE);
        p.reload_layout_for(&assets, classic);
        assert_eq!(p.layout.as_ref().unwrap().rect.w, 320.);
        assert!(p.is_open() && p.panel.requests() && p.panel.transmute_ready());

        p.reload_layout(&assets);
        assert_eq!(p.layout.as_ref().unwrap().rect.w, 1162.);
        assert!(p.is_open() && p.panel.requests() && p.panel.transmute_ready());
    }

    #[test]
    fn cube_parts_new_for_projects_classic_icons_with_hd_fallback() {
        use crate::presentation::{HoverField, HoverSocketItem, HoverSocketSlot};
        use d2r_ui::inventory::SocketPicture;

        let classic = UiMode::classic(Rect::new(0., 0., 800., 600.), UiMode::CLASSIC_REF_SIZE);
        let view = CubeView {
            size: [3, 4],
            items: vec![
                ItemView {
                    id: 1,
                    label: "Short Sword".into(),
                    size: [1, 3],
                    location: Location::Bag { column: 0, row: 0 },
                    art: Some("data/hd/global/ui/items/weapon/sword/short_sword.sprite".into()),
                    classic_art: Some("data/global/items/invssd.dc6".into()),
                    usable: false,
                    hover: ItemHover {
                        socket_items: HoverField::Value(vec![
                            HoverSocketSlot::Filled(HoverSocketItem {
                                id: 3,
                                label: "Ruby".into(),
                                art: Some("data/hd/global/ui/items/misc/gem/ruby.sprite".into()),
                                classic_art: Some("data/global/items/invggr.dc6".into()),
                            }),
                            HoverSocketSlot::Empty,
                        ]),
                        ..ItemHover::default()
                    },
                },
                ItemView {
                    id: 2,
                    label: "Cap".into(),
                    size: [2, 2],
                    location: Location::Bag { column: 1, row: 0 },
                    art: Some("data/hd/global/ui/items/armor/helmet/cap.sprite".into()),
                    classic_art: None,
                    usable: false,
                    hover: ItemHover::default(),
                },
            ],
            opened: 1,
            close_deferrals: 0,
            requests: true,
            transmute_ready: false,
        };

        let hd_parts = CubeParts::new(&view);
        assert_eq!(hd_parts.inventory().items[0].icon, Some("items/weapon/sword/short_sword"));
        assert_eq!(hd_parts.inventory().items[1].icon, Some("items/armor/helmet/cap"));

        let classic_parts = CubeParts::new_for(&view, classic);
        assert_eq!(classic_parts.inventory().items[0].icon, Some("data/global/items/invssd"));
        assert_eq!(classic_parts.inventory().items[1].icon, Some("items/armor/helmet/cap"));
        assert_eq!(
            socket_pictures_for(&view.items[0], classic),
            vec![SocketPicture::Filled(Some("data/global/items/invggr")), SocketPicture::Empty],
        );
    }
}
