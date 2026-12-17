use super::scene;
use d2r_game::{objcol, path::{UnitSize, pattern_cells}, walkability::CollisionGrid};

type Offset = [i64; 2];

fn footprint(s: &scene::Scene, objects: &objcol::ObjectCollisionTable) -> Result<Vec<Offset>, String> {
    let mut cells = vec![[0, 0]];
    let monsters = std::cell::OnceCell::new();
    let actor = |out: &mut Vec<Offset>, at: [i32; 2], size| {
        let [x, y] = at.map(i64::from);
        out.push([x, y]);
        out.extend(pattern_cells([0, 0], size).map(|[a, b]| [x + i64::from(a), y + i64::from(b)]));
    };
    actor(&mut cells, s.hero.at, UnitSize::Small);
    // The server adds every offset to the same anchor, including delayed spawns.
    for u in &s.units {
        match &u.kind {
            scene::Kind::Player { .. } => actor(&mut cells, u.at, UnitSize::Small),
            scene::Kind::Monster { class } => {
                let catalog = monsters.get_or_init(|| d2r_assets::monster_catalog::MonsterCatalog::from_active("enUS"));
                let size = catalog.as_ref().and_then(|c| c.resolve_wire(u32::from(*class)).ok())
                    .and_then(|m| m.size_x).map(UnitSize::from_size_x).unwrap_or(UnitSize::Small);
                actor(&mut cells, u.at, size);
            }
            scene::Kind::Object { class, .. } => {
                let row = objects.row(i32::from(*class)).ok_or_else(|| format!("unknown object {class}"))?;
                let at = u.at.map(i64::from);
                cells.push(at);
                if row.blocks_in_mode(usize::from(u.mode)) {
                    let ([x0, y0], [x1, y1]) = objcol::bounding_box(at, row.size);
                    for y in y0..=y1 {
                        cells.extend((x0..=x1).map(|x| [x, y]));
                    }
                }
            }
        }
    }
    cells.sort_unstable();
    cells.dedup();
    Ok(cells)
}

struct Floor {
    grid: CollisionGrid,
    origin: [i32; 2], // act subtiles
    rooms: Vec<[i32; 4]>, // act tiles
    preferred: [i32; 2],
    offsets: Vec<Offset>,
}

impl Floor {
    fn fits(&self, at: [i32; 2]) -> bool {
        self.rejected(at).is_none()
    }

    fn rejected(&self, at: [i32; 2]) -> Option<Offset> {
        let [x, y] = at.map(i64::from);
        let [ox, oy] = self.origin.map(i64::from);
        self.offsets.iter().find_map(|&[a, b]| {
            let open = u16::try_from(x + a).is_ok() && u16::try_from(y + b).is_ok()
                && self.grid.cell_open(x + a - ox, y + b - oy);
            (!open).then_some([x + a - ox, y + b - oy])
        })
    }

    fn choose(&self) -> Option<[i32; 2]> {
        let [px, py] = self.preferred;
        if self.rooms.iter().any(|&[x, y, w, h]| {
            (x * 5..(x + w) * 5).contains(&px) && (y * 5..(y + h) * 5).contains(&py)
        }) && self.fits(self.preferred) {
            return Some(self.preferred);
        }

        // Clip each room to anchors whose complete footprint fits the grid and the wire.
        let mut lo = [0_i64; 2];
        let mut hi = [i64::from(u16::MAX); 2];
        let size = [self.grid.width, self.grid.height];
        for off in &self.offsets {
            for i in 0..2 {
                let origin = i64::from(self.origin[i]);
                lo[i] = lo[i].max(origin.max(0) - off[i]);
                hi[i] = hi[i].min((origin + i64::from(size[i]) - 1).min(i64::from(u16::MAX)) - off[i]);
                if lo[i] > hi[i] {
                    return None;
                }
            }
        }
        let distance = |x: i32, y: i32| {
            let dx = i64::from(x) - i64::from(px);
            let dy = i64::from(y) - i64::from(py);
            dx * dx + dy * dy
        };
        let mut ranges = Vec::new();
        for &[left, top, w, h] in &self.rooms {
            let x0 = (left * 5).max(lo[0] as i32);
            let y0 = (top * 5).max(lo[1] as i32);
            let x1 = ((left + w) * 5 - 1).min(hi[0] as i32);
            let y1 = ((top + h) * 5 - 1).min(hi[1] as i32);
            if x0 <= x1 && y0 <= y1 {
                ranges.push((distance(px.clamp(x0, x1), py.clamp(y0, y1)), x0, x1, y0, y1));
            }
        }
        ranges.sort_unstable();
        let mut best: Option<(i64, [i32; 2])> = None;
        for (min, x0, x1, y0, y1) in ranges {
            if best.is_some_and(|(d, _)| min > d) {
                break;
            }
            for y in y0..=y1 {
                if best.is_some_and(|(d, _)| distance(px.clamp(x0, x1), y) > d) {
                    continue;
                }
                for x in x0..=x1 {
                    let key = (distance(x, y), [x, y]);
                    if best.is_none_or(|k| key < k) && self.fits([x, y]) {
                        best = Some(key);
                    }
                }
            }
        }
        best.map(|(_, at)| at)
    }
}

