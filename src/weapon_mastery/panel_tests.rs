//! CPU coverage of the connected Character model. Use the same session tables as
//! ClientWorld, including the Classic state widths. All events are authored here.

use super::{ATTACK, THROW, cell, rows};
use crate::character_damage::{DamageRules, WEAPONS};
use crate::live_items::{Holder, InstanceTail, LiveItem, Place};
use crate::presentation::{Snapshot, model, tables::Tables};
use crate::resistance_feed::ITEMSTATCOST;
use crate::world::ClientWorld;
use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
use d2_gs::skill_packets::{Effective, SkillEntry, SkillPacket};
use d2_gs::unit_states::{StateMessage, StateStat};
use d2_items::items::{ItemAction, ItemFlags, ItemQuality, ItemTail, StatLists, TailField};
use d2r_assets::item_catalog::{ItemCode, WireNames, WireRow};
use d2r_ui::assets::{Files, GameReader};
use d2r_ui::character_panel::Measured::{self, Missing, One};

const OWNER: u32 = 7;
const OTHER: u32 = 8;

fn installed() -> (GameReader, Tables) {
    d2r_assets::gamefiles::require();
    let reader = GameReader::new().unwrap();
    let tables = Tables::load(&reader);
    (reader, tables)
}

fn text(reader: &GameReader, path: &str) -> String {
    String::from_utf8_lossy(&reader.read(path).unwrap()).into_owned()
}

fn barbarian(learned: &[u16]) -> ClientWorld {
    let mut world = ClientWorld::new("Barb");
    world.apply(&WorldEvent::PlayerAssigned {
        id: OWNER,
        class: 4,
        name: b"Barb".to_vec(),
        position: Position { x: 180, y: 200 },
    });
    assert_eq!(world.resistance.send_width(342).map(|w| w.param_bits), Some(8), "need Classic state columns");
    for (id, raw) in [(0, 100), (2, 100), (12, 60)] {
        world.apply(&WorldEvent::Attribute { id, raw });
    }
    let entries = [ATTACK, THROW].into_iter().chain(learned.iter().copied()).map(|skill| SkillEntry { skill, hard: 1 }).collect();
    world.apply(&WorldEvent::Skill(SkillPacket::List { unit_id: OWNER, entries }));
    for (hand, skill) in [(1, ATTACK), (0, THROW)] {
        world.apply(&WorldEvent::SkillSelected { unit_type: 0, id: OWNER, hand, skill, source: u32::MAX });
    }
    world
}

