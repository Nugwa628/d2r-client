//! Connected level, source and point controls. No socket or process-wide ruleset changes.
use super::*;
use crate::casts::{CastAim, CastFacts, CastGuard, CastRefusal, SkillCosts};
use crate::ui::skill_use::{Rule, UseTable};
use d2_gs::d2gs::{Position, decode_world};
use d2_gs::d2r::{ALL_CAPABILITIES, CAP_MONSTER_STATUS, CAP_WARLOCK, Profile, REQUIRED_CAPABILITIES};
use d2_gs::item_commands::{ItemGuid, ItemStat, UseReply};
use d2_gs::skill_casts::CastHand;
use d2_gs::skill_packets::{SkillEntry, SkillPacket};
use d2_items::items::{BodyLoc, ItemAction, ItemFlags};
use d2r_assets::item_catalog::{CatalogFiles, ItemCatalog};

#[cfg(all(windows, feature = "world"))]
#[path = "starter_controls.rs"]
mod starter_controls;

const PLAYER: u32 = 3;
const TELEPORT: u16 = 54;
const ITEM: u32 = 0x1234;
const BOLT: u16 = 395;
const ENTROPY: u16 = 397;
const CHAINS: u16 = 399;
const ABYSS: u16 = 402;
const LAYER: u16 = (BOLT << 6) | 5;

fn receive(world: &mut ClientWorld, bytes: &[u8]) {
    let (event, used) = decode_world(bytes).unwrap().unwrap();
    assert_eq!(used, bytes.len());
    world.apply(&event);
    charged_skills::on_item_event(world, &event);
}

fn update(world: &mut ClientWorld, skill: u16, hard: u8, bonus: u8) {
    receive(world, &SkillPacket::Update { unit_type: 0, unit_id: PLAYER, skill, hard, bonus, remove: false }.encode());
}

fn setup() -> (ClientWorld, SkillRequirementsTable, UseTable, CastGuard) {
    setup_as(7, BOLT)
}

fn setup_as(class: u8, skill: u16) -> (ClientWorld, SkillRequirementsTable, UseTable, CastGuard) {
    let files = d2r_assets::gamefiles::require();
    let mut world = ClientWorld::new("Sage");
    use std::sync::{Arc, OnceLock};
    static CATALOG: OnceLock<Arc<ItemCatalog>> = OnceLock::new();
    let catalog = CATALOG.get_or_init(|| Arc::new(ItemCatalog::load(files, "enUS")));
    // Isolate save-column decoding from the test process's default server profile.
    world.items = crate::live_items::LiveItems::with_server_columns(
        Some(Arc::clone(catalog)),
        &crate::server_stats::ServerColumns::Installed,
    );
    receive(&mut world, &[0x03, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0]);
    world.apply(&WorldEvent::PlayerAssigned {
        id: PLAYER,
        class,
        name: b"Sage".to_vec(),
        position: Position { x: 180, y: 200 },
    });
    receive(&mut world, &[0x1d, 12, 99]);
    receive(&mut world, &[0x1d, 5, 2]);
    receive(&mut world, &[0xaa, 0, PLAYER as u8, 0, 0, 0, 8, 0xff]);
    receive(&mut world, &SkillPacket::List { unit_id: PLAYER, entries: vec![SkillEntry { skill, hard: 0 }] }.encode());
    let uses = UseTable::load(|path| CatalogFiles::read(files, path)).unwrap();
    let costs = SkillCosts::load(|path| CatalogFiles::read(files, path)).unwrap();
    (world, load_skill_requirements().unwrap(), uses, CastGuard::new(Some(costs)))
}

fn native() -> SkillSession {
    SkillSession::new(true, ALL_CAPABILITIES)
}

fn view(world: &ClientWorld, rules: &SkillRequirementsTable) -> presentation::SkillsView {
    skills_view_for(world, Some(rules), native()).unwrap()
}

fn bind_slot(
    world: &mut ClientWorld,
    rules: &SkillRequirementsTable,
    session: SkillSession,
    slot: u8,
    skill: u16,
    source: Option<u32>,
    granted: bool,
) -> bool {
    let binding = presentation::SkillHotkey { skill, side: SkillSide::Right, source };
    let mut bound_sent = false;
    let accepted = Network::bind_hotkey(world, Some(PLAYER), Some(rules), session, slot, binding, granted, |msg| {
        let d2_gs::d2gs_messages::ClientMessage::BindHotkey(m) = msg else { panic!("expected 0x51") };
        if m.skill == 0x7FFF {
            assert_eq!((m.item_id, m.left), (u32::MAX, true));
            assert_ne!(m.hotkey, u16::from(slot), "expected bind/move, not toggle-unbind of target slot");
        } else {
            assert_eq!((m.skill, m.item_id, m.hotkey, m.left), (skill, source.unwrap_or(u32::MAX), u16::from(slot), false));
            bound_sent = true;
        }
        Ok::<(), &str>(())
    });
    assert_eq!(accepted, bound_sent);
    bound_sent
}

