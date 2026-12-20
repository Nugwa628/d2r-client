use super::*;
use crate::realm_proof::{EphemeralHostCertFiles, RealmProofClientConfig, take_startup_flags};
use d2_gs::d2gs_compression::Codebook;
use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::d2r::{self, MACHINE_HASH_SIZE, ModManifest, PROOF_SIZE, ProofResult, ProofStatus};
use d2_gs::open_game;
use d2_transport::PeerStream;
use std::io::{Read, Write};
use std::thread::{self, JoinHandle};

const TIMEOUT: Duration = Duration::from_secs(5);

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_owned()).collect()
}

fn fp(byte: u8) -> [u8; 32] {
    [byte; 32]
}

fn hex(byte: u8) -> String {
    d2_transport::format_fingerprint_hex(&fp(byte))
}

fn sock(text: &str) -> SocketAddr {
    text.parse().unwrap()
}

fn logon() -> GameLogon<'static> {
    GameLogon { game_hash: 0x1234_5678, game_token: 0x1234, character_class: 3, locale: 0, character_name: "QuicHero" }
}

fn native() -> Profile {
    Profile::new(95032, d2_gs::d2r::ALL_CAPABILITIES)
}

fn presentation() -> ProofPresentation {
    ProofPresentation::new(vec![0xAB; PROOF_SIZE], vec![0xCD; 64], [7; MACHINE_HASH_SIZE])
}

/// Policy `policy` is only buildable with the `quic` feature, otherwise `resolve` refuses it.
fn expect_policy(result: Result<QuicSettings, String>, policy: TransportPolicy) -> Option<QuicSettings> {
    if policy.allows_quic() && !cfg!(feature = "quic") {
        let why = result.unwrap_err();
        assert!(why.contains("quic feature"), "{why}");
        return None;
    }
    let settings = result.unwrap();
    assert_eq!(settings.policy, policy);
    Some(settings)
}

#[test]
fn quic_flags_are_extracted_and_everything_else_stays() {
    let mut argv = args(&[
        "--quic-only",
        "--realm-ca-cert",
        "ca.pem",
        "--realm-ca-cert=backup.pem",
        "--realm-spki-pin",
        &hex(1),
        &format!("--realm-spki-pin={}", hex(2)),
        "--node-fp",
        &hex(3),
        "--node",
        "127.0.0.1:4000",
        "--node=[::1]:4001",
        "play",
        "127.0.0.1:4010",
    ]);
    // `--node-fp` must never be read as `--node`, and the positional ticket arguments are left alone.
    let opts = take_startup_flags(&mut argv).unwrap();
    assert_eq!(argv, ["play", "127.0.0.1:4010"]);
    assert_eq!(opts.quic.transport, Some(TransportPolicy::QuicOnly));
    assert_eq!(opts.quic.realm_ca_certs, [PathBuf::from("ca.pem"), PathBuf::from("backup.pem")]);
    assert_eq!(opts.quic.spki_pins, [fp(1), fp(2)]);
    assert_eq!(opts.quic.node_fp, Some(fp(3)));
    assert_eq!(opts.quic.nodes, [sock("127.0.0.1:4000"), sock("[::1]:4001")]);
    assert!(!opts.is_empty() && !opts.quic.is_empty());

    let mut none = args(&["realm", "--server", "x"]);
    assert!(take_startup_flags(&mut none).unwrap().quic.is_empty());
}

#[test]
fn malformed_quic_flags_fail_closed() {
    let five_nodes: Vec<String> =
        (1..=5).flat_map(|n| ["--node".to_owned(), format!("127.0.0.1:{}", 4000 + n)]).collect();
    for bad in [
        args(&["--node-fp", "zz"]),
        args(&["--node-fp", &hex(1)[..62]]),
        args(&["--node-fp", &hex(1), "--node-fp", &hex(2)]),
        args(&["--realm-spki-pin", "abcd"]),
        args(&["--node", "not-an-address"]),
        args(&["--node", "127.0.0.1"]),
        args(&["--node"]),
        args(&["--realm-ca-cert", "  "]),
        five_nodes,
    ] {
        assert!(take_startup_flags(&mut bad.clone()).is_err(), "{bad:?}");
    }
}

