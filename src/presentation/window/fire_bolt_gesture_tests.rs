//! Ordinary connected cast input, driven with authored mouse and terrain samples.
use super::{App, MousePress, PresentedPlayers};
use crate::casts::{
    ActiveFireBoltHold, CastAim, CastFeed, CastPress, FIRE_BALL, FIRE_BOLT, FireBoltCadence, PointerHoldGesture, PointerHoldKind,
    FireBoltHoldInput, LeftGroundSample, PointerCast, PointerDispatch, UNIT_MONSTER,
};
use crate::monster_view::ActorKey;
use crate::presentation::world_view::FrameBounds;
use crate::presentation::{Action, Actions, Config, Snapshot, WeaponSet, channel};
use crate::world::{ClientWorld, PlayerHud};
use crate::world_feed::{CommandInbox, WorldIdentity};
use crate::world_pointer::{PointerSnapshot, PointerUnit};
use d2r_ui::options::store::Store;
use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::ServerUnitId;
use d2_gs::skill_casts::CastHand;
use std::sync::{Arc, RwLock};
use winit::event::MouseButton;

const SIZE: [u32; 2] = [1920, 1080];
const CURSOR: [f32; 2] = [960., 440.];
const OLD: Position = Position { x: 90, y: 121 };
const FRESH: Position = Position { x: 93, y: 124 };
const WORLD: WorldIdentity = WorldIdentity { act: 0, area: 2, seed: 4864 };

#[cfg(feature = "world")]
#[path = "cast_delay_pointer.rs"]
mod cast_delay_pointer;

#[test]
fn ally_aim_window_only_replaces_the_ordinary_press_on_a_drawn_ally() {
    use crate::casts::FriendlyAim;
    use crate::play::movement::{MovementLane, others::OthersTracker};

    let mut fixture = WindowFixture::new();
    let mut players = OthersTracker::default();
    let assigned = WorldEvent::PlayerAssigned {
        id: 2, name: b"Paly".to_vec(), class: 3, position: OLD,
    };
    players.observe(&assigned, Some(1), true, &|_| None, 0);
    {
        let ui = fixture.app.ui.as_mut().unwrap();
        ui.snapshot.others = Some(players.publish(&crate::live_items::LiveItems::new(None), false));
        ui.snapshot.party = Some(Arc::new(crate::party_feed::offline_sample()));
        ui.snapshot.movement = Some(MovementLane::new(None, true, false).view(std::time::Instant::now()));
        ui.snapshot.hud.right_skill = Some(52);
        ui.snapshot.hud.left_skill = Some(101);
    }
    let mut frame = |button, shift, focused, drawn| {
        let ui = fixture.app.ui.as_mut().unwrap();
        assert!(MousePress::record(&mut ui.mouse_presses, button, false, true, CURSOR, shift));
        let players = if drawn { vec![(2, [CURSOR[0] - 25., CURSOR[1] - 25., 50., 50.])] } else { Vec::new() };
        App::draw_overlay(
            ui, &fixture.app.config, &fixture.app.actions, SIZE, SIZE,
            Some(FrameBounds { players, ..Default::default() }),
            #[cfg(feature = "world")] None,
            #[cfg(feature = "world")] |_, _, _| None,
            true, focused, false, None,
            |_| None, |_, _| None, |_| Some(OLD), |_| None, |_, _| None, || {},
        );
        std::iter::from_fn(|| fixture.actions.try_recv()).collect::<Vec<_>>()
    };

    let expected = FriendlyAim::Player { id: 2, generation: 1 };
    for (button, shift, hand, skill) in [
        (MouseButton::Right, false, CastHand::Right, 52),
        (MouseButton::Left, true, CastHand::Left, 101),
    ] {
        let actions = frame(button, shift, true, true);
        let matches: Vec<_> = actions.iter().filter_map(|action| match action {
            Action::FriendlyPointerCast(press) => Some(press),
            _ => None,
        }).collect();
        assert_eq!(matches.len(), 1, "{actions:?}");
        let press = matches[0];
        assert_eq!((press.hand, press.skill, press.target, press.stand), (hand, skill, expected, shift));
        assert!(press.matches(Some(WORLD), Some(skill), None));
        assert!(!press.matches(None, Some(skill), None));
        assert!(!press.matches(Some(WORLD), Some(36), None));
        assert!(!press.matches(Some(WORLD), Some(skill), Some(9)));
        assert!(!actions.iter().any(|a| matches!(a, Action::PointerCast(_) | Action::InteractPlayer { .. } | Action::Move { .. } | Action::MoveInPlacement { .. })));
    }
    let blocked = frame(MouseButton::Right, false, false, true);
    assert!(!blocked.iter().any(|a| matches!(a, Action::FriendlyPointerCast(_) | Action::PointerCast(_))));
    let terrain = frame(MouseButton::Right, false, true, false);
    assert!(terrain.iter().any(|a| matches!(a, Action::PointerCast(press) if press.ground == Some(OLD))));
    assert!(!terrain.iter().any(|a| matches!(a, Action::FriendlyPointerCast(_))));

    let ui = fixture.app.ui.as_mut().unwrap();
    ui.snapshot.hud.left_skill = Some(36);
    assert!(MousePress::record(&mut ui.mouse_presses, MouseButton::Left, false, true, CURSOR, false));
    // The window's left-down binds the press to the presented player boxes (the render path publishes them).
    ui.presented_players = PresentedPlayers::new(&ui.snapshot, vec![(2, [CURSOR[0] - 25., CURSOR[1] - 25., 50., 50.])], SIZE, SIZE);
    let presented = ui.presented_players.press(CURSOR, false);
    assert!(presented.is_some_and(|press| press.generation == Some(1)));
    ui.mouse_presses.back_mut().unwrap().player = presented;
    App::draw_overlay(
        ui, &fixture.app.config, &fixture.app.actions, SIZE, SIZE,
        Some(FrameBounds { players: vec![(2, [CURSOR[0] - 25., CURSOR[1] - 25., 50., 50.])], ..Default::default() }),
        #[cfg(feature = "world")] None,
        #[cfg(feature = "world")] |_, _, _| None,
        true, true, false, None, |_| None, |_, _| None, |_| Some(OLD), |_| None, |_, _| None, || {},
    );
    let actions: Vec<_> = std::iter::from_fn(|| fixture.actions.try_recv()).collect();
    assert!(actions.iter().any(|a| matches!(a, Action::InteractPlayer { player: 2, generation: 1 })), "{actions:?}");
    assert!(!actions.iter().any(|a| matches!(a, Action::FriendlyPointerCast(_))));
}

