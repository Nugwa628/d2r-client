//! Release gate approach rules for `Roof` and `RoofWalk` (`play.rs`, test driver only).
//!
//! - **Progress.** A detour around a building may increase straight-line distance for longer than
//!   [`crate::move_script::APPROACH_STALL_MS`] (5 s). Count progress when either the direct
//!   distance or the remaining route length ([`route_left`]) decreases.
//! - **Targets.** A depth spot (box centre + (-7, -7)) inside a wall, or a box whose centre no route reaches, cost the
//!   step its 5 s and failed it. Targets are now checked on the lane's stamped plan grid, the grid the window's
//!   `client_route` plans on ([`reachable_spot`]).
//!
//! Repeated legs with no movement still stall the step and fail `scripts/release_gate.py` as `move-loop`.

use d2r_game::client_route::client_route;
use d2r_game::click_path::WalkPlanner;

/// The approach progress of one step: the smallest straight distance and route left seen, and when either last
/// shrank (ms); `start_d` is the straight distance of its first sample. `budget_d` sizes its step budget
/// ([`approach_budget_ms`]): the first distance or the first route left known, whichever is longer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Progress {
    pub best_d: u32,
    pub best_route: Option<u32>,
    pub since: u64,
    pub start_d: u32,
    /// gate-flakes 1210: the route's first length counts too (a straight-distance budget can cut a longer route that
    /// still moves).
    pub budget_d: u32,
    pub(crate) roof_run: Option<RoofRun>,
}

/// One stationary Rogue approach. Keep the written leg, never a reusable sidestep.
/// A local write is evidence of a request only. Arrival still needs the ordinary
/// roof check, and only the original progress measures can extend the stall clock.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RoofRun {
    from: [u16; 2],
    leg: [u16; 2],
    dest: [u16; 2],
    remaining: u32,
    placement: u64,
    since: u64,
    writes: u32,
    waiting: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RoofAction {
    Run,
    Short([u16; 2]),
    AwaitPosition,
}

pub(crate) fn rogue_roof(name: &str) -> bool {
    matches!(name, "rogue.roof1" | "rogue.roof2")
}

/// The published cottage and complete route must still match the sample
/// taken before choosing the leg. An in-flight answer is not usable here.
pub(crate) fn roof_snapshot(
    feed: &crate::casts::CastFeed, id: &str, dest: (u16, u16), points: &[[u16; 2]],
    level: Option<u16>, origin: Option<u16>,
) -> bool {
    let ready = feed.ready_level();
    feed.ready() && level.is_some() && ready.is_some() && (ready == level || ready == origin)
        && feed.roof_boxes().iter().any(|(i, c, _)| i == id && *c == dest)
        && matches!(feed.route(), (Some((t, path)), false) if t == [dest.0, dest.1] && path.as_slice() == points)
}

impl RoofRun {
    /// Require a route with an actual first leg, matching the current request.
    /// The caller discards the previous sample on missing data or other escapes.
    pub(crate) fn current(
        prior: Option<Self>, route: &[[u16; 2]], from: [u16; 2], leg: [u16; 2],
        dest: [u16; 2], placement: u64, now: u64,
    ) -> Option<Self> {
        if route.first() != Some(&from) || route.get(1) != Some(&leg) || cheb(from, leg) <= FLIP_LEG {
            return None;
        }
        let remaining = route_left(route, dest)?;
        let same = prior.filter(|p| {
            p.from == from && p.leg == leg && p.dest == dest && p.remaining == remaining && p.placement == placement
        });
        Some(same.unwrap_or(Self { from, leg, dest, remaining, placement, since: now, writes: 0, waiting: false }))
    }

    pub(crate) fn action(&self, now: u64, choose: impl FnOnce() -> Option<[u16; 2]>) -> RoofAction {
        use crate::gate_block::{ESCAPE_MOVED, ESCAPE_WAIT_MS};
        use crate::move_script::{APPROACH_STALL_MS, AWAIT_RETRY_MS};
        const AFTER: u64 = APPROACH_STALL_MS - ESCAPE_WAIT_MS;
        if self.waiting {
            return RoofAction::AwaitPosition;
        }
        if now.saturating_sub(self.since) < AFTER || u64::from(self.writes) < AFTER.div_ceil(AWAIT_RETRY_MS) {
            return RoofAction::Run;
        }
        match choose() {
            Some(p) if (ESCAPE_MOVED..cheb(self.from, self.leg)).contains(&cheb(self.from, p)) => RoofAction::Short(p),
            _ => RoofAction::Run,
        }
    }

    /// Keep the ordinary write path even for a clamped command. Only an exact,
    /// successfully written run advances the watch. Refusal or error breaks it.
    pub(crate) fn write(
        mut self, requested: [u16; 2], command: Option<&d2_gs::movement::MoveCommand>,
        send: impl FnOnce(&d2_gs::movement::MoveCommand) -> bool,
    ) -> Option<Self> {
        let command = command?;
        if !send(command) {
            return None;
        }
        let d2_gs::movement::MoveCommand::Run(p) = command else { return None };
        if [p.x, p.y] != requested {
            return None;
        }
        self.writes += 1;
        self.waiting = requested != self.leg;
        Some(self)
    }
}

/// A step without progress times out after [`crate::move_script::APPROACH_STALL_MS`].
/// To avoid cutting short a long walk that is still progressing, allow the larger of the flat
/// budget and 10 s plus 100 ms per subtile of initial distance.
pub const APPROACH_FLOOR_MS: u64 = 10_000;
pub const APPROACH_MS_PER_TILE: u64 = 100;

pub fn approach_budget_ms(flat_ms: u64, start_d: u32) -> u64 {
    flat_ms.max(APPROACH_FLOOR_MS + APPROACH_MS_PER_TILE * u64::from(start_d))
}

