//! Tooltip test frames (`TOOLTIP_GPU_DUMP=<dir>`, skipped without it).
//!
//! Draw the window overlay at 1920x1080 with Large Font Mode on over a flat grey background.
//! Each case authors 1.14d item bitstreams (`tooltip_gpu::author_at`), publishes them through
//! `LiveItems`, points at one item (or at nothing for the panel case), optionally holds Shift and right clicks,
//! and draws two frames.
//!
//! Each case checks, from the window's test record of the drawn cards (`item_hints::Quick::drawn`):
//! - the card count (hovered card, then the compare cards) and the hint rows of every card, by installed string key;
//! - exact rows, glyph tints and text pixels for the broken sash and normal and inferior armor, and the panel fills;
//! - white labels and enhanced value spans on superior armor and swords, with plain spear comparison rows;
//! - the GPU pixels of each card's outline and of the divider above a hint block in the installed border colour;
//! - no item request is sent by hovering, Shift or the compare cycle click.
//!
//! item-tooltips 1212: the cases author the retail items themselves (the retail character is a level 99 Barbarian:
//! Bloodletter's "(Barbarian Only)" skills, two dual-wielded throwing spears, Blade of Ali Baba's per-level rows 247 %
//! / 99 %, "Points: 60" of a Minor Healing Potion). Wire ids from the installed tables (record index = `*ID`):
//! uniqueitems The Stone of Jordan 122, Bloodletter 154, Blade of Ali Baba 157; setitems Sigon's Gage 35, Shelter 37,
//! Sabot 38, Wrap 39, Guard 40; magicsuffix "of the Mind" (ring, energy) 300, "of Venom" (weapon dmg-pois) 235;
//! magicprefix "Beryl" (weapon) 409, "Thin" (throwing stack) 593 (wire id = record index + 1, records counted without
//! the `Expansion` separator as `ItemCatalog` does). Item stat lists are written in ascending (stat, param) order, as
//! a 1.14d server writes them. The description shows equal-priority skills in reverse order (Whirlwind, Axe
//! Mastery, Blade Mastery). Blade of Ali Baba's two Ist runes arrive separately. Only Sigon's Visor is missing.
//!
//! Files: `retail_<case>_1920x1080.rgba` and `retail_<case>.json` (cards, rects, rows, crop) per case.
use super::combined_panel_preview::{click_menu, frame};
use super::item_hints::{self, DrawnCard};
use super::tooltip_gpu::{At, Spec, author_at, visible};
use super::tooltip_private::Witness;
use super::*;
use crate::inventory_actions::{BagBirth, ItemRules, PlayerStats};
use crate::item_requirements::RequirementViews;
use crate::live_items::LiveItems;
use crate::merchant_price_view::PriceWire;
use crate::world::PlayerHud;
use d2_items::items::{ItemFlags, ItemPacket};
use d2r_ui::draw;
use d2r_ui::item_tooltip::{self as item_tooltip, Tint};

#[path = "tooltip_lowq.rs"]
mod lowq;
#[path = "tooltip_retail_cpu.rs"]
mod retail_cpu;
#[path = "sunder_tooltip_matrix.rs"]
mod sunder_tooltip_matrix;
#[path = "colossal_jewel_tooltip_matrix.rs"]
mod colossal_jewel_tooltip_matrix;
#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/_hook_tooltip_cases_gpu.rs"));

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const SIZE: [u32; 2] = [WIDTH, HEIGHT];
const EXTENT: [f32; 2] = [WIDTH as f32, HEIGHT as f32];
const PLAYER: u32 = 1;
/// the retail character's class (module note)
const BARBARIAN: u8 = 4;
const ALI_BABA: u32 = 26;
const GREY: [u8; 3] = [40, 40, 40];

/// What the pointer rests on.
#[derive(Clone, Copy, Debug)]
enum Point {
    /// nothing (the panel case)
    Nothing,
    Bag(u32),
    Equipped(u32),
    Stash(u32),
    Belt(u8),
}

/// One authored scene: its items and the character's strength (level 99, module note).
struct World {
    items: Vec<(Spec, At)>,
    strength: u32,
    stash: bool,
}

/// One retail case.
struct Case {
    /// Case number and descriptive name.
    name: &'static str,
    world: usize,
    point: Point,
    shift: bool,
    /// right clicks while Shift is held (the compare cycle)
    right_clicks: usize,
    /// per drawn card: the hint rows by installed string key (`%d` / `%s` keys are matched by their fixed text)
    cards: &'static [&'static [&'static str]],
    /// Exact title when rows are specified, otherwise a title prefix.
    title: &'static str,
    /// Complete body after the title for cases 07–16.
    rows: &'static [&'static str],
    /// Only the leading rows after the title are specified for case 04.
    row_prefix: &'static [&'static str],
    /// Complete comparison bodies including titles, in draw order.
    compare_bodies: &'static [&'static [&'static str]],
    title_tint: Option<Tint>,
}

const EQUIP: &str = item_hints::EQUIP;
const UNEQUIP: &str = item_hints::UNEQUIP;
const DROP: &str = item_hints::DROP;
const MOVE: &str = item_hints::MOVE;
const MOVE_INV: &str = item_hints::MOVE_INVENTORY;
const SHIFT: &str = item_hints::HOLD_SHIFT;
const CURRENT: &str = item_hints::CURRENTLY_EQUIPPED;
const VIEWING: &str = item_hints::VIEWING;
const CYCLE: &str = item_hints::CYCLE;

// body locations (bodylocs.txt rows)
const RIGHT_ARM: u8 = 4;
const LEFT_ARM: u8 = 5;
const RIGHT_RING: u8 = 6;
const LEFT_RING: u8 = 7;
const BELT: u8 = 8;

fn spec(id: u32, code: &'static [u8; 4]) -> Spec {
    Spec::new(id, code)
}

fn leather(id: u32) -> Spec {
    Spec { defense: Some(15), durability: (24, 24), ..spec(id, b"lea ") }
}

