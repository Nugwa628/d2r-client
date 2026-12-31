//! The realm worker against a scripted QUIC gateway and game node on loopback: the sign-in on stream 0, the MCP close
//! and reopen on the same gateway connection, the join target beside the unchanged ticket, and the game join over the
//! shared client endpoint.

use super::pvpgn_tests::{Peer, serve_bncs, serve_mcp_with_endpoint};
use super::*;
use d2_bnet::bncs_client::BncsClient;
use d2_bnet::bncs_server::{self as srv, RealmIdentityResult};
use d2_bnet::mcp_client::McpClient;
use d2_bnet::mcp_server as msrv;
use d2_bnet::wire::{CBytes, Rest};
use crate::realm_proof::GatewayIdentityPresentation;
use d2_gs::d2gs::GameLogon;
use d2_gs::d2gs_compression::Codebook;
use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::d2r::{self, ModManifest, Profile, ProofChallenge, ProofPresentation, ProofResult};
use d2_gs::open_game;
use d2_transport::quic::{ALPN_GATEWAY, ALPN_GS, ALPN_PING, Identity, QuicEndpoint, ServerEndpointConfig};
use d2_transport::{PeerStream, ServerTrust, TransportPolicy};
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

const TIMEOUT: Duration = Duration::from_secs(10);

fn server(alpn: &[u8]) -> (Arc<QuicEndpoint>, d2_transport::quic::QuicListener, SocketAddr, [u8; 32]) {
    server_on("127.0.0.1:0".parse().unwrap(), alpn)
}

fn server_on(bind: SocketAddr, alpn: &[u8]) -> (Arc<QuicEndpoint>, d2_transport::quic::QuicListener, SocketAddr, [u8; 32]) {
    let identity = Identity::generate_self_signed(&["localhost".to_owned()]).unwrap();
    let fingerprint = identity.fingerprint();
    let config = ServerEndpointConfig::new(bind, identity, vec![alpn.to_vec()]);
    let (endpoint, listener) = QuicEndpoint::server(config).unwrap();
    let addr = listener.local_addr().unwrap();
    (endpoint, listener, addr, fingerprint)
}

struct Gateway {
    endpoint: Arc<QuicEndpoint>,
    accept_thread: Option<std::thread::JoinHandle<()>>,
    addr: SocketAddr,
    fingerprint: [u8; 32],
    connections: Arc<AtomicUsize>,
    bncs_log: Arc<Mutex<Vec<String>>>,
    mcp_log: Arc<Mutex<Vec<String>>>,
    presented: Arc<Mutex<Vec<Presented>>>,
    region_events: Arc<Mutex<Vec<RegionMcpEvent>>>,
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.endpoint.close();
        if let Some(handle) = self.accept_thread.take() {
            let _ = handle.join();
        }
    }
}

/// What a gateway script does beyond the plain loopback realm.
#[derive(Clone, Default)]
struct Script {
    join_endpoint: Option<(Vec<SocketAddr>, [u8; 32])>,
    fixed_mcp_id: Option<usize>,
    /// `Some`: a Phase 2 gateway that challenges behind the logon and answers the proof with this verdict.
    identity: Option<RealmIdentityResult>,
    /// Optional delay between `LogonResponse2(0)` and `0xE6 Challenge` (simulates WAN jitter).
    identity_delay: Duration,
    /// Every `0xE4` carries a fresh `TICKET_LEN`-byte join ticket.
    tickets: bool,
    /// `Some`: answers `0xE5` catalog/meta/preference and `0x03`/`0x05` lobby calls.
    regions: Option<RegionScript>,
    /// Strictly closes the MCP stream if the client ever sends `0xE5` (`RealmRegions`).
    strict_no_regions: bool,
    bind_addr: Option<SocketAddr>,
    reach_echo_key: Option<[u8; 32]>,
}