fn bind(
    world: &mut ClientWorld,
    rules: &SkillRequirementsTable,
    session: SkillSession,
    skill: u16,
    source: Option<u32>,
    granted: bool,
) -> bool {
    bind_slot(world, rules, session, 15, skill, source, granted)
}

fn plan(
    guard: &mut CastGuard,
    world: &ClientWorld,
    rules: &SkillRequirementsTable,
    skill: u16,
    charged: bool,
    mana: u32,
) -> Result<(), CastRefusal> {
    guard.set_effective_levels(crate::skill_ui_bonus::levels(world).ranks);
    let grants = hand_grants(world, Some(rules), native(), [None, Some(skill)], |id| {
        let own = rules.get(id).unwrap().class == world.hud.class;
        world.resistance.item_grants_skill(&world.hud.attributes, &world.items, id, own) == Some(true)
    });
    let facts = CastFacts {
        player: world.player_id,
        position: Some(Position { x: 180, y: 200 }),
        left_skill: None,
        right_skill: Some(skill),
        mana: Some(mana),
        skills: &world.skills,
        unit_at: &|_, _| None,
        in_town: false,
        granted: &grants,
        skill_delay: false,
        charged_hand: [false, charged],
    };
    guard.plan(&facts, CastHand::Right, CastAim::Point { x: 182, y: 200 }, false).map(|_| ())
}

#[cfg(feature = "world")]
fn observed_level(world: &ClientWorld, session: SkillSession, id: u16) -> Option<u8> {
    let mut guard = CastGuard::new(None);
    guard.set_effective_levels(crate::skill_ui_bonus::levels(world).ranks);
    warlock_effect_level(&guard, world, session, id)
}

#[cfg(feature = "world")]
#[test]
fn chain_cloud_uses_confirmed_equipment_when_the_list_has_only_hard_points() {
    const MIRROR: u16 = 392;
    let (mut world, _, _, _) = setup_as(7, CHAINS);
    receive(&mut world, &SkillPacket::List {
        unit_id: PLAYER,
        entries: vec![
            SkillEntry { skill: CHAINS, hard: 1 },
            SkillEntry { skill: ENTROPY, hard: 8 },
            SkillEntry { skill: MIRROR, hard: 4 },
        ],
    }.encode());
    // The existing fixture grants +2 all skills. Ignore its unrelated item-owned charges.
    equip(&mut world, true);
    let effective = crate::skill_ui_bonus::levels(&world);
    assert_eq!(effective.ranks.get(&ENTROPY), Some(&10));
    assert_eq!(effective.ranks.get(&MIRROR), Some(&6));
    assert_eq!(observed_level(&world, native(), MIRROR), Some(6));
    let hard = world.skills.skill(MIRROR).unwrap();
    assert!(matches!(hard.hard, d2_gs::skill_packets::HardRank::Known(4)));
    assert_eq!(observed_level(&world, SkillSession::new(false, ALL_CAPABILITIES), ENTROPY), None);
    let initial = observed_level(&world, native(), ENTROPY);
    // A current explicit report takes precedence over a computed bonus.
    update(&mut world, ENTROPY, 8, 1);
    assert_eq!(observed_level(&world, native(), ENTROPY), Some(9));
    assert_eq!(initial, Some(10));
}

#[cfg(feature = "world")]
#[test]
fn apocalypse_local_cast_uses_confirmed_equipment_before_explicit_bonus_update() {
    const APOCALYPSE: u16 = 401;
    let (mut world, _, _, _) = setup_as(7, APOCALYPSE);
    receive(&mut world, &SkillPacket::List {
        unit_id: PLAYER,
        entries: vec![SkillEntry { skill: APOCALYPSE, hard: 5 }],
    }.encode());
    equip(&mut world, true);
    let mut guard = CastGuard::new(None);
    guard.set_effective_levels(crate::skill_ui_bonus::levels(&world).ranks);
    assert_eq!(local_cast_skill_level(&guard, &world, native(), CastHand::Right, APOCALYPSE), Some(7));
    assert_eq!(
        local_cast_skill_level(&guard, &world, SkillSession::new(false, ALL_CAPABILITIES), CastHand::Right, APOCALYPSE),
        None
    );
    update(&mut world, APOCALYPSE, 5, 3);
    assert_eq!(local_cast_skill_level(&guard, &world, native(), CastHand::Right, APOCALYPSE), Some(8));
}

