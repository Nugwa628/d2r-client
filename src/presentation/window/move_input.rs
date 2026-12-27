//! The window side of walking and running (the game state owner checks and writes the requests,
//! `crate::play::movement`).
//!
//! - Ground point: the inverse of the gameplay camera (`monster_view::GameplayView::project` at `up` 0, the client
//!   has no terrain height): the cursor pixel to a subtile.
//! - A free left press in the world (no panel, HUD, modal, carried item, NPC, stash or ground item took it) walks
//!   to the point under the cursor; while the button stays down the target follows the cursor, written at most every
//!   [`RESEND_MS`] and when the target, route origin or run mode changes. Deduplicate by resolved endpoint.
//!   Seven frames at 25 Hz give a 280 ms interval while moving. A standing hero can move on the next frame.
//!   Extend nearby targets along the same direction to 3 subtiles on press, 4 on a held walk or 5 when running
//!   with stamina. At zero stamina use walk requests (0x01 / 0x02) and walk distances. A unit selection can
//!   suppress repeats while moving over a monster, NPC or level warp. The pick excludes other players.
//!   The distance here is Euclidean. The original distance rule and D2R cadence are unconfirmed.
//! - Key file commands include 34 Run (hold Ctrl), 35 Run Lock (toggle R), 36 Stand Still (hold Shift) and 59 Force Move
//!   (hold; default E: walk to the cursor), 63..=66 Move Up / Right / Down / Left (unbound by default: a point
//!   [`KEY_STEP`] subtiles from the player in that screen direction). The engine's `GameKeys` defaults carry the
//!   records of Run, Run Lock, Stand Still and Force Move, so an explicit unbind in a key file stays unbound.
//! - Holding Run or enabling Run Lock requests running. D2R parity is unconfirmed. Initialise Always Run from
//!   [`always_run`] (`~/.d2r-client/settings1300.json`), then the D2R `Settings.json` "Always Run" value,
//!   defaulting to walking. `D2R_MOVE_RUN=0` / `1` overrides the initial state. The HUD button and Run Lock
//!   update the same setting. Save only to the client file. Toggles send no packets. Run key presses and
//!   releases reach `play::movement::MovementLane::run_key` via [`MoveInput::run_key_edge`] (0x53 / 0x54).
//! - Switching modes updates the indicator immediately. While the mouse button or movement key stays down,
//!   send the new mode at the next held commit. After release the current move keeps its original mode.
//! - Esc while the server published the local player dead: resurrect (`Action::Resurrect`; the product writes 0x41
//!   only while dead, never in hardcore).

use std::collections::HashSet;

use d2r_ui::bindings::game_keys::GameKeys;
use d2r_ui::bindings::Input;
use d2_gs::d2gs::Position;

use crate::monster_view::GameplayView;
use crate::presentation::Action;

/// The Always Run state across games (module note).
pub mod always_run {
    use std::path::{Path, PathBuf};

    /// The `Settings.json` key (D2R, MEASURED) and of this client's own file.
    pub const KEY: &str = "Always Run";

    /// This client's own settings file (`<settings folder>/settings1300.json`, `~/.d2r-client`).
    pub fn own_file() -> Option<PathBuf> {
        d2r_ui::options::store::file::settings_dir().map(|d| d.join("settings1300.json"))
    }

    /// The stored state in a settings document: a number, non-zero on.
    pub fn value_in(bytes: &[u8]) -> Option<bool> {
        let v: serde_json::Value = serde_json::from_slice(bytes).ok()?;
        v.get(KEY)?.as_i64().map(|n| n != 0)
    }

    /// The start state: `D2R_MOVE_RUN` 0 / 1, else the own file, else the D2R file, else walking.
    pub fn initial(env: Option<&str>, own: Option<&[u8]>, retail: Option<&[u8]>) -> bool {
        match env.map(str::trim) {
            Some("1") => return true,
            Some("0") => return false,
            _ => {}
        }
        own.and_then(value_in).or_else(|| retail.and_then(value_in)).unwrap_or(false)
    }

    /// The installed start state (this host's files).
    pub fn load() -> bool {
        let env = std::env::var("D2R_MOVE_RUN").ok();
        let own = own_file().and_then(|p| std::fs::read(p).ok());
        let retail = d2r_ui::bindings::game_keys::default_saved_games_dir().and_then(|d| std::fs::read(d.join("Settings.json")).ok());
        initial(env.as_deref(), own.as_deref(), retail.as_deref())
    }

    /// Writes the state into `path`, keeping the file's other keys.
    pub fn save(path: &Path, on: bool) -> std::io::Result<()> {
        let mut doc = std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
            .filter(serde_json::Value::is_object)
            .unwrap_or_else(|| serde_json::json!({}));
        doc[KEY] = serde_json::json!(i64::from(on));
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, serde_json::to_vec_pretty(&doc).map_err(std::io::Error::other)?)
    }
}

/// Key file command ids (module note).
pub const RUN: u32 = 34;
pub const RUN_LOCK: u32 = 35;
pub const STAND_STILL: u32 = 36;
pub const FORCE_MOVE: u32 = 59;
pub const MOVE_UP: u32 = 63;
pub const MOVE_RIGHT: u32 = 64;
pub const MOVE_DOWN: u32 = 65;
pub const MOVE_LEFT: u32 = 66;

/// The shortest time between two requests of one held press: 7 classic game frames of 40 ms (module note).
pub const RESEND_MS: u64 = 7 * 40;
/// The classic minimum target distance (subtiles): a press, a held walk, a held run (module note).
pub const MIN_PRESS: f32 = 3.;
pub const MIN_HELD_WALK: f32 = 4.;
pub const MIN_RUN: f32 = 5.;
/// Subtiles from the player of a Move key target (HOST POLICY).
pub const KEY_STEP: f32 = 10.;

/// Whether any movement command (`Run`, `Run Lock`, `Stand Still`, `Force Move`, `Move Up..Left`) holds `input`.
pub fn uses_input(keys: &GameKeys, input: Input) -> bool {
    [RUN, RUN_LOCK, STAND_STILL, FORCE_MOVE, MOVE_UP, MOVE_RIGHT, MOVE_DOWN, MOVE_LEFT]
        .into_iter()
        .any(|id| keys.by_id(id).contains(&Some(input)))
}

/// Whether `input` matches a key-down press of `vk` under `(ctrl, shift)`.
/// Plain `Input::Key(vk)` yields to an active exact `ShiftKey`/`CtrlKey` chord in `keys`.
fn input_matches_press(keys: &GameKeys, input: Input, vk: u16, ctrl: bool, shift: bool) -> bool {
    match input {
        Input::ShiftKey(k) => k == vk && shift && !ctrl,
        Input::CtrlKey(k) => k == vk && ctrl && !shift,
        Input::Key(k) => {
            k == vk
                && !(shift && !ctrl && keys.uses_input(Input::ShiftKey(vk)))
                && !(ctrl && !shift && keys.uses_input(Input::CtrlKey(vk)))
        }
        _ => false,
    }
}

/// The mouse buttons (3..=5) bound to `id` in the active key bindings.
fn bound_mouse_buttons(keys: &GameKeys, id: u32) -> Vec<u8> {
    keys.by_id(id)
        .into_iter()
        .flatten()
        .filter_map(|i| match i {
            Input::Mouse(b @ 3..=5) => Some(b),
            _ => None,
        })
        .collect()
}

/// The cursor pixel's ground subtile under `view` (module note); `None` while the pan is unresolved.
pub fn ground_subtile(view: &GameplayView, pixel: [f32; 2]) -> Option<[f32; 2]> {
    view.unproject_ground(pixel)
}

/// The gameplay camera at `focus` (subtiles) for an output of `size` pixels, no side-panel pan (as the world frame).
pub fn view_at(focus: [f32; 2], size: [f32; 2]) -> Option<GameplayView> {
    let mut v = GameplayView::new(Some(Position { x: 0, y: 0 }), size, crate::monster_view::ViewPan::Closed)?
        .with_zoom(crate::ui::live::camera_zoom_scale())
        .with_perspective(crate::ui::live::camera_perspective_on());
    v.focus = focus;
    Some(v)
}

fn to_position(p: [f32; 2]) -> Option<Position> {
    let ok = |v: f32| v.is_finite() && (0. ..=f32::from(u16::MAX)).contains(&v.round());
    (ok(p[0]) && ok(p[1])).then(|| Position { x: p[0].round() as u16, y: p[1].round() as u16 })
}

/// Round drawn focus `(x, y)` to its sub-tile centre instead of
/// flooring onto an adjacent blocked wall or door-jamb cell. `D2R_ROUTE_ORIGIN_ROUND=0` restores `floor`.
pub fn route_origin_round_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_ROUTE_ORIGIN_ROUND").is_none_or(|v| v != "0"))
}

fn route_origin_with(focus: [f32; 2], round: bool) -> Option<Position> {
    if round { to_position(focus) } else { to_position(focus.map(f32::floor)) }
}

/// The cell used by the local path. The fractional focus remains available for minimum-distance input.
pub fn route_origin(focus: [f32; 2]) -> Option<Position> {
    route_origin_with(focus, route_origin_round_on())
}

fn move_input_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_MOVE_TRACE").is_some_and(|value| value == "1"))
}

/// Keep pending held moves until Play can send them. The ground cell can change as the hero moves even
/// under a stationary pointer. A new cursor cell, goal or hovered unit retires only a written leg. An attempt
/// that sends nothing leaves the pending offer intact. A denial clears the endpoint and intent so the next
/// frame can retry.
/// Set `D2R_MOVE_KEEP_OFFER=0` to restore the previous behavior.
fn keep_offer() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_MOVE_KEEP_OFFER").is_none_or(|value| value != "0"))
}

/// `D2R_MOVE_ARRIVED_COMMIT=0` keeps the cadence until the server confirms.
/// A held ground walk keeps a cursor target on a frame without bounds and off the terrain (the window's
/// `held_plane` hook; `D2R_MOVE_HELD_PLANE=0` off: such a frame gives no target and the held walk waits).
/// Terrain can be missing just after loading, above walls or beyond the map. Project the cursor onto the
/// ground plane on those frames and let pathfinding decide whether the target is reachable.
pub fn held_plane_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_MOVE_HELD_PLANE").is_none_or(|value| value != "0"))
}

/// A ground press keeps its empty selection until release, so crossing a monster, NPC or warp does not pause
/// the walk. `D2R_HOLD_SELECT_LOCK=0` restores the pause. A press that selected a unit can start walking once
/// the unit disappears. D2R parity is unconfirmed.
pub fn hold_unit_gone_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_HOLD_UNIT_GONE_WALK").is_none_or(|value| value != "0"))
}

pub fn hold_select_lock_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_HOLD_SELECT_LOCK").is_none_or(|value| value != "0"))
}

/// Whether a held frame of a ground press repeats nothing because the cursor is over a unit
/// ([`hold_select_lock_on`]: never with the selection lock).
fn hold_pauses_over_unit(over_unit: bool, moving: bool, select_lock: bool) -> bool {
    over_unit && moving && !select_lock
}

/// Whether the frame before the UI pass drew the world with no loading screen over it (the window sets
/// it before the UI pass; [`press_plane`]).
static WORLD_SHOWN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static WINDOW_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn set_world_shown(shown: bool) {
    WINDOW_ACTIVE.store(true, std::sync::atomic::Ordering::Relaxed);
    WORLD_SHOWN.store(shown, std::sync::atomic::Ordering::Relaxed);
}

/// Whether world-space object loops (waypoint flames, portals, shrines) may start — true once
/// the 3D world is drawn without a loading screen over it (or in headless runs with no window).
pub fn world_audio_ready() -> bool {
    !WINDOW_ACTIVE.load(std::sync::atomic::Ordering::Relaxed)
        || WORLD_SHOWN.load(std::sync::atomic::Ordering::Relaxed)
}

/// A new ground press on a frame without bounds takes the plane target of [`held_plane_on`] when the
/// world is shown (`D2R_MOVE_PRESS_PLANE=0` off: such a press is refused as "no-presented-bounds").
/// Missing focus terrain or incomplete bounds after waypoint travel can otherwise block every new press.
/// As in [`held_plane_on`], let the movement planner handle the projected point.
/// HOST POLICY. A unit, object or item under such a press is not picked (no bounds); the press walks.
pub fn press_plane(configured: bool, bounds: bool) -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| std::env::var_os("D2R_MOVE_PRESS_PLANE").is_none_or(|value| value != "0"));
    press_plane_rule(configured, bounds, WORLD_SHOWN.load(std::sync::atomic::Ordering::Relaxed), on && held_plane_on())
}

fn press_plane_rule(configured: bool, bounds: bool, shown: bool, on: bool) -> bool {
    on && configured && !bounds && shown
}

