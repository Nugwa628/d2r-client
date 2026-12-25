use super::super::named::*;
use super::*;
use crate::mods::stash_send::{SendError, StashSend};
use crate::mods::stash_tabs::{RequestError, StashTabsHandle};
use d2r_ui::inventory::SendToStash;
use d2r_ui::stash_tabs::{NamedTab, StripTab, TabsEvent};
use std::cell::{Cell, RefCell};

fn named(tab: u16, name: &str, allow: &[&str], deny: &[&str]) -> NamedTab {
    NamedTab {
        tab,
        page: 8 + tab,
        w: 10,
        h: 4,
        name: name.into(),
        allow: allow.iter().map(|s| s.to_string()).collect(),
        deny: deny.iter().map(|s| s.to_string()).collect(),
    }
}

fn lists() -> Vec<NamedTab> {
    vec![named(3, "Gems", &["gem", "rune"], &[]), named(4, "Charms", &[], &["key"]), named(5, "Open", &[], &[])]
}

fn named_fixture() -> (Snapshot, StashPanel) {
    let (snapshot, mut panel) = fixture();
    assert!(sync_named_tabs(&mut panel.tabs, lists()));
    (snapshot, panel)
}

#[derive(Default)]
struct FakeTabs {
    switches: RefCell<Vec<u8>>,
    moves: RefCell<Vec<(u32, u8, u8, u8)>>,
    refuse: Cell<bool>,
}

impl TabsPort for FakeTabs {
    fn switch(&self, tab: u8) -> Result<(), RequestError> {
        if self.refuse.get() {
            return Err(RequestError::NotAccepted);
        }
        self.switches.borrow_mut().push(tab);
        Ok(())
    }

    fn request_move(&self, guid: u32, tab: u8, x: u8, y: u8) -> Result<u32, RequestError> {
        if self.refuse.get() {
            return Err(RequestError::UnknownTab(tab));
        }
        let mut moves = self.moves.borrow_mut();
        moves.push((guid, tab, x, y));
        Ok(moves.len() as u32)
    }
}

struct FakeSend {
    available: bool,
    result: Result<(), SendError>,
    sent: RefCell<Vec<(u32, u8)>>,
    pages: Vec<u8>,
    codes: Vec<String>,
}

impl FakeSend {
    fn new(available: bool) -> Self {
        Self { available, result: Ok(()), sent: RefCell::default(), pages: Vec::new(), codes: Vec::new() }
    }
}

impl SendPort for FakeSend {
    fn available(&self) -> bool {
        self.available
    }

    fn send(&self, guid: u32, tab: u8) -> Result<(), SendError> {
        self.result.clone()?;
        self.sent.borrow_mut().push((guid, tab));
        Ok(())
    }

    fn stackable_pages(&self) -> Vec<u8> {
        self.pages.clone()
    }

    fn has_code_rules(&self) -> bool {
        !self.codes.is_empty()
    }

    fn is_stackable_code(&self, code: &str) -> bool {
        self.codes.iter().any(|c| c.eq_ignore_ascii_case(code.trim()))
    }
}

fn drop_on(column: u8, row: u8) -> StashMove {
    StashMove {
        item_id: 3,
        from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }),
        to: StashPlace::Stash { column, row },
    }
}

fn strip_index_of(tabs: &StashTabs, wanted: usize) -> usize {
    tabs.strip_tabs().iter().position(|t| *t == StripTab::Named(wanted)).unwrap()
}

#[test]
fn named_tabs_follow_the_stock_tabs_on_the_strip() {
    let (_, mut panel) = fixture();
    let stock = panel.tabs.strip_tabs();
    assert!(stock.iter().all(|t| matches!(t, StripTab::Fixed(_))));
    assert!(sync_named_tabs(&mut panel.tabs, lists()));
    let strip = panel.tabs.strip_tabs();
    assert_eq!(&strip[..stock.len()], &stock[..]);
    assert_eq!(&strip[stock.len()..], &[StripTab::Named(0), StripTab::Named(1), StripTab::Named(2)]);
    assert!(!sync_named_tabs(&mut panel.tabs, lists()), "an unchanged list is not a change");
    assert_eq!(panel.tabs.named_tabs().iter().map(|t| t.tab).collect::<Vec<_>>(), [3, 4, 5]);
}

