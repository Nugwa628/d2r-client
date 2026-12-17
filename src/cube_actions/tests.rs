//! End-to-end cube moves: the server's open (0x77 21) -> the guard's open page -> the published
//! cube view (`crate::cube_view`) -> a panel move built from that view -> the planner and the one item sequencer
//! (`InventoryActions::on_cube_move` / `on_cube_cursor_place`) -> the server's item packets -> the rebuilt view; then
//! the rejections and the close (client 0x4F 23). Also check the Transmute button (client 0x4F 24) in one fixture,
//! a transmute that changes the cube and one that the server leaves unanswered (no valid recipe).
//!
//! Synthetic 1.14d packets and a small catalog use the installed column layout and sizes (weapons `hax` 1 x 3,
//! armor `cap` 2 x 2, misc `box` 2 x 2). The installed `SERVER_GRID` is 3 x 4.

use super::*;
use crate::cube_view::CubeViews;
use crate::inventory_actions::{Ended, EquipRefusal, InventoryActions, Rejected, Request, Step};
use crate::presentation::CubeView;
use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMS_JSON, ItemCatalog, MISC, STRING_FILES, WEAPONS};
use d2r_ui::horadric_cube_panel::SERVER_GRID;
use d2_gs::cube_commands::{CubeCommand, CubeFacts, CubeRefusal, CubeSession, UPDATEUI_CLOSETRADE, UPDATEUI_OPENCUBE};
use d2_gs::d2gs::WorldEvent;
use d2_gs::item_commands::{CONFIRM_TIMEOUT_MS, Cursor, EVENT_CANT_DO_THAT, SoundCue};
use d2_items::items::{
    BodyLoc as WireLoc, InvPage, ItemAction, ItemBase, ItemBits, ItemCode as WireCode, ItemFlags, ItemLocation, ItemMode, ItemOwner, ItemPacket,
    ItemStop,
};
use std::collections::HashMap;
use std::sync::Arc;

struct Files(HashMap<&'static str, String>);

impl CatalogFiles for Files {
    fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
        self.0.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
    }
    fn contains(&self, _: &str) -> bool {
        false
    }
}

const ME: u32 = 1;
const AXE: u32 = 10; // 1 x 3, cube 0,0
const CAP: u32 = 11; // 2 x 2, bag 0,0
const ODD: u32 = 12; // no catalog row
const THEIRS: u32 = 13; // another player's cap on a cube page
const BOX: u32 = 14; // the Horadric Cube (2 x 2), bag 4,0
const SECOND: u32 = 15; // a second axe (1 x 3)
const NONE: fn(u32) -> Result<(), EquipRefusal> = |_| Ok(());

