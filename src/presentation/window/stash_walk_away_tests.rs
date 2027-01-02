//! Installed CPU frames: a press on open ground while the stash is open. Authored mouse state, snapshots and ground
//! samples drive the real window frame and its action channel. No game session, GPU or audio is needed.
use super::*;
use crate::presentation::{Actions, CursorItemView, InventoryView, ItemView, Location, StashView};
use crate::world_feed::CommandInbox;
use d2r_ui::bindings::game_keys::{GameKeys, KeyFile, Record};
use d2r_ui::options::store::{Store, display as disp_opts};
use d2_gs::d2gs::Position;
use std::sync::RwLock;
use winit::event::MouseButton;

const SIZE: [u32; 2] = [1920, 1080];
const EXTENT: [f32; 2] = [1920., 1080.];
const GROUND: Position = Position { x: 5010, y: 5000 };
const OPENED: u32 = 4;
const HELD: u32 = 33;
const BAG_ITEM: u32 = 17;
const STASH_ITEM: u32 = 18;
const FORCE_KEY: u16 = 0x11;
const RIGHT_SKILL: u16 = 54;

fn item(id: u32, column: u8, row: u8) -> ItemView {
    ItemView {
        id, label: "Fixture".into(), location: Location::Bag { column, row }, size: [1, 1],
        art: None, classic_art: None, usable: false, hover: Default::default(),
    }
}

fn snapshot(stash: bool, held: bool, shared: bool) -> Snapshot {
    let mut snapshot = Snapshot {
        inventory: Some(Arc::new(InventoryView { size: [10, 4], items: vec![item(BAG_ITEM, 8, 1)] })),
        stash: stash.then(|| Arc::new(StashView { opened: OPENED, size: [6, 8], items: vec![item(STASH_ITEM, 1, 1)], ..Default::default() })),
        stash_clicks: stash.then(|| Arc::from([])),
        shared_negotiated: shared,
        cursor_item: held.then(|| CursorItemView {
            id: HELD, label: "Held".into(), size: Some([1, 1]), art: None, classic_art: None, ethereal: false, quantity: None,
        }),
        bag_belt_cursor_empty: !held,
        expansion: Some(true),
        ..Default::default()
    };
    snapshot.hud.right_skill = Some(RIGHT_SKILL);
    snapshot
}

struct Window {
    app: App,
    actions: Actions,
    _publisher: crate::presentation::Publisher,
}

impl Window {
    fn new(snapshot: Snapshot) -> Self {
        Self::with_graphics(snapshot, false)
    }

    fn with_graphics(snapshot: Snapshot, legacy: bool) -> Self {
        d2r_assets::gamefiles::require();
        let (publisher, presenter, actions) = crate::presentation::channel();
        let config = Config { size: SIZE, world_units: Some(CommandInbox::default()), ..Config::default() };
        let mut app = App::new(presenter.shared, presenter.actions, config);
        app.present_trace = None;
        let mut store = Store::memory();
        store.set(disp_opts::ids::LEGACY_ACTIVE, serde_json::Value::Bool(legacy));
        app.create_ui(Arc::new(RwLock::new(store)), None).unwrap();
        let ui = app.ui.as_mut().unwrap();
        ui.keys = GameKeys::defaults();
        ui.moves = move_input::MoveInput::new(false);
        ui.accept_snapshot(snapshot);
        let mut window = Self { app, actions, _publisher: publisher };
        window.draw();
        assert_eq!(window.ui().effective_ui_mode(SIZE).is_classic(), legacy);
        window
    }

    fn ui(&mut self) -> &mut UiState {
        self.app.ui.as_mut().unwrap()
    }

    fn draw(&mut self) -> Vec<Action> {
        App::draw_overlay(
            self.app.ui.as_mut().unwrap(), &self.app.config, &self.app.actions, SIZE, SIZE,
            Some(crate::presentation::world_view::FrameBounds::default()),
            #[cfg(feature = "world")] None,
            #[cfg(feature = "world")] |_, _, _| None,
            true, true, false, None,
            |_| Some(GROUND), |_, _| Some(GROUND), |_| Some(GROUND), |_| None, |_, _| None, || {},
        );
        std::iter::from_fn(|| self.actions.try_recv()).collect()
    }

