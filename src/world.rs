use d2_gs::d2gs::WorldEvent;
use d2_gs::stash_commands::StashFacts;

#[cfg(test)]
#[path = "town_stash_fixture.rs"]
mod town_stash_fixture;

/// Identifies the accepted local player assignment within one connected session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SkillOwner {
    unit: u32,
    generation: u64,
}

impl SkillOwner {
    pub(crate) fn unit_id(self) -> u32 {
        self.unit
    }
}

#[cfg(feature = "world")]
impl SkillOwner {
    pub fn assignment(self) -> (u32, u64) {
        (self.unit, self.generation)
    }

    pub fn generation_for(self, player: u32) -> Option<u64> {
        (self.unit == player).then_some(self.generation)
    }

    /// crates/client-split: built outside cfg(test) too, the bin's tests (presentation/window/overhead.rs) call it.
    #[doc(hidden)]
    pub fn for_test(unit: u32, generation: u64) -> Self {
        Self { unit, generation }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ConfirmedHand {
    skill: u16,
    source: Option<u32>,
}

/// Treat omitted stat 13 (`experience`) on a confirmed level-1 character
/// (Level 1 at 0 XP, where 1.14d omits zero-valued join stats; Round 70: not above level 1) as `0` so S2C `0x1A`/`0x1B` kill gains
/// accumulate live and the HUD bar + Character Sheet update immediately. `D2R_EXP_TRACKING=0` off.
pub(crate) fn exp_tracking_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_EXP_TRACKING").map_or(true, |v| v.trim() != "0"))
}

/// A stat id below 256 means the same under every data profile, so the consumers that match classic ids read it as
/// [`WorldEvent::Attribute`]; only a stat above 255 stays [`WorldEvent::WideAttribute`].
pub fn narrow_attribute(event: WorldEvent) -> WorldEvent {
    match event {
        WorldEvent::WideAttribute { id, raw } => u8::try_from(id).map_or(event, |id| WorldEvent::Attribute { id, raw }),
        other => other,
    }
}

/// Whether gains count from 0 while stat 13 has not arrived. 1.14d sends experience as the change since the value it
/// last sent, starting from 0, and as a total only when that change is 65,535 or more. A character below that joins
/// with its whole total as one gain and never gets stat 13, so once the join has loaded the gains are the total.
fn gains_count_from_zero(level: Option<u32>, loaded: bool, d2r: bool) -> bool {
    level.is_some_and(|level| level <= 1) || (loaded && !d2r)
}

/// Values published by the game server during this character's session.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PlayerHud {
    pub character_name: String,
    pub class: Option<u8>,
    pub skill_owner: Option<SkillOwner>,
    pub attributes: std::collections::BTreeMap<u16, u32>,
    pub life: Option<u32>,
    pub max_life: Option<u32>,
    pub mana: Option<u32>,
    pub max_mana: Option<u32>,
    pub stamina: Option<u32>,
    pub max_stamina: Option<u32>,
    /// Current and maximum stamina in 1/256 units for proportional rendering. Text uses the whole values above.
    pub stamina_q8: [Option<u32>; 2],
    /// items: the confirmed stamina potion state (`ResistanceFeed::stamina_potion`), set when the snapshot
    /// is built: the HUD's blue stamina bar.
    pub stamina_potion: bool,
    /// Server-confirmed projected target life percentage (`0..=100`) from `0x18` while a healing potion is active.
    pub potion_life_pct: Option<u8>,
    /// Server-confirmed projected target mana percentage (`0..=100`) from `0x18` while a mana potion is active.
    pub potion_mana_pct: Option<u8>,
    /// Provisional target life points from confirmed local potion consumption before the next `0x18` reconciles.
    pub potion_life_target: Option<u32>,
    /// Provisional target mana points from confirmed local potion consumption before the next `0x18` reconciles.
    pub potion_mana_target: Option<u32>,
    pub left_skill: Option<u16>,
    pub right_skill: Option<u16>,
    /// The item GUID paired with each confirmed hand by the server's 0x23; None for an own skill.
    pub left_skill_source: Option<u32>,
    pub right_skill_source: Option<u32>,
}

impl PlayerHud {
    fn clear_hands(&mut self) {
        self.set_hands([None; 2]);
    }

    fn clear_potion_previews(&mut self) {
        self.potion_life_pct = None;
        self.potion_mana_pct = None;
        self.potion_life_target = None;
        self.potion_mana_target = None;
    }

    fn hands(&self) -> [Option<ConfirmedHand>; 2] {
        [
            self.left_skill.map(|skill| ConfirmedHand { skill, source: self.left_skill_source }),
            self.right_skill.map(|skill| ConfirmedHand { skill, source: self.right_skill_source }),
        ]
    }

    fn set_hands(&mut self, [left, right]: [Option<ConfirmedHand>; 2]) {
        self.left_skill = left.map(|hand| hand.skill);
        self.left_skill_source = left.and_then(|hand| hand.source);
        self.right_skill = right.map(|hand| hand.skill);
        self.right_skill_source = right.and_then(|hand| hand.source);
    }

    pub fn retain_item_hands(&mut self, available: impl Fn(u16, u32) -> bool) {
        for (skill, source) in [
            (&mut self.left_skill, &mut self.left_skill_source),
            (&mut self.right_skill, &mut self.right_skill_source),
        ] {
            if (*skill).zip(*source).is_some_and(|(id, owner)| !available(id, owner)) {
                *skill = None;
                *source = None;
            }
        }
    }

    /// The sheet's attack and damage formulas read player-owned ranks.
    pub fn own_hand_ids(&self) -> [Option<u16>; 2] {
        [
            self.left_skill.filter(|_| self.left_skill_source.is_none()),
            self.right_skill.filter(|_| self.right_skill_source.is_none()),
        ]
    }
}

/// How this client entered its game (`ClientWorld::set_session_mode`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SessionMode {
    /// A game hosted by a remote game server, joined with a realm game ticket (`MCP_JOINGAME` hash and token in
    /// the D2GS 0x68 logon, `d2_gs::d2gs::Session::connect`). AUTHORED: such a game is a multiplayer game
    /// for the client's game type checks; the classic single player game runs its own local server and has no realm
    /// ticket. D2R parity is a HYPOTHESIS.
    RealmGame,
}

/// `states.txt` row IDs for active healing and mana potion regeneration effects (1.14d).
const STATE_HEALTHPOT: u8 = 100;
const STATE_MANAPOT: u8 = 106;

enum ConsumedPotion {
    Health(u32),
    Mana(u32),
    Rejuvenation,
}

/// Base restoration points from installed `misc.txt` (`spelldesccalc`) scaled by installed
/// `charstats.txt` `HealthPotionPercent` / `ManaPotionPercent` for the character class.
fn consumed_potion_estimate(code: &str, class: Option<u8>) -> Option<ConsumedPotion> {
    let scale_life = |base: u32| match class {
        Some(0 | 3 | 6 | 7) => base + (base >> 1),
        Some(4) => base * 2,
        _ => base,
    };
    let scale_mana = |base: u32| match class {
        Some(1 | 2 | 5 | 7) => base * 2,
        Some(0 | 3 | 6) => base + (base >> 1),
        _ => base,
    };
    match code {
        "hp1" => Some(ConsumedPotion::Health(scale_life(30))),
        "hp2" => Some(ConsumedPotion::Health(scale_life(60))),
        "hp3" => Some(ConsumedPotion::Health(scale_life(100))),
        "hp4" => Some(ConsumedPotion::Health(scale_life(180))),
        "hp5" => Some(ConsumedPotion::Health(scale_life(320))),
        "mp1" => Some(ConsumedPotion::Mana(scale_mana(20))),
        "mp2" => Some(ConsumedPotion::Mana(scale_mana(40))),
        "mp3" => Some(ConsumedPotion::Mana(scale_mana(80))),
        "mp4" => Some(ConsumedPotion::Mana(scale_mana(150))),
        "mp5" => Some(ConsumedPotion::Mana(scale_mana(250))),
        "rvs" | "rvl" => Some(ConsumedPotion::Rejuvenation),
        _ => None,
    }
}

/// 0x18 has no unit id. Its receiver uses the local player of the current world.
pub(crate) fn placed_vitals18(
    event: &WorldEvent,
    player: Option<u32>,
    position: Option<d2_gs::d2gs::Position>,
) -> Option<&d2_gs::d2gs_messages::s2c::VitalsPrediction> {
    use d2_gs::d2gs_messages::ServerMessage;
    match event {
        WorldEvent::Message(ServerMessage::VitalsPrediction(v)) if player.is_some() && position.is_some() => Some(v),
        _ => None,
    }
}

mod tiger_overlay;

