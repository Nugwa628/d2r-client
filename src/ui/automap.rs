//! The connected client's automap (the Gameplay page's automap rows, the game key AutoMap, the Controls
//! rows `automap` / `automap_layout`), started in round 3 as its own item.
//!
//! It is the viewer's automap: `automap_draw.rs` of `map-viewer` is compiled into the client unchanged (`#[path]`,
//! world host build only, feature `world`), on the placement plan the world host runs
//! (`d2r_render::world_host::generated::with_plan`, the same process): the installed `automap.txt`, the
//! lvlprest DS1s, `objects.txt` and the HD automap sprites (`data/hd/global/ui/automap/defaultNN/tiles.sprite`,
//! `units.sprite`), screen reveal (`d2r_map::generation::automap_draw::Screen`), opacity, centring and layout.
//!
//! Client glue (this file, AUTHORED):
//! - Built once the world host has drawn a world, per placement plan (act, seed and the plan's level list). The
//!   window caches up to [`KEPT`] maps, evicting the oldest unused map first. Area changes within a plan reuse
//!   the same map. Each cached map preserves revealed areas separately for each level on return.
//! - The reveal uses the rendered hero's movement focus, falling back to the server position. Like the world host,
//!   it converts act subtiles to HD units and subtracts the generated plan's act origin before revealing rooms.
//! - Keys: the game key AutoMap (Tab) and the Controls row `automap` (M) show / hide; `automap_layout` (Shift+M)
//!   cycles centre / upper left / upper right and writes the Automap Size row (in RAM, as the viewer). The HUD map
//!   button also shows / hides. Unclaimed arrow presses pan the open map once it has the current player placement.
//! - Rows (store -> map at every change; the first frame applies stored values): Automap Size, Automap Opacity,
//!   Custom Opacity, Center When Cleared; Automap Auto Open `open` shows it when it is built.
//! - Drawn after the world and before the HUD and the UI (the viewer's order), only while a world is drawn.
//! - Minimap (corner) and full screen: the viewer's layouts upper left / upper right (installed `automaphd.json`:
//!   compact fraction 1/3, tile scale 0.5, top offsets 96 / 78) and centre; the D2R corner map shows no frame art in
//!   the installed layout (no frame widget in `automaphd.json`; a frame seen on a user capture would be measured on
//!   it, "measured on ref NN", none supplied yet).
//! - Reveal visible tiles as the player walks, adding a strip about every 80 px. Towns reveal at level
//!   initialization. `D2R_AUTOMAP_SCREEN_REVEAL=0` selects room-based reveal.
//! - 0x07 and 0x08 add and remove nearby room data. The 1.14d client handles reveal locally.
//!   D2R protocol behaviour is unconfirmed.
//! - Markers: the hero's cross uses `units.sprite` frame 0. A party contribution requires a qualified installed
//!   frame and a confirmed point from this plan, level and roster. The party relation-to-frame mapping is unresolved.
//! - The Terror Zone lines stay empty (no terror zone state from the server yet, as in the viewer).
//!
//! `D2R_CLIENT_AUTOMAP=0` turns it off (the keys pass); the viewer's `D2R_AUTOMAP*` variables apply too.
use d2r_ui::bindings::Input;

/// The off switch (module note).
pub const ENV: &str = "D2R_CLIENT_AUTOMAP";

/// What the viewer's automap asks of its parent (`super::generated`).
#[cfg(feature = "world")]
pub use d2r_render::world_host::generated;

/// The viewer's automap, copied at the repository split (module note).
#[cfg(feature = "world")]
#[path = "automap_draw.rs"]
#[allow(dead_code, clippy::all)]
pub mod am;

#[cfg(feature = "world")]
#[path = "automap_party.rs"]
pub mod party;

/// Whether this build has the automap and the switch allows it.
pub fn available() -> bool {
    cfg!(feature = "world") && super::switch_on(ENV)
}

/// What a key asks of the automap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapKey {
    /// show / hide
    Toggle,
    /// the next layout
    Layout,
}

/// The client's `minimap` Controls row (default `V`, retail `CfgToggleminimap`) cycles Corner Minimap layout
/// (`Full Screen -> Mini Map Left -> Mini Map Right -> Full Screen`).
/// `D2R_AUTOMAP_MINIMAP_V=0` disables.
pub fn minimap_v_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_AUTOMAP_MINIMAP_V").map_or(true, |v| v.trim() != "0"))
}

/// The automap key of `input`: the Controls rows, else the game key AutoMap (`auto_map` = its inputs),
/// else the `minimap` row for Corner Minimap layout toggle (`D2R_AUTOMAP_MINIMAP_V`).
pub fn map_key(b: &d2r_ui::bindings::Bindings, auto_map: [Option<Input>; 2], input: Input) -> Option<MapKey> {
    if super::menu::command_key(b, "automap_layout", input) {
        Some(MapKey::Layout)
    } else if super::menu::command_key(b, "automap", input) || auto_map.contains(&Some(input)) {
        Some(MapKey::Toggle)
    } else if minimap_v_on() && super::menu::command_key(b, "minimap", input) {
        Some(MapKey::Layout)
    } else {
        None
    }
}

/// The rows' values as the map takes them.
#[derive(Clone, Debug, PartialEq)]
pub struct Rows {
    pub size: String,
    pub opacity: i64,
    pub fade: String,
    pub center: bool,
    pub auto_open: bool,
    pub show_party: bool,
    pub show_names: bool,
}