/// One line when a run of plane-target frames begins and one when it ends (`bounds`: the frame had the drawn
/// terrain, so the cursor was off its floor; otherwise the terrain under the hero was not resident).
pub fn held_plane_trace(active: bool, bounds: bool) {
    use std::sync::atomic::{AtomicU32, Ordering};
    static FRAMES: AtomicU32 = AtomicU32::new(0);
    if active {
        if FRAMES.fetch_add(1, Ordering::Relaxed) == 0 {
            eprintln!("move: held plane target begins: {}", if bounds { "cursor off the floor" } else { "terrain not resident" });
        }
    } else {
        let frames = FRAMES.swap(0, Ordering::Relaxed);
        if frames > 0 {
            eprintln!("move: held plane target ends after {frames} frames");
        }
    }
}

pub fn arrived_commit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_MOVE_ARRIVED_COMMIT").is_none_or(|value| value != "0"))
}

/// Retries in a row after a denial before the ordinary cadence applies again (HOST POLICY: a denial that repeats
/// has a cause the next frame does not remove).
const DENIED_RETRIES: u8 = 3;

/// One frame's facts for [`MoveInput::frame`].
#[derive(Clone, Copy, Debug, Default)]
pub struct MoveFrame {
    /// A left press this frame that nothing else took (module note).
    pub free_press: bool,
    pub left_down: bool,
    /// The pointer is over the world (no panel, HUD or modal under it).
    pub over_world: bool,
    /// The cursor's ground subtile ([`ground_subtile`]).
    pub cursor_ground: Option<[f32; 2]>,
    /// The player's subtile (the camera focus).
    pub focus: Option<[f32; 2]>,
    /// winit modifier state (Ctrl / Shift are also tracked as keys).
    pub ctrl: bool,
    pub shift: bool,
    /// The hero walks or runs (a move request is running). Standing, a held move commits at once.
    pub moving: bool,
    /// The drawn hero stands at the end of its predicted path while the request still waits for the
    /// server's confirmation. The classic commit rule reads the client's own unit mode (module note: "a standing
    /// player's at the next frame"), so such a frame commits at once. `D2R_MOVE_ARRIVED_COMMIT=0`: never set.
    pub arrived: bool,
    /// The HUD stamina is 0: a run request walks (module note).
    pub no_stamina: bool,
    /// The pointer is over a drawn monster, NPC or level warp.
    pub over_unit: bool,
    /// When the selected unit disappears, the held button walks to the cursor.
    /// Set `D2R_HOLD_UNIT_GONE_WALK=0` to ignore this transition.
    pub unit_gone: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RouteIntent {
    from: Option<Position>,
    cursor: Position,
    run: bool,
}

/// Window supplies the live physical button edge and the identity published by Play.
/// A local reassignment changes `assignment` even when it preserves the placement epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroundPress {
    pub edge: u64,
    pub player: u32,
    pub placement_epoch: u64,
    pub assignment: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct GroundButtonFrame {
    /// Currently held physical edge in its original Play context.
    pub live: Option<GroundPress>,
    /// Edge captured on the queued pointer press being processed this frame.
    pub pressed_edge: Option<u64>,
}

/// An unknown/fallback route can still move normally, but has no planner completion evidence.
#[derive(Clone, Copy, Debug)]
pub struct GroundEndpoint {
    pub detour: bool,
    pub end: Position,
    pub reached: Option<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroundLeg {
    pub press: GroundPress,
    pub serial: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroundRouteOffer {
    pub leg: GroundLeg,
    pub predecessor: Option<GroundLeg>,
    /// The rounded cursor and the actual minimum-distance-adjusted input to the planner.
    pub cursor: Position,
    pub goal: Position,
    pub end: Position,
    pub run: bool,
    pub reached: bool,
    pub detour: bool,
}

#[derive(Clone, Copy, Debug)]
struct GroundRouteState {
    offer: GroundRouteOffer,
    written: bool,
    // Preserve the complete partial write while its successor and snapshot cross in flight.
    predecessor: Option<GroundRouteOffer>,
}

#[derive(Clone, Copy, Debug)]
pub enum GroundWriteResult {
    /// Actual point command after Play's range policy and a successful session write.
    Written { end: Position, run: bool },
    Denied,
}

#[derive(Debug)]
pub struct MoveInput {
    pub run_lock: bool,
    /// Outcome of the last frame evaluation, consumed only by private input tracing.
    pub frame_reason: &'static str,
    held: HashSet<u16>,
    mouse_held: HashSet<u8>,
    /// A free press started a walk and the left button is still down.
    mouse_walk: bool,
    /// The ground press holds the selection lock ([`hold_select_lock_on`]).
    select_lock: bool,
    /// A hold whose unit is gone walks to the cursor ([`hold_unit_gone_walk_on`]).
    unit_gone_walk: bool,
    /// Shift (Stand Still) went up while LMB stays down; the next held frame walks to the cursor
    /// ([`MoveInput::walk_after_stand_release`]).
    stand_release_walk: bool,
    ground_press: Option<GroundPress>,
    ground_route: Option<GroundRouteState>,
    ground_serial: u64,
    last_attempt: Option<(u64, RouteIntent, bool)>,
    /// Only a stationary keyboard refusal can make another gesture eligible to retry this intent.
    force_refusal: ForceRefusal,
    /// Window-side endpoint deduplication is independent of Play's write outcome.
    last_endpoint: Option<(Option<Position>, Position, bool)>,
    /// Denials in a row ([`DENIED_RETRIES`]).
    denied_streak: u8,
    missing_ground: bool,
    /// The Run key was held at the last [`Self::run_key_edge`].
    run_held: bool,
    /// Where a toggle saves the Always Run state ([`always_run`]); None: not saved (tests).
    store: Option<std::path::PathBuf>,
    /// The clock of [`Self::tick`].
    epoch: std::time::Instant,
    /// The lost-release check of the held keys and mouse buttons ([`ReleaseWatch`]).
    pub release_watch: ReleaseWatch,
    /// Always-on held-walk stall diagnostics ([`HeldWalkWatch`], lmbwalk).
    pub held_watch: HeldWalkWatch,
}

#[derive(Debug, PartialEq, Eq)]
enum ForceRefusal {
    None,
    SameGesture,
    FreshGesture,
}

/// Wait this long before treating an OS key-up or button-up state as a lost release. `GetAsyncKeyState`
/// can change a frame before the window processes WM_LBUTTONUP or WM_KEYUP. The discrepancy may be a late
/// event, counted by [`ReleaseWatch::late`].
pub const LOST_RELEASE_MS: u64 = 150;

/// The lost-release check (module note at [`LOST_RELEASE_MS`]); `id` is the virtual key (1 left, 2 right button).
#[derive(Debug, Default)]
pub struct ReleaseWatch {
    up_since: std::collections::HashMap<u32, u64>,
    /// Releases whose event came after the OS reported the button or key up (the race), and the longest gap.
    pub late: u32,
    pub late_max_ms: u64,
    pub lost: u32,
}

impl ReleaseWatch {
    pub fn up_since(&self, id: u32) -> Option<u64> {
        self.up_since.get(&id).copied()
    }

    /// Clear pending OS-up observation timers on focus loss while preserving session counters.
    pub fn clear_pending(&mut self) {
        self.up_since.clear();
    }

    /// One frame of `id`: Some(ms the OS reported it up) when the release is lost (the window releases it), else None.
    /// A release event that ends the gap first is counted as late.
    pub fn lost(&mut self, id: u32, window_down: bool, os_down: Option<bool>, now: u64) -> Option<u64> {
        if !window_down || os_down != Some(false) {
            if let Some(since) = self.up_since.remove(&id) {
                if !window_down {
                    self.late += 1;
                    self.late_max_ms = self.late_max_ms.max(now.saturating_sub(since));
                }
            }
            return None;
        }
        let since = *self.up_since.entry(id).or_insert(now);
        let up = now.saturating_sub(since);
        (up >= LOST_RELEASE_MS).then(|| {
            self.up_since.remove(&id);
            self.lost += 1;
            up
        })
    }
}

/// How long a held walk may stand with the button down and no request before [`HeldWalkWatch`] names the reason
/// (HOST POLICY, diagnostics only).
pub const HELD_STALL_REPORT_MS: u64 = 300;

/// Report each held-walk stall once. The left
/// button is down, the mouse walk is active, the hero stands and no request was selected for
/// [`HELD_STALL_REPORT_MS`]. The reason is the last decisive [`MoveInput::frame_reason`]; the repeat gates
/// "unchanged-intent" and "resend-cadence" keep the decision that preceded them.
#[derive(Debug, Default)]
pub struct HeldWalkWatch {
    stalled_since: Option<u64>,
    reported: bool,
    decisive: &'static str,
}

impl HeldWalkWatch {
    /// One frame. `held`: mouse walk active and the button down. Some((ms standing, reason)) once per stall.
    pub fn frame(&mut self, now: u64, held: bool, moving: bool, reason: &'static str) -> Option<(u64, &'static str)> {
        if !held {
            *self = Self::default();
            return None;
        }
        if !matches!(reason, "unchanged-intent" | "resend-cadence") || self.decisive.is_empty() {
            self.decisive = reason;
        }
        if moving || reason == "move-selected" {
            self.stalled_since = None;
            self.reported = false;
            return None;
        }
        let since = *self.stalled_since.get_or_insert(now);
        let standing = now.saturating_sub(since);
        if self.reported || standing < HELD_STALL_REPORT_MS {
            return None;
        }
        self.reported = true;
        Some((standing, if self.decisive == "move-selected" { "request-sent-but-hero-standing" } else { self.decisive }))
    }
}

impl Default for MoveInput {
    fn default() -> Self {
        Self { store: always_run::own_file(), ..Self::new(always_run::load()) }
    }
}

impl MoveInput {
    pub fn new(run_lock: bool) -> Self {
        Self { run_lock, frame_reason: "idle", held: HashSet::new(), mouse_held: HashSet::new(), mouse_walk: false, select_lock: hold_select_lock_on(), unit_gone_walk: hold_unit_gone_walk_on(), stand_release_walk: false,
            ground_press: None, ground_route: None,
            ground_serial: 0, last_attempt: None, force_refusal: ForceRefusal::None,
            last_endpoint: None, denied_streak: 0, missing_ground: false, run_held: false,
            store: None, epoch: std::time::Instant::now(), release_watch: ReleaseWatch::default(),
            held_watch: HeldWalkWatch::default() }
    }

    /// A physical key transition without separate modifier or auto-repeat information.
    pub fn key(&mut self, vk: u16, pressed: bool, keys: &GameKeys) {
        self.key_event(vk, pressed, false, keys, false, false);
    }

    /// Every window key event. Both keyboard slots and the modifier snapshot form one hold.
    pub fn key_event(&mut self, vk: u16, pressed: bool, repeat: bool, keys: &GameKeys, ctrl: bool, shift: bool) {
        let track = self.force_refusal != ForceRefusal::None;
        let was_force = track && self.force_moving(keys, ctrl, shift);
        if pressed {
            if self.held.insert(vk)
                && keys.by_id(RUN_LOCK).into_iter().flatten().any(|i| input_matches_press(keys, i, vk, ctrl, shift))
            {
                self.toggle_always_run();
            }
        } else {
            self.held.remove(&vk);
        }
        if track {
            self.force_transition(was_force, self.force_moving(keys, ctrl, shift), !repeat);
        }
    }

    fn force_transition(&mut self, was_down: bool, down: bool, genuine: bool) {
        if was_down != down {
            self.force_refusal = if down && genuine { ForceRefusal::FreshGesture } else { ForceRefusal::SameGesture };
        }
    }

    pub fn force_modifiers_changed(&mut self, keys: &GameKeys, old: (bool, bool), new: (bool, bool)) {
        if self.force_refusal != ForceRefusal::None {
            self.force_transition(self.force_moving(keys, old.0, old.1), self.force_moving(keys, new.0, new.1), true);
        }
    }

    /// A pending press belongs to the binding and world assignment on which it began.
    pub fn cancel_force_retry(&mut self) {
        if self.force_refusal == ForceRefusal::FreshGesture {
            self.force_refusal = ForceRefusal::SameGesture;
        }
    }

    /// Always Run (Run Lock key or the HUD's Run button) flips and is saved (module note).
    pub fn toggle_always_run(&mut self) {
        self.run_lock = !self.run_lock;
        if let Some(path) = &self.store {
            if let Err(e) = always_run::save(path, self.run_lock) {
                eprintln!("movement: Always Run not saved to {}: {e}", path.display());
            }
        }
    }

    /// Release held keys whose release events were lost and return those keys. This keeps a stuck Force Move
    /// or Move key from walking to the cursor on its own. The window checks the OS key state through
    /// `os_down` (`casts::os_key_down`).
    ///
    /// A release counts as lost only once the OS has reported the key up for
    /// [`LOST_RELEASE_MS`] while the window still holds it ([`ReleaseWatch`]).
    pub fn resync_keys(&mut self, os_down: impl Fn(u16) -> Option<bool>) -> Vec<u16> {
        let now = self.now_ms();
        let mut held: Vec<u16> = self.held.iter().copied().collect();
        held.sort_unstable();
        let lost: Vec<u16> = held.into_iter().filter(|vk| self.release_watch.lost(u32::from(*vk), true, os_down(*vk), now).is_some()).collect();
        for vk in &lost {
            self.held.remove(vk);
        }
        lost
    }

    /// The clock of [`Self::tick`] (ms since this input started).
    pub fn now_ms(&self) -> u64 {
        u64::try_from(self.epoch.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Side/middle mouse button (3..=5) transition for movement commands (Force Move, Stand Still, Run, Run Lock).
    pub fn mouse_event(&mut self, button: u8, pressed: bool, keys: &GameKeys, ctrl: bool, shift: bool) {
        if !(3..=5).contains(&button) {
            return;
        }
        let track = self.force_refusal != ForceRefusal::None;
        let was_force = track && self.force_moving(keys, ctrl, shift);
        if pressed {
            if self.mouse_held.insert(button) && bound_mouse_buttons(keys, RUN_LOCK).contains(&button) {
                self.toggle_always_run();
            }
        } else {
            self.mouse_held.remove(&button);
        }
        if track {
            self.force_transition(was_force, self.force_moving(keys, ctrl, shift), true);
        }
    }

    /// Release held side/middle mouse buttons whose release events were lost.
    pub fn resync_mouse(&mut self, os_down: impl Fn(u8) -> Option<bool>) -> Vec<u8> {
        let now = self.now_ms();
        let mut held: Vec<u8> = self.mouse_held.iter().copied().collect();
        held.sort_unstable();
        let lost: Vec<u8> = held
            .into_iter()
            .filter(|&b| self.release_watch.lost(0x100 + u32::from(b), true, os_down(b), now).is_some())
            .collect();
        for b in &lost {
            self.mouse_held.remove(b);
        }
        lost
    }

    /// Focus lost: no key or side mouse button stays held, the walk and pending timers end.
    /// `run_held` is preserved so the next frame sends `Action::RunKey { down: false }` if Run was held.
    pub fn clear(&mut self) {
        self.held.clear();
        self.mouse_held.clear();
        self.mouse_walk = false;
        self.stand_release_walk = false;
        self.held_watch = HeldWalkWatch::default();
        self.release_watch.clear_pending();
        self.clear_route();
    }

    /// End the physical mouse walk immediately, even when a new down precedes redraw.
    /// Shift with the left button attacks in place. Releasing Shift alone turns the press into a held walk
    /// to the cursor on the next frame, just as when a selected unit disappears.
    pub fn walk_after_stand_release(&mut self) {
        self.stand_release_walk = true;
    }

    pub fn release_mouse_walk(&mut self) {
        if self.mouse_walk {
            self.mouse_walk = false;
            self.clear_route();
        } else {
            self.cancel_ground_press();
        }
    }

    pub fn mouse_walk_active(&self) -> bool {
        self.mouse_walk
    }

    /// A server reassignment of the same hero (a local 0x15, a hit, a terminated motion or a short server stop; Play
    /// retires its ground assignment) while the left button stays down: the held walk continues with the press
    /// identity of the new assignment (`live`). Only the planned leg ends, and the next frame plans again from the
    /// confirmed cell. A server reposition leaves the held walk active.
    /// HOST POLICY: the endpoint deduplication stays, so the same endpoint from the same start cell (a server that
    /// keeps the hero where it stood, e.g. a plan collision that disagrees with the server's at a wall) is not sent
    /// again until the origin or the cursor cell changes; that stall is named by [`HeldWalkWatch`].
    /// Returns whether a held walk was kept.
    pub fn rebind_held_walk(&mut self, live: Option<GroundPress>) -> bool {
        if !self.mouse_walk {
            return false;
        }
        self.trace_ground_reset("server-reassignment");
        self.ground_route = None;
        self.ground_press = live;
        self.last_attempt = None;
        true
    }

    fn clear_route(&mut self) {
        self.cancel_ground_press();
        self.last_attempt = None;
        self.force_refusal = ForceRefusal::None;
        self.last_endpoint = None;
        self.missing_ground = false;
    }

    fn trace_ground_reset(&self, reason: &str) {
        if let Some(state) = self.ground_route && move_input_trace() {
            eprintln!("move: ground-leg-reset ms={} reason={reason} leg={:?} written={} endpoint={:?}",
                self.now_ms(), state.offer.leg, state.written, state.offer.end);
        }
    }

    /// A new cursor cell, goal or hovered unit retires a written leg; an offer still on
    /// its way to Play stays.
    fn retire_ground_route(&mut self, reason: &str) {
        if keep_offer() && self.ground_route.is_some_and(|state| !state.written) {
            return;
        }
        self.trace_ground_reset(reason);
        self.ground_route = None;
    }

    /// Also call at the physical release/focus/cancellation edge, before another frame is drawn.
    pub fn cancel_ground_press(&mut self) {
        self.ground_press = None;
        self.ground_route = None;
    }

    /// Publish this alongside the outbound action and on invalidation. Play checks it again
    /// before dispatching a queued held leg.
    pub fn pending_ground_route(&self) -> Option<GroundRouteOffer> {
        let state = self.ground_route?;
        (!state.written).then_some(state.offer)
    }

    /// Play and the write FIFO are observed independently. The snapshot can name the
    /// current offer, or the written partial from which our current offer was planned.
    pub fn owns_ground_sample(&self, accepted: GroundRouteOffer, keys: &GameKeys, ctrl: bool, shift: bool) -> bool {
        let Some(current) = self.ground_route else { return false };
        self.ground_press == Some(accepted.leg.press)
            && !self.holding(keys, STAND_STILL, &MoveFrame { ctrl, shift, ..Default::default() })
            && (current.offer == accepted || current.predecessor == Some(accepted))
    }

    /// The renderer may finish a written successor. Only a partial write can seed another replan.
    pub fn retained_ground_leg(&self) -> Option<GroundLeg> {
        let state = self.ground_route?;
        if state.written { Some(state.offer.leg) } else { state.offer.predecessor }
    }

    /// Deliver the outcome of this exact point write. An out-of-order receipt cannot
    /// clear or promote a later offer. A completed route cannot seed another successor.
    pub fn finish_ground_write(&mut self, offer: GroundRouteOffer, result: GroundWriteResult) {
        if let Some(state) = &mut self.ground_route && !state.written && state.offer == offer {
            match result {
                GroundWriteResult::Written { end, run } if (end, run) == (offer.end, offer.run) => {
                    state.written = true;
                    self.denied_streak = 0;
                }
                GroundWriteResult::Written { end, run } => {
                    // Play wrote a redirected or range-clamped endpoint (such as a doorway
                    // pass-through, corner slide, or room-reach clamp): keep cadence and
                    // deduplicate against the actual written endpoint so held movement can
                    // chain smoothly onto the full cursor target on the next cadence tick.
                    self.ground_route = None;
                    self.denied_streak = 0;
                    if let Some((from, _, _)) = self.last_endpoint {
                        self.last_endpoint = Some((from, end, run));
                    }
                }
                GroundWriteResult::Denied => {
                    self.ground_route = None;
                    // Nothing was written, so nothing may deduplicate against it.
                    if keep_offer() && self.denied_streak < DENIED_RETRIES {
                        self.denied_streak += 1;
                        self.last_endpoint = None;
                        self.last_attempt = None;
                        if move_input_trace() {
                            eprintln!("move: denied-retry ms={} streak={} leg={:?}", self.now_ms(), self.denied_streak, offer.leg);
                        }
                    }
                }
            }
        }
    }

    /// Wheel pulse (`WheelUp` / `WheelDown`): toggles Run Lock when bound to that wheel direction.
    pub fn wheel_event(&mut self, input: Input, keys: &GameKeys) {
        if matches!(input, Input::WheelUp | Input::WheelDown) && keys.by_id(RUN_LOCK).contains(&Some(input)) {
            self.toggle_always_run();
        }
    }

    fn holding(&self, keys: &GameKeys, id: u32, f: &MoveFrame) -> bool {
        keys.by_id(id).into_iter().flatten().any(|input| match input {
            Input::Key(vk) => {
                (self.held.contains(&vk) || (vk == 0x11 && f.ctrl) || (vk == 0x10 && f.shift))
                    && !(f.shift && !f.ctrl && keys.uses_input(Input::ShiftKey(vk)))
                    && !(f.ctrl && !f.shift && keys.uses_input(Input::CtrlKey(vk)))
            }
            Input::ShiftKey(vk) => f.shift && !f.ctrl && self.held.contains(&vk),
            Input::CtrlKey(vk) => f.ctrl && !f.shift && self.held.contains(&vk),
            Input::Mouse(b @ 3..=5) => self.mouse_held.contains(&b),
            _ => false,
        })
    }

    /// Force Move is held; a left press then never attacks
    /// (`casts::force_move_on`).
    pub fn force_moving(&self, keys: &GameKeys, ctrl: bool, shift: bool) -> bool {
        self.holding(keys, FORCE_MOVE, &MoveFrame { ctrl, shift, ..Default::default() })
    }

    /// loadperf Report 70: whether `frame_with_ground_route` can consult `MoveFrame::cursor_ground`
    /// this frame without a new mouse press or held mouse button.
    pub fn needs_cursor_ground(&self, keys: &GameKeys, ctrl: bool, shift: bool) -> bool {
        self.mouse_walk || self.ground_route.is_some() || self.force_moving(keys, ctrl, shift)
    }

    pub fn running(&self, keys: &GameKeys, f: &MoveFrame) -> bool {
        self.run_lock || self.holding(keys, RUN, f)
    }

    /// A unit press runs only with stamina and either Run or Always Run active.
    pub fn press_runs(&self, keys: &GameKeys, ctrl: bool, shift: bool, no_stamina: bool) -> bool {
        self.running(keys, &MoveFrame { ctrl, shift, ..Default::default() }) && !no_stamina
    }

    /// The Run key went down or up since the last frame (module note): the movement lane decides on 0x53 / 0x54.
    pub fn run_key_edge(&mut self, keys: &GameKeys, f: &MoveFrame) -> Option<Action> {
        let down = self.holding(keys, RUN, f);
        if down == self.run_held {
            return None;
        }
        self.run_held = down;
        Some(Action::RunKey { down, always_run: self.run_lock })
    }

    #[cfg(test)]
    fn frame(&mut self, now_ms: u64, f: MoveFrame, keys: &GameKeys) -> Option<Action> {
        self.frame_with_path(now_ms, f, keys, f.focus.and_then(route_origin), Some)
    }

    /// Resolve the route before recording its proposed endpoint. A refused route can be
    /// reconsidered when the hero or the cursor advances to another cell.
    fn frame_with_path(
        &mut self,
        now_ms: u64,
        f: MoveFrame,
        keys: &GameKeys,
        from: Option<Position>,
        route: impl FnOnce(Position) -> Option<Position>,
    ) -> Option<Action> {
        self.frame_with_ground_route(now_ms, f, keys, from, GroundButtonFrame::default(), |goal| {
            route(goal).map(|end| GroundEndpoint { end, reached: None, detour: false })
        }).map(|(action, _)| action)
    }

    /// On a fresh press the dequeued event's edge must equal the current down edge. A fully released tap
    /// still produces its ordinary action. The return value only proposes a write.
    pub fn frame_with_ground_route(
        &mut self,
        now_ms: u64,
        f: MoveFrame,
        keys: &GameKeys,
        from: Option<Position>,
        button: GroundButtonFrame,
        route: impl FnOnce(Position) -> Option<GroundEndpoint>,
    ) -> Option<(Action, Option<GroundRouteOffer>)> {
        if !f.left_down || f.free_press {
            self.stand_release_walk = false;
        }
        if f.free_press {
            self.trace_ground_reset("new-free-press");
            self.mouse_walk = f.left_down;
            self.clear_route();
            self.ground_press = button.live.filter(|p| f.left_down && Some(p.edge) == button.pressed_edge);
        } else if !f.left_down && self.mouse_walk {
            self.trace_ground_reset("left-down-gate");
            self.mouse_walk = false;
            self.clear_route();
        } else if self.stand_release_walk && f.left_down && !self.holding(keys, STAND_STILL, &f) {
            self.stand_release_walk = false;
            self.trace_ground_reset("stand-still-released");
            if move_input_trace() {
                eprintln!("move: input {now_ms} Stand Still went up with the button held; the hold walks to the cursor");
            }
            self.mouse_walk = true;
            self.clear_route();
            self.ground_press = button.live;
        } else if f.unit_gone && f.left_down && !self.mouse_walk && self.unit_gone_walk {
            // The held press's unit is gone; the hold is a ground walk from here ([`MoveFrame::unit_gone`])
            self.trace_ground_reset("pressed-unit-gone");
            if move_input_trace() {
                eprintln!("move: input {now_ms} the held press's unit is gone; the hold walks to the cursor");
            }
            self.mouse_walk = true;
            self.clear_route();
            self.ground_press = button.live;
        } else if self.ground_press != button.live {
            self.trace_ground_reset("live-owner-changed");
            self.cancel_ground_press();
        }
        if self.holding(keys, STAND_STILL, &f) {
            self.frame_reason = "stand-still";
            self.trace_ground_reset("stand-still");
            self.ground_route = None;
            return None;
        }
        let cursor = f.cursor_ground.filter(|_| f.over_world);
        let cursor_cell = cursor.and_then(to_position);
        if self.ground_route.is_some_and(|state| Some(state.offer.cursor) != cursor_cell) {
            self.retire_ground_route("cursor-cell-changed");
        }
        let missing_ground = self.mouse_walk && f.over_world && cursor.is_none();
        if missing_ground != self.missing_ground {
            self.missing_ground = missing_ground;
            if self.mouse_walk && move_input_trace() {
                eprintln!("move: input {now_ms} ground {} from {from:?}",
                    if missing_ground { "missing" } else { "available" });
            }
        }
        // A complete tap can reach the window before this frame draws.
        let force_walk = !f.free_press && !self.mouse_walk && self.holding(keys, FORCE_MOVE, &f);
        self.frame_reason = if f.over_world { "missing-floor" } else { "outside-world-scope" };
        let target = if f.free_press || self.mouse_walk {
            // a held button over a monster or NPC does not repeat while walking or running (module note);:
            // never for a ground press, which holds the selection lock (`hold_select_lock_on`)
            if !f.free_press && hold_pauses_over_unit(f.over_unit, f.moving, self.select_lock) {
                self.frame_reason = "moving-over-unit";
                self.retire_ground_route("moving-over-unit");
                return None;
            }
            cursor
        } else if force_walk {
            cursor
        } else {
            let dirs = [(MOVE_UP, [-1., -1.]), (MOVE_RIGHT, [1., -1.]), (MOVE_DOWN, [1., 1.]), (MOVE_LEFT, [-1., 1.])];
            let mut d = [0f32; 2];
            for (id, v) in dirs {
                if self.holding(keys, id, &f) {
                    d = [d[0] + v[0], d[1] + v[1]];
                }
            }
            let len = d[0].hypot(d[1]);
            self.frame_reason = if len > 0. { "direction-without-focus" } else { "no-movement-owner" };
            f.focus.filter(|_| len > 0.).map(|p| [p[0] + d[0] / len * KEY_STEP, p[1] + d[1] / len * KEY_STEP])
        }?;
        let run = self.running(keys, &f) && !f.no_stamina;
        // the classic minimum distance from the player (module note)
        let held = !f.free_press;
        let min = if run { MIN_RUN } else if held { MIN_HELD_WALK } else { MIN_PRESS };
        let target = f.focus.map_or(target, |p| {
            let d = [target[0] - p[0], target[1] - p[1]];
            let len = d[0].hypot(d[1]);
            if len > 0. && len < min { [p[0] + d[0] / len * min, p[1] + d[1] / len * min] } else { target }
        });
        let Some(target) = to_position(target) else {
            self.frame_reason = "invalid-target";
            self.trace_ground_reset("invalid-target");
            self.ground_route = None;
            return None;
        };
        if from.is_none() {
            self.trace_ground_reset("missing-route-origin");
            self.ground_route = None;
        } else if self.ground_route.is_some_and(|state| state.offer.goal != target) {
            self.retire_ground_route("goal-changed");
        }
        let intent = RouteIntent { from, cursor: target, run };
        let retry = force_walk && !f.moving && self.force_refusal == ForceRefusal::FreshGesture;
        // The commit rule's "walking or running" is the drawn hero ([`MoveFrame::arrived`])
        let travelling = f.moving && !f.arrived;
        if let Some((at, old, was_moving)) = self.last_attempt {
            if old == intent && (!was_moving || travelling) && !retry {
                self.frame_reason = "unchanged-intent";
                return None;
            }
            if travelling && now_ms.saturating_sub(at) < RESEND_MS {
                self.frame_reason = "resend-cadence";
                return None;
            }
        }
        self.last_attempt = Some((now_ms, intent, travelling));
        let resolved = route(target);
        self.force_refusal = if resolved.is_none() && force_walk && !f.moving {
            ForceRefusal::SameGesture
        } else {
            ForceRefusal::None
        };
        if move_input_trace() {
            let end = resolved.map(|plan| plan.end);
            eprintln!("move: input {now_ms} held {held} moving {} from {from:?} cursor {target:?} path {end:?} run {run}", f.moving);
        }
        // Only a previously written partial leg can be named. Every actual planner
        // attempt consumes it, including refusals, unknown routes and endpoint deduplication.
        // Frames skipped by the held cadence above made no planner attempt.
        let previous = self.ground_route.take();
        // An attempt that sends nothing leaves the offer on its way in place
        let on_its_way = previous.filter(|state| keep_offer() && !state.written);
        self.frame_reason = "planner-refused";
        let Some(planned) = resolved else {
            self.ground_route = on_its_way;
            return None;
        };
        let target = planned.end;
        if from == Some(target) {
            self.frame_reason = "endpoint-at-origin";
            self.ground_route = on_its_way;
            return None;
        }
        if self.last_endpoint.is_some_and(|(start, end, was_run)| {
            end == target && was_run == run && (travelling || start == from)
        }) {
            self.frame_reason = "unchanged-endpoint";
            self.ground_route = on_its_way;
            return None;
        }
        self.frame_reason = "move-selected";
        self.last_endpoint = Some((from, target, run));
        let predecessor = previous.filter(|state| state.written && !state.offer.reached).map(|state| state.offer);
        let offer = (|| {
            let press = self.ground_press?;
            let reached = planned.reached?;
            let cursor = cursor_cell?;
            from?;
            self.ground_serial = self.ground_serial.checked_add(1)?;
            Some(GroundRouteOffer {
                leg: GroundLeg { press, serial: self.ground_serial }, predecessor: predecessor.map(|p| p.leg), cursor,
                goal: intent.cursor, end: target, run, reached, detour: planned.detour,
            })
        })();
        self.ground_route = offer.map(|offer| GroundRouteState { offer, written: false, predecessor });
        Some((Action::Move { target, run }, offer))
    }

    /// [`Self::frame`] on the input's own clock (the window's frame).
    pub fn tick(
        &mut self,
        f: MoveFrame,
        keys: &GameKeys,
        from: Option<Position>,
        route: impl FnOnce(Position) -> Option<Position>,
    ) -> Option<Action> {
        let now = self.now_ms();
        self.frame_with_path(now, f, keys, from, route)
    }

    /// A held walk or a held key / mouse binding may need a request without an input event: the window keeps drawing.
    pub fn wants_frames(&self) -> bool {
        self.mouse_walk || !self.held.is_empty() || !self.mouse_held.is_empty()
    }

    /// The Esc key: resurrect while the server published the player dead (`MovementView::can_resurrect`).
    pub fn escape(&self, can_resurrect: bool) -> Option<Action> {
        can_resurrect.then_some(Action::Resurrect)
    }
}

/// The other player unit under `cursor` among this frame's drawn boxes (`FrameBounds::players`, `[x, y, w, h]`,
/// output pixels): the front one (the lowest box bottom on screen) when boxes overlap. A non-finite or empty box is
/// left out. HOST POLICY: the box is the monster pick box rule (engine `others::Others::bounds`); the
/// classic pick refines it on the drawn sprite (UNRESOLVED here).
pub fn player_under(players: &[(u32, [f32; 4])], cursor: [f32; 2]) -> Option<u32> {
    players
        .iter()
        .filter(|(_, r)| r.iter().all(|v| v.is_finite()) && r[2] > 0. && r[3] > 0.)
        .filter(|(_, r)| cursor[0] >= r[0] && cursor[0] <= r[0] + r[2] && cursor[1] >= r[1] && cursor[1] <= r[1] + r[3])
        .max_by(|a, b| (a.1[1] + a.1[3]).total_cmp(&(b.1[1] + b.1[3])))
        .map(|(id, _)| *id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monster_view::ViewPan;

    #[test]
    fn a_new_press_takes_the_plane_only_on_a_shown_world_without_bounds() {
        assert!(press_plane_rule(true, false, true, true));
        assert!(!press_plane_rule(true, true, true, true), "with bounds the drawn terrain decides");
        assert!(!press_plane_rule(true, false, false, true), "a loading screen takes no walk press");
        assert!(!press_plane_rule(false, false, true, true), "no world configured");
        assert!(!press_plane_rule(true, false, true, false), "the off switch");
    }

    #[test]
    fn trace_names_the_actual_planner_gate_and_endpoint() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        let from = Position { x: 5000, y: 5000 };
        let goal = Position { x: 5010, y: 5000 };
        let other = Position { x: 5011, y: 5000 };
        let held = MoveFrame { free_press: false, ..free([5010., 5000.]) };
        let step = |m: &mut MoveInput, ms, f, resolution: Option<Option<Position>>, reason| {
            let mut called = false;
            let action = m.frame_with_path(ms, f, &keys, Some(from), |_| {
                called = true;
                resolution.expect("unexpected planner call")
            });
            assert_eq!(called, resolution.is_some());
            assert_eq!(m.frame_reason, reason);
            assert_eq!(action.is_some(), reason == "move-selected");
        };
        step(&mut m, 0, held, None, "no-movement-owner");
        m.key(0x45, true, &keys);
        step(&mut m, 1, MoveFrame { shift: true, ..held }, None, "stand-still");
        step(&mut m, 2, MoveFrame { over_world: false, ..held }, None, "outside-world-scope");
        step(&mut m, 3, MoveFrame { cursor_ground: None, ..held }, None, "missing-floor");
        step(&mut m, 4, MoveFrame { cursor_ground: Some([f32::NAN, 1.]), ..held }, None, "invalid-target");
        step(&mut m, 5, held, Some(None), "planner-refused");
        step(&mut m, 6, held, None, "unchanged-intent");
        m.key(0x45, false, &keys);
        m.key(0x45, true, &keys);
        step(&mut m, 7, held, Some(Some(from)), "endpoint-at-origin");
        step(&mut m, 8, free([5010., 5000.]), Some(Some(goal)), "move-selected");
        m.select_lock = false; // the earlier rule (`D2R_HOLD_SELECT_LOCK=0`)
        step(&mut m, 9, MoveFrame { moving: true, over_unit: true, ..held }, None, "moving-over-unit");
        m.select_lock = true;
        let redirected = MoveFrame { moving: true, cursor_ground: Some([5011., 5000.]), ..held };
        step(&mut m, 10, redirected, None, "resend-cadence");
        step(&mut m, 400, redirected, Some(Some(goal)), "unchanged-endpoint");
        step(&mut m, 800, MoveFrame { cursor_ground: Some([5012., 5000.]), ..redirected }, Some(Some(other)), "move-selected");
    }

    /// A server reassignment (0x15 after a 0x4B resync, a hit, or a short stop) preserves a held walk.
    /// The next frame requests movement under the new press identity, even to the same endpoint.
    #[test]
    fn a_server_reassignment_keeps_the_held_walk_lmbwalk() {
        let keys = GameKeys::defaults();
        let old = GroundPress { edge: 7, player: 1, placement_epoch: 3, assignment: 10 };
        let new = GroundPress { assignment: 11, ..old };
        let start = Position { x: 5000, y: 5000 };
        let goal = Position { x: 5010, y: 5000 };
        let press = MoveFrame {
            free_press: true, left_down: true, over_world: true,
            cursor_ground: Some([5010., 5000.]), focus: Some([5000., 5000.]), ..Default::default()
        };
        let held = MoveFrame { free_press: false, ..press };
        let plan = |p: Position| Some(GroundEndpoint { end: p, reached: Some(true), detour: false });
        let mut m = MoveInput::new(false);
        let (action, offer) = m.frame_with_ground_route(0, press, &keys, Some(start),
            GroundButtonFrame { live: Some(old), pressed_edge: Some(7) }, plan).expect("the press walks");
        assert_eq!(action, Action::Move { target: goal, run: false });
        assert_eq!(offer.map(|o| o.leg.press), Some(old));
        // The server keeps the hero on the start cell: the same leg is not sent again (no oscillation at a wall).
        assert!(m.rebind_held_walk(Some(new)));
        assert_eq!(m.frame_with_ground_route(300, held, &keys, Some(start),
            GroundButtonFrame { live: Some(new), pressed_edge: None }, plan).map(|(a, _)| a), None);
        assert_eq!(m.frame_reason, "unchanged-endpoint");
        assert!(m.mouse_walk_active(), "the held walk survives");
        // The server stopped the hero short (or placed it elsewhere): the held walk requests again at once.
        let short = Position { x: 5004, y: 5000 };
        assert!(m.rebind_held_walk(Some(GroundPress { assignment: 12, ..old })));
        let renewed = GroundPress { assignment: 12, ..old };
        let (action, offer) = m.frame_with_ground_route(310, MoveFrame { focus: Some([5004., 5000.]), ..held }, &keys, Some(short),
            GroundButtonFrame { live: Some(renewed), pressed_edge: None }, plan)
            .expect("the held walk requests again from the reassigned cell");
        assert_eq!(action, Action::Move { target: goal, run: false });
        assert_eq!(offer.map(|o| o.leg.press), Some(renewed));
        // The cursor moves on: a new endpoint from the same cell is sent too.
        assert!(m.rebind_held_walk(Some(new)));
        let (action, _) = m.frame_with_ground_route(320, MoveFrame { focus: Some([5004., 5000.]), cursor_ground: Some([5012., 5000.]), ..held },
            &keys, Some(short), GroundButtonFrame { live: Some(new), pressed_edge: None }, plan).expect("a new cursor cell");
        assert_eq!(action, Action::Move { target: Position { x: 5012, y: 5000 }, run: false });
        assert!(!MoveInput::new(false).rebind_held_walk(Some(new)), "no held walk, nothing kept");
    }

    /// Check cursor changes, duplicate endpoints and denied requests during a held walk.
    #[test]
    fn a_held_request_on_its_way_is_never_lost() {
        let keys = GameKeys::defaults();
        let owner = GroundPress { edge: 7, player: 1, placement_epoch: 3, assignment: 10 };
        let start = Position { x: 5000, y: 5000 };
        let press = MoveFrame {
            free_press: true, left_down: true, over_world: true,
            cursor_ground: Some([5010., 5000.]), focus: Some([5000., 5000.]), ..Default::default()
        };
        let held = MoveFrame { free_press: false, moving: true, ..press };
        let plan = |p: Position| Some(GroundEndpoint { end: p, reached: Some(true), detour: false });
        let live = |pressed| GroundButtonFrame { live: Some(owner), pressed_edge: pressed };
        let mut m = MoveInput::new(false);
        let (_, first) = m.frame_with_ground_route(0, press, &keys, Some(start), live(Some(7)), plan).expect("the press walks");
        let first = first.expect("a ground offer");
        // rule 1: the hero steps, the cursor's ground cell changes under a still mouse; the offer is still on its way
        let stepped = MoveFrame { cursor_ground: Some([5011., 5000.]), focus: Some([5001., 5000.]), ..held };
        assert_eq!(m.frame_with_ground_route(20, stepped, &keys, Some(Position { x: 5001, y: 5000 }), live(None), plan).map(|(a, _)| a), None);
        assert_eq!(m.frame_reason, "resend-cadence");
        assert_eq!(m.pending_ground_route(), Some(first), "Play still finds the offer it is about to admit");
        // its receipt arrives; the written leg is then retired by the new cursor cell as before
        m.finish_ground_write(first, GroundWriteResult::Written { end: first.end, run: false });
        assert_eq!(m.frame_with_ground_route(40, stepped, &keys, Some(Position { x: 5001, y: 5000 }), live(None), plan).map(|(a, _)| a), None);
        assert_eq!((m.pending_ground_route(), m.retained_ground_leg()), (None, None));
        // rule 2: an attempt that ends on the endpoint deduplication leaves the next offer on its way in place
        let later = MoveFrame { cursor_ground: Some([5014., 5000.]), focus: Some([5004., 5000.]), ..held };
        let (_, second) = m.frame_with_ground_route(300, later, &keys, Some(Position { x: 5004, y: 5000 }), live(None), plan).expect("the held re-send");
        let second = second.expect("a ground offer");
        let arrived = MoveFrame { arrived: true, ..later };
        assert_eq!(m.frame_with_ground_route(310, arrived, &keys, Some(Position { x: 5004, y: 5000 }), live(None), plan).map(|(a, _)| a), None);
        assert_eq!(m.frame_reason, "unchanged-endpoint");
        assert_eq!(m.pending_ground_route(), Some(second));
        // rule 3: Play denies it; the next frame asks again although neither the cursor nor the hero moved
        m.finish_ground_write(second, GroundWriteResult::Denied);
        let (action, third) = m.frame_with_ground_route(320, arrived, &keys, Some(Position { x: 5004, y: 5000 }), live(None), plan)
            .expect("the denied request is asked again");
        assert_eq!(action, Action::Move { target: Position { x: 5014, y: 5000 }, run: false });
        assert!(third.is_some_and(|o| o.leg.serial > second.leg.serial));
        // a denial that repeats falls back to the ordinary records after DENIED_RETRIES
        let mut offer = third.unwrap();
        for _ in 1..DENIED_RETRIES {
            m.finish_ground_write(offer, GroundWriteResult::Denied);
            offer = m.frame_with_ground_route(330, arrived, &keys, Some(Position { x: 5004, y: 5000 }), live(None), plan)
                .and_then(|(_, o)| o).expect("retried");
        }
        m.finish_ground_write(offer, GroundWriteResult::Denied);
        assert_eq!(m.frame_with_ground_route(340, arrived, &keys, Some(Position { x: 5004, y: 5000 }), live(None), plan).map(|(a, _)| a), None);
    }

    /// The drawn hero stands at its path end while the request waits for the server: the held move
    /// commits at once (the classic rule reads the client's own unit mode), not after the 7-frame cadence.
    #[test]
    fn a_drawn_arrival_commits_at_the_next_frame() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        assert!(m.frame(0, free([5010., 5000.]), &keys).is_some());
        let held = MoveFrame { free_press: false, moving: true, focus: Some([5010., 5000.]), cursor_ground: Some([5020., 5000.]), ..free([0., 0.]) };
        assert_eq!(m.frame(40, held, &keys), None, "still travelling: the cadence holds");
        assert_eq!(m.frame_reason, "resend-cadence");
        assert_eq!(m.frame(80, MoveFrame { arrived: true, ..held }, &keys), Some(Action::Move { target: Position { x: 5020, y: 5000 }, run: false }));
        assert_eq!(m.frame(120, MoveFrame { arrived: true, ..held }, &keys), None, "once per arrival");
    }

    #[test]
    fn the_held_walk_watch_names_one_reason_per_stall_lmbwalk() {
        let mut w = HeldWalkWatch::default();
        assert_eq!(w.frame(0, true, false, "move-selected"), None);
        assert_eq!(w.frame(10, true, true, "unchanged-intent"), None);
        assert_eq!(w.frame(100, true, false, "planner-refused"), None);
        assert_eq!(w.frame(200, true, false, "unchanged-intent"), None);
        assert_eq!(w.frame(400, true, false, "unchanged-intent"), Some((300, "planner-refused")));
        assert_eq!(w.frame(900, true, false, "unchanged-intent"), None, "once per stall");
        assert_eq!(w.frame(950, true, false, "move-selected"), None);
        assert_eq!(w.frame(1000, true, false, "unchanged-intent"), None);
        assert_eq!(w.frame(1300, true, false, "unchanged-intent"), Some((300, "request-sent-but-hero-standing")));
        assert_eq!(w.frame(1400, false, false, "idle"), None, "a release ends the episode");
        assert_eq!(w.frame(1401, true, false, "missing-floor"), None);
        assert_eq!(w.frame(1800, true, false, "missing-floor"), Some((399, "missing-floor")));
    }

    /// The player press takes the box under the cursor, the front (lower) one where two overlap; bad boxes never.
    #[test]
    fn held_path_resolution_retries_a_short_endpoint_from_advanced_server_ground() {
        let keys = GameKeys::defaults();
        let point = |x, y| Position { x, y };
        let near_sill = point(4518, 5644);
        let bridge = point(4520, 5644);
        let cursor = point(4526, 5636);
        let short = point(4525, 5637);
        let frame = |start: Position, press, moving| MoveFrame {
            free_press: press, left_down: true, over_world: true, moving,
            cursor_ground: Some([f32::from(cursor.x), f32::from(cursor.y)]),
            focus: Some([f32::from(start.x), f32::from(start.y)]),
            ..Default::default()
        };
        let mut m = MoveInput::new(true);
        let action = |target| Some(Action::Move { target, run: true });
        assert_eq!(m.frame_with_path(0, frame(near_sill, true, false), &keys, Some(near_sill), |target| {
            assert_eq!(target, cursor);
            Some(short)
        }), action(short));
        assert_eq!(m.frame_with_path(70, frame(bridge, false, true), &keys, Some(bridge), |_| {
            panic!("the moving cadence has not elapsed")
        }), None);
        assert_eq!(m.frame_with_path(300, frame(bridge, false, true), &keys, Some(bridge), |_| Some(short)), None,
            "an active route does not resend its endpoint");
        assert_eq!(m.frame_with_path(310, frame(bridge, false, false), &keys, Some(bridge), |target| Some(target)), action(cursor),
            "the same cursor yields a new route from the confirmed stop");
        assert_eq!(m.frame_with_path(700, frame(bridge, false, false), &keys, Some(bridge), |_| {
            panic!("unchanged stationary origin and cursor")
        }), None);
        assert_eq!(m.frame_with_path(710, MoveFrame { left_down: false, ..frame(bridge, false, false) }, &keys, Some(bridge), |_| {
            panic!("release cancels the held route")
        }), None);
    }

    #[test]
    fn held_path_refusal_does_not_discard_intent() {
        let keys = GameKeys::defaults();
        let cursor = Position { x: 4526, y: 5636 };
        let from = Position { x: 4518, y: 5644 };
        let advanced = Position { x: 4520, y: 5644 };
        let press = MoveFrame {
            free_press: true, left_down: true, over_world: true,
            cursor_ground: Some([4526., 5636.]), focus: Some([4518., 5644.]),
            ..Default::default()
        };
        let hold = MoveFrame { free_press: false, ..press };
        let mut m = MoveInput::new(true);
        assert_eq!(m.frame_with_path(0, press, &keys, Some(from), |_| None), None);
        assert_eq!(m.frame_with_path(900, hold, &keys, Some(from), |_| {
            panic!("the same unavailable route should not spin")
        }), None);
        let reached = MoveFrame { focus: Some([4520., 5644.]), ..hold };
        assert_eq!(m.frame_with_path(901, reached, &keys, Some(advanced), Some), Some(Action::Move { target: cursor, run: true }));
    }

    #[test]
    fn force_move_repress_retries_only_the_refused_gesture() {
        use d2r_ui::bindings::game_keys::{KeyFile, Record};

        let from = Position { x: 4806, y: 5674 };
        let aim = Position { x: 4789, y: 5674 };
        let frame = MoveFrame {
            over_world: true, cursor_ground: Some([4789., 5674.]),
            focus: Some([4806., 5674.]), ..Default::default()
        };
        for vk in [0x45, 0x46] {
            let mut keys = GameKeys::defaults();
            if vk != 0x45 {
                keys.apply_key_file(&KeyFile { header: 0x25, records: vec![Record { command: FORCE_MOVE, code: vk, slot: 1 }] });
            }
            for run in [false, true] {
                let mut m = MoveInput::new(run);
                let step = |m: &mut MoveInput, ms, f, resolution: Option<Option<Position>>| {
                    let mut invoked = false;
                    let action = m.frame_with_path(ms, f, &keys, Some(from), |_| {
                        invoked = true;
                        resolution.expect("unexpected planner call")
                    });
                    assert_eq!(invoked, resolution.is_some());
                    action
                };
                m.key(vk, true, &keys);
                assert_eq!(step(&mut m, 0, frame, Some(None)), None);
                m.key_event(vk, true, true, &keys, false, false);
                assert_eq!(step(&mut m, 300, frame, None), None);
                m.key(vk, false, &keys);
                assert_eq!(step(&mut m, 400, frame, None), None);
                m.key(vk, true, &keys);
                assert_eq!(step(&mut m, 1000, frame, Some(None)), None);
                assert_eq!(step(&mut m, 1300, frame, None), None);
                m.key(vk, false, &keys);
                m.key(vk, true, &keys); // Both edges before redraw.
                assert_eq!(step(&mut m, 1400, MoveFrame { over_world: false, ..frame }, None), None);
                assert_eq!(step(&mut m, 1500, frame, Some(Some(aim))), Some(Action::Move { target: aim, run }));
                m.key(vk, false, &keys);
                m.key(vk, true, &keys);
                assert_eq!(step(&mut m, 1800, frame, None), None);
                let changed = MoveFrame { cursor_ground: Some([4788., 5674.]), ..frame };
                assert_eq!(step(&mut m, 1900, changed, Some(None)), None);
                m.key(vk, false, &keys);
                m.key(vk, true, &keys);
                assert_eq!(step(&mut m, 2000, changed, Some(Some(aim))), None, "previously offered endpoint");
                assert_eq!(step(&mut m, 2300, changed, None), None);
            }
        }
    }

    #[test]
    fn force_move_uses_one_gesture_across_both_slots() {
        use d2r_ui::bindings::game_keys::{KeyFile, Record};
        let mut keys = GameKeys::defaults();
        keys.apply_key_file(&KeyFile { header: 0x25, records: vec![
            Record { command: FORCE_MOVE, code: 0x46, slot: 1 },
            Record { command: FORCE_MOVE, code: 0x11, slot: 0 },
        ] });
        let mut m = MoveInput::new(false);
        let frame = MoveFrame { free_press: false, left_down: false, ..free([5010., 5000.]) };
        let from = frame.focus.and_then(route_origin);
        m.key(0x46, true, &keys);
        assert_eq!(m.frame_with_path(0, frame, &keys, from, |_| None), None);
        m.force_modifiers_changed(&keys, (false, false), (true, false));
        m.key_event(0x46, false, false, &keys, true, false);
        m.key_event(0x46, true, false, &keys, true, false);
        m.force_modifiers_changed(&keys, (true, false), (false, false));
        assert_eq!(m.frame_with_path(400, frame, &keys, from, |_| panic!("continuous alternate slot")), None);
        m.key(0x46, false, &keys);
        m.key_event(0x46, true, true, &keys, false, false);
        assert_eq!(m.frame_with_path(800, frame, &keys, from, |_| panic!("repeat after release repair")), None);
        m.key(0x46, false, &keys);
        m.key(0x46, true, &keys);
        assert!(m.frame_with_path(900, frame, &keys, from, Some).is_some());
    }

    #[test]
    fn force_press_keeps_mouse_refusals_and_moving_cadence() {
        let keys = GameKeys::defaults();
        let mouse = free([5010., 5000.]);
        let held = MoveFrame { free_press: false, ..mouse };
        let key = MoveFrame { left_down: false, ..held };
        let from = mouse.focus.and_then(route_origin);
        let mut m = MoveInput::new(false);
        assert_eq!(m.frame_with_path(0, mouse, &keys, from, |_| None), None);
        m.key(0x45, true, &keys);
        assert_eq!(m.frame_with_path(400, held, &keys, from, |_| panic!("held mouse owns the refusal")), None);
        m.release_mouse_walk();
        assert_eq!(m.frame_with_path(500, key, &keys, from, |_| None), None);
        m.key(0x45, false, &keys);
        m.key(0x45, true, &keys);
        let moving = MoveFrame { moving: true, ..key };
        assert_eq!(m.frame_with_path(501, moving, &keys, from, |_| panic!("moving cadence")), None);
        assert_eq!(m.frame_with_path(900, moving, &keys, from, |_| panic!("still moving")), None);
        assert!(m.frame_with_path(1000, key, &keys, from, Some).is_some());
    }

    #[test]
    fn the_player_under_the_cursor_is_the_front_box() {
        let players = [(3, [100., 100., 40., 80.]), (4, [110., 120., 40., 80.]), (5, [f32::NAN, 0., 1., 1.]), (6, [0., 0., 0., 50.])];
        assert_eq!(player_under(&players, [105., 110.]), Some(3));
        assert_eq!(player_under(&players, [120., 150.]), Some(4), "both boxes: the lower bottom is in front");
        assert_eq!(player_under(&players, [300., 300.]), None);
        assert_eq!(player_under(&players, [0., 10.]), None, "an empty box");
        assert_eq!(player_under(&[], [105., 110.]), None);
    }

    fn view() -> GameplayView {
        GameplayView::new(Some(Position { x: 5000, y: 5000 }), [1920., 1080.], ViewPan::Closed).unwrap()
    }

    #[test]
    fn the_ground_point_inverts_the_gameplay_projection() {
        let v = view();
        for p in [[5000., 5000.], [5010., 4995.], [4990.5, 5007.25], [5049., 5049.]] {
            let px = v.project(p, 0.).unwrap();
            let back = ground_subtile(&v, px).unwrap();
            assert!((back[0] - p[0]).abs() < 1e-2 && (back[1] - p[1]).abs() < 1e-2, "{p:?} -> {px:?} -> {back:?}");
        }
        // the screen centre is just below the focus (focus drawn above centre)
        let c = ground_subtile(&v, [960., 540.]).unwrap();
        assert!(c[0] > 5000. && c[1] > 5000.);
    }

    fn free(cursor: [f32; 2]) -> MoveFrame {
        MoveFrame { free_press: true, left_down: true, over_world: true, cursor_ground: Some(cursor), focus: Some([5000., 5000.]), ..Default::default() }
    }

    #[test]
    fn a_free_press_walks_and_a_held_button_follows_the_cursor_at_the_resend_rate() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        assert_eq!(m.frame(0, free([5010.2, 5003.6]), &keys), Some(Action::Move { target: Position { x: 5010, y: 5004 }, run: false }));
        let hold = |c: [f32; 2]| MoveFrame { free_press: false, moving: true, ..free(c) };
        assert_eq!(m.frame(50, hold([5011., 5004.]), &keys), None, "inside the resend interval");
        assert_eq!(m.frame(250, hold([5010., 5004.]), &keys), None, "same subtile");
        assert_eq!(m.frame(RESEND_MS - 1, hold([5012., 5004.]), &keys), None, "7 classic frames not yet passed");
        assert_eq!(m.frame(RESEND_MS, hold([5012., 5004.]), &keys), Some(Action::Move { target: Position { x: 5012, y: 5004 }, run: false }));
        // a standing hero (the path ended) commits a held change at once
        assert_eq!(m.frame(RESEND_MS + 40, MoveFrame { moving: false, ..hold([5016., 5004.]) }, &keys), Some(Action::Move { target: Position { x: 5016, y: 5004 }, run: false }));
        assert_eq!(m.frame(RESEND_MS + 80, hold([5018., 5004.]), &keys), None, "walking again: the interval");
        // the pointer moves over a panel: no target
        assert_eq!(m.frame(600, MoveFrame { over_world: false, ..hold([5020., 5004.]) }, &keys), None);
        // released: nothing more
        assert_eq!(m.frame(900, MoveFrame { left_down: false, ..hold([5030., 5004.]) }, &keys), None);
        assert_eq!(m.frame(1200, MoveFrame { left_down: true, ..hold([5030., 5004.]) }, &keys), None, "a held button without a free press");
        // no cursor ground (pan unresolved): nothing
        assert_eq!(m.frame(2000, MoveFrame { cursor_ground: None, ..free([0., 0.]) }, &keys), None);
    }

    #[test]
    fn a_press_and_release_before_redraw_moves_once() {
        let keys = GameKeys::defaults();
        let tap = MoveFrame { left_down: false, ..free([5010., 5000.]) };
        for run in [false, true] {
            let mut m = MoveInput::new(run);
            assert_eq!(m.frame(0, tap, &keys), Some(Action::Move { target: Position { x: 5010, y: 5000 }, run }));
            assert!(!m.wants_frames(), "the released tap does not arm a hold");
            let idle = MoveFrame { free_press: false, ..tap };
            assert_eq!(m.frame(RESEND_MS, idle, &keys), None);
            let taken_press = MoveFrame { left_down: true, cursor_ground: Some([5012., 5000.]), ..idle };
            assert_eq!(m.frame(2 * RESEND_MS, taken_press, &keys), None, "a later consumed press cannot restart the tap");
        }
    }

    #[test]
    fn run_lock_run_stand_still_and_force_move_keys() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        // R toggles the lock once per press (repeats ignored)
        m.key(0x52, true, &keys);
        m.key(0x52, true, &keys);
        assert!(m.run_lock);
        m.key(0x52, false, &keys);
        assert_eq!(m.frame(0, free([5005., 5000.]), &keys), Some(Action::Move { target: Position { x: 5005, y: 5000 }, run: true }));
        // Ctrl held with the lock on still runs (Run OR Always Run)
        let ctrl = MoveFrame { ctrl: true, ..free([5006., 5000.]) };
        assert_eq!(m.frame(10, ctrl, &keys), Some(Action::Move { target: Position { x: 5006, y: 5000 }, run: true }));
        // Shift (Stand Still) suppresses the move
        assert_eq!(m.frame(20, MoveFrame { shift: true, ..free([5007., 5000.]) }, &keys), None);
        // E (Force Move) walks to the cursor without a press
        m.key(0x45, true, &keys);
        assert!(m.force_moving(&keys, false, false)); // The cast path reads it
        let idle = MoveFrame { free_press: false, left_down: false, ..free([5008., 5000.]) };
        assert_eq!(m.frame(500, idle, &keys), Some(Action::Move { target: Position { x: 5008, y: 5000 }, run: true }));
        m.key(0x45, false, &keys);
        assert!(!m.force_moving(&keys, false, false));
        m.clear();
        assert_eq!(m.frame(1000, MoveFrame { free_press: false, left_down: false, ..free([5009., 5000.]) }, &keys), None);
    }

    /// Start walking. Forward each Run key edge once with the Always Run state. Toggling Always Run sends no edge.
    #[test]
    fn run_or_always_run_starts_walking_and_hands_on_run_key_edges() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        let at = |x: f32| free([x, 5000.]);
        assert_eq!(m.frame(0, at(5010.), &keys), Some(Action::Move { target: Position { x: 5010, y: 5000 }, run: false }));
        assert_eq!(m.run_key_edge(&keys, &at(5010.)), None);
        // Ctrl (Run) down: an edge, a run; held: no new edge
        let ctrl = |x: f32| MoveFrame { ctrl: true, ..at(x) };
        assert_eq!(m.run_key_edge(&keys, &ctrl(5011.)), Some(Action::RunKey { down: true, always_run: false }));
        assert_eq!(m.run_key_edge(&keys, &ctrl(5011.)), None);
        assert_eq!(m.frame(10, ctrl(5011.), &keys), Some(Action::Move { target: Position { x: 5011, y: 5000 }, run: true }));
        // R (Always Run) on: no edge; Ctrl up: an edge that carries Always Run; both up: walk
        m.key(0x52, true, &keys);
        m.key(0x52, true, &keys);
        m.key(0x52, false, &keys);
        assert!(m.run_lock);
        assert_eq!(m.run_key_edge(&keys, &ctrl(5012.)), None);
        assert_eq!(m.run_key_edge(&keys, &at(5012.)), Some(Action::RunKey { down: false, always_run: true }));
        assert_eq!(m.frame(20, at(5012.), &keys), Some(Action::Move { target: Position { x: 5012, y: 5000 }, run: true }));
        m.key(0x52, true, &keys);
        m.key(0x52, false, &keys);
        assert_eq!(m.frame(30, at(5013.), &keys), Some(Action::Move { target: Position { x: 5013, y: 5000 }, run: false }));
        // a Run key bound in the key file's own slot (held set) counts the same
        m.key(0x11, true, &keys);
        assert_eq!(m.run_key_edge(&keys, &at(5014.)), Some(Action::RunKey { down: true, always_run: false }));
        m.key(0x11, false, &keys);
        assert_eq!(m.run_key_edge(&keys, &at(5014.)), Some(Action::RunKey { down: false, always_run: false }));
    }

