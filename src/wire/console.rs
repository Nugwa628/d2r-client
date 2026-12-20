//! The headless live check of the wire paths (`d2r-client attach` with `D2R_WIRE_CONSOLE=1`;
//! main.rs HOOK). It is a test driver, not a player feature. Nothing runs without the variable.
//!
//! Output, one line each (stdout):
//! - `S <ms> <hex> <event>`: every server frame with its decoded event (the line format of the protocol-only live
//!   driver, so the lane's live scripts parse both).
//! - `LOADED`: the world finished loading (0x04).
//! - `W log <seq> <colour> <text>`: a new message log line.
//! - `W trade <view>`: the trade view after a change.
//! - `W tradeitems ours [...] theirs [...]`: the trade page's item grids after a change (`super::trade_items`), each
//!   item as (id, column, row, width x height, label).
//! - `W c2s <hex>`: a message this console sent (commands and the trade receiver's replies).
//! - `W refused <command> <why>`, `W chat <result>`: commands the guards refused, and chat lines that send nothing.
//! - `CLOSED <why>`: the game ended or the connection closed.
//!
//! Input (stdin):
//! - `send <hex>`: one client frame. It must decode as an exact 1.14d client message and must not be one of
//!   [`super::commands::NEVER_SEND`]; this is for walking, interacting and pings. Decoding a client frame is the
//!   server direction of d2-gs, which release builds do not link (client feature only): only a build with the
//!   feature `wire-raw-send` (and the tests) accept raw frames; other builds refuse them
//!   (`W refused send <hex> ...`). The other inputs go through the client's own encoders.
//! - `say <line>`: the typed chat line through [`super::chat_input::parse_line`] (roster: the game's party roster),
//!   then [`super::Wire::command`].
//! - `trade accept|unaccept|close|agree|decline|cancel`: a trade button through the guard.
//! - `trade gold <n>`: the trade gold dialog's confirm (`TradeButton::Gold`, 0x4F 8) through the guard.
//! - `npc identify|resurrect`: the NPC menu rows of [`super::npc_rows`] through the guard.
//! - `npc hire`: the Hire row (opens the list); `npc hire <n>`: activate the n-th offer (0-based) of the hire list
//!   (`super::hire_list`); `npc hire yes|no` answers the replace confirmation; `npc hire close` closes the list.
//!   `hire` prints the list with its values (`W hire ...`).
//! - `relation squelch|hostile <name> on|off`: the Party screen's toggle toward the roster player of that name
//!   (`WireCommand::Relation`, the protocol's relation gate; client 0x5D 3 / 4). `flags` prints the published
//!   flags of every roster member toward and from the local player (`W flags <name> <to> <from>`).
//! - `slot click|accept|cancel`: the Horadric Orifice item slot window's drop box, "ok" and "close" (`super::item_slot`;
//!   accept and cancel send 0x44). `W slot <view>` prints the slot after each change.
//! - `log`, `trade`: print the message log, the trade view.
//! - `quit`: C2S 0x69 and exit.

use std::io::{self, BufRead};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use d2_gs::d2gs::{Command, Session, WorldEvent};
use d2_gs::d2gs_messages::ClientMessage;

use super::chat_input::{self, ChatLine};
use super::commands::{WireCommand, NEVER_SEND};
use super::player_trade::TradeButton;
use super::Wire;
use crate::world::ClientWorld;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (s.len() % 2 == 0).then_some(())?;
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok()).collect()
}

