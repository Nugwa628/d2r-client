//! A Chronicle reward can arrive before its player or change without a state packet.
//! Reconcile at the overlay drain, when both local and remote assignments are known.

use super::{BTreeMap, StateOverlay as Cue, StateOverlayCue};
use crate::wire::Wire;
use crate::wire::unit_overlay_visual::OverlayRecipient;
use crate::world::ClientWorld;

const STATE: u16 = 218;
const OVERLAY: &str = "chronicle_backlight";

#[derive(Default)]
pub(in crate::wire) struct Backlight(BTreeMap<u32, OverlayRecipient>);

impl Wire {
    /// Pass the live remote players (excluding corpses) and the session's confirmed reward masks.
    pub fn take_state_overlays_with_chronicle(
        &mut self,
        world: &ClientWorld,
        peers: impl IntoIterator<Item = (u32, u32)>,
        mask: impl Fn(u32) -> u8,
    ) -> Vec<StateOverlayCue> {
        // The engine also knows this asset in legacy mode. A state packet alone
        // must never activate it, even when using the native installed tables.
        self.states.overlays.retain(ordinary_overlay);
        if crate::ruleset::d2r() && super::enabled() {
            self.backlight
                .sync(&mut self.states.overlays, world, peers, mask);
        }
        self.take_state_overlays()
    }
}

fn ordinary_overlay(cue: &Cue) -> bool {
    match cue {
        Cue::Set {
            state: STATE,
            holds,
            ..
        }
        | Cue::Off {
            state: STATE,
            ends: holds,
            ..
        } => !holds.iter().any(|name| name.eq_ignore_ascii_case(OVERLAY)),
        _ => true,
    }
}

impl Backlight {
    pub(in crate::wire) fn reset_act(&mut self, cues: &mut Vec<Cue>) {
        // StateCues only queues a reset when it has seen a regular overlay.
        if !self.0.is_empty() && !matches!(cues.last(), Some(Cue::ClearAll)) {
            cues.push(Cue::ClearAll);
        }
        self.0.clear();
    }

    fn sync(
        &mut self,
        cues: &mut Vec<Cue>,
        world: &ClientWorld,
        peers: impl IntoIterator<Item = (u32, u32)>,
        mask: impl Fn(u32) -> u8,
    ) {
        for cue in cues.iter() {
            match cue {
                Cue::Clear { unit: (0, id) } => {
                    self.0.remove(id);
                }
                Cue::ClearAll => self.0.clear(),
                _ => {}
            }
        }

        let mut next = BTreeMap::new();
        if let (Some(id), Some(assignment)) = (world.player_id, world.hud.skill_owner)
            && assignment.unit_id() == id
            && mask(id) & 2 != 0
        {
            next.insert(id, OverlayRecipient::Local { id, assignment });
        }
        for (id, generation) in peers {
            if Some(id) != world.player_id && generation != 0 && mask(id) & 2 != 0 {
                next.insert(id, OverlayRecipient::OtherPlayer { id, generation });
            }
        }
        // Removed units are also retired by play before their old recipient disappears.
        for id in self.0.keys().filter(|id| !next.contains_key(*id)) {
            cues.push(Cue::Off {
                unit: (0, *id),
                state: STATE,
                removal: None,
                ends: vec![OVERLAY.into()],
            });
        }
        for (&id, owner) in &next {
            if self.0.get(&id) != Some(owner) {
                // This hold is independent of Paladin aura turns.
                cues.push(Cue::Set {
                    unit: (0, id),
                    state: STATE,
                    cast: None,
                    holds: vec![OVERLAY.into()],
                    linked: false,
                });
            }
        }
        self.0 = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::state_overlays::OverlayRows;
    use crate::wire::unit_overlay_visual::{OverlayCommand, state_commands};
    use d2_gs::d2gs::{Position, WorldEvent};
    use std::collections::BTreeSet;

    #[test]
    fn chronicle_backlight_late_join_assignment_and_reset() {
        let world = ClientWorld::new("Owner");
        let mut active = Backlight::default();
        let mut cues = vec![
            Cue::Set {
                unit: (1, 7),
                state: STATE,
                cast: None,
                holds: vec![OVERLAY.into()],
                linked: false,
            },
            Cue::Clear { unit: (1, 9) },
        ];
        cues.retain(ordinary_overlay);
        active.sync(&mut cues, &world, [(7, 0), (8, 1)], |id| {
            if id == 7 { 2 } else { 5 }
        });
        assert_eq!(cues, [Cue::Clear { unit: (1, 9) }]);
        cues.clear();
        active.sync(&mut cues, &world, [(7, 1)], |_| 2);
        let set = Cue::Set {
            unit: (0, 7),
            state: STATE,
            cast: None,
            holds: vec![OVERLAY.into()],
            linked: false,
        };
        assert_eq!(cues, [set.clone()]);
        // A duplicate generic state cannot restart the confirmed hold.
        cues.retain(ordinary_overlay);
        active.sync(&mut cues, &world, [(7, 1)], |_| 7);
        assert!(cues.is_empty());
        active.sync(&mut cues, &world, [(7, 2)], |_| 2);
        assert_eq!(cues, [set.clone()]);
        cues.clear();
        active.reset_act(&mut cues);
        active.sync(&mut cues, &world, [(7, 2)], |_| 2);
        assert_eq!(cues, [Cue::ClearAll, set.clone()]);
        cues.clear();
        active.sync(&mut cues, &world, [], |_| 2);
        assert!(matches!(cues.as_slice(), [Cue::Off { unit: (0, 7), .. }]));
        cues.clear();
        active.sync(&mut cues, &world, [(7, 2)], |_| 2);
        assert_eq!(cues, [set]);
    }

    #[test]
    fn chronicle_backlight_local_hold_and_cut() {
        let mut world = ClientWorld::new("Owner");
        let mut active = Backlight::default();
        let mut cues = Vec::new();
        active.sync(&mut cues, &world, [], |_| 2);
        assert!(cues.is_empty());
        world.apply(&WorldEvent::PlayerAssigned {
            id: 8,
            class: 1,
            name: b"Owner".to_vec(),
            position: Position { x: 10, y: 20 },
        });
        let rows = OverlayRows::parse(
            b"overlay\t*ID\tCharacter\t1ofN\nchronicle_backlight\t315\tcommon\t1\n",
        )
        .unwrap();
        let commands = |cue: &Cue| {
            let resolved = rows.resolve(cue, &mut BTreeSet::new());
            state_commands(&resolved, &world, |_| None)
        };
        active.sync(&mut cues, &world, [], |_| 2);
        assert_eq!(cues.len(), 1);
        assert!(matches!(
            commands(&cues[0]).as_slice(),
            [OverlayCommand::Hold(_)]
        ));
        cues.clear();
        active.sync(&mut cues, &world, [], |_| 4);
        assert_eq!(cues.len(), 1);
        assert!(matches!(
            commands(&cues[0]).as_slice(),
            [OverlayCommand::Cut(OverlayRecipient::Local { id: 8, .. }, 315)]
        ));
    }
}
