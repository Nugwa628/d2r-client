//! Generic Tier 2 WebAssembly host API for automap overlays, full-map reveal, world/monster/
//! objective queries, and collision-grid A* pathfinding.
//!
//! Uses a mandatory compact little-endian binary ABI (`AUTOMAP_BIN_ABI_VERSION = 1`).
//! JSON payloads are rejected with an explicit ABI/format error.
//!
//! No mod-specific logic lives here: any Tier 2 `.wasm` (or native) mod can hook
//! `"automap.overlay"` and invoke synchronous host query hooks through `d2r_host::dispatch_hook`:
//! - `"mod:automap.set_reveal_all"` — toggles non-destructive full-level automap reveal
//! - `"mod:automap.find_path"` — 8-directional A* over the live walkability/collision grid
//! - `"mod:automap.query_world"` — full live binary world snapshot
//! - `"mod:automap.query_monsters"` — live known monsters with rarity tier byte
//! - `"mod:automap.query_objectives"` — level exits/warps, waypoints, and DRLG quest goals
//! - `"mod:automap.query_explored"` — explored/total DRLG room counts of the current level
//!
//! When no mod hooks `"automap.overlay"`, dispatch short-circuits on a single atomic check with
//! zero overhead, and disabling a mod immediately clears full-reveal and custom overlays on the
//! next frame.

use std::cmp::Ordering as CmpOrdering;
use std::collections::{BinaryHeap, HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use d2_mod::hooks::HookDispatchError;
use d2_mod::{
    DispatchReport, HookFlow, HookHandle, HookRegistry, Phase, PluginId, SerializedHookOutcome,
};
use d2r_game::walkability::{CollisionGrid, CELL_HD_UNITS};
use d2r_map::generation::automap::{AutomapGrid, HD_PER_TILE, KIND_OBJECT, WARP_MASK};
use d2r_map::placement::MapPlan;

use crate::monster_view::ActorSync;
use crate::monsters::MonsterRank;
use crate::ui::automap_overlay_draw::{
    AutomapOverlayCommands, MarkerShape, OverlayArrow, OverlayCross, OverlayMarker, OverlayPolyline,
};

/// Canonical little-endian binary ABI version byte written as byte 0 of every automap message.
pub const AUTOMAP_BIN_ABI_VERSION: u8 = 1;
/// Hook ID for per-update automap overlay computation (binary LE ABI v1).
pub const HOOK_AUTOMAP_OVERLAY: &str = "automap.overlay";
/// Custom host service hook: toggle full-level automap reveal (`[abi_ver=1][enabled: u8]`).
pub const SERVICE_SET_REVEAL_ALL: &str = "mod:automap.set_reveal_all";
/// Custom host service hook: A* collision-grid pathfinding (binary LE ABI v1).
pub const SERVICE_FIND_PATH: &str = "mod:automap.find_path";
/// Custom host service hook: full world snapshot query (binary LE ABI v1).
pub const SERVICE_QUERY_WORLD: &str = "mod:automap.query_world";
/// Custom host service hook: live monster list with rarity classification (binary LE ABI v1).
pub const SERVICE_QUERY_MONSTERS: &str = "mod:automap.query_monsters";
/// Custom host service hook: level exits, waypoints, and DRLG quest goals (binary LE ABI v1).
pub const SERVICE_QUERY_OBJECTIVES: &str = "mod:automap.query_objectives";
/// Custom host service hook: explored/total room counts of the current level (binary LE ABI v1).
pub const SERVICE_QUERY_EXPLORED: &str = "mod:automap.query_explored";

const HOST_SERVICE_PLUGIN_ID: &str = "d2r-client.automap-host";
const PATH_BLOCK_MASK: u16 = 0x1 | 0x8 | 0x1000; // Wall | BlockPlayer | NoPath (doors 0x0800 traversable for route planning)

/// Packs `[r, g, b, a]` into a `0xRRGGBBAA` `u32` (written little-endian on the binary wire).
#[inline]
pub const fn pack_rgba(rgba: [u8; 4]) -> u32 {
    u32::from_be_bytes(rgba)
}

/// Unpacks a `0xRRGGBBAA` `u32` into `[r, g, b, a]`.
#[inline]
pub const fn unpack_rgba(packed: u32) -> [u8; 4] {
    packed.to_be_bytes()
}

/// Monster rarity tier exposed to Tier 2 Wasm mods.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MonsterRarity {
    #[default]
    Normal,
    Minion,
    Champion,
    Unique,
    SuperUnique,
    Boss,
}

impl MonsterRarity {
    /// Encodes rarity into the canonical binary ABI byte:
    /// `0=Normal, 1=Champion, 2=Unique, 3=SuperUnique, 4=Boss, 5=Minion`.
    #[inline]
    pub const fn to_bin(self) -> u8 {
        match self {
            Self::Normal => 0,
            Self::Champion => 1,
            Self::Unique => 2,
            Self::SuperUnique => 3,
            Self::Boss => 4,
            Self::Minion => 5,
        }
    }

    /// Decodes a canonical binary ABI rarity byte.
    pub fn from_bin(raw: u8) -> Result<Self, String> {
        match raw {
            0 => Ok(Self::Normal),
            1 => Ok(Self::Champion),
            2 => Ok(Self::Unique),
            3 => Ok(Self::SuperUnique),
            4 => Ok(Self::Boss),
            5 => Ok(Self::Minion),
            other => Err(format!("invalid automap binary monster rarity byte {other}")),
        }
    }
}

/// Objective kind byte carried in `automap.overlay` binary requests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ObjectiveKind {
    Exit = 0,
    Waypoint = 1,
    Quest = 2,
    Shrine = 3,
    Portal = 4,
}

impl ObjectiveKind {
    pub fn from_bin(raw: u8) -> Result<Self, String> {
        match raw {
            0 => Ok(Self::Exit),
            1 => Ok(Self::Waypoint),
            2 => Ok(Self::Quest),
            3 => Ok(Self::Shrine),
            4 => Ok(Self::Portal),
            other => Err(format!("invalid automap binary objective kind byte {other}")),
        }
    }
}

/// Marker shape byte carried in `automap.overlay` binary responses:
/// `0=Cross, 1=Diamond, 2=Circle, 3=Square` (plus `4=Star, 5=Dot`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum BinaryMarkerShape {
    Cross = 0,
    Diamond = 1,
    Circle = 2,
    Square = 3,
    Star = 4,
    Dot = 5,
}

impl BinaryMarkerShape {
    pub fn from_bin(raw: u8) -> Result<Self, String> {
        match raw {
            0 => Ok(Self::Cross),
            1 => Ok(Self::Diamond),
            2 => Ok(Self::Circle),
            3 => Ok(Self::Square),
            4 => Ok(Self::Star),
            5 => Ok(Self::Dot),
            other => Err(format!("invalid automap binary marker shape byte {other}")),
        }
    }

    pub const fn from_marker_shape(shape: MarkerShape) -> Self {
        match shape {
            MarkerShape::Cross => Self::Cross,
            MarkerShape::Diamond => Self::Diamond,
            MarkerShape::Ring => Self::Circle,
            MarkerShape::Square => Self::Square,
            MarkerShape::Star => Self::Star,
            MarkerShape::Dot => Self::Dot,
        }
    }

    pub const fn into_marker_shape(self) -> MarkerShape {
        match self {
            Self::Cross => MarkerShape::Cross,
            Self::Diamond => MarkerShape::Diamond,
            Self::Circle => MarkerShape::Ring,
            Self::Square => MarkerShape::Square,
            Self::Star => MarkerShape::Star,
            Self::Dot => MarkerShape::Dot,
        }
    }
}

/// One known monster in the current world, projected into plan-local HD coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomapMonster {
    pub id: u32,
    pub class_id: u16,
    pub world_x: f32,
    pub world_y: f32,
    pub rarity: MonsterRarity,
    pub alive: bool,
    pub name: String,
}

/// One level exit / warp discovered from the active DRLG plan.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomapExit {
    pub target_level_id: u32,
    pub name: String,
    pub world_x: f32,
    pub world_y: f32,
}

/// One waypoint object discovered from the active DRLG plan or live server objects.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomapWaypoint {
    pub name: String,
    pub world_x: f32,
    pub world_y: f32,
}

/// One DRLG quest objective / preset landmark in the current level.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomapQuestGoal {
    pub quest: String,
    pub name: String,
    pub world_x: f32,
    pub world_y: f32,
}

/// Structured host-side automap overlay snapshot encoded into binary for `"automap.overlay"`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutomapOverlayPayload {
    pub level_id: u32,
    pub level_name: String,
    pub act: u8,
    pub hero_x: f32,
    pub hero_y: f32,
    pub monsters: Vec<AutomapMonster>,
    pub exits: Vec<AutomapExit>,
    pub waypoints: Vec<AutomapWaypoint>,
    pub quest_goals: Vec<AutomapQuestGoal>,
    pub reveal_map: bool,
    pub crosses: Vec<OverlayCross>,
    pub arrows: Vec<OverlayArrow>,
    pub polylines: Vec<OverlayPolyline>,
    pub markers: Vec<OverlayMarker>,
}

impl AutomapOverlayPayload {
    pub fn into_commands(self) -> AutomapOverlayCommands {
        AutomapOverlayCommands {
            reveal_map: self.reveal_map,
            crosses: self.crosses,
            arrows: self.arrows,
            polylines: self.polylines,
            markers: self.markers,
        }
    }
}

/// Structured pathfinding request/response model for `"mod:automap.find_path"`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FindPathPayload {
    pub from_x: f32,
    pub from_y: f32,
    pub to_x: f32,
    pub to_y: f32,
    pub max_points: u16,
    pub ok: bool,
    pub points: Vec<[f32; 2]>,
}

// ---------------------------------------------------------------------------
// Compact little-endian binary ABI v1 reader / writer & codecs
// ---------------------------------------------------------------------------

struct BinWriter {
    buf: Vec<u8>,
}

impl BinWriter {
    fn with_capacity(cap: usize) -> Self {
        Self { buf: Vec::with_capacity(cap) }
    }

    #[inline]
    fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    fn write_bool(&mut self, v: bool) {
        self.buf.push(u8::from(v));
    }

    #[inline]
    fn write_u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn write_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    #[inline]
    fn write_f32(&mut self, v: f32) {
        self.buf.extend_from_slice(&v.to_le_bytes());
    }

    fn write_str(&mut self, s: &str) -> Result<(), String> {
        let len = u16::try_from(s.len())
            .map_err(|_| format!("automap binary string length {} exceeds u16::MAX", s.len()))?;
        self.write_u16(len);
        self.buf.extend_from_slice(s.as_bytes());
        Ok(())
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

struct BinReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> BinReader<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    #[inline]
    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn read_abi_header(&mut self) -> Result<(), String> {
        if self.data.is_empty() {
            return Err(format!(
                "empty automap binary payload (expected ABI version {AUTOMAP_BIN_ABI_VERSION})"
            ));
        }
        let ver = self.read_u8()?;
        if ver != AUTOMAP_BIN_ABI_VERSION {
            if matches!(ver, b'{' | b'[' | b'"' | b' ' | b'\t' | b'\r' | b'\n') {
                return Err(format!(
                    "rejected non-binary automap payload (leading byte 0x{ver:02x}): JSON is unsupported; expected binary ABI version {AUTOMAP_BIN_ABI_VERSION}"
                ));
            }
            return Err(format!(
                "unsupported automap binary ABI version {ver} (expected {AUTOMAP_BIN_ABI_VERSION})"
            ));
        }
        Ok(())
    }

    fn finish(&self) -> Result<(), String> {
        if self.pos == self.data.len() {
            Ok(())
        } else {
            Err(format!(
                "unexpected {} trailing byte(s) in automap binary payload",
                self.data.len() - self.pos
            ))
        }
    }

    fn read_raw(&mut self, len: usize) -> Result<&'a [u8], String> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| "automap binary cursor overflow".to_owned())?;
        if end > self.data.len() {
            return Err(format!(
                "unexpected EOF reading {len} byte(s) at offset {} (len {})",
                self.pos,
                self.data.len()
            ));
        }
        let slice = &self.data[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    fn read_u8(&mut self) -> Result<u8, String> {
        Ok(self.read_raw(1)?[0])
    }

    #[inline]
    fn read_bool(&mut self) -> Result<bool, String> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(format!(
                "invalid automap binary bool byte {other} (expected 0 or 1)"
            )),
        }
    }

