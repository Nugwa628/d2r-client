use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::d2gs_messages::ServerMessage;
use crate::native_profile::decode_state_message;
use d2_gs::unit_states::{SendWidth, StateMessage, StateStat};

use crate::wire::state_header::state_header;

const SKILL: u16 = 151;
const SPIN: u16 = 174;

/// Constructed by Play for the local Barbarian (barb: every game type, difficulty and rank).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct OwnerScope {
    pub connection: u64,
    pub world: u64,
    pub player: u32,
    pub assignment: u64,
    pub placement: u64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum WrittenCast {
    PointWhirlwind { origin: Position, aim: Position },
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attempt {
    pub scope: OwnerScope,
    pub written_at: u64,
    pub origin: Position,
    pub aim: Position,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReassignKind {
    Unclassified,
    RetainedQueryContext,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Fact {
    Admitted,
    ConfirmedPoint { point: Position, changed: bool },
    StoppedFollowing,
    StateRemoved,
    Retired,
    TerminalObservation(Position),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Receipt {
    pub attempt: Attempt,
    pub ordinal: u64,
    pub fact: Fact,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Await18,
    Await54,
    Await174,
    Spinning { last_sample: Option<Position> },
    Stopped,
    Released,
}

#[derive(Default)]
pub struct OwnerWhirlwind {
    scope: Option<OwnerScope>,
    last_ordinal: Option<u64>,
    action: Option<(Attempt, Phase)>,
    ambiguous: bool,
}

impl OwnerWhirlwind {
    /// Trusted lifecycle boundary. Use one ordinal stream across scope changes.
    /// Bind on a hard reassignment even when the UID is reused.
    pub fn bind(&mut self, ordinal: u64, scope: Option<OwnerScope>) -> Option<Receipt> {
        if self.scope == scope || self.last_ordinal.is_some_and(|last| ordinal <= last) {
            return None;
        }
        let retired = self.retire(ordinal);
        self.scope = scope;
        self.last_ordinal = Some(ordinal);
        self.ambiguous = false;
        retired
    }

    pub fn written(
        &mut self,
        scope: OwnerScope,
        ordinal: u64,
        cast: WrittenCast,
    ) -> Option<Receipt> {
        if !self.take_ordinal(scope, ordinal) || self.ambiguous {
            return None;
        }
        if self
            .action
            .is_some_and(|(_, phase)| phase != Phase::Released)
        {
            // Neither the stop nor the state carries a server cast serial.
            return self.invalidate(ordinal);
        }
        self.action = match cast {
            WrittenCast::PointWhirlwind { origin, aim } => Some((
                Attempt {
                    scope,
                    written_at: ordinal,
                    origin,
                    aim,
                },
                Phase::Await18,
            )),
            WrittenCast::Other => None,
        };
        None
    }

    /// Receive after world reduction. The post-reducer point must belong to this receipt.
    pub fn observe(
        &mut self,
        scope: OwnerScope,
        ordinal: u64,
        event: &WorldEvent,
        world_point: Option<Position>,
        reassign: ReassignKind,
        width: impl Fn(u16) -> Option<SendWidth>,
    ) -> Option<Receipt> {
        if !self.take_ordinal(scope, ordinal) {
            return None;
        }
        let (attempt, phase) = self.action?;
        let (next, fact) = match event {
            WorldEvent::UnitState(raw) if is_owner_state(raw, scope.player) => {
                match decode_state_message(raw, &width) {
                    Ok((state, used)) if used == raw.len() => match (state, phase) {
                        (StateMessage::On { state: 18, .. }, Phase::Await18) => {
                            (Phase::Await54, None)
                        }
                        (StateMessage::On { state: 54, .. }, Phase::Await54) => {
                            (Phase::Await174, None)
                        }
                        (StateMessage::On { state: 54, .. }, Phase::Await18) => {
                            return self.invalidate(ordinal);
                        }
                        (
                            StateMessage::Set {
                                state: SPIN, stats, ..
                            },
                            Phase::Await174,
                        ) if qualified_spin(raw.len(), &stats, &width) => {
                            (Phase::Spinning { last_sample: None }, Some(Fact::Admitted))
                        }
                        (
                            StateMessage::Set {
                                state: SPIN, stats, ..
                            },
                            Phase::Spinning { .. } | Phase::Stopped | Phase::Released,
                        ) if qualified_spin(raw.len(), &stats, &width) => return None,
                        (StateMessage::Off { state: SPIN, .. }, Phase::Stopped) => {
                            (Phase::Released, Some(Fact::StateRemoved))
                        }
                        (StateMessage::Off { state: SPIN, .. }, Phase::Released) => return None,
                        (
                            StateMessage::Set { state: SPIN, .. }
                            | StateMessage::On { state: SPIN, .. }
                            | StateMessage::Off { state: SPIN, .. },
                            _,
                        ) => return self.invalidate(ordinal),
                        (
                            StateMessage::Off { state: 18 | 54, .. },
                            Phase::Await18 | Phase::Await54 | Phase::Await174,
                        ) => return self.invalidate(ordinal),
                        _ => return None,
                    },
                    _ if spin_header(raw) => return self.invalidate(ordinal),
                    _ => return None,
                }
            }
            WorldEvent::Message(ServerMessage::QueueSkillStop(stop))
                if (stop.unit_type, stop.unit_id, stop.skill) == (0, scope.player, SKILL) =>
            {
                match phase {
                    Phase::Spinning { .. } => (Phase::Stopped, Some(Fact::StoppedFollowing)),
                    Phase::Stopped | Phase::Released => return None,
                    // This stop can be a refusal. It never admits a local action.
                    _ => {
                        self.action = None;
                        return None;
                    }
                }
            }
            WorldEvent::Vitals { life: 0, .. } => return self.invalidate(ordinal),
            WorldEvent::Vitals { position, .. } if world_point == Some(*position) => {
                let Phase::Spinning { last_sample } = phase else {
                    return None;
                };
                let point = *position;
                let fact = Fact::ConfirmedPoint {
                    point,
                    changed: last_sample != Some(point),
                };
                (
                    Phase::Spinning {
                        last_sample: Some(point),
                    },
                    Some(fact),
                )
            }
            WorldEvent::Position {
                unit_type: 0,
                id,
                position,
            } if *id == scope.player => {
                if phase != Phase::Released {
                    return self.invalidate(ordinal);
                }
                self.action = None;
                return (reassign == ReassignKind::RetainedQueryContext
                    && world_point == Some(*position))
                .then_some(Receipt {
                    attempt,
                    ordinal,
                    fact: Fact::TerminalObservation(*position),
                });
            }
            _ => return None,
        };
        self.action = Some((attempt, next));
        fact.map(|fact| Receipt {
            attempt,
            ordinal,
            fact,
        })
    }

    #[cfg(feature = "world")]
    pub fn bound_scope(&self) -> Option<OwnerScope> {
        self.scope
    }

    pub fn current_write(&self) -> Option<(OwnerScope, u64)> {
        let (attempt, phase) = self.action?;
        (phase != Phase::Released).then_some((attempt.scope, attempt.written_at))
    }

    fn take_ordinal(&mut self, scope: OwnerScope, ordinal: u64) -> bool {
        if self.scope != Some(scope) || self.last_ordinal.is_some_and(|last| ordinal <= last) {
            return false;
        }
        self.last_ordinal = Some(ordinal);
        true
    }

    fn invalidate(&mut self, ordinal: u64) -> Option<Receipt> {
        self.ambiguous = true;
        self.retire(ordinal)
    }

    fn retire(&mut self, ordinal: u64) -> Option<Receipt> {
        let (attempt, phase) = self.action.take()?;
        matches!(phase, Phase::Spinning { .. } | Phase::Stopped).then_some(Receipt {
            attempt,
            ordinal,
            fact: Fact::Retired,
        })
    }
}

fn is_owner_state(raw: &[u8], player: u32) -> bool {
    state_header(raw).is_some_and(|h| h.unit() == (0, player))
}

fn spin_header(raw: &[u8]) -> bool {
    state_header(raw).is_some_and(|h| h.state == Some(SPIN))
}

fn qualified_spin(
    size: usize,
    stats: &[StateStat],
    width: &impl Fn(u16) -> Option<SendWidth>,
) -> bool {
    // Review the caller's established profile. Never use these values as fallback widths.
    let expected = |bits| {
        Some(SendWidth {
            bits,
            param_bits: 0,
            signed: false,
        })
    };
    // Two entries plus the terminator occupy 44 bits, following the eight-byte state header.
    size == 14
        && width(350) == expected(9)
        && width(351) == expected(8)
        && matches!(
            stats,
            [
                StateStat {
                    stat: 350,
                    param: 0,
                    value: 151
                },
                StateStat {
                    stat: 351,
                    param: 0,
                    value: 1..
                },
            ]
        )
}
