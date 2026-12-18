//! Deterministic Level-99 offline skill-testing character generator for both
//! classic 1.14d (`1.14d-saves/`, v96) and D2R 3.4 (`d2r-saves/`, v105).
//!
//! Runs completely offline with zero installed game files required, producing
//! byte-for-byte reproducible `.d2s` files across Linux and Windows.

pub mod tables;

use std::fs;
use std::path::Path;

use d2_items::d2r_item_codec::{D2rItemData, d2r_from_item};
use d2_items::item_codec::{
    Extended, F_COMPACT, F_IDENTIFIED, F_JUSTSAVED, F_RUNEWORD, F_SOCKETED, Item, MODE_BELT, MODE_EQUIP,
    MODE_SOCKETED, MODE_STORED, NormalData, Quality, Stat,
};
use d2_save::character::{self, Character, ClassicData, Golem, Header, Items, Mercenary, SavedItem};
use d2_save::d2r::{D2rSave, SaveFormat, game_version};
use d2_save::layout::char_stats::{CharStat, CharStats};
use d2_save::layout::d2r_head::{
    HeaderLadder, LadderV104, QuestRecord as D2rQuestRecord, SkillKey as D2rSkillKey,
    SkillSelection as D2rSkillSelection, WaypointRecord as D2rWaypointRecord,
};
use d2_save::layout::d2r_item_lists::{DemonSection, Record as D2rRecord};
use d2_save::layout::head::{
    PlayerIntro as ClassicPlayerIntro, QuestRecord as ClassicQuestRecord, Quests as ClassicQuests,
    SkillKey as ClassicSkillKey, SkillSelection as ClassicSkillSelection, WaypointRecord as ClassicWaypointRecord,
    Waypoints as ClassicWaypoints,
};
use d2_tables::SaveTables;

use crate::tables::{ClassicTables, D2rTables};

/// Classic 1.14d save directory inside a packaged release or local staging folder.
pub const CLASSIC_DIR: &str = "1.14d-saves";
/// D2R 3.4 native save directory inside a packaged release or local staging folder.
pub const D2R_DIR: &str = "d2r-saves";

/// D2R 3.4 save version.
pub const D2R_SAVE_VERSION: u32 = 105;

/// Fixed timestamp for deterministic builds (2026-12-12T00:00:00Z).
pub const FIXED_TIMESTAMP: u32 = 1_797_033_600;

/// Exact experience required for level 99 in LoD and D2R.
pub const LEVEL_99_EXPERIENCE: u64 = 3_520_485_254;

/// Mosaic runeword runes (Mal, Gul, Amn) and D2R runeword ID.
const MOSAIC_RUNES: [[u8; 4]; 3] = [*b"r23 ", *b"r25 ", *b"r11 "];
const MOSAIC_RUNEWORD_ID: u32 = 2717;

/// Body equipment slots (`body_loc` in item records).
const LOC_HEAD: u32 = 1;
const LOC_NECK: u32 = 2;
const LOC_TORSO: u32 = 3;
const LOC_RARM: u32 = 4;
const LOC_LARM: u32 = 5;
const LOC_RRING: u32 = 6;
const LOC_LRING: u32 = 7;
const LOC_BELT: u32 = 8;
const LOC_FEET: u32 = 9;
const LOC_GLOVES: u32 = 10;
const LOC_RARM2: u32 = 11;
const LOC_LARM2: u32 = 12;

/// Class IDs.
const AMAZON: u8 = 0;
const SORCERESS: u8 = 1;
const NECROMANCER: u8 = 2;
const PALADIN: u8 = 3;
const BARBARIAN: u8 = 4;
const DRUID: u8 = 5;
const ASSASSIN: u8 = 6;
const WARLOCK: u8 = 7;

/// High-stat level-99 skill-testing character attributes.
const BASE_STRENGTH: u64 = 300;
const BASE_ENERGY: u64 = 250;
const BASE_DEXTERITY: u64 = 250;
const BASE_VITALITY: u64 = 400;
const BASE_LIFE: u64 = 5000 << 8;
const BASE_MANA: u64 = 2500 << 8;
const BASE_STAMINA: u64 = 1000 << 8;
const INVENTORY_GOLD: u64 = 990_000;
const STASH_GOLD: u64 = 2_500_000;

/// Generated save payload ready for writing or inspection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GeneratedSave {
    pub folder: &'static str,
    pub filename: String,
    pub name: &'static str,
    pub class_id: u8,
    pub version: u32,
    pub bytes: Vec<u8>,
}

/// Complete equipment item definition independent of classic vs D2R wire layout.
#[derive(Clone, Debug)]
struct ItemSpec {
    item: Item,
    socketed: Vec<Item>,
}

impl ItemSpec {
    fn plain(item: Item) -> Self {
        Self { item, socketed: Vec::new() }
    }

    fn into_classic(self) -> SavedItem {
        SavedItem {
            item: self.item,
            pad_bits: 0,
            d2r: D2rItemData::default(),
            socketed: self
                .socketed
                .into_iter()
                .map(|s| SavedItem { item: s, pad_bits: 0, d2r: D2rItemData::default(), socketed: Vec::new() })
                .collect(),
        }
    }

    fn into_d2r(self, tables: &dyn SaveTables) -> Result<D2rRecord, String> {
        let item = d2r_from_item(&self.item, &D2rItemData::default(), 0, D2R_SAVE_VERSION, tables)?;
        let mut socketed = Vec::with_capacity(self.socketed.len());
        for s in self.socketed {
            let child = d2r_from_item(&s, &D2rItemData::default(), 0, D2R_SAVE_VERSION, tables)?;
            socketed.push(D2rRecord { item: child, socketed: Vec::new() });
        }
        Ok(D2rRecord { item, socketed })
    }
}

#[derive(Clone, Copy)]
struct WeaponSpec {
    code: [u8; 4],
    durability: Option<i64>,
    quantity: Option<u32>,
}

