//! Integration tests for retail automap modes/opacity/fade/party/names settings,
//! generic Tier 2 Wasm automap host APIs, and the real compiled `mods/maphack/client.wasm`.

#![cfg(feature = "world")]

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use d2_mod::{
    HookFlow, HookRegistry, ModManager, ModManifest, Phase, PluginMetadata, SerializedHookOutcome,
    WasmLimits, WasmPlugin,
};
use d2r_client_core::monsters::MonsterRank;
use d2r_client_core::ui::automap::{map_key, next_size, Automap, MapKey, Rows};
use d2r_client_core::ui::automap_overlay_draw::{
    build_overlay_geometry, AutomapOverlayCommands, AutomapTransform, MarkerShape, OverlayArrow,
    OverlayCross, OverlayMarker, OverlayPolyline,
};
use d2r_client_core::ui::automap_wasm_bridge::{
    classify_monster_rarity, decode_find_path_request, decode_find_path_response,
    decode_overlay_response, decode_query_monsters_response, decode_query_objectives_response,
    decode_set_reveal_all_response, dispatch_overlay_report_with, dispatch_overlay_with,
    encode_find_path_request, encode_find_path_response, encode_set_reveal_all_request,
    extract_objectives, find_path_on_grid, register_host_services, AutomapExit, AutomapHostContext,
    AutomapMonster, AutomapOverlayPayload, AutomapQuestGoal, AutomapWaypoint, MonsterRarity,
    AUTOMAP_BIN_ABI_VERSION, HOOK_AUTOMAP_OVERLAY, SERVICE_FIND_PATH, SERVICE_QUERY_MONSTERS,
    SERVICE_QUERY_OBJECTIVES, SERVICE_SET_REVEAL_ALL,
};
use d2r_client_core::ui::support;
use d2r_game::walkability::CollisionGrid;
use d2r_map::generation::automap::{
    AutomapGrid, Cell, Fade, FadeOpacity, Links, Options, Reveal, RevealRule, Room, Settings,
    KIND_FLOOR, KIND_OBJECT, KIND_WALL,
};
use d2r_ui::bindings::{Bindings, Input};
use d2r_ui::options::store::{
    gameplay::ids::{
        AUTOMAP_CENTER_WHEN_CLEARED, AUTOMAP_FADE, AUTOMAP_OPACITY, AUTOMAP_SHOW_NAMES,
        AUTOMAP_SHOW_PARTY, AUTOMAP_SIZE,
    },
    MemBackend, Store,
};
use d2r_ui::options::Support;

fn synthetic_collision_with_wall() -> CollisionGrid {
    let (w, h) = (40u32, 40u32);
    let mut flags = vec![0u16; (w * h) as usize];
    let known = vec![1u8; (w * h) as usize];
    for z in 0..h {
        if !(30..=34).contains(&z) {
            flags[(z * w + 20) as usize] = 0x1;
        }
    }
    CollisionGrid { width: w, height: h, flags, known, sha256: String::new() }
}