pub struct ClientWorld {
    tiger_overlay: Option<tiger_overlay::TigerOverlayObserver>,
    character: String,
    pub player_id: Option<u32>,
    // Only observed foreign assignments can supply a departing peer's equipment.
    // Saved bodies share the local name and also use unit type zero.
    visible_peers: std::collections::BTreeSet<u32>,
    pub position: Option<d2_gs::d2gs::Position>,
    /// Local 0x15 sequence. A snapshot can coalesce a reassign with later movement.
    pub local_reassign: u64,
    /// Last complete 0x18 for this local placement, including potion rates, offsets and padding.
    pub(crate) vitals18: Option<d2_gs::d2gs_messages::s2c::VitalsPrediction>,
    pub hud: PlayerHud,
    /// Whether each hand's Hammer selection is confirmed as local by the server.
    sheet_hammer_hands: [bool; 2],
    /// The last 0x23 for each hand of the opposite set, scoped to this local assignment.
    inactive_hands: [Option<ConfirmedHand>; 2],
    hand_join_complete: bool,
    /// Relative XP gains (`0x1A`/`0x1B`) buffered while stat 13 (`experience`) is not yet anchored
    /// (`settle_pending_experience`).
    pending_exp_gain: u32,
    pub monsters: crate::monsters::MonsterRegistry,
    pub items: crate::live_items::LiveItems,
    pub skills: d2_gs::skill_packets::LocalSkills,
    /// An explicit removal wins over retained item grants until a new list or own rank report.
    pub(crate) levitation_removed: bool,
    /// The latest player 0x28 (unit type 6, GUID zero) for this difficulty, if received.
    pub quest_record: Option<d2_gs::quest_record::QuestRecord>,
    /// The NPC menu uses the latest player record (type 6, GUID zero) or NPC interaction record
    /// (type 1) from 0x28 for travel and quest rewards (`d2_gs::npc_menu::ITEM_SERVICES`).
    pub npc_menu_record: Option<d2_gs::quest_record::QuestRecord>,
    /// The quest log status of this game (0x52 list, last 0x5D and 0x50 per quest id;
    /// `d2_gs::quest_status::QuestStatusState`). With `quest_record` it belongs to `character` at
    /// `quest_difficulty`: one game session. An act load keeps it, a different difficulty clears it
    /// (`set_difficulty`), and a new game is a new `ClientWorld`.
    pub quests: d2_gs::quest_status::QuestStatusState,
    /// The NPC quest texts of the last 0x27 and their 0x31 answers (`d2_gs::quest_status::QuestTextState`,
    /// collide). Ends with the unit's 0x0A and on an act load.
    pub quest_texts: d2_gs::quest_status::QuestTextState,
    /// The game's difficulty from the join flags (`d2_gs::d2gs::Session::flags`), bound by `set_difficulty`;
    /// `None` until then (no quest view is published).
    quest_difficulty: Option<u8>,
    /// How the session entered the game (`set_session_mode`); `None` until known (offline preview, fixtures), and
    /// then the game type stays unknown.
    session_mode: Option<SessionMode>,
    /// All 16 skill hotkeys start unassigned each game. Only server 0x7B updates
    /// (`d2_gs::skill_hotkeys`) write these slots.
    pub hotkeys: d2_gs::skill_hotkeys::SkillHotkeys,
    /// The original stash object (objects.txt class 267) of the current act, from 0x51 / 0x0A
    /// (`d2_gs::world_objects::StashTracker`). Identity and position only; nothing interacts with it.
    pub stash_object: d2_gs::world_objects::StashTracker,
    /// The client's room set (0x07 / 0x08), cleared at 0x05 or 0x03, and the act's town (0x03).
    pub area: d2_gs::area_state::AreaState,
    /// Town areas from the installed actinfo.txt and levels.txt; `None` when they cannot be read (town unknown).
    pub towns: Option<std::sync::Arc<d2_gs::area_state::TownLevels>>,
    /// The waypoint menu the server opened (0x63) and the last confirmed waypoint history of this game
    /// (`d2_gs::waypoints::WaypointSession`). The object's removal (0x0A) and an act boundary
    /// (0x05 or 0x03) close the menu. The destination command owner handles local close and travel. One per
    /// `ClientWorld`, so a later game never sees
    /// it. Nothing here sends a command.
    pub waypoints: d2_gs::waypoints::WaypointSession,
    /// Pets and the hireling as the server published them this session (0x7A / 0x7F / 0x81 / 0x9B / 0x9E..=0xA2,
    /// `d2_gs::hirelings::PetSession`, player-companions). One per `ClientWorld` = one per game session;
    /// `crate::hireling_feed` builds the presenter's hireling from it.
    pub pets: d2_gs::hirelings::PetSession,
    /// The game's player roster as the server published it this session (0x5B / 0x5C / 0x75 / 0x8B / 0x8C / 0x8D,
    /// `d2_gs::party_roster::PartyRoster`, player-companions HOOK); `crate::party_feed` builds the Party
    /// screen from it. Nothing here sends a party request.
    pub party: d2_gs::party_roster::PartyRoster,
    /// The party members' 0x7F life percentages (`crate::ui::allies`).
    pub ally_life: crate::ui::allies::AllyLife,
    /// The local player's resistance sources for the character sheet (vigor-shock `crate::resistance_feed`).
    pub resistance: crate::resistance_feed::ResistanceFeed,
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs::Position;

    #[test]
    fn classic_join_experience_follows_byte_word_and_total_packets() {
        let receive = |world: &mut ClientWorld, packet: &[u8]| {
            let (event, used) = d2_gs::d2gs::decode_world_typed(packet).unwrap().unwrap();
            assert_eq!(used, packet.len());
            world.apply(&event);
        };
        for (packet, expected) in [
            (&[0x1a, 0xfe][..], 254),
            (&[0x1b, 0xff, 0x00][..], 255),
            (&[0x1b, 0xfe, 0xff][..], 65_534),
            (&[0x1c, 0xff, 0xff, 0x00, 0x00][..], 65_535),
        ] {
            let mut world = ClientWorld::new("Sage");
            world.apply(&WorldEvent::PlayerAssigned {
                id: 9, class: 1, name: b"Sage".to_vec(), position: Position { x: 5646, y: 5524 },
            });
            world.apply(&WorldEvent::Attribute { id: 12, raw: if expected < 500 { 1 } else { 10 } });
            receive(&mut world, packet);
            receive(&mut world, &[0x04]);
            assert_eq!(world.hud.attributes.get(&13), Some(&expected));
            receive(&mut world, &[0x1a, 1]);
            assert_eq!(world.hud.attributes.get(&13), Some(&(expected + 1)));
            receive(&mut world, &[0x1c, 0x00, 0x00, 0x01, 0x00]);
            assert_eq!(world.hud.attributes.get(&13), Some(&65_536));
        }
    }

    #[test]
    fn an_omitted_experience_stat_anchors_at_zero_at_level_one_or_once_loaded() {
        let assigned = || {
            let mut world = ClientWorld::new("Sage");
            world.apply(&WorldEvent::PlayerAssigned { id: 9, class: 1, name: b"Sage".to_vec(), position: Position { x: 5646, y: 5524 } });
            world
        };
        // Confirmed level 1 at 0 XP omits stat 13 on join and anchors immediately on gain.
        let mut fresh = assigned();
        fresh.apply(&WorldEvent::Attribute { id: 12, raw: 1 });
        fresh.apply(&WorldEvent::ExperienceGain(25));
        assert_eq!(fresh.hud.attributes.get(&13), Some(&25));

        // Level 1 hero: XP arriving before stat 12 buffers until level 1 is confirmed, then flushes cleanly.
        let mut late_level_one = assigned();
        late_level_one.apply(&WorldEvent::ExperienceGain(25));
        assert_eq!(late_level_one.hud.attributes.get(&13), None, "unknown level must not anchor at 0");
        late_level_one.apply(&WorldEvent::Attribute { id: 12, raw: 1 });
        assert_eq!(late_level_one.hud.attributes.get(&13), Some(&25));
        late_level_one.apply(&WorldEvent::ExperienceGain(15));
        assert_eq!(late_level_one.hud.attributes.get(&13), Some(&40));

        // High-level hero: XP arriving before stat 12 must not fabricate 0 + gain; flushes on join stat 13.
        let mut high_level = assigned();
        high_level.apply(&WorldEvent::ExperienceGain(25));
        high_level.apply(&WorldEvent::ExperienceGain(35));
        assert_eq!(high_level.hud.attributes.get(&13), None);
        high_level.apply(&WorldEvent::Attribute { id: 12, raw: 50 });
        assert_eq!(high_level.hud.attributes.get(&13), None);
        high_level.apply(&WorldEvent::Attribute { id: 13, raw: 50_000_000 });
        assert_eq!(high_level.hud.attributes.get(&13), Some(&50_000_060));
        high_level.apply(&WorldEvent::ExperienceGain(40));
        assert_eq!(high_level.hud.attributes.get(&13), Some(&50_000_100));

        // Level >= 2 gaining XP before initial pre-LoadComplete stat 13 preserves buffered gains on anchor.
        let mut higher = assigned();
        higher.apply(&WorldEvent::Attribute { id: 12, raw: 2 });
        higher.apply(&WorldEvent::ExperienceGain(25));
        assert_eq!(higher.hud.attributes.get(&13), None, "level 2 waits for stat 13 anchor");
        higher.apply(&WorldEvent::Attribute { id: 13, raw: 600 });
        assert_eq!(higher.hud.attributes.get(&13), Some(&625));
        higher.apply(&WorldEvent::ExperienceGain(25));
        assert_eq!(higher.hud.attributes.get(&13), Some(&650));

        // 1.14d joins a character below 65,535 XP with its total as one gain and no stat 13, before or after the
        // load completes. A later total replaces the count.
        for gain_first in [true, false] {
            let mut low = assigned();
            low.apply(&WorldEvent::Attribute { id: 12, raw: 4 });
            if gain_first {
                low.apply(&WorldEvent::ExperienceGain(4200));
                assert_eq!(low.hud.attributes.get(&13), None, "stat 13 may still arrive during the load");
            }
            low.apply(&WorldEvent::LoadComplete);
            if !gain_first {
                assert_eq!(low.hud.attributes.get(&13), None, "nothing received yet");
                low.apply(&WorldEvent::ExperienceGain(4200));
            }
            assert_eq!(low.hud.attributes.get(&13), Some(&4200));
            low.apply(&WorldEvent::LoadComplete);
            low.apply(&WorldEvent::ExperienceGain(25));
            assert_eq!(low.hud.attributes.get(&13), Some(&4225));
            low.apply(&WorldEvent::Attribute { id: 13, raw: 70_000 });
            assert_eq!(low.hud.attributes.get(&13), Some(&70_000), "a total already includes the gains");
            low.apply(&WorldEvent::ExperienceGain(25));
            assert_eq!(low.hud.attributes.get(&13), Some(&70_025));
        }
        assert!(!gains_count_from_zero(Some(4), true, true), "3.4 waits for stat 13");
        assert!(!gains_count_from_zero(Some(4), false, false) && gains_count_from_zero(Some(1), false, true));

        // Post-LoadComplete 0x1C absolute total overrides cleanly and clears any buffered delta.
        let mut post_load = assigned();
        post_load.apply(&WorldEvent::Attribute { id: 12, raw: 2 });
        post_load.apply(&WorldEvent::ExperienceGain(25));
        post_load.apply(&WorldEvent::LoadComplete);
        post_load.apply(&WorldEvent::Attribute { id: 13, raw: 500 });
        assert_eq!(post_load.hud.attributes.get(&13), Some(&500));
        assert_eq!(post_load.pending_exp_gain, 0);

        // Saturation at u32::MAX preserves stat 13 rather than removing it.
        let mut cap = assigned();
        cap.apply(&WorldEvent::Attribute { id: 12, raw: 99 });
        cap.apply(&WorldEvent::Attribute { id: 13, raw: u32::MAX - 10 });
        cap.apply(&WorldEvent::ExperienceGain(25));
        assert_eq!(cap.hud.attributes.get(&13), Some(&u32::MAX));
        cap.apply(&WorldEvent::ExperienceGain(100));
        assert_eq!(cap.hud.attributes.get(&13), Some(&u32::MAX));
    }

