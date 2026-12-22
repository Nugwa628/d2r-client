//! Programmatic native v105 `.d2s` fixture builder for installed-table verification.
//!
//! Round-trips generated saves through `D2rSave::encode_native` and `D2rSave::parse_native`
//! against installed tables. When `D2R_NATIVE_FIXTURE_OUT` is set to a directory path,
//! writes `MosaicSin.d2s` and `SummitHero.d2s` into that directory for harness runs.
#![cfg(test)]

use std::fs;
use std::path::PathBuf;

use d2_gs::d2r;
use d2_items::d2r_item_codec::{D2rItemData, d2r_from_item};
use d2_items::item_codec::{
    Extended, F_COMPACT, F_IDENTIFIED, F_JUSTSAVED, F_RUNEWORD, F_SOCKETED, Item, MODE_BELT, MODE_EQUIP,
    MODE_SOCKETED, MODE_STORED, NormalData, Quality, Stat,
};
use d2_save::d2r::{D2rSave, game_version};
use d2_save::layout::{
    char_stats::CharStat,
    d2r_head::{HeaderLadder, LadderV104, QuestRecord, SkillKey, SkillSelection, WaypointRecord},
    d2r_item_lists::{DemonSection, Record},
};
use d2_tables::TxtSaveTables;

const ASSASSIN: u8 = 6;
const SORCERESS: u8 = 1;
const MOSAIC_RUNES: [[u8; 4]; 3] = [*b"r23 ", *b"r25 ", *b"r11 "];
const MOSAIC_RUNEWORD_ID: u32 = 2717;

fn base_save(name: &str, class: u8, level: u8, created: u32, selected: [u16; 4]) -> D2rSave {
    let mut save = D2rSave::default();
    let h = &mut save.head.header;
    h.version = d2r::SAVE_VERSION;
    h.class = class;
    h.level = level;
    h.progression = 15;
    h.stats = 16;
    h.skills = 30;
    h.create_time = created;
    h.last_time = created;
    h.skill_keys = vec![SkillKey { skill: u16::MAX, key: 0 }; 16];
    h.selected_skills = selected
        .map(|skill| SkillSelection { skill, item_index: 0 })
        .to_vec();
    h.component = vec![0xff; 16];
    h.comp_color = vec![0xff; 16];
    h.town = vec![0x80, 0, 0];
    h.preview_name = vec![0; 96];
    h.preview_name[..name.len()].copy_from_slice(name.as_bytes());
    h.preview_items.resize(4, Default::default());
    h.ladder = HeaderLadder::LadderV104(LadderV104 {
        game_version: game_version::WARLOCK,
        save_times: vec![0; 6],
        experiences: vec![0; 6],
        ..Default::default()
    });
    save.head.quests.version = 6;
    save.head.quests.size = 298;
    // Mark major act completion quests done across all difficulties so Hell and Act V are open.
    let mut words = vec![0u16; 48];
    for idx in [0usize, 6, 7, 14, 15, 22, 23, 26, 28, 39, 40] {
        words[idx] = 0x0001;
    }
    save.head.quests.records = vec![QuestRecord { words }; 3];
    save.head.waypoints.unk_02 = 1;
    save.head.waypoints.size = 80;
    save.head.waypoints.records = vec![
        WaypointRecord {
            history: vec![0x102, 0xFFFF, 0xFFFF, 0x007F, 0, 0, 0, 0],
            ..Default::default()
        };
        3
    ];
    save.head.intro.size = 52;
    save.head.intro.quest_intro = vec![vec![0; 8]; 3];
    save.head.intro.npc_intro = vec![vec![0; 8]; 3];
    save.items.tail.get_or_insert_default().demon = Some(DemonSection {
        section_version: 1,
        ..Default::default()
    });
    save
}