#[test]
fn retail_automap_modes_opacity_fade_party_names_and_keys() {
    let mut s = Store::load(Box::new(MemBackend::default()), |_| None);
    let init = Rows::of(&s);
    assert_eq!(init.size, "center");
    assert_eq!(init.fade, "no");
    assert_eq!(init.opacity, 50);
    assert!(init.center && init.show_party && init.show_names);

    // All 3 modes persist cleanly across save/reload (default is "center", so step left -> right -> center).
    for mode in ["left", "right", "center"] {
        assert!(s.set(AUTOMAP_SIZE, serde_json::json!(mode)));
        s.save().unwrap();
        s.reload().unwrap();
        assert_eq!(Rows::of(&s).size, mode);
    }

    // All fade modes (No, Center, Everything / Yes, Auto) and opacity levels (0%, 50%, 100%).
    let o = FadeOpacity::default();
    for (word, expected) in [
        ("no", Fade::No),
        ("center", Fade::Center),
        ("everything", Fade::Everything),
        ("yes", Fade::Everything),
        ("auto", Fade::Auto),
    ] {
        assert_eq!(Fade::parse(word), Some(expected));
    }
    for (pct, want_alpha) in [(0i32, 0.0f32), (50, 0.5), (100, 1.0)] {
        assert!(s.set(AUTOMAP_OPACITY, serde_json::json!(pct)));
        let full = Options::new(
            Settings { fade: Fade::Everything, custom_opacity: pct, center_when_cleared: true },
            false,
            true,
        );
        let mini = Options::new(
            Settings { fade: Fade::Everything, custom_opacity: pct, center_when_cleared: true },
            true,
            true,
        );
        assert!((full.alpha(0).0 - want_alpha).abs() < 1e-6);
        assert!((mini.alpha(0).0 - want_alpha).abs() < 1e-6);
    }

    // Center fade rings vs uniform No mode.
    let center = Options::new(
        Settings { fade: Fade::Center, custom_opacity: 50, center_when_cleared: true },
        false,
        true,
    );
    assert_eq!(center.alpha(0), (o.max, true));
    assert!(center.cell_alpha(0, 100.0) < center.cell_alpha(0, 20_000.0));
    let uniform = Options::new(
        Settings { fade: Fade::No, custom_opacity: 50, center_when_cleared: true },
        false,
        true,
    );
    assert_eq!(uniform.cell_alpha(0, 100.0), uniform.cell_alpha(0, 20_000.0));

    // Show Party, Show Names, Center When Cleared persist and report live support.
    assert!(s.set(AUTOMAP_SHOW_PARTY, serde_json::json!(false)));
    assert!(s.set(AUTOMAP_SHOW_NAMES, serde_json::json!(false)));
    assert!(s.set(AUTOMAP_CENTER_WHEN_CLEARED, serde_json::json!(false)));
    s.save().unwrap();
    s.reload().unwrap();
    let after = Rows::of(&s);
    assert!(!after.show_party && !after.show_names && !after.center);
    for id in [
        AUTOMAP_SIZE,
        AUTOMAP_OPACITY,
        AUTOMAP_FADE,
        AUTOMAP_CENTER_WHEN_CLEARED,
        AUTOMAP_SHOW_PARTY,
        AUTOMAP_SHOW_NAMES,
    ] {
        assert_eq!(support::option(id), Support::Applies, "{id}");
    }

    // Layout rects at 1920x1080 for Full Screen, Mini Map Left (clear of /fps), and Mini Map Right.
    use d2r_client_core::ui::automap::am;
    let (full, s_full) = am::Automap::clip_rect(am::Layout::Center, 1920.0, 1080.0);
    assert_eq!(full, [0.0, 0.0, 1920.0, 1080.0]);
    assert!((s_full - 0.5).abs() < 1e-6);
    let (left, s_left) = am::Automap::clip_rect(am::Layout::Left, 1920.0, 1080.0);
    assert_eq!(left[0], 0.0);
    assert!((left[1] - 48.0).abs() < 1e-4);
    assert!((left[2] - 640.0).abs() < 1e-4 && (left[3] - 360.0).abs() < 1e-4);
    assert!((s_left - 0.25).abs() < 1e-6);
    let (right, s_right) = am::Automap::clip_rect(am::Layout::Right, 1920.0, 1080.0);
    assert!((right[0] - 1280.0).abs() < 1e-4 && (right[1] - 39.0).abs() < 1e-4);
    assert!((right[2] - 640.0).abs() < 1e-4 && (right[3] - 360.0).abs() < 1e-4);
    assert!((s_right - 0.25).abs() < 1e-6);

    // Tab toggle and V / Shift+M layout cycling.
    let b = Bindings::default();
    let tab = [Some(Input::Key(0x09)), None];
    assert_eq!(map_key(&b, tab, Input::Key(0x09)), Some(MapKey::Toggle));
    assert_eq!(map_key(&b, tab, Input::Key(0x56)), Some(MapKey::Layout));
    assert_eq!((next_size("center"), next_size("left"), next_size("right")), ("left", "right", "center"));
    let shared = Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut automap = Automap::default();
    assert!(automap.key(Some(MapKey::Layout), &shared));
    assert_eq!(shared.read().unwrap().get(AUTOMAP_SIZE).as_str(), Some("left"));
}

