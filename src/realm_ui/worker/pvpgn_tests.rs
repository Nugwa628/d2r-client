//! The realm worker against a scripted PvPGN-style realm on loopback (BNCS and MCP behind protocol
//! byte 0x01 on one port, as `d2-bnet/tests/bnet_session.rs`). It plays the MadWars session of ZIP z54b:
//! - the character list holds a new Sorceress with the d2cs statstring (class 1, flags 0x61, gfx and colors 0xFF);
//! - the channel entry sends EID_CHANNEL and EID_SHOWUSER for the account's own character first, then another user,
//!   with PvPGN chat statstrings ("PX2D" + "realm,character," + the blob);
//! - the realm closes the MCP connection while the character is in the game.
//!
//! The worker keeps the session through the game, logs on to the realm again after it (SID_LOGONREALMEX, MCP_STARTUP,
//! MCP_CHARLOGON) and returns to the lobby.

use super::*;
use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use d2_bnet::bncs_client::BncsClient;
use d2_bnet::bncs_server::{self as srv, BncsServer};
use d2_bnet::frame::{bncs_frame, mcp_frame, split_bncs, split_mcp};
use d2_bnet::mcp_client::McpClient;
use d2_bnet::mcp_server::{self as msrv, McpServer};
use d2_bnet::wire::{CBytes, Ipv4, PortBe, Rest};

const CHALLENGE: &[u8] = b"AQIDBHJlc3Q=";
const OWN: &str = "PleaseWork*loopacc";
const OTHER: &str = "Pala*friend";

pub(super) struct Peer {
    pub(super) stream: d2_transport::PeerStream,
    pub(super) buffer: Vec<u8>,
    pub(super) mcp: bool,
}

impl Peer {
    pub(super) fn fill(&mut self) -> bool {
        let mut chunk = [0u8; 4096];
        match self.stream.read(&mut chunk) {
            Ok(0) | Err(_) => false,
            Ok(n) => {
                self.buffer.extend_from_slice(&chunk[..n]);
                true
            }
        }
    }

    pub(super) fn next(&mut self) -> Option<(u8, Vec<u8>)> {
        loop {
            let frame = if self.mcp { split_mcp(&self.buffer).unwrap() } else { split_bncs(&self.buffer).unwrap() };
            if let Some(frame) = frame {
                let out = (frame.id, frame.body.to_vec());
                let size = frame.size;
                self.buffer.drain(..size);
                return Some(out);
            }
            if !self.fill() {
                return None;
            }
        }
    }

    pub(super) fn send_bncs(&mut self, message: BncsServer) {
        let bytes = bncs_frame(message.id(), &message.encode_body().unwrap()).unwrap();
        self.stream.write_all(&bytes).unwrap();
    }

    pub(super) fn send_mcp(&mut self, message: McpServer) {
        let bytes = mcp_frame(message.id(), &message.encode_body().unwrap()).unwrap();
        self.stream.write_all(&bytes).unwrap();
    }
}

/// New PvPGN expansion ladder Sorceress. Exclude the zero terminator from the portrait blob.
fn new_sorceress_blob() -> Vec<u8> {
    [&[0x84u8, 0x80][..], &[0xff; 11], &[2], &[0xff; 11], &[1], &[0x61 | 0x80, 0x80, 0x80, 0x80], &[1], &[0xff, 0xff]].concat()
}

fn chat_statstring(character: &str, blob: &[u8]) -> Vec<u8> {
    [format!("PX2DMadLoop,{character},").as_bytes(), blob].concat()
}

fn event(event_id: u32, username: &str, text: &[u8]) -> BncsServer {
    event_with_flags(event_id, 0, username, text)
}

fn event_with_flags(event_id: u32, flags: u32, username: &str, text: &[u8]) -> BncsServer {
    srv::ChatEvent { event_id, flags, ping: 0, ip_address: 0, account_number: 0, registration_authority: 0, username: username.into(), text: CBytes(text.to_vec()) }.into()
}

