//! panels: the headless live check of the panels on a 1.14d server (`D2R_PANELS_SCRIPT=1` on the
//! `attach` console path, main.rs HOOK). A test driver only: it writes exactly the commands the window's own path
//! writes, through the same guards, and judges each step only from the server's answers.
//!
//! Steps, in the Act 1 town after `LoadComplete`:
//! 1. **Quest dialogue.** 0x40 (`QuestViews::request_quest_data`); the window's quest presenter reads the answer
//!    (0x28 / 0x29 / 0x52); the first log quest whose confirmed page offers a speech is replayed with
//!    `super::QuestDialogue::play` (the window's click path). PASS when the replay voice plays on the item sound
//!    player (`item_sounds::quest_voice::playing`). Nothing is sent for it.
//! 2. **Belt potion.** `BeltGuard::request(Hotkey column 0)` -> 0x26; PASS on the guard's `Confirmed` completion
//!    (the server's use reply / item update).
//! 3. **Gold deposit.** The bank (objects.txt 267, from its 0x51): run to it (0x04), `StashGuard::open` -> 0x13;
//!    0x77 16 opens it; `StashGuard::deposit` -> 0x4F 20; PASS when `STAT_GOLDBANK` rises (the guard's `Confirmed`).
//!    Then `StashGuard::close` (0x4F 18).
//! 4. **Waypoint.** The town waypoint (119): run to it, `WaypointGuard::interact` -> 0x13; the server's 0x63 opens
//!    the menu; `WaypointGuard::travel` to the Cold Plains (level 3) -> 0x49; PASS when the world confirms level 3.
//! Then 0x69 leave. Each step has a deadline; a failed step is reported and the run continues.
//!
//! The run assumes an empty server cursor for the belt use (the preset character has none; the window's inventory
//! guard would confirm it). Every line starts `panels live:`; the last is the summary.

use std::io;
use std::time::{Duration, Instant};

use d2_gs::belt_commands::{BeltContext, BeltGuard, BeltInput, BeltItemEvent, BeltSlot};
use d2_gs::d2gs::{Command, Position, Session, WorldEvent};
use d2_gs::item_commands::{Cursor, ItemGuid, Outcome};
use d2_gs::monsters::MonsterPacket;
use d2_gs::stash_commands::{StashGuard, StashObject, StashOutcome};
use d2_gs::ui_commands::ServerUiPacket;
use d2_gs::waypoints::{TravelOutcome, WaypointGuard, WaypointLevels};

use d2r_ui::quest_log_panel::LogQuest;

use crate::inventory_actions::ItemRules;
use crate::item_sounds::quest_voice;
use crate::item_sounds::ItemSounds;
use crate::live_items::{Place, BELT_BODY_LOC};
use crate::world::ClientWorld;

pub const ENV: &str = "D2R_PANELS_SCRIPT";
const BANK_CLASS: u16 = 267;
const WAYPOINT_CLASS: u16 = 119;
const COLD_PLAINS: u16 = 3;
const DEPOSIT: u32 = 100_000;
const STEP_MS: u64 = 25_000;
const RUN_EVERY_MS: u64 = 1500;
const OPERATE_WITHIN: i32 = 4;
const SIDESTEP: i32 = 8;
const RUN_CAP_MS: u64 = 170_000;
const UPDATEUI_OPENSTASH: u8 = 16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Loading,
    Quest,
    Belt,
    BankRoute,
    BankOpen,
    Deposit,
    WaypointRoute,
    WaypointMenu,
    Travel,
    Done,
}

enum Leg {
    Near,
    Wait,
    Send(Command),
}

/// A route to an object: 0x04 run to it until near, sidesteps when two runs make no progress.
#[derive(Default)]
struct Route {
    last_run: Option<u64>,
    from: Option<(u16, u16)>,
    still: u8,
    side: u8,
}

impl Route {
    /// The next movement command.
    fn step(&mut self, now: u64, at: Option<Position>, target: (u32, Position)) -> Leg {
        let Some(p) = at else { return Leg::Wait };
        let d = (i32::from(p.x) - i32::from(target.1.x)).abs().max((i32::from(p.y) - i32::from(target.1.y)).abs());
        if d <= OPERATE_WITHIN {
            return Leg::Near;
        }
        if self.last_run.is_some_and(|t| now < t + RUN_EVERY_MS) {
            return Leg::Wait;
        }
        if self.from == Some((p.x, p.y)) {
            self.still += 1;
        } else {
            self.still = 0;
        }
        self.from = Some((p.x, p.y));
        self.last_run = Some(now);
        if self.still >= 2 {
            self.still = 0;
            self.side += 1;
            let dx = if self.side % 2 == 0 { SIDESTEP } else { -SIDESTEP };
            let x = u16::try_from(i32::from(p.x) + dx).unwrap_or(p.x);
            return Leg::Send(Command::Run(Position { x, y: p.y }));
        }
        Leg::Send(Command::RunToUnit { unit_type: 2, unit_id: target.0 })
    }
}

