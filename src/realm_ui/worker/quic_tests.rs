//! The realm worker against a scripted QUIC gateway and game node on loopback: the sign-in on stream 0, the MCP close
//! and reopen on the same gateway connection, the join target beside the unchanged ticket, and the game join over the
//! shared client endpoint.

use super::pvpgn_tests::{Peer, serve_bncs, serve_mcp_with_endpoint};
use super::*;
use d2_gs::d2gs::GameLogon;
use d2_gs::d2gs_compression::Codebook;
use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::d2r::{self, ModManifest, Profile, ProofChallenge, ProofPresentation, ProofResult};
use d2_gs::open_game;
use d2_transport::quic::{ALPN_GATEWAY, ALPN_GS, Identity, QuicEndpoint, ServerEndpointConfig};
use d2_transport::{PeerStream, ServerTrust, TransportPolicy};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const TIMEOUT: Duration = Duration::from_secs(10);

fn server(alpn: &[u8]) -> (Arc<QuicEndpoint>, d2_transport::quic::QuicListener, SocketAddr, [u8; 32]) {
    let identity = Identity::generate_self_signed(&["localhost".to_owned()]).unwrap();
    let fingerprint = identity.fingerprint();
    let config = ServerEndpointConfig::new("127.0.0.1:0".parse().unwrap(), identity, vec![alpn.to_vec()]);
    let (endpoint, listener) = QuicEndpoint::server(config).unwrap();
    let addr = listener.local_addr().unwrap();
    (endpoint, listener, addr, fingerprint)
}

struct Gateway {
    _endpoint: Arc<QuicEndpoint>,
    addr: SocketAddr,
    fingerprint: [u8; 32],
    connections: Arc<AtomicUsize>,
    bncs_log: Arc<Mutex<Vec<String>>>,
    mcp_log: Arc<Mutex<Vec<String>>>,
}

/// BNCS on the first stream of each connection, MCP on every later one, as the realm gateway lays them out; every
/// join answer is preceded by the `0xE4` that names the game node.
fn gateway(node: SocketAddr, node_fp: [u8; 32]) -> Gateway {
    let (endpoint, listener, addr, fingerprint) = server(ALPN_GATEWAY);
    let connections = Arc::new(AtomicUsize::new(0));
    let (bncs_log, mcp_log) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (count, b, m) = (connections.clone(), bncs_log.clone(), mcp_log.clone());
    std::thread::spawn(move || {
        let mcp_connections = Arc::new(AtomicUsize::new(0));
        while let Ok(conn) = listener.accept_conn() {
            count.fetch_add(1, Ordering::SeqCst);
            let (b, m, mcps) = (b.clone(), m.clone(), mcp_connections.clone());
            std::thread::spawn(move || {
                while let Ok(stream) = conn.accept_bi() {
                    let mut stream = PeerStream::from(stream);
                    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                    let mut protocol = [0u8; 1];
                    if stream.read_exact(&mut protocol).is_err() {
                        continue;
                    }
                    let mut peer = Peer { stream, buffer: Vec::new(), mcp: false };
                    if !peer.fill() {
                        continue;
                    }
                    peer.mcp = peer.buffer[0] != 0xff;
                    if peer.mcp {
                        let n = mcps.fetch_add(1, Ordering::SeqCst) + 1;
                        let log = m.clone();
                        std::thread::spawn(move || serve_mcp_with_endpoint(peer, n, log, Some((vec![node], node_fp))));
                    } else {
                        let log = b.clone();
                        std::thread::spawn(move || serve_bncs(peer, addr.port(), log, 0));
                    }
                }
            });
        }
    });
    Gateway { _endpoint: endpoint, addr, fingerprint, connections, bncs_log, mcp_log }
}

