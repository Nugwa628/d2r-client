//! travel: the checks of the connected travel run (`scripts/travel_run.py`), test drivers of the `steps` move
//! script (`crate::move_script`), armed only with `--test-drivers`.
//!
//! A travel case is a route scenario `<case>.<step>` whose travel step (`*.travel`, `*.enter`, `*.portal`, `*.npc`)
//! the script times, an `AwaitLevel` that confirms the arrival, and one `TravelCheck want from kind` that logs the
//! case's verdict line (`travel case ...`):
//!
//! - the level the hero stands on is `want`, and the confirmed position is known;
//! - the hero stands near the object a player arrives beside: the destination's waypoint (kind 0), the warp back to
//!   `from` (kind 1), a portal object (kind 2: town portal, Tristram, Arcane Sanctuary, Act IV to V); kind 3 (act
//!   travel by an NPC) has no landing object; kind 4 (the return through one's own town portal) lands beside the
//!   spot where the portal stood (the 1.14d server closes the pair when its owner goes back through it);
//! - no movement command left the client between the arrival and the check that no step wrote (a stale queued
//!   click or ground goal that outlived the level change);
//! - the waypoint menu is closed after the travel.
//!
//! `WaypointCheck` logs the open menu's states per act as the panel draws them (`waypoints_panel::states_from_menu`
//! of the same 0x63 history and the same Current level), one `travel wpcheck` line.
//!
//! The landing distances are test limits (AUTHORED), not game values: the server places the hero on a warp's exit
//! walk (lvlwarp.txt `ExitWalkX`/`ExitWalkY`) and beside a waypoint or portal.

use d2r_ui::waypoints_panel::{self as wp, Destinations, WaypointMenuMessage, WaypointState};

/// What a landing is measured against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Landing {
    Waypoint,
    ReturnWarp,
    Portal,
    PortalSpot,
    None,
}

impl Landing {
    pub fn of(kind: u8) -> Self {
        match kind {
            0 => Self::Waypoint,
            1 => Self::ReturnWarp,
            2 => Self::Portal,
            4 => Self::PortalSpot,
            _ => Self::None,
        }
    }

    /// The farthest landing (Chebyshev subtiles) from the object that still passes (AUTHORED test limit).
    pub fn limit(self) -> i32 {
        match self {
            Self::Waypoint => 8,
            Self::ReturnWarp => 14,
            Self::Portal | Self::PortalSpot => 10,
            Self::None => i32::MAX,
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            Self::Waypoint => "wp",
            Self::ReturnWarp => "warp",
            Self::Portal => "portal",
            Self::PortalSpot => "portal-spot",
            Self::None => "none",
        }
    }
}

/// The facts of one case at its check.
#[derive(Clone, Debug, Default)]
pub struct CaseFacts {
    pub want: u16,
    pub from: u16,
    pub kind: u8,
    pub level: Option<u16>,
    pub position: Option<(u16, u16)>,
    pub in_town: Option<bool>,
    /// The landing object (a short name) and its Chebyshev distance from the hero.
    pub landing: Option<(String, i32)>,
    /// Movement commands written after the arrival by no step.
    pub unscripted: Vec<String>,
    /// From the travel step to the confirmed arrival.
    pub travel_ms: Option<u64>,
    pub menu_open: bool,
}

/// The failed rules of a case (empty: pass).
pub fn verdict(f: &CaseFacts) -> Vec<String> {
    let mut why = Vec::new();
    if f.level != Some(f.want) {
        why.push(format!("level {:?} is not {}", f.level, f.want));
    }
    if f.position.is_none() {
        why.push("no confirmed position".into());
    }
    let landing = Landing::of(f.kind);
    if landing != Landing::None {
        match &f.landing {
            Some((name, d)) if *d > landing.limit() => why.push(format!("landed {d} subtiles from {name} (limit {})", landing.limit())),
            Some(_) => {}
            None => why.push(format!("no {} landing object in view", landing.tag())),
        }
    }
    if !f.unscripted.is_empty() {
        why.push(format!("stale input after the arrival: {}", f.unscripted.join(", ")));
    }
    if f.menu_open {
        why.push("the waypoint menu is still open".into());
    }
    why
}

