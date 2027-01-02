use d2_gs::d2gs::{Position, decode_world};
use d2_gs::skill_packets::{SkillEntry, SkillPacket};
use d2_items::items::{BodyLoc, ItemAction, ItemFlags};

use super::*;
use crate::casts::CastGuard;

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/play/_hook_connected_skill_picker_tests.rs"));


#[cfg(windows)]
#[path = "full_bag_feedback.rs"]
mod full_bag_feedback;

// The hero death frame (gold pile, Dying, death voice) through the connected event handler.
#[cfg(all(windows, feature = "world"))]
#[path = "hero_death_order.rs"]
mod hero_death_order;

const SKILL: u16 = 36;

fn receive(world: &mut ClientWorld, packet: &[u8]) {
    let (event, consumed) = decode_world(packet).unwrap().unwrap();
    assert_eq!(consumed, packet.len());
    world.apply(&event);
}

fn assign(world: &mut ClientWorld, id: u32, class: u8, name: &[u8]) {
    world.apply(&WorldEvent::PlayerAssigned {
        id,
        class,
        name: name.into(),
        position: Position { x: 180, y: 200 },
    });
}

fn skills(world: &mut ClientWorld, id: u32, rank: u8) {
    receive(world, &SkillPacket::List {
        unit_id: id,
        entries: vec![SkillEntry { skill: SKILL, hard: rank }],
    }.encode());
}

fn hand_with_source(world: &mut ClientWorld, id: u32, left: bool, skill: u16, source: u32) {
    let mut packet = vec![0x23, 0];
    packet.extend(id.to_le_bytes());
    packet.push(u8::from(left));
    packet.extend(skill.to_le_bytes());
    packet.extend(source.to_le_bytes());
    receive(world, &packet);
}

fn hand(world: &mut ClientWorld, id: u32, left: bool, skill: u16) {
    hand_with_source(world, id, left, skill, u32::MAX);
}

#[test]
fn new_classic_realm_character_keeps_zero_source_starter_hands() {
    let casts = CastGuard::new(None);
    let mut world = join("NewSorc", 1);
    // Classic 1.14d D2GS sends 0x23 with source=0 (zero-initialized owner flags) on first join
    // of a freshly created character, without a 0x94 skill list before 0x04 LoadComplete.
    hand_with_source(&mut world, HERO, true, 0, 0);
    hand_with_source(&mut world, HERO, false, SKILL, 0);
    assert!(load(&mut world, &casts).is_empty());
    assert!(world.skills.new_character());

    let (hud, _) = starter_snapshot(&world);
    assert_eq!((hud.left_skill, hud.left_skill_source), (Some(0), None));
    assert_eq!((hud.right_skill, hud.right_skill_source), (Some(SKILL), None));

    // Switching right hand via a normal 0x23 (source=u32::MAX) keeps left Attack intact.
    hand(&mut world, HERO, false, 0);
    let (hud, _) = starter_snapshot(&world);
    assert_eq!((hud.left_skill, hud.left_skill_source), (Some(0), None));
    assert_eq!((hud.right_skill, hud.right_skill_source), (Some(0), None));

    // A non-zero item owner that is not an active charged item is still filtered out by joined_hud.
    hand_with_source(&mut world, HERO, false, SKILL, 0x1234);
    assert_eq!(world.hud.right_skill_source, Some(0x1234));
    assert_eq!(starter_snapshot(&world).0.right_skill, None);

    // An unassigned hand sentinel (u16::MAX) leaves the hand empty so LoadComplete requests a default.
    let mut empty_hands = join("EmptyHands", 1);
    hand_with_source(&mut empty_hands, HERO, true, u16::MAX, 0);
    hand_with_source(&mut empty_hands, HERO, false, u16::MAX, 0);
    assert_eq!(load(&mut empty_hands, &casts), [LEFT_ATTACK, right(0)]);
    assert_eq!(starter_snapshot(&empty_hands).0.own_hand_ids(), [None, None]);
}

fn hotkey(world: &mut ClientWorld, slot: u8, left: bool, skill: u16) {
    let mut packet = vec![0x7b, slot];
    let word = if left { skill | 0x8000 } else { skill };
    packet.extend(word.to_le_bytes());
    packet.extend(u32::MAX.to_le_bytes());
    receive(world, &packet);
}

#[test]
fn connected_skill_picker_publishes_server_confirmed_hands_ranks_and_slots() {
    let mut world = ClientWorld::new("Sage");
    skills(&mut world, 3, 4);
    hotkey(&mut world, 15, true, SKILL);
    let (hud, view) = connected_skills_snapshot(&world, None);
    assert!(hud.skill_owner.is_none() && view.is_none());
    assign(&mut world, 3, 1, b"sAgE\0");
    hand(&mut world, 3, true, SKILL);
    hand(&mut world, 3, false, 0);
    assign(&mut world, 9, 2, b"Other");
    hand(&mut world, 9, false, 42);

    let (hud, view) = connected_skills_snapshot(&world, None);
    let view = view.unwrap();
    assert_eq!((hud.left_skill, hud.right_skill), (Some(SKILL), Some(0)));
    assert_eq!((hud.left_skill_source, hud.right_skill_source), (None, None));
    assert_eq!(view.ranks, vec![(SKILL, 4)]);
    assert_eq!(view.selectable[0].id, SKILL);
    let key = view.hotkeys[15].unwrap();
    assert_eq!((key.skill, key.side, key.source), (SKILL, SkillSide::Left, None));
    assert!(selection_owner_is_current(&world, hud.skill_owner));
    assert!(!selection_owner_is_current(&world, None));

    assign(&mut world, 3, 1, b"Sage");
    assert_eq!(connected_skills_snapshot(&world, None), (hud, Some(view)));
}