#[derive(Clone, Default)]
struct RegionScript {
    catalog: Vec<msrv::RegionBucket>,
    game_meta: Vec<msrv::GameRegionMeta>,
    games: Vec<(String, u8)>,
    push_catalog_on_startup: bool,
    timeout_catalog_from_conn: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RegionMcpEvent {
    CreateGamePreference {
        request_id: u16,
        preferred_region: Option<String>,
        allow_community: bool,
        client_rtts: Vec<(String, u16)>,
    },
    CreateGame {
        request_id: u16,
        game_name: String,
    },
    AltReachAddr {
        observed_addr: SocketAddr,
        issued_unix_secs: u64,
        hmac: [u8; 16],
    },
}

const TICKET_LEN: usize = 280;

/// What a Phase 2 gateway saw of one `0xE6` answer.
#[derive(Debug, PartialEq, Eq)]
struct Presented {
    challenge: [u8; 32],
    exporter: [u8; 32],
    token_len: usize,
    machine_hash: [u8; 20],
    proof_len: usize,
    /// The proof starts with the challenge and the exporter the gateway computed on its own side of the connection.
    bound: bool,
}

const CHALLENGE: [u8; 32] = [0x5A; 32];

/// The proof of a test client: the challenge and the exporter first, so the gateway can check the binding.
fn bound_proof(nonce: [u8; 32], exporter: [u8; 32]) -> Vec<u8> {
    let mut proof = [nonce, exporter].concat();
    proof.resize(d2r::PROOF_SIZE, 0xAB);
    proof
}

fn test_presentation(nonce: [u8; 32], exporter: [u8; 32]) -> RealmResult<GatewayIdentityPresentation> {
    Ok(GatewayIdentityPresentation { token: vec![0x11; 64], machine_hash: [7; d2r::MACHINE_HASH_SIZE], proof: bound_proof(nonce, exporter) })
}

/// The gateway's BNCS stream up to the logon, then the `0xE6` exchange, then the plain realm.
fn serve_identity_bncs(
    mut peer: Peer,
    mcp_port: u16,
    log: Arc<Mutex<Vec<String>>>,
    verdict: RealmIdentityResult,
    delay: Duration,
    exporter: [u8; 32],
    seen: Arc<Mutex<Vec<Presented>>>,
) {
    while let Some((id, body)) = peer.next() {
        let message = BncsClient::decode(id, &body).unwrap();
        log.lock().unwrap().push(message.name().to_string());
        match message {
            BncsClient::AuthInfo(_) => peer.send_bncs(
                srv::AuthInfo { logon_type: 0, server_token: 0x5eed_0001, udp_value: 0, mpq_filetime: 0, mpq_filename: "ver-IX86-1.mpq".into(), value_string: CBytes(b"AQIDBHJlc3Q=".to_vec()), signature: Rest(vec![]) }.into(),
            ),
            BncsClient::AuthCheck(_) => peer.send_bncs(srv::AuthCheck { result: 0, info: String::new() }.into()),
            BncsClient::CreateAccount2(_) => peer.send_bncs(srv::CreateAccount2 { status: 0, suggestion: None }.into()),
            BncsClient::LogonResponse2(_) => {
                peer.send_bncs(srv::LogonResponse2 { status: 0, info: None }.into());
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
                peer.send_bncs(srv::RealmIdentityProof::Challenge { challenge: CHALLENGE.to_vec() }.into());
                let Some((id, body)) = peer.next() else { return };
                let Ok(BncsClient::RealmIdentityProof(proof)) = BncsClient::decode(id, &body) else {
                    log.lock().unwrap().push(format!("unexpected 0x{id:02x}"));
                    return;
                };
                log.lock().unwrap().push("RealmIdentityProof".into());
                seen.lock().unwrap().push(Presented {
                    challenge: CHALLENGE,
                    exporter,
                    token_len: proof.token.len(),
                    machine_hash: proof.machine_hash,
                    proof_len: proof.proof.len(),
                    bound: proof.proof.get(..64) == Some(&[CHALLENGE, exporter].concat()[..]),
                });
                peer.send_bncs(srv::RealmIdentityProof::Result { code: verdict }.into());
                if verdict != RealmIdentityResult::Ok {
                    return;
                }
                return serve_bncs(peer, mcp_port, log, 0);
            }
            _ => {}
        }
    }
}

/// The realm's MCP stream with a fresh `0xE4` join ticket per join.
fn serve_ticketed_mcp(mut peer: Peer, connection: usize, log: Arc<Mutex<Vec<String>>>, join: (Vec<SocketAddr>, [u8; 32]), joins: Arc<AtomicUsize>) {
    let blob = [&[0x84u8, 0x80][..], &[0xff; 11], &[2], &[0xff; 11], &[1], &[0x61 | 0x80, 0x80, 0x80, 0x80], &[1], &[0xff, 0xff]].concat();
    while let Some((id, body)) = peer.next() {
        let message = McpClient::decode(id, &body).unwrap();
        log.lock().unwrap().push(format!("{connection}:{}", message.name()));
        match message {
            McpClient::Startup(_) => peer.send_mcp(msrv::Startup { result: 0 }.into()),
            McpClient::CharList2(m) => peer.send_mcp(
                msrv::CharList2 { requested: m.requested as u16, total: 1, characters: vec![msrv::Character2 { expiration: 0xffff_ffff, name: "PleaseWork".into(), statstring: CBytes(blob.clone()) }] }.into(),
            ),
            McpClient::CharLogon(_) => peer.send_mcp(msrv::CharLogon { result: 0 }.into()),
            McpClient::Motd(_) => peer.send_mcp(msrv::Motd { unknown: 0, text: "madloop motd".into() }.into()),
            McpClient::JoinGame(m) => {
                let n = joins.fetch_add(1, Ordering::SeqCst) + 1;
                let mut endpoint = msrv::JoinGameEndpoint::new(m.request_id, join.0.clone(), join.1, d2_transport::JoinReach::Direct);
                endpoint.ticket = vec![n as u8; TICKET_LEN];
                peer.send_mcp(endpoint.into());
                peer.send_mcp(msrv::JoinGame { request_id: m.request_id, game_token: 0x21, unknown: 0, game_server_ip: d2_bnet::wire::Ipv4([127, 0, 0, 1]), game_hash: 0x0bad_cafe, result: 0 }.into());
                if connection == 1 {
                    let _ = peer.stream.shutdown(std::net::Shutdown::Both);
                    return;
                }
            }
            _ => {}
        }
    }
}

/// Phase 1 MCP stream that immediately disconnects if it ever receives `0xE5` (`RealmRegions`).
fn serve_strict_phase1_mcp(
    mut peer: Peer,
    connection: usize,
    log: Arc<Mutex<Vec<String>>>,
    join: Option<(Vec<SocketAddr>, [u8; 32])>,
) {
    let blob = [&[0x84u8, 0x80][..], &[0xff; 11], &[2], &[0xff; 11], &[1], &[0x61 | 0x80, 0x80, 0x80, 0x80], &[1], &[0xff, 0xff]].concat();
    while let Some((id, body)) = peer.next() {
        let message = McpClient::decode(id, &body).unwrap();
        log.lock().unwrap().push(format!("{connection}:{}", message.name()));
        match message {
            McpClient::RealmRegions(_) => {
                let _ = peer.stream.shutdown(std::net::Shutdown::Both);
                return;
            }
            McpClient::Startup(_) => peer.send_mcp(msrv::Startup { result: 0 }.into()),
            McpClient::CharList2(m) => peer.send_mcp(
                msrv::CharList2 {
                    requested: m.requested as u16,
                    total: 1,
                    characters: vec![msrv::Character2 {
                        expiration: 0xffff_ffff,
                        name: "PleaseWork".into(),
                        statstring: CBytes(blob.clone()),
                    }],
                }
                .into(),
            ),
            McpClient::CharLogon(_) => peer.send_mcp(msrv::CharLogon { result: 0 }.into()),
            McpClient::Motd(_) => peer.send_mcp(msrv::Motd { unknown: 0, text: "madloop motd".into() }.into()),
            McpClient::CreateGame(m) => {
                peer.send_mcp(msrv::CreateGame { request_id: m.request_id, game_token: 0x21, unknown: 0, result: 0 }.into());
            }
            McpClient::JoinGame(m) => {
                if let Some((candidates, fingerprint)) = &join {
                    peer.send_mcp(
                        msrv::JoinGameEndpoint::new(
                            m.request_id,
                            candidates.clone(),
                            *fingerprint,
                            d2_transport::JoinReach::Direct,
                        )
                        .into(),
                    );
                }
                peer.send_mcp(
                    msrv::JoinGame {
                        request_id: m.request_id,
                        game_token: 0x21,
                        unknown: 0,
                        game_server_ip: d2_bnet::wire::Ipv4([127, 0, 0, 1]),
                        game_hash: 0x0bad_cafe,
                        result: 0,
                    }
                    .into(),
                );
            }
            _ => {}
        }
    }
}

/// The realm's MCP stream with `0xE5` region catalog, game metadata, and create preference recording.
fn serve_regions_mcp(
    mut peer: Peer,
    connection: usize,
    log: Arc<Mutex<Vec<String>>>,
    join: Option<(Vec<SocketAddr>, [u8; 32])>,
    script: RegionScript,
    events: Arc<Mutex<Vec<RegionMcpEvent>>>,
) {
    let blob = [&[0x84u8, 0x80][..], &[0xff; 11], &[2], &[0xff; 11], &[1], &[0x61 | 0x80, 0x80, 0x80, 0x80], &[1], &[0xff, 0xff]].concat();
    let skip_catalog = script.timeout_catalog_from_conn.is_some_and(|n| connection >= n);
    while let Some((id, body)) = peer.next() {
        let message = McpClient::decode(id, &body).unwrap();
        log.lock().unwrap().push(format!("{connection}:{}", message.name()));
        match message {
            McpClient::Startup(_) => {
                peer.send_mcp(msrv::Startup { result: 0 }.into());
                if script.push_catalog_on_startup && !skip_catalog && !script.catalog.is_empty() {
                    peer.send_mcp(msrv::RealmRegions::RegionsCatalog { regions: script.catalog.clone() }.into());
                }
            }
            McpClient::CharList2(m) => peer.send_mcp(
                msrv::CharList2 {
                    requested: m.requested as u16,
                    total: 1,
                    characters: vec![msrv::Character2 {
                        expiration: 0xffff_ffff,
                        name: "PleaseWork".into(),
                        statstring: CBytes(blob.clone()),
                    }],
                }
                .into(),
            ),
            McpClient::CharLogon(_) => peer.send_mcp(msrv::CharLogon { result: 0 }.into()),
            McpClient::Motd(_) => peer.send_mcp(msrv::Motd { unknown: 0, text: "madloop motd".into() }.into()),
            McpClient::RealmRegions(mc::RealmRegions::RequestCatalog) => {
                if !skip_catalog {
                    peer.send_mcp(msrv::RealmRegions::RegionsCatalog { regions: script.catalog.clone() }.into());
                }
            }
            McpClient::RealmRegions(mc::RealmRegions::CreateGamePreference {
                request_id,
                preferred_region,
                allow_community,
                client_rtts,
            }) => {
                events.lock().unwrap().push(RegionMcpEvent::CreateGamePreference {
                    request_id,
                    preferred_region,
                    allow_community,
                    client_rtts,
                });
            }
            McpClient::RealmRegions(mc::RealmRegions::AltReachAddr {
                observed_addr,
                issued_unix_secs,
                hmac,
            }) => {
                events.lock().unwrap().push(RegionMcpEvent::AltReachAddr {
                    observed_addr: observed_addr.addr(),
                    issued_unix_secs,
                    hmac,
                });
            }
            McpClient::CreateGame(m) => {
                events.lock().unwrap().push(RegionMcpEvent::CreateGame {
                    request_id: m.request_id,
                    game_name: m.game_name.clone(),
                });
                peer.send_mcp(msrv::CreateGame { request_id: m.request_id, game_token: 0x21, unknown: 0, result: 0 }.into());
            }
            McpClient::GameList(m) => {
                if !script.game_meta.is_empty() {
                    peer.send_mcp(msrv::RealmRegions::GameMeta { entries: script.game_meta.clone() }.into());
                }
                for (idx, (name, players)) in script.games.iter().enumerate() {
                    peer.send_mcp(
                        msrv::GameList {
                            request_id: m.request_id,
                            index: idx as u32 + 1,
                            players: *players,
                            status: 0x0030_0004,
                            game_name: Some(name.clone()),
                            description: Some(String::new()),
                        }
                        .into(),
                    );
                }
                peer.send_mcp(
                    msrv::GameList {
                        request_id: m.request_id,
                        index: 0,
                        players: 0,
                        status: msrv::GAME_LIST_END,
                        game_name: None,
                        description: None,
                    }
                    .into(),
                );
            }
            McpClient::JoinGame(m) => {
                if let Some((candidates, fingerprint)) = &join {
                    peer.send_mcp(
                        msrv::JoinGameEndpoint::new(
                            m.request_id,
                            candidates.clone(),
                            *fingerprint,
                            d2_transport::JoinReach::Direct,
                        )
                        .into(),
                    );
                }
                peer.send_mcp(
                    msrv::JoinGame {
                        request_id: m.request_id,
                        game_token: 0x21,
                        unknown: 0,
                        game_server_ip: d2_bnet::wire::Ipv4([127, 0, 0, 1]),
                        game_hash: 0x0bad_cafe,
                        result: 0,
                    }
                    .into(),
                );
            }
            _ => {}
        }
    }
}

/// BNCS on the first stream of each connection, MCP on every later one, as the realm gateway lays them out.
fn spawn_gateway(join_endpoint: Option<(Vec<SocketAddr>, [u8; 32])>, fixed_mcp_id: Option<usize>) -> Gateway {
    spawn_gateway_with(Script { join_endpoint, fixed_mcp_id, ..Script::default() })
}

fn spawn_gateway_with(script: Script) -> Gateway {
    let bind = script.bind_addr.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap());
    let (endpoint, listener, addr, fingerprint) = server_on(bind, ALPN_GATEWAY);
    if let Some(key) = script.reach_echo_key {
        endpoint.enable_reach_echo(key);
    }
    let connections = Arc::new(AtomicUsize::new(0));
    let (bncs_log, mcp_log) = (Arc::new(Mutex::new(vec![])), Arc::new(Mutex::new(vec![])));
    let presented = Arc::new(Mutex::new(Vec::new()));
    let region_events = Arc::new(Mutex::new(Vec::new()));
    let (count, b, m, seen, revents) = (connections.clone(), bncs_log.clone(), mcp_log.clone(), presented.clone(), region_events.clone());
    let accept_thread = std::thread::spawn(move || {
        let mcp_connections = Arc::new(AtomicUsize::new(0));
        let joins = Arc::new(AtomicUsize::new(0));
        let mut conn_threads = Vec::new();
        while let Ok(conn) = listener.accept_conn() {
            count.fetch_add(1, Ordering::SeqCst);
            let exporter = conn.channel_binding().unwrap();
            let (b, m, mcps, script, seen, joins, revents) = (b.clone(), m.clone(), mcp_connections.clone(), script.clone(), seen.clone(), joins.clone(), revents.clone());
            conn_threads.push(std::thread::spawn(move || {
                let mut stream_threads = Vec::new();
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
                        let n = script.fixed_mcp_id.unwrap_or_else(|| mcps.fetch_add(1, Ordering::SeqCst) + 1);
                        let log = m.clone();
                        let target = script.join_endpoint.clone();
                        if let Some(regions) = script.regions.clone() {
                            let events = revents.clone();
                            stream_threads.push(std::thread::spawn(move || serve_regions_mcp(peer, n, log, target, regions, events)));
                        } else if script.strict_no_regions {
                            stream_threads.push(std::thread::spawn(move || serve_strict_phase1_mcp(peer, n, log, target)));
                        } else if script.tickets {
                            let (target, joins) = (target.expect("a ticketing gateway names its node"), joins.clone());
                            stream_threads.push(std::thread::spawn(move || serve_ticketed_mcp(peer, n, log, target, joins)));
                        } else {
                            stream_threads.push(std::thread::spawn(move || serve_mcp_with_endpoint(peer, n, log, target)));
                        }
                    } else {
                        let log = b.clone();
                        let (identity, delay, seen) = (script.identity, script.identity_delay, seen.clone());
                        stream_threads.push(std::thread::spawn(move || match identity {
                            Some(verdict) => serve_identity_bncs(peer, addr.port(), log, verdict, delay, exporter, seen),
                            None => serve_bncs(peer, addr.port(), log, 0),
                        }));
                    }
                }
                for handle in stream_threads {
                    let _ = handle.join();
                }
            }));
        }
        for handle in conn_threads {
            let _ = handle.join();
        }
    });
    Gateway { endpoint, accept_thread: Some(accept_thread), addr, fingerprint, connections, bncs_log, mcp_log, presented, region_events }
}

