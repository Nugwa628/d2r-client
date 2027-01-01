//! Tooltip damage header tests use the installed item tables and a committed seven-frame 1.14d fixture.
//! It contains the player and hireling assignments and a mercenary's ethereal Insight Thresher with four runes.
//!
//! - The classic 1.14d `itemstatcost.txt` (the server's save columns) is `D2R_CLASSIC_ITEMSTATCOST`, or else derived
//!   from the host's classic Diablo II archives as `d2r-realm launch` does (`d2_tables::classic114`; game data,
//!   read on the host, never committed).
//! - The installed tables come from `D2R_GAME_FILES` (`GameFiles::init_from_env`).
use super::{Tables, hover_facts};
use crate::live_items::LiveItems;
use crate::presentation::{ItemView, WeaponDamage};
use crate::server_stats::ServerColumns;
use crate::world::ClientWorld;
use d2r_assets::gamefiles::{GameFiles, init_from_env};
use d2r_assets::item_catalog::ItemCatalog;
use d2_tables::classic114::{self, Outcome};
use d2_gs::d2gs::{WorldEvent, decode_world};
use d2_items::item_stats::{StatDefs, parse_itemstatcost};
use d2_items::items::ItemFlags;
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

const WEAPON: u32 = 99;
const CAPTURE: &str = include_str!("tooltip_private_capture.txt");

pub(super) struct Witness {
    pub(super) catalog: Arc<ItemCatalog>,
    pub(super) classic: StatDefs,
    pub(super) columns: &'static ServerColumns,
    pub(super) files: &'static GameFiles,
    tables: Tables,
}

fn classic_itemstatcost() -> PathBuf {
    match classic114::prepare() {
        Outcome::Kept(path) => PathBuf::from(path),
        Outcome::Set { path, .. } => path,
        other => panic!("the classic 1.14d itemstatcost.txt is required: {}", other.line()),
    }
}

impl Witness {
    pub(super) fn get() -> &'static Self {
        static WITNESS: OnceLock<Witness> = OnceLock::new();
        WITNESS.get_or_init(|| {
            let files = init_from_env().unwrap().expect("D2R_GAME_FILES");
            let path = classic_itemstatcost();
            let classic = std::fs::read_to_string(&path).unwrap();
            let columns: &'static ServerColumns = Box::leak(Box::new(ServerColumns::read(&path)));
            assert!(matches!(columns, ServerColumns::Classic { .. }), "classic columns from {}", path.display());
            Self {
                catalog: Arc::new(ItemCatalog::load(files, "enUS")),
                classic: parse_itemstatcost(&classic).unwrap(),
                columns,
                files,
                tables: Tables::load(&d2r_ui::assets::GameReader::new().unwrap()),
            }
        })
    }

    /// The witness frames with this tag, in capture order.
    pub(super) fn frames(&self, tag: &str) -> Vec<Vec<u8>> {
        CAPTURE
            .lines()
            .filter(|line| !line.starts_with('#'))
            .filter_map(|line| line.split_once(' '))
            .filter(|(t, _)| *t == tag)
            .map(|(_, hex)| (0..hex.len()).step_by(2).map(|pos| u8::from_str_radix(&hex[pos..pos + 2], 16).unwrap()).collect())
            .collect()
    }

    pub(super) fn frame(&self, tag: &str) -> Vec<u8> {
        let mut frames = self.frames(tag);
        assert_eq!(frames.len(), 1, "one {tag} frame");
        frames.remove(0)
    }

    pub(super) fn socketed_hireling(&self) -> crate::presentation::HirelingView {
        let mut world = self.world();
        world.apply(&decode(&self.frame("merc_item")));
        for frame in self.frames("socket") {
            world.apply(&decode(&frame));
        }
        world.apply(&decode(&self.frame("merc")));
        crate::hireling_feed::view_with(&world, None, None, Some(true)).unwrap()
    }

    fn world(&self) -> ClientWorld {
        let event = decode(&self.frame("assign"));
        let WorldEvent::PlayerAssigned { ref name, .. } = event else { panic!("retained assignment") };
        let mut world = ClientWorld::new(std::str::from_utf8(name).unwrap());
        world.items = LiveItems::with_server_columns(Some(Arc::clone(&self.catalog)), self.columns);
        world.apply(&event);
        world
    }


    fn rows(&self, item: &ItemView) -> Vec<String> {
        hover_facts(item, &self.tables, None).lines(&|key| self.tables.item_modifier(key))
            .into_iter().map(|line| line.text.into_owned()).collect()
    }
}
fn decode(bytes: &[u8]) -> WorldEvent {
    let (event, used) = decode_world(bytes).unwrap().unwrap();
    assert_eq!(used, bytes.len());
    event
}