fn load_act(world: &mut ClientWorld) {
    world.apply(&WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
}

fn rank(world: &mut ClientWorld, skill: u16, hard: u8) {
    world.apply(&WorldEvent::Skill(SkillPacket::Update {
        unit_type: 0,
        unit_id: OWNER,
        skill,
        hard,
        bonus: 0,
        remove: hard == 0,
    }));
    assert_eq!(world.skills.skill(skill).map(|s| s.effective()), (hard != 0).then_some(Effective::Exact(u16::from(hard))));
}

fn receive(world: &mut ClientWorld, message: StateMessage) {
    let bytes = message.to_server_message(|s| world.resistance.send_width(s)).unwrap().encode();
    let (event, len) = decode_world_typed(&bytes).unwrap().unwrap();
    assert_eq!(len, bytes.len());
    world.apply(&event);
}

fn all(world: &mut ClientWorld, unit_id: u32, lists: &[(u16, Vec<StateStat>)]) {
    let states = lists.iter().map(|(id, stats)| (*id, Some(stats.clone()))).collect();
    receive(world, StateMessage::All { unit_type: 0, unit_id, states });
}

fn set(world: &mut ClientWorld, unit_id: u32, state: u16, stats: &[StateStat]) {
    receive(world, StateMessage::Set { unit_type: 0, unit_id, state, stats: stats.to_vec() });
}

fn clear(world: &mut ClientWorld, state: u16) {
    receive(world, StateMessage::Off { unit_type: 0, unit_id: OWNER, state });
}

// play.rs publishes these values from the world. The window consumes this
// subset of the snapshot through model::character_sheet and model::lower_hud.
fn snapshot(world: &ClientWorld) -> Snapshot {
    let (hud, items, feed) = (&world.hud, &world.items, &world.resistance);
    let attrs = &hud.attributes;
    let (_, ranks) = crate::skill_ui_feed::skills_view_inputs(world);
    let hands = feed.character_hands_with_ranks(
        attrs,
        items,
        hud.class,
        &world.skills,
        world.character_sheet_hands(hud.own_hand_ids()),
        Some(true),
        Some(&ranks),
    );
    let (vital_maxima, vital_max_stamina_q8) = feed.vital_maxima(attrs, items, hud.class);
    Snapshot {
        hud: hud.clone(),
        difficulty: Some(0),
        expansion: Some(true),
        attack_ratings: hands.ratings,
        attack_damages: hands.damages,
        resistance_totals: feed.totals(attrs, items),
        defense_total: feed.defense(attrs, items, hud.class),
        stat_totals: feed.advanced_totals(attrs, items, hud.class, &world.skills),
        vital_maxima,
        vital_max_stamina_q8,
        ..Default::default()
    }
}

fn weapon(code: &str) -> LiveItem {
    let quantity = if matches!(code, "jav" | "gps") { TailField::Value(1) } else { TailField::Absent };
    LiveItem {
        id: 42,
        spawn: 1,
        code: Some(ItemCode::new(code).unwrap()),
        ear_name: None,
        ear_owner: None,
        flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
        quality: Some(ItemQuality::Normal),
        inv_gfx: None,
        quality_row: WireRow::NotDecoded,
        names: WireNames::Normal,
        runeword: None,
        personal_name: None,
        tail: InstanceTail::Decoded {
            item_level: 30,
            sockets_filled: 0,
            tail: ItemTail { quantity, stat_lists: StatLists::Empty, ..Default::default() },
            stats: Default::default(),
        },
        compact_gold: TailField::Absent,
        compact_quest_difficulty: TailField::Absent,
        holder: Holder::Unit { unit_type: 0, unit_id: OWNER },
        place: Place::Equipped(4),
        last_action: ItemAction::Equip,
        last_mode: None,
    }
}

fn hand(world: &ClientWorld, tables: &Tables, action: u16) -> (Measured<u32>, Measured<[u32; 2]>) {
    let view = snapshot(world);
    let names = model::skill_labels(&view, tables);
    let sheet = model::character_sheet(&view, tables, &names);
    let row = if action == THROW { sheet.right } else { sheet.left };
    assert_eq!((row.rating_row, row.damage_row), (Some(true), Some(true)), "{action}");
    (row.rating, row.damage)
}

fn stat(stat: u16, value: i32) -> StateStat {
    StateStat { stat, param: 0, value }
}

// Only the two display stats and skill metadata. Encode individual fields
// so the bad-layer control changes only the layer.
fn mastery(skill: u16, layer: u32, level: i32, rating: i32, damage: i32) -> Vec<StateStat> {
    let first = if skill == 135 { 345 } else { 342 };
    let entry = |stat, value| StateStat { stat, param: layer, value };
    vec![entry(first, rating), entry(first + 1, damage), stat(350, skill.into()), stat(351, level)]
}

#[test]
#[ignore = "requires installed D2R tables and the Classic 1.14d state columns"]
fn ordinary_throw_uses_active_javelin_damage_without_mastery() {
    let (_, tables) = installed();
    let mut world = barbarian(&[]);
    load_act(&mut world);
    all(&mut world, OWNER, &[]);
    let thrown = |world: &ClientWorld| hand(world, &tables, THROW).1;
    assert_eq!(thrown(&world), Missing, "unarmed");
    let jav = weapon("jav");
    for (item, reason) in [
        (weapon("dgr"), "melee only"),
        (weapon("gps"), "throwable potion without missile damage bounds"),
        (LiveItem { place: Place::Equipped(11), ..jav.clone() }, "inactive set"),
        (LiveItem { place: Place::Equipped(5), ..jav.clone() }, "off hand"),
    ] {
        world.items.insert_for_test(item);
        assert_eq!(thrown(&world), Missing, "{reason}");
    }
    let mut empty = jav.clone();
    let InstanceTail::Decoded { tail, .. } = &mut empty.tail else { unreachable!() };
    tail.quantity = TailField::Value(0);
    world.items.insert_for_test(empty);
    assert_eq!(thrown(&world), Missing, "empty stack");

    // jav has 6–14 missile damage and 1–5 melee damage. At 100 Str and
    // 100 Dex, the two 75% bonuses give 250% before Throwing Mastery.
    world.items.insert_for_test(jav);
    assert!(world.skills.skill(135).is_none());
    assert_eq!(thrown(&world), One([15, 35]));
    assert_eq!(hand(&world, &tables, ATTACK).1, One([2, 12]));
    rank(&mut world, 135, 1);
    assert_eq!(thrown(&world), One([15, 35]), "rank alone grants no bonus");
    set(&mut world, OWNER, 78, &mastery(135, 30, 1, 30, 28));
    assert_eq!(thrown(&world), Missing, "invalid mastery layer");
    set(&mut world, OWNER, 78, &mastery(135, 48, 1, 30, 28));
    assert_eq!(thrown(&world), One([16, 38]), "confirmed +28%");
    clear(&mut world, 78);
    assert_eq!(thrown(&world), One([15, 35]), "state cleared");
}

#[test]
#[ignore = "requires installed D2R tables and the Classic 1.14d state columns"]
fn newbie_ordinary_throw_and_rank_zero_double_throw_display() {
    let (_, tables) = installed();
    let mut world = ClientWorld::new("Barb");
    world.apply(&WorldEvent::PlayerAssigned {
        id: OWNER,
        class: 4,
        name: b"Barb".to_vec(),
        position: Position { x: 180, y: 200 },
    });
    for (id, raw) in [(0, 100), (2, 100), (12, 60)] {
        world.apply(&WorldEvent::Attribute { id, raw });
    }
    load_act(&mut world);
    all(&mut world, OWNER, &[]);
    world.apply(&WorldEvent::SkillSelected { unit_type: 0, id: OWNER, hand: 1, skill: ATTACK, source: u32::MAX });
    world.apply(&WorldEvent::SkillSelected { unit_type: 0, id: OWNER, hand: 0, skill: THROW, source: u32::MAX });
    // Newbie join: no 0x94 list, LoadComplete marks the list received with no Throw entry.
    world.apply(&WorldEvent::LoadComplete);
    assert!(world.skills.list_received() && world.skills.skill(THROW).is_none());

    let mut jav = weapon("jav");
    world.items.insert_for_test(jav.clone());
    assert_eq!(hand(&world, &tables, THROW).1, One([15, 35]), "innate Throw displays without 0x94 entry");

    // Empty stack leaves Throw damage blank.
    let InstanceTail::Decoded { tail, .. } = &mut jav.tail else { unreachable!() };
    tail.quantity = TailField::Value(0);
    world.items.insert_for_test(jav);
    assert_eq!(hand(&world, &tables, THROW).1, Missing);

    // Rank-zero Double Throw (140) leaves Character damage blank.
    world.apply(&WorldEvent::SkillSelected { unit_type: 0, id: OWNER, hand: 0, skill: 140, source: u32::MAX });
    let view = snapshot(&world);
    let names = model::skill_labels(&view, &tables);
    let sheet = model::character_sheet(&view, &tables, &names);
    assert_eq!(sheet.right.damage, Missing, "untrained Double Throw shows no damage");
}

#[test]
#[ignore = "requires installed D2R tables and the Classic 1.14d state columns"]
fn classic_masteries_reach_only_the_matching_equipped_weapon() {
    let (reader, tables) = installed();
    let damage = DamageRules::parse(&text(&reader, ITEMSTATCOST), &text(&reader, WEAPONS)).unwrap();
    let skills = text(&reader, crate::skill_requirements::SKILLS);
    let (header, skills) = rows(&skills);
    let mut world = barbarian(&[]);
    load_act(&mut world);
    all(&mut world, OWNER, &[]);
    all(&mut world, OTHER, &[]);

    // At 100 Str and 100 Dex, each attribute adds its weapons.txt bonus
    // directly. The Barbarian's unmodified rating is 5 * (100 - 7) + 20.
    let range = |code: &str, action: u16, pct: i32| {
        let w = damage.weapons[code];
        let bounds = match action {
            THROW => w.throw_damage.unwrap(),
            _ if w.two_handed => [w.two_min, w.two_max],
            _ => [w.min, w.max],
        };
        One(bounds.map(|v| (v * (100 + w.str_bonus + w.dex_bonus + pct) / 100) as u32))
    };
    let mut learned = Vec::new();
    let mut lists = Vec::new();
    let mut expected = Vec::new();
    // Classic Param1 from d2-compat's gameplay rules. Rank 20 and the
    // type layers are the cases in resistance_feed/statecols_tests.
    for (skill, state, layer, code, first_ar, ar) in [
        (127, 74, 30, "ssd", 28, 180),
        (128, 75, 28, "hax", 28, 180),
        (129, 76, 57, "fla", 28, 180),
        (134, 77, 34, "vou", 30, 182),
        (136, 79, 33, "spr", 30, 182),
        (135, 78, 48, "jav", 30, 182),
    ] {
        let action = if skill == 135 { THROW } else { ATTACK };
        let shown = |world: &ClientWorld| hand(world, &tables, action);
        let item = weapon(code);
        world.items.insert_for_test(item.clone());
        assert!(world.skills.skill(skill).is_none());
        let baseline = shown(&world);
        assert_eq!(baseline.0, One(485), "{code}");
        assert_eq!(baseline.1, range(code, action, 0), "{code}");
        let row = skills.iter().find(|r| cell(&header, r, "*Id").and_then(|id| id.parse::<u16>().ok()) == Some(skill)).unwrap();
        let first_damage = cell(&header, row, "Param3").unwrap().parse::<i32>().unwrap();
        let stats = mastery(skill, layer, 20, ar, 123);
        set(&mut world, OTHER, state, &stats);
        rank(&mut world, skill, 1);
        assert_eq!(shown(&world), baseline, "{code}: neither peer state nor hard rank supplies bonuses");
        let rank_one = mastery(skill, layer, 1, first_ar, first_damage);
        set(&mut world, OWNER, state, &rank_one);
        let first = (One(485 + 485 * first_ar as u32 / 100), range(code, action, first_damage));
        assert_eq!(shown(&world), first, "{code}: rank 1");
        learned.push(skill);
        lists.push((state, rank_one));
        expected.push((code, action, first));
        rank(&mut world, skill, 20);
        assert_eq!(shown(&world), first, "{code}: previous state until replaced");
        set(&mut world, OWNER, state, &stats);
        let trained = (One(485 + 485 * ar as u32 / 100), range(code, action, 123));
        assert_eq!(shown(&world), trained, "{code}: rank 20");

        if action == ATTACK {
            world.items.insert_for_test(weapon("dgr"));
            assert_eq!(shown(&world), (One(485), range("dgr", ATTACK, 0)), "{code}: dagger");
            world
                .items
                .insert_for_test(LiveItem { flags: Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::BROKEN)), ..item.clone() });
            assert_eq!(shown(&world), (One(485), Missing), "{code}: broken");
            world.items.insert_for_test(LiveItem { place: Place::Equipped(11), ..item.clone() });
            assert_eq!(shown(&world), (One(485), One([2, 4])), "{code}: weapon switch");
            world.items.insert_for_test(LiveItem { holder: Holder::Unit { unit_type: 0, unit_id: OTHER }, ..item.clone() });
            assert_eq!(shown(&world), (One(485), One([2, 4])), "{code}: another player's weapon");
            world.items.insert_for_test(item);
            assert_eq!(shown(&world), trained, "{code}: active again");
        } else {
            assert_eq!(hand(&world, &tables, ATTACK), (One(485), range(code, ATTACK, 0)), "melee javelin");
            world.items.insert_for_test(LiveItem { place: Place::Equipped(11), ..item.clone() });
            assert_eq!(shown(&world), (Missing, Missing), "no active throwing weapon");
            world.items.insert_for_test(item);
        }
        if skill == 127 {
            set(&mut world, OWNER, state, &mastery(skill, 104, 20, ar, 123));
            assert_eq!(shown(&world), (Missing, Missing), "installed blde index on a Classic connection");
            all(&mut world, OWNER, &[(state, stats)]);
            assert_eq!(shown(&world), trained, "full state restores swor layer 30");
        }
        clear(&mut world, state);
        assert_eq!(shown(&world), baseline, "{code}: cleared state with rank still present");
        rank(&mut world, skill, 0);
    }

    // On a fresh join the whole list may precede the act, with no rank
    // updates. The equipped weapon must select a single applicable bonus.
    let mut rejoin = barbarian(&learned);
    all(&mut rejoin, OWNER, &lists);
    rejoin.items.insert_for_test(weapon("ssd"));
    assert_eq!(hand(&rejoin, &tables, ATTACK), (Missing, Missing));
    load_act(&mut rejoin);
    for (code, action, first) in expected {
        rejoin.items.insert_for_test(weapon(code));
        assert_eq!(hand(&rejoin, &tables, action), first, "{code}: all six masteries on rejoin");
    }
}

