//! Extra personal inventory pages in the window: tab visibility, item projection and put / pick / auto-fit moves.
//!
//! The items come as resolved `ItemView`s (the game state owner projects `Place::Extra` of the local player, like the
//! stash and cube views); this module gates them on the session, hit-tests and sends the move requests.
//! The server owns every placement, so a click only sends one `player-pages` move request (`guid`, `page`, `x`, `y`)
//! and the item appears on its page when the server's item packets say so. Nothing here draws or moves an item locally.
//! The wire has no pick-up-to-cursor message: a pick is the item's own move request to its top-left cell.
#![allow(dead_code)] // called by the window wiring lane

use d2r_ui::inventory::{Item, Location};
use d2r_ui::inventory_tabs::{CellRect, ExtraPageLayout, InventoryTabs, PageClick, Tab};

use crate::mods::player_pages::{MoveError, PlayerPagesHandle};
use crate::presentation::{model, ItemView};

/// The local player's items on one extra page, as the window draws and hit-tests them.
#[derive(Clone, Debug, Default)]
pub(super) struct PageItems {
    pub page: u8,
    /// Items at `Location::Bag` cells = page cells (top-left), the bag view's rules.
    pub items: Vec<ItemView>,
}

impl PageItems {
    pub fn empty(page: u8) -> Self {
        Self { page, items: Vec::new() }
    }

    /// The page's items from the game state owner's resolved views (local player, `Place::Extra` of `page` only).
    /// Empty before the session is accepted or for a page the server did not announce; views that are not at a bag
    /// cell or whose footprint leaves the page's visible lease are dropped, as the panel would not draw them.
    pub fn from_views(handle: &PlayerPagesHandle, page: u8, views: impl IntoIterator<Item = ItemView>) -> Self {
        let Some(layout) = visible_pages(handle).into_iter().find(|p| p.page == page) else { return Self::empty(page) };
        let lease = layout.visible();
        let items = views.into_iter().filter(|view| footprint(view).is_some_and(|f| f.inside(lease))).collect();
        Self { page, items }
    }

    pub fn panel_items(&self) -> Vec<Item<'_>> {
        self.panel_items_for(d2r_ui::assets::UiMode::Hd)
    }

    pub fn panel_items_for(&self, mode: d2r_ui::assets::UiMode) -> Vec<Item<'_>> {
        self.items.iter().map(|i| model::panel_item_for(i, mode)).collect()
    }

    /// The item whose footprint covers cell `x`, `y`.
    fn item_at(&self, x: u8, y: u8) -> Option<&ItemView> {
        self.items.iter().find(|i| footprint(i).is_some_and(|f| f.contains(x, y)))
    }
}

/// Why a click or auto-fit sent nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Idle {
    /// The server has not accepted extra pages (or the channel is gone).
    NotAccepted,
    /// The backpack tab is active, so there is no page to move to.
    BackpackActive,
    /// The page is not one of the server's pages, or its items were projected for another page.
    UnknownPage,
    /// The clicked cell lies outside the page grid.
    OutsideGrid,
    /// Empty cursor on an empty cell.
    EmptyCell,
    /// No free spot on the page fits the item.
    NoFit,
}

/// What one extra-page click did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// A move request went out (`seq` of [`PlayerPagesHandle::request_move`]).
    Sent(Sent),
    /// Nothing was sent, and nothing is wrong.
    Idle(Idle),
    /// The move request could not be sent.
    Failed(MoveError),
}

/// A move request that was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Sent {
    pub seq: u32,
    pub guid: u32,
    pub page: u8,
    pub x: u8,
    pub y: u8,
    pub kind: SendKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SendKind {
    /// The cursor item goes to the clicked cell.
    Put,
    /// The clicked item is requested at its own top-left cell.
    Pick,
    /// A backpack item goes to the first free cell.
    AutoFit,
}

/// An item's cells: top-left cell and size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Footprint {
    x: u8,
    y: u8,
    w: u8,
    h: u8,
}