#[test]
fn chosen_named_tab_follows_its_server_number_and_falls_back_to_personal() {
    let (_, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(1));
    let mut reordered = lists();
    reordered.swap(0, 1);
    assert!(sync_named_tabs(&mut panel.tabs, reordered));
    assert_eq!(panel.tabs.selected_named().map(|t| t.tab), Some(4));
    let mut dropped = lists();
    dropped.remove(1);
    assert!(sync_named_tabs(&mut panel.tabs, dropped));
    assert!(panel.tabs.selected_named().is_none());
    assert_eq!(panel.tabs.tab(), PERSONAL);
    assert!(sync_named_tabs(&mut panel.tabs, Vec::new()));
    assert!(panel.tabs.named_tabs().is_empty());
}

#[test]
fn clicking_a_named_tab_switches_it_on_the_server() {
    let (_, mut panel) = named_fixture();
    let port = FakeTabs::default();
    assert!(panel.tabs.select_named(1));
    assert_eq!(switch_named(&panel.tabs, TabsEvent::NamedTab(1), &port), Some(Ok(())));
    assert_eq!(*port.switches.borrow(), [4]);
    for stock in [TabsEvent::SelectTab(SHARED), TabsEvent::SharedPage(1)] {
        assert_eq!(switch_named(&panel.tabs, stock, &port), None, "stock events keep their own path");
    }
    assert_eq!(*port.switches.borrow(), [4]);
    assert_eq!(switch_named(&panel.tabs, TabsEvent::NamedTab(9), &port), Some(Err(NamedError::NoSuchTab(9))));
    port.refuse.set(true);
    assert_eq!(
        switch_named(&panel.tabs, TabsEvent::NamedTab(0), &port),
        Some(Err(NamedError::Request(RequestError::NotAccepted)))
    );
    let mut wide = lists();
    wide[0].tab = 300;
    panel.tabs.set_named_tabs(wide);
    assert_eq!(switch_named(&panel.tabs, TabsEvent::NamedTab(0), &port), Some(Err(NamedError::TabOutOfRange(300))));
}

#[test]
fn requests_without_an_accepted_handshake_report_it() {
    let (snapshot, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(0));
    let handle = StashTabsHandle::new();
    let not_accepted = Err(NamedError::Request(RequestError::NotAccepted));
    assert_eq!(switch_named(&panel.tabs, TabsEvent::NamedTab(0), &handle), Some(not_accepted.clone()));
    let planned = NamedTarget::current(&snapshot, &panel).unwrap().plan_move(&snapshot, drop_on(0, 0), None).unwrap();
    assert_eq!(planned.send(&handle), not_accepted.map(|()| 0));
}

#[test]
fn stock_pages_keep_the_stock_stash_actions() {
    let (snapshot, panel) = named_fixture();
    let Some(MoveRoute::Stock(target)) = MoveRoute::current(&snapshot, &panel) else { panic!("shared page is a stock route") };
    assert_eq!(target.view, (SHARED, 1));
    assert_eq!(
        target.movement(&snapshot, drop_on(0, 0)),
        expected(Request::Move {
            from: Slot { tab: Tab::Backpack, x: 0, y: 0 },
            to: Slot { tab: Tab::Shared(1), x: 0, y: 0 },
            count: 0,
        })
    );
    let mut personal = panel;
    assert!(personal.tabs.select(PERSONAL));
    assert!(matches!(MoveRoute::current(&snapshot, &personal), Some(MoveRoute::Stock(t)) if t.view == (PERSONAL, 0)));
}