#[cfg(feature = "world")]
fn equip_apocalypse_item(world: &mut ClientWorld, oskill_rank: Option<u8>, all_skills: Option<u8>, charge_rank: Option<(u8, u8)>) {
    const APOCALYPSE: u16 = 401;
    let mut bits = d2_items::stream::Writer::default();
    let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED;
    for (value, width) in [
        (flags, 32),
        (101, 10),
        (1, 3),
        (u32::from(BodyLoc::RightArm.raw()), 4),
        (0, 11),
        (u32::from_le_bytes(*b"dgr "), 32),
        (0, 3),
        (1, 7),
        (2, 4),
        (0, 2),
        (16, 8),
        (16, 9),
    ] {
        bits.bits(u64::from(value), width);
    }
    if let Some(rank) = oskill_rank {
        bits.bits(97, 9);
        bits.bits(u64::from(APOCALYPSE), 9);
        bits.bits(u64::from(rank), 6);
    }
    if let Some(all) = all_skills {
        bits.bits(127, 9);
        bits.bits(u64::from(all), 3);
    }
    if let Some((rank, remaining)) = charge_rank {
        let layer = (APOCALYPSE << 6) | u16::from(rank);
        let value = 0x0c00u16 | u16::from(remaining);
        bits.bits(204, 9);
        bits.bits(u64::from(layer), 16);
        bits.bits(u64::from(value), 16);
    }
    bits.bits(511, 9);
    let data = bits.finish();
    let mut packet = vec![0x9d, ItemAction::Equip.raw(), (13 + data.len()) as u8, 0];
    packet.extend(ITEM.to_le_bytes());
    packet.push(0);
    packet.extend(PLAYER.to_le_bytes());
    packet.extend(data);
    receive(world, &packet);
}

#[cfg(feature = "world")]
fn select_hand(world: &mut ClientWorld, left: bool, skill: u16, source: u32) {
    let mut packet = vec![0x23, 0];
    packet.extend(PLAYER.to_le_bytes());
    packet.push(u8::from(left));
    packet.extend(skill.to_le_bytes());
    packet.extend(source.to_le_bytes());
    receive(world, &packet);
}

#[cfg(feature = "world")]
#[test]
fn apocalypse_oskill_absent_from_skill_list_uses_equipment_rank_until_explicit_update() {
    const APOCALYPSE: u16 = 401;
    // Non-Warlock class with no 0x94 entry for Apocalypse; pure oskill (+10) + +2 all skills = rank 12.
    let (mut world, _, _, _) = setup_as(1, TELEPORT);
    equip_apocalypse_item(&mut world, Some(10), Some(2), None);
    assert!(world.skills.skill(APOCALYPSE).is_none());
    let mut guard = CastGuard::new(None);
    guard.set_effective_levels(crate::skill_ui_bonus::levels(&world).ranks);
    assert_eq!(local_cast_skill_level(&guard, &world, native(), CastHand::Right, APOCALYPSE), Some(12));
    assert_eq!(
        local_cast_skill_level(&guard, &world, SkillSession::new(false, ALL_CAPABILITIES), CastHand::Right, APOCALYPSE),
        None
    );
    // Explicit 0x21 update still takes precedence once reported.
    update(&mut world, APOCALYPSE, 0, 20);
    assert_eq!(local_cast_skill_level(&guard, &world, native(), CastHand::Right, APOCALYPSE), Some(20));
}

