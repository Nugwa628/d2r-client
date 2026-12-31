//! automap_draw: the in-game overlay map (automap) of the generated plan, revealed while the player
//! walks. `d2r_map::generation::automap_draw::Screen` tracks the visible area.
//! `D2R_AUTOMAP_SCREEN_REVEAL=0` selects room-based reveal.
//!
//! Cells, rooms and the reveal: `d2r_map::generation::automap_draw` (original automap.txt,
//! lvlprest DS1s and objects.txt). Drawing uses the installed HD art.
//! - pixels: the original HD automap sprites `data/hd/global/ui/automap/defaultNN/tiles.sprite`
//!   (cel = NN * 100 + frame, 64x128) and `units.sprite` frame 0 (68x36, the blue cross player
//!   marker of the accepted work), read once from the installed game (GameFiles / CASC) into ONE
//!   atlas texture holding only the cels this plan can choose (1 px transparent gutter, linear
//!   filtering as 1118); the CPU copy is dropped after the upload;
//! - projection: screen = clip centre + (dx * (1, 0.5) + dz * (-1, 0.5)) * 3.2 * scale, d = HD
//!   world position minus the player (2D automap basis right (1,-1), down (0.5,0.5)); cell quad
//!   at (-32, -112) * scale size 64x128 * scale, marker at (-34, -18) * scale size 68x36;
//!   scale = output height / 2160, x0.5 in the compact left/right modes; clip centre = output,
//!   left = (0, 96 ui, w/3, h/3), right = (2w/3, 78 ui, w/3, h/3) (automaphd.json); straight-alpha
//!   blend, scissor = clip.
//! - alpha: the gameplay option Automap Opacity (No / Center / Everything / Auto) with the
//!   automaphd.json opacities and the Custom Opacity slider (`opacity`, 0..100, used by Everything),
//!   via `d2r_map::generation::automap_draw::fade_alpha`. Default No = maxOpacity 0.85 (the earlier fixed
//!   alpha). Center: per cell by the squared screen distance of the cell sprite centre to the player
//!   point (rings 35 / 70 / 105 px, output pixels HYPOTHESIS); the player marker keeps the mode's
//!   outer value (tentative, retail marker opacity unknown).
//! - shift: arrow keys move the map centre by 16 automap units, one unit = 4 px at 2160
//!   (HYPOTHESIS: client pixels / 10, HD automap tile 64 px wide vs the classic 160 / 10); Center
//!   When Cleared re-centres on open. A layout change clears the shift.
//! - Cell position is the plan tile times 10 HD, with no half-tile shift. The native anchor remains uncertain.
//! - Lut Gholein, the Pandemonium Fortress and Harrogath draw town pictures from `town_cels`
//!   after the cells, using the HD files named in `automaphd.json`
//!   (`tilesAct2TownFilename` / `tilesAct4TownFilename` / `tilesAct5TownFilename`, frames in their own atlas
//!   shelves below the cel slots). The draw point is the level centre's projection plus the town cel's
//!   classic pixel offset x 4 (the cell transform's 8 / 4 px per tile x 4 = this projection's 32 / 16 at 2160);
//!   the picture's rect is the classic DC6 frame of the same cel (`automap.json` file: width, height and
//!   offsets, drawn bottom-left at the point as every classic automap cel, x 4), moved by `CELL_SHIFT`, the
//!   accepted cell quad's shift from that classic rule, so pictures and cells keep their classic relation.
//!   Without a classic frame the HD frame is drawn bottom-left at the point. They take the mode's
//!   outer alpha, no Center rings (d2r-map `fade_alpha`: town tile sets take max in Center).
//!
//! Keys (AUTHORED, no F keys): M shows / hides the map (default hidden, like the game's Tab
//! map); Shift+M cycles the layout centre -> upper left -> upper right. Env:
//! `D2R_AUTOMAP=0` removes the feature, `=show` starts visible; `D2R_AUTOMAP_MODE` =
//! center | left | right; `D2R_AUTOMAP_OPACITY` = 0..100 (Custom Opacity);
//! `D2R_AUTOMAP_FADE` = no | center | everything | auto (default no, the setting default);
//! `D2R_AUTOMAP_CENTER=0` = Center When Cleared off (default on); `D2R_AUTOMAP_SHIFT=0` =
//! arrow keys do not move the map. The arrow keys are not consumed (HOST POLICY: the skill bar's
//! Up / Down keep working while the map is shown).
use d2r_map::generation::automap::{dc6_frame, town_files, Fade, FadeOpacity, AutomapGrid, Options, Reveal, RevealRule, Settings, AutomapTables, TerrorNames, TownCel, MAX_CEL, UNCHOSEN};
use d2r_map::generation::automap::PlanLevels;
use d2r_map::generation::window_producer::{PieceProvider, PlanPieces};
use std::sync::Arc;
use std::collections::HashMap;
use d2r_ui::{assets::Assets, draw::Rect, hud, jsonc, style::style_of, ui::Ui};
pub use crate::server_caps::TerrorGame;
use std::path::Path;

pub const VK_M: usize = 0x4D;
/// units.sprite frame 0: the player cross (accepted 152 work).
const MARKER: u16 = 2000;
/// Installed `units.sprite` strip length. A caller supplies the qualified frame index.
pub const PARTY_FRAME_COUNT: u8 = 8;
const MARKER_QUAD: [f32; 4] = [-34., -18., 68., 36.];
const SLOT: [u32; 2] = [70, 130];
const ATLAS_W: u32 = 2048;
/// The cells' quad (-32, -112) minus the classic MaxiMap cel rect x 4 drawn bottom-left at the cell point (installed
/// `maximap.dc6`: 16x32, offsets 0, gives (0, -128)): the accepted cell anchor's shift. The town pictures take the same
/// shift, so they keep the classic placement relative to the cells (the classic client draws both the same way).
const CELL_SHIFT: [f32; 2] = [-32., 16.];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Center,
    Left,
    Right,
}

/// A qualified marker in the same plan-local HD frame as the player.
pub struct PartyIcon {
    pub plan_hd: [f32; 2],
    pub frame: u8,
}

/// Live server object automap icon (`defaultNN/tiles.sprite` cel) in plan-local HD units.
/// Drawn after town pictures and before unit crosses; when `replace_static` is `Some(old_cel)`, any static DS1
/// cell with `old_cel` within 5 HD of `plan_hd` is suppressed so used shrines (`310 -> 311`) and empty wells
/// (`309 -> 308`) replace their static sprite cleanly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ObjectIcon {
    pub plan_hd: [f32; 2],
    pub cel: u16,
    pub replace_static: Option<u16>,
}

/// Core live server object cels preloaded from `default03/tiles.sprite` (waypoint 307, empty/full well 308/309,
/// active/used shrine 310/311, stash 319, portal 339).
const DYNAMIC_OBJECT_CELS: [u16; 7] = [307, 308, 309, 310, 311, 319, 339];
/// Additional `objects.txt` `AutoMap` quest & dungeon landmark cels across Acts I–V
/// (sewer stairs/trapdoor 223, sewer lever 304, compelling orb 305, Diablo seals 306, Inifuss 313, Cairn stones 314,
/// Gidbinn 315, Malus 316, sparkling/quest chests 318, Tomes 427, unfolding stairs 693/694, Ancients Altar 1467,
/// Frozen Anya 1468). Off: `D2R_AUTOMAP_LANDMARKS=0`.
const DYNAMIC_LANDMARK_CELS: [u16; 14] = [223, 304, 305, 306, 313, 314, 315, 316, 318, 427, 693, 694, 1467, 1468];
/// Extra instance buffer slots reserved for live server object icons.
const OBJECT_SLOTS: u32 = 64;

fn dynamic_landmarks_on() -> bool {
    std::env::var("D2R_AUTOMAP_LANDMARKS").map_or(true, |v| v.trim() != "0")
}

/// Feature switch: `D2R_AUTOMAP=0` off.
pub fn enabled() -> bool {
    std::env::var("D2R_AUTOMAP").map_or(true, |v| v.trim() != "0")
}

/// Original file reader (as skillbar): GameFiles, else CASC, else the extraction root.
fn reader(legacy: &Path) -> impl FnMut(&str) -> Result<Vec<u8>, String> + '_ {
    let mut casc = if d2r_assets::gamefiles::active().is_some() { None } else { d2r_assets::casc::CascSource::locate().ok() };
    move |rel: &str| match casc.as_mut() {
        Some(c) => c.read_raw(rel).map_err(|e| e.0),
        None => d2r_assets::gamefiles::read_under(legacy, rel).map_err(|e| e.to_string()),
    }
}

const WGSL: &str = r#"
// fade: (center rings on, min, low, high); fade2: (outer alpha, shift px x, shift px y, cell instances: the
// town pictures and the marker after them keep the outer alpha).
struct U { clip: vec4<f32>, focus_scale: vec4<f32>, target_atlas: vec4<f32>, fade: vec4<f32>, fade2: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;
struct V { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32>, @location(1) @interpolate(flat) alpha: f32 };
@vertex fn vs(@builtin(vertex_index) i: u32, @builtin(instance_index) n: u32, @location(0) world: vec2<f32>, @location(1) src: vec4<f32>, @location(2) quad: vec4<f32>) -> V {
    let c = array<vec2<f32>, 6>(vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0), vec2(1.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0))[i];
    let scale = u.focus_scale.z;
    let d = world - u.focus_scale.xy;
    let rel = vec2<f32>(d.x - d.y, 0.5 * d.x + 0.5 * d.y) * (3.2 * scale);
    let p = u.clip.xy + u.clip.zw * 0.5 - u.fade2.yz + rel + (quad.xy + c * quad.zw) * scale;
    let ndc = vec2<f32>(p.x / u.target_atlas.x * 2.0 - 1.0, 1.0 - p.y / u.target_atlas.y * 2.0);
    // Center: the cell sprite centre relative to the player point (the shift moves both).
    let e = rel + (quad.xy + 0.5 * quad.zw) * scale;
    let d2 = dot(e, e);
    var a = u.fade2.x;
    if (u.fade.x > 0.5 && f32(n) < u.fade2.w) {
        if (d2 <= 1225.0) { a = u.fade.y; } else if (d2 <= 4900.0) { a = u.fade.z; } else if (d2 <= 11025.0) { a = u.fade.w; }
    }
    return V(vec4<f32>(ndc, 0.0, 1.0), (src.xy + c * src.zw) / u.target_atlas.zw, a);
}
@fragment fn fs(v: V) -> @location(0) vec4<f32> {
    let c = textureSample(atlas, samp, v.uv);
    return vec4<f32>(c.rgb, c.a * v.alpha);
}
"#;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Inst {
    world: [f32; 2],
    src: [f32; 4],
    quad: [f32; 4],
}

/// Static suppression and its cache key must follow exactly the instances
/// admitted to the live draw. Optional atlas frames can be absent.
struct ObjectDraws {
    instances: Vec<Inst>,
    replaces: [Option<u16>; OBJECT_SLOTS as usize],
}

impl ObjectDraws {
    fn prepare(objects: &[ObjectIcon], atlas: &HashMap<u16, [f32; 4]>, capacity: u32) -> Self {
        let limit = capacity.min(OBJECT_SLOTS) as usize;
        let mut instances = Vec::with_capacity(objects.len().min(limit));
        let mut replaces = [None; OBJECT_SLOTS as usize];
        for object in objects {
            if instances.len() == limit {
                break;
            }
            if !object.plan_hd.iter().all(|v| v.is_finite()) {
                continue;
            }
            let Some(&src) = atlas.get(&object.cel) else { continue };
            replaces[instances.len()] = object.replace_static;
            instances.push(Inst { world: object.plan_hd, src, quad: [-32., -112., 64., 128.] });
        }
        Self { instances, replaces }
    }

    fn suppresses(&self, tile: [f32; 2], cel: u16) -> bool {
        self.instances.iter().zip(&self.replaces).any(|(inst, old)| {
            *old == Some(cel)
                && (tile[0] * 10. - inst.world[0]).abs() <= 5.
                && (tile[1] * 10. - inst.world[1]).abs() <= 5.
        })
    }

    fn replacement_hash(&self, mut hash: u64) -> u64 {
        for (inst, old) in self.instances.iter().zip(&self.replaces) {
            if let Some(cel) = old {
                // Rounding can alias points on opposite sides of the five-HD boundary.
                for v in [u32::from(*cel), inst.world[0].to_bits(), inst.world[1].to_bits()] {
                    hash = (hash ^ u64::from(v)).wrapping_mul(0x100_0000_01b3);
                }
            }
        }
        hash
    }
}