#[derive(Clone, Copy)]
struct ArmorSpec {
    code: [u8; 4],
    defense: i64,
    durability: i64,
}

#[derive(Clone, Copy)]
enum ArmSlot {
    Weapon(WeaponSpec),
    Armor(ArmorSpec),
    Arrows,
    MosaicClaw,
}

#[derive(Clone, Copy)]
struct HeroSpec {
    name: &'static str,
    class_id: u8,
    selected_skills: [u16; 4],
    head: ArmorSpec,
    torso: ArmorSpec,
    belt: ArmorSpec,
    rarm: ArmSlot,
    larm: Option<ArmSlot>,
    rarm2: ArmSlot,
    larm2: Option<ArmSlot>,
    caster: bool,
}

const SHAKO: ArmorSpec = ArmorSpec { code: *b"uap ", defense: 140, durability: 12 };
const SLAYER_GUARD: ArmorSpec = ArmorSpec { code: *b"baa ", defense: 120, durability: 55 };
const TOTEMIC_MASK: ArmorSpec = ArmorSpec { code: *b"dra ", defense: 98, durability: 20 };
const ARCHON_PLATE: ArmorSpec = ArmorSpec { code: *b"utp ", defense: 520, durability: 60 };
const DUSK_SHROUD: ArmorSpec = ArmorSpec { code: *b"uui ", defense: 460, durability: 20 };
const MONARCH: ArmorSpec = ArmorSpec { code: *b"uit ", defense: 148, durability: 86 };
const GILDED_SHIELD: ArmorSpec = ArmorSpec { code: *b"pa9 ", defense: 168, durability: 50 };
const HIEROPHANT_TROPHY: ArmorSpec = ArmorSpec { code: *b"nea ", defense: 70, durability: 20 };
const BLASPHEMOUS_GRIMOIRE: ArmorSpec = ArmorSpec { code: *b"waf ", defense: 150, durability: 30 };
const SPIDERWEB_SASH: ArmorSpec = ArmorSpec { code: *b"ulc ", defense: 62, durability: 12 };
const MITHRIL_COIL: ArmorSpec = ArmorSpec { code: *b"umc ", defense: 65, durability: 16 };
const MYRMIDON_GREAVES: ArmorSpec = ArmorSpec { code: *b"uhb ", defense: 71, durability: 24 };
const VAMPIREBONE_GLOVES: ArmorSpec = ArmorSpec { code: *b"uvg ", defense: 65, durability: 14 };

const CEREMONIAL_JAVELIN: WeaponSpec = WeaponSpec { code: *b"ama ", durability: Some(6), quantity: Some(80) };
const CEREMONIAL_BOW: WeaponSpec = WeaponSpec { code: *b"am7 ", durability: None, quantity: None };
const SWIRLING_CRYSTAL: WeaponSpec = WeaponSpec { code: *b"oba ", durability: Some(50), quantity: None };
const LICH_WAND: WeaponSpec = WeaponSpec { code: *b"7bw ", durability: Some(17), quantity: None };
const PHASE_BLADE: WeaponSpec = WeaponSpec { code: *b"7cr ", durability: None, quantity: None };
const BERSERKER_AXE: WeaponSpec = WeaponSpec { code: *b"7wa ", durability: Some(26), quantity: None };
const FLAIL: WeaponSpec = WeaponSpec { code: *b"fla ", durability: Some(30), quantity: None };
const QUARTERSTAFF: WeaponSpec = WeaponSpec { code: *b"8ls ", durability: Some(30), quantity: None };
const GREATER_TALONS: WeaponSpec = WeaponSpec { code: *b"9tw ", durability: Some(69), quantity: None };
const BONE_KNIFE: WeaponSpec = WeaponSpec { code: *b"7dg ", durability: Some(26), quantity: None };

/// Classic 1.14d roster (all 7 LoD classes, v96).
const CLASSIC_ROSTER: [HeroSpec; 7] = [
    HeroSpec {
        name: "TestAmazon",
        class_id: AMAZON,
        selected_skills: [24, 35, 31, 26],
        head: SHAKO,
        torso: ARCHON_PLATE,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::Weapon(CEREMONIAL_JAVELIN),
        larm: Some(ArmSlot::Armor(MONARCH)),
        rarm2: ArmSlot::Weapon(CEREMONIAL_BOW),
        larm2: Some(ArmSlot::Arrows),
        caster: false,
    },
    HeroSpec {
        name: "TestSorc",
        class_id: SORCERESS,
        selected_skills: [47, 64, 53, 54],
        head: SHAKO,
        torso: DUSK_SHROUD,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::Weapon(SWIRLING_CRYSTAL),
        larm: Some(ArmSlot::Armor(MONARCH)),
        rarm2: ArmSlot::Weapon(FLAIL),
        larm2: Some(ArmSlot::Armor(MONARCH)),
        caster: true,
    },
    HeroSpec {
        name: "TestNecro",
        class_id: NECROMANCER,
        selected_skills: [84, 70, 93, 74],
        head: SHAKO,
        torso: DUSK_SHROUD,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::Weapon(LICH_WAND),
        larm: Some(ArmSlot::Armor(HIEROPHANT_TROPHY)),
        rarm2: ArmSlot::Weapon(FLAIL),
        larm2: Some(ArmSlot::Armor(MONARCH)),
        caster: true,
    },
    HeroSpec {
        name: "TestPaladin",
        class_id: PALADIN,
        selected_skills: [106, 122, 112, 113],
        head: SHAKO,
        torso: ARCHON_PLATE,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::Weapon(PHASE_BLADE),
        larm: Some(ArmSlot::Armor(GILDED_SHIELD)),
        rarm2: ArmSlot::Weapon(FLAIL),
        larm2: Some(ArmSlot::Armor(GILDED_SHIELD)),
        caster: false,
    },
    HeroSpec {
        name: "TestBarb",
        class_id: BARBARIAN,
        selected_skills: [151, 149, 132, 154],
        head: SLAYER_GUARD,
        torso: ARCHON_PLATE,
        belt: MITHRIL_COIL,
        rarm: ArmSlot::Weapon(PHASE_BLADE),
        larm: Some(ArmSlot::Weapon(PHASE_BLADE)),
        rarm2: ArmSlot::Weapon(BERSERKER_AXE),
        larm2: Some(ArmSlot::Weapon(BERSERKER_AXE)),
        caster: false,
    },
    HeroSpec {
        name: "TestDruid",
        class_id: DRUID,
        selected_skills: [245, 250, 224, 247],
        head: TOTEMIC_MASK,
        torso: ARCHON_PLATE,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::Weapon(FLAIL),
        larm: Some(ArmSlot::Armor(MONARCH)),
        rarm2: ArmSlot::Weapon(QUARTERSTAFF),
        larm2: None,
        caster: true,
    },
    HeroSpec {
        name: "TestAssassin",
        class_id: ASSASSIN,
        selected_skills: [255, 271, 280, 276],
        head: SHAKO,
        torso: DUSK_SHROUD,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::Weapon(GREATER_TALONS),
        larm: Some(ArmSlot::Weapon(GREATER_TALONS)),
        rarm2: ArmSlot::Weapon(FLAIL),
        larm2: Some(ArmSlot::Armor(MONARCH)),
        caster: false,
    },
];

