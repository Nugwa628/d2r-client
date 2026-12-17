//! An unattended portal run for live tests (`D2R_CLIENT_PORTAL_SCRIPT`), off unless set.
//!
//! `D2R_CLIENT_PORTAL_SCRIPT=den,belt,bag,tome,skill` runs the listed stages in order through the window's own
//! actions; `D2R_CLIENT_PORTAL_SCRIPT_DUMP=<dir>` writes PNG frames of the presented world at each checkpoint.
//! - Every stage starts when the window reports the world resident and the avatar drawn (`CastFeed::ready`).
//! - The walk follows the window's route (`cast_script::follow_route`) toward the Blood Moor warp to the Den
//!   of Evil, taken from the installed generator's warp cells for the act seed (levels.txt `Vis` 8 of level 2).
//! - `den`: walks until the Den warp (unit type 5, destination level 8) is live within [`WARP_NEAR`] subtiles, dumps
//!   the scripted hover (`portal_pick::set_script_hover`), presses it (`Action::OperateStash`, client 0x13), waits
//!   for level 8, presses the warp back to level 2 and waits for it.
//! - `belt` / `bag` / `tome` / `skill`: walks until the player is in the Blood Moor, then opens a town portal:
//!   - `belt`: a Scroll of Town Portal in the belt (moved there first with `Action::StoredToBelt` when only the bag
//!     has one), right-clicked (`Action::UseBelt`, client 0x26);
//!   - `bag`: a Scroll of Town Portal in the bag (`Action::UseItem`, client 0x20);
//!   - `tome`: a Tome of Town Portal in the bag (`Action::UseItem`);
//!   - `skill`: the right-hand skill Book of Townportal (skills.txt 220, owner -1: client 0x3C) cast at a point
//!     beside the player (client 0x0C).
//!   It then dumps the hovered portal, presses the new portal object (objects.txt 59) to the town, waits for level 1,
//!   presses the town portal back and waits to leave the town.
//! - `D2R_CLIENT_PORTAL_SCRIPT_WP=<level id>` (round 1315, root: TP-way launches under 60 s): before the first
//!   stage the player takes the Act 1 town waypoint (objects.txt 119) to that level, as the cast script does
//!   (`cast_script` route): run to the waypoint (client 0x04), operate it (0x13 through the waypoint guard), wait
//!   for the server's 0x63 menu, travel (0x49 through the window's `WaypointTravel`) and wait for the level. The TP
//!   stages then open their portal there at once (outside the town). AUTHORED test route.
//! - It then sends Leave. Each wait has its own timeout; a timed-out stage is logged and the run goes on.
//! This is a test driver only: every server answer is handled by the normal session code.

use std::path::PathBuf;

use crate::casts::{CastAim, CastFeed};

pub const ENV: &str = "D2R_CLIENT_PORTAL_SCRIPT";
pub const DUMP_ENV: &str = "D2R_CLIENT_PORTAL_SCRIPT_DUMP";
/// `<level id>`, the waypoint start before the first stage.
pub const WP_ENV: &str = "D2R_CLIENT_PORTAL_SCRIPT_WP";
/// The Act 1 town waypoint (objects.txt record 119, `cast_script::WAYPOINT_CLASS`).
const WAYPOINT_CLASS: u16 = 119;
/// Operate from this near (subtiles), as the cast script.
const WP_OPERATE_WITHIN: i32 = 4;
const WP_SIDESTEP: i32 = 8;
const WP_RUN_EVERY_MS: u64 = 1500;
const WP_MENU_TIMEOUT_MS: u64 = 4000;
const WP_TRAVEL_TIMEOUT_MS: u64 = 20_000;
const WP_TIMEOUT_MS: u64 = 60_000;
/// skills.txt `Book of Townportal`.
pub const SKILL_BOOK_TOWNPORTAL: u16 = 220;
/// objects.txt `TownPortal`.
pub const OBJECT_TOWN_PORTAL: u16 = 59;
pub const LEVEL_TOWN: u16 = 1;
pub const LEVEL_BLOOD_MOOR: u16 = 2;
pub const LEVEL_DEN: u16 = 8;
const UNIT_OBJECT: u8 = 2;
const UNIT_WARP: u8 = 5;
/// Warp approach threshold in subtiles. The server accepts interactions up to 50 subtiles away.
const WARP_NEAR: i32 = 30;
const READY_HOLD_MS: u64 = 2500;
const READY_TIMEOUT_MS: u64 = 60_000;
/// Refresh the 10-subtile run target before the player reaches it.
const RUN_EVERY_MS: u64 = 500;
/// Allow over 90 s for the roughly 420 subtiles from town to the Den entrance (seed 1168461812).
const WALK_TIMEOUT_MS: u64 = 150_000;
/// No step closer for this long: a new route.
const STALL_MS: u64 = 6000;
/// A detour step: this long toward one of [`DETOURS`] (subtiles from the stall point).
const DETOUR_MS: u64 = 2000;
const DETOURS: [(i32, i32); 4] = [(12, -12), (-12, 12), (-12, -12), (12, 12)];
/// Walk within this many subtiles before pressing. The server can stop its approach short of the warp.
const PRESS_NEAR: i32 = 3;
const PRESS_EVERY_MS: u64 = 2500;
const PRESS_TIMEOUT_MS: u64 = 20_000;
const OPEN_TIMEOUT_MS: u64 = 8000;
const HOVER_MS: u64 = 700;
/// Hold the hover through the next presented frame so the dump includes the label.
const SHOT_HOLD_MS: u64 = 800;
const STEP_MS: u64 = 600;
/// The skill cast point: this many subtiles east and south of the player.
const CAST_OFFSET: i32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StageState {
    Den,
    Belt,
    Bag,
    Tome,
    Skill,
}

impl StageState {
    fn parse(s: &str) -> Option<Self> {
        Some(match s.trim() {
            "den" => Self::Den,
            "belt" => Self::Belt,
            "bag" => Self::Bag,
            "tome" => Self::Tome,
            "skill" => Self::Skill,
            _ => return None,
        })
    }