/// The built map and its GPU objects (after the background build finished).
struct Ready {
    map: AutomapGrid,
    reveal: Reveal,
    pipeline: wgpu::RenderPipeline,
    uniform: wgpu::Buffer,
    bind: wgpu::BindGroup,
    instances: wgpu::Buffer,
    /// Atlas rect (px) of each cel.
    slots: HashMap<u16, [f32; 4]>,
    atlas: [f32; 2],
    /// Written instances (cells and town pictures), the cell instances among them, the reveal generation, and a
    /// hash of active static-cell replacements (`replace_static`) + full-reveal state.
    written: std::cell::Cell<(u32, u32, u64, u64)>,
    /// The town pictures (drawn after the cells, module note).
    towns: Vec<Inst>,
    party_slots: u32,
    object_slots: u32,
    /// Vector overlay renderer for custom Wasm automap primitives (crosses, arrows, polylines, markers).
    overlay_renderer: super::super::automap_overlay_draw::AutomapOverlayRenderer,
}

/// One town picture's pixels (module note).
struct TownFrame {
    cel: TownCel,
    w: u32,
    h: u32,
    rgba: Vec<u8>,
    /// The classic DC6 frame of the cel: (width, height, offset x, offset y).
    classic: Option<(u32, u32, i32, i32)>,
}

/// The town pictures' HD frames and classic frames (module note); empty for other levels.
fn town_frames(map: &AutomapGrid, read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>) -> Result<Vec<TownFrame>, String> {
    if map.towns.is_empty() {
        return Ok(Vec::new());
    }
    let mut layout = |p: &str| -> Result<serde_json::Value, String> {
        let b = read(p).map_err(|e| format!("{p}: {e}"))?;
        d2r_ui::jsonc::parse(&String::from_utf8_lossy(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b))).map_err(|e| format!("{p}: {e}"))
    };
    let hd = layout("data/global/ui/layouts/automaphd.json")?;
    let classic = layout("data/global/ui/layouts/automap.json").map_err(|e| eprintln!("906 automap WARNING town anchors without the classic layout: {e}")).ok();
    let mut files: HashMap<String, Option<Vec<u8>>> = HashMap::new();
    let mut out = Vec::with_capacity(map.towns.len());
    for c in &map.towns {
        let (file, frame) = c.file_frame();
        let names = town_files(&hd["fields"], c.set);
        let name = names.get(file).ok_or_else(|| format!("automaphd.json {}: no file {file} for cel {}", c.set.field(), c.cel))?;
        let path = format!("data/hd/global/ui/{}.sprite", name.to_ascii_lowercase());
        if !files.contains_key(&path) {
            let b = read(&path).map_err(|e| format!("{path}: {e}"))?;
            files.insert(path.clone(), Some(b));
        }
        let (h, rgba) = d2r_assets::sprite::frame_rgba(files[&path].as_ref().unwrap(), u32::from(frame)).map_err(|e| format!("{path} frame {frame}: {}", e.0))?;
        let dc6 = classic.as_ref().and_then(|l| town_files(&l["fields"], c.set).into_iter().next()).map(|n| format!("data/global/ui/{}.dc6", n.to_ascii_lowercase()));
        let classic = dc6.and_then(|p| {
            let b = files.entry(p.clone()).or_insert_with(|| read(&p).map_err(|e| eprintln!("906 automap WARNING {p}: {e}")).ok());
            b.as_deref().and_then(|b| dc6_frame(b, usize::from(c.cel)))
        });
        out.push(TownFrame { cel: *c, w: h.frame_width, h: h.height, rgba, classic });
    }
    if let Some(t) = out.first() {
        println!(
            "906 automap town pictures: {} of {:?} (cels {:?}), HD frame {}x{}, classic frame {:?} (w, h, offset x, offset y)",
            out.len(),
            t.cel.set,
            out.iter().map(|t| t.cel.cel).collect::<Vec<_>>(),
            t.w,
            t.h,
            t.classic
        );
    }
    Ok(out)
}

/// What the build thread returns: the map, or (default) the map with its atlas and GPU
/// objects created on the build thread (`Ready::with_map` off the frame thread; D2R_AUTOMAP_AHEAD=0 off).
enum Built {
    Map(AutomapGrid),
    Ready(Ready),
}

// Keep the samples with the task. Joining or dropping a failed task also
// retires its walk, and there is no queue to fill after an error.
struct PendingMap {
    task: std::thread::JoinHandle<Result<(Built, OverlayTables), String>>,
    walk: PendingWalk,
}

#[derive(Default)]
struct PendingWalk(Vec<[f32; 2]>);

impl PendingWalk {
    fn record(&mut self, hd: [f32; 2]) {
        // Even a move inside one tile can mark a cell at the viewport edge.
        // Reveal consumes those marks (and advances the seed) on a later move.
        if hd.iter().all(|v| v.is_finite()) && self.0.last() != Some(&hd) {
            self.0.push(hd);
        }
    }

    fn replay(self, map: &AutomapGrid, reveal: &mut Reveal) -> usize {
        let count = self.0.len();
        for hd in self.0 {
            reveal.update(map, hd);
        }
        count
    }
}

pub struct Automap {
    ready: Option<Ready>,
    /// The CPU build (tables, plan cells and rooms) runs off the start path.
    pending: Option<PendingMap>,
    format: wgpu::TextureFormat,
    legacy: std::path::PathBuf,
    t0: std::time::Instant,
    player: [f32; 2],
    party_slots: u32,
    pub visible: bool,
    pub layout: Layout,
    pub view: super::View,
    /// Custom Opacity (0..100), used by the Everything mode (new profile 50).
    pub opacity: f32,
    /// The Automap Opacity option value (written by ui / env); applied in `update` through the
    /// client's option change callback (d2r-map `Options::frame`).
    pub fade: Fade,
    /// Center When Cleared (settings key `AutoMap Centers`, default on).
    pub center_when_cleared: bool,
    /// Show Terror Zones (profile setting, default on, with the viewer override).
    pub show_terror_zones: bool,
    /// Non-destructive full-level reveal override (driven by Tier 2 Wasm automap host API).
    pub full_reveal: bool,
    /// The installed Terror Zone data (loaded with the map; None until the build is joined).
    terror: Option<Result<Terror, String>>,
    party_layers: PartyLayers,
    /// The client's run-time option state (fade values, shift, size mode, visibility).
    options: Options,
    /// The stored settings were applied as the client's game-start init ([`Automap::seed_settings`]).
    seeded: bool,
    shift_keys: bool,
    /// The built map and its reveal kept without GPU objects after the window gave its device up
    /// ([`Automap::release_gpu`]); the next [`Automap::update`] makes the GPU objects on its device.
    parked: Option<(AutomapGrid, Reveal)>,
    /// The background build made its GPU objects ahead on a device given up since; `finish` makes
    /// them again on the current device.
    moved: bool,
}

/// Read the installed level table once for both overlay features. Missing names or
/// groups must not disable layer checks, and an unknown layer must never mean layer zero.
struct OverlayTables {
    party_layers: PartyLayers,
    terror: Result<Terror, String>,
}

impl OverlayTables {
    fn load(read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>) -> Self {
        let levels = read("data/global/excel/levels.txt");
        let party_layers = levels.as_deref().map(PartyLayers::parse).unwrap_or_default();
        let terror = levels.and_then(|bytes| Terror::load(&bytes, read));
        Self { party_layers, terror }
    }
}

#[derive(Default)]
struct PartyLayers(HashMap<u16, (u8, u16)>);

impl PartyLayers {
    fn parse(bytes: &[u8]) -> Self {
        let table = d2_tables::table::Table::parse("levels", bytes);
        let mut layers = HashMap::new();
        for row in &table.rows {
            let Ok(id) = table.get(row, "Id").trim().parse::<u16>() else { continue };
            let Ok(act) = table.get(row, "Act").trim().parse::<u8>() else { continue };
            let Ok(layer) = table.get(row, "Layer").trim().parse::<u16>() else { continue };
            if layers.insert(id, (act, layer)).is_some() {
                return Self::default();
            }
        }
        Self(layers)
    }

    fn allows(&self, map: &AutomapGrid, local: u16, local_hd: Option<[f32; 2]>, single: Option<u16>, remote: u16, remote_hd: [f32; 2]) -> bool {
        use d2r_map::generation::automap::HD_PER_TILE;
        let inside = |id, hd: [f32; 2]| {
            let [x, z] = hd.map(|axis| (axis / HD_PER_TILE).floor() as i32);
            hd.iter().all(|v| v.is_finite())
                && map.room_at(x, z).is_some_and(|room| map.rooms[room as usize].level == i32::from(id))
        };
        if local == 0 || remote == 0 || single.is_some_and(|id| id != local) {
            return false;
        }
        if local != remote {
            let Some(&(act, layer)) = self.0.get(&local) else { return false };
            if act != map.act || self.0.get(&remote) != Some(&(act, layer)) {
                return false;
            }
        }
        // A single-level feed already confirms the local room for same-level points.
        // Otherwise both positions must resolve in this very plan using its shared origin.
        ((single == Some(local) && local == remote) || local_hd.is_some_and(|hd| inside(local, hd)))
            && inside(remote, remote_hd)
    }
}

/// Only installed names and grouping data are needed. An offline schedule must never
/// determine whether a connected game can show a level or zone.
struct Terror {
    names: TerrorNames,
    strings: HashMap<String, String>,
}

impl Terror {
    fn load(levels: &[u8], read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>) -> Result<Self, String> {
        let text = |b: Vec<u8>| String::from_utf8_lossy(b.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&b)).into_owned();
        let names = TerrorNames::from_tables(levels, &read("data/global/excel/levelgroups.txt")?)?;
        let strings = string_table(&text(read("data/local/lng/strings/levels.json")?))?;
        Ok(Terror { names, strings })
    }

    /// The grouped zone list names of `levels` (string key -> enUS text; a missing key stays as written).
    fn names_of(&self, levels: &[u32]) -> Vec<String> {
        self.names.entries(levels).into_iter()
            .map(|e| self.names.key(e))
            .filter(|key| !key.is_empty())
            .map(|k| self.strings.get(k).cloned().unwrap_or_else(|| k.to_owned()))
            .collect()
    }
}

/// A string table (`[{ "Key": .., "enUS": .. }, ..]`) as Key -> enUS (first entry of a key kept).
fn string_table(json: &str) -> Result<HashMap<String, String>, String> {
    let v: serde_json::Value = serde_json::from_str(json).map_err(|e| format!("string table: {e}"))?;
    let mut out = HashMap::new();
    for e in v.as_array().ok_or("string table: not an array")? {
        if let (Some(k), Some(t)) = (e.get("Key").and_then(|x| x.as_str()), e.get(d2r_ui::waypoints_panel::DEFAULT_LANGUAGE).and_then(|x| x.as_str())) {
            out.entry(k.to_owned()).or_insert_with(|| t.to_owned());
        }
    }
    Ok(out)
}

/// Read the retained profile setting once per process, as for the other party map option.
/// Only controls the remote list. The local level is always shown in an active area.
fn show_terror_list() -> bool {
    static SHOW: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    !crate::ruleset::d2r() || *SHOW.get_or_init(|| {
        d2r_ui::bindings::game_keys::default_saved_games_dir()
            .and_then(|dir| std::fs::read(dir.join("Settings.json")).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .as_ref()
            .is_none_or(d2r_map::generation::automap::show_terror_zones_from_settings_json)
    })
}

impl super::Automap {
    /// Use the confirmed hero room from the world snapshot. A cached plan's reveal
    /// may still refer to the last frame before travel, so it cannot identify the area.
    pub fn terror_lines(&self, game: Option<&TerrorGame>, current: Option<u16>, assets: &Assets) -> Vec<String> {
        let (Some(live), Some(game), Some(current)) = (&self.live, game, current) else { return Vec::new() };
        if !live.map.visible || live.map.ready.is_none() {
            return Vec::new();
        }
        let installed = live.map.terror.as_ref().and_then(|t| t.as_ref().ok());
        terror_hud(game, current, live.map.show_terror_zones, installed, &assets.strings)
    }
}

fn terror_hud(
    game: &TerrorGame, current: u16, show_list: bool, installed: Option<&Terror>, strings: &HashMap<String, String>,
) -> Vec<String> {
    let names = if show_list && !game.contains(current) && let Some(t) = installed {
        t.names_of(&game.active.iter().map(|a| a.0).collect::<Vec<_>>())
    } else {
        Vec::new()
    };
    let s = |k: &'static str| strings.get(k).map_or(k, String::as_str);
    d2r_map::generation::automap::terror_info_lines(
        true, show_list, u32::from(current), &game.active, &names, s("DesecratedAutomapLevel"), s("DesecratedHUDRemainder"),
    )
}

/// Some installed group names wrap the entire label in a Diablo colour escape.
/// Ui::text draws plain glyphs, so remove that wrapper before measuring the row.
/// Keep the HUD style for ordinary names and for an unavailable palette entry.
fn terror_label<'a>(assets: &Assets, text: &'a str, mut style: d2r_ui::text::Style) -> (&'a str, d2r_ui::text::Style) {
    if let Some(run) = text.strip_prefix("ÿc").and_then(|s| s.strip_suffix("ÿc0"))
        && let Some(code) = run.chars().next()
    {
        let label = &run[code.len_utf8()..];
        if let Some(tint) = d2r_ui::item_tooltip::code_tint(code)
            && let Some(color) = jsonc::color_of(assets.var("TooltipStyle").get(tint.key()))
        {
            style.color = color;
        }
        return (label, style);
    }
    (text, style)
}

