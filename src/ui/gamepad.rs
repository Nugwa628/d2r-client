//! Gamepad input layer: device events become a normalized pad state, the `input.pad` hook runs on it before the game
//! reads it, and the bindings turn it into menu navigation and game actions.
//!
//! - **Backends.** [`GamepadBackend`] delivers raw [`PadEvent`]s; the live one ([`GilrsBackend`], Windows with the
//!   feature `world`) reads the devices, tests use [`SyntheticBackend`] and never touch hardware.
//! - **Axes.** Sticks are `-1.0..=1.0` with a radial deadzone, screen oriented (right and down are positive); triggers
//!   are `0.0..=1.0`. A trigger past the axis threshold also sets its `PAD_LT` / `PAD_RT` bit.
//! - **`input.pad`.** [`GamepadLayer::poll`] dispatches the normalized state before any action is derived; a hook may
//!   rewrite it, and a hook that sets `consumed` (or cancels) keeps the frame from emitting actions. With no device
//!   activity and a neutral state the poll returns at once and builds no payload.
//! - **Actions.** Only the commands of the current [`PadContext`] fire. Menu directions repeat while held; a press that
//!   is already down when the context or the consumption changes does not fire.
use std::collections::VecDeque;

use d2_mod::hooks::{InputPad, InputPadPayload};
use d2_mod::{HookPoint, HookRegistry};
use d2r_ui::bindings::{PadAction, PadAxis, PadBindings, PadButton, PadContext, PadInput, PadSettings};

pub const PAD_SOUTH: u32 = PadButton::South.mask();
pub const PAD_EAST: u32 = PadButton::East.mask();
pub const PAD_WEST: u32 = PadButton::West.mask();
pub const PAD_NORTH: u32 = PadButton::North.mask();
pub const PAD_LB: u32 = PadButton::Lb.mask();
pub const PAD_RB: u32 = PadButton::Rb.mask();
pub const PAD_LT: u32 = PadButton::Lt.mask();
pub const PAD_RT: u32 = PadButton::Rt.mask();
pub const PAD_SELECT: u32 = PadButton::Select.mask();
pub const PAD_START: u32 = PadButton::Start.mask();
pub const PAD_L3: u32 = PadButton::L3.mask();
pub const PAD_R3: u32 = PadButton::R3.mask();
pub const PAD_DPAD_UP: u32 = PadButton::DpadUp.mask();
pub const PAD_DPAD_DOWN: u32 = PadButton::DpadDown.mask();
pub const PAD_DPAD_LEFT: u32 = PadButton::DpadLeft.mask();
pub const PAD_DPAD_RIGHT: u32 = PadButton::DpadRight.mask();

/// One raw device event; axis values are as the device reports them (sticks `-1..=1` screen oriented, triggers `0..=1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PadEvent {
    Button { button: PadButton, pressed: bool },
    Axis { axis: PadAxis, value: f32 },
    /// The device went away: every button and axis returns to rest.
    Disconnected,
}

/// A source of [`PadEvent`]s.
pub trait GamepadBackend {
    /// Appends the events since the last call.
    fn poll_events(&mut self, out: &mut Vec<PadEvent>);
    fn is_connected(&self) -> bool;
}

/// The backend of builds without a device layer: never connected, never an event.
#[derive(Debug, Default)]
pub struct NullBackend;

impl GamepadBackend for NullBackend {
    fn poll_events(&mut self, _out: &mut Vec<PadEvent>) {}

    fn is_connected(&self) -> bool {
        false
    }
}

/// A scripted device for tests: events are queued with [`SyntheticBackend::push`] and delivered by the next poll.
#[derive(Debug, Default)]
pub struct SyntheticBackend {
    queue: VecDeque<PadEvent>,
    connected: bool,
}

impl SyntheticBackend {
    /// A connected device with no events.
    pub fn connected() -> Self {
        SyntheticBackend { queue: VecDeque::new(), connected: true }
    }

    pub fn push(&mut self, event: PadEvent) {
        self.queue.push_back(event);
    }

    pub fn press(&mut self, button: PadButton) {
        self.push(PadEvent::Button { button, pressed: true });
    }

    pub fn release(&mut self, button: PadButton) {
        self.push(PadEvent::Button { button, pressed: false });
    }

    pub fn axis(&mut self, axis: PadAxis, value: f32) {
        self.push(PadEvent::Axis { axis, value });
    }

