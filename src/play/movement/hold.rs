//! Headless check for held movement (`D2R_MOVE_SCRIPT=hold:SECONDS`). The movement lane and
//! `ClientWorld` run as in a windowed session without drawing.
//!
//! First two clicks measure the server's own speed: a run click [`CLICK`] subtiles east, then a walk click back, each
//! released at once and given [`CLICK_MS`]; the arrival verify (0x96 at the target) gives subtiles per second.
//!
//! Then the driver holds the left button at a fixed screen offset ahead of the drawn hero, as a player does: every
//! 16 ms frame the cursor's ground point is the drawn focus plus [`AHEAD`] subtiles along the leg's axis, and a
//! request is written by the window's rule (`presentation::window::move_input`: a changed target subtile or a walk /
//! run switch at most every 280 ms, the classic 7-frame held commit). Legs alternate east and west ([`LEG_MS`]
//! each), run and walk in turn.
//!
//! Each line starts with `move:`. Measured:
//! - every request: the drawn focus just before and just after it (a jump is a client snap);
//! - every local confirmation (0x96 walk verify, 0x15 reassign, a 0x16 entry, a 0x0D): the drawn focus before and
//!   after, and the server message counts per minute.
//!
//! Passes when no request moved the drawn focus by more than [`REQUEST_SNAP`] subtiles and the server sent no 0x15
//! reassign for the local player beyond the answers to the lane's own 0x4B resyncs.

use std::io;
use std::time::{Duration, Instant};

use d2_gs::d2gs::{Command, Position, Session, WorldEvent};

use super::{local_position, MovementLane};
use crate::world::ClientWorld;

/// How far ahead of the drawn hero the held cursor points (subtiles, HOST POLICY: a test driver).
const AHEAD: f32 = 8.;
/// One leg (ms).
const LEG_MS: u64 = 3_000;
/// The window's resend interval (`move_input::RESEND_MS`, 7 classic frames).
const RESEND_MS: u64 = 280;
/// The speed clicks: distance (subtiles) and the wait after each (ms).
const CLICK: u16 = 20;
const CLICK_MS: u64 = 4_000;
/// A frame of the driver (ms).
const FRAME_MS: u64 = 16;
/// The largest drawn jump a request may cause (subtiles).
const REQUEST_SNAP: f32 = 0.25;

/// `hold:SECONDS`.
pub fn plan(plan: &str) -> Option<u64> {
    plan.strip_prefix("hold:")?.parse().ok()
}

fn gap(a: Option<[f32; 2]>, b: Option<[f32; 2]>) -> f32 {
    match (a, b) {
        (Some(a), Some(b)) => (a[0] - b[0]).hypot(a[1] - b[1]),
        _ => 0.,
    }
}

#[derive(Default, Debug)]
struct Stats {
    requests: u32,
    request_snaps: u32,
    request_max: f32,
    confirmations: u32,
    confirm_snaps: u32,
    confirm_max: f32,
    confirm_sum: f32,
    verifies: u32,
    reassigns: u32,
    updates: u32,
    stops: u32,
}