fn worlds() -> Vec<World> {
    // A: inferior, normal and superior Leather Armors the character is too weak for, a sash, scrolls; a broken Cracked Sash
    // worn and a Pike the character cannot use.
    let a = |belt: bool| {
        let mut items = vec![
            // lowqualityitems.txt row 3 (zero based). Defense and both durability values come from the packet.
            (Spec { quality: 1, kind: 3, defense: Some(10), durability: (5, 6), ..spec(1, b"lea ") }, At::Bag(0, 0)),
            (leather(2), At::Bag(2, 0)),
            (leather(3), At::Bag(4, 0)),
            // 04 shows the final 16. Author the same pre-bonus 15 as the control, plus 10% (the retail roll is unknown).
            (Spec { quality: 3, kind: 0, stats: &[(16, 10)], ..leather(4) }, At::Bag(6, 0)),
            (Spec { defense: Some(2), durability: (12, 12), ..spec(5, b"lbl ") }, At::Bag(8, 0)),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(6, b"tsc ") }, At::Bag(9, 2)),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(7, b"tsc ") }, At::Bag(9, 3)),
            (Spec { durability: (25, 25), ..spec(8, b"pik ") }, At::Equip(RIGHT_ARM)),
        ];
        if belt {
            items.push((Spec { quality: 1, kind: 1, defense: Some(1), durability: (0, 3), ..spec(9, b"lbl ") }, At::Equip(BELT)));
        }
        World { items, strength: 10, stash: false }
    };
    // B: two Stones of Jordan and two throwing spears worn; Ring of the Mind, Bloodletter and Blade of Ali Baba in the
    // bag.
    let soj = |id: u32, loc: u8| {
        (Spec { quality: 7, row: 122, level: 40, gfx: Some(0), stats: &[(127, 1), (50, 1), (51, 12), (9, 20), (77, 25)], ..spec(id, b"rin ") }, At::Equip(loc))
    };
    let b = World {
        items: vec![
            soj(20, RIGHT_RING),
            soj(21, LEFT_RING),
            (Spec { quality: 4, affixes: (409, 0), quantity: 106, stats: &[(45, 5)], ..spec(22, b"tsp ") }, At::Equip(RIGHT_ARM)),
            (
                Spec { quality: 4, affixes: (593, 235), quantity: 172, stats: &[(57, 54), (58, 54), (59, 100), (254, 59)], ..spec(23, b"tsp ") },
                At::Equip(LEFT_ARM),
            ),
            (Spec { quality: 4, affixes: (0, 300), level: 20, gfx: Some(4), stats: &[(1, 4)], ..spec(24, b"rin ") }, At::Bag(6, 0)),
            (
                Spec {
                    quality: 7,
                    row: 154,
                    level: 40,
                    durability: (18, 54),
                    stats: &[(93, 20), (17, 140), (18, 140), (21, 12), (22, 45), (19, 90), (60, 8), (154, 10)],
                    param_stats: &[(107, 127, 2), (107, 128, 2), (107, 151, 1)],
                    ..spec(25, b"9ss ")
                },
                At::Bag(4, 0),
            ),
            (
                Spec {
                    quality: 7,
                    row: 157,
                    level: 60,
                    durability: (31, 32),
                    flags: ItemFlags::SOCKETED,
                    sockets: Some(2),
                    sockets_filled: 2,
                    // The flat magic find comes from the two Ist weapon mods (gems.txt), 30% each.
                    stats: &[(17, 117), (18, 117), (2, 6), (9, 15), (239, 20), (240, 8)],
                    ..spec(ALI_BABA, b"9fc ")
                },
                At::Bag(0, 0),
            ),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(27, b"r24 ") }, At::Socket { parent: ALI_BABA, index: 0 }),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(28, b"r24 ") }, At::Socket { parent: ALI_BABA, index: 1 }),
        ],
        strength: 120,
        stash: false,
    };
    // C uses an equipped Sash with four Minor Healing Potions in its bottom row and one potion in the bag.
    let potions = |first: u32| (0..4).map(move |slot| (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(first + slot, b"hp1 ") }, At::Belt(slot as u8)));
    let c = || {
        let mut items = vec![
            (Spec { defense: Some(2), durability: (12, 12), ..spec(30, b"lbl ") }, At::Equip(BELT)),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(35, b"hp1 ") }, At::Bag(3, 2)),
        ];
        items.extend(potions(31));
        items
    };
    // D repeats C with the stash open.
    let d = World { items: c(), strength: 120, stash: true };
    // E and F use a stashed Tower Shield and equipped Buckler with a full bag (E) or room (F).
    let shield = |id: u32, at: At| {
        (Spec { quality: 5, row: 40, level: 30, defense: Some(24), durability: (39, 60), stats: &[(127, 1), (20, 20)], ..spec(id, b"tow ") }, at)
    };
    // Sigon's Gage, Shelter, Sabot and Wrap are worn. The Visor is missing.
    let sigon = || {
        let piece = |id: u32, row: u32, code: &'static [u8; 4], defense: i64, loc: u8| {
            (Spec { quality: 5, row, level: 30, defense: Some(defense), durability: (20, 20), ..spec(id, code) }, At::Equip(loc))
        };
        vec![piece(42, 35, b"hgl ", 12, 10), piece(43, 37, b"gth ", 128, 3), piece(44, 38, b"hbt ", 12, 9), piece(45, 39, b"hbl ", 9, BELT)]
    };
    let buckler = (Spec { defense: Some(4), durability: (12, 12), ..spec(41, b"buc ") }, At::Equip(LEFT_ARM));
    let runes = |first: u32, at: &dyn Fn(u8, u8) -> At, cols: u8, rows: u8| -> Vec<(Spec, At)> {
        (0..cols)
            .flat_map(|c| (0..rows).map(move |r| (c, r)))
            .enumerate()
            .map(|(i, (c, r))| (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(first + i as u32, b"r01 ") }, at(c, r)))
            .collect()
    };
    let mut e_items = vec![shield(40, At::Stash(0, 0)), buckler];
    e_items.extend(sigon());
    e_items.extend(runes(100, &|c, r| At::Bag(c, r), 10, 4));
    let e = World { items: e_items, strength: 150, stash: true };
    let mut f_items = vec![shield(40, At::Stash(0, 0)), (Spec { defense: Some(4), durability: (12, 12), ..spec(41, b"buc ") }, At::Equip(LEFT_ARM))];
    f_items.extend(sigon());
    let f = World { items: f_items, strength: 150, stash: true };
    // G puts the Tower Shield in the bag with a full stash.
    let [sw, sh] = d2r_ui::stash_panel::server_grid(d2r_ui::inventory_layout::Variant::Expansion);
    let mut g_items = vec![shield(40, At::Bag(0, 0)), (Spec { defense: Some(4), durability: (12, 12), ..spec(41, b"buc ") }, At::Equip(LEFT_ARM))];
    g_items.extend(sigon());
    g_items.extend(runes(200, &|c, r| At::Stash(c, r), sw, sh));
    let g = World { items: g_items, strength: 150, stash: true };
    // A +1 Might staffmod requires level one. Arctic Furs has a requirement of two.
    let boundary = World {
        items: vec![
            (Spec { level: 4, durability: (50, 50), param_stats: &[(107, 98, 1)], ..spec(201, b"scp ") }, At::Bag(0, 0)),
            (
                Spec {
                    quality: 5,
                    row: 55,
                    defense: Some(12),
                    durability: (20, 20),
                    stats: &[(16, 300), (39, 10), (41, 10), (43, 10), (45, 10)],
                    ..spec(202, b"qui ")
                },
                At::Bag(2, 0),
            ),
        ],
        strength: 120,
        stash: false,
    };
    vec![a(true), a(false), b, World { items: c(), strength: 120, stash: false }, d, e, f, g, boundary]
}

const SOJ_ROWS: &[&str] = &[
    "The Stone of Jordan",
    "Ring",
    "Required Level: 29",
    "+1 to All Skills",
    "Adds 1-12 lightning damage",
    "+20 to Mana",
    "Increase Maximum Mana 25%",
];
const BERYL_ROWS: &[&str] = &[
    "Beryl Throwing Spear",
    "Throw Damage: 12 to 30",
    "One-Hand Damage: 5 to 15",
    "Quantity: 106 of 120",
    "Required Dexterity: 65",
    "Required Level: 3",
    "Javelin Class - Fast Attack Speed",
    "Poison Resist +5%",
];
const THIN_ROWS: &[&str] = &[
    "Thin Throwing Spear of Venom",
    "Throw Damage: 12 to 30",
    "One-Hand Damage: 5 to 15",
    "Quantity: 172 of 179",
    "Required Dexterity: 65",
    "Required Level: 12",
    "Javelin Class - Fast Attack Speed",
    "+21 poison damage over 4 seconds",
    "Increased Stack Size",
];
const ALI_BABA_ROWS: &[&str] = &[
    "Tulwar",
    "'IstIst'",
    "One-Hand Damage: 34 to 75",
    "Durability: 31 of 32",
    "Required Dexterity: 42",
    "Required Strength: 70",
    "Required Level: 51",
    "Sword Class - Slow Attack Speed",
    "+117% Enhanced Damage",
    "+6 to Dexterity",
    "+15 to Mana",
    "247% Extra Gold from Monsters (Based on Character Level)",
    "60% Better Chance of Getting Magic Items",
    "99% Better Chance of Getting Magic Items (Based on Character Level)",
    "Socketed (2)",
];
/// Leave a blank row above the set members, listed in reverse setitems order with the missing Visor in red.
const SIGON_ROWS: &[&str] = &[
    "Tower Shield",
    "Defense: 24",
    "Chance to Block: 69%",
    "Durability: 39 of 60",
    "Required Strength: 75",
    "Required Level: 6",
    "+1 to All Skills",
    "20% Increased Chance of Blocking",
    "",
    "Sigon's Complete Steel",
    "Sigon's Guard",
    "Sigon's Wrap",
    "Sigon's Sabot",
    "Sigon's Shelter",
    "Sigon's Visor",
    "Sigon's Gage",
];

fn case(name: &'static str, world: usize, point: Point, cards: &'static [&'static [&'static str]], title: &'static str) -> Case {
    Case { name, world, point, shift: false, right_clicks: 0, cards, title, rows: &[], row_prefix: &[], compare_bodies: &[], title_tint: None }
}