pub(super) fn serve_bncs(mut peer: Peer, mcp_port: u16, log: Arc<Mutex<Vec<String>>>, logon_status: u32) {
    while let Some((id, body)) = peer.next() {
        let message = BncsClient::decode(id, &body).unwrap();
        log.lock().unwrap().push(message.name().to_string());
        match message {
            BncsClient::AuthInfo(_) => peer.send_bncs(
                srv::AuthInfo { logon_type: 0, server_token: 0x5eed_0001, udp_value: 0, mpq_filetime: 0, mpq_filename: "ver-IX86-1.mpq".into(), value_string: CBytes(CHALLENGE.to_vec()), signature: Rest(vec![]) }.into(),
            ),
            BncsClient::AuthCheck(_) => peer.send_bncs(srv::AuthCheck { result: 0, info: String::new() }.into()),
            BncsClient::LogonResponse2(_) => {
                peer.send_bncs(srv::LogonResponse2 { status: logon_status, info: None }.into());
                if logon_status != 0 {
                    // The worker must close without another request, even a partial one.
                    assert!(peer.buffer.is_empty());
                    assert_eq!(peer.stream.read(&mut [0u8; 1]).unwrap(), 0);
                    return;
                }
            }
            BncsClient::NewsInfo(_) => peer.send_bncs(srv::NewsInfo { entries: vec![], ..Default::default() }.into()),
            BncsClient::QueryRealms2(_) => peer.send_bncs(srv::QueryRealms2 { unknown: 0, realms: vec![srv::Realm { unknown: 1, title: "MadLoop".into(), description: "loopback".into() }] }.into()),
            BncsClient::LogonRealmEx(m) => peer.send_bncs(
                srv::LogonRealmEx {
                    mcp_cookie: m.client_token,
                    mcp_status: 0,
                    ticket: Some(srv::RealmTicket { chunk1: [42, 0], ip_address: Ipv4([127, 0, 0, 1]), port: PortBe(mcp_port), port_padding: 0, chunk2: [0; 12], unique_name: "loopacc".into() }),
                }
                .into(),
            ),
            BncsClient::EnterChat(m) => peer.send_bncs(srv::EnterChat { unique_name: OWN.into(), statstring: m.statstring.clone(), account: "loopacc".into() }.into()),
            BncsClient::GetChannelList(_) => peer.send_bncs(srv::ChannelList { channels: vec!["Diablo II".into()] }.into()),
            BncsClient::JoinChannel(m) => {
                // PvPGN: the channel, then every user with the account's own entry first (BNETDocs SID_CHATEVENT).
                peer.send_bncs(event(srv::chat_event::CHANNEL, "", m.channel.as_bytes()));
                peer.send_bncs(event(srv::chat_event::SHOW_USER, OWN, &chat_statstring("PleaseWork", &new_sorceress_blob())));
                peer.send_bncs(event(srv::chat_event::SHOW_USER, OTHER, &chat_statstring("Pala", &[&[0x84u8, 0x80][..], &[0xff; 11], &[4], &[0xff; 11], &[40], &[0x20 | 0x80, 0x80, 0x80, 0x80], &[1], &[0xff, 0xff]].concat())));
            }
            BncsClient::ChatCommand(cmd) => {
                if let Some(msg) = cmd.text.strip_prefix("/g ") {
                    peer.send_bncs(event_with_flags(
                        srv::chat_event::BROADCAST,
                        GLOBAL_CHAT_EVENT_FLAG,
                        "PleaseWork",
                        format!("[Global] PleaseWork: {msg}").as_bytes(),
                    ));
                    peer.send_bncs(event_with_flags(
                        srv::chat_event::BROADCAST,
                        0,
                        "System",
                        b"[Global] Fake: spoofed",
                    ));
                    peer.send_bncs(event_with_flags(
                        srv::chat_event::TALK,
                        GLOBAL_CHAT_EVENT_FLAG,
                        "Spoofer",
                        b"[Global] Spoofer: talk spoof",
                    ));
                }
            }
            BncsClient::Ping(p) => peer.send_bncs(srv::Ping { cookie: p.cookie }.into()),
            _ => {}
        }
    }
}

fn serve_mcp(peer: Peer, connection: usize, log: Arc<Mutex<Vec<String>>>) {
    serve_mcp_with_endpoint(peer, connection, log, None)
}