    #[test]
    fn join_delta_experience_anchors_on_load_complete() {
        use crate::presentation::{Snapshot, model::{BeltParts, OpenPanels, character_sheet, lower_hud}, tables::sample};
        use d2_gs::{d2gs::decode_world, d2gs_send};

        let assigned = || {
            let mut world = ClientWorld::new("Sage");
            world.apply(&WorldEvent::PlayerAssigned {
                id: 9,
                class: 1,
                name: b"Sage".to_vec(),
                position: Position { x: 5646, y: 5524 },
            });
            world
        };
        let wire = |world: &mut ClientWorld, bytes: Vec<u8>| {
            let (event, consumed) = decode_world(&bytes).unwrap().unwrap();
            assert_eq!(consumed, bytes.len());
            world.apply(&event);
            event
        };
        let tables = sample();
        let belt = BeltParts::new(None, &tables);
        let labels = Default::default();
        let skills = (None, None);

        // Level 3 joining with 0x1B saved XP anchors on LoadComplete, then accumulates kill XP and levels up.
        let mut mid = assigned();
        mid.apply(&WorldEvent::Attribute { id: 12, raw: 3 });
        let join_xp = wire(&mut mid, d2gs_send::experience(3200, 0));
        assert_eq!(join_xp, WorldEvent::ExperienceGain(3200));
        assert_eq!(mid.hud.attributes.get(&13), None);
        mid.apply(&WorldEvent::LoadComplete);
        assert_eq!(mid.hud.attributes.get(&13), Some(&3200));
        assert_eq!(mid.pending_exp_gain, 0);

        let before_kill = Snapshot { hud: mid.hud.clone(), ..Default::default() };
        let sheet_before = character_sheet(&before_kill, &tables, &skills);
        assert_eq!(sheet_before.experience, Some(3200));
        assert!(sheet_before.level_progress().is_some_and(|p| (p - (1700.0 / 2250.0)).abs() < 1e-6));
        let hud_before = lower_hud(&before_kill, &tables, &belt, &labels, OpenPanels::default());
        assert_eq!(hud_before.experience_points, Some([3200, 3750]));

        let kill_xp = wire(&mut mid, d2gs_send::experience(4100, 3200));
        assert_eq!(kill_xp, WorldEvent::ExperienceGain(900));
        mid.apply(&WorldEvent::Attribute { id: 12, raw: 4 });
        assert_eq!(mid.hud.attributes.get(&13), Some(&4100));
        let after_level = Snapshot { hud: mid.hud.clone(), ..Default::default() };
        let sheet_after = character_sheet(&after_level, &tables, &skills);
        assert_eq!(sheet_after.level, Some(4));
        assert_eq!(sheet_after.experience, Some(4100));
        assert_eq!(sheet_after.level_progress(), Some(1.0));

        // Act-switch LoadComplete leaves already-anchored XP untouched.
        mid.apply(&WorldEvent::UnloadComplete);
        mid.apply(&WorldEvent::ActLoaded { act: 1, seed: 1, area: 40 });
        mid.apply(&WorldEvent::LoadComplete);
        assert_eq!(mid.hud.attributes.get(&13), Some(&4100));
        assert_eq!(mid.pending_exp_gain, 0);

        // Pre-LoadComplete 0x1A arriving before stat 12 anchors cleanly on LoadComplete.
        let mut byte_join = assigned();
        let join_byte = wire(&mut byte_join, d2gs_send::experience(200, 0));
        assert_eq!(join_byte, WorldEvent::ExperienceGain(200));
        byte_join.apply(&WorldEvent::Attribute { id: 12, raw: 2 });
        assert_eq!(byte_join.hud.attributes.get(&13), None);
        byte_join.apply(&WorldEvent::LoadComplete);
        assert_eq!(byte_join.hud.attributes.get(&13), Some(&200));
        assert_eq!(byte_join.pending_exp_gain, 0);

        // 0x1B boundary (65534) anchors on LoadComplete; 0x1C boundary (65535) anchors immediately.
        let mut word_max = assigned();
        word_max.apply(&WorldEvent::Attribute { id: 12, raw: 8 });
        assert_eq!(wire(&mut word_max, d2gs_send::experience(65_534, 0)), WorldEvent::ExperienceGain(65_534));
        assert_eq!(word_max.hud.attributes.get(&13), None);
        word_max.apply(&WorldEvent::LoadComplete);
        assert_eq!(word_max.hud.attributes.get(&13), Some(&65_534));
        assert_eq!(word_max.pending_exp_gain, 0);

        let mut dword_min = assigned();
        dword_min.apply(&WorldEvent::Attribute { id: 12, raw: 8 });
        assert_eq!(
            wire(&mut dword_min, d2gs_send::experience(65_535, 0)),
            WorldEvent::Attribute { id: 13, raw: 65_535 },
        );
        assert_eq!(dword_min.hud.attributes.get(&13), Some(&65_535));
        assert_eq!(dword_min.pending_exp_gain, 0);
        dword_min.apply(&WorldEvent::LoadComplete);
        assert_eq!(dword_min.hud.attributes.get(&13), Some(&65_535));

        // Post-LoadComplete 0x1C replaces an anchored join delta without double-adding it.
        let mut override_after = assigned();
        override_after.apply(&WorldEvent::Attribute { id: 12, raw: 3 });
        wire(&mut override_after, d2gs_send::experience(3200, 0));
        override_after.apply(&WorldEvent::LoadComplete);
        assert_eq!(override_after.hud.attributes.get(&13), Some(&3200));
        wire(&mut override_after, d2gs_send::experience(70_000, 0));
        assert_eq!(override_after.hud.attributes.get(&13), Some(&70_000));
        assert_eq!(override_after.pending_exp_gain, 0);

        // Fresh level 1 at 0 XP stays unset at LoadComplete and anchors on first kill.
        let mut fresh_l1 = assigned();
        fresh_l1.apply(&WorldEvent::Attribute { id: 12, raw: 1 });
        fresh_l1.apply(&WorldEvent::LoadComplete);
        assert_eq!(fresh_l1.hud.attributes.get(&13), None);
        assert_eq!(fresh_l1.pending_exp_gain, 0);
        fresh_l1.apply(&WorldEvent::ExperienceGain(40));
        assert_eq!(fresh_l1.hud.attributes.get(&13), Some(&40));

        // A level 2+ classic character whose first delta follows LoadComplete counts it from zero.
        let mut late_delta = assigned();
        late_delta.apply(&WorldEvent::Attribute { id: 12, raw: 2 });
        late_delta.apply(&WorldEvent::LoadComplete);
        assert_eq!(late_delta.hud.attributes.get(&13), None);
        assert_eq!(wire(&mut late_delta, d2gs_send::experience(25, 0)), WorldEvent::ExperienceGain(25));
        assert_eq!(late_delta.hud.attributes.get(&13), Some(&25));
        late_delta.apply(&WorldEvent::ExperienceGain(15));
        assert_eq!(late_delta.hud.attributes.get(&13), Some(&40));
        assert_eq!(late_delta.pending_exp_gain, 0);

        // The post-load delta stays anchored through an act switch.
        let mut unanchored = assigned();
        unanchored.apply(&WorldEvent::Attribute { id: 12, raw: 50 });
        unanchored.apply(&WorldEvent::LoadComplete);
        assert_eq!(unanchored.hud.attributes.get(&13), None);
        unanchored.apply(&WorldEvent::ExperienceGain(75));
        unanchored.apply(&WorldEvent::UnloadComplete);
        unanchored.apply(&WorldEvent::ActLoaded { act: 1, seed: 1, area: 40 });
        unanchored.apply(&WorldEvent::LoadComplete);
        assert_eq!(unanchored.hud.attributes.get(&13), Some(&75));
        assert_eq!(unanchored.pending_exp_gain, 0);
    }

    #[test]
    fn replacement_class_waits_for_its_own_state_list() {
        let mut world = ClientWorld::new("Sage");
        let assign = |class| WorldEvent::PlayerAssigned {
            id: 3, class, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
        };
        let baseline = WorldEvent::UnitState(vec![0xaa, 0, 3, 0, 0, 0, 8, 0xff]);
        world.apply(&assign(3));
        world.apply(&baseline);
        world.apply(&WorldEvent::UnitState(vec![0xa7, 0, 3, 0, 0, 0, 16]));
        world.apply(&assign(3));
        assert_eq!(world.resistance.player_state(16), Some(true));
        world.apply(&assign(7));
        assert_eq!(world.resistance.player_state(16), None);
        world.apply(&baseline);
        assert_eq!(world.resistance.player_state(16), Some(false));
    }

    #[test]
    fn wire_s2c21_retires_only_the_confirmed_permanent_hand() {
        use d2_gs::skill_packets::SkillPacket;

        const ME: u32 = 1;
        const HAMMER: u16 = 112;
        const ITEM: u32 = 0x1234;
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned {
            id: ME, class: 3, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
        });
        let owner = world.hud.skill_owner;
        assert!(owner.is_some());
        world.hud.mana = Some(42);
        let update = |unit_type, unit_id, hard, bonus, remove| WorldEvent::Skill(SkillPacket::Update {
            unit_type, unit_id, skill: HAMMER, hard, bonus, remove,
        });
        let selected = |hand, skill, source| WorldEvent::SkillSelected {
            unit_type: 0, id: ME, hand, skill, source,
        };
        let own = u32::MAX;

        world.apply(&update(0, ME, 3, 1, false));
        world.apply(&selected(1, HAMMER, own));
        world.apply(&selected(0, HAMMER, ITEM));
        for unrelated in [
            update(1, ME, 0, 0, true), update(0, ME + 1, 0, 0, true), update(0, ME, 0, 2, false),
        ] {
            world.apply(&unrelated);
            assert_eq!(world.hud.own_hand_ids(), [Some(HAMMER), None]);
        }
        world.apply(&update(0, ME, 0, 0, true));
        assert!(world.skills.skill(HAMMER).is_none());
        assert_eq!(world.hud.own_hand_ids(), [None, None]);
        assert_eq!((world.hud.right_skill, world.hud.right_skill_source), (Some(HAMMER), Some(ITEM)));
        assert_eq!(world.sheet_hammer_hands, [false, false]);
        assert_eq!((world.hud.skill_owner, world.hud.mana), (owner, Some(42)));