impl Rows {
    pub fn of(s: &d2r_ui::options::store::Store) -> Self {
        use d2r_ui::options::store::gameplay::ids::{
            AUTOMAP_AUTO_OPEN, AUTOMAP_CENTER_WHEN_CLEARED, AUTOMAP_FADE, AUTOMAP_OPACITY,
            AUTOMAP_SHOW_NAMES, AUTOMAP_SHOW_PARTY, AUTOMAP_SIZE,
        };
        use d2r_ui::options::store::gameplay::AUTOMAP_OPACITY_DEFAULT;
        Self {
            size: s.get(AUTOMAP_SIZE).as_str().unwrap_or("center").to_string(),
            opacity: s.get(AUTOMAP_OPACITY).as_i64().unwrap_or(AUTOMAP_OPACITY_DEFAULT),
            fade: s.get(AUTOMAP_FADE).as_str().unwrap_or("no").to_string(),
            center: s.get_bool(AUTOMAP_CENTER_WHEN_CLEARED),
            auto_open: s.get(AUTOMAP_AUTO_OPEN).as_str() == Some("open"),
            show_party: s.get_bool(AUTOMAP_SHOW_PARTY),
            show_names: s.get_bool(AUTOMAP_SHOW_NAMES),
        }
    }
}

/// The layout word of the Automap Size row after `word` (Shift+M: centre -> left -> right).
pub fn next_size(word: &str) -> &'static str {
    match word {
        "center" => "left",
        "left" => "right",
        _ => "center",
    }
}

/// Off switch of keeping the maps and their reveal across a window device change (`Automap::release_gpu`).
pub const KEEP_ENV: &str = "D2R_CLIENT_AUTOMAP_KEEP";

/// How many plans' maps the window keeps (module note).
pub const KEPT: usize = 8;

/// drharro test driver: a scripted Tab / M press (move script `AutomapToggle`), taken by the
/// next drawn automap frame. Only the `--test-drivers` move script sets it.
pub static SCRIPT_TOGGLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct View {
    pub viewport: Option<[f32; 4]>,
    pub classic_panel_shift_x: f32,
}

impl View {
    pub fn for_ui_mode(mode: d2r_ui::assets::UiMode, open_left: bool, open_right: bool) -> Self {
        match mode {
            d2r_ui::assets::UiMode::Hd => Self::default(),
            d2r_ui::assets::UiMode::Classic { viewport, ref_size } => {
                let scale = if ref_size[1] > 0.0 { viewport.h / ref_size[1] } else { 1.0 };
                let base_px = if mode.is_classic_600p() { 200.0 } else { 160.0 };
                let classic_panel_shift_x = if open_left == open_right {
                    0.0
                } else if open_left {
                    base_px * scale
                } else {
                    -base_px * scale
                };
                Self {
                    viewport: Some([viewport.x, viewport.y, viewport.w, viewport.h]),
                    classic_panel_shift_x,
                }
            }
        }
    }
}

/// The window's automap state.
#[derive(Default)]
pub struct Automap {
    #[cfg(feature = "world")]
    live: Option<Live>,
    /// the plan the live map (or the failed build) belongs to
    #[cfg(feature = "world")]
    built_for: Option<PlanKey>,
    /// Verified placement of the last usable map frame.
    #[cfg(feature = "world")]
    pan_placement: Option<PanPlacement>,
    /// the other plans' maps of this session, most recently used last (module note)
    #[cfg(feature = "world")]
    kept: Vec<(PlanKey, Live)>,
    /// An explicit retail Show Party Members setting, read once when first needed.
    #[cfg(feature = "world")]
    party_show: Option<bool>,
    /// Tier 2 Wasm automap overlay & host-query bridge.
    #[cfg(feature = "world")]
    wasm_bridge: super::automap_wasm_bridge::AutomapWasmBridge,
    /// a key before the map exists
    pending: Vec<MapKey>,
    view: View,
    /// This frame's mark labels (output pixel of the unit point, layout scale), drawn by
    /// [`super::automap_labels`] after the automap pass.
    pub labels: Vec<Label>,
    /// This frame's automap clip rect (output pixels), for [`super::automap_labels`].
    pub clip: Option<[f32; 4]>,
}

/// One automap label of this frame (`crate::automap_marks`).
#[derive(Clone, Debug, PartialEq)]
pub struct Label {
    pub text: LabelText,
    /// Output pixel of the unit point.
    pub at: [f32; 2],
    /// The automap layout's scale (output pixels per 2160-line unit; half in the corner layouts).
    pub scale: f32,
}

/// The label text: a monster name (`$FontColorGold`), stash string (`$FontColorWhite`),
/// allied party member (`$FontColorGreen`), hostile player (`$FontColorRed`), own corpse
/// (`$FontColorRed`), or a custom Tier 2 Wasm overlay label with explicit RGBA color.
#[derive(Clone, Debug, PartialEq)]
pub enum LabelText {
    Npc(String),
    Stash,
    Party(String),
    Hostile(String),
    Corpse(String),
    Custom { text: String, rgba: [f32; 4] },
}

/// `units.sprite` frame of the NPC cross (`crate::automap_marks` module note: the classic palette order).
/// `units.sprite` frame 3: classic merc colour `(0x44, 0x70, 0x74)` (cyan cross, no label).
#[cfg(feature = "world")]
const MERC_FRAME: u8 = 3;
/// `units.sprite` frame 6: white NPC cross (classic palette `(0xF4, 0xF4, 0xF4)`).
#[cfg(feature = "world")]
const NPC_FRAME: u8 = 6;
/// `units.sprite` frame 7: the classic shrine colour `(0xF4, 0xF4, 0)` cross, used for Town/Red Portals
/// (`crate::automap_marks::classic_portal_mark`).
#[cfg(feature = "world")]
const PORTAL_FRAME: u8 = 7;
/// Marker slots for the NPC crosses beside the party's.
#[cfg(feature = "world")]
const MARK_SLOTS: u32 = 64;

#[cfg(feature = "world")]
type PlanKey = (Option<(u8, u32)>, Vec<(String, [i64; 4])>);

#[cfg(feature = "world")]
#[derive(PartialEq, Eq)]
struct PanPlacement {
    world: crate::world_feed::WorldIdentity,
    player: u32,
    epoch: u64,
}

