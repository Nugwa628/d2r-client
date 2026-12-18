//! tcpip-ui: live tests against the real d2-server binary (`serve-control`, the client's warm server). Ignored by default; run with
//! `D2R_TCPIP_LIVE_SERVER=<d2-server.exe>` (and the installed D2R data: `D2R_TCPIP_LIVE_DATA_DIR`, else
//! `D2R_GAME_FILES`, else the default install folder) and `--ignored`.
//!
//! - [`live_private_play_hosts_uploads_writes_back_and_stops`]: the worker's private Play end to end, twice on the one
//!   warm server (the second host skips preload). The worker hosts the game on its warm server and hands over the
//!   ticket; the test plays the window's part with the same calls (`open_game::take`,
//!   `Session::connect_open`, `observe`, the leave and `drain_after_leave`), then sends `GameEnded`. The leave save
//!   must be written over the local file (with a `.bak`), and the one-seat game must be gone (its port closed).
//! - [`live_departure_reaches_the_remaining_player`]: two players in one hosted game; the second leaves. The first must
//!   get the 0x5C of the leaver, then the 0x5A type 3 event; the client world drops the leaver from its roster and
//!   the event text reports the departure. The leaver writes its final save and receives 0x06.
//!   The host then issues `stop-host` with the first player
//!   still in the game. Expect 0xB0, the save and 0x06 in order, followed by save writeback.
//!   Server events identify both players and their saves. The process stays warm until `shutdown`
//!   returns `bye` and exits with status 0.
//! - [`live_warm_server_hosts_five_games_in_a_row`]: five host and stop-host cycles on one process.
//!
//! The saves are built here (level-1 expansion softcore v96, Act I Normal, no items: the layout of the d2-server test
//! `tests/tcpip_host.rs` `character_save`); the tests read no loose files.

use std::io;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use d2_gs::d2gs::{Command, GameLogon, Session, WorldEvent};
use d2_gs::d2gs_events::GameEvent;
use d2_gs::d2gs_messages::ServerMessage;
use d2_gs::movement::MoveCommand;
use d2_gs::open_game::OPEN_GAME_ID;
use d2_gs::party_roster::RosterPacket;

use super::*;
use crate::open_game;
use crate::wire::event_text::{self, EventFacts};
use crate::wire::strings::ClassicStrings;

const LOAD: Duration = Duration::from_secs(120);
const PING_EVERY: Duration = Duration::from_millis(500);

fn live_config() -> ServerConfig {
    let exe = std::env::var_os("D2R_TCPIP_LIVE_SERVER").expect("set D2R_TCPIP_LIVE_SERVER to d2-server.exe");
    let data_dir = std::env::var_os("D2R_TCPIP_LIVE_DATA_DIR")
        .or_else(|| std::env::var_os("D2R_GAME_FILES"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Diablo II Resurrected"));
    ServerConfig { exe: exe.into(), data: "d2r".into(), data_dir, ready_timeout: LOAD, realm_proof_tls: super::server::HostProofTls::Disabled }
}

/// A level-1 expansion softcore v96 character in Act I of Normal, with no items.
pub(super) fn v96_save(name: &str, class: u8) -> Vec<u8> {
    const STATS_OFFSET: usize = 765;
    const SKILL_COUNT: usize = 30;
    const LEVEL: u8 = 1;
    let mut b = vec![0u8; STATS_OFFSET];
    b[335..345].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
    b[633..641].copy_from_slice(b"WS\x01\0\0\0\x50\0");
    for o in [641, 665, 689] {
        b[o..o + 2].copy_from_slice(&0x0102u16.to_le_bytes());
    }
    b[713..717].copy_from_slice(&[0x01, 0x77, 0x34, 0x00]);
    // The server rewrites the roster header from STAT_LEVEL on leave. The gf block packs
    // the 9-bit stat id (12) and its 7-bit value before the 9-bit end id (0x1ff).
    b.extend_from_slice(b"gf");
    b.extend_from_slice(&(12 | (u16::from(LEVEL) << 9)).to_le_bytes());
    b.extend_from_slice(b"\xff\x01");
    b.extend_from_slice(b"if");
    b.extend_from_slice(&[0; SKILL_COUNT]);
    b.extend_from_slice(b"JM\0\0JM\0\0jfkf\0");
    b[0..4].copy_from_slice(&[0x55, 0xaa, 0x55, 0xaa]);
    b[4..8].copy_from_slice(&96u32.to_le_bytes());
    b[20..20 + name.len()].copy_from_slice(name.as_bytes());
    b[36] = 0x20;
    b[40] = class;
    b[0x2a] = SKILL_COUNT as u8;
    b[0x2b] = LEVEL;
    b[0x30..0x34].copy_from_slice(&946_684_800u32.to_le_bytes());
    b[0xa8] = 0x80;
    let size = b.len() as u32;
    b[8..12].copy_from_slice(&size.to_le_bytes());
    let mut sum = 0u32;
    for (i, &x) in b.iter().enumerate() {
        let x = if (12..16).contains(&i) { 0 } else { x };
        sum = sum.rotate_left(1).wrapping_add(x as u32);
    }
    b[12..16].copy_from_slice(&sum.to_le_bytes());
    b
}

#[test]
fn v96_fixture_saves_the_roster_level_in_character_stats() {
    let save = v96_save("Livehero", 3);
    assert_eq!(save[0x2b], 1);
    assert_eq!(&save[765..773], b"gf\x0c\x02\xff\x01if", "level 1 followed by the stat terminator and skills");
}

fn saved_name(save: &[u8]) -> String {
    let n = &save[20..36];
    String::from_utf8_lossy(&n[..n.iter().position(|&c| c == 0).unwrap_or(16)]).into_owned()
}

/// One joined player, driven like the network thread: pings and reads with a short timeout.
struct Player {
    name: String,
    session: Session,
    raw: Vec<u8>,
    start: Instant,
    pinged: Instant,
    closed: bool,
}

impl Player {
    fn join(address: SocketAddrV4, name: &str, class: u8, save: &[u8]) -> io::Result<Self> {
        let logon = GameLogon { game_hash: 0, game_token: OPEN_GAME_ID, character_class: class, locale: 0, character_name: name };
        let proof_cfg = crate::realm_proof::active_tcpip_config();
        let session = crate::realm_proof::connect_open_classic(
            SocketAddr::V4(address),
            &logon,
            save,
            LOAD,
            proof_cfg.as_deref(),
        )?;
        session.set_read_timeout(Duration::from_millis(100))?;
        let now = Instant::now();
        Ok(Self { name: name.into(), session, raw: Vec::new(), start: now, pinged: now - PING_EVERY, closed: false })
    }

    /// One step: a ping when due, then one frame (None on the read timeout or after the end).
    fn poll(&mut self) -> Option<(WorldEvent, Vec<u8>)> {
        if self.closed {
            return None;
        }
        if self.pinged.elapsed() >= PING_EVERY {
            self.pinged = Instant::now();
            let tick = self.start.elapsed().as_millis() as u32;
            if let Err(e) = self.session.send_move(&MoveCommand::Ping { tick, delay: 0 }) {
                eprintln!("{}: ping failed: {e}", self.name);
                self.closed = true;
                return None;
            }
        }
        match self.session.next_world_frame(&mut self.raw) {
            Ok(Some(event)) => Some((event, self.raw.clone())),
            Ok(None) => {
                self.closed = true;
                None
            }
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => None,
            Err(e) => {
                eprintln!("{}: connection ended: {e}", self.name);
                self.closed = true;
                None
            }
        }
    }
}

/// Whether `event` puts the player `name` in the world (its own assignment or a roster join).
fn names(event: &WorldEvent, name: &str) -> Option<u32> {
    match event {
        WorldEvent::PlayerAssigned { id, name: n, .. } if trimmed(n) == name.as_bytes() => Some(*id),
        WorldEvent::Roster(RosterPacket::Join(j)) if trimmed(&j.name) == name.as_bytes() => Some(j.player),
        _ => None,
    }
}

fn trimmed(n: &[u8]) -> &[u8] {
    &n[..n.iter().position(|&c| c == 0).unwrap_or(n.len())]
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("tcpip-ui-live-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn port_closed(port: u16) -> bool {
    TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, port)), Duration::from_millis(500)).is_err()
}

