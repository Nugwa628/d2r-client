//! AUTHORED fixtures (table rows copied in shape from the installed files, values from the module notes), plus one
//! installed check that needs `D2R_GAME_FILES`.
use super::*;
use d2_gs::d2gs::Position;
use d2_gs::d2gs_messages::{c2s, ClientMessage};
use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
use d2_gs::world_objects::ObjectAssign;

fn tables() -> Tables {
    let mut t = Tables::default();
    t.parse_lvlwarp("Name\tId\tSelectX\tSelectY\tSelectDX\tSelectDY\tExitWalkX\tExitWalkY\tNoInteract\r\nCliff L\t0\t-90\t-100\t90\t110\t1\t1\t0\r\nNo\t9\t0\t0\t10\t10\t0\t0\t1\r\n").unwrap();
    let mut levels = String::from("Name\tId");
    for k in 0..8 {
        levels.push_str(&format!("\tVis{k}"));
    }
    for k in 0..8 {
        levels.push_str(&format!("\tWarp{k}"));
    }
    levels.push_str("\tLevelName\tLevelWarp");
    levels.push_str("\r\nTown\t1\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tRogue Encampment\tTo The Rogue Encampment");
    levels.push_str("\r\nW1\t2\t0\t0\t0\t8\t8\t8\t8\t0\t-1\t-1\t-1\t0\t1\t2\t3\t-1\tBlood Moor\tTo The Blood Moor");
    levels.push_str("\r\nC1\t8\t2\t0\t0\t0\t0\t0\t0\t0\t4\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tDen of Evil\tTo The Den of Evil");
    t.parse_levels(&levels).unwrap();
    let mut objects = String::from("Class\tName");
    for m in 0..8 {
        objects.push_str(&format!("\tSelectable{m}"));
    }
    objects.push_str("\tSubClass\tNameOffset\tCollisionSubst\tLeft\tTop\tWidth\tHeight\tFrameCnt1\tFrameDelta1\tCycleAnim1\tIsDoor");
    // Records 0 (plain), 1 (shrine), 2 (portal); an `Expansion` separator does not count.
    objects.push_str("\r\nObj\tA\t1\t1\t1\t1\t1\t1\t1\t1\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    objects.push_str("\r\nShrine\tDeerShrine\t1\t0\t0\t0\t0\t0\t0\t0\t1\t-145\t0\t3\t84\t0\t0\t21\t128\t0\t0");
    objects.push_str("\r\nExpansion");
    objects.push_str("\r\nPortal\tTownPortal\t0\t0\t1\t0\t0\t0\t0\t0\t4\t-70\t1\t-40\t-100\t80\t110\t15\t200\t0\t0");
    let index = "{\n  \"a\": { \"asset_path\": \"x\" },\n  \"deer_shrine\": { \"asset_path\": \"shrines_other\" },\n  \"town_portal\": { \"asset_path\": \"vfx_only\" }\n}";
    t.parse_objects(&objects, index).unwrap();
    t.parse_shrines("Name\tCode\tStringName\r\nNone\t0\tShrId0\r\nRefilling Shrine\t1\tShrId1\r\n").unwrap();
    let strings = r#"[{"id":5085,"Key":"To The Cave Level 1","enUS":"To The Cave Level 1"},{"id":5086,"Key":"To The Den of Evil","enUS":"To The Den of Evil"},
        {"id":5047,"Key":"Cave Level 1","enUS":"Cave Level 1"},{"id":5048,"Key":"Den of Evil","enUS":"Den of Evil"},
        {"id":1,"Key":"Rogue Encampment","enUS":"Rogue Encampment"},{"id":2,"Key":"To The Blood Moor","enUS":"To The Blood Moor"},
        {"id":10810,"Key":"ShrId1","enUS":"Refilling Shrine"}]"#;
    t.add_strings(strings.as_bytes(), "enUS").unwrap();
    t
}

fn assign(guid: u32, class: u16, x: u16, y: u16, mode: u8, interact: u8) -> WorldEvent {
    let mut p = vec![0x51, 2];
    p.extend_from_slice(&guid.to_le_bytes());
    for v in [class, x, y] {
        p.extend_from_slice(&v.to_le_bytes());
    }
    p.extend_from_slice(&[mode, interact]);
    WorldEvent::Object(ObjectAssign::parse(&p).unwrap())
}

fn warp_frame(id: u32, class: u8, x: u16, y: u16) -> Vec<u8> {
    let mut f = vec![0x09, UNIT_WARP];
    f.extend_from_slice(&id.to_le_bytes());
    f.push(class);
    f.extend_from_slice(&x.to_le_bytes());
    f.extend_from_slice(&y.to_le_bytes());
    f
}

fn mode_frame(id: u32, mode: u32) -> Vec<u8> {
    let mut f = vec![0x0E, UNIT_OBJECT];
    f.extend_from_slice(&id.to_le_bytes());
    f.extend_from_slice(&[0, 1]);
    f.extend_from_slice(&mode.to_le_bytes());
    f
}

#[test]
fn portal_tables_read_warps_levels_objects_and_names() {
    let t = tables();
    assert_eq!(t.warps[&0].select, [-90, -100, 90, 110]);
    assert!(t.warps[&9].no_interact);
    assert_eq!(t.warp_destination(2, 1), Some(8), "Blood Moor Warp4 = 1 -> Vis4 = 8");
    assert_eq!(t.warp_destination(8, 4), Some(2));
    assert_eq!(t.warp_label(2, 0, None).as_deref(), Some("To The Den of Evil"), "no 0x5E: the LevelWarp key");
    assert_eq!(t.warp_label(2, 0, Some(true)).as_deref(), Some("To The Den of Evil"));
    assert_eq!(t.warp_label(2, 0, Some(false)).as_deref(), Some("To The Cave Level 1"));
    assert_eq!(t.warp_label(8, 4, Some(true)).as_deref(), Some("To The Blood Moor"));
    assert_eq!(t.level_name(8, Some(false)).as_deref(), Some("Cave Level 1"));
    assert_eq!(t.shrine_name(1).as_deref(), Some("Refilling Shrine"));
    assert_eq!(t.objects.keys().copied().collect::<Vec<_>>(), [1, 2]);
    assert_eq!(t.objects[&1].kind, ObjectKind::Shrine);
    assert_eq!(t.objects[&1].path.as_deref(), Some("data/hd/objects/shrines_other/deer_shrine.json"));
    assert_eq!(t.objects[&1].collision_box, None);
    assert_eq!(t.objects[&2].collision_box, Some([-40, -100, 80, 110]));
    assert_eq!(t.objects[&2].path.as_deref(), Some("data/hd/objects/vfx_only/town_portal.json"));
}

#[test]
fn portal_warps_track_pick_and_press_type_5() {
    let mut b = PortalBinding::new(tables());
    b.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 0 }, Some(2));
    assert!(b.on_frame(&warp_frame(0x44, 0, 5000, 5100)));
    assert!(b.on_frame(&warp_frame(0x45, 9, 5010, 5100)), "tracked, but NoInteract");
    let picks = b.pickables();
    assert_eq!(picks.len(), 1);
    let key = picks[0].key;
    assert!(key.supplier_key().is_none(), "a warp key never reaches the engine");
    assert_eq!(b.press(key), Some((UNIT_WARP, 0x44)));
    let bytes = ClientMessage::Interact(c2s::Interact { unit_type: u32::from(UNIT_WARP), unit_id: 0x44 }).encode();
    assert_eq!(bytes, [0x13, 5, 0, 0, 0, 0x44, 0, 0, 0], "9-byte 0x13 entity interaction");
    // Label: destination of class 0 in Blood Moor, anchored at the click area centre.
    let f = b.frame();
    let r = f.regions.iter().find(|r| r.key == key).unwrap();
    assert_eq!(r.area, Some([-90., -100., 90., 110.]));
    let [ox, oy] = b.label_offset;
    assert_eq!(r.label, Some(([-45. + ox, -45. + oy], "To The Den of Evil".to_owned())));
    // 0x5E quest picks byte 1 = 0: Cave Level 1.
    let mut q = vec![0x5E; 1];
    q.extend_from_slice(&[0u8; 37]);
    assert!(b.on_frame(&q));
    assert_eq!(b.frame().regions[0].label.as_ref().unwrap().1, "To The Cave Level 1");
    // 0x0A of type 5 removes it.
    let mut rm = vec![0x0A, UNIT_WARP];
    rm.extend_from_slice(&0x44u32.to_le_bytes());
    assert!(b.on_frame(&rm));
    assert!(b.pickables().is_empty());
    assert_eq!(b.press(key), None);
}

#[test]
fn portal_objects_follow_modes_labels_and_sound() {
    let mut b = PortalBinding::new(tables());
    b.on_event(&assign(7, 0, 10, 10, 0, 0), Some(2));
    assert!(b.take_commands().is_empty(), "record 0 is neither a portal nor a shrine");
    b.on_event(&assign(8, 1, 100, 200, 0, 1), Some(2));
    // TownPortal is record 2 here, so no sound class: the sound classes are 59 / 60 (checked below on a real class).
    b.on_event(&assign(9, 2, 300, 400, 1, 0), Some(2));
    let spawned = b.take_commands();
    assert_eq!(spawned.len(), 2);
    let shrine = match &spawned[0] {
        ObjectCommand::Spawn { key, record: 1, definition, .. } => {
            assert!(definition.ends_with("deer_shrine.json"));
            assert!(key.supplier_key().is_some(), "objects are drawn by the host");
            *key
        }
        c => panic!("{c:?}"),
    };
    let ObjectCommand::Spawn { key: portal, .. } = spawned[1] else { panic!() };
    assert_eq!(b.press(shrine), Some((UNIT_OBJECT, 8)));
    assert_eq!(b.press(portal), None, "Selectable1 = 0 while the portal opens");
    assert!(b.on_frame(&mode_frame(9, 2)));
    assert_eq!(b.press(portal), Some((UNIT_OBJECT, 9)));
    // Labels: the shrine name by interact type, the portal's 0x60 area and 0x82 owner.
    let mut s60 = vec![0x60, 3, 1];
    s60.extend_from_slice(&9u32.to_le_bytes());
    assert!(b.on_frame(&s60));
    let mut s82 = vec![0x82];
    s82.extend_from_slice(&1u32.to_le_bytes());
    let mut name = b"Hero".to_vec();
    name.resize(16, 0);
    s82.extend_from_slice(&name);
    s82.extend_from_slice(&9u32.to_le_bytes());
    s82.extend_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(s82.len(), 29);
    assert!(b.on_frame(&s82));
    let f = b.frame();
    let label = |k| f.regions.iter().find(|r| r.key == k).and_then(|r| r.label.clone());
    assert_eq!(label(shrine), Some(([0., -145.], "Refilling Shrine".to_owned())));
    assert_eq!(label(portal), Some(([0., -70.], "Rogue Encampment (Hero) ".to_owned())));
    // A solo game (no other player in the roster) shows only the destination.
    b.set_solo(true);
    let f = b.frame();
    assert_eq!(f.regions.iter().find(|r| r.key == portal).and_then(|r| r.label.clone()), Some(([0., -70.], "Rogue Encampment".to_owned())));
    b.set_solo(false);
    // Shrine used (mode 2, Selectable2 = 0): no longer offered.
    assert!(b.on_frame(&mode_frame(8, 2)));
    assert_eq!(b.press(shrine), None);
    // 0x0A of an object and an act load despawn.
    let unit = UnitRef { unit_type: UNIT_OBJECT, id: ServerUnitId(9) };
    b.on_event(&WorldEvent::Monster(MonsterPacket::Removed { unit }), Some(2));
    assert!(matches!(b.take_commands()[..], [ObjectCommand::Despawn { key }] if key == portal));
    b.on_event(&WorldEvent::UnloadComplete, None);
    assert!(matches!(b.take_commands()[..], [ObjectCommand::Despawn { key }] if key == shrine));
    assert!(b.pickables().is_empty());
}