fn cases() -> Vec<Case> {
    vec![
        case("01-red-background-unusable-or-broken", 0, Point::Nothing, &[], ""),
        Case { title_tint: Some(Tint::Red), ..case("02-hotkey-info-divider-durability", 0, Point::Equipped(9), &[&[UNEQUIP]], "Cracked Sash") },
        case("03-leather-armor", 0, Point::Bag(2), &[&[DROP]], "Leather Armor"),
        Case {
            row_prefix: &["Defense: 16", "Durability: 24 of 24", "Required Strength: 15", "+10% Enhanced Defense"],
            ..case("04-superior", 0, Point::Bag(4), &[&[DROP]], "Superior Leather Armor")
        },
        Case { shift: true, ..case("05-quick-commands-when-type-equipped", 0, Point::Bag(5), &[&[EQUIP, DROP, SHIFT], &[CURRENT]], "Sash") },
        case("06-quick-commands-no-item-of-type-equipped", 1, Point::Bag(5), &[&[EQUIP, DROP]], "Sash"),
        // The body rows as the retail screenshots read them.
        Case {
            shift: true,
            rows: &["Required Level: 9", "+4 to Energy"],
            compare_bodies: &[SOJ_ROWS, SOJ_ROWS],
            ..case("07-rings-both-equipped-shift-compare", 2, Point::Bag(24), &[&[EQUIP, DROP, SHIFT], &[CURRENT], &[CURRENT]], "Ring of the Mind")
        },
        Case {
            shift: true,
            rows: &[
                "Gladius",
                "One-Hand Damage: 31 to 97",
                "Durability: 18 of 54",
                "Required Strength: 25",
                "Required Level: 30",
                "Sword Class - Very Fast Attack Speed",
                "+20% Increased Attack Speed",
                "+140% Enhanced Damage",
                "Adds 12-45 damage",
                "+90 to Attack Rating",
                "8% Life stolen per hit",
                "+1 to Whirlwind (Barbarian Only)",
                "+2 to Axe Mastery (Barbarian Only)",
                "+2 to Blade Mastery (Barbarian Only)",
                "10% Slower Stamina Drain",
            ],
            compare_bodies: &[BERYL_ROWS, THIN_ROWS],
            ..case("08-dual-wield-shift-compare", 2, Point::Bag(25), &[&[EQUIP, DROP, SHIFT], &[CURRENT], &[CURRENT]], "Bloodletter")
        },
        Case {
            shift: true,
            rows: ALI_BABA_ROWS,
            compare_bodies: &[BERYL_ROWS],
            ..case("09-compare-no-room-side-by-side", 2, Point::Bag(ALI_BABA), &[&[EQUIP, DROP, SHIFT], &[CURRENT, VIEWING, CYCLE]], "Blade of Ali Baba")
        },
        Case {
            shift: true,
            right_clicks: 1,
            rows: ALI_BABA_ROWS,
            compare_bodies: &[THIN_ROWS],
            ..case("10-compare-after-right-click-cycle", 2, Point::Bag(ALI_BABA), &[&[EQUIP, DROP, SHIFT], &[CURRENT, VIEWING, CYCLE]], "Blade of Ali Baba")
        },
        // "Points: 60" under the name (misc.txt 30 times the Barbarian's HealthPotionPercent 200).
        Case { rows: &["Points: 60"], ..case("11-belt-potion", 3, Point::Belt(2), &[&[UNEQUIP, DROP]], "Minor Healing Potion") },
        Case { rows: &["Points: 60"], ..case("12-inventory-potion-shift-equip-to-belt", 3, Point::Bag(35), &[&[EQUIP, DROP]], "Minor Healing Potion") },
        Case { rows: &["Points: 60"], ..case("13-stash-open-move-hint", 4, Point::Bag(35), &[&[EQUIP, MOVE]], "Minor Healing Potion") },
        // The displaced Buckler goes into the vacated stash cells (item_hints module note), so Equip shows
        // with a full bag as in retail.
        Case { rows: SIGON_ROWS, ..case("14-stash-item-inventory-full-no-move", 5, Point::Stash(40), &[&[EQUIP, SHIFT]], "Sigon's Guard") },
        Case { rows: SIGON_ROWS, ..case("15-stash-item-move-to-inventory", 6, Point::Stash(40), &[&[EQUIP, MOVE_INV, SHIFT]], "Sigon's Guard") },
        Case { rows: SIGON_ROWS, ..case("16-inventory-item-stash-full-no-move", 7, Point::Bag(40), &[&[EQUIP, SHIFT]], "Sigon's Guard") },
        case("17-low-quality-leather-armor", 0, Point::Bag(1), &[&[DROP]], "Low Quality Leather Armor"),
        Case {
            rows: &[
                "One-Hand Damage: 6 to 11",
                "Durability: 50 of 50",
                "Required Strength: 25",
                "Mace Class - Fast Attack Speed",
                "+1 to Might (Paladin Only)",
            ],
            ..case("18-level-one-scepter", 8, Point::Bag(201), &[&[EQUIP, DROP]], "Scepter")
        },
        Case {
            rows: &[
                "Quilted Armor",
                "Defense: 48",
                "Durability: 20 of 20",
                "Required Strength: 12",
                "Required Level: 2",
                "+300% Enhanced Defense",
                "All Resistances +10",
                "",
                "Arctic Gear",
                "Arctic Mitts",
                "Arctic Binding",
                "Arctic Furs",
                "Arctic Horn",
            ],
            ..case("19-level-two-armor", 8, Point::Bag(202), &[&[EQUIP, DROP]], "Arctic Furs")
        },
    ]
}

/// The expected visible text of a hint key (the fixed part of a `%d` / `%s` template).
fn hint_text(strings: &std::collections::HashMap<String, String>, key: &str) -> String {
    let text = strings.get(key).unwrap_or_else(|| panic!("installed string {key}"));
    match key {
        MOVE_INV => item_hints::fill_s(text, strings.get(item_hints::CTRL_LEFT_CLICK).expect("installed Ctrl + Left Click")),
        _ => text.clone(),
    }
}

fn hint_matches(row: &str, want: &str, key: &str) -> bool {
    if key == VIEWING {
        let fixed: String = want.split("%d").next().unwrap_or("").to_owned();
        row.starts_with(fixed.trim_end())
    } else {
        row == want
    }
}

fn publish(w: &Witness, world: &World, rules: &ItemRules) -> Snapshot {
    let (mut items, wire) = receipts(w, world);
    snapshot(world, rules, &mut items, &wire)
}

fn receipts(w: &Witness, world: &World) -> (LiveItems, PriceWire) {
    let packets: Vec<ItemPacket> = world.items.iter().map(|(s, at)| author_at(w, s, *at)).collect();
    let mut items = LiveItems::with_server_columns(Some(Arc::clone(&w.catalog)), w.columns)
        .with_set_membership_tables(crate::set_membership::installed());
    items.set_player(PLAYER);
    items.set_bag_size([10, 4]);
    let mut wire = PriceWire::default();
    for p in &packets {
        items.apply(p);
        wire.on_item(p, &items);
    }
    items.confirm_inventory_loaded();
    (items, wire)
}

fn snapshot(world: &World, rules: &ItemRules, items: &mut LiveItems, wire: &PriceWire) -> Snapshot {
    let (level, strength, dexterity, vitality, energy) = (99u32, world.strength, 90u32, 150u32, 60u32);
    let totals = vec![(0, strength as i32), (2, dexterity as i32)];
    let item_requirements = RequirementViews::load().publish(
        Some(rules),
        items,
        Some(PLAYER),
        PlayerStats { class: Some(BARBARIAN), level: Some(level), strength: Some(strength), dexterity: Some(dexterity) },
        &totals,
        Some(true),
        None,
        &|item| wire.header(item),
    );
    let attributes: std::collections::BTreeMap<u16, u32> = [(0, strength), (1, energy), (2, dexterity), (3, vitality), (12, level)].into();
    let view = items.view();
    let births: Arc<[BagBirth]> = view.items.iter().filter_map(|v| BagBirth::read(PLAYER, items.get(v.id)?)).collect();
    let stash = world.stash.then(|| {
        let size = d2r_ui::stash_panel::server_grid(d2r_ui::inventory_layout::Variant::Expansion);
        Arc::new(crate::presentation::StashView { opened: 1, ..crate::stash_view::build(items, &attributes, size) })
    });
    let belt = Some(items.belt_view());
    Snapshot {
        hud: PlayerHud {
            character_name: "Tooltip".into(),
            class: Some(BARBARIAN),
            attributes,
            life: Some(600),
            max_life: Some(600),
            mana: Some(200),
            max_mana: Some(200),
            ..Default::default()
        },
        inventory: Some(view),
        bag_move_births: Some(births),
        bag_belt_cursor_empty: true,
        belt,
        stash,
        gold: Some(1000),
        weapon_set: Some(WeaponSet::One),
        item_requirements,
        difficulty: Some(0),
        expansion: Some(true),
        stat_totals: totals,
        ..Default::default()
    }
}

#[test]
fn ali_baba_ist_socket_receipts_supply_letters_level_and_magic_find() {
    let w = Witness::get();
    let snapshot = publish(w, &worlds()[2], &ItemRules::load(w.files));
    let inventory = snapshot.inventory.as_ref().unwrap();
    let blade = inventory.items.iter().find(|item| item.id == ALI_BABA).unwrap();
    assert_eq!(blade.hover.rune_letters.as_deref(), Some("'IstIst'"));
    let mut facts = item_tooltip::ItemFacts::default();
    snapshot.item_requirements.as_ref().unwrap().fill(blade.id, &mut facts);
    assert_eq!(facts.required_level.map(|r| r.value), Some(51));
    let stats = blade.hover.socket_tooltip_stats().expect("confirmed socket contributions");
    let magic_find: Vec<_> = stats.stats.iter().filter(|s| s.id == 80).map(|s| s.value).collect();
    assert_eq!(magic_find, [30, 30]);
}