// Resolve each passive's state and stat names from the installed rows. The
// values are rank-one inputs to the sheet, never a simulation of skill gain.
fn passives(reader: &GameReader) -> Vec<(u16, Vec<StateStat>)> {
    let skills = text(reader, crate::skill_requirements::SKILLS);
    let states = text(reader, crate::character_stats::STATES);
    let (sh, skills) = rows(&skills);
    let (th, states) = rows(&states);
    let ids = crate::resistance_items::ItemRules::parse(&text(reader, ITEMSTATCOST), |_| None);
    [(141, 30, 1), (145, 30, 1), (148, 13, 1), (153, 12, 4)]
        .map(|(skill, value, count)| {
            let row = skills.iter().find(|r| cell(&sh, r, "*Id").and_then(|id| id.parse::<i32>().ok()) == Some(skill)).unwrap();
            let name = cell(&sh, row, "passivestate").unwrap();
            let state = states.iter().find(|r| cell(&th, r, "state") == Some(name)).unwrap();
            let id = cell(&th, state, "*ID").unwrap().parse().unwrap();
            let mut stats = (1..=count)
                .map(|i| {
                    let key = cell(&sh, row, &format!("passivestat{i}")).unwrap();
                    stat(ids.stat_id(key).unwrap(), value)
                })
                .collect::<Vec<_>>();
            stats.extend([stat(350, skill), stat(351, 1)]);
            (id, stats)
        })
        .to_vec()
}