/// `endpoint` (candidates, node fingerprint) is the `0xE4` the realm sends before each join answer, as the QUIC gateway does.
pub(super) fn serve_mcp_with_endpoint(
    mut peer: Peer,
    connection: usize,
    log: Arc<Mutex<Vec<String>>>,
    endpoint: Option<(Vec<std::net::SocketAddr>, [u8; 32])>,
) {
    while let Some((id, body)) = peer.next() {
        let message = McpClient::decode(id, &body).unwrap();
        log.lock().unwrap().push(format!("{connection}:{}", message.name()));
        match message {
            McpClient::Startup(_) => peer.send_mcp(msrv::Startup { result: 0 }.into()),
            McpClient::CharList2(m) => peer.send_mcp(
                msrv::CharList2 { requested: m.requested as u16, total: 1, characters: vec![msrv::Character2 { expiration: 0xffff_ffff, name: "PleaseWork".into(), statstring: CBytes(new_sorceress_blob()) }] }.into(),
            ),
            McpClient::CharLogon(_) => peer.send_mcp(msrv::CharLogon { result: 0 }.into()),
            McpClient::Motd(_) => peer.send_mcp(msrv::Motd { unknown: 0, text: "madloop motd".into() }.into()),
            McpClient::JoinGame(m) => {
                if let Some((candidates, fingerprint)) = &endpoint {
                    peer.send_mcp(msrv::JoinGameEndpoint::new(m.request_id, candidates.clone(), *fingerprint, d2_transport::JoinReach::Direct).into());
                }
                peer.send_mcp(msrv::JoinGame { request_id: m.request_id, game_token: 0x21, unknown: 0, game_server_ip: Ipv4([127, 0, 0, 1]), game_hash: 0x0bad_cafe, result: 0 }.into());
                if connection == 1 {
                    // The PvPGN realm closes the MCP connection while the character is in the game.
                    let _ = peer.stream.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
            _ => {}
        }
    }
}

/// The loopback realm: its address, the BNCS and the MCP logs (MCP entries "connection:message").
fn madloop_realm() -> (std::net::SocketAddr, Arc<Mutex<Vec<String>>>, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let (bncs_log, mcp_log) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (b, m) = (bncs_log.clone(), mcp_log.clone());
    std::thread::spawn(move || {
        let mcp_connections = AtomicUsize::new(0);
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let mut protocol = [0u8; 1];
            if stream.read_exact(&mut protocol).is_err() {
                continue;
            }
            let mut peer = Peer { stream: stream.into(), buffer: Vec::new(), mcp: false };
            if !peer.fill() {
                continue;
            }
            peer.mcp = peer.buffer[0] != 0xff;
            if peer.mcp {
                let n = mcp_connections.fetch_add(1, Ordering::SeqCst) + 1;
                let log = m.clone();
                std::thread::spawn(move || serve_mcp(peer, n, log));
            } else {
                let log = b.clone();
                std::thread::spawn(move || serve_bncs(peer, address.port(), log, 0));
            }
        }
    });
    (address, bncs_log, mcp_log)
}

#[test]
fn rejected_loopback_login_stays_on_sign_in_without_roster_or_mcp() {
    use super::super::{Frontend, Screen, login};
    use d2r_ui::frontend::login::{LoginEvent, Message};
    use std::io::ErrorKind;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut stage = login::bare_login(&address.to_string());
    stage.form.account.set_text("loopacc");
    stage.form.set_password("loopback-only");
    assert!(!stage.event(LoginEvent::LogIn));
    assert!(stage.busy());
    let mut front = Frontend { login: Some(stage), ..Frontend::default() };
    let mut worker = login::take_worker(&mut front).expect("one sign-in worker");
    let limit = Duration::from_secs(10);
    let start = std::time::Instant::now();
    // Wait for the single connection from LogIn. Never start another attempt.
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, from)) if from.ip().is_loopback() => break stream,
            Err(e) if e.kind() == ErrorKind::WouldBlock && start.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(5));
            }
            _ => panic!("missing local sign-in connection"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream.set_read_timeout(Some(limit)).unwrap();
    stream.set_write_timeout(Some(limit)).unwrap();
    let mut protocol = [0u8; 1];
    stream.read_exact(&mut protocol).unwrap();
    assert_eq!(protocol, [1]);
    let peer = Peer { stream: stream.into(), buffer: Vec::new(), mcp: false };
    let log = Arc::new(Mutex::new(Vec::new()));
    serve_bncs(peer, address.port(), log.clone(), srv::logon::WRONG_PASSWORD);

    let connecting = worker.replies.recv_timeout(limit).unwrap();
    assert!(matches!(&connecting, Reply::Status(s) if s == &format!("Connecting to {address}")));
    front.reply(connecting);
    let refused = worker.replies.recv_timeout(limit).unwrap();
    assert!(matches!(&refused, Reply::Closed(_, CloseCause::AccountLogon {
        code: srv::logon::WRONG_PASSWORD, ..
    })));
    front.reply(refused);
    assert!(matches!(worker.replies.recv_timeout(limit), Err(RecvTimeoutError::Disconnected)));
    worker.thread.take().unwrap().join().unwrap();
    assert!(matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock));
    let requests = log.lock().unwrap();
    assert_eq!(requests.iter().filter(|s| *s == "LogonResponse2").count(), 1);
    assert!(!requests.iter().any(|s| matches!(s.as_str(), "NewsInfo" | "QueryRealms2" | "LogonRealmEx")));

    let stage = front.login.as_ref().expect("sign-in remains open");
    assert!(!stage.busy());
    assert_eq!(stage.form.message, Some(Message::Error("@strwrongpassword".into())));
    assert!(front.account.is_empty() && front.rows.is_empty() && front.chosen.is_none());
    assert!(front.screen == Screen::Connecting && front.notice.is_none() && !front.exit);
}

#[test]
fn a_pvpgn_realm_that_closes_mcp_during_the_game_returns_to_the_lobby() {
    let (address, bncs_log, mcp_log) = madloop_realm();
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm = Realm::connect(&address.to_string(), "loopacc", "loopback-only".into(), false, ClassicAuth::default(), &rx, &tx).expect("realm logon");
    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose and enter chat").is_none());

    // The channel list (EID_SHOWUSER): the own character is in the chat users; the lobby's member strip lists the
    // other users (the own character is the main figurine, view 0).
    let got: Vec<Reply> = replies.try_iter().collect();
    let users = got.iter().rev().find_map(|r| match r { Reply::Users(u) => Some(u.clone()), _ => None }).expect("a user list");
    assert_eq!(users, [OWN, OTHER], "the channel lists the own character and the other user");
    let members = got.iter().rev().find_map(|r| match r { Reply::Lobby(LobbyReply::Members(m)) => Some(m.clone()), _ => None }).expect("members");
    assert_eq!(members.iter().map(|m| (m.character.as_str(), m.class, m.level)).collect::<Vec<_>>(), [("Pala", Some(3), 40)]);
    let looks = got.iter().rev().find_map(|r| match r { Reply::Looks(l) => Some(l.clone()), _ => None }).expect("looks");
    assert!(looks.iter().any(|l| l.name == "PleaseWork" && l.class == 1 && l.appearance == [0xFF; 11]), "{looks:?}");

    let Reply::Joined(joined) = realm.join_game("madgame", "", ReturnTo::Lobby, None).expect("game join") else { panic!("expected Joined") };
    // In the game: the realm closes MCP. The idle loop keeps the session and notes it.
    let t = std::time::Instant::now();
    while !realm.mcp_dropped {
        realm.idle_pump().expect("an MCP close during the game keeps the session");
        assert!(t.elapsed() < Duration::from_secs(10), "the MCP close was not seen");
    }
    let returned = realm.game_ended(joined.generation, None, &rx, &tx, &mut later).expect("a return reply");
    assert!(matches!(returned, Reply::GameReturned(_)), "{returned:?}");
    assert!(!realm.mcp_dropped);
    drop(realm);

    let bncs = bncs_log.lock().unwrap().clone();
    assert_eq!(bncs.iter().filter(|m| *m == "LogonRealmEx").count(), 2, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "EnterChat").count(), 2, "{bncs:?}");
    assert!(bncs.iter().any(|m| m == "LeaveGame") && bncs.iter().any(|m| m == "NotifyJoin"), "{bncs:?}");
    let mcp = mcp_log.lock().unwrap().clone();
    assert_eq!(mcp, ["1:Startup", "1:CharList2", "1:CharLogon", "1:Motd", "1:JoinGame", "2:Startup", "2:CharLogon", "2:Motd"]);
}