    #[inline]
    fn read_u16(&mut self) -> Result<u16, String> {
        let b = self.read_raw(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    #[inline]
    fn read_u32(&mut self) -> Result<u32, String> {
        let b = self.read_raw(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    #[inline]
    fn read_f32(&mut self) -> Result<f32, String> {
        let b = self.read_raw(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn read_str(&mut self) -> Result<String, String> {
        let len = self.read_u16()? as usize;
        let bytes = self.read_raw(len)?;
        let s = std::str::from_utf8(bytes)
            .map_err(|e| format!("invalid UTF-8 in automap binary string: {e}"))?;
        Ok(s.to_owned())
    }

    fn check_min_bytes(&self, count: usize, min_per_item: usize, label: &str) -> Result<(), String> {
        let needed = count
            .checked_mul(min_per_item)
            .ok_or_else(|| format!("automap binary {label} count overflow ({count})"))?;
        if needed > self.remaining() {
            return Err(format!(
                "truncated automap binary {label} array: count {count} needs at least {needed} bytes, only {} remaining",
                self.remaining()
            ));
        }
        Ok(())
    }
}

/// Encodes an `automap.overlay` request payload (Host -> Wasm) in little-endian binary ABI v1.
///
/// Layout:
/// - `[abi_ver: u8 = 1][level_id: u32 LE][act: u8][hero_x: f32 LE][hero_y: f32 LE]`
/// - `[monster_count: u16 LE]` × `[unit_id: u32 LE][class_id: u16 LE][rarity: u8][alive: u8][x: f32 LE][y: f32 LE][name_len: u16 LE][name_utf8]`
/// - `[objective_count: u16 LE]` × `[kind: u8][target_level: u16 LE][x: f32 LE][y: f32 LE][label_len: u16 LE][label_utf8]`
pub fn encode_overlay_request(payload: &AutomapOverlayPayload) -> Result<Vec<u8>, String> {
    let monster_count = u16::try_from(payload.monsters.len()).map_err(|_| {
        format!(
            "automap overlay monster count {} exceeds u16::MAX",
            payload.monsters.len()
        )
    })?;
    let total_objectives = payload.exits.len() + payload.waypoints.len() + payload.quest_goals.len();
    let objective_count = u16::try_from(total_objectives).map_err(|_| {
        format!("automap overlay objective count {total_objectives} exceeds u16::MAX")
    })?;

    let mut w = BinWriter::with_capacity(
        32 + payload.monsters.len() * 32 + total_objectives * 28,
    );
    w.write_u8(AUTOMAP_BIN_ABI_VERSION);
    w.write_u32(payload.level_id);
    w.write_u8(payload.act);
    w.write_f32(payload.hero_x);
    w.write_f32(payload.hero_y);

    w.write_u16(monster_count);
    for m in &payload.monsters {
        w.write_u32(m.id);
        w.write_u16(m.class_id);
        w.write_u8(m.rarity.to_bin());
        w.write_bool(m.alive);
        w.write_f32(m.world_x);
        w.write_f32(m.world_y);
        w.write_str(&m.name)?;
    }

    w.write_u16(objective_count);
    for e in &payload.exits {
        w.write_u8(ObjectiveKind::Exit as u8);
        w.write_u16(e.target_level_id.min(u32::from(u16::MAX)) as u16);
        w.write_f32(e.world_x);
        w.write_f32(e.world_y);
        w.write_str(&e.name)?;
    }
    for wp in &payload.waypoints {
        w.write_u8(ObjectiveKind::Waypoint as u8);
        w.write_u16(0);
        w.write_f32(wp.world_x);
        w.write_f32(wp.world_y);
        w.write_str(&wp.name)?;
    }
    for q in &payload.quest_goals {
        w.write_u8(ObjectiveKind::Quest as u8);
        w.write_u16(0);
        w.write_f32(q.world_x);
        w.write_f32(q.world_y);
        w.write_str(&q.name)?;
    }

    Ok(w.into_bytes())
}

/// Decodes a binary `automap.overlay` request payload (ABI v1) back into [`AutomapOverlayPayload`].
pub fn decode_overlay_request(bytes: &[u8]) -> Result<AutomapOverlayPayload, String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let level_id = r.read_u32()?;
    let act = r.read_u8()?;
    let hero_x = r.read_f32()?;
    let hero_y = r.read_f32()?;

    let monster_count = r.read_u16()? as usize;
    r.check_min_bytes(monster_count, 18, "monsters")?;
    let mut monsters = Vec::with_capacity(monster_count);
    for _ in 0..monster_count {
        let id = r.read_u32()?;
        let class_id = r.read_u16()?;
        let rarity = MonsterRarity::from_bin(r.read_u8()?)?;
        let alive = r.read_bool()?;
        let world_x = r.read_f32()?;
        let world_y = r.read_f32()?;
        let name = r.read_str()?;
        monsters.push(AutomapMonster {
            id,
            class_id,
            world_x,
            world_y,
            rarity,
            alive,
            name,
        });
    }

    let objective_count = r.read_u16()? as usize;
    r.check_min_bytes(objective_count, 13, "objectives")?;
    let mut exits = Vec::new();
    let mut waypoints = Vec::new();
    let mut quest_goals = Vec::new();
    for _ in 0..objective_count {
        let kind = ObjectiveKind::from_bin(r.read_u8()?)?;
        let target_level = u32::from(r.read_u16()?);
        let world_x = r.read_f32()?;
        let world_y = r.read_f32()?;
        let name = r.read_str()?;
        match kind {
            ObjectiveKind::Exit | ObjectiveKind::Portal => exits.push(AutomapExit {
                target_level_id: target_level,
                name,
                world_x,
                world_y,
            }),
            ObjectiveKind::Waypoint => waypoints.push(AutomapWaypoint {
                name,
                world_x,
                world_y,
            }),
            ObjectiveKind::Quest | ObjectiveKind::Shrine => quest_goals.push(AutomapQuestGoal {
                quest: String::new(),
                name,
                world_x,
                world_y,
            }),
        }
    }

    r.finish()?;
    Ok(AutomapOverlayPayload {
        level_id,
        level_name: level_name_by_id(level_id).to_owned(),
        act,
        hero_x,
        hero_y,
        monsters,
        exits,
        waypoints,
        quest_goals,
        ..AutomapOverlayPayload::default()
    })
}

/// Encodes [`AutomapOverlayCommands`] into the canonical `automap.overlay` binary response (ABI v1).
///
/// Layout:
/// - `[abi_ver: u8 = 1][reveal_all: u8 (0|1)]`
/// - `[marker_count: u16 LE]` × `[shape: u8][x: f32 LE][y: f32 LE][size_px: f32 LE][rgba: u32 LE][label_len: u16 LE][label_utf8]`
/// - `[arrow_count: u16 LE]` × `[target_x: f32 LE][target_y: f32 LE][rgba: u32 LE][label_len: u16 LE][label_utf8]`
/// - `[polyline_count: u16 LE]` × `[rgba: u32 LE][width_px: f32 LE][point_count: u16 LE]` × `[x: f32 LE][y: f32 LE]`
pub fn encode_overlay_response(cmds: &AutomapOverlayCommands) -> Result<Vec<u8>, String> {
    let total_markers = cmds.crosses.len() + cmds.markers.len();
    let marker_count = u16::try_from(total_markers)
        .map_err(|_| format!("automap overlay marker count {total_markers} exceeds u16::MAX"))?;
    let arrow_count = u16::try_from(cmds.arrows.len())
        .map_err(|_| format!("automap overlay arrow count {} exceeds u16::MAX", cmds.arrows.len()))?;
    let polyline_count = u16::try_from(cmds.polylines.len()).map_err(|_| {
        format!(
            "automap overlay polyline count {} exceeds u16::MAX",
            cmds.polylines.len()
        )
    })?;

    let mut w = BinWriter::with_capacity(
        16 + total_markers * 24 + cmds.arrows.len() * 20 + cmds.polylines.len() * 64,
    );
    w.write_u8(AUTOMAP_BIN_ABI_VERSION);
    w.write_bool(cmds.reveal_map);

    w.write_u16(marker_count);
    for c in &cmds.crosses {
        w.write_u8(BinaryMarkerShape::Cross as u8);
        w.write_f32(c.world_x);
        w.write_f32(c.world_y);
        w.write_f32(c.size_px);
        w.write_u32(pack_rgba(c.rgba));
        w.write_str("")?;
    }
    for m in &cmds.markers {
        w.write_u8(BinaryMarkerShape::from_marker_shape(m.shape) as u8);
        w.write_f32(m.world_x);
        w.write_f32(m.world_y);
        w.write_f32(10.0);
        w.write_u32(pack_rgba(m.rgba));
        w.write_str(m.label.as_deref().unwrap_or(""))?;
    }

    w.write_u16(arrow_count);
    for a in &cmds.arrows {
        w.write_f32(a.to_x);
        w.write_f32(a.to_y);
        w.write_u32(pack_rgba(a.rgba));
        w.write_str(a.label.as_deref().unwrap_or(""))?;
    }

    w.write_u16(polyline_count);
    for p in &cmds.polylines {
        let pt_count = u16::try_from(p.points.len()).map_err(|_| {
            format!(
                "automap overlay polyline point count {} exceeds u16::MAX",
                p.points.len()
            )
        })?;
        w.write_u32(pack_rgba(p.rgba));
        w.write_f32(p.width_px);
        w.write_u16(pt_count);
        for &[x, y] in &p.points {
            w.write_f32(x);
            w.write_f32(y);
        }
    }

    Ok(w.into_bytes())
}

/// Decodes a binary `automap.overlay` response payload (Wasm -> Host, ABI v1) into
/// [`AutomapOverlayCommands`], anchoring directional arrows at `hero`.
pub fn decode_overlay_response(
    bytes: &[u8],
    hero: [f32; 2],
) -> Result<AutomapOverlayCommands, String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let reveal_map = r.read_bool()?;

    let marker_count = r.read_u16()? as usize;
    r.check_min_bytes(marker_count, 19, "markers")?;
    let mut crosses = Vec::new();
    let mut markers = Vec::new();
    for _ in 0..marker_count {
        let shape = BinaryMarkerShape::from_bin(r.read_u8()?)?;
        let world_x = r.read_f32()?;
        let world_y = r.read_f32()?;
        let size_px = r.read_f32()?;
        let rgba = unpack_rgba(r.read_u32()?);
        let label_raw = r.read_str()?;
        let label = if label_raw.is_empty() {
            None
        } else {
            Some(label_raw)
        };
        if shape == BinaryMarkerShape::Cross && label.is_none() {
            crosses.push(OverlayCross {
                world_x,
                world_y,
                size_px,
                rgba,
            });
        } else {
            if shape == BinaryMarkerShape::Cross {
                crosses.push(OverlayCross {
                    world_x,
                    world_y,
                    size_px,
                    rgba,
                });
            }
            markers.push(OverlayMarker {
                world_x,
                world_y,
                shape: shape.into_marker_shape(),
                rgba,
                label,
            });
        }
    }

    let arrow_count = r.read_u16()? as usize;
    r.check_min_bytes(arrow_count, 14, "arrows")?;
    let mut arrows = Vec::with_capacity(arrow_count);
    for _ in 0..arrow_count {
        let to_x = r.read_f32()?;
        let to_y = r.read_f32()?;
        let rgba = unpack_rgba(r.read_u32()?);
        let label_raw = r.read_str()?;
        let label = if label_raw.is_empty() {
            None
        } else {
            Some(label_raw)
        };
        arrows.push(OverlayArrow {
            from_x: hero[0],
            from_y: hero[1],
            to_x,
            to_y,
            rgba,
            label,
        });
    }

    let polyline_count = r.read_u16()? as usize;
    r.check_min_bytes(polyline_count, 10, "polylines")?;
    let mut polylines = Vec::with_capacity(polyline_count);
    for _ in 0..polyline_count {
        let rgba = unpack_rgba(r.read_u32()?);
        let width_px = r.read_f32()?;
        let pt_count = r.read_u16()? as usize;
        r.check_min_bytes(pt_count, 8, "polyline points")?;
        let mut points = Vec::with_capacity(pt_count);
        for _ in 0..pt_count {
            let x = r.read_f32()?;
            let y = r.read_f32()?;
            points.push([x, y]);
        }
        polylines.push(OverlayPolyline {
            points,
            rgba,
            width_px,
        });
    }

    r.finish()?;
    Ok(AutomapOverlayCommands {
        reveal_map,
        crosses,
        arrows,
        polylines,
        markers,
    })
}

/// Encodes a `mod:automap.set_reveal_all` binary request: `[abi_ver=1][enabled: u8 (0|1)]`.
pub fn encode_set_reveal_all_request(enabled: bool) -> Vec<u8> {
    vec![AUTOMAP_BIN_ABI_VERSION, u8::from(enabled)]
}

/// Decodes a `mod:automap.set_reveal_all` binary request.
pub fn decode_set_reveal_all_request(bytes: &[u8]) -> Result<bool, String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let enabled = r.read_bool()?;
    r.finish()?;
    Ok(enabled)
}

/// Encodes a `mod:automap.set_reveal_all` binary response: `[abi_ver=1][ok: u8 (0|1)]`.
pub fn encode_set_reveal_all_response(ok: bool) -> Vec<u8> {
    vec![AUTOMAP_BIN_ABI_VERSION, u8::from(ok)]
}

/// Decodes a `mod:automap.set_reveal_all` binary response.
pub fn decode_set_reveal_all_response(bytes: &[u8]) -> Result<bool, String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let ok = r.read_bool()?;
    r.finish()?;
    Ok(ok)
}

/// Encodes a `mod:automap.find_path` binary request (19 bytes):
/// `[abi_ver=1][from_x: f32 LE][from_y: f32 LE][to_x: f32 LE][to_y: f32 LE][max_points: u16 LE]`.
pub fn encode_find_path_request(
    from_x: f32,
    from_y: f32,
    to_x: f32,
    to_y: f32,
    max_points: u16,
) -> Vec<u8> {
    let mut w = BinWriter::with_capacity(19);
    w.write_u8(AUTOMAP_BIN_ABI_VERSION);
    w.write_f32(from_x);
    w.write_f32(from_y);
    w.write_f32(to_x);
    w.write_f32(to_y);
    w.write_u16(max_points);
    w.into_bytes()
}

/// Decodes a `mod:automap.find_path` binary request.
pub fn decode_find_path_request(bytes: &[u8]) -> Result<FindPathPayload, String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let from_x = r.read_f32()?;
    let from_y = r.read_f32()?;
    let to_x = r.read_f32()?;
    let to_y = r.read_f32()?;
    let max_points = r.read_u16()?;
    r.finish()?;
    Ok(FindPathPayload {
        from_x,
        from_y,
        to_x,
        to_y,
        max_points,
        ok: false,
        points: Vec::new(),
    })
}

/// Encodes a `mod:automap.find_path` binary response:
/// `[abi_ver=1][found: u8 (0|1)][point_count: u16 LE]` × `[x: f32 LE][y: f32 LE]`.
pub fn encode_find_path_response(found: bool, points: &[[f32; 2]]) -> Result<Vec<u8>, String> {
    let count = u16::try_from(points.len())
        .map_err(|_| format!("find_path response point count {} exceeds u16::MAX", points.len()))?;
    let mut w = BinWriter::with_capacity(4 + points.len() * 8);
    w.write_u8(AUTOMAP_BIN_ABI_VERSION);
    w.write_bool(found);
    w.write_u16(count);
    for &[x, y] in points {
        w.write_f32(x);
        w.write_f32(y);
    }
    Ok(w.into_bytes())
}

/// Decodes a `mod:automap.find_path` binary response.
pub fn decode_find_path_response(bytes: &[u8]) -> Result<(bool, Vec<[f32; 2]>), String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let found = r.read_bool()?;
    let count = r.read_u16()? as usize;
    r.check_min_bytes(count, 8, "path points")?;
    let mut points = Vec::with_capacity(count);
    for _ in 0..count {
        let x = r.read_f32()?;
        let y = r.read_f32()?;
        points.push([x, y]);
    }
    r.finish()?;
    Ok((found, points))
}

/// Decodes a 1-byte ABI v1 empty query request (`[abi_ver=1]`).
fn decode_empty_query_request(bytes: &[u8]) -> Result<(), String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    r.finish()
}

