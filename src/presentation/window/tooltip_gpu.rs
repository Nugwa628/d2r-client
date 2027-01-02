//! GPU frames of the inventory item description box (`TOOLTIP_GPU_DUMP=<dir>`, skipped without it).
//!
//! The window's own overlay pass (`App::draw_overlay`) with the inventory opened from the HUD button and the pointer
//! resting on one bag item per frame, 1920x1080, drawn by `d2r_ui::gpu::Renderer` over a flat grey background
//! (no world). The bag items are 1.14d item bitstreams decoded by `LiveItems` with the classic save columns
//! from the fixture reader. The Insight fixture moves into the bag.
//!
//! Each frame checks:
//! - the drawn box is the size of the presenter's rows (`build_item_tooltip_lines`, `item_tooltip::rows`) and
//!   sits where `item_tooltip::place` puts it over the hovered item, inside the output and not cut off;
//! - every tooltip glyph lies inside the box, every non-empty row has glyphs and an empty row none;
//! - the GPU pixels of each single-colour row have the row's colour;
//! - the row order of the item and exact action hints, with and without the hovered item's bag identity.
//!
//! Files: `tooltip_<case>_1920x1080.rgba` and `tooltip_<case>.json` (box, anchor, rows, hints) per case.
use super::combined_panel_preview::{click_menu, frame};
use super::tooltip_private::{Bits, Witness};
use super::*;
use crate::inventory_actions::{BagBirth, ItemRules, PlayerStats};
use crate::item_requirements::RequirementViews;
use crate::live_items::LiveItems;
use crate::merchant_price_view::PriceWire;
use crate::world::PlayerHud;
use d2_items::items::{ItemFlags, ItemPacket, decode_item_packet};
use d2r_assets::item_catalog::ItemTable;
use d2r_ui::draw;
use d2r_ui::inventory::Location;
use d2r_ui::text::{HAlign, VAlign};

const WIDTH: u32 = 1920;
const HEIGHT: u32 = 1080;
const SIZE: [u32; 2] = [WIDTH, HEIGHT];
const EXTENT: [f32; 2] = [WIDTH as f32, HEIGHT as f32];
const PLAYER: u32 = 1;
const SORCERESS: u8 = 1;
const PALADIN: u8 = 3;
const ASSASSIN: u8 = 6;
const INSIGHT: u32 = 99;
const GREY: [u8; 3] = [40, 40, 40];

#[path = "tooltip_details_cpu.rs"]
mod details_cpu;

/// One authored item.
pub(super) struct Spec {
    pub id: u32,
    pub code: &'static [u8; 4],
    pub quality: u32,
    /// item level (the reader caps the socket count by it: `ItemEntry::socket_total`)
    pub level: u32,
    pub identified: bool,
    pub flags: u32,
    pub defense: Option<i64>,
    /// (current, maximum); `(0, 0)` is an item without durability
    pub durability: (i64, i64),
    pub sockets: Option<i64>,
    /// Filled count in the item header, independent of the total (stat 194). Send the children immediately after it.
    pub sockets_filled: u32,
    pub stats: &'static [(u16, i64)],
    /// low (1) / superior (3) quality type, 3 bits
    pub kind: u32,
    /// stack quantity of a stackable base (9 bits)
    pub quantity: u32,
    /// unique (quality 7) / set (quality 5) record index, 12 bits (item-tooltips 1212)
    pub row: u32,
    /// magic (quality 4) wire prefix / suffix ids, 11 bits each (0 = none; `ItemCatalog` module note)
    pub affixes: (u32, u32),
    /// stats with a parameter: (stat, param, value), written after `stats`
    pub param_stats: &'static [(u16, u32, i64)],
    /// the 3-bit inventory graphic index of a base with alternate pictures (rings, amulets, charms)
    pub gfx: Option<u32>,
}

impl Spec {
    pub(super) const fn new(id: u32, code: &'static [u8; 4]) -> Self {
        Self { id, code, quality: 2, level: 30, identified: true, flags: 0, defense: None, durability: (0, 0), sockets: None, sockets_filled: 0, stats: &[], kind: 0, quantity: 1, row: 0, affixes: (0, 0), param_stats: &[], gfx: None }
    }
}

/// Where an authored item is: (mode, body location, x, y, page field) of the 1.14d item bitstream.
#[derive(Clone, Copy, Debug)]
pub(super) enum At {
    Bag(u8, u8),
    Stash(u8, u8),
    TradePartner(u8, u8),
    TradeLocal(u8, u8),
    Cube(u8, u8),
    Equip(u8),
    Belt(u8),
    Socket { parent: u32, index: u8 },
}

