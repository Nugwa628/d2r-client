//! tcpip-warm-server: the JSON-line protocol of `d2-server serve-control`, protocol 1.
//!
//! Protocol 1 accepts one JSON command per input line and emits one JSON event per output line.
//! Logs go to standard error.
//! Unknown fields are ignored on both sides; a later server may ADD events or fields within protocol 1, so an unknown
//! event is [`Event::Other`] (logged, never an error). A command's optional `id` comes back in every event it causes,
//! including every event of a hosted game; every event but `ready` and `bye` carries an `id` (null without one).
//! Commands sent before `ready` wait for it.
//!
//! Events: `ready {protocol, server, data, data_build, load_ms}`, `listening {id, addr}`, `game {id, name, difficulty,
//! hardcore, classic}`, `player {kind: joined|left, id, seat, name, class | cause}`, `save {id, name, bytes, reason}`
//! (after the last 0xB3 part went to the connection; the server writes no files), `host-ended {id, reason}` (after
//! every client got its last messages and the address is free; the process stays warm), `error {id, code, message}`,
//! `status {id, state, addr, players}`, `bye` (the last line before exit 0).
//!
//! Commands: `host {id, listen, seats, game_seed, game}`, `stop-host {id}`, `status {id}`, `create-character {id,
//! name, class, edition, hardcore, ladder}` (native data; answered by `created {id, name, class, bytes, save}`, the
//! save as lower-case hex, or by an `error` with the code `create`), `shutdown`.
//!
//! The draft protocol for test debug commands uses the same stdin when `serve-control --debug-commands` is enabled.
//! The server would answer `{"cmd":"debug","id":..,"op":..}` with
//! `{"event":"debug","id":..,"ok":..}` or an `error`. [`Command::Raw`] sends any command object and
//! [`Event::Other`] keeps the whole event with its `id`, so adding such commands requires no state machine changes.
//! The product launch path never passes `--debug-commands`.

use std::net::SocketAddrV4;

use serde_json::{Value, json};

/// The protocol this client speaks.
pub(in crate::realm_ui) const PROTOCOL: u64 = 1;

/// A seat and its character (`status`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct Seat {
    pub seat: u8,
    pub name: String,
}

/// One event line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum Event {
    Ready { protocol: u64, server: String, data: String, data_build: Option<u64>, load_ms: u64 },
    Prepared { difficulty: String, classic: bool, edition: Option<u8>, ms: u64 },
    Listening { id: Option<String>, addr: String },
    Game { id: Option<String>, name: String, difficulty: String, hardcore: bool, classic: bool, edition: Option<u8> },
    Joined { id: Option<String>, seat: u8, name: String, class: String },
    /// `cause`: left, dropped, timeout, disconnected or ended
    Left { id: Option<String>, seat: u8, name: String, cause: String },
    /// `reason`: checkpoint, periodic, leave, death, quest or end
    Save { id: Option<String>, name: String, bytes: u64, reason: String },
    /// `reason`: stopped, last-player-left, creator-left or error
    HostEnded { id: Option<String>, reason: String },
    /// `code`: busy, idle, bind, bad-command, data or internal
    Error { id: Option<String>, code: String, message: String },
    Status { id: Option<String>, state: String, addr: Option<String>, players: Vec<Seat> },
    /// A starter save from `create-character`, built from the server's loaded (mod) tables.
    Created { id: Option<String>, name: String, class: u8, save: Vec<u8> },
    Bye,
    /// An event this client does not know (a later addition within protocol 1): ignored by the state machine, kept
    /// whole (`fields`, the full object) for the command that caused it (`id`: a string id, else None).
    Other { event: String, id: Option<String>, fields: Value },
}