/// Encodes a `mod:automap.query_explored` binary response (13 bytes):
/// `[abi_ver=1][level_id: u32 LE][explored: u32 LE][total: u32 LE]`.
pub fn encode_query_explored_response(level_id: u32, explored: u32, total: u32) -> Vec<u8> {
    let mut w = BinWriter::with_capacity(13);
    w.write_u8(AUTOMAP_BIN_ABI_VERSION);
    w.write_u32(level_id);
    w.write_u32(explored);
    w.write_u32(total);
    w.into_bytes()
}

/// Decodes a `mod:automap.query_explored` binary response into `(level_id, explored, total)`.
pub fn decode_query_explored_response(bytes: &[u8]) -> Result<(u32, u32, u32), String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let level_id = r.read_u32()?;
    let explored = r.read_u32()?;
    let total = r.read_u32()?;
    r.finish()?;
    Ok((level_id, explored, total))
}

/// Counts `(explored, total)` DRLG rooms of `level_id` in `grid`; a room is explored when its index
/// is in `revealed`. Without a grid there are no rooms to count.
fn count_explored_rooms(
    grid: Option<&AutomapGrid>,
    level_id: u32,
    revealed: &HashSet<u32>,
) -> (u32, u32) {
    let Some(grid) = grid else {
        return (0, 0);
    };
    let (mut explored, mut total) = (0u32, 0u32);
    for (idx, room) in grid.rooms.iter().enumerate() {
        if u32::try_from(room.level).ok() != Some(level_id) {
            continue;
        }
        total += 1;
        if u32::try_from(idx).is_ok_and(|i| revealed.contains(&i)) {
            explored += 1;
        }
    }
    (explored, total)
}

/// Encodes a `mod:automap.query_monsters` binary response:
/// `[abi_ver=1][level_id: u32 LE][monster_count: u16 LE]` × monster record.
pub fn encode_query_monsters_response(
    level_id: u32,
    monsters: &[AutomapMonster],
) -> Result<Vec<u8>, String> {
    let count = u16::try_from(monsters.len())
        .map_err(|_| format!("query_monsters count {} exceeds u16::MAX", monsters.len()))?;
    let mut w = BinWriter::with_capacity(7 + monsters.len() * 32);
    w.write_u8(AUTOMAP_BIN_ABI_VERSION);
    w.write_u32(level_id);
    w.write_u16(count);
    for m in monsters {
        w.write_u32(m.id);
        w.write_u16(m.class_id);
        w.write_u8(m.rarity.to_bin());
        w.write_bool(m.alive);
        w.write_f32(m.world_x);
        w.write_f32(m.world_y);
        w.write_str(&m.name)?;
    }
    Ok(w.into_bytes())
}

/// Decodes a `mod:automap.query_monsters` binary response.
pub fn decode_query_monsters_response(bytes: &[u8]) -> Result<(u32, Vec<AutomapMonster>), String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let level_id = r.read_u32()?;
    let count = r.read_u16()? as usize;
    r.check_min_bytes(count, 18, "monsters")?;
    let mut monsters = Vec::with_capacity(count);
    for _ in 0..count {
        let id = r.read_u32()?;
        let class_id = r.read_u16()?;
        let rarity = MonsterRarity::from_bin(r.read_u8()?)?;
        let alive = r.read_bool()?;
        let world_x = r.read_f32()?;
        let world_y = r.read_f32()?;
        let name = r.read_str()?;
        monsters.push(AutomapMonster {
            id,
            class_id,
            world_x,
            world_y,
            rarity,
            alive,
            name,
        });
    }
    r.finish()?;
    Ok((level_id, monsters))
}

/// Encodes a `mod:automap.query_objectives` binary response:
/// `[abi_ver=1][level_id: u32 LE][act: u8][hero_x: f32 LE][hero_y: f32 LE][objective_count: u16 LE]` × objective record.
pub fn encode_query_objectives_response(payload: &AutomapOverlayPayload) -> Result<Vec<u8>, String> {
    let total = payload.exits.len() + payload.waypoints.len() + payload.quest_goals.len();
    let count = u16::try_from(total)
        .map_err(|_| format!("query_objectives count {total} exceeds u16::MAX"))?;
    let mut w = BinWriter::with_capacity(16 + total * 28);
    w.write_u8(AUTOMAP_BIN_ABI_VERSION);
    w.write_u32(payload.level_id);
    w.write_u8(payload.act);
    w.write_f32(payload.hero_x);
    w.write_f32(payload.hero_y);
    w.write_u16(count);
    for e in &payload.exits {
        w.write_u8(ObjectiveKind::Exit as u8);
        w.write_u16(e.target_level_id.min(u32::from(u16::MAX)) as u16);
        w.write_f32(e.world_x);
        w.write_f32(e.world_y);
        w.write_str(&e.name)?;
    }
    for wp in &payload.waypoints {
        w.write_u8(ObjectiveKind::Waypoint as u8);
        w.write_u16(0);
        w.write_f32(wp.world_x);
        w.write_f32(wp.world_y);
        w.write_str(&wp.name)?;
    }
    for q in &payload.quest_goals {
        w.write_u8(ObjectiveKind::Quest as u8);
        w.write_u16(0);
        w.write_f32(q.world_x);
        w.write_f32(q.world_y);
        w.write_str(&q.name)?;
    }
    Ok(w.into_bytes())
}

/// Decodes a `mod:automap.query_objectives` binary response.
pub fn decode_query_objectives_response(bytes: &[u8]) -> Result<ExtractedObjectives, String> {
    let mut r = BinReader::new(bytes);
    r.read_abi_header()?;
    let _level_id = r.read_u32()?;
    let _act = r.read_u8()?;
    let _hero_x = r.read_f32()?;
    let _hero_y = r.read_f32()?;
    let count = r.read_u16()? as usize;
    r.check_min_bytes(count, 13, "objectives")?;
    let mut out = ExtractedObjectives::default();
    for _ in 0..count {
        let kind = ObjectiveKind::from_bin(r.read_u8()?)?;
        let target_level = u32::from(r.read_u16()?);
        let world_x = r.read_f32()?;
        let world_y = r.read_f32()?;
        let name = r.read_str()?;
        match kind {
            ObjectiveKind::Exit | ObjectiveKind::Portal => out.exits.push(AutomapExit {
                target_level_id: target_level,
                name,
                world_x,
                world_y,
            }),
            ObjectiveKind::Waypoint => out.waypoints.push(AutomapWaypoint {
                name,
                world_x,
                world_y,
            }),
            ObjectiveKind::Quest | ObjectiveKind::Shrine => out.quest_goals.push(AutomapQuestGoal {
                quest: String::new(),
                name,
                world_x,
                world_y,
            }),
        }
    }
    r.finish()?;
    Ok(out)
}

/// Live monster entry stored in act subtiles by `WorldFeed::sync`.
#[derive(Clone, Debug, PartialEq)]
pub struct LiveMonsterEntry {
    pub id: u32,
    pub class_id: u16,
    pub subtile: [f32; 2],
    pub rarity: MonsterRarity,
    pub alive: bool,
    pub name: String,
}

static LIVE_MONSTERS: Mutex<Option<(u64, Arc<Vec<LiveMonsterEntry>>)>> = Mutex::new(None);

/// Canonical act/quest boss `monstats.txt` class IDs (Andariel, Duriel, Radament, Mephisto,
/// Diablo, Summoner, Izual, Blood Raven, Griswold, Hephasto, Nihlathak, Ancients, Baal, Ubers).
pub fn is_boss_monster_class(class_id: u16) -> bool {
    matches!(
        class_id,
        156 // Andariel
        | 211 // Duriel
        | 229 // Radament
        | 242 // Mephisto
        | 243 // Diablo
        | 250 // The Summoner
        | 256 // Izual
        | 267 // Blood Raven
        | 365 // Griswold
        | 409 // Hephasto the Armorer
        | 526 // Nihlathak
        | 540..=542 // Korlic / Madawc / Talic (Ancients)
        | 544 // Baal (Throne)
        | 545 // Baal (Chamber)
        | 570 // Baal Clone
        | 704..=709 // Pandemonium Uber bosses
    )
}

/// Classifies a monster's rarity tier from its `monstats.txt` class ID and `0xAC` unique rank.
pub fn classify_monster_rarity(class_id: u16, rank: Option<MonsterRank>) -> MonsterRarity {
    if is_boss_monster_class(class_id) {
        return MonsterRarity::Boss;
    }
    match rank {
        Some(MonsterRank::SuperUnique) => MonsterRarity::SuperUnique,
        Some(MonsterRank::Unique) => MonsterRarity::Unique,
        Some(MonsterRank::Champion) => MonsterRarity::Champion,
        Some(MonsterRank::Minion) => MonsterRarity::Minion,
        Some(MonsterRank::Normal) | None => MonsterRarity::Normal,
    }
}

/// Publishes live hostile monsters from `WorldFeed::sync` into the automap host snapshot.
/// Fast-paths immediately when no global mod hooks are registered.
pub fn publish_live_monsters(actors: &ActorSync, now_ms: u64) {
    if !d2_mod::has_global_hooks() {
        return;
    }
    let mut entries = Vec::new();
    for a in actors.actors() {
        if a.class.npc || a.class.interact || a.class.pet_presence {
            continue;
        }
        let alive = !a.corpse() && !a.dying() && a.life > 0.0;
        let rarity = classify_monster_rarity(a.class.class.0, a.instance.rank());
        let name = match a.instance.title(&a.class) {
            crate::monsters::MonsterTitle::Class(s)
            | crate::monsters::MonsterTitle::SuperUnique(s)
            | crate::monsters::MonsterTitle::Champion(s)
            | crate::monsters::MonsterTitle::Unique(s) => s.to_owned(),
            crate::monsters::MonsterTitle::Unresolved { class } => {
                class.map(str::to_owned).unwrap_or_else(|| a.class.label.clone())
            }
        };
        entries.push(LiveMonsterEntry {
            id: a.key.id.0,
            class_id: a.class.class.0,
            subtile: a.drawn(now_ms),
            rarity,
            alive,
            name,
        });
    }
    if let Ok(mut slot) = LIVE_MONSTERS.lock() {
        let next_rev = slot.as_ref().map_or(1, |(r, _)| r.wrapping_add(1));
        *slot = Some((next_rev, Arc::new(entries)));
    }
}

/// Clears the live monster snapshot on world reset/act transition.
pub fn clear_live_monsters() {
    if let Ok(mut slot) = LIVE_MONSTERS.lock() {
        let next_rev = slot.as_ref().map_or(1, |(r, _)| r.wrapping_add(1));
        *slot = Some((next_rev, Arc::new(Vec::new())));
    }
}

fn live_monsters_snapshot() -> (u64, Arc<Vec<LiveMonsterEntry>>) {
    LIVE_MONSTERS
        .lock()
        .ok()
        .and_then(|g| g.as_ref().map(|(r, v)| (*r, Arc::clone(v))))
        .unwrap_or_else(|| (0, Arc::new(Vec::new())))
}

/// Human-readable English name for any classic/expansion `levels.txt` ID (1..=136).
pub fn level_name_by_id(id: u32) -> &'static str {
    match id {
        1 => "Rogue Encampment",
        2 => "Blood Moor",
        3 => "Cold Plains",
        4 => "Stony Field",
        5 => "Dark Wood",
        6 => "Black Marsh",
        7 => "Tamoe Highland",
        8 => "Den of Evil",
        9 => "Cave Level 1",
        10 => "Underground Passage Level 1",
        11 => "Hole Level 1",
        12 => "Pit Level 1",
        13 => "Cave Level 2",
        14 => "Underground Passage Level 2",
        15 => "Hole Level 2",
        16 => "Pit Level 2",
        17 => "Burial Grounds",
        18 => "Crypt",
        19 => "Mausoleum",
        20 => "Forgotten Tower",
        21 => "Tower Cellar Level 1",
        22 => "Tower Cellar Level 2",
        23 => "Tower Cellar Level 3",
        24 => "Tower Cellar Level 4",
        25 => "Tower Cellar Level 5",
        26 => "Monastery Gate",
        27 => "Outer Cloister",
        28 => "Barracks",
        29 => "Jail Level 1",
        30 => "Jail Level 2",
        31 => "Jail Level 3",
        32 => "Inner Cloister",
        33 => "Cathedral",
        34 => "Catacombs Level 1",
        35 => "Catacombs Level 2",
        36 => "Catacombs Level 3",
        37 => "Catacombs Level 4",
        38 => "Tristram",
        39 => "The Secret Cow Level",
        40 => "Lut Gholein",
        41 => "Rocky Waste",
        42 => "Dry Hills",
        43 => "Far Oasis",
        44 => "Lost City",
        45 => "Valley of Snakes",
        46 => "Canyon of the Magi",
        47 => "Sewers Level 1",
        48 => "Sewers Level 2",
        49 => "Sewers Level 3",
        50 => "Harem Level 1",
        51 => "Harem Level 2",
        52 => "Palace Cellar Level 1",
        53 => "Palace Cellar Level 2",
        54 => "Palace Cellar Level 3",
        55 => "Stony Tomb Level 1",
        56 => "Halls of the Dead Level 1",
        57 => "Halls of the Dead Level 2",
        58 => "Claw Viper Temple Level 1",
        59 => "Stony Tomb Level 2",
        60 => "Halls of the Dead Level 3",
        61 => "Claw Viper Temple Level 2",
        62 => "Maggot Lair Level 1",
        63 => "Maggot Lair Level 2",
        64 => "Maggot Lair Level 3",
        65 => "Ancient Tunnels",
        66..=72 => "Tal Rasha's Tomb",
        73 => "Tal Rasha's Chamber",
        74 => "Arcane Sanctuary",
        75 => "Kurast Docks",
        76 => "Spider Forest",
        77 => "Great Marsh",
        78 => "Flayer Jungle",
        79 => "Lower Kurast",
        80 => "Kurast Bazaar",
        81 => "Upper Kurast",
        82 => "Kurast Causeway",
        83 => "Travincal",
        84 => "Arachnid Lair",
        85 => "Spider Cavern",
        86 => "Swampy Pit Level 1",
        87 => "Swampy Pit Level 2",
        88 => "Flayer Dungeon Level 1",
        89 => "Flayer Dungeon Level 2",
        90 => "Swampy Pit Level 3",
        91 => "Flayer Dungeon Level 3",
        92 => "Sewers Level 1",
        93 => "Sewers Level 2",
        94 => "Ruined Temple",
        95 => "Disused Fane",
        96 => "Forgotten Reliquary",
        97 => "Forgotten Temple",
        98 => "Ruined Fane",
        99 => "Disused Reliquary",
        100 => "Durance of Hate Level 1",
        101 => "Durance of Hate Level 2",
        102 => "Durance of Hate Level 3",
        103 => "The Pandemonium Fortress",
        104 => "Outer Steppes",
        105 => "Plains of Despair",
        106 => "City of the Damned",
        107 => "River of Flame",
        108 => "Chaos Sanctuary",
        109 => "Harrogath",
        110 => "Bloody Foothills",
        111 => "Frigid Highlands",
        112 => "Arreat Plateau",
        113 => "Crystalline Passage",
        114 => "Frozen River",
        115 => "Glacial Trail",
        116 => "Drifter Cavern",
        117 => "Frozen Tundra",
        118 => "The Ancients' Way",
        119 => "Icy Cellar",
        120 => "Arreat Summit",
        121 => "Nihlathak's Temple",
        122 => "Halls of Anguish",
        123 => "Halls of Pain",
        124 => "Halls of Vaught",
        125 => "Abaddon",
        126 => "Pit of Acheron",
        127 => "Infernal Pit",
        128 => "Worldstone Keep Level 1",
        129 => "Worldstone Keep Level 2",
        130 => "Worldstone Keep Level 3",
        131 => "Throne of Destruction",
        132 => "The Worldstone Chamber",
        133 => "Matron's Den",
        134 => "Forgotten Sands",
        135 => "Furnace of Pain",
        136 => "Uber Tristram",
        _ => "Unknown Area",
    }
}