fn hud() -> PlayerHud {
    let name = "GestureFixture";
    let mut world = ClientWorld::new(name);
    world.apply(&WorldEvent::PlayerAssigned {
        id: 35,
        name: name.as_bytes().to_vec(),
        class: 1,
        position: OLD,
    });
    world.hud.right_skill = Some(FIRE_BOLT);
    world.hud
}

struct WindowFixture {
    app: App,
    feed: CastFeed,
    actions: Actions,
}

impl WindowFixture {
    fn new() -> Self {
        // The window draws the installed UI: activate D2R_GAME_FILES before GameReader looks for an install.
        d2r_assets::gamefiles::require();
        // The authored mouse samples predate the OS button resync: the fixture turns it off itself.
        // SAFETY: every fixture writes the same value; no test in this binary sets it to anything else.
        unsafe { std::env::set_var("D2R_CLIENT_BUTTON_RESYNC", "0") };
        assert!(!crate::casts::button_resync_on(), "D2R_CLIENT_BUTTON_RESYNC=0 for authored mouse samples");

        let (_publisher, presenter, actions) = channel();
        let feed = CastFeed::default();
        let config = Config {
            size: SIZE,
            world_units: Some(CommandInbox::default()),
            world_casts: Some(feed.clone()),
            ..Config::default()
        };
        let mut app = App::new(presenter.shared, presenter.actions, config);
        app.present_trace = None;
        app.create_ui(Arc::new(RwLock::new(Store::memory())), None).unwrap();
        let ui = app.ui.as_mut().unwrap();
        ui.cursor = CURSOR;
        ui.snapshot = Snapshot {
            hud: hud(),
            weapon_set: Some(WeaponSet::One),
            world_identity: Some(WORLD),
            world_level: Some(2),
            ..Snapshot::default()
        };
        Self { app, feed, actions }
    }

    fn press_right(&mut self) {
        let ui = self.app.ui.as_mut().unwrap();
        assert!(MousePress::record(
            &mut ui.mouse_presses,
            MouseButton::Right,
            ui.sorc.right_down,
            true,
            ui.cursor,
            false,
        ));
        ui.sorc.right_edge += 1;
        ui.mouse_presses.back_mut().unwrap().edge = Some(ui.sorc.right_edge);
        ui.sorc.right_down = true;
    }

