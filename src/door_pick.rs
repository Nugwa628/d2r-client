//! clientwire 0x3D: doors under the pointer (client 0x3D `WireCommand::DoorHover`).
//!
//! Legacy hover behavior, with D2R parity unverified:
//! - Send 0x3D with the hovered object's id if objects.txt marks it as `IsDoor`, its mode is not 4
//!   and more than 500 ms have elapsed since this door's last send (initially tick zero).
//! - Server answer to 0x3D: an unknown object is ignored; a door of the player's act within distance 10 updates the
//!   door mode from its collision; a farther door or a door of another act is refused and the command ignored.
//! - MEASURED: the installed objects.txt has 25 `IsDoor` records (13..16, 23..25, 27, 47, 62..64, 75, 91, 92, 98, 99,
//!   229, 230, 290..295), all with an HD definition under the `doors` asset.
//!
//! Port:
//! - [`DoorBinding`] tracks the server's door objects (0x51 of an `IsDoor` record) like the stash binding tracks the
//!   town waypoints (`stash_pick`): one [`ObjectKey`] per assignment, removed by 0x0A, an act load or the unload.
//!   Its keys use generations from [`GENERATION_BASE`] on, so they never equal a stash or waypoint key.
//! - The world pointer (`world_pointer::PointerProducer`, `clientwire HOOK` lines) gives its host commands to the
//!   world host (the host draws the door, or binds it to a placed preset) and offers the selectable doors to the pick.
//! - The window (`presentation/window.rs` HOOK) relays the hovered object key ([`DoorHoverRelay`]); play
//!   (`play.rs` HOOK) asks [`DoorBinding::hover`], which applies the classic 500 ms per door, and sends 0x3D.
//! - A press on a door (the window's object press, `Action::OperateStash`) operates it: client 0x13 with unit type 2
//!   ([`DoorBinding::press`], play.rs HOOK), as the classic left click on any object; the server opens or closes it.
//! - A door hovered in mode 4 is offered to the pick by `Selectable4` but sends nothing.
//! - Off switch: `D2R_WIRE_DOOR_HOVER=0` (no door is tracked, offered or sent).
//! - clientwire 0x44: the same binding tracks the operated objects of [`OPERATED_FNS`] (the Horadric Orifice,
//!   `OperateFn` 25; MEASURED: installed record 152 `SevenTombsReceptacle`, Selectable0..2). A press sends 0x13 like a
//!   door. The server answers with 0x58 action 0 (`wire::item_slot`). Hover sends nothing.
//!
//! One owner: clientportal `door_state` (`PortalBinding::doors`) applies a door's 0x0E with
//! the client tick, collision, labels and sounds. With it on, its world_pointer line calls
//! [`DoorBinding::defer_doors`]: this binding then applies no door 0x0E, feeds no door mode to the object host
//! (not at the 0x51 either: portal_pick feeds it from the Spawn command) and reads the door's shown mode and
//! targetable flag through [`DoorBinding::pickables_with`] / [`DoorBinding::press_with`] /
//! [`DoorBinding::hover_with`]. Spawn, pick and press of the doors stay here; the containers, wells and the orifice
//! follow their 0x0E here. Without the call (door_state off or absent) the door rule below applies here.
//!
//! 0x0E and containers:
//! - A mode update is 12 bytes: `0E, unit type 2, GUID u32, message 3, targetable u8, mode u32`.
//!   Treat any nonzero targetable byte as true. Message 0x15 signals shrine or well activation.
//!   - `IsDoor`: apply the targetable byte and mode. Closing from Opened plays mode 3
//!     first and opening from Neutral plays mode 1 first, untargetable, unless that mode has one frame
//!     ([`DoorDefinition::transition`]). How long the transition plays is a HYPOTHESIS ([`DoorDefinition::play_time`]);
//!     MEASURED: the installed doors 13 and 14 have one frame in every mode, so they switch at once.
//!   - Others: the mode applies, targetable = `Selectable<mode>` (this binding's [`DoorBinding::pickables`]).
//!   - Both reload the mode's COF and sounds. HOST GAP: the server object host draws one static model per object
//!     (`ObjectCommand` carries no mode), so an opened chest or door looks the same until the host follows the mode;
//!     the drawn mode goes to `object_fx::set_mode` (the HD effects) as `portal_pick` does.
//! - Containers: objects.txt `SubClass` 8 (caskets, chests, urns, barrels, corpses, racks) and 32 (wells), not
//!   `IsDoor` and without a shrine, portal or waypoint bit. A press sends 0x13 type 2. The server runs
//!   the record's `OperateFn` (1 casket, 3 urn, 4 chest, 5 barrel, 14 corpse), drops any contents
//!   (S2C 0x9C) and sends 0x0E with the opened mode.
//!   Before round 24 no client binding offered these objects, so they could not be opened.
//!   Off switch: `D2R_WIRE_CONTAINERS=0`.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use d2r_ui::monster_target::iso_depth;
use d2_gs::d2gs::WorldEvent;
use d2_gs::skill_casts::CastPacket;
use d2_gs::world_objects::UNIT_OBJECT;

use crate::presentation::Action;
use crate::stash_pick::{hd_object_keys, ObjectCommand, ObjectKey, ObjectRow, PickableObject, WorldPick, HD_OBJECTS, HD_OBJECTS_DIR, OBJECTS_TXT};
use crate::wire::commands::WireCommand;

/// A door can send another hover only after this interval has elapsed.
pub const RESEND_MS: u64 = 500;
/// Door mode 4 suppresses hover messages.
pub const SILENT_MODE: u8 = 4;
/// The first generation of a door key (below the 2^30 of `ObjectKey::supplier_key`; the stash binding counts from 1).
pub const GENERATION_BASE: u32 = 1 << 29;
/// How often the window repeats an unchanged hover to play (HOST POLICY; play keeps the 500 ms per door).
pub const RELAY_MS: u64 = 100;
/// The objects.txt `OperateFn` values tracked for a press besides the doors (25: the Horadric Orifice).
// Function 61 operates timed doors. A press in Neutral clears collision and plays mode 1.
// Records 449 (Harrogath gate, HD) and 508 (no HD definition) lack `IsDoor` and send no hover.
pub const OPERATED_FNS: [i32; 2] = [25, 61];
/// Major Acts I–V quest object `objects.txt` records (`SubClass == 0`) tracked alongside [`OPERATED_FNS`] for
/// HD VFX mode updates (`__a_ObjectState`), operate clicks (`C2S 0x13`), and authentic CASC `sounds.txt` operate &
/// mode-loop audio: Cairn Stones (17..=21), Hellforge (376), Chaos Sanctuary 5 Seals (392..=396), Compelling Orb
/// (404), Ancients Altar (546), and Frozen Anya (558). (Horadric Orifice 152 is already in [`OPERATED_FNS`].)
pub const QUEST_OBJECT_RECORDS: [u16; 14] = [17, 18, 19, 20, 21, 376, 392, 393, 394, 395, 396, 404, 546, 558];

pub fn enabled() -> bool {
    std::env::var("D2R_WIRE_DOOR_HOVER").map_or(true, |v| v != "0")
}

/// objects.txt `SubClass` bits this binding presses: 8 containers (caskets, chests, urns, barrels, corpses, racks),
/// 32 wells.
pub const PRESS_SUBCLASSES: i32 = 8 | 32;
/// `SubClass` bits other bindings own: 1 shrines and 4 portals (`portal_pick`), 64 waypoints (`stash_pick`).
pub const OTHER_BINDING_SUBCLASSES: i32 = 1 | 4 | 64;
/// Object mode update in S2C 0x0E.
pub const STATE_MESSAGE: u8 = 3;
/// Shrine or well activation in S2C 0x0E.
pub const SHRINE_STATE_MESSAGE: u8 = 0x15;

/// Accept both 0x0E message 3 and 0x15 on non-door wells/objects for full bidirectional
/// `Neutral <-> Operating <-> Opened <-> Refilled` transitions. Off: `D2R_SHRINE_WELL_REFILL=0`.
pub fn shrine_well_refill_on() -> bool {
    std::env::var("D2R_SHRINE_WELL_REFILL").map_or(true, |v| v.trim() != "0")
}

/// Off switch of the containers and wells: `D2R_WIRE_CONTAINERS=0` (doors and the orifice stay).
pub fn containers_enabled() -> bool {
    std::env::var("D2R_WIRE_CONTAINERS").map_or(true, |v| v != "0")
}

/// Additional `SubClass == 0 / 128` selectable breakables, containers, weapon racks,
/// armor stands, corpses, hollow logs, loose rocks, and secret doors (`OperateFn` values with zero
/// overlap against `portal_pick` and `stash_pick`). Off: `D2R_EXTRA_CONTAINERS=0`.
pub const EXTRA_CONTAINER_OP_FNS: [i32; 12] = [1, 3, 4, 5, 7, 14, 18, 19, 20, 30, 48, 51];

pub fn extra_containers_on() -> bool {
    containers_enabled() && std::env::var("D2R_EXTRA_CONTAINERS").map_or(true, |v| v.trim() != "0")
}

/// world: a tracked object's drawn mode for its HD effect's `__a_ObjectState` (d2r-render
/// `world_host::object_fx`, the call `portal_pick` makes for its objects).
fn feed_mode(input: &crate::world_pointer::ObjectInput, key: ObjectKey, mode: u8) {
    #[cfg(feature = "world")]
    if let Some(k) = key.supplier_key() {
        if let Some(source) = &input.0 { source.set_mode(k, mode); }
        else { d2r_render::world_host::object_fx::set_mode(k, mode); }
    }
    #[cfg(not(feature = "world"))]
    let _ = (input, key, mode);
}