#[cfg(feature = "world")]
#[test]
fn apocalypse_charge_cast_uses_selected_hand_owner_rank_over_learned_rank() {
    const APOCALYPSE: u16 = 401;
    // Absent from 0x94: charged hand still resolves rank 15 instead of falling back to None / default 1.
    let (mut world, _, _, _) = setup_as(1, TELEPORT);
    equip_apocalypse_item(&mut world, None, None, Some((15, 3)));
    select_hand(&mut world, false, APOCALYPSE, ITEM);
    let mut guard = CastGuard::new(None);
    guard.set_effective_levels(crate::skill_ui_bonus::levels(&world).ranks);
    assert_eq!(local_cast_skill_level(&guard, &world, native(), CastHand::Right, APOCALYPSE), Some(15));
    assert_eq!(
        local_cast_skill_level(&guard, &world, SkillSession::new(false, ALL_CAPABILITIES), CastHand::Right, APOCALYPSE),
        None
    );

    // Learned rank on Left hand + charge rank 15 on Right hand stay distinct per hand.
    let (mut warlock, _, _, _) = setup_as(7, APOCALYPSE);
    equip_apocalypse_item(&mut warlock, None, None, Some((15, 3)));
    update(&mut warlock, APOCALYPSE, 5, 3);
    select_hand(&mut warlock, true, APOCALYPSE, u32::MAX);
    select_hand(&mut warlock, false, APOCALYPSE, ITEM);
    let mut warlock_guard = CastGuard::new(None);
    warlock_guard.set_effective_levels(crate::skill_ui_bonus::levels(&warlock).ranks);
    assert_eq!(local_cast_skill_level(&warlock_guard, &warlock, native(), CastHand::Right, APOCALYPSE), Some(15));
    assert_eq!(local_cast_skill_level(&warlock_guard, &warlock, native(), CastHand::Left, APOCALYPSE), Some(8));

    // A still-selected depleted charge owner returns None instead of inheriting the learned rank.
    let depleted = WorldEvent::ItemUse(UseReply::Stat(ItemStat {
        item: ItemGuid(ITEM),
        stat: 204,
        value: 0x0c00,
        layer: (APOCALYPSE << 6) | 15,
    }));
    warlock.apply(&depleted);
    assert_eq!(local_cast_skill_level(&warlock_guard, &warlock, native(), CastHand::Right, APOCALYPSE), None);
}

#[cfg(feature = "world")]
#[test]
fn chain_cloud_reads_current_passive_rank_only_in_a_warlock_session() {
    let (mut world, _, _, _) = setup_as(7, CHAINS);
    update(&mut world, CHAINS, 1, 0);
    assert_eq!(observed_level(&world, native(), ENTROPY), None);
    update(&mut world, ENTROPY, 8, 2);
    assert_eq!(observed_level(&world, native(), ENTROPY), Some(10));
    assert_eq!(observed_level(&world, SkillSession::new(false, ALL_CAPABILITIES), ENTROPY), None);
    assert_eq!(observed_level(&world, SkillSession::new(true, ALL_CAPABILITIES & !CAP_WARLOCK), ENTROPY), None);
    world.skills.mark_bonus_stale();
    assert_eq!(observed_level(&world, native(), ENTROPY), None);
    update(&mut world, ENTROPY, 4, 1);
    assert_eq!(observed_level(&world, native(), ENTROPY), Some(5));
}

#[test]
fn zero_and_bonus_only_ranks_do_not_unlock_passive_points() {
    let (mut world, rules, uses, mut guard) = setup();
    update(&mut world, BOLT, 0, 0);
    let zero = view(&world, &rules);
    assert!(zero.effective_ranks.contains(&(BOLT, 0)));
    assert!(zero.learnable.contains(&BOLT));
    assert!(!zero.selectable.iter().any(|s| s.id == BOLT));
    assert!(Rule::with(Some(&uses), false, Some(&zero), Some(200)).unusable(BOLT, None));
    assert!(!bind(&mut world, &rules, native(), BOLT, None, false));
    assert_eq!(plan(&mut guard, &world, &rules, BOLT, false, 200), Err(CastRefusal::NotKnown(BOLT)));

    update(&mut world, BOLT, 0, 2);
    let granted = view(&world, &rules);
    assert!(granted.ranks.contains(&(BOLT, 0)) && granted.effective_ranks.contains(&(BOLT, 2)));
    assert!(granted.selectable.iter().any(|s| s.id == BOLT && s.source.is_none()));
    assert!(!granted.learnable.contains(&CHAINS));
    assert!(bind(&mut world, &rules, native(), BOLT, None, false));
    plan(&mut guard, &world, &rules, BOLT, false, 200).unwrap();

    update(&mut world, BOLT, 1, 2);
    update(&mut world, CHAINS, 1, 0);
    update(&mut world, ENTROPY, 0, 3);
    let passive = view(&world, &rules);
    assert!(passive.learnable.contains(&ENTROPY) && !passive.learnable.contains(&ABYSS));
    assert!(!passive.selectable.iter().any(|s| s.id == ENTROPY));
    assert!(Rule::with(Some(&uses), false, Some(&passive), Some(200)).unusable(ENTROPY, None));
    assert!(!bind(&mut world, &rules, native(), ENTROPY, None, false));
    assert_eq!(plan(&mut guard, &world, &rules, ENTROPY, false, 200), Err(CastRefusal::Passive(ENTROPY)));
    let req = rules.get(ENTROPY).unwrap();
    assert_eq!((req.max_level, req.points), (20, Some(1)));
    assert_eq!(world.skills.request_skill_point(ENTROPY, req, 0).unwrap().encode(), [0x3b, 0x8d, 1]);
    update(&mut world, ENTROPY, 0, 4);
    assert!(view(&world, &rules).learnable.is_empty());
    update(&mut world, ENTROPY, 1, 4);
    let learned = view(&world, &rules);
    assert!(learned.learnable.contains(&ABYSS));
    assert_eq!(learned.remaining, Some(2));
    receive(&mut world, &[0x1d, 5, 1]);
    update(&mut world, ENTROPY, 19, 4);
    let near = view(&world, &rules);
    assert!(near.effective_ranks.contains(&(ENTROPY, 23)) && near.learnable.contains(&ENTROPY));
    assert_eq!(near.remaining, Some(1));
    update(&mut world, ENTROPY, 20, 4);
    assert!(!view(&world, &rules).learnable.contains(&ENTROPY));
}

