//! Installed CPU frames. Exercise window events and the action channel with authored
//! snapshots. No global Hand script, physical keyboard, game session or GPU is needed.
use super::*;
use crate::inventory_actions::BagBirth;
use crate::presentation::{Actions, CubeView, HoverField, HoverSocketSlot, InventoryView, ItemView, Location, StashView, VendorMode, VendorTradeOffer, VendorView};
use crate::wire::{commands::WireCommand, player_trade::TradeUiFacts};
use d2r_ui::horadric_cube_panel::{CubeMove, CubePlace};
use d2r_ui::options::store::Store;
use d2r_ui::stash_panel::{StashMove, StashPlace};
use hand::{CtrlClick, CtrlRoute::*};
use std::sync::RwLock;
use winit::event::DeviceId;

const SIZE: [u32; 2] = [1920, 1080];
const BAG: BagBirth = BagBirth { player: 1, id: 17, spawn: 3, cell: [8, 1] };
const FROM: Location = Location::Bag { column: 8, row: 1 };
const FIRST: Location = Location::Bag { column: 0, row: 0 };

fn item(id: u32, location: Location, size: [u8; 2]) -> ItemView {
    ItemView { id, label: "Fixture".into(), location, size, art: None, classic_art: None, usable: false, hover: Default::default() }
}

fn draw(app: &mut App, actions: &Actions) -> Vec<Action> {
    combined_panel_preview::frame(app);
    std::iter::from_fn(|| actions.try_recv()).collect()
}

fn trade_facts(refuse_window: bool) -> Action {
    Action::Wire(WireCommand::TradeUiFacts(TradeUiFacts { refuse_window, ..Default::default() }))
}

fn left(app: &mut App, state: ElementState) {
    app.dispatch_window_event(WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button: MouseButton::Left });
}

fn click(app: &mut App, actions: &Actions, click: CtrlClick, press: &[Action], release: &[Action]) {
    let ui = app.ui.as_ref().unwrap();
    let ctrl = ui.ctrl;
    let target = click.target(ui, SIZE, SIZE).unwrap();
    app.hand_ctrl_press(target);
    assert!(app.hand_ctrl_release(), "a skipped draw must keep the original edge");
    assert!(app.ui.as_ref().unwrap().down);
    assert_eq!(draw(app, actions), press, "{click:?} press");
    if click.route == Cube {
        // A miss must not pass the full-Cube refusal case.
        assert_eq!(app.ui.as_ref().unwrap().panel.hovered_item(), Some(click.id));
    }
    assert!(app.hand_ctrl_release());
    assert_eq!(draw(app, actions), release, "{click:?} release");
    assert!(!app.hand_ctrl_release());
    let ui = app.ui.as_ref().unwrap();
    assert!(!ui.down && !ui.released && ui.mouse_presses.is_empty() && ui.hand_ctrl.is_none());
    assert_eq!(ui.ctrl, ctrl);
    assert!(!ui.panel.has_selection());
    assert!(!ui.cube.carrying(ui.snapshot.cube.as_deref()), "{click:?} left a local Cube selection");
    assert_eq!(draw(app, actions), [], "{click:?} repeated on idle frame");
}