fn file(path: &Path) -> Vec<u8> {
    std::fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
#[ignore = "live: needs D2R_TCPIP_LIVE_SERVER (d2-server.exe) and the installed D2R data"]
fn live_private_play_hosts_uploads_writes_back_and_stops() {
    let config = live_config();
    let dir = temp_dir("private");
    let name = "Livehero";
    let save_path = dir.join(format!("{name}.d2s"));
    std::fs::write(&save_path, v96_save(name, 3)).unwrap();
    let w = Worker::tcpip(config, Saves::In(vec![dir.clone()]));
    assert!(matches!(w.replies.recv_timeout(Duration::from_secs(5)), Ok(Reply::Looks(_))));
    match w.replies.recv_timeout(Duration::from_secs(5)) {
        Ok(Reply::Characters(rows)) => assert!(rows.iter().any(|(r, _)| r.name == name), "the roster lists {name}"),
        other => panic!("the roster: {other:?}"),
    }

    // two rounds on the one warm server: the second Play needs no data load
    let mut host_times = Vec::new();
    for round in 1..=2 {
        // the upload is the local file as it is now (round 2: the save the server returned in round 1)
        let original = file(&save_path);
        let started = Instant::now();
        w.send(Cmd::HostTcpip { character: name.into(), difficulty: 0, public: false, port: 4000, terror_zones: false });
        let joined = loop {
            match w.replies.recv_timeout(LOAD + Duration::from_secs(10)) {
                Ok(Reply::Joined(j)) => break j,
                Ok(Reply::Error(e)) => panic!("host refused: {e}"),
                Ok(Reply::Status(s)) if round == 2 => assert!(!s.contains("loading its data"), "unexpected second preload: {s}"),
                Ok(_) => {}
                Err(e) => panic!("no ticket: {e}"),
            }
        };
        let ticket = &joined.ticket;
        let host_time = started.elapsed();
        host_times.push(host_time);
        eprintln!("live: round {round}: server listening, ticket {}:{} after {host_time:?}", ticket.address, ticket.port);
        assert_eq!(ticket.address, Ipv4Addr::LOCALHOST, "private Play joins on loopback");
        assert_eq!(ticket.game_token, OPEN_GAME_ID);

        // the window's part (attached_network): take the open game, join with the upload, read the frames
        let game = open_game::take(ticket.address, ticket.port, name).expect("the worker offered the open game");
        assert_eq!(game.save.as_slice(), original.as_slice(), "the upload is the local file");
        let mut p = Player::join(SocketAddrV4::new(ticket.address, ticket.port), name, 3, &game.save).expect("join");
        eprintln!("live: joined after {:?}", started.elapsed());
        let deadline = Instant::now() + LOAD;
        let mut me = None;
        while me.is_none() {
            assert!(Instant::now() < deadline && !p.closed, "{name} never appeared in the world");
            if let Some((event, raw)) = p.poll() {
                open_game::observe(&raw);
                me = names(&event, name);
            }
        }
        eprintln!("live: in the world as unit {} after {:?}", me.unwrap(), started.elapsed());
        let play_until = Instant::now() + Duration::from_secs(3);
        while Instant::now() < play_until {
            if let Some((_, raw)) = p.poll() {
                open_game::observe(&raw);
            }
        }
        p.session.send(Command::Leave).expect("leave");
        open_game::drain_after_leave(&mut p.session, &mut p.raw);
        drop(p);
        w.send(Cmd::GameEnded { generation: joined.generation, confirmed_act: None });
        let mut errors = Vec::new();
        let returned = loop {
            match w.replies.recv_timeout(Duration::from_secs(60)) {
                Ok(Reply::GameReturned(r)) => break r,
                Ok(Reply::Error(e)) => errors.push(e),
                Ok(_) => {}
                Err(e) => panic!("the game did not return: {e}"),
            }
        };
        while let Ok(reply) = w.replies.recv_timeout(Duration::from_secs(1)) {
            if let Reply::Error(e) = reply {
                errors.push(e);
            }
        }
        eprintln!("live: game returned after {:?}", started.elapsed());
        assert!(errors.is_empty(), "notices after the game: {errors:?}");
        let written = file(&save_path);
        assert_eq!(&written[4..8], &96u32.to_le_bytes(), "the written save is a v96 save");
        assert_eq!(saved_name(&written), name);
        assert_eq!(written[0x2b], 1, "round {round}: {name} retained level 1 on leave");
        assert!(returned.rows.iter().flatten().any(|(r, _)| r.name == name && r.level == 1), "the fresh roster lists {name} at level 1");
        let backup = open_game::sibling(&save_path, "bak");
        assert!(backup.exists(), "a backup of the replaced file");
        let report = game.sink.report();
        assert!(report.after_leave >= 1, "the leave save was written: {report:?}");
        if report.written == 1 {
            assert_eq!(file(&backup), original, "the sole write backed up the upload");
        }
        assert!(!open_game::sibling(&save_path, "tmp").exists(), "no temp file left");
        assert!(port_closed(ticket.port), "the one-seat game is gone after the game (host-ended: the address is free)");
        eprintln!("live: wrote {} bytes back (uploaded {}); files {:?}", written.len(), original.len(),
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name()).collect::<Vec<_>>());
    }
    eprintln!("live: host to ticket per round {host_times:?}");
    drop(w);
    std::fs::remove_dir_all(&dir).unwrap();
}

/// The facts the event text needs: the roster of the remaining player's world.
struct Facts<'a>(&'a crate::world::ClientWorld, &'a str);

impl EventFacts for Facts<'_> {
    fn local_name(&self) -> Option<String> {
        Some(self.1.into())
    }
    fn roster_name(&self, player: u32) -> Option<String> {
        self.0.party.member(player).map(|m| m.name)
    }
    fn squelched(&self, _: u32) -> bool {
        false
    }
    fn monster_name(&self, _: u32) -> Option<String> {
        None
    }
    fn superunique_name(&self, _: u16) -> Option<String> {
        None
    }
}