    fn tag(self) -> &'static str {
        match self {
            Self::Den => "den",
            Self::Belt => "belt",
            Self::Bag => "bag",
            Self::Tome => "tome",
            Self::Skill => "skill",
        }
    }
}

/// A live warp: (unit id, destination level, subtile).
pub type Warp = (u32, Option<u16>, [f32; 2]);
/// A live portal object: (unit id, objects.txt record, mode, subtile).
pub type Portal = (u32, u16, u8, [f32; 2]);

/// What the session confirmed this tick.
#[derive(Clone, Debug, Default)]
pub struct Facts {
    pub position: Option<(u16, u16)>,
    pub level: Option<u16>,
    pub warps: Vec<Warp>,
    pub portals: Vec<Portal>,
    /// (belt slot, item id) of a Scroll of Town Portal (`tsc`) in the belt.
    pub belt_scroll: Option<(u8, u32)>,
    /// Item id of a Scroll of Town Portal in the bag.
    pub bag_scroll: Option<u32>,
    /// Item id of a Tome of Town Portal (`tbk`) in the bag.
    pub tome: Option<u32>,
    /// The Den warp of the Blood Moor from the generator plan (subtiles).
    pub den_target: Option<(u16, u16)>,
    /// the object of the open waypoint menu (0x63).
    pub menu: Option<u32>,
}

/// One window action of the driver.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Run to a subtile (client 0x03); the route is the caller's.
    Walk((u16, u16)),
    /// Press a warp (unit type 5) or object (unit type 2) through the window's object press.
    Press { unit_type: u8, id: u32 },
    /// Hover this unit for the label (None clears).
    Hover(Option<(u8, u32)>),
    StoredToBelt(u32),
    UseBelt { slot: u8, item: u32 },
    UseItem(u32),
    SelectRight(u16),
    CastRight(CastAim),
    /// run to the object (client 0x04, unit type 2).
    RunToObject(u32),
    /// operate the waypoint (client 0x13 through the waypoint guard).
    OperateWaypoint(u32),
    /// travel from the open menu (the window's `WaypointTravel`).
    Travel { object: u32, level: u16 },
    Leave,
}

/// the waypoint start's legs (the cast script's `Leg`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WpLeg {
    Approach { run_ms: Option<u64>, from: Option<(u16, u16)>, still: u8, side: u8 },
    Opening { sent: u64 },
    Travelling { sent: u64 },
    Arrived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct WpRoute {
    level: u16,
    waypoint: Option<(u32, (u16, u16))>,
    leg: WpLeg,
    began: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Ready { since: Option<u64>, start: u64 },
    /// Walk toward the Den warp; `to_warp`: until the Den warp is near, else until the player is in the Blood Moor.
    /// `best`, `best_at`: the nearest the player came to the target and when; `stalls`: walks that stopped closing in.
    Walk { to_warp: bool, last: Option<u64>, start: u64, best: i32, best_at: u64, stalls: u8 },
    PressWarp { warp: Option<u32>, want: u16, last: Option<u64>, start: u64 },
    /// The stage's town portal open: the portal ids that were live before it.
    Open { sent: u64, step: u8 },
    /// `open_at`: when the portal reached mode 2 (Opened, the client step).
    HoverPortal { portal: u32, since: u64, open_at: Option<u64> },
    PressPortal { portal: Option<u32>, to_town: bool, last: Option<u64>, start: u64 },
    Done,
}

#[derive(Debug)]
pub struct PortalScript {
    stages: Vec<StageState>,
    dump: Option<PathBuf>,
    at: usize,
    phase: Phase,
    /// The portal objects live before the current open.
    before: Vec<u32>,
    /// When the belt stage moved a bag scroll to the belt.
    moved: Option<u64>,
    /// The last 0x13 press of the current stage.
    pressed: Option<u64>,
    /// A walk detour after a stall: the point and until when.
    detour: Option<((u16, u16), u64)>,
    /// A held hover: since when, the frame name, and when its dump was asked.
    hover: Option<(u64, &'static str, Option<u64>)>,
    /// Whether the warp of the current press was hovered (from beside it, before the press).
    warp_hovered: bool,
    left: bool,
    /// since when the world has stayed ready without a break (None while it is not).
    ready_since: Option<u64>,
    /// the waypoint start (`WP_ENV`).
    wp: Option<WpRoute>,
}

/// The distance in sub-tiles a level warp is pressed from, `D2R_SCRIPT_WARP_PRESS_FROM`.
fn warp_press_from() -> Option<i32> {
    static FROM: std::sync::OnceLock<Option<i32>> = std::sync::OnceLock::new();
    *FROM.get_or_init(|| std::env::var("D2R_SCRIPT_WARP_PRESS_FROM").ok().and_then(|v| v.trim().parse().ok()).filter(|n| *n > PRESS_NEAR))
}
/// The repeat of a warp press made from afar (`warp_press_from`): longer than the run to the warp.
const FAR_PRESS_EVERY_MS: u64 = 9000;

fn gap(a: (u16, u16), b: [f32; 2]) -> i32 {
    (i32::from(a.0) - b[0] as i32).abs().max((i32::from(a.1) - b[1] as i32).abs())
}

impl PortalScript {
    pub fn from_env() -> Option<Self> {
        let list = std::env::var(ENV).ok()?;
        let stages: Vec<StageState> = list.split(',').filter(|s| !s.trim().is_empty()).filter_map(|s| {
            let stage = StageState::parse(s);
            if stage.is_none() {
                eprintln!("portal script: unknown stage {s:?} skipped");
            }
            stage
        }).collect();
        if stages.is_empty() {
            return None;
        }
        let dump = std::env::var_os(DUMP_ENV).map(PathBuf::from);
        let wp = std::env::var(WP_ENV).ok().and_then(|v| v.trim().parse::<u16>().ok());
        eprintln!("portal script: stages {stages:?}, frames {dump:?}, waypoint start {wp:?}");
        Some(Self::new(stages, dump).with_waypoint(wp))
    }

