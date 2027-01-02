use super::*;
use crate::merchant_price_view::PriceWire;
use crate::presentation::vendor_prices::{self, StoreFacts};
use d2_gs::item_commands::{ItemGuid, ItemStat, STAT_QUANTITY};
use d2_gs::quest_record::{QUEST_RECORD_BYTES, QuestRecord};
use d2_items::items::{ItemTail, StatLists, TailField, WireDurability};
use d2r_assets::item_catalog::{ItemCatalog, ItemCode, STAT_ITEM_EXTRA_STACK};
use d2r_ui::merchant_prices::RepairTip;
use std::sync::{Arc, LazyLock};

const BAG: Location = Location::Bag { column: 0, row: 0 };
const JAV: u32 = 3;

fn inventory() -> LiveItems {
    static CATALOG: LazyLock<Arc<ItemCatalog>> = LazyLock::new(|| {
        d2r_assets::gamefiles::require();
        Arc::new(crate::classic_tables::item_catalog("enUS").expect("classic item catalog"))
    });
    let mut items = LiveItems::with_server_columns(Some(Arc::clone(&CATALOG)), &crate::server_stats::ServerColumns::Installed);
    items.set_player(1);
    items
}

/// Normal javelins, 40 left. A zero maximum omits the current durability on the wire.
fn javelins(slot: u32, max: u32) -> ItemPacket {
    let (mode, page, action) = if slot == 0 { (0, 1, ItemAction::PutInContainer) } else { (1, 0, ItemAction::Equip) };
    let mut w = Bits::default();
    w.put(ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED, 32).put(101, 10).put(mode, 3).put(slot, 4).put(0, 8).put(page, 3);
    w.put(u32::from_le_bytes(*b"jav "), 32).put(0, 3).put(30, 7).put(2, 4).put(0, 1).put(0, 1);
    w.put(max, 8);
    if max != 0 {
        w.put(max, 9);
    }
    w.put(40, 9).put(511, 9);
    crate::live_items::tests::owned(action, JAV, (0, 1), d2_items::items::decode_item_bits(&w.bytes))
}

fn tail(item: &mut LiveItem) -> &mut ItemTail {
    let InstanceTail::Decoded { tail, .. } = &mut item.tail else { panic!("expected decoded stack") };
    tail
}

#[test]
fn repair_requires_the_first_types_own_repair_flag() {
    let types = repair_types(b"Code\tEquiv1\tRepair\njave\tthro\t1\nthro\t\t1\nblocked\tthro\t0\nunknown\tthro\t?\n");
    assert_eq!(types, BTreeSet::from(["jave".to_owned(), "thro".to_owned()]));
    assert!(repair_types(b"Code\tThrowable\njave\t1\n").is_empty());
}

