//! Phase 1 vertical slice on the client: the exported extended package mounted over the retail files, headless.
//!
//! Needs `D2R_GAME_FILES` (the retail install) and `D2R_MOD_DIR` (the exported package). Each check prints one
//! `VSLICE PASS|FAIL <id>` line (run with `--nocapture`); `VSLICE DATA` lines carry the values the server slice must agree with.

use std::{
    collections::HashMap,
    env, fs,
    panic::{AssertUnwindSafe, catch_unwind},
    path::{Path, PathBuf},
};

use d2_gs::{
    d2gs::{WorldEvent, decode_world_for_profile},
    d2gs_send::set_attribute_for_profile,
    d2r::{ALL_CAPABILITIES, CAP_WIDE_STATS, Profile},
    unit_states::{SendWidth, StateMessage, StateStat, decode_state_message, decode_state_message_for_profile},
};
use d2_tables::{DataProfile, table::Table};
use d2r_assets::{gamefiles, item_catalog::overlay_string_files};
use d2r_client_core::{
    live_items::{INVENTORY_TXT, InventoryGrids, LiveItems},
    mods::{self, ModsStartupConfig},
    native_profile,
    play::open_game_files,
    server_stats::{ServerColumns, TableLimits},
    skill_requirements::{CostState, LiveCostState, SkillRequirementsTable},
    wire::{Facts, Wire},
    world::{ClientWorld, narrow_attribute},
};
use d2r_ui::inventory_layout::GridDims;

const BUILD: u32 = 95032;
const CLASSES: [&str; 5] = ["ama", "sor", "nec", "pal", "bar"];
const WIDE_STAT: u16 = 538;
const NEW_SKILLS: u16 = 5;
const LEVEL: i32 = 30;
const SKILL_POINTS: i32 = 12;
const PROBE: [(&str, &str); 3] = [("p1probe_shared", "from a"), ("p1probe_only_a", "A"), ("p1probe_shared", "from b")];

fn profile(data: DataProfile) -> Profile {
    Profile::for_data_profile(BUILD, ALL_CAPABILITIES, data)
}

fn package_dir() -> PathBuf {
    env::var_os("D2R_MOD_DIR").map(PathBuf::from).expect("set D2R_MOD_DIR to the exported package")
}

fn table(package: &Path, name: &str) -> Table {
    Table::parse(name, &fs::read(package.join("data/global/excel").join(name)).unwrap())
}

#[cfg(unix)]
fn link_dir(from: &Path, to: &Path) {
    std::os::unix::fs::symlink(from, to).unwrap();
}

#[cfg(windows)]
fn link_dir(from: &Path, to: &Path) {
    std::os::windows::fs::symlink_dir(from, to).unwrap();
}

/// A mods directory holding the package and a probe package whose string files conflict on one key; the caller
/// may pass one holding the package already (`D2R_VS_MODS_DIR`), as the Windows build cannot always link.
fn mods_root(package: &Path) -> (PathBuf, bool) {
    let given = env::var_os("D2R_VS_MODS_DIR").map(PathBuf::from);
    let base = env::var_os("D2R_CACHE_DIR").map(PathBuf::from).unwrap_or_else(env::temp_dir);
    let root = given.clone().unwrap_or_else(|| base.join(format!("p1-vs-client-{}", std::process::id())));
    let strings = root.join("string-probe/data/local/lng/strings/probe-ns");
    fs::create_dir_all(&strings).unwrap();
    if given.is_none() {
        link_dir(package, &root.join("package"));
    }
    fs::write(root.join("string-probe/mod.toml"), "id = \"string-probe\"\nname = \"String probe\"\nversion = \"0.1.0\"\n\n[[asset_overlays]]\ndir = \"data\"\nvirtual_prefix = \"data\"\npriority = 1\n").unwrap();
    for (file, rows) in [("a.json", &PROBE[..2]), ("b.json", &PROBE[2..])] {
        let rows: Vec<String> = rows.iter().map(|(key, text)| format!("{{\"Key\":\"{key}\",\"enUS\":\"{text}\"}}")).collect();
        fs::write(strings.join(file), format!("[{}]", rows.join(","))).unwrap();
    }
    (root, given.is_none())
}

/// The `skills.txt` row the server slice spends points on (same discovery as there), by its `skpoints` formula.
struct Skill {
    id: u16,
    reqlevel: i32,
}