/// D2R 3.4 native roster (all 8 classes including Dual-Mosaic Assassin and Warlock, v105).
const D2R_ROSTER: [HeroSpec; 8] = [
    CLASSIC_ROSTER[0],
    CLASSIC_ROSTER[1],
    CLASSIC_ROSTER[2],
    CLASSIC_ROSTER[3],
    CLASSIC_ROSTER[4],
    CLASSIC_ROSTER[5],
    HeroSpec {
        name: "MosaicSin",
        class_id: ASSASSIN,
        selected_skills: [255, 280, 270, 275],
        head: SHAKO,
        torso: DUSK_SHROUD,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::MosaicClaw,
        larm: Some(ArmSlot::MosaicClaw),
        rarm2: ArmSlot::Weapon(FLAIL),
        larm2: Some(ArmSlot::Armor(MONARCH)),
        caster: false,
    },
    HeroSpec {
        name: "TestWarlock",
        class_id: WARLOCK,
        selected_skills: [395, 394, 398, 401],
        head: SHAKO,
        torso: DUSK_SHROUD,
        belt: SPIDERWEB_SASH,
        rarm: ArmSlot::Weapon(BONE_KNIFE),
        larm: Some(ArmSlot::Armor(BLASPHEMOUS_GRIMOIRE)),
        rarm2: ArmSlot::Weapon(FLAIL),
        larm2: Some(ArmSlot::Armor(MONARCH)),
        caster: true,
    },
];

fn completed_quest_words() -> Vec<u16> {
    // Mark major act progression, reward, and boss quests completed across all 5 acts.
    // Includes Act V Quest 6 (word 40 = Baal / Eve of Destruction) so Hell and Terror Zones are open.
    let mut words = vec![0u16; 48];
    for idx in [
        0usize, 1, 2, 3, 4, 5, 6, 7, 9, 10, 11, 12, 13, 14, 15, 17, 18, 19, 20, 21, 22, 23, 25, 26, 27, 28, 35, 36,
        37, 38, 39, 40,
    ] {
        words[idx] = 0x0001;
    }
    words
}

fn unlocked_waypoints_history() -> Vec<u16> {
    // Tag 0x102 followed by all 39 waypoints set (0x7fffffffff).
    vec![0x0102, 0xFFFF, 0xFFFF, 0x007F, 0, 0, 0, 0]
}

fn character_stats() -> CharStats {
    let values: [u64; 16] = [
        BASE_STRENGTH,
        BASE_ENERGY,
        BASE_DEXTERITY,
        BASE_VITALITY,
        0,
        0,
        BASE_LIFE,
        BASE_LIFE,
        BASE_MANA,
        BASE_MANA,
        BASE_STAMINA,
        BASE_STAMINA,
        99,
        LEVEL_99_EXPERIENCE,
        INVENTORY_GOLD,
        STASH_GOLD,
    ];
    let mut stats: Vec<CharStat> = values
        .iter()
        .enumerate()
        .map(|(i, &v)| CharStat {
            id: i as u16,
            param: Some(0),
            value: Some(v),
        })
        .collect();
    stats.push(CharStat {
        id: 511,
        ..Default::default()
    });
    CharStats { stats, trailing: Vec::new(), pad_bits: 0 }
}

fn compact_item(code: [u8; 4], mode: u32, body_loc: u32, x: u32, y: u32, page: u32) -> Item {
    Item {
        flags: F_IDENTIFIED | F_COMPACT | F_JUSTSAVED,
        format: 101,
        mode,
        ground: None,
        body_loc,
        x,
        y,
        page,
        code,
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: None,
    }
}

/// Sort modifier stats into canonical ascending `(id, param)` key order so saved
/// item bitstreams match the game server's `ModList` serialization order.
fn canonical_stats(mut stats: Vec<Stat>) -> Vec<Stat> {
    stats.sort_by_key(|s| (s.id, s.param));
    stats
}

fn equipped_armor(spec: ArmorSpec, body_loc: u32, seed: u32, stats: Vec<Stat>) -> ItemSpec {
    ItemSpec::plain(Item {
        flags: F_IDENTIFIED | F_JUSTSAVED,
        format: 101,
        mode: MODE_EQUIP,
        ground: None,
        body_loc,
        x: body_loc,
        y: 0,
        page: 0,
        code: spec.code,
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: Some(Extended {
            n_socketed: 0,
            seed,
            ilvl: 85,
            quality: Quality::Normal(NormalData::default()),
            gfx: None,
            auto_affix: None,
            runeword: None,
            defense: Some(spec.defense),
            max_dur: Some(spec.durability),
            cur_dur: Some(spec.durability),
            gold: None,
            quantity: None,
            sockets: None,
            set_mask: None,
            lists: vec![canonical_stats(stats)],
        }),
    })
}

