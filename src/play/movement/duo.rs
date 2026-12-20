//! The headless live duo checks of the other player tracker and the shared second client
//! (`d2r-client attach ...` with `D2R_MOVE_SCRIPT=ROLE:SECONDS[:OPTIONS]`, one realm game).
//! The duo driver draws nothing. Each client runs [`super::MovementLane`] (and its
//! [`super::others::OthersTracker`]) on the same `ClientWorld` as the window's session does.
//!
//! - `watch:SECONDS[:out=TOWN_SECONDS]` (A): stands still with the lane's pings and prints each other unit's published
//!   pose every 250 ms (`move: other ...`: id, generation, class, drawn subtile point, pose, mode and rate, the server
//!   target, corpse owner, the worn item codes) and every server 0x0F / 0x16 point of it with the per-axis gap
//!   between the drawn point and the server's point (the classic 15-subtile tolerance of
//!   `others::CLASSIC_OTHER_TOLERANCE`). It counts each unit's stops (a travelling pose followed by Standing: run stops
//!   and walk stops; the engine plays the run-stop clip on that change) and its deaths (Death / Dead poses, corpses).
//!   With `out=`, after TOWN_SECONDS it walks out of the camp into the first level 2 room (the explorer of
//!   [`super::script`]) and then follows the nearest other player, staying about 6 subtiles away (HOST POLICY).
//!   Passes when another player was drawn walking and running, every drawn point stayed on its segment between the last
//!   server point and the server's target, and the unit stood once after travel.
//! - `past:SECONDS[:die]` (B): waits for A's unit, then walks to 12 subtiles east of A, runs to 12 west, walks back
//!   east and runs back west (a test driver, HOST POLICY), each leg until the server confirms the end or 6 s pass.
//!   With `die`, it then walks out into the first level 2 room, waits there for another player (up to 30 s) and runs
//!   to the nearest living monster again and again without fighting until the server reports it dead; 4 s later it
//!   sends 0x41 (`MovementLane::request_resurrect`) and logs where the server puts it.
//! - `cast:SECONDS:SKILLS` (the shared second client, e.g. `cast:150:36,51@,59@`): walks out into the first level 2
//!   room, then keeps casting the right-hand skills in turn (0x3C select, then 0x0D on the nearest living monster
//!   within 25 subtiles, or 0x0C at a point: at that monster, or 6 subtiles east of itself; a skill written `NN@`
//!   always casts at the point). While another player is visible and more than 14 subtiles away it runs toward that
//!   player first, so a watcher sees its casts (0x4C / 0x4D) and arrives later at its lingering missiles (0x73).
//!
//! - Walk-out of `past:...:die` and `cast:...`: once another player's server points (0x0F origins, 0x16 and 0x15
//!   points) lead out of the camp, the client runs along them ([`super::trail`]); a straight run stops at the camp
//!   palisade of some seeds. At the trail's end, or without one, the explorer of [`super::script`] goes on.
//! - The watcher logs each cast pose of another player (`move: ... cast pose id ... serial ...`, from 0x4C / 0x4D)
//!   as the world frame draws it (`OtherPlayerPose::Cast`).
//!
//! Every client leaves after SECONDS. Every line starts with `move:`.

use std::collections::HashMap;
use std::io;
use std::time::{Duration, Instant};

use d2_gs::d2gs::{Command, Position, Session, SkillHand, WorldEvent};
use d2_gs::d2gs_messages::ServerMessage;
use d2_gs::movement::{MoveCommand, ServerMotion};
use d2_gs::skill_casts::CastPacket;

use super::locomotion::Locomotion;
use super::others::{OtherLife, OtherPose, OtherUnit};
use super::script::{Explorer, Phase, Rooms};
use super::trail::{TrailWalk, Trails};
use super::{local_position, LifeState, MovementLane};
use crate::world::ClientWorld;

/// A watch line every this often (lane ms).
const SAMPLE_MS: u64 = 250;
/// The B legs: (east offset from A in subtiles, run).
const LEGS: [(f32, bool); 4] = [(12., false), (-12., true), (12., false), (-12., true)];
/// A leg ends after this long without reaching its end (HOST POLICY).
const LEG_MS: u64 = 6_000;
/// The classic tolerance per axis (`others::CLASSIC_OTHER_TOLERANCE`).
const TOLERANCE: f32 = 15.;
/// Field decisions every this often (HOST POLICY).
const FIELD_MS: u64 = 800;
/// A cast every this often (HOST POLICY; the 0x3C select goes 300 ms before it).
const CAST_MS: u64 = 1_400;
/// A tracked other player that lives (no corpse, not dying or dead).
fn lives(units: &std::collections::BTreeMap<u32, OtherUnit>, id: u32) -> bool {
    units.get(&id).is_some_and(|u| u.corpse_of.is_none() && u.life == OtherLife::Alive)
}