#[cfg(feature = "world")]
fn pan_placement(snapshot: &crate::presentation::Snapshot) -> Option<PanPlacement> {
    let world = snapshot.world_identity?;
    let hero = snapshot.world_hero.filter(|hero| hero.world == world)?;
    let movement = snapshot.movement?;
    movement.confirmed?;
    Some(PanPlacement { world, player: hero.player, epoch: movement.placement_epoch })
}

#[cfg(feature = "world")]
struct Live {
    map: am::Automap,
    origin_tiles: [i32; 2],
    seen: Option<Rows>,
}

impl Automap {
    /// Discard cached per-game maps and reveal state on disconnect or rejoin so a fresh session
    /// never inherits revealed rooms or pan offsets from a prior game.
    pub fn reset_session(&mut self) {
        #[cfg(feature = "world")]
        {
            self.live = None;
            self.kept.clear();
            self.built_for = None;
            self.pan_placement = None;
            self.wasm_bridge.reset();
        }
        self.pending.clear();
        self.view = View::default();
        self.labels.clear();
        self.clip = None;
    }

    pub fn set_view(&mut self, view: View) {
        self.view = view;
    }

    pub fn set_ui_mode(&mut self, mode: d2r_ui::assets::UiMode, open_left: bool, open_right: bool) {
        self.view = View::for_ui_mode(mode, open_left, open_right);
    }

    pub fn view(&self) -> View {
        self.view
    }

    #[cfg(feature = "world")]
    fn show_party(&mut self) -> bool {
        *self.party_show.get_or_insert_with(|| {
            d2r_ui::bindings::game_keys::default_saved_games_dir()
                .and_then(|dir| std::fs::read(dir.join("Settings.json")).ok())
                .map_or_else(party::automap_others_on, |data| party::show_from_profile(&data))
        })
    }

    /// When `crate::ui::Window::on_device` replaces the window's device, the live map and all kept
    /// maps release their GPU objects via `Automap::release_gpu`. Each map retains its layout and the
    /// area the hero revealed. Its next update recreates the GPU objects on the new device.
    /// With `D2R_CLIENT_AUTOMAP_KEEP=0`, the device change discards the maps and their revealed areas.
    /// The next world draw builds a fresh map.
    pub fn release_gpu(&mut self) {
        #[cfg(feature = "world")]
        {
            self.pan_placement = None;
            let n = usize::from(self.live.is_some()) + self.kept.len();
            if super::switch_on(KEEP_ENV) {
                for l in self.live.iter_mut().chain(self.kept.iter_mut().map(|(_, l)| l)) {
                    l.map.release_gpu();
                }
                if n > 0 {
                    println!("d2r-client automap: {n} map(s) parked with their reveal at the window device change (made again on the next device)");
                }
                return;
            }
            if n > 0 {
                println!("d2r-client automap: {n} map(s) released with the window device (device; reveal not kept)");
            }
            self.live = None;
            self.kept.clear();
            self.built_for = None;
        }
    }

    /// A key press (`menu::viewer_key`). True: an automap key, taken.
    pub fn key(&mut self, k: Option<MapKey>, store: &d2r_ui::options::store::Shared) -> bool {
        let Some(k) = k.filter(|_| available()) else { return false };
        if k == MapKey::Layout {
            // the row follows the layout (in RAM, saved by Apply), as the viewer's Shift+M
            if let Ok(mut s) = store.write() {
                let id = d2r_ui::options::store::gameplay::ids::AUTOMAP_SIZE;
                let next = next_size(s.get(id).as_str().unwrap_or("center"));
                s.set(id, next.into());
            }
        }
        #[cfg(feature = "world")]
        if let Some(l) = self.live.as_mut() {
            l.map.key(am::VK_M, k == MapKey::Layout);
            if k == MapKey::Layout {
                l.seen = l.seen.take().map(|mut r| {
                    r.size = next_size(&r.size).into();
                    r
                });
            }
            if minimap_v_on() {
                l.map.sync_options();
            }
            return true;
        }
        self.pending.push(k);
        true
    }

    /// Forward an unclaimed arrow press (or `Home` recenter) to the open map for the current placement.
    #[allow(unused_variables)]
    pub fn pan(&mut self, vk: usize, snapshot: &crate::presentation::Snapshot) -> bool {
        #[cfg(feature = "world")]
        {
            let home_on = std::env::var("D2R_AUTOMAP_HOME").map_or(true, |v| v.trim() != "0");
            let is_home = home_on && vk == 0x24;
            let is_arrow = (0x25..=0x28).contains(&vk);
            if (!is_arrow && !is_home) || !available()
                || self.pan_placement.is_none() || self.pan_placement != pan_placement(snapshot)
            {
                return false;
            }
            if let Some(live) = self.live.as_mut().filter(|live| live.map.visible) {
                if is_home {
                    return live.map.recenter();
                }
                // The viewer's return value means the key was consumed. Panning requests a redraw.
                live.map.key(vk, false);
                return true;
            }
        }
        false
    }

    /// Whether the map is shown (tests, trace).
    pub fn visible(&self) -> bool {
        #[cfg(feature = "world")]
        {
            self.live.as_ref().is_some_and(|l| l.map.visible)
        }
        #[cfg(not(feature = "world"))]
        {
            false
        }
    }

    /// Current automap pan offset `(x, y)` in automap units, if live.
    pub fn shift(&self) -> Option<[i32; 2]> {
        #[cfg(feature = "world")]
        {
            self.live.as_ref().map(|l| l.map.shift())
        }
        #[cfg(not(feature = "world"))]
        {
            None
        }
    }

