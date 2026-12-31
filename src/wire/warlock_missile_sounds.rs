//! Native Chaos sigil hits belong to the recipient's confirmed target state.
//! The shared curse overlay does not identify a sigil. A missile reveal, end of
//! travel or disappearance from view is not a confirmed Miasma Chains death.

use std::collections::BTreeMap;

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{MonsterPacket, ServerUnitId};
use d2_gs::movement::ServerMotion;
use d2_gs::party_roster::RosterPacket;
use d2_gs::unit_states::StateMessage;

use super::state_cues::{StateRows, sounds_enabled};
use super::unit_overlay_visual::OverlayRecipient;
use crate::play::movement::{LifeState, MovementLane, others::OtherLife};
use crate::world::ClientWorld;

type Unit = (u8, u32);
const SIGILS: [(u16, &str); 3] = [(192, "sigillethargy"), (193, "sigilrancor"), (194, "sigildeath")];

fn cue(rows: &StateRows, state: u16) -> Option<&str> {
    let (_, expected) = SIGILS.iter().find(|(id, _)| *id == state)?;
    let row = rows.row(state)?;
    if !row.name.eq_ignore_ascii_case(expected) || row.overlay.cast.as_deref() != Some("curse_hit") {
        return None;
    }
    row.on.as_deref()
}

fn recipient((kind, id): Unit, world: &ClientWorld, movement: &MovementLane) -> Option<(OverlayRecipient, Option<Position>)> {
    match kind {
        0 if world.player_id == Some(id) => {
            let assignment = world.hud.skill_owner.filter(|a| a.unit_id() == id && movement.life == LifeState::Alive)?;
            Some((OverlayRecipient::Local { id, assignment }, world.position))
        }
        0 => {
            let peer = movement.players.units.get(&id)?;
            (peer.corpse_of.is_none() && peer.life == OtherLife::Alive && peer.generation != 0)
                .then_some((OverlayRecipient::OtherPlayer { id, generation: peer.generation }, Some(peer.confirmed)))
        }
        1 => {
            let monster = world.monsters.get(ServerUnitId(id))?;
            monster.alive().then_some((OverlayRecipient::Monster { id, spawn: monster.spawn }, Some(monster.position)))
        }
        _ => None,
    }
}

#[derive(Debug)]
struct Hit {
    name: &'static str,
    emitter: Position,
    listener: Position,
}

#[derive(Default, PartialEq, Eq)]
enum Scope {
    #[default]
    Joining,
    Live,
    Closed,
}

/// Owned by one Wire. A strict delta can produce at most one hit per frame.
#[derive(Default)]
pub struct SigilHits {
    active: BTreeMap<Unit, (OverlayRecipient, u8)>,
    pending: Option<Hit>,
    queued_before: usize,
    scope: Scope,
    removed_local: Option<u32>,
}

impl SigilHits {
    /// Called once per ordered Play frame, before the state receiver runs.
    pub(super) fn begin(&mut self, event: &WorldEvent, world: &ClientWorld, movement: &MovementLane, queued: usize) {
        self.pending = None;
        self.queued_before = queued;
        if !crate::ruleset::d2r() {
            return;
        }
        self.lifecycle(event, world, movement, crate::world_feed::warlock::enabled());
    }

    fn lifecycle(&mut self, event: &WorldEvent, world: &ClientWorld, movement: &MovementLane, enabled: bool) {
        match event {
            WorldEvent::ActLoaded { .. } => {
                // A local baseline can precede the first act load.
                if self.scope != Scope::Joining {
                    self.active.clear();
                }
                self.scope = Scope::Live;
            }
            WorldEvent::UnloadComplete | WorldEvent::Motion(ServerMotion::Terminated) => self.scope = Scope::Closed,
            WorldEvent::Monster(MonsterPacket::Removed { unit })
                if unit.unit_type == 0 && world.player_id == Some(unit.id.0) => self.removed_local = Some(unit.id.0),
            WorldEvent::Roster(RosterPacket::Left { player }) if world.player_id == Some(*player) => {
                self.removed_local = Some(*player);
            }
            WorldEvent::PlayerAssigned { id, name, .. } if world.player_id == Some(*id) => {
                let name = name.split(|&b| b == 0).next().unwrap_or_default();
                self.removed_local = (!name.eq_ignore_ascii_case(world.character().as_bytes())).then_some(*id);
            }
            _ => {}
        }
        if !enabled || !self.open(world) {
            self.active.clear();
        } else if !self.active.is_empty() {
            self.active.retain(|&unit, (owner, _)| recipient(unit, world, movement).is_some_and(|(live, _)| live == *owner));
        }
    }