#[test]
#[ignore = "live: needs D2R_TCPIP_LIVE_SERVER (d2-server.exe) and the installed D2R data"]
fn live_departure_reaches_the_remaining_player() {
    paired_departure(false, None);
}

#[test]
#[ignore = "isolated loopback only, requires D2R_TCPIP_LIVE_SERVER and installed D2R data"]
fn live_party_confirmed_by_both_players_before_departure() {
    paired_departure(true, None);
}

#[test]
#[ignore = "requires a supervised disposable two-seat classic loopback game"]
fn live_party_on_disposable_loopback_before_departure() {
    paired_departure(true, Some(disposable_party_address()));
}

#[test]
#[ignore = "requires a supervised disposable two-seat classic loopback game"]
fn live_party_leave_on_disposable_loopback_before_departure() {
    paired_departure_case(true, Some(disposable_party_address()), true);
}

fn disposable_party_address() -> SocketAddrV4 {
    assert_eq!(std::env::var("D2R_TCPIP_LIVE_PARTY").as_deref(), Ok("disposable"));
    for key in ["D2R_TCPIP_LIVE_SERVER", "D2R_TCPIP_LIVE_DATA_DIR"] {
        assert!(std::env::var_os(key).is_none(), "unset {key} for a separately supervised game");
    }
    assert!(!crate::ruleset::rust_gateway());
    let address: SocketAddrV4 = std::env::var("D2R_TCPIP_LIVE_PARTY_ADDR").expect("missing loopback address")
        .parse().expect("expected 127.0.0.1:port");
    assert_eq!(*address.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(address.port(), 0);
    address
}

fn leave_frame(player: &mut Player, sink: &open_game::SaveSink, deadline: Instant) -> bool {
    assert!(Instant::now() < deadline, "{} timed out before 0x06: {:?}", player.name, sink.report());
    match player.session.next_world_frame(&mut player.raw) {
        Ok(Some(_)) => {
            sink.frame(&player.raw);
            player.raw.as_slice() == [open_game::GAME_EXIT]
        }
        Ok(None) => panic!("{} EOF before 0x06: {:?}", player.name, sink.report()),
        Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::Interrupted) => false,
        Err(e) => panic!("{} drain failed: {e}", player.name),
    }
}

fn paired_departure(check_party: bool, external: Option<SocketAddrV4>) {
    paired_departure_case(check_party, external, false);
}

// Called only after both clients have confirmed the same party for two seconds.
// The party request must not be satisfied by the later game departure or a missing row.
fn leave_party_before_departure(
    alpha: &mut Player,
    world: &mut crate::world::ClientWorld,
    beta: &mut Player,
    guest: &mut crate::world::ClientWorld,
    beta_sink: &open_game::SaveSink,
) {
    use d2_gs::party_roster::{PartyRefusal, PartyRequests, PartyState};

    let a = world.party.local().unwrap();
    let b = guest.party.local().unwrap();
    assert_ne!(a, b);
    let mut requests = PartyRequests::new();
    let command = requests.request_leave(&guest.party).expect("Beta can leave the confirmed party");
    beta.session.send_party(&command).expect("Beta leaves the party, staying in game");
    requests.written(beta.start.elapsed().as_millis() as u64);
    assert_eq!(requests.pending(&guest.party), Some(command));

    let deadline = Instant::now() + Duration::from_secs(30);
    let mut stable_until = None;
    loop {
        let mut reset = true;
        for (reader, roster, local, peer) in [
            (&mut *alpha, &mut *world, a, b),
            (&mut *beta, &mut *guest, b, a),
        ] {
            if let Some((event, raw)) = reader.poll() {
                if local == b {
                    beta_sink.frame(&raw);
                }
                assert!(!matches!(&event, WorldEvent::Roster(RosterPacket::Left { .. })
                    | WorldEvent::UnloadComplete | WorldEvent::Message(ServerMessage::GameExitSuccessful(_))),
                    "game departure before party reset");
                roster.apply(&event);
            }
            assert!(!reader.closed, "{} disconnected during party leave", reader.name);
            assert_eq!(reader.session.dropped_frames(), 0);
            assert_eq!(roster.player_id, Some(local));
            assert_eq!(roster.party.local(), Some(local));
            let me = roster.party.member(local).expect("local roster row disappeared");
            let other = roster.party.member(peer).expect("peer roster row disappeared");
            reset &= me.party().is_none() && other.party().is_none()
                && other.party_state.map(PartyState::from_raw) == Some(PartyState::CanInvite);
        }
        let now = Instant::now();
        assert!(now < deadline, "party reset timed out: Alpha {:?}, Beta {:?}",
            world.party.member(b).map(|m| (m.party(), m.party_state)),
            guest.party.member(a).map(|m| (m.party(), m.party_state)));
        if !reset {
            assert!(stable_until.is_none(), "party reset reversed before game departure");
            continue;
        }
        assert_eq!(requests.pending(&guest.party), None);
        if now >= *stable_until.get_or_insert(now + Duration::from_secs(2)) {
            break;
        }
    }
    for roster in [&world.party, &guest.party] {
        assert_eq!(PartyRequests::new().request_leave(roster), Err(PartyRefusal::NoSharedParty));
    }
    eprintln!("live: both confirmed party reset before departure");
}