#[test]
fn settings_resolve_with_cli_over_env_and_pair_the_node_flags() {
    let none = QuicCliOptions::default();
    expect_policy(QuicSettings::resolve(&none, None, None), TransportPolicy::Tcp).unwrap();
    let from_env = QuicSettings::resolve(&none, Some("quic-only"), None);
    expect_policy(from_env, TransportPolicy::QuicOnly);
    let cli = QuicCliOptions { transport: Some(TransportPolicy::Tcp), ..Default::default() };
    expect_policy(QuicSettings::resolve(&cli, Some("quic-only"), None), TransportPolicy::Tcp).unwrap();
    assert!(QuicSettings::resolve(&none, Some("quic"), None).unwrap_err().contains(ENV_TRANSPORT));

    let node = QuicCliOptions { node_fp: Some(fp(3)), nodes: vec![sock("127.0.0.1:4000")], ..Default::default() };
    // A node target lifts the default policy so the child dials QUIC without a `--quic-only`.
    if let Some(settings) = expect_policy(QuicSettings::resolve(&node, None, None), TransportPolicy::Dual) {
        assert_eq!((settings.node_fp, settings.nodes.len()), (Some(fp(3)), 1));
    }
    let only_fp = QuicCliOptions { node_fp: Some(fp(3)), ..Default::default() };
    assert!(QuicSettings::resolve(&only_fp, None, None).unwrap_err().contains("together"));
    let only_nodes = QuicCliOptions { nodes: vec![sock("127.0.0.1:4000")], ..Default::default() };
    assert!(QuicSettings::resolve(&only_nodes, None, None).unwrap_err().contains("together"));
}

#[test]
fn realm_ca_files_load_and_a_missing_one_fails_closed() {
    let files = EphemeralHostCertFiles::generate().unwrap();
    let der = d2_realm_tls::load_pem_certs(files.cert_path()).unwrap();
    let cli = QuicCliOptions { realm_ca_certs: vec![files.cert_path().to_owned()], ..Default::default() };
    let loaded = QuicSettings::resolve(&cli, None, None).unwrap();
    assert_eq!(loaded.realm_roots_der, [der[0].as_ref().to_vec()]);
    let env = QuicSettings::resolve(&QuicCliOptions::default(), None, files.cert_path().to_str()).unwrap();
    assert_eq!(env.realm_roots_der, loaded.realm_roots_der);

    let missing = QuicCliOptions { realm_ca_certs: vec![PathBuf::from("/nonexistent/realm-ca.pem")], ..Default::default() };
    assert!(QuicSettings::resolve(&missing, None, None).unwrap_err().contains("--realm-ca-cert"));
    assert!(QuicSettings::resolve(&QuicCliOptions::default(), None, Some("  ")).unwrap_err().contains(ENV_CA_CERT));
}

#[test]
fn gateway_trust_is_the_realm_ca_chain_with_the_dns_name_and_pins() {
    let mut settings = QuicSettings::default();
    assert_eq!(settings.gateway_trust("realm.example").unwrap(), None, "plain TCP builds no trust");

    settings.policy = TransportPolicy::QuicOnly;
    assert_eq!(settings.gateway_trust("realm.example").unwrap_err().kind(), ErrorKind::InvalidInput);

    settings.realm_roots_der = vec![vec![1, 2, 3]];
    settings.spki_pins = vec![fp(8), fp(9)];
    for server in ["realm.example", "realm.example:7000"] {
        assert_eq!(
            settings.gateway_trust(server).unwrap(),
            Some(ServerTrust::RealmCa {
                roots_der: vec![vec![1, 2, 3]],
                server_name: "realm.example".into(),
                spki_pins: vec![fp(8), fp(9)],
            }),
            "{server}"
        );
    }
    // The pinned-node namespace is reserved for node fingerprints and never names the gateway.
    assert_eq!(settings.gateway_trust("gateway.d2.invalid").unwrap_err().kind(), ErrorKind::InvalidInput);
}

#[test]
fn a_quic_only_join_without_a_target_never_reaches_a_tcp_dial() {
    let error = realm_dial(TransportPolicy::QuicOnly, None).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::NotConnected);
    assert!(error.to_string().contains("quic-only"), "{error}");
    for policy in [TransportPolicy::Tcp, TransportPolicy::Dual] {
        assert!(matches!(realm_dial(policy, None), Ok(RealmDial::Tcp)), "{policy}");
    }

    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let error = connect_realm_classic_routed(TransportPolicy::QuicOnly, address, &logon(), TIMEOUT, None, None).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::NotConnected);
    for stash in [false, true] {
        let error =
            connect_realm_d2r_routed(TransportPolicy::QuicOnly, address, &logon(), TIMEOUT, native(), stash, &[], None, None)
                .err()
                .unwrap();
        assert!(matches!(error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::NotConnected));
    }
    assert!(matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock), "a TCP game dial happened");
}

#[test]
fn child_processes_get_the_policy_and_the_node_target() {
    assert_eq!(child_args_for(TransportPolicy::QuicOnly, None), ["--quic-only"]);
    assert!(child_args_for(TransportPolicy::Tcp, None).is_empty());
    assert!(child_args_for(TransportPolicy::Dual, None).is_empty());
}

