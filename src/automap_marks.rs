//! Automap markers and labels for live actors and objects.
//!
//! The classic NPC rule skips dead monsters (mode 12) and units with flag 21. It marks nearby `interact` classes
//! except 0x219..=0x21B with a cross and, with `AutoMapPartyNames` enabled, a gold name 18 classic pixels above
//! the unit. The bank (object 267) has only a white label (`objects.json` id 3315, key `stash`). D2R parity is
//! unconfirmed.
//!
//! # Installed HD art and layout
//!
//! - `units.sprite` has eight crosses in order of self, party, corpse, mercenary, party pet, hostile, NPC and
//!   shrine. Frame 6 is white, frame 3 is (0x44, 0x70, 0x74) and frame 4 is (0x48, 0xA0, 0x34).
//! - `automaphd.json` uses the Chat size for `unitLabelFont`, 80 for `unitLabelOffset` and 0.5 for
//!   `unitLabelBackgroundOpacity`.
//!
//! # Drawing
//!
//! - [`marks`] uses the client's live actors and the stash tracker.
//! - The automap draws a frame-6 cross per NPC (`ui::automap`); the window draws the labels after the automap
//!   pass (`ui::automap_labels`).
//!
//! # UNRESOLVED / HYPOTHESIS
//!
//! - Unit flag 21 is not tracked by the client: such units are not skipped.
//! - Positions are the last server positions (the classic uses the client's unit path position).
//! - The Chat setting specifies size. The Formal face and `$FontColorGold` / `$FontColorWhite` are tentative.
//!
//! Off: `D2R_AUTOMAP_MARKS=0`.
use crate::monster_view::ActorSync;

/// The off switch (module note).
pub fn on() -> bool {
    on_val(std::env::var("D2R_AUTOMAP_MARKS").ok().as_deref())
}

fn on_val(v: Option<&str>) -> bool {
    v.map_or(true, |v| v.trim() != "0")
}

/// Off switch for live server object icons on the automap (portals 339, active/used shrines 310/311,
/// full/empty wells 309/308, waypoints 307, quest objects). Default ON; `D2R_AUTOMAP_LIVE_OBJECTS=0` off.
pub fn live_objects_on() -> bool {
    on_val(std::env::var("D2R_AUTOMAP_LIVE_OBJECTS").ok().as_deref())
}

/// What a mark shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    /// An `interact` monster: the NPC cross and its localized class name (`None`: unresolved, cross only).
    Npc(Option<String>),
    /// The local player's living hireling/mercenary: cyan cross (`units.sprite` frame 3), no label.
    Merc,
    /// The stash (objects.txt 267): the `stash` string, no cross.
    Stash,
    /// Live server object icon (`defaultNN/tiles.sprite` cel for portals 339, shrines 310/311,
    /// wells 309/308, waypoints 307, quest objects). `replace_static` suppresses a stale static DS1 cel at the same tile.
    ObjectCel { cel: u16, replace_static: Option<u16> },
    /// Classic portal marker, the shrine-coloured X cross (`units.sprite` frame 7)
    /// for Town Portal 59 and Red Portal 60 ([`classic_portal_mark`]).
    PortalCross,
}

/// Town Portal (59) uses the yellow shrine cross. Red Portal (60) uses it outside Abaddon (125), Pit of Acheron
/// (126), Infernal Pit (127), Frigid Highlands (111), Arreat Plateau (112) and Frozen Tundra (117). D2R parity
/// is unconfirmed. In objects.txt, `AutoMap` is 0 for 59/60/321/377/563/565/566 and 339 for 298/342.
/// Set `D2R_AUTOMAP_PORTAL_CROSS=0` to use cel 339 for all portals.
pub fn portal_cross_on() -> bool {
    on_val(std::env::var("D2R_AUTOMAP_PORTAL_CROSS").ok().as_deref())
}

/// Classic red-portal levels without a unit marker (module note of [`portal_cross_on`]).
const RED_PORTAL_UNMARKED: [u16; 6] = [125, 126, 127, 111, 112, 117];

