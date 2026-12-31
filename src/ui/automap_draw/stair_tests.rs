use super::super::plan_ground_hd;
use super::*;
use crate::automap_marks::Kind;
use crate::npc_pick::TownNpcList;
use crate::play::movement::MovementLane;
use crate::wire::Wire;
use crate::world::ClientWorld;
use crate::world_pointer::PointerProducer;
use d2_gs::d2gs::decode_world_typed;
use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::skill_casts::CastPacket;
use d2r_map::generation::{
    seed_pairing::UserSeed,
    seed_world::{PlanOptions, SeedGenerator},
};
use std::sync::Arc;

fn session(origin: [i32; 2]) -> impl FnMut(&[ServerMessage]) -> Vec<ObjectIcon> {
    let mut world = ClientWorld::new("Sage");
    let mut wire = Wire::new();
    let movement = MovementLane::new(None, false, false);
    let mut pointer = PointerProducer::from_active(None);
    let town = Arc::new(TownNpcList::default());
    move |messages: &[ServerMessage]| {
        for message in messages {
            let raw = message.encode();
            let (event, n) = decode_world_typed(&raw).unwrap().unwrap();
            assert_eq!(n, raw.len());
            wire.before_world(&world, &event);
            world.apply(&event);
            pointer.on_event_at(&event, &world, 0);
            pointer.on_frame(&raw);
            assert!(wire.play_step(&mut world, &event, &raw, 0, &movement).is_none());
            if matches!(message, ServerMessage::UniqueEvent(_)) {
                assert_eq!(wire.quests.unique_events.last(), Some(&9));
            }
        }
        let snapshot = pointer.publish(&world, &town, 0);
        let now = std::time::Instant::now();
        snapshot
            .automap_marks
            .iter()
            .filter_map(|m| {
                let Kind::ObjectCel { cel, replace_static } = &m.kind else { return None };
                let plan_hd = plan_ground_hd(crate::world_feed::ground_hd(m.subtile_at(now)), origin);
                Some(ObjectIcon { plan_hd, cel: *cel, replace_static: *replace_static })
            })
            .collect::<Vec<_>>()
    }
}

