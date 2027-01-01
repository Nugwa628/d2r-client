//! Monster event 10 identifies the healer, including when another player or a pet was cured.
//! Track each positional effect by actor generation. NPC speech and recipient overlays have
//! separate owners. Neither packet identifies a transaction shared with the other.

use d2_gs::monsters::ServerUnitId;

use crate::monster_view::ActorKey;
use crate::world::ClientWorld;

use super::ItemSounds;
use crate::wire::unit_overlays::NPC_HEAL_SOUND;

/// Akara's monstats class id (`0x94`).
pub const AKARA_CLASS: u16 = 0x94;
/// Monster unit sound emitted when a town service restored vitals or cured a state.
pub const NPC_SERVICE_HEAL_EVENT: u16 = 10;
/// Installed service effect. Kept for callers that referenced the Akara-specific name.
pub const AKARA_SERVICE_VOICE: &str = NPC_HEAL_SOUND;
/// Akara, Atma, Fara, Ormus, Jamella and Malah in the connected server's monstats.
const HEALERS: [u16; 6] = [AKARA_CLASS, 176, 178, 255, 405, 513];

#[derive(Clone, Debug, PartialEq)]
struct ActiveServiceVoice {
    actor: ActorKey,
    voice: u64,
    member: String,
    path: String,
    emitter: [f32; 2],
    listener: [f32; 2],
}

/// Active nonlocal NPC service voice owned by [`ItemSounds`].
#[derive(Default)]
pub struct NpcServiceVoice {
    active: Vec<ActiveServiceVoice>,
}

impl NpcServiceVoice {
    #[cfg(test)]
    pub(crate) fn active_actor(&self) -> Option<ActorKey> {
        self.active.first().map(|a| a.actor)
    }

    #[cfg(test)]
    pub(crate) fn active_voice(&self) -> Option<u64> {
        self.active.first().map(|a| a.voice)
    }
}

/// True when the revealed room set includes a town level (including mixed town + wilderness
/// border room sets near a camp exit).
pub fn has_town_room(world: &ClientWorld) -> bool {
    if let Some(towns) = world.towns.as_deref() {
        world.area.revealed_rooms().any(|room| towns.contains(u16::from(room.level)))
    } else {
        world.area.revealed_rooms().any(|room| crate::casts::town_level(u16::from(room.level)))
    }
}

fn confirmed_healer(world: &ClientWorld, id: ServerUnitId) -> Option<(ActorKey, [f32; 2])> {
    let unit = world.monsters.get(id)?;
    if !unit.alive() || !HEALERS.contains(&unit.class.class.0) {
        return None;
    }
    Some((ActorKey { id: unit.id, spawn: unit.spawn }, [f32::from(unit.position.x), f32::from(unit.position.y)]))
}

impl ItemSounds {
    /// Consume service events even if the actor or listener is no longer available.
    pub fn npc_service_event(&mut self, unit_type: u8, guid: u32, event: u16, world: &ClientWorld) -> bool {
        if unit_type != 1 || event != NPC_SERVICE_HEAL_EVENT {
            return false;
        }
        let (Some((actor, emitter)), Some(player)) = (confirmed_healer(world, ServerUnitId(guid)), world.position) else {
            return true;
        };
        if !has_town_room(world) {
            return true;
        }
        let listener = [f32::from(player.x), f32::from(player.y)];
        // This API returns the handle for tracking. The installed row controls looping.
        if let Some((voice, member, path)) = self.play_loop_at(NPC_HEAL_SOUND, emitter, listener) {
            self.npc_service.active.push(ActiveServiceVoice { actor, voice, member, path, emitter, listener });
        }
        true
    }