impl Progress {
    /// The first sample of a step.
    pub fn start(d: u32, route: Option<u32>, now: u64) -> Self {
        Self { best_d: d, best_route: route, since: now, start_d: d, budget_d: d.max(route.unwrap_or(0)), roof_run: None }
    }

    /// One sample: `d` the straight (Chebyshev) distance, `route` the route left when the route answer was planned
    /// from the hero's cell (None: not known this tick; the route best stays). Either one shrinking is progress.
    pub fn sample(self, d: u32, route: Option<u32>, now: u64) -> Self {
        let closer = d < self.best_d;
        let shorter = match (route, self.best_route) {
            (Some(r), Some(b)) => r < b,
            (Some(_), None) => true,
            _ => false,
        };
        Self {
            roof_run: if closer || shorter || route.is_none() { None } else { self.roof_run },
            best_d: self.best_d.min(d),
            best_route: match (route, self.best_route) {
                (Some(r), Some(b)) => Some(r.min(b)),
                (r, b) => r.or(b),
            },
            since: if closer || shorter { now } else { self.since },
            start_d: self.start_d,
            budget_d: match (self.best_route, route) {
                (None, Some(r)) => self.budget_d.max(r),
                _ => self.budget_d,
            },
        }
    }

    /// No progress for `limit_ms`.
    pub fn stalled(&self, now: u64, limit_ms: u64) -> bool {
        now.saturating_sub(self.since) >= limit_ms
    }
}

fn cheb(a: [u16; 2], b: [u16; 2]) -> u32 {
    (i32::from(a[0]) - i32::from(b[0])).unsigned_abs().max((i32::from(a[1]) - i32::from(b[1])).unsigned_abs())
}

/// Whether `box_centre` lies within `reach` (Chebyshev sub-tiles) of `here` and, when a roof tour
/// already started at `origin` (for example the camp on a second cottage check), of `origin` as well.
pub fn roof_box_in_reach(here: (u16, u16), origin: Option<(u16, u16)>, box_centre: (u16, u16), reach: u16) -> bool {
    let limit = u32::from(reach);
    let box_pt = [box_centre.0, box_centre.1];
    cheb([here.0, here.1], box_pt) <= limit && origin.is_none_or(|o| cheb([o.0, o.1], box_pt) <= limit)
}

/// Choose the nearest unvisited, reachable roof box within `reach` of `here` and `origin`.
/// Enforcing `reach` from `origin` prevents a second cottage step from chaining out of the first
/// cottage's area into deeper levels while preserving a valid second cottage within camp range.
pub fn select_roof_box<'a>(
    boxes: &'a [(String, (u16, u16), bool)],
    done: &[String],
    here: (u16, u16),
    origin: Option<(u16, u16)>,
    reach: u16,
    mut reachable: impl FnMut(&str, (u16, u16)) -> bool,
) -> Option<(&'a str, (u16, u16))> {
    let mut near: Vec<&(String, (u16, u16), bool)> = boxes
        .iter()
        .filter(|(id, p, _)| !done.contains(id) && roof_box_in_reach(here, origin, *p, reach))
        .collect();
    near.sort_by_key(|(_, p, _)| {
        let p = [p.0, p.1];
        (cheb([here.0, here.1], p), origin.map_or(0, |o| cheb([o.0, o.1], p)))
    });
    near.into_iter()
        .find(|(id, p, _)| reachable(id, *p))
        .map(|(id, p, _)| (id.as_str(), *p))
}

/// The route left of a route answer `points` ([start, legs ..., end], act sub-tiles) toward `dest`: the legs'
/// Chebyshev polyline, plus the end's distance to `dest` (an unreachable target's remainder). None without points.
pub fn route_left(points: &[[u16; 2]], dest: [u16; 2]) -> Option<u32> {
    let last = *points.last()?;
    Some(points.windows(2).map(|w| cheb(w[0], w[1])).sum::<u32>() + cheb(last, dest))
}

/// The cell the hero can reach nearest `target` (act sub-tiles) on the plan grid, by the client's own route
/// (`client_route` from `here`: the target, an adjusted blocked target or the reached cell
/// nearest it), when it lies within `tol` of `target`; None otherwise (also off the grid). The route's cell count
/// comes with it.
pub fn reachable_spot(planner: &WalkPlanner, here: (u16, u16), target: (u16, u16), tol: u32) -> Option<((u16, u16), usize)> {
    let o = planner.origin;
    let cell = |p: (u16, u16)| -> Option<[i32; 2]> {
        let (x, y) = (i64::from(p.0) - o[0], i64::from(p.1) - o[1]);
        let inside = x >= 0 && y >= 0 && x < i64::from(planner.grid.width) && y < i64::from(planner.grid.height);
        inside.then_some([x as i32, y as i32])
    };
    let r = client_route(planner.grid.as_ref(), cell(here)?, cell(target)?);
    let end = (u16::try_from(i64::from(r.end[0]) + o[0]).ok()?, u16::try_from(i64::from(r.end[1]) + o[1]).ok()?);
    (cheb([end.0, end.1], [target.0, target.1]) <= tol).then_some((end, r.cells.len()))
}

