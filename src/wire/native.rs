//! Negotiated TCP/IP snapshots and live successes. Session supplies the checked opcode and the complete frame.
//! The classic catalogue and its raw replay path never decode these messages.

use std::collections::{BTreeMap, VecDeque};
use std::time::Instant;

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::d2r::{
    ALL_CAPABILITIES, CAP_DIFFICULTY_SCALING, CAP_HIRELING_SPEEDS, CAP_MOD_PROTOCOL, CAP_MONSTER_STATUS,
    CAP_TERROR_ZONES, CAP_WARLOCK, DIFFICULTY_SCALING, Event, HIRELING_SPEEDS, MOD_MESSAGE, MONSTER_STATUS,
    REQUIRED_CAPABILITIES, STASH_CAPABILITIES, TerrorZone, WarlockState,
};
use d2_gs::hirelings::PetPacket;
use d2_gs::monsters::{MonsterPacket, ServerUnitId};
use d2_gs::movement::ServerMotion;
use d2_gs::party_roster::RosterPacket;

use super::{Wire, npc_services};
use crate::monsters::MonsterRegistry;

// Session tags these opcodes as Other after negotiating the corresponding feature.
pub(super) const TERROR_ZONE: u8 = 0xE0;
pub(super) const WARLOCK_STATE: u8 = 0xE1;
pub(super) const WARLOCK_SUCCESS: u8 = 0xE2;

pub(super) fn event_capability(op: u8) -> Option<u32> {
    match op {
        TERROR_ZONE => Some(CAP_TERROR_ZONES),
        WARLOCK_STATE | WARLOCK_SUCCESS => Some(CAP_WARLOCK),
        MONSTER_STATUS => Some(CAP_MONSTER_STATUS),
        HIRELING_SPEEDS => Some(CAP_HIRELING_SPEEDS),
        DIFFICULTY_SCALING => Some(CAP_DIFFICULTY_SCALING),
        MOD_MESSAGE => Some(CAP_MOD_PROTOCOL),
        _ => None,
    }
}

/// Authoritative monster difficulty scaling state broadcast via native S2C `0xE8`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DifficultyScalingState {
    /// `None` = Automatic (match actual player count), `Some(1..=8)` = Custom scaling.
    pub custom: Option<u8>,
    /// Active effective player count (`1..=8`) reported by the server.
    pub effective_players: u8,
}

/// Base + equipped gear animation speeds for one hireling, excluding temporary buffs/debuffs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HirelingSpeeds {
    /// Base attack animation speed percent (`100 - WSM + diminished(gear IAS)`), clamped to `u8`.
    pub attack_speed: u8,
    /// Base cast animation speed percent (`100 + diminished(gear FCR)`, `100..=175`) for Act III
    /// Iron Wolf hirelings; `0` for all other hireling types.
    pub cast_speed: u8,
    /// Compare with the drawn monster's spawn before using a snapshot.
    pub spawn: u32,
}

/// The server's full status for this observer, independent of any particular attack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MonsterStatus {
    /// Zero is a reported level, distinct from an absent status.
    pub level: u8,
    /// Bits 0..=5 are physical, magic, fire, lightning, cold and poison.
    pub immunities: u8,
    /// Compare with the drawn monster's spawn before using a snapshot.
    pub spawn: u32,
}

// Latest-wins snapshots may skip several 64-frame Play batches.
const SUCCESS_HISTORY: usize = 256;
const RECENT_REMOVALS: usize = 256;

/// One authoritative live success, captured before later frames can change its target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WarlockSuccess {
    pub owner_id: u32,
    pub skill_id: u16,
    /// Strictly increasing across all owners in this game. Gaps are valid.
    pub serial: u32,
    /// The original monster GUID, or u32::MAX when the server has no target.
    pub target_id: u32,
    /// Last confirmed subtiles of that monster, never a replacement minion or caster.
    pub target_position: Option<Position>,
    /// Spawn generation paired with target_id for the exact original drawable instance.
    pub target_spawn: Option<u32>,
    pub received: Instant,
}

#[derive(Default)]
pub(super) struct WarlockFeed {
    last_serial: u32,
    live: Option<WarlockSuccess>,
    removed: VecDeque<(ServerUnitId, u32, Position)>,
}

impl WarlockFeed {
    // A removal can arrive ahead of its confirmation. Save the last confirmed point
    // while ClientWorld still has it, keyed by monster GUID, independent of pet ownership.
    pub(super) fn remember_removed(&mut self, monsters: &MonsterRegistry, id: ServerUnitId) {
        if let Some(unit) = monsters.get(id) {
            if self.removed.len() == RECENT_REMOVALS {
                self.removed.pop_front();
            }
            self.removed.push_back((id, unit.spawn, unit.position));
        }
    }

    fn accepts(&self, skill_id: u16, serial: u32) -> bool {
        matches!(skill_id, 379 | 380 | 381 | 382) && serial > self.last_serial
    }

    fn target(&self, monsters: &MonsterRegistry, target_id: u32) -> Option<(u32, Position)> {
        if target_id == u32::MAX {
            return None;
        }
        let id = ServerUnitId(target_id);
        monsters.get(id).map(|u| (u.spawn, u.position)).or_else(|| {
            self.removed
                .iter()
                .rev()
                .find(|(old, _, _)| *old == id)
                .map(|(_, spawn, p)| (*spawn, *p))
        })
    }
}

/// Server-owned presentation data for one join. Ordinary pet and monster events still own units.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NativeView {
    /// Last full announcement, including disabled or empty rotations and the server's UTC expiry.
    pub terror_zone: Option<TerrorZone>,
    /// Latest nonempty minion profile for each owner.
    pub warlock_state: BTreeMap<u32, WarlockState>,
    /// Recent successes in session order. Consume only serials newer than the last seen.
    pub warlock_successes: VecDeque<WarlockSuccess>,
    /// Current assigned monsters by server GUID, scoped to this observer.
    pub monster_status: BTreeMap<u32, MonsterStatus>,
    /// Current assigned hireling base+gear speeds by server GUID, scoped to this observer.
    pub hireling_speeds: BTreeMap<u32, HirelingSpeeds>,
    /// Last authoritative monster difficulty scaling state from native S2C `0xE8`.
    pub difficulty_scaling: Option<DifficultyScalingState>,
}

pub(super) fn caps() -> u32 {
    // The ruleset returns zero in classic mode and before a successful game profile.
    checked_caps(crate::ruleset::negotiated_caps())
}

pub(super) fn checked_caps(bits: u32) -> u32 {
    let base = bits & !d2_gs::d2r::CAP_WIDE_STATS;
    if base == STASH_CAPABILITIES
        || (base & REQUIRED_CAPABILITIES == REQUIRED_CAPABILITIES && base & !ALL_CAPABILITIES == 0)
    {
        bits
    } else {
        0
    }
}

fn active_levels(zone: &TerrorZone) -> Vec<(u32, i32)> {
    if !zone.enabled {
        return Vec::new();
    }
    zone.levels
        .iter()
        .map(|level| (u32::from(level.level_id), i32::from(level.terror_level)))
        .collect()
}

pub(super) fn show_zone(zone: Option<&TerrorZone>) {
    if let Some(zone) = zone {
        crate::server_caps::replace_terror_zones(&active_levels(zone), zone.expires_at);
    } else {
        crate::server_caps::reset_terror_zones();
    }
}

impl NativeView {
    pub(super) fn remove_unit(&mut self, unit_type: u8, id: u32) -> bool {
        // 0x0A can mean either the owner or the pet left view. Monster status and
        // hireling speeds are spawn-scoped. The roster need not repeat on room re-entry.
        if unit_type != npc_services::UNIT_MONSTER {
            return false;
        }
        let status = self.monster_status.remove(&id).is_some();
        let speeds = self.hireling_speeds.remove(&id).is_some();
        status || speeds
    }

    // Loss of pet ownership alone does not remove a visible monster.
    fn remove_minion(&mut self, id: u32) -> bool {
        let mut changed = false;
        self.warlock_state.retain(|_, state| {
            let before = state.minions.len();
            state.minions.retain(|m| m.unit_id != id);
            changed |= before != state.minions.len();
            !state.minions.is_empty()
        });
        changed
    }

    fn replace_owner(&mut self, state: WarlockState) -> bool {
        let owner = state.owner_id;
        if state.minions.is_empty() {
            return self.warlock_state.remove(&owner).is_some();
        }
        if self.warlock_state.get(&owner) == Some(&state) {
            return false;
        }
        self.warlock_state.insert(owner, state);
        true
    }
}

impl Wire {
    /// Play consumes each accepted success once, immediately after the corresponding step.
    /// Snapshot publication and owner-list refreshes never enqueue live callbacks.
    pub fn take_warlock_success(&mut self) -> Option<WarlockSuccess> {
        self.warlock.live.take()
    }

