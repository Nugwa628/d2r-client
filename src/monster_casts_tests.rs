//! Two-act regression for monster casts on the 1.14d wire.
//!
//! Monster skills target a unit (`0x4C`) or a point (`0x4D`). Relocation (`0x15`) places the
//! monster immediately. These tests run frames through the decoder, world and wire step and check
//! the cast mode, overlay, projectile, sounds, mount link and placement.
//!
//! They read the installed game files (`D2R_GAME_FILES`, `gamefiles::require`) and fail without them.

use d2_gs::d2gs::{decode_world_typed, Position, WorldEvent};
use d2_gs::monsters::{mode, Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId, UNIT_MONSTER};
use d2_gs::skill_casts::CastPacket;

use crate::monster_view::{ActorInput, ActorSync};
use crate::world_feed::{UnitCommand, WorldFeed};
use crate::monsters::{STATE_ATTACHED, STATE_SOURCEUNIT};

/// itemstatcost `sourceunittype` / `sourceunitid` (the owner stats of state 98).
const STAT_SOURCE_TYPE: u16 = 353;
const STAT_SOURCE_ID: u16 = 354;
use crate::play::monster_sounds::{MonsterSounds, MonsterSoundTables};
use crate::trap::{monster_cast_overlay_fact, monster_projectile_fact, MonsterProjectileKind};
use crate::wire::Wire;
use crate::world::ClientWorld;

const IMP1: u16 = 492; // monstats imp1
const SIEGEBEAST: u16 = 442; // monstats siegebeast2
const FALLEN1: u16 = 19;
const SHAMAN1: u16 = 58; // fallenshaman1
const PLAYER: u32 = 7;

struct Session {
    world: ClientWorld,
    wire: Wire,
    sounds: MonsterSounds,
    tables: &'static MonsterSoundTables,
    now: u64,
}

impl Session {
    fn new(act: u8) -> Self {
        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::ActLoaded { act, area: if act == 4 { 111 } else { 3 }, seed: 1 });
        world.apply(&WorldEvent::PlayerAssigned { id: PLAYER, class: 1, name: b"Sage".to_vec(), position: Position { x: 90, y: 100 } });
        let tables = MonsterSoundTables::installed().expect("installed monster sound tables");
        Self { world, wire: Wire::default(), sounds: MonsterSounds::default(), tables, now: 1000 }
    }

    fn spawn(&mut self, id: u32, class: u16, x: u16, y: u16) {
        let assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(id),
            class: MonsterClassId(class),
            position: Position { x, y },
            life: Life128(128),
            bits: vec![mode::NEUTRAL],
        }));
        self.world.apply(&assign);
        let class_id = self.world.monsters.get(ServerUnitId(id)).and_then(|u| u.class.id.clone());
        assert!(class_id.is_some(), "class {class} resolves in the installed catalog");
    }

    /// One frame as the play loop handles it: decode, world, wire step, then the monster sounds of the applied event.
    /// Returns the decoded event and the sound names.
    fn frame(&mut self, bytes: &[u8]) -> (WorldEvent, Vec<String>) {
        self.now += 40;
        let (event, used) = decode_world_typed(bytes).expect("decodes").expect("complete frame");
        assert_eq!(used, bytes.len(), "frame {:02x} width", bytes[0]);
        self.world.apply(&event);
        assert_eq!(self.wire.session_step(&mut self.world, &event, bytes, self.now), None);
        let cues = self.sounds.decide(self.tables, &self.world.monsters, self.now, &event);
        (event, cues.into_iter().map(|c| c.sound).collect())
    }

    fn mode(&self, id: u32) -> u8 {
        self.world.monsters.get(ServerUnitId(id)).expect("unit").mode
    }

    fn mount(&self, id: u32) -> Option<u32> {
        self.world.monsters.get(ServerUnitId(id)).expect("unit").mount.map(|(m, _)| m.0)
    }

    fn projectile(&self, event: &WorldEvent) -> Option<MonsterProjectileKind> {
        let monsters = &self.world.monsters;
        monster_projectile_fact(event, |id| monsters.get(id).map(|u| (u.class.id.as_deref(), u.position)), (Some(PLAYER), Some(Position { x: 90, y: 100 })))
            .map(|f| f.kind)
    }

    /// `0xA8` state with stat list (9-bit ids, the installed send widths, 0x1FF end).
    fn set_state(&self, unit_id: u32, state: u8, stats: &[(u16, i32)]) -> Vec<u8> {
        let mut fields: Vec<(u32, u8)> = Vec::new();
        for &(stat, value) in stats {
            let w = self.world.resistance.send_width(stat).unwrap_or_else(|| panic!("send width of stat {stat}"));
            fields.push((u32::from(stat), 9));
            if w.param_bits > 0 {
                fields.push((0, w.param_bits));
            }
            fields.push((value as u32, w.bits));
        }
        fields.push((0x1ff, 9));
        let bits: Vec<bool> = fields.iter().flat_map(|&(v, n)| (0..n).map(move |i| v >> i & 1 == 1)).collect();
        let mut body = vec![0u8; bits.len().div_ceil(8)];
        for (i, b) in bits.iter().enumerate() {
            body[i / 8] |= u8::from(*b) << (i % 8);
        }
        let mut msg = vec![0xa8, 1];
        msg.extend_from_slice(&unit_id.to_le_bytes());
        msg.extend([(8 + body.len()) as u8, state]);
        msg.extend(body);
        msg
    }
}