fn formula_skill(package: &Path) -> Skill {
    let skills = table(package, "skills.txt");
    let shape = |formula: &str| {
        let rest = formula.strip_prefix("((ulvl")?;
        let rest = rest.strip_prefix('-').map_or(rest, |tail| &tail[tail.find(')').unwrap_or(0)..]);
        (rest == ")<((blvl-1-stat('skill_more'.accr))*6))?(stat('newskills'.accr)+1):1").then_some(())
    };
    let mut found: Vec<(bool, u16, i32)> = skills
        .records()
        .into_iter()
        .filter(|row| CLASSES.contains(&skills.get(row, "charclass")) && shape(skills.get(row, "skpoints")).is_some())
        .filter(|row| ["reqskill1", "reqskill2", "reqskill3", "reqstr", "reqdex", "reqint", "reqvit", "passivestate"].iter().all(|n| matches!(skills.get(row, n), "" | "0")))
        .filter(|row| skills.get(row, "InGame") == "1")
        .map(|row| (!(skills.get(row, "InTown") == "1" && skills.int(row, "mana") > 0), skills.int(row, "*Id") as u16, skills.int(row, "reqlevel") as i32))
        .collect();
    found.sort();
    let (_, id, reqlevel) = found[0];
    Skill { id, reqlevel }
}

struct Hero {
    ranks: HashMap<u16, i32>,
    points: i32,
}

impl CostState for Hero {
    fn character_level(&self) -> i32 {
        LEVEL
    }
    fn base_level(&self, skill: u16) -> i32 {
        self.ranks.get(&skill).copied().unwrap_or(0)
    }
    fn skill_level(&self, skill: u16) -> i32 {
        self.base_level(skill)
    }
    fn stat(&self, stat: u16) -> i32 {
        if stat == NEW_SKILLS { self.points } else { 0 }
    }
}

struct Report(Vec<(&'static str, Result<(), String>)>);

impl Report {
    fn check(&mut self, name: &'static str, run: impl FnOnce()) {
        let result = catch_unwind(AssertUnwindSafe(run)).map_err(|e| e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| (*s).to_owned())).unwrap_or_default());
        eprintln!("VSLICE {} {name} {}", if result.is_ok() { "PASS" } else { "FAIL" }, result.as_ref().err().map_or("", |e| e.lines().next().unwrap_or("")));
        self.0.push((name, result));
    }
}