/// The classic portal rule: `Some(true)` = X cross, `Some(false)` = no unit marker (and no forced cel),
/// `None` = not a classic portal record (the [`object_automap_cel`] rule applies).
pub fn classic_portal_mark(record: u16, level: Option<u16>) -> Option<bool> {
    match record {
        59 => Some(true),
        60 => Some(!level.is_some_and(|l| RED_PORTAL_UNMARKED.contains(&l))),
        321 | 377 | 563 | 565 | 566 => Some(false),
        _ => None,
    }
}

/// Smooth live walk state captured from `ActorInput::path` so moving marks (mercenary, wandering NPCs)
/// track their rendered position between `PointerSnapshot` rebuilds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Walk {
    pub to: [f32; 2],
    pub speed: f32,
    pub at: std::time::Instant,
}

/// One automap mark at a server position (act subtiles).
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub subtile: [f32; 2],
    pub walk: Option<Walk>,
    pub kind: Kind,
}

impl Mark {
    /// Current act subtile at `now`, advancing smoothly along `walk` when walking.
    pub fn subtile_at(&self, now: std::time::Instant) -> [f32; 2] {
        let Some(w) = self.walk else { return self.subtile };
        let dt = now.saturating_duration_since(w.at).as_secs_f32();
        let dx = w.to[0] - self.subtile[0];
        let dy = w.to[1] - self.subtile[1];
        let dist = dx.hypot(dy);
        if dist <= 1e-4 || w.speed <= 0. {
            return w.to;
        }
        let t = (dt * w.speed / dist).clamp(0., 1.);
        [self.subtile[0] + dx * t, self.subtile[1] + dy * t]
    }
}

fn actor_mark(a: &crate::monster_view::ActorInput, now_ms: u64, now: std::time::Instant, kind: Kind) -> Mark {
    let subtile = a.drawn(now_ms);
    let walk = a.path.map(|p| Walk { to: p.to, speed: p.speed, at: now });
    Mark { subtile, walk, kind }
}

/// The classes the classic NPC branch leaves out (0x219..=0x21B = Ancient Statues; 377..=378 = Act II dummy
/// palace guards `act2guard4`/`act2guard5` whose `NameStr` is `"Dummy"` -> `"an evil force"`).
const NOT_NPC: std::ops::RangeInclusive<u16> = 0x219..=0x21B;
const DUMMY_GUARDS: std::ops::RangeInclusive<u16> = 377..=378;

/// Whether an interactive monster class gets an NPC marker.
pub fn include_npc(corpse: bool, interact: bool, class_id: u16) -> bool {
    !corpse && interact && !NOT_NPC.contains(&class_id) && !DUMMY_GUARDS.contains(&class_id)
}

pub(crate) const SEWER_STAIRS: u16 = 366;

/// Maps a live server object (`0x51`/`0x0E`) to its HD automap icon cel
/// (`default03/tiles.sprite` / `objects.txt` `AutoMap` column) and optional static DS1 cel to replace.
/// - Portals (`59` TownPortal, `60` PortalPermanent, `298` Arcane, `321`, `342` HellGate, `377`, `563` FinalPortal,
///   `565`, `566`): cel `339` (glowing portal archway).
/// - Shrines (`SubClass & 1` / `AutoMap == 310`): mode 0 -> active gold `310`, mode != 0 -> used amber `311`.
/// - Wells (`OperateFn == 22` / `AutoMap == 309`): mode 0 -> full cyan `309`, mode != 0 -> empty `308`.
/// - Waypoints (`AutoMap == 307`): cel `307` (drawn over Act II/IV/V town pictures).
/// - Sewer stairs (366): require confirmed mode 2. Ordinary trapdoors (74) share the same cel.
/// - Other quest objects with `AutoMap != 0` (excluding Bank `319` which has its own Stash rule): `AutoMap` cel.
pub fn object_automap_cel(
    record: u16,
    base_automap: u16,
    is_portal: bool,
    is_shrine: bool,
    is_well: bool,
    mode: u8,
) -> Option<(u16, Option<u16>)> {
    if record == SEWER_STAIRS && mode != 2 {
        return None;
    }
    if is_portal || matches!(record, 59 | 60 | 298 | 321 | 342 | 377 | 563 | 565 | 566) {
        return Some((339, (base_automap != 0).then_some(base_automap)));
    }
    if is_shrine || base_automap == 310 {
        let cel = if mode == 0 { 310 } else { 311 };
        return Some((cel, Some(310)));
    }
    if is_well || base_automap == 309 {
        let cel = if mode == 0 { 309 } else { 308 };
        return Some((cel, Some(309)));
    }
    if base_automap == 307 {
        return Some((307, Some(307)));
    }
    if base_automap != 0 && base_automap != 319 {
        return Some((base_automap, Some(base_automap)));
    }
    None
}