fn paired_departure_case(check_party: bool, external: Option<SocketAddrV4>, leave_party: bool) {
    assert!(!leave_party || (check_party && external.is_some()));
    if check_party {
        assert!(!crate::ruleset::d2r() && !crate::ruleset::shared_stash());
        assert!(PathBuf::from(std::env::var_os("D2R_GAME_FILES").expect("missing D2R_GAME_FILES")).is_absolute());
    }
    // Match classic realm startup before the world captures its state widths, without UI prewarm.
    crate::realm_ui::prepare_classic_itemstatcost();
    d2r_assets::gamefiles::require();
    let mut world = crate::world::ClientWorld::new("Alpha");
    assert_eq!(world.resistance.send_width(172).map(|w| w.bits), Some(2), "classic alignment send width");

    let mut control = None;
    let address = if let Some(address) = external {
        assert!(check_party);
        address
    } else {
        let config = live_config();
        if check_party {
            assert!(config.exe.is_absolute() && config.data_dir.is_absolute());
        }
        let mut warm = Warm::new(Spawner(config), LOAD);
        warm.start();
        let spec = HostSpec {
            bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            seats: if check_party { 2 } else { 8 },
            game: GameSpec { name: "Livemp".into(), difficulty: 0, hardcore: false, classic: false, edition: None, native_creator: None },
        };
        let hosted = warm.host(&spec, &mut |w| eprintln!("live: {w:?}")).unwrap_or_else(|e| panic!("host: {}", e.message()));
        eprintln!("live: {hosted:?} (ready {:?})", warm.ready_info());
        let address: SocketAddrV4 = hosted.addr.parse().expect("an IPv4 listening address");
        control = Some((warm, hosted));
        address
    };
    assert_eq!(*address.ip(), Ipv4Addr::LOCALHOST);

    assert_ne!(address.port(), 0);
    let mut alpha = Player::join(address, "Alpha", 1, &v96_save("Alpha", 1)).expect("Alpha joins");
    if external.is_some() {
        assert!(alpha.session.flags.expansion && alpha.session.flags.difficulty == 0);
    }
    let mut alpha_id = None;
    let deadline = Instant::now() + LOAD;
    while alpha_id.is_none() {
        assert!(Instant::now() < deadline && !alpha.closed, "Alpha never appeared");
        if let Some((event, _)) = alpha.poll() {
            world.apply(&event);
            alpha_id = names(&event, "Alpha");
        }
    }
    // Beta joins on its own thread (the join blocks through the load) while Alpha keeps pinging
    let dir = if check_party {
        let path = std::env::temp_dir().join(format!("tcpip-ui-live-party-{}", std::process::id()));
        std::fs::create_dir(&path).expect("fresh private fixture directory");
        path
    } else {
        temp_dir("stop")
    };
    let beta_path = dir.join("Beta.d2s");
    let original = v96_save("Beta", 3);
    std::fs::write(&beta_path, &original).unwrap();
    let beta_sink = open_game::SaveSink::new(beta_path.clone());
    let upload = file(&beta_path);
    let beta_thread = std::thread::spawn(move || Player::join(address, "Beta", 3, &upload));
    let mut beta_id = None;
    let deadline = Instant::now() + LOAD;
    // Beta's unit (0x59) may come before its roster entry (0x5B): wait for the roster
    while !beta_id.is_some_and(|id| world.party.member(id).is_some()) {
        assert!(Instant::now() < deadline && !alpha.closed, "Alpha's roster never held Beta (unit {beta_id:?})");
        if let Some((event, _)) = alpha.poll() {
            world.apply(&event);
            beta_id = names(&event, "Beta").or(beta_id);
        }
    }
    let beta_id = beta_id.unwrap();
    let mut beta = beta_thread.join().unwrap().expect("Beta joins");
    if external.is_some() {
        assert!(beta.session.flags.expansion && beta.session.flags.difficulty == 0);
    }
    eprintln!("live: Alpha {} sees Beta {beta_id}", alpha_id.unwrap());

    if check_party {
        use d2_gs::party_roster::{PartyAction, PartyRequests, PartyState};

        let alpha_id = alpha_id.unwrap();
        assert_ne!(alpha_id, beta_id);
        let mut guest = crate::world::ClientWorld::new("Beta");
        let state = |w: &crate::world::ClientWorld, id| {
            w.party.member(id).and_then(|m| m.party_state).map(PartyState::from_raw)
        };
        let party = |w: &crate::world::ClientWorld, id| w.party.member(id).and_then(|m| m.party());
        // Both readers must keep up while the joining client receives its initial frames.
        alpha.session.set_read_timeout(Duration::from_millis(5)).unwrap();
        beta.session.set_read_timeout(Duration::from_millis(5)).unwrap();
        let mut invited = false;
        let mut accepted = false;
        let deadline = Instant::now() + LOAD;
        loop {
            assert!(Instant::now() < deadline && !alpha.closed && !beta.closed,
                "party failed: invited={invited} accepted={accepted} host={:?} guest={:?}",
                state(&world, beta_id), state(&guest, alpha_id));
            if let Some((event, _)) = alpha.poll() {
                world.apply(&event);
            }
            if let Some((event, raw)) = beta.poll() {
                beta_sink.frame(&raw);
                guest.apply(&event);
            }
            if world.player_id != Some(alpha_id) || guest.player_id != Some(beta_id)
                || world.party.local() != Some(alpha_id) || guest.party.local() != Some(beta_id)
            {
                continue;
            }
            if !invited && state(&world, beta_id) == Some(PartyState::CanInvite)
                && state(&guest, alpha_id) == Some(PartyState::CanInvite)
            {
                let cmd = PartyRequests::new().request(&world.party, PartyAction::Invite, beta_id).unwrap();
                alpha.session.send_party(&cmd).expect("Alpha invites Beta");
                invited = true;
            } else if invited && !accepted && state(&guest, alpha_id) == Some(PartyState::InvitedBy) {
                let cmd = PartyRequests::new().request(&guest.party, PartyAction::Accept, alpha_id).unwrap();
                beta.session.send_party(&cmd).expect("Beta accepts Alpha's invitation");
                accepted = true;
            } else if accepted && state(&world, beta_id) == Some(PartyState::InParty)
                && state(&guest, alpha_id) == Some(PartyState::InParty)
            {
                let Some(id) = party(&world, alpha_id) else { continue };
                if party(&world, beta_id) == Some(id) && party(&guest, alpha_id) == Some(id)
                    && party(&guest, beta_id) == Some(id)
                {
                    // Keep consuming both streams until Leave. A transient match
                    // followed by a disband must not count as a confirmed pair.
                    let settle = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < settle {
                        if let Some((event, _)) = alpha.poll() {
                            world.apply(&event);
                        }
                        if let Some((event, raw)) = beta.poll() {
                            beta_sink.frame(&raw);
                            guest.apply(&event);
                        }
                        assert!(!alpha.closed && !beta.closed);
                        assert_eq!(state(&world, beta_id), Some(PartyState::InParty));
                        assert_eq!(state(&guest, alpha_id), Some(PartyState::InParty));
                        for roster in [&world, &guest] {
                            assert_eq!(party(roster, alpha_id), Some(id));
                            assert_eq!(party(roster, beta_id), Some(id));
                        }
                    }
                    assert_eq!(alpha.session.dropped_frames(), 0);
                    assert_eq!(beta.session.dropped_frames(), 0);
                    eprintln!("live: Alpha {alpha_id} and Beta {beta_id} both confirmed party {id:?}");
                    if leave_party {
                        leave_party_before_departure(&mut alpha, &mut world, &mut beta, &mut guest, &beta_sink);
                    }
                    alpha.session.set_read_timeout(Duration::from_millis(100)).unwrap();
                    beta.session.set_read_timeout(Duration::from_millis(100)).unwrap();
                    break;
                }
            }
        }
    } else {
        let settle = Instant::now() + Duration::from_secs(2);
        while Instant::now() < settle {
            alpha.poll();
            if let Some((_, raw)) = beta.poll() {
                beta_sink.frame(&raw);
            }
            assert!(!alpha.closed && !beta.closed, "a player disconnected before Leave");
        }
    }

    // Beta leaves (0x69): Alpha gets the 0x5C of Beta, then the 0x5A type 3 event
    beta.session.send(Command::Leave).expect("Beta leaves");
    beta_sink.left();
    let drain_deadline = Instant::now() + open_game::LEAVE_DRAIN;
    let mut beta_exit = false;
    let mut order = Vec::new();
    let mut line = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    while (line.is_none() || !beta_exit) && Instant::now() < deadline && !alpha.closed {
        // Keep polling Alpha even if its departure text beats Beta's save. No pings after Leave.
        if !beta_exit {
            beta_exit = leave_frame(&mut beta, &beta_sink, drain_deadline);
        }
        let Some((event, raw)) = alpha.poll() else { continue };
        match &event {
            WorldEvent::Roster(RosterPacket::Left { player }) if *player == beta_id => {
                order.push("0x5C");
                world.apply(&event);
                assert!(world.party.member(beta_id).is_none(), "the client world drops the leaver at its 0x5C");
            }
            _ if raw.first() == Some(&0x5A) => {
                if let Ok(ServerMessage::GameEvent(m)) = ServerMessage::decode(&raw) {
                    let e = GameEvent::parse(&m);
                    if e.event_type() == 3 && e.name(0).is_some_and(|n| trimmed(n) == b"Beta") {
                        order.push("0x5A type 3");
                        line = Some(event_text::event_line(&e, ClassicStrings::installed(), &Facts(&world, "Alpha")));
                    }
                }
                world.apply(&event);
            }
            _ => world.apply(&event),
        }
    }
    eprintln!("live: Alpha saw {order:?}, line {line:?}");
    assert_eq!(order, ["0x5C", "0x5A type 3"], "the departure order of d2-server 3494766");
    let line = line.unwrap().unwrap_or_else(|e| panic!("the event has a line: {e:?} ({:?})", ClassicStrings::installed_report()));
    assert_eq!(line.text, "Beta left our world. Diablo's minions weaken.");

    let report = beta_sink.report();
    eprintln!("live: Beta exit {beta_exit}, sink {report:?}");
    assert!(!alpha.closed, "Alpha disconnected during Beta's departure");
    assert!(beta_exit && report.ended, "Beta must receive 0x06: {report:?}");
    assert!(report.errors.is_empty() && report.join_failed.is_none(), "{report:?}");
    assert!(report.written >= 1 && report.after_leave >= 1, "Beta's leave save: {report:?}");
    assert_eq!(beta.session.dropped_frames(), 0, "Beta lost network frames");
    drop(beta);
    let backup = file(&open_game::sibling(&beta_path, "bak"));
    if report.written == 1 {
        assert_eq!(backup, original, "Beta's sole write backed up the upload");
    }
    for save in [file(&beta_path), backup] {
        assert_eq!(&save[4..8], &96u32.to_le_bytes());
        assert_eq!(saved_name(&save), "Beta");
        assert_eq!(save[40], 3, "Beta's class");
        assert_eq!(save[0x2b], 1, "Beta's level");
    }
    assert!(!open_game::sibling(&beta_path, "tmp").exists(), "no Beta temp file left");

    let alpha_path = dir.join("Alpha.d2s");
    std::fs::write(&alpha_path, v96_save("Alpha", 1)).unwrap();
    let sink = open_game::SaveSink::new(alpha_path.clone());
    let Some((mut warm, hosted)) = control else {
        // A separately managed game has no control channel. Require a real exit frame before EOF.
        alpha.session.send(Command::Leave).expect("Alpha leaves");
        sink.left();
        let deadline = Instant::now() + open_game::LEAVE_DRAIN;
        while !leave_frame(&mut alpha, &sink, deadline) {}
        assert_eq!(alpha.session.dropped_frames(), 0, "Alpha lost network frames");
        drop(alpha);
        let report = sink.report();
        assert!(report.ended && report.errors.is_empty() && report.join_failed.is_none(), "{report:?}");
        assert!(report.written >= 1 && report.after_leave >= 1, "{report:?}");
        let backup = file(&open_game::sibling(&alpha_path, "bak"));
        if report.written == 1 {
            assert_eq!(backup, v96_save("Alpha", 1));
        }
        for save in [file(&alpha_path), backup] {
            assert_eq!(&save[4..8], &96u32.to_le_bytes());
            assert_eq!(saved_name(&save), "Alpha");
            assert_eq!(save[40], 1);
            assert_eq!(save[0x2b], 1);
        }
        assert!(!open_game::sibling(&alpha_path, "tmp").exists());
        std::fs::remove_dir_all(&dir).unwrap();
        eprintln!("live: both classic expansion clients left with saves and 0x06, Alpha sink {report:?}");
        return;
    };

    // the host stops the game with Alpha still in it (stop-host): Alpha gets 0xB0, its save, then 0x06, and the
    // server stays warm
    let reader = {
        let sink = sink.clone();
        std::thread::spawn(move || {
            let mut seen = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(60);
            while !alpha.closed && Instant::now() < deadline {
                let Some((_, raw)) = alpha.poll() else { continue };
                if matches!(raw.first(), Some(&0xB0 | &0xB3 | &0x06)) {
                    seen.push(raw[0]);
                }
                sink.frame(&raw);
                if raw.first() == Some(&0x06) {
                    break;
                }
            }
            if check_party {
                assert_eq!(alpha.session.dropped_frames(), 0);
            }
            sink.end();
            seen
        })
    };
    let settle = Instant::now() + Duration::from_secs(2);
    while Instant::now() < settle {
        std::thread::sleep(Duration::from_millis(50));
    }
    let stop_at = Instant::now();
    let outcome = warm.stop_host(&hosted.id, StopPlan::PUBLIC);
    eprintln!("live: host stop {outcome:?} after {:?}", stop_at.elapsed());
    let seen = reader.join().unwrap();
    let report = sink.report();
    eprintln!("live: Alpha saw {:02x?} around the stop; sink {report:?}", seen);
    assert_eq!(outcome, StopOutcome::Stopped("stopped".into()), "stop-host ends the game cleanly");
    let game = warm.game().expect("the game's events").clone();
    eprintln!("live: game events {game:?}");
    assert!(game.joined.iter().any(|n| n == "Alpha") && game.joined.iter().any(|n| n == "Beta"), "{game:?}");
    assert!(game.left.contains(&("Beta".into(), "left".into())), "Beta's own leave: {game:?}");
    assert!(game.saves_of("Alpha") >= 1 && game.saves_of("Beta") >= 1, "the save events: {game:?}");
    assert!(port_closed(address.port()), "host-ended: the address is free");
    assert_eq!(warm.phase(), &server::Phase::Idle, "the process stays warm");
    let end = seen.iter().position(|&o| o == 0xB0).expect("Alpha got 0xB0");
    assert!(seen[end..].contains(&0xB3), "the save follows 0xB0");
    assert_eq!(seen.last(), Some(&0x06), "0x06 is the last frame");
    assert!(report.written >= 1 && report.errors.is_empty(), "{report:?}");
    let written = file(&alpha_path);
    assert_eq!(saved_name(&written), "Alpha");
    assert!(open_game::sibling(&alpha_path, "bak").exists());
    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(warm.shutdown(Duration::from_secs(30)), server::ShutdownOutcome::Bye(Some(0)));
}