/// The case's log line (`scripts/travel_run.py` reads it).
pub fn case_line(case: &str, f: &CaseFacts) -> String {
    let why = verdict(f);
    let landing = f.landing.as_ref().map_or("none".to_string(), |(n, d)| format!("{n}@{d}"));
    let travel = f.travel_ms.map_or("?".to_string(), |ms| ms.to_string());
    format!(
        "travel case {case} {} want={} from={} kind={} level={} pos={} town={} landing={landing} travel_ms={travel} unscripted={}{}",
        if why.is_empty() { "PASS" } else { "FAIL" },
        f.want,
        f.from,
        Landing::of(f.kind).tag(),
        f.level.map_or("?".into(), |l| l.to_string()),
        f.position.map_or("?".into(), |(x, y)| format!("{x},{y}")),
        f.in_town.map_or("?", |t| if t { "1" } else { "0" }),
        f.unscripted.len(),
        if why.is_empty() { String::new() } else { format!(" why: {}", why.join("; ")) },
    )
}

/// The installed waypoint destinations (levels.txt), read once.
pub fn destinations() -> Option<&'static Destinations> {
    static D: std::sync::OnceLock<Option<Destinations>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    D.get_or_init(|| {
        Destinations::load(|p: &str| files.read(p).map_err(|e| format!("{p}: {e}")))
            .map_err(|e| eprintln!("travel: waypoint destinations not read: {e}"))
            .ok()
    })
    .as_ref()
}

/// The stair rooms of the maze tilesets in an lvlprest.txt text: `Def` -> `true` for a `Next` room (the warp
/// deeper), `false` for a `Prev` room (the warp back), from the row name (`Act 2 - Tomb Next W`).
pub fn maze_stairs(lvlprest: &str) -> std::collections::BTreeMap<u16, bool> {
    let mut lines = lvlprest.trim_start_matches('\u{feff}').lines();
    let Some(header) = lines.next() else { return Default::default() };
    let col = |n: &str| header.split('\t').position(|c| c.trim() == n);
    let (Some(name), Some(def)) = (col("Name"), col("Def")) else { return Default::default() };
    lines
        .filter_map(|l| {
            let c: Vec<&str> = l.split('\t').collect();
            let words: Vec<&str> = c.get(name)?.split_whitespace().collect();
            let next = if words.contains(&"Next") { true } else if words.contains(&"Prev") { false } else { return None };
            Some((c.get(def)?.trim().parse().ok()?, next))
        })
        .collect()
}

/// [`maze_stairs`] of the installed lvlprest.txt, read once.
pub fn maze_stair(def: u16) -> Option<bool> {
    static S: std::sync::OnceLock<std::collections::BTreeMap<u16, bool>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    S.get_or_init(|| {
        files
            .read("data/global/excel/lvlprest.txt")
            .map_err(|e| eprintln!("travel: lvlprest.txt not read: {e}"))
            .ok()
            .map(|b| maze_stairs(&String::from_utf8_lossy(&b)))
            .unwrap_or_default()
    })
    .get(&def)
    .copied()
}

#[cfg(feature = "world")]
struct ActiveTravelFiles<'a>(&'a d2r_assets::gamefiles::GameFiles);

#[cfg(feature = "world")]
impl d2r_assets::source::AssetSource for ActiveTravelFiles<'_> {
    fn read(&mut self, path: &str) -> d2r_assets::Result<d2r_assets::source::AssetBytes> {
        let bytes = self.0.read(path)?;
        Ok(d2r_assets::source::AssetBytes::new(path, bytes))
    }
}

