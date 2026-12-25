use super::*;

fn ready_partner() -> Facts {
    Facts {
        ready: true,
        local: Some(1),
        position: Some((100, 100)),
        partner: Some(Partner {
            id: 2,
            name: "Pal".into(),
            class: 3,
            level: 99,
            unit: Some(PartnerUnit { generation: 7, drawn: [110., 100.], confirmed: (110, 100), travel: None }),
            ..Partner::default()
        }),
        gold: Some(5000),
        ..Facts::default()
    }
}

fn script(text: &str) -> DuoScript {
    DuoScript::new(parse(text).expect("parses"), None, "a".into())
}

/// Ticks every 100 ms from `from` until `until` and returns the actions.
fn run(s: &mut DuoScript, facts: &Facts, from: u64, until: u64) -> Vec<String> {
    let mut out = Vec::new();
    let mut t = from;
    while t <= until {
        if let Some(d) = s.tick_with(t, facts, |_| {}) {
            out.push(format!("{d:?}"));
        }
        t += 100;
    }
    out
}

#[test]
fn parses_every_verb_and_rejects_bad_lines() {
    let text = "case meet\n1000 Partner\n9000 Near 4 # comment\n5000 Walk 6 -3 walk\n5000 SeeTravel\n\
        case party\n100 Invite\n100 Accept\n100 LeaveParty\n100 Hostile on\n100 Squelch off\n3000 AwaitParty invited\n\
        3000 AwaitRelation from hostile on\ncase chat\n100 Say hello there\n100 Whisper psst\n100 Overhead hi\n\
        3000 AwaitLog hello there\n2000 NoLog secret\n3000 AwaitOverhead hi\ncase trade\n100 TradeRequest\n\
        3000 AwaitTrade 3,5\n3000 AwaitPartnerName\n100 TradeAgree\n100 TradeGold 1000\n100 TradeOffer\n100 TradeOffer rin\n\
        3000 AwaitOurItem\n3000 AwaitTheirItem\n3000 AwaitOurGold 1000\n3000 AwaitTheirGold 1000\n3000 AwaitPartnerAccepted\n\
        3000 AwaitUnlocked\n3000 AwaitClosed done\n100 Mark\n3000 GoldDelta -1000\n3000 Received\n3000 Gave\n\
        100 Panel party\n3000 Shot party\n500 Wait\n100 Leave\n";
    let steps = parse(text).unwrap();
    assert_eq!(steps.len(), 39);
    assert_eq!(steps[2].verb, Verb::Walk { dx: 6, dy: -3, run: false });
    assert_eq!(steps[8].verb, Verb::Relation { kind: RelationKind::Squelch, on: false });
    assert_eq!(steps[10].verb, Verb::AwaitRelation { from_partner: true, bit: relation::HOSTILE, on: true });
    assert_eq!(steps[11].verb, Verb::Say("hello there".into()));
    assert_eq!(steps[11].case, "chat");
    assert_eq!(steps[18].verb, Verb::AwaitTrade(vec![3, 5]));
    assert_eq!(steps[21].verb, Verb::Button(TradeButton::Gold(1000)));
    assert_eq!(steps[23].verb, Verb::TradeOffer(Some("rin".into())));
    assert_eq!(steps[32].verb, Verb::GoldDelta(-1000));
    for bad in ["Partner", "100 Bogus", "100 Near", "100 Hostile maybe", "100 AwaitTrade x", "100 Say", "case"] {
        assert!(parse(bad).is_err(), "{bad:?} must not parse");
    }
}

#[test]
fn waits_for_a_steady_world_then_acts_once_per_step() {
    let mut s = script("case party\n5000 Partner\n100 Invite\n5000 AwaitParty in\n");
    let mut facts = ready_partner();
    facts.ready = false;
    assert!(run(&mut s, &facts, 0, 2000).is_empty());
    facts.ready = true;
    // Ready hold (3 s) plus the partner's steady time, then one invite.
    let acts = run(&mut s, &facts, 2100, 9000);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("PartyInvite { player: 2 }"), "{acts:?}");
    facts.local_party = Some(0);
    facts.partner.as_mut().unwrap().party = Some(0);
    run(&mut s, &facts, 9100, 9300);
    assert!(s.finished());
    assert_eq!(s.results(), &[("party".to_string(), true, String::new())]);
}