/// One installed door record.
#[derive(Clone, Debug, PartialEq)]
pub struct DoorDefinition {
    pub row: ObjectRow,
    /// `data/hd/objects/<asset>/<key>.json`.
    pub path: String,
    /// `IsDoor`: hovering sends 0x3D. False for an [`OPERATED_FNS`] object or a container (press only).
    pub door: bool,
    ordinary_chest: bool,
    lockable_chest: bool,
    /// `objects.txt` `AutoMap` cel (`0` = none), for live automap landmark icons.
    pub automap: u16,
    /// objects.txt `FrameCnt0..7` (frames; the compiled table holds them times 256).
    pub frames: [u32; 8],
    /// objects.txt `FrameDelta0..7` (1/256 frame per 25 Hz tick).
    pub deltas: [u32; 8],
    /// Authentic sounds.txt operate sound for containers, wells & operated objects (resolved via Redirect to HD).
    pub operate_sound: Option<&'static str>,
    /// HD state-machine `audioId` per modeId 0..7 (e.g. `shrine_idle_hd` for wells, `object_special_chest_hd`).
    pub mode_audio: [Option<String>; 8],
}

/// Data-driven operate sound mapping for containers (`SubClass & 8`), wells (`SubClass & 32`), and
/// operated objects from `objects.txt` (`OperateFn`, `SubClass`, `Class`/`Name`, HD asset path) to installed
/// `sounds.txt` base rows (which redirect automatically to HD randomized groups).
pub fn container_operate_sound(operate_fn: i32, sub_class: i32, class: &str, name: &str, hd_path: &str) -> Option<&'static str> {
    if (sub_class & 32) != 0 || operate_fn == 22 {
        return Some("object_well");
    }
    // Major Acts I–V quest objects (non-looping CASC `sounds.txt` Redirect HD operate cues; looping idle hums
    // live in `DoorDefinition::mode_audio` so `sync_extra_loops` stops them cleanly on mode/act change).
    match operate_fn {
        9 => return Some("object_rockpile"),         // Cairn Stones 17..=21 touch click
        49 => return Some("quest_hellforge_place"),  // Hellforge 376 soulstone placement
        52 | 54 | 55 | 56 => return Some("object_diabloseal"), // Chaos Sanctuary 5 Seals 392..=396
        53 => return Some("compellingorb_death"),    // Compelling Orb 404 smash
        // The Ancients Altar (546) is silent. The statues play the awakening sound in mode 3.
        65 => return None,
        67 => return Some("quest_anyasteam"),        // Frozen Anya 558 (non-looping operate cue)
        _ => {}
    }
    if (sub_class & 8) == 0 {
        return None;
    }
    let hay = format!("{} {} {}", class.to_ascii_lowercase(), name.to_ascii_lowercase(), hd_path.to_ascii_lowercase());
    if hay.contains("special_chest") || hay.contains("specialchest") || hay.contains("sparkly") {
        Some("object_chest_special")
    } else if hay.contains("burialchest") || hay.contains("burial_chest") {
        Some("object_burialchest")
    } else if hay.contains("chest") {
        if hay.contains("large") || hay.contains("big") || hay.contains("chest3") || hay.contains("chest_l") || hay.contains("l1") || hay.contains("l2") {
            Some("object_chest_large")
        } else {
            Some("object_chest_small")
        }
    } else if hay.contains("casket") || hay.contains("coffin") || hay.contains("sarcophagus") || operate_fn == 1 {
        Some("object_casket")
    } else if hay.contains("urn") || hay.contains("jar") || hay.contains("jug") || hay.contains("pot") || hay.contains("vase") {
        Some("object_urn_break_1")
    } else if hay.contains("barrel") && hay.contains("explod") {
        Some("object_barrel_explode")
    } else if hay.contains("barrel") || hay.contains("crate") || hay.contains("box") || operate_fn == 5 {
        Some("object_wood_break_1")
    } else if hay.contains("basket") {
        if hay.contains("dungeon") { Some("object_dungeonbasket") } else { Some("object_basket_1") }
    } else if hay.contains("armorstand") || hay.contains("armor_stand") || hay.contains("armor stand") {
        Some("object_armorstand")
    } else if hay.contains("weaponrack") || hay.contains("weapon_rack") || hay.contains("weapon rack") {
        Some("object_weaponrack")
    } else if hay.contains("bookshelf") || hay.contains("bookcase") || operate_fn == 26 {
        Some("object_bookshelf")
    } else if hay.contains("cocoon") {
        Some("object_cocoon_1")
    } else if hay.contains("ratnest") || hay.contains("rat_nest") {
        Some("object_ratnest_1")
    } else if hay.contains("skullpile") || hay.contains("skull_pile") {
        Some("object_skullpile_1")
    } else if hay.contains("goopile") || hay.contains("goo_pile") {
        Some("object_goopile_1")
    } else if hay.contains("rockpile") || hay.contains("rock_pile") || hay.contains("loose_rock") || hay.contains("boulder") || hay.contains("stone") {
        Some("object_rockpile")
    } else if hay.contains("bed") {
        Some("object_bed")
    } else if hay.contains("corpse") || hay.contains("body") || hay.contains("skeleton") || hay.contains("rogue") || hay.contains("guard") || hay.contains("dead") {
        Some("object_corpse_loot")
    } else if hay.contains("stash") || hay.contains("log") || hay.contains("hollow") || hay.contains("pillar") {
        if hay.contains("hell") {
            Some("object_stash_hell_1")
        } else if hay.contains("mephisto") {
            Some("object_stash_mephisto_1")
        } else if hay.contains("jungle") {
            // `object_stash_jungle_1` redirects to Vol 0/0 `none.flac`; use audible `object_stash_jungle_2` (Vol 160/160).
            Some("object_stash_jungle_2")
        } else {
            Some("object_xhiddenstash")
        }
    } else if operate_fn == 3 {
        Some("object_urn_break_1")
    } else if operate_fn == 4 {
        Some("object_chest_small")
    } else {
        Some("object_corpse_loot")
    }
}

impl DoorDefinition {
    /// Transition for a 0x0E mode change. Closing (0) from Opened
    /// (2) plays mode 3 first when `FrameCnt3` is not one frame; opening (2) from Neutral (0) plays mode 1 first when
    /// `FrameCnt1` is not one frame. None: the new mode applies at once.
    pub fn transition(&self, from: u8, to: u8) -> Option<u8> {
        match (from, to) {
            (2, 0) if self.frames[3] != 1 => Some(3),
            (0, 2) if self.frames[1] != 1 => Some(1),
            _ => None,
        }
    }

    /// How long mode `mode` plays once: `FrameCnt * 256 / FrameDelta` ticks at 25 Hz (HYPOTHESIS: the object
    /// animation rate; a zero delta plays no time).
    pub fn play_time(&self, mode: u8) -> Duration {
        let m = usize::from(mode).min(7);
        if self.deltas[m] == 0 {
            return Duration::ZERO;
        }
        let ticks = (u64::from(self.frames[m]) * 256).div_ceil(u64::from(self.deltas[m]));
        Duration::from_millis(ticks * 40)
    }
}

/// The `IsDoor` records of an objects.txt text with an HD definition in the `objects.json` index text.
pub fn door_definitions(objects: &str, index: &str) -> Result<BTreeMap<u16, DoorDefinition>, String> {
    Ok(definitions(objects, index, "IsDoor", &["1"], true)?.into_iter().collect())
}

/// The containers and wells of an objects.txt text with an HD definition (press only; module note "0x0E and
/// containers"): `SubClass` has a [`PRESS_SUBCLASSES`] bit and none of [`OTHER_BINDING_SUBCLASSES`], not `IsDoor`.
pub fn container_definitions(objects: &str, index: &str) -> Result<BTreeMap<u16, DoorDefinition>, String> {
    let mut lines = objects.trim_start_matches('\u{feff}').lines();
    let header: Vec<&str> = lines.next().ok_or("objects.txt: empty")?.split('\t').collect();
    let col = |name: &str| header.iter().position(|h| h.trim() == name).ok_or_else(|| format!("objects.txt: no column {name}"));
    let (sub, door) = (col("SubClass")?, col("IsDoor")?);
    let mut wanted = Vec::new();
    let rows = lines.filter(|line| !line.trim().is_empty() && line.split('\t').next().map(str::trim) != Some("Expansion"));
    for (record, row) in rows.enumerate() {
        let cells: Vec<&str> = row.split('\t').collect();
        let int = |c: usize| cells.get(c).and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0);
        // SubClass & 8 containers and SubClass & 32 wells stay here; SubClass == 0 OperateFn == 22 operable wells
        // belong exclusively to `portal_pick` (ObjectKind::Well) so no record spawns twice.
        if (int(sub) & PRESS_SUBCLASSES) != 0 && int(sub) & OTHER_BINDING_SUBCLASSES == 0 && int(door) == 0 {
            wanted.push(record);
        }
    }
    let mut containers = definitions_where(objects, index, false, |r, _| wanted.contains(&r))?;
    for (_, definition) in &mut containers {
        definition.ordinary_chest = definition.path.starts_with("data/hd/objects/chests/");
    }
    Ok(containers.into_iter().collect())
}

