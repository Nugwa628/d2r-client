//! An unattended mouse hand for the connected movement test.
//!
//! The earlier circle run (`crate::move_circle`) sends `Action::Move` from the play thread. It never passes the
//! window's own input path (`move_input`, the click planner, the ground route hand-over), which is where a user's
//! held left button is stopped. This hand feeds the window the same two events a mouse does, a cursor position and
//! a left button state, once per frame before the frame reads its input. Everything behind them is the shipped path.
//!
//! **Armed only by the test launcher** (`--test-drivers`) and `D2R_HAND=<script>`. While a script runs the
//! window counts as focused and the OS button probe answers with the hand's button, so an unattended run does not
//! need the foreground and a real mouse cannot end the hold.
//!
//! **Script:** segments separated by `,`, fields by `:`. Angles are screen degrees (0 right, 90 down), radii are
//! fractions of the window height from the window centre, with the vertical axis halved so that a screen circle is a
//! ground circle.
//! - `up:SECS` button up.
//! - `hold:SECS:ANGLE[:R]` button held at one screen point.
//! - `force:SECS:ANGLE[:R]`, `forcewall:SECS[:R]`, `forcenpc:SECS:CLASS` steer like `hold`, `wall`, `tonpc`
//!   with the configured plain Force Move key and both buttons up. Separate holds with `up` for a new press.
//!   CSV `down` still means left button. Use `D2R_MOVE_TRACE=1` for accepted key edges and movement decisions.
//! - `circle:SECS:PERIOD[:R]` button held, the cursor circles once per `PERIOD` seconds (negative: the other way).
//! - `click:SECS:ANGLE[:R]` one 80 ms click, then up.
//! - `swing:SECS:PERIOD:ANGLE[:R]` button held, the cursor alternates between `ANGLE` and its opposite every half
//!   `PERIOD` (back and forth).
//! - `level:SECS:LEVEL[:R]` button held, the cursor steers along the host's walk route (asked again every
//!   [`ROUTE_MS`]) to the nearest room of level `LEVEL`; the segment ends [`INSIDE_MS`] after the hero stands in one.
//! - `deep:SECS:LEVEL[:R]` the same toward the centre of that level's rooms, for the whole time.
//! - `goto:SECS:X:Y[:R]` the same to an act sub-tile; ends within [`NEAR`] sub-tiles of it.
//! - `wall:SECS[:R]` button held toward the nearest blocked sub-tile of the walk grid within [`WALL_REACH`]
//!   sub-tiles, chosen when the segment starts (the hero walks into a wall, an object or water); without one it is
//!   an `up`.
//! - `pond:SECS[:R]` the same toward the nearest blocked sub-tile whose footprint has a walk block and no sight
//!   block (collision bit 0x1 without 0x2: water, a low fence or a ledge; a wall has both).
//! - `hunt:SECS:LEVEL[:R]` like `deep`, over as soon as a monster with a tested hit point is in view (between
//!   [`HUNT_NEAR`] and [`HUNT_FAR`] of the window height from the centre): the walk to a monster for `lmob`.
//! - `rclick:SECS:ANGLE[:R]` one 80 ms right click, then up (the right skill).
//! - `rwall:SECS` / `rmob:SECS[:MIN]` one 80 ms right click behind the nearest wall face / on a drawn monster.
//! - `lmob:SECS[:MIN]` one 80 ms left click on a drawn monster or NPC (the skill at the unit, or the walk to it),
//!   then up. `lmobh:SECS[:MIN]` the same with the button held to the segment's end.
//!   `rmobw:SECS[:MIN]` is `rmob` without the wait for a resting hero: the press of a hero still walking (after a
//!   `hold` with a wide radius, whose last walk goes on after the release).
//!   The monster is the one nearest to the screen centre whose aim is at least `MIN` of the window height away
//!   (default 0.04: not the hero). The window tests a point of each monster's rectangle with its own posed hit
//!   test ([`hit_point`]); the hand takes a monster with such a point (after [`CHOOSE_S`] without one: a rectangle
//!   centre), follows that monster with the cursor every frame and clicks after resting [`AIM_REST`] on it (the
//!   window picks a unit by the hits of the frame before).
//! - `mobs:SECS[:R]` button held, the cursor `R` from the centre toward the nearest drawn monster, aimed again every
//!   [`ROUTE_MS`]: the hero walks into the pack, through it and turns back to it (the crowd walk). Without a drawn
//!   monster the last direction stays.
//! - `wp:SECS:LEVEL` waypoint travel: the cursor steers to the nearest waypoint object, clicks it (the window's own
//!   press) until the server's menu is open, then sends the window's travel action to `LEVEL`. The segment ends
//!   [`INSIDE_MS`] after the hero arrived (a jump of more than [`TRAVEL_JUMP`] sub-tiles).
//! - `obj:SECS` one click on the nearest object of any kind the world offers to a press (a gate, a door): the
//!   cursor steers to it as for `wp`, clicks it once from within reach and the segment ends [`OBJ_AFTER_MS`] later.
//!   `obj:SECS:REACH` clicks from within `REACH` sub-tiles (above 1): a click on an object from afar, a walk to it.
//!   A drawn box under the HUD (lower than [`HUD_TOP`] of the window) is not clicked; the hand walks closer first.
//!   `lnpc:SECS` is `lmob` on the drawn NPC nearest the centre that no earlier `lnpc` clicked.
//!   `lnpcc:SECS:CLASS` is `lnpc` on the drawn town NPC of monstats class `CLASS` only.
//!   `objn:SECS[:REACH]` clicks the nearest object with a drawn, offered box that no earlier `objn`
//!   clicked: a run of `objn` segments presses a stash, a chest, a barrel and a shrine in turn.
//! - `wpn:SECS[:REACH]` the waypoint press of `wp` from within `REACH` sub-tiles, without a travel: the segment ends
//!   [`OBJ_AFTER_MS`] after the server's menu opened (the menu stays open).
//! - `rec:SECS` starts or stops the window's own recorder (`ui::recorder`, the record
//!   key's toggle), button up.
//! - `togold:SECS` button held along the walk route onto the nearest gold on the ground (the
//!   walk over it, the auto gold pickup); ends on its sub-tile.
//! - `skill:SECS:ID` selects skill `ID` on the right button when the segment starts (the window's own select
//!   action), button up.
//! - `tap:SECS:X:Y` one 80 ms left click on act sub-tile `X`,`Y`, [`TAP_AT`] seconds into the segment:
//!   the cursor sits on the sub-tile's ground point around the drawn hero at the screen's centre, at the hand's
//!   MEASURED ground scale ([`ground_pixel`]). The window's own ground query and click planner take it from there
//!   (a field click replay; the engine pick can differ by a sub-tile where the ground rises: the log has both).
//!
//! - vendor-drop-sell: `uclickbag:SECS:IDX`, `uclickeq:SECS:BODY_LOC`, `uclickvend:SECS` one 80 ms left click,
//!   [`TAP_AT`] seconds into the segment, on the published UI target `bag:IDX`, `eq:BODY_LOC` or `vendor:panel` (the
//!   window's own pointer path: a bag or worn pick, or the drop on the open shop). An unpublished target (like a
//!   `tap` without a drawn hero) presses nothing: the fallback cursor would walk the hero. `beltpick:SECS:SLOT` asks for the
//!   window's belt click action on belt slot `SLOT` (`Action::BeltCell`, the item to the cursor).
//!   `waitvend:SECS` / `waitnovend:SECS` button up until the open shop's `vendor:panel` target is published / gone
//!   (at most `SECS`): the hand waits for a store that the move script opens or closes.
//! - `uctrl:SECS:ROUTE:ID` makes one Ctrl + left click on an exact server item ID after 0.3 s.
//!   Routes `stash`, `cube`, `sell` and `ground` click the bag. `fromstash` and `fromcube` click the
//!   open container. The route checks which panels are open. Only the window decides the action.
//!   Example with the stash already open: `uctrl:1:stash:19,uctrl:1:fromstash:19`.
//!
//! A steering cursor sits `R` from the centre in the route's screen direction, as a player holds the mouse ahead of
//! the hero; the window's own click planner and held re-send do the rest.
//!
//! `D2R_HAND_LOG=<file>` writes one CSV row per frame: script ms, segment, button, cursor pixel, the drawn hero
//! and the server's player sub-tile.

use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::Mutex;
use std::time::Instant;

static ARMED: AtomicBool = AtomicBool::new(false);
/// 0 no script running, 1 running with the button up, 2 running with the button down.
static STATE: AtomicU8 = AtomicU8::new(0);
/// The hand's right button while a script runs.
static RIGHT: AtomicBool = AtomicBool::new(false);
static HAND: Mutex<Option<Hand>> = Mutex::new(None);
/// Optional dump filename prefix (e.g. `"g1-"` / `"g2-"`) for embedded multi-game realm loops.
static DUMP_PREFIX: Mutex<String> = Mutex::new(String::new());

/// The test launcher allows the hand (`main.rs`).
pub fn arm() {
    ARMED.store(true, Ordering::Relaxed);
}

/// Reset the unattended hand for a fresh embedded game session (`realm_ui::realm_loop`).
#[cfg(d2r_world_host)]
pub fn reset_script(script: &str, prefix: &str) {
    if !ARMED.load(Ordering::Relaxed) {
        return;
    }
    if let Ok(mut p) = DUMP_PREFIX.lock() {
        *p = prefix.to_string();
    }
    let segments = match parse(script) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("hand: realm script ignored: {e}");
            Vec::new()
        }
    };
    let dump = dump_dir().map(|_| {
        let segs = std::env::var("D2R_HAND_DUMP_SEGS").map(|v| v.split('+').filter_map(|s| s.trim().parse().ok()).collect()).unwrap_or_default();
        let every = std::env::var("D2R_HAND_DUMP_MS").ok().and_then(|v| v.trim().parse().ok()).filter(|&ms| ms > 0).unwrap_or(1000);
        (segs, every, 0)
    });
    if let Ok(mut guard) = HAND.lock() {
        *guard = Some(Hand { done: segments.is_empty(), segments, start: None, current: usize::MAX, began: 0, steer: None, inside: None, last_level: None, npc_search: None, still: None, aim: None, seen: false, rest: None, mob_centre: None, mob_hit: false, click: None, mob: None, wp_near: None, wp_search: None, clicked: Vec::new(), npcs: Vec::new(), wp_target: None, travel: None, log: None, dump });
    }
    STATE.store(0, Ordering::Relaxed);
    RIGHT.store(false, Ordering::Relaxed);
}

pub fn dump_prefix() -> String {
    DUMP_PREFIX.lock().ok().map(|s| s.clone()).unwrap_or_default()
}

/// A script is running: the window owns the input.
pub fn active() -> bool {
    STATE.load(Ordering::Relaxed) != 0
}

/// The hand's button for the OS probe while a script runs.
pub fn os_left() -> Option<bool> {
    match STATE.load(Ordering::Relaxed) {
        0 => None,
        s => Some(s == 2),
    }
}

/// Keep only our own VK down across the lost-release probe. All other keys use the real probe.
pub(super) fn os_force(held: Option<u16>, vk: u16) -> Option<bool> {
    (held == Some(vk)).then_some(true)
}