/// A classic realm game node: the preface, the proof, the greeting, then the join.
fn game_node() -> (Arc<QuicEndpoint>, SocketAddr, [u8; 32], std::thread::JoinHandle<ProofPresentation>) {
    let (endpoint, listener, addr, fingerprint) = server(ALPN_GS);
    let served = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        let preface = d2_transport::preface::GsPreface::read_from_stream(&mut stream, d2_transport::preface::PREFACE_DEADLINE).unwrap();
        assert!(preface.ticket.is_empty());
        let challenge = ProofChallenge::new(30, [5; 32]);
        let (presented, _) = d2r::negotiate_server_with_proof_and_mods(
            &mut stream,
            Profile::extended_114d_proof(),
            &challenge,
            |_| ProofResult::accepted(),
            &ModManifest::default(),
        )
        .unwrap();
        stream.write_all(&open_game::GREETING).unwrap();
        let mut login = [0u8; 37];
        stream.read_exact(&mut login).unwrap();
        let flags = ServerMessage::GameFlags(s2c::GameFlags { difficulty: 1, arena_flags: 4, expansion: 1, ladder: 0 });
        stream.write_all(&Codebook::default().deflate_frame(&[flags.encode(), vec![0x00, 0x02]].concat()).unwrap()).unwrap();
        let mut act = [0u8; 1];
        stream.read_exact(&mut act).unwrap();
        presented
    });
    (endpoint, addr, fingerprint, served)
}

#[test]
fn quic_realm_session_signs_in_joins_over_the_shared_endpoint_and_reopens_mcp_on_one_connection() {
    let (_node_endpoint, node_addr, node_fp, node) = game_node();
    let gateway = gateway(node_addr, node_fp);
    let client = QuicEndpoint::client_default().unwrap();
    let mut config = Config::new(gateway.addr);
    config.timeout = TIMEOUT;
    config.policy = TransportPolicy::QuicOnly;
    config.trust = Some(ServerTrust::Pinned { fingerprint: gateway.fingerprint });
    config.quic_endpoint = Some(Arc::clone(&client));

    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("realm logon over QUIC");
    assert!(realm.bncs.is_quic() && realm.mcp().unwrap().is_quic(), "both sessions run on QUIC streams");
    let gateway_conn = realm.bncs.quic_conn().unwrap().conn_id();
    // The roster cache is keyed by the connected gateway, never by the ticket's placeholder address.
    let placeholder = RealmTicket { address: SocketAddr::from(([0, 0, 0, 0], 0)), startup: d2_bnet::mcp_client::Startup::default(), unique_name: String::new() };
    assert_eq!(session_endpoint(&realm.bncs, &placeholder), gateway.addr);

    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose and enter chat").is_none());
    let _ = replies.try_iter().count();

    let Reply::Joined(joined) = realm.join_game("quicgame", "", ReturnTo::Lobby, None).expect("game join") else { panic!("expected Joined") };
    let target = take_quic_target(joined.generation).expect("a QUIC join sends its target beside the ticket");
    assert!(take_quic_target(joined.generation).is_none(), "the target is taken once");
    assert_eq!((target.candidates.as_slice(), target.node_fp), ([node_addr].as_slice(), node_fp));
    assert!(Arc::ptr_eq(&target.endpoint, &client), "gateway and game share one client endpoint");

    // The game join of the attached path: the preface, the proof bound to this connection, the greeting and the join.
    let ticket = &joined.ticket;
    let (name, class) = ticket.character.clone().expect("the joined character");
    let logon = GameLogon { game_hash: ticket.game_hash, game_token: ticket.game_token, character_class: class, locale: 0, character_name: &name };
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(ProofPresentation::new(vec![0xAB; d2r::PROOF_SIZE], vec![0xCD; 64], [7; d2r::MACHINE_HASH_SIZE]));
    let session = crate::realm_proof::connect_realm_quic_with(&target, &logon, Duration::from_secs(5), None, None, false, &[], &mut build)
        .expect("QUIC game join");
    assert!(session.is_compressed());
    drop(session);
    node.join().unwrap();

    // The script closes MCP while the character is in the game, as PvPGN does; the realm logon after the game opens
    // the next MCP stream on the same gateway connection.
    let t = std::time::Instant::now();
    while !realm.mcp_dropped {
        realm.idle_pump().expect("an MCP close during the game keeps the session");
        assert!(t.elapsed() < Duration::from_secs(10), "the MCP close was not seen");
    }
    let returned = realm.game_ended(joined.generation, None, &rx, &tx, &mut later).expect("a return reply");
    assert!(matches!(returned, Reply::GameReturned(_)), "{returned:?}");
    assert!(!realm.mcp_dropped && realm.mcp().unwrap().is_quic());
    assert_eq!(realm.bncs.quic_conn().unwrap().conn_id(), gateway_conn);
    assert_eq!(gateway.connections.load(Ordering::SeqCst), 1, "the reopened MCP never opened a second gateway connection");

    // A fatal endpoint error ends the session and leaves a live endpoint for the next sign-in.
    client.inject_fatal_driver_exit_for_test().unwrap();
    client.wait_watchdog(Duration::from_secs(5), |stats| stats.fatal_error.is_some());
    assert!(matches!(realm.idle_pump(), Err(RealmError::Closed)));
    assert!(!crate::realm_proof::gateway_endpoint_lost(&realm.config));
    drop(realm);

    let bncs = gateway.bncs_log.lock().unwrap().clone();
    assert_eq!(bncs.iter().filter(|m| *m == "LogonRealmEx").count(), 2, "{bncs:?}");
    let mcp = gateway.mcp_log.lock().unwrap().clone();
    assert_eq!(mcp, ["1:Startup", "1:CharList2", "1:CharLogon", "1:Motd", "1:JoinGame", "2:Startup", "2:CharLogon", "2:Motd"]);
}