#[derive(Default)]
struct Verdicts(Vec<(String, bool, String)>);

impl Verdicts {
    fn set(&mut self, name: &str, ok: bool, note: impl Into<String>) {
        let note = note.into();
        println!("panels live: {name} {} {note}", if ok { "PASS" } else { "FAIL" });
        self.0.push((name.to_owned(), ok, note));
    }
}

/// The headless run (module note). Returns after the leave.
pub fn run(mut session: Session, mut world: ClientWorld) -> Result<(), Box<dyn std::error::Error>> {
    session.set_read_timeout(Duration::from_millis(50))?;
    let started = Instant::now();
    let now = || u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let files = d2r_assets::gamefiles::active().ok_or("D2R_PANELS_SCRIPT: no installed game files")?;
    let rules = ItemRules::load(files);
    let levels = WaypointLevels::parse(&files.read("data/global/excel/levels.txt")?)?;
    let mut sounds = ItemSounds::open();
    println!("panels live: sound player {}", sounds.status());
    let mut belt = BeltGuard::new();
    let mut stash = StashGuard::new();
    let mut waypoints = WaypointGuard::new();
    let mut quest_views = crate::quest_view::QuestViews::default();
    let mut quest = super::super::quest::QuestPresenter::default();
    let mut dialogue = super::QuestDialogue::default();
    let mut verdicts = Verdicts::default();
    let mut bank: Option<(u32, Position)> = None;
    let mut waypoint: Option<(u32, Position)> = None;
    let mut step = Step::Loading;
    let mut step_at = 0u64;
    let mut route = Route::default();
    let mut sent_at: Option<u64> = None;
    let mut quest_key: Option<&'static str> = None;
    let mut stash_open = false;
    let mut menu_object: Option<u32> = None;
    let mut player = None;
    loop {
        let t = now();
        match session.next_world_event() {
            Ok(Some(event)) => {
                world.apply(&event);
                if let Some(p) = crate::play::movement::local_position(&event, world.player_id) {
                    world.position = Some(p);
                }
                if world.player_id != player {
                    player = world.player_id;
                    if let Some(id) = player {
                        belt.set_player(id);
                    }
                }
                match &event {
                    WorldEvent::LoadComplete => {
                        println!("panels live: world loaded at {t} ms, position {:?}", world.position);
                        if step == Step::Loading {
                            step = Step::Quest;
                            step_at = t;
                        }
                    }
                    WorldEvent::Object(a) if a.class == BANK_CLASS => bank = Some((a.guid, a.position)),
                    WorldEvent::Object(a) if a.class == WAYPOINT_CLASS => waypoint = Some((a.guid, a.position)),
                    WorldEvent::Item(packet) => {
                        if let Some(done) = belt.on_item_packet(&BeltItemEvent::from_packet(packet)) {
                            belt_done(&mut verdicts, &mut step, &mut step_at, t, done.outcome == Outcome::Confirmed, &format!("{done:?}"));
                        }
                    }
                    WorldEvent::Monster(MonsterPacket::Removed { unit }) if unit.unit_type == 4 => {
                        if let Some(done) = belt.on_unit_removed(ItemGuid(unit.id.0)) {
                            belt_done(&mut verdicts, &mut step, &mut step_at, t, done.outcome == Outcome::Confirmed, &format!("{done:?}"));
                        }
                    }
                    WorldEvent::ItemUse(reply) => {
                        if let Some(done) = belt.on_use_reply(reply) {
                            belt_done(&mut verdicts, &mut step, &mut step_at, t, done.outcome == Outcome::Confirmed, &format!("{done:?}"));
                        }
                    }
                    WorldEvent::GameMessage(kind) => {
                        if let Some(done) = belt.on_event_message(*kind) {
                            belt_done(&mut verdicts, &mut step, &mut step_at, t, done.outcome == Outcome::Confirmed, &format!("{done:?}"));
                        }
                    }
                    WorldEvent::Attribute { id, raw } => {
                        if let Some(done) = stash.on_attribute(*id, *raw) {
                            println!("panels live: stash {done:?}, gold bank now {:?}", world.hud.attributes.get(&crate::stash_view::STAT_GOLDBANK));
                            if step == Step::Deposit {
                                verdicts.set("gold_deposit", done.outcome == StashOutcome::Confirmed, format!("{done:?}"));
                                if let Ok(command) = stash.close(&world.stash_facts(stash_open, false)) {
                                    session.send_stash(&command)?;
                                    println!("panels live: stash close {command:?}");
                                }
                                stash_open = false;
                                step = Step::WaypointRoute;
                                step_at = t;
                                route = Route::default();
                            }
                        }
                    }
                    WorldEvent::Ui(ServerUiPacket::TradeUi(action)) => {
                        println!("panels live: 0x77 {action}");
                        if let Some(done) = stash.on_trade_ui(*action) {
                            println!("panels live: stash {done:?}");
                        }
                        if *action == UPDATEUI_OPENSTASH && step == Step::BankOpen {
                            stash_open = true;
                            let facts = world.stash_facts(true, false);
                            println!("panels live: stash open, {facts:?}");
                            match stash.deposit(DEPOSIT, &facts, t) {
                                Ok(command) => {
                                    session.send_stash(&command)?;
                                    println!("panels live: sent {command:?}");
                                    step = Step::Deposit;
                                    step_at = t;
                                }
                                Err(why) => {
                                    verdicts.set("gold_deposit", false, format!("not sent: {why:?}"));
                                    step = Step::WaypointRoute;
                                    step_at = t;
                                }
                            }
                        }
                    }
                    WorldEvent::WaypointMenu(menu) => {
                        println!("panels live: 0x63 menu on object {}", menu.object);
                        match world.waypoints.on_menu(menu) {
                            Ok(_) => {
                                if let Some(done) = waypoints.on_menu() {
                                    println!("panels live: waypoint {done:?}");
                                }
                                if step == Step::WaypointMenu {
                                    menu_object = Some(menu.object);
                                }
                            }
                            Err(why) => println!("panels live: menu refused {why:?}"),
                        }
                    }
                    _ => {}
                }
                let level = world.current_level();
                world.waypoints.observe_level(level);
                if let Some(done) = waypoints.on_level(level) {
                    println!("panels live: waypoint {done:?}");
                    if step == Step::Travel {
                        verdicts.set("waypoint_travel", done.outcome == TravelOutcome::Arrived && level == Some(COLD_PLAINS), format!("{done:?}, level {level:?}"));
                        step = Step::Done;
                        step_at = t;
                    }
                }
            }
            Ok(None) => {
                println!("panels live: the server closed the game connection");
                break;
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {}
            Err(e) => return Err(e.into()),
        }
        let t = now();
        sounds.quest_voice();
        if let Some(done) = belt.tick(t) {
            belt_done(&mut verdicts, &mut step, &mut step_at, t, done.outcome == Outcome::Confirmed, &format!("{done:?}"));
        }
        if let Some(done) = stash.tick(t) {
            println!("panels live: stash {done:?}");
        }
        if let Some(done) = waypoints.tick(t) {
            println!("panels live: waypoint {done:?}");
        }
        // the deadline of the current step
        if step != Step::Loading && step != Step::Done && t > step_at + STEP_MS {
            let name = match step {
                Step::Quest => "quest_dialogue",
                Step::Belt => "belt_potion",
                Step::BankRoute | Step::BankOpen | Step::Deposit => "gold_deposit",
                _ => "waypoint_travel",
            };
            verdicts.set(name, false, format!("no answer within {STEP_MS} ms in step {step:?}"));
            step = match step {
                Step::Quest => Step::Belt,
                Step::Belt => Step::BankRoute,
                Step::BankRoute | Step::BankOpen | Step::Deposit => Step::WaypointRoute,
                _ => Step::Done,
            };
            step_at = t;
            sent_at = None;
            route = Route::default();
        }
        match step {
            Step::Quest => {
                if sent_at.is_none() && quest_views.request_quest_data(&world, t) {
                    session.send(Command::RequestQuestData)?;
                    println!("panels live: sent 0x40");
                    sent_at = Some(t);
                }
                let published = quest_views.publish(&world);
                quest.update(published.as_ref(), true, 0);
                if quest_key.is_none() {
                    let progress = quest.progress();
                    let offer = (0..=40u8).filter_map(LogQuest::from_log_index).find_map(|q| dialogue.offered(progress.as_ref(), Some(q)).map(|k| (q, k)));
                    if let Some((q, key)) = offer {
                        println!("panels live: quest {} (record {}) offers {key}", q.log_index, q.record);
                        dialogue.play(q, key);
                        quest_key = Some(key);
                        step_at = t;
                    }
                } else if let Some(key) = quest_key {
                    if quest_voice::playing(&sounds, key) {
                        verdicts.set("quest_dialogue", true, format!("{key} voice plays {} ms after the click", t - step_at));
                        dialogue.stop();
                        sounds.quest_voice();
                        step = Step::Belt;
                        step_at = t;
                        sent_at = None;
                    }
                }
            }
            Step::Belt if sent_at.is_none() => {
                let items = &world.items;
                let belt_item = items.items().find(|i| i.place == Place::Equipped(BELT_BODY_LOC) && items.is_local(i));
                let facts = |g: ItemGuid| rules.belt_facts_of(items, g.0);
                let ctx = BeltContext { cursor: Cursor::Empty, boxes: rules.belt_boxes(belt_item), other_request_pending: false, facts: &facts };
                let shown = BeltSlot::bottom(0).and_then(|s| belt.item_at(s));
                println!("panels live: belt slot 0 holds {shown:?}, boxes {:?}", ctx.boxes);
                match belt.request(BeltInput::Hotkey { column: 0, shift: false, shown }, &ctx, t) {
                    Ok(command) => {
                        session.send_belt(&command)?;
                        println!("panels live: sent {command:?}");
                        sent_at = Some(t);
                    }
                    Err(why) => {
                        verdicts.set("belt_potion", false, format!("not sent: {why:?}"));
                        step = Step::BankRoute;
                        step_at = t;
                    }
                }
            }
            Step::BankRoute => match bank {
                None => {}
                Some(target) => match route.step(t, world.position, target) {
                    Leg::Wait => {}
                    Leg::Send(command) => session.send(command)?,
                    Leg::Near => {
                        let facts = world.stash_facts(false, false);
                        match stash.open(StashObject { guid: target.0, class: u32::from(BANK_CLASS) }, &facts, t) {
                            Ok(command) => {
                                session.send_stash(&command)?;
                                println!("panels live: sent {command:?} at {:?}", world.position);
                                step = Step::BankOpen;
                                step_at = t;
                            }
                            Err(why) => {
                                verdicts.set("gold_deposit", false, format!("open not sent: {why:?}"));
                                step = Step::WaypointRoute;
                                step_at = t;
                                route = Route::default();
                            }
                        }
                    }
                },
            },
            Step::WaypointRoute => match waypoint {
                None => {}
                Some(target) => match route.step(t, world.position, target) {
                    Leg::Wait => {}
                    Leg::Send(command) => session.send(command)?,
                    Leg::Near => match waypoints.interact(&world.waypoints, target.0) {
                        Ok(command) => {
                            session.send_waypoint(&command)?;
                            println!("panels live: sent {command:?} at {:?}", world.position);
                            step = Step::WaypointMenu;
                            step_at = t;
                        }
                        Err(why) => {
                            verdicts.set("waypoint_travel", false, format!("interact not sent: {why:?}"));
                            step = Step::Done;
                        }
                    },
                },
            },
            Step::WaypointMenu => {
                if let Some(object) = menu_object.take() {
                    let here = world.current_level();
                    match waypoints.travel(&mut world.waypoints, &levels, object, COLD_PLAINS, here, t) {
                        Ok(command) => {
                            session.send_waypoint(&command)?;
                            println!("panels live: sent {command:?} from level {here:?}");
                            step = Step::Travel;
                            step_at = t;
                        }
                        Err(why) => {
                            verdicts.set("waypoint_travel", false, format!("travel not sent: {why:?}"));
                            step = Step::Done;
                        }
                    }
                }
            }
            Step::Done => {
                session.send(Command::Leave)?;
                break;
            }
            _ => {}
        }
        if t > RUN_CAP_MS {
            println!("panels live: run cap {RUN_CAP_MS} ms reached in step {step:?}");
            session.send(Command::Leave)?;
            break;
        }
    }
    crate::realm_proof::finish_quic_leave(&mut session);
    let passed = verdicts.0.iter().filter(|v| v.1).count();
    let names: Vec<String> = verdicts.0.iter().map(|(n, ok, _)| format!("{n}={}", if *ok { "PASS" } else { "FAIL" })).collect();
    println!("panels live: summary {passed}/{} {}", verdicts.0.len(), names.join(" "));
    Ok(())
}

fn belt_done(verdicts: &mut Verdicts, step: &mut Step, step_at: &mut u64, t: u64, ok: bool, note: &str) {
    if *step == Step::Belt {
        verdicts.set("belt_potion", ok, note);
        *step = Step::BankRoute;
        *step_at = t;
    } else {
        println!("panels live: belt {note}");
    }
}