    /// Current automap layout label (`"center"`, `"left"`, `"right"`).
    pub fn layout_name(&self) -> &'static str {
        #[cfg(feature = "world")]
        if let Some(l) = self.live.as_ref() {
            return match l.map.layout {
                am::Layout::Center => "center",
                am::Layout::Left => "left",
                am::Layout::Right => "right",
            };
        }
        "none"
    }

    /// True when the automap is visible AND using `Automap Size = Mini Map Right`
    /// (`Layout::Right`, occupying the upper-right corner `y = 78..798` in 2160p layout units).
    pub fn is_corner_right(&self, store: &d2r_ui::options::store::Shared) -> bool {
        if !self.visible() {
            return false;
        }
        #[cfg(feature = "world")]
        if let Some(l) = self.live.as_ref() {
            return l.map.layout == am::Layout::Right;
        }
        store.read().ok().is_some_and(|s| {
            s.get(d2r_ui::options::store::gameplay::ids::AUTOMAP_SIZE).as_str() == Some("right")
        })
    }

    /// Once per window frame in the HUD pass, after the world and before the HUD (module note).
    #[allow(clippy::too_many_arguments, unused_variables)]
    pub fn frame(&mut self, store: &d2r_ui::options::store::Shared, snapshot: &crate::presentation::Snapshot, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, format: wgpu::TextureFormat, size: [u32; 2], world_drawn: bool) {
        #[cfg(feature = "world")]
        {
            if !available() || !world_drawn {
                self.pan_placement = None;
                self.labels.clear();
                self.clip = None;
                return;
            }
            let bound = snapshot.party_automap.as_ref().and_then(|view| {
                party::bind_view(view, snapshot.world_identity?, snapshot.hero_level?, snapshot.party.as_deref()?, generated::plan_levels())
            });
            let store_show_party = store
                .read()
                .ok()
                .map(|s| s.get_bool(d2r_ui::options::store::gameplay::ids::AUTOMAP_SHOW_PARTY));
            let show_party = store_show_party.unwrap_or_else(|| self.show_party());
            let frame = bound.as_ref().map(|(scope, points)| party::Frame {
                scope: *scope,
                show: show_party,
                points,
                primary_players: &[],
            });
            self.frame_with_party(store, snapshot, device, queue, encoder, target, format, size, world_drawn, frame.as_ref());
        }
    }

    /// Submit an optional already qualified contribution alongside the local reveal and cursor.
    #[cfg(feature = "world")]
    #[allow(clippy::too_many_arguments)]
    pub fn frame_with_party(&mut self, store: &d2r_ui::options::store::Shared, snapshot: &crate::presentation::Snapshot, device: &wgpu::Device, queue: &wgpu::Queue, encoder: &mut wgpu::CommandEncoder, target: &wgpu::TextureView, format: wgpu::TextureFormat, size: [u32; 2], world_drawn: bool, party_frame: Option<&party::Frame<'_>>) {
        self.pan_placement = None;
        self.labels.clear();
        self.clip = None;
        if !available() || !world_drawn {
            return;
        }
        {
            let levels = generated::plan_levels();
            let world_id = snapshot.world_identity.map(|w| (w.act, w.seed));
            let fast = super::hud::submit_fast_hud_on();
            let same_plan = if fast {
                plan_key_matches(self.built_for.as_ref(), world_id, levels)
            } else {
                false
            };
            if !same_plan {
                let key: PlanKey = (world_id, levels.to_vec());
                if self.built_for.as_ref() != Some(&key) {
                    // the current map is kept with its reveal (module note); a kept map of the new plan comes back
                    let shown = self.live.as_ref().map(|l| l.map.visible);
                    if let (Some(old), Some(live)) = (self.built_for.take(), self.live.take()) {
                        self.kept.push((old, live));
                    }
                    if let Some(i) = self.kept.iter().position(|(k, _)| *k == key) {
                        self.live = Some(self.kept.remove(i).1);
                        println!("d2r-client automap: back to the kept map of {:?}", key.0);
                    } else {
                        let root = std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from).join(".local/extracted");
                        self.live = generated::with_plan(|plan| plan.origin_tiles).and_then(|origin_tiles| {
                            am::Automap::new_with_party(device, queue, format, &root, super::allies::MAX_PLAYERS as u32 + MARK_SLOTS)
                                .map(|map| Live { map, origin_tiles, seen: None })
                        });
                        println!("d2r-client automap: {} for {:?}", if self.live.is_some() { "building" } else { "not available" }, key.0);
                    }
                    // shown / hidden follows the player's key across plans (the Tab / M state is one)
                    if let (Some(v), Some(l)) = (shown, self.live.as_mut()) {
                        l.map.visible = v;
                        if l.seen.is_none() {
                            // a new map: its first frame seeds the rows but keeps the shown state
                            if let Ok(s) = store.read() {
                                sync(l, Rows { auto_open: false, ..Rows::of(&s) });
                            }
                        }
                    }
                    while self.kept.len() >= KEPT {
                        self.kept.remove(0);
                    }
                    self.built_for = Some(key);
                }
            }
            let (store_show_party, show_names) = store
                .read()
                .ok()
                .map(|s| {
                    use d2r_ui::options::store::gameplay::ids::{AUTOMAP_SHOW_NAMES, AUTOMAP_SHOW_PARTY};
                    (Some(s.get_bool(AUTOMAP_SHOW_PARTY)), s.get_bool(AUTOMAP_SHOW_NAMES))
                })
                .unwrap_or((None, true));
            let show_party = party_frame
                .map(|f| f.show)
                .or(store_show_party)
                .unwrap_or_else(|| self.show_party());
            let Some(l) = self.live.as_mut() else { return };
            l.map.view = self.view;
            if SCRIPT_TOGGLE.swap(false, std::sync::atomic::Ordering::Relaxed) {
                l.map.key(am::VK_M, false);
            }
            let now = std::time::Instant::now();
            let focus = snapshot.movement.and_then(|m| m.focus(now)).or_else(|| snapshot.world_pointer.as_ref().and_then(|p| p.player).map(|p| [f32::from(p.x), f32::from(p.y)]));
            let origin_tiles = l.origin_tiles;
            let project = |p| plan_ground_hd(crate::world_feed::ground_hd(p), origin_tiles);
            let hero_plan_hd = focus.map(project);
            if let Some([x, z]) = hero_plan_hd {
                l.map.update(device, queue, [x, 0., z]);
                if x.is_finite() && z.is_finite() && l.map.revealed_rooms() != 0 {
                    self.pan_placement = pan_placement(snapshot);
                }
            }
            let mut remapped_fade: Option<&'static str> = None;
            if let Ok(s) = store.read() {
                let rows = Rows::of(&s);
                let prev_fade = rows.fade.clone();
                sync(l, rows);
                // Reconcile options immediately so any minimap Center remap is written back to store.
                l.map.sync_options();
                let resolved_word = fade_word(l.map.fade);
                if resolved_word != prev_fade {
                    remapped_fade = Some(resolved_word);
                    if let Some(seen) = l.seen.as_mut() {
                        seen.fade = resolved_word.to_owned();
                    }
                }
            }
            if let Some(word) = remapped_fade {
                if let Ok(mut s) = store.write() {
                    s.set(d2r_ui::options::store::gameplay::ids::AUTOMAP_FADE, word.into());
                }
            }
            for k in std::mem::take(&mut self.pending) {
                l.map.key(am::VK_M, k == MapKey::Layout);
            }
            // Evaluate generic Tier 2 Wasm automap overlay hook (zero-cost fast path when unmodded).
            let current_level_u32 = l
                .map
                .current_level()
                .and_then(|id| u32::try_from(id).ok())
                .or_else(|| snapshot.hero_level.map(u32::from))
                .or_else(|| snapshot.world_level.map(u32::from));
            let act_u8 = snapshot.world_identity.map_or(0, |w| w.act);
            let wasm_cmds = if let Some(hero_hd) = hero_plan_hd {
                self.wasm_bridge
                    .evaluate_frame(l.map.grid(), current_level_u32, act_u8, hero_hd, origin_tiles)
                    .clone()
            } else {
                super::automap_overlay_draw::AutomapOverlayCommands::default()
            };
            l.map.full_reveal = wasm_cmds.reveal_map;
            if fast && !l.map.visible {
                return;
            }
            let (live_icons, live_primary, live_player_labels, corpse_labels) = match (snapshot.others.as_deref(), snapshot.movement.and_then(|m| m.session_start)) {
                (Some(others), Some(start)) => {
                    let now_ms = now.saturating_duration_since(start).as_secs_f64() * 1000.;
                    let local_id = snapshot.world_hero.map(|h| h.player);
                    let (icons, primary) = party::live_other_icons_with_show(others, now_ms, local_id, snapshot.party.as_deref(), show_party, project);
                    let player_labels = party::other_player_plan_labels(
                        others,
                        now_ms,
                        snapshot.party.as_deref(),
                        show_party,
                        project,
                    );
                    let labels = party::own_corpse_plan_labels(
                        others,
                        now_ms,
                        local_id,
                        snapshot.party.as_deref(),
                        &snapshot.hud.character_name,
                        project,
                    );
                    (icons, primary, player_labels, labels)
                }
                _ => (Vec::new(), Vec::new(), Vec::new(), Vec::new()),
            };
            let (mut icons, party_labels) = match (party_frame, snapshot.world_identity, snapshot.hero_level, snapshot.party.as_deref()) {
                (Some(frame), Some(world), Some(level), Some(roster)) => {
                    let active = party::Scope { world, plan: levels, level, local_player: roster.local, roster_revision: roster.revision };
                    // Across a seam the revealed rooms can span two levels. Check the level inferred
                    // from room origins against the confirmed hero position, independent of prediction.
                    let local_hd = snapshot.world_hero
                        .filter(|hero| hero.world == world && hero.player == roster.local)
                        .map(|hero| project([f32::from(hero.position.x), f32::from(hero.position.y)]));
                    let visible = |remote, hd| l.map.contains_party_point(level, local_hd, snapshot.world_level, remote, hd);
                    if live_primary.is_empty() {
                        party::project(active, frame, roster, project, visible)
                    } else {
                        let mut merged: Vec<u32> = frame.primary_players.to_vec();
                        merged.extend_from_slice(&live_primary);
                        let dedup_frame = party::Frame { primary_players: &merged, ..*frame };
                        party::project(active, &dedup_frame, roster, project, visible)
                    }
                }
                _ => (Vec::new(), Vec::new()),
            };
            icons.extend(live_icons);
            // minimap-npc-markers + Batch 18: NPC crosses (frame 6), merc cross (frame 3), Stash label,
            // and live server object icons (portals 339, shrines 310/311, wells 309/308, waypoints 307).
            let mut objects: Vec<am::ObjectIcon> = Vec::new();
            let mut has_stash = false;
            for m in snapshot.world_pointer.as_ref().map_or(&[][..], |p| &p.automap_marks[..]) {
                let plan_hd = project(m.subtile_at(now));
                let text = match &m.kind {
                    crate::automap_marks::Kind::Npc(name) => {
                        icons.push(am::PartyIcon { plan_hd, frame: NPC_FRAME });
                        show_names
                            .then(|| name.as_deref().filter(|s| !s.trim().is_empty()).map(|s| LabelText::Npc(s.to_owned())))
                            .flatten()
                    }
                    crate::automap_marks::Kind::Merc => {
                        icons.push(am::PartyIcon { plan_hd, frame: MERC_FRAME });
                        None
                    }
                    crate::automap_marks::Kind::PortalCross => {
                        icons.push(am::PartyIcon { plan_hd, frame: PORTAL_FRAME });
                        None
                    }
                    crate::automap_marks::Kind::Stash => {
                        has_stash = true;
                        Some(LabelText::Stash)
                    }
                    crate::automap_marks::Kind::ObjectCel { cel, replace_static } => {
                        objects.push(am::ObjectIcon { plan_hd, cel: *cel, replace_static: *replace_static });
                        None
                    }
                };
                if let (Some(text), Some((at, scale, clip))) = (text, l.map.screen_point(plan_hd, size[0], size[1])) {
                    self.clip = Some(clip);
                    self.labels.push(Label { text, at, scale });
                }
            }
            // Keep the town "Stash" label visible across large Acts I-V towns even when the
            // server's 0x51 Bank unit is temporarily outside active room range.
            if !has_stash
                && crate::automap_marks::on()
                && let Some((stash_lvl, stash_hd)) = l.map.town_stash_hd()
                && l.map.current_level() == Some(stash_lvl)
                && let Some((at, scale, clip)) = l.map.screen_point(stash_hd, size[0], size[1])
            {
                self.clip = Some(clip);
                self.labels.push(Label { text: LabelText::Stash, at, scale });
            }
            // Party member and hostile player labels follow the Show Names toggle and automaphd.json clip rect.
            if show_names {
                for (plan_hd, name, kind) in live_player_labels {
                    if let Some((at, scale, clip)) = l.map.screen_point(plan_hd, size[0], size[1]) {
                        self.clip = Some(clip);
                        let text = match kind {
                            party::PlayerLabelKind::Party => LabelText::Party(name),
                            party::PlayerLabelKind::Hostile => LabelText::Hostile(name),
                        };
                        self.labels.push(Label { text, at, scale });
                    }
                }
                for (plan_hd, name) in party_labels {
                    if let Some((at, scale, clip)) = l.map.screen_point(plan_hd, size[0], size[1]) {
                        self.clip = Some(clip);
                        self.labels.push(Label { text: LabelText::Party(name), at, scale });
                    }
                }
            }
            // Own corpse player-name labels follow the same automaphd.json unit-label pipeline and clip rect.
            for (plan_hd, name) in corpse_labels {
                if let Some((at, scale, clip)) = l.map.screen_point(plan_hd, size[0], size[1]) {
                    self.clip = Some(clip);
                    self.labels.push(Label { text: LabelText::Corpse(name), at, scale });
                }
            }
            let overlay_geom = if !wasm_cmds.is_empty() {
                l.map
                    .overlay_transform(size[0], size[1])
                    .map(|xf| {
                        self.clip = Some(xf.clip);
                        super::automap_overlay_draw::build_overlay_geometry(&wasm_cmds, &xf)
                    })
                    .unwrap_or_default()
            } else {
                super::automap_overlay_draw::BuiltOverlayGeometry::default()
            };
            for lbl in overlay_geom.labels {
                self.labels.push(Label {
                    text: LabelText::Custom { text: lbl.text, rgba: lbl.rgba },
                    at: lbl.at,
                    scale: lbl.scale,
                });
            }
            marks_log(snapshot, &icons, &objects, &self.labels, now, &l.map);
            l.map.encode_with_party_objects_and_overlays(
                queue,
                encoder,
                target,
                size[0],
                size[1],
                &icons,
                &objects,
                &overlay_geom.vertices,
            );
        }
    }
}