/// The 0x9C PutInContainer packet of `spec` at bag cell (`column`, `row`), in the client form of the 1.14d item
/// bitstream (flags, version, mode, location, code, header, quality data, table fields, stat lists).
fn author(w: &Witness, spec: &Spec, column: u8, row: u8) -> ItemPacket {
    author_at(w, spec, At::Bag(column, row))
}

/// A 0x9C PutInContainer packet or an owned 0x9D ItemInSocket receipt.
pub(super) fn author_at(w: &Witness, spec: &Spec, at: At) -> ItemPacket {
    let (mode, body, column, row, page) = match at {
        At::Bag(c, r) => (0, 0, c, r, 1),
        At::TradePartner(c, r) => (0, 0, c, r, 2),
        At::TradeLocal(c, r) => (0, 0, c, r, 3),
        At::Cube(c, r) => (0, 0, c, r, 4),
        At::Stash(c, r) => (0, 0, c, r, 5),
        At::Equip(loc) => (1, loc, 0, 0, 0),
        At::Belt(slot) => (2, 0, slot, 0, 0),
        At::Socket { index, .. } => (6, 0, index, 0, 0),
    };
    let entry = w.catalog.resolve_wire(spec.code).unwrap_or_else(|| panic!("installed base {:?}", spec.code));
    let compact = spec.flags & ItemFlags::COMPACT_SAVE != 0;
    let location_flags = match at {
        At::Socket { .. } => ItemFlags::DELETED | ItemFlags::JUST_SAVED,
        _ => ItemFlags::ITEM,
    };
    let flags = location_flags | if spec.identified { ItemFlags::IDENTIFIED } else { 0 } | spec.flags;
    let mut b = Bits::default();
    for (value, width) in [(flags, 32), (101, 10), (mode, 3), (u32::from(body), 4), (u32::from(column), 4), (u32::from(row), 4), (page, 3)] {
        b.push(value, width);
    }
    b.push(u32::from_le_bytes(*spec.code), 32);
    if !compact {
        let charm = entry.type_chain.iter().any(|t| t == "scha");
        let gfx = spec.gfx.or(charm.then_some(0));
        b.push(spec.sockets_filled, 3);
        b.push(spec.level, 7);
        b.push(spec.quality, 4);
        b.push(u32::from(gfx.is_some()), 1);
        if let Some(index) = gfx {
            b.push(index, 3);
        }
        b.push(0, 1);
        match spec.quality {
            1 | 3 => b.push(spec.kind, 3),
            4 if spec.identified => {
                b.push(spec.affixes.0, 11);
                b.push(spec.affixes.1, 11);
            }
            5 | 7 if spec.identified => b.push(spec.row, 12),
            2 if charm && spec.identified => {
                b.push(0, 1);
                b.push(0, 11);
            }
            _ => {}
        }
        if entry.table == ItemTable::Armor {
            b.value(&w.classic, 31, spec.defense.expect("armor defense"));
        }
        if matches!(entry.table, ItemTable::Armor | ItemTable::Weapons) {
            let (current, max) = spec.durability;
            b.value(&w.classic, 73, max);
            if max != 0 {
                b.value(&w.classic, 72, current);
            }
        }
        if entry.stackable == Some(true) {
            b.push(spec.quantity, 9);
        }
        if spec.flags & ItemFlags::SOCKETED != 0 {
            b.value(&w.classic, 194, spec.sockets.expect("socket count"));
        }
        if spec.identified {
            if spec.quality == 5 {
                // the set item's conditional list mask: no extra lists
                b.push(0, 5);
            }
            // 1.14d writes the second (and third) stat of these groups without its id
            const FOLLOWS: [(u16, u16); 8] = [(17, 18), (48, 49), (50, 51), (52, 53), (54, 55), (55, 56), (57, 58), (58, 59)];
            let mut prev = None;
            for &(stat, value) in spec.stats {
                if !prev.is_some_and(|p| FOLLOWS.contains(&(p, stat))) {
                    b.push(stat.into(), 9);
                }
                b.value(&w.classic, stat, value);
                prev = Some(stat);
            }
            for &(stat, param, value) in spec.param_stats {
                b.push(stat.into(), 9);
                b.value_param(&w.classic, stat, param, value);
            }
            b.push(511, 9);
        }
    }
    let mut packet = match at {
        At::Socket { .. } => vec![0x9d, 0x13, (13 + b.bytes.len()) as u8, 0x10],
        _ => vec![0x9c, 4, (8 + b.bytes.len()) as u8, 0],
    };
    packet.extend_from_slice(&spec.id.to_le_bytes());
    if let At::Socket { parent, .. } = at {
        packet.push(4); // owner unit type: item
        packet.extend_from_slice(&parent.to_le_bytes());
    }
    packet.extend_from_slice(&b.bytes);
    decode(&packet)
}