fn equipped_weapon(spec: WeaponSpec, body_loc: u32, seed: u32, stats: Vec<Stat>) -> ItemSpec {
    let (max_dur, cur_dur) = match spec.durability {
        Some(d) => (Some(d), Some(d)),
        None => (Some(0), None),
    };
    ItemSpec::plain(Item {
        flags: F_IDENTIFIED | F_JUSTSAVED,
        format: 101,
        mode: MODE_EQUIP,
        ground: None,
        body_loc,
        x: body_loc,
        y: 0,
        page: 0,
        code: spec.code,
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: Some(Extended {
            n_socketed: 0,
            seed,
            ilvl: 85,
            quality: Quality::Normal(NormalData::default()),
            gfx: None,
            auto_affix: None,
            runeword: None,
            defense: None,
            max_dur,
            cur_dur,
            gold: None,
            quantity: spec.quantity,
            sockets: None,
            set_mask: None,
            lists: vec![canonical_stats(stats)],
        }),
    })
}

fn equipped_jewelry(code: [u8; 4], body_loc: u32, seed: u32, gfx: u32, stats: Vec<Stat>) -> ItemSpec {
    ItemSpec::plain(Item {
        flags: F_IDENTIFIED | F_JUSTSAVED,
        format: 101,
        mode: MODE_EQUIP,
        ground: None,
        body_loc,
        x: body_loc,
        y: 0,
        page: 0,
        code,
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: Some(Extended {
            n_socketed: 0,
            seed,
            ilvl: 85,
            quality: Quality::Normal(NormalData::default()),
            // Amulets (VarInvGfx=3) and rings (VarInvGfx=5) always serialize the 3-bit graphic variant.
            gfx: Some(gfx),
            auto_affix: None,
            runeword: None,
            defense: None,
            max_dur: None,
            cur_dur: None,
            gold: None,
            quantity: None,
            sockets: None,
            set_mask: None,
            lists: vec![canonical_stats(stats)],
        }),
    })
}

fn equipped_arrows(body_loc: u32, seed: u32) -> ItemSpec {
    ItemSpec::plain(Item {
        flags: F_IDENTIFIED | F_JUSTSAVED,
        format: 101,
        mode: MODE_EQUIP,
        ground: None,
        body_loc,
        x: body_loc,
        y: 0,
        page: 0,
        code: *b"aqv ",
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: Some(Extended {
            n_socketed: 0,
            seed,
            ilvl: 85,
            quality: Quality::Normal(NormalData::default()),
            gfx: None,
            auto_affix: None,
            runeword: None,
            defense: None,
            max_dur: None,
            cur_dur: None,
            gold: None,
            quantity: Some(350),
            sockets: None,
            set_mask: None,
            lists: vec![Vec::new()],
        }),
    })
}

fn mosaic_claw(body_loc: u32, seed: u32) -> ItemSpec {
    let runeword_stats = vec![
        Stat { id: 17, param: 0, value: 225 },
        Stat { id: 18, param: 0, value: 225 },
        Stat { id: 93, param: 0, value: 20 },
        Stat { id: 188, param: 50, value: 2 },
        Stat { id: 200, param: 0, value: 50 },
        Stat { id: 329, param: 0, value: 12 },
        Stat { id: 330, param: 0, value: 12 },
        Stat { id: 331, param: 0, value: 12 },
    ];
    let item = Item {
        flags: F_IDENTIFIED | F_SOCKETED | F_RUNEWORD | F_JUSTSAVED,
        format: 101,
        mode: MODE_EQUIP,
        ground: None,
        body_loc,
        x: body_loc,
        y: 0,
        page: 0,
        code: *b"9tw ",
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: Some(Extended {
            n_socketed: 3,
            seed,
            ilvl: 85,
            quality: Quality::Normal(NormalData::default()),
            gfx: None,
            auto_affix: None,
            runeword: Some(MOSAIC_RUNEWORD_ID),
            defense: None,
            max_dur: Some(69),
            cur_dur: Some(69),
            gold: None,
            quantity: None,
            sockets: Some(3),
            set_mask: None,
            lists: vec![Vec::new(), canonical_stats(runeword_stats)],
        }),
    };
    let socketed = MOSAIC_RUNES
        .iter()
        .enumerate()
        .map(|(slot, &code)| compact_item(code, MODE_SOCKETED, 0, slot as u32, 0, 0))
        .collect();
    ItemSpec { item, socketed }
}

fn tome_item(code: [u8; 4], x: u32, y: u32, seed: u32) -> ItemSpec {
    let scroll = if code == *b"ibk " { 1 } else { 0 };
    ItemSpec::plain(Item {
        flags: F_IDENTIFIED | F_JUSTSAVED,
        format: 101,
        mode: MODE_STORED,
        ground: None,
        body_loc: 0,
        x,
        y,
        page: 1,
        code,
        ear: None,
        gold: None,
        quest_diff: None,
        name: None,
        realm: None,
        socketed: Vec::new(),
        ext: Some(Extended {
            n_socketed: 0,
            seed,
            ilvl: 1,
            quality: Quality::Normal(NormalData { scroll: Some(scroll), ..Default::default() }),
            gfx: None,
            auto_affix: None,
            runeword: None,
            defense: None,
            max_dur: None,
            cur_dur: None,
            gold: None,
            quantity: Some(20),
            sockets: None,
            set_mask: None,
            lists: vec![Vec::new()],
        }),
    })
}