/// Every join answer is preceded by the `0xE4` that names the game node.
fn gateway(node: SocketAddr, node_fp: [u8; 32]) -> Gateway {
    spawn_gateway(Some((vec![node], node_fp)), None)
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
    spawn_gateway(None, Some(2))
}

fn client_config(gateway: &Gateway) -> (Config, Arc<QuicEndpoint>) {
    let client = QuicEndpoint::client_default().unwrap();
    let mut config = Config::new(gateway.addr);
    config.timeout = TIMEOUT;
    config.policy = TransportPolicy::QuicOnly;
    config.trust = Some(ServerTrust::Pinned { fingerprint: gateway.fingerprint });
    config.quic_endpoint = Some(Arc::clone(&client));
    (config, client)
}

const PROBE: Duration = Duration::from_millis(200);

/// The sign-in with the test prover, which fails the test when a challenge never comes and `challenged` is false.
fn sign_in_with_test_identity(config: Config, challenged: bool) -> RealmResult<Realm> {
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    Realm::connect_with_identity(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx, |bncs| {
        crate::realm_proof::complete_gateway_identity_with(bncs, PROBE, |nonce, exporter| {
            assert!(challenged, "a gateway that sends no challenge is never answered");
            test_presentation(nonce, exporter)
        })
    })
}

fn position(log: &[String], message: &str) -> usize {
    log.iter().position(|m| m == message).unwrap_or_else(|| panic!("{message} missing in {log:?}"))
}

#[test]
fn a_phase_two_gateway_gets_its_identity_proof_before_the_news_and_the_realm_logon() {
    let (_node_endpoint, node_addr, node_fp, node) = game_node();
    let gateway = spawn_gateway_with(Script { join_endpoint: Some((vec![node_addr], node_fp)), identity: Some(RealmIdentityResult::Ok), ..Script::default() });
    let (config, client) = client_config(&gateway);
    let mut realm = sign_in_with_test_identity(config, true).expect("sign-in through the identity proof");
    let exporter = realm.bncs.quic_conn().unwrap().channel_binding().unwrap();

    let presented = gateway.presented.lock().unwrap();
    assert_eq!(*presented, [Presented { challenge: CHALLENGE, exporter, token_len: 64, machine_hash: [7; 20], proof_len: d2r::PROOF_SIZE, bound: true }]);
    drop(presented);
    let bncs = gateway.bncs_log.lock().unwrap().clone();
    let proof = position(&bncs, "RealmIdentityProof");
    assert!(position(&bncs, "LogonResponse2") < proof, "{bncs:?}");
    for later in ["NewsInfo", "QueryRealms2", "LogonRealmEx"] {
        assert!(proof < position(&bncs, later), "{later} came before the identity proof in {bncs:?}");
    }

    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose and enter chat").is_none());
    let _ = replies.try_iter().count();
    let Reply::Joined(joined) = realm.join_game("quicgame", "", ReturnTo::Lobby, None).expect("game join") else { panic!("expected Joined") };
    let target = take_quic_target(joined.generation).expect("a QUIC join sends its target beside the ticket");
    let (name, class) = joined.ticket.character.clone().expect("the joined character");
    let logon = GameLogon { game_hash: joined.ticket.game_hash, game_token: joined.ticket.game_token, character_class: class, locale: 0, character_name: &name };
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(ProofPresentation::new(vec![0xAB; d2r::PROOF_SIZE], vec![0xCD; 64], [7; d2r::MACHINE_HASH_SIZE]));
    let session = crate::realm_proof::connect_realm_quic_with(&target, &logon, Duration::from_secs(5), None, None, false, &[], &mut build).expect("QUIC game join");
    drop(session);
    node.join().unwrap();
    assert_eq!(gateway.presented.lock().unwrap().len(), 1, "the join never asks for the identity again");
    drop((realm, client));
}

#[test]
fn every_identity_refusal_ends_the_sign_in_with_its_own_clear_text() {
    let expected = [
        (RealmIdentityResult::BadProof, "Battle.net identity verification failed. Please check your Battle.net login and try again."),
        (RealmIdentityResult::BoundToAnotherIdentity, "This realm account is bound to another Battle.net identity."),
        (RealmIdentityResult::Expired, "Battle.net identity verification expired. Please try signing in again."),
        (RealmIdentityResult::NotRequired, "This realm refused the Battle.net identity proof because it was not required."),
    ];
    for (verdict, text) in expected {
        let gateway = spawn_gateway_with(Script { identity: Some(verdict), ..Script::default() });
        let (config, _client) = client_config(&gateway);
        let error = sign_in_with_test_identity(config, true).err().expect("a refused identity ends the sign-in");
        assert!(matches!(&error, RealmError::Refused { step: "realm identity", code, info: None } if *code == verdict.as_u32()), "{error:?}");
        assert_eq!(describe(&error), text);
        let notice = crate::realm_ui::refusals::notice(&error, &Default::default());
        assert_eq!(notice, text);
        assert_eq!(CloseCause::of(&error), CloseCause::Other);
        assert!(matches!(closed(&error, &Default::default()), Reply::Closed(ref why, CloseCause::Other) if why == text));
        let shown = format!("{error} {error:?}");
        for secret in ["171", "205", "0xab", "0x11"] {
            assert!(!shown.contains(secret), "{shown}");
        }
        let bncs = gateway.bncs_log.lock().unwrap().clone();
        assert!(!bncs.iter().any(|m| matches!(m.as_str(), "NewsInfo" | "QueryRealms2" | "LogonRealmEx")), "{bncs:?}");
        assert_eq!(gateway.presented.lock().unwrap().len(), 1);
    }
}

#[test]
fn a_phase_two_gateway_refuses_a_client_without_a_battle_net_identity_in_actionable_words() {
    let gateway = spawn_gateway_with(Script { identity: Some(RealmIdentityResult::Ok), ..Script::default() });
    let (config, _client) = client_config(&gateway);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let error = Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
        .err()
        .expect("no prepared login, no proof");
    assert_eq!(describe(&error), crate::realm_proof::IDENTITY_REQUIRED_MESSAGE);
    assert_eq!(CloseCause::of(&error), CloseCause::Other);
    assert!(gateway.presented.lock().unwrap().is_empty());
}

#[test]
fn a_phase_one_gateway_sends_no_challenge_and_the_sign_in_goes_on() {
    let (_node_endpoint, node_addr, node_fp, _node) = game_node();
    let gateway = gateway(node_addr, node_fp);
    let (config, _client) = client_config(&gateway);
    let started = std::time::Instant::now();
    let mut realm = sign_in_with_test_identity(config, false).expect("a gateway without 0xE6 signs in");
    assert!(started.elapsed() < TIMEOUT, "the probe waits only its own timeout");
    assert!(realm.characters().is_ok());
    assert!(gateway.presented.lock().unwrap().is_empty());
    let bncs = gateway.bncs_log.lock().unwrap().clone();
    assert!(!bncs.iter().any(|m| m == "RealmIdentityProof"), "{bncs:?}");
}