/// Selectable `SubClass == 0 / 128` breakables, containers, weapon racks, armor stands,
/// corpses, hollow logs, loose rocks, trapdoors, and secret doors (`EXTRA_CONTAINER_OP_FNS`), with zero overlap
/// against `stash_pick`, `portal_pick`, or `IsDoor`.
pub fn extra_container_definitions(objects: &str, index: &str) -> Result<BTreeMap<u16, DoorDefinition>, String> {
    let mut lines = objects.trim_start_matches('\u{feff}').lines();
    let header: Vec<&str> = lines.next().ok_or("objects.txt: empty")?.split('\t').collect();
    let col = |name: &str| header.iter().position(|h| h.trim() == name).ok_or_else(|| format!("objects.txt: no column {name}"));
    let (sub, door, op, sel0) = (col("SubClass")?, col("IsDoor")?, col("OperateFn")?, col("Selectable0")?);
    let mut wanted = Vec::new();
    let rows = lines.filter(|line| !line.trim().is_empty() && line.split('\t').next().map(str::trim) != Some("Expansion"));
    for (record, row) in rows.enumerate() {
        let cells: Vec<&str> = row.split('\t').collect();
        let int = |c: usize| cells.get(c).and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0);
        let s = int(sub);
        let o = int(op);
        if record != 267
            && !crate::portal_pick::QUEST_VISUAL_RECORDS.contains(&(record as u16))
            && int(door) == 0
            && int(sel0) != 0
            && (s & (PRESS_SUBCLASSES | OTHER_BINDING_SUBCLASSES)) == 0
            && EXTRA_CONTAINER_OP_FNS.contains(&o)
        {
            wanted.push(record);
        }
    }
    let mut containers = definitions_where(objects, index, false, |r, _| wanted.contains(&r))?;
    for (_, definition) in &mut containers {
        definition.ordinary_chest = true;
    }
    Ok(containers.into_iter().collect())
}

/// The [`OPERATED_FNS`] records of an objects.txt text with an HD definition (press only).
pub fn operated_definitions(objects: &str, index: &str) -> Result<BTreeMap<u16, DoorDefinition>, String> {
    let wanted: Vec<String> = OPERATED_FNS.iter().map(i32::to_string).collect();
    let wanted: Vec<&str> = wanted.iter().map(String::as_str).collect();
    // An attackable record (`IsAttackable0`) is left out on purpose. MEASURED installed record 508
    // `pene` ("Pen breakable door", the prisoner pen of Act 5, OperateFn 61, Damage 100) is the only one in this
    // set; it is broken by an attack in the game, and whether a classic click operates it is UNRESOLVED.
    let header = objects.trim_start_matches('\u{feff}').lines().next().ok_or("objects.txt: empty")?;
    let col = |name: &str| header.split('\t').position(|h| h.trim() == name);
    let (operate, attackable) = (col("OperateFn").ok_or("objects.txt: no column OperateFn")?, col("IsAttackable0"));
    let cell = |row: &str, c: usize| row.split('\t').nth(c).map(str::trim).unwrap_or("").to_string();
    let keep = |_: usize, row: &str| wanted.contains(&cell(row, operate).as_str()) && attackable.is_none_or(|c| matches!(cell(row, c).as_str(), "" | "0"));
    Ok(definitions_where(objects, index, false, keep)?.into_iter().collect())
}

/// Major Acts I–V quest objects ([`QUEST_OBJECT_RECORDS`]) with their HD definitions and authentic CASC
/// mode-bound ambient loops (Cairn Stones `cairn_stone_1..5` while lit in mode 2, Hellforge
/// `object_fire_loop_torch_hd` in mode 0, Chaos Seals `object_diabloseal_active_hd` while opened in mode 2
/// per `diablo_seal_1..5_state_machine.json`, Compelling Orb `compellingorb_loop` while intact in mode 0).
pub fn quest_object_definitions(objects: &str, index: &str) -> Result<BTreeMap<u16, DoorDefinition>, String> {
    let mut defs: BTreeMap<u16, DoorDefinition> = definitions_where(objects, index, false, |r, _| {
        u16::try_from(r).is_ok_and(|rec| QUEST_OBJECT_RECORDS.contains(&rec))
    })?
    .into_iter()
    .collect();
    for (&rec, def) in &mut defs {
        match rec {
            17 => def.mode_audio[2] = Some("cairn_stone_1".to_owned()),
            18 => def.mode_audio[2] = Some("cairn_stone_2".to_owned()),
            19 => def.mode_audio[2] = Some("cairn_stone_3".to_owned()),
            20 => def.mode_audio[2] = Some("cairn_stone_4".to_owned()),
            21 => def.mode_audio[2] = Some("cairn_stone_5".to_owned()),
            376 => def.mode_audio[0] = Some("object_fire_loop_torch_hd".to_owned()),
            392..=396 => def.mode_audio[2] = Some("object_diabloseal_active_hd".to_owned()),
            404 => def.mode_audio[0] = Some("compellingorb_loop".to_owned()),
            _ => {}
        }
    }
    Ok(defs)
}

fn definitions(objects: &str, index: &str, column: &str, values: &[&str], door: bool) -> Result<Vec<(u16, DoorDefinition)>, String> {
    let header = objects.trim_start_matches('\u{feff}').lines().next().ok_or("objects.txt: empty")?;
    let col = header.split('\t').position(|h| h.trim() == column).ok_or_else(|| format!("objects.txt: no column {column}"))?;
    definitions_where(objects, index, door, |_, row| row.split('\t').nth(col).map(str::trim).is_some_and(|v| values.contains(&v)))
}