fn has(cues: &[String], name: &str) -> bool {
    cues.iter().any(|c| c.eq_ignore_ascii_case(name))
}

const HIRELING: ServerUnitId = ServerUnitId(81);
const TARGET: u32 = 82;

fn observer(class: u16) -> (Session, WorldFeed) {
    // No owner, equipment or pet update is needed to see the ordinary cast.
    let mut s = Session::new(0);
    s.spawn(HIRELING.0, class, 80, 100);
    s.spawn(TARGET, FALLEN1, 84, 100);
    let mut feed = WorldFeed::new();
    feed.sync(&s.world.monsters, s.now);
    feed.take_commands();
    (s, feed)
}

fn hireling_cast(skill: u16, point: bool, queued: bool) -> CastPacket {
    if point {
        CastPacket::AtPoint {
            queued, unit_type: UNIT_MONSTER, unit_id: HIRELING.0, skill: u32::from(skill), level: 1, x: 80, y: 95, item_effect: 0,
        }
    } else {
        CastPacket::OnUnit {
            queued, unit_type: UNIT_MONSTER, unit_id: HIRELING.0, skill, level: 1, target_type: UNIT_MONSTER, target_id: TARGET, item_effect: 0,
        }
    }
}

fn observe(s: &mut Session, feed: &mut WorldFeed, frame: &[u8]) {
    let (event, _) = s.frame(frame);
    feed.on_applied_event_at(&event, &s.world, s.now);
}

fn hireling_update(s: &Session, feed: &mut WorldFeed) -> ActorInput {
    feed.sync(&s.world.monsters, s.now);
    let commands = feed.take_commands();
    let [UnitCommand::Update(actor)] = commands.as_slice() else { panic!("expected one hireling update, got {commands:?}") };
    assert_eq!(actor.key.id, HIRELING);
    actor.clone()
}

#[cfg(feature = "world")]
fn host_token(actor: &ActorInput) -> u64 {
    use d2r_render::world_frame::WorldUnitCommand as C;
    let host = crate::world_feed::host_commands(vec![UnitCommand::Update(actor.clone())]);
    let [C::Update(unit)] = host.as_slice() else { panic!("expected one host update") };
    assert_eq!((unit.monmode, unit.skill), (actor.mode, actor.cast.map(|c| c.0)));
    assert_eq!(unit.facing, actor.aim_direction.map(d2_gs::monsters::direction_angle));
    unit.mode_token
}