#[test]
fn quic_wire_profiles_mirror_the_tcp_joins() {
    assert_eq!(wire_profile(None, None, false).unwrap(), Profile::extended_114d_proof());
    assert_eq!(wire_profile(None, Some(native()), false).unwrap(), native().with_realm_proof());
    let stash = Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES);
    assert_eq!(wire_profile(None, Some(stash), true).unwrap(), stash.with_realm_proof());
    // The stash route needs the stash profile and the plain realm route the full native one.
    assert_eq!(wire_profile(None, Some(native()), true).unwrap_err().kind(), ErrorKind::InvalidInput);
    assert_eq!(wire_profile(None, Some(stash), false).unwrap_err().kind(), ErrorKind::InvalidInput);
    let partial = Profile::new(95032, d2_gs::d2r::REQUIRED_CAPABILITIES);
    assert_eq!(wire_profile(None, Some(partial), false).unwrap_err().kind(), ErrorKind::InvalidInput);
}

#[test]
fn an_explicit_proof_profile_that_conflicts_with_the_base_fails_closed() {
    use RealmProofProfileMode::{D2r, Extended114d};
    let classic_with_d2r = wire_profile(Some(D2r), None, false).unwrap_err();
    assert_eq!(classic_with_d2r.kind(), ErrorKind::InvalidInput);
    assert!(classic_with_d2r.to_string().contains("'d2r' cannot be used on a classic"), "{classic_with_d2r}");
    for stash in [false, true] {
        let base = if stash { Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES) } else { native() };
        let native_with_114d = wire_profile(Some(Extended114d), Some(base), stash).unwrap_err();
        assert_eq!(native_with_114d.kind(), ErrorKind::InvalidInput);
        assert!(native_with_114d.to_string().contains("'extended-114d' conflicts with native"), "{native_with_114d}");
    }
    // The agreeing explicit modes resolve exactly as no mode does.
    assert_eq!(wire_profile(Some(Extended114d), None, false).unwrap(), Profile::extended_114d_proof());
    assert_eq!(wire_profile(Some(D2r), Some(native()), false).unwrap(), native().with_realm_proof());
}

#[test]
fn a_conflicting_proof_profile_never_reaches_a_tcp_dial_on_the_routed_joins() {
    use RealmProofProfileMode::{D2r, Extended114d};
    let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    let identity = d2_realm_tls::EphemeralServerIdentity::generate("localhost").unwrap();
    let proof = |mode| RealmProofClientConfig::from_parts(std::slice::from_ref(&identity.cert_der), None, Some(mode)).unwrap();
    // Without a QUIC target the TCP policy dials TCP, whose own conflict check stays the one that refuses.
    let error = connect_realm_classic_routed(TransportPolicy::Tcp, address, &logon(), TIMEOUT, Some(&proof(D2r)), None).err().unwrap();
    assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
    let error =
        connect_realm_d2r_routed(TransportPolicy::Tcp, address, &logon(), TIMEOUT, native(), false, &[], Some(&proof(Extended114d)), None)
            .err()
            .unwrap();
    assert!(matches!(error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput));
    assert!(matches!(listener.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock), "a TCP game dial happened");
}

fn finish_join(stream: &mut PeerStream) {
    let flags = ServerMessage::GameFlags(s2c::GameFlags { difficulty: 1, arena_flags: 4, expansion: 1, ladder: 0 });
    let bootstrap = [flags.encode(), vec![0x00, 0x02]].concat();
    stream.write_all(&Codebook::default().deflate_frame(&bootstrap).unwrap()).unwrap();
    let mut act = [0u8; 1];
    stream.read_exact(&mut act).unwrap();
    assert_eq!(act, [0x6B]);
}

/// The game node's end of an admitted stream: D2RX, the `0xED` proof (answered with `verdict`), the mods, the greeting
/// and the join. Returns the proof presentation it received.
fn serve_node(mut server: PeerStream, wire: Profile, verdict: ProofResult) -> io::Result<ProofPresentation> {
    let challenge = ProofChallenge::new(30, [5; 32]);
    let (presented, _) =
        d2r::negotiate_server_with_proof_and_mods(&mut server, wire, &challenge, |_| verdict, &ModManifest::default())?;
    server.write_all(&open_game::GREETING)?;
    let mut login = [0u8; 37];
    server.read_exact(&mut login)?;
    assert_eq!(login[0], 0x68);
    finish_join(&mut server);
    Ok(presented)
}

fn spawn_node(server: PeerStream, wire: Profile, verdict: ProofResult) -> JoinHandle<io::Result<ProofPresentation>> {
    server.set_read_timeout(Some(TIMEOUT)).unwrap();
    thread::spawn(move || serve_node(server, wire, verdict))
}