#[test]
fn a_quic_only_realm_join_without_the_node_endpoint_is_refused() {
    let gateway = gateway_without_endpoint();
    let client = QuicEndpoint::client_default().unwrap();
    let mut config = Config::new(gateway.addr);
    config.timeout = TIMEOUT;
    config.policy = TransportPolicy::QuicOnly;
    config.trust = Some(ServerTrust::Pinned { fingerprint: gateway.fingerprint });
    config.quic_endpoint = Some(client);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx).unwrap();
    let characters = realm.characters().unwrap();
    realm.send(&tx, characters);
    let mut later = Vec::new();
    realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).unwrap();
    let error = realm.join_game("quicgame", "", ReturnTo::Lobby, None).err().expect("no 0xE4, no join");
    assert!(error.to_string().contains("quic-only"), "{error}");
}

/// A gateway whose join answers carry no `0xE4`.
fn gateway_without_endpoint() -> Gateway {
    let (endpoint, listener, addr, fingerprint) = server(ALPN_GATEWAY);
    let connections = Arc::new(AtomicUsize::new(0));
    let (bncs_log, mcp_log) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let (b, m) = (bncs_log.clone(), mcp_log.clone());
    std::thread::spawn(move || {
        while let Ok(conn) = listener.accept_conn() {
            let (b, m) = (b.clone(), m.clone());
            std::thread::spawn(move || {
                while let Ok(stream) = conn.accept_bi() {
                    let mut stream = PeerStream::from(stream);
                    stream.set_read_timeout(Some(Duration::from_secs(20))).unwrap();
                    let mut protocol = [0u8; 1];
                    if stream.read_exact(&mut protocol).is_err() {
                        continue;
                    }
                    let mut peer = Peer { stream, buffer: Vec::new(), mcp: false };
                    if !peer.fill() {
                        continue;
                    }
                    peer.mcp = peer.buffer[0] != 0xff;
                    if peer.mcp {
                        let log = m.clone();
                        std::thread::spawn(move || serve_mcp_with_endpoint(peer, 2, log, None));
                    } else {
                        let log = b.clone();
                        std::thread::spawn(move || serve_bncs(peer, addr.port(), log, 0));
                    }
                }
            });
        }
    });
    Gateway { _endpoint: endpoint, addr, fingerprint, connections, bncs_log, mcp_log }
}