#[test]
fn installed_native_warlock_points_and_bindings_follow_confirmations() {
    use d2_gs::d2r::{ALL_CAPABILITIES, REQUIRED_CAPABILITIES};

    d2r_assets::gamefiles::require();
    let rules = load_skill_requirements().unwrap();
    let native = SkillSession::new(true, ALL_CAPABILITIES);
    let view = |world: &ClientWorld| skills_view_for(world, Some(&rules), native).unwrap();
    let mut world = ClientWorld::new("Sage");
    assign(&mut world, HERO, 7, b"Sage");
    assert!(skills_view_for(&world, Some(&rules), native).is_none());
    world.apply(&WorldEvent::Attribute { id: 12, raw: 30 });
    world.apply(&WorldEvent::Attribute { id: 5, raw: 2 });
    let update = |world: &mut ClientWorld, skill, hard, bonus| {
        receive(world, &SkillPacket::Update { unit_type: 0, unit_id: HERO, skill, hard, bonus, remove: false }.encode());
    };
    receive(&mut world, &SkillPacket::List {
        unit_id: HERO,
        entries: vec![SkillEntry { skill: 379, hard: 1 }, SkillEntry { skill: 378, hard: 1 }],
    }.encode());
    for denied in [SkillSession::new(false, 0), SkillSession::new(true, REQUIRED_CAPABILITIES)] {
        assert!(skills_view_for(&world, Some(&rules), denied).is_none());
    }
    // A granted prerequisite is usable on its hand, but cannot unlock a tree node.
    update(&mut world, 377, 0, 3);
    let first = view(&world);
    assert!(first.selectable.iter().any(|s| s.id == 377));
    assert!(first.ranks.contains(&(378, 1)));
    assert!(!first.selectable.iter().any(|s| s.id == 378));
    assert!(!first.learnable.contains(&382));
    let req = rules.get(382).unwrap();
    assert_eq!(req.req_skills, [Some(379), Some(377), None]);
    assert!(world.skills.request_skill_point(382, req, 0).is_err());
    update(&mut world, 377, 1, 0);
    assert!(view(&world).learnable.contains(&382));
    let request = world.skills.request_skill_point(382, req, 1).unwrap();
    assert_eq!(request.encode(), [0x3b, 0x7e, 1]);
    let pending = view(&world);
    assert!(pending.learnable.is_empty());
    assert_eq!(pending.remaining, Some(2));
    assert!(!pending.selectable.iter().any(|s| s.id == 382));
    update(&mut world, 382, 1, 2);
    world.apply(&WorldEvent::Attribute { id: 5, raw: 1 });
    let learned = view(&world);
    assert_eq!(learned.remaining, Some(1));
    assert!(learned.ranks.contains(&(382, 1)) && learned.effective_ranks.contains(&(382, 3)));
    assert!(learned.selectable.iter().any(|s| s.id == 382));
    assert!(!learned.learnable.contains(&382), "the second rank requires level 31");
    world.apply(&WorldEvent::Attribute { id: 12, raw: 31 });
    assert!(view(&world).learnable.contains(&382));
    world.apply(&WorldEvent::Attribute { id: 12, raw: 99 });
    update(&mut world, 382, 20, 2);
    assert!(!view(&world).learnable.contains(&382));

    // Exercise the same 0x51 builder used for hover binds and saved slots, without a socket.
    for (skill, side, source, allowed) in [
        (382, SkillSide::Left, None, false),
        (378, SkillSide::Right, None, false),
        (382, SkillSide::Right, Some(ITEM), false),
        (379, SkillSide::Left, None, true),
        (382, SkillSide::Right, None, true),
    ] {
        let binding = presentation::SkillHotkey { skill, side, source };
        let mut submitted = false;
        let bound = Network::bind_hotkey(&mut world, Some(HERO), Some(&rules), native, 15, binding, false, |message| {
            let d2_gs::d2gs_messages::ClientMessage::BindHotkey(m) = message else { panic!("expected bind") };
            assert_eq!((m.skill, m.left, m.hotkey, m.item_id), (skill, side == SkillSide::Left, 15, u32::MAX));
            submitted = true;
            Ok::<(), &str>(())
        });
        assert_eq!((bound, submitted), (allowed, allowed));
    }
    hotkey(&mut world, 0, true, 382);
    hotkey(&mut world, 1, false, 378);
    hotkey(&mut world, 2, true, 379);
    hotkey(&mut world, 15, false, 382);
    let bound = view(&world);
    assert_eq!(&bound.hotkeys[..2], &[None, None]);
    assert_eq!(bound.hotkeys[2].map(|h| (h.skill, h.side)), Some((379, SkillSide::Left)));
    assert_eq!(bound.hotkeys[15].map(|h| (h.skill, h.side)), Some((382, SkillSide::Right)));
    assert_eq!(world.hud.right_skill, None);
    hand(&mut world, HERO, false, 382);
    assert_eq!(world.hud.right_skill, Some(382));
    assert_eq!(world.hotkeys.slots()[0].unwrap().skill, 382, "projection leaves confirmed state intact");
}

#[test]
fn connected_skill_picker_waits_for_replacement_weapon_set() {
    use d2_gs::ui_commands::{ActiveWeaponSet, ServerUiPacket, UiCommand};

    let mut world = ClientWorld::new("Sage");
    assign(&mut world, 3, 1, b"Sage");
    let mut ui = UiCommandGuard::new();
    ui.set_player(3);
    ui.set_expansion(true);
    ui.on_load_complete();
    ui.on_server_packet(ServerUiPacket::WeaponSwitch);
    assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::Second));
    assert_eq!(ui.request(UiCommand::SwapWeaponSets, 0), Ok(UiCommand::SwapWeaponSets));

    // The owner is replaced by a class change on the player's id;
    // a new id with the local name is the local corpse.
    assign(&mut world, 3, 2, b"Sage");
    ui.retire_weapon_set();
    ui.set_player(3);
    assert_eq!(ui.pending(), None);
    assert_eq!(ui.weapon_set(), None);
    assert!(!charged_skills::selection_is_current(&world, &ui, presentation::WeaponSet::Two));

    ui.on_load_complete();
    assert!(charged_skills::selection_is_current(&world, &ui, presentation::WeaponSet::One));
}

#[test]
fn connected_skill_picker_retires_previous_assignment_even_if_id_returns() {
    let mut world = ClientWorld::new("Sage");
    assign(&mut world, 3, 1, b"Sage");
    skills(&mut world, 3, 4);
    hotkey(&mut world, 0, false, SKILL);
    hand(&mut world, 3, false, SKILL);
    world.apply(&WorldEvent::Attribute { id: 5, raw: 2 });
    let before = connected_skills_snapshot(&world, None);
    let original = before.0.skill_owner;

    // Unit 8 with the local name is the local corpse. Its skill
    // list and hand are another unit's; the owner, hands, slots and attributes stay.
    assign(&mut world, 8, 1, b"Sage");
    skills(&mut world, 8, 1);
    hand(&mut world, 8, false, 0);
    assert_eq!(connected_skills_snapshot(&world, None), before);
    assert!(selection_owner_is_current(&world, original));

    // A class change on the player's id replaces the owner; the old one stays retired when the class returns.
    assign(&mut world, 3, 2, b"Sage");
    skills(&mut world, 3, 6);
    let (hud, view) = connected_skills_snapshot(&world, None);
    assert_eq!(hud.right_skill, None);
    assert_eq!(hud.attributes.get(&5), None);
    let view = view.unwrap();
    assert_eq!(view.ranks, vec![(SKILL, 6)]);
    assert!(view.hotkeys.iter().all(Option::is_none));
    assert!(!selection_owner_is_current(&world, original));

    assign(&mut world, 3, 1, b"Sage");
    skills(&mut world, 3, 1);
    hand(&mut world, 3, false, SKILL);
    let (hud, _) = connected_skills_snapshot(&world, None);
    assert_eq!(hud.right_skill, Some(SKILL));
    assert!(!selection_owner_is_current(&world, original));
    assert!(selection_owner_is_current(&world, hud.skill_owner));

    assign(&mut world, 3, 3, b"Sage");
    assert!(!selection_owner_is_current(&world, hud.skill_owner));
    assert!(connected_skills_snapshot(&world, None).1.is_none());
}