fn catalog() -> Arc<ItemCatalog> {
    let mut f = HashMap::new();
    f.insert(WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\n".to_owned());
    f.insert(ARMOR, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nCap\thelm\tcap\tcap\t2\t2\tinvcap\n".to_owned());
    f.insert(MISC, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nHoradric Cube\tbox\tbox\tbox\t2\t2\tinvbox\n".to_owned());
    f.insert(ITEMS_JSON, "[]".to_owned());
    f.insert(STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"cap","enUS":"Cap"},{"Key":"box","enUS":"Horadric Cube"}]"#.to_owned());
    Arc::new(ItemCatalog::load(&Files(f), "enUS"))
}

fn packet(opcode: u8, action: ItemAction, id: u32, code: &[u8; 4], mode: ItemMode, at: ItemLocation) -> ItemPacket {
    let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM;
    let owner = (opcode == 0x9d).then_some(ItemOwner { unit_type: 0, unit_id: if id == THEIRS { 9 } else { ME } });
    let item = ItemBits {
        flags: Some(ItemFlags(flags)),
        format: Some(101),
        mode: Some(mode),
        location: Some(at),
        base: Some(ItemBase::Code(WireCode(*code))),
        stop: Some(ItemStop::Tables),
        ..ItemBits::default()
    };
    ItemPacket { opcode, action, length: 0, component: 0, item_id: id, owner, item }
}
fn stored(x: u8, y: u8, page: InvPage) -> ItemLocation {
    ItemLocation::Stored { body_loc: WireLoc::None, x, y, page: Some(page) }
}

/// The game state owner's pieces for the cube (play.rs): item state, the sequencer, the cube session, its views and
/// the close and Transmute buttons. Each server packet reaches both the item state and the sequencer.
struct Game {
    items: LiveItems,
    actions: InventoryActions,
    session: CubeSession,
    views: CubeViews,
    buttons: CubeButtons,
    stash_open: bool,
}

impl Game {
    fn new() -> Self {
        let mut items = LiveItems::new(Some(catalog()));
        items.set_player(ME);
        items.set_bag_size([10, 4]);
        let mut actions = InventoryActions::new();
        actions.set_player(ME);
        let mut g = Game { items, actions, session: CubeSession::default(), views: CubeViews::default(), buttons: CubeButtons::default(), stash_open: false };
        g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(0, 0, InvPage::Cube)));
        g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(0, 0, InvPage::Inventory)));
        g.server(packet(0x9c, ItemAction::PutInContainer, BOX, b"box ", ItemMode::Stored, stored(4, 0, InvPage::Inventory)));
        g.server(packet(0x9d, ItemAction::PutInContainer, THEIRS, b"cap ", ItemMode::Stored, stored(1, 2, InvPage::Cube)));
        g
    }
    fn server(&mut self, p: ItemPacket) -> Step {
        self.items.apply(&p);
        self.actions.on_world_event(&WorldEvent::Item(p), &self.items, 0)
    }
    /// play.rs `sync_stash_page`.
    fn sync(&mut self) {
        self.actions.set_open_page(open_page(self.stash_open, self.session.is_open()));
    }
    /// A parsed server 0x77 action (play.rs `TradeUi` arm).
    fn trade_ui(&mut self, action: u8) {
        self.session.on_trade_ui(action);
        self.sync();
    }
    /// play.rs `cube_facts` (no trade in this fixture; the belt is idle).
    fn facts(&self) -> CubeFacts {
        CubeButtons::facts(self.session.is_open(), false, self.actions.busy(), &self.items)
    }
    /// play.rs `Action::CubeTransmute`: the gate against the confirmed state, then the command to send.
    fn transmute(&mut self, now_ms: u64) -> Result<CubeCommand, CubeRefusal> {
        let f = self.facts();
        self.buttons.transmute(&f, &self.items, now_ms)
    }
    /// play.rs publish: the view armed by `CubeButtons::transmute_ready`.
    fn view(&mut self) -> Option<Arc<CubeView>> {
        let ready = self.buttons.transmute_ready(&self.facts());
        self.views.publish(&self.session, &mut self.items, ready)
    }
    /// The panel's move for `item_id` to `to`, its `from` taken from what the panels show: the published cube view, else
    /// the bag view's place.
    fn panel_move(&mut self, item_id: u32, to: CubePlace) -> CubeMove {
        let view = self.view().expect("the cube is published");
        let from = match view.items.iter().find(|i| i.id == item_id).map(|i| i.location) {
            Some(Location::Bag { column, row }) => CubePlace::Cube { column, row },
            Some(Location::Equipment(_)) => unreachable!("the cube view has no body locations"),
            None => CubePlace::Inventory(self.items.panel_location(self.items.get(item_id).expect("known")).expect("shown")),
        };
        CubeMove { item_id, from, to }
    }
    fn request(&mut self, m: CubeMove) -> Result<Step, Rejected> {
        self.actions.on_cube_move(m, &self.items, SERVER_GRID, 0, &NONE)
    }
    fn cursor_place(&mut self, item_id: u32, column: u8, row: u8) -> Result<Step, Rejected> {
        self.actions.on_cube_cursor_place(item_id, column, row, &self.items, SERVER_GRID, 0)
    }
    /// The published cube cells as (id, column, row).
    fn cube_cells(&mut self) -> Vec<(u32, u8, u8)> {
        let view = self.view().expect("the cube is published");
        let mut cells: Vec<(u32, u8, u8)> = view
            .items
            .iter()
            .filter_map(|i| match i.location {
                Location::Bag { column, row } => Some((i.id, column, row)),
                Location::Equipment(_) => None,
            })
            .collect();
        cells.sort_unstable();
        cells
    }
}