#[test]
fn missing_capabilities_cannot_authorize_a_warlock_binding() {
    let (mut world, rules, _, _) = setup();
    update(&mut world, BOLT, 1, 0);
    let full = Profile::new(93847, ALL_CAPABILITIES);
    for bit in [CAP_WARLOCK, CAP_MONSTER_STATUS] {
        let subset = Profile::new(93847, ALL_CAPABILITIES & !bit);
        assert!(full.select(&subset.hello().unwrap()).is_err());
        let selection = subset.select(&subset.hello().unwrap()).unwrap();
        let (reply, accepted) = full.answer(&selection).unwrap();
        assert!(!accepted && subset.accepted(&reply).is_err());
    }
    for (enabled, caps) in [
        (false, ALL_CAPABILITIES),
        (true, 0),
        (true, CAP_WARLOCK),
        (true, REQUIRED_CAPABILITIES | CAP_MONSTER_STATUS),
        (true, ALL_CAPABILITIES | (1 << 31)),
    ] {
        let session = SkillSession::new(enabled, caps);
        assert!(skills_view_for(&world, Some(&rules), session).is_none());
        assert!(!bind(&mut world, &rules, session, BOLT, None, false));
    }
    assert!(bind(&mut world, &rules, native(), BOLT, None, false));
}

// Synthetic save rows on an identified base item exercise the decoder, without asserting a possible drop.
fn equip(world: &mut ClientWorld, direct: bool) {
    let mut bits = d2_items::stream::Writer::default();
    let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED;
    for (value, width) in [
        (flags, 32),
        (101, 10),
        (1, 3),
        (u32::from(BodyLoc::RightArm.raw()), 4),
        (0, 11),
        (u32::from_le_bytes(*b"dgr "), 32),
        (0, 3),
        (1, 7),
        (2, 4),
        (0, 2),
        (16, 8),
        (16, 9),
    ] {
        bits.bits(u64::from(value), width);
    }
    if direct {
        if world.hud.class == Some(1) {
            bits.bits(97, 9);
            bits.bits(TELEPORT.into(), 9);
            bits.bits(1, 6);
        }
        bits.bits(97, 9);
        bits.bits(ABYSS.into(), 9);
        bits.bits(3, 6);
        bits.bits(107, 9);
        bits.bits(BOLT.into(), 9);
        bits.bits(2, 3);
        bits.bits(127, 9);
        bits.bits(2, 3);
    }
    for (layer, value) in [(LAYER, 0x0c03u16), (ABYSS << 6, 0x0c03), ((ENTROPY << 6) | 2, 0x0c03)] {
        bits.bits(204, 9);
        bits.bits(layer.into(), 16);
        bits.bits(value.into(), 16);
    }
    bits.bits(511, 9);
    let data = bits.finish();
    let mut packet = vec![0x9d, ItemAction::Equip.raw(), (13 + data.len()) as u8, 0];
    packet.extend(ITEM.to_le_bytes());
    packet.push(0);
    packet.extend(PLAYER.to_le_bytes());
    packet.extend(data);
    receive(world, &packet);
}