/// What one input line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Input {
    Raw(Vec<u8>),
    Say(String),
    Command(WireCommand),
    Log,
    Trade,
    Hire(usize),
    HireAnswer(bool),
    HireList,
    /// `trade offer <id> <column> <row>` (the bag item into our grid), `trade pick <id>`, `trade place <id> <column>
    /// <row>` (the cursor item into our grid): the trade grid planner on the item sequencer (`trade_actions`).
    /// The offer's `from` is the item's published place when the line runs.
    TradeItem { verb: TradeVerb, item_id: u32, cell: Option<(u8, u8)> },
    /// `relation squelch|hostile <name> on|off`.
    Relation { kind: d2_gs::party_roster::RelationKind, name: String, on: bool },
    Flags,
    /// `items`: the belt and the ground items as the client holds them (`W belt` / `W ground` lines).
    Items,
    /// `doors`: the live doors and operated objects (`W door` lines).
    Doors,
    /// `door hover <id>`: the window's hover path (`DoorBinding::hover`, 500 ms per door, then 0x3D).
    DoorHover(u32),
    /// `door press <id>`: the window's press path (`DoorBinding::press`, then 0x13 unit type 2).
    DoorPress(u32),
    Quit,
    Unknown(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TradeVerb {
    Offer,
    Pick,
    Place,
}

fn trade_item(verb: TradeVerb, args: &str) -> Option<Input> {
    let n: Vec<&str> = args.split_whitespace().collect();
    let item_id = n.first()?.parse().ok()?;
    let cell = match (verb, n.len()) {
        (TradeVerb::Pick, 1) => None,
        (TradeVerb::Offer | TradeVerb::Place, 3) => Some((n[1].parse().ok()?, n[2].parse().ok()?)),
        _ => return None,
    };
    Some(Input::TradeItem { verb, item_id, cell })
}

fn parse_input(line: &str) -> Input {
    let line = line.trim_end_matches(['\r', '\n']);
    let (verb, rest) = line.split_once(' ').unwrap_or((line, ""));
    let trade = |b| Input::Command(WireCommand::Trade(b));
    match (verb, rest.trim()) {
        ("send", h) => unhex(h).map_or_else(|| Input::Unknown(line.into()), Input::Raw),
        ("say", _) => Input::Say(rest.to_string()),
        ("trade", "") => Input::Trade,
        ("trade", "accept") => trade(TradeButton::Accept),
        ("trade", "unaccept") => trade(TradeButton::Unaccept),
        ("trade", "close") => trade(TradeButton::Close),
        ("trade", "agree") => trade(TradeButton::Agree),
        ("trade", "decline") => trade(TradeButton::Decline),
        ("trade", "cancel") => trade(TradeButton::CancelRequest),
        ("trade", g) if g.starts_with("offer ") => trade_item(TradeVerb::Offer, &g[6..]).unwrap_or_else(|| Input::Unknown(line.into())),
        ("trade", g) if g.starts_with("pick ") => trade_item(TradeVerb::Pick, &g[5..]).unwrap_or_else(|| Input::Unknown(line.into())),
        ("trade", g) if g.starts_with("place ") => trade_item(TradeVerb::Place, &g[6..]).unwrap_or_else(|| Input::Unknown(line.into())),
        ("trade", g) if g.starts_with("gold ") => g[5..].trim().parse().map_or_else(|_| Input::Unknown(line.into()), |n| trade(TradeButton::Gold(n))),
        ("npc", "identify") => Input::Command(WireCommand::CainIdentify),
        ("npc", "resurrect") => Input::Command(WireCommand::ResurrectMerc),
        ("npc", "hire") => Input::Command(WireCommand::OpenHireList),
        ("npc", "hire close") => Input::Command(WireCommand::CloseHireList),
        ("npc", "hire yes") => Input::HireAnswer(true),
        ("npc", "hire no") => Input::HireAnswer(false),
        ("npc", h) if h.starts_with("hire ") => h[5..].trim().parse().map_or_else(|_| Input::Unknown(line.into()), Input::Hire),
        ("hire", "") => Input::HireList,
        ("relation", r) => relation_input(r).unwrap_or_else(|| Input::Unknown(line.into())),
        ("flags", "") => Input::Flags,
        ("items", "") => Input::Items,
        ("slot", "click") => Input::Command(WireCommand::SlotClick),
        ("slot", "accept") => Input::Command(WireCommand::SlotAccept),
        ("slot", "cancel") => Input::Command(WireCommand::SlotCancel),
        ("doors", "") => Input::Doors,
        ("door", d) if d.starts_with("hover ") => d[6..].trim().parse().map_or_else(|_| Input::Unknown(line.into()), Input::DoorHover),
        ("door", d) if d.starts_with("press ") => d[6..].trim().parse().map_or_else(|_| Input::Unknown(line.into()), Input::DoorPress),
        ("log", "") => Input::Log,
        ("quit", "") => Input::Quit,
        _ => Input::Unknown(line.into()),
    }
}

fn relation_input(args: &str) -> Option<Input> {
    use d2_gs::party_roster::RelationKind;
    let n: Vec<&str> = args.split_whitespace().collect();
    let [kind, name, on] = n.as_slice() else { return None };
    let kind = match *kind {
        "squelch" => RelationKind::Squelch,
        "hostile" => RelationKind::Hostile,
        _ => return None,
    };
    let on = match *on {
        "on" => true,
        "off" => false,
        _ => return None,
    };
    Some(Input::Relation { kind, name: name.to_string(), on })
}

/// A raw frame the console may send (module note).
fn checked_raw(frame: &[u8]) -> Result<ClientMessage, String> {
    let opcode = *frame.first().ok_or("empty frame")?;
    if NEVER_SEND.contains(&opcode) {
        return Err(format!("0x{opcode:02X} is never sent"));
    }
    exact_client_message(frame)
}

/// The frame as an exact 1.14d client message: d2-gs's C->S decoder (the `server` feature).
#[cfg(any(test, feature = "wire-raw-send"))]
fn exact_client_message(frame: &[u8]) -> Result<ClientMessage, String> {
    let message = ClientMessage::decode(frame).map_err(|e| e.to_string())?;
    if message.encode() != frame {
        return Err("not an exact 1.14d client message".into());
    }
    Ok(message)
}

/// Release builds link only the client direction of d2-gs (no C->S decoder): raw frames are refused.
#[cfg(not(any(test, feature = "wire-raw-send")))]
fn exact_client_message(_frame: &[u8]) -> Result<ClientMessage, String> {
    Err("raw frames need a build with the feature wire-raw-send (no client-message decoder in this build)".into())
}

struct Console {
    wire: Wire,
    started: Instant,
    printed: u64,
    trade: Option<super::player_trade::TradeView>,
    grids: super::trade_items::TradeItemViews,
    grids_shown: Option<std::sync::Arc<super::trade_items::TradeItems>>,
    /// The item slot as last printed (`W slot`).
    slot: (super::item_slot::SlotState, Option<u32>, Option<u32>, Option<(u64, super::item_slot::SlotCue)>),
    /// The item sequencer for the trade grid lines (`Input::TradeItem`), as play.rs runs it.
    items: crate::inventory_actions::InventoryActions,
    /// The monsters' drawn paths as the window's world feed keeps them (`monster_motion`): headless, so the
    /// `W monster drift` lines print without a window.
    actors: crate::monster_view::ActorSync,
    /// The window's door binding (`door_pick`), fed by every event: the `doors` / `door` lines use its rules.
    doors: crate::door_pick::DoorBinding,
}

fn grid_line(items: &[crate::presentation::ItemView]) -> String {
    let cells: Vec<String> = items
        .iter()
        .map(|i| match i.location {
            d2r_ui::inventory::Location::Bag { column, row } => format!("({} {column} {row} {}x{} {})", i.id, i.size[0], i.size[1], i.label),
            other => format!("({} {other:?} {})", i.id, i.label),
        })
        .collect();
    format!("[{}]", cells.join(" "))
}

impl Console {
    fn now(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }

    fn send(&self, session: &mut Session, message: &ClientMessage) -> io::Result<()> {
        session.send_message(message)?;
        println!("W c2s {}", hex(&message.encode()));
        Ok(())
    }

    fn command(&mut self, session: &mut Session, world: &ClientWorld, command: &WireCommand) -> io::Result<()> {
        // NET.client-wiring.c2s.44: a failed write of the item slot's accept or cancel restores the slot.
        let slot = matches!(command, WireCommand::SlotAccept | WireCommand::SlotCancel).then(|| self.wire.item_slot.clone());
        match self.wire.command(command, world) {
            Ok(message) => {
                let sent = self.send(session, &message);
                if let (Err(_), Some(before)) = (&sent, slot) {
                    self.wire.item_slot_unsent(before);
                }
                sent
            }
            Err(why) => {
                println!("W refused {command:?} {why:?}");
                Ok(())
            }
        }
    }

    /// play.rs `handle`: reports and the next item command (printed as sent).
    fn item_step(&mut self, session: &mut Session, mut step: crate::inventory_actions::Step) -> io::Result<()> {
        loop {
            if let Some(report) = step.report {
                println!("W item {:?} {:?}", report.request, report.ended);
            }
            let Some(command) = step.send else { return Ok(()) };
            match session.send_item(&command) {
                Ok(()) => {
                    println!("W c2s {}", hex(&command.encode()));
                    return Ok(());
                }
                Err(e) => {
                    println!("W item could not send {command:?}: {e}");
                    step = self.items.send_failed();
                }
            }
        }
    }

    /// The item sequencer follows the session: the player, the trade page, the item packets and the timeouts.
    fn follow_items(&mut self, session: &mut Session, world: &ClientWorld, event: Option<&WorldEvent>) -> io::Result<()> {
        if let Some(id) = world.player_id {
            self.items.set_player(id);
        }
        self.items.set_open_page(crate::trade_actions::open_page(self.wire.trade_page_open()));
        let now = self.now();
        if let Some(event) = event {
            let step = self.items.on_world_event(event, &world.items, now);
            self.item_step(session, step)?;
        }
        let step = self.items.tick(&world.items, now);
        self.item_step(session, step)
    }

    fn trade_item(&mut self, session: &mut Session, world: &ClientWorld, verb: TradeVerb, item_id: u32, cell: Option<(u8, u8)>) -> io::Result<()> {
        use crate::trade_actions::TradeItemMove as M;
        let request = match (verb, cell) {
            (TradeVerb::Pick, _) => M::PickUp { item_id },
            (TradeVerb::Place, Some((column, row))) => M::PlaceCursor { item_id, column, row },
            (TradeVerb::Offer, Some((column, row))) => match world.items.get(item_id).and_then(|i| world.items.panel_location(i)) {
                Some(from) => M::Offer { item_id, from, column, row },
                None => {
                    println!("W refused trade offer {item_id}: not in the bag or on the body");
                    return Ok(());
                }
            },
            _ => return Ok(()),
        };
        let open = self.wire.trade_page_open();
        self.items.set_open_page(crate::trade_actions::open_page(open));
        let now = self.now();
        match crate::trade_actions::start(&mut self.items, request, open, &world.items, now) {
            Ok(step) => self.item_step(session, step),
            Err(why) => {
                println!("W refused {request:?} {why:?}");
                Ok(())
            }
        }
    }

    fn print_hire(&self) {
        for (i, o) in self.wire.npcs.hire_list().iter().enumerate() {
            println!("W hire {i} {:#06x} {:?} {:?}", o.name_id, o.name, o.stats);
        }
        println!("W hire {:?}", self.wire.hire);
    }

    /// New log lines and trade changes since the last call.
    fn report(&mut self, world: &mut ClientWorld) {
        let now = self.now();
        let _ = self.actors.sync(&world.monsters, now);
        let printed = self.printed;
        for line in self.wire.log.lines().iter().filter(|l| l.seq > printed) {
            println!("W log {} {} {}", line.seq, line.color, line.text);
            self.printed = self.printed.max(line.seq);
        }
        let trade = self.wire.trade.view();
        if trade != self.trade {
            println!("W trade {trade:?}");
            self.trade = trade;
        }
        let v = &self.wire.item_slot.view;
        let slot = (v.state, v.object, v.item, v.cues.last().copied());
        if slot != self.slot {
            println!("W slot {:?} object {:?} item {:?} cue {:?}", slot.0, slot.1, slot.2, slot.3);
            self.slot = slot;
        }
        let open = self.trade.as_ref().is_some_and(|t| (3..=7).contains(&t.window_state));
        let grids = self.grids.publish(open, &mut world.items);
        if grids.as_deref() != self.grids_shown.as_deref() {
            match grids.as_deref() {
                Some(g) => println!("W tradeitems ours {} theirs {}", grid_line(&g.ours), grid_line(&g.theirs)),
                None => println!("W tradeitems none"),
            }
        }
        self.grids_shown = grids;
    }

    fn input(&mut self, session: &mut Session, world: &ClientWorld, line: &str) -> io::Result<bool> {
        match parse_input(line) {
            Input::Raw(frame) => match checked_raw(&frame) {
                Ok(message) => self.send(session, &message)?,
                Err(why) => println!("W refused send {} {why}", hex(&frame)),
            },
            Input::Say(typed) => {
                let roster: Vec<String> = world.party.members().into_iter().map(|m| m.name).collect();
                match chat_input::parse_line(&typed, |n| roster.iter().any(|r| r.eq_ignore_ascii_case(n))) {
                    Ok(ChatLine::Send(command)) => self.command(session, world, &command)?,
                    other => println!("W chat {other:?}"),
                }
            }
            Input::Command(command) => self.command(session, world, &command)?,
            Input::Log => {
                for line in self.wire.log.lines() {
                    println!("W log {} {} {}", line.seq, line.color, line.text);
                }
            }
            Input::Trade => println!("W trade {:?}", self.wire.trade.view()),
            Input::HireList => self.print_hire(),
            Input::Hire(n) => match self.wire.npcs.hire_list().get(n).map(|o| o.name_id) {
                Some(name_id) => self.command(session, world, &WireCommand::Hire { name_id })?,
                None => println!("W refused hire {n} no such offer"),
            },
            Input::HireAnswer(true) => match self.wire.hire.confirming {
                Some(name_id) => self.command(session, world, &WireCommand::HireConfirmed { name_id })?,
                None => println!("W refused hire yes no confirmation"),
            },
            Input::HireAnswer(false) => self.command(session, world, &WireCommand::HireCancel)?,
            Input::TradeItem { verb, item_id, cell } => self.trade_item(session, world, verb, item_id, cell)?,
            Input::Relation { kind, name, on } => {
                match world.party.members().into_iter().find(|m| m.name.eq_ignore_ascii_case(&name)) {
                    Some(m) => self.command(session, world, &WireCommand::Relation { kind, player: m.player, on })?,
                    None => println!("W refused relation {name} not in the roster"),
                }
            }
            Input::Flags => {
                let local = world.party.local();
                for m in world.party.members() {
                    let to = local.and_then(|l| world.party.flags(l, m.player));
                    let from = local.and_then(|l| world.party.flags(m.player, l));
                    println!("W flags {} {to:?} {from:?} level {} town {:?}", m.name, m.level, world.in_town());
                }
            }
            Input::Items => {
                for (slot, item) in world.items.belt() {
                    println!("W belt {slot} {} {:?}", item.id, item.code.as_ref().map(|c| c.as_str().to_owned()));
                }
                for g in crate::ground_pick::ground_items(&world.items) {
                    println!("W ground {} {:?} {:?} at {:?} {:?}", g.key.id, g.code, g.amount, g.subtile, g.action);
                }
                let d = self.actors.drift;
                println!("W monster drift total samples {} over1 {} max {:.2}", d.samples, d.over, d.max);
            }
            Input::Doors => {
                for (key, record, mode, at, door) in self.doors.live() {
                    println!("W door {} record {record} mode {mode} at {:.0},{:.0} hover {door}", key.guid, at[0], at[1]);
                }
            }
            Input::DoorHover(guid) => {
                let now = self.now();
                match self.doors.key_of(guid).and_then(|key| self.doors.hover(key, now)) {
                    Some(door) => self.command(session, world, &WireCommand::DoorHover { door })?,
                    None => println!("W door hover {guid} not sent (no live door, not IsDoor, its mode, or within 500 ms)"),
                }
            }
            Input::DoorPress(guid) => match self.doors.key_of(guid).and_then(|key| self.doors.press(key)) {
                Some(door) => self.send(session, &ClientMessage::Interact(d2_gs::d2gs_messages::c2s::Interact { unit_type: 2, unit_id: door }))?,
                None => println!("W door press {guid} not sent (not offered)"),
            },
            Input::Quit => return Ok(false),
            Input::Unknown(line) => println!("W unknown input {line:?}"),
        }
        Ok(true)
    }
}

pub fn run(mut session: Session, mut world: ClientWorld) -> Result<(), Box<dyn std::error::Error>> {
    session.set_read_timeout(Duration::from_millis(30))?;
    let (lines, input) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if lines.send(line).is_err() {
                break;
            }
        }
    });
    let mut console = Console {
        wire: Wire::new(),
        started: Instant::now(),
        printed: 0,
        trade: None,
        grids: Default::default(),
        grids_shown: None,
        slot: Default::default(),
        items: crate::inventory_actions::InventoryActions::new(),
        actors: crate::monster_view::ActorSync::new(),
        doors: crate::door_pick::DoorBinding::from_active(),
    };
    console.wire.set_game(session.flags.difficulty, session.flags.expansion);
    console.wire.set_arena_flags(session.flags.flags);
    let mut skillui = crate::skill_ui_live::Live::new(); // Skill point / weapon swap verbs
    let mut frame = Vec::new();
    loop {
        loop {
            match input.try_recv() {
                Ok(line) => {
                    if skillui.input(&mut session, &mut world, &line, console.now())? {
                        continue;
                    }
                    if !console.input(&mut session, &world, &line)? {
                        session.send(Command::Leave)?;
                        crate::realm_proof::finish_quic_leave(&mut session);
                        println!("CLOSED quit");
                        return Ok(());
                    }
                }
                Err(mpsc::TryRecvError::Empty) => break,
                // stdin closed: leave as `quit` does.
                Err(mpsc::TryRecvError::Disconnected) => {
                    session.send(Command::Leave)?;
                    crate::realm_proof::finish_quic_leave(&mut session);
                    println!("CLOSED stdin");
                    return Ok(());
                }
            }
        }
        match session.next_world_frame(&mut frame) {
            Ok(Some(event)) => {
                let now = console.now();
                world.apply(&event);
                console.doors.on_event(&event);
                console.doors.take_commands();
                for (guid, mode, drawn) in console.doors.take_states() {
                    println!("W object {guid} state mode {mode} drawn {drawn}");
                }
                println!("S {now} {} {event:?}", hex(&frame));
                skillui.event(&world, &event, now);
                if matches!(event, WorldEvent::LoadComplete) {
                    println!("LOADED");
                }
                let end = console.wire.session_step(&mut world, &event, &frame, now);
                for message in console.wire.take_outgoing() {
                    console.send(&mut session, &message)?;
                }
                for cue in console.wire.take_state_overlays() {
                    println!("W state overlay {cue:?}");
                }
                for cue in console.wire.take_unit_overlays() {
                    println!("W unit overlay {cue:?}");
                }
                console.follow_items(&mut session, &world, Some(&event))?;
                console.report(&mut world);
                if let Some(end) = end {
                    println!("CLOSED {end:?}");
                    return Ok(());
                }
            }
            Ok(None) => {
                println!("CLOSED by the server");
                return Ok(());
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => console.follow_items(&mut session, &world, None)?,
            Err(e) => {
                println!("CLOSED ERR read {e}");
                return Err(e.into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_console_inputs() {
        assert_eq!(parse_input("send 6d0100000000000000000000"), Input::Raw(vec![0x6d, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]));
        assert_eq!(parse_input("say !hi there"), Input::Say("!hi there".into()));
        assert_eq!(parse_input("trade accept"), Input::Command(WireCommand::Trade(TradeButton::Accept)));
        assert_eq!(parse_input("trade gold 1000"), Input::Command(WireCommand::Trade(TradeButton::Gold(1000))));
        assert!(matches!(parse_input("trade gold x"), Input::Unknown(_)));
        assert_eq!(parse_input("trade offer 51 3 1"), Input::TradeItem { verb: TradeVerb::Offer, item_id: 51, cell: Some((3, 1)) });
        assert_eq!(parse_input("trade pick 51"), Input::TradeItem { verb: TradeVerb::Pick, item_id: 51, cell: None });
        assert_eq!(parse_input("trade place 51 0 0"), Input::TradeItem { verb: TradeVerb::Place, item_id: 51, cell: Some((0, 0)) });
        assert!(matches!(parse_input("trade offer 51"), Input::Unknown(_)));
        assert_eq!(parse_input("relation squelch Paly on"), Input::Relation { kind: d2_gs::party_roster::RelationKind::Squelch, name: "Paly".into(), on: true });
        assert_eq!(parse_input("relation hostile Paly off"), Input::Relation { kind: d2_gs::party_roster::RelationKind::Hostile, name: "Paly".into(), on: false });
        assert!(matches!(parse_input("relation loot Paly on"), Input::Unknown(_)));
        assert_eq!(parse_input("flags"), Input::Flags);
        assert_eq!(parse_input("items"), Input::Items);
        assert_eq!(parse_input("doors"), Input::Doors);
        assert_eq!(parse_input("door hover 12"), Input::DoorHover(12));
        assert_eq!(parse_input("door press 12"), Input::DoorPress(12));
        assert_eq!(parse_input("npc identify"), Input::Command(WireCommand::CainIdentify));
        assert_eq!(parse_input("npc hire 3"), Input::Hire(3));
        assert_eq!(parse_input("npc hire yes"), Input::HireAnswer(true));
        assert_eq!(parse_input("hire"), Input::HireList);
        assert_eq!(parse_input("quit\r"), Input::Quit);
        assert!(matches!(parse_input("send 6"), Input::Unknown(_)));
        assert!(checked_raw(&[0x2D, 0, 0, 0, 0]).is_err());
        assert!(checked_raw(&[]).is_err());
        // 0x30 NPC cancel (unit type 1, id 8): an exact 1.14d client message.
        assert!(checked_raw(&[0x30, 1, 0, 0, 0, 8, 0, 0, 0]).is_ok());
    }
}
