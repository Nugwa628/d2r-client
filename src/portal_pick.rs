//! Level warps, portals and shrines under the pointer: pick, press, hover label and the portal
//! open sound.
//!
//! These 1.14d rules are unverified for D2R.
//! - S2C 0x09 assigns a room's warp (unit type 5, id, class, x, y). The class is the LvlWarp.txt `Id`.
//!   0x0A for type 5 removes it. A press sends 0x13 (9 bytes, type 5 and id). The server ignores a warp
//!   beyond 50 subtiles, walks the player up to it beyond 4, and otherwise warps immediately.
//! - Offset the warp's screen point by `SelectX` / `SelectY` and use `SelectDX` / `SelectDY` for its extent.
//!   Scale these 640x480 coordinates by `GameplayView::scale`. Skip `NoInteract` warps.
//! - In the room's levels.txt row, match `Warp<k>` to the warp class. `Vis<k>` gives the destination.
//!   Use its `LevelWarp` string except at the Den of Evil. While quest 1 is available (S2C 0x5E byte 1),
//!   show 0x13de ("To The Den of Evil"), otherwise 0x13dd ("To The Cave Level 1").
//!   Anchor the tooltip at the click area's centre and show it within 100 subtiles of the player.
//! - Objects. Portals are objects.txt `SubClass` & 4 (59 TownPortal, 60 PermanentPortal), shrines `SubClass` & 1.
//!   Click area: for `CollisionSubst` records (the portals) the objects.txt `Left` / `Top` / `Width` / `Height` box
//!   around the unit's screen point. Other records use the drawn bounds. Read `Selectable<mode>` using
//!   the mode from 0x51 and subsequent 0x0E updates.
//! - Portals show the destination level (0x60 area, Den of Evil 0x13b8 / Cave Level 1 0x13b7 by the same
//!   quest bit) and append the owner (0x82) in multiplayer. Shrines show the shrines.txt `StringName`
//!   for their 0x51 interact type (string 0x2a39 + type).
//! - Centre the label horizontally with its bottom at the unit's screen point plus objects.txt `NameOffset`
//!   on y. Use the ground label's `TooltipStyle` settings `inGameBackgroundColor` and `inGameTargetPadding`.
//! - On entry to mode 1, portal classes 0x3B / 0x3C play sounds.txt row 2633 (`object_townportal`)
//!   in 3D at the portal with the player as listener ([`PortalSound`]). Class 0x3B always checks the change.
//! - Belt use (0x26) and inventory right click (0x20) open a Town Portal (object 0x3B) at the player.
//!   The skill binding (0x3C skill 219 / 220 with owner -1, then a right cast 0x0C) uses skills.txt
//!   `srvdofunc` 113 and the first matching tome or scroll in the inventory (page 1) or belt.
//! - The Den entrance (LvlWarp 5) HD label sits (+23, -10.5) classic pixels from the classic anchor.
//!   Applying that offset to other warps is a hypothesis. Disable with `D2R_PORTAL_LABEL=0`.
//! - LvlWarp `LitVersion` 1 rows use highlighted tiles (main index + `Tiles`) on hover (D2R data guide
//!   `lvlwarp.js`). Track this per region ([`Region::lit`]) and log changes. The HD appearance remains
//!   unresolved. No HD special-tile preset maps the cave tiles, no preset
//!   references `cave.dt1`, no warp preset has a hover or data-event component, and no lit entrance model or texture
//!   is installed. Nothing is drawn for it.
//!
//! Off switch: `D2R_PORTAL=0` (nothing tracked, offered, labelled or sent).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

use d2r_ui::draw::Rect;
use d2r_ui::monster_target::iso_depth;
use d2_gs::d2gs::WorldEvent;
use d2_gs::d2gs_messages::{text, ServerMessage};
use d2_gs::skill_casts::{parse_cast, CastPacket, ShrineActivation};
use d2_gs::world_objects::UNIT_OBJECT;

use crate::monster_view::{GameplayView, ViewPan};
use crate::stash_pick::{hd_object_keys, DrawnObject, ObjectCommand, ObjectDrawnBounds, ObjectKey, PickableObject, HD_OBJECTS, HD_OBJECTS_DIR, OBJECTS_TXT};
use crate::world_pointer::PointerSnapshot;

pub const LVLWARP_TXT: &str = "data/global/excel/lvlwarp.txt";
pub const LEVELS_TXT: &str = "data/global/excel/levels.txt";
pub const SHRINES_TXT: &str = "data/global/excel/shrines.txt";
pub const LEVEL_STRINGS: &str = "data/local/lng/strings/levels.json";
pub const SHRINE_STRINGS: &str = "data/local/lng/strings/shrines.json";
/// the object names (doors, stairs).
pub const OBJECT_STRINGS: &str = "data/local/lng/strings/objects.json";
/// Fallback string tables for objects.txt keys stored outside `objects.json`
/// (`Tome` -> "Horazon's Journal", `Seal` -> "Seal" in `item-names.json`; `teleport pad` -> "Teleport Pad",
/// `strlastcinematic` -> "DESTRUCTION'S END" in `ui.json`).
pub const ITEM_NAME_STRINGS: &str = "data/local/lng/strings/item-names.json";
pub const UI_STRINGS: &str = "data/local/lng/strings/ui.json";
/// The key `TrappDoor` (objects.txt record 74, string id 11007) is in `monsters.json`.
/// Load it last so existing translations take precedence. Disable with `D2R_OBJECT_NAME_MONSTER_STRINGS=0`.
pub const MONSTER_STRINGS: &str = "data/local/lng/strings/monsters.json";
/// Stair values of objects.txt `OperateFn` are 44 (sewer stairs), 47 and 50.
pub const STAIRS_FNS: [i32; 3] = [44, 47, 50];
/// Wells and fountains use `OperateFn` 22. Handle `SubClass == 0` here and leave `SubClass & 32` to
/// `door_pick`. The five interactive Cairn Stones (`StoneAlpha..StoneLambda`) use 9.
pub const WELL_OP_FN: i32 = 22;
pub const CAIRN_STONE_OP_FN: i32 = 9;
/// Scripted quest, boss-chamber portal & teleporter object `OperateFn`
/// values (`SubClass` without container/well/waypoint bits, not `IsDoor`):
/// 6 TowerTome (8), 10 Gibbet (26, Cain rescue), 12 Inifuss Tree (30), 21 Malus (108), 24 Tainted Sun Altar (149),
/// (25 Horadric Orifice `rec=152` stays owned solely by `door_pick::OPERATED_FNS` to avoid duplicate spawn/pick),
/// 27 Arcane Sanctuary Teleport Pads (192/304/305/306), 28 Lam Esen's Tome (193), 31 Gidbinn (252),
/// 34 Arcane Sanctuary Red Portal (298), 42 Horazon's Journal (357), 43 Duriel's Lair / Guild Portal (100),
/// 45 Act III Sewer Lever (367), 46 Mephisto HellGate (342), 49 Hellforge (376),
/// 52/54/55/56 Chaos Sanctuary Seals (392..396), 53 Compelling Orb (404),
/// 62/63/64 Arreat Summit Ancient Statues (`Moe`/`Curly`/`Larry` 474..476),
/// 65 Ancients Altar (546), 66 Ancients Gateway (547), 67 Frozen Anya (558),
/// 70 Worldstone Chamber / Throne FinalPortal (563/569), 71 SummitDoor (564 -> Ancients' Way),
/// 72/73 Destruction's End Portals (565/566), 74 Colossal Altar (583).
pub const QUEST_OP_FNS: [i32; 30] = [
    6, 10, 12, 21, 24, 27, 28, 31, 34, 42, 43, 45, 46, 49, 52, 53, 54, 55, 56, 62, 63, 64, 65, 66, 67, 70, 71, 72, 73, 74,
];

/// Strict `0x0E` message validation (`3 | 0x15`, `mode < 8`) for quest objects. (Its quest-portal
/// destination labels were removed in arcane-visuals 1212: the original shows the `Name` string, "Portal".)
/// Off: `D2R_QUEST_OBJECT_PARITY=0`.
pub fn quest_object_parity_on() -> bool {
    std::env::var("D2R_QUEST_OBJECT_PARITY").map_or(true, |v| v.trim() != "0")
}
/// Visual-only scripted quest objects (`SubClass == 0`, `OperateFn == 0` or `4`):
/// 153 `duriels_door` (breakable tomb wall), 189 `cain_portal` (Tristram rescue portal),
/// 307..313 `arcane_rune_1..7` (Summoner floating runes), 341 `mephisto_bridge` (Durance Level 3 blood-moat bridge).
pub const QUEST_VISUAL_RECORDS: [u16; 10] = [153, 189, 307, 308, 309, 310, 311, 312, 313, 341];
/// Classic unit type of a warp (`UNIT_WARP` / `UNIT_TILE`).
pub const UNIT_WARP: u8 = 5;
/// The Den of Evil level id.
pub const LEVEL_DEN_OF_EVIL: u16 = 8;
/// HD label offset from the classic anchor in classic pixels, based on the Den entrance (LvlWarp 5).
pub const WARP_LABEL_HD_OFFSET: [f32; 2] = [23.0, -10.5];
/// Maximum distance in subtiles for a warp label to appear.
pub const WARP_LABEL_DISTANCE: f32 = 100.0;
/// First object generation (below the doors' 2^29; the stash counts from 1).
pub const GENERATION_BASE: u32 = 1 << 28;
/// First warp generation: from 2^30 on, `ObjectKey::supplier_key` is None, so a warp key never reaches the engine.
pub const WARP_GENERATION_BASE: u32 = 1 << 30;
/// String ids in the installed `levels.json`.
pub const STR_TO_CAVE_LEVEL_1: u16 = 0x13dd;
pub const STR_TO_DEN_OF_EVIL: u16 = 0x13de;
pub const STR_CAVE_LEVEL_1: u16 = 0x13b7;
pub const STR_DEN_OF_EVIL: u16 = 0x13b8;
/// Portal opening sound for classes 0x3B / 0x3C entering mode 1.
pub const PORTAL_OPEN_SOUND: &str = "object_townportal";
pub const PORTAL_OPEN_MODE: u8 = 1;
pub const PORTAL_SOUND_CLASSES: [u16; 2] = [59, 60];
/// Subtiles per act tile (room origins are act tiles).
pub const SUBTILES_PER_TILE: i32 = 5;

/// Travel recorder distance from the confirmed position, in whole Chebyshev subtiles.
pub fn landing_distance(at: (u16, u16), p: [f32; 2]) -> i32 {
    (p[0].floor() as i32 - i32::from(at.0)).abs().max((p[1].floor() as i32 - i32::from(at.1)).abs())
}

/// The level of the revealed room whose origin (act tiles) is nearest at or before `here` (subtiles) on both axes.
/// `rooms`: (level, tile x, tile y).
pub fn level_at(rooms: &[(u8, u16, u16)], here: (u16, u16)) -> Option<u16> {
    let tile = (i32::from(here.0) / SUBTILES_PER_TILE, i32::from(here.1) / SUBTILES_PER_TILE);
    rooms
        .iter()
        .filter(|r| i32::from(r.1) <= tile.0 && i32::from(r.2) <= tile.1)
        .min_by_key(|r| (tile.0 - i32::from(r.1)).max(tile.1 - i32::from(r.2)))
        .map(|r| u16::from(r.0))
}

/// Use the player's level for warp destinations and labels. When revealed rooms span multiple
/// levels, `ClientWorld::current_level` is None. Use the room under the player ([`level_at`]).
pub fn player_level(world: &crate::world::ClientWorld) -> Option<u16> {
    world.current_level().or_else(|| {
        #[cfg(feature = "world")]
        {
            let p = world.position?;
            let rooms: Vec<(u8, u16, u16)> = world.revealed_world_rooms().iter().map(|r| (r.level, r.tile_x, r.tile_y)).collect();
            level_at(&rooms, (p.x, p.y))
        }
        #[cfg(not(feature = "world"))]
        {
            None
        }
    })
}

pub fn enabled() -> bool {
    std::env::var("D2R_PORTAL").map_or(true, |v| v.trim() != "0")
}

/// [`WARP_LABEL_HD_OFFSET`] on (default) or off (`D2R_PORTAL_LABEL=0`: the classic anchor).
pub fn label_offset() -> [f32; 2] {
    if std::env::var("D2R_PORTAL_LABEL").is_ok_and(|v| v.trim() == "0") { [0.0; 2] } else { WARP_LABEL_HD_OFFSET }
}

/// One LvlWarp.txt row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WarpRow {
    pub id: u8,
    /// `SelectX`, `SelectY`, `SelectDX`, `SelectDY` (classic pixels).
    pub select: [i32; 4],
    pub no_interact: bool,
    /// `LitVersion` 1: the highlighted tiles' index offset (`Tiles`) while hovered; None otherwise.
    pub lit_tiles: Option<i32>,
}

/// One levels.txt row (by `Id`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LevelRow {
    pub vis: [i32; 8],
    pub warp: [i32; 8],
    /// `LevelName` / `LevelWarp` string keys.
    pub name: String,
    pub warp_name: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectKind {
    Portal,
    Shrine,
    /// stairs and trap doors, `OpenWarp` or a [`STAIRS_FNS`] operate function, not `IsDoor`.
    Stairs,
    /// Wells / fountains (`OperateFn == 22`, `SubClass & 32 == 0`; `SubClass & 32` owned by `door_pick`).
    Well,
    /// Interactive Cairn Stones (`OperateFn == 9`, `StoneAlpha..StoneLambda`).
    CairnStone,
    /// Scripted quest objects & visual-only quest props ([`QUEST_OP_FNS`], [`QUEST_VISUAL_RECORDS`]).
    QuestObject,
}