#[test]
fn a_chosen_named_tab_routes_to_request_move_never_to_a_stock_action() {
    let (snapshot, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(0));
    assert_eq!(Target::current(&snapshot, &panel), None, "the stock target is closed while a named tab is chosen");
    let Some(MoveRoute::Named(target)) = MoveRoute::current(&snapshot, &panel) else { panic!("named tab is a named route") };
    assert_eq!(target.tab().name, "Gems");
    let planned = target.plan_move(&snapshot, drop_on(2, 1), None).unwrap();
    assert_eq!(planned, NamedMove { guid: 3, tab: 3, x: 2, y: 1 });
    let port = FakeTabs::default();
    assert_eq!(planned.send(&port), Ok(1));
    assert_eq!(*port.moves.borrow(), [(3, 3, 2, 1)]);
    port.refuse.set(true);
    assert_eq!(planned.send(&port), Err(NamedError::Request(RequestError::UnknownTab(3))));
    panel.set_open(false);
    assert_eq!(MoveRoute::current(&snapshot, &panel), None);
}

#[test]
fn named_move_is_checked_against_the_grid_the_source_and_the_open() {
    let (mut snapshot, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(1));
    let target = NamedTarget::current(&snapshot, &panel).unwrap();
    assert!(target.plan_move(&snapshot, drop_on(9, 3), None).is_ok());
    assert_eq!(target.plan_move(&snapshot, drop_on(10, 0), None), Err(MoveRefusal::OutOfBounds));
    assert_eq!(target.plan_move(&snapshot, drop_on(0, 4), None), Err(MoveRefusal::OutOfBounds));
    Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0].size = [2, 1];
    assert_eq!(target.plan_move(&snapshot, drop_on(9, 0), None), Err(MoveRefusal::OutOfBounds), "the footprint must fit");
    assert!(target.plan_move(&snapshot, drop_on(8, 0), None).is_ok());
    let from_stash = StashMove { from: StashPlace::Stash { column: 1, row: 1 }, ..drop_on(0, 0) };
    assert_eq!(target.plan_move(&snapshot, from_stash, None), Err(MoveRefusal::NotBagToStash));
    let to_bag = StashMove { to: StashPlace::Inventory(Location::Bag { column: 1, row: 1 }), ..drop_on(0, 0) };
    assert_eq!(target.plan_move(&snapshot, to_bag, None), Err(MoveRefusal::NotBagToStash));
    let wrong_id = StashMove { item_id: 99, ..drop_on(0, 0) };
    assert_eq!(target.plan_move(&snapshot, wrong_id, None), Err(MoveRefusal::ItemMissing));
    let wrong_cell = StashMove { from: StashPlace::Inventory(Location::Bag { column: 5, row: 0 }), ..drop_on(0, 0) };
    assert_eq!(target.plan_move(&snapshot, wrong_cell, None), Err(MoveRefusal::ItemMissing));
    Arc::make_mut(snapshot.stash.as_mut().unwrap()).opened += 1;
    assert_eq!(target.plan_move(&snapshot, drop_on(0, 0), None), Err(MoveRefusal::Stale));
    snapshot.stash = None;
    assert_eq!(target.plan_move(&snapshot, drop_on(0, 0), None), Err(MoveRefusal::Stale));
    assert_eq!(NamedTarget::current(&snapshot, &panel), None, "no open stash, no named target");
}

#[test]
fn named_move_pre_checks_the_filter_but_only_when_the_item_types_are_known() {
    let (snapshot, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(0));
    let gems = NamedTarget::current(&snapshot, &panel).unwrap();
    assert!(gems.plan_move(&snapshot, drop_on(0, 0), Some(&["gema", "gem"])).is_ok());
    assert_eq!(gems.plan_move(&snapshot, drop_on(0, 0), Some(&["weap", "swor"])), Err(MoveRefusal::Filtered));
    assert!(gems.plan_move(&snapshot, drop_on(0, 0), None).is_ok(), "unknown types: the server decides");
    assert!(panel.tabs.select_named(1));
    let charms = NamedTarget::current(&snapshot, &panel).unwrap();
    assert!(charms.plan_move(&snapshot, drop_on(0, 0), Some(&["misc", "char"])).is_ok());
    assert_eq!(charms.plan_move(&snapshot, drop_on(0, 0), Some(&["misc", "key"])), Err(MoveRefusal::Filtered));
}

