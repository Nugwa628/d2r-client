//! Requests to the game server on the mod's channel.
//!
//! A message is a request number of 4 bytes, little endian, and a JSON object. The server answers with the same number.
//! Number 0 asks for the list of commands; the answer switches the tools on.

use std::collections::{BTreeMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use d2_mod::{ModNetSender, ModNetTarget};
use serde_json::{Value, json};

use super::{MOD_ID, tools};
use crate::mods::Origin;
use crate::mods::clanker::extensions::extensions;

/// How long a command waits for the server.
const REPLY_TIME: Duration = Duration::from_secs(10);
/// The server takes no mod message before the hero is in the game, so the list is asked for until it comes.
const ASK_AGAIN: Duration = Duration::from_secs(2);
/// The request number of the command list.
const LIST: u32 = 0;
const NUMBER: usize = 4;
/// What a request hears that comes after its game.
pub const ENDED: &str = "the game this was asked for has ended";

/// Classic connections have no mod channel, so their games never offer a command.
pub const NO_COMMANDS: &str = "DevTools commands work only in a game that this client hosts with a D2R character";

pub type Reply = Result<Value, String>;
type Out = Box<dyn Fn(&[u8]) -> Result<(), String> + Send + Sync>;

/// A command as the server describes it.
#[derive(Clone, Debug, PartialEq)]
pub struct Spec {
    pub op: String,
    pub description: String,
    /// The JSON schema of its arguments, an object.
    pub args: Value,
}

#[derive(Default)]
struct State {
    /// Counts the connections to games, also those without the mod, and the times between them.
    game: u64,
    specs: Arc<Vec<Spec>>,
    asked: Option<Instant>,
    /// Why the server gave no list. It is not asked again in this game.
    refused: Option<String>,
    next: u32,
    waiting: BTreeMap<u32, SyncSender<Reply>>,
    notices: VecDeque<(bool, String)>,
}

pub struct Link {
    enabled: AtomicBool,
    state: Mutex<State>,
    out: Out,
}

/// Sends on the channel the present game gave this mod.
fn send_to_game(payload: &[u8]) -> Result<(), String> {
    let sender = crate::play::mod_net::global_sender();
    let channel = sender.channel_for_mod(MOD_ID).ok_or("the game server does not run DevTools")?;
    sender.send_mod_message(ModNetTarget::Server, channel, payload)
}

pub fn link() -> &'static Link {
    static LINK: OnceLock<Link> = OnceLock::new();
    LINK.get_or_init(|| Link::new(Box::new(send_to_game)))
}

fn message(number: u32, body: &Value) -> Vec<u8> {
    let mut out = number.to_le_bytes().to_vec();
    out.extend(body.to_string().into_bytes());
    out
}