fn bag_parent(owned: &[u8]) -> Vec<u8> {
    let mut packet = vec![0x9c, 0x04, (owned.len() - 5) as u8, owned[3]];
    packet.extend_from_slice(&owned[4..8]);
    packet.extend_from_slice(&owned[13..]);
    for bit in 42..60 {
        packet[8 + bit / 8] &= !(1 << (bit % 8));
    }
    packet[8 + 57 / 8] |= 1 << (57 % 8);
    packet
}

fn bag_item(world: &mut ClientWorld) -> ItemView {
    world.items.view().items.iter().find(|item| item.id == WEAPON).unwrap().clone()
}

fn merc_item(world: &ClientWorld) -> ItemView {
    crate::hireling_feed::view_with(world, None, None, Some(true)).unwrap().equipment.into_iter().find(|i| i.id == WEAPON).unwrap()
}


#[derive(Default)]
pub(super) struct Bits { pub(super) bytes: Vec<u8>, offset: usize }

impl Bits {
    pub(super) fn push(&mut self, value: u32, width: u8) {
        assert!(width == 32 || value < (1 << width));
        for bit in 0..width {
            if self.offset.is_multiple_of(8) {
                self.bytes.push(0);
            }
            self.bytes[self.offset / 8] |= ((value >> bit & 1) as u8) << (self.offset % 8);
            self.offset += 1;
        }
    }

    pub(super) fn value(&mut self, table: &StatDefs, stat: u16, value: i64) {
        let row = table.get(stat).unwrap();
        assert_eq!(row.param_bits, 0);
        self.push((value + row.save_add).try_into().unwrap(), row.save_bits);
    }

    /// A stat with a parameter: the parameter, then the value (1.14d item stat list).
    pub(super) fn value_param(&mut self, table: &StatDefs, stat: u16, param: u32, value: i64) {
        let row = table.get(stat).unwrap();
        assert!(row.param_bits > 0, "stat {stat} takes no parameter");
        self.push(param, row.param_bits);
        self.push((value + row.save_add).try_into().unwrap(), row.save_bits);
    }
}

fn authored_weapon(w: &Witness, base: &[u8; 4], quality: u32, flags: u32, stats: &[(u16, i64)], complete: bool) -> ItemView {
    let mut bits = Bits::default();
    for (value, width) in [(flags, 32), (101, 10), (0, 3), (0, 12), (1, 3), (u32::from_le_bytes(*base), 32), (0, 3), (30, 7), (quality, 4), (0, 1), (0, 1)] {
        bits.push(value, width);
    }
    if quality == 1 {
        bits.push(0, 3);
    }
    bits.value(&w.classic, 73, 0);
    let row = w.catalog.resolve_wire(base).unwrap();
    if row.stackable == Some(true) {
        bits.push(10, 9);
    }
    if flags & ItemFlags::IDENTIFIED != 0 {
        for &(stat, value) in stats {
            if stat != 18 {
                bits.push(stat.into(), 9);
            }
            bits.value(&w.classic, stat, value);
        }
        if complete {
            bits.push(511, 9);
        }
    }
    let mut parent = vec![0x9c, 4, (8 + bits.bytes.len()) as u8, 0];
    parent.extend_from_slice(&WEAPON.to_le_bytes());
    parent.extend_from_slice(&bits.bytes);
    let mut world = w.world();
    world.apply(&decode(&parent));
    bag_item(&mut world)
}

