//! Chat and friends link between the realm window and the game process it starts.
//!
//! The realm window owns the BNCS and MCP sessions (`realm_ui`); `d2r-client play` owns D2GS. While a game runs, the
//! realm worker keeps reading BNCS (whispers, info lines, friends updates) and takes chat commands. The game process
//! reaches that session through this link:
//! - realm → game: one `D2RLINK {json}` line per message on the child's stdin (the account, the friends list, BNCS
//!   history lines);
//! - game → realm: `D2RLINK {json}` lines on the child's stdout, which the realm window reads already (it waits for
//!   "D2GS LoadSuccess" there) and keeps out of its log (friends refresh, add, remove, chat commands).
//!
//! The realm window sets [`ENV`] for its child. Without it the game process never reads stdin (the headless
//! consoles read stdin for their own commands), and in-game friends and BNCS lines stay empty.
//! An attached presenter uses the same messages over an in-process pair scoped to its game.

use std::io::{BufRead, Write};
use std::sync::mpsc::{self, Receiver, Sender};

use d2r_ui::frontend::chat::ChatLine;
use d2r_ui::frontend::friends::FriendRow;
use serde_json::{json, Value};

pub const PREFIX: &str = "D2RLINK ";
/// Set to 1 by the realm window for the game process it starts.
pub const ENV: &str = "D2R_REALM_LINK";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToGame {
    Account(String),
    Friends(Vec<FriendRow>),
    Chat(Vec<ChatLine>),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToRealm {
    /// read the friends list again (and keep it updated)
    Friends,
    AddFriend(String),
    RemoveFriend(String),
    /// a BNCS chat line or slash command (`/dnd`, `/away`, `/w *account text`)
    Chat(String),
}

fn line_json(l: &ChatLine) -> Value {
    match l {
        ChatLine::Talk { who, text } => json!({"k": "talk", "who": who, "text": text}),
        ChatLine::Emote { who, text } => json!({"k": "emote", "who": who, "text": text}),
        ChatLine::WhisperFrom { who, text } => json!({"k": "from", "who": who, "text": text}),
        ChatLine::WhisperTo { who, text } => json!({"k": "to", "who": who, "text": text}),
        ChatLine::ChannelJoined(c) => json!({"k": "joined", "text": c}),
        ChatLine::Gem(on) => json!({"k": "gem", "on": on}),
        ChatLine::Rank { who, rank } => json!({"k": "rank", "who": who, "rank": rank}),
        ChatLine::Info(t) => json!({"k": "info", "text": t}),
        ChatLine::Error(t) => json!({"k": "error", "text": t}),
        ChatLine::Broadcast(t) => json!({"k": "broadcast", "text": t}),
    }
}

fn line_of(v: &Value) -> Option<ChatLine> {
    let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
    let (who, text) = (s("who").unwrap_or_default(), s("text").unwrap_or_default());
    Some(match v.get("k")?.as_str()? {
        "talk" => ChatLine::Talk { who, text },
        "emote" => ChatLine::Emote { who, text },
        "from" => ChatLine::WhisperFrom { who, text },
        "to" => ChatLine::WhisperTo { who, text },
        "joined" => ChatLine::ChannelJoined(text),
        "gem" => ChatLine::Gem(v.get("on")?.as_bool()?),
        "rank" => ChatLine::Rank { who, rank: v.get("rank").and_then(Value::as_u64).map(|n| n as u32) },
        "info" => ChatLine::Info(text),
        "error" => ChatLine::Error(text),
        "broadcast" => ChatLine::Broadcast(text),
        _ => return None,
    })
}

impl ToGame {
    pub fn encode(&self) -> String {
        let v = match self {
            ToGame::Account(a) => json!({"t": "account", "name": a}),
            ToGame::Friends(list) => json!({"t": "friends", "list": list.iter().map(|f| json!({
                "a": f.account, "s": f.status, "l": f.location, "n": f.location_name,
            })).collect::<Vec<_>>()}),
            ToGame::Chat(lines) => json!({"t": "chat", "lines": lines.iter().map(line_json).collect::<Vec<_>>()}),
        };
        format!("{PREFIX}{v}")
    }

    pub fn decode(line: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(line.strip_prefix(PREFIX)?).ok()?;
        Some(match v.get("t")?.as_str()? {
            "account" => ToGame::Account(v.get("name")?.as_str()?.to_string()),
            "friends" => ToGame::Friends(
                v.get("list")?
                    .as_array()?
                    .iter()
                    .filter_map(|f| {
                        Some(FriendRow {
                            account: f.get("a")?.as_str()?.to_string(),
                            status: f.get("s")?.as_u64()? as u8,
                            location: f.get("l")?.as_u64()? as u8,
                            location_name: f.get("n").and_then(Value::as_str).unwrap_or("").to_string(),
                        })
                    })
                    .collect(),
            ),
            "chat" => ToGame::Chat(v.get("lines")?.as_array()?.iter().filter_map(line_of).collect()),
            _ => return None,
        })
    }
}

impl ToRealm {
    pub fn encode(&self) -> String {
        let v = match self {
            ToRealm::Friends => json!({"t": "friends"}),
            ToRealm::AddFriend(a) => json!({"t": "add", "a": a}),
            ToRealm::RemoveFriend(a) => json!({"t": "remove", "a": a}),
            ToRealm::Chat(text) => json!({"t": "chat", "text": text}),
        };
        format!("{PREFIX}{v}")
    }

    pub fn decode(line: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(line.strip_prefix(PREFIX)?).ok()?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
        Some(match v.get("t")?.as_str()? {
            "friends" => ToRealm::Friends,
            "add" => ToRealm::AddFriend(s("a")?),
            "remove" => ToRealm::RemoveFriend(s("a")?),
            "chat" => ToRealm::Chat(s("text")?),
            _ => return None,
        })
    }
}

/// Gameplay's end of the link. The child transport uses stdin/stdout.
pub struct GameLink {
    rx: Option<Receiver<ToGame>>,
    local_tx: Option<Sender<ToRealm>>,
}

impl GameLink {
    /// Reads stdin only when the realm window started this process ([`ENV`]).
    pub fn start() -> Self {
        if std::env::var(ENV).ok().as_deref() != Some("1") {
            return Self { rx: None, local_tx: None };
        }
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::stdin().lock().lines().map_while(Result::ok) {
                if let Some(m) = ToGame::decode(&line) {
                    if tx.send(m).is_err() {
                        break;
                    }
                }
            }
        });
        Self { rx: Some(rx), local_tx: None }
    }

    pub fn linked(&self) -> bool {
        self.rx.is_some()
    }

    /// The messages that arrived since the last call.
    pub fn poll(&mut self) -> Vec<ToGame> {
        self.rx.as_ref().map(|rx| rx.try_iter().collect()).unwrap_or_default()
    }

    /// A request to the realm window; dropped without a link.
    pub fn send(&self, m: &ToRealm) {
        if let Some(tx) = &self.local_tx {
            let _ = tx.send(m.clone());
        } else if self.linked() {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{}", m.encode());
            let _ = out.flush();
        }
    }
}