    /// take the town waypoint to `level` before the first stage.
    pub fn with_waypoint(mut self, level: Option<u16>) -> Self {
        self.wp = level.map(|level| WpRoute { level, waypoint: None, leg: WpLeg::Approach { run_ms: None, from: None, still: 0, side: 0 }, began: None });
        self
    }

    /// a server object (0x51); any town waypoint (Act I..V) is the route's target.
    pub fn on_object(&mut self, guid: u32, class: u16, at: (u16, u16)) {
        if let Some(route) = self.wp.as_mut().filter(|_| matches!(class, WAYPOINT_CLASS | 156 | 237 | 398 | 429)) {
            if route.waypoint.is_none() {
                eprintln!("portal script: town waypoint {guid} (class {class}) at {at:?}");
            }
            route.waypoint = Some((guid, at));
        }
    }

    /// the waypoint start; `Some` while it runs (the step to take, if any).
    fn waypoint(&mut self, now: u64, feed: &CastFeed, facts: &Facts) -> Option<Option<Step>> {
        // the route needs only the network world (position, waypoint object, menu), not the renderer,
        // so it begins as soon as both are known and runs while the scene still loads (60 s launch cap).
        let route = self.wp.as_mut().filter(|r| r.leg != WpLeg::Arrived)?;
        if !feed.ready() {
            return Some(None);
        }
        if route.began.is_none() {
            let (Some((guid, at)), Some(here)) = (route.waypoint, facts.position) else { return Some(None) };
            eprintln!("portal script: waypoint start begins at {now} ms: player {here:?}, waypoint {guid} at {at:?}, target level {}", route.level);
        }
        let began = *route.began.get_or_insert(now);
        if now >= began + WP_TIMEOUT_MS {
            eprintln!("portal script: waypoint start FAILED: no travel to level {} in {} s; the stages run from here", route.level, WP_TIMEOUT_MS / 1000);
            route.leg = WpLeg::Arrived;
            return Some(None);
        }
        let Some((guid, at)) = route.waypoint else { return Some(None) };
        let Some(here) = facts.position else { return Some(None) };
        let step = match route.leg {
            WpLeg::Approach { run_ms, from, still, side } => {
                let (dx, dy) = (i32::from(at.0) - i32::from(here.0), i32::from(at.1) - i32::from(here.1));
                if dx.abs().max(dy.abs()) <= WP_OPERATE_WITHIN {
                    eprintln!("portal script: operate waypoint {guid} at {at:?} (player {here:?})");
                    route.leg = WpLeg::Opening { sent: now };
                    Some(Step::OperateWaypoint(guid))
                } else if run_ms.is_none_or(|t| now >= t + WP_RUN_EVERY_MS) {
                    let still = if from == Some(here) { still + 1 } else { 0 };
                    if still >= 2 {
                        let next = crate::cast_script::follow_route(feed, here, at);
                        let (x, y) = if next != here {
                            next
                        } else {
                            let len = f64::from(dx * dx + dy * dy).sqrt().max(1.0);
                            let sign = if side % 2 == 0 { 1.0 } else { -1.0 };
                            let (px, py) = (-f64::from(dy) / len * sign, f64::from(dx) / len * sign);
                            let to = |v: u16, d: f64| (i32::from(v) + (d * f64::from(WP_SIDESTEP)).round() as i32).clamp(0, i32::from(u16::MAX)) as u16;
                            (to(here.0, px), to(here.1, py))
                        };
                        eprintln!("portal script: no progress toward the waypoint at {here:?}; route step to [{x}, {y}]");
                        route.leg = WpLeg::Approach { run_ms: Some(now), from: Some(here), still: 0, side: side + 1 };
                        Some(Step::Walk((x, y)))
                    } else {
                        route.leg = WpLeg::Approach { run_ms: Some(now), from: Some(here), still, side };
                        Some(Step::RunToObject(guid))
                    }
                } else {
                    None
                }
            }
            WpLeg::Opening { sent } => {
                if facts.menu == Some(guid) {
                    eprintln!("portal script: waypoint menu open; travel to level {}", route.level);
                    route.leg = WpLeg::Travelling { sent: now };
                    Some(Step::Travel { object: guid, level: route.level })
                } else {
                    if now >= sent + WP_MENU_TIMEOUT_MS {
                        eprintln!("portal script: no waypoint menu {} s after the operate (open menu {:?}); again", WP_MENU_TIMEOUT_MS / 1000, facts.menu);
                        route.leg = WpLeg::Approach { run_ms: None, from: None, still: 0, side: 0 };
                    }
                    None
                }
            }
            WpLeg::Travelling { sent } => {
                if facts.level == Some(route.level) {
                    eprintln!("portal script: waypoint arrival on level {} at {now} ms", route.level);
                    route.leg = WpLeg::Arrived;
                    self.ready_since = None;
                    self.phase = Phase::Ready { since: None, start: now };
                } else if now >= sent + WP_TRAVEL_TIMEOUT_MS {
                    eprintln!("portal script: no arrival {} s after the travel; again", WP_TRAVEL_TIMEOUT_MS / 1000);
                    route.leg = WpLeg::Approach { run_ms: None, from: None, still: 0, side: 0 };
                }
                None
            }
            WpLeg::Arrived => None,
        };
        Some(step)
    }

    pub fn new(stages: Vec<StageState>, dump: Option<PathBuf>) -> Self {
        Self { stages, dump, at: 0, phase: Phase::Ready { since: None, start: 0 }, before: Vec::new(), moved: None, pressed: None, detour: None, hover: None, warp_hovered: false, left: false, ready_since: None, wp: None }
    }