const HERO: u32 = 3;
const OTHER: u32 = 9;
const ITEM: u32 = 41;
const JOIN_ACT: [u8; 12] = [0x03, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0];

fn join(name: &str, class: u8) -> ClientWorld {
    let mut world = ClientWorld::new(name);
    receive(&mut world, &JOIN_ACT);
    let mut player = [0; 26];
    player[0] = 0x59;
    player[1..5].copy_from_slice(&HERO.to_le_bytes());
    player[5] = class;
    player[6..6 + name.len()].copy_from_slice(name.as_bytes());
    player[22..].copy_from_slice(&[180, 0, 200, 0]);
    receive(&mut world, &player);
    assert_eq!((world.player_id, world.hud.class), (Some(HERO), Some(class)));
    receive(&mut world, &[0x1d, 12, 1]); // Level one.
    receive(&mut world, &[0xaa, 0, HERO as u8, 0, 0, 0, 8, 0xff]); // Complete, empty local state list.
    world
}

// Author normal-quality 0x9D items using the same classic save widths as the connected decoder.
fn starter_item(world: &mut ClientWorld, owner: u32, staff: bool, action: ItemAction, slot: BodyLoc) {
    use crate::server_stats::ServerColumns;
    let ServerColumns::Classic { items, .. } = ServerColumns::from_env() else {
        panic!("starter equipment requires installed 1.14d item stat widths");
    };
    let mut bits = d2_items::stream::Writer::default();
    let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED | ItemFlags::START_ITEM;
    let mode = match action {
        ItemAction::Equip | ItemAction::WeaponSwitch => 1,
        ItemAction::Unequip => 4,
        _ => unreachable!(),
    };
    let code = if staff { *b"sst " } else { *b"jav " };
    for (value, width) in [
        (flags, 32), (101, 10), (mode, 3), (u32::from(slot.raw()), 4), (0, 11),
        (u32::from_le_bytes(code), 32), (0, 3), (1, 7), (2, 4), (0, 2),
    ] {
        bits.bits(u64::from(value), width);
    }
    let saved = |bits: &mut d2_items::stream::Writer, id: u16, value: i64| {
        let stat = items.get(id).unwrap();
        bits.bits_checked(u64::try_from(value + stat.save_add).unwrap(), stat.save_bits.into(), &stat.name).unwrap();
    };
    saved(&mut bits, 73, 8); // Maximum and current durability.
    saved(&mut bits, 72, 8);
    if staff {
        // Item save widths differ from the state-list send widths for the same stat.
        let single = items.get(107).unwrap();
        assert_eq!((single.name.as_str(), single.param_bits, single.save_bits, single.save_add), ("item_singleskill", 9, 3, 0));
        let sent = world.resistance.send_width(107).unwrap();
        assert_eq!((sent.param_bits, sent.bits), (9, 15));
        bits.bits(107, 9); // +1 Fire Bolt, owned by the character, without charges.
        bits.bits_checked(SKILL.into(), single.param_bits.into(), "skill").unwrap();
        saved(&mut bits, 107, 1);
    } else {
        bits.bits(12, 9); // Javelin stack.
    }
    bits.bits(511, 9);
    let data = bits.finish();
    let mut packet = vec![0x9d, action.raw(), (13 + data.len()) as u8, 0];
    packet.extend(ITEM.to_le_bytes());
    packet.push(0);
    packet.extend(owner.to_le_bytes());
    packet.extend(data);
    receive(world, &packet);
    let item = world.items.get(ITEM).unwrap();
    assert_eq!(item.holder, Holder::Unit { unit_type: 0, unit_id: owner });
    assert_eq!(item.place, if action == ItemAction::Unequip { Place::Cursor } else { Place::Equipped(slot.raw()) });
    let row = world.items.entry(item).expect("decoded starter code resolves in the installed catalog");
    let expected = if staff { ("sst", "staf", Some(false)) } else { ("jav", "jave", Some(true)) };
    assert_eq!((row.code.as_str(), row.type_code.as_str(), row.services.throwable), expected);
    if !staff {
        assert!(matches!(&item.tail, crate::live_items::InstanceTail::Decoded { tail, .. } if tail.quantity.value() == Some(12)));
    }
    assert_eq!(item.own_stats().active_total(107, SKILL.into()), Some(i64::from(staff)), "{:?}", item.tail);
}

// Record the actual 0x3C writes after the same world reduction as the network loop.
fn load(world: &mut ClientWorld, casts: &CastGuard) -> Vec<[u8; 9]> {
    load_restoring(world, casts, [false; 2])
}

// The same with the hands a saved-bindings restore already requested.
fn load_restoring(world: &mut ClientWorld, casts: &CastGuard, restoring: [bool; 2]) -> Vec<[u8; 9]> {
    let before = world.hud.clone();
    receive(world, &[0x04]);
    let mut sent = Vec::new();
    request_missing_hands(world, casts, None, restoring, |command| {
        let mut bytes = Vec::new();
        command.write(&mut bytes).unwrap();
        sent.push(bytes.try_into().unwrap());
    });
    assert_eq!(world.hud, before);
    sent
}

const LEFT_ATTACK: [u8; 9] = [0x3c, 0, 0, 0, 0x80, 0xff, 0xff, 0xff, 0xff];

fn right(skill: u16) -> [u8; 9] {
    let [lo, hi] = skill.to_le_bytes();
    [0x3c, lo, hi, 0, 0, 0xff, 0xff, 0xff, 0xff]
}

fn check_picker(world: &ClientWorld, ids: &[u16], ranks: &[(u16, u8)]) -> presentation::SkillsView {
    let (hud, view) = starter_snapshot(world);
    assert!(selection_owner_is_current(world, hud.skill_owner));
    let mut view = view.unwrap();
    view.selectable.sort_by_key(|s| s.id);
    let expected: Vec<_> = ids.iter().map(|&id| presentation::SelectableSkill {
        id, quantity: None, source: None, charge_rank: None,
    }).collect();
    assert_eq!(view.selectable, expected);
    assert_eq!(view.ranks, ranks);
    view
}