fn build_arm_slot(slot: ArmSlot, body_loc: u32, seed: u32, hero: &HeroSpec) -> ItemSpec {
    match slot {
        ArmSlot::Weapon(weapon) => {
            let stats = if hero.caster {
                vec![
                    Stat { id: 9, param: 0, value: 150 },  // +150 Max Mana
                    Stat { id: 105, param: 0, value: 40 }, // 40% FCR
                    Stat { id: 127, param: 0, value: 2 },  // +2 All Skills
                ]
            } else {
                vec![
                    Stat { id: 17, param: 0, value: 250 }, // 250% Enhanced Damage
                    Stat { id: 18, param: 0, value: 250 },
                    Stat { id: 60, param: 0, value: 10 },  // 10% Life Leech
                    Stat { id: 62, param: 0, value: 10 },  // 10% Mana Leech
                    Stat { id: 93, param: 0, value: 40 },  // 40% IAS
                    Stat { id: 127, param: 0, value: 2 },  // +2 All Skills
                ]
            };
            equipped_weapon(weapon, body_loc, seed, stats)
        }
        ArmSlot::Armor(armor) => {
            let stats = vec![
                Stat { id: 39, param: 0, value: 35 },  // +35% All Res
                Stat { id: 41, param: 0, value: 35 },
                Stat { id: 43, param: 0, value: 35 },
                Stat { id: 45, param: 0, value: 35 },
                Stat { id: 99, param: 0, value: 30 },  // 30% FHR
                Stat { id: 105, param: 0, value: 35 }, // 35% FCR
                Stat { id: 127, param: 0, value: 2 },  // +2 All Skills
            ];
            equipped_armor(armor, body_loc, seed, stats)
        }
        ArmSlot::Arrows => equipped_arrows(body_loc, seed),
        ArmSlot::MosaicClaw => mosaic_claw(body_loc, seed),
    }
}

fn build_hero_items(hero: &HeroSpec, seed_base: u32) -> Vec<ItemSpec> {
    let mut seed = seed_base;
    let mut next_seed = || {
        seed = seed.wrapping_add(0x0101_0101);
        seed
    };

    let mut items = Vec::with_capacity(38);

    // Head
    items.push(equipped_armor(
        hero.head,
        LOC_HEAD,
        next_seed(),
        vec![
            Stat { id: 7, param: 0, value: 150 },  // +150 Max Life
            Stat { id: 9, param: 0, value: 150 },  // +150 Max Mana
            Stat { id: 36, param: 0, value: 10 },  // 10% Damage Reduced
            Stat { id: 127, param: 0, value: 2 },  // +2 All Skills
        ],
    ));

    // Amulet
    items.push(equipped_jewelry(
        *b"amu ",
        LOC_NECK,
        next_seed(),
        0,
        vec![
            Stat { id: 39, param: 0, value: 30 },                       // +30% All Res
            Stat { id: 41, param: 0, value: 30 },
            Stat { id: 43, param: 0, value: 30 },
            Stat { id: 45, param: 0, value: 30 },
            Stat { id: 83, param: u32::from(hero.class_id), value: 2 }, // +2 Class Skills
            Stat { id: 93, param: 0, value: 20 },                       // 20% IAS
            Stat { id: 105, param: 0, value: 20 },                      // 20% FCR
        ],
    ));

    // Torso
    items.push(equipped_armor(
        hero.torso,
        LOC_TORSO,
        next_seed(),
        vec![
            Stat { id: 7, param: 0, value: 400 },  // +400 Max Life
            Stat { id: 36, param: 0, value: 30 },  // 30% Damage Reduced
            Stat { id: 39, param: 0, value: 75 },  // +75% Fire Res
            Stat { id: 41, param: 0, value: 75 },  // +75% Lightning Res
            Stat { id: 43, param: 0, value: 75 },  // +75% Cold Res
            Stat { id: 45, param: 0, value: 75 },  // +75% Poison Res
            Stat { id: 60, param: 0, value: 15 },  // 15% Life Leech
            Stat { id: 127, param: 0, value: 2 },  // +2 All Skills
        ],
    ));

    // Primary weapon & offhand
    items.push(build_arm_slot(hero.rarm, LOC_RARM, next_seed(), hero));
    if let Some(larm) = hero.larm {
        items.push(build_arm_slot(larm, LOC_LARM, next_seed(), hero));
    }

    // Rings
    items.push(equipped_jewelry(
        *b"rin ",
        LOC_RRING,
        next_seed(),
        0,
        vec![
            Stat { id: 9, param: 0, value: 100 },  // +100 Max Mana
            Stat { id: 105, param: 0, value: 10 }, // 10% FCR
            Stat { id: 127, param: 0, value: 1 },  // +1 All Skills
        ],
    ));
    items.push(equipped_jewelry(
        *b"rin ",
        LOC_LRING,
        next_seed(),
        1,
        vec![
            Stat { id: 7, param: 0, value: 100 },  // +100 Max Life
            Stat { id: 105, param: 0, value: 10 }, // 10% FCR
            Stat { id: 127, param: 0, value: 1 },  // +1 All Skills
        ],
    ));

    // Belt
    items.push(equipped_armor(
        hero.belt,
        LOC_BELT,
        next_seed(),
        vec![
            Stat { id: 99, param: 0, value: 24 },  // 24% FHR
            Stat { id: 105, param: 0, value: 20 }, // 20% FCR
            Stat { id: 127, param: 0, value: 1 },  // +1 All Skills
        ],
    ));

    // Boots
    items.push(equipped_armor(
        MYRMIDON_GREAVES,
        LOC_FEET,
        next_seed(),
        vec![
            Stat { id: 96, param: 0, value: 30 }, // 30% Faster Run/Walk
            Stat { id: 99, param: 0, value: 30 }, // 30% Faster Hit Recovery
        ],
    ));

    // Gloves
    items.push(equipped_armor(
        VAMPIREBONE_GLOVES,
        LOC_GLOVES,
        next_seed(),
        vec![
            Stat { id: 60, param: 0, value: 10 },  // 10% Life Leech
            Stat { id: 93, param: 0, value: 20 },  // 20% IAS
            Stat { id: 105, param: 0, value: 20 }, // 20% FCR
        ],
    ));

    // Secondary weapon switch
    items.push(build_arm_slot(hero.rarm2, LOC_RARM2, next_seed(), hero));
    if let Some(larm2) = hero.larm2 {
        items.push(build_arm_slot(larm2, LOC_LARM2, next_seed(), hero));
    }

    // Inventory: TP tome (0,0), ID tome (1,0), Horadric Cube (2,0)
    items.push(tome_item(*b"tbk ", 0, 0, next_seed()));
    items.push(tome_item(*b"ibk ", 1, 0, next_seed()));
    items.push(ItemSpec::plain(compact_item(*b"box ", MODE_STORED, 0, 2, 0, 1)));

    // Full 16-slot belt: Super Healing, Super Mana, Full Rejuv, Full Rejuv x 4 rows
    let belt_codes: [[u8; 4]; 4] = [*b"hp5 ", *b"mp5 ", *b"rvl ", *b"rvl "];
    for slot in 0..16u32 {
        let code = belt_codes[(slot % 4) as usize];
        items.push(ItemSpec::plain(compact_item(code, MODE_BELT, 0, slot, 0, 0)));
    }

    // Stash: 8 extra Full Rejuvenation potions in top-left 4x2 grid (fits both 6x8 classic and 10x10 D2R stash)
    for row in 0..2u32 {
        for col in 0..4u32 {
            items.push(ItemSpec::plain(compact_item(*b"rvl ", MODE_STORED, 0, col, row, 5)));
        }
    }

    items
}