#[test]
fn a_timed_out_step_fails_its_case_and_skips_the_rest() {
    let mut s = script("case a\n1000 AwaitParty in\n100 Invite\ncase b\n100 Say hi\n");
    let facts = ready_partner();
    let acts = run(&mut s, &facts, 0, 6000);
    // The invite of the failed case is skipped; case b still runs.
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("Say"), "{acts:?}");
    let r = s.results();
    assert_eq!(r.len(), 2);
    assert!(!r[0].1 && r[0].2.contains("timed out"), "{r:?}");
    assert!(r[1].1);
}

#[test]
fn chat_lines_go_through_the_typed_line_parser() {
    let mut s = script("case c\n100 Whisper psst\n100 Overhead hey\n3000 AwaitLog psst\n2000 NoLog nope\n3000 AwaitOverhead hey\n");
    let mut facts = ready_partner();
    let acts = run(&mut s, &facts, 0, 3200);
    assert_eq!(acts.len(), 2, "{acts:?}");
    assert!(acts[0].contains("Whisper") && acts[0].contains("Pal"), "{acts:?}");
    assert!(acts[1].contains("Overhead"), "{acts:?}");
    facts.log = vec![(4, "Pal whispers: psst".into())];
    facts.overhead = vec!["hey".into()];
    run(&mut s, &facts, 3300, 7000);
    assert!(s.finished());
    assert!(s.results()[0].1, "{:?}", s.results());
    assert_eq!(s.log_seq(), 4);
}

#[test]
fn trade_offer_picks_a_plain_one_by_one_bag_item_and_checks_the_round_trip() {
    let mut s = script("case t\n100 Mark\n100 TradeOffer\n3000 AwaitOurItem\n3000 AwaitTheirItem\n3000 AwaitClosed done\n3000 Gave\n3000 Received\n3000 GoldDelta 1000\n");
    let mut facts = ready_partner();
    facts.bag = vec![
        BagItem { id: 10, code: "tbk".into(), at: Location::Bag { column: 0, row: 0 }, size: Some([1, 2]) },
        BagItem { id: 11, code: "hp5".into(), at: Location::Bag { column: 1, row: 0 }, size: Some([1, 1]) },
        BagItem { id: 12, code: "rin".into(), at: Location::Bag { column: 2, row: 0 }, size: Some([1, 1]) },
    ];
    facts.held = [("rin".to_string(), 1), ("tbk".to_string(), 1)].into();
    let acts = run(&mut s, &facts, 0, 3200);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("item_id: 12") && acts[0].contains("column: 0, row: 0"), "{acts:?}");
    facts.ours = vec![(12, "rin".into())];
    facts.theirs = vec![(40, "amu".into())];
    facts.trade = Some(TradeView { window_state: 0, closed: Some(0x0D), ..TradeView::default() });
    run(&mut s, &facts, 3300, 3600);
    assert!(!s.finished(), "a close needs a window seen open first");
    facts.trade = Some(TradeView { window_state: 3, ..TradeView::default() });
    run(&mut s, &facts, 3610, 3610);
    facts.trade = Some(TradeView { window_state: 0, closed: Some(0x0D), ..TradeView::default() });
    run(&mut s, &facts, 3620, 3650);
    facts.ours.clear();
    facts.theirs.clear();
    facts.bag.retain(|b| b.id != 12);
    facts.held = [("amu".to_string(), 1), ("tbk".to_string(), 1)].into();
    facts.gold = Some(6000);
    run(&mut s, &facts, 3700, 5000);
    assert!(s.finished());
    assert!(s.results()[0].1, "{:?}", s.results());
}