#[test]
#[ignore = "requires installed D2R tables and the Classic 1.14d state columns"]
fn classic_passives_follow_owner_updates_and_cold_join() {
    let (reader, tables) = installed();
    let lists = passives(&reader);
    let learned = [141, 145, 148, 153];
    let check = |world: &ClientWorld, current, max, defense, resist, speed| {
        let view = snapshot(world);
        let names = model::skill_labels(&view, &tables);
        let sheet = model::character_sheet(&view, &tables, &names);
        let belt = model::BeltParts::new(None, &tables);
        let keys = [None, None, None, None];
        let hud = model::lower_hud(&view, &tables, &belt, &keys, Default::default());
        assert_eq!(sheet.stamina, [Some(current), Some(max)]);
        assert_eq!([hud.stamina.current, hud.stamina.maximum.map(|v| v.get())], sheet.stamina);
        assert_eq!(sheet.defense, defense);
        assert_eq!(sheet.resistances, [resist; 4]);
        assert_eq!(view.stat_totals.iter().find(|s| s.0 == 67).map(|s| s.1), speed);
    };

    let mut world = barbarian(&[]);
    load_act(&mut world);
    let stamina = |world: &mut ClientWorld, id, value: u32| world.apply(&WorldEvent::Attribute { id, raw: value << 8 });
    stamina(&mut world, 10, 100);
    stamina(&mut world, 11, 100);
    all(&mut world, OWNER, &[]);
    check(&world, 100, 100, Some(25), Some(0), None);
    for skill in learned {
        assert!(world.skills.skill(skill).is_none());
        rank(&mut world, skill, 1);
    }
    all(&mut world, OTHER, &lists);
    check(&world, 100, 100, Some(25), Some(0), None);
    let apply = |world: &mut ClientWorld, index: usize| {
        let (state, stats) = &lists[index];
        set(world, OWNER, *state, stats);
    };
    // Increased Stamina boosts the displayed maximum. Current stamina
    // remains server-owned even above the separately reported base maximum.
    apply(&mut world, 0);
    check(&world, 100, 130, Some(25), Some(0), None);
    apply(&mut world, 1);
    check(&world, 100, 130, Some(32), Some(0), None);
    apply(&mut world, 2);
    check(&world, 100, 130, Some(32), Some(0), Some(13));
    apply(&mut world, 3);
    check(&world, 100, 130, Some(32), Some(12), Some(13));
    stamina(&mut world, 10, 130);
    check(&world, 130, 130, Some(32), Some(12), Some(13));
    stamina(&mut world, 11, 120);
    check(&world, 130, 156, Some(32), Some(12), Some(13));
    for (state, _) in &lists {
        clear(&mut world, *state);
    }
    check(&world, 130, 120, Some(25), Some(0), None);

    let mut rejoin = barbarian(&learned);
    stamina(&mut rejoin, 10, 130);
    stamina(&mut rejoin, 11, 100);
    all(&mut rejoin, OWNER, &lists);
    check(&rejoin, 130, 100, None, None, None);
    load_act(&mut rejoin);
    check(&rejoin, 130, 130, Some(32), Some(12), Some(13));
    all(&mut rejoin, OWNER, &[]);
    check(&rejoin, 130, 100, Some(25), Some(0), None);
}