pub(super) fn decode(bytes: &[u8]) -> ItemPacket {
    let (packet, used) = decode_item_packet(bytes).unwrap().unwrap();
    assert_eq!(used, bytes.len());
    packet
}

/// The captured mercenary Insight (0x9D Equip) as a bag item at (`column`, `row`), then its four socket receipts.
fn insight(w: &Witness, column: u8, row: u8) -> Vec<ItemPacket> {
    let owned = w.frame("merc_item");
    let mut packet = vec![0x9c, 0x04, (owned.len() - 5) as u8, owned[3]];
    packet.extend_from_slice(&owned[4..8]);
    packet.extend_from_slice(&owned[13..]);
    let mut set = |at: usize, width: usize, value: u8| {
        for bit in 0..width {
            let (byte, mask) = (8 + (at + bit) / 8, 1 << ((at + bit) % 8));
            if value >> bit & 1 == 1 { packet[byte] |= mask } else { packet[byte] &= !mask }
        }
    };
    set(42, 3, 0); // mode: stored
    set(45, 4, 0); // body location
    set(49, 4, column);
    set(53, 4, row);
    set(57, 3, 1); // page: the inventory
    let mut out = vec![decode(&packet)];
    out.extend(w.frames("socket").iter().map(|f| decode(f)));
    out
}

/// Column-major first fit on the 10x4 bag.
fn pack(w: &Witness, specs: &[&Spec], reserved: &[(u8, u8, [u8; 2])]) -> Vec<(u8, u8)> {
    fn mark(c: u8, r: u8, [sw, sh]: [u8; 2], used: &mut [[bool; 4]; 10]) {
        for x in c..c + sw {
            for y in r..r + sh {
                used[usize::from(x)][usize::from(y)] = true;
            }
        }
    }
    let mut used = [[false; 4]; 10];
    for &(c, r, s) in reserved {
        mark(c, r, s, &mut used);
    }
    specs
        .iter()
        .map(|spec| {
            let (sw, sh) = w.catalog.resolve_wire(spec.code).and_then(|e| e.inv_size).expect("installed inventory size");
            let at = (0..=10 - sw).flat_map(|c| (0..=4 - sh).map(move |r| (c, r))).find(|&(c, r)| {
                (c..c + sw).all(|x| (r..r + sh).all(|y| !used[usize::from(x)][usize::from(y)]))
            });
            let (c, r) = at.unwrap_or_else(|| panic!("{:?} does not fit the bag", spec.code));
            mark(c, r, [sw, sh], &mut used);
            (c, r)
        })
        .collect()
}

struct Scene {
    items: LiveItems,
    wire: PriceWire,
}

impl Scene {
    fn new(w: &Witness, packets: Vec<ItemPacket>) -> Self {
        let mut items = LiveItems::with_server_columns(Some(Arc::clone(&w.catalog)), w.columns);
        items.set_player(PLAYER);
        items.set_bag_size([10, 4]);
        let mut wire = PriceWire::default();
        for p in &packets {
            items.apply(p);
            wire.on_item(p, &items);
        }
        items.confirm_inventory_loaded();
        Self { items, wire }
    }

    fn snapshot(&mut self, class: u8, rules: &ItemRules) -> Snapshot {
        let (level, strength, dexterity, vitality, energy) = (60u32, 120u32, 90u32, 150u32, 60u32);
        let totals = vec![(0, strength as i32), (2, dexterity as i32)];
        let wire = &self.wire;
        let item_requirements = RequirementViews::load().publish(
            Some(rules),
            &self.items,
            Some(PLAYER),
            PlayerStats { class: Some(class), level: Some(level), strength: Some(strength), dexterity: Some(dexterity) },
            &totals,
            Some(true),
            None,
            &|item| wire.header(item),
        );
        let inventory = self.items.view();
        let births = inventory.items.iter().filter_map(|v| BagBirth::read(PLAYER, self.items.get(v.id)?)).collect();
        Snapshot {
            hud: PlayerHud {
                character_name: "Tooltip".into(),
                class: Some(class),
                attributes: [(0, strength), (1, energy), (2, dexterity), (3, vitality), (12, level)].into(),
                life: Some(600),
                max_life: Some(600),
                mana: Some(200),
                max_mana: Some(200),
                ..Default::default()
            },
            inventory: Some(inventory),
            bag_move_births: Some(births),
            bag_belt_cursor_empty: self.items.cursor().is_none(),
            gold: Some(1000),
            weapon_set: Some(WeaponSet::One),
            item_requirements,
            difficulty: Some(0),
            expansion: Some(true),
            stat_totals: totals,
            ..Default::default()
        }
    }
}