const fn cube(column: u8, row: u8) -> CubePlace {
    CubePlace::Cube { column, row }
}
const fn bag(column: u8, row: u8) -> CubePlace {
    CubePlace::Inventory(Location::Bag { column, row })
}
fn pick(id: u32) -> ItemCommand {
    ItemCommand::PickUpStoredItem { item: ItemGuid(id) }
}
fn to_cube(id: u32, x: u32, y: u32) -> ItemCommand {
    ItemCommand::PlaceCursorItem { item: ItemGuid(id), cell: GridCell { x, y }, page: StoragePage::Cube }
}
fn to_bag(id: u32, x: u32, y: u32) -> ItemCommand {
    ItemCommand::PlaceCursorItem { item: ItemGuid(id), cell: GridCell { x, y }, page: StoragePage::Inventory }
}

#[test]
fn the_open_page_is_the_stash_first_else_the_cube() {
    assert_eq!(open_page(false, false), None);
    assert_eq!(open_page(false, true), Some(StoragePage::Cube));
    assert_eq!(open_page(true, false), Some(StoragePage::Stash));
    assert_eq!(open_page(true, true), Some(StoragePage::Stash), "one open page; the stash's own planner keeps it");
    assert_eq!(cube_place(ItemGuid(AXE), 2, 1), to_cube(AXE, 2, 1));
}

#[test]
fn cube_requests_wait_for_the_server_open() {
    let mut g = Game::new();
    let closed = Err(Rejected::Cube(CubeMoveRejected::CubeClosed));
    let m = CubeMove { item_id: CAP, from: bag(0, 0), to: cube(1, 0) };
    assert!(g.view().is_none(), "nothing is published before 0x77 21");
    assert_eq!(g.request(m), closed);
    g.trade_ui(16);
    assert_eq!(g.request(m), closed, "the stash's open is not the cube's");
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert!(g.view().is_some_and(|v| v.requests && v.transmute_ready), "opening the cube enables requests and its stored axe enables Transmute");
    g.stash_open = true;
    g.sync();
    assert_eq!(g.request(m), closed, "the stash holds the open page");
    g.stash_open = false;
    g.sync();
    assert_eq!(g.request(m).unwrap().send, Some(pick(CAP)));
    let again = CubeMove { item_id: AXE, from: cube(0, 0), to: bag(6, 0) };
    assert_eq!(g.request(again), Err(Rejected::Busy), "one item request at a time");
    assert_eq!(g.cursor_place(CAP, 1, 0), Err(Rejected::Busy));
}

#[test]
fn bag_to_cube_and_back_move_only_with_the_servers_packets() {
    let mut g = Game::new();
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert_eq!(g.cube_cells(), [(AXE, 0, 0)], "own cube page items only (the other player's cap is not shown)");

    // The bag cap into the cube beside the axe: 0x19, then 0x18 page 3.
    let m = g.panel_move(CAP, cube(1, 0));
    assert_eq!(m.from, bag(0, 0));
    assert_eq!(g.request(m).unwrap().send, Some(pick(CAP)));
    assert_eq!(g.cube_cells(), [(AXE, 0, 0)], "unchanged until the server answers");
    let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
    assert_eq!((s.send, s.cue), (Some(to_cube(CAP, 1, 0)), Some(SoundCue::PickUp)));
    let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 0, InvPage::Cube)));
    assert_eq!(s.cue, Some(SoundCue::Place));
    assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((Request::Cube(m), Ended::Done)));
    assert_eq!(g.items.get(CAP).unwrap().place, Place::Cube { x: 1, y: 0 });
    assert_eq!(g.cube_cells(), [(AXE, 0, 0), (CAP, 1, 0)], "the rebuilt view");

    // Within the cube: the cap's own cells do not block it.
    let m = g.panel_move(CAP, cube(1, 2));
    assert_eq!(m.from, cube(1, 0));
    assert_eq!(g.request(m).unwrap().send, Some(pick(CAP)));
    let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(1, 0, InvPage::Cube)));
    assert_eq!(s.send, Some(to_cube(CAP, 1, 2)));
    let _ = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 2, InvPage::Cube)));
    assert_eq!(g.cube_cells(), [(AXE, 0, 0), (CAP, 1, 2)]);

    // The axe back to the bag: 0x19, then 0x18 page 0.
    let m = g.panel_move(AXE, bag(6, 0));
    assert_eq!(g.request(m).unwrap().send, Some(pick(AXE)));
    let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Cube)));
    assert_eq!(s.send, Some(to_bag(AXE, 6, 0)));
    let s = g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(6, 0, InvPage::Inventory)));
    assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
    assert_eq!(g.items.get(AXE).unwrap().place, Place::Bag { x: 6, y: 0 });
    assert_eq!(g.cube_cells(), [(CAP, 1, 2)]);
}