#[test]
fn installed_authored_weapon_modes_and_item_local_modifiers() {
    let w = Witness::get();
    let identified = ItemFlags::IDENTIFIED;
    let axe = authored_weapon(w, b"hax ", 2, identified, &[], true);
    assert_eq!(axe.hover.weapon_damage, WeaponDamage { one_hand: Some((3, 6)), ..WeaponDamage::default() });
    let giant = authored_weapon(w, b"gix ", 2, identified, &[], true);
    assert_eq!(giant.hover.weapon_damage, WeaponDamage { two_hand: Some((22, 45)), ..WeaponDamage::default() });
    let claymore = authored_weapon(w, b"clm ", 2, identified, &[(17, 100), (18, 50), (21, 2), (24, 3)], true);
    assert_eq!(claymore.hover.weapon_damage, WeaponDamage { one_hand: Some((9, 24)), two_hand: Some((19, 63)), throw: None });
    let knife = authored_weapon(w, b"tkf ", 2, identified | ItemFlags::ETHEREAL, &[(17, 20), (18, 50), (22, 3), (159, 2), (160, 1)], true);
    assert_eq!(knife.hover.weapon_damage, WeaponDamage { one_hand: Some((4, 7)), two_hand: None, throw: Some((11, 16)) });
    let rows = w.rows(&knife);
    assert_eq!(&rows[1..3], &["Throw Damage: 11 to 16", "One-Hand Damage: ÿc34 to 7ÿc0"]);
    let low = authored_weapon(w, b"hax ", 1, identified, &[], true);
    assert_eq!(low.hover.weapon_damage.one_hand, Some((2, 4)));
    let unidentified = authored_weapon(w, b"hax ", 2, 0, &[], true);
    assert_eq!(unidentified.hover.weapon_damage.one_hand, Some((3, 6)));
}

#[test]
fn retained_merc_and_authored_bag_match_staged_insight_rows() {
    let w = Witness::get();
    assert!(w.files.contains("data/global/excel/weapons.txt"));
    let mut merc = w.world();
    let mut bag = w.world();
    let parent = w.frame("merc_item");
    let sockets = w.frames("socket");
    assert_eq!(sockets.len(), 4);
    merc.apply(&decode(&parent));
    bag.apply(&decode(&bag_parent(&parent)));
    assert_eq!(bag_item(&mut bag).hover.weapon_damage, WeaponDamage::default());
    for frame in &sockets {
        let event = decode(frame);
        merc.apply(&event);
        bag.apply(&event);
    }
    merc.apply(&decode(&w.frame("merc")));
    for (context, item) in [("decoded mercenary", merc_item(&merc)), ("authored bag envelope", bag_item(&mut bag))] {
        assert_eq!(item.label, "Insight");
        assert_eq!(item.hover.weapon_damage, WeaponDamage { one_hand: None, two_hand: Some((73, 759)), throw: None });
        let rows = w.rows(&item);
        assert!(rows.iter().any(|r| r == "Two-Hand Damage: 73 to 759"));
        assert!(rows.iter().any(|r| r == "+260% Enhanced Damage"));
        println!("{context}: {} / {}", rows[1], rows.iter().find(|r| r.as_str() == "+260% Enhanced Damage").unwrap());
    }
    // Parent refresh gates all stale socket records until their current receipts arrive.
    merc.apply(&decode(&parent));
    assert_eq!(merc_item(&merc).hover.weapon_damage, WeaponDamage::default());
    for frame in &sockets {
        merc.apply(&decode(frame));
    }
    assert_eq!(merc_item(&merc).hover.weapon_damage.two_hand, Some((73, 759)));
}