// English test expectations independent of the window's hint selection and string lookup.
const DROP: &str = "Ctrl + Left Click to Drop";
const DROP_ONLY: &[&str] = &[DROP];
const EQUIP_DROP: &[&str] = &["Shift + Left Click to Equip", DROP];

/// One hover frame with ordered body fragments and exact hint rows.
struct Case {
    name: &'static str,
    item: u32,
    class: u8,
    hints: &'static [&'static str],
    order: &'static [&'static str],
    last: &'static str,
}

fn check_hints(ui: &UiState, item: u32, context: &str, expected: &[&str], fail: &mut impl FnMut(String)) -> Vec<String> {
    let cards = &ui.quick.drawn;
    let hints: Vec<String> = cards.first().map_or_else(Vec::new, |c| c.hints.iter().map(|t| visible(t)).collect());
    if ui.panel.hovered_item() != Some(item) || cards.len() != 1 || hints != expected {
        fail(format!("{context}: hovered {:?}, {} cards, hints {hints:?}, want item {item}, one card and {expected:?}",
            ui.panel.hovered_item(), cards.len()));
    }
    hints
}

/// The rows the window draws for `item` (the window's presenter call with the snapshot's inputs; no shop, no compare).
pub(super) fn presenter_lines(ui: &UiState, item: &crate::presentation::ItemView) -> Vec<item_tooltip::Line<'static>> {
    let snapshot = &ui.snapshot;
    let tables = &ui.tables;
    let class = snapshot.hud.class;
    let lines = build_item_tooltip_lines(
        item,
        false,
        super::item_level_enabled(&ui.overlay.options.store),
        snapshot.inventory.as_deref(),
        tables,
        snapshot.difficulty,
        snapshot.hud.attributes.get(&u16::from(model::stat::LEVEL)).copied(),
        class.and_then(|c| tables.class_table_name(c)),
        class,
        snapshot.item_requirements.as_deref(),
        &ui.overlay.assets.strings,
        &|key| tables.item_modifier(key),
    );
    lines.into_iter().map(|l| item_tooltip::Line::new(l.text.into_owned(), l.tint)).collect()
}

/// Expected box geometry of `lines` (the painter's own measure): (text width, line height, padding).
fn measure(ui: &mut UiState, lines: &[item_tooltip::Line<'_>]) -> (f32, f32, [f32; 4]) {
    let mut out = (0., 0., [0.; 4]);
    ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
        let look = item_tooltip::Look::from_assets(u.assets);
        let left = look.font.align(HAlign::Left, VAlign::Center);
        let mut unresolved = Vec::new();
        let text_w = item_tooltip::rows(lines)
            .iter()
            .map(|(t, tint)| {
                item_tooltip::runs(t, look.color(*tint), &look, &mut unresolved).iter().map(|(s, _)| u.text_width(s, &left)).sum::<f32>()
            })
            .fold(0f32, f32::max);
        out = (text_w, u.line_h(&look.font), look.padding.map(|p| u.px(p)));
    });
    out
}

pub(super) fn visible(text: &str) -> String {
    let mut out = String::new();
    let mut it = text.chars();
    while let Some(c) = it.next() {
        if c == 'ÿ' {
            it.next();
            it.next();
        } else {
            out.push(c);
        }
    }
    out
}