        // A subsequent server selection, including Attack, owns the replacement hand.
        world.apply(&selected(1, 0, own));
        world.apply(&update(0, ME, 0, 0, true));
        assert_eq!(world.hud.own_hand_ids(), [Some(0), None]);
        assert_eq!(world.hud.right_skill_source, Some(ITEM));
    }

    #[test]
    fn wide_attributes_keep_their_full_stat_id_in_the_hud() {
        let mut world = ClientWorld::new("Wide");
        world.apply(&WorldEvent::WideAttribute { id: 538, raw: 70 });
        world.apply(&WorldEvent::WideAttribute { id: 1022, raw: 3 });
        world.apply(&WorldEvent::WideAttribute { id: 7, raw: 500 << 8 });
        assert_eq!((world.hud.attributes.get(&538), world.hud.attributes.get(&1022)), (Some(&70), Some(&3)));
        assert_eq!((world.hud.attributes.get(&7), world.hud.max_life), (Some(&(500 << 8)), Some(500)), "a classic id through the wide frame");
        let classic = |id| WorldEvent::Attribute { id, raw: 4 };
        let wide = |id| WorldEvent::WideAttribute { id, raw: 4 };
        assert_eq!([12, 255].map(|id| narrow_attribute(wide(id))), [classic(12), classic(255)]);
        assert_eq!([256, 538].map(|id| narrow_attribute(wide(id))), [wide(256), wide(538)]);
        assert_eq!(narrow_attribute(WorldEvent::LoadComplete), WorldEvent::LoadComplete);
    }

    #[test]
    fn unspent_points_and_base_attributes_follow_the_assigned_local_player() {
        use d2_gs::ui_commands::stat;
        let mut world = ClientWorld::new("Sage");
        let assign = |id, name: &[u8]| WorldEvent::PlayerAssigned {
            id, class: 1, name: name.to_vec(), position: Position { x: 180, y: 200 },
        };
        let update = |id, raw| WorldEvent::Attribute { id, raw };
        world.apply(&update(stat::STRENGTH, 25));
        world.apply(&assign(9, b"Sage"));
        world.apply(&update(stat::STAT_POINTS, 3));
        world.apply(&update(stat::MAX_STAMINA, 80 << 8));
        world.apply(&assign(9, b"Sage"));
        world.apply(&assign(10, b"Other"));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::STRENGTH)), Some(&25));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::STAT_POINTS)), Some(&3));
        // A later 0x59 with the local name and a new id is the local corpse; nothing resets.
        world.apply(&assign(11, b"Sage"));
        assert_eq!(world.player_id, Some(9));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::STRENGTH)), Some(&25));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::STAT_POINTS)), Some(&3));
        assert_eq!(world.hud.max_stamina, Some(80));
        world.apply(&update(stat::STAT_POINTS, 1));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::STAT_POINTS)), Some(&1));
    }

    #[test]
    fn local_class_replacement_retires_attributes_and_hammer_confirmation() {
        let mut world = ClientWorld::new("Sage");
        let assign = |id, class| WorldEvent::PlayerAssigned {
            id, class, name: b"sAgE".to_vec(), position: Position { x: 180, y: 200 },
        };
        let attribute = |id, raw| WorldEvent::Attribute { id, raw };
        let gain = d2_gs::d2gs::decode_world_typed(&[0x1b, 0xff, 0]).unwrap().unwrap().0;
        world.apply(&attribute(0, 25));
        world.apply(&assign(3, 3));
        for (id, raw) in [(4, 3), (5, 2), (7, 100 << 8), (9, 60 << 8), (11, 80 << 8), (12, 12), (13, 500)] {
            world.apply(&attribute(id, raw));
        }
        world.apply(&WorldEvent::SkillSelected {
            unit_type: 0, id: 3, hand: 1, skill: crate::character_damage::BLESSED_HAMMER, source: u32::MAX,
        });
        let owner = world.hud.skill_owner;
        world.apply(&WorldEvent::UnloadComplete);
        world.apply(&assign(3, 3));
        world.apply(&assign(4, 3));
        world.apply(&gain);
        assert_eq!(world.hud.skill_owner, owner);
        assert_eq!(world.sheet_hammer_hands, [true, false]);
        assert_eq!(world.hud.attributes[&0], 25);
        assert_eq!(world.hud.attributes[&4], 3);
        assert_eq!(world.hud.attributes[&13], 755);

        // A replay can replace a hero in place. The next join gain belongs
        // to the replacement, even before its first absolute XP stat.
        world.apply(&assign(3, 7));
        assert_ne!(world.hud.skill_owner, owner);
        assert_eq!(world.hud.own_hand_ids(), [None; 2]);
        let retired = (world.hud.attributes.clone(), world.sheet_hammer_hands,
            world.hud.max_life, world.hud.max_mana, world.hud.max_stamina, world.hud.stamina_q8);
        world.apply(&gain);
        world.apply(&attribute(13, 1000));
        assert_eq!((retired, world.hud.attributes[&13]),
            ((Default::default(), [false; 2], None, None, None, [None; 2]), 1255));
    }

    #[test]
    fn connected_character_spend_replays_the_attribute_packets() {
        use d2_gs::d2gs::decode_world;
        use d2_gs::ui_commands::{UiCommandGuard, UiCompletion, UiOutcome, stat};
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned {
            id: 9, class: 1, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
        });
        let mut guard = UiCommandGuard::new();
        guard.set_player(world.player_id.unwrap());
        let feed = |frame: &[u8], world: &mut ClientWorld, guard: &mut UiCommandGuard| {
            let (event, len) = decode_world(frame).unwrap().unwrap();
            assert_eq!(len, frame.len());
            world.apply(&event);
            let WorldEvent::Attribute { id, raw } = event else { panic!("expected a local attribute"); };
            guard.on_attribute(id, raw)
        };
        assert_eq!(feed(&[0x1D, stat::STAT_POINTS, 2], &mut world, &mut guard), None);
        assert_eq!(feed(&[0x1D, stat::VITALITY, 20], &mut world, &mut guard), None);
        let offer = guard.stat_point_offers()[usize::from(stat::VITALITY)].unwrap();
        let sent = guard.spend_offered_stat_point(offer, 0).unwrap();
        assert_eq!(sent.encode(), [0x3A, stat::VITALITY, 0]);
        assert_eq!(world.hud.attributes.get(&u16::from(stat::STAT_POINTS)), Some(&2));
        assert_eq!(feed(&[0x1D, stat::STAT_POINTS, 1], &mut world, &mut guard), None);
        assert_eq!(feed(&[0x1E, stat::MAX_STAMINA, 0, 80], &mut world, &mut guard), None);
        assert_eq!(world.hud.max_stamina, Some(80));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::VITALITY)), Some(&20));
        let confirmed = feed(&[0x1D, stat::VITALITY, 21], &mut world, &mut guard);
        assert_eq!(confirmed, Some(UiCompletion { command: sent, outcome: UiOutcome::Confirmed }));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::VITALITY)), Some(&21));
        assert_eq!(world.hud.attributes.get(&u16::from(stat::STAT_POINTS)), Some(&1));
    }

    #[test]
    fn connected_hammer_sheet_filters_foreign_and_replaced_hand_owners() {
        use crate::character_damage::BLESSED_HAMMER;

        let mut world = ClientWorld::new("Sage");
        let assign = |world: &mut ClientWorld, id| {
            world.apply(&WorldEvent::PlayerAssigned {
                id, class: 3, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
            });
        };
        let select = |world: &mut ClientWorld, id, source| {
            world.apply(&WorldEvent::SkillSelected { unit_type: 0, id, hand: 1, skill: BLESSED_HAMMER, source });
        };
        let shown = |world: &ClientWorld| world.character_sheet_hands([world.hud.left_skill, world.hud.right_skill]);
        assign(&mut world, 5);
        select(&mut world, 5, 0x1234);
        assert_eq!(world.hud.left_skill, Some(BLESSED_HAMMER));
        assert_eq!(shown(&world), [None; 2]);
        select(&mut world, 5, u32::MAX);
        assert_eq!(shown(&world), [Some(BLESSED_HAMMER), None]);
        // Unit 6 with the local name is the local corpse; the player stays unit 5.
        assign(&mut world, 6);
        assert_eq!(world.player_id, Some(5));
        assert_eq!(shown(&world), [Some(BLESSED_HAMMER), None]);
        select(&mut world, 6, 0x1234);
        assert_eq!(shown(&world), [Some(BLESSED_HAMMER), None]);
        select(&mut world, 5, u32::MAX);
        assert_eq!(shown(&world), [Some(BLESSED_HAMMER), None]);
    }

    #[test]
    fn a_local_corpse_0x59_keeps_the_local_player() {
        // On rejoin, corpses follow the player's 0x59 with the same name and distinct player ids.
        use d2_gs::ui_commands::stat;
        let mut world = ClientWorld::new("Sage");
        let assign = |world: &mut ClientWorld, id| {
            world.apply(&WorldEvent::PlayerAssigned { id, class: 1, name: b"Sage\0\0".to_vec(), position: Position { x: 180, y: 200 } });
        };
        assign(&mut world, 2);
        world.apply(&WorldEvent::Attribute { id: stat::VITALITY, raw: 25 });
        let owner = world.hud.skill_owner;
        assert!(owner.is_some());
        for corpse in [3, 4] {
            assign(&mut world, corpse);
        }
        assert_eq!(world.player_id, Some(2));
        assert_eq!(world.hud.skill_owner, owner);
        assert_eq!(world.hud.attributes.get(&u16::from(stat::VITALITY)), Some(&25));
        assign(&mut world, 2);
        assert_eq!((world.player_id, world.hud.skill_owner), (Some(2), owner));
    }

    #[test]
    fn walk_verify_stamina_follows_the_confirmed_local_player() {
        let mut world = ClientWorld::new("Sage");
        let p = Position { x: 180, y: 200 };
        let report = |world: &mut ClientWorld, stamina| {
            world.apply(&WorldEvent::WalkVerified { position: p, stamina, target_offset: [0, 0] });
        };
        report(&mut world, 100);
        assert!(world.position.is_none());
        assert!(world.hud.stamina.is_none());
        world.apply(&WorldEvent::PlayerAssigned {
            id: 3, class: 1, name: b"Sage".to_vec(), position: p,
        });
        for stamina in [100, 0, 40] {
            report(&mut world, stamina);
            assert_eq!(world.position, Some(p));
            assert_eq!(world.hud.stamina, Some(u32::from(stamina)));
            assert_eq!(world.hud.stamina_q8[0], Some(u32::from(stamina) << 8));
        }
    }

    #[test]
    fn hud_uses_server_caps_and_the_local_players_hands() {
        let mut world = ClientWorld::new("Sage");
        let pos = Position { x: 180, y: 200 };
        world.apply(&WorldEvent::Attribute {
            id: 7,
            raw: 55 << 8,
        });
        world.apply(&WorldEvent::Vitals {
            life: 40,
            mana: 35,
            stamina: 74,
            position: pos,
        });
        assert_eq!((world.hud.life, world.hud.max_life), (Some(40), Some(55)));
        assert_eq!(world.hud.max_mana, None);
        for (id, name) in [(3, b"sage".as_slice()), (8, b"Other".as_slice())] {
            world.apply(&WorldEvent::PlayerAssigned {
                id,
                class: 1,
                name: name.to_vec(),
                position: pos,
            });
        }
        for (id, hand, skill) in [(3, 0, 36), (3, 1, 0), (8, 0, 42)] {
            world.apply(&WorldEvent::SkillSelected {
                unit_type: 0,
                id,
                hand,
                skill,
                source: u32::MAX,
            });
        }
        assert_eq!(
            (world.hud.left_skill, world.hud.right_skill),
            (Some(0), Some(36))
        );
    }

    #[test]
    fn a_same_id_hand_selection_uses_only_the_local_server_owner() {
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned {
            id: 3,
            class: 1,
            name: b"Sage".to_vec(),
            position: Position { x: 180, y: 200 },
        });
        let selected = |world: &mut ClientWorld, unit_type, id: u32, hand, owner: u32| {
            let mut packet = vec![0x23, unit_type];
            packet.extend(id.to_le_bytes());
            packet.push(hand);
            packet.extend(54u16.to_le_bytes());
            packet.extend(owner.to_le_bytes());
            let (event, size) = d2_gs::d2gs::decode_world(&packet).unwrap().unwrap();
            assert_eq!(size, packet.len());
            world.apply(&event);
        };
        selected(&mut world, 0, 3, 0, 0x1234);
        selected(&mut world, 0, 3, 1, 0x1235);
        selected(&mut world, 0, 8, 0, 0x1236);
        selected(&mut world, 1, 3, 0, 0x1236);
        selected(&mut world, 0, 3, 2, 0x1236);
        assert_eq!((world.hud.right_skill, world.hud.right_skill_source), (Some(54), Some(0x1234)));
        assert_eq!((world.hud.left_skill, world.hud.left_skill_source), (Some(54), Some(0x1235)));
        selected(&mut world, 0, 3, 0, u32::MAX);
        assert_eq!((world.hud.right_skill, world.hud.right_skill_source), (Some(54), None));
        assert_eq!(world.hud.left_skill_source, Some(0x1235));
    }

    /// Only unit type 6 in 0x28 publishes a quest record. Ignore the NPC variant and replace
    /// the previous record on a later player update. These messages are synthetic.
    #[test]
    fn world_keeps_the_players_quest_record() {
        use d2_gs::quest_record::QuestInfo;
        let message = |unit_type: u8, guid: u32, den_of_evil: u16| {
            let mut p = vec![0x28, unit_type];
            p.extend_from_slice(&guid.to_le_bytes());
            p.push(0);
            let mut record = [0u8; 96];
            record[2..4].copy_from_slice(&den_of_evil.to_le_bytes());
            p.extend_from_slice(&record);
            WorldEvent::QuestInfo(QuestInfo::parse(&p).unwrap())
        };
        let mut world = ClientWorld::new("Sage");
        assert_eq!(world.quest_record, None);
        world.apply(&message(1, 0x2A, 0x0004));
        assert_eq!(world.quest_record, None);
        world.apply(&message(6, 0, 0x0004));
        assert_eq!(world.quest_record.as_ref().and_then(|r| r.flag(1, 2)), Some(true));
        world.apply(&message(1, 0x2A, 0x2001));
        assert_eq!(world.quest_record.as_ref().and_then(|r| r.word(1)), Some(0x0004));
        world.apply(&message(6, 0, 0x2001));
        let record = world.quest_record.as_ref().unwrap();
        assert_eq!((record.word(1), record.flag(1, 2), record.flag(1, 13)), (Some(0x2001), Some(false), Some(true)));
    }

    /// An NPC's 0x27 offers its quest texts; the 0x31 answer is checked against that offer, and the
    /// offer ends with the NPC's 0x0A or an act load. Use a synthetic 0x27 with Akara's Den intro (64) and a placeholder GUID.
    #[test]
    fn world_keeps_the_npc_quest_texts_of_the_last_0x27() {
        use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
        use d2_gs::npc_menu::{NpcInfo, UNIT_MONSTER};
        use d2_gs::quest_status::{QuestMessage, QuestMessageRefused};
        let mut world = ClientWorld::new("Sage");
        let info = NpcInfo { unit_type: UNIT_MONSTER, guid: 31, count: 1, messages: [(0, 64), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0), (0, 0)] };
        world.apply(&WorldEvent::NpcInfo(info));
        assert_eq!(world.quest_texts.offer().map(|o| (o.unit, o.texts.len())), Some((31, 1)));
        assert_eq!(world.quest_texts.confirm(31, 1, 64), Ok(QuestMessage { npc: 31, message: 64 }));
        world.apply(&WorldEvent::NpcInfo(info));
        world.apply(&WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(31) } }));
        assert_eq!(world.quest_texts.confirm(31, 2, 64), Err(QuestMessageRefused::NoOffer), "the NPC left");
        world.apply(&WorldEvent::NpcInfo(info));
        world.apply(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 0 });
        assert_eq!(world.quest_texts.offer(), None, "act load");
    }

    /// Quest status 0x52 / 0x5D / 0x50 beside the 0x28 record, kept across an act load, dropped on a different
    /// difficulty, empty in a new game. These events are synthetic.
    #[test]
    fn world_keeps_quest_status_per_character_and_difficulty() {
        use d2_gs::quest_record::QuestInfo;
        use d2_gs::quest_status::{QuestLogStatus, QuestStatusMessage, QuestValues};
        let mut list = [0u8; 42];
        list[0] = 0x52;
        list[1 + 1] = 2;
        let log = WorldEvent::QuestLogStatus(QuestLogStatus::parse(&list).unwrap());
        let cain = WorldEvent::QuestStatus(QuestStatusMessage::parse(&[0x5D, 4, 1, 0, 0, 0]).unwrap());
        let den = WorldEvent::QuestStatus(QuestStatusMessage::parse(&[0x5D, 1, 0, 3, 7, 0]).unwrap());
        let mut v = vec![0x50, 1, 0];
        v.extend_from_slice(&[7, 0, 0, 0, 15, 0, 0, 0, 0, 0, 0, 0]);
        let values = WorldEvent::QuestValues(QuestValues::parse(&v).unwrap());
        let mut info = vec![0x28, 6, 0, 0, 0, 0, 0];
        info.extend_from_slice(&[0u8; 96]);
        info[7 + 2] = 1;
        let record = WorldEvent::QuestInfo(QuestInfo::parse(&info).unwrap());

        let mut world = ClientWorld::new("Sage");
        assert_eq!((world.character(), world.quest_difficulty(), world.quests.revision()), ("Sage", None, 0));
        world.set_difficulty(1);
        for event in [&record, &values, &log, &cain, &den] {
            world.apply(event);
        }
        let status = |w: &ClientWorld| w.quests.log_status().and_then(|s| s.get(1));
        assert_eq!(status(&world), Some(2), "a 0x5D does not change the 0x52 list");
        assert_eq!(world.quests.messages().map(|m| (m.quest_id, m.state, m.count)).collect::<Vec<_>>(), [(1, 3, 7), (4, 0, 0)]);
        assert_eq!(world.quests.values().map(|q| q.word(2)).collect::<Vec<_>>(), [Some(15)]);
        world.apply(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 0 });
        world.set_difficulty(1);
        // revision 5: the 0x28 counts as one ordered event beside the four status messages
        assert_eq!((status(&world), world.quest_record.is_some(), world.quests.revision()), (Some(2), true, 5), "act load, same difficulty");
        world.set_difficulty(2);
        assert_eq!((status(&world), world.quest_record.is_none(), world.quests.revision(), world.quest_difficulty()), (None, true, 0, Some(2)));
        assert_eq!(ClientWorld::new("Sage").quests.log_status(), None, "new game");
    }

    /// Stash object (class 267) assignment by 0x51, removal by 0x0A and reset on act load.
    /// Hand-built events, no capture.
    #[test]
    fn world_keeps_the_stash_object_of_the_act() {
        use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
        use d2_gs::world_objects::{ObjectAssign, OBJECT_STASH};
        let assign = |guid: u32, class: u16| {
            let mut p = vec![0x51, 2];
            p.extend_from_slice(&guid.to_le_bytes());
            for v in [class, 25_117, 5_082] {
                p.extend_from_slice(&v.to_le_bytes());
            }
            p.extend_from_slice(&[0, 0]);
            WorldEvent::Object(ObjectAssign::parse(&p).unwrap())
        };
        let removed = |unit_type: u8, guid: u32| WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type, id: ServerUnitId(guid) } });
        let mut world = ClientWorld::new("Sage");
        world.apply(&assign(7, 59));
        assert_eq!(world.stash_object.stash(), None);
        world.apply(&assign(9, OBJECT_STASH));
        let stash = *world.stash_object.stash().unwrap();
        assert_eq!((stash.guid, stash.position), (9, Position { x: 25_117, y: 5_082 }));
        world.apply(&removed(1, 9));
        world.apply(&removed(4, 9));
        assert!(world.stash_object.stash().is_some(), "a monster or item with the same GUID is not the stash");
        world.apply(&removed(2, 9));
        assert_eq!(world.stash_object.stash(), None);
        world.apply(&assign(9, OBJECT_STASH));
        world.apply(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 1 });
        assert_eq!(world.stash_object.stash(), None);
    }

    /// Check town membership using 0x03 / 0x07 / 0x08 and a synthetic town table in the installed
    /// column layout. The result is unknown without the table, with mixed rooms and after an act load.
    #[test]
    fn world_knows_town_only_from_rooms_and_the_town_table() {
        use d2_gs::area_state::{RoomMessage, TownLevels};
        let levels = b"Name\tId\nAct 1 - Town\t1\nAct 1 - Wilderness 1\t2\nAct 2 - Town\t40\n";
        let actinfo = b"act\ttown\n0\tAct 1 - Town\n1\tAct 2 - Town\n";
        let room = |id: u8, x: u16, level: u8| {
            let [x0, x1] = x.to_le_bytes();
            WorldEvent::Room(RoomMessage::parse(&[id, x0, x1, 7, 0, level]).unwrap())
        };
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
        world.apply(&room(0x07, 10, 1));
        if world.towns.is_none() {
            assert_eq!(world.in_town(), None, "no installed table: unknown");
        }
        world.towns = Some(std::sync::Arc::new(TownLevels::from_tables(actinfo, levels).unwrap()));
        assert_eq!(world.in_town(), Some(true));
        world.apply(&room(0x07, 11, 2));
        assert_eq!(world.in_town(), None, "town edge");
        world.apply(&room(0x08, 10, 1));
        assert_eq!(world.in_town(), Some(false));
        world.apply(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 1 });
        assert_eq!(world.in_town(), None, "travel to another act");
        world.apply(&room(0x07, 3, 40));
        assert_eq!(world.in_town(), Some(true));
    }

    /// The normal client's routes in order (`play::Network::on_event` applies each event, then feeds
    /// `in_town() == Some(true)` to the item guard and `in_town()` to the stash facts): join, the spawn rooms, a walk
    /// out of town, an act change and a new session after a disconnect. Synthetic events, tiny authored table.
    #[test]
    fn town_state_follows_join_walk_act_change_and_a_new_session() {
        use d2_gs::area_state::{RoomMessage, TownLevels};
        let levels = b"Name\tId\nAct 1 - Town\t1\nAct 1 - Wilderness 1\t2\nAct 2 - Town\t40\n";
        let actinfo = b"act\ttown\n0\tAct 1 - Town\n1\tAct 2 - Town\n";
        let towns = std::sync::Arc::new(TownLevels::from_tables(actinfo, levels).unwrap());
        let room = |id: u8, x: u16, level: u8| {
            let [x0, x1] = x.to_le_bytes();
            WorldEvent::Room(RoomMessage::parse(&[id, x0, x1, 7, 0, level]).unwrap())
        };
        let session = || {
            let mut world = ClientWorld::new("Sage");
            world.towns = Some(towns.clone());
            world
        };
        // (event, in_town, item guard input, town level) after each event.
        let routes: [(WorldEvent, Option<bool>, bool, Option<u16>); 9] = [
            (WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 }, None, false, None), // join: 0x03 names the act's town
            (room(0x07, 10, 1), Some(true), true, Some(1)),                         // spawn rooms
            (room(0x07, 11, 1), Some(true), true, Some(1)),
            (WorldEvent::LoadComplete, Some(true), true, Some(1)),
            (room(0x07, 12, 2), None, false, None), // walking to the town edge: mixed
            (room(0x08, 10, 1), None, false, None),
            (room(0x08, 11, 1), Some(false), false, None), // out of town
            (WorldEvent::ActLoaded { act: 1, area: 40, seed: 2 }, None, false, None), // act change: travel
            (room(0x07, 3, 40), Some(true), true, Some(40)),
        ];
        let mut world = session();
        assert_eq!((world.in_town(), world.town_level()), (None, None), "before the join's 0x03");
        for (i, (event, in_town, guard, level)) in routes.iter().enumerate() {
            world.apply(event);
            assert_eq!((world.in_town(), world.in_town() == Some(true), world.town_level()), (*in_town, *guard, *level), "step {i}: {event:?}");
        }
        // A disconnect ends the session and its world; the next session starts unknown.
        drop(world);
        let world = session();
        assert_eq!((world.in_town(), world.town_level()), (None, None), "new session");
    }

    /// Check the waypoint menu with synthetic 0x63, 0x0A, 0x03 and 0x07 events. Verify the history,
    /// open revision and current level. Removal and act load close the menu but keep availability
    /// for this game. Reject a missing marker and clear state on a new session.
    #[test]
    fn world_binds_the_waypoint_menu_session() {
        use d2_gs::area_state::RoomMessage;
        use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
        use d2_gs::waypoints::{WaypointMenu, HISTORY_MARKER, UNIT_OBJECT};
        let menu = |object: u32, word1: u16| WorldEvent::WaypointMenu(WaypointMenu { object, history: [HISTORY_MARKER, word1, 0, 0, 0, 0, 0, 0] });
        let room = |x: u16, level: u8| {
            let [x0, x1] = x.to_le_bytes();
            WorldEvent::Room(RoomMessage::parse(&[0x07, x0, x1, 7, 0, level]).unwrap())
        };
        let removed = |unit_type: u8, guid: u32| WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type, id: ServerUnitId(guid) } });
        let mut world = ClientWorld::new("Sage");
        assert_eq!((world.waypoints.open(), world.waypoints.opens(), world.current_level()), (None, 0, None), "join");
        world.apply(&WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
        world.apply(&room(10, 3));
        world.apply(&room(11, 3));
        world.apply(&menu(77, 0b1001));
        let open = *world.waypoints.open().unwrap();
        assert_eq!((open.object, world.waypoints.opens(), world.current_level()), (77, 1, Some(3)), "open, Cold Plains level");
        assert_eq!(world.waypoints.availability().and_then(|a| a.is_activated(3)), Some(true));
        world.apply(&menu(77, 0b1001));
        assert_eq!(world.waypoints.opens(), 2, "a repeated menu is a new open revision");
        world.apply(&WorldEvent::WaypointMenu(WaypointMenu { object: 78, history: [0, 1, 0, 0, 0, 0, 0, 0] }));
        assert_eq!((world.waypoints.open().map(|m| m.object), world.waypoints.opens()), (Some(77), 2), "no marker: refused");
        world.apply(&removed(UNIT_OBJECT, 5));
        world.apply(&removed(1, 77));
        assert!(world.waypoints.is_open(), "another unit or another unit type does not close it");
        world.apply(&removed(UNIT_OBJECT, 77));
        assert!(!world.waypoints.is_open(), "the menu object's removal closes it");
        world.apply(&room(12, 4));
        assert_eq!(world.current_level(), None, "two levels: unknown");
        world.apply(&menu(90, 0b1_0001));
        world.apply(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 2 });
        assert_eq!((world.waypoints.is_open(), world.current_level()), (false, None), "act load closes, clears the level");
        assert_eq!(world.waypoints.availability().and_then(|a| a.is_activated(4)), Some(true), "this game's history stays");
        drop(world);
        let world = ClientWorld::new("Sage");
        assert_eq!((world.waypoints.is_open(), world.waypoints.availability(), world.waypoints.opens()), (false, None, 0), "new game");
    }
}