/// Waypoint `objects.txt` record IDs across Acts I–V.
fn is_waypoint_object_record(rec: i32) -> bool {
    matches!(
        rec,
        119 | 145 | 156 | 157 | 237 | 238 | 288 | 323 | 324 | 398 | 402 | 429 | 494 | 496 | 511 | 539
    )
}

/// Maps a DRLG preset `objects.txt` record ID to a quest objective `(quest_id, display_name)`.
fn quest_goal_for_object_record(level_id: u32, rec: i32) -> Option<(&'static str, &'static str)> {
    match rec {
        17..=21 if level_id == 4 => Some(("search_for_cain", "Cairn Stones")),
        26 if level_id == 38 => Some(("search_for_cain", "Deckard Cain's Gibbet")),
        30 if level_id == 5 => Some(("search_for_cain", "Tree of Inifuss")),
        108 if level_id == 28 => Some(("tools_of_the_trade", "Horadric Malus")),
        355 if level_id == 49 => Some(("radaments_lair", "Radament / Skill Chest")),
        354 if level_id == 60 => Some(("horadric_staff", "Horadric Cube Chest")),
        356 if level_id == 64 => Some(("horadric_staff", "Staff of Kings Chest")),
        149 if level_id == 61 => Some(("tainted_sun", "Altar of the Tainted Sun")),
        357 if level_id == 74 => Some(("arcane_sanctuary", "Horazon's Journal (Summoner)")),
        152 if (66..=72).contains(&level_id) => Some(("seven_tombs", "Horadric Orifice (Duriel)")),
        252 if level_id == 78 => Some(("blade_of_the_old_religion", "Gidbinn Altar")),
        407 if level_id == 85 => Some(("khalims_will", "Khalim's Eye Chest")),
        406 if level_id == 91 => Some(("khalims_will", "Khalim's Brain Chest")),
        405 if level_id == 93 => Some(("khalims_will", "Khalim's Heart Chest")),
        367 if level_id == 92 => Some(("khalims_will", "Sewer Lever")),
        193 if level_id == 94 => Some(("lam_esens_tome", "Lam Esen's Tome")),
        404 if level_id == 83 => Some(("blackened_temple", "Compelling Orb (Travincal)")),
        342 if level_id == 102 => Some(("the_guardian", "Durance Red Portal (Mephisto)")),
        376 if level_id == 107 => Some(("hellforge", "Hellforge")),
        392..=396 if level_id == 108 => Some(("terrors_end", "Chaos Seal")),
        473 if level_id == 111 => Some(("rescue_on_mount_arreat", "Barbarian Captives")),
        460 if level_id == 114 => Some(("prison_of_ice", "Frozen Anya")),
        546 if level_id == 120 => Some(("rite_of_passage", "Altar of the Heavens (Ancients)")),
        563 if level_id == 131 => Some(("eve_of_destruction", "Worldstone Chamber (Baal)")),
        _ => None,
    }
}

/// Maps a static automap object cel (`objects.txt` AutoMap column) to a quest goal when
/// `preset_units` was not populated.
fn quest_goal_for_cel(level_id: u32, cel: u16) -> Option<(&'static str, &'static str)> {
    match cel {
        314 if level_id == 4 => Some(("search_for_cain", "Cairn Stones")),
        313 if level_id == 5 => Some(("search_for_cain", "Tree of Inifuss")),
        316 if level_id == 28 => Some(("tools_of_the_trade", "Horadric Malus")),
        318 if level_id == 60 => Some(("horadric_staff", "Horadric Cube")),
        318 if level_id == 64 => Some(("horadric_staff", "Staff of Kings")),
        427 if level_id == 74 => Some(("arcane_sanctuary", "The Summoner")),
        315 if level_id == 78 => Some(("blade_of_the_old_religion", "Gidbinn")),
        304 if level_id == 92 => Some(("khalims_will", "Sewer Lever")),
        427 if level_id == 94 => Some(("lam_esens_tome", "Lam Esen's Tome")),
        305 if level_id == 83 => Some(("blackened_temple", "Compelling Orb")),
        306 if level_id == 108 => Some(("terrors_end", "Chaos Seal")),
        1468 if level_id == 114 => Some(("prison_of_ice", "Frozen Anya")),
        1467 if level_id == 120 => Some(("rite_of_passage", "Altar of the Heavens")),
        _ => None,
    }
}

/// Preferred next-level quest descent target when standing inside a multi-floor quest dungeon or
/// outdoor zone leading straight to a quest dungeon.
fn quest_target_exit_for_level(level_id: u32) -> Option<(u32, &'static str, &'static str)> {
    match level_id {
        2 => Some((8, "den_of_evil", "Den of Evil Entrance")),
        3 => Some((17, "sisters_burial_grounds", "Burial Grounds")),
        6 => Some((20, "forgotten_tower", "Forgotten Tower")),
        20 => Some((21, "forgotten_tower", "Tower Cellar Level 1")),
        21 => Some((22, "forgotten_tower", "Tower Cellar Level 2")),
        22 => Some((23, "forgotten_tower", "Tower Cellar Level 3")),
        23 => Some((24, "forgotten_tower", "Tower Cellar Level 4")),
        24 => Some((25, "forgotten_tower", "Countess (Tower Level 5)")),
        34 => Some((35, "sisters_to_the_slaughter", "Catacombs Level 2")),
        35 => Some((36, "sisters_to_the_slaughter", "Catacombs Level 3")),
        36 => Some((37, "sisters_to_the_slaughter", "Andariel (Catacombs Level 4)")),
        47 => Some((48, "radaments_lair", "Sewers Level 2")),
        48 => Some((49, "radaments_lair", "Radament (Sewers Level 3)")),
        56 => Some((57, "horadric_staff", "Halls of the Dead Level 2")),
        57 => Some((60, "horadric_staff", "Halls of the Dead Level 3")),
        58 => Some((61, "tainted_sun", "Claw Viper Temple Level 2")),
        62 => Some((63, "horadric_staff", "Maggot Lair Level 2")),
        63 => Some((64, "horadric_staff", "Maggot Lair Level 3")),
        100 => Some((101, "the_guardian", "Durance of Hate Level 2")),
        101 => Some((102, "the_guardian", "Mephisto (Durance Level 3)")),
        121 => Some((122, "betrayal_of_harrogath", "Halls of Anguish")),
        122 => Some((123, "betrayal_of_harrogath", "Halls of Pain")),
        123 => Some((124, "betrayal_of_harrogath", "Nihlathak (Halls of Vaught)")),
        128 => Some((129, "eve_of_destruction", "Worldstone Keep Level 2")),
        129 => Some((130, "eve_of_destruction", "Worldstone Keep Level 3")),
        130 => Some((131, "eve_of_destruction", "Throne of Destruction (Baal)")),
        _ => None,
    }
}

/// Extracted DRLG objectives for one level in plan-local HD coordinates.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ExtractedObjectives {
    pub exits: Vec<AutomapExit>,
    pub waypoints: Vec<AutomapWaypoint>,
    pub quest_goals: Vec<AutomapQuestGoal>,
}

fn push_unique_point<T>(
    list: &mut Vec<T>,
    x: f32,
    y: f32,
    min_dist_hd: f32,
    coords: impl Fn(&T) -> (f32, f32),
    same_key: impl Fn(&T) -> bool,
    item: T,
) {
    let min_d2 = min_dist_hd * min_dist_hd;
    if list.iter().any(|existing| {
        if !same_key(existing) {
            return false;
        }
        let (ex, ey) = coords(existing);
        let dx = ex - x;
        let dy = ey - y;
        dx * dx + dy * dy <= min_d2
    }) {
        return;
    }
    list.push(item);
}

/// Extracts level exits/warps, waypoints, and DRLG quest goals for `current_level` in plan-local
/// HD coordinates from `AutomapGrid` and (when available) the active `MapPlan`.
pub fn extract_objectives(
    grid: &AutomapGrid,
    plan: Option<&MapPlan>,
    current_level: u32,
) -> ExtractedObjectives {
    let mut out = ExtractedObjectives::default();
    let cur_i32 = current_level as i32;

    // 1. Exits from AutomapGrid links + room warp flags (and single-level plan.vis fallback).
    let links_for_level: Option<([i32; 8], [i32; 8])> = grid
        .links
        .get(&cur_i32)
        .copied()
        .or_else(|| plan.filter(|p| u32::from(p.level) == current_level).map(|p| (p.vis, [-1; 8])));

    if let Some((vis, warp)) = links_for_level {
        let mut slot_accum: HashMap<(usize, u32), ([f64; 2], usize)> = HashMap::new();
        for room in grid.rooms.iter().filter(|r| r.level == cur_i32) {
            if room.warp & WARP_MASK == 0 {
                continue;
            }
            let cx = (room.rect[0] as f64 + room.rect[2] as f64 * 0.5) * f64::from(HD_PER_TILE);
            let cy = (room.rect[1] as f64 + room.rect[3] as f64 * 0.5) * f64::from(HD_PER_TILE);
            for k in 0..8 {
                if room.warp & (0x10 << k) == 0 || vis[k] <= 0 || vis[k] == cur_i32 {
                    continue;
                }
                let target = vis[k] as u32;
                if warp[k] == -1 {
                    let entry = slot_accum.entry((k, target)).or_insert(([0.0, 0.0], 0));
                    entry.0[0] += cx;
                    entry.0[1] += cy;
                    entry.1 += 1;
                } else {
                    push_unique_point(
                        &mut out.exits,
                        cx as f32,
                        cy as f32,
                        20.0,
                        |e| (e.world_x, e.world_y),
                        |e| e.target_level_id == target,
                        AutomapExit {
                            target_level_id: target,
                            name: level_name_by_id(target).to_owned(),
                            world_x: cx as f32,
                            world_y: cy as f32,
                        },
                    );
                }
            }
        }
        let mut outdoor: Vec<_> = slot_accum.into_iter().collect();
        outdoor.sort_by_key(|((slot, target), _)| (*slot, *target));
        for ((_, target), ([sx, sy], count)) in outdoor {
            if count == 0 {
                continue;
            }
            let x = (sx / count as f64) as f32;
            let y = (sy / count as f64) as f32;
            push_unique_point(
                &mut out.exits,
                x,
                y,
                25.0,
                |e| (e.world_x, e.world_y),
                |e| e.target_level_id == target,
                AutomapExit {
                    target_level_id: target,
                    name: level_name_by_id(target).to_owned(),
                    world_x: x,
                    world_y: y,
                },
            );
        }
    }

    // 2. Waypoints & quest objects from AutomapGrid static object cells in current_level.
    for room in grid.rooms.iter().filter(|r| r.level == cur_i32) {
        for cell in &grid.cells[room.cells.start as usize..room.cells.end as usize] {
            if cell.kind != KIND_OBJECT || cell.n == 0 {
                continue;
            }
            let cel = cell.cands[0];
            let wx = cell.tile[0] * HD_PER_TILE;
            let wy = cell.tile[1] * HD_PER_TILE;
            if cel == 307 {
                push_unique_point(
                    &mut out.waypoints,
                    wx,
                    wy,
                    18.0,
                    |w| (w.world_x, w.world_y),
                    |_| true,
                    AutomapWaypoint {
                        name: format!("{} Waypoint", level_name_by_id(current_level)),
                        world_x: wx,
                        world_y: wy,
                    },
                );
            } else if let Some((quest, name)) = quest_goal_for_cel(current_level, cel) {
                push_unique_point(
                    &mut out.quest_goals,
                    wx,
                    wy,
                    22.0,
                    |q| (q.world_x, q.world_y),
                    |q| q.name == name,
                    AutomapQuestGoal {
                        quest: quest.to_owned(),
                        name: name.to_owned(),
                        world_x: wx,
                        world_y: wy,
                    },
                );
            }
        }
    }

    // 3. Preset units from the active MapPlan (catches waypoints/quest objects whose AutoMap cel is 0).
    if let Some(plan) = plan {
        for unit in plan.preset_units.iter().filter(|u| u.unit_type == 2) {
            let tx = (unit.subtile[0] as f32 / 5.0).floor() as i32;
            let ty = (unit.subtile[1] as f32 / 5.0).floor() as i32;
            let unit_level = grid
                .room_at(tx, ty)
                .map(|r| grid.rooms[r as usize].level)
                .unwrap_or(i32::from(plan.level));
            if unit_level != cur_i32 {
                continue;
            }
            let wx = unit.hd[0] as f32;
            let wy = unit.hd[1] as f32;
            let Some(rec) = unit.objects_record else { continue };
            if is_waypoint_object_record(rec) {
                push_unique_point(
                    &mut out.waypoints,
                    wx,
                    wy,
                    18.0,
                    |w| (w.world_x, w.world_y),
                    |_| true,
                    AutomapWaypoint {
                        name: format!("{} Waypoint", level_name_by_id(current_level)),
                        world_x: wx,
                        world_y: wy,
                    },
                );
            } else if let Some((quest, name)) = quest_goal_for_object_record(current_level, rec) {
                push_unique_point(
                    &mut out.quest_goals,
                    wx,
                    wy,
                    22.0,
                    |q| (q.world_x, q.world_y),
                    |q| q.name == name,
                    AutomapQuestGoal {
                        quest: quest.to_owned(),
                        name: name.to_owned(),
                        world_x: wx,
                        world_y: wy,
                    },
                );
            }
        }
    }

    // 4. Promote quest-relevant dungeon exits (e.g. Blood Moor -> Den of Evil, Catacombs 1->2->3->4,
    //    Forgotten Tower 1..5, Sewers 1..3, Maggot Lair 1..3, Durance 1..3, Halls of Pain/Vaught, WSK 1..3)
    //    into explicit quest goals if no deeper in-level quest object was already found.
    if let Some((target_id, quest, label)) = quest_target_exit_for_level(current_level) {
        if let Some(exit) = out.exits.iter().find(|e| e.target_level_id == target_id).cloned() {
            push_unique_point(
                &mut out.quest_goals,
                exit.world_x,
                exit.world_y,
                22.0,
                |q| (q.world_x, q.world_y),
                |q| q.quest == quest,
                AutomapQuestGoal {
                    quest: quest.to_owned(),
                    name: label.to_owned(),
                    world_x: exit.world_x,
                    world_y: exit.world_y,
                },
            );
        }
    }

    // 5. Boss / finale chamber fallback when standing inside a dedicated boss level without an object marker
    //    (Den of Evil, Burial Grounds, Countess Tower 5, Catacombs 4, Izual, Shenk, Halls of Vaught).
    if out.quest_goals.is_empty() {
        let boss_goal: Option<(&'static str, &'static str)> = match current_level {
            8 => Some(("den_of_evil", "Den of Evil")),
            17 => Some(("sisters_burial_grounds", "Blood Raven")),
            25 => Some(("forgotten_tower", "The Countess")),
            37 => Some(("sisters_to_the_slaughter", "Andariel")),
            73 => Some(("seven_tombs", "Duriel")),
            105 => Some(("fallen_angel", "Izual")),
            110 => Some(("siege_on_harrogath", "Shenk the Overseer")),
            124 => Some(("betrayal_of_harrogath", "Nihlathak")),
            132 => Some(("eve_of_destruction", "Baal")),
            _ => None,
        };
        if let Some((quest, name)) = boss_goal {
            let level_rooms: Vec<_> = grid.rooms.iter().filter(|r| r.level == cur_i32).collect();
            if !level_rooms.is_empty() {
                let (mut sx, mut sy) = (0.0f64, 0.0f64);
                for r in &level_rooms {
                    sx += (r.rect[0] as f64 + r.rect[2] as f64 * 0.5) * f64::from(HD_PER_TILE);
                    sy += (r.rect[1] as f64 + r.rect[3] as f64 * 0.5) * f64::from(HD_PER_TILE);
                }
                let n = level_rooms.len() as f64;
                out.quest_goals.push(AutomapQuestGoal {
                    quest: quest.to_owned(),
                    name: name.to_owned(),
                    world_x: (sx / n) as f32,
                    world_y: (sy / n) as f32,
                });
            }
        }
    }

    out
}