impl Event {
    /// The `id` the event carries (None: none, or null).
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Listening { id, .. } | Self::Game { id, .. } | Self::Joined { id, .. } | Self::Left { id, .. }
            | Self::Save { id, .. } | Self::HostEnded { id, .. } | Self::Error { id, .. } | Self::Status { id, .. }
            | Self::Created { id, .. } | Self::Other { id, .. } => id.as_deref(),
            Self::Ready { .. } | Self::Prepared { .. } | Self::Bye => None,
        }
    }
}

/// Why a stdout line is not an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum ParseError {
    NotJson(String),
    /// a JSON value that is not an object with a string `event`
    NoEvent,
    /// a known event without a required field, or with one of the wrong type
    Field { event: &'static str, field: &'static str },
}

fn text(v: &Value, event: &'static str, field: &'static str) -> Result<String, ParseError> {
    v.get(field).and_then(Value::as_str).map(str::to_string).ok_or(ParseError::Field { event, field })
}

fn number(v: &Value, event: &'static str, field: &'static str) -> Result<u64, ParseError> {
    v.get(field).and_then(Value::as_u64).ok_or(ParseError::Field { event, field })
}

fn flag(v: &Value, event: &'static str, field: &'static str) -> Result<bool, ParseError> {
    v.get(field).and_then(Value::as_bool).ok_or(ParseError::Field { event, field })
}

fn seat(v: &Value, event: &'static str) -> Result<u8, ParseError> {
    number(v, event, "seat").and_then(|s| u8::try_from(s).map_err(|_| ParseError::Field { event, field: "seat" }))
}

fn optional_edition(v: &Value, event: &'static str) -> Result<Option<u8>, ParseError> {
    match v.get("edition") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .map(Some)
            .ok_or(ParseError::Field { event, field: "edition" }),
    }
}

fn hex_bytes(v: &Value, event: &'static str, field: &'static str) -> Result<Vec<u8>, ParseError> {
    let text = v.get(field).and_then(Value::as_str).ok_or(ParseError::Field { event, field })?;
    let digit = |b: u8| char::from(b).to_digit(16).and_then(|d| u8::try_from(d).ok());
    if text.len() % 2 != 0 {
        return Err(ParseError::Field { event, field });
    }
    text.as_bytes()
        .chunks(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect::<Option<_>>()
        .ok_or(ParseError::Field { event, field })
}

/// The optional `id`: absent or null is None; another type is a field error.
fn id(v: &Value, event: &'static str) -> Result<Option<String>, ParseError> {
    match v.get("id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(ParseError::Field { event, field: "id" }),
    }
}

/// An unknown event, kept whole; its `id` is read leniently (a non-string id is None, never an error).
fn other(event: String, v: &Value) -> Event {
    Event::Other { event, id: v.get("id").and_then(Value::as_str).map(str::to_string), fields: v.clone() }
}

/// Parses one stdout line. Unknown fields are ignored; an unknown event is [`Event::Other`].
pub(in crate::realm_ui) fn parse(line: &str) -> Result<Event, ParseError> {
    let v: Value = serde_json::from_str(line.trim()).map_err(|e| ParseError::NotJson(e.to_string()))?;
    let kind = v.get("event").and_then(Value::as_str).ok_or(ParseError::NoEvent)?;
    Ok(match kind {
        "ready" => Event::Ready {
            protocol: number(&v, "ready", "protocol")?,
            server: text(&v, "ready", "server")?,
            data: text(&v, "ready", "data")?,
            data_build: v.get("data_build").and_then(Value::as_u64),
            load_ms: v.get("load_ms").and_then(Value::as_u64).unwrap_or(0),
        },
        "prepared" => Event::Prepared {
            difficulty: text(&v, "prepared", "difficulty")?,
            classic: flag(&v, "prepared", "classic")?,
            edition: optional_edition(&v, "prepared")?,
            ms: number(&v, "prepared", "ms")?,
        },
        "listening" => Event::Listening { id: id(&v, "listening")?, addr: text(&v, "listening", "addr")? },
        "game" => Event::Game {
            id: id(&v, "game")?,
            name: text(&v, "game", "name")?,
            difficulty: text(&v, "game", "difficulty")?,
            hardcore: flag(&v, "game", "hardcore")?,
            classic: flag(&v, "game", "classic")?,
            edition: optional_edition(&v, "game")?,
        },
        "player" => match text(&v, "player", "kind")?.as_str() {
            "joined" => Event::Joined { id: id(&v, "player")?, seat: seat(&v, "player")?, name: text(&v, "player", "name")?, class: text(&v, "player", "class")? },
            "left" => Event::Left { id: id(&v, "player")?, seat: seat(&v, "player")?, name: text(&v, "player", "name")?, cause: text(&v, "player", "cause")? },
            kind => other(format!("player/{kind}"), &v),
        },
        "save" => Event::Save { id: id(&v, "save")?, name: text(&v, "save", "name")?, bytes: number(&v, "save", "bytes")?, reason: text(&v, "save", "reason")? },
        "host-ended" => Event::HostEnded { id: id(&v, "host-ended")?, reason: text(&v, "host-ended", "reason")? },
        "error" => Event::Error { id: id(&v, "error")?, code: text(&v, "error", "code")?, message: v.get("message").and_then(Value::as_str).unwrap_or("").to_string() },
        "status" => Event::Status {
            id: id(&v, "status")?,
            state: text(&v, "status", "state")?,
            addr: v.get("addr").and_then(Value::as_str).map(str::to_string),
            players: v.get("players").and_then(Value::as_array).map(|a| {
                a.iter().filter_map(|p| Some(Seat { seat: u8::try_from(p.get("seat")?.as_u64()?).ok()?, name: p.get("name")?.as_str()?.to_string() })).collect()
            }).unwrap_or_default(),
        },
        "created" => Event::Created {
            id: id(&v, "created")?,
            name: text(&v, "created", "name")?,
            class: u8::try_from(number(&v, "created", "class")?).map_err(|_| ParseError::Field { event: "created", field: "class" })?,
            save: hex_bytes(&v, "created", "save")?,
        },
        "bye" => Event::Bye,
        kind => other(kind.to_string(), &v),
    })
}

/// Native host options belong to the same creator. Never identify the hero
/// by the separate, printable-ASCII game name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct NativeCreator {
    pub name: String,
    pub terror_zones: bool,
}