    fn observe_button_up(&mut self) {
        // Inject the button state at the draw boundary. The Winit callback itself
        // also clears the feed immediately and is outside this headless fixture.
        self.app.ui.as_mut().unwrap().sorc.right_down = false;
    }

    fn frame(&mut self, bounds: bool, focused: bool, point: Position) -> Vec<PointerCast> {
        self.frame_with_busy(bounds, focused, point, false)
    }

    fn frame_with_busy(&mut self, bounds: bool, focused: bool, point: Position, busy: bool) -> Vec<PointerCast> {
        self.draw(bounds.then(FrameBounds::default), focused, point, busy)
            .into_iter().filter_map(|action| match action {
                Action::PointerCast(cast) => Some(cast),
                _ => None,
            }).collect()
    }

    fn draw(&mut self, bounds: Option<FrameBounds>, focused: bool, point: Position, busy: bool) -> Vec<Action> {
        App::draw_overlay(
            self.app.ui.as_mut().unwrap(),
            &self.app.config,
            &self.app.actions,
            SIZE,
            SIZE,
            bounds,
            #[cfg(feature = "world")]
            None,
            #[cfg(feature = "world")]
            |_, _, _| None,
            true,
            focused,
            busy,
            None,
            |_| None,
            |_, _| None,
            |_| Some(point),
            |_| None,
            |_, _| None,
            || {},
        );
        std::iter::from_fn(|| self.actions.try_recv()).collect()
    }

    fn manual_gesture(&mut self) -> PointerHoldGesture {
        self.press_right();
        let casts = self.frame(true, true, OLD);
        assert_eq!(casts.len(), 1);
        let cast = casts[0];
        let gesture = cast.fire_bolt_gesture.expect("valid physical RMB edge");
        assert_eq!(cast.hand, CastHand::Right);
        assert_eq!(cast.ground, Some(OLD));
        assert_eq!(self.feed.fire_bolt_gesture(), Some(gesture));
        assert!(!self.feed.has_fire_bolt_aim(gesture));
        gesture
    }

    fn assert_inactive(&mut self, bounds: bool, focused: bool) {
        assert!(self.frame(bounds, focused, FRESH).is_empty());
        assert_eq!(self.feed.fire_bolt_gesture(), None);
    }
}

fn fire_ball47_right_frame(window: &mut WindowFixture, key: Option<ActorKey>) -> Vec<PointerCast> {
    let ui = window.app.ui.as_mut().unwrap();
    ui.snapshot.hud.right_skill = Some(FIRE_BALL);
    ui.snapshot.world_pointer = Some(Arc::new(PointerSnapshot {
        player: Some(OLD),
        units: key.into_iter().map(|key| PointerUnit {
            key, depth: 0., hoverable: true, corpse: false,
            allied_pet: false, owned_pet_assignment: None, pet: false, interact: false, title: None,
        }).collect(),
        ..Default::default()
    }));
    let bounds = FrameBounds {
        units: key.into_iter().map(|key| (
            u64::from(key.spawn) << 32 | u64::from(key.id.0), [940., 420., 40., 40.],
        )).collect(),
        ..Default::default()
    };
    window.draw(Some(bounds), true, FRESH, false).into_iter().filter_map(|action| match action {
        Action::PointerCast(cast) => Some(cast),
        Action::Move { .. } | Action::MoveInPlacement { .. } => panic!("right skill offered movement"),
        _ => None,
    }).collect()
}

fn fire_ball47_right_button(window: &mut WindowFixture, down: bool) {
    use winit::event::{DeviceId, ElementState, WindowEvent};
    window.app.dispatch_window_event(WindowEvent::MouseInput {
        device_id: DeviceId::dummy(),
        button: MouseButton::Right,
        state: if down { ElementState::Pressed } else { ElementState::Released },
    });
}

fn fire_ball47_shift(window: &mut WindowFixture, down: bool) {
    use winit::{event::WindowEvent, keyboard::ModifiersState};
    let state = if down { ModifiersState::SHIFT } else { ModifiersState::empty() };
    window.app.dispatch_window_event(WindowEvent::ModifiersChanged(state.into()));
}

