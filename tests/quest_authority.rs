//! Offline checks of quest records across difficulty changes and secondary quest messages.
use d2_gs::d2gs::decode_world;
use d2_gs::d2gs_messages::s2c::QuestSpecial;
use d2_gs::npc_menu::{MenuEntry, item_service_of};
use d2r_client_core::presentation::quest::QuestPresenter;
use d2r_client_core::quest_view::QuestViews;
use d2r_client_core::wire::npc_rows::{AKARA_CLASS, source_hire_row, town_rows};
use d2r_client_core::wire::quest_scroll::{QuestScroll, ScrollKind};
use d2r_client_core::world::{ClientWorld, SessionMode};

fn receive(world: &mut ClientWorld, frame: &[u8]) {
    let (event, used) = decode_world(frame).unwrap().unwrap();
    assert_eq!(used, frame.len());
    world.apply(&event);
}

fn record(world: &mut ClientWorld, unit: u8, guid: u32, words: &[(usize, u16)]) {
    let mut frame = [0; 103];
    frame[0] = 0x28;
    frame[1] = unit;
    frame[2..6].copy_from_slice(&guid.to_le_bytes());
    for &(index, word) in words {
        let start = 7 + 2 * index;
        frame[start..start + 2].copy_from_slice(&word.to_le_bytes());
    }
    receive(world, &frame);
}

#[test]
fn hell_menu_rewards_require_a_current_record_and_never_grant_points() {
    let mut world = ClientWorld::new("Sage");
    world.set_session_mode(SessionMode::RealmGame);
    let mut views = QuestViews::default();
    let mut panel = QuestPresenter::default();
    let respec = |w: &ClientWorld| {
        town_rows(
            AKARA_CLASS,
            w.npc_menu_record.as_ref(),
            true,
            w.quest_difficulty().unwrap(),
            0,
        )
        .respec
    };
    let services = [
        (154, 3, MenuEntry::Imbue),
        (511, 35, MenuEntry::AddSockets),
        (512, 38, MenuEntry::Personalize),
    ];
    world.set_difficulty(1);
    record(&mut world, 6, 0, &[(1, 1), (3, 2), (35, 2), (38, 2), (41, 2)]);
    assert!(respec(&world));
    assert!(views.request_quest_data(&world, 0));
    panel.update(views.publish(&world).as_ref(), false, 0);
    world.set_difficulty(2);
    assert!(views.request_quest_data(&world, 1));
    assert!(!views.request_quest_data(&world, 2));
    let mut flags = [0; 97];
    flags[0] = 0x29;
    flags[3] = 1;
    for &(_, q, _) in &services {
        flags[1 + 2 * q] = 2;
    }
    receive(&mut world, &flags);
    let mut status = [0; 42];
    status[0] = 0x52;
    status[41] = 3;
    receive(&mut world, &status);
    panel.update(views.publish(&world).as_ref(), true, 4);
    assert!(panel.progress().is_none());
    assert!(!respec(&world));
    assert_eq!(world.quests.log_status().unwrap().get(40), Some(3));
    assert_eq!(world.quests.log_status().unwrap().get(41), None);
    for &(class, _, _) in &services {
        assert!(item_service_of(class, world.npc_menu_record.as_ref()).is_none());
    }

    // Hell can offer the unused reset without a pending bit. NPC records can enable rows only.
    record(&mut world, 1, 7, &[(1, 1), (3, 6), (35, 0x22), (38, 0x12)]);
    assert!(respec(&world));
    assert!(world.quest_record.is_none());
    for &(class, _, entry) in &services {
        assert_eq!(item_service_of(class, world.npc_menu_record.as_ref()).unwrap().entry, entry);
    }
    record(&mut world, 6, 0, &[(1, 1), (3, 1), (35, 1), (38, 1), (41, 1), (47, 0x8000)]);
    panel.update(views.publish(&world).as_ref(), true, 4);
    let progress = panel.progress().unwrap();
    assert_eq!(progress.client.status(40), 3);
    assert_eq!(progress.player.word(41), Some(1));
    let current = world.quest_record.as_ref().unwrap();
    assert_eq!(current.flag(47, 15), Some(true));
    assert_eq!(current.flag(47, 16), None);
    assert_eq!(current.word(48), None);
    assert!(!respec(&world));
    for &(class, _, _) in &services {
        assert!(item_service_of(class, world.npc_menu_record.as_ref()).is_none());
    }
    assert_eq!(world.skills.skill_points(), None);
    world.set_difficulty(0);
    assert!(!respec(&world));
    assert!(views.publish(&world).is_none());
}