/// The game a `host` command creates (as `--game-name` does): it exists from the start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct GameSpec {
    /// 1 to 15 ASCII characters
    pub name: String,
    /// 0 Normal, 1 Nightmare, 2 Hell
    pub difficulty: u8,
    pub hardcore: bool,
    pub classic: bool,
    /// Native D2R v105 edition (`1` Classic, `2` Expansion, `3` Reign of the Warlock).
    /// Absent on the 1.14d path.
    pub edition: Option<u8>,
    /// Absent on the 1.14d path, including expansion games using D2R data.
    pub native_creator: Option<NativeCreator>,
}

pub(in crate::realm_ui) fn difficulty_name(d: u8) -> &'static str {
    ["normal", "nightmare", "hell"][usize::from(d.min(2))]
}

pub(in crate::realm_ui) fn create_character_command(name: &str, class: u8, edition: u8) -> Value {
    json!({
        "cmd": "create-character",
        "name": name,
        "class": class,
        "edition": edition,
        "hardcore": false,
        "ladder": false,
    })
}

/// One command line (without the newline).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum Command {
    Host { id: String, listen: SocketAddrV4, seats: u8, game_seed: Option<u32>, game: Option<GameSpec> },
    StopHost { id: String },
    /// (the tests ask for it; the client needs no status poll)
    #[cfg_attr(not(test), allow(dead_code))]
    Status { id: String },
    Shutdown,
    /// Any other command object, sent as it is (a later addition, such as the draft `debug` command).
    #[cfg_attr(not(test), allow(dead_code))]
    Raw(Value),
}