#[test]
#[ignore = "requires pinned offline English assets and authored mouse state"]
fn fire_ball47_right_press_preserves_unit_or_explicit_point() {
    let original = ActorKey { id: ServerUnitId(17), spawn: 2 };
    let replacement = ActorKey { spawn: 3, ..original };
    for (stand, released_before_dispatch) in [(false, false), (true, false), (false, true), (true, true)] {
        let mut window = WindowFixture::new();
        fire_ball47_shift(&mut window, stand);
        fire_ball47_right_button(&mut window, true);
        if released_before_dispatch {
            fire_ball47_right_button(&mut window, false);
        }
        let casts = fire_ball47_right_frame(&mut window, Some(original));
        let [cast] = casts.as_slice() else { panic!("expected exactly one physical unit press") };
        if released_before_dispatch {
            assert!(cast.fire_bolt_gesture.is_none());
            assert!(window.feed.fire_bolt_gesture().is_none());
        }
        assert_eq!((cast.hand, cast.stand, cast.target), (CastHand::Right, stand, Some(original)));
        assert_eq!(cast.route(Some(47), Some(WORLD), |key| key == original),
            PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: 17 }));
        assert_eq!(cast.route(Some(47), Some(WORLD), |key| key == replacement),
            PointerDispatch::Ignore, "retired unit must not become the floor beneath it");
        fire_ball47_right_button(&mut window, false);
        fire_ball47_right_button(&mut window, true);
        let casts = fire_ball47_right_frame(&mut window, None);
        let [point] = casts.as_slice() else { panic!("expected one explicit floor press") };
        assert_eq!(point.target, None);
        assert_eq!(point.route(Some(47), Some(WORLD), |_| false),
            PointerDispatch::Cast(CastAim::Point { x: FRESH.x, y: FRESH.y }));
    }
}

fn fire_ball47_right_unit_hold(stand: bool) {
    let original = ActorKey { id: ServerUnitId(17), spawn: 2 };
    let replacement = ActorKey { spawn: 3, ..original };
    let other = ActorKey { id: ServerUnitId(18), ..original };
    let mut window = WindowFixture::new();
    fire_ball47_shift(&mut window, stand);
    fire_ball47_right_button(&mut window, true);
    let casts = fire_ball47_right_frame(&mut window, Some(original));
    let [press] = casts.as_slice() else { panic!("expected a physical right-unit press") };
    assert_eq!((press.hand, press.skill, press.stand, press.target), (CastHand::Right, Some(47), stand, Some(original)));
    let gesture = press.fire_bolt_gesture.expect("right Fire Ball unit edge must arm its stance");
    assert_eq!(window.feed.fire_bolt_gesture(), Some(gesture));
    assert_eq!(window.feed.take_fire_bolt_aim(gesture), None);
    assert!(fire_ball47_right_frame(&mut window, Some(original)).is_empty());
    let aim = window.feed.take_fire_bolt_aim(gesture).expect("fresh same-spawn aim");
    assert_eq!(aim.route_hold_repeat(gesture, |key| key == original),
        PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: 17 }));
    assert_eq!(aim.route_hold_repeat(gesture, |key| key == replacement), PointerDispatch::Ignore);
    assert_eq!(window.feed.take_fire_bolt_aim(gesture), None);
    for pick in [Some(other), Some(replacement), None] {
        assert!(fire_ball47_right_frame(&mut window, pick).is_empty());
        if let Some(repick) = window.feed.take_fire_bolt_aim(gesture) {
            assert_eq!(repick.route_hold_repeat(gesture, |_| true), PointerDispatch::Ignore);
        }
    }
    // Start the cancellation check with a fresh edge on the current generation.
    fire_ball47_right_button(&mut window, false);
    fire_ball47_right_button(&mut window, true);
    let presses = fire_ball47_right_frame(&mut window, Some(replacement));
    let [press] = presses.as_slice() else { panic!("expected a new physical press") };
    let gesture = press.fire_bolt_gesture.expect("arm current replacement");
    assert!(fire_ball47_right_frame(&mut window, Some(replacement)).is_empty());
    assert!(window.feed.has_fire_bolt_aim(gesture));
    if stand {
        fire_ball47_shift(&mut window, false);
    } else {
        fire_ball47_right_button(&mut window, false);
    }
    assert_eq!(window.feed.fire_bolt_gesture(), None);
    assert_eq!(window.feed.take_fire_bolt_aim(gesture), None);
    if stand {
        fire_ball47_shift(&mut window, true);
    }
    assert!(fire_ball47_right_frame(&mut window, Some(original)).is_empty());
    assert_eq!(window.feed.fire_bolt_gesture(), None);
    if stand {
        fire_ball47_right_button(&mut window, false);
    }
    fire_ball47_right_button(&mut window, true);
    let casts = fire_ball47_right_frame(&mut window, Some(original));
    let [press] = casts.as_slice() else { panic!("expected a new physical press") };
    let next = press.fire_bolt_gesture.expect("fresh right edge must rearm");
    assert_ne!(next.edge, gesture.edge);
    window.app.dispatch_window_event(winit::event::WindowEvent::Focused(false));
    assert_eq!(window.feed.fire_bolt_gesture(), None);
}