/// One tracked objects.txt record.
#[derive(Clone, Debug, PartialEq)]
pub struct ObjectDef {
    pub record: u16,
    pub kind: ObjectKind,
    /// `data/hd/objects/<asset>/<key>.json`; None without an HD definition (not drawn, still offered by its box).
    pub path: Option<String>,
    pub selectable: [bool; 8],
    pub name_offset: i32,
    /// `Left`, `Top`, `Width`, `Height` for a `CollisionSubst` record.
    pub collision_box: Option<[i32; 4]>,
    /// Time from Operating (mode 1) to Opened (mode 2) at frame `FrameCnt1 - 1`. Advance by
    /// `FrameDelta1` per 40 ms tick, omitting random variation for non-`Sync` records.
    /// Doors and cycling animations have no automatic transition.
    pub operate_ms: Option<u32>,
    /// objects.txt `Name` (a string key) and `OpenWarp`.
    pub name_key: String,
    pub open_warp: bool,
    /// the HD state machine's `audioId` by `modeId` (portal records; [`state_audio`]).
    pub mode_audio: [Option<String>; 8],
    /// `objects.txt` `AutoMap` cel (0 = none).
    pub automap: u16,
}

/// [`ObjectDef::operate_ms`] from objects.txt `FrameCnt1`, `FrameDelta1`, `CycleAnim1` and `IsDoor`.
pub fn operate_ms(frames: i32, delta: i32, cycle: bool, door: bool) -> Option<u32> {
    if cycle || door || frames <= 0 || delta <= 0 {
        return None;
    }
    let units = (frames - 1) * 256;
    let ticks = (units + delta - 1) / delta;
    u32::try_from(ticks * 40).ok()
}

/// The installed tables this module reads.
#[derive(Clone, Debug, Default)]
pub struct Tables {
    pub warps: BTreeMap<u8, WarpRow>,
    /// Directional `lvlwarp.txt` rows keyed by `(Id, dir_byte)` where `dir_byte` is
    /// `b'l'` (DS1 wall orientation 10), `b'r'` (orientation 11), or `b'b'` (both). Prevents Act V split-direction
    /// rows (`Id = 71, 73, 74, 81, 82`: Barricade Down Wall, Ice Caves, Worldstone Keep / Baal Temple) from
    /// overwriting `Direction=l` with `Direction=r`.
    pub warps_by_dir: BTreeMap<(u8, u8), WarpRow>,
    pub levels: BTreeMap<u16, LevelRow>,
    pub objects: BTreeMap<u16, ObjectDef>,
    /// shrines.txt `StringName` by row.
    pub shrine_names: Vec<String>,
    /// Text by string key and by classic id.
    pub by_key: HashMap<String, String>,
    pub by_id: HashMap<u16, String>,
    /// the `IsDoor` records (`crate::door_state`).
    pub door_rows: BTreeMap<u16, crate::door_state::DoorRow>,
    /// `lvlwarp.txt` `Name` by `(Id, dir_byte)` as [`Tables::warps_by_dir`]: it names the warp's HD room-tile
    /// definition (`d2r_render::world_host::warp_light`).
    pub warp_names: BTreeMap<(u8, u8), String>,
}

fn tsv(text: &str) -> (Vec<String>, Vec<Vec<String>>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header = lines.next().unwrap_or("").split('\t').map(|s| s.trim().to_owned()).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(|s| s.trim().to_owned()).collect()).collect();
    (header, rows)
}

fn col(header: &[String], name: &str) -> Result<usize, String> {
    header.iter().position(|h| h == name).ok_or_else(|| format!("no column {name}"))
}

fn int(row: &[String], i: usize) -> i32 {
    row.get(i).and_then(|v| v.parse().ok()).unwrap_or(0)
}

impl Tables {
    pub fn parse_lvlwarp(&mut self, text: &str) -> Result<(), String> {
        let (h, rows) = tsv(text);
        let c = |n: &str| col(&h, n).map_err(|e| format!("lvlwarp.txt: {e}"));
        let (id, sx, sy, sdx, sdy, ni) = (c("Id")?, c("SelectX")?, c("SelectY")?, c("SelectDX")?, c("SelectDY")?, c("NoInteract")?);
        let (lit, tiles, dir_col) = (col(&h, "LitVersion").ok(), col(&h, "Tiles").ok(), col(&h, "Direction").ok());
        let name_col = col(&h, "Name").ok();
        for r in rows.iter().filter(|r| r.first().is_some_and(|n| n != "Expansion")) {
            let Some(id) = r.get(id).and_then(|v| v.parse::<u8>().ok()) else { continue };
            let lit_tiles = lit.filter(|&i| int(r, i) == 1).map(|_| tiles.map_or(0, |i| int(r, i)));
            let select = [int(r, sx), int(r, sy), int(r, sdx), int(r, sdy)];
            let dir = dir_col
                .and_then(|i| r.get(i))
                .and_then(|s| s.trim().as_bytes().first().copied())
                .map(|b| b.to_ascii_lowercase())
                .unwrap_or(b'b');
            let row = WarpRow { id, select, no_interact: int(r, ni) != 0, lit_tiles };
            self.warps_by_dir.insert((id, dir), row);
            self.warps.insert(id, row);
            if let Some(name) = name_col.and_then(|i| r.get(i)).filter(|n| !n.is_empty()) {
                self.warp_names.insert((id, dir), name.clone());
            }
        }
        Ok(())
    }

    /// The `lvlwarp.txt` `Name` of warp `id` on the DS1 side `dir` (the exact side's row, else the warp's first row).
    pub fn warp_name(&self, id: u8, dir: Option<u8>) -> Option<&str> {
        dir.and_then(|d| self.warp_names.get(&(id, d.to_ascii_lowercase())))
            .or_else(|| self.warp_names.range((id, 0)..=(id, u8::MAX)).next().map(|(_, n)| n))
            .map(String::as_str)
    }

    /// True when `lvlwarp.txt` defines distinct `Direction=l` and `Direction=r` rows for warp `id`
    /// (Act V `Id = 71, 73, 74, 81, 82`).
    pub fn has_split_dir(&self, id: u8) -> bool {
        self.warps_by_dir.contains_key(&(id, b'l')) && self.warps_by_dir.contains_key(&(id, b'r'))
    }

    /// Resolve the `WarpRow` for `(id, dir)` (`dir`: `Some(b'l')` or `Some(b'r')` from the DS1 warp tile).
    /// When a split-direction warp's orientation is unavailable, merges the `l` and `r` pick boxes into their
    /// bounding union so neither side of an Act V staircase has a 50-classic-px dead zone.
    /// Off switch: `D2R_WARP_DIR=0` keeps the legacy single-row map.
    pub fn warp_row_for_dir(&self, id: u8, dir: Option<u8>) -> Option<WarpRow> {
        if std::env::var("D2R_WARP_DIR").is_ok_and(|v| v.trim() == "0") {
            return self.warps.get(&id).copied();
        }
        if let Some(d) = dir
            && let Some(row) = self.warps_by_dir.get(&(id, d.to_ascii_lowercase()))
        {
            return Some(*row);
        }
        if let (Some(l), Some(r)) = (self.warps_by_dir.get(&(id, b'l')), self.warps_by_dir.get(&(id, b'r'))) {
            let x0 = l.select[0].min(r.select[0]);
            let y0 = l.select[1].min(r.select[1]);
            let x1 = (l.select[0] + l.select[2]).max(r.select[0] + r.select[2]);
            let y1 = (l.select[1] + l.select[3]).max(r.select[1] + r.select[3]);
            return Some(WarpRow {
                id,
                select: [x0, y0, x1 - x0, y1 - y0],
                no_interact: l.no_interact && r.no_interact,
                lit_tiles: l.lit_tiles.or(r.lit_tiles),
            });
        }
        self.warps.get(&id).copied()
    }

    pub fn parse_levels(&mut self, text: &str) -> Result<(), String> {
        let (h, rows) = tsv(text);
        let c = |n: &str| col(&h, n).map_err(|e| format!("levels.txt: {e}"));
        let (id, name, warp_name) = (c("Id")?, c("LevelName")?, c("LevelWarp")?);
        let mut vis = [0; 8];
        let mut warp = [0; 8];
        for k in 0..8 {
            vis[k] = c(&format!("Vis{k}"))?;
            warp[k] = c(&format!("Warp{k}"))?;
        }
        for r in &rows {
            let Some(level) = r.get(id).and_then(|v| v.parse::<u16>().ok()) else { continue };
            self.levels.insert(
                level,
                LevelRow { vis: vis.map(|i| int(r, i)), warp: warp.map(|i| int(r, i)), name: r.get(name).cloned().unwrap_or_default(), warp_name: r.get(warp_name).cloned().unwrap_or_default() },
            );
        }
        Ok(())
    }

    /// Portals (`SubClass` & 4), shrines (`SubClass` & 1) and stairs ([`ObjectKind::Stairs`]) of objects.txt, with
    /// their HD definition when indexed; round 1316: also the door rows.
    pub fn parse_objects(&mut self, text: &str, index: &str) -> Result<(), String> {
        self.parse_objects_for_rules(text, index, crate::ruleset::d2r())
    }

    fn parse_objects_for_rules(&mut self, text: &str, index: &str, native: bool) -> Result<(), String> {
        let (h, rows) = tsv(text);
        let c = |n: &str| col(&h, n).map_err(|e| format!("objects.txt: {e}"));
        let (sub, cs, left, top, width, height, offset) = (c("SubClass")?, c("CollisionSubst")?, c("Left")?, c("Top")?, c("Width")?, c("Height")?, c("NameOffset")?);
        let sel: Vec<usize> = (0..8).map(|m| c(&format!("Selectable{m}"))).collect::<Result<_, _>>()?;
        let (frames, delta, cycle, door) = (c("FrameCnt1")?, c("FrameDelta1")?, c("CycleAnim1")?, c("IsDoor")?);
        // Round 1316 columns; a table without them has no stairs.
        let (name, open_warp, operate_fn, automap_col) = (col(&h, "Name").ok(), col(&h, "OpenWarp").ok(), col(&h, "OperateFn").ok(), col(&h, "AutoMap").ok());
        let keys = hd_object_keys(index);
        let rows = rows.iter().filter(|r| r.first().is_some_and(|n| n != "Expansion"));
        for (record, r) in rows.enumerate() {
            let Ok(record_u16) = u16::try_from(record) else { continue };
            let s = int(r, sub);
            let kind = if s & 4 != 0 {
                ObjectKind::Portal
            } else if s & 1 != 0 {
                ObjectKind::Shrine
            } else if int(r, door) == 0 && (open_warp.is_some_and(|i| int(r, i) != 0) || operate_fn.is_some_and(|i| STAIRS_FNS.contains(&int(r, i)))) {
                ObjectKind::Stairs
            } else if int(r, door) == 0 && s & 32 == 0 && operate_fn.is_some_and(|i| int(r, i) == WELL_OP_FN) {
                ObjectKind::Well
            } else if int(r, door) == 0 && operate_fn.is_some_and(|i| int(r, i) == CAIRN_STONE_OP_FN) {
                ObjectKind::CairnStone
            } else if int(r, door) == 0
                && s & (8 | 32 | 64) == 0
                && (operate_fn.is_some_and(|i| QUEST_OP_FNS.contains(&int(r, i)))
                    || QUEST_VISUAL_RECORDS.contains(&record_u16)
                    // The native statues have no OperateFn. Their Selectable columns and live modes still apply.
                    || (native && matches!(r.first().map(String::as_str), Some("colossal_statue_1" | "colossal_statue_2" | "colossal_statue_3"))))
            {
                ObjectKind::QuestObject
            } else {
                continue;
            };
            let record = record_u16;
            let path = keys
                .get(usize::from(record))
                // Skip placeholder `(dummy, dummy)` rows, but keep real objects whose
                // folder is `dummy/` (e.g. `data/hd/objects/dummy/hell_gate.json` rec=342 and `final_portal.json` rec=563).
                .filter(|(k, a)| !k.is_empty() && !a.is_empty() && !(k == "dummy" && a == "dummy"))
                .map(|(k, a)| format!("{HD_OBJECTS_DIR}/{a}/{k}.json"));
            let mut selectable = [false; 8];
            for (m, i) in sel.iter().enumerate() {
                selectable[m] = int(r, *i) != 0;
            }
            let collision_box = (int(r, cs) != 0).then(|| [int(r, left), int(r, top), int(r, width), int(r, height)]);
            let operate_ms = operate_ms(int(r, frames), int(r, delta), int(r, cycle) != 0, int(r, door) != 0);
            let (name_key, open_warp) = (name.and_then(|i| r.get(i)).cloned().unwrap_or_default(), open_warp.is_some_and(|i| int(r, i) != 0));
            let automap = automap_col.and_then(|i| u16::try_from(int(r, i)).ok()).unwrap_or(0);
            self.objects.insert(record, ObjectDef { record, kind, path, selectable, name_offset: int(r, offset), collision_box, operate_ms, name_key, open_warp, mode_audio: Default::default(), automap });
        }
        self.door_rows = crate::door_state::door_rows(text).unwrap_or_else(|e| {
            eprintln!("portal: no door rows ({e})");
            BTreeMap::new()
        });
        Ok(())
    }