enum GameDestination {
    Child(std::process::ChildStdin),
    Local(Sender<ToGame>),
}

/// The realm's end. Requests are typed before they reach the realm worker.
pub struct RealmLink {
    outbound: Option<GameDestination>,
    pub requests: Receiver<ToRealm>,
}

impl RealmLink {
    pub fn new(stdin: Option<std::process::ChildStdin>, requests: Receiver<ToRealm>) -> Self {
        Self { outbound: stdin.map(GameDestination::Child), requests }
    }

    /// One pair per attached game. Dropping it cannot send to another session.
    pub fn local_pair() -> (Self, GameLink) {
        let (to_game, game_rx) = mpsc::channel();
        let (to_realm, requests) = mpsc::channel();
        (
            Self { outbound: Some(GameDestination::Local(to_game)), requests },
            GameLink { rx: Some(game_rx), local_tx: Some(to_realm) },
        )
    }

    pub fn send(&mut self, m: &ToGame) {
        let delivered = match self.outbound.as_mut() {
            Some(GameDestination::Child(s)) => writeln!(s, "{}", m.encode()).and_then(|()| s.flush()).is_ok(),
            Some(GameDestination::Local(tx)) => tx.send(m.clone()).is_ok(),
            None => return,
        };
        if !delivered {
            self.outbound = None;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_attached_game_has_a_private_in_memory_link() {
        let (mut realm, mut game) = RealmLink::local_pair();
        let (mut next_realm, mut next_game) = RealmLink::local_pair();
        assert!(game.linked() && next_game.linked());
        let outgoing = ToGame::Chat(vec![ChatLine::Info("test message".into())]);
        realm.send(&outgoing);
        assert!(next_game.poll().is_empty());
        assert_eq!(game.poll(), vec![outgoing]);

        game.send(&ToRealm::Friends);
        game.send(&ToRealm::Chat("/dnd".into()));
        assert!(next_realm.requests.try_recv().is_err());
        assert_eq!(realm.requests.try_iter().collect::<Vec<_>>(), vec![ToRealm::Friends, ToRealm::Chat("/dnd".into())]);

        drop(game);
        realm.send(&ToGame::Account("old".into()));
        assert!(realm.outbound.is_none());
        next_realm.send(&ToGame::Account("next".into()));
        assert_eq!(next_game.poll(), vec![ToGame::Account("next".into())]);
    }

    #[test]
    fn messages_round_trip() {
        let friends = vec![FriendRow { account: "Kiba".into(), status: 4, location: 3, location_name: "cows".into() }];
        for m in [
            ToGame::Account("Liz".into()),
            ToGame::Friends(friends),
            ToGame::Chat(vec![ChatLine::WhisperFrom { who: "*Kiba".into(), text: "hi \"there\"".into() }, ChatLine::Gem(true), ChatLine::Rank { who: "a".into(), rank: None }]),
        ] {
            let line = m.encode();
            assert!(line.starts_with(PREFIX) && !line.contains('\n'));
            assert_eq!(ToGame::decode(&line), Some(m));
        }
        for m in [ToRealm::Friends, ToRealm::AddFriend("x".into()), ToRealm::RemoveFriend("y".into()), ToRealm::Chat("/dnd".into())] {
            assert_eq!(ToRealm::decode(&m.encode()), Some(m));
        }
        assert_eq!(ToGame::decode("D2GS LoadSuccess"), None);
    }

    #[test]
    fn global_chat_broadcast_round_trips_losslessly() {
        let global_line = ChatLine::Broadcast(
            "|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0WTB: \"Shako\" | offer: Ist".into(),
        );
        let to_game = ToGame::Chat(vec![global_line]);
        let encoded = to_game.encode();
        assert!(encoded.starts_with(PREFIX) && !encoded.contains('\n'));
        assert_eq!(ToGame::decode(&encoded), Some(to_game));

        for cmd in ["/g hello world", "/global off", "/global on", "/all trade"] {
            let to_realm = ToRealm::Chat(cmd.into());
            assert_eq!(ToRealm::decode(&to_realm.encode()), Some(to_realm));
        }
    }
}