#[test]
#[ignore = "requires pinned offline English assets and authored mouse state"]
fn fire_ball47_right_unit_generation_and_rmb_release() {
    fire_ball47_right_unit_hold(false);
}

#[test]
#[ignore = "requires pinned offline English assets and authored mouse state"]
fn fire_ball47_shift_right_stationary_unit_and_modifier_release() {
    fire_ball47_right_unit_hold(true);
}

#[test]
#[ignore = "requires the local offline English UI mirror and authored mouse state"]
fn focus_fallback_preserves_a_hold_but_lost_ownership_revokes_pending_input() {
    use super::focus::owns_input;

    let mut window = WindowFixture::new();
    for (foreground, fallback) in [(None, true), (Some(false), true), (Some(true), false)] {
        let hold = window.manual_gesture();
        // Keep terrain and bounds valid. A stale cached flag alone must not end the hold.
        let recovered = owns_input(false, Some(true), true);
        assert!(window.frame(true, recovered, FRESH).is_empty());
        assert_eq!(window.feed.fire_bolt_gesture(), Some(hold));
        assert!(window.feed.has_fire_bolt_aim(hold));

        // Lose ownership before the queued point is consumed. Restoring ownership
        // while the same button remains down must not resurrect the gesture.
        window.assert_inactive(true, owns_input(false, foreground, fallback));
        assert_eq!(window.feed.take_fire_bolt_aim(hold), None);
        window.assert_inactive(true, owns_input(true, None, true));
        window.observe_button_up();
        window.assert_inactive(true, recovered);
    }
}

#[test]
#[ignore = "requires the local offline English UI mirror and authored mouse state"]
fn fire_bolt_gesture_connected_frame_controls() {
    let mut window = WindowFixture::new();
    let first = window.manual_gesture();

    // Give the network a pending valid point, then lose the frame bounds before
    // it consumes the pick. The unbounded frame must revoke that pick.
    assert!(window.frame(true, true, OLD).is_empty());
    assert!(window.feed.has_fire_bolt_aim(first));
    assert!(window.frame(false, true, OLD).is_empty());
    assert_eq!(window.feed.fire_bolt_gesture(), Some(first));
    assert_eq!(window.feed.take_fire_bolt_aim(first), None);

    assert!(window.frame(true, true, FRESH).is_empty());
    let aim = window.feed.take_fire_bolt_aim(first).expect("fresh recovered aim");
    assert_eq!(window.feed.fire_bolt_gesture(), Some(first));
    assert_eq!(
        aim.route_hold_repeat(first, |_| false),
        PointerDispatch::Cast(CastAim::Point { x: FRESH.x, y: FRESH.y })
    );
    assert_eq!(window.feed.take_fire_bolt_aim(first), None);

    assert!(window.frame(false, true, OLD).is_empty());
    assert_eq!(window.feed.fire_bolt_gesture(), Some(first));
    window.observe_button_up();
    window.assert_inactive(false, true);
    window.assert_inactive(true, true);

    let second = window.manual_gesture();
    assert_ne!(second.edge, first.edge);
    assert!(window.frame(false, true, OLD).is_empty());
    assert_eq!(window.feed.fire_bolt_gesture(), Some(second));
    window.assert_inactive(false, false);
    window.assert_inactive(true, true);
    window.observe_button_up();

    let third = window.manual_gesture();
    assert_ne!(third.edge, second.edge);
    let ui = window.app.ui.as_mut().unwrap();
    ui.open_gold(None);
    assert!(ui.gold.is_open(), "fixture requires the installed gold dialog");
    window.assert_inactive(false, true);
    window.assert_inactive(true, true);
    window.observe_button_up();
    window.assert_inactive(true, true);
    window.press_right();
    window.assert_inactive(true, true);
    window.app.ui.as_mut().unwrap().close_gold();
    window.assert_inactive(true, true);
    window.observe_button_up();

    window.press_right();
    window.assert_inactive(false, true);
    window.assert_inactive(true, true);
    window.observe_button_up();
    let fourth = window.manual_gesture();
    assert_ne!(fourth.edge, third.edge);
}