#[test]
fn weapon_card_level_uses_current_context_and_raw_classic_rates() {
    let w = Witness::get();
    let item = authored_weapon(w, b"8hx ", 2, ItemFlags::IDENTIFIED, &[(17, 200), (18, 200), (218, 20)], true);
    let crate::presentation::HoverField::Value(lists) = &item.hover.stats else { panic!("missing lists") };
    assert!(lists.complete);
    assert_eq!(lists.base.iter().map(|s| (s.id, s.value)).collect::<Vec<_>>(), [(17, 200), (18, 200), (218, 20)]);
    let at = |level| super::hover_facts_with_level(&item, &w.tables, None, level).two_hand_damage;
    assert_eq!(at(None), None);
    assert_eq!(at(Some(0)), None);
    assert_eq!(at(Some(80)), Some((99, 365)));
    assert_eq!(at(Some(41)), Some((99, 267)));
    assert_eq!(at(None), None);
    assert_eq!(item.hover.weapon_damage, WeaponDamage::default());
}

#[test]
fn weapon_card_level_rounds_sources_separately_and_lifts_last() {
    use crate::presentation::{HoverField, HoverSocketProperties, HoverSocketPropertySource, HoverStat};
    let w = Witness::get();
    let mut item = authored_weapon(w, b"hax ", 2, ItemFlags::IDENTIFIED, &[(21, 20), (218, 8)], true);
    let at = |item: &ItemView, level| super::hover_facts_with_level(item, &w.tables, None, Some(level)).one_hand_damage;
    assert_eq!(at(&item, 10), Some((23, 24)));
    assert_eq!(at(&item, 30), Some((23, 36)));
    item.hover.socket_properties = HoverField::Unknown;
    assert_eq!(at(&item, 30), None);

    let mut bow = authored_weapon(w, b"8hx ", 2, ItemFlags::IDENTIFIED, &[(17, 10), (18, 10), (24, 4), (218, 1), (219, 10)], true);
    let stat = |id, value| HoverStat { id, param: 0, value };
    let jewel = |rate| HoverField::Value(vec![HoverSocketProperties {
        id: 101, source: HoverSocketPropertySource::JewelBase, stats: vec![stat(17, 4), stat(18, 4), stat(218, rate)],
    }]);
    bow.hover.socket_properties = jewel(1);
    let shown = |item: &ItemView| super::hover_facts_with_level(item, &w.tables, None, Some(7)).two_hand_damage;
    // 55 + 4 flat + floor(55 * 14 / 100) + (2 * 7 >> 3) + floor(55 * 8 / 100).
    assert_eq!(shown(&bow), Some((37, 71)));
    bow.hover.socket_properties = jewel(i64::MAX);
    assert_eq!(shown(&bow), None);
}

#[test]
fn weapon_card_level_marks_only_the_raised_maximum() {
    let w = Witness::get();
    let item = authored_weapon(w, b"hax ", 2, ItemFlags::IDENTIFIED, &[(218, 1)], true);
    let at = |level| super::hover_facts_with_level(&item, &w.tables, None, Some(level));
    assert_eq!(at(7).one_hand_enhanced, [false, false]);
    assert_eq!(at(8).one_hand_enhanced, [false, true]);
    assert_eq!(at(8).one_hand_damage, Some((3, 7)));
}

#[test]
fn weapon_card_level_scales_each_mode_and_rejects_time_modifiers() {
    let w = Witness::get();
    let at = |item: &ItemView| {
        let facts = super::hover_facts_with_level(item, &w.tables, None, Some(80));
        (facts.one_hand_damage, facts.two_hand_damage, facts.throw_damage)
    };
    let sword = authored_weapon(w, b"7gd ", 2, ItemFlags::IDENTIFIED, &[(218, 20)], true);
    assert_eq!(at(&sword), (Some((25, 265)), Some((58, 315)), None));
    let knife = authored_weapon(w, b"tkf ", 2, ItemFlags::IDENTIFIED | ItemFlags::ETHEREAL, &[(219, 10)], true);
    assert_eq!(at(&knife), (Some((3, 8)), None, Some((6, 26))));
    for id in [272, 273] {
        let timed = authored_weapon(w, b"hax ", 2, ItemFlags::IDENTIFIED, &[(218, 20), (id, 1)], true);
        let crate::presentation::HoverField::Value(lists) = &timed.hover.stats else { panic!("missing stats") };
        assert!(lists.complete);
        assert_eq!(lists.base.iter().map(|s| (s.id, s.value)).collect::<Vec<_>>(), [(218, 20), (id, 1)]);
        assert_eq!(at(&timed), (None, None, None));
    }
}