#[cfg(d2r_world_host)]
fn load(root: &std::path::Path, g: &mut d2r_map::generation::seed_world::SeedGenerator, s: &scene::Scene)
    -> Result<Floor, Box<dyn std::error::Error>>
{
    use d2r_map::generation::{
        seed_pairing::UserSeed, seed_world::PlanOptions, window_packets::RingOutputs,
        window_producer::{self as wp, EngineConfig, ProducerInputs, TerrainCompute, WindowEngine, variation_factory},
        world::{ORIGIN_TILE, WorldConfig},
    };
    struct CollisionOnly;
    impl TerrainCompute for CollisionOnly {
        fn compute(&self, _: &[u8]) -> wp::Result<RingOutputs> {
            Err(wp::ProducerError::Unresolved("stage collision requires no terrain compute".into()))
        }
        fn label(&self) -> String { "stage collision".into() }
    }

    let files = d2r_assets::gamefiles::active().ok_or("no installed tables")?;
    let inputs = ProducerInputs::from_window_sources(root, WorldConfig::default(), std::sync::Arc::new(CollisionOnly))?;
    let opts = PlanOptions { variation: variation_factory(inputs.source.clone()) };
    let level = g.level_plan(UserSeed::CommandLine(s.seed), usize::from(s.difficulty), i32::from(s.level), &opts)?;
    let bounds = level.layout.rect;
    let rooms: Vec<_> = level.layout.pieces.iter().filter_map(|piece| {
        let [x, y] = piece.origin?;
        let [w, h] = piece.instance_size?;
        Some([bounds[0] + x, bounds[1] + y, w, h])
    }).collect();
    let preferred = super::maze_anchor(bounds, &rooms, s.hero.at).unwrap_or_else(|| super::stage_center(bounds));
    let engine = WindowEngine::new(inputs.with_plan(level.plan)?, EngineConfig::default());
    let wp::PieceProvider::Plan(plan) = &engine.inputs().pieces else {
        return Err("missing stage plan".into());
    };
    let p = &plan.plan;
    // Use the same single-piece opening bytes as world_host::generated.
    // The DT1 row reversal already happened in the map reader. Stamp wide bits
    // only after decoding the byte gate, retaining the original digest for comparison.
    let mut grid = {
        let gate = engine.opening_collision()?.ok_or("missing maze collision")?;
        CollisionGrid::from_bmcol(&gate.gate().to_bmcol())?
    };
    eprintln!("stage maze: static BMCOL {}x{} sha256 {}", grid.width, grid.height, grid.sha256);
    let read = |rel: &str| files.read(rel).map_err(|e| format!("{rel}: {}", e.0));
    let stamp = objcol::enabled();
    let scene_objects = s.units.iter().any(|u| matches!(&u.kind, scene::Kind::Object { .. }));
    let objects = if stamp || scene_objects { read("data/global/excel/objects.txt")? } else { Vec::new() };
    if stamp {
        let presets = p.preset_units.iter().filter(|u| u.unit_type == 2).filter_map(|u| u.objects_record.map(|r| (r, u.subtile)));
        let wild = p.wild.units.iter().filter(|u| u.unit_type == 2).map(|u| (u.id, [
            (u.room[0] as i64 - ORIGIN_TILE[0]) * 5 + u.subtile[0] as i64,
            (u.room[1] as i64 - ORIGIN_TILE[1]) * 5 + u.subtile[1] as i64,
        ]));
        let (a, b) = objcol::stamp_plan_objects(&mut grid, &objects, &read("data/global/excel/objpreset.txt")?,
            p.act as u32, presets, wild)?;
        eprintln!("stage maze: preset and wild blockers {} + {}, unknown {} + {}", a.blocked, b.blocked, a.unknown, b.unknown);
    } else {
        eprintln!("stage maze: plan object collision disabled");
    }
    let table = if scene_objects { objcol::ObjectCollisionTable::parse(&objects)? } else { Default::default() };
    let offsets = footprint(s, &table)?;
    Ok(Floor { grid, origin: p.origin_tiles.map(|v| v * 5), rooms, preferred, offsets })
}