// ---------------------------------------------------------------------------
// 8-directional A* collision-grid pathfinding + path simplification
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Eq, PartialEq)]
struct AStarNode {
    f_score: u32,
    g_score: u32,
    cell: (i32, i32),
}

impl Ord for AStarNode {
    fn cmp(&self, other: &Self) -> CmpOrdering {
        other
            .f_score
            .cmp(&self.f_score)
            .then_with(|| other.g_score.cmp(&self.g_score))
            .then_with(|| self.cell.cmp(&other.cell))
    }
}

impl PartialOrd for AStarNode {
    fn partial_cmp(&self, other: &Self) -> Option<CmpOrdering> {
        Some(self.cmp(other))
    }
}

fn cell_passable(grid: &CollisionGrid, x: i32, z: i32) -> bool {
    if x < 0 || z < 0 || x >= grid.width as i32 || z >= grid.height as i32 {
        return false;
    }
    let idx = z as usize * grid.width as usize + x as usize;
    grid.known.get(idx).copied().unwrap_or(0) != 0
        && (grid.flags.get(idx).copied().unwrap_or(u16::MAX) & PATH_BLOCK_MASK) == 0
}

fn snap_to_passable(grid: &CollisionGrid, origin: (i32, i32), max_radius: i32) -> Option<(i32, i32)> {
    if cell_passable(grid, origin.0, origin.1) {
        return Some(origin);
    }
    for r in 1..=max_radius {
        let mut best: Option<(i32, (i32, i32))> = None;
        for dz in -r..=r {
            for dx in -r..=r {
                if dx.abs().max(dz.abs()) != r {
                    continue;
                }
                let cx = origin.0 + dx;
                let cz = origin.1 + dz;
                if cell_passable(grid, cx, cz) {
                    let d2 = dx * dx + dz * dz;
                    if best.is_none_or(|(bd, _)| d2 < bd) {
                        best = Some((d2, (cx, cz)));
                    }
                }
            }
        }
        if let Some((_, cell)) = best {
            return Some(cell);
        }
    }
    None
}

fn octile_heuristic(a: (i32, i32), b: (i32, i32)) -> u32 {
    let dx = (a.0 - b.0).unsigned_abs();
    let dz = (a.1 - b.1).unsigned_abs();
    let lo = dx.min(dz);
    let hi = dx.max(dz);
    lo * 14 + (hi - lo) * 10
}

/// Runs 8-directional A* over `grid` (plan-local HD coordinates -> subtile cells at `CELL_HD_UNITS`)
/// and returns a simplified walkable polyline in plan-local HD coordinates.
pub fn find_path_on_grid(
    grid: &CollisionGrid,
    from_hd: [f32; 2],
    to_hd: [f32; 2],
    max_nodes: usize,
) -> Vec<[f32; 2]> {
    if !from_hd.iter().chain(to_hd.iter()).all(|v| v.is_finite()) || grid.width == 0 || grid.height == 0 {
        return Vec::new();
    }
    let raw_start = (
        (from_hd[0] / CELL_HD_UNITS).floor() as i32,
        (from_hd[1] / CELL_HD_UNITS).floor() as i32,
    );
    let raw_goal = (
        (to_hd[0] / CELL_HD_UNITS).floor() as i32,
        (to_hd[1] / CELL_HD_UNITS).floor() as i32,
    );
    let Some(start_cell) = snap_to_passable(grid, raw_start, 8) else {
        return Vec::new();
    };
    let Some(goal_cell) = snap_to_passable(grid, raw_goal, 12) else {
        return Vec::new();
    };
    if start_cell == goal_cell {
        return vec![from_hd, to_hd];
    }

    let span = (goal_cell.0 - start_cell.0)
        .abs()
        .max((goal_cell.1 - start_cell.1).abs());
    let stride: i32 = if span <= 120 {
        1
    } else if span <= 320 {
        2
    } else {
        3
    };

    let align = |c: (i32, i32)| -> (i32, i32) {
        if stride == 1 {
            c
        } else {
            (c.0.div_euclid(stride) * stride, c.1.div_euclid(stride) * stride)
        }
    };

    let start = align(start_cell);
    let goal = align(goal_cell);

    let step_passable = |from: (i32, i32), dx: i32, dz: i32| -> bool {
        let nx = from.0 + dx * stride;
        let nz = from.1 + dz * stride;
        if !cell_passable(grid, nx, nz) {
            return false;
        }
        if dx != 0 && dz != 0 {
            // Prevent diagonal corner cutting across wall corners.
            if !cell_passable(grid, from.0 + dx * stride, from.1)
                || !cell_passable(grid, from.0, from.1 + dz * stride)
            {
                return false;
            }
        }
        for s in 1..stride {
            let mx = from.0 + dx * s;
            let mz = from.1 + dz * s;
            if !cell_passable(grid, mx, mz) {
                return false;
            }
        }
        true
    };

    let budget = max_nodes.clamp(256, 65_536);
    let mut open = BinaryHeap::new();
    let mut g_best: HashMap<(i32, i32), u32> = HashMap::new();
    let mut came_from: HashMap<(i32, i32), (i32, i32)> = HashMap::new();
    g_best.insert(start, 0);
    open.push(AStarNode {
        f_score: octile_heuristic(start, goal),
        g_score: 0,
        cell: start,
    });

    const DIRS: [(i32, i32, u32); 8] = [
        (1, 0, 10),
        (-1, 0, 10),
        (0, 1, 10),
        (0, -1, 10),
        (1, 1, 14),
        (1, -1, 14),
        (-1, 1, 14),
        (-1, -1, 14),
    ];

    let mut expanded = 0usize;
    let mut reached = None;
    let mut closest = (octile_heuristic(start, goal), start);

    while let Some(cur) = open.pop() {
        if cur.cell == goal
            || (cur.cell.0 - goal.0).abs() <= stride && (cur.cell.1 - goal.1).abs() <= stride
        {
            reached = Some(cur.cell);
            break;
        }
        if cur.g_score > g_best.get(&cur.cell).copied().unwrap_or(u32::MAX) {
            continue;
        }
        expanded += 1;
        if expanded >= budget {
            break;
        }
        for (dx, dz, step_cost) in DIRS {
            if !step_passable(cur.cell, dx, dz) {
                continue;
            }
            let next = (cur.cell.0 + dx * stride, cur.cell.1 + dz * stride);
            let tentative_g = cur.g_score.saturating_add(step_cost * stride as u32);
            if tentative_g < g_best.get(&next).copied().unwrap_or(u32::MAX) {
                g_best.insert(next, tentative_g);
                came_from.insert(next, cur.cell);
                let h = octile_heuristic(next, goal);
                if h < closest.0 {
                    closest = (h, next);
                }
                open.push(AStarNode {
                    f_score: tentative_g.saturating_add(h),
                    g_score: tentative_g,
                    cell: next,
                });
            }
        }
    }

    let end_node = match reached {
        Some(node) => node,
        None => {
            if closest.1 == start {
                return Vec::new();
            }
            closest.1
        }
    };

    let mut cells = vec![end_node];
    let mut trace = end_node;
    while let Some(&prev) = came_from.get(&trace) {
        cells.push(prev);
        if prev == start {
            break;
        }
        trace = prev;
    }
    cells.reverse();

    let mut points: Vec<[f32; 2]> = Vec::with_capacity(cells.len() + 2);
    points.push(from_hd);
    for (cx, cz) in cells {
        points.push([
            (cx as f32 + 0.5) * CELL_HD_UNITS,
            (cz as f32 + 0.5) * CELL_HD_UNITS,
        ]);
    }
    if reached.is_some() {
        points.push(to_hd);
    }
    simplify_polyline(points, 1.5)
}

/// Room-graph BFS fallback pathfinder over `AutomapGrid` rooms when the static `CollisionGrid`
/// is not yet resident.
pub fn find_path_on_rooms(
    grid: &AutomapGrid,
    current_level: i32,
    from_hd: [f32; 2],
    to_hd: [f32; 2],
) -> Vec<[f32; 2]> {
    let rooms: Vec<usize> = grid
        .rooms
        .iter()
        .enumerate()
        .filter(|(_, r)| r.level == current_level)
        .map(|(i, _)| i)
        .collect();
    if rooms.is_empty() {
        return Vec::new();
    }
    let nearest_room = |hd: [f32; 2]| -> Option<usize> {
        let tx = hd[0] / HD_PER_TILE;
        let ty = hd[1] / HD_PER_TILE;
        rooms
            .iter()
            .copied()
            .min_by(|&a, &b| {
                let da = room_dist2(&grid.rooms[a].rect, tx, ty);
                let db = room_dist2(&grid.rooms[b].rect, tx, ty);
                da.total_cmp(&db)
            })
    };
    let (Some(start), Some(goal)) = (nearest_room(from_hd), nearest_room(to_hd)) else {
        return Vec::new();
    };
    if start == goal {
        return vec![from_hd, to_hd];
    }
    let mut prev: HashMap<usize, usize> = HashMap::new();
    let mut q = VecDeque::from([start]);
    prev.insert(start, start);
    while let Some(u) = q.pop_front() {
        if u == goal {
            break;
        }
        let ru = grid.rooms[u].rect;
        for &v in &rooms {
            if prev.contains_key(&v) {
                continue;
            }
            let rv = grid.rooms[v].rect;
            let ox = ru[0].max(rv[0]) < (ru[0] + ru[2]).min(rv[0] + rv[2]);
            let oy = ru[1].max(rv[1]) < (ru[1] + ru[3]).min(rv[1] + rv[3]);
            let tx = ru[0] + ru[2] == rv[0] || rv[0] + rv[2] == ru[0];
            let ty = ru[1] + ru[3] == rv[1] || rv[1] + rv[3] == ru[1];
            if (tx && oy) || (ty && ox) {
                prev.insert(v, u);
                q.push_back(v);
            }
        }
    }
    if !prev.contains_key(&goal) {
        return Vec::new();
    }
    let mut chain = vec![goal];
    let mut cur = goal;
    while cur != start {
        cur = prev[&cur];
        chain.push(cur);
    }
    chain.reverse();
    let mut pts = Vec::with_capacity(chain.len() + 2);
    pts.push(from_hd);
    for &idx in &chain[1..chain.len().saturating_sub(1)] {
        let r = grid.rooms[idx].rect;
        pts.push([
            (r[0] as f32 + r[2] as f32 * 0.5) * HD_PER_TILE,
            (r[1] as f32 + r[3] as f32 * 0.5) * HD_PER_TILE,
        ]);
    }
    pts.push(to_hd);
    simplify_polyline(pts, 1.0)
}

fn room_dist2(r: &[i32; 4], tx: f32, ty: f32) -> f32 {
    let cx = tx.clamp(r[0] as f32, (r[0] + r[2]) as f32);
    let cy = ty.clamp(r[1] as f32, (r[1] + r[3]) as f32);
    let dx = tx - cx;
    let dy = ty - cy;
    dx * dx + dy * dy
}