/// The live run (module note).
pub fn run(mut session: Session, mut world: ClientWorld, plan_text: &str) -> Result<(), Box<dyn std::error::Error>> {
    let seconds = plan(plan_text).ok_or("D2R_MOVE_SCRIPT: use hold:SECONDS")?;
    session.set_read_timeout(Duration::from_millis(FRAME_MS))?;
    let hardcore = d2_gs::party_roster::hardcore_game(&session.flags);
    let mut lane = MovementLane::from_env(hardcore);
    let started = Instant::now();
    let now = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut loaded_at = None::<u64>;
    let mut last = None::<(u64, Position, bool)>;
    let mut s = Stats::default();
    // (sent ms, server point, target, run, server speed at the arrival verify)
    let mut clicks: Vec<(u64, Position, Position, bool, Option<f32>)> = Vec::new();
    let mut pacing = super::pacing::MonsterPacing::default();
    // the script starts once the world is loaded and the class's velocities give a prediction
    let mut begun = None::<u64>;
    println!("move: hold {plan_text}, prediction velocities {}", if lane.velocities.is_some() { "installed" } else { "absent" });
    loop {
        match session.next_world_event() {
            Ok(Some(event)) => {
                let t = now();
                let before = lane.predicted(t);
                world.apply(&event);
                pacing.observe(&event, t);
                let local = local_position(&event, world.player_id);
                if let Some(p) = local {
                    world.position = Some(p);
                }
                let kind = match &event {
                    WorldEvent::WalkVerified { .. } => Some("0x96 verify"),
                    WorldEvent::Position { unit_type: 0, id, .. } if Some(*id) == world.player_id => Some("0x15 reassign"),
                    WorldEvent::Motion(d2_gs::movement::ServerMotion::UnitUpdates(_)) if local.is_some() => Some("0x16 update"),
                    WorldEvent::Cast(_) if local.is_some() => Some("0x0D stop"),
                    _ => None,
                };
                lane.observe(&event, world.position, world.player_id, t);
                if matches!(event, WorldEvent::LoadComplete) {
                    loaded_at = Some(t);
                    println!("move: world loaded at {t} ms, position {:?}, player {:?}", world.position, world.player_id);
                }
                if let (Some(kind), Some(_)) = (kind, loaded_at) {
                    let after = lane.predicted(t);
                    let g = gap(before, after);
                    s.confirmations += 1;
                    s.confirm_sum += g;
                    s.confirm_max = s.confirm_max.max(g);
                    if g > 1. {
                        s.confirm_snaps += 1;
                    }
                    match kind {
                        "0x96 verify" => s.verifies += 1,
                        "0x15 reassign" => s.reassigns += 1,
                        "0x16 update" => s.updates += 1,
                        _ => s.stops += 1,
                    }
                    println!("move: {t} {kind} server {:?} drawn before {before:?} after {after:?} jump {g:.2}", world.position);
                    if let Some(c) = clicks.last_mut().filter(|c| c.4.is_none() && world.position == Some(c.2)) {
                        let d = f32::from(c.2.x.abs_diff(c.1.x)).hypot(f32::from(c.2.y.abs_diff(c.1.y)));
                        let speed = d / ((t - c.0) as f32 / 1000.);
                        c.4 = Some(speed);
                        println!("move: {t} click arrival, {} {d} subtiles in {} ms: server {speed:.2} subtiles/s, predicted {:?}", if c.3 { "run" } else { "walk" }, t - c.0, lane.motion(true, c.3).map(|m| m.subtiles_per_second));
                    }
                }
                if lane.ended {
                    return Err("0xB0 before the hold script finished".into());
                }
            }
            Ok(None) => return Err("the server closed the game connection".into()),
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {}
            Err(e) => return Err(e.into()),
        }
        let t = now();
        let in_town = world.in_town() == Some(true);
        lane.set_context(world.hud.class, in_town);
        let totals = world.resistance.stat_totals(&world.hud.attributes, &world.items, world.hud.class);
        lane.set_body(world.hud.stamina == Some(0), super::locomotion::SpeedStats::of(&totals, &world.hud.attributes));
        for command in lane.tick(world.player_id, t) {
            session.send_move(&command)?;
        }
        if begun.is_none() && loaded_at.is_some() && world.player_id.is_some() && world.position.is_some() && lane.motion(true, true).is_some() {
            begun = Some(t);
            println!("move: {t} script begins (class {:?})", world.hud.class);
        }
        let Some(start) = begun else { continue };
        let elapsed = t - start;
        if elapsed < 2 * CLICK_MS {
            let phase = (elapsed / CLICK_MS) as usize;
            if clicks.len() == phase {
                let (Some(p), run) = (world.position, phase == 0) else { continue };
                let target = Position { x: if run { p.x + CLICK } else { p.x - CLICK }, y: p.y };
                match lane.request_move(target, run, world.player_id, world.position, t) {
                    Ok(command) => {
                        session.send_move(&command)?;
                        println!("move: {t} click {command:?} from server {p:?}");
                    }
                    Err(why) => println!("move: {t} click refused {why:?}"),
                }
                clicks.push((t, p, target, run, None));
            }
            continue;
        }
        let elapsed = elapsed - 2 * CLICK_MS;
        let leg = elapsed / LEG_MS;
        let east = leg % 2 == 0;
        let run = (leg / 2) % 2 == 0;
        if let Some(focus) = lane.predicted(t) {
            let dir = if east { 1. } else { -1. };
            let target = Position { x: (focus[0] + dir * AHEAD).round() as u16, y: focus[1].round() as u16 };
            let due = match last {
                None => true,
                // the window's rule (`move_input`): a change, at most every RESEND_MS while moving
                Some((at, p, r)) => (r != run || p != target) && (!lane.moving() || t.saturating_sub(at) >= RESEND_MS),
            };
            if due {
                let before = lane.predicted(t);
                match lane.request_move(target, run, world.player_id, world.position, t) {
                    Ok(command) => {
                        session.send_move(&command)?;
                        let after = lane.predicted(t);
                        let g = gap(before, after);
                        s.requests += 1;
                        s.request_max = s.request_max.max(g);
                        if g > REQUEST_SNAP {
                            s.request_snaps += 1;
                        }
                        println!("move: {t} request {command:?} server {:?} drawn before {before:?} after {after:?} jump {g:.2}", world.position);
                    }
                    Err(why) => println!("move: {t} request refused {why:?}"),
                }
                last = Some((t, target, run));
            }
        }
        if elapsed + 2 * CLICK_MS >= seconds * 1000 {
            session.send(Command::Leave)?;
            crate::realm_proof::finish_quic_leave(&mut session);
            pacing.summary();
            let minutes = elapsed as f32 / 60_000.;
            // a 0x15 that answers the lane's own 0x4B resync is not a server reset
            let passed = s.request_snaps == 0 && s.reassigns <= lane.resyncs;
            println!("move: own 0x4B resyncs {}, classic 0x5F syncs {}, ping average {} ms, checksum module requested {}", lane.resyncs, lane.syncs_sent, lane.heartbeat.average_ms, lane.heartbeat.module_requested);
            println!("move: click speeds (run, walk) {:?}", clicks.iter().map(|c| c.4).collect::<Vec<_>>());
            println!(
                "move: leave sent; {:.2} min, requests {} ({:.0}/min), request jumps > {REQUEST_SNAP} {} (max {:.2}), confirmations {} (0x96 {}, 0x15 {}, 0x16 {}, 0x0D {}; {:.1}/min), confirmation jumps > 1 {} (max {:.2}, mean {:.2}), pings {}, pongs {}, passed {passed}",
                minutes, s.requests, s.requests as f32 / minutes, s.request_snaps, s.request_max, s.confirmations, s.verifies, s.reassigns, s.updates, s.stops,
                s.confirmations as f32 / minutes, s.confirm_snaps, s.confirm_max, s.confirm_sum / s.confirmations.max(1) as f32, lane.heartbeat.pings, lane.heartbeat.pongs
            );
            return if passed { Ok(()) } else { Err("the hold script did not pass".into()) };
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hold_plans_parse() {
        assert_eq!(super::plan("hold:60"), Some(60));
        assert_eq!(super::plan("watch:60"), None);
    }
}