/// Build one classic 1.14d v96 expansion character save.
pub fn build_classic_save(class_id: u8) -> Result<GeneratedSave, String> {
    let hero = CLASSIC_ROSTER
        .iter()
        .find(|h| h.class_id == class_id)
        .ok_or_else(|| format!("unknown classic class {class_id}"))?;
    let tables = ClassicTables;
    let seed_base = 0x1140_0000u32 + u32::from(hero.class_id) * 0x0010_0000;
    let player_items: Vec<SavedItem> = build_hero_items(hero, seed_base)
        .into_iter()
        .map(ItemSpec::into_classic)
        .collect();

    let character = Character {
        header: Header {
            name: hero.name.as_bytes().to_vec(),
            weapon_switch: 0,
            status: 0, // expansion flag is set via `expansion: true`
            expansion: true,
            progression: 15,
            unk_26: 0,
            class: hero.class_id,
            stats: 16,
            skills: 30,
            level: 99,
            create_time: FIXED_TIMESTAMP,
            last_time: FIXED_TIMESTAMP,
            play_time: 0,
            skill_keys: vec![ClassicSkillKey { skill: u16::MAX, key: 0 }; 16],
            selected_skills: hero
                .selected_skills
                .into_iter()
                .map(|skill| ClassicSkillSelection { skill, item_index: 0 })
                .collect(),
            component: vec![0xff; 16],
            comp_color: vec![0xff; 16],
            town: vec![0x00, 0x00, 0x80],
            map_seed: 0x0011_4000 + u32::from(hero.class_id),
            merc: Mercenary::default(),
        },
        quests: ClassicQuests {
            version: 6,
            size: 298,
            records: vec![ClassicQuestRecord { words: completed_quest_words() }; 3],
        },
        waypoints: ClassicWaypoints {
            unk_02: 1,
            size: 80,
            records: vec![
                ClassicWaypointRecord {
                    history: unlocked_waypoints_history(),
                    unk_18: 0,
                    unk_1c: 0,
                };
                3
            ],
        },
        intro: ClassicPlayerIntro {
            size: 52,
            quest_intro: vec![vec![0; 8]; 3],
            npc_intro: vec![vec![0; 8]; 3],
        },
        stats: character_stats(),
        skills: vec![20u8; 30],
        items: Items {
            player: player_items,
            corpses: Vec::new(),
            mercenary: Some(None),
            golem: Some(Golem { present: 0, item: None }),
        },
        trailing: Vec::new(),
        classic: ClassicData::default(),
        d2r: None,
    };

    let bytes = character::write(&character, SaveFormat::Classic, &tables).map_err(|e| format!("{}: {e}", hero.name))?;
    // Verify exact round-trip before returning.
    let parsed = character::read(&bytes, &tables).map_err(|e| format!("{} readback: {e}", hero.name))?;
    let reencoded = character::write(&parsed, SaveFormat::Classic, &tables)
        .map_err(|e| format!("{} re-encode: {e}", hero.name))?;
    if reencoded != bytes {
        return Err(format!("{}: classic v96 save did not round-trip identically", hero.name));
    }

    Ok(GeneratedSave {
        folder: CLASSIC_DIR,
        filename: format!("{}.d2s", hero.name),
        name: hero.name,
        class_id: hero.class_id,
        version: 96,
        bytes,
    })
}