/// Town areas from the installed tables (`area_state` module note); `None`, logged, when either cannot be read.
fn installed_towns() -> Option<std::sync::Arc<d2_gs::area_state::TownLevels>> {
    use d2_gs::area_state::{TownLevels, ACTINFO_TXT, LEVELS_TXT};
    let files = d2r_assets::gamefiles::active()?;
    let read = |rel: &str| files.read(rel).map_err(|e| format!("{rel}: {e}"));
    match read(ACTINFO_TXT).and_then(|actinfo| TownLevels::from_tables(&actinfo, &read(LEVELS_TXT)?)) {
        Ok(towns) => Some(std::sync::Arc::new(towns)),
        Err(e) => {
            eprintln!("Town areas unknown (stash opens and transfers stay refused): {e}");
            None
        }
    }
}

/// Off switch of the room-under-the-player town rule (`ClientWorld::in_town`).
fn town_room_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TOWN_ROOM").map(|v| v.trim() != "0").unwrap_or(true))
}

impl ClientWorld {
    /// Whether the player is in town: `Some` only when the room set and the installed town table both say so
    /// (`area_state::AreaState::in_town`); unknown otherwise.
    ///
    /// Return the near-room result alone for tests. At the camp edge, such as north of the Act I
    /// stash, nearby rooms can span town and wilderness. For mixed sets `in_town` uses the room
    /// under the player as in `casts::hero_level_of`. Without a position the result stays
    /// unknown. `D2R_TOWN_ROOM=0` uses only the set result.
    pub fn in_town_set(&self) -> Option<bool> {
        self.area.in_town(self.towns.as_deref())
    }