/// The records (data rows without the `Expansion` separator) that `wanted(record, row)` keeps and that have an HD
/// definition. `FrameCnt0..7` / `FrameDelta0..7` default to 1 / 256 when the text has no such column.
fn definitions_where(objects: &str, index: &str, door: bool, wanted: impl Fn(usize, &str) -> bool) -> Result<Vec<(u16, DoorDefinition)>, String> {
    let mut lines = objects.trim_start_matches('\u{feff}').lines();
    let header: Vec<&str> = lines.next().ok_or("objects.txt: empty")?.split('\t').collect();
    let col = |name: String| header.iter().position(|h| h.trim() == name);
    let frame_cols: Vec<_> = (0..8).map(|m| (col(format!("FrameCnt{m}")), col(format!("FrameDelta{m}")))).collect();
    let operate_col = col("OperateFn".to_owned());
    let sub_col = col("SubClass".to_owned());
    let class_col = col("Class".to_owned());
    let name_col = col("Name".to_owned());
    let lockable_col = col("Lockable".to_owned());
    let automap_col = col("AutoMap".to_owned());
    let keys = hd_object_keys(index);
    let rows = lines.filter(|line| !line.trim().is_empty() && line.split('\t').next().map(str::trim) != Some("Expansion"));
    let mut out = Vec::new();
    for (record, row) in rows.enumerate() {
        if !wanted(record, row) {
            continue;
        }
        let Some((key, asset)) = keys.get(record).filter(|(k, a)| !k.is_empty() && !a.is_empty() && a != "dummy") else { continue };
        let Ok(record) = u16::try_from(record) else { continue };
        let cells: Vec<&str> = row.split('\t').collect();
        let int = |c: Option<usize>, default: u32| c.and_then(|c| cells.get(c)).and_then(|v| v.trim().parse().ok()).unwrap_or(default);
        let sint = |c: Option<usize>| c.and_then(|c| cells.get(c)).and_then(|v| v.trim().parse::<i32>().ok()).unwrap_or(0);
        let text = |c: Option<usize>| c.and_then(|c| cells.get(c)).copied().map(str::trim).unwrap_or("");
        let mut frames = [1; 8];
        let mut deltas = [256; 8];
        for (m, (cnt, delta)) in frame_cols.iter().enumerate() {
            frames[m] = int(*cnt, 1);
            deltas[m] = int(*delta, 256);
        }
        let path = format!("{HD_OBJECTS_DIR}/{asset}/{key}.json");
        let operate_sound = if door {
            None
        } else {
            container_operate_sound(sint(operate_col), sint(sub_col), text(class_col), text(name_col), &path)
        };
        // Lockable also appears on non-chests such as baskets and coffins.
        let lockable_chest = !door && asset == "chests" && int(lockable_col, 0) == 1;
        let automap = u16::try_from(int(automap_col, 0)).unwrap_or(0);
        let row = ObjectRow::parse(objects, record)?;
        out.push((record, DoorDefinition { row, path, door, ordinary_chest: false, lockable_chest, automap, frames, deltas, operate_sound, mode_audio: Default::default() }));
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct LiveDoor {
    key: ObjectKey,
    record: u16,
    subtile: [f32; 2],
    /// Only a single-level room set confirms the level of a 0x51 assignment.
    assigned_level: Option<u16>,
    /// The server mode: its 0x51, then each 0x0E (module note).
    mode: u8,
    /// Only a new assignment supplies lock state. Mode updates retain it.
    locked_chest: bool,
    /// Time of the last 0x3D for this door.
    sent_ms: Option<u64>,
    /// Last targetable byte from 0x0E. Before the first update, use `Selectable<mode>`.
    targetable: Option<bool>,
    /// A door's transition mode (1 or 3) and when it ends; untargetable meanwhile.
    transition: Option<(u8, Instant)>,
    /// Non-door Operating (mode 1) with non-cycling `operate_ms` and `Mode2`: when the client moves it to Opened (2).
    opens_at: Option<Instant>,
}

impl LiveDoor {
    fn new(key: ObjectKey, record: u16, subtile: [f32; 2], mode: u8, locked_chest: bool, assigned_level: Option<u16>, opens_at: Option<Instant>) -> Self {
        Self { key, record, subtile, assigned_level, mode, locked_chest, sent_ms: None, targetable: None, transition: None, opens_at }
    }

    /// The mode drawn at `now`: the transition mode while it plays, else the server mode.
    fn drawn_mode(&self, now: Instant) -> u8 {
        self.transition.filter(|&(_, end)| now < end).map_or(self.mode, |(m, _)| m)
    }
}

#[derive(Clone, Debug, Default)]
pub struct DoorBinding {
    pub(crate) object_input: crate::world_pointer::ObjectInput,
    definitions: BTreeMap<u16, DoorDefinition>,
    doors: BTreeMap<u32, LiveDoor>,
    generation: u32,
    commands: Vec<ObjectCommand>,
    states: Vec<(u32, u8, u8)>,
    /// Queued 3D operate/mode sounds for containers, wells & non-`IsDoor` operated objects.
    sounds: Vec<(&'static str, [f32; 2])>,
    /// The doors' 0x0E belongs to `door_state`: no door state here (module note "One owner").
    defer_doors: bool,
}

/// A door's state from its owner (`door_state::Door`): (shown mode, targetable).
pub type DoorView = (u8, bool);

impl DoorBinding {
    pub fn new(definitions: BTreeMap<u16, DoorDefinition>) -> Self {
        Self { object_input: Default::default(), definitions, doors: BTreeMap::new(), generation: GENERATION_BASE, commands: Vec::new(), states: Vec::new(), sounds: Vec::new(), defer_doors: false }
    }

    /// world_pointer HOOK (clientportal, with `door_state::enabled()`): the doors' 0x0E is applied by
    /// `door_state` only; this binding then reads the door's shown mode and targetable flag through the `*_with`
    /// calls. Containers, wells and the orifice stay here.
    pub fn defer_doors(&mut self, on: bool) {
        self.defer_doors = on;
    }

    /// Whether this binding feeds the record's shown mode to the object host: a deferred door is fed by
    /// `portal_pick` and `door_state` at spawn and on each change.
    fn feeds_mode(&self, def: &DoorDefinition) -> bool {
        !(def.door && self.defer_doors)
    }

    /// The active installed catalog; empty (logged) when it cannot be read or with the off switch.
    pub fn from_active() -> Self {
        if !enabled() {
            return Self::default();
        }
        let Some(files) = d2r_assets::gamefiles::active() else { return Self::default() };
        let read = || {
            let objects = files.read(OBJECTS_TXT).map_err(|e| e.to_string())?;
            let index = files.read(HD_OBJECTS).map_err(|e| e.to_string())?;
            let (objects, index) = (String::from_utf8_lossy(&objects), String::from_utf8_lossy(&index));
            let mut d = door_definitions(&objects, &index)?;
            d.extend(operated_definitions(&objects, &index)?);
            // Note: `QUEST_OBJECT_RECORDS` are owned by `portal_pick::PortalBinding` (CairnStone + QuestObject)
            // With their mode loops attached in `PortalTables::load_state_audio` so they never double-spawn.
            if containers_enabled() {
                let mut cont = container_definitions(&objects, &index)?;
                let read_raw = |p: &str| files.read(p).map_err(|e| format!("{p}: {e}"));
                for def in cont.values_mut() {
                    if let Ok(audio) = crate::portal_pick::state_audio(&def.path, &read_raw) {
                        def.mode_audio = audio;
                    }
                }
                d.extend(cont);
            }
            if extra_containers_on() {
                for (rec, def) in extra_container_definitions(&objects, &index)? {
                    d.entry(rec).or_insert(def);
                }
            }
            Ok::<_, String>(d)
        };
        match read() {
            Ok(d) => Self::new(d),
            Err(e) => {
                eprintln!("clientwire: door catalog not loaded ({e}); no door hover");
                Self::default()
            }
        }
    }

    /// The live doors and operated objects (console `doors`): key, objects.txt record, the 0x51 mode, subtile, and
    /// whether hovering sends 0x3D (`IsDoor`).
    pub fn live(&self) -> Vec<(ObjectKey, u16, u8, [f32; 2], bool)> {
        self.doors.values().map(|d| (d.key, d.record, d.mode, d.subtile, self.definitions.get(&d.record).is_some_and(|def| def.door))).collect()
    }

    /// OperateFn 4 is a chest. The binding also contains quest interactions such as the orifice.
    pub(crate) fn is_chest(&self, key: ObjectKey) -> bool {
        self.doors.get(&key.guid).filter(|live| live.key == key)
            .and_then(|live| self.definitions.get(&live.record))
            .is_some_and(|def| def.row.operate_fn == 4)
    }

    /// The key of the live instance of server object `guid` (console `door hover|press <id>`).
    pub fn key_of(&self, guid: u32) -> Option<ObjectKey> {
        self.doors.get(&guid).map(|d| d.key)
    }

    /// Call after `ClientWorld::apply(event)` for every event (world_pointer HOOK).
    pub fn on_event(&mut self, event: &WorldEvent) {
        self.on_event_at(event, Instant::now());
    }

    /// [`Self::on_event`] at `now` (the start of a door transition).
    pub fn on_event_at(&mut self, event: &WorldEvent, now: Instant) {
        self.on_event_in_level(event, now, None);
    }

    pub(crate) fn on_event_in_level(&mut self, event: &WorldEvent, now: Instant, level: Option<u16>) {
        match event {
            WorldEvent::Cast(CastPacket::ObjectState { unit_type, unit_id, message, targetable, anim_mode }) if *unit_type == UNIT_OBJECT => {
                self.object_state(*unit_id, *message, *targetable, *anim_mode, now);
            }
            WorldEvent::UnloadComplete | WorldEvent::ActLoaded { .. } => {
                for d in std::mem::take(&mut self.doors).into_values() {
                    self.commands.push(ObjectCommand::Despawn { key: d.key });
                }
                self.sounds.clear();
            }
            WorldEvent::Object(assign) => {
                if let Some(d) = self.doors.remove(&assign.guid) {
                    self.commands.push(ObjectCommand::Despawn { key: d.key });
                }
                if let Some(def) = self.definitions.get(&assign.class) {
                    self.generation += 1;
                    if self.generation >= 1 << 30 {
                        self.generation = GENERATION_BASE;
                    }
                    let key = ObjectKey { guid: assign.guid, generation: self.generation };
                    let subtile = [f32::from(assign.position.x), f32::from(assign.position.y)];
                    let opens_at = (!def.door && assign.mode == 1)
                        .then(|| def.row.operate_ms.map(|ms| now + Duration::from_millis(u64::from(ms))))
                        .flatten();
                    let locked_chest = def.lockable_chest && assign.interact_type & 0x80 != 0;
                    self.doors.insert(assign.guid, LiveDoor::new(key, assign.class, subtile, assign.mode, locked_chest, level, opens_at));
                    if self.feeds_mode(def) {
                        feed_mode(&self.object_input, key, assign.mode);
                    }
                    self.commands.push(ObjectCommand::Spawn { key, subtile, mode: assign.mode, record: assign.class, definition: def.path.clone() });
                }
            }
            WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }) if unit.unit_type == UNIT_OBJECT => {
                if let Some(d) = self.doors.remove(&unit.id.0) {
                    self.commands.push(ObjectCommand::Despawn { key: d.key });
                }
            }
            _ => {}
        }
    }

    /// Apply S2C 0x0E message 3, or 0x15 for non-doors when refill handling is enabled.
    /// Ignore unknown objects, other messages and modes outside 0..=7.
    fn object_state(&mut self, guid: u32, message: u8, targetable: bool, mode: u32, now: Instant) {
        let Some(d) = self.doors.get_mut(&guid) else { return };
        let Some(def) = self.definitions.get(&d.record) else { return };
        let Ok(mode) = u8::try_from(mode) else { return };
        let msg_ok = message == STATE_MESSAGE || (!def.door && shrine_well_refill_on() && message == SHRINE_STATE_MESSAGE);
        if !msg_ok || mode >= 8 {
            return;
        }
        if def.door && self.defer_doors {
            return;
        }
        let prev_mode = d.mode;
        if def.door {
            let from = d.drawn_mode(now);
            d.transition = def.transition(from, mode).map(|t| (t, now + def.play_time(t)));
            d.targetable = Some(targetable);
        } else if let Some(sound) = def.operate_sound {
            let well_second_drink = def.row.operate_fn == 22 && prev_mode == 1 && mode == 2;
            if (prev_mode == 0 && matches!(mode, 1 | 2)) || well_second_drink {
                self.sounds.push((sound, d.subtile));
            }
        } else if prev_mode != mode
            && let Some(sound) = crate::door_state::mode_sound(d.record, mode)
                .or_else(|| (prev_mode == 0 && mode == 2).then(|| crate::door_state::mode_sound(d.record, 1)).flatten())
        {
            self.sounds.push((sound, d.subtile));
        }
        d.mode = mode;
        d.opens_at = (!def.door && mode == 1)
            .then(|| def.row.operate_ms.map(|ms| now + Duration::from_millis(u64::from(ms))))
            .flatten();
        let drawn = d.drawn_mode(now);
        feed_mode(&self.object_input, d.key, drawn);
        self.states.push((guid, mode, drawn));
    }

    /// Client-side Operating (mode 1) -> Opened (mode 2) transition at the end of a non-cycling container or
    /// operated-object animation (`ObjectRow::operate_ms`), matching classic `OBJMODE_OpenObject` which flips the
    /// server mode silently without sending a second `0x0E`. Wells (`CycleAnim1 = 1`) and `IsDoor` records have
    /// `operate_ms = None` and stay unaffected.
    pub fn advance_at(&mut self, now: Instant) -> bool {
        let mut changed = false;
        for d in self.doors.values_mut() {
            if d.mode == 1 && d.opens_at.is_some_and(|t| now >= t) {
                let Some(def) = self.definitions.get(&d.record) else { continue };
                if def.door {
                    d.opens_at = None;
                    continue;
                }
                d.mode = 2;
                d.opens_at = None;
                if def.operate_sound.is_none()
                    && crate::door_state::mode_sound(d.record, 1).is_none()
                    && let Some(sound) = crate::door_state::mode_sound(d.record, 2)
                {
                    self.sounds.push((sound, d.subtile));
                }
                feed_mode(&self.object_input, d.key, 2);
                self.states.push((d.key.guid, 2, 2));
                changed = true;
            }
        }
        changed
    }

    /// [`Self::advance_at`] at `Instant::now()`.
    pub fn advance(&mut self) -> bool {
        self.advance_at(Instant::now())
    }

    /// Queued 3D operate sounds for containers & wells since the last call, oldest first.
    pub fn take_sounds(&mut self) -> Vec<(&'static str, [f32; 2])> {
        std::mem::take(&mut self.sounds)
    }

    /// Active HD state-machine idle loops on tracked containers & wells (e.g. `shrine_idle_hd` on unused
    /// wells in mode 0, `object_special_chest_hd` on special chests), for `PortalBinding::sync_extra_loops`.
    pub fn active_loops(&self) -> Vec<(u32, String, [f32; 2])> {
        self.doors
            .iter()
            .filter_map(|(&guid, d)| {
                let def = self.definitions.get(&d.record)?;
                let sound = def.mode_audio.get(usize::from(d.mode))?.as_ref()?;
                Some((guid, sound.clone(), d.subtile))
            })
            .collect()
    }

    /// The 0x0E changes applied since the last call: (object id, server mode, drawn mode), oldest first (console).
    pub fn take_states(&mut self) -> Vec<(u32, u8, u8)> {
        std::mem::take(&mut self.states)
    }

    /// Whether `d` is offered to the pick at `now`: not during a door transition; a door after a 0x0E by the
    /// server's targetable byte; otherwise `Selectable<mode>`.
    fn offered(&self, d: &LiveDoor, now: Instant, view: &dyn Fn(u32) -> Option<DoorView>) -> bool {
        let Some(def) = self.definitions.get(&d.record) else { return false };
        if def.door && self.defer_doors {
            return view(d.key.guid).map_or_else(|| def.row.selectable_in(d.mode), |(_, targetable)| targetable);
        }
        if d.transition.is_some_and(|(_, end)| now < end) {
            return false;
        }
        match d.targetable {
            Some(t) if def.door => t,
            _ => def.row.selectable_in(d.mode),
        }
    }

    /// The host commands queued since the last call, oldest first.
    pub fn take_commands(&mut self) -> Vec<ObjectCommand> {
        std::mem::take(&mut self.commands)
    }

    /// The doors the pick may offer: each live door whose record is selectable in its mode, in GUID order.
    pub fn pickables(&self) -> impl Iterator<Item = PickableObject> + '_ {
        self.pickables_at(Instant::now())
    }

    /// [`Self::pickables`] at `now`.
    pub fn pickables_at(&self, now: Instant) -> impl Iterator<Item = PickableObject> + '_ {
        self.pickables_with(now, |_| None)
    }

    /// [`Self::pickables_at`] with the deferred doors' state from their owner (`view(guid)`).
    pub fn pickables_with<'a>(&'a self, now: Instant, view: impl Fn(u32) -> Option<DoorView> + 'a) -> impl Iterator<Item = PickableObject> + 'a {
        self.doors
            .values()
            .filter(move |d| self.offered(d, now, &view))
            .map(|d| PickableObject { key: d.key, subtile: d.subtile, depth: iso_depth(d.subtile) })
    }

    /// Record, shown mode and confirmed assignment level for neutral doorway selection.
    /// The host separately verifies the definition's hide flag and this frame's staging.
    pub(crate) fn hidden_door(
        &self,
        key: ObjectKey,
        doors: &crate::door_state::DoorStates,
    ) -> Option<(u16, u8, u16)> {
        let live = self.doors.get(&key.guid)?;
        if !self.defer_doors || live.key != key || !matches!(live.record, 15 | 16 | 23 | 24 | 64) {
            return None;
        }
        let def = self.definitions.get(&live.record)?;
        let shown = doors.door(key.guid)?;
        (def.door && def.row.operate_fn == 8 && def.row.record == live.record
            && shown.record == live.record && shown.at.map(f32::from) == live.subtile
            && matches!(shown.mode, 2 | 4 | 5) && shown.targetable && def.row.selectable_in(shown.mode))
            .then_some((live.record, shown.mode, live.assigned_level?))
    }

    /// The installed row and chest lock state of a current, selectable non-door object owned by this binding (chests, barrels, urns,
    /// caskets, baskets, racks, wells, secret doors, timed gates). With `D2R_EXTRA_CONTAINERS=0`, keeps the
    /// earlier chest / well / timed-gate subset.
    pub(crate) fn chest_label_row(&self, key: ObjectKey) -> Option<(&ObjectRow, bool)> {
        let live = self.doors.get(&key.guid).filter(|live| live.key == key)?;
        let definition = self.definitions.get(&live.record)?;
        let allowed = if extra_containers_on() {
            !definition.door
        } else {
            definition.ordinary_chest || definition.row.operate_fn == 22 || definition.row.operate_fn == 61
        };
        (allowed && definition.row.selectable_in(live.mode)).then_some((&definition.row, live.locked_chest))
    }

    /// Live automap object icons (`AutoMap > 0` in `objects.txt`: wells 130/132/137/138/322,
    /// trapdoor 74 -> cel 223, quest/sparkling chests 354..356 / 405..407 -> cel 318).
    pub fn automap_marks(&self) -> Vec<crate::automap_marks::Mark> {
        if !crate::automap_marks::live_objects_on() {
            return Vec::new();
        }
        let mut out = Vec::new();
        for d in self.doors.values() {
            let Some(def) = self.definitions.get(&d.record) else { continue };
            if def.door || def.automap == 0 {
                continue;
            }
            let is_well = def.row.operate_fn == 22 || def.automap == 309;
            if let Some((cel, replace_static)) = crate::automap_marks::object_automap_cel(
                d.record,
                def.automap,
                false,
                false,
                is_well,
                d.mode,
            ) {
                out.push(crate::automap_marks::Mark {
                    subtile: d.subtile,
                    walk: None,
                    kind: crate::automap_marks::Kind::ObjectCel { cel, replace_static },
                });
            }
        }
        out
    }

    /// A window press on `key` (`Action::OperateStash`, play.rs HOOK): the door id for client 0x13 (unit type 2) while
    /// `key` is a live door instance offered to the pick. Other bindings handle stash and waypoint keys.
    pub fn press(&self, key: ObjectKey) -> Option<u32> {
        self.press_with(key, |_| None)
    }

    /// [`Self::press`] with the deferred doors' state from their owner.
    pub fn press_with(&self, key: ObjectKey, view: impl Fn(u32) -> Option<DoorView>) -> Option<u32> {
        let d = self.doors.get(&key.guid).filter(|d| d.key == key)?;
        self.offered(d, Instant::now(), &view).then_some(key.guid)
    }

    /// Return the door id and record the 0x3D send for a live hovered door outside mode 4
    /// when more than 500 ms have elapsed since the previous send. Otherwise return None.
    pub fn hover(&mut self, key: ObjectKey, now_ms: u64) -> Option<u32> {
        self.hover_with(key, now_ms, |_| None)
    }

    /// [`Self::hover`] with the deferred doors' state from their owner: the shown mode decides mode 4.
    pub fn hover_with(&mut self, key: ObjectKey, now_ms: u64, view: impl Fn(u32) -> Option<DoorView>) -> Option<u32> {
        if !self.doors.get(&key.guid).and_then(|d| self.definitions.get(&d.record)).is_some_and(|def| def.door) {
            return None;
        }
        let shown = if self.defer_doors { view(key.guid).map(|(mode, _)| mode) } else { None };
        let d = self.doors.get_mut(&key.guid).filter(|d| d.key == key && shown.unwrap_or(d.mode) != SILENT_MODE)?;
        if d.sent_ms.is_some_and(|t| now_ms.saturating_sub(t) <= RESEND_MS) {
            return None;
        }
        d.sent_ms = Some(now_ms);
        Some(key.guid)
    }
}