fn charges(world: &mut ClientWorld, remaining: u8) {
    let event = WorldEvent::ItemUse(UseReply::Stat(ItemStat {
        item: ItemGuid(ITEM),
        stat: 204,
        value: 0x0c00 | u32::from(remaining),
        layer: LAYER,
    }));
    world.apply(&event);
    charged_skills::on_item_event(world, &event);
}

#[test]
fn own_grants_and_charges_keep_distinct_ranks_owners_and_costs() {
    let (mut world, rules, uses, mut guard) = setup();
    equip(&mut world, true);
    let initial = view(&world, &rules);
    // +2 all skills, +2 single skill, +3 oskill missing from the own list. No spent points.
    assert!(initial.effective_ranks.contains(&(BOLT, 4)));
    assert!(initial.effective_ranks.contains(&(ABYSS, 5)));
    assert!(initial.selectable.iter().any(|s| s.id == ABYSS && s.source.is_none()));
    assert!(!initial.ranks.iter().any(|(id, _)| *id == ABYSS));
    assert!(!initial.learnable.contains(&CHAINS) && !initial.learnable.contains(&ENTROPY));
    assert!(!initial.selectable.iter().any(|s| s.id == ENTROPY || (s.id == ABYSS && s.source.is_some())));
    assert!(!bind(&mut world, &rules, native(), ENTROPY, Some(ITEM), false));
    assert!(!bind(&mut world, &rules, native(), ABYSS, Some(ITEM), false));

    update(&mut world, BOLT, 0, 2);
    let both = view(&world, &rules);
    let rule = Rule::with(Some(&uses), false, Some(&both), Some(0));
    let own = rule.inputs(BOLT, None);
    let item = rule.inputs(BOLT, Some(ITEM));
    assert_eq!((own.level, own.item, own.quantity), (Some(2), false, None));
    assert_eq!((item.level, item.item, item.quantity), (Some(5), true, Some(3)));
    assert!(rule.unusable(BOLT, None) && !rule.unusable(BOLT, Some(ITEM)));
    assert!(matches!(plan(&mut guard, &world, &rules, BOLT, false, 0), Err(CastRefusal::NoMana { .. })));
    assert!(bind(&mut world, &rules, native(), BOLT, None, true));
    assert!(bind(&mut world, &rules, native(), BOLT, Some(ITEM), false));
    assert!(!bind(&mut world, &rules, native(), BOLT, Some(ITEM + 1), false));
    let mut sent = Vec::new();
    charged_skills::select(&world.items, PLAYER, SkillHand::Right, BOLT, ITEM).unwrap().write(&mut sent).unwrap();
    assert_eq!(sent, [0x3c, 0x8b, 1, 0, 0, 0x34, 0x12, 0, 0]);
    assert!(charged_skills::select(&world.items, PLAYER, SkillHand::Right, BOLT, ITEM + 1).is_none());
    receive(&mut world, &[0x23, 0, 3, 0, 0, 0, 0, 0x8b, 1, 0x34, 0x12, 0, 0]);
    assert_eq!(world.hud.right_skill_source, Some(ITEM));
    let charged = charged_skills::has_active_charge(&world.items, PLAYER, BOLT, ITEM);
    assert!(charged);
    plan(&mut guard, &world, &rules, BOLT, charged, 0).unwrap();
    charges(&mut world, 0);
    assert_eq!(world.hud.right_skill_source, None);
    let depleted = view(&world, &rules);
    assert!(depleted.selectable.iter().any(|s| s.id == BOLT && s.source.is_none()));
    assert!(!depleted.selectable.iter().any(|s| s.id == BOLT && s.source == Some(ITEM)));
    assert!(!bind(&mut world, &rules, native(), BOLT, Some(ITEM), false));
    assert!(charged_skills::select(&world.items, PLAYER, SkillHand::Right, BOLT, ITEM).is_none());
}