#[test]
fn named_tab_hover_hint_lists_allow_and_deny() {
    let (_, panel) = named_fixture();
    let tabs = &panel.tabs;
    assert_eq!(hover_hint(tabs, 0, None).as_deref(), Some("Allow: gem, rune"));
    assert_eq!(hover_hint(tabs, 1, None).as_deref(), Some("Deny: key"));
    assert_eq!(hover_hint(tabs, 2, None), None, "an unrestricted tab has no hint");
    assert_eq!(hover_hint(tabs, 7, None), None);
    let mut both = lists();
    both[2] = named(5, "Mixed", &["weap"], &["swor"]);
    let mut tabs = tabs.clone();
    tabs.set_named_tabs(both);
    assert_eq!(hover_hint(&tabs, 2, None).as_deref(), Some("Allow: weap\nDeny: swor"));
}

#[test]
fn hover_hint_flags_a_carried_item_the_filter_refuses() {
    let (_, panel) = named_fixture();
    let tabs = &panel.tabs;
    assert_eq!(hover_hint(tabs, 0, Some(&["gem"])).as_deref(), Some("Allow: gem, rune"));
    assert_eq!(
        hover_hint(tabs, 0, Some(&["weap"])).as_deref(),
        Some("Allow: gem, rune\nThis tab does not accept that item.")
    );
    assert_eq!(hover_hint(tabs, 1, Some(&["key"])).as_deref(), Some("Deny: key\nThis tab does not accept that item."));
    assert_eq!(hover_hint(tabs, 2, Some(&["key"])), None);
}

#[test]
fn send_to_stash_uses_the_chosen_named_tab() {
    let (snapshot, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(1));
    let port = FakeSend::new(true);
    let request = SendToStash { item: 3, tab: 0 };
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, request, None, &port), Ok((3, 12)));
    assert_eq!(*port.sent.borrow(), [(3, 12)], "the chosen tab wins over the request's index and sends its backing page");
}

#[test]
fn send_to_stash_without_a_chosen_tab_resolves_the_requests_strip_index() {
    let (snapshot, panel) = named_fixture();
    let port = FakeSend::new(true);
    let charms = SendToStash { item: 3, tab: strip_index_of(&panel.tabs, 1) };
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, charms, None, &port), Ok((3, 12)));
    for stock in [PERSONAL, SHARED] {
        let request = SendToStash { item: 3, tab: stock };
        assert_eq!(send_to_stash(&snapshot, &panel.tabs, request, None, &port), Err(SendRefusal::NoNamedTab));
    }
    let past_the_strip = SendToStash { item: 3, tab: 99 };
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, past_the_strip, None, &port), Err(SendRefusal::NoNamedTab));
    assert_eq!(*port.sent.borrow(), [(3, 12)], "refusals send nothing");
}

#[test]
fn send_to_stash_needs_the_package_the_item_and_a_passing_filter() {
    use crate::mods::stash_send::TAB_MATERIALS;

    let (snapshot, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(0));
    let request = SendToStash { item: 3, tab: 0 };
    let down = FakeSend::new(false);
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, request, None, &down),
        Err(SendRefusal::Send(SendError::Unavailable))
    );
    let port = FakeSend::new(true);
    let gone = SendToStash { item: 42, tab: 0 };
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, gone, None, &port), Err(SendRefusal::ItemNotInBag));
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, request, Some(&["weap"]), &port), Err(SendRefusal::Filtered));
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, request, Some(&["gem"]), &port), Ok((3, 11)));
    let mut wide = lists();
    wide[0].page = 256;
    panel.tabs.set_named_tabs(wide);
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, request, None, &port), Err(SendRefusal::TabOutOfRange(256)));
    let mut sentinel = lists();
    sentinel[0].page = u16::from(TAB_MATERIALS);
    panel.tabs.set_named_tabs(sentinel);
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, request, None, &port),
        Err(SendRefusal::TabOutOfRange(u16::from(TAB_MATERIALS)))
    );
    assert_eq!(*port.sent.borrow(), [(3, 11)]);
}