#[test]
fn an_immediate_rejoin_on_the_same_gateway_connection_forwards_a_fresh_join_ticket() {
    let (_node_endpoint, node_addr, node_fp, _node) = game_node();
    let gateway = spawn_gateway_with(Script { join_endpoint: Some((vec![node_addr], node_fp)), identity: Some(RealmIdentityResult::Ok), tickets: true, ..Script::default() });
    let (config, _client) = client_config(&gateway);
    let mut realm = sign_in_with_test_identity(config, true).expect("sign-in through the identity proof");
    let gateway_conn = realm.bncs.quic_conn().unwrap().conn_id();
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose and enter chat").is_none());
    let _ = replies.try_iter().count();

    let Reply::Joined(first) = realm.join_game("quicgame", "", ReturnTo::Lobby, None).expect("first join") else { panic!("expected Joined") };
    let target = take_quic_target(first.generation).expect("the first target");
    assert_eq!(target.ticket, Some(vec![1; TICKET_LEN]));

    let t = std::time::Instant::now();
    while !realm.mcp_dropped {
        realm.idle_pump().expect("an MCP close during the game keeps the session");
        assert!(t.elapsed() < Duration::from_secs(10), "the MCP close was not seen");
    }
    let returned = realm.game_ended(first.generation, None, &rx, &tx, &mut later).expect("a return reply");
    assert!(matches!(returned, Reply::GameReturned(_)), "{returned:?}");

    let Reply::Joined(second) = realm.join_game("quicgame", "", ReturnTo::Lobby, None).expect("second join") else { panic!("expected Joined") };
    let target = take_quic_target(second.generation).expect("the second target");
    assert_eq!(target.ticket, Some(vec![2; TICKET_LEN]), "the second join forwards its own ticket");
    assert_eq!(realm.bncs.quic_conn().unwrap().conn_id(), gateway_conn);
    assert_eq!(gateway.connections.load(Ordering::SeqCst), 1);
    assert_eq!(gateway.presented.lock().unwrap().len(), 1, "one identity proof for the whole connection");
    let mcp = gateway.mcp_log.lock().unwrap().clone();
    assert_eq!(mcp, ["1:Startup", "1:CharList2", "1:CharLogon", "1:Motd", "1:JoinGame", "2:Startup", "2:CharLogon", "2:Motd", "2:JoinGame"]);
}

#[test]
fn delayed_phase_two_identity_challenge_completes_before_later_bncs_frames() {
    let (_node_endpoint, node_addr, node_fp, _node) = game_node();
    // Simulate a delayed 0xE6 challenge (> 500 ms) arriving under WAN jitter.
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![node_addr], node_fp)),
        identity: Some(RealmIdentityResult::Ok),
        identity_delay: Duration::from_millis(600),
        ..Script::default()
    });
    let (config, _client) = client_config(&gateway);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let realm = Realm::connect_with_identity(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx, |bncs| {
        crate::realm_proof::complete_gateway_identity_with_policy(
            bncs,
            crate::realm_proof::GATEWAY_IDENTITY_PROBE_TIMEOUT,
            true,
            test_presentation,
        )
    })
    .expect("delayed 0xE6 challenge completes cleanly");
    let bncs = gateway.bncs_log.lock().unwrap().clone();
    let proof = position(&bncs, "RealmIdentityProof");
    assert!(position(&bncs, "LogonResponse2") < proof, "{bncs:?}");
    for later in ["NewsInfo", "QueryRealms2", "LogonRealmEx"] {
        assert!(proof < position(&bncs, later), "{later} arrived before delayed 0xE6 in {bncs:?}");
    }
    drop(realm);
}

#[test]
fn require_identity_mode_fails_closed_when_gateway_never_challenges() {
    let gateway = spawn_gateway_with(Script::default());
    let (mut config, _client) = client_config(&gateway);
    config.timeout = Duration::from_millis(250);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let error = Realm::connect_with_identity(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx, |bncs| {
        crate::realm_proof::complete_gateway_identity_with_policy(bncs, Duration::from_millis(50), true, test_presentation)
    })
    .err()
    .expect("require_identity must fail closed when no 0xE6 challenge arrives");
    assert!(matches!(error, RealmError::Timeout { step: "realm identity challenge" }), "{error:?}");
}

#[test]
fn post_create_account_surfaces_identity_refusal_and_notes_account_exists() {
    let gateway = spawn_gateway_with(Script { identity: Some(RealmIdentityResult::BoundToAnotherIdentity), ..Script::default() });
    let (config, _client) = client_config(&gateway);
    let mut bncs = BncsSession::connect(config).expect("connect to Phase 2 gateway");
    bncs.create_account("newacc", "secret12").expect("account creation succeeds");
    let logon = bncs.logon("newacc", "secret12");
    let err = crate::realm_ui::login::finish_created_account_session(&mut bncs, logon, "new@example.com", false, |bncs| {
        crate::realm_proof::complete_gateway_identity_with(bncs, PROBE, test_presentation)
    })
    .expect_err("post-create identity refusal must not be swallowed");
    assert!(err.starts_with("Account created, but e-mail registration was skipped:"), "{err}");
    assert!(err.contains("This realm account is bound to another Battle.net identity."), "{err}");
    let bncs_log = gateway.bncs_log.lock().unwrap().clone();
    assert!(!bncs_log.iter().any(|m| m == "SetEmail"), "SID_SETEMAIL must not be sent after refused 0xE6: {bncs_log:?}");
}

#[test]
fn cmd_debug_redacts_game_passwords() {
    let fixture = ["game", "pass", "marker"].join("-");
    let join = Cmd::JoinGame { name: "g1".into(), password: fixture.clone(), timing: None };
    let text = format!("{join:?}");
    assert!(text.contains("g1") && text.contains("has_password: true"), "{text}");
    assert!(!text.contains(&fixture), "game pass leaked in Cmd Debug: {text}");
}

fn ping_node() -> (Arc<QuicEndpoint>, SocketAddr, [u8; 32]) {
    let identity = Identity::generate_self_signed(&["localhost".to_owned()]).unwrap();
    let fingerprint = identity.fingerprint();
    let config = ServerEndpointConfig::new(
        "127.0.0.1:0".parse().unwrap(),
        identity,
        vec![ALPN_GS.to_vec(), ALPN_PING.to_vec()],
    );
    let (endpoint, _listener) = QuicEndpoint::server(config).unwrap();
    let addr = endpoint.local_addr().unwrap();
    (endpoint, addr, fingerprint)
}

fn wait_for_region_rtt(realm: &mut Realm, tx: &Sender<Reply>, region_id: &str) {
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while !realm.region_rtts.contains_key(region_id) {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for region RTT for {region_id}");
        realm.idle_pump().expect("idle pump while probing regions");
        realm.pending_events(tx);
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn phase_one_gateway_that_disconnects_on_0xe5_succeeds_without_regions_traffic_or_stall() {
    let (_node_endpoint, node_addr, node_fp, node) = game_node();
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![node_addr], node_fp)),
        strict_no_regions: true,
        ..Script::default()
    });
    let (config, _client) = client_config(&gateway);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect to strict Phase 1 gateway");

    let char_started = std::time::Instant::now();
    let characters = realm.characters().expect("character list without 0xE5");
    realm.send(&tx, characters);
    realm.publish_regions(&tx);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("enter lobby without 0xE5").is_none());
    let char_and_lobby_elapsed = char_started.elapsed();
    assert!(
        char_and_lobby_elapsed < Duration::from_millis(450),
        "Phase 1 gateway must not incur a 500ms 0xE5 probe stall (took {char_and_lobby_elapsed:?})"
    );
    assert!(!realm.supports_regions);
    assert!(realm.last_catalog.is_empty());

    let create_reply = realm
        .handle(
            Cmd::CreateGame(NewGameRequest {
                name: "PhaseOneGame".into(),
                password: String::new(),
                description: String::new(),
                difficulty: 0,
                max_players: 8,
                level_difference: 0xff,
                preferred_region: Some("us-east".into()),
                allow_community: true,
            }),
            &rx,
            &tx,
            &mut later,
        )
        .expect("create and join on strict Phase 1 gateway");
    let Some(Reply::Joined(joined)) = create_reply else {
        panic!("expected Joined: {create_reply:?}");
    };
    let target = take_quic_target(joined.generation).expect("QUIC target");
    let (name, class) = joined.ticket.character.clone().expect("character");
    let logon = GameLogon {
        game_hash: joined.ticket.game_hash,
        game_token: joined.ticket.game_token,
        character_class: class,
        locale: 0,
        character_name: &name,
    };
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| {
        Ok(ProofPresentation::new(vec![0xAB; d2r::PROOF_SIZE], vec![0xCD; 64], [7; d2r::MACHINE_HASH_SIZE]))
    };
    let session = crate::realm_proof::connect_realm_quic_with(&target, &logon, Duration::from_secs(5), None, None, false, &[], &mut build)
        .expect("QUIC game join");
    drop(session);
    node.join().unwrap();

    let returned = realm.game_ended(joined.generation, None, &rx, &tx, &mut later).expect("return to lobby");
    assert!(matches!(returned, Reply::GameReturned(_)), "{returned:?}");
    drop(realm);

    let mcp = gateway.mcp_log.lock().unwrap().clone();
    assert!(!mcp.iter().any(|m| m.contains("RealmRegions")), "Phase 1 gateway must never receive 0xE5: {mcp:?}");
    assert_eq!(mcp, ["1:Startup", "1:CharList2", "1:CharLogon", "1:Motd", "1:CreateGame", "1:JoinGame", "1:Motd"]);
}