#[test]
fn fresh_zero_blocks_only_the_own_grant() {
    let (mut world, rules, uses, mut guard) = setup();
    equip(&mut world, true);
    receive(&mut world, &[0x7b, 14, 0x8b, 1, 0xff, 0xff, 0xff, 0xff]);
    receive(&mut world, &[0x7b, 15, 0x8b, 1, 0x34, 0x12, 0, 0]);
    let initial = view(&world, &rules);
    assert_eq!(initial.hotkeys[14].unwrap().source, None);
    assert!(initial.selectable.iter().any(|s| s.id == BOLT && s.source.is_none()));
    plan(&mut guard, &world, &rules, BOLT, false, 200).unwrap();

    update(&mut world, BOLT, 0, 0);
    let current = view(&world, &rules);
    let use_rule = Rule::with(Some(&uses), false, Some(&current), Some(200));
    assert!(use_rule.unusable(BOLT, None));
    assert!(!use_rule.unusable(BOLT, Some(ITEM)));
    assert!(current.selectable.iter().any(|s| s.id == BOLT && s.source == Some(ITEM)));
    let offered = current.selectable.iter().any(|s| s.id == BOLT && s.source.is_none());
    let bound = bind(&mut world, &rules, native(), BOLT, None, true);
    assert_eq!((offered, bound), (false, false));
    assert!(current.hotkeys[14].is_none());
    assert_eq!(current.hotkeys[15].unwrap().source, Some(ITEM));
    assert_eq!(world.hotkeys.slots()[14].unwrap().skill, BOLT);
    assert!(current.learnable.contains(&BOLT));
    assert!(!own_skill_selectable(&world, Some(&rules), native(), BOLT, || false));
    assert_eq!(plan(&mut guard, &world, &rules, BOLT, false, 200), Err(CastRefusal::NotKnown(BOLT)));
    assert!(bind_slot(&mut world, &rules, native(), 13, BOLT, Some(ITEM), false));
    plan(&mut guard, &world, &rules, BOLT, true, 0).unwrap();

    // The equipment remains valid if a later equipment change invalidates the report.
    world.skills.mark_bonus_stale();
    assert_eq!(view(&world, &rules).hotkeys[14].unwrap().source, None);
    assert!(own_skill_selectable(&world, Some(&rules), native(), BOLT, || true));
    plan(&mut guard, &world, &rules, BOLT, false, 200).unwrap();
    update(&mut world, BOLT, 0, 1);
    assert!(bind(&mut world, &rules, native(), BOLT, None, false));
}

#[test]
fn depleted_charge_cannot_borrow_own_hotkey_availability() {
    let (mut world, rules, uses, _) = setup();
    equip(&mut world, false);
    update(&mut world, BOLT, 1, 0);
    receive(&mut world, &[0x7b, 15, 0x8b, 1, 0x34, 0x12, 0, 0]);
    receive(&mut world, &[0x7b, 14, 0x8b, 1, 0x35, 0x12, 0, 0]);
    let initial = view(&world, &rules);
    assert_eq!(initial.hotkeys[15].unwrap().source, Some(ITEM));
    assert!(initial.hotkeys[14].is_none(), "another item's charge cannot supply this slot");
    charges(&mut world, 0);
    let current = view(&world, &rules);
    let rule = Rule::with(Some(&uses), false, Some(&current), Some(200));
    assert!(!rule.unusable(BOLT, None));
    assert!(current.hotkeys[15].is_none());
    assert_eq!(world.hotkeys.slots()[15].unwrap().owner, Some(ITEM));
    charges(&mut world, 1);
    let restored = view(&world, &rules);
    assert_eq!(restored.hotkeys[15].unwrap().source, Some(ITEM));
    assert!(restored.hotkeys[14].is_none());
    assert_eq!(Rule::with(Some(&uses), false, Some(&restored), Some(0)).inputs(BOLT, Some(ITEM)).quantity, Some(1));
}

#[test]
fn warlock_sources_follow_the_skill_class_and_preserve_classic_bindings() {
    let (mut world, rules, _, _) = setup_as(1, TELEPORT);
    equip(&mut world, true);
    let initial = view(&world, &rules);
    assert!(initial.selectable.iter().any(|s| s.id == ABYSS && s.source.is_none()));
    update(&mut world, ABYSS, 0, 0);
    assert!(!view(&world, &rules).selectable.iter().any(|s| s.id == ABYSS));
    assert!(!bind(&mut world, &rules, native(), ABYSS, None, true));
    receive(&mut world, &[0x7b, 15, 0x8b, 1, 0x34, 0x12, 0, 0]);
    assert!(view(&world, &rules).hotkeys[15].is_some());
    charges(&mut world, 0);
    assert!(view(&world, &rules).hotkeys[15].is_none());

    // Prior behavior for classic skills, including an unavailable owner's saved slot.
    update(&mut world, TELEPORT, 0, 0);
    receive(&mut world, &[0x7b, 14, 54, 0, 0x35, 0x12, 0, 0]);
    let grants_teleport = world.resistance.item_grants_skill(&world.hud.attributes, &world.items, TELEPORT, true);
    assert_eq!(grants_teleport, Some(true));
    for (i, session) in [SkillSession::new(false, 0), native()].into_iter().enumerate() {
        let current = skills_view_for(&world, Some(&rules), session).unwrap();
        assert!(current.selectable.iter().any(|s| s.id == TELEPORT && s.source.is_none()));
        assert_eq!(current.hotkeys[14].unwrap().source, Some(ITEM + 1));
        assert!(bind_slot(&mut world, &rules, session, 15 - (i as u8) * 2, TELEPORT, None, true));
    }
}