#[test]
fn the_planner_rejects_before_anything_is_sent() {
    let mut g = Game::new();
    g.server(packet(0x9c, ItemAction::PutInContainer, ODD, b"zzz ", ItemMode::Stored, stored(9, 3, InvPage::Inventory)));
    let plan = |g: &Game, id, from, to| plan_cube_move(&g.items, CubeMove { item_id: id, from, to }, SERVER_GRID);
    use CubeMoveRejected as R;
    assert_eq!(plan(&g, CAP, bag(0, 0), bag(6, 0)), Err(R::NotACubeMove), "inventory moves are MoveItem");
    assert_eq!(plan(&g, 99, cube(0, 0), bag(6, 0)), Err(R::UnknownItem));
    assert_eq!(plan(&g, THEIRS, cube(1, 2), bag(6, 0)), Err(R::NotTheCharacters));
    assert_eq!(plan(&g, AXE, cube(1, 0), bag(6, 0)), Err(R::Stale), "the panel acted on an old view");
    assert_eq!(plan(&g, AXE, cube(0, 0), cube(0, 0)), Err(R::SameLocation));
    assert_eq!(plan(&g, ODD, bag(9, 3), cube(2, 3)), Err(R::UnknownSize), "no catalog row: no footprint to check");
    assert_eq!(plan(&g, BOX, bag(4, 0), cube(1, 0)), Err(R::TheCube), "the cube never goes into itself");
    assert_eq!(plan(&g, CAP, bag(0, 0), cube(2, 0)), Err(R::OutOfGrid), "2 wide at column 2 of 3");
    assert_eq!(plan(&g, AXE, cube(0, 0), cube(0, 2)), Err(R::OutOfGrid), "3 high at row 2 of 4");
    assert_eq!(plan(&g, CAP, bag(0, 0), cube(0, 2)), Err(R::Overlaps(AXE)), "the axe covers rows 0..3");
    assert_eq!(plan(&g, AXE, cube(0, 0), bag(1, 0)), Err(R::Bag(MoveRejected::Overlaps(CAP))));
    assert_eq!(plan(&g, AXE, cube(0, 0), bag(0, 2)), Err(R::Bag(MoveRejected::OutOfBag)));
    assert_eq!(plan(&g, AXE, cube(0, 0), CubePlace::Inventory(Location::Equipment(11))), Err(R::NoSuchSlot(11)));
    // the other player's cap is not in our cube: its cells do not block ours
    assert_eq!(plan(&g, CAP, bag(0, 0), cube(1, 2)), Ok(vec![pick(CAP), to_cube(CAP, 1, 2)]));
    // cube -> an empty body location: pick up, then equip (the equip gate applies)
    let rarm = CubePlace::Inventory(Location::Equipment(4));
    assert_eq!(plan(&g, AXE, cube(0, 0), rarm), Ok(vec![pick(AXE), ItemCommand::EquipCursorItem { item: ItemGuid(AXE), loc: BodyLoc::RightArm }]));
    // an own cube item of unknown size blocks every cube target
    g.server(packet(0x9c, ItemAction::PutInContainer, ODD, b"zzz ", ItemMode::Stored, stored(2, 3, InvPage::Cube)));
    assert_eq!(plan(&g, CAP, bag(0, 0), cube(1, 0)), Err(R::BlockerSizeUnknown(ODD)));
    // a confirmed cursor item blocks every move (it is placed first)
    g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
    assert_eq!(plan(&g, AXE, cube(0, 0), bag(6, 0)), Err(R::CursorBusy(CAP)));

    // The sequencer path refuses the same way and sends nothing; a refused equip gate keeps it local too.
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert_eq!(g.request(CubeMove { item_id: BOX, from: bag(4, 0), to: cube(1, 0) }), Err(Rejected::Cube(R::CursorBusy(CAP))));
    assert!(!g.actions.busy(), "nothing was sent");
}

#[test]
fn the_equip_gate_keeps_a_cube_to_body_move_local() {
    let mut g = Game::new();
    g.trade_ui(UPDATEUI_OPENCUBE);
    let rarm = CubePlace::Inventory(Location::Equipment(4));
    let refuse: &dyn Fn(u32) -> Result<(), EquipRefusal> = &|_| Err(EquipRefusal::StatsUnknown);
    let m = CubeMove { item_id: AXE, from: cube(0, 0), to: rarm };
    assert_eq!(g.actions.on_cube_move(m, &g.items, SERVER_GRID, 0, refuse), Err(Rejected::Equip { item_id: AXE, why: EquipRefusal::StatsUnknown }));
    assert!(!g.actions.busy());
}