impl Footprint {
    fn contains(&self, x: u8, y: u8) -> bool {
        (self.x..self.x.saturating_add(self.w)).contains(&x) && (self.y..self.y.saturating_add(self.h)).contains(&y)
    }

    /// Whether every cell of the footprint lies inside `lease`.
    fn inside(&self, lease: CellRect) -> bool {
        self.x >= lease.col
            && self.y >= lease.row
            && u16::from(self.x) + u16::from(self.w) <= u16::from(lease.col) + u16::from(lease.cols)
            && u16::from(self.y) + u16::from(self.h) <= u16::from(lease.row) + u16::from(lease.rows)
    }
}

fn footprint(item: &ItemView) -> Option<Footprint> {
    let Location::Bag { column, row } = item.location else { return None };
    Some(Footprint { x: column, y: row, w: item.size[0].max(1), h: item.size[1].max(1) })
}

/// The pages the strip shows: empty until the server accepted extra pages.
pub(super) fn visible_pages(handle: &PlayerPagesHandle) -> Vec<ExtraPageLayout> {
    if handle.is_accepted() { handle.pages() } else { Vec::new() }
}

/// Brings the strip in line with the session; returns whether any extra tab is shown.
/// Without an accepted session the pages are removed and the backpack becomes active again.
pub(super) fn sync_tabs(tabs: &mut InventoryTabs, handle: &PlayerPagesHandle) -> bool {
    let pages = visible_pages(handle);
    if tabs.pages() != pages.as_slice() {
        tabs.set_pages(pages);
    }
    !tabs.pages().is_empty()
}

/// Left click on a cell of the active extra page.
/// With a cursor item the cell receives it; with an empty cursor a click on an item (any of its cells) requests that
/// item at its own top-left cell; an empty cell does nothing.
pub(super) fn left_click(handle: &PlayerPagesHandle, contents: &PageItems, cursor_guid: Option<u32>, click: PageClick) -> Outcome {
    if !handle.is_accepted() {
        return Outcome::Idle(Idle::NotAccepted);
    }
    let Some(layout) = handle.pages().into_iter().find(|p| p.page == click.page) else { return Outcome::Idle(Idle::UnknownPage) };
    if contents.page != click.page {
        return Outcome::Idle(Idle::UnknownPage);
    }
    if !layout.visible().contains(click.x, click.y) {
        return Outcome::Idle(Idle::OutsideGrid);
    }
    match cursor_guid {
        Some(guid) => send(handle, guid, click.page, click.x, click.y, SendKind::Put),
        None => match contents.item_at(click.x, click.y).and_then(|item| footprint(item).map(|f| (item.id, f))) {
            Some((guid, at)) => send(handle, guid, click.page, at.x, at.y, SendKind::Pick),
            None => Outcome::Idle(Idle::EmptyCell),
        },
    }
}

/// Ctrl+click on a backpack item: moves it to the first free spot of the active extra page.
/// Cells are scanned row by row, top to bottom and left to right; only the client's pre-check, the server decides.
/// `contents` must be the active page's items and `size` the item's footprint (`invwidth`, `invheight`).
pub(super) fn ctrl_click_fit(handle: &PlayerPagesHandle, tabs: &InventoryTabs, contents: &PageItems, guid: u32, size: [u8; 2]) -> Outcome {
    if !handle.is_accepted() {
        return Outcome::Idle(Idle::NotAccepted);
    }
    let Tab::Page(page) = tabs.active() else { return Outcome::Idle(Idle::BackpackActive) };
    let Some(layout) = tabs.page(page) else { return Outcome::Idle(Idle::UnknownPage) };
    if contents.page != page {
        return Outcome::Idle(Idle::UnknownPage);
    }
    match first_free(layout, contents, size) {
        Some((x, y)) => send(handle, guid, page, x, y, SendKind::AutoFit),
        None => Outcome::Idle(Idle::NoFit),
    }
}