fn fill_stats(save: &mut D2rSave, values: [u64; 16]) {
    save.stats.stats = values
        .iter()
        .enumerate()
        .map(|(i, &v)| CharStat {
            id: i as u16,
            param: Some(0),
            value: Some(v),
        })
        .collect();
    save.stats.stats.push(CharStat {
        id: 511,
        ..Default::default()
    });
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

fn tome_record(code: [u8; 4], x: u32, y: u32, seed: u32, tables: &TxtSaveTables) -> Record {
    let scroll = if code == *b"ibk " { 1 } else { 0 };
    let model = Item {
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
    };
    let item = d2r_from_item(&model, &D2rItemData::default(), 0, d2r::SAVE_VERSION, tables).unwrap();
    Record {
        item,
        socketed: Vec::new(),
    }
}

fn mosaic_claw_record(body_loc: u32, seed: u32, tables: &TxtSaveTables) -> Record {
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
    let model = Item {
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
            lists: vec![Vec::new(), runeword_stats],
        }),
    };
    let item = d2r_from_item(&model, &D2rItemData::default(), 0, d2r::SAVE_VERSION, tables).unwrap();
    let socketed = MOSAIC_RUNES
        .iter()
        .enumerate()
        .map(|(slot, &code)| {
            let rune = compact_item(code, MODE_SOCKETED, 0, slot as u32, 0, 0);
            let item = d2r_from_item(&rune, &D2rItemData::default(), 0, d2r::SAVE_VERSION, tables).unwrap();
            Record { item, socketed: Vec::new() }
        })
        .collect();
    Record { item, socketed }
}

fn equipped_armor_record(
    code: [u8; 4],
    body_loc: u32,
    defense: i64,
    durability: i64,
    seed: u32,
    stats: Vec<Stat>,
    tables: &TxtSaveTables,
) -> Record {
    let model = Item {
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
            gfx: None,
            auto_affix: None,
            runeword: None,
            defense: Some(defense),
            max_dur: Some(durability),
            cur_dur: Some(durability),
            gold: None,
            quantity: None,
            sockets: None,
            set_mask: None,
            lists: vec![stats],
        }),
    };
    let item = d2r_from_item(&model, &D2rItemData::default(), 0, d2r::SAVE_VERSION, tables).unwrap();
    Record { item, socketed: Vec::new() }
}

fn build_mosaic_assassin(tables: &TxtSaveTables) -> Vec<u8> {
    let mut save = base_save("MosaicSin", ASSASSIN, 90, 0x6700_1001, [255, 280, 255, 280]);
    fill_stats(
        &mut save,
        [
            220,
            100,
            150,
            400,
            0,
            0,
            5000 << 8,
            5000 << 8,
            2000 << 8,
            2000 << 8,
            400 << 8,
            400 << 8,
            90,
            1_618_470_619,
            100_000,
            100_000,
        ],
    );
    let mut ranks = vec![0u8; 30];
    ranks[1] = 20;  // Claw Mastery (252)
    ranks[3] = 20;  // Tiger Strike (254)
    ranks[4] = 18;  // Dragon Talon (255, four kicks with dual Mosaic +4 MA)
    ranks[8] = 20;  // Fists of Fire (259)
    ranks[14] = 5;  // Cobra Strike (265)
    ranks[16] = 20; // Fade (267)
    ranks[18] = 20; // Claws of Thunder (269)
    ranks[19] = 10; // Dragon Tail (270)
    ranks[23] = 20; // Blades of Ice (274)
    ranks[24] = 5;  // Dragon Flight (275)
    ranks[29] = 20; // Phoenix Strike (280)
    save.skills.ranks = ranks;

    save.items.player.items.push(mosaic_claw_record(4, 0x1020_3040, tables));
    save.items.player.items.push(mosaic_claw_record(5, 0x2030_4050, tables));
    // Dusk Shroud (body_loc 3) + Myrmidon Greaves (body_loc 9) for real kick damage and Hell/NM survivability.
    save.items.player.items.push(equipped_armor_record(
        *b"uui ",
        3,
        460,
        20,
        0x2525_3535,
        vec![
            Stat { id: 7, param: 0, value: 400 },  // +400 Max Life
            Stat { id: 36, param: 0, value: 30 },  // 30% Damage Reduced
            Stat { id: 39, param: 0, value: 75 },  // +75% Fire Res
            Stat { id: 41, param: 0, value: 75 },  // +75% Lightning Res
            Stat { id: 43, param: 0, value: 75 },  // +75% Cold Res
            Stat { id: 45, param: 0, value: 75 },  // +75% Poison Res
            Stat { id: 60, param: 0, value: 15 },  // 15% Life Leech
        ],
        tables,
    ));
    save.items.player.items.push(equipped_armor_record(
        *b"uhb ",
        9,
        140,
        24,
        0x2626_3636,
        vec![
            Stat { id: 96, param: 0, value: 30 },  // 30% Faster Run/Walk
            Stat { id: 99, param: 0, value: 30 },  // 30% Faster Hit Recovery
        ],
        tables,
    ));
    save.items.player.items.push(tome_record(*b"tbk ", 0, 0, 0x3040_5060, tables));
    save.items.player.items.push(tome_record(*b"ibk ", 1, 0, 0x4050_6070, tables));
    for slot in 0..4u32 {
        let pot = compact_item(*b"hp5 ", MODE_BELT, 0, slot, 0, 0);
        let item = d2r_from_item(&pot, &D2rItemData::default(), 0, d2r::SAVE_VERSION, tables).unwrap();
        save.items.player.items.push(Record { item, socketed: Vec::new() });
    }
    save.items.player.count = save.items.player.items.len() as u16;

    let bytes = save.encode_native(tables).unwrap();
    let parsed = D2rSave::parse_native(&bytes, tables).unwrap();
    assert_eq!(parsed.encode_native(tables).unwrap(), bytes);
    assert_eq!(parsed.head.header.class, ASSASSIN);
    assert_eq!(parsed.head.header.level, 90);
    bytes
}