#[test]
fn the_extended_package_loads_on_the_client_headless() {
    let package = package_dir();
    let files = open_game_files().expect("the retail game files");
    let (root, owned) = mods_root(&package);
    let mut report = Report(Vec::new());
    let loaded = mods::initialize(&ModsStartupConfig { dir: Some(root.clone()), disabled: false });
    eprintln!("VSLICE NOTE mods loaded: {loaded:?} {:?}", mods::diagnostics_snapshot());
    let read = |rel: &str| files.read(rel).map_err(|e| e.0);

    report.check("client-extended-profile-overlay-hash", || {
        loaded.as_ref().expect("the package mounts");
        assert_eq!(native_profile::data_profile(), DataProfile::D2r34Extended);
        let installed = native_profile::installed_profile().expect("every table passes the overlay integrity check");
        assert_eq!((installed.data_profile(), installed.capabilities), (DataProfile::D2r34Extended, ALL_CAPABILITIES | CAP_WIDE_STATS));
        assert!(native_profile::set_data_profile(DataProfile::D2r34Vanilla).unwrap_err().contains("already"));
        let isc = table(&package, "itemstatcost.txt").records().len();
        assert!(TableLimits::for_profile(DataProfile::D2r34Extended).stats.contains(&isc) && !TableLimits::for_profile(DataProfile::D2r34Vanilla).stats.contains(&isc), "{isc} stats");
        eprintln!("VSLICE DATA stats={isc}");
    });
    report.check("client-handshake-wide-stats-both-directions", || {
        let (extended, vanilla) = (profile(DataProfile::D2r34Extended), profile(DataProfile::D2r34Vanilla));
        assert!(extended.select(&vanilla.hello().unwrap()).is_err() && vanilla.select(&extended.hello().unwrap()).is_err());
        extended.accepted(&extended.answer(&extended.select(&extended.hello().unwrap()).unwrap()).unwrap().0).unwrap();
        native_profile::check_session(Some(extended), DataProfile::D2r34Extended).unwrap();
        assert!(native_profile::check_session(Some(vanilla), DataProfile::D2r34Extended).unwrap_err().contains("wide-stat"));
        assert!(native_profile::check_session(Some(extended), DataProfile::D2r34Vanilla).unwrap_err().contains("wide-stat"));
    });
    report.check("client-grids-10x6-backpack-10x8-cube", || {
        let grids = InventoryGrids::load(|rel| read(rel)).unwrap_or_else(|e| panic!("{INVENTORY_TXT}: {e}"));
        assert_eq!((grids.backpack, grids.cube), (GridDims::new(10, 6), GridDims::new(10, 8)));
        let mut items = LiveItems::with_server_columns(None, &ServerColumns::Installed);
        assert_eq!((items.bag_grid(), items.cube_grid()), (GridDims::BACKPACK, [3, 4]), "vanilla until the server grids arrive");
        items.set_grids(grids);
        let (bag, cube) = (items.bag_grid(), items.cube_grid());
        let inside = |dims: [u8; 2], (x, y): (u8, u8)| x < dims[0] && y < dims[1];
        assert!(inside(bag.cells(), (9, 5)) && inside(cube, (9, 7)) && inside(cube, (3, 4)));
        assert!(!inside(GridDims::BACKPACK.cells(), (9, 5)) && !inside([3, 4], (9, 7)), "both cells are out of bounds in vanilla");
        eprintln!("VSLICE DATA backpack={}x{} cube={}x{}", bag.cols, bag.rows, cube[0], cube[1]);
    });
    report.check("client-skpoints-formula-evaluation", || {
        let skill = formula_skill(&package);
        let skills = SkillRequirementsTable::load(|rel| read(rel)).unwrap();
        let mut hero = Hero { ranks: HashMap::new(), points: SKILL_POINTS };
        skills.requirements(skill.id, &hero).unwrap_or_else(|why| panic!("the real package formula must load: {why:?}"));
        let mut costs = Vec::new();
        for rank in 0..SKILL_POINTS {
            let cost = skills.requirements(skill.id, &hero).unwrap().points.expect("a formula cost") as i32;
            costs.push(cost);
            if skill.reqlevel + rank > LEVEL || cost > hero.points {
                break;
            }
            hero.points -= cost;
            hero.ranks.insert(skill.id, rank + 1);
        }
        let ranks = hero.ranks[&skill.id];
        assert!(ranks >= 2 && SKILL_POINTS - hero.points == ranks, "every accepted rank cost one point: {costs:?}");
        assert!(*costs.last().unwrap() > hero.points, "the formula prices the next rank above the points left: {costs:?}");
        eprintln!("VSLICE DATA skill={} ranks={ranks}", skill.id);
    });
    report.check("client-wide-stat-wire-decode", || {
        let extended = DataProfile::D2r34Extended;
        for value in [0x12, 0x1234, 0x0012_3456] {
            let frame = set_attribute_for_profile(extended, WIDE_STAT, value).unwrap();
            assert_eq!(frame[1..3], WIDE_STAT.to_le_bytes(), "two-byte little-endian stat id");
            let stream = [frame.as_slice(), &[0x04]].concat();
            assert_eq!(decode_world_for_profile(&stream, extended).unwrap(), Some((WorldEvent::WideAttribute { id: WIDE_STAT, raw: value }, frame.len())));
        }
        let unit = [0x20, 1, 0, 0, 0, 0x1A, 0x02, 0x63, 0, 0, 0];
        let stat = WorldEvent::WideUnitStat { unit_id: 1, stat: WIDE_STAT, value: 0x63 };
        assert_eq!(decode_world_for_profile(&[&unit[..], &[0x04]].concat(), extended).unwrap(), Some((stat, 11)));
        let set = StateMessage::Set { unit_type: 0, unit_id: 1, state: 5, stats: vec![StateStat { stat: WIDE_STAT, param: 0, value: 9 }] };
        let width = |_| Some(SendWidth { bits: 12, param_bits: 0, signed: false });
        let bytes = set.to_server_message_for_profile(extended, width).unwrap().encode();
        assert_eq!(decode_state_message_for_profile(&bytes, extended, width).unwrap(), (set, bytes.len()), "0xA8 carries the ten-bit id");
        assert!(set_attribute_for_profile(DataProfile::D2r34Vanilla, WIDE_STAT, 1).is_err());
    });
    report.check("client-wide-stat-live-dispatch-and-storage", || {
        let extended = DataProfile::D2r34Extended;
        let mut world = ClientWorld::new("Wide");
        world.player_id = Some(1);
        let mut wire = Wire::new();
        for (stat, value) in [(WIDE_STAT, 0x1234_5678), (12, 31), (WIDE_STAT, 70)] {
            let frame = set_attribute_for_profile(extended, stat, value).unwrap();
            let (event, used) = decode_world_for_profile(&frame, extended).unwrap().unwrap();
            assert_eq!(used, frame.len());
            let event = narrow_attribute(event);
            let expected = if stat > 255 { WorldEvent::WideAttribute { id: stat, raw: value } } else { WorldEvent::Attribute { id: stat as u8, raw: value } };
            assert_eq!(event, expected, "only a stat above 255 stays wide for the live dispatch");
            world.apply(&event);
            assert_eq!(world.hud.attributes.get(&stat), Some(&value), "stat {stat} is stored under its full id");
        }
        let live = LiveCostState { skills: &world.skills, attributes: &world.hud.attributes };
        assert_eq!((live.stat(WIDE_STAT), live.stat(12)), (70, 31), "the cost state reads the stored wide stat");
        let unit = [0x20, 7, 0, 0, 0, 0x1A, 0x02, 0x63, 0, 0, 0];
        let (event, _) = decode_world_for_profile(&unit, extended).unwrap().unwrap();
        wire.on_world(&event, &unit, &Facts { world: &world, now_ms: 1 });
        assert_eq!(wire.units.player_stats.get(&(7, WIDE_STAT)), Some(&0x63), "0x20 reaches the unit facts with its two-byte stat id");
    });
    report.check("client-extended-state-message-decode", || {
        let extended = DataProfile::D2r34Extended;
        let width = |_| Some(SendWidth { bits: 12, param_bits: 0, signed: false });
        let set = StateMessage::Set { unit_type: 0, unit_id: 1, state: 5, stats: vec![StateStat { stat: WIDE_STAT, param: 0, value: 9 }] };
        let all = StateMessage::All { unit_type: 0, unit_id: 1, states: vec![(5, Some(vec![StateStat { stat: WIDE_STAT, param: 0, value: 9 }]))] };
        for message in [set, all] {
            let bytes = message.to_server_message_for_profile(extended, width).unwrap().encode();
            assert_eq!(native_profile::decode_state_message(&bytes, width).unwrap(), (message.clone(), bytes.len()), "the live helper follows the data profile");
            assert_ne!(decode_state_message(&bytes, width).ok(), Some((message, bytes.len())), "the vanilla nine-bit reader misreads stat {WIDE_STAT}");
        }
    });
    report.check("client-namespaced-strings-engine-side", || {
        let active = gamefiles::active().expect("active game files");
        let listed = overlay_string_files(active);
        let mut expected: Vec<String> = Vec::new();
        for owner in [package.as_path(), &root.join("string-probe")] {
            let base = owner.join("data/local/lng/strings");
            for namespace in fs::read_dir(&base).unwrap().map(|e| e.unwrap().path()).filter(|p| p.is_dir()) {
                for file in fs::read_dir(&namespace).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_ascii_lowercase()).filter(|n| n.ends_with(".json")) {
                    expected.push(format!("data/local/lng/strings/{}/{file}", namespace.file_name().unwrap().to_string_lossy().to_ascii_lowercase()));
                }
            }
        }
        expected.sort();
        assert_eq!(listed, expected, "the engine lists the namespaced files in sorted path order");
        let first_hit = |key: &str| {
            listed.iter().rev().find_map(|path| {
                let rows: Vec<serde_json::Value> = serde_json::from_slice(&active.read(path).unwrap()).ok()?;
                rows.iter().find(|r| r["Key"] == key).map(|r| r["enUS"].as_str().unwrap().to_owned())
            })
        };
        assert_eq!(first_hit("p1probe_shared").as_deref(), Some(PROBE[2].1), "the later file wins, as on the server");
        assert_eq!(first_hit("p1probe_only_a").as_deref(), Some(PROBE[1].1));
    });
    let failed: Vec<_> = report.0.iter().filter_map(|(name, r)| r.as_ref().err().map(|e| format!("{name}: {e}"))).collect();
    if owned {
        let _ = fs::remove_dir_all(&root);
    }
    assert!(failed.is_empty(), "{} of {} checks failed: {failed:#?}", failed.len(), report.0.len());
}