#[test]
#[ignore = "installed sewer layout and DX12 under gpu_run"]
fn dx12_sewer_stairs_follow_confirmed_frames_across_rejoin() {
    let files = d2r_assets::gamefiles::require();
    let mut read = |p: &str| files.read(p).map_err(|e| e.to_string());
    let tables = AutomapTables::load(&mut read).unwrap();
    let mut generator = SeedGenerator::open(files.mirror()).unwrap();
    let plan = generator.level_plan(UserSeed::CommandLine(3), 0, 92, &PlanOptions::default()).unwrap().plan;
    let grid = AutomapGrid::build(&tables, &plan, &[], &mut read).unwrap();
    let preset =
        |record| plan.preset_units.iter().find(|u| u.unit_type == 2 && u.objects_record == Some(record)).unwrap();
    let stair = preset(366);
    let lever = preset(367);
    let origin = plan.origin_tiles;
    let room = grid.room_at(stair.subtile[0] / 5, stair.subtile[1] / 5).unwrap();
    let [rx, ry, ..] = grid.rooms[room as usize].rect;
    let load = ServerMessage::LoadAct(s2c::LoadAct { act: 2, game_seed: 3, town_area: 75, object_seed: 0 });
    let reveal = ServerMessage::RoomAdd(s2c::RoomAdd {
        x: (origin[0] + rx).try_into().unwrap(),
        y: (origin[1] + ry).try_into().unwrap(),
        area: 92,
    });
    const STAIR: u32 = 42;
    const LEVER: u32 = 43;
    let assign = |unit_id, object: u16, object_param| {
        let [x, y] = preset(i32::from(object)).subtile;
        ServerMessage::WorldObject(s2c::WorldObject {
            unit_type: 2,
            unit_id,
            object,
            object_param,
            interact_type: 0,
            x: (origin[0] * 5 + x).try_into().unwrap(),
            y: (origin[1] * 5 + y).try_into().unwrap(),
        })
    };
    let state = |unit_id, anim_mode| {
        ServerMessage::Cast(CastPacket::ObjectState {
            unit_type: 2,
            unit_id,
            message: 3,
            targetable: unit_id == STAIR,
            anim_mode,
        })
    };

    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut map =
        Automap::from_map(&device, &queue, wgpu::TextureFormat::Rgba8Unorm, grid, Path::new(""), Layout::Center)
            .unwrap();
    map.release_gpu();
    map.party_slots = 1;
    let [x, y] = stair.hd.map(|n| n as f32);
    map.update(&device, &queue, [x, 0., y]);
    assert_eq!(map.ready.as_ref().unwrap().reveal.current_room(), Some(room));
    assert!(!map.static_cel_points(223).contains(&[x, y]));
    // Keep the explored map and its upload cache across the whole replay.
    // A diagonal offset keeps the player marker clear at 1:1 sprite scale.
    map.update(&device, &queue, [x + 20., 0., y - 20.]);
    const W: usize = 512;
    const H: usize = 2160;
    let bg = vec![48; W * H * 4];
    let render = |objects: &[ObjectIcon]| {
        d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &bg, W as u32, H as u32, |encoder, target| {
            map.encode_with_party_and_objects(&queue, encoder, target, W as u32, H as u32, &[], objects);
        })
        .unwrap()
    };
    let mut feed = session(origin);
    let closed = feed(&[load.clone(), reveal.clone(), assign(STAIR, 366, 0), assign(LEVER, 367, 0)]);
    assert_eq!(closed, [ObjectIcon { plan_hd: lever.hd.map(|n| n as f32), cel: 304, replace_static: Some(304) }]);
    let before = render(&closed);
    // The quest event also goes to players outside the room. It cannot
    // substitute for a later state update of the actual stair.
    let pending = feed(&[state(LEVER, 1), ServerMessage::UniqueEvent(s2c::UniqueEvent { event: 9 })]);
    assert_eq!(pending, closed);
    assert!(render(&pending) == before);
    let open = feed(&[state(STAIR, 2)]);
    assert_eq!(open.len(), 2);
    assert!(open.contains(&closed[0]));
    assert!(open.contains(&ObjectIcon { plan_hd: [x, y], cel: 223, replace_static: Some(223) }));
    let after = render(&open);
    let sheet = read("data/hd/global/ui/automap/default02/tiles.sprite").unwrap();
    let (header, sprite) = d2r_assets::sprite::frame_rgba(&sheet, 23).unwrap();
    assert_eq!([header.frame_width, header.height], [64, 128]);
    let (left, top) = (W / 2 - 128 - 32, H / 2 - 112);
    let mut changed = 0;
    for (i, (a, b)) in before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate() {
        if a == b {
            continue;
        }
        let (px, py) = (i % W, i / W);
        assert!((left..left + 64).contains(&px) && (top..top + 128).contains(&py));
        assert_ne!(sprite[((py - top) * 64 + px - left) * 4 + 3], 0);
        changed += 1;
    }
    assert!(changed > 0);
    eprintln!("sewer stair at {x},{y}: cel 223 changed {changed} pixels");

    let retired = feed(&[ServerMessage::RemoveUnit(s2c::RemoveUnit { unit_type: 2, unit_id: STAIR }), state(STAIR, 2)]);
    assert_eq!(retired, closed);
    assert!(render(&retired) == before);
    assert!(render(&feed(&[assign(STAIR, 366, 2)])) == after);
    assert!(feed(&[ServerMessage::UnloadComplete(s2c::UnloadComplete {})]).is_empty());
    drop(feed);
    // Reuse the GUIDs on a fresh connection with a closed first assignment.
    let mut feed = session(origin);
    let rejoined = feed(&[load, reveal, assign(STAIR, 366, 0), assign(LEVER, 367, 0)]);
    assert_eq!(rejoined, closed);
    assert!(render(&rejoined) == before);
    assert!(render(&feed(&[assign(STAIR, 366, 2)])) == after);
}