fn simplify_polyline(points: Vec<[f32; 2]>, min_deviation: f32) -> Vec<[f32; 2]> {
    if points.len() <= 2 {
        return points;
    }
    let mut out = Vec::with_capacity(points.len());
    out.push(points[0]);
    for i in 1..points.len() - 1 {
        let a = *out.last().unwrap();
        let b = points[i];
        let c = points[i + 1];
        let abx = b[0] - a[0];
        let aby = b[1] - a[1];
        if abx.hypot(aby) < 0.5 {
            continue;
        }
        let acx = c[0] - a[0];
        let acy = c[1] - a[1];
        let ac_len = acx.hypot(acy);
        let perp = if ac_len > 1e-4 {
            (abx * acy - aby * acx).abs() / ac_len
        } else {
            abx.hypot(aby)
        };
        if perp >= min_deviation {
            out.push(b);
        }
    }
    let last = *points.last().unwrap();
    if out.last().is_none_or(|p| (p[0] - last[0]).hypot(p[1] - last[1]) > 0.25) {
        out.push(last);
    }
    out
}

fn downsample_path_points(points: Vec<[f32; 2]>, max_points: usize) -> Vec<[f32; 2]> {
    if max_points < 2 || points.len() <= max_points {
        return points;
    }
    let n = points.len();
    let interior = max_points - 2;
    let mut out = Vec::with_capacity(max_points);
    out.push(points[0]);
    for k in 1..=interior {
        out.push(points[(k * (n - 1)) / (interior + 1)]);
    }
    out.push(points[n - 1]);
    out
}

// ---------------------------------------------------------------------------
// Host service registration & frame dispatch bridge
// ---------------------------------------------------------------------------

/// Active world context consulted by synchronous `"mod:automap.*"` host calls during
/// `"automap.overlay"` dispatch.
#[derive(Clone, Default)]
pub struct AutomapHostContext {
    pub snapshot: AutomapOverlayPayload,
    pub collision: Option<Arc<CollisionGrid>>,
    pub rooms_fallback: Option<Arc<AutomapGrid>>,
    pub reveal_all: bool,
    /// Indices into `rooms_fallback.rooms` the automap reveal has explored (fed per frame by the caller).
    pub revealed_rooms: HashSet<u32>,
}

/// Registers the generic `"mod:automap.*"` synchronous binary host services onto `hooks`,
/// backed by `context`. Safe to call on an isolated test `HookRegistry` or on `global_hooks()`.
pub fn register_host_services(
    hooks: &HookRegistry,
    context: Arc<Mutex<AutomapHostContext>>,
) {
    if hooks.plugin_hook_count(HOST_SERVICE_PLUGIN_ID) > 0 {
        return;
    }

    // 1. Toggle full-level reveal: "mod:automap.set_reveal_all"
    //    Req:  [abi_ver=1][enabled: u8 (0|1)]
    //    Resp: [abi_ver=1][ok: u8 (1)]
    let ctx_reveal = Arc::clone(&context);
    hooks.register_serialized(
        SERVICE_SET_REVEAL_ALL,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            let enabled = decode_set_reveal_all_request(bytes)?;
            {
                let mut guard = ctx_reveal.lock().unwrap_or_else(|e| e.into_inner());
                guard.reveal_all = enabled;
            }
            Ok(SerializedHookOutcome::Mutated {
                payload_json: encode_set_reveal_all_response(true),
                flow: HookFlow::Continue,
            })
        },
    );

    // 2. Collision-grid A* pathfinding: "mod:automap.find_path"
    //    Req:  [abi_ver=1][from_x: f32 LE][from_y: f32 LE][to_x: f32 LE][to_y: f32 LE][max_points: u16 LE]
    //    Resp: [abi_ver=1][found: u8 (0|1)][point_count: u16 LE] × [x: f32 LE][y: f32 LE]
    let ctx_path = Arc::clone(&context);
    hooks.register_serialized(
        SERVICE_FIND_PATH,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            let req = decode_find_path_request(bytes)?;
            let guard = ctx_path.lock().unwrap_or_else(|e| e.into_inner());
            let mut pts = if let Some(grid) = guard.collision.as_deref() {
                find_path_on_grid(grid, [req.from_x, req.from_y], [req.to_x, req.to_y], 16_384)
            } else {
                Vec::new()
            };
            if pts.is_empty() {
                if let Some(map) = guard.rooms_fallback.as_deref() {
                    pts = find_path_on_rooms(
                        map,
                        guard.snapshot.level_id as i32,
                        [req.from_x, req.from_y],
                        [req.to_x, req.to_y],
                    );
                }
            }
            drop(guard);
            if req.max_points >= 2 && pts.len() > usize::from(req.max_points) {
                pts = downsample_path_points(pts, usize::from(req.max_points));
            }
            let found = pts.len() >= 2;
            let resp = if found {
                encode_find_path_response(true, &pts)?
            } else {
                encode_find_path_response(false, &[])?
            };
            Ok(SerializedHookOutcome::Mutated {
                payload_json: resp,
                flow: HookFlow::Continue,
            })
        },
    );

    // 3. Full binary world snapshot query: "mod:automap.query_world"
    let ctx_world = Arc::clone(&context);
    hooks.register_serialized(
        SERVICE_QUERY_WORLD,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            decode_empty_query_request(bytes)?;
            let guard = ctx_world.lock().unwrap_or_else(|e| e.into_inner());
            let resp = encode_overlay_request(&guard.snapshot)?;
            Ok(SerializedHookOutcome::Mutated {
                payload_json: resp,
                flow: HookFlow::Continue,
            })
        },
    );

    // 4. Live monster list query: "mod:automap.query_monsters"
    let ctx_mon = Arc::clone(&context);
    hooks.register_serialized(
        SERVICE_QUERY_MONSTERS,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            decode_empty_query_request(bytes)?;
            let guard = ctx_mon.lock().unwrap_or_else(|e| e.into_inner());
            let resp =
                encode_query_monsters_response(guard.snapshot.level_id, &guard.snapshot.monsters)?;
            Ok(SerializedHookOutcome::Mutated {
                payload_json: resp,
                flow: HookFlow::Continue,
            })
        },
    );

    // 5. Exits, waypoints & quest goals query: "mod:automap.query_objectives"
    let ctx_obj = Arc::clone(&context);
    hooks.register_serialized(
        SERVICE_QUERY_OBJECTIVES,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            decode_empty_query_request(bytes)?;
            let guard = ctx_obj.lock().unwrap_or_else(|e| e.into_inner());
            let resp = encode_query_objectives_response(&guard.snapshot)?;
            Ok(SerializedHookOutcome::Mutated {
                payload_json: resp,
                flow: HookFlow::Continue,
            })
        },
    );

    // 6. Explored/total room counts of the current level: "mod:automap.query_explored"
    //    Req:  [abi_ver=1]
    //    Resp: [abi_ver=1][level_id: u32 LE][explored: u32 LE][total: u32 LE]
    let ctx_explored = Arc::clone(&context);
    hooks.register_serialized(
        SERVICE_QUERY_EXPLORED,
        HOST_SERVICE_PLUGIN_ID,
        Phase::Replace,
        0,
        move |bytes| {
            decode_empty_query_request(bytes)?;
            let guard = ctx_explored.lock().unwrap_or_else(|e| e.into_inner());
            let level_id = guard.snapshot.level_id;
            let (explored, total) =
                count_explored_rooms(guard.rooms_fallback.as_deref(), level_id, &guard.revealed_rooms);
            drop(guard);
            Ok(SerializedHookOutcome::Mutated {
                payload_json: encode_query_explored_response(level_id, explored, total),
                flow: HookFlow::Continue,
            })
        },
    );
}

/// Dispatches `"automap.overlay"` once over the mandatory LE binary ABI against an explicit
/// `HookRegistry` and `AutomapHostContext`, returning both the decoded overlay commands and the
/// full [`DispatchReport`] (including any binary ABI/version errors).
pub fn dispatch_overlay_report_with(
    hooks: &HookRegistry,
    context: Arc<Mutex<AutomapHostContext>>,
    payload: &AutomapOverlayPayload,
) -> (AutomapOverlayCommands, DispatchReport) {
    if !hooks.has_hooks(HOOK_AUTOMAP_OVERLAY) {
        if let Ok(mut guard) = context.lock() {
            guard.reveal_all = false;
        }
        return (AutomapOverlayCommands::default(), DispatchReport::unchanged());
    }
    register_host_services(hooks, Arc::clone(&context));
    {
        let mut guard = context.lock().unwrap_or_else(|e| e.into_inner());
        guard.snapshot = payload.clone();
    }
    let request_bytes = match encode_overlay_request(payload) {
        Ok(b) => b,
        Err(err) => {
            let mut report = DispatchReport::default();
            report.errors.push(HookDispatchError {
                hook_id: HOOK_AUTOMAP_OVERLAY.to_owned(),
                plugin_id: PluginId::from(HOST_SERVICE_PLUGIN_ID),
                handle: HookHandle::from_raw(1).unwrap(),
                message: err,
            });
            return (AutomapOverlayCommands::default(), report);
        }
    };
    let mut wire_bytes = request_bytes.clone();
    let mut report = hooks.dispatch_serialized(HOOK_AUTOMAP_OVERLAY, &mut wire_bytes);
    let reveal_override = context
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .reveal_all;

    if wire_bytes == request_bytes {
        return (
            AutomapOverlayCommands {
                reveal_map: reveal_override,
                ..AutomapOverlayCommands::default()
            },
            report,
        );
    }

    match decode_overlay_response(&wire_bytes, [payload.hero_x, payload.hero_y]) {
        Ok(mut cmds) => {
            cmds.reveal_map |= reveal_override;
            (cmds, report)
        }
        Err(err) => {
            report.errors.push(HookDispatchError {
                hook_id: HOOK_AUTOMAP_OVERLAY.to_owned(),
                plugin_id: PluginId::from(HOST_SERVICE_PLUGIN_ID),
                handle: HookHandle::from_raw(1).unwrap(),
                message: format!("invalid automap.overlay binary response: {err}"),
            });
            (
                AutomapOverlayCommands {
                    reveal_map: reveal_override,
                    ..AutomapOverlayCommands::default()
                },
                report,
            )
        }
    }
}

/// Dispatches `"automap.overlay"` once against an explicit `HookRegistry` and `AutomapHostContext`.
pub fn dispatch_overlay_with(
    hooks: &HookRegistry,
    context: Arc<Mutex<AutomapHostContext>>,
    payload: AutomapOverlayPayload,
) -> AutomapOverlayCommands {
    let (cmds, report) = dispatch_overlay_report_with(hooks, context, &payload);
    if !report.errors.is_empty() {
        crate::mods::record_dispatch_errors(&report);
    }
    cmds
}

/// Per-automap-session bridge caching the latest Wasm overlay output and re-dispatching only when
/// level, hero tile, live monsters, or the throttle window changes.
pub struct AutomapWasmBridge {
    context: Arc<Mutex<AutomapHostContext>>,
    cached_level: Option<u32>,
    cached_objectives: ExtractedObjectives,
    cached_hero_tile: Option<[i32; 2]>,
    cached_monster_rev: u64,
    last_dispatch: Option<Instant>,
    cached_commands: AutomapOverlayCommands,
}

impl Default for AutomapWasmBridge {
    fn default() -> Self {
        Self {
            context: Arc::new(Mutex::new(AutomapHostContext::default())),
            cached_level: None,
            cached_objectives: ExtractedObjectives::default(),
            cached_hero_tile: None,
            cached_monster_rev: 0,
            last_dispatch: None,
            cached_commands: AutomapOverlayCommands::default(),
        }
    }
}

impl AutomapWasmBridge {
    pub fn reset(&mut self) {
        self.cached_level = None;
        self.cached_objectives = ExtractedObjectives::default();
        self.cached_hero_tile = None;
        self.cached_monster_rev = 0;
        self.last_dispatch = None;
        self.cached_commands = AutomapOverlayCommands::default();
        self.context.lock().unwrap_or_else(|e| e.into_inner()).revealed_rooms.clear();
    }

    /// Feeds the explored room indices (into the current grid's rooms) served by `mod:automap.query_explored`.
    pub fn set_revealed_rooms(&mut self, rooms: impl IntoIterator<Item = u32>) {
        let mut guard = self.context.lock().unwrap_or_else(|e| e.into_inner());
        guard.revealed_rooms.clear();
        guard.revealed_rooms.extend(rooms);
    }

    /// Evaluates active `"automap.overlay"` Wasm/native mods for the current frame.
    ///
    /// Returns empty commands (and `reveal_map = false`) immediately when no mod is hooked,
    /// ensuring zero overhead on unmodded sessions and immediate cleanup when a mod is toggled off.
    #[cfg(feature = "world")]
    pub fn evaluate_frame(
        &mut self,
        grid: Option<&AutomapGrid>,
        current_level: Option<u32>,
        act: u8,
        hero_plan_hd: [f32; 2],
        origin_tiles: [i32; 2],
    ) -> &AutomapOverlayCommands {
        if !d2_mod::has_global_hooks() {
            if self.cached_commands.reveal_map || !self.cached_commands.is_empty() {
                self.cached_commands = AutomapOverlayCommands::default();
            }
            return &self.cached_commands;
        }
        let hooks = d2_mod::global_hooks();
        if !hooks.has_hooks(HOOK_AUTOMAP_OVERLAY) {
            if let Ok(mut guard) = self.context.lock() {
                guard.reveal_all = false;
            }
            if self.cached_commands.reveal_map || !self.cached_commands.is_empty() {
                self.cached_commands = AutomapOverlayCommands::default();
            }
            return &self.cached_commands;
        }

        let Some(level_id) = current_level else {
            self.cached_commands = AutomapOverlayCommands::default();
            return &self.cached_commands;
        };

        let hero_tile = [
            (hero_plan_hd[0] / (HD_PER_TILE * 0.5)).floor() as i32,
            (hero_plan_hd[1] / (HD_PER_TILE * 0.5)).floor() as i32,
        ];
        let (mon_rev, live_mons) = live_monsters_snapshot();
        let now = Instant::now();
        let level_changed = self.cached_level != Some(level_id);
        let needs_refresh = level_changed
            || self.cached_hero_tile != Some(hero_tile)
            || self.cached_monster_rev != mon_rev
            || self
                .last_dispatch
                .is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_millis(120));