    fn shot(&self, feed: &CastFeed, name: &str) {
        if let Some(dir) = &self.dump {
            // `-ui`: taken after the UI pass (labels, HUD), `presentation/window/world_host/frame_dump.rs`.
            let file = format!("{:02}-{}-{name}-ui.png", self.at, self.stages.get(self.at).map_or("end", |s| s.tag()));
            eprintln!("portal script: frame {file}");
            feed.dump(dir.join(file));
        }
    }

    fn next_stage(&mut self, now: u64) {
        self.at += 1;
        self.moved = None;
        self.pressed = None;
        self.detour = None;
        self.hover = None;
        self.warp_hovered = false;
        self.phase = Phase::Ready { since: None, start: now };
    }

    fn fail(&mut self, now: u64, why: &str) {
        eprintln!("portal script: stage {:?} FAILED: {why}", self.stages.get(self.at));
        self.next_stage(now);
    }

    /// One tick: the window action to take now, if any.
    pub fn tick(&mut self, now: u64, feed: &CastFeed, facts: &Facts) -> Option<Step> {
        if self.left {
            return None;
        }
        let Some(&stage) = self.stages.get(self.at) else {
            if !matches!(self.phase, Phase::Done) {
                eprintln!("portal script: all stages done, leaving");
                self.phase = Phase::Done;
            }
            self.left = true;
            return Some(Step::Leave);
        };
        self.ready_since = if feed.ready() { Some(self.ready_since.unwrap_or(now)) } else { None };
        // A held hover: the dump after HOVER_MS, the clear SHOT_HOLD_MS after the dump; nothing else meanwhile.
        // Round 1314 (root item 5, the exit hover frame without its label): the dump waits while the world reopens;
        // the hover stays and the dump follows once the world stayed ready READY_HOLD_MS.
        if let Some((since, name, asked)) = self.hover {
            let steady = self.ready_since.is_some_and(|r| now.saturating_sub(r) >= READY_HOLD_MS);
            match asked {
                None if now.saturating_sub(since) >= HOVER_MS && steady => {
                    self.shot(feed, name);
                    self.hover = Some((since, name, Some(now)));
                }
                Some(at) if now.saturating_sub(at) >= SHOT_HOLD_MS => {
                    self.hover = None;
                    return Some(Step::Hover(None));
                }
                _ => {}
            }
            return None;
        }
        if let Some(step) = self.waypoint(now, feed, facts) {
            return step;
        }
        match self.phase {
            Phase::Done => None,
            Phase::Ready { since, start } => {
                let start = if start == 0 { now } else { start };
                if !feed.ready() {
                    self.phase = Phase::Ready { since: None, start };
                    if now.saturating_sub(start) > READY_TIMEOUT_MS {
                        self.fail(now, "the world was never ready");
                    }
                    return None;
                }
                let since = since.unwrap_or(now);
                self.phase = Phase::Ready { since: Some(since), start };
                if now.saturating_sub(since) < READY_HOLD_MS {
                    return None;
                }
                eprintln!("portal script: stage {stage:?} starts at {:?} on level {:?}", facts.position, facts.level);
                self.shot(feed, "start");
                self.phase = Phase::Walk { to_warp: stage == StageState::Den, last: None, start: now, best: i32::MAX, best_at: now, stalls: 0 };
                None
            }
            Phase::Walk { to_warp, last, start, mut best, mut best_at, mut stalls } => {
                let here = facts.position?;
                // Once 0x09 assigns the Den warp, target its position to avoid following a stale town route.
                let den_warp = facts.warps.iter().filter(|w| w.1 == Some(LEVEL_DEN)).min_by_key(|w| gap(here, w.2)).copied();
                if to_warp {
                    if let Some(w) = den_warp {
                        if gap(here, w.2) <= WARP_NEAR {
                            eprintln!("portal script: Den warp {} at {:?}, player at {here:?}", w.0, w.2);
                            self.phase = Phase::PressWarp { warp: Some(w.0), want: LEVEL_DEN, last: None, start: now };
                            return None;
                        }
                    }
                } else if facts.level.is_some_and(|l| l != LEVEL_TOWN) {
                    eprintln!("portal script: out of the town on level {:?} at {here:?}", facts.level);
                    self.phase = Phase::Open { sent: now, step: 0 };
                    return None;
                }
                if now.saturating_sub(start) > WALK_TIMEOUT_MS {
                    self.fail(now, "the walk timed out");
                    return None;
                }
                let target = match den_warp {
                    Some(w) if to_warp => (w.2[0].clamp(0., 65535.) as u16, w.2[1].clamp(0., 65535.) as u16),
                    _ => facts.den_target?,
                };
                let left = gap(here, [f32::from(target.0), f32::from(target.1)]);
                if left + 1 < best {
                    best = left;
                    best_at = now;
                } else if now.saturating_sub(best_at) > STALL_MS {
                    stalls += 1;
                    best_at = now;
                    // From the second stall, step diagonally before rerouting to avoid repeating a blocked path.
                    let side = (stalls >= 2).then(|| {
                        let (dx, dy) = DETOURS[usize::from(stalls) % DETOURS.len()];
                        let at = |v: u16, d: i32| (i32::from(v) + d).clamp(0, 65535) as u16;
                        (at(here.0, dx), at(here.1, dy))
                    });
                    eprintln!("portal script: stalled ({stalls}) at {here:?} ({left} from {target:?}); detour {side:?}, then a new route");
                    if let Some(side) = side {
                        self.detour = Some((side, now + DETOUR_MS));
                    }
                    feed.ask_route([here.0, here.1], [target.0, target.1]);
                }
                if let Some((side, until)) = self.detour {
                    if now < until {
                        if last.is_some_and(|l| now.saturating_sub(l) < RUN_EVERY_MS) {
                            self.phase = Phase::Walk { to_warp, last, start, best, best_at, stalls };
                            return None;
                        }
                        self.phase = Phase::Walk { to_warp, last: Some(now), start, best, best_at, stalls };
                        return Some(Step::Walk(side));
                    }
                    self.detour = None;
                    feed.ask_route([here.0, here.1], [target.0, target.1]);
                }
                if last.is_some_and(|l| now.saturating_sub(l) < RUN_EVERY_MS) {
                    self.phase = Phase::Walk { to_warp, last, start, best, best_at, stalls };
                    return None;
                }
                self.phase = Phase::Walk { to_warp, last: Some(now), start, best, best_at, stalls };
                Some(Step::Walk(crate::cast_script::follow_route(feed, here, target)))
            }
            Phase::PressWarp { warp, want, last, start } => {
                if facts.level == Some(want) {
                    eprintln!("portal script: arrived on level {want}");
                    if want == LEVEL_DEN {
                        // Inside: once the world is ready, press the warp back to the Blood Moor.
                        self.warp_hovered = false;
                        self.phase = Phase::PressWarp { warp: None, want: LEVEL_BLOOD_MOOR, last: None, start: now };
                        return None;
                    }
                    self.next_stage(now);
                    return None;
                }
                // Count press time only while the world is ready.
                if !feed.ready() {
                    self.phase = Phase::PressWarp { warp, want, last, start: now };
                    return None;
                }
                if now.saturating_sub(start) > PRESS_TIMEOUT_MS {
                    eprintln!("portal script: warps known at the timeout: {:?} (player {:?}, level {:?})", facts.warps, facts.position, facts.level);
                    self.fail(now, "the warp press timed out");
                    return None;
                }
                if last.is_some_and(|l| now.saturating_sub(l) < RUN_EVERY_MS) {
                    return None;
                }
                let here = facts.position?;
                let warp = warp
                    .and_then(|id| facts.warps.iter().find(|w| w.0 == id))
                    .or_else(|| facts.warps.iter().filter(|w| w.1 == Some(want)).min_by_key(|w| gap(here, w.2)))
                    .copied();
                let Some((id, _, at)) = warp else { return None };
                if last.is_none() && want != LEVEL_DEN {
                    self.shot(feed, "inside");
                }
                // Approach before pressing to avoid a stalled server walk.
                // `D2R_SCRIPT_WARP_PRESS_FROM=<sub-tiles>` presses the warp from that far
                // instead; the window's warp press then walks the hero (`play/approach`, movement note "Warp press").
                let press_from = warp_press_from();
                if gap(here, at) > press_from.unwrap_or(PRESS_NEAR) {
                    self.phase = Phase::PressWarp { warp: Some(id), want, last: Some(now), start };
                    let to = (at[0].clamp(0., 65535.) as u16, at[1].clamp(0., 65535.) as u16);
                    return Some(Step::Walk(crate::cast_script::follow_route(feed, here, to)));
                }
                // Wait for sustained readiness so a level reopen cannot interrupt the hover frame.
                // The far press of the Den warp is made at once, while the hero still runs (no hold, no
                // hover frame): the walk before it would carry the hero onto the warp meanwhile.
                let far = press_from.is_some() && want == LEVEL_DEN;
                if !far && (now.saturating_sub(start) < READY_HOLD_MS || !self.ready_since.is_some_and(|r| now.saturating_sub(r) >= READY_HOLD_MS)) {
                    return None;
                }
                // Hover from beside the warp to keep the label on screen.
                if !far && !self.warp_hovered {
                    self.warp_hovered = true;
                    self.phase = Phase::PressWarp { warp: Some(id), want, last: Some(now), start };
                    self.hover = Some((now, if want == LEVEL_DEN { "warp-hover" } else { "exit-hover" }, None));
                    return Some(Step::Hover(Some((UNIT_WARP, id))));
                }
                // A press from afar is not repeated while the hero is on the way (one press, one walk).
                if self.pressed.is_some_and(|l| now.saturating_sub(l) < if press_from.is_some() { FAR_PRESS_EVERY_MS } else { PRESS_EVERY_MS }) {
                    return None;
                }
                eprintln!("portal script: press warp {id} toward level {want} (at {here:?}, warp at {at:?}, level {:?})", facts.level);
                self.pressed = Some(now);
                self.phase = Phase::PressWarp { warp: Some(id), want, last: Some(now), start };
                Some(Step::Press { unit_type: UNIT_WARP, id })
            }
            Phase::Open { sent, step } => {
                if step == 0 {
                    self.before = facts.portals.iter().map(|p| p.0).collect();
                }
                // A new town portal object of the player.
                if step > 0 {
                    if let Some(p) = facts.portals.iter().find(|p| p.1 == OBJECT_TOWN_PORTAL && !self.before.contains(&p.0)) {
                        eprintln!("portal script: {stage:?} opened portal {} at {:?} mode {}", p.0, p.3, p.2);
                        self.phase = Phase::HoverPortal { portal: p.0, since: now, open_at: None };
                        return Some(Step::Hover(Some((UNIT_OBJECT, p.0))));
                    }
                    if now.saturating_sub(sent) > OPEN_TIMEOUT_MS {
                        self.fail(now, "no portal opened");
                        return None;
                    }
                }
                if step > 0 && now.saturating_sub(sent) < STEP_MS {
                    return None;
                }
                let here = facts.position?;
                let action = match (stage, step) {
                    (StageState::Belt, 0) if facts.belt_scroll.is_none() => {
                        // Only the bag has one: Shift + left click moves it to the belt; wait for the server.
                        match (facts.bag_scroll, self.moved) {
                            (Some(item), None) => {
                                eprintln!("portal script: scroll {item} from the bag to the belt");
                                self.moved = Some(now);
                                return Some(Step::StoredToBelt(item));
                            }
                            (_, Some(at)) if now.saturating_sub(at) <= OPEN_TIMEOUT_MS => return None,
                            _ => None,
                        }
                    }
                    (StageState::Belt, 0) => facts.belt_scroll.map(|(slot, item)| Step::UseBelt { slot, item }),
                    (StageState::Bag, 0) => facts.bag_scroll.map(Step::UseItem),
                    (StageState::Tome, 0) => facts.tome.map(Step::UseItem),
                    (StageState::Skill, 0) => Some(Step::SelectRight(SKILL_BOOK_TOWNPORTAL)),
                    (StageState::Skill, 1) => {
                        let p = |v: u16, d: i32| (i32::from(v) + d).clamp(0, 65535) as u16;
                        Some(Step::CastRight(CastAim::Point { x: p(here.0, CAST_OFFSET), y: p(here.1, CAST_OFFSET) }))
                    }
                    _ => None,
                };
                let Some(action) = action else {
                    if step == 0 {
                        self.fail(now, "no item for this stage");
                    }
                    return None;
                };
                eprintln!("portal script: {stage:?} open step {step}: {action:?}");
                self.phase = Phase::Open { sent: now, step: step + 1 };
                Some(action)
            }
            Phase::HoverPortal { portal, since, open_at } => {
                // Start hover timing at mode 2 (objects.txt 720 ms). Mode 1 has no selectable label.
                let open = facts.portals.iter().any(|p| p.0 == portal && p.2 == 2);
                let open_at = match (open_at, open) {
                    (Some(t), _) => t,
                    (None, true) => {
                        self.phase = Phase::HoverPortal { portal, since, open_at: Some(now) };
                        return None;
                    }
                    (None, false) if now.saturating_sub(since) > OPEN_TIMEOUT_MS => {
                        eprintln!("portal script: portal {portal} never reached mode 2");
                        now.saturating_sub(HOVER_MS)
                    }
                    (None, false) => return None,
                };
                if now.saturating_sub(open_at) < HOVER_MS {
                    return None;
                }
                self.shot(feed, "portal-hover");
                self.hover = Some((since, "portal-hover", Some(now)));
                self.phase = Phase::PressPortal { portal: Some(portal), to_town: true, last: None, start: now };
                None
            }
            Phase::PressPortal { portal, to_town, last, start } => {
                let arrived = if to_town { facts.level == Some(LEVEL_TOWN) } else { facts.level.is_some_and(|l| l != LEVEL_TOWN) };
                if arrived {
                    eprintln!("portal script: {stage:?} portal took the player to level {:?}", facts.level);
                    if to_town {
                        self.phase = Phase::PressPortal { portal: None, to_town: false, last: None, start: now };
                    } else {
                        self.next_stage(now);
                    }
                    return None;
                }
                if now.saturating_sub(start) > PRESS_TIMEOUT_MS + READY_TIMEOUT_MS {
                    self.fail(now, "the portal press timed out");
                    return None;
                }
                if !feed.ready() || last.is_some_and(|l| now.saturating_sub(l) < RUN_EVERY_MS) {
                    return None;
                }
                let here = facts.position?;
                let (id, _, _, at) = portal
                    .and_then(|id| facts.portals.iter().find(|p| p.0 == id))
                    .or_else(|| facts.portals.iter().filter(|p| p.1 == OBJECT_TOWN_PORTAL).min_by_key(|p| gap(here, p.3)))
                    .copied()?;
                if last.is_none() && !to_town {
                    self.shot(feed, "town");
                }
                if gap(here, at) > PRESS_NEAR {
                    self.phase = Phase::PressPortal { portal: Some(id), to_town, last: Some(now), start };
                    let to = (at[0].clamp(0., 65535.) as u16, at[1].clamp(0., 65535.) as u16);
                    return Some(Step::Walk(crate::cast_script::follow_route(feed, here, to)));
                }
                if self.pressed.is_some_and(|l| now.saturating_sub(l) < PRESS_EVERY_MS) {
                    return None;
                }
                eprintln!("portal script: press portal {id} (to town {to_town}, at {here:?}, level {:?})", facts.level);
                self.pressed = Some(now);
                self.phase = Phase::PressPortal { portal: Some(id), to_town, last: Some(now), start };
                Some(Step::Press { unit_type: UNIT_OBJECT, id })
            }
        }
    }
}

/// Use the room under the player when revealed rooms span multiple levels and `ClientWorld::current_level` is None.
pub use crate::portal_pick::level_at as level_at;

/// The Blood Moor warp cell toward the Den of Evil (subtiles) from the installed generator for the act seed.
#[cfg(d2r_world_host)]
pub fn den_target(seed: u32, difficulty: usize) -> Result<Option<(u16, u16)>, String> {
    use d2r_map::generation::seed_pairing::UserSeed;
    use d2r_map::generation::seed_world::{PlanOptions, SeedGenerator};

    let root = std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| PathBuf::from("."), PathBuf::from);
    d2r_assets::gamefiles::init_from_env().map_err(|e| e.to_string())?;
    let mut generator = SeedGenerator::open(&root).map_err(|e| e.to_string())?;
    let seed = UserSeed::CommandLine(seed);
    let layout = generator.level_plan(seed, difficulty, i32::from(LEVEL_BLOOD_MOOR), &PlanOptions::default()).map_err(|e| e.to_string())?.layout;
    let warps = generator.act1_level_warps(seed, difficulty, &layout).map_err(|e| e.to_string())?;
    Ok(warps
        .cells
        .iter()
        .find(|c| c.dest == i32::from(LEVEL_DEN) && c.warp_id >= 0)
        .map(|c| ((c.tile[0] * 5 + 2).clamp(0, 65535) as u16, (c.tile[1] * 5 + 2).clamp(0, 65535) as u16)))
}