/// The classic rule (module note) over the live actors and the stash.
pub fn marks(actors: &ActorSync, stash: Option<[f32; 2]>, now_ms: u64) -> Vec<Mark> {
    if !on() {
        return Vec::new();
    }
    let now = std::time::Instant::now();
    let mut out: Vec<Mark> = actors
        .actors()
        .filter(|a| {
            include_npc(a.corpse(), a.class.interact, a.class.class.0)
                && a.class.name.as_deref() != Some("an evil force")
        })
        .map(|a| actor_mark(a, now_ms, now, Kind::Npc(a.class.name.clone())))
        .collect();
    out.extend(stash.map(|subtile| Mark { subtile, walk: None, kind: Kind::Stash }));
    out
}

/// The local player's living mercenary gets a cyan cross (`units.sprite` frame 3) without a label.
pub fn merc_mark(actors: &ActorSync, hireling_id: Option<u32>, now_ms: u64) -> Option<Mark> {
    if !on() {
        return None;
    }
    let id = hireling_id?;
    let now = std::time::Instant::now();
    actors
        .actors()
        .find(|a| a.key.id.0 == id && !a.corpse() && !a.dying())
        .map(|a| actor_mark(a, now_ms, now, Kind::Merc))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_npc_filter_and_kill_switch() {
        assert!(on_val(None));
        assert!(on_val(Some("1")));
        assert!(!on_val(Some("0")));
        assert!(!on_val(Some(" 0 ")));

        assert!(include_npc(false, true, 154), "living interact NPC (Charsi)");
        assert!(!include_npc(true, true, 154), "dead/corpse NPC skipped");
        assert!(!include_npc(false, false, 1), "non-interact monster skipped");
        for excluded in 0x219..=0x21B {
            assert!(!include_npc(false, true, excluded), "classic excluded class 0x{excluded:X}");
        }
        for dummy_guard in 377..=378 {
            assert!(!include_npc(false, true, dummy_guard), "dummy guard class {dummy_guard} excluded");
        }
        assert!(include_npc(false, true, 0x218));
        assert!(include_npc(false, true, 0x21C));

        // Live server object cels: portals, shrines (active/used), wells (full/empty), waypoints, quest objects.
        assert_eq!(object_automap_cel(59, 0, true, false, false, 2), Some((339, None)));
        assert_eq!(object_automap_cel(60, 0, true, false, false, 2), Some((339, None)));
        assert_eq!(object_automap_cel(342, 339, false, false, false, 2), Some((339, Some(339))));
        assert_eq!(object_automap_cel(2, 310, false, true, false, 0), Some((310, Some(310))));
        assert_eq!(object_automap_cel(2, 310, false, true, false, 2), Some((311, Some(310))));
        assert_eq!(object_automap_cel(111, 309, false, false, true, 0), Some((309, Some(309))));
        assert_eq!(object_automap_cel(111, 309, false, false, true, 2), Some((308, Some(309))));
        assert_eq!(object_automap_cel(119, 307, false, false, false, 2), Some((307, Some(307))));
        assert_eq!(object_automap_cel(267, 319, false, false, false, 0), None);
        for mode in [0, 1, 2, 3, 7, u8::MAX] {
            assert_eq!(object_automap_cel(366, 223, false, false, false, mode), (mode == 2).then_some((223, Some(223))));
            assert_eq!(object_automap_cel(74, 223, false, false, false, mode), Some((223, Some(223))));
        }
    }

    #[test]
    fn walking_merc_mark_advances_smoothly_along_path() {
        let t0 = std::time::Instant::now();
        let m = Mark {
            subtile: [100., 200.],
            walk: Some(Walk { to: [110., 200.], speed: 10., at: t0 }),
            kind: Kind::Merc,
        };
        assert_eq!(m.subtile_at(t0), [100., 200.]);
        let mid = m.subtile_at(t0 + std::time::Duration::from_millis(500));
        assert!((mid[0] - 105.).abs() < 1e-3 && (mid[1] - 200.).abs() < 1e-3, "mid={mid:?}");
        assert_eq!(m.subtile_at(t0 + std::time::Duration::from_secs(2)), [110., 200.]);
    }

    #[test]
    fn installed_town_npcs_carry_monstats_interact_flag() {
        let game = d2r_assets::gamefiles::require();
        let catalog = d2r_assets::monster_catalog::MonsterCatalog::load(
            game,
            d2r_assets::monster_catalog::DEFAULT_LANGUAGE,
        );
        for (id, expected) in [
            (146, "Deckard Cain"), (147, "Gheed"), (148, "Akara"), (150, "Kashya"), (154, "Charsi"), (155, "Warriv"),
            (176, "Atma"), (177, "Drognan"), (178, "Fara"), (198, "Greiz"), (199, "Elzix"), (201, "Jerhyn"),
            (252, "Asheara"), (253, "Hratli"), (254, "Alkor"), (255, "Ormus"),
            (257, "Halbu"), (405, "Jamella"), (251, "Tyrael"),
            (511, "Larzuk"), (512, "Anya"), (513, "Malah"), (514, "Nihlathak"), (515, "Qual-Kehk"),
        ] {
            let entry = catalog
                .resolve(d2r_assets::monster_catalog::MonsterClassId(id))
                .unwrap_or_else(|e| panic!("class {id} ({expected}): {e}"));
            assert!(entry.interact, "class {id} ({expected}) must have monstats interact=1");
            assert!(include_npc(false, entry.interact, id as u16), "class {id} ({expected}) must be included");
            assert_eq!(entry.name.as_deref(), Some(expected), "class {id} localized name");
        }
        let fallen = catalog
            .resolve(d2r_assets::monster_catalog::MonsterClassId(19))
            .expect("Fallen");
        assert!(!fallen.interact, "Fallen must not have interact=1");
    }

    #[test]
    fn classic_portal_marks_town_and_red_portals_with_the_shrine_cross() {
        use super::classic_portal_mark as m;
        assert_eq!(m(59, Some(1)), Some(true), "town portal: cross");
        assert_eq!(m(59, None), Some(true));
        assert_eq!(m(60, Some(39)), Some(true), "Moo Moo Farm / Cow portal: cross");
        assert_eq!(m(60, Some(109)), Some(true), "Harrogath red portal: cross");
        for l in [125, 126, 127, 111, 112, 117] {
            assert_eq!(m(60, Some(l)), Some(false), "Act V hidden-level red portal {l}: no marker");
        }
        for r in [321, 377, 563, 565, 566] {
            assert_eq!(m(r, Some(131)), Some(false), "record {r}: AutoMap 0, no unit marker");
        }
        assert_eq!(m(298, Some(74)), None, "Arcane portal keeps its AutoMap 339 cell");
        assert_eq!(m(342, Some(108)), None);
        assert_eq!(m(392, Some(108)), None, "Chaos seal keeps AutoMap 306");
    }
}