/// Validates a cursor drop onto an extra page without sending it, returning `(page, x, y)` for deferred placement.
pub(super) fn plan_put(
    handle: &PlayerPagesHandle,
    tabs: &InventoryTabs,
    contents: &PageItems,
    click: PageClick,
    ctrl: bool,
    size: Option<[u8; 2]>,
) -> Result<(u8, u8, u8), Idle> {
    if !handle.is_accepted() {
        return Err(Idle::NotAccepted);
    }
    if ctrl && let Some(size) = size {
        let Tab::Page(page) = tabs.active() else { return Err(Idle::BackpackActive) };
        let Some(layout) = tabs.page(page) else { return Err(Idle::UnknownPage) };
        if contents.page != page {
            return Err(Idle::UnknownPage);
        }
        let (x, y) = first_free(layout, contents, size).ok_or(Idle::NoFit)?;
        return Ok((page, x, y));
    }
    let Some(layout) = handle.pages().into_iter().find(|p| p.page == click.page) else { return Err(Idle::UnknownPage) };
    if contents.page != click.page {
        return Err(Idle::UnknownPage);
    }
    if !layout.visible().contains(click.x, click.y) {
        return Err(Idle::OutsideGrid);
    }
    Ok((click.page, click.x, click.y))
}

/// The first cell (rows top to bottom, columns left to right) where a `size` item fits the page's lease, in storage coordinates.
pub(super) fn first_free(layout: &ExtraPageLayout, contents: &PageItems, size: [u8; 2]) -> Option<(u8, u8)> {
    let lease = layout.visible();
    let (cols, rows) = (usize::from(lease.cols), usize::from(lease.rows));
    let (w, h) = (usize::from(size[0].max(1)), usize::from(size[1].max(1)));
    if w > cols || h > rows {
        return None;
    }
    let (left, top) = (usize::from(lease.col), usize::from(lease.row));
    let mut taken = vec![false; cols * rows];
    for at in contents.items.iter().filter_map(footprint) {
        let (x0, y0) = (usize::from(at.x).saturating_sub(left), usize::from(at.y).saturating_sub(top));
        let (x1, y1) = ((usize::from(at.x) + usize::from(at.w)).saturating_sub(left).min(cols), (usize::from(at.y) + usize::from(at.h)).saturating_sub(top).min(rows));
        for y in y0..y1 {
            for x in x0..x1 {
                taken[y * cols + x] = true;
            }
        }
    }
    (0..=rows - h)
        .flat_map(|y| (0..=cols - w).map(move |x| (x, y)))
        .find(|&(x, y)| (y..y + h).all(|cy| (x..x + w).all(|cx| !taken[cy * cols + cx])))
        .map(|(x, y)| ((x + left) as u8, (y + top) as u8))
}