/// Build one D2R 3.4 v105 native character save.
pub fn build_d2r_save(class_id: u8) -> Result<GeneratedSave, String> {
    let hero = D2R_ROSTER
        .iter()
        .find(|h| h.class_id == class_id)
        .ok_or_else(|| format!("unknown D2R class {class_id}"))?;
    let tables = D2rTables;
    let created = FIXED_TIMESTAMP + 0x1000 + u32::from(hero.class_id);
    let seed_base = 0x3400_0000u32 + u32::from(hero.class_id) * 0x0010_0000;

    let mut save = D2rSave::default();
    let h = &mut save.head.header;
    h.version = D2R_SAVE_VERSION;
    h.class = hero.class_id;
    h.level = 99;
    h.progression = 15;
    h.stats = 16;
    h.skills = 30;
    h.create_time = created;
    h.last_time = created;
    h.skill_keys = vec![D2rSkillKey { skill: u16::MAX, key: 0 }; 16];
    h.selected_skills = hero
        .selected_skills
        .into_iter()
        .map(|skill| D2rSkillSelection { skill, item_index: 0 })
        .collect();
    h.component = vec![0xff; 16];
    h.comp_color = vec![0xff; 16];
    h.town = vec![0x00, 0x00, 0x80];
    h.map_seed = 0x0034_0000 + u32::from(hero.class_id);
    h.preview_name = vec![0; 96];
    h.preview_name[..hero.name.len()].copy_from_slice(hero.name.as_bytes());
    h.preview_items.resize(4, Default::default());
    h.ladder = HeaderLadder::LadderV104(LadderV104 {
        game_version: game_version::WARLOCK,
        save_times: vec![0; 6],
        experiences: vec![0; 6],
        ..Default::default()
    });
    save.head.quests.version = 6;
    save.head.quests.size = 298;
    save.head.quests.records = vec![D2rQuestRecord { words: completed_quest_words() }; 3];
    save.head.waypoints.unk_02 = 1;
    save.head.waypoints.size = 80;
    save.head.waypoints.records = vec![
        D2rWaypointRecord {
            history: unlocked_waypoints_history(),
            ..Default::default()
        };
        3
    ];
    save.head.intro.size = 52;
    save.head.intro.quest_intro = vec![vec![0; 8]; 3];
    save.head.intro.npc_intro = vec![vec![0; 8]; 3];
    save.stats = character_stats();
    save.skills.ranks = vec![20u8; 30];

    for spec in build_hero_items(hero, seed_base) {
        save.items.player.items.push(spec.into_d2r(&tables).map_err(|e| format!("{}: {e}", hero.name))?);
    }
    save.items.player.count = save.items.player.items.len() as u16;
    save.items.tail.get_or_insert_default().demon = Some(DemonSection {
        section_version: 1,
        ..Default::default()
    });

    let bytes = save.encode_native(&tables).map_err(|e| format!("{}: {e}", hero.name))?;
    let parsed = D2rSave::parse_native(&bytes, &tables).map_err(|e| format!("{} readback: {e}", hero.name))?;
    let reencoded = parsed.encode_native(&tables).map_err(|e| format!("{} re-encode: {e}", hero.name))?;
    if reencoded != bytes {
        return Err(format!("{}: D2R v105 save did not round-trip identically", hero.name));
    }

    Ok(GeneratedSave {
        folder: D2R_DIR,
        filename: format!("{}.d2s", hero.name),
        name: hero.name,
        class_id: hero.class_id,
        version: D2R_SAVE_VERSION,
        bytes,
    })
}

/// Generate all 7 classic 1.14d v96 saves.
pub fn generate_classic_roster() -> Result<Vec<GeneratedSave>, String> {
    CLASSIC_ROSTER.iter().map(|h| build_classic_save(h.class_id)).collect()
}

/// Generate all 8 D2R 3.4 v105 saves.
pub fn generate_d2r_roster() -> Result<Vec<GeneratedSave>, String> {
    D2R_ROSTER.iter().map(|h| build_d2r_save(h.class_id)).collect()
}

/// Generate all 15 saves (7 classic v96 + 8 D2R v105).
pub fn generate_all() -> Result<Vec<GeneratedSave>, String> {
    let mut out = generate_classic_roster()?;
    out.extend(generate_d2r_roster()?);
    Ok(out)
}