#[test]
#[ignore = "requires installed game files and the default new character fix"]
fn bare_starter_accepts_either_hand_confirmation_first_without_a_skill_list() {
    d2r_assets::gamefiles::require();
    assert!(new_char_fix_on());
    let casts = CastGuard::new(None);
    for first_left in [true, false] {
        let mut world = join("Aspen", 1);
        assert_eq!(load(&mut world, &casts), [LEFT_ATTACK, right(0)]);
        assert!(world.skills.new_character());
        check_picker(&world, &[0], &[]);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [None, None]);

        hand(&mut world, HERO, first_left, 0);
        hand(&mut world, OTHER, !first_left, 0);
        let partial = if first_left { [Some(0), None] } else { [None, Some(0)] };
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), partial);
        let missing = if first_left { right(0) } else { LEFT_ATTACK };
        assert_eq!(load(&mut world, &casts), [missing]);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), partial);

        hand(&mut world, HERO, !first_left, 0);
        assert!(load(&mut world, &casts).is_empty());
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [Some(0), Some(0)]);
    }
}

/// A hand the saved-bindings restore already requested gets no default at LoadComplete; the other
/// missing hand still does.
#[test]
#[ignore = "requires installed game files and the default new character fix"]
fn a_restored_hand_keeps_the_load_fallback_off_items() {
    d2r_assets::gamefiles::require();
    assert!(new_char_fix_on());
    let casts = CastGuard::new(None);
    for (restoring, expected) in [
        ([false, true], vec![LEFT_ATTACK]),
        ([true, false], vec![right(0)]),
        ([true, true], vec![]),
        ([false, false], vec![LEFT_ATTACK, right(0)]),
    ] {
        let mut world = join("Rowan", 1);
        assert_eq!(load_restoring(&mut world, &casts, restoring), expected, "{restoring:?}");
    }
}

const CLASSES: [&str; 8] = ["Amazon", "Sorceress", "Necromancer", "Paladin", "Barbarian", "Druid", "Assassin", "Warlock"];

fn synthetic_innates() -> std::collections::HashMap<u8, Vec<u16>> {
    // (name, id, InGame, scroll, leftskill, rightskill)
    let mut skills = String::from("skill\t*Id\tInGame\tscroll\tleftskill\trightskill\tTargetPet\n");
    for (name, id, in_game, scroll, left, right, pet) in [
        ("Attack", 0, 1, 0, 1, 1, 0),
        ("Kick", 1, 1, 0, 0, 0, 0),
        ("Throw", 2, 1, 0, 1, 1, 0),
        ("Unsummon", 3, 1, 0, 1, 1, 1),
        ("Left Hand Throw", 4, 1, 0, 1, 0, 0),
        ("Left Hand Swing", 5, 1, 0, 0, 0, 0),
        ("Scroll of Townportal", 219, 1, 1, 1, 1, 0),
        ("Unfinished", 6, 0, 0, 1, 1, 0),
        ("Pet Order", 700, 1, 0, 1, 1, 1),
        ("High Id", 1200, 1, 0, 1, 1, 0),
        ("Right Only", 701, 1, 0, 0, 1, 0),
        ("High Id", 999, 1, 0, 1, 1, 0),
    ] {
        skills += &format!("{name}\t{id}\t{in_game}\t{scroll}\t{left}\t{right}\t{pet}\n");
    }
    let mut charstats = String::from("Class\tStartSkill\t");
    charstats += &(1..=10).map(|n| format!("Skill {n}")).collect::<Vec<_>>().join("\t");
    charstats.push('\n');
    for (class, name) in CLASSES.iter().enumerate() {
        // Each class gets its own marker skill in the tenth slot.
        skills += &format!("{name} Art\t{}\t1\t0\t1\t1\t0\n", 800 + class);
        if *name == "Druid" {
            charstats += "Expansion\r\n\r\n";
        }
        charstats += &format!(
            "{name}\tRight Only\tAttack\tThrow\tKick\tScroll of Townportal\tleft hand swing\tUnsummon\t Pet Order \tHigh Id\tLeft Hand Throw\t{name} Art\r\n"
        );
    }
    charstats = charstats.replace("Amazon\tRight Only\tAttack", "Amazon\tRight Only\tUnfinished");
    parse_charstats_innates(&charstats, &skills)
}

#[test]
fn charstats_innates_keep_selectable_skills_under_their_class_row() {
    let innates = synthetic_innates();
    assert_eq!(innates.len(), CLASSES.len());
    for class in 0..8u8 {
        let attack: &[u16] = if class == 0 { &[] } else { &[0] };
        let expected = [attack, &[2, 3, 700, 1200, 4, 800 + u16::from(class)]].concat();
        assert_eq!(innates[&class], expected, "{}", CLASSES[usize::from(class)]);
    }
}

#[test]
fn a_newbie_of_every_class_gets_its_innates_and_utilities_stay_gated() {
    let innates = synthetic_innates();
    let casts = CastGuard::new(None);
    for (class, name) in (0u8..).zip(CLASSES) {
        let mut world = join(name, class);
        assert!(base_and_item_skills_with(&world, Some(&innates), |_| true).is_empty(), "no skill list before LoadComplete");
        load(&mut world, &casts);
        assert!(world.skills.new_character());
        let art = 800 + u16::from(class);
        assert_eq!(base_and_item_skills_with(&world, Some(&innates), |_| true), [0, 700, 1200, art], "{name}");
        assert_eq!(base_and_item_skills_with(&world, None, |_| true), [0]);
        // Repurposed ids are ordinary class skills.
        assert_eq!(base_and_item_skills_with(&world, Some(&innates), |_| false), [0, 3, 700, 1200, 4, art]);

        let pet = |owner| d2_gs::hirelings::PetPacket::Update { added: true, pet_type: 1, monster_class: 1, owner, pet: 50 };
        world.pets.apply(&pet(OTHER));
        assert_eq!(base_and_item_skills_with(&world, Some(&innates), |_| true), [0, 700, 1200, art]);
        world.pets.apply(&pet(HERO));
        assert_eq!(base_and_item_skills_with(&world, Some(&innates), |_| true), [0, 3, 700, 1200, art]);
    }
}

#[test]
#[ignore = "requires installed game files and classic 1.14d item stat widths"]
fn throw_joins_the_innates_only_with_a_throwable_equipped() {
    d2r_assets::gamefiles::require();
    let innates = synthetic_innates();
    let mut world = join("Amber", 0);
    load(&mut world, &CastGuard::new(None));
    assert!(!base_and_item_skills_with(&world, Some(&innates), |_| true).contains(&2));
    starter_item(&mut world, HERO, false, ItemAction::Equip, BodyLoc::RightArm);
    assert_eq!(base_and_item_skills_with(&world, Some(&innates), |_| true), [0, 2, 700, 1200, 800]);
}