    pub fn in_town(&self) -> Option<bool> {
        let set = self.area.in_town(self.towns.as_deref());
        if set.is_some() || !town_room_on() {
            return set;
        }
        let towns = self.towns.as_deref()?;
        let rooms = self.room_set();
        let town = rooms.iter().filter(|r| towns.contains(u16::from(r.0))).count();
        if town == 0 || town == rooms.len() {
            return set; // not a mixed set (an act whose town is not in the table)
        }
        let p = self.position?;
        crate::portal_pick::level_at(&rooms, (p.x, p.y)).map(|level| towns.contains(level))
    }

    /// Facts for the ordinary stash command guard, from the same room state as the rendered Bank and item guard.
    pub fn stash_facts(&self, open: bool, trading: bool) -> StashFacts {
        use crate::stash_view::{STAT_GOLD, STAT_GOLDBANK, STAT_LEVEL};
        let attribute = |id| self.hud.attributes.get(&id).copied();
        StashFacts {
            open,
            trading,
            in_town: self.in_town(),
            level: attribute(STAT_LEVEL),
            gold: attribute(STAT_GOLD),
            gold_bank: attribute(STAT_GOLDBANK),
        }
    }

    /// Call once after applying a confirmed offline combat result to the world event pipeline.
    pub(crate) fn confirmed_attack_miss(&self, event: &WorldEvent, enabled: bool) -> Option<crate::attack_miss::ConfirmedAttackMiss> {
        crate::attack_miss::confirmed_local_miss(event, enabled, self.player_id, self.in_town(), |id| {
            self.monsters.get(id).filter(|unit| unit.alive()).map(|unit| unit.spawn)
        })
    }

    /// The town level id while `in_town` is `Some(true)` (`area_state::AreaState::town_level`); it also holds every
    /// assigned object, such as the stash. The one town source for the stash item guard, the stash commands and
    /// the stash pick.
    pub fn town_level(&self) -> Option<u16> {
        self.area.town_level(self.towns.as_deref())
    }

    /// The player's confirmed level: the single level of the client's room set (0x07 / 0x08), else `None`. SOURCE:
    /// the set is the near-room list of the player's room, which contains that room (`area_state` module note), and
    /// every assigned object (0x51), such as an open waypoint menu's object, is in a room of the set. A single-level
    /// set is therefore the level of the player and of that object. An unload or act load clears it until new rooms arrive.
    pub fn current_level(&self) -> Option<u16> {
        self.area.current_level().map(u16::from)
    }

    /// Room set as (level, tile x, tile y) for `casts::hero_level`.
    pub fn room_set(&self) -> Vec<(u8, u16, u16)> {
        self.area.revealed_rooms().map(|r| (r.level, r.tile_x, r.tile_y)).collect()
    }

    #[cfg(feature = "world")]
    pub fn revealed_world_rooms(&self) -> Vec<d2_gs::area_state::RoomMessage> {
        self.area.revealed_rooms().collect()
    }

    /// The character this game state belongs to (the logon name).
    pub fn character(&self) -> &str {
        &self.character
    }

    /// The difficulty the quest state belongs to (`set_difficulty`), else `None`.
    pub fn quest_difficulty(&self) -> Option<u8> {
        self.quest_difficulty
    }

    /// Bind difficulty from the join flags (0 Normal, 1 Nightmare, 2 Hell). Quest records and status
    /// belong to that difficulty, so discard them when it changes.
    pub fn set_difficulty(&mut self, difficulty: u8) {
        if self.quest_difficulty.is_some_and(|d| d != difficulty) {
            self.quest_record = None;
            self.npc_menu_record = None;
            self.quests = d2_gs::quest_status::QuestStatusState::new();
            self.quest_texts.reset_act();
        }
        self.quest_difficulty = Some(difficulty);
    }

    /// Binds how this session entered its game (main.rs, right after `Session::connect`).
    pub fn set_session_mode(&mut self, mode: SessionMode) {
        self.session_mode = Some(mode);
    }

    /// The game type for the Quest Log's single / multiplayer texts: `Some(true)` for a realm game, `None` while the
    /// session mode is unknown. No mode of this client gives `Some(false)` (it has no local single player server).
    pub fn multiplayer(&self) -> Option<bool> {
        self.session_mode.map(|mode| match mode {
            SessionMode::RealmGame => true,
        })
    }

    pub fn new(character: &str) -> Self {
        // Installed localization for item names; other client panels keep their own locale.
        let item_locale = std::env::var("D2R_ITEM_LOCALE").ok();
        let item_locale = item_locale.as_deref().map(str::trim).filter(|locale| !locale.is_empty())
            .unwrap_or(d2r_assets::item_catalog::DEFAULT_LANGUAGE);
        Self {
            character: character.to_owned(),
            player_id: None,
            visible_peers: Default::default(),
            vitals18: None,
            position: None,
            local_reassign: 0,
            skills: d2_gs::skill_packets::LocalSkills::new(),
            levitation_removed: false,
            quest_record: None,
            npc_menu_record: None,
            quests: d2_gs::quest_status::QuestStatusState::new(),
            quest_texts: d2_gs::quest_status::QuestTextState::new(),
            quest_difficulty: None,
            session_mode: None,
            hotkeys: d2_gs::skill_hotkeys::SkillHotkeys::new(),
            stash_object: d2_gs::world_objects::StashTracker::new(),
            waypoints: d2_gs::waypoints::WaypointSession::new(),
            pets: d2_gs::hirelings::PetSession::new(),
            party: d2_gs::party_roster::PartyRoster::new(),
            ally_life: Default::default(),
            area: d2_gs::area_state::AreaState::new(),
            towns: installed_towns(),
            resistance: crate::resistance_feed::ResistanceFeed::load(),
            tiger_overlay: tiger_overlay::TigerOverlayObserver::configured(),
            hud: PlayerHud { character_name: character.to_owned(), ..Default::default() },
            sheet_hammer_hands: [false; 2],
            inactive_hands: [None; 2],
            hand_join_complete: false,
            pending_exp_gain: 0,
            monsters: crate::monsters::MonsterRegistry::new(
                d2r_assets::monster_catalog::MonsterCatalog::from_active("enUS").map(std::sync::Arc::new),
            ),
            // The catalog reads the 1.14d cells the legacy server plays by (stacks, useable).
            items: crate::live_items::LiveItems::new(
                crate::classic_tables::item_catalog(item_locale).map(std::sync::Arc::new),
            ).with_set_membership_tables(crate::set_membership::installed()),
        }
    }

    /// Makes the buffered gains the experience total once they count from 0 (`gains_count_from_zero`).
    fn settle_pending_experience(&mut self) {
        let level = self.hud.attributes.get(&12).copied();
        if exp_tracking_on()
            && self.pending_exp_gain > 0
            && !self.hud.attributes.contains_key(&13)
            && gains_count_from_zero(level, self.hand_join_complete, crate::ruleset::d2r())
        {
            self.hud.attributes.insert(13, std::mem::take(&mut self.pending_exp_gain));
        }
    }

    pub fn character_sheet_hands(&self, hands: [Option<u16>; 2]) -> [Option<u16>; 2] {
        std::array::from_fn(|hand| {
            hands[hand].filter(|id| *id != crate::character_damage::BLESSED_HAMMER || self.sheet_hammer_hands[hand])
        })
    }

