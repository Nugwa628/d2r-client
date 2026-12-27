//! One decision per received button edge. Repeated redraws and held routes have no trace ticket.
use d2_gs::d2gs::Position;
use std::fmt;
use winit::event::MouseButton;

pub(super) fn enabled() -> bool {
    let on = crate::world_pointer::physical_press_trace_enabled();
    if on {
        eprintln!("move: physical press tracing enabled");
    }
    on
}

#[derive(Clone, Copy)]
pub(super) struct Edge {
    button: MouseButton,
    pub(super) id: u64,
    pixel: [f32; 2],
}

impl Edge {
    pub(super) fn down(enabled: bool, button: MouseButton, id: u64, pixel: [f32; 2]) -> Option<Self> {
        if enabled {
            #[cfg(windows)]
            let swapped = {
                use windows_sys::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_SWAPBUTTON};
                // SAFETY: this system metric reads the current logical mouse mapping and takes no pointer.
                Some(unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0)
            };
            #[cfg(not(windows))]
            let swapped: Option<bool> = None;
            eprintln!("move: physical down button={button:?} edge={id} pixel={pixel:?} swapped={swapped:?}");
            Some(Self { button, id, pixel })
        } else {
            None
        }
    }
}

pub(super) fn finish(ticket: &mut Option<Edge>, detail: impl fmt::Display) {
    if let Some(Edge { button, id, pixel }) = ticket.take() {
        eprintln!("move: press decision button={button:?} edge={id} pixel={pixel:?} {detail}");
    }
}

#[derive(Clone, Copy)]
pub(super) struct Ground {
    pub aim: Option<[f32; 2]>,
    pub origin: Option<Position>,
    pub source: &'static str,
    /// The actual post-spacing goal and result seen by MoveInput. An absent outer option
    /// means MoveInput never called the route callback for this press.
    pub route: Option<(Position, Option<Position>)>,
}

impl Ground {
    pub(super) fn no_offer(&self) -> &'static str {
        match (self.aim, self.route) {
            (None, _) => "missing-floor",
            (_, None) => "no-route-attempt",
            (_, Some((_, None))) => "blocked-route",
            (_, Some((_, Some(_)))) => "endpoint-suppressed",
        }
    }
}

impl fmt::Display for Ground {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let goal = self.route.map(|(goal, _)| goal);
        let end = self.route.and_then(|(_, end)| end);
        write!(out, "aim={:?} origin={:?} origin_source={} goal={goal:?} end={end:?}",
            self.aim, self.origin, self.source)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Hold {
    pub left: Option<u64>,
    pub right: Option<u64>,
    pub force: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum HeldResult {
    AcquireTimeout, Occluded, SurfaceLost, FocusLoss, WorldAttachment, WindowHidden,
    Frame {
        left_gate: &'static str, decision: &'static str, scope: &'static str, right: &'static str, mouse_walk: bool,
        busy: bool, chat: bool, picker: bool, stash: bool,
    },
}

/// Explain the existing left_down conjunction using its actual operands in evaluation order.
pub(super) fn left_gate(down: bool, edge: Option<u64>, normal: bool, same: bool, taken: bool, owner: &'static str) -> &'static str {
    if !down { "window-up" }
    else if edge.is_none() { "ground-edge-retired" }
    else if !normal { "input-unavailable" }
    else if !same { "another-or-consumed-press" }
    else if taken { owner }
    else { "eligible" }
}

use d2_gs::area_state::RoomMessage;

#[derive(Default)]
pub(super) struct Held {
    input: Option<Hold>,
    previous: Option<HeldResult>,
    pub added: Option<RoomMessage>,
    pub removed: Option<RoomMessage>,
}

impl Held {
    pub(super) fn rearm(&mut self) {
        self.previous = None;
    }

    pub(super) fn room_changed(&mut self, before: &[RoomMessage], after: &[RoomMessage]) {
        self.added = after.iter().find(|r| !before.contains(r)).copied();
        self.removed = before.iter().find(|r| !after.contains(r)).copied();
        self.rearm();
    }

    /// Report re-entry into a state while keeping identical redraws quiet.
    pub(super) fn first(&mut self, input: Hold, reason: HeldResult) -> bool {
        let changed = self.input != Some(input) || self.previous != Some(reason);
        self.input = Some(input);
        self.previous = Some(reason);
        changed
    }
}

pub(super) fn force_slots(keys: &d2r_ui::bindings::game_keys::GameKeys) -> [Option<d2r_ui::bindings::Input>; 2] {
    keys.by_id(super::move_input::FORCE_MOVE)
}

pub(super) fn force_binding(keys: &d2r_ui::bindings::game_keys::GameKeys, key: u16) -> bool {
    use d2r_ui::bindings::Input;
    force_slots(keys).into_iter().flatten().any(|binding| matches!(binding, Input::Key(k) | Input::ShiftKey(k) if k == key))
}


#[cfg(test)]
mod transition_tests {
    use super::*;

    #[test]
    fn force_slots_have_no_fallback_after_an_explicit_unbind() {
        use d2r_ui::bindings::{game_keys::GameKeys, Input};
        let mut keys = GameKeys::defaults();
        assert_eq!(force_slots(&keys), [Some(Input::Key(0x45)), None]);
        assert!(force_binding(&keys, 0x45));
        keys.set_by_id(super::super::move_input::FORCE_MOVE, [None, None]);
        assert_eq!(force_slots(&keys), [None, None]);
        assert!(!force_binding(&keys, 0x45));
    }

    #[test]
    fn left_gate_follows_the_existing_left_down_conditions() {
        for down in [false, true] {
            for edge in [None, Some(7)] {
                for normal in [false, true] {
                    for same in [false, true] {
                        for taken in [false, true] {
                            let why = left_gate(down, edge, normal, same, taken, "npc");
                            assert_eq!(why == "eligible", down && edge.is_some() && normal && same && !taken);
                        }
                    }
                }
            }
        }
        assert_eq!(left_gate(true, None, true, true, false, "none"), "ground-edge-retired");
        assert_eq!(left_gate(true, Some(7), true, true, true, "left-cast"), "left-cast");
    }

    #[test]
    fn repeats_are_quiet_and_returning_to_a_reason_is_visible() {
        let mut trace = Held::default();
        let hold = Hold { left: None, right: Some(3), force: true };
        let frame = |scope| HeldResult::Frame {
            left_gate: "window-up", decision: "outside-world-scope", scope, right: "skill-only", mouse_walk: false, busy: false, chat: false, picker: false, stash: false,
        };
        assert!(trace.first(hold, frame("hud")));
        for _ in 0..1000 { assert!(!trace.first(hold, frame("hud"))); }
        assert!(trace.first(hold, frame("panel")));
        assert!(trace.first(hold, frame("hud")));
        assert!(trace.first(Hold { right: Some(4), ..hold }, frame("hud")));
        trace.rearm();
        assert!(trace.first(hold, frame("hud")));
    }
}