#[test]
#[ignore = "requires installed game files and classic 1.14d item stat widths"]
fn new_character_default_hands_wait_for_confirmation() {
    d2r_assets::gamefiles::require();
    let casts = CastGuard::new(Some(crate::casts::active_skill_costs().unwrap().clone()));
    let mut unassigned = ClientWorld::new("Absent");
    assert!(load(&mut unassigned, &casts).is_empty());
    assign(&mut unassigned, HERO, 1, b"Absent");
    assert!(load(&mut unassigned, &casts).is_empty(), "out-of-order join has no known list");

    for (class, name) in ["Ash", "Birch", "Cedar", "Elm", "Fir", "Oak", "Pine"].into_iter().enumerate() {
        let mut world = join(name, class as u8);
        assert_eq!(load(&mut world, &casts), [LEFT_ATTACK, right(0)], "{name}");
        assert!(world.skills.new_character());
        check_picker(&world, &[0], &[]);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [None; 2]);
        hand(&mut world, HERO, true, 0);
        hand(&mut world, HERO, false, 0);
        assert!(load(&mut world, &casts).is_empty());
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [Some(0); 2]);
    }

    for (name, class, extra, report) in [("Jade", 0, 2, false), ("Ruby", 1, SKILL, false), ("Opal", 1, SKILL, true)] {
        let mut world = join(name, class);
        starter_item(&mut world, HERO, extra == SKILL, ItemAction::Equip, BodyLoc::RightArm);
        if report {
            receive(&mut world, &SkillPacket::Update {
                unit_type: 0, unit_id: HERO, skill: SKILL, hard: 0, bonus: 1, remove: false,
            }.encode());
        }
        skills(&mut world, OTHER, 7);
        assert!(starter_snapshot(&world).1.is_none());
        assert_eq!(load(&mut world, &casts), [LEFT_ATTACK, right(extra)], "{name}");
        assert!(world.skills.new_character() && world.items.inventory_load_confirmed());
        let ranks: &[(u16, u8)] = if report { &[(SKILL, 0)] } else { &[] };
        let view = check_picker(&world, &[0, extra], ranks);
        if extra == SKILL {
            assert_eq!(view.effective_ranks, [(SKILL, 1)]);
        }
        hand(&mut world, OTHER, false, extra);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [None; 2]);
        hand(&mut world, HERO, true, 0);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [Some(0), None]);
        hand(&mut world, HERO, false, extra);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [Some(0), Some(extra)]);
        assert!(load(&mut world, &casts).is_empty());

        starter_item(&mut world, HERO, extra == SKILL, ItemAction::Unequip, BodyLoc::None);
        check_picker(&world, &[0], ranks);
        assert_eq!(base_and_item_skills(&world), [0]);
    }

    for (name, class, extra) in [("Topaz", 1, SKILL), ("Onyx", 0, 2)] {
        let staff = extra == SKILL;
        let mut foreign = join(name, class);
        starter_item(&mut foreign, OTHER, staff, ItemAction::Equip, BodyLoc::RightArm);
        hand(&mut foreign, OTHER, false, extra);
        assert_eq!(load(&mut foreign, &casts), [LEFT_ATTACK, right(0)]);
        check_picker(&foreign, &[0], &[]);

        // The same item's 0x9D slot controls availability. No selection is confirmed by moving it.
        let mut world = join(name, class);
        starter_item(&mut world, HERO, staff, ItemAction::Equip, BodyLoc::SwitchRightArm);
        assert_eq!(load(&mut world, &casts), [LEFT_ATTACK, right(0)]);
        check_picker(&world, &[0], &[]);
        starter_item(&mut world, HERO, staff, ItemAction::WeaponSwitch, BodyLoc::RightArm);
        check_picker(&world, &[0, extra], &[]);
        starter_item(&mut world, HERO, staff, ItemAction::WeaponSwitch, BodyLoc::SwitchRightArm);
        check_picker(&world, &[0], &[]);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [None; 2]);
    }

    // The realm may already have selected Attack even when Throw is available.
    let mut amazon = join("Amber", 0);
    starter_item(&mut amazon, HERO, false, ItemAction::Equip, BodyLoc::RightArm);
    hand(&mut amazon, HERO, false, 0);
    assert_eq!(load(&mut amazon, &casts), [LEFT_ATTACK]);
    check_picker(&amazon, &[0, 2], &[]);
    assert_eq!(starter_snapshot(&amazon).0.own_hand_ids(), [None, Some(0)]);

    // Stat 107 belongs to the skill's class. An identical staff cannot teach it to another class.
    let mut other_class = join("Jasper", 3);
    starter_item(&mut other_class, HERO, true, ItemAction::Equip, BodyLoc::RightArm);
    assert_eq!(load(&mut other_class, &casts), [LEFT_ATTACK, right(0)]);
    assert!(check_picker(&other_class, &[0], &[]).effective_ranks.is_empty());

    // A join can already include both 0x23 hands. Equipment adds a level without changing the learned rank.
    let mut sorceress = join("Pearl", 1);
    skills(&mut sorceress, HERO, 4);
    starter_item(&mut sorceress, HERO, true, ItemAction::Equip, BodyLoc::RightArm);
    hand(&mut sorceress, HERO, true, 0);
    hand(&mut sorceress, HERO, false, SKILL);
    assert!(load(&mut sorceress, &casts).is_empty());
    assert_eq!(starter_snapshot(&sorceress).0.own_hand_ids(), [Some(0), Some(SKILL)]);
    assert_eq!(check_picker(&sorceress, &[0, SKILL], &[(SKILL, 4)]).effective_ranks, [(SKILL, 5)]);
    starter_item(&mut sorceress, HERO, true, ItemAction::Unequip, BodyLoc::None);
    assert_eq!(check_picker(&sorceress, &[0, SKILL], &[(SKILL, 4)]).effective_ranks, [(SKILL, 4)]);

    // A real 0x94 preserves the learned ranks. Only missing hands need a request.
    for (name, left, right_hand, requests) in [
        ("Aster", None, None, vec![LEFT_ATTACK, right(0)]),
        ("Lily", Some(SKILL), None, vec![right(0)]),
        ("Iris", None, Some(SKILL), vec![LEFT_ATTACK]),
        ("Rose", Some(SKILL), Some(0), vec![]),
    ] {
        let mut world = join(name, 1);
        skills(&mut world, HERO, 4);
        if let Some(id) = left {
            hand(&mut world, HERO, true, id);
        }
        if let Some(id) = right_hand {
            hand(&mut world, HERO, false, id);
        }
        assert_eq!(load(&mut world, &casts), requests, "{name}");
        assert!(!world.skills.new_character());
        check_picker(&world, &[0, SKILL], &[(SKILL, 4)]);
        assert_eq!(starter_snapshot(&world).0.own_hand_ids(), [left, right_hand]);
    }
}

// Exercise the private handler synchronously. The loopback peer only records writes and
// sends explicitly scripted inputs. It never echoes a selection on its own.
pub(crate) struct StarterNetwork {
    net: Box<Network>,
    peer: std::net::TcpStream,
}