#[test]
fn global_chat_broadcast_flag_styles_lobby_and_in_game_without_spoofing() {
    let (address, bncs_log, _mcp_log) = madloop_realm();
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut later = Vec::new();
    let mut realm = Realm::connect(
        &address.to_string(),
        "loopacc",
        "loopback-only".into(),
        false,
        ClassicAuth::default(),
        &rx,
        &tx,
    )
    .expect("realm logon");
    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("enter lobby").is_none());
    let _ = replies.try_iter().count();

    let pump_chat = |realm: &mut Realm, tx: &Sender<Reply>, replies: &Receiver<Reply>| -> Vec<ChatLine> {
        let mut collected = Vec::new();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while collected.len() < 3 {
            realm.idle_pump().expect("idle pump");
            realm.pending_events(tx);
            for reply in replies.try_iter() {
                if let Reply::Chat(lines) = reply {
                    collected.extend(lines);
                }
            }
            assert!(std::time::Instant::now() < deadline, "timed out waiting for chat events: {collected:?}");
        }
        collected
    };

    assert!(realm.handle(Cmd::Chat("/g lobby hi".into()), &rx, &tx, &mut later).expect("lobby /g").is_none());
    let lobby_lines = pump_chat(&mut realm, &tx, &replies);
    assert_eq!(
        lobby_lines,
        vec![
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFCC66PleaseWork: |c00FFE8C0lobby hi".into()),
            ChatLine::Broadcast("[Global] Fake: spoofed".into()),
            ChatLine::Talk { who: "Spoofer".into(), text: "[Global] Spoofer: talk spoof".into() },
        ]
    );

    let Reply::Joined(_) = realm.join_game("madgame", "", ReturnTo::Lobby, None).expect("join game") else {
        panic!("expected Joined");
    };
    assert_ne!(realm.bncs.state(), BncsState::InChat);

    assert!(realm.handle(Cmd::Chat("/g ingame hi".into()), &rx, &tx, &mut later).expect("in-game /g").is_none());
    let ingame_lines = pump_chat(&mut realm, &tx, &replies);
    assert_eq!(
        ingame_lines,
        vec![
            ChatLine::Broadcast("|c00FFA500[Global] |c00FFCC66PleaseWork: |c00FFE8C0ingame hi".into()),
            ChatLine::Broadcast("[Global] Fake: spoofed".into()),
            ChatLine::Talk { who: "Spoofer".into(), text: "[Global] Spoofer: talk spoof".into() },
        ]
    );

    let wire = crate::realm_link::ToGame::Chat(ingame_lines);
    assert_eq!(crate::realm_link::ToGame::decode(&wire.encode()), Some(wire));

    drop(realm);
    let bncs = bncs_log.lock().unwrap().clone();
    assert!(bncs.iter().any(|m| m == "LeaveChat") && bncs.iter().any(|m| m == "NotifyJoin"), "{bncs:?}");
}

#[test]
fn non_latin1_chat_emits_error_without_disconnecting_realm_session() {
    let (address, bncs_log, _mcp_log) = madloop_realm();
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut later = Vec::new();
    let mut realm = Realm::connect(
        &address.to_string(),
        "loopacc",
        "loopback-only".into(),
        false,
        ClassicAuth::default(),
        &rx,
        &tx,
    )
    .expect("realm logon");
    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("enter lobby").is_none());
    let _ = replies.try_iter().count();

    assert!(realm.handle(Cmd::Chat("/g hi 😀".into()), &rx, &tx, &mut later).expect("invalid chat keeps session").is_none());
    let error_lines: Vec<ChatLine> = replies
        .try_iter()
        .filter_map(|r| match r {
            Reply::Chat(lines) => Some(lines),
            _ => None,
        })
        .flatten()
        .collect();
    assert_eq!(
        error_lines,
        vec![ChatLine::Error("Chat message contains unsupported characters.".into())]
    );
    assert!(!bncs_log.lock().unwrap().iter().any(|m| m == "ChatCommand"));

    assert!(realm.handle(Cmd::Chat("/g still alive".into()), &rx, &tx, &mut later).expect("follow-up chat").is_none());
    let mut received = Vec::new();
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while received.is_empty() {
        realm.idle_pump().expect("session stays connected");
        realm.pending_events(&tx);
        for reply in replies.try_iter() {
            if let Reply::Chat(lines) = reply {
                received.extend(lines);
            }
        }
        assert!(std::time::Instant::now() < deadline, "timed out waiting for follow-up global chat");
    }
    assert_eq!(
        received[0],
        ChatLine::Broadcast("|c00FFA500[Global] |c00FFCC66PleaseWork: |c00FFE8C0still alive".into())
    );
}