    pub fn retain_inactive_item_hands(
        &mut self,
        available: impl Fn(&crate::live_items::LiveItems, u16, u32) -> bool,
    ) {
        for hand in &mut self.inactive_hands {
            if hand.is_some_and(|hand| hand.source.is_some_and(|owner| !available(&self.items, hand.skill, owner))) {
                *hand = None;
            }
        }
    }

    fn apply_vitals(&mut self, life: u16, mana: u16, stamina: u16, position: d2_gs::d2gs::Position) {
        if self.position.is_some() {
            self.position = Some(position);
        }
        self.hud.life = Some(life.into());
        self.hud.mana = Some(mana.into());
        self.hud.stamina = Some(stamina.into());
        self.hud.stamina_q8[0] = Some(u32::from(stamina) << 8);
        if life == 0 {
            self.hud.potion_life_pct = None;
            self.hud.potion_life_target = None;
        } else if self.hud.potion_life_target.is_some_and(|t| u32::from(life) >= t) {
            self.hud.potion_life_target = None;
        }
        if self.hud.potion_mana_target.is_some_and(|t| u32::from(mana) >= t) {
            self.hud.potion_mana_target = None;
        }
    }

    fn observe_consumed_potion(&mut self, packet: &d2_items::items::ItemPacket) {
        use d2_items::items::{ItemAction, ItemBase, ItemFlags, ItemMode};
        let is_belt_consume = packet.action == ItemAction::RemoveFromBelt && packet.item.mode == Some(ItemMode::InBelt);
        let is_bag_consume = packet.action == ItemAction::RemoveFromContainer && packet.item.mode == Some(ItemMode::Stored);
        if !(is_belt_consume || is_bag_consume) {
            return;
        }
        if !packet.item.flags.is_some_and(|f| f.has(ItemFlags::REMOVED_FROM_CONTAINER)) {
            return;
        }
        let owned_local = packet.owner.as_ref().is_some_and(|o| o.unit_type == 0 && Some(o.unit_id) == self.player_id)
            || self.items.get(packet.item_id).is_some_and(|i| self.items.is_local(i));
        if !owned_local {
            return;
        }
        let code_str = packet.item.base.as_ref().and_then(|b| match b {
            ItemBase::Code(c) => c.as_str(),
            ItemBase::Ear { .. } => None,
        }).or_else(|| self.items.get(packet.item_id).and_then(|i| i.code.as_ref().map(|c| c.as_str())));
        let Some(code_str) = code_str else { return };
        let Some(consumed) = consumed_potion_estimate(code_str, self.hud.class) else { return };
        match consumed {
            ConsumedPotion::Health(pts) => {
                let Some(cur) = self.hud.life.filter(|&v| v > 0) else { return };
                let existing = self.hud.potion_life_target.or_else(|| {
                    let pct = self.hud.potion_life_pct.filter(|&p| p > 0)?;
                    let m = self.hud.max_life?;
                    Some((u64::from(m) * u64::from(pct) / 100) as u32)
                });
                let base = existing.unwrap_or(cur).max(cur);
                self.hud.potion_life_target = Some(base.saturating_add(pts));
            }
            ConsumedPotion::Mana(pts) => {
                let Some(cur) = self.hud.mana else { return };
                let existing = self.hud.potion_mana_target.or_else(|| {
                    let pct = self.hud.potion_mana_pct.filter(|&p| p > 0)?;
                    let m = self.hud.max_mana?;
                    Some((u64::from(m) * u64::from(pct) / 100) as u32)
                });
                let base = existing.unwrap_or(cur).max(cur);
                self.hud.potion_mana_target = Some(base.saturating_add(pts));
            }
            ConsumedPotion::Rejuvenation => {
                self.hud.potion_life_target = None;
                self.hud.potion_mana_target = None;
            }
        }
    }

    /// One local stat update, from the classic or the wide frame. True when it set a hit-point, mana or stamina field.
    fn apply_attribute(&mut self, id: u16, raw: u32) -> bool {
        let value = if id == 13 {
            let pending = std::mem::take(&mut self.pending_exp_gain);
            // Post-LoadComplete 0x1C is an absolute total; pre-LoadComplete join stat 13 adds buffered gains.
            if self.hand_join_complete {
                raw
            } else {
                raw.saturating_add(pending)
            }
        } else {
            raw
        };
        if let Ok(classic) = u8::try_from(id) {
            self.skills.on_attribute(classic, value);
        }
        self.hud.attributes.insert(id, value);
        if id == 12 {
            self.settle_pending_experience();
        }
        // These six hit-point, mana and stamina stats have eight fractional bits.
        let field = match id {
            6 => &mut self.hud.life,
            7 => &mut self.hud.max_life,
            8 => &mut self.hud.mana,
            9 => &mut self.hud.max_mana,
            10 => {
                self.hud.stamina_q8[0] = Some(raw);
                &mut self.hud.stamina
            }
            11 => {
                self.hud.stamina_q8[1] = Some(raw);
                &mut self.hud.max_stamina
            }
            _ => return false,
        };
        *field = Some(raw >> 8);
        if id == 6 && (raw >> 8) == 0 {
            self.hud.potion_life_pct = None;
            self.hud.potion_life_target = None;
        }
        true
    }

    fn forget_peer(&mut self, id: u32) {
        if self.visible_peers.remove(&id) {
            self.items.retire_peer_equipment(id);
        }
        self.resistance.forget_peer(id);
    }

    fn forget_visible_peers(&mut self) {
        for id in std::mem::take(&mut self.visible_peers) {
            self.items.retire_peer_equipment(id);
            self.resistance.forget_peer(id);
        }
    }