    /// The Always Run start state and its own store (module note): `D2R_MOVE_RUN`, then the own file, then the D2R
    /// `Settings.json` key, then walking; a toggle writes the own file and keeps its other keys.
    #[test]
    fn always_run_starts_as_saved_and_a_toggle_saves_it() {
        use always_run::{initial, save, value_in};
        let on = br#"{"Always Run": 1, "Gamma": 3}"#;
        let off = br#"{"Always Run": 0}"#;
        assert!(!initial(None, None, None), "a new profile walks");
        assert!(initial(None, None, Some(on)), "the D2R file");
        assert!(!initial(None, Some(off), Some(on)), "the own file first");
        assert!(!initial(None, Some(b"{}"), Some(b"{}")));
        assert!(!initial(None, Some(b"not json"), None));
        assert!(initial(Some("1"), Some(off), None) && !initial(Some("0"), None, Some(on)), "the switch forces");
        assert_eq!(value_in(br#"{"Always Run": "1"}"#), None, "only a number counts");
        let dir = std::env::temp_dir().join(format!("clientmove-always-run-{}", std::process::id()));
        let file = dir.join("settings1300.json");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(&file, br#"{"Other": 5}"#).unwrap();
        let keys = GameKeys::defaults();
        let mut m = MoveInput { store: Some(file.clone()), ..MoveInput::new(false) };
        m.key(0x52, true, &keys);
        m.key(0x52, false, &keys);
        let saved = std::fs::read(&file).unwrap();
        assert_eq!(value_in(&saved), Some(true));
        assert_eq!(serde_json::from_slice::<serde_json::Value>(&saved).unwrap()["Other"], 5, "other keys kept");
        m.toggle_always_run(); // the HUD button
        assert_eq!(value_in(&std::fs::read(&file).unwrap()), Some(false));
        save(&dir.join("new").join("s.json"), true).unwrap();
        assert_eq!(value_in(&std::fs::read(dir.join("new").join("s.json")).unwrap()), Some(true), "a missing file is made");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A switch updates a held walk immediately. After release it changes only the indicator.
    #[test]
    fn a_walk_run_switch_changes_a_held_move_but_not_a_released_click() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(true);
        let hold = |c: [f32; 2]| MoveFrame { free_press: false, moving: true, ..free(c) };
        assert_eq!(m.frame(0, free([5010., 5000.]), &keys), Some(Action::Move { target: Position { x: 5010, y: 5000 }, run: true }));
        // held: R switches to walk; the indicator changes at once, the same target goes out with the walk at the next
        // held commit (RESEND_MS after the last one)
        m.key(0x52, true, &keys);
        m.key(0x52, false, &keys);
        assert!(!m.run_lock, "the indicator shows walk at once");
        assert_eq!(m.frame(30, hold([5010., 5000.]), &keys), None, "inside RESEND_MS");
        assert_eq!(m.frame(RESEND_MS, hold([5010., 5000.]), &keys), Some(Action::Move { target: Position { x: 5010, y: 5000 }, run: false }));
        assert_eq!(m.frame(RESEND_MS + 40, hold([5010., 5000.]), &keys), None, "written once");
        // Ctrl held while the button is down: run again at the next commit
        assert_eq!(m.frame(2 * RESEND_MS, MoveFrame { ctrl: true, ..hold([5010., 5000.]) }, &keys), Some(Action::Move { target: Position { x: 5010, y: 5000 }, run: true }));
        // a click and release, then a switch: nothing is written, the indicator still changes
        assert_eq!(m.frame(1000, free([5030., 5000.]), &keys), Some(Action::Move { target: Position { x: 5030, y: 5000 }, run: false }));
        let released = MoveFrame { left_down: false, ..hold([5030., 5000.]) };
        assert_eq!(m.frame(1050, released, &keys), None);
        m.key(0x52, true, &keys);
        m.key(0x52, false, &keys);
        assert!(m.run_lock);
        for t in [1060, 1300, 2000] {
            assert_eq!(m.frame(t, released, &keys), None, "the released move keeps its walk");
        }
        // the next click runs
        assert_eq!(m.frame(2100, free([5040., 5000.]), &keys), Some(Action::Move { target: Position { x: 5040, y: 5000 }, run: true }));
    }

    /// A held ground walk keeps its empty selection when the cursor crosses a monster or NPC.
    #[test]
    fn a_held_ground_walk_repeats_over_a_unit() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        m.select_lock = true;
        assert!(m.frame(0, free([5010., 5000.]), &keys).is_some());
        let over = MoveFrame { free_press: false, moving: true, over_unit: true, ..free([5020., 5000.]) };
        assert!(m.frame(RESEND_MS, over, &keys).is_some(), "over a unit while moving: the hold repeats");
        assert!(!hold_pauses_over_unit(true, true, true) && hold_pauses_over_unit(true, true, false));
        assert!(!hold_pauses_over_unit(true, false, false) && !hold_pauses_over_unit(false, true, false));
    }

    /// Once the selected unit disappears, walk to the cursor until the button is released.
    #[test]
    fn a_hold_whose_unit_is_gone_walks_to_the_cursor() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        m.unit_gone_walk = true;
        let held = MoveFrame { free_press: false, ..free([5010., 5000.]) };
        assert_eq!(m.frame(0, held, &keys), None, "the unit holds the press");
        assert!(!m.mouse_walk_active());
        assert_eq!(m.frame(10, MoveFrame { unit_gone: true, ..held }, &keys), Some(Action::Move { target: Position { x: 5010, y: 5000 }, run: false }));
        assert!(m.mouse_walk_active());
        assert_eq!(m.frame(20, MoveFrame { left_down: false, ..held }, &keys), None);
        assert!(!m.mouse_walk_active(), "the button went up");
        let mut off = MoveInput::new(false);
        off.unit_gone_walk = false; // `D2R_HOLD_UNIT_GONE_WALK=0`
        assert_eq!(off.frame(0, MoveFrame { unit_gone: true, ..held }, &keys), None);
    }

    /// Releasing Shift alone starts walking even when the attack in place left no pending walk.
    #[test]
    fn releasing_stand_still_with_the_button_held_walks_to_the_cursor() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        assert_eq!(m.frame(0, MoveFrame { shift: true, ..free([5010., 5000.]) }, &keys), None, "Shift: stand still");
        let held = MoveFrame { free_press: false, ..free([5012., 5000.]) };
        assert_eq!(m.frame(10, MoveFrame { shift: true, ..held }, &keys), None, "still standing while Shift is down");
        m.release_mouse_walk(); // what the Round 66 rule (and a cancelled stand-still cast) left behind
        assert_eq!(m.frame(20, held, &keys), None, "without the release rule the hold stays dead");
        m.walk_after_stand_release();
        assert_eq!(m.frame(30, MoveFrame { shift: true, ..held }, &keys), None, "Shift down again: no walk yet");
        assert_eq!(m.frame(40, held, &keys), Some(Action::Move { target: Position { x: 5012, y: 5000 }, run: false }));
        assert!(m.mouse_walk_active());
        // the request does not outlive the button
        let mut n = MoveInput::new(false);
        n.walk_after_stand_release();
        assert_eq!(n.frame(50, MoveFrame { left_down: false, ..held }, &keys), None);
        assert_eq!(n.frame(60, held, &keys), None, "a later held frame without a fresh release does not walk");
    }