impl StarterNetwork {
    fn connect_before_load(world: ClientWorld) -> Self {
        use d2_gs::d2gs::GameLogon;
        use std::io::{Read, Write};

        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let timeout = Duration::from_secs(5);
        let peer = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(timeout)).unwrap();
            socket.set_write_timeout(Some(timeout)).unwrap();
            // Uncompressed greeting, Normal expansion flags, ready and load success.
            socket.write_all(&[0xaf, 0, 0x01, 0, 0, 0, 0, 0, 1, 0, 0, 2]).unwrap();
            let mut join = [0; 38];
            socket.read_exact(&mut join).unwrap();
            assert_eq!((join[0], join[37]), (0x68, 0x6b));
            socket
        });
        let logon = GameLogon {
            game_hash: 0,
            game_token: 0,
            character_class: world.hud.class.unwrap(),
            locale: 0,
            character_name: world.character(),
        };
        let session = Session::connect(addr, &logon, timeout).unwrap();
        let peer = peer.join().unwrap();
        Self { net: starter_network(session, world), peer }
    }

    pub(crate) fn load(world: ClientWorld, expected_right: u16) -> Self {
        let mut fixture = Self::connect_before_load(world);
        let before = fixture.net.world.hud.clone();
        fixture.receive(&[0x04]);
        assert_eq!(fixture.net.session.commands_written(), 2);
        fixture.expect_selection(SkillSide::Left, 0);
        fixture.expect_selection(SkillSide::Right, expected_right);
        assert_eq!(fixture.net.world.hud, before);
        fixture
    }

    fn receive(&mut self, packet: &[u8]) {
        use std::io::Write;
        self.peer.write_all(packet).unwrap();
        let net = &mut *self.net;
        let event = net.session.next_world_frame(&mut net.wire_frame).unwrap().unwrap();
        assert_eq!(net.wire_frame, packet);
        net.on_event(&event).unwrap();
    }

    pub(crate) fn hand(&mut self, player: u32, side: SkillSide, skill: u16) {
        let mut packet = vec![0x23, 0];
        packet.extend(player.to_le_bytes());
        packet.push(u8::from(side == SkillSide::Left));
        packet.extend(skill.to_le_bytes());
        packet.extend(u32::MAX.to_le_bytes());
        self.receive(&packet);
    }

    fn expect_selection(&mut self, side: SkillSide, skill: u16) {
        use std::io::Read;
        let mut bytes = [0; 9];
        self.peer.read_exact(&mut bytes).unwrap();
        let mut expected = right(skill);
        if side == SkillSide::Left {
            expected[4] = 0x80;
        }
        assert_eq!(bytes, expected, "{side:?} skill {skill}");
    }

    pub(crate) fn select(&mut self, action: Action) {
        let Action::SelectSkill { side, skill, .. } = action else { panic!("{action:?}") };
        let before = self.net.world.hud.clone();
        let written = self.net.session.commands_written();
        assert!(self.net.on_action(action).unwrap());
        assert_eq!(self.net.session.commands_written(), written + 1, "{action:?}");
        self.expect_selection(side, skill);
        assert_eq!(self.net.world.hud, before);
    }

    // Replay the same tile after the server changes sets. The handler must reject
    // this now-stale action even though it just succeeded with the same hero.
    pub(crate) fn finish_after_switch(mut self, action: Action) {
        use std::io::Read;
        self.receive(&[0x97]);
        assert_eq!(self.net.ui.weapon_set(), Some(ActiveWeaponSet::Second));
        let before = self.net.world.hud.clone();
        let written = self.net.session.commands_written();
        assert!(self.net.on_action(action).unwrap());
        assert_eq!(self.net.session.commands_written(), written);
        assert_eq!(self.net.world.hud, before);
        // EOF verifies there were no trailing writes without relying on a timeout.
        drop(self.net);
        let mut trailing = Vec::new();
        self.peer.read_to_end(&mut trailing).unwrap();
        assert!(trailing.is_empty(), "unexpected client bytes: {trailing:02x?}");
    }

    pub(crate) fn world(&self) -> &ClientWorld {
        &self.net.world
    }

    pub(crate) fn snapshot(&mut self) -> Snapshot {
        let net = &mut *self.net;
        let (hud, skills) = connected_skills_snapshot(&net.world, net.skill_rules.as_ref());
        Snapshot {
            hud,
            skills: skills.map(Arc::new),
            weapon_set: net.ui.weapon_set().map(panel_set),
            inventory: Some(net.world.items.view()),
            ..Default::default()
        }
    }
}

// Window pickup coverage uses the same silent loopback session and private event handler.
#[cfg(windows)]
impl StarterNetwork {
    pub(crate) fn pickup_fixture() -> Self {
        let mut fixture = Self::load(join("Rowan", 1), 0);
        fixture.hand(HERO, SkillSide::Left, 0);
        fixture.hand(HERO, SkillSide::Right, 0);
        fixture
    }

    pub(crate) fn pickup_receive(&mut self, packet: &[u8]) {
        let before = self.net.session.commands_written();
        self.receive(packet);
        assert_eq!(self.net.session.commands_written(), before, "unexpected write on {packet:02x?}");
    }

    pub(crate) fn pickup_snapshot(&mut self) -> Snapshot {
        let mut snapshot = self.snapshot();
        let net = &mut *self.net;
        let cursor = net.inventory.cursor();
        snapshot.bag_belt_cursor_empty = cursor == d2_gs::item_commands::Cursor::Empty;
        snapshot.cursor_item = net.world.items.confirmed_cursor_view(cursor);
        snapshot.belt = Some(net.world.items.belt_view());
        snapshot.ground_items = Some(Arc::new(crate::ground_pick::ground_items(&net.world.items)));
        snapshot.movement = Some(net.movement.view(net.started));
        snapshot
    }

    pub(crate) fn pickup_step(&mut self, actions: &[Action], expected: &[u8], pending: bool) {
        use std::io::Read;
        let net = &mut *self.net;
        let before = net.session.commands_written();
        // Sample before dispatch so the first tick cannot advance a predicted walk on a slow host.
        let now = net.now_ms();
        for &action in actions {
            assert!(net.on_action(action).unwrap());
        }
        net.approach_tick(now).unwrap();
        assert_eq!(net.session.commands_written() - before, u64::from(!expected.is_empty()), "{actions:?}");
        let mut actual = vec![0; expected.len()];
        self.peer.read_exact(&mut actual).unwrap();
        assert_eq!(actual, expected, "{actions:?}");
        assert_eq!(net.inventory.busy(), pending, "{actions:?}");
    }
}