/// The window side: the hovered object's key goes to play while it stays hovered (play keeps the classic 500 ms).
#[derive(Debug, Default)]
pub struct DoorHoverRelay {
    last: Option<(ObjectKey, Instant)>,
    requests: Vec<Action>,
}

impl DoorHoverRelay {
    /// The frame's hover (`world_pointer::hover`); only objects are relayed, on a change and every [`RELAY_MS`].
    pub fn observe(&mut self, hovered: Option<WorldPick>, now: Instant) {
        let Some(WorldPick::Object(key)) = hovered else {
            self.last = None;
            return;
        };
        if self.last.is_some_and(|(k, t)| k == key && now.duration_since(t) < Duration::from_millis(RELAY_MS)) {
            return;
        }
        self.last = Some((key, now));
        self.requests.push(Action::Wire(WireCommand::HoverObject { key }));
    }

    pub fn take_requests(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.requests)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
    use d2_gs::world_objects::ObjectAssign;

    fn objects_txt() -> String {
        // Records 0..=3; record 2 a door (Selectable 1,0,1,0,1,...), an `Expansion` separator before record 3, a door.
        let mut t = String::from("Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor");
        for (i, door) in [(0, false), (1, false), (2, true)] {
            let sel = if door { "1\t0\t1\t0\t1\t1\t1\t1" } else { "0\t0\t0\t0\t0\t0\t0\t0" };
            t.push_str(&format!("\r\nObj{i}\tobj\t{i}\tzz\t{sel}\t1\t1\t0\t0\t{}", u8::from(door)));
        }
        t.push_str("\r\nExpansion");
        t.push_str("\r\nObj3\tobj\t3\tzz\t1\t1\t1\t1\t1\t1\t1\t1\t1\t1\t0\t0\t1");
        t
    }

    fn index() -> String {
        "{\n  \"a\": { \"asset_path\": \"x\" },\n  \"b\": { \"asset_path\": \"dummy\" },\n  \"door_gate_left\": { \"asset_path\": \"doors\" },\n  \"door_c\": { \"asset_path\": \"doors\" }\n}".into()
    }

    fn assign(guid: u32, class: u16, mode: u8) -> WorldEvent {
        let mut p = vec![0x51, 2];
        p.extend_from_slice(&guid.to_le_bytes());
        for v in [class, 30, 40] {
            p.extend_from_slice(&v.to_le_bytes());
        }
        p.extend_from_slice(&[mode, 0]);
        WorldEvent::Object(ObjectAssign::parse(&p).unwrap())
    }