#[test]
#[ignore = "requires installed item and pricing tables (D2R_GAME_FILES)"]
fn installed_empty_sockets_repair_quote_and_request_agree_until_confirmed_wear_changes() {
    let files = d2r_assets::gamefiles::require();
    let catalog = Arc::new(ItemCatalog::load(files, "enUS"));
    let columns = crate::server_stats::ServerColumns::read_d2r(files).unwrap();
    let mut items = LiveItems::with_server_columns(Some(catalog), &columns);
    items.set_player(1);
    let (mut stock, mut desk) = (MerchantStock::new(), TradeDesk::new());
    stock.open(NPC, StoreMode::Trade);
    stock.set_repair(true);
    let opened = stock.opens();
    // Identified superior Bardiche with three empty sockets and +10% maximum durability.
    let mut w = Bits::default();
    let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED | ItemFlags::SOCKETED;
    w.put(flags, 32).put(101, 10).put(0, 3).put(0, 4).put(0, 8).put(1, 3);
    w.put(u32::from_le_bytes(*b"bar "), 32).put(0, 3).put(50, 7).put(3, 4).put(0, 1).put(0, 1).put(0, 3);
    w.put(50, 8).put(50, 9).put(3, 4).put(75, 9).put(30, 7).put(511, 9);
    const WEAPON: u32 = 3;
    let packet = crate::live_items::tests::owned(ItemAction::PutInContainer, WEAPON, (0, 1), d2_items::items::decode_item_bits(&w.bytes));
    items.apply(&packet);
    let mut wire = PriceWire::default();
    wire.on_item(&packet, &items);
    let feed = vendor_prices::load_feed();
    let store = StoreFacts {
        npc_class: Some(154), // Charsi
        player_level: Some(30),
        reduced_prices: Some(0),
        quest_record: QuestRecord::from_bytes(&[0; QUEST_RECORD_BYTES]),
        player: Some(1),
        ..Default::default()
    };
    let prices = |items: &LiveItems| vendor_prices::compute(&feed, &[], false, items, &store, &|item| wire.header(item));
    let snapshot = items.get(WEAPON).unwrap().clone();
    let durability = |items: &LiveItems| {
        let item = items.get(WEAPON).unwrap();
        items.resolve_view(item, BAG, &mut Vec::new()).unwrap().hover.durability
    };
    use crate::presentation::{HoverCount, HoverField};
    assert_eq!(durability(&items), HoverField::Value(HoverCount { current: 50, max: 55, max_final: true }));
    let before = prices(&items);
    assert!(matches!(before.repair_tip(WEAPON), Some(RepairTip::Cost(_))));
    assert_eq!(before.repair_all_price().unwrap().gold, 0, "bag excluded from Repair All");

    let request = |desk: &TradeDesk, items: &LiveItems| {
        require_store_open(&stock, opened)?;
        desk.repair(NPC, WEAPON, BAG, &TradeFacts { stock: &stock, items, gold: Some(0), bank: Some(0) })
    };
    let command = request(&desk, &items).unwrap();
    assert_eq!(command, TradeCommand::Repair { npc: NPC, item: WEAPON, item_mode: ITEM_MODE_STORED, durability: 50 });
    assert_eq!(command.encode(), [0x35, 0x40, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 50, 0, 0, 0]);
    desk.sent(command, opened, 0);
    assert_eq!(request(&desk, &items), Err(TradeRefused::Pending(command)));
    let done = desk.on_connected_result(&result(1, RESULT_REPAIRED, u32::MAX), Some(opened));
    assert!(matches!(done[..], [TradeCompletion { end: TradeEnd::Answered { outcome: TradeOutcome::Repaired, .. }, .. }]));
    assert_eq!(items.get(WEAPON), Some(&snapshot), "only a stat update changes durability");
    assert_eq!(prices(&items), before);
    items.apply_stat(&ItemStat { item: ItemGuid(WEAPON), stat: 72, value: 55, layer: 0 });
    assert_eq!(durability(&items), HoverField::Value(HoverCount { current: 55, max: 55, max_final: true }));
    assert_eq!(prices(&items).repair_tip(WEAPON), Some(RepairTip::NoLine));
    assert!(matches!(request(&desk, &items), Err(TradeRefused::Unresolved(_))));
}

#[test]
#[ignore = "requires installed item and pricing tables (D2R_GAME_FILES)"]
fn classic_stacks_selected_quote_sends_one_repair_and_waits_for_confirmed_quantity() {
    let (mut items, mut stock, mut desk) = (inventory(), MerchantStock::new(), TradeDesk::new());
    stock.open(NPC, StoreMode::Trade);
    stock.set_repair(true);
    let opened = stock.opens();
    let packet = javelins(0, 20);
    items.apply(&packet);
    let mut wire = PriceWire::default();
    wire.on_item(&packet, &items);
    let feed = vendor_prices::load_feed();
    let store = StoreFacts {
        npc_class: Some(154), // Charsi
        player_level: Some(30),
        reduced_prices: Some(0),
        quest_record: QuestRecord::from_bytes(&[0; QUEST_RECORD_BYTES]),
        player: Some(1),
        ..Default::default()
    };
    let prices = |items: &LiveItems| vendor_prices::compute(&feed, &[], false, items, &store, &|item| wire.header(item));
    let snapshot = items.get(JAV).unwrap().clone();
    assert_eq!(items.entry(&snapshot).unwrap().max_stack, Some(60));
    assert!(matches!(&snapshot.tail, InstanceTail::Decoded { tail, .. } if tail.quantity == TailField::Value(40)));
    let before = prices(&items);
    assert!(matches!(before.repair_tip(JAV), Some(RepairTip::Cost(_))));
    assert_eq!(before.repair_all_price().unwrap().gold, 0, "bag excluded from Repair All");

    let request = |desk: &TradeDesk, items: &LiveItems| {
        require_store_open(&stock, opened)?;
        desk.repair(NPC, JAV, BAG, &TradeFacts { stock: &stock, items, gold: Some(0), bank: Some(0) })
    };
    let command = request(&desk, &items).unwrap();
    assert_eq!(command, TradeCommand::Repair { npc: NPC, item: JAV, item_mode: ITEM_MODE_STORED, durability: 20 });
    assert_eq!(command.encode(), [0x35, 0x40, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 20, 0, 0, 0]);
    desk.sent(command, opened, 0);
    assert_eq!(request(&desk, &items), Err(TradeRefused::Pending(command)));
    let done = desk.on_connected_result(&result(1, RESULT_REPAIRED, u32::MAX), Some(opened));
    assert!(matches!(done[..], [TradeCompletion { end: TradeEnd::Answered { outcome: TradeOutcome::Repaired, .. }, .. }]));
    assert_eq!(items.get(JAV), Some(&snapshot), "neither request nor receipt refills locally");
    assert_eq!(prices(&items), before);
    items.apply_stat(&ItemStat { item: ItemGuid(JAV), stat: STAT_QUANTITY, value: 60, layer: 0 });
    assert_eq!(prices(&items).repair_tip(JAV), Some(RepairTip::NoLine));
    assert!(matches!(request(&desk, &items), Err(TradeRefused::Unresolved(_))));
}