#[test]
fn auto_create_game_and_play_private_send_preference_with_measured_rtts_and_no_community() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![ping_addr], ping_fp)),
        regions: Some(RegionScript {
            catalog: vec![
                msrv::RegionBucket {
                    region_id: "us-east".into(),
                    label: "US East".into(),
                    tier: msrv::REGION_TIER_OFFICIAL,
                    player_hosted: false,
                    host_name: String::new(),
                    probe_addrs: vec![ping_addr],
                    active_games: 1,
                    free_seats: 15,
                },
                msrv::RegionBucket {
                    region_id: "comm-host".into(),
                    label: "Community EU".into(),
                    tier: msrv::REGION_TIER_COMMUNITY,
                    player_hosted: true,
                    host_name: "HostAlpha".into(),
                    probe_addrs: vec![ping_addr],
                    active_games: 1,
                    free_seats: 7,
                },
            ],
            push_catalog_on_startup: true,
            ..RegionScript::default()
        }),
        ..Script::default()
    });
    let (config, _client) = client_config(&gateway);
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect");
    assert!(!realm.supports_regions);
    assert!(!gateway.mcp_log.lock().unwrap().iter().any(|m| m.contains("RealmRegions")));
    let characters = realm.characters().expect("characters");
    assert!(realm.supports_regions, "server-pushed 0xE5 RegionsCatalog activates supports_regions");
    assert!(!gateway.mcp_log.lock().unwrap().iter().any(|m| m.contains("RealmRegions")));
    realm.send(&tx, characters);
    realm.publish_regions(&tx);
    wait_for_region_rtt(&mut realm, &tx, "us-east");

    let region_options = replies
        .try_iter()
        .filter_map(|r| match r {
            Reply::Regions(opts) => Some(opts),
            _ => None,
        })
        .last()
        .expect("Regions reply");
    assert_eq!(region_options[0], RegionOption::auto());
    assert_eq!(region_options[1].id.as_deref(), Some("us-east"));
    assert!(region_options[1].rtt_ms.is_some());
    assert_eq!(region_options[2].id.as_deref(), Some("comm-host"));
    assert!(region_options[2].player_hosted && region_options[2].rtt_ms.is_some());

    let mut later = Vec::new();
    let private_reply = realm
        .handle(
            Cmd::PlayPrivate {
                character: "PleaseWork".into(),
                difficulty: 0,
                timing: None,
                region: RegionPreference { preferred_region: None, allow_community: true },
            },
            &rx,
            &tx,
            &mut later,
        )
        .expect("play private");
    let Some(Reply::Joined(private_joined)) = private_reply else {
        panic!("expected Joined from PlayPrivate: {private_reply:?}");
    };
    let events = std::mem::take(&mut *gateway.region_events.lock().unwrap());
    assert_eq!(events.len(), 2, "{events:?}");
    match (&events[0], &events[1]) {
        (
            RegionMcpEvent::CreateGamePreference { request_id: pref_id, preferred_region, allow_community, client_rtts },
            RegionMcpEvent::CreateGame { request_id: create_id, .. },
        ) => {
            assert_eq!(pref_id, create_id);
            assert_eq!(preferred_region, &None);
            assert!(!allow_community, "Auto PlayPrivate must never allow community nodes");
            assert!(client_rtts.iter().any(|(id, ms)| id == "us-east" && *ms >= 1), "{client_rtts:?}");
        }
        other => panic!("unexpected PlayPrivate MCP order: {other:?}"),
    }

    let returned = realm.game_ended(private_joined.generation, None, &rx, &tx, &mut later).expect("return");
    assert!(matches!(returned, Reply::GameReturned(_)), "{returned:?}");
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());
    assert!(
        gateway.mcp_log.lock().unwrap().iter().any(|m| m == "2:RealmRegions"),
        "Lobby entry refreshes catalog via 0xE5 RequestCatalog once supports_regions is active"
    );
    wait_for_region_rtt(&mut realm, &tx, "us-east");

    let lobby_reply = realm
        .handle(
            Cmd::CreateGame(NewGameRequest {
                name: "AutoLobby".into(),
                password: String::new(),
                description: String::new(),
                difficulty: 0,
                max_players: 8,
                level_difference: 0xff,
                preferred_region: None,
                allow_community: true,
            }),
            &rx,
            &tx,
            &mut later,
        )
        .expect("create game");
    assert!(matches!(lobby_reply, Some(Reply::Joined(_))), "{lobby_reply:?}");
    let events = gateway.region_events.lock().unwrap().clone();
    assert_eq!(events.len(), 2, "{events:?}");
    match (&events[0], &events[1]) {
        (
            RegionMcpEvent::CreateGamePreference { request_id: pref_id, preferred_region, allow_community, client_rtts },
            RegionMcpEvent::CreateGame { request_id: create_id, game_name },
        ) => {
            assert_eq!(pref_id, create_id);
            assert_eq!(game_name, "AutoLobby");
            assert_eq!(preferred_region, &None);
            assert!(!allow_community, "Auto CreateGame must never allow community nodes");
            assert!(client_rtts.iter().any(|(id, ms)| id == "us-east" && *ms >= 1), "{client_rtts:?}");
        }
        other => panic!("unexpected CreateGame MCP order: {other:?}"),
    }
    drop(realm);
    ping_ep.close();
}

#[test]
fn explicit_community_selection_sends_allow_community_preference_before_create_game() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![ping_addr], ping_fp)),
        regions: Some(RegionScript {
            catalog: vec![
                msrv::RegionBucket {
                    region_id: "us-east".into(),
                    label: "US East".into(),
                    tier: msrv::REGION_TIER_OFFICIAL,
                    player_hosted: false,
                    host_name: String::new(),
                    probe_addrs: vec![ping_addr],
                    active_games: 1,
                    free_seats: 15,
                },
                msrv::RegionBucket {
                    region_id: "comm-eu".into(),
                    label: "EU Community".into(),
                    tier: msrv::REGION_TIER_COMMUNITY,
                    player_hosted: true,
                    host_name: "EuroHost".into(),
                    probe_addrs: vec![ping_addr],
                    active_games: 1,
                    free_seats: 7,
                },
            ],
            push_catalog_on_startup: true,
            ..RegionScript::default()
        }),
        ..Script::default()
    });
    let (config, _client) = client_config(&gateway);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect");
    assert!(!gateway.mcp_log.lock().unwrap().iter().any(|m| m.contains("RealmRegions")));
    let characters = realm.characters().expect("characters");
    assert!(realm.supports_regions);
    realm.send(&tx, characters);
    wait_for_region_rtt(&mut realm, &tx, "comm-eu");

    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());
    assert!(gateway.mcp_log.lock().unwrap().iter().any(|m| m == "1:RealmRegions"));
    let reply = realm
        .handle(
            Cmd::CreateGame(NewGameRequest {
                name: "CommGame".into(),
                password: String::new(),
                description: String::new(),
                difficulty: 0,
                max_players: 8,
                level_difference: 0xff,
                preferred_region: Some("comm-eu".into()),
                allow_community: true,
            }),
            &rx,
            &tx,
            &mut later,
        )
        .expect("create community game");
    assert!(matches!(reply, Some(Reply::Joined(_))), "{reply:?}");
    let events = gateway.region_events.lock().unwrap().clone();
    assert_eq!(events.len(), 2, "{events:?}");
    match (&events[0], &events[1]) {
        (
            RegionMcpEvent::CreateGamePreference { request_id: pref_id, preferred_region, allow_community, client_rtts },
            RegionMcpEvent::CreateGame { request_id: create_id, game_name },
        ) => {
            assert_eq!(pref_id, create_id);
            assert_eq!(game_name, "CommGame");
            assert_eq!(preferred_region.as_deref(), Some("comm-eu"));
            assert!(*allow_community);
            assert!(client_rtts.iter().any(|(id, ms)| id == "comm-eu" && *ms >= 1), "{client_rtts:?}");
        }
        other => panic!("unexpected community CreateGame order: {other:?}"),
    }
    drop(realm);
    ping_ep.close();
}

#[test]
fn lobby_game_list_joins_game_meta_catalog_label_and_live_ping() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![ping_addr], ping_fp)),
        regions: Some(RegionScript {
            catalog: vec![msrv::RegionBucket {
                region_id: "comm-eu".into(),
                label: "EU Community".into(),
                tier: msrv::REGION_TIER_COMMUNITY,
                player_hosted: true,
                host_name: "EuroHost".into(),
                probe_addrs: vec![ping_addr],
                active_games: 1,
                free_seats: 7,
            }],
            game_meta: vec![msrv::GameRegionMeta {
                game_name: "BaalHost1".into(),
                region_id: "comm-eu".into(),
                player_hosted: true,
                host_name: "EuroHost".into(),
            }],
            games: vec![("baalhost1".into(), 3)],
            push_catalog_on_startup: true,
            timeout_catalog_from_conn: None,
        }),
        ..Script::default()
    });
    let (config, _client) = client_config(&gateway);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect");
    assert!(!gateway.mcp_log.lock().unwrap().iter().any(|m| m.contains("RealmRegions")));
    let characters = realm.characters().expect("characters");
    assert!(realm.supports_regions);
    realm.send(&tx, characters);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());
    assert!(gateway.mcp_log.lock().unwrap().iter().any(|m| m == "1:RealmRegions"));
    wait_for_region_rtt(&mut realm, &tx, "comm-eu");

    let reply = realm.handle(Cmd::ListGames, &rx, &tx, &mut later).expect("list games");
    let Some(Reply::Games(rows)) = reply else {
        panic!("expected Games reply: {reply:?}");
    };
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].name, "baalhost1");
    assert_eq!(rows[0].players, 3);
    assert!(rows[0].player_hosted);
    assert_eq!(rows[0].host_name, "EuroHost");
    assert_eq!(rows[0].region_label, "EU Community");
    assert!(rows[0].ping_ms.is_some_and(|ms| ms >= 1 && ms < 800), "{rows:?}");
    drop(realm);
    ping_ep.close();
}