#[test]
fn non_destructive_full_reveal_and_overlay_primitives_across_all_modes() {
    let cell = |tile: [f32; 2], cel: u16, kind: u8| Cell {
        tile,
        cands: [cel, 0, 0, 0],
        n: 1,
        kind,
        lower: false,
    };
    let cells = vec![
        cell([1.0, 1.0], 100, KIND_FLOOR),
        cell([9.0, 1.0], 101, KIND_WALL),
        cell([17.0, 1.0], 307, KIND_OBJECT),
        cell([25.0, 1.0], 314, KIND_OBJECT),
    ];
    let rooms = vec![
        Room { rect: [0, 0, 8, 8], level: 4, cells: 0..1, at_init: true, warp: 0x10 },
        Room { rect: [8, 0, 24, 8], level: 4, cells: 1..4, at_init: false, warp: 0x20 },
    ];
    let mut links = Links::new();
    links.insert(4, ([3, 10, 0, 0, 0, 0, 0, 0], [-1, 0, -1, -1, -1, -1, -1, -1]));
    let grid = AutomapGrid {
        cells,
        rooms,
        near: vec![vec![0, 1], vec![0, 1]],
        level_rooms: vec![(4, vec![0, 1])],
        links,
        ..Default::default()
    };

    // Full reveal shows all 4 cells non-destructively; turning off restores 1 cell.
    let reveal = Reveal::with_rule(&grid, RevealRule::Screen);
    assert_eq!(reveal.drawn_cells(&grid).len(), 1);
    assert_eq!(reveal.drawn_cells_with_full_reveal(&grid, Some(4), false).len(), 4);
    assert_eq!(reveal.drawn_cells(&grid).len(), 1);

    // Objective extraction finds Cold Plains & Underground Passage exits, Waypoint, and Cairn Stones.
    let obj = extract_objectives(&grid, None, 4);
    assert_eq!(obj.exits.len(), 2);
    assert_eq!(obj.waypoints.len(), 1);
    assert_eq!(obj.quest_goals.len(), 1);
    assert_eq!(obj.quest_goals[0].name, "Cairn Stones");

    // Overlay geometry renders cleanly inside Full Screen, Mini Map Left, and Mini Map Right.
    let cmds = AutomapOverlayCommands {
        reveal_map: true,
        crosses: vec![OverlayCross { world_x: 105.0, world_y: 105.0, size_px: 10.0, rgba: [255, 215, 0, 255] }],
        arrows: vec![OverlayArrow { from_x: 100.0, from_y: 100.0, to_x: 240.0, to_y: 160.0, rgba: [60, 235, 245, 255], label: Some("Cairn Stones".into()) }],
        polylines: vec![OverlayPolyline { points: vec![[100.0, 100.0], [160.0, 130.0]], rgba: [255, 210, 35, 220], width_px: 3.0 }],
        markers: vec![OverlayMarker { world_x: 112.0, world_y: 104.0, shape: MarkerShape::Star, rgba: [255, 60, 220, 255], label: Some("Boss".into()) }],
    };
    for (clip, mini) in [
        ([0.0, 0.0, 1920.0, 1080.0], false),
        ([0.0, 48.0, 640.0, 360.0], true),
        ([1280.0, 39.0, 640.0, 360.0], true),
    ] {
        let xf = AutomapTransform {
            clip,
            target: [1920.0, 1080.0],
            focus: [100.0, 100.0],
            scale: if mini { 0.25 } else { 0.5 },
            shift_px: [0.0, 0.0],
            minimap: mini,
            opacity: 0.85,
        };
        let geom = build_overlay_geometry(&cmds, &xf);
        assert!(geom.vertices.len() >= 30 && geom.vertices.len() % 3 == 0);
        assert_eq!(geom.labels.len(), 2);
    }
}