#[test]
fn secondary_values_cannot_unlock_hiring_or_complete_a_waiting_scroll() {
    let mut world = ClientWorld::new("Sage");
    world.set_difficulty(2);
    record(&mut world, 6, 0, &[]);
    let mut panel = QuestPresenter::default();
    let mut views = QuestViews::default();
    let mut scroll = QuestScroll::default();
    assert!(scroll.toggle(ScrollKind::Deciphered));
    for (quest, words) in [
        (1u16, [3u16, 5, 12, 0, 0, 0]),
        (2, [0x0201, 0, 0, 0, 0, 0]),
        (23, [0; 6]),
        (36, [513, 0, 0, 0, 0, 0]),
        (13, [6, 0, 0, 0, 0, 0]),
        (4, [4, 2, 1, 0, 3, 0]),
    ] {
        let payload: Vec<u8> = words.into_iter().flat_map(u16::to_le_bytes).collect();
        let mut frame = vec![0x50];
        frame.extend_from_slice(&quest.to_le_bytes());
        frame.extend_from_slice(&payload);
        receive(&mut world, &frame);
        assert_eq!(scroll.on_quest_special(&QuestSpecial { quest, payload }), quest == 4);
        assert_eq!(scroll.view.waiting, quest != 4);
        panel.update(views.publish(&world).as_ref(), true, 4);
        let progress = panel.progress().unwrap();
        assert_eq!((progress.client.den(), progress.client.soldiers()), (Some(3), Some(12)));
        assert_eq!(progress.client.status(26), 0);
        assert_eq!(progress.player.word(26), Some(0));
        for class in [150, 515] {
            assert_eq!(
                source_hire_row(class, world.npc_menu_record.as_ref(), Some(7)),
                Some(false)
            );
        }
    }
    assert_eq!(scroll.view.shown_order(), Some(&[4, 2, 1, 0, 3, 0]));
    let log = panel.progress().unwrap().client;
    assert_eq!(log.stone_order(), Some([4, 2, 1, 0, 3]));
    assert_eq!(log.tomb_offset(), Some(6));
    assert_eq!(world.quests.values().count(), 6);
    record(&mut world, 1, 7, &[(2, 1), (36, 1)]);
    for class in [150, 515] {
        assert_eq!(
            source_hire_row(class, world.npc_menu_record.as_ref(), Some(7)),
            Some(true)
        );
    }
}

#[test]
fn relic_steps_are_status_writes_but_anya_effects_never_supply_counts() {
    let mut world = ClientWorld::new("Sage");
    world.set_difficulty(2);
    record(&mut world, 6, 0, &[]);
    let mut list = [0; 42];
    list[0] = 0x52;
    list[1 + 18] = 3;
    list[1 + 37] = 5;
    receive(&mut world, &list);
    receive(&mut world, &[0x50, 1, 0, 3, 0, 5, 0, 12, 0, 0, 0, 0, 0, 0, 0]);
    let mut views = QuestViews::default();
    let mut panel = QuestPresenter::default();
    for state in 1..=7 {
        receive(&mut world, &[0x5D, 16, 0, state, 0, 0]);
        panel.update(views.publish(&world).as_ref(), true, 2);
        let client = panel.progress().unwrap().client;
        assert_eq!((client.status(16), client.status(18)), (0, state));
        assert_eq!(world.quests.log_status().unwrap().get(18), Some(3));
    }
    // A reward drop sound and an interaction ending are independent of the two counters.
    receive(&mut world, &[0x5D, 33, 0x10, 0, 0x23, 1]);
    receive(&mut world, &[0x5D, 33, 0x20, 0, 0, 0]);
    panel.update(views.publish(&world).as_ref(), true, 4);
    let log = panel.progress().unwrap().client;
    assert_eq!((log.den(), log.soldiers(), log.status(37)), (Some(3), Some(12), 5));
    assert_eq!(log.status(18), 7);
}

// The forward trip requires Terror's End. Access to Act V is committed on arrival.
#[test]
fn first_tyrael_trip_accepts_completed_terrors_end_without_prior_act_five_access() {
    let mut world = ClientWorld::new("Sage");
    world.set_difficulty(2);
    let row = |w: &ClientWorld, expansion| {
        town_rows(367, w.npc_menu_record.as_ref(), expansion, w.quest_difficulty().unwrap(), 0).travel
    };
    record(&mut world, 6, 0, &[]);
    let mut flags = [0; 97];
    flags[0] = 0x29;
    flags[1 + 2 * 26] = 1;
    receive(&mut world, &flags);
    let mut status = [0; 42];
    status[0] = 0x52;
    status[1 + 26] = 5;
    receive(&mut world, &status);
    receive(&mut world, &[0x5D, 23, 1, 0, 0, 0]);
    let mut notice = [0; 15];
    notice[..2].copy_from_slice(&[0x50, 23]);
    receive(&mut world, &notice);
    assert_eq!(row(&world, true), None);

    record(&mut world, 1, 7, &[(26, 1)]);
    assert_eq!(row(&world, false), None);
    assert_eq!(row(&world, true), Some(MenuEntry::TravelToHarrogath));
    let player = world.quest_record.as_ref().unwrap();
    assert_eq!((player.word(26), player.word(28)), (Some(0), Some(0)));

    world.set_difficulty(0);
    assert_eq!(row(&world, true), None);
    record(&mut world, 6, 0, &[(26, 1)]);
    assert_eq!(row(&world, true), Some(MenuEntry::TravelToHarrogath));
    assert_eq!(world.quest_record.as_ref().unwrap().word(28), Some(0));
}