/// The gem (`FixedTable`, by the parent's `gemapplytype`) and jewel (`JewelBase`, the received roll)
/// socket sources, beside the rune case above. A normal Crystal Sword holds an Emerald and a magic jewel; a Cap holds a
/// Ruby.
#[test]
fn gem_and_jewel_socket_receipts_supply_table_and_rolled_properties() {
    use crate::presentation::{HoverField, HoverSocketPropertySource as Source};
    const SWORD: u32 = 60;
    const CAP: u32 = 61;
    let w = Witness::get();
    let world = World {
        items: vec![
            (
                Spec { durability: (20, 20), flags: ItemFlags::SOCKETED, sockets: Some(2), sockets_filled: 2, ..spec(SWORD, b"crs ") },
                At::Bag(0, 0),
            ),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(62, b"gsg ") }, At::Socket { parent: SWORD, index: 0 }),
            (Spec { quality: 4, stats: &[(0, 5)], ..spec(63, b"jew ") }, At::Socket { parent: SWORD, index: 1 }),
            (
                Spec {
                    defense: Some(4),
                    durability: (12, 12),
                    flags: ItemFlags::SOCKETED,
                    sockets: Some(1),
                    sockets_filled: 1,
                    ..spec(CAP, b"cap ")
                },
                At::Bag(2, 0),
            ),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(64, b"gsr ") }, At::Socket { parent: CAP, index: 0 }),
        ],
        strength: 120,
        stash: false,
    };
    let snapshot = publish(w, &world, &ItemRules::load(w.files));
    let inventory = snapshot.inventory.as_ref().unwrap();
    let hover = |id: u32| &inventory.items.iter().find(|item| item.id == id).unwrap().hover;

    let sword = hover(SWORD);
    let HoverField::Value(children) = &sword.socket_properties else { panic!("sword socket properties {:?}", sword.socket_properties) };
    let sources: Vec<_> = children.iter().map(|child| (child.id, child.source)).collect();
    assert_eq!(sources, [(62, Source::FixedTable), (63, Source::JewelBase)]);
    // Emerald, weapon mods (`gemapplytype` 0): one poison triplet (`dmg-pois`, functions 15 / 16 / 17).
    let poison: Vec<_> = children[0].stats.iter().map(|stat| (stat.id, stat.param, stat.value > 0)).collect();
    assert_eq!(poison, [(57, 0, true), (58, 0, true), (59, 0, true)]);
    assert!(children[0].stats[0].value <= children[0].stats[1].value, "minimum within maximum");
    // The jewel's own received list, not a table row.
    let jewel: Vec<_> = children[1].stats.iter().map(|stat| (stat.id, stat.param, stat.value)).collect();
    assert_eq!(jewel, [(0, 0, 5)]);
    let merged = sword.socket_tooltip_stats().expect("confirmed socket contributions");
    assert_eq!(merged.poison_sources, Some(1), "one Emerald triplet, the normal sword has no own poison");
    let ids: Vec<_> = merged.stats.iter().map(|stat| stat.id).collect();
    assert_eq!(ids, [57, 58, 59, 0]);

    // Ruby, helm mods (`gemapplytype` 1): a life bonus, no weapon damage.
    let cap = hover(CAP);
    let HoverField::Value(children) = &cap.socket_properties else { panic!("cap socket properties {:?}", cap.socket_properties) };
    let ruby: Vec<_> = children.iter().map(|child| (child.id, child.source, child.stats.iter().map(|s| s.id).collect::<Vec<_>>())).collect();
    assert_eq!(ruby, [(64, Source::FixedTable, vec![7])]);
    assert!(children[0].stats[0].value > 0);
}

#[test]
fn installed_superior_leather_tints_the_adjusted_defense_once() {
    let w = Witness::get();
    let mut world = worlds().remove(0);
    world.items.retain(|(s, _)| matches!(s.id, 2 | 4));
    // Keep the former 04 input as a separate control. Its 16 is pre-bonus, so it must still yield 17.
    world.items.push((Spec { quality: 3, defense: Some(16), stats: &[(16, 10)], ..leather(10) }, At::Bag(0, 0)));
    let (mut items, _) = receipts(w, &world);
    let inv = items.view();
    let shields = crate::presentation::tables::shield_tooltip::Shields::default();
    for (id, base, expected) in [(2, 15, "Defense: 15"), (4, 15, "Defense: ÿc316ÿc0"), (10, 16, "Defense: ÿc317ÿc0")] {
        let hover = &inv.items.iter().find(|i| i.id == id).unwrap().hover;
        assert_eq!(hover.armor_base_defense, Some(base));
        let mut facts = item_tooltip::ItemFacts::default();
        shields.fill_armor_and_shield(hover, None, None, false, &mut facts);
        let lines = facts.lines(&|key| (key == "ItemStats1h").then(|| "Defense: %d".to_owned()));
        assert_eq!(lines, [item_tooltip::Line::new(expected, Tint::Default)]);
    }
}

#[test]
fn installed_one_hand_tint_uses_confirmed_physical_modifiers_only() {
    let w = Witness::get();
    let mut world = worlds().remove(2);
    // Same weapon and quality in each packet. Poison, stack size and throw damage
    // don't modify the one-hand header. A flat physical bonus can affect just one end.
    world.items.retain(|(s, _)| s.id == 22);
    let cases: &[(&'static [(u16, i64)], [bool; 2])] = &[
        (&[(57, 54), (58, 54), (59, 100), (254, 59)], [false, false]),
        (&[(159, 2), (160, 1)], [false, false]),
        (&[(21, 2)], [true, false]),
        (&[(22, 3)], [false, true]),
        (&[(17, 100), (18, 100)], [true, true]),
    ];
    for &(stats, expected) in cases {
        world.items[0].0.stats = stats;
        let (mut items, _) = receipts(w, &world);
        let inv = items.view();
        let hover = &inv.items[0].hover;
        assert!(hover.weapon_damage.one_hand.is_some(), "{stats:?}");
        assert_eq!(hover.one_hand_enhanced, expected, "{stats:?}");
    }
}

#[test]
fn installed_one_hand_tint_follows_the_item_across_comparison_cards() {
    let w = Witness::get();
    let rules = ItemRules::load(w.files);
    let mut world = worlds().remove(2);
    // Reverse the first pair from 08. The primary spear has a magic affix but no
    // physical modifier. Only the equipped sword should have a blue range.
    world.items.retain(|(s, _)| matches!(s.id, 22 | 25));
    for (spec, at) in &mut world.items {
        *at = if spec.id == 22 { At::Bag(4, 0) } else { At::Equip(RIGHT_ARM) };
    }
    let (mut app, _publisher, _actions) = open_inventory(publish(w, &world, &rules));
    let ui = app.ui.as_mut().unwrap();
    let cursor = point_rect(ui, Point::Bag(22)).unwrap().center();
    ui.cursor_moved(cursor.map(f64::from));
    ui.shift = true;
    let _ = frame(&mut app);
    let cards = &app.ui.as_ref().unwrap().quick.drawn;
    assert_eq!(cards.len(), 2);
    assert_eq!(&cards[0].body[1..3], &BERYL_ROWS[1..3]);
    assert_eq!(cards[1].body[2], "One-Hand Damage: ÿc331 to 97ÿc0");
}

/// The screen rect of what the case points at.
fn point_rect(ui: &mut UiState, point: Point) -> Option<draw::Rect> {
    let find = |items: &[crate::presentation::ItemView], id: u32| items.iter().find(|i| i.id == id).cloned();
    match point {
        Point::Nothing => None,
        Point::Bag(id) => {
            let item = find(&ui.snapshot.inventory.as_ref()?.items, id)?;
            let d2r_ui::inventory::Location::Bag { column, row } = item.location else { return None };
            let layout = ui.layout.as_ref()?;
            Some(layout.transform(EXTENT).rect(layout.grid.footprint(column, row, item.size)))
        }
        Point::Equipped(id) => {
            let item = find(&ui.snapshot.inventory.as_ref()?.items, id)?;
            let d2r_ui::inventory::Location::Equipment(loc) = item.location else { return None };
            let layout = ui.layout.as_ref()?;
            Some(layout.transform(EXTENT).rect(layout.slot(loc)?.rect))
        }
        Point::Stash(id) => {
            let item = find(&ui.snapshot.stash.as_ref()?.items, id)?;
            let d2r_ui::inventory::Location::Bag { column, row } = item.location else { return None };
            let layout = ui.stash_layout.as_ref()?;
            Some(layout.transform(EXTENT).rect(layout.grid.footprint(column, row, item.size)))
        }
        Point::Belt(slot) => {
            let mut out = None;
            ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
                out = d2r_ui::belt_panel::BeltLayout::cached_from_assets(u.assets).map(|l| l.cell_rect(u, slot));
            });
            out
        }
    }
}