/// With `D2R_AUTOMAP_MARKS_LOG=1`, every 3 s while the automap
/// draws, one line with every published automap mark (kind, act subtile), the unit crosses handed to the map (frame,
/// plan HD), the live object cels and the label anchors, so a doubled marker shows which source drew it.
#[cfg(feature = "world")]
fn marks_log(snapshot: &crate::presentation::Snapshot, icons: &[am::PartyIcon], objects: &[am::ObjectIcon], labels: &[Label], now: std::time::Instant, map: &am::Automap) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    static T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    static LAST: AtomicU64 = AtomicU64::new(0);
    if !*ON.get_or_init(|| std::env::var("D2R_AUTOMAP_MARKS_LOG").is_ok_and(|v| v.trim() == "1")) {
        return;
    }
    let ms = now.saturating_duration_since(*T0.get_or_init(|| now)).as_millis() as u64 + 1;
    let last = LAST.load(Ordering::Relaxed);
    if last != 0 && ms.saturating_sub(last) < 3000 {
        return;
    }
    LAST.store(ms, Ordering::Relaxed);
    let marks: Vec<String> = snapshot.world_pointer.as_ref().map_or(&[][..], |p| &p.automap_marks[..]).iter().map(|m| format!("{:?}@{:?}", m.kind, m.subtile_at(now))).collect();
    let crosses: Vec<String> = icons.iter().map(|i| format!("f{}@[{:.0},{:.0}]", i.frame, i.plan_hd[0], i.plan_hd[1])).collect();
    let cels: Vec<String> = objects.iter().map(|o| format!("c{}@[{:.0},{:.0}]", o.cel, o.plan_hd[0], o.plan_hd[1])).collect();
    let anchors: Vec<String> = labels.iter().map(|l| format!("{:?}@[{:.0},{:.0}]", l.text, l.at[0], l.at[1])).collect();
    // The static waypoint cels (DS1 floor tile or object cell 307) beside the live ones: a pair more than 5 HD apart
    // drew twice before the objects.txt AutoMap rule (stash_pick::automap_waypoint_marks).
    let static307: Vec<String> = map.static_cel_points(307).iter().map(|p| format!("[{:.0},{:.0}]", p[0], p[1])).collect();
    eprintln!("automapmarks marks {} {marks:?}; crosses {} {crosses:?}; cels {} {cels:?}; labels {anchors:?}; static307 {static307:?}", marks.len(), crosses.len(), cels.len());
}