fn send(handle: &PlayerPagesHandle, guid: u32, page: u8, x: u8, y: u8, kind: SendKind) -> Outcome {
    match handle.request_move(guid, page, x, y) {
        Ok(seq) => Outcome::Sent(Sent { seq, guid, page, x, y, kind }),
        Err(MoveError::NotAccepted) => Outcome::Idle(Idle::NotAccepted),
        Err(err) => Outcome::Failed(err),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use d2_mod::net::builtin_wire::pages::{self, MoveMsg, PageEntry, Reader, Verdict};
    use d2_mod::plugin::StderrLogger;
    use d2_mod::{
        HookRegistry, LifecycleWorldEnter, LifecycleWorldEnterPayload, ModContext, ModNetSender, ModNetTarget, ModPlugin, PluginId,
    };

    use super::*;
    use crate::mods::player_pages::{PlayerPagesPlugin, MOD_ID};

    const CHANNEL: u16 = 7;
    const PAGE: u8 = 5;
    const OTHER_PAGE: u8 = 6;

    struct Recorder(Mutex<Vec<Vec<u8>>>);

    impl ModNetSender for Recorder {
        fn send_mod_message(&self, _target: ModNetTarget, _channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.0.lock().unwrap().push(payload.to_vec());
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == MOD_ID).then_some(CHANNEL)
        }
    }

    struct Rig {
        sender: Arc<Recorder>,
        plugin: PlayerPagesPlugin,
        ctx: ModContext,
        handle: PlayerPagesHandle,
    }

    impl Rig {
        fn new() -> Self {
            let sender = Arc::new(Recorder(Mutex::default()));
            let hooks = Arc::new(HookRegistry::new());
            let handle = PlayerPagesHandle::new();
            let mut plugin = PlayerPagesPlugin::with_handle(handle.clone());
            let mut ctx = ModContext::new(PluginId::from(MOD_ID), Arc::clone(&hooks), None, Arc::new(StderrLogger), None)
                .with_net_sender(Some(Arc::clone(&sender) as Arc<dyn ModNetSender>));
            plugin.on_enable(&mut ctx).unwrap();
            hooks.dispatch::<LifecycleWorldEnter>(&mut LifecycleWorldEnterPayload { area_id: 1, act: 0, difficulty: 0 });
            Self { sender, plugin, ctx, handle }
        }

        fn recv(&mut self, frame: &[u8]) {
            self.plugin.on_net_message(&mut self.ctx, 0, CHANNEL, frame).unwrap();
        }

        /// `Welcome` Accepted plus one `Layout` frame for pages 5 and 6 (10 x 4 each).
        fn accept(&mut self) {
            let entry = |id: u8, name: &str| PageEntry { id, cols: 10, rows: 4, name: name.to_owned(), rects: Vec::new() };
            let frames = pages::layout_frames(&[entry(PAGE, "Tools"), entry(OTHER_PAGE, "Spare")].iter().map(pages::encode_page).collect::<Vec<_>>());
            self.recv(&pages::encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0"));
            for frame in &frames {
                self.recv(frame);
            }
        }

        /// The `Move` frames sent so far (`Hello` is skipped).
        fn moves(&self) -> Vec<MoveMsg> {
            self.sender
                .0
                .lock()
                .unwrap()
                .iter()
                .filter_map(|frame| {
                    let mut reader = Reader::new(frame);
                    (reader.u16() == Some(pages::MSG_MOVE)).then(|| pages::decode_move(reader)).flatten()
                })
                .collect()
        }
    }

    fn view(id: u32, x: u8, y: u8, size: [u8; 2]) -> ItemView {
        ItemView { id, label: "Fixture".into(), location: Location::Bag { column: x, row: y }, size, art: None, classic_art: None, usable: false, hover: Default::default() }
    }

    fn contents(items: Vec<ItemView>) -> PageItems {
        PageItems { page: PAGE, items }
    }

    fn click(x: u8, y: u8) -> PageClick {
        PageClick { page: PAGE, x, y }
    }

    fn sent(outcome: &Outcome) -> Sent {
        match outcome {
            Outcome::Sent(sent) => *sent,
            other => panic!("expected a sent move, got {other:?}"),
        }
    }

    fn active_tabs(rig: &Rig) -> InventoryTabs {
        let mut tabs = InventoryTabs::default();
        assert!(sync_tabs(&mut tabs, &rig.handle));
        assert!(tabs.select_page(PAGE));
        tabs
    }

    #[test]
    fn tabs_stay_hidden_until_welcome_accepted() {
        let mut rig = Rig::new();
        let mut tabs = InventoryTabs::default();
        assert!(!sync_tabs(&mut tabs, &rig.handle));
        assert!(visible_pages(&rig.handle).is_empty());
        rig.recv(&pages::encode_welcome(Verdict::NoStash, 0, "1.0.0"));
        assert!(!sync_tabs(&mut tabs, &rig.handle));
        let mut rig = Rig::new();
        rig.accept();
        assert!(sync_tabs(&mut tabs, &rig.handle));
        assert_eq!(tabs.pages().iter().map(|p| p.page).collect::<Vec<_>>(), [PAGE, OTHER_PAGE]);
        assert!(tabs.select_page(PAGE));
    }

    #[test]
    fn losing_the_session_hides_the_tabs_and_returns_to_the_backpack() {
        let mut rig = Rig::new();
        rig.accept();
        let mut tabs = active_tabs(&rig);
        assert_eq!(tabs.active(), Tab::Page(PAGE));
        let fresh = Rig::new();
        assert!(!sync_tabs(&mut tabs, &fresh.handle));
        assert!(tabs.pages().is_empty());
        assert_eq!(tabs.active(), Tab::Backpack);
    }

    #[test]
    fn nothing_is_sent_before_welcome_accepted() {
        let rig = Rig::new();
        let tabs = InventoryTabs::new(vec![ExtraPageLayout { page: PAGE, cols: 10, rows: 4, name: "Tools".into(), charm_rects: vec![] }]);
        let items = contents(vec![view(10, 0, 0, [1, 3])]);
        assert_eq!(left_click(&rig.handle, &items, Some(3), click(2, 2)), Outcome::Idle(Idle::NotAccepted));
        assert_eq!(left_click(&rig.handle, &items, None, click(0, 1)), Outcome::Idle(Idle::NotAccepted));
        assert_eq!(ctrl_click_fit(&rig.handle, &tabs, &items, 4, [1, 1]), Outcome::Idle(Idle::NotAccepted));
        assert!(rig.moves().is_empty());
    }

    #[test]
    fn projection_keeps_only_views_inside_an_announced_page() {
        let mut rig = Rig::new();
        let views = || vec![view(10, 0, 0, [1, 3]), view(11, 4, 1, [2, 2]), view(15, 9, 3, [2, 2]), view(16, 0, 3, [1, 2])];
        assert!(PageItems::from_views(&rig.handle, PAGE, views()).items.is_empty(), "hidden before Welcome Accepted");
        rig.accept();
        let page = PageItems::from_views(&rig.handle, PAGE, views());
        let got: Vec<(u32, Location, [u8; 2])> = page.items.iter().map(|i| (i.id, i.location, i.size)).collect();
        assert_eq!(got, [(10, Location::Bag { column: 0, row: 0 }, [1, 3]), (11, Location::Bag { column: 4, row: 1 }, [2, 2])]);
        assert_eq!(page.page, PAGE);
        assert_eq!(page.panel_items().iter().map(|i| (i.id, i.size, i.location)).collect::<Vec<_>>(), [
            (10, [1, 3], Location::Bag { column: 0, row: 0 }),
            (11, [2, 2], Location::Bag { column: 4, row: 1 }),
        ]);
        assert!(PageItems::from_views(&rig.handle, 9, views()).items.is_empty(), "a page the server did not announce");
        let equipped = ItemView { location: Location::Equipment(1), ..view(20, 0, 0, [1, 1]) };
        assert!(PageItems::from_views(&rig.handle, PAGE, [equipped]).items.is_empty());
    }

    #[test]
    fn left_click_with_a_cursor_item_puts_it_on_the_cell() {
        let mut rig = Rig::new();
        rig.accept();
        let items = contents(vec![view(10, 0, 0, [1, 3])]);
        let outcome = left_click(&rig.handle, &items, Some(77), click(4, 2));
        assert_eq!(sent(&outcome), Sent { seq: 1, guid: 77, page: PAGE, x: 4, y: 2, kind: SendKind::Put });
        assert_eq!(rig.moves(), [MoveMsg { seq: 1, guid: 77, slot: PAGE, x: 4, y: 2 }]);
        let onto_item = left_click(&rig.handle, &items, Some(78), click(0, 2));
        assert_eq!((sent(&onto_item).guid, sent(&onto_item).x, sent(&onto_item).y), (78, 0, 2), "an occupied cell is the server's swap");
        assert_eq!(rig.moves().len(), 2);
    }

    #[test]
    fn left_click_on_any_cell_of_an_item_picks_it_at_its_top_left() {
        let mut rig = Rig::new();
        rig.accept();
        let items = contents(vec![view(10, 2, 1, [2, 3]), view(11, 6, 0, [1, 1])]);
        for (x, y) in [(2, 1), (3, 1), (2, 3), (3, 3)] {
            let outcome = left_click(&rig.handle, &items, None, click(x, y));
            let s = sent(&outcome);
            assert_eq!((s.guid, s.page, s.x, s.y, s.kind), (10, PAGE, 2, 1, SendKind::Pick), "cell {x},{y}");
        }
        let small = sent(&left_click(&rig.handle, &items, None, click(6, 0)));
        assert_eq!((small.guid, small.x, small.y), (11, 6, 0));
        assert_eq!(rig.moves().len(), 5);
        assert_eq!(rig.moves()[0], MoveMsg { seq: 1, guid: 10, slot: PAGE, x: 2, y: 1 });
    }

    #[test]
    fn empty_cell_with_an_empty_cursor_and_bad_cells_send_nothing() {
        let mut rig = Rig::new();
        rig.accept();
        let items = contents(vec![view(10, 0, 0, [2, 2])]);
        assert_eq!(left_click(&rig.handle, &items, None, click(2, 0)), Outcome::Idle(Idle::EmptyCell));
        assert_eq!(left_click(&rig.handle, &items, None, click(0, 2)), Outcome::Idle(Idle::EmptyCell));
        assert_eq!(left_click(&rig.handle, &items, Some(5), click(10, 0)), Outcome::Idle(Idle::OutsideGrid));
        assert_eq!(left_click(&rig.handle, &items, Some(5), click(0, 4)), Outcome::Idle(Idle::OutsideGrid));
        assert_eq!(left_click(&rig.handle, &items, Some(5), PageClick { page: 9, x: 0, y: 0 }), Outcome::Idle(Idle::UnknownPage));
        assert_eq!(left_click(&rig.handle, &PageItems::empty(OTHER_PAGE), Some(5), click(0, 0)), Outcome::Idle(Idle::UnknownPage));
        assert!(rig.moves().is_empty());
    }

    #[test]
    fn ctrl_click_takes_the_first_free_cell_around_existing_items() {
        let mut rig = Rig::new();
        rig.accept();
        let tabs = active_tabs(&rig);
        let items = contents(vec![view(10, 0, 0, [2, 2]), view(11, 2, 0, [1, 1]), view(12, 4, 0, [1, 3])]);
        let one = sent(&ctrl_click_fit(&rig.handle, &tabs, &items, 50, [1, 1]));
        assert_eq!((one.guid, one.page, one.x, one.y, one.kind), (50, PAGE, 3, 0, SendKind::AutoFit));
        let tall = sent(&ctrl_click_fit(&rig.handle, &tabs, &items, 51, [1, 3]));
        assert_eq!((tall.x, tall.y), (3, 0), "column 3 is free for three rows");
        let wide = sent(&ctrl_click_fit(&rig.handle, &tabs, &items, 52, [2, 2]));
        assert_eq!((wide.x, wide.y), (5, 0));
        assert_eq!(rig.moves().iter().map(|m| (m.guid, m.slot, m.x, m.y)).collect::<Vec<_>>(), [(50, PAGE, 3, 0), (51, PAGE, 3, 0), (52, PAGE, 5, 0)]);
    }

    #[test]
    fn ctrl_click_on_a_full_page_or_an_oversized_item_sends_nothing() {
        let mut rig = Rig::new();
        rig.accept();
        let tabs = active_tabs(&rig);
        let full: Vec<ItemView> = (0..4).map(|row| view(20 + u32::from(row), 0, row, [10, 1])).collect();
        assert_eq!(ctrl_click_fit(&rig.handle, &tabs, &contents(full), 60, [1, 1]), Outcome::Idle(Idle::NoFit));
        let checker = contents(vec![view(1, 1, 0, [1, 1]), view(2, 0, 1, [1, 1]), view(3, 1, 2, [1, 1])]);
        assert_eq!(first_free(tabs.page(PAGE).unwrap(), &checker, [2, 2]), Some((2, 0)));
        assert_eq!(ctrl_click_fit(&rig.handle, &tabs, &contents(Vec::new()), 61, [11, 1]), Outcome::Idle(Idle::NoFit));
        assert_eq!(ctrl_click_fit(&rig.handle, &tabs, &contents(Vec::new()), 62, [1, 5]), Outcome::Idle(Idle::NoFit));
        assert!(rig.moves().is_empty());
    }

    impl Rig {
        /// One 16 x 16 backing page whose charm lease is the 10 x 6 rect at (2, 1).
        fn accept_lease(&mut self) {
            let entry = PageEntry { id: PAGE, cols: 16, rows: 16, name: "Charms".to_owned(), rects: vec![[2, 1, 10, 6]] };
            let frames = pages::layout_frames(&[pages::encode_page(&entry)]);
            self.recv(&pages::encode_welcome(Verdict::Accepted, frames.len() as u8, "1.0.0"));
            for frame in &frames {
                self.recv(frame);
            }
        }
    }

    #[test]
    fn a_leased_page_accepts_clicks_items_and_auto_fit_only_inside_its_lease() {
        let mut rig = Rig::new();
        rig.accept_lease();
        let tabs = active_tabs(&rig);
        let layout = tabs.page(PAGE).unwrap();
        assert_eq!(layout.visible(), CellRect::new(2, 1, 10, 6));
        let views = vec![view(1, 2, 1, [1, 1]), view(2, 0, 0, [1, 1]), view(3, 11, 1, [2, 1]), view(4, 11, 6, [1, 1]), view(5, 14, 14, [1, 1])];
        let items = PageItems::from_views(&rig.handle, PAGE, views);
        assert_eq!(items.items.iter().map(|i| i.id).collect::<Vec<_>>(), [1, 4], "storage outside the lease or straddling its edge is not projected");
        assert_eq!(left_click(&rig.handle, &items, Some(9), click(1, 1)), Outcome::Idle(Idle::OutsideGrid));
        assert_eq!(left_click(&rig.handle, &items, Some(9), click(12, 1)), Outcome::Idle(Idle::OutsideGrid));
        assert_eq!(left_click(&rig.handle, &items, Some(9), click(2, 7)), Outcome::Idle(Idle::OutsideGrid));
        let put = sent(&left_click(&rig.handle, &items, Some(9), click(11, 6)));
        assert_eq!((put.x, put.y, put.kind), (11, 6, SendKind::Put));
        assert_eq!(first_free(layout, &items, [1, 1]), Some((3, 1)), "the scan starts at the lease origin and skips its first item");
        assert_eq!(first_free(layout, &items, [10, 6]), None);
        assert_eq!(first_free(layout, &contents(Vec::new()), [10, 6]), Some((2, 1)));
        assert_eq!(first_free(layout, &contents(Vec::new()), [11, 1]), None, "wider than the lease");
    }

    #[test]
    fn panel_items_for_selects_hd_or_classic_art_by_mode() {
        let classic = d2r_ui::assets::UiMode::classic(
            d2r_ui::draw::Rect::new(240., 0., 1440., 1080.),
            d2r_ui::assets::UiMode::CLASSIC_REF_SIZE,
        );
        let item = ItemView {
            art: Some("data/hd/global/ui/items/misc/charm/charm_small.sprite".into()),
            classic_art: Some("data/global/items/invch1.dc6".into()),
            ..view(30, 0, 0, [1, 1])
        };
        let page = contents(vec![item]);
        assert_eq!(page.panel_items()[0].icon, Some("items/misc/charm/charm_small"));
        assert_eq!(page.panel_items_for(d2r_ui::assets::UiMode::Hd)[0].icon, Some("items/misc/charm/charm_small"));
        assert_eq!(page.panel_items_for(classic)[0].icon, Some("data/global/items/invch1"));
    }

    #[test]
    fn ctrl_click_with_the_backpack_tab_active_does_nothing() {
        let mut rig = Rig::new();
        rig.accept();
        let mut tabs = active_tabs(&rig);
        tabs.select_backpack();
        assert_eq!(ctrl_click_fit(&rig.handle, &tabs, &contents(Vec::new()), 70, [1, 1]), Outcome::Idle(Idle::BackpackActive));
        assert!(rig.moves().is_empty());
    }
}