/// the town portal items of the local player as the script sees them: the first Scroll of Town Portal
/// (`tsc`) in the belt (slot, id), the first in the bag, and the first Tome of Town Portal (`tbk`) in the bag.
pub fn tp_items(items: &crate::live_items::LiveItems) -> (Option<(u8, u32)>, Option<u32>, Option<u32>) {
    use crate::live_items::Place;
    let (mut belt, mut bag, mut tome) = (None, None, None);
    for item in items.items().filter(|i| items.is_local(i)) {
        match (item.code.as_ref().map(|c| c.as_str()), item.place) {
            (Some("tsc"), Place::Belt(slot)) => belt = belt.or(Some((slot, item.id))),
            (Some("tsc"), Place::Bag { .. }) => bag = bag.or(Some(item.id)),
            (Some("tbk"), Place::Bag { .. }) => tome = tome.or(Some(item.id)),
            _ => {}
        }
    }
    (belt, bag, tome)
}

#[cfg(test)]
#[path = "tp_paths_tests.rs"]
mod tp_paths_tests;

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn ready_feed() -> CastFeed {
        let feed = CastFeed::default();
        feed.set_ready(true);
        feed
    }

    pub(super) fn run(s: &mut PortalScript, feed: &CastFeed, from: u64, to: u64, facts: &Facts) -> Vec<(u64, Step)> {
        (from..=to).step_by(100).filter_map(|t| s.tick(t, feed, facts).map(|x| (t, x))).collect()
    }

    #[test]
    fn portal_script_den_walks_hovers_presses_and_returns() {
        let feed = ready_feed();
        let mut s = PortalScript::new(vec![StageState::Den], Some(PathBuf::from("frames")));
        let mut f = Facts { position: Some((100, 100)), level: Some(1), den_target: Some((300, 300)), ..Default::default() };
        let steps = run(&mut s, &feed, 1000, 6000, &f);
        assert!(matches!(steps.first(), Some((_, Step::Walk(_)))), "{steps:?}");
        // The Den warp comes in range.
        f.level = Some(2);
        f.position = Some((290, 290));
        f.warps = vec![(77, Some(8), [300.0, 300.0]), (78, Some(3), [295.0, 295.0])];
        let _ = feed.take_dumps();
        let steps = run(&mut s, &feed, 6100, 8000, &f);
        // 10 away: the client walks up before it hovers and presses.
        assert_eq!(steps[0].1, Step::Walk((300, 300)));
        assert!(!steps.iter().any(|(_, x)| matches!(x, Step::Press { .. } | Step::Hover(_))), "{steps:?}");
        // Beside it: hover, the dump while hovered, the clear SHOT_HOLD_MS later, then the press.
        f.position = Some((298, 299));
        let steps = run(&mut s, &feed, 8100, 11000, &f);
        let kinds: Vec<_> = steps.iter().map(|x| x.1).filter(|x| !matches!(x, Step::Walk(_))).collect();
        assert_eq!(kinds, vec![Step::Hover(Some((5, 77))), Step::Hover(None), Step::Press { unit_type: 5, id: 77 }], "{steps:?}");
        let at = |k: Step| steps.iter().find(|x| x.1 == k).unwrap().0;
        assert!(at(Step::Hover(None)) - at(Step::Hover(Some((5, 77)))) >= HOVER_MS + SHOT_HOLD_MS, "{steps:?}");
        let dumps = feed.take_dumps();
        assert_eq!(dumps.len(), 1, "{dumps:?}");
        assert!(dumps[0].ends_with("00-den-warp-hover-ui.png"), "{dumps:?}");
        // Inside the Den: the warp back.
        f.level = Some(8);
        f.warps = vec![(90, Some(2), [20.0, 20.0])];
        f.position = Some((21, 22));
        let steps = run(&mut s, &feed, 11100, 17000, &f);
        assert!(steps.iter().any(|(_, x)| *x == Step::Hover(Some((5, 90)))), "{steps:?}");
        assert!(steps.iter().any(|(_, x)| *x == Step::Press { unit_type: 5, id: 90 }), "{steps:?}");
        assert!(feed.take_dumps().iter().any(|d| d.ends_with("00-den-exit-hover-ui.png")));
        f.level = Some(2);
        let steps = run(&mut s, &feed, 17100, 25000, &f);
        assert_eq!(steps.last().map(|x| x.1), Some(Step::Leave), "{steps:?}");
    }

    #[test]
    fn portal_script_den_walk_stall_asks_a_route_and_walks_to_the_assigned_warp() {
        let feed = ready_feed();
        let mut s = PortalScript::new(vec![StageState::Den], None);
        let f = Facts { position: Some((100, 100)), level: Some(2), den_target: Some((300, 300)), ..Default::default() };
        let steps = run(&mut s, &feed, 1000, 4000, &f);
        assert!(matches!(steps.first(), Some((_, Step::Walk((300, 300))))), "{steps:?}");
        let _ = feed.take_route_ask();
        // Standing still: after the stall time a new route is asked from here.
        run(&mut s, &feed, 4100, 11000, &f);
        assert_eq!(feed.take_route_ask(), Some(([100, 100], [300, 300])));
        // The Den warp is assigned 40 away: it becomes the walk target; no press from afar.
        let mut f = f;
        f.warps = vec![(77, Some(8), [140.0, 140.0])];
        let steps = run(&mut s, &feed, 11100, 30000, &f);
        assert!(steps.iter().any(|(_, x)| *x == Step::Walk((140, 140))), "{steps:?}");
        assert!(!steps.iter().any(|(_, x)| matches!(x, Step::Press { .. } | Step::Hover(_))), "{steps:?}");
        // From the second stall at one point: a sideways detour step first.
        assert!(steps.iter().any(|(_, x)| matches!(x, Step::Walk((88 | 112, 88 | 112)))), "{steps:?}");
        assert_eq!(feed.take_route_ask(), Some(([100, 100], [140, 140])));
    }

    #[test]
    fn portal_script_belt_scroll_moves_uses_and_takes_the_portal_both_ways() {
        let feed = ready_feed();
        let mut s = PortalScript::new(vec![StageState::Belt], None);
        let mut f = Facts { position: Some((200, 200)), level: Some(2), den_target: Some((300, 300)), bag_scroll: Some(41), ..Default::default() };
        let steps = run(&mut s, &feed, 1000, 6000, &f);
        assert!(steps.iter().any(|(_, x)| *x == Step::StoredToBelt(41)), "{steps:?}");
        f.bag_scroll = None;
        f.belt_scroll = Some((0, 41));
        let steps = run(&mut s, &feed, 6100, 7000, &f);
        assert_eq!(steps[0].1, Step::UseBelt { slot: 0, item: 41 });
        f.portals = vec![(500, 59, 2, [203.0, 203.0])];
        let steps = run(&mut s, &feed, 7100, 9000, &f);
        assert_eq!(steps[0].1, Step::Hover(Some((2, 500))));
        // The hover clears after the dump had time to land, before the press.
        let clear = steps.iter().position(|x| x.1 == Step::Hover(None)).expect("hover cleared");
        let press = steps.iter().position(|x| x.1 == Step::Press { unit_type: 2, id: 500 }).expect("pressed");
        assert!(clear < press && steps[clear].0 - steps[0].0 >= HOVER_MS + SHOT_HOLD_MS, "{steps:?}");
        // In town the portal back is another unit.
        f.level = Some(1);
        f.portals = vec![(600, 59, 2, [50.0, 50.0])];
        f.position = Some((52, 52));
        let steps = run(&mut s, &feed, 9100, 12000, &f);
        assert!(steps.iter().any(|(_, x)| *x == Step::Press { unit_type: 2, id: 600 }), "{steps:?}");
        f.level = Some(2);
        let steps = run(&mut s, &feed, 12100, 16000, &f);
        assert_eq!(steps.last().map(|x| x.1), Some(Step::Leave), "{steps:?}");
    }

    #[test]
    fn portal_script_skill_selects_220_then_casts_beside_the_player() {
        let feed = ready_feed();
        let mut s = PortalScript::new(vec![StageState::Skill, StageState::Tome], None);
        let f = Facts { position: Some((200, 200)), level: Some(2), tome: Some(9), ..Default::default() };
        let steps = run(&mut s, &feed, 1000, 6000, &f);
        assert_eq!(steps[0].1, Step::SelectRight(220));
        assert_eq!(steps[1].1, Step::CastRight(CastAim::Point { x: 203, y: 203 }));
        // No portal: the stage fails after its timeout and the tome stage goes on.
        let steps = run(&mut s, &feed, 6100, 20000, &f);
        assert!(steps.iter().any(|(_, x)| *x == Step::UseItem(9)), "{steps:?}");
    }

    #[test]
    fn portal_script_level_at_takes_the_room_under_the_player() {
        // Blood Moor (2) rooms are still revealed beside Den of Evil (8) rooms.
        let rooms = [(2, 1070, 880), (2, 1078, 880), (8, 1500, 1000), (8, 1500, 1008)];
        assert_eq!(level_at(&rooms, (7517, 5020)), Some(8), "tile (1503, 1004)");
        assert_eq!(level_at(&rooms, (5395, 4405)), Some(2), "tile (1079, 881)");
        assert_eq!(level_at(&rooms, (10, 10)), None);
    }

    /// Round 1314 (item 5): a held hover dumps only after the world stayed ready READY_HOLD_MS (not into a reopen).
    #[test]
    fn portal_script_hover_dump_waits_for_a_steady_world() {
        let dir = std::env::temp_dir().join("portal-hover");
        let mut s = PortalScript::new(vec![StageState::Den], Some(dir));
        let feed = CastFeed::default();
        let facts = Facts::default();
        s.hover = Some((0, "exit-hover", None));
        run(&mut s, &feed, 0, 3000, &facts);
        assert!(feed.take_dumps().is_empty(), "no dump while the world reopens");
        feed.set_ready(true);
        run(&mut s, &feed, 3100, 5500, &facts);
        assert!(feed.take_dumps().is_empty(), "no dump before READY_HOLD_MS of steady world");
        run(&mut s, &feed, 5600, 5700, &facts);
        assert!(feed.take_dumps().iter().any(|d| d.ends_with("00-den-exit-hover-ui.png")));
    }

    /// Round 1315 (root item 1, waypoint start): run to the town waypoint, operate it, travel on the menu, then the
    /// TP stage opens its portal at once on the arrival level.
    #[test]
    fn portal_script_waypoint_start_travels_then_opens_the_portal_outside() {
        let feed = ready_feed();
        let mut s = PortalScript::new(vec![StageState::Tome], None).with_waypoint(Some(3));
        let mut f = Facts { position: Some((100, 100)), level: Some(1), tome: Some(9), ..Default::default() };
        // No waypoint known yet: nothing.
        assert!(run(&mut s, &feed, 1000, 4000, &f).is_empty());
        s.on_object(55, 119, (120, 110));
        let steps = run(&mut s, &feed, 4100, 5000, &f);
        assert_eq!(steps.first().map(|x| x.1), Some(Step::RunToObject(55)), "{steps:?}");
        f.position = Some((118, 109));
        let steps = run(&mut s, &feed, 5100, 6000, &f);
        assert_eq!(steps.first().map(|x| x.1), Some(Step::OperateWaypoint(55)), "{steps:?}");
        f.menu = Some(55);
        let steps = run(&mut s, &feed, 6100, 6200, &f);
        assert_eq!(steps.first().map(|x| x.1), Some(Step::Travel { object: 55, level: 3 }), "{steps:?}");
        f.menu = None;
        f.level = Some(3);
        f.position = Some((400, 400));
        // Arrival: the stage waits for a steady world, then opens the tome portal (no walk: outside the town).
        let steps = run(&mut s, &feed, 6300, 12000, &f);
        assert!(!steps.iter().any(|(_, x)| matches!(x, Step::Walk(_))), "{steps:?}");
        assert!(steps.iter().any(|(_, x)| *x == Step::UseItem(9)), "{steps:?}");
    }

    #[test]
    fn portal_script_parses_the_stage_list() {
        assert_eq!(StageState::parse("tome"), Some(StageState::Tome));
        assert_eq!(StageState::parse("nope"), None);
    }
}
