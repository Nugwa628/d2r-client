//! Headless client bridge from one negotiated E0 to the hosted DX12 scene.
use crate::{play::movement::MovementLane, presentation::terror_entry::TerrorEntry, ruleset, wire::Wire, world::ClientWorld};
use d2_gs::d2gs::WorldEvent;
use d2_gs::d2r::{CAP_TERROR_ZONES, Event, TERROR_ZONE, TerrorLevel, TerrorZone};
use d2r_map::{environment::TimeOfDay, vis_event::VisEvent::Desecrated};
use d2r_render::world_frame::{LocalHero, WorldFrameHost, WorldOpenOptions};
use d2r_render::world_host::client::WorldScene;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[test]
#[ignore = "isolated native 95032 DX12 under gpu_run, advancing UTC, D2R_TERROR_DUMP_DIR"]
fn installed_utc_exit_restores_rendered_night() {
    let module = module_path!().split_once("::").unwrap().1;
    let case = format!("{module}::installed_utc_exit_restores_rendered_night");
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert_eq!(
        args,
        ["realm", "--ignored", "--exact", "--test-threads=1", "--nocapture", case.as_str(), "--", "--d2r"]
    );
    std::thread::Builder::new().stack_size(64 << 20).spawn(run).unwrap().join().unwrap().unwrap();
}