/// A Battle.net session that closes during the game still returns a readable close (the window then shows the
/// recovery sign-in instead of ending: `embedded::recover_closed`).
#[test]
fn a_closed_battle_net_session_reads_as_a_lost_connection() {
    let reply = closed(&RealmError::Closed, &Default::default());
    let Reply::Closed(text, cause) = reply else { panic!("expected Closed") };
    assert!(!text.is_empty());
    assert!(matches!(cause, CloseCause::Connection), "{cause:?}");
}

/// Loopback realm that keeps MCP open during games and enforces single active MCP lease +
/// configurable transient `0x80000001` (`UNAVAILABLE`) replies on `SID_LOGONREALMEX`.
fn busy_gateway_realm(
    busy_on_relogon: usize,
) -> (
    std::net::SocketAddr,
    Arc<Mutex<Vec<String>>>,
    Arc<Mutex<Vec<String>>>,
) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let (bncs_log, mcp_log) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (b, m) = (bncs_log.clone(), mcp_log.clone());
    std::thread::spawn(move || {
        let mcp_connections = AtomicUsize::new(0);
        let active_mcp = Arc::new(AtomicUsize::new(0));
        let logon_calls = Arc::new(AtomicUsize::new(0));
        let busy_remaining = Arc::new(AtomicUsize::new(busy_on_relogon));
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { break };
            stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
            let mut protocol = [0u8; 1];
            if stream.read_exact(&mut protocol).is_err() {
                continue;
            }
            let mut peer = Peer { stream: stream.into(), buffer: Vec::new(), mcp: false };
            if !peer.fill() {
                continue;
            }
            peer.mcp = peer.buffer[0] != 0xff;
            if peer.mcp {
                let n = mcp_connections.fetch_add(1, Ordering::SeqCst) + 1;
                let log = m.clone();
                let active = active_mcp.clone();
                active.fetch_add(1, Ordering::SeqCst);
                std::thread::spawn(move || {
                    struct ActiveGuard(Arc<AtomicUsize>);
                    impl Drop for ActiveGuard {
                        fn drop(&mut self) {
                            self.0.fetch_sub(1, Ordering::SeqCst);
                        }
                    }
                    let _guard = ActiveGuard(active);
                    while let Some((id, body)) = peer.next() {
                        let message = McpClient::decode(id, &body).unwrap();
                        log.lock().unwrap().push(format!("{n}:{}", message.name()));
                        match message {
                            McpClient::Startup(_) => peer.send_mcp(msrv::Startup { result: 0 }.into()),
                            McpClient::CharList2(m) => peer.send_mcp(
                                msrv::CharList2 {
                                    requested: m.requested as u16,
                                    total: 1,
                                    characters: vec![msrv::Character2 {
                                        expiration: 0xffff_ffff,
                                        name: "PleaseWork".into(),
                                        statstring: CBytes(new_sorceress_blob()),
                                    }],
                                }
                                .into(),
                            ),
                            McpClient::CharLogon(_) => peer.send_mcp(msrv::CharLogon { result: 0 }.into()),
                            McpClient::JoinGame(m) => {
                                // Keep MCP open during the game, matching d2-gateway.
                                peer.send_mcp(
                                    msrv::JoinGame {
                                        request_id: m.request_id,
                                        game_token: 0x21,
                                        unknown: 0,
                                        game_server_ip: Ipv4([127, 0, 0, 1]),
                                        game_hash: 0x0bad_cafe,
                                        result: 0,
                                    }
                                    .into(),
                                );
                            }
                            _ => {}
                        }
                    }
                });
            } else {
                let log = b.clone();
                let active = active_mcp.clone();
                let calls = logon_calls.clone();
                let busy = busy_remaining.clone();
                std::thread::spawn(move || {
                    while let Some((id, body)) = peer.next() {
                        let message = BncsClient::decode(id, &body).unwrap();
                        log.lock().unwrap().push(message.name().to_string());
                        match message {
                            BncsClient::AuthInfo(_) => peer.send_bncs(
                                srv::AuthInfo {
                                    logon_type: 0,
                                    server_token: 0x5eed_0001,
                                    udp_value: 0,
                                    mpq_filetime: 0,
                                    mpq_filename: "ver-IX86-1.mpq".into(),
                                    value_string: CBytes(CHALLENGE.to_vec()),
                                    signature: Rest(vec![]),
                                }
                                .into(),
                            ),
                            BncsClient::AuthCheck(_) => peer.send_bncs(srv::AuthCheck { result: 0, info: String::new() }.into()),
                            BncsClient::LogonResponse2(_) => peer.send_bncs(srv::LogonResponse2 { status: 0, info: None }.into()),
                            BncsClient::NewsInfo(_) => peer.send_bncs(srv::NewsInfo { entries: vec![], ..Default::default() }.into()),
                            BncsClient::QueryRealms2(_) => peer.send_bncs(
                                srv::QueryRealms2 {
                                    unknown: 0,
                                    realms: vec![srv::Realm { unknown: 1, title: "Local D2".into(), description: "loopback".into() }],
                                }
                                .into(),
                            ),
                            BncsClient::LogonRealmEx(m) => {
                                let call = calls.fetch_add(1, Ordering::SeqCst);
                                let still_mcp_active = active.load(Ordering::SeqCst) > 0;
                                let still_busy = call > 0
                                    && busy
                                        .try_update(Ordering::SeqCst, Ordering::SeqCst, |v| v.checked_sub(1))
                                        .is_ok();
                                if still_mcp_active || still_busy {
                                    peer.send_bncs(
                                        srv::LogonRealmEx {
                                            mcp_cookie: m.client_token,
                                            mcp_status: srv::realm_logon::UNAVAILABLE,
                                            ticket: None,
                                        }
                                        .into(),
                                    );
                                } else {
                                    peer.send_bncs(
                                        srv::LogonRealmEx {
                                            mcp_cookie: m.client_token,
                                            mcp_status: 0,
                                            ticket: Some(srv::RealmTicket {
                                                chunk1: [42, 0],
                                                ip_address: Ipv4([127, 0, 0, 1]),
                                                port: PortBe(address.port()),
                                                port_padding: 0,
                                                chunk2: [0; 12],
                                                unique_name: "loopacc".into(),
                                            }),
                                        }
                                        .into(),
                                    );
                                }
                            }
                            BncsClient::Ping(p) => peer.send_bncs(srv::Ping { cookie: p.cookie }.into()),
                            _ => {}
                        }
                    }
                });
            }
        }
    });
    (address, bncs_log, mcp_log)
}