fn build_summit_hero(tables: &TxtSaveTables) -> Vec<u8> {
    let mut save = base_save("SummitHero", SORCERESS, 99, 0x6700_2002, [64, 54, 64, 54]);
    fill_stats(
        &mut save,
        [
            156,
            200,
            120,
            300,
            0,
            0,
            2500 << 8,
            2500 << 8,
            1500 << 8,
            1500 << 8,
            400 << 8,
            400 << 8,
            99,
            3_520_485_254,
            100_000,
            100_000,
        ],
    );
    let mut ranks = vec![0u8; 30];
    ranks[1] = 20;  // Warmth (37)
    ranks[4] = 20;  // Frozen Armor (40)
    ranks[6] = 10;  // Static Field (42)
    ranks[7] = 1;   // Telekinesis (43)
    ranks[18] = 20; // Teleport (54)
    ranks[22] = 20; // Energy Shield (58)
    ranks[28] = 20; // Frozen Orb (64)
    save.skills.ranks = ranks;

    save.items.player.items.push(tome_record(*b"tbk ", 0, 0, 0x5060_7080, tables));
    save.items.player.items.push(tome_record(*b"ibk ", 1, 0, 0x6070_8090, tables));
    for col in 2..6u32 {
        let scroll = compact_item(*b"isc ", MODE_STORED, 0, col, 0, 1);
        let item = d2r_from_item(&scroll, &D2rItemData::default(), 0, d2r::SAVE_VERSION, tables).unwrap();
        save.items.player.items.push(Record { item, socketed: Vec::new() });
    }
    for slot in 0..4u32 {
        let pot = compact_item(*b"hp5 ", MODE_BELT, 0, slot, 0, 0);
        let item = d2r_from_item(&pot, &D2rItemData::default(), 0, d2r::SAVE_VERSION, tables).unwrap();
        save.items.player.items.push(Record { item, socketed: Vec::new() });
    }
    save.items.player.count = save.items.player.items.len() as u16;

    let bytes = save.encode_native(tables).unwrap();
    let parsed = D2rSave::parse_native(&bytes, tables).unwrap();
    assert_eq!(parsed.encode_native(tables).unwrap(), bytes);
    assert_eq!(parsed.head.header.class, SORCERESS);
    assert_eq!(parsed.head.header.level, 99);
    bytes
}

#[test]
#[ignore = "requires installed native game tables (D2R_GAME_FILES)"]
fn installed_native_harness_fixtures_roundtrip() {
    d2r_assets::gamefiles::require();
    let tables = super::native_tables().expect("installed native save tables");
    let mosaic = build_mosaic_assassin(tables);
    let summit = build_summit_hero(tables);

    super::validate_with_tables(&mosaic, "MosaicSin", ASSASSIN, game_version::WARLOCK, tables).unwrap();
    super::validate_with_tables(&summit, "SummitHero", SORCERESS, game_version::WARLOCK, tables).unwrap();

    if let Some(dir) = std::env::var_os("D2R_NATIVE_FIXTURE_OUT").filter(|v| !v.is_empty()) {
        let out = PathBuf::from(dir);
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("MosaicSin.d2s"), &mosaic).unwrap();
        fs::write(out.join("SummitHero.d2s"), &summit).unwrap();
        eprintln!(
            "native fixtures written to {} (MosaicSin={} B, SummitHero={} B)",
            out.display(),
            mosaic.len(),
            summit.len()
        );
    }
}