fn run() -> Result<(), String> {
    ruleset::startup_args().unwrap();
    d2r_assets::gamefiles::require();
    assert!(!d2r_assets::gamefiles::offline());
    ruleset::bind_installed_profile().unwrap();
    let profile = ruleset::game_profile();
    assert_eq!(profile.build, 95032);
    assert_ne!(profile.capabilities & CAP_TERROR_ZONES, 0);
    assert!(std::env::var_os("D2R_NIGHT_PLAN").is_none());
    let dir = PathBuf::from(std::env::var_os("D2R_TERROR_DUMP_DIR").expect("fresh output directory"));
    std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    let options = WorldOpenOptions {
        root: PathBuf::from(std::env::var_os("D2R_CLIENT_WORLD_ROOT").expect("installed root")),
        extent: [1920, 1080],
        backend: crate::presentation::WORLD_BACKEND.into(),
        seed: 1_014_991_838,
        level: "3".into(),
        difficulty: "0".into(),
    };
    assert_eq!(options.plan_level(), "3");
    let mut host = WorldScene::open(options)?;
    ruleset::set_negotiated_caps(profile.capabilities);
    let result = (|| -> Result<(), String> {
        let start = d2r_render::world_host::generated::plan_start().ok_or("missing Cold Plains start")?;
        let at = host.plan_to_act_hd(start);
        host.set_focus(at);
        host.set_local_hero(Some(LocalHero { player: 1, class: 1, ground_hd: at }));
        host.set_fixed_dt(Some(1.0 / 25.0));
        let mut visit = TerrorEntry::default();
        let mut frame = |host: &mut WorldScene| -> Result<_, String> {
            let before = SystemTime::now();
            let game = crate::server_caps::terror_game();
            let after = SystemTime::now();
            let active = visit.step(Some(3), Some(3), game.as_deref());
            host.set_terrorized(active);
            let presented = host.frame(&mut |_, _, _, _| {})?.presented;
            let ready = presented && host.resident();
            let event = host.bestiary_scene().ok_or("no scene")?.0.env.vis_event.status();
            Ok((before, after, active, ready, event))
        };
        const DESECRATED: &str = "data/hd/env/vis/act1_outdoors_desecrated.json";
        let mut images = Vec::new();
        let mut capture = |host: &mut WorldScene, name: &str, expected: &str| -> Result<(), String> {
            let (scene, focus) = host.bestiary_scene().ok_or("no scene")?;
            assert_eq!(scene.env.clock.cycle().0, TimeOfDay::Night as usize);
            let (path, weight) = scene.env.dominant_profile().ok_or("missing profile")?;
            assert_eq!(path, expected);
            if expected == DESECRATED {
                assert_eq!(weight, 1.0, "dominant Desecrated profile did not fully settle");
                // Resolve the lighting biome at the same rig focus used by the environment update.
                let area = scene.env.index.resolve(focus[0], focus[2]);
                let biome = scene.env.data.biomes.get(&area.biome).ok_or("missing focus biome")?;
                let map = scene.env.vis_event.map.as_ref().ok_or("missing installed event map")?;
                assert_eq!(map.profile_for(Desecrated, &biome.name), Some(path.as_str()));
                eprintln!("installed event map {} biome {}", map.sha256, biome.name);
            }
            eprintln!("{name} position={at:?} profile={path} weight={weight}");
            let rgba = scene.read_display().map_err(|e| e.to_string())?;
            assert_eq!(rgba.len(), 1920 * 1080 * 4);
            let file = std::fs::File::create_new(dir.join(format!("{name}.png"))).map_err(|e| e.to_string())?;
            let mut enc = png::Encoder::new(std::io::BufWriter::new(file), 1920, 1080);
            enc.set_color(png::ColorType::Rgba);
            enc.set_depth(png::BitDepth::Eight);
            enc.write_header().and_then(|mut w| w.write_image_data(&rgba)).map_err(|e| e.to_string())?;
            images.push(rgba);
            Ok(())
        };
        // Mean Rec. 709 luma (0..255) of each displayed fade frame. Retail reference (row
        // terror-zone-entry-95032, night): the luma of a still view dips by about 28 % during the entry
        // fade and returns over about 3.7 s. Print the curve for comparison; do not assert its shape.
        fn trace(host: &mut WorldScene, phase: &str, frame: &mut u32, weight: f32) -> Result<(), String> {
            let rgba = host.bestiary_scene().ok_or("no scene")?.0.read_display().map_err(|e| e.to_string())?;
            let sum: f64 = rgba.chunks_exact(4)
                .map(|p| 0.2126 * f64::from(p[0]) + 0.7152 * f64::from(p[1]) + 0.0722 * f64::from(p[2]))
                .sum();
            let luma = sum / (rgba.len() / 4).max(1) as f64;
            eprintln!("terror fade trace phase={phase} frame={frame} t={:.2}s weight={weight:.4} luma={luma:.3}", f64::from(*frame) / 25.0);
            *frame += 1;
            Ok(())
        }
        let mut fade_frame = 0_u32;
        const NIGHT: &str = "data/hd/env/vis/act1_outdoors_night.json";
        let timeout = Instant::now() + Duration::from_secs(240);
        let mut stable = 0;
        while stable < 90 {
            assert!(Instant::now() < timeout, "night did not settle");
            let (_, _, active, ready, event) = frame(&mut host)?;
            assert!(!active && event.is_none());
            stable = if ready { stable + 1 } else { 0 };
        }
        capture(&mut host, "before", NIGHT)?;

        // Start the absolute deadline only after residency. Keep rendering across
        // it, without a second packet, scripted lighting event or level change.
        let mut wire = Wire::new();
        let mut world = ClientWorld::new("Wren");
        let movement = MovementLane::new(None, true, false);
        let expires_at = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 20;
        let end = UNIX_EPOCH + Duration::from_secs(expires_at);
        let zone = TerrorZone {
            enabled: true, zone_id: 3, expires_at,
            levels: vec![TerrorLevel { level_id: 3, terror_level: 45 }],
        };
        let raw = Event::TerrorZone(zone.clone()).encode().unwrap();
        let event = WorldEvent::Other(TERROR_ZONE);
        wire.before_world(&world, &event);
        world.apply(&event);
        assert!(wire.play_step(&mut world, &event, &raw, 0, &movement).is_none());
        let view = wire.publish();
        assert_eq!(wire.refused, 0);
        assert_eq!(view.native.terror_zone.as_ref(), Some(&zone));
        let mut captured = false;
        let mut expired = false;
        let mut previous = 0.0;
        stable = 0;
        let timeout = Instant::now() + Duration::from_secs(90);
        loop {
            let begin = Instant::now();
            assert!(begin < timeout, "UTC transition did not finish");
            let (before, after, active, ready, event) = frame(&mut host)?;
            assert!(ready, "lost the resident scene during the UTC observation");
            // A read spanning the second boundary may legitimately see either state.
            assert!(if active { before < end } else { after >= end });
            if active {
                assert!(!expired);
                let (kind, weight, on) = event.expect("missing entry fade");
                assert!(kind == Desecrated && on && weight >= previous);
                if previous < 1.0 {
                    trace(&mut host, "enter", &mut fade_frame, weight)?;
                }
                previous = weight;
                stable = if weight == 1.0 { stable + 1 } else { 0 };
                if stable == 90 {
                    capture(&mut host, "during", DESECRATED)?;
                    assert!(SystemTime::now() < end);
                    captured = true;
                }
            } else {
                if !expired {
                    assert!(captured && previous == 1.0);
                    let (Desecrated, weight, false) = event.expect("exit skipped the fade") else {
                        panic!("event still active on first expired frame");
                    };
                    assert!(weight > 0.0 && weight < 1.0);
                    eprintln!("single E0 deadline={expires_at} first expired frame weight={weight}");
                    fade_frame = 0;
                    expired = true;
                    stable = 0;
                }
                if let Some((kind, weight, on)) = event {
                    assert!(kind == Desecrated && !on && weight <= previous && stable == 0);
                    trace(&mut host, "exit", &mut fade_frame, weight)?;
                    previous = weight;
                } else {
                    if stable == 0 {
                        trace(&mut host, "exit", &mut fade_frame, 0.0)?;
                    }
                    stable += 1;
                    if stable == 90 { break; }
                }
            }
            std::thread::sleep(Duration::from_millis(40).saturating_sub(begin.elapsed()));
        }
        capture(&mut host, "after", NIGHT)?;
        assert_eq!(ruleset::negotiated_caps(), profile.capabilities);
        assert!(Arc::ptr_eq(&view, &wire.publish()));
        let delta = |a: usize, b: usize| -> u64 {
            images[a].chunks_exact(4).zip(images[b].chunks_exact(4))
                .map(|(x, y)| (0..3).map(|i| u64::from(x[i].abs_diff(y[i]))).sum::<u64>()).sum()
        };
        let (enter, exit, drift) = (delta(0, 1), delta(1, 2), delta(0, 2));
        eprintln!("RGB absolute differences: enter {enter}, exit {exit}, baseline drift {drift}");
        assert!(enter.min(exit) > drift);
        Ok(())
    })();
    ruleset::set_negotiated_caps(0);
    result.and(host.close())
}