#[cfg(feature = "world")]
fn plan_ground_hd(act_hd: [f32; 2], origin_tiles: [i32; 2]) -> [f32; 2] {
    use d2r_map::generation::automap::HD_PER_TILE;
    let [x, z] = origin_tiles.map(|tile| tile as f32 * HD_PER_TILE);
    [act_hd[0] - x, act_hd[1] - z]
}

#[cfg(feature = "world")]
fn fade_word(fade: d2r_map::generation::automap::Fade) -> &'static str {
    use d2r_map::generation::automap::Fade;
    match fade {
        Fade::No => "no",
        Fade::Center => "center",
        Fade::Everything => "everything",
        Fade::Auto => "auto",
    }
}

/// The rows into the map (module note): the first frame applies the stored rows and seeds the map's start state,
/// later only what changed.
#[cfg(feature = "world")]
fn sync(l: &mut Live, rows: Rows) {
    use d2r_map::generation::automap::Fade;
    use d2r_ui::options::store::gameplay::AUTOMAP_FADE as FADE_WORDS;
    let layout = |w: &str| match w {
        "left" => am::Layout::Left,
        "right" => am::Layout::Right,
        _ => am::Layout::Center,
    };
    let fade = |w: &str| Fade::from_value(FADE_WORDS.iter().position(|x| *x == w).unwrap_or(0) as i32);
    let first = l.seen.is_none();
    let old = l.seen.as_ref();
    if old.is_none_or(|o| o.size != rows.size) {
        l.map.layout = layout(&rows.size);
    }
    if old.is_none_or(|o| o.opacity != rows.opacity) {
        l.map.opacity = rows.opacity as f32;
    }
    if old.is_none_or(|o| o.fade != rows.fade) {
        l.map.fade = fade(&rows.fade);
    }
    if old.is_none_or(|o| o.center != rows.center) {
        l.map.center_when_cleared = rows.center;
    }
    if first {
        if rows.auto_open {
            l.map.visible = true;
        }
        l.map.seed_settings();
    }
    l.seen = Some(rows);
}