fn pixel(rgba: &[u8], x: f32, y: f32) -> [u8; 3] {
    // floor: a rasterised rect covers the pixels whose centres it contains, so x + 0.5 of a fractional edge lies in that pixel
    let (x, y) = ((x.max(0.) as u32).min(WIDTH - 1), (y.max(0.) as u32).min(HEIGHT - 1));
    let p = &rgba[((y * WIDTH + x) * 4) as usize..][..3];
    [p[0], p[1], p[2]]
}

fn near(p: [u8; 3], want: [f32; 4], tol: i32) -> bool {
    (0..3).all(|c| (i32::from(p[c]) - (want[c] * 255.).round() as i32).abs() <= tol)
}

/// Expected foreground spans (row, default text, magic text), independent of the presenter's colour codes.
fn value_rows(point: Point, card: usize) -> &'static [(usize, &'static str, &'static str)] {
    match (point, card) {
        (Point::Bag(4), 0) => &[(1, "Defense: ", "16")],
        (Point::Bag(25), 0) => &[(2, "One-Hand Damage: ", "31 to 97")],
        (Point::Bag(ALI_BABA), 0) => &[(3, "One-Hand Damage: ", "34 to 75")],
        (Point::Bag(25 | ALI_BABA), _) => &[(1, "Throw Damage: 12 to 30", ""), (2, "One-Hand Damage: 5 to 15", "")],
        _ => &[],
    }
}

/// CPU overlay only, shared by the installed regression and the frame dumps.
fn open_inventory(snapshot: Snapshot) -> (App, crate::presentation::Publisher, crate::presentation::Actions) {
    open_inventory_profile(snapshot, true)
}

fn open_inventory_profile(snapshot: Snapshot, large: bool) -> (App, crate::presentation::Publisher, crate::presentation::Actions) {
    use d2r_ui::options::store::{Store, gameplay::ids::LARGE_FONT};
    let (publisher, presenter, actions) = crate::presentation::channel();
    let mut settings = Store::memory();
    settings.set(LARGE_FONT, serde_json::Value::Bool(large));
    // The retail references have no client-added level row.
    settings.set(d2r_ui::options::store::gameplay::ids::SHOW_ITEM_LEVEL, false.into());
    let mut app = App::new(presenter.shared, presenter.actions, Config { size: SIZE, ..Default::default() });
    app.present_trace = None;
    app.create_ui(Arc::new(std::sync::RwLock::new(settings)), None).unwrap();
    assert_eq!(app.ui.as_ref().unwrap().overlay.assets.large_font(), large);
    publisher.publish(snapshot);
    app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
    let _ = frame(&mut app);
    if !app.ui.as_ref().unwrap().panel.is_open() {
        click_menu(&mut app, "MiniMenuInventory");
    }
    let _ = frame(&mut app);
    while actions.try_recv().is_some() {}
    (app, publisher, actions)
}

#[test]
fn installed_item_level_tracks_socketed_and_compared_items_on_toggle() {
    use d2r_ui::options::store::gameplay::ids::SHOW_ITEM_LEVEL;
    let w = Witness::get();
    let snapshot = publish(w, &worlds()[2], &ItemRules::load(w.files));
    let (mut app, _publisher, _actions) = open_inventory(snapshot);
    let ui = app.ui.as_mut().unwrap();
    let store = ui.overlay.options.store.clone();
    let cursor = point_rect(ui, Point::Bag(ALI_BABA)).unwrap().center();
    ui.cursor_moved(cursor.map(f64::from));
    ui.shift = true;
    for enabled in [false, true, false] {
        store.write().unwrap().set(SHOW_ITEM_LEVEL, enabled.into());
        let _ = frame(&mut app);
        let cards = &app.ui.as_ref().unwrap().quick.drawn;
        assert_eq!(cards.len(), 2);
        for (card, expected) in cards.iter().zip(["Item Level: 60", "Item Level: 30"]) {
            let levels: Vec<_> = card.body.iter().map(|s| s.as_str()).filter(|s| s.starts_with("Item Level:")).collect();
            assert_eq!(levels, enabled.then_some(expected).into_iter().collect::<Vec<_>>());
        }
        assert_eq!(cards[0].body[2], "'IstIst'");
        if enabled {
            assert_eq!(cards[0].body[3], "Item Level: 60");
        }
    }
}