#[test]
fn unresolved_damage_inputs_withhold_the_header() {
    let w = Witness::get();
    let incomplete = authored_weapon(w, b"hax ", 2, ItemFlags::IDENTIFIED, &[(21, 3)], false);
    assert_eq!(incomplete.hover.weapon_damage, WeaponDamage::default());
    let per_level = authored_weapon(w, b"hax ", 2, ItemFlags::IDENTIFIED, &[(218, 1)], true);
    assert_eq!(per_level.hover.weapon_damage, WeaponDamage::default());
}

#[test]
fn known_weapon_damage_raises_an_inverted_maximum_above_the_minimum() {
    let w = Witness::get();
    let inversion = authored_weapon(w, b"hax ", 2, ItemFlags::IDENTIFIED, &[(21, 20)], true);
    assert_eq!(inversion.hover.weapon_damage, WeaponDamage { one_hand: Some((23, 24)), ..WeaponDamage::default() });
}

/// An installed string of the description rows: item-modifiers.json, then the rows' own strings.
fn installed_string(w: &Witness, key: &str) -> String {
    w.tables.item_modifier(key).or_else(|| w.tables.weapon_rows.string(key)).unwrap_or_else(|| panic!("installed string {key}"))
}

/// Every row of the shared description builder for a viewer of `class` (no inventory, no requirement view).
fn full_rows(w: &Witness, item: &ItemView, class: Option<u8>) -> Vec<String> {
    static STRINGS: OnceLock<std::collections::HashMap<String, String>> = OnceLock::new();
    let strings = STRINGS.get_or_init(|| {
        let reader = d2r_ui::assets::GameReader::new().unwrap();
        d2r_ui::assets::Assets::load(Box::new(reader)).unwrap().strings
    });
    let class_name = class.and_then(|c| w.tables.class_table_name(c));
    super::build_item_tooltip_lines(item, false, d2r_ui::options::show_item_level(), None, &w.tables, None, Some(30), class_name, class, None, strings, &|key| {
        w.tables.item_modifier(key)
    })
    .into_iter()
    .map(|line| line.text.into_owned())
    .collect()
}

#[test]
fn weapon_class_and_attack_speed_row_follows_the_viewer_and_item_attack_rate() {
    use crate::presentation::tables::weapon_speed::{CLASS_WORDS, SPEED_WORDS};
    let w = Witness::get();
    assert!(!w.tables.weapon_rows.is_empty(), "{:?}", w.tables.missing);
    let word = |key: &str| installed_string(w, key);
    assert!(!installed_string(w, "WeaponDescThrownPotion").contains("%s"));
    let class_row = |class: &str, speed: &str| word(class).replacen("%s", speed, 1);
    let sword = |bucket: usize| class_row("WeaponDescSword - %s", &word(SPEED_WORDS[bucket]));
    let sword_prefix = word("WeaponDescSword - %s").split("%s").next().unwrap().to_owned();
    let identified = ItemFlags::IDENTIFIED;
    // Phase Blade (speed -30) and Crystal Sword (0) for a Paladin (class 3).
    let blade = authored_weapon(w, b"7cr ", 2, identified, &[], true);
    let rows = full_rows(w, &blade, Some(3));
    println!("Phase Blade, Paladin: {rows:?}");
    assert!(rows.contains(&sword(1)), "{rows:?}");
    let crystal = authored_weapon(w, b"crs ", 2, identified, &[], true);
    let rows = full_rows(w, &crystal, Some(3));
    println!("Crystal Sword, Paladin: {rows:?}");
    // Without properties the row closes the box (its place among the requirements: `ItemFacts::lines` tests).
    assert_eq!(rows.last(), Some(&sword(2)), "{rows:?}");
    // The Sorceress's own offset: Crystal Sword is one word slower.
    assert!(full_rows(w, &crystal, Some(1)).contains(&sword(3)));
    // The item's own faster attack rate: a faster word, marked blue.
    let fast = authored_weapon(w, b"crs ", 2, identified, &[(93, 20)], true);
    let rows = full_rows(w, &fast, Some(3));
    println!("Crystal Sword +20 IAS, Paladin: {rows:?}");
    assert!(rows.contains(&class_row("WeaponDescSword - %s", &format!("ÿc3{}", word(SPEED_WORDS[1])))), "{rows:?}");
    // No viewer class, or an attack rate total that is not known: no row.
    let rows = full_rows(w, &crystal, None);
    assert!(!rows.iter().any(|r| r.starts_with(&sword_prefix)), "{rows:?}");
    let unidentified = authored_weapon(w, b"crs ", 4, 0, &[], true);
    let rows = full_rows(w, &unidentified, Some(3));
    println!("unidentified magic Crystal Sword: {rows:?}");
    assert!(!rows.iter().any(|r| r.starts_with(&sword_prefix)), "{rows:?}");
    assert_eq!(rows.last(), Some(&word("ItemStats1b")), "Unidentified closes the box: {rows:?}");
    // Every class word and speed word is installed.
    for key in CLASS_WORDS.iter().map(|(_, key)| *key).chain(SPEED_WORDS) {
        word(key);
    }
}