fn classic_font_points(font_type: Option<&str>) -> f32 {
    match font_type.map(str::trim) {
        Some("6pt") => 5.0,
        Some("8pt") => 6.0,
        Some("10pt") | Some("10ptF") => 7.5,
        Some("12pt") | Some("12ptF") => 9.0,
        Some("16pt") | Some("16ptF") => 11.5,
        Some("24pt") => 17.0,
        Some("30pt") => 21.0,
        Some("42pt") => 29.0,
        _ => 8.5,
    }
}

/// Draw below the existing info stack and return the number of rows to reserve for durability warnings.
pub fn draw_terror_lines(u: &mut Ui<'_>, first: usize, lines: &[String]) -> usize {
    if lines.is_empty() {
        return 0;
    }
    let layout = u.assets.layout(hud::warnings_layout_for(u.mode));
    let field = |name: &str| jsonc::fields(&layout, u.profile(), name);
    let enabled = field("HUDWarnings").and_then(|f| f.get("showAutomapDesecratedLevel")?.as_bool());
    if enabled != Some(true) {
        return 0;
    }
    let Some(text) = field("TerrorZoneInfoText") else { return 0 };
    let null = serde_json::Value::Null;
    let style_val = match text.get("style") {
        Some(v) => v,
        None if u.mode.is_classic() => &null,
        None => return 0,
    };
    let mut style = style_of(style_val);
    if u.mode.is_classic() {
        let font_type = text.get("fontType").and_then(serde_json::Value::as_str).map(str::trim).filter(|s| !s.is_empty());
        if style_val.is_null() {
            style.h = d2r_ui::text::HAlign::Right;
            style.v = d2r_ui::text::VAlign::Top;
        }
        if style_val.get("pointSize").is_none() {
            style.size = classic_font_points(font_type);
        } else if font_type.is_none() {
            let hd_ratio = u.mode.layout_height() / d2r_ui::ui::LAYOUT_HEIGHT;
            style.size *= hd_ratio;
            if let Some((_, off)) = &mut style.shadow {
                off[0] *= hd_ratio;
                off[1] *= hd_ratio;
            }
        }
    }
    let stack = hud::info_stack(u);
    let height = u.px(stack.pitch);
    let vp = u.viewport();
    for (i, line) in lines.iter().enumerate() {
        let o = u.anchored(stack.anchor, [stack.right, stack.top + (first + i) as f32 * stack.pitch]);
        let (label, row) = terror_label(u.assets, line, style);
        u.text(label, &row, Rect::new(vp.x, o[1], (o[0] - vp.x).clamp(0., vp.w), height));
    }
    lines.len()
}

#[cfg(test)]
mod pending_walk_tests {
    use super::*;
    use d2r_map::generation::automap::{Cell, Room, KIND_FLOOR};

    #[test]
    fn keeps_subtile_changes_and_returns_but_skips_invalid_and_repeated_positions() {
        let mut walk = PendingWalk::default();
        let a = [840., 660.];
        let b = [840.25, 660.];
        for hd in [a, a, [f32::NAN, 1.], a, b, [0., f32::INFINITY], b, a] {
            walk.record(hd);
        }
        assert_eq!(walk.0, [a, b, a]);
    }

    #[test]
    fn pending_walk_retains_a_clipped_mark_across_a_level_round_trip() {
        use d2r_map::generation::automap::KIND_WALL;
        let cell = |tile, kind, n, a, b| Cell { tile, kind, n, cands: [a, b, 0, 0], lower: false };
        let room = |level, rect, cells| Room { level, rect, cells, at_init: false, warp: 0 };
        let map = AutomapGrid {
            cells: vec![
                cell([6., 7.], KIND_WALL, 2, 20, 38),
                cell([7., 7.], KIND_WALL, 2, 20, 38),
                cell([7., 1.], KIND_WALL, 2, 21, 39),
                cell([6., 8.], KIND_WALL, 2, 21, 39),
                cell([5., 8.], KIND_FLOOR, 1, 307, 0),
                cell([9., 3.], KIND_WALL, 1, 21, 0),
                cell([8., 4.], KIND_WALL, 1, 22, 0),
            ],
            rooms: vec![
                room(27, [0, 0, 8, 8], 0..3),
                room(27, [0, 8, 8, 8], 3..5),
                room(28, [8, 0, 8, 8], 5..7),
            ],
            near: vec![vec![0, 1, 2]; 3],
            level_rooms: vec![(27, vec![0, 1]), (28, vec![2])],
            ..Default::default()
        };
        let start = [74., 74.];
        let mut walk = PendingWalk::default();
        for p in [start, [79., 74.], [81., 74.]] {
            walk.record(p);
        }
        let mut r = Reveal::with_rule(&map, RevealRule::Screen);
        assert_eq!(walk.replay(&map, &mut r), 3);
        // The first room's walls precede the second room's floor. That
        // singleton must take the third roll before its own room's wall.
        assert_eq!(r.cell_order(), [0, 1, 4, 3, 5, 6]);
        assert_eq!((r.chosen(1), r.chosen(3)), (20, 21));
        // Cell 2 entered the right margin before the crossing, below the
        // movement threshold. Only the two other-level cells were admitted.
        assert!(r.is_drawn(2));
        assert_eq!(r.chosen(2), UNCHOSEN);
        // At the start position cell 2 is clipped again (x = 880). Its
        // retained mark takes roll seven after both single-choice walls.
        assert!(r.update(&map, start));
        assert_eq!(r.cell_order(), [0, 1, 4, 3, 5, 6, 2]);
        assert_eq!(r.chosen(2), 21);
    }

    #[test]
    fn every_build_completion_point_matches_live_reveal_and_the_next_roll() {
        // Two river tiles at the right edge enter the view for one frame.
        // The next update is west of the start, with both already offscreen.
        let map = AutomapGrid {
            cells: [[86., 62.], [87., 63.], [77., 66.]].map(|tile| {
                Cell { tile, cands: [6, 7, 8, 0], n: 3, kind: KIND_FLOOR, lower: false }
            }).to_vec(),
            rooms: vec![Room { rect: [76, 56, 16, 16], level: 2, cells: 0..3, at_init: false, warp: 0 }],
            near: vec![vec![0]],
            level_rooms: vec![(2, vec![0])],
            ..Default::default()
        };
        let path = [[840., 660.], [842., 660.], [842., 660.], [832., 660.]];
        let start = || Reveal::with_rule(&map, RevealRule::Screen);
        let mut live = start();
        for hd in path {
            live.update(&map, hd);
        }
        assert_eq!(live.cell_order(), [0, 1]);
        assert_eq!((live.chosen(0), live.chosen(1), live.chosen(2)), (6, 8, UNCHOSEN));
        for split in 0..=path.len() {
            let mut walk = PendingWalk::default();
            for &hd in &path[..split] {
                walk.record(hd);
            }
            let mut deferred = start();
            walk.replay(&map, &mut deferred);
            for &hd in &path[split..] {
                deferred.update(&map, hd);
            }
            assert_eq!(deferred.generation, live.generation);
            assert_eq!(deferred.cell_order(), live.cell_order());
            for id in 0..3 {
                assert_eq!(deferred.is_drawn(id), live.is_drawn(id));
                assert_eq!(deferred.chosen(id), live.chosen(id));
            }
            // This westward step exposes the third tile. Without the two
            // earlier rolls it would receive the first choice (6).
            assert!(deferred.update(&map, [824., 660.]));
            assert_eq!(deferred.chosen(2), 8);
        }
    }
}

#[cfg(test)]
mod object_draw_tests {
    use super::*;

    #[test]
    fn live_replacements_require_an_admitted_sprite_and_refresh_at_the_boundary() {
        let atlas = HashMap::from([(311, [0.; 4]), (339, [1.; 4])]);
        let shrine = ObjectIcon { plan_hd: [5., 0.], cel: 311, replace_static: Some(310) };
        let missing = ObjectIcon { cel: 308, ..shrine };
        let invalid = ObjectIcon { plan_hd: [f32::NAN, 0.], ..shrine };
        let start = 123;
        for draws in [
            ObjectDraws::prepare(&[shrine], &atlas, 0),
            ObjectDraws::prepare(&[missing, invalid], &atlas, OBJECT_SLOTS),
            ObjectDraws::prepare(&[], &atlas, OBJECT_SLOTS),
        ] {
            assert!(draws.instances.is_empty());
            assert!(!draws.suppresses([0., 0.], 310));
            assert_eq!(draws.replacement_hash(start), start);
        }
        let inside = ObjectDraws::prepare(&[missing, invalid, shrine], &atlas, 1);
        assert_eq!(inside.instances.len(), 1);
        assert!(inside.suppresses([0., 0.], 310));
        assert!(!inside.suppresses([0., 0.], 309));
        let outside = ObjectDraws::prepare(&[ObjectIcon { plan_hd: [5.25, 0.], ..shrine }], &atlas, 1);
        assert!(!outside.suppresses([0., 0.], 310));
        assert_ne!(inside.replacement_hash(start), outside.replacement_hash(start));

        let mut crowded = vec![ObjectIcon { cel: 339, replace_static: None, ..shrine }; OBJECT_SLOTS as usize];
        crowded.push(shrine);
        let overflow = ObjectDraws::prepare(&crowded, &atlas, OBJECT_SLOTS);
        assert_eq!(overflow.instances.len(), OBJECT_SLOTS as usize);
        assert!(!overflow.suppresses([0., 0.], 310));
        assert_eq!(overflow.replacement_hash(start), start);
        let admitted = ObjectDraws::prepare(&crowded[1..], &atlas, OBJECT_SLOTS);
        assert!(admitted.suppresses([0., 0.], 310));
        assert_eq!(admitted.replacement_hash(start), inside.replacement_hash(start));
    }

    #[test]
    fn drawn_two_cell_room_keeps_both_three_way_rolls_on_revisit() {
        use d2r_map::generation::automap::{Cell, Room, KIND_FLOOR, KIND_WALL};
        for at_init in [false, true] {
            // Store the wall first. The first two rolls are both even but differ modulo three.
            let map = AutomapGrid {
                cells: vec![
                    Cell { tile: [2., 3.], cands: [60, 70, 71, 0], n: 3, kind: KIND_WALL, lower: false },
                    Cell { tile: [3., 2.], cands: [6, 7, 8, 0], n: 3, kind: KIND_FLOOR, lower: false },
                ],
                rooms: vec![Room { rect: [0, 0, 8, 8], level: 1, cells: 0..2, at_init, warp: 0 }],
                near: vec![vec![0]],
                level_rooms: vec![(1, vec![0])],
                ..Default::default()
            };
            let mut reveal = Reveal::with_rule(&map, RevealRule::Screen);
            assert_eq!(reveal.update(&map, [30., 30.]), !at_init);
            assert_eq!(reveal.cell_order(), &[1, 0]);
            let expected = [([3., 2.], 6), ([2., 3.], 71)];
            assert_eq!(reveal.drawn_cells_with_full_reveal(&map, None, false), expected);
            assert!(!reveal.update(&map, [50., 30.]));
            assert_eq!(reveal.drawn_cells_with_full_reveal(&map, Some(1), false), expected);
            assert_eq!(reveal.drawn_cells_with_full_reveal(&map, None, false), expected);
        }
    }