#[test]
fn transient_catalog_timeout_after_relogon_preserves_last_catalog_and_region_support() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![ping_addr], ping_fp)),
        regions: Some(RegionScript {
            catalog: vec![msrv::RegionBucket {
                region_id: "us-east".into(),
                label: "US East".into(),
                tier: msrv::REGION_TIER_OFFICIAL,
                player_hosted: false,
                host_name: String::new(),
                probe_addrs: vec![ping_addr],
                active_games: 1,
                free_seats: 15,
            }],
            push_catalog_on_startup: true,
            timeout_catalog_from_conn: Some(2),
            ..RegionScript::default()
        }),
        ..Script::default()
    });
    let (config, _client) = client_config(&gateway);
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect");
    let characters = realm.characters().expect("characters");
    realm.send(&tx, characters);
    realm.publish_regions(&tx);
    assert!(realm.supports_regions && realm.session_has_catalog);
    assert_eq!(realm.last_catalog.len(), 1);
    let _ = replies.try_iter().count();

    // Bound the simulated timeout on the reopened MCP session.
    realm.config.timeout = Duration::from_millis(400);
    let mut later = Vec::new();
    let back = realm.handle(Cmd::BackToCharacters, &rx, &tx, &mut later).expect("back to characters");
    assert!(matches!(back, Some(Reply::Characters(_))), "{back:?}");
    realm.publish_regions(&tx);

    assert!(realm.supports_regions, "transient timeout must not clear supports_regions");
    assert!(!realm.session_has_catalog, "session 2 never received a catalog");
    assert_eq!(realm.last_catalog.len(), 1, "transient timeout must not wipe last_catalog");
    assert_eq!(realm.last_catalog[0].region_id, "us-east");
    let cleared_regions = replies
        .try_iter()
        .any(|r| matches!(r, Reply::Regions(opts) if opts.is_empty()));
    assert!(!cleared_regions, "transient timeout must not emit empty Reply::Regions");
    drop(realm);
    ping_ep.close();
}

#[test]
fn lobby_failed_game_logon_preserves_session_and_allows_immediate_rejoin() {
    let node_addr: SocketAddr = "127.0.0.1:4000".parse().unwrap();
    let node_fp = [0x42; 32];
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![node_addr], node_fp)),
        identity: Some(RealmIdentityResult::Ok),
        strict_no_regions: true,
        ..Script::default()
    });
    let (config, client) = client_config(&gateway);
    let mut realm = sign_in_with_test_identity(config, true).expect("sign in over QUIC");
    let gateway_conn = realm.bncs.quic_conn().unwrap().conn_id();
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("enter lobby").is_none());
    let _ = replies.try_iter().count();

    let first_reply = realm
        .handle(
            Cmd::CreateGame(NewGameRequest {
                name: "LobbyFail1".into(),
                password: String::new(),
                description: String::new(),
                difficulty: 0,
                max_players: 8,
                level_difference: 0xff,
                preferred_region: None,
                allow_community: false,
            }),
            &rx,
            &tx,
            &mut later,
        )
        .expect("first lobby game create");
    let Some(Reply::Joined(first)) = first_reply else {
        panic!("expected first Joined reply: {first_reply:?}");
    };
    assert_eq!(first.destination, ReturnTo::Lobby);
    // Take and drop the stashed target without dialing D2GS to simulate a failed game-server logon.
    let first_target = take_quic_target(first.generation).expect("first join stashes QUIC target");
    assert_eq!((first_target.candidates.as_slice(), first_target.node_fp), ([node_addr].as_slice(), node_fp));
    assert!(Arc::ptr_eq(&first_target.endpoint, &client));
    assert!(take_quic_target(first.generation).is_none());
    drop(first_target);
    let _ = replies.try_iter().count();

    let ended = realm
        .handle(Cmd::GameEnded { generation: first.generation, confirmed_act: None }, &rx, &tx, &mut later)
        .expect("return to lobby after failed game logon");
    let Some(Reply::GameReturned(returned)) = ended else {
        panic!("expected GameReturned after failed lobby logon: {ended:?}");
    };
    assert_eq!(returned.key(), (first.generation, ReturnTo::Lobby));
    assert!(!realm.game_returns.active());
    assert_eq!(realm.bncs.state(), BncsState::InChat);
    assert_eq!(realm.channel.as_deref(), Some("Diablo II"));
    assert!(realm.mcp().unwrap().is_quic());
    assert_eq!(realm.mcp().unwrap().state(), McpState::CharacterChosen);
    assert_eq!(realm.bncs.quic_conn().unwrap().conn_id(), gateway_conn);
    assert_eq!(gateway.connections.load(Ordering::SeqCst), 1);

    let emitted: Vec<Reply> = replies.try_iter().collect();
    assert!(!emitted.iter().any(|r| matches!(r, Reply::Closed(..))), "failed logon must not close session: {emitted:?}");
    assert!(emitted.iter().any(|r| matches!(r, Reply::Channel(ch) if ch == "Diablo II")), "lobby channel must be restored: {emitted:?}");
    assert!(emitted.iter().any(|r| matches!(r, Reply::Users(users) if !users.is_empty())), "lobby users must be restored: {emitted:?}");

    let second_reply = realm
        .handle(
            Cmd::JoinGame { name: "LobbyRetry2".into(), password: String::new(), timing: None },
            &rx,
            &tx,
            &mut later,
        )
        .expect("immediate lobby rejoin after failed logon");
    let Some(Reply::Joined(second)) = second_reply else {
        panic!("expected second Joined reply: {second_reply:?}");
    };
    assert_eq!(second.destination, ReturnTo::Lobby);
    assert_ne!(second.generation, first.generation);
    let second_target = take_quic_target(second.generation).expect("second join stashes fresh QUIC target");
    assert_eq!((second_target.candidates.as_slice(), second_target.node_fp), ([node_addr].as_slice(), node_fp));
    assert!(Arc::ptr_eq(&second_target.endpoint, &client));
    assert_eq!(realm.bncs.quic_conn().unwrap().conn_id(), gateway_conn);
    assert_eq!(gateway.connections.load(Ordering::SeqCst), 1);
    assert_eq!(gateway.presented.lock().unwrap().len(), 1, "identity proof must not re-run");
    drop((second_target, realm, client));

    let bncs = gateway.bncs_log.lock().unwrap().clone();
    assert_eq!(bncs.iter().filter(|m| *m == "AuthInfo").count(), 1, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "AuthCheck").count(), 1, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "LogonResponse2").count(), 1, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "EnterChat").count(), 2, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "LeaveGame").count(), 1, "{bncs:?}");
    let mcp = gateway.mcp_log.lock().unwrap().clone();
    assert_eq!(mcp, ["1:Startup", "1:CharList2", "1:CharLogon", "1:Motd", "1:CreateGame", "1:JoinGame", "1:Motd", "1:JoinGame"]);
}