/// Five host and stop-host cycles on one warm server: each
/// `host-ended` frees the address, then `shutdown`, `bye` and exit 0.
#[test]
#[ignore = "live: needs D2R_TCPIP_LIVE_SERVER (d2-server.exe) and the installed D2R data"]
fn live_warm_server_hosts_five_games_in_a_row() {
    let mut warm = Warm::new(Spawner(live_config()), LOAD);
    warm.start();
    let pid = warm.server_pid().expect("server started");
    let mut times = Vec::new();
    for n in 0..5u8 {
        let spec = HostSpec {
            bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            seats: 1,
            game: GameSpec { name: format!("Cycle{n}"), difficulty: n % 3, hardcore: n == 4, classic: n == 3, edition: None, native_creator: None },
        };
        let t = Instant::now();
        let hosted = warm.host(&spec, &mut |_| {}).unwrap_or_else(|e| panic!("host {n}: {}", e.message()));
        let listening = t.elapsed();
        assert_eq!(warm.server_pid(), Some(pid), "game {n} must reuse the original server");
        let address: SocketAddrV4 = hosted.addr.parse().unwrap();
        assert!(!port_closed(address.port()), "the game accepts connections");
        let t = Instant::now();
        assert_eq!(warm.stop_host(&hosted.id, StopPlan::PUBLIC), StopOutcome::Stopped("stopped".into()));
        let stopped = t.elapsed();
        assert!(port_closed(address.port()), "host-ended frees the address");
        times.push((listening, stopped));
    }
    eprintln!("live: pid {pid}, ready {:?}, host->listening (first includes preload) and stop->host-ended {times:?}", warm.ready_info());
    assert_eq!(warm.shutdown(Duration::from_secs(30)), server::ShutdownOutcome::Bye(Some(0)));
}