// Keep the confirmed item in place through every release. A local pickup emits no action,
// but steals the next click and hides the socket on the following frame.
fn cube_clicks(app: &mut App, actions: &Actions) {
    use d2r_ui::draw::Tex;
    use ElementState::{Pressed, Released};

    let withdraw = CtrlClick { route: FromCube, id: 30 };
    let request = Action::MoveCubeItem(CubeMove {
        item_id: 30, from: CubePlace::Cube { column: 0, row: 0 }, to: CubePlace::Inventory(FIRST),
    });
    let socket = app.ui.as_ref().unwrap().overlay.assets.sheet("PANEL\\gemsocket").unwrap();
    let check = |app: &mut App, carrying: bool| {
        let frame = combined_panel_preview::frame(app);
        assert_eq!(actions.try_recv(), None);
        let ui = app.ui.as_ref().unwrap();
        assert_eq!(ui.cube.carrying(ui.snapshot.cube.as_deref()), carrying);
        let rings = frame.list.quads.iter().filter(|q| matches!(&q.tex, Tex::Sheet(s) if Arc::ptr_eq(s, &socket))).count();
        assert_eq!(rings, usize::from(!carrying));
    };

    click(app, actions, withdraw, std::slice::from_ref(&request), &[]);
    check(app, false);

    // Both window edges can arrive before the next draw.
    app.hand_ctrl_press(withdraw.target(app.ui.as_ref().unwrap(), SIZE, SIZE).unwrap());
    left(app, Released);
    assert_eq!(draw(app, actions), [request]);
    check(app, false);

    // The host can claim an ordinary press after draw. A held frame must not rearm it.
    left(app, Pressed);
    check(app, false);
    let cube = &mut app.ui.as_mut().unwrap().cube;
    cube.block_input(true);
    cube.block_input(false);
    check(app, false);
    left(app, Released);
    check(app, false);

    // A fresh ordinary click still picks on release, and clicking its origin puts it back.
    left(app, Pressed);
    check(app, false);
    left(app, Released);
    check(app, true);
    check(app, true);
    left(app, Pressed);
    left(app, Released);
    assert_eq!(draw(app, actions), []);
    check(app, false);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn hand_ctrl_click_routes_installed_item_panels() {
    d2r_assets::gamefiles::require();
    let (_publisher, presenter, actions) = crate::presentation::channel();
    let mut app = App::new(presenter.shared, presenter.actions, Config { size: SIZE, ..Config::default() });
    app.create_ui(Arc::new(RwLock::new(Store::memory())), None).unwrap();
    let snapshot = || Snapshot {
        inventory: Some(Arc::new(InventoryView { size: [10, 4], items: vec![item(BAG.id, FROM, [2, 3])] })),
        bag_move_births: Some(Arc::from([BAG])),
        expansion: Some(true),
        ..Default::default()
    };
    let ui = app.ui.as_mut().unwrap();
    ui.accept_snapshot(snapshot());
    // Physical Ctrl is Run under the default bindings. Ignore the host's saved bindings and Always Run.
    ui.keys = GameKeys::defaults();
    ui.moves = move_input::MoveInput::new(false);
    let ground = CtrlClick { route: Ground, id: BAG.id };
    assert!(ground.target(ui, SIZE, SIZE).is_err());
    ui.toggle_inventory();
    // follow_trade publishes once per UI, then only when the receiver facts change.
    assert_eq!(draw(&mut app, &actions), [trade_facts(false)], "initial inventory");
    let ui = app.ui.as_mut().unwrap();
    let stash = CtrlClick { route: Stash, id: BAG.id };
    assert!(stash.target(ui, SIZE, SIZE).is_err(), "closed stash must not fall through to a drop");
    assert!((CtrlClick { id: 22, ..ground }).target(ui, SIZE, SIZE).is_err());
    let half = ground.target(ui, SIZE, [960, 540]).unwrap();
    let full = ground.target(ui, SIZE, SIZE).unwrap();
    assert!(half.cursor.into_iter().zip(full.cursor).all(|(a, b)| (a * 2. - b).abs() < 0.01));
    ui.shift = true;
    assert!(ground.target(ui, SIZE, SIZE).is_err());
    ui.shift = false;
    ui.snapshot.cursor_item = Some(CursorItemView { id: 33, label: "Held".into(), size: Some([1, 1]), art: None, classic_art: None, ethereal: false, quantity: None });
    assert!(ground.target(ui, SIZE, SIZE).is_err());
    ui.snapshot.cursor_item = None;
    app.hand_ctrl_press(full);
    app.dispatch_window_event(WindowEvent::Focused(false));
    assert!(!app.hand_ctrl_release());
    assert_eq!(draw(&mut app, &actions), [], "focus loss");
    assert!(!app.ui.as_ref().unwrap().ctrl);
    click(&mut app, &actions, ground, &[Action::DropCarriedItem {
        item_id: BAG.id, from: StashPlace::Inventory(FROM), stash_opened: None,
    }], &[]);
    let ui = app.ui.as_mut().unwrap();
    ui.accept_snapshot(Snapshot {
        stash: Some(Arc::new(StashView { opened: 4, size: [6, 4], items: vec![item(20, FIRST, [1, 1])], ..Default::default() })),
        stash_clicks: Some(Arc::from([])),
        ..snapshot()
    });
    assert_eq!(draw(&mut app, &actions), [trade_facts(true)], "stash opened");
    assert!(ground.target(app.ui.as_ref().unwrap(), SIZE, SIZE).is_err());
    click(&mut app, &actions, stash, &[Action::MoveStashItem { opened: 4, request: StashMove {
        item_id: BAG.id, from: StashPlace::Inventory(FROM), to: StashPlace::Stash { column: 0, row: 1 },
    }}], &[]);
    click(&mut app, &actions, CtrlClick { route: FromStash, id: 20 }, &[Action::MoveStashItem { opened: 4, request: StashMove {
        item_id: 20, from: StashPlace::Stash { column: 0, row: 0 }, to: StashPlace::Inventory(FIRST),
    }}], &[]);

    // The panel disappears after dispatch but before the press can be drawn.
    app.ui.as_mut().unwrap().ctrl = true;
    let target = stash.target(app.ui.as_ref().unwrap(), SIZE, SIZE).unwrap();
    app.hand_ctrl_press(target);
    app.ui.as_mut().unwrap().accept_snapshot(snapshot());
    // Closing the stash unblocks movement. The real Ctrl edge precedes the trade update.
    assert_eq!(draw(&mut app, &actions), [
        Action::RunKey { down: true, always_run: false },
        trade_facts(false),
    ], "cancelled stash press");
    assert!(!app.hand_ctrl_release());
    assert!(app.ui.as_ref().unwrap().ctrl, "cancellation must preserve physical Ctrl");
    app.ui.as_mut().unwrap().ctrl = false;
    assert_eq!(draw(&mut app, &actions), [Action::RunKey { down: false, always_run: false }], "physical Ctrl up");

    let cube = |size| {
        let mut source = item(30, FIRST, size);
        source.hover.socket_items = HoverField::Value(vec![HoverSocketSlot::Empty]);
        Snapshot {
            cube: Some(Arc::new(CubeView {
                opened: 8, size: [3, 4], items: vec![source], requests: true, ..Default::default()
            })),
            ..snapshot()
        }
    };
    app.ui.as_mut().unwrap().accept_snapshot(cube([3, 4]));
    assert_eq!(draw(&mut app, &actions), [trade_facts(true)], "Cube opened");
    let deposit = CtrlClick { route: Cube, id: BAG.id };
    click(&mut app, &actions, deposit, &[], &[]);
    app.ui.as_mut().unwrap().accept_snapshot(cube([1, 1]));
    assert_eq!(draw(&mut app, &actions), [], "Cube contents changed");
    click(&mut app, &actions, deposit, &[Action::MoveCubeItem(CubeMove {
        item_id: BAG.id, from: CubePlace::Inventory(FROM), to: CubePlace::Cube { column: 0, row: 1 },
    })], &[]);
    cube_clicks(&mut app, &actions);
    app.ui.as_mut().unwrap().accept_snapshot(snapshot());
    assert_eq!(draw(&mut app, &actions), [trade_facts(false)], "Cube closed");

    let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 };
    let shop = |mode, spawn| Snapshot {
        vendor: Some(Arc::new(VendorView {
            npc: 31, opened: 9, trade_offer: Some(VendorTradeOffer { actor, items: vec![(BAG.id, spawn)], cursor: None }),
            ..VendorView::empty(mode)
        })),
        ..snapshot()
    };
    let sell = CtrlClick { route: Sell, id: BAG.id };
    app.ui.as_mut().unwrap().accept_snapshot(shop(VendorMode::Gamble, BAG.spawn));
    assert_eq!(draw(&mut app, &actions), [trade_facts(true)], "shop opened");
    assert!(sell.target(app.ui.as_ref().unwrap(), SIZE, SIZE).is_err());
    app.ui.as_mut().unwrap().accept_snapshot(shop(VendorMode::Trade, BAG.spawn));
    assert_eq!(draw(&mut app, &actions), [], "shop mode changed");
    let target = sell.target(app.ui.as_ref().unwrap(), SIZE, SIZE).unwrap();
    app.hand_ctrl_press(target);
    assert_eq!(draw(&mut app, &actions), [], "sell press");
    let ui = app.ui.as_ref().unwrap();
    assert_eq!(ui.vendor.hover(ui.snapshot.vendor.as_deref()).bag, Some(BAG.id));
    app.ui.as_mut().unwrap().accept_snapshot(shop(VendorMode::Trade, BAG.spawn + 1));
    assert!(app.hand_ctrl_release());
    assert_eq!(draw(&mut app, &actions), [], "replacement offer must not be sold");
    app.ui.as_mut().unwrap().accept_snapshot(shop(VendorMode::Trade, BAG.spawn));
    assert_eq!(draw(&mut app, &actions), [], "original offer restored");
    click(&mut app, &actions, sell, &[], &[Action::VendorSell {
        actor, opened: 9, item_id: BAG.id, spawn: BAG.spawn, from: FROM,
    }]);

    // No synthetic Ctrl on the next ordinary click at exactly the same bag pixel.
    for state in [ElementState::Pressed, ElementState::Released] {
        left(&mut app, state);
        let expected = if state == ElementState::Pressed { vec![] } else { vec![Action::PickBagItem(BAG)] };
        assert_eq!(draw(&mut app, &actions), expected, "ordinary click {state:?}");
    }
    // The local selection from the ordinary release is visible to follow_trade on the next frame.
    assert_eq!(draw(&mut app, &actions), [Action::Wire(WireCommand::TradeUiFacts(TradeUiFacts {
        cursor_item: true, refuse_window: true, ..Default::default()
    }))]);
}