/// Write a set of generated saves into `<root>/<folder>/<filename>`.
pub fn write_saves(root: &Path, saves: &[GeneratedSave]) -> Result<(), String> {
    for save in saves {
        let dir = root.join(save.folder);
        fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(&save.filename);
        fs::write(&path, &save.bytes).map_err(|e| format!("{}: {e}", path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_save::save_header::{MAGIC, checksum};

    #[test]
    fn classic_roster_roundtrips_and_meets_requirements() {
        let saves = generate_classic_roster().expect("generate classic roster");
        assert_eq!(saves.len(), 7);
        let second = generate_classic_roster().expect("deterministic classic roster");
        assert_eq!(saves, second, "classic roster must be byte-for-byte deterministic");

        let expected_names = [
            "TestAmazon",
            "TestSorc",
            "TestNecro",
            "TestPaladin",
            "TestBarb",
            "TestDruid",
            "TestAssassin",
        ];
        for (idx, save) in saves.iter().enumerate() {
            assert_eq!(save.folder, CLASSIC_DIR);
            assert_eq!(save.name, expected_names[idx]);
            assert_eq!(save.class_id, idx as u8);
            assert_eq!(save.version, 96);
            assert!(
                (765..0x2000).contains(&save.bytes.len()),
                "{} size {} outside 765..8192",
                save.name,
                save.bytes.len()
            );
            assert_eq!(&save.bytes[0..4], &MAGIC);
            assert_eq!(u32::from_le_bytes(save.bytes[4..8].try_into().unwrap()), 96);
            assert_eq!(u32::from_le_bytes(save.bytes[8..12].try_into().unwrap()) as usize, save.bytes.len());
            assert_eq!(u32::from_le_bytes(save.bytes[12..16].try_into().unwrap()), checksum(&save.bytes));
            assert_eq!(save.bytes[36], 0x20);
            assert_eq!(save.bytes[37], 15);
            assert_eq!(save.bytes[40], idx as u8);
            assert_eq!(save.bytes[43], 99);

            let parsed = character::read(&save.bytes, &ClassicTables).expect("parse classic save");
            assert_eq!(parsed.skills, vec![20u8; 30]);
            let belt_count = parsed.items.player.iter().filter(|i| i.item.mode == MODE_BELT).count();
            assert_eq!(belt_count, 16, "{} must have a full 16-slot belt", save.name);
            assert!(parsed.items.player.iter().any(|i| i.item.code == *b"box "));
            assert!(parsed.items.player.iter().any(|i| i.item.code == *b"tbk "));
            assert!(parsed.items.player.iter().any(|i| i.item.code == *b"ibk "));
            assert_canonical_item_encoding(save.name, &parsed.items.player);
        }
    }

    fn assert_canonical_item_encoding(hero_name: &str, items: &[SavedItem]) {
        for saved in items {
            let Some(ext) = &saved.item.ext else {
                continue;
            };
            match &saved.item.code {
                b"amu " => assert!(
                    ext.gfx.is_some_and(|g| g < 3),
                    "{hero_name} amulet must carry a VarInvGfx variant in 0..3, got {:?}",
                    ext.gfx
                ),
                b"rin " => assert!(
                    ext.gfx.is_some_and(|g| g < 5),
                    "{hero_name} ring must carry a VarInvGfx variant in 0..5, got {:?}",
                    ext.gfx
                ),
                other => assert_eq!(
                    ext.gfx,
                    None,
                    "{hero_name} item {:?} must not carry a graphic variant",
                    String::from_utf8_lossy(other)
                ),
            }
            for list in &ext.lists {
                for stat in list {
                    assert_ne!(stat.value, 0, "{hero_name} item {:?} has zero stat {}", saved.item.code_str(), stat.id);
                }
                for pair in list.windows(2) {
                    assert!(
                        (pair[0].id, pair[0].param) < (pair[1].id, pair[1].param),
                        "{hero_name} item {:?} stats out of canonical key order: ({}, {}) before ({}, {})",
                        saved.item.code_str(),
                        pair[0].id,
                        pair[0].param,
                        pair[1].id,
                        pair[1].param,
                    );
                }
            }
            assert_canonical_item_encoding(hero_name, &saved.socketed);
        }
    }

    #[test]
    fn d2r_roster_roundtrips_and_includes_mosaic_and_warlock() {
        let saves = generate_d2r_roster().expect("generate d2r roster");
        assert_eq!(saves.len(), 8);
        let second = generate_d2r_roster().expect("deterministic d2r roster");
        assert_eq!(saves, second, "d2r roster must be byte-for-byte deterministic");

        let expected_names = [
            "TestAmazon",
            "TestSorc",
            "TestNecro",
            "TestPaladin",
            "TestBarb",
            "TestDruid",
            "MosaicSin",
            "TestWarlock",
        ];
        for (idx, save) in saves.iter().enumerate() {
            assert_eq!(save.folder, D2R_DIR);
            assert_eq!(save.name, expected_names[idx]);
            assert_eq!(save.class_id, idx as u8);
            assert_eq!(save.version, D2R_SAVE_VERSION);
            assert!(
                (765..1_048_576).contains(&save.bytes.len()),
                "{} size {} unexpected",
                save.name,
                save.bytes.len()
            );
            assert_eq!(&save.bytes[0..4], &MAGIC);
            assert_eq!(u32::from_le_bytes(save.bytes[4..8].try_into().unwrap()), D2R_SAVE_VERSION);
            assert_eq!(u32::from_le_bytes(save.bytes[8..12].try_into().unwrap()) as usize, save.bytes.len());
            assert_eq!(u32::from_le_bytes(save.bytes[12..16].try_into().unwrap()), checksum(&save.bytes));

            let parsed = D2rSave::parse_native(&save.bytes, &D2rTables).expect("parse d2r save");
            assert_eq!(parsed.head.header.class, idx as u8);
            assert_eq!(parsed.head.header.level, 99);
            assert_eq!(parsed.head.header.progression, 15);
            assert_eq!(parsed.game_version(), game_version::WARLOCK);
            assert_eq!(parsed.skills.ranks, vec![20u8; 30]);
            for q in &parsed.head.quests.records {
                assert_eq!(q.words[40] & 0x0001, 1, "{} must have Baal quest complete", save.name);
            }
            for wp in &parsed.head.waypoints.records {
                assert_eq!(&wp.history[..4], &[0x0102, 0xFFFF, 0xFFFF, 0x007F]);
            }
            for rec in &parsed.items.player.items {
                let (item, _) = d2_items::d2r_item_codec::item_from_d2r(&rec.item, &D2rTables)
                    .expect("decode d2r item");
                let saved = SavedItem {
                    item,
                    pad_bits: rec.item.pad_bits,
                    d2r: D2rItemData::default(),
                    socketed: rec
                        .socketed
                        .iter()
                        .map(|child| {
                            let (child_item, _) = d2_items::d2r_item_codec::item_from_d2r(&child.item, &D2rTables)
                                .expect("decode d2r socketed item");
                            SavedItem {
                                item: child_item,
                                pad_bits: child.item.pad_bits,
                                d2r: D2rItemData::default(),
                                socketed: Vec::new(),
                            }
                        })
                        .collect(),
                };
                assert_canonical_item_encoding(save.name, std::slice::from_ref(&saved));
            }
        }

        // Verify MosaicSin carries dual socketed Mosaic Greater Talons (Mal+Gul+Amn).
        let mosaic = D2rSave::parse_native(&saves[6].bytes, &D2rTables).unwrap();
        let mosaic_claws: Vec<_> = mosaic
            .items
            .player
            .items
            .iter()
            .filter(|rec| rec.socketed.len() == 3)
            .collect();
        assert_eq!(mosaic_claws.len(), 2, "MosaicSin must have dual socketed Mosaic claws");

        // Verify TestWarlock carries class 7 and empty valid demon section.
        let warlock = D2rSave::parse_native(&saves[7].bytes, &D2rTables).unwrap();
        assert_eq!(warlock.head.header.class, WARLOCK);
        assert!(warlock.items.tail.as_ref().and_then(|t| t.demon.as_ref()).is_some());
    }

    #[test]
    #[ignore = "writes generated saves to D2R_TEST_SAVES_OUT for local server verification"]
    fn dump_generated_roster_to_env_dir() {
        let out_dir = std::env::var_os("D2R_TEST_SAVES_OUT")
            .expect("set D2R_TEST_SAVES_OUT to the destination directory");
        let saves = generate_all().expect("generate all saves");
        write_saves(Path::new(&out_dir), &saves).expect("write generated saves");
    }
}