    /// [`ObjectDef::mode_audio`] of the portal records from their installed HD definitions; a record
    /// whose files cannot be read stays silent (logged).
    ///
    /// Shrines also have positional audio. Their installed Neutral state (modeId 0) carries `audioId`
    /// `shrine_idle_hd` (73 states) or `shrine_idle_fire_hd` (20); sounds.txt plays it 3D (Is2D 0, Falloff 1, Volume
    /// 50, Fade In 50 / Out 10, channel `sfx/ambient/shrines_hd`) with `Loop` 0, so it plays once (11 s) when the
    /// shrine enters Neutral in view and fades out when it leaves Neutral. Whether D2R restarts a non-looping state
    /// sound with each pass of the state's looping animation is UNRESOLVED (not restarted here). Off:
    /// `D2R_SHRINE_IDLE=0`.
    pub fn load_state_audio(&mut self, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) {
        let shrines = shrine_idle_on(std::env::var("D2R_SHRINE_IDLE").ok().as_deref());
        for def in self.objects.values_mut().filter(|d| d.kind == ObjectKind::Portal || (shrines && d.kind == ObjectKind::Shrine)) {
            let Some(path) = def.path.clone() else { continue };
            match state_audio(&path, read) {
                Ok(a) => def.mode_audio = a,
                Err(e) => eprintln!("portal: record {} state audio not read ({e})", def.record),
            }
        }
        // Use mode-specific ambient loops for quest objects and endgame portals in Acts I through V:
        // Cairn Stones (`cairn_stone_1..5` while lit in mode 2), Hellforge (`object_fire_loop_torch_hd` in mode 0),
        // Chaos Seals (`object_diabloseal_active_hd` while opened in mode 2 per `diablo_seal_1..5_state_machine.json`),
        // Compelling Orb (`compellingorb_loop` in mode 0), and Worldstone / Destruction's End portals
        // (`object_xportalopen` in mode 1, `object_xportal` in mode 2; both `Loop=1` in `sounds.txt`).
        for (&rec, def) in &mut self.objects {
            match rec {
                17 => def.mode_audio[2] = Some("cairn_stone_1".to_owned()),
                18 => def.mode_audio[2] = Some("cairn_stone_2".to_owned()),
                19 => def.mode_audio[2] = Some("cairn_stone_3".to_owned()),
                20 => def.mode_audio[2] = Some("cairn_stone_4".to_owned()),
                21 => def.mode_audio[2] = Some("cairn_stone_5".to_owned()),
                376 => def.mode_audio[0] = Some("object_fire_loop_torch_hd".to_owned()),
                392..=396 => def.mode_audio[2] = Some("object_diabloseal_active_hd".to_owned()),
                404 => def.mode_audio[0] = Some("compellingorb_loop".to_owned()),
                563 | 565 | 566 | 569 => {
                    def.mode_audio[1] = Some("object_xportalopen".to_owned());
                    def.mode_audio[2] = Some("object_xportal".to_owned());
                }
                _ => {}
            }
        }
    }

    pub fn parse_shrines(&mut self, text: &str) -> Result<(), String> {
        let (h, rows) = tsv(text);
        let name = col(&h, "StringName").map_err(|e| format!("shrines.txt: {e}"))?;
        self.shrine_names = rows.iter().map(|r| r.get(name).cloned().unwrap_or_default()).collect();
        Ok(())
    }

    /// An installed string table (`[{"id", "Key", "<lang>"}]`).
    pub fn add_strings(&mut self, json: &[u8], language: &str) -> Result<(), String> {
        let text = String::from_utf8_lossy(json);
        let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
        for row in v.as_array().ok_or("strings table is not an array")? {
            let Some(t) = row.get(language).and_then(|t| t.as_str()) else { continue };
            if let Some(k) = row.get("Key").and_then(|k| k.as_str()) {
                self.by_key.entry(k.to_owned()).or_insert_with(|| t.to_owned());
            }
            if let Some(id) = row.get("id").and_then(|i| i.as_u64()).and_then(|i| u16::try_from(i).ok()) {
                self.by_id.entry(id).or_insert_with(|| t.to_owned());
            }
        }
        Ok(())
    }

    pub fn load_namespaced_strings(&mut self, files: &dyn d2r_assets::item_catalog::CatalogFiles, language: &str) {
        let mut paths = files.namespaced_strings();
        paths.sort_unstable_by_key(|p| p.replace('\\', "/").to_ascii_lowercase());
        paths.dedup();
        for rel in &paths {
            if let Ok(bytes) = files.read(rel) {
                d2r_assets::item_catalog::insert_namespaced_strings(&mut self.by_key, rel, &bytes, language);
            }
        }
    }

    fn key_text(&self, key: &str) -> Option<String> {
        self.by_key.get(key).cloned().filter(|t| !t.is_empty())
    }

    /// Destination of warp `class` in `level`.
    pub fn warp_destination(&self, level: u16, class: u8) -> Option<u16> {
        let row = self.levels.get(&level)?;
        let k = row.warp.iter().position(|&w| w == i32::from(class))?;
        u16::try_from(row.vis[k]).ok().filter(|&v| v != 0)
    }

    /// Only a class shared by distinct destinations needs a second look when a plan opens.
    fn ambiguous_exit(&self, level: u16, class: u8) -> Option<&LevelRow> {
        let row = self.levels.get(&level)?;
        let mut exits = row.warp.iter().zip(row.vis).filter_map(|(&w, to)| (w == i32::from(class) && to > 0).then_some(to));
        let first = exits.next()?;
        exits.any(|to| to != first).then_some(row)
    }

    /// Localized warp label.
    pub fn warp_label(&self, level: u16, class: u8, den_available: Option<bool>) -> Option<String> {
        let to = self.warp_destination(level, class)?;
        self.warp_label_for_dest(to, den_available)
    }

    /// Warp label text directly from a resolved destination level `to` (disambiguating
    /// levels where two `levels.txt` `Vis[m]` slots share the same `Warp[m]` class).
    pub fn warp_label_for_dest(&self, to: u16, den_available: Option<bool>) -> Option<String> {
        if to == LEVEL_DEN_OF_EVIL {
            if let Some(avail) = den_available {
                return self.by_id.get(&if avail { STR_TO_DEN_OF_EVIL } else { STR_TO_CAVE_LEVEL_1 }).cloned();
            }
        }
        self.key_text(&self.levels.get(&to)?.warp_name)
    }

    /// Localized destination level name.
    pub fn level_name(&self, level: u16, den_available: Option<bool>) -> Option<String> {
        if level == LEVEL_DEN_OF_EVIL {
            if let Some(avail) = den_available {
                return self.by_id.get(&if avail { STR_DEN_OF_EVIL } else { STR_CAVE_LEVEL_1 }).cloned();
            }
        }
        self.key_text(&self.levels.get(&level)?.name)
    }

    pub fn shrine_name(&self, interact_type: u8) -> Option<String> {
        self.key_text(self.shrine_names.get(usize::from(interact_type))?)
    }

    /// The active installation's tables; None (logged) when one cannot be read.
    pub fn from_active() -> Option<Self> {
        let files = d2r_assets::gamefiles::active()?;
        let read = |p: &str| files.read(p).map_err(|e| format!("{p}: {e}"));
        let load = || -> Result<Self, String> {
            let mut t = Self::default();
            t.parse_lvlwarp(&String::from_utf8_lossy(&read(LVLWARP_TXT)?))?;
            t.parse_levels(&String::from_utf8_lossy(&read(LEVELS_TXT)?))?;
            t.parse_objects(&String::from_utf8_lossy(&read(OBJECTS_TXT)?), &String::from_utf8_lossy(&read(HD_OBJECTS)?))?;
            t.parse_shrines(&String::from_utf8_lossy(&read(SHRINES_TXT)?))?;
            let lang = crate::wire::strings::LANGUAGE;
            t.add_strings(&read(LEVEL_STRINGS)?, lang)?;
            t.add_strings(&read(SHRINE_STRINGS)?, lang)?;
            t.add_strings(&read(OBJECT_STRINGS)?, lang)?;
            let _ = read(ITEM_NAME_STRINGS).and_then(|b| t.add_strings(&b, lang));
            let _ = read(UI_STRINGS).and_then(|b| t.add_strings(&b, lang));
            if std::env::var("D2R_OBJECT_NAME_MONSTER_STRINGS").map_or(true, |v| v.trim() != "0") {
                let _ = read(MONSTER_STRINGS).and_then(|b| t.add_strings(&b, lang));
            }
            t.load_namespaced_strings(files, lang);
            t.load_state_audio(&|p| files.read(p).map_err(|e| format!("{p}: {e}")));
            Ok(t)
        };
        match load() {
            Ok(t) => Some(t),
            Err(e) => {
                eprintln!("clientportal: tables not loaded ({e}); no warps, portals or shrines");
                None
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LiveWarp {
    key: ObjectKey,
    class: u8,
    subtile: [f32; 2],
    /// Room (tile x, tile y, level) from the last 0x07 before the warp's 0x09. Rooms arrive before their units.
    room: Option<(u16, u16, u8)>,
    /// travel: the level of a joined plan whose rectangle holds the warp (`plan_levels`), by its levels.txt name.
    plan_level: Option<u16>,
    /// DS1 warp wall direction (`Some(b'l')` = orientation 10, `Some(b'r')` = orientation 11)
    /// resolved from the active `MapPlan` for Act V split-direction warps (`Id = 71, 73, 74, 81, 82`).
    dir: Option<u8>,
    /// Exact destination level resolved from the scanned DS1 `Vis[m]` slot in `MapPlan`
    /// (`D2R_WARP_VIS_DEST=0` off), disambiguating all 12 multi-destination duplicate-`Warp`-class levels.
    dest: Option<u16>,
    /// Source of an ambiguous assignment received before its plan opened. Retired with the unit.
    pending_level: Option<u16>,
}

impl LiveWarp {
    fn retry_destination(&mut self, player: Option<u16>, lookup: impl FnOnce(u16) -> WarpLookup) -> bool {
        let Some(level) = self.pending_level.take() else { return false };
        // A player-level hint alone cannot be carried across a level change.
        if self.room.is_none() && self.plan_level.is_none() && player != Some(level) {
            return false;
        }
        let result = lookup(level);
        if result.waiting {
            self.pending_level = Some(level);
        } else if let Some((_, Some(dest))) = result.meta {
            self.dest = Some(dest);
            return true;
        }
        false
    }
}

#[derive(Default)]
struct WarpLookup {
    waiting: bool,
    meta: Option<(u8, Option<u16>)>,
}

/// Whether DS1 `Vis[m]` destination disambiguation is active (default ON; `=0` off).
pub fn warp_vis_dest_on() -> bool {
    std::env::var("D2R_WARP_VIS_DEST").map_or(true, |v| v.trim() != "0")
}

/// Resolve DS1 warp wall direction (`b'l'` = 10, `b'r'` = 11) and exact `Vis[m]`
#[cfg(feature = "world")]
struct ActiveSource<'a>(&'a d2r_assets::gamefiles::GameFiles);

#[cfg(feature = "world")]
impl d2r_assets::source::AssetSource for ActiveSource<'_> {
    fn read(&mut self, path: &str) -> d2r_assets::Result<d2r_assets::source::AssetBytes> {
        let bytes = self.0.read(path)?;
        Ok(d2r_assets::source::AssetBytes::new(path, bytes))
    }
}

#[cfg(feature = "world")]
fn outdoor_tables() -> Option<&'static d2r_map::generation::outdoor_official::Tables> {
    static TABLES: std::sync::OnceLock<Option<d2r_map::generation::outdoor_official::Tables>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES.get_or_init(|| d2r_map::generation::outdoor_official::Tables::load(&mut ActiveSource(files)).ok()).as_ref()
}

/// Pre-warms the outdoor level tables used for portal/warp metadata once game files are active.
pub(crate) fn prewarm() {
    #[cfg(feature = "world")]
    {
        let _ = outdoor_tables();
    }
}

#[cfg(feature = "world")]
struct CachedLevelMeta {
    level: u16,
    origin: [i32; 2],
    rect: Option<[i64; 4]>,
    vis: [i32; 8],
    sources: Vec<(u16, u8, [i32; 2])>,
    rows: Vec<([i32; 2], i32, u8, u16)>,
}

#[cfg(feature = "world")]
impl CachedLevelMeta {
    fn matches(
        &self, level: u16, origin: [i32; 2], rect: Option<[i64; 4]>, vis: [i32; 8],
        sources: impl Iterator<Item = (u16, u8, [i32; 2])>,
    ) -> bool {
        self.level == level && self.origin == origin && self.rect == rect
            && self.vis == vis && sources.eq(self.sources.iter().copied())
    }
}

/// Destination level for a warp from the active `MapPlan`'s scanned DS1 cells.
///
/// `level`: the level of the warp's room. A joined plan (several levels of an act) keeps the `level` of its first
/// level with out rooms, so the scan runs on the pieces of the warp's own level (travel: the Cave mouth in the
/// Cold Plains of plan 2+3 resolved with Blood Moor's row, to the Den of Evil).
fn resolve_plan_warp_meta(class: u8, subtile: [f32; 2], level: Option<u16>, expected_name: Option<&str>) -> WarpLookup {
    #[cfg(feature = "world")]
    {
        use std::sync::Mutex;
        static CACHE: Mutex<Option<CachedLevelMeta>> = Mutex::new(None);
        let tile = [subtile[0] as i32 / SUBTILES_PER_TILE, subtile[1] as i32 / SUBTILES_PER_TILE];
        let mut waiting = true;
        let rows = d2r_render::world_host::generated::with_plan(|plan| {
            let levels = d2r_render::world_host::generated::plan_levels();
            let local = [i64::from(tile[0] - plan.origin_tiles[0]), i64::from(tile[1] - plan.origin_tiles[1])];
            let owner = levels.iter().find(|(_, [x, y, w, h])| (*x..x + w).contains(&local[0]) && (*y..y + h).contains(&local[1]));
            let rect = owner.filter(|_| levels.len() > 1).map(|(_, r)| *r);
            if let Some(name) = expected_name {
                if levels.len() > 1 {
                    if owner.is_none_or(|(key, _)| key != name) { return None; }
                } else if level != Some(plan.level) {
                    return None;
                }
            }
            waiting = false;
            let lvl = level.filter(|_| rect.is_some()).unwrap_or(plan.level);
            let tables = outdoor_tables()?;
            let vis = tables.levels.get(&i32::from(lvl)).filter(|_| rect.is_some()).map_or(plan.vis, |r| r.vis);
            let inside = |t: [i32; 2]| rect.is_none_or(|[x, y, w, h]| (x..x + w).contains(&i64::from(t[0])) && (y..y + h).contains(&i64::from(t[1])));
            // Different games can place a maze at the same origin. Compare exactly the ordered
            // DS1 inputs read by plan_warp_meta, without holding the plan or copying its pieces on a hit.
            let sources = || plan.pieces.iter().filter(|p| inside(p.tile_origin())).map(|p| (p.def, p.file, p.tile_origin()));
            if let Ok(g) = CACHE.lock()
                && let Some(cache) = g.as_ref()
                && cache.matches(lvl, plan.origin_tiles, rect, vis, sources())
            {
                return Some(cache.rows.clone());
            }
            let files = d2r_assets::gamefiles::active()?;
            let mut src = ActiveSource(files);
            // A joined plan: the warp's own level, its pieces and its levels.txt `Vis` row (the scan reads the
            // destination from the plan's `vis` first, which is the first level's).
            let sub;
            let plan = match rect {
                Some(_) => {
                    let pieces = plan.pieces.iter().filter(|p| inside(p.tile_origin())).cloned().collect();
                    sub = d2r_map::placement::MapPlan { level: lvl, vis, pieces, ..plan.clone() };
                    &sub
                }
                None => plan,
            };
            let rows = d2r_map::generation::entrance::plan_warp_meta(&mut src, tables, plan).ok()?;
            if let Ok(mut g) = CACHE.lock() {
                *g = Some(CachedLevelMeta {
                    level: lvl, origin: plan.origin_tiles, rect, vis, sources: sources().collect(), rows: rows.clone(),
                });
            }
            Some(rows)
        })
        .flatten();
        let Some(rows) = rows else { return WarpLookup { waiting, meta: None } };
        let cid = i32::from(class);
        let meta = rows.iter()
            .filter(|(_, wid, _, _)| *wid == cid)
            .min_by_key(|(t, _, _, _)| (t[0] - tile[0]).abs() + (t[1] - tile[1]).abs())
            .filter(|(t, _, _, _)| (t[0] - tile[0]).abs() <= 4 && (t[1] - tile[1]).abs() <= 4)
            .map(|(_, _, dir, dest)| (*dir, (*dest > 0).then_some(*dest)));
        WarpLookup { waiting: false, meta }
    }
    #[cfg(not(feature = "world"))]
    {
        let _ = (class, subtile, level, expected_name);
        WarpLookup::default()
    }
}

/// Test-driver output. A warp may share an object GUID but has no object mode.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ScriptObjectMode {
    Known(u8),
    Warp,
    Unknown,
}