/// gate-flakes 1210: [`reachable_spot`], and when its route end is not within `tol` of `target`, the pattern-free
/// cell within `tol` of `target` (nearest first) that the client's route from `here` reaches exactly. The route's
/// direct branch moves a blocked target toward the start, which from a cell beside a building can
/// land on its far side, so a later tick from a cell taken mid-walk can find no spot at all. The cells
/// are taken from one breadth-first fill of the pattern-free cells from `here` (8 neighbours, the route's search
/// box), and each candidate is confirmed by `client_route` itself. Same tolerance: no spot farther from the
/// asked one than before.
pub fn reachable_spot_near(planner: &WalkPlanner, here: (u16, u16), target: (u16, u16), tol: u32) -> Option<((u16, u16), usize)> {
    use d2r_game::path::{self, mask, PLAYER_SIZE};
    if let Some(s) = reachable_spot(planner, here, target, tol) {
        return Some(s);
    }
    let grid = planner.grid.as_ref();
    let (w, h) = (i64::from(grid.width), i64::from(grid.height));
    let o = planner.origin;
    let cell = |p: (u16, u16)| -> Option<[i32; 2]> {
        let (x, y) = (i64::from(p.0) - o[0], i64::from(p.1) - o[1]);
        (x >= 0 && y >= 0 && x < w && y < h).then_some([x as i32, y as i32])
    };
    let free = |c: [i32; 2]| !path::blocked(grid, c, PLAYER_SIZE, mask::PLAYER_PATH);
    let (from, goal) = (cell(here)?, cell(target)?);
    // the route's start: the nearest free cell within `client_route::START_REACH`
    let reach = d2r_game::client_route::START_REACH;
    let start = (0..=reach).find_map(|r| {
        (-r..=r).flat_map(|dx| (-r..=r).map(move |dy| [from[0] + dx, from[1] + dy])).filter(|&c| free(c)).min_by_key(|c| (c[0] - from[0]).pow(2) + (c[1] - from[1]).pow(2))
    })?;
    let margin = d2r_game::client_route::ROUTE_MARGIN;
    let lo = [start[0].min(goal[0]) - margin, start[1].min(goal[1]) - margin];
    let hi = [start[0].max(goal[0]) + margin, start[1].max(goal[1]) + margin];
    let bw = (hi[0] - lo[0] + 1) as usize;
    let index = |c: [i32; 2]| (c[1] - lo[1]) as usize * bw + (c[0] - lo[0]) as usize;
    let inside = |c: [i32; 2]| c[0] >= lo[0] && c[1] >= lo[1] && c[0] <= hi[0] && c[1] <= hi[1] && c[0] >= 0 && c[1] >= 0 && i64::from(c[0]) < w && i64::from(c[1]) < h;
    let mut seen = vec![false; bw * (hi[1] - lo[1] + 1) as usize];
    let mut queue = std::collections::VecDeque::from([start]);
    seen[index(start)] = true;
    while let Some(c) = queue.pop_front() {
        for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1), (-1, -1), (1, -1), (-1, 1), (1, 1)] {
            let n = [c[0] + dx, c[1] + dy];
            if inside(n) && !seen[index(n)] && free(n) {
                seen[index(n)] = true;
                queue.push_back(n);
            }
        }
    }
    let t = tol as i32;
    let mut cands: Vec<[i32; 2]> = (-t..=t).flat_map(|dx| (-t..=t).map(move |dy| [goal[0] + dx, goal[1] + dy])).filter(|&c| inside(c) && seen[index(c)]).collect();
    cands.sort_by_key(|c| ((c[0] - goal[0]).abs().max((c[1] - goal[1]).abs()), (c[0] - goal[0]).pow(2) + (c[1] - goal[1]).pow(2)));
    cands.into_iter().find_map(|c| {
        let r = client_route(grid, from, c);
        let act = (u16::try_from(i64::from(c[0]) + o[0]).ok()?, u16::try_from(i64::from(c[1]) + o[1]).ok()?);
        (r.reached && r.end == c).then_some((act, r.cells.len()))
    })
}

/// Detect alternating 0x03 sends for one leg farther than [`FLIP_LEG`] from the confirmed cell.
/// Count returns to a previous distinct destination within the step. The cause may depend on unit
/// positions or the drawn start. Log movement state once at [`FLIP_RETURNS`] returns.
pub const FLIP_RETURNS: u32 = 4;
pub const FLIP_LEG: u32 = 8;

#[derive(Debug, Default)]
pub struct FlipWatch {
    key: Option<(&'static str, [u16; 2])>,
    seen: Vec<String>,
    prev: Option<String>,
    returns: u32,
}

/// `run leg -> [x, y]` of a step detail.
pub fn leg_of(detail: &str) -> Option<[u16; 2]> {
    let rest = &detail[detail.find("run leg -> [")? + 12..];
    let (x, rest) = rest.split_once(", ")?;
    let y = rest.split_once(']')?.0;
    Some([x.trim().parse().ok()?, y.trim().parse().ok()?])
}

impl FlipWatch {
    /// One step line: its step name, detail, the commands it wrote and the confirmed cell. Some(leg) when this line
    /// makes the row's returns reach [`FLIP_RETURNS`] (once per row).
    pub fn note(&mut self, name: &'static str, detail: &str, sent: &str, here: Option<(u16, u16)>) -> Option<[u16; 2]> {
        let far = leg_of(detail).zip(here).filter(|(l, h)| cheb(*l, [h.0, h.1]) > FLIP_LEG).map(|(l, _)| l);
        let Some(leg) = far else {
            if !detail.contains("route pending from ") {
                *self = Self::default();
            }
            return None;
        };
        if self.key != Some((name, leg)) {
            *self = Self { key: Some((name, leg)), ..Self::default() };
        } else if self.prev.as_deref() != Some(sent) && self.seen.iter().any(|s| s == sent) {
            self.returns += 1;
            if self.returns == FLIP_RETURNS {
                self.remember(sent);
                return Some(leg);
            }
        }
        self.remember(sent);
        None
    }