fn check_observer_casts(class: u16, skills: &[(u16, u8)]) {
    let (mut s, mut feed) = observer(class);
    let mut previous: Option<ActorInput> = None;
    for &(skill, expected) in skills {
        for point in [false, true] {
            let revision = s.world.monsters.revision();
            let aim = s.world.monsters.get(HIRELING).unwrap().aim;
            observe(&mut s, &mut feed, &hireling_cast(skill, point, true).encode());
            feed.sync(&s.world.monsters, s.now);
            assert_eq!(s.world.monsters.revision(), revision, "queued class {class}, skill {skill}");
            assert_eq!(s.world.monsters.get(HIRELING).unwrap().aim, aim);
            assert!(feed.take_commands().is_empty());

            observe(&mut s, &mut feed, &hireling_cast(skill, point, false).encode());
            let actor = hireling_update(&s, &mut feed);
            assert_eq!((actor.mode, actor.cast), (expected, Some((skill, revision + 1))), "class {class}, skill {skill}, point={point}");
            assert_ne!(s.world.monsters.get(HIRELING).unwrap().aim, aim);
            assert!(actor.aim_direction.is_some());
            if let Some(before) = &previous {
                assert_eq!(actor.key, before.key);
                assert_ne!(actor.aim_direction, before.aim_direction);
                // Even a different skill can continue the same ordinary mode.
                let continued = expected == before.mode && expected != mode::SEQUENCE;
                assert_eq!(actor.mode_started_ms, if continued { before.mode_started_ms } else { s.now }, "class {class}, skill {skill}");
                #[cfg(feature = "world")]
                assert_eq!(host_token(&actor) == host_token(before), continued, "class {class}, skill {skill}");
            } else {
                assert_eq!(actor.mode_started_ms, s.now);
            }
            previous = Some(actor);
        }
    }
}

#[test]
fn iron_wolf_observer_casts_turn_without_rewinding_sc_and_restart_inferno() {
    use mode::{CAST, SEQUENCE};
    check_observer_casts(359, &[
        (38, CAST), (40, CAST), (45, CAST), (47, CAST), (49, CAST), (55, CAST), (41, SEQUENCE),
        (36, CAST), (42, CAST), (52, CAST), (60, CAST),
    ]);
}

#[test]
fn act1_rogue_observer_casts_share_the_bow_attack() {
    use mode::ATTACK1;
    check_observer_casts(271, &[(7, ATTACK1), (8, ATTACK1), (11, ATTACK1), (16, ATTACK1), (31, ATTACK1), (336, ATTACK1)]);
}

#[test]
fn act2_jab_requires_its_own_confirmed_owner_and_target() {
    let (mut s, mut feed) = observer(338);
    assert_eq!(crate::monster_skill_modes::cast_mode(Some("act2hire"), 10), mode::SEQUENCE);
    let revision = s.world.monsters.revision();
    for point in [false, true] {
        observe(&mut s, &mut feed, &hireling_cast(10, point, false).encode());
        feed.sync(&s.world.monsters, s.now);
        let unit = s.world.monsters.get(HIRELING).unwrap();
        assert_eq!((unit.mode, unit.cast, unit.aim), (mode::NEUTRAL, None, None));
        assert_eq!(s.world.monsters.revision(), revision);
        assert!(feed.take_commands().is_empty());
    }
}

#[test]
fn act5_observer_casts_use_their_own_stance_and_legacy_bash_stun_mode() {
    use mode::{ATTACK1, ATTACK2};
    check_observer_casts(561, &[(126, ATTACK2), (139, ATTACK2), (146, ATTACK1), (126, ATTACK2)]);
    check_observer_casts(560, &[(147, ATTACK1), (137, ATTACK2), (147, ATTACK1)]);
}