#[test]
fn loose_gems_runes_jewels_and_charms_describe_their_use() {
    use crate::presentation::tables::weapon_speed::{CHARM_LINE, FILLER_BLOCKS, FILLER_LINE};
    let w = Witness::get();
    let word = |key: &str| installed_string(w, key);
    let lookup = |key: &str| Some(installed_string(w, key));
    let rows = |code: &str| -> Vec<String> {
        let hover = crate::presentation::ItemHover { base_code: Some(code.into()), ..Default::default() };
        super::filler_desc_lines(&hover, &w.tables, &lookup).into_iter().map(|l| l.text.into_owned()).collect()
    };
    let label = |i: usize| word(FILLER_BLOCKS[i].0);
    for code in ["r01", "r07", "r08", "r15", "r24", "r30", "r33", "gcv", "gpr", "skz", "jew", "cm1", "cm3", "hp1"] {
        println!("{code}: {:?}", rows(code));
    }
    // El Rune: two stats per block, each stat on its own line with a trailing comma on the labelled line.
    let el = rows("r01");
    assert_eq!(
        el,
        [
            word(FILLER_LINE),
            String::new(),
            format!("{} +50 to Attack Rating,", label(0)),
            "+1 to Light Radius".into(),
            format!("{} +15 Defense,", label(1)),
            "+1 to Light Radius".into(),
            format!("{} +15 Defense,", label(2)),
            "+1 to Light Radius".into(),
            format!("{} +15 Defense,", label(3)),
            "+1 to Light Radius".into(),
            String::new(),
        ],
        "El Rune splits every multi-stat block across lines: {el:?}"
    );
    // Eld and Pul Runes: two weapon stats split across lines; single-stat armor/helm/shield blocks stay on one line.
    for code in ["r02", "r21"] {
        let r = rows(code);
        assert_eq!(r.len(), 8, "{code}: {r:?}");
        assert!(r[2].starts_with(&format!("{} ", label(0))) && r[2].ends_with(','), "{code}: {r:?}");
        assert!(!r[3].ends_with(','), "{code}: {r:?}");
        assert!(r[4].starts_with(&format!("{} ", label(1))) && !r[4].ends_with(','), "{code}: {r:?}");
        assert!(r[5].starts_with(&format!("{} ", label(2))) && !r[5].ends_with(','), "{code}: {r:?}");
        assert!(r[6].starts_with(&format!("{} ", label(3))) && !r[6].ends_with(','), "{code}: {r:?}");
    }
    // Perfect Skull (a multi-stat gem): keeps `, ` inline on one line for Weapons, Armor, and Helms.
    let skull = rows("skz");
    assert_eq!(skull.len(), 7, "Perfect Skull keeps one line per block: {skull:?}");
    assert!(skull[2].starts_with(&format!("{} ", label(0))) && skull[2].contains(", "), "{skull:?}");
    assert!(skull[3].starts_with(&format!("{} ", label(1))) && skull[3].contains(", "), "{skull:?}");
    assert!(skull[4].starts_with(&format!("{} ", label(2))) && skull[4].contains(", "), "{skull:?}");
    assert!(skull[5].starts_with(&format!("{} ", label(3))) && !skull[5].contains(", "), "{skull:?}");
    // Tal: one poison line on weapons, the resist on the others.
    let tal = rows("r07");
    assert_eq!(tal.len(), 7, "{tal:?}");
    assert_eq!(tal[0], word(FILLER_LINE));
    assert_eq!((tal[1].as_str(), tal[6].as_str()), ("", ""));
    for (i, row) in tal[2..6].iter().enumerate() {
        assert!(row.starts_with(&format!("{} ", label(i))), "{tal:?}");
    }
    assert!(tal[2].to_lowercase().contains("poison"), "{tal:?}");
    assert!(tal[5].contains("35%"), "{tal:?}");
    // Ral and a Perfect Ruby: the fire damage pair is one line.
    for code in ["r08", "gpr"] {
        let rows = rows(code);
        assert!(rows.len() == 7 && rows[2].to_lowercase().contains("fire damage"), "{rows:?}");
    }
    // A jewel has only the closing line; a charm its own line; a potion neither.
    assert_eq!(rows("jew"), [word(FILLER_LINE)]);
    assert_eq!(rows("cm1"), [word(CHARM_LINE)]);
    assert!(rows("hp1").is_empty());
}