#[derive(Default)]
struct SaveBitWriter {
    bytes: Vec<u8>,
    bits: usize,
}

impl SaveBitWriter {
    fn write(&mut self, value: u32, width: u32) {
        for bit in 0..width {
            if self.bits % 8 == 0 {
                self.bytes.push(0);
            }
            if (value >> bit) & 1 != 0 {
                *self.bytes.last_mut().expect("byte") |= 1 << (self.bits % 8);
            }
            self.bits += 1;
        }
    }
}

/// Plain identified normal Cap (`cap `) stored in bag `(x, y)` in v96 format (101).
fn v96_cap_item(x: u8, y: u8, just_saved: bool) -> Vec<u8> {
    let mut w = SaveBitWriter::default();
    let flags = 0x10u32 | if just_saved { 0x0080_0000 } else { 0 };
    w.write(0x4D4A, 16); // "JM"
    w.write(flags, 32);
    w.write(101, 10); // format 101
    w.write(0, 3); // CONTAINER
    w.write(0, 4); // body_loc
    w.write(u32::from(x), 4);
    w.write(u32::from(y), 4);
    w.write(1, 3); // PAGE_INVENTORY (0) + 1
    w.write(u32::from_le_bytes(*b"cap "), 32);
    w.write(0, 3); // sockets_filled
    w.write(0x1357_2468, 32); // init_seed
    w.write(12, 7); // item_level
    w.write(2, 4); // quality NORMAL
    w.write(0, 1); // var_inv_gfx
    w.write(0, 1); // auto_magic
    w.write(0, 1); // realm
    w.write(15, 11); // armorclass = 5 + SaveAdd(10)
    w.write(12, 8); // maxdurability = 12 (SaveBits=8)
    w.write(12, 9); // durability = 12 (SaveBits=9)
    w.write(0x1FF, 9); // stat list terminator
    w.bytes
}

/// Compact identified Minor Healing Potion (`hp1 `) stored in bag `(x, y)` in v96 format (101).
fn v96_potion_item(x: u8, y: u8, just_saved: bool) -> Vec<u8> {
    let mut w = SaveBitWriter::default();
    let flags = 0x10u32 | 0x0020_0000 | if just_saved { 0x0080_0000 } else { 0 };
    w.write(0x4D4A, 16); // "JM"
    w.write(flags, 32);
    w.write(101, 10);
    w.write(0, 3);
    w.write(0, 4);
    w.write(u32::from(x), 4);
    w.write(u32::from(y), 4);
    w.write(1, 3);
    w.write(u32::from_le_bytes(*b"hp1 "), 32);
    w.write(0, 1); // realm
    w.bytes
}

/// Expansion softcore v96 save in `act` (0 = Act I, 4 = Act V) with custom Normal quest words and carried bag items.
fn v96_service_save(name: &str, class: u8, act: u8, quest_words: &[(usize, u16)], items: &[Vec<u8>]) -> Vec<u8> {
    const STATS_OFFSET: usize = 765;
    const SKILL_COUNT: usize = 30;
    const LEVEL: u8 = 12;
    let mut b = vec![0u8; STATS_OFFSET];
    b[335..345].copy_from_slice(b"Woo!\x06\0\0\0\x2a\x01");
    for &(word, value) in quest_words {
        let off = 345 + word * 2;
        b[off..off + 2].copy_from_slice(&value.to_le_bytes());
    }
    b[633..641].copy_from_slice(b"WS\x01\0\0\0\x50\0");
    for o in [641, 665, 689] {
        b[o..o + 2].copy_from_slice(&0x0102u16.to_le_bytes());
    }
    b[713..717].copy_from_slice(&[0x01, 0x77, 0x34, 0x00]);
    b.extend_from_slice(b"gf");
    let mut stats = SaveBitWriter::default();
    stats.write(6, 9);
    stats.write(40 << 8, 21);
    stats.write(7, 9);
    stats.write(40 << 8, 21);
    stats.write(12, 9);
    stats.write(u32::from(LEVEL), 7);
    stats.write(511, 9);
    b.extend_from_slice(&stats.bytes);
    b.extend_from_slice(b"if");
    b.extend_from_slice(&[0; SKILL_COUNT]);
    b.extend_from_slice(b"JM");
    b.extend_from_slice(&(items.len() as u16).to_le_bytes());
    for item in items {
        b.extend_from_slice(item);
    }
    b.extend_from_slice(b"JM\0\0jfkf\0");
    b[0..4].copy_from_slice(&[0x55, 0xaa, 0x55, 0xaa]);
    b[4..8].copy_from_slice(&96u32.to_le_bytes());
    b[20..20 + name.len()].copy_from_slice(name.as_bytes());
    b[36] = 0x20;
    b[40] = class;
    b[0x2a] = SKILL_COUNT as u8;
    b[0x2b] = LEVEL;
    b[0x30..0x34].copy_from_slice(&946_684_800u32.to_le_bytes());
    b[0xa8] = 0x80 | act;
    let size = b.len() as u32;
    b[8..12].copy_from_slice(&size.to_le_bytes());
    let mut sum = 0u32;
    for (i, &x) in b.iter().enumerate() {
        let x = if (12..16).contains(&i) { 0 } else { x };
        sum = sum.rotate_left(1).wrapping_add(x as u32);
    }
    b[12..16].copy_from_slice(&sum.to_le_bytes());
    b
}

#[test]
fn v96_service_save_encodes_just_saved_cap_and_untouched_potion() {
    let cap = v96_cap_item(0, 0, true);
    let pot = v96_potion_item(4, 2, true);
    assert_eq!(&cap[0..2], b"JM");
    assert_eq!(u32::from_le_bytes(cap[2..6].try_into().unwrap()), 0x0080_0010);
    assert_eq!(&pot[0..2], b"JM");
    assert_eq!(u32::from_le_bytes(pot[2..6].try_into().unwrap()), 0x00A0_0010);
    let save = v96_service_save("ServiceCap", 3, 4, &[(35, 0x8022)], &[cap, pot]);
    assert_eq!(save[0xa8], 0x84);
    assert_eq!(u16::from_le_bytes(save[345 + 35 * 2..345 + 35 * 2 + 2].try_into().unwrap()), 0x8022);
}

