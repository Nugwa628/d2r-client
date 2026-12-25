//! Determine which units draw see-through. This covers Assassin Fade (also from
//! the Treachery runeword on any class or mercenary) and ghostly champions. The translucent draw belongs to equip
//! (shared with ethereal weapons); this module only answers per unit.
//!
//! The per-unit state store is `state_cues::StateCues::units` (W4.4). It covers players, mercenaries and monsters,
//! fed by 0xA7 / 0xA8 / 0xA9 / 0xAA, dropped at 0x0A and at an act load. `WireView::unit_states` publishes it.
//!
//! - On entering view, 0x59 (player) or 0xAC (monster or hireling) precedes a 0xAA state list.
//!   States with `nosend` clear include Fade (159). 0xA7 and 0xA8 enable it, 0xA9 removes it.
//! - A ghostly monster uses translucency on every layer. Read the monster-type bit 0x40 in 0xAC.
//!   The corresponding monumod.txt modifier is row 36.
//! - Fade has group 2, four `r*blue` flags, `overlay1` set to `fade` and `stat` set to `poisonresist`.
//!   No states.txt column specifies translucency. Applying it to the whole unit and equipment
//!   while Fade is active is tentative. The retail rendering mechanism remains unknown.
//!
//! Off switch: `D2R_CLIENT_SEE_THROUGH=0` (no unit reports see-through).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use super::state_cues::StateRows;

pub const OFF_ENV: &str = "D2R_CLIENT_SEE_THROUGH";
/// states.txt row name of Assassin Fade (also cast by Treachery).
pub const FADE_STATE: &str = "fade";
/// The installed row id of `fade` (used when states.txt is not installed).
pub const FADE_STATE_ID: u16 = 159;
const UNIT_MONSTER: u8 = 1;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(OFF_ENV).map_or(true, |v| v != "0"))
}

/// Why a unit draws see-through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SeeThrough {
    /// Ghostly champion with 0xAC bit 0x40 set.
    Ghostly,
    /// A state that makes the unit see-through (HYPOTHESIS for D2R: `fade`).
    State(u16),
}

/// The state ids that draw see-through: `fade` by the installed row name, else row 159.
pub fn see_through_states(rows: Option<&StateRows>) -> BTreeSet<u16> {
    let fade = rows
        .and_then(|r| r.0.iter().position(|row| row.name.eq_ignore_ascii_case(FADE_STATE)))
        .and_then(|i| u16::try_from(i).ok())
        .unwrap_or(FADE_STATE_ID);
    BTreeSet::from([fade])
}

/// One unit. `states`: its state set; `ghostly`: the 0xAC bit of a monster.
pub fn of_unit(unit_type: u8, states: Option<&BTreeSet<u16>>, ghostly: bool, see_through: &BTreeSet<u16>) -> Option<SeeThrough> {
    if unit_type == UNIT_MONSTER && ghostly {
        return Some(SeeThrough::Ghostly);
    }
    states?.iter().find(|s| see_through.contains(s)).map(|&s| SeeThrough::State(s))
}

/// Every unit of the state store plus the ghostly monsters.
pub fn all(units: &BTreeMap<(u8, u32), BTreeSet<u16>>, ghostly: impl IntoIterator<Item = u32>, see_through: &BTreeSet<u16>) -> Vec<((u8, u32), SeeThrough)> {
    let mut out: BTreeMap<(u8, u32), SeeThrough> = BTreeMap::new();
    for id in ghostly {
        out.insert((UNIT_MONSTER, id), SeeThrough::Ghostly);
    }
    for (&key, states) in units {
        if let (false, Some(s)) = (out.contains_key(&key), of_unit(key.0, Some(states), false, see_through)) {
            out.insert(key, s);
        }
    }
    out.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::world::ClientWorld;

    #[test]
    fn wire_see_through_from_fade_and_ghostly() {
        // Authored rows: `fade` at row 2 here; without rows the installed id 159.
        let rows = StateRows::parse(b"state\t*ID\tonsound\toffsound\tnotondead\nnone\t0\t\t\t0\nfreeze\t1\t\t\t0\nfade\t2\t\t\t0\n").unwrap();
        assert_eq!(see_through_states(Some(&rows)), BTreeSet::from([2]));
        let st = see_through_states(None);
        assert_eq!(st, BTreeSet::from([FADE_STATE_ID]));
        let set = |s: &[u16]| s.iter().copied().collect::<BTreeSet<u16>>();
        assert_eq!(of_unit(0, Some(&set(&[11, 159])), false, &st), Some(SeeThrough::State(159)));
        assert_eq!(of_unit(0, Some(&set(&[11])), false, &st), None);
        assert_eq!(of_unit(1, None, true, &st), Some(SeeThrough::Ghostly));
        assert_eq!(of_unit(0, None, true, &st), None, "the ghostly bit is a monster bit");

        // The store through the session path. A mercenary (monster 7) enters view with Fade in its 0xAA, a player 1
        // gets 0xA7 fade, then 0xA9 ends it.
        let mut world = ClientWorld::new("Sage");
        world.player_id = Some(1);
        let facts = super::super::Facts { world: &world, now_ms: 0 };
        let mut cues = super::super::state_cues::StateCues::default();
        cues.overlays_off = true;
        let a7 = [0xA7, 0, 1, 0, 0, 0, 159];
        let a9 = [0xA9, 0, 1, 0, 0, 0, 159];
        assert!(cues.on_frame(&a7, &facts, |_| false, None, false));
        assert_eq!(all(&cues.units, [], &st), [((0, 1), SeeThrough::State(159))]);
        assert!(cues.on_frame(&a9, &facts, |_| false, None, false));
        assert_eq!(all(&cues.units, [], &st), []);
        // A ghostly monster with Fade counts once, as ghostly.
        let mut units = BTreeMap::new();
        units.insert((1, 7), set(&[159]));
        units.insert((1, 8), set(&[159]));
        assert_eq!(all(&units, [8, 9], &st), [((1, 7), SeeThrough::State(159)), ((1, 8), SeeThrough::Ghostly), ((1, 9), SeeThrough::Ghostly)]);
    }
}