impl Command {
    pub fn line(&self) -> String {
        let v = match self {
            Self::Host { id, listen, seats, game_seed, game } => json!({
                "cmd": "host",
                "id": id,
                "listen": listen.to_string(),
                "seats": (*seats).clamp(1, 8),
                "game_seed": game_seed,
                "game": game.as_ref().map(|g| {
                    let mut game = json!({
                        "name": g.name,
                        "difficulty": difficulty_name(g.difficulty),
                        "hardcore": g.hardcore,
                        "classic": g.classic,
                    });
                    if let Some(edition) = g.edition {
                        game["edition"] = json!(edition);
                    }
                    if let Some(creator) = &g.native_creator {
                        game["creator"] = Value::String(creator.name.clone());
                        game["terror_zones"] = Value::Bool(creator.terror_zones);
                    }
                    game
                }),
            }),
            Self::StopHost { id } => json!({ "cmd": "stop-host", "id": id }),
            Self::Status { id } => json!({ "cmd": "status", "id": id }),
            Self::Shutdown => json!({ "cmd": "shutdown" }),
            Self::Raw(v) => v.clone(),
        };
        v.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn every_protocol_1_event_parses() {
        let id = |s: &str| Some(s.to_string());
        let cases: Vec<(&str, Event)> = vec![
            (r#"{"event":"ready","protocol":1,"server":"00d5ff9d","data":"d2r","data_build":91636,"load_ms":812}"#,
                Event::Ready { protocol: 1, server: "00d5ff9d".into(), data: "d2r".into(), data_build: Some(91636), load_ms: 812 }),
            (r#"{"event":"ready","protocol":1,"server":"00d5ff9d","data":"legacy","data_build":null,"load_ms":640}"#,
                Event::Ready { protocol: 1, server: "00d5ff9d".into(), data: "legacy".into(), data_build: None, load_ms: 640 }),
            (r#"{"event":"prepared","difficulty":"normal","classic":false,"ms":12}"#,
                Event::Prepared { difficulty: "normal".into(), classic: false, edition: None, ms: 12 }),
            (r#"{"event":"prepared","difficulty":"normal","classic":true,"edition":1,"ms":18}"#,
                Event::Prepared { difficulty: "normal".into(), classic: true, edition: Some(1), ms: 18 }),
            (r#"{"event":"listening","id":"g1","addr":"127.0.0.1:50123"}"#, Event::Listening { id: id("g1"), addr: "127.0.0.1:50123".into() }),
            (r#"{"event":"game","id":"g1","name":"Hero","difficulty":"nightmare","hardcore":true,"classic":false}"#,
                Event::Game { id: id("g1"), name: "Hero".into(), difficulty: "nightmare".into(), hardcore: true, classic: false, edition: None }),
            (r#"{"event":"game","id":"g1","name":"Hero","difficulty":"normal","hardcore":false,"classic":false,"edition":2}"#,
                Event::Game { id: id("g1"), name: "Hero".into(), difficulty: "normal".into(), hardcore: false, classic: false, edition: Some(2) }),
            (r#"{"event":"player","kind":"joined","id":"g1","seat":0,"name":"Hero","class":"paladin"}"#,
                Event::Joined { id: id("g1"), seat: 0, name: "Hero".into(), class: "paladin".into() }),
            (r#"{"event":"player","kind":"left","id":"g1","seat":0,"name":"Hero","cause":"left"}"#,
                Event::Left { id: id("g1"), seat: 0, name: "Hero".into(), cause: "left".into() }),
            (r#"{"event":"save","id":"g1","name":"Hero","bytes":816,"reason":"leave"}"#,
                Event::Save { id: id("g1"), name: "Hero".into(), bytes: 816, reason: "leave".into() }),
            (r#"{"event":"host-ended","id":"g1","reason":"last-player-left"}"#, Event::HostEnded { id: id("g1"), reason: "last-player-left".into() }),
            (r#"{"event":"error","id":"g2","code":"busy","message":"a game is running"}"#,
                Event::Error { id: id("g2"), code: "busy".into(), message: "a game is running".into() }),
            (r#"{"event":"error","id":null,"code":"data","message":"no .build.info"}"#,
                Event::Error { id: None, code: "data".into(), message: "no .build.info".into() }),
            (r#"{"event":"status","id":"s","state":"hosting","addr":"127.0.0.1:50123","players":[{"seat":0,"name":"Hero"}]}"#,
                Event::Status { id: id("s"), state: "hosting".into(), addr: Some("127.0.0.1:50123".into()), players: vec![Seat { seat: 0, name: "Hero".into() }] }),
            (r#"{"event":"status","id":null,"state":"idle","addr":null,"players":[]}"#,
                Event::Status { id: None, state: "idle".into(), addr: None, players: vec![] }),
            (r#"{"event":"created","id":"c1","name":"Hero","class":7,"bytes":3,"save":"009fFF"}"#,
                Event::Created { id: id("c1"), name: "Hero".into(), class: 7, save: vec![0x00, 0x9f, 0xff] }),
            (r#"{"event":"bye"}"#, Event::Bye),
        ];
        for (line, want) in cases {
            assert_eq!(parse(line), Ok(want), "{line}");
        }
    }

    #[test]
    fn unknown_events_and_fields_are_ignored_and_bad_lines_refused() {
        // The server may add events and fields within protocol 1.
        let warmed = r#"{"event":"warmed","id":"g1","ms":12}"#;
        assert_eq!(parse(warmed), Ok(Event::Other { event: "warmed".into(), id: Some("g1".into()), fields: serde_json::from_str(warmed).unwrap() }));
        let moved = r#"{"event":"player","kind":"moved","id":"g1"}"#;
        assert_eq!(parse(moved), Ok(Event::Other { event: "player/moved".into(), id: Some("g1".into()), fields: serde_json::from_str(moved).unwrap() }));
        // Keep the draft debug reply intact for the command that caused it.
        let debug = parse(r#"{"event":"debug","id":"c1","ok":true,"unit":{"id":5,"x":25000}}"#).unwrap();
        assert_eq!(debug.id(), Some("c1"));
        let Event::Other { event, fields, .. } = &debug else { panic!("{debug:?}") };
        assert_eq!((event.as_str(), &fields["ok"], &fields["unit"]["x"]), ("debug", &Value::Bool(true), &json!(25000)));
        assert!(matches!(parse(r#"{"event":"debug","id":7}"#), Ok(Event::Other { id: None, .. })), "a strange id on an unknown event is no error");
        assert_eq!(parse(r#"  {"event":"listening","id":"g1","addr":"127.0.0.1:1","tls":false,"extra":{"a":[1]}}  "#),
            Ok(Event::Listening { id: Some("g1".into()), addr: "127.0.0.1:1".into() }));
        assert_eq!(parse(r#"{"event":"host-ended","reason":"stopped"}"#), Ok(Event::HostEnded { id: None, reason: "stopped".into() }), "no id is None");
        assert!(matches!(parse("listening on 127.0.0.1:4000"), Err(ParseError::NotJson(_))));
        assert_eq!(parse(r#"{"cmd":"host"}"#), Err(ParseError::NoEvent));
        assert_eq!(parse("[1,2]"), Err(ParseError::NoEvent));
        assert_eq!(parse(r#"{"event":"listening","id":"g1"}"#), Err(ParseError::Field { event: "listening", field: "addr" }));
        assert_eq!(parse(r#"{"event":"listening","id":7,"addr":"x"}"#), Err(ParseError::Field { event: "listening", field: "id" }));
        assert_eq!(parse(r#"{"event":"player","kind":"joined","id":"g","seat":300,"name":"A","class":"amazon"}"#), Err(ParseError::Field { event: "player", field: "seat" }));
        assert_eq!(parse(r#"{"event":"error","id":"x","code":"internal"}"#).map(|e| e.id().map(str::to_string)), Ok(Some("x".into())), "message optional");
        assert_eq!(parse(r#"{"event":"game","id":"g1","name":"Hero","difficulty":"normal","hardcore":false,"classic":false,"edition":"bad"}"#), Err(ParseError::Field { event: "game", field: "edition" }));
        assert_eq!(parse(r#"{"event":"prepared","difficulty":"normal","classic":false,"edition":300,"ms":5}"#), Err(ParseError::Field { event: "prepared", field: "edition" }));
        assert_eq!(parse(r#"{"event":"bye"}"#).unwrap().id(), None);
        for save in [r#""abc""#, r#""zz""#, "7", "null"] {
            let line = format!(r#"{{"event":"created","id":"c","name":"Hero","class":7,"save":{save}}}"#);
            assert_eq!(parse(&line), Err(ParseError::Field { event: "created", field: "save" }), "{line}");
        }
        assert_eq!(parse(r#"{"event":"created","id":"c","name":"Hero","class":300,"save":"00"}"#), Err(ParseError::Field { event: "created", field: "class" }));
    }

    #[test]
    fn commands_are_one_json_line_each() {
        let host = Command::Host {
            id: "g3".into(),
            listen: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            seats: 1,
            game_seed: None,
            game: Some(GameSpec { name: "Hero".into(), difficulty: 2, hardcore: true, classic: false, edition: None, native_creator: None }),
        };
        let v: Value = serde_json::from_str(&host.line()).unwrap();
        assert_eq!(v, json!({"cmd":"host","id":"g3","listen":"127.0.0.1:0","seats":1,"game_seed":null,
            "game":{"name":"Hero","difficulty":"hell","hardcore":true,"classic":false}}));
        assert!(!host.line().contains('\n'));
        for (edition, classic) in [(1u8, true), (2, false), (3, false)] {
            let native = Command::Host {
                id: "g5".into(),
                listen: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
                seats: 1,
                game_seed: None,
                game: Some(GameSpec { name: "Hero".into(), difficulty: 0, hardcore: false, classic, edition: Some(edition), native_creator: None }),
            };
            let v: Value = serde_json::from_str(&native.line()).unwrap();
            assert_eq!(v["game"], json!({"name":"Hero","difficulty":"normal","hardcore":false,"classic":classic,"edition":edition}));
        }
        let public = Command::Host { id: "g4".into(), listen: SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4000), seats: 12, game_seed: Some(7), game: None };
        let v: Value = serde_json::from_str(&public.line()).unwrap();
        assert_eq!((v["listen"].as_str(), v["seats"].as_u64(), v["game_seed"].as_u64(), v["game"].is_null()), (Some("0.0.0.0:4000"), Some(8), Some(7), true));
        assert_eq!(Command::StopHost { id: "g3".into() }.line(), r#"{"cmd":"stop-host","id":"g3"}"#);
        assert_eq!(Command::Status { id: "s1".into() }.line(), r#"{"cmd":"status","id":"s1"}"#);
        assert_eq!(Command::Shutdown.line(), r#"{"cmd":"shutdown"}"#);
        // any command object goes out as it is, still one line
        let debug = Command::Raw(json!({"cmd":"debug","id":"c1","op":"spawn-item","code":"hp1","note":"a\nb"}));
        let line = debug.line();
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(serde_json::from_str::<Value>(&line).unwrap(), json!({"cmd":"debug","id":"c1","op":"spawn-item","code":"hp1","note":"a\nb"}));
        for (class, edition) in [(4u8, 1u8), (6, 2), (7, 3)] {
            let create = Command::Raw(create_character_command("Hero", class, edition));
            let line = create.line();
            assert!(!line.contains('\n'), "{line}");
            assert_eq!(
                serde_json::from_str::<Value>(&line).unwrap(),
                json!({"cmd":"create-character","name":"Hero","class":class,"edition":edition,"hardcore":false,"ladder":false})
            );
        }
    }
}