#[cfg(feature = "world")]
impl StarterNetwork {
    pub(crate) fn caster(feed: crate::casts::CastFeed, skill: u16) -> Self {
        let mut fixture = Self::load(join("Pointer", 1), 0);
        // The pointer producer was created after join applied the act to ClientWorld.
        let (act, _) = decode_world(&JOIN_ACT).unwrap().unwrap();
        let net = &mut *fixture.net;
        net.pointer.on_event(&act, &net.world);
        net.cast_feed = Some(feed);
        fixture.receive(&[0x07, 36, 0, 40, 0, 2]); // Blood Moor at the assigned (180, 200).
        fixture.receive(&[0x1d, 12, 40]);
        fixture.receive(&[0x1e, 8, 0, 100]); // 100 mana in Q8.
        fixture.receive(&SkillPacket::List {
            unit_id: HERO,
            entries: vec![SkillEntry { skill, hard: 1 }],
        }.encode());
        fixture.hand(HERO, SkillSide::Left, 0);
        fixture.hand(HERO, SkillSide::Right, skill);
        assert_eq!(fixture.net.world.current_level(), Some(2));
        assert!(fixture.net.casts.has_delay(skill));
        fixture
    }

    pub(crate) fn cast_snapshot(&mut self) -> Snapshot {
        let mut snapshot = self.snapshot();
        snapshot.world_identity = self.net.pointer.identity();
        snapshot.world_level = self.net.world.current_level();
        snapshot.skill_delay_active = self.net.skill_delay_active(self.net.now_ms());
        snapshot
    }

    pub(crate) fn receive_skill_delay(&mut self, active: bool) {
        let before = self.net.session.commands_written();
        self.receive(&[if active { 0xa7 } else { 0xa9 }, 0, HERO as u8, 0, 0, 0, 121]);
        assert_eq!(self.net.session.commands_written(), before, "state update replayed a cast");
        assert_eq!(self.net.world.resistance.player_state(121), Some(active));
        assert_eq!(self.net.skill_delay_active(self.net.now_ms()), active);
    }

    pub(crate) fn advance_past_cast_timers(&mut self) {
        // Advance the handler's time base without sleeping or editing any deadline.
        self.net.started -= Duration::from_secs(10);
        let now = self.net.now_ms();
        assert!(now > self.net.cast_lock_until && now > self.net.skill_delay_until);
        if let Some(hold) = &self.net.fire_bolt_hold {
            assert!(hold.cadence.due(now));
        }
    }

    pub(crate) fn pointer_step(
        &mut self,
        press: Option<crate::casts::PointerCast>,
        expected: Option<d2_gs::skill_casts::CastCommand>,
    ) -> Option<crate::casts::PointerHoldGesture> {
        use std::io::Read;
        let net = &mut *self.net;
        let before = net.session.commands_written();
        if let Some(press) = press {
            assert!(net.on_action(Action::PointerCast(press)).unwrap());
        }
        net.tick_fire_bolt(net.now_ms());
        assert_eq!(net.session.commands_written() - before, u64::from(expected.is_some()));
        if let Some(command) = expected {
            let bytes = command.encode();
            let mut actual = vec![0; bytes.len()];
            self.peer.read_exact(&mut actual).unwrap();
            assert_eq!(actual, bytes);
        }
        net.fire_bolt_hold.as_ref().map(|hold| hold.gesture)
    }
}

// PlayNetwork::task owns its Network inside the live receive loop. Keep this isolated
// fixture synchronous, with no audio device, character binding restore or test drivers.
fn starter_network(session: Session, world: ClientWorld) -> Box<Network> {
    let party_game = session.flags;
    let stash_variant = presentation::GameMode::of_character(party_game.expansion).inventory_variant();
    let mut ui = UiCommandGuard::new();
    ui.set_expansion(party_game.expansion);
    Box::new(Network {
        fury_observer: None,
        whirlwind: whirlwind_intake::Intake::new(),
        session,
        world,
        inventory: InventoryActions::new(),
        belt: BeltGuard::new(),
        sounds: ItemSounds::silent("starter picker"),
        monster_sounds: Default::default(),
        andariel_death: Default::default(),
        boss_deaths: Default::default(),
        quest_setpieces: Default::default(),
        cast_missile_sounds: Default::default(),
        remote_whirlwind: Default::default(),
        hero_combat: Default::default(),
        ui,
        rules: load_item_rules(),
        skill_rules: Some(load_skill_requirements().expect("installed skill requirements")),
        sockets_filled: HashMap::new(),
        requirement_views: crate::item_requirements::RequirementViews::load(),
        started: Instant::now(),
        player: None,
        stash: StashSession::default(),
        stash_views: StashViews::default(),
        stash_open: Default::default(),
        cube: CubeSession::default(),
        cube_views: CubeViews::default(),
        cube_buttons: CubeButtons::default(),
        stash_guard: StashGuard::new(),
        stash_grid: d2r_ui::stash_panel::server_grid(stash_variant),
        quest_views: QuestViews::default(),
        object_scroll_owner: Default::default(),
        altar_awakening: Default::default(),
        altar_display: crate::presentation::object_scroll::AltarPartyDisplay::from_env(),
        load_complete: false,
        last_quest_chime_ms: None,
        area_voice: crate::area_voice::AreaVoice::default(),
        cast_sound_gate_until_ms: 0,
        party_views: crate::party_feed::PartyViews::for_game(&party_game),
        wire: crate::wire::Wire::for_window(&party_game),
        wire_frame: Vec::new(),
        difficulty_scaling: None,
        party_requests: d2_gs::party_roster::PartyRequests::new(),
        party_loot_requests: d2_gs::party_roster::PartyLootRequests::default(),
        waypoint_views: WaypointViews::default(),
        waypoint_guard: WaypointGuard::new(),
        waypoint_press: Default::default(),
        waypoint_levels: None,
        merchant: MerchantStock::new(),
        vendor_trade_owner: None,
        merchant_views: MerchantViews::default(),
        npc_menu: NpcMenuSession::new(),
        npc_menu_views: NpcMenuViews::default(),
        npc_close_deferrals: 0,
        npc_after_close: None,
        npc_press: crate::world_pointer::NpcPress::default(),
        npc_binding: crate::npc_pick::TownNpcMenu::default(),
        npc_greeting: None,
        cain_identify_sent: None,
        gamble_refresh: None,
        npc_revive: Default::default(),
        revive_requests: Default::default(),
        trade: TradeDesk::new(),
        town_npcs: TownNpcViews::default(),
        #[cfg(feature = "world")]
        sentries: Default::default(),
        pointer: crate::world_pointer::PointerProducer::from_active(None),
        vendor_views: presentation::VendorViews::default(),
        price_feed: presentation::vendor_prices::load_feed(),
        buy_gold_sent: Vec::new(),
        vendor_prices: presentation::vendor_prices::VendorPriceCache::default(),
        price_wire: crate::merchant_price_view::PriceWire::default(),
        casts: CastGuard::new(Some(crate::casts::active_skill_costs().unwrap().clone())),
        cast_feed: None,
        fire_bolt_hold: None,
        #[cfg(feature = "world")]
        state_holds: Default::default(),
        teleport_lock_until: 0,
        weapon_swap: Default::default(),
        stash_gold_pair: Default::default(),
        spend_all: None,
        pending_onto_item: None,
        full_bag_refusal: Default::default(),
        cast_lock_until: 0,
        skill_delay_until: 0,
        server_skill_delay_seen: false,
        skill_delay_confirm_by: 0,
        left_ground_hold: None,
        pointer_channel: false,
        hydra: Default::default(),
        script: None,
        gold: None,
        movement_script: None,
        circle: None,
        item_script: None,
        seen_messages: Default::default(),
        portal_script: None,
        portal_den: None,
        duo_script: None,
        movement: movement::MovementLane::from_env(d2_gs::party_roster::hardcore_game(&party_game)),
        bash_approach: None,
        melee: Default::default(),
        approach: approach::Approach::default(),
        states: None,
        char_bindings_scope: Default::default(),
        char_bindings_loaded_owner: None,
        char_bindings_restore_hands: None,
    })
}