    #[test]
    fn wire_door_catalog_reads_is_door_and_the_hd_index() {
        let d = door_definitions(&objects_txt(), &index()).unwrap();
        assert_eq!(d.keys().copied().collect::<Vec<_>>(), [2, 3]);
        assert_eq!(d[&2].path, "data/hd/objects/doors/door_gate_left.json");
        assert!(d[&2].row.selectable_in(0) && !d[&2].row.selectable_in(1) && d[&2].row.selectable_in(2));
        assert!(door_definitions("Class\tName\n", "").is_err(), "no IsDoor column");
    }

    #[test]
    fn wire_door_hover_follows_the_classic_select() {
        let mut b = DoorBinding::new(door_definitions(&objects_txt(), &index()).unwrap());
        b.on_event(&assign(7, 1, 0)); // not a door
        b.on_event(&assign(9, 2, 0));
        let spawned = b.take_commands();
        assert_eq!(spawned.len(), 1);
        let ObjectCommand::Spawn { key, record: 2, ref definition, .. } = spawned[0] else { panic!("{spawned:?}") };
        assert!(key.generation > GENERATION_BASE && key.supplier_key().is_some() && definition.ends_with("door_gate_left.json"));
        assert_eq!(b.pickables().map(|p| p.key).collect::<Vec<_>>(), [key]);
        assert_eq!(b.press(key), Some(9));
        assert_eq!(b.press(ObjectKey { guid: 9, generation: 1 }), None, "a stash or waypoint generation is not a door");
        // The first hover sends; again within 500 ms nothing; after it again.
        assert_eq!(b.hover(key, 10_000), Some(9));
        assert_eq!(b.hover(key, 10_500), None);
        assert_eq!(b.hover(key, 10_501), Some(9));
        // A stale key (a later assignment of the same id) sends nothing; the new instance starts its own tick.
        b.on_event(&assign(9, 2, 1));
        let renewed = b.take_commands();
        assert!(matches!(renewed[0], ObjectCommand::Despawn { key: k } if k == key));
        let ObjectCommand::Spawn { key: key2, .. } = renewed[1] else { panic!() };
        assert_eq!(b.hover(key, 20_000), None);
        assert_eq!(b.pickables().count(), 0, "Selectable1 is 0: mode 1 is not offered");
        assert_eq!(b.press(key2), None, "not offered, not pressed");
        assert_eq!(b.hover(key2, 10_600), Some(9), "a new unit has tick 0");
        // Mode 4 is offered (Selectable4) but sends nothing.
        b.on_event(&assign(9, 2, SILENT_MODE));
        let ObjectCommand::Spawn { key: key4, .. } = b.take_commands()[1] else { panic!() };
        assert_eq!(b.pickables().count(), 1);
        assert_eq!(b.hover(key4, 30_000), None);
        // Removal (0x0A) and act load drop the doors.
        let unit = UnitRef { unit_type: UNIT_OBJECT, id: ServerUnitId(9) };
        b.on_event(&WorldEvent::Monster(MonsterPacket::Removed { unit }));
        assert!(matches!(b.take_commands()[..], [ObjectCommand::Despawn { key: k }] if k == key4));
        b.on_event(&assign(11, 3, 0));
        b.on_event(&WorldEvent::UnloadComplete);
        assert!(matches!(b.take_commands()[..], [ObjectCommand::Spawn { .. }, ObjectCommand::Despawn { .. }]));
        assert_eq!(b.pickables().count(), 0);
    }

    fn state(guid: u32, message: u8, targetable: bool, mode: u32) -> WorldEvent {
        WorldEvent::Cast(CastPacket::ObjectState { unit_type: UNIT_OBJECT, unit_id: guid, message, targetable, anim_mode: mode })
    }

    #[test]
    fn wire_object_state_follows_0x0e() {
        let mut b = DoorBinding::new(door_definitions(&objects_txt(), &index()).unwrap());
        let t = Instant::now();
        b.on_event_at(&assign(28, 2, 0), t);
        let ObjectCommand::Spawn { key, .. } = b.take_commands()[0] else { panic!() };
        assert_eq!(b.pickables_at(t).count(), 1);
        // Message 3, targetable 1, mode 2 (Opened).
        let live = d2_gs::skill_casts::parse_cast(&[0x0e, 0x02, 0x1c, 0, 0, 0, 0x03, 0x01, 0x02, 0, 0, 0]).unwrap().0;
        b.on_event_at(&WorldEvent::Cast(live), t);
        assert_eq!(b.take_states(), [(28, 2, 2)]);
        assert_eq!(b.live()[0].2, 2);
        assert_eq!(b.pickables_at(t).map(|p| p.key).collect::<Vec<_>>(), [key], "the server's targetable byte, not Selectable");
        // Untargetable from the server: not offered, even where Selectable says so.
        b.on_event_at(&state(28, 3, false, 0), t);
        assert_eq!(b.pickables_at(t).count(), 0);
        assert_eq!(b.take_states(), [(28, 0, 0)]);
        // Other messages, other unit types, unknown objects and modes from 8 on change nothing.
        b.on_event_at(&state(28, 0x15, true, 2), t);
        b.on_event_at(&state(28, 3, true, 8), t);
        b.on_event_at(&state(99, 3, true, 2), t);
        b.on_event_at(&WorldEvent::Cast(CastPacket::ObjectState { unit_type: 1, unit_id: 28, message: 3, targetable: true, anim_mode: 2 }), t);
        assert!(b.take_states().is_empty());
        assert_eq!(b.live()[0].2, 0);
    }

    #[test]
    fn wire_door_is_driven_once_when_door_state_owns_it() {
        // Record 2 is a door, record 0 a container in the same binding.
        let mut defs = door_definitions(&objects_txt(), &index()).unwrap();
        let mut chest = defs[&2].clone();
        chest.door = false;
        defs.insert(0, chest);
        let mut b = DoorBinding::new(defs);
        b.defer_doors(true);
        let t = Instant::now();
        b.on_event_at(&assign(28, 2, 0), t);
        b.on_event_at(&assign(50, 0, 0), t);
        let cmds = b.take_commands();
        let key = |g: u32| cmds.iter().find_map(|c| match c { ObjectCommand::Spawn { key, .. } if key.guid == g => Some(*key), _ => None }).unwrap();
        // The door's 0x0E is not applied here; the container's is.
        b.on_event_at(&state(28, 3, false, 2), t);
        b.on_event_at(&state(50, 3, true, 4), t);
        assert_eq!(b.take_states(), [(50, 4, 4)], "only the container");
        assert!(!b.feeds_mode(&b.definitions[&2]), "a deferred door is fed by its owner only, the 0x51 included");
        assert!(b.feeds_mode(&b.definitions[&0]), "a container is fed here");
        assert_eq!(b.live().iter().find(|l| l.0.guid == 28).unwrap().2, 0, "door keeps its 0x51 mode here");
        // The owner's view decides the door: untargetable while its transition plays, then targetable.
        let busy = |g: u32| (g == 28).then_some((1u8, false));
        let open = |g: u32| (g == 28).then_some((2u8, true));
        let picked = |b: &DoorBinding, v: &dyn Fn(u32) -> Option<DoorView>| b.pickables_with(t, |g| v(g)).map(|p| p.key.guid).collect::<Vec<_>>();
        assert!(!picked(&b, &busy).contains(&28));
        assert!(picked(&b, &open).contains(&28));
        assert_eq!(b.press_with(key(28), busy), None);
        assert_eq!(b.press_with(key(28), open), Some(28));
        // Hover: the shown mode 4 sends nothing, the shown mode 2 sends 0x3D.
        assert_eq!(b.hover_with(key(28), 1_000, |_| Some((SILENT_MODE, true))), None);
        assert_eq!(b.hover_with(key(28), 1_000, open), Some(28));
        // Without a view (owner has no record of it) the 0x51 Selectable rule stays.
        assert!(picked(&b, &|_| None).contains(&28));
        // Not deferred: the round 24 rule applies here (the default without door_state).
        b.defer_doors(false);
        b.on_event_at(&state(28, 3, true, 2), t);
        assert_eq!(b.take_states(), [(28, 2, 2)]);
    }

    #[test]
    fn wire_door_transition_plays_the_closing_mode() {
        // FrameCnt3 4 frames at FrameDelta3 128: 8 ticks (320 ms); FrameCnt1 1: opening switches at once.
        let mut t = String::from("Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor\tFrameCnt1\tFrameCnt3\tFrameDelta3");
        t.push_str("\r\nDoor\tdoor\t0\tzz\t1\t0\t1\t0\t1\t1\t1\t1\t1\t1\t0\t8\t1\t1\t4\t128");
        let index = "{\n  \"door_c\": { \"asset_path\": \"doors\" }\n}";
        let d = door_definitions(&t, index).unwrap();
        assert_eq!((d[&0].transition(2, 0), d[&0].transition(0, 2)), (Some(3), None));
        assert_eq!(d[&0].play_time(3), Duration::from_millis(320));
        let mut b = DoorBinding::new(d);
        let t0 = Instant::now();
        b.on_event_at(&assign(5, 0, 0), t0);
        b.on_event_at(&state(5, 3, true, 2), t0);
        assert_eq!(b.take_states(), [(5, 2, 2)], "opening: one frame, at once");
        b.on_event_at(&state(5, 3, true, 0), t0);
        assert_eq!(b.take_states(), [(5, 0, 3)], "closing from Opened plays mode 3");
        assert_eq!(b.pickables_at(t0 + Duration::from_millis(319)).count(), 0, "untargetable while it plays");
        assert_eq!(b.pickables_at(t0 + Duration::from_millis(320)).count(), 1);
    }