#[test]
fn join_over_stream_proves_the_given_binding_and_resumes_a_classic_session() {
    let wire = Profile::extended_114d_proof();
    let (client, server) = PeerStream::test_pair().unwrap();
    let node = spawn_node(server, wire, ProofResult::accepted());
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut bound = None;
    let mut build = |_: &ProofChallenge, binding: &[u8; 32]| {
        bound = Some(*binding);
        Ok(presentation())
    };
    let session = join_over_stream(client, fp(9), None, &logon(), wire, None, &[], &mut build).unwrap();
    assert_eq!(bound, Some(fp(9)));
    assert_eq!(session.d2r_profile(), None, "a classic base profile reports no native profile");
    assert!(session.is_compressed());
    assert_eq!(node.join().unwrap().unwrap(), presentation());
}

#[test]
fn join_over_stream_negotiates_native_proof_and_mods() {
    let wire = native().with_realm_proof();
    let (client, server) = PeerStream::test_pair().unwrap();
    let node = spawn_node(server, wire, ProofResult::accepted());
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
    let session = join_over_stream(client, fp(1), None, &logon(), wire, Some(native()), &[], &mut build).unwrap();
    assert_eq!(session.d2r_profile(), Some(native()));
    assert_eq!(session.mod_manifest(), Some(&ModManifest::default()));
    node.join().unwrap().unwrap();
}

#[test]
fn a_rejected_proof_and_an_expired_login_end_the_join_with_a_clear_error() {
    let wire = Profile::extended_114d_proof();
    let (client, server) = PeerStream::test_pair().unwrap();
    let node = spawn_node(server, wire, ProofResult::rejected(ProofStatus::EntitlementMissing, "no entitlement"));
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
    let error = join_over_stream(client, fp(1), None, &logon(), wire, None, &[], &mut build).err().unwrap();
    assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::PermissionDenied && e.to_string() == "no entitlement"), "{error:?}");
    assert!(node.join().unwrap().is_err());

    let (client, server) = PeerStream::test_pair().unwrap();
    let node = spawn_node(server, wire, ProofResult::accepted());
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut expired = |_: &ProofChallenge, _: &[u8; 32]| {
        Err(ProofNegotiationError::Io(io::Error::new(ErrorKind::PermissionDenied, d2_gs::d2r::SESSION_EXPIRED_MESSAGE)))
    };
    let error = join_over_stream(client, fp(1), None, &logon(), wire, None, &[], &mut expired).err().unwrap();
    assert!(matches!(&error, ModNegotiationError::Io(e) if e.to_string() == d2_gs::d2r::SESSION_EXPIRED_MESSAGE), "{error:?}");
    assert!(node.join().unwrap().is_err(), "the node sees the client leave, never a presentation");
}

#[test]
fn a_node_that_negotiates_another_base_profile_is_refused() {
    let wire = native().with_realm_proof();
    let (client, server) = PeerStream::test_pair().unwrap();
    let node = spawn_node(server, wire, ProofResult::accepted());
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
    let other = Profile::new(93847, d2_gs::d2r::ALL_CAPABILITIES);
    let error = join_over_stream(client, fp(1), None, &logon(), wire, Some(other), &[], &mut build).err().unwrap();
    assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidData), "{error:?}");
    let _ = node.join();
}

#[test]
fn pure_quic_proof_profile_does_not_require_legacy_tcp_ca() {
    let files = EphemeralHostCertFiles::generate().unwrap();
    let mut argv = args(&[
        "--quic-only",
        "--realm-ca-cert",
        files.cert_path().to_str().unwrap(),
        "--realm-proof-profile",
        "d2r",
        "realm",
        "--server",
        "realm.example",
    ]);
    let cli = take_startup_flags(&mut argv).unwrap();
    assert_eq!(cli.profile_mode, Some(RealmProofProfileMode::D2r));
    assert_eq!(cli.resolve_paths_with(None, None, None).unwrap(), None);

    let proof_profile = cli.resolve_profile_mode(None).unwrap();
    let pending = PendingQuic {
        cli: cli.quic,
        env_transport: None,
        env_ca_cert: None,
        proof_profile,
    };
    if let Some(settings) = expect_policy(pending.activate(Some("realm.example")), TransportPolicy::QuicOnly) {
        assert_eq!(settings.proof_profile, Some(RealmProofProfileMode::D2r));
        assert!(!settings.realm_roots_der.is_empty());
    }

    // Without any QUIC config or legacy CA, --realm-proof-profile alone still fails closed.
    let mut orphan = args(&["--realm-proof-profile", "d2r", "realm"]);
    let orphan_cli = take_startup_flags(&mut orphan).unwrap();
    assert!(orphan_cli.resolve_paths_with(None, None, None).is_err());
}

