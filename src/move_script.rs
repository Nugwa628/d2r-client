//! An unattended run-key run for the C2S capture (`D2R_CLIENT_MOVE_SCRIPT=run`), off unless set.
//! A test driver only, beside the cast and gold scripts (`crate::cast_script`, `crate::gold_script`).
//!
//! Every step goes through the window's own actions (`Action::Move`, `Action::RunKey`, `Action::ApproachRun` +
//! `Action::InteractNpc`), so the movement lane and the approach module decide what is written. The driver decides
//! nothing from the server: each step logs one `movement_script script:` line with the commands the lane produced (or none)
//! and the confirmed position, and the capture judges the server's answers (0x0D / 0x15 / 0x96).
//!
//! Steps after the world is ready for [`READY_HOLD_MS`] (the gold script's readiness, `CastFeed::ready`):
//!
//! | step | action | expected |
//! |---|---|---|
//! | walk | a [`LEG`]-subtile walk east (Always Run off) | 0x01 |
//! | run key down | during the walk | 0x53 |
//! | run key up | mid-move | 0x54 |
//! | always-run leg | a leg west as the window sends it with Always Run on | 0x03 |
//! | run key down / up | during it, Always Run on | none, none (`MovementLane::run_key`) |
//! | walk again | Always Run off again, east | 0x01, then 0x53 / 0x54 on the key |
//! | run leg | a run leg west | 0x03 |
//! | npc | walk to the nearest town NPC more than [`NPC_MIN`] subtiles away | 0x02 (unit type 1), then 0x13 on arrival |
//! | leave | | 0x69 |
//!
//! Always Run is passed in the action fields as the window passes its Run Lock; the saved Always Run setting
//! (`move_input::always_run`) is never read or written by this script.
//!
//! `MovementLane::run_key` sends 0x53 only for WALK. In town the mode is TOWNWALK, so the key
//! steps log `none`. With `D2R_CLIENT_MOVE_SCRIPT=run-out` the script
//! first runs out of the town into the Blood Moor (level [`WALKOUT_LEVEL`]) along the window's route
//! (`cast_script::walk_facts` / `follow_route`, one 0x03 leg per [`WALKOUT_LEG_MS`]), then does the same steps
//! there, where the key steps write 0x53 / 0x54. The NPC step then finds no town NPC and logs so.
//!
//! `D2R_CLIENT_MOVE_SCRIPT_DUMP=<dir>` also writes a time strip of the presented world, one PNG every
//! [`DUMP_MS`] from the start until Leave, named by elapsed milliseconds (`t012250.png`).
//! Use the strip to compare monster and hireling motion frame by frame. Run it with
//! `D2R_CLIENT_MONSTER_ADMISSION=1` for each unit's assignment, held states and first image in the same log.
//! `D2R_CLIENT_MOVE_SCRIPT=stash` runs to each cell of [`STASH_CELLS`] around the live Bank (screen right
//! is +x / -y), then presses the Bank through the window's own `Action::OperateStash` and closes the panel if the
//! server opened it. Each press logs the town facts (the near-room set's answer, the room under the hero), the
//! binding's eligibility, the pickables and the movement commands the approach wrote; the server's reply is the
//! `0x77` (`D2R_PACKET_HEADERS=1`) and the open state logged at the close step.
//! Repeat the check for the nearest waypoint from [`WAYPOINT_CELLS`]. Run there, press it through
//! the window, log the pickables and whether 0x63 opened the menu, then close it.
//! `D2R_CLIENT_MOVE_SCRIPT=shrine` presses the nearest
//! waypoint, travels to `D2R_MOVE_TRAVEL_LEVEL` (default 3, the Cold Plains), then hunts a live unused shrine
//! ([`Move::ShrineHunt`]: run toward the nearest one and press it in reach, else explore toward the revealed room
//! of the level farthest from where the hunt began). The strip (`D2R_CLIENT_MOVE_SCRIPT_DUMP`, every mode) takes
//! one frame every [`SHRINE_STRIP_MS`] for [`SHRINE_HOLD_MS`] after the press (icon, candles, player
//! overlay), then the script leaves.

use crate::casts::CastFeed;
mod imp_watch;
mod waypoint_progress;

