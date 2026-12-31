use super::*;
use d2r_map::generation::{
    seed_pairing::UserSeed,
    seed_world::{PlanOptions, SeedGenerator},
};

#[test]
#[ignore = "installed camp and DX12 under gpu_run"]
fn dx12_generated_camp_wagon_matches_installed_frames() {
    let files = d2r_assets::gamefiles::require();
    let mut read = |p: &str| files.read(p).map_err(|e| e.to_string());
    let tables = AutomapTables::load(&mut read).unwrap();
    let mut generator = SeedGenerator::open(files.mirror()).unwrap();
    let plan = generator
        .act1_level_plan(UserSeed::CommandLine(431_143_601), 0, 1, &PlanOptions::default())
        .unwrap()
        .plan;
    let grid = AutomapGrid::build(&tables, &plan, &[], &mut read).unwrap();
    let piece = &plan.pieces[0];
    let [ox, oy] = piece.tile_origin();
    let [x, y] = [[17, 18], [21, 24], [17, 35], [3, 29]][piece.file as usize];
    let left = [(ox + x) as f32 * 10., (oy + y) as f32 * 10.];

    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut map = Automap::from_map(
        &device, &queue, wgpu::TextureFormat::Rgba8Unorm, grid, Path::new(""), Layout::Center,
    )
    .unwrap();
    // At 2160 high, the centre map uses a 1:1 projection. Place the player
    // four diagonal tiles to the right, clear of the whole wagon.
    const W: usize = 768;
    const H: usize = 2160;
    map.update(&device, &queue, [left[0] + 40., 0., left[1] - 40.]);
    let bg = vec![48; W * H * 4];
    let render = |map: &Automap| {
        map.composite_rgba(&device, &queue, &bg, W as u32, H as u32).unwrap()
    };
    let full = render(&map);
    let sheet = read("data/hd/global/ui/automap/default04/tiles.sprite").unwrap();
    for cel in 407u16..=409 {
        let step = (cel - 407) as usize;
        let d = step as f32 * 10.;
        assert_eq!(map.static_cel_points(cel), [[left[0] + d, left[1] - d]]);

        // Withhold exactly one atlas entry without touching any discovery
        // state, placement, draw ordering, texture bytes or other slots.
        let ready = map.ready.as_mut().unwrap();
        let slot = ready.slots.remove(&cel).unwrap();
        ready.written.set((0, 0, u64::MAX, 0));
        let without = render(&map);
        let ready = map.ready.as_mut().unwrap();
        ready.slots.insert(cel, slot);
        ready.written.set((0, 0, u64::MAX, 0));

        let (h, sprite) = d2r_assets::sprite::frame_rgba(&sheet, (cel - 400).into()).unwrap();
        assert_eq!([h.frame_width, h.height], [64, 128]);
        let x0 = W / 2 - 4 * 64 - 32 + step * 64;
        let y0 = H / 2 - 112;
        let mut changed = 0;
        let mut opaque_changed = 0;
        for (i, (a, b)) in full.chunks_exact(4).zip(without.chunks_exact(4)).enumerate() {
            if a == b {
                continue;
            }
            let (px, py) = (i % W, i / W);
            assert!((x0..x0 + 64).contains(&px) && (y0..y0 + 128).contains(&py));
            let alpha = sprite[((py - y0) * 64 + px - x0) * 4 + 3];
            assert_ne!(alpha, 0, "cel {cel} outside its sprite at {px},{py}");
            changed += 1;
            opaque_changed += usize::from(alpha == 255);
        }
        let opaque = sprite.chunks_exact(4).filter(|p| p[3] == 255).count();
        eprintln!("wagon {cel} at [{x0},{y0}] changed {changed} pixels, opaque {opaque_changed}/{opaque}");
        assert!(opaque_changed > opaque / 2);
    }
    assert!(full == render(&map));
}