#[test]
fn tooltip_gpu_dump() {
    let Some(dir) = std::env::var_os("TOOLTIP_GPU_DUMP").map(std::path::PathBuf::from) else {
        eprintln!("tooltip_gpu_dump: TOOLTIP_GPU_DUMP not set, skipped");
        return;
    };
    std::fs::create_dir_all(&dir).expect("dump dir");
    let w = Witness::get();
    let rules = ItemRules::load(w.files);

    // Scene A (Paladin bag): Insight first, then the rest by first fit.
    const PHASE: Spec = Spec { durability: (0, 0), ..Spec::new(1, b"7cr ") };
    const CRYSTAL: Spec = Spec { durability: (20, 20), ..Spec::new(2, b"crs ") };
    const UNIDENTIFIED: Spec = Spec { quality: 4, identified: false, durability: (20, 20), ..Spec::new(3, b"crs ") };
    const MONARCH: Spec = Spec {
        level: 60,
        flags: ItemFlags::ETHEREAL | ItemFlags::SOCKETED,
        defense: Some(210),
        durability: (44, 44),
        sockets: Some(4),
        ..Spec::new(4, b"uit ")
    };
    const TAL: Spec = Spec { flags: ItemFlags::COMPACT_SAVE, ..Spec::new(5, b"r07 ") };
    const RAL: Spec = Spec { flags: ItemFlags::COMPACT_SAVE, ..Spec::new(6, b"r08 ") };
    const EL: Spec = Spec { flags: ItemFlags::COMPACT_SAVE, ..Spec::new(7, b"r01 ") };
    const RUBY: Spec = Spec { flags: ItemFlags::COMPACT_SAVE, ..Spec::new(8, b"gpr ") };
    const CHARM: Spec = Spec { quality: 4, stats: &[(19, 10)], ..Spec::new(9, b"cm1 ") };
    // Scene B: an orb and boots.
    const ORB: Spec = Spec { durability: (20, 20), ..Spec::new(11, b"ob1 ") };
    const BOOTS: Spec = Spec { defense: Some(41), durability: (18, 18), ..Spec::new(12, b"xtb ") };

    let a_specs = [&PHASE, &CRYSTAL, &UNIDENTIFIED, &MONARCH, &TAL, &RAL, &EL, &RUBY, &CHARM];
    let a_at = pack(w, &a_specs, &[(0, 0, [2, 4])]);
    let mut a_packets = insight(w, 0, 0);
    a_packets.extend(a_specs.iter().zip(&a_at).map(|(s, &(c, r))| author(w, s, c, r)));
    const BARDICHE: Spec = Spec {
        quality: 3,
        level: 50,
        flags: ItemFlags::SOCKETED,
        durability: (50, 50),
        sockets: Some(3),
        stats: &[(75, 10)],
        ..Spec::new(13, b"bar ")
    };
    let b_specs = [&ORB, &BOOTS, &BARDICHE];
    let b_at = pack(w, &b_specs, &[]);
    let b_packets: Vec<_> = b_specs.iter().zip(&b_at).map(|(s, &(c, r))| author(w, s, c, r)).collect();

    let scene_a = [
        Case { name: "phase_blade_paladin", item: 1, class: PALADIN, hints: DROP_ONLY, order: &["Phase Blade", "One-Hand Damage", "Required Level"], last: "Sword Class - Very Fast Attack Speed" },
        Case { name: "crystal_sword_paladin", item: 2, class: PALADIN, hints: EQUIP_DROP, order: &["Crystal Sword", "One-Hand Damage", "Durability: 20 of 20", "Required Strength: 43"], last: "Sword Class - Fast Attack Speed" },
        Case { name: "unidentified_crystal_sword", item: 3, class: PALADIN, hints: DROP_ONLY, order: &["Crystal Sword", "One-Hand Damage", "Durability"], last: "Unidentified" },
        Case { name: "insight_ethereal_socketed", item: INSIGHT, class: PALADIN, hints: DROP_ONLY, order: &["Insight", "Thresher", "'RalTirTalSol'", "Two-Hand Damage: 73 to 759", "Durability", "Polearm Class", "+260% Enhanced Damage"], last: "Ethereal (Cannot be Repaired), Socketed (4)" },
        Case { name: "ethereal_socketed_monarch", item: 4, class: PALADIN, hints: DROP_ONLY, order: &["Monarch", "Defense: 210", "Chance to Block", "Smite Damage", "Durability: 44 of 44", "Required Strength", "Required Level"], last: "Ethereal (Cannot be Repaired), Socketed (4)" },
        Case { name: "tal_rune", item: 5, class: PALADIN, hints: DROP_ONLY, order: &["Tal Rune", "Can be Inserted into Socketed Items", "Weapons:", "Armor:", "Helms:", "Shields:"], last: "Required Level" },
        Case { name: "ral_rune", item: 6, class: PALADIN, hints: DROP_ONLY, order: &["Ral Rune", "Can be Inserted into Socketed Items", "Weapons: Adds 5-30 fire damage", "Shields:"], last: "Required Level" },
        Case { name: "el_rune", item: 7, class: PALADIN, hints: DROP_ONLY, order: &["El Rune", "Can be Inserted into Socketed Items", "Weapons: +50 to Attack Rating,", "+1 to Light Radius", "Armor: +15 Defense,", "+1 to Light Radius", "Helms: +15 Defense,", "+1 to Light Radius", "Shields: +15 Defense,", "+1 to Light Radius"], last: "Required Level" },
        Case { name: "perfect_ruby", item: 8, class: PALADIN, hints: DROP_ONLY, order: &["Perfect Ruby", "Can be Inserted into Socketed Items", "Weapons: Adds 15-20 fire damage", "Armor: +38 to Life", "Shields:"], last: "Required Level" },
        Case { name: "small_charm", item: 9, class: PALADIN, hints: DROP_ONLY, order: &["Small Charm", "Keep in Inventory to Gain Bonus"], last: "+10 to Attack Rating" },
    ];
    let scene_b = [
        Case { name: "superior_bardiche_empty_sockets", item: 13, class: PALADIN, hints: EQUIP_DROP, order: &["Superior Bardiche", "Two-Hand Damage", "Durability: 50 of 55"], last: "Socketed (3)" },
        Case { name: "orb_sorceress", item: 11, class: SORCERESS, hints: EQUIP_DROP, order: &["Eagle Orb", "One-Hand Damage", "Durability"], last: "Attack Speed" },
        Case { name: "orb_paladin", item: 11, class: PALADIN, hints: DROP_ONLY, order: &["Eagle Orb", "One-Hand Damage", "Durability", "Sorceress Only"], last: "Attack Speed" },
        Case { name: "boots_assassin", item: 12, class: ASSASSIN, hints: EQUIP_DROP, order: &["Battle Boots", "Defense: 41", "Kick Damage: 37 to 64", "Durability: 18 of 18"], last: "Required" },
        Case { name: "boots_paladin", item: 12, class: PALADIN, hints: EQUIP_DROP, order: &["Battle Boots", "Defense: 41", "Durability: 18 of 18"], last: "Required" },
    ];

    // GPU
    let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        power_preference: wgpu::PowerPreference::HighPerformance,
        force_fallback_adapter: false,
        compatible_surface: None,
        apply_limit_buckets: false,
    }))
    .expect("graphics adapter");
    let info = adapter.get_info();
    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("tooltip dump"), ..Default::default() }))
        .expect("graphics device");
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = d2r_ui::gpu::Renderer::new(&device, &queue, format);
    let background: Vec<u8> = std::iter::repeat_n([GREY[0], GREY[1], GREY[2], 255], (WIDTH * HEIGHT) as usize).flatten().collect();

    let (publisher, presenter, actions) = crate::presentation::channel();
    let mut app = App::new(presenter.shared, presenter.actions, Config { size: SIZE, ..Default::default() });
    app.present_trace = None;
    app.create_ui(Arc::new(std::sync::RwLock::new(d2r_ui::options::store::Store::memory())), None).unwrap();

    let mut failures: Vec<String> = Vec::new();
    let mut opened = 0usize;
    let mut written = 0usize;
    for (packets, cases) in [(a_packets, &scene_a[..]), (b_packets, &scene_b[..])] {
        let mut scene = Scene::new(w, packets);
        for case in cases {
            let mut fail = |what: String| {
                eprintln!("tooltip_gpu_dump: {}: FAIL {what}", case.name);
                failures.push(format!("{}: {what}", case.name));
            };
            let snapshot = scene.snapshot(case.class, &rules);
            let births = snapshot.bag_move_births.as_deref().expect("published bag identities");
            let birth = births.iter().find(|b| b.id == case.item).copied();
            // Withhold only this receipt. Other items keep their real identities and the cursor stays empty.
            let mut control = snapshot.clone();
            control.bag_move_births = Some(births.iter().copied().filter(|b| b.id != case.item).collect());
            publisher.publish(control);
            app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
            // A class change is a character change, which closes the panels: open the inventory again.
            if !app.ui.as_ref().unwrap().panel.is_open() {
                click_menu(&mut app, "MiniMenuInventory");
                assert!(app.ui.as_ref().unwrap().panel.is_open(), "the HUD button opens the inventory");
                opened += 1;
                // The trade window's receiver facts are a local report to the session (nothing goes to the server).
                while let Some(a) = actions.try_recv() {
                    if !matches!(a, Action::Wire(crate::wire::commands::WireCommand::TradeUiFacts(_))) {
                        fail(format!("opening the inventory sent {a:?}"));
                    }
                }
            }
            let ui = app.ui.as_mut().unwrap();
            let item = ui.snapshot.inventory.as_ref().unwrap().items.iter().find(|i| i.id == case.item).cloned()
                .unwrap_or_else(|| panic!("{}: item {} published", case.name, case.item));
            let Location::Bag { column, row } = item.location else { panic!("{}: bag item", case.name) };
            let current_birth = scene.items.get(item.id)
                .filter(|live| scene.items.is_local(live))
                .and_then(|live| BagBirth::read(PLAYER, live));
            if !snapshot.bag_belt_cursor_empty || snapshot.cursor_item.is_some()
                || !birth.is_some_and(|b| Some(b) == current_birth && b.cell == [column, row])
            {
                fail(format!("expected empty cursor and current bag identity at ({column}, {row}), got {birth:?}"));
            }
            if item.hover.identified != Some(item.id != UNIDENTIFIED.id) {
                fail(format!("unexpected identification flag {:?}", item.hover.identified));
            }
            let layout = ui.layout.as_ref().unwrap();
            let anchor = layout.transform(EXTENT).rect(layout.grid.footprint(column, row, item.size));
            ui.cursor_moved(anchor.center().map(f64::from));
            let _ = frame(&mut app);
            let _ = frame(&mut app);
            let without_birth = check_hints(app.ui.as_ref().unwrap(), item.id, "without bag identity", DROP_ONLY, &mut fail);
            // Restore the identity at the same pointer before capturing the ordinary hover.
            publisher.publish(snapshot);
            app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
            let out = frame(&mut app);
            while let Some(a) = actions.try_recv() {
                fail(format!("hovering sent {a:?}"));
            }
            let ui = app.ui.as_mut().unwrap();
            let drawn_hints = check_hints(ui, item.id, "with bag identity", case.hints, &mut fail);
            let lines = presenter_lines(ui, &item);
            let rows: Vec<(String, item_tooltip::Tint)> = item_tooltip::rows(&lines).into_iter().map(|(t, tint)| (t.to_owned(), tint)).collect();
            let texts: Vec<String> = rows.iter().map(|(t, _)| visible(t)).collect();
            eprintln!("tooltip_gpu_dump: {}: {} '{}' at ({column}, {row}) size {:?}, rows {:#?}", case.name, item.id, item.label, item.size, rows);
            // order
            let mut at = 0usize;
            for want in case.order {
                match texts.iter().skip(at).position(|t| t.contains(want)) {
                    Some(p) => at += p + 1,
                    None => fail(format!("row {want:?} missing or out of order")),
                }
            }
            if !texts.last().is_some_and(|t| t.contains(case.last)) {
                fail(format!("last row {:?}, want {:?}", texts.last(), case.last));
            }
            // Measure the expected rows independently of what the window drew.
            if ui.quick.drawn.first().is_some_and(|c| c.body.iter().map(|t| visible(t)).ne(texts.iter().cloned())) {
                fail(format!("drawn body {:?} is not the presenter's rows", ui.quick.drawn.first().map(|c| &c.body)));
            }
            let hints = case.hints.iter().map(|&text| item_tooltip::Line::new(text, item_tooltip::Tint::Substring));
            let all: Vec<_> = lines.iter().cloned().chain(hints).collect();
            let (text_w, line_h, pad) = measure(ui, &all);
            let look = item_tooltip::Look::from_assets(&ui.overlay.assets);
            let size = item_tooltip::card_size(text_w, rows.len(), case.hints.len(), line_h, pad);
            let want = item_tooltip::place_box(anchor, size, EXTENT[0], EXTENT[1]);
            let body_bottom = item_tooltip::block_h(rows.len(), line_h, pad);
            // Locate the actual card even on a hint regression so the dump retains the evidence.
            let Some(card) = ui.quick.drawn.first() else { continue };
            let bg = out.list.quads.iter().rposition(|q| matches!(q.tex, draw::Tex::White) && q.tint == look.background && q.dst == card.rect.arr());
            let Some(bg) = bg else {
                fail(format!("no box of {:.1}x{:.1}", want.w, want.h));
                continue;
            };
            let [bx, by, bw, bh] = out.list.quads[bg].dst;
            let b = draw::Rect::new(bx, by, bw, bh);
            if (b.w - want.w).abs() >= 0.6 || (b.h - want.h).abs() >= 0.6 {
                fail(format!("box {:.1}x{:.1}, want {:.1}x{:.1}", b.w, b.h, want.w, want.h));
            }
            if (b.x - want.x).abs() > 0.6 || (b.y - want.y).abs() > 0.6 {
                fail(format!("box at ({:.1}, {:.1}), want ({:.1}, {:.1})", b.x, b.y, want.x, want.y));
            }
            if b.x < 0. || b.y < 0. || b.x + b.w > EXTENT[0] || b.y + b.h > EXTENT[1] {
                fail(format!("box {b:?} leaves the frame"));
            }
            if want.y > 0. && (b.y + b.h - anchor.y).abs() > 0.6 {
                fail(format!("box bottom {:.1} not on the item top {:.1}", b.y + b.h, anchor.y));
            }
            // glyphs drawn after the box (the tooltip's own text)
            let glyphs: Vec<[f32; 4]> = out.list.quads[bg + 1..].iter().filter(|q| matches!(q.tex, draw::Tex::Glyphs)).map(|q| q.dst).collect();
            let mut per_row = vec![0usize; rows.len()];
            let mut hint_glyphs = vec![0usize; case.hints.len()];
            for g in &glyphs {
                let [x, y, gw, gh] = *g;
                if x < b.x + pad[0] - 1.5 || x + gw > b.x + b.w - pad[2] + 1.5 || y + gh * 0.5 < b.y || y + gh * 0.5 > b.y + b.h {
                    fail(format!("glyph {g:?} outside the text area of {b:?}"));
                    continue;
                }
                if y + gh * 0.5 > b.y + body_bottom {
                    let i = ((y + gh * 0.5 - b.y - body_bottom - pad[1]) / line_h).floor().clamp(0., (case.hints.len() - 1) as f32) as usize;
                    hint_glyphs[i] += 1;
                    continue;
                }
                let i = ((y + gh * 0.5 - b.y - pad[1]) / line_h).floor().clamp(0., (rows.len() - 1) as f32) as usize;
                per_row[i] += 1;
            }
            for (i, &n) in hint_glyphs.iter().enumerate() {
                if n == 0 {
                    fail(format!("hint {i} {:?}: no glyphs", case.hints[i]));
                }
            }
            let shown: Vec<usize> = texts.iter().map(|t| t.chars().filter(|c| !c.is_whitespace()).count()).collect();
            for (i, (n, chars)) in per_row.iter().zip(&shown).enumerate() {
                if (*chars == 0) != (*n == 0) {
                    fail(format!("row {i} {:?}: {n} glyphs for {chars} visible characters", texts[i]));
                }
            }
            // GPU
            let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &background, WIDTH, HEIGHT, |enc, view| {
                renderer.encode(&device, &queue, enc, view, &out.list, ui.overlay.glyphs(), WIDTH, HEIGHT);
            })
            .expect("composite");
            let mut colours = Vec::new();
            for (i, (text, tint)) in rows.iter().enumerate() {
                let (y0, y1) = ((b.y + pad[1] + line_h * i as f32) as u32, (b.y + pad[1] + line_h * (i + 1) as f32) as u32);
                let (mut sum, mut n) = ([0f64; 3], 0u32);
                for y in y0..y1.min(HEIGHT) {
                    for x in (b.x as u32)..((b.x + b.w) as u32).min(WIDTH) {
                        let p = &rgba[((y * WIDTH + x) * 4) as usize..][..3];
                        if *p.iter().max().unwrap() > 90 {
                            for c in 0..3 {
                                sum[c] += f64::from(p[c]);
                            }
                            n += 1;
                        }
                    }
                }
                let mean = sum.map(|s| s / f64::from(n.max(1)));
                let expect = look.color(*tint);
                let e = [expect[0], expect[1], expect[2]].map(|v| f64::from(v) * 255.);
                let dot = mean.iter().zip(&e).map(|(a, b)| a * b).sum::<f64>();
                let cos = dot / (mean.iter().map(|a| a * a).sum::<f64>().sqrt() * e.iter().map(|a| a * a).sum::<f64>().sqrt()).max(1e-9);
                let blank = visible(text).trim().is_empty();
                if blank && n > 0 {
                    fail(format!("blank row {i} has {n} text pixels"));
                } else if !blank && n < 20 {
                    fail(format!("row {i} {:?}: {n} text pixels", visible(text)));
                } else if !blank && !text.contains('ÿ') && cos < 0.97 {
                    fail(format!("row {i} {:?}: mean colour {mean:.0?}, {tint:?} is {e:.0?} (cos {cos:.3})", visible(text)));
                }
                colours.push(serde_json::json!({ "text": visible(text), "tint": format!("{tint:?}"), "pixels": n, "mean": mean, "cos": cos }));
            }
            let inked = rgba.chunks(4).filter(|p| p[..3] != GREY).count();
            std::fs::write(dir.join(format!("tooltip_{}_1920x1080.rgba", case.name)), &rgba).expect("write dump");
            let report = serde_json::json!({
                "case": case.name, "item": item.id, "label": item.label, "class": case.class,
                "cell": [column, row], "size": item.size,
                "anchor": [anchor.x, anchor.y, anchor.w, anchor.h], "box": [b.x, b.y, b.w, b.h],
                "line_h": line_h, "pad": pad, "rows": colours, "glyphs_per_row": per_row,
                "identified": item.hover.identified, "hints": drawn_hints, "expected_hints": case.hints,
                "hint_glyphs": hint_glyphs, "hints_without_birth": without_birth,
            });
            std::fs::write(dir.join(format!("tooltip_{}.json", case.name)), serde_json::to_string_pretty(&report).unwrap()).expect("write report");
            eprintln!("tooltip_gpu_dump: {}: box {b:?}, line {line_h:.1} px, {} rows, glyphs {per_row:?}, {inked} pixels inked", case.name, rows.len());
            written += 1;
        }
    }
    eprintln!("tooltip_gpu_dump: adapter {} ({:?}, driver {}), {written} frames, inventory opened {opened} times, {} failures", info.name, info.backend, info.driver_info, failures.len());
    assert!(failures.is_empty(), "{failures:#?}");
}