    /// Follow overlapping effects independently, including simultaneous services in the same town.
    pub fn follow_npc_service(&mut self, world: &ClientWorld) {
        if self.npc_service.active.is_empty() {
            return;
        }
        let Some(player) = world.position.filter(|_| has_town_room(world)) else {
            self.stop_npc_service();
            return;
        };
        let listener = [f32::from(player.x), f32::from(player.y)];
        let mut voices = std::mem::take(&mut self.npc_service.active);
        voices.retain_mut(|active| {
            let current = confirmed_healer(world, active.actor.id).filter(|(key, _)| *key == active.actor);
            let Some((_, emitter)) = current else {
                self.stop_voice(active.voice);
                return false;
            };
            if emitter != active.emitter || listener != active.listener {
                if !self.place_voice(active.voice, &active.member, &active.path, emitter, listener) {
                    return false;
                }
                active.emitter = emitter;
                active.listener = listener;
                return true;
            }
            !self.mixer.as_ref().and_then(|m| m.lock().ok()).is_some_and(|m| !m.playing(active.voice))
        });
        self.npc_service.active = voices;
    }

    pub fn stop_npc_service(&mut self) {
        for active in std::mem::take(&mut self.npc_service.active) {
            self.stop_voice(active.voice);
        }
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use d2_gs::area_state::RoomMessage;
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, UnitRef};