/// The commands in the server's answer. One it describes badly is left out.
fn specs(answer: &Value) -> Vec<Spec> {
    let read = |c: &Value| {
        let op = c["op"].as_str().filter(|op| !op.is_empty() && op.len() <= 40 && op.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'))?;
        let args = match &c["args"] {
            Value::Null => json!({ "type": "object", "properties": {} }),
            args if args["type"] == "object" => args.clone(),
            _ => return None,
        };
        Some(Spec { op: op.into(), description: c["description"].as_str().unwrap_or("").into(), args })
    };
    answer["commands"].as_array().into_iter().flatten().filter(|c| c["op"] != "commands").filter_map(read).collect()
}

impl Link {
    fn new(out: Out) -> Self {
        Self { enabled: AtomicBool::new(false), state: Mutex::default(), out }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
        if !on {
            self.clear(false);
        }
    }

    /// The commands of the game that runs now. Take it when the player or Clanker asks for something, not when the work
    /// is done: see [`Session`].
    pub fn session(&self) -> Session<'_> {
        Session { link: self, number: self.lock().game }
    }

    /// The game loop calls this while a game runs.
    pub fn tick(&self, now: Instant) {
        if !self.enabled() {
            return;
        }
        let mut s = self.lock();
        let waits = s.asked.is_some_and(|at| now.saturating_duration_since(at) < ASK_AGAIN);
        if !s.specs.is_empty() || s.refused.is_some() || waits {
            return;
        }
        s.asked = Some(now);
        // Without the mod in the server there is no channel, and nothing to report: the mod is simply not there.
        let _ = (self.out)(&message(LIST, &json!({ "op": "commands" })));
    }

    /// Takes a message of the server.
    pub fn receive(&'static self, payload: &[u8]) -> Result<(), String> {
        let (number, body) = payload.split_first_chunk::<NUMBER>().ok_or("a DevTools message is too short")?;
        let number = u32::from_le_bytes(*number);
        let body: Value = serde_json::from_slice(body).map_err(|e| format!("a DevTools message is no JSON: {e}"))?;
        let reply = if body["ok"] == true {
            let mut body = body;
            if let Some(o) = body.as_object_mut() {
                o.remove("ok");
            }
            Ok(body)
        } else {
            Err(body["error"].as_str().unwrap_or("the server refused the command").to_string())
        };
        if number == LIST {
            self.listed(reply);
            return Ok(());
        }
        // A late answer has nobody waiting for it any more.
        if let Some(waiting) = self.lock().waiting.remove(&number) {
            let _ = waiting.try_send(reply);
        }
        Ok(())
    }

    fn listed(&'static self, reply: Reply) {
        let mut s = self.lock();
        if !self.enabled() {
            return;
        }
        match reply {
            Ok(answer) => {
                let found = specs(&answer);
                let session = Session { link: self, number: s.game };
                // Under the lock, so that the end of the game cannot come before it and leave the tools behind.
                let here = Origin { game: crate::mods::private_game(), session: s.game };
                extensions().register(MOD_ID, tools::extension(&found, session, here));
                s.specs = Arc::new(found);
            }
            Err(e) => s.refused = Some(e),
        }
    }

    /// A connection to a game begins. Nothing that was asked for before it, in no game at all, is carried out in it.
    pub fn began(&self) {
        self.clear(true);
    }

    /// The game is over: its commands are gone, and nothing that was asked for in it is carried out any more.
    pub fn ended(&self) {
        self.clear(true);
    }

    fn clear(&self, over: bool) {
        let mut s = self.lock();
        // Numbers go on, so that an answer of the old game cannot meet a request of the next.
        let new = State { next: s.next, game: s.game + u64::from(over), ..State::default() };
        let old = std::mem::replace(&mut *s, new);
        extensions().remove(MOD_ID);
        drop(s);
        let why = if over { "the game ended" } else { "DevTools was switched off" };
        for waiting in old.waiting.into_values() {
            let _ = waiting.try_send(Err(why.into()));
        }
    }

    /// Why a command cannot run now.
    fn missing(&self, s: &State, op: &str) -> String {
        if !self.enabled() {
            return "this needs the DevTools mod: switch it on in the Mods window and start the game again".into();
        }
        match &s.refused {
            Some(e) => format!("DevTools: {e}"),
            None if s.specs.is_empty() => NO_COMMANDS.into(),
            None => format!("this game server has no command '{op}'"),
        }
    }
}

/// The commands of one game. What is asked for in one game never reaches the next, however long the asking took: every
/// call looks at the game and acts under the same lock that its end needs.
#[derive(Clone, Copy)]
pub struct Session<'l> {
    link: &'l Link,
    number: u64,
}

impl<'l> Session<'l> {
    pub fn number(&self) -> u64 {
        self.number
    }