    pub fn set_connected(&mut self, connected: bool) {
        self.connected = connected;
    }
}

impl GamepadBackend for SyntheticBackend {
    fn poll_events(&mut self, out: &mut Vec<PadEvent>) {
        out.extend(self.queue.drain(..));
    }

    fn is_connected(&self) -> bool {
        self.connected
    }
}

#[cfg(all(feature = "world", windows))]
pub use live::GilrsBackend;

/// The backend [`GamepadLayer::live`] uses.
#[cfg(all(feature = "world", windows))]
pub type LiveBackend = GilrsBackend;
#[cfg(not(all(feature = "world", windows)))]
pub type LiveBackend = NullBackend;

#[cfg(all(feature = "world", windows))]
mod live {
    use gilrs::{Axis, Button, EventType, GamepadId, Gilrs};

    use super::{GamepadBackend, PadAxis, PadButton, PadEvent};

    /// The first gamepad that reports an event (Windows Gaming Input through gilrs); the others are ignored until it leaves.
    pub struct GilrsBackend {
        gilrs: Gilrs,
        active: Option<GamepadId>,
    }

    impl GilrsBackend {
        pub fn new() -> Result<Self, String> {
            Gilrs::new().map(|gilrs| GilrsBackend { gilrs, active: None }).map_err(|e| format!("gamepad backend: {e}"))
        }
    }

    fn button(b: Button) -> Option<PadButton> {
        Some(match b {
            Button::South => PadButton::South,
            Button::East => PadButton::East,
            Button::West => PadButton::West,
            Button::North => PadButton::North,
            Button::LeftTrigger => PadButton::Lb,
            Button::RightTrigger => PadButton::Rb,
            Button::Select => PadButton::Select,
            Button::Start => PadButton::Start,
            Button::LeftThumb => PadButton::L3,
            Button::RightThumb => PadButton::R3,
            Button::DPadUp => PadButton::DpadUp,
            Button::DPadDown => PadButton::DpadDown,
            Button::DPadLeft => PadButton::DpadLeft,
            Button::DPadRight => PadButton::DpadRight,
            _ => return None,
        })
    }

    fn trigger(b: Button) -> Option<PadAxis> {
        match b {
            Button::LeftTrigger2 => Some(PadAxis::LeftTrigger),
            Button::RightTrigger2 => Some(PadAxis::RightTrigger),
            _ => None,
        }
    }

    impl GamepadBackend for GilrsBackend {
        fn poll_events(&mut self, out: &mut Vec<PadEvent>) {
            while let Some(ev) = self.gilrs.next_event() {
                if self.active.is_none() && !matches!(ev.event, EventType::Disconnected | EventType::Dropped) {
                    self.active = Some(ev.id);
                }
                if self.active != Some(ev.id) {
                    continue;
                }
                match ev.event {
                    EventType::ButtonPressed(b, _) | EventType::ButtonReleased(b, _) => {
                        let pressed = matches!(ev.event, EventType::ButtonPressed(..));
                        if let Some(button) = button(b) {
                            out.push(PadEvent::Button { button, pressed });
                        } else if let Some(axis) = trigger(b) {
                            out.push(PadEvent::Axis { axis, value: if pressed { 1.0 } else { 0.0 } });
                        }
                    }
                    EventType::ButtonChanged(b, value, _) => {
                        if let Some(axis) = trigger(b) {
                            out.push(PadEvent::Axis { axis, value });
                        }
                    }
                    EventType::AxisChanged(a, value, _) => match a {
                        Axis::LeftStickX => out.push(PadEvent::Axis { axis: PadAxis::LeftX, value }),
                        Axis::LeftStickY => out.push(PadEvent::Axis { axis: PadAxis::LeftY, value: -value }),
                        Axis::RightStickX => out.push(PadEvent::Axis { axis: PadAxis::RightX, value }),
                        Axis::RightStickY => out.push(PadEvent::Axis { axis: PadAxis::RightY, value: -value }),
                        _ => {}
                    },
                    EventType::Disconnected => {
                        self.active = None;
                        out.push(PadEvent::Disconnected);
                    }
                    _ => {}
                }
            }
        }

        fn is_connected(&self) -> bool {
            self.active.is_some_and(|id| self.gilrs.connected_gamepad(id).is_some())
        }
    }
}

