use std::sync::atomic::{AtomicU64, Ordering};

/// One accepted handoff, unique across realm worker replacements in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GameGeneration(u64);

impl GameGeneration {
    #[cfg(d2r_world_host)]
    pub(crate) fn witness_value(self) -> u64 {
        self.0
    }

    #[cfg(test)]
    pub(crate) fn fixture(value: u64) -> Self {
        Self(value)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnTo {
    Lobby,
    CharacterSelect,
}

/// Worker proof that restoration for this exact game and destination succeeded.
/// A separate frontend batch commit is required before this can authorize a window return.
#[derive(Debug)]
pub struct RestoredGame {
    generation: GameGeneration,
    destination: ReturnTo,
}

impl RestoredGame {
    pub(crate) fn key(&self) -> (GameGeneration, ReturnTo) {
        (self.generation, self.destination)
    }
}

pub(super) struct Game {
    generation: GameGeneration,
    pub(super) destination: ReturnTo,
}

impl Game {
    /// The caller can acknowledge return only after it has restored this destination.
    pub(super) fn restored<T, E>(self, result: Result<T, E>) -> Result<(RestoredGame, T), E> {
        result.map(|payload| (RestoredGame { generation: self.generation, destination: self.destination }, payload))
    }
}

#[derive(Default)]
pub(super) struct GameReturns {
    active: Option<Game>,
}

impl GameReturns {
    pub(super) fn active(&self) -> bool {
        self.active.is_some()
    }

    /// Allocate before sending the join. Refusal or handoff failure drops this reservation.
    pub(super) fn reserve(&self, destination: ReturnTo) -> Option<Game> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if self.active() {
            return None;
        }
        let last = NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1)).ok()?;
        Some(Game { generation: GameGeneration(last + 1), destination })
    }

    /// Publish only once the join and the BNCS notification have succeeded.
    pub(super) fn handoff(&mut self, game: Game) -> GameGeneration {
        debug_assert!(!self.active());
        let generation = game.generation;
        self.active = Some(game);
        generation
    }

    pub(super) fn take(&mut self, generation: GameGeneration) -> Option<Game> {
        if self.active.as_ref()?.generation != generation {
            return None;
        }
        self.active.take()
    }
}

#[cfg(test)]
pub(super) fn fixture<T>(generation: GameGeneration, destination: ReturnTo, payload: T) -> (RestoredGame, T) {
    (RestoredGame { generation, destination }, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refusals_before_handoff_and_failed_restoration_produce_no_acknowledgement() {
        let mut returns = GameReturns::default();
        let refused = returns.reserve(ReturnTo::Lobby).unwrap();
        assert!(returns.take(refused.generation).is_none());
        let failed_notify = returns.reserve(ReturnTo::Lobby).unwrap();
        assert!(returns.take(failed_notify.generation).is_none());
        let accepted = returns.reserve(ReturnTo::Lobby).unwrap();
        let generation = returns.handoff(accepted);
        assert!(returns.reserve(ReturnTo::CharacterSelect).is_none());
        let result = returns.take(generation).unwrap().restored(Err::<(), _>("channel refused"));
        assert!(matches!(result, Err("channel refused")));
        assert!(returns.take(generation).is_none());
    }

    #[test]
    fn only_the_ended_generation_can_return_and_a_replacement_cannot_reuse_it() {
        let mut returns = GameReturns::default();
        let old = returns.reserve(ReturnTo::Lobby).unwrap();
        let old = returns.handoff(old);
        assert!(returns.take(GameGeneration::fixture(0)).is_none());
        let (ack, ()) = returns.take(old).unwrap().restored(Ok::<_, ()>(())).unwrap();
        assert_eq!(ack.key(), (old, ReturnTo::Lobby));
        assert!(returns.take(old).is_none());

        let next = returns.reserve(ReturnTo::CharacterSelect).unwrap();
        let next = returns.handoff(next);
        assert!(returns.take(old).is_none());
        let (ack, ()) = returns.take(next).unwrap().restored(Ok::<_, ()>(())).unwrap();
        assert_eq!(ack.key(), (next, ReturnTo::CharacterSelect));

        let mut replacement = GameReturns::default();
        let fresh = replacement.reserve(ReturnTo::Lobby).unwrap();
        let fresh = replacement.handoff(fresh);
        assert_ne!(fresh, next);
        assert!(replacement.take(next).is_none());
    }
}