#[test]
fn retail_item_tooltips_gpu_dump() {
    let Some(dir) = std::env::var_os("TOOLTIP_GPU_DUMP").map(std::path::PathBuf::from) else {
        eprintln!("retail_item_tooltips_gpu_dump: TOOLTIP_GPU_DUMP not set, skipped");
        return;
    };
    std::fs::create_dir_all(&dir).expect("dump dir");
    let w = Witness::get();
    let rules = ItemRules::load(w.files);
    let worlds = worlds();

    let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("graphics adapter");
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("retail tooltip dump"), ..Default::default() }))
        .expect("graphics device");
    let mut renderer = d2r_ui::gpu::Renderer::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let background: Vec<u8> = std::iter::repeat_n([GREY[0], GREY[1], GREY[2], 255], (WIDTH * HEIGHT) as usize).flatten().collect();

    let mut failures: Vec<String> = Vec::new();
    let mut verdicts = Vec::new();
    for case in cases() {
        let mut fails: Vec<String> = Vec::new();
        // A fresh window per case: Large Font Mode, the inventory opened from the HUD button.
        let (mut app, _publisher, actions) = open_inventory(publish(w, &worlds[case.world], &rules));
        let ui = app.ui.as_mut().unwrap();
        if !ui.panel.is_open() {
            fails.push("the inventory is not open".into());
        }
        if worlds[case.world].stash && !ui.stash.is_open() {
            fails.push("the stash is not open".into());
        }
        let anchor = point_rect(ui, case.point);
        if anchor.is_none() && !matches!(case.point, Point::Nothing) {
            fails.push(format!("no rect for {:?}", case.point));
        }
        let cursor = anchor.map_or([200., 900.], |a| a.center());
        ui.cursor_moved(cursor.map(f64::from));
        ui.shift = case.shift;
        let _ = frame(&mut app);
        let _ = frame(&mut app);
        for _ in 0..case.right_clicks {
            let ui = app.ui.as_mut().unwrap();
            let (was, cursor) = (ui.sorc.right_down, ui.cursor);
            MousePress::record(&mut ui.mouse_presses, MouseButton::Right, was, true, cursor, true);
            let _ = frame(&mut app);
            let _ = frame(&mut app);
        }
        let out = frame(&mut app);
        while let Some(a) = actions.try_recv() {
            if !matches!(a, Action::Wire(crate::wire::commands::WireCommand::TradeUiFacts(_))) {
                fails.push(format!("sent {a:?}"));
            }
        }
        let ui = app.ui.as_mut().unwrap();
        let drawn: Vec<DrawnCard> = ui.quick.drawn.clone();
        if let Point::Bag(24) = case.point {
            let ring_drawn = ui.overlay.assets.sheet("items/misc/ring/ring5").is_some_and(|ring| {
                out.list.quads.iter().any(|q| {
                    let [x, y, w, h] = q.dst;
                    matches!(&q.tex, draw::Tex::Sheet(s) if Arc::ptr_eq(s, &ring)) && draw::Rect::new(x, y, w, h).contains(cursor)
                })
            });
            if ui.panel.hovered_item() != Some(24) || !ring_drawn {
                fails.push(format!("hovered {:?}, ring5 drawn at {cursor:?}: {ring_drawn}, want bag item 24 with ring5", ui.panel.hovered_item()));
            }
        }
        let strings = ui.overlay.assets.strings.clone();
        // cards and hint rows
        if drawn.len() != case.cards.len() {
            fails.push(format!("{} cards drawn, want {}", drawn.len(), case.cards.len()));
        }
        for (i, (card, keys)) in drawn.iter().zip(case.cards).enumerate() {
            let rows: Vec<String> = card.hints.iter().map(|t| visible(t)).collect();
            let want: Vec<String> = keys.iter().map(|k| hint_text(&strings, k)).collect();
            let same = rows.len() == want.len() && rows.iter().zip(&want).zip(keys.iter()).all(|((r, w), k)| hint_matches(r, w, k));
            if !same {
                fails.push(format!("card {i} hints {rows:?}, want {want:?}"));
            }
        }
        if let Some(card) = drawn.first() {
            let body: Vec<String> = card.body.iter().map(|t| visible(t)).collect();
            if case.rows.is_empty() {
                if !case.title.is_empty() && !body.first().is_some_and(|t| t.starts_with(case.title)) {
                    fails.push(format!("title {:?}, want {:?}", body.first(), case.title));
                }
                if !case.row_prefix.is_empty() && !body.get(1..=case.row_prefix.len()).is_some_and(|rows| rows == case.row_prefix) {
                    fails.push(format!("body {body:?}, want {:?} after title", case.row_prefix));
                }
            } else {
                let want: Vec<_> = std::iter::once(case.title).chain(case.rows.iter().copied()).collect();
                if body != want {
                    fails.push(format!("card 0 body {body:?}, want {want:?}"));
                }
            }
        }
        for (i, &want) in case.compare_bodies.iter().enumerate() {
            let body: Vec<String> = drawn.get(i + 1).map_or_else(Vec::new, |c| c.body.iter().map(|t| visible(t)).collect());
            if body != want {
                fails.push(format!("card {} body {body:?}, want {want:?}", i + 1));
            }
        }
        if case.name.starts_with("10-") && !drawn.get(1).is_some_and(|c| c.hints.iter().any(|t| visible(t).contains("2/2"))) {
            fails.push("the right click did not show card 2/2".into());
        }
        if case.name.starts_with("09-") && !drawn.get(1).is_some_and(|c| c.hints.iter().any(|t| visible(t).contains("1/2"))) {
            fails.push("the cycle card is not 1/2".into());
        }
        // GPU
        let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &background, WIDTH, HEIGHT, |enc, view| {
            renderer.encode(&device, &queue, enc, view, &out.list, ui.overlay.glyphs(), WIDTH, HEIGHT);
        })
        .expect("composite");
        let (mut exact_rows, mut verified_fills) = (Vec::new(), Vec::new());
        if case.world == 0 {
            exact_rows = lowq::check_card(ui, case.point, false, &out.list, Some(&rgba), &mut fails);
            verified_fills = lowq::check_fills(ui, case.point, &out.list, &rgba, |list, glyphs| {
                renderer.composite_rgba(&device, &queue, &background, WIDTH, HEIGHT, list, glyphs).expect("panel without tested fills")
            }, &mut fails);
        }
        let look = item_tooltip::Look::from_assets(&ui.overlay.assets);
        let (mut line_h, mut pad) = (0f32, [0f32; 4]);
        ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
            line_h = u.line_h(&look.font);
            pad = look.padding.map(|p| u.px(p));
        });
        let border = look.border.unwrap_or([0.266, 0.266, 0.266, 1.]);
        let mut cards_json = Vec::new();
        let mut value_spans = Vec::new();
        for (i, card) in drawn.iter().enumerate() {
            let r = card.rect;
            for &(row, plain, enhanced) in value_rows(case.point, i) {
                let Some(bg) = out.list.quads.iter().rposition(|q| matches!(q.tex, draw::Tex::White) && q.dst == r.arr() && q.tint == look.background) else {
                    fails.push(format!("card {i}: missing background at {r:?}"));
                    break;
                };
                let band = draw::Rect::new(r.x, r.y + pad[1] + line_h * row as f32, r.w, line_h);
                let white = look.color(Tint::Default);
                let blue = look.color(Tint::Magic);
                let glyphs = out.list.quads[bg + 1..].iter().filter_map(|q| {
                    let [x, y, w, h] = q.dst;
                    (matches!(q.tex, draw::Tex::Glyphs)
                        && band.contains([x + w * 0.5, y + h * 0.5])
                        && !look.font.shadow.is_some_and(|(shadow, _)| shadow == q.tint))
                        .then_some(q.tint)
                });
                let expected = [(plain, white), (enhanced, blue)].into_iter().flat_map(|(s, color)| {
                    s.chars().filter(|c| !c.is_whitespace()).map(move |_| color)
                });
                if glyphs.ne(expected) {
                    fails.push(format!("card {i} row {row}: expected default {plain:?}, magic {enhanced:?}"));
                }
                let (mut white_ink, mut blue_ink) = (0, 0);
                for y in band.y.ceil() as u32..band.bottom() as u32 {
                    for x in band.x.ceil() as u32..band.right() as u32 {
                        let p = pixel(&rgba, x as f32, y as f32);
                        if near(p, white, 3) { white_ink += 1; }
                        if near(p, blue, 3) { blue_ink += 1; }
                    }
                }
                let blue_ok = if enhanced.is_empty() { blue_ink == 0 } else { blue_ink >= 20 };
                if white_ink < 20 || !blue_ok {
                    fails.push(format!("card {i} row {row}: {white_ink} default pixels, {blue_ink} magic pixels for {plain:?} {enhanced:?}"));
                }
                value_spans.push(serde_json::json!({"card": i, "row": row, "default": plain, "magic": enhanced,
                    "default_pixels": white_ink, "magic_pixels": blue_ink}));
            }
            let mid = r.y + r.h * 0.5;
            let edges = [pixel(&rgba, r.x + 0.5, mid), pixel(&rgba, r.x + r.w - 0.5, mid), pixel(&rgba, r.x + r.w * 0.5, r.y + 0.5), pixel(&rgba, r.x + r.w * 0.5, r.y + r.h - 0.5)];
            if !edges.iter().all(|p| near(*p, border, 8)) {
                fails.push(format!("card {i} outline pixels {edges:?}, want {border:?}"));
            }
            let body_h = item_tooltip::block_h(card.body.len(), line_h, pad);
            let divider = (!card.hints.is_empty()).then(|| pixel(&rgba, r.x + r.w * 0.5, (r.y + body_h).round() + 0.5));
            if let Some(p) = divider
                && !near(p, border, 8)
            {
                // the divider sits on the block boundary; allow the next pixel row (rounding)
                let below = pixel(&rgba, r.x + r.w * 0.5, (r.y + body_h).round() + 1.5);
                let above = pixel(&rgba, r.x + r.w * 0.5, (r.y + body_h).round() - 0.5);
                if !near(below, border, 8) && !near(above, border, 8) {
                    fails.push(format!("card {i} divider pixel {p:?}, want {border:?}"));
                }
            }
            let want_h = body_h + item_tooltip::block_h(card.hints.len(), line_h, pad);
            if (r.h - want_h).abs() > 1. {
                fails.push(format!("card {i} height {:.1}, want {want_h:.1}", r.h));
            }
            cards_json.push(serde_json::json!({
                "rect": [r.x, r.y, r.w, r.h],
                "body": card.body.iter().map(|t| visible(t)).collect::<Vec<_>>(),
                "hints": card.hints.iter().map(|t| visible(t)).collect::<Vec<_>>(),
                "outline": edges, "divider": divider,
            }));
        }
        // The title tint (the first body row's colour): sample the brightest pixels of the hovered card's first row.
        if let (Some(tint), Some(card)) = (case.title_tint, drawn.first()) {
            let r = card.rect;
            let (y0, y1) = ((r.y + pad[1]) as u32, (r.y + pad[1] + line_h) as u32);
            let (mut sum, mut n) = ([0f64; 3], 0u32);
            for y in y0..y1.min(HEIGHT) {
                for x in (r.x as u32)..((r.x + r.w) as u32).min(WIDTH) {
                    let p = pixel(&rgba, x as f32, y as f32);
                    if *p.iter().max().unwrap() > 90 {
                        (0..3).for_each(|c| sum[c] += f64::from(p[c]));
                        n += 1;
                    }
                }
            }
            let mean = sum.map(|s| s / f64::from(n.max(1)));
            let e = look.color(tint);
            let e = [e[0], e[1], e[2]].map(|v| f64::from(v) * 255.);
            let cos = mean.iter().zip(&e).map(|(a, b)| a * b).sum::<f64>()
                / (mean.iter().map(|a| a * a).sum::<f64>().sqrt() * e.iter().map(|a| a * a).sum::<f64>().sqrt()).max(1e-9);
            if n < 20 || cos < 0.97 {
                fails.push(format!("title mean colour {mean:.0?} ({n} px), {tint:?} is {e:.0?} (cos {cos:.3})"));
            }
        }
        // Crop for the side-by-side sheet: the cards and the pointed item, or the inventory panel.
        let mut crop = drawn.iter().map(|c| c.rect).chain(anchor).fold(None::<[f32; 4]>, |acc, r| {
            let [x0, y0, x1, y1] = acc.unwrap_or([r.x, r.y, r.x + r.w, r.y + r.h]);
            Some([x0.min(r.x), y0.min(r.y), x1.max(r.x + r.w), y1.max(r.y + r.h)])
        });
        if crop.is_none() {
            let ui = app.ui.as_mut().unwrap();
            let layout = ui.layout.as_ref().unwrap();
            let t = layout.transform(EXTENT);
            let bag = t.rect(layout.grid.footprint(0, 0, [10, 4]));
            let slots: Vec<draw::Rect> = layout.slots.iter().map(|s| t.rect(s.rect)).collect();
            crop = slots.iter().chain([&bag]).fold(None::<[f32; 4]>, |acc, r| {
                let [x0, y0, x1, y1] = acc.unwrap_or([r.x, r.y, r.x + r.w, r.y + r.h]);
                Some([x0.min(r.x), y0.min(r.y), x1.max(r.x + r.w), y1.max(r.y + r.h)])
            });
        }
        let ui = app.ui.as_mut().unwrap();
        // Keep the original corner samples alongside the composited fill checks.
        let fills: Vec<serde_json::Value> = ui.snapshot.inventory.as_ref().map_or_else(Vec::new, |inv| {
            inv.items
                .iter()
                .filter_map(|it| {
                    let d2r_ui::inventory::Location::Bag { column, row } = it.location else { return None };
                    let layout = ui.layout.as_ref()?;
                    let r = layout.transform(EXTENT).rect(layout.grid.footprint(column, row, it.size));
                    Some(serde_json::json!({ "id": it.id, "label": it.label, "corner": pixel(&rgba, r.x + 3., r.y + 3.) }))
                })
                .collect()
        });
        std::fs::write(dir.join(format!("retail_{}_1920x1080.rgba", case.name)), &rgba).expect("write dump");
        let report = serde_json::json!({
            "case": case.name, "shift": case.shift, "right_clicks": case.right_clicks,
            "anchor": anchor.map(|a| [a.x, a.y, a.w, a.h]), "crop": crop, "cards": cards_json,
            "line_h": line_h, "pad": pad, "border": border, "bag_fills": fills, "failures": fails,
            "exact_rows": exact_rows, "verified_fills": verified_fills, "value_spans": value_spans,
        });
        std::fs::write(dir.join(format!("retail_{}.json", case.name)), serde_json::to_string_pretty(&report).unwrap()).expect("write report");
        eprintln!(
            "retail_item_tooltips_gpu_dump: {}: {} cards {:?}, {}",
            case.name,
            drawn.len(),
            drawn.iter().map(|c| (c.body.first().map(|t| visible(t)), c.hints.iter().map(|t| visible(t)).collect::<Vec<_>>())).collect::<Vec<_>>(),
            if fails.is_empty() { "PASS".to_owned() } else { format!("FAIL {fails:?}") }
        );
        verdicts.push((case.name, fails.is_empty()));
        failures.extend(fails.into_iter().map(|f| format!("{}: {f}", case.name)));
    }
    eprintln!(
        "retail_item_tooltips_gpu_dump: adapter {} ({:?}, driver {}), {} cases, {} pass, {} failures",
        info.name,
        info.backend,
        info.driver_info,
        verdicts.len(),
        verdicts.iter().filter(|v| v.1).count(),
        failures.len()
    );
    assert!(failures.is_empty(), "{failures:#?}");
}