    #[test]
    fn wire_containers_are_pressed_and_follow_their_mode() {
        let mut t = String::from("Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor\tSubClass");
        // 0 chest (8), 1 shrine (1), 2 well (32), 3 container with the waypoint bit (72), 4 door with bit 8, 5 plain.
        for (i, (fname, sub, door)) in [("4", 8, 0), ("2", 1, 0), ("22", 32, 0), ("0", 72, 0), ("8", 8, 1), ("0", 0, 0)].into_iter().enumerate() {
            t.push_str(&format!("\r\nObj{i}\tobj\t{i}\tzz\t1\t0\t0\t0\t0\t0\t0\t0\t1\t1\t0\t{fname}\t{door}\t{sub}"));
        }
        let index = "{\n  \"chest\": { \"asset_path\": \"chests\" },\n  \"s\": { \"asset_path\": \"shrines\" },\n  \"well\": { \"asset_path\": \"wells\" },\n  \"w\": { \"asset_path\": \"x\" },\n  \"d\": { \"asset_path\": \"doors\" },\n  \"p\": { \"asset_path\": \"x\" }\n}";
        let c = container_definitions(&t, index).unwrap();
        assert_eq!(c.keys().copied().collect::<Vec<_>>(), [0, 2]);
        assert_eq!(c[&0].path, "data/hd/objects/chests/chest.json");
        assert!(!c[&0].door);
        assert!(c[&0].ordinary_chest && !c[&2].ordinary_chest);
        let mut b = DoorBinding::new(c);
        let t0 = Instant::now();
        b.on_event_at(&assign(50, 0, 0), t0);
        let ObjectCommand::Spawn { key, .. } = b.take_commands()[0] else { panic!() };
        assert_eq!(b.chest_label_row(key).unwrap().0.record, 0);
        assert_eq!(b.press(key), Some(50), "a press sends 0x13 type 2");
        assert_eq!(b.hover(key, 1_000), None, "not IsDoor: no 0x3D");
        // Opened (2): Selectable2 is 0, so the chest is no longer offered; the targetable byte is a door's only.
        b.on_event_at(&state(50, 3, true, 2), t0);
        assert_eq!(b.take_states(), [(50, 2, 2)]);
        assert_eq!(b.pickables_at(t0).count(), 0);
        assert_eq!(b.press(key), None);
        assert!(b.chest_label_row(key).is_none());
        b.on_event_at(&assign(50, 0, 0), t0);
        let renewed = b.pickables_at(t0).next().unwrap().key;
        assert_ne!(renewed, key);
        assert!(b.chest_label_row(key).is_none());
        assert_eq!(b.chest_label_row(renewed).unwrap().0.record, 0);
    }

    #[test]
    fn wire_door_relay_repeats_only_objects() {
        let mut r = DoorHoverRelay::default();
        let t = Instant::now();
        let key = ObjectKey { guid: 9, generation: GENERATION_BASE + 1 };
        r.observe(None, t);
        r.observe(Some(WorldPick::Object(key)), t);
        r.observe(Some(WorldPick::Object(key)), t + Duration::from_millis(50));
        r.observe(Some(WorldPick::Object(key)), t + Duration::from_millis(150));
        assert_eq!(r.take_requests(), vec![Action::Wire(WireCommand::HoverObject { key }); 2]);
        r.observe(None, t + Duration::from_millis(160));
        r.observe(Some(WorldPick::Object(key)), t + Duration::from_millis(170));
        assert_eq!(r.take_requests().len(), 1, "a new hover relays at once");
    }

    #[test]
    fn wire_door_catalog_installed_has_the_doors() {
        let files = d2r_assets::gamefiles::require();
        let objects = files.read(OBJECTS_TXT).unwrap();
        let index = files.read(HD_OBJECTS).unwrap();
        let d = door_definitions(&String::from_utf8_lossy(&objects), &String::from_utf8_lossy(&index)).unwrap();
        let want: Vec<u16> = [13, 14, 15, 16, 23, 24, 25, 27, 47, 62, 63, 64, 75, 91, 92, 98, 99, 229, 230, 290, 291, 292, 293, 294, 295].to_vec();
        assert_eq!(d.keys().copied().collect::<Vec<_>>(), want);
        assert_eq!(d[&13].path, "data/hd/objects/doors/door_gate_left.json");
        assert!(d.values().all(|x| x.path.starts_with("data/hd/objects/doors/") && x.door));
        let o = operated_definitions(&String::from_utf8_lossy(&objects), &String::from_utf8_lossy(&index)).unwrap();
        assert_eq!(o.keys().copied().collect::<Vec<_>>(), [152, 449], "the orifice and the Harrogath gate; not the attackable pen door 508");
        assert!(!o[&449].door && o[&449].row.operate_fn == 61 && o[&449].row.selectable_in(0) && !o[&449].row.selectable_in(1));
        assert_eq!(o[&449].path, "data/hd/objects/doors/gate.json");
        assert!(!o[&152].door && o[&152].row.operate_fn == 25 && o[&152].row.selectable_in(0));
        eprintln!("orifice definition {}", o[&152].path);
        assert!(d.values().all(|x| x.transition(2, 0).is_none() || x.frames[3] != 1));
        assert!(d[&13].transition(2, 0).is_none() && d[&13].transition(0, 2).is_none(), "door 13: one frame per mode");
        let c = container_definitions(&String::from_utf8_lossy(&objects), &String::from_utf8_lossy(&index)).unwrap();
        assert!(c.keys().all(|r| !d.contains_key(r) && !o.contains_key(r)), "no record in two sets");
        assert!(c.values().all(|x| !x.door));
        let closed = c.values().filter(|x| x.row.selectable_in(0)).count();
        eprintln!("containers selectable in mode 0: {closed} of {}", c.len());
        assert!(closed > 50, "chests and caskets are offered closed");
        let fns: std::collections::BTreeSet<i32> = c.values().map(|x| x.row.operate_fn).collect();
        eprintln!("containers: {} records with an HD definition, OperateFn {fns:?}", c.len());
        assert!(c.len() > 50 && fns.contains(&4) && fns.contains(&1), "chests and caskets");
    }

    #[test]
    fn wire_orifice_is_pressed_but_not_hovered() {
        let mut t = String::from("Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor");
        t.push_str("\r\nObj0\tobj\t0\tzz\t0\t0\t0\t0\t0\t0\t0\t0\t1\t1\t0\t0\t0");
        t.push_str("\r\nObj1\torifice\t1\tHA\t1\t1\t1\t0\t0\t0\t0\t0\t1\t1\t0\t25\t0");
        let index = "{\n  \"a\": { \"asset_path\": \"x\" },\n  \"hole_in_ground\": { \"asset_path\": \"env_manmade\" }\n}";
        let o = operated_definitions(&t, index).unwrap();
        assert_eq!(o.keys().copied().collect::<Vec<_>>(), [1]);
        assert!(door_definitions(&t, index).unwrap().is_empty());
        let mut b = DoorBinding::new(o);
        b.on_event(&assign(40, 1, 0));
        let ObjectCommand::Spawn { key, .. } = b.take_commands()[0] else { panic!() };
        assert_eq!(b.press(key), Some(40));
        assert_eq!(b.hover(key, 10_000), None, "not IsDoor: no 0x3D");
    }

    #[test]
    fn harrogath_gate_449_has_hover_label_and_open_sound() {
        let mut t = String::from("Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor");
        let mut index = String::from("{\n");
        for i in 0..450 {
            let (name, sel0, op) = if i == 449 { ("Gate", 1, 61) } else { ("dummy", 0, 0) };
            t.push_str(&format!("\r\nObj{i}\t{name}\t{i}\tzz\t{sel0}\t0\t0\t0\t0\t0\t0\t0\t1\t1\t0\t{op}\t0"));
            let comma = if i + 1 < 450 { "," } else { "" };
            let asset = if i == 449 { "doors" } else { "dummy" };
            let key = if i == 449 { "gate" } else { "d" };
            index.push_str(&format!("  \"{key}{i}\": {{ \"asset_path\": \"{asset}\" }}{comma}\n"));
        }
        index.push('}');
        let o = operated_definitions(&t, &index).unwrap();
        let mut b = DoorBinding::new(o);
        let now = Instant::now();
        b.on_event_at(&assign(99, 449, 0), now);
        let ObjectCommand::Spawn { key, .. } = b.take_commands()[0] else { panic!() };
        assert_eq!(b.chest_label_row(key).map(|(r, _)| r.name.as_str()), Some("Gate"), "closed Harrogath Gate offers hover label");
        assert!(b.take_sounds().is_empty(), "initial spawn is silent");
        b.on_event_at(&state(99, 3, false, 1), now);
        let sounds = b.take_sounds();
        assert_eq!(sounds.len(), 1);
        assert_eq!(sounds[0].0, "object_xtowngate");
        assert!(b.chest_label_row(key).is_none(), "operating gate hides hover label");
    }