fn force_vk(keys: &super::GameKeys) -> Option<u16> {
    use d2r_ui::bindings::Input;
    // Same command 59 slots and empty-pair fallback as movement. A mouse or modifier chord
    // cannot be represented by a single ordinary keyboard edge.
    super::press_trace::force_slots(keys).into_iter().flatten().find_map(|input| match input {
        Input::Key(vk @ 0x08..=0xfe) if !matches!(vk, 0x10..=0x12 | 0x5b | 0x5c | 0xa0..=0xa5) => Some(vk),
        _ => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ForceKey { Up, Press, Held }

#[cfg(feature = "world")]
pub(super) fn press_force(ui: &mut super::UiState) {
    if ui.hand_force.is_some() {
        return;
    }
    let Some(vk) = force_vk(&ui.keys) else {
        eprintln!("hand: Force Move needs a plain keyboard binding, slots={:?}", super::press_trace::force_slots(&ui.keys));
        return;
    };
    let text_focused = super::chat_key_repeat_on() && super::text_input_owns_keys(ui);
    if !crate::casts::force_move_on() || ui.gameplay_key_blocked(true, text_focused)
        || ui.chat_box.is_open() || ui.moves.force_moving(&ui.keys, ui.ctrl, ui.shift)
    {
        eprintln!("hand: Force Move blocked or already held key={vk:#04x}");
        return;
    }
    ui.movement_key(vk, super::ElementState::Pressed, false, true);
    ui.hand_force = Some(vk);
    eprintln!("hand: Force Move pressed key={vk:#04x}");
}

#[cfg(feature = "world")]
pub(super) fn release_force(ui: &mut super::UiState) {
    if let Some(vk) = ui.hand_force.take() {
        ui.movement_key(vk, super::ElementState::Released, false, true);
        eprintln!("hand: Force Move released key={vk:#04x}");
    }
}

/// The hand's right button for the OS probe while a script runs.
pub fn os_right() -> Option<bool> {
    #[cfg(all(test, feature = "world"))]
    if let Some(down) = TEST_RIGHT.get() {
        return Some(down);
    }
    active().then(|| RIGHT.load(Ordering::Relaxed))
}

// The synchronous pointer tests drive Winit directly. Only replace the independent
// OS probe on this thread, without starting a script or changing the global hand.
#[cfg(all(test, feature = "world"))]
thread_local! {
    static TEST_RIGHT: std::cell::Cell<Option<bool>> = const { std::cell::Cell::new(None) };
}

#[cfg(all(test, feature = "world"))]
pub(super) fn with_right_button<T>(down: bool, run: impl FnOnce() -> T) -> T {
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            TEST_RIGHT.set(self.0);
        }
    }
    let _restore = Restore(TEST_RIGHT.replace(Some(down)));
    run()
}

/// A Shift key the hand holds (the Shift-compare tooltip proof). The window's OS modifier
/// repair clears a synthetic `ui.shift` on the next frame because no physical key is down; while the hand holds
/// Shift it answers that probe. Released: None, so the OS state decides as before.
static SHIFT: AtomicBool = AtomicBool::new(false);

pub fn set_shift(down: bool) {
    SHIFT.store(down, Ordering::Relaxed);
}

/// The hand's Shift for the OS modifier probe: Some(true) only while a script runs and holds it.
pub fn os_shift() -> Option<bool> {
    (active() && SHIFT.load(Ordering::Relaxed)).then_some(true)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Up,
    Hold { angle: f32 },
    /// LMB held at `angle` with Shift (Stand Still) held for the first `shift`
    /// seconds, then released while LMB stays down (`shold:secs:angle:radius:shift_secs`).
    ShiftHold { angle: f32, shift: f32 },
    Circle { period: f32 },
    Click { angle: f32 },
    Swing { period: f32, angle: f32 },
    Level { level: u16, deep: bool },
    /// `deep` that ends when a monster the window's hit test takes is in view.
    Hunt { level: u16 },
    Goto { x: u16, y: u16 },
    /// One left click on an act sub-tile (`tap`).
    Tap { x: u16, y: u16 },
    Wall,
    Pond,
    RightClick { angle: f32 },
    /// Right button held continuously at one screen point (`rhold:SECS:ANGLE[:R]`).
    RightHold { angle: f32 },
    /// A right click on a blocked sub-tile behind the nearest wall face.
    RightWall,
    /// A right click on a drawn monster at least `min` of the window height from the centre.
    RightMob { min: f32, walking: bool },
    /// A left click (`held`: the button stays down) on a drawn monster or NPC at least `min` from the centre.
    /// `class`: only the town NPC of this monstats class (`lnpcc`); 0 any unit.
    LeftMob { held: bool, min: f32, class: u16 },
    Skill { id: u16 },
    /// The button held toward the nearest drawn monster.
    Mobs,
    /// Waypoint travel to a level.
    Waypoint { level: u16 },
    /// Hover / left-click the nearest drawn other player or corpse (`hoverp` / `clickp`),
    /// or steer along `world.route` to `world.own_corpse` (`tocorpse`).
    Player { click: bool },
    ToCorpse,
    /// The button held along `world.route` onto the nearest gold on the ground (`togold`): the
    /// walk over it (the auto gold pickup), not a click on it.
    ToGold,
    /// Press Esc (resurrect when dead), Tab (automap toggle), I (inventory),
    /// P (party screen), Q (quest log), C (character sheet), O (hireling/merc), ~ (belt expand), Cube open,
    /// Vendor interact/trade, Close panels, or invite first available peer.
    Esc,
    Tab,
    Inv,
    Party,
    Invite,
    Quest,
    CharSheet,
    Merc,
    Belt,
    Cube,
    Vendor,
    ToMerchant,
    Stash,
    Trade,
    ClosePanels,
    /// Skill Tree (tab 0/1/2), Advanced Stats drawer, Chat open+type / send,
    /// and exact UI hover targets (`hoverskill:SECS:ID`, `hovereq:SECS:BODY_LOC`, `hoverbag:SECS:IDX`,
    /// `hoverstore:SECS:IDX`, `hover:SECS:FX:FY`, `sweep:SECS[:PX[:PY]]`).
    Tree { tab: u8 },
    Adv,
    ChatOpen,
    ChatSend,
    HoverSkill { id: u16 },
    HoverEq { body_loc: u8 },
    /// Smooth button-up Lissajous cursor sweep over the open scene (`sweep:SECS[:PX[:PY]]`).
    Sweep { px: f32, py: f32 },
    HoverBag { idx: u8 },
    HoverStore { idx: u8 },
    HoverStoreUnmet,
    HoverPos { fx: f32, fy: f32 },
    /// A left click on a published UI target (module note).
    UiClick { target: UiClickTarget },
    CtrlClick(CtrlClick),
    /// Button up until `target` is published (`present`) or gone (module note).
    WaitUi { target: UiClickTarget, present: bool },
    BindHotkey { slot: u8, skill: u16 },
    /// Pause Menu & Options screen tabs (`pause:SECS`, `options:SECS:TAB`,
    /// `optscroll:SECS:TICKS`, `optapply:SECS`, `optclose:SECS`).
    PauseMenu,
    OptionsTab { tab: u8 },
    OptScroll { ticks: i32 },
    OptApply,
    OptClose,
    /// Open Bestiary from Pause Menu (`bestiary:SECS[:PRESET]`) and Save & Exit (`saveexit:SECS`).
    Bestiary { preset: u8 },
    SaveExit,
    /// `rec:SECS` starts or stops the window's own recorder (the record key's toggle).
    Record,
    /// Approach a town NPC by class for scripted interaction tests.
    ToNpc { class: u16 },
    ToStash,
    ToPeer,
    HoverMerc { body_loc: u8 },
    HoverSock,
    HoverTrade { ours: bool, idx: u8 },
    /// Hover a published named UI target (`r52hover:SECS:ID`).
    HoverUiTarget { slot: u8 },
    /// hover the nearest drawn world unit without a click: 0 portal / waypoint, 1 town NPC, 2 monster.
    HoverWorld { what: u8 },
    RunAudit { act: AuditAction },
}

/// The UI target of a `uclick*` segment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiClickTarget {
    Bag(u8),
    Eq(u8),
    VendorPanel,
}