#[test]
fn return_to_select_closes_old_mcp_and_retries_transient_realm_unavailable() {
    let (address, bncs_log, mcp_log) = busy_gateway_realm(2);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut later = Vec::new();
    let mut realm = Realm::connect(
        &address.to_string(),
        "loopacc",
        "loopback-only".into(),
        false,
        ClassicAuth::default(),
        &rx,
        &tx,
    )
    .expect("initial realm logon");
    let _ = realm.characters().expect("initial character list");
    realm.mcp_mut().unwrap().char_logon("PleaseWork").expect("char logon");
    realm.chosen = Some(("PleaseWork".into(), 1));
    let Reply::Joined(joined) = realm
        .join_game("private-game", "pw", ReturnTo::CharacterSelect, None)
        .expect("private join")
    else {
        panic!("expected Joined");
    };

    // MCP connection 1 is still open and the gateway refuses two SID_LOGONREALMEX calls with
    // 0x80000001 (UNAVAILABLE) while departure commits. Return must close MCP 1, retry, and succeed.
    let returned = realm
        .game_ended(joined.generation, None, &rx, &tx, &mut later)
        .expect("return reply");
    assert!(
        matches!(returned, Reply::GameReturned(ReturnedGame { rows: Some(ref rows), .. }) if rows.len() == 1),
        "{returned:?}"
    );
    assert!(!realm.mcp_dropped && realm.mcp.is_some());
    drop(realm);

    let bncs = bncs_log.lock().unwrap().clone();
    let relogon_attempts = bncs.iter().filter(|m| *m == "LogonRealmEx").count();
    assert!(relogon_attempts >= 4, "expected initial logon + retries, got {bncs:?}");
    let mcp = mcp_log.lock().unwrap().clone();
    assert!(mcp.contains(&"2:Startup".to_string()) && mcp.contains(&"2:CharList2".to_string()), "{mcp:?}");
}

#[test]
fn return_to_select_fails_cleanly_when_realm_stays_unavailable() {
    let (address, bncs_log, _mcp_log) = busy_gateway_realm(usize::MAX);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut later = Vec::new();
    let mut realm = Realm::connect(
        &address.to_string(),
        "loopacc",
        "loopback-only".into(),
        false,
        ClassicAuth::default(),
        &rx,
        &tx,
    )
    .expect("initial realm logon");
    let _ = realm.characters().expect("initial character list");

    let started = std::time::Instant::now();
    let err = realm
        .relogon_realm_with(&rx, &mut later, Duration::from_millis(120), Duration::from_millis(25))
        .unwrap_err();
    assert!(
        matches!(
            err,
            RealmError::Refused {
                step: "realm logon",
                code: srv::realm_logon::UNAVAILABLE,
                info: None
            }
        ),
        "{err:?}"
    );
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(realm.mcp.is_none() && realm.mcp_dropped);
    drop(realm);

    let bncs = bncs_log.lock().unwrap().clone();
    let relogon_attempts = bncs.iter().filter(|m| *m == "LogonRealmEx").count();
    assert!(relogon_attempts >= 3, "expected bounded retries on loopback, got {bncs:?}");
}

// Exercise the PvPGN fixture entirely in memory. Keep the legacy reply independent
// of the server encoder so a changed field layout cannot round-trip unnoticed.
mod gateway_pvpgn {
    use super::*;
    use d2_bnet::session::CharacterAct;

    fn list(names: &[&str]) -> Vec<u8> {
        let n = u8::try_from(names.len()).unwrap();
        let mut body = vec![16, 0, n, 0, 0, 0, n, 0];
        for name in names {
            body.extend([0xff; 4]);
            body.extend_from_slice(name.as_bytes());
            body.push(0);
            body.extend(new_sorceress_blob());
            body.push(0);
        }
        mcp_frame(0x19, &body).unwrap()
    }