    fn remember(&mut self, sent: &str) {
        if !self.seen.iter().any(|s| s == sent) {
            self.seen.push(sent.to_string());
        }
        self.prev = Some(sent.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::move_script::APPROACH_STALL_MS as LIMIT;
    use std::sync::Arc;

    const START: [u16; 2] = [40, 40];
    const LEG: [u16; 2] = [59, 49];
    const END: [u16; 2] = [90, 90];

    fn roof_run() -> RoofRun {
        RoofRun::current(None, &[START, LEG, END], START, LEG, END, 1, 0).unwrap()
    }

    fn run_command([x, y]: [u16; 2]) -> d2_gs::movement::MoveCommand {
        d2_gs::movement::MoveCommand::Run(d2_gs::d2gs::Position { x, y })
    }

    #[test]
    fn roof_retry_requires_successful_matching_writes() {
        let run = roof_run();
        assert_eq!(run.write(LEG, None, |_| panic!("no command")), None);
        assert_eq!(run.write(LEG, Some(&run_command(LEG)), |_| false), None);
        let mut writes = 0;
        assert_eq!(run.write(LEG, Some(&run_command([41, 40])), |_| { writes += 1; true }), None);
        assert_eq!(writes, 1, "the admitted command is still written once");
        let walk = d2_gs::movement::MoveCommand::Walk(d2_gs::d2gs::Position { x: LEG[0], y: LEG[1] });
        assert_eq!(run.write(LEG, Some(&walk), |_| true), None);
        let first = run.write(LEG, Some(&run_command(LEG)), |_| true).unwrap();
        assert_eq!(first.writes, 1);
        assert_eq!(first.action(4900, || panic!("one slow write")), RoofAction::Run);
        let almost = RoofRun { writes: 11, ..first };
        assert_eq!(almost.action(3600, || panic!("too few writes")), RoofAction::Run);
        assert_eq!(almost.write(LEG, Some(&run_command(LEG)), |_| false), None);
    }

    #[test]
    fn roof_retry_keeps_the_original_stall_deadline() {
        let run = RoofRun { writes: 12, ..roof_run() };
        let short = [48, 43];
        assert_eq!(run.action(3499, || panic!("too early")), RoofAction::Run);
        assert_eq!(run.action(3500, || None), RoofAction::Run);
        assert_eq!(run.action(3600, || Some(START)), RoofAction::Run);
        assert_eq!(run.action(3600, || Some(LEG)), RoofAction::Run);
        assert_eq!(run.action(3600, || Some(short)), RoofAction::Short(short));
        assert_eq!(run.write(short, Some(&run_command(short)), |_| false), None);
        assert_eq!(run.write(short, Some(&run_command(LEG)), |_| true), None);
        let sent = run.write(short, Some(&run_command(short)), |_| true).unwrap();
        let mut p = Progress::start(50, Some(run.remaining), 0);
        p.roof_run = Some(sent);
        let same = p.sample(50, Some(run.remaining), 3900);
        assert_eq!(same.roof_run.unwrap().action(3900, || panic!("must not resend")), RoofAction::AwaitPosition);
        assert!(same.sample(50, Some(run.remaining), LIMIT).stalled(LIMIT, LIMIT));
        assert_eq!((same.best_d, same.best_route, same.budget_d), (50, Some(run.remaining), run.remaining));
        assert!(p.sample(49, Some(run.remaining), 3900).roof_run.is_none());
        assert!(p.sample(50, Some(run.remaining - 1), 3900).roof_run.is_none());
        assert!(p.sample(50, None, 3900).roof_run.is_none());
    }

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/_hook_gate_approach_tests.rs"));

    #[test]
    fn roof_retry_sideways_reassignment_releases_wait_without_progress() {
        use crate::play::movement::MovementLane;
        use d2_gs::d2gs::{Position, WorldEvent};

        let mut lane = MovementLane::new(None, true, false);
        let epoch = lane.placement_epoch;
        let mut run = RoofRun::current(None, &[START, LEG, END], START, LEG, END, epoch, 0).unwrap();
        for _ in 0..12 {
            run = run.write(LEG, Some(&run_command(LEG)), |_| true).unwrap();
        }
        let short = [48, 43];
        assert_eq!(run.action(3600, || Some(short)), RoofAction::Short(short));
        let mut progress = Progress::start(cheb(START, END), Some(run.remaining), 0);
        progress.roof_run = run.write(short, Some(&run_command(short)), |_| true);

        // A local 0x15 can keep the same cell or move sideways without improving either best.
        for (now, y) in [(3900, 40), (4200, 41)] {
            let position = Position { x: 40, y };
            let event = WorldEvent::Position { unit_type: 0, id: 7, position };
            lane.observe(&event, Some(position), Some(7), now);
            let confirmed = lane.confirmed_after(now - 1).unwrap();
            let from = [confirmed.x, confirmed.y];
            assert_eq!(from, [40, y]);
            assert_eq!(lane.placement_epoch, epoch);
            let route = [from, LEG, END];
            let left = route_left(&route, END);
            assert_eq!((cheb(from, END), left), (progress.best_d, progress.best_route));
            progress = progress.sample(cheb(from, END), left, now);
            let current = RoofRun::current(progress.roof_run, &route, from, LEG, END, lane.placement_epoch, now).unwrap();
            let action = current.action(now, || panic!("no second short run"));
            if from == START {
                assert_eq!(action, RoofAction::AwaitPosition);
            } else {
                assert_eq!(action, RoofAction::Run);
                assert_eq!((current.writes, current.since), (0, now));
            }
            progress.roof_run = Some(current);
        }
        assert!(!progress.stalled(LIMIT - 1, LIMIT));
        assert!(progress.stalled(LIMIT, LIMIT));
    }

    #[test]
    fn roof_retry_requires_the_same_stationary_far_leg() {
        assert!(rogue_roof("rogue.roof1") && rogue_roof("rogue.roof2"));
        for name in ["rogue.home", "rogue.depth-behind", "lut.roof1", "rogue.roof1-shot"] {
            assert!(!rogue_roof(name));
        }
        let prior = Some(RoofRun { writes: 12, ..roof_run() });
        let route = [START, LEG, END];
        for path in [&[][..], &[START][..], &[[41, 40], LEG][..], &[START, [60, 49]][..]] {
            assert!(RoofRun::current(prior, path, START, LEG, END, 1, 3600).is_none());
        }
        assert!(RoofRun::current(prior, &[START, [48, 40]], START, [48, 40], END, 1, 3600).is_none());
        for (from, leg, dest, epoch) in [
            ([41, 40], LEG, END, 1), (START, [60, 49], END, 1),
            (START, LEG, [90, 91], 1), (START, LEG, END, 2),
        ] {
            let fresh = RoofRun::current(prior, &[from, leg, dest], from, leg, dest, epoch, 3600).unwrap();
            assert_eq!((fresh.writes, fresh.since), (0, 3600));
        }
        let reroute = RoofRun::current(prior, &[START, LEG, [70, 32], END], START, LEG, END, 1, 3600).unwrap();
        assert_eq!(reroute.writes, 0);
        assert_eq!(RoofRun::current(prior, &route, START, LEG, END, 1, 3600), prior);
    }


    #[test]
    fn roof_retry_rechecks_the_published_cottage_and_route() {
        let feed = crate::casts::CastFeed::default();
        let route = vec![START, LEG, END];
        let current = || roof_snapshot(&feed, "house", (90, 90), &route, Some(2), Some(1));
        assert!(!current());
        feed.set_ready(true);
        feed.set_ready_level(Some(1));
        feed.set_route(END, route.clone());
        assert!(!current(), "no box");
        feed.set_roof_boxes(vec![("house".into(), (90, 91), false)]);
        assert!(!current(), "different centre");
        feed.set_roof_boxes(vec![("house".into(), (90, 90), false)]);
        assert!(current(), "the original level can stay resident");
        feed.set_ready_level(Some(3));
        assert!(!current(), "different world");
        feed.set_ready_level(Some(2));
        feed.set_ready(false);
        assert!(!current(), "world no longer ready");
        feed.set_ready(true);
        feed.set_route(END, vec![START, LEG, [61, 58], END]);
        assert!(!current(), "updated route with the same first leg");
        feed.set_route([91, 90], route.clone());
        assert!(!current(), "different destination");
        feed.set_route(END, route.clone());
        assert!(current());
        feed.ask_route(START, END);
        assert!(!current(), "another answer pending");
    }

    #[test]
    fn a_detour_that_shortens_the_route_is_progress() {
        // A detour can increase straight-line distance while shortening the remaining route.
        let mut p = Progress::start(127, Some(260), 0);
        for (k, (d, r)) in [(130, 249), (138, 236), (141, 230), (147, 220), (152, 211), (152, 200), (152, 188)].into_iter().enumerate() {
            p = p.sample(d, Some(r), 1000 * (k as u64 + 1));
        }
        assert!(!p.stalled(7000, LIMIT), "the route left fell every second: {p:?}");
        // the old rule (straight distance only) gave up
        let mut q = Progress::start(127, None, 0);
        for (k, d) in [130, 138, 141, 147, 152, 152].into_iter().enumerate() {
            q = q.sample(d, None, 1000 * (k as u64 + 1));
        }
        assert!(q.stalled(6000, LIMIT));
    }

    #[test]
    fn a_long_approach_gets_a_distance_budget() {
        // A 632-subtile route still has 69 subtiles to go after 40 s.
        let p = Progress::start(632, None, 0).sample(620, Some(609), 1000).sample(69, Some(69), 40_228);
        assert_eq!(p.start_d, 632, "the first distance stays");
        assert_eq!(approach_budget_ms(40_000, p.start_d), 73_200);
        // the 69 left at the measured 14 subtiles/s take about 5 s more
        assert!(approach_budget_ms(40_000, p.start_d) > 40_228 + 69 * 1000 / 14);
        // A shorter 232-subtile route keeps the flat budget.
        assert_eq!(approach_budget_ms(40_000, 232), 40_000);
        assert_eq!(approach_budget_ms(40_000, 0), 40_000);
    }

    #[test]
    fn a_route_longer_than_the_straight_distance_sizes_the_budget() {
        // 423 straight, the first route answer 1001 (route pending at the start); at the 52.5 s straight budget the
        // walk had 234 left and still moved
        let p = Progress::start(423, None, 0).sample(422, Some(1001), 400).sample(170, Some(234), 52_548);
        assert_eq!((p.start_d, p.budget_d), (423, 1001), "the first route length counts, later ones do not");
        assert_eq!(approach_budget_ms(40_000, p.start_d), 52_300);
        assert_eq!(approach_budget_ms(40_000, p.budget_d), 110_100);
        assert!(approach_budget_ms(40_000, p.budget_d) > 52_548 + 234 * 100);
        // a route answer known at the first sample counts the same; a shorter route keeps the straight distance
        assert_eq!(Progress::start(423, Some(1001), 0).budget_d, 1001);
        assert_eq!(Progress::start(632, None, 0).sample(620, Some(609), 1000).budget_d, 632);
    }

    #[test]
    fn the_flip_watch_catches_the_home_row_once() {
        let detail = |l: [u16; 2]| format!("gate roof home (6124, 4925): run leg -> [{}, {}] toward (6124, 4925) (d 77, closest 77)", l[0], l[1]);
        let run = |x: u16, y: u16| format!("0x03 Run(Position {{ x: {x}, y: {y} }})");
        let leg = [6138, 4985];
        let here = Some((6140, 5002));
        // Alternate two destinations while the confirmed position stays fixed.
        let sends = [(6139, 4986), (6138, 4985), (6138, 5002), (6138, 4985), (6138, 5002), (6138, 4985), (6138, 5002), (6138, 4985), (6138, 5002), (6138, 4985)];
        let mut w = FlipWatch::default();
        let hits: Vec<_> = sends.iter().enumerate().filter_map(|(k, &(x, y))| w.note("rogue.home", &detail(leg), &run(x, y), here).map(|l| (k, l))).collect();
        assert_eq!(hits, vec![(6, leg)], "the 4th return (7th send), once");
        // Ignore identical sends, moving legs and nearby legs.
        let mut w = FlipWatch::default();
        assert!((0..20).all(|_| w.note("rogue.roof1", &detail([5831, 5739]), &run(5848, 5733), Some((5848, 5733))).is_none()));
        let mut w = FlipWatch::default();
        assert!((0..12u16).all(|k| w.note("rogue.home", &detail(leg), &run(6140 - k, 5002 - 2 * k), here).is_none()));
        let mut w = FlipWatch::default();
        assert!((0..12u16).all(|k| w.note("rogue.home", &detail([6138, 4997]), &run(6138, 4997 + 5 * (k % 2)), here).is_none()));
        assert_eq!(leg_of("gate walk-to [5048, 5043]: run leg -> [5048, 5043] toward (5048, 5043)"), Some([5048, 5043]));
    }

    #[test]
    fn a_hero_who_stands_on_the_same_leg_stalls() {
        // Both distances stay constant while the hero stands still and repeats a leg.
        let mut p = Progress::start(225, Some(240), 0);
        for k in 1..=6u64 {
            p = p.sample(225, Some(240), 1000 * k);
            p = p.sample(225, None, 1000 * k + 500);
        }
        assert!(p.stalled(6500, LIMIT));
        assert!(!Progress::start(225, None, 0).sample(224, None, 4000).stalled(8000, LIMIT));
    }

    #[test]
    fn route_left_is_the_leg_polyline_plus_the_remainder() {
        assert_eq!(route_left(&[], [0, 0]), None);
        assert_eq!(route_left(&[[100, 100], [130, 110], [157, 100]], [160, 100]), Some(30 + 27 + 3));
    }

    #[test]
    fn a_target_in_a_wall_moves_to_the_nearest_reached_cell() {
        // a 40x40 plan; a wall block x 20..24, y 10..30 (player pattern blocked); target inside the wall
        let (w, h) = (40u32, 40u32);
        let mut flags = vec![0u16; (w * h) as usize];
        for y in 10..30 {
            for x in 20..25 {
                flags[(y * w + x) as usize] = 0x1c09;
            }
        }
        let grid = d2r_game::walkability::CollisionGrid { width: w, height: h, flags, known: vec![1; (w * h) as usize], sha256: String::new() };
        let planner = WalkPlanner { grid: Arc::new(grid), origin: [1000, 2000] };
        let here = (1005, 2020);
        let (spot, _) = reachable_spot(&planner, here, (1022, 2020), 4).expect("the wall face is within 4");
        assert!(cheb([spot.0, spot.1], [1022, 2020]) <= 4 && spot.0 < 1020, "a free cell west of the wall: {spot:?}");
        assert_eq!(reachable_spot(&planner, here, (1022, 2020), 1), None, "too far from the target");
        assert_eq!(reachable_spot(&planner, here, (1035, 2020), 0).map(|s| s.0), Some((1035, 2020)), "around the wall");
        assert_eq!(reachable_spot(&planner, here, (2000, 2020), 4), None, "off the grid");
    }

    #[test]
    fn a_spot_beside_a_building_is_found_cell_by_cell() {
        // a 60x60 plan at act (1000, 2000); a closed 9x9 house x 20..=28, y 20..=28 with a door gap on its south face
        // (x 24, y 28 open); the asked spot is the house centre + (7, 7) = (1031, 2031) in the open
        let (w, h) = (60u32, 60u32);
        let mut flags = vec![0u16; (w * h) as usize];
        for y in 20..=28u32 {
            for x in 20..=28u32 {
                let wall = x == 20 || x == 28 || y == 20 || y == 28;
                if wall && !(y == 28 && (23..=25).contains(&x)) {
                    flags[(y * w + x) as usize] = 0x1c09;
                }
            }
        }
        let grid = d2r_game::walkability::CollisionGrid { width: w, height: h, flags, known: vec![1; (w * h) as usize], sha256: String::new() };
        let planner = WalkPlanner { grid: Arc::new(grid), origin: [1000, 2000] };
        // from inside the house and from outside, a spot within 4 of the asked one, reached exactly by the route
        for here in [(1024, 2024), (1024, 2030), (1010, 2010), (1040, 2040)] {
            let (spot, _) = reachable_spot_near(&planner, here, (1031, 2031), 4).unwrap_or_else(|| panic!("a spot from {here:?}"));
            assert!(cheb([spot.0, spot.1], [1031, 2031]) <= 4, "{here:?} -> {spot:?}");
            let r = client_route(planner.grid.as_ref(), [i32::from(here.0) - 1000, i32::from(here.1) - 2000], [i32::from(spot.0) - 1000, i32::from(spot.1) - 2000]);
            assert!(r.reached, "{here:?} -> {spot:?}");
        }
        // a spot in the house wall with no free cell within 1: none, the tolerance is not widened
        assert_eq!(reachable_spot_near(&planner, (1010, 2010), (1020, 2024), 1), None, "the west wall");
        assert_eq!(reachable_spot_near(&planner, (1010, 2010), (2000, 2000), 4), None, "off the grid");
    }

    // ---- CPU replay of release gate logs (D2R_GATE_REPLAY_LOGS: client logs separated by `;`) ----

    /// The integers in `s`.
    fn ints(s: &str) -> Vec<i64> {
        let mut v = Vec::new();
        let mut cur = String::new();
        for ch in s.chars().chain(std::iter::once(' ')) {
            if ch.is_ascii_digit() {
                cur.push(ch);
            } else if !cur.is_empty() {
                v.push(cur.parse().unwrap_or(0));
                cur.clear();
            }
        }
        v
    }

    fn after<'a>(s: &'a str, key: &str) -> Option<&'a str> {
        s.find(key).map(|i| &s[i + key.len()..])
    }