#[test]
fn portal_town_portal_mode_1_plays_the_open_sound_once() {
    let mut t = tables();
    let def = t.objects.remove(&2).unwrap();
    t.objects.insert(59, ObjectDef { record: 59, ..def });
    let mut b = PortalBinding::new(t);
    b.on_event(&assign(20, 59, 300, 400, 0, 0), Some(2));
    assert!(b.take_sounds().is_empty(), "mode 0: table entry 0 is none");
    b.on_frame(&mode_frame(20, 1));
    assert_eq!(b.take_sounds(), vec![PortalSound { sound: PORTAL_OPEN_SOUND, emitter: [300., 400.], player: None }]);
    b.on_frame(&mode_frame(20, 1));
    b.on_frame(&mode_frame(20, 2));
    assert!(b.take_sounds().is_empty(), "no change to mode 1: nothing");
    b.on_event(&assign(21, 59, 310, 400, 1, 0), Some(2));
    assert_eq!(b.take_sounds().len(), 1, "a portal assigned in mode 1 opens with its sound");
}

#[test]
fn portal_click_areas_and_labels_anchor_on_the_unit() {
    let mut b = PortalBinding::new(tables());
    b.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 0 }, Some(2));
    b.on_frame(&warp_frame(0x44, 0, 5000, 5100));
    let f = b.frame();
    let key = f.regions[0].key;
    let pointer = PointerSnapshot { player: Some(Position { x: 5000, y: 5100 }), units: Vec::new(), objects: Vec::new(), ..Default::default() };
    let view = pointer.view([1920., 1080.], ViewPan::Closed).unwrap();
    let s = view.scale();
    let p = view.project([5000., 5100.], 0.).unwrap();
    let mut drawn = ObjectDrawnBounds::default();
    extend_drawn(&f, &pointer, &view, &mut drawn);
    match drawn[&key] {
        DrawnObject::Screen(r) => {
            assert!((r.x - (p[0] - 90. * s)).abs() < 1e-3 && (r.y - (p[1] - 100. * s)).abs() < 1e-3);
            assert!((r.w - 90. * s).abs() < 1e-3 && (r.h - 110. * s).abs() < 1e-3);
        }
        ref d => panic!("{d:?}"),
    }
    // The label anchor does not depend on the cursor: the click area's centre.
    let (text, at) = label_in(&f, &pointer, &view, key).unwrap();
    assert_eq!(text, "To The Den of Evil");
    let [ox, oy] = b.label_offset;
    assert!((at[0] - (p[0] + (-45. + ox) * s)).abs() < 1e-3 && (at[1] - (p[1] + (-45. + oy) * s)).abs() < 1e-3);
    // Beyond 100 subtiles from the player: neither area nor label.
    let far = PointerSnapshot { player: Some(Position { x: 5200, y: 5100 }), ..pointer.clone() };
    let mut none = ObjectDrawnBounds::default();
    extend_drawn(&f, &far, &view, &mut none);
    assert!(none.is_empty());
    assert!(label_in(&f, &far, &view, key).is_none());
}

#[test]
fn portal_installed_tables() {
    let files = d2r_assets::gamefiles::require();
    let _ = files;
    let t = Tables::from_active().expect("installed tables");
    assert_eq!(t.warps[&0].select, [-90, -100, 90, 110], "LvlWarp 0 Act 1 Wilderness to Cave Cliff L");
    // Act 1 Cave Down (5) has LitVersion 1, Tiles 2; Graveyard to Crypt 1 (6) has LitVersion 0.
    assert_eq!(t.warps[&5].lit_tiles, Some(2));
    assert_eq!(t.warps[&6].lit_tiles, None);
    assert_eq!(t.warp_label(2, 0, None).as_deref(), Some("To The Den of Evil"));
    assert_eq!(t.warp_label(2, 0, Some(false)).as_deref(), Some("To The Cave Level 1"));
    assert_eq!(t.warp_label(8, 4, None).as_deref(), Some("To The Blood Moor"));
    assert_eq!(t.objects[&59].kind, ObjectKind::Portal);
    assert_eq!(t.objects[&59].collision_box, Some([-40, -100, 80, 110]));
    assert_eq!(t.objects[&59].name_offset, -70);
    assert_eq!(t.objects[&59].path.as_deref(), Some("data/hd/objects/vfx_only/town_portal.json"));
    assert_eq!(t.objects[&59].operate_ms, Some(720), "TownPortal FrameCnt1 15, FrameDelta1 200, CycleAnim1 0");
    assert_eq!(t.objects[&60].operate_ms, Some(720), "PermanentPortal");
    assert_eq!(t.objects[&2].kind, ObjectKind::Shrine);
    assert_eq!(t.shrine_name(1).as_deref(), Some("Refilling Shrine"));
    assert_eq!(t.level_name(1, None).as_deref(), Some("Rogue Encampment"));
    let shrines = t.objects.values().filter(|d| d.kind == ObjectKind::Shrine).count();
    let drawn = t.objects.values().filter(|d| d.path.is_some()).count();
    eprintln!("installed: {} warps, {} levels, {shrines} shrine records, {} tracked records ({drawn} with an HD definition)", t.warps.len(), t.levels.len(), t.objects.len());
}

#[test]
fn portal_operated_portal_reaches_mode_2_on_the_client_clock() {
    // objects.txt TownPortal: FrameCnt1 15, FrameDelta1 200, CycleAnim1 0: 14 * 256 / 200 -> 18 ticks of 40 ms.
    assert_eq!(operate_ms(15, 200, false, false), Some(720));
    assert_eq!(operate_ms(15, 200, true, false), None, "a cycling mode 1 stays");
    assert_eq!(operate_ms(15, 200, false, true), None, "doors toggle their own way");
    assert_eq!(operate_ms(0, 200, false, false), None);
    let mut t = tables();
    let def = t.objects.remove(&2).unwrap();
    assert_eq!(def.operate_ms, Some(720));
    t.objects.insert(59, ObjectDef { record: 59, ..def });
    let mut b = PortalBinding::new(t);
    b.on_event(&assign(31, 59, 300, 400, 1, 0), Some(2));
    let key = b.script_key(UNIT_OBJECT, 31).unwrap();
    assert_eq!(b.press(key), None, "mode 1 (operating) is not selectable");
    let now = std::time::Instant::now();
    assert!(!b.advance_at(now));
    assert!(b.advance_at(now + std::time::Duration::from_millis(800)));
    assert_eq!(b.press(key), Some((UNIT_OBJECT, 31)), "the client moved it to mode 2 (opened)");
    assert_eq!(b.script_portals(), vec![(31, 59, 2, [300., 400.])]);
    assert!(!b.advance_at(now + std::time::Duration::from_millis(2000)), "once");
}

fn room_frame(added: bool, x: u16, y: u16, level: u8) -> Vec<u8> {
    let mut f = vec![if added { 0x07 } else { 0x08 }];
    f.extend_from_slice(&x.to_le_bytes());
    f.extend_from_slice(&y.to_le_bytes());
    f.push(level);
    f
}

fn travincal_binding() -> PortalBinding {
    let mut t = tables();
    t.warps.insert(64, WarpRow { id: 64, select: [0; 4], no_interact: true, lit_tiles: None });
    t.warps.insert(66, WarpRow { id: 66, ..t.warps[&0] });
    for (level, class, dest) in [(83, 64, 100), (100, 66, 83)] {
        let row = t.levels.entry(level).or_default();
        row.warp[0] = class;
        row.vis[0] = dest;
    }
    t.objects.insert(386, ObjectDef {
        record: 386, kind: ObjectKind::Stairs, open_warp: true, path: None,
        selectable: [false, false, true, false, false, false, false, false],
        ..t.objects[&2].clone()
    });
    let mut b = PortalBinding::new(t);
    let (room, _) = d2_gs::d2gs::decode_world_typed(&room_frame(true, 20, 20, 83)).unwrap().unwrap();
    b.on_event(&room, Some(83));
    assert!(b.on_frame(&warp_frame(1, 64, 100, 100)));
    b
}

#[test]
fn boss_nav_reports_confirmed_object_mode_for_exact_key_and_record() {
    let mut t = tables();
    t.objects.insert(366, ObjectDef {
        record: 366, kind: ObjectKind::Stairs, open_warp: false, path: None,
        selectable: [false, false, true, false, false, false, false, false],
        operate_ms: Some(50),
        ..t.objects[&2].clone()
    });
    let mut b = PortalBinding::new(t);
    let id = 181;
    let report = |b: &PortalBinding, key, rec| format!("{:?}", b.script_object_mode(key, rec));
    assert!(b.on_event(&assign(id, 366, 100, 101, 0, 0), Some(92)));
    let key = b.script_key(UNIT_OBJECT, id).unwrap();
    assert_eq!(report(&b, key, 366), "0");
    assert!(b.on_frame(&mode_frame(id, 1)));
    assert!(b.advance_at(std::time::Instant::now() + std::time::Duration::from_secs(1)));
    assert_eq!(b.press(key), Some((UNIT_OBJECT, id)));
    assert_eq!(report(&b, key, 366), "1", "animation advanced locally");
    let mut state = mode_frame_with_targetable(id, 0, 2);
    state[6] = 3;
    assert!(b.on_frame(&state));
    assert_eq!(report(&b, key, 366), "2");
    assert_eq!(report(&b, key, 74), "unknown");

    // A type-5 warp and type-2 stairs can both be offered with this GUID.
    assert!(b.on_frame(&warp_frame(id, 0, 110, 110)));
    let warp = b.script_key(UNIT_WARP, id).unwrap();
    assert_eq!(report(&b, warp, 366), "unknown(warp)");
    assert_eq!(report(&b, key, 366), "2");
    assert_eq!(b.press(warp), Some((UNIT_WARP, id)));
    assert_eq!(b.press(key), Some((UNIT_OBJECT, id)));
    assert!(b.on_event(&assign(id, 366, 100, 101, 2, 0), Some(92)));
    assert_eq!(report(&b, key, 366), "unknown", "stale generation");
    assert_eq!(report(&b, b.script_key(UNIT_OBJECT, id).unwrap(), 366), "2");
}

#[test]
fn travincal_landing_keeps_the_landmark_separate_from_clicks() {
    let mut b = travincal_binding();
    let landing = |b: &PortalBinding| b.script_return_warp_landing(83, 100, (101, 102));
    let landmark = b.script_key(UNIT_WARP, 1).unwrap();
    assert_eq!(landing(&b), Some(("assigned warp 64 to 100".into(), 2)));
    assert!(b.pickables().is_empty());
    assert!(b.on_event(&assign(7, 386, 100, 101, 0, 0), Some(83)));
    let stairs = b.script_key(UNIT_OBJECT, 7).unwrap();
    assert_eq!(b.press(stairs), None);
    assert!(b.on_frame(&mode_frame(7, 2)));
    assert_eq!(landing(&b), Some(("assigned warp 64 to 100".into(), 2)));
    assert!(b.script_warps().is_empty());
    assert_eq!(b.pickables().iter().map(|p| p.key).collect::<Vec<_>>(), [stairs]);
    assert_eq!(b.frame().regions.iter().map(|r| r.key).collect::<Vec<_>>(), [stairs]);
    assert_eq!(b.press(landmark), None);
    assert_eq!(b.press(stairs), Some((UNIT_OBJECT, 7)));

    let (room, _) = d2_gs::d2gs::decode_world_typed(&room_frame(true, 40, 40, 100)).unwrap().unwrap();
    b.on_event(&room, Some(100));
    assert!(b.on_frame(&warp_frame(2, 66, 200, 200)));
    assert_eq!(b.press(b.script_key(UNIT_WARP, 2).unwrap()), Some((UNIT_WARP, 2)));
    assert_eq!(b.script_return_warp_landing(100, 83, (200, 206)), Some(("warp to 83".into(), 6)));
    assert_eq!(landing(&b), Some(("assigned warp 64 to 100".into(), 2)));
}

