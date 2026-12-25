use std::collections::BTreeMap;

use super::state_header::state_header;
use super::state_overlays::StateOverlay;
use crate::play::movement::others::{OtherLife, OthersTracker};
use d2_gs::unit_states::{StateMessage, StateStat, UnitStates};

const QUICKNESS: u16 = 157;
type Peer = (u32, u32, u32); // Recipient, peer ID, assignment generation at receipt.

struct Observation {
    states: UnitStates,
    first_linked_set_ms: Option<u64>,
}

#[derive(Default)]
pub(super) struct Probe {
    peers: BTreeMap<Peer, Observation>,
}

fn generation(peers: &OthersTracker, local: u32, id: u32) -> Option<u32> {
    let peer = peers.units.get(&id)?;
    (id != local && peer.corpse_of.is_none() && peer.life == OtherLife::Alive)
        .then_some(peer.generation)
}

// Keep every supplied value and its parameter. An empty field has unknown magnitude.
fn values(stats: &[StateStat]) -> Vec<StateStat> {
    stats
        .iter()
        .copied()
        .filter(|s| matches!(s.stat, 67 | 68))
        .collect()
}

impl Probe {
    pub(super) fn from_env() -> Option<Self> {
        (std::env::var_os("D2R_CLIENT_TRACE_QUICKNESS_PEER").as_deref()
            == Some(std::ffi::OsStr::new("1")))
        .then(Self::default)
    }

    pub(super) fn reconcile(&mut self, local: Option<u32>, peers: &OthersTracker, now: u64) {
        self.peers.retain(|&(recipient, id, assigned), _| {
            let keep = local == Some(recipient) && generation(peers, recipient, id) == Some(assigned);
            if !keep {
                eprintln!("quickness peer retired recipient={recipient} player={id} generation={assigned} at_ms={now}");
            }
            keep
        });
    }

    pub(super) fn cleanup(&mut self, issued: &[StateOverlay], now: u64) {
        for cue in issued {
            match cue {
                StateOverlay::Clear { unit: (0, id) } => self.peers.retain(|&(recipient, peer, assigned), _| {
                    if peer == *id {
                        eprintln!("quickness peer clear recipient={recipient} player={id} generation={assigned} at_ms={now}");
                    }
                    peer != *id
                }),
                StateOverlay::ClearAll => {
                    self.peers.clear();
                    eprintln!("quickness peer clear-all at_ms={now}");
                }
                _ => {}
            }
        }
    }

    pub(super) fn observe(
        &mut self,
        local: Option<u32>,
        peers: &OthersTracker,
        frame: &[u8],
        strict: Option<&StateMessage>,
        issued: &[StateOverlay],
        now: u64,
    ) {
        let Some(local) = local else { return };
        let Some(header) = state_header(frame) else {
            // A damaged header cannot identify which peer lost its baseline.
            self.peers.clear();
            eprintln!("quickness peer unreadable owner unknown recipient={local} at_ms={now}");
            return;
        };
        let id = header.unit_id;
        if header.unit_type != 0 {
            return;
        }
        let Some(assigned) = generation(peers, local, id) else {
            return;
        };
        let key = (local, id, assigned);
        let Some(message) = strict.filter(|m| m.unit() == (0, id)) else {
            self.peers.remove(&key);
            eprintln!(
                "quickness peer unreadable recipient={local} player={id} generation={assigned} at_ms={now}"
            );
            return;
        };
        // Full snapshots establish the baseline, including an explicit absence. A direct
        // Quickness edge can independently show exactly the stats received on that edge.
        let reported = match message {
            StateMessage::On {
                state: QUICKNESS, ..
            } => Some(Vec::new()),
            StateMessage::Set {
                state: QUICKNESS,
                stats,
                ..
            } => Some(values(stats)),
            StateMessage::Off {
                state: QUICKNESS, ..
            } => None,
            StateMessage::All { states, .. } => states
                .iter()
                .rev()
                .find(|(state, _)| *state == QUICKNESS)
                .map(|(_, list)| values(list.as_deref().unwrap_or_default())),
            _ => return,
        };
        let observation = self.peers.entry(key).or_insert_with(|| Observation {
            states: UnitStates::new(0, id),
            first_linked_set_ms: None,
        });
        observation.states.apply(message);
        let mut linked_sets = 0;
        let mut linked_offs = 0;
        for cue in issued {
            match cue {
                StateOverlay::Set {
                    unit,
                    state: QUICKNESS,
                    linked: true,
                    holds,
                    ..
                } if *unit == (0, id) && holds.iter().any(|name| name == "quickness") => {
                    observation.first_linked_set_ms.get_or_insert(now);
                    linked_sets += 1;
                }
                StateOverlay::Off {
                    unit,
                    state: QUICKNESS,
                    ends,
                    ..
                } if *unit == (0, id) && ends.iter().any(|name| name == "quickness") => {
                    observation.first_linked_set_ms = None;
                    linked_offs += 1;
                }
                _ => {}
            }
        }
        let current = observation
            .states
            .observe_state(QUICKNESS)
            .map(|state| state.map(values));
        let linked = observation.first_linked_set_ms;
        eprintln!(
            "quickness peer recipient={local} player={id} generation={assigned} state={QUICKNESS} op={:02x} reported={reported:?} current={current:?} linked_sets={linked_sets} linked_offs={linked_offs} first_linked_set_ms={linked:?} at_ms={now}",
            header.opcode
        );
    }
}