    pub(crate) fn world_with_akara(guid: u32, class: u16, akara_pos: Position, player_pos: Position, level: u8) -> ClientWorld {
        let mut world = ClientWorld::new("AuditHero");
        world.apply(&WorldEvent::PlayerAssigned {
            id: 1,
            class: 1,
            name: b"AuditHero\0".to_vec(),
            position: player_pos,
        });
        world.apply(&WorldEvent::Room(RoomMessage { added: true, tile_x: 100, tile_y: 100, level }));
        world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(guid),
            class: MonsterClassId(class),
            position: akara_pos,
            life: Life128(128),
            bits: Vec::new(),
        })));
        world
    }

    #[test]
    fn akara_service_event_requires_confirmed_actor_and_town_room() {
        let mut sounds = ItemSounds::silent("test");
        let akara_pos = Position { x: 5794, y: 4503 };
        let player_pos = Position { x: 5790, y: 4500 };

        // Unrelated unit type or event is not claimed.
        let world = world_with_akara(6, AKARA_CLASS, akara_pos, player_pos, 1);
        assert!(!sounds.npc_service_event(0, 6, NPC_SERVICE_HEAL_EVENT, &world));
        assert!(!sounds.npc_service_event(1, 6, 12, &world));
        assert!(sounds.resolved_sounds().is_empty());

        // Unknown GUID, wrong NPC class, or outside town stay silent.
        assert!(sounds.npc_service_event(1, 99, NPC_SERVICE_HEAL_EVENT, &world));
        assert!(sounds.resolved_sounds().is_empty());

        let wrong_class = world_with_akara(6, 0x9A, akara_pos, player_pos, 1);
        assert!(sounds.npc_service_event(1, 6, NPC_SERVICE_HEAL_EVENT, &wrong_class));
        assert!(sounds.resolved_sounds().is_empty());

        let wilderness = world_with_akara(6, AKARA_CLASS, akara_pos, player_pos, 2);
        assert!(sounds.npc_service_event(1, 6, NPC_SERVICE_HEAL_EVENT, &wilderness));
        assert!(sounds.resolved_sounds().is_empty());

        // Confirmed Akara in mixed town + wilderness rooms plays the service effect.
        let mut mixed = world;
        mixed.apply(&WorldEvent::Room(RoomMessage { added: true, tile_x: 101, tile_y: 100, level: 2 }));
        assert!(has_town_room(&mixed));
        assert!(sounds.npc_service_event(1, 6, NPC_SERVICE_HEAL_EVENT, &mixed));
        assert_eq!(sounds.resolved_sounds(), [NPC_HEAL_SOUND]);
    }

    #[test]
    fn akara_service_voice_retires_on_removal_respawn_leave_town_and_unload() {
        let akara_pos = Position { x: 5794, y: 4503 };
        let player_pos = Position { x: 5790, y: 4500 };

        let seed_active = |sounds: &mut ItemSounds, spawn: u32| {
            sounds.npc_service.active.push(ActiveServiceVoice {
                actor: ActorKey { id: ServerUnitId(6), spawn },
                voice: 42,
                member: "npc_heal_hd".to_owned(),
                path: "object\\shrine\\npc_heal_refill_hd.flac".to_owned(),
                emitter: [f32::from(akara_pos.x), f32::from(akara_pos.y)],
                listener: [f32::from(player_pos.x), f32::from(player_pos.y)],
            });
        };

        // Actor removal (0x0A) retires the voice.
        let mut world = world_with_akara(6, AKARA_CLASS, akara_pos, player_pos, 1);
        let mut sounds = ItemSounds::silent("test");
        seed_active(&mut sounds, 1);
        sounds.follow_npc_service(&world);
        assert_eq!(sounds.npc_service.active_voice(), Some(42));
        world.apply(&WorldEvent::Monster(MonsterPacket::Removed {
            unit: UnitRef { unit_type: 1, id: ServerUnitId(6) },
        }));
        sounds.follow_npc_service(&world);
        assert_eq!(sounds.npc_service.active_actor(), None);

        // Same-GUID replacement (new spawn generation) retires the old voice.
        let mut world = world_with_akara(6, AKARA_CLASS, akara_pos, player_pos, 1);
        let mut sounds = ItemSounds::silent("test");
        seed_active(&mut sounds, 1);
        world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(6),
            class: MonsterClassId(AKARA_CLASS),
            position: akara_pos,
            life: Life128(128),
            bits: Vec::new(),
        })));
        sounds.follow_npc_service(&world);
        assert_eq!(sounds.npc_service.active_actor(), None);

        // Leaving Town (removing the town room while wilderness remains) retires the voice.
        let mut world = world_with_akara(6, AKARA_CLASS, akara_pos, player_pos, 1);
        world.apply(&WorldEvent::Room(RoomMessage { added: true, tile_x: 101, tile_y: 100, level: 2 }));
        let mut sounds = ItemSounds::silent("test");
        seed_active(&mut sounds, 1);
        world.apply(&WorldEvent::Room(RoomMessage { added: false, tile_x: 100, tile_y: 100, level: 1 }));
        sounds.follow_npc_service(&world);
        assert_eq!(sounds.npc_service.active_actor(), None);

        // Act unload retires the voice.
        let mut world = world_with_akara(6, AKARA_CLASS, akara_pos, player_pos, 1);
        let mut sounds = ItemSounds::silent("test");
        seed_active(&mut sounds, 1);
        world.apply(&WorldEvent::UnloadComplete);
        sounds.follow_npc_service(&world);
        assert_eq!(sounds.npc_service.active_actor(), None);
    }

    #[test]
    fn town_heal_uses_the_service_actor_in_every_act() {
        let at = Position { x: 103, y: 101 };
        let me = Position { x: 100, y: 100 };
        for (class, level) in [(148, 1), (176, 40), (178, 40), (255, 75), (405, 103), (513, 109)] {
            let mut world = world_with_akara(6, class, at, me, level);
            world.towns = None;
            let mut sounds = ItemSounds::silent("test");
            assert!(!sounds.npc_service_event(0, 6, 10, &world));
            assert!(!sounds.npc_service_event(1, 6, 18, &world));
            assert!(sounds.npc_service_event(1, 6, 10, &world));
            assert_eq!(sounds.resolved_sounds(), ["npc_heal"], "class {class}");
            world.position = None;
            assert!(sounds.npc_service_event(1, 6, 10, &world));
            world.position = Some(me);
            world.apply(&WorldEvent::Monster(MonsterPacket::Action {
                id: ServerUnitId(6), action: 8, position: at, mode_data: 2, hit_class: 0,
            }));
            assert!(sounds.npc_service_event(1, 6, 10, &world));
            assert_eq!(sounds.resolved_sounds().len(), 1);
        }
    }

    #[test]
    fn town_heal_does_not_consume_or_rearm_overlay_audio() {
        use crate::wire::{Facts, unit_overlays::UnitOverlays};
        let world = world_with_akara(6, 148, Position { x: 103, y: 101 }, Position { x: 100, y: 100 }, 1);
        let facts = Facts { world: &world, now_ms: 0 };
        let mut overlays = UnitOverlays::default();
        for (kind, id) in [(0, 1), (1, 6)] {
            assert!(overlays.on_frame(&[0x11, kind, id, 0, 0, 0, 26, 0], &facts, |_| false, Some(400)));
            let cue = overlays.pending.last().unwrap();
            assert_eq!((cue.unit, cue.overlay, cue.sound), ((kind, u32::from(id)), 26, Some("npc_heal")));
        }
        for overlay_first in [true, false] {
            let mut sounds = ItemSounds::silent("test");
            if overlay_first {
                sounds.play_unit_overlay_sound("npc_heal", None, None);
            }
            let previous = sounds.last_npc_heal;
            assert!(sounds.npc_service_event(1, 6, 10, &world));
            assert_eq!(sounds.last_npc_heal, previous);
            if !overlay_first {
                sounds.play_unit_overlay_sound("npc_heal", None, None);
            }
            assert_eq!(sounds.resolved_sounds(), ["npc_heal", "npc_heal"]);
        }
    }

    #[test]
    fn town_heal_tracks_position_and_leaves_akara_dialogue_playing() {
        use super::super::{ItemPlayer, Mixer, Played, Reader, npc_talk};
        use std::sync::{Arc, Mutex};
        let files = d2r_assets::gamefiles::require();
        let read: Reader = Box::new(move |path| files.read(path).map_err(|e| e.0));
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, ItemPlayer::voice_caps(&*read).unwrap())));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).unwrap();
        player.gate.go_live();
        let row = npc_talk::talk_row(&player.bank, "aka_act1_q4_instructions").unwrap();
        let Played::Started { voice, .. } = player.play(&row, d2r_audio::items::CueAt::Item) else {
            panic!("expected installed Akara quest dialogue");
        };
        let mut sounds = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("test") };
        let line = npc_talk::SaidLine { npc: 6, opened: 1, change: 1 };
        sounds.talk.voice = Some((line, voice));
        let mut world = world_with_akara(6, 148, Position { x: 103, y: 101 }, Position { x: 100, y: 100 }, 1);
        assert!(sounds.npc_service_event(1, 6, 10, &world));
        assert_eq!(sounds.resolved_sounds(), ["npc_heal"]);
        let active = sounds.npc_service.active.first().unwrap();
        let first = active.voice;
        assert_eq!((active.emitter, active.listener), ([103., 101.], [100., 100.]));
        assert_ne!(active.voice, voice);
        world.position = Some(Position { x: 101, y: 100 });
        sounds.follow_npc_service(&world);
        assert_eq!(sounds.npc_service.active.iter().next().unwrap().listener, [101., 100.]);
        world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(7), class: MonsterClassId(178), position: Position { x: 102, y: 101 },
            life: Life128(128), bits: Vec::new(),
        })));
        assert!(sounds.npc_service_event(1, 7, 10, &world));
        assert_eq!(sounds.npc_service.active.len(), 2);
        let second = sounds.npc_service.active[1].voice;
        assert_ne!(first, second);
        let live = |id| mixer.lock().unwrap().joinable(id);
        assert!(live(first) && live(second));
        world.apply(&WorldEvent::Monster(MonsterPacket::Removed {
            unit: UnitRef { unit_type: 1, id: ServerUnitId(6) },
        }));
        sounds.follow_npc_service(&world);
        assert_eq!(sounds.npc_service.active_actor().unwrap().id, ServerUnitId(7));
        assert!(!live(first) && live(second));
        sounds.stop_npc_service();
        assert!(!live(second));
        assert_eq!(sounds.talk.voice, Some((line, voice)));
        assert!(mixer.lock().unwrap().playing(voice));
    }
}