#[cfg(feature = "world")]
fn plan_key_matches(built: Option<&PlanKey>, world_id: Option<(u8, u32)>, levels: &[(String, [i64; 4])]) -> bool {
    built.is_some_and(|(id, ls)| *id == world_id && ls.as_slice() == levels)
}

#[cfg(all(test, feature = "world"))]
mod fast_hud_tests {
    use super::*;

    #[test]
    fn automap_plan_key_slice_match_equals_owned() {
        let levels = vec![("Act 1 - Town".to_string(), [0, 0, 40, 40]), ("Act 1 - Wild 1".to_string(), [40, 0, 48, 48])];
        let key: PlanKey = (Some((0, 12345)), levels.clone());
        assert!(plan_key_matches(Some(&key), Some((0, 12345)), &levels));
        assert!(!plan_key_matches(Some(&key), Some((0, 99999)), &levels));
        assert!(!plan_key_matches(Some(&key), Some((1, 12345)), &levels));
        assert!(!plan_key_matches(Some(&key), Some((0, 12345)), &levels[..1]));
        assert!(!plan_key_matches(None, Some((0, 12345)), &levels));
    }
}

#[cfg(test)]
mod automap_tests {
    use super::*;
    use d2r_ui::options::store::{gameplay::ids::AUTOMAP_SIZE, MemBackend, Store};
    use std::sync::{Arc, RwLock};

    #[test]
    fn minimap_key_follows_the_minimap_row() {
        let tab = [Some(Input::Key(0x09)), None];
        let ci = d2r_ui::bindings::COMMANDS.iter().position(|c| c.id == "minimap").expect("minimap row");
        let mut b = crate::ui::skill_keys::client_defaults();
        b.slots[ci] = [None, None];
        assert_eq!(map_key(&b, tab, Input::Key(0x56)), None, "an unbound minimap row leaves V free");
        b.slots[ci] = [Some(Input::Key(0x4A)), None];
        assert_eq!(map_key(&b, tab, Input::Key(0x4A)), Some(MapKey::Layout));
        assert_eq!(map_key(&b, tab, Input::Key(0x56)), None);
    }