    #[test]
    #[ignore = "installed automap sprites and DX12 under gpu_run"]
    fn dx12_only_visible_live_sprites_replace_discovered_objects() {
        use d2r_map::generation::automap::{Cell, Room, KIND_OBJECT};
        d2r_assets::gamefiles::require();
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12;
        let instance = wgpu::Instance::new(desc);
        let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
        // Keep the installed shrine sprite clear of the player arrow.
        let grid = AutomapGrid {
            cells: vec![Cell { tile: [12., 12.], cands: [310, 0, 0, 0], n: 1, kind: KIND_OBJECT, lower: false }],
            cels: vec![310],
            rooms: vec![Room { rect: [0, 0, 24, 24], level: 2, cells: 0..1, at_init: true, warp: 0 }],
            near: vec![vec![0]],
            level_rooms: vec![(2, vec![0])],
            ..Default::default()
        };
        let mut map = Automap::from_map(&device, &queue, wgpu::TextureFormat::Rgba8Unorm, grid, Path::new(""), Layout::Center).unwrap();
        map.release_gpu();
        map.party_slots = 1;
        map.update(&device, &queue, [60., 0., 180.]);
        let ready = map.ready.as_ref().unwrap();
        assert_eq!(ready.object_slots, OBJECT_SLOTS);
        assert!(ready.slots.contains_key(&310) && ready.slots.contains_key(&311));
        let bg = vec![48; 960 * 540 * 4];
        let render = |objects: &[ObjectIcon], expected| {
            let rgba = d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &bg, 960, 540, |encoder, target| {
                map.encode_with_party_and_objects(&queue, encoder, target, 960, 540, &[], objects);
            }).unwrap();
            assert_eq!(ready.written.get().1, expected);
            rgba
        };
        let base = render(&[], 1);
        let icon = ObjectIcon { plan_hd: [120., 120.], cel: 311, replace_static: Some(310) };
        let active = render(&[icon], 0);
        let changed = base.chunks_exact(4).zip(active.chunks_exact(4)).filter(|(a,b)| a != b).count();
        assert!(changed > 0);
        eprintln!("automap live replacement changed {changed} pixels");
        // Missing frames must restore the exact static image, even directly after a live draw.
        assert!(render(&[ObjectIcon { cel: u16::MAX, ..icon }], 1) == base);
        let mut full = vec![ObjectIcon { plan_hd: [10000., 10000.], ..icon }; OBJECT_SLOTS as usize];
        full.push(icon);
        assert!(render(&full, 1) == base);
        render(&[ObjectIcon { plan_hd: [125., 120.], ..icon }], 0);
        render(&[ObjectIcon { plan_hd: [125.25, 120.], ..icon }], 1);
        assert!(render(&[], 1) == base);
    }

    #[test]
    fn installed_revealed_sewer_stairs_follow_live_mode_across_return() {
        use d2r_map::generation::seed_pairing::UserSeed;
        use d2r_map::generation::seed_world::{PlanOptions, SeedGenerator};

        let files = d2r_assets::gamefiles::require();
        let mut read = |path: &str| files.read(path).map_err(|e| e.to_string());
        let tables = AutomapTables::load(&mut read).unwrap();
        let mut generator = SeedGenerator::open(files.mirror()).unwrap();
        let plan = generator.level_plan(UserSeed::CommandLine(3), 0, 92, &PlanOptions::default()).unwrap().plan;
        let stair = plan.preset_units.iter().find(|u| u.unit_type == 2 && u.objects_record == Some(366)).unwrap();
        let tile = stair.subtile.map(|n| n as f32 / 5.);
        let plan_hd = tile.map(|n| n * 10.);
        let map = AutomapGrid::build(&tables, &plan, &[], &mut read).unwrap();
        let mut reveal = Reveal::with_rule(&map, RevealRule::Screen);
        reveal.update(&map, plan_hd);
        assert!(reveal.current_room().is_some());
        let base = tables.object_cel(366).unwrap();
        assert_eq!(base, 223);
        assert!(DYNAMIC_LANDMARK_CELS.contains(&base));
        let sheet = read("data/hd/global/ui/automap/default02/tiles.sprite").unwrap();
        let (header, pixels) = d2r_assets::sprite::frame_rgba(&sheet, 23).unwrap();
        assert!(pixels.chunks_exact(4).any(|p| p[3] != 0));
        let atlas = HashMap::from([(base, [1., 1., header.frame_width as f32, header.height as f32])]);
        // Keep the explored map across deactivation, unload and reassignment.
        for (mode, expected) in [(Some(0), 0), (Some(2), 1), (Some(0), 0), (Some(2), 1), (None, 0), (Some(2), 1)] {
            let icon = mode.and_then(|m| crate::automap_marks::object_automap_cel(366, base, false, false, false, m))
                .map(|(cel, replace_static)| ObjectIcon { plan_hd, cel, replace_static });
            let draws = ObjectDraws::prepare(icon.as_slice(), &atlas, OBJECT_SLOTS);
            for level in [None, Some(92)] {
                let static_count = reveal.drawn_cells_with_full_reveal(&map, level, false).into_iter()
                    .filter(|(t, cel)| *t == tile && *cel == base && !draws.suppresses(*t, *cel))
                    .count();
                assert_eq!(static_count + draws.instances.len(), expected, "mode={mode:?}, full level={level:?}");
            }
        }
    }
}

#[cfg(test)]
#[path = "automap_draw/neutral_tests.rs"]
mod neutral_tests;

#[cfg(test)]
#[path = "automap_draw/wagon_tests.rs"]
mod wagon_tests;

#[cfg(test)]
#[path = "automap_draw/stair_tests.rs"]
mod stair_tests;

#[cfg(test)]
mod party_layer_tests {
    use super::*;
    use d2r_map::generation::automap::Room;
    use d2r_ui::assets::{Files, GameReader};

    fn adjacent(act: u8, left: i32, right: i32) -> AutomapGrid {
        let room = |level, x| Room { level, rect: [x, 0, 8, 8], cells: 0..0, at_init: false, warp: 0 };
        AutomapGrid { act, rooms: vec![room(left, 0), room(right, 8)], ..Default::default() }
    }

    #[test]
    fn installed_party_points_share_the_generated_monastery_origin() {
        use d2r_map::generation::seed_pairing::UserSeed;
        use d2r_map::generation::seed_world::{PlanOptions, SeedGenerator};

        let files = d2r_assets::gamefiles::require();
        let mut generator = SeedGenerator::open(files.mirror()).unwrap();
        let seed = UserSeed::CommandLine(2025993473);
        let (ids, why) = generator.border_group(seed, 0, 26).unwrap();
        assert_eq!(ids, [26, 27], "{why}");
        let joined = generator.joined_plan(seed, 0, &ids, &PlanOptions::default()).unwrap();
        let levels: Vec<_> = joined.levels.iter().map(|l| {
            let [x, z] = l.offset_tiles;
            let [w, h] = l.size_tiles;
            (l.name.clone(), [x, z, w, h].map(i64::from))
        }).collect();
        let mut read = |path: &str| files.read(path).map_err(|e| e.to_string());
        let tables = AutomapTables::load(&mut read).unwrap();
        let map = AutomapGrid::build(&tables, &joined.plan, &levels, &mut read).unwrap();
        let layers = OverlayTables::load(&mut read).party_layers;
        let project_room = |id| {
            let level = joined.levels.iter().find(|l| l.level == id).unwrap();
            let room = map.rooms.iter().find(|r| r.level == id).unwrap();
            let tile = [0, 1].map(|i| room.rect[i] + room.rect[2 + i] / 2);
            // Construct act subtiles independently from each level's own act origin.
            let subtiles = [0, 1].map(|i| {
                let act_tile = level.origin_tiles[i] + (tile[i] - level.offset_tiles[i]);
                f32::from(u16::try_from(act_tile * 5 + 2).unwrap())
            });
            let hd = super::super::plan_ground_hd(crate::world_feed::ground_hd(subtiles), joined.plan.origin_tiles);
            assert_eq!(hd, tile.map(|v| (v * 10 + 4) as f32));
            hd
        };
        let gate = project_room(26);
        let cloister = project_room(27);
        assert!(layers.allows(&map, 26, Some(gate), None, 27, cloister));
        assert!(layers.allows(&map, 27, Some(cloister), None, 26, gate));
        assert!(!layers.allows(&map, 26, Some(gate), None, 27, gate));
    }

    #[test]
    fn installed_party_layers_match_joined_rooms_across_the_seam() {
        let reader = GameReader::new().expect("installed files");
        let layers = OverlayTables::load(&mut |path| reader.read(path)).party_layers;
        // The two subtiles straddle the shared tile edge in the same act coordinate frame.
        let project = |p| super::super::plan_ground_hd(crate::world_feed::ground_hd(p), [800, 1000]);
        let left = project([4039., 5010.]);
        let right = project([4040., 5010.]);
        assert_eq!((left, right), ([78., 20.], [80., 20.]));
        for (act, a, b) in [(0, 26, 27), (0, 27, 28), (0, 32, 33), (3, 107, 108)] {
            let map = adjacent(act, i32::from(a), i32::from(b));
            assert!(layers.allows(&map, a, Some(left), None, b, right));
            assert!(layers.allows(&map, b, Some(right), Some(b), a, left));
        }
        let map = adjacent(0, 26, 27);
        assert!(!layers.allows(&map, 26, None, None, 27, right));
        assert!(!layers.allows(&map, 26, Some(left), Some(27), 27, right));
        assert!(!layers.allows(&map, 26, Some(right), None, 27, right));
        assert!(!layers.allows(&map, 26, Some(left), None, 27, left));
        assert!(!layers.allows(&map, 26, Some(left), None, 28, right));
        assert!(!layers.allows(&map, 26, Some(left), None, 27, [160., 20.]));
        assert!(!layers.allows(&map, 26, Some(left), None, 27, [f32::NAN, 20.]));
        assert!(!layers.allows(&adjacent(0, 26, 29), 26, Some(left), None, 29, right));
        assert!(!layers.allows(&adjacent(1, 26, 27), 26, Some(left), None, 27, right));
    }

    #[test]
    fn party_layers_distinguish_zero_from_missing_and_keep_the_same_level_path() {
        let map = adjacent(0, 26, 27);
        let left = [78., 20.];
        let right = [80., 20.];
        for bad in ["", "27\t0\t", "27\t0\tbad", "27\t1\t0", "27\t0\t0\n27\t0\t2"] {
            let levels = format!("Id\tAct\tLayer\n26\t0\t0\n{bad}\n");
            let layers = PartyLayers::parse(levels.as_bytes());
            assert!(!layers.allows(&map, 26, Some(left), None, 27, right));
            assert!(layers.allows(&map, 26, None, Some(26), 26, left));
            assert!(!layers.allows(&map, 26, None, None, 26, left));
            assert!(!layers.allows(&map, 26, None, Some(26), 26, right));
        }
    }
}

#[cfg(test)]
mod terror_tests {
    use super::*;
    use d2r_ui::assets::{Files, GameReader};

    #[test]
    fn tz_retail_group_escapes_and_localized_counts_are_not_literal_glyphs() {
        let reader = GameReader::new().expect("installed files");
        let tables = OverlayTables::load(&mut |path| reader.read(path)).terror.unwrap();
        let assets = Assets::load(Box::new(reader)).unwrap();
        let hud = assets.layout(hud::HUD_WARNINGS);
        let fields = jsonc::fields(&hud, &assets.profile, "TerrorZoneInfoText").unwrap();
        let style = style_of(&fields["style"]);
        let active = TerrorGame { active: vec![(39, 93), (111, 92), (118, 91), (123, 90)] };
        let rows = terror_hud(&active, 1, true, Some(&tables), &assets.strings);
        assert_eq!(rows.len(), 4);
        let (cow, colored) = terror_label(&assets, &rows[0], style);
        assert_eq!(cow, "a non-existent level");
        assert_eq!(Some(colored.color), jsonc::color_of(Some(&assets.var("FontColorOrange"))));
        assert_eq!(rows[1..], ["Frigid Highlands", "The Ancients' Way", "Temple Halls"]);
        let (plain, plain_style) = terror_label(&assets, &rows[1], style);
        assert_eq!((plain, plain_style.color), ("Frigid Highlands", style.color));

        // Sixteen distinct groups, then a second floor of the same group.
        let active = (1..=12).chain(17..=21).map(|id| (id, 84)).collect();
        let zone = TerrorGame { active };
        let remote = terror_hud(&zone, 40, true, Some(&tables), &assets.strings);
        assert_eq!(remote.len(), 16);
        assert_eq!(remote[15], "+1 more");
        let formats = HashMap::from([
            ("DesecratedAutomapLevel".to_owned(), "%d (level)".to_owned()),
            ("DesecratedHUDRemainder".to_owned(), "remaining %d".to_owned()),
        ]);
        assert_eq!(terror_hud(&zone, 40, true, Some(&tables), &formats)[15], "remaining 1");
        assert_eq!(terror_hud(&zone, 21, false, Some(&tables), &formats), ["84 (level)"]);
    }

