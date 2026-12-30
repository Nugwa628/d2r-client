use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::d2gs_messages::ServerMessage;
use crate::native_profile::decode_state_message;
use d2_gs::unit_states::{SendWidth, StateMessage, StateStat};

use crate::wire::state_header::state_header;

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
    PointWhirlwind { skill: u16, origin: Position, aim: Position },
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Attempt {
    pub scope: OwnerScope,
    pub skill: u16,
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
            WrittenCast::PointWhirlwind { skill, origin, aim } => Some((
                Attempt {
                    scope,
                    skill,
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
        self.observe_with(scope, ordinal, event, world_point, reassign, width, crate::casts::is_whirlwind_skill)
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_with(
        &mut self,
        scope: OwnerScope,
        ordinal: u64,
        event: &WorldEvent,
        world_point: Option<Position>,
        reassign: ReassignKind,
        width: impl Fn(u16) -> Option<SendWidth>,
        is_whirlwind: impl Fn(u16) -> bool,
    ) -> Option<Receipt> {
        if !self.take_ordinal(scope, ordinal) {
            return None;
        }
        let (attempt, phase) = self.action?;
        let is_written = |skill: u16| skill == attempt.skill && is_whirlwind(skill);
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
                        ) if qualified_spin(raw.len(), &stats, stat_id_bits(), &width, &is_written) => {
                            (Phase::Spinning { last_sample: None }, Some(Fact::Admitted))
                        }
                        (
                            StateMessage::Set {
                                state: SPIN, stats, ..
                            },
                            Phase::Spinning { .. } | Phase::Stopped | Phase::Released,
                        ) if qualified_spin(raw.len(), &stats, stat_id_bits(), &width, &is_written) => return None,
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
                if (stop.unit_type, stop.unit_id, stop.skill) == (0, scope.player, attempt.skill) =>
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

fn stat_id_bits() -> u8 {
    crate::native_profile::data_profile().stat_id_bits()
}

fn qualified_spin(
    size: usize,
    stats: &[StateStat],
    id_bits: u8,
    width: &impl Fn(u16) -> Option<SendWidth>,
    is_whirlwind: &impl Fn(u16) -> bool,
) -> bool {
    // Review the caller's established profile. Never use these values as fallback widths.
    let unsigned = |w: SendWidth| w.param_bits == 0 && !w.signed;
    let Some(skill_width) = width(350).filter(|&w| unsigned(w) && w.bits >= 9) else {
        return false;
    };
    let Some(level_width) = width(351).filter(|&w| unsigned(w) && w.bits == 8) else {
        return false;
    };
    // Two entries and the terminator follow the eight-byte state header.
    let list_bits = 3 * usize::from(id_bits) + usize::from(skill_width.bits) + usize::from(level_width.bits);
    size == 8 + list_bits.div_ceil(8)
        && matches!(
            stats,
            [
                StateStat { stat: 350, param: 0, value: skill },
                StateStat { stat: 351, param: 0, value: 1.. },
            ] if u16::try_from(*skill).is_ok_and(is_whirlwind)
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs::decode_world_typed;

    const PLAYER: u32 = 5;
    const SCOPE: OwnerScope = OwnerScope { connection: 1, world: 1, player: PLAYER, assignment: 1, placement: 1 };

    fn widths(skill_bits: u8) -> impl Fn(u16) -> Option<SendWidth> {
        move |stat| {
            let bits = match stat { 350 => skill_bits, 351 => 8, _ => return None };
            Some(SendWidth { bits, param_bits: 0, signed: false })
        }
    }

    fn event(packet: &[u8]) -> WorldEvent {
        decode_world_typed(packet).unwrap().unwrap().0
    }

    fn state_on(state: u8) -> WorldEvent {
        let mut p = vec![0xa7, 0];
        p.extend(PLAYER.to_le_bytes());
        p.push(state);
        event(&p)
    }

    fn spin_state(skill: u16, skill_bits: u8) -> WorldEvent {
        let (mut list, mut used) = (0u64, 0);
        for (value, bits) in [(350, 9), (u64::from(skill), skill_bits), (351, 9), (1, 8), (0x1ff, 9)] {
            list |= value << used;
            used += bits;
        }
        let bytes = usize::from(used.div_ceil(8));
        let mut p = vec![0xa8, 0];
        p.extend(PLAYER.to_le_bytes());
        p.extend([8 + bytes as u8, SPIN as u8]);
        p.extend_from_slice(&list.to_le_bytes()[..bytes]);
        event(&p)
    }

    fn skill_stop(skill: u16) -> WorldEvent {
        let mut p = vec![0xa5, 0];
        p.extend(PLAYER.to_le_bytes());
        p.extend(skill.to_le_bytes());
        event(&p)
    }

    /// Feeds a written point cast through states 18 and 54, then the spin state and a stop.
    fn spin_then_stop(skill: u16, skill_bits: u8, is_whirlwind: impl Fn(u16) -> bool) -> (Option<Fact>, Option<Fact>, bool) {
        let mut owner = OwnerWhirlwind::default();
        owner.bind(1, Some(SCOPE));
        let at = Position { x: 1, y: 1 };
        owner.written(SCOPE, 2, WrittenCast::PointWhirlwind { skill, origin: at, aim: at });
        let mut feed = |ordinal, event: WorldEvent| {
            owner
                .observe_with(SCOPE, ordinal, &event, None, ReassignKind::Unclassified, widths(skill_bits), &is_whirlwind)
                .map(|r| r.fact)
        };
        assert_eq!((feed(3, state_on(18)), feed(4, state_on(54))), (None, None));
        let admitted = feed(5, spin_state(skill, skill_bits));
        let stopped = feed(6, skill_stop(skill));
        (admitted, stopped, owner.ambiguous)
    }

    const ADMITTED_AND_STOPPED: (Option<Fact>, Option<Fact>, bool) =
        (Some(Fact::Admitted), Some(Fact::StoppedFollowing), false);

    #[test]
    fn the_retail_whirlwind_admits_and_stops() {
        assert_eq!(spin_then_stop(151, 9, |s| s == 151), ADMITTED_AND_STOPPED);
    }

    #[test]
    fn custom_whirlwind_ids_admit_and_stop() {
        assert_eq!(spin_then_stop(27, 9, |s| s == 27), ADMITTED_AND_STOPPED);
        assert_eq!(spin_then_stop(724, 11, |s| s == 724), ADMITTED_AND_STOPPED);
    }

    #[test]
    fn a_spin_state_of_another_skill_invalidates_the_attempt() {
        assert_eq!(spin_then_stop(151, 9, |s| s == 27), (None, None, true));
        assert_eq!(spin_then_stop(724, 11, |_| false), (None, None, true));
    }

    #[test]
    fn only_the_written_whirlwind_row_admits_and_stops_the_attempt() {
        let either = |s: u16| s == 27 || s == 724;
        let at = Position { x: 1, y: 1 };
        let written = || {
            let mut owner = OwnerWhirlwind::default();
            owner.bind(1, Some(SCOPE));
            owner.written(SCOPE, 2, WrittenCast::PointWhirlwind { skill: 27, origin: at, aim: at });
            owner
        };
        let feed = |owner: &mut OwnerWhirlwind, ordinal, event: WorldEvent| {
            owner
                .observe_with(SCOPE, ordinal, &event, None, ReassignKind::Unclassified, widths(11), either)
                .map(|r| r.fact)
        };

        let mut owner = written();
        feed(&mut owner, 3, state_on(18));
        feed(&mut owner, 4, state_on(54));
        assert_eq!(feed(&mut owner, 5, spin_state(724, 11)), None);
        assert!(owner.ambiguous);

        let mut owner = written();
        feed(&mut owner, 3, state_on(18));
        feed(&mut owner, 4, state_on(54));
        assert_eq!(feed(&mut owner, 5, spin_state(27, 11)), Some(Fact::Admitted));
        assert_eq!(feed(&mut owner, 6, skill_stop(724)), None);
        assert_eq!(feed(&mut owner, 7, skill_stop(27)), Some(Fact::StoppedFollowing));
    }

    #[test]
    fn the_spin_state_size_follows_the_profile_and_stat_widths() {
        let stats = [StateStat { stat: 350, param: 0, value: 724 }, StateStat { stat: 351, param: 0, value: 1 }];
        let ok = |size, id_bits, skill_bits| qualified_spin(size, &stats, id_bits, &widths(skill_bits), &|s| s == 724);
        assert!(ok(14, 9, 10) && ok(14, 9, 11));
        assert!(ok(16, 11, 16) && !ok(14, 11, 16));
        assert!(!ok(14, 9, 8), "a skill width below the retail 9 bits is refused");
    }
}
