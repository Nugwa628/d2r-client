//! aura-turn 1212 (backlog `state-overlays-aura-turn`): the client side of the classic aura turn.
//!
//! The engine (`d2r_render::map_particles::aura_turn`) shows one linked aura state per unit.
//! Every 50 updates (assumed 2 s at 25 Hz), advance to the next higher active state id or wrap
//! to the lowest. Hidden loops keep running. This includes other players' auras, Druid spirits
//! (147–149), Quickness (157) and warcries (26, 32, 51).
//!
//! [`super::state_commands`] tags linked holds. [`feed`] supplies each unit’s confirmed
//! states with `aura`, `overlay1` or `overlay2`, and no `nooverlays` flag.
//!
//! The reference material is licensed under MIT.
//!
//! Off switch: `D2R_AURA_TURN_ALL=0` (holds untagged, nothing fed: the move scope).

use std::collections::BTreeSet;
use std::sync::OnceLock;

use crate::wire::state_cues::StateRows;

pub const ENV: &str = "D2R_AURA_TURN_ALL";

pub fn on() -> bool {
    std::env::var(ENV).map_or(true, |v| v.trim() != "0")
}

/// The states that take the classic aura turn: states.txt `aura`, an `overlay1` or `overlay2` (a `null` row counts:
/// the classic list holds its overlay), not `nooverlays`.
pub fn turn_states(rows: &StateRows) -> BTreeSet<u16> {
    rows.0
        .iter()
        .enumerate()
        .filter(|(_, row)| row.overlay.aura && !row.overlay.no_overlays && !row.overlay.holds.is_empty())
        .filter_map(|(id, _)| u16::try_from(id).ok())
        .collect()
}

/// [`turn_states`] of the installed states.txt, read once (None without installed files).
pub fn installed() -> Option<&'static BTreeSet<u16>> {
    static STATES: OnceLock<BTreeSet<u16>> = OnceLock::new();
    let rows = StateRows::installed()?;
    Some(STATES.get_or_init(|| {
        let states = turn_states(rows);
        eprintln!("clientwire: aura turn over {} linked states {:?}", states.len(), states);
        states
    }))
}

/// The (unit, aura state) pairs of the confirmed state sets (`WireView::unit_states`) that take the turn.
pub fn turn_pairs(unit_states: &[((u8, u32), Vec<u16>)], turn: &BTreeSet<u16>) -> Vec<((u8, u32), u16)> {
    unit_states
        .iter()
        .filter(|((kind, _), _)| *kind <= 1)
        .flat_map(|(unit, states)| states.iter().filter(|state| turn.contains(state)).map(move |&state| (*unit, state)))
        .collect()
}

/// Once per presented frame: the complete set for the engine turn (nothing under the off switch).
pub fn feed(unit_states: &[((u8, u32), Vec<u16>)]) {
    let pairs = installed().filter(|_| on()).map(|turn| turn_pairs(unit_states, turn)).unwrap_or_default();
    d2r_render::map_particles::aura_turn::set_aura_states(pairs);
}