#[test]
fn explicit_warlock_slot_clears_survive_recharge_and_failed_rebinds() {
    use crate::presentation::SkillHotkey;

    let (mut world, rules, _, _) = setup();
    equip(&mut world, false);
    update(&mut world, BOLT, 2, 0);
    let learned = SkillHotkey {
        skill: BOLT,
        side: SkillSide::Left,
        source: None,
    };
    let charged = SkillHotkey {
        skill: BOLT,
        side: SkillSide::Right,
        source: Some(ITEM),
    };
    receive(&mut world, &[0x7b, 0, 0x8b, 0x81, 0xff, 0xff, 0xff, 0xff]);
    receive(&mut world, &[0x7b, 15, 0x8b, 1, 0x34, 0x12, 0, 0]);
    let first = view(&world, &rules);
    assert_eq!((first.hotkeys[0], first.hotkeys[15]), (Some(learned), Some(charged)));
    let slots = world.hotkeys.clone();
    let mut attempted = false;
    assert!(!Network::bind_hotkey(
        &mut world,
        Some(PLAYER),
        Some(&rules),
        native(),
        15,
        learned,
        false,
        |message| {
            let d2_gs::d2gs_messages::ClientMessage::BindHotkey(m) = message else {
                panic!("expected bind")
            };
            assert_eq!((m.skill, m.left, m.hotkey, m.item_id), (0x7FFF, true, 0, u32::MAX));
            attempted = true;
            Err("write failed")
        }
    ));
    assert!(attempted);
    receive(&mut world, &[0x7b, 16, 0xff, 0x0f, 0xff, 0xff, 0xff, 0xff]);
    assert_eq!(world.hotkeys, slots);

    // Depletion hides the item slot. An explicit clear while hidden must survive refill.
    charges(&mut world, 0);
    assert!(view(&world, &rules).hotkeys[15].is_none());
    assert_eq!(world.hotkeys, slots);
    receive(&mut world, &[0x7b, 15, 0xff, 0x0f, 0x34, 0x12, 0, 0]);
    charges(&mut world, 2);
    let refilled = view(&world, &rules);
    assert!(
        refilled
            .selectable
            .iter()
            .any(|s| s.id == BOLT && s.source == Some(ITEM) && s.quantity == Some(2))
    );
    assert_eq!((refilled.hotkeys[0], refilled.hotkeys[15]), (Some(learned), None));
    assert!(world.hotkeys.slot(15).is_none());
    receive(&mut world, &[0x7b, 15, 0x8b, 1, 0x34, 0x12, 0, 0]);
    // An invalid hand nibble invalidates just its slot, even with a valid skill.
    receive(&mut world, &[0x7b, 0, 0x8b, 0x11, 0xff, 0xff, 0xff, 0xff]);
    let corrected = view(&world, &rules);
    assert_eq!((corrected.hotkeys[0], corrected.hotkeys[15]), (None, Some(charged)));
    assert_eq!((world.hud.left_skill, world.hud.right_skill), (None, None));

    // The slot changes source and hand without changing its id. A delayed
    // refill must neither restore the former owner nor change a confirmed hand.
    receive(&mut world, &[0x7b, 15, 0x8b, 0x81, 0xff, 0xff, 0xff, 0xff]);
    receive(&mut world, &[0x23, 0, 3, 0, 0, 0, 1, 0x8b, 1, 0xff, 0xff, 0xff, 0xff]);
    charges(&mut world, 0);
    charges(&mut world, 3);
    assert_eq!(view(&world, &rules).hotkeys[15], Some(learned));
    assert_eq!((world.hud.left_skill, world.hud.left_skill_source), (Some(BOLT), None));
    receive(&mut world, &[0x7b, 15, 0xff, 0x8f, 0xff, 0xff, 0xff, 0xff]);
    assert!(view(&world, &rules).hotkeys.iter().all(Option::is_none));
    assert_eq!(world.hud.left_skill, Some(BOLT));
}