#[test]
fn travincal_landing_requires_consistent_ownership_and_destination() {
    let mut b = travincal_binding();
    b.on_event(&assign(7, 386, 100, 101, 2, 0), Some(83));
    let found = |b: &PortalBinding| b.script_return_warp_landing(83, 100, (100, 101)).is_some();
    let room = Some((20, 20, 83));
    let base = LiveWarp { plan_level: None, room, dest: None, ..b.warps[&1] };
    for (plan_level, room, dest, expected) in [
        (None, room, None, true), // Room and Warp/Vis alone suffice.
        (Some(83), None, None, true),
        (Some(83), room, Some(100), true),
        (None, None, Some(100), false), // The hero's level cannot supply ownership.
        (Some(82), None, Some(100), false),
        (None, Some((20, 20, 82)), Some(100), false),
        (Some(83), Some((20, 20, 82)), Some(100), false),
        (Some(82), room, Some(100), false),
        (Some(83), room, Some(99), false),
    ] {
        b.warps.insert(1, LiveWarp { plan_level, room, dest, ..base });
        assert_eq!(found(&b), expected, "{plan_level:?} {room:?} {dest:?}");
    }
    b.warps.insert(1, base);
    b.rooms.insert((20, 20, 82));
    assert!(!found(&b), "two levels revealed at the same room origin");
    b.rooms.remove(&(20, 20, 82));
    assert_eq!(b.script_return_warp_landing(82, 100, (100, 101)), None);
    assert_eq!(b.script_return_warp_landing(83, 99, (100, 101)), None);
    for (vis, plan, expected) in [
        (Some(0), None, false), (Some(0), Some(100), false), (Some(99), None, false), (Some(99), Some(100), false),
        (None, None, false), (None, Some(100), warp_vis_dest_on()),
    ] {
        let row = Arc::make_mut(b.tables.as_mut().unwrap()).levels.get_mut(&83).unwrap();
        row.warp[0] = if vis.is_some() { 64 } else { -1 };
        row.vis[0] = vis.unwrap_or_default();
        b.warps.get_mut(&1).unwrap().dest = plan;
        assert_eq!(found(&b), expected, "Vis={vis:?} plan={plan:?}");
    }
    let mut b = travincal_binding();
    let row = Arc::make_mut(b.tables.as_mut().unwrap()).levels.get_mut(&83).unwrap();
    row.warp[1] = 64;
    row.vis[1] = 99;
    assert!(!found(&b), "conflicting Warp/Vis slots");
    let mut b = travincal_binding();
    Arc::make_mut(b.tables.as_mut().unwrap()).warps.remove(&64);
    assert!(!found(&b));
}

#[test]
fn travincal_landing_uses_only_current_assignments_and_preserves_offered_priority() {
    let mut b = travincal_binding();
    let landing = |b: &PortalBinding| b.script_return_warp_landing(83, 100, (100, 100));
    assert!(b.on_frame(&warp_frame(1, 64, 115, 115)));
    assert_eq!(landing(&b), Some(("assigned warp 64 to 100".into(), 15)));
    assert!(b.on_frame(&warp_frame(2, 64, 114, 110)));
    assert_eq!(landing(&b), Some(("assigned warp 64 to 100".into(), 14)));
    let row = Arc::make_mut(b.tables.as_mut().unwrap()).levels.get_mut(&83).unwrap();
    row.warp[1] = 9;
    row.vis[1] = 100;
    row.warp[2] = 0;
    row.vis[2] = 100;
    assert!(b.on_frame(&warp_frame(3, 0, 120, 100)));
    assert_eq!(landing(&b), Some(("warp to 100".into(), 20)));
    assert!(b.on_frame(&[0x0a, UNIT_WARP, 3, 0, 0, 0]));
    assert!(b.on_frame(&warp_frame(1, 9, 100, 100)));
    assert!(b.on_frame(&[0x0a, UNIT_WARP, 2, 0, 0, 0]));
    b.on_event(&assign(7, 386, 100, 100, 2, 0), Some(83));
    assert_eq!(landing(&b), None, "another noninteractive class and open stairs cannot substitute");
    assert!(b.on_frame(&[0x0a, UNIT_WARP, 1, 0, 0, 0]));
    assert_eq!(landing(&b), None, "stairs and table entries alone do not prove a live landmark");
    assert!(b.on_frame(&warp_frame(1, 64, 100, 100)));
    assert_eq!(landing(&b), Some(("assigned warp 64 to 100".into(), 0)));
    assert!(b.on_event(&WorldEvent::UnloadComplete, Some(83)));
    assert_eq!(landing(&b), None);
}