#[test]
fn a_graceful_leave_on_a_tcp_stream_is_left_alone() {
    use d2_gs::d2gs::Command;
    let wire = Profile::extended_114d_proof();
    let (client, server) = PeerStream::test_pair().unwrap();
    server.set_read_timeout(Some(TIMEOUT)).unwrap();
    let node = thread::spawn(move || {
        let mut server = server;
        serve_node(server.try_clone().unwrap(), wire, ProofResult::accepted()).unwrap();
        let mut leave = [0u8; 1];
        server.read_exact(&mut leave).unwrap();
        server.set_read_timeout(Some(Duration::from_millis(300))).unwrap();
        (leave, server.read(&mut [0u8; 1]).map_err(|e| e.kind()))
    });
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
    let mut session = join_over_stream(client, fp(1), None, &logon(), wire, None, &[], &mut build).unwrap();
    assert!(!session.is_quic());
    session.send(Command::Leave).unwrap();
    finish_quic_leave(&mut session);
    let (leave, next) = node.join().unwrap();
    assert_eq!(leave, [0x69]);
    assert!(matches!(next, Err(ErrorKind::WouldBlock | ErrorKind::TimedOut)), "a TCP stream stays open after Leave: {next:?}");
    drop(session);
}

#[cfg(feature = "quic")]
mod over_quic {
    use super::*;
    use d2_transport::preface::{GsPreface, PREFACE_DEADLINE};
    use d2_transport::quic::{ALPN_GS, ClientEndpointConfig, Identity, QuicEndpoint, QuicListener, ServerEndpointConfig};
    use std::sync::Arc;

    struct Node {
        _endpoint: Arc<QuicEndpoint>,
        listener: QuicListener,
        addr: SocketAddr,
        fingerprint: [u8; 32],
    }

    fn node() -> Node {
        let identity = Identity::generate_self_signed(&["localhost".to_owned()]).unwrap();
        let fingerprint = identity.fingerprint();
        let config = ServerEndpointConfig::new(sock("127.0.0.1:0"), identity, vec![ALPN_GS.to_vec()]);
        let (endpoint, listener) = QuicEndpoint::server(config).unwrap();
        Node { addr: listener.local_addr().unwrap(), _endpoint: endpoint, listener, fingerprint }
    }

    fn client(connect_timeout: Duration) -> Arc<QuicEndpoint> {
        QuicEndpoint::client(ClientEndpointConfig { connect_timeout, ..Default::default() }).unwrap()
    }

    fn target(node: &Node, endpoint: &Arc<QuicEndpoint>, candidates: Vec<SocketAddr>, ticket: Option<Vec<u8>>) -> QuicTarget {
        QuicTarget {
            endpoint: Arc::clone(endpoint),
            candidates,
            node_fp: node.fingerprint,
            reach: d2_transport::JoinReach::Direct,
            ticket,
        }
    }

    /// What the node saw on the game stream before it admitted the client.
    struct Seen {
        preface: GsPreface,
        binding: [u8; 32],
        presentation: ProofPresentation,
    }