/// The normalized pad state of one frame (what `input.pad` sees).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PadState {
    pub buttons: u32,
    pub left_x: f32,
    pub left_y: f32,
    pub right_x: f32,
    pub right_y: f32,
    pub left_trigger: f32,
    pub right_trigger: f32,
}

impl PadState {
    pub fn axis(&self, axis: PadAxis) -> f32 {
        match axis {
            PadAxis::LeftX => self.left_x,
            PadAxis::LeftY => self.left_y,
            PadAxis::RightX => self.right_x,
            PadAxis::RightY => self.right_y,
            PadAxis::LeftTrigger => self.left_trigger,
            PadAxis::RightTrigger => self.right_trigger,
        }
    }

    pub fn pressed(&self, button: PadButton) -> bool {
        self.buttons & button.mask() != 0
    }

    fn payload(&self) -> InputPadPayload {
        InputPadPayload {
            buttons: self.buttons,
            left_x: self.left_x,
            left_y: self.left_y,
            right_x: self.right_x,
            right_y: self.right_y,
            left_trigger: self.left_trigger,
            right_trigger: self.right_trigger,
            consumed: false,
        }
    }

    /// The state a hook left in its payload, forced back into range.
    fn from_payload(p: &InputPadPayload) -> PadState {
        let stick = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(-1.0, 1.0) };
        let trig = |v: f32| if v.is_nan() { 0.0 } else { v.clamp(0.0, 1.0) };
        PadState {
            buttons: p.buttons & PadButton::ALL.iter().fold(0, |m, b| m | b.mask()),
            left_x: stick(p.left_x),
            left_y: stick(p.left_y),
            right_x: stick(p.right_x),
            right_y: stick(p.right_y),
            left_trigger: trig(p.left_trigger),
            right_trigger: trig(p.right_trigger),
        }
    }
}

/// What one poll produced.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GamepadFrame {
    pub state: PadState,
    pub connected: bool,
    /// An `input.pad` hook consumed the frame: no action below fires.
    pub consumed: bool,
    /// Menu commands of this frame in command order, directions including their repeats (menu context only).
    pub menu: Vec<PadAction>,
    /// Game commands that went down this frame (game context only).
    pub pressed: Vec<PadAction>,
    /// Game commands that went up this frame (game context only).
    pub released: Vec<PadAction>,
}

const MENU_DIRECTIONS: [PadAction; 4] = [PadAction::MenuUp, PadAction::MenuDown, PadAction::MenuLeft, PadAction::MenuRight];

#[derive(Clone, Copy, Debug, Default)]
struct Hold {
    held_s: f32,
    repeating: bool,
    since_s: f32,
}

/// Radial deadzone: the vector inside it is zero, outside it rescales so the edge of the deadzone is 0 and full travel is 1.
fn stick(x: f32, y: f32, deadzone: f32) -> (f32, f32) {
    let (x, y) = if x.is_finite() && y.is_finite() { (x, y) } else { (0.0, 0.0) };
    let mag = x.hypot(y);
    if mag <= deadzone || mag == 0.0 {
        return (0.0, 0.0);
    }
    let scale = ((mag - deadzone) / (1.0 - deadzone)).min(1.0) / mag;
    ((x * scale).clamp(-1.0, 1.0), (y * scale).clamp(-1.0, 1.0))
}

fn trigger(v: f32, deadzone: f32) -> f32 {
    if !v.is_finite() || v <= deadzone {
        return 0.0;
    }
    ((v - deadzone) / (1.0 - deadzone)).clamp(0.0, 1.0)
}

/// The gamepad layer over one backend.
pub struct GamepadLayer<B: GamepadBackend = LiveBackend> {
    backend: B,
    context: PadContext,
    buttons: u32,
    raw: [f32; 6],
    events: Vec<PadEvent>,
    last: PadState,
    down: [bool; PadAction::ALL.len()],
    holds: [Hold; 4],
    resync: bool,
}

impl GamepadLayer<LiveBackend> {
    /// The layer over the live device backend of this build.
    pub fn live() -> Result<Self, String> {
        #[cfg(all(feature = "world", windows))]
        let backend = GilrsBackend::new()?;
        #[cfg(not(all(feature = "world", windows)))]
        let backend = NullBackend;
        Ok(GamepadLayer::new(backend))
    }
}