#[test]
fn retained_insight_shows_every_header_row_in_retail_order() {
    let w = Witness::get();
    let mut merc = w.world();
    // The synthetic 0x59 name must bind the local player before the hireling's equipment arrives.
    assert_eq!(merc.hud.character_name, "FixtureBarbOne");
    assert_eq!(merc.player_id, Some(1));
    assert_eq!(merc.hud.class, Some(4));
    merc.apply(&decode(&w.frame("merc_item")));
    for frame in &w.frames("socket") {
        merc.apply(&decode(frame));
    }
    merc.apply(&decode(&w.frame("merc")));
    let item = merc_item(&merc);
    let rows = full_rows(w, &item, Some(3));
    println!("Insight for a Paladin viewer: {rows:#?}");
    let at = |text: &str| rows.iter().position(|r| r.contains(text)).unwrap_or_else(|| panic!("{text}: {rows:?}"));
    let damage = at("Two-Hand Damage: 73 to 759");
    let durability = at(&w.tables.item_modifier("ItemStats1d").unwrap().replace("%i", "").replace("%d", "")[..10]);
    let speed = at(w.tables.item_modifier("WeaponDescPoleArm").unwrap().split("%s").next().unwrap());
    let enhanced = at("+260% Enhanced Damage");
    assert!(at("Insight") < damage && damage < durability && durability < speed && speed < enhanced, "{rows:?}");
    assert!(rows.last().unwrap().contains('4'), "the socket line closes the box: {rows:?}");
}

#[test]
fn installed_boots_kick_damage_for_an_assassin_only() {
    let w = Witness::get();
    let boots = crate::presentation::ItemHover { armor_base_code: Some("xtb".into()), ..Default::default() };
    assert_eq!(w.tables.weapon_rows.kick_damage(&boots, Some(6)), Some((37, 64)));
    assert_eq!(w.tables.weapon_rows.kick_damage(&boots, Some(3)), None);
    let kick = w.tables.item_modifier(d2r_ui::item_tooltip::KICK_DAMAGE);
    println!("kick template {kick:?}");
    assert!(kick.is_some_and(|t| t.matches("%d").count() == 2));
}