#[test]
fn test_saves_offline_roster_roundtrips_without_game_files() {
    let classic = d2r_test_saves::generate_classic_roster().expect("generate 7 classic v96 saves");
    assert_eq!(classic.len(), 7);
    for save in &classic {
        assert_eq!(save.version, 96);
        assert!((765..0x2000).contains(&save.bytes.len()));
        let parsed = d2_save::character::read(&save.bytes, &d2r_test_saves::tables::ClassicTables)
            .expect("classic save readback");
        assert_eq!(parsed.header.level, 99);
        assert_eq!(parsed.skills, vec![20u8; 30]);
    }

    let d2r = d2r_test_saves::generate_d2r_roster().expect("generate 8 D2R v105 saves");
    assert_eq!(d2r.len(), 8);
    for save in &d2r {
        assert_eq!(save.version, d2r::SAVE_VERSION);
        let parsed = D2rSave::parse_native(&save.bytes, &d2r_test_saves::tables::D2rTables)
            .expect("d2r save readback");
        assert_eq!(parsed.head.header.level, 99);
        assert_eq!(parsed.skills.ranks, vec![20u8; 30]);
    }
}

#[test]
#[ignore = "requires installed native game tables (D2R_GAME_FILES)"]
fn installed_test_saves_roster_roundtrips_with_game_tables() {
    d2r_assets::gamefiles::require();
    let tables = super::native_tables().expect("installed native save tables");
    let d2r = d2r_test_saves::generate_d2r_roster().expect("generate 8 D2R v105 saves");
    assert_eq!(d2r.len(), 8);
    for save in &d2r {
        let parsed = D2rSave::parse_native(&save.bytes, tables)
            .unwrap_or_else(|e| panic!("{} failed parse_native with installed tables: {e}", save.name));
        let reencoded = parsed
            .encode_native(tables)
            .unwrap_or_else(|e| panic!("{} failed encode_native with installed tables: {e}", save.name));
        assert_eq!(reencoded, save.bytes, "{} round-trip mismatch with installed tables", save.name);
        super::validate_with_tables(&save.bytes, save.name, save.class_id, game_version::WARLOCK, tables)
            .unwrap_or_else(|e| panic!("{} failed validate_with_tables: {e}", save.name));
    }

    if let Some(dir) = std::env::var_os("D2R_TEST_SAVES_OUT").filter(|v| !v.is_empty()) {
        let out = PathBuf::from(dir);
        let all = d2r_test_saves::generate_all().expect("generate all 15 test saves");
        d2r_test_saves::write_saves(&out, &all).expect("write test saves");
        eprintln!("wrote {} test saves under {}", all.len(), out.display());
    }
}

#[test]
fn extended_profile_saves_validate_only_under_extended_tables() {
    use d2_save::d2r::EXTENDED_VERSION;
    use d2_tables::DataProfile;

    let vanilla = TxtSaveTables::default();
    let extended = TxtSaveTables::default().with_profile(DataProfile::D2r34Extended);
    let build = |version: u32, terminator: u16, tables: &TxtSaveTables| {
        let mut save = base_save("ExtHero", 7, 1, 1, [0; 4]);
        save.head.header.version = version;
        save.stats.stats = vec![CharStat { id: terminator, ..Default::default() }];
        save.skills.ranks = vec![0; 30];
        save.encode_native(tables).unwrap()
    };
    let wide = build(EXTENDED_VERSION, DataProfile::D2r34Extended.stat_id_terminator(), &extended);
    let retail = build(d2r::SAVE_VERSION, DataProfile::D2r34Vanilla.stat_id_terminator(), &vanilla);
    let check = |bytes: &[u8], tables| super::validate_with_tables(bytes, "ExtHero", 7, game_version::WARLOCK, tables);
    check(&wide, &extended).unwrap();
    check(&retail, &vanilla).unwrap();
    assert!(check(&wide, &vanilla).is_err(), "an extended save never joins under vanilla tables");
    assert!(check(&retail, &extended).is_err(), "a retail save never joins under extended tables");
    assert_eq!(crate::ruleset::save_version_for(DataProfile::D2r34Vanilla), d2r::SAVE_VERSION);
    assert_eq!(crate::ruleset::save_version_for(DataProfile::D2r34Extended), EXTENDED_VERSION);
}