    #[derive(Debug)]
    struct Sample {
        t: u64,
        here: [u16; 2],
        dest: [u16; 2],
        d: u32,
        route: Option<u32>,
    }

    #[derive(Debug, Default)]
    struct StepRun {
        name: String,
        samples: Vec<Sample>,
        outcome: String,
    }

    /// The approach runs of one gate log, each with its samples (time interpolated between the 3 s frame dumps), the
    /// route left from the window's route lines planned from the sample's cell (or the logged `route left`), and the
    /// logged outcome line.
    fn replay_runs(log: &str) -> Vec<StepRun> {
        let lines: Vec<&str> = log.lines().collect();
        // frame dump times: `cast script: frame ...\t012005.png` (ms of the script clock)
        let marks: Vec<(usize, u64)> = lines.iter().enumerate().filter_map(|(i, l)| {
            let f = after(l, "cast script: frame ")?;
            let name = f.rsplit(['\\', '/']).next()?;
            let digits = name.strip_prefix('t')?.strip_suffix(".png")?;
            Some((i, digits.parse().ok()?))
        }).collect();
        let time_of = |i: usize| -> u64 {
            let k = marks.partition_point(|m| m.0 <= i);
            match (k.checked_sub(1).map(|j| marks[j]), marks.get(k)) {
                (Some(a), Some(b)) if b.1 >= a.1 => a.1 + (b.1 - a.1) * (i - a.0) as u64 / (b.0 - a.0).max(1) as u64,
                (Some(a), _) => a.1,
                (None, Some(b)) => b.1,
                (None, None) => i as u64 * 100,
            }
        };
        let mut routes: std::collections::HashMap<([u16; 2], [u16; 2]), u32> = std::collections::HashMap::new();
        let mut runs: Vec<StepRun> = Vec::new();
        for (i, l) in lines.iter().enumerate() {
            if let Some(r) = after(l, "world client route from ") {
                let n = ints(r);
                if n.len() < 4 {
                    continue;
                }
                let from = [n[0] as u16, n[1] as u16];
                let to = [n[2] as u16, n[3] as u16];
                let end = after(r, "end Some(").map(ints).filter(|e| e.len() >= 2).map(|e| [e[0] as u16, e[1] as u16]);
                let cells = after(r, " reached ").and_then(|x| ints(x).first().copied());
                let Some(end) = end else { continue };
                let rest = cheb(end, to);
                let left = if r.contains(": direct") { cheb(from, end) } else { cells.map_or(0, |c| (c as u32).saturating_sub(1)) };
                routes.insert((from, to), left + rest);
                continue;
            }
            let Some(body) = after(l, "move script: ") else { continue };
            let Some((name, detail)) = body.split_once(": ") else { continue };
            if !detail.starts_with("gate ") {
                continue;
            }
            // The stationary retry emits waits until a position or the original
            // deadline. These lines neither terminate the approach nor send a leg.
            if rogue_roof(name) && detail.contains(": waiting for confirmed movement from ")
                && detail.contains(" after roof retry (")
            {
                continue;
            }
            let here = after(detail, "(confirmed position Some((").map(ints).filter(|v| v.len() >= 2).map(|v| [v[0] as u16, v[1] as u16]);
            let approach = detail.contains("run leg -> ") || detail.contains("route pending from ");
            if approach {
                let Some(here) = here else { continue };
                // `toward (X, Y) (d D, closest B[, route left R])` of the approach text
                let Some(tw) = detail.rfind(" toward (").map(|k| &detail[k + 9..]) else { continue };
                let n = ints(tw);
                if n.len() < 4 {
                    continue;
                }
                let dest = [n[0] as u16, n[1] as u16];
                let d = n[2] as u32;
                let logged = after(tw, "route left ").and_then(|x| ints(x).first().map(|v| *v as u32));
                let route = logged.or_else(|| routes.get(&(here, dest)).copied());
                if runs.last().is_none_or(|r| r.name != name || !r.outcome.is_empty()) {
                    runs.push(StepRun { name: name.to_string(), ..Default::default() });
                }
                runs.last_mut().unwrap().samples.push(Sample { t: time_of(i), here, dest, d, route });
            } else if let Some(r) = runs.last_mut().filter(|r| r.name == name && r.outcome.is_empty()) {
                r.outcome = detail.chars().take(160).collect();
            }
        }
        runs
    }