#[test]
fn iron_wolf_ordinary_actions_clear_cast_and_batched_mode_changes_restart_sc() {
    let (mut s, mut feed) = observer(359);
    let fire_ball = hireling_cast(47, false, false).encode();
    observe(&mut s, &mut feed, &fire_ball);
    let first = hireling_update(&s, &mut feed);
    assert_eq!(first.mode, mode::CAST);

    // An ordinary SC action carries no skill event, even immediately after a spell.
    observe(&mut s, &mut feed, &[0x69, 81, 0, 0, 0, 4, 80, 0, 100, 0, 0, 0]);
    let action = hireling_update(&s, &mut feed);
    assert_eq!((action.mode, action.cast, action.mode_started_ms), (mode::CAST, None, first.mode_started_ms));
    #[cfg(feature = "world")]
    assert_eq!(host_token(&action), host_token(&first));

    observe(&mut s, &mut feed, &fire_ball);
    let mut before = hireling_update(&s, &mut feed);
    assert_eq!(before.mode_started_ms, first.mode_started_ms);
    assert_eq!(before.cast, Some((47, s.world.monsters.revision())));
    #[cfg(feature = "world")]
    assert_eq!(host_token(&before), host_token(&first));

    // The host never sees the intervening stop or A1. Both still end the old SC.
    let stop = [0x6d, 81, 0, 0, 0, 80, 0, 100, 0, 128];
    let attack = [0x69, 81, 0, 0, 0, 11, 80, 0, 100, 0, 0, 0];
    for (frame, intermediate) in [(stop.as_slice(), mode::NEUTRAL), (attack.as_slice(), mode::ATTACK1)] {
        observe(&mut s, &mut feed, frame);
        let unit = s.world.monsters.get(HIRELING).unwrap();
        assert_eq!((unit.mode, unit.cast), (intermediate, None));
        observe(&mut s, &mut feed, &fire_ball);
        let after = hireling_update(&s, &mut feed);
        assert_eq!((after.mode, after.mode_started_ms), (mode::CAST, s.now));
        assert_eq!(after.cast, Some((47, s.world.monsters.revision())));
        assert_ne!(after.mode_started_ms, before.mode_started_ms);
        #[cfg(feature = "world")]
        assert_ne!(host_token(&after), host_token(&before));
        before = after;
    }
}

#[test]
fn hireling_invalid_casts_do_not_interrupt_a_sequence_or_animate_a_dead_caster() {
    let (mut s, mut feed) = observer(359);
    observe(&mut s, &mut feed, &hireling_cast(41, false, false).encode());
    let opening = hireling_update(&s, &mut feed);
    let revision = s.world.monsters.revision();
    let aim = s.world.monsters.get(HIRELING).unwrap().aim;
    let wide = CastPacket::AtPoint {
        queued: false, unit_type: UNIT_MONSTER, unit_id: HIRELING.0, skill: 0x1_0000 + 47, level: 1, x: 80, y: 95, item_effect: 0,
    };
    for invalid in [wide, hireling_cast(u16::MAX, false, false), hireling_cast(47, true, true), hireling_cast(45, false, true)] {
        observe(&mut s, &mut feed, &invalid.encode());
        feed.sync(&s.world.monsters, s.now);
        assert_eq!(s.world.monsters.revision(), revision);
        assert_eq!(s.world.monsters.get(HIRELING).unwrap().aim, aim);
        assert_eq!(feed.actors().get(opening.key), Some(&opening));
        assert!(feed.take_commands().is_empty());
    }
    observe(&mut s, &mut feed, &[0x69, 81, 0, 0, 0, 8, 80, 0, 100, 0, 0, 0]);
    assert_eq!(hireling_update(&s, &mut feed).mode, mode::DEATH);
    observe(&mut s, &mut feed, &hireling_cast(47, true, false).encode());
    feed.sync(&s.world.monsters, s.now);
    assert!(feed.take_commands().is_empty());
    assert_eq!(s.mode(HIRELING.0), mode::DEATH);

    // A non-hireling still takes Fire Ball's ordinary monanim.
    s.frame(&[0x4d, UNIT_MONSTER, 82, 0, 0, 0, 47, 0, 0, 0, 1, 80, 0, 95, 0, 0, 0]);
    assert_eq!(s.mode(TARGET), mode::SEQUENCE);
}