    #[test]
    fn installed_names_group_in_wire_order_and_local_values_are_authoritative() {
        d2r_assets::gamefiles::require();
        let reader = GameReader::new().expect("installed files");
        let tables = OverlayTables::load(&mut |path| reader.read(path)).terror.unwrap();
        let assets = Assets::load(Box::new(reader)).unwrap();
        let game = TerrorGame { active: vec![(34, 86), (2, 73), (35, 91), (65535, 80)] };
        let lines = |current, show| terror_hud(&game, current, show, Some(&tables), &assets.strings);
        assert_eq!(lines(1, true), ["Catacombs", "Blood Moor"]);
        assert!(lines(1, false).is_empty());
        assert_eq!(lines(35, false), ["Terrorized: 91"]);
        assert_eq!(terror_hud(&game, 2, true, None, &assets.strings), ["Terrorized: 73"]);
        assert!(terror_hud(&game, 1, true, None, &assets.strings).is_empty());
        assert!(super::super::Automap::default().terror_lines(Some(&game), Some(2), &assets).is_empty());
    }

    #[test]
    fn classic_draw_terror_lines_stays_in_viewport_and_scales_point_size() {
        use d2r_ui::assets::UiMode;
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};
        let reader = GameReader::new().expect("installed files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut st = UiState::default();
        let input = Input::default();
        let viewport = Rect::new(240., 0., 1440., 1080.);
        let classic = UiMode::classic(viewport, [800., 600.]);
        let lines = ["Blood Moor".to_owned(), "Catacombs".to_owned()];

        let mut hd_ui = Ui::new(&assets, &mut fonts, &input, &mut st, 1920, 1080);
        assert_eq!(draw_terror_lines(&mut hd_ui, 1, &lines), lines.len());
        let hd_max_h = hd_ui.list.quads.iter().map(|q| q.dst[3]).fold(0.0f32, f32::max);
        assert!(hd_max_h > 0.);

        assets.put_layout(
            hud::HUD_WARNINGS_CLASSIC,
            serde_json::json!({
                "type": "HUDWarningsPanel",
                "name": "HUDWarnings",
                "fields": { "anchor": { "x": 1.0, "y": 0.0 }, "rect": { "x": -12, "y": 4 }, "showAutomapDesecratedLevel": true },
                "children": [
                    { "type": "LayoutItemWidget", "name": "BatteryInfoTextWrapper", "fields": { "marginTop": 4, "minHeight": 16, "marginBottom": 4 } },
                    {
                        "type": "LayoutItemWidget",
                        "name": "InfoTextWrapper",
                        "fields": { "marginRight": 4, "marginTop": 0, "minHeight": 16 },
                        "children": [
                            { "type": "TextBoxWidget", "name": "TerrorZoneInfoText", "fields": { "style": { "pointSize": 26, "alignment": { "h": "right", "v": "top" } } } }
                        ]
                    }
                ]
            }),
        );

        let mut classic_ui = Ui::new(&assets, &mut fonts, &input, &mut st, 1920, 1080).with_mode(classic);
        assert_eq!(draw_terror_lines(&mut classic_ui, 1, &lines), lines.len());
        let stack = hud::info_stack(&classic_ui);
        let expected_right = classic_ui.anchored(stack.anchor, [stack.right, stack.top])[0];
        let (classic_list, _, _) = classic_ui.finish();
        let classic_quads = &classic_list.quads;
        assert!(!classic_quads.is_empty());
        for q in classic_quads {
            assert!(
                q.dst[0] >= viewport.x && q.dst[0] + q.dst[2] <= expected_right + 4. && q.dst[1] >= viewport.y && q.dst[1] + q.dst[3] <= viewport.bottom(),
                "classic terror glyph {:?} escaped viewport {viewport:?} (right {expected_right})",
                q.dst
            );
            assert!(q.dst[3] <= hd_max_h * 1.5, "classic glyph height {} must not blow up by 3.6x (hd {hd_max_h})", q.dst[3]);
        }
    }
}

/// The world host can close or replace its plan while a worker is loading tables.
/// Share only the immutable plan pieces and their matching level rectangles.
struct GridSource<'a> {
    pieces: Arc<PlanPieces>,
    levels: PlanLevels<'a>,
}

impl<'a> GridSource<'a> {
    fn capture(provider: &PieceProvider, levels: PlanLevels<'a>) -> Option<Self> {
        let PieceProvider::Plan(pieces) = provider else { return None };
        Some(Self { pieces: Arc::clone(pieces), levels })
    }

    fn build(self, read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>) -> Result<AutomapGrid, String> {
        let tables = AutomapTables::load(&mut *read).map_err(|e| e.to_string())?;
        AutomapGrid::build(&tables, &self.pieces.plan, self.levels, read).map_err(|e| e.to_string())
    }
}

fn current_grid_source() -> Option<GridSource<'static>> {
    // The host publishes the level list before the engine and clears the engine
    // first on close. Hold its read guard through both reads, never through IO.
    let engine = d2r_render::world_host::plan_engines::ENGINE.read().unwrap_or_else(|p| p.into_inner());
    GridSource::capture(&engine.as_ref()?.inputs().pieces, super::generated::plan_levels())
}

#[test]
fn pending_grid_keeps_the_requested_plan_and_level_rectangles() {
    // The plan's fallback level is 2. Only the captured level rectangle
    // places this room in level 3 after its provider has gone away.
    let empty = vec![0_u32; 81];
    let mut floor = empty.clone();
    floor[0] = 1;
    let pieces = Arc::new(PlanPieces {
        plan: serde_json::from_value(serde_json::json!({
            "act": 0, "level": 2, "seed": 0, "sizeCells": [1, 1],
            "pieces": [], "presetUnits": [], "levelPoints": [],
            "wild": {"cells": [], "substitutions": [], "pathStarts": [], "roomFlags": [], "units": [],
                "rooms": [{"x": 0, "y": 0, "initSeed": 0, "postThemeSeed": [0, 0],
                    "themeMask": 0, "shrineTheme": 0, "floor": floor, "wall": empty, "tileType": empty}]}
        })).unwrap(),
        layout: serde_json::Value::Null,
        layout_sha256: String::new(),
        tiles: [8, 8],
    });
    let shared = Arc::downgrade(&pieces);
    let levels = [("West".to_owned(), [0, 0, 8, 8])];
    let source = GridSource::capture(&PieceProvider::Plan(pieces), &levels).unwrap();
    assert_eq!(shared.strong_count(), 1);
    let grid = source.build(&mut |path| {
        let text = match path {
            "data/global/excel/automap.txt" => "LevelName|TileName|Style|StartSequence|EndSequence|Cel1|Cel2|Cel3|Cel4\n1 Wilderness|fl|-1|-1|-1|20|-1|-1|-1",
            "data/global/excel/levels.txt" => "Id|LevelType|DrlgType|LevelName\n3|2|3|West",
            "data/global/excel/objects.txt" => "Class|Name|AutoMap",
            "data/global/excel/lvlprest.txt" => "Name|Def",
            "data/global/excel/objpreset.txt" => "Act|Index|ObjectClass",
            _ => return Err(format!("unexpected read of {path}")),
        };
        Ok(text.replace('|', "\t").into_bytes())
    }).unwrap();
    assert!(shared.upgrade().is_none());
    assert_eq!(grid.rooms.len(), 1);
    assert_eq!(grid.rooms[0].level, 3);
    assert_eq!(grid.cels, [20]);
}

impl Automap {
    /// Builds the plan's automap and its atlas; None when the feature is off or no plan runs.
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, legacy_root: &Path) -> Option<Self> {
        Self::new_with_party(device, queue, format, legacy_root, 0)
    }

    /// Reserve atlas frames and instance slots for the connected presentation adapter.
    pub fn new_with_party(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, legacy_root: &Path, party_slots: u32) -> Option<Self> {
        if !enabled() {
            println!("906 automap OFF (D2R_AUTOMAP=0)");
            return None;
        }
        let Some(source) = current_grid_source() else {
            println!("906 automap: no placement plan running; overlay map off");
            return None;
        };
        let t0 = std::time::Instant::now();
        let legacy = legacy_root.to_path_buf();
        let root = legacy.clone();
        let ahead = std::env::var("D2R_AUTOMAP_AHEAD").map_or(true, |v| v != "0");
        let (device, queue) = (device.clone(), queue.clone());
        let pending = crate::worker_stack::builder("automap")
            .spawn(move || {
                let mut read = reader(&root);
                let overlay = OverlayTables::load(&mut read);
                let map = source.build(&mut read)?;
                // The atlas (sprite reads) and the GPU objects on this thread, not at the first frame.
                let built = if ahead { Ready::with_map(&device, &queue, format, map, &mut read, party_slots).map(Built::Ready) } else { Ok(Built::Map(map)) };
                built.map(|b| (b, overlay))
            })
            .map_err(|e| eprintln!("906 automap WARNING overlay map off: build thread: {e}"))
            .ok()?;
        let env = |k: &str| std::env::var(k).ok().map(|v| v.trim().to_ascii_lowercase());
        let layout = match env("D2R_AUTOMAP_MODE").as_deref() {
            Some("left") => Layout::Left,
            Some("right") => Layout::Right,
            _ => Layout::Center,
        };
        let new = Settings::NEW_PROFILE;
        let opacity = env("D2R_AUTOMAP_OPACITY").and_then(|v| v.parse::<f32>().ok()).filter(|v| v.is_finite()).map_or(new.custom_opacity as f32, |v| v.clamp(0., 100.));
        let visible = env("D2R_AUTOMAP").as_deref() == Some("show");
        let fade = env("D2R_AUTOMAP_FADE").and_then(|v| Fade::parse(&v)).unwrap_or(new.fade);
        let center_when_cleared = env("D2R_AUTOMAP_CENTER").map_or(new.center_when_cleared, |v| v != "0");
        let show_terror_zones = env("D2R_AUTOMAP_TERROR").map_or_else(show_terror_list, |v| v != "0");
        let shift_keys = env("D2R_AUTOMAP_SHIFT").as_deref() != Some("0");
        println!(
            "906 automap overlay map: KEY M show/hide, Shift+M layout (centre/left/right), arrows shift ({}); building in the background; {} layout {}, Automap Opacity {}, Custom Opacity {opacity:.0}, Center When Cleared {} (D2R_AUTOMAP=0 off)",
            if shift_keys { "on" } else { "off" },
            if visible { "shown" } else { "hidden" },
            format!("{layout:?}").to_lowercase(),
            format!("{fade:?}").to_lowercase(),
            if center_when_cleared { "on" } else { "off" }
        );
        let settings = Settings { fade, custom_opacity: opacity.round() as i32, center_when_cleared };
        let options = Options::new(settings, layout != Layout::Center, visible);
        Some(Self {
            ready: None,
            pending: Some(PendingMap { task: pending, walk: PendingWalk::default() }),
            format,
            legacy,
            t0,
            player: [f32::NAN; 2],
            party_slots,
            visible,
            layout,
            view: super::View::default(),
            opacity,
            fade,
            center_when_cleared,
            show_terror_zones,
            full_reveal: false,
            terror: None,
            party_layers: PartyLayers::default(),
            options,
            seeded: false,
            shift_keys,
            parked: None,
            moved: false,
        })
    }

    /// Tests and frame dumps: the overlay of a map built by the caller (no placement plan, no background build),
    /// shown in `layout` with the new-profile settings; the env switches of [`Automap::new`] do not apply.
    pub fn from_map(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, map: AutomapGrid, legacy_root: &Path, layout: Layout) -> Result<Self, String> {
        let ready = Ready::with_map(device, queue, format, map, &mut reader(legacy_root), 0)?;
        let new = Settings::NEW_PROFILE;
        Ok(Self {
            ready: Some(ready),
            pending: None,
            format,
            legacy: legacy_root.to_path_buf(),
            t0: std::time::Instant::now(),
            player: [f32::NAN; 2],
            party_slots: 0,
            visible: true,
            layout,
            view: super::View::default(),
            opacity: new.custom_opacity as f32,
            fade: new.fade,
            center_when_cleared: new.center_when_cleared,
            show_terror_zones: true,
            full_reveal: false,
            terror: None,
            party_layers: PartyLayers::default(),
            options: Options::new(new, layout != Layout::Center, true),
            seeded: true,
            shift_keys: false,
            parked: None,
            moved: false,
        })
    }

    /// The window gives its device up (d2r-client `ui::automap`, device's release). The
    /// GPU objects go now, before the device's instance; the built map and its reveal stay on the CPU, and the next
    /// [`Automap::update`] makes the GPU objects again on its device with the same reveal. A background build
    /// still running made its objects on the old device ahead (hitch): `finish` makes them again.
    pub fn release_gpu(&mut self) {
        if let Some(r) = self.ready.take() {
            self.parked = Some((r.map, r.reveal));
        }
        if self.pending.is_some() {
            self.moved = true;
        }
    }

    /// The town pictures of the built map (0 while it builds).
    pub fn town_pictures(&self) -> usize {
        self.ready.as_ref().map_or(0, |r| r.towns.len())
    }

    /// Joins the finished background build and creates the GPU objects (once).
    fn finish(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        let _h = d2r_assets::hitch::span("automap finish");
        // A map parked at a device move gets its GPU objects on this device, with its reveal.
        if let Some((map, reveal)) = self.parked.take() {
            match Ready::with_map(device, queue, self.format, map, &mut reader(&self.legacy), self.party_slots) {
                Ok(mut r) => {
                    r.reveal = reveal;
                    println!("906 automap overlay map moved to the window's new device: {} rooms revealed kept", r.reveal.order().len());
                    self.ready = Some(r);
                }
                Err(e) => eprintln!("906 automap WARNING overlay map off after the device move: {e}"),
            }
        }
        if !self.pending.as_ref().is_some_and(|p| p.task.is_finished()) {
            return;
        }
        let Some(PendingMap { task, walk }) = self.pending.take() else { return };
        let built = match task.join() {
            Ok(r) => r,
            Err(_) => Err("build thread panicked".into()),
        };
        let built = built.map(|(b, overlay)| {
            self.party_layers = overlay.party_layers;
            self.terror_loaded(overlay.terror);
            b
        });
        // A map built ahead (default) is ready as it is; else the former frame-thread path.
        let moved = std::mem::take(&mut self.moved);
        match built.and_then(|b| match b {
            Built::Ready(r) if moved => Ready::with_map(device, queue, self.format, r.map, &mut reader(&self.legacy), self.party_slots),
            Built::Ready(r) => Ok(r),
            Built::Map(map) => Ready::with_map(device, queue, self.format, map, &mut reader(&self.legacy), self.party_slots),
        }) {
            Ok(mut r) => {
                let at_init = r.map.rooms.iter().filter(|x| x.at_init).count();
                let samples = walk.replay(&r.map, &mut r.reveal);
                println!(
                    "906 automap overlay map ready: {} rooms ({} revealed at level init, {} after {} replayed positions), {} cells, {} town pictures, {} cels in a {}x{} atlas, {} MAPTILE_HIDDEN tiles skipped (HYPOTHESIS), rooms near across levels: {}, {:.0} ms in the background",
                    r.map.rooms.len(),
                    at_init,
                    r.reveal.order().len(),
                    samples,
                    r.map.cells.len(),
                    r.towns.len(),
                    r.map.cels.len(),
                    r.atlas[0],
                    r.atlas[1],
                    r.map.hidden_skipped,
                    r.map.cross_level,
                    self.t0.elapsed().as_secs_f64() * 1e3
                );
                self.ready = Some(r);
            }
            Err(e) => eprintln!("906 automap WARNING overlay map off: {e}"),
        }
    }
}