/// Cast waits this long in the camp for another player to walk out first (HOST POLICY).
const LEAD_WAIT_MS: u64 = 90_000;
/// A trail that grew within this long still leads (HOST POLICY).
const LEAD_PAUSE_MS: u64 = 5_000;
/// The dead client asks for the resurrect this long after the death (HOST POLICY).
const RESURRECT_AFTER_MS: u64 = 4_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Role {
    Watch,
    Past,
    Cast,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Plan {
    pub role: Role,
    pub seconds: u64,
    /// Watch: walk out after this many seconds.
    pub out_after: Option<u64>,
    /// Past: walk out after the legs and die.
    pub die: bool,
    /// Cast: (skill id, always at a point).
    pub skills: Vec<(u16, bool)>,
}

/// `watch:SECONDS[:out=TOWN_SECONDS]` / `past:SECONDS[:die]` / `cast:SECONDS:SKILLS`.
pub fn plan(text: &str) -> Option<Plan> {
    let mut parts = text.split(':');
    let role = match parts.next()? {
        "watch" => Role::Watch,
        "past" => Role::Past,
        "cast" => Role::Cast,
        _ => return None,
    };
    let mut plan = Plan { role, seconds: parts.next()?.parse().ok()?, out_after: None, die: false, skills: Vec::new() };
    for option in parts {
        match (role, option) {
            (Role::Watch, o) if o.starts_with("out=") => plan.out_after = Some(o[4..].parse().ok()?),
            (Role::Past, "die") => plan.die = true,
            (Role::Cast, list) if plan.skills.is_empty() => {
                for s in list.split(',') {
                    let (id, at) = s.strip_suffix('@').map_or((s, false), |id| (id, true));
                    plan.skills.push((id.parse().ok()?, at));
                }
            }
            _ => return None,
        }
    }
    (role != Role::Cast || !plan.skills.is_empty()).then_some(plan)
}

fn on_segment(p: [f32; 2], from: [f32; 2], to: [f32; 2]) -> bool {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let len = dx.hypot(dy);
    let along = (p[0] - from[0]).hypot(p[1] - from[1]);
    along <= len + 0.05
}

fn point(p: Position) -> [f32; 2] {
    [f32::from(p.x), f32::from(p.y)]
}

fn position(p: [f32; 2]) -> Position {
    Position { x: p[0].round().clamp(0., 65_535.) as u16, y: p[1].round().clamp(0., 65_535.) as u16 }
}

fn gap(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).abs().max((a[1] - b[1]).abs())
}

fn distance(a: [f32; 2], b: [f32; 2]) -> f32 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

/// A point `short` subtiles before `to` on the line from `from` (HOST POLICY follow target).
fn short_of(from: [f32; 2], to: [f32; 2], short: f32) -> [f32; 2] {
    let d = distance(from, to);
    if d <= short {
        return from;
    }
    let k = (d - short) / d;
    [from[0] + (to[0] - from[0]) * k, from[1] + (to[1] - from[1]) * k]
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stage {
    Town,
    Out,
    Field { since: u64 },
}

/// The per-axis gaps of server points against the drawn point (module note).
#[derive(Default, Debug)]
struct Gaps {
    within: u32,
    beyond: u32,
    max: f32,
}

impl Gaps {
    fn add(&mut self, g: f32) {
        if g <= TOLERANCE {
            self.within += 1;
        } else {
            self.beyond += 1;
        }
        self.max = self.max.max(g);
    }
}

/// The pose kind of a watch sample (stop counting).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Walk,
    Run,
    Stand,
    Cast,
    Dying,
}

fn kind(pose: &OtherPose) -> Kind {
    match pose {
        OtherPose::Travel(m) if m.locomotion == Locomotion::Run => Kind::Run,
        OtherPose::Travel(_) => Kind::Walk,
        OtherPose::Standing => Kind::Stand,
        OtherPose::Cast(_) => Kind::Cast,
        OtherPose::Death | OtherPose::Dead => Kind::Dying,
    }
}

/// The nearest living other player (drawn point at `t`).
fn nearest_player(units: &std::collections::BTreeMap<u32, OtherUnit>, from: [f32; 2], t: u64) -> Option<(u32, [f32; 2])> {
    units
        .values()
        .filter(|u| u.corpse_of.is_none() && u.life == OtherLife::Alive)
        .map(|u| (u.id, u.at(t as f64)))
        .min_by(|a, b| distance(from, a.1).total_cmp(&distance(from, b.1)))
}

/// The nearest living monster within `range` subtiles.
/// HOST POLICY: units in an Act 1 town room (level 1: the camp NPCs) and any player's hireling (`0xAC` hireling
/// owner) are never targets.
fn nearest_monster(world: &ClientWorld, rooms: &Rooms, from: [f32; 2], range: f32, skipped: &std::collections::BTreeSet<u32>) -> Option<(u32, [f32; 2])> {
    world
        .monsters
        .units()
        .filter(|m| m.alive() && !skipped.contains(&m.id.0) && rooms.level_at(m.position) != Some(1))
        .filter(|m| !matches!(&m.instance, crate::monsters::MonsterInstance::Special { info, .. } if info.hireling_owner.is_some()))
        .map(|m| (m.id.0, point(m.position)))
        .filter(|(_, p)| distance(from, *p) <= range)
        .min_by(|a, b| distance(from, a.1).total_cmp(&distance(from, b.1)))
}