/// Act V mount and jump-off. One `0x4C` Imp Teleport (330) onto the
/// Siege Beast, `0x15` onto its cell, states 98 / 143; the beast's death, one `0x4D` 330 to a free cell, `0x15`
/// there, states off. Then an imp Fire Missile (299) `0x4D` at the player.
#[test]
fn act5_imp_mount_and_jump_off_from_cast_messages() {
    const IMP: u32 = 0x40;
    const BEAST: u32 = 0x41;
    let mut s = Session::new(4);
    s.spawn(BEAST, SIEGEBEAST, 0x6a, 0x64);
    s.spawn(IMP, IMP1, 0x60, 0x64);
    let mut view = ActorSync::new();
    view.sync(&s.world.monsters, s.now);

    // Mount: 0x4C 330 on the beast.
    let (cast, cues) = s.frame(&[0x4c, 0x01, 0x40, 0, 0, 0, 0x4a, 0x01, 0x01, 0x01, 0x41, 0, 0, 0, 0, 0]);
    assert_eq!(s.mode(IMP), mode::SKILL1, "Imp Teleport plays the imp's S1 (monstats Skill1 mode)");
    assert_eq!(s.world.monsters.get(ServerUnitId(IMP)).unwrap().cast.map(|c| c.0), Some(330));
    assert_eq!(monster_cast_overlay_fact(&cast), Some((IMP, 330)), "the cast overlay fact (skills.txt castoverlay)");
    assert_eq!(s.projectile(&cast), Some(MonsterProjectileKind::SkillCast { skill: 330, level: 1 }));
    assert!(has(&cues, "imp_attack_1"), "S1 entry plays monsounds imp Skill1: {cues:?}");
    assert!(has(&cues, "sorceress_teleport"), "skills.txt 330 stsound: {cues:?}");
    view.sync(&s.world.monsters, s.now);
    let imp_actor = view.actors().find(|a| a.key.id == ServerUnitId(IMP)).expect("imp actor");
    assert_eq!((imp_actor.mode, imp_actor.cast.map(|c| c.0)), (mode::SKILL1, Some(330)));

    let beast_owner = s.set_state(BEAST, STATE_SOURCEUNIT as u8, &[(STAT_SOURCE_TYPE, 1), (STAT_SOURCE_ID, IMP as i32)]);
    s.frame(&beast_owner);
    let (_, cues) = s.frame(&[0x15, 0x01, 0x40, 0, 0, 0, 0x6a, 0, 0x64, 0, 0x01]);
    assert!(cues.is_empty(), "a relocation makes no sound: {cues:?}");
    let imp = s.world.monsters.get(ServerUnitId(IMP)).unwrap();
    assert_eq!((imp.position, imp.destination), (Position { x: 0x6a, y: 0x64 }, None), "0x15 places, no walk");
    view.sync(&s.world.monsters, s.now);
    let imp_actor = view.actors().find(|a| a.key.id == ServerUnitId(IMP)).unwrap();
    assert!(imp_actor.path.is_none(), "no path toward the relocation");
    assert_eq!(imp_actor.drawn(s.now + 500), [f32::from(0x6a_u16), f32::from(0x64_u16)]);

    let imp_owner = s.set_state(IMP, STATE_SOURCEUNIT as u8, &[(STAT_SOURCE_TYPE, 1), (STAT_SOURCE_ID, BEAST as i32)]);
    s.frame(&imp_owner);
    assert_eq!(s.mount(IMP), None, "no seat before 143");
    s.frame(&[0xa7, 0x01, 0x40, 0, 0, 0, STATE_ATTACHED as u8]);
    assert_eq!(s.mount(IMP), Some(BEAST), "the imp rides the beast after 143");
    assert_eq!(s.mount(BEAST), None);
    view.sync(&s.world.monsters, s.now);
    let imp_actor = view.actors().find(|a| a.key.id == ServerUnitId(IMP)).unwrap();
    assert_eq!(imp_actor.mount.map(|m| m.0), Some(BEAST));

    // Jump-off: the beast dies, one 0x4D 330 to a free cell, 0x15 there, states off.
    // The fight lasts seconds; a repeat of the same cue within 250 ms is one sound (`MonsterSounds` dedupe).
    s.now += 3000;
    s.frame(&[0x69, 0x41, 0, 0, 0, 0x08, 0x6a, 0, 0x64, 0, 0, 0]);
    let (cast, cues) = s.frame(&[0x4d, 0x01, 0x40, 0, 0, 0, 0x4a, 0x01, 0, 0, 0x01, 0x6a, 0, 0x64, 0, 0, 0]);
    assert_eq!(s.mode(IMP), mode::SKILL1);
    assert_eq!(monster_cast_overlay_fact(&cast), Some((IMP, 330)));
    assert_eq!(s.projectile(&cast), Some(MonsterProjectileKind::SkillCast { skill: 330, level: 1 }));
    assert!(has(&cues, "imp_attack_1") && has(&cues, "sorceress_teleport"), "jump-off cast sounds: {cues:?}");
    s.frame(&[0xa9, 0x01, 0x41, 0, 0, 0, STATE_SOURCEUNIT as u8]);
    s.frame(&[0x15, 0x01, 0x40, 0, 0, 0, 0x69, 0, 0x63, 0, 0x01]);
    s.frame(&[0xa9, 0x01, 0x40, 0, 0, 0, STATE_SOURCEUNIT as u8]);
    s.frame(&[0xa9, 0x01, 0x40, 0, 0, 0, STATE_ATTACHED as u8]);
    let imp = s.world.monsters.get(ServerUnitId(IMP)).unwrap();
    assert_eq!((imp.mount, imp.rode), (None, true), "unseated, and the cleared link is kept for the view");
    assert_eq!((imp.position, imp.destination), (Position { x: 0x69, y: 0x63 }, None));
    s.now += 2000;
    view.sync(&s.world.monsters, s.now);
    let imp_actor = view.actors().find(|a| a.key.id == ServerUnitId(IMP)).unwrap();
    assert_eq!(imp_actor.mount, None);
    assert!(imp_actor.path.is_none());
    assert_eq!(imp_actor.drawn(s.now), [f32::from(0x69_u16), f32::from(0x63_u16)], "the imp stands on its landing cell");

    // Imp Fire Missile (299) at the player: A1, the Attack1 voice, the missile travel sound and a missile.
    let (cast, cues) = s.frame(&[0x4d, 0x01, 0x40, 0, 0, 0, 0x2b, 0x01, 0, 0, 0x01, 90, 0, 100, 0, 0, 0]);
    assert_eq!(s.mode(IMP), mode::ATTACK1, "skills.txt 299 monanim A1");
    assert_eq!(monster_cast_overlay_fact(&cast), Some((IMP, 299)));
    assert_eq!(s.projectile(&cast), Some(MonsterProjectileKind::SkillCast { skill: 299, level: 1 }));
    assert!(has(&cues, "imp_cast"), "A1 entry plays monsounds imp Attack1: {cues:?}");
    assert!(has(&cues, "imp_missile_1"), "impmiss21 TravelSound: {cues:?}");
    assert_eq!(cues.iter().filter(|c| c.eq_ignore_ascii_case("imp_missile_1")).count(), 1, "one travel sound: {cues:?}");
}