#[test]
fn play_private_failed_game_logon_preserves_session_and_allows_immediate_rejoin() {
    let node_addr: SocketAddr = "127.0.0.1:4000".parse().unwrap();
    let node_fp = [0x43; 32];
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![node_addr], node_fp)),
        identity: Some(RealmIdentityResult::Ok),
        strict_no_regions: true,
        ..Script::default()
    });
    let (config, client) = client_config(&gateway);
    let mut realm = sign_in_with_test_identity(config, true).expect("sign in over QUIC");
    let gateway_conn = realm.bncs.quic_conn().unwrap().conn_id();
    let (tx, replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let characters = realm.characters().expect("character list");
    realm.send(&tx, characters);
    let _ = replies.try_iter().count();
    let mut later = Vec::new();

    let first_reply = realm
        .handle(
            Cmd::PlayPrivate {
                character: "PleaseWork".into(),
                difficulty: 0,
                timing: None,
                region: RegionPreference::default(),
            },
            &rx,
            &tx,
            &mut later,
        )
        .expect("first PlayPrivate");
    let Some(Reply::Joined(first)) = first_reply else {
        panic!("expected first Joined from PlayPrivate: {first_reply:?}");
    };
    assert_eq!(first.destination, ReturnTo::CharacterSelect);
    // Take and drop the stashed target without dialing D2GS to simulate a failed game-server logon.
    let first_target = take_quic_target(first.generation).expect("first PlayPrivate stashes QUIC target");
    assert_eq!((first_target.candidates.as_slice(), first_target.node_fp), ([node_addr].as_slice(), node_fp));
    assert!(Arc::ptr_eq(&first_target.endpoint, &client));
    assert!(take_quic_target(first.generation).is_none());
    drop(first_target);
    let _ = replies.try_iter().count();

    let ended = realm
        .handle(Cmd::GameEnded { generation: first.generation, confirmed_act: None }, &rx, &tx, &mut later)
        .expect("return to character select after failed PlayPrivate logon");
    let Some(Reply::GameReturned(returned)) = ended else {
        panic!("expected GameReturned after failed PlayPrivate logon: {ended:?}");
    };
    assert_eq!(returned.key(), (first.generation, ReturnTo::CharacterSelect));
    let rows = returned.rows.as_ref().expect("CharacterSelect return carries roster rows");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].0.name, "PleaseWork");
    assert_eq!(rows[0].1, 0);
    assert!(!realm.game_returns.active());
    assert!(realm.chosen.is_none());
    assert!(realm.mcp().unwrap().is_quic());
    assert_eq!(realm.mcp().unwrap().state(), McpState::Started);
    assert_eq!(realm.bncs.quic_conn().unwrap().conn_id(), gateway_conn);
    assert_eq!(gateway.connections.load(Ordering::SeqCst), 1);

    let emitted: Vec<Reply> = replies.try_iter().collect();
    assert!(!emitted.iter().any(|r| matches!(r, Reply::Closed(..))), "failed logon must not close session: {emitted:?}");

    let second_reply = realm
        .handle(
            Cmd::PlayPrivate {
                character: "PleaseWork".into(),
                difficulty: 0,
                timing: None,
                region: RegionPreference::default(),
            },
            &rx,
            &tx,
            &mut later,
        )
        .expect("immediate second PlayPrivate after failed logon");
    let Some(Reply::Joined(second)) = second_reply else {
        panic!("expected second Joined from PlayPrivate: {second_reply:?}");
    };
    assert_eq!(second.destination, ReturnTo::CharacterSelect);
    assert_ne!(second.generation, first.generation);
    let second_target = take_quic_target(second.generation).expect("second PlayPrivate stashes fresh QUIC target");
    assert_eq!((second_target.candidates.as_slice(), second_target.node_fp), ([node_addr].as_slice(), node_fp));
    assert!(Arc::ptr_eq(&second_target.endpoint, &client));
    assert_eq!(realm.bncs.quic_conn().unwrap().conn_id(), gateway_conn);
    assert_eq!(gateway.connections.load(Ordering::SeqCst), 1);
    assert_eq!(gateway.presented.lock().unwrap().len(), 1, "identity proof must not re-run");
    drop((second_target, realm, client));

    let bncs = gateway.bncs_log.lock().unwrap().clone();
    assert_eq!(bncs.iter().filter(|m| *m == "AuthInfo").count(), 1, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "AuthCheck").count(), 1, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "LogonResponse2").count(), 1, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "LogonRealmEx").count(), 2, "{bncs:?}");
    assert_eq!(bncs.iter().filter(|m| *m == "LeaveGame").count(), 1, "{bncs:?}");
    let mcp = gateway.mcp_log.lock().unwrap().clone();
    assert_eq!(
        mcp,
        [
            "1:Startup",
            "1:CharList2",
            "1:CharLogon",
            "1:CreateGame",
            "1:JoinGame",
            "2:Startup",
            "2:CharList2",
            "2:CharLogon",
            "2:CreateGame",
            "2:JoinGame",
        ]
    );
}

#[test]
fn dual_stack_client_probes_d2rc_and_registers_alt_reach_addr_on_startup_and_refresh() {
    use d2_transport::quic::{
        ECHO_DEFAULT_MAX_AGE_SECS, ECHO_DEFAULT_MAX_FUTURE_SKEW_SECS, ReachEchoAttestation,
        verify_echo_attestation,
    };
    use std::net::{Ipv4Addr, Ipv6Addr};

    let echo_key = [0x42u8; 32];
    let (_node_endpoint, node_addr, node_fp, _node) = game_node();
    let gateway = spawn_gateway_with(Script {
        bind_addr: Some("[::]:0".parse().unwrap()),
        reach_echo_key: Some(echo_key),
        join_endpoint: Some((vec![node_addr], node_fp)),
        regions: Some(RegionScript {
            catalog: vec![msrv::RegionBucket {
                region_id: "us-east".into(),
                label: "US East".into(),
                tier: msrv::REGION_TIER_OFFICIAL,
                player_hosted: false,
                host_name: String::new(),
                probe_addrs: Vec::new(),
                active_games: 1,
                free_seats: 15,
            }],
            push_catalog_on_startup: true,
            ..RegionScript::default()
        }),
        ..Script::default()
    });
    assert!(gateway.addr.is_ipv6(), "expected dual-stack gateway [::]:0, got {}", gateway.addr);

    let client = QuicEndpoint::client_default().unwrap();
    let client_local = client.local_addr().unwrap();
    assert!(client_local.is_ipv6(), "expected dual-stack client [::]:0, got {client_local}");

    let gateway_v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), gateway.addr.port());
    let gateway_v4 = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), gateway.addr.port());
    let expected_client_v4 = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), client_local.port());

    let mut config = Config::new(gateway_v6);
    config.server_candidates = vec![gateway_v6, gateway_v4];
    config.timeout = TIMEOUT;
    config.policy = TransportPolicy::QuicOnly;
    config.trust = Some(ServerTrust::Pinned { fingerprint: gateway.fingerprint });
    config.quic_endpoint = Some(Arc::clone(&client));

    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect over IPv6 to dual-stack gateway");
    assert_eq!(
        d2_transport::udp::canonical_addr(realm.mcp().unwrap().peer_addr().unwrap()),
        gateway_v6
    );

    let _characters = realm.characters().expect("character list + pushed catalog");
    assert!(realm.mcp().unwrap().supports_regions());
    assert!(realm.last_alt_reach_at.is_some(), "startup catalog should trigger D2RC probe");

    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());

    let alt_events = || -> Vec<ReachEchoAttestation> {
        gateway
            .region_events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|ev| match ev {
                RegionMcpEvent::AltReachAddr { observed_addr, issued_unix_secs, hmac } => Some(ReachEchoAttestation {
                    observed_addr: *observed_addr,
                    issued_unix_secs: *issued_unix_secs,
                    hmac: *hmac,
                }),
                _ => None,
            })
            .collect()
    };

    let first = alt_events();
    assert_eq!(first.len(), 1, "expected one AltReachAddr after startup catalog: {first:?}");
    assert_eq!(first[0].observed_addr, expected_client_v4);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!(verify_echo_attestation(
        &echo_key,
        &first[0],
        now,
        ECHO_DEFAULT_MAX_AGE_SECS,
        ECHO_DEFAULT_MAX_FUTURE_SKEW_SECS,
    ));

    let Reply::Joined(first_join) = realm.join_game("dual1", "", ReturnTo::Lobby, None).expect("first join") else {
        panic!("expected Joined");
    };
    let _ = take_quic_target(first_join.generation);
    assert_eq!(alt_events().len(), 1, "fresh (<60s) AltReachAddr must not re-probe on immediate join");

    let returned = realm.game_ended(first_join.generation, None, &rx, &tx, &mut later).expect("return");
    assert!(matches!(returned, Reply::GameReturned(_)));
    realm.last_alt_reach_at = Some(std::time::Instant::now() - Duration::from_secs(61));
    let Reply::Joined(second_join) = realm.join_game("dual2", "", ReturnTo::Lobby, None).expect("refreshed join") else {
        panic!("expected Joined");
    };
    let _ = take_quic_target(second_join.generation);

    let refreshed = alt_events();
    assert_eq!(refreshed.len(), 2, "stale (>60s) AltReachAddr must refresh before join_game_ex");
    assert_eq!(refreshed[1].observed_addr, expected_client_v4);
    let now2 = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    assert!(verify_echo_attestation(
        &echo_key,
        &refreshed[1],
        now2,
        ECHO_DEFAULT_MAX_AGE_SECS,
        ECHO_DEFAULT_MAX_FUTURE_SKEW_SECS,
    ));

    let returned2 = realm.game_ended(second_join.generation, None, &rx, &tx, &mut later).expect("return 2");
    assert!(matches!(returned2, Reply::GameReturned(_)));
    realm.relogon_realm(&rx, &mut later).expect("relogon resets alt reach timer");
    assert!(realm.last_alt_reach_at.is_none());
    drop(realm);
}

#[test]
fn phase_one_dual_stack_gateway_skips_d2rc_and_never_receives_alt_reach_addr() {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let (_node_endpoint, node_addr, node_fp, _node) = game_node();
    let gateway = spawn_gateway_with(Script {
        bind_addr: Some("[::]:0".parse().unwrap()),
        reach_echo_key: Some([0x77u8; 32]),
        join_endpoint: Some((vec![node_addr], node_fp)),
        strict_no_regions: true,
        ..Script::default()
    });
    let client = QuicEndpoint::client_default().unwrap();
    let gateway_v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), gateway.addr.port());
    let gateway_v4 = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), gateway.addr.port());

    let mut config = Config::new(gateway_v6);
    config.server_candidates = vec![gateway_v6, gateway_v4];
    config.timeout = TIMEOUT;
    config.policy = TransportPolicy::QuicOnly;
    config.trust = Some(ServerTrust::Pinned { fingerprint: gateway.fingerprint });
    config.quic_endpoint = Some(client);

    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect to dual-stack strict Phase 1 gateway");
    let _characters = realm.characters().expect("characters");
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());
    assert!(!realm.mcp().unwrap().supports_regions());
    assert!(realm.last_alt_reach_at.is_none());

    let started = std::time::Instant::now();
    assert!(!crate::realm_proof::probe_and_register_alt_reach_addr(
        realm.mcp_mut().unwrap(),
        &[gateway_v6, gateway_v4],
        crate::realm_proof::ALT_REACH_PROBE_TIMEOUT,
    ));
    assert!(started.elapsed() < Duration::from_millis(100));

    let Reply::Joined(joined) = realm.join_game("p1dual", "", ReturnTo::Lobby, None).expect("join without 0xE5") else {
        panic!("expected Joined");
    };
    let _ = take_quic_target(joined.generation);
    drop(realm);

    let mcp = gateway.mcp_log.lock().unwrap().clone();
    assert!(!mcp.iter().any(|m| m.contains("RealmRegions")), "Phase 1 gateway must never receive 0xE5: {mcp:?}");
}