pub const ENV: &str = "D2R_CLIENT_MOVE_SCRIPT";
/// The time strip folder (module notes).
pub const DUMP_ENV: &str = "D2R_CLIENT_MOVE_SCRIPT_DUMP";
/// One strip frame per this many ms (AUTHORED test cadence, 4 per second).
pub const DUMP_MS: u64 = 250;
/// `D2R_CLIENT_MOVE_SCRIPT_DUMP_MS=<ms>` overrides [`DUMP_MS`]. Use 66 for about 15 fps.
fn dump_ms() -> u64 {
    static MS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("D2R_CLIENT_MOVE_SCRIPT_DUMP_MS").ok().and_then(|v| v.trim().parse().ok()).filter(|&ms| ms > 0).unwrap_or(DUMP_MS)
    })
}
const READY_HOLD_MS: u64 = 3000;
const READY_TIMEOUT_MS: u64 = 300_000;
/// Subtiles of one leg.
pub const LEG: i32 = 15;
/// From a leg to the key down, and from the key down to the key up (the leg lasts about 2.5 s walking).
const KEY_MS: u64 = 600;
/// From the last key to the next leg.
const NEXT_LEG_MS: u64 = 1500;
/// The NPC step: only an NPC farther than this is approached (the press at 4 or less interacts at once).
pub const NPC_MIN: i32 = 6;
/// From the NPC press to the leave (the walk there and the queued interaction).
const NPC_MS: u64 = 5000;
/// `run-out`: the level to reach first (Blood Moor), one route leg per this, and the limit before Leave.
pub const WALKOUT_LEVEL: u16 = 2;
const WALKOUT_LEG_MS: u64 = 1000;
const WALKOUT_TIMEOUT_MS: u64 = 60_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Move {
    /// A leg of `dx` subtiles; `run`: the window's run state (Always Run or the Run key).
    Leg { dx: i32, run: bool },
    Key { down: bool, always_run: bool },
    /// Walk (`run` false) to the nearest town NPC.
    Npc { run: bool },
    /// `run-out`: one run leg of the route out of the town.
    WalkOut,
    /// `stash`: run to the Bank's subtile plus (dx, dy).
    StashGo { dx: i32, dy: i32 },
    /// `stash`: press the live Bank (window's own press).
    StashPress,
    /// `stash`: close the Bank panel if the server opened it.
    StashClose,
    /// `stash`: run to the nearest live waypoint's subtile plus (dx, dy).
    WaypointGo { dx: i32, dy: i32 },
    /// `stash`: press that waypoint (window's own press).
    WaypointPress,
    /// drharro test driver (`D2R_MOVE_ROUTE`): follow the client's route toward the route origin (the first
    /// confirmed position this step saw) plus (dx, dy) subtiles; no waypoint needed.
    GoFrom { dx: i32, dy: i32 },
    /// `swap` selects the other confirmed weapon set through the window's SwapWeapons action.
    SwapSet,
    /// `camp` casts the right skill on the ground at (dx, dy) from the hero via `Action::PointerCast`.
    CastRight { dx: i32, dy: i32 },
    /// drharro test driver (`camp`): the walk-out toward the Blood Moor until the room under the hero
    /// (`casts::hero_in_town`) is no town room, then the next step.
    WalkOutHero,
    /// `act4` travels to `level` from the open waypoint menu (`WaypointTravel`, 0x49).
    WaypointTravel { level: u16 },
    /// `act4`: log the level, the confirmed position and the town state.
    Report,
    /// `stash`: close the waypoint menu if the server opened it.
    WaypointClose,
    /// `shrine`: one hunt step toward the nearest live unused shrine, or its press in reach (module notes).
    ShrineHunt,
    /// Select `skill` on the right through the window's SelectSkill action. An aura sets its state on the hero.
    SelectRight { skill: u16 },
    /// `rows`: the scripted hover (`ObjectInput::set_script`) on the nearest waypoint (`on`), or cleared.
    WaypointHover { on: bool },
    /// `rows`: a frame after the UI pass (`NN-<step>-ui.png`, `frame_dump`), so labels, menus and the minimap show.
    Shot,
    /// imp-live-client 1212 (test driver): toggle the in-window recorder (`ui::recorder::SCRIPT_TOGGLE`, as the
    /// hand's `rec` segment does), so a route records its own wall-clock video with sound.
    Rec,
    /// `rows`: wait (the step repeats) until the world is ready on `level`.
    AwaitLevel { level: u16 },
    /// `rows`: wait (the step repeats) until the server opened the waypoint menu (0x63).
    AwaitWaypointMenu,
    /// `vendor`: follow the client's route toward the identified town NPC of monstats row `class` until the hero
    /// stands within [`VENDOR_NEAR`] sub-tiles (repeats every [`AWAIT_RETRY_MS`]).
    VendorGo { class: u16 },
    /// `vendor`: interact with the identified town NPC of monstats row `class` (the window's own InteractNpc).
    VendorTalk { class: u16 },
    /// `vendor`: wait (the step repeats) for the NPC menu (server 0x27).
    VendorMenu,
    /// `vendor`: choose the open menu's store row (Trade/Repair, else Trade): the window's NpcMenuChoose (0x38).
    VendorChoose,
    /// town-services: choose the open menu's act travel row (Go East / Go West, Sail East / Sail West, Travel to
    /// Harrogath) as the window's NpcMenuChoose does.
    NpcTravel,
    /// `vendor`: wait (the step repeats) for the store's stock (server 0x9C); remembers the bag.
    VendorStore,
    /// `vendor`: buy the cheapest computed-price stock item the gold covers (the Buy dialog's Yes: 0x32).
    VendorBuy,
    /// `vendor`: sell the bag item the buy added, else the first bag item (Ctrl + click: 0x33).
    VendorSell,
    /// `vendor`: the smith's Repair All (0x35).
    VendorRepairAll,
    /// Choose the open menu's Gamble row (0x38 mode 2).
    VendorGamble,
    /// [`Self::VendorBuy`] as a right click (the quick buy, no Buy dialog).
    VendorBuyQuick,
    /// The gamble Refresh (close and reopen the gamble store).
    GambleRefresh,
    /// `vendor`: close the store (0x30).
    VendorClose,
    /// Open the Talk submenu on the open NPC menu.
    NpcTalkOpen,
    /// Choose Introduction (`gossip=false`) or Gossip (`gossip=true`) on the open NPC menu.
    NpcTalkRow { gossip: bool },
    /// Dismiss the open NPC Talk subtitle box.
    NpcTalkDone,
    /// Cancel/close the open NPC menu (0x30).
    NpcMenuCancel,
    /// Approach, hover, and press nearest closed door (`0`), container (`1`), or warp (`2`).
    DungeonInteract { kind: u8 },
    /// Navigate and interact in boss chambers and the Arcane Sanctuary.
    /// `action`: 0 = select Teleport (54) on right hand, 1 = hover quest/portal object (`target` rec or any),
    /// 2 = hover+press quest/portal object, 3 = teleport/route to plan object record `target` (or boss room center),
    /// 4 = teleport/route to exit warp leading to level `target` and enter it, 5 = advance into boss chamber center,
    /// 6 = route to the current town's Waypoint from `MapPlan` (self-recovering from any act town).
    BossNav { target: u16, action: u8 },
    /// Toggle the automap as the Tab / M key does (`crate::ui::automap::SCRIPT_TOGGLE`).
    AutomapToggle,
    /// gate (release gate route, `steps`): walk `dx, dy` subtiles from the hero's confirmed position along the
    /// client's route (walk, not run), so the hero stops and stands between legs (the drift check needs the stops).
    Walk { dx: i32, dy: i32 },
    /// gate: toggle panels as their hotkeys do (bit 0 Character, bit 1 Inventory, bit 2 Skill Tree; bit 3 is Esc, bit 4 the scripted unit hover), taken by the
    /// next drawn window frame ([`PANEL_TOGGLE`]).
    Panel { mask: u8 },
    /// gate: report the bag item the last `BossNav { action: 7 }` dropped (the server's ground packet, its item
    /// action and whether the drop clip is armed, `fresh_drop`), then pick it up again so the route keeps the item.
    DropCheck,
    /// gate: report whether the server answered the last container press (`BossNav { action: 8 }`) with an
    /// operate (the container's mode left 0).
    ChestCheck,
    /// gate: run to the act subtile `x, y` (the client's route); done within 2 subtiles, or when the hero makes no
    /// progress for [`APPROACH_STALL_MS`] (logged as stopped). Depth frames at fixed spots (Pandemonium Fortress).
    WalkTo { x: u16, y: u16 },
    /// Test driver: run toward the nearest living monster whose monstats id contains `kind` (`Hunt siegebeast 6`);
    /// done within `dist` subtiles, when none is known, or when the hero makes no progress for
    /// [`APPROACH_STALL_MS`].
    Hunt { kind: &'static str, dist: u16 },
    /// Recorder only. Arm a bounded search for an imp riding a siege beast.
    ArmImpWatch,
    /// gate: run into the nearest roof-fade INSIDE box within `reach` subtiles not entered yet in this session (huts,
    /// tents, houses: the window's `CastFeed::roof_boxes`, published under `D2R_CLIENT_CAST_SCRIPT_ROOF_TOUR`);
    /// entered when the environment reports the box INSIDE. `Roof` alone: [`ROOF_REACH`]; `Roof 700` (the gate's Rogue
    /// steps) reaches the Act I cottages in the Blood Moor outside the camp's palisade.
    Roof { reach: u16 },
    /// gate: run back to where the scenario's first [`Move::Roof`] step started (the way to the waypoint).
    RoofHome,
    /// gate: run to the live Bank plus `dx, dy` along the client's route (around torch stands and walls; `StashGo`
    /// is one straight move); done within 2 subtiles, or stopped after no progress for [`APPROACH_STALL_MS`].
    StashWalk { dx: i32, dy: i32 },
    /// gate: open the nearest unopened container: a live one in AOI (pressed within 6 subtiles, else run to it),
    /// else run toward the nearest map-plan chest preset until one is live. [`Move::ChestCheck`] reports the
    /// server's answer.
    Chest,
    /// gate: run to the last [`Move::Roof`] box centre plus `dx, dy` (behind or in front of the building).
    RoofWalk { dx: i32, dy: i32 },
    /// One item, stash, Cube or belt case through the window's own actions (`crate::item_parity`).
    ItemParity(crate::item_parity::ItemOp),
    /// The quest UI as a player uses it, taken by the next drawn window frame ([`QUEST_UI`]): bit
    /// [`QUEST_LOG`] the Quest Log hotkey, [`QUEST_ALERT`] a click on the HUD quest button, [`QUEST_ADVANCE`]
    /// a free click while an NPC quest speech is shown. Every bit also logs the panel's state after that frame.
    QuestUi { what: u8 },
    /// Log the confirmed quest state (the player's record of this difficulty, the 0x52 status list, the
    /// game flags, the level and the act).
    QuestReport,
    /// Choose the open NPC menu's row `MenuEntry::ALL[entry]` (the window's own NpcMenuChoose); logged and
    /// skipped when the menu does not offer it.
    NpcChoose { entry: u8 },
    /// travel (`crate::travel`): log the verdict of the travel case named by the step (its scenario): the level
    /// is `want`, the landing beside the object of `kind` (0 the waypoint, 1 the warp back to `from`, 2 a portal, 3
    /// none), no movement command since the arrival that no step wrote, the waypoint menu closed.
    TravelCheck { want: u16, from: u16, kind: u8 },
    /// travel: open the nearest waypoint's menu if it is not open, then log the panel's states per act.
    WaypointCheck,
    /// travel: cast a Town Portal (the tome, else a scroll from the belt or the bag) and wait for the portal object.
    TownPortal,
    /// travel: arm the window's input script (`D2R_HAND` verbs) now, as a player's queued input.
    Hand { script: &'static str },
    /// Shift-buy the stock item with the given items-table `code`. Scrolls fill a matching carried
    /// tome as far as the gold allows. Skip the purchase if every matching tome is full.
    BuyFill { code: &'static str },
    /// Toggle a confirmed Chronicle cosmetic reward (`unique`, `set`, or `runeword`) on or off.
    ChronicleReward { kind: u8, enabled: bool },
    Leave,
}

/// Test driver: the MonPreset place name of a town NPC's monstats row, for `NpcGo` while the NPC is out
/// of view (installed MonStats.txt Id = MonPreset.txt Place).
pub fn npc_preset(class: u16) -> Option<&'static str> {
    Some(match class {
        // The gamble NPC of Act I
        147 => "gheed",
        148 => "akara",
        150 => "kashya",
        154 => "charsi",
        155 => "warriv1",
        175 => "warriv2",
        // The scroll sellers of Acts II to V (installed MonPreset.txt Act 2 `drognan`, Act 3 `ormus`,
        // Act 4 `jamella`, Act 5 `malah`), so the tome refill walks to them while they are out of view.
        177 => "drognan",
        210 => "meshif1",
        244 => "cain2",
        255 => "ormus",
        264 => "meshif2",
        367 => "tyrael2",
        405 => "jamella",
        513 => "malah",
        _ => return None,
    })
}

/// travel: class 0 of `NpcGo` / `NpcTalk` is the scroll seller of the town level the hero stands in (Akara,
/// Drognan, Ormus, Jamella, Malah); any other class, or class 0 outside a town, is itself.
pub fn scroll_vendor(class: u16, level: Option<u16>) -> u16 {
    match (class, level) {
        (0, Some(1)) => 148,
        (0, Some(40)) => 177,
        (0, Some(75)) => 255,
        (0, Some(103)) => 405,
        (0, Some(109)) => 513,
        _ => class,
    }
}

/// The scripted quest UI inputs ([`Move::QuestUi`]), taken by the next drawn window frame.
pub static QUEST_UI: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub const QUEST_LOG: u8 = 1;
pub const QUEST_ALERT: u8 = 2;
pub const QUEST_ADVANCE: u8 = 4;
/// Set with every [`QUEST_UI`] input: the window logs the Quest Log state of the next frame it draws.
pub const QUEST_REPORT: u8 = 8;

/// gate: the route file of the `steps` move script (module notes of [`parse_steps`]).
/// gate: the release gate route for `D2R_MOVE_BOSS_AUDIT=gate` (generated by `scripts/release_gate.py route`).
pub const GATE_ROUTE: &str = include_str!("gate_route.txt");
pub const STEPS_ENV: &str = "D2R_MOVE_STEPS";
/// gate: the scripted panel hotkeys ([`Move::Panel`]), taken by the next drawn window frame.
pub static PANEL_TOGGLE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
pub const PANEL_CHARACTER: u8 = 1;
pub const PANEL_INVENTORY: u8 = 2;
pub const PANEL_SKILLS: u8 = 4;
/// The scripted Esc: every open panel and talk scroll closes (`window::close_panels`).
pub const PANEL_CLOSE: u8 = 8;
/// Test driver: toggles the scripted unit hover ([`SCRIPT_UNIT_HOVER`]).
pub const PANEL_UNIT_HOVER: u8 = 16;
/// Test driver: while set, the hover highlight takes the frontmost drawn living selectable unit when the cursor hovers
/// no unit (`world_pointer::scripted_unit`).
pub static SCRIPT_UNIT_HOVER: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// gate: an approach ([`Move::WalkTo`], [`Move::Roof`], [`Move::RoofWalk`]) that has not come
/// closer for this long stops where it is (logged), so an unreachable spot costs seconds, not the step timeout.
pub const APPROACH_STALL_MS: u64 = 5000;
/// gate: a roof box farther than this (tiles, Chebyshev) from the hero is not walked to.
pub const ROOF_REACH: i32 = 120;

/// gate-kurast 1210: the in-town waypoint walk of `BossNav` action 6 is an approach (`play::town_wp_walk`).
/// `D2R_GATE_WPWALK=0`: the former `follow_route` legs with the 35-tick cap.
pub fn town_wp_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GATE_WPWALK").map_or(true, |v| v.trim() != "0"))
}

/// gate: route steps that bring the hero to a scenario; when one times out, the rest of its scenario is skipped.
const TRAVEL_STEPS: [&str; 5] = ["wpnav", "wpmenu", "travel", "arrive", "enter"];

/// gate: how many steps from `from` on still belong to scenario `sc` (named `<sc>.<step>`).
fn skip_scenario(steps: &[(&'static str, u64, Move)], from: usize, sc: &str) -> usize {
    steps.iter().skip(from).take_while(|(n, _, _)| n.split_once('.').is_some_and(|(s, _)| s == sc)).count()
}

/// gate: one leg of a gate route text: the lines after `# leg <leg>` up to the next `# leg` marker (lines before
/// the first marker belong to every leg). `None`: the whole text.
pub fn gate_leg(text: &str, leg: Option<&str>) -> String {
    let Some(want) = leg else { return text.to_string() };
    let mut cur: Option<String> = None;
    let mut out = String::new();
    for line in text.lines() {
        if let Some(rest) = line.trim().strip_prefix("# leg ") {
            cur = Some(rest.trim().to_string());
            continue;
        }
        if cur.as_deref().is_none_or(|c| c == want) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// gate: `D2R_MOVE_STEP_TIMEOUT_MS=<ms>`: a repeating step (an await, an approach) that keeps repeating this long
/// is given up and the route continues with the next step (logged), so one stuck wait does not end the whole gate route.
fn step_timeout_ms() -> Option<u64> {
    std::env::var("D2R_MOVE_STEP_TIMEOUT_MS").ok().and_then(|v| v.trim().parse().ok()).filter(|&ms| ms > 0)
}

/// gate (release gate, `scripts/release_gate.py`): a route as text, one step per line,
/// `<name> <delay_ms> <Step> [args...]` (`#` starts a comment). The delay is the wait after the previous step, as in the
/// built-in routes. Steps: `Leg dx run`, `Walk dx dy`, `GoFrom dx dy`, `WaypointGo dx dy`, `WaypointPress`,
/// `AwaitWaypointMenu`, `WaypointTravel level`, `WaypointClose`, `AwaitLevel level`, `BossNav target action`, `Shot`,
/// `Rec` (toggle the in-window recorder), `Report`, `StashGo dx dy`, `StashPress`, `StashClose`, `Automap`, `DungeonInteract kind`, `SelectRight skill`,
/// `Panel mask`, `DropCheck`, `ChestCheck`, `WalkTo x y`, `Roof`, `RoofWalk dx dy`, `ShrineHunt`, `Npc run`, `WalkOut`
/// (out of the town until the room under the hero is no town room), `NpcGo class`, `NpcTalk class`, `NpcMenu`,
/// `NpcCancel`, `NpcTravel`, `Item op [args]` (`crate::item_parity`), `TravelCheck want from kind`, `WaypointCheck`,
/// `TownPortal`, `Hand <input script>`, `NpcTrade`, `NpcStore`, `NpcClose`, `BuyFill code`, `Leave`. quests:
/// `NpcChoose <MenuEntry>` (a row the window draws), `QuestLog` (the hotkey), `QuestAlert` (the HUD quest button, if
/// drawn), `QuestAdvance` (a free click on the shown quest speech), `QuestShow` (log the Quest Log only), `QuestReport`
/// (the confirmed quest state). Recorder: `ArmImpWatch watch_label cleanup_label` immediately after `Rec`,
/// then the search and a fixed passive suffix (see `imp_watch`).
pub fn parse_steps(text: &str) -> Result<Vec<(&'static str, u64, Move)>, String> {
    use Move::*;
    let mut out = Vec::new();
    let mut arm = None;
    for (n, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let f: Vec<&str> = line.split_whitespace().collect();
        let bad = |what: &str| format!("line {}: {what}: {raw:?}", n + 1);
        if f.len() < 3 {
            return Err(bad("expected <name> <delay_ms> <Step>"));
        }
        let delay: u64 = f[1].parse().map_err(|_| bad("delay"))?;
        let args = &f[3..];
        let int = |i: usize| -> Result<i32, String> { args.get(i).ok_or_else(|| bad("missing argument"))?.parse().map_err(|_| bad("argument")) };
        let u16a = |i: usize| -> Result<u16, String> { u16::try_from(int(i)?).map_err(|_| bad("argument range")) };
        let u8a = |i: usize| -> Result<u8, String> { u8::try_from(int(i)?).map_err(|_| bad("argument range")) };
        let want = |k: usize| if args.len() == k { Ok(()) } else { Err(bad(&format!("{} takes {k} arguments", f[2]))) };
        let step = match f[2] {
            "Leg" => { want(2)?; Leg { dx: int(0)?, run: int(1)? != 0 } }
            "Walk" => { want(2)?; Walk { dx: int(0)?, dy: int(1)? } }
            "GoFrom" => { want(2)?; GoFrom { dx: int(0)?, dy: int(1)? } }
            "WaypointGo" => { want(2)?; WaypointGo { dx: int(0)?, dy: int(1)? } }
            "WaypointPress" => { want(0)?; WaypointPress }
            "AwaitWaypointMenu" => { want(0)?; AwaitWaypointMenu }
            "WaypointTravel" => { want(1)?; WaypointTravel { level: u16a(0)? } }
            "WaypointClose" => { want(0)?; WaypointClose }
            "AwaitLevel" => { want(1)?; AwaitLevel { level: u16a(0)? } }
            "BossNav" => { want(2)?; BossNav { target: u16a(0)?, action: u8a(1)? } }
            "Shot" => { want(0)?; Shot }
            "Rec" => { want(0)?; Rec }
            "ArmImpWatch" => {
                want(2)?;
                if arm.replace((out.len(), args[0], args[1])).is_some() {
                    return Err(bad("only one ArmImpWatch is allowed"));
                }
                ArmImpWatch
            }
            "Report" => { want(0)?; Report }
            "StashGo" => { want(2)?; StashGo { dx: int(0)?, dy: int(1)? } }
            "StashPress" => { want(0)?; StashPress }
            "StashClose" => { want(0)?; StashClose }
            "Automap" => { want(0)?; AutomapToggle }
            "DungeonInteract" => { want(1)?; DungeonInteract { kind: u8a(0)? } }
            "SelectRight" => { want(1)?; SelectRight { skill: u16a(0)? } }
            "CastRight" => { want(2)?; CastRight { dx: int(0)?, dy: int(1)? } }
            "Panel" => { want(1)?; Panel { mask: u8a(0)? } }
            "DropCheck" => { want(0)?; DropCheck }
            "ChestCheck" => { want(0)?; ChestCheck }
            "WalkTo" => { want(2)?; WalkTo { x: u16a(0)?, y: u16a(1)? } }
            "Hunt" => {
                want(2)?;
                Hunt { kind: Box::leak(args[0].to_string().into_boxed_str()), dist: u16a(1)? }
            }
            "Roof" => match args.len() {
                0 => Roof { reach: ROOF_REACH as u16 },
                1 => Roof { reach: u16a(0)? },
                _ => return Err(bad("Roof takes 0 or 1 arguments")),
            },
            "RoofHome" => { want(0)?; RoofHome }
            "StashWalk" => { want(2)?; StashWalk { dx: int(0)?, dy: int(1)? } }
            "Chest" => { want(0)?; Chest }
            "RoofWalk" => { want(2)?; RoofWalk { dx: int(0)?, dy: int(1)? } }
            "ShrineHunt" => { want(0)?; ShrineHunt }
            "Npc" => { want(1)?; Npc { run: int(0)? != 0 } }
            "NpcChoose" => {
                want(1)?;
                let entry = d2_gs::npc_menu::MenuEntry::ALL.iter().position(|e| format!("{e:?}") == args[0])
                    .ok_or_else(|| bad("unknown menu entry"))?;
                NpcChoose { entry: entry as u8 }
            }
            "QuestLog" => { want(0)?; QuestUi { what: QUEST_LOG } }
            "QuestAlert" => { want(0)?; QuestUi { what: QUEST_ALERT } }
            "QuestAdvance" => { want(0)?; QuestUi { what: QUEST_ADVANCE } }
            "QuestShow" => { want(0)?; QuestUi { what: 0 } }
            "QuestReport" => { want(0)?; QuestReport }
            "Leave" => { want(0)?; Leave }
            "WalkOut" => { want(0)?; WalkOutHero }
            "NpcGo" => { want(1)?; VendorGo { class: u16a(0)? } }
            "NpcTalk" => { want(1)?; VendorTalk { class: u16a(0)? } }
            "NpcMenu" => { want(0)?; VendorMenu }
            "NpcCancel" => { want(0)?; NpcMenuCancel }
            "NpcTravel" => { want(0)?; NpcTravel }
            "VendorGo" => { want(1)?; VendorGo { class: u16a(0)? } }
            "VendorTalk" => { want(1)?; VendorTalk { class: u16a(0)? } }
            "VendorMenu" => { want(0)?; VendorMenu }
            "VendorChoose" => { want(0)?; VendorChoose }
            "VendorStore" => { want(0)?; VendorStore }
            "VendorBuy" => { want(0)?; VendorBuy }
            "VendorSell" => { want(0)?; VendorSell }
            "VendorClose" => { want(0)?; VendorClose }
            "VendorRepairAll" => { want(0)?; VendorRepairAll }
            "VendorGamble" => { want(0)?; VendorGamble }
            "VendorBuyQuick" => { want(0)?; VendorBuyQuick }
            "GambleRefresh" => { want(0)?; GambleRefresh }
            "Item" => ItemParity(crate::item_parity::ItemOp::parse(args).map_err(|e| bad(&e))?),
            "TravelCheck" => { want(3)?; TravelCheck { want: u16a(0)?, from: u16a(1)?, kind: u8a(2)? } }
            "WaypointCheck" => { want(0)?; WaypointCheck }
            "TownPortal" => { want(0)?; TownPortal }
            "NpcTrade" => { want(0)?; VendorChoose }
            "NpcStore" => { want(0)?; VendorStore }
            "NpcClose" => { want(0)?; VendorClose }
            "BuyFill" => { want(1)?; BuyFill { code: Box::leak(args[0].to_string().into_boxed_str()) } }
            "ChronicleReward" => {
                want(2)?;
                let kind = match args[0].to_ascii_lowercase().as_str() {
                    "unique" | "0" => 0,
                    "set" | "1" => 1,
                    "runeword" | "portal" | "2" => 2,
                    _ => return Err(bad("ChronicleReward kind must be unique, set, or runeword")),
                };
                let enabled = match args[1].to_ascii_lowercase().as_str() {
                    "on" | "1" | "true" => true,
                    "off" | "0" | "false" => false,
                    _ => return Err(bad("ChronicleReward state must be on or off")),
                };
                ChronicleReward { kind, enabled }
            }
            "Hand" => {
                if args.is_empty() {
                    return Err(bad("Hand takes the input script"));
                }
                Hand { script: Box::leak(args.join(" ").into_boxed_str()) }
            }
            other => return Err(bad(&format!("unknown step {other}"))),
        };
        let name: &'static str = Box::leak(f[0].to_string().into_boxed_str());
        out.push((name, delay, step));
    }
    if out.is_empty() {
        return Err("no steps".into());
    }
    if out.last().map(|s| s.2) != Some(Move::Leave) {
        out.push(("leave", 500, Move::Leave));
    }
    if let Some((at, watch, cleanup)) = arm {
        imp_watch::validate(&out, at, watch, cleanup)?;
    }
    Ok(out)
}

/// Frame interval (about 15 fps) and hold time after pressing a shrine.
pub const SHRINE_STRIP_MS: u64 = 66;
pub const SHRINE_HOLD_MS: u64 = 3500;
/// `D2R_MOVE_SHRINE_HOLD_MS=<ms>` overrides [`SHRINE_HOLD_MS`].
pub fn shrine_hold_ms() -> u64 {
    std::env::var("D2R_MOVE_SHRINE_HOLD_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(SHRINE_HOLD_MS)
}
/// drharro test driver: `D2R_MOVE_SHRINE_WALK=1`: after [`SHRINE_WALK_AFTER_MS`] past the press, each
/// hunt step walks one leg of [`SHRINE_WALK_LEG`] subtiles, alternately along X and Y (a zig-zag route, so the
/// hero's facing turns while the shrine state overlay is held).
pub fn shrine_walk() -> bool {
    std::env::var("D2R_MOVE_SHRINE_WALK").is_ok_and(|v| v.trim() == "1")
}
pub const SHRINE_WALK_AFTER_MS: u64 = 1500;
/// drharro test driver: the waypoint offsets of `D2R_MOVE_ROUTE` (`"dx,dy;dx,dy"`, subtiles), if set.
pub fn route() -> Option<Vec<(i32, i32)>> {
    let v = std::env::var("D2R_MOVE_ROUTE").ok()?;
    let legs: Vec<(i32, i32)> = v.split(';').filter_map(|leg| {
        let (x, y) = leg.split_once(',')?;
        Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
    }).collect();
    (!legs.is_empty()).then_some(legs)
}
/// The wait after each route leg (the run plus a report).
pub const ROUTE_LEG_MS: u64 = 3000;
/// drharro test driver: `D2R_MOVE_SHRINE_BUFF=1`: only the shrine types that carry a type overlay and give a
/// held state (shrines.txt codes 6 armor .. 15 experience, the rows of the viewer's `SHRINE_ICONS`) count as
/// targets; refilling, gem, portal, monster, exploding and poison shrines are passed by.
pub fn shrine_buff_only() -> bool {
    std::env::var("D2R_MOVE_SHRINE_BUFF").is_ok_and(|v| v.trim() == "1")
}
pub fn shrine_buff_type(interact_type: u8) -> bool {
    (6..=15).contains(&interact_type)
}
/// drharro test driver: an exploration target is skipped after this many hunt steps that stay within
/// [`HUNT_STALL_NEAR`] subtiles of one spot (the route toward it is blocked).
pub const HUNT_STALL_STEPS: u32 = 5;
pub const HUNT_STALL_NEAR: i32 = 24;
pub const SHRINE_WALK_LEG: i32 = 5;
/// drharro test driver: `D2R_MOVE_AURA=<skill>`: the `shrine` script selects this right skill first.
fn aura() -> Option<u16> {
    std::env::var("D2R_MOVE_AURA").ok().and_then(|v| v.trim().parse().ok())
}
/// `shrine`: a shrine within this (subtiles, Chebyshev) is pressed; the server walks the hero the rest.
pub const SHRINE_REACH: i32 = 10;
const SHRINE_HUNTS: usize = 40;

/// The steps in order, with the delay after the previous one and a name for the log.
const STEPS: [(&str, u64, Move); 12] = [
    ("walk", 0, Move::Leg { dx: LEG, run: false }),
    ("run key down", KEY_MS, Move::Key { down: true, always_run: false }),
    ("run key up", KEY_MS, Move::Key { down: false, always_run: false }),
    ("always-run leg", NEXT_LEG_MS, Move::Leg { dx: -LEG, run: true }),
    ("run key down (always run)", KEY_MS, Move::Key { down: true, always_run: true }),
    ("run key up (always run)", KEY_MS, Move::Key { down: false, always_run: true }),
    ("walk (always run off)", NEXT_LEG_MS, Move::Leg { dx: LEG, run: false }),
    ("run key down", KEY_MS, Move::Key { down: true, always_run: false }),
    ("run key up", KEY_MS, Move::Key { down: false, always_run: false }),
    ("run leg", NEXT_LEG_MS, Move::Leg { dx: -LEG, run: true }),
    ("npc", NEXT_LEG_MS + 500, Move::Npc { run: false }),
    ("leave", NPC_MS, Move::Leave),
];

/// `stash`: the cells around the Bank (name, dx, dy). Screen right is +x / -y (iso: screen x grows with x - y).
pub const STASH_CELLS: [(&str, i32, i32); 5] = [
    ("left", -2, 2),
    ("right", 2, -2),
    ("right-up (north)", 0, -3),
    ("right-down (east)", 3, 0),
    ("far right", 6, -6),
];
/// `stash`: the cells around the nearest waypoint (name, dx, dy); the first in reach, the second one to approach.
pub const WAYPOINT_CELLS: [(&str, i32, i32); 2] = [("waypoint near", 0, 4), ("waypoint far", -8, 2)];
/// `stash`: from the run to the press, and from the press to the close.
const STASH_GO_MS: u64 = 2000;
const STASH_PRESS_MS: u64 = 1200;

/// `swap` keeps the hero at the act start and issues a report
/// every [`SWAP_HOLD_MS`] / 4, then the weapon-set swap, three times (set 1, set 2, set 1 again), then Leave. The
/// frame strip shows the held items in one pose on each set.
pub const SWAP_HOLD_MS: u64 = 4000;
fn swap_steps() -> Vec<(&'static str, u64, Move)> {
    let mut v = Vec::new();
    for round in 0..3 {
        for _ in 0..4 {
            v.push(("stand", SWAP_HOLD_MS / 4, Move::Report));
        }
        if round < 2 {
            v.push(("swap", 200, Move::SwapSet));
        }
    }
    v.push(("leave", 800, Move::Leave));
    v
}

/// drharro test driver (`camp`): [`swap_steps`] without its Leave, then Fire Bolt (36) on the right
/// hand, a right press in the camp (the town gate refuses it), the walk-out until the room under the hero is no town
/// room, a right press there, reports, Leave.
fn camp_steps() -> Vec<(&'static str, u64, Move)> {
    let mut v = swap_steps();
    v.pop();
    v.push(("select fire bolt", 300, Move::SelectRight { skill: 36 }));
    v.push(("cast in town", 800, Move::CastRight { dx: 6, dy: 0 }));
    v.push(("after the town cast", 900, Move::Report));
    v.push(("walk out", 200, Move::WalkOutHero));
    v.push(("cast outside", 300, Move::CastRight { dx: 6, dy: 0 }));
    v.push(("after the cast", 700, Move::Report));
    v.push(("after the cast", 700, Move::Report));
    v.push(("leave", 600, Move::Leave));
    v
}

/// `stashbehind` cells (name, dx, dy) relative to the live Bank. Start at the front press cell, then try
/// the cells screen-up of the chest (smaller x and y, toward the cart), where retail does not let the hero stand.
pub const STASH_BEHIND_CELLS: [(&str, i32, i32); 5] = [
    ("front", 2, 2),
    ("behind", -1, -1),
    ("behind left", -1, 0),
    ("behind right", 0, -1),
    ("far behind", -2, -2),
];

/// `stashbehind`: for each [`STASH_BEHIND_CELLS`] cell a run, a report of the server position, and a Bank press
/// (its line dumps the stamped plan grid around the Bank); then Leave.
fn stash_behind_steps() -> Vec<(&'static str, u64, Move)> {
    let mut v = Vec::new();
    // Test driver: `D2R_MOVE_TRAVEL_LEVEL=<level>` first takes the town waypoint there (1: the Rogue
    // Encampment's Bank by the cart) and waits for the arrival.
    if let Some(level) = std::env::var("D2R_MOVE_TRAVEL_LEVEL").ok().and_then(|v| v.trim().parse().ok()) {
        v.extend(waypoint_steps().into_iter().take(4));
        v.push(("travel", STASH_PRESS_MS, Move::WaypointTravel { level }));
        for _ in 0..12 {
            v.push(("arrival", 1500, Move::Report));
        }
    }
    // Test driver: `D2R_MOVE_STASH_WALK_ONLY=<s>` walks to the first cell and holds there for <s> seconds without
    // operating the Bank, so the hand driver can press it through the window's pick path.
    if let Some(hold) = std::env::var("D2R_MOVE_STASH_WALK_ONLY").ok().and_then(|v| v.trim().parse::<u64>().ok()) {
        let &(name, dx, dy) = &STASH_BEHIND_CELLS[0];
        v.push((name, 0, Move::StashGo { dx, dy }));
        v.push((name, STASH_GO_MS, Move::StashGo { dx, dy }));
        for _ in 0..hold.div_ceil(3) {
            v.push(("hold", 3000, Move::Report));
        }
        v.push(("leave", 800, Move::Leave));
        return v;
    }
    for (i, &(name, dx, dy)) in STASH_BEHIND_CELLS.iter().enumerate() {
        v.push((name, if i == 0 { 0 } else { 600 }, Move::StashGo { dx, dy }));
        if i == 0 {
            v.push((name, STASH_GO_MS, Move::StashGo { dx, dy }));
        }
        v.push((name, STASH_GO_MS, Move::Report));
        v.push((name, 200, Move::Shot));
        v.push((name, 300, Move::StashPress));
        v.push((name, STASH_PRESS_MS, Move::StashClose));
    }
    v.push(("leave", 800, Move::Leave));
    v
}

/// `stash`: the steps for [`STASH_CELLS`], then Leave.
fn stash_steps() -> Vec<(&'static str, u64, Move)> {
    let mut v = Vec::new();
    for (i, &(name, dx, dy)) in STASH_CELLS.iter().enumerate() {
        v.push((name, if i == 0 { 0 } else { 600 }, Move::StashGo { dx, dy }));
        if i == 0 {
            // the first cell follows the run from the act's start point: a second request after the first leg
            v.push((name, STASH_GO_MS, Move::StashGo { dx, dy }));
        }
        v.push((name, STASH_GO_MS, Move::StashPress));
        v.push((name, STASH_PRESS_MS, Move::StashClose));
    }
    for &(name, dx, dy) in &WAYPOINT_CELLS {
        v.push((name, 600, Move::WaypointGo { dx, dy }));
        v.push((name, STASH_GO_MS, Move::WaypointPress));
        v.push((name, STASH_PRESS_MS, Move::WaypointClose));
    }
    v.push(("leave", 800, Move::Leave));
    v
}

/// `act4` follows the first waypoint cell's lead-in legs and press, travels to level 103 (the Pandemonium
/// Fortress), reports for 36 s (a reopen from Act I: the close and the open run about 30 s), then Leave.
fn act4_steps() -> Vec<(&'static str, u64, Move)> {
    let mut v: Vec<_> = waypoint_steps().into_iter().take(4).collect();
    // D2R_MOVE_TRAVEL_LEVEL: another destination (levels.txt Id; test driver only).
    let level = std::env::var("D2R_MOVE_TRAVEL_LEVEL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(103);
    v.push(("travel", STASH_PRESS_MS, Move::WaypointTravel { level }));
    // Walk onto the arrival waypoint without pressing, move away, then press. The waypoint
    // starts in Operating mode and becomes selectable on 0x0E Opened.
    // With `D2R_MOVE_ROUTE="dx,dy;dx,dy;..."`, run to each offset from the first confirmed
    // position after arrival, report after each leg, then leave.
    if let Some(route) = route() {
        for _ in 0..4 {
            v.push(("in act", 1500, Move::Report));
        }
        for (dx, dy) in route {
            v.push(("route", 200, Move::GoFrom { dx, dy }));
            for _ in 0..ROUTE_LEG_MS / 1000 {
                v.push(("route", 1000, Move::GoFrom { dx, dy }));
            }
            v.push(("route", 200, Move::Report));
        }
        v.push(("leave", 800, Move::Leave));
        return v;
    }
    for _ in 0..if level == 1 { 16 } else { 18 } {
        v.push(("in act 4", 1500, Move::Report));
    }
    {
        v.push(("onto the waypoint", 600, Move::WaypointGo { dx: 0, dy: 0 }));
        v.push(("onto the waypoint", STASH_GO_MS, Move::Report));
        v.push(("away from the waypoint", 200, Move::Leg { dx: 12, run: true }));
        v.push(("away from the waypoint", STASH_GO_MS, Move::Report));
        v.push(("press after the walk-in", 200, Move::WaypointPress));
        v.push(("press after the walk-in", STASH_PRESS_MS, Move::WaypointClose));
    }
    v.push(("leave", 800, Move::Leave));
    v
}

/// `shrine`: two lead-in legs to the first waypoint cell, its press, the travel, then hunt steps once a second (they
/// wait for the destination level themselves); the script leaves [`SHRINE_HOLD_MS`] after the press.
fn shrine_steps() -> Vec<(&'static str, u64, Move)> {
    let (name, dx, dy) = WAYPOINT_CELLS[0];
    let mut v: Vec<(&'static str, u64, Move)> = aura().map(|skill| ("aura", 0, Move::SelectRight { skill })).into_iter().collect();
    v.extend([
        (name, 0, Move::WaypointGo { dx, dy }),
        (name, 1500, Move::WaypointGo { dx, dy }),
        (name, 1500, Move::WaypointPress),
    ]);
    let level = std::env::var("D2R_MOVE_TRAVEL_LEVEL").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(3);
    v.push(("travel", STASH_PRESS_MS, Move::WaypointTravel { level }));
    for _ in 0..SHRINE_HUNTS {
        v.push(("shrine hunt", 1000, Move::ShrineHunt));
    }
    v.push(("leave", 800, Move::Leave));
    v
}

/// `rows` checks the Act I minimap, walking on and off the waypoint, hover and menu opening.
/// Travel through the Pandemonium Fortress and Harrogath, check the waypoint there, then hunt
/// a shrine in the Cold Plains. Each check has a `-ui` shot.
fn rows_steps() -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    let mut v = vec![
        ("a1-minimap", 300, Shot),
        ("a1 onto the waypoint", 0, WaypointGo { dx: 0, dy: 0 }),
        ("a1 onto the waypoint", 1500, WaypointGo { dx: 0, dy: 0 }),
        ("a1 on the waypoint", 1500, Report),
        ("a1-on-waypoint", 0, Shot),
        ("a1 walk away", 100, WaypointGo { dx: 6, dy: 6 }),
        ("a1 walked away", 1200, Report),
        ("a1 hover", 100, WaypointHover { on: true }),
        ("a1-hover", 400, Shot),
        ("a1 press", 100, WaypointPress),
        ("a1 menu", 300, AwaitWaypointMenu),
        ("a1-menu", 300, Shot),
        ("a1 hover off", 0, WaypointHover { on: false }),
        ("travel 103", 100, WaypointTravel { level: 103 }),
        ("a4 arrival", 300, AwaitLevel { level: 103 }),
        ("a4 arrival", 0, Report),
        ("a4-arrival", 800, Shot),
        ("a4 press", 700, WaypointPress),
        ("a4 menu", 300, AwaitWaypointMenu),
        ("a4-menu", 300, Shot),
        ("travel 109", 100, WaypointTravel { level: 109 }),
        ("a5 arrival", 300, AwaitLevel { level: 109 }),
        ("a5 arrival", 0, Report),
        ("a5-arrival", 800, Shot),
        ("a5 walk away", 100, WaypointGo { dx: 6, dy: 6 }),
        ("a5 walked away", 1200, Report),
        ("a5 hover", 100, WaypointHover { on: true }),
        ("a5-hover", 400, Shot),
        ("a5 press", 100, WaypointPress),
        ("a5 menu", 300, AwaitWaypointMenu),
        ("a5-menu", 300, Shot),
        ("a5 hover off", 0, WaypointHover { on: false }),
        ("travel 3", 100, WaypointTravel { level: 3 }),
        // Wait for the Cold Plains to draw before pressing the shrine so the strip includes its overlay.
        ("cold plains arrival", 300, AwaitLevel { level: 3 }),
    ];
    for _ in 0..ROWS_HUNTS {
        v.push(("shrine hunt", 1000, ShrineHunt));
    }
    v.push(("leave", 800, Leave));
    v
}
const ROWS_HUNTS: usize = 24;

/// `depth` begins in Act IV (the hero
/// stands right behind a Pandemonium gargoyle brazier). Shots behind and in front of the brazier and beside the
/// arcade pillars, then the waypoint to Harrogath, Lut Gholein and the Rogue Encampment with shots behind and in
/// front of the Bank (an object) and beside the town walls and tents (`D2R_MOVE_DEPTH_WALLS="dx,dy;..."`
/// waypoint offsets, default below). Screen up (behind) is -x / -y.
fn depth_steps() -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    // `D2R_MOVE_DEPTH_SECTIONS="a4,a5,a2,a1,frigid"` (default all, in this order): which parts run; `to103` alone
    // only travels to the Pandemonium Fortress. The arrival
    // waits are timed (`AwaitLevel` saw level None after a waypoint travel to the Frigid Highlands).
    let sections: Vec<String> = std::env::var("D2R_MOVE_DEPTH_SECTIONS").ok()
        .map(|v| v.split(',').map(|x| x.trim().to_owned()).filter(|x| !x.is_empty()).collect())
        .unwrap_or_else(|| ["a4", "a5", "a2", "a1", "frigid"].map(String::from).to_vec());
    let on = |k: &str| sections.iter().any(|s| s == k);
    if on("to103") {
        // Travel only: the next join starts in the Pandemonium Fortress (the `a4` section's start point).
        return vec![
            ("start", 300, Report),
            ("wp nav", 200, BossNav { target: 0, action: 6 }),
            ("wp press", 400, WaypointPress),
            ("wp menu", 300, AwaitWaypointMenu),
            ("wp travel", 100, WaypointTravel { level: 103 }),
            ("arrival", 4000, Report),
            ("a4-arrival", 3000, Shot),
            ("leave", 800, Leave),
        ];
    }
    const NAMES: [&str; 6] = ["wall-1", "wall-2", "wall-3", "wall-4", "wall-5", "wall-6"];
    let walls: Vec<(i32, i32)> = std::env::var("D2R_MOVE_DEPTH_WALLS").ok()
        .map(|v| v.split(';').filter_map(|l| { let (x, y) = l.split_once(',')?; Some((x.trim().parse().ok()?, y.trim().parse().ok()?)) }).collect())
        .unwrap_or_else(|| vec![(-12, -4), (-4, -12), (10, -10), (-10, 10)]);
    let go = |v: &mut Vec<(&'static str, u64, Move)>, name: &'static str, m: Move| {
        v.push((name, 200, m));
        v.push((name, 1500, m));
        v.push((name, 1500, m));
        v.push((name, 1500, Report));
    };
    let travel = |v: &mut Vec<(&'static str, u64, Move)>, level: u16, arrival: &'static str| {
        v.push(("wp nav", 200, BossNav { target: 0, action: 6 }));
        v.push(("wp press", 400, WaypointPress));
        v.push(("wp menu", 300, AwaitWaypointMenu));
        v.push(("wp travel", 100, WaypointTravel { level }));
        v.push(("arrival", 4000, Report));
        v.push(("arrival", 4000, Report));
        v.push((arrival, 1500, Shot));
    };
    let mut v = vec![("start", 300, Report)];
    // Check camp fog after settling at the Rogue Encampment start and at several nearby positions.
    // `D2R_MOVE_DEPTH_CAMP="dx,dy;..."` (subtiles from the start, default below).
    if on("camp") {
        v.push(("camp settle", 4000, Report));
        v.push(("camp-start", 0, Shot));
        v.push(("camp settle", 3000, Report));
        v.push(("camp-start-later", 0, Shot));
        const CAMP: [&str; 6] = ["camp-1", "camp-2", "camp-3", "camp-4", "camp-5", "camp-6"];
        let walk: Vec<(i32, i32)> = std::env::var("D2R_MOVE_DEPTH_CAMP").ok()
            .map(|v| v.split(';').filter_map(|l| { let (x, y) = l.split_once(',')?; Some((x.trim().parse().ok()?, y.trim().parse().ok()?)) }).collect())
            .unwrap_or_else(|| vec![(-12, 0), (0, -12), (-12, -12), (-25, -5), (-5, -25), (12, 12)]);
        for (i, (dx, dy)) in walk.into_iter().take(CAMP.len()).enumerate() {
            go(&mut v, "camp walk", GoFrom { dx, dy });
            v.push((CAMP[i], 0, Shot));
        }
    }
    if on("a4") {
        v.push(("a4-start-behind-brazier", 1200, Shot));
        // Place the hero behind the gargoyle beside the brazier,
        // closer to the camera than the start. `D2R_MOVE_DEPTH_A4_EXACT="dx,dy;..."` (subtiles from the start);
        // each offset is shot. Empty: none.
        const EXACT: [&str; 6] = ["a4-statue-exact-1", "a4-statue-exact-2", "a4-statue-exact-3", "a4-statue-exact-4", "a4-statue-exact-5", "a4-statue-exact-6"];
        let exact: Vec<(i32, i32)> = std::env::var("D2R_MOVE_DEPTH_A4_EXACT").ok()
            .map(|v| v.split(';').filter_map(|l| { let (x, y) = l.split_once(',')?; Some((x.trim().parse().ok()?, y.trim().parse().ok()?)) }).collect())
            .unwrap_or_else(|| vec![(1, 1), (2, 2), (1, 3), (3, 1)]);
        for (i, (dx, dy)) in exact.into_iter().take(EXACT.len()).enumerate() {
            go(&mut v, "a4 statue exact", GoFrom { dx, dy });
            v.push((EXACT[i], 0, Shot));
        }
        for (name, shot, dx, dy) in [
            ("a4 front", "a4-front-of-brazier", 9, 9),
            ("a4 side", "a4-beside-brazier", 3, 9),
            ("a4 back", "a4-behind-brazier-again", 0, 0),
            ("a4 pillar 1", "a4-pillar-1", -12, 4),
            ("a4 pillar 2", "a4-pillar-2", 4, -12),
            ("a4 pillar 3", "a4-pillar-3", -10, -10),
        ] {
            go(&mut v, name, GoFrom { dx, dy });
            v.push((shot, 0, Shot));
        }
    }
    let towns: [(&str, u16, [&'static str; 4]); 3] = [
        ("a5", 109, ["a5-arrival", "a5-behind-stash", "a5-front-of-stash", "a5"]),
        ("a2", 40, ["a2-arrival", "a2-behind-stash", "a2-front-of-stash", "a2"]),
        ("a1", 1, ["a1-arrival", "a1-behind-stash", "a1-front-of-stash", "a1"]),
    ];
    for (key, level, [arrival, behind, front, tag]) in towns {
        if !on(key) {
            continue;
        }
        travel(&mut v, level, arrival);
        go(&mut v, behind, StashGo { dx: -2, dy: -3 });
        v.push((behind, 0, Shot));
        go(&mut v, front, StashGo { dx: 3, dy: 2 });
        v.push((front, 0, Shot));
        for (i, &(dx, dy)) in walls.iter().enumerate().take(NAMES.len()) {
            let name: &'static str = Box::leak(format!("{tag}-{}", NAMES[i]).into_boxed_str());
            go(&mut v, name, WaypointGo { dx, dy });
            v.push((name, 0, Shot));
        }
    }
    // Check `tiki_torch_2` foliage from the Frigid Highlands waypoint into the Bloody Foothills.
    if on("frigid") {
        travel(&mut v, 111, "frigid-wp");
        v.extend([
            ("select teleport", 100, BossNav { target: 54, action: 0 }),
            ("foothills nav", 200, BossNav { target: 110, action: 5 }),
            ("foothills", 1800, Shot),
        ]);
    }
    v.push(("leave", 800, Leave));
    v
}

/// `barb` takes shots of a Barbarian in Harrogath, around the Frigid Highlands waypoint
/// and on the walk toward the Bloody Foothills.
fn barb_steps() -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    // `D2R_MOVE_BARB_FROM_WP=1`: the hero starts beside another waypoint (the Frigid Highlands after a run with
    // `D2R_MOVE_BARB_END_WP=1`) and travels to Harrogath first.
    let mut v = Vec::new();
    if std::env::var("D2R_MOVE_BARB_FROM_WP").is_ok_and(|v| v.trim() == "1") {
        v.extend([
            ("wp nav", 200, BossNav { target: 0, action: 6 }),
            ("wp press", 400, WaypointPress),
            ("wp menu", 300, AwaitWaypointMenu),
            ("wp travel a5", 100, WaypointTravel { level: 109 }),
        ]);
    }
    v.extend([
        ("harrogath ready", 300, AwaitLevel { level: 109 }),
        ("barb-harrogath", 1500, Shot),
        // Check the waypoint hover highlight with depth equality after the D0 swap.
        ("barb hover walk", 100, WaypointGo { dx: 6, dy: 6 }),
        ("barb hover walk", 1500, WaypointGo { dx: 6, dy: 6 }),
        ("barb hover walk", 1200, Report),
        ("barb-wp-nohover", 0, Shot),
        ("barb hover", 100, WaypointHover { on: true }),
        ("barb-wp-hover", 500, Shot),
        ("barb hover off", 0, WaypointHover { on: false }),
    ]);
    // `D2R_MOVE_BARB_HOVER_ONLY=1`: stop after the Harrogath hover shots.
    if std::env::var("D2R_MOVE_BARB_HOVER_ONLY").is_ok_and(|v| v.trim() == "1") {
        v.push(("leave", 800, Leave));
        return v;
    }
    // `D2R_MOVE_BARB_VIA_A4=1` adds two Pandemonium Fortress walks before the Frigid Highlands.
    if std::env::var("D2R_MOVE_BARB_VIA_A4").is_ok_and(|v| v.trim() == "1") {
        v.extend([
            ("wp nav", 200, BossNav { target: 0, action: 6 }),
            ("wp press", 400, WaypointPress),
            ("wp menu", 300, AwaitWaypointMenu),
            ("wp travel a4", 100, WaypointTravel { level: 103 }),
            ("a4 arrival", 4000, Report),
            ("a4 arrival", 3000, Report),
            ("barb-a4-arrival", 0, Shot),
        ]);
        for (name, dx, dy) in [("barb-a4-walk-1", 9, 9), ("barb-a4-walk-2", -10, 4)] {
            v.push((name, 200, GoFrom { dx, dy }));
            v.push((name, 1500, GoFrom { dx, dy }));
            v.push((name, 1500, Report));
            v.push((name, 0, Shot));
        }
    }
    v.extend([
        ("wp nav", 200, BossNav { target: 0, action: 6 }),
        ("wp press", 400, WaypointPress),
        ("wp menu", 300, AwaitWaypointMenu),
        ("wp travel", 100, WaypointTravel { level: 111 }),
        // Wait for the Frigid Highlands to become the confirmed level.
        ("frigid arrival", 300, AwaitLevel { level: 111 }),
        ("barb-frigid-arrival", 1000, Shot),
        ("frigid arrival", 1500, Report),
        ("barb-frigid-wp", 1500, Shot),
        ("barb-frigid-wp-later", 2500, Shot),
    ]);
    for (name, dx, dy) in [("barb-frigid-wp-front", 5, 5), ("barb-frigid-wp-left", -6, 4), ("barb-frigid-wp-back", -3, -6)] {
        v.push((name, 200, WaypointGo { dx, dy }));
        v.push((name, 1500, WaypointGo { dx, dy }));
        v.push((name, 1500, Report));
        v.push((name, 0, Shot));
    }
    // `D2R_MOVE_BARB_END_WP=1`: leave beside the Frigid Highlands waypoint (no foothills leg), so the next run can
    // start with `D2R_MOVE_BARB_FROM_WP=1`.
    if !std::env::var("D2R_MOVE_BARB_END_WP").is_ok_and(|v| v.trim() == "1") {
        v.extend([
            ("foothills nav", 200, BossNav { target: 110, action: 5 }),
            ("barb-foothills", 1800, Shot),
        ]);
    }
    v.push(("leave", 800, Leave));
    v
}

/// `auras` keeps the hero at the start. Each right skill of `D2R_MOVE_AURAS`
/// (comma separated, default `98,114,124,122`: Might, Holy Freeze, Redemption, Fanaticism as the routed control) is
/// selected in turn and shot after the server confirmed its state. One launch; the hold stays under 60 s.
fn aura_steps() -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    let skills: Vec<u16> = std::env::var("D2R_MOVE_AURAS").ok()
        .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .unwrap_or_else(|| vec![98, 114, 124, 122]);
    let mut v = vec![("start", 1500, Shot)];
    for skill in skills {
        let a: &'static str = Box::leak(format!("aura{skill}-a").into_boxed_str());
        let b: &'static str = Box::leak(format!("aura{skill}-b").into_boxed_str());
        v.extend([("aura", 300, SelectRight { skill }), (a, 2500, Shot), (b, 700, Shot)]);
    }
    v.push(("leave", 600, Leave));
    v
}

/// `maps` starts in the character's town and travels by waypoint through
/// the levels of `D2R_MOVE_MAPS` (comma separated, default `40,75,103`), two shots per arrival (the start windows,
/// then after streaming) and a minimap shot in the first town. The hold stays under 60 s ([`deadline_ms`]).
fn maps_steps() -> Vec<(&'static str, u64, Move)> {
    let mode = std::env::var("D2R_MOVE_BOSS_AUDIT").ok();
    match mode.as_deref().map(str::trim) {
        Some(m) if m.contains(',') => boss_chain_steps(m),
        m => maps_steps_mode(m),
    }
}

/// Several boss-audit modes in one session (`D2R_MOVE_BOSS_AUDIT=1,12,2,5`).
/// Each mode's own steps run with its name as a step prefix; a mode's `leave` is dropped and one `leave` ends the chain.
/// Every mode starts at the nearest waypoint (`BossNav` action 6 works outside town), so a mode that ends away from
/// one walks back first: Tristram (12) through its Stony Field portal (objects.txt 60), Chaos Sanctuary (2) over its
/// south edge into the River of Flame (107). Modes 1 (Canyon of the Magi) and 5 (Worldstone) need no way back; put 5 last.
fn boss_chain_steps(modes: &str) -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    let mut out = Vec::new();
    let mut prev: Option<&str> = None;
    for mode in modes.split(',').map(str::trim).filter(|m| !m.is_empty()) {
        match prev {
            Some("12") => {
                out.push(("chain-tristram-back", 200, BossNav { target: 60, action: 2 }));
                out.push(("chain-stony-wait", 300, AwaitLevel { level: 4 }));
            }
            Some("2") => {
                out.push(("chain-chaos-back", 200, BossNav { target: 107, action: 5 }));
                out.push(("chain-river-wait", 300, AwaitLevel { level: 107 }));
            }
            _ => {}
        }
        for (name, ms, step) in maps_steps_mode(Some(mode)) {
            if name == "leave" {
                continue;
            }
            let named: &'static str = Box::leak(format!("m{mode}-{name}").into_boxed_str());
            out.push((named, ms, step));
        }
        prev = Some(mode);
    }
    out.push(("leave", 500, Leave));
    out
}

fn maps_steps_mode(boss_mode: Option<&str>) -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    let levels: Vec<u16> = std::env::var("D2R_MOVE_MAPS").ok()
        .map(|v| v.split(',').filter_map(|x| x.trim().parse().ok()).collect())
        .unwrap_or_else(|| vec![40, 75, 103]);
    let hover = std::env::var("D2R_MOVE_MAPS_HOVER").is_ok_and(|v| v.trim() == "1");
    if let Some(mode) = boss_mode {
        match mode.trim() {
            m @ ("gate" | "gate_a" | "gate_b") => {
                // gate: the release gate route (`scripts/release_gate.py build_route`, embedded; `route --check`
                // keeps it in sync): stash, item drop + DropCheck, minimap, panels while walking, Rogue Encampment
                // roofed buildings in and around, Pandemonium Fortress gargoyle depth spot, Malah's house, outdoor
                // chests, a Lut Gholein house, and waypoint travel to Rogue Encampment, River of Flame, Chaos,
                // Pandemonium, Harrogath, Frigid Highlands, WSK2, Lut Gholein, Kurast Docks. `gate_a` / `gate_b`
                // run one leg (the gate runs each leg in its own launch: one launch is capped at 480 s).
                // `D2R_MOVE_STEPS` (`steps`) runs a file.
                let leg = m.strip_prefix("gate").filter(|l| !l.is_empty());
                return match parse_steps(&gate_leg(GATE_ROUTE, leg)) {
                    Ok(steps) => {
                        eprintln!("move script: gate route armed ({} steps, embedded {m}, step timeout {:?} ms)", steps.len(), step_timeout_ms());
                        steps
                    }
                    Err(e) => {
                        eprintln!("move script: gate embedded route: {e}; off");
                        Vec::new()
                    }
                };
            }
            "1" => {
                // Arcane Sanctuary (74) starfield + act2_arcane_day.json +
                // Teleport Pad hover/click/warp + Horazon's Journal (357) + Summoner + Arcane Runes + Red Portal (298).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-arcane", 100, WaypointTravel { level: 74 }),
                    ("arcane-wait", 300, AwaitLevel { level: 74 }),
                    ("arcane-report", 0, Report),
                    ("arcane-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("arcane-stars", 2200, Shot),
                    ("arcane-pad-hover", 200, BossNav { target: 192, action: 1 }),
                    ("arcane-pad-hover-shot", 800, Shot),
                    ("arcane-pad-press", 200, BossNav { target: 192, action: 2 }),
                    ("arcane-pad-after", 1400, Shot),
                    ("arcane-to-tome", 200, BossNav { target: 357, action: 3 }),
                    ("arcane-tome-hover", 200, BossNav { target: 357, action: 1 }),
                    ("arcane-tome-shot", 1000, Shot),
                    ("arcane-tome-press", 200, BossNav { target: 357, action: 2 }),
                    ("arcane-portal-shot", 1800, Shot),
                    ("arcane-portal-hover", 200, BossNav { target: 298, action: 1 }),
                    ("arcane-portal-enter", 400, BossNav { target: 298, action: 2 }),
                    ("canyon-wait", 300, AwaitLevel { level: 46 }),
                    ("canyon-shot", 1500, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "2" => {
                // Act IV Chaos Sanctuary (108) — River of Flame WP -> Chaos Heart ->
                // hover/click Diablo Seals (392..396) + seal boss + pentagram!
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-river", 100, WaypointTravel { level: 107 }),
                    ("river-wait", 300, AwaitLevel { level: 107 }),
                    ("river-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("chaos-enter", 200, BossNav { target: 108, action: 5 }),
                    ("chaos-heart-shot", 4200, Shot),
                    ("seal1-nav", 200, BossNav { target: 392, action: 3 }),
                    ("seal1-hover", 200, BossNav { target: 392, action: 1 }),
                    ("seal1-hover-shot", 900, Shot),
                    ("seal1-press", 200, BossNav { target: 392, action: 2 }),
                    ("seal1-open-shot", 1400, Shot),
                    ("seal2-nav", 200, BossNav { target: 393, action: 3 }),
                    ("seal2-press", 200, BossNav { target: 393, action: 2 }),
                    ("seal3-nav", 200, BossNav { target: 394, action: 3 }),
                    ("seal3-press", 200, BossNav { target: 394, action: 2 }),
                    ("seal3-shot", 1200, Shot),
                    ("seal4-nav", 200, BossNav { target: 395, action: 3 }),
                    ("seal4-press", 200, BossNav { target: 395, action: 2 }),
                    ("seal5-nav", 200, BossNav { target: 396, action: 3 }),
                    ("seal5-press", 200, BossNav { target: 396, action: 2 }),
                    ("seal5-shot", 1400, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "3" => {
                // Act I Catacombs 2 -> 3 -> 4 (Andariel chamber) +
                // Act III Durance 2 -> 3 (Mephisto + Blood Bridge 341 + HellGate 342).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-cat2", 100, WaypointTravel { level: 35 }),
                    ("cat2-wait", 300, AwaitLevel { level: 35 }),
                    ("cat2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("cat2-down", 200, BossNav { target: 36, action: 4 }),
                    ("cat3-wait", 300, AwaitLevel { level: 36 }),
                    ("cat3-down", 200, BossNav { target: 37, action: 4 }),
                    ("cat4-wait", 300, AwaitLevel { level: 37 }),
                    ("cat4-report", 0, Report),
                    ("cat4-entry-shot", 1600, Shot),
                    ("cat4-boss", 200, BossNav { target: 37, action: 5 }),
                    ("cat4-andariel-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "4" => {
                // Act III Durance 2 -> 3 (Mephisto + Blood Bridge 341 + HellGate 342).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-durance2", 100, WaypointTravel { level: 101 }),
                    ("dur2-wait", 300, AwaitLevel { level: 101 }),
                    ("dur2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("dur2-down", 200, BossNav { target: 102, action: 4 }),
                    ("dur3-wait", 300, AwaitLevel { level: 102 }),
                    ("dur3-report", 0, Report),
                    ("dur3-entry-shot", 1600, Shot),
                    ("dur3-bridge", 200, BossNav { target: 341, action: 3 }),
                    ("dur3-bridge-shot", 1600, Shot),
                    ("dur3-hellgate", 200, BossNav { target: 342, action: 3 }),
                    ("dur3-meph-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "5" => {
                // Act V WSK 2 -> 3 -> Throne of Destruction (131) -> Baal & Worldstone Chamber Portal (563).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-wsk2", 100, WaypointTravel { level: 129 }),
                    ("wsk2-wait", 300, AwaitLevel { level: 129 }),
                    ("wsk2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("wsk2-down", 200, BossNav { target: 130, action: 4 }),
                    ("wsk3-wait", 300, AwaitLevel { level: 130 }),
                    ("wsk3-down", 200, BossNav { target: 131, action: 4 }),
                    ("throne-wait", 300, AwaitLevel { level: 131 }),
                    ("throne-report", 0, Report),
                    ("throne-entry-shot", 1600, Shot),
                    ("throne-baal", 200, BossNav { target: 131, action: 5 }),
                    ("throne-baal-shot", 2000, Shot),
                    ("throne-portal-hover", 200, BossNav { target: 563, action: 1 }),
                    ("throne-portal-shot", 1200, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "7" => {
                // Act V Ancients' Way (118) -> Arreat Summit (120)
                // (Ancients Altar 546, Ancient Statues 474..476, AncientsGateway 547, SummitDoor 564, summit_torch).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-ancientsway", 100, WaypointTravel { level: 118 }),
                    ("aw-wait", 300, AwaitLevel { level: 118 }),
                    ("aw-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("aw-to-summit", 200, BossNav { target: 120, action: 4 }),
                    ("summit-wait", 300, AwaitLevel { level: 120 }),
                    ("summit-report", 0, Report),
                    ("summit-entry-shot", 2200, Shot),
                    ("summit-altar-nav", 200, BossNav { target: 546, action: 3 }),
                    ("summit-altar-hover", 200, BossNav { target: 546, action: 1 }),
                    ("summit-altar-shot", 1400, Shot),
                    ("summit-statue-hover", 200, BossNav { target: 475, action: 1 }),
                    ("summit-statue-shot", 1200, Shot),
                    ("summit-gate-hover", 200, BossNav { target: 547, action: 1 }),
                    ("summit-gate-shot", 1200, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "8" => {
                // Act V Crystalline Passage (113) -> Frozen River (114) (Frozen Anya 558 + ice_cave_torch).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-crystal", 100, WaypointTravel { level: 113 }),
                    ("crystal-wait", 300, AwaitLevel { level: 113 }),
                    ("crystal-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("crystal-to-river", 200, BossNav { target: 114, action: 4 }),
                    ("friver-wait", 300, AwaitLevel { level: 114 }),
                    ("friver-report", 0, Report),
                    ("friver-entry-shot", 2000, Shot),
                    ("friver-anya-nav", 200, BossNav { target: 558, action: 3 }),
                    ("friver-anya-hover", 200, BossNav { target: 558, action: 1 }),
                    ("friver-anya-shot", 1600, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "9" => {
                // Act II Canyon of the Magi (46) -> Tal Rasha's Tomb (66..72) -> Horadric Orifice (152) + tomb torches.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-canyon", 100, WaypointTravel { level: 46 }),
                    ("canyon-wait", 300, AwaitLevel { level: 46 }),
                    ("canyon-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("canyon-to-tomb", 200, BossNav { target: 66, action: 4 }),
                    ("tomb-entry-shot", 2500, Shot),
                    ("tomb-orifice-nav", 200, BossNav { target: 152, action: 3 }),
                    ("tomb-orifice-hover", 200, BossNav { target: 152, action: 1 }),
                    ("tomb-orifice-shot", 1600, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "10" => {
                // Act III Travincal (83, Compelling Orb 404 + Council) + Act IV City of the Damned (106) -> Plains of Despair (105) + Act I Stony Field (4) Cairn Stones / Tristram.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-trav", 100, WaypointTravel { level: 83 }),
                    ("trav-wait", 300, AwaitLevel { level: 83 }),
                    ("trav-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("trav-orb-nav", 200, BossNav { target: 404, action: 3 }),
                    ("trav-orb-hover", 200, BossNav { target: 404, action: 1 }),
                    ("trav-orb-shot", 1600, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "11" => {
                // Act IV City of the Damned (106) -> Plains of Despair (105, Izual) + Act I Stony Field (4) Cairn Stones / Tristram (38).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-city", 100, WaypointTravel { level: 106 }),
                    ("city-wait", 300, AwaitLevel { level: 106 }),
                    ("city-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("city-to-plains", 200, BossNav { target: 105, action: 5 }),
                    ("plains-shot", 2200, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "wpmap" => {
                // Check for duplicate waypoint markers. In each town (levels 1, 40,
                // 75, 103, 109) walk to the waypoint, open the automap, shoot it (the `automapmarks` line lists
                // the tile cel 307 and the live waypoint cels), close it and travel to the next town.
                let mut out: Vec<(&'static str, u64, Move)> = Vec::new();
                let towns: [u16; 5] = [1, 40, 75, 103, 109];
                for (i, lvl) in towns.into_iter().enumerate() {
                    let n = |s: &str| -> &'static str { Box::leak(format!("wp{lvl}-{s}").into_boxed_str()) };
                    if i == 0 {
                        // The hero may stand in any town: start through the waypoint menu as well.
                        out.push(("wp-start-nav", 200, BossNav { target: 0, action: 6 }));
                        out.push(("wp-start-press", 400, WaypointPress));
                        out.push(("wp-start-menu", 300, AwaitWaypointMenu));
                    }
                    out.push((n("travel"), 100, WaypointTravel { level: lvl }));
                    out.push((n("wait"), 300, AwaitLevel { level: lvl }));
                    out.push((n("nav"), 200, BossNav { target: 0, action: 6 }));
                    out.push((n("map-open"), 400, AutomapToggle));
                    out.push((n("map-shot"), 900, Shot));
                    // The town waypoint cel (Act III static 307) sits under the hero cross when
                    // shot standing on the waypoint; step a few subtiles off and shoot the open automap again.
                    out.push((n("map-off"), 200, GoFrom { dx: -7, dy: 7 }));
                    out.push((n("map-off-shot"), 900, Shot));
                    out.push((n("map-close"), 300, AutomapToggle));
                    if i + 1 < towns.len() {
                        out.push((n("renav"), 200, BossNav { target: 0, action: 6 }));
                        out.push((n("press"), 400, WaypointPress));
                        out.push((n("menu"), 300, AwaitWaypointMenu));
                    }
                }
                out.push(("leave", 500, Leave));
                return out;
            }
            "a2trap" => {
                // Lut Gholein (40) Trap Door (objects.txt 74, OperateFn 16):
                // hover (label "Trap Door"), press (Neutral -> Opened), press again (TakeStairs) into the Sewers Level 1
                // (47), then back up the Sewers stairs to Lut Gholein, beside its waypoint for the next chained mode.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-lut", 100, WaypointTravel { level: 40 }),
                    ("lut-wait", 300, AwaitLevel { level: 40 }),
                    ("trap-nav", 200, BossNav { target: 74, action: 3 }),
                    ("trap-hover", 200, BossNav { target: 74, action: 11 }),
                    ("trap-hover-shot", 900, Shot),
                    ("trap-open", 200, BossNav { target: 74, action: 12 }),
                    ("trap-open-shot", 1500, Shot),
                    ("trap-open-hover", 200, BossNav { target: 74, action: 11 }),
                    ("trap-open-hover-shot", 900, Shot),
                    // Approach from the north (5037,5054) relative to Lut's waypoint [5069,5084].
                    // Whether a blocked line prevents server interaction from the east (5040,5057) is unresolved.
                    ("trap-north", 1500, WaypointGo { dx: -32, dy: -30 }),
                    ("trap-enter", 200, BossNav { target: 74, action: 12 }),
                    ("sewers-wait", 300, AwaitLevel { level: 47 }),
                    ("sewers-shot", 1500, Shot),
                    ("sewers-up", 200, BossNav { target: 40, action: 4 }),
                    ("lut-back-wait", 300, AwaitLevel { level: 40 }),
                    // On return, the hatch should still be open and selectable.
                    ("lut-back-shot", 1500, Shot),
                    // From the north side again (see trap-north).
                    ("trap-back-north", 1500, WaypointGo { dx: -32, dy: -30 }),
                    ("trap-back-hover", 200, BossNav { target: 74, action: 11 }),
                    ("trap-back-hover-shot", 900, Shot),
                    ("trap-back-enter", 200, BossNav { target: 74, action: 12 }),
                    ("sewers-again-wait", 300, AwaitLevel { level: 47 }),
                    ("sewers-again-shot", 1200, Shot),
                    // After climbing the stairs, check that the hatch stays open (0x51 mode 2) and selectable.
                    ("sewers-up2", 200, BossNav { target: 40, action: 4 }),
                    ("lut-back2-wait", 300, AwaitLevel { level: 40 }),
                    ("lut-back2-shot", 1500, Shot),
                    // From the north side again (see trap-north).
                    ("trap-back2-north", 1500, WaypointGo { dx: -32, dy: -30 }),
                    ("trap-back2-hover", 200, BossNav { target: 74, action: 11 }),
                    ("trap-back2-hover-shot", 900, Shot),
                    ("trap-back2-enter", 200, BossNav { target: 74, action: 12 }),
                    ("sewers-third-wait", 300, AwaitLevel { level: 47 }),
                    ("leave", 500, Leave),
                ];
            }
            "a2trapE" => {
                // Compare east-side Trap Door presses from (5040,5057) while stationary (e1) and after
                // a two-subtile step away and back (e2). Use north (n) as the control and a press from
                // 11 subtiles east (far) to exercise run-to-operate. Return from the Sewers after each warp.
                // Use a short `D2R_MOVE_STEP_TIMEOUT_MS` to continue after an unanswered press.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-lut", 100, WaypointTravel { level: 40 }),
                    ("lut-wait", 300, AwaitLevel { level: 40 }),
                    ("trap-nav", 200, BossNav { target: 74, action: 3 }),
                    ("trap-open", 400, BossNav { target: 74, action: 12 }),
                    ("trap-open-shot", 1500, Shot),
                    ("e1-enter", 3000, BossNav { target: 74, action: 12 }),
                    ("e1-sewers", 300, AwaitLevel { level: 47 }),
                    ("e1-up", 200, BossNav { target: 40, action: 4 }),
                    ("e1-lut", 300, AwaitLevel { level: 40 }),
                    ("e2-away", 300, WaypointGo { dx: -27, dy: -27 }),
                    ("e2-back", 1200, WaypointGo { dx: -29, dy: -27 }),
                    ("e2-enter", 1500, BossNav { target: 74, action: 12 }),
                    ("e2-sewers", 300, AwaitLevel { level: 47 }),
                    ("e2-up", 200, BossNav { target: 40, action: 4 }),
                    ("e2-lut", 300, AwaitLevel { level: 40 }),
                    ("n-go", 300, WaypointGo { dx: -32, dy: -30 }),
                    ("n-enter", 1500, BossNav { target: 74, action: 12 }),
                    ("n-sewers", 300, AwaitLevel { level: 47 }),
                    ("n-sewers-shot", 1500, Shot),
                    ("up", 200, BossNav { target: 40, action: 4 }),
                    ("lut-back", 300, AwaitLevel { level: 40 }),
                    ("far-go", 1500, WaypointGo { dx: -21, dy: -27 }),
                    ("far-enter", 1500, BossNav { target: 74, action: 12 }),
                    ("far-sewers", 300, AwaitLevel { level: 47 }),
                    // Chained modes start from a waypoint. Sewers Level 1 has none.
                    ("far-up", 200, BossNav { target: 40, action: 4 }),
                    ("far-lut", 300, AwaitLevel { level: 40 }),
                    ("leave", 500, Leave),
                ];
            }
            "warphl" => {
                // Hover a lit warp doorway (Palace Cellar 1, LitVersion 1),
                // then clear the hover. The highlight must be gone within the warp hover hold
                // (`D2R_WARP_HOVER_HOLD_MS`, 50 ms) -> shots 120 ms and 700 ms after the clear.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-palace1", 100, WaypointTravel { level: 52 }),
                    ("palace1-wait", 300, AwaitLevel { level: 52 }),
                    ("palace1-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("warp-hover", 200, BossNav { target: 0, action: 9 }),
                    ("warp-lit-shot", 900, Shot),
                    ("warp-clear", 100, BossNav { target: 0, action: 10 }),
                    ("warp-clear-120ms-shot", 120, Shot),
                    ("warp-clear-700ms-shot", 580, Shot),
                    ("leave", 400, Leave),
                ];
            }
            "forge" => {
                // Rogue Encampment, stand by Charsi (monstats 154) at the forge
                // (HD prefab pf_town_blacksmith01 FX_Forge_01: AudioEmitterComponent object_charsi_forge_active_loop_hd)
                // for 8 s. Check emitter starts and pool activity in `emitters` and `sound trace`.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-rogue", 100, WaypointTravel { level: 1 }),
                    ("rogue-wait", 300, AwaitLevel { level: 1 }),
                    // Charsi is out of reach from the waypoint. The Stash (objects.txt 267) stands near the smith.
                    ("stash-nav", 200, BossNav { target: 267, action: 3 }),
                    ("forge go", 0, VendorGo { class: 154 }),
                    ("forge-near-shot", 1500, Shot),
                    ("forge-4s-shot", 4000, Shot),
                    ("forge-8s-shot", 4000, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "12" => {
                // Act I Stony Field (4) -> Cairn Stones Red Portal (60) -> Tristram (38) (burning fires, Gibbet 26, Wirt 268, Griswold).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-stony", 100, WaypointTravel { level: 4 }),
                    ("stony-wait", 300, AwaitLevel { level: 4 }),
                    ("stony-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("stony-cairn-nav", 200, BossNav { target: 17, action: 3 }),
                    ("stony-cairn-shot", 1400, Shot),
                    // The Cairn red portal (60) and Cairn Stones (17..22, AutoMap 314) on the automap.
                    ("stony-map-open", 100, AutomapToggle),
                    ("stony-map-shot", 900, Shot),
                    ("stony-map-close", 100, AutomapToggle),
                    ("stony-portal-enter", 200, BossNav { target: 60, action: 2 }),
                    ("tristram-wait", 300, AwaitLevel { level: 38 }),
                    ("tristram-report", 0, Report),
                    ("tristram-entry-shot", 2000, Shot),
                    ("tristram-gibbet-nav", 200, BossNav { target: 26, action: 3 }),
                    // The Gibbet (OperateFn 10) is a quest object, not a container: hover it through the quest list (action 1),
                    // whose "none" line names the server mode (objects.txt Gibbet Selectable0 only; mode 3 after the rescue is unselectable).
                    ("tristram-gibbet-hover", 200, BossNav { target: 26, action: 1 }),
                    ("tristram-gibbet-shot", 1600, Shot),
                    // Wirt's body (268) hover title from the installed item-names string.
                    ("tristram-wirt-nav", 200, BossNav { target: 268, action: 3 }),
                    ("tristram-wirt-hover", 200, BossNav { target: 268, action: 11 }),
                    ("tristram-wirt-shot", 1200, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "13" => {
                // Act I Inner Cloister (32) -> Cathedral (33) + Black Marsh (6) -> Forgotten Tower (20..25).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-cloister", 100, WaypointTravel { level: 32 }),
                    ("cloister-wait", 300, AwaitLevel { level: 32 }),
                    ("cloister-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("cloister-shot", 1600, Shot),
                    ("cathedral-nav", 200, BossNav { target: 33, action: 5 }),
                    ("cathedral-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "14" => {
                // Act I Black Marsh (6) -> Forgotten Tower (20 -> 21) & Tower Tome (8).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-marsh", 100, WaypointTravel { level: 6 }),
                    ("marsh-wait", 300, AwaitLevel { level: 6 }),
                    ("marsh-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("marsh-to-tower", 200, BossNav { target: 20, action: 4 }),
                    ("tower-wait", 300, AwaitLevel { level: 20 }),
                    ("tower-entry-shot", 1600, Shot),
                    ("tower-down1", 200, BossNav { target: 21, action: 4 }),
                    ("tower1-wait", 300, AwaitLevel { level: 21 }),
                    ("tower1-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "15" => {
                // Act II Palace Cellar 1 (52) -> 2 (53) -> 3 (54, Arcane Portal 298).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-palace1", 100, WaypointTravel { level: 52 }),
                    ("pal1-wait", 300, AwaitLevel { level: 52 }),
                    ("pal1-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("pal1-shot", 1600, Shot),
                    ("pal1-down", 200, BossNav { target: 53, action: 4 }),
                    ("pal2-wait", 300, AwaitLevel { level: 53 }),
                    ("pal2-down", 200, BossNav { target: 54, action: 4 }),
                    ("pal3-wait", 300, AwaitLevel { level: 54 }),
                    ("pal3-portal-nav", 200, BossNav { target: 298, action: 3 }),
                    ("pal3-portal-hover", 200, BossNav { target: 298, action: 1 }),
                    ("pal3-portal-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "16" => {
                // Act III Flayer Jungle (78, Gidbinn 252) & Kurast Bazaar (80) -> Ruined Temple (94, Lam Esen's Tome 193).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-flayer", 100, WaypointTravel { level: 78 }),
                    ("flayer-wait", 300, AwaitLevel { level: 78 }),
                    ("flayer-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("flayer-gidbinn-nav", 200, BossNav { target: 252, action: 3 }),
                    ("flayer-gidbinn-hover", 200, BossNav { target: 252, action: 1 }),
                    ("flayer-gidbinn-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "17" => {
                // Act V Frigid Highlands (111: Eldritch, Catapults, Burning Pits/Logs, Prisoner Pen Door 508) -> Bloody Foothills (110).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-frigid", 100, WaypointTravel { level: 111 }),
                    ("frigid-wait", 300, AwaitLevel { level: 111 }),
                    ("frigid-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("frigid-wp-shot", 1800, Shot),
                    ("frigid-cage-nav", 200, BossNav { target: 508, action: 3 }),
                    ("frigid-cage-shot", 1800, Shot),
                    ("foothills-nav", 200, BossNav { target: 110, action: 5 }),
                    ("foothills-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "18" => {
                // Act V Halls of Pain (123) -> Halls of Vaught (124, Nihlathak).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-pain", 100, WaypointTravel { level: 123 }),
                    ("pain-wait", 300, AwaitLevel { level: 123 }),
                    ("pain-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("pain-shot", 1400, Shot),
                    ("pain-down", 200, BossNav { target: 124, action: 4 }),
                    ("vaught-wait", 300, AwaitLevel { level: 124 }),
                    ("vaught-entry-shot", 1600, Shot),
                    ("vaught-nihl-nav", 200, BossNav { target: 124, action: 5 }),
                    ("vaught-nihl-shot", 2000, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "19" => {
                // Act V WSK 2 -> 3 -> Throne of Destruction (131, Baal on Throne) -> FinalPortal (563) -> Worldstone Chamber (132, Baal boss).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-wsk2", 100, WaypointTravel { level: 129 }),
                    ("wsk2-wait", 300, AwaitLevel { level: 129 }),
                    ("wsk2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("wsk2-down", 200, BossNav { target: 130, action: 4 }),
                    ("wsk3-wait", 300, AwaitLevel { level: 130 }),
                    ("wsk3-down", 200, BossNav { target: 131, action: 4 }),
                    ("throne-wait", 300, AwaitLevel { level: 131 }),
                    ("throne-baal", 200, BossNav { target: 131, action: 5 }),
                    ("throne-baal-shot", 1400, Shot),
                    ("throne-enter-chamber", 200, BossNav { target: 563, action: 2 }),
                    ("chamber-wait", 300, AwaitLevel { level: 132 }),
                    ("chamber-entry-shot", 1600, Shot),
                    ("chamber-baal-nav", 200, BossNav { target: 132, action: 5 }),
                    ("chamber-baal-shot", 2000, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "20" => {
                // Act III Kurast Bazaar (80) -> Ruined Temple (94, Lam Esen's Tome 193) + Act II Far Oasis (43) -> Maggot Lair (62).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-bazaar", 100, WaypointTravel { level: 80 }),
                    ("bazaar-wait", 300, AwaitLevel { level: 80 }),
                    ("bazaar-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("bazaar-to-temple", 200, BossNav { target: 94, action: 4 }),
                    ("temple-wait", 300, AwaitLevel { level: 94 }),
                    ("temple-entry-shot", 1600, Shot),
                    ("temple-tome-nav", 200, BossNav { target: 193, action: 3 }),
                    ("temple-tome-hover", 200, BossNav { target: 193, action: 1 }),
                    ("temple-tome-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "21" => {
                // Check item drop trajectories in a single launch
                // (player gold drop + player bag item drop in town, then live chest/container open + Bloody Foothills
                // / Frigid Highlands & Maggot Lair monster roster check).
                return vec![
                    ("drop-gold", 200, BossNav { target: 500, action: 7 }),
                    ("drop-gold-hold", 1400, Shot),
                    ("drop-bag", 200, BossNav { target: 0, action: 7 }),
                    ("drop-bag-hold", 1600, Shot),
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-frigid", 100, WaypointTravel { level: 111 }),
                    ("frigid-wait", 300, AwaitLevel { level: 111 }),
                    ("frigid-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("frigid-chest", 200, BossNav { target: 0, action: 8 }),
                    ("frigid-chest-hold", 1800, Shot),
                    ("foothills-walk", 200, BossNav { target: 110, action: 5 }),
                    ("foothills-chest", 200, BossNav { target: 0, action: 8 }),
                    ("foothills-shot", 1800, Shot),
                    ("leave", 500, Leave),
                ];
            }
            "23a" => {
                // Cold Plains (3) -> Cave Level 1 (9) for Dungeon Health/Magic Shrines
                // (crimson pool, zero square ground patch, timeline skulls, hover highlight) + Cave bats & rats.
                let mut v = vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-cold", 100, WaypointTravel { level: 3 }),
                    ("cold-wait", 300, AwaitLevel { level: 3 }),
                    ("cold-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("cold-to-cave1", 200, BossNav { target: 9, action: 4 }),
                    ("cave1-wait", 300, AwaitLevel { level: 9 }),
                    ("cave1-report", 0, Report),
                    ("cave1-entry-shot", 1200, Shot),
                ];
                for _ in 0..24 {
                    v.push(("cave1-shrine-hunt", 900, ShrineHunt));
                }
                v.push(("cave1-end-shot", 400, Shot));
                v.push(("leave", 500, Leave));
                return v;
            }
            "23b" => {
                // Act II Lut Gholein (40, flying `bug` takeoff/wings) + Act II Sewers Level 2
                // (48, `bat 100%`, `rat 30%`, `scorpion 20%`, trample-and-pop + 3D squish/flap/bat audio + Sewer shrines).
                let mut v = vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-lut", 100, WaypointTravel { level: 40 }),
                    ("lut-wait", 300, AwaitLevel { level: 40 }),
                    ("lut-report", 0, Report),
                    ("lut-a", 1200, Shot),
                    ("lut-leg1", 200, GoFrom { dx: -16, dy: 8 }),
                    ("lut-b", 1600, Shot),
                    ("lut-leg2", 200, GoFrom { dx: -30, dy: 14 }),
                    ("lut-c", 1600, Shot),
                    ("lut-leg3", 200, GoFrom { dx: -12, dy: -12 }),
                    ("lut-d", 1600, Shot),
                    ("lut-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("lut-wp-press", 400, WaypointPress),
                    ("lut-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-sewer2", 100, WaypointTravel { level: 48 }),
                    ("sewer2-wait", 300, AwaitLevel { level: 48 }),
                    ("sewer2-report", 0, Report),
                    ("sewer2-a", 1200, Shot),
                ];
                for _ in 0..18 {
                    v.push(("sewer2-hunt", 900, ShrineHunt));
                }
                v.push(("sewer2-end-shot", 400, Shot));
                v.push(("leave", 500, Leave));
                return v;
            }
            "24" => {
                // Check the following interactions in one launch.
                // 1) Act I Stony Field (4): Cairn Stones (`stone_alpha..gamma` Neutral -> Lit per-mode timeline layers);
                // 2) Act II Sewers Level 2 (48): trample-and-pop critters (`rat`/`scorpion` + CASC squish VFX & audio),
                //    chests/urns, Act II desert doors (`hideAllMeshWhenInOpenedMode`), and Sewer shrines (`__a_LightPosition`);
                // 3) Act IV River of Flame (107) -> Chaos Sanctuary (108): Seal hover + activate (`diablo_seal_1`).
                let mut v = vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-stony", 100, WaypointTravel { level: 4 }),
                    ("stony-wait", 300, AwaitLevel { level: 4 }),
                    ("stony-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("stony-cairn-nav", 200, BossNav { target: 17, action: 3 }),
                    ("stony-cairn-hover", 200, BossNav { target: 17, action: 1 }),
                    ("stony-cairn-before", 900, Shot),
                    ("stony-cairn-press", 200, BossNav { target: 17, action: 2 }),
                    ("stony-cairn-after", 900, Shot),
                    ("stony-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("stony-wp-press", 400, WaypointPress),
                    ("stony-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-sewer2", 100, WaypointTravel { level: 48 }),
                    ("sewer2-wait", 300, AwaitLevel { level: 48 }),
                    ("sewer2-report", 0, Report),
                    ("sewer2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("sewer2-entry-shot", 800, Shot),
                    ("sewer2-chest", 200, BossNav { target: 0, action: 8 }),
                    ("sewer2-chest-shot", 800, Shot),
                ];
                for _ in 0..6 {
                    v.push(("sewer2-hunt", 750, ShrineHunt));
                }
                v.extend([
                    ("sewer2-end-shot", 600, Shot),
                    ("sewer2-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("sewer2-wp-press", 400, WaypointPress),
                    ("sewer2-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-river", 100, WaypointTravel { level: 107 }),
                    ("river-wait", 300, AwaitLevel { level: 107 }),
                    ("river-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("chaos-enter", 200, BossNav { target: 108, action: 5 }),
                    ("seal1-nav", 200, BossNav { target: 392, action: 3 }),
                    ("seal1-hover", 200, BossNav { target: 392, action: 1 }),
                    ("seal1-before", 900, Shot),
                    ("seal1-press", 200, BossNav { target: 392, action: 2 }),
                    ("seal1-after", 900, Shot),
                    ("leave", 500, Leave),
                ]);
                return v;
            }
            "25" => {
                // Check weather, roof fading and warp highlights in one launch.
                // 1) Act I Rogue Encampment (1): live rain weather;
                // 2) Act II Lut Gholein (40): Jerhyn's Palace interior roof + Palace front-wall fade + Harem warp hover;
                // 3) Act II Palace Cellar 1 (52): LitVersion==1 stairs doorway highlight + localized label;
                // 4) Act V Harrogath (109): live Act V snow (`snow.particles`) + Malah's house interior roof fade;
                // 5) Act III Travincal (83): temple interior roof + front-wall fade;
                // 6) Act V Worldstone Keep 2 (129): split-direction stairs warp hover (highlight + label).
                return vec![
                    ("a1-rain-shot", 800, Shot),
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-lut", 100, WaypointTravel { level: 40 }),
                    ("lut-wait", 300, AwaitLevel { level: 40 }),
                    ("lut-palace-nav", 200, BossNav { target: 40, action: 5 }),
                    ("lut-palace-roof-shot", 900, Shot),
                    ("lut-harem-hover", 200, BossNav { target: 50, action: 9 }),
                    ("lut-harem-warp-shot", 800, Shot),
                    ("lut-clear-hover", 100, BossNav { target: 0, action: 10 }),
                    ("lut-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("lut-wp-press", 400, WaypointPress),
                    ("lut-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-palace1", 100, WaypointTravel { level: 52 }),
                    ("palace1-wait", 300, AwaitLevel { level: 52 }),
                    ("palace1-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("palace1-warp-hover", 200, BossNav { target: 0, action: 9 }),
                    ("palace1-warp-shot", 900, Shot),
                    ("palace1-clear-hover", 100, BossNav { target: 0, action: 10 }),
                    ("palace1-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("palace1-wp-press", 400, WaypointPress),
                    ("palace1-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-harro", 100, WaypointTravel { level: 109 }),
                    ("harro-wait", 300, AwaitLevel { level: 109 }),
                    ("harro-snow-shot", 1100, Shot),
                    ("harro-malah-nav", 200, BossNav { target: 109, action: 5 }),
                    ("harro-malah-roof-shot", 900, Shot),
                    ("harro-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("harro-wp-press", 400, WaypointPress),
                    ("harro-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-trav", 100, WaypointTravel { level: 83 }),
                    ("trav-wait", 300, AwaitLevel { level: 83 }),
                    ("trav-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("trav-temple-nav", 200, BossNav { target: 83, action: 5 }),
                    ("trav-temple-roof-shot", 900, Shot),
                    ("trav-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("trav-wp-press", 400, WaypointPress),
                    ("trav-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-wsk2", 100, WaypointTravel { level: 129 }),
                    ("wsk2-wait", 300, AwaitLevel { level: 129 }),
                    ("wsk2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("wsk2-warp-hover", 200, BossNav { target: 0, action: 9 }),
                    ("wsk2-warp-shot", 900, Shot),
                    ("leave", 400, Leave),
                ];
            }
            "25b" => {
                // Harrogath Snow + Malah roof -> Palace Cellar 1 LitVersion==1
                // warp doorway highlight & label -> Travincal temple roof fade -> Worldstone Keep 2 warp highlight.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-harro", 100, WaypointTravel { level: 109 }),
                    ("harro-wait", 300, AwaitLevel { level: 109 }),
                    ("harro-snow-shot", 1200, Shot),
                    ("harro-malah-nav", 200, BossNav { target: 109, action: 5 }),
                    ("harro-malah-roof-shot", 900, Shot),
                    ("harro-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("harro-wp-press", 400, WaypointPress),
                    ("harro-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-palace1", 100, WaypointTravel { level: 52 }),
                    ("palace1-wait", 300, AwaitLevel { level: 52 }),
                    ("palace1-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("palace1-warp-hover", 200, BossNav { target: 0, action: 9 }),
                    ("palace1-warp-shot", 900, Shot),
                    ("palace1-clear-hover", 100, BossNav { target: 0, action: 10 }),
                    ("palace1-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("palace1-wp-press", 400, WaypointPress),
                    ("palace1-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-trav", 100, WaypointTravel { level: 83 }),
                    ("trav-wait", 300, AwaitLevel { level: 83 }),
                    ("trav-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("trav-temple-nav", 200, BossNav { target: 83, action: 5 }),
                    ("trav-temple-roof-shot", 900, Shot),
                    ("trav-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("trav-wp-press", 400, WaypointPress),
                    ("trav-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-wsk2", 100, WaypointTravel { level: 129 }),
                    ("wsk2-wait", 300, AwaitLevel { level: 129 }),
                    ("wsk2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("wsk2-warp-hover", 200, BossNav { target: 0, action: 9 }),
                    ("wsk2-warp-shot", 900, Shot),
                    ("leave", 400, Leave),
                ];
            }
            "25c" => {
                // Palace Cellar 1 LitVersion==1 warp doorway highlight + label ->
                // Worldstone Keep 2 split-direction warp highlight + label (A/B hover ON vs OFF).
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-palace1", 100, WaypointTravel { level: 52 }),
                    ("palace1-wait", 300, AwaitLevel { level: 52 }),
                    ("palace1-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("palace1-warp-hover", 200, BossNav { target: 0, action: 9 }),
                    ("palace1-warp-shot", 900, Shot),
                    ("palace1-clear-hover", 100, BossNav { target: 0, action: 10 }),
                    ("palace1-warp-unlit-shot", 700, Shot),
                    ("palace1-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("palace1-wp-press", 400, WaypointPress),
                    ("palace1-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-wsk2", 100, WaypointTravel { level: 129 }),
                    ("wsk2-wait", 300, AwaitLevel { level: 129 }),
                    ("wsk2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("wsk2-warp-hover", 200, BossNav { target: 0, action: 9 }),
                    ("wsk2-warp-shot", 900, Shot),
                    ("wsk2-clear-hover", 100, BossNav { target: 0, action: 10 }),
                    ("wsk2-warp-unlit-shot", 700, Shot),
                    ("leave", 400, Leave),
                ];
            }
            "26" => {
                // Check lighting and highlights at 1920x1080.
                // 1) Town Waypoint hover brighten A/B (highlight_pipeline, 1 + 0.30).
                // 2) Act I Cold Plains (3): hover & open SubClass=0 breakable/container/shrine A/B + minimap.
                // 3) Act V Halls of Pain (123, 32-39 point lights/room) + Worldstone Keep Level 2 (129, 19 point lights/room):
                //    generalized Acts I-V frustum point-light culling + camera-axis proximity sort + minimap alignment.
                return vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-step-aside", 300, WaypointGo { dx: 5, dy: 5 }),
                    ("town-wp-hover-on", 700, WaypointHover { on: true }),
                    ("b26-wp-hover-on", 700, Shot),
                    ("town-wp-hover-off", 100, WaypointHover { on: false }),
                    ("b26-wp-hover-off", 600, Shot),
                    ("town-wp-press", 200, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-cat2", 100, WaypointTravel { level: 35 }),
                    ("cat2-wait", 300, AwaitLevel { level: 35 }),
                    ("cat2-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    // Step out of the empty WP room toward an adjacent room so barrels/caskets/chests enter AOI.
                    ("cat2-roam1", 200, GoFrom { dx: 24, dy: 0 }),
                    ("cat2-roam2", 900, GoFrom { dx: 0, dy: 24 }),
                    ("cat2-obj-hover", 900, BossNav { target: 0, action: 11 }),
                    ("b26-cat2-obj-hover-on", 900, Shot),
                    ("cat2-obj-clear", 100, BossNav { target: 0, action: 10 }),
                    ("b26-cat2-obj-hover-off", 600, Shot),
                    ("cat2-obj-open", 100, BossNav { target: 0, action: 8 }),
                    ("b26-cat2-obj-opened", 900, Shot),
                    ("cat2-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("cat2-wp-press", 400, WaypointPress),
                    ("cat2-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-hop", 100, WaypointTravel { level: 123 }),
                    ("hop-wait", 300, AwaitLevel { level: 123 }),
                    ("hop-step-aside", 300, WaypointGo { dx: 6, dy: 6 }),
                    ("b26-hallsofpain-lights", 1400, Shot),
                    ("hop-wp-press", 200, WaypointPress),
                    ("hop-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-wsk2", 100, WaypointTravel { level: 129 }),
                    ("wsk2-wait", 300, AwaitLevel { level: 129 }),
                    ("wsk2-step-aside", 300, WaypointGo { dx: 6, dy: 6 }),
                    ("b26-wsk2-lights", 1400, Shot),
                    ("leave", 400, Leave),
                ];
            }
            "27" => {
                // Check quest objects, shrines and reflections at 1920x1080.
                // 1) Iconic quest & boss-trigger objects: Act I Stony Field Cairn Stone hover + activate +
                //    Act IV Chaos Sanctuary Seal hover + activate.
                // 2) Live Shrine/Well hover highlight + activation depletion (icon & VFX off in Opened mode)
                //    in Act I Stony Field / Cold Plains.
                // 3) Acts I-V water, lava, ice & rotated reflective planes: Act II Arcane Sanctuary (74),
                //    Act III Durance of Hate Level 2 (101), Act IV River of Flame (107), Act V Crystalline Passage (113).
                let mut v = vec![
                    ("town-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("town-wp-press", 400, WaypointPress),
                    ("town-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-stony", 100, WaypointTravel { level: 4 }),
                    ("stony-wait", 300, AwaitLevel { level: 4 }),
                    ("stony-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("stony-cairn-nav", 200, BossNav { target: 17, action: 3 }),
                    ("stony-cairn-hover", 200, BossNav { target: 17, action: 1 }),
                    ("b27-cairn-hover", 900, Shot),
                    ("stony-cairn-press", 200, BossNav { target: 17, action: 2 }),
                    ("b27-cairn-lit", 900, Shot),
                    ("stony-clear-hover", 100, BossNav { target: 0, action: 10 }),
                ];
                for _ in 0..8 {
                    v.push(("stony-shrine-hunt", 750, ShrineHunt));
                }
                v.extend([
                    ("stony-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("stony-wp-press", 400, WaypointPress),
                    ("stony-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-arcane", 100, WaypointTravel { level: 74 }),
                    ("arcane-wait", 300, AwaitLevel { level: 74 }),
                    ("arcane-step", 200, WaypointGo { dx: 4, dy: 4 }),
                    ("b27-a2-arcane", 1200, Shot),
                    ("arcane-wp-press", 200, WaypointPress),
                    ("arcane-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-durance2", 100, WaypointTravel { level: 101 }),
                    ("durance2-wait", 300, AwaitLevel { level: 101 }),
                    ("durance2-step", 200, WaypointGo { dx: 6, dy: 6 }),
                    ("b27-a3-durance", 1200, Shot),
                    ("durance2-wp-press", 200, WaypointPress),
                    ("durance2-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-river", 100, WaypointTravel { level: 107 }),
                    ("river-wait", 300, AwaitLevel { level: 107 }),
                    ("river-step", 200, WaypointGo { dx: 6, dy: 6 }),
                    ("b27-a4-lava", 1200, Shot),
                    ("river-sel-tp", 100, BossNav { target: 54, action: 0 }),
                    ("chaos-enter", 200, BossNav { target: 108, action: 5 }),
                    ("seal1-nav", 200, BossNav { target: 392, action: 3 }),
                    ("seal1-hover", 200, BossNav { target: 392, action: 1 }),
                    ("b27-a4-seal-hover", 900, Shot),
                    ("seal1-press", 200, BossNav { target: 392, action: 2 }),
                    ("b27-a4-seal-after", 900, Shot),
                    ("chaos-wp-nav", 200, BossNav { target: 0, action: 6 }),
                    ("chaos-wp-press", 400, WaypointPress),
                    ("chaos-wp-menu", 300, AwaitWaypointMenu),
                    ("wp-icecave", 100, WaypointTravel { level: 113 }),
                    ("icecave-wait", 300, AwaitLevel { level: 113 }),
                    ("icecave-step", 200, WaypointGo { dx: 6, dy: 6 }),
                    ("b27-a5-icecave", 1200, Shot),
                    ("leave", 400, Leave),
                ]);
                return v;
            }
            _ => {}
        }
    }
    if std::env::var("D2R_MOVE_ENDGAME_AUDIT").is_ok_and(|v| v.trim() == "1") {
        // Single-launch 1920x1080 audit of Act I Catacombs Level 2 (35),
        // Act II Arcane Sanctuary (74), and Act III Travincal (83), finishing at Act IV Pandemonium Fortress (103)
        // so the next route starts beside the Act IV waypoint.
        return vec![
            ("start-wp-go1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("start-wp-go2", 1400, WaypointGo { dx: 0, dy: 0 }),
            ("start-wp-go3", 1400, WaypointGo { dx: 0, dy: 0 }),
            ("start-wp-go4", 1400, WaypointGo { dx: 0, dy: 0 }),
            ("start-wp-press", 1200, WaypointPress),
            ("start-wp-menu", 300, AwaitWaypointMenu),
            ("wp-cat2", 100, WaypointTravel { level: 35 }),
            ("cat2-wait", 300, AwaitLevel { level: 35 }),
            ("cat2-report", 0, Report),
            ("cat2-arrival", 1800, Shot),
            ("cat2-b", 1400, Shot),
            ("cat2-wp-press", 200, WaypointPress),
            ("cat2-wp-menu", 300, AwaitWaypointMenu),
            ("wp-arcane", 100, WaypointTravel { level: 74 }),
            ("arcane-wait", 300, AwaitLevel { level: 74 }),
            ("arcane-report", 0, Report),
            ("arcane-arrival", 1800, Shot),
            ("arcane-b", 1400, Shot),
            ("arcane-wp-press", 200, WaypointPress),
            ("arcane-wp-menu", 300, AwaitWaypointMenu),
            ("wp-travincal", 100, WaypointTravel { level: 83 }),
            ("travincal-wait", 300, AwaitLevel { level: 83 }),
            ("travincal-report", 0, Report),
            ("travincal-arrival", 1800, Shot),
            ("travincal-b", 1400, Shot),
            ("travincal-wp-press", 200, WaypointPress),
            ("travincal-wp-menu", 300, AwaitWaypointMenu),
            ("wp-a4-town", 100, WaypointTravel { level: 103 }),
            ("a4-town-wait", 300, AwaitLevel { level: 103 }),
            ("leave", 500, Leave),
        ];
    }
    if std::env::var("D2R_MOVE_ENDGAME_AUDIT").is_ok_and(|v| v.trim() == "3") {
        // Check three effects at 1920x1080.
        // 1. Arcane Sanctuary (74) with `stars.particles` screen-space starfield!
        // 2. River of Flame (107) -> Hadriel (`malachai`) with part-indexed multi-mesh wings (no white trapezoid!)
        //    + `vfx_act4_lava_vis_ash.particles` lava embers!
        // 3. Chaos Sanctuary (108) entrance with `doomknight3` Oblivion Knights admitted cleanly!
        return vec![
            ("a4-wp-go1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("a4-wp-go2", 1200, WaypointGo { dx: 0, dy: 0 }),
            ("a4-wp-press", 800, WaypointPress),
            ("a4-wp-menu", 300, AwaitWaypointMenu),
            ("wp-arcane", 100, WaypointTravel { level: 74 }),
            ("arcane-wait", 300, AwaitLevel { level: 74 }),
            ("arcane-report", 0, Report),
            ("arcane-stars", 2400, Shot),
            ("arcane-wp-press", 200, WaypointPress),
            ("arcane-wp-menu", 300, AwaitWaypointMenu),
            ("wp-river", 100, WaypointTravel { level: 107 }),
            ("river-wait", 300, AwaitLevel { level: 107 }),
            ("river-report", 0, Report),
            ("river-ne1", 400, GoFrom { dx: 0, dy: -22 }),
            ("river-ne2", 1600, GoFrom { dx: 0, dy: -46 }),
            ("river-hadriel-fixed", 1800, Shot),
            ("river-ne3", 200, GoFrom { dx: 0, dy: -82 }),
            ("river-ne4", 1800, GoFrom { dx: 0, dy: -118 }),
            ("river-ne5", 1800, GoFrom { dx: 0, dy: -155 }),
            ("chaos-sanctuary", 2000, Shot),
            ("leave", 500, Leave),
        ];
    }
    if std::env::var("D2R_MOVE_ENDGAME_AUDIT").is_ok_and(|v| v.trim() == "2") {
        // Single-launch 1920x1080 audit of Act III Durance of Hate Level 2 (101),
        // Act V Worldstone Keep Level 2 (129), and Act IV River of Flame (107) walking NE toward Hadriel & Chaos
        // Sanctuary (108)! Starts in Act IV Pandemonium Fortress (103) with WP in AOI.
        return vec![
            ("a4-wp-go1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("a4-wp-go2", 1200, WaypointGo { dx: 0, dy: 0 }),
            ("a4-wp-press", 800, WaypointPress),
            ("a4-wp-menu", 300, AwaitWaypointMenu),
            ("wp-durance2", 100, WaypointTravel { level: 101 }),
            ("durance2-wait", 300, AwaitLevel { level: 101 }),
            ("durance2-report", 0, Report),
            ("durance2-arrival", 1800, Shot),
            ("durance2-b", 1400, Shot),
            ("durance2-wp-press", 200, WaypointPress),
            ("durance2-wp-menu", 300, AwaitWaypointMenu),
            ("wp-wsk2", 100, WaypointTravel { level: 129 }),
            ("wsk2-wait", 300, AwaitLevel { level: 129 }),
            ("wsk2-report", 0, Report),
            ("wsk2-arrival", 1800, Shot),
            ("wsk2-b", 1400, Shot),
            ("wsk2-wp-press", 200, WaypointPress),
            ("wsk2-wp-menu", 300, AwaitWaypointMenu),
            ("wp-river", 100, WaypointTravel { level: 107 }),
            ("river-wait", 300, AwaitLevel { level: 107 }),
            ("river-report", 0, Report),
            ("river-arrival", 1800, Shot),
            // Walk NE along the River of Flame lava bridge toward Hadriel (monstats 405) & Chaos Sanctuary (108).
            ("river-ne1", 200, GoFrom { dx: 0, dy: -22 }),
            ("river-ne2", 1600, GoFrom { dx: 0, dy: -46 }),
            ("river-hadriel", 1800, Shot),
            ("river-ne3", 200, GoFrom { dx: 0, dy: -72 }),
            ("chaos-entrance", 2000, Shot),
            ("leave", 500, Leave),
        ];
    }
    if std::env::var("D2R_MOVE_DUNGEON_AUDIT").is_ok_and(|v| v.trim() == "3") {
        // Starts directly in Act II Lut Gholein (40), walks to the nearest live
        // UNIT_TILE dungeon warp (Sewers Level 1 / Harem Level 1), hovers it, enters it (proving our same-act
        // dungeon warp world-reopen fix!), captures the rendered dungeon interior, and opens a container in 3D!
        return vec![
            ("a2-warp-hover", 400, DungeonInteract { kind: 3 }),
            ("a2-warp-hover-shot", 500, Shot),
            ("a2-warp-enter", 200, DungeonInteract { kind: 2 }),
            ("dungeon-arrived-a", 7500, Shot),
            ("dungeon-cont", 200, DungeonInteract { kind: 1 }),
            ("dungeon-cont-shot", 1000, Shot),
            ("leave", 500, Leave),
        ];
    }
    if std::env::var("D2R_MOVE_DUNGEON_AUDIT").is_ok_and(|v| v.trim() == "2") {
        // Use a fixed dungeon entrance for the same-act transition.
        // Act I WP -> Lut Gholein (40) -> approach & hover Palace->Harem Level 1 UNIT_TILE stairs warp ->
        // press (0x13 type=5) -> reopen world into Harem Level 1 (50) -> capture Harem interior + container open!
        return vec![
            ("a1-wp-go1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("a1-wp-go2", 1200, WaypointGo { dx: 0, dy: 0 }),
            ("a1-wp-go3", 1200, WaypointGo { dx: 0, dy: 0 }),
            ("a1-wp-press", 2500, WaypointPress),
            ("a1-wp-menu", 300, AwaitWaypointMenu),
            ("wp-to-a2", 100, WaypointTravel { level: 40 }),
            ("a2-wait", 300, AwaitLevel { level: 40 }),
            ("a2-warp-hover", 400, DungeonInteract { kind: 3 }),
            ("a2-warp-hover-shot", 500, Shot),
            ("a2-warp-enter", 200, DungeonInteract { kind: 2 }),
            ("harem1-wait", 300, AwaitLevel { level: 50 }),
            ("harem1-arrival", 900, Shot),
            ("harem1-cont", 200, DungeonInteract { kind: 1 }),
            ("harem1-cont-shot", 900, Shot),
            ("leave", 500, Leave),
        ];
    }
    if std::env::var("D2R_MOVE_DUNGEON_AUDIT").is_ok_and(|v| v.trim() == "1") {
        // Exercise NPC dialogue and dungeon interactions in one launch.
        // 1. Live NPC Greeting + Talk Introduction + Gossip + clean voice stop (Warriv 155 right beside A1 spawn).
        // 2. Jail Level 1 (29): interior lighting/walls, live chest open + object_chest_large 3D sound,
        //    live Iron Gate door hover/open + object_door_metal_open 3D sound, 0 withheld dungeon monsters,
        //    and live dungeon stairs warp (UNIT_TILE) hover tooltip + click + level transition into Barracks (28)!
        return vec![
            // Part 1: Warriv (155, right next to Act I spawn bonfire) greeting -> Talk -> Intro -> Gossip -> Close
            ("warriv-go", 200, VendorGo { class: 155 }),
            ("warriv-talk", 200, VendorTalk { class: 155 }),
            ("warriv-menu", 400, VendorMenu),
            ("warriv-menu-shot", 250, Shot),
            ("warriv-open-talk", 250, NpcTalkOpen),
            ("warriv-intro", 250, NpcTalkRow { gossip: false }),
            ("warriv-intro-shot", 500, Shot),
            ("warriv-intro-done", 200, NpcTalkDone),
            ("warriv-gossip", 250, NpcTalkRow { gossip: true }),
            ("warriv-gossip-shot", 500, Shot),
            ("warriv-close", 250, NpcMenuCancel),
            // Part 2: Act I WP -> Jail Level 1 (29) -> Arrival, Chest, Door, Dungeon Stairs Warp!
            ("a1-wp-go1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("a1-wp-go2", 1200, WaypointGo { dx: 0, dy: 0 }),
            ("a1-wp-go3", 1200, WaypointGo { dx: 0, dy: 0 }),
            ("a1-wp-press", 2500, WaypointPress),
            ("a1-wp-menu", 300, AwaitWaypointMenu),
            ("wp-to-jail1", 100, WaypointTravel { level: 29 }),
            ("jail1-wait", 300, AwaitLevel { level: 29 }),
            ("jail1-arrival", 900, Shot),
            ("jail1-chest", 200, DungeonInteract { kind: 1 }),
            ("jail1-chest-shot", 800, Shot),
            ("jail1-door", 200, DungeonInteract { kind: 0 }),
            ("jail1-door-shot", 1000, Shot),
            ("jail1-warp-hover", 200, DungeonInteract { kind: 3 }),
            ("jail1-warp-hover-shot", 500, Shot),
            ("jail1-warp-enter", 200, DungeonInteract { kind: 2 }),
            ("jail1-warp-arrived", 3200, Shot),
            ("leave", 500, Leave),
        ];
    }
    if std::env::var("D2R_MOVE_HARRO_AUDIT").is_ok_and(|v| v.trim() == "2") {
        // Buy Scroll of Town Portal (`tsc`) from Malah (513), visit Larzuk (511),
        // then take Harrogath WP to Act I Rogue Encampment (level 1) so the follow-up Town Portal capture runs cleanly.
        return vec![
            ("malah-go", 200, VendorGo { class: 513 }),
            ("malah-talk", 200, VendorTalk { class: 513 }),
            ("malah-menu", 400, VendorMenu),
            ("malah-trade", 100, VendorChoose),
            ("malah-store", 300, VendorStore),
            ("malah-buy-tsc", 100, VendorBuy),
            ("malah-close", 600, VendorClose),
            ("harro-wp-go1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-go2", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-go3", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-go4", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-larzuk-go", 200, VendorGo { class: 511 }),
            ("harro-larzuk", 1200, Shot),
            ("harro-wp-back1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-back2", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-back3", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-press", 400, WaypointPress),
            ("harro-wp-menu", 300, AwaitWaypointMenu),
            ("harro-wp-to-a1", 100, WaypointTravel { level: 1 }),
            ("harro-wp-a1-wait", 300, AwaitLevel { level: 1 }),
            ("leave", 600, Leave),
        ];
    }
    if std::env::var("D2R_MOVE_HARRO_AUDIT").is_ok_and(|v| v.trim() == "1") {
        // Single-launch Act V Harrogath full town audit.
        // Walk to Harrogath Waypoint first (brings all 5 town NPCs into AOI), then visit Cain 520,
        // Qual-Kehk 515, Anya 512, Larzuk 511, and Malah 513.
        return vec![
            ("harro-wp-go1", 200, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-go2", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-go3", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-wp-go4", 1500, WaypointGo { dx: 0, dy: 0 }),
            ("harro-cain-go", 200, VendorGo { class: 520 }),
            ("harro-cain", 1200, Shot),
            ("harro-qualkehk-go", 200, VendorGo { class: 515 }),
            ("harro-qualkehk", 1200, Shot),
            ("harro-anya-go", 200, VendorGo { class: 512 }),
            ("harro-anya", 1200, Shot),
            ("harro-larzuk-go", 200, VendorGo { class: 511 }),
            ("harro-larzuk", 1200, Shot),
            ("leave", 600, Leave),
        ];
    }
    let mut v = vec![
        ("start-a", 1500, Shot),
        ("start-b", 2500, Shot),
        ("onto the waypoint", 0, WaypointGo { dx: 0, dy: 0 }),
        ("onto the waypoint", 1500, WaypointGo { dx: 0, dy: 0 }),
        // Walk two extra legs to reach the waypoint about 46 subtiles from the Harrogath start before pressing.
        ("onto the waypoint", 1500, WaypointGo { dx: 0, dy: 0 }),
        ("onto the waypoint", 1500, WaypointGo { dx: 0, dy: 0 }),
    ];
    for level in levels {
        let name: &'static str = Box::leak(format!("lvl{level}").into_boxed_str());
        let a: &'static str = Box::leak(format!("lvl{level}-a").into_boxed_str());
        let b: &'static str = Box::leak(format!("lvl{level}-b").into_boxed_str());
        v.extend([
            (name, 1500, WaypointPress),
            (name, 300, AwaitWaypointMenu),
            (name, 100, WaypointTravel { level }),
            (name, 300, AwaitLevel { level }),
            (name, 0, Report),
            (a, 2500, Shot),
        ]);
        if hover {
            let h: &'static str = Box::leak(format!("lvl{level}-hover").into_boxed_str());
            let m: &'static str = Box::leak(format!("lvl{level}-menu").into_boxed_str());
            v.extend([
                (name, 100, WaypointGo { dx: 4, dy: 4 }),
                (name, 1500, WaypointHover { on: true }),
                (h, 400, Shot),
                (name, 100, WaypointPress),
                (name, 300, AwaitWaypointMenu),
                (m, 300, Shot),
                (name, 0, WaypointHover { on: false }),
                (name, 100, WaypointClose),
            ]);
            if level == 103 {
                // Walk near Tyrael (monstats 367) in Pandemonium Fortress to frame Tyrael + wings + Act IV town NPCs.
                v.extend([
                    ("a4-tyrael-go", 300, VendorGo { class: 367 }),
                    ("lvl103-tyrael", 1200, Shot),
                ]);
            }
        } else {
            v.push((b, 3000, Shot));
        }
    }
    v.push(("leave", 800, Leave));
    v
}

/// `vendorshrine`: the `vendor` run, then the Act I waypoint (scripted hover, press, menu) to the Cold Plains and the
/// shrine hunt: the town services, the waypoint hover label and the shrine type overlay in one launch.
fn vendor_shrine_steps() -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    let mut v = vendor_steps();
    v.pop();
    v.extend([
        ("a1 onto the waypoint", 100, WaypointGo { dx: 0, dy: 0 }),
        ("a1 walk away", 2500, WaypointGo { dx: 6, dy: 6 }),
        ("a1 hover", 1200, WaypointHover { on: true }),
        ("a1-hover", 400, Shot),
        ("a1 press", 100, WaypointPress),
        ("a1 menu", 300, AwaitWaypointMenu),
        ("a1-menu", 300, Shot),
        ("a1 hover off", 0, WaypointHover { on: false }),
        ("travel 3", 100, WaypointTravel { level: 3 }),
        ("cold plains arrival", 300, AwaitLevel { level: 3 }),
    ]);
    for _ in 0..ROWS_HUNTS {
        v.push(("shrine hunt", 1000, ShrineHunt));
    }
    v.push(("leave", 800, Leave));
    v
}
/// `rows` / `vendor`: the script's limit from its first tick (`D2R_MOVE_DEADLINE_MS`): the GPU hold stays under 60 s.
fn deadline_ms() -> u64 {
    std::env::var("D2R_MOVE_DEADLINE_MS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(50_000)
}

/// `vendor` starts at Charsi (monstats 154) in Act I. `D2R_MOVE_VENDOR_CLASS` selects another NPC.
/// Check Talk, Trade/Repair, stock, buy, sell, Repair All and close, with a `-ui` shot at each step.
/// The transaction, item and gold handlers log the results.
fn vendor_steps() -> Vec<(&'static str, u64, Move)> {
    use Move::*;
    let class = std::env::var("D2R_MOVE_VENDOR_CLASS").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(154);
    vec![
        ("vendor-start", 300, Shot),
        ("vendor go", 0, VendorGo { class }),
        ("vendor talk", 200, VendorTalk { class }),
        ("vendor menu", 500, VendorMenu),
        ("vendor-menu", 400, Shot),
        ("vendor choose", 100, VendorChoose),
        ("vendor store", 300, VendorStore),
        ("vendor-store", 600, Shot),
        ("vendor buy", 100, VendorBuy),
        ("vendor-bought", 1500, Shot),
        ("vendor sell", 100, VendorSell),
        ("vendor-sold", 1500, Shot),
        ("vendor repair", 100, VendorRepairAll),
        ("vendor-repaired", 1500, Shot),
        ("vendor close", 100, VendorClose),
        ("vendor-closed", 1000, Shot),
        ("leave", 800, Leave),
    ]
}
/// `vendor`: [`Move::VendorGo`] ends this many sub-tiles (Chebyshev) from the NPC; the run to the unit then has a
/// short path.
pub const VENDOR_NEAR: i32 = 5;
/// Closer than this to the last waypoint subtile, a missing binding is reported instead of walked to.
pub const WAYPOINT_LOST_NEAR: i32 = 4;
/// `rows`: an [`Move::AwaitLevel`] step repeats at most this often.
pub const AWAIT_RETRY_MS: u64 = 300;
/// The longest a step waits for the previous shot's frame.
pub const SHOT_WAIT_MAX_MS: u64 = 3000;
/// The step after a `Shot` waits for its frame (`D2R_MOVE_SHOT_WAIT=0` off).
pub fn shot_wait_on() -> bool {
    std::env::var("D2R_MOVE_SHOT_WAIT").map_or(true, |v| v.trim() != "0")
}

/// `shrine`: the hunt's choice (module notes). `shrines`: (subtile, unused and selectable); `rooms`: the revealed rooms'
/// centres of the level. A shrine in reach is pressed, a farther one approached; else the room farthest from `origin`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hunt {
    Press(usize),
    Approach(usize, (u16, u16)),
    Explore((u16, u16)),
    Nothing,
}

pub fn hunt(here: (u16, u16), origin: (u16, u16), shrines: &[([i32; 2], bool)], rooms: &[(u16, u16)]) -> Hunt {
    let gap = |p: [i32; 2], q: (u16, u16)| (p[0] - i32::from(q.0)).abs().max((p[1] - i32::from(q.1)).abs());
    if let Some((i, p, d)) = shrines.iter().enumerate().filter(|(_, s)| s.1).map(|(i, s)| (i, s.0, gap(s.0, here))).min_by_key(|s| s.2) {
        let at = (p[0].clamp(0, 65535) as u16, p[1].clamp(0, 65535) as u16);
        return if d <= SHRINE_REACH { Hunt::Press(i) } else { Hunt::Approach(i, at) };
    }
    rooms.iter().copied().max_by_key(|&r| gap([i32::from(r.0), i32::from(r.1)], origin)).map_or(Hunt::Nothing, Hunt::Explore)
}

/// `waypoint`: only the [`WAYPOINT_CELLS`] steps of [`stash_steps`], then Leave (a short hold).
fn waypoint_steps() -> Vec<(&'static str, u64, Move)> {
    let mut v: Vec<_> = stash_steps().into_iter().filter(|s| !matches!(s.2, Move::StashGo { .. } | Move::StashPress | Move::StashClose)).collect();
    // the first cell follows the run from the act's start point: two more legs first
    let first = v[0].clone();
    v.insert(1, (first.0, STASH_GO_MS, first.2.clone()));
    v.insert(1, (first.0, STASH_GO_MS, first.2));
    v
}

/// Repeated confirmations while a cast is in flight do not count as a reversal.
#[cfg(feature = "world")]
#[derive(Debug, Default)]
struct RoomProgress {
    step: (usize, u16),
    last: Option<(u16, u16)>,
    before: Option<(u16, u16)>,
    same: u32,
    back: u32,
    warp: Option<(u16, u16)>,
    local: bool,
    refresh: bool,
}

#[derive(Debug, Default)]
pub struct MoveScript {
    #[cfg(feature = "world")]
    rooms: RoomProgress,
    /// When an `AwaitLevel` step first saw its level ready, and whether a
    /// loading screen covered the world since.
    arrive: Option<(u64, bool)>,
    first: Option<u64>,
    ready_since: Option<u64>,
    started: bool,
    /// The index of the next step and when the last one ran.
    at: usize,
    step_ms: u64,
    done: bool,
    /// The commands the lane wrote since the current step began (`sent`).
    sent: Vec<String>,
    /// The name of the step whose commands `sent` collects.
    name: Option<&'static str>,
    /// `run-out`: leave the town first; when the walk-out began and its last leg.
    out: bool,
    walkout: Option<(u64, u64)>,
    /// drharro test driver (`camp`): the walk-out ends on the room under the hero, not the room set.
    pub hero_out: bool,
    /// The strip folder and the next strip frame (ms since the start).
    dump: Option<std::path::PathBuf>,
    next_dump: u64,
    /// Use the generated Camp/Moor walk-out plan even when no Moor room is revealed at spawn.
    pub plan: crate::cast_script::WalkPlan,
    /// `stash`: the Bank steps instead of [`STEPS`].
    stash: Option<Vec<(&'static str, u64, Move)>>,
    /// `shrine`: where the hunt began, and when the shrine was pressed.
    pub hunt_origin: Option<(u16, u16)>,
    /// Last confirmed waypoint subtile. The server removes the object while the hero
    /// stands at a vendor out of its room range; the waypoint steps walk back here until 0x51 binds it again.
    pub waypoint_seen: Option<[i32; 2]>,
    shrine_pressed: Option<u64>,
    /// drharro test driver: zig-zag legs walked after the shrine press.
    walk_legs: u32,
    /// drharro test driver: exploration targets the hero made no progress toward (skipped by the hunt), and the
    /// current target with the position and the count of hunt steps without progress.
    pub hunt_skip: Vec<(u16, u16)>,
    hunt_stall: Option<((u16, u16), (u16, u16), u32)>,
    /// `vendor`: the bag item ids when the store opened (the sale takes the item the buy added).
    pub bag: Vec<u32>,
    /// `rows` / `vendor`: the script leaves this long after its first tick (a stuck wait must not hold the GPU).
    deadline: Option<u64>,
    /// gate: the repeating step and since when it repeats ([`step_timeout_ms`]).
    retry: Option<(usize, u64)>,
    imp_watch: Option<imp_watch::Watch>,
    wp_progress: waypoint_progress::Watch,
    /// gate: the bag item the last drop step dropped ([`Move::DropCheck`]).
    pub drop: Option<u32>,
    /// gate: the container pressed by the active container-open attempt ([`Move::ChestCheck`]).
    container: Option<crate::stash_pick::ObjectKey>,
    /// gate: the running approach (step name, its progress: closest straight distance and shortest route left
    /// so far, when either last shrank; stall `crate::gate_approach::Progress`).
    pub approach: Option<(&'static str, crate::gate_approach::Progress)>,
    /// The alternating sends of one far run leg (`crate::gate_approach::FlipWatch`).
    pub flip: crate::gate_approach::FlipWatch,
    /// gate-roof 1210: the Teleport escapes of the running approach from a blocking pack
    /// (`crate::gate_block::EscapeWatch`).
    pub escape: crate::gate_block::EscapeWatch,
    /// gate-flakes 1210: the spot the running `RoofWalk` step chose on its first tick (step name, asked spot, spot).
    pub depth_spot: Option<(&'static str, (u16, u16), (u16, u16))>,
    /// gate: the roof box the running [`Move::Roof`] step heads for (step name, box id, centre).
    pub roof_target: Option<(&'static str, String, (u16, u16))>,
    /// gate: the last roof box a [`Move::Roof`] step entered or gave up (id, centre).
    pub roof: Option<(String, (u16, u16))>,
    /// gate: the roof boxes entered or given up in this session.
    pub roof_done: Vec<String>,
    /// gate: (level, position) where the first [`Move::Roof`] step since the last
    /// [`Move::RoofHome`] started.
    pub roof_origin: Option<(u16, (u16, u16))>,
    /// gate: the map-plan chest preset the running [`Move::Chest`] step heads for (step name, act subtile).
    pub chest_plan: Option<(&'static str, (u16, u16))>,
    /// gate: map-plan chest presets reached without a live container there.
    pub chest_tried: Vec<(u16, u16)>,
    /// Last `Shot` frame and request time. The next step waits for it ([`Self::shot_pending`]).
    shot_wait: Option<(std::path::PathBuf, u64)>,
    /// The running `Item` step and the last item it dropped (`crate::item_parity`).
    pub item_parity: crate::item_parity::Pending,
    /// travel: the movement commands written since the last arrival while no step ran.
    pub stray: Vec<String>,
    /// travel: the last travel step (name, when it ran) and the ms from it to the arrival it led to.
    go: Option<(&'static str, u64)>,
    pub travel_ms: Option<u64>,
    /// travel: the running `TownPortal` step's first tick.
    pub portal_cast: Option<u64>,
    /// travel: where the last `TownPortal` step's portal stood (act subtiles); the owner's return through it
    /// closes the pair, so the return lands beside this spot with no portal object left.
    pub portal_spot: Option<[f32; 2]>,
    /// travel: the last repeat of the running `TownPortal` step's use (no portal after the first).
    pub portal_recast: Option<u64>,
}

/// An `AwaitLevel` step waits for a ready level this long for its loading screen to show; a travel
/// whose screen never covers the world arrives after it.
pub const ARRIVE_SCREEN_GRACE_MS: u64 = 1500;

/// Off switch of [`MoveScript::arrive_settled`] (`D2R_ARRIVE_AFTER_SCREEN=0`: the level
/// test alone, as before).
pub fn arrive_after_screen_on() -> bool {
    std::env::var("D2R_ARRIVE_AFTER_SCREEN").map_or(true, |v| v.trim() != "0")
}

impl MoveScript {
    /// Keep a working local route after leaving a room-hop loop. A plan can
    /// replace the live warp outside its room range. Match the same eight-subtile
    /// tolerance used by the warp press, and never carry this into another step.
    #[cfg(feature = "world")]
    pub(crate) fn room_attempt(
        &mut self,
        level: u16,
        here: (u16, u16),
        dest: (u16, u16),
        live: bool,
        route_ready: impl FnOnce() -> bool,
    ) -> (u32, bool, bool) {
        let w = &mut self.rooms;
        let step = (self.at, level);
        if w.step != step || w.warp.is_some_and(|(x, y)| x.abs_diff(dest.0).max(y.abs_diff(dest.1)) > 8) {
            *w = RoomProgress { step, ..Default::default() };
        }
        if live {
            w.warp = Some(dest);
        }
        if w.last == Some(here) {
            w.same += 1;
        } else {
            w.same = 0;
            w.back = if w.before == Some(here) { w.back + 1 } else { 0 };
            w.before = w.last.replace(here);
        }
        let undo = w.back >= 4;
        // A confirmed move normally ends the reversal fallback. Give a local
        // route that was actually usable one more turn to refresh at its new
        // origin. If the route is lost, the next attempt resumes room routing.
        let eligible = w.same < 4 && w.warp.is_some();
        let working = eligible && (undo || w.local || w.refresh) && route_ready();
        let keep = eligible && (w.local || (w.refresh && working));
        w.refresh = eligible && (undo || w.local) && !working;
        w.local = working;
        (w.same, undo, keep && !undo)
    }

    /// The destination can be ready before its loading screen appears. Wait for the world to
    /// return if the screen covers it. Otherwise allow [`ARRIVE_SCREEN_GRACE_MS`] so the
    /// old level's last frame cannot immediately satisfy the arrival check.
    pub fn arrive_settled(&mut self, now: u64, ready: bool, world_shown: bool) -> bool {
        if !ready {
            self.arrive = None;
            return false;
        }
        let state = self.arrive.get_or_insert((now, false));
        if !world_shown {
            state.1 = true;
            return false;
        }
        if state.1 || now.saturating_sub(state.0) >= ARRIVE_SCREEN_GRACE_MS {
            self.arrive = None;
            return true;
        }
        false
    }

    pub fn from_env() -> Option<Self> {
        let mut script = Self::from_env_steps()?;
        if script.dump.is_none() {
            // The strip in every mode (it was only armed for `run` / `run-out`).
            script.dump = std::env::var_os(DUMP_ENV).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
            if let Some(d) = &script.dump {
                if let Err(e) = std::fs::create_dir_all(d) {
                    eprintln!("move script: dump dir {}: {e}", d.display());
                }
                eprintln!("move script: strip {}", d.display());
            }
        }
        Some(script)
    }

    fn from_env_steps() -> Option<Self> {
        let v = std::env::var(ENV).ok()?;
        let out = match v.trim() {
            "run" => false,
            "run-out" => true,
            "stash" => {
                eprintln!("move script: Bank side run armed ({} cells)", STASH_CELLS.len());
                return Some(Self { stash: Some(stash_steps()), ..Self::default() });
            }
            "stashbehind" => {
                eprintln!("move script: Bank behind run armed ({} cells)", STASH_BEHIND_CELLS.len());
                return Some(Self { stash: Some(stash_behind_steps()), ..Self::default() });
            }
            "act4" => {
                eprintln!("move script: waypoint travel to the Pandemonium Fortress armed");
                return Some(Self { stash: Some(act4_steps()), ..Self::default() });
            }
            "shrine" => {
                eprintln!("move script: waypoint travel and shrine hunt armed");
                return Some(Self { stash: Some(shrine_steps()), ..Self::default() });
            }
            "rows" => {
                eprintln!("move script: batched user rows armed (Act I minimap and waypoint, Act IV, Harrogath, shrine)");
                return Some(Self { stash: Some(rows_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "barb" => {
                eprintln!("move script: Barbarian Harrogath and Frigid Highlands run armed");
                return Some(Self { stash: Some(barb_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "depth" => {
                eprintln!("move script: actor-behind-object depth run armed (Act IV brazier and pillars, Harrogath, Lut Gholein, Rogue Encampment)");
                return Some(Self { stash: Some(depth_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "maps" => {
                eprintln!("move script: batched map run armed (waypoints {:?})", std::env::var("D2R_MOVE_MAPS").ok());
                return Some(Self { stash: Some(maps_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "auras" => {
                eprintln!("move script: aura feet run armed (auras {:?})", std::env::var("D2R_MOVE_AURAS").ok());
                return Some(Self { stash: Some(aura_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "vendorshrine" => {
                eprintln!("move script: connected vendor run, then the Act I waypoint to the Cold Plains shrine hunt");
                return Some(Self { stash: Some(vendor_shrine_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "vendor" => {
                eprintln!("move script: connected vendor run armed (talk, Trade/Repair, buy, sell, Repair All, close)");
                return Some(Self { stash: Some(vendor_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "camp" => {
                eprintln!("move script: camp run armed (stand, swap, stand, swap back, stand, cast in town, walk out, cast outside)");
                return Some(Self { stash: Some(camp_steps()), deadline: Some(deadline_ms()), ..Self::default() });
            }
            "swap" => {
                eprintln!("move script: weapon-set swap run armed (stand, swap, stand, swap back, stand)");
                return Some(Self { stash: Some(swap_steps()), ..Self::default() });
            }
            "steps" => {
                // gate: the release gate's route (`scripts/release_gate.py`), read from `D2R_MOVE_STEPS`.
                let Some(path) = std::env::var_os(STEPS_ENV) else {
                    eprintln!("move script: gate route: {STEPS_ENV} is not set; off");
                    return None;
                };
                let path = std::path::PathBuf::from(path);
                return match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| parse_steps(&t)) {
                    Ok(steps) => {
                        eprintln!("move script: gate route armed ({} steps from {}, step timeout {:?} ms)", steps.len(), path.display(), step_timeout_ms());
                        Some(Self { stash: Some(steps), deadline: Some(deadline_ms()), ..Self::default() })
                    }
                    Err(e) => {
                        eprintln!("move script: gate route {}: {e}; off", path.display());
                        None
                    }
                };
            }
            "waypoint" => {
                eprintln!("move script: waypoint run armed ({} cells)", WAYPOINT_CELLS.len());
                return Some(Self { stash: Some(waypoint_steps()), ..Self::default() });
            }
            _ => {
                eprintln!("move script: {ENV}={v:?} is not \"run\" or \"run-out\"; off");
                return None;
            }
        };
        let dump = std::env::var_os(DUMP_ENV).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
        if let Some(d) = &dump
            && let Err(e) = std::fs::create_dir_all(d)
        {
            eprintln!("move script: dump dir {}: {e}", d.display());
        }
        eprintln!("move script: run-key run armed ({} steps{}), strip {}", STEPS.len(), if out { ", after a walk-out into level 2" } else { ", in town" },
            dump.as_ref().map_or("off".into(), |d| d.display().to_string()));
        Some(Self { out, dump, ..Self::default() })
    }

    /// The step due now, if one is. Leave also when the world never got ready.
    pub fn tick(&mut self, now: u64, feed: &CastFeed, position: Option<(u16, u16)>, in_town: Option<bool>) -> Option<(&'static str, Move)> {
        if self.done {
            return None;
        }
        let first = *self.first.get_or_insert(now);
        if !self.started {
            if feed.ready() && position.is_some() {
                let since = *self.ready_since.get_or_insert(now);
                if now >= since + READY_HOLD_MS {
                    eprintln!("move script: world ready, starting at {now} ms (position {position:?})");
                    self.started = true;
                    self.step_ms = now;
                }
            } else {
                self.ready_since = None;
                if now >= first + READY_TIMEOUT_MS {
                    eprintln!("move script: the world was not ready in {} s; leaving", READY_TIMEOUT_MS / 1000);
                    self.done = true;
                    return Some(("leave (not ready)", Move::Leave));
                }
            }
            return None;
        }
        self.strip(now, feed);
        if let Some(limit) = self.deadline
            && now >= first + limit
        {
            let step = self.stash.as_deref().and_then(|s| s.get(self.at)).map_or("end", |s| s.0);
            eprintln!("move script: deadline {} ms reached at step {} ({step}); leaving", limit, self.at);
            self.done = true;
            return Some(("leave (deadline)", Move::Leave));
        }
        if let Some(at) = self.shrine_pressed
            && now >= at + shrine_hold_ms()
        {
            eprintln!("move script: {} ms after the shrine press; leaving", now - at);
            self.done = true;
            return Some(("leave (after the shrine)", Move::Leave));
        }
        if self.out {
            let (since, last) = *self.walkout.get_or_insert((now, 0));
            if in_town == Some(false) {
                eprintln!("move script: out of the town at {now} ms after {} ms (position {position:?})", now - since);
                self.out = false;
                self.step_ms = now;
                return None;
            }
            if now >= since + WALKOUT_TIMEOUT_MS {
                eprintln!("move script: still in the town after {} s; leaving", WALKOUT_TIMEOUT_MS / 1000);
                self.done = true;
                return Some(("leave (walk-out failed)", Move::Leave));
            }
            if last == 0 || now >= last + WALKOUT_LEG_MS {
                self.walkout = Some((since, now.max(1)));
                return Some(("walk-out", Move::WalkOut));
            }
            return None;
        }
        let steps: &[(&'static str, u64, Move)] = self.stash.as_deref().unwrap_or(&STEPS);
        let &(name, after, step) = steps.get(self.at)?;
        if now < self.step_ms + after {
            return None;
        }
        self.at += 1;
        self.step_ms = now;
        self.done = self.at >= steps.len();
        if is_travel_step(name, step) {
            self.go = Some((name, now));
            self.travel_ms = None;
        }
        if is_chest_attempt(step) {
            // Reset before dispatch, including retries that find no position or target.
            self.container = None;
        }
        Some((name, step))
    }

    /// The strip frame due at `now` (module notes), from the start until the last step.
    fn strip(&mut self, now: u64, feed: &CastFeed) {
        let (Some(dir), Some(start)) = (&self.dump, self.ready_since.map(|s| s + READY_HOLD_MS)) else { return };
        let t = now.saturating_sub(start);
        if t >= self.next_dump {
            feed.dump(dir.join(format!("t{t:06}.png")));
            let every = if self.shrine_pressed.is_some() { SHRINE_STRIP_MS } else { dump_ms() };
            self.next_dump = (t / every + 1) * every;
        }
    }

    /// `shrine`: the press was sent at `now`; the strip takes [`SHRINE_STRIP_MS`] frames from here.
    pub fn shrine_pressed(&mut self, now: u64) {
        if self.shrine_pressed.is_none() {
            self.shrine_pressed = Some(now);
            if let Some(start) = self.ready_since.map(|s| s + READY_HOLD_MS) {
                self.next_dump = now.saturating_sub(start);
            }
        }
    }

    /// drharro test driver (`camp`): begin the walk-out now ([`Move::WalkOutHero`]).
    pub fn walk_out_hero(&mut self) {
        self.out = true;
        self.hero_out = true;
        self.walkout = None;
    }

    /// Record a container actually pressed by the running container-open attempt.
    pub fn record_chest_press(&mut self, key: crate::stash_pick::ObjectKey) {
        self.container = Some(key);
        self.chest_plan = None;
    }

    /// Consume the pressed container for [`Move::ChestCheck`].
    pub fn take_chest_press(&mut self) -> Option<crate::stash_pick::ObjectKey> {
        self.container.take()
    }

    /// `rows`: the step that just ran runs again after [`AWAIT_RETRY_MS`] (an unmet [`Move::AwaitLevel`]).
    pub fn again(&mut self, now: u64) {
        self.again_with_limit(now, step_timeout_ms());
    }

    fn again_with_limit(&mut self, now: u64, limit: Option<u64>) {
        if let Some(limit) = limit
            && self.at > 0
        {
            let at = self.at - 1;
            // An approach step (its progress is named after it) gets the distance budget of its first sample
            // (or of its first route answer when that is longer, gate-flakes 1210).
            let step = self.stash.as_deref().and_then(|v| v.get(at)).map(|v| v.0);
            let limit = match self.approach {
                Some((n, p)) if Some(n) == step => crate::gate_approach::approach_budget_ms(limit, p.budget_d),
                _ => limit,
            };
            match self.retry {
                Some((s, since)) if s == at => {
                    if now >= since + limit {
                        let name = self.stash.as_deref().and_then(|v| v.get(at)).map_or("?", |v| v.0);
                        eprintln!("move script: gate step {at} ({name}) timed out after {} ms; continuing", now - since);
                        self.retry = None;
                        // Fail fast: without the travel or arrival the rest of the scenario cannot pass; go on to the next one.
                        if let Some((sc, step)) = name.split_once('.')
                            && TRAVEL_STEPS.contains(&step)
                            && let Some(steps) = self.stash.as_deref()
                        {
                            let skip = skip_scenario(steps, self.at, sc);
                            if skip > 0 {
                                eprintln!("move script: gate skipping the {skip} remaining {sc} steps (no arrival after {step})");
                                self.at += skip;
                            }
                        }
                        return;
                    }
                }
                _ => self.retry = Some((at, now)),
            }
        }
        if self.at > 0 {
            self.at -= 1;
            self.done = false;
            let after = self.stash.as_deref().and_then(|s| s.get(self.at)).map_or(0, |s| s.1);
            self.step_ms = (now + AWAIT_RETRY_MS).saturating_sub(after);
        }
    }

    /// `rows`: a frame after the UI pass, named after the step (`NN-<name>-ui.png`).
    pub fn shot(&mut self, feed: &CastFeed, name: &str, now: u64) -> Option<std::path::PathBuf> {
        let path = self.dump.as_ref()?.join(format!("{:02}-{}-ui.png", self.at, name.replace(' ', "-")));
        if shot_wait_on() {
            // A stale frame of an earlier run must not release the wait.
            let _ = std::fs::remove_file(&path);
            self.shot_wait = Some((path.clone(), now));
        }
        feed.dump(path.clone());
        Some(path)
    }

    /// A `Shot` is copied on a later frame. Delay actions such as closing the automap until
    /// the PNG exists or [`SHOT_WAIT_MAX_MS`] expires. The caller retries while this returns true.
    pub fn shot_pending(&mut self, now: u64) -> bool {
        let Some((path, at)) = self.shot_wait.as_ref() else { return false };
        if path.exists() || now >= at + SHOT_WAIT_MAX_MS {
            if !path.exists() {
                eprintln!("move script: shot {} not written after {SHOT_WAIT_MAX_MS} ms; the script goes on", path.display());
            }
            self.shot_wait = None;
            return false;
        }
        true
    }

    /// `shrine`: whether the press was sent.
    pub fn shrine_done(&self) -> bool {
        self.shrine_pressed.is_some()
    }

    /// drharro test driver: an exploration step toward `target` from `here`; after [`HUNT_STALL_STEPS`] steps
    /// within [`HUNT_STALL_NEAR`] subtiles of the same spot the target is skipped (true: skipped now).
    pub fn hunt_progress(&mut self, target: (u16, u16), here: (u16, u16)) -> bool {
        let near = |a: (u16, u16), b: (u16, u16)| (i32::from(a.0) - i32::from(b.0)).abs().max((i32::from(a.1) - i32::from(b.1)).abs()) <= HUNT_STALL_NEAR;
        let count = match self.hunt_stall {
            Some((t, at, n)) if t == target && near(at, here) => n + 1,
            _ => {
                self.hunt_stall = Some((target, here, 0));
                return false;
            }
        };
        if count >= HUNT_STALL_STEPS {
            self.hunt_skip.push(target);
            self.hunt_stall = None;
            return true;
        }
        if let Some(s) = self.hunt_stall.as_mut() {
            s.2 = count;
        }
        false
    }

    /// drharro test driver ([`shrine_walk`]): the next zig-zag leg (dx, dy) once the walk is due, else None.
    pub fn shrine_walk_leg(&mut self, now: u64) -> Option<(i32, i32)> {
        let at = self.shrine_pressed?;
        if !shrine_walk() || now < at + SHRINE_WALK_AFTER_MS {
            return None;
        }
        self.walk_legs += 1;
        Some(if self.walk_legs % 2 == 1 { (SHRINE_WALK_LEG, 0) } else { (0, SHRINE_WALK_LEG) })
    }

    /// The lane wrote `command` (`Network::send_moves` HOOK).
    pub fn sent(&mut self, command: &d2_gs::movement::MoveCommand) {
        if self.name.is_some() {
            self.sent.push(format!("0x{:02X} {command:?}", command.opcode()));
        } else if stray_counts(command) {
            let line = format!("0x{:02X} {command:?}", command.opcode());
            eprintln!("move script: unscripted send {line}");
            self.stray.push(line);
        }
    }

    /// travel: an `AwaitLevel` saw its level ready at `now`: the case's stray sends count from here.
    pub fn arrived(&mut self, now: u64) {
        self.stray.clear();
        if let Some((_, at)) = self.go.take() {
            self.travel_ms = Some(now.saturating_sub(at));
        }
    }

    /// Before a step's action: collect what it writes.
    pub fn begin(&mut self, name: &'static str) {
        self.name = Some(name);
        self.sent.clear();
    }

    /// The running step's name and the commands it wrote so far (as [`Self::end`] prints them).
    pub fn step(&self) -> (Option<&'static str>, String) {
        (self.name, if self.sent.is_empty() { "none".to_string() } else { self.sent.join(", ") })
    }

    /// After a step's action: its log line.
    pub fn end(&mut self, detail: &str, position: Option<(u16, u16)>) -> String {
        let name = self.name.take().unwrap_or("?");
        let sent = if self.sent.is_empty() { "none".to_string() } else { self.sent.join(", ") };
        self.sent.clear();
        format!("move script: {name}: {detail} -> {sent} (confirmed position {position:?})")
    }
}

/// Whether `step` starts or retries a container-open attempt whose outcome [`Move::ChestCheck`] reports.
fn is_chest_attempt(step: Move) -> bool {
    matches!(step, Move::Chest | Move::BossNav { action: 8, .. })
}

/// travel: the steps whose run starts a travel case's clock (`<case>.travel`, `.enter`, `.portal`, `.npc`, or a
/// waypoint travel).
fn is_travel_step(name: &str, step: Move) -> bool {
    matches!(step, Move::WaypointTravel { .. })
        || ["travel", "enter", "portal", "npc"].iter().any(|s| name.rsplit('.').next() == Some(*s))
}

/// travel: a stray movement command a player's input wrote (the keep-alive and position echoes do not count).
fn stray_counts(command: &d2_gs::movement::MoveCommand) -> bool {
    matches!(command.opcode(), 0x01..=0x04)
}

/// The leg's target: `dx` subtiles east of `at`.
pub fn leg_target(at: (u16, u16), dx: i32) -> d2_gs::d2gs::Position {
    let x = (i32::from(at.0) + dx).clamp(0, i32::from(u16::MAX)) as u16;
    d2_gs::d2gs::Position { x, y: at.1 }
}

/// The nearest of `npcs` (key, subtile) farther than [`NPC_MIN`] (Chebyshev, the approach module's distance) from `at`.
pub fn nearest_npc<K: Copy>(npcs: impl IntoIterator<Item = (K, [i32; 2])>, at: (u16, u16)) -> Option<K> {
    let (x, y) = (i32::from(at.0), i32::from(at.1));
    npcs.into_iter()
        .map(|(k, p)| (k, (p[0] - x).abs().max((p[1] - y).abs())))
        .filter(|&(_, d)| d > NPC_MIN)
        .min_by_key(|&(_, d)| d)
        .map(|(k, _)| k)
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::movement::MoveCommand;

    #[cfg(feature = "world")]
    #[test]
    fn warp_room_loop_keeps_a_working_local_route_only_for_the_same_entrance() {
        let mut m = MoveScript::default();
        let warp = (4780, 1935);
        let plan = (4782, 1937);
        let a = (4787, 2039);
        let b = (4757, 2039);
        let moved = (4759, 2015);
        let looped = |m: &mut MoveScript, live, ready| {
            assert_eq!(m.room_attempt(80, (4723, 1895), warp, live, || false), (0, false, false));
            // No fallback before four confirmed reversals. Repeated positions are retries.
            for p in [a, b, a, b, a] {
                assert_eq!(m.room_attempt(80, p, plan, false, || true), (0, false, false));
                assert_eq!(m.room_attempt(80, p, plan, false, || true), (1, false, false));
            }
            assert_eq!(m.room_attempt(80, b, plan, false, || false), (0, true, false));
            assert_eq!(m.room_attempt(80, b, plan, false, || ready), (1, true, false));
        };
        let route = [[4757, 2039], [4759, 2015], [4762, 1991], [4782, 1937]];
        let hop = |p| crate::cast_script::route_hop(&route, p, crate::cast_script::TP_ROUTE_REACH);
        assert_eq!(hop(b), Some(moved));
        looped(&mut m, true, true);
        assert_eq!(m.room_attempt(80, moved, plan, false, || hop(moved).is_some()), (0, false, true));
        assert_eq!(m.room_attempt(80, moved, warp, true, || false), (1, false, true));
        assert_eq!(m.room_attempt(80, moved, warp, true, || true), (2, false, true));
        assert_eq!(m.room_attempt(80, moved, warp, true, || false), (3, false, true));
        let next = (4762, 1991);
        assert_eq!(m.room_attempt(80, next, warp, true, || false), (0, false, false));
        for (live, ready) in [(false, true), (true, false)] {
            let mut s = MoveScript::default();
            looped(&mut s, live, ready);
            assert_eq!(s.room_attempt(80, moved, plan, false, || ready), (0, false, false));
        }
        // A route may first become available after the initial straight fallback already moved.
        let mut late = MoveScript::default();
        looped(&mut late, true, false);
        assert_eq!(late.room_attempt(80, moved, plan, false, || true), (0, false, true));
        for (at, level, point) in [(1, 80, plan), (0, 93, plan), (0, 80, (4790, 1937))] {
            let mut s = MoveScript::default();
            looped(&mut s, true, true);
            s.at = at;
            assert_eq!(s.room_attempt(level, moved, point, false, || true), (0, false, false));
        }
        let mut s = MoveScript::default();
        looped(&mut s, true, true);
        for n in 0..=4 {
            assert_eq!(s.room_attempt(80, moved, plan, false, || true), (n, false, n < 4));
        }
    }

    /// Every town's scroll seller has a MonPreset place name, so `NpcGo 0` can walk to its plan spot
    /// while the seller is out of view, as Akara can be at the Normal start.
    #[test]
    fn scroll_seller_of_every_town_has_a_preset() {
        let sellers: Vec<(u16, u16, Option<&str>)> = [1u16, 40, 75, 103, 109].into_iter()
            .map(|town| { let c = scroll_vendor(0, Some(town)); (town, c, npc_preset(c)) })
            .collect();
        assert_eq!(sellers, [
            (1, 148, Some("akara")), (40, 177, Some("drognan")), (75, 255, Some("ormus")),
            (103, 405, Some("jamella")), (109, 513, Some("malah")),
        ]);
        assert_eq!(scroll_vendor(0, Some(3)), 0);
        assert_eq!(scroll_vendor(147, Some(1)), 147);
    }

    /// travel: the travel run's steps parse; a travel step starts the case clock; only player moves count as
    /// stray sends.
    #[test]
    fn travel_steps_parse_and_stray_sends_count_moves_only() {
        let v = parse_steps("c.check 1500 TravelCheck 9 3 1
c.wp 0 WaypointCheck
c.tp 0 TownPortal
c.hand 0 Hand level:10:8,up:2
c.trade 0 NpcTrade
c.store 0 NpcStore
c.fill 0 BuyFill tsc
c.close 0 NpcClose
").unwrap();
        assert_eq!(v[0].2, Move::TravelCheck { want: 9, from: 3, kind: 1 });
        assert_eq!(v[1].2, Move::WaypointCheck);
        assert_eq!(v[2].2, Move::TownPortal);
        assert_eq!(v[3].2, Move::Hand { script: "level:10:8,up:2" });
        assert_eq!(v[4..8].iter().map(|s| s.2).collect::<Vec<_>>(),
            [Move::VendorChoose, Move::VendorStore, Move::BuyFill { code: "tsc" }, Move::VendorClose]);
        assert!(parse_steps("c.fill 0 BuyFill
").is_err());
        assert!(parse_steps("c.hand 0 Hand
").is_err());
        assert!(is_travel_step("cave-in.enter", Move::BossNav { target: 9, action: 4 }));
        assert!(is_travel_step("x.y", Move::WaypointTravel { level: 3 }));
        assert!(!is_travel_step("cave-in.check", Move::Shot));
        let mut s = MoveScript::default();
        s.sent(&MoveCommand::Ping { tick: 1, delay: 0 });
        s.sent(&MoveCommand::Run(d2_gs::d2gs::Position { x: 1, y: 2 }));
        assert_eq!(s.stray.len(), 1);
        s.begin("a.b");
        s.sent(&MoveCommand::Run(d2_gs::d2gs::Position { x: 1, y: 2 }));
        assert_eq!(s.stray.len(), 1, "a step's own send is not stray");
        s.go = Some(("a.travel", 100));
        s.arrived(350);
        assert_eq!((s.stray.len(), s.travel_ms), (0, Some(250)));
    }

    #[test]
    fn chronicle_reward_step_parses_and_rejects_bad_arguments() {
        let steps = parse_steps(
            "c.on 500 ChronicleReward runeword on\nc.off 500 ChronicleReward portal off\nc.uniq 0 ChronicleReward unique 1\nc.set 0 ChronicleReward set 0\n",
        )
        .unwrap();
        assert_eq!(
            steps[..4].iter().map(|s| s.2).collect::<Vec<_>>(),
            [
                Move::ChronicleReward { kind: 2, enabled: true },
                Move::ChronicleReward { kind: 2, enabled: false },
                Move::ChronicleReward { kind: 0, enabled: true },
                Move::ChronicleReward { kind: 1, enabled: false },
            ]
        );
        for bad in [
            "c.x 0 ChronicleReward\n",
            "c.x 0 ChronicleReward runeword\n",
            "c.x 0 ChronicleReward bogus on\n",
            "c.x 0 ChronicleReward runeword maybe\n",
        ] {
            assert!(parse_steps(bad).is_err(), "{bad:?}");
        }
    }

    /// The installed portal tables give the Lut Gholein
    /// Trap Door (objects.txt 74) a pick region with a label in mode 0 (`Name` TrappDoor -> "Trap Door") and mode 2.
    #[test]
    fn trap_door_74_portal_region_has_a_label() {
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::world_objects::ObjectAssign;
        let _files = d2r_assets::gamefiles::require();
        let t = crate::portal_pick::Tables::from_active().expect("installed tables");
        let mut b = crate::portal_pick::PortalBinding::new(t);
        for mode in [0u8, 2] {
            let mut p = vec![0x51, 2];
            p.extend_from_slice(&163u32.to_le_bytes());
            for v in [74u16, 5037, 5057] {
                p.extend_from_slice(&v.to_le_bytes());
            }
            p.extend_from_slice(&[mode, 0]);
            b.on_event(&WorldEvent::Object(ObjectAssign::parse(&p).unwrap()), Some(40));
            let key = b.script_key(2, 163).expect("the trap door is a portal-binding object");
            let offered = b.pickables().iter().any(|o| o.key == key);
            let f = b.frame();
            let region = f.regions.iter().find(|r| r.key == key);
            eprintln!("trapdoor mode {mode}: offered {offered}, region {}, label {:?}", region.is_some(), region.and_then(|r| r.label.clone()));
            assert!(offered, "mode {mode} is Selectable");
            assert!(region.and_then(|r| r.label.as_ref()).is_some(), "mode {mode} has a label");
        }
    }

    #[test]
    fn boss_audit_chain_runs_each_mode_once_with_its_way_back_and_one_leave() {
        let steps = boss_chain_steps("1, 12,2,5");
        let names: Vec<&str> = steps.iter().map(|s| s.0).collect();
        assert_eq!(names.iter().filter(|n| **n == "leave").count(), 1, "one leave ends the chain");
        assert_eq!(names.last(), Some(&"leave"));
        for mode in ["1", "12", "2", "5"] {
            let first = names.iter().position(|n| *n == format!("m{mode}-town-wp-nav")).unwrap_or_else(|| panic!("mode {mode} starts at a waypoint: {names:?}"));
            assert!(matches!(steps[first].2, Move::BossNav { action: 6, .. }));
        }
        let pos = |n: &str| names.iter().position(|x| *x == n).unwrap();
        assert!(pos("chain-tristram-back") > pos("m12-tristram-wirt-shot") && pos("chain-tristram-back") < pos("m2-town-wp-nav"));
        assert!(matches!(steps[pos("chain-tristram-back")].2, Move::BossNav { target: 60, action: 2 }));
        assert!(pos("chain-chaos-back") > pos("m2-seal5-shot") && pos("chain-chaos-back") < pos("m5-town-wp-nav"));
        assert!(matches!(steps[pos("chain-chaos-back")].2, Move::BossNav { target: 107, action: 5 }));
        assert!(!names.contains(&"chain-canyon-back"), "Canyon of the Magi has its own waypoint");
        assert!(matches!(steps[pos("m12-tristram-gibbet-hover")].2, Move::BossNav { target: 26, action: 1 }));
        let trap = boss_chain_steps("a2trap,1");
        let tn: Vec<&str> = trap.iter().map(|s| s.0).collect();
        let tp = |n: &str| tn.iter().position(|x| *x == n).unwrap_or_else(|| panic!("{n} in {tn:?}"));
        assert!(tp("ma2trap-trap-open") < tp("ma2trap-trap-enter") && tp("ma2trap-trap-enter") < tp("ma2trap-sewers-wait"));
        assert!(matches!(trap[tp("ma2trap-trap-enter")].2, Move::BossNav { target: 74, action: 12 }));
        assert!(tp("ma2trap-lut-back-wait") < tp("m1-town-wp-nav"), "the trap route ends back in Lut Gholein before mode 1");
    }

    #[test]
    fn move_script_steps_through_the_run_key_cases_and_leaves() {
        let feed = CastFeed::default();
        let mut s = MoveScript::default();
        let at = Some((100, 200));
        let town = Some(true);
        assert_eq!(s.tick(0, &feed, at, town), None, "the world is not ready");
        feed.set_ready(true);
        assert_eq!(s.tick(10, &feed, at, town), None);
        assert_eq!(s.tick(3010, &feed, at, town), None, "the ready hold ends");
        let mut t = 3010;
        let mut steps = Vec::new();
        while t < 60_000 {
            t += 50;
            if let Some(step) = s.tick(t, &feed, at, town) {
                steps.push(step);
            }
        }
        let names: Vec<&str> = steps.iter().map(|s| s.0).collect();
        assert_eq!(names.len(), STEPS.len());
        assert_eq!(steps[0].1, Move::Leg { dx: LEG, run: false });
        assert_eq!(steps[1].1, Move::Key { down: true, always_run: false });
        assert_eq!(steps[3].1, Move::Leg { dx: -LEG, run: true });
        assert_eq!(steps[4].1, Move::Key { down: true, always_run: true });
        assert_eq!(steps.last().unwrap().1, Move::Leave);
        assert_eq!(s.tick(t + 100, &feed, at, town), None, "done");
        // the whole run after the ready hold stays well inside a 60 s hold
        let total: u64 = STEPS.iter().map(|s| s.1).sum();
        assert!(total < 20_000, "{total} ms");
    }

    #[test]
    fn move_script_run_out_leaves_the_town_first() {
        let feed = CastFeed::default();
        feed.set_ready(true);
        let at = Some((100, 200));
        let mut s = MoveScript { out: true, ..Default::default() };
        assert_eq!(s.tick(0, &feed, at, Some(true)), None);
        assert_eq!(s.tick(3000, &feed, at, Some(true)), None, "ready");
        assert_eq!(s.tick(3010, &feed, at, Some(true)), Some(("walk-out", Move::WalkOut)));
        assert_eq!(s.tick(3500, &feed, at, Some(true)), None, "one leg per second");
        assert_eq!(s.tick(4010, &feed, at, Some(true)), Some(("walk-out", Move::WalkOut)));
        assert_eq!(s.tick(4500, &feed, at, Some(false)), None, "out: the steps start from here");
        assert_eq!(s.tick(4510, &feed, at, Some(false)), Some(("walk", Move::Leg { dx: LEG, run: false })));
        // a walk-out that never leaves the town ends with Leave
        let mut s = MoveScript { out: true, ..Default::default() };
        s.tick(0, &feed, at, Some(true));
        s.tick(3000, &feed, at, Some(true));
        let mut t = 3000;
        let mut last = None;
        while t < 70_000 && last != Some(Move::Leave) {
            t += 100;
            last = s.tick(t, &feed, at, Some(true)).map(|s| s.1).or(last);
        }
        assert_eq!(last, Some(Move::Leave));
        assert!(t >= 3000 + WALKOUT_TIMEOUT_MS);
    }

    /// The strip writes one frame per cadence step from the start, named by its time.
    #[test]
    fn move_script_dumps_a_time_strip() {
        let feed = CastFeed::default();
        feed.set_ready(true);
        let at = Some((100, 200));
        let mut s = MoveScript { out: true, dump: Some("d".into()), ..Default::default() };
        s.tick(0, &feed, at, Some(true));
        assert!(feed.take_dumps().is_empty(), "nothing before the start");
        s.tick(3000, &feed, at, Some(true));
        s.tick(3010, &feed, at, Some(true));
        assert_eq!(feed.take_dumps(), [std::path::PathBuf::from("d").join("t000010.png")]);
        s.tick(3100, &feed, at, Some(true));
        assert!(feed.take_dumps().is_empty());
        s.tick(3260, &feed, at, Some(false));
        s.tick(3900, &feed, at, Some(false));
        assert_eq!(feed.take_dumps(), [std::path::PathBuf::from("d").join("t000260.png"), std::path::PathBuf::from("d").join("t000900.png")]);
        let mut plain = MoveScript::default();
        plain.tick(0, &feed, at, Some(true));
        plain.tick(3500, &feed, at, Some(true));
        assert!(feed.take_dumps().is_empty(), "no folder, no strip");
    }

    #[test]
    fn move_stash_script_presses_the_bank_from_each_side() {
        let feed = CastFeed::default();
        feed.set_ready(true);
        let at = Some((100, 200));
        let mut s = MoveScript { stash: Some(stash_steps()), ..Default::default() };
        s.tick(0, &feed, at, Some(true));
        let mut t = 0;
        let mut steps = Vec::new();
        while t < 60_000 {
            t += 50;
            if let Some(step) = s.tick(t, &feed, at, Some(true)) {
                steps.push(step);
            }
        }
        assert_eq!(steps.len(), (STASH_CELLS.len() + WAYPOINT_CELLS.len()) * 3 + 2);
        assert_eq!(steps[STASH_CELLS.len() * 3 + 1], ("waypoint near", Move::WaypointGo { dx: 0, dy: 4 }));
        assert_eq!(steps[0], ("left", Move::StashGo { dx: -2, dy: 2 }));
        assert_eq!(steps[1], ("left", Move::StashGo { dx: -2, dy: 2 }));
        assert_eq!(steps[5], ("right", Move::StashPress));
        assert_eq!(steps.last().unwrap().1, Move::Leave);
        let total: u64 = stash_steps().iter().map(|s| s.1).sum();
        assert!(total < 40_000, "{total} ms inside a 60 s hold with the world load");
    }

    /// Each `stashbehind` cell needs a run, a report, a shot, a press with grid dump and a close.
    #[test]
    fn move_stash_behind_script_reports_and_presses_each_cell() {
        let v = stash_behind_steps();
        assert_eq!(v.len(), STASH_BEHIND_CELLS.len() * 5 + 2);
        assert_eq!(v[..2].iter().map(|s| s.2).collect::<Vec<_>>(), [Move::StashGo { dx: 2, dy: 2 }; 2]);
        assert!(v.iter().any(|s| s.0 == "behind" && s.2 == Move::StashGo { dx: -1, dy: -1 }));
        assert_eq!(v.iter().filter(|s| s.2 == Move::StashPress).count(), STASH_BEHIND_CELLS.len());
        assert_eq!(v.last().unwrap().2, Move::Leave);
        assert!(v.iter().map(|s| s.1).sum::<u64>() < 40_000);
    }

    /// The waypoint-only run: two lead-in legs, then each waypoint cell's go / press / close, then Leave.
    #[test]
    fn move_waypoint_script_has_only_the_waypoint_cells() {
        let v = waypoint_steps();
        assert_eq!(v.len(), WAYPOINT_CELLS.len() * 3 + 3);
        assert!(v[..3].iter().all(|s| s.2 == Move::WaypointGo { dx: 0, dy: 4 }));
        assert_eq!(v[3].2, Move::WaypointPress);
        assert_eq!(v.last().unwrap().2, Move::Leave);
        assert!(v.iter().map(|s| s.1).sum::<u64>() < 25_000);
    }

    #[test]
    fn move_script_logs_what_the_lane_wrote() {
        let mut s = MoveScript::default();
        s.sent(&MoveCommand::TurnStaminaOn);
        s.begin("run key down");
        s.sent(&MoveCommand::TurnStaminaOn);
        assert_eq!(s.end("RunKey down", Some((1, 2))), "move script: run key down: RunKey down -> 0x53 TurnStaminaOn (confirmed position Some((1, 2)))");
        s.begin("run key up (always run)");
        assert!(s.end("RunKey up", None).ends_with("-> none (confirmed position None)"));
        s.sent(&MoveCommand::TurnStaminaOff);
        assert!(s.sent.is_empty(), "nothing collects between steps");
    }

    #[test]
    fn move_script_targets_legs_and_the_nearest_far_npc() {
        assert_eq!(leg_target((100, 200), 15), d2_gs::d2gs::Position { x: 115, y: 200 });
        assert_eq!(leg_target((5, 200), -15), d2_gs::d2gs::Position { x: 0, y: 200 });
        let npcs = [(1, [102, 200]), (2, [120, 210]), (3, [90, 200])];
        assert_eq!(nearest_npc(npcs, (100, 200)), Some(3), "1 is in reach (interacts at once), 3 is nearer than 2");
        assert_eq!(nearest_npc([(1, [101, 201])], (100, 200)), None);
    }
}

#[cfg(test)]
mod gate_tests {
    use super::*;

    #[test]
    fn gate_embedded_route_parses_and_covers_every_scenario() {
        let steps = parse_steps(GATE_ROUTE).expect("embedded gate route");
        for scenario in ["rogue.", "river.", "chaos.", "pandemonium.", "harrogath.", "frigid.", "wsk.", "lut.", "kurast."] {
            assert!(steps.iter().any(|(n, _, _)| n.starts_with(scenario)), "{scenario} missing");
        }
        assert!(steps.iter().any(|(_, _, m)| matches!(m, Move::DropCheck)));
        assert!(steps.iter().any(|(_, _, m)| matches!(m, Move::ChestCheck)));
        assert!(matches!(steps.last(), Some((_, _, Move::Leave))));
    }

    #[test]
    fn gate_route_text_parses_every_step_and_ends_with_leave() {
        let text = "# gate route\nstart 0 Report\nwp 200 BossNav 0 6\npress 400 WaypointPress\nmenu 300 AwaitWaypointMenu\n\
            go 100 WaypointTravel 40   # Lut Gholein\nwait 300 AwaitLevel 40\nwalk 100 Walk 8 -8\npanels 300 Panel 7\n\
            shot 300 Shot\nmap 100 Automap\nbank 100 StashGo -2 2\nbank-press 100 StashPress\nbank-close 100 StashClose\n\
            drop 100 BossNav 0 7\ndrop-check 900 DropCheck\nchest 100 BossNav 0 8\nchest-check 900 ChestCheck\nleg 0 Leg 15 1\n";
        let steps = parse_steps(text).expect("parses");
        assert_eq!(steps.len(), 19, "18 steps plus the appended leave");
        assert_eq!(steps[1], ("wp", 200, Move::BossNav { target: 0, action: 6 }));
        assert_eq!(steps[4].2, Move::WaypointTravel { level: 40 });
        assert_eq!(steps[6].2, Move::Walk { dx: 8, dy: -8 });
        assert_eq!(steps[7].2, Move::Panel { mask: PANEL_CHARACTER | PANEL_INVENTORY | PANEL_SKILLS });
        assert_eq!(steps[14].2, Move::DropCheck);
        assert_eq!(steps[16].2, Move::ChestCheck);
        assert_eq!(steps[17].2, Move::Leg { dx: 15, run: true });
        assert_eq!(steps.last().map(|s| s.2), Some(Move::Leave));
        // imp-live-client 1212: the recorder toggle step.
        assert_eq!(parse_steps("rec 100 Rec\n").expect("parses")[0], ("rec", 100, Move::Rec));
        assert!(parse_steps("rec 0 Rec 1").unwrap_err().contains("takes 0"));
    }

    #[test]
    fn gate_route_text_rejects_bad_lines() {
        assert!(parse_steps("").is_err());
        assert!(parse_steps("a 0 Fly").unwrap_err().contains("unknown step"));
        assert!(parse_steps("a x Shot").unwrap_err().contains("delay"));
        assert!(parse_steps("a 0 Walk 1").unwrap_err().contains("takes 2"));
        assert!(parse_steps("a 0 AwaitLevel 70000").unwrap_err().contains("range"));
        assert!(parse_steps("a 0 RoofWalk 1").unwrap_err().contains("takes 2"));
        assert!(parse_steps("a 0 WalkTo -1 5").unwrap_err().contains("range"));
        assert!(parse_steps("a 0 Roof 1 2").unwrap_err().contains("0 or 1"));
        assert!(parse_steps("a 0 RoofHome 1").unwrap_err().contains("takes 0"));
    }

    #[test]
    fn gate_roof_and_walk_to_steps_parse() {
        let steps = parse_steps("r 200 Roof\nb 200 RoofWalk -7 -7\np 200 WalkTo 5048 5043\nc 0 Roof 500\nh 0 RoofHome\n").expect("parses");
        assert_eq!(steps[0].2, Move::Roof { reach: ROOF_REACH as u16 });
        assert_eq!(steps[3].2, Move::Roof { reach: 500 });
        assert_eq!(steps[4].2, Move::RoofHome);
        let more = parse_steps("s 300 StashWalk -2 2\nc 200 Chest\n").expect("parses");
        assert_eq!(more[0].2, Move::StashWalk { dx: -2, dy: 2 });
        assert_eq!(more[1].2, Move::Chest);
        assert!(parse_steps("a 0 StashWalk 1").unwrap_err().contains("takes 2"));
        assert_eq!(parse_steps("w 200 WalkOut\n").expect("parses")[0].2, Move::WalkOutHero);
        assert!(parse_steps("w 0 WalkOut 1").unwrap_err().contains("takes 0"));
        assert_eq!(steps[1].2, Move::RoofWalk { dx: -7, dy: -7 });
        assert_eq!(steps[2].2, Move::WalkTo { x: 5048, y: 5043 });
        let hunt = parse_steps("h 300 Hunt siegebeast 6\n").expect("parses");
        assert_eq!(hunt[0].2, Move::Hunt { kind: "siegebeast", dist: 6 });
        assert!(parse_steps("h 0 Hunt siegebeast").unwrap_err().contains("takes 2"));
    }

    #[test]
    fn gate_legs_split_the_embedded_route_and_cover_it_together() {
        let a = parse_steps(&gate_leg(GATE_ROUTE, Some("a"))).expect("leg a");
        let b = parse_steps(&gate_leg(GATE_ROUTE, Some("b"))).expect("leg b");
        let all = parse_steps(&gate_leg(GATE_ROUTE, None)).expect("whole route");
        let has = |v: &[(&str, u64, Move)], sc: &str| v.iter().any(|(n, _, _)| n.starts_with(sc));
        for sc in ["rogue.", "river.", "chaos.", "pandemonium."] {
            assert!(has(&a, sc) && !has(&b, sc), "{sc} belongs to leg a");
        }
        for sc in ["harrogath.", "frigid.", "wsk.", "lut.", "kurast."] {
            assert!(has(&b, sc) && !has(&a, sc), "{sc} belongs to leg b");
        }
        assert!(a.iter().any(|(_, _, m)| matches!(m, Move::Roof { .. })) && b.iter().any(|(_, _, m)| matches!(m, Move::Roof { .. })));
        assert!(a.iter().any(|(_, _, m)| matches!(m, Move::WalkTo { .. })));
        assert!(matches!(a.last(), Some((_, _, Move::Leave))) && matches!(b.last(), Some((_, _, Move::Leave))));
        assert_eq!(all.len(), a.len() + b.len(), "every step is in exactly one leg");
        assert_eq!(gate_leg("x 0 Shot\n# leg a\ny 0 Shot\n# leg b\nz 0 Shot\n", Some("b")), "x 0 Shot\nz 0 Shot\n");
    }

    #[test]
    fn gate_a_failed_arrival_skips_the_rest_of_its_scenario() {
        let steps = parse_steps("chaos.arrive 0 AwaitLevel 108\nchaos.arrived 0 Shot\nchaos.x 0 Report\npandemonium.wpnav 0 Shot\n").expect("parses");
        assert_eq!(skip_scenario(&steps, 1, "chaos"), 2);
        assert_eq!(skip_scenario(&steps, 3, "chaos"), 0);
        assert_eq!(skip_scenario(&steps, 1, "chao"), 0);
    }

    #[test]
    fn gate_chest_attempt_clears_previous_press_across_no_target_no_pos_pending_and_timeout() {
        assert!(is_chest_attempt(Move::Chest));
        assert!(is_chest_attempt(Move::BossNav { target: 0, action: 8 }));
        assert!(!is_chest_attempt(Move::BossNav { target: 0, action: 7 }));
        assert!(!is_chest_attempt(Move::Shot));
        assert!(!is_chest_attempt(Move::ChestCheck));

        let feed = CastFeed::default();
        feed.set_ready(true);
        let key = crate::stash_pick::ObjectKey { guid: 67, generation: 1 };
        let key2 = crate::stash_pick::ObjectKey { guid: 99, generation: 2 };
        let steps = parse_steps(
            "frigid.chest 0 Chest\n\
             frigid.chest-shot 0 Shot\n\
             frigid.chest-check 0 ChestCheck\n\
             wsk.chest 0 Chest\n\
             wsk.chest-shot 0 Shot\n\
             wsk.chest-check 0 ChestCheck\n\
             retry.chest 0 Chest\n\
             retry.chest-check 0 ChestCheck\n\
             open.chest 0 Chest\n\
             open.chest-check 0 ChestCheck\n",
        )
        .expect("parses");
        let mut s = MoveScript { stash: Some(steps), started: true, ..MoveScript::default() };

        // Frigid opens guid 67, shot keeps it, and ChestCheck consumes it.
        assert_eq!(s.tick(100, &feed, Some((3687, 5084)), Some(false)), Some(("frigid.chest", Move::Chest)));
        s.record_chest_press(key);
        assert_eq!(s.tick(200, &feed, Some((3687, 5084)), Some(false)), Some(("frigid.chest-shot", Move::Shot)));
        assert_eq!(s.container, Some(key));
        assert_eq!(s.tick(300, &feed, Some((3687, 5084)), Some(false)), Some(("frigid.chest-check", Move::ChestCheck)));
        assert_eq!(s.take_chest_press(), Some(key));
        assert_eq!(s.take_chest_press(), None);

        // Even if a prior press was left unconsumed, a new Chest attempt with no target/position clears it.
        s.record_chest_press(key);
        assert_eq!(s.tick(400, &feed, None, Some(false)), Some(("wsk.chest", Move::Chest)));
        assert_eq!(s.container, None);
        assert_eq!(s.tick(500, &feed, None, Some(false)), Some(("wsk.chest-shot", Move::Shot)));
        assert_eq!(s.tick(600, &feed, None, Some(false)), Some(("wsk.chest-check", Move::ChestCheck)));
        assert_eq!(s.take_chest_press(), None);

        // Pending retries that time out before pressing leave no stale container for ChestCheck.
        s.record_chest_press(key);
        let t_retry = 700;
        let limit = AWAIT_RETRY_MS * 2;
        assert_eq!(s.tick(t_retry, &feed, Some((100, 100)), Some(false)), Some(("retry.chest", Move::Chest)));
        assert_eq!(s.container, None);
        s.again_with_limit(t_retry, Some(limit));
        assert_eq!(s.tick(t_retry + AWAIT_RETRY_MS, &feed, Some((100, 100)), Some(false)), Some(("retry.chest", Move::Chest)));
        assert_eq!(s.container, None);
        let t_timeout = t_retry + limit;
        s.again_with_limit(t_timeout, Some(limit));
        assert_eq!(s.tick(t_timeout + 100, &feed, Some((100, 100)), Some(false)), Some(("retry.chest-check", Move::ChestCheck)));
        assert_eq!(s.take_chest_press(), None);

        // An actual press on a later attempt is still reported to its ChestCheck.
        assert_eq!(s.tick(t_timeout + 200, &feed, Some((200, 200)), Some(false)), Some(("open.chest", Move::Chest)));
        s.record_chest_press(key2);
        assert_eq!(s.tick(t_timeout + 300, &feed, Some((200, 200)), Some(false)), Some(("open.chest-check", Move::ChestCheck)));
        assert_eq!(s.take_chest_press(), Some(key2));
    }

    #[test]
    fn quests_route_steps_parse_to_the_window_inputs() {
        let text = "a 0 NpcGo 148\nb 0 NpcTalk 148\nc 0 NpcMenu\nd 0 QuestAdvance\ne 0 QuestLog\nf 0 QuestAlert\n\
                    g 0 QuestShow\nh 0 QuestReport\ni 0 NpcChoose GoEast\nj 0 NpcCancel\nk 0 Leave\n";
        let steps: Vec<Move> = parse_steps(text).expect("parses").into_iter().map(|s| s.2).collect();
        let go_east = d2_gs::npc_menu::MenuEntry::ALL.iter().position(|e| *e == d2_gs::npc_menu::MenuEntry::GoEast).unwrap() as u8;
        assert_eq!(steps, [
            Move::VendorGo { class: 148 },
            Move::VendorTalk { class: 148 },
            Move::VendorMenu,
            Move::QuestUi { what: QUEST_ADVANCE },
            Move::QuestUi { what: QUEST_LOG },
            Move::QuestUi { what: QUEST_ALERT },
            Move::QuestUi { what: 0 },
            Move::QuestReport,
            Move::NpcChoose { entry: go_east },
            Move::NpcMenuCancel,
            Move::Leave,
        ]);
        assert!(parse_steps("a 0 NpcChoose Fly\nb 0 Leave\n").unwrap_err().contains("unknown menu entry"));
    }
}

#[cfg(test)]
mod shrine_tests {
    use super::*;

    #[test]
    fn the_hunt_presses_in_reach_approaches_farther_and_explores_without_a_shrine() {
        let here = (100, 100);
        assert_eq!(hunt(here, here, &[([105, 108], true)], &[]), Hunt::Press(0));
        assert_eq!(hunt(here, here, &[([140, 100], true), ([90, 300], true)], &[]), Hunt::Approach(0, (140, 100)));
        // a used (or unselectable) shrine is skipped
        assert_eq!(hunt(here, here, &[([101, 101], false)], &[(130, 100), (100, 180)]), Hunt::Explore((100, 180)));
        assert_eq!(hunt(here, here, &[], &[]), Hunt::Nothing);
    }

    #[test]
    fn shrine_steps_travel_then_hunt_then_leave() {
        let steps = shrine_steps();
        assert!(matches!(steps[2].2, Move::WaypointPress));
        assert!(matches!(steps[3].2, Move::WaypointTravel { .. }));
        assert_eq!(steps.iter().filter(|s| s.2 == Move::ShrineHunt).count(), SHRINE_HUNTS);
        assert_eq!(steps.last().map(|s| s.2), Some(Move::Leave));
    }

    #[test]
    fn rows_steps_wait_for_each_arrival_and_repeat_the_wait() {
        let steps = rows_steps();
        let travels: Vec<u16> = steps.iter().filter_map(|s| if let Move::WaypointTravel { level } = s.2 { Some(level) } else { None }).collect();
        assert_eq!(travels, vec![103, 109, 3]);
        let awaits: Vec<u16> = steps.iter().filter_map(|s| if let Move::AwaitLevel { level } = s.2 { Some(level) } else { None }).collect();
        assert_eq!(awaits, vec![103, 109, 3]);
        let v = vendor_steps();
        let order: Vec<Move> = v.iter().map(|s| s.2).filter(|s| *s != Move::Shot).collect();
        assert!(matches!(order[..2], [Move::VendorGo { class: a }, Move::VendorTalk { class: b }] if a == b), "the route walk comes first");
        assert_eq!(&order[2..], &[Move::VendorMenu, Move::VendorChoose, Move::VendorStore, Move::VendorBuy,
            Move::VendorSell, Move::VendorRepairAll, Move::VendorClose, Move::Leave]);
        let vs = vendor_shrine_steps();
        assert!(vs.iter().all(|s| s.2 != Move::Leave) || vs.last().map(|s| s.2) == Some(Move::Leave));
        assert_eq!(vs.iter().filter(|s| s.2 == Move::Leave).count(), 1, "the vendor leave is dropped");
        assert!(vs.iter().any(|s| s.2 == Move::AwaitLevel { level: 3 }));
        let feed = CastFeed::default();
        feed.set_ready(true);
        let mut s = MoveScript { stash: Some(rows_steps()), ..MoveScript::default() };
        let at = Some((100, 200));
        let mut t = 0;
        let mut seen = None;
        while t < 30_000 && seen.is_none() {
            t += 50;
            if let Some((_, Move::AwaitLevel { level })) = s.tick(t, &feed, at, Some(true)) {
                seen = Some((t, level));
            }
        }
        let (t0, level) = seen.expect("the await step runs");
        assert_eq!(level, 103);
        s.again(t0);
        assert_eq!(s.tick(t0 + 250, &feed, at, Some(true)), None, "the retry waits");
        assert!(matches!(s.tick(t0 + AWAIT_RETRY_MS, &feed, at, Some(true)), Some((_, Move::AwaitLevel { level: 103 }))), "and repeats");
    }
}

#[cfg(test)]
mod arrive_tests {
    use super::*;

    #[test]
    fn frigid_arrive_waits_for_the_travel_loading_screen_to_end() {
        let mut m = MoveScript::default();
        // the level is ready while the old level's last frame still reads as shown: wait for the screen
        assert!(!m.arrive_settled(1000, true, true), "stale shown right after the travel");
        assert!(!m.arrive_settled(1130, true, false), "the travel's loading screen covers the world");
        assert!(!m.arrive_settled(3000, true, false), "still loading");
        assert!(m.arrive_settled(3630, true, true), "the world is shown after the screen");
        // the next AwaitLevel starts over
        assert!(!m.arrive_settled(5000, true, true));
    }

    #[test]
    fn arrive_without_a_screen_passes_after_the_grace() {
        let mut m = MoveScript::default();
        assert!(!m.arrive_settled(0, true, true));
        assert!(!m.arrive_settled(ARRIVE_SCREEN_GRACE_MS - 1, true, true));
        assert!(m.arrive_settled(ARRIVE_SCREEN_GRACE_MS, true, true), "no screen: arrives after the grace");
    }

    #[test]
    fn a_level_that_is_not_ready_resets_the_wait() {
        let mut m = MoveScript::default();
        assert!(!m.arrive_settled(0, true, false), "screen seen");
        assert!(!m.arrive_settled(100, false, true), "level not ready: reset");
        assert!(!m.arrive_settled(200, true, true), "a new wait, stale shown");
        assert!(m.arrive_settled(200 + ARRIVE_SCREEN_GRACE_MS, true, true));
    }
}