#[test]
fn near_runs_toward_the_partner_and_shot_waits_for_the_frame() {
    let dir = std::env::temp_dir().join(format!("duo-shot-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let mut s = DuoScript::new(parse("case n\n9000 Near 3\n3000 Shot here\n").unwrap(), Some(dir.clone()), "b".into());
    let mut facts = ready_partner();
    let acts = run(&mut s, &facts, 0, 4800);
    assert!(acts.iter().all(|a| a.contains("Move") && a.contains("x: 110")), "{acts:?}");
    assert_eq!(acts.len(), 2, "one run, then one repeat after {NEAR_REPEAT_MS} ms: {acts:?}");
    facts.position = Some((108, 100));
    let mut asked = Vec::new();
    for t in [4900, 5000] {
        s.tick_with(t, &facts, |p| asked.push(p));
    }
    assert_eq!(asked.len(), 1);
    std::fs::write(&asked[0], b"png").unwrap();
    s.tick_with(5100, &facts, |_| {});
    assert!(s.finished());
    assert!(s.results()[0].1);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn see_travel_needs_a_travel_and_a_stop() {
    let mut s = script("case v\n5000 SeeTravel\n");
    let mut facts = ready_partner();
    run(&mut s, &facts, 0, 3500);
    assert!(!s.finished());
    facts.partner.as_mut().unwrap().unit.as_mut().unwrap().travel = Some(true);
    run(&mut s, &facts, 3600, 4000);
    assert!(!s.finished());
    facts.partner.as_mut().unwrap().unit.as_mut().unwrap().travel = None;
    run(&mut s, &facts, 4100, 4200);
    assert!(s.finished() && s.results()[0].1);
}

#[test]
fn relation_awaits_read_the_published_flags() {
    let mut s = script("case h\n100 Hostile on\n3000 AwaitRelation to hostile on\n3000 AwaitRelation from hostile off\n");
    let mut facts = ready_partner();
    let acts = run(&mut s, &facts, 0, 3100);
    assert!(acts[0].contains("Relation") && acts[0].contains("Hostile") && acts[0].contains("on: true"), "{acts:?}");
    facts.partner.as_mut().unwrap().flags_to = Some(relation::HOSTILE);
    facts.partner.as_mut().unwrap().flags_from = Some(0);
    run(&mut s, &facts, 3200, 3400);
    assert!(s.finished() && s.results()[0].1, "{:?}", s.results());
}

#[test]
fn loot_uses_the_party_action_and_waits_for_each_published_direction() {
    let mut s = script("case loot\n100 Loot on\n3000 AwaitRelation to loot on\n3000 AwaitRelation from loot off\n100 Loot off\n");
    let mut facts = ready_partner();
    let acts = run(&mut s, &facts, 0, 3100);
    assert_eq!(acts.len(), 1);
    assert!(acts[0].contains("PartyLoot { player: 2, allow: true }"));
    facts.partner.as_mut().unwrap().flags_to = Some(relation::LOOT);
    // Unknown incoming flags must not pass the 'off' check.
    assert!(run(&mut s, &facts, 3200, 3500).is_empty());
    facts.partner.as_mut().unwrap().flags_from = Some(relation::SQUELCH);
    let acts = run(&mut s, &facts, 3600, 3900);
    assert_eq!(acts.len(), 1);
    assert!(acts[0].contains("PartyLoot { player: 2, allow: false }"));
    assert!(s.finished() && s.results()[0].1);
}

#[test]
fn portal_uses_the_tome_then_waits_for_an_open_blue_portal_and_the_destination() {
    let mut s = script("case portal\n100 OpenPortal\n5000 Portal 1\n");
    let mut f = ready_partner();
    f.level = Some(3);
    f.bag.push(BagItem { id: 10, code: "tbk".into(), at: Location::Bag { column: 0, row: 0 }, size: Some([1, 2]) });
    f.portals = vec![(11, 59, 1, [102., 100.]), (12, 60, 2, [101., 100.])];
    let acts = run(&mut s, &f, 0, 3300);
    assert_eq!(acts.len(), 1);
    assert!(acts[0].contains("UseItem(10)"));
    f.portals.push((13, 59, 2, [115., 100.]));
    assert!(matches!(s.tick_with(3400, &f, |_| {}), Some(Do::Act(Action::Move { target: Position { x: 115, y: 100 }, .. }))));
    f.position = Some((114, 100));
    assert!(matches!(s.tick_with(3500, &f, |_| {}), Some(Do::OperatePortal(13))));
    assert!(!s.finished());
    f.level = Some(1);
    run(&mut s, &f, 3600, 3700);
    assert!(s.finished() && s.results()[0].1);
}

#[test]
fn offers_back_the_received_code() {
    let mut s = script("case t
3000 AwaitTheirItem
100 TradeOffer received
");
    let mut facts = ready_partner();
    facts.theirs = vec![(40, "amu".into())];
    facts.bag = vec![
        BagItem { id: 12, code: "rin".into(), at: Location::Bag { column: 2, row: 0 }, size: Some([1, 1]) },
        BagItem { id: 40, code: "amu".into(), at: Location::Bag { column: 3, row: 0 }, size: Some([1, 1]) },
    ];
    let acts = run(&mut s, &facts, 0, 3200);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("item_id: 40"), "{acts:?}");
}

#[test]
fn waypoint_runs_operates_and_travels_from_the_menu() {
    let mut s = script("case w\n60000 Waypoint 1\n");
    let mut facts = ready_partner();
    facts.level = Some(75);
    let acts = run(&mut s, &facts, 0, 7000);
    assert_eq!(acts.len(), 2, "search runs every WP_SEARCH_MS: {acts:?}");
    assert!(acts[0].contains("x: 100, y: 60") && acts[1].contains("x: 60, y: 100"), "{acts:?}");
    s.run.last_send = 0;
    s.on_object(900, 237, (130, 100));
    let acts = run(&mut s, &facts, 7100, 8500);
    assert_eq!(acts.len(), 1, "one run per repeat period: {acts:?}");
    assert!(acts[0].contains("Move") && acts[0].contains("x: 130, y: 100"), "a run to the waypoint's cell: {acts:?}");
    facts.position = Some((128, 101));
    let acts = run(&mut s, &facts, 8600, 8600);
    assert_eq!(acts, vec!["OperateWaypoint(900)".to_string()]);
    assert!(run(&mut s, &facts, 8700, 12500).is_empty(), "no second operate before the menu wait ends");
    assert_eq!(run(&mut s, &facts, 12600, 12600), vec!["OperateWaypoint(900)".to_string()]);
    facts.menu = Some(900);
    assert_eq!(run(&mut s, &facts, 12700, 12900), vec!["WaypointTravel { object: 900, level: 1 }".to_string()]);
    facts.level = Some(1);
    run(&mut s, &facts, 13000, 13100);
    assert!(!s.finished(), "the menu is still open");
    facts.menu = None;
    run(&mut s, &facts, 13200, 13300);
    assert!(s.finished() && s.results()[0].1, "{:?}", s.results());
}

#[test]
fn waypoint_passes_at_once_in_the_level_and_ignores_other_objects() {
    let mut s = script("case w\n5000 Waypoint 1\n");
    let mut facts = ready_partner();
    facts.level = Some(1);
    s.on_object(5, 30, (1, 1));
    assert!(s.waypoint.is_none());
    let acts = run(&mut s, &facts, 0, 3200);
    assert!(acts.is_empty() && s.finished() && s.results()[0].1, "{acts:?} {:?}", s.results());
    assert_eq!(parse("10 Waypoint 1").unwrap()[0].verb, Verb::Waypoint(1));
    assert!(parse("10 Waypoint").is_err() && parse("10 Waypoint x").is_err());
}

/// tcpip-mp 1212: the skill, cast, monster, experience, partner state / rate / cast and recorder verbs.
#[test]
fn parses_the_tcpip_mp_verbs() {
    let text = "case rates\n3000 Select right 122\n100 Cast right monster 6 700\n100 Cast left point 5 -2\n100 Cast right partner\n\
        100 Cast right self 2\n30000 Hunt 8\n100 MarkXp\n9000 XpGained\n3000 AwaitPartnerState 49 on\n3000 AwaitPartnerState 300 off\n\
        3000 AwaitPartnerRate fcr = 105\n3000 AwaitPartnerRate attack >= 130\n3000 AwaitPartnerRate velocity < 0\n\
        5000 AwaitPartnerCast 36\n100 Record on\n100 Record off\n";
    let steps = parse(text).unwrap();
    assert_eq!(steps.len(), 16);
    assert_eq!(steps[0].verb, Verb::Select { left: false, skill: 122 });
    assert_eq!(steps[1].verb, Verb::Cast { left: false, target: CastTarget::Monster, count: 6, every_ms: 700 });
    assert_eq!(steps[2].verb, Verb::Cast { left: true, target: CastTarget::Point(5, -2), count: 1, every_ms: CAST_EVERY_MS });
    assert_eq!(steps[3].verb, Verb::Cast { left: false, target: CastTarget::Partner, count: 1, every_ms: CAST_EVERY_MS });
    assert_eq!(steps[4].verb, Verb::Cast { left: false, target: CastTarget::Own, count: 2, every_ms: CAST_EVERY_MS });
    assert_eq!(steps[5].verb, Verb::Hunt(8));
    assert_eq!(steps[8].verb, Verb::AwaitPartnerState { state: 49, on: true });
    assert_eq!(steps[10].verb, Verb::AwaitPartnerRate { kind: RateKind::Fcr, cmp: Cmp::Eq, value: 105 });
    assert_eq!(steps[11].verb, Verb::AwaitPartnerRate { kind: RateKind::Attack, cmp: Cmp::Ge, value: 130 });
    assert_eq!(steps[12].verb, Verb::AwaitPartnerRate { kind: RateKind::Velocity, cmp: Cmp::Lt, value: 0 });
    assert_eq!(steps[13].verb, Verb::AwaitPartnerCast(36));
    assert_eq!(steps[15].verb, Verb::Record(false));
    for bad in ["100 Select up 1", "100 Select right", "100 Cast right", "100 Cast right there", "100 Cast right point 1",
        "100 Cast right monster 1 2 3", "100 Hunt", "100 AwaitPartnerState 512 on", "100 AwaitPartnerRate speed = 1",
        "100 AwaitPartnerRate fcr ~ 1", "100 Record maybe", "100 XpGained now"] {
        assert!(parse(bad).is_err(), "{bad:?} must not parse");
    }
}

#[test]
fn select_resends_until_the_server_confirms_and_casts_go_out_counted() {
    let mut s = script("case cast\n9000 Select right 36\n5000 Cast right monster 3 500\n");
    let mut facts = ready_partner();
    // Ready hold (3 s): then the select; again after RESELECT_MS without the confirmation.
    let acts = run(&mut s, &facts, 0, 3000 + RESELECT_MS + 100);
    assert_eq!(acts.iter().filter(|a| a.contains("Select { left: false, skill: 36 }")).count(), 2, "{acts:?}");
    facts.right_skill = Some(36);
    let t = 3000 + RESELECT_MS + 200;
    assert!(run(&mut s, &facts, t, t + 100).is_empty(), "the confirmation passes the select");
    // No monster yet: the cast waits.
    assert!(run(&mut s, &facts, t + 200, t + 1500).is_empty());
    facts.monsters = vec![(77, (104, 100)), (78, (130, 100))];
    let acts = run(&mut s, &facts, t + 1600, t + 4000);
    assert_eq!(acts.len(), 3, "{acts:?}");
    assert!(acts.iter().all(|a| a.contains("Unit { unit_type: 1, unit_id: 77 }")), "the nearest monster: {acts:?}");
    assert!(s.finished());
    assert_eq!(s.results(), &[("cast".to_string(), true, String::new())]);
}

#[test]
fn a_self_cast_goes_out_at_the_heros_own_subtile() {
    // GPU run Ss (tcpip-mp 1212): a cast on our own unit was refused by the window's guard (UnknownUnit(1)), so
    // Burst of Speed never left the client. A self skill is sent at the hero's position, as a press sends it.
    let mut s = script("case bos\n5000 Cast right self 1\n");
    let facts = ready_partner();
    let acts = run(&mut s, &facts, 0, 3500);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("Point { x: 100, y: 100 }"), "the hero's subtile: {acts:?}");
    assert!(s.finished());
    assert_eq!(s.results(), &[("bos".to_string(), true, String::new())]);
}

#[test]
fn hunt_runs_to_the_nearest_monster_and_xp_follows_the_mark() {
    let mut s = script("case kill\n30000 Hunt 6\n100 MarkXp\n9000 XpGained\n");
    let mut facts = ready_partner();
    facts.xp = Some(1000);
    let acts = run(&mut s, &facts, 0, 3200);
    assert_eq!(acts.len(), 1, "no monster: the first search point: {acts:?}");
    assert!(acts[0].contains("Move"), "{acts:?}");
    facts.monsters = vec![(9, (120, 100))];
    let acts = run(&mut s, &facts, 3300, 3400);
    assert!(acts[0].contains("x: 120, y: 100"), "toward the monster: {acts:?}");
    facts.position = Some((116, 100));
    assert!(run(&mut s, &facts, 3500, 4000).is_empty(), "within 6: Hunt and MarkXp pass");
    facts.xp = Some(1450);
    run(&mut s, &facts, 4100, 4300);
    assert!(s.finished());
    assert_eq!(s.results(), &[("kill".to_string(), true, String::new())]);
}

#[test]
fn partner_states_rates_and_casts_are_awaited() {
    let mut s = script("case seen\n9000 AwaitPartnerState 49 on\n9000 AwaitPartnerRate attack > 120\n9000 AwaitPartnerRate fcr = 105\n9000 AwaitPartnerCast 36\n9000 AwaitPartnerState 49 off\n");
    let mut facts = ready_partner();
    assert!(run(&mut s, &facts, 0, 4000).is_empty());
    let p = facts.partner.as_mut().unwrap();
    p.states = Some(vec![49, 172]);
    p.rates = Some((105, 148));
    p.cast = Some((36, 4));
    // The cast serial at the step's start does not count: the next serial does.
    run(&mut s, &facts, 4100, 4500);
    assert!(!s.finished());
    facts.partner.as_mut().unwrap().cast = Some((36, 5));
    run(&mut s, &facts, 4600, 4700);
    assert!(!s.finished(), "Fanaticism still on");
    facts.partner.as_mut().unwrap().states = Some(vec![172]);
    run(&mut s, &facts, 4800, 4900);
    assert!(s.finished());
    assert_eq!(s.results(), &[("seen".to_string(), true, String::new())]);
}

#[test]
fn a_rejoin_reads_its_numbered_role_file() {
    let dir = std::env::temp_dir().join(format!("duo-game-script-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let base = dir.join("b.txt");
    std::fs::write(&base, "100 Wait\n").unwrap();
    std::fs::write(dir.join("b-g2.txt"), "100 Leave\n").unwrap();
    assert_eq!(game_script(base.clone(), 1), base);
    assert_eq!(game_script(base.clone(), 2), dir.join("b-g2.txt"));
    assert_eq!(game_script(base.clone(), 3), base, "no b-g3.txt: the base file");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn back_runs_to_the_spot() {
    let mut s = script("case home\n100 Spot\n500 Wait\n9000 Back 3\n");
    let mut facts = ready_partner();
    run(&mut s, &facts, 0, 3000);
    facts.position = Some((140, 90));
    let acts = run(&mut s, &facts, 3100, 3600);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("x: 100, y: 100"), "{acts:?}");
    facts.position = Some((102, 101));
    run(&mut s, &facts, 3700, 3800);
    assert!(s.finished());
    assert_eq!(s.results(), &[("home".to_string(), true, String::new())]);
    assert!(parse("100 Back").is_err() && parse("100 Spot 1").is_err());
}

#[test]
fn a_named_tome_is_offered_into_an_empty_grid_and_its_quantity_is_awaited() {
    let mut s = script("case tome\n100 TradeOffer tbk\n3000 AwaitOurItem\n3000 AwaitQuantity 220 = 0\ncase got\n3000 AwaitQuantity 220 >= 10\n");
    let mut facts = ready_partner();
    facts.bag = vec![
        BagItem { id: 10, code: "tbk".into(), at: Location::Bag { column: 0, row: 0 }, size: Some([1, 2]) },
        BagItem { id: 12, code: "rin".into(), at: Location::Bag { column: 2, row: 0 }, size: Some([1, 1]) },
    ];
    facts.quantities = [(220, 12)].into();
    let acts = run(&mut s, &facts, 0, 3300);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("item_id: 10") && acts[0].contains("column: 0, row: 0"), "{acts:?}");
    facts.ours = vec![(10, "tbk".into())];
    run(&mut s, &facts, 3400, 4500);
    assert!(!s.finished(), "the quantity is still 12");
    // The trade went through: the server's 0x22 drops our Town Portal quantity to 0 (or takes the row away).
    facts.quantities.clear();
    run(&mut s, &facts, 4600, 4800);
    facts.quantities = [(220, 12)].into();
    run(&mut s, &facts, 4900, 5100);
    assert!(s.finished());
    assert_eq!(s.results().iter().map(|r| r.1).collect::<Vec<_>>(), [true, true], "{:?}", s.results());

    // A tome is not offered into a grid that already holds an item, nor picked without its code.
    let mut s = script("case busy\n100 TradeOffer tbk\n");
    facts.ours = vec![(12, "rin".into())];
    run(&mut s, &facts, 0, 3300);
    assert!(!s.results()[0].1, "{:?}", s.results());
    assert!(parse("100 AwaitQuantity 220 >= 1").is_ok());
    assert!(parse("100 AwaitQuantity 220 ~ 1").is_err() && parse("100 AwaitQuantity 220").is_err());
}

/// Runs wait for the window's walk route and retry on the next tick. `Walk` stays straight.
#[test]
fn runs_follow_the_walk_route_and_wait_for_its_answer() {
    let mut s = script("case near\n20000 Near 3\ncase walk\n5000 Walk 6 0\n");
    let mut facts = ready_partner();
    let mv = |x: u16, y: u16| Do::Act(Action::Move { target: Position { x, y }, run: true });
    assert!(run(&mut s, &facts, 0, 2900).is_empty(), "the ready hold");
    let d = s.tick_with(3000, &facts, |_| {}).expect("a run to the partner");
    assert!(s.routed(d, facts.position, |_, _| None).is_none(), "no route answer yet: nothing goes out");
    let d = s.tick_with(3100, &facts, |_| {}).expect("sent again on the next tick, not after the repeat period");
    let routed = s.routed(d, facts.position, |here, to| {
        assert_eq!((here, to), ((100, 100), (110, 100)));
        Some((104, 96))
    });
    assert_eq!(format!("{routed:?}"), format!("{:?}", Some(mv(104, 96))));
    facts.position = Some((108, 100));
    let d = s.tick_with(3200, &facts, |_| {}).expect("Near passes and the walk's one run goes out in the same tick");
    let kept = s.routed(d, facts.position, |_, _| panic!("Walk is not routed"));
    assert_eq!(format!("{kept:?}"), format!("{:?}", Some(mv(114, 100))));
}

/// Two independent local worlds. A partner's cast or gain must never credit the observer.
#[test]
fn party_xp_requires_a_separate_confirmed_gain_for_each_client() {
    use crate::world::ClientWorld;
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::party_roster::{Decoded, SRV_PLAYER_JOIN, decode};

    fn joined(local: u32, xp: u32) -> ClientWorld {
        let players = [(1u32, 1u8, "Sage"), (2, 3, "Vale")];
        let (id, class, name) = players[(local - 1) as usize];
        let mut world = ClientWorld::new(name);
        world.apply(&WorldEvent::PlayerAssigned {
            id, class, name: name.as_bytes().to_vec(), position: Position { x: 100, y: 100 },
        });
        for (player, class, name) in players {
            let mut frame = [0u8; 36];
            frame[..3].copy_from_slice(&[SRV_PLAYER_JOIN, 36, 0]);
            frame[3..7].copy_from_slice(&player.to_le_bytes());
            frame[7] = class;
            frame[8..8 + name.len()].copy_from_slice(name.as_bytes());
            frame[24..28].copy_from_slice(&[2, 0, 7, 0]); // level 2, party 7
            let Decoded::Frame(Some(packet), 36) = decode(&frame) else { panic!("join") };
            world.apply(&WorldEvent::Roster(packet));
        }
        world.apply(&WorldEvent::Attribute { id: 12, raw: 2 });
        world.apply(&WorldEvent::Attribute { id: 13, raw: xp });
        world
    }

    let mut host = joined(1, 600);
    let mut guest = joined(2, 800);
    let facts = |world: &ClientWorld| world_facts(world, &crate::wire::Wire::new(), true, 0);
    let mut caster = script("case kill\n5000 AwaitParty in\n5000 MarkXp\n5000 Cast right monster\n5000 XpGained");
    let mut observer = script("case share\n5000 AwaitParty in\n5000 MarkXp\n5000 AwaitPartnerCast 36\n5000 XpGained");
    let mut a = facts(&host);
    let mut b = facts(&guest);
    assert_eq!(a.partner.as_ref().unwrap().id, 2);
    assert_eq!(b.partner.as_ref().unwrap().id, 1);
    a.monsters.push((77, (104, 100)));
    // The attached movement tracker supplies the remote cast serial after world_facts.
    b.partner.as_mut().unwrap().cast = Some((36, 4));
    assert!(run(&mut observer, &b, 0, 3500).is_empty());
    let actions = run(&mut caster, &a, 0, 3500);
    assert_eq!(actions.len(), 1);
    assert!(actions[0].contains("unit_id: 77"));
    assert!(!caster.finished() && !observer.finished());

    host.apply(&WorldEvent::ExperienceGain(24));
    assert!(run(&mut caster, &facts(&host), 3600, 3800).is_empty());
    assert_eq!(caster.results(), &[("kill".to_string(), true, String::new())]);
    assert_eq!(facts(&host).xp, Some(624));
    assert_eq!(facts(&guest).xp, Some(800));
    b.partner.as_mut().unwrap().cast = Some((36, 5));
    assert!(run(&mut observer, &b, 3600, 4000).is_empty());
    assert!(!observer.finished(), "a cast and the caster's XP cannot satisfy the guest");
    guest.apply(&WorldEvent::ExperienceGain(17));
    let after = facts(&guest);
    assert_eq!(after.xp, Some(817));
    assert!(run(&mut observer, &after, 4100, 4300).is_empty());
    assert_eq!(observer.results(), &[("share".to_string(), true, String::new())]);
    assert_eq!(facts(&host).xp, Some(624));
}

#[test]
fn parses_the_squelch_and_no_room_verbs() {
    let steps = parse("case s\n8000 NoOverhead squelch test\n9000 AwaitNoRoom local\n9000 AwaitNoRoom partner\n100 Kept\n").unwrap();
    assert_eq!(steps[0].verb, Verb::NoOverhead("squelch test".into()));
    assert_eq!(steps[1].verb, Verb::AwaitNoRoom(true));
    assert_eq!(steps[2].verb, Verb::AwaitNoRoom(false));
    assert_eq!(steps[3].verb, Verb::Kept);
    for bad in ["100 NoOverhead", "100 AwaitNoRoom", "100 AwaitNoRoom both", "100 Kept x"] {
        assert!(parse(bad).is_err(), "{bad:?} must not parse");
    }
}

#[test]
fn no_overhead_passes_at_its_timeout_and_fails_at_the_first_match() {
    let mut s = script("case quiet\n2000 NoOverhead squelchtest\ncase loud\n2000 NoOverhead squelchtest\n");
    let mut facts = ready_partner();
    facts.overhead = vec!["other text".into()];
    // The steps start after the ready hold (3 s).
    run(&mut s, &facts, 0, 4900);
    assert_eq!(s.results().len(), 0, "the first case still waits");
    run(&mut s, &facts, 5000, 5000);
    assert_eq!(s.results(), &[("quiet".to_string(), true, String::new())]);
    facts.overhead = vec!["squelchtest".into()];
    run(&mut s, &facts, 5100, 5200);
    assert!(s.finished());
    assert!(!s.results()[1].1 && s.results()[1].2.contains("squelchtest"), "{:?}", s.results());
}

#[test]
fn await_no_room_reads_the_side_of_the_last_answer() {
    let mut s = script("case local\n3000 AwaitNoRoom local\ncase partner\n3000 AwaitNoRoom partner\n");
    let mut facts = ready_partner();
    facts.trade = Some(TradeView { window_state: 3, no_room: Some(false), ..TradeView::default() });
    run(&mut s, &facts, 0, 3500);
    assert!(s.results().is_empty(), "a partner answer does not pass the local await");
    facts.trade = Some(TradeView { window_state: 3, no_room: Some(true), last_action: Some(0x09), ..TradeView::default() });
    run(&mut s, &facts, 3600, 3700);
    assert_eq!(s.results()[0], ("local".to_string(), true, String::new()));
    run(&mut s, &facts, 3800, 7000);
    assert!(!s.results()[1].1, "{:?}", s.results());
    let mut s = script("case partner\n3000 AwaitNoRoom partner\n");
    facts.trade = Some(TradeView { window_state: 3, no_room: Some(false), ..TradeView::default() });
    run(&mut s, &facts, 0, 3400);
    assert!(s.finished() && s.results()[0].1, "{:?}", s.results());
}

#[test]
fn kept_waits_until_the_cancelled_offer_is_back_in_the_bag() {
    let mut s = script("case c\n100 Mark\n100 TradeOffer isc\n3000 Kept\n");
    let mut facts = ready_partner();
    facts.bag = vec![BagItem { id: 21, code: "isc".into(), at: Location::Bag { column: 0, row: 0 }, size: Some([1, 1]) }];
    facts.held = [("isc".to_string(), 1)].into();
    // The offer goes out when the ready hold ends (3 s); Kept follows on the next tick.
    let acts = run(&mut s, &facts, 0, 3000);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert!(acts[0].contains("item_id: 21"), "{acts:?}");
    // Offered: on our trade page, no longer held in the bag.
    facts.ours = vec![(21, "isc".into())];
    facts.held.clear();
    run(&mut s, &facts, 3300, 3400);
    assert!(!s.finished());
    // The cancel restored it.
    facts.ours.clear();
    facts.held = [("isc".to_string(), 1)].into();
    run(&mut s, &facts, 3500, 3600);
    assert!(s.finished() && s.results()[0].1, "{:?}", s.results());
}

#[test]
fn the_trade_edge_role_files_parse() {
    for (role, text) in [("a", include_str!("../../tools/duo/trade-edges/a.txt")), ("b", include_str!("../../tools/duo/trade-edges/b.txt"))] {
        let steps = parse(text).unwrap_or_else(|e| panic!("{role}: {e}"));
        let cases: std::collections::BTreeSet<&str> = steps.iter().map(|s| s.case.as_str()).collect();
        for case in ["meet", "squelch_hides_overhead", "own_scroll_offer", "accept_reset", "hostile_keeps_overhead", "hostile_off", "partner_departure"] {
            assert!(cases.contains(case), "{role}: {case}");
        }
    }
}