    // A point of the world view that no panel covers, above the lower HUD.
    fn open_ground(&mut self) -> [f32; 2] {
        let ui = self.ui();
        let viewport = ui_viewport_for(ui.effective_ui_mode(SIZE), EXTENT);
        let covered = |p: [f32; 2]| ui.last_panel_rects.iter().chain(ui.bank_bounds.iter().flatten()).any(|r| r.contains(p));
        (0..80).flat_map(|i| (0..30).map(move |j| [12. + 24. * i as f32, 12. + 24. * j as f32]))
            .find(|&p| viewport.contains(p) && !covered(p))
            .expect("a free ground pixel beside the stash and the inventory")
    }

    fn stash_point(&mut self, column: u8, row: u8) -> [f32; 2] {
        let ui = self.ui();
        let mode = ui.effective_ui_mode(SIZE);
        let layout = ui.stash_layout.as_ref().expect("stash layout");
        let transform = layout.transform_in_mode(mode, EXTENT);
        transform.rect(layout.grid.footprint(column, row, [1, 1])).center()
    }

    fn bag_point(&mut self, column: u8, row: u8) -> [f32; 2] {
        let ui = self.ui();
        let mode = ui.effective_ui_mode(SIZE);
        let layout = ui.layout.as_ref().expect("inventory layout");
        let transform = layout.transform_in_mode(mode, EXTENT);
        transform.rect(layout.grid.footprint(column, row, [1, 1])).center()
    }

    fn close_button(&mut self) -> [f32; 2] {
        let ui = self.ui();
        let mode = ui.effective_ui_mode(SIZE);
        let layout = ui.stash_layout.as_ref().expect("stash layout");
        let [x, y] = layout.close.as_ref().expect("the stash close button").at;
        layout.transform_in_mode(mode, EXTENT).point([x + 10., y + 10.])
    }

    fn press_left(&mut self, at: [f32; 2]) -> Vec<Action> {
        let ui = self.ui();
        ui.cursor_moved(at.map(f64::from));
        ui.left_button(true);
        self.draw()
    }

    fn release_left(&mut self) -> Vec<Action> {
        self.ui().left_button(false);
        self.draw()
    }

    fn press_right(&mut self, at: [f32; 2]) -> Vec<Action> {
        let ui = self.ui();
        ui.cursor_moved(at.map(f64::from));
        assert!(MousePress::record(&mut ui.mouse_presses, MouseButton::Right, ui.sorc.right_down, true, ui.cursor, false));
        ui.sorc.right_edge += 1;
        ui.mouse_presses.back_mut().unwrap().edge = Some(ui.sorc.right_edge);
        ui.sorc.right_down = true;
        self.draw()
    }

    fn force_move(&mut self, at: [f32; 2]) -> Vec<Action> {
        let ui = self.ui();
        ui.keys.apply_key_file(&KeyFile {
            header: 0x25, records: vec![Record { command: move_input::FORCE_MOVE, code: FORCE_KEY, slot: 1 }],
        });
        ui.ctrl = true;
        ui.cursor_moved(at.map(f64::from));
        self.draw()
    }

    fn stash_open(&mut self) -> bool {
        self.ui().stash.is_open()
    }

    fn inventory_open(&mut self) -> bool {
        self.ui().panel.is_open()
    }
}

fn is_close(action: &Action) -> bool {
    matches!(action, Action::CloseStash { opened: OPENED })
}

fn is_walk(action: &Action) -> bool {
    matches!(action, Action::Move { .. } | Action::MoveInPlacement { .. })
}

fn is_cast(action: &Action) -> bool {
    matches!(action, Action::PointerCast(_))
}

fn assert_stays_open(window: &mut Window, actions: &[Action]) {
    assert!(window.stash_open() && window.inventory_open(), "{actions:?}");
    assert!(!actions.iter().any(|a| is_close(a) || is_walk(a) || is_cast(a)), "{actions:?}");
}

// The stash and its paired inventory close, and `CloseStash` goes out once, ahead of what the press does in the world.
fn assert_walks_away(window: &mut Window, actions: &[Action], world: fn(&Action) -> bool) {
    assert!(!window.stash_open(), "the stash must close: {actions:?}");
    assert!(!window.inventory_open(), "the paired inventory closes with the stash: {actions:?}");
    assert_eq!(actions.iter().filter(|a| is_close(a)).count(), 1, "exactly one CloseStash: {actions:?}");
    let close = actions.iter().position(is_close).unwrap();
    let acted = actions.iter().position(world).unwrap_or_else(|| panic!("the same press must act: {actions:?}"));
    assert!(close < acted, "CloseStash must be written first: {actions:?}");
}