    fn roster(bytes: &[u8]) -> Vec<Character> {
        let frame = split_mcp(bytes).unwrap().unwrap();
        assert_eq!((frame.id, frame.size), (0x19, bytes.len()));
        let McpServer::CharList2(reply) = McpServer::decode(frame.id, frame.body).unwrap() else {
            panic!("expected MCP_CHARLIST2");
        };
        assert_eq!(u32::from(reply.requested), LIST_CAPACITY);
        assert_eq!(reply.total as usize, reply.characters.len());
        reply.characters.into_iter().map(|c| Character {
            summary: d2_bnet::statstring::parse_character(&c.statstring.0),
            name: c.name,
            expiration: c.expiration,
            statstring: c.statstring.0,
        }).collect()
    }

    fn snapshot(body: &[u8]) -> RealmResult<Vec<CharacterAct>> {
        let McpServer::CharacterActs(reply) = McpServer::decode(0xe2, body)? else {
            panic!("expected CharacterActs");
        };
        Ok(reply.characters)
    }

    fn request(message: McpClient) -> Vec<u8> {
        mcp_frame(message.id(), &message.encode_body().unwrap()).unwrap()
    }

    fn cache() -> RosterActs {
        RosterActs::new("Fixture".into(), SocketAddr::from(([127, 0, 0, 1], 6112)))
    }

    #[test]
    fn native_expansion_warlock_survives_the_list_and_both_play_routes() {
        use crate::realm_ui::{CreateEvent, Frontend, LobbyEvent, Screen, SelectEvent, TAB_JOIN};
        use d2_bnet::statstring::{CharacterSummary, FLAG_EXPANSION, encode_character_d2r};

        let hero = CharacterSummary { class: 7, level: 1, flags: FLAG_EXPANSION, ..Default::default() };
        let statstring = encode_character_d2r(&hero, 1).unwrap();
        assert_eq!(statstring.0[13], 8);
        let reply: McpServer = msrv::CharList2 {
            requested: LIST_CAPACITY as u16,
            total: 1,
            characters: vec![msrv::Character2 { expiration: 0, name: "Ash".into(), statstring }],
        }.into();
        let rows = roster(&mcp_frame(reply.id(), &reply.encode_body().unwrap()).unwrap());
        let selected = row(&rows[0]);
        assert_eq!((selected.class, selected.level, selected.expansion), (7, 1, true));
        assert!(!selected.dead && !selected.hardcore && !selected.ladder);
        let (identity, difficulty, _) = private_play_choice(&rows, "ash", 0).unwrap();
        assert_eq!(identity, ("Ash".into(), 7));
        assert_eq!(difficulty, mc::difficulty::NORMAL);
        assert!(private_play_choice(&rows, "Ash", 1).is_err());

        let mut front = Frontend::default();
        front.reply(Reply::Characters(Vec::new()));
        front.on_select(SelectEvent::Create);
        let request = NewCharacter { name: "ash".into(), class: 7, expansion: true, hardcore: false, ladder: false, rotw: false };
        front.on_create(CreateEvent::Create(request.clone()));
        assert!(matches!(front.outbox.pop(), Some(Cmd::CreateCharacter(c)) if c == request));
        front.reply(Reply::Characters(vec![(selected, max_difficulty(&rows[0]))]));
        assert_eq!((front.screen, front.select.selected), (Screen::Select, Some(0)));
        assert_eq!(front.select_stage_input(), Some(("Ash", None)));
        front.on_select(SelectEvent::Lobby(0));
        assert!(matches!(front.outbox.pop(), Some(Cmd::ChooseCharacter(name)) if name == "Ash"));
        front.reply(Reply::CharacterChosen);
        assert_eq!((front.screen, front.lobby.tab), (Screen::Lobby, TAB_JOIN));
        assert!(matches!(front.outbox.pop(), Some(Cmd::ListGames)));
        front.lobby.tab = crate::realm_ui::TAB_CREATE;
        front.lobby.game_name.set_text("Camp");
        let game = front.lobby.create_request().unwrap();
        front.on_lobby(LobbyEvent::Create(game));
        assert!(matches!(front.outbox.pop(), Some(Cmd::CreateGame(g)) if g.name == "Camp" && g.difficulty == 0));
        front.reply(Reply::CreateCancelled);
        front.lobby.tab = TAB_JOIN;
        front.on_lobby(LobbyEvent::Join { name: "Camp".into(), password: String::new() });
        assert!(matches!(front.outbox.pop(), Some(Cmd::JoinGame { name, .. }) if name == "Camp"));
        assert_eq!(front.rows[front.chosen.unwrap()].0.class, 7);
    }