impl UiClickTarget {
    fn key(self) -> String {
        match self {
            Self::Bag(idx) => format!("bag:{idx}"),
            Self::Eq(body_loc) => format!("eq:{body_loc}"),
            Self::VendorPanel => "vendor:panel".into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CtrlRoute {
    Stash,
    FromStash,
    Cube,
    FromCube,
    Sell,
    Ground,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CtrlClick {
    pub route: CtrlRoute,
    pub id: u32,
}

impl CtrlClick {
    fn due(t: f32, fresh: bool, at: &mut Option<f32>) -> bool {
        if fresh { *at = None; }
        if t < TAP_AT || at.is_some() { return false; }
        *at = Some(t);
        true
    }

    fn parse(fields: &[&str], secs: f32) -> Result<Self, String> {
        let ["uctrl", _, route, id] = fields else { return Err("expected uctrl:SECS:ROUTE:ID".into()) };
        if !secs.is_finite() || secs <= TAP_AT {
            return Err(format!("uctrl needs more than {TAP_AT} seconds"));
        }
        let route = match *route {
            "stash" => CtrlRoute::Stash,
            "fromstash" => CtrlRoute::FromStash,
            "cube" => CtrlRoute::Cube,
            "fromcube" => CtrlRoute::FromCube,
            "sell" => CtrlRoute::Sell,
            "ground" => CtrlRoute::Ground,
            _ => return Err(format!("unknown uctrl route {route}")),
        };
        Ok(Self { route, id: id.parse().map_err(|_| format!("invalid uctrl item ID {id}"))? })
    }

    /// Resolve the exact item against the current snapshot and installed panel transform.
    /// A missing target must never send a click at the hand's default world position.
    pub(super) fn target(self, ui: &super::UiState, frame: [u32; 2], window: [u32; 2]) -> Result<CtrlTarget, &'static str> {
        use crate::presentation::{Location, VendorMode};
        use d2r_ui::horadric_cube_panel::CubeLayout;
        use CtrlRoute::*;

        let s = &ui.snapshot;
        if !ui.panel.is_open() || frame.contains(&0) || window.contains(&0) {
            return Err("inventory or window unavailable");
        }
        if ui.shift || ui.waypoint_modal() || ui.trade.ui_flag || ui.vendor.repair_active()
            || s.item_targeting.is_some() || s.cursor_item.is_some() || ui.panel.has_selection()
            || ui.stash.has_selection() || ui.cube.carrying(s.cube.as_deref())
        {
            return Err("modifier, modal, trade, targeting or carry active");
        }
        let panels = [matches!(self.route, Stash | FromStash), matches!(self.route, Cube | FromCube), self.route == Sell];
        if panels != [ui.stash.is_open(), ui.cube.is_open(), ui.vendor.is_open()]
            || panels != [s.stash.is_some(), s.cube.is_some(), s.vendor.is_some()]
        {
            return Err("open panels do not match route");
        }
        if s.stash.as_ref().is_some_and(|v| v.incomplete_footprints) || s.cube.as_ref().is_some_and(|v| !v.requests) {
            return Err("container unavailable");
        }
        if self.route != Sell && !super::ctrl_quick_move_on() {
            return Err("Ctrl quick moves disabled");
        }
        let mut sale = None;
        let opened = if let Some(v) = &s.vendor {
            if v.mode == VendorMode::Gamble { return Err("gamble store"); }
            let offer = v.trade_offer.as_ref().ok_or("no vendor offer")?;
            let &(_, spawn) = offer.items.iter().find(|(id, _)| *id == self.id).ok_or("item not offered for sale")?;
            sale = Some((offer.actor, spawn));
            Some(v.opened)
        } else {
            s.stash.as_ref().map(|v| v.opened).or_else(|| s.cube.as_ref().map(|v| v.opened))
        };
        let extent = frame.map(|d| d as f32);
        let inv = s.inventory.as_ref().ok_or("no confirmed inventory")?;
        let cube_layout;
        let (items, size, grid, transform) = match self.route {
            FromStash => {
                let v = s.stash.as_ref().ok_or("no stash")?;
                let l = ui.stash_layout.as_ref().ok_or("no stash layout")?;
                (&v.items, v.size, &l.grid, l.transform(extent))
            }
            FromCube => {
                let v = s.cube.as_ref().ok_or("no Cube")?;
                // CubePresenter keeps its layout private. Read the same installed layout only for this probe.
                cube_layout = CubeLayout::load(&ui.overlay.assets).map_err(|_| "no Cube layout")?;
                (&v.items, v.size, &cube_layout.grid, cube_layout.transform(extent))
            }
            _ => {
                let l = ui.layout.as_ref().ok_or("no inventory layout")?;
                (&inv.items, inv.size, &l.grid, l.transform(extent))
            }
        };
        let item = items.iter().find(|i| i.id == self.id).ok_or("item absent from source")?;
        let Location::Bag { column, row } = item.location else { return Err("item is equipped") };
        let birth = match (self.route, s.bag_move_births.as_deref()) {
            (FromStash | FromCube, _) | (_, None) => None,
            (_, Some(births)) => {
                let birth = births.iter().find(|b| b.id == self.id && b.cell == [column, row]).ok_or("no current bag item")?;
                if sale.is_some_and(|(_, spawn)| spawn != birth.spawn) { return Err("stale sale offer"); }
                Some(*birth)
            }
        };
        if item.size.contains(&0) || [column, row].iter().enumerate().any(|(i, at)| {
            at.checked_add(item.size[i]).is_none_or(|end| end > size[i].min(grid.cells[i]))
        }) {
            return Err("invalid item footprint");
        }
        let at = transform.rect(grid.footprint(column, row, item.size)).center();
        if !(0.0..extent[0]).contains(&at[0]) || !(0.0..extent[1]).contains(&at[1]) {
            return Err("item outside frame");
        }
        let cursor = crate::presentation::world_view::frame_cursor(at, frame, window);
        Ok(CtrlTarget { click: self, cursor, opened, sale, birth })
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CtrlTarget {
    pub click: CtrlClick,
    pub cursor: [f32; 2],
    opened: Option<u32>,
    sale: Option<(crate::monster_view::ActorKey, u32)>,
    birth: Option<crate::inventory_actions::BagBirth>,
}

pub(super) fn ctrl_released() {
    let _ = STATE.compare_exchange(2, 1, Ordering::Relaxed, Ordering::Relaxed);
}

/// Round 40/41 (`--test-drivers`-only) one-shot audit action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuditAction {
    /// The Alt+Enter toggle (borderless fullscreen <-> windowed).
    ToggleFullscreen,
    NpcInteract { class: u16 },
    NpcChoose { kind: u8 },
    VendorTab { tab: u8 },
    VendorBuy { kind: u8, shift: bool },
    VendorSell { kind: u8 },
    VendorRepair { all: bool },
    VendorRefresh,
    GoldDialog { mode: u8, amount: u32 },
    GoldConfirm,
    MoveToCube { kind: u8 },
    ClearCube,
    StashPark,
    Transmute,
    DropBag { kind: u8 },
    AltLabels { on: bool },
    PickupGround { gold: bool },
    BeltUse { col: u8, on_merc: bool },
    /// The belt click on slot `slot` (`Action::BeltCell`: the item to the cursor).
    BeltPick { slot: u8 },
    UseBag { kind: u8 },
    IdTarget { bag_idx: u8 },
    // Round 41 audit actions:
    SwapWep,
    /// A ground click (`Action::Move`, run) on the Bank's sub-tile + (dx, dy): the 47d gate
    /// stand spot behind the torch stand is (21, -9).
    MoveNearStash { dx: i16, dy: i16 },
    /// The game's Zoom command (a tap of the zoom key, `ui::live::zoom_command`).
    Zoom,
    VendorBuySocket,
    CtrlMove { mode: u8 },
    ShiftBelt,
    PickGem,
    InsertSock,
    MercSlot { body_loc: u8 },
    TradeInvite,
    TradeGold { amount: u32 },
    TradeBtn { kind: u8 },
    // Round 42 audit actions:
    BeltKey { col: u8, shift: bool },
    ChatLeakTest { mode: u8 },
    MsgLog,
    MapPan { dir: u8 },
    StatSpend { stat: u8, shift: bool },
    /// Answer the assign-all confirmation (1 = Enter / Yes, 0 = Esc / No).
    StatConfirm { yes: bool },
    SkillSpend { skill: u16 },
    LogHeroState,
    PickEq { body_loc: u8 },
    // Round 48 audit actions:
    QuickCast { on: bool },
    QuickCastKey { slot: u8 },
    BagOnto { kind: u8 },
    NpcService { kind: u8 },
    ShowClock { on: bool },
    RunToggle,
    // Round 49 audit actions:
    AutomapCfg { size: u8, opacity: i64, fade: u8, center: bool, auto_open: bool },
    ControlsRebind { action: u8 },
    MercRevive,
    BagToMerc { body_loc: u8 },
    // Round 50 audit actions:
    BestiaryAudit { step: u8 },
    HotkeyEmoteAudit { step: u8 },
    StashAudit { step: u8 },
    // Round 51 audit actions:
    CharacterBindingsAudit { step: u8 },
    ItemInteractionAudit { step: u8 },
    // Round 52 audit actions:
    QuestAndVendorAudit { step: u8 },
    // Round 54 audit actions:
    LargeFont { on: bool },
    // Round 61 audit actions:
    GlobeAndZoom { step: u8 },
    // Round 62 audit actions:
    BestiarySwapAndResize { step: u8 },
    // Round 63 audit actions:
    AutomapSkillsAndBelt { step: u8 },
    // Round 64 audit actions:
    QuestsWaypointsAndMercenary { step: u8 },
    // Round 65 audit actions:
    VendorStashAndOptions { step: u8 },
    // Round 66 audit actions:
    MovementStatsAndLoot { step: u8 },
    // Round 67 audit actions:
    CompareAndQuickCast { step: u8 },
}

/// What the hand asks of the window's world (act sub-tiles).
pub struct World<'a> {
    pub(super) ctrl_target: &'a dyn Fn(CtrlClick) -> Result<CtrlTarget, &'static str>,
    /// The host's walk route from the hero toward a point: the start, then its legs.
    pub route: &'a dyn Fn([u16; 2], [u16; 2]) -> Option<Vec<[u16; 2]>>,
    /// A player can stand on this sub-tile of the walk grid; None outside it or before it is loaded.
    pub walkable: &'a dyn Fn([i32; 2]) -> Option<bool>,
    /// The collision bits of this sub-tile of the walk grid; None outside it.
    pub bits: &'a dyn Fn([i32; 2]) -> Option<u16>,
    /// (the walk-out target of a level, the hero stands in one of its rooms). Outside the level the target is its
    /// nearest room, inside it the centre of its rooms (`cast_script::plan_walk_facts`).
    pub level: &'a dyn Fn(u16, [u16; 2]) -> Option<([u16; 2], bool)>,
    /// The nearest waypoint object the world offers (sub-tile).
    pub waypoint: Option<[u16; 2]>,
    /// The nearest object of any kind the world offers to a press (sub-tile): the target of `obj`.
    pub object: Option<[u16; 2]>,
    /// The local player's own corpse sub-tile (`tocorpse`).
    pub own_corpse: Option<[u16; 2]>,
    /// The nearest gold on the ground (sub-tile, `togold`).
    pub gold: Option<[u16; 2]>,
    /// Akara/Charsi merchant sub-tile (`tovendor`).
    pub merchant: Option<[u16; 2]>,
    /// Town NPC sub-tile by monstats class (`tonpc:SECS:CLASS`), town Stash (`tostash`), and nearest other player (`topeer`).
    pub npc_pos: &'a dyn Fn(u16) -> Option<[u16; 2]>,
    pub stash_pos: Option<[u16; 2]>,
    pub peer_pos: Option<[u16; 2]>,
    /// The server's waypoint menu is open.
    pub menu: bool,
}

/// The centres (output pixels) of the waypoint objects the window's last frame offered to the pointer.
static WAYPOINTS: Mutex<Vec<[f32; 2]>> = Mutex::new(Vec::new());

pub fn set_waypoints(centres: Vec<[f32; 2]>) {
    if let Ok(mut m) = WAYPOINTS.lock() {
        *m = centres;
    }
}

/// (sub-tile, centre in output pixels) of every object the window's last frame offered to the pointer (`obj`).
static OBJECTS: Mutex<Vec<([f32; 2], [f32; 2])>> = Mutex::new(Vec::new());

pub fn set_objects(objects: Vec<([f32; 2], [f32; 2])>) {
    if let Ok(mut m) = OBJECTS.lock() {
        *m = objects;
    }
}

/// A `wp` segment clicks the waypoint from within this many sub-tiles, again every [`WP_CLICK_MS`].
const WP_REACH: f32 = 10.;
const WP_CLICK_MS: u128 = 2500;
/// An `obj` segment ends this long after its object came into reach (300 ms up, the click, the server's answer).
const OBJ_AFTER_MS: u128 = 1500;
/// `wpn`: the waypoint is pressed and the menu stays open (no travel).
const NO_TRAVEL: u16 = u16::MAX;
/// harro `objn`: the click of `obj` on the nearest drawn, offered object no earlier `objn` clicked.
const OBJ_NEXT: u16 = u16::MAX - 1;
/// harro `lnpc`: the `min` of an `lmob` that clicks the drawn NPC no earlier `lnpc` clicked.
const NPC_NEXT: f32 = -1.;
/// `obj`: a drawn box lower than this part of the window height is under the HUD; the hand walks closer first.
const HUD_TOP: f32 = 0.75;
/// A `wp` segment arrived: the hero is this far from where the travel was sent.
const TRAVEL_JUMP: f32 = 60.;

/// A selectable monster the window's last frame offered to the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mob {
    /// (server unit id, spawn).
    pub key: (u32, u32),
    /// The centre of its drawn rectangle (output pixels).
    pub centre: [f32; 2],
    /// A pixel the window's posed hit test gives to this monster, when the hand asked ([`wanted`]) and one was found.
    pub hit: Option<[f32; 2]>,
    /// A town NPC (a press asks its menu): not what a `hunt` looks for.
    pub npc: bool,
    /// The identified town NPC's monstats class (`lnpcc`).
    pub class: Option<u16>,
}

static MONSTERS: Mutex<Vec<Mob>> = Mutex::new(Vec::new());

pub fn set_monsters(mobs: Vec<Mob>) {
    if let Ok(mut m) = MONSTERS.lock() {
        *m = mobs;
    }
}

/// Screen centres (output pixels) of drawn other players / corpses.
static PLAYERS: Mutex<Vec<[f32; 2]>> = Mutex::new(Vec::new());

pub fn set_players(players: Vec<[f32; 2]>) {
    if let Ok(mut m) = PLAYERS.lock() {
        *m = players;
    }
}

/// Named UI hover targets `(key, [x, y])` in output pixels.
static UI_TARGETS: Mutex<Vec<(String, [f32; 2])>> = Mutex::new(Vec::new());

/// A `hoverworld:..:1` segment asks the window once for why its NPC target is empty.
static WORLD_NPC_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn wanted_world_npc_log() -> bool {
    WORLD_NPC_LOG.swap(false, Ordering::Relaxed)
}

pub fn set_ui_targets(targets: Vec<(String, [f32; 2])>) {
    if let Ok(mut m) = UI_TARGETS.lock() {
        *m = targets;
    }
}

/// Which monsters the window tests a hit point for: None none, Some(None) every one (the hand chooses), Some(key)
/// the one the hand follows.
static WANT: Mutex<Option<Option<(u32, u32)>>> = Mutex::new(None);

pub fn wanted() -> Option<Option<(u32, u32)>> {
    WANT.lock().ok().and_then(|w| *w)
}

/// A pixel of the rectangle `rect` (x, y, width, height) that `hits` gives to the monster: of a 5 x 5 grid the hit
/// point nearest to the mean of all hit points (the middle of the body the hit test sees, away from its edges).
pub fn hit_point(rect: [f32; 4], hits: impl Fn([f32; 2]) -> bool) -> Option<[f32; 2]> {
    const AT: [f32; 5] = [0.5, 0.35, 0.65, 0.2, 0.8];
    let hit: Vec<[f32; 2]> = AT.iter().flat_map(|&fy| AT.iter().map(move |&fx| [rect[0] + rect[2] * fx, rect[1] + rect[3] * fy])).filter(|p| hits(*p)).collect();
    let n = hit.len() as f32;
    let mean = [hit.iter().map(|p| p[0]).sum::<f32>() / n, hit.iter().map(|p| p[1]).sum::<f32>() / n];
    hit.iter().copied().min_by(|a, b| (a[0] - mean[0]).hypot(a[1] - mean[1]).total_cmp(&(b[0] - mean[0]).hypot(b[1] - mean[1])))
}

/// A monster segment chooses its monster once the drawn hero rested this long, or this far into the segment.
const CALM_MS: u128 = 250;
const CALM_WAIT_S: f32 = 1.5;
/// A `hunt` ends with a tested monster this far from the screen centre (of the window height).
const HUNT_NEAR: f32 = 0.1;
const HUNT_FAR: f32 = 0.4;
/// A monster segment takes a rectangle centre after this many seconds without a tested hit point.
const CHOOSE_S: f32 = 0.5;
/// The nearest aim a monster segment takes by default (of the window height from the centre): not the hero.
const MOB_MIN: f32 = 0.04;

/// The output size and the monster centres of a `mobs` segment's frame ([`step`] fills it from [`MONSTERS`]).
static MOB_VIEW: Mutex<([f32; 2], Vec<[f32; 2]>)> = Mutex::new(([0.; 2], Vec::new()));

/// A steering segment asks the route again this often.
const ROUTE_MS: u128 = 300;
/// A `level` segment ends this long after the hero entered the level.
const INSIDE_MS: u128 = 1000;
/// A `goto` arrived (sub-tiles).
const NEAR: f32 = 3.;
/// How far a `wall` segment looks for a blocked sub-tile, and how far along the route a steering cursor aims.
const WALL_REACH: i32 = 30;
const CARROT: f32 = 8.;

/// The screen angle (degrees, the script's convention) of a ground direction in sub-tiles: the classic projection
/// puts +x right-down and +y left-down.
fn screen_angle(d: [f32; 2]) -> f32 {
    (d[0] + d[1]).atan2(d[0] - d[1]).to_degrees()
}

/// A steering hero that stood this long with the button held aims further along the route (a person moves the
/// cursor off the wall).
const STUCK_MS: u128 = 350;

/// The point `ahead` sub-tiles along `route` from `here`.
fn carrot(route: &[[u16; 2]], here: [f32; 2], ahead: f32) -> Option<[f32; 2]> {
    let mut at = here;
    let mut left = ahead;
    let mut last = None;
    for p in route.iter().skip(1).map(|p| [f32::from(p[0]), f32::from(p[1])]) {
        let d = (p[0] - at[0]).hypot(p[1] - at[1]);
        if d > left {
            return Some([at[0] + (p[0] - at[0]) * left / d, at[1] + (p[1] - at[1]) * left / d]);
        }
        left -= d;
        at = p;
        last = Some(p);
    }
    last
}

/// The nearest player-walkable sub-tile in the rings around `target` (itself first), at most 24 away.
fn nearest_open(walkable: &dyn Fn([i32; 2]) -> Option<bool>, target: [u16; 2]) -> Option<[u16; 2]> {
    let t = [i32::from(target[0]), i32::from(target[1])];
    (0..=24i32).find_map(|r| {
        (-r..=r)
            .flat_map(|dy| (-r..=r).map(move |dx| [dx, dy]))
            .filter(|d| d[0].abs().max(d[1].abs()) == r)
            .map(|d| [t[0] + d[0], t[1] + d[1]])
            .find(|&c| walkable(c) == Some(true))
            .and_then(|c| Some([u16::try_from(c[0]).ok()?, u16::try_from(c[1]).ok()?]))
    })
}

/// The walk grid around `here` as text rows (`.` player-walkable, `#` closed, `?` outside the plan, `@` here).
fn grid_rows(walkable: &dyn Fn([i32; 2]) -> Option<bool>, here: [u16; 2], reach: i32) -> Vec<String> {
    let h = [i32::from(here[0]), i32::from(here[1])];
    (-reach..=reach)
        .map(|dy| {
            let cells: String = (-reach..=reach)
                .map(|dx| match walkable([h[0] + dx, h[1] + dy]) {
                    _ if dx == 0 && dy == 0 => '@',
                    Some(true) => '.',
                    Some(false) => '#',
                    None => '?',
                })
                .collect();
            format!("y={} x={}.. {cells}", h[1] + dy, h[0] - reach)
        })
        .collect()
}

/// The player footprint around `cell` (the centre and its four neighbours) has a walk block and no sight block.
fn low_block(bits: &dyn Fn([i32; 2]) -> Option<u16>, cell: [i32; 2]) -> bool {
    let around = [[0, 0], [1, 0], [-1, 0], [0, 1], [0, -1]].map(|d| bits([cell[0] + d[0], cell[1] + d[1]]).unwrap_or(0));
    around.iter().any(|b| b & 0x1 != 0) && around.iter().all(|b| b & 0x2 == 0)
}

/// The nearest blocked sub-tile around `here` that a straight walk reaches: the direction to it.
fn nearest_wall(walkable: &dyn Fn([i32; 2]) -> Option<bool>, here: [f32; 2]) -> Option<[f32; 2]> {
    nearest_block(walkable, &|_| true, here)
}

/// [`nearest_wall`] among the blocked sub-tiles that `wanted` accepts.
fn nearest_block(walkable: &dyn Fn([i32; 2]) -> Option<bool>, wanted: &dyn Fn([i32; 2]) -> bool, here: [f32; 2]) -> Option<[f32; 2]> {
    nearest_block_at(walkable, wanted, here).map(|(_, d)| d)
}

/// [`nearest_block`] with the distance (sub-tiles) of the blocked sub-tile.
fn nearest_block_at(walkable: &dyn Fn([i32; 2]) -> Option<bool>, wanted: &dyn Fn([i32; 2]) -> bool, here: [f32; 2]) -> Option<(i32, [f32; 2])> {
    let mut best: Option<(i32, [f32; 2])> = None;
    for step in 0..24 {
        let (s, c) = (step as f32 * 15.).to_radians().sin_cos();
        for r in 3..=WALL_REACH {
            let cell = [(here[0] + c * r as f32).round() as i32, (here[1] + s * r as f32).round() as i32];
            match walkable(cell) {
                Some(true) => continue,
                Some(false) if wanted(cell) && best.is_none_or(|(d, _)| r < d) => best = Some((r, [c, s])),
                _ => {}
            }
            break;
        }
    }
    best
}

/// The cursor radius as a fraction of output height per subtile of screen offset. A hold at radius
/// 0.22 put the cursor's ground point at (-7, +3) of the hero, a screen offset of hypot(-10, -4) sub-tiles.
const RADIUS_PER_SUBTILE: f32 = 0.22 / 10.770_33;

/// The cursor pixel of the ground offset `d` (sub-tiles) from the hero at the screen's centre.
fn ground_pixel(size: [f32; 2], d: [f32; 2]) -> [f64; 2] {
    pixel(size, screen_angle(d), RADIUS_PER_SUBTILE * (d[0] - d[1]).hypot(d[0] + d[1]))
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Segment {
    kind: Kind,
    secs: f32,
    radius: f32,
    force: bool,
}

impl Segment {
    /// A blocked press never turns into a new press mid-hold when focus changes.
    fn buttons(self, down: bool, fresh: bool) -> (bool, ForceKey) {
        match (self.force, down, fresh) {
            (true, true, true) => (false, ForceKey::Press),
            (true, true, false) => (false, ForceKey::Held),
            _ => (down, ForceKey::Up),
        }
    }
}

const RADIUS: f32 = 0.22;
/// An aimed click (`rwall`, `rmob`, `lmob`) comes this many seconds after the cursor reached its aim.
const AIM_REST: f32 = 0.15;
/// The script starts this long after the first frame that knows the player.
const LEAD_MS: u128 = 1500;

fn parse(script: &str) -> Result<Vec<Segment>, String> {
    script.split(',').map(str::trim).filter(|s| !s.is_empty()).map(|s| {
        let f: Vec<&str> = s.split(':').collect();
        let num = |i: usize| f.get(i).ok_or_else(|| format!("{s}: field {i} missing"))?.parse::<f32>().map_err(|e| format!("{s}: {e}"));
        let radius = |i: usize| if f.len() > i { num(i) } else { Ok(RADIUS) };
        let secs = num(1)?;
        let (kind, radius) = match f[0] {
            "up" => (Kind::Up, RADIUS),
            "hold" => (Kind::Hold { angle: num(2)? }, radius(3)?),
            "force" if matches!(f.len(), 3 | 4) => (Kind::Hold { angle: num(2)? }, radius(3)?),
            "forcewall" if matches!(f.len(), 2 | 3) => (Kind::Wall, radius(2)?),
            "forcenpc" if f.len() == 3 => (Kind::ToNpc { class: f[2].parse::<u16>().map_err(|e| format!("{s}: {e}"))? }, RADIUS),
            "shold" => (Kind::ShiftHold { angle: num(2)?, shift: num(4)? }, radius(3)?),
            "circle" => (Kind::Circle { period: num(2)? }, radius(3)?),
            "click" => (Kind::Click { angle: num(2)? }, radius(3)?),
            "swing" => (Kind::Swing { period: num(2)?, angle: num(3)? }, radius(4)?),
            "level" | "deep" => (Kind::Level { level: num(2)? as u16, deep: f[0] == "deep" }, radius(3)?),
            "hunt" => (Kind::Hunt { level: num(2)? as u16 }, radius(3)?),
            "goto" => (Kind::Goto { x: num(2)? as u16, y: num(3)? as u16 }, radius(4)?),
            "tap" => (Kind::Tap { x: num(2)? as u16, y: num(3)? as u16 }, RADIUS),
            "wall" => (Kind::Wall, radius(2)?),
            "pond" => (Kind::Pond, radius(2)?),
            "rclick" => (Kind::RightClick { angle: num(2)? }, radius(3)?),
            "rhold" => (Kind::RightHold { angle: num(2)? }, radius(3)?),
            "rwall" => (Kind::RightWall, RADIUS),
            "rmob" | "rmobw" => (Kind::RightMob { min: if f.len() > 2 { num(2)? } else { MOB_MIN }, walking: f[0] == "rmobw" }, RADIUS),
            "lnpc" => (Kind::LeftMob { held: false, min: NPC_NEXT, class: 0 }, RADIUS),
            "lnpcc" => (Kind::LeftMob { held: false, min: NPC_NEXT, class: num(2)? as u16 }, RADIUS),
            "lmob" | "lmobh" => (Kind::LeftMob { held: f[0] == "lmobh", min: if f.len() > 2 { num(2)? } else { MOB_MIN }, class: 0 }, RADIUS),
            "rec" => (Kind::Record, RADIUS),
            "skill" => (Kind::Skill { id: num(2)? as u16 }, RADIUS),
            "mobs" => (Kind::Mobs, radius(2)?),
            "wp" => (Kind::Waypoint { level: num(2)? as u16 }, RADIUS),
            // level 0: the one click of `obj`, no travel
            // a third field above 1: the click's reach in sub-tiles (a click on the object from afar)
            "obj" => (Kind::Waypoint { level: 0 }, if f.len() > 2 { num(2)?.max(1.5) } else { RADIUS }),
            "objn" => (Kind::Waypoint { level: OBJ_NEXT }, if f.len() > 2 { num(2)?.max(1.5) } else { RADIUS }),
            "wpn" => (Kind::Waypoint { level: NO_TRAVEL }, if f.len() > 2 { num(2)?.max(1.5) } else { RADIUS }),
            "hoverp" => (Kind::Player { click: false }, RADIUS),
            "clickp" => (Kind::Player { click: true }, RADIUS),
            "tocorpse" => (Kind::ToCorpse, RADIUS),
            "togold" => (Kind::ToGold, RADIUS),
            "esc" => (Kind::Esc, RADIUS),
            "tab" => (Kind::Tab, RADIUS),
            "inv" => (Kind::Inv, RADIUS),
            "party" => (Kind::Party, RADIUS),
            "invite" => (Kind::Invite, RADIUS),
            "quest" => (Kind::Quest, RADIUS),
            "char" => (Kind::CharSheet, RADIUS),
            "merc" => (Kind::Merc, RADIUS),
            "belt" => (Kind::Belt, RADIUS),
            "cube" => (Kind::Cube, RADIUS),
            "stash" => (Kind::Stash, RADIUS),
            "tovendor" => (Kind::ToMerchant, RADIUS),
            "vendor" => (Kind::Vendor, RADIUS),
            "trade" => (Kind::Trade, RADIUS),
            "close" => (Kind::ClosePanels, RADIUS),
            "tree" => (Kind::Tree { tab: if f.len() > 2 { num(2)? as u8 } else { 0 } }, RADIUS),
            "adv" => (Kind::Adv, RADIUS),
            "chatopen" => (Kind::ChatOpen, RADIUS),
            "chatsend" => (Kind::ChatSend, RADIUS),
            "hoverskill" => (Kind::HoverSkill { id: num(2)? as u16 }, RADIUS),
            "hovereq" => (Kind::HoverEq { body_loc: num(2)? as u8 }, RADIUS),
            "hoverbag" => (Kind::HoverBag { idx: num(2)? as u8 }, RADIUS),
            "hoverstore" => (Kind::HoverStore { idx: num(2)? as u8 }, RADIUS),
            "hoverstoreunmet" => (Kind::HoverStoreUnmet, RADIUS),
            "hover" => (Kind::HoverPos { fx: num(2)?, fy: num(3)? }, RADIUS),
            "sweep" => {
                let px = if f.len() > 2 { num(2)? } else { 1.3 };
                let py = if f.len() > 3 { num(3)? } else { 0.9 };
                if !px.is_finite() || !py.is_finite() || px <= 0. || py <= 0. || f.len() > 4 {
                    return Err(format!("{s}: expected sweep:SECS[:PX[:PY]] with positive periods"));
                }
                (Kind::Sweep { px, py }, RADIUS)
            }
            "uclickbag" => (Kind::UiClick { target: UiClickTarget::Bag(num(2)? as u8) }, RADIUS),
            "uclickeq" => (Kind::UiClick { target: UiClickTarget::Eq(num(2)? as u8) }, RADIUS),
            "uclickvend" => (Kind::UiClick { target: UiClickTarget::VendorPanel }, RADIUS),
            "uctrl" => (Kind::CtrlClick(CtrlClick::parse(&f, secs)?), RADIUS),
            "waitvend" => (Kind::WaitUi { target: UiClickTarget::VendorPanel, present: true }, RADIUS),
            "waitnovend" => (Kind::WaitUi { target: UiClickTarget::VendorPanel, present: false }, RADIUS),
            "beltpick" => (Kind::RunAudit { act: AuditAction::BeltPick { slot: num(2)? as u8 } }, RADIUS),
            "bind" => (Kind::BindHotkey { slot: num(2)? as u8, skill: num(3)? as u16 }, RADIUS),
            "pause" => (Kind::PauseMenu, RADIUS),
            "options" => (Kind::OptionsTab { tab: if f.len() > 2 { num(2)? as u8 } else { 0 } }, RADIUS),
            "optscroll" => (Kind::OptScroll { ticks: if f.len() > 2 { num(2)? as i32 } else { -12 } }, RADIUS),
            "optapply" => (Kind::OptApply, RADIUS),
            "optclose" => (Kind::OptClose, RADIUS),
            "bestiary" => (Kind::Bestiary { preset: if f.len() > 2 { num(2)? as u8 } else { 0 } }, RADIUS),
            "saveexit" => (Kind::SaveExit, RADIUS),
            "tonpc" => (Kind::ToNpc { class: num(2)? as u16 }, RADIUS),
            "tostash" => (Kind::ToStash, RADIUS),
            "topeer" => (Kind::ToPeer, RADIUS),
            "hovermerc" => (Kind::HoverMerc { body_loc: num(2)? as u8 }, RADIUS),
            "hoversock" => (Kind::HoverSock, RADIUS),
            "hovertrade" => (Kind::HoverTrade { ours: num(2)? != 0., idx: if f.len() > 3 { num(3)? as u8 } else { 0 } }, RADIUS),
            "npc" => (Kind::RunAudit { act: AuditAction::NpcInteract { class: num(2)? as u16 } }, RADIUS),
            "npcchoose" => (Kind::RunAudit { act: AuditAction::NpcChoose { kind: num(2)? as u8 } }, RADIUS),
            "vtab" => (Kind::RunAudit { act: AuditAction::VendorTab { tab: num(2)? as u8 } }, RADIUS),
            "vbuy" => (Kind::RunAudit { act: AuditAction::VendorBuy { kind: num(2)? as u8, shift: f.len() > 3 && num(3)? != 0. } }, RADIUS),
            "vsell" => (Kind::RunAudit { act: AuditAction::VendorSell { kind: num(2)? as u8 } }, RADIUS),
            "vrepair" => (Kind::RunAudit { act: AuditAction::VendorRepair { all: f.len() > 2 && num(2)? != 0. } }, RADIUS),
            "vrefresh" => (Kind::RunAudit { act: AuditAction::VendorRefresh }, RADIUS),
            "golddlg" => (Kind::RunAudit { act: AuditAction::GoldDialog { mode: num(2)? as u8, amount: num(3)? as u32 } }, RADIUS),
            "goldok" => (Kind::RunAudit { act: AuditAction::GoldConfirm }, RADIUS),
            "movetocube" => (Kind::RunAudit { act: AuditAction::MoveToCube { kind: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "clearcube" => (Kind::RunAudit { act: AuditAction::ClearCube }, RADIUS),
            "stashpark" => (Kind::RunAudit { act: AuditAction::StashPark }, RADIUS),
            "transmute" => (Kind::RunAudit { act: AuditAction::Transmute }, RADIUS),
            "dropbag" => (Kind::RunAudit { act: AuditAction::DropBag { kind: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "alt" => (Kind::RunAudit { act: AuditAction::AltLabels { on: f.len() <= 2 || num(2)? != 0. } }, RADIUS),
            "pickup" => (Kind::RunAudit { act: AuditAction::PickupGround { gold: f.len() > 2 && num(2)? != 0. } }, RADIUS),
            "beltuse" => (Kind::RunAudit { act: AuditAction::BeltUse { col: num(2)? as u8, on_merc: f.len() > 3 && num(3)? != 0. } }, RADIUS),
            "usebag" => (Kind::RunAudit { act: AuditAction::UseBag { kind: num(2)? as u8 } }, RADIUS),
            "idtarget" => (Kind::RunAudit { act: AuditAction::IdTarget { bag_idx: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "swapwep" => (Kind::RunAudit { act: AuditAction::SwapWep }, RADIUS),
            "zoom" => (Kind::RunAudit { act: AuditAction::Zoom }, RADIUS),
            "nearstash" => (Kind::RunAudit { act: AuditAction::MoveNearStash { dx: num(2)? as i16, dy: num(3)? as i16 } }, RADIUS),
            "vbuysock" => (Kind::RunAudit { act: AuditAction::VendorBuySocket }, RADIUS),
            "ctrlmove" => (Kind::RunAudit { act: AuditAction::CtrlMove { mode: num(2)? as u8 } }, RADIUS),
            "shiftbelt" => (Kind::RunAudit { act: AuditAction::ShiftBelt }, RADIUS),
            "pickgem" => (Kind::RunAudit { act: AuditAction::PickGem }, RADIUS),
            "insertsock" => (Kind::RunAudit { act: AuditAction::InsertSock }, RADIUS),
            "mercslot" => (Kind::RunAudit { act: AuditAction::MercSlot { body_loc: num(2)? as u8 } }, RADIUS),
            "tradeinv" => (Kind::RunAudit { act: AuditAction::TradeInvite }, RADIUS),
            "tradegold" => (Kind::RunAudit { act: AuditAction::TradeGold { amount: num(2)? as u32 } }, RADIUS),
            "tradebtn" => (Kind::RunAudit { act: AuditAction::TradeBtn { kind: num(2)? as u8 } }, RADIUS),
            "beltkey" => (Kind::RunAudit { act: AuditAction::BeltKey { col: num(2)? as u8, shift: f.len() > 3 && num(3)? != 0. } }, RADIUS),
            "chatleak" => (Kind::RunAudit { act: AuditAction::ChatLeakTest { mode: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "msglog" => (Kind::RunAudit { act: AuditAction::MsgLog }, RADIUS),
            "mappan" => (Kind::RunAudit { act: AuditAction::MapPan { dir: num(2)? as u8 } }, RADIUS),
            "statspend" => (Kind::RunAudit { act: AuditAction::StatSpend { stat: num(2)? as u8, shift: f.len() > 3 && num(3)? != 0. } }, RADIUS),
            "skillspend" => (Kind::RunAudit { act: AuditAction::SkillSpend { skill: num(2)? as u16 } }, RADIUS),
            "statyes" => (Kind::RunAudit { act: AuditAction::StatConfirm { yes: f.len() <= 2 || num(2)? != 0. } }, RADIUS),
            "herostate" => (Kind::RunAudit { act: AuditAction::LogHeroState }, RADIUS),
            "fullscreen" => (Kind::RunAudit { act: AuditAction::ToggleFullscreen }, RADIUS),
            "pickeq" => (Kind::RunAudit { act: AuditAction::PickEq { body_loc: num(2)? as u8 } }, RADIUS),
            "qcast" => (Kind::RunAudit { act: AuditAction::QuickCast { on: num(2)? != 0. } }, RADIUS),
            "qkey" => (Kind::RunAudit { act: AuditAction::QuickCastKey { slot: num(2)? as u8 } }, RADIUS),
            "bagonto" => (Kind::RunAudit { act: AuditAction::BagOnto { kind: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "npcservice" => (Kind::RunAudit { act: AuditAction::NpcService { kind: if f.len() > 2 { num(2)? as u8 } else { 9 } } }, RADIUS),
            "clock" => (Kind::RunAudit { act: AuditAction::ShowClock { on: num(2)? != 0. } }, RADIUS),
            "largefont" => (Kind::RunAudit { act: AuditAction::LargeFont { on: num(2)? != 0. } }, RADIUS),
            "runmode" => (Kind::RunAudit { act: AuditAction::RunToggle }, RADIUS),
            "automapcfg" => (Kind::RunAudit {
                act: AuditAction::AutomapCfg {
                    size: if f.len() > 2 { num(2)? as u8 } else { 0 },
                    opacity: if f.len() > 3 { num(3)? as i64 } else { 100 },
                    fade: if f.len() > 4 { num(4)? as u8 } else { 2 },
                    center: f.len() <= 5 || num(5)? != 0.,
                    auto_open: f.len() > 6 && num(6)? != 0.,
                },
            }, RADIUS),
            "ctrlrebind" => (Kind::RunAudit { act: AuditAction::ControlsRebind { action: if f.len() > 2 { num(2)? as u8 } else { 3 } } }, RADIUS),
            "mercrevive" => (Kind::RunAudit { act: AuditAction::MercRevive }, RADIUS),
            "bagtomerc" => (Kind::RunAudit { act: AuditAction::BagToMerc { body_loc: if f.len() > 2 { num(2)? as u8 } else { 3 } } }, RADIUS),
            "b50" => (Kind::RunAudit { act: AuditAction::BestiaryAudit { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r50hk" => (Kind::RunAudit { act: AuditAction::HotkeyEmoteAudit { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r50st" => (Kind::RunAudit { act: AuditAction::StashAudit { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r51cb" => (Kind::RunAudit { act: AuditAction::CharacterBindingsAudit { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r51ux" => (Kind::RunAudit { act: AuditAction::ItemInteractionAudit { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r52" => (Kind::RunAudit { act: AuditAction::QuestAndVendorAudit { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "hoverworld" => (Kind::HoverWorld { what: if f.len() > 2 { num(2)? as u8 } else { 0 } }, RADIUS),
            "r52hover" => (Kind::HoverUiTarget { slot: if f.len() > 2 { num(2)? as u8 } else { 0 } }, RADIUS),
            "r61" => (Kind::RunAudit { act: AuditAction::GlobeAndZoom { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r62" => (Kind::RunAudit { act: AuditAction::BestiarySwapAndResize { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r63" => (Kind::RunAudit { act: AuditAction::AutomapSkillsAndBelt { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r64" => (Kind::RunAudit { act: AuditAction::QuestsWaypointsAndMercenary { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r65" => (Kind::RunAudit { act: AuditAction::VendorStashAndOptions { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r66" => (Kind::RunAudit { act: AuditAction::MovementStatsAndLoot { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            "r67" => (Kind::RunAudit { act: AuditAction::CompareAndQuickCast { step: if f.len() > 2 { num(2)? as u8 } else { 0 } } }, RADIUS),
            other => return Err(format!("{s}: unknown segment {other}")),
        };
        if !(secs > 0.) || matches!(kind, Kind::Circle { period } | Kind::Swing { period, .. } if period == 0.) {
            return Err(format!("{s}: seconds and period must not be 0"));
        }
        let force = matches!(f[0], "force" | "forcewall" | "forcenpc");
        if force && (!secs.is_finite() || !radius.is_finite() || radius <= 0. || matches!(kind, Kind::Hold { angle } if !angle.is_finite())) {
            return Err(format!("{s}: invalid Force Move duration, angle or radius"));
        }
        Ok(Segment { kind, secs, radius, force })
    }).collect()
}

/// The button and the screen angle (degrees) of segment `seg` at `t` seconds into it.
fn pose(seg: Segment, t: f32) -> (bool, f32) {
    match seg.kind {
        Kind::Up => (false, 0.),
        Kind::Hold { angle } | Kind::ShiftHold { angle, .. } => (true, angle),
        Kind::Circle { period } => (true, 360. * t / period),
        Kind::Click { angle } => (t < 0.08, angle),
        Kind::Tap { .. } | Kind::UiClick { .. } => ((TAP_AT..TAP_AT + 0.08).contains(&t), 0.),
        Kind::WaitUi { .. } | Kind::CtrlClick(_) => (false, 0.),
        Kind::Swing { period, angle } => (true, if (t / (period * 0.5)) as i64 % 2 == 0 { angle } else { angle + 180. }),
        Kind::RightClick { angle } | Kind::RightHold { angle } => (false, angle),
        // aimed by [`step`]
        Kind::RightWall | Kind::RightMob { .. } | Kind::LeftMob { .. } => (false, 0.),
        // steered by [`Hand::steer`]
        Kind::Level { .. } | Kind::Hunt { .. } | Kind::Goto { .. } | Kind::Wall | Kind::Pond | Kind::Skill { .. } | Kind::Mobs | Kind::Waypoint { .. } | Kind::Player { .. } | Kind::ToCorpse | Kind::ToGold | Kind::ToMerchant | Kind::ToNpc { .. } | Kind::ToStash | Kind::ToPeer | Kind::RunAudit { .. } | Kind::Stash | Kind::Esc | Kind::Tab | Kind::Inv | Kind::Party | Kind::Invite | Kind::Quest | Kind::CharSheet | Kind::Merc | Kind::Belt | Kind::Cube | Kind::Vendor | Kind::Trade | Kind::ClosePanels | Kind::Tree { .. } | Kind::Adv | Kind::ChatOpen | Kind::ChatSend | Kind::HoverSkill { .. } | Kind::HoverEq { .. } | Kind::HoverBag { .. } | Kind::HoverStore { .. } | Kind::HoverStoreUnmet | Kind::HoverMerc { .. } | Kind::HoverSock | Kind::HoverTrade { .. } | Kind::HoverUiTarget { .. } | Kind::HoverWorld { .. } | Kind::HoverPos { .. } | Kind::Sweep { .. } | Kind::BindHotkey { .. } | Kind::PauseMenu | Kind::OptionsTab { .. } | Kind::OptScroll { .. } | Kind::OptApply | Kind::OptClose | Kind::Bestiary { .. } | Kind::SaveExit | Kind::Record => (false, 0.),
    }
}

/// When a `tap` presses (the cursor rests on its point first, so the window queries the ground there).
const TAP_AT: f32 = 0.3;

/// A once-only log gate: `t` passed `at` within the last frame or so (50 ms).
fn fresh_after(t: f32, at: f32) -> bool {
    t - at < 0.05
}

/// A press of a UI click or a tap that needs a resolved point but has none.
fn unpointed_press(kind: Kind, point: Option<[f64; 2]>) -> bool {
    matches!(kind, Kind::UiClick { .. } | Kind::Tap { .. }) && point.is_none()
}

fn pixel([w, h]: [f32; 2], angle: f32, radius: f32) -> [f64; 2] {
    let (s, c) = angle.to_radians().sin_cos();
    [f64::from(w * 0.5 + radius * h * c), f64::from(h * 0.5 + radius * h * 0.5 * s)]
}

fn sweep_cursor([w, h]: [f32; 2], t: f32, px: f32, py: f32) -> [f64; 2] {
    let tau = std::f32::consts::TAU;
    let cx = w * (0.35 + 0.22 * (tau * t / px).sin());
    let cy = h * (0.55 + 0.15 * (tau * t / py + 0.7).sin());
    [f64::from(cx), f64::from(cy)]
}

#[cfg_attr(test, derive(Default))]
struct Hand {
    segments: Vec<Segment>,
    start: Option<Instant>,
    current: usize,
    /// Script ms at which the current segment began (a steering segment can end early).
    began: u128,
    /// The steering angle and the script ms of its last route ask.
    steer: Option<(f32, u128)>,
    /// Script ms since which a `level` segment's hero stands in the level.
    inside: Option<u128>,
    /// The level of the last `level` / `deep` / `hunt` segment: an `obj` segment without an object in view walks
    /// on toward it.
    last_level: Option<u16>,
    /// A `tonpc` segment whose NPC is not in view: the segment index and where the camp search began.
    npc_search: Option<(usize, [f32; 2])>,
    /// A `hunt` segment: a monster the hit test takes is in view.
    seen: bool,
    /// A monster segment: where the hero is drawn and since which script ms (the hand chooses with a resting view).
    rest: Option<([f32; 2], u128)>,
    /// A steering segment: where the hero stood and since which script ms.
    still: Option<([f32; 2], u128)>,
    /// The cursor of an `rwall` / `rmob` / `lmob` segment; None: nothing to aim at (yet).
    aim: Option<[f64; 2]>,
    /// The monster a monster segment follows, and the segment seconds at which it was chosen.
    mob: Option<((u32, u32), f32)>,
    /// The followed monster's rectangle centre of the frame before (the cursor leads by its motion), whether this
    /// frame has a tested hit point of it, and the segment seconds at which the click went down.
    mob_centre: Option<[f32; 2]>,
    mob_hit: bool,
    click: Option<f32>,
    /// A `wp` segment: script ms since which the hero stands in reach of the waypoint, and (script ms, hero) of the
    /// sent travel.
    wp_near: Option<u128>,
    /// An `obj` segment: script ms since which it walks on without an object in view.
    wp_search: Option<u128>,
    /// harro `objn`: the sub-tiles of the objects earlier `objn` segments clicked.
    clicked: Vec<[f32; 2]>,
    /// harro `lnpc`: the NPCs earlier `lnpc` segments clicked.
    npcs: Vec<(u32, u32)>,
    /// harro `objn`: the object of the running `objn` segment.
    wp_target: Option<[u16; 2]>,
    travel: Option<(u128, [f32; 2])>,
    log: Option<std::io::BufWriter<std::fs::File>>,
    /// The frame strip: the segments it covers (empty: all), its interval and the script ms of the next frame.
    dump: Option<(Vec<usize>, u128, u128)>,
    done: bool,
}

/// `D2R_HAND_DUMP=<dir>`: the window writes a time strip of the presented world there, one PNG
/// `hSS-MMMMMM.png` (segment, script ms) every `D2R_HAND_DUMP_MS` (66) during the segments listed in
/// `D2R_HAND_DUMP_SEGS` (`2+5`; unset: all).
pub fn dump_dir() -> Option<&'static std::path::Path> {
    static DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    DIR.get_or_init(|| std::env::var_os("D2R_HAND_DUMP").filter(|d| !d.is_empty()).map(Into::into)).as_deref()
}

/// `D2R_HAND_DUMP_UI=1`: dump `-ui.png` frames (captured after the UI pass, including hover labels/automap/HUD).
pub fn dump_ui_on() -> bool {
    std::env::var("D2R_HAND_DUMP_UI").is_ok_and(|v| v.trim() == "1")
}

/// What the window feeds itself this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Step {
    pub(super) force: ForceKey,
    pub cursor: [f64; 2],
    pub(super) ctrl_click: Option<CtrlTarget>,
    pub down: bool,
    pub right: bool,
    /// Select this skill on the right button (the first frame of a `skill` segment).
    pub skill: Option<u16>,
    /// Travel to this level from the open waypoint menu (a `wp` segment).
    pub travel: Option<u16>,
    /// A frame of the strip is due: (segment, script ms).
    pub dump: Option<(usize, u32)>,
    /// Press Esc (resurrect when dead), Tab (automap), I (inventory), P (party), Q (quest log), C (char sheet),
    /// or send a party invite to the first unpartied peer on the first frame.
    pub esc: bool,
    pub tab: bool,
    pub inv: bool,
    pub party: bool,
    pub invite: bool,
    pub quest: bool,
    pub char_sheet: bool,
    pub merc: bool,
    pub belt: bool,
    pub cube: bool,
    pub stash: bool,
    pub vendor: bool,
    pub trade: bool,
    pub close_panels: bool,
    pub tree_tab: Option<u8>,
    pub adv: bool,
    pub chat_open: bool,
    pub chat_send: bool,
    pub bind_hotkey: Option<(u8, u16)>,
    pub pause_menu: bool,
    pub options_tab: Option<u8>,
    pub opt_scroll: Option<i32>,
    pub opt_apply: bool,
    pub opt_close: bool,
    pub bestiary_preset: Option<u8>,
    pub bestiary_tick: bool,
    pub save_exit: bool,
    pub audit_action: Option<AuditAction>,
    /// The Shift state this frame asks for (a `shold` segment); None leaves the keyboard alone.
    pub shift: Option<bool>,
}

impl Hand {
    /// A steering segment's frame: (button, screen angle, the segment is over).
    fn steer(&mut self, seg: Segment, ms: u128, hero: [f32; 2], world: &World) -> (bool, f32, bool) {
        let here = [hero[0].round().clamp(0., 65_535.) as u16, hero[1].round().clamp(0., 65_535.) as u16];
        let (target, over) = match seg.kind {
            Kind::Level { level, deep } => match (world.level)(level, here) {
                Some((target, inside)) => {
                    self.last_level = Some(level);
                    if !inside {
                        self.inside = None;
                    }
                    let since = *self.inside.get_or_insert(ms);
                    (Some(target), !deep && inside && ms - since >= INSIDE_MS)
                }
                None => (None, false),
            },
            Kind::Hunt { level } => {
                self.last_level = Some(level);
                ((world.level)(level, here).map(|(target, _)| target), self.seen)
            }
            Kind::Goto { x, y } => (Some([x, y]), (f32::from(x) - hero[0]).hypot(f32::from(y) - hero[1]) <= NEAR),
            Kind::ToGold => match world.gold {
                Some([x, y]) => (Some([x, y]), (f32::from(x) - hero[0]).hypot(f32::from(y) - hero[1]) <= 0.8),
                None => (None, false),
            },
            Kind::ToCorpse => match world.own_corpse {
                Some([x, y]) => (Some([x, y]), (f32::from(x) - hero[0]).hypot(f32::from(y) - hero[1]) <= 6.),
                None => (None, false),
            },
            Kind::ToMerchant => match world.merchant {
                Some([x, y]) => (Some([x, y]), (f32::from(x) - hero[0]).hypot(f32::from(y) - hero[1]) <= 10.),
                None => (None, false),
            },
            Kind::ToNpc { class } => match (world.npc_pos)(class) {
                Some([x, y]) => (Some([x, y]), (f32::from(x) - hero[0]).hypot(f32::from(y) - hero[1]) <= 10.),
                // A town NPC out of the server's unit range (fx-stage 1211: Gheed sent ~50 s after the join; the old
                // Akara rule, walk toward the Blood Moor exit, left the camp in layouts where she stands elsewhere):
                // search the camp in a widening square spiral around where the search began, one corner per 4 s,
                // the radius 20 sub-tiles and 12 more per corner (npc-first-click 1212: Akara stood 90 / 80
                // sub-tiles from Gheed; the old diamond, 10 more per turn of 20 s, never reached her).
                None => {
                    let from = match self.npc_search {
                        Some((i, at)) if i == self.current => at,
                        _ => {
                            eprintln!("hand: ToNpc {class} not in view: searching the camp from {hero:?}");
                            self.npc_search = Some((self.current, hero));
                            hero
                        }
                    };
                    let k = ms.saturating_sub(self.began) / 4000;
                    let r = 20. + 12. * k as f32;
                    let [dx, dy] = [[r, 0.], [0., r], [-r, 0.], [0., -r]][(k % 4) as usize];
                    (Some([(from[0] + dx).clamp(0., 65_535.) as u16, (from[1] + dy).clamp(0., 65_535.) as u16]), false)
                }
            },
            Kind::ToStash => match world.stash_pos {
                Some([x, y]) => (Some([x, y]), (f32::from(x) - hero[0]).hypot(f32::from(y) - hero[1]) <= 9.),
                None => (None, false),
            },
            Kind::ToPeer => match world.peer_pos {
                Some([x, y]) => (Some([x, y]), (f32::from(x) - hero[0]).hypot(f32::from(y) - hero[1]) <= 6.),
                None => (None, false),
            },
            // `obj` with no object in view: on toward the last level segment's target
            Kind::Waypoint { level: 0 } => (world.object.or_else(|| self.last_level.and_then(|l| (world.level)(l, here)).map(|(target, _)| target)), false),
            Kind::Waypoint { level: OBJ_NEXT } => (self.next_object(hero).or_else(|| self.last_level.and_then(|l| (world.level)(l, here)).map(|(target, _)| target)), false),
            Kind::Waypoint { .. } => (world.waypoint, false),
            Kind::Mobs => {
                if self.steer.is_none_or(|(_, at)| ms - at >= ROUTE_MS) {
                    let (size, drawn) = MOB_VIEW.lock().map(|m| m.clone()).unwrap_or_default();
                    let centre = [size[0] * 0.5, size[1] * 0.5];
                    let far = |p: &[f32; 2]| (p[0] - centre[0]).hypot((p[1] - centre[1]) * 2.);
                    let nearest = drawn.iter().filter(|p| far(p) > 0.04 * size[1]).min_by(|a, b| far(a).total_cmp(&far(b)));
                    let angle = nearest.map(|p| ((p[1] - centre[1]) * 2.).atan2(p[0] - centre[0]).to_degrees());
                    if self.steer.is_none() {
                        eprintln!("hand: Mobs: {} monsters drawn, first angle {angle:?} from {hero:?}", drawn.len());
                    }
                    self.steer = Some((angle.or(self.steer.map(|s| s.0)).unwrap_or(0.), ms));
                }
                return (true, self.steer.map_or(0., |s| s.0), false);
            }
            Kind::Wall | Kind::Pond => {
                if self.steer.is_none() {
                    let dir = match seg.kind {
                        Kind::Pond => nearest_block(world.walkable, &|cell| low_block(world.bits, cell), hero),
                        _ => nearest_wall(world.walkable, hero),
                    };
                    eprintln!("hand: {:?} direction {dir:?} from {hero:?}", seg.kind);
                    self.steer = Some((dir.map_or(f32::NAN, screen_angle), ms));
                }
                let angle = self.steer.map_or(f32::NAN, |s| s.0);
                return (angle.is_finite(), if angle.is_finite() { angle } else { 0. }, false);
            }
            _ => (None, false),
        };
        let Some(target) = target else { return (false, 0., false) };
        match self.still {
            Some((at, _)) if (at[0] - hero[0]).hypot(at[1] - hero[1]) < 0.25 => {}
            _ => self.still = Some((hero, ms)),
        }
        let standing = self.still.map_or(0, |(_, since)| (ms - since) / STUCK_MS);
        let stuck = standing.min(4) as f32;
        // A hand that still stands after the longer carrot moves the mouse aside, further each time and to both
        // sides, as a person does at a corner the click path refuses.
        let sweep = if standing > 4 { (standing - 4).min(6) as f32 * 25. * if standing % 2 == 0 { 1. } else { -1. } } else { 0. };
        if self.steer.is_none_or(|(_, at)| ms - at >= ROUTE_MS) {
            let route = (world.route)(here, target).or_else(|| {
                // the target sub-tile itself is closed: the nearest open one around it
                let near = nearest_open(world.walkable, target)?;
                (world.route)(here, near)
            });
            if standing == 5 {
                eprintln!("hand: standing at {here:?}, target {target:?}, route {:?}; walk grid around the hero:", route.as_ref().map(|r| r.iter().take(4).collect::<Vec<_>>()));
                for row in grid_rows(world.walkable, here, 12) {
                    eprintln!("hand: grid {row}");
                }
            }
            let aim = route.and_then(|r| carrot(&r, hero, CARROT * (1. + stuck))).unwrap_or([f32::from(target[0]), f32::from(target[1])]);
            let d = [aim[0] - hero[0], aim[1] - hero[1]];
            if d[0].hypot(d[1]) > 0.5 {
                self.steer = Some((screen_angle(d) + sweep, ms));
            } else if let Some(s) = self.steer.as_mut() {
                s.1 = ms;
            }
        }
        match self.steer {
            Some((angle, _)) => (!over, angle, over),
            None => (false, 0., over),
        }
    }
}

/// A `wp` segment's frame.
struct WaypointFrame {
    down: bool,
    angle: f32,
    /// The cursor on the waypoint (a click frame); None: the steering cursor.
    cursor: Option<[f64; 2]>,
    travel: Option<u16>,
    over: bool,
}

impl Hand {
    /// harro `objn`: the sub-tile of the nearest drawn, offered object no earlier `objn` clicked.
    fn next_object(&self, hero: [f32; 2]) -> Option<[u16; 2]> {
        let objects = OBJECTS.lock().ok()?;
        objects
            .iter()
            .map(|(s, _)| *s)
            .filter(|s| !self.clicked.iter().any(|c| (c[0] - s[0]).abs() <= 0.5 && (c[1] - s[1]).abs() <= 0.5))
            .min_by(|a, b| (a[0] - hero[0]).hypot(a[1] - hero[1]).total_cmp(&(b[0] - hero[0]).hypot(b[1] - hero[1])))
            .map(|s| [s[0].round().clamp(0., 65_535.) as u16, s[1].round().clamp(0., 65_535.) as u16])
    }

    fn waypoint(&mut self, seg: Segment, level: u16, ms: u128, hero: [f32; 2], size: [f32; 2], world: &World) -> WaypointFrame {
        let up = WaypointFrame { down: false, angle: 0., cursor: None, travel: None, over: false };
        let next = level == OBJ_NEXT;
        let level = if next { 0 } else { level };
        if let Some((sent, from)) = self.travel {
            // the travel is out: the arrival is a jump of the hero; the menu still open after 3 s: once more
            if (hero[0] - from[0]).hypot(hero[1] - from[1]) > TRAVEL_JUMP {
                let since = *self.inside.get_or_insert_with(|| {
                    eprintln!("hand: Waypoint arrived ms={ms} hero={hero:?}");
                    ms
                });
                return WaypointFrame { over: ms - since >= INSIDE_MS, ..up };
            }
            if world.menu && ms - sent >= 3000 {
                eprintln!("hand: Waypoint travel to level {level} again ms={ms}");
                self.travel = Some((ms, from));
                return WaypointFrame { travel: Some(level), ..up };
            }
            return up;
        }
        if world.menu && level == NO_TRAVEL {
            let since = *self.inside.get_or_insert_with(|| {
                eprintln!("hand: Waypoint menu open, no travel ms={ms} hero={hero:?}");
                ms
            });
            return WaypointFrame { over: ms - since >= OBJ_AFTER_MS, ..up };
        }
        if world.menu && level != 0 {
            eprintln!("hand: Waypoint menu open, travel to level {level} ms={ms} hero={hero:?}");
            self.travel = Some((ms, hero));
            return WaypointFrame { travel: Some(level), ..up };
        }
        // `objn` keeps the object it came into reach of until its click is over
        let next_target = if next { if self.wp_near.is_some() { self.wp_target.or_else(|| self.next_object(hero)) } else { self.next_object(hero) } } else { None };
        self.wp_target = next_target;
        let Some(w) = (if next { next_target } else if level == 0 { world.object } else { world.waypoint }) else {
            if level == 0 && self.last_level.is_some() {
                // no object in view: walk on into the level until the pointer offers one
                if self.wp_search.is_none() {
                    eprintln!("hand: Waypoint: no object in view at {hero:?}, walking on toward level {:?}", self.last_level);
                    self.wp_search = Some(ms);
                }
                let (down, angle, _) = self.steer(Segment { radius: RADIUS, ..seg }, ms, hero, world);
                return WaypointFrame { down, angle, ..up };
            }
            if self.steer.is_none() {
                eprintln!("hand: Waypoint: the world offers no {} at {hero:?}", if level == 0 { "object" } else { "waypoint object" });
                self.steer = Some((0., ms));
            }
            return up;
        };
        let d = [f32::from(w[0]) - hero[0], f32::from(w[1]) - hero[1]];
        let (reach, seg) = if (level == 0 || level == NO_TRAVEL) && seg.radius > 1. { (seg.radius, Segment { radius: RADIUS, ..seg }) } else { (WP_REACH, seg) };
        // `obj`: the drawn box of the object at that sub-tile
        let at = [f32::from(w[0]), f32::from(w[1])];
        // Exclude boxes under the HUD to avoid clicking HUD controls.
        let object_box = || OBJECTS.lock().ok().and_then(|m| m.iter().find(|(s, _)| (s[0] - at[0]).abs() <= 0.5 && (s[1] - at[1]).abs() <= 0.5).map(|(_, c)| *c)).filter(|c| c[1] < size[1] * HUD_TOP);
        let centre = [size[0] * 0.5, size[1] * 0.5];
        let waypoint_box = || WAYPOINTS.lock().ok().and_then(|m| m.iter().copied().min_by(|a, b| (a[0] - centre[0]).hypot(a[1] - centre[1]).total_cmp(&(b[0] - centre[0]).hypot(b[1] - centre[1])))).filter(|c| c[1] < size[1] * HUD_TOP);
        let offered = || if level == 0 { object_box().is_some() } else { waypoint_box().is_some() };
        // a click from afar needs the object's drawn box (the ground under a far object is not the object)
        let far = d[0].hypot(d[1]);
        if far > reach || (far > WP_REACH && self.wp_near.is_none() && !offered()) {
            self.wp_near = None;
            let (down, angle, _) = self.steer(seg, ms, hero, world);
            return WaypointFrame { down, angle, ..up };
        }
        let since = *self.wp_near.get_or_insert_with(|| {
            eprintln!("hand: Waypoint at {w:?} in reach ms={ms} hero={hero:?}");
            ms
        });
        // the drawn waypoint's box when the frame offered one, else the ground point of its sub-tile
        let drawn = if level == 0 {
            object_box()
        } else if far > WP_REACH {
            waypoint_box()
        } else {
            WAYPOINTS.lock().ok().and_then(|m| m.iter().copied().min_by(|a, b| (a[0] - centre[0]).hypot(a[1] - centre[1]).total_cmp(&(b[0] - centre[0]).hypot(b[1] - centre[1]))))
        };
        let cursor = drawn.map_or_else(|| ground_pixel(size, d), |p| [f64::from(p[0]), f64::from(p[1])]);
        // `obj` (level 0): one click, then the segment ends
        let t = if level == 0 { ms - since } else { (ms - since) % WP_CLICK_MS };
        if next && (300..380).contains(&t) && !self.clicked.iter().any(|c| (c[0] - at[0]).abs() <= 0.5 && (c[1] - at[1]).abs() <= 0.5) {
            eprintln!("hand: objn clicks the object at {w:?} (drawn box {}) ms={ms} hero={hero:?}", drawn.is_some());
            self.clicked.push(at);
        }
        // 300 ms with the button up first (the steering hold ends), then one 80 ms click
        WaypointFrame { down: (300..380).contains(&t), cursor: Some(cursor), over: level == 0 && t >= OBJ_AFTER_MS, ..up }
    }
}

/// One frame of the hand. `hero` is the drawn player (sub-tiles), `server` the server's. None: no script, not yet
/// started, or over.
pub fn step(now: Instant, size: [f32; 2], hero: Option<[f32; 2]>, server: Option<[u16; 2]>, world: &World) -> Option<Step> {
    if !ARMED.load(Ordering::Relaxed) {
        return None;
    }
    let mut guard = HAND.lock().ok()?;
    if guard.is_none() {
        let script = std::env::var("D2R_HAND").ok().filter(|s| !s.trim().is_empty());
        let Some(script) = script else {
            ARMED.store(false, Ordering::Relaxed);
            return None;
        };
        let segments = match parse(&script) {
            Ok(s) if !s.is_empty() => s,
            Ok(_) => Vec::new(),
            Err(e) => {
                eprintln!("hand: D2R_HAND ignored: {e}");
                Vec::new()
            }
        };
        let log = std::env::var_os("D2R_HAND_LOG").and_then(|p| std::fs::File::create(p).ok()).map(std::io::BufWriter::new);
        let dump = dump_dir().map(|_| {
            let segs = std::env::var("D2R_HAND_DUMP_SEGS").map(|v| v.split('+').filter_map(|s| s.trim().parse().ok()).collect()).unwrap_or_default();
            let every = std::env::var("D2R_HAND_DUMP_MS").ok().and_then(|v| v.trim().parse().ok()).filter(|&ms| ms > 0).unwrap_or(66);
            (segs, every, 0)
        });
        *guard = Some(Hand { done: segments.is_empty(), segments, start: None, current: usize::MAX, began: 0, steer: None, inside: None, last_level: None, npc_search: None, still: None, aim: None, seen: false, rest: None, mob_centre: None, mob_hit: false, click: None, mob: None, wp_near: None, wp_search: None, clicked: Vec::new(), npcs: Vec::new(), wp_target: None, travel: None, log, dump });
    }
    let hand = guard.as_mut()?;
    if hand.done {
        return None;
    }
    hero?;
    let start = *hand.start.get_or_insert(now);
    let ms = now.saturating_duration_since(start).as_millis();
    if ms < LEAD_MS {
        return None;
    }
    let ms = ms - LEAD_MS;
    let mut index = if hand.current == usize::MAX { 0 } else { hand.current };
    while hand.current == index && hand.segments.get(index).is_some_and(|s| (ms - hand.began) as f32 / 1000. >= s.secs) {
        index += 1;
        hand.began = ms;
    }
    // A `waitvend` / `waitnovend` segment ends once its target is published / gone
    if let Some(&Segment { kind: Kind::WaitUi { target, present }, .. }) = hand.segments.get(index)
        && hand.current == index
        && ms - hand.began >= 300
    {
        let key = target.key();
        if UI_TARGETS.lock().is_ok_and(|t| t.iter().any(|(k, _)| *k == key)) == present {
            eprintln!("hand: segment {index} {key} {} ms={ms}", if present { "published" } else { "gone" });
            index += 1;
            hand.began = ms;
        }
    }
    let mut steered = None;
    let mut wp_cursor = None;
    let mut travel = None;
    if let (Some(&seg), Some(hero)) = (hand.segments.get(index), hero) {
        if matches!(seg.kind, Kind::Level { .. } | Kind::Hunt { .. } | Kind::Goto { .. } | Kind::ToCorpse | Kind::ToGold | Kind::ToMerchant | Kind::ToNpc { .. } | Kind::ToStash | Kind::ToPeer | Kind::Wall | Kind::Pond | Kind::Mobs | Kind::Waypoint { .. }) {
            if matches!(seg.kind, Kind::Hunt { .. }) {
                let centre = [size[0] * 0.5, size[1] * 0.5];
                let seen = |p: [f32; 2]| (HUNT_NEAR * size[1]..=HUNT_FAR * size[1]).contains(&(p[0] - centre[0]).hypot(p[1] - centre[1]));
                hand.seen = hand.current == index && MONSTERS.lock().is_ok_and(|m| m.iter().any(|m| !m.npc && m.hit.is_some_and(seen)));
            }
            if hand.current != index {
                hand.steer = None;
                hand.inside = None;
                hand.still = None;
                hand.wp_near = None;
                hand.travel = None;
            }
            if seg.kind == Kind::Mobs && let (Ok(mut view), Ok(m)) = (MOB_VIEW.lock(), MONSTERS.lock()) {
                *view = (size, m.iter().map(|m| m.centre).collect());
            }
            let (down, angle, over) = match seg.kind {
                Kind::Waypoint { level } => {
                    let w = hand.waypoint(seg, level, ms, hero, size, world);
                    (wp_cursor, travel) = (w.cursor, w.travel);
                    (w.down, w.angle, w.over)
                }
                _ => hand.steer(seg, ms, hero, world),
            };
            if over {
                eprintln!("hand: segment {index} reached its end ms={ms} hero={hero:?}");
                index += 1;
                hand.began = ms;
                // the next segment steers from scratch (a `wall` or `pond` picks its direction once)
                hand.steer = None;
                hand.inside = None;
                hand.still = None;
                hand.wp_near = None;
                hand.wp_search = None;
                hand.travel = None;
                (wp_cursor, travel) = (None, None);
            } else {
                steered = Some((down, angle));
            }
        }
    }
    let t = (ms - hand.began) as f32 / 1000.;
    let ms = ms + LEAD_MS;
    let Some(&seg) = hand.segments.get(index) else {
        hand.done = true;
        STATE.store(0, Ordering::Relaxed);
        if let Some(log) = hand.log.as_mut() {
            let _ = log.flush();
        }
        RIGHT.store(false, Ordering::Relaxed);
        if let Ok(mut w) = WANT.lock() {
            *w = None;
        }
        eprintln!("hand: script over ms={}", ms - LEAD_MS);
        return Some(Step { force: ForceKey::Up, ctrl_click: None, cursor: pixel(size, 0., RADIUS), down: false, right: false, skill: None, travel: None, dump: None, esc: false, tab: false, inv: false, party: false, invite: false, quest: false, char_sheet: false, merc: false, belt: false, cube: false, stash: false, vendor: false, trade: false, close_panels: false, tree_tab: None, adv: false, chat_open: false, chat_send: false, bind_hotkey: None, pause_menu: false, options_tab: None, opt_scroll: None, opt_apply: false, opt_close: false, bestiary_preset: None, bestiary_tick: false, save_exit: false, audit_action: None, shift: None });
    };
    let fresh = hand.current != index;
    if fresh {
        hand.current = index;
        eprintln!("hand: segment {index} {:?} secs={} ms={} hero={hero:?} server={server:?}", seg.kind, seg.secs, ms - LEAD_MS);
        if seg.force {
            eprintln!("hand: Force Move segment={index} ms={}", ms - LEAD_MS);
        }
        if let Some(log) = hand.log.as_mut() {
            if index == 0 {
                let _ = writeln!(log, "ms,segment,down,cursor_x,cursor_y,hero_x,hero_y,server_x,server_y");
            }
            let _ = log.flush();
        }
    }
    let (down, angle) = steered.unwrap_or_else(|| pose(seg, t));
    let aimed = matches!(seg.kind, Kind::RightWall | Kind::RightMob { .. } | Kind::LeftMob { .. });
    let mob_min = match seg.kind {
        Kind::RightMob { min, .. } | Kind::LeftMob { min, .. } => Some(min),
        _ => None,
    };
    if aimed && fresh {
        hand.mob = None;
        hand.rest = None;
        hand.mob_centre = None;
        hand.mob_hit = false;
        hand.click = None;
        hand.aim = match (seg.kind, hero) {
            // 1.5 sub-tiles behind the wall's face
            (Kind::RightWall, Some(h)) => nearest_block_at(world.walkable, &|_| true, h).map(|(r, d)| ground_pixel(size, [d[0] * (r as f32 + 1.5), d[1] * (r as f32 + 1.5)])),
            _ => None,
        };
        if seg.kind == Kind::RightWall {
            eprintln!("hand: {:?} aims at {:?} from {hero:?}", seg.kind, hand.aim);
        }
    }
    if let Some(min) = mob_min {
        let centre = [size[0] * 0.5, size[1] * 0.5];
        let far = |p: &[f32; 2]| (p[0] - centre[0]).hypot(p[1] - centre[1]);
        let floor = min.max(MOB_MIN) * size[1];
        let fits = |p: &[f32; 2]| far(p) >= floor && p[0] > 0. && p[1] > 0. && p[0] < size[0] && p[1] < size[1] * 0.85;
        let drawn = MONSTERS.lock().map(|m| m.clone()).unwrap_or_default();
        // the hand chooses when the hero (and so the view) rests for [`CALM_MS`], or [`CALM_WAIT_S`] into the segment
        if let Some(h) = hero && hand.rest.is_none_or(|(at, _)| (at[0] - h[0]).hypot(at[1] - h[1]) > 0.05) {
            hand.rest = Some((h, ms));
        }
        let calm = hand.rest.is_some_and(|(_, since)| ms - since >= CALM_MS) || t >= CALM_WAIT_S || matches!(seg.kind, Kind::RightMob { walking: true, .. });
        match hand.mob {
            None if !calm => {}
            None => {
                let npc_next = min == NPC_NEXT;
                let class = match seg.kind {
                    Kind::LeftMob { class, .. } => class,
                    _ => 0,
                };
                let drawn: Vec<Mob> = if npc_next {
                    drawn.iter().filter(|m| m.npc && !hand.npcs.contains(&m.key) && (class == 0 || m.class == Some(class))).cloned().collect()
                } else {
                    drawn.clone()
                };
                let tested = drawn.iter().filter_map(|m| Some((m.key, m.hit?, true))).filter(|(_, p, _)| fits(p)).min_by(|a, b| far(&a.1).total_cmp(&far(&b.1)));
                let pick = tested.or_else(|| {
                    (t >= CHOOSE_S).then(|| drawn.iter().map(|m| (m.key, m.centre, false)).filter(|(_, p, _)| fits(p)).min_by(|a, b| far(&a.1).total_cmp(&far(&b.1)))).flatten()
                });
                if let Some((key, p, tested)) = pick {
                    if npc_next {
                        hand.npcs.push(key);
                    }
                    hand.mob = Some((key, t));
                    hand.aim = Some([f64::from(p[0]), f64::from(p[1])]);
                    eprintln!("hand: {:?} aims at unit {} spawn {} pixel {p:?} hit-tested={tested}, {:.3} of the height from the centre, {} monsters drawn, hero {hero:?}",
                        seg.kind, key.0, key.1, far(&p) / size[1], drawn.len());
                } else if t >= CHOOSE_S && fresh_after(t, CHOOSE_S) {
                    eprintln!("hand: {:?} finds no monster to aim at ({} drawn)", seg.kind, drawn.len());
                }
            }
            // the cursor follows the monster: its tested point, else where the cursor is. The window reads a press
            // one frame later, so the cursor leads by the rectangle's motion of the last frame (monster and camera)
            Some((key, _)) => {
                let now = drawn.iter().find(|m| m.key == key);
                hand.mob_hit = now.is_some_and(|m| m.hit.is_some());
                if let Some((m, p)) = now.and_then(|m| Some((m, m.hit?))) {
                    let lead = hand.mob_centre.map_or([0.; 2], |c| [m.centre[0] - c[0], m.centre[1] - c[1]]);
                    hand.aim = Some([f64::from(p[0] + lead[0]), f64::from(p[1] + lead[1])]);
                }
                hand.mob_centre = now.map(|m| m.centre);
            }
        }
    }
    if let Ok(mut w) = WANT.lock() {
        // a `hunt` tests every monster, a monster segment every one until it chose
        *w = if matches!(seg.kind, Kind::Hunt { .. }) { Some(None) } else { mob_min.map(|_| hand.mob.map(|(key, _)| key)) };
    }
    let player_cursor = if matches!(seg.kind, Kind::Player { .. }) {
        let centre = [size[0] * 0.5, size[1] * 0.5];
        PLAYERS.lock().ok().and_then(|list| {
            list.iter()
                .copied()
                .filter(|p| p[0] > 0. && p[1] > 0. && p[0] < size[0] && p[1] < size[1] * HUD_TOP)
                .min_by(|a, b| (a[0] - centre[0]).hypot(a[1] - centre[1]).total_cmp(&(b[0] - centre[0]).hypot(b[1] - centre[1])))
                .map(|p| [f64::from(p[0]), f64::from(p[1])])
        })
    } else {
        None
    };
    let ui_cursor = match seg.kind {
        Kind::HoverSkill { id } => {
            let key = format!("skill:{id}");
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverEq { body_loc } => {
            let key = format!("eq:{body_loc}");
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverBag { idx } => {
            let key = format!("bag:{idx}");
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverStore { idx } => {
            let key = format!("store:{idx}");
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverStoreUnmet => {
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| k == "store_unmet").map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverMerc { body_loc } => {
            let key = format!("merc:{body_loc}");
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverSock => {
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| k == "bag:sock").map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverTrade { ours, idx } => {
            let key = format!("trade:{}:{idx}", if ours { "us" } else { "them" });
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverWorld { what } => {
            let key = match what { 0 => "world:portal", 1 => "world:npc", _ => "world:monster" };
            let at = UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]));
            if fresh_after(t, 0.5) {
                eprintln!("hand: R69 HoverWorld {key} at {at:?}");
                if what == 1 && at.is_none() {
                    WORLD_NPC_LOG.store(true, Ordering::Relaxed);
                }
            }
            at
        }
        Kind::HoverUiTarget { slot } => {
            let key = format!("r52:{slot}");
            UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]))
        }
        Kind::HoverPos { fx, fy } => Some([f64::from(size[0] * fx), f64::from(size[1] * fy)]),
        Kind::Sweep { px, py } => Some(sweep_cursor(size, t, px, py)),
        Kind::UiClick { target } => {
            let key = target.key();
            let at = UI_TARGETS.lock().ok().and_then(|t| t.iter().find(|(k, _)| *k == key).map(|(_, p)| [f64::from(p[0]), f64::from(p[1])]));
            if t >= TAP_AT && fresh_after(t, TAP_AT) {
                eprintln!("hand: uclick {key} at pixel {at:?}");
            }
            at
        }
        Kind::Tap { x, y } => {
            // Use the hand's measured scale (`ground_pixel`) with the hero at screen centre.
            let at = hero.map(|h| ground_pixel(size, [f32::from(x) - h[0], f32::from(y) - h[1]]));
            if t >= TAP_AT && fresh_after(t, TAP_AT) {
                eprintln!("hand: tap ({x},{y}) at pixel {at:?} from drawn hero {hero:?}, server {server:?}");
            }
            at
        }
        Kind::OptScroll { .. } => Some([f64::from(size[0] * 0.5), f64::from(size[1] * 0.5)]),
        Kind::PauseMenu | Kind::OptionsTab { .. } | Kind::OptApply | Kind::OptClose | Kind::Bestiary { .. } | Kind::SaveExit => Some([f64::from(size[0] * 0.05), f64::from(size[1] * 0.05)]),
        _ => None,
    };
    // A `uclick*` or `tap` whose point did not resolve must not press: the fallback cursor lies in the world, where
    // the press walks the hero and the walk cancels an open NPC service window (services-item-state, R56).
    let unpointed = unpointed_press(seg.kind, ui_cursor);
    if unpointed && t >= TAP_AT && fresh_after(t, TAP_AT) {
        eprintln!("hand: {:?} has no resolved point, press suppressed", seg.kind);
    }
    let down = down && !unpointed;
    let cursor = match (ui_cursor, player_cursor, hand.aim, wp_cursor) {
        (Some(at), _, _, _) => at,
        (_, Some(at), _, _) => at,
        (_, _, Some(aim), _) if aimed => aim,
        (_, _, _, Some(at)) if steered.is_some() => at,
        _ => pixel(size, angle, if matches!(seg.kind, Kind::Waypoint { level: 0 | NO_TRAVEL | OBJ_NEXT }) { seg.radius.min(RADIUS) } else { seg.radius }),
    };
    let travel = travel.filter(|_| steered.is_some());
    let left_aim = matches!(seg.kind, Kind::LeftMob { .. });
    // A unit is picked by the posed hits of the frame before at its cursor: the cursor rests on the unit for
    // [`AIM_REST`] before the click.
    let rested = match seg.kind {
        Kind::RightWall => hand.aim.map(|_| t),
        _ => hand.mob.map(|(_, since)| t - since),
    };
    // a monster click goes down on a frame that has a tested hit point (after [`CHOOSE_S`] more: on any frame)
    if mob_min.is_some() && hand.click.is_none() && rested.is_some_and(|r| r >= AIM_REST && (hand.mob_hit || r >= AIM_REST + CHOOSE_S)) {
        hand.click = Some(t);
    }
    let aimed_click = aimed && match seg.kind {
        Kind::RightWall => rested.is_some_and(|r| (AIM_REST..AIM_REST + 0.08).contains(&r)),
        Kind::LeftMob { held: true, .. } => hand.click.is_some(),
        _ => hand.click.is_some_and(|c| t - c < 0.08),
    };
    let player_click = matches!(seg.kind, Kind::Player { click: true })
        && player_cursor.is_some()
        && (0.25..0.33).contains(&t);
    let right = matches!(seg.kind, Kind::RightHold { .. })
        || matches!(seg.kind, Kind::RightClick { .. }) && t < 0.08
        || aimed_click && !left_aim;
    // Sample one press even at low frame rates. The window releases after the overlay
    // consumes it, including when there is no further segment or the hero disappears.
    let ctrl_click = if let Kind::CtrlClick(click) = seg.kind && CtrlClick::due(t, fresh, &mut hand.click) {
        match (world.ctrl_target)(click) {
            Ok(target) => Some(target),
            Err(reason) => {
                eprintln!("hand: uctrl {click:?} blocked: {reason}");
                None
            }
        }
    } else {
        None
    };
    let cursor = ctrl_click.map_or(cursor, |target| target.cursor.map(f64::from));
    let (down, force) = seg.buttons(down || (aimed_click && left_aim) || player_click || ctrl_click.is_some(), fresh);
    let shift = match seg.kind {
        Kind::ShiftHold { shift, .. } => Some(t < shift),
        _ => None,
    };
    let skill = match seg.kind {
        Kind::Skill { id } if fresh => Some(id),
        _ => None,
    };
    let esc = matches!(seg.kind, Kind::Esc) && fresh;
    let tab = matches!(seg.kind, Kind::Tab) && fresh;
    let inv = matches!(seg.kind, Kind::Inv) && fresh;
    let party = matches!(seg.kind, Kind::Party) && fresh;
    let invite = matches!(seg.kind, Kind::Invite) && fresh;
    let quest = matches!(seg.kind, Kind::Quest) && fresh;
    let char_sheet = matches!(seg.kind, Kind::CharSheet) && fresh;
    let merc = matches!(seg.kind, Kind::Merc) && fresh;
    let belt = matches!(seg.kind, Kind::Belt) && fresh;
    let cube = matches!(seg.kind, Kind::Cube) && fresh;
    let stash = matches!(seg.kind, Kind::Stash) && fresh;
    let vendor = matches!(seg.kind, Kind::Vendor) && fresh;
    let trade = matches!(seg.kind, Kind::Trade) && fresh;
    let close_panels = matches!(seg.kind, Kind::ClosePanels) && fresh;
    let tree_tab = match seg.kind {
        Kind::Tree { tab } if fresh => Some(tab),
        _ => None,
    };
    let adv = matches!(seg.kind, Kind::Adv) && fresh;
    let chat_open = matches!(seg.kind, Kind::ChatOpen) && fresh;
    let chat_send = matches!(seg.kind, Kind::ChatSend) && fresh;
    let bind_hotkey = match seg.kind {
        Kind::BindHotkey { slot, skill } if fresh => Some((slot, skill)),
        _ => None,
    };
    let pause_menu = matches!(seg.kind, Kind::PauseMenu) && fresh;
    let options_tab = match seg.kind {
        Kind::OptionsTab { tab } if fresh => Some(tab),
        _ => None,
    };
    let opt_scroll = match seg.kind {
        Kind::OptScroll { ticks } if fresh => Some(ticks),
        _ => None,
    };
    let opt_apply = matches!(seg.kind, Kind::OptApply) && fresh;
    let opt_close = matches!(seg.kind, Kind::OptClose) && fresh;
    let bestiary_preset = match seg.kind {
        Kind::Bestiary { preset } if fresh => Some(preset),
        _ => None,
    };
    let bestiary_tick = matches!(seg.kind, Kind::Bestiary { .. }) && !fresh;
    let save_exit = matches!(seg.kind, Kind::SaveExit) && fresh;
    if matches!(seg.kind, Kind::Record) && fresh {
        eprintln!("hand: rec (record key toggle) ms={}", ms - LEAD_MS);
        crate::ui::recorder::SCRIPT_TOGGLE.store(true, Ordering::Relaxed);
    }
    let audit_action = match seg.kind {
        Kind::RunAudit { act } if fresh => Some(act),
        _ => None,
    };
    STATE.store(if down { 2 } else { 1 }, Ordering::Relaxed);
    if let Some(log) = hand.log.as_mut() {
        let h = hero.unwrap_or([0.; 2]);
        let s = server.unwrap_or([0; 2]);
        let _ = writeln!(log, "{},{index},{},{:.1},{:.1},{:.3},{:.3},{},{}", ms - LEAD_MS, u8::from(down), cursor[0], cursor[1], h[0], h[1], s[0], s[1]);
    }
    RIGHT.store(right, Ordering::Relaxed);
    let script_ms = ms - LEAD_MS;
    let dump = hand.dump.as_mut().and_then(|(segs, every, next)| {
        let due = script_ms >= *next;
        if due {
            *next = script_ms - script_ms % *every + *every;
        }
        (due && (segs.is_empty() || segs.contains(&index))).then_some((index, script_ms as u32))
    });
    Some(Step { force, ctrl_click, cursor, down, right, skill, travel, dump, esc, tab, inv, party, invite, quest, char_sheet, merc, belt, cube, stash, vendor, trade, close_panels, tree_tab, adv, chat_open, chat_send, bind_hotkey, pause_menu, options_tab, opt_scroll, opt_apply, opt_close, bestiary_preset, bestiary_tick, save_exit, audit_action, shift })
}

#[cfg(test)]
mod force_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hand_ctrl_click_is_exact_and_once_per_segment() {
        use CtrlRoute::*;
        let script = parse("uctrl:1:stash:4294967295,uctrl:1:fromstash:20,uctrl:1:cube:10,uctrl:1:fromcube:30,uctrl:1:sell:90,uctrl:1:ground:17,uclickbag:1:0").unwrap();
        let mut at = Some(0.1);
        for (seg, (route, id)) in script.iter().zip([(Stash, u32::MAX), (FromStash, 20), (Cube, 10), (FromCube, 30), (Sell, 90), (Ground, 17)]) {
            let Kind::CtrlClick(click) = seg.kind else { panic!("expected uctrl") };
            assert_eq!(click, CtrlClick { route, id });
            assert!(!pose(*seg, TAP_AT).0, "no unverified fallback press");
            assert!(!CtrlClick::due(0., true, &mut at));
            assert!(CtrlClick::due(0.45, false, &mut at));
            assert!(!CtrlClick::due(0.46, false, &mut at));
        }
        assert_eq!(script[6].kind, Kind::UiClick { target: UiClickTarget::Bag(0) });
        assert!(pose(script[6], TAP_AT).0);
        assert!(unpointed_press(script[6].kind, None), "a missing bag target never falls back to a world press");
        assert!(!unpointed_press(script[6].kind, Some([1197.6, 540.])));
        for bad in ["uctrl:1:ground", "uctrl:1:sell:1.5", "uctrl:1:stash:-1", "uctrl:1:cube:4294967296",
            "uctrl:1:bag:7", "uctrl:1:ground:1:2", "uctrl:0.3:sell:7", "uctrl:inf:sell:7"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_ui_click_or_tap_without_a_point_never_presses() {
        let s = parse("uclickbag:1:0, uclickeq:1:4, uclickvend:1, tap:2:5108:5027, click:1:0").unwrap();
        for seg in &s[..4] {
            assert!(pose(*seg, TAP_AT + 0.01).0, "{:?} presses once its point resolves", seg.kind);
            assert!(unpointed_press(seg.kind, None), "{:?} without a point would press the world", seg.kind);
            assert!(!unpointed_press(seg.kind, Some([1197.6, 540.])));
        }
        assert!(!unpointed_press(s[4].kind, None), "an angle click needs no resolved point");
    }

    #[test]
    fn a_script_parses_and_poses() {
        let s = parse("up:1, hold:2:90, circle:4:-2:0.3, click:1:0, swing:4:2:180").unwrap();
        assert_eq!(s.len(), 5);
        assert_eq!(s[2], Segment { kind: Kind::Circle { period: -2. }, secs: 4., radius: 0.3, force: false });
        assert_eq!(pose(s[1], 0.5), (true, 90.));
        assert_eq!(pose(s[2], 0.5), (true, -90.));
        assert_eq!((pose(s[3], 0.05).0, pose(s[3], 0.2).0), (true, false));
        assert_eq!((pose(s[4], 0.5).1, pose(s[4], 1.5).1, pose(s[4], 2.5).1), (180., 360., 180.));
        assert!(parse("circle:4:0").is_err() && parse("fly:1").is_err() && parse("hold:1").is_err());
        let p = pixel([1920., 1080.], 90., 0.25);
        assert!((p[0] - 960.).abs() < 0.01 && (p[1] - 675.).abs() < 0.01, "{p:?}");
        assert_eq!(parse("rwall:1, rmob:2, lmob:3, lmobh:4:0.2, rmob:2:0.15, rmobw:2:0.1").unwrap().iter().map(|s| s.kind).collect::<Vec<_>>(),
            [Kind::RightWall, Kind::RightMob { min: MOB_MIN, walking: false }, Kind::LeftMob { held: false, min: MOB_MIN, class: 0 }, Kind::LeftMob { held: true, min: 0.2, class: 0 }, Kind::RightMob { min: 0.15, walking: false }, Kind::RightMob { min: 0.1, walking: true }]);
        // the hit point of a rectangle: the centre when it hits, else the first grid point that does
        assert_eq!(hit_point([100., 200., 40., 80.], |_| true), Some([120., 240.]));
        assert_eq!(hit_point([100., 200., 40., 80.], |p| p[1] > 250.), Some([120., 252.]));
        assert_eq!(hit_point([100., 200., 40., 80.], |_| false), None);
        assert_eq!(parse("mobs:6:0.3, wp:20:40").unwrap().iter().map(|s| (s.kind, s.radius)).collect::<Vec<_>>(), [(Kind::Mobs, 0.3), (Kind::Waypoint { level: 40 }, RADIUS)]);
        assert_eq!(parse("obj:5").unwrap()[0].kind, Kind::Waypoint { level: 0 }, "one click on the nearest object");
        assert_eq!(parse("objn:9:14").unwrap().iter().map(|s| (s.kind, s.radius)).collect::<Vec<_>>(), [(Kind::Waypoint { level: OBJ_NEXT }, 14.)], "the next unclicked object");
        assert_eq!((parse("obj:5").unwrap()[0].radius, parse("obj:5:35").unwrap()[0].radius), (RADIUS, 35.), "from afar");
        // A hold at 201.8 degrees and radius 0.22 gives the measured ground point.
        let (g, p) = (ground_pixel([1920., 1080.], [-7., 3.]), pixel([1920., 1080.], 201.801_41, 0.22));
        assert!((g[0] - p[0]).abs() < 0.1 && (g[1] - p[1]).abs() < 0.1, "{g:?} {p:?}");
        let s = parse("level:20:2, deep:5:2:0.3, goto:9:5000:5100, wall:4, rclick:1:45, skill:1:132").unwrap();
        assert_eq!(s[0].kind, Kind::Level { level: 2, deep: false });
        assert_eq!((s[1].kind, s[1].radius), (Kind::Level { level: 2, deep: true }, 0.3));
        assert_eq!(parse("hunt:12:2").unwrap()[0].kind, Kind::Hunt { level: 2 });
        assert_eq!((s[2].kind, s[3].kind, s[5].kind), (Kind::Goto { x: 5000, y: 5100 }, Kind::Wall, Kind::Skill { id: 132 }));
        // A tap clicks once, TAP_AT into the segment, on its act sub-tile
        let tap = parse("tap:2:5108:5027").unwrap()[0];
        assert_eq!(tap.kind, Kind::Tap { x: 5108, y: 5027 });
        assert!(!pose(tap, 0.1).0 && pose(tap, TAP_AT + 0.01).0 && !pose(tap, TAP_AT + 0.1).0);
        assert!(parse("tap:2:5108").is_err());
    }

    #[test]
    fn sweep_parses_validates_and_stays_in_viewport() {
        let script = parse("sweep:12, sweep:8:1.5:1.1").unwrap();
        assert_eq!(script.len(), 2);
        assert_eq!(script[0].kind, Kind::Sweep { px: 1.3, py: 0.9 });
        assert_eq!(script[1].kind, Kind::Sweep { px: 1.5, py: 1.1 });
        for seg in &script {
            assert!(!pose(*seg, 0.5).0, "sweep keeps the left button up");
        }
        for step in 0..=60 {
            let p = sweep_cursor([1920., 1080.], step as f32 * 0.2, 1.3, 0.9);
            assert!((0.0..=1920.0).contains(&p[0]) && (0.0..=1080.0).contains(&p[1]), "{p:?}");
        }
        for bad in ["sweep:4:0", "sweep:4:1.0:0", "sweep:4:-1.0:0.9", "sweep:4:1:1:1"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn steering_follows_the_route_and_finds_the_wall() {
        // A hold at 200 degrees put the cursor's ground point at (-7, +3) relative to the hero.
        assert!((screen_angle([-7., 3.]) - 201.8).rem_euclid(360.) < 0.1);
        assert_eq!(screen_angle([1., -1.]), 0.);
        assert_eq!(screen_angle([1., 1.]), 90.);
        let route = [[10, 10], [10, 14], [30, 14]];
        assert_eq!(carrot(&route, [10., 10.], CARROT), Some([14., 14.]));
        assert_eq!(carrot(&route[..2], [10., 10.], CARROT), Some([10., 14.]), "a short route: its end");
        assert_eq!(carrot(&route[..1], [10., 10.], CARROT), None);
        // a wall along x = 20, the hero at (12, 5): east is the nearest blocked direction
        let walkable = |c: [i32; 2]| Some(c[0] < 20);
        assert_eq!(nearest_wall(&walkable, [12., 5.]), Some([1., 0.]));
        assert_eq!(nearest_wall(&|_| Some(true), [12., 5.]), None);
        // the same wall blocks sight (0x3); water (0x1) lies along y = 15: a pond segment turns south
        let bits = |c: [i32; 2]| Some(if c[0] >= 20 { 0x3 } else if c[1] >= 15 { 0x1 } else { 0 });
        let open = |c: [i32; 2]| bits(c).map(|b| b & 0x1 == 0);
        assert_eq!(nearest_wall(&open, [12., 9.]).map(|d| d.map(f32::round)), Some([0., 1.]));
        assert_eq!(nearest_block(&open, &|c| low_block(&bits, c), [14., 6.]).map(|d| d.map(f32::round)), Some([0., 1.]));
        assert_eq!(nearest_block(&|c| Some(c[0] < 20), &|c| low_block(&|c| Some(if c[0] >= 20 { 0x3 } else { 0 }), c), [12., 5.]), None);
    }
}