    #[test]
    fn extra_containers_cover_breakables_racks_and_automap_with_zero_overlap() {
        let files = d2r_assets::gamefiles::require();
        let objects = String::from_utf8_lossy(&files.read(OBJECTS_TXT).unwrap()).into_owned();
        let index = String::from_utf8_lossy(&files.read(HD_OBJECTS).unwrap()).into_owned();
        let doors = door_definitions(&objects, &index).unwrap();
        let operated = operated_definitions(&objects, &index).unwrap();
        let containers = container_definitions(&objects, &index).unwrap();
        let extra = extra_container_definitions(&objects, &index).unwrap();

        // Must cover classic SubClass=0 breakables, weapon/armor racks, secret doors, hollow logs.
        for (rec, name) in [
            (7, "Barrel"),
            (9, "Urn"),
            (11, "Exploding Barrel"),
            (46, "Crate"),
            (79, "Casket"),
            (89, "Sarcophagus"),
            (104, "ArmorStand 1"),
            (106, "WeaponRack 1"),
            (129, "Secret Door"),
            (142, "Jug"),
            (148, "Chest 4"),
            (169, "Hollow Log"),
            (174, "Loose Rock"),
            (419, "Wilderness Barrel"),
            (454, "Exploding Chest"),
            (548, "Act V WeaponRack R"),
            (550, "Act V ArmorStand R"),
        ] {
            assert!(extra.contains_key(&rec), "extra_container_definitions must cover record {rec} ({name})");
        }
        // Zero overlap with existing door_definitions, container_definitions, operated_definitions, or portal_pick.
        for &rec in extra.keys() {
            assert!(!doors.contains_key(&rec), "extra overlaps door_definitions on record {rec}");
            assert!(!containers.contains_key(&rec), "extra overlaps container_definitions on record {rec}");
            assert!(!operated.contains_key(&rec), "extra overlaps operated_definitions on record {rec}");
            assert_ne!(rec, 267, "extra must never overlap Bank/Stash 267");
        }
        // Check portal_pick zero overlap across every door_pick set (doors, operated, containers, extra).
        let mut portals = crate::portal_pick::Tables::default();
        portals.parse_objects(&objects, &index).unwrap();
        for &rec in doors.keys().chain(operated.keys()).chain(containers.keys()).chain(extra.keys()) {
            assert!(!portals.objects.contains_key(&rec), "door_pick overlaps portal_pick on record {rec}");
            assert_ne!(rec, 267, "door_pick must never overlap Bank/Stash 267");
        }
        // All 14 OperateFn=22 wells across Acts I-V are owned cleanly with zero overlap:
        // 5 SubClass=32 wells in door_pick::container_definitions, 9 SubClass=0 operable wells in portal_pick.
        for well_rec in [130u16, 132, 137, 138, 322] {
            assert!(containers.contains_key(&well_rec) && !portals.objects.contains_key(&well_rec), "SubClass 32 well {well_rec}");
        }
        for well_rec in [111u16, 113, 115, 118, 426, 493, 498, 513, 519] {
            assert!(!containers.contains_key(&well_rec) && portals.objects.contains_key(&well_rec), "SubClass 0 operable well {well_rec}");
        }
        // Verify AutoMap cels parsed for wells (322) and sparkling/quest chests (354 -> 318).
        assert_eq!(containers[&322].automap, 309, "Well 322 AutoMap cel 309");
        assert_eq!(containers[&354].automap, 318, "Sparkling/Quest Chest 354 AutoMap cel 318");

        let mut merged = containers;
        merged.extend(extra);
        let mut b = DoorBinding::new(merged);
        let t0 = Instant::now();
        b.on_event_at(&assign(101, 322, 0), t0);
        b.on_event_at(&assign(102, 354, 0), t0);
        b.on_event_at(&assign(104, 7, 0), t0);
        let marks = b.automap_marks();
        let cels: Vec<u16> = marks.iter().filter_map(|m| match m.kind {
            crate::automap_marks::Kind::ObjectCel { cel, .. } => Some(cel),
            _ => None,
        }).collect();
        assert!(cels.contains(&309) && cels.contains(&318), "live automap marks={cels:?}");
        // Barrel 7 has hover label in mode 0, none in mode 2.
        let k_barrel = b.key_of(104).unwrap();
        assert!(b.chest_label_row(k_barrel).is_some(), "barrel hover label in mode 0");
        b.on_event_at(&state(104, 3, false, 2), t0);
        assert!(b.chest_label_row(k_barrel).is_none(), "broken barrel hides hover label");
    }

    /// SubClass 32 well (`OperateFn == 22`, `Selectable = 110`, `AutoMap = 309`)
    /// transitions cleanly `Neutral (0) -> Opened (2, message 0x15 or 3) -> Refilled Neutral (0)`, restoring
    /// pickability, press, hover label row, and live automap cel `309 -> 308 -> 309`.
    #[test]
    fn door_well_refill_roundtrip_and_message_0x15() {
        let mut t = String::from("Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor\tSubClass\tAutoMap");
        t.push_str("\r\nWell0\tWell\t0\tzz\t1\t1\t0\t0\t0\t0\t0\t0\t2\t2\t-80\t22\t0\t32\t309");
        let idx = "{\n  \"well_0\": { \"asset_path\": \"wells\" }\n}";
        let defs = container_definitions(&t, idx).unwrap();
        let mut b = DoorBinding::new(defs);
        let t0 = Instant::now();
        b.on_event_at(&assign(77, 0, 0), t0);
        let key = b.key_of(77).unwrap();
        let cel = |b: &DoorBinding| {
            b.automap_marks().into_iter().find_map(|m| match m.kind {
                crate::automap_marks::Kind::ObjectCel { cel, .. } => Some(cel),
                _ => None,
            })
        };
        assert_eq!(b.press(key), Some(77), "Neutral well selectable");
        assert!(b.chest_label_row(key).is_some(), "Neutral well has hover label");
        assert_eq!(cel(&b), Some(309), "Neutral well automap cel 309");

        // Deplete via message 0x15 -> mode 1 (Drink 1), then mode 2 (Drink 2 -> empty): both drinks play object_well.
        b.on_event_at(&state(77, SHRINE_STATE_MESSAGE, true, 1), t0);
        assert_eq!(b.press(key), Some(77), "Half-full well (mode 1) remains selectable");
        assert!(b.chest_label_row(key).is_some(), "Half-full well keeps hover label");
        assert_eq!(b.take_sounds(), vec![("object_well", [30.0, 40.0])], "Drink 1 plays object_well");

        b.on_event_at(&state(77, SHRINE_STATE_MESSAGE, false, 2), t0);
        assert_eq!(b.press(key), None, "Opened well unselectable");
        assert!(b.chest_label_row(key).is_none(), "Opened well hides hover label");
        assert_eq!(cel(&b), Some(308), "Opened well automap cel 308");
        assert_eq!(b.take_sounds(), vec![("object_well", [30.0, 40.0])], "Drink 2 plays object_well");

        // Refill via message 3 -> mode 0 (Neutral): everything restored cleanly, silent on refill.
        b.on_event_at(&state(77, STATE_MESSAGE, true, 0), t0);
        assert_eq!(b.press(key), Some(77), "Refilled well selectable again");
        assert!(b.chest_label_row(key).is_some(), "Refilled well hover label restored");
        assert_eq!(cel(&b), Some(309), "Refilled well automap cel 309 restored");
        assert!(b.take_sounds().is_empty(), "Refill does not play drink sound");
    }

    #[test]
    fn non_door_operating_containers_advance_to_opened_while_wells_stay_in_mode_1() {
        let mut t = String::from(
            "Class\tName\t*ID\tToken\tSelectable0\tSelectable1\tSelectable2\tSelectable3\tSelectable4\tSelectable5\tSelectable6\tSelectable7\tSizeX\tSizeY\tNameOffset\tOperateFn\tIsDoor\tSubClass\tMode2\tFrameCnt1\tFrameDelta1\tCycleAnim1",
        );
        // 0: non-cycling container (FrameCnt1=6, FrameDelta1=256 -> 5 ticks = 200 ms).
        t.push_str("\r\nCasket\tCasket\t0\tzz\t1\t0\t0\t0\t0\t0\t0\t0\t1\t1\t-80\t1\t0\t8\t1\t6\t256\t0");
        // 1: cycling SubClass 32 well (CycleAnim1=1 -> operate_ms=None, must stay in mode 1 after Drink 1).
        t.push_str("\r\nWell\tWell\t1\tzz\t1\t1\t0\t0\t0\t0\t0\t0\t2\t2\t-80\t22\t0\t32\t1\t10\t128\t1");
        let idx = "{\n  \"casket\": { \"asset_path\": \"chests\" },\n  \"well\": { \"asset_path\": \"wells\" }\n}";
        let defs = container_definitions(&t, idx).unwrap();
        assert_eq!(defs[&0].row.operate_ms, Some(200));
        assert_eq!(defs[&1].row.operate_ms, None);
        let mut b = DoorBinding::new(defs);
        let t0 = Instant::now();
        b.on_event_at(&assign(10, 0, 0), t0);
        b.on_event_at(&assign(11, 1, 0), t0);
        b.on_event_at(&state(10, STATE_MESSAGE, false, 1), t0);
        b.on_event_at(&state(11, STATE_MESSAGE, true, 1), t0);
        let _ = b.take_states();
        let _ = b.take_sounds();

        assert!(!b.advance_at(t0 + Duration::from_millis(199)));
        assert!(b.advance_at(t0 + Duration::from_millis(200)));
        assert_eq!(b.take_states(), vec![(10, 2, 2)], "container advances mode 1 -> 2 after operate_ms");
        assert!(b.take_sounds().is_empty(), "advancing 1 -> 2 does not replay mode-1 operate sound");
        // Well stayed in mode 1 even long after.
        assert!(!b.advance_at(t0 + Duration::from_secs(10)));
        assert_eq!(b.live().iter().find(|x| x.0.guid == 11).unwrap().2, 1);
    }

    #[test]
    fn act4_and_act5_quest_object_operate_sounds_are_non_looping() {
        // Frozen Anya (OperateFn 67) plays non-looping `quest_anyasteam` rather than Loop=1 `quest_anyaicevent`.
        assert_eq!(container_operate_sound(67, 0, "Anya", "Anya", ""), Some("quest_anyasteam"));
        assert_eq!(container_operate_sound(49, 0, "HellForge", "HellForge", ""), Some("quest_hellforge_place"));
        for op in [52, 54, 55, 56] {
            assert_eq!(container_operate_sound(op, 0, "DiabloSeal", "Seal", ""), Some("object_diabloseal"));
        }
        assert_eq!(container_operate_sound(65, 0, "AncientsAltar", "Heavens' Altar", ""), None);
    }
}