#[cfg(d2r_world_host)]
pub(super) fn place(root: &std::path::Path, g: &mut d2r_map::generation::seed_world::SeedGenerator, s: &scene::Scene)
    -> Result<[i32; 2], Box<dyn std::error::Error>>
{
    let started = std::time::Instant::now();
    let floor = load(root, g, s)?;
    let loaded = started.elapsed();
    if let Some([x, y]) = floor.rejected(floor.preferred) {
        eprintln!("stage maze: preferred {:?} rejected at local ({x},{y}), known {:?}, bits {:?}",
            floor.preferred, floor.grid.bits(x, y).map(|_| floor.grid.known[y as usize * floor.grid.width as usize + x as usize]), floor.grid.bits(x, y));
    }
    let at = floor.choose().ok_or("no known walkable placement for the scene group, specify an anchor")?;
    eprintln!("stage maze: grid load {loaded:?}, search {:?}", started.elapsed().saturating_sub(loaded));
    eprintln!("stage maze: preferred {:?}, selected {at:?}, grid origin {:?}, {} footprint cells",
        floor.preferred, floor.origin, floor.offsets.len());
    Ok(at)
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_game::path::mask;

    fn room() -> Floor {
        Floor {
            grid: CollisionGrid { width: 15, height: 15, flags: vec![0; 225], known: vec![1; 225], sha256: String::new() },
            origin: [100, 200], rooms: vec![[20, 40, 3, 3]], preferred: [107, 207],
            offsets: vec![[0, 0], [4, -3], [-4, -3]],
        }
    }

    #[test]
    fn maze_requires_known_group_floor_and_breaks_ties_in_act_coordinates() {
        let mut f = room();
        assert_eq!(f.choose(), Some(f.preferred));
        f.grid.known[4 * 15 + 11] = 0;
        assert_eq!(f.choose(), Some([106, 207]));
        f.grid.flags[4 * 15 + 2] = mask::OBJECT;
        assert_eq!(f.choose(), Some([107, 206]));
        f.grid.known.fill(0);
        assert_eq!(f.choose(), None);
        f.grid.known.fill(1);
        f.offsets.push([i64::from(i32::MAX), 0]);
        assert_eq!(f.choose(), None);
    }

    #[test]
    fn maze_checks_hero_edges_and_delayed_object_bounds_from_anchor() {
        let s = scene::Scene::parse(r#"{"stage":1,"name":"maze","level":8,"act":0,"duration_ms":1000,
            "hero":{"class":1,"at":[0,4]},"units":[{"id":"late","object":0,"at":[-4,-3],"spawn_ms":500}]}"#,
            &scene::NoNames).unwrap();
        let objects = objcol::ObjectCollisionTable { rows: vec![objcol::ObjectCollisionRow {
            class: String::new(), name: String::new(), size: [2, 2], has_collision: [true; 8],
            is_door: false, blocks_vis: false, block_missile: false, sub_class: 0,
        }] };
        let mut f = room();
        f.offsets = footprint(&s, &objects).unwrap();
        assert!(f.fits(f.preferred));
        f.grid.flags[11 * 15 + 8] = mask::WALL;
        assert!(!f.fits(f.preferred));
        f.grid.flags.fill(0);
        f.grid.known[3 * 15 + 2] = 0;
        assert!(!f.fits(f.preferred));
        assert_ne!(f.choose().unwrap(), f.preferred);
    }

    #[test]
    fn maze_candidate_clipping_matches_exhaustive_search() {
        let mut f = room();
        f.rooms = vec![[20, 40, 1, 3], [22, 40, 1, 3]];
        f.offsets = vec![[0, 0], [1, -2]];
        for i in 0..225 {
            f.grid.known[i] = u8::from(i % 7 != 0);
            if i % 11 == 0 {
                f.grid.flags[i] = mask::DOOR;
            }
        }
        for y in 199..=215 {
            for x in 99..=115 {
                f.preferred = [x, y];
                let expected = (200..215).flat_map(|b| (100..115).map(move |a| [a, b]))
                    .filter(|p| !(105..110).contains(&p[0]) && f.fits(*p))
                    .min_by_key(|&[a, b]| ((x - a).pow(2) + (y - b).pow(2), a, b));
                assert_eq!(f.choose(), expected, "preferred {:?}", f.preferred);
            }
        }
        f.origin = [65530, 200];
        f.rooms = vec![[13106, 40, 3, 3]];
        f.offsets = vec![[0, 0], [6, 0]];
        assert_eq!(f.choose(), None);
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn maze_static_bytes_keep_dt1_orientation_and_wide_obstacles() {
        use d2r_map::generation::collision::{PieceGate, parse_dt1_collision};
        let mut dt1 = vec![0_u8; 276 + 96];
        for (i, n) in [(0, 7_u32), (4, 6), (268, 1), (272, 276)] {
            dt1[i..i + 4].copy_from_slice(&n.to_le_bytes());
        }
        dt1[276 + 40 + 3 * 5 + 2] = mask::WALL as u8;
        let tile = parse_dt1_collision(&dt1).unwrap();
        let mut gate = PieceGate { origin: [0, 0], width: 5, height: 5, flags: tile[0].flags.to_vec(), known: vec![1; 25] };
        gate.known[4] = 0;
        let mut grid = CollisionGrid::from_bmcol(&gate.to_bmcol()).unwrap();
        assert!(!grid.cell_open(2, 1));
        assert!(grid.cell_open(2, 3));
        assert!(!grid.cell_open(4, 0));
        let table = objcol::ObjectCollisionTable { rows: vec![objcol::ObjectCollisionRow {
            class: String::new(), name: String::new(), size: [2, 2], has_collision: [true; 8],
            is_door: false, blocks_vis: false, block_missile: false, sub_class: 0,
        }] };
        let report = objcol::stamp_spawned(&mut grid, &table, [objcol::ObjectSpawn { record: 0, cell: [3, 4], mode: 0 }]);
        assert_eq!(report.cells, 4);
        assert_eq!(grid.bits(2, 3), Some(mask::OBJECT));
        assert!(!grid.cell_open(2, 3));
        assert!(grid.cell_open(1, 3));
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn installed_den_groups_have_known_floor_at_server_offsets() {
        use d2r_map::generation::seed_world::SeedGenerator;
        use std::path::PathBuf;
        let root = std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from);
        for source in [
            r#"{"stage":1,"name":"pair","level":8,"act":0,"duration_ms":1000,"hero":{"class":1,"at":[0,4]},
                "units":[{"id":"h","object":275,"at":[-4,-3],"interact":2},{"id":"m","object":276,"at":[4,-3],"interact":3}]}"#,
            r#"{"stage":1,"name":"group","level":8,"act":0,"duration_ms":1000,"hero":{"class":1,"at":[-3,3]},
                "units":[{"id":"h","object":275,"at":[-4,-3],"interact":2},{"id":"a","monster":19,"at":[4,-1]},
                {"id":"b","monster":19,"at":[5,1]}]}"#,
        ] {
            let mut s = scene::Scene::parse(source, &scene::NoNames).unwrap();
            s.seed = 0x1311_0001;
            let [x, y] = super::super::stage_anchor(&s).unwrap();
            let f = load(&root, &mut SeedGenerator::open(&root).unwrap(), &s).unwrap();
            let local = |[a, b]: [i32; 2]| (i64::from(x + a - f.origin[0]), i64::from(y + b - f.origin[1]));
            let (hx, hy) = local(s.hero.at);
            assert!(f.grid.player_walkable_cell(hx, hy));
            for unit in &s.units {
                let (ux, uy) = local(unit.at);
                assert!(f.grid.cell_open(ux, uy), "{}", unit.id);
            }
            assert!(f.fits([x, y]));
            if f.fits(f.preferred) {
                assert_eq!([x, y], f.preferred);
            }
        }
    }
}