#[test]
#[ignore = "requires the local offline English UI mirror, authored mouse state and D2R_ALL_SKILLS_HOLD=0"]
fn left_ground_hold_connected_frame_controls() {
    // The generic held cast owns Shift+left by default; this gesture is the path with it switched off.
    assert!(!crate::casts::all_skills_hold_on(), "requires D2R_ALL_SKILLS_HOLD=0");
    let mut window = WindowFixture::new();
    window.app.ui.as_mut().unwrap().snapshot.movement = Some(crate::play::movement::MovementView::default());
    for skill in [36, 41, 47, 64, 112] {
        let ui = window.app.ui.as_mut().unwrap();
        ui.snapshot.hud.left_skill = Some(skill);
        ui.shift = true;
        ui.left_button(true);

        let casts = window.frame(true, true, OLD);
        assert_eq!(casts.len(), 1);
        let press = casts[0];
        assert_eq!((press.hand, press.skill, press.target, press.ground), (CastHand::Left, Some(skill), None, Some(OLD)));
        let gesture = press.left_ground_gesture.expect("physical Shift-left ground edge");
        assert_eq!(window.feed.take_left_ground_sample(gesture), Some(None));

        assert!(window.frame_with_busy(true, true, FRESH, true).is_empty());
        assert_eq!(window.feed.take_left_ground_sample(gesture), Some(Some(LeftGroundSample { ground: Some(FRESH), busy: true })));
        assert_eq!(window.feed.take_left_ground_sample(gesture), Some(None));
        assert!(window.frame(true, true, OLD).is_empty());
        assert!(window.frame(false, true, OLD).is_empty());
        assert_eq!(window.feed.take_left_ground_sample(gesture), Some(Some(LeftGroundSample { ground: None, busy: false })));
        assert!(window.frame(true, true, FRESH).is_empty());
        assert_eq!(window.feed.take_left_ground_sample(gesture), Some(Some(LeftGroundSample { ground: Some(FRESH), busy: false })));

        let ui = window.app.ui.as_mut().unwrap();
        ui.left_button(false);
        window.frame(true, true, OLD);
        assert_eq!(window.feed.left_ground_gesture(), None);
    }

    let mouse = |window: &mut WindowFixture, shift, down| {
        let ui = window.app.ui.as_mut().unwrap();
        ui.shift = shift;
        ui.left_button(down);
    };
    mouse(&mut window, false, true);
    assert!(window.frame(true, true, OLD).is_empty(), "ordinary bare-ground click is movement");
    mouse(&mut window, true, true);
    assert!(window.frame(true, true, OLD).is_empty(), "adding Shift cannot arm an old button edge");
    assert_eq!(window.feed.left_ground_gesture(), None);
    mouse(&mut window, true, false);
    mouse(&mut window, true, true);
    mouse(&mut window, true, false);
    mouse(&mut window, true, true);
    let old = window.frame(true, true, OLD);
    assert_eq!(old.len(), 1, "the older tap still sends its press");
    assert_eq!(old[0].left_ground_gesture, None, "the newer down state cannot arm the older tap");
    assert!(window.frame(true, true, OLD)[0].left_ground_gesture.is_some());
    window.frame(true, false, OLD);
    assert_eq!(window.feed.left_ground_gesture(), None);
    assert!(window.frame(true, true, OLD).is_empty());
    assert_eq!(window.feed.left_ground_gesture(), None, "focus recovery requires a fresh edge");

    mouse(&mut window, true, false);
    mouse(&mut window, true, true);
    let ui = window.app.ui.as_mut().unwrap();
    ui.shift = false;
    ui.cancel_left_ground_hold(Some(&window.feed));
    ui.shift = true;
    let tap = window.frame(true, true, OLD);
    assert_eq!(tap.len(), 1, "cancelling hold eligibility preserves the queued tap");
    assert_eq!(tap[0].left_ground_gesture, None, "restoring Shift cannot revive a cancelled edge");

    mouse(&mut window, true, false);
    mouse(&mut window, true, true);
    assert!(window.frame(true, true, OLD)[0].left_ground_gesture.is_some());
    mouse(&mut window, false, true);
    window.frame(true, true, OLD);
    assert_eq!(window.feed.left_ground_gesture(), None);

    mouse(&mut window, true, false);
    mouse(&mut window, true, true);
    assert!(window.frame(true, true, OLD)[0].left_ground_gesture.is_some());
    window.app.ui.as_mut().unwrap().snapshot.movement.as_mut().unwrap().placement_epoch += 1;
    window.frame(true, true, OLD);
    assert_eq!(window.feed.left_ground_gesture(), None);

    mouse(&mut window, true, false);
    mouse(&mut window, true, true);
    assert!(window.frame(true, true, OLD)[0].left_ground_gesture.is_some());
    window.app.ui.as_mut().unwrap().open_gold(None);
    assert!(window.frame(true, true, OLD).is_empty());
    assert_eq!(window.feed.left_ground_gesture(), None);
    window.app.ui.as_mut().unwrap().close_gold();
    assert!(window.frame(true, true, OLD).is_empty());
    assert_eq!(window.feed.left_ground_gesture(), None, "closing a modal requires a fresh edge");

    mouse(&mut window, true, false);
    window.app.ui.as_mut().unwrap().snapshot.hud.left_skill = Some(107);
    mouse(&mut window, true, true);
    assert!(window.frame(true, true, OLD)[0].left_ground_gesture.is_none(), "TargetableOnly cannot start this hold");

    mouse(&mut window, true, false);
    let hud = &mut window.app.ui.as_mut().unwrap().snapshot.hud;
    hud.left_skill = Some(36);
    hud.left_skill_source = Some(73);
    mouse(&mut window, true, true);
    assert!(window.frame(true, true, OLD)[0].left_ground_gesture.is_none(), "the cast guard has no charge ownership");
}