    /// Play consumes decoded S2C `0xEC` mod-channel payloads in arrival order after each step.
    pub fn take_mod_messages(&mut self) -> Vec<(u16, Vec<u8>)> {
        self.live_mod_messages.drain(..).collect()
    }

    pub(super) fn reset_monster_status(&mut self, unloaded: bool) -> (bool, bool) {
        // ClientWorld keeps the previous registry until the next act arrives.
        self.monster_status_unloaded = unloaded;
        let status_changed = !self.native.monster_status.is_empty();
        let speeds_cleared = !self.native.hireling_speeds.is_empty();
        self.native.monster_status.clear();
        self.native.hireling_speeds.clear();
        (status_changed || speeds_cleared, speeds_cleared)
    }

    fn clear_warlock_events(&mut self) -> bool {
        // Only a new session can restart the serial.
        self.warlock.live = None;
        self.warlock.removed.clear();
        let changed = !self.native.warlock_successes.is_empty();
        self.native.warlock_successes.clear();
        changed
    }

    pub(super) fn retain_native(&mut self, caps: u32, show: impl FnOnce(Option<&TerrorZone>)) -> bool {
        let mut changed = false;
        let mut cleared_speeds = false;
        if caps & CAP_TERROR_ZONES == 0 && self.native.terror_zone.take().is_some() {
            show(None);
            changed = true;
        }
        if caps & CAP_MONSTER_STATUS == 0 && !self.native.monster_status.is_empty() {
            self.native.monster_status.clear();
            changed = true;
        }
        if caps & CAP_HIRELING_SPEEDS == 0 && !self.native.hireling_speeds.is_empty() {
            self.native.hireling_speeds.clear();
            changed = true;
            cleared_speeds = true;
        }
        if caps & CAP_DIFFICULTY_SCALING == 0 && self.native.difficulty_scaling.take().is_some() {
            changed = true;
        }
        if caps & CAP_WARLOCK == 0 {
            changed |= self.clear_warlock_events() || !self.native.warlock_state.is_empty();
            self.native.warlock_state.clear();
        }
        if caps & CAP_MOD_PROTOCOL == 0 {
            self.live_mod_messages.clear();
        }
        if changed {
            self.bump();
        }
        cleared_speeds
    }

    pub(super) fn observe_native(
        &mut self,
        event: &WorldEvent,
        raw: &[u8],
        caps: u32,
        monsters: &MonsterRegistry,
        mut show: impl FnMut(Option<&TerrorZone>),
    ) -> Vec<super::Effect> {
        self.warlock.live = None;
        self.native_terminated |= matches!(event, WorldEvent::Motion(ServerMotion::Terminated));
        if self.native_terminated || self.units.session_end.is_some() {
            return if self.retain_native(0, show) {
                vec![super::Effect::ClearHirelingSpeeds]
            } else {
                Vec::new()
            };
        }
        let mut effects = Vec::new();
        if self.retain_native(caps, &mut show) {
            effects.push(super::Effect::ClearHirelingSpeeds);
        }
        let changed = match event {
            WorldEvent::UnloadComplete | WorldEvent::ActLoaded { .. } => {
                let (changed, speeds_cleared) =
                    self.reset_monster_status(matches!(event, WorldEvent::UnloadComplete));
                if speeds_cleared {
                    effects.push(super::Effect::ClearHirelingSpeeds);
                }
                self.clear_warlock_events() || changed
            }
            // Even a second assignment without an intervening removal is a fresh spawn.
            WorldEvent::Monster(MonsterPacket::Assign(assign)) => {
                let status = self.native.monster_status.remove(&assign.id.0).is_some();
                let speeds = self.native.hireling_speeds.remove(&assign.id.0).is_some();
                status || speeds
            }
            WorldEvent::Roster(RosterPacket::Left { player }) => {
                self.native.warlock_state.remove(player).is_some()
            }
            // Live removals also reach on_message through RAW_OPCODES. Typed replay may lack the frame.
            WorldEvent::Monster(MonsterPacket::Removed { unit }) if raw.is_empty() => {
                self.native.remove_unit(unit.unit_type, unit.id.0)
            }
            WorldEvent::Pet(PetPacket::Update {
                added: false, pet, ..
            }) => self.native.remove_minion(*pet),
            // The extension rides Other only on the negotiated session. Require the event, frame
            // and capability to agree before passing the whole packet to the protocol decoder.
            WorldEvent::Other(op) => {
                let Some(required) = event_capability(*op) else {
                    return effects;
                };
                if caps & required == 0 || raw.first() != Some(op) {
                    self.refused += 1;
                    return effects;
                }
                match Event::decode(raw) {
                    Ok(Event::TerrorZone(zone)) if *op == TERROR_ZONE => {
                        if self.native.terror_zone.as_ref() == Some(&zone) {
                            return effects;
                        }
                        show(Some(&zone));
                        self.native.terror_zone = Some(zone);
                        true
                    }
                    Ok(Event::MonsterStatus {
                        unit_id,
                        level,
                        immunities,
                    }) if *op == MONSTER_STATUS => {
                        if self.monster_status_unloaded {
                            return effects;
                        }
                        let Some(unit) = monsters.get(ServerUnitId(unit_id)) else {
                            // Never queue an unseen unit's status for a future use of the GUID.
                            return effects;
                        };
                        let status = MonsterStatus {
                            level,
                            immunities,
                            spawn: unit.spawn,
                        };
                        self.native.monster_status.insert(unit_id, status) != Some(status)
                    }
                    Ok(Event::HirelingSpeeds {
                        unit_id,
                        attack_speed,
                        cast_speed,
                    }) if *op == HIRELING_SPEEDS => {
                        if self.monster_status_unloaded {
                            return effects;
                        }
                        let Some(unit) = monsters.get(ServerUnitId(unit_id)) else {
                            // Never queue an unseen unit's speeds for a future use of the GUID.
                            return effects;
                        };
                        let speeds = HirelingSpeeds {
                            attack_speed,
                            cast_speed,
                            spawn: unit.spawn,
                        };
                        let updated =
                            self.native.hireling_speeds.insert(unit_id, speeds) != Some(speeds);
                        if updated {
                            effects.push(super::Effect::HirelingBaseSpeeds {
                                id: ServerUnitId(unit_id),
                                spawn: unit.spawn,
                                speeds: Some(crate::monsters::HirelingBaseSpeeds {
                                    attack_speed,
                                    cast_speed,
                                }),
                            });
                        }
                        updated
                    }
                    Ok(Event::DifficultyScaling {
                        custom,
                        effective_players,
                    }) if *op == DIFFICULTY_SCALING => {
                        let state = DifficultyScalingState {
                            custom,
                            effective_players,
                        };
                        if self.native.difficulty_scaling == Some(state) {
                            return effects;
                        }
                        self.native.difficulty_scaling = Some(state);
                        true
                    }
                    Ok(Event::WarlockState(state)) if *op == WARLOCK_STATE => {
                        self.native.replace_owner(state)
                    }
                    Ok(Event::WarlockSkillSuccess {
                        owner_id,
                        skill_id,
                        serial,
                        target_id,
                    }) if *op == WARLOCK_SUCCESS => {
                        if !self.warlock.accepts(skill_id, serial) {
                            return effects;
                        }
                        let (target_spawn, target_position) =
                            self.warlock.target(monsters, target_id).unzip();
                        let success = WarlockSuccess {
                            owner_id,
                            skill_id,
                            serial,
                            target_id,
                            target_position,
                            target_spawn,
                            received: Instant::now(),
                        };
                        self.warlock.last_serial = serial;
                        self.warlock.live = Some(success);
                        if self.native.warlock_successes.len() == SUCCESS_HISTORY {
                            self.native.warlock_successes.pop_front();
                        }
                        self.native.warlock_successes.push_back(success);
                        true
                    }
                    Ok(Event::ModMessage {
                        channel_id,
                        payload,
                    }) if *op == MOD_MESSAGE => {
                        self.live_mod_messages.push_back((channel_id, payload));
                        false
                    }
                    _ => {
                        self.refused += 1;
                        return effects;
                    }
                }
            }
            _ => false,
        };
        if changed {
            self.bump();
        }
        effects
    }
}

#[cfg(test)]
mod observer_tests;
#[cfg(test)]
mod warlock_accept_tests;