/// Separate from the retail gallery. Decode the stock through the same receipt fixture,
/// then move the projections into an authored shop with explicit buy prices.
#[test]
#[ignore = "installed English assets, classic columns, Windows DX12 and VENDOR_TOOLTIP_GPU_DUMP"]
fn vendor_item_level_dx12() {
    use crate::presentation::{ComputedPrice, StoreItemView, VendorMode, VendorView};
    use d2r_ui::merchant_prices::Transaction;
    use d2r_ui::options::store::{Store, gameplay::ids::{LARGE_FONT, SHOW_ITEM_LEVEL}};

    let dir = std::path::PathBuf::from(std::env::var_os("VENDOR_TOOLTIP_GPU_DUMP")
        .filter(|s| !s.is_empty()).expect("VENDOR_TOOLTIP_GPU_DUMP"));
    std::fs::create_dir_all(&dir).unwrap();
    let w = Witness::get();
    let world = World {
        items: vec![
            (Spec { level: 47, ..leather(2) }, At::Bag(2, 1)),
            (Spec { flags: ItemFlags::COMPACT_SAVE, ..spec(35, b"hp1 ") }, At::Bag(5, 2)),
        ],
        strength: 120,
        stash: false,
    };
    let mut snapshot = publish(w, &world, &ItemRules::load(w.files));
    let mut vendor = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Trade) };
    for item in Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items.drain(..) {
        let (level, gold) = match item.id {
            2 => (Some(47), 723),
            35 => (None, 27),
            id => panic!("unexpected stock {id}"),
        };
        assert_eq!(item.hover.item_level, level);
        vendor.items.push(StoreItemView { tab: 3, item, price: Some(ComputedPrice { gold, transaction: Transaction::Buy }) });
    }
    snapshot.bag_move_births = None;
    snapshot.vendor = Some(Arc::new(vendor));

    let (publisher, presenter, actions) = crate::presentation::channel();
    let mut settings = Store::memory();
    settings.set(LARGE_FONT, true.into());
    let mut app = App::new(presenter.shared, presenter.actions, Config { size: SIZE, ..Default::default() });
    app.present_trace = None;
    app.create_ui(Arc::new(std::sync::RwLock::new(settings)), None).unwrap();
    publisher.publish(snapshot);
    app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
    let _ = frame(&mut app);
    let ui = app.ui.as_mut().unwrap();
    let vendor = &ui.vendor;
    let view = ui.snapshot.vendor.clone();
    let mut centres = Vec::new();
    let look = item_tooltip::Look::from_assets(&ui.overlay.assets);
    let (mut top, mut height) = (0., 0.);
    let _ = ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
        centres = vendor.store_item_centres(u, view.as_deref());
        top = u.px(look.padding[1]);
        height = u.line_h(&look.font);
    });
    assert_eq!(centres.len(), 2);
    let store = ui.overlay.options.store.clone();
    let buy = visible(&ui.overlay.assets.text(d2r_ui::vendor_panel::BUY_APPENDER));
    assert!(!buy.is_empty());
    while actions.try_recv().is_some() {}

    let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("graphics adapter");
    assert_eq!(adapter.get_info().backend, wgpu::Backend::Dx12);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("vendor tooltip"), ..Default::default() }))
        .expect("graphics device");
    let mut renderer = d2r_ui::gpu::Renderer::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let background: Vec<u8> = std::iter::repeat_n([GREY[0], GREY[1], GREY[2], 255], (WIDTH * HEIGHT) as usize).flatten().collect();

    let mut results = Vec::new();
    let mut baseline = std::collections::BTreeMap::new();
    for enabled in [true, false] {
        if !enabled {
            store.write().unwrap().set(SHOW_ITEM_LEVEL, false.into());
        }
        for (id, cost, title, level) in [
            (2, "Cost: 723", "Leather Armor", "Item Level: 47"),
            (35, "Cost: 27", "Minor Healing Potion", "Item Level: Unknown"),
        ] {
            let cursor = centres.iter().find(|c| c.0 == id).unwrap().2;
            app.ui.as_mut().unwrap().cursor_moved(cursor.map(f64::from));
            let _ = frame(&mut app);
            let out = frame(&mut app);
            let ui = app.ui.as_mut().unwrap();
            let [card] = ui.quick.drawn.as_slice() else { panic!("expected one vendor card for {id}") };
            let mut rows: Vec<_> = card.body.iter().map(|s| visible(s)).collect();
            assert_eq!(rows[0], cost);
            assert_eq!(rows[1], title);
            assert_eq!(rows.iter().filter(|s| s.starts_with("Cost:")).count(), 1);
            assert_eq!(rows.iter().filter(|s| s.starts_with("Item Level:")).count(), usize::from(enabled));
            assert!(card.hints.iter().any(|s| visible(s) == buy));
            let r = card.rect;
            assert!(r.x >= 0. && r.y >= 0. && r.right() <= EXTENT[0] && r.bottom() <= EXTENT[1]);
            let rgba = renderer.composite_rgba(&device, &queue, &background, WIDTH, HEIGHT, &out.list, ui.overlay.glyphs()).unwrap();
            let mut ink = Vec::new();
            for (row, tint) in [(0, Tint::Substring), (2, Tint::Default)] {
                if row == 2 && !enabled { continue; }
                let band = draw::Rect::new(r.x + 3., r.y + top + height * row as f32, r.w - 6., height);
                let mut count = 0;
                for y in band.y.ceil() as u32..band.bottom() as u32 {
                    for x in band.x.ceil() as u32..band.right() as u32 {
                        if near(pixel(&rgba, x as f32, y as f32), look.color(tint), 3) { count += 1; }
                    }
                }
                assert!(count >= 20, "stock {id} row {row}: {count} text pixels");
                ink.push(count);
            }
            let name = format!("vendor_{id}_{}_1920x1080.rgba", if enabled { "default" } else { "off" });
            std::fs::write(dir.join(&name), rgba).unwrap();
            results.push(serde_json::json!({"file": name, "body": rows, "hints": card.hints, "rect": r.arr(), "ink": ink}));
            if enabled {
                assert_eq!(rows.remove(2), level);
                baseline.insert(id, (rows, card.hints.clone()));
            } else {
                assert_eq!((rows, card.hints.clone()), baseline.remove(&id).unwrap());
            }
        }
    }
    while let Some(action) = actions.try_recv() {
        assert!(matches!(&action, Action::Wire(crate::wire::commands::WireCommand::TradeUiFacts(_))), "hover sent {action:?}");
    }
    std::fs::write(dir.join("vendor.json"), serde_json::to_vec_pretty(&results).unwrap()).unwrap();
}