#[cfg(feature = "world")]
fn outdoor_tables() -> Option<&'static d2r_map::generation::outdoor_official::Tables> {
    static TABLES: std::sync::OnceLock<Option<d2r_map::generation::outdoor_official::Tables>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES
        .get_or_init(|| {
            let mut src = ActiveTravelFiles(files);
            d2r_map::generation::outdoor_official::Tables::load(&mut src)
                .map_err(|e| eprintln!("travel: level tables not read: {e}"))
                .ok()
        })
        .as_ref()
}

/// Pre-warms waypoint destination, maze-stair, and warp-search tables once game files are active.
pub(crate) fn prewarm() {
    if d2r_assets::gamefiles::active().is_none() {
        return;
    }
    let _ = destinations();
    let _ = maze_stair(0);
    #[cfg(feature = "world")]
    {
        let _ = outdoor_tables();
    }
}

/// One `travel wpcheck` line: per act the panel's states of the menu (`k` known of `n`, the Current level, the
/// levels not activated).
pub fn wp_check_line(d: &Destinations, object: u32, history: [u16; 8], current_level: Option<u16>) -> String {
    let states = wp::states_from_menu(d, &WaypointMenuMessage { unit_id: object, history }, current_level);
    let mut acts = Vec::new();
    let mut missing = Vec::new();
    let mut current = Vec::new();
    for a in 0..d.acts() {
        let rows = d.act(a);
        let mut known = 0;
        for r in rows {
            match states.get(usize::from(r.waypoint)).copied().unwrap_or_default() {
                WaypointState::Unlocked => known += 1,
                WaypointState::Current => {
                    known += 1;
                    current.push(r.level_id);
                }
                WaypointState::Locked | WaypointState::Unknown => missing.push(r.level_id),
            }
        }
        acts.push(format!("A{}:{known}/{}", a + 1, rows.len()));
    }
    let want_current = current_level.filter(|l| d.by_level(*l).is_some());
    format!(
        "travel wpcheck {} current={current:?} hero_level={current_level:?} current_ok={} missing={missing:?}",
        acts.join(" "),
        want_current.is_none_or(|l| current == [l]),
    )
}

/// The levels a warp search for `target` accepts: a Tal Rasha tomb (66) stands for any of the seven tombs.
pub fn warp_targets(target: u16) -> Vec<u16> {
    if target == 66 { (66..=72).collect() } else { vec![target] }
}

/// The rect (plan tiles `[x, y, w, h]`) of the joined plan's level that holds plan tile `tile`; None when the plan
/// names no level there.
pub fn level_rect_at(levels: &[(String, [i64; 4])], tile: [i64; 2]) -> Option<[i64; 4]> {
    levels.iter().map(|(_, r)| *r).find(|&[x, y, w, h]| (x..x + w).contains(&tile[0]) && (y..y + h).contains(&tile[1]))
}

/// The act subtiles of the warps in the hero's level `level` that lead to `target`, nearest first.
///
/// A joined plan (several levels of one act in one `MapPlan`) keeps the `vis` of its level with out rooms, while
/// every room keeps the warp-slot bits of its own level, so the warp search runs on the level that holds the hero:
/// its pieces (by the rect `plan_levels` gives it) and its levels.txt `Vis` row.
///
/// - The DS1 warp cells of the level's preset pieces whose slot names the target (`entrance::entrance_warps`):
///   cave mouths, tomb and maze stair rooms, the Durance entrance.
/// - Else the centres of the level's pieces and out rooms that carry the target's warp-slot bit.
#[cfg(feature = "world")]
pub fn warps_toward(plan: &d2r_map::placement::MapPlan, levels: &[(String, [i64; 4])], level: u16, hero: (u16, u16), target: u16) -> Vec<(u16, u16)> {
    use std::collections::HashMap;
    use std::sync::Mutex;
    type Key = (u32, [i32; 2], u16, u16);
    static FOUND: Mutex<Option<HashMap<Key, Vec<(u16, u16)>>>> = Mutex::new(None);
    let tile = [i64::from(hero.0) / 5 - i64::from(plan.origin_tiles[0]), i64::from(hero.1) / 5 - i64::from(plan.origin_tiles[1])];
    let rect = level_rect_at(levels, tile);
    let key = (plan.seed, plan.origin_tiles, level, target);
    let cached = FOUND.lock().ok().and_then(|g| g.as_ref().and_then(|m| m.get(&key).cloned()));
    let mut found = match cached {
        Some(v) => v,
        None => {
            let files = d2r_assets::gamefiles::active();
            let tables = outdoor_tables();
            let v = match (files, tables) {
                (Some(files), Some(tables)) => level_warps(plan, rect, tables, &mut ActiveTravelFiles(files), level, target),
                _ => Vec::new(),
            };
            if let Ok(mut g) = FOUND.lock() {
                g.get_or_insert_with(HashMap::new).insert(key, v.clone());
            }
            v
        }
    };
    let d = |p: &(u16, u16)| (i32::from(p.0) - i32::from(hero.0)).abs().max((i32::from(p.1) - i32::from(hero.1)).abs());
    found.sort_by_key(d);
    found
}