impl Ready {
    fn with_map(device: &wgpu::Device, queue: &wgpu::Queue, format: wgpu::TextureFormat, map: AutomapGrid, read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>, party_slots: u32) -> Result<Self, String> {
        // Atlas: every cel any candidate names, dynamic live-object cels, then the marker; one sprite file read per group.
        let mut cels: Vec<u16> = map.cels.clone();
        let mut optional_cels: std::collections::HashSet<u16> = std::collections::HashSet::new();
        if party_slots != 0 {
            for &cel in &DYNAMIC_OBJECT_CELS {
                if !cels.contains(&cel) {
                    cels.push(cel);
                }
            }
            if dynamic_landmarks_on() {
                for &cel in &DYNAMIC_LANDMARK_CELS {
                    if !cels.contains(&cel) {
                        cels.push(cel);
                        optional_cels.insert(cel);
                    }
                }
            }
        }
        cels.push(MARKER);
        if party_slots != 0 {
            cels.extend(MARKER + 1..MARKER + u16::from(PARTY_FRAME_COUNT));
        }
        let cols = ATLAS_W / SLOT[0];
        let rows = (cels.len() as u32).div_ceil(cols).max(1);
        // Town pictures (module note): shelf rows below the cel slots, 1 px gutter.
        let town = town_frames(&map, read)?;
        let (mut sx, mut sy, mut sh) = (0u32, rows * SLOT[1], 0u32);
        let mut town_at = Vec::with_capacity(town.len());
        for t in &town {
            let (w, h) = (t.w + 2, t.h + 2);
            if w > ATLAS_W {
                return Err(format!("town cel {}: frame {}x{} wider than the atlas", t.cel.cel, t.w, t.h));
            }
            if sx + w > ATLAS_W {
                (sx, sy, sh) = (0, sy + sh, 0);
            }
            town_at.push([sx + 1, sy + 1]);
            sx += w;
            sh = sh.max(h);
        }
        let size = [ATLAS_W, sy + sh];
        let max = device.limits().max_texture_dimension_2d;
        if size[1] > max {
            return Err(format!("automap atlas {}x{} above the device limit {max}", size[0], size[1]));
        }
        let mut px = vec![0u8; (size[0] * size[1] * 4) as usize];
        let mut slots = HashMap::new();
        let mut sheets: HashMap<u16, Vec<u8>> = HashMap::new();
        for (k, &cel) in cels.iter().enumerate() {
            let (group, frame) = if (MARKER..MARKER + u16::from(PARTY_FRAME_COUNT)).contains(&cel) {
                (u16::MAX, u32::from(cel - MARKER))
            } else if cel <= MAX_CEL {
                (cel / 100, (cel % 100) as u32)
            } else {
                return Err(format!("cel {cel} outside the strips"));
            };
            if !sheets.contains_key(&group) {
                let path = if group == u16::MAX { "data/hd/global/ui/automap/units.sprite".to_owned() } else { format!("data/hd/global/ui/automap/default{group:02}/tiles.sprite") };
                match read(&path) {
                    Ok(bytes) => {
                        sheets.insert(group, bytes);
                    }
                    Err(_) if optional_cels.contains(&cel) => continue,
                    Err(e) => return Err(format!("{path}: {e}")),
                }
            }
            let (h, rgba) = match d2r_assets::sprite::frame_rgba(&sheets[&group], frame) {
                Ok(frame) => frame,
                Err(_) if cel > MARKER || optional_cels.contains(&cel) => continue,
                Err(e) => return Err(format!("automap sprite group {group} frame {frame}: {}", e.0)),
            };
            let (fw, fh) = (h.frame_width, h.height);
            if cel > MARKER && [fw, fh] != [68, 36] {
                continue;
            }
            if fw + 2 > SLOT[0] || fh + 2 > SLOT[1] {
                return Err(format!("cel {cel}: frame {fw}x{fh} larger than the atlas slot"));
            }
            let (x0, y0) = ((k as u32 % cols) * SLOT[0] + 1, (k as u32 / cols) * SLOT[1] + 1);
            for row in 0..fh {
                let d = (((y0 + row) * size[0] + x0) * 4) as usize;
                let s = (row * fw * 4) as usize;
                px[d..d + fw as usize * 4].copy_from_slice(&rgba[s..s + fw as usize * 4]);
            }
            slots.insert(cel, [x0 as f32, y0 as f32, fw as f32, fh as f32]);
        }
        drop(sheets);
        let mut towns = Vec::with_capacity(town.len());
        for (t, [x0, y0]) in town.iter().zip(town_at) {
            for row in 0..t.h {
                let d = (((y0 + row) * size[0] + x0) * 4) as usize;
                let s = (row * t.w * 4) as usize;
                px[d..d + t.w as usize * 4].copy_from_slice(&t.rgba[s..s + t.w as usize * 4]);
            }
            let p = t.cel.px;
            let quad = match t.classic {
                Some((cw, ch, ox, oy)) => [4. * (p[0] + ox) as f32 + CELL_SHIFT[0], 4. * (p[1] + oy - ch as i32) as f32 + CELL_SHIFT[1], 4. * cw as f32, 4. * ch as f32],
                None => [4. * p[0] as f32 + CELL_SHIFT[0], 4. * p[1] as f32 - t.h as f32 + CELL_SHIFT[1], t.w as f32, t.h as f32],
            };
            towns.push(Inst { world: [t.cel.centre[0] * 10., t.cel.centre[1] * 10.], src: [x0 as f32, y0 as f32, t.w as f32, t.h as f32], quad });
        }
        // Where each town picture lands, plan-local HD point + quad (px at scale 1).
        if let Some(t) = towns.first() {
            println!(
                "906 automap town quads: centre HD {:?}, (cel, quad) {:?}",
                t.world,
                town.iter().zip(&towns).map(|(f, i)| (f.cel.cel, i.quad.map(|v| v as i32))).collect::<Vec<_>>()
            );
        }
        drop(town);
        let extent = wgpu::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 };
        let tex = device.create_texture(&wgpu::TextureDescriptor { label: Some("1173 automap atlas"), size: extent, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST, texture_binding_view_dimension: None, view_formats: &[] });
        queue.write_texture(tex.as_image_copy(), &px, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size[0] * 4), rows_per_image: Some(size[1]) }, extent);
        drop(px); // file -> VRAM: no CPU copy kept
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("1173 automap"), source: wgpu::ShaderSource::Wgsl(WGSL.into()) });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor { label: Some("1173 automap uniform"), size: 80, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("1173 automap"),
            entries: &[
                wgpu::BindGroupLayoutEntry { binding: 0, visibility: wgpu::ShaderStages::VERTEX_FRAGMENT, ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 1, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }, count: None },
                wgpu::BindGroupLayoutEntry { binding: 2, visibility: wgpu::ShaderStages::FRAGMENT, ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering), count: None },
            ],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor { label: Some("1173 automap"), mag_filter: wgpu::FilterMode::Linear, min_filter: wgpu::FilterMode::Linear, ..Default::default() });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("1173 automap"),
            layout: &layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&tex.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("1173 automap"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let stride = std::mem::size_of::<Inst>() as u64;
        let attrs = wgpu::vertex_attr_array![0 => Float32x2, 1 => Float32x4, 2 => Float32x4];
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("1173 automap"),
            layout: Some(&pl),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[Some(wgpu::VertexBufferLayout { array_stride: stride, step_mode: wgpu::VertexStepMode::Instance, attributes: &attrs })] },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // 1118 / C++ 152 blend: colour SrcAlpha / OneMinusSrcAlpha, alpha One / OneMinusSrcAlpha.
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::SrcAlpha, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
                        alpha: wgpu::BlendComponent { src_factor: wgpu::BlendFactor::One, dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha, operation: wgpu::BlendOperation::Add },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            multiview_mask: None,
            cache: None,
        });
        let object_slots = if party_slots != 0 { OBJECT_SLOTS } else { 0 };
        let instances = device.create_buffer(&wgpu::BufferDescriptor { label: Some("1173 automap cells"), size: stride * (map.cells.len() as u64 + towns.len() as u64 + 1 + u64::from(party_slots) + u64::from(object_slots)), usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let reveal = Reveal::with_rule(&map, RevealRule::from_env());
        let overlay_renderer = super::super::automap_overlay_draw::AutomapOverlayRenderer::new(device, format);
        Ok(Self { map, reveal, pipeline, uniform, bind, instances, slots, atlas: [size[0] as f32, size[1] as f32], written: std::cell::Cell::new((0, 0, u64::MAX, 0)), towns, party_slots, object_slots, overlay_renderer })
    }
}

impl Automap {

    /// M: show / hide; Shift+M: next layout. Returns whether the key was taken. While the map is
    /// shown the arrow keys shift it (not taken: HOST POLICY, see the module header).
    pub fn key(&mut self, vk: usize, shift: bool) -> bool {
        if self.visible && self.shift_keys && self.options.key(vk) {
            let s = self.options.shift();
            println!("906 automap shift {} {} (automap units)", s.x, s.y);
            return false;
        }
        if vk != VK_M {
            return false;
        }
        if shift {
            self.layout = match self.layout {
                Layout::Center => Layout::Left,
                Layout::Left => Layout::Right,
                Layout::Right => Layout::Center,
            };
            self.visible = true;
        } else {
            self.visible = !self.visible;
        }
        println!("906 automap map {} layout {:?}", if self.visible { "shown" } else { "hidden" }, self.layout);
        true
    }