#[test]
fn phase_two_gateway_without_d2rc_times_out_cleanly_without_sending_alt_reach_addr() {
    use std::net::{Ipv4Addr, Ipv6Addr};

    let (_node_endpoint, node_addr, node_fp, _node) = game_node();
    let gateway = spawn_gateway_with(Script {
        bind_addr: Some("[::]:0".parse().unwrap()),
        reach_echo_key: None,
        join_endpoint: Some((vec![node_addr], node_fp)),
        regions: Some(RegionScript {
            catalog: vec![msrv::RegionBucket {
                region_id: "us-east".into(),
                label: "US East".into(),
                tier: msrv::REGION_TIER_OFFICIAL,
                player_hosted: false,
                host_name: String::new(),
                probe_addrs: Vec::new(),
                active_games: 1,
                free_seats: 15,
            }],
            push_catalog_on_startup: true,
            ..RegionScript::default()
        }),
        ..Script::default()
    });
    let client = QuicEndpoint::client_default().unwrap();
    let gateway_v6 = SocketAddr::new(Ipv6Addr::LOCALHOST.into(), gateway.addr.port());
    let gateway_v4 = SocketAddr::new(Ipv4Addr::LOCALHOST.into(), gateway.addr.port());

    let mut config = Config::new(gateway_v6);
    config.server_candidates = vec![gateway_v6, gateway_v4];
    config.timeout = TIMEOUT;
    config.policy = TransportPolicy::QuicOnly;
    config.trust = Some(ServerTrust::Pinned { fingerprint: gateway.fingerprint });
    config.quic_endpoint = Some(client);

    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect to Phase 2 gateway without D2RC");
    let _characters = realm.characters().expect("characters");
    assert!(realm.mcp().unwrap().supports_regions());
    assert!(realm.last_alt_reach_at.is_some(), "timed-out probe still records cooldown timestamp");

    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());

    let join_started = std::time::Instant::now();
    let Reply::Joined(joined) = realm.join_game("nod2rc", "", ReturnTo::Lobby, None).expect("join succeeds without D2RC") else {
        panic!("expected Joined");
    };
    let _ = take_quic_target(joined.generation);
    assert!(
        join_started.elapsed() < Duration::from_millis(450),
        "join within cooldown must not stall on D2RC timeout again (took {:?})",
        join_started.elapsed()
    );

    let has_alt = gateway
        .region_events
        .lock()
        .unwrap()
        .iter()
        .any(|ev| matches!(ev, RegionMcpEvent::AltReachAddr { .. }));
    assert!(!has_alt, "gateway without D2RC must never receive 0xE5 AltReachAddr");
    drop(realm);
}

fn official_bucket(region_id: &str, probe_addrs: Vec<SocketAddr>) -> msrv::RegionBucket {
    msrv::RegionBucket {
        region_id: region_id.into(),
        label: region_id.into(),
        tier: msrv::REGION_TIER_OFFICIAL,
        player_hosted: false,
        host_name: String::new(),
        probe_addrs,
        active_games: 0,
        free_seats: 16,
    }
}

fn realm_in_lobby(catalog: Vec<msrv::RegionBucket>, join: (SocketAddr, [u8; 32])) -> (Gateway, Realm) {
    let gateway = spawn_gateway_with(Script {
        join_endpoint: Some((vec![join.0], join.1)),
        regions: Some(RegionScript { catalog, push_catalog_on_startup: true, ..RegionScript::default() }),
        ..Script::default()
    });
    let (config, _client) = client_config(&gateway);
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let mut realm =
        Realm::connect_with_config(config, "quic-realm", "loopacc", "loopback-only".into(), false, false, None, &rx, &tx)
            .expect("connect");
    let characters = realm.characters().expect("characters");
    realm.send(&tx, characters);
    let mut later = Vec::new();
    assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());
    (gateway, realm)
}

fn create_lobby_game(realm: &mut Realm, name: &str, preferred_region: Option<&str>) -> JoinedGame {
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let request = NewGameRequest {
        name: name.into(),
        password: String::new(),
        description: String::new(),
        difficulty: 0,
        max_players: 8,
        level_difference: 0xff,
        preferred_region: preferred_region.map(Into::into),
        allow_community: false,
    };
    let reply = realm.handle(Cmd::CreateGame(request), &rx, &tx, &mut Vec::new()).expect("create game");
    let Some(Reply::Joined(joined)) = reply else {
        panic!("expected Joined: {reply:?}");
    };
    let _ = take_quic_target(joined.generation);
    joined
}

fn sent_rtts(gateway: &Gateway) -> Vec<Vec<String>> {
    gateway
        .region_events
        .lock()
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            RegionMcpEvent::CreateGamePreference { client_rtts, .. } => {
                Some(client_rtts.iter().map(|(id, _)| id.clone()).collect())
            }
            _ => None,
        })
        .collect()
}

#[test]
fn auto_create_right_after_catalog_waits_for_the_initial_region_probe() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let catalog = vec![
        official_bucket("aa-dead", vec![silent.local_addr().unwrap()]),
        official_bucket("us-east", vec![ping_addr]),
    ];
    let (gateway, mut realm) = realm_in_lobby(catalog, (ping_addr, ping_fp));
    assert!(realm.region_rtts.is_empty(), "the probe pass must still be in flight");
    create_lobby_game(&mut realm, "QuickAuto", None);
    assert_eq!(sent_rtts(&gateway), [["us-east"]]);
    drop(realm);
    ping_ep.close();
}

#[test]
fn auto_create_after_a_game_that_interrupted_the_first_probe_waits_for_rtts() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let catalog = vec![
        official_bucket("aa-dead", vec![silent.local_addr().unwrap()]),
        official_bucket("us-east", vec![ping_addr]),
    ];
    let (gateway, mut realm) = realm_in_lobby(catalog, (ping_addr, ping_fp));
    let first = create_lobby_game(&mut realm, "Explicit", Some("us-east"));
    assert!(realm.region_rtts.is_empty(), "explicit region must not wait for the probe");
    let (tx, _replies) = std::sync::mpsc::channel();
    let (_cmds, rx) = std::sync::mpsc::channel();
    let returned = realm.game_ended(first.generation, None, &rx, &tx, &mut Vec::new()).expect("return");
    assert!(matches!(returned, Reply::GameReturned(_)), "{returned:?}");
    create_lobby_game(&mut realm, "ReCreate", None);
    assert_eq!(sent_rtts(&gateway), [vec![], vec!["us-east".to_string()]]);
    drop(realm);
    ping_ep.close();
}

#[test]
fn region_preference_wait_is_bounded_and_skipped_when_it_cannot_help() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let silent_addr = silent.local_addr().unwrap();
    let auto = || RegionPreference { preferred_region: None, allow_community: false };
    let timed = |realm: &mut Realm, region| {
        let started = std::time::Instant::now();
        realm.send_create_game_preference_if_quic(region).expect("preference");
        started.elapsed()
    };

    let two_silent = vec![official_bucket("aa-dead", vec![silent_addr]), official_bucket("bb-dead", vec![silent_addr])];
    let (_gateway, mut realm) = realm_in_lobby(two_silent.clone(), (ping_addr, ping_fp));
    let first = timed(&mut realm, auto());
    assert!(first < Duration::from_millis(1500), "silent probes must stay bounded: {first:?}");
    let settled = timed(&mut realm, auto());
    assert!(settled < Duration::from_millis(200), "a finished pass must not be waited for again: {settled:?}");

    let (_gateway, mut realm) = realm_in_lobby(two_silent, (ping_addr, ping_fp));
    let explicit = timed(&mut realm, RegionPreference { preferred_region: Some("bb-dead".into()), allow_community: false });
    assert!(explicit < Duration::from_millis(200), "explicit region waited: {explicit:?}");

    let single = vec![official_bucket("aa-dead", vec![silent_addr]), official_bucket("no-probe", Vec::new())];
    let (_gateway, mut realm) = realm_in_lobby(single, (ping_addr, ping_fp));
    let elapsed = timed(&mut realm, auto());
    assert!(elapsed < Duration::from_millis(200), "single probeable region waited: {elapsed:?}");
    drop(realm);
    ping_ep.close();
}

#[test]
fn a_probe_pass_with_no_answers_keeps_the_previous_rtts() {
    let (ping_ep, ping_addr, ping_fp) = ping_node();
    let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let silent_addr = silent.local_addr().unwrap();
    let catalog = vec![official_bucket("aa-dead", vec![silent_addr]), official_bucket("bb-dead", vec![silent_addr])];
    let (_gateway, mut realm) = realm_in_lobby(catalog, (ping_addr, ping_fp));
    realm.region_rtts.insert("bb-dead".into(), 7);
    let deadline = std::time::Instant::now() + Duration::from_millis(1500);
    while std::time::Instant::now() < deadline {
        realm.idle_pump().expect("idle pump");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(realm.region_rtts.get("bb-dead"), Some(&7));
    drop(realm);
    ping_ep.close();
}