/// A room hint can supply a warp label. Retirement follows the typed unit lifetime.
#[test]
fn portal_warps_keep_labels_and_wait_for_exact_typed_removal() {
    let mut t = tables();
    t.parse_lvlwarp("Name	Id	SelectX	SelectY	SelectDX	SelectDY	ExitWalkX	ExitWalkY	NoInteract
Cliff L	0	-90	-100	90	110	1	1	0
Cave Up	4	-60	-80	60	80	1	1	0
").unwrap();
    let mut b = PortalBinding::new(t);
    b.on_event(&WorldEvent::UnloadComplete, Some(2));
    let event = |bytes: &[u8]| {
        let (event, used) = d2_gs::d2gs::decode_world_typed(bytes).unwrap().unwrap();
        assert_eq!(used, bytes.len());
        event
    };
    let room = |add, x, y, level| event(&room_frame(add, x, y, level));
    b.on_event(&room(true, 1000, 1020, 2), Some(2));
    assert!(b.on_frame(&warp_frame(0x44, 0, 5000, 5100)));
    b.on_event(&assign(0x70, 1, 5005, 5105, 0, 1), Some(2));
    b.on_event(&room(true, 900, 900, 8), Some(2));
    assert!(b.on_frame(&warp_frame(0x46, 4, 4510, 4510)));
    // The player is still in level 2: the Den exit warp takes level 8 from its room.
    let f = b.frame();
    let label = |id: u32| f.regions.iter().find(|r| r.key.guid == id && r.warp).and_then(|r| r.label.clone()).map(|l| l.1);
    assert_eq!(label(0x44).as_deref(), Some("To The Den of Evil"));
    assert_eq!(label(0x46).as_deref(), Some("To The Blood Moor"));
    let mut dest: Vec<(u32, Option<u16>)> = b.script_warps().into_iter().map(|w| (w.0, w.1)).collect();
    dest.sort();
    assert_eq!(dest, [(0x44, Some(8)), (0x46, Some(2))]);
    b.take_commands();
    let same_origin = (1000, 1020, 3);
    b.on_event(&room(true, 1000, 1020, 3), Some(2));
    assert!(b.on_event(&room(false, 1000, 1020, 2), Some(2)));
    assert!(b.rooms.contains(&same_origin));
    assert_eq!(b.last_room, Some(same_origin));
    assert!(b.take_commands().is_empty(), "room keys cannot remove object instances");
    let warp = b.pickables().into_iter().find(|p| p.key.guid == 0x44).unwrap().key;
    let object = b.pickables().into_iter().find(|p| p.key.guid == 0x70).unwrap().key;
    assert_eq!(b.press(warp), Some((UNIT_WARP, 0x44)));
    assert_eq!(b.press(object), Some((UNIT_OBJECT, 0x70)));
    assert!(!b.on_event(&room(false, 1000, 1020, 2), Some(2)), "duplicate room remove changes nothing");

    let remove = |kind, id| event(&[0x0a, kind, id, 0, 0, 0]);
    b.on_event(&remove(0, 0x44), Some(2));
    assert!(b.press(warp).is_some(), "equal GUID in the roster namespace");
    b.on_event(&remove(UNIT_WARP, 0x44), Some(2));
    assert_eq!(b.script_warps().iter().map(|w| w.0).collect::<Vec<_>>(), [0x46]);
    assert!(b.press(warp).is_none());
    assert!(b.press(object).is_some());
    b.on_event(&remove(UNIT_OBJECT, 0x70), Some(2));
    assert!(matches!(b.take_commands()[..], [ObjectCommand::Despawn { key }] if key == object));

    b.on_event(&room(true, 1000, 1020, 2), Some(2));
    b.on_frame(&warp_frame(0x44, 0, 5000, 5100));
    b.on_event(&assign(0x70, 1, 5005, 5105, 0, 1), Some(2));
    assert!(b.press(warp).is_none() && b.press(object).is_none(), "old generations cannot revive");
    assert_eq!(b.pickables().len(), 3);
}

/// Round 1314 (item 2): S2C 0x4D on a shrine object plays its code's activation sound on the activating player.
#[test]
fn portal_shrine_activation_plays_the_code_sound_on_the_player() {
    let mut b = PortalBinding::new(tables());
    b.on_event(&WorldEvent::UnloadComplete, Some(2));
    b.on_event(&assign(0x70, 1, 5005, 5105, 0, 1), Some(2));
    let mut f = vec![0x4D, UNIT_OBJECT];
    f.extend_from_slice(&0x70u32.to_le_bytes());
    f.extend_from_slice(&7u32.to_le_bytes());
    f.push(1);
    f.extend_from_slice(&[0; 6]);
    assert!(b.on_frame(&f));
    assert_eq!(b.take_sounds(), vec![PortalSound { sound: "shrine_refill", emitter: [5005., 5105.], player: Some(7) }]);
    // For an unindexed shrine, use the code in raw[10] and play at the activating player
    // without an emitter position.
    f[2] = 0x71;
    assert!(b.on_frame(&f), "an unknown object plays the frame's shrine code");
    assert_eq!(b.take_sounds(), vec![PortalSound { sound: "shrine_refill", emitter: [0., 0.], player: Some(7) }]);
    f[10] = 0;
    assert!(!b.on_frame(&f), "code 0 has no sound: nothing plays");
    assert!(b.take_sounds().is_empty());
    assert_eq!(SHRINE_SOUNDS[15], Some("shrine_experience"));
    assert_eq!(SHRINE_SOUNDS[22], Some("shrine_poison"));
}

/// the measured HD label offset is switchable, and a LitVersion warp reports its highlighted tiles on
/// hover (the source swap; the HD form is UNRESOLVED).
#[test]
fn portal_label_offset_and_lit_hover() {
    let mut t = Tables::default();
    t.parse_lvlwarp("Name\tId\tSelectX\tSelectY\tSelectDX\tSelectDY\tNoInteract\tLitVersion\tTiles\r\nCave Down\t5\t-25\t-75\t80\t100\t0\t1\t2\r\nCrypt\t6\t-90\t-110\t110\t140\t0\t0\t2\r\n").unwrap();
    assert_eq!(t.warps[&5].lit_tiles, Some(2));
    assert_eq!(t.warps[&6].lit_tiles, None);
    assert_eq!(WARP_LABEL_HD_OFFSET, [23.0, -10.5]);
    let mut b = PortalBinding::new(tables());
    b.on_event(&WorldEvent::ActLoaded { act: 0, area: 2, seed: 0 }, Some(2));
    b.on_frame(&warp_frame(0x44, 0, 5000, 5100));
    b.label_offset = [0.0; 2];
    let classic = b.frame().regions[0].label.clone().unwrap().0;
    b.label_offset = WARP_LABEL_HD_OFFSET;
    let f = b.frame();
    let hd = f.regions[0].label.clone().unwrap().0;
    assert_eq!(classic, [-45.0, -45.0]);
    assert_eq!(hd, [-45.0 + 23.0, -45.0 - 10.5]);
    // The fixture's LvlWarp 0 row has no LitVersion column: no highlight.
    assert_eq!(lit_hover(&f, f.regions[0].key), None);
    let mut lit = f.clone();
    lit.regions[0].lit = Some(2);
    assert_eq!(lit_hover(&lit, lit.regions[0].key), Some((lit.regions[0].key, 2)));
}

/// a door row for the binding (shape of `door_state_tests::row`).
fn door_row(record: u16) -> crate::door_state::DoorRow {
    crate::door_state::DoorRow {
        record,
        frames: [1; 8],
        delta: [256; 8],
        start: [0; 8],
        has_collision: [true, true, false, true, false, false, true, false],
        blocks_light: [true; 8],
        selectable: [true, false, true, false, false, false, false, false],
        size: [2, 2],
        name_offset: -60,
        blocks_vis: false,
        block_missile: false,
    }
}

fn mode_frame_with_targetable(id: u32, targetable: u8, mode: u32) -> Vec<u8> {
    let mut f = mode_frame(id, mode);
    f[7] = targetable;
    f
}

#[test]
fn portal_door_mode_sound_and_label_through_the_binding() {
    let mut t = tables();
    t.door_rows.insert(15, door_row(15));
    t.add_strings(br#"[{"id":3225,"Key":"Door","enUS":"Closed Door"},{"id":3227,"Key":"ODoor","enUS":"Open Door"}]"#, "enUS").unwrap();
    let mut b = PortalBinding::new(t);
    assert!(b.on_event(&assign(40, 15, 500, 600, 0, 0), Some(2)), "a door record is tracked");
    assert!(b.take_commands().is_empty(), "door_pick spawns the door");
    assert!(b.take_sounds().is_empty());
    let label = |b: &PortalBinding| b.frame().regions.into_iter().find(|r| r.key.guid == 40).map(|r| (r.any_generation, r.label));
    assert_eq!(label(&b), Some((true, Some(([0.0, -60.0], "Closed Door".to_owned())))));
    assert!(b.on_frame(&mode_frame_with_targetable(40, 1, 2)));
    assert_eq!(b.doors().mode(40), Some(2));
    assert_eq!(b.take_sounds(), vec![PortalSound { sound: "object_door_wood_open", emitter: [500., 600.], player: None }]);
    assert_eq!(label(&b), Some((true, Some(([0.0, -60.0], "Open Door".to_owned())))));
    let unit = UnitRef { unit_type: UNIT_OBJECT, id: ServerUnitId(40) };
    assert!(b.on_event(&WorldEvent::Monster(MonsterPacket::Removed { unit }), Some(2)));
    assert_eq!(b.doors().mode(40), None);
    assert!(label(&b).is_none());
}

/// a door's modes reach the host's object mode input under door_pick's key: its spawn mode, the
/// server's 0x0E, and nothing after its despawn.
#[cfg(feature = "world")]
#[test]
fn door_modes_reach_the_host_under_the_door_key() {
    use d2r_render::object_pick::actors::door_anim::{fed, door_mode};
    let mut t = tables();
    t.door_rows.insert(15, door_row(15));
    let mut b = PortalBinding::new(t);
    assert!(b.on_event(&assign(41, 15, 500, 600, 0, 0), Some(2)));
    let key = ObjectKey { guid: 41, generation: 1_000_007 };
    let sk = key.supplier_key().unwrap();
    assert_eq!(door_mode(sk), None, "no key before door_pick spawns it");
    b.note_door_commands(&[ObjectCommand::Spawn { key, subtile: [500., 600.], mode: 0, record: 15, definition: "d.json".into() }]);
    assert_eq!(door_mode(sk), Some(0), "its spawn mode");
    assert_eq!(fed(sk), 1, "fed once at the spawn");
    assert!(b.on_frame(&mode_frame_with_targetable(41, 1, 2)));
    assert_eq!(door_mode(sk), Some(2), "the server's 0x0E door mode");
    assert_eq!(fed(sk), 2, "one feed per mode change (one-frame transition)");
    b.advance();
    b.note_door_commands(&[]);
    assert_eq!((door_mode(sk), fed(sk)), (Some(2), 2), "an unchanged mode is not fed again");
    b.note_door_commands(&[ObjectCommand::Despawn { key }]);
    assert!(b.on_frame(&mode_frame_with_targetable(41, 1, 0)));
    assert_eq!(door_mode(sk), Some(2), "a despawned key gets no more modes");
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/_hook_portal_pick_tests.rs"));

/// Seam of client/wire and client/door: with `defer_doors` the door's
/// modes reach the host from portal_pick / door_state only, once at its spawn and once per shown change;
/// a container stays with door_pick and gets one feed per 0x0E.
#[cfg(feature = "world")]
#[test]
fn door_door_driven_once_container_by_door_pick() {
    use crate::door_pick::{door_definitions, DoorBinding};
    use d2r_render::object_pick::actors::door_anim::{fed, door_mode};
    use d2_gs::skill_casts::CastPacket;
    // objects.txt records 0..=15: record 15 a door (Selectable 1,0,1,0,...), the others plain objects.
    let mut objects = String::from("Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor");
    let mut index = String::from("{");
    for i in 0..16u16 {
        let door = i == 15;
        let sel = if door { "1\t0\t1\t0\t1\t1\t1\t1" } else { "0\t0\t0\t0\t0\t0\t0\t0" };
        objects.push_str(&format!("\r\nObj{i}\tobj\t{i}\tzz\t{sel}\t1\t1\t0\t0\t{}", u8::from(door)));
        index.push_str(&format!("\n  \"obj{i}\": {{ \"asset_path\": \"{}\" }},", if door { "doors" } else { "dummy" }));
    }
    index.push_str("\n}");
    let mut defs = door_definitions(&objects, &index).unwrap();
    assert_eq!(defs.keys().copied().collect::<Vec<_>>(), [15]);
    let mut chest = defs[&15].clone();
    chest.door = false;
    defs.insert(0, chest);
    let mut wire = DoorBinding::new(defs);
    wire.defer_doors(true);
    let mut t = tables();
    t.door_rows.insert(15, door_row(15));
    let mut portal = PortalBinding::new(t);
    let state = |guid: u32, mode: u32| WorldEvent::Cast(CastPacket::ObjectState { unit_type: UNIT_OBJECT, unit_id: guid, message: 3, targetable: true, anim_mode: mode });
    // Spawn (0x51): the door at mode 0, a chest at mode 0. Both bindings see every message.
    let (door, chest) = (4319, 4350);
    for e in [assign(door, 15, 500, 600, 0, 0), assign(chest, 0, 510, 600, 0, 0)] {
        wire.on_event(&e);
        portal.on_event(&e, Some(2));
    }
    let commands = wire.take_commands();
    let key = |g: u32| commands.iter().find_map(|c| match c { ObjectCommand::Spawn { key, .. } if key.guid == g => Some(*key), _ => None }).unwrap();
    let (dk, ck) = (key(door).supplier_key().unwrap(), key(chest).supplier_key().unwrap());
    assert_eq!(fed(dk), 0, "no 0x51 feed from door_pick for a deferred door");
    portal.note_door_commands(&commands);
    assert_eq!((door_mode(dk), fed(dk)), (Some(0), 1), "the door is fed once at its spawn");
    let chest0 = fed(ck);
    assert_eq!(door_mode(ck), Some(0), "the chest's 0x51 mode from door_pick");
    // The door's 0x0E (Opened): one feed, from door_state.
    wire.on_event(&state(door, 2));
    assert!(portal.on_frame(&mode_frame_with_targetable(door, 1, 2)));
    portal.advance();
    portal.note_door_commands(&[]);
    assert_eq!((door_mode(dk), fed(dk)), (Some(2), 2), "one feed per shown door mode change");
    assert_eq!(fed(ck), chest0, "a door message does not feed the chest");
    // The chest's 0x0E: one feed each, from door_pick only.
    for (n, mode) in [(1, 1u32), (2, 2)] {
        wire.on_event(&state(chest, mode));
        portal.on_frame(&mode_frame_with_targetable(chest, 1, mode));
        portal.note_door_commands(&[]);
        assert_eq!((door_mode(ck), fed(ck)), (Some(mode as u8), chest0 + n), "a chest's feed rises by one per 0x0E");
    }
    assert_eq!(fed(dk), 2, "the chest's messages do not feed the door");
}

#[test]
fn portal_town_portal_loop_follows_the_state_machine_modes() {
    let mut t = tables();
    let mut def = t.objects.remove(&2).unwrap();
    def.record = 59;
    def.mode_audio[1] = Some("player_townportal_loop_hd".to_owned());
    def.mode_audio[2] = Some("player_townportal_loop_hd".to_owned());
    t.objects.insert(59, def);
    let mut b = PortalBinding::new(t);
    b.on_event(&assign(50, 59, 300, 400, 0, 0), Some(2));
    assert!(b.loops.is_empty(), "mode 0 (Neutral) has no audioId");
    b.on_frame(&mode_frame(50, 1));
    assert_eq!(b.loops.get(&50).map(|l| (l.sound.as_str(), l.at)), Some(("player_townportal_loop_hd", [300., 400.])));
    b.loops.get_mut(&50).unwrap().voice = Some((77, "m".into(), "p".into()));
    b.on_frame(&mode_frame(50, 2));
    assert_eq!(b.loops[&50].voice.as_ref().map(|v| v.0), Some(77), "the same audioId keeps its voice");
    assert!(b.stopped.is_empty());
    let unit = UnitRef { unit_type: UNIT_OBJECT, id: ServerUnitId(50) };
    b.on_event(&WorldEvent::Monster(MonsterPacket::Removed { unit }), Some(2));
    assert!(b.loops.is_empty());
    assert_eq!(b.stopped, [77], "removal stops the voice (its Fade Out)");
}

/// A shrine's Neutral state sound starts at its assignment in view (mode 0) and stops
/// (its Fade Out) when the shrine is operated; the switch reads `0` as off only.
#[test]
fn shrine_idle_sound_plays_in_neutral_and_stops_when_operated() {
    let mut t = tables();
    assert_eq!(t.objects[&1].kind, ObjectKind::Shrine);
    t.objects.get_mut(&1).unwrap().mode_audio[0] = Some("shrine_idle_hd".to_owned());
    let mut b = PortalBinding::new(t);
    b.on_event(&assign(51, 1, 310, 410, 0, 0), Some(2));
    assert_eq!(b.loops.get(&51).map(|l| (l.sound.as_str(), l.at)), Some(("shrine_idle_hd", [310., 410.])));
    b.loops.get_mut(&51).unwrap().voice = Some((78, "shrine_idle_hd".into(), "p".into()));
    b.on_frame(&mode_frame(51, 2));
    assert!(b.loops.is_empty(), "Opened has no audioId");
    assert_eq!(b.stopped, [78]);
    assert!(super::shrine_idle_on(None) && super::shrine_idle_on(Some("1")) && !super::shrine_idle_on(Some("0")));
}

#[test]
fn waypoint_opened_waypoint_queues_fire_loop_and_stops_on_close() {
    let mut b = PortalBinding::new(tables());
    b.sync_waypoint_loops(&[(99, [420.0, 510.0])]);
    assert_eq!(
        b.waypoint_loops.get(&99).map(|l| (l.sound.as_str(), l.at)),
        Some(("object_waypoint_fire_loop", [420.0, 510.0]))
    );
    b.waypoint_loops.get_mut(&99).unwrap().voice = Some((88, "object_waypoint_fire_loop".into(), "p".into()));
    b.sync_waypoint_loops(&[]);
    assert!(b.waypoint_loops.is_empty());
    assert_eq!(b.stopped, [88]);
}

#[test]
fn portal_installed_doors_stairs_and_loops() {
    let files = d2r_assets::gamefiles::require();
    let _ = files;
    let t = Tables::from_active().expect("installed tables");
    let doors: Vec<u16> = t.door_rows.keys().copied().collect();
    eprintln!("installed IsDoor records: {doors:?}");
    for (r, row) in &t.door_rows {
        let sound = (0..8).filter_map(|m| crate::door_state::mode_sound(*r, m)).count();
        eprintln!("  door {r}: FrameCnt1 {} FrameCnt3 {} Delta1 {} Delta3 {} size {:?} NameOffset {} sounds {sound}", row.frames[1], row.frames[3], row.delta[1], row.delta[3], row.size, row.name_offset);
        assert!(sound > 0, "door record {r} has a classic sound table");
    }
    assert!(doors.contains(&13) && doors.contains(&15) && doors.contains(&229), "{doors:?}");
    for r in [74, 194, 195, 366, 386] {
        assert_eq!(t.objects.get(&r).map(|d| d.kind), Some(ObjectKind::Stairs), "record {r}");
    }
    assert!(t.objects[&194].open_warp && !t.objects[&366].open_warp);
    assert_eq!(t.key_text("Door").as_deref(), Some("Closed Door"));
    assert_eq!(t.key_text("ODoor").as_deref(), Some("Open Door"));
    eprintln!("stairs names: 74 {:?}, 194 {:?}, 366 {:?}", t.key_text(&t.objects[&74].name_key), t.key_text(&t.objects[&194].name_key), t.key_text(&t.objects[&366].name_key));
    for r in [59, 60] {
        eprintln!("  record {r} mode audio {:?}", t.objects[&r].mode_audio);
    }
    // TownPortal: Operating and Opened loop the town portal; PermanentPortal (its own state machine): Opened only.
    let a = |r: u16| t.objects[&r].mode_audio.clone().map(|x| x.unwrap_or_default());
    let s = |x: &str| x.to_owned();
    assert_eq!(a(59)[..3], [s(""), s("player_townportal_loop_hd"), s("player_townportal_loop_hd")]);
    assert_eq!(a(60)[..3], [s(""), s(""), s("object_mephisto_portal_hd")]);
    // The shrines' Neutral state sound (installed state machines).
    let idle: Vec<(u16, String)> = t.objects.values().filter(|d| d.kind == ObjectKind::Shrine)
        .filter_map(|d| d.mode_audio[0].clone().map(|x| (d.record, x))).collect();
    eprintln!("shrine Neutral sounds: {} records {idle:?}", idle.len());
    assert!(idle.iter().any(|(_, x)| x == "shrine_idle_hd"), "{idle:?}");
    assert!(idle.iter().all(|(_, x)| x == "shrine_idle_hd" || x == "shrine_idle_fire_hd"), "{idle:?}");
}

#[test]
fn portal_wells_and_cairn_stones_admitted_with_names_and_modes() {
    let mut objects = String::from("Class\tName");
    for m in 0..8 {
        objects.push_str(&format!("\tSelectable{m}"));
    }
    objects.push_str("\tSubClass\tOperateFn\tNameOffset\tCollisionSubst\tLeft\tTop\tWidth\tHeight\tFrameCnt1\tFrameDelta1\tCycleAnim1\tIsDoor");
    // Record 0: Act I Well (OperateFn = 22, SubClass = 0 — NOT SubClass & 2).
    objects.push_str("\r\nFountain1\tWell\t1\t0\t0\t0\t0\t0\t0\t0\t0\t22\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    // Record 1: Cairn Stone (OperateFn = 9).
    objects.push_str("\r\nStoneAlpha\tCairn Stone\t1\t0\t0\t0\t0\t0\t0\t0\t0\t9\t-100\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    let index = "{\n  \"fountain_1\": { \"asset_path\": \"shrines_other\" },\n  \"stone_alpha\": { \"asset_path\": \"env_stone\" }\n}";
    let mut t = Tables::default();
    t.parse_objects(&objects, index).unwrap();
    let strings = r#"[{"id":1,"Key":"Well","enUS":"Well"},{"id":2,"Key":"Cairn Stone","enUS":"Cairn Stone"}]"#;
    t.add_strings(strings.as_bytes(), "enUS").unwrap();
    assert_eq!(t.objects[&0].kind, ObjectKind::Well);
    assert_eq!(t.objects[&0].path.as_deref(), Some("data/hd/objects/shrines_other/fountain_1.json"));
    assert_eq!(t.objects[&1].kind, ObjectKind::CairnStone);
    assert_eq!(t.objects[&1].path.as_deref(), Some("data/hd/objects/env_stone/stone_alpha.json"));

    let mut b = PortalBinding::new(t);
    b.on_event(&assign(101, 0, 500, 600, 0, 0), Some(3));
    b.on_event(&assign(102, 1, 700, 800, 2, 0), Some(4));
    let cmds = b.take_commands();
    assert_eq!(cmds.len(), 2, "both well and cairn stone must spawn on host");
    let well_key = match &cmds[0] {
        ObjectCommand::Spawn { key, record: 0, mode: 0, .. } => *key,
        other => panic!("{other:?}"),
    };
    let stone_key = match &cmds[1] {
        ObjectCommand::Spawn { key, record: 1, mode: 2, .. } => *key,
        other => panic!("{other:?}"),
    };
    assert_eq!(b.press(well_key), Some((UNIT_OBJECT, 101)));
    assert_eq!(b.press(stone_key), None, "opened cairn stone has Selectable2 = 0");
    let frame = b.frame();
    assert_eq!(frame.regions.iter().find(|r| r.key == well_key).and_then(|r| r.label.as_ref()).map(|l| l.1.as_str()), Some("Well"));
    // Cairn Stone in mode 0 (Neutral) is selectable and shows "Cairn Stone".
    b.on_event(&assign(103, 1, 710, 810, 0, 0), Some(4));
    let stone0 = match b.take_commands().as_slice() {
        [ObjectCommand::Spawn { key, record: 1, mode: 0, .. }] => *key,
        other => panic!("{other:?}"),
    };
    assert_eq!(b.press(stone0), Some((UNIT_OBJECT, 103)));
    let frame = b.frame();
    assert_eq!(frame.regions.iter().find(|r| r.key == stone0).and_then(|r| r.label.as_ref()).map(|l| l.1.as_str()), Some("Cairn Stone"));
}

#[test]
fn cairn_stone_loops_stop_when_silenced_or_red_portal_opens() {
    let mut t = Tables::default();
    let mut stone_audio: [Option<String>; 8] = Default::default();
    stone_audio[2] = Some("cairn_stone_1".into());
    t.objects.insert(
        17,
        ObjectDef {
            record: 17,
            kind: ObjectKind::CairnStone,
            name_key: "Cairn Stone".into(),
            path: Some("data/hd/objects/env_stone/stone_alpha.json".into()),
            selectable: [true, false, false, false, false, false, false, false],
            name_offset: -100,
            collision_box: None,
            operate_ms: None,
            open_warp: false,
            automap: 0,
            mode_audio: stone_audio,
        },
    );
    let mut portal_audio: [Option<String>; 8] = Default::default();
    portal_audio[1] = Some("player_townportal_loop_hd".into());
    portal_audio[2] = Some("player_townportal_loop_hd".into());
    t.objects.insert(
        60,
        ObjectDef {
            record: 60,
            kind: ObjectKind::Portal,
            name_key: "Portal".into(),
            path: Some("data/hd/objects/vfx_only/portal_permanent.json".into()),
            selectable: [false, false, true, false, false, false, false, false],
            name_offset: -100,
            collision_box: None,
            operate_ms: None,
            open_warp: false,
            automap: 0,
            mode_audio: portal_audio,
        },
    );

    let mut b = PortalBinding::new(t);
    b.on_event(&assign(201, 17, 700, 800, 2, 0), Some(4));
    assert_eq!(b.loop_sound(201), Some("cairn_stone_1"));

    // Storm onset silences stone glow loops cleanly.
    b.set_cairn_stones_silenced(true);
    assert_eq!(b.loop_sound(201), None);

    // Act unload resets the silence flag; returning to an already-open Tristram Red Portal (record 60)
    // automatically suppresses Cairn stone loops while keeping the Red Portal's own loop active.
    b.on_event(&WorldEvent::UnloadComplete, None);
    b.on_event(&assign(201, 17, 700, 800, 2, 0), Some(4));
    assert_eq!(b.loop_sound(201), Some("cairn_stone_1"));
    b.on_event(&assign(202, 60, 705, 805, 2, 38), Some(4));
    assert_eq!(b.loop_sound(201), None);
    assert_eq!(b.loop_sound(202), Some("player_townportal_loop_hd"));
}

#[test]
fn portal_scripted_quest_objects_and_non_overlapping_wells() {
    let mut objects = String::from("Class\tName");
    for m in 0..8 {
        objects.push_str(&format!("\tSelectable{m}"));
    }
    objects.push_str("\tSubClass\tOperateFn\tNameOffset\tCollisionSubst\tLeft\tTop\tWidth\tHeight\tFrameCnt1\tFrameDelta1\tCycleAnim1\tIsDoor");
    // Record 0: SubClass 32 well (owned by door_pick, must NOT duplicate in portal_pick).
    objects.push_str("\r\nWellSub32\tWell\t1\t0\t0\t0\t0\t0\t0\t0\t32\t22\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    // Record 1: Gibbet (OperateFn = 10).
    objects.push_str("\r\nGibbet\tGibbet\t1\t0\t0\t0\t0\t0\t0\t0\t0\t10\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    // Record 2: Hellforge (OperateFn = 49).
    objects.push_str("\r\nHellforge\tHellforge\t1\t0\t1\t0\t0\t0\t0\t0\t0\t49\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    // Record 3: Compelling Orb (OperateFn = 53).
    objects.push_str("\r\nCompellingOrb\tcompellingorb\t1\t0\t0\t0\t0\t0\t0\t0\t0\t53\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    // Record 4: Act III Sewer Lever (OperateFn = 45).
    objects.push_str("\r\nSewerLever\tsewer lever\t1\t0\t0\t0\t0\t0\t0\t0\t0\t45\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    // Record 5: Duriel's Lair entrance (OperateFn = 43).
    objects.push_str("\r\nDurielLair\tDuriel's Lair\t1\t1\t1\t0\t0\t0\t0\t0\t0\t43\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    let index = "{\n  \"well_32\": { \"asset_path\": \"wells\" },\n  \"gibbet\": { \"asset_path\": \"env_manmade\" },\n  \"soul_stone_forge\": { \"asset_path\": \"env_manmade\" },\n  \"compelling_orb\": { \"asset_path\": \"env_manmade\" },\n  \"beneath_the_city_lever\": { \"asset_path\": \"env_manmade\" },\n  \"duriel_portal\": { \"asset_path\": \"doors\" }\n}";
    let mut t = Tables::default();
    t.parse_objects(&objects, index).unwrap();
    let strings = r#"[{"id":1,"Key":"Gibbet","enUS":"Gibbet"},{"id":2,"Key":"Hellforge","enUS":"Hellforge"},{"id":3,"Key":"compellingorb","enUS":"Compelling Orb"},{"id":4,"Key":"sewer lever","enUS":"Lever"},{"id":5,"Key":"Duriel's Lair","enUS":"Duriel's Lair"}]"#;
    t.add_strings(strings.as_bytes(), "enUS").unwrap();
    assert!(!t.objects.contains_key(&0), "SubClass 32 well stays owned by door_pick only");
    for rec in 1..=5u16 {
        assert_eq!(t.objects[&rec].kind, ObjectKind::QuestObject, "record {rec}");
    }
    let mut b = PortalBinding::new(t);
    b.on_event(&assign(201, 1, 500, 600, 0, 0), Some(38));
    b.on_event(&assign(202, 2, 510, 610, 0, 0), Some(107));
    b.on_event(&assign(203, 3, 520, 620, 0, 0), Some(83));
    b.on_event(&assign(204, 4, 530, 630, 0, 0), Some(92));
    b.on_event(&assign(205, 5, 540, 640, 2, 0), Some(66));
    let cmds = b.take_commands();
    assert_eq!(cmds.len(), 5);
    let keys: Vec<ObjectKey> = cmds.iter().map(|c| match c { ObjectCommand::Spawn { key, .. } => *key, o => panic!("{o:?}") }).collect();
    for (i, &k) in keys.iter().enumerate() {
        assert_eq!(b.press(k), Some((UNIT_OBJECT, 201 + i as u32)));
    }
    let frame = b.frame();
    let label_of = |k: ObjectKey| frame.regions.iter().find(|r| r.key == k).and_then(|r| r.label.as_ref()).map(|l| l.1.as_str());
    assert_eq!(label_of(keys[0]), Some("Gibbet"));
    assert_eq!(label_of(keys[1]), Some("Hellforge"));
    assert_eq!(label_of(keys[2]), Some("Compelling Orb"));
    assert_eq!(label_of(keys[3]), Some("Lever"));
    assert_eq!(label_of(keys[4]), Some("Duriel's Lair"));
}

/// Act V split-direction `lvlwarp.txt` rows (`Id = 71, 73, 74, 81, 82`, `Direction = l` vs `r`)
/// must preserve both directions instead of overwriting `l` with `r` (which shifted left-facing Worldstone Keep and
/// Ice Caves stairway pick boxes 50 classic pixels = 112+ HD pixels to the right).
#[test]
fn act5_split_direction_warp_pick_boxes_preserve_left_and_right() {
    let lvlwarp = concat!(
        "Name\tId\tSelectX\tSelectY\tSelectDX\tSelectDY\tExitWalkX\tExitWalkY\tOffsetX\tOffsetY\tLitVersion\tTiles\tNoInteract\tDirection\tUniqueId\r\n",
        "Act 1 Catacombs Down\t18\t-60\t-80\t210\t110\t0\t0\t-1\t3\t1\t2\t0\tb\t18\r\n",
        "Act 5 Ice Caves Down L\t74\t-60\t-110\t90\t115\t0\t0\t0\t5\t1\t2\t0\tl\t74\r\n",
        "Act 5 Ice Caves Down R\t74\t-20\t-110\t90\t115\t0\t0\t4\t0\t1\t2\t0\tr\t74\r\n",
        "Act 5 Baal Temple Up L\t81\t-70\t-110\t95\t115\t0\t0\t1\t4\t1\t2\t0\tl\t81\r\n",
        "Act 5 Baal Temple Up R\t81\t-20\t-110\t80\t115\t0\t0\t4\t1\t1\t2\t0\tr\t81\r\n",
        "Act 5 Baal Temple Down L\t82\t-70\t-110\t95\t115\t0\t0\t1\t4\t1\t2\t0\tl\t82\r\n",
        "Act 5 Baal Temple Down R\t82\t-20\t-110\t80\t115\t0\t0\t4\t1\t1\t2\t0\tr\t82\r\n",
    );
    let mut t = Tables::default();
    t.parse_lvlwarp(lvlwarp).unwrap();
    assert!(!t.has_split_dir(18));
    assert!(t.has_split_dir(74));
    assert!(t.has_split_dir(81));
    assert!(t.has_split_dir(82));
    // Exact directional picks:
    assert_eq!(t.warp_row_for_dir(81, Some(b'l')).unwrap().select, [-70, -110, 95, 115]);
    assert_eq!(t.warp_row_for_dir(81, Some(b'r')).unwrap().select, [-20, -110, 80, 115]);
    assert_eq!(t.warp_row_for_dir(74, Some(b'l')).unwrap().select, [-60, -110, 90, 115]);
    assert_eq!(t.warp_row_for_dir(74, Some(b'r')).unwrap().select, [-20, -110, 90, 115]);
    // Fallback when DS1 orientation is unavailable: bounding union covers both left [-70..25] and right [-20..60] -> [-70..60] (width 130).
    assert_eq!(t.warp_row_for_dir(81, None).unwrap().select, [-70, -110, 130, 115]);
    assert_eq!(t.warp_row_for_dir(74, None).unwrap().select, [-60, -110, 130, 115]);
    assert_eq!(t.warp_row_for_dir(18, None).unwrap().select, [-60, -80, 210, 110]);
}

/// Levels where two `levels.txt` `Vis[m]` slots share the same `Warp[m]` class
/// (e.g. Underground Passage 1 -> Stony Field vs Dark Wood, Jail 3 -> Jail 2 vs Inner Cloister, Spider Forest ->
/// Spider Cavern vs Arachnid Lair, Kurast Sewers 1 -> Kurast Bazaar vs Upper Kurast) must resolve each warp's
/// exact destination label from its DS1 `Vis[m]` slot (`dest`) rather than always returning the first slot.
#[test]
fn multi_destination_duplicate_warp_class_disambiguates_labels() {
    let lvlwarp = concat!(
        "Name\tId\tSelectX\tSelectY\tSelectDX\tSelectDY\tLitVersion\tTiles\tNoInteract\tDirection\r\n",
        "Act 1 Cave Up\t4\t-30\t-120\t120\t150\t1\t2\t0\tb\r\n",
        "Act 3 Sewer Up L\t58\t-75\t-110\t100\t150\t1\t2\t0\tb\r\n",
    );
    let levels = concat!(
        "Name\tId\tVis0\tVis1\tVis2\tVis3\tVis4\tVis5\tVis6\tVis7\tWarp0\tWarp1\tWarp2\tWarp3\tWarp4\tWarp5\tWarp6\tWarp7\tLevelName\tLevelWarp\r\n",
        "Act 1 - Wilderness 3\t4\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tStony Field\tTo The Stony Field\r\n",
        "Act 1 - Wilderness 4\t5\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tDark Wood\tTo The Dark Wood\r\n",
        "Act 1 - Cave 3\t10\t4\t5\t0\t0\t0\t0\t0\t0\t4\t4\t-1\t-1\t-1\t-1\t-1\t-1\tUnderground Passage Level 1\tTo Underground Passage Level 1\r\n",
        "Act 3 - Kurast 2\t80\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tKurast Bazaar\tTo Kurast Bazaar\r\n",
        "Act 3 - Kurast 3\t81\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tUpper Kurast\tTo Upper Kurast\r\n",
        "Act 3 - Sewer 1\t92\t80\t80\t81\t81\t0\t0\t0\t0\t58\t59\t58\t59\t-1\t-1\t-1\t-1\tSewers Level 1\tTo Sewers Level 1\r\n",
    );
    let strings = r#"[
        {"id":1,"Key":"To The Stony Field","enUS":"To The Stony Field"},
        {"id":2,"Key":"To The Dark Wood","enUS":"To The Dark Wood"},
        {"id":3,"Key":"To Kurast Bazaar","enUS":"To Kurast Bazaar"},
        {"id":4,"Key":"To Upper Kurast","enUS":"To Upper Kurast"}
    ]"#;
    let mut t = Tables::default();
    t.parse_lvlwarp(lvlwarp).unwrap();
    t.parse_levels(levels).unwrap();
    t.add_strings(strings.as_bytes(), "enUS").unwrap();
    // Legacy level+class lookup always returns the first slot (4 = Stony Field, 80 = Kurast Bazaar).
    assert_eq!(t.warp_destination(10, 4), Some(4));
    assert_eq!(t.warp_destination(92, 58), Some(80));
    // Direct resolved-destination lookup produces the exact second-slot labels (Dark Wood, Upper Kurast).
    assert_eq!(t.warp_label_for_dest(4, None).as_deref(), Some("To The Stony Field"));
    assert_eq!(t.warp_label_for_dest(5, None).as_deref(), Some("To The Dark Wood"));
    assert_eq!(t.warp_label_for_dest(80, None).as_deref(), Some("To Kurast Bazaar"));
    assert_eq!(t.warp_label_for_dest(81, None).as_deref(), Some("To Upper Kurast"));
    // PortalBinding with two warps sharing class 4 in level 10, differentiated by DS1 `dest`:
    let mut b = PortalBinding::new(t);
    b.level = Some(10);
    let k_stony = b.next_warp_key(1);
    let k_dark = b.next_warp_key(2);
    b.warps.insert(1, LiveWarp { key: k_stony, class: 4, subtile: [100.0, 100.0], room: None, plan_level: None, dir: None, pending_level: None, dest: Some(4) });
    b.warps.insert(2, LiveWarp { key: k_dark, class: 4, subtile: [200.0, 200.0], room: None, plan_level: None, dir: None, pending_level: None, dest: Some(5) });
    let frame = b.frame();
    let lbl = |k: ObjectKey| frame.regions.iter().find(|r| r.key == k).and_then(|r| r.label.as_ref()).map(|l| l.1.as_str());
    assert_eq!(lbl(k_stony), Some("To The Stony Field"));
    assert_eq!(lbl(k_dark), Some("To The Dark Wood"));
    // Both carry `LitVersion == 1` (`lit: Some(2)`) so hovering activates the doorway highlight.
    assert_eq!(lit_hover(&frame, k_dark), Some((k_dark, 2)));
}

/// A warp region carries its `lvlwarp.txt` `Name` (the HD room-tile definition the hover light reads), by the DS1
/// side for a split-direction warp.
#[test]
fn warp_region_names_its_roomtile() {
    let lvlwarp = concat!(
        "Name\tId\tSelectX\tSelectY\tSelectDX\tSelectDY\tLitVersion\tTiles\tNoInteract\tDirection\r\n",
        "Act 1 Wilderness to Cave Floor R\t3\t-30\t-120\t120\t150\t1\t2\t0\tb\r\n",
        "Act 5 Barricade Down Wall L\t71\t-30\t-120\t120\t150\t0\t0\t0\tl\r\n",
        "Act 5 Barricade Down Wall R\t71\t-30\t-120\t120\t150\t0\t0\t0\tr\r\n",
    );
    let mut t = Tables::default();
    t.parse_lvlwarp(lvlwarp).unwrap();
    assert_eq!(t.warp_name(3, None), Some("Act 1 Wilderness to Cave Floor R"));
    assert_eq!(t.warp_name(3, Some(b'l')), Some("Act 1 Wilderness to Cave Floor R"));
    assert_eq!(t.warp_name(71, Some(b'R')), Some("Act 5 Barricade Down Wall R"));
    assert_eq!(t.warp_name(71, Some(b'l')), Some("Act 5 Barricade Down Wall L"));
    assert_eq!(t.warp_name(71, None), Some("Act 5 Barricade Down Wall L"));
    assert_eq!(t.warp_name(9, None), None);
    let mut b = PortalBinding::new(t);
    let k = b.next_warp_key(1);
    b.warps.insert(1, LiveWarp { key: k, class: 3, subtile: [100.0, 100.0], room: None, plan_level: None, dir: None, pending_level: None, dest: None });
    let frame = b.frame();
    let r = frame.regions.iter().find(|r| r.key == k).expect("warp region");
    assert!(r.warp);
    assert_eq!(r.roomtile.as_deref(), Some("Act 1 Wilderness to Cave Floor R"));
}

#[test]
#[ignore = "installed game files (D2R_GAME_FILES)"]
fn installed_all_acts_warp_edges_resolve_localized_labels() {
    let gf = d2r_assets::gamefiles::require();
    let t = Tables::from_active().expect("Tables::from_active");
    let mut edges = 0usize;
    for (&lid, row) in &t.levels {
        if lid == 0 { continue; }
        for k in 0..8 {
            if row.vis[k] > 0 {
                let to = u16::try_from(row.vis[k]).unwrap();
                let label = t.warp_label_for_dest(to, Some(true));
                assert!(label.as_deref().is_some_and(|s| !s.trim().is_empty()), "level {lid} Vis{k}={to} missing localized LevelWarp label");
                edges += 1;
            }
        }
    }
    assert!(edges >= 200, "expected >=200 Acts I-V level warp edges, got {edges}");
    let _ = gf;
}

/// 1) Horadric Orifice (`rec=152`, `OperateFn=25`) is NOT claimed by `portal_pick` (sole owner: `door_pick`);
///    Colossal Altar (`rec=583`, `OperateFn=74`) IS claimed with label `"Altar of the Heavens"`.
/// 2) Arcane Sanctuary portal (`rec=298`) and Mephisto HellGate (`rec=342`) show their `Name` string: the installed
///    key `portal` means "Portal" and `Portal` is the "Portal to " prefix. Neither side gets a destination suffix.
/// 3) Full bidirectional Shrine & Well `Neutral (0) -> Operating (1) -> Opened (2) -> Refilled Neutral (0)`
///    round-trip cleanly restores selectability, press, hover label, and rejects invalid `0x0E` messages/modes.
#[test]
fn portal_quest_parity_and_shrine_well_refill_roundtrip() {
    let mut objects = String::from("Class\tName\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSubClass\tOperateFn\tNameOffset\tCollisionSubst\tLeft\tTop\tWidth\tHeight\tFrameCnt1\tFrameDelta1\tCycleAnim1\tIsDoor\tAutoMap");
    for rec in 0..=583u16 {
        let row = match rec {
            2 => "\r\nShrine\tShrine\t1\t0\t0\t0\t0\t0\t0\t0\t1\t2\t-145\t0\t0\t0\t0\t0\t10\t256\t0\t0\t310",
            111 => "\r\nWell\twell\t1\t1\t0\t0\t0\t0\t0\t0\t0\t22\t-80\t0\t0\t0\t0\t0\t10\t256\t1\t0\t309",
            152 => "\r\nOrifice\torifice\t1\t1\t1\t0\t0\t0\t0\t0\t0\t25\t-80\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0",
            298 => "\r\nArcanePortal\tportal\t1\t0\t1\t0\t0\t0\t0\t0\t16\t34\t-70\t1\t-30\t-80\t60\t80\t0\t0\t0\t0\t339",
            342 => "\r\nHellGate\tportal\t0\t0\t1\t0\t0\t0\t0\t0\t16\t46\t-60\t1\t-40\t-80\t80\t80\t0\t0\t0\t0\t339",
            583 => "\r\nColossalAltar\tancientsaltar\t1\t0\t0\t0\t0\t0\t0\t0\t0\t74\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t1467",
            _ => "\r\nPlain\tPlain\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0",
        };
        objects.push_str(row);
    }
    let mut idx = String::from("{");
    for rec in 0..=583u16 {
        if rec > 0 { idx.push(','); }
        let (k, a) = match rec {
            2 => ("deer_shrine", "shrines_other"),
            111 => ("fountain_1", "fountains"),
            152 => ("staff_orifice", "env_stone"),
            298 => ("arcane_sanctuary_portal", "waypoint_portals"),
            342 => ("hell_gate", "dummy"),
            583 => ("colossal_altar", "env_pillars"),
            _ => ("dummy", "dummy"),
        };
        idx.push_str(&format!("\"{k}_{rec}\":{{\"asset_path\":\"{a}\"}}"));
    }
    idx.push('}');
    let levels = concat!(
        "Name\tId\tVis0\tVis1\tVis2\tVis3\tVis4\tVis5\tVis6\tVis7\tWarp0\tWarp1\tWarp2\tWarp3\tWarp4\tWarp5\tWarp6\tWarp7\tLevelName\tLevelWarp\r\n",
        "Act 2 - Desert 5\t46\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tCanyon of the Magi\tTo Canyon of the Magi\r\n",
        "Act 2 - Arcane\t74\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tArcane Sanctuary\tTo Arcane Sanctuary\r\n",
        "Act 4 - Town\t103\t0\t0\t0\t0\t0\t0\t0\t0\t-1\t-1\t-1\t-1\t-1\t-1\t-1\t-1\tThe Pandemonium Fortress\tTo The Pandemonium Fortress\r\n",
    );
    let strings = r#"[
        {"id":1,"Key":"ShrId1","enUS":"Refilling Shrine"},
        {"id":2,"Key":"well","enUS":"Well"},
        {"id":3,"Key":"portal","enUS":"Portal"},
        {"id":8,"Key":"Portal","enUS":"Portal to "},
        {"id":4,"Key":"Canyon of the Magi","enUS":"Canyon of the Magi"},
        {"id":5,"Key":"The Pandemonium Fortress","enUS":"The Pandemonium Fortress"},
        {"id":6,"Key":"ancientsaltar","enUS":"Altar of the Heavens"},
        {"id":7,"Key":"Arcane Sanctuary","enUS":"Arcane Sanctuary"}
    ]"#;
    let mut t = Tables::default();
    t.parse_objects(&objects, &idx).unwrap();
    t.parse_levels(levels).unwrap();
    t.parse_shrines("Name\tCode\tStringName\r\nNone\t0\tShrId0\r\nRefilling Shrine\t1\tShrId1\r\n").unwrap();
    t.add_strings(strings.as_bytes(), "enUS").unwrap();

    // 1. Orifice 152 excluded (sole owner: door_pick); Colossal Altar 583 admitted.
    assert!(!t.objects.contains_key(&152), "rec=152 must not duplicate door_pick");
    assert_eq!(t.objects[&583].kind, ObjectKind::QuestObject);
    assert_eq!(t.objects[&583].automap, 1467);

    let mut b = PortalBinding::new(t);
    b.on_event(&assign(10, 298, 5000, 5000, 2, 0), Some(74));
    b.on_event(&assign(11, 342, 5010, 5010, 2, 0), Some(102));
    b.on_event(&assign(12, 583, 5020, 5020, 0, 0), Some(120));
    b.on_event(&assign(20, 2, 5030, 5030, 0, 1), Some(2));
    b.on_event(&assign(21, 111, 5040, 5040, 0, 0), Some(2));

    let label = |b: &PortalBinding, guid: u32| {
        let key = b.script_key(UNIT_OBJECT, guid)?;
        b.frame().regions.into_iter().find(|r| r.key == key).and_then(|r| r.label).map(|l| l.1)
    };
    assert_eq!(label(&b, 10).as_deref(), Some("Portal"));
    assert_eq!(label(&b, 11).as_deref(), Some("Portal"));
    assert_eq!(label(&b, 12).as_deref(), Some("Altar of the Heavens"));
    // The portal in Palace Cellar Level 3 (retail: "PORTAL", no destination).
    b.on_event(&assign(13, 298, 6000, 6000, 2, 0), Some(54));
    assert_eq!(label(&b, 13).as_deref(), Some("Portal"));

    // 3. Shrine & Well bidirectional Neutral (0) -> Operating (1) -> Opened (2) -> Refilled Neutral (0):
    let k_shrine = b.script_key(UNIT_OBJECT, 20).unwrap();
    let k_well = b.script_key(UNIT_OBJECT, 21).unwrap();
    assert_eq!(b.press(k_shrine), Some((UNIT_OBJECT, 20)));
    assert_eq!(label(&b, 20).as_deref(), Some("Refilling Shrine"));
    assert_eq!(b.press(k_well), Some((UNIT_OBJECT, 21)));
    assert_eq!(label(&b, 21).as_deref(), Some("Well"));

    let pkt_0e = |guid: u32, msg: u8, mode: u32| -> [u8; 12] {
        let mut p = [0u8; 12];
        p[0] = 0x0E;
        p[1] = UNIT_OBJECT;
        p[2..6].copy_from_slice(&guid.to_le_bytes());
        p[6] = msg;
        p[8..12].copy_from_slice(&mode.to_le_bytes());
        p
    };
    // Invalid message / out-of-range mode must be ignored.
    assert!(!b.on_frame(&pkt_0e(20, 99, 2)));
    assert!(!b.on_frame(&pkt_0e(20, 3, 9)));
    assert_eq!(b.press(k_shrine), Some((UNIT_OBJECT, 20)));

    // Deplete shrine (0x15 -> mode 1 -> advance -> mode 2) and well (0x15 -> mode 2).
    assert!(b.on_frame(&pkt_0e(20, 0x15, 1)));
    assert_eq!(b.press(k_shrine), None, "Operating shrine unselectable");
    assert!(b.advance_at(std::time::Instant::now() + std::time::Duration::from_secs(2)));
    assert_eq!(b.press(k_shrine), None, "Opened shrine unselectable");
    assert_eq!(label(&b, 20), None, "Opened shrine has no hover label");
    assert!(b.on_frame(&pkt_0e(21, 0x15, 2)));
    assert_eq!(b.press(k_well), None, "Opened well unselectable");
    assert_eq!(label(&b, 21), None, "Opened well has no hover label");

    // Refill both back to Neutral (mode 0): selectability, press, and labels cleanly restored!
    assert!(b.on_frame(&pkt_0e(20, 3, 0)));
    assert!(b.on_frame(&pkt_0e(21, 3, 0)));
    assert_eq!(b.press(k_shrine), Some((UNIT_OBJECT, 20)), "Refilled shrine selectable");
    assert_eq!(label(&b, 20).as_deref(), Some("Refilling Shrine"), "Refilled shrine label restored");
    assert_eq!(b.press(k_well), Some((UNIT_OBJECT, 21)), "Refilled well selectable");
    assert_eq!(label(&b, 21).as_deref(), Some("Well"), "Refilled well label restored");
}

#[test]
fn native_summit_portal_altar_and_statue_modes() {
    let files = d2r_assets::gamefiles::require();
    let mut t = Tables::from_active().expect("installed tables");
    assert!((584..=586).all(|rec| !t.objects.contains_key(&rec)), "classic keeps the original object set");
    let objects = files.read(OBJECTS_TXT).unwrap();
    let index = files.read(HD_OBJECTS).unwrap();
    let collision = d2r_game::objcol::ObjectCollisionTable::parse(&objects).unwrap();
    t.parse_objects_for_rules(&String::from_utf8_lossy(&objects), &String::from_utf8_lossy(&index), true).unwrap();
    let mut b = PortalBinding::new(t);
    let label = |b: &PortalBinding, key| b.frame().regions.into_iter().find(|r| r.key == key).and_then(|r| r.label).map(|l| l.1);
    assert!(b.on_event(&assign(7, 60, 5000, 5000, 2, 0), Some(109)));
    let portal = b.script_key(UNIT_OBJECT, 7).unwrap();
    assert!(b.on_frame(&[0x60, 3, 137, 7, 0, 0, 0]));
    assert_eq!(label(&b, portal).as_deref(), Some("Colossal Summit"));
    assert_eq!(b.press(portal), Some((UNIT_OBJECT, 7)));
    b.on_event(&WorldEvent::UnloadComplete, None);
    assert_eq!(b.press(portal), None);
    let _ = b.take_commands();

    for (rec, x, y, name, path) in [
        (583u16, 48, 78, "Altar of the Heavens", "env_pillars/colossal_altar"),
        (584, 37, 77, "Talic the Defender", "characters/colossal_statue_1"),
        (585, 48, 67, "Madawc the Guardian", "characters/colossal_statue_2"),
        (586, 58, 77, "Korlic the Protector", "characters/colossal_statue_3"),
    ] {
        let guid = u32::from(rec) + 10;
        assert!(b.on_event(&assign(guid, rec, 25000 + x, 10000 + y, 0, 0), Some(137)));
        let key = b.script_key(UNIT_OBJECT, guid).unwrap();
        assert_eq!(label(&b, key).as_deref(), Some(name));
        assert_eq!(b.press(key), Some((UNIT_OBJECT, guid)));
        let commands = b.take_commands();
        assert!(matches!(&commands[..], [ObjectCommand::Spawn { record, definition, .. }]
            if *record == rec && definition == &format!("data/hd/objects/{path}.json")));
        if rec != 583 {
            let row = collision.row(i32::from(rec)).unwrap();
            assert!(row.blocks_in_mode(0) && row.blocks_in_mode(3) && !row.blocks_in_mode(4));
        }
        for mode in if rec == 583 { [1, 2] } else { [3, 4] } {
            assert!(b.on_frame(&mode_frame(guid, mode)));
            assert_eq!(b.press(key), None);
            assert_eq!(b.objects[&guid].mode, mode as u8);
        }
        assert!(b.on_frame(&mode_frame(guid, 0)));
        assert_eq!(b.press(key), Some((UNIT_OBJECT, guid)));
    }
    assert!(b.take_sounds().is_empty(), "no classic statue cues");
}

/// The Arreat Summit hover targets on the installed tables: the three Ancient statues (objects 474..476) and the Altar
/// of the Heavens (546) are quest objects with their names, pressable while idle and not while the Ancients awaken.
#[test]
#[ignore = "requires the installed game files (D2R_GAME_FILES)"]
fn installed_summit_statues_and_altar_are_hover_targets() {
    d2r_assets::gamefiles::require();
    let t = Tables::from_active().expect("installed tables");
    for rec in [474u16, 475, 476, 546] {
        assert_eq!(t.objects.get(&rec).map(|d| d.kind), Some(ObjectKind::QuestObject), "record {rec}");
    }
    let mut b = PortalBinding::new(t);
    let label = |b: &PortalBinding, guid: u32| {
        let key = b.script_key(UNIT_OBJECT, guid)?;
        b.frame().regions.into_iter().find(|r| r.key == key).and_then(|r| r.label).map(|l| l.1)
    };
    for (guid, rec, name) in [
        (41, 474, "Korlic the Protector"),
        (42, 475, "Talic the Defender"),
        (43, 476, "Madawc the Guardian"),
        (44, 546, "Altar of the Heavens"),
    ] {
        b.on_event(&assign(guid, rec, 5000 + guid as u16 * 10, 5000, 0, 0), Some(120));
        let key = b.script_key(UNIT_OBJECT, guid).unwrap_or_else(|| panic!("record {rec} has no hover key"));
        assert_eq!(label(&b, guid).as_deref(), Some(name), "record {rec}");
        assert_eq!(b.press(key), Some((UNIT_OBJECT, guid)), "record {rec} pressable in mode 0");
    }
    b.on_event(&assign(51, 546, 5600, 5000, 1, 0), Some(120));
    assert_eq!(b.press(b.script_key(UNIT_OBJECT, 51).unwrap()), None, "the operated altar (mode 1)");
    for mode in [3u8, 4] {
        let guid = 60 + mode as u32;
        b.on_event(&assign(guid, 474, 5700 + mode as u16 * 10, 5000, mode, 0), Some(120));
        assert_eq!(b.press(b.script_key(UNIT_OBJECT, guid).unwrap()), None, "an awakening statue (mode {mode})");
    }
    // The altar press is silent. Each statue plays `quest_ancients_statue` entering special0
    // (mode 3) and `object_diabloseal` entering special1 (mode 4, the Ancient's spawn).
    let _ = b.take_sounds();
    assert!(b.on_frame(&mode_frame(44, 1)), "the pressed altar");
    assert!(b.take_sounds().is_empty(), "the altar has no class sound table");
    for guid in [41u32, 42, 43] {
        assert!(b.on_frame(&mode_frame(guid, 3)), "statue {guid} awakens");
    }
    let at = |guid: u32| [f32::from(5000 + guid as u16 * 10), 5000.0];
    let statue = |sound, guid| PortalSound { sound, emitter: at(guid), player: None };
    assert_eq!(
        b.take_sounds(),
        [41, 42, 43].map(|g| statue("quest_ancients_statue", g)).to_vec(),
        "special0 plays the statue cue once per statue"
    );
    assert!(b.on_frame(&mode_frame(41, 3)), "a repeated mode");
    assert!(b.take_sounds().is_empty(), "a repeated mode stays silent");
    for guid in [41u32, 42, 43] {
        assert!(b.on_frame(&mode_frame(guid, 4)), "statue {guid} gives way to its Ancient");
    }
    assert_eq!(b.take_sounds(), [41, 42, 43].map(|g| statue("object_diabloseal", g)).to_vec(), "special1's special sound");
}

/// Check summit statue sounds by sounds.txt row name and verify the altar stays silent.
#[test]
fn summit_statue_sound_table() {
    use crate::door_state::{mode_sound, special_sound};
    for rec in [474u16, 475, 476] {
        let table: Vec<_> = (0..8).map(|m| mode_sound(rec, m)).collect();
        assert_eq!(table, [None, None, None, Some("quest_ancients_statue"), None, None, None, None], "record {rec}");
        let special: Vec<_> = (0..8).map(|m| special_sound(rec, m)).collect();
        assert_eq!(special, [None, None, None, None, Some("object_diabloseal"), None, None, None], "record {rec}");
    }
    assert!((0..8).all(|m| mode_sound(546, m).is_none() && special_sound(546, m).is_none()), "the altar");
}

#[cfg(feature = "world")]
#[test]
fn chronicle_portal_uses_confirmed_local_and_remote_owner_masks() {
    let mut t = tables();
    let def = t.objects.remove(&2).unwrap();
    for record in [59, 60] {
        t.objects.insert(record, ObjectDef { record, ..def.clone() });
    }
    let mut b = PortalBinding::new(t);
    b.object_input.0 = Some(Default::default());
    let source = b.object_input.0.clone().unwrap();
    let link = |owner: u32, a: u32, z: u32| {
        let mut raw = vec![0x82];
        raw.extend(owner.to_le_bytes());
        raw.extend(b"Hero");
        raw.resize(21, 0);
        raw.extend(a.to_le_bytes());
        raw.extend(z.to_le_bytes());
        raw
    };
    let key = |b: &PortalBinding, guid: u32| b.objects[&guid].key.supplier_key().unwrap();
    b.on_event(&assign(7, 59, 300, 400, 1, 0), Some(2));
    let first = key(&b, 7);
    b.sync_chronicle_portals_by_owner(|owner| if owner == 1 { 4 } else { 0 });
    assert!(!source.chronicle_portal(first));
    assert!(b.on_frame(&link(1, 7, 8)));
    b.on_event(&assign(8, 59, 310, 400, 1, 0), Some(2));
    b.on_event(&assign(9, 60, 320, 400, 1, 0), Some(2));
    assert!(b.on_frame(&link(1, 9, u32::MAX)));
    let second = key(&b, 8);
    b.on_event(&assign(10, 59, 330, 400, 1, 0), Some(2));
    b.on_event(&assign(11, 59, 340, 400, 1, 0), Some(2));
    assert!(b.on_frame(&link(2, 10, 11)));
    for (local, remote) in [(0, 0), (4, 3), (3, 5), (7, 4), (0, 0)] {
        b.sync_chronicle_portals_by_owner(|owner| match owner {
            1 => local,
            2 => remote,
            _ => 0,
        });
        for guid in [7, 8] {
            assert_eq!(source.chronicle_portal(key(&b, guid)), local & 4 != 0);
        }
        for guid in [10, 11] {
            assert_eq!(source.chronicle_portal(key(&b, guid)), remote & 4 != 0);
        }
        assert!(!source.chronicle_portal(key(&b, 9)));
    }
    assert!(b.on_frame(&link(u32::MAX, 10, u32::MAX)));
    b.sync_chronicle_portals_by_owner(|owner| {
        assert_ne!(owner, u32::MAX);
        4
    });
    assert!(!source.chronicle_portal(key(&b, 10)));
    assert!(source.chronicle_portal(first));
    assert!(b.on_frame(&link(2, 7, u32::MAX)));
    b.sync_chronicle_portals_by_owner(|owner| if owner == 1 { 4 } else { 0 });
    assert!(!source.chronicle_portal(first));
    assert!(source.chronicle_portal(second));
    b.on_event(&assign(8, 59, 315, 400, 1, 0), Some(2));
    b.sync_chronicle_portals_by_owner(|owner| if owner == 1 { 4 } else { 0 });
    let replacement = key(&b, 8);
    assert_ne!(replacement, second);
    assert!(!source.chronicle_portal(second));
    assert!(!source.chronicle_portal(replacement));
    assert!(b.on_frame(&link(1, 7, 8)));
    b.sync_chronicle_portals_by_owner(|owner| if owner == 1 { 4 } else { 0 });
    assert!(source.chronicle_portal(replacement));
    let unit = UnitRef { unit_type: UNIT_OBJECT, id: ServerUnitId(8) };
    b.on_event(&WorldEvent::Monster(MonsterPacket::Removed { unit }), Some(2));
    assert!(!source.chronicle_portal(replacement));
    assert!(source.chronicle_portal(first));
    b.on_event(&WorldEvent::UnloadComplete, None);
    assert!(!source.chronicle_portal(first));
}

#[cfg(feature = "world")]
#[test]
fn chronicle_portal_clears_when_owner_mapping_is_absent_or_ineligible() {
    let mut t = tables();
    let def = t.objects.remove(&2).unwrap();
    t.objects.insert(59, ObjectDef { record: 59, ..def });
    let mut b = PortalBinding::new(t);
    b.object_input.0 = Some(Default::default());
    let source = b.object_input.0.clone().unwrap();
    b.on_event(&assign(21, 59, 300, 400, 1, 0), Some(2));
    let key = b.objects[&21].key.supplier_key().unwrap();
    // Simulate a stale Chronicle portal bit on a live Town Portal with no owner record.
    source.set_chronicle_portal(key, true);
    assert!(source.chronicle_portal(key));
    b.sync_chronicle_portals_by_owner(|_| 7);
    assert!(!source.chronicle_portal(key));
}

#[test]
fn act4_and_act5_quest_and_endgame_portal_state_audio_matches_casc_modes() {
    let mut t = Tables::default();
    let template = |record: u16| ObjectDef {
        record,
        kind: ObjectKind::QuestObject,
        path: None,
        selectable: [false; 8],
        name_offset: 0,
        collision_box: None,
        operate_ms: None,
        name_key: String::new(),
        open_warp: false,
        mode_audio: Default::default(),
        automap: 0,
    };
    for rec in [376u16, 392, 393, 394, 395, 396, 563, 565, 566, 569] {
        t.objects.insert(rec, template(rec));
    }
    t.load_state_audio(&|_| Err("unused".into()));

    // Hellforge Neutral fire loop.
    assert_eq!(t.objects[&376].mode_audio[0].as_deref(), Some("object_fire_loop_torch_hd"));
    // Chaos Sanctuary 5 Seals hum only in Opened (mode 2), matching diablo_seal_1..5_state_machine.json.
    for rec in 392..=396 {
        assert_eq!(t.objects[&rec].mode_audio[0], None, "seal {rec} Neutral must be silent");
        assert_eq!(t.objects[&rec].mode_audio[2].as_deref(), Some("object_diabloseal_active_hd"), "seal {rec} Opened loop");
    }
    // Worldstone Chamber / Destruction's End portals manage Loop=1 open/idle cues via mode_audio[1]/[2].
    for rec in [563u16, 565, 566, 569] {
        assert_eq!(t.objects[&rec].mode_audio[1].as_deref(), Some("object_xportalopen"), "portal {rec} mode 1");
        assert_eq!(t.objects[&rec].mode_audio[2].as_deref(), Some("object_xportal"), "portal {rec} mode 2");
    }
}

#[test]
fn duriel_portal_spawn_in_operating_mode_plays_opening_sound_once() {
    let mut t = tables();
    let def = t.objects.remove(&2).unwrap();
    t.objects.insert(100, ObjectDef { record: 100, kind: ObjectKind::QuestObject, ..def });
    let mut b = PortalBinding::new(t);
    b.on_event(&assign(90, 100, 1200, 1300, 1, 0), Some(66));
    let sounds = b.take_sounds();
    assert_eq!(sounds.len(), 1);
    assert_eq!(sounds[0].sound, "object_door_duriel");

    // Redundant 0x0E mode 1 arriving alongside spawn must not double-play the sound.
    let mut pkt = [0u8; 12];
    pkt[0] = 0x0E;
    pkt[1] = UNIT_OBJECT;
    pkt[2..6].copy_from_slice(&90u32.to_le_bytes());
    pkt[6] = 3;
    pkt[8..12].copy_from_slice(&1u32.to_le_bytes());
    assert!(b.on_frame(&pkt));
    assert!(b.take_sounds().is_empty(), "duplicate mode 1 must not replay object_door_duriel");
}

#[cfg(feature = "world")]
#[test]
fn warp_metadata_cannot_cross_layouts_at_the_same_origin() {
    let origin = [1500, 1600];
    let rect = Some([0, 0, 64, 64]);
    let vis = [4, 5, 0, 0, 0, 0, 0, 0];
    let first = (14, 0, [7, 4]);
    let second = (15, 1, [9, 8]);
    let cache = CachedLevelMeta {
        level: 10, origin, rect, vis, sources: vec![first, second], rows: Vec::new(),
    };
    let same = |sources: &[_]| cache.matches(10, origin, rect, vis, sources.iter().copied());
    assert!(same(&[first, second]));
    assert!(!same(&[first]));
    assert!(!same(&[second, first]));
    assert!(!same(&[(14, 0, [7, 5]), second]));
    assert!(!same(&[(14, 1, [7, 4]), second]));
    assert!(!same(&[(13, 0, [7, 4]), second]));
    let mut swapped = vis;
    swapped.swap(0, 1);
    assert!(!cache.matches(10, origin, rect, swapped, [first, second].into_iter()));
    assert!(!cache.matches(10, origin, None, vis, [first, second].into_iter()));
}

#[test]
fn warp_destination_retry_is_scoped_to_the_assignment() {
    let mut t = tables();
    let row = t.levels.get_mut(&2).unwrap();
    row.vis = [8, 8, 0, 0, 0, 0, 0, 0];
    row.warp = [0, 0, -1, -1, -1, -1, -1, -1];
    assert!(t.ambiguous_exit(2, 0).is_none());
    t.levels.get_mut(&2).unwrap().vis[1] = 1;
    assert!(t.ambiguous_exit(2, 0).is_some());
    let mut b = PortalBinding::new(t);
    b.level = Some(2);
    let assign = |b: &mut PortalBinding| {
        assert!(b.on_frame(&warp_frame(9, 0, 100, 100)));
        let w = b.warps.get_mut(&9).unwrap();
        w.pending_level = Some(2);
        w.key
    };
    let key = assign(&mut b);
    let w = b.warps.get_mut(&9).unwrap();
    assert!(!w.retry_destination(Some(2), |_| WarpLookup { waiting: true, meta: None }));
    assert_eq!(w.pending_level, Some(2));
    assert!(w.retry_destination(Some(2), |level| {
        assert_eq!(level, 2);
        WarpLookup { waiting: false, meta: Some((b'l', Some(1))) }
    }));
    assert_eq!((w.key, w.dest, w.pending_level), (key, Some(1), None));
    assert!(!w.retry_destination(Some(2), |_| panic!("already resolved")));
    assert_eq!(b.press(key), Some((UNIT_WARP, 9)));

    let replacement = assign(&mut b);
    assert_ne!(replacement, key);
    assert_eq!(b.press(key), None);
    let w = b.warps.get_mut(&9).unwrap();
    assert_eq!(w.dest, None);
    assert!(!w.retry_destination(Some(8), |_| panic!("player moved without a room hint")));
    assert_eq!(w.pending_level, None);
    assign(&mut b);
    let w = b.warps.get_mut(&9).unwrap();
    w.room = Some((20, 20, 2));
    assert!(!w.retry_destination(Some(8), |level| {
        assert_eq!(level, 2);
        WarpLookup::default()
    }));
    assert_eq!((w.dest, w.pending_level), (None, None), "no repeated scans on a ready-plan miss");
    assign(&mut b);
    assert!(b.on_frame(&[0x0a, UNIT_WARP, 9, 0, 0, 0]));
    assert!(b.warps.is_empty());
    let last = assign(&mut b);
    assert!(b.on_event(&WorldEvent::UnloadComplete, None));
    assert!(b.warps.is_empty());
    assert_eq!(b.press(last), None);
}