// The window writes a local stash close ahead of the walk of the same press: the open stash holds a walk written first.
impl StarterNetwork {
    fn open_stash(world: ClientWorld) -> (Self, u32) {
        let mut fixture = Self::load(world, 0);
        fixture.net.stash.on_trade_ui(16);
        let opened = fixture.net.stash.opened().expect("the Bank opened");
        (fixture, opened)
    }

    fn written(&self) -> u64 {
        self.net.session.commands_written()
    }

    fn expect(&mut self, bytes: &[u8]) {
        use std::io::Read;
        let mut actual = vec![0; bytes.len()];
        self.peer.read_exact(&mut actual).unwrap();
        assert_eq!(actual, bytes);
    }
}

#[test]
#[ignore = "requires installed English UI, skill and item tables and classic 1.14d item stat widths"]
fn a_stash_close_written_before_the_walk_frees_it_and_one_written_after_leaves_it_held() {
    use d2_gs::movement::MoveCommand;
    use d2_gs::stash_commands::StashCommand;

    d2r_assets::gamefiles::require();

    let target = Position { x: 190, y: 200 };
    let walk = Action::Move { target, run: false };
    let close = StashCommand::Close.encode();

    let (mut closed_first, opened) = StarterNetwork::open_stash(join("Rowan", 1));
    let before = closed_first.written();
    for action in [Action::CloseStash { opened }, walk] {
        assert!(closed_first.net.on_action(action).unwrap());
    }
    assert!(!closed_first.net.stash.is_open());
    // The recoverable close write is not counted, so only the walk raises the count.
    assert_eq!(closed_first.written(), before + 1, "the walk is written");
    closed_first.expect(&close);
    closed_first.expect(&MoveCommand::Walk(target).encode());

    let (mut walked_first, opened) = StarterNetwork::open_stash(join("Rowan", 1));
    let before = walked_first.written();
    for action in [walk, Action::CloseStash { opened }] {
        assert!(walked_first.net.on_action(action).unwrap());
    }
    assert!(!walked_first.net.stash.is_open());
    assert_eq!(walked_first.written(), before, "walk first: the open stash holds it");
    walked_first.expect(&close);
}

#[cfg(all(windows, feature = "world"))]
#[test]
#[ignore = "installed game files and isolated localhost"]
fn town_heal_reaches_the_connected_service_handler() {
    use d2_gs::area_state::RoomMessage;
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId};

    d2r_assets::gamefiles::require();
    let mut world = join("Rowan", 1);
    world.apply(&WorldEvent::Room(RoomMessage { added: true, tile_x: 36, tile_y: 40, level: 1 }));
    world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
        id: ServerUnitId(42),
        class: MonsterClassId(148),
        position: Position { x: 182, y: 201 },
        life: Life128(128),
        bits: Vec::new(),
    })));
    use crate::item_sounds::whirlwind_fixture::{memory_audio, voices_of};
    let mut observer = StarterNetwork::connect_before_load(world);
    let (sounds, mixer) = memory_audio();
    observer.net.sounds = sounds;
    // No menu, local stat change or overlay accompanies the visible healer's event.
    observer.pickup_receive(&[0x2c, 1, 42, 0, 0, 0, 10, 0]);
    let voices = voices_of(&observer.net.sounds, "npc_heal");
    assert_eq!(voices.len(), 1);
    assert!(mixer.lock().unwrap().playing(voices[0]));
    observer.pickup_receive(&[0x2c, 1, 43, 0, 0, 0, 10, 0]);
    assert_eq!(voices_of(&observer.net.sounds, "npc_heal"), voices);
}

// The window writes a local stash close ahead of the walk of the same press: the open stash holds a walk written first.
impl StarterNetwork {
    fn open_stash(world: ClientWorld) -> (Self, u32) {
        let mut fixture = Self::load(world, 0);
        fixture.net.stash.on_trade_ui(16);
        let opened = fixture.net.stash.opened().expect("the Bank opened");
        (fixture, opened)
    }

    fn written(&self) -> u64 {
        self.net.session.commands_written()
    }

    fn expect(&mut self, bytes: &[u8]) {
        use std::io::Read;
        let mut actual = vec![0; bytes.len()];
        self.peer.read_exact(&mut actual).unwrap();
        assert_eq!(actual, bytes);
    }
}

#[test]
#[ignore = "requires installed English UI, skill and item tables and classic 1.14d item stat widths"]
fn a_stash_close_written_before_the_walk_frees_it_and_one_written_after_leaves_it_held() {
    use d2_gs::movement::MoveCommand;
    use d2_gs::stash_commands::StashCommand;

    d2r_assets::gamefiles::require();

    let target = Position { x: 190, y: 200 };
    let walk = Action::Move { target, run: false };
    let close = StashCommand::Close.encode();

    let (mut closed_first, opened) = StarterNetwork::open_stash(join("Rowan", 1));
    let before = closed_first.written();
    for action in [Action::CloseStash { opened }, walk] {
        assert!(closed_first.net.on_action(action).unwrap());
    }
    assert!(!closed_first.net.stash.is_open());
    // The recoverable close write is not counted, so only the walk raises the count.
    assert_eq!(closed_first.written(), before + 1, "the walk is written");
    closed_first.expect(&close);
    closed_first.expect(&MoveCommand::Walk(target).encode());

    let (mut walked_first, opened) = StarterNetwork::open_stash(join("Rowan", 1));
    let before = walked_first.written();
    for action in [walk, Action::CloseStash { opened }] {
        assert!(walked_first.net.on_action(action).unwrap());
    }
    assert!(!walked_first.net.stash.is_open());
    assert_eq!(walked_first.written(), before, "walk first: the open stash holds it");
    walked_first.expect(&close);
}