    /// `Home` (`VK_HOME = 0x24`) recenters a panned automap back onto the player.
    pub fn recenter(&mut self) -> bool {
        if !self.visible {
            return false;
        }
        let before = self.options.shift();
        if before.x == 0 && before.y == 0 {
            return false;
        }
        let prev = self.options.center_when_cleared;
        self.options.center_when_cleared = true;
        let minimap = self.layout != Layout::Center;
        let _ = self.options.frame(minimap, false);
        let _ = self.options.frame(minimap, true);
        self.options.center_when_cleared = prev;
        let after = self.options.shift();
        println!("906 automap recenter {} {} -> {} {} (Home)", before.x, before.y, after.x, after.y);
        true
    }

    /// Immediately reconcile `Options::frame` after a Tab / V toggle so
    /// `Center When Cleared` resets pan offset deterministically even on back-to-back toggles.
    pub fn sync_options(&mut self) {
        self.options();
    }

    /// Current automap pan offset in automap units `(x, y)` for verification.
    pub fn shift(&self) -> [i32; 2] {
        let s = self.options.shift();
        [s.x, s.y]
    }

    /// Per frame: the player's HD position `[x, y, z]` (plan-local) reveals rooms (always, also
    /// while the map is hidden, as the game's automap fills while walking).
    /// While the background build runs, distinct consecutive positions are replayed in order on ready.
    pub fn update(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, player: [f32; 3]) {
        self.options();
        self.player = [player[0], player[2]];
        self.finish(device, queue);
        let Some(r) = self.ready.as_mut() else {
            if let Some(pending) = &mut self.pending {
                pending.walk.record(self.player);
            }
            return;
        };
        let (rooms, cells) = (r.reveal.order().len(), r.reveal.cell_order().len());
        if r.reveal.update(&r.map, self.player) && (r.reveal.rule == RevealRule::Room || r.reveal.order().len() != rooms) {
            let room = r.reveal.current_room().unwrap_or(u32::MAX);
            println!("906 automap room {room}: {} rooms (+{}), {} cells (+{}) revealed", r.reveal.order().len(), r.reveal.order().len() - rooms, r.reveal.cell_order().len(), r.reveal.cell_order().len() - cells);
        }
    }

    /// main.rs HOOK (once, right after the host's first `sync_automap` wrote the stored values into the public fields):
    /// re-runs the client's game-start init (`Options::new`) from those fields, so a stored value is the start
    /// value and not an option change (H39 R1: a stored Center on the minimap gives No as the client's init does, not
    /// Everything through the change callback). Later calls do nothing; later changes (rows, Shift+M, Fade Automap)
    /// keep going through the callback in `options`.
    pub fn seed_settings(&mut self) {
        if std::mem::replace(&mut self.seeded, true) {
            return;
        }
        let settings = Settings { fade: self.fade, custom_opacity: self.opacity.round() as i32, center_when_cleared: self.center_when_cleared };
        self.options = Options::new(settings, self.layout != Layout::Center, self.visible);
        self.options();
        println!("906 automap settings seeded from the store: Automap Opacity {} -> {}, Custom Opacity {:.0}, Center When Cleared {}", format!("{:?}", settings.fade).to_lowercase(), format!("{:?}", self.options.mode()).to_lowercase(), self.opacity, if self.center_when_cleared { "on" } else { "off" });
    }

    /// Applies the public option fields (ui / env) and the layout and visibility to the client
    /// option state (`d2r_map::generation::automap_draw::Options::frame`).
    fn options(&mut self) {
        let minimap = self.layout != Layout::Center;
        self.options.fade = self.fade;
        self.options.custom_opacity = self.opacity;
        self.options.center_when_cleared = self.center_when_cleared;
        let changed = self.options.frame(minimap, self.visible);
        // The stored setting after the client's callback / minimap remap (ui reads it back).
        self.fade = self.options.fade;
        if changed {
            println!("906 automap Automap Opacity {} ({})", format!("{:?}", self.options.mode()).to_lowercase(), if minimap { "minimap" } else { "full screen" });
        }
    }

    fn terror_loaded(&mut self, terror: Result<Terror, String>) {
        if let Err(e) = &terror {
            eprintln!("906 automap WARNING Terror Zone names not loaded: {e}");
        }
        self.terror = Some(terror);
    }

    /// The "Fade Automap" command (no key bound here; ui binds commands): next Automap Opacity
    /// value, written back to `fade`.
    pub fn cycle_fade(&mut self) -> Fade {
        let v = self.options.cycle_fade();
        self.fade = v;
        println!("906 automap Automap Opacity {} (Fade Automap)", format!("{v:?}").to_lowercase());
        v
    }

    /// The mode's alpha for the player marker and cells outside the Center rings, and whether the
    /// Center rings apply.
    fn alpha(&self) -> (f32, bool) {
        self.options.alpha(self.ready.as_ref().map_or(0, |r| r.map.act))
    }

    pub fn revealed_rooms(&self) -> usize {
        self.ready.as_ref().map_or(0, |r| r.reveal.order().len())
    }

    /// The plan HD points of the revealed static cells (DS1 floor,
    /// wall and object cells) that draw `cel`, so a live mark can be compared with the static one beside it.
    pub fn static_cel_points(&self, cel: u16) -> Vec<[f32; 2]> {
        self.ready.as_ref().map_or_else(Vec::new, |r| {
            r.reveal.drawn_cells(&r.map).into_iter().filter(|(_, c)| *c == cel).map(|(t, _)| [t[0] * 10., t[1] * 10.]).collect()
        })
    }

    pub fn clip_rect_in_viewport(layout: Layout, viewport: [f32; 4]) -> ([f32; 4], f32) {
        let [vx, vy, vw, vh] = viewport;
        let ui = vh / 2160.;
        match layout {
            Layout::Center => ([vx, vy, vw, vh], ui),
            Layout::Left => ([vx, vy + 96. * ui, vw / 3., vh / 3.], ui * 0.5),
            Layout::Right => ([vx + vw * 2. / 3., vy + 78. * ui, vw / 3., vh / 3.], ui * 0.5),
        }
    }

    /// Pure-CPU layout clip rect `[x, y, w, h]` and scale for `layout` at output `w x h`.
    pub fn clip_rect(layout: Layout, w: f32, h: f32) -> ([f32; 4], f32) {
        Self::clip_rect_in_viewport(layout, [0., 0., w, h])
    }

    pub fn view_projection(layout: Layout, view: super::View, pan: [i32; 2], w: f32, h: f32) -> ([f32; 4], f32, [f32; 2]) {
        let vp = view.viewport.unwrap_or([0., 0., w, h]);
        let (clip, scale) = Self::clip_rect_in_viewport(layout, vp);
        let panel_shift_x = if layout == Layout::Center { view.classic_panel_shift_x } else { 0.0 };
        let shift = [pan[0] as f32 * 4. * scale - panel_shift_x, pan[1] as f32 * 4. * scale];
        (clip, scale, shift)
    }

    fn projection(&self, w: f32, h: f32) -> ([f32; 4], f32, [f32; 2]) {
        let s = self.options.shift();
        Self::view_projection(self.layout, self.view, [s.x, s.y], w, h)
    }

    /// Active immutable `AutomapGrid` once the background build has completed.
    pub fn grid(&self) -> Option<&AutomapGrid> {
        self.ready.as_ref().map(|r| &r.map)
    }

    /// Returns the screen-space projection parameters for custom vector overlays on this frame.
    pub fn overlay_transform(&self, w: u32, h: u32) -> Option<super::super::automap_overlay_draw::AutomapTransform> {
        let (alpha, rings) = self.alpha();
        if self.ready.is_none()
            || !self.visible
            || (alpha <= 0. && !rings)
            || w == 0
            || h == 0
            || !self.player.iter().all(|v| v.is_finite())
        {
            return None;
        }
        let (clip, scale, shift_px) = self.projection(w as f32, h as f32);
        Some(super::super::automap_overlay_draw::AutomapTransform {
            clip,
            target: [w as f32, h as f32],
            focus: self.player,
            scale,
            shift_px,
            minimap: self.layout != Layout::Center,
            opacity: alpha,
        })
    }

    /// Qualify a paired party point against the currently drawn plan.
    pub fn contains_party_point(&self, local: u16, local_hd: Option<[f32; 2]>, single: Option<u16>, remote: u16, remote_hd: [f32; 2]) -> bool {
        let Some(r) = self.ready.as_ref() else { return false };
        self.party_layers.allows(&r.map, local, local_hd, single, remote, remote_hd)
    }

    /// The output pixel of a plan-local HD point as the cell shader places a
    /// marker's centre (`MARKER_QUAD` is centred), the layout's scale, and the layout's clip rectangle. None while the
    /// map is not drawn or the point lies outside the layout's clip rectangle (the classic marker clip).
    pub fn screen_point(&self, plan_hd: [f32; 2], w: u32, h: u32) -> Option<([f32; 2], f32, [f32; 4])> {
        let (alpha, rings) = self.alpha();
        if self.ready.is_none() || !self.visible || (alpha <= 0. && !rings) || w == 0 || h == 0
            || !self.player.iter().chain(plan_hd.iter()).all(|v| v.is_finite()) {
            return None;
        }
        let (clip, scale, shift) = self.projection(w as f32, h as f32);
        let d = [plan_hd[0] - self.player[0], plan_hd[1] - self.player[1]];
        let rel = [(d[0] - d[1]) * 3.2 * scale, (0.5 * d[0] + 0.5 * d[1]) * 3.2 * scale];
        let p = [clip[0] + clip[2] * 0.5 - shift[0] + rel[0], clip[1] + clip[3] * 0.5 - shift[1] + rel[1]];
        (p[0] >= clip[0] && p[0] <= clip[0] + clip[2] && p[1] >= clip[1] && p[1] <= clip[1] + clip[3]).then_some((p, scale, clip))
    }

    /// Project a `plan_hd` marker position onto screen pixels
    /// using the exact WGSL vertex transform (`clip`, `scale`, `shift`, `(dx - dy, 0.5*(dx + dy)) * 3.2 * scale`).
    /// Returns `Some(([px, py], scale))` when the automap is visible and the point lies inside its clip rect.
    pub fn project_plan_hd(&self, plan_hd: [f32; 2], w: u32, h: u32) -> Option<([f32; 2], f32)> {
        let (alpha, rings) = self.alpha();
        if !self.visible
            || (alpha <= 0. && !rings)
            || w == 0
            || h == 0
            || !self.player.iter().all(|v| v.is_finite())
            || !plan_hd.iter().all(|v| v.is_finite())
        {
            return None;
        }
        let (clip, scale, shift) = self.projection(w as f32, h as f32);
        let dx = plan_hd[0] - self.player[0];
        let dy = plan_hd[1] - self.player[1];
        let px = clip[0] + clip[2] * 0.5 - shift[0] + (dx - dy) * (3.2 * scale);
        let py = clip[1] + clip[3] * 0.5 - shift[1] + (0.5 * dx + 0.5 * dy) * (3.2 * scale);
        if px < clip[0] || px > clip[0] + clip[2] || py < clip[1] || py > clip[1] + clip[3] {
            return None;
        }
        Some(([px, py], scale))
    }

    /// Draw onto `target` (`w x h`, the pipeline's format, loaded not cleared).
    pub fn encode(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, w: u32, h: u32) {
        self.encode_with_party(queue, encoder, target, w, h, &[]);
    }

    /// Town Bank `(level_id, plan_hd)` from the built plan's DS1 preset unit, if any.
    pub fn town_stash_hd(&self) -> Option<(i32, [f32; 2])> {
        self.ready.as_ref()?.map.town_stash.map(|(lvl, t)| (lvl, [t[0] * 10., t[1] * 10.]))
    }

    /// Levels.txt Id of the room the player currently stands in.
    pub fn current_level(&self) -> Option<i32> {
        let r = self.ready.as_ref()?;
        let room = r.reveal.current_room()?;
        r.map.rooms.get(room as usize).map(|rm| rm.level)
    }

    /// The normal automap pass with a transient party contribution. The local marker draws last.
    pub fn encode_with_party(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, w: u32, h: u32, party: &[PartyIcon]) {
        self.encode_with_party_and_objects(queue, encoder, target, w, h, party, &[]);
    }