    fn open(&self, world: &ClientWorld) -> bool {
        self.scope != Scope::Closed && world.player_id.is_some_and(|id| {
            self.removed_local != Some(id) && world.hud.skill_owner.is_some_and(|owner| owner.unit_id() == id)
        })
    }

    /// Use the same exact-length decode as the visual receiver. The native
    /// positional route replaces only this frame's three legacy centered cues.
    pub(super) fn observe(
        &mut self, strict: Option<&StateMessage>, world: &ClientWorld, movement: &MovementLane, centered: &mut Vec<String>,
    ) {
        if crate::ruleset::d2r() {
            self.reduce(strict, world, movement, centered, crate::world_feed::warlock::enabled(), sounds_enabled());
        }
    }

    fn reduce(
        &mut self, strict: Option<&StateMessage>, world: &ClientWorld, movement: &MovementLane, centered: &mut Vec<String>,
        enabled: bool, audible: bool,
    ) {
        let Some(rows) = StateRows::installed() else { return };
        if centered.len() > self.queued_before {
            let mut index = 0;
            centered.retain(|name| {
                index += 1;
                index <= self.queued_before || !SIGILS.iter().any(|&(s, _)| cue(rows, s) == Some(name.as_str()))
            });
        }
        let Some(message) = strict.filter(|_| enabled && self.open(world)) else { return };
        let unit = message.unit();
        let mask = |state: u16| match state {
            192..=194 => 1u8 << (state - 192),
            _ => 0,
        };
        let Some((owner, emitter)) = recipient(unit, world, movement) else { return };
        let before = self.active.get(&unit).filter(|(who, _)| *who == owner).map_or(0, |p| p.1);
        let after = match message {
            StateMessage::All { states, .. } => states.iter().fold(0, |bits, (s, _)| bits | mask(*s)),
            StateMessage::Off { state, .. } => before & !mask(*state),
            StateMessage::On { state, .. } | StateMessage::Set { state, .. } => {
                let bit = mask(*state);
                if bit == 0 || before & bit != 0 {
                    return;
                }
                if audible && self.scope == Scope::Live && let Some((emitter, listener)) = emitter.zip(world.position)
                    && let Some(name) = cue(rows, *state)
                {
                    self.pending = Some(Hit { name, emitter, listener });
                }
                before | bit
            }
        };
        if after == 0 {
            self.active.remove(&unit);
        } else {
            self.active.insert(unit, (owner, after));
        }
    }