#[test]
fn the_cursor_item_goes_into_the_cube_or_swaps_with_exactly_one_cube_item() {
    use CubeMoveRejected as R;
    // The cube itself on the cursor never goes to page 3.
    let mut g = Game::new();
    g.trade_ui(UPDATEUI_OPENCUBE);
    g.server(packet(0x9d, ItemAction::RemoveFromContainer, BOX, b"box ", ItemMode::OnCursor, stored(4, 0, InvPage::Inventory)));
    assert_eq!(g.cursor_place(BOX, 1, 0), Err(Rejected::Cube(R::TheCube)));
    assert!(!g.actions.busy());

    let mut g = Game::new();
    g.server(packet(0x9c, ItemAction::PutInContainer, SECOND, b"hax ", ItemMode::Stored, stored(8, 0, InvPage::Inventory)));
    // The bag cap is on the server's cursor (a bag pick-up answered).
    g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
    assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
    assert_eq!(g.cursor_place(CAP, 1, 0), Err(Rejected::Cube(R::CubeClosed)));
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert_eq!(g.cursor_place(AXE, 1, 0), Err(Rejected::Cube(R::Stale)), "not the recorded cursor item");
    assert_eq!(g.cursor_place(CAP, 2, 0), Err(Rejected::Cube(R::OutOfGrid)), "2 wide at column 2 of 3");

    // A free footprint: one 0x18 page 3; the item moves with the server's answer.
    let s = g.cursor_place(CAP, 1, 0).unwrap();
    assert_eq!((s.send, s.cue), (Some(to_cube(CAP, 1, 0)), None), "no cue before the answer");
    assert_eq!(g.cursor_place(CAP, 1, 0), Err(Rejected::Busy));
    let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 0, InvPage::Cube)));
    assert_eq!(s.cue, Some(SoundCue::Place));
    assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((Request::PlaceCursorInCube { item_id: CAP, column: 1, row: 0 }, Ended::Done)));
    assert_eq!(g.cube_cells(), [(AXE, 0, 0), (CAP, 1, 0)]);

    // The second axe over the cap only: one 0x1F; both SWAPINCONTAINER packets confirm it and the cap reaches the
    // cursor.
    g.server(packet(0x9d, ItemAction::RemoveFromContainer, SECOND, b"hax ", ItemMode::OnCursor, stored(8, 0, InvPage::Inventory)));
    let swap = ItemCommand::SwapCursorWithStored { cursor: ItemGuid(SECOND), stored: ItemGuid(CAP), cell: GridCell { x: 1, y: 1 } };
    let s = g.cursor_place(SECOND, 1, 1).unwrap();
    assert_eq!((s.send, s.cue), (Some(swap), None));
    let s = g.server(packet(0x9c, ItemAction::SwapInContainer, CAP, b"cap ", ItemMode::OnCursor, stored(1, 0, InvPage::Cube)));
    assert_eq!(s.report, None, "the first packet alone does not confirm it");
    let s = g.server(packet(0x9c, ItemAction::SwapInContainer, SECOND, b"hax ", ItemMode::Stored, stored(1, 1, InvPage::Cube)));
    assert_eq!(s.cue, Some(SoundCue::Place));
    assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((Request::PlaceCursorInCube { item_id: SECOND, column: 1, row: 1 }, Ended::Done)));
    assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
    assert_eq!(g.cube_cells(), [(AXE, 0, 0), (SECOND, 1, 1)]);

    // The cap over both axes: no command (the server refuses a failed 0x1F).
    assert_eq!(g.cursor_place(CAP, 0, 2), Err(Rejected::Cube(R::Overlaps(AXE))));
    assert!(!g.actions.busy(), "nothing was sent");
}