fn left_walk_away(shared: bool, legacy: bool) {
    let mut window = Window::with_graphics(snapshot(true, false, shared), legacy);
    assert!(window.stash_open() && window.inventory_open(), "the server open shows the stash and the inventory");
    let ground = window.open_ground();
    let actions = window.press_left(ground);
    assert_walks_away(&mut window, &actions, is_walk);
    assert!(!window.release_left().iter().any(is_close), "the close goes out once");
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn a_left_press_on_open_ground_closes_the_stash_and_walks_on_the_same_press() {
    left_walk_away(false, false);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn shared_stash_does_not_opt_into_personal_walk_away() {
    let mut window = Window::new(snapshot(true, false, true));
    let ground = window.open_ground();
    let actions = window.press_left(ground);
    assert_stays_open(&mut window, &actions);
    let mut window = Window::new(snapshot(true, false, true));
    let actions = window.press_right(ground);
    assert_stays_open(&mut window, &actions);
    let mut window = Window::new(snapshot(true, false, true));
    let actions = window.force_move(ground);
    assert_stays_open(&mut window, &actions);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn a_left_press_on_open_ground_closes_the_legacy_stash_and_walks_on_the_same_press() {
    left_walk_away(false, true);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn a_right_press_on_open_ground_closes_the_stash_before_its_cast() {
    let mut window = Window::new(snapshot(true, false, false));
    let ground = window.open_ground();
    let actions = window.press_right(ground);
    assert_walks_away(&mut window, &actions, is_cast);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn force_move_over_open_ground_closes_the_stash_before_the_walk() {
    let mut window = Window::new(snapshot(true, false, false));
    let ground = window.open_ground();
    let actions = window.force_move(ground);
    assert_walks_away(&mut window, &actions, is_walk);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn held_force_move_does_not_repeat_a_deferred_stash_close() {
    let mut window = Window::new(snapshot(true, false, false));
    let ground = window.open_ground();
    let actions = window.force_move(ground);
    assert_walks_away(&mut window, &actions, is_walk);

    let mut deferred = snapshot(true, false, false);
    Arc::make_mut(deferred.stash.as_mut().unwrap()).close_deferrals += 1;
    window.ui().accept_snapshot(deferred);
    let actions = window.draw();
    assert_stays_open(&mut window, &actions);
    let actions = window.draw();
    assert_stays_open(&mut window, &actions);
    window.ui().ctrl = false;
    window.draw();
    let actions = window.force_move(ground);
    assert_eq!(actions.iter().filter(|a| is_close(a)).count(), 1);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn presses_inside_the_panels_and_on_the_hud_keep_the_stash_open() {
    for shared in [false, true] {
        let mut window = Window::new(snapshot(true, false, shared));
        let [stash, inventory] = window.ui().bank_bounds.expect("both panels are drawn");
        let empty_cell = window.stash_point(4, 5);
        let tabs = [stash.center()[0], stash.y + stash.h * 0.1];
        for at in [empty_cell, tabs, inventory.center(), [960., 1060.]] {
            let actions = window.press_left(at);
            assert_stays_open(&mut window, &actions);
            let actions = window.release_left();
            assert_stays_open(&mut window, &actions);
        }
    }
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn the_close_button_closes_the_stash_without_a_walk() {
    for legacy in [false, true] {
        let mut window = Window::with_graphics(snapshot(true, false, false), legacy);
        let close = window.close_button();
        let mut actions = window.press_left(close);
        actions.extend(window.release_left());
        assert!(!window.stash_open(), "{legacy}: {actions:?}");
        assert_eq!(actions.iter().filter(|a| is_close(a)).count(), 1, "{legacy}: {actions:?}");
        assert!(!actions.iter().any(|a| is_walk(a) || is_cast(a)), "{legacy}: {actions:?}");
    }
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn a_press_on_open_ground_with_an_item_on_the_cursor_drops_it_and_keeps_the_stash_open() {
    let mut window = Window::new(snapshot(true, true, false));
    let ground = window.open_ground();
    let actions = window.press_left(ground);
    assert!(actions.contains(&Action::DropCursorItem { item_id: HELD }), "{actions:?}");
    assert_stays_open(&mut window, &actions);
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn a_press_on_open_ground_with_a_carried_panel_item_drops_it_and_keeps_the_stash_open() {
    for (from_stash, item_id) in [(false, BAG_ITEM), (true, STASH_ITEM)] {
        // Without server pick evidence the stash panel lifts an item locally, like the inventory.
        let mut window = Window::new(Snapshot { stash_clicks: None, ..snapshot(true, false, false) });
        let cell = if from_stash { window.stash_point(1, 1) } else { window.bag_point(8, 1) };
        let mut lift = window.press_left(cell);
        lift.extend(window.release_left());
        assert_stays_open(&mut window, &lift);
        let ground = window.open_ground();
        let actions = window.press_left(ground);
        assert!(
            actions.iter().any(|a| matches!(a, Action::DropCarriedItem { item_id: id, .. } if *id == item_id)),
            "lift {lift:?} then {actions:?}"
        );
        assert_stays_open(&mut window, &actions);
    }
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn a_modal_over_the_stash_keeps_it_open_on_a_ground_press() {
    for modal in ["gold", "escape", "chat", "picker"] {
        let mut window = Window::new(snapshot(true, false, false));
        let ground = window.open_ground();
        match modal {
            "gold" => window.ui().open_gold(Some(GoldTransfer::Deposit)),
            "escape" => window.ui().overlay.screen = Screen::Pause,
            "chat" => window.ui().chat_box.open_with(""),
            _ => window.ui().picker.open = Some(Side::Right),
        }
        let actions = window.press_left(ground);
        assert!(window.stash_open(), "{modal}: {actions:?}");
        assert!(!actions.iter().any(|a| is_close(a) || is_walk(a)), "{modal}: {actions:?}");
    }
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn an_outside_press_cancelling_an_npc_menu_does_not_also_walk_away_from_the_stash() {
    use crate::npc_menu_view::NpcMenuView;
    let menu = Arc::new(NpcMenuView {
        npc: 9,
        class: 148,
        title: Some("Merchant".into()),
        opened: 1,
        talk_changes: 0,
        rows: Vec::new(),
        revive_quote: None,
        revive_waiting: false,
        revive_ticket: None,
        talk: None,
        close_deferrals: 0,
        respec_at: None,
        identify_cost: None,
    });
    let mut first = snapshot(false, false, false);
    first.npc_menu = Some(Arc::clone(&menu));
    let mut window = Window::new(first);
    assert!(window.ui().npc_menu.is_open(), "the NPC menu opens first");
    let mut both = snapshot(true, false, false);
    both.npc_menu = Some(menu);
    window.ui().accept_snapshot(both);
    window.draw();
    assert!(window.stash_open() && window.ui().npc_menu.is_open(), "both stash and NPC menu start open");
    let ground = {
        let ui = window.ui();
        let viewport = ui_viewport_for(ui.effective_ui_mode(SIZE), EXTENT);
        let covered = |p: [f32; 2]| {
            ui.last_panel_rects.iter().chain(ui.bank_bounds.iter().flatten()).any(|r| r.contains(p))
                || ui.npc_menu.covers(p)
        };
        (0..80).flat_map(|i| (0..30).map(move |j| [12. + 24. * i as f32, 12. + 24. * j as f32]))
            .find(|&p| viewport.contains(p) && !covered(p))
            .expect("a free ground pixel outside the stash, inventory, and NPC menu")
    };
    let actions = window.press_left(ground);
    assert!(!window.ui().npc_menu.is_open(), "the outside press cancels the NPC menu: {actions:?}");
    assert!(window.stash_open(), "cancelling the NPC menu must not also close the stash: {actions:?}");
    assert!(!actions.iter().any(|a| is_close(a) || is_walk(a)), "{actions:?}");
}

#[test]
#[ignore = "requires installed English UI and item panel layouts"]
fn without_a_stash_the_same_press_walks() {
    let mut window = Window::new(snapshot(false, false, false));
    let ground = window.open_ground();
    let actions = window.press_left(ground);
    assert!(actions.iter().any(is_walk), "control: a plain ground press must walk with these ground samples: {actions:?}");
}