/// Connected live verification against `d2-server.exe` across Charsi Imbue, Larzuk AddSockets,
/// and Anya Personalize on one warm server process:
/// 1. Confirms a save omitting `JUSTSAVED` (0x00800000) drops initial items on join (reproducing the
///    synthetic fixture defect).
/// 2. Confirms valid `JUSTSAVED` saves deliver both initial bag items (`cap ` at (0,0) and untouched
///    `hp1 ` at (4,2)) on join, execute each NPC service via `ClientWorld` + `Wire` (`0x19`, `0x38`,
///    `0x58` action 6, `0x30`), return the reworked item (Rare / Socketed / Personalized), preserve
///    the untouched bag item, and write back the updated save on leave.
#[test]
#[ignore = "live: needs D2R_TCPIP_LIVE_SERVER (d2-server.exe) and the installed D2R data"]
fn live_town_services_preserve_initial_inventory_across_charsi_larzuk_anya() {
    use crate::live_items::Place;
    use crate::wire::Wire;
    use crate::wire::commands::{Refusal, WireCommand};
    use crate::wire::item_slot::SlotState;
    use crate::world::ClientWorld;
    use d2_gs::item_commands::{ItemCommand, ItemGuid};
    use d2_gs::npc_menu::MenuEntry;
    use d2_items::items::{ItemFlags, ItemQuality};

    crate::realm_ui::prepare_classic_itemstatcost();
    let files = d2r_assets::gamefiles::require();
    let catalog = std::sync::Arc::new(d2r_assets::item_catalog::ItemCatalog::load(
        &crate::classic_tables::ClassicFiles::new(files),
        "enUS",
    ));
    let mut warm = Warm::new(Spawner(live_config()), LOAD);
    warm.start();
    let dir = temp_dir("town-services");

    // Helper to step a connected client and apply every world event to ClientWorld + Wire.
    let pump = |p: &mut Player, world: &mut ClientWorld, wire: &mut Wire, now_ms: u64, until: &mut dyn FnMut(&ClientWorld, &Wire) -> bool, timeout: Duration| -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if until(world, wire) {
                return true;
            }
            if let Some((event, raw)) = p.poll() {
                world.apply(&event);
                if let WorldEvent::Message(ServerMessage::ClearCursor(m)) = &event
                    && m.unit_type == 0
                    && Some(m.unit_id) == world.player_id
                {
                    world.items.clear_cursor();
                }
                wire.session_step(world, &event, &raw, now_ms);
                if until(world, wire) {
                    return true;
                }
            }
        }
        until(world, wire)
    };

    // 1. Negative control: save missing JUSTSAVED loses initial bag items on join.
    {
        let save = v96_service_save("NoSavedBit", 3, 0, &[(3, 0x8006)], &[v96_cap_item(0, 0, false)]);
        let spec = HostSpec {
            bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            seats: 1,
            game: GameSpec { name: "NoSavedBit".into(), difficulty: 0, hardcore: false, classic: false, edition: None, native_creator: None },
        };
        let hosted = warm.host(&spec, &mut |_| {}).expect("host negative control");
        let address: SocketAddrV4 = hosted.addr.parse().unwrap();
        let mut p = Player::join(address, "NoSavedBit", 3, &save).expect("join negative control");
        let mut world = ClientWorld::new("NoSavedBit");
        world.items = crate::live_items::LiveItems::new(Some(catalog.clone()));
        let mut wire = Wire::new();
        let mut loaded = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && !loaded {
            if let Some((event, raw)) = p.poll() {
                if matches!(event, WorldEvent::LoadComplete) {
                    loaded = true;
                }
                world.apply(&event);
                wire.session_step(&mut world, &event, &raw, 0);
            }
        }
        assert!(loaded, "negative control reached LoadComplete");
        assert!(world.items.items().next().is_none(), "save omitting JUSTSAVED loses initial items on join");
        let _ = p.session.send(Command::Leave);
        let drain_until = Instant::now() + Duration::from_secs(5);
        while !p.closed && Instant::now() < drain_until {
            if let Some((_, raw)) = p.poll() && raw.first() == Some(&0x06) {
                break;
            }
        }
        assert_eq!(warm.stop_host(&hosted.id, StopPlan::PUBLIC), StopOutcome::Stopped("stopped".into()));
    }

    // 2. Positive connected verification for Charsi (Act I), Larzuk (Act V), and Anya (Act V).
    let cases = [
        ("CharsiCap", 0u8, 154u16, MenuEntry::Imbue, vec![(3usize, 0x8006u16)]),
        ("LarzukCap", 4u8, 511u16, MenuEntry::AddSockets, vec![(7, 1), (15, 1), (23, 1), (26, 1), (28, 1), (35, 0x8022)]),
        ("AnyaCap", 4u8, 512u16, MenuEntry::Personalize, vec![(7, 1), (15, 1), (23, 1), (26, 1), (28, 1), (35, 1), (36, 1), (37, 1), (38, 0x8012)]),
    ];

    for (char_name, act, npc_class, entry, quests) in cases {
        let save = v96_service_save(
            char_name,
            3,
            act,
            &quests,
            &[v96_cap_item(0, 0, true), v96_potion_item(4, 2, true)],
        );
        let save_path = dir.join(format!("{char_name}.d2s"));
        std::fs::write(&save_path, &save).unwrap();

        let spec = HostSpec {
            bind: SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0),
            seats: 1,
            game: GameSpec { name: char_name.into(), difficulty: 0, hardcore: false, classic: false, edition: None, native_creator: None },
        };
        let hosted = warm.host(&spec, &mut |_| {}).unwrap_or_else(|e| panic!("host {char_name}: {}", e.message()));
        let address: SocketAddrV4 = hosted.addr.parse().unwrap();
        let mut p = Player::join(address, char_name, 3, &save).unwrap_or_else(|e| panic!("join {char_name}: {e}"));
        let mut world = ClientWorld::new(char_name);
        world.items = crate::live_items::LiveItems::new(Some(catalog.clone()));
        let mut wire = Wire::new();
        wire.item_slot.expansion = true;

        // Wait until LoadComplete (and initial visible NPC for non-Anya cases).
        let mut loaded = false;
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if loaded && (npc_class == 512 || world.monsters.units().any(|m| m.class.class.0 == npc_class)) {
                break;
            }
            if let Some((event, raw)) = p.poll() {
                if matches!(event, WorldEvent::LoadComplete) {
                    loaded = true;
                }
                world.apply(&event);
                wire.session_step(&mut world, &event, &raw, 1000);
            }
        }
        assert!(loaded, "{char_name}: reached LoadComplete");

        // Verify initial inventory survived join intact before any NPC interaction.
        let cap_id = world
            .items
            .items()
            .find(|i| i.place == Place::Bag { x: 0, y: 0 } && i.code.as_ref().is_some_and(|c| c.as_str().trim() == "cap"))
            .unwrap_or_else(|| panic!("{char_name}: initial cap missing at bag (0,0)"))
            .id;
        let pot_id = world
            .items
            .items()
            .find(|i| i.place == Place::Bag { x: 4, y: 2 } && i.code.as_ref().is_some_and(|c| c.as_str().trim() == "hp1"))
            .unwrap_or_else(|| panic!("{char_name}: untouched hp1 missing at bag (4,2)"))
            .id;

        fn run_to(p: &mut Player, world: &mut ClientWorld, wire: &mut Wire, target: d2_gs::d2gs::Position, tol: i32, attempts: usize, step_ms: u64) {
            for _ in 0..attempts {
                let Some(pos) = world.position else { break };
                let dx = i32::from(target.x) - i32::from(pos.x);
                let dy = i32::from(target.y) - i32::from(pos.y);
                if dx.abs() <= tol && dy.abs() <= tol {
                    break;
                }
                p.session.send_move(&MoveCommand::Run(target)).expect("run toward target");
                let wait_until = Instant::now() + Duration::from_millis(step_ms);
                while Instant::now() < wait_until {
                    if let Some((event, raw)) = p.poll() {
                        world.apply(&event);
                        wire.session_step(world, &event, &raw, 1200);
                    }
                    if let Some(cur) = world.position
                        && (i32::from(target.x) - i32::from(cur.x)).abs() <= tol
                        && (i32::from(target.y) - i32::from(cur.y)).abs() <= tol
                    {
                        break;
                    }
                }
            }
        }
        if npc_class == 512 {
            // Anya stands in Harrogath's southwest terrace past initial spawn sight range;
            // step along the open Harrogath walkway past the stair railing, letting each leg settle for 0x96 WalkVerify.
            for wp in [(5107u16, 5048u16), (5110, 5065), (5110, 5082)] {
                run_to(&mut p, &mut world, &mut wire, d2_gs::d2gs::Position { x: wp.0, y: wp.1 }, 6, 2, 2600);
            }
            let wait_anya = Instant::now() + Duration::from_secs(3);
            while Instant::now() < wait_anya && !world.monsters.units().any(|m| m.class.class.0 == npc_class) {
                if let Some((event, raw)) = p.poll() {
                    world.apply(&event);
                    wire.session_step(&mut world, &event, &raw, 1250);
                }
            }
        }

        // Locate NPC and run to within 50-subtile menu range if needed (server enforces MENU_RANGE on 0x38).
        let (npc_id, npc_pos) = world
            .monsters
            .units()
            .find(|m| m.class.class.0 == npc_class)
            .map(|m| (m.id.0, m.position))
            .unwrap_or_else(|| panic!("{char_name}: town NPC class {npc_class} not visible"));
        run_to(&mut p, &mut world, &mut wire, npc_pos, 40, 3, 2400);

        // Lift Cap to cursor via 0x19 and confirm server cursor placement.
        p.session.send_item(&ItemCommand::PickUpStoredItem { item: ItemGuid(cap_id) }).expect("lift cap");
        assert!(
            pump(&mut p, &mut world, &mut wire, 1500, &mut |w, _| w.items.cursor().is_some_and(|c| c.id == cap_id), Duration::from_secs(5)),
            "{char_name}: cap did not reach server cursor"
        );

        // Open item service slot through Wire, place Cap, and submit 0x38.
        wire.on_world(&WorldEvent::Other(0), &[], &crate::wire::Facts { world: &world, now_ms: 1500 });
        assert!(wire.open_item_service(npc_id, entry), "{char_name}: open_item_service");
        wire.on_world(&WorldEvent::Other(0), &[], &crate::wire::Facts { world: &world, now_ms: 2000 });
        assert_eq!(wire.command(&WireCommand::SlotClick, &world), Err(Refusal::Local));
        assert_eq!(wire.item_slot.view.state, SlotState::Placed);
        let submit = wire.command(&WireCommand::SlotAccept, &world).unwrap_or_else(|e| panic!("{char_name}: SlotAccept refused: {e:?}"));
        assert_eq!(wire.item_slot.view.state, SlotState::Waiting);
        p.session.send_message(&submit).expect("send 0x38 item service");

        // Wait for 0x58 action 6 to close the slot AND the reworked Cap to land back in inventory.
        assert!(
            pump(
                &mut p,
                &mut world,
                &mut wire,
                2200,
                &mut |w, wr| {
                    wr.item_slot.view.state == SlotState::Closed
                        && w.items.cursor().is_none()
                        && w.items.items().any(|i| {
                            i.id != cap_id
                                && matches!(i.place, Place::Bag { .. })
                                && i.code.as_ref().is_some_and(|c| c.as_str().trim() == "cap")
                        })
                },
                Duration::from_secs(8),
            ),
            "{char_name}: service did not return reworked cap and close slot (slot={:?}, cursor={:?}, items={:?})",
            wire.item_slot.view.state,
            world.items.cursor().map(|c| c.id),
            world.items.items().map(|i| (i.id, i.place, i.code.as_ref(), i.quality, i.flags)).collect::<Vec<_>>()
        );
        assert_eq!(wire.item_slot.take_npc_close(), Some(npc_id), "{char_name}: 0x30 close owed once");
        let _ = p.session.send_npc_close(npc_id);

        // Verify the reworked Cap carries the service result and untouched hp1 stayed at (4, 2).
        let reworked = world
            .items
            .items()
            .find(|i| i.id != cap_id && matches!(i.place, Place::Bag { .. }) && i.code.as_ref().is_some_and(|c| c.as_str().trim() == "cap"))
            .expect("reworked cap in bag");
        match entry {
            MenuEntry::Imbue => assert_eq!(reworked.quality, Some(ItemQuality::Rare), "{char_name}: Charsi must imbue to Rare"),
            MenuEntry::AddSockets => assert!(reworked.flags.is_some_and(|f| f.has(ItemFlags::SOCKETED)), "{char_name}: Larzuk must add sockets"),
            MenuEntry::Personalize => assert!(reworked.flags.is_some_and(|f| f.has(ItemFlags::PERSONALIZED)), "{char_name}: Anya must personalize"),
            _ => unreachable!(),
        }
        assert!(
            world.items.get(pot_id).is_some_and(|i| i.place == Place::Bag { x: 4, y: 2 }),
            "{char_name}: untouched initial bag item must remain at (4,2)"
        );

        // Clean leave and verify server returns an updated save image.
        let sink = open_game::SaveSink::new(save_path.clone());
        p.session.send(Command::Leave).expect("leave");
        let drain_until = Instant::now() + Duration::from_secs(10);
        while !p.closed && Instant::now() < drain_until {
            let Some((_, raw)) = p.poll() else { continue };
            sink.frame(&raw);
            if raw.first() == Some(&0x06) {
                break;
            }
        }
        sink.end();
        let report = sink.report();
        assert!(report.written >= 1 && report.errors.is_empty(), "{char_name}: save writeback {report:?}");
        assert_eq!(warm.stop_host(&hosted.id, StopPlan::PUBLIC), StopOutcome::Stopped("stopped".into()));
    }

    std::fs::remove_dir_all(&dir).unwrap();
    assert_eq!(warm.shutdown(Duration::from_secs(30)), server::ShutdownOutcome::Bye(Some(0)));
}

#[cfg(all(test, windows, feature = "world"))]
#[path = "guest_compare.rs"]
mod guest_compare;

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/realm_ui/_hook_worker_tcpip_live.rs"));