#[test]
#[ignore = "requires installed item tables (D2R_GAME_FILES)"]
fn classic_stacks_selected_refill_rechecks_item_type_and_location() {
    let (mut items, mut stock, desk) = (inventory(), MerchantStock::new(), TradeDesk::new());
    stock.open(NPC, StoreMode::Trade);
    let old = stock.opens();
    items.apply(&javelins(4, 0));
    let hand = Location::Equipment(4);
    let request = |stock: &MerchantStock, items: &LiveItems, from| {
        desk.repair(NPC, JAV, from, &TradeFacts { stock, items, gold: None, bank: None })
    };
    assert_eq!(request(&stock, &items, hand), Err(TradeRefused::NotSmith));
    stock.open(NPC, StoreMode::Trade);
    stock.set_repair(true);
    assert_eq!(require_store_open(&stock, old), Err(TradeRefused::StaleStoreOpen));
    assert_eq!(request(&stock, &items, BAG), Err(TradeRefused::NotOwnAt));
    let command = request(&stock, &items, hand).unwrap();
    assert_eq!(command, TradeCommand::Repair { npc: NPC, item: JAV, item_mode: ITEM_MODE_EQUIPPED, durability: 0 });
    assert_eq!(command.encode(), [0x35, 0x40, 0, 0, 0, 3, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);

    let original = items.get(JAV).unwrap().clone();
    let mut row = items.entry(&original).unwrap().clone();
    assert!(needs_refill(&row, 40));
    row.max_stack = None;
    assert!(!needs_refill(&row, 40));
    row.max_stack = Some(60);
    row.stackable = Some(false);
    assert!(!needs_refill(&row, 40));
    row.stackable = Some(true);
    row.services.throwable = None;
    assert!(!needs_refill(&row, 40));
    row.services.throwable = Some(true);
    row.type_code.clear();
    assert!(!needs_refill(&row, 40), "throwable alone cannot qualify an unknown type");

    let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM;
    let mut blocked = with_durability(&items, JAV, flags, 20, Some(20), vec![(StatListKind::Base, STAT_INDESTRUCTIBLE)]);
    tail(&mut blocked).quantity = TailField::Value(40);
    assert_eq!(repair_durability(&blocked, &items), Err(TradeRefused::NotRepairable));
    let mut extra = with_durability(&items, JAV, flags, 20, Some(20), vec![(StatListKind::Base, STAT_ITEM_EXTRA_STACK)]);
    tail(&mut extra).quantity = TailField::Value(60);
    assert!(matches!(repair_durability(&extra, &items), Err(TradeRefused::Unresolved(_))), "bonus capacity alone");

    let mut check = |edit: fn(&mut LiveItem)| {
        let mut item = original.clone();
        edit(&mut item);
        items.insert_for_test(item);
        request(&stock, &items, hand)
    };
    assert_eq!(check(|i| i.holder = Holder::Unit { unit_type: 0, unit_id: 2 }), Err(TradeRefused::NotOwnAt));
    assert_eq!(check(|i| i.place = Place::Stash { x: 0, y: 0 }), Err(TradeRefused::NotOwnAt));
    assert_eq!(check(|i| i.flags = Some(ItemFlags(ItemFlags::ITEM))), Err(TradeRefused::NotRepairable));
    assert_eq!(check(|i| i.flags = Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::ETHEREAL))), Err(TradeRefused::NotRepairable));
    assert_eq!(check(|i| tail(i).durability = TailField::Absent), Ok(command));
    let refusals: &[(&str, fn(&mut LiveItem))] = &[
        ("unknown item", |i| i.code = None),
        ("quiver", |i| i.code = ItemCode::new("aqv")),
        ("unknown quantity", |i| tail(i).quantity = TailField::NotDecoded),
        ("absent quantity", |i| tail(i).quantity = TailField::Absent),
        ("full stack", |i| tail(i).quantity = TailField::Value(60)),
        ("above base", |i| tail(i).quantity = TailField::Value(61)),
        ("undecoded durability", |i| tail(i).durability = TailField::NotDecoded),
        ("missing current", |i| tail(i).durability = TailField::Value(WireDurability { max: 20, current: None })),
        ("unknown stats", |i| tail(i).stat_lists = StatLists::NotDecoded),
    ];
    for &(reason, edit) in refusals {
        assert!(matches!(check(edit), Err(TradeRefused::Unresolved(_))), "{reason}");
    }
    assert_eq!(desk.pending(), None);
}