        if !needs_refresh {
            return &self.cached_commands;
        }

        if level_changed {
            self.cached_objectives = match grid {
                Some(g) => d2r_render::world_host::generated::with_plan(|plan| {
                    extract_objectives(g, Some(plan), level_id)
                })
                .unwrap_or_else(|| extract_objectives(g, None, level_id)),
                None => ExtractedObjectives::default(),
            };
            self.cached_level = Some(level_id);
            let mut guard = self.context.lock().unwrap_or_else(|e| e.into_inner());
            guard.rooms_fallback = grid.cloned().map(Arc::new);
            guard.collision = d2r_render::world_host::generated::cached_plan_collision();
        } else {
            let mut guard = self.context.lock().unwrap_or_else(|e| e.into_inner());
            if guard.collision.is_none() {
                guard.collision = d2r_render::world_host::generated::cached_plan_collision();
            }
        }

        let ox_hd = origin_tiles[0] as f32 * HD_PER_TILE;
        let oy_hd = origin_tiles[1] as f32 * HD_PER_TILE;
        let monsters: Vec<AutomapMonster> = live_mons
            .iter()
            .map(|m| {
                let act_hd = crate::world_feed::ground_hd(m.subtile);
                AutomapMonster {
                    id: m.id,
                    class_id: m.class_id,
                    world_x: act_hd[0] - ox_hd,
                    world_y: act_hd[1] - oy_hd,
                    rarity: m.rarity,
                    alive: m.alive,
                    name: m.name.clone(),
                }
            })
            .collect();

        let payload = AutomapOverlayPayload {
            level_id,
            level_name: level_name_by_id(level_id).to_owned(),
            act,
            hero_x: hero_plan_hd[0],
            hero_y: hero_plan_hd[1],
            monsters,
            exits: self.cached_objectives.exits.clone(),
            waypoints: self.cached_objectives.waypoints.clone(),
            quest_goals: self.cached_objectives.quest_goals.clone(),
            ..AutomapOverlayPayload::default()
        };

        self.cached_commands = dispatch_overlay_with(hooks, Arc::clone(&self.context), payload);
        self.cached_hero_tile = Some(hero_tile);
        self.cached_monster_rev = mon_rev;
        self.last_dispatch = Some(now);
        &self.cached_commands
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_map::generation::automap::{Cell, Links, Room, KIND_FLOOR};

    fn synthetic_collision_with_wall() -> CollisionGrid {
        // 40 x 40 subtile grid (80 x 80 HD) with a vertical wall at x = 20, opening at z = 30..34.
        let (w, h) = (40u32, 40u32);
        let mut flags = vec![0u16; (w * h) as usize];
        let known = vec![1u8; (w * h) as usize];
        for z in 0..h {
            if !(30..=34).contains(&z) {
                flags[(z * w + 20) as usize] = 0x1; // COLLIDE_WALL
            }
        }
        CollisionGrid { width: w, height: h, flags, known, sha256: String::new() }
    }

    #[test]
    fn monster_rarity_classifies_all_six_tiers() {
        assert_eq!(classify_monster_rarity(19, None), MonsterRarity::Normal);
        assert_eq!(classify_monster_rarity(19, Some(MonsterRank::Normal)), MonsterRarity::Normal);
        assert_eq!(classify_monster_rarity(19, Some(MonsterRank::Minion)), MonsterRarity::Minion);
        assert_eq!(classify_monster_rarity(19, Some(MonsterRank::Champion)), MonsterRarity::Champion);
        assert_eq!(classify_monster_rarity(19, Some(MonsterRank::Unique)), MonsterRarity::Unique);
        assert_eq!(classify_monster_rarity(19, Some(MonsterRank::SuperUnique)), MonsterRarity::SuperUnique);
        // Act bosses always classify as Boss even if 0xAC flags mark SuperUnique or Plain.
        assert_eq!(classify_monster_rarity(156, None), MonsterRarity::Boss, "Andariel");
        assert_eq!(classify_monster_rarity(242, Some(MonsterRank::SuperUnique)), MonsterRarity::Boss, "Mephisto");
        assert_eq!(classify_monster_rarity(243, None), MonsterRarity::Boss, "Diablo");
        assert_eq!(classify_monster_rarity(544, None), MonsterRarity::Boss, "Baal");
    }

    #[test]
    fn astar_routes_cleanly_around_wall_and_passes_closed_doors() {
        let mut grid = synthetic_collision_with_wall();
        // Route from left side (10, 10 HD -> cell 5,5) to right side (60, 10 HD -> cell 30,5).
        // Must detour south through the doorway at z = 30..34 (HD y = 60..68).
        let path = find_path_on_grid(&grid, [10.0, 10.0], [60.0, 10.0], 16_384);
        assert!(path.len() >= 3, "expected detoured path, got {path:?}");
        assert_eq!(path.first().copied(), Some([10.0, 10.0]));
        assert_eq!(path.last().copied(), Some([60.0, 10.0]));
        let max_y = path.iter().map(|p| p[1]).fold(0.0f32, f32::max);
        assert!(max_y >= 58.0, "path must go through opening at z>=30 (y>=60), max_y={max_y}");

        // Place a closed door (0x0800) in the gap — route planning treats doors as traversable.
        for z in 30..=34 {
            grid.flags[(z * grid.width + 20) as usize] = 0x0800;
        }
        let door_path = find_path_on_grid(&grid, [10.0, 10.0], [60.0, 10.0], 16_384);
        assert!(door_path.len() >= 3, "closed doors stay passable for automap route preview");
    }

    #[test]
    fn extracts_exits_waypoints_and_quest_goals_from_drlg_grid() {
        let cells = vec![
            Cell { tile: [2.0, 2.0], cands: [10, 0, 0, 0], n: 1, kind: KIND_FLOOR, lower: false },
            Cell { tile: [12.0, 4.0], cands: [307, 0, 0, 0], n: 1, kind: KIND_OBJECT, lower: false }, // Waypoint
            Cell { tile: [20.0, 6.0], cands: [314, 0, 0, 0], n: 1, kind: KIND_OBJECT, lower: false }, // Cairn Stones
        ];
        let rooms = vec![
            Room { rect: [0, 0, 8, 8], level: 4, cells: 0..1, at_init: false, warp: 0x10 },  // vis[0] -> Cold Plains (3)
            Room { rect: [8, 0, 16, 8], level: 4, cells: 1..3, at_init: false, warp: 0x20 }, // vis[1] -> Underground Passage (10)
        ];
        let mut links = Links::new();
        links.insert(4, ([3, 10, 0, 0, 0, 0, 0, 0], [-1, 0, -1, -1, -1, -1, -1, -1]));
        let grid = AutomapGrid { cells, rooms, links, ..Default::default() };

        let obj = extract_objectives(&grid, None, 4);
        assert_eq!(obj.exits.len(), 2);
        assert!(obj.exits.iter().any(|e| e.target_level_id == 3 && e.name == "Cold Plains"));
        assert!(obj.exits.iter().any(|e| e.target_level_id == 10 && e.name == "Underground Passage Level 1"));
        assert_eq!(obj.waypoints.len(), 1);
        assert_eq!((obj.waypoints[0].world_x, obj.waypoints[0].world_y), (120.0, 40.0));
        assert_eq!(obj.quest_goals.len(), 1);
        assert_eq!(obj.quest_goals[0].name, "Cairn Stones");
    }

    fn explored_fixture_ctx(level_id: u32, rooms: &[(i32, bool)]) -> Arc<Mutex<AutomapHostContext>> {
        let grid = AutomapGrid {
            rooms: rooms
                .iter()
                .map(|&(level, _)| Room { rect: [0, 0, 8, 8], level, cells: 0..0, at_init: false, warp: 0 })
                .collect(),
            ..Default::default()
        };
        let revealed = rooms
            .iter()
            .enumerate()
            .filter(|(_, (_, seen))| *seen)
            .map(|(i, _)| i as u32)
            .collect();
        Arc::new(Mutex::new(AutomapHostContext {
            snapshot: AutomapOverlayPayload { level_id, ..Default::default() },
            rooms_fallback: Some(Arc::new(grid)),
            revealed_rooms: revealed,
            ..Default::default()
        }))
    }

    fn query_explored(ctx: Arc<Mutex<AutomapHostContext>>) -> Vec<u8> {
        let hooks = HookRegistry::new();
        register_host_services(&hooks, ctx);
        let mut bytes = vec![AUTOMAP_BIN_ABI_VERSION];
        let rep = hooks.dispatch_serialized(SERVICE_QUERY_EXPLORED, &mut bytes);
        assert!(rep.errors.is_empty() && rep.invoked == 1, "{:?}", rep.errors);
        bytes
    }

    #[test]
    fn query_explored_reports_empty_partial_and_full_levels_in_the_13_byte_layout() {
        // Empty: no grid at all and a grid with no rooms on the level.
        let none = query_explored(Arc::new(Mutex::new(AutomapHostContext {
            snapshot: AutomapOverlayPayload { level_id: 5, ..Default::default() },
            ..Default::default()
        })));
        assert_eq!(none, [&[1u8][..], &5u32.to_le_bytes(), &0u32.to_le_bytes(), &0u32.to_le_bytes()].concat());
        let other_level = query_explored(explored_fixture_ctx(5, &[(7, true), (7, false)]));
        assert_eq!(decode_query_explored_response(&other_level).unwrap(), (5, 0, 0));

        // Partial: 2 of 3 rooms on level 5 explored; rooms of other levels are ignored.
        let partial = query_explored(explored_fixture_ctx(
            5,
            &[(5, true), (7, true), (5, false), (5, true), (0, true)],
        ));
        assert_eq!(partial.len(), 13);
        assert_eq!(partial[0], 1u8);
        assert_eq!(partial[1..5], 5u32.to_le_bytes());
        assert_eq!(partial[5..9], 2u32.to_le_bytes());
        assert_eq!(partial[9..13], 3u32.to_le_bytes());
        assert_eq!(decode_query_explored_response(&partial).unwrap(), (5, 2, 3));

        // Full: every room on the level explored.
        let full = query_explored(explored_fixture_ctx(0x0102_0304, &[(0x0102_0304, true), (0x0102_0304, true)]));
        assert_eq!(full.len(), 13);
        assert_eq!(full[1..5], [0x04, 0x03, 0x02, 0x01]);
        assert_eq!(decode_query_explored_response(&full).unwrap(), (0x0102_0304, 2, 2));
    }

    #[test]
    fn query_explored_rejects_json_bad_abi_and_trailing_bytes() {
        let hooks = HookRegistry::new();
        register_host_services(&hooks, explored_fixture_ctx(5, &[(5, true)]));
        for mut bad in [br#"{"abi":1}"#.to_vec(), vec![2u8], vec![1u8, 0u8]] {
            let rep = hooks.dispatch_serialized(SERVICE_QUERY_EXPLORED, &mut bad);
            assert!(!rep.errors.is_empty(), "malformed request must be rejected: {bad:?}");
        }
        assert!(decode_query_explored_response(&[1u8; 12]).is_err());
        assert!(decode_query_explored_response(&[1u8; 14]).is_err());
    }

    #[test]
    fn bridge_set_revealed_rooms_feeds_the_explored_query() {
        let mut bridge = AutomapWasmBridge::default();
        {
            let mut g = bridge.context.lock().unwrap();
            g.snapshot.level_id = 3;
            g.rooms_fallback = explored_fixture_ctx(3, &[(3, false), (3, false), (3, false)])
                .lock()
                .unwrap()
                .rooms_fallback
                .clone();
        }
        bridge.set_revealed_rooms([0, 2, 2]);
        let bytes = query_explored(Arc::clone(&bridge.context));
        assert_eq!(decode_query_explored_response(&bytes).unwrap(), (3, 2, 3));
        bridge.reset();
        let bytes = query_explored(Arc::clone(&bridge.context));
        assert_eq!(decode_query_explored_response(&bytes).unwrap(), (3, 0, 3));
    }

    #[test]
    fn host_services_answer_binary_queries_and_reject_json_or_malformed_payloads() {
        let hooks = HookRegistry::new();
        let ctx = Arc::new(Mutex::new(AutomapHostContext {
            snapshot: AutomapOverlayPayload {
                level_id: 2,
                level_name: "Blood Moor".into(),
                act: 0,
                hero_x: 10.0,
                hero_y: 10.0,
                monsters: vec![AutomapMonster {
                    id: 77,
                    class_id: 19,
                    world_x: 24.0,
                    world_y: 16.0,
                    rarity: MonsterRarity::Unique,
                    alive: true,
                    name: "Corpsefire".into(),
                }],
                exits: vec![AutomapExit {
                    target_level_id: 8,
                    name: "Den of Evil".into(),
                    world_x: 60.0,
                    world_y: 10.0,
                }],
                waypoints: Vec::new(),
                quest_goals: vec![AutomapQuestGoal {
                    quest: "den_of_evil".into(),
                    name: "Den of Evil Entrance".into(),
                    world_x: 60.0,
                    world_y: 10.0,
                }],
                ..Default::default()
            },
            collision: Some(Arc::new(synthetic_collision_with_wall())),
            rooms_fallback: None,
            reveal_all: false,
            revealed_rooms: HashSet::new(),
        }));
        register_host_services(&hooks, Arc::clone(&ctx));

        // 1. Binary set_reveal_all toggle ON and OFF.
        let mut rev_on = encode_set_reveal_all_request(true);
        let rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut rev_on);
        assert!(rep.errors.is_empty() && rep.invoked == 1);
        assert_eq!(decode_set_reveal_all_response(&rev_on).unwrap(), true);
        assert!(ctx.lock().unwrap().reveal_all);