#[test]
fn send_errors_reach_the_caller_and_the_real_handle_is_unavailable_until_enabled() {
    let (snapshot, mut panel) = named_fixture();
    assert!(panel.tabs.select_named(0));
    let request = SendToStash { item: 3, tab: 0 };
    let limited = FakeSend { result: Err(SendError::RateLimited), ..FakeSend::new(true) };
    let error = send_to_stash(&snapshot, &panel.tabs, request, None, &limited).unwrap_err();
    assert_eq!(error, SendRefusal::Send(SendError::RateLimited));
    assert_eq!(error.to_string(), "Too many send requests, wait a moment.");
    let real = StashSend::new();
    assert!(!SendPort::available(&real));
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, request, None, &real),
        Err(SendRefusal::Send(SendError::Unavailable))
    );
}

#[test]
fn send_all_to_stash_routes_eligible_bag_items_by_code_and_tab_filter() {
    use crate::mods::stash_send::TAB_MATERIALS;

    let mut panel = StashPanel::default();
    assert!(!panel.is_open(), "bulk send works while stash is closed");
    assert!(sync_named_tabs(
        &mut panel.tabs,
        vec![
            NamedTab { tab: 0, page: 3, ..named(0, "Supplies", &["thng", "poti"], &[]) },
            NamedTab { tab: 1, page: 4, ..named(1, "Orbs", &["orbt"], &[]) },
        ],
    ));
    let mut bag_rune = item(9, 0, 0);
    bag_rune.hover.base_code = Some("r01".into());
    let mut bag_elixir = item(10, 1, 0);
    bag_elixir.hover.base_code = Some("el1".into());
    let mut bag_orb = item(11, 2, 0);
    bag_orb.hover.base_code = Some("ob1".into());
    let mut bag_sword = item(12, 3, 0);
    bag_sword.hover.base_code = Some("swd".into());
    let snapshot = Snapshot {
        inventory: Some(Arc::new(InventoryView { size: [10, 4], items: vec![bag_rune, bag_elixir, bag_orb, bag_sword] })),
        ..Snapshot::default()
    };
    let port = FakeSend {
        pages: vec![3, 4],
        codes: vec!["r01".into(), "el1".into(), "ob1".into()],
        ..FakeSend::new(true)
    };
    let types_of = |code: &str| match code {
        "r01" => Some(vec!["rune"]),
        "el1" => Some(vec!["poti"]),
        "ob1" => Some(vec!["orbt"]),
        "swd" => Some(vec!["weap"]),
        _ => None,
    };
    let is_material = |code: &str| code == "r01";
    let outcome = send_all_to_stash(&snapshot, &panel.tabs, types_of, is_material, |_| false, &port).unwrap();
    assert_eq!(outcome, BulkSendOutcome { sent: 3, rate_limited: false });
    assert_eq!(outcome.summary(), "Sent 3 item(s) to stash.");
    assert_eq!(*port.sent.borrow(), [(9, TAB_MATERIALS), (10, 3), (11, 4)]);

    let empty = send_all_to_stash(&snapshot, &panel.tabs, types_of, is_material, |_| true, &port).unwrap();
    assert_eq!(empty.summary(), "No storable items to send.");
}