impl<B: GamepadBackend> GamepadLayer<B> {
    pub fn new(backend: B) -> Self {
        GamepadLayer {
            backend,
            context: PadContext::Game,
            buttons: 0,
            raw: [0.0; 6],
            events: Vec::new(),
            last: PadState::default(),
            down: [false; PadAction::ALL.len()],
            holds: [Hold::default(); 4],
            resync: false,
        }
    }

    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    pub fn context(&self) -> PadContext {
        self.context
    }

    /// Switches between menu and game commands; whatever is held at that moment must be released and pressed again to fire.
    pub fn set_context(&mut self, context: PadContext) {
        if self.context != context {
            self.context = context;
            self.resync = true;
        }
    }

    fn apply(&mut self, event: PadEvent) {
        match event {
            PadEvent::Button { button, pressed } => {
                if pressed {
                    self.buttons |= button.mask();
                } else {
                    self.buttons &= !button.mask();
                }
            }
            PadEvent::Axis { axis, value } => self.raw[axis as usize] = value,
            PadEvent::Disconnected => {
                self.buttons = 0;
                self.raw = [0.0; 6];
            }
        }
    }

    fn normalize(&self, s: &PadSettings) -> PadState {
        let (left_x, left_y) = stick(self.raw[PadAxis::LeftX as usize], self.raw[PadAxis::LeftY as usize], s.stick_deadzone);
        let (right_x, right_y) = stick(self.raw[PadAxis::RightX as usize], self.raw[PadAxis::RightY as usize], s.stick_deadzone);
        let left_trigger = trigger(self.raw[PadAxis::LeftTrigger as usize], s.trigger_deadzone);
        let right_trigger = trigger(self.raw[PadAxis::RightTrigger as usize], s.trigger_deadzone);
        let mut buttons = self.buttons;
        if left_trigger >= s.axis_press {
            buttons |= PAD_LT;
        }
        if right_trigger >= s.axis_press {
            buttons |= PAD_RT;
        }
        PadState { buttons, left_x, left_y, right_x, right_y, left_trigger, right_trigger }
    }

    /// Whether `input` is held in `state`; a stick direction must also be the stronger axis of its stick (no diagonals in menus).
    fn active(input: PadInput, state: &PadState, press: f32) -> bool {
        match input {
            PadInput::Button(b) => state.pressed(b),
            PadInput::Axis(axis, positive) => {
                let v = state.axis(axis);
                let along = if positive { v } else { -v };
                let other = match axis {
                    PadAxis::LeftX => Some(state.left_y),
                    PadAxis::LeftY => Some(state.left_x),
                    PadAxis::RightX => Some(state.right_y),
                    PadAxis::RightY => Some(state.right_x),
                    _ => None,
                };
                along >= press && other.is_none_or(|o| along >= o.abs())
            }
        }
    }

    fn command_down(bindings: &PadBindings, action: PadAction, state: &PadState) -> bool {
        (0..2).filter_map(|slot| bindings.get(action, slot)).any(|i| Self::active(i, state, bindings.settings.axis_press))
    }

    /// Reads the device, dispatches `input.pad`, and returns the frame's state and actions.
    pub fn poll(&mut self, hooks: &HookRegistry, bindings: &PadBindings, dt_s: f32) -> GamepadFrame {
        let mut events = std::mem::take(&mut self.events);
        events.clear();
        self.backend.poll_events(&mut events);
        let activity = !events.is_empty();
        for e in events.drain(..) {
            self.apply(e);
        }
        self.events = events;
        let connected = self.backend.is_connected();

        let settings = bindings.settings.sanitized();
        let mut state = self.normalize(&settings);
        if !activity && state == self.last && state == PadState::default() && !self.resync && !self.down.contains(&true) {
            return GamepadFrame { state, connected, ..GamepadFrame::default() };
        }

        let mut consumed = false;
        if hooks.has_hooks(InputPad::ID) {
            let mut payload = state.payload();
            let report = hooks.dispatch::<InputPad>(&mut payload);
            if !report.errors.is_empty() {
                crate::mods::record_dispatch_errors(&report);
            }
            consumed = payload.consumed || report.cancelled;
            state = PadState::from_payload(&payload);
        }
        self.last = state;

        let mut frame = GamepadFrame { state, connected, consumed, ..GamepadFrame::default() };
        let silent = consumed || self.resync;
        self.resync = false;
        self.advance(bindings, &state, dt_s.max(0.0), silent, &mut frame);
        frame
    }