#[test]
#[ignore = "installed English assets, classic columns, Windows DX12 and WEAPON_CARD_GPU_DUMP"]
fn weapon_card_level_dx12() {
    let dir = std::path::PathBuf::from(std::env::var_os("WEAPON_CARD_GPU_DUMP")
        .filter(|s| !s.is_empty()).expect("WEAPON_CARD_GPU_DUMP"));
    std::fs::create_dir_all(&dir).unwrap();
    let w = Witness::get();
    for id in [218, 219] {
        let def = w.classic.get(id).unwrap();
        assert_eq!((def.save_bits, def.save_add, def.param_bits, def.val_shift), (6, 0, 0, 0));
    }
    let axe = |id, stats: &'static [(u16, i64)]| Spec { durability: (28, 28), stats, ..spec(id, b"hax ") };
    let world = World {
        items: vec![
            (axe(41, &[(218, 2)]), At::Bag(2, 0)),
            (axe(42, &[(219, 16)]), At::Bag(4, 0)),
            (axe(43, &[]), At::Bag(6, 0)),
        ],
        strength: 120,
        stash: false,
    };
    let mut snapshot = publish(w, &world, &ItemRules::load(w.files));
    for (spec, _) in &world.items {
        let item = snapshot.inventory.as_ref().unwrap().items.iter().find(|i| i.id == spec.id).unwrap();
        assert_eq!(item.size, [1, 3]);
        assert_eq!(item.hover.item_level, Some(30));
        let crate::presentation::HoverField::Value(lists) = &item.hover.stats else { panic!("missing stats for {}", spec.id) };
        assert!(lists.complete && lists.base.iter().all(|s| s.param == 0));
        assert_eq!(lists.base.iter().map(|s| (s.id, s.value)).collect::<Vec<_>>().as_slice(), spec.stats);
    }
    let (mut app, publisher, actions) = open_inventory(snapshot.clone());
    let ui = app.ui.as_mut().unwrap();
    let template = ui.tables.item_modifier("ItemStats1l").unwrap();
    let durability = item_tooltip::fill(&ui.tables.item_modifier("ItemStats1d").unwrap(), &[28, 28]);
    let look = item_tooltip::Look::from_assets(&ui.overlay.assets);
    let (mut top, mut height) = (0., 0.);
    ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
        top = u.px(look.padding[1]);
        height = u.line_h(&look.font);
    });

    let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("graphics adapter");
    assert_eq!(adapter.get_info().backend, wgpu::Backend::Dx12);
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("weapon card"), ..Default::default() }))
        .expect("graphics device");
    let mut renderer = d2r_ui::gpu::Renderer::new(&device, &queue, wgpu::TextureFormat::Rgba8Unorm);
    let background: Vec<u8> = std::iter::repeat_n([GREY[0], GREY[1], GREY[2], 255], (WIDTH * HEIGHT) as usize).flatten().collect();

    let mut results = Vec::new();
    let mut failures = Vec::new();
    // Same inventory Arc and stationary pointer through each level change.
    // 218 adds floor(level * 2 / 8). 219 adds floor(6 * (level * 2) / 100).
    for (id, maxima) in [
        (41, [Some(26), Some(16), None]),
        (42, [Some(15), Some(10), None]),
        (43, [Some(6); 3]),
    ] {
        let ui = app.ui.as_mut().unwrap();
        let cursor = point_rect(ui, Point::Bag(id)).unwrap().center();
        ui.cursor_moved(cursor.map(f64::from));
        for (level, maximum) in [Some(80), Some(41), None].into_iter().zip(maxima) {
            snapshot.hud.attributes.remove(&u16::from(model::stat::LEVEL));
            if let Some(n) = level {
                snapshot.hud.attributes.insert(u16::from(model::stat::LEVEL), n);
            }
            publisher.publish(snapshot.clone());
            app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
            let _ = frame(&mut app);
            let out = frame(&mut app);
            let ui = app.ui.as_mut().unwrap();
            assert_eq!(ui.panel.hovered_item(), Some(id));
            let [card] = ui.quick.drawn.as_slice() else { panic!("expected one bag card for {id}") };
            let r = card.rect;
            assert!(r.x >= 0. && r.y >= 0. && r.right() <= EXTENT[0] && r.bottom() <= EXTENT[1]);
            let rows: Vec<_> = card.body.iter().map(|s| visible(s)).collect();
            let item = snapshot.inventory.as_ref().unwrap().items.iter().find(|i| i.id == id).unwrap();
            assert_eq!(rows[0], item.label);
            let expected = maximum.map(|max| item_tooltip::fill(&template, &[3, max]));
            let line = expected.as_ref().unwrap_or(&durability);
            let suffix = maximum.filter(|&max| max > 6).map(|max| max.to_string()).unwrap_or_default();
            let plain = line.strip_suffix(suffix.as_str()).expect("English maximum at end of range");
            let raw = if suffix.is_empty() { plain.to_owned() } else { format!("{plain}\u{ff}c3{suffix}\u{ff}c0") };
            let prefix = template.split_once('%').unwrap().0;
            assert!(!prefix.is_empty());
            let count = rows.iter().filter(|s| s.starts_with(prefix)).count();
            let semantic = card.body.get(1) == Some(&raw) && count == usize::from(maximum.is_some())
                && rows.get(1 + count) == Some(&durability);

            let rgba = renderer.composite_rgba(&device, &queue, &background, WIDTH, HEIGHT, &out.list, ui.overlay.glyphs()).unwrap();
            let bg = out.list.quads.iter().rposition(|q| matches!(q.tex, draw::Tex::White)
                && q.dst == r.arr() && q.tint == look.background).expect("card background");
            let band = draw::Rect::new(r.x + 3., r.y + top + height, r.w - 6., height);
            let white = look.color(Tint::Default);
            let blue = look.color(Tint::Magic);
            let glyphs = out.list.quads[bg + 1..].iter().filter_map(|q| {
                let [x, y, w, h] = q.dst;
                (matches!(q.tex, draw::Tex::Glyphs) && band.contains([x + w * 0.5, y + h * 0.5])
                    && !look.font.shadow.is_some_and(|(shadow, _)| shadow == q.tint)).then_some(q.tint)
            });
            let colors = [(plain, white), (suffix.as_str(), blue)].into_iter().flat_map(|(s, color)| {
                s.chars().filter(|c| !c.is_whitespace()).map(move |_| color)
            });
            let spans = glyphs.eq(colors);
            let (mut normal, mut magic) = (0, 0);
            for y in band.y.ceil() as u32..band.bottom() as u32 {
                for x in band.x.ceil() as u32..band.right() as u32 {
                    let p = pixel(&rgba, x as f32, y as f32);
                    if near(p, white, 3) { normal += 1; }
                    if near(p, blue, 3) { magic += 1; }
                }
            }
            let ink = normal >= 20 && if suffix.is_empty() { magic == 0 } else { magic >= 20 };
            let file = format!("axe_{id}_{}_1920x1080.rgba", level.unwrap_or_default());
            std::fs::write(dir.join(&file), rgba).unwrap();
            if !semantic || !spans || !ink {
                failures.push(format!("{file}: expected {raw:?}, got {rows:?}, spans={spans}, pixels={normal}/{magic}"));
            }
            results.push(serde_json::json!({"file": file, "id": id, "level": level, "body": card.body, "expected": raw,
                "rect": r.arr(), "band": band.arr(), "semantic": semantic, "spans": spans, "ink": ink,
                "default_pixels": normal, "magic_pixels": magic}));
        }
    }
    std::fs::write(dir.join("weapon-card.json"), serde_json::to_vec_pretty(&results).unwrap()).unwrap();
    while let Some(action) = actions.try_recv() {
        assert!(matches!(&action, Action::Wire(crate::wire::commands::WireCommand::TradeUiFacts(_))), "hover sent {action:?}");
    }
    assert!(failures.is_empty(), "{failures:#?}");
}