    #[test]
    fn automap_tab_toggle_shift_m_layout_cycle_and_pan_gates() {
        assert_eq!(next_size("center"), "left");
        assert_eq!(next_size("left"), "right");
        assert_eq!(next_size("right"), "center");

        let b = crate::ui::skill_keys::client_defaults();
        let tab = [Some(Input::Key(0x09)), None];
        assert_eq!(map_key(&b, tab, Input::Key(0x09)), Some(MapKey::Toggle));
        assert_eq!(map_key(&b, tab, Input::ShiftKey(0x4D)), Some(MapKey::Layout));
        assert_eq!(map_key(&b, tab, Input::Key(0x56)), Some(MapKey::Layout), "V toggles Corner Minimap layout");
        assert_eq!(map_key(&b, tab, Input::ShiftKey(0x56)), None, "Shift+V does not steal plain V minimap key");

        let store = Arc::new(RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
        let mut map = Automap::default();
        assert!(map.key(Some(MapKey::Layout), &store));
        assert_eq!(store.read().unwrap().get(AUTOMAP_SIZE).as_str(), Some("left"));
        assert!(map.key(Some(MapKey::Layout), &store));
        assert_eq!(store.read().unwrap().get(AUTOMAP_SIZE).as_str(), Some("right"));
        assert!(map.key(Some(MapKey::Layout), &store));
        assert_eq!(store.read().unwrap().get(AUTOMAP_SIZE).as_str(), Some("center"));

        // Pan / Home without live placement must safely return false (never panic or steal keys).
        let snap = crate::presentation::Snapshot::default();
        assert!(!map.pan(0x24, &snap));
        assert!(!map.pan(0x25, &snap));
    }

    #[test]
    fn automap_all_modes_opacity_fade_party_and_names_persist_and_clip() {
        use d2r_ui::options::store::gameplay::ids::{
            AUTOMAP_CENTER_WHEN_CLEARED, AUTOMAP_FADE, AUTOMAP_OPACITY, AUTOMAP_SHOW_NAMES,
            AUTOMAP_SHOW_PARTY, AUTOMAP_SIZE,
        };

        let mut s = Store::load(Box::new(MemBackend::default()), |_| None);
        let init = Rows::of(&s);
        assert_eq!(init.size, "center");
        assert_eq!(init.fade, "no");
        assert_eq!(init.opacity, 50);
        assert!(init.center && init.show_party && init.show_names);

        // Verify all 3 modes (Full Screen, Mini Map Left, Mini Map Right) persist across save/reload.
        for mode in ["left", "right", "center"] {
            assert!(s.set(AUTOMAP_SIZE, serde_json::json!(mode)));
            s.save().unwrap();
            s.reload().unwrap();
            assert_eq!(Rows::of(&s).size, mode);
        }

        // Verify all fade modes (No, Center, Everything / Yes, Auto) and opacity levels (0%, 50%, 100%).
        for word in ["center", "everything", "auto", "no"] {
            assert!(s.set(AUTOMAP_FADE, serde_json::json!(word)));
            assert_eq!(Rows::of(&s).fade, word);
        }
        for pct in [0i64, 50, 100] {
            assert!(s.set(AUTOMAP_OPACITY, serde_json::json!(pct)));
            assert_eq!(Rows::of(&s).opacity, pct);
        }

        #[cfg(feature = "world")]
        {
            use d2r_map::generation::automap::{Fade, FadeOpacity, Options, Settings};
            let o = FadeOpacity::default();
            for (word, expected_fade) in [
                ("no", Fade::No),
                ("center", Fade::Center),
                ("everything", Fade::Everything),
                ("yes", Fade::Everything),
                ("auto", Fade::Auto),
            ] {
                assert_eq!(Fade::parse(word), Some(expected_fade));
            }
            for (pct, want_alpha) in [(0i32, 0.0f32), (50, 0.5), (100, 1.0)] {
                let opts_full = Options::new(
                    Settings { fade: Fade::Everything, custom_opacity: pct, center_when_cleared: true },
                    false,
                    true,
                );
                let opts_mini = Options::new(
                    Settings { fade: Fade::Everything, custom_opacity: pct, center_when_cleared: true },
                    true,
                    true,
                );
                assert!((opts_full.alpha(0).0 - want_alpha).abs() < 1e-6);
                assert!((opts_mini.alpha(0).0 - want_alpha).abs() < 1e-6);
            }
            // Center radial fade rings near player on Full Screen; No mode uniform everywhere.
            let center_opts = Options::new(
                Settings { fade: Fade::Center, custom_opacity: 50, center_when_cleared: true },
                false,
                true,
            );
            assert_eq!(center_opts.alpha(0), (o.max, true));
            assert!(center_opts.cell_alpha(0, 100.0) < center_opts.cell_alpha(0, 20_000.0));
            let no_opts = Options::new(Settings { fade: Fade::No, custom_opacity: 50, center_when_cleared: true }, false, true);
            assert_eq!(no_opts.cell_alpha(0, 100.0), no_opts.cell_alpha(0, 20_000.0));
        }

        // Show Party, Show Names, Center When Cleared persist cleanly.
        assert!(s.set(AUTOMAP_SHOW_PARTY, serde_json::json!(false)));
        assert!(s.set(AUTOMAP_SHOW_NAMES, serde_json::json!(false)));
        assert!(s.set(AUTOMAP_CENTER_WHEN_CLEARED, serde_json::json!(false)));
        s.save().unwrap();
        s.reload().unwrap();
        let after = Rows::of(&s);
        assert!(!after.show_party && !after.show_names && !after.center);

        // Verify exact clip rects at 1920x1080 for Full Screen, Mini Map Left, and Mini Map Right.
        #[cfg(feature = "world")]
        {
            let (full, s_full) = am::Automap::clip_rect(am::Layout::Center, 1920.0, 1080.0);
            assert_eq!(full, [0.0, 0.0, 1920.0, 1080.0]);
            assert!((s_full - 0.5).abs() < 1e-6);

            let (left, s_left) = am::Automap::clip_rect(am::Layout::Left, 1920.0, 1080.0);
            assert_eq!(left[0], 0.0);
            assert!((left[1] - 48.0).abs() < 1e-4, "Mini Map Left clears top-left /fps row: {left:?}");
            assert!((left[2] - 640.0).abs() < 1e-4 && (left[3] - 360.0).abs() < 1e-4);
            assert!((s_left - 0.25).abs() < 1e-6);

            let (right, s_right) = am::Automap::clip_rect(am::Layout::Right, 1920.0, 1080.0);
            assert!((right[0] - 1280.0).abs() < 1e-4);
            assert!((right[1] - 39.0).abs() < 1e-4, "Mini Map Right clears top-right info row: {right:?}");
            assert!((right[2] - 640.0).abs() < 1e-4 && (right[3] - 360.0).abs() < 1e-4);
            assert!((s_right - 0.25).abs() < 1e-6);
        }
    }

    #[test]
    fn automap_view_for_ui_mode_tracks_classic_viewport_and_panel_shift() {
        use d2r_ui::assets::UiMode;
        use d2r_ui::draw::Rect;

        let mut map = Automap::default();
        assert_eq!(map.view(), View::default());

        let classic_600 = UiMode::classic(Rect::new(320., 0., 1920., 1080.), [1066., 600.]);
        map.set_ui_mode(classic_600, true, false);
        assert_eq!(map.view().viewport, Some([320., 0., 1920., 1080.]));
        assert!((map.view().classic_panel_shift_x - 360.0).abs() < 1e-3);

        map.set_ui_mode(classic_600, false, true);
        assert!((map.view().classic_panel_shift_x + 360.0).abs() < 1e-3);

        map.set_ui_mode(classic_600, true, true);
        assert_eq!(map.view().classic_panel_shift_x, 0.0);

        let classic_480 = UiMode::classic(Rect::new(0., 0., 853., 480.), [853., 480.]);
        map.set_ui_mode(classic_480, true, false);
        assert_eq!(map.view().viewport, Some([0., 0., 853., 480.]));
        assert!((map.view().classic_panel_shift_x - 160.0).abs() < 1e-3);

        map.set_ui_mode(UiMode::Hd, true, false);
        assert_eq!(map.view(), View::default());
    }
}