#[test]
fn real_compiled_maphack_wasm_full_end_to_end_verification() {
    // 1. Verify monster rarity classification across all 6 tiers.
    assert_eq!(classify_monster_rarity(19, None), MonsterRarity::Normal);
    assert_eq!(classify_monster_rarity(19, Some(MonsterRank::Minion)), MonsterRarity::Minion);
    assert_eq!(classify_monster_rarity(19, Some(MonsterRank::Champion)), MonsterRarity::Champion);
    assert_eq!(classify_monster_rarity(19, Some(MonsterRank::Unique)), MonsterRarity::Unique);
    assert_eq!(classify_monster_rarity(19, Some(MonsterRank::SuperUnique)), MonsterRarity::SuperUnique);
    assert_eq!(classify_monster_rarity(156, None), MonsterRarity::Boss);

    // 2. Verify collision-grid A* pathfinding detours around wall and traverses closed doors.
    let mut grid = synthetic_collision_with_wall();
    let direct_path = find_path_on_grid(&grid, [10.0, 10.0], [60.0, 10.0], 16_384);
    assert!(direct_path.len() >= 3);
    assert!(direct_path.iter().map(|p| p[1]).fold(0.0f32, f32::max) >= 58.0);
    for z in 30..=34 {
        grid.flags[(z * grid.width + 20) as usize] = 0x0800; // closed door
    }
    assert!(find_path_on_grid(&grid, [10.0, 10.0], [60.0, 10.0], 16_384).len() >= 3);

    // 3. Stage the real compiled `mods/maphack/client.wasm` + `mod.toml` and load via `ModManager` + `wasmi`.
    const MAPHACK_TOML: &str = include_str!("../mods/maphack/mod.toml");
    const MAPHACK_WASM: &[u8] = include_bytes!("../mods/maphack/client.wasm");
    assert!(MAPHACK_WASM.starts_with(b"\0asm"));
    assert!(MAPHACK_TOML.contains(r#"side = "client""#));
    assert!(MAPHACK_TOML.contains("client_only = true"));
    let parsed = ModManifest::parse_toml(MAPHACK_TOML).expect("parse mod.toml");
    assert_eq!(parsed.id, "maphack");
    assert_eq!(parsed.version, "0.1.0");
    assert_eq!(parsed.wasm_module.as_deref(), Some("client.wasm"));

    let temp_root = std::env::temp_dir().join(format!("d2r-int-maphack-{}", std::process::id()));
    let mod_dir = temp_root.join("maphack");
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("mod.toml"), MAPHACK_TOML).unwrap();
    std::fs::write(mod_dir.join("client.wasm"), MAPHACK_WASM).unwrap();

    let hooks = Arc::new(HookRegistry::new());
    let mut mgr = ModManager::new(Arc::clone(&hooks));
    let discovered = mgr.discover_dir(&temp_root).expect("discover mods/maphack");
    assert!(discovered.iter().any(|id| id.as_str() == "maphack"));
    assert!(!mgr.is_enabled("maphack"));

    mgr.enable_mod("maphack").expect("enable compiled client.wasm");
    assert!(hooks.has_hooks(HOOK_AUTOMAP_OVERLAY));

    let ctx = Arc::new(Mutex::new(AutomapHostContext {
        snapshot: AutomapOverlayPayload::default(),
        collision: Some(Arc::new(synthetic_collision_with_wall())),
        rooms_fallback: None,
        revealed_rooms: Default::default(),
        reveal_all: false,
    }));

    let payload = AutomapOverlayPayload {
        level_id: 2,
        level_name: "Blood Moor".into(),
        act: 0,
        hero_x: 10.0,
        hero_y: 10.0,
        monsters: vec![
            AutomapMonster { id: 1, class_id: 19, world_x: 16.0, world_y: 12.0, rarity: MonsterRarity::Normal, alive: true, name: "Fallen".into() },
            AutomapMonster { id: 2, class_id: 19, world_x: 18.0, world_y: 12.0, rarity: MonsterRarity::Minion, alive: true, name: "Fallen".into() },
            AutomapMonster { id: 3, class_id: 19, world_x: 20.0, world_y: 14.0, rarity: MonsterRarity::Champion, alive: true, name: "Champion Fallen".into() },
            AutomapMonster { id: 4, class_id: 19, world_x: 22.0, world_y: 16.0, rarity: MonsterRarity::Unique, alive: true, name: "Bishibosh".into() },
            AutomapMonster { id: 5, class_id: 19, world_x: 26.0, world_y: 18.0, rarity: MonsterRarity::SuperUnique, alive: true, name: "Corpsefire".into() },
            AutomapMonster { id: 6, class_id: 156, world_x: 32.0, world_y: 20.0, rarity: MonsterRarity::Boss, alive: true, name: "Andariel".into() },
            AutomapMonster { id: 7, class_id: 19, world_x: 14.0, world_y: 14.0, rarity: MonsterRarity::Normal, alive: false, name: "Dead Fallen".into() },
        ],
        exits: vec![AutomapExit { target_level_id: 8, name: "Den of Evil".into(), world_x: 60.0, world_y: 10.0 }],
        waypoints: vec![AutomapWaypoint { name: "Blood Moor Waypoint".into(), world_x: 14.0, world_y: 66.0 }],
        quest_goals: vec![AutomapQuestGoal { quest: "den_of_evil".into(), name: "Den of Evil Entrance".into(), world_x: 60.0, world_y: 10.0 }],
        ..Default::default()
    };

    let (cmds, rep) = dispatch_overlay_report_with(&hooks, Arc::clone(&ctx), &payload);
    assert!(rep.errors.is_empty(), "expected 0 dispatch errors, got {:?}", rep.errors);

    // Prove real Wasm binary requested full map reveal, 6 distinct monster rarity crosses,
    // directional arrows, and real A* detoured polylines via binary `mod:automap.find_path`.
    assert!(cmds.reveal_map);
    assert_eq!(cmds.crosses.len(), 6);
    let colors: HashSet<[u8; 4]> = cmds.crosses.iter().map(|c| c.rgba).collect();
    assert_eq!(colors.len(), 6);
    assert_eq!(cmds.arrows.len(), 3);
    assert_eq!(cmds.polylines.len(), 3);
    assert!(cmds.polylines[0].points.len() >= 3);
    assert!(cmds.polylines[0].points.iter().map(|p| p[1]).fold(0.0f32, f32::max) >= 58.0);
    assert!(cmds.markers.iter().any(|m| m.shape == MarkerShape::Star && m.label.as_deref() == Some("Andariel")));

    // Verify synchronous binary host service hooks respond cleanly and reject JSON.
    register_host_services(&hooks, Arc::clone(&ctx));
    let mut reveal_req = encode_set_reveal_all_request(true);
    let rev_rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut reveal_req);
    assert!(rev_rep.errors.is_empty() && decode_set_reveal_all_response(&reveal_req).unwrap());
    assert!(ctx.lock().unwrap().reveal_all);
    let mut reveal_off = encode_set_reveal_all_request(false);
    let rev_off_rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut reveal_off);
    assert!(rev_off_rep.errors.is_empty() && decode_set_reveal_all_response(&reveal_off).unwrap());
    assert!(!ctx.lock().unwrap().reveal_all);

    let mut path_req = encode_find_path_request(10.0, 10.0, 60.0, 10.0, 40);
    let path_rep = hooks.dispatch_serialized(SERVICE_FIND_PATH, &mut path_req);
    assert!(path_rep.errors.is_empty());
    let (found, pts) = decode_find_path_response(&path_req).unwrap();
    assert!(found && pts.len() >= 3 && pts.len() <= 40);

    let mut mon_req = vec![AUTOMAP_BIN_ABI_VERSION];
    let mon_rep = hooks.dispatch_serialized(SERVICE_QUERY_MONSTERS, &mut mon_req);
    assert!(mon_rep.errors.is_empty());
    let (lvl_id, mons) = decode_query_monsters_response(&mon_req).unwrap();
    assert_eq!(lvl_id, 2);
    assert!(mons.iter().any(|m| m.name == "Corpsefire"));

    let mut obj_req = vec![AUTOMAP_BIN_ABI_VERSION];
    let obj_rep = hooks.dispatch_serialized(SERVICE_QUERY_OBJECTIVES, &mut obj_req);
    assert!(obj_rep.errors.is_empty());
    let objs = decode_query_objectives_response(&obj_req).unwrap();
    assert!(objs.quest_goals.iter().any(|q| q.name == "Den of Evil Entrance"));

    // Mandatory binary rejection: feeding JSON directly into maphack Wasm or host services fails cleanly.
    let mut json_overlay = br#"{"level_id":2,"act":0,"hero_x":10.0,"hero_y":10.0}"#.to_vec();
    let bad_wasm_rep = hooks.dispatch_serialized(HOOK_AUTOMAP_OVERLAY, &mut json_overlay);
    assert_eq!(bad_wasm_rep.errors.len(), 1, "maphack Wasm must reject JSON overlay input");

    let mut json_path = br#"{"from_x":10.0,"from_y":10.0,"to_x":60.0,"to_y":10.0}"#.to_vec();
    let bad_path_rep = hooks.dispatch_serialized(SERVICE_FIND_PATH, &mut json_path);
    assert_eq!(bad_path_rep.errors.len(), 1, "find_path must reject JSON input");

    let mut json_reveal = br#"{"enabled":true}"#.to_vec();
    let bad_reveal_rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut json_reveal);
    assert_eq!(bad_reveal_rep.errors.len(), 1, "set_reveal_all must reject JSON input");

    assert!(decode_overlay_response(br#"{"reveal_map":true}"#, [10.0, 10.0]).is_err());

    // 4. Toggling maphack OFF immediately stops reveal and clears custom overlays.
    mgr.disable_mod("maphack").expect("disable maphack");
    assert!(!hooks.has_hooks(HOOK_AUTOMAP_OVERLAY));
    let cleared = dispatch_overlay_with(&hooks, ctx, payload);
    assert!(!cleared.reveal_map && cleared.is_empty());
    let _ = std::fs::remove_dir_all(&temp_root);
}

fn register_stress_binary_path_responder(hooks: &HookRegistry, path_calls: Arc<AtomicUsize>) {
    hooks.register_serialized(
        SERVICE_FIND_PATH,
        "test-stress-path",
        Phase::Replace,
        0,
        move |bytes| {
            let req = decode_find_path_request(bytes)?;
            path_calls.fetch_add(1, Ordering::Relaxed);
            // Intentionally emit 200 raw vertices to stress the Wasm guest's binary parser
            // and <= 40 vertex downsampler.
            let mut pts = Vec::with_capacity(200);
            for i in 0..200 {
                let t = i as f32 / 199.0;
                let wobble = if i > 0 && i < 199 {
                    ((i % 7) as f32 - 3.0) * 4.5
                } else {
                    0.0
                };
                pts.push([
                    req.from_x + (req.to_x - req.from_x) * t + wobble,
                    req.from_y + (req.to_y - req.from_y) * t - wobble * 0.5,
                ]);
            }
            let resp = encode_find_path_response(true, &pts)?;
            Ok(SerializedHookOutcome::Mutated {
                payload_json: resp,
                flow: HookFlow::Continue,
            })
        },
    );
}

#[test]
fn maphack_wasm_dense_stress_stays_within_fuel_budget_and_deduplicates_quest_clusters() {
    const MAPHACK_TOML: &str = include_str!("../mods/maphack/mod.toml");
    const MAPHACK_WASM: &[u8] = include_bytes!("../mods/maphack/client.wasm");
    assert!(MAPHACK_TOML.contains(r#"author = "Dr0""#));

    let temp_root = std::env::temp_dir().join(format!("d2r-stress-maphack-{}", std::process::id()));
    let mod_dir = temp_root.join("maphack");
    let _ = std::fs::remove_dir_all(&temp_root);
    std::fs::create_dir_all(&mod_dir).unwrap();
    std::fs::write(mod_dir.join("mod.toml"), MAPHACK_TOML).unwrap();
    std::fs::write(mod_dir.join("client.wasm"), MAPHACK_WASM).unwrap();

    let hooks = Arc::new(HookRegistry::new());
    let mut mgr = ModManager::new(Arc::clone(&hooks));
    mgr.discover_dir(&temp_root).expect("discover mods/maphack");
    mgr.enable_mod("maphack").expect("enable compiled client.wasm");

    // Register a binary stress `mod:automap.find_path` responder returning 200-point polylines.
    let path_calls = Arc::new(AtomicUsize::new(0));
    register_stress_binary_path_responder(&hooks, Arc::clone(&path_calls));

    let ctx = Arc::new(Mutex::new(AutomapHostContext::default()));

    let rarities = [
        MonsterRarity::Normal,
        MonsterRarity::Minion,
        MonsterRarity::Champion,
        MonsterRarity::Unique,
        MonsterRarity::SuperUnique,
        MonsterRarity::Boss,
    ];
    let make_payload = |level_id: u32, hero_x: f32, hero_y: f32, shift: f32| {
        let mut monsters = Vec::with_capacity(72);
        for i in 0..64u32 {
            monsters.push(AutomapMonster {
                id: i + 1,
                class_id: 19,
                world_x: hero_x + (i % 16) as f32 * 8.5 + shift,
                world_y: hero_y + (i / 16) as f32 * 11.25 - shift,
                rarity: rarities[(i as usize) % rarities.len()],
                alive: true,
                name: format!("Carver Monster {i}"),
            });
        }
        for i in 64..72u32 {
            monsters.push(AutomapMonster {
                id: i + 1,
                class_id: 19,
                world_x: hero_x + i as f32,
                world_y: hero_y,
                rarity: MonsterRarity::Normal,
                alive: false,
                name: "Dead Carver".into(),
            });
        }
        AutomapOverlayPayload {
            level_id,
            level_name: "Stony Field".into(),
            act: 0,
            hero_x,
            hero_y,
            monsters,
            // 5 Cairn Stones clustered within 10 tiles -> must collapse into 1 centroid objective,
            // plus 3 distinct quest goals = 4 total quest objectives.
            quest_goals: vec![
                AutomapQuestGoal { quest: "search_for_cain".into(), name: "Cairn Stones".into(), world_x: 410.0, world_y: 420.0 },
                AutomapQuestGoal { quest: "search_for_cain".into(), name: "Cairn Stones".into(), world_x: 430.0, world_y: 410.0 },
                AutomapQuestGoal { quest: "search_for_cain".into(), name: "Cairn Stones".into(), world_x: 445.0, world_y: 435.0 },
                AutomapQuestGoal { quest: "search_for_cain".into(), name: "Cairn Stones".into(), world_x: 425.0, world_y: 455.0 },
                AutomapQuestGoal { quest: "search_for_cain".into(), name: "Cairn Stones".into(), world_x: 400.0, world_y: 445.0 },
                AutomapQuestGoal { quest: "alt_q1".into(), name: "Quest Shrine A".into(), world_x: 820.0, world_y: 210.0 },
                AutomapQuestGoal { quest: "alt_q2".into(), name: "Quest Shrine B".into(), world_x: 150.0, world_y: 910.0 },
                AutomapQuestGoal { quest: "alt_q3".into(), name: "Quest Shrine C".into(), world_x: 920.0, world_y: 880.0 },
            ],
            exits: vec![
                AutomapExit { target_level_id: 3, name: "Cold Plains".into(), world_x: 120.0, world_y: 110.0 },
                AutomapExit { target_level_id: 10, name: "Underground Passage Level 1".into(), world_x: 860.0, world_y: 620.0 },
                AutomapExit { target_level_id: 38, name: "Tristram".into(), world_x: 422.0, world_y: 433.0 },
                AutomapExit { target_level_id: 5, name: "Dark Wood".into(), world_x: 960.0, world_y: 120.0 },
                AutomapExit { target_level_id: 6, name: "Black Marsh".into(), world_x: 180.0, world_y: 740.0 },
                AutomapExit { target_level_id: 11, name: "Hole Level 1".into(), world_x: 740.0, world_y: 940.0 },
            ],
            waypoints: vec![
                AutomapWaypoint { name: "Stony Field Waypoint".into(), world_x: 540.0, world_y: 300.0 },
                AutomapWaypoint { name: "Secondary Waypoint".into(), world_x: 310.0, world_y: 780.0 },
            ],
            ..Default::default()
        }
    };

    // Ticks 1..3: warm up all 12 cached paths under the default 5,000,000 Wasm fuel budget.
    for tick in 0..3 {
        let payload = make_payload(4, 200.0, 200.0, tick as f32 * 0.5);
        let (cmds, report) = dispatch_overlay_report_with(&hooks, Arc::clone(&ctx), &payload);
        assert!(
            report.errors.is_empty(),
            "tick {tick}: expected 0 Wasm fuel errors, got {:?}",
            report.errors
        );
        assert!(cmds.reveal_map);
        assert_eq!(cmds.crosses.len(), 64);
        assert_eq!(cmds.arrows.len(), 12, "4 deduplicated quests + 6 exits + 2 waypoints");
        assert_eq!(cmds.polylines.len(), 12);
        let cairn_markers = cmds
            .markers
            .iter()
            .filter(|m| m.label.as_deref() == Some("Cairn Stones"))
            .count();
        let cairn_arrows = cmds
            .arrows
            .iter()
            .filter(|a| a.label.as_deref() == Some("Cairn Stones"))
            .count();
        assert_eq!(cairn_markers, 1, "5 Cairn Stones must deduplicate to 1 marker");
        assert_eq!(cairn_arrows, 1, "5 Cairn Stones must deduplicate to 1 arrow");
        for poly in &cmds.polylines {
            assert!(
                poly.points.len() >= 2 && poly.points.len() <= 40,
                "polyline must be downsampled cleanly, got {} points",
                poly.points.len()
            );
        }
    }

    // Tick 4: steady-state (hero moved < 4 tiles, all 64 monsters shifted) -> 0 host path queries!
    let calls_before_steady = path_calls.load(Ordering::Relaxed);
    let steady = make_payload(4, 210.0, 205.0, 3.0);
    let (steady_cmds, steady_rep) = dispatch_overlay_report_with(&hooks, Arc::clone(&ctx), &steady);
    assert!(steady_rep.errors.is_empty(), "steady-state tick errored: {:?}", steady_rep.errors);
    assert_eq!(
        path_calls.load(Ordering::Relaxed),
        calls_before_steady,
        "steady-state tick should hit cached paths with 0 find_path host calls"
    );
    assert_eq!(steady_cmds.polylines.len(), 12);

    // Tick 5: hero teleports 8 tiles (80 HD >= 40 HD) -> incremental refresh capped at <= 2 queries.
    let calls_before_move = path_calls.load(Ordering::Relaxed);
    let moved = make_payload(4, 280.0, 260.0, 4.0);
    let (_moved_cmds, moved_rep) = dispatch_overlay_report_with(&hooks, Arc::clone(&ctx), &moved);
    assert!(moved_rep.errors.is_empty(), "post-move tick errored: {:?}", moved_rep.errors);
    let move_delta = path_calls.load(Ordering::Relaxed) - calls_before_move;
    assert!(
        (1..=2).contains(&move_delta),
        "hero move should refresh incrementally (1..=2 queries), got {move_delta}"
    );

    // Tick 6: level transition resets cache cleanly with 0 fuel errors.
    let calls_before_lvl = path_calls.load(Ordering::Relaxed);
    let next_lvl = make_payload(2, 100.0, 100.0, 0.0);
    let (_lvl_cmds, lvl_rep) = dispatch_overlay_report_with(&hooks, Arc::clone(&ctx), &next_lvl);
    assert!(lvl_rep.errors.is_empty(), "level-change tick errored: {:?}", lvl_rep.errors);
    assert!(path_calls.load(Ordering::Relaxed) > calls_before_lvl);

    mgr.disable_mod("maphack").expect("disable maphack");
    let _ = std::fs::remove_dir_all(&temp_root);

    // Measure exact `wasmi` fuel on the 64-monster + 12-objective + 200-pt-path stress fixture
    // via binary search over `WasmLimits::with_fuel_per_call`.
    let cold_fuel = {
        let mut lo = 1u64;
        let mut hi = 1_000_000u64;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let probe_hooks = Arc::new(HookRegistry::new());
            let mut probe_mgr = ModManager::new(Arc::clone(&probe_hooks));
            let plugin = WasmPlugin::from_bytes(
                PluginMetadata::new("maphack", "Maphack", "0.1.0"),
                MAPHACK_WASM.to_vec(),
                WasmLimits { fuel_per_call: mid, ..WasmLimits::default() },
            );
            probe_mgr.register_plugin(Box::new(plugin)).unwrap();
            probe_mgr.enable_mod("maphack").unwrap();
            register_stress_binary_path_responder(&probe_hooks, Arc::new(AtomicUsize::new(0)));
            let probe_ctx = Arc::new(Mutex::new(AutomapHostContext::default()));
            let p = make_payload(4, 200.0, 200.0, 0.0);
            if dispatch_overlay_report_with(&probe_hooks, probe_ctx, &p).1.errors.is_empty() {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    };

    // Measure exact steady-state fuel (64 living monsters + 8 dead + 12 objectives hitting 12 cached
    // 40-point polylines with 0 host path queries): warm the 12 path cache entries on 0-monster ticks
    // with 40-pt paths (well below steady-state monster+polyline cost), then run the full steady tick.
    let steady_fuel = {
        let mut lo = 1u64;
        let mut hi = cold_fuel.max(1);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let probe_hooks = Arc::new(HookRegistry::new());
            let mut probe_mgr = ModManager::new(Arc::clone(&probe_hooks));
            let plugin = WasmPlugin::from_bytes(
                PluginMetadata::new("maphack", "Maphack", "0.1.0"),
                MAPHACK_WASM.to_vec(),
                WasmLimits { fuel_per_call: mid, ..WasmLimits::default() },
            );
            probe_mgr.register_plugin(Box::new(plugin)).unwrap();
            probe_mgr.enable_mod("maphack").unwrap();
            probe_hooks.register_serialized(
                SERVICE_FIND_PATH,
                "test-warm-40pt-path",
                Phase::Replace,
                0,
                move |bytes| {
                    let req = decode_find_path_request(bytes)?;
                    let mut pts = Vec::with_capacity(40);
                    for i in 0..40 {
                        let t = i as f32 / 39.0;
                        pts.push([
                            req.from_x + (req.to_x - req.from_x) * t,
                            req.from_y + (req.to_y - req.from_y) * t,
                        ]);
                    }
                    Ok(SerializedHookOutcome::Mutated {
                        payload_json: encode_find_path_response(true, &pts)?,
                        flow: HookFlow::Continue,
                    })
                },
            );
            let probe_ctx = Arc::new(Mutex::new(AutomapHostContext::default()));
            let mut warm = make_payload(4, 200.0, 200.0, 0.0);
            warm.monsters.clear();
            let mut ok = true;
            for _ in 0..3 {
                if !dispatch_overlay_report_with(&probe_hooks, Arc::clone(&probe_ctx), &warm)
                    .1
                    .errors
                    .is_empty()
                {
                    ok = false;
                    break;
                }
            }
            if ok {
                let p_steady = make_payload(4, 210.0, 205.0, 3.0);
                let (cmds, rep) = dispatch_overlay_report_with(&probe_hooks, probe_ctx, &p_steady);
                ok = rep.errors.is_empty()
                    && cmds.crosses.len() == 64
                    && cmds.polylines.len() == 12
                    && cmds.polylines.iter().all(|pl| pl.points.len() == 40);
            }
            if ok {
                hi = mid;
            } else {
                lo = mid + 1;
            }
        }
        lo
    };

    eprintln!(
        "maphack binary ABI fuel (wasm={} bytes): cold_tick0={} fuel, steady_tick={} fuel (budget=5_000_000)",
        MAPHACK_WASM.len(),
        cold_fuel,
        steady_fuel
    );
    assert!(
        cold_fuel < 500_000,
        "binary ABI cold tick fuel should stay well below 500k (was 2.59M with JSON), got {cold_fuel}"
    );
    assert!(
        steady_fuel < 250_000,
        "binary ABI steady-state fuel should stay well below 250k (was 864k with JSON), got {steady_fuel}"
    );
}