    #[test]
    fn replay_keeps_roof_retry_waits_with_the_terminal_outcome() {
        let run = "move script: rogue.roof1: gate roof: toward box 4: run leg -> [59, 49] toward (90, 90) (d 50, closest 50, route left 60); stationary roof retry via [48, 43] -> 0x03 Run(Position { x: 48, y: 43 }) (confirmed position Some((40, 40)))";
        let wait = "move script: rogue.roof1: gate roof: toward box 4: waiting for confirmed movement from (40, 40) toward (90, 90) after roof retry (d 50, closest 50) -> none (confirmed position Some((40, 40)))";
        let stop = "move script: rogue.roof1: gate roof: box 4 at (90, 90) NOT reached (stopped at (40, 40), d 50, level Some(2))";
        let resume = run.replace("40, 40", "40, 41").replace("; stationary roof retry via [48, 43]", "");
        let entered = "move script: rogue.roof1: gate roof: inside box 4 at (90, 90)";
        let runs = replay_runs(&[run, wait, wait, stop, run, wait, &resume, entered].join("\n"));
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].samples.len(), 1);
        assert!(runs[0].outcome.contains("NOT reached (stopped"));
        assert_eq!(runs[1].samples.len(), 2);
        assert_eq!(runs[1].samples[1].here, [40, 41]);
        assert!(runs[1].outcome.contains("inside box"));
        let partial = replay_runs(&[run, wait].join("\n"));
        assert!(partial[0].outcome.is_empty());
    }

    #[test]
    fn roof_second_cottage_enforces_reach_from_both_camp_origin_and_hero() {
        let camp = (4304, 5430);
        let first_box = (4743, 5543); // d 439 from camp
        let after_first = (4752, 5550);
        let level4_box = (5143, 5143); // d 407 from hero, d 839 from camp (> 700)
        let second_in_camp_reach = (4620, 5260); // d 290 from hero, d 316 from camp (<= 700)
        let camp_only_box = (3800, 5430); // d 504 from camp, d 952 from hero (> 700)
        let reach = 700;

        // First roof step (origin None): camp radius applies from hero at camp.
        let boxes_only_far = vec![
            ("cottage-1".to_string(), first_box, false),
            ("cottage-far".to_string(), level4_box, false),
        ];
        assert_eq!(
            select_roof_box(&boxes_only_far, &[], camp, None, reach, |_, _| true),
            Some(("cottage-1", first_box)),
        );

        // Second roof step after entering cottage-1: cottage-far is within 700 of hero (407)
        // but 839 from camp, so it must not chain out into level 4.
        let done = vec!["cottage-1".to_string()];
        assert!(!roof_box_in_reach(after_first, Some(camp), level4_box, reach));
        assert_eq!(
            select_roof_box(&boxes_only_far, &done, after_first, Some(camp), reach, |_, _| true),
            None,
        );

        // A box within 700 of camp but farther than 700 from the current hero is also excluded.
        assert!(!roof_box_in_reach(after_first, Some(camp), camp_only_box, reach));

        // A valid second cottage within 700 of both hero and camp remains selectable.
        let boxes_with_second = vec![
            ("cottage-1".to_string(), first_box, false),
            ("cottage-far".to_string(), level4_box, false),
            ("cottage-camp-only".to_string(), camp_only_box, false),
            ("cottage-2".to_string(), second_in_camp_reach, false),
        ];
        assert_eq!(
            select_roof_box(&boxes_with_second, &done, after_first, Some(camp), reach, |_, _| true),
            Some(("cottage-2", second_in_camp_reach)),
        );

        // An unreachable in-range candidate is skipped cleanly without falling back to out-of-range boxes.
        assert_eq!(
            select_roof_box(&boxes_with_second, &done, after_first, Some(camp), reach, |id, _| id != "cottage-2"),
            None,
        );
    }

    /// When (ms) a rule first stalls on the samples: `with_route` false is the old straight-distance rule.
    fn first_stall(samples: &[Sample], with_route: bool) -> Option<u64> {
        let mut p: Option<Progress> = None;
        for s in samples {
            let r = if with_route { s.route } else { None };
            let q = match p {
                Some(p) => p.sample(s.d, r, s.t),
                None => Progress::start(s.d, r, s.t),
            };
            if q.stalled(s.t, LIMIT) {
                return Some(s.t);
            }
            p = Some(q);
        }
        None
    }

    /// The new rule past the log's end: a logged run ends where the old rule stopped it, so a stall the new rule
    /// reaches later is not in the log. When the hero stood (within 2 sub-tiles) from the new rule's last progress to
    /// the end, the samples would have stayed the same: the new rule stops the step at its last progress + the limit.
    fn projected_stall(samples: &[Sample]) -> Option<u64> {
        if let Some(t) = first_stall(samples, true) {
            return Some(t);
        }
        let mut p: Option<Progress> = None;
        for s in samples {
            p = Some(match p {
                Some(p) => p.sample(s.d, s.route, s.t),
                None => Progress::start(s.d, s.route, s.t),
            });
        }
        let p = p?;
        let from = samples.iter().find(|s| s.t >= p.since)?.here;
        samples.iter().filter(|s| s.t >= p.since).all(|s| cheb(s.here, from) <= 2).then_some(p.since + LIMIT)
    }

    #[test]
    #[ignore = "reads release gate client logs outside git (D2R_GATE_REPLAY_LOGS)"]
    fn release_gate_logs_replay_through_the_progress_rule() {
        let list = std::env::var_os("D2R_GATE_REPLAY_LOGS").expect("D2R_GATE_REPLAY_LOGS");
        let mut checks = Vec::new();
        for path in list.to_string_lossy().split(';').filter(|p| !p.trim().is_empty()) {
            let bytes = std::fs::read(path.trim()).unwrap_or_else(|e| panic!("{path}: {e}"));
            let log = String::from_utf8_lossy(&bytes);
            println!("== {path}");
            for run in replay_runs(&log) {
                let stopped = run.outcome.contains("NOT reached (stopped") || run.outcome.contains("no progress");
                let old = first_stall(&run.samples, false);
                let new = projected_stall(&run.samples);
                let with_route = run.samples.iter().filter(|s| s.route.is_some()).count();
                let first = run.samples.first().map(|s| (s.here, s.dest, s.d));
                let last = run.samples.last().map(|s| (s.t, s.here, s.d, s.route));
                if stopped || new.is_some() || old.is_some() {
                    println!(
                        "  {}: {} samples ({} with route left), first {:?}, last {:?}; old rule stalls at {:?}, new rule (standing hero projected past the log) at {:?}; logged: {}",
                        run.name, run.samples.len(), with_route, first, last, old, new, run.outcome
                    );
                }
                checks.push((path.to_string(), run.name.clone(), stopped, old, new, run.outcome.clone(), run.samples.first().map(|s| s.dest)));
            }
        }
        // The new rule must still detect a stationary hero repeating the same leg.
        for c in checks.iter().filter(|c| c.1 == "rogue.roof1" && c.6 == Some([5623, 5743]) && c.2) {
            assert!(c.4.is_some(), "z49b roof1 stall not caught by the new rule: {c:?}");
            println!("caught: {} {} new rule stalls at {:?}", c.0, c.1, c.4);
        }
        // The remaining route shrinks throughout the detour.
        for c in checks.iter().filter(|c| c.1 == "rogue.roof2" && c.6 == Some([5180, 5743])) {
            assert!(c.4.is_none(), "dc8906bda roof2 detour cut by the new rule: {c:?}");
            println!("kept: {} {} (old rule stalled at {:?})", c.0, c.1, c.3);
        }
        let stopped = checks.iter().filter(|c| c.2).count();
        let kept = checks.iter().filter(|c| c.2 && c.4.is_none()).count();
        println!("approach runs {}, logged stops {stopped}, of which the new rule would not stop {kept}", checks.len());
    }
}