        let mut rev_off = encode_set_reveal_all_request(false);
        let rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut rev_off);
        assert!(rep.errors.is_empty() && rep.invoked == 1);
        assert_eq!(decode_set_reveal_all_response(&rev_off).unwrap(), true);
        assert!(!ctx.lock().unwrap().reveal_all);

        // 2. Binary A* pathfinding query with max_points cap.
        let mut req_bytes = encode_find_path_request(10.0, 10.0, 60.0, 10.0, 40);
        assert_eq!(req_bytes.len(), 19);
        let rep = hooks.dispatch_serialized(SERVICE_FIND_PATH, &mut req_bytes);
        assert!(rep.errors.is_empty() && rep.invoked == 1);
        let (found, pts) = decode_find_path_response(&req_bytes).unwrap();
        assert!(found && pts.len() >= 3 && pts.len() <= 40);

        // 3. Binary monster query.
        let mut mon_bytes = vec![AUTOMAP_BIN_ABI_VERSION];
        let rep = hooks.dispatch_serialized(SERVICE_QUERY_MONSTERS, &mut mon_bytes);
        assert!(rep.errors.is_empty() && rep.invoked == 1);
        let (lvl_id, monsters) = decode_query_monsters_response(&mon_bytes).unwrap();
        assert_eq!(lvl_id, 2);
        assert_eq!(monsters.len(), 1);
        assert_eq!(monsters[0].rarity, MonsterRarity::Unique);
        assert_eq!(monsters[0].name, "Corpsefire");

        // 4. Binary objectives query.
        let mut obj_bytes = vec![AUTOMAP_BIN_ABI_VERSION];
        let rep = hooks.dispatch_serialized(SERVICE_QUERY_OBJECTIVES, &mut obj_bytes);
        assert!(rep.errors.is_empty() && rep.invoked == 1);
        let objs = decode_query_objectives_response(&obj_bytes).unwrap();
        assert_eq!(objs.quest_goals[0].name, "Den of Evil Entrance");
        assert_eq!(objs.exits[0].target_level_id, 8);

        // 5. Mandatory binary rule: JSON payloads and wrong ABI versions are strictly rejected.
        let mut json_path = br#"{"from_x":10.0,"from_y":10.0,"to_x":60.0,"to_y":10.0}"#.to_vec();
        let rep = hooks.dispatch_serialized(SERVICE_FIND_PATH, &mut json_path);
        assert_eq!(rep.errors.len(), 1, "JSON find_path must be rejected");
        assert!(
            rep.errors[0].message.contains("JSON") || rep.errors[0].message.contains("ABI"),
            "unexpected error: {}",
            rep.errors[0].message
        );

        let mut json_reveal = br#"{"enabled":true}"#.to_vec();
        let rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut json_reveal);
        assert_eq!(rep.errors.len(), 1, "JSON set_reveal_all must be rejected");

        let mut bad_ver = vec![2u8, 1u8];
        let rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut bad_ver);
        assert_eq!(rep.errors.len(), 1, "unsupported ABI version must be rejected");

        let mut bad_bool = vec![AUTOMAP_BIN_ABI_VERSION, 9u8];
        let rep = hooks.dispatch_serialized(SERVICE_SET_REVEAL_ALL, &mut bad_bool);
        assert_eq!(rep.errors.len(), 1, "invalid bool byte must be rejected");

        let mut truncated_path = vec![AUTOMAP_BIN_ABI_VERSION, 0, 0, 0];
        let rep = hooks.dispatch_serialized(SERVICE_FIND_PATH, &mut truncated_path);
        assert_eq!(rep.errors.len(), 1, "truncated find_path must be rejected");

        // 6. Overlay binary response decoder rejects JSON, bad version, bad shape, and trailing bytes.
        assert!(decode_overlay_response(br#"{"reveal_map":true}"#, [0.0, 0.0]).is_err());
        assert!(decode_overlay_response(&[99, 1, 0, 0, 0, 0, 0, 0], [0.0, 0.0]).is_err());
        assert!(decode_overlay_response(&[1, 1, 0, 0, 0, 0, 0, 0, 0xFF], [0.0, 0.0]).is_err());

        // 7. A broken callback returning JSON from automap.overlay surfaces a dispatch error.
        let bad_hooks = HookRegistry::new();
        bad_hooks.register_serialized(HOOK_AUTOMAP_OVERLAY, "broken-json-mod", Phase::After, 0, |_| {
            Ok(SerializedHookOutcome::Mutated {
                payload_json: br#"{"reveal_map":true}"#.to_vec(),
                flow: HookFlow::Continue,
            })
        });
        let (cmds, rep) = dispatch_overlay_report_with(&bad_hooks, ctx, &AutomapOverlayPayload::default());
        assert!(!cmds.reveal_map && cmds.is_empty());
        assert_eq!(rep.errors.len(), 1);
        assert!(rep.errors[0].message.contains("JSON"));
    }

    #[test]
    fn binary_overlay_request_and_response_round_trip() {
        let req = AutomapOverlayPayload {
            level_id: 4,
            level_name: "Stony Field".into(),
            act: 0,
            hero_x: 123.5,
            hero_y: 456.25,
            monsters: vec![
                AutomapMonster {
                    id: 42,
                    class_id: 19,
                    world_x: 10.5,
                    world_y: 20.25,
                    rarity: MonsterRarity::SuperUnique,
                    alive: true,
                    name: "Rakanishu".into(),
                },
                AutomapMonster {
                    id: 43,
                    class_id: 19,
                    world_x: 11.0,
                    world_y: 21.0,
                    rarity: MonsterRarity::Minion,
                    alive: false,
                    name: "Carver".into(),
                },
            ],
            exits: vec![AutomapExit {
                target_level_id: 10,
                name: "Underground Passage Level 1".into(),
                world_x: 800.0,
                world_y: 600.0,
            }],
            waypoints: vec![AutomapWaypoint {
                name: "Stony Field Waypoint".into(),
                world_x: 300.0,
                world_y: 250.0,
            }],
            quest_goals: vec![AutomapQuestGoal {
                quest: "search_for_cain".into(),
                name: "Cairn Stones".into(),
                world_x: 410.0,
                world_y: 420.0,
            }],
            ..Default::default()
        };
        let encoded_req = encode_overlay_request(&req).unwrap();
        assert_eq!(encoded_req[0], AUTOMAP_BIN_ABI_VERSION);
        let decoded_req = decode_overlay_request(&encoded_req).unwrap();
        assert_eq!(decoded_req.level_id, 4);
        assert_eq!(decoded_req.act, 0);
        assert_eq!(decoded_req.hero_x, 123.5);
        assert_eq!(decoded_req.hero_y, 456.25);
        assert_eq!(decoded_req.monsters, req.monsters);
        assert_eq!(decoded_req.exits, req.exits);
        assert_eq!(decoded_req.waypoints, req.waypoints);
        assert_eq!(decoded_req.quest_goals.len(), 1);
        assert_eq!(decoded_req.quest_goals[0].name, "Cairn Stones");

        let resp_in = AutomapOverlayCommands {
            reveal_map: true,
            crosses: vec![OverlayCross {
                world_x: 10.5,
                world_y: 20.25,
                size_px: 12.5,
                rgba: [235, 85, 255, 255],
            }],
            arrows: vec![OverlayArrow {
                from_x: 123.5,
                from_y: 456.25,
                to_x: 410.0,
                to_y: 420.0,
                rgba: [255, 210, 35, 250],
                label: Some("Cairn Stones".into()),
            }],
            polylines: vec![OverlayPolyline {
                points: vec![[123.5, 456.25], [250.0, 440.0], [410.0, 420.0]],
                rgba: [255, 210, 35, 220],
                width_px: 3.2,
            }],
            markers: vec![
                OverlayMarker {
                    world_x: 410.0,
                    world_y: 420.0,
                    shape: MarkerShape::Diamond,
                    rgba: [255, 210, 35, 250],
                    label: Some("Cairn Stones".into()),
                },
                OverlayMarker {
                    world_x: 300.0,
                    world_y: 250.0,
                    shape: MarkerShape::Ring,
                    rgba: [70, 240, 120, 235],
                    label: Some("Stony Field Waypoint".into()),
                },
            ],
        };
        let encoded_resp = encode_overlay_response(&resp_in).unwrap();
        assert_eq!(encoded_resp[0], AUTOMAP_BIN_ABI_VERSION);
        let decoded_resp = decode_overlay_response(&encoded_resp, [123.5, 456.25]).unwrap();
        assert_eq!(decoded_resp, resp_in);
    }

    #[test]
    fn real_compiled_maphack_wasm_emits_reveal_rarity_crosses_arrows_paths_and_clears_on_disable() {
        use std::collections::HashSet;
        use d2_mod::ModManager;
        use crate::ui::automap_overlay_draw::MarkerShape;

        const MAPHACK_TOML: &str = include_str!("../../mods/maphack/mod.toml");
        const MAPHACK_WASM: &[u8] = include_bytes!("../../mods/maphack/client.wasm");
        assert!(MAPHACK_WASM.starts_with(b"\0asm"), "client.wasm must carry Core Wasm magic header");

        let temp_root = std::env::temp_dir().join(format!(
            "d2r-maphack-wasm-test-{}",
            std::process::id()
        ));
        let mod_dir = temp_root.join("maphack");
        let _ = std::fs::remove_dir_all(&temp_root);
        std::fs::create_dir_all(&mod_dir).expect("create temp mods/maphack");
        std::fs::write(mod_dir.join("mod.toml"), MAPHACK_TOML).expect("write mod.toml");
        std::fs::write(mod_dir.join("client.wasm"), MAPHACK_WASM).expect("write client.wasm");
        let mods_dir = temp_root.as_path();

        // 1. Manifest declares client-only metadata (`side = "client"`, `client_only = true`, semver)
        //    so `d2-server --mods-dir` ignores it cleanly, and parses under `ModManifest`.
        assert!(MAPHACK_TOML.contains(r#"side = "client""#));
        assert!(MAPHACK_TOML.contains("client_only = true"));
        let parsed = d2_mod::ModManifest::parse_toml(MAPHACK_TOML).expect("parse maphack mod.toml");
        assert_eq!(parsed.id, "maphack");
        assert_eq!(parsed.version, "0.1.0");
        assert_eq!(parsed.wasm_module.as_deref(), Some("client.wasm"));
        assert!(!parsed.enabled, "maphack defaults disabled until toggled on in Mods panel");

        // 2. Client-mode ModManager loads and enables the real compiled `mods/maphack/client.wasm`.
        let hooks = Arc::new(HookRegistry::new());
        let mut mgr = ModManager::new(Arc::clone(&hooks));
        let discovered = mgr.discover_dir(&mods_dir).expect("client discover");
        assert!(discovered.iter().any(|id| id.as_str() == "maphack"));
        // Default disabled in mod.toml until toggled on in the Mods panel.
        assert!(!mgr.is_enabled("maphack"));
        mgr.enable_mod("maphack").expect("enable compiled maphack.wasm");
        assert!(mgr.is_enabled("maphack"));
        assert!(hooks.has_hooks(HOOK_AUTOMAP_OVERLAY));

        let ctx = Arc::new(Mutex::new(AutomapHostContext {
            snapshot: AutomapOverlayPayload::default(),
            collision: Some(Arc::new(synthetic_collision_with_wall())),
            rooms_fallback: None,
            reveal_all: false,
            revealed_rooms: HashSet::new(),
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
            exits: vec![AutomapExit {
                target_level_id: 8,
                name: "Den of Evil".into(),
                world_x: 60.0,
                world_y: 10.0,
            }],
            waypoints: vec![AutomapWaypoint {
                name: "Blood Moor Waypoint".into(),
                world_x: 14.0,
                world_y: 66.0,
            }],
            quest_goals: vec![AutomapQuestGoal {
                quest: "den_of_evil".into(),
                name: "Den of Evil Entrance".into(),
                world_x: 60.0,
                world_y: 10.0,
            }],
            ..Default::default()
        };

        let (cmds, report) = dispatch_overlay_report_with(&hooks, Arc::clone(&ctx), &payload);
        assert!(report.errors.is_empty(), "expected 0 dispatch errors, got {:?}", report.errors);

        // Full map reveal active while enabled.
        assert!(cmds.reveal_map, "maphack.wasm must request full map reveal");

        // 6 alive monsters -> 6 distinct rarity colors; dead monster skipped.
        assert_eq!(cmds.crosses.len(), 6, "expected 6 living monster crosses, got {:?}", cmds.crosses);
        let distinct_colors: HashSet<[u8; 4]> = cmds.crosses.iter().map(|c| c.rgba).collect();
        assert_eq!(distinct_colors.len(), 6, "all 6 monster rarities must have distinct cross colors");
        assert!(cmds.crosses[5].size_px > cmds.crosses[0].size_px, "Boss cross larger than Normal");

        // Directional arrows emitted for quest goal, exit, and waypoint.
        assert_eq!(cmds.arrows.len(), 3, "expected arrows for quest goal, exit, waypoint");
        assert!(cmds.arrows.iter().any(|a| a.label.as_deref() == Some("Den of Evil Entrance")));
        assert!(cmds.arrows.iter().any(|a| a.label.as_deref() == Some("Den of Evil")));
        assert!(cmds.arrows.iter().any(|a| a.label.as_deref() == Some("Blood Moor Waypoint")));

        // Walkable A* polylines queried synchronously from Wasm via `mod:automap.find_path`!
        assert_eq!(cmds.polylines.len(), 3, "expected walkable path polylines");
        let quest_line = &cmds.polylines[0];
        assert!(quest_line.points.len() >= 3, "quest path must detour around the wall via A*, got {:?}", quest_line.points);
        let max_y = quest_line.points.iter().map(|p| p[1]).fold(0.0f32, f32::max);
        assert!(max_y >= 58.0, "Wasm-requested A* path must detour through wall gap y>=60, got max_y={max_y}");

        // Markers include Boss star + SuperUnique diamond + quest diamond + exit square + WP ring.
        assert!(cmds.markers.iter().any(|m| m.shape == MarkerShape::Star && m.label.as_deref() == Some("Andariel")));
        assert!(cmds.markers.iter().any(|m| m.shape == MarkerShape::Diamond && m.label.as_deref() == Some("Corpsefire")));
        assert!(cmds.markers.iter().any(|m| m.shape == MarkerShape::Square && m.label.as_deref() == Some("Den of Evil")));
        assert!(cmds.markers.iter().any(|m| m.shape == MarkerShape::Ring && m.label.as_deref() == Some("Blood Moor Waypoint")));

        // 3. Disabling maphack in Mods panel immediately stops reveal and clears custom overlays.
        mgr.disable_mod("maphack").expect("disable maphack");
        assert!(!hooks.has_hooks(HOOK_AUTOMAP_OVERLAY));
        let after_disable = dispatch_overlay_with(&hooks, ctx, payload);
        assert!(!after_disable.reveal_map);
        assert!(after_disable.is_empty());
        let _ = std::fs::remove_dir_all(&temp_root);
    }
}