    fn accept_node(node: &Node, wire: Profile) -> JoinHandle<Seen> {
        let listener = node.listener.try_clone().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            assert!(stream.is_quic());
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let preface = GsPreface::read_from_stream(&mut stream, PREFACE_DEADLINE).unwrap();
            let binding = stream.channel_binding().expect("a QUIC stream has an exporter binding");
            let presentation = serve_node(stream, wire, ProofResult::accepted()).unwrap();
            Seen { preface, binding, presentation }
        })
    }

    #[test]
    fn the_proof_binds_to_the_exporter_of_the_game_connection_after_the_preface() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let wire = Profile::extended_114d_proof();
        for ticket in [None, Some(vec![1, 2, 3])] {
            let seen = accept_node(&node, wire);
            let target = target(&node, &endpoint, vec![node.addr], ticket.clone());
            let mut bound = None;
            let mut build = |_: &ProofChallenge, binding: &[u8; 32]| {
                bound = Some(*binding);
                Ok(presentation())
            };
            let session = connect_realm_quic_with(&target, &logon(), TIMEOUT, None, None, false, &[], &mut build).unwrap();
            assert!(session.is_compressed());
            let seen = seen.join().unwrap();
            assert_eq!(seen.preface.ticket, ticket.unwrap_or_default(), "the preface carries the join ticket");
            assert_eq!(bound, Some(seen.binding), "the proof is bound to the node's exporter of the same QUIC connection");
            assert_eq!(seen.presentation, presentation());
            drop(session);
        }
    }

    #[test]
    fn native_join_over_quic_negotiates_mods_after_the_proof() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let seen = accept_node(&node, native().with_realm_proof());
        let target = target(&node, &endpoint, vec![node.addr], None);
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        let session =
            connect_realm_quic_with(&target, &logon(), TIMEOUT, None, Some(native()), false, &[], &mut build).unwrap();
        assert_eq!(session.d2r_profile(), Some(native()));
        seen.join().unwrap();
    }

    #[test]
    fn candidates_fall_through_and_a_wrong_node_fingerprint_is_refused() {
        let node = node();
        let endpoint = client(Duration::from_secs(1));
        let dead = {
            let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.local_addr().unwrap()
        };
        let seen = accept_node(&node, Profile::extended_114d_proof());
        let target = target(&node, &endpoint, vec![dead, node.addr], None);
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        connect_realm_quic_with(&target, &logon(), TIMEOUT, None, None, false, &[], &mut build).unwrap();
        seen.join().unwrap();

        let mut wrong = target;
        wrong.node_fp[0] ^= 1;
        let error = connect_realm_quic_with(&wrong, &logon(), TIMEOUT, None, None, false, &[], &mut build).err().unwrap();
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::PermissionDenied), "{error:?}");
    }

    #[test]
    fn a_rejected_quic_proof_drains_and_returns_the_server_reason() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let listener = node.listener.try_clone().unwrap();
        let wire = Profile::extended_114d_proof();
        let served = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            GsPreface::read_from_stream(&mut stream, PREFACE_DEADLINE).unwrap();
            let verdict = ProofResult::rejected(ProofStatus::DuplicateIdentity, "already joined");
            serve_node(stream, wire, verdict).err().map(|e| e.kind())
        });
        let target = target(&node, &endpoint, vec![node.addr], None);
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        let error = connect_realm_quic_with(&target, &logon(), TIMEOUT, None, None, false, &[], &mut build).err().unwrap();
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::PermissionDenied && e.to_string() == "already joined"), "{error:?}");
        assert!(served.join().unwrap().is_some());
    }

    #[test]
    fn the_no_proof_join_writes_the_preface_and_enters_the_game() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let listener = node.listener.try_clone().unwrap();
        let served = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let preface = GsPreface::read_from_stream(&mut stream, PREFACE_DEADLINE).unwrap();
            stream.write_all(&open_game::GREETING).unwrap();
            let mut login = [0u8; 37];
            stream.read_exact(&mut login).unwrap();
            finish_join(&mut stream);
            preface
        });
        let target = target(&node, &endpoint, vec![node.addr], None);
        let session = connect_without_proof(&target, &logon(), TIMEOUT, None, false, &[]).unwrap();
        assert!(session.is_compressed());
        assert_eq!(served.join().unwrap(), GsPreface::empty());

        let ticketed = QuicTarget { ticket: Some(vec![9]), ..target };
        let error = connect_without_proof(&ticketed, &logon(), TIMEOUT, None, false, &[]).err().unwrap();
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput), "{error:?}");
    }

    #[test]
    fn a_lost_shared_endpoint_is_recreated_once_and_the_new_one_serves_every_caller() {
        let hub = hub::EndpointHub::new();
        let first = hub.current().unwrap();
        assert!(Arc::ptr_eq(&first, &hub.current().unwrap()), "one shared endpoint");
        first.inject_fatal_driver_exit_for_test().unwrap();
        let stats = first.wait_watchdog(TIMEOUT, |stats| stats.fatal_error.is_some());
        assert!(stats.fatal_error.is_some() && !first.is_healthy());

        let second = hub.current().unwrap();
        assert!(!Arc::ptr_eq(&first, &second) && second.is_healthy());
        assert!(Arc::ptr_eq(&second, &hub.replace(&first).unwrap()), "a second caller reuses the recreated endpoint");
        assert!(Arc::ptr_eq(&second, &hub.current().unwrap()));
    }

    #[test]
    fn the_gateway_config_reports_and_recovers_a_lost_endpoint() {
        let mut config = Config::new(sock("127.0.0.1:6112"));
        assert!(!gateway_endpoint_lost(&config), "no endpoint is not a lost one");
        let endpoint = client(Duration::from_secs(1));
        config.quic_endpoint = Some(Arc::clone(&endpoint));
        assert!(!gateway_endpoint_lost(&config));
        endpoint.inject_fatal_driver_exit_for_test().unwrap();
        endpoint.wait_watchdog(TIMEOUT, |stats| stats.fatal_error.is_some());
        assert!(gateway_endpoint_lost(&config));
        recover_gateway_endpoint(&mut config).unwrap();
        assert!(!gateway_endpoint_lost(&config));
        assert!(!Arc::ptr_eq(config.quic_endpoint.as_ref().unwrap(), &endpoint));
    }

    #[test]
    fn a_node_target_conflicts_with_the_plain_tcp_policy() {
        let node = node();
        let endpoint = client(Duration::from_secs(1));
        let target = target(&node, &endpoint, vec![node.addr], None);
        assert!(matches!(realm_dial(TransportPolicy::Dual, Some(&target)), Ok(RealmDial::Quic(_))));
        assert!(matches!(realm_dial(TransportPolicy::QuicOnly, Some(&target)), Ok(RealmDial::Quic(_))));
        assert_eq!(realm_dial(TransportPolicy::Tcp, Some(&target)).err().unwrap().kind(), ErrorKind::InvalidInput);
        let args = child_args_for(TransportPolicy::QuicOnly, Some(&target));
        assert_eq!(args, ["--quic-only", "--node-fp", &d2_transport::format_fingerprint_hex(&node.fingerprint), "--node", &node.addr.to_string()]);
    }

    /// A UDP socket nothing answers on: a QUIC dial of it would show as a received datagram.
    fn udp_sentinel() -> (std::net::UdpSocket, SocketAddr) {
        let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let addr = socket.local_addr().unwrap();
        (socket, addr)
    }

    fn sentinel_is_silent(socket: &std::net::UdpSocket) -> bool {
        matches!(socket.recv_from(&mut [0u8; 64]), Err(e) if e.kind() == ErrorKind::WouldBlock)
    }

    #[test]
    fn a_conflicting_proof_profile_fails_closed_before_any_quic_dial() {
        use RealmProofProfileMode::{D2r, Extended114d};
        let node = node();
        let endpoint = client(Duration::from_secs(1));
        let (sentinel, addr) = udp_sentinel();
        let target = target(&node, &endpoint, vec![addr], None);
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        // A classic 1.14d join with `--realm-proof-profile d2r`.
        let error = connect_realm_quic_with(&target, &logon(), TIMEOUT, Some(D2r), None, false, &[], &mut build).err().unwrap();
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput), "{error:?}");
        // A native join with `--realm-proof-profile extended-114d`.
        let error =
            connect_realm_quic_with(&target, &logon(), TIMEOUT, Some(Extended114d), Some(native()), false, &[], &mut build).err().unwrap();
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput), "{error:?}");
        // The prepared-login entry checks the same before it asks for the startup login.
        for (mode, base) in [(D2r, None), (Extended114d, Some(native()))] {
            let error = connect_realm_quic(&target, &logon(), TIMEOUT, Some(mode), base, false, &[]).err().unwrap();
            assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput), "{error:?}");
        }
        assert!(sentinel_is_silent(&sentinel), "a QUIC dial happened");
    }

    #[test]
    fn the_routed_quic_joins_pass_the_configured_proof_profile_to_the_join() {
        use RealmProofProfileMode::{D2r, Extended114d};
        let node = node();
        let endpoint = client(Duration::from_secs(1));
        let (sentinel, addr) = udp_sentinel();
        let target = target(&node, &endpoint, vec![addr], None);
        let identity = d2_realm_tls::EphemeralServerIdentity::generate("localhost").unwrap();
        let proof = |mode| RealmProofClientConfig::from_parts(std::slice::from_ref(&identity.cert_der), None, Some(mode)).unwrap();
        let tcp = sock("127.0.0.1:9");
        let error =
            connect_realm_classic_routed(TransportPolicy::QuicOnly, tcp, &logon(), TIMEOUT, Some(&proof(D2r)), Some(&target)).err().unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");
        for stash in [false, true] {
            let base = if stash { Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES) } else { native() };
            let error = connect_realm_d2r_routed(
                TransportPolicy::QuicOnly, tcp, &logon(), TIMEOUT, base, stash, &[], Some(&proof(Extended114d)), Some(&target),
            )
            .err()
            .unwrap();
            assert!(matches!(error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput));
        }
        assert!(sentinel_is_silent(&sentinel), "a QUIC dial happened");
    }

    #[test]
    fn pure_quic_routed_joins_enforce_settings_proof_profile_without_legacy_tcp_config() {
        use RealmProofProfileMode::{D2r, Extended114d};
        let node = node();
        let endpoint = client(Duration::from_secs(1));
        let (sentinel, addr) = udp_sentinel();
        let target = target(&node, &endpoint, vec![addr], None);
        let tcp = sock("127.0.0.1:9");

        let d2r_only = QuicSettings { policy: TransportPolicy::QuicOnly, proof_profile: Some(D2r), ..Default::default() };
        let error = with_settings_for_test(d2r_only, || {
            connect_realm_classic_routed(TransportPolicy::QuicOnly, tcp, &logon(), TIMEOUT, None, Some(&target))
        })
        .err()
        .unwrap();
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{error}");

        let classic_only =
            QuicSettings { policy: TransportPolicy::QuicOnly, proof_profile: Some(Extended114d), ..Default::default() };
        for stash in [false, true] {
            let base = if stash { Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES) } else { native() };
            let error = with_settings_for_test(classic_only.clone(), || {
                connect_realm_d2r_routed(TransportPolicy::QuicOnly, tcp, &logon(), TIMEOUT, base, stash, &[], None, Some(&target))
            })
            .err()
            .unwrap();
            assert!(matches!(error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput));
        }
        assert!(sentinel_is_silent(&sentinel), "a QUIC dial happened");
    }

    #[test]
    fn explicit_proof_profile_never_falls_back_to_unprotected_tcp_on_tcp_or_dual_routes() {
        use std::net::TcpListener;
        use RealmProofProfileMode::D2r;

        // CLI check: --realm-ca-cert alone does not enable QUIC, so --realm-proof-profile still requires --realm-proof-ca.
        let mut argv = args(&["--realm-ca-cert", "ca.pem", "--realm-proof-profile", "d2r", "attach"]);
        let cli = take_startup_flags(&mut argv).unwrap();
        let err = cli.resolve_paths_with_env(None, None, None, None, None).unwrap_err();
        assert!(err.contains("--realm-proof-ca"), "expected legacy CA error without QUIC policy, got: {err}");

        // Routed join check: both Tcp and Dual without a QUIC target reject before any TCP connect.
        let tcp_sentinel = TcpListener::bind("127.0.0.1:0").unwrap();
        tcp_sentinel.set_nonblocking(true).unwrap();
        let tcp_addr = tcp_sentinel.local_addr().unwrap();

        for policy in [TransportPolicy::Tcp, TransportPolicy::Dual] {
            let cfg = QuicSettings { policy, proof_profile: Some(D2r), ..Default::default() };
            let classic_err = with_settings_for_test(cfg.clone(), || {
                connect_realm_classic_routed(policy, tcp_addr, &logon(), TIMEOUT, None, None)
            })
            .err()
            .unwrap();
            assert_eq!(classic_err.kind(), ErrorKind::InvalidInput, "{policy}: {classic_err}");

            for stash in [false, true] {
                let base = if stash { Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES) } else { native() };
                let d2r_err = with_settings_for_test(cfg.clone(), || {
                    connect_realm_d2r_routed(policy, tcp_addr, &logon(), TIMEOUT, base, stash, &[], None, None)
                })
                .err()
                .unwrap();
                assert!(
                    matches!(d2r_err, ModNegotiationError::Io(ref e) if e.kind() == ErrorKind::InvalidInput),
                    "{policy} stash={stash}: {d2r_err:?}"
                );
            }
        }
        assert!(
            matches!(tcp_sentinel.accept(), Err(e) if e.kind() == ErrorKind::WouldBlock),
            "TCP route dialed before rejecting unprotected proof profile"
        );
    }

    /// A joined node that reads the game stream to its end: the bytes after the join and whether the client closed it.
    fn leave_node(node: &Node) -> JoinHandle<(Vec<u8>, bool)> {
        let listener = node.listener.try_clone().unwrap();
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            GsPreface::read_from_stream(&mut stream, PREFACE_DEADLINE).unwrap();
            serve_node(stream.try_clone().unwrap(), Profile::extended_114d_proof(), ProofResult::accepted()).unwrap();
            let mut after = Vec::new();
            let closed = stream.read_to_end(&mut after).is_ok();
            (after, closed)
        })
    }

    #[test]
    fn a_graceful_quic_leave_is_drained_so_the_node_reads_it_before_the_stream_closes() {
        use d2_gs::d2gs::Command;
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let served = leave_node(&node);
        let target = target(&node, &endpoint, vec![node.addr], None);
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        let mut session = connect_realm_quic_with(&target, &logon(), TIMEOUT, None, None, false, &[], &mut build).unwrap();
        assert!(session.is_quic());
        session.send(Command::Leave).unwrap();
        let started = std::time::Instant::now();
        finish_quic_leave(&mut session);
        assert!(started.elapsed() < EXIT_DRAIN, "the node closed its side, so the drain ends before its bound");
        // The process exit that follows a graceful leave: the endpoint closes at once, so only drained bytes arrive.
        endpoint.close();
        drop(session);
        let (after, closed) = served.join().unwrap();
        assert_eq!(after, [0x69], "the node reads Command::Leave (0x69), then the end of the stream");
        assert!(closed);
    }
}