#[test]
fn fire_bolt_gesture_repeat_dispatch_controls() {
    let gesture = PointerHoldGesture {
        kind: PointerHoldKind::RightFireBolt,
        edge: 3,
        weapon_set: WeaponSet::One,
        owner: hud().skill_owner.unwrap(),
        world: WORLD,
        level: Some(2),
        quick_vk: None,
    };
    let feed = CastFeed::default();
    let hold =
        ActiveFireBoltHold { gesture, weapons: [None; 4], chest_only_objects: false, cadence: FireBoltCadence::after_send(40, 320) };
    let press = CastPress { right: true, free: true, ..CastPress::default() };
    let old_target = ActorKey { id: ServerUnitId(17), spawn: 2 };
    let replacement = ActorKey { spawn: 3, ..old_target };
    let pick = |press, skill| {
        PointerCast::press(press, Some(old_target), Some(OLD), Some(skill), Some(WORLD), None)
    };
    let aim = pick(press, FIRE_BOLT).unwrap();
    assert_eq!(pick(CastPress { free: false, ..press }, FIRE_BOLT), None,);
    assert_eq!(
        aim.route_hold_repeat(gesture, |key| key == replacement),
        PointerDispatch::Ignore,
        "an old spawn must not fall through to its stored ground point",
    );
    assert_eq!(
        aim.route_hold_repeat(PointerHoldGesture { world: WorldIdentity { seed: 99, ..WORLD }, ..gesture }, |_| true),
        PointerDispatch::Ignore
    );
    assert_eq!(pick(press, 47).unwrap().route_hold_repeat(gesture, |_| true), PointerDispatch::Ignore);
    assert_eq!(
        pick(CastPress { right: false, left: true, ..press }, FIRE_BOLT)
            .unwrap()
            .route_hold_repeat(gesture, |_| true),
        PointerDispatch::Ignore
    );

    feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture, aim: Some(aim) }));
    assert!(!hold.cadence.due(359));
    feed.clear_fire_bolt_aim();
    assert!(hold.cadence.due(360));
    assert_eq!(feed.fire_bolt_gesture(), Some(hold.gesture));
    assert_eq!(feed.take_fire_bolt_aim(hold.gesture), None);

    let recovered =
        PointerCast::press(press, Some(replacement), Some(FRESH), Some(FIRE_BOLT), Some(WORLD), None)
            .unwrap();
    feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture, aim: Some(recovered) }));
    assert_eq!(feed.take_fire_bolt_aim(PointerHoldGesture { edge: 4, ..gesture }), None);
    assert_eq!(
        feed.take_fire_bolt_aim(hold.gesture)
            .unwrap()
            .route_hold_repeat(gesture, |key| key == replacement),
        PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: replacement.id.0 })
    );
    assert_eq!(feed.take_fire_bolt_aim(hold.gesture), None);
    feed.publish_fire_bolt_hold(None);
    assert_eq!(feed.fire_bolt_gesture(), None);
}