#[test]
fn named_tab_sends_route_to_backing_shared_page_not_named_tab_index() {
    let (snapshot, mut panel) = fixture();
    let tabs = vec![
        NamedTab { tab: 0, page: 3, ..named(0, "Supplies", &["poti"], &[]) },
        NamedTab { tab: 1, page: 4, ..named(1, "Orbs", &["orbt"], &[]) },
    ];
    assert!(sync_named_tabs(&mut panel.tabs, tabs));
    let port = FakeSend { pages: vec![3, 4], ..FakeSend::new(true) };

    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 3, tab: 0 }, Some(&["poti"]), &port),
        Ok((3, 3))
    );
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 3, tab: 0 }, Some(&["orbt"]), &port),
        Ok((3, 4))
    );
    assert!(panel.tabs.select_named(0));
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 3, tab: 0 }, Some(&["poti"]), &port),
        Ok((3, 3))
    );
    assert!(panel.tabs.select_named(1));
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 3, tab: 0 }, Some(&["orbt"]), &port),
        Ok((3, 4))
    );
    assert_eq!(*port.sent.borrow(), [(3, 3), (3, 4), (3, 3), (3, 4)]);
}

#[test]
fn send_to_stash_routes_slotted_codes_to_materials_without_named_tabs() {
    use crate::mods::stash_send::TAB_MATERIALS;

    let (mut snapshot, mut panel) = seven_tab_fixture();
    panel.set_open(false);
    assert!(panel.tabs.named_tabs().is_empty());

    let mut upper = item(10, 1, 0);
    upper.hover.base_code = Some("a0+".into());
    let mut symbol = item(11, 2, 0);
    symbol.hover.base_code = Some("!@b".into());
    let mut subpage = item(12, 3, 0);
    subpage.hover.base_code = Some("M01".into());
    let mut sword = item(13, 4, 0);
    sword.hover.base_code = Some("swd".into());
    Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items.extend([upper, symbol, subpage, sword]);

    let port = FakeSend::new(true);
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 10, tab: 0 }, None, &port), Ok((10, TAB_MATERIALS)));
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 11, tab: 0 }, None, &port), Ok((11, TAB_MATERIALS)));
    assert_eq!(send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 12, tab: 0 }, None, &port), Ok((12, TAB_MATERIALS)));
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 13, tab: 0 }, Some(&["weap"]), &port),
        Err(SendRefusal::NoNamedTab)
    );
    assert_eq!(*port.sent.borrow(), [(10, TAB_MATERIALS), (11, TAB_MATERIALS), (12, TAB_MATERIALS)]);

    snapshot.stash_advanced = false;
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 10, tab: 0 }, None, &port),
        Err(SendRefusal::NoNamedTab)
    );
    snapshot.stash_advanced = true;
    snapshot.shared_negotiated = false;
    assert_eq!(
        send_to_stash(&snapshot, &panel.tabs, SendToStash { item: 10, tab: 0 }, None, &port),
        Err(SendRefusal::NoNamedTab)
    );
}

#[test]
fn send_all_to_stash_routes_slotted_codes_without_named_tabs() {
    use crate::mods::stash_send::TAB_MATERIALS;

    let (mut snapshot, mut panel) = seven_tab_fixture();
    panel.set_open(false);
    assert!(panel.tabs.named_tabs().is_empty());

    let mut upper = item(20, 1, 0);
    upper.hover.base_code = Some("a0+".into());
    let mut symbol = item(21, 2, 0);
    symbol.hover.base_code = Some("!@b".into());
    let mut subpage = item(22, 3, 0);
    subpage.hover.base_code = Some("M01".into());
    let mut sword = item(23, 4, 0);
    sword.hover.base_code = Some("swd".into());
    Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items = vec![upper, symbol, subpage, sword];

    let port = FakeSend::new(true);
    let is_material = |code: &str| panel.tabs.layout_has_material_slot(code);
    let outcome = send_all_to_stash(&snapshot, &panel.tabs, |_| None, is_material, |_| false, &port).unwrap();
    assert_eq!(outcome, BulkSendOutcome { sent: 3, rate_limited: false });
    assert_eq!(*port.sent.borrow(), [(20, TAB_MATERIALS), (21, TAB_MATERIALS), (22, TAB_MATERIALS)]);
}