#[test]
fn a_failed_cube_place_restores_the_item_where_it_was() {
    let mut g = Game::new();
    g.trade_ui(UPDATEUI_OPENCUBE);
    // bag -> cube, refused with CANTDOTHAT: back to its bag cell
    let m = g.panel_move(CAP, cube(1, 0));
    let _ = g.request(m).unwrap();
    let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
    assert_eq!(s.send, Some(to_cube(CAP, 1, 0)));
    let s = g.actions.on_event_message(EVENT_CANT_DO_THAT, &g.items, 10);
    assert_eq!(s.send, Some(to_bag(CAP, 0, 0)), "back to its bag cell");
    let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(0, 0, InvPage::Inventory)));
    assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done), "the restore is done (the sequencer's rule)");
    assert_eq!(g.cube_cells(), [(AXE, 0, 0)]);

    // cube -> bag, never answered: back to its cube cell (page 3, still the open page)
    let m = g.panel_move(AXE, bag(6, 0));
    let _ = g.request(m).unwrap();
    let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Cube)));
    assert_eq!(s.send, Some(to_bag(AXE, 6, 0)));
    let s = g.actions.tick(&g.items, 20 + CONFIRM_TIMEOUT_MS);
    assert_eq!(s.send, Some(to_cube(AXE, 0, 0)), "back to its cube cell");
}

#[test]
fn deferred_cube_close_preserves_transmute_until_close_is_written() {
    let mut g = Game::new();
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert_eq!(g.transmute(100), Ok(CubeCommand::Transmute));
    let before = g.view().unwrap();
    let facts = g.facts();
    assert_eq!(g.buttons.prepare_close(&facts), Ok(CubeCommand::Close));
    g.session.defer_close(before.opened);
    let retry = g.view().unwrap();
    assert_eq!(retry.opened, before.opened);
    assert_eq!(retry.close_deferrals, before.close_deferrals.wrapping_add(1));
    assert!(!retry.transmute_ready && g.buttons.pending());
    assert_eq!(g.transmute(101), Err(CubeRefusal::AwaitingConfirmation));
    assert_eq!(g.buttons.tick(true, &g.items, 102), None);
    assert_eq!(g.buttons.prepare_close(&g.facts()), Ok(CubeCommand::Close));
    g.buttons.close_written();
    g.session.close();
    g.sync();
    assert!(!g.buttons.pending() && g.view().is_none());
    assert_eq!(g.buttons.tick(false, &g.items, 100 + CONFIRM_TIMEOUT_MS), None);
    g.trade_ui(UPDATEUI_OPENCUBE);
    let next = g.view().unwrap();
    assert_ne!(next.opened, before.opened);
    assert!(next.transmute_ready);
    g.session.defer_close(before.opened);
    assert!(Arc::ptr_eq(&next, &g.view().unwrap()));
}

#[test]
fn closing_sends_button_23_and_takes_the_cube_page_from_the_guard() {
    let mut g = Game::new();
    // No server open: the close is not sent (a button would abort the client under another interaction).
    let f = g.facts();
    assert!(g.buttons.close(&f).is_err());
    g.trade_ui(UPDATEUI_OPENCUBE);
    let opened = g.view().unwrap().opened;

    // play.rs `Action::CloseCube`: the gate, client 0x4F 23, then the session closes and the open page follows.
    let f = g.facts();
    let command = g.buttons.close(&f).unwrap();
    assert_eq!(command, CubeCommand::Close);
    assert_eq!(command.encode(), [0x4f, 23, 0, 0, 0, 0, 0]);
    g.session.close();
    g.sync();
    assert!(g.view().is_none(), "the snapshot drops the cube");
    let m = CubeMove { item_id: CAP, from: bag(0, 0), to: cube(1, 0) };
    assert_eq!(g.request(m), Err(Rejected::Cube(CubeMoveRejected::CubeClosed)));
    assert_eq!(g.cursor_place(CAP, 1, 0), Err(Rejected::Cube(CubeMoveRejected::CubeClosed)));

    // The server's own end (0x77 12) closes it too; the next 21 is a new open.
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert_eq!(g.view().unwrap().opened, opened + 1, "a new server open reopens a locally closed panel");
    g.trade_ui(UPDATEUI_CLOSETRADE);
    assert!(g.view().is_none());
    assert_eq!(g.request(m), Err(Rejected::Cube(CubeMoveRejected::CubeClosed)));
}