/// The live run (module note).
pub fn run(mut session: Session, mut world: ClientWorld, plan_text: &str) -> Result<(), Box<dyn std::error::Error>> {
    let plan = plan(plan_text).ok_or("D2R_MOVE_SCRIPT: use watch:SECONDS[:out=S], past:SECONDS[:die] or cast:SECONDS:SKILLS")?;
    let role = plan.role;
    let seconds = plan.seconds;
    session.set_read_timeout(Duration::from_millis(20))?;
    let hardcore = d2_gs::party_roster::hardcore_game(&session.flags);
    let mut lane = MovementLane::from_env(hardcore);
    let started = Instant::now();
    let now = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut loaded = false;
    let mut last_sample = 0u64;
    let mut walked = false;
    let mut ran = false;
    let mut stood_after_travel = false;
    let mut travelled = false;
    let mut off_segment = 0u32;
    let mut samples = 0u32;
    let mut max_units = 0usize;
    let mut leg = 0usize;
    let mut leg_since = None::<(u64, Position)>;
    let mut anchor = None::<[f32; 2]>;
    // watch counters
    let mut gaps_0f = Gaps::default();
    let mut gaps_16 = Gaps::default();
    let mut last_kind: HashMap<u32, Kind> = HashMap::new();
    let (mut run_stops, mut walk_stops, mut deaths_seen, mut corpses_seen) = (0u32, 0u32, 0u32, 0u32);
    let mut corpse_ids = Vec::new();
    // out / field
    let mut stage = if role == Role::Cast { Stage::Out } else { Stage::Town };
    let mut explorer = Explorer::new(0);
    let mut rooms = Rooms::default();
    let mut next_field = 0u64;
    let mut died_at = None::<u64>;
    let mut resurrect_sent = None::<u64>;
    let mut revived = None::<(u64, Option<Position>, Option<bool>)>;
    let mut was_alive = true;
    let mut hunt_turn = 0usize;
    let mut guide_notes = 0u32;
    // Past and Cast: other players' server points, and the walk along the trail of one that left the camp
    let mut trails = Trails::default();
    let mut walk = None::<(u32, TrailWalk)>;
    // the trail (unit, its length) whose end the walk reached: walked again only after it grew
    let mut walk_ended = None::<(u32, usize)>;
    let mut lead_wait = None::<u64>;
    let mut lead_noted = false;
    let mut cast_poses = 0u32;
    let mut last_cast: HashMap<u32, u32> = HashMap::new();
    // monsters that stayed passive next to the hunter (HOST POLICY: 6 s in contact without the hunter dying)
    let mut skipped = std::collections::BTreeSet::<u32>::new();
    let mut contact = None::<(u32, u64)>;
    // cast
    let mut selected = None::<u16>;
    let mut cast_turn = 0usize;
    let (mut casts_on, mut casts_at, mut selects) = (0u32, 0u32, 0u32);
    let mut next_cast = 0u64;
    // other players' casts seen (0x4C / 0x4D) and missiles synced on view entry (0x73)
    let (mut seen_on, mut seen_at, mut seen_missiles) = (0u32, 0u32, 0u32);
    // this client's own casts as the server confirms them (0x4C / 0x4D of the local player)
    let (mut own_on, mut own_at) = (0u32, 0u32);
    let auto_accept_party = std::env::var("D2R_PARTY_AUTO_ACCEPT").is_ok_and(|v| v.trim() == "1");
    let auto_trade_peer = std::env::var("D2R_TRADE_AUTO_PEER").is_ok_and(|v| v.trim() == "1");
    let auto_chat_peer = std::env::var("D2R_CHAT_AUTO_PEER").is_ok_and(|v| v.trim() == "1");
    let mut chat_peer_replied = false;
    let mut party_requests = d2_gs::party_roster::PartyRequests::new();
    let mut trade_peer_offered = false;
    let mut trade_peer_gold: u32 = 0;
    let mut trade_peer_accept_at: Option<u64> = None;
    let mut trade_peer_pick_item: Option<u32> = None;
    println!("move: duo {plan_text}, prediction velocities {}", if lane.velocities.is_some() { "installed" } else { "absent" });
    loop {
        match session.next_world_event() {
            Ok(Some(event)) => {
                world.apply(&event);
                if let Some(p) = local_position(&event, world.player_id) {
                    world.position = Some(p);
                }
                rooms.on_event(&event);
                let t = now();
                match &event {
                    WorldEvent::Movement { unit_type: 0, id, origin, target, mode } if Some(*id) != world.player_id => {
                        trails.record(*id, point(*origin), t);
                        let drawn = lane.players.units.get(id).filter(|u| u.corpse_of.is_none()).map(|u| u.at(t as f64));
                        let g = drawn.map(|d| gap(d, point(*origin)));
                        if let Some(g) = g {
                            gaps_0f.add(g);
                        }
                        println!(
                            "move: {t} server 0x0F id {id} mode 0x{mode:02X} origin ({}, {}) target ({}, {}) drawn before {drawn:?} axis gap {g:?}",
                            origin.x, origin.y, target.x, target.y
                        );
                    }
                    WorldEvent::Motion(ServerMotion::UnitUpdates(list)) => {
                        for e in list.iter().filter(|e| e.unit_type == 0 && Some(e.unit_id) != world.player_id) {
                            trails.record(e.unit_id, point(e.position), t);
                            if let Some(u) = lane.players.units.get(&e.unit_id).filter(|u| u.corpse_of.is_none()) {
                                let travelling = u.travelling(t as f64).is_some();
                                let g = gap(u.at(t as f64), point(e.position));
                                if travelling {
                                    gaps_16.add(g);
                                }
                                println!("move: {t} server 0x16 id {} at ({}, {}) travelling {travelling} axis gap {g:.2}", e.unit_id, e.position.x, e.position.y);
                            }
                        }
                    }
                    WorldEvent::Cast(CastPacket::OnUnit { unit_type: 0, unit_id, skill, level, target_type, target_id, .. }) if Some(*unit_id) != world.player_id => {
                        seen_on += 1;
                        println!("move: {t} other cast 0x4C id {unit_id} skill {skill} level {level} on unit {target_type}:{target_id}");
                    }
                    WorldEvent::Cast(CastPacket::AtPoint { unit_type: 0, unit_id, skill, level, x, y, .. }) if Some(*unit_id) != world.player_id => {
                        seen_at += 1;
                        println!("move: {t} other cast 0x4D id {unit_id} skill {skill} level {level} at ({x}, {y})");
                    }
                    WorldEvent::Cast(CastPacket::OnUnit { unit_type: 0, skill, .. }) => {
                        own_on += 1;
                        println!("move: {t} own cast 0x4C skill {skill} confirmed");
                    }
                    WorldEvent::Cast(CastPacket::AtPoint { unit_type: 0, skill, x, y, .. }) => {
                        own_at += 1;
                        println!("move: {t} own cast 0x4D skill {skill} at ({x}, {y}) confirmed");
                    }
                    // the server's answers to the own skill selects and casts (0x23 select, 0x5A event: 14 = CANTDOTHAT)
                    WorldEvent::SkillSelected { unit_type: 0, id, hand, skill, .. } if Some(*id) == world.player_id => {
                        println!("move: {t} server 0x23 own hand {hand} skill {skill}");
                    }
                    WorldEvent::GameMessage(event_type) => {
                        println!("move: {t} server 0x5A event {event_type}");
                    }
                    WorldEvent::Message(ServerMessage::Missile(m)) => {
                        seen_missiles += 1;
                        println!("move: {t} missile 0x73 {} of unit {}:{} at ({}, {}) frame {}", m.missile, m.unit_type, m.unit_id, m.x, m.y, m.current_frame);
                    }
                    WorldEvent::Position { unit_type: 0, id, position } => {
                        let local = Some(*id) == world.player_id;
                        if !local {
                            trails.record(*id, point(*position), t);
                        }
                        println!("move: {t} server 0x15 id {id} ({}, {}) local {local}", position.x, position.y);
                    }
                    WorldEvent::Message(ServerMessage::Chat(c)) if auto_chat_peer => {
                        let sender = String::from_utf8_lossy(&c.name);
                        let msg_txt = String::from_utf8_lossy(&c.message);
                        println!("move: {t} chat auto-peer received S2C 0x26 type={} unit={} from={:?} msg={:?}", c.chat_type, c.unit_id, sender, msg_txt);
                        if !chat_peer_replied && Some(c.unit_id) != world.player_id && !msg_txt.contains("Peer ack Round 42") {
                            chat_peer_replied = true;
                            use d2_gs::d2gs_messages::{c2s, ClientMessage};
                            let reply = ClientMessage::Chat(c2s::Chat {
                                chat_type: 1,
                                language: 0,
                                message: b"Peer ack Round 42!".to_vec(),
                                target: Vec::new(),
                                extra: Vec::new(),
                            });
                            let res = session.send_message(&reply);
                            println!("move: {t} chat auto-peer sent C2S 0x15 reply -> {res:?}");
                        }
                    }
                    WorldEvent::Ui(d2_gs::ui_commands::ServerUiPacket::TradeUi(action)) if auto_trade_peer => {
                        use d2_gs::d2gs_messages::{c2s, ClientMessage};
                        let send_btn = |session: &mut Session, button: u16, gold: u32| {
                            let msg = ClientMessage::UiButton(c2s::UiButton {
                                button,
                                param_high: (gold >> 16) as u16,
                                param_low: gold as u16,
                            });
                            let _ = session.send_message(&msg);
                        };
                        println!("move: {t} trade auto-peer saw 0x77 action=0x{action:02X}");
                        match *action {
                            0x01 => {
                                // Partner invited us to trade: Agree (0x4F 3).
                                trade_peer_offered = false;
                                trade_peer_gold = 0;
                                trade_peer_accept_at = None;
                                trade_peer_pick_item = None;
                                send_btn(&mut session, 3, 0);
                                println!("move: {t} trade auto-peer sent Agree (0x4F 3)");
                            }
                            0x06 => {
                                // Trade window open (state 3): offer 100 gold (if carried >= 100) + 1 bag item once.
                                if !trade_peer_offered {
                                    trade_peer_offered = true;
                                    let carried = world.hud.attributes.get(&14).copied().unwrap_or(0).max(0) as u32;
                                    trade_peer_gold = carried.min(100);
                                    if trade_peer_gold > 0 {
                                        send_btn(&mut session, 8, trade_peer_gold);
                                    }
                                    println!("move: {t} trade auto-peer gold offer {} (carried={carried})", trade_peer_gold);
                                    if let Some(bag_it) = world.items.items().find(|i| {
                                        world.items.is_local(i)
                                            && matches!(i.place, crate::live_items::Place::Bag { .. })
                                            && i.code.as_ref().is_some_and(|c| c.as_str() != "box")
                                    }) {
                                        let id = bag_it.id;
                                        let pick = d2_gs::item_commands::ItemCommand::PickUpStoredItem {
                                            item: d2_gs::item_commands::ItemGuid(id),
                                        };
                                        if session.send_item(&pick).is_ok() {
                                            trade_peer_pick_item = Some(id);
                                            println!("move: {t} trade auto-peer picked bag item {id} for trade offer");
                                        }
                                    }
                                }
                            }
                            0x05 => {
                                // Partner accepted: schedule our Accept (0x4F 4) 700ms later so partner captures green UI.
                                trade_peer_accept_at = Some(t + 700);
                                println!("move: {t} trade auto-peer saw partner Accept, scheduling Accept at {}", t + 700);
                            }
                            0x02 | 0x0C | 0x0D => {
                                trade_peer_offered = false;
                                trade_peer_gold = 0;
                                trade_peer_accept_at = None;
                                trade_peer_pick_item = None;
                                println!("move: {t} trade auto-peer closed (0x{action:02X})");
                            }
                            _ => {}
                        }
                    }
                    WorldEvent::Item(pkt) if auto_trade_peer && trade_peer_pick_item == Some(pkt.item_id) => {
                        if matches!(world.items.get(pkt.item_id).map(|i| i.place), Some(crate::live_items::Place::Cursor)) {
                            let place = d2_gs::item_commands::ItemCommand::PlaceCursorItem {
                                item: d2_gs::item_commands::ItemGuid(pkt.item_id),
                                cell: d2_gs::item_commands::GridCell { x: 0, y: 0 },
                                page: d2_gs::item_commands::StoragePage::Trade,
                            };
                            if session.send_item(&place).is_ok() {
                                println!("move: {t} trade auto-peer placed item {} onto Trade grid (0,0)", pkt.item_id);
                            }
                            trade_peer_pick_item = None;
                        }
                    }
                    _ => {}
                }
                lane.observe(&event, world.position, world.player_id, t);
                lane.players.resolve_cast_targets(&|kind, id| match kind {
                    1 => world.monsters.get(d2_gs::monsters::ServerUnitId(id)).map(|m| point(m.position)),
                    _ => None,
                });
                if matches!(event, WorldEvent::LoadComplete) {
                    loaded = true;
                    println!("move: world loaded at {t} ms, position {:?}, player {:?}", world.position, world.player_id);
                }
                if lane.ended {
                    return Err("0xB0 before the duo script finished".into());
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
        lane.set_other_item_speeds((world.items.revision(), world.resistance.others_revision()), &|id, class| super::others::unit_speed(&world.resistance, &world.items, id, class), t);
        for command in lane.tick(world.player_id, t) {
            session.send_move(&command)?;
        }
        if auto_trade_peer && let Some(at) = trade_peer_accept_at && t >= at {
            use d2_gs::d2gs_messages::{c2s, ClientMessage};
            trade_peer_accept_at = None;
            let msg = ClientMessage::UiButton(c2s::UiButton {
                button: 4,
                param_high: (trade_peer_gold >> 16) as u16,
                param_low: trade_peer_gold as u16,
            });
            let _ = session.send_message(&msg);
            println!("move: {t} trade auto-peer sent Accept (0x4F 4, gold={})", trade_peer_gold);
        }
        if auto_accept_party {
            use d2_gs::party_roster::{PartyAction, PartyState};
            let _ = party_requests.retire_unanswered(t);
            if let Some(inviter) = world.party.members().into_iter().find(|m| {
                Some(m.player) != world.player_id && m.party_state.map(PartyState::from_raw) == Some(PartyState::InvitedBy)
            }) {
                if let Ok(cmd) = party_requests.request(&world.party, PartyAction::Accept, inviter.player) {
                    if session.send_party(&cmd).is_ok() {
                        party_requests.written(t);
                        println!("move: {t} party auto-accept sent to {} ({})", inviter.player, inviter.name);
                    } else {
                        party_requests.cancel();
                    }
                }
            }
        }
        if !loaded || world.player_id.is_none() {
            continue;
        }
        // the local life (die / resurrect)
        let alive = lane.life == LifeState::Alive;
        if was_alive && !alive {
            died_at.get_or_insert(t);
            println!("move: {t} local player {:?} at {:?}, in_town {in_town}", lane.life, world.position);
        }
        if !was_alive && alive && resurrect_sent.is_some() && revived.is_none() {
            revived = Some((t, world.position, world.in_town()));
            println!("move: {t} local player alive again at {:?}, in_town {:?}", world.position, world.in_town());
        }
        was_alive = alive;
        if t >= last_sample + SAMPLE_MS {
            last_sample = t;
            let view = lane.players.publish(&world.items, in_town);
            max_units = max_units.max(view.units.len());
            for ((id, generation, class, at, pose, worn, corpse_of), (unit, _)) in view.at(t as f64).into_iter().zip(view.units.iter()) {
                samples += 1;
                if let Some(owner) = corpse_of {
                    if !corpse_ids.contains(&id) {
                        corpse_ids.push(id);
                        corpses_seen += 1;
                        println!("move: {t} corpse {id} of {owner} at ({:.0}, {:.0})", at[0], at[1]);
                    }
                } else {
                    if !on_segment(at, unit.path.from, unit.path.to) {
                        off_segment += 1;
                    }
                    let k = kind(&pose);
                    let before = last_kind.insert(id, k);
                    match (before, k) {
                        (Some(Kind::Run), Kind::Stand) => {
                            run_stops += 1;
                            println!("move: {t} stop id {id}: run -> standing at ({:.2}, {:.2}) in_town {in_town}", at[0], at[1]);
                        }
                        (Some(Kind::Walk), Kind::Stand) => {
                            walk_stops += 1;
                            println!("move: {t} stop id {id}: walk -> standing at ({:.2}, {:.2}) in_town {in_town}", at[0], at[1]);
                        }
                        (b, Kind::Dying) if b != Some(Kind::Dying) => {
                            deaths_seen += 1;
                            println!("move: {t} death id {id}: {pose:?} at ({:.2}, {:.2})", at[0], at[1]);
                        }
                        (Some(Kind::Dying), k) if k != Kind::Dying => println!("move: {t} alive again id {id}: {pose:?} at ({:.2}, {:.2})", at[0], at[1]),
                        _ => {}
                    }
                    if let OtherPose::Cast(c) = pose {
                        if last_cast.insert(id, c.serial) != Some(c.serial) {
                            cast_poses += 1;
                            println!("move: {t} cast pose id {id} serial {} skill {} target {:?} at ({:.2}, {:.2})", c.serial, c.skill, c.target, at[0], at[1]);
                        }
                    }
                    match pose {
                        OtherPose::Travel(m) => {
                            travelled = true;
                            match m.locomotion {
                                Locomotion::Walk | Locomotion::TownWalk => walked = true,
                                Locomotion::Run => ran = true,
                                _ => {}
                            }
                        }
                        OtherPose::Standing if travelled => stood_after_travel = true,
                        _ => {}
                    }
                }
                let mode = match pose {
                    OtherPose::Travel(m) => format!("{:?} rate {:.4} {:.3} sub/s", m.locomotion, m.rate, m.subtiles_per_second),
                    p => format!("{p:?}"),
                };
                let codes: Vec<&str> = worn.iter().map(|(c, _)| c.as_str()).collect();
                println!(
                    "move: {t} other id {id} gen {generation} class {class} at ({:.2}, {:.2}) {mode} to ({:.0}, {:.0}) corpse_of {corpse_of:?} worn {codes:?} in_town {in_town}",
                    at[0], at[1], unit.path.to[0], unit.path.to[1]
                );
                if role == Role::Past && anchor.is_none() && unit.corpse_of.is_none() {
                    anchor = Some(unit.path.to);
                }
            }
        }
        // stage changes
        if stage == Stage::Town {
            let out = match role {
                Role::Watch => plan.out_after.is_some_and(|s| t >= s * 1000),
                Role::Past => plan.die && leg >= LEGS.len(),
                Role::Cast => true,
            };
            if out {
                stage = Stage::Out;
                println!("move: {t} walking out of the camp from {:?}", world.position);
            }
        }
        if role == Role::Past && stage == Stage::Town {
            if let (Some(a), Some(p)) = (anchor, world.position) {
                if leg < LEGS.len() {
                    let (dx, run) = LEGS[leg];
                    let end = Position { x: (a[0] + dx).round() as u16, y: (a[1] + 2.).round() as u16 };
                    match leg_since {
                        None => match lane.request_move(end, run, world.player_id, world.position, t) {
                            Ok(command) => {
                                session.send_move(&command)?;
                                println!("move: {t} leg {leg} request {command:?} from ({}, {})", p.x, p.y);
                                leg_since = Some((t, end));
                            }
                            Err(why) => {
                                println!("move: {t} leg {leg} refused {why:?}");
                                leg_since = Some((t, end));
                            }
                        },
                        Some((since, end)) => {
                            let there = (i32::from(p.x) - i32::from(end.x)).abs() <= 1 && (i32::from(p.y) - i32::from(end.y)).abs() <= 1;
                            if there || t > since + LEG_MS {
                                println!("move: {t} leg {leg} done, there {there}, position ({}, {})", p.x, p.y);
                                leg += 1;
                                leg_since = None;
                            }
                        }
                    }
                }
            }
        }
        // Follow the other player's trail through camp to avoid the palisade. Cast waits up to
        // LEAD_WAIT_MS for a visible player to start moving. Resume exploration at trail end and
        // finish the stage in the first level 2 room.
        let in_camp = world.position.and_then(|p| rooms.level_at(p)) == Some(1);
        if stage == Stage::Out && matches!(role, Role::Past | Role::Cast) && walk.is_none() && in_camp {
            let grown = |len: usize, id: u32| walk_ended.is_none_or(|(i, n)| i != id || len >= n + 3);
            if let Some((id, points)) = trails.leader(|id| lives(&lane.players.units, id)).filter(|(id, p)| grown(p.len(), *id)) {
                let last = points[points.len() - 1];
                println!("move: {t} walking out along player {id}'s trail: {} server points, last ({:.0}, {:.0}) level {:?}, from {:?}", points.len(), last[0], last[1], rooms.level_at(position(last)), world.position);
                walk = Some((id, TrailWalk::new(points)));
            }
        }
        if stage == Stage::Out && walk.is_some() && world.position.and_then(|p| rooms.level_at(p)) == Some(2) {
            stage = Stage::Field { since: t };
            walk = None;
            println!("move: {t} in the field at {:?}, level 2 (along a player's trail)", world.position);
        }
        if let (Stage::Out, Some((id, w)), Some(me)) = (stage, walk.as_mut(), world.position.map(point)) {
            let id = *id;
            if t >= next_field {
                next_field = t + FIELD_MS;
                if let Some(points) = trails.per_unit.get(&id) {
                    w.extend(points);
                }
                match w.target(me, t) {
                    Some(target) => {
                        if let Ok(command) = lane.request_move(position(target), true, world.player_id, world.position, t) {
                            session.send_move(&command)?;
                            if guide_notes < 40 && guide_notes % 4 == 0 {
                                println!("move: {t} trail step toward ({:.0}, {:.0}) from ({:.0}, {:.0})", target[0], target[1], me[0], me[1]);
                            }
                            guide_notes += 1;
                        }
                    }
                    // caught up with a leader that still walks: wait for its next points
                    None if trails.grew_ms.get(&id).is_some_and(|g| t.saturating_sub(*g) < LEAD_PAUSE_MS) && lives(&lane.players.units, id) => {}
                    None => {
                        let n = trails.per_unit.get(&id).map_or(0, Vec::len);
                        println!("move: {t} end of player {id}'s trail at {:?}, level {:?}; the explorer goes on", world.position, world.position.and_then(|p| rooms.level_at(p)));
                        walk_ended = Some((id, n));
                        walk = None;
                        explorer = Explorer::new(0);
                    }
                }
            }
        } else if stage == Stage::Out && role == Role::Cast && in_camp && walk_ended.is_none() && t < *lead_wait.get_or_insert(t + LEAD_WAIT_MS)
            && lane.players.units.keys().any(|id| lives(&lane.players.units, *id))
        {
            if !lead_noted {
                lead_noted = true;
                println!("move: {t} waiting up to {} s in the camp for another player to walk out first", LEAD_WAIT_MS / 1000);
            }
        } else if stage == Stage::Out {
            let request = explorer.step(world.position, &rooms, t, None);
            for note in explorer.notes.drain(..) {
                println!("move: {t} {note}");
            }
            if explorer.phase != Phase::Out {
                stage = Stage::Field { since: t };
                println!("move: {t} in the field at {:?}, level {:?}", world.position, world.position.and_then(|p| rooms.level_at(p)));
            } else if let Some(MoveCommand::Run(target) | MoveCommand::Walk(target)) = request {
                if let Ok(command) = lane.request_move(target, true, world.player_id, world.position, t) {
                    session.send_move(&command)?;
                }
            }
        }
        if let (Stage::Field { since }, Some(me)) = (stage, world.position.map(point)) {
            let other = nearest_player(&lane.players.units, me, t);
            match role {
                Role::Watch if t >= next_field => {
                    next_field = t + FIELD_MS;
                    if let Some((id, at)) = other.filter(|(_, at)| distance(me, *at) > 10.) {
                        let to = position(short_of(me, at, 6.));
                        if let Ok(command) = lane.request_move(to, true, world.player_id, world.position, t) {
                            session.send_move(&command)?;
                            println!("move: {t} follow {id} at ({:.0}, {:.0}): {command:?}", at[0], at[1]);
                        }
                    }
                }
                Role::Past => {
                    if let Some(at) = died_at {
                        if resurrect_sent.is_none() && t >= at + RESURRECT_AFTER_MS {
                            match lane.request_resurrect() {
                                Ok(command) => {
                                    session.send_move(&command)?;
                                    resurrect_sent = Some(t);
                                    println!("move: {t} sent 0x41 (resurrect) {:.1} s after the death", (t - at) as f32 / 1000.);
                                }
                                Err(why) => {
                                    resurrect_sent = Some(t);
                                    println!("move: {t} resurrect refused {why:?}");
                                }
                            }
                        }
                    } else if t >= next_field {
                        next_field = t + FIELD_MS;
                        let waited = other.is_some_and(|(_, at)| distance(me, at) <= 30.) || t >= since + 30_000;
                        if waited {
                            let target = match nearest_monster(&world, &rooms, me, 60., &skipped) {
                                Some((id, at)) => {
                                    let unit = world.monsters.units().find(|m| m.id.0 == id);
                                    let (label, mode) = unit.map_or(("?".to_string(), 0), |m| (m.label().to_string(), m.mode));
                                    if hunt_turn % 5 == 0 {
                                        println!("move: {t} hunt monster {id} {label} mode {mode} at ({:.0}, {:.0}), {:.1} away", at[0], at[1], distance(me, at));
                                    }
                                    if distance(me, at) <= 3. {
                                        match contact {
                                            Some((c, since)) if c == id && t >= since + 6_000 => {
                                                skipped.insert(id);
                                                contact = None;
                                                println!("move: {t} skip monster {id} {label} mode {mode}: no kill in 6 s of contact");
                                            }
                                            Some((c, _)) if c == id => {}
                                            _ => contact = Some((id, t)),
                                        }
                                    }
                                    at
                                }
                                // no monster in view: run 20 subtiles along the next axis (HOST POLICY)
                                None => {
                                    let a = [[1., 0.], [0., 1.], [-1., 0.], [0., -1.]][(hunt_turn / 5) % 4];
                                    [me[0] + 20. * a[0], me[1] + 20. * a[1]]
                                }
                            };
                            hunt_turn += 1;
                            if distance(me, target) > 1.5 {
                                if let Ok(command) = lane.request_move(position(target), true, world.player_id, world.position, t) {
                                    session.send_move(&command)?;
                                }
                            }
                        }
                    }
                }
                Role::Cast if t >= next_cast => {
                    if let Some((id, at)) = other.filter(|(_, at)| distance(me, *at) > 14.) {
                        next_cast = t + FIELD_MS;
                        let to = position(short_of(me, at, 8.));
                        if let Ok(command) = lane.request_move(to, true, world.player_id, world.position, t) {
                            session.send_move(&command)?;
                            println!("move: {t} toward {id} at ({:.0}, {:.0}): {command:?}", at[0], at[1]);
                        }
                    } else {
                        let (skill, at_point) = plan.skills[cast_turn % plan.skills.len()];
                        if selected != Some(skill) {
                            session.send(Command::SelectSkill { id: skill, hand: SkillHand::Right, source: u32::MAX })?;
                            selected = Some(skill);
                            selects += 1;
                            next_cast = t + 300;
                            println!("move: {t} select right skill {skill}");
                        } else {
                            let monster = nearest_monster(&world, &rooms, me, 25., &skipped);
                            let command = match monster {
                                Some((id, _)) if !at_point => {
                                    casts_on += 1;
                                    Command::CastOn { unit_type: 1, unit_id: id }
                                }
                                Some((_, p)) => {
                                    casts_at += 1;
                                    Command::CastAt(position(p))
                                }
                                None => {
                                    casts_at += 1;
                                    Command::CastAt(position([me[0] + 6., me[1]]))
                                }
                            };
                            println!("move: {t} cast {skill} {command:?} from ({:.0}, {:.0}) other {other:?}", me[0], me[1]);
                            session.send(command)?;
                            cast_turn += 1;
                            next_cast = t + CAST_MS;
                        }
                    }
                }
                _ => {}
            }
        }
        if t >= seconds * 1000 {
            session.send(Command::Leave)?;
            crate::realm_proof::finish_quic_leave(&mut session);
            let passed = match role {
                Role::Watch => walked && ran && stood_after_travel && off_segment == 0,
                Role::Past => leg >= LEGS.len() && (!plan.die || (died_at.is_some() && revived.is_some())),
                Role::Cast => casts_on + casts_at > 0,
            };
            println!(
                "move: leave sent; role {role:?}, stage {stage:?}, max other units {max_units}, samples {samples}, walked {walked}, ran {ran}, stood after travel {stood_after_travel}, off segment {off_segment}, \
                 0x0F axis gaps {gaps_0f:?}, 0x16 axis gaps (travelling) {gaps_16:?}, tracker kept {} warps {}, run stops {run_stops}, walk stops {walk_stops}, deaths seen {deaths_seen}, corpses seen {corpses_seen}, \
                 legs {leg}, died at {died_at:?}, resurrect sent {resurrect_sent:?}, revived {revived:?}, selects {selects}, casts on a unit {casts_on}, casts at a point {casts_at}, other casts seen 0x4C {seen_on} 0x4D {seen_at}, own casts confirmed 0x4C {own_on} 0x4D {own_at}, missiles 0x73 {seen_missiles}, cast poses drawn {cast_poses}, pings {}, pongs {}, passed {passed}",
                lane.players.tolerance_kept, lane.players.tolerance_warps, lane.heartbeat.pings, lane.heartbeat.pongs
            );
            return if passed { Ok(()) } else { Err("the duo script did not pass".into()) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duo_plans_parse() {
        let p = plan("watch:70").unwrap();
        assert_eq!((p.role, p.seconds, p.out_after, p.die), (Role::Watch, 70, None, false));
        assert_eq!(plan("watch:200:out=40").unwrap().out_after, Some(40));
        assert_eq!(plan("past:50").unwrap().role, Role::Past);
        assert!(plan("past:180:die").unwrap().die);
        assert_eq!(plan("cast:150:36,51@,59@").unwrap().skills, vec![(36, false), (51, true), (59, true)]);
        assert_eq!(plan("cast:150"), None, "a cast plan needs skills");
        assert_eq!(plan("past:50:out=3"), None);
        assert_eq!(plan("watch:50:die"), None);
        assert_eq!(plan("bloodmoor:60"), None);
        assert!(on_segment([105., 100.], [100., 100.], [110., 100.]));
        assert!(!on_segment([111., 100.], [100., 100.], [110., 100.]));
    }

    #[test]
    fn follow_targets_stop_short_and_gaps_count_per_axis() {
        assert_eq!(short_of([0., 0.], [10., 0.], 6.), [4., 0.]);
        assert_eq!(short_of([0., 0.], [3., 0.], 6.), [0., 0.], "already near");
        let mut g = Gaps::default();
        g.add(gap([100., 100.], [114., 90.]));
        g.add(gap([100., 100.], [100., 116.]));
        assert_eq!((g.within, g.beyond, g.max), (1, 1, 16.));
        assert_eq!(kind(&OtherPose::Standing), Kind::Stand);
        assert_eq!(kind(&OtherPose::Dead), Kind::Dying);
    }
}
