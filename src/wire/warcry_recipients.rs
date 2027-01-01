//! Confirmed warcry recipients from the ordinary Play receive loop.

use d2r_render::world_frame::warcry_recipients::{Activation, Feed, Recipient, Update};
use d2_gs::d2gs::WorldEvent;
use d2_gs::monsters::MonsterPacket;
use d2_gs::party_roster::RosterPacket;
use d2_gs::unit_states::StateMessage;

use crate::play::movement::{LifeState, MovementLane, others::OtherLife};
use crate::world::ClientWorld;
use super::state_header::state_header;
use crate::world_feed::warlock;
use d2r_render::world_frame::warcry_recipients::WarlockCommand;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub active: Vec<Activation>,
    pub local: Option<(u32, u64)>,
    warlock: Vec<WarlockCommand>,
}

impl Snapshot {
    pub fn warlock_commands(&self) -> Option<&[WarlockCommand]> {
        warlock::enabled().then_some(&self.warlock)
    }
}

#[derive(Default)]
pub struct Recipients {
    scope: Scope,
    removed_local: Option<u32>,
    active: Feed,
    warlock: warlock::Feed,
}

#[derive(Default, PartialEq, Eq)]
enum Scope {
    #[default]
    Joining,
    Open,
    Closed,
}

struct Live<'a> {
    local: Option<(u32, u64)>,
    world: &'a ClientWorld,
    movement: &'a MovementLane,
}

impl Live<'_> {
    fn warlock(&self, id: u32) -> Option<Recipient> {
        let owner = self.recipient((0, id))?;
        let class = match owner {
            Recipient::Local { .. } => self.world.hud.class?,
            Recipient::OtherPlayer { .. } => self.movement.players.units.get(&id)?.class,
            Recipient::Monster { .. } => return None,
        };
        (class == 7).then_some(owner)
    }

    fn recipient(&self, (kind, id): (u8, u32)) -> Option<Recipient> {
        match kind {
            0 if self.world.player_id == Some(id) => {
                let (owner, assignment) = self.local?;
                (owner == id).then_some(Recipient::Local { id, assignment })
            }
            0 => {
                let peer = self.movement.players.units.get(&id)?;
                (peer.generation != 0 && peer.corpse_of.is_none() && peer.life == OtherLife::Alive)
                    .then_some(Recipient::OtherPlayer {
                        id,
                        generation: peer.generation,
                    })
            }
            // A living monster carries the Barbarian debuff states (`monster_state`).
            1 => {
                let unit = self.world.monsters.get(d2_gs::monsters::ServerUnitId(id))?;
                unit.alive().then_some(Recipient::Monster { id, spawn: unit.spawn })
            }
            _ => None,
        }
    }
}

impl Recipients {
    fn live<'a>(&self, world: &'a ClientWorld, movement: &'a MovementLane) -> Live<'a> {
        let local = world
            .hud
            .skill_owner
            .map(crate::world::SkillOwner::assignment)
            .filter(|&(id, _)| {
                world.player_id == Some(id)
                    && self.removed_local != Some(id)
                    && movement.life == LifeState::Alive
            });
        Live {
            local,
            world,
            movement,
        }
    }

    pub(super) fn close(&mut self) {
        self.scope = Scope::Closed;
        self.warlock.clear();
        self.active.reset();
    }

    /// Reduce every ordered lifetime edge after the world and movement registries.
    pub(super) fn observe_lifecycle(
        &mut self,
        event: &WorldEvent,
        world: &ClientWorld,
        movement: &MovementLane,
    ) {
        match event {
            WorldEvent::UnloadComplete => self.close(),
            WorldEvent::ActLoaded { .. } => {
                self.warlock.clear();
                // The initial Classic join can send the local baseline before this frame.
                if self.scope != Scope::Joining {
                    self.active.reset();
                }
                self.scope = Scope::Open;
            }
            WorldEvent::Monster(MonsterPacket::Removed { unit })
                if unit.unit_type == 0 && world.player_id == Some(unit.id.0) =>
            {
                self.removed_local = Some(unit.id.0);
            }
            WorldEvent::Roster(RosterPacket::Left { player })
                if world.player_id == Some(*player) =>
            {
                self.removed_local = Some(*player);
            }
            WorldEvent::PlayerAssigned { id, .. } if world.player_id == Some(*id) => {
                self.removed_local = None;
            }
            _ => {}
        }
        let live = self.live(world, movement);
        if !self.warlock.is_empty() {
            self.warlock.retain_live(world, |owner| warlock::enabled() && live.warlock(owner.unit().1) == Some(owner));
        }
        self.active
            .retain_current(|owner| live.recipient(owner.unit()) == Some(owner));
    }