#[cfg(all(test, feature = "world"))]
mod native_tzcheck;

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::wire::Facts;
    use crate::world::ClientWorld;
    use d2_gs::d2gs_messages::{ServerMessage, s2c};
    use d2_gs::d2r::{TerrorLevel, WarlockMinion};

    const ZONES: u32 = REQUIRED_CAPABILITIES | CAP_TERROR_ZONES;
    const WARLOCK: u32 = REQUIRED_CAPABILITIES | CAP_WARLOCK;
    const BOTH: u32 = ZONES | WARLOCK;

    fn zone(enabled: bool, levels: &[(u16, u8)]) -> Event {
        Event::TerrorZone(TerrorZone {
            enabled,
            zone_id: 7,
            expires_at: 4_500_000_000,
            levels: levels
                .iter()
                .map(|&(level_id, terror_level)| TerrorLevel {
                    level_id,
                    terror_level,
                })
                .collect(),
        })
    }

    fn owner(owner_id: u32, ids: &[u32]) -> Event {
        Event::WarlockState(WarlockState {
            owner_id,
            minions: ids
                .iter()
                .map(|&unit_id| WarlockMinion {
                    unit_id,
                    class_id: 8,
                    skill_id: 400,
                    skill_level: 3,
                    bound: true,
                })
                .collect(),
        })
    }

    fn success(owner_id: u32, skill_id: u16, serial: u32, target_id: u32) -> Event {
        Event::WarlockSkillSuccess {
            owner_id,
            skill_id,
            serial,
            target_id,
        }
    }

    fn feed(wire: &mut Wire, caps: u32, packet: Event) -> Vec<Option<Vec<(u32, i32)>>> {
        let raw = packet.encode().unwrap();
        let mut updates = Vec::new();
        wire.observe_native(
            &WorldEvent::Other(raw[0]),
            &raw,
            checked_caps(caps),
            &MonsterRegistry::new(None),
            |zone| {
                updates.push(zone.map(active_levels));
            },
        );
        updates
    }

    #[test]
    fn classic_session_ignores_extensions_and_keeps_the_cached_view() {
        let mut wire = Wire::keeping_routes();
        let original = wire.publish();
        let mut world = ClientWorld::new("Sage");
        for packet in [
            zone(true, &[(2, 82)]),
            owner(9, &[3]),
            success(9, 379, 1, 3),
            Event::MonsterStatus {
                unit_id: 3,
                level: 88,
                immunities: 1,
            },
            Event::HirelingSpeeds {
                unit_id: 3,
                attack_speed: 142,
                cast_speed: 0,
            },
        ] {
            let raw = packet.encode().unwrap();
            assert!(
                wire.session_step(&mut world, &WorldEvent::Other(raw[0]), &raw, 1)
                    .is_none()
            );
        }
        assert!(Arc::ptr_eq(&original, &wire.publish()));
        assert!(wire.routed.is_empty());
        assert_eq!(wire.refused, 0);
    }

    #[test]
    fn requires_a_valid_profile_and_the_individual_capability() {
        for caps in [
            0,
            CAP_TERROR_ZONES | CAP_WARLOCK,
            u32::MAX,
            REQUIRED_CAPABILITIES,
            ZONES,
            WARLOCK,
            BOTH,
        ] {
            let mut wire = Wire::new();
            feed(&mut wire, caps, zone(true, &[(2, 82)]));
            feed(&mut wire, caps, owner(9, &[3]));
            feed(&mut wire, caps, success(9, 381, 1, 3));
            let view = wire.publish_current();
            assert_eq!(
                view.native.terror_zone.is_some(),
                matches!(caps, ZONES | BOTH)
            );
            assert_eq!(
                wire.take_warlock_success().is_some(),
                matches!(caps, WARLOCK | BOTH)
            );
            assert_eq!(
                !view.native.warlock_successes.is_empty(),
                matches!(caps, WARLOCK | BOTH)
            );
            assert_eq!(
                view.native.warlock_state.contains_key(&9),
                matches!(caps, WARLOCK | BOTH)
            );
        }
    }

    #[test]
    fn mismatched_or_incomplete_packets_cannot_replace_state() {
        let mut wire = Wire::new();
        feed(&mut wire, BOTH, zone(true, &[(2, 82)]));
        feed(&mut wire, BOTH, owner(9, &[3]));
        let before = wire.publish_current();
        for packet in [
            zone(true, &[(3, 83)]),
            owner(9, &[4]),
            success(9, 382, 1, 4),
        ] {
            let raw = packet.encode().unwrap();
            let op = raw[0];
            let wrong = if op == TERROR_ZONE {
                WARLOCK_STATE
            } else {
                TERROR_ZONE
            };
            let joined = [raw.as_slice(), raw.as_slice()].concat();
            for (event, bytes) in [
                (WorldEvent::Other(op), &joined[..]),
                (WorldEvent::Other(wrong), &raw[..]),
                (WorldEvent::Other(op), &raw[..raw.len() - 1]),
                (WorldEvent::Other(op), &raw[..0]),
                (WorldEvent::LoadComplete, &raw[..]),
            ] {
                wire.observe_native(&event, bytes, BOTH, &MonsterRegistry::new(None), |_| {
                    panic!("unexpected zone update")
                });
            }
        }
        assert_eq!(wire.refused, 12);
        assert_eq!(wire.take_warlock_success(), None);
        assert!(Arc::ptr_eq(&before, &wire.publish_current()));
    }

    fn assigned_monster(id: u32) -> MonsterPacket {
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId};
        MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(id),
            class: MonsterClassId(0),
            position: Position { x: 121, y: 318 },
            life: Life128(128),
            bits: vec![1],
        })
    }

    fn status(id: u32, level: u8, immunities: u8) -> Vec<u8> {
        Event::MonsterStatus {
            unit_id: id,
            level,
            immunities,
        }
        .encode()
        .unwrap()
    }

    fn receive_status(wire: &mut Wire, monsters: &MonsterRegistry, bits: u32, raw: &[u8]) {
        wire.observe_native(
            &WorldEvent::Other(MONSTER_STATUS),
            raw,
            checked_caps(bits),
            monsters,
            |_| panic!("unexpected zone update"),
        );
    }

    #[test]
    fn monster_status_requires_its_capability_and_a_valid_complete_frame() {
        let mut monsters = MonsterRegistry::new(None);
        monsters.apply(&assigned_monster(7));
        let raw = status(7, 91, 0x24);
        for caps in [0, CAP_MONSTER_STATUS, BOTH, ALL_CAPABILITIES | 0x8000_0000] {
            let mut wire = Wire::new();
            receive_status(&mut wire, &monsters, caps, &raw);
            assert!(wire.publish_current().native.monster_status.is_empty());
            assert_eq!(wire.refused, 1);
        }
        let mut wire = Wire::new();
        let caps = REQUIRED_CAPABILITIES | CAP_MONSTER_STATUS;
        receive_status(&mut wire, &monsters, caps, &raw);
        let before = wire.publish_current();
        assert_eq!(before.native.monster_status[&7].immunities, 0x24);
        for mask in [0x40, 0x80, 0xff] {
            let mut invalid = status(7, 88, 0);
            *invalid.last_mut().unwrap() = mask;
            receive_status(&mut wire, &monsters, caps, &invalid);
        }
        receive_status(&mut wire, &monsters, caps, &raw[..6]);
        receive_status(&mut wire, &monsters, caps, &[raw.as_slice(), &[0]].concat());
        receive_status(
            &mut wire,
            &monsters,
            caps,
            &success(7, 382, 1, 7).encode().unwrap(),
        );
        wire.observe_native(
            &WorldEvent::Other(WARLOCK_SUCCESS),
            &raw,
            ALL_CAPABILITIES,
            &monsters,
            |_| panic!(),
        );
        assert_eq!(wire.refused, 7);
        assert!(Arc::ptr_eq(&before, &wire.publish_current()));
        assert_eq!(wire.take_warlock_success(), None);
    }

    #[test]
    fn monster_status_replaces_both_fields_and_keeps_duplicate_views_cached() {
        let mut wire = Wire::new();
        let mut monsters = MonsterRegistry::new(None);
        let caps = ALL_CAPABILITIES;
        let id = 0xfe12_3456;
        let first = status(id, 0, 0);
        receive_status(&mut wire, &monsters, caps, &first);
        assert!(wire.native.monster_status.is_empty());
        let assign = assigned_monster(id);
        monsters.apply(&assign);
        let spawn = monsters.get(ServerUnitId(id)).unwrap().spawn;
        assert!(wire.publish_current().native.monster_status.is_empty());
        receive_status(&mut wire, &monsters, caps, &first);
        let initial = wire.publish_current();
        assert_eq!(
            initial.native.monster_status[&id],
            MonsterStatus {
                level: 0,
                immunities: 0,
                spawn
            }
        );
        let mut previous = Arc::clone(&initial);
        for (level, immunities) in [(255, 0), (255, 0x3f), (91, 0x24), (91, 0)] {
            let raw = status(id, level, immunities);
            receive_status(&mut wire, &monsters, caps, &raw);
            let current = wire.publish_current();
            assert!(!Arc::ptr_eq(&previous, &current));
            assert_eq!(
                current.native.monster_status[&id],
                MonsterStatus {
                    level,
                    immunities,
                    spawn
                }
            );
            receive_status(&mut wire, &monsters, caps, &raw);
            assert!(Arc::ptr_eq(&current, &wire.publish_current()));
            previous = current;
        }
        // The registry assigns a new generation even if the old removal was missed.
        monsters.apply(&assign);
        wire.observe_native(
            &WorldEvent::Monster(assign),
            &[],
            caps,
            &monsters,
            |_| panic!(),
        );
        assert!(wire.publish_current().native.monster_status.is_empty());
        receive_status(&mut wire, &monsters, caps, &first);
        assert_ne!(wire.native.monster_status[&id].spawn, spawn);
        assert_eq!(initial.native.monster_status[&id].spawn, spawn);
    }

    #[test]
    fn monster_status_only_retires_with_the_monster_or_its_scope() {
        let mut wire = Wire::new();
        let mut world = ClientWorld::new("Sage");
        let caps = ALL_CAPABILITIES;
        world.monsters.apply(&assigned_monster(7));
        let monsters = &world.monsters;
        let raw = status(7, 90, 0x12);
        feed(&mut wire, caps, owner(9, &[7]));
        feed(&mut wire, caps, success(9, 382, 1, 7));
        assert!(wire.take_warlock_success().is_some());
        receive_status(&mut wire, monsters, caps, &raw);
        let pet = WorldEvent::Pet(PetPacket::Update {
            added: false,
            pet_type: 0,
            monster_class: 0,
            owner: 9,
            pet: 7,
        });
        wire.observe_native(&pet, &[], caps, monsters, |_| panic!());
        assert!(wire.native.warlock_state.is_empty());
        assert_eq!(wire.native.warlock_successes.len(), 1);
        assert_eq!(wire.take_warlock_success(), None);
        let facts = Facts {
            world: &world,
            now_ms: 0,
        };
        let remove = |unit_type| {
            ServerMessage::RemoveUnit(s2c::RemoveUnit {
                unit_type,
                unit_id: 7,
            })
        };
        wire.on_message(&remove(0), &facts);
        assert!(
            wire.publish_current()
                .native
                .monster_status
                .contains_key(&7)
        );
        wire.on_message(&remove(1), &facts);
        assert!(wire.publish_current().native.monster_status.is_empty());

        receive_status(&mut wire, monsters, caps, &raw);
        wire.retain_native(BOTH, |_| panic!());
        assert!(wire.publish_current().native.monster_status.is_empty());
        assert_eq!(wire.native.warlock_successes.len(), 1);
        receive_status(&mut wire, monsters, caps, &raw);
        wire.observe_native(
            &WorldEvent::UnloadComplete,
            &[],
            caps,
            monsters,
            |_| panic!(),
        );
        receive_status(&mut wire, monsters, caps, &raw);
        assert!(wire.publish_current().native.monster_status.is_empty());
        let act = WorldEvent::ActLoaded {
            act: 1,
            area: 40,
            seed: 1,
        };
        wire.observe_native(&act, &[], caps, monsters, |_| panic!());
        receive_status(&mut wire, monsters, caps, &raw);
        assert!(
            wire.publish_current()
                .native
                .monster_status
                .contains_key(&7)
        );
        wire.observe_native(&act, &[], caps, monsters, |_| panic!());
        assert!(wire.publish_current().native.monster_status.is_empty());
        receive_status(&mut wire, monsters, caps, &raw);
        wire.observe_native(
            &WorldEvent::Motion(ServerMotion::Terminated),
            &[],
            caps,
            monsters,
            |_| panic!(),
        );
        receive_status(&mut wire, monsters, caps, &raw);
        assert!(wire.publish_current().native.monster_status.is_empty());
    }

    #[test]
    fn successes_are_once_per_session_across_owners_skills_and_refreshes() {
        let mut wire = Wire::new();
        assert!(!wire.warlock.accepts(379, 0));
        for other in [378, 383, u16::MAX] {
            assert!(!wire.warlock.accepts(other, 1));
        }
        let mut accepted = Vec::new();
        for (owner_id, skill_id, serial, fresh) in [
            (9, 379, 1, true),
            (9, 379, 1, false),
            (8, 380, 2, true),
            (8, 380, 2, false),
            (7, 381, 1, false),
            (7, 381, 4, true),
            (9, 382, 2, false),
            (9, 382, u32::MAX, true),
            (7, 379, 1, false),
        ] {
            let before = wire.publish_current();
            feed(
                &mut wire,
                WARLOCK,
                success(owner_id, skill_id, serial, u32::MAX),
            );
            let after = wire.publish_current();
            assert_eq!(Arc::ptr_eq(&before, &after), !fresh);
            let live = wire.take_warlock_success();
            assert_eq!(live.is_some(), fresh);
            if let Some(event) = live {
                assert_eq!(
                    (event.owner_id, event.skill_id, event.serial),
                    (owner_id, skill_id, serial)
                );
                assert_eq!(
                    (event.target_id, event.target_spawn, event.target_position),
                    (u32::MAX, None, None)
                );
                accepted.push(event);
            }
            assert_eq!(wire.take_warlock_success(), None);
            feed(&mut wire, WARLOCK, owner(owner_id, &[5]));
            feed(&mut wire, WARLOCK, owner(owner_id, &[]));
            assert_eq!(wire.take_warlock_success(), None);
            assert!(
                wire.publish_current()
                    .native
                    .warlock_successes
                    .iter()
                    .eq(accepted.iter())
            );
        }
        let mut next = Wire::new();
        feed(&mut next, WARLOCK, success(9, 379, 1, 4));
        assert_eq!(next.take_warlock_success().unwrap().serial, 1);
    }

    #[test]
    fn original_monster_subtiles_survive_removal_and_later_id_reuse() {
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, UnitRef};
        let mut wire = Wire::new();
        let mut monsters = MonsterRegistry::new(None);
        let id = ServerUnitId(0xf000_0042);
        let assign = |position| {
            MonsterPacket::Assign(MonsterAssign {
                id,
                class: MonsterClassId(0),
                position,
                life: Life128(128),
                bits: vec![1],
            })
        };
        let original = Position { x: 121, y: 318 };
        let replacement = Position { x: 132, y: 441 };
        let receive = |wire: &mut Wire, monsters: &MonsterRegistry, serial, target| {
            let raw = success(12, 382, serial, target).encode().unwrap();
            assert_eq!(raw[0], WARLOCK_SUCCESS);
            wire.observe_native(
                &WorldEvent::Other(WARLOCK_SUCCESS),
                &raw,
                WARLOCK,
                monsters,
                |_| panic!(),
            );
            let event = wire.take_warlock_success().unwrap();
            assert_eq!(event.target_id, target);
            (event.target_spawn, event.target_position)
        };
        monsters.apply(&assign(original));
        let first = monsters.get(id).unwrap().spawn;
        assert_eq!(
            receive(&mut wire, &monsters, 1, id.0),
            (Some(first), Some(original))
        );
        wire.warlock.remember_removed(&monsters, id);
        monsters.apply(&MonsterPacket::Removed {
            unit: UnitRef {
                unit_type: npc_services::UNIT_MONSTER,
                id,
            },
        });
        assert!(monsters.get(id).is_none());
        feed(&mut wire, WARLOCK, owner(12, &[77]));
        assert_eq!(
            receive(&mut wire, &monsters, 2, id.0),
            (Some(first), Some(original))
        );
        assert_eq!(receive(&mut wire, &monsters, 3, 77), (None, None));
        monsters.apply(&assign(replacement));
        let second = monsters.get(id).unwrap().spawn;
        assert_ne!(first, second);
        assert_eq!(
            receive(&mut wire, &monsters, 4, id.0),
            (Some(second), Some(replacement))
        );
        let view = wire.publish_current();
        for event in view.native.warlock_successes.iter().take(2) {
            assert_eq!(event.target_position, Some(original));
            assert_eq!(event.target_spawn, Some(first));
        }
        wire.observe_native(
            &WorldEvent::UnloadComplete,
            &[],
            WARLOCK,
            &monsters,
            |_| panic!(),
        );
        assert!(wire.warlock.removed.is_empty());
        assert!(wire.publish_current().native.warlock_successes.is_empty());
    }

    #[test]
    fn bounded_history_and_reset_do_not_rearm_a_success() {
        let mut wire = Wire::new();
        let monsters = MonsterRegistry::new(None);
        let last = SUCCESS_HISTORY as u32 + 3;
        for serial in 1..=last {
            let raw = success(42, 379, serial, 1).encode().unwrap();
            wire.observe_native(
                &WorldEvent::Other(WARLOCK_SUCCESS),
                &raw,
                WARLOCK,
                &monsters,
                |_| panic!(),
            );
            assert_eq!(wire.take_warlock_success().unwrap().serial, serial);
        }
        let view = wire.publish_current();
        assert_eq!(view.native.warlock_successes.len(), SUCCESS_HISTORY);
        assert_eq!(view.native.warlock_successes.front().unwrap().serial, 4);
        assert_eq!(view.native.warlock_successes.back().unwrap().serial, last);
        let act = WorldEvent::ActLoaded {
            act: 1,
            area: 40,
            seed: 1,
        };
        wire.observe_native(&act, &[], WARLOCK, &monsters, |_| panic!());
        feed(&mut wire, WARLOCK, success(42, 379, last, 1));
        assert!(wire.publish_current().native.warlock_successes.is_empty());
        feed(&mut wire, WARLOCK, success(42, 381, last + 1, 1));
        assert_eq!(wire.publish_current().native.warlock_successes.len(), 1);
        wire.retain_native(ZONES, |_| panic!());
        assert_eq!(wire.take_warlock_success(), None);
        feed(&mut wire, WARLOCK, success(42, 381, last + 1, 1));
        assert!(wire.publish_current().native.warlock_successes.is_empty());
        feed(&mut wire, WARLOCK, success(42, 382, last + 2, 1));
        wire.observe_native(
            &WorldEvent::Motion(ServerMotion::Terminated),
            &[],
            WARLOCK,
            &monsters,
            |_| panic!(),
        );
        feed(&mut wire, WARLOCK, success(42, 379, last + 3, 1));
        assert_eq!(wire.take_warlock_success(), None);
        assert!(wire.publish_current().native.warlock_successes.is_empty());
    }

    #[test]
    fn rotation_replaces_levels_and_preserves_server_expiry_across_acts() {
        let mut wire = Wire::new();
        let first = zone(true, &[(2, 82), (3, 83)]);
        assert_eq!(
            feed(&mut wire, ZONES, first.clone()),
            [Some(vec![(2, 82), (3, 83)])]
        );
        let before = wire.publish_current();
        assert_eq!(
            before.native.terror_zone.as_ref().unwrap().expires_at,
            4_500_000_000
        );
        assert!(feed(&mut wire, ZONES, first).is_empty());
        for event in [
            WorldEvent::UnloadComplete,
            WorldEvent::ActLoaded {
                act: 1,
                area: 40,
                seed: 1,
            },
        ] {
            wire.observe_native(&event, &[], ZONES, &MonsterRegistry::new(None), |_| {
                panic!("unexpected reset")
            });
        }
        assert!(Arc::ptr_eq(&before, &wire.publish_current()));
        assert_eq!(
            feed(&mut wire, ZONES, zone(true, &[(5, 85)])),
            [Some(vec![(5, 85)])]
        );
        assert_eq!(feed(&mut wire, ZONES, zone(true, &[])), [Some(vec![])]);
        assert_eq!(
            feed(&mut wire, ZONES, zone(false, &[(6, 86)])),
            [Some(vec![])]
        );
        assert!(
            !wire
                .publish_current()
                .native
                .terror_zone
                .as_ref()
                .unwrap()
                .enabled
        );
    }

    #[test]
    fn owner_and_peer_keep_rosters_across_independent_room_reveals() {
        const ASSIGN: [u8; 14] = [0xac, 23, 0, 0, 0, 0xe6, 2, 121, 0, 133, 0, 128, 14, 1];
        const HIDE: [u8; 6] = [0x0a, 1, 23, 0, 0, 0];

        fn receive(wire: &mut Wire, world: &mut ClientWorld, raw: &[u8]) {
            let (event, used) = d2_gs::d2gs::decode_world_typed(raw).unwrap().unwrap();
            assert_eq!(used, raw.len());
            world.apply(&event);
            wire.observe_native(&event, raw, ALL_CAPABILITIES, &world.monsters, |_| panic!());
            if crate::wire::RAW_OPCODES.contains(&raw[0]) {
                let _ = wire.on_frame(raw, &Facts { world, now_ms: 0 });
            }
        }

        let grant = WarlockState {
            owner_id: 9,
            minions: vec![WarlockMinion {
                unit_id: 23,
                class_id: 742,
                skill_id: 373,
                skill_level: 1,
                bound: false,
            }],
        };
        for player in [9, 10] {
            let mut world = ClientWorld::new("Ash");
            world.player_id = Some(player);
            let mut wire = Wire::new();
            if player == 9 {
                receive(&mut wire, &mut world, &ASSIGN);
                assert!(wire.publish_current().native.warlock_state.is_empty());
            }
            feed(
                &mut wire,
                ALL_CAPABILITIES,
                Event::WarlockState(grant.clone()),
            );
            if player != 9 {
                assert!(world.monsters.get(ServerUnitId(23)).is_none());
                receive(&mut wire, &mut world, &ASSIGN);
                receive(&mut wire, &mut world, &[0x0a, 0, 9, 0, 0, 0]);
            }
            let first = world.monsters.get(ServerUnitId(23)).unwrap().spawn;
            receive_status(
                &mut wire,
                &world.monsters,
                ALL_CAPABILITIES,
                &status(23, 91, 1),
            );
            assert_eq!(
                wire.publish_current().native.monster_status[&23].spawn,
                first
            );
            receive(&mut wire, &mut world, &HIDE);
            assert!(world.monsters.get(ServerUnitId(23)).is_none());
            let hidden = wire.publish_current();
            assert!(hidden.native.monster_status.is_empty());
            assert_eq!(hidden.native.warlock_state[&9], grant);

            receive(&mut wire, &mut world, &ASSIGN);
            assert_ne!(world.monsters.get(ServerUnitId(23)).unwrap().spawn, first);
            let visible = wire.publish_current();
            assert_eq!(visible.native.warlock_state[&9], grant);
            assert!(visible.native.monster_status.is_empty());
            assert!(visible.native.warlock_successes.is_empty());

            // Unlisting or owner departure while hidden ends membership even
            // when the same GUID and monster class subsequently reappear.
            receive(&mut wire, &mut world, &HIDE);
            if player == 9 {
                receive(
                    &mut wire,
                    &mut world,
                    &[0x7a, 0, 0, 0, 0, 0, 0, 0, 0, 23, 0, 0, 0],
                );
            } else {
                receive(&mut wire, &mut world, &[0x5c, 9, 0, 0, 0]);
            }
            assert!(wire.publish_current().native.warlock_state.is_empty());
            receive(&mut wire, &mut world, &ASSIGN);
            assert!(wire.publish_current().native.warlock_state.is_empty());
        }
    }

    #[test]
    fn per_owner_replacement_and_removal_keep_other_profiles_intact() {
        let mut wire = Wire::new();
        feed(&mut wire, WARLOCK, owner(9, &[2, 3]));
        feed(&mut wire, WARLOCK, owner(3, &[7]));
        let before = wire.publish_current();
        feed(&mut wire, WARLOCK, owner(9, &[2, 3]));
        assert!(Arc::ptr_eq(&before, &wire.publish_current()));
        feed(&mut wire, WARLOCK, owner(9, &[3, 4]));
        let announced = wire.publish_current();
        let world = ClientWorld::new("Sage");
        let facts = Facts {
            world: &world,
            now_ms: 0,
        };
        wire.on_message(
            &ServerMessage::RemoveUnit(s2c::RemoveUnit {
                unit_type: 1,
                unit_id: 3,
            }),
            &facts,
        );
        let after = wire.publish_current();
        assert_eq!(after.native.warlock_state, announced.native.warlock_state);
        assert_eq!(
            after.native.warlock_state[&3],
            before.native.warlock_state[&3]
        );
        let removed = WorldEvent::Pet(PetPacket::Update {
            added: false,
            pet_type: 0,
            monster_class: 0,
            owner: 0,
            pet: 4,
        });
        wire.observe_native(&removed, &[], WARLOCK, &world.monsters, |_| panic!());
        assert_eq!(wire.native.warlock_state[&9].minions.len(), 1);
        assert_eq!(wire.native.warlock_state[&9].minions[0].unit_id, 3);
        feed(&mut wire, WARLOCK, owner(9, &[5]));
        let replacement = wire.publish_current();
        assert_eq!(replacement.native.warlock_state[&9].minions[0].unit_id, 5);
        for (unit_type, id) in [(0, 9), (1, 5)] {
            let hidden = WorldEvent::Monster(MonsterPacket::Removed {
                unit: d2_gs::monsters::UnitRef {
                    unit_type,
                    id: ServerUnitId(id),
                },
            });
            wire.observe_native(&hidden, &[], WARLOCK, &world.monsters, |_| panic!());
            assert_eq!(
                wire.publish_current().native.warlock_state,
                replacement.native.warlock_state
            );
        }
        feed(&mut wire, WARLOCK, owner(9, &[]));
        assert_eq!(wire.native.warlock_state.len(), 1);
        wire.observe_native(
            &WorldEvent::Roster(RosterPacket::Left { player: 3 }),
            &[],
            WARLOCK,
            &world.monsters,
            |_| panic!(),
        );
        assert!(wire.publish_current().native.warlock_state.is_empty());
    }

    #[test]
    fn lost_caps_and_termination_retire_snapshots_without_revival() {
        for remaining in [WARLOCK, ZONES, 0] {
            let mut wire = Wire::new();
            feed(&mut wire, BOTH, zone(true, &[(2, 82)]));
            feed(&mut wire, BOTH, owner(9, &[3]));
            let before = wire.publish_current();
            let mut resets = 0;
            wire.retain_native(remaining, |zone| {
                assert!(zone.is_none());
                resets += 1;
            });
            wire.retain_native(BOTH, |_| panic!());
            let reduced = wire.publish_current();
            assert!(!Arc::ptr_eq(&before, &reduced));
            assert_eq!(reduced.native.terror_zone.is_some(), remaining == ZONES);
            assert_eq!(
                !reduced.native.warlock_state.is_empty(),
                remaining == WARLOCK
            );
            wire.observe_native(
                &WorldEvent::Motion(ServerMotion::Terminated),
                &[],
                BOTH,
                &MonsterRegistry::new(None),
                |zone| {
                    assert!(zone.is_none());
                    resets += 1;
                },
            );
            assert_eq!(resets, 1);
            assert!(feed(&mut wire, BOTH, zone(true, &[(2, 82)])).is_empty());
            feed(&mut wire, BOTH, owner(9, &[3]));
            assert_eq!(wire.publish_current().native, NativeView::default());
        }
    }

    #[test]
    fn exit_and_publication_without_another_frame_clear_cached_owners() {
        let world = ClientWorld::new("Sage");
        let mut wire = Wire::new();
        feed(&mut wire, WARLOCK, owner(9, &[3]));
        assert!(!wire.publish_current().native.warlock_state.is_empty());
        assert!(wire.publish().native.warlock_state.is_empty());
        feed(&mut wire, WARLOCK, owner(9, &[3]));
        wire.on_message(
            &ServerMessage::GameExitSuccessful(s2c::GameExitSuccessful {}),
            &Facts {
                world: &world,
                now_ms: 0,
            },
        );
        assert!(wire.publish_current().native.warlock_state.is_empty());
        feed(&mut wire, WARLOCK, owner(9, &[3]));
        assert!(wire.publish_current().native.warlock_state.is_empty());
    }

    fn hireling_speeds_frame(id: u32, attack_speed: u8, cast_speed: u8) -> Vec<u8> {
        Event::HirelingSpeeds {
            unit_id: id,
            attack_speed,
            cast_speed,
        }
        .encode()
        .unwrap()
    }

    fn receive_hireling_speeds(wire: &mut Wire, monsters: &MonsterRegistry, bits: u32, raw: &[u8]) -> Vec<crate::wire::Effect> {
        wire.observe_native(
            &WorldEvent::Other(HIRELING_SPEEDS),
            raw,
            checked_caps(bits),
            monsters,
            |_| panic!("unexpected zone update"),
        )
    }

    #[test]
    fn hireling_speeds_requires_capability_and_valid_complete_frame() {
        assert_eq!((HIRELING_SPEEDS, CAP_HIRELING_SPEEDS), (0xe7, 128));
        assert_ne!(ALL_CAPABILITIES & CAP_HIRELING_SPEEDS, 0);
        assert_eq!(STASH_CAPABILITIES, ALL_CAPABILITIES | d2_gs::d2r::CAP_SHARED_STASH);
        let mut monsters = MonsterRegistry::new(None);
        monsters.apply(&assigned_monster(7));
        let raw = hireling_speeds_frame(7, 142, 127);
        assert_eq!(raw.len(), 7);
        for caps in [
            0,
            CAP_HIRELING_SPEEDS,
            BOTH,
            ALL_CAPABILITIES & !CAP_HIRELING_SPEEDS,
            ALL_CAPABILITIES | 0x8000_0000,
        ] {
            let mut wire = Wire::new();
            let effects = receive_hireling_speeds(&mut wire, &monsters, caps, &raw);
            assert!(effects.is_empty());
            assert!(wire.publish_current().native.hireling_speeds.is_empty());
            assert_eq!(wire.refused, 1);
        }
        for valid_caps in [
            REQUIRED_CAPABILITIES | CAP_HIRELING_SPEEDS,
            ALL_CAPABILITIES,
            STASH_CAPABILITIES,
        ] {
            let mut wire = Wire::new();
            let effects = receive_hireling_speeds(&mut wire, &monsters, valid_caps, &raw);
            assert_eq!(effects.len(), 1);
            let before = wire.publish_current();
            assert_eq!(
                before.native.hireling_speeds[&7],
                HirelingSpeeds {
                    attack_speed: 142,
                    cast_speed: 127,
                    spawn: 1,
                }
            );
            // Truncated, trailing bytes, wrong event payload, or wrong opcode tag are all refused.
            receive_hireling_speeds(&mut wire, &monsters, valid_caps, &raw[..6]);
            receive_hireling_speeds(&mut wire, &monsters, valid_caps, &[raw.as_slice(), &[0]].concat());
            receive_hireling_speeds(&mut wire, &monsters, valid_caps, &status(7, 88, 0));
            wire.observe_native(
                &WorldEvent::Other(MONSTER_STATUS),
                &raw,
                valid_caps,
                &monsters,
                |_| panic!(),
            );
            assert_eq!(wire.refused, 4);
            assert!(Arc::ptr_eq(&before, &wire.publish_current()));
        }
    }

    #[test]
    fn hireling_speeds_updates_dedupes_and_retires_on_despawn_unload_or_exit() {
        let mut wire = Wire::new();
        let mut monsters = MonsterRegistry::new(None);
        let caps = ALL_CAPABILITIES;
        let id = 42;
        let initial_frame = hireling_speeds_frame(id, 100, 0);
        // Unseen unit is ignored and not queued for a future assignment.
        assert!(receive_hireling_speeds(&mut wire, &monsters, caps, &initial_frame).is_empty());
        assert!(wire.native.hireling_speeds.is_empty());

        let assign = assigned_monster(id);
        monsters.apply(&assign);
        let spawn1 = monsters.get(ServerUnitId(id)).unwrap().spawn;
        assert_eq!(receive_hireling_speeds(&mut wire, &monsters, caps, &initial_frame).len(), 1);
        let view1 = wire.publish_current();
        assert_eq!(
            view1.native.hireling_speeds[&id],
            HirelingSpeeds { attack_speed: 100, cast_speed: 0, spawn: spawn1 }
        );
        // Identical repeat keeps cached view and emits no effect.
        assert!(receive_hireling_speeds(&mut wire, &monsters, caps, &initial_frame).is_empty());
        assert!(Arc::ptr_eq(&view1, &wire.publish_current()));

        // Gear swap updates speeds and bumps the view.
        let swapped = hireling_speeds_frame(id, 142, 127);
        assert_eq!(receive_hireling_speeds(&mut wire, &monsters, caps, &swapped).len(), 1);
        let view2 = wire.publish_current();
        assert!(!Arc::ptr_eq(&view1, &view2));
        assert_eq!(
            view2.native.hireling_speeds[&id],
            HirelingSpeeds { attack_speed: 142, cast_speed: 127, spawn: spawn1 }
        );

        // Fresh 0xAC without removal clears the prior spawn's speeds.
        monsters.apply(&assign);
        let spawn2 = monsters.get(ServerUnitId(id)).unwrap().spawn;
        assert_ne!(spawn1, spawn2);
        wire.observe_native(&WorldEvent::Monster(assign), &[], caps, &monsters, |_| panic!());
        assert!(wire.publish_current().native.hireling_speeds.is_empty());

        // Populate spawn2, then unload (0x05) clears and blocks until ActLoaded (0x03).
        assert_eq!(receive_hireling_speeds(&mut wire, &monsters, caps, &swapped).len(), 1);
        assert_eq!(wire.native.hireling_speeds[&id].spawn, spawn2);
        let unload_fx = wire.observe_native(&WorldEvent::UnloadComplete, &[], caps, &monsters, |_| panic!());
        assert_eq!(unload_fx, vec![crate::wire::Effect::ClearHirelingSpeeds]);
        assert!(wire.publish_current().native.hireling_speeds.is_empty());
        assert!(receive_hireling_speeds(&mut wire, &monsters, caps, &swapped).is_empty());

        // Next act allows new hireling speeds again; 0x0A removes them cleanly.
        let act = WorldEvent::ActLoaded { act: 2, area: 40, seed: 9 };
        wire.observe_native(&act, &[], caps, &monsters, |_| panic!());
        assert_eq!(receive_hireling_speeds(&mut wire, &monsters, caps, &swapped).len(), 1);
        let removed = WorldEvent::Monster(MonsterPacket::Removed {
            unit: d2_gs::monsters::UnitRef {
                unit_type: npc_services::UNIT_MONSTER,
                id: ServerUnitId(id),
            },
        });
        wire.observe_native(&removed, &[], caps, &monsters, |_| panic!());
        assert!(wire.publish_current().native.hireling_speeds.is_empty());

        // Capability loss clears speeds and emits ClearHirelingSpeeds.
        assert_eq!(receive_hireling_speeds(&mut wire, &monsters, caps, &swapped).len(), 1);
        assert!(wire.retain_native(ALL_CAPABILITIES & !CAP_HIRELING_SPEEDS, |_| panic!()));
        assert!(wire.publish_current().native.hireling_speeds.is_empty());

        // Termination clears speeds and blocks revival.
        assert_eq!(receive_hireling_speeds(&mut wire, &monsters, caps, &swapped).len(), 1);
        let term_fx = wire.observe_native(&WorldEvent::Motion(ServerMotion::Terminated), &[], caps, &monsters, |_| panic!());
        assert_eq!(term_fx, vec![crate::wire::Effect::ClearHirelingSpeeds]);
        assert!(wire.publish_current().native.hireling_speeds.is_empty());
        assert!(receive_hireling_speeds(&mut wire, &monsters, caps, &swapped).is_empty());
    }

    #[test]
    fn hireling_speeds_merges_with_state_buffs_without_double_counting_and_keeps_classic_untouched() {
        use crate::monster_view::{ActorKey, ActorSync, native_hireling_speeds};
        use crate::monsters::{HirelingAnimRates, HirelingBaseSpeeds, compute_hireling_anim_rates};
        use crate::resistance_feed::ResistanceFeed;
        use d2_gs::d2gs::decode_world_typed;
        use d2_gs::unit_states::{StateMessage, StateStat};

        const SPEED_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                 attackrate\t68\t1\t10\t\t0\t\t\t\t\t\t\n";
        let state_bytes = |world: &ClientWorld, msg: StateMessage| -> Vec<u8> {
            msg.to_server_message(|s| world.resistance.send_width(s))
                .unwrap()
                .encode()
        };
        let hire_assign = |id: u32, class_id: u16| -> Vec<u8> {
            ServerMessage::AssignNpc(s2c::AssignNpc {
                unit_id: id,
                class_id,
                x: 5000,
                y: 5100,
                life: 128,
                bits: vec![1],
            })
            .encode()
        };

        // 1) Classic 1.14d session: never negotiates CAP_HIRELING_SPEEDS, ignores 0xE7,
        // and temporary buffs alone never create native hireling_anim_rates.
        {
            assert!(!crate::ruleset::d2r());
            assert_eq!(crate::ruleset::negotiated_caps(), 0);
            let mut world = ClientWorld::new("Classic");
            world.resistance = ResistanceFeed::parse(SPEED_ISC).unwrap();
            let mut wire = Wire::new();
            let mut actors = ActorSync::new();

            let assign_raw = hire_assign(15, 338);
            let (ev, _) = decode_world_typed(&assign_raw).unwrap().unwrap();
            world.apply(&ev);
            wire.session_step(&mut world, &ev, &assign_raw, 10);
            let rev_after_assign = world.monsters.revision();

            let fanat_raw = state_bytes(
                &world,
                StateMessage::Set {
                    unit_type: npc_services::UNIT_MONSTER,
                    unit_id: 15,
                    state: 49,
                    stats: vec![StateStat { stat: 68, param: 0, value: 30 }],
                },
            );
            let (ev, _) = decode_world_typed(&fanat_raw).unwrap().unwrap();
            world.apply(&ev);
            wire.session_step(&mut world, &ev, &fanat_raw, 20);

            let speeds_raw = hireling_speeds_frame(15, 142, 0);
            wire.session_step(&mut world, &WorldEvent::Other(HIRELING_SPEEDS), &speeds_raw, 30);

            let unit = world.monsters.get(ServerUnitId(15)).unwrap();
            assert_eq!(unit.hireling_base_speeds, None);
            assert_eq!(unit.hireling_anim_rates, None);
            assert!(!unit.had_hireling_anim_rates);
            assert_eq!(world.monsters.revision(), rev_after_assign);
            assert!(wire.publish_current().native.hireling_speeds.is_empty());

            actors.sync(&world.monsters, 30);
            let key = ActorKey { id: ServerUnitId(15), spawn: unit.spawn };
            let actor = actors.get(key).unwrap();
            assert_eq!(actor.hireling_anim_rates, None);
            assert!(!actor.had_hireling_anim_rates);
            assert_eq!(native_hireling_speeds(key, &wire.publish_current(), 0), None);
        }

        // 2) Native D2R session with CAP_HIRELING_SPEEDS: base+gear combines cleanly with active
        // buffs/debuffs without double-counting across state refreshes, gear swaps, despawn, and exit.
        {
            let mut world = ClientWorld::new("Native");
            world.resistance = ResistanceFeed::parse(SPEED_ISC).unwrap();
            let mut wire = Wire::new();
            let mut actors = ActorSync::new();
            let caps = STASH_CAPABILITIES;

            let step_wire = |world: &mut ClientWorld, wire: &mut Wire, raw: &[u8], ms: u64| {
                let (ev, len) = if raw.first() == Some(&HIRELING_SPEEDS) {
                    (WorldEvent::Other(HIRELING_SPEEDS), d2_gs::d2r::frame_len(raw).unwrap().unwrap())
                } else {
                    decode_world_typed(raw).unwrap().unwrap()
                };
                assert_eq!(len, raw.len());
                world.apply(&ev);
                wire.session_step_native(world, &ev, raw, ms, caps);
            };

            step_wire(&mut world, &mut wire, &hire_assign(21, 338), 100); // Act II Guard
            let spawn1 = world.monsters.get(ServerUnitId(21)).unwrap().spawn;
            let key1 = ActorKey { id: ServerUnitId(21), spawn: spawn1 };

            // Buff arrives BEFORE 0xE7: tracked in state deltas, rates remain None until 0xE7 arrives.
            let fanat30 = state_bytes(
                &world,
                StateMessage::Set {
                    unit_type: npc_services::UNIT_MONSTER,
                    unit_id: 21,
                    state: 49,
                    stats: vec![StateStat { stat: 68, param: 0, value: 30 }],
                },
            );
            step_wire(&mut world, &mut wire, &fanat30, 110);
            assert_eq!(world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates, None);

            // Initial Event::HirelingSpeeds for Act II Guard: attack_speed 142 (110 + dim(45)=32), cast_speed 0 (-> 100 default).
            // Combined with already-active Fanaticism (+30): attack = 142 + 30 = 172, cast = 100.
            step_wire(&mut world, &mut wire, &hireling_speeds_frame(21, 142, 0), 120);
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 172, cast_rate_pct: 100 })
            );
            assert_eq!(
                native_hireling_speeds(key1, &wire.publish_current(), caps),
                Some(HirelingSpeeds { attack_speed: 142, cast_speed: 0, spawn: spawn1 })
            );
            assert_eq!(
                native_hireling_speeds(key1, &wire.publish_current(), ALL_CAPABILITIES & !CAP_HIRELING_SPEEDS),
                None
            );

            // Refreshing the same Fanaticism state (+30 again, then +35) replaces instead of double-counting.
            step_wire(&mut world, &mut wire, &fanat30, 130);
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 172, cast_rate_pct: 100 })
            );
            let fanat35 = state_bytes(
                &world,
                StateMessage::Set {
                    unit_type: npc_services::UNIT_MONSTER,
                    unit_id: 21,
                    state: 49,
                    stats: vec![StateStat { stat: 68, param: 0, value: 35 }],
                },
            );
            step_wire(&mut world, &mut wire, &fanat35, 140);
            // 142 + 35 = 177 -> clamped to 175.
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 175, cast_rate_pct: 100 })
            );

            // Cold chill debuff (-50 stat 68 in state 11) combines with Fanaticism (+35) and base+gear (142).
            let cold50 = state_bytes(
                &world,
                StateMessage::Set {
                    unit_type: npc_services::UNIT_MONSTER,
                    unit_id: 21,
                    state: 11,
                    stats: vec![StateStat { stat: 68, param: 0, value: -50 }],
                },
            );
            step_wire(&mut world, &mut wire, &cold50, 150);
            // 142 + 35 - 50 = 127.
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 127, cast_rate_pct: 100 })
            );

            // Gear swap while buffs & debuffs remain active: base+gear replaces cleanly, states stay intact.
            step_wire(&mut world, &mut wire, &hireling_speeds_frame(21, 117, 0), 160);
            // attack: 117 + 35 - 50 = 102; cast: 0 -> 100.
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 102, cast_rate_pct: 100 })
            );

            // Removing Cold (0xA9 state 11) drops only the cold penalty.
            let cold_off = state_bytes(
                &world,
                StateMessage::Off { unit_type: npc_services::UNIT_MONSTER, unit_id: 21, state: 11 },
            );
            step_wire(&mut world, &mut wire, &cold_off, 170);
            // attack: 117 + 35 = 152.
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 152, cast_rate_pct: 100 })
            );

            // Full 0xAA snapshot with empty states clears Fanaticism cleanly.
            let all_empty = state_bytes(
                &world,
                StateMessage::All { unit_type: npc_services::UNIT_MONSTER, unit_id: 21, states: vec![] },
            );
            step_wire(&mut world, &mut wire, &all_empty, 180);
            // attack: 117.
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 117, cast_rate_pct: 100 })
            );

            actors.sync(&world.monsters, 180);
            let actor = actors.get(key1).unwrap();
            assert_eq!(
                actor.hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 117, cast_rate_pct: 100 })
            );

            // Despawn (0x0A) and respawn (0xAC) under reused GUID starts fresh without old speeds or buffs.
            let remove_raw = ServerMessage::RemoveUnit(s2c::RemoveUnit {
                unit_type: npc_services::UNIT_MONSTER,
                unit_id: 21,
            })
            .encode();
            step_wire(&mut world, &mut wire, &remove_raw, 190);
            assert!(wire.publish_current().native.hireling_speeds.is_empty());
            step_wire(&mut world, &mut wire, &hire_assign(21, 359), 200); // Act III Iron Wolf
            let spawn2 = world.monsters.get(ServerUnitId(21)).unwrap().spawn;
            assert_ne!(spawn1, spawn2);
            assert_eq!(world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates, None);
            assert_eq!(native_hireling_speeds(ActorKey { id: ServerUnitId(21), spawn: spawn2 }, &wire.publish_current(), caps), None);

            // Apply Iron Wolf speeds (non-zero cast_speed 150) on spawn2, then game exit (0x06) clears both NativeView and MonsterUnit.
            step_wire(&mut world, &mut wire, &hireling_speeds_frame(21, 100, 150), 210);
            assert_eq!(
                world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates,
                Some(HirelingAnimRates { attack_rate_pct: 100, cast_rate_pct: 150 })
            );
            let exit_raw = ServerMessage::GameExitSuccessful(s2c::GameExitSuccessful {}).encode();
            step_wire(&mut world, &mut wire, &exit_raw, 220);
            assert!(wire.publish_current().native.hireling_speeds.is_empty());
            assert_eq!(world.monsters.get(ServerUnitId(21)).unwrap().hireling_anim_rates, None);
        }

        // 3) Clamping, high unclamped attack_speed + debuff, zero cast_speed default, and extreme bounds never panic or overflow.
        assert_eq!(
            compute_hireling_anim_rates(HirelingBaseSpeeds { attack_speed: 210, cast_speed: 0 }, 0),
            HirelingAnimRates { attack_rate_pct: 175, cast_rate_pct: 100 }
        );
        assert_eq!(
            compute_hireling_anim_rates(HirelingBaseSpeeds { attack_speed: 210, cast_speed: 0 }, -50),
            HirelingAnimRates { attack_rate_pct: 160, cast_rate_pct: 100 }
        );
        assert_eq!(
            compute_hireling_anim_rates(HirelingBaseSpeeds { attack_speed: 70, cast_speed: 161 }, 0),
            HirelingAnimRates { attack_rate_pct: 70, cast_rate_pct: 161 }
        );
        assert_eq!(
            compute_hireling_anim_rates(HirelingBaseSpeeds { attack_speed: 0, cast_speed: 10 }, i32::MIN),
            HirelingAnimRates { attack_rate_pct: 15, cast_rate_pct: 15 }
        );
        assert_eq!(
            compute_hireling_anim_rates(HirelingBaseSpeeds { attack_speed: u8::MAX, cast_speed: u8::MAX }, i32::MAX),
            HirelingAnimRates { attack_rate_pct: 175, cast_rate_pct: 175 }
        );
    }

    #[test]
    fn difficulty_scaling_0xe8_requires_cap_tracks_auto_and_custom_and_clears_on_drop() {
        use d2_gs::d2r::{decode_difficulty_scaling_request, encode_difficulty_scaling_request};

        assert_eq!((DIFFICULTY_SCALING, CAP_DIFFICULTY_SCALING), (0xE8, 1 << 8));
        assert_eq!(event_capability(DIFFICULTY_SCALING), Some(CAP_DIFFICULTY_SCALING));
        assert_ne!(ALL_CAPABILITIES & CAP_DIFFICULTY_SCALING, 0);
        assert_ne!(STASH_CAPABILITIES & CAP_DIFFICULTY_SCALING, 0);

        // Verify C2S request encoding for Auto and Custom(1..=8) + invalid rejection.
        let auto_req = encode_difficulty_scaling_request(None).unwrap();
        assert_eq!(auto_req, [0xE8, 0, 0]);
        assert_eq!(decode_difficulty_scaling_request(&auto_req).unwrap(), None);
        for n in 1u8..=8 {
            let req = encode_difficulty_scaling_request(Some(n)).unwrap();
            assert_eq!(req, [0xE8, n, 0]);
            assert_eq!(decode_difficulty_scaling_request(&req).unwrap(), Some(n));
        }
        assert!(encode_difficulty_scaling_request(Some(0)).is_err());
        assert!(encode_difficulty_scaling_request(Some(9)).is_err());

        let world = ClientWorld::new("Wren");
        let custom5 = Event::DifficultyScaling { custom: Some(5), effective_players: 5 }.encode().unwrap();
        let auto2 = Event::DifficultyScaling { custom: None, effective_players: 2 }.encode().unwrap();

        // Refused without CAP_DIFFICULTY_SCALING.
        for caps in [0, REQUIRED_CAPABILITIES, ALL_CAPABILITIES & !CAP_DIFFICULTY_SCALING] {
            let mut wire = Wire::new();
            let effects = wire.observe_native(
                &WorldEvent::Other(DIFFICULTY_SCALING),
                &custom5,
                caps,
                &world.monsters,
                |_| {},
            );
            assert!(effects.is_empty());
            assert_eq!(wire.refused, 1);
            assert_eq!(wire.publish_current().native.difficulty_scaling, None);
        }

        // Accepted with CAP_DIFFICULTY_SCALING; deduplicates identical frames and clears when cap drops.
        let mut wire = Wire::new();
        let caps = ALL_CAPABILITIES;
        let rev0 = wire.publish_current().revision;
        wire.observe_native(&WorldEvent::Other(DIFFICULTY_SCALING), &custom5, caps, &world.monsters, |_| {});
        let view1 = wire.publish_current();
        assert_eq!(
            view1.native.difficulty_scaling,
            Some(DifficultyScalingState { custom: Some(5), effective_players: 5 })
        );
        assert!(view1.revision > rev0);

        // Identical frame does not bump revision.
        wire.observe_native(&WorldEvent::Other(DIFFICULTY_SCALING), &custom5, caps, &world.monsters, |_| {});
        assert_eq!(wire.publish_current().revision, view1.revision);

        // Transition to Auto with 2 effective players.
        wire.observe_native(&WorldEvent::Other(DIFFICULTY_SCALING), &auto2, caps, &world.monsters, |_| {});
        let view2 = wire.publish_current();
        assert_eq!(
            view2.native.difficulty_scaling,
            Some(DifficultyScalingState { custom: None, effective_players: 2 })
        );
        assert!(view2.revision > view1.revision);

        // Dropping capabilities clears the state.
        wire.retain_native(0, |_| {});
        assert_eq!(wire.publish_current().native.difficulty_scaling, None);
    }

    #[test]
    fn mod_message_requires_capability_and_clears_on_termination() {
        let raw = Event::ModMessage {
            channel_id: 7,
            payload: b"ping".to_vec(),
        }
        .encode()
        .unwrap();
        let monsters = MonsterRegistry::new(None);

        // Unnegotiated or invalid capability masks reject 0xEC cleanly.
        for caps in [
            0,
            CAP_MOD_PROTOCOL,
            ALL_CAPABILITIES & !CAP_MOD_PROTOCOL,
            ALL_CAPABILITIES | 0x8000_0000,
        ] {
            let mut wire = Wire::new();
            wire.observe_native(
                &WorldEvent::Other(MOD_MESSAGE),
                &raw,
                checked_caps(caps),
                &monsters,
                |_| panic!("unexpected zone update"),
            );
            assert!(wire.take_mod_messages().is_empty());
            assert_eq!(wire.refused, 1);
        }

        // Valid negotiated capability decodes and queues 0xEC for the session loop.
        let mut wire = Wire::new();
        let caps = checked_caps(REQUIRED_CAPABILITIES | CAP_MOD_PROTOCOL);
        wire.observe_native(
            &WorldEvent::Other(MOD_MESSAGE),
            &raw,
            caps,
            &monsters,
            |_| panic!("unexpected zone update"),
        );
        assert_eq!(wire.refused, 0);
        assert_eq!(wire.take_mod_messages(), vec![(7, b"ping".to_vec())]);
        assert!(wire.take_mod_messages().is_empty());

        // Session termination discards any unconsumed queued mod messages.
        wire.observe_native(
            &WorldEvent::Other(MOD_MESSAGE),
            &raw,
            caps,
            &monsters,
            |_| panic!("unexpected zone update"),
        );
        wire.observe_native(
            &WorldEvent::Motion(ServerMotion::Terminated),
            &[],
            caps,
            &monsters,
            |_| panic!("unexpected zone update"),
        );
        assert!(wire.take_mod_messages().is_empty());
    }
}
