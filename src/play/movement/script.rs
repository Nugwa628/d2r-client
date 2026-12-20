//! The headless live check of the movement lane (`d2r-client attach...` with
//! `D2R_MOVE_SCRIPT=bloodmoor[:IDLE_SECONDS]`). Everything goes through [`super::MovementLane`] and the same
//! `ClientWorld`, as the window's session does; nothing is drawn.
//!
//! 1. After the world load and the first server position, explore out of the town (level 1) until the confirmed
//!    position is inside a room the server announced with level 2 (0x07, Blood Moor). The explorer runs toward the
//!    nearest announced level-2 room, else along the four map axes in turn; a run that makes no progress on its
//!    heading tries side steps, then the next axis (HOST POLICY: a test driver, not a client pathfinder).
//! 2. Back along the confirmed positions it passed (breadcrumbs), to the start.
//! 3. Idle `IDLE_SECONDS` (default 60, beyond the server's 45 s silence limit) with only the lane's pings.
//! 4. One 0x4B for the local player; the server's 0x15 for it must equal the confirmed position.
//! 5. Leave. The process exits 0 only when every stage passed.
//!
//! Every line starts with `move:`; the harness keeps the log.

use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};

use d2_gs::d2gs::{Command, Position, Session, WorldEvent};
use d2_gs::movement::MoveCommand;

use super::{local_position, MovementLane};
use crate::world::ClientWorld;

/// The four map axes (subtiles), east first (the recorded camp route ran east).
const AXES: [[f32; 2]; 4] = [[1., 0.], [0., 1.], [-1., 0.], [0., -1.]];
/// A request every this often while travelling (HOST POLICY).
const STEP_MS: u64 = 500;
/// How far ahead a step aims (subtiles).
const STEP: f32 = 30.;
/// Forward progress (subtiles along the heading) that counts as moving, and the time it is measured over.
const PROGRESS: f32 = 3.;
const PROGRESS_MS: u64 = 1_800;
/// Allow for walk verifies spaced three to four seconds apart before declaring the return trip stalled.
const BACK_PROGRESS_MS: u64 = 4_500;
/// Side steps on one heading before the next axis.
const SIDE_TRIES: u32 = 6;
/// Give up the outbound trip after this long.
const OUTBOUND_LIMIT_MS: u64 = 300_000;
/// A breadcrumb every this many subtiles.
const CRUMB: f32 = 8.;
/// Close enough to the start.
const NEAR: f32 = 5.;
/// At a crumb (a wider radius can pop a crumb from the wrong side of a thin wall).
const ARRIVE: f32 = 2.;
/// The room size of an outdoor level (tiles; a tile is 5 subtiles).
const ROOM_TILES: u16 = 8;

fn dist(a: Position, b: [f32; 2]) -> f32 {
    (f32::from(a.x) - b[0]).hypot(f32::from(a.y) - b[1])
}

fn pos(p: [f32; 2]) -> Position {
    Position { x: p[0].clamp(0., 65_535.).round() as u16, y: p[1].clamp(0., 65_535.).round() as u16 }
}

fn f(p: Position) -> [f32; 2] {
    [f32::from(p.x), f32::from(p.y)]
}

/// The rooms the server announced (0x07 / 0x08): room origin tile -> level.
#[derive(Debug, Default)]
pub struct Rooms(pub BTreeMap<(u16, u16), u8>);

impl Rooms {
    pub fn on_event(&mut self, event: &WorldEvent) {
        match event {
            WorldEvent::Room(r) if r.added => {
                self.0.insert((r.tile_x, r.tile_y), r.level);
            }
            WorldEvent::Room(r) => {
                self.0.remove(&(r.tile_x, r.tile_y));
            }
            WorldEvent::ActLoaded { .. } => self.0.clear(),
            _ => {}
        }
    }

    /// The level of the announced room containing `p` (8 x 8 tile rooms, HYPOTHESIS for outdoor levels).
    pub fn level_at(&self, p: Position) -> Option<u8> {
        let (tx, ty) = (p.x / 5, p.y / 5);
        self.0.iter().find(|((x, y), _)| (*x..x + ROOM_TILES).contains(&tx) && (*y..y + ROOM_TILES).contains(&ty)).map(|(_, l)| *l)
    }