#[test]
fn malformed_player_records_cannot_add_or_retract_confirmed_travel() {
    let mut world = ClientWorld::new("Sage");
    world.set_difficulty(2);
    let mut views = QuestViews::default();
    let travel = |w: &ClientWorld| town_rows(367, w.npc_menu_record.as_ref(), true, 2, 0).travel;

    // A type 6 frame with a nonzero GUID is neither a player nor an NPC update.
    record(&mut world, 6, 9, &[(26, 1)]);
    assert!(world.npc_menu_record.is_none());
    assert!(views.publish(&world).is_none());
    assert_eq!(travel(&world), None);

    record(&mut world, 6, 0, &[(6, 1)]);
    let player = views.publish(&world).unwrap();
    record(&mut world, 1, 9, &[(26, 1)]);
    assert_eq!(travel(&world), Some(MenuEntry::TravelToHarrogath));
    let menu = world.npc_menu_record.clone();
    for (unit, guid) in [(6, 9), (6, 0x8000_0000), (0, 0)] {
        record(&mut world, unit, guid, &[]);
        assert_eq!(world.npc_menu_record, menu);
        assert_eq!(travel(&world), Some(MenuEntry::TravelToHarrogath));
        assert!(std::sync::Arc::ptr_eq(&player, &views.publish(&world).unwrap()));
    }

    record(&mut world, 6, 0, &[]);
    assert_eq!(travel(&world), None);
    assert_eq!(world.npc_menu_record, world.quest_record);
    assert_eq!(world.quest_record.as_ref().unwrap().word(6), Some(0));
    assert_eq!(world.quests.last_seq(), 2);
}

#[test]
fn same_difficulty_rejoin_requires_fresh_service_offers_and_confirmed_points() {
    use d2_gs::skill_packets::stat::SKILL_POINTS;

    let join = || {
        let mut world = ClientWorld::new("Sage");
        world.set_session_mode(SessionMode::RealmGame);
        world.set_difficulty(2);
        world
    };
    let services = [
        (154, 3, MenuEntry::Imbue),
        (511, 35, MenuEntry::AddSockets),
        (512, 38, MenuEntry::Personalize),
    ];
    let mut first = join();
    receive(&mut first, &[0x1D, SKILL_POINTS, 2]);
    record(&mut first, 6, 0, &[(3, 2), (35, 2), (38, 2)]);
    for &(class, _, entry) in &services {
        assert_eq!(item_service_of(class, first.npc_menu_record.as_ref()).unwrap().entry, entry);
    }

    let mut joined = join();
    let mut flags = [0; 97];
    flags[0] = 0x29;
    let mut status = [0; 42];
    status[0] = 0x52;
    for &(_, q, _) in &services {
        flags[1 + 2 * q] = 2;
        status[1 + q] = 2;
    }
    receive(&mut joined, &flags);
    receive(&mut joined, &status);
    assert!(joined.npc_menu_record.is_none());
    assert!(joined.quest_record.is_none());
    assert_eq!(joined.skills.skill_points(), None);

    // One new NPC offer cannot restore the other two pending services or grant a point.
    record(&mut joined, 1, 7, &[(35, 2)]);
    for &(class, q, entry) in &services {
        let offered = item_service_of(class, joined.npc_menu_record.as_ref()).map(|service| service.entry);
        assert_eq!(offered, (q == 35).then_some(entry));
    }
    assert!(joined.quest_record.is_none());
    receive(&mut joined, &[0x1D, SKILL_POINTS, 2]);
    for _ in 0..2 {
        record(&mut joined, 6, 0, &[(1, 1), (3, 1), (35, 1), (38, 1)]);
        for &(class, _, _) in &services {
            assert!(item_service_of(class, joined.npc_menu_record.as_ref()).is_none());
        }
        assert_eq!(joined.skills.skill_points(), Some(2));
        assert_eq!(joined.hud.attributes.get(&u16::from(SKILL_POINTS)).copied(), Some(2));
    }
}