impl std::fmt::Debug for ScriptObjectMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Known(mode) => write!(f, "{mode}"),
            Self::Warp => f.write_str("unknown(warp)"),
            Self::Unknown => f.write_str("unknown"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
struct LiveObject {
    key: ObjectKey,
    record: u16,
    subtile: [f32; 2],
    mode: u8,
    /// Last assignment or object state. Finishing an animation locally does not confirm access.
    confirmed_mode: u8,
    interact_type: u8,
    /// Mode 1 of a record with [`ObjectDef::operate_ms`]: when the client moves it to mode 2.
    opens_at: Option<std::time::Instant>,
    /// The level of the object's room when the server assigned it (else the player's level then).
    level: Option<u16>,
}

/// travel: the level of the running joined plan whose rectangle (`plan_levels`, plan tiles) holds `subtile`,
/// matched to its levels.txt row by `LevelName`. None for a single-level plan.
fn plan_level_at(t: &Tables, subtile: [f32; 2]) -> Option<u16> {
    #[cfg(feature = "world")]
    {
        d2r_render::world_host::generated::with_plan(|plan| {
            let levels = d2r_render::world_host::generated::plan_levels();
            if levels.len() < 2 {
                return None;
            }
            let tile = [subtile[0] as i64 / i64::from(SUBTILES_PER_TILE), subtile[1] as i64 / i64::from(SUBTILES_PER_TILE)];
            let local = [tile[0] - i64::from(plan.origin_tiles[0]), tile[1] - i64::from(plan.origin_tiles[1])];
            let (name, _) = levels.iter().find(|(_, [x, y, w, h])| (*x..x + w).contains(&local[0]) && (*y..y + h).contains(&local[1]))?;
            t.levels.iter().find(|(_, r)| r.name == *name).map(|(id, _)| *id)
        })
        .flatten()
    }
    #[cfg(not(feature = "world"))]
    {
        let _ = (t, subtile);
        None
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
struct PortalInfo {
    area: Option<u16>,
    owner: Option<String>,
}

/// A 3D sound for play: the sounds.txt row, the emitter and the listener (subtiles).
#[derive(Clone, Debug, PartialEq)]
pub struct PortalSound {
    pub sound: &'static str,
    pub emitter: [f32; 2],
    /// Play shrine activation at the activating player if local, otherwise at the object.
    pub player: Option<u32>,
}

/// Activation sounds by shrines.txt `Code` (0..22), named by sounds.txt `*Index` (rows 0xA68..0xA78).
/// For an object in mode 1, S2C 0x4D carries the activating player's GUID in the skill field and the
/// shrine code in the level byte. Code 0 and missing rows are silent. D2R parity remains unverified.
/// Disable with `D2R_SHRINE_SOUND=0`.
pub const SHRINE_SOUNDS: [Option<&str>; 23] = [
    None,
    Some("shrine_refill"),
    Some("shrine_refill"),
    Some("shrine_recharge"),
    Some("shrine_exchange"),
    Some("shrine_exchange"),
    Some("shrine_armorboost"),
    Some("shrine_combatboost"),
    Some("shrine_resistfire"),
    Some("shrine_resistcold"),
    Some("shrine_resistlightning"),
    Some("shrine_resistpoison"),
    Some("shrine_skill"),
    Some("shrine_recharge"),
    Some("shrine_recharge"),
    Some("shrine_experience"),
    Some("shrine_ofenirhs"),
    Some("shrine_portal"),
    Some("shrine_gemupgrade"),
    Some("shrine_storm"),
    Some("shrine_portal"),
    Some("shrine_exploding"),
    Some("shrine_poison"),
];

pub fn shrine_sound_enabled() -> bool {
    std::env::var("D2R_SHRINE_SOUND").map_or(true, |v| v != "0")
}

/// One pick region of the published frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Region {
    pub key: ObjectKey,
    pub subtile: [f32; 2],
    /// Classic pixels around the unit's screen point: x, y, w, h. None: the drawn bounds (an object without a box).
    pub area: Option<[f32; 4]>,
    /// Label anchor offset from the unit's screen point (classic pixels) and its text.
    pub label: Option<([f32; 2], String)>,
    /// A warp: only within [`WARP_LABEL_DISTANCE`] of the player.
    pub warp: bool,
    /// a `LitVersion` warp's highlighted-tile offset ([`WarpRow::lit_tiles`]).
    pub lit: Option<i32>,
    /// matched by GUID alone (a door: its key comes from `door_pick`).
    pub any_generation: bool,
    /// A warp's `lvlwarp.txt` `Name` ([`Tables::warp_name`]): its HD room-tile light follows the hover.
    pub roomtile: Option<String>,
    pub dest_level: Option<u16>,
}

/// What the window and the pick read for one snapshot.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PortalFrame {
    pub regions: Vec<Region>,
}

static FRAME: Mutex<Option<Arc<PortalFrame>>> = Mutex::new(None);

static SCRIPT_HOVER: Mutex<Option<ObjectKey>> = Mutex::new(None);

/// Test driver only (`crate::portal_script`): the key the window treats as hovered while the cursor hovers no
/// object, so a headless live run can dump the hover label. None clears it.
pub fn set_script_hover(key: Option<ObjectKey>) {
    if let Ok(mut g) = SCRIPT_HOVER.lock() {
        *g = key;
    }
}

/// The test driver's hovered key ([`set_script_hover`]).
pub fn script_hover() -> Option<ObjectKey> {
    SCRIPT_HOVER.lock().ok().and_then(|g| *g)
}

/// The last published frame (empty before the first publish).
pub fn frame() -> Arc<PortalFrame> {
    FRAME.lock().ok().and_then(|f| f.clone()).unwrap_or_default()
}

pub(crate) fn publish_frame(f: PortalFrame) {
    if let Ok(mut g) = FRAME.lock() {
        *g = Some(Arc::new(f));
    }
}

#[derive(Debug, Default)]
pub struct PortalBinding {
    pub(crate) object_input: crate::world_pointer::ObjectInput,
    tables: Option<Arc<Tables>>,
    warps: BTreeMap<u32, LiveWarp>,
    objects: BTreeMap<u32, LiveObject>,
    // A link may confirm the other end before that object is assigned.
    portal_owners: BTreeMap<u32, u32>,
    portals: BTreeMap<u32, PortalInfo>,
    den_available: Option<bool>,
    level: Option<u16>,
    multiplayer: bool,
    /// No other player in the game's roster (`set_solo`, play.rs HOOK each tick).
    solo: bool,
    generation: u32,
    warp_generation: u32,
    commands: Vec<ObjectCommand>,
    sounds: Vec<PortalSound>,
    /// The exact 0x07 / 0x08 room keys (tile x, tile y, level), used by label lookup.
    rooms: BTreeSet<(u16, u16, u8)>,
    /// The last 0x07 is a label hint.
    last_room: Option<(u16, u16, u8)>,
    /// added to every warp label anchor ([`label_offset`]).
    pub label_offset: [f32; 2],
    /// the doors' client state (`crate::door_state`).
    doors: crate::door_state::DoorStates,
    /// the wanted 3D state loop per object (its HD state's `audioId`) and its voice.
    loops: BTreeMap<u32, Loop>,
    /// Live opened waypoints (`mode == 2` -> `object_waypoint_fire_loop` 3D).
    waypoint_loops: BTreeMap<u32, Loop>,
    /// HD state-machine idle loops owned by other bindings (wells `shrine_idle_hd`, special chests
    /// `object_special_chest_hd`, Diablo seals `object_diabloseal_active_hd`, etc.).
    extra_loops: BTreeMap<u32, Loop>,
    /// Single shared voice per `Compound < 0` looping sound (`player_townportal_loop_hd`,
    /// `object_waypoint_fire_loop`, etc.), tracking the closest in-range emitter.
    compound_loops: BTreeMap<String, (u64, String, String)>,
    /// voices of ended loops, stopped by the next [`PortalBinding::run_loops`].
    stopped: Vec<u64>,
    last_advance: Option<std::time::Instant>,
    /// the door mode last fed to the host (`feed_mode`), by GUID ([`Self::feed_doors`]).
    door_fed: BTreeMap<u32, (ObjectKey, u8)>,
    /// the live door instance keys of `door_pick` (it spawns the doors), by GUID.
    door_keys: BTreeMap<u32, ObjectKey>,
    /// True once the Cairn Stones lightning storm starts or the Tristram Red Portal (record 60) is open,
    /// silencing `cairn_stone_1..5` mode-2 glow loops while keeping the visual glow active.
    cairn_stones_silenced: bool,
}

/// one object's HD state loop (`ObjectDef::mode_audio`).
#[derive(Clone, Debug, PartialEq)]
struct Loop {
    sound: String,
    at: [f32; 2],
    /// (voice, selected member, file) while it plays.
    voice: Option<(u64, String, String)>,
    started: bool,
}

/// The shrines' HD state sound on (default) or off (`0`).
pub(crate) fn shrine_idle_on(value: Option<&str>) -> bool {
    value.is_none_or(|v| v.trim() != "0")
}

/// the HD state loops of portal objects on (default) or off (`D2R_PORTAL_LOOP=0`).
pub fn loop_enabled() -> bool {
    std::env::var("D2R_PORTAL_LOOP").map_or(true, |v| v.trim() != "0")
}

/// the `audioId` of each `modeId` (0..7) of the HD state machine named by a definition's
/// `UnitRootComponent.state_machine_filename`. SOURCE (installed): `town_portal_state_machine.json` states Operating
/// (modeId 1) and Opened (modeId 2) carry `player_townportal_loop_hd` (sounds.txt `Loop` 1, `Fade In` / `Fade Out` 25).
pub fn state_audio(definition: &str, read: &dyn Fn(&str) -> Result<Vec<u8>, String>) -> Result<[Option<String>; 8], String> {
    let json = |p: &str| -> Result<serde_json::Value, String> {
        let b = read(p)?;
        serde_json::from_str(String::from_utf8_lossy(&b).trim_start_matches('\u{feff}')).map_err(|e| format!("{p}: {e}"))
    };
    let def = json(definition)?;
    let components = def["entities"].as_array().into_iter().flatten().flat_map(|e| e["components"].as_array().into_iter().flatten());
    let sm = components.filter(|c| c["type"] == "UnitRootComponent").find_map(|c| c["state_machine_filename"].as_str().filter(|s| !s.is_empty()).map(str::to_owned));
    let mut out: [Option<String>; 8] = Default::default();
    let Some(sm) = sm else { return Ok(out) };
    for st in json(&sm)?["states"].as_array().into_iter().flatten() {
        let (Some(m), Some(a)) = (st["modeId"].as_u64(), st["audioId"].as_str()) else { continue };
        if let Some(slot) = usize::try_from(m).ok().and_then(|m| out.get_mut(m))
            && !a.is_empty()
        {
            *slot = Some(a.to_owned());
        }
    }
    Ok(out)
}

/// Label hint: the nearest room origin preceding this point. Only unit events change lifetime.
fn room_of(rooms: &BTreeSet<(u16, u16, u8)>, subtile: [f32; 2]) -> Option<(u16, u16, u8)> {
    let tile = subtile.map(|p| p as i32 / SUBTILES_PER_TILE);
    let room = rooms.iter().copied()
        .filter(|&(x, y, _)| i32::from(x) <= tile[0] && i32::from(y) <= tile[1])
        .min_by_key(|&(x, y, _)| (tile[0] - i32::from(x)).max(tile[1] - i32::from(y)))?;
    let (x, y, _) = room;
    (rooms.range((x, y, 0)..=(x, y, u8::MAX)).count() == 1).then_some(room)
}

/// world: the live mode of a server object for its HD effect's `__a_ObjectState` (d2r-render
/// `world_host::object_fx`, clientportal round 1314).
pub(crate) fn feed_mode(input: &crate::world_pointer::ObjectInput, key: ObjectKey, mode: u8) {
    #[cfg(feature = "world")]
    if let Some(k) = key.supplier_key() {
        if let Some(source) = &input.0 { source.set_mode(k, mode); }
        else { d2r_render::world_host::object_fx::set_mode(k, mode); }
    }
    #[cfg(not(feature = "world"))]
    let _ = (input, key, mode);
}

/// world, item 8: the shrines.txt code of a shrine object (0x51 interact type) for the type
/// overlay above it (d2r-render `object_fx::SHRINE_ICONS`).
fn feed_shrine(input: &crate::world_pointer::ObjectInput, key: ObjectKey, code: u8) {
    #[cfg(feature = "world")]
    if let Some(k) = key.supplier_key() {
        if let Some(source) = &input.0 { source.set_shrine(k, code); }
        else { d2r_render::world_host::object_fx::set_shrine(k, code); }
    }
    #[cfg(not(feature = "world"))]
    let _ = (input, key, code);
}

/// `D2R_PORTAL_SOLO_LABEL=0` keeps the owner name in a solo game.
fn solo_label() -> bool {
    std::env::var("D2R_PORTAL_SOLO_LABEL").map_or(true, |v| v.trim() != "0")
}

impl PortalBinding {
    /// test driver (play.rs HOOK, `D2R_CLIENT_CAST_SCRIPT_HOVER_TP=1`): the live selectable portal objects
    /// (objects.txt `SubClass` 4 kind) and their subtiles.
    pub fn live_portals(&self) -> Vec<(ObjectKey, [f32; 2])> {
        let Some(t) = self.tables.as_ref() else { return Vec::new() };
        self.objects
            .values()
            .filter(|o| t.objects.get(&o.record).is_some_and(|d| d.kind == ObjectKind::Portal) && self.object_selectable(o))
            .map(|o| (o.key, o.subtile))
            .collect()
    }

    /// Whether the game's roster lists no player besides the local one.
    pub fn set_solo(&mut self, solo: bool) {
        self.solo = solo;
    }

    pub fn new(tables: Tables) -> Self {
        Self {
            generation: GENERATION_BASE,
            warp_generation: WARP_GENERATION_BASE,
            multiplayer: true,
            label_offset: label_offset(),
            doors: if crate::door_state::enabled() { crate::door_state::DoorStates::new(tables.door_rows.clone()) } else { Default::default() },
            tables: Some(Arc::new(tables)),
            ..Self::default()
        }
    }

    pub fn from_active() -> Self {
        if !enabled() {
            return Self::default();
        }
        Tables::from_active().map(Self::new).unwrap_or_default()
    }

    fn next_object_key(&mut self, guid: u32) -> ObjectKey {
        self.generation += 1;
        if self.generation >= 1 << 29 {
            self.generation = GENERATION_BASE + 1;
        }
        ObjectKey { guid, generation: self.generation }
    }

    fn next_warp_key(&mut self, guid: u32) -> ObjectKey {
        self.warp_generation += 1;
        if self.warp_generation >= 1 << 31 {
            self.warp_generation = WARP_GENERATION_BASE + 1;
        }
        ObjectKey { guid, generation: self.warp_generation }
    }

    /// Replace the current game's confirmed Footsteps owners, independent of portal visibility.
    pub fn sync_chronicle_footsteps(&self, owners: impl Iterator<Item = u32>) {
        #[cfg(feature = "world")]
        if let Some(source) = &self.object_input.0 {
            source.set_chronicle_footsteps(owners);
        }
        #[cfg(not(feature = "world"))]
        let _ = owners;
    }

    /// Play supplies each confirmed owner's active reward mask, or zero for unknown owners.
    /// Every live Town Portal without a confirmed eligible owner resets to the default portal.
    pub fn sync_chronicle_portals_by_owner(&self, mask: impl Fn(u32) -> u8) {
        #[cfg(feature = "world")]
        if let Some(source) = &self.object_input.0 {
            for (&guid, o) in &self.objects {
                if o.record == 59
                    && let Some(key) = o.key.supplier_key()
                {
                    let enabled = self
                        .portal_owners
                        .get(&guid)
                        .copied()
                        .is_some_and(|owner| owner != u32::MAX && (mask(owner) & 4) != 0);
                    source.set_chronicle_portal(key, enabled);
                }
            }
        }
        #[cfg(not(feature = "world"))]
        let _ = mask;
    }

    fn clear_chronicle_portal(&self, object: &LiveObject) {
        #[cfg(feature = "world")]
        if object.record == 59
            && let Some(source) = &self.object_input.0
            && let Some(key) = object.key.supplier_key()
        {
            source.set_chronicle_portal(key, false);
        }
        #[cfg(not(feature = "world"))]
        let _ = object;
    }

    fn drop_all(&mut self) {
        for o in std::mem::take(&mut self.objects).into_values() {
            self.clear_chronicle_portal(&o);
            self.commands.push(ObjectCommand::Despawn { key: o.key });
        }
        self.doors.clear();
        for l in std::mem::take(&mut self.loops).into_values() {
            self.stopped.extend(l.voice.map(|v| v.0));
        }
        for l in std::mem::take(&mut self.waypoint_loops).into_values() {
            self.stopped.extend(l.voice.map(|v| v.0));
        }
        for l in std::mem::take(&mut self.extra_loops).into_values() {
            self.stopped.extend(l.voice.map(|v| v.0));
        }
        for v in std::mem::take(&mut self.compound_loops).into_values() {
            self.stopped.push(v.0);
        }
        self.warps.clear();
        self.portal_owners.clear();
        self.portals.clear();
        self.rooms.clear();
        self.last_room = None;
        self.level = None;
        self.cairn_stones_silenced = false;
    }

    /// The level a warp leads out of: its own room's level, else the player's level.
    fn warp_level(&self, w: &LiveWarp) -> Option<u16> {
        w.plan_level.or(w.room.map(|r| u16::from(r.2))).or(self.level)
    }

    fn remove_object(&mut self, guid: u32) {
        if let Some(o) = self.objects.remove(&guid) {
            self.clear_chronicle_portal(&o);
            self.commands.push(ObjectCommand::Despawn { key: o.key });
        }
        self.update_loop(guid);
    }

    /// Silence or re-enable `cairn_stone_1..5` mode-2 ambient glow loops across live Cairn Stones.
    /// In retail D2R, the stone glow hums fade out when the lightning storm begins and remain silent
    /// once the Tristram Red Portal opens while the stones stay visually lit in mode 2.
    pub fn set_cairn_stones_silenced(&mut self, silenced: bool) {
        if self.cairn_stones_silenced == silenced {
            return;
        }
        self.cairn_stones_silenced = silenced;
        let Some(tables) = self.tables.as_ref() else { return };
        let guids: Vec<u32> = self
            .objects
            .iter()
            .filter_map(|(&guid, o)| {
                tables
                    .objects
                    .get(&o.record)
                    .is_some_and(|d| d.kind == ObjectKind::CairnStone)
                    .then_some(guid)
            })
            .collect();
        for guid in guids {
            self.update_loop(guid);
        }
    }

    /// the loop of `guid`'s shown mode ([`ObjectDef::mode_audio`]); a change stops the old voice (its
    /// row's `Fade Out`) and queues the new one. The same `audioId` in the next mode keeps playing (HYPOTHESIS: the
    /// state machine restarts nothing between states of one sound).
    fn update_loop(&mut self, guid: u32) {
        let want = self
            .objects
            .get(&guid)
            .filter(|_| loop_enabled())
            .and_then(|o| {
                let def = self.tables.as_ref()?.objects.get(&o.record)?;
                if self.cairn_stones_silenced && def.kind == ObjectKind::CairnStone {
                    return None;
                }
                Some((def.mode_audio.get(usize::from(o.mode))?.clone()?, o.subtile))
            });
        if self.loops.get(&guid).map(|l| &l.sound) == want.as_ref().map(|w| &w.0) {
            return;
        }
        if let Some(old) = self.loops.remove(&guid) {
            self.stopped.extend(old.voice.map(|v| v.0));
        }
        if let Some((sound, at)) = want {
            self.loops.insert(guid, Loop { sound, at, voice: None, started: false });
        }
    }

    /// Sync live opened waypoints (`mode == 2`) to their HD state-machine sound
    /// `object_waypoint_fire_loop` (`Loop 1`, `Falloff 6`, `Volume 63`, `Is2D 0`). Off: `D2R_WAYPOINT_LOOP=0`.
    pub fn sync_waypoint_loops(&mut self, opened: &[(u32, [f32; 2])]) {
        let on = loop_enabled() && std::env::var("D2R_WAYPOINT_LOOP").map_or(true, |v| v.trim() != "0");
        let want: BTreeMap<u32, [f32; 2]> = if on { opened.iter().copied().collect() } else { BTreeMap::new() };
        let stale: Vec<u32> = self.waypoint_loops.keys().copied().filter(|g| !want.contains_key(g)).collect();
        for g in stale {
            if let Some(old) = self.waypoint_loops.remove(&g) {
                self.stopped.extend(old.voice.map(|v| v.0));
            }
        }
        for (guid, at) in want {
            match self.waypoint_loops.get_mut(&guid) {
                Some(l) => l.at = at,
                None => {
                    self.waypoint_loops.insert(
                        guid,
                        Loop { sound: "object_waypoint_fire_loop".to_owned(), at, voice: None, started: false },
                    );
                }
            }
        }
    }

    /// Sync HD state-machine loops for containers, wells, and seals (e.g. `shrine_idle_hd` on healing/mana
    /// wells, `object_special_chest_hd` on special chests) into the shared 3.5x-distance-gated loop runner.
    pub fn sync_extra_loops(&mut self, active: &[(u32, String, [f32; 2])]) {
        let on = loop_enabled();
        let want: BTreeMap<u32, (&str, [f32; 2])> = if on {
            active.iter().map(|(g, s, at)| (*g, (s.as_str(), *at))).collect()
        } else {
            BTreeMap::new()
        };
        let stale: Vec<u32> = self.extra_loops.keys().copied().filter(|g| !want.contains_key(g)).collect();
        for g in stale {
            if let Some(old) = self.extra_loops.remove(&g) {
                self.stopped.extend(old.voice.map(|v| v.0));
            }
        }
        for (guid, (sound, at)) in want {
            let changed = self.extra_loops.get(&guid).is_some_and(|l| l.sound != sound);
            if changed {
                if let Some(old) = self.extra_loops.remove(&guid) {
                    self.stopped.extend(old.voice.map(|v| v.0));
                }
            }
            match self.extra_loops.get_mut(&guid) {
                Some(l) => l.at = at,
                None => {
                    self.extra_loops.insert(
                        guid,
                        Loop { sound: sound.to_owned(), at, voice: None, started: false },
                    );
                }
            }
        }
    }

    /// Stop any pending stopped voices (used while a loading screen covers the world so stale
    /// act loops stop immediately without starting new loops before the world is visible).
    pub fn drain_stopped_loops(&mut self, sounds: &mut crate::item_sounds::ItemSounds) {
        for v in std::mem::take(&mut self.compound_loops).into_values() {
            sounds.stop_voice(v.0);
        }
        for v in self.stopped.drain(..) {
            sounds.stop_voice(v);
        }
    }

    /// Stop ended loops and gate every 3D loop on its
    /// sounds.txt `Falloff` 3.5x distance (no `maxaudibledistance` cap), stop playing loops cleanly (`Fade Out`) when
    /// walking out of range, and seamlessly start/restart when entering range. Looping rows with
    /// `Compound < 0` (such as Town Portals and opened waypoints) share one voice positioned at the
    /// closest in-range emitter so multiple portals/waypoints never stack or fight over `Stop Inst`.
    /// Non-looping state chimes (`shrine_idle_hd`, `Loop=0`) play once per approach and re-arm only
    /// after leaving 3.5x range.
    pub fn run_loops(&mut self, sounds: &mut crate::item_sounds::ItemSounds, listener: [f32; 2]) {
        for v in self.stopped.drain(..) {
            sounds.stop_voice(v);
        }
        let mut compound_best: BTreeMap<String, (f32, [f32; 2])> = BTreeMap::new();
        for l in self
            .loops
            .values_mut()
            .chain(self.waypoint_loops.values_mut())
            .chain(self.extra_loops.values_mut())
        {
            let in_range = sounds.in_range(&l.sound, l.at, listener);
            if sounds.is_looped(&l.sound) && sounds.is_compound_negative(&l.sound) {
                if let Some((v, ..)) = l.voice.take() {
                    sounds.stop_voice(v);
                }
                l.started = false;
                if in_range {
                    let dx = l.at[0] - listener[0];
                    let dy = l.at[1] - listener[1];
                    let d2 = dx * dx + dy * dy;
                    let replace = compound_best.get(&l.sound).is_none_or(|&(best, _)| d2 < best);
                    if replace {
                        compound_best.insert(l.sound.clone(), (d2, l.at));
                    }
                }
                continue;
            }
            match &l.voice {
                Some((v, member, path)) => {
                    if !sounds.place_voice(*v, member, path, l.at, listener) {
                        l.voice = None;
                        if !in_range || sounds.is_looped(&l.sound) {
                            l.started = false;
                        }
                    }
                }
                None if !in_range => {
                    l.started = false;
                }
                None if !l.started => {
                    l.started = true;
                    l.voice = sounds.play_loop_at(&l.sound, l.at, listener);
                    if l.voice.is_none() && sounds.is_looped(&l.sound) {
                        l.started = false;
                    }
                }
                None => {}
            }
        }
        let stale: Vec<String> = self
            .compound_loops
            .keys()
            .filter(|s| !compound_best.contains_key(*s))
            .cloned()
            .collect();
        for s in stale {
            if let Some((v, ..)) = self.compound_loops.remove(&s) {
                sounds.stop_voice(v);
            }
        }
        for (sound, (_, at)) in compound_best {
            let keep = match self.compound_loops.get(&sound) {
                Some((v, member, path)) => sounds.place_voice(*v, member, path, at, listener),
                None => false,
            };
            if !keep {
                self.compound_loops.remove(&sound);
                if let Some(started) = sounds.play_loop_at(&sound, at, listener) {
                    self.compound_loops.insert(sound, started);
                }
            }
        }
    }

    /// Round 1316 test view: the HD state loop queued or playing for object `guid`.
    #[cfg(test)]
    pub fn loop_sound(&self, guid: u32) -> Option<&str> {
        self.loops.get(&guid).map(|l| l.sound.as_str())
    }

    /// the live doors' client state.
    pub fn doors(&self) -> &crate::door_state::DoorStates {
        &self.doors
    }

    fn opens_at(&self, record: u16, mode: u8) -> Option<std::time::Instant> {
        let ms = self.tables.as_ref()?.objects.get(&record)?.operate_ms?;
        (mode == 1).then(|| std::time::Instant::now() + std::time::Duration::from_millis(u64::from(ms)))
    }

    fn set_mode(&mut self, guid: u32, mode: u8) {
        let Some(record) = self.objects.get(&guid).map(|o| o.record) else { return };
        let opens_at = self.opens_at(record, mode);
        let Some(o) = self.objects.get_mut(&guid) else { return };
        if o.mode != mode && mode == PORTAL_OPEN_MODE && PORTAL_SOUND_CLASSES.contains(&o.record) {
            self.sounds.push(PortalSound { sound: PORTAL_OPEN_SOUND, emitter: o.subtile, player: None });
        }
        // Play the class sound first, e.g. `object_diabloseal` for a summit statue entering mode 4.
        if o.mode != mode
            && let Some(sound) = crate::door_state::special_sound(o.record, mode)
        {
            self.sounds.push(PortalSound { sound, emitter: o.subtile, player: None });
        }
        // the class table's entry of the new mode (stairs, trap doors; `door_state::mode_sound`).
        if o.mode != mode
            && let Some(sound) = crate::door_state::mode_sound(o.record, mode)
        {
            self.sounds.push(PortalSound { sound, emitter: o.subtile, player: None });
        }
        let prev_mode = o.mode;
        o.mode = mode;
        o.confirmed_mode = mode;
        o.opens_at = opens_at;
        if self.tables.as_ref().and_then(|t| t.objects.get(&o.record)).is_some_and(|d| d.kind == ObjectKind::Shrine) {
            eprintln!("shrine: 0x0E guid {guid} rec {} code {} mode {prev_mode} -> {mode}", o.record, o.interact_type);
        }
        feed_mode(&self.object_input, o.key, mode);
        let silence_stones = record == 60 && mode != 0;
        self.update_loop(guid);
        if silence_stones {
            self.set_cairn_stones_silenced(true);
        }
    }

    /// The client's own mode 1 -> 2 step at the end of a non-cycling operate animation ([`ObjectDef::operate_ms`]),
    /// as of `now`. True when an object changed.
    pub fn advance_at(&mut self, now: std::time::Instant) -> bool {
        let mut changed = false;
        let mut moved = Vec::new();
        for (&guid, o) in self.objects.iter_mut() {
            if o.mode == 1 && o.opens_at.is_some_and(|t| now >= t) {
                o.mode = 2;
                o.opens_at = None;
                if self.tables.as_ref().and_then(|t| t.objects.get(&o.record)).is_some_and(|d| d.kind == ObjectKind::Shrine) {
                    eprintln!("shrine: advance guid {guid} rec {} code {} mode 1 -> 2", o.record, o.interact_type);
                }
                feed_mode(&self.object_input, o.key, 2);
                if let Some(sound) = crate::door_state::mode_sound(o.record, 2) {
                    self.sounds.push(PortalSound { sound, emitter: o.subtile, player: None });
                }
                moved.push(guid);
                changed = true;
            }
        }
        for guid in moved {
            self.update_loop(guid);
        }
        // the doors' transition ticks since the last call.
        let elapsed = self.last_advance.map_or(0, |t| u64::try_from(now.saturating_duration_since(t).as_millis()).unwrap_or(u64::MAX));
        self.last_advance = Some(now);
        changed |= self.doors.advance_ms(elapsed);
        self.feed_doors();
        changed
    }

    /// each live door's shown mode (`door_state`, the client's own transition modes 1 and 3
    /// included) goes to the host's object mode input when it changed, for the HD door clip (d2r-render
    /// `door_anim`). A server 0x0E of a door does not reach [`Self::set_mode`], so this is its only feed.
    fn feed_doors(&mut self) {
        self.door_fed.retain(|g, _| self.door_keys.contains_key(g));
        for (guid, key) in &self.door_keys {
            let Some(mode) = self.doors.mode(*guid) else { continue };
            if self.door_fed.get(guid) != Some(&(*key, mode)) {
                self.door_fed.insert(*guid, (*key, mode));
                feed_mode(&self.object_input, *key, mode);
            }
        }
    }

    /// The `door_pick` host commands of this publish, before they go to the host:
    /// a spawn gives its GUID's key (fed its current mode at once), a despawn drops it.
    pub fn note_door_commands(&mut self, commands: &[ObjectCommand]) {
        let mut any = false;
        for c in commands {
            match c {
                ObjectCommand::Spawn { key, .. } => {
                    self.door_keys.insert(key.guid, *key);
                    any = true;
                }
                ObjectCommand::Despawn { key } => {
                    if self.door_keys.get(&key.guid) == Some(key) {
                        self.door_keys.remove(&key.guid);
                    }
                }
            }
        }
        if any {
            self.feed_doors();
        }
    }

    /// The installed level name of `level` (levels.txt `LevelName`), for the
    /// "<level> Waypoint" hover title (`object_labels::ObjectLabelCatalog::titled`).
    pub(crate) fn level_name(&self, level: Option<u16>) -> Option<String> {
        self.tables.as_ref()?.level_name(level?, None)
    }

    /// Live server portals, shrines, wells, and quest objects as automap icon marks
    /// (`default03/tiles.sprite` / `objects.txt` `AutoMap` cel).
    pub fn automap_marks(&self) -> Vec<crate::automap_marks::Mark> {
        use crate::automap_marks::{
            classic_portal_mark, live_objects_on, object_automap_cel, portal_cross_on, Kind, Mark,
        };
        if !live_objects_on() {
            return Vec::new();
        }
        let Some(tables) = self.tables.as_ref() else { return Vec::new() };
        let cross = portal_cross_on();
        self.objects
            .values()
            .filter_map(|o| {
                let def = tables.objects.get(&o.record)?;
                if cross && let Some(marked) = classic_portal_mark(o.record, self.level) {
                    return marked.then_some(Mark { subtile: o.subtile, walk: None, kind: Kind::PortalCross });
                }
                let (cel, replace_static) = object_automap_cel(
                    o.record,
                    def.automap,
                    def.kind == ObjectKind::Portal,
                    def.kind == ObjectKind::Shrine,
                    def.kind == ObjectKind::Well,
                    if o.record == crate::automap_marks::SEWER_STAIRS { o.confirmed_mode } else { o.mode },
                )?;
                Some(Mark { subtile: o.subtile, walk: None, kind: Kind::ObjectCel { cel, replace_static } })
            })
            .collect()
    }

    /// [`Self::advance_at`] now (play HOOK, once per loop tick).
    pub fn advance(&mut self) -> bool {
        let mut changed = self.advance_at(std::time::Instant::now());
        if let Some(tables) = self.tables.as_deref() {
            for w in self.warps.values_mut().filter(|w| w.pending_level.is_some()) {
                let (class, subtile) = (w.class, w.subtile);
                changed |= w.retry_destination(self.level, |level| {
                    let Some(row) = tables.ambiguous_exit(level, class) else { return WarpLookup::default() };
                    resolve_plan_warp_meta(class, subtile, Some(level), Some(&row.name))
                });
            }
        }
        changed
    }

    /// Call after `ClientWorld::apply(event)` (world_pointer HOOK). `level`: `ClientWorld::current_level`.
    pub fn on_event(&mut self, event: &WorldEvent, level: Option<u16>) -> bool {
        let Some(tables) = self.tables.clone() else { return false };
        match event {
            WorldEvent::UnloadComplete => {
                self.drop_all();
                return true;
            }
            WorldEvent::ActLoaded { area, .. } => {
                self.drop_all();
                self.level = level.or_else(|| (*area != 0).then_some(*area));
                return true;
            }
            _ => {
                self.level = level.or(self.level);
            }
        }
        match event {
            WorldEvent::Room(room) => {
                let key = (room.tile_x, room.tile_y, room.level);
                if room.added {
                    self.last_room = Some(key);
                    self.rooms.insert(key)
                } else {
                    if self.last_room == Some(key) {
                        self.last_room = None;
                    }
                    // S2C 0x08 has no unit identities. 0x0A is the unit retirement.
                    self.rooms.remove(&key)
                }
            }
            WorldEvent::Object(a) => {
                if self.objects.contains_key(&a.guid) {
                    self.portal_owners.remove(&a.guid);
                }
                self.remove_object(a.guid);
                self.portals.remove(&a.guid);
                // a door record's client state (`door_state`); door_pick spawns and offers it.
                let door = self.doors.assign(a.guid, a.class, [a.position.x, a.position.y], a.mode);
                let Some(def) = tables.objects.get(&a.class) else { return door };
                let key = self.next_object_key(a.guid);
                let subtile = [f32::from(a.position.x), f32::from(a.position.y)];
                if let Some(path) = &def.path {
                    self.commands.push(ObjectCommand::Spawn { key, subtile, mode: a.mode, record: a.class, definition: path.clone() });
                    if def.kind == ObjectKind::Shrine {
                        eprintln!("shrine: 0x51 guid {} rec {} code {} mode {} at ({}, {})", a.guid, a.class, a.interact_type, a.mode, a.position.x, a.position.y);
                        feed_shrine(&self.object_input, key, a.interact_type);
                    }
                    feed_mode(&self.object_input, key, a.mode);
                }
                if a.mode == PORTAL_OPEN_MODE && PORTAL_SOUND_CLASSES.contains(&a.class) {
                    self.sounds.push(PortalSound { sound: PORTAL_OPEN_SOUND, emitter: subtile, player: None });
                } else if a.class == 100 && a.mode == 1
                    && let Some(sound) = crate::door_state::mode_sound(a.class, a.mode)
                {
                    // Tal Rasha's Tomb Wall (`DurielPortal`, rec 100) spawns directly in Operating mode (1)
                    // when the Horadric Staff ritual completes; play its crumbling stone sound on spawn.
                    self.sounds.push(PortalSound { sound, emitter: subtile, player: None });
                }
                let opens_at = self.opens_at(a.class, a.mode);
                // One line per portal object the server assigns.
                if def.kind == ObjectKind::Portal {
                    eprintln!("portal: object {} record {} at ({}, {}) mode {} area {} definition {:?}", a.guid, a.class, a.position.x, a.position.y, a.mode, a.interact_type, def.path);
                }
                let level = room_of(&self.rooms, subtile).map(|r| u16::from(r.2)).or(self.level);
                self.objects.insert(a.guid, LiveObject { key, record: a.class, subtile, mode: a.mode, confirmed_mode: a.mode, interact_type: a.interact_type, opens_at, level });
                self.update_loop(a.guid);
                if a.class == 60 && a.mode != 0 {
                    self.set_cairn_stones_silenced(true);
                }
                true
            }
            WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }) if unit.unit_type == UNIT_OBJECT => {
                let had = self.objects.contains_key(&unit.id.0);
                self.remove_object(unit.id.0);
                self.portal_owners.remove(&unit.id.0);
                self.portals.remove(&unit.id.0);
                self.doors.remove(unit.id.0) || had
            }
            WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }) if unit.unit_type == UNIT_WARP => self.warps.remove(&unit.id.0).is_some(),
            _ => false,
        }
    }

    /// The raw frame of the same event (play.rs HOOK): 0x09 warps, 0x0A warp removal, 0x0E object mode, 0x5E quest
    /// picks, 0x60 / 0x82 portal destination and owner. True when something changed.
    pub fn on_frame(&mut self, raw: &[u8]) -> bool {
        if self.tables.is_none() || raw.is_empty() {
            return false;
        }
        match raw[0] {
            0x09 => match ServerMessage::decode(raw) {
                Ok(ServerMessage::AssignWarp(w)) if w.unit_type == UNIT_WARP => {
                    let key = self.next_warp_key(w.unit_id);
                    let subtile = [f32::from(w.x), f32::from(w.y)];
                    // The last reveal can hint at the destination label, even without unit-to-room membership.
                    // The last reveal can hint at the destination label, even without unit-to-room membership.
                    let room = self.last_room.filter(|r| room_of(&BTreeSet::from([*r]), subtile).is_some())
                        .or_else(|| room_of(&self.rooms, subtile));
                    let plan_level = self.tables.as_deref().and_then(|t| plan_level_at(t, subtile));
                    let level = plan_level.or(room.map(|r| u16::from(r.2))).or(self.level);
                    let use_vis = warp_vis_dest_on();
                    let expected = level.filter(|_| use_vis).and_then(|id| self.tables.as_ref()?.ambiguous_exit(id, w.class_id));
                    let WarpLookup { waiting, meta } = resolve_plan_warp_meta(w.class_id, subtile, level, expected.map(|r| r.name.as_str()));
                    let pending_level = level.filter(|_| waiting && expected.is_some());
                    eprintln!("warp: warp {} class {} at ({}, {}) room {room:?} plan level {plan_level:?} level {level:?} meta {meta:?}", w.unit_id, w.class_id, w.x, w.y);
                    let dir = self
                        .tables
                        .as_ref()
                        .filter(|t| t.has_split_dir(w.class_id))
                        .and_then(|_| meta.map(|(d, _)| d));
                    let dest = if use_vis { meta.and_then(|(_, dest)| dest) } else { None };
                    #[cfg(feature = "world")]
                    if let Some(name) = self.tables.as_deref().and_then(|t| t.warp_name(w.class_id, dir)) {
                        d2r_render::world_host::warp_light::preload_roomtile(name);
                    }
                    self.warps.insert(w.unit_id, LiveWarp { key, class: w.class_id, subtile, room, plan_level, dir, dest, pending_level });
                    true
                }
                _ => false,
            },
            0x0A => match ServerMessage::decode(raw) {
                Ok(ServerMessage::RemoveUnit(m)) if m.unit_type == UNIT_WARP => self.warps.remove(&m.unit_id).is_some(),
                _ => false,
            },
            0x0E => {
                let Some((CastPacket::ObjectState { unit_type: UNIT_OBJECT, unit_id: guid, message, targetable, anim_mode: mode }, _)) = parse_cast(raw) else {
                    return false;
                };
                if quest_object_parity_on() && (!matches!(message, 0 | 3 | 0x15) || mode >= 8) {
                    return false;
                }
                // Apply the door's 0x0E state update.
                if self.doors.set_mode(guid, u8::try_from(mode).unwrap_or(u8::MAX), targetable) {
                    self.feed_doors();
                    return true;
                }
                if !self.objects.contains_key(&guid) {
                    return false;
                }
                self.set_mode(guid, u8::try_from(mode).unwrap_or(u8::MAX));
                true
            }
            0x4D if shrine_sound_enabled() => {
                let Some(ShrineActivation { object: guid, player, code: wire_code }) = parse_cast(raw).and_then(|(p, _)| p.shrine_activation()) else {
                    return false;
                };
                // Even if the shrine object is offscreen or not yet indexed in `self.objects`, the wire code
                // still names the shrine and `player` identifies the activating player (`play.rs` plays it at the
                // listener when `player == self.world.player_id`).
                let (code, emitter) = match self.objects.get(&guid) {
                    Some(o) => {
                        let shrine = self.tables.as_ref().and_then(|t| t.objects.get(&o.record)).is_some_and(|d| d.kind == ObjectKind::Shrine);
                        (if shrine { o.interact_type } else { wire_code }, o.subtile)
                    }
                    None => (wire_code, [0.0, 0.0]),
                };
                let Some(sound) = SHRINE_SOUNDS.get(usize::from(code)).copied().flatten() else { return false };
                self.sounds.push(PortalSound { sound, emitter, player: Some(player) });
                true
            }
            0x5E => {
                let Ok(ServerMessage::QuestIntroFlags(m)) = ServerMessage::decode(raw) else { return false };
                let avail = Some(m.flags[1] != 0);
                let changed = self.den_available != avail;
                self.den_available = avail;
                changed
            }
            0x60 | 0x82 => match ServerMessage::decode(raw) {
                Ok(ServerMessage::TownPortalState(m)) => {
                    self.portals.entry(m.unit_id).or_default().area = Some(u16::from(m.area));
                    true
                }
                Ok(ServerMessage::PortalOwner(m)) => {
                    let name = text(&m.owner_name[..m.owner_name.len().min(16)]);
                    for unit in [m.portal_id, m.target_portal_id] {
                        if unit != u32::MAX {
                            self.portal_owners.insert(unit, m.owner_id);
                            self.portals.entry(unit).or_default().owner = Some(name.clone());
                        }
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    pub fn take_commands(&mut self) -> Vec<ObjectCommand> {
        std::mem::take(&mut self.commands)
    }

    pub fn take_sounds(&mut self) -> Vec<PortalSound> {
        let mut out = std::mem::take(&mut self.sounds);
        out.extend(self.doors.take_sounds().into_iter().map(|s| PortalSound { sound: s.sound, emitter: s.at, player: None }));
        out
    }

    fn object_selectable(&self, o: &LiveObject) -> bool {
        self.tables.as_ref().and_then(|t| t.objects.get(&o.record)).is_some_and(|d| d.selectable.get(usize::from(o.mode)).copied().unwrap_or(false))
    }

    fn warp_offered(&self, w: &LiveWarp) -> bool {
        self.tables.as_ref().and_then(|t| t.warps.get(&w.class)).is_some_and(|r| !r.no_interact)
    }

    /// The objects and warps the pick may offer.
    pub fn pickables(&self) -> Vec<PickableObject> {
        let objects = self.objects.values().filter(|o| self.object_selectable(o)).map(|o| PickableObject { key: o.key, subtile: o.subtile, depth: iso_depth(o.subtile) });
        let warps = self.warps.values().filter(|w| self.warp_offered(w)).map(|w| PickableObject { key: w.key, subtile: w.subtile, depth: iso_depth(w.subtile) });
        objects.chain(warps).collect()
    }

    fn object_label(&self, t: &Tables, o: &LiveObject, def: &ObjectDef) -> Option<String> {
        match def.kind {
            ObjectKind::Shrine => t.shrine_name(o.interact_type),
            ObjectKind::Portal => {
                let info = self.portals.get(&o.key.guid)?;
                let mut s = t.level_name(info.area?, self.den_available)?;
                // Treat a realm roster with no other players (0x5B / 0x5C) as solo and omit the owner.
                // `D2R_PORTAL_SOLO_LABEL=0` keeps the multiplayer suffix.
                if self.multiplayer && !(self.solo && solo_label()) {
                    if let Some(owner) = info.owner.as_deref().filter(|n| !n.is_empty()) {
                        s.push_str(&format!(" ({owner}) "));
                    }
                }
                Some(s)
            }
            // Opened `OpenWarp` objects show a warp destination. Using the nearest live warp
            // as a proxy for one in the same or an adjacent room is a hypothesis. Fall back to `Name`.
            ObjectKind::Stairs => {
                if def.open_warp && o.mode == 2
                    && let Some(s) = self.warp_name_near(t, o.subtile)
                {
                    return Some(s);
                }
                t.key_text(&def.name_key)
            }
            ObjectKind::Well | ObjectKind::CairnStone => t.key_text(&def.name_key),
            ObjectKind::QuestObject => {
                // arcane-visuals 1212: `objects.txt` rec 298 (Arcane Sanctuary portal) and rec 342 (Mephisto HellGate)
                // have `Name = "portal"`, which `objects.json` resolves to "Portal" (the key "Portal" is the "Portal to "
                // prefix). Use the standalone label without a destination suffix.
                t.key_text(&def.name_key)
            }
        }
    }

    /// Destination level of live warp `w` (exact DS1 `Vis[m]` destination when known,
    /// falling back to `levels.txt` first-match lookup).
    fn warp_destination(&self, t: &Tables, w: &LiveWarp) -> Option<u16> {
        w.dest
            .filter(|_| warp_vis_dest_on())
            .or_else(|| self.warp_level(w).and_then(|l| t.warp_destination(l, w.class)))
    }

    /// the warp label of the live warp in the room of `at`, else the nearest live warp.
    fn warp_name_near(&self, t: &Tables, at: [f32; 2]) -> Option<String> {
        let room = room_of(&self.rooms, at);
        let d2 = |w: &LiveWarp| (w.subtile[0] - at[0]).powi(2) + (w.subtile[1] - at[1]).powi(2);
        let pick = |same: bool| self.warps.values().filter(|w| !same || (room.is_some() && room_of(&self.rooms, w.subtile) == room)).min_by(|a, b| d2(a).total_cmp(&d2(b)));
        let w = pick(true).or_else(|| pick(false))?;
        let to = self.warp_destination(t, w)?;
        t.warp_label_for_dest(to, self.den_available)
    }

    /// The pick regions and labels of the live warps and objects.
    pub fn frame(&self) -> PortalFrame {
        let Some(t) = self.tables.as_deref() else { return PortalFrame::default() };
        let mut regions = Vec::new();
        for o in self.objects.values().filter(|o| self.object_selectable(o)) {
            let Some(def) = t.objects.get(&o.record) else { continue };
            let area = def.collision_box.map(|b| b.map(|v| v as f32));
            let label = self.object_label(t, o, def).map(|s| ([0.0, def.name_offset as f32], s));
            let dest_level = (def.kind == ObjectKind::Portal)
                .then(|| self.portals.get(&o.key.guid).and_then(|p| p.area))
                .flatten();
            regions.push(Region { key: o.key, subtile: o.subtile, area, label, warp: false, lit: None, any_generation: false, roomtile: None, dest_level });
        }
        for w in self.warps.values().filter(|w| self.warp_offered(w)) {
            let Some(row) = t.warp_row_for_dir(w.class, w.dir) else { continue };
            let [sx, sy, dx, dy] = row.select;
            let [ox, oy] = self.label_offset;
            let anchor = [(sx + dx / 2) as f32 + ox, (sy + dy / 2) as f32 + oy];
            let dest_level = self.warp_destination(t, w);
            let label = dest_level.and_then(|to| t.warp_label_for_dest(to, self.den_available)).map(|s| (anchor, s));
            let area = Some([sx as f32, sy as f32, dx as f32, dy as f32]);
            let roomtile = t.warp_name(w.class, w.dir).map(str::to_owned);
            regions.push(Region { key: w.key, subtile: w.subtile, area, label, warp: true, lit: row.lit_tiles, any_generation: false, roomtile, dest_level });
        }
        // the doors' labels by their shown mode (`door_state`); the key is `door_pick`'s.
        for (guid, at) in self.doors.live() {
            let Some((key, offset)) = self.doors.label(guid) else { continue };
            let Some(text) = t.key_text(key) else { continue };
            let subtile = [f32::from(at[0]), f32::from(at[1])];
            regions.push(Region { key: ObjectKey { guid, generation: 0 }, subtile, area: None, label: Some(([0.0, offset as f32], text)), warp: false, lit: None, any_generation: true, roomtile: None, dest_level: None });
        }
        PortalFrame { regions }
    }

    /// Publish [`Self::frame`] for the window thread (world_pointer HOOK at the snapshot publish).
    pub fn publish(&self) {
        if self.tables.is_some() {
            self.object_input.publish_frame(self.frame());
        }
    }

    /// Test driver (`crate::portal_script`): the live offered warps as (id, destination level, subtile).
    pub fn script_warps(&self) -> Vec<(u32, Option<u16>, [f32; 2])> {
        let t = self.tables.as_deref();
        self.warps
            .values()
            .filter(|w| self.warp_offered(w))
            .map(|w| (w.key.guid, t.and_then(|t| self.warp_destination(t, w)), w.subtile))
            .collect()
    }

    /// Travel recorder only. Travincal's return landmark is a noninteractive warp.
    /// Its separate stairs can be pressed when open, but do not establish a destination.
    pub fn script_return_warp_landing(&self, want: u16, from: u16, at: (u16, u16)) -> Option<(String, i32)> {
        let offered = self.script_warps().into_iter()
            .filter(|w| w.1 == Some(from))
            .map(|w| landing_distance(at, w.2))
            .min()
            .map(|d| (format!("warp to {from}"), d));
        if (want, from) != (83, 100) {
            return offered;
        }

        let t = self.tables.as_deref()?;
        let stairs = self.objects.values().filter(|o| o.record == 386);
        eprintln!("travel landing 100 to 83 warps={} stairs386={}", self.warps.len(), stairs.clone().count());
        for o in stairs {
            eprintln!("travel landing stairs 386 guid={} mode={} selectable={} distance={}",
                o.key.guid, o.mode, self.object_selectable(o), landing_distance(at, o.subtile));
        }
        let nearest = self.warps.values().filter_map(|w| {
            // Never use the player's level as evidence of ownership. A last-room
            // hint can also share its origin with a reveal from a different level.
            let room = w.room.map(|r| u16::from(r.2));
            let owner = match (w.plan_level, w.room) {
                (_, Some((x, y, level))) if self.rooms.range((x, y, 0)..=(x, y, u8::MAX)).any(|r| r.2 != level) => None,
                (Some(plan), Some((_, _, level))) if plan != u16::from(level) => None,
                _ => w.plan_level.or(room),
            };
            let dest = self.warp_destination(t, w);
            let distance = landing_distance(at, w.subtile);
            eprintln!("travel landing warp id={} class={} owner={owner:?} plan={:?} room={room:?} plan_dest={:?} destination={dest:?} offered={} distance={distance}",
                w.key.guid, w.class, w.plan_level, w.dest, self.warp_offered(w));
            // A matching offered warp takes precedence even outside the landing limit.
            if offered.is_some() || w.class != 64 || !t.warps.get(&64).is_some_and(|row| row.no_interact)
                || owner != Some(83) || dest != Some(100) || w.dest.is_some_and(|l| l != 100)
            {
                return None;
            }
            // The resolver prefers plan metadata and otherwise takes the first matching
            // slot. Reject contradictory or zero Vis values even if a source says 100.
            if t.levels.get(&83).is_some_and(|row| row.warp.iter().zip(&row.vis).any(|(&class, &vis)| class == 64 && vis != 100)) {
                return None;
            }
            Some(distance)
        }).min();
        offered.or_else(|| nearest.map(|d| ("assigned warp 64 to 100".to_string(), d)))
    }

    /// Test driver: the live portal objects as (id, objects.txt record, mode, subtile).
    pub fn script_portals(&self) -> Vec<(u32, u16, u8, [f32; 2])> {
        let t = self.tables.as_deref();
        self.objects
            .values()
            .filter(|o| t.and_then(|t| t.objects.get(&o.record)).is_some_and(|d| d.kind == ObjectKind::Portal))
            .map(|o| (o.key.guid, o.record, o.mode, o.subtile))
            .collect()
    }

    /// drharro test driver (`crate::move_script` `shrine`): the live shrine objects as (pick key, 0x51
    /// interact type, mode, subtile, selectable).
    pub fn script_shrines(&self) -> Vec<(ObjectKey, u8, u8, [f32; 2], bool)> {
        let Some(t) = self.tables.as_deref() else { return Vec::new() };
        self.objects
            .values()
            .filter(|o| t.objects.get(&o.record).is_some_and(|d| d.kind == ObjectKind::Shrine))
            .map(|o| (o.key, o.interact_type, o.mode, o.subtile, self.object_selectable(o)))
            .collect()
    }

    /// drharro test driver: live quest/teleporter/boss-chamber objects (`QuestObject` and `Portal`)
    /// as `(pick key, objects.txt record, mode, subtile, selectable, hover label)`.
    pub fn script_quest_objects(&self) -> Vec<(ObjectKey, u16, u8, [f32; 2], bool, Option<String>)> {
        let Some(t) = self.tables.as_deref() else { return Vec::new() };
        self.objects
            .values()
            .filter_map(|o| {
                let def = t.objects.get(&o.record)?;
                if !matches!(def.kind, ObjectKind::QuestObject | ObjectKind::Portal) {
                    return None;
                }
                let label = self.object_label(t, o, def);
                Some((o.key, o.record, o.mode, o.subtile, self.object_selectable(o), label))
            })
            .collect()
    }

    /// Test driver only. A locally finished animation is not a server mode change.
    pub fn script_object_mode(&self, key: ObjectKey, record: u16) -> ScriptObjectMode {
        if self.script_key(UNIT_WARP, key.guid) == Some(key) {
            return ScriptObjectMode::Warp;
        }
        match self.objects.get(&key.guid) {
            Some(o) if o.key == key && o.record == record => ScriptObjectMode::Known(o.confirmed_mode),
            _ => ScriptObjectMode::Unknown,
        }
    }

    /// Test driver: the pick key of a live warp (unit type 5) or object (unit type 2).
    pub fn script_key(&self, unit_type: u8, id: u32) -> Option<ObjectKey> {
        match unit_type {
            UNIT_WARP => self.warps.get(&id).map(|w| w.key),
            UNIT_OBJECT => self.objects.get(&id).map(|o| o.key),
            _ => None,
        }
    }

    /// A press on `key`: (unit type, id) for client 0x13 while `key` is a live offered warp or object.
    pub fn press(&self, key: ObjectKey) -> Option<(u8, u32)> {
        if let Some(w) = self.warps.get(&key.guid).filter(|w| w.key == key && self.warp_offered(w)) {
            return Some((UNIT_WARP, w.key.guid));
        }
        let o = self.objects.get(&key.guid).filter(|o| o.key == key)?;
        self.object_selectable(o).then_some((UNIT_OBJECT, o.key.guid))
    }

    /// Arcane Sanctuary Teleport Pads (`192/304/305/306`, `OperateFn == 27`) warp the player
    /// via S2C `0x15 ReassignPlayer` without sending a `0x0E` mode change; queue `object_teleportpad` when `0x13` is sent.
    pub fn on_press_sent(&mut self, key: ObjectKey) {
        if let Some(o) = self.objects.get(&key.guid).filter(|o| o.key == key && matches!(o.record, 192 | 304 | 305 | 306)) {
            self.sounds.push(PortalSound { sound: "object_teleportpad", emitter: o.subtile, player: None });
        }
    }
}

fn view_of(pointer: &PointerSnapshot, size: [f32; 2], focus: Option<[f32; 2]>) -> Option<GameplayView> {
    let mut view = pointer.view(size, ViewPan::Closed)?;
    if let Some(f) = focus {
        view.focus = f;
    }
    Some(view)
}

fn within_label_distance(pointer: &PointerSnapshot, r: &Region) -> bool {
    !r.warp
        || pointer.player.is_some_and(|p| {
            let (dx, dy) = (r.subtile[0] - f32::from(p.x), r.subtile[1] - f32::from(p.y));
            (dx * dx + dy * dy).sqrt() <= WARP_LABEL_DISTANCE
        })
}

/// The click areas of this frame's regions as drawn boxes (output pixels): a
/// region's classic area replaces the host's drawn bounds; a region without one keeps them.
pub fn extend_drawn(f: &PortalFrame, pointer: &PointerSnapshot, view: &GameplayView, drawn: &mut ObjectDrawnBounds) {
    let s = view.scale();
    for r in &f.regions {
        let Some(a) = r.area else { continue };
        if r.warp && !within_label_distance(pointer, r) {
            continue;
        }
        let Some(p) = view.project(r.subtile, 0.0) else { continue };
        drawn.insert(r.key, DrawnObject::Screen(Rect::new(p[0] + a[0] * s, p[1] + a[1] * s, a[2] * s, a[3] * s)));
    }
}

/// The label of the hovered `key`: its text and anchor (output pixels; the label's bottom centre).
pub fn label_in(f: &PortalFrame, pointer: &PointerSnapshot, view: &GameplayView, key: ObjectKey) -> Option<(String, [f32; 2])> {
    let r = f.regions.iter().find(|r| r.key == key || (r.any_generation && r.key.guid == key.guid))?;
    if !within_label_distance(pointer, r) {
        return None;
    }
    let (offset, text) = r.label.clone()?;
    let p = view.project(r.subtile, 0.0)?;
    let s = view.scale();
    Some((text, [p[0] + offset[0] * s, p[1] + offset[1] * s]))
}

/// Clears the active warp doorway highlight and room-tile hover light when no warp is hovered.
pub fn clear_warp_hover() {
    #[cfg(feature = "world")]
    {
        d2r_render::world_host::roof_fade::clear_warp_hover();
        d2r_render::world_host::warp_light::clear_hover();
    }
}

/// [`label_in`] over the published frame with the window's camera (as `frame_picks_at`).
pub fn hover_label(pointer: Option<&PointerSnapshot>, size: [f32; 2], focus: Option<[f32; 2]>, key: ObjectKey) -> Option<(String, [f32; 2])> {
    hover_label_from(&Default::default(), pointer, size, focus, key)
}
pub fn hover_label_from(input: &crate::world_pointer::ObjectInput, pointer: Option<&PointerSnapshot>, size: [f32; 2], focus: Option<[f32; 2]>, key: ObjectKey) -> Option<(String, [f32; 2])> {
    hover_label_with_hero(input, pointer, size, focus, None, false, key)
}
/// [`hover_label_from`] with the unshifted predicted hero subtile (`hero_subtile`, matching `unit_at` in the world
/// host) and `live` per-frame hover reporting (using fixed act HD warp coordinates and immediate clear on leave).
pub fn hover_label_with_hero(
    input: &crate::world_pointer::ObjectInput,
    pointer: Option<&PointerSnapshot>,
    size: [f32; 2],
    focus: Option<[f32; 2]>,
    hero_subtile: Option<[f32; 2]>,
    live: bool,
    key: ObjectKey,
) -> Option<(String, [f32; 2])> {
    if !enabled() {
        if live {
            clear_warp_hover();
        }
        return None;
    }
    let Some(pointer) = pointer else {
        if live {
            clear_warp_hover();
        }
        return None;
    };
    let f = input.frame();
    note_lit_hover(&f, key);
    // the hovered object for the host's hover highlight (D2R_DOOR_HIGHLIGHT=1, default OFF).
    #[cfg(feature = "world")]
    if let Some(k) = key.supplier_key() {
        if live {
            clear_warp_hover();
        }
        use d2r_render::object_pick::actors::door_anim;
        if let Some(source) = &input.0 { source.hover(k, door_anim::now()); }
        else { door_anim::hover(k); }
    } else if let Some(r) = f.regions.iter().find(|r| r.key == key && r.warp)
        && let Some(p) = pointer.player
    {
        // Compute player-relative HD offset from the unshifted predicted hero subtile (matching `unit_at`
        // in the world host) and also pass the warp's fixed act HD position when reporting live hover.
        use d2r_render::object_pick::actors::door_anim;
        let hero = hero_subtile.unwrap_or([f32::from(p.x), f32::from(p.y)]);
        let rel_hd = [(r.subtile[0] - hero[0]) * 2.0, (r.subtile[1] - hero[1]) * 2.0];
        let act_hd = [r.subtile[0] * 2.0, r.subtile[1] * 2.0];
        let now = door_anim::now();
        // The hovered `LitVersion == 1` warp doorway highlight (`D2R_WARP_HIGHLIGHT=0` off).
        if r.lit.is_some() {
            if live {
                d2r_render::world_host::roof_fade::hover_warp_live(rel_hd, Some(act_hd), now);
            } else {
                d2r_render::world_host::roof_fade::hover_warp_rel(rel_hd, now);
            }
        } else if live {
            d2r_render::world_host::roof_fade::clear_warp_hover();
        }
        // Every hovered warp drives its HD room-tile light.
        if let Some(name) = &r.roomtile {
            if live {
                d2r_render::world_host::warp_light::hover_live(rel_hd, Some(act_hd), name, now);
            } else {
                d2r_render::world_host::warp_light::hover(rel_hd, name, now);
            }
        } else if live {
            d2r_render::world_host::warp_light::clear_hover();
        }
    } else if live {
        clear_warp_hover();
    }
    #[cfg(not(feature = "world"))]
    let _ = (input, hero_subtile, live);
    label_in(&f, pointer, &view_of(pointer, size, focus)?, key)
}

static LIT_HOVER: Mutex<Option<ObjectKey>> = Mutex::new(None);

/// the hovered `LitVersion` warp, if `key` is one (its key and highlighted-tile offset).
pub fn lit_hover(f: &PortalFrame, key: ObjectKey) -> Option<(ObjectKey, i32)> {
    f.regions.iter().find(|r| r.key == key && r.warp).and_then(|r| r.lit.map(|t| (r.key, t)))
}

/// log a change of the hovered `LitVersion` warp (the source swap; its HD form is UNRESOLVED).
fn note_lit_hover(f: &PortalFrame, key: ObjectKey) {
    let now = lit_hover(f, key);
    let Ok(mut last) = LIT_HOVER.lock() else { return };
    if now.map(|n| n.0) != *last {
        if let Some((k, tiles)) = now {
            eprintln!("portal: warp {} hovered: LitVersion 1, highlighted tiles at +{tiles} (HD form UNRESOLVED; nothing drawn)", k.guid);
        }
        *last = now.map(|n| n.0);
    }
}

/// [`extend_drawn`] over the published frame.
pub fn extend_drawn_published(pointer: &PointerSnapshot, view: &GameplayView, drawn: &mut ObjectDrawnBounds) {
    if enabled() {
        extend_drawn(&frame(), pointer, view, drawn);
    }
}

#[cfg(feature = "world")]
#[test]
fn chronicle_footsteps_sync_is_scoped_to_the_bound_game() {
    let mut picker = PortalBinding::default();
    let first = std::sync::Arc::new(d2r_render::world_host::object_state::Inputs::default());
    picker.object_input.0 = Some(first.clone());
    picker.sync_chronicle_footsteps([11, 12].into_iter());
    assert_eq!(*first.chronicle_footsteps(), [11, 12].into());
    picker.object_input.0 = Some(Default::default());
    let second = picker.object_input.0.as_ref().unwrap();
    assert!(second.chronicle_footsteps().is_empty());
    picker.sync_chronicle_footsteps([12].into_iter());
    picker.sync_chronicle_footsteps(std::iter::empty());
    assert!(second.chronicle_footsteps().is_empty());
    assert_eq!(*first.chronicle_footsteps(), [11, 12].into());
}

#[cfg(test)]
#[path = "portal_pick_tests.rs"]
mod tests;

#[cfg(test)]
mod namespaced_tests {
    use std::collections::HashMap;

    use d2r_assets::item_catalog::CatalogFiles;

    use super::{LevelRow, Tables};

    struct MemFiles {
        files: HashMap<&'static str, &'static str>,
        namespaced: Vec<String>,
    }

    impl CatalogFiles for MemFiles {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.files.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: missing"))
        }
        fn contains(&self, rel: &str) -> bool {
            self.files.contains_key(rel)
        }
        fn namespaced_strings(&self) -> Vec<String> {
            self.namespaced.clone()
        }
    }

    #[test]
    fn namespaced_strings_override_portal_and_level_titles() {
        let ns_path = "data/local/lng/strings/samplepack/levels.json";
        let files = MemFiles {
            files: HashMap::from([(
                ns_path,
                r#"[{"Key":"d2r:LvlBase","enUS":"Overridden Base"},{"Key":"CustomWarp","enUS":"To Hidden Sanctum"}]"#,
            )]),
            namespaced: vec![ns_path.to_owned()],
        };
        let mut tables = Tables::default();
        tables.levels.insert(
            2,
            LevelRow {
                name: "LvlBase".to_owned(),
                warp_name: "samplepack:CustomWarp".to_owned(),
                ..LevelRow::default()
            },
        );
        tables.add_strings(br#"[{"Key":"LvlBase","enUS":"Base Level"}]"#, "enUS").unwrap();
        tables.load_namespaced_strings(&files, "enUS");
        assert_eq!(tables.level_name(2, None).as_deref(), Some("Overridden Base"));
        assert_eq!(tables.warp_label_for_dest(2, None).as_deref(), Some("To Hidden Sanctum"));
    }

    #[test]
    fn region_exposes_dest_level_for_warps_and_portals() {
        use super::{LiveObject, LiveWarp, ObjectDef, ObjectKey, ObjectKind, PortalBinding, PortalInfo, WarpRow};
        use std::sync::Arc;

        let mut tables = Tables::default();
        tables.warps.insert(0, WarpRow { id: 0, select: [-10, -10, 20, 20], lit_tiles: None, no_interact: false });
        tables.objects.insert(
            59,
            ObjectDef {
                record: 59,
                kind: ObjectKind::Portal,
                path: None,
                name_key: "Portal".into(),
                name_offset: 0,
                selectable: [false, false, true, false, false, false, false, false],
                collision_box: None,
                operate_ms: None,
                open_warp: false,
                mode_audio: Default::default(),
                automap: 0,
            },
        );
        tables.objects.insert(
            1,
            ObjectDef {
                record: 1,
                kind: ObjectKind::Well,
                path: None,
                name_key: "Well".into(),
                name_offset: 0,
                selectable: [true, false, false, false, false, false, false, false],
                collision_box: None,
                operate_ms: None,
                open_warp: false,
                mode_audio: Default::default(),
                automap: 0,
            },
        );
        let mut binding = PortalBinding::default();
        binding.tables = Some(Arc::new(tables));
        binding.warps.insert(
            10,
            LiveWarp {
                key: ObjectKey { guid: 10, generation: 1 },
                class: 0,
                subtile: [100.0, 200.0],
                room: None,
                plan_level: Some(2),
                pending_level: None,
                dir: None,
                dest: Some(8),
            },
        );
        binding.objects.insert(
            20,
            LiveObject {
                key: ObjectKey { guid: 20, generation: 1 },
                record: 59,
                subtile: [110.0, 210.0],
                mode: 2,
                confirmed_mode: 2,
                interact_type: 0,
                opens_at: None,
                level: Some(2),
            },
        );
        binding.portals.insert(20, PortalInfo { area: Some(1), owner: None });
        binding.objects.insert(
            30,
            LiveObject {
                key: ObjectKey { guid: 30, generation: 1 },
                record: 1,
                subtile: [120.0, 220.0],
                mode: 0,
                confirmed_mode: 0,
                interact_type: 0,
                opens_at: None,
                level: Some(2),
            },
        );

        let frame = binding.frame();
        let by_guid = |guid: u32| frame.regions.iter().find(|r| r.key.guid == guid).expect("region");
        assert_eq!((by_guid(10).warp, by_guid(10).dest_level), (true, Some(8)));
        assert_eq!((by_guid(20).warp, by_guid(20).dest_level), (false, Some(1)));
        assert_eq!((by_guid(30).warp, by_guid(30).dest_level), (false, None));
    }
}