    /// The centre (subtiles) of the nearest announced room of `level`.
    pub fn nearest(&self, level: u8, from: Position) -> Option<[f32; 2]> {
        let half = f32::from(ROOM_TILES) * 5. / 2.;
        self.0
            .iter()
            .filter(|(_, l)| **l == level)
            .map(|((x, y), _)| [f32::from(*x) * 5. + half, f32::from(*y) * 5. + half])
            .min_by(|a, b| dist(from, *a).total_cmp(&dist(from, *b)))
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Phase {
    Out,
    Back,
    Idle { until: u64 },
    Sync { asked: u64 },
    Done { passed: bool },
}

/// The explorer's decisions (pure: positions, rooms and time in, requests out).
#[derive(Debug)]
pub struct Explorer {
    pub phase: Phase,
    start: Option<Position>,
    started_ms: u64,
    crumbs: Vec<Position>,
    axis: usize,
    side: u32,
    /// Where forward progress along the heading was last measured.
    forward_mark: Option<Position>,
    /// Where and when the player last moved at all (a stall is no movement for `PROGRESS_MS`).
    move_mark: Option<(Position, u64)>,
    /// The stall point and the heading there; side steps are offsets from it.
    stuck: Option<(Position, [f32; 2])>,
    next_step: u64,
    idle_ms: u64,
    pub reached: Option<Position>,
    pub returned: bool,
    pub notes: Vec<String>,
    /// The last goal noted (diagnosis of runs that never reach level 2).
    noted_goal: Option<[i32; 2]>,
    /// Side-step rounds given up on the goal heading.
    pub goal_giveups: u32,
}

impl Explorer {
    pub fn new(idle_ms: u64) -> Self {
        Self {
            phase: Phase::Out,
            start: None,
            started_ms: 0,
            crumbs: Vec::new(),
            axis: 0,
            side: 0,
            forward_mark: None,
            move_mark: None,
            stuck: None,
            next_step: 0,
            idle_ms,
            reached: None,
            returned: false,
            notes: Vec::new(),
            noted_goal: None,
            goal_giveups: 0,
        }
    }

    fn note(&mut self, s: String) {
        self.notes.push(s);
    }

    /// A confirmed position (each server confirmation).
    pub fn on_position(&mut self, p: Position) {
        if self.start.is_none() {
            self.start = Some(p);
            self.crumbs.push(p);
        }
        if self.phase == Phase::Out && self.crumbs.last().is_none_or(|c| dist(*c, f(p)) >= CRUMB) {
            // a loop back to an older crumb drops the loop, so the way back is the trail without detours
            if let Some(i) = self.crumbs.iter().position(|c| dist(*c, f(p)) < CRUMB) {
                self.crumbs.truncate(i + 1);
            } else {
                self.crumbs.push(p);
            }
        }
    }

    fn heading_target(&mut self, p: Position, goal: Option<[f32; 2]>, now: u64) -> [f32; 2] {
        let heading = match goal {
            Some(g) => {
                let (dx, dy) = (g[0] - f32::from(p.x), g[1] - f32::from(p.y));
                let l = dx.hypot(dy).max(1e-3);
                [dx / l, dy / l]
            }
            None => AXES[self.axis % AXES.len()],
        };
        let fp = f(p);
        let along = |m: Position, h: [f32; 2]| (fp[0] - f32::from(m.x)) * h[0] + (fp[1] - f32::from(m.y)) * h[1];
        let base = self.stuck.map_or(heading, |(_, h)| h);
        // forward progress along the heading ends the side steps
        match self.forward_mark {
            Some(m) if along(m, base) >= PROGRESS => {
                self.forward_mark = Some(p);
                self.side = 0;
                self.stuck = None;
            }
            Some(_) => {}
            None => self.forward_mark = Some(p),
        }
        // a stall (no movement at all) takes the next side step
        match self.move_mark {
            Some((m, _)) if dist(m, fp) >= PROGRESS => self.move_mark = Some((p, now)),
            Some((_, t)) if now.saturating_sub(t) >= PROGRESS_MS => {
                self.move_mark = Some((p, now));
                self.forward_mark = Some(p);
                self.stuck.get_or_insert((p, heading));
                self.side += 1;
                if self.side > SIDE_TRIES {
                    self.side = 0;
                    self.stuck = None;
                    if goal.is_none() {
                        self.axis += 1;
                        let a = self.axis;
                        self.note(format!("no way on at ({}, {}), next axis {a}", p.x, p.y));
                    } else {
                        self.goal_giveups += 1;
                        let n = self.goal_giveups;
                        self.note(format!("no way on toward the goal at ({}, {}), side steps restart ({n})", p.x, p.y));
                    }
                }
            }
            Some(_) => {}
            None => self.move_mark = Some((p, now)),
        }
        let (origin, heading) = match self.stuck {
            Some((at, h)) if self.side > 0 => (f(at), h),
            _ => (fp, if goal.is_none() { AXES[self.axis % AXES.len()] } else { heading }),
        };
        // side steps from the stall point alternate and widen: +1, -1, +2, -2, ...
        let k = self.side.div_ceil(2) as f32 * if self.side % 2 == 1 { 1. } else { -1. };
        let perp = [-heading[1], heading[0]];
        let ahead = if self.side == 0 { STEP } else { STEP / 3. };
        [origin[0] + heading[0] * ahead + perp[0] * STEP * k, origin[1] + heading[1] * ahead + perp[1] * STEP * k]
    }

    /// This pass's request, if one is due. `local`: the reassign of the local player arrived (Sync).
    pub fn step(&mut self, position: Option<Position>, rooms: &Rooms, now: u64, local_reassign: Option<Position>) -> Option<MoveCommand> {
        let p = position?;
        if self.start.is_none() {
            self.on_position(p);
            self.started_ms = now;
        }
        match self.phase {
            Phase::Out => {
                if rooms.level_at(p) == Some(2) {
                    self.reached = Some(p);
                    self.note(format!("reached a level 2 room at ({}, {})", p.x, p.y));
                    self.crumbs.push(p);
                    self.phase = Phase::Back;
                    self.move_mark = None;
                    return None;
                }
                if now.saturating_sub(self.started_ms) > OUTBOUND_LIMIT_MS {
                    self.note("outbound limit reached without a level 2 room".into());
                    self.phase = Phase::Back;
                    self.move_mark = None;
                    return None;
                }
                if now < self.next_step {
                    return None;
                }
                self.next_step = now + STEP_MS;
                let goal = rooms.nearest(2, p);
                let g = goal.map(|g| [g[0] as i32, g[1] as i32]);
                if g != self.noted_goal {
                    self.noted_goal = g;
                    self.note(format!("goal {g:?} from ({}, {})", p.x, p.y));
                }
                let t = self.heading_target(p, goal, now);
                Some(MoveCommand::Run(pos(t)))
            }
            Phase::Back => {
                let fp = f(p);
                let stalled = match self.move_mark {
                    Some((m, _)) if dist(m, fp) >= PROGRESS => {
                        self.move_mark = Some((p, now));
                        false
                    }
                    Some((_, t)) => now.saturating_sub(t) >= BACK_PROGRESS_MS,
                    None => {
                        self.move_mark = Some((p, now));
                        false
                    }
                };
                while let Some(c) = self.crumbs.last().copied() {
                    if dist(p, f(c)) > ARRIVE {
                        break;
                    }
                    self.crumbs.pop();
                }
                if stalled {
                    // blocked short of the crumb: skip it
                    self.move_mark = Some((p, now));
                    if let Some(c) = self.crumbs.pop() {
                        self.note(format!("blocked at ({}, {}) short of ({}, {}), skipped", p.x, p.y, c.x, c.y));
                    }
                }
                let Some(c) = self.crumbs.last().copied() else {
                    self.returned = self.start.is_some_and(|s| dist(p, f(s)) <= NEAR * 2.);
                    self.note(format!("back at ({}, {}), start {:?}", p.x, p.y, self.start));
                    self.phase = Phase::Idle { until: now + self.idle_ms };
                    return None;
                };
                if now < self.next_step {
                    return None;
                }
                self.next_step = now + STEP_MS;
                // The way back walks (Run Lock off), so one session drives both the run and the walk mode.
                Some(MoveCommand::Walk(c))
            }
            Phase::Idle { until } => {
                if now >= until {
                    self.phase = Phase::Sync { asked: now };
                }
                None
            }
            Phase::Sync { asked } => {
                if let Some(r) = local_reassign {
                    let ok = r == p;
                    self.note(format!("0x15 after 0x4B: ({}, {}), confirmed ({}, {}), equal {ok}", r.x, r.y, p.x, p.y));
                    self.phase = Phase::Done { passed: ok && self.reached.is_some() && self.returned };
                } else if now.saturating_sub(asked) > 5_000 {
                    self.note("no 0x15 for the local player within 5 s of the 0x4B".into());
                    self.phase = Phase::Done { passed: false };
                }
                None
            }
            Phase::Done { .. } => None,
        }
    }
}

/// `D2R_MOVE_SCRIPT=bloodmoor[:IDLE_SECONDS]`.
pub fn idle_seconds(plan: &str) -> Option<u64> {
    let mut parts = plan.split(':');
    (parts.next()? == "bloodmoor").then_some(())?;
    match parts.next() {
        None => Some(60),
        Some(s) => s.parse().ok(),
    }
}

/// The live run (module note).
pub fn run(mut session: Session, mut world: ClientWorld, plan: &str) -> Result<(), Box<dyn std::error::Error>> {
    let idle = idle_seconds(plan).ok_or("D2R_MOVE_SCRIPT: use bloodmoor[:IDLE_SECONDS]")?;
    session.set_read_timeout(Duration::from_millis(50))?;
    let hardcore = d2_gs::party_roster::hardcore_game(&session.flags);
    let mut lane = MovementLane::from_env(hardcore);
    let mut explorer = Explorer::new(idle * 1000);
    let mut rooms = Rooms::default();
    let started = Instant::now();
    let now = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut loaded = false;
    let mut local_reassigns = 0u32;
    let mut sync_reply = None;
    let mut asked_sync = false;
    let mut last_rtt_log = 0u64;
    let mut idle_started = None;
    let mut last_motion = None;
    let mut pacing = super::pacing::MonsterPacing::default();
    println!("move: script {plan}, prediction velocities {}", if lane_has_velocities(&lane) { "installed" } else { "absent" });
    loop {
        match session.next_world_event() {
            Ok(Some(event)) => {
                world.apply(&event);
                pacing.observe(&event, now());
                if let Some(p) = local_position(&event, world.player_id) {
                    world.position = Some(p);
                }
                rooms.on_event(&event);
                let t = now();
                lane.observe(&event, world.position, world.player_id, t);
                match &event {
                    WorldEvent::LoadComplete => {
                        loaded = true;
                        println!("move: world loaded at {t} ms, position {:?}", world.position);
                    }
                    WorldEvent::WalkVerified { position: p, .. } => {
                        explorer.on_position(*p);
                        println!("move: {t} verify ({}, {}) level {:?}", p.x, p.y, rooms.level_at(*p));
                    }
                    WorldEvent::Position { unit_type: 0, id, position } if Some(*id) == world.player_id => {
                        explorer.on_position(*position);
                        local_reassigns += 1;
                        println!("move: {t} reassign 0x15 ({}, {})", position.x, position.y);
                        if asked_sync {
                            sync_reply = Some(*position);
                        }
                    }
                    WorldEvent::Motion(m) => println!("move: {t} motion {m:?}"),
                    _ => {}
                }
                if lane.ended {
                    println!("move: the server ended the game (0xB0)");
                    return Err("0xB0 before the script finished".into());
                }
            }
            Ok(None) => return Err("the server closed the game connection".into()),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {}
            Err(e) => return Err(e.into()),
        }
        let t = now();
        lane.set_context(world.hud.class, world.in_town() == Some(true));
        let totals = world.resistance.stat_totals(&world.hud.attributes, &world.items, world.hud.class);
        lane.set_body(world.hud.stamina == Some(0), super::locomotion::SpeedStats::of(&totals, &world.hud.attributes));
        for command in lane.tick(world.player_id, t) {
            session.send_move(&command)?;
            if !matches!(command, MoveCommand::Ping { .. }) {
                println!("move: {t} lane {command:?}");
            }
        }
        if let Some(rtt) = lane.heartbeat.last_round_trip_ms.filter(|_| t >= last_rtt_log + 10_000) {
            last_rtt_log = t;
            println!("move: {t} keepalive pings {} pongs {} last round trip {rtt} ms", lane.heartbeat.pings, lane.heartbeat.pongs);
        }
        if !loaded || world.player_id.is_none() {
            continue;
        }
        let phase = explorer.phase;
        if let Phase::Idle { .. } = phase {
            idle_started.get_or_insert((t, lane.heartbeat.pongs));
        }
        if let Phase::Sync { .. } = phase {
            if !asked_sync {
                asked_sync = true;
                let (since, pongs) = idle_started.unwrap_or((t, 0));
                println!(
                    "move: {t} idle {} s done, pongs during idle {}, session alive",
                    (t - since) / 1000,
                    lane.heartbeat.pongs - pongs
                );
                let id = world.player_id.expect("checked");
                session.send_move(&MoveCommand::RequestReassign { unit_type: 0, unit_id: id })?;
                println!("move: {t} sent 0x4B for the local player {id}");
            }
        }
        let request = explorer.step(world.position, &rooms, t, sync_reply.take());
        for note in explorer.notes.drain(..) {
            println!("move: {t} {note}");
        }
        if explorer.phase != phase {
            println!("move: {t} phase {:?}", explorer.phase);
        }
        if let Some(command) = request {
            let (target, run) = match command {
                MoveCommand::Run(p) => (p, true),
                MoveCommand::Walk(p) => (p, false),
                _ => continue,
            };
            match lane.request_move(target, run, world.player_id, world.position, t) {
                Ok(command) => {
                    session.send_move(&command)?;
                    println!("move: {t} request {command:?} from {:?}", world.position);
                    // The drawn locomotion of this request (mode, velocity percent, ground speed, clip rate), on a change.
                    let m = lane.motion(true, run).map(|m| (m.locomotion, m.velocity_percent, m.path_velocity, m.subtiles_per_second, m.rate));
                    if m.map(|m| (m.0, m.1)) != last_motion {
                        last_motion = m.map(|m| (m.0, m.1));
                        println!("move: {t} locomotion {m:?} (mode, velocity percent, path velocity, subtiles/s, clip rate)");
                    }
                }
                Err(why) => println!("move: {t} request refused {why:?}"),
            }
        }
        if let Phase::Done { passed } = explorer.phase {
            session.send(Command::Leave)?;
            crate::realm_proof::finish_quic_leave(&mut session);
            pacing.summary();
            println!(
                "move: leave sent; reached {:?}, returned {}, local reassigns {local_reassigns}, resyncs {}, classic 0x5F syncs {} (fallbacks {}, verifies kept {}), pings {}, pongs {}, ping average {} ms, checksum module requested {}, passed {passed}",
                explorer.reached, explorer.returned, lane.resyncs, lane.syncs_sent, lane.sync_fallbacks, lane.verifies_tolerated, lane.heartbeat.pings, lane.heartbeat.pongs, lane.heartbeat.average_ms, lane.heartbeat.module_requested
            );
            return if passed { Ok(()) } else { Err("the movement script did not pass".into()) };
        }
    }
}

fn lane_has_velocities(lane: &MovementLane) -> bool {
    lane.velocities.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::area_state::RoomMessage;

    /// AUTHORED camp: level 1 west of x 4520 behind a wall at x 4500 with a gate at y 5620..5660; level 2 rooms east.
    /// The simulated server runs the player toward the request at 14 subtiles per second, slides along the wall, takes
    /// the gate for a target within 18 subtiles and confirms every 400 ms; rooms within 80 subtiles are announced.
    struct Sim {
        p: [f32; 2],
        target: [f32; 2],
        rooms: Rooms,
    }

    impl Sim {
        fn blocked(a: [f32; 2], b: [f32; 2]) -> bool {
            // the wall lies on a subtile boundary, so a rounded position is always on its own side
            let crosses = (a[0] < 4499.5) != (b[0] < 4499.5);
            crosses && !(5620. ..=5660.).contains(&b[1])
        }

        /// Within 18 subtiles the simulation uses A* to detour through the gate.
        fn aim(&self) -> [f32; 2] {
            let (p, t) = (self.p, self.target);
            if !Self::blocked(p, t) || (t[0] - p[0]).hypot(t[1] - p[1]) > 18. {
                return t;
            }
            let gy = p[1].clamp(5622., 5658.);
            let (own, other) = if p[0] < 4499.5 { (4499., 4500.) } else { (4500., 4499.) };
            if (p[0] - own).hypot(p[1] - gy) > 0.5 { [own, gy] } else { [other, gy] }
        }

        fn advance(&mut self, ms: f32) {
            let aim = self.aim();
            let (dx, dy) = (aim[0] - self.p[0], aim[1] - self.p[1]);
            let d = dx.hypot(dy);
            if d < 1e-3 {
                return;
            }
            let s = (14. * ms / 1000.).min(d);
            let next = [self.p[0] + dx / d * s, self.p[1] + dy / d * s];
            if !Self::blocked(self.p, next) {
                self.p = next;
            } else {
                // the wall stops the x part; the player slides along it
                self.p[1] = next[1];
            }
        }

        fn announce(&mut self) {
            let (tx, ty) = ((self.p[0] / 5.) as i32, (self.p[1] / 5.) as i32);
            for rx in (tx / 8 - 2)..=(tx / 8 + 2) {
                for ry in (ty / 8 - 2)..=(ty / 8 + 2) {
                    let (x, y) = ((rx * 8) as u16, (ry * 8) as u16);
                    let level = if x >= 904 { 2 } else { 1 };
                    self.rooms.on_event(&WorldEvent::Room(RoomMessage { added: true, tile_x: x, tile_y: y, level }));
                }
            }
        }
    }

    #[test]
    fn idle_seconds_of_the_plan() {
        assert_eq!(idle_seconds("bloodmoor"), Some(60));
        assert_eq!(idle_seconds("bloodmoor:50"), Some(50));
        assert_eq!(idle_seconds("camp"), None);
        assert_eq!(idle_seconds("bloodmoor:x"), None);
    }

    #[test]
    fn rooms_give_the_level_under_a_position() {
        let mut r = Rooms::default();
        r.on_event(&WorldEvent::Room(RoomMessage { added: true, tile_x: 912, tile_y: 1128, level: 2 }));
        assert_eq!(r.level_at(Position { x: 4577, y: 5657 }), Some(2), "the recorded Blood Moor arrival");
        assert_eq!(r.level_at(Position { x: 4559, y: 5657 }), None);
        assert_eq!(r.nearest(2, Position { x: 4500, y: 5600 }), Some([4580., 5660.]));
        r.on_event(&WorldEvent::Room(RoomMessage { added: false, tile_x: 912, tile_y: 1128, level: 2 }));
        assert!(r.0.is_empty());
    }

    #[test]
    fn the_explorer_finds_the_gate_reaches_level_2_and_retraces_to_the_start() {
        let start = [4393., 5700.];
        let mut sim = Sim { p: start, target: start, rooms: Rooms::default() };
        let mut e = Explorer::new(1_000);
        let mut t = 0u64;
        let mut verified = pos(sim.p);
        let mut done = None;
        while t < 400_000 {
            sim.announce();
            if t % 400 == 0 {
                verified = pos(sim.p);
                e.on_position(verified);
            }
            // the sync reply: the simulated server answers with the confirmed position
            let reply = matches!(e.phase, Phase::Sync { .. }).then_some(verified);
            if let Some(MoveCommand::Run(target) | MoveCommand::Walk(target)) = e.step(Some(verified), &sim.rooms, t, reply) {
                sim.target = f(target);
            }
            if let Phase::Done { passed } = e.phase {
                done = Some(passed);
                break;
            }
            sim.advance(50.);
            t += 50;
        }
        assert_eq!(done, Some(true), "{:?} {:?} notes {:?}", e.phase, sim.p, e.notes);
        assert!(e.reached.is_some_and(|r| r.x >= 4520), "{:?}", e.reached);
        assert!(e.returned);
        assert!(dist(pos(sim.p), start) <= NEAR * 2., "{:?}", sim.p);
    }
}