#[test]
#[ignore = "requires the local offline English UI mirror and authored mouse state"]
fn fire_ball_left_unit_connected_frame_controls() {
    let target = ActorKey { id: ServerUnitId(17), spawn: 2 };
    for stand in [false, true] {
        let mut window = WindowFixture::new();
        let ui = window.app.ui.as_mut().unwrap();
        ui.snapshot.hud.left_skill = Some(FIRE_BALL);
        ui.snapshot.world_pointer = Some(Arc::new(PointerSnapshot {
            player: Some(OLD),
            units: vec![PointerUnit {
                key: target, depth: 0., hoverable: true, corpse: false,
                allied_pet: false, owned_pet_assignment: None, pet: false, interact: false, title: None,
            }],
            ..Default::default()
        }));
        ui.shift = stand;
        ui.left_button(true);
        let bounds = FrameBounds {
            units: vec![(u64::from(target.spawn) << 32 | u64::from(target.id.0), [940., 420., 40., 40.])],
            ..FrameBounds::default()
        };
        let draw = |window: &mut WindowFixture, bounds: &FrameBounds| {
            window.draw(Some(bounds.clone()), true, FRESH, false)
        };
        let actions = draw(&mut window, &bounds);
        let mut casts = actions.into_iter().filter_map(|action| match action {
            Action::PointerCast(cast) => Some(cast),
            Action::Move { .. } | Action::MoveInPlacement { .. } => panic!("the unit press was consumed"),
            _ => None,
        });
        let cast = casts.next().expect("physical Fire Ball press");
        assert_eq!((cast.hand, cast.stand, cast.target), (CastHand::Left, stand, Some(target)));
        assert_eq!(casts.next(), None);
        if stand && crate::casts::all_skills_hold_on() {
            // With the generic hold, Shift+left is a stand-still hold aimed at the cursor: the press keeps its unit,
            // the hold is not bound to it, and a press whose unit is gone casts at its ground point. Without it the
            // Shift hold stays on the pressed unit like the plain one.
            assert_eq!(cast.route(Some(FIRE_BALL), Some(WORLD), |_| false),
                PointerDispatch::Cast(CastAim::Point { x: FRESH.x, y: FRESH.y }));
            let hold = cast.fire_bolt_gesture.expect("physical Shift-left gesture");
            assert_eq!(hold.kind, PointerHoldKind::LeftGeneric { skill: FIRE_BALL, target: None, stand: true });
            assert_eq!(window.feed.fire_bolt_gesture(), Some(hold));
            continue;
        }
        assert_eq!(cast.route(Some(FIRE_BALL), Some(WORLD), |_| false), PointerDispatch::Ignore);
        let hold = cast.fire_bolt_gesture.expect("physical left-unit gesture");
        assert_eq!(hold.kind, PointerHoldKind::LeftFireBall { target, stand });
        assert_eq!(window.feed.fire_bolt_gesture(), Some(hold));
        assert!(!window.feed.has_fire_bolt_aim(hold));

        draw(&mut window, &bounds);
        assert!(window.feed.has_fire_bolt_aim(hold));
        let ui = window.app.ui.as_mut().unwrap();
        ui.snapshot.movement = Some(crate::play::movement::MovementView { moving: true, ..Default::default() });
        draw(&mut window, &bounds);
        assert_eq!(window.feed.take_fire_bolt_aim(hold), None);
        window.app.ui.as_mut().unwrap().snapshot.movement = None;
        draw(&mut window, &FrameBounds::default());
        assert_eq!(window.feed.take_fire_bolt_aim(hold), None);
        draw(&mut window, &bounds);
        assert_eq!(window.feed.take_fire_bolt_aim(hold).unwrap().route_hold_repeat(hold, |key| key == target),
            PointerDispatch::Cast(CastAim::Unit { unit_type: UNIT_MONSTER, unit_id: target.id.0 }));

        let ui = window.app.ui.as_mut().unwrap();
        if stand {
            ui.shift = false;
        } else {
            ui.left_button(false);
            ui.release_pointer_hold(CastHand::Left, Some(&window.feed));
            assert_eq!(window.feed.fire_bolt_gesture(), None);
        }
        assert!(!draw(&mut window, &bounds).iter().any(|action| matches!(
            action, Action::PointerCast(_) | Action::Move { .. } | Action::MoveInPlacement { .. }
        )));
        assert_eq!(window.feed.fire_bolt_gesture(), None);

        let ui = window.app.ui.as_mut().unwrap();
        ui.left_button(false);
        ui.shift = stand;
        ui.left_button(true);
        assert!(draw(&mut window, &bounds).iter().any(|a| matches!(a, Action::PointerCast(_))));
        window.draw(Some(bounds.clone()), false, FRESH, false);
        assert_eq!(window.feed.fire_bolt_gesture(), None, "focus loss ends either stance");
        assert!(!draw(&mut window, &bounds).iter().any(|a| matches!(a, Action::PointerCast(_))));
        assert_eq!(window.feed.fire_bolt_gesture(), None);
    }
}