/// Act I: Fallen Shaman Resurrect (181, `0x4C` on a dead Fallen) and Fire (160, `0x4D` at the player). Both play the
/// SQ sequence. SQ has no mode-entry sound, so only the skill sounds play.
#[test]
fn act1_fallen_shaman_casts_from_cast_messages() {
    const SHAMAN: u32 = 0x50;
    const FALLEN: u32 = 0x51;
    let mut s = Session::new(0);
    s.spawn(SHAMAN, SHAMAN1, 80, 100);
    s.spawn(FALLEN, FALLEN1, 84, 100);
    s.frame(&[0x69, 0x51, 0, 0, 0, 0x09, 84, 0, 100, 0, 0, 0]);

    let (cast, cues) = s.frame(&[0x4c, 0x01, 0x50, 0, 0, 0, 0xb5, 0x00, 0x01, 0x01, 0x51, 0, 0, 0, 0, 0]);
    let resurrect = crate::monster_skill_modes::cast_mode(Some("fallenshaman1"), 181);
    assert_eq!(resurrect, mode::SEQUENCE, "monstats fallenshaman Skill1 mode is the resurrect sequence");
    assert_eq!(s.mode(SHAMAN), mode::SEQUENCE);
    assert_eq!(monster_cast_overlay_fact(&cast), Some((SHAMAN, 181)), "skills.txt 181 castoverlay");
    assert!(has(&cues, "fallenshaman_resurrect_cast"), "skills.txt 181 stsound: {cues:?}");
    assert_eq!(cues.iter().filter(|c| c.eq_ignore_ascii_case("fallenshaman_resurrect_cast")).count(), 1, "{cues:?}");

    let (cast, cues) = s.frame(&[0x4d, 0x01, 0x50, 0, 0, 0, 0xa0, 0, 0, 0, 0x01, 90, 0, 100, 0, 0, 0]);
    assert_eq!(s.mode(SHAMAN), crate::monster_skill_modes::cast_mode(Some("fallenshaman1"), 160));
    assert_eq!(monster_cast_overlay_fact(&cast), Some((SHAMAN, 160)));
    assert_eq!(s.projectile(&cast), Some(MonsterProjectileKind::SkillCast { skill: 160, level: 1 }));
    assert!(has(&cues, "monster_fireball"), "shafire1 TravelSound: {cues:?}");
    assert!(!has(&cues, "fallenshaman_resurrect_cast"), "Fire has no Resurrect voice: {cues:?}");
}