    /// Automap pass with live server object icons (portals, shrines, wells, waypoints)
    /// drawn after town pictures and before unit crosses, plus static-cell suppression for changed shrines/wells.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_with_party_and_objects(&self, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, w: u32, h: u32, party: &[PartyIcon], objects: &[ObjectIcon]) {
        self.encode_with_party_objects_and_overlays(queue, encoder, target, w, h, party, objects, &[]);
    }

    /// Automap pass with live server objects AND custom Tier 2 Wasm vector overlay vertices rendered
    /// inside the same scissor-clipped render pass across Full Screen, Mini Map Left, and Mini Map Right.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_with_party_objects_and_overlays(
        &self,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &wgpu::TextureView,
        w: u32,
        h: u32,
        party: &[PartyIcon],
        objects: &[ObjectIcon],
        overlay_verts: &[super::super::automap_overlay_draw::OverlayVertex],
    ) {
        let Some(r) = self.ready.as_ref() else { return };
        let (alpha, rings) = self.alpha();
        if !self.visible || (alpha <= 0. && !rings) || w == 0 || h == 0 || !self.player.iter().all(|v| v.is_finite()) {
            return;
        }
        let stride = std::mem::size_of::<Inst>() as u64;
        let cur_lvl = self.current_level();
        let mut repl_hash = 0xcbf2_9ce4_8422_2325u64;
        repl_hash = (repl_hash ^ u64::from(self.full_reveal)).wrapping_mul(0x100_0000_01b3);
        if self.full_reveal {
            repl_hash = (repl_hash ^ (cur_lvl.unwrap_or(-1) as u64)).wrapping_mul(0x100_0000_01b3);
        }
        let objects = ObjectDraws::prepare(objects, &r.slots, r.object_slots);
        repl_hash = objects.replacement_hash(repl_hash);
        let (mut n, mut cells, generation, written_repl) = r.written.get();
        if generation != r.reveal.generation || written_repl != repl_hash {
            let full_level = if self.full_reveal { cur_lvl } else { None };
            let full_all = self.full_reveal && cur_lvl.is_none();
            let mut inst: Vec<Inst> = r
                .reveal
                .drawn_cells_with_full_reveal(&r.map, full_level, full_all) // Classic layer order (floors, walls, objects), d2r-map note
                .into_iter()
                .filter(|(_, cel)| *cel != UNCHOSEN)
                .filter(|(t, cel)| !objects.suppresses(*t, *cel))
                .filter_map(|(t, cel)| r.slots.get(&cel).map(|s| Inst { world: [t[0] * 10., t[1] * 10.], src: *s, quad: [-32., -112., 64., 128.] }))
                .collect();
            cells = inst.len() as u32;
            inst.extend_from_slice(&r.towns); // the layer's extras after its cells (module note)
            queue.write_buffer(&r.instances, 0, bytemuck::cast_slice(&inst));
            n = inst.len() as u32;
            r.written.set((n, cells, r.reveal.generation, repl_hash));
        }
        if !objects.instances.is_empty() {
            queue.write_buffer(&r.instances, n as u64 * stride, bytemuck::cast_slice(&objects.instances));
            n += objects.instances.len() as u32;
        }
        if r.party_slots != 0 && !party.is_empty() {
            let icons: Vec<Inst> = party.iter().filter_map(|icon| {
                if icon.frame >= PARTY_FRAME_COUNT || !icon.plan_hd.iter().all(|v| v.is_finite()) {
                    return None;
                }
                let cel = MARKER + u16::from(icon.frame);
                r.slots.get(&cel).map(|&src| Inst { world: icon.plan_hd, src, quad: MARKER_QUAD })
            }).take(r.party_slots as usize).collect();
            if !icons.is_empty() {
                queue.write_buffer(&r.instances, n as u64 * stride, bytemuck::cast_slice(&icons));
                n += icons.len() as u32;
            }
        }
        let marker = Inst { world: self.player, src: r.slots[&MARKER], quad: MARKER_QUAD };
        queue.write_buffer(&r.instances, n as u64 * stride, bytemuck::bytes_of(&marker));
        let (clip, scale, shift) = self.projection(w as f32, h as f32);
        let o = FadeOpacity::default();
        #[rustfmt::skip]
        let u: [f32; 20] = [
            clip[0], clip[1], clip[2], clip[3],
            self.player[0], self.player[1], scale, alpha,
            w as f32, h as f32, r.atlas[0], r.atlas[1],
            if rings { 1. } else { 0. }, o.min, o.low, o.high,
            alpha, shift[0], shift[1], cells as f32,
        ];
        queue.write_buffer(&r.uniform, 0, bytemuck::cast_slice(&u));
        // C++ LONG conversion truncates the clipped endpoints.
        let x0 = (clip[0].max(0.) as u32).min(w);
        let y0 = (clip[1].max(0.) as u32).min(h);
        let x1 = ((clip[0] + clip[2]).max(0.) as u32).min(w);
        let y1 = ((clip[1] + clip[3]).max(0.) as u32).min(h);
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("1173 automap"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: target, depth_slice: None, resolve_target: None, ops: wgpu::Operations { load: wgpu::LoadOp::Load, store: wgpu::StoreOp::Store } })],
            ..Default::default()
        });
        pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
        pass.set_pipeline(&r.pipeline);
        pass.set_bind_group(0, &r.bind, &[]);
        pass.set_vertex_buffer(0, r.instances.slice(..));
        pass.draw(0..6, 0..n + 1);
        if !overlay_verts.is_empty() {
            r.overlay_renderer.draw_into_pass(queue, &mut pass, overlay_verts);
        }
    }

    /// Headless: the same pass over a copy of a dumped RGBA8 frame (`Rgba8Unorm` pipeline).
    pub fn composite_rgba(&self, device: &wgpu::Device, queue: &wgpu::Queue, rgba: &[u8], w: u32, h: u32) -> Result<Vec<u8>, String> {
        let (alpha, rings) = self.alpha();
        if !self.visible || (alpha <= 0. && !rings) || self.ready.is_none() {
            return Ok(rgba.to_vec());
        }
        let size = wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 };
        let tex = device.create_texture(&wgpu::TextureDescriptor { label: Some("1173 automap composite"), size, mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D2, format: wgpu::TextureFormat::Rgba8Unorm, usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC, texture_binding_view_dimension: None, view_formats: &[] });
        queue.write_texture(tex.as_image_copy(), rgba, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(w * 4), rows_per_image: Some(h) }, size);
        let row = (w * 4).div_ceil(256) * 256;
        let buf = device.create_buffer(&wgpu::BufferDescriptor { label: Some("1173 automap readback"), size: row as u64 * h as u64, usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false });
        let mut e = device.create_command_encoder(&Default::default());
        self.encode(queue, &mut e, &tex.create_view(&Default::default()), w, h);
        e.copy_texture_to_buffer(tex.as_image_copy(), wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: Some(h) } }, size);
        queue.submit([e.finish()]);
        let (tx, rx) = std::sync::mpsc::channel();
        buf.slice(..).map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r.is_ok());
        });
        let t0 = std::time::Instant::now();
        loop {
            let _ = device.poll(wgpu::PollType::Poll);
            match rx.try_recv() {
                Ok(true) => break,
                Ok(false) => return Err("1173 automap readback map failed".into()),
                Err(_) if t0.elapsed() > std::time::Duration::from_secs(10) => return Err("1173 automap readback timeout".into()),
                Err(_) => std::thread::yield_now(),
            }
        }
        let m = buf.slice(..).get_mapped_range().map_err(|e| e.to_string())?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h as usize {
            out.extend_from_slice(&m[y * row as usize..y * row as usize + w as usize * 4]);
        }
        Ok(out)
    }
}

#[cfg(test)]
mod viewport_tests {
    use super::*;
    use d2r_ui::assets::UiMode;

    #[test]
    fn clip_rect_in_viewport_anchors_1066x600_and_ultrawide_pillarbox() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} vs {b}");

        let (c_wide, s_wide) = Automap::clip_rect_in_viewport(Layout::Center, [0., 0., 1066., 600.]);
        assert_eq!(c_wide, [0., 0., 1066., 600.]);
        near(s_wide, 600. / 2160.);

        let (l_wide, sl_wide) = Automap::clip_rect_in_viewport(Layout::Left, [0., 0., 1066., 600.]);
        near(l_wide[0], 0.);
        near(l_wide[1], 96. * (600. / 2160.));
        near(l_wide[2], 1066. / 3.);
        near(l_wide[3], 200.);
        near(sl_wide, 0.5 * (600. / 2160.));

        let (r_wide, sr_wide) = Automap::clip_rect_in_viewport(Layout::Right, [0., 0., 1066., 600.]);
        near(r_wide[0], 1066. * 2. / 3.);
        near(r_wide[0] + r_wide[2], 1066.);
        near(r_wide[1], 78. * (600. / 2160.));
        near(r_wide[3], 200.);
        near(sr_wide, 0.5 * (600. / 2160.));

        let uw_vp = [320., 0., 1920., 1080.];
        let (c_uw, s_uw) = Automap::clip_rect_in_viewport(Layout::Center, uw_vp);
        assert_eq!(c_uw, uw_vp);
        near(s_uw, 0.5);

        let (l_uw, _) = Automap::clip_rect_in_viewport(Layout::Left, uw_vp);
        near(l_uw[0], 320.);
        near(l_uw[1], 48.);
        near(l_uw[2], 640.);
        near(l_uw[3], 360.);

        let (r_uw, _) = Automap::clip_rect_in_viewport(Layout::Right, uw_vp);
        near(r_uw[0], 1600.);
        near(r_uw[0] + r_uw[2], 2240.);
        near(r_uw[1], 39.);
        near(r_uw[2], 640.);
        near(r_uw[3], 360.);
    }

    #[test]
    fn classic_view_projection_shifts_center_by_stock_panel_offset_only() {
        let near = |a: f32, b: f32| assert!((a - b).abs() < 1e-3, "{a} vs {b}");

        let mode_600 = UiMode::classic(Rect::new(0., 0., 1066., 600.), [1066., 600.]);
        let left_v = super::super::View::for_ui_mode(mode_600, true, false);
        let right_v = super::super::View::for_ui_mode(mode_600, false, true);
        let both_v = super::super::View::for_ui_mode(mode_600, true, true);

        let (clip_l, _, shift_l) = Automap::view_projection(Layout::Center, left_v, [0, 0], 1066., 600.);
        assert_eq!(clip_l, [0., 0., 1066., 600.]);
        near(shift_l[0], -200.0);
        near(clip_l[0] + clip_l[2] * 0.5 - shift_l[0], 733.0);

        let (clip_r, _, shift_r) = Automap::view_projection(Layout::Center, right_v, [0, 0], 1066., 600.);
        near(shift_r[0], 200.0);
        near(clip_r[0] + clip_r[2] * 0.5 - shift_r[0], 333.0);

        let (_, _, shift_both) = Automap::view_projection(Layout::Center, both_v, [0, 0], 1066., 600.);
        assert_eq!(shift_both, [0., 0.]);

        let (_, _, shift_mini_l) = Automap::view_projection(Layout::Left, left_v, [0, 0], 1066., 600.);
        let (_, _, shift_mini_r) = Automap::view_projection(Layout::Right, right_v, [0, 0], 1066., 600.);
        assert_eq!(shift_mini_l, [0., 0.]);
        assert_eq!(shift_mini_r, [0., 0.]);

        let mode_uw = UiMode::classic(Rect::new(320., 0., 1920., 1080.), [1066., 600.]);
        let uw_left = super::super::View::for_ui_mode(mode_uw, true, false);
        let (clip_uw, scale_uw, shift_uw) = Automap::view_projection(Layout::Center, uw_left, [10, -5], 2560., 1080.);
        assert_eq!(clip_uw, [320., 0., 1920., 1080.]);
        near(shift_uw[0], 10. * 4. * scale_uw - 360.0);
        near(shift_uw[1], -5. * 4. * scale_uw);

        let mode_480 = UiMode::classic(Rect::new(0., 0., 853., 480.), [853., 480.]);
        let (_, _, shift_480_l) = Automap::view_projection(Layout::Center, super::super::View::for_ui_mode(mode_480, true, false), [0, 0], 853., 480.);
        let (_, _, shift_480_r) = Automap::view_projection(Layout::Center, super::super::View::for_ui_mode(mode_480, false, true), [0, 0], 853., 480.);
        near(shift_480_l[0], -160.0);
        near(shift_480_r[0], 160.0);

        let mode_480_1080p = UiMode::classic(Rect::new(0., 0., 1920., 1080.), [853., 480.]);
        let (_, _, shift_480_scaled) = Automap::view_projection(Layout::Center, super::super::View::for_ui_mode(mode_480_1080p, true, false), [0, 0], 1920., 1080.);
        near(shift_480_scaled[0], -360.0);

        let hd = super::super::View::for_ui_mode(UiMode::Hd, true, false);
        let (clip_hd, _, shift_hd) = Automap::view_projection(Layout::Center, hd, [0, 0], 1920., 1080.);
        assert_eq!(clip_hd, [0., 0., 1920., 1080.]);
        assert_eq!(shift_hd, [0., 0.]);
    }
}