    fn current(&self) -> Result<MutexGuard<'l, State>, String> {
        let s = self.link.lock();
        if s.game == self.number { Ok(s) } else { Err(ENDED.into()) }
    }

    /// What the server of this game offers. Nothing once it ended.
    pub fn specs(&self) -> Arc<Vec<Spec>> {
        self.current().map(|s| s.specs.clone()).unwrap_or_default()
    }

    pub fn has(&self, op: &str) -> bool {
        self.specs().iter().any(|s| s.op == op)
    }

    /// Why the command cannot run in this game now.
    pub fn need(&self, op: &str) -> Result<(), String> {
        let s = self.current()?;
        if s.specs.iter().any(|s| s.op == op) { Ok(()) } else { Err(self.link.missing(&s, op)) }
    }

    fn post(&self, op: &str, arguments: &Value) -> Result<(u32, Receiver<Reply>), String> {
        let mut body = arguments.as_object().cloned().unwrap_or_default();
        body.insert("op".into(), op.into());
        let mut s = self.current()?;
        if !s.specs.iter().any(|s| s.op == op) {
            return Err(self.link.missing(&s, op));
        }
        s.next = s.next.checked_add(1).unwrap_or(1);
        let number = s.next;
        (self.link.out)(&message(number, &body.into()))?;
        let (reply, receiver) = sync_channel(1);
        s.waiting.insert(number, reply);
        Ok((number, receiver))
    }

    /// Runs a command and waits for its result. Not for the window thread or the game loop.
    pub fn run(&self, op: &str, arguments: &Value) -> Reply {
        let (number, receiver) = self.post(op, arguments)?;
        receiver.recv_timeout(REPLY_TIME).unwrap_or_else(|_| {
            self.link.lock().waiting.remove(&number);
            Err("the game server did not answer".into())
        })
    }

    /// Leaves a line for the message log of this game.
    pub fn notice(&self, good: bool, text: impl Into<String>) {
        if let Ok(mut s) = self.current()
            && s.notices.len() < 100
        {
            s.notices.push_back((good, text.into()));
        }
    }

    pub fn take_notices(&self) -> Vec<(bool, String)> {
        self.current().map(|mut s| s.notices.drain(..).collect()).unwrap_or_default()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    /// A link whose messages wait in a list, for a test that plays the server.
    fn linked() -> (&'static Link, Arc<Mutex<Vec<Vec<u8>>>>) {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let out = sent.clone();
        let link = Link::new(Box::new(move |m| {
            out.lock().unwrap().push(m.to_vec());
            Ok(())
        }));
        link.enabled.store(true, Ordering::Relaxed);
        (Box::leak(Box::new(link)), sent)
    }

    fn list() -> Value {
        json!({ "ok": true, "commands": [
            { "op": "commands", "description": "This list." },
            { "op": "heal", "description": "Heals." },
            { "op": "gold", "description": "Gold.", "args": { "type": "object", "properties": { "amount": { "type": "integer" } } } },
            { "op": "Bad Name" }, { "op": "odd", "args": 5 },
        ] })
    }

    #[test]
    fn the_list_is_asked_for_until_the_server_gives_it() {
        let (link, sent) = linked();
        let start = Instant::now();
        link.tick(start);
        link.tick(start + Duration::from_secs(1));
        assert_eq!(sent.lock().unwrap().len(), 1);
        link.tick(start + Duration::from_secs(3));
        assert_eq!(sent.lock().unwrap().len(), 2, "the hero was not in the game at first");
        assert_eq!(sent.lock().unwrap()[0], message(0, &json!({ "op": "commands" })));
        let game = link.session();
        assert!(!game.has("heal") && game.run("heal", &json!({})).unwrap_err().contains("hosts"));

        link.receive(&message(0, &list())).unwrap();
        assert_eq!(game.specs().iter().map(|s| s.op.as_str()).collect::<Vec<_>>(), ["heal", "gold"], "what is described badly is left out");
        link.tick(start + Duration::from_secs(60));
        assert_eq!(sent.lock().unwrap().len(), 2);
        link.ended();
        assert!(!link.session().has("heal"), "the next game has its own list");
    }

    #[test]
    fn a_refusal_is_told_and_not_asked_again() {
        let (link, sent) = linked();
        let start = Instant::now();
        link.tick(start);
        link.receive(&message(0, &json!({ "ok": false, "error": "only the host" }))).unwrap();
        link.tick(start + Duration::from_secs(60));
        assert_eq!(sent.lock().unwrap().len(), 1);
        assert_eq!(link.session().run("heal", &json!({})), Err("DevTools: only the host".into()));
    }

    #[test]
    fn every_answer_finds_its_command() {
        let (link, sent) = linked();
        link.receive(&message(0, &list())).unwrap();
        let game = link.session();
        let (_, heal) = game.post("heal", &json!({})).unwrap();
        let (_, gold) = game.post("gold", &json!({ "amount": 5 })).unwrap();
        let [first, second] = [0, 1].map(|i| sent.lock().unwrap()[i].clone());
        assert_eq!(second, message(2, &json!({ "op": "gold", "amount": 5 })));
        // The answers may come in any order; one that nobody waits for is dropped.
        link.receive(&message(77, &json!({ "ok": true }))).unwrap();
        link.receive(&message(2, &json!({ "ok": true, "gold": 5 }))).unwrap();
        let number = u32::from_le_bytes(first[..4].try_into().unwrap());
        link.receive(&message(number, &json!({ "ok": false, "error": "dead" }))).unwrap();
        assert_eq!(gold.try_recv().unwrap(), Ok(json!({ "gold": 5 })));
        assert_eq!(heal.try_recv().unwrap(), Err("dead".into()));
        assert!(link.receive(&[1, 2]).is_err() && link.receive(&[1, 0, 0, 0, b'{']).is_err());

        let (_, lost) = game.post("heal", &json!({})).unwrap();
        link.ended();
        assert_eq!(lost.try_recv().unwrap(), Err("the game ended".into()));
    }

    /// A command, a multi-step tool, a tool of Clanker and a chat answer can all be on their way when the game ends and
    /// the same hero enters the next one.
    #[test]
    fn nothing_asked_for_in_one_game_reaches_the_next() {
        let (link, sent) = linked();
        link.receive(&message(0, &list())).unwrap();
        let old = link.session();
        let here = Origin { game: 0, session: old.number() };
        let tool = tools::calls(&old.specs(), old, here).into_iter().find(|c| c.tool.name == "heal").unwrap().tool.run;
        let crate::mods::clanker::extensions::Runner::Native(tool) = tool else { panic!() };
        old.notice(true, "of the old game");
        link.ended();
        link.receive(&message(0, &list())).unwrap();
        let new = link.session();
        let ended = Err(ENDED.to_string());
        assert_eq!(old.run("heal", &json!({})), ended);
        assert_eq!(tool(&json!({}), here), ended);
        old.notice(false, "too late");
        assert!(!old.has("heal") && old.take_notices().is_empty() && new.take_notices().is_empty());
        assert!(sent.lock().unwrap().is_empty(), "nothing was sent");
        new.notice(true, "here");
        assert!(old.take_notices().is_empty());
        assert_eq!(new.take_notices(), [(true, "here".to_string())]);
        assert!(new.post("heal", &json!({})).is_ok() && sent.lock().unwrap().len() == 1);
    }

    /// Clanker's tools are found by name when a request arrives. The next game offers the same names.
    #[test]
    fn a_late_request_does_not_run_the_same_tool_of_the_next_game() {
        use crate::mods::clanker::extensions::Extensions;
        let (link, sent) = linked();
        let all = Extensions::default();
        let offered = json!({ "ok": true, "commands": [{ "op": "player" }, { "op": "monster" }, { "op": "heal" }, { "op": "spawn-item" }] });
        // A game offers its tools; its private number is 0 when others can join.
        let begin = |game: u64| {
            link.receive(&message(0, &offered)).unwrap();
            let here = Origin { game, session: link.session().number() };
            all.register(MOD_ID, tools::extension(&link.session().specs(), link.session(), here));
            here
        };
        let call = |tool: &str, asked, now| all.call(d2_mod::global_hooks(), &format!("devtools_{tool}"), &json!({ "item": "Cap" }), asked, now);
        for (first, second) in [(0, 0), (5, 6), (5, 0), (0, 6)] {
            let asked = begin(first);
            link.ended();
            all.remove(MOD_ID);
            let here = begin(second);
            assert_ne!(asked, here);
            for tool in ["player", "monster"] {
                assert_eq!(call(tool, asked, second), Err(ENDED.into()), "{tool} {first} {second}");
            }
            if first != 0 {
                // The look at the running game was before the next one began.
                for tool in ["heal", "drop_item"] {
                    assert_eq!(call(tool, asked, first), Err(ENDED.into()), "{tool} {first} {second}");
                }
            }
            assert!(sent.lock().unwrap().is_empty(), "nothing is sent to the next game");
            // What is asked for here runs, also after the mod was off and on.
            link.set_enabled(false);
            link.set_enabled(true);
            assert_eq!(begin(second), here);
            std::thread::scope(|scope| {
                let answer = scope.spawn(|| call("player", here, second));
                let until = Instant::now() + Duration::from_secs(8);
                while sent.lock().unwrap().is_empty() && Instant::now() < until {
                    std::thread::yield_now();
                }
                let request = sent.lock().unwrap().pop().expect("it is sent");
                link.receive(&[&request[..4], b"{\"ok\":true,\"level\":3}"].concat()).unwrap();
                assert_eq!(answer.join().unwrap(), Ok(json!({ "level": 3 })));
            });
            link.ended();
        }
    }

    #[test]
    fn the_switch_ends_commands_but_not_the_game() {
        let (link, _) = linked();
        link.receive(&message(0, &list())).unwrap();
        let game = link.session();
        let (_, waiting) = game.post("heal", &json!({})).unwrap();
        link.set_enabled(false);
        assert_eq!(waiting.try_recv().unwrap(), Err("DevTools was switched off".into()));
        assert!(game.run("heal", &json!({})).unwrap_err().contains("switch it on"));
        link.receive(&message(0, &list())).unwrap();
        assert!(!game.has("heal"), "a late list does not switch it on");
        link.set_enabled(true);
        link.receive(&message(0, &list())).unwrap();
        assert!(game.has("heal"));
    }

    /// Requests race with the end of games: each goes out in the game that it was asked in, or not at all, and its
    /// caller always hears something.
    #[test]
    fn requests_race_with_the_end_of_games() {
        let (link, sent) = linked();
        let asking = std::sync::atomic::AtomicUsize::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    for _ in 0..300 {
                        let game = link.session();
                        std::thread::yield_now();
                        if let Ok((_, reply)) = game.post("gold", &json!({ "amount": game.number })) {
                            let answer = reply.recv_timeout(Duration::from_secs(20)).expect("everyone gets an answer");
                            assert!(answer == Ok(json!({})) || answer == Err("the game ended".into()), "{answer:?}");
                        }
                    }
                    asking.fetch_sub(1, Ordering::Release);
                });
            }
            let until = Instant::now() + Duration::from_secs(60);
            while asking.load(Ordering::Acquire) > 0 && Instant::now() < until {
                link.receive(&message(0, &list())).unwrap();
                let now = link.session().number;
                std::thread::yield_now();
                let game = link.lock();
                let all = std::mem::take(&mut *sent.lock().unwrap());
                drop(game);
                for m in all {
                    let body: Value = serde_json::from_slice(&m[4..]).unwrap();
                    assert_eq!(body["amount"], now);
                    link.receive(&[&m[..4], b"{\"ok\":true}"].concat()).unwrap();
                }
                // What was sent after that look ends with the game.
                let mut s = link.lock();
                sent.lock().unwrap().clear();
                let new = State { next: s.next, game: s.game + 1, ..State::default() };
                let old = std::mem::replace(&mut *s, new);
                drop(s);
                old.waiting.into_values().for_each(|w| drop(w.try_send(Err("the game ended".into()))));
            }
            link.ended();
        });
    }
}