/// For Imp Fire Missile (299, srvdofunc 132, `0x4D`), add the caster's zero-based position in
/// the monstats `BaseId` / `NextInClass` chain to `srvmissilea`. Imp1 through imp5 use impmiss21
/// through impmiss25, matching the `MissA1` rows for `0x6C` ATTACK1. Imp6 through imp8 use skill
/// 356 with no srvdofunc and `srvmissile` impmiss21. Fallen Shaman Fire (160, srvdofunc 85)
/// still selects shafire1 through shafire5.
#[test]
fn act5_imp_fire_missile_is_the_class_missile_on_the_wire() {
    let mut s = Session::new(4);
    let tables = s.tables;
    for (n, class) in (1u16..=5).zip(IMP1..=IMP1 + 4) {
        let id = 0x60 + u32::from(n);
        s.spawn(id, class, 0x60 + n, 0x64);
        let monstats = s.world.monsters.get(ServerUnitId(id)).and_then(|u| u.class.id.clone()).expect("monstats id");
        assert_eq!(monstats, format!("imp{n}"), "class {class}");
        let want = format!("impmiss2{n}");
        assert_eq!(tables.skill_missile(299, Some(&monstats)), Some(want.as_str()), "0x4D 299 of {monstats}");
        assert_eq!(tables.ranged_missile(&monstats, mode::ATTACK1), Some(want.as_str()), "0x6C ATTACK1 MissA1 of {monstats}");
        s.now += 1000;
        let [a, b, c, d] = id.to_le_bytes();
        let (cast, cues) = s.frame(&[0x4d, 0x01, a, b, c, d, 0x2b, 0x01, 0, 0, 0x01, 90, 0, 100, 0, 0, 0]);
        assert_eq!(s.projectile(&cast), Some(MonsterProjectileKind::SkillCast { skill: 299, level: 1 }));
        assert_eq!(s.mode(id), mode::ATTACK1, "skills.txt 299 monanim A1");
        assert!(has(&cues, "imp_missile_1"), "{want} TravelSound: {cues:?}");
    }
    for (monstats, chain) in [("imp6", 5), ("imp7", 6), ("imp8", 7)] {
        assert_eq!(tables.skill_missile(356, Some(monstats)), Some("impmiss21"), "356 of {monstats} (chain {chain}) is not chained");
    }
    for n in 1..=5 {
        let monstats = format!("fallenshaman{n}");
        assert_eq!(tables.skill_missile(160, Some(&monstats)), Some(format!("shafire{n}").as_str()), "160 of {monstats}");
    }
}