    /// Called once by Play on receipt, before removal or reassignment can change the owner.
    pub fn observe_success(
        &mut self,
        success: super::native::WarlockSuccess,
        world: &ClientWorld,
        movement: &MovementLane,
    ) {
        if self.scope == Scope::Open && warlock::enabled() {
            let owner = self.live(world, movement).warlock(success.owner_id);
            self.warlock.success(success, owner, world);
        }
    }

    pub(super) fn observe_state(
        &mut self,
        frame: &[u8],
        strict: Option<&StateMessage>,
        world: &ClientWorld,
        movement: &MovementLane,
    ) {
        if self.scope == Scope::Closed {
            return;
        }
        let baseline;
        let (unit, update) = if let Some(message) = strict {
            let update = match message {
                StateMessage::On { state, .. } | StateMessage::Set { state, .. } => {
                    Update::Set(*state)
                }
                StateMessage::Off { state, .. } => Update::Clear(*state),
                StateMessage::All { states, .. } => {
                    baseline = states.iter().map(|(state, _)| *state).collect::<Vec<_>>();
                    Update::Baseline(&baseline)
                }
            };
            (message.unit(), update)
        } else {
            let Some(header) = state_header(frame).filter(|h| h.unit_type == 0) else {
                return;
            };
            let state = match header.opcode {
                0xA8 => header.state,
                0xAA => None,
                _ => return,
            };
            (header.unit(), Update::Withhold(state))
        };
        let live = self.live(world, movement);
        let owner = live
            .recipient(unit)
            .filter(|owner| self.scope == Scope::Open || matches!(owner, Recipient::Local { .. }));
        if self.scope == Scope::Open && unit.0 == 0 && warlock::enabled()
            && let Some(message) = strict
            && let Some(player) = live.warlock(unit.1)
        {
            self.warlock.state(message, player, world);
        }
        self.active.observe(unit, owner, update);
    }

    pub fn snapshot(&self, world: &ClientWorld, movement: &MovementLane) -> Snapshot {
        let live = self.live(world, movement);
        Snapshot {
            warlock: self.warlock.snapshot(|owner| {
                self.scope == Scope::Open && warlock::enabled() && live.warlock(owner.unit().1) == Some(owner)
            }),
            local: live.local.filter(|_| self.scope == Scope::Open),
            active: self
                .active
                .snapshot()
                .filter(|owner| live.recipient(owner.recipient.unit()) == Some(owner.recipient))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs::Position;

    #[test]
    fn native_warlock_receipt_requires_living_assignment_and_class() {
        let mut world = ClientWorld::new("Test");
        let mut movement = MovementLane::new(None, false, false);
        let mut recipients = Recipients::default();
        let assign = |id, name: &[u8], class| WorldEvent::PlayerAssigned {
            id, name: name.to_vec(), class, position: Position { x: 20, y: 30 },
        };
        for event in [assign(8, b"Test", 7), assign(9, b"Peer", 7), assign(10, b"Other", 6)] {
            world.apply(&event);
            movement.observe(&event, world.position, world.player_id, 1);
        }
        let live = recipients.live(&world, &movement);
        assert_eq!(live.warlock(8), Some(Recipient::Local { id: 8, assignment: 1 }));
        assert_eq!(live.warlock(9), Some(Recipient::OtherPlayer { id: 9, generation: 1 }));
        assert_eq!(live.warlock(10), None);
        movement.life = LifeState::Dead;
        movement.players.units.get_mut(&9).unwrap().life = OtherLife::Dead;
        assert_eq!(recipients.live(&world, &movement).warlock(8), None);
        assert_eq!(recipients.live(&world, &movement).warlock(9), None);
        movement.life = LifeState::Alive;
        recipients.removed_local = Some(8);
        assert_eq!(recipients.live(&world, &movement).warlock(8), None);
        recipients.removed_local = None;
        world.hud.class = Some(6);
        assert_eq!(recipients.live(&world, &movement).warlock(8), None);
    }
}