/// Simulate a successful transmute (one axe becomes a cap) and an invalid recipe with no reply.
/// The synthetic success response models 1.14d behaviour. D2R parity is unconfirmed.
/// - Each input leaves the cube via 0x9D action 5 with the removal flag (0x20).
/// - The server's 0x2C unit event 4 plays `cursor_convert_item` in 2D.
/// - Outputs arrive on page 3 in synthetic item packets as in [`Game::new`].
/// With no reply, the client relies on its confirmation timeout.
#[test]
fn transmute_success_and_no_valid_recipe() {
    use crate::item_sounds::{UnitEventSound, unit_event_sound};
    use d2r_audio::items::CueAt;
    const OUT: u32 = 16;
    let mut g = Game::new();

    // Gates from the confirmed state: no server open, a trade, a waiting item request.
    assert!(g.view().is_none());
    assert_eq!(g.transmute(0), Err(CubeRefusal::Closed));
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert!(g.view().unwrap().transmute_ready, "open, an own cube item, nothing waiting");
    let f = g.facts();
    assert_eq!(f.items, Some(1), "own page 3 items only (another player's cube item is not counted)");
    assert!(!g.buttons.transmute_ready(&CubeFacts { trading: true, ..f }));
    assert!(!g.buttons.transmute_ready(&CubeFacts { item_pending: true, ..f }));
    assert_eq!(g.buttons.clone().transmute(&CubeFacts { item_pending: true, ..f }, &g.items, 0), Err(CubeRefusal::ItemPending));

    // Success. The armed click (presenter `Action::CubeTransmute`) -> play.rs: client 0x4F 24.
    let command = g.transmute(1_000).unwrap();
    assert_eq!(command, CubeCommand::Transmute);
    assert_eq!(command.encode(), [0x4f, 24, 0, 0, 0, 0, 0]);
    assert!(g.buttons.pending() && !g.view().unwrap().transmute_ready, "one transmute at a time");
    assert_eq!(g.transmute(1_001), Err(CubeRefusal::AwaitingConfirmation));
    assert_eq!(g.buttons.tick(true, &g.items, 1_500), None, "nothing changed yet");
    // A 0x9D removal fixture needs only the header and flags word to remove a known cube input.
    let mut consumed = vec![0x9d, ItemAction::RemoveFromContainer.raw(), 17, 0];
    consumed.extend(AXE.to_le_bytes());
    consumed.push(0); // player owner
    consumed.extend(ME.to_le_bytes());
    consumed.extend((ItemFlags::ITEM | ItemFlags::REMOVED_FROM_CONTAINER).to_le_bytes());
    let (item, len) = d2_items::items::decode_item_packet(&consumed).unwrap().unwrap();
    assert_eq!(len, consumed.len());
    g.server(item);
    assert!(g.items.get(AXE).is_none(), "the consumed input leaves the item state");
    assert_eq!(
        unit_event_sound(4, None),
        Some(UnitEventSound::Row { sound: "cursor_convert_item", at: CueAt::Ui }),
        "the server's 0x2C event 4 is the only sound"
    );
    g.server(packet(0x9c, ItemAction::PutInContainer, OUT, b"cap ", ItemMode::Stored, stored(0, 0, InvPage::Cube)));
    assert_eq!(g.buttons.tick(true, &g.items, 1_600), Some(TransmuteEnd::Transmuted));
    assert_eq!(g.cube_cells(), vec![(OUT, 0, 0)], "the panel shows the server's items only");
    assert!(!g.buttons.pending() && g.view().unwrap().transmute_ready, "armed again");

    // No valid recipe: the server stays silent; the cube is unchanged and the button is armed again.
    let before = g.cube_cells();
    g.transmute(5_000).unwrap();
    assert_eq!(g.buttons.tick(true, &g.items, 5_000 + CONFIRM_TIMEOUT_MS - 1), None);
    assert_eq!(g.buttons.tick(true, &g.items, 5_000 + CONFIRM_TIMEOUT_MS), Some(TransmuteEnd::NoRecipe));
    assert_eq!(g.cube_cells(), before);
    assert!(g.view().unwrap().transmute_ready);

    // The server's close (0x77 12) while a transmute waits ends it; an empty own cube is never armed.
    g.transmute(9_000).unwrap();
    g.trade_ui(UPDATEUI_CLOSETRADE);
    assert_eq!(g.buttons.tick(g.session.is_open(), &g.items, 9_001), Some(TransmuteEnd::CubeClosed));
    assert!(!g.buttons.pending());
    g.trade_ui(UPDATEUI_OPENCUBE);
    g.items.remove(OUT);
    assert!(!g.view().unwrap().transmute_ready);
    assert_eq!(g.transmute(10_000), Err(CubeRefusal::Empty));
}