    /// With `D2R_HOLD_SELECT_LOCK=0`, hovering a monster or NPC pauses repeats while moving.
    /// Standing or leaving the unit resumes them. Running requires stamina.
    #[test]
    fn a_held_button_over_a_unit_does_not_repeat_while_moving() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        m.select_lock = false;
        assert!(m.frame(0, free([5010., 5000.]), &keys).is_some());
        let over = MoveFrame { free_press: false, moving: true, over_unit: true, ..free([5020., 5000.]) };
        assert_eq!(m.frame(RESEND_MS, over, &keys), None, "over a unit while moving");
        let still = MoveFrame { moving: false, ..over };
        assert!(m.frame(2 * RESEND_MS, still, &keys).is_some(), "standing: the repeat walks");
        let off = MoveFrame { over_unit: false, cursor_ground: Some([5030., 5000.]), ..over };
        assert!(m.frame(3 * RESEND_MS, off, &keys).is_some(), "off the unit");
        assert!(!m.press_runs(&keys, false, false, false));
        m.run_lock = true;
        assert!(m.press_runs(&keys, false, false, false) && !m.press_runs(&keys, false, false, true));
    }

    /// Without stamina a press uses the walk flag and distance.
    #[test]
    fn a_run_without_stamina_walks() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(true);
        let empty = |c: [f32; 2]| MoveFrame { no_stamina: true, ..free(c) };
        assert_eq!(m.frame(0, empty([5001., 5000.]), &keys), Some(Action::Move { target: Position { x: 5003, y: 5000 }, run: false }));
        let held = MoveFrame { free_press: false, moving: true, ..empty([5000., 5002.]) };
        assert_eq!(m.frame(RESEND_MS, held, &keys), Some(Action::Move { target: Position { x: 5000, y: 5004 }, run: false }));
        // stamina back: the next commit runs again
        let back = MoveFrame { no_stamina: false, ..held };
        assert_eq!(m.frame(2 * RESEND_MS, back, &keys), Some(Action::Move { target: Position { x: 5000, y: 5005 }, run: true }));
    }

    /// Extend a nearby target to the minimum movement distance.
    #[test]
    fn a_near_target_moves_out_to_the_classic_minimum_distance() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(false);
        let hold = |c: [f32; 2]| MoveFrame { free_press: false, moving: true, ..free(c) };
        // a walk press 1 subtile east: 3 subtiles
        assert_eq!(m.frame(0, free([5001., 5000.]), &keys), Some(Action::Move { target: Position { x: 5003, y: 5000 }, run: false }));
        // held walk 2 subtiles south: 4
        assert_eq!(m.frame(RESEND_MS, hold([5000., 5002.]), &keys), Some(Action::Move { target: Position { x: 5000, y: 5004 }, run: false }));
        // a run (lock on) 1 subtile west: 5, pressed or held
        let mut r = MoveInput::new(true);
        assert_eq!(r.frame(0, free([4999., 5000.]), &keys), Some(Action::Move { target: Position { x: 4995, y: 5000 }, run: true }));
        assert_eq!(r.frame(RESEND_MS, hold([5000., 4999.]), &keys), Some(Action::Move { target: Position { x: 5000, y: 4995 }, run: true }));
        // a far target stays where it is
        assert_eq!(r.frame(2 * RESEND_MS, hold([5020., 5000.]), &keys), Some(Action::Move { target: Position { x: 5020, y: 5000 }, run: true }));
    }

    /// A held move ends on both release paths.
    /// (a) The release lands on a HUD / panel element: the window's left button arm sets `ui.down` before any widget
    ///     sees the frame (`UiState::left_button` is the only writer; widgets read per-frame copies), so the walk ends
    ///     whatever the release lands on.
    /// (c) A key release that maps to another key (a layout change while the key is held) leaves the key held: Force
    ///     Move would walk to the cursor with no input; the OS key resync releases it.
    #[test]
    fn a_held_move_ends_on_every_release_path() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(true);
        assert!(m.frame(0, free([5010., 5000.]), &keys).is_some(), "a free press walks");
        let held = MoveFrame { free_press: false, ..free([5012., 5000.]) };
        assert!(m.frame(300, held, &keys).is_some(), "the held button follows the cursor");
        // (a) the release over the HUD: the button is up, the cursor not over the world
        let on_hud = MoveFrame { free_press: false, left_down: false, over_world: false, ..free([5014., 5000.]) };
        assert_eq!(m.frame(600, on_hud, &keys), None);
        let back = MoveFrame { free_press: false, left_down: false, ..free([5016., 5000.]) };
        for t in [900, 1200, 5000] {
            assert_eq!(m.frame(t, back, &keys), None, "no walk without a held button or key");
        }
        assert!(!m.wants_frames());
        // (c) Force Move pressed as E (0x45), its release reported as another key (0x59): still held
        m.key(0x45, true, &keys);
        m.key(0x59, false, &keys);
        assert!(m.frame(6000, back, &keys).is_some(), "the stuck key walks to the cursor");
        assert!(m.resync_keys(|vk| Some(vk != 0x45)).is_empty(), "the first OS-up frame is not a lost release yet");
        m.epoch -= std::time::Duration::from_millis(LOST_RELEASE_MS);
        assert_eq!(m.resync_keys(|vk| Some(vk != 0x45)), vec![0x45], "the OS reports E up for LOST_RELEASE_MS");
        assert_eq!(m.frame(7000, back, &keys), None);
        assert!(!m.force_moving(&keys, false, false));
        // a key the OS still reports down stays held; without an OS state nothing changes
        m.key(0x45, true, &keys);
        assert!(m.resync_keys(|_| Some(true)).is_empty() && m.resync_keys(|_| None).is_empty());
        assert!(m.force_moving(&keys, false, false));
    }

    /// A release event can arrive after the OS state changes. Only count the release as lost if the OS
    /// reports the key up for LOST_RELEASE_MS without an event.
    #[test]
    fn a_late_release_event_is_not_a_lost_release() {
        let mut w = ReleaseWatch::default();
        // the race: OS up at 100, the window's release event before the next frames
        assert_eq!(w.lost(1, true, Some(false), 100), None);
        assert_eq!(w.lost(1, true, Some(false), 116), None);
        assert_eq!(w.lost(1, false, Some(false), 133), None);
        assert_eq!((w.late, w.late_max_ms, w.lost), (1, 33, 0));
        // a held button the OS still reports down, or no OS state: nothing
        assert_eq!(w.lost(1, true, Some(true), 200), None);
        assert_eq!(w.lost(1, true, None, 10_000), None);
        // a lost release: OS up from 300, the window still holds it at 300 + LOST_RELEASE_MS
        assert_eq!(w.lost(2, true, Some(false), 300), None);
        assert_eq!(w.up_since(2), Some(300));
        assert_eq!(w.lost(2, true, Some(false), 300 + LOST_RELEASE_MS - 1), None);
        assert_eq!(w.lost(2, true, Some(false), 300 + LOST_RELEASE_MS), Some(LOST_RELEASE_MS));
        assert_eq!((w.late, w.lost), (1, 1));
        assert_eq!(w.up_since(2), None);
        // a press in between (OS down again) restarts the gap
        assert_eq!(w.lost(1, true, Some(false), 1000), None);
        assert_eq!(w.lost(1, true, Some(true), 1100), None);
        assert_eq!(w.lost(1, true, Some(false), 1200), None);
        assert_eq!(w.lost(1, true, Some(false), 1200 + LOST_RELEASE_MS - 1), None);
        assert_eq!(w.late, 1, "an OS press is no release event");
    }

    #[test]
    fn move_keys_step_from_the_player_once_bound() {
        let mut keys = GameKeys::defaults();
        let file = d2r_ui::bindings::game_keys::KeyFile {
            header: 0x25,
            records: vec![d2r_ui::bindings::game_keys::Record { command: MOVE_UP, code: 0x26, slot: 1 }],
        };
        keys.apply_key_file(&file);
        let mut m = MoveInput::new(false);
        m.key(0x26, true, &keys);
        let f = MoveFrame { focus: Some([5000., 5000.]), ..Default::default() };
        let Some(Action::Move { target, run: false }) = m.frame(0, f, &keys) else { panic!() };
        // up the screen is -x -y
        assert_eq!(target, Position { x: 4993, y: 4993 });
        assert_eq!(m.escape(false), None);
        assert_eq!(m.escape(true), Some(Action::Resurrect));
    }

    /// Drawn focus `(x, y)` is the center of act
    /// sub-tile `(x, y)`, so rounding keeps midpoints of `(21, 31) -> (22, 30)` on open cells `(21, 31)` / `(22, 30)`
    /// instead of flooring every fractional step onto the blocked door jamb `(21, 30)`.
    #[test]
    fn route_origin_rounds_doorway_diagonals_instead_of_flooring_onto_jamb() {
        for (fx, fz, rounded) in [
            (21.1, 30.9, Position { x: 21, y: 31 }),
            (21.4, 30.6, Position { x: 21, y: 31 }),
            (21.6, 30.4, Position { x: 22, y: 30 }),
            (21.9, 30.1, Position { x: 22, y: 30 }),
        ] {
            assert_eq!(route_origin_with([fx, fz], true), Some(rounded));
            assert_eq!(route_origin_with([fx, fz], false), Some(Position { x: 21, y: 30 }));
        }
    }

    /// When Play redirects or clamps a held move (for example through a doorway choke or room-reach clamp),
    /// `finish_ground_write` updates endpoint deduplication to the actual written target so held movement
    /// continues seamlessly on the next cadence tick instead of stalling on `unchanged-endpoint`.
    #[test]
    fn redirected_or_clamped_ground_write_chains_seamlessly_during_hold() {
        let keys = GameKeys::defaults();
        let owner = GroundPress { edge: 3, player: 1, placement_epoch: 2, assignment: 4 };
        let live = |pressed| GroundButtonFrame { live: Some(owner), pressed_edge: pressed };
        let start = Position { x: 5022, y: 5032 };
        let doorway_exit = Position { x: 5022, y: 5029 };
        let goal = Position { x: 5020, y: 5024 };
        let plan = |p: Position| Some(GroundEndpoint { end: p, reached: Some(true), detour: false });
        let mut m = MoveInput::new(true);

        let press = MoveFrame {
            free_press: true,
            left_down: true,
            over_world: true,
            cursor_ground: Some([5020., 5024.]),
            focus: Some([5022., 5032.]),
            ..Default::default()
        };
        let (action, offer) = m
            .frame_with_ground_route(0, press, &keys, Some(start), live(Some(3)), plan)
            .expect("initial press");
        assert_eq!(action, Action::Move { target: goal, run: true });
        let offer = offer.expect("ground offer");

        // Play redirected the doorway-clipping ray onto the pass-through cell `(5022, 5029)`.
        m.finish_ground_write(offer, GroundWriteResult::Written { end: doorway_exit, run: true });

        // After RESEND_MS while still running through the doorway, the same cursor target must
        // commit cleanly instead of being deduplicated against the un-redirected `offer.end`.
        let held = MoveFrame {
            free_press: false,
            moving: true,
            focus: Some([5022., 5030.]),
            ..press
        };
        let (next_action, _) = m
            .frame_with_ground_route(RESEND_MS, held, &keys, Some(Position { x: 5022, y: 5030 }), live(None), plan)
            .expect("held move continues to full cursor target past doorway");
        assert_eq!(next_action, Action::Move { target: goal, run: true });
        assert_eq!(m.frame_reason, "move-selected");
    }

    /// Stamina exhaustion during a held run switches to walk at the next cadence tick and recovery
    /// switches back to run without freezing held movement.
    #[test]
    fn held_move_transitions_cleanly_across_stamina_exhaustion_and_recovery() {
        let keys = GameKeys::defaults();
        let mut m = MoveInput::new(true);
        let goal = Position { x: 5020, y: 5000 };
        let press = MoveFrame {
            free_press: true,
            left_down: true,
            over_world: true,
            cursor_ground: Some([5020., 5000.]),
            focus: Some([5000., 5000.]),
            ..Default::default()
        };
        assert_eq!(m.frame(0, press, &keys), Some(Action::Move { target: goal, run: true }));

        let exhausted = MoveFrame {
            free_press: false,
            moving: true,
            no_stamina: true,
            focus: Some([5004., 5000.]),
            ..press
        };
        assert_eq!(m.frame(RESEND_MS, exhausted, &keys), Some(Action::Move { target: goal, run: false }));

        let recovered = MoveFrame {
            no_stamina: false,
            focus: Some([5007., 5000.]),
            ..exhausted
        };
        assert_eq!(m.frame(2 * RESEND_MS, recovered, &keys), Some(Action::Move { target: goal, run: true }));
    }

    #[test]
    fn explicit_unbind_of_run_force_and_stand_still_stays_unbound() {
        let mut keys = GameKeys::defaults();
        for id in [RUN, RUN_LOCK, FORCE_MOVE, STAND_STILL] {
            keys.set_by_id(id, [None, None]);
        }
        let mut m = MoveInput::new(false);
        let ctrl = MoveFrame { ctrl: true, ..free([5010., 5000.]) };
        assert!(!m.running(&keys, &ctrl), "Ctrl held does not run once Run is unbound");
        assert!(!m.press_runs(&keys, true, false, false));
        m.key(0x11, true, &keys);
        assert_eq!(m.run_key_edge(&keys, &ctrl), None);
        m.key(0x52, true, &keys);
        assert!(!m.running(&keys, &free([5010., 5000.])), "R no longer toggles Run Lock");
        m.key(0x45, true, &keys);
        assert!(!m.force_moving(&keys, false, false), "E no longer force moves");
        let shift = MoveFrame { shift: true, ..free([5010., 5000.]) };
        assert!(!m.holding(&keys, STAND_STILL, &shift), "Shift no longer stands still");
    }

    #[test]
    fn focus_loss_clears_held_keys_side_mouse_timers_and_emits_run_key_up() {
        let mut keys = GameKeys::defaults();
        keys.set_by_id(FORCE_MOVE, [Some(Input::Key(0x45)), Some(Input::Mouse(4))]);
        keys.set_by_id(RUN_LOCK, [Some(Input::Key(0x52)), Some(Input::Mouse(5))]);
        let mut m = MoveInput::new(false);

        // Hold Ctrl (Run), Force Move (E + Mouse 4), and start a held mouse walk + stand-release walk.
        m.key(0x11, true, &keys);
        m.key(0x45, true, &keys);
        m.mouse_event(4, true, &keys, true, false);
        assert_eq!(m.run_key_edge(&keys, &free([5010., 5000.])), Some(Action::RunKey { down: true, always_run: false }));
        assert!(m.frame(0, free([5010., 5000.]), &keys).is_some());
        m.walk_after_stand_release();
        // Start a pending OS-up watch timer before focus loss.
        assert_eq!(m.release_watch.lost(1, true, Some(false), 10), None);
        assert_eq!(m.release_watch.up_since(1), Some(10));
        assert!(m.wants_frames());

        // Focus loss clears all held keys, mouse holds, mouse walk, stand_release_walk, and pending watch timers.
        m.clear();
        assert!(!m.mouse_walk_active());
        assert!(!m.force_moving(&keys, false, false));
        assert!(!m.wants_frames());
        assert_eq!(m.release_watch.up_since(1), None);
        // Preserving `run_held` lets the next frame emit RunKey { down: false } cleanly to the server.
        let idle = MoveFrame { free_press: false, left_down: false, ..free([5012., 5000.]) };
        assert_eq!(m.run_key_edge(&keys, &idle), Some(Action::RunKey { down: false, always_run: false }));
        assert_eq!(m.frame(200, idle, &keys), None);
    }

    #[test]
    fn force_move_through_monsters_stand_still_priority_and_rapid_run_toggles() {
        let mut keys = GameKeys::defaults();
        keys.set_by_id(FORCE_MOVE, [Some(Input::Key(0x45)), Some(Input::Mouse(4))]);
        keys.set_by_id(RUN_LOCK, [Some(Input::Key(0x52)), Some(Input::Mouse(5))]);
        let mut m = MoveInput::new(false);

        // Holding Force Move over a dense monster (`over_unit = true`) moves directly to cursor without pausing.
        m.mouse_event(4, true, &keys, false, false);
        assert!(m.force_moving(&keys, false, false));
        let over_monster = MoveFrame {
            free_press: false,
            left_down: false,
            over_unit: true,
            ..free([5012., 5000.])
        };
        assert_eq!(
            m.frame(0, over_monster, &keys),
            Some(Action::Move { target: Position { x: 5012, y: 5000 }, run: false })
        );

        // Holding Stand Still (Shift) overrides Force Move cleanly.
        assert_eq!(m.frame(100, MoveFrame { shift: true, ..over_monster }, &keys), None);

        // Rapid Run/Walk toggles via both keyboard R and Mouse 5 while Force Move is held flip immediately.
        m.key(0x52, true, &keys);
        m.key(0x52, true, &keys); // repeat ignored
        assert!(m.run_lock);
        m.key(0x52, false, &keys);
        assert_eq!(
            m.frame(400, MoveFrame { cursor_ground: Some([5015., 5000.]), ..over_monster }, &keys),
            Some(Action::Move { target: Position { x: 5015, y: 5000 }, run: true })
        );
        m.mouse_event(5, true, &keys, false, false);
        assert!(!m.run_lock);
        m.mouse_event(5, false, &keys, false, false);
        assert_eq!(
            m.frame(800, MoveFrame { cursor_ground: Some([5018., 5000.]), ..over_monster }, &keys),
            Some(Action::Move { target: Position { x: 5018, y: 5000 }, run: false })
        );

        // Lost Mouse 4 release is recovered via release_watch after LOST_RELEASE_MS.
        assert_eq!(m.release_watch.lost(0x104, true, Some(false), 1000), None);
        assert_eq!(m.release_watch.lost(0x104, true, Some(false), 1000 + LOST_RELEASE_MS), Some(LOST_RELEASE_MS));
    }

    #[test]
    fn modifier_chords_and_wheel_bindings_keep_modifier_identity() {
        let mut keys = GameKeys::defaults();
        keys.set_by_id(FORCE_MOVE, [Some(Input::ShiftKey(0x51)), Some(Input::CtrlKey(0x57))]);
        keys.set_by_id(RUN_LOCK, [Some(Input::CtrlKey(0x52)), Some(Input::WheelUp)]);
        let mut m = MoveInput::new(false);

        // Plain Q must NOT trigger Shift+Q Force Move; Shift+Q must.
        m.key_event(0x51, true, false, &keys, false, false);
        assert!(!m.force_moving(&keys, false, false), "plain Q does not match Shift+Q Force Move");
        assert!(m.force_moving(&keys, false, true), "Shift+Q triggers Force Move");
        assert!(!m.force_moving(&keys, true, true), "Ctrl+Shift+Q does not match Shift+Q Force Move");
        m.key_event(0x51, false, false, &keys, false, false);

        // Plain W must NOT trigger Ctrl+W Force Move; Ctrl+W must.
        m.key_event(0x57, true, false, &keys, false, false);
        assert!(!m.force_moving(&keys, false, false), "plain W does not match Ctrl+W Force Move");
        assert!(m.force_moving(&keys, true, false), "Ctrl+W triggers Force Move");
        m.key_event(0x57, false, false, &keys, false, false);

        // Plain R must NOT toggle Ctrl+R Run Lock; Ctrl+R and WheelUp both must.
        m.key_event(0x52, true, false, &keys, false, false);
        assert!(!m.run_lock, "plain R does not match Ctrl+R Run Lock");
        m.key_event(0x52, false, false, &keys, false, false);
        m.key_event(0x52, true, false, &keys, true, false);
        assert!(m.run_lock, "Ctrl+R toggles Run Lock");
        m.key_event(0x52, false, false, &keys, true, false);
        m.wheel_event(Input::WheelDown, &keys);
        assert!(m.run_lock, "unbound wheel direction does not toggle Run Lock");
        m.wheel_event(Input::WheelUp, &keys);
        assert!(!m.run_lock, "wheel-bound Run Lock toggles always_run");
    }
}