#[cfg(feature = "world")]
fn level_warps(
    plan: &d2r_map::placement::MapPlan,
    rect: Option<[i64; 4]>,
    tables: &d2r_map::generation::outdoor_official::Tables,
    src: &mut dyn d2r_assets::source::AssetSource,
    level: u16,
    target: u16,
) -> Vec<(u16, u16)> {
    let Some(row) = tables.levels.get(&i32::from(level)) else { return Vec::new() };
    let inside = |t: [i32; 2]| rect.is_none_or(|[x, y, w, h]| (x..x + w).contains(&i64::from(t[0])) && (y..y + h).contains(&i64::from(t[1])));
    let act = |t: [i32; 2], centre: [i32; 2]| -> Option<(u16, u16)> {
        let x = (plan.origin_tiles[0] + t[0]) * 5 + centre[0];
        let y = (plan.origin_tiles[1] + t[1]) * 5 + centre[1];
        Some((u16::try_from(x).ok()?, u16::try_from(y).ok()?))
    };
    let pieces: Vec<_> = plan.pieces.iter().filter(|p| inside(p.tile_origin())).cloned().collect();
    let sub = d2r_map::placement::MapPlan { level, vis: row.vis, pieces, ..plan.clone() };
    let targets = warp_targets(target);
    let mut out = Vec::new();
    for &t in &targets {
        match d2r_map::generation::entrance::entrance_warps(src, tables, &sub, i32::from(t)) {
            Ok(ws) => out.extend(ws.iter().filter_map(|w| act(w.tile(), [2, 2]))),
            Err(e) => eprintln!("travel: warp cells of level {level} toward {t}: {e}"),
        }
    }
    if !out.is_empty() {
        return out;
    }
    let bits: u32 = (0..8).filter(|&k| targets.iter().any(|&t| row.vis[k] == i32::from(t))).map(|k| 0x10u32 << k).sum();
    if bits == 0 {
        return out;
    }
    for p in sub.pieces.iter().filter(|p| p.room_flags & bits != 0) {
        let [sx, sy] = p.size_tiles.unwrap_or([8, 8]);
        out.extend(act(p.tile_origin(), [sx * 5 / 2, sy * 5 / 2]));
    }
    for (r, f) in plan.wild.rooms.iter().zip(&plan.wild.room_flags) {
        if f & bits != 0 && inside([r.x * 8, r.y * 8]) {
            out.extend(act([r.x * 8, r.y * 8], [20, 20]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warp_search_targets_and_the_joined_level_under_the_hero() {
        assert_eq!(warp_targets(66), (66..=72).collect::<Vec<u16>>());
        assert_eq!(warp_targets(100), vec![100]);
        let levels = vec![("Blood Moor".to_string(), [0, 0, 64, 80]), ("Cold Plains".to_string(), [64, 0, 80, 80])];
        assert_eq!(level_rect_at(&levels, [10, 10]), Some([0, 0, 64, 80]));
        assert_eq!(level_rect_at(&levels, [64, 79]), Some([64, 0, 80, 80]));
        assert_eq!(level_rect_at(&levels, [144, 0]), None);
        assert_eq!(level_rect_at(&[], [0, 0]), None);
    }

    #[test]
    fn the_return_through_an_own_town_portal_lands_beside_its_spot() {
        assert_eq!(Landing::of(4), Landing::PortalSpot);
        let mut f = CaseFacts { want: 129, from: 109, kind: 4, level: Some(129), position: Some((12599, 11939)), ..Default::default() };
        assert!(verdict(&f)[0].contains("no portal-spot landing"));
        f.landing = Some(("town portal spot".into(), 2));
        assert!(verdict(&f).is_empty());
        f.landing = Some(("town portal spot".into(), 11));
        assert_eq!(verdict(&f).len(), 1);
    }

    #[test]
    fn maze_stairs_read_next_and_prev_rooms_by_name() {
        let text = "Name\tDef\tLevelId\nAct 2 - Tomb Prev SEW\t444\t0\nAct 2 - Tomb Next W\t448\t0\nAct 2 - Tomb Treasure\t452\t0\n";
        let m = maze_stairs(text);
        assert_eq!(m.get(&444), Some(&false));
        assert_eq!(m.get(&448), Some(&true));
        assert_eq!(m.get(&452), None);
        assert!(maze_stairs("Name\n").is_empty());
    }
    use super::*;

    fn dests() -> Destinations {
        Destinations::parse("Name\tId\tAct\tWaypoint\tLevelName\nRogue\t1\t0\t0\ta\nCold\t3\t0\t1\tb\nLut\t40\t1\t9\tc\nNone\t2\t0\t255\td\n").unwrap()
    }

    #[test]
    fn a_waypoint_case_passes_beside_the_waypoint_and_fails_far_from_it() {
        let mut f = CaseFacts { want: 3, from: 1, kind: 0, level: Some(3), position: Some((100, 100)), landing: Some(("wp".into(), 3)), ..Default::default() };
        assert!(verdict(&f).is_empty());
        assert!(case_line("a1.wp3", &f).contains(" PASS "));
        f.landing = Some(("wp".into(), 30));
        assert_eq!(verdict(&f).len(), 1);
        f.landing = None;
        assert!(verdict(&f)[0].contains("no wp landing"));
    }

    #[test]
    fn stale_sends_wrong_levels_and_an_open_menu_fail() {
        let f = CaseFacts {
            want: 8,
            from: 2,
            kind: 1,
            level: Some(2),
            position: Some((1, 1)),
            landing: Some(("warp".into(), 3)),
            unscripted: vec!["0x03 Run".into()],
            menu_open: true,
            ..Default::default()
        };
        let why = verdict(&f);
        assert_eq!(why.len(), 3, "{why:?}");
        let line = case_line("a1.den", &f);
        assert!(line.contains(" FAIL ") && line.contains("stale input") && line.contains("unscripted=1"), "{line}");
    }

    #[test]
    fn act_travel_needs_no_landing_object() {
        let f = CaseFacts { want: 40, from: 1, kind: 3, level: Some(40), position: Some((5, 5)), ..Default::default() };
        assert!(verdict(&f).is_empty());
    }

    #[test]
    fn wpcheck_counts_known_rows_per_act_and_marks_current() {
        let d = dests();
        let mut h = [0u16; 8];
        h[0] = 0x102;
        h[1] = 0b11; // waypoints 0 and 1
        let line = wp_check_line(&d, 7, h, Some(3));
        assert!(line.contains("A1:2/2 A2:0/1"), "{line}");
        assert!(line.contains("current=[3]") && line.contains("current_ok=true") && line.contains("missing=[40]"), "{line}");
        let line = wp_check_line(&d, 7, h, Some(40));
        assert!(line.contains("current=[]") && line.contains("current_ok=false"), "{line}");
    }
}