    #[test]
    fn only_opt_in_appends_a_separate_request_to_the_classic_list() {
        let rows = roster(&list(&["Hero"]));
        let hero = &rows[0];
        assert_eq!((hero.expiration, &hero.statstring), (u32::MAX, &new_sorceress_blob()));
        let original = row(hero);
        assert!(original.ladder && original.expansion);
        assert_eq!((original.class, original.level, max_difficulty(hero)), (1, 1, 0));
        let mut acts = cache();
        let default_gateway = crate::ruleset::rust_gateway();
        assert!(!default_gateway);
        let mut nonce = 0u32;
        for (enabled, saved) in [(default_gateway, None), (true, Some(4)), (true, Some(0)), (default_gateway, None)] {
            let mut sent = request(mc::CharList2 { requested: LIST_CAPACITY }.into());
            acts.refresh(&rows, enabled, || {
                nonce += 1;
                sent.extend(request(mc::CharacterActs { version: mc::CHARACTER_ACTS_VERSION, nonce }.into()));
                let mut reply = vec![1];
                reply.extend(nonce.to_le_bytes());
                reply.extend_from_slice(b"\x01Hero\0");
                reply.push(saved.unwrap_or(4));
                snapshot(&reply)
            }).unwrap();
            let expected: &[u8] = match saved {
                None => b"\x07\0\x19\x10\0\0\0",
                Some(4) => b"\x07\0\x19\x10\0\0\0\x08\0\xe2\x01\x01\0\0\0",
                Some(0) => b"\x07\0\x19\x10\0\0\0\x08\0\xe2\x01\x02\0\0\0",
                _ => unreachable!(),
            };
            assert_eq!(sent, expected);
            assert_eq!(acts.get("Hero", 1), saved.and_then(ConfirmedAct::from_world_index));
            assert_eq!(row(hero), original);
            assert_eq!(max_difficulty(hero), 0);
        }
    }

    #[test]
    fn legacy_reader_stops_before_a_partial_or_coalesced_extension() {
        let legacy = list(&["Hero"]);
        let extra = b"\x0f\0\xe2\x01\x01\0\0\0\x01Hero\0\x04";
        for bytes in [legacy.as_slice(), &extra[..]] {
            let frame = split_mcp(bytes).unwrap().unwrap();
            assert_eq!(frame.size, bytes.len());
            for end in 0..bytes.len() {
                assert!(split_mcp(&bytes[..end]).unwrap().is_none());
                // A short body in a complete frame is malformed, not a pending read.
                if end >= 3 {
                    assert!(McpServer::decode(frame.id, &bytes[3..end]).is_err());
                }
            }
        }
        // A missing statstring terminator cannot borrow a zero from the next header.
        let mut broken = mcp_frame(0x19, &legacy[3..legacy.len() - 1]).unwrap();
        broken.extend_from_slice(extra);
        let first = split_mcp(&broken).unwrap().unwrap();
        assert!(McpServer::decode(first.id, first.body).is_err());
        assert_eq!(&broken[first.size..], extra);
        for end in 0..=extra.len() {
            let combined = [legacy.as_slice(), &extra[..end]].concat();
            let first = split_mcp(&combined).unwrap().unwrap();
            assert_eq!(first.size, legacy.len());
            assert_eq!(roster(&combined[..first.size]), roster(&legacy));
            let next = split_mcp(&combined[first.size..]).unwrap();
            assert_eq!(next.is_some(), end == extra.len());
            if let Some(frame) = next {
                assert_eq!(frame.id, 0xe2);
                assert_eq!(snapshot(frame.body).unwrap(), [CharacterAct { name: "Hero".into(), act: Some(4) }]);
            }
        }
    }

    #[test]
    fn ambiguous_or_missing_rows_clear_saved_acts_without_losing_a_matched_observation() {
        let rows = roster(&list(&["Hero", "Side"]));
        let ambiguous = roster(&list(&["Hero", "hERO", "Side"]));
        let initial = b"\x01\x01\0\0\0\x02Hero\0\x04Side\0\x02";
        for (middle, body) in [
            (&ambiguous, &b"\x01\x02\0\0\0\x01Hero\0\x01"[..]),
            (&rows, b"\x01\x02\0\0\0\x01Else\0\x01"),
            (&rows, b"\x01\x02\0\0\0\x01Hero\0\xff"),
        ] {
            let mut acts = cache();
            acts.remember("Side", 1, ConfirmedAct::from_world_index(2).unwrap());
            acts.refresh(&rows, true, || snapshot(initial)).unwrap();
            assert_eq!(acts.get("Hero", 1), ConfirmedAct::from_world_index(4));
            acts.refresh(middle, true, || snapshot(body)).unwrap();
            assert_eq!(acts.get("Hero", 1), None);
            assert_eq!(acts.get("Side", 1), ConfirmedAct::from_world_index(2));
            acts.refresh(&rows, true, || snapshot(b"\x01\x03\0\0\0\x02SIDE\0\x03hero\0\0")).unwrap();
            assert_eq!(acts.get("Hero", 1), ConfirmedAct::from_world_index(0));
            assert_eq!(acts.get("Side", 1), ConfirmedAct::from_world_index(3));
        }
    }

    #[test]
    fn malformed_second_record_cannot_publish_the_first_or_keep_an_old_snapshot() {
        let rows = roster(&list(&["Hero", "Side"]));
        for body in [
            &b"\x01\x02\0\0\0\x02Hero\0\x03Side\0"[..],
            b"\x01\x02\0\0\0\x02Hero\0\x03heRO\0\x02",
        ] {
            let mut acts = cache();
            acts.refresh(&rows, true, || snapshot(b"\x01\x01\0\0\0\x01Hero\0\x04")).unwrap();
            assert_eq!(acts.get("Hero", 1), ConfirmedAct::from_world_index(4));
            let error = acts.refresh(&rows, true, || snapshot(body)).unwrap_err();
            assert!(matches!(error, RealmError::Wire(_)));
            assert_eq!(acts.get("Hero", 1), None);
        }
    }
}