/// Needs `D2R_GAME`, `D2R_GAME_FILES`, `D2R_EXT_MOD_DIR`, a served save `D2R_EXT_SAVE` (name `D2R_EXT_NAME`) and `D2R_VANILLA_SAVE`.
#[test]
#[ignore = "requires the installed game, an extended mod package and saves from the server"]
fn installed_extended_mod_tables_list_a_served_save_and_hide_a_retail_one() {
    use d2_tables::DataProfile;

    let package = PathBuf::from(std::env::var_os("D2R_EXT_MOD_DIR").expect("D2R_EXT_MOD_DIR"));
    let manifest = d2_mod::ModManifest::load_from_file(&package.join("mod.toml")).unwrap();
    let roots = d2_mod::resolve_asset_overlays([(package.as_path(), &manifest)]).unwrap();
    let files = d2r_assets::gamefiles::init_from_env().unwrap().expect("D2R_GAME_FILES");
    files.mount_overlays(&roots).unwrap();
    crate::native_profile::set_data_profile(DataProfile::D2r34Extended).unwrap();
    let served = fs::read(std::env::var_os("D2R_EXT_SAVE").expect("D2R_EXT_SAVE")).unwrap();
    let retail = fs::read(std::env::var_os("D2R_VANILLA_SAVE").expect("D2R_VANILLA_SAVE")).unwrap();
    let tables = super::native_tables().expect("the extended tables of the mod");
    assert_eq!(tables.profile(), DataProfile::D2r34Extended);
    let name = std::env::var("D2R_EXT_NAME").expect("D2R_EXT_NAME");
    super::validate_with_tables(&served, &name, 7, game_version::WARLOCK, tables).expect("the served save lists");
    assert_eq!(super::peek_native_edition(&served), Ok(game_version::WARLOCK));
    assert!(super::validate_with_tables(&retail, "TestWarlock", 7, game_version::WARLOCK, tables).is_err());
    assert!(super::peek_native_edition(&retail).is_err());
}

/// Needs `D2R_GAME=d2r`, `D2R_GAME_FILES`, `D2R_EXT_MOD_DIR`, and an edition-2 served save
/// `D2R_EXT_SAVE` (name `D2R_EXT_NAME`, optional `D2R_EXT_CLASS` defaulting to 2).
#[test]
#[ignore = "requires the installed game, an extended mod package and an edition-2 save from the server"]
fn installed_extended_mod_base_tables_validate_an_edition2_served_save() {
    use d2_tables::DataProfile;

    struct RotwReset;
    impl Drop for RotwReset {
        fn drop(&mut self) {
            crate::ruleset::override_rotw_for_thread(None);
        }
    }

    let package = PathBuf::from(std::env::var_os("D2R_EXT_MOD_DIR").expect("D2R_EXT_MOD_DIR"));
    let manifest = d2_mod::ModManifest::load_from_file(&package.join("mod.toml")).unwrap();
    let roots = d2_mod::resolve_asset_overlays([(package.as_path(), &manifest)]).unwrap();
    let files = d2r_assets::gamefiles::init_from_env().unwrap().expect("D2R_GAME_FILES");
    files.mount_overlays(&roots).unwrap();
    crate::native_profile::set_data_profile(DataProfile::D2r34Extended).unwrap();
    crate::ruleset::override_rotw_for_thread(Some(false));
    let _reset = RotwReset;

    let served = fs::read(std::env::var_os("D2R_EXT_SAVE").expect("D2R_EXT_SAVE")).unwrap();
    let name = std::env::var("D2R_EXT_NAME").expect("D2R_EXT_NAME");
    let class: u8 = std::env::var("D2R_EXT_CLASS").ok().and_then(|v| v.parse().ok()).unwrap_or(2);

    let tables = super::native_tables_for_edition(game_version::EXPANSION)
        .expect("extended base tables for edition 2");
    assert_eq!(tables.profile(), DataProfile::D2r34Extended);
    super::validate_with_tables(&served, &name, class, game_version::EXPANSION, tables)
        .expect("edition-2 served save validates against extended base tables");
    assert_eq!(super::peek_native_edition(&served), Ok(game_version::EXPANSION));
    assert!(
        !crate::ruleset::edition_available(game_version::WARLOCK),
        "edition 3 remains gated while RotW is unavailable"
    );

    let rotw_tables = super::native_tables_for_edition(game_version::WARLOCK)
        .expect("extended rotw tables for edition 3");
    assert_eq!(rotw_tables.profile(), DataProfile::D2r34Extended);
    let converted = super::convert_edition2_bytes_with(&served, tables, rotw_tables)
        .expect("extended edition-2 served save converts cleanly to edition 3");
    super::validate_with_tables(&converted, &name, class, game_version::WARLOCK, rotw_tables)
        .expect("converted extended save validates against edition-3 tables");
    assert_eq!(super::peek_native_edition(&converted), Ok(game_version::WARLOCK));
}
