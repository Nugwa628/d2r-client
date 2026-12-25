//! Local movement requests, prediction, position sync, death and connection lifetime.
//! The server owns position and life. Prediction affects presentation only. The 1.14d
//! rules below may differ from retail D2R.
//!
//! - Requests: `request_move` writes 0x01 / 0x03 (walk / run to a point) and `request_move_to_unit` 0x02 / 0x04, only with
//!   a confirmed local player id and position and while the player is alive; the point is pulled back to the server's
//!   50-subtile command range around the drawn point less the verify tolerance (`server_range_target`; a point farther
//!   than 50 from the server's own position is dropped and answered by 0x15; `D2R_MOVE_RANGE=confirmed`: the earlier
//!   50 around the confirmed point).
//!   **Room reach.** A target within 50 subtiles may still be unreachable if it lies beyond
//!   the current room and its neighbors. Limit requests to 40 subtiles per axis on the
//!   assumption of eight-tile outdoor rooms. Narrower rooms remain unverified.
//!   `D2R_ROOM_REACH=0` restores the 50-subtile limit.
//!   **Standing starts.** A tolerated 0x96 can leave the confirmed point behind the resting hero.
//!   Plan clicks and unit approaches from the drawn point (`D2R_STAND_ORIGIN=0` uses the last confirmation).
//!
//!   **Sent route.** If the planned path ends short, send its last point and plan the drawn route
//!   to that endpoint. A different target can change the route around obstacles.
//!   `D2R_SENT_ROUTE=0` draws the original click path.
//!   **Frame steps.** At 25 Hz each step ends at most at the next waypoint. Discarding the rest
//!   of the step slows routes with many turns. Interpolate within each frame ([`frame_walk`]).
//!   `D2R_FRAME_LAW=0` uses continuous travel. `D2R_DIRECTION_TABLE=0` uses floating-point directions.
//!   **A request starts on the hero's own sub-tile.** Round to the nearest cell center at the last
//!   whole frame. When blocked, try the other cells touched by the drawn position before falling
//!   back to a straight line. `D2R_START_CELL=0` uses the floor.
//!   **Live collision.** Check each new cell against current unit positions. A blocker ends the
//!   request at the drawn point. Keep the last clear cell for the next start and ignore units
//!   estimated to overlap the hero. `D2R_LIVE_STEP_STOP=0` disables the step check.
//!   **Walk orders.** Local 0x0D messages 1 and 0x17 specify walk and run targets. Stairs can
//!   send a target adjusted by lvlwarp `ExitWalkX` / `ExitWalkY` before the 0x15 relocation.
//!   Portals can add 5 and waypoints 3 to the destination. Follow reachable orders locally
//!   without a move packet. Whether retail D2R draws the exit walk remains unresolved.
//!   `D2R_WALK_ORDER=0` treats the target as a position.
//! - Position: `ClientWorld::position` (0x95 at join, 0x96 walk verify, 0x15 reassign of the local id) plus the local
//!   entries of 0x16 and the local 0x0D (player stop / hit, `skill_casts::CastPacket::PlayerHit` x / y); see
//!   [`local_position`]. The camera focus follows a presentation-only prediction toward the request at the installed
//!   charstats velocity ([`MovementLane::predicted`]): it starts at the drawn point when a request is written (a held
//!   re-send continues the drawn path). Other players receive 0x0F for movement. The local player
//!   gets sparse 0x96 verifies.
//! - A town NPC approach follows confirmed player samples. An outgoing final stride can finish at its
//!   confirmed endpoint. The interaction owner checks range against the current NPC.
//! - Resync: when a request got no confirmation at all for its predicted travel time plus [`RESYNC_GRACE_MS`], the
//!   prediction ends (the hero stays at the predicted end) and one 0x4B for the local player is written, at most
//!   every [`RESYNC_INTERVAL_MS`] (HOST POLICY: the classic client's own resync trigger is UNRESOLVED).
//! - Held requests continue from the drawn point. The per-axis tolerance for 0x95 and 0x96 is
//!   `((ping + 50) >> 7)` plus 3, 5 or 7 subtiles when standing, walking or running. Ping is the
//!   last keepalive round trip in milliseconds. See [`strict_on`] for reporting and correction.
//!   `D2R_MOVE_SYNC_FALLBACK=stale` rebases on the last server point after the grace period.
//!   `D2R_MOVE_SYNC=rebase` rebases on disagreements without sending 0x5F.
//! - Run key ([`MovementLane::run_key`]). A living player in WALK with stamina switches to RUN
//!   on press (0x53). Release returns a running player to WALK (0x54) when Always
//!   Run is off. The current request keeps its target; the prediction continues from the drawn point at the new
//!   speed. TOWNWALK is not WALK, so a press in town changes nothing. The classic release sets WALK, in town as well;
//!   this lane then draws TOWNWALK (`locomotion::Locomotion::choose`; the difference is UNRESOLVED).
//! - Mode and speed: [`locomotion`] (the classic mode choice: a run stays a run in town, a walk in town is TOWNWALK,
//!   no stamina walks; the original velocity rule with FRW and stat 67; the D2R clip rate). The prediction moves at
//!   that ground speed and the window plays the mode's clip at that rate ([`MovementView::locomotion_at`]).
//! - Death. A local 0x0D message 0x08 starts `Dying` and 0x09 sets `Dead`. A saved corpse can
//!   be linked on join while its owner is alive. `request_resurrect` writes 0x41 only while dead outside hardcore
//!   (the 1.14d receiver disconnects a hardcore player). After it, `Resurrecting` ends with a positive life
//!   (0x95 vitals or attribute 6), and so does `Dead` (the server may revive by itself).
//! - Keepalive: `movement::Heartbeat` (0x6D at once, then every 5 s; the server drops a client 45 s after its last
//!   message); 0x8F closes the round trip.
//! - End: 0xB0 sets [`MovementLane::ended`]; the network loop then ends without writing a leave.
//!
//! `D2R_MOVE_PREDICT=0` turns the prediction off (the focus is the confirmed position).
//!
//! ## Position corrections
//!
//! A tolerated travel verify normally keeps the drawn route. A late server sample on a bend can
//! pull the hero sideways if used as a new anchor. Adjust gait and clip speed together using the
//! lead along the route, allowing half a round trip plus 20 ms for sample age. Clamp the pace
//! factor `1 - error / (speed * 3 s)` to 0.85..1.05 and reset it to 1 on a standing start.
//! With `D2R_MOVE_CLASSIC=0`, drift correction instead blends toward the server route at
//! [`DRIFT_BLEND_SPEED`] unless disabled by `D2R_MOVE_DRIFT=0`.
//!
//! **Server stood short.** The 0x96 delta is position minus path target. A zero delta short of
//! the requested target can indicate a stop before predicted arrival, possibly due to another
//! unit. Settle at the server point in that case (`D2R_MOVE_STOOD=0` disables this rule).
//!
//! **Settle keep.** In strict sync, after predicted arrival within [`END_SLACK`] of the
//! endpoint, retain the drawn end for late 0x96 samples within standing tolerance. Record the
//! confirmed point even then. Blend larger corrections. `D2R_SETTLE_KEEP=0` disables this rule.
//!
//! ## Skill travel
//!
//! **Whirlwind travel.** Draw the spin along the walk route using the class walk speed and
//! confirmed modifiers. The exact server step timing remains uncertain. Glide to 0x95 and 0x96
//! updates without a 0x5F report. `D2R_WHIRLWIND_TRAVEL=0` disables prediction.
//!
//! **Charge travel.** Scale class run speed by skills.txt `Param1` and velocity percent
//! ([`MovementLane::charge`]). A unit target shortens the aim by one subtile. A blocking
//! unit can end the charge early. Glide to confirmations as for Whirlwind. The effect of item
//! bonuses remains uncertain. `D2R_CHARGE_TRAVEL=0` disables prediction.
//!
//! During Leap, retain tolerated flight and landing positions. Rebase a flight disagreement
//! without sending 0x5F.
//!
//! ## Routes and interactions
//!
//! **Server route.** Draw the waypoints from `WalkPlanner::server_path` on the window's
//! collision grid. Before the grid arrives, a request can follow a straight line. Reissue it
//! from the drawn hero when the grid becomes available (`D2R_PLAN_REPLAN=0` disables this).
//! A click on the hero's own cell keeps the prior unconfirmed arrival time so repeated clicks
//! cannot postpone resync indefinitely (`D2R_OWN_KEEPS=0` disables this).
//!
//! **Walk to a unit.** Predict 0x02 / 0x04 under strict sync. Ignore the target's own collision
//! in planning and stop at unit distance zero. Check interaction range at the drawn hero between
//! sparse verifies. The route uses the target cell at request time. Melee approach can request
//! another walk when the target moves. `D2R_UNIT_WALK=0` disables prediction.
//!
//! **A skill start ends the walk.** Stop a drawn walk or run at the current point on a written
//! skill command, even when the server may reject it. `D2R_CAST_STOPS_WALK=0` disables this.
//!
//! **Walk to an object.** Send the last reachable point of the path toward a blocked object.
//! If the approach ends out of range, retry as a unit walk (type 2) without the object's own
//! footprint. Avoid repeating a failed walk from the same cell. `D2R_OBJECT_WALK=0` disables this.
//!
//! **Free line.** Test mask 0x804 for objects, items, players and town NPCs, and for melee
//! targets at positive distance within reach. Exclude an object target's own footprint.
//! Warps need no line check. Treat missing collision data as clear. `D2R_FREE_LINE=0` disables this.
//!
//! **Object press.** At unit distance 50 or less, an out-of-reach object or a blocked line can
//! trigger 0x13 immediately. Draw the server's run to the object and retry if still out of range.
//! This avoids making the stop depend on the arrival time of a second packet. Without stamina
//! the client draws a walk. Server behavior in that case remains uncertain. `D2R_OBJECT_PRESS=0`
//! disables the immediate request.
//!
//! **Warp press.** For a level warp (type 5, size 0), 0x13 can start a run at distances 5..=50.
//! Within 4 the server can take the warp directly. If still out of range after the run, walk
//! to the warp as a unit before retrying. `D2R_WARP_PRESS=0` disables the immediate request.
//!
//! `D2R_MOVE_TRACE=1` logs point requests, walk verifies, reassignments and request expiry with their positions.
//! Unless `D2R_MOVE_LOG=0`, log one `move: correction`
//! line per server message that moved the drawn hero more than [`CORRECTION_LOG_SUBTILES`] (0x96 / 0x95 rebase,
//! 0x15 reassign, 0x16 / 0x0D), per 0x5F report, per unanswered 0x5F and per 0x4B resync, with the server point, the
//! drawn point before and after, the distance, the tolerance and the age of the last walk / run request; and every
//! [`RATE_LOG_MS`] one `move: rate` line with this window's requests, C2S commands, S2C messages seen, verifies,
//! corrections, the last keepalive round trip and the time since the last S2C message.
//!
//! UNRESOLVED: 0x16 entries of other units are decoded but not applied to the actor feed (owner: the world pointer /
//! actor sync); stamina drain (a run predicted with stamina left can end early on the server; the next verify rebases).

use std::collections::HashMap;

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::movement::{self, Heartbeat, MoveCommand, PlayerMessage, ServerMotion};
use d2_gs::skill_casts::CastPacket;

use crate::diag::{self, Category, Level};

const HIGH_RTT_DIAG_MS: u64 = 500;
const SILENCE_DIAG_MS: u64 = 10_000;
const PORTAL_RELOCATE_SUBTILES: f32 = 20.0;
const DESYNC_REBASE_SUBTILES: f32 = 10.0;

/// A server message that moves the drawn hero farther than this (subtiles) is logged as a correction (module note).
pub const CORRECTION_LOG_SUBTILES: f32 = 1.0;
/// The rate line's window (module note).
pub const RATE_LOG_MS: u64 = 10_000;
/// How fast a tolerated 0x96's drift is blended out during travel (subtiles per second, HOST POLICY, module note "Position corrections").
pub const DRIFT_BLEND_SPEED: f32 = 2.;
/// The shortest drift blend (ms, HOST POLICY).
pub const DRIFT_BLEND_MIN_MS: u64 = 200;

/// The pace horizon (s): a tolerated walk verify's along-track lead error is closed over this time by the
/// drawn speed alone (module note "Position corrections", HOST POLICY).
pub const PACE_HORIZON_S: f32 = 3.;
/// The drawn speed's pace bounds (HOST POLICY, module note "Position corrections").
pub const PACE_MIN: f32 = 0.85;
pub const PACE_MAX: f32 = 1.05;
/// Half a 25 Hz server frame (ms): the mean age of a verify's sample beyond half the round trip.
const PACE_FRAME_MS: f32 = 20.;

/// `D2R_MOVE_CLASSIC=0` restores the drift verify handling (module note "Position corrections").
fn classic_travel_on() -> bool {
    !matches!(std::env::var("D2R_MOVE_CLASSIC").map(|v| v.trim().to_ascii_lowercase()).as_deref(), Ok("0" | "off"))
}

/// gate-wsk 1210 (module note "Server stood short"): `D2R_MOVE_STOOD=0` off.
fn stood_short_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| !matches!(std::env::var("D2R_MOVE_STOOD").map(|v| v.trim().to_ascii_lowercase()).as_deref(), Ok("0" | "off")))
}

/// Strict local sync (`D2R_MOVE_STRICT=0` disables it).
///
/// Check 0x95 / 0x96 against the mode and ping tolerance. A signed delta of position minus
/// path target places the mirror point at `server + delta`. A trailing hero within 10 subtiles
/// can ignore the verify when closer to that mirror point. A 0x15 reassign places the hero.
///
/// A 0x5F report leaves the drawn path intact. The server may ignore it during a skill, on
/// death or below 5 subtiles. From 15 through 45 it can relocate to a reachable point, or
/// reply with 0x15 on failure. Other gaps can cause a walk or run toward the reported point.
/// Avoid reporting when both sides agree on arrival. Use only a fresh confirmation to limit
/// the next request. An unconfirmed end can trigger 0x5F in place of a 0x4B resync.
///
/// Byte 6 of 0x0D gives the mode message. A noninterrupting hit (0x13) keeps the walk going.
/// GetHit (6) and Block (0x12) end it without delaying the next request for the animation.
/// These hits use a 10-subtile tolerance per axis. Local 0x16 entries use the mode tolerance.
/// Neutral (7) can trigger a local walk to a point more than one subtile away on either axis.
/// That neutral behavior has only been checked in CPU tests.
fn strict_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_STRICT").map_or(true, |v| v.trim() != "0"))
}

/// Octagonal distance from the server point to the drawn hero's rounded subtile.
/// A gap beyond tolerance can trigger a blend during travel or a rebase at rest.
/// `D2R_MOVE_SYNC_BLEND=0` restores 0x5F reporting.
fn sync_distance(server: Position, drawn: [f32; 2]) -> i32 {
    let dx = (i32::from(server.x) - drawn[0].round() as i32).abs();
    let dy = (i32::from(server.y) - drawn[1].round() as i32).abs();
    if dx > dy { (dy + dx * 2) / 2 } else { (dx + dy * 2) / 2 }
}

fn sync_blend_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_SYNC_BLEND").map_or(true, |v| v.trim() != "0"))
}

/// Collision mask for walking, running and Charge.
pub const WALK_PATH_MASK: u16 = 0x1c09;
/// Whirlwind plans around walls, objects and doors, ignoring no-player (0x8) and unit presence (0x1000).
const WHIRLWIND_PATH_MASK: u16 = 0xc01;
/// Whirlwind steps check only walls and objects after planning.
const WHIRLWIND_STEP_MASK: u16 = 0x401;

/// A Whirlwind travels at the walk motion of the confirmed stats (ON by default; `D2R_WHIRLWIND_FRW=0`
/// turns it off: the plain charstats walk velocity).
fn whirlwind_frw_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WHIRLWIND_FRW").map_or(true, |v| v.trim() != "0"))
}

/// A Whirlwind written at a unit draws its travel to the unit (ON by default; `D2R_WHIRLWIND_UNIT_TRAVEL=0`
/// turns it off: only a point Whirlwind is drawn).
pub fn whirlwind_unit_travel_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WHIRLWIND_UNIT_TRAVEL").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_WHIRLWIND_TRAVEL_FREE=0`: a point Whirlwind draws its travel only when the spin owner admitted the cast, as
/// before.
pub fn whirlwind_travel_free_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WHIRLWIND_TRAVEL_FREE").map_or(true, |v| v != "0"))
}

/// Whether a written Whirlwind draws its travel: not while the server holds the player's Whirlwind state
/// (`state`, None while unknown) and not while a drawn spin runs (`drawing`); the server drops a cast that arrives
/// during the sequence.
pub fn whirlwind_travel_free(state: Option<bool>, drawing: bool) -> bool {
    state != Some(true) && !drawing
}

/// The walk step stop on Whirlwind and Charge travels (ON by default; `D2R_TRAVEL_STEP_STOP=0` draws the
/// travel to the path's last point as before; `D2R_WALK_STEP_STOP=0` turns every step stop off).
fn travel_step_stop_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TRAVEL_STEP_STOP").map_or(true, |v| v.trim() != "0")) && d2r_game::walk_step::walk_step_stop_on()
}
/// The unit presence bit ([`units`]).
const UNIT_PRESENCE_BIT: u16 = 0x1000;

/// `D2R_UNIT_WALK=0` shows a walk to a unit from the server's points again.
fn unit_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_UNIT_WALK").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_OWN_KEEPS=0` off.
fn own_keeps_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_OWN_KEEPS").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_PLAN_REPLAN=0` leaves such a walk as drawn.
fn replan_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PLAN_REPLAN").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_OBJECT_WALK=0` writes the object's own sub-tile and draws to
/// the caller's stop point again.
fn object_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_OBJECT_WALK").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_FREE_LINE=0` takes the line between two units as free again.
fn free_line_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_FREE_LINE").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_CAST_STOPS_WALK=0` keeps a drawn walk going when a skill is written
/// ([`MovementLane::cast_stops_walk`]).
fn cast_stops_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CAST_STOPS_WALK").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_LIVE_STEP_STOP=0` draws a written
/// path to its end whatever unit comes into the way.
fn live_step_stop_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_LIVE_STEP_STOP").map_or(true, |v| v.trim() != "0"))
}

/// The frames behind the current one [`MovementLane::live_step_stop`] still tests after a pass that
/// came late (HOST POLICY: a bound on the work of one pass).
const LIVE_STEP_FRAMES: u64 = 8;

/// `D2R_WALK_ORDER=0` takes the point of a local
/// 0x0D with message 1 or 0x17 as the hero's position, as before.
fn walk_order_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WALK_ORDER").map_or(true, |v| v.trim() != "0"))
}

/// Local 0x0D orders to walk (1) or run (0x17) to a point.
const MESSAGE_WALK_TO_POINT: u8 = 0x01;
const MESSAGE_RUN_TO_POINT: u8 = 0x17;

/// The point and the run flag of a 0x0D that orders
/// the local player to walk or run to a point.
pub fn walk_order(event: &WorldEvent, player: Option<u32>) -> Option<(Position, bool)> {
    let player = player?;
    match event {
        WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, x, y, .. }) if *unit_id == player && walk_order_on() => match *hit_class {
            MESSAGE_WALK_TO_POINT => Some((Position { x: *x, y: *y }, false)),
            MESSAGE_RUN_TO_POINT => Some((Position { x: *x, y: *y }, true)),
            _ => None,
        },
        _ => None,
    }
}

/// The unit a walk or run goes to (0x02 / 0x04, [`MovementLane::request_unit_walk`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnitTarget {
    /// The unit's id when it has a unit presence pattern (a living monster or NPC): it is left out of the collision.
    pub presence: Option<u32>,
    /// The unit's sub-tile.
    pub at: Position,
    /// Unit size. Players use 2, monsters monstats2 `SizeX`, items 1 and warps 0.
    pub size: i32,
    /// An object's own collision footprint (its sub-tile, objects.txt size and collision mask): it is off while the
    /// server calculates the path to it (`WalkPlanner::server_object_walk`).
    pub own: Option<([u16; 2], [u32; 2], u16)>,
}

impl UnitTarget {
    /// A player's path to a unit ends at unit distance zero.
    pub fn in_range(&self, player: [u16; 2]) -> bool {
        let (dx, dy) = (i32::from(self.at.x) - i32::from(player[0]), i32::from(self.at.y) - i32::from(player[1]));
        crate::monster_motion::unit_range(dx, dy, self.size, PLAYER_SIZE_X) <= 0
    }
}

/// Player size for unit distances.
const PLAYER_SIZE_X: i32 = 2;

/// `D2R_SKILL_AIM=0` casts a Whirlwind or Charge at the cursor's point again
/// ([`MovementLane::skill_aim`]).
fn skill_aim_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SKILL_AIM").map_or(true, |v| v.trim() != "0"))
}

/// What the classic client does with the local player's 0x16 entry or 0x0D mode message.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum LocalMessage {
    /// A 0x16 entry: the verify tolerance, then a report.
    Update,
    /// 0x0D message 0x13: the walk goes on.
    SoftHit,
    /// 0x0D message 6 (GetHit) or 0x12 (Block): the walk ends at the drawn point.
    Stop,
    /// 0x0D message 7: the neutral mode; more than [`NEUTRAL_WALK_SUBTILES`] from the server's point on an axis the
    /// hero walks there locally without sending a packet.
    Neutral,
}

/// 0x0D mode messages of [`LocalMessage`].
const MESSAGE_GET_HIT: u8 = 0x06;
const MESSAGE_NEUTRAL: u8 = 0x07;
/// A larger gap on either axis starts a local walk to the server point.
const NEUTRAL_WALK_SUBTILES: f32 = 1.;
const MESSAGE_BLOCK: u8 = 0x12;
const MESSAGE_SOFT_HIT: u8 = 0x13;
/// Position tolerance for hit messages in subtiles per axis.
const HIT_SYNC_SUBTILES: f32 = 10.;

/// The strict sync is on for this process ([`strict_on`]); Play asks before it shows the confirmed point
/// on a detour.
pub fn strict_sync_on() -> bool {
    strict_on()
}

/// How long a confirmed server point bounds the request range (ms, HOST POLICY: about
/// one held re-send; the server travels 4 subtiles in it).
const RANGE_FRESH_MS: u64 = 300;

/// `D2R_MOVE_DRIFT=0` turns the drift correction off (module note "Position corrections").
fn drift_correct_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_DRIFT").map_or(true, |v| v.trim() != "0"))
}

/// A drift blend (module note "Position corrections"): valid while the lane's anchor is still `anchor`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Drift {
    // The request sample retains the original blend for range and sync.
    offset: [f32; 2],
    ms: u64,
    visual_offset: [f32; 2],
    visual_ms: u64,
    anchor: ([f32; 2], u64),
    /// The outgoing gait for a confirmed endpoint or an imminent forward verify.
    finish: Option<FinishingStride>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct FinishingStride {
    from: [f32; 2],
    since_ms: u64,
    motion: locomotion::Motion,
}

/// An expired walk to an NPC (0x02/0x04) sends no own-point 0x5F, which would move the server's
/// hero off the walk and drop the interaction. `D2R_NPC_WALK_NO_END_SYNC=0` restores the strict 0x5F.
fn npc_walk_no_end_sync_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_NPC_WALK_NO_END_SYNC").map_or(true, |v| v.trim() != "0"))
}

/// The longest blend onto the server after a beyond-tolerance verify
/// (HOST POLICY: short enough that the hero is never drawn far from the server for long).
const SYNC_BLEND_MAX_MS: u64 = 500;

/// After the predicted arrival: how long a request waits for a first confirmation before the resync (HOST POLICY).
pub const RESYNC_GRACE_MS: u64 = 1_500;

/// A late request's drawn point counts as on its end within this many
/// sub-tiles per axis. The predicted travel time is cut to whole milliseconds, so the drawn point can lack up to a
/// millisecond of travel (about 0.01 sub-tiles at a run) when the time is over. Not a game value.
const END_SLACK: f32 = 0.05;

/// The shortest time between two 0x4B resync requests (HOST POLICY).
pub const RESYNC_INTERVAL_MS: u64 = 3_000;
/// A request with no known velocity ends its wait after this long (HOST POLICY).
const UNKNOWN_TRAVEL_MS: u64 = 4_000;
/// charstats.txt (installed table).
pub const CHARSTATS: &str = "data/global/excel/charstats.txt";

/// The local player's life as the server published it (module note).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LifeState {
    #[default]
    Alive,
    Dying,
    Dead,
    /// 0x41 was written; waiting for the server's revive.
    Resurrecting,
}

/// `D2R_CORPSE_LINK_ALIVE=0` restores the earlier rule (a corpse link for the living local player marks it
/// dead). ON by default.
pub(crate) fn corpse_link_alive_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_CORPSE_LINK_ALIVE").is_none_or(|value| value != "0"))
}

/// The owner GUID d2-server writes into a body's 0x74 when the owner is gone (`u32::MAX`).
pub(crate) const NO_CORPSE_OWNER: u32 = u32::MAX;

/// A 0x74 with assign 0 is a body reveal after its death frame (d2-server `corpse_init_packets` sends
/// `assign = fresh`; recorded live `uber22` 107849 resends corpse 2 as `0x59 .. 0x74 00`). Only 0x8E assign 0 unlinks a
/// corpse. `D2R_CORPSE_REVEAL_LINK=0` restores the earlier rule (any assign 0 unlinks).
pub(crate) fn corpse_reveal_link_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_CORPSE_REVEAL_LINK").is_none_or(|value| value != "0"))
}

/// Why a request was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    NoPlayer,
    NoPosition,
    NotAlive(LifeState),
    Hardcore,
    Ended,
    /// A drawn Whirlwind or Charge still travels ([`MovementLane::travel_holds_walk`]).
    SkillTravel,
}

/// charstats.txt `WalkVelocity` / `RunVelocity` by class (playerclass order, `Expansion` row skipped), in subtiles per
/// game frame times 16. Divide by 16 for subtiles per frame at 25 Hz.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Velocities {
    pub walk_run: Vec<[u16; 2]>,
}

impl Velocities {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.trim_start_matches('\u{feff}').lines();
        let header: Vec<&str> = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
        let col = |n: &str| header.iter().position(|c| *c == n).ok_or_else(|| format!("charstats.txt has no `{n}` column"));
        let (walk, run) = (col("WalkVelocity")?, col("RunVelocity")?);
        let walk_run = lines
            .filter(|l| !l.trim().is_empty())
            .map(|l| l.split('\t').map(str::trim).collect::<Vec<_>>())
            .filter(|row| row.first().copied() != Some("Expansion"))
            .map(|row| {
                let num = |c: usize| row.get(c).copied().unwrap_or("").parse::<u16>().unwrap_or(0);
                [num(walk), num(run)]
            })
            .collect();
        Ok(Self { walk_run })
    }

    /// From the installed tables; None without game files or the columns (no prediction).
    pub fn load() -> Option<Self> {
        let files = d2r_assets::gamefiles::active()?;
        let bytes = files.read(CHARSTATS).ok()?;
        match Self::parse(&String::from_utf8_lossy(&bytes)) {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!("movement: {e}; no position prediction");
                None
            }
        }
    }

    /// Subtiles per second of `class` walking or running at base speed.
    pub fn subtiles_per_second(&self, class: u8, run: bool) -> Option<f32> {
        let v = self.walk_run.get(usize::from(class))?[usize::from(run)];
        (v > 0).then(|| f32::from(v) / 16. * movement::GAME_FRAMES_PER_SECOND)
    }

    /// charstats `WalkVelocity` / `RunVelocity` of `class`.
    pub fn class(&self, class: u8) -> Option<locomotion::ClassVelocity> {
        let [walk, run] = *self.walk_run.get(usize::from(class))?;
        (walk > 0).then_some(locomotion::ClassVelocity { walk, run })
    }
}

/// The local player's position in `event`, beyond what `ClientWorld::apply` keeps: a 0x16 entry or a 0x0D stop of
/// the local player.
pub fn local_position(event: &WorldEvent, player: Option<u32>) -> Option<Position> {
    let player = player?;
    // A walk order names where to walk, not where the hero is
    if walk_order(event, Some(player)).is_some() {
        return None;
    }
    match event {
        WorldEvent::Motion(ServerMotion::UnitUpdates(units)) => units.iter().rev().find(|u| u.unit_type == 0 && u.unit_id == player).map(|u| u.position),
        WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, x, y, .. }) if *unit_id == player => Some(Position { x: *x, y: *y }),
        _ => None,
    }
}


/// A short verify ends the client's request only when the movement owner actually retired it.
fn server_motion_cause(event: &WorldEvent, player: Option<u32>, ended: bool, retired: bool, spin: bool) -> Option<&'static str> {
    match event {
        WorldEvent::Position { unit_type: 0, id, .. } if Some(*id) == player => Some("0x15-reposition"),
        _ if walk_order(event, player).is_some() => Some("0x0d-walk-order"),
        WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, .. }) if Some(*unit_id) == player => Some("0x0d-player-stop"),
        WorldEvent::WalkVerified { .. } if ended || retired => Some("0x96-walk-verify"),
        WorldEvent::Motion(ServerMotion::UnitUpdates(_)) if ended || retired => Some("0x16-unit-update"),
        WorldEvent::UnloadComplete => Some("0x05-unload"),
        WorldEvent::ActLoaded { .. } => Some("0x03-act-load"),
        WorldEvent::Motion(ServerMotion::Terminated) => Some("session-terminated"),
        _ if spin => Some("spin-motion"),
        _ if ended || retired => Some("movement-state-changed"),
        _ => None,
    }
}

/// The server drops a target more than 50 subtiles away on either axis and can reply with 0x15 after
/// 25 frames since the last accepted move. Between verifies the server can be ahead of the last
/// confirmation or blocked behind the drawn point. Pull the target back along its line until it lies
/// within 50 less the classic verify tolerance of both (HOST POLICY margin).
/// `D2R_MOVE_RANGE=confirmed`: the earlier rule (50 around the confirmed point only).
fn range_from_drawn() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_RANGE").map_or(true, |v| v != "confirmed"))
}

pub fn move_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_TRACE").is_ok_and(|v| v.trim() == "1"))
}

/// Private movement-settlement observation, enabled only by the literal value 1.
pub fn settlement_trace_on() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("D2R_MOVE_SETTLEMENT_TRACE").is_some_and(|v| v == "1"))
}

/// `D2R_MOVE_LOG=0` turns the correction and rate lines off (module note).
fn move_log_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_LOG").map_or(true, |v| v.trim() != "0"))
}

/// The rate line's window counters (module note).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RateWindow {
    pub since_ms: u64,
    pub requests: u32,
    pub c2s: u32,
    pub s2c: u32,
    pub verifies: u32,
    pub corrections: u32,
    pub last_s2c_ms: Option<u64>,
}

/// `D2R_MOVE_SYNC_FALLBACK=stale`: an unanswered 0x5F falls back to the last server point (module note).
fn stale_sync_fallback() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_SYNC_FALLBACK").is_ok_and(|v| v == "stale"))
}

/// `D2R_MOVE_SYNC=rebase` turns the classic 0x5F sync off (module note).
fn classic_sync() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOVE_SYNC").map_or(true, |v| v != "rebase"))
}

/// Leap and Leap Attack use charstats `RunSpeed` 9 shifted left by 8, divided by 4096 per 25 Hz frame.
/// The model ignores faster run/walk bonuses. Retail D2R parity remains unverified.
pub(crate) const LEAP_SUBTILES_PER_SECOND: f32 = 2304. / 4096. * 25.;

/// `D2R_WHIRLWIND_TRAVEL=0` turns the drawn Whirlwind spin travel off (module note "Whirlwind travel").
pub fn whirlwind_travel_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WHIRLWIND_TRAVEL").map_or(true, |v| v.trim() != "0"))
}

/// The drawn end of a charge from `from` toward `to`: one
/// subtile before the first of `units` within one subtile of the line (the target unit included), else `to`.
pub fn charge_stop(from: [f32; 2], to: [f32; 2], units: &[[f32; 2]]) -> Position {
    let d = [to[0] - from[0], to[1] - from[1]];
    let len = d[0].hypot(d[1]);
    let round = |p: [f32; 2]| Position { x: p[0].round() as u16, y: p[1].round() as u16 };
    if len < 1e-3 {
        return round(to);
    }
    let u = [d[0] / len, d[1] / len];
    let first = units.iter().filter_map(|p| {
        let r = [p[0] - from[0], p[1] - from[1]];
        let along = r[0] * u[0] + r[1] * u[1];
        let across = (r[0] * u[1] - r[1] * u[0]).abs();
        (along > 0.5 && along <= len + 1. && across <= 1.).then_some(along)
    }).fold(None, |best: Option<f32>, a| Some(best.map_or(a, |b| b.min(a))));
    match first {
        Some(along) => {
            let stop = (along - 1.).clamp(0., len);
            round([from[0] + u[0] * stop, from[1] + u[1] * stop])
        }
        None => round(to),
    }
}

/// `D2R_CHARGE_TRAVEL=0` turns the drawn Charge travel off (module note "Charge travel").
pub fn charge_travel_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CHARGE_TRAVEL").map_or(true, |v| v.trim() != "0"))
}

/// One DRLG room (8 tiles) in sub-tiles (module note "Room reach").
pub(crate) const ROOM_REACH: u16 = 40;

/// `D2R_ROOM_REACH=0` gives the 50-subtile command range alone back.
pub(crate) fn room_reach_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_ROOM_REACH").map_or(true, |v| v.trim() != "0"))
}

#[cfg(test)]
thread_local! {
    /// The reach of this test thread (tests of the 50-subtile range rule and replays recorded with it).
    static REACH_TEST: std::cell::Cell<Option<u16>> = const { std::cell::Cell::new(None) };
}

/// The farthest a command's point or unit may lie from the server's hero on either axis: the 50 of the
/// server's range check, and one room (module note "Room reach").
pub fn command_reach() -> u16 {
    #[cfg(test)]
    if let Some(reach) = REACH_TEST.with(std::cell::Cell::get) {
        return reach;
    }
    if room_reach_on() { ROOM_REACH.min(movement::MAX_COMMAND_DISTANCE) } else { movement::MAX_COMMAND_DISTANCE }
}

fn server_range_target(drawn: [f32; 2], confirmed: Position, target: Position, tolerance: u64) -> Position {
    range_target_within(drawn, confirmed, target, f64::from(command_reach()) - tolerance as f64)
}

fn range_target_within(drawn: [f32; 2], confirmed: Position, target: Position, limit: f64) -> Position {
    let limit = limit.max(1.);
    let c = [f64::from(confirmed.x), f64::from(confirmed.y)];
    let t = [f64::from(target.x), f64::from(target.y)];
    let mut lo = [0.; 2];
    let mut hi = [0.; 2];
    let mut o = [0.; 2];
    for a in 0..2 {
        let d = f64::from(drawn[a]).round();
        (lo[a], hi[a]) = (c[a].max(d) - limit, c[a].min(d) + limit);
        if lo[a] > hi[a] {
            let mid = ((lo[a] + hi[a]) / 2.).round();
            (lo[a], hi[a]) = (mid, mid);
        }
        o[a] = d.clamp(lo[a], hi[a]);
    }
    let mut s = 1f64;
    for a in 0..2 {
        if t[a] > hi[a] {
            s = s.min((hi[a] - o[a]) / (t[a] - o[a]));
        } else if t[a] < lo[a] {
            s = s.min((lo[a] - o[a]) / (t[a] - o[a]));
        }
    }
    if s >= 1. {
        return target;
    }
    let axis = |a: usize| (o[a] + (t[a] - o[a]) * s).round().clamp(lo[a], hi[a]).clamp(0., 65535.) as u16;
    Position { x: axis(0), y: axis(1) }
}

fn at_text(p: Position) -> String {
    format!("({}, {})", p.x, p.y)
}

fn xy(p: Option<[f32; 2]>) -> String {
    p.map_or("none".to_owned(), |p| format!("[{:.2}, {:.2}]", p[0], p[1]))
}

fn dist(a: Option<[f32; 2]>, b: Option<[f32; 2]>) -> String {
    match (a, b) {
        (Some(a), Some(b)) => format!("{:.2}", (a[0] - b[0]).hypot(a[1] - b[1])),
        _ => "none".to_owned(),
    }
}

fn point(p: Position) -> [f32; 2] {
    [f32::from(p.x), f32::from(p.y)]
}

/// How long a locally halted point walk/run may still resume on server progress (ms).
const HALTED_MOVE_MAX_MS: u64 = 10_000;

/// A point move sent on the wire (`0x01` / `0x03`) whose local prediction stopped early on client-side
/// unit collision without stopping the server. Cleared on any real server stop, reassign, cast, death,
/// new move or timeout; resumed only when subsequent server updates show the server still advancing
/// toward `target`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HaltedMove {
    target: Position,
    run: bool,
    sent_ms: u64,
    stopped_at: Position,
    confirmed_at_stop: Option<Position>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Request {
    /// Where the player was when it was written (the last confirmed point).
    from: Position,
    /// Window point ID observed after a successful session write, for private diagnostics.
    written_point: crate::presentation::PointTrace,
    /// The drawn point when it was written (the path continues from there).
    start: [f32; 2],
    target: Position,
    /// The point written to the server on the wire (equals `target` unless local step-stop shortened the draw).
    sent_target: Position,
    run: bool,
    sent_ms: u64,
    path: RequestPath,
    confirmed: bool,
    /// The waypoints of the server's path from the request's start sub-tile to `target` (module note
    /// "Server route"), without `target`; empty: the straight line.
    route: Via,
    /// A skill travel (a Leap / Leap Attack flight, [`MovementLane::leap`], or a Whirlwind spin,
    /// [`MovementLane::whirlwind`]): its own ground speed ([`Request::speed`]), no run key.
    leap: bool,
    /// The skill travel's ground speed (subtiles per second); 0 for a walk or run.
    speed: f32,
    /// A server-moved skill travel, a Whirlwind spin or a Charge ([`MovementLane::skill_travel`]): a local
    /// 0x95 / 0x96 during it re-anchors on the server's point and glides the difference out (module notes "Whirlwind
    /// travel", "Charge travel").
    spin: bool,
    /// Effective base walk/run speed (subtiles/s) active when this segment was anchored; 0 when unset or skill travel.
    base_speed: f32,
    /// True when this request resumed from server-confirmed movement past a local unit-collision stop;
    /// client-side unit estimates must not immediately halt it again.
    server_resumed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RequestPath {
    Point,
    Unit,
    /// The estimated stop bounds the initial wait for a server sample.
    ConfirmedNpc,
}

/// The presentation-only path of the focus: from its anchor (the drawn point at a request, the server's point at a
/// confirmation; at `since_ms` of the session clock)
/// toward `to` at `speed` subtiles per second, stopping there.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PredictedPath {
    pub from: [f32; 2],
    pub since_ms: u64,
    pub to: [f32; 2],
    pub speed: f32,
    /// The drift blend (module note "Position corrections"): this offset is added at `since_ms` and falls to zero over `blend_ms`.
    pub blend: [f32; 2],
    pub blend_ms: u64,
    /// The server route's waypoints between `from` and `to` (module note "Server route"); empty: the
    /// straight line.
    pub via: Via,
    /// The path is walked in game frames
    /// ([`frame_walk`]) instead of continuously.
    pub frames: bool,
}

/// One game frame of the classic client and server (25 Hz).
const FRAME_MS: f64 = 40.;

/// The point after `frames` game frames on
/// `from` -> `points` at `step` sub-tiles per frame (linear inside a frame), and the frame count of the arrival
/// when the walk ends within them. Each frame steps toward the current waypoint. When both axis distances are at
/// most the larger velocity component, land on the waypoint and discard the remaining step.
/// Use 16.16 fixed point ([`frame_walk_table`]) or floating point direction with
/// [`frame_walk_exact`] when `D2R_DIRECTION_TABLE=0`.
fn frame_walk(from: [f32; 2], points: &[[f32; 2]], step: f32, frames: f64) -> ([f32; 2], Option<u32>) {
    if direction_table_on() {
        frame_walk_table(from, points, step, frames)
    } else {
        frame_walk_exact(from, points, step, frames)
    }
}

/// A server silence of this length with a ping unanswered prints `move: silence`.
const SILENCE_TRACE_MS: u64 = 1000;

fn direction_table_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_DIRECTION_TABLE").map_or(true, |v| v.trim() != "0"))
}

/// Fixed-point variant of [`frame_walk`]. Positions use 16.16 and each octant has 128 directions
/// in units of 1/4096. Select a direction by the
/// ratio of the axis distances ([`d2r_game::walk_step::direction`]); a frame's velocity is
/// `direction * (velocity * 0x400 >> 6) >> 12` per axis. `step` (sub-tiles per frame) is `velocity / 4096`, so the
/// scaled velocity is `step * 65536`. A drawn point is the fixed point position less the half sub-tile of a
/// centre, which does not change a difference.
fn frame_walk_table(from: [f32; 2], points: &[[f32; 2]], step: f32, frames: f64) -> ([f32; 2], Option<u32>) {
    const ONE: f64 = 65_536.;
    if !(step > 0.) || !step.is_finite() {
        return (from, None);
    }
    let fixed = |p: [f32; 2]| [(f64::from(p[0]) * ONE).round() as i64, (f64::from(p[1]) * ONE).round() as i64];
    let float = |p: [i64; 2]| [(p[0] as f64 / ONE) as f32, (p[1] as f64 / ONE) as f32];
    let scaled = (f64::from(step) * ONE).round() as i64;
    let points: Vec<[i64; 2]> = points.iter().map(|&p| fixed(p)).collect();
    let (mut at, mut index, mut done) = (fixed(from), 0usize, 0u32);
    // far above any valid path (`walk_step::walk_to` has the same bound)
    while done < 200_000 {
        while points.get(index) == Some(&at) {
            index += 1;
        }
        let Some(&p) = points.get(index) else { return (float(at), Some(done)) };
        let left = frames - f64::from(done);
        if left <= 0. {
            return (float(at), None);
        }
        let dir = d2r_game::walk_step::direction(at, p);
        let mut vel = [i64::from(dir[0]) * scaled >> 12, i64::from(dir[1]) * scaled >> 12];
        if vel == [0, 0] {
            return (float(at), None);
        }
        let delta = [p[0] - at[0], p[1] - at[1]];
        let largest = vel[0].abs().max(vel[1].abs());
        if delta[0].abs() <= largest && delta[1].abs() <= largest {
            vel = delta;
        }
        if left < 1. {
            return (float([at[0] + (vel[0] as f64 * left) as i64, at[1] + (vel[1] as f64 * left) as i64]), None);
        }
        at = [at[0] + vel[0], at[1] + vel[1]];
        done += 1;
    }
    (float(at), None)
}

/// [`frame_walk`] with floating-point direction (`D2R_DIRECTION_TABLE=0`).
fn frame_walk_exact(from: [f32; 2], points: &[[f32; 2]], step: f32, frames: f64) -> ([f32; 2], Option<u32>) {
    if !(step > 0.) || !step.is_finite() {
        return (from, None);
    }
    let (mut at, mut index, mut done) = (from, 0usize, 0u32);
    // far above any valid path (`walk_step::walk_to` has the same bound)
    while done < 200_000 {
        while points.get(index) == Some(&at) {
            index += 1;
        }
        let Some(&p) = points.get(index) else { return (at, Some(done)) };
        let left = frames - f64::from(done);
        if left <= 0. {
            return (at, None);
        }
        let (dx, dy) = (p[0] - at[0], p[1] - at[1]);
        let len = dx.hypot(dy);
        let (vx, vy) = (dx / len * step, dy / len * step);
        let largest = vx.abs().max(vy.abs());
        let next = if dx.abs() <= largest && dy.abs() <= largest { p } else { [at[0] + vx, at[1] + vy] };
        if left < 1. {
            let k = left as f32;
            return ([at[0] + (next[0] - at[0]) * k, at[1] + (next[1] - at[1]) * k], None);
        }
        at = next;
        done += 1;
    }
    (at, None)
}

/// The most waypoints a drawn route keeps. The source player path has at most 73 Toward steps or fewer
/// than `MAXPATHLEN` (78) A* points (`d2r_game::path`).
pub const VIA_MAX: usize = 80;

/// Waypoints of a drawn route (sub-tiles; a fixed array so the path stays `Copy`).
#[derive(Clone, Copy, PartialEq)]
pub struct Via {
    points: [[f32; 2]; VIA_MAX],
    len: u8,
}

impl Default for Via {
    fn default() -> Self {
        Self { points: [[0.; 2]; VIA_MAX], len: 0 }
    }
}

impl std::fmt::Debug for Via {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_list().entries(self.points()).finish()
    }
}

impl Via {
    /// None when there are more than [`VIA_MAX`] points.
    pub fn of(points: impl IntoIterator<Item = [f32; 2]>) -> Option<Self> {
        let mut via = Self::default();
        for p in points {
            *via.points.get_mut(usize::from(via.len))? = p;
            via.len += 1;
        }
        Some(via)
    }

    pub fn points(&self) -> &[[f32; 2]] {
        &self.points[..usize::from(self.len)]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// The waypoints still ahead of `at` on the polyline `start` -> these -> `end`: those after the segment nearest
    /// to `at` (a server point or a drawn point near the route).
    fn ahead_of(&self, start: [f32; 2], end: [f32; 2], at: [f32; 2]) -> Self {
        if self.is_empty() {
            return *self;
        }
        let line: Vec<[f32; 2]> = std::iter::once(start).chain(self.points().iter().copied()).chain(std::iter::once(end)).collect();
        let mut best = (f32::INFINITY, 0usize);
        for (i, w) in line.windows(2).enumerate() {
            let d = segment_distance(at, w[0], w[1]);
            // the later segment on a tie: a point on a waypoint is past it
            if d <= best.0 + 1e-4 {
                best = (d.min(best.0), i);
            }
        }
        Self::of(self.points()[best.1.min(self.points().len())..].iter().copied()).unwrap_or_default()
    }

    /// The length of `from` -> these -> `to`.
    fn length(&self, from: [f32; 2], to: [f32; 2]) -> f32 {
        let mut at = from;
        let mut total = 0.;
        for &p in self.points().iter().chain(std::iter::once(&to)) {
            total += (p[0] - at[0]).hypot(p[1] - at[1]);
            at = p;
        }
        total
    }
}

fn segment_distance(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l2 = dx * dx + dy * dy;
    let t = if l2 < f32::EPSILON { 0. } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l2).clamp(0., 1.) };
    (p[0] - a[0] - dx * t).hypot(p[1] - a[1] - dy * t)
}

impl PredictedPath {
    /// Lossless Debug tuple shared by the network and redraw trace.
    pub fn settlement_fields(self) -> ([f32; 2], u64, u64, [f32; 2], f32, [f32; 2]) {
        (self.to, self.since_ms, self.blend_ms, self.from, self.speed, self.blend)
    }

    /// The point at `now` without the drift blend.
    pub fn unblended(&self, now: u64) -> [f32; 2] {
        self.travel(now as f64)
    }

    pub fn at(&self, now_ms: f64) -> [f32; 2] {
        let base = self.travel(now_ms);
        if self.blend_ms == 0 {
            return base;
        }
        let k = 1. - ((now_ms - self.since_ms as f64).max(0.) / self.blend_ms as f64).min(1.) as f32;
        if k <= 0. {
            return base;
        }
        [base[0] + self.blend[0] * k, base[1] + self.blend[1] * k]
    }

    /// The point of the last whole game
    /// frame of a frame-law path. The classic unit stands on that point until the next frame moves it.
    fn frame_point(&self, now_ms: f64) -> Option<([f32; 2], f32)> {
        if !self.frames {
            return None;
        }
        let points: Vec<[f32; 2]> = self.via.points().iter().copied().chain(std::iter::once(self.to)).collect();
        let frames = ((now_ms - self.since_ms as f64).max(0.) / FRAME_MS).floor();
        let step = self.speed / 25.;
        Some((frame_walk(self.from, &points, step, frames).0, step))
    }

    fn travel(&self, now_ms: f64) -> [f32; 2] {
        if self.frames {
            let points: Vec<[f32; 2]> = self.via.points().iter().copied().chain(std::iter::once(self.to)).collect();
            let frames = (now_ms - self.since_ms as f64).max(0.) / FRAME_MS;
            return frame_walk(self.from, &points, self.speed / 25., frames).0;
        }
        if !self.via.is_empty() {
            let elapsed = (now_ms - self.since_ms as f64).max(0.) as f32 / 1000.;
            let mut left = self.speed * elapsed;
            let mut at = self.from;
            for &p in self.via.points().iter().chain(std::iter::once(&self.to)) {
                let d = (p[0] - at[0]).hypot(p[1] - at[1]);
                if left < d {
                    return [at[0] + (p[0] - at[0]) * left / d, at[1] + (p[1] - at[1]) * left / d];
                }
                left -= d;
                at = p;
            }
            return self.to;
        }
        let (dx, dy) = (self.to[0] - self.from[0], self.to[1] - self.from[1]);
        let distance = dx.hypot(dy);
        if distance < f32::EPSILON {
            return self.from;
        }
        let elapsed = (now_ms - self.since_ms as f64).max(0.) as f32 / 1000.;
        let travelled = (self.speed * elapsed).min(distance);
        [self.from[0] + dx * travelled / distance, self.from[1] + dy * travelled / distance]
    }
}

/// What the window draws of the lane (presentation only). It changes only with a request, a confirmation or the
/// life state, so it is in the publish key; the window evaluates the path per frame ([`Self::focus`]) on the
/// session clock (`session_start`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MovementView {
    /// The session clock's zero (the network side's `started`); None before the lane published.
    pub session_start: Option<std::time::Instant>,
    /// The last confirmed position (subtiles).
    pub confirmed: Option<[f32; 2]>,
    /// The placement that supplied the frame's movement input. Room streaming does not change it.
    pub placement_epoch: u64,
    /// Use the confirmed point for the camera and hero on a written ground detour.
    pub display_confirmed_ground: bool,
    pub ground_assignment: u64,
    pub ground_leg: Option<crate::presentation::GroundRouteOffer>,
    /// Attached to an already selected publication. The change key always has None.
    pub settlement_request: Option<SettlementRequest>,
    /// The presentation focus with no active path, including the parked endpoint of an expired request.
    pub resting: Option<[f32; 2]>,
    pub path: Option<PredictedPath>,
    /// The published path is the outgoing stride to an already-confirmed endpoint.
    pub finishing_stride: bool,
    pub moving: bool,
    pub running: bool,
    /// The mode and clip rate while the path travels (`locomotion`); None: no known velocity.
    pub travel: Option<locomotion::Motion>,
    /// The standing mode (Neutral / TownNeutral).
    pub standing: locomotion::Locomotion,
    pub life: LifeState,
    /// 0x41 would be written (`Dead` outside hardcore).
    pub can_resurrect: bool,
    /// Earliest session clock (ms) when `arrived()` may return true
    /// for an unconfirmed request that ended on a `WalkEnd::Stopped` step collision, so a held walk does not resend
    /// before the server reaches and centres on the stop cell.
    pub arrived_after_ms: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettlementRequest {
    pub target: Option<[f32; 2]>,
    pub path: Option<PredictedPath>,
}

/// `D2R_TEST_PING_MS=N` (at least 100) writes the 0x6D every N ms instead
/// of the classic 5 s, so a run's log shows the link's round trip beside each late server point.
fn test_ping_ms() -> Option<u64> {
    std::env::var("D2R_TEST_PING_MS").ok()?.trim().parse::<u64>().ok().map(|ms| ms.max(100))
}

/// The click of a standing hero starts where the hero is drawn (`D2R_STAND_ORIGIN=0`: at the server's
/// last point, as before the strict sync).
/// (module note "Sent route"); `D2R_SENT_ROUTE=0`: the path to
/// the click is drawn as before.
/// (module note "Frame steps"); `D2R_FRAME_LAW=0`: the drawn hero
/// moves continuously along its route as before.
fn frame_law_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_FRAME_LAW").map_or(true, |v| v.trim() != "0"))
}

/// `D2R_START_CELL=0` takes the floor of the
/// drawn point as the start sub-tile, as before.
fn start_cell_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_START_CELL").map_or(true, |v| v.trim() != "0"))
}

fn sent_route_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SENT_ROUTE").map_or(true, |v| v.trim() != "0"))
}

fn stand_origin_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_STAND_ORIGIN").map_or(true, |v| v.trim() != "0"))
}

/// Redirect a straight ray that clips a 1-subtile
/// doorway jamb onto the pass-through cell across the doorway, and wait half-RTT + 2 ticks before `arrived()`
/// commits a held resend after a `WalkEnd::Stopped` collision. `D2R_DOORWAY_CHOKE=0` disables both.
pub fn doorway_choke_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_DOORWAY_CHOKE").map_or(true, |v| v.trim() != "0"))
}

/// For passable objects (`HasCollision == 0`, e.g. all waypoints) on the fallback
/// `request_passable_object_move` path, write `toward` instead of `at` so server and client stop on the exact same cell.
fn passable_object_stop_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PASSABLE_OBJECT_STOP").map_or(true, |v| v.trim() != "0"))
}

impl MovementView {
    /// Where the click route of a standing hero starts (module note "Standing starts").
    pub fn standing_origin(&self) -> Option<[f32; 2]> {
        self.standing_origin_with(strict_on() && stand_origin_on())
    }

    fn standing_origin_with(&self, drawn: bool) -> Option<[f32; 2]> {
        if drawn && !self.display_confirmed_ground && self.path.is_none() { self.resting.or(self.confirmed) } else { self.confirmed }
    }

    /// The camera and hero focus at `now`: the path, else the resting position.
    pub fn focus(&self, now: std::time::Instant) -> Option<[f32; 2]> {
        if self.display_confirmed_ground {
            return self.confirmed;
        }
        match (self.path, self.session_start) {
            (Some(p), Some(start)) => Some(p.at(now.saturating_duration_since(start).as_secs_f64() * 1000.)),
            _ => self.resting.or(self.confirmed),
        }
    }

    /// A request still runs, but the drawn hero already stands at the end of its predicted path (the
    /// server's confirmation is still out). False without a predicted path.
    pub fn arrived(&self, now: std::time::Instant) -> bool {
        self.moving && match (self.path, self.session_start) {
            (Some(p), Some(start)) => {
                let elapsed = now.saturating_duration_since(start).as_secs_f64() * 1000.;
                if self.arrived_after_ms.is_some_and(|after| elapsed < after as f64) {
                    return false;
                }
                let at = p.at(elapsed);
                (at[0] - p.to[0]).hypot(at[1] - p.to[1]) <= 1e-3
            }
            _ => false,
        }
    }

    /// The mode and clip rate to draw at `now`: the travel mode until the predicted path arrives, else standing.
    pub fn locomotion_at(&self, now: std::time::Instant) -> (locomotion::Locomotion, f32) {
        let travelling = match (self.path, self.session_start) {
            (Some(p), Some(start)) => {
                let t = now.saturating_duration_since(start).as_secs_f64() * 1000.;
                let at = p.at(t);
                if self.moving && !self.finishing_stride {
                    (at[0] - p.to[0]).hypot(at[1] - p.to[1]) > 1e-3
                } else {
                    at != p.to
                }
            }
            _ => false,
        };
        match self.travel.filter(|_| travelling && self.life == LifeState::Alive) {
            Some(m) => (m.locomotion, m.rate),
            None => (self.standing, 1.),
        }
    }
}

/// Everything the lane needs to write this pass.
pub type Outgoing = Vec<MoveCommand>;

/// The classic answer to a local 0x95 / 0x96 (module note).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Sync {
    /// Within the tolerance: the drawn point stays.
    Keep,
    /// Beyond it, first time: 0x5F with the client's own point, the drawn point stays.
    Report(Position),
    /// Rebase on the server point.
    Rebase,
    /// Beyond it, no report; the drawn hero moves onto the server
    /// (a drift blend during travel, a rebase otherwise).
    Blend,
}

#[derive(Debug)]
pub struct MovementLane {
    velocities: Option<Velocities>,
    predict: bool,
    hardcore: bool,
    /// The last confirmed position and when it was seen.
    confirmed: Option<(Position, u64)>,
    /// The local display/input placement, independent of room and unit IDs.
    pub placement_epoch: u64,
    pub ground: super::ground_route::Receiver,
    /// Where the drawn path starts and when: the confirmed point at a confirmation, the drawn point at a request
    /// A held request continues from the drawn point.
    anchor: Option<([f32; 2], u64)>,
    request: Option<Request>,
    /// Holds across release, settlement and expiry until a replacement takes ownership.
    pub display_confirmed_ground: bool,
    pub life: LifeState,
    /// True once confirmed positive HP (`0x95` Vitals, `0x18`/`0x1D`/`0x1E`
    /// `stat::HP`, or `dynamic_life`) has been observed in the current act, so a lethal transition to `0` immediately enters
    /// `LifeState::Dying` on the same tick as the gold drop (`0x9C`) instead of waiting for a delayed `0x0D` Dead packet.
    seen_alive_life: bool,
    /// Corpse GUID -> owner GUID (0x8E / 0x74 link it, only 0x8E assign 0 unlinks it).
    pub corpses: HashMap<u32, u32>,
    pub heartbeat: Heartbeat,
    /// When each unanswered 0x6D was written; a 0x8F answers the oldest.
    ping_sent: std::collections::VecDeque<u64>,
    /// c2s.6d.send-accounting: the heartbeat before the last planned 0x6D (and whether the plan queued a trace time),
    /// until Play reports its write (`ping_written` / `ping_unwritten`).
    ping_planned: Option<(Heartbeat, bool)>,
    /// When the last server message of any kind was observed, for the `move: silence` line.
    last_event: Option<u64>,
    pub ended: bool,
    last_resync: Option<u64>,
    pub resyncs: u32,
    /// The classic 0x5F answer to a 0x95 / 0x96 beyond the tolerance (module note; `D2R_MOVE_SYNC=rebase` off).
    pub classic_sync: bool,
    /// A 0x5F waits for the next `tick`.
    pending_sync: Option<Position>,
    /// When the last 0x95 / 0x96 disagreed and was answered with 0x5F.
    sync_reported: Option<u64>,
    /// The `sync_reported` already counted as unanswered.
    unanswered_at: Option<u64>,
    pub syncs_sent: u32,
    /// 0x5F reports that no server point answered within the grace (`tick`).
    pub sync_fallbacks: u32,
    /// `D2R_MOVE_SYNC_FALLBACK=stale`: an unanswered 0x5F rebases on the last server point (module note).
    pub stale_fallback: bool,
    /// Walk verifies within the classic tolerance that kept the drawn path.
    pub verifies_tolerated: u32,
    /// Local 0x0D hits answered by the classic rule ([`LocalMessage`]).
    pub hits_kept: u32,
    /// The drift correction (module note "Position corrections", `D2R_MOVE_DRIFT=0` off).
    pub drift_correct: bool,
    drift: Option<Drift>,
    /// The travel target of the last written Whirlwind whose travel was not drawn (the server still spun
    /// or the drawn spin ran), and the server's Whirlwind state as last seen ([`Self::whirlwind_state`]).
    spin_kept: Option<Position>,
    spin_state: bool,
    /// Tolerated verifies whose drift was blended out.
    pub drift_blends: u32,
    pub sent_moves: u32,
    /// Point requests whose path the server's walk stops on before its last point (walk step stop).
    pub step_stops: u32,
    /// Straight-ray point requests redirected cleanly through a 1-cell doorway.
    pub doorway_chokes: u32,
    /// The active request ended on a `WalkEnd::Stopped` step collision (`MovementView::arrived` settle guard).
    step_stop_request: bool,
    /// The correction and rate lines (`D2R_MOVE_LOG=0` off; module note).
    pub log: bool,
    /// The lines written so far (tests read them; the lane also prints them when `log` is on).
    pub log_lines: Vec<String>,
    pub rate: RateWindow,
    last_request_ms: Option<u64>,
    /// The local class (`ClientWorld::hud.class`) and town state of this pass (`set_context`).
    class: Option<u8>,
    in_town: bool,
    /// The server's stamina is 0 (a run request then walks, `locomotion`).
    stamina_zero: bool,
    stats: locomotion::SpeedStats,
    /// Other players' last locomotion mode from their 0x0F / 0x10 (`locomotion::Locomotion::of_other`).
    pub others: HashMap<u32, locomotion::Locomotion>,
    /// The other player units for the world frame ([`others`]).
    pub players: others::OthersTracker,
    /// The window's plan collision (module note "Server route"), every pass; None: straight lines.
    pub planner: Option<d2r_game::click_path::WalkPlanner>,
    /// The server's objects stamped into `planner` ([`objects`]).
    pub objects: objects::ServerObjects,
    /// The server's other units a player's path may not touch ([`units`]).
    pub units: units::ServerUnits,
    /// The unit of the request being started ([`Self::request_unit_walk`]).
    unit_target: Option<UnitTarget>,
    /// The current request is a locally drawn walk to a monster-type unit; the approach owner's
    /// interaction is still queued ([`Self::approaching_npc`]).
    npc_walk: bool,
    /// Remember a unit walk to an NPC even after the menu opens. Expiry must not send 0x5F.
    /// The next request clears this flag.
    unit_walk_expiry: bool,
    /// Locally drawn walks to a unit that ended in range (log and tests).
    pub unit_walks: u32,
    /// Requests whose drawn route
    /// is the path to the sent point instead of the path to the click (log and tests).
    pub sent_routes: u32,
    /// A walk or run request is drawn in
    /// game frames (`D2R_FRAME_LAW=0` off).
    pub frame_law: bool,
    /// Drawn walks a written skill ended ([`Self::cast_stops_walk`]; log and tests).
    pub cast_stops: u32,
    /// Drawn walks a unit in the way ended ([`Self::live_step_stop`]; log and tests).
    pub live_stops: u32,
    /// The drawn path (its start time and point) and its last frame
    /// whose step was tested.
    live_checked: Option<(u64, [f32; 2], u64)>,
    /// The drawn point where a live step stop left the hero and the open
    /// sub-tile `a` before the blocked step, kept as the start sub-tile of the next request while standing there.
    live_stop_cell: Option<([f32; 2], [u16; 2])>,
    /// Sent point walk/run halted early by local unit collision while the server may still be running it.
    halted_move: Option<HaltedMove>,
    /// Local 0x0D walk orders taken ([`Self::walk_order`]; log and tests).
    pub walk_orders: u32,
    /// Object presses that wrote the last point of their own path ([`Self::request_object_move`];
    /// log and tests).
    pub object_walks: u32,
    /// The object this press already walked to as a unit and the hero's sub-tile at that walk's start
    /// ([`Self::object_rewalk_start`]).
    object_rewalk: Option<(u32, Option<[u16; 2]>)>,
    /// The asked point and gait of a point request
    /// drawn without a plan collision; `replan`: that request once the plan arrived, for the owner to ask again.
    planless: Option<(Position, bool)>,
    replan: Option<(Position, bool)>,
    /// The standing server units already reported on a wall of the plan collision
    /// ([`Self::unit_parity`]).
    parity_seen: std::collections::HashSet<(u32, [u16; 2])>,
    /// The window's plan collision as it last changed, and the placement epoch
    /// it arrived in.
    plan_base: Option<d2r_game::click_path::WalkPlanner>,
    plan_epoch: Option<u64>,
    /// The last free-line answer traced (the two units and the blocking sub-tile; trace on change).
    line_note: Option<([u16; 2], [u16; 2], Option<[i64; 2]>)>,
    /// Free-line tests that found the line blocked (log and tests).
    pub line_blocks: u32,
    /// Classic travel verifies (module note "Position corrections", `D2R_MOVE_CLASSIC=0` off).
    pub classic: bool,
    /// The drawn walk / run speed factor (module note "Position corrections"); 1 from a standing start.
    pub pace: f32,
    /// The strict classic local sync ([`strict_on`]).
    pub strict: bool,
    /// [`sync_blend_on`].
    pub sync_blend: bool,
}

impl MovementLane {
    pub fn new(velocities: Option<Velocities>, predict: bool, hardcore: bool) -> Self {
        Self {
            velocities,
            predict,
            hardcore,
            confirmed: None,
            placement_epoch: 0,
            ground: Default::default(),
            anchor: None,
            request: None,
            display_confirmed_ground: false,
            life: LifeState::Alive,
            seen_alive_life: false,
            corpses: HashMap::new(),
            heartbeat: {
                let mut heartbeat = Heartbeat::default();
                heartbeat.test_interval_ms = test_ping_ms();
                heartbeat
            },
            ping_sent: std::collections::VecDeque::new(),
            ping_planned: None,
            last_event: None,
            ended: false,
            last_resync: None,
            resyncs: 0,
            classic_sync: classic_sync(),
            pending_sync: None,
            sync_reported: None,
            unanswered_at: None,
            syncs_sent: 0,
            sync_fallbacks: 0,
            stale_fallback: stale_sync_fallback(),
            verifies_tolerated: 0,
            hits_kept: 0,
            drift_correct: drift_correct_on(),
            drift: None,
            spin_kept: None,
            spin_state: false,
            drift_blends: 0,
            sent_moves: 0,
            step_stops: 0,
            doorway_chokes: 0,
            step_stop_request: false,
            log: move_log_on(),
            log_lines: Vec::new(),
            rate: RateWindow::default(),
            last_request_ms: None,
            class: None,
            in_town: false,
            stamina_zero: false,
            stats: locomotion::SpeedStats::default(),
            others: HashMap::new(),
            players: Default::default(),
            planner: None,
            objects: Default::default(),
            units: Default::default(),
            unit_target: None,
            npc_walk: false,
            unit_walk_expiry: false,
            unit_walks: 0,
            sent_routes: 0,
            frame_law: frame_law_on(),
            cast_stops: 0,
            live_stops: 0,
            live_checked: None,
            live_stop_cell: None,
            halted_move: None,
            walk_orders: 0,
            object_walks: 0,
            object_rewalk: None,
            planless: None,
            parity_seen: std::collections::HashSet::new(),
            plan_base: None,
            plan_epoch: None,
            replan: None,
            line_note: None,
            line_blocks: 0,
            classic: classic_travel_on(),
            pace: 1.,
            strict: strict_on(),
            sync_blend: sync_blend_on(),
        }
    }

    /// The installed velocities, `D2R_MOVE_PREDICT` and the game's hardcore flag.
    pub fn from_env(hardcore: bool) -> Self {
        let predict = std::env::var("D2R_MOVE_PREDICT").map_or(true, |v| v != "0");
        let mut lane = Self::new(Velocities::load(), predict, hardcore);
        lane.objects = objects::ServerObjects::from_env();
        lane.units = units::ServerUnits::from_env();
        lane
    }

    /// The window's plan collision with the server's objects stamped ([`objects`]), every pass
    /// before the requests. The server's route and the click path are planned on it.
    pub fn set_plan_collision(&mut self, base: Option<d2r_game::click_path::WalkPlanner>, now: u64) {
        let had = self.planner.is_some();
        // The placement this plan arrived in
        match (&base, &self.plan_base) {
            (Some(new), Some(old)) if new.same(old) => {}
            (None, None) => {}
            _ => {
                self.plan_epoch = base.is_some().then_some(self.placement_epoch);
                self.plan_base = base.clone();
            }
        }
        self.planner = self.objects.planner(base, now);
        if !had && self.planner.is_some() {
            self.replan = self.planless.take().filter(|_| self.request.is_some() && replan_on());
        }
    }

    /// The point request that was drawn without a plan
    /// collision and is still in flight now that the plan arrived: the owner asks it again (`play.rs` hook).
    pub fn take_replan(&mut self) -> Option<(Position, bool)> {
        self.replan.take().filter(|_| self.request.is_some())
    }

    /// A server unit that stands on a sub-tile the plan collision has walled
    /// (bit 0x0001). The server's units walk on the server's collision, so each line is a place where the client
    /// grid is closed and the server's is open. Only on a plan that arrived in the current placement: after a
    /// travel the units can arrive before their collision grid. Check each unit and point once.
    pub fn unit_parity(&mut self, now: u64) {
        const WALL: u16 = 0x0001;
        if !move_trace_on() || self.plan_epoch != Some(self.placement_epoch) {
            return;
        }
        let Some(p) = self.planner.as_ref() else { return };
        if self.parity_seen.len() > 4096 {
            self.parity_seen.clear();
        }
        for (id, at) in self.units.standing() {
            let cell = [i64::from(at[0]) - p.origin[0], i64::from(at[1]) - p.origin[1]];
            if p.grid.bits(cell[0], cell[1]).is_some_and(|bits| bits & WALL != 0) && self.parity_seen.insert((id, at)) {
                let bits = p.grid.bits(cell[0], cell[1]).unwrap_or(0);
                eprintln!("move: unit grid mismatch {now}: the server's unit {id} stands on ({}, {}), walled in the client grid (bits {bits:#06x})", at[0], at[1]);
            }
        }
    }

    /// The local class and the town state, every pass before the requests and the tick.
    /// The town state of this pass (`set_context`).
    pub fn in_town(&self) -> bool {
        self.in_town
    }

    pub fn set_context(&mut self, class: Option<u8>, in_town: bool) {
        self.class = class;
        self.in_town = in_town;
    }

    /// The confirmed stamina state and movement stats (`locomotion::SpeedStats::of`), every pass.
    pub fn set_body(&mut self, stamina_zero: bool, stats: locomotion::SpeedStats) {
        self.stamina_zero = stamina_zero;
        self.stats = stats;
    }

    /// Update stamina and movement stats and immediately re-anchor any active walk/run segment at `now`
    /// so speed transitions (such as stamina exhaustion or chill) continue smoothly without snapping.
    pub fn set_body_at(&mut self, stamina_zero: bool, stats: locomotion::SpeedStats, now: u64) {
        self.stamina_zero = stamina_zero;
        self.stats = stats;
        self.refresh_travel_speed(now);
        self.refresh_finishing_gait(now);
    }

    /// The speed stats of the other player units (`others::OthersTracker::set_item_speeds`); `speed(unit id, class)`
    /// are the unit's item and state stat totals and weapon speed (`others::unit_speed`), `revisions` the items
    /// and the other units' states revisions.
    pub fn set_other_item_speeds(&mut self, revisions: (u64, u64), speed: &dyn Fn(u32, u8) -> others::ItemSpeed, now: u64) {
        let velocities = &self.velocities;
        self.players.set_item_speeds(revisions, speed, &|class| velocities.as_ref()?.class(class), now);
    }

    /// The mode and speed of a move (`run` as asked) now.
    pub fn motion(&self, moving: bool, run: bool) -> Option<locomotion::Motion> {
        let mode = locomotion::Locomotion::choose(moving, run, self.in_town, self.stamina_zero);
        locomotion::Motion::of(mode, self.velocities.as_ref()?.class(self.class?)?, self.stats)
    }

    fn refuse(&self, player: Option<u32>, position: Option<Position>) -> Result<(u32, Position), Refusal> {
        if self.ended {
            return Err(Refusal::Ended);
        }
        let player = player.ok_or(Refusal::NoPlayer)?;
        let position = position.ok_or(Refusal::NoPosition)?;
        if self.life != LifeState::Alive {
            return Err(Refusal::NotAlive(self.life));
        }
        Ok((player, position))
    }

    /// A walk or run to `target`: the command to write (module note).
    pub fn request_move(&mut self, target: Position, run: bool, player: Option<u32>, position: Option<Position>, now: u64) -> Result<MoveCommand, Refusal> {
        let asked = target;
        let target = self.start_point_request(target, run, player, position, now, RequestPath::Point)?;
        self.planless = (self.strict && self.planner.is_none()).then_some((asked, run));
        if self.planless.is_some() && move_trace_on() {
            eprintln!("move: trace {now} no plan collision yet: the request to ({}, {}) is drawn straight to ({}, {})", asked.x, asked.y, target.x, target.y);
        }
        Ok(if run { MoveCommand::Run(target) } else { MoveCommand::Walk(target) })
    }

    pub fn note_point_write(&mut self, id: std::num::NonZeroU64) {
        if let Some(request) = self.request.as_mut() {
            request.written_point = Some(id);
        }
    }

    fn trace_replaced_point(&self, now: u64, next: RequestPath, target: Option<Position>) {
        if let Some(request) = self.request && let Some(id) = request.written_point {
            eprintln!("move: point id={id} request-replaced ms={now} previous={:?} next_path={next:?} next_target={target:?}", request.target);
        }
    }

    fn start_point_request(&mut self, target: Position, run: bool, player: Option<u32>, position: Option<Position>, now: u64, path: RequestPath) -> Result<Position, Refusal> {
        self.ground.accepted = None;
        let (_, from) = self.refuse(player, position)?;
        if self.travel_holds_walk(now) {
            return Err(Refusal::SkillTravel);
        }
        self.npc_walk = false;
        self.unit_walk_expiry = false;
        self.halted_move = None;
        self.rebase(from, now);
        let start = if path == RequestPath::ConfirmedNpc {
            // A point report from the previous prediction must not steer the new NPC approach.
            self.pending_sync = None;
            self.sync_reported = None;
            let confirmed = point(from);
            let finishing = self.finishing_gait().is_some_and(|(p, _)| p.to == confirmed && p.at(now as f64) != p.to);
            if self.display_confirmed_ground || !finishing {
                self.anchor = Some((confirmed, now));
                self.drift = None;
            }
            confirmed
        } else {
            let start = self.request_focus(now).unwrap_or(point(from));
            self.anchor = Some((self.predicted(now).unwrap_or(start), now));
            self.drift = None;
            start
        };
        self.display_confirmed_ground = false;
        self.step_stop_request = false;
        let asked = target;
        // An old confirmed point says nothing about where the server is now
        let stale = self.strict && self.request.is_some() && self.confirmed.is_some_and(|(_, t)| now.saturating_sub(t) > RANGE_FRESH_MS);
        let reference = if stale { Position { x: start[0].round().clamp(0., 65_535.) as u16, y: start[1].round().clamp(0., 65_535.) as u16 } } else { from };
        let target = if range_from_drawn() { server_range_target(start, reference, target, self.verify_tolerance()) } else { movement::clamp_target(from, target) };
        // `sent` is the path's last point, `target` where the server's player stops on it
        let (sent, target, route) = if path == RequestPath::Point { self.server_route(from, start, target, run, now) } else { (target, target, Via::default()) };
        if path == RequestPath::Point && move_trace_on() {
            let stops = if sent == target { String::new() } else { format!(" stops at {}", at_text(target)) };
            let velocity = self.motion(true, run).map_or(0, |m| m.path_velocity);
            eprintln!("move: trace {now} point request run {run}: server {} drawn {}, requested {} sent {}{stops}, path velocity {velocity}", at_text(from), xy(Some(start)), at_text(asked), at_text(sent));
        }
        self.trace_replaced_point(now, path, Some(target));
        if self.request.is_none() {
            self.pace = 1.;
        }
        // A request to the hero's own sub-tile has nothing to confirm
        let nil = self.strict && path == RequestPath::Point && (f32::from(target.x) - start[0]).hypot(f32::from(target.y) - start[1]) < 1.;
        // Unless it replaces a request
        // that ended on this sub-tile with no server point: that end is still to confirm, by its own deadline
        let carried = self.request.filter(|r| nil && own_keeps_on() && !r.confirmed && r.path == RequestPath::Point && !r.leap && !r.spin && r.target == target)
            .map(|r| r.sent_ms + self.travel_ms(&r));
        if let (Some(end), true) = (carried, move_trace_on()) {
            eprintln!("move: trace {now} the request to the own sub-tile {} keeps the unconfirmed end of {end} ms", at_text(target));
        }
        // A live step stop kept `drawn` without backing up onto `a`'s centre; a no-step click from it
        // keeps standing at `drawn` too instead of walking backwards onto `a`.
        let live_no_step = path == RequestPath::Point && route.is_empty()
            && self.live_stop_cell.is_some_and(|(at, c)| at == start && Position { x: c[0], y: c[1] } == target);
        if live_no_step {
            self.request = None;
        } else {
            self.live_stop_cell = None;
            let base_speed = self.speed(run).unwrap_or(0.);
            self.request = Some(Request { from, start, target, sent_target: sent, run, sent_ms: carried.unwrap_or(now), path, confirmed: nil && carried.is_none(), written_point: None, route, leap: false, speed: 0., spin: false, base_speed, server_resumed: false });
        }
        self.sent_moves += 1;
        self.counted_request(now);
        Ok(sent)
    }

    /// A walk or run to a unit (0x02 / 0x04).
    pub fn request_move_to_unit(&mut self, unit_type: u32, unit_id: u32, run: bool, player: Option<u32>, position: Option<Position>, now: u64) -> Result<MoveCommand, Refusal> {
        self.ground.accepted = None;
        let (_, from) = self.refuse(player, position)?;
        if self.travel_holds_walk(now) {
            return Err(Refusal::SkillTravel);
        }
        // A living monster the lane knows is walked to locally
        if self.strict && unit_walk_on() && unit_type == super::approach_core::UNIT_MONSTER && self.planner.is_some()
            && let Some((at, size)) = self.units.find(unit_id, now)
        {
            let at = Position { x: at[0], y: at[1] };
            self.unit_target = Some(UnitTarget { presence: Some(unit_id), at, size, own: None });
            let started = self.start_point_request(at, run, player, position, now, RequestPath::Point);
            self.unit_target = None;
            started?;
            return Ok(if run { MoveCommand::RunToUnit { unit_type, unit_id } } else { MoveCommand::WalkToUnit { unit_type, unit_id } });
        }
        self.npc_walk = false;
        self.unit_walk_expiry = false;
        self.halted_move = None;
        self.rebase(from, now);
        self.anchor = Some((point(from), now));
        self.display_confirmed_ground = false;
        self.trace_replaced_point(now, RequestPath::Unit, None);
        self.request = Some(Request { from, start: point(from), target: from, sent_target: from, run, sent_ms: now, path: RequestPath::Unit, confirmed: false, written_point: None, route: Via::default(), leap: false, speed: 0., spin: false, base_speed: 0., server_resumed: false });
        self.sent_moves += 1;
        self.counted_request(now);
        Ok(if run { MoveCommand::RunToUnit { unit_type, unit_id } } else { MoveCommand::WalkToUnit { unit_type, unit_id } })
    }

    /// A walk or run to an interactable unit (0x02 / 0x04). For town NPCs, `toward` estimates
    /// the initial confirmation deadline. The display follows confirmed positions.
    pub fn request_approach(&mut self, unit_type: u32, unit_id: u32, toward: Position, run: bool, player: Option<u32>, position: Option<Position>, now: u64) -> Result<MoveCommand, Refusal> {
        let path = if unit_type == super::approach_core::UNIT_MONSTER { RequestPath::ConfirmedNpc } else { RequestPath::Point };
        self.start_point_request(toward, run, player, position, now, path)?;
        Ok(if run { MoveCommand::RunToUnit { unit_type, unit_id } } else { MoveCommand::WalkToUnit { unit_type, unit_id } })
    }

    /// A walk or run to the unit `unit` (0x02 / 0x04) drawn locally: the
    /// server's path to the unit's sub-tile, walked until the unit is in range. `toward` is the caller's estimate
    /// for [`Self::request_approach`], which takes the request without the strict sync, without a plan
    /// collision or with `D2R_UNIT_WALK=0`.
    #[allow(clippy::too_many_arguments)]
    pub fn request_unit_walk(&mut self, unit_type: u32, unit_id: u32, unit: UnitTarget, toward: Position, run: bool, player: Option<u32>, position: Option<Position>, now: u64) -> Result<MoveCommand, Refusal> {
        if !(self.strict && unit_walk_on()) || self.planner.is_none() {
            return self.request_approach(unit_type, unit_id, toward, run, player, position, now);
        }
        self.unit_target = Some(unit);
        let started = self.start_point_request(unit.at, run, player, position, now, RequestPath::Point);
        self.unit_target = None;
        started?;
        self.npc_walk = unit_type == super::approach_core::UNIT_MONSTER;
        self.unit_walk_expiry = self.npc_walk;
        Ok(if run { MoveCommand::RunToUnit { unit_type, unit_id } } else { MoveCommand::WalkToUnit { unit_type, unit_id } })
    }

    /// A walk or run to the monster `unit_id` standing on `unit.at`
    /// (0x02 / 0x04), drawn locally like [`Self::request_unit_walk`] with no interaction queued in the approach
    /// owner. Without the strict sync, without a plan collision or with `D2R_UNIT_WALK=0` it is the request of
    /// [`Self::request_move_to_unit`].
    pub fn request_melee_walk(&mut self, unit_id: u32, unit: UnitTarget, run: bool, player: Option<u32>, position: Option<Position>, now: u64) -> Result<MoveCommand, Refusal> {
        let unit_type = super::approach_core::UNIT_MONSTER;
        if !(self.strict && unit_walk_on()) || self.planner.is_none() {
            return self.request_move_to_unit(unit_type, unit_id, run, player, position, now);
        }
        self.unit_target = Some(unit);
        let started = self.start_point_request(unit.at, run, player, position, now, RequestPath::Point);
        self.unit_target = None;
        started?;
        Ok(if run { MoveCommand::RunToUnit { unit_type, unit_id } } else { MoveCommand::WalkToUnit { unit_type, unit_id } })
    }

    /// A skill command was written while a plain walk or run
    /// is drawn: the walk ends at the drawn point, as a hit that interrupts ends it ([`LocalMessage::Stop`]). A skill
    /// travel (a spin, a Charge, a leap) is not a walk and stays. Returns whether a walk ended.
    pub fn cast_stops_walk(&mut self, now: u64) -> bool {
        if !self.strict || !cast_stops_walk_on() {
            return false;
        }
        let Some(r) = self.request.filter(|r| !r.leap && !r.spin && r.speed == 0.) else { return false };
        let Some(drawn) = self.stride_position(now) else { return false };
        self.ground.retire_assignment();
        self.request = None;
        self.halted_move = None;
        self.drift = None;
        self.anchor = Some((drawn, now));
        self.npc_walk = false;
        self.unit_walk_expiry = false;
        self.cast_stops += 1;
        if move_trace_on() {
            eprintln!("move: trace {now} skill start: the walk to {} ends at the drawn point {}", at_text(r.target), xy(Some(drawn)));
        }
        true
    }

    /// The server's point of the local hero, when one came after `since`.
    pub fn confirmed_after(&self, since: u64) -> Option<Position> {
        self.confirmed.filter(|&(_, at)| at > since).map(|(p, _)| p)
    }

    /// The last heartbeat round trip (ms; 0 before the first).
    pub fn round_trip(&self) -> u64 {
        self.heartbeat.last_round_trip_ms.unwrap_or(0)
    }

    /// The last measured heartbeat round trip in ms, or `None` before the first pong.
    pub fn round_trip_ms(&self) -> Option<u32> {
        self.heartbeat.last_round_trip_ms.map(|ms| ms.min(u32::MAX as u64) as u32)
    }

    /// The range of a queued interaction is tested at the drawn hero ([`Self::request_unit_walk`];
    /// the classic client tests its own unit).
    pub fn unit_walk_drawn(&self) -> bool {
        self.npc_walk
    }

    pub fn approaching_npc(&self) -> bool {
        self.npc_walk || self.request.is_some_and(|r| r.path == RequestPath::ConfirmedNpc)
    }

    pub fn end_npc_approach(&mut self) {
        // A locally drawn walk goes on to its end
        if self.request.is_some_and(|r| r.path == RequestPath::ConfirmedNpc) {
            self.request = None;
        }
        self.npc_walk = false;
    }

    /// A walk or run to an object. The command goes to
    /// the object's subtile (0x01 / 0x03, the server's path stops at the object's
    /// collision), the drawn path ends at `toward`, the first subtile in range (the drawn path has no collision, so it
    /// must not walk onto a waypoint pad's centre).
    ///
    /// When the plan collision has the object, the request is the
    /// classic client's: the path to the object's sub-tile, drawn, and its last point written.
    pub fn request_object_move(&mut self, at: Position, toward: Position, run: bool, player: Option<u32>, position: Option<Position>, now: u64) -> Result<MoveCommand, Refusal> {
        self.request_passable_object_move(at, toward, false, run, player, position, now)
    }

    /// [`Self::request_object_move`] with `passable` (`HasCollision == 0` in
    /// `objects.txt`, e.g. all 16 waypoint classes). When `passable` is true and `D2R_PASSABLE_OBJECT_STOP` is
    /// not `0`, sends `Run(toward)` / `Walk(toward)` matching the drawn stop point `toward` so the server does not
    /// walk 2-3 sub-tiles past `toward` onto `at` before `0x13` arrives.
    #[allow(clippy::too_many_arguments)]
    pub fn request_passable_object_move(&mut self, at: Position, toward: Position, passable: bool, run: bool, player: Option<u32>, position: Option<Position>, now: u64) -> Result<MoveCommand, Refusal> {
        self.object_rewalk = None;
        self.line_note = None;
        if self.object_path(at, player, position, now) {
            self.object_walks += 1;
            return self.request_move(at, run, player, position, now);
        }
        let sent = self.request_move(toward, run, player, position, now)?;
        if passable && self.strict && passable_object_stop_on() {
            return Ok(sent);
        }
        let r = self.request.expect("request_move set the request");
        let target = if range_from_drawn() { server_range_target(r.start, r.from, at, self.verify_tolerance()) } else { movement::clamp_target(r.from, at) };
        Ok(if run { MoveCommand::Run(target) } else { MoveCommand::Walk(target) })
    }

    /// A press on an object out of range writes the interaction at once and
    /// draws the server's own run to the object. True under the strict sync with a plan collision;
    /// `D2R_OBJECT_PRESS=0` keeps the classic order (the move, then the interaction in range).
    pub fn object_press_on(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.strict && unit_walk_on() && self.planner.is_some() && *ON.get_or_init(|| std::env::var("D2R_OBJECT_PRESS").map_or(true, |v| v.trim() != "0"))
    }

    /// [`Self::object_press_on`] for a level warp, and the walk to a
    /// warp whose move ended out of range. `D2R_WARP_PRESS=0` keeps the classic order (0x04, then 0x13 at the end).
    pub fn warp_press_on(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.strict && unit_walk_on() && self.planner.is_some() && *ON.get_or_init(|| std::env::var("D2R_WARP_PRESS").map_or(true, |v| v.trim() != "0"))
    }

    /// The lane's side of [`Self::object_press_on`] in words.
    pub fn press_state(&self) -> String {
        format!("strict sync {}, unit walk {}, plan collision {}", self.strict, unit_walk_on(), if self.planner.is_some() { "joined" } else { "none" })
    }

    /// A new press: the first move of it that ends out of range is followed
    /// by a walk to the unit again ([`Self::object_rewalk_start`]).
    pub fn unit_rewalk_reset(&mut self) {
        self.object_rewalk = None;
    }

    /// The blocking footprint of the object `id` (its sub-tile, objects.txt size and collision mask);
    /// None for an object without one, or one the lane does not know.
    pub fn object_own(&mut self, id: u32) -> Option<([u16; 2], [u32; 2], u16)> {
        self.objects.own_collision(id).flatten()
    }

    /// True when the lane knows object `id` from `objects.txt` and its current
    /// mode has `HasCollision == 0` (passable, such as every waypoint).
    pub fn object_is_passable(&mut self, id: u32) -> bool {
        matches!(self.objects.own_collision(id), Some(None))
    }

    /// The predicted travel time (ms) and the last point of the request
    /// that is drawn now.
    pub fn request_end(&self) -> Option<(u64, Position)> {
        self.request.as_ref().map(|r| (self.travel_ms(r), r.target))
    }

    /// The play time (ms) the request drawn now arrives on its end.
    pub fn arrival_ms(&self) -> Option<u64> {
        self.request.as_ref().map(|r| r.sent_ms + self.travel_ms(r))
    }

    /// The request drawn now ends on the drawn point (nothing was written
    /// for it).
    pub fn drop_request(&mut self, now: u64) {
        self.halted_move = None;
        let Some(drawn) = self.stride_position(now) else { return };
        if self.request.take().is_some() {
            self.ground.retire_assignment();
            self.drift = None;
            self.anchor = Some((drawn, now));
            self.npc_walk = false;
            self.unit_walk_expiry = false;
        }
    }

    /// Every pass, the frame steps of the
    /// drawn walk or run since the last pass. A step into a sub-tile that a unit's presence of this pass closes ends
    /// the request on the centre of the hero's sub-tile. True when the walk ended.
    pub(super) fn live_step_stop(&mut self, now: u64) -> bool {
        if !self.strict || !live_step_stop_on() || self.life != LifeState::Alive {
            return false;
        }
        let Some(r) = self.request.filter(|r| r.path == RequestPath::Point && !r.leap && !r.spin && r.speed == 0. && !r.server_resumed) else {
            self.live_checked = None;
            return false;
        };
        let (Some(path), Some(planner)) = (self.request_path().filter(|p| p.frames), self.planner.as_ref()) else { return false };
        let frame = ((now as f64 - path.since_ms as f64).max(0.) / FRAME_MS).floor() as u64;
        let first = match self.live_checked {
            Some((since, from, done)) if since == path.since_ms && from == path.from => done + 1,
            _ => 0,
        }
        .max(frame.saturating_sub(LIVE_STEP_FRAMES));
        if first > frame {
            return false;
        }
        self.live_checked = Some((path.since_ms, path.from, frame));
        let all = self.units.presence_without(now, self.unit_target.and_then(|u| u.presence));
        if all.is_empty() {
            return false;
        }
        let points: Vec<[f32; 2]> = path.via.points().iter().copied().chain(std::iter::once(path.to)).collect();
        let step = path.speed / 25.;
        let cell = |p: [f32; 2]| [p[0].round().clamp(0., 65_535.) as u16, p[1].round().clamp(0., 65_535.) as u16];
        // the player's pattern on `c` touches the unit's presence
        let touches = |c: [u16; 2], (at, big): ([u16; 2], bool)| (i32::from(at[0]) - i32::from(c[0])).abs() + (i32::from(at[1]) - i32::from(c[1])).abs() <= if big { 2 } else { 1 };
        let mut stop = None;
        for j in first..=frame {
            let a = cell(frame_walk(path.from, &points, step, j as f64).0);
            let b = cell(frame_walk(path.from, &points, step, (j + 1) as f64).0);
            if a == b {
                continue;
            }
            // a unit the estimate puts on the hero's own pattern is a wrong estimate of one of the two points
            let units: Vec<([u16; 2], bool)> = all.iter().copied().filter(|&u| !touches(a, u)).collect();
            let Some(by) = units.iter().copied().find(|&u| touches(b, u)) else { continue };
            // the unit closes it: the plan collision alone leaves the sub-tile open
            if planner.server_path_units(b, b, WALK_PATH_MASK, &units).is_none() && planner.server_path_units(b, b, WALK_PATH_MASK, &[]).is_some() {
                stop = Some((a, b, by.0));
                break;
            }
        }
        let Some((a, b, by)) = stop else { return false };
        let Some(drawn) = self.stride_position(now) else { return false };
        self.ground.retire_assignment();
        self.request = None;
        self.npc_walk = false;
        self.unit_walk_expiry = false;
        self.anchor = Some((drawn, now));
        self.drift = None;
        self.live_checked = None;
        self.live_stop_cell = Some((drawn, a));
        let stopped_at = Position { x: drawn[0].round().clamp(0., 65_535.) as u16, y: drawn[1].round().clamp(0., 65_535.) as u16 };
        self.halted_move = (stopped_at != r.sent_target).then_some(HaltedMove {
            target: r.sent_target,
            run: r.run,
            sent_ms: r.sent_ms,
            stopped_at,
            confirmed_at_stop: self.confirmed.map(|(p, _)| p),
        });
        self.live_stops += 1;
        if move_trace_on() {
            let server = self.confirmed.map(|(p, _)| p).map_or("none".to_owned(), at_text);
            eprintln!("move: trace {now} live step stop: the unit on {by:?} closes the step from {a:?} to {b:?} of the walk to {}; the hero stands at {} (cell {a:?}), server {server}", at_text(r.target), xy(Some(drawn)));
        }
        true
    }

    /// The server orders the local hero to walk
    /// (`run`: run) to `target`. The hero walks there when the client's path from the drawn hero reaches the point,
    /// else it stands where it is drawn. Nothing is written, and the point is not the server's position.
    fn walk_order(&mut self, target: Position, run: bool, now: u64) {
        self.walk_orders += 1;
        let message = if run { MESSAGE_RUN_TO_POINT } else { MESSAGE_WALK_TO_POINT };
        let Some(drawn) = self.stride_position(now).filter(|_| self.life == LifeState::Alive && self.predict) else {
            self.write_log(format!("move: classic {now} 0x0D walk order (message {message:#04x}) to {}: no drawn hero", at_text(target)));
            return;
        };
        let goal = [target.x, target.y];
        let found = self.planner.as_ref().and_then(|planner| {
            let cell = self.start_cell(drawn, WALK_PATH_MASK, now);
            let mut units = self.units.presence(now);
            units.retain(|&(at, big)| (i32::from(at[0]) - i32::from(cell[0])).abs() + (i32::from(at[1]) - i32::from(cell[1])).abs() > if big { 2 } else { 1 });
            let path = planner.server_path_units(cell, goal, WALK_PATH_MASK, &units)?;
            let (last, before) = path.points.split_last()?;
            let route = Via::of(before.iter().map(|&[x, y]| [f32::from(x), f32::from(y)])).filter(|_| *last == goal)?;
            Some((Position { x: cell[0], y: cell[1] }, route))
        });
        self.ground.retire_assignment();
        self.drift = None;
        self.anchor = Some((drawn, now));
        self.npc_walk = false;
        self.unit_walk_expiry = false;
        self.live_stop_cell = None;
        self.halted_move = None;
        // nothing is sent and nothing is awaited (`confirmed`)
        let base_speed = self.speed(run).unwrap_or(0.);
        self.request = found.map(|(from, route)| Request {
            from, written_point: None, start: drawn, target, sent_target: target, run, sent_ms: now,
            path: RequestPath::Point, confirmed: true, route, leap: false, speed: 0., spin: false, base_speed, server_resumed: false,
        });
        let how = if self.request.is_some() { "the hero walks there" } else { "no path from the drawn hero, it stands" };
        self.write_log(format!("move: classic {now} 0x0D walk order (message {message:#04x}) to {}: drawn {}, {how}", at_text(target), xy(Some(drawn))));
    }

    /// The move of a press on the object `id` ended out of its range.
    /// True under the strict sync with a plan collision, for the first such end of a press and then whenever the
    /// hero stands on another sub-tile `hero` than at the last one: the caller then writes the walk to the object
    /// as a unit ([`Self::request_unit_walk`]) before the interaction.
    pub fn object_rewalk_start(&mut self, id: u32, hero: Option<[u16; 2]>) -> bool {
        if !(self.strict && object_walk_on() && unit_walk_on()) || self.planner.is_none() {
            return false;
        }
        if self.object_rewalk.is_some_and(|(last, from)| last == id && (from == hero || hero.is_none())) {
            return false;
        }
        self.object_rewalk = Some((id, hero));
        true
    }

    /// The first act sub-tile that blocks the line (mask 0x804) between the
    /// hero on `hero` and a target of width `size` on `unit`. None means clear or unknown. With `from_unit`, the
    /// line is walked from the unit to the hero (the classic press on a town NPC). `own`: the collision of the
    /// target taken out for the test ([`Self::object_line_hit`]).
    pub fn line_hit(&self, hero: [u16; 2], unit: [u16; 2], size: i32, from_unit: bool, own: Option<([u16; 2], [u32; 2], u16)>) -> Option<[i64; 2]> {
        if !free_line_on() {
            return None;
        }
        let planner = self.planner.as_ref()?;
        if from_unit { planner.units_line_hit(unit, size, hero, PLAYER_SIZE_X, own) } else { planner.units_line_hit(hero, PLAYER_SIZE_X, unit, size, own) }
    }

    /// [`Self::line_hit`] to the object `id` on `at`, without the
    /// object's own blocking footprint when its collision mask meets the line mask.
    pub fn object_line_hit(&mut self, hero: [u16; 2], at: [u16; 2], size: i32, id: u32) -> Option<[i64; 2]> {
        let own = self.objects.own_collision(id)?.filter(|own| own.2 & d2r_game::free_line::LINE_MASK != 0);
        self.line_hit(hero, at, size, false, own)
    }

    /// Counts and traces an answer of the two tests above when it changed.
    pub fn line_note(&mut self, hero: [u16; 2], unit: [u16; 2], what: &dyn std::fmt::Debug, hit: Option<[i64; 2]>, now: u64) {
        let note = Some((hero, unit, hit));
        if self.line_note == note {
            return;
        }
        let was_blocked = self.line_note.is_some_and(|n| n.2.is_some());
        self.line_note = note;
        match hit {
            Some(cell) => {
                self.line_blocks += 1;
                eprintln!("move: free line {now} ms: hero {hero:?} to {what:?} on {unit:?}: blocked on sub-tile {cell:?} (mask 0x804), taken as out of range");
            }
            None if was_blocked && move_trace_on() => eprintln!("move: trace {now} free line: hero {hero:?} to {what:?} on {unit:?}: free"),
            None => {}
        }
    }

    /// The sub-tiles a path of the hero drawn
    /// at `start` can start on, the best first. A drawn point `c` is the centre of the sub-tile `c`, so the hero's
    /// sub-tile is the rounded point. On a frame-law path it is the sub-tile of the last whole frame: between two
    /// frames the drawn point can cross a sub-tile the unit never stands on. The other sub-tiles the point touches
    /// follow as a guard against a plan that has the first ones closed.
    fn start_cells(&self, start: [f32; 2], now: u64) -> Vec<[u16; 2]> {
        let cell = |x: f32, y: f32| [x.clamp(0., 65_535.) as u16, y.clamp(0., 65_535.) as u16];
        if !start_cell_on() {
            return vec![cell(start[0].floor(), start[1].floor())];
        }
        let mut cells = Vec::with_capacity(7);
        if let Some((_, c)) = self.live_stop_cell.filter(|&(at, _)| at == start) {
            cells.push(c);
        }
        if let Some((p, step)) = self.request_path().and_then(|p| p.frame_point(now as f64)) {
            if (p[0] - start[0]).hypot(p[1] - start[1]) <= step + 0.01 {
                cells.push(cell(p[0].round(), p[1].round()));
            }
        }
        cells.push(cell(start[0].round(), start[1].round()));
        for (x, y) in [(start[0].floor(), start[1].floor()), (start[0].ceil(), start[1].floor()), (start[0].floor(), start[1].ceil()), (start[0].ceil(), start[1].ceil())] {
            cells.push(cell(x, y));
        }
        let mut seen: Vec<[u16; 2]> = Vec::with_capacity(cells.len());
        cells.retain(|c| !seen.contains(c) && { seen.push(*c); true });
        cells
    }

    /// [`Self::start_cells`]: the first of them the plan collision has open for `mask`, else the first.
    pub fn start_cell(&self, start: [f32; 2], mask: u16, now: u64) -> [u16; 2] {
        let cells = self.start_cells(start, now);
        let open = self.planner.as_ref().and_then(|planner| cells.iter().copied().find(|&c| planner.server_path_masked(c, c, mask).is_some()));
        if move_trace_on() && open.is_some_and(|c| c != cells[0]) {
            eprintln!("move: trace {now} start sub-tile {:?} is closed on the plan collision: the path starts on {:?} (drawn {})", cells[0], open.unwrap_or(cells[0]), xy(Some(start)));
        }
        open.unwrap_or(cells[0])
    }

    /// The player's path from the start sub-tile of a point request
    /// ([`Self::server_route_walk`]) to the object's sub-tile `at` has a step and does not end on `at`.
    fn object_path(&mut self, at: Position, player: Option<u32>, position: Option<Position>, now: u64) -> bool {
        if !(self.strict && object_walk_on()) {
            return false;
        }
        let Ok((_, from)) = self.refuse(player, position) else { return false };
        self.rebase(from, now);
        let cell = match self.request_focus(now).filter(|_| self.request.is_some()) {
            Some(start) => self.start_cell(start, WALK_PATH_MASK, now),
            None => [from.x, from.y],
        };
        let goal = [at.x, at.y];
        let Some(path) = self.planner.as_ref().and_then(|p| p.server_path(cell, goal)) else { return false };
        let own = path.points.last().is_some_and(|&end| end != goal);
        if move_trace_on() {
            eprintln!("move: trace {now} object walk from {cell:?} to the object on {goal:?}: path {:?} with {} points, last {:?}, {}", path.route, path.points.len(), path.points.last(), if own { "its last point is written" } else { "the object's sub-tile is written" });
        }
        own
    }

    /// The waypoints of the server's path for a point request drawn from
    /// `start` (the server at `from`) to `target`. The route starts at the sub-tile the window's click planner starts
    /// from: the confirmed one while standing, else the drawn point's.
    ///
    /// Returns the point to send and the waypoints before it. ([`strict_on`]): a path that ends short of
    /// `target` is drawn to its end and that end is sent instead.
    ///
    /// The server's player walks the path frame by frame
    /// and a closed sub-tile on the way ends the path on the sub-tile the player stands on. The classic client sends
    /// the path's last point all the same and its own player stops at the same place. Returns the point to send, the
    /// point the drawn hero stops on and the waypoints before it. `D2R_WALK_STEP_STOP=0` turns the stop off.
    fn server_route(&mut self, from: Position, start: [f32; 2], target: Position, run: bool, now: u64) -> (Position, Position, Via) {
        let velocity = if d2r_game::walk_step::walk_step_stop_on() { self.motion(true, run).map_or(0, |m| m.path_velocity) } else { 0 };
        self.server_route_walk(from, start, target, WALK_PATH_MASK, WALK_PATH_MASK, velocity, true, now)
    }

    /// [`Self::server_route`] with the path's move-test mask ([`WALK_PATH_MASK`], [`WHIRLWIND_PATH_MASK`]). The other
    /// units ([`units`]) count for a mask with the unit presence bit.
    fn server_route_masked(&mut self, from: Position, start: [f32; 2], target: Position, mask: u16, now: u64) -> (Position, Via) {
        let (_, end, via) = self.server_route_walk(from, start, target, mask, mask, 0, false, now);
        (end, via)
    }

    /// [`Self::server_route_masked`] with the walk along the path at `velocity` (the path velocity of the request; 0:
    /// the path's last point is the end). Returns the point to send, the drawn end and the waypoints before it.
    /// `step_mask` is the move-test mask of the steps along the path (a walk's own mask; [`WHIRLWIND_STEP_MASK`]).
    #[allow(clippy::too_many_arguments)]
    fn server_route_walk(&mut self, from: Position, start: [f32; 2], target: Position, mask: u16, step_mask: u16, velocity: i32, is_walk: bool, now: u64) -> (Position, Position, Via) {
        let Some(planner) = self.planner.as_ref() else { return (target, target, Via::default()) };
        let unit = self.unit_target;
        let mut units = if mask & UNIT_PRESENCE_BIT != 0 { self.units.presence_without(now, unit.and_then(|u| u.presence)) } else { Vec::new() };
        // The standing hero's route starts at the
        // drawn point too, not at the server's last sent point
        let drawn_start = self.request.is_some() || (self.strict && stand_origin_on());
        let cell = if drawn_start { self.start_cell(start, mask, now) } else { [from.x, from.y] };
        let goal = [target.x, target.y];
        let strict = self.strict;
        // The server's player never stands where its pattern touches a unit's presence bit (a monster's own path
        // reads that bit too): a unit this close is a wrong estimate of one of the two points and is left out.
        units.retain(|&(at, big)| {
            let d = (i32::from(at[0]) - i32::from(cell[0])).abs() + (i32::from(at[1]) - i32::from(cell[1])).abs();
            d > if big { 2 } else { 1 }
        });
        if move_trace_on() && !units.is_empty() {
            let end = |units: &[([u16; 2], bool)]| planner.server_path_units(cell, goal, mask, units).map(|p| (p.points.last().copied(), p.points.len()));
            let (with, without) = (end(&units), end(&[]));
            if with != without {
                eprintln!("move: trace {now} units: {} in the collision change the path from {cell:?} to {goal:?}: {with:?} instead of {without:?}", units.len());
            }
        }
        let own = Position { x: cell[0], y: cell[1] };
        let near = unit.map(|u| move |c: [u16; 2]| u.in_range(c));
        let near = near.as_ref().map(|f| f as &dyn Fn([u16; 2]) -> bool);
        let run = |goal: [u16; 2]| planner.server_object_walk(cell, goal, mask, step_mask, &units, velocity, near, unit.and_then(|u| u.own));
        let mut found = run(goal);
        // A path that ends short of
        // the click sends its last point, and the server computes its own path to that point.
        let mut sent = None;
        if strict && unit.is_none() && sent_route_on() {
            if let Some((p, _)) = &found {
                if let Some(last) = p.points.last().copied().filter(|&l| l != goal) {
                    if let Some(again) = run(last).filter(|again| again.0.points != p.points) {
                        self.sent_routes += 1;
                        if move_trace_on() {
                            eprintln!("move: trace {now} sent route: the path from {cell:?} to the click {goal:?} ends on {last:?} ({} points); the server's path to {last:?} has {} points and ends on {:?}", p.points.len(), again.0.points.len(), again.0.points.last());
                        }
                        sent = Some(last);
                        found = Some(again);
                    }
                }
            }
        }
        // When a path clips a doorway jamb during `walk_step` (1-cell or 2-cell doorway/passage/staircase),
        // or stalls with zero progress (`stand == cell`) on an obstacle corner, redirect the sent point
        // to a verified clean cell with zero step stop so both client and server clear the obstacle cleanly.
        if strict
            && unit.is_none()
            && is_walk
            && doorway_choke_on()
            && let Some((p, Some(stop))) = &found
            && let Some(closed) = stop.closed
        {
            let stand = stop.stand;
            let mut cands = planner.doorway_choke_targets(cell, goal, closed, mask, &units);
            if cands.is_empty() {
                cands = wide_doorway_choke_targets(planner, cell, goal, closed, mask, &units);
            }
            let from_doorway = !cands.is_empty();
            if cands.is_empty() && stand == cell {
                cands = corner_slide_targets(planner, cell, goal, closed, mask, &units);
            }
            if let Some((cand, clean)) = cands.into_iter().filter(|&c| c != cell && c != stand).find_map(|cand| {
                let res = run(cand)?;
                (res.1.is_none() && !res.0.points.is_empty() && res.0.points.last() == Some(&cand)).then_some((cand, res))
            }) {
                if from_doorway {
                    self.doorway_chokes += 1;
                }
                if move_trace_on() {
                    let kind = if from_doorway { "doorway choke" } else { "corner slide" };
                    eprintln!("move: trace {now} {kind}: {:?} path from {cell:?} to {goal:?} clipped {closed:?} (stand {stand:?}); redirected to {cand:?}", p.route);
                }
                sent = Some(cand);
                found = Some(clean);
            }
        }
        // When an ordinary walk/run to a distinct goal returned no path (`NoPath`), project a blocked
        // target onto the nearest reachable walkable tile advancing toward the click, or use a verified
        // corner leg around a blocking fence/tent/wall face.
        if strict
            && unit.is_none()
            && is_walk
            && cell != goal
            && let Some((p, _)) = &found
            && p.points.is_empty()
        {
            let cands = no_path_recovery_targets(planner, cell, goal, mask, &units);
            if let Some((cand, clean)) = cands.into_iter().filter(|&c| c != cell).find_map(|cand| {
                let res = run(cand)?;
                (res.1.is_none() && !res.0.points.is_empty() && res.0.points.last() == Some(&cand)).then_some((cand, res))
            }) {
                if move_trace_on() {
                    eprintln!("move: trace {now} obstacle recovery: no direct path from {cell:?} to {goal:?}; redirected to {cand:?}");
                }
                sent = Some(cand);
                found = Some(clean);
            }
        }
        let why = match found {
            None => "the start sub-tile is blocked or off the plan collision",
            Some((p, _)) if strict && p.points.is_empty() => {
                if move_trace_on() {
                    eprintln!("move: trace {now} no step from {cell:?} to {goal:?}: the own sub-tile is sent");
                }
                return (own, own, Via::default());
            }
            Some((p, _)) if p.points.last() != Some(&goal) && !strict => "the server path ends elsewhere",
            Some((p, stop)) => {
                let send = sent.or(p.points.last().copied()).map_or(target, |[x, y]| Position { x, y });
                // The drawn points: the whole path, or the waypoints reached and the sub-tile of the stop.
                let drawn = match stop {
                    Some(s) => {
                        let mut drawn = p.points[..s.reached.min(p.points.len())].to_vec();
                        if drawn.last().copied().unwrap_or(cell) != s.stand {
                            drawn.push(s.stand);
                        }
                        match s.closed {
                            Some(closed) => {
                                self.step_stops += 1;
                                self.step_stop_request = true;
                                if move_trace_on() {
                                    eprintln!("move: trace {now} walk step stop: the path from {cell:?} to {} stops on {:?} before the closed sub-tile {closed:?} after {} frames, {} of {} waypoints reached", at_text(send), s.stand, s.frames, s.reached, p.points.len());
                                }
                            }
                            None => {
                                self.unit_walks += 1;
                                if move_trace_on() {
                                    eprintln!("move: trace {now} unit walk: the path from {cell:?} to the unit on {} ends in range on {:?} after {} frames, {} of {} waypoints reached", at_text(send), s.stand, s.frames, s.reached, p.points.len());
                                }
                            }
                        }
                        drawn
                    }
                    None => p.points.clone(),
                };
                let Some((&[x, y], before)) = drawn.split_last() else { return (send, own, Via::default()) };
                match Via::of(before.iter().map(|&[x, y]| [f32::from(x), f32::from(y)])) {
                    Some(via) => {
                        let end = Position { x, y };
                        if move_trace_on() && (!via.is_empty() || send != target) {
                            let short = if send == target { String::new() } else { format!(", ends short at {}", at_text(send)) };
                            eprintln!("move: trace {now} server route {:?} from {cell:?} to {goal:?}: {} waypoints{short}", p.route, via.points().len());
                        }
                        return (send, end, via);
                    }
                    None => "too many waypoints",
                }
            }
        };
        if move_trace_on() {
            eprintln!("move: trace {now} straight line from {cell:?} to {goal:?}: {why}");
        }
        (target, target, Via::default())
    }

    /// The route waypoints still ahead of `at` for the request `r`.
    fn via_ahead(r: &Request, at: [f32; 2]) -> Via {
        r.route.ahead_of(r.start, point(r.target), at)
    }

    /// The request draws the server's route (a written detour then follows it instead of the server samples).
    pub fn has_route(&self) -> bool {
        self.request.is_some_and(|r| !r.route.is_empty())
    }

    /// The Run key (key file command 34) went down or up during a move (module note): the 0x53 / 0x54 to write, if
    /// the classic client writes one. `always_run` is the Always Run state (the window's Run Lock).
    pub fn run_key(&mut self, down: bool, always_run: bool, now: u64) -> Option<MoveCommand> {
        if self.ended || self.life != LifeState::Alive {
            return None;
        }
        let r = self.request.filter(|r| !r.leap)?;
        let at = match r.path {
            RequestPath::Point => {
                let path = self.path()?;
                let at = path.at(now as f64);
                // A request whose drawn path arrived no longer walks or runs.
                if at == path.to {
                    return None;
                }
                at
            }
            RequestPath::ConfirmedNpc if self.predict && now < r.sent_ms + self.travel_ms(&r) => point(self.confirmed?.0),
            _ => return None,
        };
        let mode = self.motion(true, r.run)?.locomotion;
        let (run, command) = match (down, mode) {
            (true, locomotion::Locomotion::Walk) if !self.stamina_zero => (true, MoveCommand::TurnStaminaOn),
            (false, locomotion::Locomotion::Run) if !always_run => (false, MoveCommand::TurnStaminaOff),
            _ => return None,
        };
        if r.path == RequestPath::Point {
            self.anchor = Some((at, now));
        }
        self.ground.accepted = None;
        let base_speed = self.speed(run).unwrap_or(0.);
        self.request = Some(Request { start: at, run, sent_ms: now, route: Self::via_ahead(&r, at), base_speed, ..r });
        Some(command)
    }

    /// 0x41, only while `Dead` and outside hardcore.
    pub fn request_resurrect(&mut self) -> Result<MoveCommand, Refusal> {
        if self.ended {
            return Err(Refusal::Ended);
        }
        if self.hardcore {
            return Err(Refusal::Hardcore);
        }
        if self.life != LifeState::Dead {
            return Err(Refusal::NotAlive(self.life));
        }
        self.life = LifeState::Resurrecting;
        Ok(MoveCommand::Resurrect)
    }

    fn rebase(&mut self, position: Position, now: u64) {
        if self.confirmed.map(|(p, _)| p) != Some(position) {
            self.confirmed = Some((position, now));
            self.anchor = Some((point(position), now));
        }
    }

    pub fn is_current_placement(&self, epoch: u64) -> bool {
        self.placement_epoch == epoch
    }

    fn clear_stale_walk_state(&mut self) {
        self.npc_walk = false;
        self.unit_walk_expiry = false;
        self.step_stop_request = false;
        self.live_checked = None;
        self.live_stop_cell = None;
        self.halted_move = None;
        self.planless = None;
        self.replan = None;
        self.pace = 1.;
    }

    /// Resume client prediction toward `halted_move.target` when the server proves it is still running
    /// the sent `0x01`/`0x03` past a premature local unit-collision stop.
    fn try_resume_halted_move(
        &mut self,
        server: Position,
        now: u64,
        target_offset: Option<[i8; 2]>,
        drawn_before: Option<[f32; 2]>,
        rebased: bool,
    ) -> bool {
        if self.request.is_some() || !self.predict || self.life != LifeState::Alive {
            return false;
        }
        let Some(h) = self.halted_move else { return false };
        if target_offset == Some([0, 0]) || now.saturating_sub(h.sent_ms) > HALTED_MOVE_MAX_MS {
            self.halted_move = None;
            return false;
        }
        let dist_pos = |a: Position, b: Position| (f32::from(a.x) - f32::from(b.x)).hypot(f32::from(a.y) - f32::from(b.y));
        let remaining = dist_pos(server, h.target);
        if remaining < 1.0 {
            self.halted_move = None;
            return false;
        }
        let verify_matches = target_offset.is_some_and(|off| {
            off != [0, 0]
                && [server.x.wrapping_sub(h.target.x) as i8, server.y.wrapping_sub(h.target.y) as i8] == off
        });
        let server_advanced = if verify_matches {
            true
        } else {
            let d_stop = dist_pos(h.stopped_at, h.target);
            let step_from_stop = dist_pos(server, h.stopped_at);
            let moved_from_conf = h.confirmed_at_stop.is_none_or(|c| c != server && dist_pos(server, c) >= 2.0);
            let closer_than_conf = h.confirmed_at_stop.is_none_or(|c| remaining < dist_pos(c, h.target));
            (rebased || step_from_stop >= 2.0) && moved_from_conf && remaining < d_stop && closer_than_conf
        };
        if !server_advanced {
            return false;
        }
        let Some(base_speed) = self.speed(h.run).filter(|s| s.is_finite() && *s > 0.) else {
            return false;
        };
        let s = point(server);
        let (start, blend_from) = match drawn_before.filter(|_| !rebased) {
            Some(d) if self.drift_correct => (s, Some(d)),
            Some(d) => (d, None),
            None => (s, None),
        };
        let start_cell = [start[0].round().clamp(0., 65_535.) as u16, start[1].round().clamp(0., 65_535.) as u16];
        let route = self.planner.as_ref().and_then(|planner| {
            let path = planner.server_path_units(start_cell, [h.target.x, h.target.y], WALK_PATH_MASK, &[])?;
            let (last, before) = path.points.split_last()?;
            (*last == [h.target.x, h.target.y])
                .then(|| Via::of(before.iter().map(|&[x, y]| [f32::from(x), f32::from(y)])))
                .flatten()
        }).unwrap_or_default();
        self.halted_move = None;
        self.live_stop_cell = None;
        self.live_checked = None;
        self.step_stop_request = false;
        self.display_confirmed_ground = false;
        self.pace = 1.;
        self.anchor = Some((start, now));
        self.drift = blend_from.and_then(|d| {
            let offset = [d[0] - start[0], d[1] - start[1]];
            let len = offset[0].hypot(offset[1]);
            (len > 1e-3).then(|| {
                let ms = ((len / DRIFT_BLEND_SPEED * 1000.) as u64).max(DRIFT_BLEND_MIN_MS).min(SYNC_BLEND_MAX_MS);
                Drift { offset, ms, visual_offset: offset, visual_ms: ms, anchor: (start, now), finish: None }
            })
        });
        self.request = Some(Request {
            from: server,
            written_point: None,
            start,
            target: h.target,
            sent_target: h.target,
            run: h.run,
            sent_ms: now,
            path: RequestPath::Point,
            confirmed: true,
            route,
            leap: false,
            speed: 0.,
            spin: false,
            base_speed,
            server_resumed: true,
        });
        if move_trace_on() {
            eprintln!("move: trace {now} resuming halted run from {} toward {} (rebased {rebased})", at_text(server), at_text(h.target));
        }
        true
    }

    fn retire_placement(&mut self) {
        self.ground.retire_assignment();
        self.placement_epoch += 1;
        self.display_confirmed_ground = false;
        self.confirmed = None;
        self.anchor = None;
        self.request = None;
        self.drift = None;
        self.pending_sync = None;
        self.sync_reported = None;
        self.unanswered_at = None;
        self.last_resync = None;
        self.last_request_ms = None;
        self.clear_stale_walk_state();
    }

    /// After `ClientWorld::apply` (and the [`local_position`] override): the confirmed position of this pass.
    pub fn observe(&mut self, event: &WorldEvent, position: Option<Position>, player: Option<u32>, now: u64) {
        self.observe_with_spin(event, position, player, now, None);
    }

    pub fn observe_with_spin(&mut self, event: &WorldEvent, position: Option<Position>, player: Option<u32>, now: u64, spin_point: Option<Position>) {
        let before_trace = move_trace_on().then(|| (self.request, self.ground.assignment, self.ground.accepted.map(|offer| offer.leg)));
        // A silence of the server. The network loop reads and writes on one thread, so
        // requests written during the silence show that the loop turned and its reads found nothing.
        if move_trace_on() {
            if let (Some(last), Some(&oldest)) = (self.last_event, self.ping_sent.front()) {
                let (quiet, waited) = (now.saturating_sub(last), now.saturating_sub(oldest));
                if quiet >= SILENCE_TRACE_MS && waited >= SILENCE_TRACE_MS {
                    eprintln!("move: silence {now}: no server message for {quiet} ms; {} pings unanswered, the oldest for {waited} ms; last request written {}", self.ping_sent.len(), self.request.map_or("none".to_string(), |r| format!("{} ms ago", now.saturating_sub(r.sent_ms))));
                }
            }
            self.last_event = Some(now);
        }
        self.objects.observe(event, now);
        // 0x05 retires the local placement. A direct 0x03 can replace it as well.
        // 0x07/0x08 only update the streamed room set.
        match event {
            WorldEvent::ActLoaded { act, area, seed } => {
                self.retire_placement();
                self.seen_alive_life = false;
                let act_num = u32::from(*act) + 1;
                let area_id = u32::from(*area);
                let area_name = crate::ui::automap_wasm_bridge::level_name_by_id(area_id);
                diag::set_area(act_num, area_id, area_name);
                diag::emit_stderr(
                    Category::Area,
                    Level::Info,
                    &format!("act_load act={act_num} area={area_id} ({area_name}) placement={}", self.placement_epoch),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} AREA act_load act={act_num} area={area_id} name={area_name} seed={seed:#x} placement={} session_ms={now}",
                        diag::utc_iso_now(),
                        self.placement_epoch
                    ));
                }
            }
            WorldEvent::UnloadComplete => {
                self.retire_placement();
                self.seen_alive_life = false;
                diag::record(
                    Category::Area,
                    Level::Info,
                    &format!("area_unload placement={}", self.placement_epoch),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} AREA unload_complete placement={} session_ms={now}",
                        diag::utc_iso_now(),
                        self.placement_epoch
                    ));
                }
            }
            _ => {}
        }
        // A local 0x16 / 0x0D the classic rule answers keeps or ends the route itself
        let classic_local = self.classic_local(event, player);
        // Stops, reassignments and owner-specific motion end the physical ground route even
        // when the server keeps the same actor, point and placement epoch.
        if matches!(event, WorldEvent::Position { unit_type: 0, id, .. } if Some(*id) == player)
            || (classic_local.is_none() && matches!(event, WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, .. }) if Some(*unit_id) == player))
            || matches!(event, WorldEvent::Motion(ServerMotion::Terminated)) || spin_point.is_some()
        {
            self.ground.retire_assignment();
        }
        let before = self.predicted(now);
        let trace_before = settlement_trace_on().then(|| (
            self.request.map(|r| (point(r.target), r.run, r.sent_ms, r.path != RequestPath::Point)),
            self.request_focus(now),
        ));
        let reports = self.syncs_sent;
        let tolerance = self.verify_tolerance();
        let dynamic_life = crate::world::placed_vitals18(event, player, position).map(|v| v.life);
        self.observe_event(event, position, player, now, dynamic_life, spin_point);
        if position.is_some() && matches!(event, WorldEvent::Position { unit_type: 0, id, .. } if Some(*id) == player) {
            self.display_confirmed_ground = false;
        }
        // A late short stop is different from reaching the written partial endpoint.
        if self.request.is_none() && self.ground.accepted.is_some_and(|leg| position != Some(leg.end)) && classic_local.is_none()
            && (matches!(event, WorldEvent::WalkVerified { .. }) || local_position(event, player).is_some())
        {
            self.ground.retire_assignment();
        }
        if let Some((previous, assignment, leg)) = before_trace {
            let ended = previous.is_some() && self.request.is_none();
            let kind = server_motion_cause(event, player, ended, assignment != self.ground.assignment, spin_point.is_some());
            if let Some(kind) = kind {
                let id = previous.and_then(|r| r.written_point);
                let target = previous.map(|r| r.target);
                let offset = match event { WorldEvent::WalkVerified { target_offset, .. } => Some(*target_offset), _ => None };
                let hit_class = match event { WorldEvent::Cast(CastPacket::PlayerHit { hit_class, .. }) => Some(*hit_class), _ => None };
                eprintln!("move: server-event ms={now} kind={kind} player={player:?} world_position={position:?} previous_point_id={id:?} previous_target={target:?} request_ended={ended} offset={offset:?} hit_class={hit_class:?} previous_leg={leg:?} assignment={assignment}->{} placement={}", self.ground.assignment, self.placement_epoch);
            }
        }
        self.rate.s2c += 1;
        self.rate.last_s2c_ms = Some(now);
        if matches!(event, WorldEvent::WalkVerified { .. }) {
            self.rate.verifies += 1;
        }
        let local = dynamic_life.is_some() || matches!(event, WorldEvent::WalkVerified { .. } | WorldEvent::Vitals { .. })
            || matches!(event, WorldEvent::Position { unit_type: 0, id, .. } if Some(*id) == player)
            || local_position(event, player).is_some();
        let Some(server) = position.filter(|_| local) else { return };
        // The server's player stands on a sub-tile the client grid has closed.
        if move_trace_on() {
            if let Some(p) = self.planner.as_ref() {
                let cell = [i64::from(server.x) - p.origin[0], i64::from(server.y) - p.origin[1]];
                if let Some(bits) = p.grid.bits(cell[0], cell[1]).filter(|_| !p.grid.cell_open(cell[0], cell[1])) {
                    eprintln!("move: grid mismatch: the server's player stands on ({}, {}), closed in the client grid (bits {bits:#06x})", server.x, server.y);
                }
            }
        }
        let after = self.predicted(now);
        let kind = match event {
            WorldEvent::WalkVerified { .. } => "0x96",
            _ if dynamic_life.is_some() => "0x18",
            WorldEvent::Vitals { .. } => "0x95",
            WorldEvent::Position { .. } => "0x15",
            _ => "0x16/0x0D",
        };
        if let Some((request, request_before)) = trace_before {
            let offset = match event {
                WorldEvent::WalkVerified { target_offset, .. } => Some(*target_offset),
                _ => None,
            };
            let request_after = self.request_focus(now);
            let request_path = self.request_path().map(PredictedPath::settlement_fields);
            let resting = self.resting();
            let active_target = self.request.map(|r| point(r.target));
            let path = self.path().map(PredictedPath::settlement_fields);
            let finishing = self.finishing_gait().is_some();
            eprintln!("settlement net ms={now} placement={} kind={kind} cell={:?} offset={offset:?} before={before:?} after={after:?} request={request:?} request_before={request_before:?} request_after={request_after:?} request_path={request_path:?} resting={resting:?} active_target={active_target:?} active={} finishing={finishing} path={path:?}",
                self.placement_epoch, point(server), self.request.is_some());
        }
        if move_trace_on() && matches!(kind, "0x96" | "0x15" | "0x16/0x0D") {
            let target = self.request.map(|r| r.target).map_or("none".to_owned(), at_text);
            eprintln!("move: trace {now} {kind}: server {} drawn {} -> {}, active target {target}", at_text(server), xy(before), xy(after));
        }
        if self.syncs_sent > reports {
            let d = dist(before, Some(point(server)));
            diag::record(
                Category::Net,
                Level::Warn,
                &format!("desync 0x5F kind={kind} server=({},{}) d={d} tol={tolerance}", server.x, server.y),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET move_sync_5f kind={kind} server=({},{}) drawn={} d={d} tol={tolerance} session_ms={now}",
                    diag::utc_iso_now(),
                    server.x,
                    server.y,
                    xy(before)
                ));
            }
            self.correction(format!("0x5F report on {kind}: server {} drawn {} kept, d {d}, tolerance {tolerance}", at_text(server), xy(before)), now);
        } else if let (Some(b), Some(a)) = (before, after) {
            let jump = (b[0] - a[0]).hypot(b[1] - a[1]);
            if jump > CORRECTION_LOG_SUBTILES {
                if kind == "0x15" && (self.last_request_ms.is_none() || jump >= PORTAL_RELOCATE_SUBTILES) {
                    diag::record(
                        Category::Portal,
                        Level::Info,
                        &format!("relocate 0x15 to=({},{}) jump={jump:.1}", server.x, server.y),
                    );
                } else if jump >= DESYNC_REBASE_SUBTILES {
                    diag::record(
                        Category::Net,
                        Level::Warn,
                        &format!("desync rebase kind={kind} to=({},{}) jump={jump:.1} tol={tolerance}", server.x, server.y),
                    );
                }
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} NET move_rebase kind={kind} server=({},{}) before={} after={} jump={jump:.2} tol={tolerance} session_ms={now}",
                        diag::utc_iso_now(),
                        server.x,
                        server.y,
                        xy(before),
                        xy(after)
                    ));
                }
                // After a waypoint or portal travel the server places the hero twice within one batch
                let arrival = if kind == "0x15" && self.last_request_ms.is_none() { " (arrival: the server's second placement, no request since the first)" } else { "" };
                self.correction(format!("{kind} rebase: server {} drawn {} -> {}, jump {jump:.2}, tolerance {tolerance}{arrival}", at_text(server), xy(before), xy(after)), now);
            }
        }
    }

    /// The local player's 0x16 entry or 0x0D hit the classic rule answers
    /// ([`LocalMessage`]); None leaves the packet to the older policy (strict sync off, no drawn point yet, a unit
    /// request, a dead hero, another 0x0D message).
    fn classic_local(&self, event: &WorldEvent, player: Option<u32>) -> Option<LocalMessage> {
        if !(self.strict && self.classic_sync && self.predict) || self.life != LifeState::Alive || self.confirmed.is_none()
            || self.request.is_some_and(|r| r.path != RequestPath::Point)
        {
            return None;
        }
        match event {
            WorldEvent::Motion(ServerMotion::UnitUpdates(_)) if local_position(event, player).is_some() => Some(LocalMessage::Update),
            WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, .. }) if Some(*unit_id) == player => match *hit_class {
                MESSAGE_SOFT_HIT => Some(LocalMessage::SoftHit),
                MESSAGE_GET_HIT | MESSAGE_BLOCK => Some(LocalMessage::Stop),
                MESSAGE_NEUTRAL => Some(LocalMessage::Neutral),
                _ => None,
            },
            _ => None,
        }
    }

    /// The server's point is recorded and the drawn hero stays; beyond
    /// the message's threshold the hero's own point is reported (0x5F).
    fn classic_local_message(&mut self, message: LocalMessage, server: Position, now: u64) {
        let Some(drawn) = self.stride_position(now) else { return };
        // a server-moved skill travel (Whirlwind, Charge; module notes) never reports the drawn point: the drawn travel
        // is the slower one and a 0x5F would pull the server back. A 0x16 entry is a server point of the travel.
        let spin = self.request.filter(|r| r.spin);
        if let (Some(r), LocalMessage::Update) = (spin, message) {
            self.spin_verify(r, server, now);
            return;
        }
        let mut update_sync = None;
        match message {
            // eMoveType 0 without a previous target: the 0x95 / 0x96 tolerance of the hero's mode
            LocalMessage::Update => {
                let sync = self.sync(server, now, None);
                update_sync = Some(sync);
                if sync == Sync::Blend {
                    // The drawn hero moves onto the server point; end an already-arrived request so it
                    // does not restart walking from the rebased server point.
                    let prev_confirmed = self.confirmed.map(|(c, _)| c);
                    self.confirmed = Some((server, now));
                    self.anchor = Some((point(server), now));
                    self.drift = None;
                    if let Some(r) = self.request.filter(|r| r.path == RequestPath::Point && !r.leap && !r.spin && now >= r.sent_ms.saturating_add(self.travel_ms(r))) {
                        let halted = (r.speed == 0. && r.sent_target != r.target && server != r.sent_target).then_some(HaltedMove {
                            target: r.sent_target,
                            run: r.run,
                            sent_ms: r.sent_ms,
                            stopped_at: r.target,
                            confirmed_at_stop: prev_confirmed,
                        });
                        self.ground.retire_assignment();
                        self.request = None;
                        self.clear_stale_walk_state();
                        self.halted_move = halted;
                    }
                }
            }
            // eMoveType 1
            LocalMessage::SoftHit | LocalMessage::Stop => {
                let far = |own: f32, theirs: u16| (own.round() - f32::from(theirs)).abs() > HIT_SYNC_SUBTILES;
                if spin.is_none() && (far(drawn[0], server.x) || far(drawn[1], server.y)) {
                    self.sync_reported = Some(now);
                    self.syncs_sent += 1;
                    self.pending_sync = Some(Position { x: drawn[0].round().clamp(0., 65_535.) as u16, y: drawn[1].round().clamp(0., 65_535.) as u16 });
                } else {
                    self.sync_reported = None;
                    self.pending_sync = None;
                }
            }
            // no move-to-point check: the hero walks to the server's point itself
            LocalMessage::Neutral => {
                self.sync_reported = None;
                self.pending_sync = None;
            }
        }
        // the drawn path keeps its start while the server's point is recorded
        self.anchor = self.anchor.or(self.confirmed.map(|(p, t)| (point(p), t)));
        self.confirmed = Some((server, now));
        match message {
            LocalMessage::SoftHit if self.request.is_none() && self.pending_sync.is_none() => {
                self.try_resume_halted_move(server, now, None, Some(drawn), false);
            }
            LocalMessage::Update if self.request.is_none() => match update_sync {
                Some(Sync::Blend) => {
                    self.try_resume_halted_move(server, now, None, Some(point(server)), true);
                }
                Some(Sync::Keep) => {
                    self.try_resume_halted_move(server, now, None, Some(drawn), false);
                }
                _ => {}
            },
            _ => {}
        }
        if message != LocalMessage::Update {
            self.hits_kept += 1;
            let off = |own: f32, theirs: u16| (own.round() - f32::from(theirs)).abs() > NEUTRAL_WALK_SUBTILES;
            let walk = match (message, self.request.is_some()) {
                (LocalMessage::Neutral, _) if off(drawn[0], server.x) || off(drawn[1], server.y) => "neutral, the hero walks to the server's point",
                (LocalMessage::Neutral, _) => "neutral at the drawn point",
                (LocalMessage::Stop, true) => "the walk ends at the drawn point",
                (_, true) => "the walk goes on",
                _ => "standing",
            };
            self.write_log(format!("move: classic {now} 0x0D {message:?} server {} drawn {} kept, {walk}", at_text(server), xy(Some(drawn))));
        }
        if message == LocalMessage::Stop {
            // the hero leaves its walk mode where it is drawn
            self.ground.retire_assignment();
            self.request = None;
            self.drift = None;
            self.anchor = Some((drawn, now));
            self.clear_stale_walk_state();
        }
        if message == LocalMessage::Neutral {
            self.ground.retire_assignment();
            self.drift = None;
            self.anchor = Some((drawn, now));
            self.clear_stale_walk_state();
            let off = |own: f32, theirs: u16| (own.round() - f32::from(theirs)).abs() > NEUTRAL_WALK_SUBTILES;
            let base_speed = self.speed(false).unwrap_or(0.);
            // HOST POLICY: the local walk is a straight line at the walk speed; nothing is sent and nothing is
            // awaited (`confirmed`: the server already stands there)
            self.request = (off(drawn[0], server.x) || off(drawn[1], server.y)).then_some(Request {
                from: server, written_point: None, start: drawn, target: server, sent_target: server, run: false, sent_ms: now,
                path: RequestPath::Point, confirmed: true, route: Via::default(), leap: false, speed: 0., spin: false, base_speed, server_resumed: false,
            });
        }
    }

    fn counted_request(&mut self, now: u64) {
        self.last_request_ms = Some(now);
        self.rate.requests += 1;
        self.rate.c2s += 1;
    }

    /// One correction line (module note).
    fn correction(&mut self, text: String, now: u64) {
        self.rate.corrections += 1;
        let age = self.last_request_ms.map_or("none".to_owned(), |t| format!("{} ms ago", now.saturating_sub(t)));
        self.write_log(format!("move: correction {now} {text}; last request {age}"));
    }

    fn write_log(&mut self, line: String) {
        if self.log {
            eprintln!("{line}");
        }
        if self.log_lines.len() < 4096 {
            self.log_lines.push(line);
        }
    }

    fn observe_event(&mut self, event: &WorldEvent, position: Option<Position>, player: Option<u32>, now: u64, dynamic_life: Option<u16>, spin_point: Option<Position>) {
        // other players' locomotion modes (0x0F / 0x10 / 0x0D mode codes)
        let other = match event {
            WorldEvent::Movement { unit_type: 0, id, mode, .. } => Some((*id, *mode)),
            WorldEvent::Cast(CastPacket::ToTarget { unit_type: 0, unit_id, flags, .. }) => Some((*unit_id, *flags)),
            WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, .. }) => Some((*unit_id, *hit_class)),
            _ => None,
        };
        if let Some((id, code)) = other.filter(|(id, _)| Some(*id) != player) {
            match locomotion::Locomotion::of_other(code, self.in_town) {
                Some(l) => {
                    self.others.insert(id, l);
                }
                None => {
                    self.others.remove(&id);
                }
            }
        }
        // the other player units of the world frame (`others`)
        let velocities = &self.velocities;
        self.players.local_point = position.map(point);
        self.players.observe(event, player, self.in_town, &|class| velocities.as_ref()?.class(class), now);
        if let Some((target, run)) = walk_order(event, player) {
            self.walk_order(target, run, now);
            return;
        }
        if let (Some(p), Some(message)) = (position, self.classic_local(event, player)) {
            // None of these messages has a life or session meaning below
            self.classic_local_message(message, p, now);
            return;
        }
        let confirmation = matches!(event, WorldEvent::WalkVerified { .. })
            || matches!(event, WorldEvent::Position { unit_type: 0, id, .. } if Some(*id) == player)
            || local_position(event, player).is_some();
        // the classic local-player sync of 0x95 / 0x96 (module note): within the tolerance the drawn point stays;
        // beyond it the first disagreement is answered with 0x5F and the drawn point stays, a second one rebases
        let verify = dynamic_life.is_some() || matches!(event, WorldEvent::WalkVerified { .. } | WorldEvent::Vitals { .. });
        let follow_spin = matches!(event, WorldEvent::Vitals { position: p, life, .. }
            if *life > 0 && Some(*p) == spin_point && position == spin_point)
            && self.request.is_none() && self.life == LifeState::Alive && !self.ended
            && !self.path().is_some_and(|p| p.at(now as f64) != p.to);
        let target_offset = match event {
            WorldEvent::WalkVerified { target_offset, .. } => Some(*target_offset),
            _ => None,
        };
        let spin_verify = verify && position.is_some() && self.request.is_some_and(|r| r.spin);
        let sync = match position.filter(|_| verify && !follow_spin && !spin_verify) {
            Some(p) => self.sync(p, now, target_offset),
            None => Sync::Rebase,
        };
        if let Some(p) = position {
            if let Some(r) = self.request.filter(|_| spin_verify) {
                self.spin_verify(r, p, now);
            } else if follow_spin {
                self.confirmed = Some((p, now));
                self.anchor = Some((point(p), now));
                self.drift = None;
                self.pending_sync = None;
                self.sync_reported = None;
            } else if let Some(r) = self.request.as_mut().filter(|r| r.path == RequestPath::ConfirmedNpc && (confirmation || verify)) {
                // A player sample establishes our position. Only the interaction owner knows the
                // current NPC position and whether this sample is in range.
                r.confirmed = true;
                if matches!(event, WorldEvent::Position { .. }) {
                    self.drift = None;
                }
                self.rebase(p, now);
            } else if confirmation {
                // a verify at the same point is still a confirmation (the arrival), so the time moves on too; the
                // server's point is authoritative: the drawn path continues from it, unless the sync keeps it
                let tolerated = matches!(event, WorldEvent::WalkVerified { .. }) && sync != Sync::Rebase;
                if !verify {
                    // A fresh authoritative placement supersedes both a sent and an unsent 0x5F.
                    self.sync_reported = None;
                    self.pending_sync = None;
                    self.drift = None;
                }
                let drawn_before = self.stride_position(now);
                let request_before = self.request_focus(now);
                self.confirmed = Some((p, now));
                let anchor = self.anchor;
                self.anchor = Some((point(p), now));
                if let Some(mut r) = self.request {
                    let late = now >= r.sent_ms + self.travel_ms(&r);
                    // A late sample can still be on its way to the very endpoint already drawn.
                    // Native 0x96 reports current minus path target as signed low bytes.
                    if let WorldEvent::WalkVerified { target_offset, .. } = event {
                        let delta = [i32::from(p.x) - i32::from(r.target.x), i32::from(p.y) - i32::from(r.target.y)];
                        // Whole-millisecond travel time can leave a small gap at predicted arrival.
                        let end = point(r.target);
                        let at_end = request_before.is_some_and(|f| (f[0] - end[0]).abs() <= END_SLACK && (f[1] - end[1]).abs() <= END_SLACK);
                        if late && r.path == RequestPath::Point && sync == Sync::Keep && *target_offset != [0, 0]
                            && target_offset.map(i32::from) == delta && at_end
                        {
                            // Keep the confirmed world point above. The presentation has reached
                            // this request's endpoint; a later stop or reassignment still wins.
                            // Keep the original deadline for the existing one-shot position query.
                            r.confirmed = false;
                            self.request = Some(r);
                            self.anchor = Some((point(r.target), now));
                            self.drift = None;
                            return;
                        }
                        // The drawn hero stands on the end of its request and
                        // the server's point is within the standing tolerance of it: the drawn end stays
                        let t = self.standing_tolerance() as i32;
                        if self.settle_keep_on() && late && r.path == RequestPath::Point && sync == Sync::Keep && !r.leap
                            && !r.spin && delta != [0, 0] && delta[0].abs() <= t && delta[1].abs() <= t
                            && at_end
                        {
                            self.request = None;
                            self.anchor = Some((point(r.target), now));
                            self.drift = None;
                            self.verifies_tolerated += 1;
                            let age = now.saturating_sub(r.sent_ms);
                            self.write_log(format!("move: settle {now} 0x96 server {} offset {target_offset:?}: the drawn end {} stays (standing tolerance {t}), request age {age} ms",
                                at_text(p), at_text(r.target)));
                            return;
                        }
                        // When the drawn hero has just finished a walk
                        // (`late`, `at_end`) and an in-flight mid-walk `0x96` arrives within the RTT grace window
                        // reporting a server point strictly behind `r.target` along `[r.start -> r.target]`, keep the
                        // drawn endpoint and await the arrival `0x96` instead of blending backward into town.
                        if self.settle_backward_on() && late && r.path == RequestPath::Point && sync == Sync::Keep
                            && !r.leap && !r.spin && delta != [0, 0] && at_end
                        {
                            let rtt_grace = self.round_trip().saturating_mul(2).max(600).min(RESYNC_GRACE_MS);
                            if now <= r.sent_ms.saturating_add(self.travel_ms(&r)).saturating_add(rtt_grace) {
                                let vx = end[0] - r.start[0];
                                let vy = end[1] - r.start[1];
                                let len = vx.hypot(vy);
                                if len >= 1.0 {
                                    let ux = f32::from(p.x) - r.start[0];
                                    let uy = f32::from(p.y) - r.start[1];
                                    let proj = (ux * vx + uy * vy) / (len * len);
                                    let perp = (ux * vy - uy * vx).abs() / len;
                                    if (-0.05..1.0).contains(&proj) && perp <= 3.5 {
                                        r.confirmed = false;
                                        self.request = Some(r);
                                        self.anchor = Some((end, now));
                                        self.drift = None;
                                        self.verifies_tolerated += 1;
                                        let age = now.saturating_sub(r.sent_ms);
                                        self.write_log(format!("move: settle-forward {now} 0x96 server {} behind drawn end {} (proj={proj:.2}, perp={perp:.2}, age={age} ms, grace={rtt_grace} ms): awaiting arrival",
                                            at_text(p), at_text(r.target)));
                                        return;
                                    }
                                }
                            }
                        }
                    }
                    let rtt = self.round_trip();
                    // A tolerated 0x96 with target_offset [0, 0] arriving less than one RTT after an
                    // unconfirmed point request was sent predates the server receiving that command;
                    // do not let the previous leg's arrival kill the new move or snap backward.
                    if !late
                        && !r.confirmed
                        && p != r.target
                        && r.path == RequestPath::Point
                        && !r.leap
                        && !r.spin
                        && sync == Sync::Keep
                        && rtt > 0
                        && now.saturating_sub(r.sent_ms) < rtt
                        && matches!(event, WorldEvent::WalkVerified { target_offset: [0, 0], .. })
                    {
                        self.request = Some(r);
                        self.anchor = anchor;
                        self.verifies_tolerated += 1;
                        if move_trace_on() {
                            eprintln!(
                                "move: trace {now} stale in-flight 0x96 server {} offset [0, 0] ({} ms < rtt {rtt} ms): keeping active request to {}",
                                at_text(p), now.saturating_sub(r.sent_ms), at_text(r.target)
                            );
                        }
                        return;
                    }
                    r.confirmed = true;
                    // Module note "Server stood short": a travel 0x96 whose offset says the server's
                    // path target is its own point: the server's hero stands short of the request
                    let stood = stood_short_on() && !late && p != r.target && r.path == RequestPath::Point && !r.leap && !r.spin
                        && matches!(event, WorldEvent::WalkVerified { target_offset: [0, 0], .. });
                    if stood && self.log {
                        self.write_log(format!("move: stood {now} 0x96 server {} offset [0, 0] short of the target {} (drawn {}): the server's hero stands, the request ends and the drawn hero settles on the server",
                            at_text(p), at_text(r.target), xy(drawn_before)));
                    }
                    // End prediction on arrival, reassignment, a late verify or an early stop.
                    let is_reassign = matches!(event, WorldEvent::Position { .. });
                    let done = p == r.target || is_reassign || late || stood;
                    self.request = (!done).then_some(r);
                    if is_reassign {
                        self.clear_stale_walk_state();
                    } else if target_offset == Some([0, 0]) {
                        self.halted_move = None;
                    } else if done && r.path == RequestPath::Point && !r.leap && !r.spin && r.speed == 0. && r.sent_target != r.target && p != r.sent_target {
                        self.halted_move = Some(HaltedMove {
                            target: r.sent_target,
                            run: r.run,
                            sent_ms: r.sent_ms,
                            stopped_at: r.target,
                            confirmed_at_stop: Some(p),
                        });
                    }
                    if self.strict && tolerated && matches!(sync, Sync::Report(_)) && self.predict && r.path == RequestPath::Point {
                        // The report goes out, the drawn path stays
                        self.drift = None;
                        if done && !late && !r.leap && p == r.target {
                            // the server stands on the point the drawn hero still travels to: no report
                            self.pending_sync = None;
                            self.sync_reported = None;
                            self.syncs_sent -= 1;
                            self.request = Some(r);
                            self.anchor = anchor;
                        } else if done {
                            // a request the server ended leaves the hero where it is drawn
                            self.anchor = Some((drawn_before.unwrap_or(point(p)), now));
                        } else {
                            self.anchor = anchor;
                        }
                    } else if self.classic && tolerated && sync == Sync::Keep && self.predict && r.path == RequestPath::Point
                        && matches!(event, WorldEvent::WalkVerified { .. }) && (!done || r.leap)
                    {
                        // The drawn path stays
                        self.verifies_tolerated += 1;
                        self.classic_keep(r, done, anchor, drawn_before, p, now, target_offset);
                    } else if tolerated && (!done || (self.drift_correct && matches!(sync, Sync::Keep | Sync::Blend) && self.predict && r.path == RequestPath::Point)) {
                        self.verifies_tolerated += 1;
                        // module note "Position corrections": rebase on the server point and blend the difference out
                        match drawn_before.filter(|_| self.drift_correct && self.predict && r.path == RequestPath::Point
                            && matches!(event, WorldEvent::WalkVerified { .. })) {
                            Some(d) => {
                                let s = point(p);
                                let offset = [d[0] - s[0], d[1] - s[1]];
                                let len = offset[0].hypot(offset[1]);
                                let correction_speed = if done {
                                    self.speed(false)
                                        .filter(|&speed| speed.is_finite() && speed > 0.)
                                        .unwrap_or(DRIFT_BLEND_SPEED)
                                } else {
                                    DRIFT_BLEND_SPEED
                                };
                                let duration = |distance: f32| {
                                    let ms = distance / correction_speed * 1000_f32;
                                    let rounded = if done { ms.ceil() } else { ms };
                                    (rounded as u64).max(DRIFT_BLEND_MIN_MS)
                                };
                                // A beyond-tolerance blend lands quickly
                                let duration = |distance: f32| {
                                    let ms = duration(distance);
                                    if sync == Sync::Blend { ms.min(SYNC_BLEND_MAX_MS) } else { ms }
                                };
                                let ms = duration(len);
                                let mut finish = None;
                                if !done && sync == Sync::Keep {
                                    let goal = point(r.target);
                                    let distance = |pos: [f32; 2]| (goal[0] - pos[0]).hypot(goal[1] - pos[1]);
                                    let drawn_left = distance(d);
                                    let confirmed_left = distance(s);
                                    if confirmed_left < drawn_left {
                                        finish = self.motion(true, r.run).filter(|motion|
                                            drawn_left < motion.subtiles_per_second * ms as f32 / 1000.);
                                    }
                                }
                                if p == r.target && sync == Sync::Keep
                                    && matches!(event, WorldEvent::WalkVerified { target_offset: [0, 0], .. })
                                {
                                    let incoming = anchor.map_or(r.start, |(from, _)| from);
                                    let forward = (s[0] - incoming[0]) * -offset[0]
                                        + (s[1] - incoming[1]) * -offset[1];
                                    if forward > 0. && len > 1e-3 {
                                        // Only finish an imminent arrival, within the minimum settle window.
                                        finish = self.motion(true, r.run).filter(|m|
                                            len <= m.subtiles_per_second * DRIFT_BLEND_MIN_MS as f32 / 1000.);
                                    }
                                }
                                let request_drawn = request_before.unwrap_or(d);
                                let request_offset = [request_drawn[0] - s[0], request_drawn[1] - s[1]];
                                self.drift = self.anchor.map(|anchor| Drift {
                                    offset: request_offset,
                                    ms: duration(request_offset[0].hypot(request_offset[1])),
                                    visual_offset: offset,
                                    visual_ms: ms,
                                    anchor,
                                    finish: finish.map(|motion| FinishingStride { from: d, since_ms: now, motion }),
                                });
                                self.drift_blends += 1;
                                if self.log && len > 0.5 {
                                    let phase = if done { "settle" } else { "travel" };
                                    let age = now.saturating_sub(r.sent_ms);
                                    let correction = if finish.is_some() {
                                        format!("finishing {len:.2} at gait speed")
                                    } else {
                                        format!("blended {len:.2} over {ms} ms")
                                    };
                                    let sample = if self.display_confirmed_ground { "policy stride" } else { "drawn" };
                                    // The 0x96 offset (the server's point less its path target) tells a
                                    // server that stands (0, 0) from one that still walks
                                    self.write_log(format!("move: drift {now} 0x96 server {} {sample} {}, {correction}; phase {phase}, target {}, request age {age} ms, offset {target_offset:?}",
                                        at_text(p), xy(Some(d)), at_text(r.target)));
                                }
                            }
                            // a beyond-tolerance verify without the blend rebases (the anchor is the server point)
                            None if sync == Sync::Blend => {}
                            None => self.anchor = anchor,
                        }
                    } else if done && matches!(sync, Sync::Report(_)) {
                        // A terminal verify rebases the hero, so withdraw the pending 0x5F.
                        self.pending_sync = None;
                        self.sync_reported = None;
                        self.syncs_sent -= 1;
                    }
                } else if matches!(event, WorldEvent::Position { .. }) {
                    self.clear_stale_walk_state();
                } else if target_offset == Some([0, 0]) {
                    // A stopped walk verify means the server is standing: retire any halted move.
                    self.halted_move = None;
                    if sync == Sync::Blend {
                        // A stopped walk verify outside tolerance has no active route to blend.
                        // Keep the new server anchor and retire any drift from the old stop.
                        self.drift = None;
                    } else if tolerated {
                        // A standing verify leaves existing visual settling in place unless it really disagrees.
                        self.anchor = anchor;
                        self.verifies_tolerated += 1;
                    }
                } else if tolerated {
                    // A standing verify leaves existing visual settling in place unless it really disagrees.
                    self.anchor = anchor;
                    self.verifies_tolerated += 1;
                    if matches!(sync, Sync::Keep | Sync::Blend) {
                        self.try_resume_halted_move(p, now, target_offset, drawn_before, false);
                    }
                } else if matches!(event, WorldEvent::WalkVerified { .. }) {
                    self.try_resume_halted_move(p, now, target_offset, Some(point(p)), true);
                }
            } else if verify && !matches!(sync, Sync::Rebase | Sync::Blend) && self.confirmed.is_some() {
                // a 0x95 the sync keeps: the server point is recorded, the drawn point stays
                if let Some((c, t)) = self.confirmed.as_mut() {
                    if *c != p {
                        *c = p;
                        *t = now;
                    }
                }
                if sync == Sync::Keep && self.request.is_none() {
                    let drawn_before = self.stride_position(now);
                    self.try_resume_halted_move(p, now, None, drawn_before, false);
                }
            } else if verify && self.anchor.is_some_and(|(a, _)| a != point(p)) {
                // a 0x95 the sync rebases, also at the point a kept 0x95 already recorded
                let prev_confirmed = self.confirmed.map(|(c, _)| c);
                self.confirmed = Some((p, now));
                self.anchor = Some((point(p), now));
                self.drift = None;
                if let Some(r) = self.request.filter(|r| r.path == RequestPath::Point && !r.leap && !r.spin && now >= r.sent_ms.saturating_add(self.travel_ms(r))) {
                    let halted = (r.speed == 0. && r.sent_target != r.target && p != r.sent_target).then_some(HaltedMove {
                        target: r.sent_target,
                        run: r.run,
                        sent_ms: r.sent_ms,
                        stopped_at: r.target,
                        confirmed_at_stop: prev_confirmed,
                    });
                    self.ground.retire_assignment();
                    self.request = None;
                    self.clear_stale_walk_state();
                    self.halted_move = halted;
                }
                if self.request.is_none() {
                    self.try_resume_halted_move(p, now, None, Some(point(p)), true);
                }
            } else {
                self.rebase(p, now);
            }
        }
        match event {
            WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, .. }) if Some(*unit_id) == player => {
                match PlayerMessage::of(*hit_class) {
                    PlayerMessage::Death if self.life == LifeState::Alive => self.die(LifeState::Dying),
                    PlayerMessage::Dead => self.die(LifeState::Dead),
                    // Neutral (7) clears death. Local revival usually arrives as positive life.
                    PlayerMessage::Neutral => self.revived(),
                    _ => {}
                }
            }
            WorldEvent::Cast(CastPacket::UnitHit { unit_type: 0, unit_id, life: 0, .. })
                if Some(*unit_id) == player && self.life == LifeState::Alive && self.seen_alive_life =>
            {
                self.die(LifeState::Dying);
            }
            WorldEvent::Motion(ServerMotion::Corpse { player_message, assign, owner, corpse }) => {
                if !*assign && *player_message && corpse_reveal_link_on() {
                    // 0x74 assign 0 reveals a body after its death frame (the 1.14d client handles 0x74
                    // for assign 1 only). It keeps the owner link and never changes the owner's life.
                    if *owner != NO_CORPSE_OWNER {
                        self.corpses.insert(*corpse, *owner);
                    }
                } else if *assign {
                    self.corpses.insert(*corpse, *owner);
                    // A saved corpse can be linked by 0x8E on join while the hero is alive.
                    // Set `D2R_CORPSE_LINK_ALIVE=0` to treat that link as death.
                    let dying = self.life == LifeState::Dying || (self.life == LifeState::Alive && !corpse_link_alive_on());
                    if Some(*owner) == player && dying {
                        // A new corpse starts in DEAD mode.
                        self.die(LifeState::Dead);
                    }
                } else {
                    self.corpses.remove(corpse);
                }
            }
            WorldEvent::Motion(ServerMotion::Pong { module }) => {
                self.heartbeat.on_pong(now, *module);
                // The round trip of the ping this 0x8F answers (the oldest unanswered one). With the test
                // interval a round trip can be longer than the interval, so the lane's value is the exact one then.
                if let Some(sent) = self.ping_sent.pop_front() {
                    let round_trip = now.saturating_sub(sent);
                    let unanswered = self.ping_sent.len();
                    if self.heartbeat.test_interval_ms.is_some() {
                        self.heartbeat.last_round_trip_ms = Some(round_trip);
                    }
                    if round_trip >= HIGH_RTT_DIAG_MS || unanswered >= 2 {
                        diag::emit_stderr(
                            Category::Net,
                            Level::Warn,
                            &format!("keepalive anomaly rtt_ms={round_trip} unanswered={unanswered}"),
                        );
                    }
                    if diag::net_log::is_enabled() {
                        diag::net_log::write_line(format!(
                            "{} NET keepalive pong rtt_ms={round_trip} unanswered={unanswered} module={module} session_ms={now}",
                            diag::utc_iso_now()
                        ));
                    }
                    if move_trace_on() {
                        eprintln!("move: ping {now} round trip {round_trip} ms ({unanswered} unanswered)");
                    }
                }
            }
            WorldEvent::Motion(ServerMotion::Terminated) => {
                if !self.ended {
                    diag::emit_stderr(Category::Net, Level::Warn, "D2GS server terminated session (0xB0)");
                    if diag::net_log::is_enabled() {
                        diag::net_log::write_line(format!(
                            "{} NET session_terminated opcode=0xB0 session_ms={now}",
                            diag::utc_iso_now()
                        ));
                    }
                }
                self.ended = true;
            }
            _ if dynamic_life.is_some_and(|life| life > 0) => {
                self.seen_alive_life = true;
                self.revived();
            }
            WorldEvent::Vitals { life, .. } if *life > 0 => {
                self.seen_alive_life = true;
                self.revived();
            }
            WorldEvent::Vitals { life: 0, .. } if self.life == LifeState::Alive && self.seen_alive_life => {
                self.die(LifeState::Dying);
            }
            WorldEvent::Attribute { id: 6, raw } if *raw > 0 => {
                self.seen_alive_life = true;
                self.revived();
            }
            WorldEvent::Attribute { id: 6, raw: 0 } if self.life == LifeState::Alive && self.seen_alive_life => {
                self.die(LifeState::Dying);
            }
            _ => {}
        }
    }

    fn die(&mut self, to: LifeState) {
        if self.life != to {
            diag::record(Category::Area, Level::Info, &format!("player life {:?}->{to:?}", self.life));
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} AREA player_life from={:?} to={to:?}",
                    diag::utc_iso_now(),
                    self.life
                ));
            }
        }
        self.ground.retire_assignment();
        self.life = to;
        self.request = None;
        self.halted_move = None;
        self.drift = None;
    }

    fn revived(&mut self) {
        if matches!(self.life, LifeState::Dead | LifeState::Resurrecting) {
            diag::record(Category::Area, Level::Info, &format!("player revived from={:?}", self.life));
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} AREA player_revived from={:?}",
                    diag::utc_iso_now(),
                    self.life
                ));
            }
            self.life = LifeState::Alive;
        }
    }

    /// A tolerated walk verify during travel (module note "Position corrections"). `anchor` is the drawn
    /// path's anchor before the verify, `drawn` the drawn point at `now`.
    fn classic_keep(&mut self, r: Request, done: bool, anchor: Option<([f32; 2], u64)>, drawn: Option<[f32; 2]>, server: Position, now: u64, offset: Option<[i8; 2]>) {
        self.drift = None;
        if done {
            // a leap landing within the tolerance: the drawn landing stays
            self.anchor = Some((drawn.unwrap_or(point(server)), now));
            self.pace = 1.;
            if self.log && drawn.is_some_and(|d| (d[0] - f32::from(server.x)).hypot(d[1] - f32::from(server.y)) > 0.5) {
                self.write_log(format!("move: classic {now} 0x96 leap landing server {} drawn {} kept", at_text(server), xy(drawn)));
            }
            return;
        }
        self.anchor = anchor;
        let (Some(d), Some(speed), false) = (drawn, self.speed(r.run), r.leap) else { return };
        let next = Self::via_ahead(&r, d).points().first().copied().unwrap_or(point(r.target));
        let (dx, dy) = (next[0] - d[0], next[1] - d[1]);
        let len = dx.hypot(dy);
        if len < 0.5 || !speed.is_finite() || speed <= 0. {
            return;
        }
        let s = point(server);
        let lead = ((d[0] - s[0]) * dx + (d[1] - s[1]) * dy) / len;
        let rtt = self.heartbeat.last_round_trip_ms.unwrap_or(0) as f32;
        let expected = speed * (rtt / 2. + PACE_FRAME_MS) / 1000.;
        let pace = (1. - (lead - expected) / (speed * PACE_HORIZON_S)).clamp(PACE_MIN, PACE_MAX);
        // Every sample for the lead statistics (the `move: classic` line below skips leads under 0.5)
        if move_trace_on() {
            eprintln!("move: lead {now} {lead:.2} expected {expected:.2} pace before {:.3} round trip {rtt:.0} ms run {} points ahead {}", self.pace, r.run, Self::via_ahead(&r, d).points().len());
        }
        if (pace - self.pace).abs() > 1e-3 {
            self.pace = pace;
            // the drawn path continues from the drawn point at the new pace (no jump)
            self.anchor = Some((d, now));
        }
        if self.log && lead.abs() > 0.5 {
            self.write_log(format!("move: classic {now} 0x96 server {} drawn {} kept, along-track lead {lead:.2} (expected {expected:.2}), pace {:.3}, offset {offset:?}", at_text(server), xy(drawn), self.pace));
        }
    }

    fn speed(&self, run: bool) -> Option<f32> {
        Some(self.motion(true, run)?.subtiles_per_second)
    }

    /// The request's ground speed: a skill travel's own speed, else its gait.
    fn request_speed(&self, r: &Request) -> Option<f32> {
        if r.leap {
            Some(r.speed)
        } else if r.base_speed > 0. {
            Some(r.base_speed * self.pace)
        } else {
            Some(self.speed(r.run)? * self.pace)
        }
    }

    /// Predict a point Whirlwind (151) from `now` along the walk route to `target` in subtiles.
    /// Only the server moves the player.
    pub fn whirlwind(&mut self, target: Position, class: u8, player: Option<u32>, position: Option<Position>, now: u64) -> Result<(), Refusal> {
        self.spin_kept = None;
        let plain = self.velocities.as_ref().and_then(|v| v.subtiles_per_second(class, false)).ok_or(Refusal::NoPosition)?;
        let class_velocity = self.velocities.as_ref().and_then(|v| v.class(class));
        // Apply confirmed walk modifiers without the run bonus. `D2R_WHIRLWIND_FRW=0` uses plain class walk speed.
        let walk = class_velocity.and_then(|v| locomotion::Motion::of(locomotion::Locomotion::Walk, v, self.stats)).filter(|_| whirlwind_frw_on());
        let speed = walk.map_or(plain, |m| m.subtiles_per_second);
        let velocity = walk.map_or_else(|| class_velocity.map_or(0, |v| i32::from(v.walk) << 8), |m| m.path_velocity);
        self.skill_travel("whirlwind", target, speed, WHIRLWIND_PATH_MASK, WHIRLWIND_STEP_MASK, velocity, player, position, now)
    }

    /// Predict Charge (107) toward `target` in subtiles. The caller limits travel for a unit target.
    /// Scale charstats run speed by (skills.txt `Param1` + velocity percent, floored at 50) / 100.
    pub fn charge(&mut self, target: Position, class: u8, param1: i64, velocity_percent: i64, player: Option<u32>, position: Option<Position>, now: u64) -> Result<(), Refusal> {
        let run = self.velocities.as_ref().and_then(|v| v.subtiles_per_second(class, true)).ok_or(Refusal::NoPosition)?;
        let speed = run * (param1 + velocity_percent.max(50)) as f32 / 100.;
        // Use integer arithmetic for the path velocity.
        let base = self.velocities.as_ref().and_then(|v| v.class(class)).map_or(0, |v| i64::from(v.run) << 8);
        let velocity = i32::try_from(base * (param1 + velocity_percent.max(50)) / 100).unwrap_or(0);
        self.skill_travel("charge", target, speed, WALK_PATH_MASK, WALK_PATH_MASK, velocity, player, position, now)
    }

    /// A server-moved skill travel (Whirlwind, Charge) drawn at `speed` along the walk route to `target`;
    /// its 0x95 / 0x96 glide ([`Self::spin_verify`]) and never answer with a 0x5F.
    ///
    /// Use walk steps with the skill's velocity and collision mask. A blocked step ends travel
    /// on the last clear subtile ([`travel_step_stop_on`]).
    #[allow(clippy::too_many_arguments)]
    fn skill_travel(&mut self, label: &str, target: Position, speed: f32, mask: u16, step_mask: u16, velocity: i32, player: Option<u32>, position: Option<Position>, now: u64) -> Result<(), Refusal> {
        self.ground.accepted = None;
        let (_, from) = self.refuse(player, position)?;
        self.rebase(from, now);
        let start = self.request_focus(now).unwrap_or(point(from));
        self.anchor = Some((self.predicted(now).unwrap_or(start), now));
        self.drift = None;
        self.display_confirmed_ground = false;
        let target = movement::clamp_target(from, target);
        self.trace_replaced_point(now, RequestPath::Point, Some(target));
        // Stop drawn skill travel at the strict route's endpoint even when it falls short of the target.
        let velocity = if travel_step_stop_on() { velocity } else { 0 };
        let (_, target, route) = self.server_route_walk(from, start, target, mask, step_mask, velocity, false, now);
        if move_trace_on() {
            eprintln!("move: trace {now} {label}: server {} drawn {} to {} at {speed:.3} subtiles/s", at_text(from), xy(Some(start)), at_text(target));
        }
        self.halted_move = None;
        self.request = Some(Request { from, start, target, sent_target: target, run: false, sent_ms: now, path: RequestPath::Point, confirmed: false, written_point: None, route, leap: true, speed: speed, spin: true, base_speed: 0., server_resumed: false });
        Ok(())
    }

    /// The point to cast a point Whirlwind (`whirlwind`) or Charge at, for the cursor's
    /// `aim`: where the server's path from the drawn hero ends. An aim the path reaches is cast as it is.
    ///
    /// A blocked aim can yield different paths from adjacent start cells. Cast at the last reachable
    /// point or the hero's own cell when no step is possible. `D2R_SKILL_AIM=0` or
    /// `D2R_MOVE_STRICT=0` keeps the cursor aim.
    pub fn skill_aim(&mut self, whirlwind: bool, aim: Position, player: Option<u32>, position: Option<Position>, now: u64) -> Position {
        if !self.strict || !skill_aim_on() {
            return aim;
        }
        let Ok((_, from)) = self.refuse(player, position) else { return aim };
        self.rebase(from, now);
        let start = self.request_focus(now).unwrap_or(point(from));
        let clamped = movement::clamp_target(from, aim);
        let mask = if whirlwind { WHIRLWIND_PATH_MASK } else { WALK_PATH_MASK };
        let (end, _) = self.server_route_masked(from, start, clamped, mask, now);
        if end == clamped { aim } else { end }
    }

    /// A Whirlwind was written and its travel not drawn; `target` None: a cast with no travel.
    pub fn whirlwind_undrawn(&mut self, target: Option<Position>) {
        self.spin_kept = target;
    }

    /// On a rising Whirlwind state, return the pending cast's target. Whirlwind has no skills.txt
    /// `seqinput` and the acceptance window near the sequence end is unknown. Trust the server state.
    pub fn whirlwind_state(&mut self, on: bool) -> Option<Position> {
        let was = std::mem::replace(&mut self.spin_state, on);
        let rose = on && !was;
        if rose { self.spin_kept.take() } else { None }
    }

    /// A drawn Whirlwind spin or Charge runs ([`Self::skill_travel`]).
    pub fn spinning(&self) -> bool {
        self.request.is_some_and(|r| r.spin)
    }

    /// Suppress movement requests during drawn Whirlwind or Charge travel. The server can ignore
    /// a walk while the skill is active, leaving prediction ahead of the player. Retail D2R parity
    /// is unverified. `D2R_TRAVEL_HOLDS_WALK=0` disables this guard.
    pub fn travel_holds_walk(&self, now: u64) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.spinning() && !self.travel_drawn_out(now)
            && *ON.get_or_init(|| std::env::var("D2R_TRAVEL_HOLDS_WALK").map_or(true, |v| v.trim() != "0"))
    }

    /// Travel can finish locally before the final server position arrives. Allow the next cast then.
    pub fn travel_drawn_out(&self, now: u64) -> bool {
        self.request.is_some_and(|r| r.spin && now >= r.sent_ms + self.travel_ms(&r))
    }

    /// A local 0x95 / 0x96 at `server` during a drawn spin: the drawn path
    /// continues from the server's point (to the spin's end, if not there) and the drawn difference glides out at the
    /// spin speed, so a server ahead of the drawn hero is caught up without a jump.
    fn spin_verify(&mut self, r: Request, server: Position, now: u64) {
        let drawn = self.stride_position(now);
        let s = point(server);
        self.confirmed = Some((server, now));
        self.pending_sync = None;
        self.sync_reported = None;
        self.anchor = Some((s, now));
        // the server at the end, or a verify after the drawn travel from the last anchor ran out (the server stopped
        // short: a Charge's first unit in the way), ends the travel on the server's point
        // Count a server point at or beyond the drawn end as arrival to avoid walking backward.
        let (t, from) = (point(r.target), r.start);
        let (dx, dy) = (t[0] - from[0], t[1] - from[1]);
        let len = dx.hypot(dy);
        let past = len > 1e-3 && ((s[0] - from[0]) * dx + (s[1] - from[1]) * dy) / len >= len - 0.5;
        let arrived = server == r.target || past || (r.confirmed && now >= r.sent_ms + self.travel_ms(&r));
        self.request = (!arrived).then(|| Request { start: s, sent_ms: now, route: Self::via_ahead(&r, s), confirmed: true, ..r });
        self.drift = drawn.and_then(|d| {
            let offset = [d[0] - s[0], d[1] - s[1]];
            let len = offset[0].hypot(offset[1]);
            let speed = if r.speed > 0. { r.speed } else { DRIFT_BLEND_SPEED };
            let ms = ((len / speed * 1000.).ceil() as u64).max(DRIFT_BLEND_MIN_MS);
            (len > 1e-3).then_some(Drift { offset, ms, visual_offset: offset, visual_ms: ms, anchor: (s, now), finish: None })
        });
        if self.log {
            self.write_log(format!("move: skill travel {now} server {} drawn {} glides {:.2}, {}", at_text(server), xy(drawn),
                drawn.map_or(0., |d| (d[0] - s[0]).hypot(d[1] - s[1])), if arrived { "arrived" } else { "continues" }));
        }
    }

    /// The drawn flight of a written Leap (132) or Leap Attack (143) to `target` (subtiles; the caller
    /// clamps it to the skill's range), starting `delay_ms` after `now` (the take-off clip). Presentation only: the
    /// server moves the player; its confirmations, the classic verify tolerance and the resync apply exactly as for a
    /// point request. Draw a straight flight without collision at charstats `RunSpeed << 8`
    /// ([`LEAP_SUBTILES_PER_SECOND`]).
    pub fn leap(&mut self, target: Position, player: Option<u32>, position: Option<Position>, now: u64, delay_ms: u64) -> Result<(), Refusal> {
        self.ground.accepted = None;
        let (_, from) = self.refuse(player, position)?;
        self.rebase(from, now);
        let start = self.request_focus(now).unwrap_or(point(from));
        let lift = now + delay_ms;
        self.anchor = Some((self.predicted(now).unwrap_or(start), lift));
        self.drift = None;
        self.display_confirmed_ground = false;
        self.trace_replaced_point(now, RequestPath::Point, Some(target));
        if move_trace_on() {
            eprintln!("move: trace {now} leap: server {} drawn {} to {} lift at {lift}", at_text(from), xy(Some(start)), at_text(target));
        }
        self.halted_move = None;
        self.request = Some(Request { from, start, target, sent_target: target, run: true, sent_ms: lift, path: RequestPath::Point, confirmed: false, written_point: None, route: Via::default(), leap: true, speed: LEAP_SUBTILES_PER_SECOND, spin: false, base_speed: 0., server_resumed: false });
        Ok(())
    }

    fn finishing_gait(&self) -> Option<(PredictedPath, locomotion::Motion)> {
        let drift = self.drift.filter(|d| self.predict && Some(d.anchor) == self.anchor)?;
        let FinishingStride { from, since_ms, motion } = drift.finish?;
        let confirmed = drift.anchor.0;
        let (to, via) = match self.request {
            Some(r) if r.path == RequestPath::Point => (point(r.target), Self::via_ahead(&r, from)),
            Some(_) if !self.approaching_npc() => return None,
            _ => (confirmed, Via::default()),
        };
        let path = PredictedPath { from, since_ms, to, speed: motion.subtiles_per_second, via, ..PredictedPath::default() };
        Some((path, motion))
    }

    /// Re-anchor an active walk/run path when stamina exhaustion/recovery or speed stats change
    /// its effective travel speed so the drawn hero continues smoothly from its current point.
    fn refresh_travel_speed(&mut self, now: u64) {
        let Some(r) = self.request.filter(|r| r.path == RequestPath::Point && !r.leap && !r.spin) else {
            return;
        };
        let Some(new_speed) = self.speed(r.run) else { return };
        if r.base_speed <= 0. {
            if let Some(req) = self.request.as_mut() {
                req.base_speed = new_speed;
            }
            return;
        }
        if (r.base_speed - new_speed).abs() <= 1e-4 {
            return;
        }
        if self.finishing_gait().is_some() {
            if let Some(req) = self.request.as_mut() {
                req.base_speed = new_speed;
            }
            return;
        }
        let end = point(r.target);
        let at = self.stride_position(now);
        let still_travelling = now < r.sent_ms.saturating_add(self.travel_ms(&r))
            && at.is_some_and(|p| (p[0] - end[0]).hypot(p[1] - end[1]) > END_SLACK);
        if still_travelling && let Some(at) = at {
            self.anchor = Some((at, now));
            self.drift = None;
            self.request = Some(Request {
                start: at,
                sent_ms: now,
                route: Self::via_ahead(&r, at),
                base_speed: new_speed,
                ..r
            });
        } else if let Some(req) = self.request.as_mut() {
            req.base_speed = new_speed;
        }
    }

    /// The tick receives the confirmed body state after a verify may have cached the outgoing gait.
    /// Keep distance already drawn at that gait, including a stride still settling at a confirmed stop.
    fn refresh_finishing_gait(&mut self, now: u64) {
        let Some((path, old)) = self.finishing_gait() else { return };
        let was_running = old.locomotion == locomotion::Locomotion::Run;
        let run = self.request.filter(|r| r.path == RequestPath::Point).map_or(was_running, |r| r.run);
        if was_running == (run && !self.stamina_zero) {
            return;
        }
        let from = path.at(now as f64);
        if from != path.to && let Some(motion) = self.motion(true, run) && let Some(drift) = &mut self.drift {
            drift.finish = Some(FinishingStride { from, since_ms: now, motion });
        }
    }

    /// The presentation path, including a gait-speed finish after a timely forward verify.
    pub fn path(&self) -> Option<PredictedPath> {
        self.finishing_gait().map(|(path, _)| path).or_else(|| self.blended_display_path())
    }

    fn blended_display_path(&self) -> Option<PredictedPath> {
        let mut path = self.request_path()?;
        if let Some(d) = self.drift.filter(|d| Some(d.anchor) == self.anchor && d.anchor.1 >= path.since_ms) {
            path.blend = d.visual_offset;
            path.blend_ms = d.visual_ms;
        }
        Some(path)
    }

    fn request_path(&self) -> Option<PredictedPath> {
        let (from, at) = self.anchor.or(self.confirmed.map(|(p, t)| (point(p), t)))?;
        if !self.predict {
            return None;
        }
        let drift = self.drift.filter(|d| Some(d.anchor) == self.anchor);
        let mut path = match self.request {
            Some(r) if r.path == RequestPath::Point => PredictedPath {
                from, since_ms: at.max(r.sent_ms), to: point(r.target), speed: self.request_speed(&r)?,
                via: Self::via_ahead(&r, from),
                frames: self.frame_law && !r.leap,
                ..PredictedPath::default()
            },
            None if drift.is_some() => PredictedPath { from, since_ms: at, to: from, ..PredictedPath::default() },
            _ => return None,
        };
        if let Some(d) = drift.filter(|d| d.anchor.1 >= path.since_ms) {
            path.blend = d.offset;
            path.blend_ms = d.ms;
        }
        Some(path)
    }

    fn resting(&self) -> Option<[f32; 2]> {
        let (from, _) = self.confirmed?;
        Some(self.anchor.map_or_else(|| point(from), |(a, _)| a))
    }

    /// The presentation-only focus at `now` (module note).
    pub fn predicted(&self, now: u64) -> Option<[f32; 2]> {
        if self.display_confirmed_ground {
            return self.confirmed.map(|(p, _)| point(p));
        }
        self.stride_position(now)
    }

    /// The existing stride and terminal blend used by the point-request settlement policy.
    fn stride_position(&self, now: u64) -> Option<[f32; 2]> {
        Some(self.path().map_or(self.resting()?, |p| p.at(now as f64)))
    }

    /// Where the server had the hero when it sent what arrives now: the path one round trip ago, without the
    /// blends that smooth the picture.
    pub fn server_point(&self, now: u64) -> Option<[f32; 2]> {
        let then = now.saturating_sub(self.round_trip());
        Some(self.request_path().map_or(self.resting()?, |p| p.unblended(then)))
    }

    /// The existing position sample for request policy, including the original terminal blend.
    pub fn request_focus(&self, now: u64) -> Option<[f32; 2]> {
        Some(self.request_path().map_or(self.resting()?, |p| p.at(now as f64)))
    }

    /// The classic walk-verify tolerance (subtiles per axis): `((ping + 50) >> 7) + 3` standing, `+ 5` walking,
    /// `+ 7` running, with the last keepalive round trip as the ping (0 before the first pong).
    pub fn verify_tolerance(&self) -> u64 {
        let ping = self.heartbeat.last_round_trip_ms.unwrap_or(0);
        let mode = match self.request {
            None => 3,
            Some(r) if r.run && self.motion(true, true).is_some_and(|m| m.locomotion == locomotion::Locomotion::Run) => 7,
            Some(_) => 5,
        };
        ((ping + 50) >> 7) + mode
    }

    /// The classic tolerance of a standing player (subtiles per axis).
    fn standing_tolerance(&self) -> u64 {
        ((self.heartbeat.last_round_trip_ms.unwrap_or(0) + 50) >> 7) + 3
    }

    /// On under the strict sync; `D2R_SETTLE_KEEP=0` keeps the settle blend.
    fn settle_keep_on(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.strict && *ON.get_or_init(|| std::env::var("D2R_SETTLE_KEEP").map_or(true, |v| v.trim() != "0"))
    }

    /// Do not blend backward on an in-flight mid-walk `0x96` along
    /// `[r.start -> r.target]` within the RTT grace window right after drawn arrival. `D2R_SETTLE_BACKWARD=0`: off.
    fn settle_backward_on(&self) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.strict && *ON.get_or_init(|| std::env::var("D2R_SETTLE_BACKWARD").map_or(true, |v| v.trim() != "0"))
    }

    /// The point an active drift blend converges on at `now` (the request path
    /// without its blend offset); None without a running blend. `D2R_DRIFT_GOAL_SYNC=0` turns the rule off.
    fn drift_goal(&self, now: u64) -> Option<[f32; 2]> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("D2R_DRIFT_GOAL_SYNC").map_or(true, |v| v.trim() != "0")) {
            return None;
        }
        let mut path = self.request_path()?;
        if path.blend == [0., 0.] || now >= path.since_ms.saturating_add(path.blend_ms) {
            return None;
        }
        path.blend = [0., 0.];
        path.blend_ms = 0;
        Some(path.at(now as f64))
    }

    /// Report a gap of 15..=45 subtiles once before blending. In this range the server may accept
    /// the drawn position after a path check, or send 0x15 to correct it. Blend repeated disagreements.
    /// Retail D2R parity remains unverified. `D2R_SYNC_WARP_REPORT=0` always blends.
    fn sync_warp_report(&self, server: Position, drawn: [f32; 2]) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("D2R_SYNC_WARP_REPORT").map_or(true, |v| v.trim() != "0")) {
            return false;
        }
        self.sync_reported.is_none() && (15..=45).contains(&sync_distance(server, drawn))
    }

    /// The classic answer to a local 0x95 / 0x96 at `server` (module note).
    fn sync(&mut self, server: Position, now: u64, target_offset: Option<[i8; 2]>) -> Sync {
        // A unit request without a drawn path follows the server's point.
        let confirmed_only = self.request.is_some_and(|r| r.path != RequestPath::Point);
        let Some(drawn) = self.request_focus(now).filter(|_| !confirmed_only && self.confirmed.is_some()) else {
            self.sync_reported = None;
            return Sync::Rebase;
        };
        let t = self.verify_tolerance() as f32;
        if (drawn[0] - f32::from(server.x)).abs() <= t && (drawn[1] - f32::from(server.y)).abs() <= t {
            self.sync_reported = None;
            self.pending_sync = None;
            return Sync::Keep;
        }
        // Compare with the blend goal. Reporting an intermediate point can make both sides correct in opposite directions.
        if let Some(goal) = self.drift_goal(now)
            && (goal[0] - f32::from(server.x)).abs() <= t
            && (goal[1] - f32::from(server.y)).abs() <= t
        {
            self.sync_reported = None;
            self.pending_sync = None;
            return Sync::Keep;
        }
        if self.strict && self.classic_sync && self.request.is_some_and(|r| r.leap && now < r.sent_ms + self.travel_ms(&r)) {
            // The server ignores a 0x5F during a skill, and the flight is the client's
            // own drawing of it: nothing is reported before the landing
            return Sync::Keep;
        }
        if self.strict && self.classic_sync {
            // The mirror-point rule
            let s = point(server);
            let d2 = (drawn[0] - s[0]).powi(2) + (drawn[1] - s[1]).powi(2);
            if let Some(o) = target_offset.filter(|o| *o != [0, 0] && d2 < 100.) {
                let m = [s[0] + f32::from(o[0]), s[1] + f32::from(o[1])];
                if (drawn[0] - m[0]).powi(2) + (drawn[1] - m[1]).powi(2) < d2 {
                    self.sync_reported = None;
                    self.pending_sync = None;
                    return Sync::Keep;
                }
            }
            if self.sync_blend && !self.sync_warp_report(server, drawn) {
                self.sync_reported = None;
                self.pending_sync = None;
                return Sync::Blend;
            }
            // every disagreeing packet reports; the drawn point stays
            self.sync_reported = Some(now);
            self.syncs_sent += 1;
            let own = Position { x: drawn[0].round().clamp(0., 65_535.) as u16, y: drawn[1].round().clamp(0., 65_535.) as u16 };
            self.pending_sync = Some(own);
            return Sync::Report(own);
        }
        // A Leap flight is the server's path, not the client's: no 0x5F during it
        if !self.classic_sync || self.sync_reported.is_some() || (self.classic && self.request.is_some_and(|r| r.leap)) {
            self.sync_reported = None;
            self.pending_sync = None;
            return Sync::Rebase;
        }
        if self.sync_blend && !self.sync_warp_report(server, drawn) {
            self.sync_reported = None;
            self.pending_sync = None;
            return Sync::Blend;
        }
        self.sync_reported = Some(now);
        self.syncs_sent += 1;
        let own = Position { x: drawn[0].round().clamp(0., 65_535.) as u16, y: drawn[1].round().clamp(0., 65_535.) as u16 };
        self.pending_sync = Some(own);
        Sync::Report(own)
    }

    /// A move request is running (the hero walks or runs).
    pub fn moving(&self) -> bool {
        self.request.is_some()
    }

    /// A queued interaction can run as soon as the drawn walk ends. The point request may remain
    /// active for `RESYNC_GRACE_MS` while waiting for a terminal 0x96 with zero delta.
    /// Retail D2R timing remains unverified.
    pub fn drawn_moving(&self, now: u64) -> bool {
        match self.request {
            None => false,
            Some(r) if self.predict && r.path == RequestPath::Point => now < r.sent_ms.saturating_add(self.travel_ms(&r)),
            Some(_) => true,
        }
    }

    /// The current request is a locally drawn point move (`RequestPath::Point`) with a
    /// known non-zero predicted travel time.
    pub fn drawn_point_request(&self) -> bool {
        self.predict && self.request.is_some_and(|r| r.path == RequestPath::Point && matches!(self.travel_ms(&r), 1..UNKNOWN_TRAVEL_MS))
    }

    /// The request's predicted travel time from where it was sent.
    fn travel_ms(&self, r: &Request) -> u64 {
        match self.request_speed(r) {
            Some(speed) if r.path == RequestPath::Point && self.frame_law && !r.leap => {
                let points: Vec<[f32; 2]> = r.route.points().iter().copied().chain(std::iter::once(point(r.target))).collect();
                match frame_walk(r.start, &points, speed / 25., f64::INFINITY).1 {
                    Some(frames) => (f64::from(frames) * FRAME_MS) as u64,
                    None => UNKNOWN_TRAVEL_MS,
                }
            }
            Some(speed) if r.path != RequestPath::Unit => {
                let d = r.route.length(r.start, point(r.target));
                (d / speed * 1000.) as u64
            }
            _ => UNKNOWN_TRAVEL_MS,
        }
    }

    /// c2s.6d.send-accounting: Play wrote the planned 0x6D completely; it counts as sent at its planning time (the
    /// same pass, and the 0x6D's tick).
    pub fn ping_written(&mut self) {
        self.ping_planned = None;
    }

    /// c2s.6d.send-accounting: the planned 0x6D was not written. The heartbeat returns to its state before the plan
    /// (ping count, cadence, oldest unanswered ping), so the next pass plans the ping again and a later 0x8F times the
    /// ping that was written. No 0x8F can arrive between planning and writing (one Play pass).
    pub fn ping_unwritten(&mut self) {
        if let Some((before, traced)) = self.ping_planned.take() {
            self.heartbeat = before;
            if traced {
                self.ping_sent.pop_back();
            }
        }
    }

    /// Once per pass: the keepalive and the resync (module note).
    pub fn tick(&mut self, player: Option<u32>, now: u64) -> Outgoing {
        self.live_step_stop(now);
        self.refresh_travel_speed(now);
        self.refresh_finishing_gait(now);
        let unanswered = self.sync_fallbacks;
        let resyncs = self.resyncs;
        let before = self.predicted(now);
        let out = self.tick_lane(player, now);
        self.rate.c2s += u32::try_from(out.len()).unwrap_or(u32::MAX);
        if self.sync_fallbacks > unanswered {
            let server = self.confirmed.map(|(p, _)| p);
            let mode = if self.stale_fallback { "rebased on the last server point (D2R_MOVE_SYNC_FALLBACK=stale)" } else { "drawn point kept" };
            let text = format!("0x5F unanswered after {RESYNC_GRACE_MS} ms: last server {} drawn {} -> {}, {mode}", server.map_or("none".into(), at_text), xy(before), xy(self.predicted(now)));
            diag::emit_stderr(
                Category::Net,
                Level::Warn,
                &format!("desync 0x5F unanswered after {RESYNC_GRACE_MS}ms fallbacks={}", self.sync_fallbacks),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET move_sync_5f_unanswered grace_ms={RESYNC_GRACE_MS} fallbacks={} stale_fallback={} session_ms={now}",
                    diag::utc_iso_now(),
                    self.sync_fallbacks,
                    self.stale_fallback
                ));
            }
            self.correction(text, now);
        }
        if self.resyncs > resyncs {
            let server = self.confirmed.map(|(p, _)| p);
            diag::emit_stderr(
                Category::Net,
                Level::Warn,
                &format!("desync 0x4B resync sent total={}", self.resyncs),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET move_resync_4b total={} session_ms={now}",
                    diag::utc_iso_now(),
                    self.resyncs
                ));
            }
            self.correction(format!("0x4B resync: no confirmation for the request; last server {} drawn {}", server.map_or("none".into(), at_text), xy(self.predicted(now))), now);
        }
        if self.rate.since_ms == 0 {
            self.rate.since_ms = now;
        } else if now.saturating_sub(self.rate.since_ms) >= RATE_LOG_MS {
            let r = self.rate;
            let quiet_ms = r.last_s2c_ms.map(|t| now.saturating_sub(t));
            let quiet = quiet_ms.map_or("never".to_owned(), |ms| format!("{ms} ms"));
            let ping = self.heartbeat.last_round_trip_ms.map_or("none".to_owned(), |p| format!("{p} ms"));
            if let Some(ms) = quiet_ms && ms >= SILENCE_DIAG_MS && self.ping_sent.len() >= 2 {
                diag::emit_stderr(
                    Category::Net,
                    Level::Warn,
                    &format!("keepalive silence quiet_ms={ms} unanswered_pings={}", self.ping_sent.len()),
                );
            }
            if r.corrections >= 5 {
                diag::record(
                    Category::Net,
                    Level::Warn,
                    &format!("move_rate high_corrections={} verifies={} ping={ping}", r.corrections, r.verifies),
                );
            }
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET move_rate window_ms={} requests={} c2s={} s2c={} verifies={} corrections={} ping_ms={:?} last_s2c_ms={:?} unanswered_pings={} moving={} session_ms={now}",
                    diag::utc_iso_now(),
                    now - r.since_ms,
                    r.requests,
                    r.c2s,
                    r.s2c,
                    r.verifies,
                    r.corrections,
                    self.heartbeat.last_round_trip_ms,
                    quiet_ms,
                    self.ping_sent.len(),
                    self.request.is_some()
                ));
            }
            self.write_log(format!(
                "move: rate {now} over {} ms: requests {}, C2S {}, S2C {}, verifies {}, corrections {}, ping {ping}, last S2C {quiet} ago, moving {}",
                now - r.since_ms, r.requests, r.c2s, r.s2c, r.verifies, r.corrections, self.request.is_some()
            ));
            self.rate = RateWindow { since_ms: now, last_s2c_ms: r.last_s2c_ms, ..RateWindow::default() };
        }
        out
    }

    fn tick_lane(&mut self, player: Option<u32>, now: u64) -> Outgoing {
        let mut out = Vec::new();
        if self.ended {
            return out;
        }
        let before = self.heartbeat.clone();
        if let Some(ping) = self.heartbeat.due(now) {
            let traced = self.ping_sent.len() < 64;
            if traced {
                self.ping_sent.push_back(now);
            }
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} NET keepalive ping_due unanswered={} session_ms={now}",
                    diag::utc_iso_now(),
                    self.ping_sent.len()
                ));
            }
            self.ping_planned = Some((before, traced));
            out.push(ping);
        }
        if let Some(own) = self.pending_sync.take() {
            out.push(MoveCommand::UpdatePlayerPos(own));
        }
        // a 0x5F that no server point answered within the grace: the drawn point stays and the next disagreeing server
        // point rebases (module note); `D2R_MOVE_SYNC_FALLBACK=stale`: the last server point (HOST POLICY, off)
        if self.sync_reported.is_some_and(|t| now.saturating_sub(t) >= RESYNC_GRACE_MS) && self.unanswered_at != self.sync_reported {
            self.sync_fallbacks += 1;
            self.unanswered_at = self.sync_reported;
            if self.stale_fallback {
                self.sync_reported = None;
                if let Some((c, _)) = self.confirmed {
                    self.anchor = Some((point(c), now));
                }
            }
        }
        if let Some(r) = self.request.filter(|r| r.path != RequestPath::ConfirmedNpc || !r.confirmed) {
            let deadline = r.sent_ms + self.travel_ms(&r) + RESYNC_GRACE_MS;
            if now >= deadline {
                // The drawn hero stays at the predicted end; the 0x4B answer (0x15) rebases it.
                if let Some(end) = self.stride_position(now) {
                    self.anchor = Some((end, now));
                }
                self.ground.accepted = None;
                self.request = None;
                let npc_expiry = self.npc_walk || self.unit_walk_expiry;
                self.clear_stale_walk_state();
                if move_trace_on() {
                    let server = self.confirmed.map(|(p, _)| p).map_or("none".to_owned(), at_text);
                    if let Some(id) = r.written_point {
                        eprintln!("move: point id={id} request-expired ms={now} source=client-deadline");
                    }
                    eprintln!("move: trace {now} request expired: target {}, confirmed {}, server {server}, resting {}", at_text(r.target), r.confirmed, xy(self.resting()));
                }
                let quiet = self.last_resync.is_none_or(|t| now.saturating_sub(t) >= RESYNC_INTERVAL_MS);
                if npc_expiry && npc_walk_no_end_sync_on() {
                    // A 0x5F can interrupt the server's 0x02 / 0x04 approach and cancel the interaction.
                    // Keep the drawn end and wait for the next server position.
                    if move_trace_on() {
                        eprintln!("move: trace {now} unit walk to an NPC outlived its drawn path: no 0x5F, the server owns the walk");
                    }
                } else if self.strict && !r.confirmed && r.path == RequestPath::Point && !r.spin {
                    // The hero's own point instead of the reassign request (a skill
                    // travel the server never answered asks for the reassign: its drawn end is not the server's)
                    if let Some(end) = self.stride_position(now) {
                        let own = Position { x: end[0].round().clamp(0., 65_535.) as u16, y: end[1].round().clamp(0., 65_535.) as u16 };
                        self.syncs_sent += 1;
                        if move_trace_on() {
                            eprintln!("move: trace {now} unconfirmed request end: 0x5F own point {}", at_text(own));
                        }
                        out.push(MoveCommand::UpdatePlayerPos(own));
                    }
                } else if !r.confirmed && quiet {
                    if let Some(id) = player {
                        self.last_resync = Some(now);
                        self.resyncs += 1;
                        out.push(MoveCommand::RequestReassign { unit_type: 0, unit_id: id });
                    }
                }
            }
        }
        out
    }

    /// The travel gait at the drawn pace (ground speed and clip rate together, no foot slide).
    fn paced_motion(&self, r: &Request) -> Option<locomotion::Motion> {
        let mut m = self.motion(true, r.run)?;
        if !r.leap {
            m.subtiles_per_second *= self.pace;
            m.rate *= self.pace;
        }
        Some(m)
    }

    pub fn with_settlement_observation(&self, mut view: MovementView) -> MovementView {
        if settlement_trace_on() {
            view.settlement_request = Some(SettlementRequest {
                target: self.request.map(|r| point(r.target)),
                path: self.request_path(),
            });
        }
        view
    }

    /// The published view; `session_start` is the zero of the lane's millisecond clock.
    pub fn view(&self, session_start: std::time::Instant) -> MovementView {
        let finishing = self.finishing_gait();
        let (path, travel) = if let Some((path, motion)) = finishing {
            (Some(path), Some(motion))
        } else {
            (self.blended_display_path(), self.request.filter(|r| r.path == RequestPath::Point).and_then(|r| self.paced_motion(&r)))
        };
        let arrived_after_ms = self.request
            .filter(|r| self.step_stop_request && doorway_choke_on() && !r.confirmed && r.path == RequestPath::Point && !r.leap && !r.spin)
            .map(|r| {
                let settle = (self.heartbeat.last_round_trip_ms.unwrap_or(0) / 2 + 80).clamp(80, 240);
                r.sent_ms.saturating_add(self.travel_ms(&r)).saturating_add(settle)
            });
        MovementView {
            session_start: Some(session_start),
            confirmed: self.confirmed.map(|(p, _)| point(p)),
            placement_epoch: self.placement_epoch,
            display_confirmed_ground: self.display_confirmed_ground,
            ground_assignment: self.ground.assignment,
            ground_leg: self.ground.accepted,
            settlement_request: None,
            resting: self.resting(),
            path,
            finishing_stride: finishing.is_some(),
            moving: self.request.is_some(),
            running: self.request.and_then(|r| self.motion(true, r.run)).is_some_and(|m| m.locomotion == locomotion::Locomotion::Run),
            travel,
            standing: locomotion::Locomotion::choose(false, false, self.in_town, false),
            life: self.life,
            can_resurrect: self.life == LifeState::Dead && !self.hardcore && !self.ended,
            arrived_after_ms,
        }
    }
}

fn planner_cell(planner: &d2r_game::click_path::WalkPlanner, a: [u16; 2]) -> d2r_game::path::Cell {
    [(i64::from(a[0]) - planner.origin[0]) as i32, (i64::from(a[1]) - planner.origin[1]) as i32]
}

fn planner_act(planner: &d2r_game::click_path::WalkPlanner, c: d2r_game::path::Cell) -> Option<[u16; 2]> {
    Some([
        u16::try_from(i64::from(c[0]) + planner.origin[0]).ok()?,
        u16::try_from(i64::from(c[1]) + planner.origin[1]).ok()?,
    ])
}

fn unit_occupancy(planner: &d2r_game::click_path::WalkPlanner, units: &[([u16; 2], bool)]) -> d2r_game::path::Occupancy {
    use d2r_game::path::{Occupancy, UnitSize, mask};
    let mut presence = Occupancy::default();
    for &(at, big) in units {
        presence.add_unit(
            planner_cell(planner, at),
            if big { UnitSize::Small } else { UnitSize::None },
            mask::NO_PATH,
        );
    }
    presence
}

/// Detect a 2-subtile-wide doorway, staircase, or bridge neck whose jamb `closed` was clipped during
/// `walk_step` and return pass-through cells across the passage toward `goal`.
fn wide_doorway_choke_targets(
    planner: &d2r_game::click_path::WalkPlanner,
    from: [u16; 2],
    goal: [u16; 2],
    closed: [u16; 2],
    move_mask: u16,
    units: &[([u16; 2], bool)],
) -> Vec<[u16; 2]> {
    use d2r_game::path::{Cell, PLAYER_SIZE, WithUnits, blocked};
    let presence = unit_occupancy(planner, units);
    let grid = WithUnits { base: &*planner.grid, units: &presence, ignore: None };
    let (fc, gc, cc) = (planner_cell(planner, from), planner_cell(planner, goal), planner_cell(planner, closed));
    let open = |c: Cell| !blocked(&grid, c, PLAYER_SIZE, move_mask);
    let mut out = Vec::new();
    for [dx, dz] in [[-1, 0], [1, 0], [0, -1], [0, 1]] {
        let c1 = [cc[0] + dx, cc[1] + dz];
        let c2 = [c1[0] + dx, c1[1] + dz];
        let opp = [c2[0] + dx, c2[1] + dz];
        if !open(c1) || !open(c2) || open(opp) {
            continue;
        }
        let passage = if dx != 0 { 1usize } else { 0usize };
        let open_sides = |c: Cell| {
            let mut m = c;
            m[passage] -= 1;
            let mut p = c;
            p[passage] += 1;
            open(m) && open(p)
        };
        if !open_sides(c1) || !open_sides(c2) {
            continue;
        }
        let sgn = (gc[passage] - fc[passage]).signum();
        if sgn == 0 || (gc[passage] - c1[passage]) * sgn <= 0 {
            continue;
        }
        let mut far1 = c1;
        far1[passage] += sgn;
        let mut far2 = c2;
        far2[passage] += sgn;
        for cand in [far1, far2, c1, c2] {
            if cand != fc && open(cand) && let Some(act) = planner_act(planner, cand) && !out.contains(&act) {
                out.push(act);
            }
        }
    }
    out
}

/// Candidate slide targets around an obstacle corner when `walk_step` stalled with zero progress
/// (`stand == from`) on `closed`. Prefers smooth forward-progressing cells closer to `goal`.
fn corner_slide_targets(
    planner: &d2r_game::click_path::WalkPlanner,
    from: [u16; 2],
    goal: [u16; 2],
    closed: [u16; 2],
    move_mask: u16,
    units: &[([u16; 2], bool)],
) -> Vec<[u16; 2]> {
    use d2r_game::path::{Cell, PLAYER_SIZE, WithUnits, blocked};
    let presence = unit_occupancy(planner, units);
    let grid = WithUnits { base: &*planner.grid, units: &presence, ignore: None };
    let (fc, gc, _cc) = (planner_cell(planner, from), planner_cell(planner, goal), planner_cell(planner, closed));
    let (gdx, gdy) = (i64::from(gc[0] - fc[0]), i64::from(gc[1] - fc[1]));
    let base_d2 = gdx * gdx + gdy * gdy;
    let open = |c: Cell| !blocked(&grid, c, PLAYER_SIZE, move_mask);
    let mut ranked: Vec<(bool, i64, i64, Cell)> = Vec::new();
    for dy in -3..=3_i32 {
        for dx in -3..=3_i32 {
            if dx == 0 && dy == 0 {
                continue;
            }
            let c = [fc[0] + dx, fc[1] + dy];
            if !open(c) {
                continue;
            }
            let dot = i64::from(dx) * gdx + i64::from(dy) * gdy;
            let lateral_clear = dot == 0
                && dx.abs().max(dy.abs()) == 1
                && open([c[0] + gdx.signum() as i32, c[1] + gdy.signum() as i32]);
            if dot <= 0 && !lateral_clear {
                continue;
            }
            let (rx, ry) = (i64::from(gc[0] - c[0]), i64::from(gc[1] - c[1]));
            let d2 = rx * rx + ry * ry;
            let cross = (i64::from(dx) * gdy - i64::from(dy) * gdx).abs();
            ranked.push((d2 >= base_d2, d2, cross, c));
        }
    }
    ranked.sort_unstable_by_key(|&(not_closer, d2, cross, _)| (not_closer, d2, cross));
    let mut out = Vec::new();
    for (_, _, _, c) in ranked.into_iter().take(16) {
        if let Some(act) = planner_act(planner, c) && !out.contains(&act) {
            out.push(act);
        }
    }
    out
}

/// Recovery targets when `player_path` returned `NoPath` for `from != goal`:
/// - When `goal` is blocked, project onto the nearest open walkable cell making strictly positive
///   forward progress along `from -> goal` (prevents stalling when clicking/holding into fences,
///   tents, staircase walls, or bridge railings without veering sideways on head-on wall clicks).
/// - When `goal` is open on the far side of a wall face, try a verified corner leg around the wall.
fn no_path_recovery_targets(
    planner: &d2r_game::click_path::WalkPlanner,
    from: [u16; 2],
    goal: [u16; 2],
    move_mask: u16,
    units: &[([u16; 2], bool)],
) -> Vec<[u16; 2]> {
    use d2r_game::path::{Cell, PLAYER_ASTAR_RADIUS, PLAYER_SIZE, WithUnits, blocked};
    let presence = unit_occupancy(planner, units);
    let grid = WithUnits { base: &*planner.grid, units: &presence, ignore: None };
    let (fc, gc) = (planner_cell(planner, from), planner_cell(planner, goal));
    let (gdx, gdy) = (i64::from(gc[0] - fc[0]), i64::from(gc[1] - fc[1]));
    let open = |c: Cell| !blocked(&grid, c, PLAYER_SIZE, move_mask);
    let mut out = Vec::new();
    if !open(gc) {
        let mut ranked: Vec<(i64, i64, Cell)> = Vec::new();
        let mut consider = |c: Cell| {
            if c == fc || !open(c) {
                return;
            }
            let (dx, dy) = (i64::from(c[0] - fc[0]), i64::from(c[1] - fc[1]));
            let dot = dx * gdx + dy * gdy;
            if dot <= 0 {
                return;
            }
            let (rx, ry) = (i64::from(gc[0] - c[0]), i64::from(gc[1] - c[1]));
            let d2 = rx * rx + ry * ry;
            ranked.push((d2, -dot, c));
        };
        for dy in -6..=6_i32 {
            for dx in -6..=6_i32 {
                if dx * dx + dy * dy <= 36 {
                    consider([gc[0] + dx, gc[1] + dy]);
                }
            }
        }
        for dy in -3..=3_i32 {
            for dx in -3..=3_i32 {
                if dx != 0 || dy != 0 {
                    consider([fc[0] + dx, fc[1] + dy]);
                }
            }
        }
        ranked.sort_unstable_by_key(|&(d2, neg_dot, _)| (d2, neg_dot));
        for (_, _, c) in ranked.into_iter().take(16) {
            if let Some(act) = planner_act(planner, c) && !out.contains(&act) {
                out.push(act);
            }
        }
        return out;
    }
    let d2 = gdx * gdx + gdy * gdy;
    let r2 = i64::from(PLAYER_ASTAR_RADIUS * PLAYER_ASTAR_RADIUS);
    if d2 <= r2 {
        if let Some((corner, _)) = d2r_game::click_path::wall_corner_leg(&grid, fc, gc)
            && let Some(act) = planner_act(planner, corner)
        {
            out.push(act);
        } else {
            // When the 200-node reverse search cannot clear a finite fence in open terrain,
            // run a bounded wider reverse search from the open goal back to the hero and take
            // the farthest corner cell with a clear ray to the goal (plus fallback waypoints
            // along the same detour in case walk_step clips a diagonal corner).
            let reverse = d2r_game::path::find_path_masked(&grid, gc, fc, PLAYER_SIZE, move_mask, 1536);
            if reverse.reached {
                let mut corner = None;
                let mut after_corner = Vec::new();
                let mut cur = gc;
                let mut past_ray = false;
                for &point in &reverse.points {
                    while cur != point {
                        cur = [cur[0] + (point[0] - cur[0]).signum(), cur[1] + (point[1] - cur[1]).signum()];
                        if cur == fc {
                            break;
                        }
                        if !past_ray {
                            if d2r_game::path::ray_trace(&grid, cur, gc, PLAYER_SIZE, move_mask).0 {
                                corner = Some(cur);
                            } else {
                                past_ray = true;
                            }
                        }
                        if past_ray {
                            let (cdx, cdy) = (i64::from(cur[0] - fc[0]), i64::from(cur[1] - fc[1]));
                            if cdx * cdx + cdy * cdy <= r2 {
                                after_corner.push(cur);
                            }
                        }
                    }
                    if cur == fc {
                        break;
                    }
                }
                if let Some(c) = corner {
                    let (cdx, cdy) = (i64::from(c[0] - fc[0]), i64::from(c[1] - fc[1]));
                    if cdx * cdx + cdy * cdy <= r2 && let Some(act) = planner_act(planner, c) {
                        out.push(act);
                    }
                }
                for c in after_corner {
                    if let Some(act) = planner_act(planner, c) && !out.contains(&act) {
                        out.push(act);
                    }
                }
            }
        }
    } else if let Some(leg) = planner.far_detour_leg(from, goal) {
        out.push(leg);
    }
    out
}

/// The headless live check (`D2R_MOVE_SCRIPT`).
pub mod script;
/// Locomotion mode, speed and clip rate.
pub mod locomotion;
/// The other player units of the world frame.
pub mod others;
/// The server's objects in the walk grid.
pub mod objects;
/// The server's other units in the hero's path.
pub mod units;
/// The headless live duo check of the other player tracker (`D2R_MOVE_SCRIPT=watch|past:S`).
pub mod duo;
/// The duo's walk-out along another player's server points (HOST POLICY).
pub(crate) mod trail;
/// The headless live check of a held walk / run (`D2R_MOVE_SCRIPT=hold:S`).
pub mod hold;
pub(crate) mod pacing;
// Replay camp movement requests with `D2R_STALL_GRID`.
#[cfg(test)]
mod stall_probe;
// Replay camp movement requests with `D2R_HOME_GRID`.
#[cfg(test)]
mod home_probe;

/// crates/client-split: the drift test plan collision (moved unchanged from `tests`), built outside cfg(test)
/// so the bin's tests (play/approach.rs) reach it; `tests` re-exports it.
#[doc(hidden)]
pub mod test_support {
    /// drift test plan collision: act sub-tiles 4900..5100 x 4950..5050, `wall(x, y)` blocked (act sub-tiles).
    pub fn planner(wall: impl Fn(i32, i32) -> bool) -> d2r_game::click_path::WalkPlanner {
        let (w, h, origin) = (200u32, 100u32, [4900i64, 4950]);
        let mut flags = vec![0u16; (w * h) as usize];
        for z in 0..h as i32 {
            for x in 0..w as i32 {
                if wall(x + origin[0] as i32, z + origin[1] as i32) {
                    flags[(z as u32 * w + x as u32) as usize] = d2r_game::path::mask::WALL;
                }
            }
        }
        let grid = d2r_game::walkability::CollisionGrid { width: w, height: h, flags, known: vec![1; (w * h) as usize], sha256: String::new() };
        d2r_game::click_path::WalkPlanner { grid: std::sync::Arc::new(grid), origin }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use d2_gs::movement::UnitUpdate;

    const ME: u32 = 7;
    const SORC: u8 = 1;
    /// AUTHORED rows in the installed column layout (walk 6, run 9 as the public classic charstats).
    const CHARSTATS_TXT: &str = "class\tWalkVelocity\tRunVelocity\nAmazon\t6\t9\nSorceress\t6\t9\nNecromancer\t6\t9\nPaladin\t6\t9\nBarbarian\t6\t9\nExpansion\t\t\nDruid\t6\t9\nAssassin\t6\t9\n";

    fn lane() -> MovementLane {
        let mut l = MovementLane::new(Some(Velocities::parse(CHARSTATS_TXT).unwrap()), true, false);
        l.set_context(Some(SORC), false);
        // the classic tolerance pins below; the drift tests and the soak turn it on
        l.drift_correct = false;
        // the move tests turn the classic travel verify on
        l.classic = false;
        // the tests turn the strict sync on
        l.strict = false;
        // the Round 68 tests turn the beyond-tolerance blend on; the others pin the classic report
        l.sync_blend = false;
        l
    }

    /// A tolerated 0x96 during a walk blends out the drift without a jump.
    #[test]
    fn the_server_point_trails_the_drawn_hero_by_one_round_trip() {
        let mut l = lane();
        let at = Position { x: 5000, y: 5000 };
        assert_eq!(l.server_point(0), None);
        l.confirmed = Some((at, 0));
        assert_eq!(l.server_point(50), Some([5000., 5000.]), "standing");
        l.request_move(Position { x: 5020, y: 5000 }, true, Some(1), Some(at), 100).unwrap();
        l.heartbeat.last_round_trip_ms = Some(200);
        assert_eq!(l.server_point(900), l.predicted(700));
        assert_ne!(l.server_point(900), l.predicted(900));
    }

    #[test]
    fn a_tolerated_verify_blends_the_drift_out() {
        let mut l = MovementLane { drift_correct: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5040, 5000), false, Some(ME), Some(start), 0).unwrap();
        let t = 2000;
        let drawn = l.predicted(t).unwrap();
        assert!((drawn[0] - 5018.75).abs() < 0.01, "{drawn:?}");
        // the server is 2 behind (within the walk tolerance 5)
        verify(&mut l, at(5017, 5000), t);
        assert_eq!(l.predicted(t), Some(drawn), "no jump at the verify");
        assert_eq!((l.verifies_tolerated, l.drift_blends), (1, 1));
        let view = focus_at(&l, t).unwrap();
        assert!((view[0] - drawn[0]).abs() < 0.01, "the window's focus is continuous too: {view:?}");
        // 1.75 subtiles at 2 per second: 875 ms; afterwards the drawn hero walks the server's path
        let later = l.predicted(t + 1000).unwrap();
        assert!((later[0] - (5017. + 9.375)).abs() < 0.01, "{later:?}");
        let mid = l.predicted(t + 400).unwrap();
        assert!(mid[0] > 5017. + 9.375 * 0.4 && mid[0] < drawn[0] + 9.375 * 0.4, "{mid:?}");
        // a new request continues from the drawn point and drops the blend
        let now = t + 500;
        let d = l.predicted(now).unwrap();
        l.request_move(at(5060, 5000), false, Some(ME), Some(at(5017, 5000)), now).unwrap();
        assert_eq!(l.predicted(now), Some(d));
        assert_eq!(l.path().unwrap().blend_ms, 0);
        // the off switch keeps the classic drawn point
        let mut off = lane();
        verify(&mut off, start, 0);
        off.request_move(at(5040, 5000), false, Some(ME), Some(start), 0).unwrap();
        verify(&mut off, at(5017, 5000), t);
        assert_eq!(off.predicted(t + 1000), Some([5018.75 + 9.375, 5000.]));
    }

    pub(crate) use super::test_support::planner;

    /// A walk follows the server's path around a short wall (see the module note "Server route").
    /// The planner supplies the route and its length determines the travel time. A server point
    /// on the route keeps the waypoints still ahead. Without a planner the path stays straight.
    #[test]
    fn a_walk_draws_the_server_route_around_a_wall() {
        let wall = |x: i32, y: i32| y == 5005 && (4995..5006).contains(&x);
        let mut l = MovementLane { planner: Some(planner(wall)), ..lane() };
        let start = at(5000, 5000);
        let target = at(5000, 5010);
        verify(&mut l, start, 0);
        l.request_move(target, false, Some(ME), Some(start), 0).unwrap();
        let r = l.request.unwrap();
        let server = l.planner.as_ref().unwrap().server_path([5000, 5000], [5000, 5010]).unwrap();
        assert_eq!(server.points.last(), Some(&[5000, 5010]), "{server:?}");
        let expect: Vec<[f32; 2]> = server.points[..server.points.len() - 1].iter().map(|&[x, y]| [f32::from(x), f32::from(y)]).collect();
        assert!(!expect.is_empty() && r.route.points() == &expect[..], "{:?} vs {expect:?}", r.route);
        let length = r.route.length(point(start), point(target));
        assert!(length > 12., "around the wall: {length}");
        let speed = l.speed(false).unwrap();
        // The frame law loses at most one frame's step per path point
        let (continuous, points) = ((length / speed * 1000.) as u64, server.points.len() as u64);
        assert!(l.travel_ms(&r) >= continuous && l.travel_ms(&r) <= continuous + 40 * (points + 1), "{} vs {continuous} with {points} points", l.travel_ms(&r));
        let old = MovementLane { frame_law: false, request: l.request, ..lane() };
        assert_eq!(old.travel_ms(&r), continuous);
        // every drawn sample stays off the wall, and the walk ends on the target
        let end = l.travel_ms(&r);
        for t in (0..=end).step_by(10) {
            let p = l.predicted(t).unwrap();
            let c = [p[0].round() as i32, p[1].round() as i32];
            assert!(!wall(c[0], c[1]), "{t} ms: {p:?} on the wall");
        }
        assert_eq!(l.predicted(end + 1), Some(point(target)));
        // a path anchored on a waypoint (a rebase on a server point) draws on through the rest of the route
        let mid = server.points[expect.len() / 2];
        let mid_at = at(mid[0], mid[1]);
        l.anchor = Some((point(mid_at), end / 2));
        let path = l.path().unwrap();
        assert_eq!(path.from, point(mid_at));
        let rest: Vec<[f32; 2]> = expect[expect.len() / 2 + 1..].to_vec();
        assert_eq!(path.via.points(), &rest[..]);
        // the same walk without a planner draws the straight line
        let mut straight = lane();
        verify(&mut straight, start, 0);
        straight.request_move(target, false, Some(ME), Some(start), 0).unwrap();
        assert!(straight.request.unwrap().route.is_empty());
        assert_eq!(straight.predicted(500).unwrap()[0], 5000.);
        // a blocked start sub-tile (the plan collision disagrees with the server) keeps the line (HOST POLICY)
        let mut blocked = MovementLane { planner: Some(planner(|x, y| (x, y) == (5000, 5000) || wall(x, y))), ..lane() };
        verify(&mut blocked, start, 0);
        blocked.request_move(target, false, Some(ME), Some(start), 0).unwrap();
        assert!(blocked.request.unwrap().route.is_empty());
    }

    /// A frame that comes within the
    /// velocity vector's larger component of the path point lands on it and loses the rest of its step.
    #[test]
    fn a_path_point_ends_the_frame_on_it() {
        // a straight line: 26 whole steps of 0.375 reach 9.75, the 27th frame lands (continuous: 26.67 frames)
        assert_eq!(frame_walk([0., 0.], &[[10., 0.]], 0.375, f64::INFINITY), ([10., 0.], Some(27)));
        assert_eq!(frame_walk([0., 0.], &[[10., 0.]], 0.375, 26.).0, [9.75, 0.]);
        assert_eq!(frame_walk([0., 0.], &[[10., 0.]], 0.375, 26.5).0, [9.875, 0.], "linear inside the landing frame");
        // three legs of 3 at 0.625 per frame: four steps reach 2.5, the fifth lands; 15 frames instead of 14.4
        let legs = [[3., 0.], [3., 3.], [6., 3.]];
        assert_eq!(frame_walk([0., 0.], &legs, 0.625, f64::INFINITY), ([6., 3.], Some(15)));
        assert_eq!(frame_walk([0., 0.], &legs, 0.625, 4.5).0, [2.75, 0.]);
        assert_eq!(frame_walk([0., 0.], &legs, 0.625, 5.).0, [3., 0.]);
        assert_eq!(frame_walk([0., 0.], &legs, 0.625, 6.).0, [3., 0.625], "the next leg starts with a whole step");
        // a diagonal: the larger component of a step of 1 is 0.71, so the third frame lands from 0.59 away
        assert_eq!(frame_walk([0., 0.], &[[2., 2.]], 1., f64::INFINITY), ([2., 2.], Some(3)));
        // a point the unit stands on is skipped; no step, no arrival
        assert_eq!(frame_walk([1., 1.], &[[1., 1.], [1., 2.]], 0.5, f64::INFINITY), ([1., 2.], Some(2)));
        assert_eq!(frame_walk([1., 1.], &[[1., 2.]], 0., 9.), ([1., 1.], None));
        // the drawn path: the same law on the session clock (40 ms frames), and the continuous path without it
        let via = Via::of([[3., 0.], [3., 3.]]).unwrap();
        let p = PredictedPath { from: [0., 0.], since_ms: 100, to: [6., 3.], speed: 0.625 * 25., via, frames: true, ..PredictedPath::default() };
        assert_eq!(p.at(100. + 4.5 * 40.), [2.75, 0.]);
        assert_eq!(p.at(100. + 15. * 40.), [6., 3.]);
        assert_ne!(p.at(100. + 14.5 * 40.), [6., 3.]);
        let old = PredictedPath { frames: false, ..p };
        assert_eq!(old.at(100. + 14.4 * 40. + 1.), [6., 3.]);
    }

    /// The drawn frames are the fixed
    /// point positions of the server's walk ([`d2r_game::walk_step::walk`]) on the same path at the same
    /// velocity, and the direction table changes the frame count of a long line by at most one frame.
    #[test]
    fn the_drawn_frames_are_the_servers_fixed_point_positions() {
        use d2r_game::path::{mask, UnitSize};
        use d2r_game::walk_step::{walk, Trace};
        let grid = d2r_game::walkability::CollisionGrid { width: 200, height: 200, flags: vec![0; 40_000], known: vec![1; 40_000], sha256: String::new() };
        let drawn = |p: [i64; 2]| [((p[0] - 0x8000) as f64 / 65_536.) as f32, ((p[1] - 0x8000) as f64 / 65_536.) as f32];
        let mut most = 0;
        for (velocity, points) in [(3717, vec![[60, 53], [71, 80], [40, 90], [41, 91], [100, 20]]), (2304, vec![[150, 51]]), (2995, vec![[51, 50], [52, 52], [53, 55], [20, 120]]), (4096, vec![[190, 190]])] {
            let mut trace = Trace::new();
            let w = walk(&grid, [50, 50], &points, UnitSize::Small, mask::PLAYER_PATH, velocity, Some(&mut trace));
            assert_eq!(w.how, d2r_game::walk_step::WalkEnd::Arrived);
            let floats: Vec<[f32; 2]> = points.iter().map(|&[x, y]| [x as f32, y as f32]).collect();
            let step = velocity as f32 / 4096.;
            for (f, &p) in trace.iter().enumerate() {
                assert_eq!(frame_walk_table([50., 50.], &floats, step, (f + 1) as f64).0, drawn(p), "velocity {velocity} frame {}", f + 1);
            }
            let table = frame_walk_table([50., 50.], &floats, step, f64::INFINITY);
            assert_eq!(table, (*floats.last().unwrap(), Some(w.frames)));
            let exact = frame_walk_exact([50., 50.], &floats, step, f64::INFINITY).1.unwrap();
            most = most.max(table.1.unwrap().abs_diff(exact));
            eprintln!("velocity {velocity}: {} frames with the table, {exact} with the exact direction", w.frames);
        }
        assert!(most <= 1, "{most}");
    }

    /// The unit parity trace waits for a plan that arrived in the current placement (after a travel the
    /// previous level's plan is still set while the new level's units are streamed).
    #[test]
    fn the_unit_parity_trace_waits_for_the_new_levels_plan() {
        let mut l = lane();
        let camp = planner(|_, _| false);
        l.set_plan_collision(Some(camp.clone()), 0);
        assert_eq!(l.plan_epoch, Some(l.placement_epoch));
        l.observe(&WorldEvent::ActLoaded { act: 4, area: 109, seed: 1 }, None, Some(ME), 10);
        l.set_plan_collision(Some(camp.clone()), 20);
        assert_ne!(l.plan_epoch, Some(l.placement_epoch), "the camp's plan after the travel");
        l.set_plan_collision(Some(planner(|_, _| false)), 30);
        assert_eq!(l.plan_epoch, Some(l.placement_epoch), "the new level's plan");
        l.set_plan_collision(None, 40);
        assert_eq!(l.plan_epoch, None);
    }

    /// A run request through a route is drawn in frames, and its travel time is the frame count.
    #[test]
    fn a_route_request_is_drawn_in_frames() {
        let wall = |x: i32, y: i32| y == 5005 && (4998..=5006).contains(&x);
        let mut l = MovementLane { planner: Some(planner(wall)), ..lane() };
        assert!(l.frame_law, "on by default");
        let (start, target) = (at(5000, 5000), at(5000, 5010));
        verify(&mut l, start, 0);
        l.request_move(target, true, Some(ME), Some(start), 0).unwrap();
        let r = l.request.unwrap();
        assert!(!r.route.is_empty());
        let path = l.path().unwrap();
        assert!(path.frames);
        let points: Vec<[f32; 2]> = r.route.points().iter().copied().chain(std::iter::once(point(r.target))).collect();
        let step = l.request_speed(&r).unwrap() / 25.;
        let frames = frame_walk(r.start, &points, step, f64::INFINITY).1.unwrap();
        assert_eq!(l.travel_ms(&r), u64::from(frames) * 40);
        let continuous = r.route.length(r.start, point(r.target)) / step;
        assert!(f64::from(frames) > f64::from(continuous), "{frames} frames against {continuous} continuous");
        // the drawn hero is on the frame law's point at every frame and stands on the target at the last one
        for f in 0..=frames {
            assert_eq!(l.predicted(u64::from(f) * 40), Some(frame_walk(r.start, &points, step, f64::from(f)).0), "frame {f}");
        }
        assert_eq!(l.predicted(u64::from(frames) * 40), Some(point(r.target)));
        assert_ne!(l.predicted(u64::from(frames - 1) * 40), Some(point(r.target)));
    }

    /// A re-request while the hero is drawn on
    /// a diagonal step past a wall corner has a path at every moment of the route, and never the straight line.
    #[test]
    fn a_re_request_starts_on_the_heros_own_sub_tile() {
        // a wall beside the diagonal x + y = 10010 the hero runs on: the player's pattern does not fit on x + y = 10009
        let wall = |x: i32, y: i32| (10007..=10008).contains(&(x + y)) && (4990..=5020).contains(&x);
        let plan = planner(wall);
        let closed = |c: [u16; 2]| plan.server_path(c, c).is_none();
        let cell = |p: [f32; 2], f: fn(f32) -> f32| [f(p[0]) as u16, f(p[1]) as u16];
        assert!(!closed([5000, 5010]) && closed([5000, 5009]) && closed([5000, 5008]) && !closed([5000, 5000]));
        let (start, target, next) = (at(4996, 5014), at(5014, 4996), at(5000, 5000));
        let (mut floored, mut asked) = (0, 0);
        for t in (0..4000).step_by(10) {
            let mut l = MovementLane { planner: Some(planner(wall)), strict: true, ..lane() };
            verify(&mut l, start, 0);
            l.request_move(target, true, Some(ME), Some(start), 0).unwrap();
            let first = l.request.unwrap();
            assert!(l.path().unwrap().frames);
            if t >= l.travel_ms(&first) {
                break;
            }
            let drawn = l.request_focus(t).unwrap();
            floored += u32::from(closed(cell(drawn, f32::floor)));
            let cells = l.start_cells(drawn, t);
            assert!(!closed(cells[0]), "{t} ms: drawn {drawn:?} starts on the closed {:?}", cells[0]);
            // the click behind the wall: every frame of the new path stands on an open sub-tile
            if l.request_move(next, true, Some(ME), Some(start), t).is_err() {
                continue;
            }
            asked += 1;
            let r = l.request.unwrap();
            for f in 0..=l.travel_ms(&r) / 40 {
                let p = l.predicted(t + f * 40).unwrap();
                assert!(!closed(cell(p, f32::round)), "{t} ms: frame {f} of the path from the drawn {drawn:?} stands in the wall at {p:?}");
            }
        }
        assert!(floored > 0, "the route passes a point whose floor is a closed sub-tile");
        assert!(asked > 20, "{asked}");
        // with no request: the rounded sub-tile, then the others the point touches
        let l = MovementLane { planner: Some(planner(wall)), strict: true, ..lane() };
        assert_eq!(l.start_cells([5006.6, 5006.4], 0), [[5007, 5006], [5006, 5006], [5006, 5007], [5007, 5007]]);
    }

    /// The polyline walks at the path speed and stops at its end.
    #[test]
    fn a_route_path_walks_its_waypoints() {
        let via = Via::of([[10., 0.], [10., 10.]]).unwrap();
        let p = PredictedPath { from: [0., 0.], since_ms: 0, to: [0., 10.], speed: 10., via, ..PredictedPath::default() };
        assert_eq!(p.at(500.), [5., 0.]);
        assert_eq!(p.at(1500.), [10., 5.]);
        assert_eq!(p.at(2500.), [5., 10.]);
        assert_eq!(p.at(9000.), [0., 10.]);
        assert_eq!(via.length([0., 0.], [0., 10.]), 30.);
        assert_eq!(via.ahead_of([0., 0.], [0., 10.], [10., 3.]).points(), &[[10., 10.]]);
        assert_eq!(via.ahead_of([0., 0.], [0., 10.], [10., 0.]).points(), &[[10., 10.]], "on a waypoint: past it");
        assert!(Via::of((0..=VIA_MAX).map(|i| [i as f32, 0.])).is_none());
    }

    #[test]
    fn a_tolerated_arrival_settles_without_jumping_and_reassign_remains_immediate() {
        let mut l = MovementLane { drift_correct: true, ..lane() };
        let start = at(5000, 5000);
        let target = at(5010, 5000);
        let server_stop = at(5009, 5001);
        verify(&mut l, start, 1);
        l.request_move(target, true, Some(ME), Some(start), 100).unwrap();
        let arrival = 100 + l.travel_ms(&l.request.unwrap()) + 1;
        let before = focus_at(&l, arrival);
        assert_eq!(before, Some(point(target)));
        verify(&mut l, server_stop, arrival);
        assert_eq!(focus_at(&l, arrival), before);
        assert_eq!(l.view(std::time::Instant::now()).confirmed, Some(point(server_stop)));
        assert!(!l.moving());
        assert_eq!(focus_at(&l, arrival + 1_000), Some(point(server_stop)));
        assert_eq!(l.rate.corrections, 0);
        assert!(!l.tick(Some(ME), arrival + 1_001).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_) | MoveCommand::RequestReassign { .. })));

        l.request_move(target, true, Some(ME), Some(server_stop), arrival + 1_002).unwrap();
        let reassign = at(5070, 5070);
        let received = arrival + 1_003;
        verify(&mut l, reassign, received);
        assert!(l.pending_sync.is_some());
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: reassign }, Some(reassign), Some(ME), received);
        assert_eq!(focus_at(&l, received), Some(point(reassign)));
        assert!(!l.tick(Some(ME), received).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))));
    }

    #[test]
    fn depletion_during_a_confirmed_final_stride_walks_only_the_remaining_distance() {
        use locomotion::Locomotion::{Neutral, Run, TownNeutral, TownWalk, Walk};
        for (town, walk, standing) in [(false, Walk, Neutral), (true, TownWalk, TownNeutral)] {
            let mut l = MovementLane { drift_correct: true, ..lane() };
            l.set_context(Some(SORC), town);
            let start = at(5000, 5000);
            let goal = at(5007, 5000);
            verify(&mut l, start, 0);
            l.request_move(goal, true, Some(ME), Some(start), 100).unwrap();
            verify(&mut l, goal, 470);
            assert!(!l.moving());
            assert_eq!(l.finishing_gait().unwrap().1.locomotion, Run);
            let drawn = l.predicted(510).unwrap();
            let zero = WorldEvent::WalkVerified { position: goal, stamina: 0, target_offset: [0, 0] };
            l.observe(&zero, Some(goal), Some(ME), 510);
            l.set_body(true, locomotion::SpeedStats::default());
            l.tick(Some(ME), 510);
            let (path, motion) = l.finishing_gait().unwrap();
            assert_eq!((path.from, path.to, path.since_ms), (drawn, point(goal), 510));
            assert_eq!((motion.locomotion, path.speed), (walk, 9.375));
            assert_eq!(l.predicted(550), Some([drawn[0] + 0.375, drawn[1]]));
            l.observe(&zero, Some(goal), Some(ME), 550);
            l.tick(Some(ME), 550);
            assert_eq!(l.path(), Some(path));
            let clock = std::time::Instant::now();
            let view = l.view(clock);
            let settled = clock + std::time::Duration::from_millis(750);
            assert_eq!(view.focus(settled), Some(point(goal)));
            assert_eq!(view.locomotion_at(settled), (standing, 1.));
            assert_eq!((l.sent_moves, l.syncs_sent, l.resyncs), (1, 0, 0));
        }
    }

    #[test]
    fn final_verify_settles_at_walk_speed_without_moving_the_confirmed_cell() {
        let mut l = MovementLane { drift_correct: true, ..lane() };
        let first_at = 31_305;
        let run_at = 31_999;
        let fire_bolt_at = 32_431;
        let final_at = 32_954;
        let first_verify = at(5749, 5886);
        let goal = at(5759, 5904);
        let last_verify = at(5758, 5902);
        // Only the observed focus and first verify are known at the first checkpoint. The last
        // run target and the unlogged verify payload between the checkpoints are fixture inputs.
        let seed = at(5748, 5884);
        verify(&mut l, seed, first_at - 150);
        l.request_move(goal, true, Some(ME), Some(seed), first_at - 100).unwrap();
        l.anchor = Some(([5749.06, 5885.33], first_at));
        let first_drawn = focus_at(&l, first_at);
        verify(&mut l, first_verify, first_at);
        assert_eq!(focus_at(&l, first_at), first_drawn);
        assert!(l.moving());
        assert!((333..=341).contains(&l.path().unwrap().blend_ms), "the observed moving blend remains at 2 subtiles/s");
        assert_eq!(l.request_move(goal, true, Some(ME), Some(first_verify), run_at), Ok(MoveCommand::Run(goal)));

        // The outgoing cast writes a skill packet and announces presentation. It sends no
        // position to this lane. The same run is still active as the cast press is issued.
        let zero = std::time::Instant::now();
        let instant = |ms| zero + std::time::Duration::from_millis(ms);
        assert_eq!(l.view(zero).locomotion_at(instant(fire_bolt_at)).0, locomotion::Locomotion::Run);
        let drawn = focus_at(&l, final_at);
        assert_eq!(drawn, Some(point(goal)));
        assert_eq!(l.view(zero).locomotion_at(instant(final_at)).0, locomotion::Locomotion::Neutral);

        verify(&mut l, last_verify, final_at);
        assert_eq!(l.view(zero).confirmed, Some(point(last_verify)));
        assert_eq!(focus_at(&l, final_at), drawn, "the hero and camera stay continuous at the verify");
        assert!(!l.moving() && !l.view(zero).running);
        let stationary = l.path().unwrap();
        assert_eq!(stationary.from, stationary.to);
        assert_eq!(stationary.blend, [1., 2.]);
        assert_eq!(stationary.blend_ms, 239);
        let middle = focus_at(&l, final_at + 100);
        assert_ne!(middle, drawn);
        assert_ne!(middle, Some(point(last_verify)));
        verify(&mut l, last_verify, final_at + 100);
        assert_eq!(l.path(), Some(stationary), "a stationary repeat does not restart the blend");
        assert_eq!(focus_at(&l, final_at + 100), middle);
        assert_eq!(focus_at(&l, final_at + 239), Some(point(last_verify)));
        assert_eq!(l.view(zero).locomotion_at(instant(final_at + 100)).0, locomotion::Locomotion::Neutral);

        assert!(!l.tick(Some(ME), final_at + 110).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_) | MoveCommand::RequestReassign { .. })));
        let placement = at(5759, 5889);
        let when = final_at + 120;
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: placement }, Some(placement), Some(ME), when);
        assert_eq!(focus_at(&l, when), Some(point(placement)), "an actual reassign supersedes settling immediately");
        assert_eq!(l.view(zero).confirmed, Some(point(placement)));
        assert!(l.path().is_none());
    }

    /// An NPC walk that outlives its drawn path writes no 0x5F.
    #[test]
    fn an_expired_npc_walk_sends_no_own_point_0x5f() {
        let mut l = MovementLane { strict: true, ..lane() };
        l.set_context(Some(SORC), true);
        let from = at(4327, 5760);
        verify(&mut l, from, 121_000);
        let req = |l: &mut MovementLane| {
            l.request = Some(Request { from, start: point(from), target: at(4370, 5692), sent_target: at(4370, 5692), run: false, sent_ms: 121_508, path: RequestPath::Point, confirmed: false, written_point: None, route: Via::default(), leap: false, speed: 0., spin: false, base_speed: 0., server_resumed: false });
        };
        req(&mut l);
        l.npc_walk = true;
        let late = 121_508 + 60_000;
        assert!(l.tick(Some(ME), late).iter().all(|c| !matches!(c, MoveCommand::UpdatePlayerPos(_))), "no own point for an NPC walk");
        // a plain point walk keeps the strict own-point sync
        let mut p = MovementLane { strict: true, ..lane() };
        p.set_context(Some(SORC), true);
        verify(&mut p, from, 121_000);
        req(&mut p);
        assert!(p.tick(Some(ME), late).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))), "a point walk still reports");
        // Opening the menu before walk expiry still suppresses the report.
        let mut g = MovementLane { strict: true, ..lane() };
        g.set_context(Some(SORC), true);
        verify(&mut g, from, 121_000);
        req(&mut g);
        g.npc_walk = true;
        g.unit_walk_expiry = true;
        g.end_npc_approach();
        assert!(g.request.is_some() && !g.npc_walk, "the drawn walk goes on");
        assert!(g.tick(Some(ME), late).iter().all(|c| !matches!(c, MoveCommand::UpdatePlayerPos(_))), "no own point after the menu opened");
    }

    /// A verify at the settle goal keeps the blend and suppresses a 0x5F for the intermediate position.
    #[test]
    fn a_verify_on_the_drift_goal_mid_blend_sends_no_0x5f() {
        let mut l = MovementLane { drift_correct: true, strict: true, classic_sync: true, ..lane() };
        l.heartbeat.last_round_trip_ms = Some(44);
        let server = at(4600, 5618);
        let t = 683_362;
        l.confirmed = Some((server, t));
        l.anchor = Some((point(server), t));
        l.request = None;
        l.drift = Some(Drift { offset: [6., -10.], ms: 1244, visual_offset: [6., -10.], visual_ms: 1244, anchor: (point(server), t), finish: None });
        let mid = focus_at(&l, t + 293).unwrap();
        assert!((mid[0] - 4600.).abs() > 3. || (mid[1] - 5618.).abs() > 3., "the hero is still mid-blend: {mid:?}");
        let reports = l.syncs_sent;
        assert_eq!(l.sync(server, t + 293, Some([0, 0])), Sync::Keep, "the server stands on the blend's goal");
        assert_eq!(l.syncs_sent, reports);
        assert!(l.pending_sync.is_none());
        // A server point away from the goal still reports the drawn point (classic report pinned by `lane()`).
        assert!(matches!(l.sync(at(4590, 5632), t + 300, Some([0, 0])), Sync::Report(_)));
        // After the blend the goal rule is inert and the plain tolerance decides.
        assert_eq!(l.drift_goal(t + 1244), None);
    }

    /// A run verify beyond tolerance blends to the server path within `SYNC_BLEND_MAX_MS` without 0x5F.
    #[test]
    fn a_verify_beyond_the_tolerance_blends_onto_the_server_without_0x5f() {
        let mut l = MovementLane { drift_correct: true, strict: true, classic_sync: true, sync_blend: true, ..lane() };
        l.set_context(Some(SORC), true);
        l.heartbeat.last_round_trip_ms = Some(553);
        let start = at(6346, 5408);
        let target = at(6300, 5400);
        verify(&mut l, start, 320_000);
        assert!(matches!(l.request_move(target, true, Some(ME), Some(start), 320_100), Ok(MoveCommand::Run(_))), "a run toward the target (the lane may clip the first leg)");
        // The server stands 14 sub-tiles behind the drawn hero (run tolerance at a 553 ms ping: 4 + 7 = 11).
        let now = 321_729;
        let drawn = focus_at(&l, now).unwrap();
        let server = at((drawn[0] + 14.).round() as u16, drawn[1].round() as u16);
        let reports = l.syncs_sent;
        verify(&mut l, server, now);
        assert_eq!(l.syncs_sent, reports, "no 0x5F above the tolerance");
        assert!(l.pending_sync.is_none());
        assert!(l.tick(Some(ME), now + 1).iter().all(|c| !matches!(c, MoveCommand::UpdatePlayerPos(_))));
        // The blend lands on the server's path (from the server point toward the target) within the cap.
        let landed = focus_at(&l, now + SYNC_BLEND_MAX_MS).unwrap();
        let path = l.request_path().map(|mut p| { p.blend = [0., 0.]; p.blend_ms = 0; p.at((now + SYNC_BLEND_MAX_MS) as f64) }).unwrap();
        assert!((landed[0] - path[0]).hypot(landed[1] - path[1]) < 0.6, "landed {landed:?} on the server path {path:?}");
        assert_eq!(l.view(std::time::Instant::now()).confirmed, Some(point(server)));
        // The same verify with the classic report kept the drawn point and wrote 0x5F.
        let mut c = MovementLane { drift_correct: true, strict: true, classic_sync: true, ..lane() };
        c.set_context(Some(SORC), true);
        c.heartbeat.last_round_trip_ms = Some(553);
        verify(&mut c, start, 320_000);
        c.request_move(target, true, Some(ME), Some(start), 320_100).unwrap();
        verify(&mut c, server, now);
        assert_eq!(c.syncs_sent, reports + 1);
    }

    /// Report gaps of 15..=45 subtiles once before blending. Smaller gaps blend immediately.
    #[test]
    fn a_sync_warp_range_drift_reports_once_before_any_blend() {
        let mut l = MovementLane { drift_correct: true, strict: true, classic_sync: true, sync_blend: true, ..lane() };
        l.set_context(Some(SORC), true);
        l.heartbeat.last_round_trip_ms = Some(553);
        let start = at(6346, 5408);
        let target = at(6300, 5400);
        verify(&mut l, start, 320_000);
        l.request_move(target, true, Some(ME), Some(start), 320_100).unwrap();
        let now = 321_729;
        let drawn = focus_at(&l, now).unwrap();
        // 25 sub-tiles behind the drawn hero: inside the server's sync-warp range.
        let server = at((drawn[0] + 25.).round() as u16, drawn[1].round() as u16);
        assert!((15..=45).contains(&sync_distance(server, drawn)));
        let reports = l.syncs_sent;
        verify(&mut l, server, now);
        assert_eq!(l.syncs_sent, reports + 1, "one 0x5F with the drawn point");
        assert!(l.pending_sync.is_some());
        let kept = focus_at(&l, now + SYNC_BLEND_MAX_MS).unwrap();
        assert!((kept[0] - server.x as f32).abs() > 15., "the drawn hero does not slide onto the server: {kept:?}");
        // A second disagreement after the report blends and writes no second 0x5F.
        let later = now + 400;
        let drawn2 = focus_at(&l, later).unwrap();
        let server2 = at((drawn2[0] + 24.).round() as u16, drawn2[1].round() as u16);
        verify(&mut l, server2, later);
        assert_eq!(l.syncs_sent, reports + 1, "no second 0x5F");
        assert!(l.pending_sync.is_none());
        // Octagonal distance.
        assert_eq!(sync_distance(at(10, 10), [24., 10.]), 14);
        assert_eq!(sync_distance(at(10, 10), [20., 30.]), 25);
    }

    #[test]
    fn a_verified_run_parks_without_jumping_to_the_server_start() {
        let mut l = MovementLane { drift_correct: true, ..lane() };
        l.set_context(Some(SORC), true);
        // The test uses an assumed run target with the 0x03 / 0x96 timing and first verify position.
        let sent = 38_429;
        let verified = 38_567;
        let server = at(5665, 5815);
        let target = at(5665, 5810);
        verify(&mut l, server, sent - 1);
        assert_eq!(l.request_move(target, true, Some(ME), Some(server), sent), Ok(MoveCommand::Run(target)));
        let before_verify = focus_at(&l, verified);
        verify(&mut l, server, verified);
        assert_eq!(l.drift_blends, 1);
        assert_eq!(focus_at(&l, verified), before_verify);
        assert!(l.moving());

        let expires = sent + l.travel_ms(&l.request.unwrap()) + RESYNC_GRACE_MS;
        assert_eq!(focus_at(&l, expires - 1), Some(point(target)));
        let out = l.tick(Some(ME), expires);
        assert!(!out.iter().any(|c| matches!(c, MoveCommand::RequestReassign { .. })));
        let view = l.view(std::time::Instant::now());
        assert!(!view.moving && view.path.is_none());
        assert_eq!(view.confirmed, Some(point(server)));
        assert_eq!(focus_at(&l, expires), Some(point(target)));
        assert_eq!(focus_at(&l, expires + 100), l.predicted(expires + 100));
        assert_eq!(l.rate.corrections, 0);

        // An actual reassignment must still update both the server position and the drawn focus.
        let reassigned = at(5665, 5812);
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: reassigned }, Some(reassigned), Some(ME), expires + 101);
        assert_eq!(l.view(std::time::Instant::now()).confirmed, Some(point(reassigned)));
        assert_eq!(focus_at(&l, expires + 101), Some(point(reassigned)));
    }

    #[test]
    fn late_native_path_sample_keeps_a_drawn_endpoint_until_settlement() {
        let target = at(4597, 4646);
        let sample = at(4595, 4645);
        let start = at(4592, 4646);
        // Native 1.14d 0x96, current cell (4595,4645) minus path target = (-2,-1).
        let raw = [0x96, 0x4a, 0x80, 0xf9, 0x88, 0x12, 0x09, 0xff, 0x7f];
        let (interim, size) = d2_gs::d2gs::decode_world_typed(&raw).unwrap().unwrap();
        assert_eq!(size, raw.len());
        for final_at in [target, sample] {
            let mut l = lane();
            l.drift_correct = true;
            l.set_context(Some(SORC), true);
            l.request_move(target, false, Some(ME), Some(start), 0).unwrap();
            for now in [700, 900] {
                l.observe(&interim, Some(sample), Some(ME), now);
                assert_eq!(l.view(std::time::Instant::now()).confirmed, Some(point(sample)));
                assert_eq!(l.predicted(now + 100), Some(point(target)));
            }
            // A missing terminal update costs one existing local position query.
            let queries = [2200, 2600, 6200].into_iter().flat_map(|t| l.tick(Some(ME), t))
                .filter(|command| !matches!(command, MoveCommand::Ping { .. })).collect::<Vec<_>>();
            assert_eq!(queries, [MoveCommand::RequestReassign { unit_type: 0, unit_id: ME }]);
            let placement = WorldEvent::Position { unit_type: 0, id: ME, position: final_at };
            l.observe(&placement, Some(final_at), Some(ME), 6201);
            assert_eq!(l.predicted(6201), Some(point(final_at)));
        }
    }

    #[test]
    fn late_short_stop_or_different_native_target_keeps_its_server_position() {
        let target = at(4713, 6108);
        let sample = at(4714, 6107);
        for offset in [[0, 0], [1, 1]] {
            let mut l = lane();
            l.drift_correct = true;
            l.request_move(target, true, Some(ME), Some(at(4720, 6108)), 0).unwrap();
            let event = WorldEvent::WalkVerified { position: sample, stamina: 74, target_offset: offset };
            l.observe(&event, Some(sample), Some(ME), 900);
            assert!(!l.moving());
            assert_eq!(l.predicted(2200), Some(point(sample)));
        }
    }


    fn at(x: u16, y: u16) -> Position {
        Position { x, y }
    }

    /// The view's focus at `now` ms of a session started at `t0`.
    fn focus_at(l: &MovementLane, now: u64) -> Option<[f32; 2]> {
        let t0 = std::time::Instant::now();
        l.view(t0).focus(t0 + std::time::Duration::from_millis(now))
    }

    /// A 0x96 as the server writes it (`WorldEvent::WalkVerified`): the offset is the server point minus its path
    /// target in low signed bytes. Within the open request's travel time the server walks toward it and reports that
    /// difference; (0, 0) means its path target is its own point (gate-wsk 1210, module note "Server stood short").
    /// After the travel time these tests model a server that stood (the settle rules), as before: (0, 0).
    fn verify(l: &mut MovementLane, p: Position, now: u64) {
        let target_offset = l.request.as_ref()
            .filter(|r| now < r.sent_ms + l.travel_ms(r))
            .map_or([0, 0], |r| offset_to(p, r.target));
        l.observe(&WorldEvent::WalkVerified { position: p, stamina: 1, target_offset }, Some(p), Some(ME), now);
    }

    /// `p - target` per axis in low signed bytes, as the 0x96 carries it.
    fn offset_to(p: Position, target: Position) -> [i8; 2] {
        [p.x.wrapping_sub(target.x) as i8, p.y.wrapping_sub(target.y) as i8]
    }

    #[test]
    fn the_view_draws_the_travel_mode_at_its_rate_then_the_standing_mode() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        let t0 = std::time::Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        // field: Run Lock off walks, on runs (base rate 1.0); standing is Neutral
        l.request_move(at(5020, 5000), false, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.view(t0).locomotion_at(ms(500)), (locomotion::Locomotion::Walk, 1.));
        assert_eq!(l.view(t0).locomotion_at(ms(9_000)), (locomotion::Locomotion::Neutral, 1.), "arrived: standing");
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.view(t0).locomotion_at(ms(500)), (locomotion::Locomotion::Run, 1.));
        // FRW 20 (stat 96): FRW' 17, the run plays at 2565 / 2304 and the ground speed scales with it
        l.set_body(false, locomotion::SpeedStats { frw: 20, velocity_base: None, velocity_extra: 0 });
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 0).unwrap();
        let (mode, rate) = l.view(t0).locomotion_at(ms(500));
        assert_eq!(mode, locomotion::Locomotion::Run);
        assert!((rate - 2565. / 2304.).abs() < 1e-5, "{rate}");
        assert!((l.speed(true).unwrap() - 2565. / 4096. * 25.).abs() < 1e-4);
        // town: TownWalk / Run, standing TownNeutral; zero stamina turns the run into TownWalk
        l.set_body(false, locomotion::SpeedStats::default());
        l.set_context(Some(SORC), true);
        l.request_move(at(5020, 5000), false, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.view(t0).locomotion_at(ms(500)).0, locomotion::Locomotion::TownWalk);
        assert_eq!(l.view(t0).locomotion_at(ms(9_000)).0, locomotion::Locomotion::TownNeutral);
        l.set_body(true, locomotion::SpeedStats::default());
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.view(t0).locomotion_at(ms(500)).0, locomotion::Locomotion::TownWalk);
        // dead: standing
        l.set_body(false, locomotion::SpeedStats::default());
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 0).unwrap();
        l.life = LifeState::Dead;
        assert_eq!(l.view(t0).locomotion_at(ms(500)).0, locomotion::Locomotion::TownNeutral);
    }

    /// Pressing the Run
    /// key turns the current walk into a run (0x53) and its release the run into a walk (0x54, Always Run off), with
    /// the same target; the drawn path continues at the new speed. A town walk, zero stamina, Always Run on, a dead
    /// player, an arrived path or no request write nothing.
    #[test]
    fn the_run_key_switches_the_current_move_with_0x53_and_0x54() {
        range_alone();
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        assert_eq!(l.run_key(true, false, 0), None, "no request");
        l.request_move(at(5040, 5000), false, Some(ME), Some(start), 0).unwrap();
        let walk = l.speed(false).unwrap();
        let run = l.speed(true).unwrap();
        let before = l.predicted(1000).unwrap();
        assert_eq!(l.run_key(true, false, 1000), Some(MoveCommand::TurnStaminaOn));
        assert!(l.view(std::time::Instant::now()).running);
        assert_eq!(l.predicted(1000), Some(before), "no jump");
        assert!((l.predicted(2000).unwrap()[0] - (before[0] + run)).abs() < 1e-3, "the run pace");
        assert_eq!(l.path().unwrap().to, [5040., 5000.], "the same target");
        assert_eq!(l.run_key(true, false, 1100), None, "already running");
        // the release with Always Run on keeps the run; off, it walks again
        assert_eq!(l.run_key(false, true, 2000), None);
        let mid = l.predicted(2000).unwrap();
        assert_eq!(l.run_key(false, false, 2000), Some(MoveCommand::TurnStaminaOff));
        assert!((l.predicted(3000).unwrap()[0] - (mid[0] + walk)).abs() < 1e-3, "the walk pace");
        assert_eq!(l.run_key(false, false, 2100), None, "already walking");
        // zero stamina: no run
        l.set_body(true, locomotion::SpeedStats::default());
        assert_eq!(l.run_key(true, false, 2200), None);
        l.set_body(false, locomotion::SpeedStats::default());
        // arrived: nothing
        assert_eq!(l.run_key(true, false, 60_000), None);
        // town (the drawn hero stands at 5040): TOWNWALK is not WALK; a town run still stops into a walk
        l.set_context(Some(SORC), true);
        l.request_move(at(4995, 5000), false, Some(ME), Some(start), 70_000).unwrap();
        assert!(l.path().is_some_and(|p| p.at(70_100.) != p.to), "a live town walk");
        assert_eq!(l.run_key(true, false, 70_100), None, "a town walk stays a walk");
        l.request_move(at(4960, 5000), true, Some(ME), Some(start), 71_000).unwrap();
        assert_eq!(l.run_key(false, false, 71_100), Some(MoveCommand::TurnStaminaOff));
        // dead: nothing
        l.set_context(Some(SORC), false);
        l.request_move(at(5000, 5000), false, Some(ME), Some(start), 80_000).unwrap();
        assert!(l.path().is_some_and(|p| p.at(80_100.) != p.to), "a live walk");
        l.life = LifeState::Dead;
        assert_eq!(l.run_key(true, false, 80_100), None);
    }

    /// A held request continues from the drawn point even when the last confirmation is stale.
    /// A fresh confirmation can still rebase the path.
    #[test]
    fn a_held_re_send_continues_from_the_drawn_point() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 0).unwrap();
        let speed = l.speed(true).unwrap();
        let mut t = 0;
        for target in [5022u16, 5024, 5026, 5028] {
            t += 280;
            let before = l.predicted(t).unwrap();
            l.request_move(at(target, 5000), true, Some(ME), Some(start), t).unwrap();
            let after = l.predicted(t).unwrap();
            assert!((after[0] - before[0]).abs() < 1e-3 && after[1] == before[1], "no jump at a re-send: {before:?} -> {after:?}");
            assert!((after[0] - (5000. + speed * t as f32 / 1000.)).abs() < 1e-2, "the path kept its pace: {after:?} at {t} ms");
            assert_eq!(focus_at(&l, t).map(|f| (f[0] * 100.).round()), Some((after[0] * 100.).round()), "the view draws the same point");
        }
        // a verify beyond the classic tolerance: first the classic 0x5F with the drawn point, which stays
        let drawn = l.predicted(t).unwrap();
        verify(&mut l, at(5005, 5000), t);
        assert_eq!(l.predicted(t), Some(drawn));
        let own = at(drawn[0].round() as u16, 5000);
        assert!(l.tick(Some(ME), t).contains(&MoveCommand::UpdatePlayerPos(own)));
        // a second disagreement is authoritative: the drawn path continues from the server point
        verify(&mut l, at(5005, 5000), t);
        assert_eq!(l.predicted(t), Some([5005., 5000.]));
        assert!(l.predicted(t + 100).unwrap()[0] > 5005.);
        assert!(!l.tick(Some(ME), t).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))), "one 0x5F");
    }

    /// A walk verify within `((ping + 50) >> 7) + 5 / 7` subtiles keeps the drawn path. Larger gaps rebase.
    #[test]
    fn a_walk_verify_within_the_classic_tolerance_keeps_the_drawn_path() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5040, 5000), true, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.verify_tolerance(), 7, "running, no ping yet: (0 + 50) >> 7 = 0, + 7");
        let t = 1000;
        let drawn = l.predicted(t).unwrap();
        // 2 subtiles behind: kept
        verify(&mut l, at(drawn[0].round() as u16 - 2, 5000), t);
        assert_eq!(l.predicted(t), Some(drawn), "no snap within the tolerance");
        assert_eq!(l.verifies_tolerated, 1);
        assert!(l.moving());
        // 9 behind: the classic 0x5F with the drawn point; the off switch rebases at once
        let t = 1500;
        let drawn = l.predicted(t).unwrap();
        let back = at(drawn[0].round() as u16 - 9, 5000);
        let mut off = MovementLane { classic_sync: false, ..lane() };
        verify(&mut off, start, 0);
        off.request_move(at(5040, 5000), true, Some(ME), Some(start), 0).unwrap();
        verify(&mut off, back, t);
        assert_eq!(off.predicted(t), Some([f32::from(back.x), 5000.]), "D2R_MOVE_SYNC=rebase");
        verify(&mut l, back, t);
        assert_eq!(l.predicted(t), Some(drawn));
        assert_eq!(l.syncs_sent, 1);
        // still 9 behind at the next verify: rebased
        verify(&mut l, back, t);
        assert_eq!(l.predicted(t), Some([f32::from(back.x), 5000.]));
        // walking: + 5
        l.request_move(at(4990, 5000), false, Some(ME), Some(back), 1600).unwrap();
        assert_eq!(l.verify_tolerance(), 5);
        // the arrival still ends the path at the server point
        let t = 1600 + 3000;
        verify(&mut l, at(4990, 5000), t);
        assert!(!l.moving());
        assert_eq!(l.predicted(t), Some([4990., 5000.]));
        assert_eq!(l.verify_tolerance(), 3, "standing");
    }

    /// A standing hero keeps
    /// its point within 3 (+ ping) of a 0x95 / 0x96; beyond it the client reports its own point once with 0x5F.
    #[test]
    fn a_standing_hero_reports_its_own_point_beyond_the_classic_tolerance() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        let vitals = |p: Position| WorldEvent::Vitals { life: 50, mana: 0, stamina: 0, position: p };
        // within 3: nothing moves, nothing is written
        l.observe(&vitals(at(5003, 4997)), Some(at(5003, 4997)), Some(ME), 100);
        verify(&mut l, at(4997, 5002), 200);
        assert_eq!(l.predicted(300), Some([5000., 5000.]));
        assert!(!l.tick(Some(ME), 300).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))));
        // 6 off: one 0x5F with the drawn point, which stays
        l.observe(&vitals(at(5006, 5000)), Some(at(5006, 5000)), Some(ME), 400);
        assert_eq!(l.predicted(400), Some([5000., 5000.]));
        assert!(l.tick(Some(ME), 400).contains(&MoveCommand::UpdatePlayerPos(start)));
        // the server keeps its point: the next 0x95 rebases
        l.observe(&vitals(at(5006, 5000)), Some(at(5006, 5000)), Some(ME), 500);
        assert_eq!(l.predicted(500), Some([5006., 5000.]));
        // an unanswered report keeps the drawn point after the grace (the classic client keeps its own position)
        l.observe(&vitals(at(5012, 5000)), Some(at(5012, 5000)), Some(ME), 550);
        assert_eq!(l.predicted(550), Some([5006., 5000.]), "a second report, kept");
        assert!(l.tick(Some(ME), 560).contains(&MoveCommand::UpdatePlayerPos(at(5006, 5000))));
        l.tick(Some(ME), 550 + RESYNC_GRACE_MS);
        l.tick(Some(ME), 600 + RESYNC_GRACE_MS);
        assert_eq!(l.predicted(600 + RESYNC_GRACE_MS), Some([5006., 5000.]));
        assert_eq!(l.sync_fallbacks, 1, "counted once");
        // the next disagreeing server point rebases
        l.observe(&vitals(at(5013, 5000)), Some(at(5013, 5000)), Some(ME), 700 + RESYNC_GRACE_MS);
        assert_eq!(l.predicted(700 + RESYNC_GRACE_MS), Some([5013., 5000.]));
        // the server's 0x15 always rebases
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: at(5020, 5000) }, Some(at(5020, 5000)), Some(ME), 600);
        assert_eq!(l.predicted(600), Some([5020., 5000.]));
        assert_eq!(l.syncs_sent, 2);
        assert_eq!(MoveCommand::UpdatePlayerPos(start).encode(), [0x5F, 0x88, 0x13, 0x88, 0x13]);
    }

    /// In strict reporting mode, a disagreeing 0x96 reports the drawn point again without moving the hero.
    #[test]
    fn a_disagreeing_verify_never_moves_the_drawn_hero() {
        range_alone();
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let t = 1500;
        let drawn = l.predicted(t).unwrap();
        let back = at(drawn[0].round() as u16 - 12, 5000);
        for (i, now) in [t, t + 100, t + 200].into_iter().enumerate() {
            let before = l.predicted(now).unwrap();
            verify(&mut l, back, now);
            assert_eq!(l.predicted(now), Some(before), "verify {i}: the drawn point stays");
            assert_eq!(l.syncs_sent as usize, i + 1, "each disagreeing verify reports");
            assert!(l.tick(Some(ME), now).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))));
        }
        assert!(l.moving());
        // the drawn path goes on at the run speed
        let (a, b) = (l.predicted(t + 300).unwrap(), l.predicted(t + 1300).unwrap());
        assert!((b[0] - a[0] - l.speed(true).unwrap()).abs() < 0.05, "{a:?} {b:?}");
        // the server's 0x15 still places the hero
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: back }, Some(back), Some(ME), t + 1400);
        assert_eq!(l.predicted(t + 1400), Some([f32::from(back.x), 5000.]));
    }

    /// A 0x96 after the drawn arrival, within the standing tolerance of the
    /// drawn end, keeps the drawn end; beyond that tolerance the hero settles on the server's point as before.
    #[test]
    fn a_verify_after_the_arrival_within_the_standing_tolerance_keeps_the_drawn_end() {
        for (short, kept) in [(1_u16, true), (3, true), (4, false)] {
            let mut l = MovementLane { strict: true, ..lane() };
            let start = at(5000, 5000);
            verify(&mut l, start, 0);
            l.request_move(at(5010, 5000), true, Some(ME), Some(start), 0).unwrap();
            let end = 3000;
            assert_eq!(l.predicted(end), Some([5010., 5000.]), "the drawn hero has arrived");
            let server = at(5010 - short, 5000);
            verify(&mut l, server, end);
            assert!(!l.moving(), "{short}: the request ended");
            assert_eq!(l.confirmed.map(|(p, _)| p), Some(server), "{short}: the server's point is recorded");
            assert_eq!(l.syncs_sent, 0, "{short}: nothing is reported");
            let after = [l.predicted(end), l.predicted(end + 100), l.predicted(end + 3000)];
            if kept {
                assert_eq!(after, [Some([5010., 5000.]); 3], "{short}: the drawn end stays");
            } else {
                assert_eq!(after[2], Some([f32::from(server.x), 5000.]), "{short}: beyond the standing tolerance the hero settles on the server's point");
            }
        }
    }

    /// On the first millisecond a request is late its drawn point can lack
    /// the last fraction of travel due to millisecond truncation. A 0x96 of
    /// a server that still walks to the same end, and one that stands one sub-tile short, keep the drawn end then too.
    #[test]
    fn a_walk_asked_before_the_plan_collision_is_asked_again_when_it_arrives() {
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.set_plan_collision(None, 0);
        l.request_move(at(5030, 5000), true, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.take_replan(), None, "no plan yet");
        l.set_plan_collision(Some(planner(|_, _| false)), 20);
        assert_eq!(l.take_replan(), Some((at(5030, 5000), true)), "the plan arrived during the walk");
        assert_eq!(l.take_replan(), None, "once");
        // a request on the plan is not asked again, nor is one that ended before the plan arrived
        l.request_move(at(5030, 5000), true, Some(ME), Some(start), 30).unwrap();
        l.set_plan_collision(None, 40);
        l.set_plan_collision(Some(planner(|_, _| false)), 50);
        assert_eq!(l.take_replan(), None);
        let mut ended = MovementLane { strict: true, ..lane() };
        verify(&mut ended, start, 0);
        ended.request_move(at(5030, 5000), true, Some(ME), Some(start), 0).unwrap();
        ended.request = None;
        ended.set_plan_collision(Some(planner(|_, _| false)), 20);
        assert_eq!(ended.take_replan(), None);
    }

    #[test]
    fn a_verify_on_the_first_late_millisecond_keeps_the_drawn_end() {
        for offset in [[-1, 0], [0, 0]] {
            let mut l = MovementLane { strict: true, ..lane() };
            let start = at(5000, 5000);
            verify(&mut l, start, 0);
            l.request_move(at(5010, 5000), true, Some(ME), Some(start), 0).unwrap();
            let late = l.travel_ms(&l.request.unwrap());
            let server = at(5009, 5000);
            let event = WorldEvent::WalkVerified { position: server, stamina: 74, target_offset: offset };
            l.observe(&event, Some(server), Some(ME), late);
            assert_eq!(l.syncs_sent, 0, "{offset:?}: nothing is reported");
            let after = l.predicted(late + 3000).unwrap();
            assert!((after[0] - 5010.).abs() <= END_SLACK && after[1] == 5000., "{offset:?}: the drawn end stays, got {after:?}");
        }
    }

    /// gate-wsk 1210 (module note "Server stood short"): a travel 0x96 with offset (0, 0) short of the target ends the
    /// request and settles the drawn hero on the server; one with the offset to the target keeps the run.
    #[test]
    fn a_travel_verify_of_a_standing_server_ends_the_run() {
        for (offset, stands) in [([0_i8, 0_i8], true), ([-40, 0], false)] {
            let mut l = MovementLane { strict: true, classic: true, drift_correct: true, ..lane() };
            let start = at(5000, 5000);
            verify(&mut l, start, 0);
            l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
            let t = 1000;
            let drawn = l.predicted(t).unwrap();
            let server = at(drawn[0].round() as u16 - 2, 5000);
            let event = WorldEvent::WalkVerified { position: server, stamina: 74, target_offset: offset };
            l.observe(&event, Some(server), Some(ME), t);
            assert_eq!(l.syncs_sent, 0, "{offset:?}: within the tolerance nothing is reported");
            if stands {
                assert!(l.request.is_none(), "the request ends");
                let later = l.predicted(t + 3000).unwrap();
                assert!((later[0] - f32::from(server.x)).abs() < 0.01 && later[1] == 5000., "the drawn hero settles on the server: {later:?}");
            } else {
                assert!(l.request.is_some(), "the run goes on");
                let later = l.predicted(t + 1500).unwrap();
                assert!(later[0] > drawn[0] + 5., "the drawn hero runs on: {later:?}");
            }
        }
    }

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/play/_hook_movement_tests.rs"));

    #[test]
    fn idle_walk_verify_after_a_short_stop_corrects_camera_and_next_walk_origin() {
        let mut l = MovementLane { strict: true, classic_sync: true, classic: true, drift_correct: true, sync_blend: true, ..lane() };
        let mut world = crate::world::ClientWorld::new("Sage");
        let stop = at(5000, 5009);
        let home = at(5000, 5000);
        let assign = WorldEvent::PlayerAssigned { id: ME, class: SORC, name: b"Sage".to_vec(), position: stop };
        world.apply(&assign);
        l.observe(&assign, world.position, world.player_id, 0);

        // A zero-offset verify ends the run short. The next verify arrives with no request left.
        let standing = |position| WorldEvent::WalkVerified { position, stamina: 74, target_offset: [0, 0] };
        l.request_move(home, true, world.player_id, world.position, 100).unwrap();
        let early = standing(stop);
        world.apply(&early);
        l.observe(&early, world.position, world.player_id, 140);
        assert!(!l.moving());
        let now = 4000;
        assert_eq!(focus_at(&l, now), Some(point(stop)));

        let accepted = standing(home);
        world.apply(&accepted);
        assert_eq!(world.position, Some(home));
        l.observe(&accepted, world.position, world.player_id, now);
        assert_eq!(l.view(std::time::Instant::now()).confirmed, Some(point(home)));

        // This idle correction is immediate. A later settled sample alone can hide a stale origin.
        assert_eq!(focus_at(&l, now), Some(point(home)));
        assert_eq!(l.request_focus(now), Some(point(home)));
        assert!(l.view(std::time::Instant::now()).path.is_none());
        let settled = now + SYNC_BLEND_MAX_MS + 1;
        assert!(!l.tick(world.player_id, settled).iter().any(|cmd| matches!(cmd, MoveCommand::UpdatePlayerPos(_))));
        let camera = focus_at(&l, settled).unwrap();
        l.request_move(at(5006, 5000), false, world.player_id, world.position, settled).unwrap();
        assert_eq!((camera, l.request.unwrap().start), (point(home), point(home)));
    }

    #[test]
    fn idle_walk_verify_preserves_tolerance_in_flight_samples_and_warp_reports() {
        let start = at(5000, 5012);
        let end = at(5000, 5000);
        // A delayed sample nine subtiles behind the end still names that end as its path target.
        let late = at(5000, 5009);
        for (sample, target_offset, report) in [
            (at(5000, 5003), [0, 0], false),
            (late, offset_to(late, end), false),
            (at(5000, 5015), [0, 0], true),
        ] {
            let mut l = MovementLane { strict: true, classic_sync: true, classic: true, drift_correct: true, sync_blend: true, ..lane() };
            verify(&mut l, start, 0);
            l.request_move(end, true, Some(ME), Some(start), 100).unwrap();
            verify(&mut l, end, 2000);
            assert!(!l.moving());
            assert_eq!(focus_at(&l, 3000), Some(point(end)));

            let event = WorldEvent::WalkVerified { position: sample, stamina: 74, target_offset };
            l.observe(&event, Some(sample), Some(ME), 3000);
            assert_eq!(l.view(std::time::Instant::now()).confirmed, Some(point(sample)));
            let settled = 3000 + SYNC_BLEND_MAX_MS + 1;
            assert_eq!(l.tick(Some(ME), settled).contains(&MoveCommand::UpdatePlayerPos(end)), report);
            assert_eq!(focus_at(&l, settled), Some(point(end)), "{sample:?}");
        }
    }

    fn own_message(code: u8, p: Position) -> WorldEvent {
        WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: ME, hit_class: code, x: p.x, y: p.y, hit_type: 0, life: 100 })
    }

    /// ([`LocalMessage`]). 0x0D message 0x13 changes no mode and never places the local hero.
    #[test]
    fn a_hit_that_does_not_interrupt_keeps_the_walk_and_the_drawn_hero() {
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let assignment = l.ground.assignment;
        for (i, now) in [1000_u64, 1200, 1400].into_iter().enumerate() {
            let before = l.predicted(now).unwrap();
            let server = at(before[0].round() as u16 - 6, 5003);
            l.observe(&own_message(0x13, server), Some(server), Some(ME), now);
            assert_eq!(l.predicted(now), Some(before), "hit {i}: the drawn point stays");
            assert!(l.moving(), "hit {i}: the walk goes on");
            assert_eq!(l.confirmed.map(|(p, _)| p), Some(server), "the server's point is recorded");
            assert!(!l.tick(Some(ME), now).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))), "within 10 subtiles nothing is sent");
        }
        assert_eq!((l.hits_kept, l.syncs_sent, l.ground.assignment), (3, 0, assignment));
        let (a, b) = (l.predicted(1500).unwrap(), l.predicted(2500).unwrap());
        assert!((b[0] - a[0] - l.speed(true).unwrap()).abs() < 0.05, "the drawn path goes on at the run speed: {a:?} {b:?}");
        // beyond 10 subtiles on an axis the hero's own point is reported; the drawn point still stays
        let before = l.predicted(2600).unwrap();
        let far = at(before[0].round() as u16 - 11, 5000);
        l.observe(&own_message(0x13, far), Some(far), Some(ME), 2600);
        assert_eq!(l.predicted(2600), Some(before));
        let own = Position { x: before[0].round() as u16, y: before[1].round() as u16 };
        assert!(l.tick(Some(ME), 2600).contains(&MoveCommand::UpdatePlayerPos(own)));
        assert!(l.moving());
        // a standing hero is not placed either
        let mut l = MovementLane { strict: true, ..lane() };
        verify(&mut l, start, 0);
        l.observe(&own_message(0x13, at(5004, 4997)), Some(at(5004, 4997)), Some(ME), 500);
        assert_eq!(l.predicted(500), Some([5000., 5000.]));
        assert_eq!(l.predicted(5000), Some([5000., 5000.]));
    }

    /// ([`LocalMessage`]). 0x0D message 6 takes the GetHit mode, 0x12 the Block mode; both leave
    /// the hero where it is.
    #[test]
    fn a_hit_that_interrupts_ends_the_walk_at_the_drawn_point() {
        for code in [0x06, 0x12] {
            let mut l = MovementLane { strict: true, ..lane() };
            let start = at(5000, 5000);
            verify(&mut l, start, 0);
            l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
            let before = l.predicted(1000).unwrap();
            let server = at(before[0].round() as u16 - 5, 5000);
            l.observe(&own_message(code, server), Some(server), Some(ME), 1000);
            assert!(!l.moving(), "message {code:#x} ends the walk");
            assert_eq!(l.predicted(1000), Some(before), "without a jump");
            assert_eq!(l.predicted(3000), Some(before), "and the hero rests there");
            assert_eq!(l.syncs_sent, 0);
            // the next request leaves from the drawn point
            l.request_move(at(5060, 5000), true, Some(ME), Some(server), 1100).unwrap();
            let (a, b) = (l.predicted(1100).unwrap(), l.predicted(1200).unwrap());
            assert_eq!(a, before);
            assert!(b[0] > a[0], "{a:?} {b:?}");
        }
    }

    /// (module note "A skill start ends the walk").
    #[test]
    fn a_written_skill_ends_the_walk_at_the_drawn_point() {
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        assert!(!l.cast_stops_walk(0), "standing: nothing to end");
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let before = l.predicted(1000).unwrap();
        assert!(before[0] > 5005., "{before:?}");
        assert!(l.cast_stops_walk(1000));
        assert!(!l.moving());
        assert_eq!(l.predicted(1000), Some(before), "without a jump");
        assert_eq!(l.predicted(3000), Some(before), "and the hero rests there");
        assert_eq!(l.cast_stops, 1);
        // the next request leaves from the drawn point
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 1100).unwrap();
        assert_eq!(l.predicted(1100), Some(before));
        // without the strict sync the walk stays
        let mut loose = lane();
        verify(&mut loose, start, 0);
        loose.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        assert!(!loose.cast_stops_walk(1000) && loose.moving());
    }

    /// ([`LocalMessage::Neutral`]). 0x0D message 7 takes the neutral mode and, more than 1 sub-tile
    /// off on an axis, walks the local hero to the server's point; nothing is sent.
    #[test]
    fn a_neutral_message_walks_the_hero_to_the_server_point() {
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let before = l.predicted(1000).unwrap();
        let server = at(before[0].round() as u16 - 6, 5000);
        l.observe(&own_message(0x07, server), Some(server), Some(ME), 1000);
        assert_eq!(l.predicted(1000), Some(before), "without a jump");
        let (a, b) = (l.predicted(1200).unwrap(), l.predicted(1400).unwrap());
        assert!(a[0] < before[0] && b[0] < a[0] && b[0] >= f32::from(server.x), "walks back: {before:?} {a:?} {b:?}");
        assert!(before[0] - a[0] < 3., "at the walk speed, not a snap: {before:?} {a:?}");
        assert_eq!(l.predicted(9000), Some([f32::from(server.x), 5000.]), "and rests on the server's point");
        let sent = l.tick(Some(ME), 9000);
        assert!(!sent.iter().any(|c| !matches!(c, MoveCommand::Ping { .. })), "no movement packet is sent for it: {sent:?}");
        assert_eq!(l.syncs_sent, 0);
        // within one sub-tile the hero rests where it is drawn
        let mut l = MovementLane { strict: true, ..lane() };
        verify(&mut l, start, 0);
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let before = l.predicted(1000).unwrap();
        let server = at(before[0].round() as u16 - 1, 5000);
        l.observe(&own_message(0x07, server), Some(server), Some(ME), 1000);
        assert!(!l.moving(), "the walk ends");
        assert_eq!((l.predicted(1000), l.predicted(3000)), (Some(before), Some(before)));
    }

    /// A Whirlwind spin or Charge (barb skill travel) never answers with a 0x5F: not on a monster hit
    /// far from the drawn hero, not on a 0x16 entry (a server point of the travel, glided), not at an unanswered end.
    #[test]
    fn a_skill_travel_never_reports_the_drawn_point() {
        const BARB: u8 = 4;
        let reports = |out: &Outgoing| out.iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_)));
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.whirlwind(at(5030, 5000), BARB, Some(ME), Some(start), 0).unwrap();
        let before = l.predicted(300).unwrap();
        let far = at(5020, 5000);
        l.observe(&own_message(0x13, far), Some(far), Some(ME), 300);
        assert!(l.spinning() && !reports(&l.tick(Some(ME), 300)), "a hit during the spin");
        assert_eq!((l.predicted(300), l.syncs_sent), (Some(before), 0));
        let update = WorldEvent::Motion(ServerMotion::UnitUpdates(vec![UnitUpdate { unit_type: 0, unit_id: ME, position: far }]));
        l.observe(&update, Some(far), Some(ME), 400);
        assert!(l.spinning() && !reports(&l.tick(Some(ME), 400)), "a 0x16 entry during the spin");
        let (a, b) = (l.predicted(400).unwrap(), l.predicted(600).unwrap());
        assert!((a[0] - l.predicted(399).unwrap()[0]).abs() < 0.3 && b[0] > a[0], "glides on without a jump: {a:?} {b:?}");
        assert_eq!(l.syncs_sent, 0);
        // a spin the server never answers
        let mut l = MovementLane { strict: true, ..lane() };
        verify(&mut l, start, 0);
        l.whirlwind(at(5008, 5000), BARB, Some(ME), Some(start), 0).unwrap();
        let sent: Outgoing = (0..200).flat_map(|i| l.tick(Some(ME), i * 100)).collect();
        assert!(!reports(&sent) && l.syncs_sent == 0, "{sent:?}");
        assert!(sent.iter().any(|c| matches!(c, MoveCommand::RequestReassign { .. })), "the reassign request instead");
    }

    /// A path the server's ray accepts can cross a closed sub-tile on a minor-axis step.
    /// The path's last point is sent, as the classic client sends it, and the drawn hero stops where the server's
    /// player stops: on the sub-tile in front of the closed one.
    #[test]
    fn a_walk_step_stop_ends_the_drawn_route_and_keeps_the_sent_point() {
        let start = at(5010, 5010);
        // the wall bit at (5007, 5008) closes (5007, 5009) for the player's footprint
        let mut l = MovementLane { strict: true, planner: Some(planner(|x, y| (x, y) == (5007, 5008))), ..lane() };
        verify(&mut l, start, 0);
        let sent = l.request_move(at(4998, 5008), true, Some(ME), Some(start), 0).unwrap();
        assert_eq!(sent, MoveCommand::Run(at(4998, 5008)), "the path's last point");
        let r = l.request.unwrap();
        assert_eq!((r.target, r.route.is_empty(), l.step_stops), (at(5007, 5010), true, 1), "{:?}", r.route);
        // the open ground: the same request arrives on the sent point
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        l.request_move(at(4998, 5008), true, Some(ME), Some(start), 0).unwrap();
        assert_eq!((l.request.unwrap().target, l.step_stops), (at(4998, 5008), 0));
    }

    /// A Charge and a Whirlwind over the wall bit of the walk test above end
    /// the drawn travel on the sub-tile in front of the closed one; on open ground they end on the cast point.
    #[test]
    fn a_skill_travel_stops_at_a_closed_step() {
        const BARB: u8 = 4;
        const PAL: u8 = 3;
        let start = at(5010, 5010);
        let aim = at(4998, 5008);
        for whirlwind in [false, true] {
            let cast = |l: &mut MovementLane| {
                verify(l, start, 0);
                if whirlwind { l.whirlwind(aim, BARB, Some(ME), Some(start), 0).unwrap() } else { l.charge(aim, PAL, 150, 100, Some(ME), Some(start), 0).unwrap() }
                l.request.unwrap()
            };
            let mut l = MovementLane { strict: true, planner: Some(planner(|x, y| (x, y) == (5007, 5008))), ..lane() };
            let r = cast(&mut l);
            assert!(r.spin && l.step_stops == 1 && r.target != aim && r.target.x >= 5007, "whirlwind {whirlwind}: {:?} {}", r.target, l.step_stops);
            let mut open = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
            assert_eq!((cast(&mut open).target, open.step_stops), (aim, 0), "whirlwind {whirlwind}");
        }
    }

    /// A Whirlwind's drawn speed is the walk motion of the confirmed stats (no run bonus, with the
    /// diminished faster run/walk).
    #[test]
    fn a_kept_whirlwind_travel_starts_when_the_server_spin_state_turns_on() {
        let mut l = lane();
        let kept = Position { x: 120, y: 100 };
        assert_eq!(l.whirlwind_state(true), None, "a spin of a drawn cast");
        l.whirlwind_undrawn(Some(kept));
        assert_eq!(l.whirlwind_state(true), None, "the state stays on: the cast may be dropped");
        assert_eq!(l.whirlwind_state(false), None);
        assert_eq!(l.whirlwind_state(true), Some(kept), "the server ran the kept cast");
        assert_eq!(l.whirlwind_state(false), None);
        assert_eq!(l.whirlwind_state(true), None, "taken once");
    }

    #[test]
    fn a_whirlwind_travel_waits_for_the_running_spin() {
        assert!(whirlwind_travel_free(Some(false), false));
        assert!(whirlwind_travel_free(None, false), "unknown state: the drawn spin decides");
        assert!(!whirlwind_travel_free(Some(true), false), "the server still spins");
        assert!(!whirlwind_travel_free(Some(false), true), "the drawn spin still runs");
    }

    #[test]
    fn a_whirlwind_travels_at_the_walk_motion_of_the_stats() {
        const BARB: u8 = 4;
        let start = at(5000, 5000);
        let spin = |stats: locomotion::SpeedStats| {
            let mut l = lane();
            l.set_body(false, stats);
            verify(&mut l, start, 0);
            l.whirlwind(at(5020, 5000), BARB, Some(ME), Some(start), 0).unwrap();
            l.request.unwrap().speed
        };
        // charstats walk 6: 1536 / 4096 * 25 sub-tiles per second
        assert_eq!(spin(locomotion::SpeedStats::default()), 9.375);
        // stat 96 of 60 diminishes to 42: 1536 * 142 / 100 = 2181
        assert_eq!(spin(locomotion::SpeedStats { frw: 60, ..Default::default() }), 2181. / 4096. * 25.);
    }

    /// Stop the approach at the first cell in range of a size 2 corpse.
    #[test]
    fn a_walk_to_a_unit_is_drawn_to_the_first_sub_tile_in_range() {
        let (start, corpse) = (at(4985, 5006), at(4979, 4999));
        let target = UnitTarget { presence: None, at: corpse, size: 2, own: None };
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        let sent = l.request_unit_walk(1, 35, target, at(4981, 5001), false, Some(ME), Some(start), 0).unwrap();
        assert_eq!(sent, MoveCommand::WalkToUnit { unit_type: 1, unit_id: 35 });
        let r = l.request.unwrap();
        assert_eq!((r.target, r.path, l.unit_walks), (at(4981, 5001), RequestPath::Point, 1));
        assert!(l.approaching_npc() && l.unit_walk_drawn());
        // the approach owner's end keeps the drawn walk
        l.end_npc_approach();
        assert!(!l.approaching_npc() && l.request.is_some());
        // a living monster keeps its presence off its own approach, and is found by its id
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        l.units.set([units::UnitFact { id: 35, at: corpse, walk: None, speed: None, big: false, size: 2, drawn: None }].into_iter(), 0);
        assert_eq!(l.request_move_to_unit(1, 35, false, Some(ME), Some(start), 0), Ok(MoveCommand::WalkToUnit { unit_type: 1, unit_id: 35 }));
        assert_eq!((l.request.unwrap().target, l.request.unwrap().path, l.approaching_npc()), (at(4981, 5001), RequestPath::Point, false));
        // an item (size 1) is one range step nearer
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        l.request_unit_walk(4, 9, UnitTarget { presence: None, at: corpse, size: 1, own: None }, at(4981, 5001), false, Some(ME), Some(start), 0).unwrap();
        assert_ne!(l.request.unwrap().target, at(4981, 5001));
        assert!(!l.approaching_npc());
        // the off states: the confirmed-only NPC approach
        let mut l = MovementLane { strict: false, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        l.request_unit_walk(1, 35, target, at(4981, 5001), false, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.request.unwrap().path, RequestPath::ConfirmedNpc);
    }

    /// The strict walk route keeps the player's pattern off a unit's presence bit. Within
    /// the player path's A* radius (18 sub-tiles) it turns around a unit in the way; a farther target or a unit on the
    /// target ends the path in front of the unit. A Whirlwind's mask has no presence bit.
    #[test]
    fn a_unit_in_the_way_turns_or_ends_the_route() {
        const BARB: u8 = 4;
        let unit = |big| units::UnitFact { id: 7, at: at(5010, 5000), walk: None, speed: None, big, size: if big { 3 } else { 2 }, drawn: None };
        let near = |c: [f32; 2], reach: i32| (c[0] as i32 - 5010).abs() + (c[1] as i32 - 5000).abs() <= reach;
        let start = at(5000, 5000);
        for (big, reach) in [(false, 1), (true, 2)] {
            let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
            l.units.set([unit(big)].into_iter(), 0);
            verify(&mut l, start, 0);
            l.request_move(at(5016, 5000), true, Some(ME), Some(start), 0).unwrap();
            let r = l.request.unwrap();
            assert_eq!(r.target, at(5016, 5000), "the way around is open");
            assert!(!r.route.points().is_empty() && r.route.points().iter().all(|&c| !near(c, reach)), "big {big}: {:?}", r.route);
            assert!(r.route.points().iter().any(|c| c[1] != 5000.), "a turn off the line: {:?}", r.route);
            // a target beyond the A* radius: the straight path ends in front of the unit
            let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
            l.units.set([unit(big)].into_iter(), 0);
            verify(&mut l, start, 0);
            l.request_move(at(5030, 5000), true, Some(ME), Some(start), 0).unwrap();
            let end = l.request.unwrap().target;
            assert!(!near(point(end), reach) && end.x < 5010, "big {big}: a far target ends at {end:?}");
            // the unit on the target: the path ends in front of it
            let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
            l.units.set([unit(big)].into_iter(), 0);
            verify(&mut l, start, 0);
            l.request_move(at(5010, 5000), true, Some(ME), Some(start), 0).unwrap();
            let end = l.request.unwrap().target;
            assert!(end != at(5010, 5000) && !near(point(end), reach) && end.x < 5010, "big {big}: ends at {end:?}");
            // a Whirlwind spins through it
            let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
            l.units.set([unit(big)].into_iter(), 0);
            verify(&mut l, start, 0);
            l.whirlwind(at(5020, 5000), BARB, Some(ME), Some(start), 0).unwrap();
            let r = l.request.unwrap();
            assert!(r.target == at(5020, 5000) && r.route.points().iter().all(|c| c[1] == 5000.), "{:?}", r.route);
        }
        // a unit the estimate puts on the hero's own pattern is left out: the walk starts
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        l.units.set([units::UnitFact { id: 7, at: at(5001, 5000), walk: None, speed: None, big: false, size: 2, drawn: None }].into_iter(), 0);
        verify(&mut l, start, 0);
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 0).unwrap();
        assert_eq!(l.request.unwrap().target, at(5020, 5000));
    }

    /// A unit that stands on the line after
    /// the request was written ends the drawn run where the hero is drawn, within one frame step of the last open
    /// sub-tile and without a jump or backward slide. A late first tick still tests frame 0, the next request plans
    /// from the open sub-tile before the blocked step, and a unit on the hero's own pattern holds nothing.
    #[test]
    fn a_unit_that_comes_into_the_way_ends_the_walk() {
        let start = at(5000, 5000);
        let unit = |at| units::UnitFact { id: 7, at, walk: None, speed: None, big: false, size: 2, drawn: None };
        let run = || {
            let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
            verify(&mut l, start, 0);
            l.request_move(at(5016, 5000), true, Some(ME), Some(start), 0).unwrap();
            assert!(l.request_path().unwrap().frames);
            for now in (0..=400).step_by(16) {
                l.tick(Some(ME), now);
            }
            assert!(l.request.is_some() && l.live_stops == 0, "nothing in the way: the run goes on");
            l
        };
        let mut l = run();
        let on = l.request_path().unwrap().frame_point(400.).unwrap().0;
        assert!(on[0] > 5001. && on[0] < 5010. && on[1] == 5000., "{on:?}");
        let ahead = at(on[0].round() as u16 + 3, 5000);
        l.units.set([unit(ahead)].into_iter(), 400);
        let mut now = 400;
        let mut last = l.predicted(now).unwrap();
        while l.request.is_some() && now < 3000 {
            now += 16;
            l.tick(Some(ME), now);
            let p = l.predicted(now).unwrap();
            assert!(p[0] >= last[0] && (p[0] - last[0]) < 0.6 && p[1] == 5000., "no jump or backward step at {now}: {last:?} -> {p:?}");
            last = p;
        }
        assert_eq!((l.live_stops, l.request.is_none()), (1, true));
        // the step onto ahead - 1 would put the player's pattern on the unit
        let stand = [f32::from(ahead.x) - 2., 5000.];
        assert_eq!(l.predicted(now + 40), Some(last), "no backward blend after the stop");
        assert_eq!(l.predicted(now + 5000), Some(last));
        assert!((last[0] - stand[0]).abs() < 1.0, "the stop is within one frame step of {stand:?}: {last:?}");
        assert_eq!(l.start_cell(last, WALK_PATH_MASK, now + 40), [ahead.x - 2, 5000], "next request starts on the open cell before the unit");
        // nothing was written for it
        assert!(l.tick(Some(ME), now + 16).iter().all(|c| !matches!(c, MoveCommand::UpdatePlayerPos(_))));
        // a no-step click while walled in keeps standing at `last` without backing up onto `stand`
        let unit_id = |id, at| units::UnitFact { id, at, walk: None, speed: None, big: false, size: 2, drawn: None };
        let wall = [unit_id(7, ahead), unit_id(8, at(ahead.x - 2, 4998)), unit_id(9, at(ahead.x - 2, 5002)), unit_id(10, at(ahead.x - 1, 4999)), unit_id(11, at(ahead.x - 1, 5001)), unit_id(12, at(ahead.x - 3, 4999)), unit_id(13, at(ahead.x - 3, 5001)), unit_id(14, at(ahead.x - 4, 5000))];
        l.units.set(wall.into_iter(), now + 40);
        l.request_move(at(ahead.x, 5000), true, Some(ME), Some(start), now + 40).unwrap();
        assert!(l.request.is_none(), "no-step click after a live stop starts no backward walk");
        assert_eq!(l.predicted(now + 80), Some(last), "no-step click after a live stop does not slide backwards");
        // a late first tick (>= 40 ms after the request) still tests step 0 -> 1
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        l.request_move(at(5016, 5000), true, Some(ME), Some(start), 0).unwrap();
        l.units.set([unit(at(5002, 5000))].into_iter(), 60);
        l.tick(Some(ME), 60);
        assert_eq!((l.live_stops, l.request.is_none()), (1, true), "late first tick still catches frame 0");
        // a unit on the hero's own pattern: the run goes on to its end
        let mut l = run();
        let on = l.request_path().unwrap().frame_point(400.).unwrap().0;
        l.units.set([unit(at(on[0].round() as u16 + 1, 5000))].into_iter(), 400);
        for now in (416..3000).step_by(16) {
            l.tick(Some(ME), now);
        }
        assert_eq!((l.live_stops, l.predicted(3000)), (0, Some([5016., 5000.])));
    }

    /// The 0x0D message 1 the server writes after
    /// stairs, a portal or a waypoint names where to walk. It is no position of the hero, nothing is rebased or
    /// reported on it, and the hero walks there only when the client's own path reaches the point.
    #[test]
    fn a_local_walk_order_is_a_target_not_a_position() {
        let order = |x, y, message| WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: ME, hit_class: message, x, y, hit_type: 0, life: 128 });
        assert_eq!(local_position(&order(5010, 5011, 0x01), Some(ME)), None);
        assert_eq!(local_position(&order(5010, 5011, 0x17), Some(ME)), None);
        assert_eq!(local_position(&order(5010, 5011, 0x07), Some(ME)), Some(at(5010, 5011)));
        assert_eq!(walk_order(&order(5010, 5011, 0x01), Some(ME)), Some((at(5010, 5011), false)));
        assert_eq!(walk_order(&order(5010, 5011, 0x17), Some(ME)), Some((at(5010, 5011), true)));
        assert_eq!(walk_order(&order(5010, 5011, 0x07), Some(ME)), None);
        assert_eq!(walk_order(&order(5010, 5011, 0x01), Some(ME + 1)), None);
        // A stair order names a point on the next level while the hero walks to the warp.
        let start = at(5000, 5000);
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        l.request_move(at(5010, 5000), false, Some(ME), Some(start), 0).unwrap();
        let drawn = l.predicted(500).unwrap();
        assert!(drawn[0] > 5000.5 && drawn[0] < 5010.);
        let corrections = l.rate.corrections;
        l.observe(&order(7645, 5155, 0x01), Some(start), Some(ME), 500);
        assert!(l.request.is_none(), "no path to the point: the hero stands");
        assert_eq!((l.predicted(500), l.predicted(900)), (Some(drawn), Some(drawn)));
        assert_eq!(l.confirmed.map(|(p, _)| p), Some(start), "the point is not the server's position");
        assert_eq!((l.walk_orders, l.syncs_sent, l.rate.corrections), (1, 0, corrections));
        assert!(l.tick(Some(ME), 516).iter().all(|c| !matches!(c, MoveCommand::UpdatePlayerPos(_))));
        // the reassign of the relocation places the hero
        let placed = at(5060, 5020);
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: placed }, Some(placed), Some(ME), 501);
        assert_eq!(l.predicted(501), Some(point(placed)));
        // an order the client's path reaches: the hero walks there, nothing is written
        let mut l = MovementLane { strict: true, planner: Some(planner(|_, _| false)), ..lane() };
        verify(&mut l, start, 0);
        l.observe(&order(5005, 5003, 0x01), Some(start), Some(ME), 100);
        let r = l.request.unwrap();
        assert_eq!((r.target, r.run, r.confirmed), (at(5005, 5003), false, true));
        assert_eq!(l.predicted(100), Some(point(start)));
        let mid = l.predicted(600).unwrap();
        assert!(mid[0] > 5000. && mid[0] < 5005., "{mid:?}");
        assert_eq!(l.predicted(20_000), Some([5005., 5003.]));
        assert_eq!((l.confirmed.map(|(p, _)| p), l.syncs_sent), (Some(start), 0));
        let mut written = Vec::new();
        for now in (116..6000).step_by(16) {
            written.extend(l.tick(Some(ME), now));
        }
        assert!(written.iter().all(|c| matches!(c, MoveCommand::Ping { .. })), "{written:?}");
    }

    /// A Charge written after the drawn travel ran out is a new
    /// travel from the drawn end; the late last point of the travel before moves nothing by a jump and reports nothing.
    #[test]
    fn a_charge_after_a_drawn_out_travel_is_a_new_travel() {
        const PAL: u8 = 3;
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.charge(at(5010, 5000), PAL, 150, 100, Some(ME), Some(start), 0).unwrap();
        assert!(l.spinning() && !l.travel_drawn_out(100) && l.travel_drawn_out(1000));
        l.charge(at(5010, 5012), PAL, 150, 100, Some(ME), Some(start), 1000).unwrap();
        let r = l.request.unwrap();
        assert_eq!((r.start, r.target), ([5010., 5000.], at(5010, 5012)));
        let before = l.predicted(1040).unwrap();
        verify(&mut l, at(5009, 5000), 1040);
        let after = l.predicted(1040).unwrap();
        assert!((after[0] - before[0]).hypot(after[1] - before[1]) < 0.3, "no jump at the late point: {before:?} {after:?}");
        assert!(l.spinning() && l.syncs_sent == 0);
        assert!(!l.tick(Some(ME), 1100).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))));
        assert_eq!(l.predicted(4000), Some([5010., 5012.]));
    }

    /// A walk asked during a drawn Whirlwind is not written and
    /// the spin is kept; after the drawn travel ran out the walk starts.
    #[test]
    fn a_walk_during_a_drawn_skill_travel_is_not_written() {
        const BARB: u8 = 4;
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.whirlwind(at(5020, 5000), BARB, Some(ME), Some(start), 0).unwrap();
        let spin = l.request.unwrap();
        assert_eq!(l.request_move(at(4990, 5000), true, Some(ME), Some(start), 600), Err(Refusal::SkillTravel));
        assert_eq!(l.request_move_to_unit(1, 9, true, Some(ME), Some(start), 600), Err(Refusal::SkillTravel));
        assert!(l.spinning() && l.request.unwrap().target == spin.target);
        let end = spin.sent_ms + l.travel_ms(&spin);
        assert!(l.request_move(at(4990, 5000), true, Some(ME), Some(start), end + 1).is_ok());
        assert!(!l.spinning());
    }

    /// A point Charge or Whirlwind at a blocked aim is written at the end
    /// of the strict route; an aim the route reaches is written as it is.
    #[test]
    fn a_blocked_skill_aim_is_written_at_the_route_end() {
        let wall = |x: i32, y: i32| (5010..5013).contains(&x) && (4990..5011).contains(&y);
        let start = at(5000, 5000);
        let mut l = MovementLane { strict: true, planner: Some(planner(wall)), ..lane() };
        verify(&mut l, start, 0);
        let (inside, free) = (at(5011, 5000), at(5006, 5003));
        for whirlwind in [false, true] {
            let end = l.skill_aim(whirlwind, inside, Some(ME), Some(start), 0);
            assert!(end != inside && !wall(i32::from(end.x), i32::from(end.y)), "whirlwind {whirlwind}: {end:?}");
            assert_eq!(l.skill_aim(whirlwind, end, Some(ME), Some(start), 0), end, "the written point is its own route end");
            assert_eq!(l.skill_aim(whirlwind, free, Some(ME), Some(start), 0), free);
        }
        assert!(l.request.is_none(), "the aim starts no walk");
        // a unit on the aim: a Charge ends in front of it, a Whirlwind's path does not read it
        l.units.set([units::UnitFact { id: 7, at: free, walk: None, speed: None, big: false, size: 2, drawn: None }].into_iter(), 0);
        let end = l.skill_aim(false, free, Some(ME), Some(start), 0);
        assert!(end != free && (i32::from(end.x) - 5006).abs() + (i32::from(end.y) - 5003).abs() > 1, "{end:?}");
        assert_eq!(l.skill_aim(true, free, Some(ME), Some(start), 0), free);
        // not strict: the cursor's point
        let mut l = MovementLane { strict: false, planner: Some(planner(wall)), ..lane() };
        verify(&mut l, start, 0);
        assert_eq!(l.skill_aim(false, inside, Some(ME), Some(start), 0), inside);
    }

    /// ([`LocalMessage`]). a 0x16 entry of the local player is the same check as a 0x95.
    #[test]
    fn a_0x16_entry_never_places_the_drawn_hero() {
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let update = |p: Position| WorldEvent::Motion(ServerMotion::UnitUpdates(vec![UnitUpdate { unit_type: 0, unit_id: ME, position: p }]));
        let before = l.predicted(1000).unwrap();
        let near = at(before[0].round() as u16 - 4, 5000);
        l.observe(&update(near), Some(near), Some(ME), 1000);
        assert_eq!((l.predicted(1000), l.syncs_sent, l.moving()), (Some(before), 0, true));
        let before = l.predicted(1200).unwrap();
        let far = at(before[0].round() as u16 - 12, 5000);
        l.observe(&update(far), Some(far), Some(ME), 1200);
        assert_eq!((l.predicted(1200), l.syncs_sent, l.moving()), (Some(before), 1, true));
        assert!(l.tick(Some(ME), 1200).iter().any(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))));
    }

    /// The older policy without the strict sync: a local 0x0D places the hero and ends the request.
    #[test]
    fn without_the_strict_sync_a_hit_still_places_the_hero() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let server = at(5004, 5000);
        l.observe(&own_message(0x13, server), Some(server), Some(ME), 1000);
        assert_eq!(l.hits_kept, 0);
        assert_eq!(l.resting(), Some([5004., 5000.]));
    }

    /// With [`strict_on`], within 10 subtiles of the server and nearer to the server
    /// point plus the packet's delta than to the server point, nothing is sent.
    #[test]
    fn a_hero_near_the_mirror_point_of_the_server_target_is_left_alone() {
        range_alone();
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5060, 5000), true, Some(ME), Some(start), 0).unwrap();
        let t = 2900;
        let drawn = l.predicted(t).unwrap();
        // the server is 9 ahead and about 10 short of its target: the mirror point lies about 10 behind it
        let ahead = at(drawn[0].round() as u16 + 9, 5000);
        let delta = [(i32::from(ahead.x) - 5060) as i8, 0];
        l.observe(&WorldEvent::WalkVerified { position: ahead, stamina: 1, target_offset: delta }, Some(ahead), Some(ME), t);
        assert_eq!((l.syncs_sent, l.predicted(t)), (0, Some(drawn)));
        // the server 9 behind the hero: the mirror point is farther still, the hero reports
        let behind = at(drawn[0].round() as u16 - 9, 5000);
        let delta = [(i32::from(behind.x) - 5060) as i8, 0];
        l.observe(&WorldEvent::WalkVerified { position: behind, stamina: 1, target_offset: delta }, Some(behind), Some(ME), t);
        assert_eq!((l.syncs_sent, l.predicted(t)), (1, Some(drawn)));
    }

    /// A request no server point confirmed ends with the hero's own point
    /// (0x5F), not with the reassign request (0x4B).
    #[test]
    fn an_unconfirmed_request_end_reports_the_own_point() {
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5010, 5000), true, Some(ME), Some(start), 0).unwrap();
        let out = l.tick(Some(ME), 2400);
        assert!(out.contains(&MoveCommand::UpdatePlayerPos(at(5010, 5000))), "{out:?}");
        assert!(!out.iter().any(|c| matches!(c, MoveCommand::RequestReassign { .. })));
        assert!(!l.moving());
        assert_eq!(l.predicted(2500), Some([5010., 5000.]));
        // the earlier lane asks for the reassign
        let mut old = lane();
        verify(&mut old, start, 0);
        old.request_move(at(5010, 5000), true, Some(ME), Some(start), 0).unwrap();
        assert!(old.tick(Some(ME), 2400).iter().any(|c| matches!(c, MoveCommand::RequestReassign { .. })));
    }

    /// The 50-subtile range rule alone on this test's thread (the room reach has its own test).
    fn range_alone() {
        REACH_TEST.with(|r| r.set(Some(movement::MAX_COMMAND_DISTANCE)));
    }

    /// Where the path to the click
    /// ends short and the path to its last point is another one, the last point is sent and the second path drawn.
    #[test]
    fn a_short_route_is_drawn_as_the_path_to_the_sent_point() {
        // pockets and posts south of the start
        let wall = |x: i32, y: i32| (y == 5012 && (4992..5009).contains(&x)) || (x == 4992 && (5006..5012).contains(&y)) || (x == 5008 && (5004..5012).contains(&y)) || (y == 5006 && x % 3 == 0 && (4994..5007).contains(&x));
        let grid = planner(wall);
        let start = [5000u16, 5000];
        let mut found = 0;
        for cx in 4985u16..5016 {
            for cy in 5008u16..5030 {
                let click = [cx, cy];
                let Some(first) = grid.server_path(start, click) else { continue };
                let Some(&last) = first.points.last().filter(|&&l| l != click) else { continue };
                let Some(second) = grid.server_path(start, last).filter(|s| s.points != first.points && !s.points.is_empty()) else { continue };
                found += 1;
                let mut l = MovementLane { strict: true, planner: Some(grid.clone()), ..lane() };
                verify(&mut l, at(start[0], start[1]), 0);
                let command = l.request_move(at(cx, cy), false, Some(ME), Some(at(start[0], start[1])), 0).unwrap();
                assert_eq!(command, MoveCommand::Walk(at(last[0], last[1])), "click {click:?}");
                let r = l.request.unwrap();
                let (end, before) = second.points.split_last().unwrap();
                let expect: Vec<[f32; 2]> = before.iter().map(|&[x, y]| [f32::from(x), f32::from(y)]).collect();
                assert_eq!((r.route.points(), r.target, l.sent_routes), (&expect[..], at(end[0], end[1]), 1), "click {click:?}: {first:?} then {second:?}");
            }
        }
        assert!(found > 0, "no click of this grid has a second path");
    }

    /// The route of a standing start is planned
    /// from the drawn hero. Here the server's last point lies inside a closed ring and the hero rests outside it.
    #[test]
    fn a_standing_start_is_routed_from_the_drawn_hero() {
        let mut l = MovementLane { strict: true, ..lane() };
        let server = at(5000, 5000);
        verify(&mut l, server, 0);
        l.request_move(at(5006, 5000), true, Some(ME), Some(server), 0).unwrap();
        l.tick(Some(ME), 60_000);
        assert_eq!(l.resting(), Some([5006., 5000.]));
        let ring = |x: i32, y: i32| (x - 5000).abs().max((y - 5000).abs()) == 2;
        l.set_plan_collision(Some(planner(ring)), 60_000);
        assert_eq!(l.request_move(at(5006, 5010), true, Some(ME), Some(server), 60_100), Ok(MoveCommand::Run(at(5006, 5010))));
    }

    /// The click of a standing hero starts where
    /// the hero rests, not at an older server point; with the switch off, on a confirmed-ground detour and while a
    /// path is still drawn, the server's last point as before.
    #[test]
    fn a_standing_click_starts_at_the_drawn_hero() {
        let rest = MovementView { confirmed: Some([5088., 5031.]), resting: Some([5088., 5037.]), ..MovementView::default() };
        assert_eq!(rest.standing_origin_with(true), Some([5088., 5037.]));
        assert_eq!(rest.standing_origin_with(false), Some([5088., 5031.]));
        let detour = MovementView { display_confirmed_ground: true, ..rest };
        assert_eq!(detour.standing_origin_with(true), Some([5088., 5031.]));
        let unplaced = MovementView { confirmed: Some([5088., 5031.]), ..MovementView::default() };
        assert_eq!(unplaced.standing_origin_with(true), Some([5088., 5031.]));
        // the lane: a run that ends without a confirmation rests on its end while the server's last point is the start
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5006, 5000), true, Some(ME), Some(start), 0).unwrap();
        l.tick(Some(ME), 60_000);
        let view = l.view(std::time::Instant::now());
        assert!(!view.moving);
        assert_eq!(view.confirmed, Some([5000., 5000.]));
        assert_eq!(view.standing_origin_with(true), Some([5006., 5000.]));
    }

    /// Limit long runs to one outdoor room.
    #[test]
    fn a_run_is_asked_no_farther_than_one_room() {
        let at = |x, y| Position { x, y };
        assert_eq!(command_reach(), ROOM_REACH, "on by default");
        // the measured run: pulled back to 40 less the tolerance on the long axis, along its line
        assert_eq!(server_range_target([4558., 4642.], at(4558, 4642), at(4605, 4644), 3), at(4595, 4644));
        assert_eq!(server_range_target([4078., 5242.], at(4078, 5242), at(4128, 5242), 0), at(4118, 5242));
        // within one room: untouched, on both axes and toward smaller coordinates
        assert_eq!(server_range_target([4561., 4640.], at(4561, 4640), at(4598, 4603), 3), at(4598, 4603));
        assert_eq!(server_range_target([100., 100.], at(100, 100), at(60, 140), 0), at(60, 140));
        // the 50 of the server's range check alone (the switch off)
        assert_eq!(range_target_within([4078., 5242.], at(4078, 5242), at(4128, 5242), 50.), at(4128, 5242));
    }

    /// Requests to the own sub-tile
    /// after an unconfirmed arrival do not hide it; after a confirmed arrival they report nothing.
    #[test]
    fn a_press_on_the_own_sub_tile_keeps_an_unconfirmed_end() {
        let run = |confirm: bool| {
            let mut l = MovementLane { strict: true, ..lane() };
            let start = at(5000, 5000);
            verify(&mut l, start, 0);
            l.request_move(at(5010, 5000), true, Some(ME), Some(start), 0).unwrap();
            let (mut out, mut server) = (Vec::new(), start);
            for t in [1000, 1500, 2000, 2500] {
                if confirm && t == 1000 {
                    server = at(5010, 5000);
                    verify(&mut l, server, 900);
                }
                out.extend(l.tick(Some(ME), t));
                assert_eq!(l.predicted(t), Some([5010., 5000.]));
                l.request_move(at(5010, 5000), true, Some(ME), Some(server), t).unwrap();
            }
            out.extend(l.tick(Some(ME), 3000));
            out.iter().filter(|c| matches!(c, MoveCommand::UpdatePlayerPos(p) if *p == at(5010, 5000))).count()
        };
        assert_eq!(run(false), 1, "one report of the own point");
        assert_eq!(run(true), 0, "a confirmed arrival has nothing to report");
    }

    /// A server point older than [`RANGE_FRESH_MS`] does not bound the next request of a
    /// travelling hero.
    #[test]
    fn an_old_server_point_does_not_bound_a_travelling_request() {
        range_alone();
        let sent = |strict: bool| {
            let mut l = MovementLane { strict, ..lane() };
            let start = at(5000, 5000);
            verify(&mut l, start, 0);
            l.request_move(at(5040, 5000), true, Some(ME), Some(start), 0).unwrap();
            match l.request_move(at(5090, 5000), true, Some(ME), Some(start), 2500).unwrap() {
                MoveCommand::Run(p) => p.x,
                other => panic!("{other:?}"),
            }
        };
        assert!(sent(false) <= 5043, "the earlier lane: 50 less the tolerance from the old point: {}", sent(false));
        assert!(sent(true) >= 5075, "from the drawn point: {}", sent(true));
    }

    /// clientload note 2232: an object press sends its subtile and draws the walk to the stop point.
    #[test]
    fn an_object_move_is_drawn_to_the_stop_point() {
        let mut l = lane();
        verify(&mut l, at(5000, 5000), 1);
        let c = l.request_object_move(at(5020, 5000), at(5017, 5000), true, Some(ME), Some(at(5000, 5000)), 100).unwrap();
        assert_eq!(c, d2_gs::movement::MoveCommand::Run(at(5020, 5000)));
        let end = l.predicted(100 + 60_000).unwrap();
        assert!((end[0] - 5017.).abs() < 0.01 && (end[1] - 5000.).abs() < 0.01, "{end:?}");
    }

    /// Approach an
    /// object on (5038, 5007) inside a closed block, pressed from (5021, 5005). The point written is the last point
    /// of the player's path to the object's sub-tile and the drawn walk ends there.
    #[test]
    fn an_object_press_writes_the_last_point_of_its_own_path() {
        let (start, object, toward) = (at(5021, 5005), at(5038, 5007), at(5036, 5007));
        let block = |x: i32, y: i32| (5029..=5042).contains(&x) && (5000..=5012).contains(&y);
        let mut l = MovementLane { strict: true, planner: Some(planner(block)), ..lane() };
        verify(&mut l, start, 0);
        let path = l.planner.as_ref().unwrap().server_path([start.x, start.y], [object.x, object.y]).unwrap();
        let &[x, y] = path.points.last().unwrap();
        let end = at(x, y);
        assert!(end != object && !block(i32::from(x), i32::from(y)), "{path:?}");
        let c = l.request_object_move(object, toward, true, Some(ME), Some(start), 100).unwrap();
        assert_eq!((c, l.object_walks), (MoveCommand::Run(end), 1));
        let drawn = l.predicted(100 + 60_000).unwrap();
        assert!((drawn[0] - f32::from(x)).abs() < 0.01 && (drawn[1] - f32::from(y)).abs() < 0.01, "{drawn:?} {end:?}");
        // the server at the same start walks the same path to the point written: no step off it
        let again = l.planner.as_ref().unwrap().server_path([start.x, start.y], [x, y]).unwrap();
        assert_eq!(again.points.last(), Some(&[x, y]));
        // a move that ended out of range walks to the object as a unit; again only from another sub-tile
        let here = Some([x, y]);
        assert!(l.object_rewalk_start(24, here) && !l.object_rewalk_start(24, here) && !l.object_rewalk_start(24, None));
        assert!(l.object_rewalk_start(24, Some([x + 1, y])) && !l.object_rewalk_start(24, Some([x + 1, y])));
        let unit = UnitTarget { presence: None, at: object, size: 1, own: None };
        assert_eq!(l.request_unit_walk(2, 24, unit, object, true, Some(ME), Some(end), 5_000), Ok(MoveCommand::RunToUnit { unit_type: 2, unit_id: 24 }));
        let stand = l.predicted(5_000 + 60_000).unwrap();
        assert!(!block(stand[0].floor() as i32, stand[1].floor() as i32) && !l.approaching_npc(), "{stand:?}");
        l.request_object_move(object, toward, true, Some(ME), Some(end), 70_000).unwrap();
        assert!(l.object_rewalk_start(24, here));
        // a plan collision without the object, and the off state: the earlier rule
        for (strict, planner) in [(true, planner(|_, _| false)), (false, planner(block))] {
            let mut l = MovementLane { strict, planner: Some(planner), ..lane() };
            verify(&mut l, start, 0);
            let c = l.request_object_move(object, toward, true, Some(ME), Some(start), 100).unwrap();
            assert_eq!((c, l.object_walks), (MoveCommand::Run(object), 0), "strict {strict}");
            assert_eq!(l.object_rewalk_start(24, None), strict);
        }
    }

    /// Exclude the target's footprint during planning. A run to a 3 x 3 object then follows the straight
    /// path and stops next to the footprint at unit distance zero.
    #[test]
    fn the_run_to_an_object_is_planned_without_its_own_footprint() {
        let (start, object) = (at(5021, 5009), at(5040, 5005));
        let block = |x: i32, y: i32| (5039..=5041).contains(&x) && (5004..=5006).contains(&y);
        let own = Some(([object.x, object.y], [3u32, 3u32], d2r_game::path::mask::WALL));
        let run = |own| {
            let mut l = MovementLane { strict: true, planner: Some(planner(block)), ..lane() };
            verify(&mut l, start, 0);
            let unit = UnitTarget { presence: None, at: object, size: 3, own };
            assert_eq!(l.request_unit_walk(2, 24, unit, object, true, Some(ME), Some(start), 100), Ok(MoveCommand::RunToUnit { unit_type: 2, unit_id: 24 }));
            let (ms, end) = l.request_end().unwrap();
            let drawn = l.predicted(100 + 60_000).unwrap();
            assert!((drawn[0] - f32::from(end.x)).abs() < 0.01 && (drawn[1] - f32::from(end.y)).abs() < 0.01, "{drawn:?} {end:?}");
            assert!(ms > 0 && !block(i32::from(end.x), i32::from(end.y)) && unit.in_range([end.x, end.y]), "{end:?}");
            (end, l)
        };
        let (with, mut l) = run(own);
        // the straight path to the object's sub-tile: the end is the first sub-tile on it with the unit distance 0
        let planner = l.planner.clone().unwrap();
        let free = super::super::movement::tests::planner(|_, _| false);
        let line = free.server_path([start.x, start.y], [object.x, object.y]).unwrap();
        let unit = UnitTarget { presence: None, at: object, size: 3, own };
        let walked = planner.server_object_walk([start.x, start.y], [object.x, object.y], WALK_PATH_MASK, WALK_PATH_MASK, &[], 0, None, own).unwrap().0;
        assert_eq!(walked.points, line.points, "the path with the footprint off is the open ground's path");
        assert!(unit.in_range([with.x, with.y]));
        // a drawn request that wrote nothing ends on the drawn point
        l.drop_request(60_200);
        assert!(!l.moving() && l.request_end().is_none());
        let (without, _) = run(None);
        let moved = planner.server_path([start.x, start.y], [object.x, object.y]).unwrap();
        assert!(moved.points.last() != Some(&[object.x, object.y]), "{moved:?}");
        assert!(unit.in_range([without.x, without.y]));
    }

    /// A missile barrier or a door between the hero and a unit blocks the
    /// line, a plain wall, the hero's own two sub-tiles and an unknown end do not; the off states give no answer.
    #[test]
    fn a_barrier_between_the_hero_and_a_unit_blocks_the_line() {
        use d2r_game::path::mask;
        let with = |cells: &[([u16; 2], u16)]| {
            let base = planner(|_, _| false);
            let mut grid = (*base.grid).clone();
            for &(c, bits) in cells {
                grid.flags[((i64::from(c[1]) - base.origin[1]) * i64::from(grid.width) + i64::from(c[0]) - base.origin[0]) as usize] |= bits;
            }
            MovementLane { planner: Some(d2r_game::click_path::WalkPlanner { grid: std::sync::Arc::new(grid), origin: base.origin }), ..lane() }
        };
        let (hero, unit) = ([5000, 5000], [5006, 5000]);
        // a fence you cannot shoot over, three sub-tiles ahead
        let l = with(&[([5003, 5000], mask::MISSILE_BARRIER)]);
        assert_eq!(l.line_hit(hero, unit, 2, false, None), Some([5003, 5000]));
        assert_eq!(l.line_hit(hero, unit, 2, true, None), Some([5003, 5000]), "walked from the unit");
        assert_eq!(l.line_hit(hero, [5000, 5006], 2, false, None), None, "another line");
        assert_eq!(with(&[([5003, 5000], mask::DOOR)]).line_hit(hero, unit, 2, false, None), Some([5003, 5000]));
        // a wall one can shoot over, an object bit and another unit do not block; nor does a barrier inside the
        // hero's size or the unit's
        assert_eq!(with(&[([5003, 5000], mask::WALL | mask::OBJECT | mask::MONSTER)]).line_hit(hero, unit, 2, false, None), None);
        assert_eq!(with(&[([5001, 5000], mask::MISSILE_BARRIER), ([5005, 5000], mask::MISSILE_BARRIER)]).line_hit(hero, unit, 2, false, None), None);
        // the target object's own footprint is taken out, a barrier before it is not
        let own = Some(([5006, 5000], [1, 1], mask::DOOR | mask::MISSILE_BARRIER));
        let l = with(&[([5006, 5000], mask::DOOR | mask::MISSILE_BARRIER)]);
        assert_eq!((l.line_hit(hero, unit, 0, false, None), l.line_hit(hero, unit, 0, false, own)), (Some([5006, 5000]), None));
        let l = with(&[([5006, 5000], mask::DOOR | mask::MISSILE_BARRIER), ([5004, 5000], mask::MISSILE_BARRIER)]);
        assert_eq!(l.line_hit(hero, unit, 0, false, own), Some([5004, 5000]));
        // no answer: a unit outside the plan, and no plan
        assert_eq!(with(&[([5003, 5000], mask::MISSILE_BARRIER)]).line_hit(hero, [5200, 5000], 2, false, None), None);
        assert_eq!(lane().line_hit(hero, unit, 2, false, None), None);
        // the count and the note: once per answer
        let mut l = with(&[([5003, 5000], mask::MISSILE_BARRIER)]);
        let hit = l.line_hit(hero, unit, 2, false, None);
        l.line_note(hero, unit, &"test unit", hit, 100);
        l.line_note(hero, unit, &"test unit", hit, 140);
        assert_eq!(l.line_blocks, 1);
        // an object this lane does not know: no answer
        assert_eq!(l.object_line_hit(hero, unit, 2, 77), None);
    }

    /// Log each position correction and emit a rate summary every `RATE_LOG_MS`.
    #[test]
    fn corrections_and_the_rate_are_logged() {
        let mut l = MovementLane { log: false, ..lane() };
        verify(&mut l, at(5000, 5000), 1);
        let vitals = |p: Position| WorldEvent::Vitals { life: 50, mana: 0, stamina: 0, position: p };
        l.observe(&vitals(at(5006, 5000)), Some(at(5006, 5000)), Some(ME), 100);
        l.tick(Some(ME), 110);
        l.tick(Some(ME), 100 + RESYNC_GRACE_MS);
        l.observe(&vitals(at(5009, 5000)), Some(at(5009, 5000)), Some(ME), 200 + RESYNC_GRACE_MS);
        l.tick(Some(ME), 110 + RATE_LOG_MS);
        let text = l.log_lines.join("
");
        assert!(text.contains("correction 100 0x5F report on 0x95: server (5006, 5000) drawn [5000.00, 5000.00] kept, d 6.00"), "{text}");
        assert!(text.contains("0x5F unanswered after 1500 ms"), "{text}");
        assert!(text.contains("0x95 rebase: server (5009, 5000) drawn [5000.00, 5000.00] -> [5009.00, 5000.00], jump 9.00"), "{text}");
        assert!(text.contains("move: rate 10110 over 10000 ms"), "{text}");
        assert!(text.contains("corrections 3"), "{text}");
        assert_eq!(l.log_lines.len(), 4, "{text}");
    }

    /// The soak's numbers (`soak`).
    #[derive(Debug, Default)]
    struct Soak {
        corrections: u32,
        max_jump: f32,
        early_corrections: u32,
        late_corrections: u32,
        reports: u32,
        reassigns: u32,
        dropped: u32,
        max_gap: f32,
    }

    impl Soak {
        /// A jump of the drawn hero above 1 subtile (an observe or a tick) is a correction.
        fn note(&mut self, before: Option<[f32; 2]>, after: Option<[f32; 2]>, now: u64, end: u64) {
            let (Some(b), Some(a)) = (before, after) else { return };
            let jump = (b[0] - a[0]).hypot(b[1] - a[1]);
            if jump > 1. {
                self.corrections += 1;
                self.early_corrections += u32::from(now < 120_000);
                self.late_corrections += u32::from(now >= end.saturating_sub(120_000));
                self.max_jump = self.max_jump.max(jump);
            }
        }
    }

    /// Exercise repeated requests against a simulated 1.14d server (a 0x01 more than 50 per axis
    /// from the server's point is dropped and answered by 0x15 once more than 25 frames passed since the last accepted
    /// move; a 0x5F below 5 changes nothing, 15..45 relocates and reassigns, otherwise the server walks there; 0.375
    /// subtiles per frame; one 0x96 every 75 frames of a walk and at its end; 25 ms each way). The held driver
    /// re-sends every 280 ms toward a point 30 ahead of the drawn hero and turns every 3 s, with a 2 s stop every
    /// fourth leg.
    fn soak(server_fps: f64, step: f64, stale: bool, minutes: u64) -> Soak {
        use d2_gs::movement::MoveCommand as C;
        let mut l = MovementLane { stale_fallback: stale, drift_correct: !stale, log: false, ..lane() };
        let mut out = Soak::default();
        let (mut pos, mut target, mut last_accept, mut frame, mut since_verify) = ([5000.5f64, 5000.5], None::<[f64; 2]>, 0u64, 0u64, 0u64);
        let mut c2s: Vec<(u64, C)> = Vec::new();
        let mut s2c: Vec<(u64, WorldEvent)> = vec![(0, WorldEvent::WalkVerified { position: at(5000, 5000), stamina: 1, target_offset: [0, 0] })];
        let mut position = None;
        let mut next_frame = 0f64;
        let cell = |p: [f64; 2]| at(p[0].floor() as u16, p[1].floor() as u16);
        let end = minutes * 60_000;
        let mut now = 0u64;
        while now < end {
            // the client: held re-sends while the leg walks
            let leg = now / 3_000;
            let walking = leg % 4 != 3 || now % 3_000 >= 2_000;
            if now % 280 == 0 && walking && position.is_some() {
                let dir = if leg % 2 == 0 { 1. } else { -1. };
                let drawn = l.predicted(now).unwrap();
                let t = at((drawn[0] + 30. * dir).round() as u16, drawn[1].round() as u16);
                if let Ok(c) = l.request_move(t, false, Some(ME), position, now) {
                    c2s.push((now + 25, c));
                }
            }
            if now % 50 == 0 {
                let before = l.predicted(now);
                let sent = l.tick(Some(ME), now);
                out.note(before, l.predicted(now), now, end);
                for c in sent {
                    if matches!(c, C::UpdatePlayerPos(_)) {
                        out.reports += 1;
                    }
                    c2s.push((now + 25, c));
                }
            }
            // the server's frames
            while next_frame <= now as f64 {
                frame += 1;
                let fnow = next_frame as u64;
                let mut i = 0;
                while i < c2s.len() {
                    if c2s[i].0 > fnow {
                        i += 1;
                        continue;
                    }
                    let (_, c) = c2s.remove(i);
                    let cheb = |q: Position| (f64::from(q.x) + 0.5 - pos[0]).abs().max((f64::from(q.y) + 0.5 - pos[1]).abs());
                    match c {
                        C::Walk(q) | C::Run(q) => {
                            if cheb(q) > 50. {
                                out.dropped += 1;
                                if frame - last_accept > 25 {
                                    last_accept = frame;
                                    s2c.push((fnow + 25, WorldEvent::Position { unit_type: 0, id: ME, position: cell(pos) }));
                                }
                            } else {
                                last_accept = frame;
                                target = Some([f64::from(q.x) + 0.5, f64::from(q.y) + 0.5]);
                            }
                        }
                        C::UpdatePlayerPos(q) => {
                            let d = cheb(q);
                            if (15. ..=45.).contains(&d) {
                                pos = [f64::from(q.x) + 0.5, f64::from(q.y) + 0.5];
                                target = None;
                                s2c.push((fnow + 25, WorldEvent::Position { unit_type: 0, id: ME, position: cell(pos) }));
                            } else if d >= 5. {
                                target = Some([f64::from(q.x) + 0.5, f64::from(q.y) + 0.5]);
                            }
                        }
                        C::RequestReassign { .. } => s2c.push((fnow + 25, WorldEvent::Position { unit_type: 0, id: ME, position: cell(pos) })),
                        _ => {}
                    }
                }
                if let Some(t) = target {
                    let (dx, dy) = (t[0] - pos[0], t[1] - pos[1]);
                    let d = dx.hypot(dy);
                    since_verify += 1;
                    if d <= step {
                        pos = t;
                        target = None;
                    } else {
                        pos = [pos[0] + dx / d * step, pos[1] + dy / d * step];
                    }
                    if target.is_none() || since_verify >= 75 {
                        since_verify = 0;
                        // the 0x96 offset: the server point minus its path target, (0, 0) once it is there
                        let target_offset = if target.is_some() { offset_to(cell(pos), cell(t)) } else { [0, 0] };
                        s2c.push((fnow + 25, WorldEvent::WalkVerified { position: cell(pos), stamina: 1, target_offset }));
                    }
                }
                next_frame += 1000. / server_fps;
            }
            // the client receives
            let mut i = 0;
            while i < s2c.len() {
                if s2c[i].0 > now {
                    i += 1;
                    continue;
                }
                let (_, e) = s2c.remove(i);
                let p = match &e {
                    WorldEvent::WalkVerified { position: p, .. } => *p,
                    WorldEvent::Position { position, .. } => {
                        out.reassigns += 1;
                        *position
                    }
                    _ => unreachable!(),
                };
                position = Some(p);
                let before = l.predicted(now);
                l.observe(&e, position, Some(ME), now);
                out.note(before, l.predicted(now), now, end);
            }
            if let Some(d) = l.predicted(now) {
                out.max_gap = out.max_gap.max((d[0] - pos[0] as f32).abs().max((d[1] - pos[1] as f32).abs()));
            }
            now += 10;
        }
        out
    }

    /// What a held-LMB drive drew, frame by frame (10 ms).
    #[derive(Debug, Default)]
    struct Drive {
        /// Drawn moves above 1.5x the table step of a frame (a snap).
        jumps: u32,
        max_frame_move: f32,
        /// Drawn motion across / along the drawn path's own direction (frames without a request write).
        lateral: f32,
        along: f32,
        max_lateral_frame: f32,
        /// The largest per-axis gap between the drawn hero and the simulated server.
        max_gap: f32,
        reports: u32,
        reassigns: u32,
        verifies: u32,
        /// Drawn motion after the drawn hero first stood still following the release.
        after_stop: f32,
        /// The drawn hero and the server once both stand.
        final_gap: f32,
        pace_min: f32,
    }

    /// move SIMULATION (the soak server rules: 25 ms each way, 0x96 every 70 frames of a walk and at its end, a
    /// 0x5F below 5 changes nothing, 15..45 reassigns, otherwise the server walks there): the window's held rule (a
    /// request every 280 ms toward `cursor(now, drawn)` while it is Some), then 3 s after the release. `ratio`: the
    /// server's step against the charstats step (8.75 / 9.375).
    fn drive(classic: bool, run: bool, held_ms: u64, ratio: f64, cursor: &dyn Fn(u64, [f32; 2]) -> [f32; 2]) -> Drive {
        use d2_gs::movement::MoveCommand as C;
        let mut l = MovementLane { classic: classic, drift_correct: !classic, log: false, ..lane() };
        l.heartbeat.last_round_trip_ms = Some(50);
        let mut out = Drive { pace_min: 1., ..Drive::default() };
        let step = if run { 0.5625 } else { 0.375 } * ratio;
        let table_frame = if run { 14.0625f32 } else { 9.375 } / 100.;
        let (mut pos, mut target, mut frame, mut since_verify) = ([5000.5f64, 5000.5], None::<[f64; 2]>, 0u64, 0u64);
        let mut c2s: Vec<(u64, C)> = Vec::new();
        let mut s2c: Vec<(u64, WorldEvent)> = vec![(0, WorldEvent::WalkVerified { position: at(5000, 5000), stamina: 1, target_offset: [0, 0] })];
        let mut position = None;
        let cell = |p: [f64; 2]| at(p[0].floor() as u16, p[1].floor() as u16);
        let end = held_ms + 3_000;
        let (mut now, mut prev, mut stopped) = (0u64, None::<[f32; 2]>, false);
        while now < end {
            let mut wrote = false;
            if now % 280 == 0 && now < held_ms && position.is_some() {
                let drawn = l.predicted(now).unwrap();
                let c = cursor(now, drawn);
                let t = at(c[0].round() as u16, c[1].round() as u16);
                if let Ok(cmd) = l.request_move(t, run, Some(ME), position, now) {
                    c2s.push((now + 25, cmd));
                    wrote = true;
                }
            }
            if now % 50 == 0 {
                for c in l.tick(Some(ME), now) {
                    if matches!(c, C::UpdatePlayerPos(_)) {
                        out.reports += 1;
                    }
                    c2s.push((now + 25, c));
                }
            }
            if now % 40 == 0 {
                frame += 1;
                let mut i = 0;
                while i < c2s.len() {
                    if c2s[i].0 > now {
                        i += 1;
                        continue;
                    }
                    let (_, c) = c2s.remove(i);
                    let cheb = |q: Position| (f64::from(q.x) + 0.5 - pos[0]).abs().max((f64::from(q.y) + 0.5 - pos[1]).abs());
                    match c {
                        C::Walk(q) | C::Run(q) => target = Some([f64::from(q.x) + 0.5, f64::from(q.y) + 0.5]),
                        C::UpdatePlayerPos(q) => {
                            let d = cheb(q);
                            if (15. ..=45.).contains(&d) {
                                pos = [f64::from(q.x) + 0.5, f64::from(q.y) + 0.5];
                                target = None;
                                s2c.push((now + 25, WorldEvent::Position { unit_type: 0, id: ME, position: cell(pos) }));
                            } else if d >= 5. {
                                target = Some([f64::from(q.x) + 0.5, f64::from(q.y) + 0.5]);
                            }
                        }
                        C::RequestReassign { .. } => s2c.push((now + 25, WorldEvent::Position { unit_type: 0, id: ME, position: cell(pos) })),
                        _ => {}
                    }
                }
                if let Some(t) = target {
                    let (dx, dy) = (t[0] - pos[0], t[1] - pos[1]);
                    let d = dx.hypot(dy);
                    since_verify += 1;
                    if d <= step {
                        pos = t;
                        target = None;
                    } else {
                        pos = [pos[0] + dx / d * step, pos[1] + dy / d * step];
                    }
                    if target.is_none() || since_verify >= 70 {
                        since_verify = 0;
                        // the 0x96 offset: the server point minus its path target, (0, 0) once it is there
                        let target_offset = if target.is_some() { offset_to(cell(pos), cell(t)) } else { [0, 0] };
                        s2c.push((now + 25, WorldEvent::WalkVerified { position: cell(pos), stamina: 1, target_offset }));
                    }
                }
            }
            let mut i = 0;
            while i < s2c.len() {
                if s2c[i].0 > now {
                    i += 1;
                    continue;
                }
                let (_, e) = s2c.remove(i);
                let p = match &e {
                    WorldEvent::WalkVerified { position: p, .. } => {
                        out.verifies += 1;
                        *p
                    }
                    WorldEvent::Position { position, .. } => {
                        out.reassigns += 1;
                        *position
                    }
                    _ => unreachable!(),
                };
                position = Some(p);
                l.observe(&e, position, Some(ME), now);
            }
            out.pace_min = out.pace_min.min(l.pace);
            let d = l.predicted(now).unwrap_or([5000.5, 5000.5]);
            if let Some(p0) = prev {
                let (mx, my) = (d[0] - p0[0], d[1] - p0[1]);
                let m = mx.hypot(my);
                out.max_frame_move = out.max_frame_move.max(m);
                if m > table_frame * 1.5 + 1e-3 {
                    out.jumps += 1;
                }
                if !wrote && let Some(path) = l.path() {
                    let next = path.via.points().first().copied().unwrap_or(path.to);
                    let (hx, hy) = (next[0] - p0[0], next[1] - p0[1]);
                    let h = hx.hypot(hy);
                    if h > 0.05 {
                        let lat = (mx * hy - my * hx).abs() / h;
                        out.lateral += lat;
                        out.along += (mx * hx + my * hy) / h;
                        out.max_lateral_frame = out.max_lateral_frame.max(lat);
                    }
                }
                if now > held_ms {
                    if stopped {
                        out.after_stop += m;
                    } else if m < 1e-4 && l.request.is_none() {
                        stopped = true;
                    }
                }
            }
            prev = Some(d);
            out.max_gap = out.max_gap.max((d[0] - pos[0] as f32).abs().max((d[1] - pos[1] as f32).abs()));
            out.final_gap = (d[0] - pos[0] as f32).hypot(d[1] - pos[1] as f32);
            now += 10;
        }
        out
    }

    /// A cursor `radius` subtiles from the drawn hero, turning a full circle every `period` ms.
    fn circle(radius: f32, period: f32) -> impl Fn(u64, [f32; 2]) -> [f32; 2] {
        move |now, d| {
            let a = now as f32 / period * std::f32::consts::TAU;
            [d[0] + radius * a.cos(), d[1] + radius * a.sin()]
        }
    }

    /// Simulate held left-button circles at a walk and a run with a server step of 8.75 / 9.375 of the table step. The classic
    /// travel verify draws no snap, moves the hero only along its own drawn path (the drift policy slid it sideways
    /// after every verify), keeps it within the walk / run tolerance of the server without a 0x5F or a reassign, and
    /// leaves it standing still after the release.
    #[test]
    fn a_held_lmb_circle_draws_no_snap_and_no_sideways_slide() {
        for run in [false, true] {
            let new = drive(true, run, 20_000, 8.75 / 9.375, &circle(8., 4_000.));
            let old = drive(false, run, 20_000, 8.75 / 9.375, &circle(8., 4_000.));
            println!("circle run {run}: classic {new:?}\n  drift policy {old:?}");
            assert_eq!(new.jumps, 0, "run {run}: {new:?}");
            // The classic direction table aims up to 1 in 127 beside the path point (0.33 % of the way here)
            assert!(new.lateral < new.along / 127., "run {run}: sideways {:.3} of {:.1}", new.lateral, new.along);
            // the old policy's sideways slide: more in total and over 10x the classic worst frame
            assert!(old.lateral > new.lateral && old.max_lateral_frame > 10. * new.max_lateral_frame.max(1e-4), "the drift policy repro slides sideways: {old:?}");
            assert_eq!((new.reports, new.reassigns), (0, 0), "run {run}: {new:?}");
            assert!(new.max_gap < 5., "run {run}: {new:?}");
            assert!(new.after_stop < 1e-3, "run {run}: drift after the stop {new:?}");
            assert!(new.verifies > 5);
        }
    }

    /// move CPU: a held 180-degree reversal (2 s east, then 2 s west, walk and run): no snap, no sideways slide,
    /// and the drawn hero stands where the server stands once both stopped.
    #[test]
    fn a_held_reversal_turns_on_the_spot_without_a_snap() {
        for run in [false, true] {
            let new = drive(true, run, 4_000, 8.75 / 9.375, &|now, d| [d[0] + if now < 2_000 { 8. } else { -8. }, d[1]]);
            println!("reversal run {run}: {new:?}");
            assert_eq!(new.jumps, 0, "run {run}: {new:?}");
            assert!(new.lateral < 0.01 * new.along.max(1.), "run {run}: {new:?}");
            assert_eq!((new.reports, new.reassigns), (0, 0), "run {run}: {new:?}");
            assert!(new.final_gap < 1.5, "run {run}: drawn and server apart after the stop: {new:?}");
            assert!(new.after_stop < 1e-3, "run {run}: {new:?}");
        }
    }

    /// move CPU: settlement after a server correction. A long straight held walk against the slow server: the pace
    /// takes the server's deficit up by speed alone (the gap stays bounded near the latency lead, no 0x5F); a tolerated
    /// mid-walk verify moves nothing at once; the release ends on the server's point without motion afterwards.
    #[test]
    fn a_slow_server_is_followed_by_pace_not_by_a_slide() {
        let east = |_: u64, d: [f32; 2]| [d[0] + 8., d[1]];
        let new = drive(true, false, 30_000, 8.75 / 9.375, &east);
        let old_classic = MovementLane { classic: false, ..lane() };
        assert!(!old_classic.classic);
        println!("straight walk 30 s: {new:?}");
        assert_eq!(new.jumps, 0, "{new:?}");
        assert!(new.pace_min < 0.97 && new.pace_min >= PACE_MIN, "the pace follows the slow server: {new:?}");
        assert!(new.max_gap < 3.5, "{new:?}");
        assert_eq!((new.reports, new.reassigns), (0, 0), "{new:?}");
        assert!(new.final_gap < 1.5 && new.after_stop < 1e-3, "{new:?}");
        // one verify within the tolerance: no jump at it, the path continues from the drawn point
        let mut l = MovementLane { classic: true, ..lane() };
        l.heartbeat.last_round_trip_ms = Some(50);
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5040, 5000), false, Some(ME), Some(start), 0).unwrap();
        let drawn = l.predicted(2000).unwrap();
        verify(&mut l, at(5016, 5000), 2000);
        assert_eq!(l.predicted(2000), Some(drawn), "no jump at the verify");
        let p = l.path().unwrap();
        assert_eq!((p.blend_ms, p.from), (0, drawn), "no blend; the drawn point anchors");
        assert!(l.pace < 1. && l.pace >= PACE_MIN, "{}", l.pace);
        let later = l.predicted(2500).unwrap();
        assert!((later[1] - 5000.).abs() < 1e-4 && later[0] > drawn[0], "along the path only: {later:?}");
        // beyond the tolerance the classic 0x5F stays
        verify(&mut l, at(5000, 5000), 2600);
        assert_eq!(l.syncs_sent, 1);
    }

    /// move CPU: a Leap flight keeps its drawn flight through a tolerated verify, the landing verify within the
    /// tolerance keeps the drawn landing (no drift after the landing), and a disagreement during the flight rebases
    /// without a 0x5F; the landing uses the server's distance ((min + 2 max) / 2).
    #[test]
    fn a_leap_lands_without_drifting() {
        let mut l = MovementLane { classic: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        let landing = at(5010, 5000);
        l.leap(landing, Some(ME), Some(start), 0, 267).unwrap();
        let flight = (10. / LEAP_SUBTILES_PER_SECOND * 1000.) as u64;
        let mid = 267 + flight / 2;
        let drawn = l.predicted(mid).unwrap();
        verify(&mut l, at(5003, 5000), mid);
        assert_eq!(l.predicted(mid), Some(drawn));
        assert_eq!(l.predicted(267 + flight + 10), Some([5010., 5000.]));
        // the server lands one subtile off (its free-coordinate search): the drawn landing stays, no motion after it
        let t = 267 + flight + 200;
        verify(&mut l, at(5011, 5000), t);
        assert!(l.request.is_none());
        for dt in [0, 100, 500, 2000] {
            assert_eq!(l.predicted(t + dt), Some([5010., 5000.]), "after {dt} ms");
        }
        // during a flight a far server point rebases, no 0x5F
        let mut l = MovementLane { classic: true, ..lane() };
        verify(&mut l, start, 0);
        l.leap(landing, Some(ME), Some(start), 0, 267).unwrap();
        verify(&mut l, at(5030, 5000), 400);
        assert_eq!(l.syncs_sent, 0);
        // the server's leap distance: an aim at (+12, +4) is (4 + 24) / 2 = 14 away (Euclid 12.6), so a range of 9
        // lands at (+7, +2), not at the Euclidean (+8, +2)
        assert_eq!(crate::casts::leap_clamp(start, at(5012, 5004), 9), at(5007, 5002));
        assert_eq!(crate::casts::leap_clamp(start, at(5004, 5003), 9), at(5004, 5003));
    }

    /// barb CPU (module note "Whirlwind travel"): a drawn spin travels at the class walk speed toward the cast point;
    /// a server point ahead of the drawn hero glides (no jump) and the spin continues to its end; the server at the end
    /// finishes the spin without a jump.
    #[test]
    fn a_whirlwind_spin_travels_and_glides_to_the_server() {
        const BARB: u8 = 4;
        let mut l = MovementLane { classic: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        let speed = l.velocities.as_ref().unwrap().subtiles_per_second(BARB, false).unwrap();
        let end = at(5008, 5000);
        l.whirlwind(end, BARB, Some(ME), Some(start), 0).unwrap();
        assert!(l.spinning());
        let t = (2. / speed * 1000.) as u64;
        let drawn = l.predicted(t).unwrap();
        assert!((drawn[0] - 5002.).abs() < 0.1 && (drawn[1] - 5000.).abs() < 1e-3, "{drawn:?}");
        // the server is 4 subtiles ahead: no jump at the verify, the drawn hero moves on toward the end
        verify(&mut l, at(5006, 5000), t);
        let after = l.predicted(t).unwrap();
        assert!((after[0] - drawn[0]).abs() < 0.05, "jump at the verify: {drawn:?} -> {after:?}");
        assert!(l.spinning());
        let later = l.predicted(t + 100).unwrap();
        assert!(later[0] > after[0], "the spin continues: {after:?} -> {later:?}");
        assert_eq!(l.syncs_sent, 0);
        // the server at the end: the spin ends; the drawn hero glides there without a jump and stays
        let t2 = t + 200;
        let before = l.predicted(t2).unwrap();
        verify(&mut l, end, t2);
        assert!(!l.spinning());
        let at_end = l.predicted(t2).unwrap();
        assert!((at_end[0] - before[0]).abs() < 0.05, "jump at the end: {before:?} -> {at_end:?}");
        assert_eq!(l.predicted(t2 + 3000), Some([5008., 5000.]));
    }

    /// barb CPU (module note "Charge travel"): the drawn Paladin charges at 2.5 x run (Param1 150 + 100 %); the
    /// server's stop short of the end (the first unit in the way) glides, and no 0x5F is written (travel1: the 0x5F with
    /// the undrawn start sent the hero back).
    #[test]
    fn a_charge_travels_and_settles_on_the_server_stop_without_a_sync() {
        const PAL: u8 = 3;
        let mut l = MovementLane { classic: true, ..lane() };
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        let run = l.velocities.as_ref().unwrap().subtiles_per_second(PAL, true).unwrap();
        l.charge(at(5010, 5000), PAL, 150, 100, Some(ME), Some(start), 0).unwrap();
        let t = (5. / (run * 2.5) * 1000.) as u64;
        let drawn = l.predicted(t).unwrap();
        assert!((drawn[0] - 5005.).abs() < 0.15, "{drawn:?}");
        // the server stopped at (5007, 5000), short of the end: an intermediate glide, then the drawn hero settles
        verify(&mut l, at(5007, 5000), t);
        assert!((l.predicted(t).unwrap()[0] - drawn[0]).abs() < 0.05, "jump at the verify");
        assert_eq!(l.syncs_sent, 0);
        let t2 = t + 2000;
        verify(&mut l, at(5007, 5000), t2);
        assert!(!l.spinning());
        assert_eq!(l.predicted(t2 + 3000), Some([5007., 5000.]));
        assert_eq!(l.syncs_sent, 0);
        assert!(l.tick(Some(ME), t2 + 3100).iter().all(|c| !matches!(c, MoveCommand::UpdatePlayerPos(_))));
        // the drawn end: one subtile before the first unit near the line, the target unit included
        assert_eq!(charge_stop([5000., 5000.], [5010., 5000.], &[[5006., 5000.5], [5003., 5004.]]), at(5005, 5000));
        assert_eq!(charge_stop([5000., 5000.], [5010., 5000.], &[[5010., 5000.]]), at(5009, 5000));
        assert_eq!(charge_stop([5000., 5000.], [5010., 5000.], &[]), at(5010, 5000));
        // run r9: the drawn end cut short (5004), the server's point past it (5007): arrived, no walk back to 5004
        let mut l = MovementLane { classic: true, ..lane() };
        verify(&mut l, start, 0);
        l.charge(at(5004, 5000), PAL, 150, 100, Some(ME), Some(start), 0).unwrap();
        verify(&mut l, at(5007, 5000), 100);
        assert!(!l.spinning(), "a server point past the drawn end arrives");
        assert_eq!(l.predicted(4000), Some([5007., 5000.]));
        assert_eq!(l.syncs_sent, 0);
    }

    /// Simulate ten minutes of held walking at different server rates with and without the stale
    /// fallback. Position gaps must stay bounded and late corrections must not grow.
    #[test]
    fn a_long_held_walk_against_a_slow_server_stays_bounded() {
        // Compare the table step, slower walking at 25 Hz, and a 21.5 Hz server.
        for (fps, step) in [(25., 0.375), (25., 0.375 * 8.95 / 9.375), (21.5, 0.375)] {
            let new = soak(fps, step, false, 10);
            let old = soak(fps, step, true, 10);
            eprintln!("soak {fps} fps step {step:.4}: classic keep {new:?}");
            eprintln!("soak {fps} fps step {step:.4}: stale fallback {old:?}");
            assert!(new.max_gap < 50., "{new:?}");
            assert!(new.late_corrections <= new.early_corrections * 2 + 3, "the corrections grow: {new:?}");
        }
    }

    /// `D2R_MOVE_SYNC_FALLBACK=stale`: the earlier HOST POLICY, an unanswered 0x5F rebases on the last server point.
    #[test]
    fn the_stale_fallback_switch_rebases_an_unanswered_report() {
        let mut l = MovementLane { stale_fallback: true, ..lane() };
        verify(&mut l, at(5000, 5000), 0);
        let vitals = |p: Position| WorldEvent::Vitals { life: 50, mana: 0, stamina: 0, position: p };
        l.observe(&vitals(at(5006, 5000)), Some(at(5006, 5000)), Some(ME), 100);
        assert!(l.tick(Some(ME), 110).contains(&MoveCommand::UpdatePlayerPos(at(5000, 5000))));
        assert_eq!(l.predicted(120), Some([5000., 5000.]));
        l.tick(Some(ME), 100 + RESYNC_GRACE_MS);
        assert_eq!(l.predicted(100 + RESYNC_GRACE_MS), Some([5006., 5000.]));
        assert_eq!(l.sync_fallbacks, 1);
    }

    /// A stale confirmation can put a target more than 50 subtiles from the server and trigger
    /// 0x15. Account for the drawn position when limiting the request.
    #[test]
    fn the_command_range_follows_the_drawn_point() {
        range_alone();
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5040, 5000), true, Some(ME), Some(start), 0).unwrap();
        // 2 s later the drawn hero has run 28 subtiles; the confirmed point is still 5000
        let drawn = l.predicted(2_000).unwrap()[0];
        assert!((drawn - 5028.125).abs() < 1e-3, "{drawn}");
        let c = l.request_move(at(4900, 5000), true, Some(ME), Some(start), 2_000).unwrap();
        assert_eq!(c, MoveCommand::Run(at(5028 - 43, 5000)), "43 back from the drawn point (running tolerance 7)");
        let c = l.request_move(at(5040, 5020), true, Some(ME), Some(start), 2_000).unwrap();
        assert_eq!(c, MoveCommand::Run(at(5040, 5020)), "within range of both: unchanged");
        // If the server stays blocked at the confirmed point, a target 43 past the
        // drawn point would lie 71 from the server, so it stops 43 from the confirmed point
        let c = l.request_move(at(5100, 5000), true, Some(ME), Some(start), 2_000).unwrap();
        assert_eq!(c, MoveCommand::Run(at(5043, 5000)), "within range of the confirmed point too");
        // a diagonal keeps its line from the drawn point
        let c = l.request_move(at(5100, 5030), true, Some(ME), Some(start), 2_000).unwrap();
        let MoveCommand::Run(p) = c else { panic!("{c:?}") };
        assert!(p.x <= 5043 && p.y > 5000 && p.y < 5030, "{p:?}");
    }

    /// Keep an unconfirmed click at its predicted end until resync to avoid snapping back to its start.
    #[test]
    fn an_unconfirmed_click_stays_at_its_predicted_end() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 0).unwrap();
        let end = 5020.;
        // The travel time is whole game frames (the frame law), at most one frame above the continuous one
        let continuous = (20. / l.speed(true).unwrap() * 1000.) as u64;
        let travel = l.travel_ms(&l.request.unwrap());
        assert!(travel >= continuous && travel <= continuous + 40 && travel % 40 == 0, "{travel} vs {continuous}");
        let deadline = travel + RESYNC_GRACE_MS;
        let reassign = |c: &MoveCommand| matches!(c, MoveCommand::RequestReassign { unit_type: 0, unit_id: ME });
        assert!(!l.tick(Some(ME), deadline - 1).iter().any(reassign));
        let out = l.tick(Some(ME), deadline);
        assert!(out.iter().any(reassign), "{out:?}");
        assert_eq!(l.predicted(deadline), Some([end, 5000.]), "no snap back to the start");
        assert_eq!(l.predicted(deadline + 500), Some([end, 5000.]), "it stands");
        assert_eq!(focus_at(&l, deadline + 500), Some([end, 5000.]), "the window stands at the parked point too");
        // the 0x15 answer rebases
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: at(5018, 5000) }, Some(at(5018, 5000)), Some(ME), deadline + 600);
        assert_eq!(l.predicted(deadline + 600), Some([5018., 5000.]));
    }

    #[test]
    fn other_players_walk_or_run_by_their_mode_codes() {
        let mut l = lane();
        let mv = |id, mode| WorldEvent::Movement { unit_type: 0, id, origin: at(1, 1), target: at(9, 9), mode };
        l.observe(&mv(30, 0x01), None, Some(ME), 0);
        l.observe(&mv(31, 0x17), None, Some(ME), 0);
        l.observe(&mv(ME, 0x17), None, Some(ME), 0);
        l.observe(&WorldEvent::Movement { unit_type: 1, id: 40, origin: at(1, 1), target: at(9, 9), mode: 0x17 }, None, Some(ME), 0);
        assert_eq!(l.others.get(&30), Some(&locomotion::Locomotion::Walk));
        assert_eq!(l.others.get(&31), Some(&locomotion::Locomotion::Run));
        assert!(!l.others.contains_key(&ME) && !l.others.contains_key(&40), "own player and monsters are not other players");
        // in town a walking player is TOWNWALK (HYPOTHESIS, module note); a neutral code makes it stand
        l.set_context(Some(SORC), true);
        l.observe(&mv(30, 0x01), None, Some(ME), 0);
        assert_eq!(l.others.get(&30), Some(&locomotion::Locomotion::TownWalk));
        l.observe(&mv(30, 0x07), None, Some(ME), 0);
        assert_eq!(l.others.get(&30), Some(&locomotion::Locomotion::TownNeutral));
    }

    #[test]
    fn velocities_are_subtiles_per_second_with_the_expansion_row_skipped() {
        let v = Velocities::parse(CHARSTATS_TXT).unwrap();
        assert_eq!(v.walk_run.len(), 7);
        assert_eq!(v.subtiles_per_second(SORC, false), Some(9.375));
        assert_eq!(v.subtiles_per_second(SORC, true), Some(14.0625));
        assert!(Velocities::parse("class\tWalkVelocity\n").is_err());
    }

    #[test]
    fn requests_need_a_known_living_player_and_are_clamped_to_the_command_range() {
        range_alone();
        let mut l = lane();
        assert_eq!(l.request_move(at(1, 1), false, None, Some(at(5000, 5000)), 0), Err(Refusal::NoPlayer));
        assert_eq!(l.request_move(at(1, 1), false, Some(ME), None, 0), Err(Refusal::NoPosition));
        let c = l.request_move(at(5100, 5000), true, Some(ME), Some(at(5000, 5000)), 0).unwrap();
        assert_eq!(c, MoveCommand::Run(at(5047, 5000)), "pulled back to 50 less the standing tolerance 3");
        assert_eq!(c.encode().len(), 5);
        assert_eq!(l.request_move_to_unit(1, 9, true, Some(ME), Some(at(5000, 5000)), 0), Ok(MoveCommand::RunToUnit { unit_type: 1, unit_id: 9 }));
        l.life = LifeState::Dead;
        assert_eq!(l.request_move(at(5001, 5000), false, Some(ME), Some(at(5000, 5000)), 0), Err(Refusal::NotAlive(LifeState::Dead)));
        assert_eq!(l.request_move_to_unit(1, 9, false, Some(ME), Some(at(5000, 5000)), 0), Err(Refusal::NotAlive(LifeState::Dead)));
        assert_eq!(l.sent_moves, 2);
    }

    #[test]
    fn the_prediction_walks_at_the_table_velocity_and_rebases_on_each_verify() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        l.request_move(at(5020, 5000), false, Some(ME), Some(start), 1_000).unwrap();
        let f = l.predicted(2_000).unwrap();
        assert!((f[0] - 5009.375).abs() < 1e-3 && f[1] == 5000., "{f:?}");
        assert_eq!(l.predicted(9_000).unwrap(), [5020., 5000.], "stops at the target");
        // A town run uses the run velocity.
        l.set_context(Some(SORC), true);
        l.request_move(at(5020, 5000), true, Some(ME), Some(start), 1_000).unwrap();
        assert_eq!(focus_at(&l, 2_000), Some([5014.0625, 5000.]));
        assert!(l.view(std::time::Instant::now()).running && l.view(std::time::Instant::now()).moving);
        // a walk in town is TOWNWALK at the walk velocity
        l.request_move(at(5020, 5000), false, Some(ME), Some(start), 1_000).unwrap();
        assert_eq!(focus_at(&l, 2_000), Some([5009.375, 5000.]));
        assert!(!l.view(std::time::Instant::now()).running);
        // a verify at 5005 at 1.4 s (drawn 5003.75, within the classic walking tolerance 5): the drawn path goes on
        verify(&mut l, at(5005, 5000), 1_400);
        let f = l.predicted(2_400).unwrap();
        assert!((f[0] - 5013.125).abs() < 1e-3, "{f:?}");
        // a verify at 5005 at 2.4 s (drawn 5013.125, 8.1 behind): the classic 0x5F, the drawn path goes on
        verify(&mut l, at(5005, 5000), 2_400);
        assert!((l.predicted(2_500).unwrap()[0] - 5014.0625).abs() < 1e-3);
        // still there at the next verify: rebased
        verify(&mut l, at(5005, 5000), 2_400);
        let f = l.predicted(2_500).unwrap();
        assert!((f[0] - 5005.9375).abs() < 1e-3, "{f:?}");
        // the arrival verify ends the request
        verify(&mut l, at(5020, 5000), 3_000);
        assert!(!l.view(std::time::Instant::now()).moving);
        // off switch: the focus is the confirmed point
        let mut off = MovementLane::new(Some(Velocities::parse(CHARSTATS_TXT).unwrap()), false, false);
        off.set_context(Some(SORC), false);
        verify(&mut off, start, 0);
        off.request_move(at(5020, 5000), false, Some(ME), Some(start), 0).unwrap();
        assert_eq!(off.predicted(1_000), Some([5000., 5000.]));
        // no velocity table: no prediction either
        let mut bare = MovementLane::new(None, true, false);
        verify(&mut bare, start, 0);
        bare.request_move(at(5020, 5000), false, Some(ME), Some(start), 0).unwrap();
        assert_eq!(bare.predicted(1_000), Some([5000., 5000.]));
    }

    #[test]
    fn an_unconfirmed_request_resyncs_once_per_interval() {
        let mut l = lane();
        let start = at(5000, 5000);
        verify(&mut l, start, 0);
        // the first tick pings
        assert!(matches!(l.tick(Some(ME), 0).as_slice(), [MoveCommand::Ping { .. }]));
        l.request_move(at(5010, 5000), false, Some(ME), Some(start), 100).unwrap();
        // 10 subtiles at 9.375/s = 1066 ms travel + 1500 ms grace
        assert!(l.tick(Some(ME), 2_600).is_empty());
        assert_eq!(l.tick(Some(ME), 2_700), vec![MoveCommand::RequestReassign { unit_type: 0, unit_id: ME }]);
        assert_eq!(l.predicted(2_700), Some([5010., 5000.]), "the hero stays at the predicted end (no snap back)");
        // a second lost request inside the interval: no second 0x4B
        l.request_move(at(5001, 5000), false, Some(ME), Some(start), 2_800).unwrap();
        assert!(l.tick(Some(ME), 4_500).is_empty());
        // a confirmed request never resyncs
        l.request_move(at(5010, 5000), false, Some(ME), Some(start), 10_000).unwrap();
        verify(&mut l, at(5004, 5000), 10_400);
        let out = l.tick(Some(ME), 20_000);
        assert!(out.iter().all(|c| !matches!(c, MoveCommand::RequestReassign { .. })), "{out:?}");
        assert_eq!(l.resyncs, 1);
        // a reassign (0x15) of the local player ends the request at the server's point
        l.request_move(at(5010, 5000), false, Some(ME), Some(at(5004, 5000)), 30_000).unwrap();
        let back = at(4990, 5000);
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: back }, Some(back), Some(ME), 30_100);
        assert_eq!(focus_at(&l, 30_200), Some([4990., 5000.]));
        assert!(!l.view(std::time::Instant::now()).moving);
    }

    #[test]
    fn trace_distinguishes_local_stop_reposition_and_request_retirement() {
        let player = Some(ME);
        let hit = |id| WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: id, hit_class: 7, x: 8, y: 9, hit_type: 0, life: 128 });
        let verify = WorldEvent::WalkVerified { position: at(8, 9), stamina: 1, target_offset: [1, 0] };
        let reassign = |id| WorldEvent::Position { unit_type: 0, id, position: at(8, 9) };
        assert_eq!(server_motion_cause(&hit(ME), player, false, false, false), Some("0x0d-player-stop"));
        assert_eq!(server_motion_cause(&hit(ME + 1), player, false, false, false), None);
        assert_eq!(server_motion_cause(&reassign(ME), player, false, false, false), Some("0x15-reposition"));
        assert_eq!(server_motion_cause(&reassign(ME + 1), player, false, false, false), None);
        assert_eq!(server_motion_cause(&verify, player, false, false, false), None);
        assert_eq!(server_motion_cause(&verify, player, true, false, false), Some("0x96-walk-verify"));
        assert_eq!(server_motion_cause(&verify, player, false, true, false), Some("0x96-walk-verify"));
    }

    #[test]
    fn local_positions_from_0x16_and_0x0d() {
        let updates = WorldEvent::Motion(ServerMotion::UnitUpdates(vec![
            UnitUpdate { unit_type: 1, unit_id: ME, position: at(1, 1) },
            UnitUpdate { unit_type: 0, unit_id: ME, position: at(5003, 5004) },
            UnitUpdate { unit_type: 0, unit_id: 99, position: at(2, 2) },
        ]));
        assert_eq!(local_position(&updates, Some(ME)), Some(at(5003, 5004)));
        assert_eq!(local_position(&updates, Some(98)), None);
        assert_eq!(local_position(&updates, None), None);
        let stop = WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: ME, hit_class: 0x07, x: 5010, y: 5011, hit_type: 0, life: 128 });
        assert_eq!(local_position(&stop, Some(ME)), Some(at(5010, 5011)));
        let other = WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: 8, hit_class: 0x07, x: 1, y: 1, hit_type: 0, life: 128 });
        assert_eq!(local_position(&other, Some(ME)), None);
    }

    #[test]
    fn a_saved_body_linked_on_join_leaves_the_hero_alive() {
        let mut l = lane();
        l.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: ME, corpse: 2 }), None, Some(ME), 0);
        assert_eq!((l.life, l.corpses.get(&2)), (LifeState::Alive, Some(&ME)));
        assert!(l.request_move(at(5010, 5000), false, Some(ME), Some(at(5000, 5000)), 5).is_ok());
    }

    /// A corpse link or unlink never changes the local life by itself. Only the local
    /// owner's own fresh link promotes Dying to Dead; a peer's link, a body reveal (0x74 assign 0) and an unlink
    /// (0x8E assign 0) leave the life as it is, while the lane keeps the confirmed owner of every linked body.
    #[test]
    fn corpse_unlink_and_reveal_leave_the_owner_life_alone() {
        let corpse = |player_message, assign, owner, corpse| WorldEvent::Motion(ServerMotion::Corpse { player_message, assign, owner, corpse });
        let death = |code: u8| WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: ME, hit_class: code, x: 5000, y: 5000, hit_type: 0, life: 0 });
        let mut l = lane();
        // Alive: the own saved body revealed (0x74 assign 0) and then picked up (0x8E assign 0).
        l.observe(&corpse(true, false, ME, 0x40), None, Some(ME), 0);
        assert_eq!((l.life, l.corpses.get(&0x40)), (LifeState::Alive, Some(&ME)));
        l.observe(&corpse(false, false, ME, 0x40), None, Some(ME), 10);
        assert_eq!((l.life, l.corpses.get(&0x40)), (LifeState::Alive, None));
        // Dying: a peer's fresh body (0x8E and 0x74 assign 1) and a peer's old body reveal are not the local death.
        l.observe(&death(0x08), Some(at(5000, 5000)), Some(ME), 20);
        assert_eq!(l.life, LifeState::Dying);
        for event in [corpse(false, true, 8, 0x41), corpse(true, true, 8, 0x41), corpse(true, false, 9, 0x42)] {
            l.observe(&event, None, Some(ME), 30);
            assert_eq!(l.life, LifeState::Dying, "{event:?}");
        }
        assert_eq!((l.corpses.get(&0x41), l.corpses.get(&0x42)), (Some(&8), Some(&9)));
        // A body whose owner left the game (u32::MAX) links to nobody.
        l.observe(&corpse(true, false, NO_CORPSE_OWNER, 0x43), None, Some(ME), 35);
        assert_eq!(l.corpses.get(&0x43), None);
        // The local owner's own fresh link: Dead.
        l.observe(&corpse(false, true, ME, 0x44), None, Some(ME), 40);
        assert_eq!(l.life, LifeState::Dead);
        // Dead: an own old body revealed, then another own body and a peer's body unlinked: still Dead, still revivable.
        l.observe(&corpse(true, false, ME, 0x45), None, Some(ME), 50);
        l.observe(&corpse(false, false, ME, 0x45), None, Some(ME), 60);
        l.observe(&corpse(false, false, 8, 0x41), None, Some(ME), 60);
        assert_eq!(l.life, LifeState::Dead, "an unlink never revives");
        assert!(l.view(std::time::Instant::now()).can_resurrect);
        assert_eq!((l.corpses.get(&0x44), l.corpses.get(&0x45), l.corpses.get(&0x41)), (Some(&ME), None, None));
        // Revived: unlinking the fresh body (the pickup) keeps the hero alive.
        l.observe(&WorldEvent::Vitals { life: 50, mana: 0, stamina: 0, position: at(5000, 5000) }, None, Some(ME), 70);
        assert_eq!(l.life, LifeState::Alive);
        l.observe(&corpse(false, false, ME, 0x44), None, Some(ME), 80);
        assert_eq!((l.life, l.corpses.get(&0x44)), (LifeState::Alive, None));
    }

    #[test]
    fn death_corpse_and_resurrect_follow_the_server() {
        let mut l = lane();
        let hit = |code: u8| WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: ME, hit_class: code, x: 5000, y: 5000, hit_type: 0, life: 0 });
        assert_eq!(l.request_resurrect(), Err(Refusal::NotAlive(LifeState::Alive)));
        // another player's death is not ours
        l.observe(&WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id: 8, hit_class: 0x08, x: 0, y: 0, hit_type: 0, life: 0 }), None, Some(ME), 0);
        assert_eq!(l.life, LifeState::Alive);
        // dying ends a walk
        l.request_move(at(5010, 5000), false, Some(ME), Some(at(5000, 5000)), 5).unwrap();
        l.observe(&hit(0x08), Some(at(5000, 5000)), Some(ME), 10);
        assert_eq!(l.life, LifeState::Dying);
        assert!(!l.view(std::time::Instant::now()).moving);
        l.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: ME, corpse: 0x55 }), None, Some(ME), 20);
        assert_eq!((l.life, l.corpses.get(&0x55)), (LifeState::Dead, Some(&ME)));
        assert!(l.view(std::time::Instant::now()).can_resurrect);
        assert_eq!(l.request_resurrect(), Ok(MoveCommand::Resurrect));
        assert_eq!(l.request_resurrect(), Err(Refusal::NotAlive(LifeState::Resurrecting)), "one 0x41");
        l.observe(&WorldEvent::Attribute { id: 6, raw: 0 }, None, Some(ME), 30);
        assert_eq!(l.life, LifeState::Resurrecting);
        l.observe(&WorldEvent::Attribute { id: 6, raw: 40 << 8 }, None, Some(ME), 40);
        assert_eq!(l.life, LifeState::Alive);
        // corpse recovered
        l.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: false, assign: false, owner: ME, corpse: 0x55 }), None, Some(ME), 50);
        assert!(l.corpses.is_empty());
        // 0x09 DEAD directly, then vitals revive
        l.observe(&hit(0x09), None, Some(ME), 60);
        assert_eq!(l.life, LifeState::Dead);
        l.observe(&WorldEvent::Vitals { life: 50, mana: 0, stamina: 0, position: at(0, 0) }, None, Some(ME), 70);
        assert_eq!(l.life, LifeState::Alive);
        // hardcore: never 0x41
        let mut hc = MovementLane::new(None, true, true);
        hc.observe(&hit(0x09), None, Some(ME), 0);
        assert_eq!(hc.request_resurrect(), Err(Refusal::Hardcore));
        assert!(!hc.view(std::time::Instant::now()).can_resurrect);
    }

    /// Lethal `0x95` Vitals (`life == 0`), `0x18` Attribute
    /// (`stat::HP == 0`), or `0x0C` UnitHit (`life == 0`) immediately transition `Alive -> Dying` on the exact same
    /// tick as gold drop (`0x9C`), so `0x8E` Corpse Link then transitions `Dying -> Dead` (`can_resurrect = true`)
    /// without waiting for a delayed `0x0D` Dead packet, while preserving `j20-corpse2` town join with a saved corpse.
    #[test]
    fn lethal_vitals_attribute_unithit_die_before_gold_and_corpse() {
        let mut l = lane();
        // 1. Lethal 0x95 Vitals (life: 0) after confirmed positive life immediately enters Dying -> 0x8E -> Dead.
        l.observe(&WorldEvent::Attribute { id: 6, raw: 50 << 8 }, Some(at(5000, 5000)), Some(ME), 10);
        assert_eq!(l.life, LifeState::Alive);
        l.request_move(at(5010, 5000), false, Some(ME), Some(at(5000, 5000)), 15).unwrap();
        l.observe(&WorldEvent::Vitals { life: 0, mana: 20, stamina: 100, position: at(5000, 5000) }, Some(at(5000, 5000)), Some(ME), 20);
        assert_eq!(l.life, LifeState::Dying, "lethal 0x95 must immediately start death animation before gold drop");
        assert!(!l.view(std::time::Instant::now()).moving);
        l.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: ME, corpse: 0x61 }), None, Some(ME), 25);
        assert_eq!(l.life, LifeState::Dead, "0x8E Corpse Link after lethal 0x95 must promote Dying -> Dead");
        assert!(l.view(std::time::Instant::now()).can_resurrect);
        // Revive restores Alive.
        l.observe(&WorldEvent::Vitals { life: 45, mana: 20, stamina: 100, position: at(5000, 5000) }, Some(at(5000, 5000)), Some(ME), 40);
        assert_eq!(l.life, LifeState::Alive);
        // 2. Lethal 0x18 Attribute (id: 6, raw: 0) immediately enters Dying.
        l.observe(&WorldEvent::Attribute { id: 6, raw: 0 }, None, Some(ME), 50);
        assert_eq!(l.life, LifeState::Dying);
        l.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: ME, corpse: 0x62 }), None, Some(ME), 55);
        assert_eq!(l.life, LifeState::Dead);
        l.observe(&WorldEvent::Attribute { id: 6, raw: 45 << 8 }, None, Some(ME), 60);
        assert_eq!(l.life, LifeState::Alive);
        // 3. Lethal 0x0C UnitHit (life: 0) immediately enters Dying.
        l.observe(&WorldEvent::Cast(CastPacket::UnitHit { unit_type: 0, unit_id: ME, message: 0x06, hit_class: 0x03, life: 0 }), None, Some(ME), 70);
        assert_eq!(l.life, LifeState::Dying);
        // Act reload resets seen_alive_life so a fresh town join with a saved corpse stays alive.
        l.observe(&WorldEvent::UnloadComplete, None, Some(ME), 80);
        l.observe(&WorldEvent::Attribute { id: 6, raw: 50 << 8 }, None, Some(ME), 82);
        l.life = LifeState::Alive;
        l.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: ME, corpse: 0x63 }), None, Some(ME), 85);
        assert_eq!(l.life, LifeState::Alive, "town join with saved corpse and positive life must stay Alive");
    }

    /// c2s.6d.send-accounting: a ping counts only after its complete write. An unwritten ping leaves the count, the
    /// cadence and the round trip as they were and is planned again on the next pass; a written one waits the interval.
    #[test]
    fn an_unwritten_ping_is_not_counted_and_is_planned_again() {
        let mut l = lane();
        assert!(matches!(l.tick(Some(ME), 1_000).as_slice(), [MoveCommand::Ping { tick: 1_000, .. }]));
        l.ping_unwritten();
        assert_eq!((l.heartbeat.pings, l.heartbeat.unanswered_ms(1_010)), (0, None));
        assert!(matches!(l.tick(Some(ME), 1_010).as_slice(), [MoveCommand::Ping { tick: 1_010, .. }]));
        l.ping_written();
        assert_eq!((l.heartbeat.pings, l.heartbeat.unanswered_ms(1_050)), (1, Some(40)));
        l.observe(&WorldEvent::Motion(ServerMotion::Pong { module: 0 }), None, Some(ME), 1_050);
        assert_eq!((l.heartbeat.pongs, l.heartbeat.last_round_trip_ms), (1, Some(40)), "timed from the written ping");
        assert!(l.tick(Some(ME), 6_009).is_empty(), "the cadence follows the written ping");
        // A failed second ping keeps the answered state of the first; the retry is planned on the next pass.
        assert!(matches!(l.tick(Some(ME), 6_010).as_slice(), [MoveCommand::Ping { .. }]));
        l.ping_unwritten();
        assert_eq!((l.heartbeat.pings, l.heartbeat.unanswered_ms(6_020)), (1, None));
        assert!(matches!(l.tick(Some(ME), 6_020).as_slice(), [MoveCommand::Ping { tick: 6_020, .. }]));
        l.ping_written();
        assert_eq!(l.heartbeat.pings, 2);
        // A report without a planned ping changes nothing.
        l.ping_unwritten();
        assert_eq!(l.heartbeat.pings, 2);
    }

    #[test]
    fn pong_and_the_end_of_the_game() {
        let mut l = lane();
        assert!(matches!(l.tick(Some(ME), 1_000).as_slice(), [MoveCommand::Ping { .. }]));
        l.observe(&WorldEvent::Motion(ServerMotion::Pong { module: 0 }), None, Some(ME), 1_040);
        assert_eq!((l.heartbeat.pongs, l.heartbeat.last_round_trip_ms), (1, Some(40)));
        assert!(l.tick(Some(ME), 5_999).is_empty());
        assert_eq!(l.tick(Some(ME), 6_000).len(), 1, "every 5 s");
        l.observe(&WorldEvent::Motion(ServerMotion::Terminated), None, Some(ME), 7_000);
        assert!(l.ended);
        assert_eq!(l.request_move(at(1, 1), false, Some(ME), Some(at(1, 2)), 0), Err(Refusal::Ended));
        assert!(l.tick(Some(ME), 100_000).is_empty(), "no ping after 0xB0");
    }

    /// Camp walk and run requests (ms, run, target) with subsequent 0x96 verifies (ms, x, y). The server stopped
    /// some walks short of the target (4430,5647 ended at 4413,5636). No resync is due anywhere, every request ends,
    /// and the focus never leads the next verify by more than the 50-subtile command range.
    #[test]
    fn the_recorded_camp_session_needs_no_resync() {
        range_alone();
        enum E {
            Req(u64, bool, u16, u16),
            Ver(u64, u16, u16),
        }
        use E::*;
        let log = [
            Ver(3463, 4393, 5628),
            Req(15700, false, 4400, 5628), Ver(15910, 4395, 5628), Ver(18937, 4400, 5628),
            Req(24809, false, 4430, 5647), Ver(25178, 4403, 5630), Ver(27720, 4413, 5636),
            Req(51092, true, 4427, 5628), Ver(51495, 4418, 5633), Ver(55120, 4427, 5628),
            Req(63640, true, 4472, 5628), Ver(64299, 4437, 5628), Ver(68248, 4471, 5628),
            Req(77886, true, 4499, 5657), Ver(78360, 4476, 5632), Ver(81585, 4480, 5635),
            Req(93544, true, 4497, 5628), Ver(94114, 4475, 5639), Ver(97943, 4497, 5640),
            Req(112195, true, 4512, 5657), Ver(112327, 4499, 5641), Ver(116359, 4512, 5646),
            Req(132750, true, 4537, 5657), Ver(133273, 4518, 5647), Ver(134082, 4526, 5651), Ver(134888, 4534, 5655), Ver(135694, 4536, 5656), Ver(136500, 4536, 5656),
            Req(150713, true, 4577, 5657), Ver(151019, 4540, 5656), Ver(151825, 4552, 5656), Ver(152390, 4560, 5657), Ver(153197, 4571, 5657), Ver(154003, 4577, 5657), Ver(154526, 4577, 5657), Ver(155332, 4577, 5657),
        ];
        let mut l = lane();
        let mut position = None;
        let mut now = 0;
        let mut out = Vec::new();
        for e in &log {
            let t = match *e {
                Req(t, ..) | Ver(t, ..) => t,
            };
            // the network loop ticks every 50 ms between events
            while now + 50 < t {
                now += 50;
                out.extend(l.tick(Some(ME), now));
            }
            now = t;
            match *e {
                Req(_, run, x, y) => {
                    l.request_move(at(x, y), run, Some(ME), position, t).unwrap();
                }
                Ver(_, x, y) => {
                    if let (Some(f), Some(_)) = (l.predicted(t), position) {
                        let lead = (f[0] - f32::from(x)).abs().max((f[1] - f32::from(y)).abs());
                        assert!(lead <= f32::from(movement::MAX_COMMAND_DISTANCE), "lead {lead} at {t}");
                    }
                    position = Some(at(x, y));
                    verify(&mut l, at(x, y), t);
                }
            }
        }
        for _ in 0..200 {
            now += 50;
            out.extend(l.tick(Some(ME), now));
        }
        // Three short stops and a sideways run exceed tolerance. No reply to 0x5F is present.
        // Keep the drawn point until a subsequent disagreement rebases it on the fresh server point.
        let syncs: Vec<_> = out.iter().filter(|c| matches!(c, MoveCommand::UpdatePlayerPos(_))).collect();
        assert_eq!(syncs.len(), 3, "{syncs:?}");
        assert_eq!(l.syncs_sent, 3);
        assert!(l.sync_fallbacks >= 2, "{}", l.sync_fallbacks);
        out.retain(|c| matches!(c, MoveCommand::Ping { .. }));
        assert_eq!(l.resyncs, 0);
        assert!(!l.view(std::time::Instant::now()).moving);
        assert_eq!(focus_at(&l, now), Some([4577., 5657.]));
        // keepalive: about 165 s of session at one ping per 5 s
        assert_eq!(l.heartbeat.pings, u32::try_from(out.len()).unwrap());
        assert!(l.heartbeat.pings >= 33, "{}", l.heartbeat.pings);
    }

    /// After a locally drawn walk reaches `sent_ms + travel_ms` without a terminal
    /// `0x96` (`[0, 0]`), `moving()` stays true for `RESYNC_GRACE_MS` (1500 ms), whereas `drawn_moving(now)`
    /// ends immediately at `arrival_ms`. Non-point / unpredicted requests keep `moving()` semantics.
    #[test]
    fn drawn_moving_ends_at_arrival_not_resync_grace() {
        let mut l = lane();
        let start = at(5000, 5000);
        let target = at(5006, 5000);
        verify(&mut l, start, 0);
        l.request_move(target, true, Some(ME), Some(start), 100).unwrap();
        assert!(l.drawn_point_request());
        let arrival = l.arrival_ms().unwrap();
        assert!(arrival > 100 && arrival < 100 + UNKNOWN_TRAVEL_MS, "{arrival}");
        assert!(l.drawn_moving(100));
        assert!(l.drawn_moving(arrival - 1));
        // at drawn arrival without a terminal 0x96, moving() still waits RESYNC_GRACE_MS, drawn_moving does not
        assert!(l.moving());
        assert!(!l.drawn_moving(arrival));
        assert!(l.moving());
        assert!(!l.drawn_moving(arrival + RESYNC_GRACE_MS - 1));
        // once the deadline expires, moving() also clears
        l.tick(Some(ME), arrival + RESYNC_GRACE_MS);
        assert!(!l.moving() && !l.drawn_moving(arrival + RESYNC_GRACE_MS));

        // unpredicted lane falls back to moving()
        let mut nopred = MovementLane { predict: false, ..lane() };
        verify(&mut nopred, start, 0);
        nopred.request_move(target, true, Some(ME), Some(start), 100).unwrap();
        assert!(!nopred.drawn_point_request());
        assert!(nopred.drawn_moving(arrival + 100));
    }

    /// (ZIP 33 Stony Field `cott2.ds1` doorway pathing):
    /// 1. A straight ray entering `(22, 32) -> (20, 24)` or exiting `(20, 24) -> (22, 32)` through a 1-subtile
    ///    doorway `(22, 30)` that clips a door jamb in `walk_step` is redirected cleanly through the doorway
    ///    (`(22, 29)` on entry, `(22, 30)` / `(22, 31)` on exit) with zero step-collision stop.
    /// 2. When a non-doorway walk DOES stop on a step collision (`WalkEnd::Stopped`), `MovementView::arrived()` waits
    ///    the half-RTT + 2-tick settle margin before committing a held resend so the server reaches the stop cell first.
    #[test]
    fn doorway_chokepoint_redirects_cleanly_and_step_stop_holds_arrived() {
        let cott2 = planner(|x, y| {
            let (lx, lz) = (x - 5000, y - 5000);
            let wall_n = lz == 15 && (15..=30).contains(&lx);
            let wall_s = lz == 30 && (15..=30).contains(&lx) && !(21..=23).contains(&lx);
            let wall_w = lx == 15 && (15..=30).contains(&lz);
            let wall_e = lx == 30 && (15..=30).contains(&lz);
            wall_n || wall_s || wall_w || wall_e
        });
        let mut l = MovementLane { strict: true, planner: Some(cott2), ..lane() };
        // Entry through doorway (5022, 5030): (5022, 5032) -> (5020, 5024) used to stop dead at (5022, 5030).
        let outside = at(5022, 5032);
        verify(&mut l, outside, 0);
        let cmd = l.request_move(at(5020, 5024), true, Some(ME), Some(outside), 100).unwrap();
        assert_eq!(cmd, MoveCommand::Run(at(5022, 5029)), "entry redirects cleanly past doorway to (22, 29)");
        assert_eq!((l.doorway_chokes, l.step_stops), (1, 0));

        // Exit through doorway (5022, 5030): (5020, 5024) -> (5022, 5032) used to stop dead inside at (5021, 5029).
        let inside = at(5020, 5024);
        verify(&mut l, inside, 2000);
        let cmd = l.request_move(at(5022, 5032), true, Some(ME), Some(inside), 2100).unwrap();
        assert!(
            matches!(cmd, MoveCommand::Run(p) if p == at(5022, 5031) || p == at(5022, 5030)),
            "exit redirects cleanly into/through doorway, got {cmd:?}"
        );
        assert_eq!((l.doorway_chokes, l.step_stops), (2, 0));

        // Plain non-doorway corner step stop (`walk_step` test wall at (7, 8) closes (7, 9), walk (10, 10) -> (-2, 8)):
        // not a doorway -> keeps step stop, and `MovementView::arrived()` waits the settle margin.
        let corner = planner(|x, y| x == 5007 && y == 5008);
        let mut s = MovementLane { strict: true, planner: Some(corner), ..lane() };
        let from = at(5010, 5010);
        verify(&mut s, from, 0);
        s.request_move(at(4998, 5008), true, Some(ME), Some(from), 100).unwrap();
        assert_eq!((s.doorway_chokes, s.step_stops), (0, 1));
        let arrival = s.arrival_ms().unwrap();
        let origin = std::time::Instant::now();
        let v = s.view(origin);
        assert!(v.arrived_after_ms.is_some_and(|after| after >= arrival + 80));
        assert!(!v.arrived(origin + std::time::Duration::from_millis(arrival)), "held resend waits for server stop settle");
        assert!(v.arrived(origin + std::time::Duration::from_millis(v.arrived_after_ms.unwrap())));
    }

    /// Waypoint stops and stair collision cases.
    /// 1. Act IV Pandemonium Fortress waypoint (`size [1, 1]` at `(5044, 5019)` from `(5050, 5032)`) and Act I/V
    ///    waypoint (`size [5, 5]` at `(5639, 5494)` from `(5645, 5506)`) stop at exact server `unit_range <= 0` cells
    ///    `(5044, 5020)` and `(5641, 5497)` (0.00 settle drift vs the legacy 2.24 and 2.00 drift).
    /// 2. On the fallback passable-object move path, `request_passable_object_move(..., passable=true)` writes `toward`
    ///    instead of walking past `toward` onto `at`.
    /// 3. In-range waypoint/stash `0x13` while running stops the drawn walk (`cast_stops_walk`) on the spot.
    /// 4. Harrogath stair-wall detour (recorded route `(5105, 5034) -> (5112, 5038)` around wall cell
    ///    `(5107, 5035)`) preserves intermediate waypoints so the drawn path never enters the blocked stair wall, and
    ///    direct blocked stair-wall clicks refuse cleanly.
    #[test]
    fn act4_act5_waypoint_stops_and_harrogath_stair_detour() {
        // Act IV Pandemonium Fortress waypoint with a server stop at (5044, 5020).
        let open = planner(|_, _| false);
        let mut l4 = MovementLane { strict: true, planner: Some(open.clone()), ..lane() };
        let from4 = at(5050, 5032);
        let wp4 = at(5044, 5019);
        verify(&mut l4, from4, 0);
        let u4 = UnitTarget { presence: None, at: wp4, size: 1, own: None };
        l4.request_unit_walk(2, 18, u4, wp4, true, Some(ME), Some(from4), 100).unwrap();
        let (_, end4) = l4.request_end().unwrap();
        assert_eq!(end4, at(5045, 5020), "Act IV waypoint unit-walk stops on the first frame-law cell with unit_range <= 0");
        assert!(u4.in_range([end4.x, end4.y]), "Act IV stop is inside server unit_range <= 0");

        // Act I/V 5x5 waypoint with a server stop at (5641, 5497).
        let open5 = d2r_game::click_path::WalkPlanner {
            grid: open.grid.clone(),
            origin: [5600, 5460],
        };
        let mut l5 = MovementLane { strict: true, planner: Some(open5), ..lane() };
        let from5 = at(5645, 5506);
        let wp5 = at(5639, 5494);
        verify(&mut l5, from5, 0);
        let u5 = UnitTarget { presence: None, at: wp5, size: 5, own: None };
        l5.request_unit_walk(2, 17, u5, wp5, true, Some(ME), Some(from5), 100).unwrap();
        let (_, end5) = l5.request_end().unwrap();
        assert_eq!(end5, at(5641, 5497), "5x5 waypoint unit-walk stops at exact server cell (5641, 5497)");

        // 2. Passable fallback sends `Run(toward)` instead of overshooting onto `at`.
        let mut lf = MovementLane { strict: true, planner: Some(open), ..lane() };
        verify(&mut lf, from4, 0);
        let toward4 = at(5045, 5022);
        let cmd = lf.request_passable_object_move(wp4, toward4, true, true, Some(ME), Some(from4), 100).unwrap();
        assert_eq!(cmd, MoveCommand::Run(toward4), "passable fallback matches drawn stop point");
        // Immediate in-range interact while running stops the drawn walk at the current drawn point.
        assert!(lf.drawn_moving(200));
        assert!(lf.cast_stops_walk(200));
        assert!(!lf.drawn_moving(200));

        // Harrogath stair-wall obstacle.
        // Wall block covering x=5108..=5110, y=5033..=5037 forces (5105, 5034) -> (5112, 5038) to detour south
        // without cutting across the blocked stair wall.
        let stair_wall = |x: i32, y: i32| (5108..=5110).contains(&x) && (5033..=5037).contains(&y);
        let hplan = d2r_game::click_path::WalkPlanner {
            grid: std::sync::Arc::new({
                let mut g = d2r_game::walkability::CollisionGrid { width: 160, height: 160, flags: vec![0; 160 * 160], known: vec![1; 160 * 160], sha256: String::new() };
                for y in 0..160i32 {
                    for x in 0..160i32 {
                        if stair_wall(5050 + x, 5000 + y) {
                            g.or_bits(i64::from(x), i64::from(y), d2r_game::path::mask::WALL);
                        }
                    }
                }
                g
            }),
            origin: [5050, 5000],
        };
        let mut lh = MovementLane { strict: true, planner: Some(hplan.clone()), ..lane() };
        let hfrom = at(5105, 5034);
        let hto = at(5112, 5038);
        verify(&mut lh, hfrom, 0);
        let hcmd = lh.request_move(hto, true, Some(ME), Some(hfrom), 100).unwrap();
        assert_eq!(hcmd, MoveCommand::Run(hto));
        assert!(lh.has_route(), "Harrogath stair-wall detour keeps intermediate waypoints instead of a straight chord");
        // Sample every 20 ms along the drawn walk: no drawn sub-tile enters the blocked stair wall.
        let arrival = lh.arrival_ms().unwrap();
        for t in (100..=arrival).step_by(20) {
            let p = lh.predicted(t).unwrap();
            let c = [p[0].round() as i32, p[1].round() as i32];
            assert!(!stair_wall(c[0], c[1]), "drawn detour cut into stair wall at {c:?} (t={t})");
        }
        // Direct click inside blocked stair wall with no open cell before start refuses cleanly.
        let click_wall = d2r_game::click_path::click_end(
            &*hplan.grid,
            [5106 - 5050, 5035 - 5000],
            [5109 - 5050, 5035 - 5000],
        );
        assert!(matches!(click_wall, d2r_game::click_path::ClickEnd::Refused(_)), "{click_wall:?}");
    }

    /// An in-flight mid-walk `0x96` arriving right after the drawn walk
    /// ends (`late && at_end`) with server still behind `r.target` along `[r.start -> r.target]` must NOT blend the
    /// hero backward into town; once the arrival `0x96` confirms `r.target`, the hero stays cleanly outside town.
    #[test]
    fn stale_midwalk_0x96_at_settle_does_not_pull_hero_back_to_town() {
        check_late_midwalk_sample(true);
    }

    #[test]
    fn late_zero_offset_behind_the_endpoint_keeps_the_drawn_end_during_grace() {
        check_late_midwalk_sample(false);
    }

    fn check_late_midwalk_sample(in_flight: bool) {
        let mut l = MovementLane { strict: true, ..lane() };
        l.heartbeat.last_round_trip_ms = Some(318);
        let start = at(4811, 5662);
        let target = at(4796, 5666);
        let midwalk = at(4805, 5663);
        verify(&mut l, start, 16_000);
        l.request_move(target, true, Some(ME), Some(start), 16_440).unwrap();
        let arrival = l.arrival_ms().unwrap();
        // Both payloads arrive after drawn arrival with the same 318 ms ping.
        let t_late = arrival + 50;
        let drawn_before = l.predicted(t_late).unwrap();
        assert!((drawn_before[0] - 4796.0).abs() < 0.05 && (drawn_before[1] - 5666.0).abs() < 0.05);
        // The helper derives offsets from receive time, which would mark both packets stopped.
        let target_offset = if in_flight { offset_to(midwalk, target) } else { [0, 0] };
        let event = WorldEvent::WalkVerified { position: midwalk, stamina: 1, target_offset };
        l.observe(&event, Some(midwalk), Some(ME), t_late);
        assert_eq!(l.view(std::time::Instant::now()).confirmed, Some(point(midwalk)));
        assert_eq!(focus_at(&l, t_late), Some(point(target)));
        if in_flight {
            assert!(l.request.is_some_and(|r| r.target == target && !r.confirmed));
        }
        // Must NOT start a backward drift back toward (4805, 5663)!
        assert!(l.drift.is_none(), "late sample {target_offset:?} must not start backward drift");
        let drawn_after = l.predicted(t_late + 100).unwrap();
        assert!((drawn_after[0] - 4796.0).abs() < 0.05 && (drawn_after[1] - 5666.0).abs() < 0.05, "hero stayed outside town: {drawn_after:?}");
        // Server then confirms arrival at (4796, 5666).
        verify(&mut l, target, t_late + 300);
        let drawn_final = l.predicted(t_late + 350).unwrap();
        assert_eq!(drawn_final, [4796.0, 5666.0]);
    }

    /// A 2-subtile-wide doorway, bridge neck, or staircase whose jamb is clipped by a straight ray
    /// redirects cleanly to a verified pass-through cell across the passage with zero step stop.
    #[test]
    fn wide_doorway_or_staircase_jamb_clip_redirects_cleanly() {
        // Horizontal wall at z = 5020 with a 4-raw-cell opening x = 5020..=5023 -> 2 player-walkable
        // cells (5021, 5020) and (5022, 5020) flanked by blocked jambs (5020, 5020) and (5023, 5020).
        // Ray (5021, 5022) -> (5019, 5014) has px=3, py=9 so ray_trace skips (5020, 5020) while
        // walk_step clips jamb (5020, 5020) on frame 4.
        let passage = planner(|x, y| y == 5020 && !(5020..=5023).contains(&x));
        let mut l = MovementLane { strict: true, planner: Some(passage), ..lane() };
        let from = at(5021, 5022);
        let across = at(5019, 5014);
        verify(&mut l, from, 0);
        let cmd = l.request_move(across, true, Some(ME), Some(from), 100).unwrap();
        let MoveCommand::Run(sent) = cmd else { panic!("expected run command, got {cmd:?}") };
        assert_eq!((l.doorway_chokes, l.step_stops), (1, 0), "wide doorway redirect must clear jamb cleanly");
        assert_eq!(sent, at(5021, 5019), "sent target passes cleanly across the 2-cell doorway");
        assert_eq!(l.request.unwrap().target, sent);
    }

    /// Corner-slide recovery picks forward-progressing open cells around a blocking corner and
    /// routes cleanly past a wall corner when direct `player_path` stalls (`NoPath` beyond A* radius).
    #[test]
    fn corner_slide_and_far_wall_corner_recovery_advance_past_obstacle() {
        // Corner obstacle: fence along y == 5008 for x <= 5007 (closes (5007, 5009) and (5008, 5008)).
        let fence = planner(|x, y| y == 5008 && x <= 5007);
        let from = [5008u16, 5009];
        let goal = [4988u16, 5007];
        let slides = corner_slide_targets(&fence, from, goal, [5007, 5009], WALK_PATH_MASK, &[]);
        assert!(!slides.is_empty(), "corner_slide_targets finds open slide cells past the fence corner");
        assert!(slides.iter().all(|&c| fence.server_path(c, c).is_some()), "every slide candidate is open");
        assert!(slides.iter().any(|&c| c[0] < from[0] && c[1] > from[1]), "slides around the south-west corner: {slides:?}");

        // Standing on the corner at (5008, 5009) and clicking 20 subtiles past the fence (beyond 18-subtile A*):
        // source player_path returns NoPath("no free step"), so recovery routes around the corner instead of stalling.
        let mut l = MovementLane { strict: true, planner: Some(fence), ..lane() };
        let start = at(from[0], from[1]);
        verify(&mut l, start, 0);
        let cmd = l.request_move(at(goal[0], goal[1]), true, Some(ME), Some(start), 100).unwrap();
        let MoveCommand::Run(sent) = cmd else { panic!("expected run command, got {cmd:?}") };
        assert_ne!(sent, start, "must route around fence corner instead of stalling");
        assert_eq!(l.step_stops, 0);
    }

    /// Clicking or holding diagonally into a blocked camp fence/tent projects onto the nearest
    /// reachable walkable tile advancing along the obstacle, whereas clicking strictly head-on into
    /// an infinite flat wall does not veer sideways.
    #[test]
    fn blocked_fence_click_projects_diagonally_without_head_on_veer() {
        // Solid fence along x <= 5000 (blocks x == 5001 for SMALL footprint). Hero stands at (5002, 5000).
        let fence = planner(|x, _| x <= 5000);
        let hero = at(5002, 5000);

        // Angled click into the fence (5000, 5001): prepare_blocked_target hits hero -> projects south along fence.
        let mut l = MovementLane { strict: true, planner: Some(fence.clone()), ..lane() };
        verify(&mut l, hero, 0);
        let cmd = l.request_move(at(5000, 5001), true, Some(ME), Some(hero), 100).unwrap();
        let MoveCommand::Run(sent) = cmd else { panic!("expected run command, got {cmd:?}") };
        assert_eq!(sent.x, 5002, "stays on open side of fence: {sent:?}");
        assert!(sent.y > hero.y, "slides south along fence in click direction: {sent:?}");
        assert_eq!(l.step_stops, 0);

        // Head-on perpendicular click straight into the flat wall (4999, 5000): no sideways veer.
        let mut head_on = MovementLane { strict: true, planner: Some(fence), ..lane() };
        verify(&mut head_on, hero, 0);
        let cmd = head_on.request_move(at(4999, 5000), true, Some(ME), Some(hero), 100).unwrap();
        assert_eq!(cmd, MoveCommand::Run(hero), "head-on flat wall click stays put");
    }

    /// Clicking an open tile behind a finite camp fence while standing on the wall face (where
    /// source Toward + 200-node A* return NoPath) takes a verified corner leg around the fence.
    #[test]
    fn wall_face_click_across_finite_fence_takes_corner_leg() {
        // Matches the finite wall geometry: wall at x = 5012, y <= 5018; hero at wall face (5014, 5009).
        let wall = planner(|x, y| x == 5012 && y <= 5018);
        let face = at(5014, 5009);
        let outside = at(5010, 5009);
        let mut l = MovementLane { strict: true, planner: Some(wall), ..lane() };
        verify(&mut l, face, 0);
        let cmd = l.request_move(outside, true, Some(ME), Some(face), 100).unwrap();
        let MoveCommand::Run(sent) = cmd else { panic!("expected run command, got {cmd:?}") };
        assert_ne!(sent, face, "must route around fence end instead of stalling at wall face");
        assert!(sent.y >= 5018, "corner leg clears the south end of the fence: {sent:?}");
        assert_eq!(l.step_stops, 0);
    }

    /// Stamina exhaustion (Run -> Walk) and recovery (Walk -> Run) mid-travel re-anchor the active
    /// path at the current drawn point with zero backward or forward position snap.
    #[test]
    fn stamina_exhaustion_and_recovery_mid_run_preserve_continuous_position() {
        let mut l = MovementLane { strict: true, ..lane() };
        let start = at(5000, 5000);
        let target = at(5035, 5000);
        verify(&mut l, start, 0);
        l.request_move(target, true, Some(ME), Some(start), 0).unwrap();

        // After 1000 ms of running at 14.0625 subtiles/s, hero is around x = 5014.06.
        let before_exhaust = l.predicted(1000).unwrap();
        assert!(before_exhaust[0] > 5013.5 && before_exhaust[0] < 5014.5, "{before_exhaust:?}");

        // Stamina hits 0 at t = 1000 ms (either via set_body + tick or set_body_at): zero snap!
        l.set_body(true, locomotion::SpeedStats::default());
        l.tick(Some(ME), 1000);
        let at_exhaust = l.predicted(1000).unwrap();
        assert!(
            (at_exhaust[0] - before_exhaust[0]).abs() < 1e-3 && (at_exhaust[1] - before_exhaust[1]).abs() < 1e-3,
            "stamina exhaustion must not snap backward: {before_exhaust:?} -> {at_exhaust:?}"
        );

        // Next 1000 ms advances at walk speed (~9.375 subtiles/s), not run speed (~14.0625).
        let after_walk = l.predicted(2000).unwrap();
        let walked = after_walk[0] - at_exhaust[0];
        assert!((walked - 9.375).abs() < 0.25, "expected ~9.375 walk advance, got {walked:.3}");

        // Stamina recovers at t = 2000 ms: zero forward jump, then resumes run speed!
        l.set_body_at(false, locomotion::SpeedStats::default(), 2000);
        let at_recover = l.predicted(2000).unwrap();
        assert!(
            (at_recover[0] - after_walk[0]).abs() < 1e-3,
            "stamina recovery must not jump forward: {after_walk:?} -> {at_recover:?}"
        );
        let after_run = l.predicted(2500).unwrap();
        let ran = after_run[0] - at_recover[0];
        assert!((ran - 14.0625 * 0.5).abs() < 0.25, "expected ~7.03 run advance, got {ran:.3}");
    }

    /// A stale in-flight `0x96` WalkVerified (`target_offset == [0, 0]`) from a previous leg arriving
    /// less than one RTT after a brand-new held run was sent must not kill the new request or snap
    /// the hero backward, while a genuine server stop arriving after >= 1 RTT still settles cleanly.
    #[test]
    fn stale_in_flight_zero_offset_verify_does_not_kill_new_held_move() {
        let mut l = MovementLane { strict: true, classic: true, drift_correct: true, ..lane() };
        l.heartbeat.last_round_trip_ms = Some(150);
        let p0 = at(5000, 5000);
        let p1 = at(5010, 5000);
        let p2 = at(5025, 5000);
        verify(&mut l, p0, 0);
        l.request_move(p1, true, Some(ME), Some(p0), 0).unwrap();
        let leg1_end = l.arrival_ms().unwrap();

        // Drawn hero reaches p1 and held mouse immediately sends leg 2 (p1 -> p2).
        l.request_move(p2, true, Some(ME), Some(p0), leg1_end).unwrap();
        assert!(l.moving());

        // 50 ms later (< 150 ms RTT), leg 1's arrival 0x96 at p1 with offset [0, 0] arrives.
        let t_stale = leg1_end + 50;
        let drawn_before = l.predicted(t_stale).unwrap();
        let stale_verify = WorldEvent::WalkVerified { position: p1, stamina: 50, target_offset: [0, 0] };
        l.observe(&stale_verify, Some(p1), Some(ME), t_stale);
        assert!(l.moving(), "stale in-flight 0x96 from leg 1 must not kill leg 2");
        assert!(!l.request.unwrap().confirmed, "stale 0x96 must not falsely mark leg 2 confirmed");
        assert_eq!(l.predicted(t_stale), Some(drawn_before), "no backward snap on stale 0x96");
        assert!(l.predicted(t_stale + 400).unwrap()[0] > drawn_before[0] + 4.0, "hero continues running leg 2");

        // After >= RTT (e.g. 300 ms into leg 2), a genuine early server stop with [0, 0] still ends the run.
        let t_stop = leg1_end + 300;
        let stop_pos = at(5014, 5000);
        let genuine_stop = WorldEvent::WalkVerified { position: stop_pos, stamina: 50, target_offset: [0, 0] };
        l.observe(&genuine_stop, Some(stop_pos), Some(ME), t_stop);
        assert!(!l.moving(), "genuine early server stop after >= RTT must end the request");
    }

    /// A local `S2C 0x15` reassign cleanly clears stale walk/NPC/pace/step-stop state, and a late
    /// disagreeing `0x95` Vitals / `0x16` UnitUpdates ends an already-arrived request instead of
    /// restarting a zombie walk from the server point back to the stale target.
    #[test]
    fn server_reassign_and_late_vitals_disagreement_clear_stale_walk_state_without_oscillation() {
        let mut l = MovementLane { strict: true, sync_blend: true, ..lane() };
        l.set_plan_collision(Some(planner(|_, _| false)), 0);
        let start = at(5000, 5000);
        let target = at(5020, 5000);
        verify(&mut l, start, 0);

        // Start an NPC unit walk so npc_walk & unit_walk_expiry are armed, then simulate a 0x15 reassign.
        let npc = UnitTarget { presence: Some(99), at: at(5015, 5000), size: 2, own: None };
        l.request_unit_walk(super::super::approach_core::UNIT_MONSTER, 99, npc, at(5015, 5000), true, Some(ME), Some(start), 100).unwrap();
        assert!(l.approaching_npc());
        l.pace = 0.88;
        l.step_stop_request = true;
        let reassigned = at(5004, 5000);
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: reassigned }, Some(reassigned), Some(ME), 200);
        assert!(!l.moving());
        assert!(!l.approaching_npc(), "0x15 reassign must clear stale npc_walk flag");
        assert!(!l.step_stop_request, "0x15 reassign must clear stale step_stop_request");
        assert_eq!(l.pace, 1.0, "0x15 reassign must reset pace to 1.0");
        assert_eq!(l.predicted(200), Some(point(reassigned)));

        // Start a walk that finishes locally at arrival, then receives a late disagreeing 0x95 Vitals.
        l.request_move(target, true, Some(ME), Some(reassigned), 300).unwrap();
        let late = l.arrival_ms().unwrap() + 100;
        let server_behind = at(5010, 5000);
        l.observe(
            &WorldEvent::Vitals { life: 50, mana: 20, stamina: 50, position: server_behind },
            Some(server_behind),
            Some(ME),
            late,
        );
        assert!(!l.moving(), "late disagreeing 0x95 must end the finished request instead of restarting it");
        assert_eq!(l.predicted(late), Some(point(server_behind)));
        assert_eq!(l.predicted(late + 500), Some(point(server_behind)), "no zombie walk oscillating back toward old target");
    }

    /// Reproduces the rogue.depth2-front sequence from the release gate log: a run to (5147, 5147)
    /// through a Fallen pack where local unit collision stops client prediction early, followed by
    /// non-interrupting 0x0D SoftHit packets, a 0x95 Vitals update, and the server's 0x96 arrival
    /// 1771 ms after the run request. The client must resume predicting the remaining server-side
    /// run instead of staying frozen until the late 0x96 arrival triggers a drift-after-stop rebase.
    #[test]
    fn server_run_resumes_after_unit_step_stop_soft_hits_and_vitals_rebase() {
        let open_grid = || {
            let (w, h, origin) = (80u32, 80u32, [5110i64, 5120]);
            let grid = d2r_game::walkability::CollisionGrid {
                width: w,
                height: h,
                flags: vec![0u16; (w * h) as usize],
                known: vec![1; (w * h) as usize],
                sha256: String::new(),
            };
            d2r_game::click_path::WalkPlanner { grid: std::sync::Arc::new(grid), origin }
        };
        let fallen = |id, p| units::UnitFact { id, at: p, walk: None, speed: None, big: false, size: 2, drawn: None };
        let start = at(5133, 5143);
        let target = at(5147, 5147);

        let mut l = MovementLane {
            strict: true,
            classic: true,
            classic_sync: true,
            drift_correct: true,
            sync_blend: true,
            log: true,
            planner: Some(open_grid()),
            ..lane()
        };
        l.heartbeat.last_round_trip_ms = Some(80);
        verify(&mut l, start, 201_801);
        l.request_move(target, true, Some(ME), Some(start), 202_507).unwrap();
        assert!(l.moving());

        // A Fallen steps onto the client's predicted line and triggers a local live_step_stop
        // without notifying the server, freezing prediction short of (5147, 5147).
        let on = l.request_path().unwrap().frame_point(202_627.).unwrap().0;
        let blocker = at(on[0].round() as u16 + 2, on[1].round() as u16 + 1);
        l.units.set([fallen(10, blocker)].into_iter(), 202_627);
        let mut t = 202_627;
        while l.moving() && t < 202_999 {
            t += 16;
            l.tick(Some(ME), t);
        }
        assert_eq!(l.live_stops, 1, "local unit collision must halt the initial prediction");
        assert!(!l.moving());
        let stopped_drawn = l.predicted(t).unwrap();

        // Server routed around the Fallen and keeps running through two non-interrupting SoftHits.
        l.observe(&own_message(0x13, at(5135, 5149)), Some(at(5135, 5149)), Some(ME), 202_999);
        assert!(l.moving(), "SoftHit showing server progress past local unit stop must resume prediction");
        let after_hit1 = l.predicted(202_999).unwrap();
        assert!(
            (after_hit1[0] - stopped_drawn[0]).hypot(after_hit1[1] - stopped_drawn[1]) <= CORRECTION_LOG_SUBTILES,
            "resuming on SoftHit must blend smoothly without a jump: {stopped_drawn:?} -> {after_hit1:?}"
        );
        for tick_ms in (203_015..203_239).step_by(16) {
            l.tick(Some(ME), tick_ms);
        }
        assert!(l.moving(), "resumed server-confirmed run must not be re-halted by stale unit presence");

        l.observe(&own_message(0x13, at(5138, 5149)), Some(at(5138, 5149)), Some(ME), 203_239);
        assert!(l.moving(), "second SoftHit keeps the resumed run going");
        for tick_ms in (203_255..203_477).step_by(16) {
            l.tick(Some(ME), tick_ms);
        }

        // 0x95 Vitals at (5141, 5149), then in-flight 0x96 at (5146, 5148), then terminal 0x96 at (5147, 5147).
        l.observe(
            &WorldEvent::Vitals { life: 80, mana: 40, stamina: 90, position: at(5141, 5149) },
            Some(at(5141, 5149)),
            Some(ME),
            203_477,
        );
        for tick_ms in (203_493..203_950).step_by(16) {
            l.tick(Some(ME), tick_ms);
        }
        l.observe(
            &WorldEvent::WalkVerified { position: at(5146, 5148), stamina: 85, target_offset: [-1, 1] },
            Some(at(5146, 5148)),
            Some(ME),
            203_950,
        );
        for tick_ms in (203_966..204_278).step_by(16) {
            l.tick(Some(ME), tick_ms);
        }
        let before_arrival = l.predicted(204_278).unwrap();
        l.observe(
            &WorldEvent::WalkVerified { position: target, stamina: 82, target_offset: [0, 0] },
            Some(target),
            Some(ME),
            204_278,
        );
        let arrival_gap = (before_arrival[0] - f32::from(target.x)).hypot(before_arrival[1] - f32::from(target.y));
        assert!(
            arrival_gap <= 1.0,
            "drawn hero must reach target before terminal 0x96 at 204278 ms (gap {arrival_gap:.2}, logs: {:?})",
            l.log_lines
        );
        assert!(
            !l.log_lines.iter().any(|line| line.contains("move: correction 204278")),
            "terminal 0x96 at 1771 ms must not log a drift-after-stop rebase: {:?}",
            l.log_lines
        );
        assert!(!l.moving(), "terminal 0x96 [0, 0] ends the resumed run cleanly");
    }

    /// After a local unit-collision stop, either a 0x95 Vitals rebase ahead of the stop or an
    /// in-flight 0x96 WalkVerified with non-zero target_offset matching the sent target resumes
    /// predicting the remaining run so the terminal 0x96 lands without a late drift-after-stop jump.
    #[test]
    fn server_run_resumes_on_vitals_rebase_and_nonzero_verify_offset_after_unit_stop() {
        let open_grid = || {
            let (w, h, origin) = (80u32, 80u32, [5110i64, 5120]);
            let grid = d2r_game::walkability::CollisionGrid {
                width: w,
                height: h,
                flags: vec![0u16; (w * h) as usize],
                known: vec![1; (w * h) as usize],
                sha256: String::new(),
            };
            d2r_game::click_path::WalkPlanner { grid: std::sync::Arc::new(grid), origin }
        };
        let fallen = |id, p| units::UnitFact { id, at: p, walk: None, speed: None, big: false, size: 2, drawn: None };
        let start = at(5133, 5143);
        let target = at(5147, 5147);
        let setup_halted = || {
            let mut l = MovementLane {
                strict: true,
                classic: true,
                classic_sync: true,
                drift_correct: true,
                sync_blend: true,
                log: true,
                planner: Some(open_grid()),
                ..lane()
            };
            l.heartbeat.last_round_trip_ms = Some(80);
            verify(&mut l, start, 201_801);
            l.request_move(target, true, Some(ME), Some(start), 202_507).unwrap();
            let on = l.request_path().unwrap().frame_point(202_627.).unwrap().0;
            let blocker = at(on[0].round() as u16 + 2, on[1].round() as u16 + 1);
            l.units.set([fallen(10, blocker)].into_iter(), 202_627);
            let mut t = 202_627;
            while l.moving() && t < 202_999 {
                t += 16;
                l.tick(Some(ME), t);
            }
            assert_eq!((l.live_stops, l.moving()), (1, false));
            l
        };

        // Case 1: Direct 0x95 Vitals rebase at (5141, 5149) with no prior SoftHit.
        let mut l = setup_halted();
        l.observe(
            &WorldEvent::Vitals { life: 80, mana: 40, stamina: 90, position: at(5141, 5149) },
            Some(at(5141, 5149)),
            Some(ME),
            203_477,
        );
        assert!(l.moving(), "0x95 rebase ahead toward sent target must resume the remaining run");
        for tick_ms in (203_493..204_278).step_by(16) {
            l.tick(Some(ME), tick_ms);
        }
        let before_arrival = l.predicted(204_278).unwrap();
        l.observe(
            &WorldEvent::WalkVerified { position: target, stamina: 82, target_offset: [0, 0] },
            Some(target),
            Some(ME),
            204_278,
        );
        let gap = (before_arrival[0] - f32::from(target.x)).hypot(before_arrival[1] - f32::from(target.y));
        assert!(gap <= 1.0, "hero must finish the resumed run after 0x95 rebase (gap {gap:.2})");
        assert!(!l.log_lines.iter().any(|line| line.contains("move: correction 204278")));

        // Case 2: In-flight 0x96 with non-zero target_offset pointing at (5147, 5147).
        let mut l = setup_halted();
        let before_verify = l.predicted(203_477).unwrap();
        l.observe(
            &WorldEvent::WalkVerified { position: at(5141, 5149), stamina: 88, target_offset: [-6, 2] },
            Some(at(5141, 5149)),
            Some(ME),
            203_477,
        );
        assert!(l.moving(), "non-zero 0x96 target_offset matching sent target must resume the run");
        let after_verify = l.predicted(203_477).unwrap();
        assert!(
            (after_verify[0] - before_verify[0]).hypot(after_verify[1] - before_verify[1]) <= CORRECTION_LOG_SUBTILES,
            "resuming on 0x96 must blend without jumping: {before_verify:?} -> {after_verify:?}"
        );
        for tick_ms in (203_493..204_278).step_by(16) {
            l.tick(Some(ME), tick_ms);
        }
        let before_arrival = l.predicted(204_278).unwrap();
        l.observe(
            &WorldEvent::WalkVerified { position: target, stamina: 82, target_offset: [0, 0] },
            Some(target),
            Some(ME),
            204_278,
        );
        let gap = (before_arrival[0] - f32::from(target.x)).hypot(before_arrival[1] - f32::from(target.y));
        assert!(gap <= 1.0, "hero must finish the resumed run after non-zero 0x96 (gap {gap:.2})");
        assert!(!l.log_lines.iter().any(|line| line.contains("move: correction 204278")));
    }

    /// Genuine server stops (stationary SoftHit, 0x96 [0, 0], 0x0D GetHit/Block, 0x15 reassign,
    /// or server movement away from the target) must never resume a locally halted move.
    #[test]
    fn genuine_server_stop_after_unit_step_stop_never_resumes() {
        let start = at(5000, 5000);
        let target = at(5016, 5000);
        let unit = |p| units::UnitFact { id: 7, at: p, walk: None, speed: None, big: false, size: 2, drawn: None };
        let setup_halted = || {
            let mut l = MovementLane {
                strict: true,
                classic: true,
                classic_sync: true,
                drift_correct: true,
                sync_blend: true,
                planner: Some(planner(|_, _| false)),
                ..lane()
            };
            verify(&mut l, start, 0);
            l.request_move(target, true, Some(ME), Some(start), 0).unwrap();
            let on = l.request_path().unwrap().frame_point(200.).unwrap().0;
            l.units.set([unit(at(on[0].round() as u16 + 2, 5000))].into_iter(), 200);
            let mut t = 200;
            while l.moving() && t < 1000 {
                t += 16;
                l.tick(Some(ME), t);
            }
            assert_eq!((l.live_stops, l.moving()), (1, false));
            (l, t)
        };

        // Stationary SoftHit at the stop point stays standing.
        let (mut l, t) = setup_halted();
        let stopped = l.predicted(t).unwrap();
        let stop_cell = at(stopped[0].round() as u16, 5000);
        l.observe(&own_message(0x13, stop_cell), Some(stop_cell), Some(ME), t + 100);
        assert!(!l.moving(), "stationary SoftHit must not resume");
        assert_eq!(l.predicted(t + 1000), Some(stopped));

        // 0x96 [0, 0] retires halted_move so a later 0x95 never resumes.
        let (mut l, t) = setup_halted();
        let stopped = l.predicted(t).unwrap();
        let stop_cell = at(stopped[0].round() as u16, 5000);
        l.observe(&WorldEvent::WalkVerified { position: stop_cell, stamina: 50, target_offset: [0, 0] }, Some(stop_cell), Some(ME), t + 100);
        l.observe(&WorldEvent::Vitals { life: 80, mana: 40, stamina: 50, position: at(5010, 5000) }, Some(at(5010, 5000)), Some(ME), t + 300);
        assert!(!l.moving(), "0x96 [0, 0] must permanently retire halted_move");

        // 0x0D GetHit (0x06) and Block (0x12) interrupt the server walker in 1.14d and retire halted_move.
        for code in [0x06, 0x12] {
            let (mut l, t) = setup_halted();
            l.observe(&own_message(code, at(5004, 5000)), Some(at(5004, 5000)), Some(ME), t + 100);
            l.observe(&WorldEvent::Vitals { life: 80, mana: 40, stamina: 50, position: at(5010, 5000) }, Some(at(5010, 5000)), Some(ME), t + 300);
            assert!(!l.moving(), "0x0D {code:#x} must retire halted_move");
        }

        // 0x15 reassign retires halted_move.
        let (mut l, t) = setup_halted();
        l.observe(&WorldEvent::Position { unit_type: 0, id: ME, position: at(5004, 5000) }, Some(at(5004, 5000)), Some(ME), t + 100);
        l.observe(&WorldEvent::Vitals { life: 80, mana: 40, stamina: 50, position: at(5010, 5000) }, Some(at(5010, 5000)), Some(ME), t + 300);
        assert!(!l.moving(), "0x15 reassign must retire halted_move");

        // Server moving AWAY from target (e.g. knockback) must not resume.
        let (mut l, t) = setup_halted();
        l.observe(&own_message(0x13, at(4996, 5000)), Some(at(4996, 5000)), Some(ME), t + 100);
        assert!(!l.moving(), "movement away from target must not resume");
    }
}