    /// Drain alongside take_sounds, before the next network frame.
    pub fn drain(&mut self, sounds: &mut crate::item_sounds::ItemSounds) {
        if let Some(hit) = self.pending.take() {
            let point = |p: Position| [f32::from(p.x), f32::from(p.y)];
            sounds.play_at(hit.name, point(hit.emitter), point(hit.listener));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::item_sounds::ItemSounds;
    use crate::wire::{Facts, state_cues::StateCues};
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, UnitRef, mode};
    use d2_gs::skill_casts::CastPacket;
    use d2_gs::unit_states::StateMessage::{All, Off, On, Set};

    fn player(id: u32, name: &str, x: u16) -> WorldEvent {
        WorldEvent::PlayerAssigned { id, class: 1, name: name.as_bytes().to_vec(), position: Position { x, y: 30 } }
    }

    fn monster(x: u16) -> WorldEvent {
        WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(2), class: MonsterClassId(2), position: Position { x, y: 40 },
            life: Life128(128), bits: vec![mode::NEUTRAL],
        }))
    }

    fn on(state: u16) -> StateMessage {
        On { unit_type: 1, unit_id: 2, state }
    }

    fn baseline(ids: &[u16]) -> StateMessage {
        All { unit_type: 1, unit_id: 2, states: ids.iter().map(|&id| (id, None)).collect() }
    }

    struct Session {
        world: ClientWorld,
        movement: MovementLane,
        legacy: StateCues,
        hits: SigilHits,
        audible: bool,
        enabled: bool,
    }

    impl Session {
        fn new() -> Self {
            d2r_assets::gamefiles::require();
            let mut session = Self {
                world: ClientWorld::new("Owner"),
                movement: MovementLane::new(None, false, false),
                legacy: StateCues::default(),
                hits: SigilHits::default(),
                audible: true, enabled: true,
            };
            session.frame(WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
            session.frame(player(1, "Owner", 10));
            session.frame(player(2, "Peer", 20));
            session.frame(monster(25));
            session
        }

        fn frame(&mut self, event: WorldEvent) -> Option<Hit> {
            self.world.apply(&event);
            self.movement.observe(&event, self.world.position, self.world.player_id, 0);
            self.hits.pending = None;
            self.hits.queued_before = self.legacy.sounds.len();
            self.hits.lifecycle(&event, &self.world, &self.movement, self.enabled);
            if let WorldEvent::UnitState(bytes) = event {
                let (_, _, _, strict) = self.legacy.on_frame_with_corpse(
                    &bytes, &Facts { world: &self.world, now_ms: 0 },
                    |id| self.movement.players.units.contains_key(&id), StateRows::installed(), self.audible,
                );
                self.hits.reduce(strict.as_ref(), &self.world, &self.movement, &mut self.legacy.sounds, self.enabled, self.audible);
            }
            self.hits.pending.take()
        }

        fn state(&mut self, message: StateMessage) -> Option<Hit> {
            let frame = message.to_server_message(|_| None).unwrap().encode();
            self.frame(WorldEvent::UnitState(frame))
        }
    }

    #[test]
    fn chaos_hits_strict_edges_replace_only_the_new_centered_cue() {
        let mut s = Session::new();
        let rows = StateRows::installed().unwrap();
        let first = cue(rows, 192).unwrap();
        s.legacy.sounds.push(first.into());
        assert!(s.state(baseline(&[192, 193, 199])).is_none());
        assert_eq!(s.legacy.sounds, [first, rows.row(199).unwrap().on.as_deref().unwrap()]);
        s.legacy.sounds.clear();
        assert!(s.state(on(192)).is_none());
        assert!(s.state(baseline(&[193])).is_none());
        let hit = s.state(Set { unit_type: 1, unit_id: 2, state: 192, stats: vec![] }).unwrap();
        assert_eq!(hit.name, first);
        assert_eq!(hit.emitter, Position { x: 25, y: 40 });
        assert_eq!(hit.listener, Position { x: 10, y: 30 });
        s.hits.pending = Some(hit);
        let mut sounds = ItemSounds::silent("test");
        s.hits.drain(&mut sounds);
        s.hits.drain(&mut sounds);
        assert_eq!(sounds.resolved_sounds(), [first]);
        assert!(s.state(on(192)).is_none());
        assert!(s.state(on(193)).is_none());
        for (state, _) in SIGILS {
            assert!(s.state(Off { unit_type: 1, unit_id: 2, state }).is_none());
            assert_eq!(s.state(on(state)).unwrap().name, cue(rows, state).unwrap());
            assert!(s.state(Set { unit_type: 1, unit_id: 2, state, stats: vec![] }).is_none());
        }
        assert!(s.legacy.sounds.is_empty());
    }

    #[test]
    fn chaos_hits_follow_typed_targets_and_generation_changes() {
        let mut s = Session::new();
        let peer = || On { unit_type: 0, unit_id: 2, state: 192 };
        assert_eq!(s.state(on(192)).unwrap().emitter.x, 25);
        assert_eq!(s.state(peer()).unwrap().emitter.x, 20);
        assert_eq!(s.state(On { unit_type: 0, unit_id: 1, state: 192 }).unwrap().emitter.x, 10);
        s.frame(player(1, "Owner", 11));
        assert!(s.state(On { unit_type: 0, unit_id: 1, state: 192 }).is_none());
        s.frame(player(2, "New", 31));
        assert_eq!(s.state(peer()).unwrap().emitter.x, 31);
        assert!(s.state(on(192)).is_none());
        s.frame(WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: 1, id: ServerUnitId(2) } }));
        assert!(s.state(on(192)).is_none());
        s.frame(monster(37));
        assert_eq!(s.state(on(192)).unwrap().emitter.x, 37);
        s.frame(WorldEvent::Roster(RosterPacket::Left { player: 2 }));
        assert!(s.state(peer()).is_none());
        s.frame(player(3, "Owner", 41));
        assert!(s.state(On { unit_type: 0, unit_id: 3, state: 193 }).is_none());
        s.frame(WorldEvent::Roster(RosterPacket::Left { player: 1 }));
        assert!(s.state(on(193)).is_none());
        assert!(s.hits.active.is_empty());
        assert!(s.legacy.sounds.is_empty());
    }

    #[test]
    fn chaos_hits_reject_trailing_bytes_mute_refresh_and_unscoped_events() {
        let mut s = Session::new();
        let mut malformed = on(192).to_server_message(|_| None).unwrap().encode();
        malformed.push(0);
        assert!(s.frame(WorldEvent::UnitState(malformed)).is_none());
        assert!(s.state(on(192)).is_some());
        s.audible = false;
        assert!(s.state(on(193)).is_none());
        s.audible = true;
        assert!(s.state(on(193)).is_none());
        s.enabled = false;
        assert!(s.state(on(194)).is_none());
        s.enabled = true;
        assert!(s.state(on(194)).is_some());
        s.frame(WorldEvent::UnloadComplete);
        assert!(s.state(on(192)).is_none());
        assert!(s.hits.active.is_empty());
        assert!(s.legacy.sounds.is_empty());
        let mut fresh = Session::new();
        assert!(fresh.state(on(194)).is_some());
    }

    #[test]
    fn chaos_hits_silent_join_and_death_retire_the_right_target() {
        let mut s = Session::new();
        s.hits = SigilHits::default();
        let local = || On { unit_type: 0, unit_id: 1, state: 192 };
        assert!(s.state(All { unit_type: 0, unit_id: 1, states: vec![(192, None)] }).is_none());
        s.frame(WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
        s.frame(player(1, "Owner", 12));
        assert!(s.state(local()).is_none());
        s.frame(player(2, "Peer", 20));
        let peer = || On { unit_type: 0, unit_id: 2, state: 192 };
        assert!(s.state(peer()).is_some());
        let mode = |hit_class| WorldEvent::Cast(CastPacket::PlayerHit {
            unit_type: 0, unit_id: 2, hit_class, x: 30, y: 31, hit_type: 0, life: 0,
        });
        s.frame(mode(8));
        assert!(s.state(peer()).is_none());
        assert!(!s.hits.active.contains_key(&(0, 2)));
        assert!(s.hits.active.contains_key(&(0, 1)));
        s.frame(mode(7));
        assert_eq!(s.state(peer()).unwrap().emitter.x, 30);
        assert!(s.legacy.sounds.is_empty());
    }

    #[test]
    fn chaos_hits_no_inference_from_overlay_or_miasma_reveal() {
        use d2_gs::d2gs_messages::{ServerMessage, s2c};
        let mut s = Session::new();
        for overlay in [1, 69, 296, 297, 314, 316] {
            assert!(s.frame(WorldEvent::Cast(CastPacket::Overlay { unit_type: 1, unit_id: 2, overlay })).is_none());
        }
        for missile in [693, 697, 705, 712] {
            for current_frame in [1, 0] {
                let reveal = s2c::Missile { missile, x: 50, y: 51, current_frame, unit_id: 1, ..Default::default() };
                assert!(s.frame(WorldEvent::Message(ServerMessage::Missile(reveal))).is_none());
            }
        }
        assert!(s.hits.active.is_empty());
        assert!(s.legacy.sounds.is_empty());
    }

    #[test]
    fn installed_chain_maker_and_abyss_travel_sound_contracts() {
        use d2r_assets::item_catalog::CatalogFiles;
        use d2r_audio::tables::{Bank, MISSILES_TXT, Tsv};
        let files = d2r_assets::gamefiles::require();
        let read = |path: &str| CatalogFiles::read(files, path);
        let bank = Bank::load(&read).unwrap();
        let rows = Tsv::parse(&read(MISSILES_TXT).unwrap());
        for id in ["711", "712", "709", "715"] {
            let row = rows.rows.iter().find(|r| rows.get(r, "*ID") == id).unwrap();
            let cue = rows.get(row, "TravelSound");
            assert!(rows.get(row, "HitSound").is_empty());
            let g = bank.resolve(cue).unwrap();
            for member in &bank.rows[g.base..g.base + g.count] {
                assert!(member.volume_max > 0 && member.paths().iter().any(|p| files.contains(p)));
                println!("{id} {cue} looping={}", member.looped);
                match id {
                    "711" => assert!(!member.looped, "a maker loop is bounded by the maker lifetime"),
                    "712" => assert!(member.looped),
                    _ => {}
                }
            }
        }
    }

    #[test]
    fn chaos_hits_installed_state_groups_and_miasma_lifetime_contracts() {
        use d2r_assets::item_catalog::CatalogFiles;
        use d2r_audio::tables::{Bank, MISSILES_TXT, Tsv};
        let files = d2r_assets::gamefiles::require();
        let read = |path: &str| CatalogFiles::read(files, path).unwrap();
        let bank = Bank::load(&|path| CatalogFiles::read(files, path)).unwrap();
        let group = |name: &str, count: usize, looped: bool| {
            let g = bank.resolve(name).unwrap();
            assert_eq!(g.count, count, "{name}");
            for member in &bank.rows[g.base..g.base + g.count] {
                assert_eq!(member.looped, looped, "{name}");
                assert!(member.volume_max > 0 && member.paths().iter().any(|p| files.contains(p)));
            }
            g.base
        };
        let skills = Tsv::parse(&read("data/global/excel/skills.txt"));
        let overlays = Tsv::parse(&read("data/global/excel/overlay.txt"));
        let overlay = overlays.rows.iter().find(|r| overlays.get(r, "overlay") == "curse_hit").unwrap();
        assert_eq!(overlays.get(overlay, "*ID"), "69");
        assert!(overlays.get(overlay, "StartSound").is_empty());
        let rows = StateRows::installed().unwrap();
        let mut bases = std::collections::BTreeSet::new();
        for ((state, target), skill) in SIGILS.into_iter().zip(["393", "396", "400"]) {
            let skill = skills.rows.iter().find(|r| skills.get(r, "*Id") == skill).unwrap();
            assert_eq!(skills.get(skill, "auratargetstate"), target);
            let name = cue(rows, state).unwrap();
            assert_eq!(rows.0.iter().filter(|r| r.on.as_deref() == Some(name)).count(), 1);
            assert!(!rows.0.iter().any(|r| r.off.as_deref() == Some(name)));
            assert!(bases.insert(group(name, 1, false)));
        }
        let table = Tsv::parse(&read(MISSILES_TXT));
        let mut deaths = Vec::new();
        let mut reveals = Vec::new();
        for row in table.rows.iter().filter(|r| table.get(r, "Missile").starts_with("miasma")) {
            let id = table.get(row, "*ID").parse::<u16>().unwrap();
            if table.get(row, "ClientSend") == "1" {
                reveals.push(id);
            }
            let died = table.get(row, "OnDiedSound");
            if !died.is_empty() {
                deaths.push(id);
                assert_eq!(died, "Warlock_Skill_Miasma_Chain_Despawn_03");
                group(died, 3, false);
            }
            if matches!(id, 697 | 705 | 712) {
                group(table.get(row, "TravelSound"), 3, true);
                assert_eq!(table.get(row, "HitSound").is_empty(), id != 697);
            }
        }
        assert_eq!(deaths, [712]);
        assert_eq!(reveals, [693, 705]);
        assert!(deaths.iter().all(|id| !reveals.contains(id)));
    }
}