    pub fn apply(&mut self, event: &WorldEvent) {
        match event {
            WorldEvent::Skill(packet) => {
                self.resistance.observe_hammer_rank(packet);
                use d2_gs::skill_packets::SkillPacket;
                match packet {
                    SkillPacket::List { unit_id, .. } if Some(*unit_id) == self.player_id => self.levitation_removed = false,
                    SkillPacket::Update { unit_type: 0, unit_id, skill: crate::item_requirements::LEVITATE, .. }
                        if Some(*unit_id) == self.player_id => self.levitation_removed = packet.removed_own_skill().is_some(),
                    _ => {}
                }
                if let Some((unit, skill)) = packet.removed_own_skill()
                    && self.hud.skill_owner.is_some_and(|owner| owner.unit == unit)
                {
                    if self.hud.left_skill == Some(skill) && self.hud.left_skill_source.is_none() {
                        self.hud.left_skill = None;
                        self.sheet_hammer_hands[0] = false;
                    }
                    if self.hud.right_skill == Some(skill) && self.hud.right_skill_source.is_none() {
                        self.hud.right_skill = None;
                        self.sheet_hammer_hands[1] = false;
                    }
                    for hand in &mut self.inactive_hands {
                        if *hand == Some(ConfirmedHand { skill, source: None }) {
                            *hand = None;
                        }
                    }
                }
                if let Some(result) = self.skills.on_packet(packet) {
                    if result.outcome == d2_gs::skill_packets::SkillOutcome::Refused {
                        eprintln!("Skill point request refused for skill {}", result.command.skill);
                    }
                }
            }
            WorldEvent::Item(packet) => {
                use d2_items::items::ItemAction::*;
                if matches!(
                    packet.action,
                    Equip | Unequip | SwapBodyItem | IndirectlySwapBodyItem | AutoUnequip | WeaponSwitch
                        | RemoveFromContainer | PutInContainer | SwapInContainer
                ) && packet.owner.as_ref().is_some_and(|owner| owner.unit_type == 0 && Some(owner.unit_id) == self.player_id)
                {
                    self.skills.mark_bonus_stale();
                }
                self.observe_consumed_potion(packet);
                self.items.apply(packet);
            }
            WorldEvent::Ui(d2_gs::ui_commands::ServerUiPacket::WeaponSwitch) => {
                self.skills.mark_bonus_stale();
                // In the pinned swap, 0x97 precedes the queued 0x23 for each hand.
                // Before load complete, 0x97 identifies the saved set for the join assignments.
                if self.hand_join_complete {
                    let hands = std::mem::replace(&mut self.inactive_hands, self.hud.hands());
                    self.hud.set_hands(hands);
                    self.sheet_hammer_hands = self.hud.own_hand_ids()
                        .map(|skill| skill == Some(crate::character_damage::BLESSED_HAMMER));
                }
            }
            // 0x19 confirms a carried-gold increase (1..0xFE). The server omits stat 14 at zero,
            // so start from zero if absent to include the first pickup in the HUD and sound cue.
            WorldEvent::Ui(d2_gs::ui_commands::ServerUiPacket::GoldGain(amount)) => {
                let gold = self.hud.attributes.entry(14).or_insert(0);
                *gold = gold.saturating_add(u32::from(*amount));
            }
            // 0x3E item stat update: the item's new quantity, durability or stat list value
            // (`LiveItems::apply_stat`). The guards read the same event for the use confirmation.
            WorldEvent::ItemUse(d2_gs::item_commands::UseReply::Stat(stat)) => self.items.apply_stat(stat),
            WorldEvent::Object(assign) => {
                self.stash_object.on_assign(assign);
            }
            WorldEvent::Monster(packet) => {
                if let d2_gs::monsters::MonsterPacket::Removed { unit } = packet {
                    if unit.unit_type == 0 {
                        if self.player_id == Some(unit.id.0) {
                            self.resistance.bind_tiger_assignment(None);
                        } else {
                            self.forget_peer(unit.id.0);
                        }
                    }
                    if unit.unit_type == 4 {
                        self.items.remove(unit.id.0);
                    }
                    self.stash_object.on_removed(unit.unit_type, unit.id.0);
                    self.quest_texts.on_removed(unit.unit_type, unit.id.0);
                    self.waypoints.on_removed(unit.unit_type, unit.id.0);
                }
                self.monsters.apply(packet);
            }
            // A monster's `0x0C` life and hit class refresh (no mode change).
            WorldEvent::Cast(d2_gs::skill_casts::CastPacket::UnitHit { unit_type: d2_gs::monsters::UNIT_MONSTER, unit_id, life, hit_class, .. }) => {
                self.monsters.apply_unit_hit(d2_gs::monsters::ServerUnitId(*unit_id), *life, *hit_class);
            }
            // Monster skill casts (0x4C OnUnit / 0x4D AtPoint, e.g. Fallen Shaman Resurrect / Fireball).
            // The used skill selects the mode and the drawn SQ / SC state.
            WorldEvent::Cast(d2_gs::skill_casts::CastPacket::OnUnit { unit_type: d2_gs::monsters::UNIT_MONSTER, unit_id, skill, target_type, target_id, queued, .. }) => {
                self.monsters.apply_cast_update(
                    d2_gs::monsters::ServerUnitId(*unit_id),
                    d2_gs::monsters::Aim::Unit(d2_gs::monsters::UnitRef {
                        unit_type: *target_type,
                        id: d2_gs::monsters::ServerUnitId(*target_id),
                    }),
                    *skill,
                    *queued,
                );
            }
            WorldEvent::Cast(d2_gs::skill_casts::CastPacket::AtPoint { unit_type: d2_gs::monsters::UNIT_MONSTER, unit_id, skill, x, y, queued, .. }) => {
                self.monsters.apply_cast_update(
                    d2_gs::monsters::ServerUnitId(*unit_id),
                    d2_gs::monsters::Aim::Point(d2_gs::d2gs::Position { x: *x, y: *y }),
                    // The 0x4D skill field is 32 bits; a value above u16 names no skill row (no state, table SQ).
                    u16::try_from(*skill).unwrap_or(u16::MAX),
                    *queued,
                );
            }
            WorldEvent::QuestInfo(info) => {
                use d2_gs::quest_record::NPC_RECORD_UNIT_TYPE;
                let player = info.player_record();
                if player.is_some() || info.unit_type == NPC_RECORD_UNIT_TYPE {
                    self.npc_menu_record = Some(info.record.clone());
                }
                if let Some(record) = player {
                    self.quest_record = Some(record.clone());
                    // its place in the ordered quest feed (collide: a 0x5D is applied with the record it followed)
                    self.quests.on_player_record(record);
                }
            }
            // 0x27: the quest texts the NPC offers; the NPC menu reads the same message in play.rs.
            WorldEvent::NpcInfo(info) => self.quest_texts.on_npc_info(info),
            WorldEvent::QuestLogStatus(status) => self.quests.on_log_status(status),
            WorldEvent::QuestStatus(message) => self.quests.on_status(message),
            WorldEvent::QuestValues(values) => self.quests.on_values(values),
            WorldEvent::GameQuestFlags(record) => self.quests.on_game_flags(record),
            WorldEvent::SkillHotkey(packet) => {
                self.hotkeys.apply(packet);
            }
            WorldEvent::Pet(packet) => {
                self.pets.apply(packet);
                self.ally_life.apply(packet); // A party member's 0x7F life
            }
            // The body can be revealed without its owner. Both fresh and
            // existing bodies use 0x74, independently of the 0x8E pickup.
            WorldEvent::Motion(d2_gs::movement::ServerMotion::Corpse { player_message: true, corpse, .. }) => {
                self.visible_peers.remove(corpse);
            }
            WorldEvent::Roster(packet) => {
                if let d2_gs::party_roster::RosterPacket::Left { player } = packet {
                    self.ally_life.remove(*player);
                    if self.player_id == Some(*player) {
                        self.resistance.bind_tiger_assignment(None);
                    } else {
                        self.forget_peer(*player);
                    }
                }
                self.party.apply(packet);
            }
            WorldEvent::Room(room) => self.area.on_room(room),
            WorldEvent::UnloadComplete => {
                self.resistance.tiger_unload();
                self.forget_visible_peers();
                self.vitals18 = None;
                self.hud.clear_potion_previews();
                self.position = None;
                self.area.reset();
                self.stash_object.reset_act();
                self.waypoints.reset_act();
            }
            WorldEvent::WaypointMenu(menu) => {
                if let Err(why) = self.waypoints.on_menu(menu) {
                    eprintln!("waypoints: menu on object {} refused: {why:?}", menu.object);
                }
            }
            WorldEvent::ActLoaded { act, area, .. } => {
                self.vitals18 = None;
                self.hud.clear_potion_previews();
                self.position = None;
                if self.monsters.act().is_some() {
                    self.pets.retire_aim_assignments();
                    self.forget_visible_peers();
                }
                self.monsters.reset_act(*act);
                self.stash_object.reset_act();
                self.quest_texts.reset_act();
                self.waypoints.reset_act();
                self.area.on_act_load(*area);
                self.items.reset_ground();
                self.resistance.act_loaded();
            }
            WorldEvent::UnitState(message) => {
                self.resistance.on_state_message(message);
                if message.len() >= 7 && message[0] == 0xA9 && message[1] == 0 {
                    let unit_id = u32::from_le_bytes([message[2], message[3], message[4], message[5]]);
                    if self.player_id == Some(unit_id) {
                        match message[6] {
                            STATE_HEALTHPOT => {
                                self.hud.potion_life_pct = None;
                                self.hud.potion_life_target = None;
                            }
                            STATE_MANAPOT => {
                                self.hud.potion_mana_pct = None;
                                self.hud.potion_mana_target = None;
                            }
                            _ => {}
                        }
                    }
                }
            }
            WorldEvent::PlayerAssigned { id, name, class, position } => {
                let end = name
                    .iter()
                    .position(|&byte| byte == 0)
                    .unwrap_or(name.len());
                // The first local player id lasts for the game. A later 0x59 with the same name and
                // a different id can be a corpse after rejoining. Keep the original player, skill owner and HUD.
                let local_name = name[..end].eq_ignore_ascii_case(self.character.as_bytes());
                let own_corpse = self.player_id.is_some_and(|first| first != *id);
                if local_name {
                    self.visible_peers.remove(id);
                } else if self.player_id != Some(*id) {
                    self.visible_peers.insert(*id);
                }
                if own_corpse && local_name {
                    eprintln!("world: 0x59 unit {id} with the local name is the local player's corpse (the player stays unit {:?})", self.player_id);
                } else if local_name {
                    if self.player_id != Some(*id) || self.hud.class != Some(*class) {
                        self.vitals18 = None;
                        self.hud.clear_potion_previews();
                        let previous = self.hud.skill_owner;
                        if previous.is_some() {
                            // Keep pre-assignment join stats only for the first owner.
                            self.hud = PlayerHud { character_name: self.character.clone(), ..Default::default() };
                            self.skills = d2_gs::skill_packets::LocalSkills::new();
                            self.levitation_removed = false;
                            self.hotkeys.reset();
                            self.items.retire_local_inventory();
                        }
                        self.hud.skill_owner = Some(SkillOwner {
                            unit: *id,
                            generation: previous.map_or(1, |owner| owner.generation + 1),
                        });
                        self.hud.clear_hands();
                        self.inactive_hands = [None; 2];
                        self.hand_join_complete = false;
                        if previous.is_some() {
                            self.pending_exp_gain = 0;
                            self.resistance.retire_local_states();
                        }
                        self.sheet_hammer_hands = [false; 2];
                    }
                    self.player_id = Some(*id);
                    self.skills.set_player(*id, *class);
                    self.position = Some(*position);
                    self.items.set_player(*id);
                    self.resistance.player_assigned(*id);
                    let tiger_owner = self.hud.skill_owner.filter(|_| *class == 6)
                        .map(|owner| (owner.unit, owner.generation));
                    self.resistance.bind_tiger_assignment(tiger_owner);
                    self.hud.class = Some(*class);
                    self.party.set_local(*id);
                } else if self.player_id == Some(*id) {
                    self.resistance.bind_tiger_assignment(None);
                }
            }
            WorldEvent::WalkVerified { position, stamina, .. } if self.player_id.is_some() => {
                self.position = Some(*position);
                self.hud.stamina = Some(u32::from(*stamina));
                self.hud.stamina_q8[0] = Some(u32::from(*stamina) << 8);
            }
            // The first 0x04 after the local 0x59 without a 0x94 proves a newbie join: no class skill learned
            // (d2_gs::skill_packets module note).
            WorldEvent::LoadComplete => {
                let first_join_load = !self.hand_join_complete && self.player_id.is_some();
                self.hand_join_complete |= self.player_id.is_some();
                // D2GS sends saved join XP in 1..=0xFFFE as 0x1A/0x1B deltas from zero; anchor them once initial load completes.
                if first_join_load
                    && exp_tracking_on()
                    && !self.hud.attributes.contains_key(&13)
                    && self.pending_exp_gain > 0
                {
                    let pending = std::mem::take(&mut self.pending_exp_gain);
                    self.hud.attributes.insert(13, pending);
                }
                self.settle_pending_experience();
                self.items.confirm_inventory_loaded();
                if self.skills.on_load_complete() {
                    eprintln!("skills: new character, no skill learned (no skill list before the load completed)");
                }
            }
            WorldEvent::Position { unit_type: 0, id, position } if self.player_id == Some(*id) => {
                self.local_reassign = self.local_reassign.wrapping_add(1);
                self.position = Some(*position);
            }
            // A monster's 0x15 reassign places it (`MonsterRegistry::apply_position`).
            WorldEvent::Position { unit_type: 1, id, position } => {
                self.monsters.apply_position(d2_gs::monsters::ServerUnitId(*id), *position);
            }
            WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::VitalsPrediction(_)) => {
                if let Some(v) = placed_vitals18(event, self.player_id, self.position) {
                    let potion_life = (v.life > 0 && v.potion_life > 0).then_some(v.potion_life.min(100));
                    let potion_mana = (v.potion_mana > 0).then_some(v.potion_mana.min(100));
                    self.apply_vitals(v.life, v.mana, v.stamina, d2_gs::d2gs::Position { x: v.x, y: v.y });
                    self.hud.potion_life_pct = potion_life;
                    self.hud.potion_mana_pct = potion_mana;
                    self.hud.potion_life_target = None;
                    self.hud.potion_mana_target = None;
                    self.vitals18 = Some(v.clone());
                }
            }
            WorldEvent::Vitals {
                life,
                mana,
                stamina,
                position,
            } => {
                self.apply_vitals(*life, *mana, *stamina, *position);
            }
            WorldEvent::ExperienceGain(gain) => {
                // Without a total, gains wait for stat 13 or until they count from 0 (`gains_count_from_zero`).
                if let Some(&total) = self.hud.attributes.get(&13) {
                    self.hud.attributes.insert(13, total.saturating_add(*gain));
                } else {
                    self.pending_exp_gain = self.pending_exp_gain.saturating_add(*gain);
                    self.settle_pending_experience();
                }
            }
            WorldEvent::Attribute { .. } | WorldEvent::WideAttribute { .. } => {
                if !event.attribute().is_some_and(|(id, raw)| self.apply_attribute(id, raw)) {
                    return;
                }
            }
            WorldEvent::SkillSelected {
                unit_type: 0,
                id,
                hand,
                skill,
                source,
            } if self.player_id == Some(*id) => {
                // Classic 1.14d D2GS uses 0xFFFFFFFF (`u32::MAX`) for player-owned skills, and
                // zero-initialized owner flags (`0`) on freshly created characters; valid item
                // GUIDs are never 0. `u16::MAX` represents an unassigned hand.
                let selected = (*skill != u16::MAX).then_some(*skill);
                let owner = selected.and_then(|_| (!matches!(*source, 0 | u32::MAX)).then_some(*source));
                match hand {
                    0 => {
                        self.hud.right_skill = selected;
                        self.hud.right_skill_source = owner;
                        self.sheet_hammer_hands[1] = owner.is_none() && selected == Some(crate::character_damage::BLESSED_HAMMER);
                    }
                    1 => {
                        self.hud.left_skill = selected;
                        self.hud.left_skill_source = owner;
                        self.sheet_hammer_hands[0] = owner.is_none() && selected == Some(crate::character_damage::BLESSED_HAMMER);
                    }
                    _ => {}
                }
            },
            _ => {}
        }
        if let Some(observer) = &mut self.tiger_overlay
            && let Some((previous, current)) = observer.observe(&self.resistance)
        {
            eprintln!("Tiger Strike caster overlay: {previous:?} -> {current:?}");
        }
    }
}