#[test]
fn polished_transmute_cooldown_and_stash_to_cube_open_handoff() {
    use d2_gs::cube_commands::{TRANSMUTE_SILENT_TIMEOUT_MS, UPDATEUI_CLOSESTASH};
    let mut g = Game::new();
    // Stash open holds the storage page until the server closes stash (0x77 17) and opens Cube (0x77 21).
    g.stash_open = true;
    g.sync();
    assert_eq!(open_page(g.stash_open, g.session.is_open()), Some(StoragePage::Stash));
    g.stash_open = false;
    g.trade_ui(UPDATEUI_CLOSESTASH);
    g.trade_ui(UPDATEUI_OPENCUBE);
    assert_eq!(open_page(g.stash_open, g.session.is_open()), Some(StoragePage::Cube));

    // Tighter silent-refusal cooldown blocks double-transmute until TRANSMUTE_SILENT_TIMEOUT_MS elapses.
    let facts = g.facts();
    assert_eq!(g.buttons.transmute_polished(&facts, &g.items, 2_000, true), Ok(CubeCommand::Transmute));
    assert!(!g.buttons.transmute_ready(&facts));
    assert_eq!(g.buttons.transmute_polished(&facts, &g.items, 2_500, true), Err(CubeRefusal::AwaitingConfirmation));
    assert_eq!(g.buttons.tick(true, &g.items, 2_000 + TRANSMUTE_SILENT_TIMEOUT_MS - 1), None);
    assert_eq!(g.buttons.tick(true, &g.items, 2_000 + TRANSMUTE_SILENT_TIMEOUT_MS), Some(TransmuteEnd::NoRecipe));
    assert!(g.buttons.transmute_ready(&g.facts()));
}

#[test]
fn embedded_stash_cube_moves_cursor_place_and_transmute_work_while_stash_holds_open_page() {
    use d2_gs::item_commands::GridCell;
    let mut g = Game::new();
    g.stash_open = true;
    g.sync();
    g.actions.set_stash_cube_open(true);
    assert_eq!(open_page(g.stash_open, g.session.is_open()), Some(StoragePage::Stash));

    // Embedded view publishes own cube items and caches by revision, open id, and arming.
    let v1 = g.views.publish_embedded(1, &mut g.items, true);
    let v2 = g.views.publish_embedded(1, &mut g.items, true);
    assert!(Arc::ptr_eq(&v1, &v2) && v1.items.len() == 1 && v1.transmute_ready);

    // Bag -> Cube move succeeds while open_page stays Stash.
    let move_in = CubeMove {
        item_id: CAP,
        from: CubePlace::Inventory(Location::Bag { column: 0, row: 0 }),
        to: CubePlace::Cube { column: 1, row: 0 },
    };
    let step1 = g.request(move_in).expect("bag -> embedded cube starts");
    assert_eq!(step1.send, Some(ItemCommand::PickUpStoredItem { item: ItemGuid(CAP) }));
    let step2 = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
    assert_eq!(
        step2.send,
        Some(ItemCommand::PlaceCursorItem { item: ItemGuid(CAP), cell: GridCell { x: 1, y: 0 }, page: StoragePage::Cube })
    );
    let done = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 0, InvPage::Cube)));
    assert!(done.report.is_some());

    // Server cursor -> embedded Cube page 3 place also succeeds while Stash holds open_page.
    g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(1, 0, InvPage::Cube)));
    let place = g.cursor_place(CAP, 1, 2).expect("cursor -> embedded cube");
    assert_eq!(
        place.send,
        Some(ItemCommand::PlaceCursorItem { item: ItemGuid(CAP), cell: GridCell { x: 1, y: 2 }, page: StoragePage::Cube })
    );
    g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 2, InvPage::Cube)));

    // Transmute arms and completes against embedded stash cube state without standalone cube open.
    let facts = CubeButtons::facts(true, false, g.actions.busy(), &g.items);
    assert_eq!(g.buttons.transmute(&facts, &g.items, 1_000), Ok(CubeCommand::Transmute));
    g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 2, InvPage::Cube)));
    g.items.remove(CAP);
    assert_eq!(g.buttons.tick(true, &g.items, 1_100), Some(TransmuteEnd::Transmuted));
}