    /// Updates the held flags and repeat timers; the commands are only reported when `silent` is false.
    fn advance(&mut self, bindings: &PadBindings, state: &PadState, dt_s: f32, silent: bool, frame: &mut GamepadFrame) {
        let s = bindings.settings.sanitized();
        for action in PadAction::ALL {
            let idx = action as usize;
            let was = self.down[idx];
            let now = Self::command_down(bindings, action, state) && action.command().context == self.context;
            self.down[idx] = now;
            let direction = MENU_DIRECTIONS.iter().position(|d| *d == action);
            let fire = match direction {
                Some(d) => {
                    let hold = &mut self.holds[d];
                    if !now {
                        *hold = Hold::default();
                        false
                    } else if !was {
                        *hold = Hold::default();
                        true
                    } else {
                        hold.held_s += dt_s;
                        if !hold.repeating {
                            let due = hold.held_s >= s.repeat_delay_s;
                            if due {
                                *hold = Hold { held_s: hold.held_s, repeating: true, since_s: 0.0 };
                            }
                            due
                        } else {
                            hold.since_s += dt_s;
                            let due = hold.since_s >= s.repeat_interval_s;
                            if due {
                                hold.since_s = (hold.since_s - s.repeat_interval_s).min(s.repeat_interval_s);
                            }
                            due
                        }
                    }
                }
                None => now && !was,
            };
            if silent {
                continue;
            }
            match action.command().context {
                PadContext::Menu if fire => frame.menu.push(action),
                PadContext::Game if fire => frame.pressed.push(action),
                PadContext::Game if was && !now => frame.released.push(action),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    use d2_mod::{HookFlow, Phase};

    use super::*;

    fn layer() -> GamepadLayer<SyntheticBackend> {
        GamepadLayer::new(SyntheticBackend::connected())
    }

    fn poll(l: &mut GamepadLayer<SyntheticBackend>, dt: f32) -> GamepadFrame {
        l.poll(&HookRegistry::new(), &PadBindings::default(), dt)
    }

    fn menu_layer() -> GamepadLayer<SyntheticBackend> {
        let mut l = layer();
        l.set_context(PadContext::Menu);
        poll(&mut l, 0.0);
        l
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn the_button_bits_are_the_stable_mask() {
        let all = [
            PAD_SOUTH, PAD_EAST, PAD_WEST, PAD_NORTH, PAD_LB, PAD_RB, PAD_LT, PAD_RT, PAD_SELECT, PAD_START, PAD_L3, PAD_R3,
            PAD_DPAD_UP, PAD_DPAD_DOWN, PAD_DPAD_LEFT, PAD_DPAD_RIGHT,
        ];
        for (i, m) in all.into_iter().enumerate() {
            assert_eq!(m, 1 << i);
        }
        let mut l = layer();
        l.backend_mut().press(PadButton::South);
        l.backend_mut().press(PadButton::DpadRight);
        l.backend_mut().press(PadButton::R3);
        assert_eq!(poll(&mut l, 0.0).state.buttons, PAD_SOUTH | PAD_DPAD_RIGHT | PAD_R3);
        l.backend_mut().release(PadButton::South);
        assert_eq!(poll(&mut l, 0.0).state.buttons, PAD_DPAD_RIGHT | PAD_R3);
    }

    #[test]
    fn the_stick_deadzone_is_radial_and_rescales_to_full_travel() {
        let mut l = layer();
        l.backend_mut().axis(PadAxis::LeftX, 0.1);
        l.backend_mut().axis(PadAxis::LeftY, 0.1);
        let f = poll(&mut l, 0.0);
        assert_eq!((f.state.left_x, f.state.left_y), (0.0, 0.0), "magnitude 0.14 is inside the 0.2 deadzone");
        l.backend_mut().axis(PadAxis::LeftX, -0.6);
        l.backend_mut().axis(PadAxis::LeftY, 0.0);
        l.backend_mut().axis(PadAxis::RightY, 1.0);
        let f = poll(&mut l, 0.0);
        assert!(near(f.state.left_x, -0.5) && f.state.left_y == 0.0);
        assert!(near(f.state.right_y, 1.0) && f.state.right_x == 0.0, "right stick is independent");
    }

    #[test]
    fn stick_values_normalize_into_range() {
        assert_eq!(stick(0.1, 0.1, 0.2), (0.0, 0.0));
        assert_eq!(stick(0.2, 0.0, 0.2), (0.0, 0.0), "the deadzone edge is zero");
        let (x, y) = stick(1.0, 0.0, 0.2);
        assert!(near(x, 1.0) && y == 0.0);
        let (x, y) = stick(-0.6, 0.0, 0.2);
        assert!(near(x, -0.5) && y == 0.0, "(0.6 - 0.2) / 0.8");
        let (x, y) = stick(1.0, 1.0, 0.2);
        assert!(x <= 1.0 && y <= 1.0 && near(x, y), "a corner is clamped to the unit square");
        assert_eq!(stick(f32::NAN, 0.5, 0.2), (0.0, 0.0));
        assert_eq!(stick(5.0, 0.0, 0.0), (1.0, 0.0), "overrange clamps");
    }

    #[test]
    fn triggers_normalize_to_zero_through_one() {
        assert_eq!(trigger(0.03, 0.05), 0.0);
        assert!(near(trigger(0.525, 0.05), 0.5));
        assert_eq!(trigger(1.5, 0.05), 1.0);
        assert_eq!(trigger(-0.2, 0.05), 0.0);
        assert_eq!(trigger(f32::NAN, 0.05), 0.0);
        let mut l = layer();
        l.backend_mut().axis(PadAxis::RightTrigger, 0.3);
        let f = poll(&mut l, 0.0);
        assert!(f.state.right_trigger > 0.0 && f.state.right_trigger < 0.5);
        assert_eq!(f.state.buttons & PAD_RT, 0, "below the press threshold");
        l.backend_mut().axis(PadAxis::RightTrigger, 0.8);
        let f = poll(&mut l, 0.0);
        assert_eq!(f.state.buttons & PAD_RT, PAD_RT, "past it the digital bit is set");
        l.backend_mut().axis(PadAxis::RightTrigger, 0.0);
        assert_eq!(poll(&mut l, 0.0).state.buttons & PAD_RT, 0);
    }

    #[test]
    fn a_neutral_pad_without_hooks_returns_at_once() {
        let mut l = layer();
        let hooks = HookRegistry::new();
        let seen = Arc::new(AtomicUsize::new(0));
        let n = Arc::clone(&seen);
        hooks.register::<InputPad, _>("t", Phase::Before, 0, move |_| {
            n.fetch_add(1, Ordering::Relaxed);
            HookFlow::Continue
        });
        let b = PadBindings::default();
        for _ in 0..5 {
            let f = l.poll(&hooks, &b, 0.016);
            assert_eq!(f, GamepadFrame { connected: true, ..GamepadFrame::default() });
        }
        assert_eq!(seen.load(Ordering::Relaxed), 0, "no activity, no payload, no dispatch");
        l.backend_mut().press(PadButton::North);
        l.poll(&hooks, &b, 0.016);
        l.poll(&hooks, &b, 0.016);
        assert_eq!(seen.load(Ordering::Relaxed), 2, "a held input dispatches every frame");
        l.backend_mut().release(PadButton::North);
        l.poll(&hooks, &b, 0.016);
        l.poll(&hooks, &b, 0.016);
        assert_eq!(seen.load(Ordering::Relaxed), 3, "the release frame dispatches, the idle one after it does not");
    }

    #[test]
    fn a_disconnected_device_rests_every_input() {
        let mut l = layer();
        l.backend_mut().press(PadButton::South);
        l.backend_mut().axis(PadAxis::LeftX, 1.0);
        assert!(poll(&mut l, 0.0).state != PadState::default());
        l.backend_mut().push(PadEvent::Disconnected);
        l.backend_mut().set_connected(false);
        let f = poll(&mut l, 0.0);
        assert_eq!(f.state, PadState::default());
        assert!(!f.connected);
        let mut dead = GamepadLayer::new(NullBackend);
        assert_eq!(dead.poll(&HookRegistry::new(), &PadBindings::default(), 0.016), GamepadFrame::default());
    }

    #[test]
    fn the_input_pad_hook_sees_the_state_and_can_consume_it() {
        let mut l = layer();
        let hooks = HookRegistry::new();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        let consume = Arc::new(AtomicUsize::new(0));
        let flag = Arc::clone(&consume);
        hooks.register::<InputPad, _>("t", Phase::Before, 0, move |p| {
            sink.lock().unwrap().push(p.clone());
            p.consumed = flag.load(Ordering::Relaxed) == 1;
            HookFlow::Continue
        });
        let b = PadBindings::default();
        l.backend_mut().press(PadButton::South);
        l.backend_mut().axis(PadAxis::LeftX, 1.0);
        let f = l.poll(&hooks, &b, 0.016);
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].buttons, PAD_SOUTH);
            assert!(near(seen[0].left_x, 1.0));
            assert!(!seen[0].consumed);
        }
        assert!(!f.consumed);
        assert_eq!(f.pressed, vec![PadAction::PrimaryAttack]);

        consume.store(1, Ordering::Relaxed);
        l.backend_mut().release(PadButton::South);
        l.backend_mut().press(PadButton::East);
        let f = l.poll(&hooks, &b, 0.016);
        assert!(f.consumed);
        assert!(f.pressed.is_empty() && f.released.is_empty() && f.menu.is_empty(), "a consumed frame fires nothing");
        assert_eq!(f.state.buttons, PAD_EAST, "the state is still reported");

        consume.store(0, Ordering::Relaxed);
        let f = l.poll(&hooks, &b, 0.016);
        assert!(!f.consumed);
        assert!(f.pressed.is_empty(), "East went down while consumed and does not fire late");
        l.backend_mut().release(PadButton::East);
        let f = l.poll(&hooks, &b, 0.016);
        assert_eq!(f.released, vec![PadAction::SecondaryAttack]);
    }

    #[test]
    fn a_cancelling_hook_consumes_and_a_rewrite_changes_what_fires() {
        let b = PadBindings::default();
        let mut l = layer();
        let cancel = HookRegistry::new();
        cancel.register::<InputPad, _>("t", Phase::Before, 0, |_| HookFlow::Cancel);
        l.backend_mut().press(PadButton::South);
        let f = l.poll(&cancel, &b, 0.016);
        assert!(f.consumed && f.pressed.is_empty());

        let mut l = layer();
        let rewrite = HookRegistry::new();
        rewrite.register::<InputPad, _>("t", Phase::Before, 0, |p| {
            p.buttons = PAD_WEST | 0xFFFF_0000;
            p.left_x = f32::NAN;
            p.right_x = 9.0;
            HookFlow::Continue
        });
        l.backend_mut().press(PadButton::South);
        let f = l.poll(&rewrite, &b, 0.016);
        assert_eq!(f.state.buttons, PAD_WEST, "unknown bits are dropped");
        assert_eq!((f.state.left_x, f.state.right_x), (0.0, 1.0));
        assert_eq!(f.pressed, vec![PadAction::Interact]);
    }

    #[test]
    fn game_commands_fire_on_edges_with_stick_and_trigger_sources() {
        let mut l = layer();
        l.backend_mut().axis(PadAxis::RightTrigger, 1.0);
        l.backend_mut().press(PadButton::Select);
        let f = poll(&mut l, 0.016);
        assert_eq!(f.pressed, vec![PadAction::PrimaryAttack, PadAction::Automap]);
        let f = poll(&mut l, 0.016);
        assert!(f.pressed.is_empty() && f.released.is_empty(), "held is not an edge");
        l.backend_mut().axis(PadAxis::RightTrigger, 0.0);
        let f = poll(&mut l, 0.016);
        assert_eq!(f.released, vec![PadAction::PrimaryAttack]);
        assert!(f.menu.is_empty(), "the game context emits no menu command");
    }

    #[test]
    fn menu_commands_fire_once_per_press_in_the_menu_context_only() {
        let mut l = menu_layer();
        l.backend_mut().press(PadButton::South);
        l.backend_mut().press(PadButton::Rb);
        let f = poll(&mut l, 0.016);
        assert_eq!(f.menu, vec![PadAction::Confirm, PadAction::TabNext]);
        assert!(f.pressed.is_empty());
        assert!(poll(&mut l, 0.016).menu.is_empty());
        l.backend_mut().release(PadButton::South);
        l.backend_mut().release(PadButton::Rb);
        poll(&mut l, 0.016);
        l.backend_mut().press(PadButton::East);
        l.backend_mut().press(PadButton::Lb);
        assert_eq!(poll(&mut l, 0.016).menu, vec![PadAction::Cancel, PadAction::TabPrev]);
    }

    #[test]
    fn a_held_menu_direction_waits_then_repeats_at_the_interval() {
        let mut l = menu_layer();
        l.backend_mut().press(PadButton::DpadDown);
        assert_eq!(poll(&mut l, 0.016).menu, vec![PadAction::MenuDown], "the press fires at once");
        let mut fired = Vec::new();
        let mut t = 0.0f32;
        for _ in 0..80 {
            t += 0.016;
            if !poll(&mut l, 0.016).menu.is_empty() {
                fired.push(t);
            }
        }
        assert!(fired[0] >= 0.4 - 1e-3 && fired[0] < 0.4 + 0.017, "first repeat after the 0.4 s delay, got {:?}", fired[0]);
        for pair in fired.windows(2) {
            let gap = pair[1] - pair[0];
            assert!((0.12 - 0.016..=0.12 + 0.016).contains(&gap), "repeat gap {gap}");
        }
        assert!(fired.len() >= 7, "{fired:?}");
        l.backend_mut().release(PadButton::DpadDown);
        poll(&mut l, 0.016);
        assert!(poll(&mut l, 5.0).menu.is_empty(), "a release stops the repeat");
        l.backend_mut().press(PadButton::DpadDown);
        assert_eq!(poll(&mut l, 0.016).menu, vec![PadAction::MenuDown], "and a new press starts over");
        assert!(poll(&mut l, 0.2).menu.is_empty(), "inside the initial delay again");
    }

    #[test]
    fn a_long_frame_gives_one_repeat_not_a_burst() {
        let mut l = menu_layer();
        l.backend_mut().press(PadButton::DpadUp);
        poll(&mut l, 0.016);
        assert_eq!(poll(&mut l, 3.0).menu, vec![PadAction::MenuUp]);
        assert_eq!(poll(&mut l, 3.0).menu, vec![PadAction::MenuUp]);
    }

    #[test]
    fn the_left_stick_navigates_with_its_dominant_axis_and_repeats() {
        let mut l = menu_layer();
        l.backend_mut().axis(PadAxis::LeftX, 0.3);
        assert!(poll(&mut l, 0.016).menu.is_empty(), "below the press threshold");
        l.backend_mut().axis(PadAxis::LeftX, 0.95);
        l.backend_mut().axis(PadAxis::LeftY, 0.55);
        assert_eq!(poll(&mut l, 0.016).menu, vec![PadAction::MenuRight], "the weaker axis of a diagonal stays quiet");
        l.backend_mut().axis(PadAxis::LeftX, 0.0);
        l.backend_mut().axis(PadAxis::LeftY, -1.0);
        let f = poll(&mut l, 0.016);
        assert_eq!(f.menu, vec![PadAction::MenuUp], "stick up is negative y");
        assert!(poll(&mut l, 0.5).menu.contains(&PadAction::MenuUp), "and it repeats like the D-pad");
    }

    #[test]
    fn a_held_input_does_not_fire_when_the_context_changes() {
        let mut l = layer();
        l.backend_mut().press(PadButton::South);
        assert_eq!(poll(&mut l, 0.016).pressed, vec![PadAction::PrimaryAttack]);
        l.set_context(PadContext::Menu);
        let f = poll(&mut l, 0.016);
        assert!(f.menu.is_empty() && f.pressed.is_empty() && f.released.is_empty(), "the held South does not confirm");
        l.backend_mut().release(PadButton::South);
        poll(&mut l, 0.016);
        l.backend_mut().press(PadButton::South);
        assert_eq!(poll(&mut l, 0.016).menu, vec![PadAction::Confirm]);
    }

    #[test]
    fn rebinding_moves_the_command_and_the_settings_apply() {
        let hooks = HookRegistry::new();
        let mut b = PadBindings::default();
        b.assign(PadAction::Confirm, 0, PadInput::Button(PadButton::West));
        let mut l = layer();
        l.set_context(PadContext::Menu);
        l.backend_mut().press(PadButton::South);
        assert!(l.poll(&hooks, &b, 0.016).menu.is_empty(), "South no longer confirms");
        l.backend_mut().release(PadButton::South);
        l.poll(&hooks, &b, 0.016);
        l.backend_mut().press(PadButton::West);
        assert_eq!(l.poll(&hooks, &b, 0.016).menu, vec![PadAction::Confirm]);

        b.settings.stick_deadzone = 0.5;
        l.backend_mut().axis(PadAxis::RightX, 0.4);
        assert_eq!(l.poll(&hooks, &b, 0.016).state.right_x, 0.0, "inside the widened deadzone");
        b.settings.stick_deadzone = 0.1;
        assert!(l.poll(&hooks, &b, 0.016).state.right_x > 0.0);
    }
}
