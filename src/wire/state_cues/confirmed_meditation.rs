//! Presentation-only state 48 projection. Keys retain the recipient's registry generation.

use std::collections::BTreeMap;

use d2_gs::unit_states::StateMessage;
use d2_gs::monsters::ServerUnitId;

use crate::world::ClientWorld;

pub(super) const STATE: u16 = 48;
type Unit = (u8, u32);
type VisibleOwner = (u8, u32, u32);

#[derive(Debug, Default)]
pub(super) struct ConfirmedMeditation {
    active: BTreeMap<Unit, (u32, u64)>,
    activation: u64,
}

impl ConfirmedMeditation {
    pub(super) fn observe(&mut self, message: &StateMessage, generation: u32) -> bool {
        self.observe_state(message, generation, STATE)
    }

    /// The same projection for another aura state (`super::confirmed_auras`).
    pub(super) fn observe_state(&mut self, message: &StateMessage, generation: u32, wanted: u16) -> bool {
        let unit = message.unit();
        let set = match message {
            StateMessage::On { state, .. } | StateMessage::Set { state, .. } => *state == wanted,
            StateMessage::Off { state, .. } if *state == wanted => return self.remove(unit),
            StateMessage::All { states, .. } => states.iter().any(|(state, _)| *state == wanted),
            _ => false,
        };
        if !set || self.active.get(&unit).is_some_and(|&(seen, _)| seen == generation) {
            return false;
        }
        self.activation += 1;
        self.active.insert(unit, (generation, self.activation));
        true
    }

    pub(super) fn remove(&mut self, unit: Unit) -> bool {
        self.active.remove(&unit).is_some()
    }

    pub(super) fn clear(&mut self) {
        self.active.clear();
    }

    fn entries(&self) -> impl Iterator<Item = (VisibleOwner, u64)> + '_ {
        self.active.iter().map(|(&(kind, id), &(generation, activation))| ((kind, id, generation), activation))
    }

    pub(super) fn visible(&self, world: &ClientWorld) -> Vec<(VisibleOwner, u64)> {
        let Some(player) = world.player_id else { return Vec::new() };
        let hireling = world.pets.local_hireling(player);
        self.entries().filter(|&((kind, id, generation), _)| {
            if kind == 0 {
                return id == player;
            }
            let Some(actor) = world.monsters.get(ServerUnitId(id)).filter(|unit| unit.spawn == generation && unit.alive()) else { return false };
            let assigned_owner = actor.unique_info().and_then(|info| info.hireling_owner).map(|id| id.0);
            match &hireling {
                Some(owned) => owned.entry.pet == id && owned.entry.monster_class == actor.class.class.0
                    && assigned_owner.is_none_or(|owner| owner == player),
                None => assigned_owner == Some(player) && world.pets.allows_hireling_owner_fallback(player, id),
            }
        }).collect()
    }

    /// Necromancer Fire Golem Holy Fire state 35 / Iron Golem Thorns state 36 + party/summon auras:
    /// allow the local player and ANY living assigned monster (not only the hireling) to display its confirmed
    /// server aura state overlays.
    pub(super) fn visible_all_monsters(&self, world: &ClientWorld) -> Vec<(VisibleOwner, u64)> {
        let Some(player) = world.player_id else { return Vec::new() };
        self.entries().filter(|&((kind, id, generation), _)| {
            if kind == 0 {
                return id == player;
            }
            world.monsters.get(ServerUnitId(id)).is_some_and(|unit| unit.spawn == generation && unit.alive())
        }).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn active(projection: &ConfirmedMeditation) -> Vec<(VisibleOwner, u64)> {
        projection.entries().collect()
    }

    #[test]
    fn meditation_keeps_recipient_generation_and_distinguishes_refresh_from_reentry() {
        let mut projection = ConfirmedMeditation::default();
        let hireling = StateMessage::All { unit_type: 1, unit_id: 9, states: vec![(STATE, None)] };
        let hero = StateMessage::Set { unit_type: 0, unit_id: 9, state: STATE, stats: Vec::new() };
        let off = StateMessage::Off { unit_type: 0, unit_id: 9, state: STATE };
        assert!(projection.observe(&hireling, 3));
        assert_eq!(active(&projection), [((1, 9, 3), 1)]);
        assert!(projection.observe(&hero, 0));
        assert!(!projection.observe(&hero, 0));
        assert!(!projection.observe(&hireling, 3));
        assert_eq!(active(&projection), [((0, 9, 0), 2), ((1, 9, 3), 1)]);
        assert!(projection.observe(&off, 0));
        assert!(projection.observe(&hero, 0));
        assert_eq!(active(&projection), [((0, 9, 0), 3), ((1, 9, 3), 1)]);
        assert!(projection.remove((1, 9)));
        assert_eq!(active(&projection), [((0, 9, 0), 3)]);
        assert!(projection.observe(&hireling, 4));
        assert_eq!(active(&projection), [((0, 9, 0), 3), ((1, 9, 4), 4)]);
        projection.clear();
        assert!(active(&projection).is_empty());
        assert!(projection.observe(&hero, 0));
        assert_eq!(active(&projection), [((0, 9, 0), 5)]);
    }
}
