use super::*;
use crate::realm_proof::{EphemeralHostCertFiles, RealmProofClientConfig, take_startup_flags};
use d2_gs::d2gs_compression::Codebook;
use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::d2r::{self, MACHINE_HASH_SIZE, ModManifest, PROOF_SIZE, ProofResult, ProofStatus};
use d2_gs::open_game;
use d2_transport::PeerStream;
use std::io::{Read, Write};
use std::path::Path;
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

fn env<'a>(transport: Option<&'a str>, ca_cert: Option<&'a str>, spki_pins: Option<&'a str>) -> QuicEnv<'a> {
    QuicEnv { transport: transport.map(EnvRef::Value), ca_cert: ca_cert.map(EnvRef::Value), spki_pins: spki_pins.map(EnvRef::Value) }
}

fn resolve(cli: &QuicCliOptions, env: QuicEnv<'_>, preset: Option<&QuicPresetDefaults>) -> Result<QuicSettings, String> {
    QuicSettings::resolve_with_preset(cli, env, preset, None)
}

fn preset(quic_only: bool, ca_cert: Option<&Path>, pins: &[[u8; 32]]) -> QuicPresetDefaults {
    QuicPresetDefaults {
        quic_only,
        ca_cert: ca_cert.map(Path::to_owned),
        spki_pins: pins.to_vec(),
    }
}

#[cfg(feature = "quic")]
fn ca_der(files: &EphemeralHostCertFiles) -> Vec<Vec<u8>> {
    d2_realm_tls::load_pem_certs(files.cert_path()).unwrap().iter().map(|cert| cert.as_ref().to_vec()).collect()
}

#[test]
fn settings_resolve_with_cli_over_env_and_pair_the_node_flags() {
    let none = QuicCliOptions::default();
    expect_policy(resolve(&none, QuicEnv::default(), None), TransportPolicy::Tcp).unwrap();
    let from_env = resolve(&none, env(Some("quic-only"), None, None), None);
    expect_policy(from_env, TransportPolicy::QuicOnly);
    let cli = QuicCliOptions { transport: Some(TransportPolicy::Tcp), ..Default::default() };
    expect_policy(resolve(&cli, env(Some("quic-only"), None, None), None), TransportPolicy::Tcp).unwrap();
    assert!(resolve(&none, env(Some("quic"), None, None), None).unwrap_err().contains(ENV_TRANSPORT));

    let node = QuicCliOptions { node_fp: Some(fp(3)), nodes: vec![sock("127.0.0.1:4000")], ..Default::default() };
    // A node target lifts the default policy so the child dials QUIC without a `--quic-only`.
    if let Some(settings) = expect_policy(resolve(&node, QuicEnv::default(), None), TransportPolicy::Dual) {
        assert_eq!((settings.node_fp, settings.nodes.len()), (Some(fp(3)), 1));
    }
    let only_fp = QuicCliOptions { node_fp: Some(fp(3)), ..Default::default() };
    assert!(resolve(&only_fp, QuicEnv::default(), None).unwrap_err().contains("together"));
    let only_nodes = QuicCliOptions { nodes: vec![sock("127.0.0.1:4000")], ..Default::default() };
    assert!(resolve(&only_nodes, QuicEnv::default(), None).unwrap_err().contains("together"));
}

#[test]
fn transport_policy_follows_cli_then_env_then_preset_then_tcp() {
    let none = QuicCliOptions::default();
    let quic_preset = preset(true, None, &[]);
    let tcp_preset = preset(false, None, &[]);
    expect_policy(resolve(&none, QuicEnv::default(), Some(&quic_preset)), TransportPolicy::QuicOnly);
    expect_policy(resolve(&none, QuicEnv::default(), Some(&tcp_preset)), TransportPolicy::Tcp).unwrap();
    expect_policy(resolve(&none, QuicEnv::default(), None), TransportPolicy::Tcp).unwrap();
    // The environment beats the preset, in both directions.
    expect_policy(resolve(&none, env(Some("tcp"), None, None), Some(&quic_preset)), TransportPolicy::Tcp).unwrap();
    expect_policy(resolve(&none, env(Some("dual"), None, None), Some(&tcp_preset)), TransportPolicy::Dual);
    // The command line beats the environment and the preset.
    let cli_tcp = QuicCliOptions { transport: Some(TransportPolicy::Tcp), ..Default::default() };
    expect_policy(resolve(&cli_tcp, env(Some("quic-only"), None, None), Some(&quic_preset)), TransportPolicy::Tcp).unwrap();
    let cli_quic = QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..Default::default() };
    expect_policy(resolve(&cli_quic, env(Some("tcp"), None, None), Some(&tcp_preset)), TransportPolicy::QuicOnly);
}

#[test]
fn spki_pins_env_parses_a_trimmed_comma_list_and_fails_closed() {
    assert_eq!(parse_env_spki_pins(&hex(1)).unwrap(), [fp(1)]);
    assert_eq!(parse_env_spki_pins(&format!("  {} ,\t{}  ", hex(1), hex(2).to_uppercase())).unwrap(), [fp(1), fp(2)]);
    let four = (1..=4).map(hex).collect::<Vec<_>>().join(",");
    assert_eq!(parse_env_spki_pins(&four).unwrap().len(), MAX_SPKI_PINS);

    let five = (1..=5).map(hex).collect::<Vec<_>>().join(",");
    for bad in [
        String::new(),
        "   ".into(),
        ",".into(),
        format!("{},", hex(1)),
        format!(",{}", hex(1)),
        format!("{}, ,{}", hex(1), hex(2)),
        "abcd".into(),
        "zz".repeat(32),
        hex(1)[..62].to_owned(),
        format!("{}{}", hex(1), hex(2)),
        format!("{} {}", hex(1), hex(2)),
        format!("{},{}", hex(1), hex(1)),
        five,
    ] {
        let why = parse_env_spki_pins(&bad).unwrap_err();
        assert!(why.contains(ENV_SPKI_PINS), "{bad:?}: {why}");
    }
}

#[cfg(feature = "quic")]
#[test]
fn realm_ca_roots_follow_cli_then_env_then_preset() {
    let cli_ca = EphemeralHostCertFiles::generate().unwrap();
    let env_ca = EphemeralHostCertFiles::generate().unwrap();
    let preset_ca = EphemeralHostCertFiles::generate().unwrap();
    assert_ne!(ca_der(&cli_ca), ca_der(&env_ca));
    assert_ne!(ca_der(&env_ca), ca_der(&preset_ca));
    let quic_only = QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..Default::default() };
    let with_cli = QuicCliOptions { realm_ca_certs: vec![cli_ca.cert_path().to_owned()], ..quic_only.clone() };
    let env_path = env(None, env_ca.cert_path().to_str(), None);
    let quic_preset = preset(true, Some(preset_ca.cert_path()), &[]);

    assert_eq!(resolve(&with_cli, env_path, Some(&quic_preset)).unwrap().realm_roots_der, ca_der(&cli_ca));
    assert_eq!(resolve(&quic_only, env_path, Some(&quic_preset)).unwrap().realm_roots_der, ca_der(&env_ca));
    assert_eq!(resolve(&quic_only, QuicEnv::default(), Some(&quic_preset)).unwrap().realm_roots_der, ca_der(&preset_ca));
    assert!(resolve(&quic_only, QuicEnv::default(), None).unwrap().realm_roots_der.is_empty());
    // The preset CA loads at resolve time, never at Log In.
    let missing = preset(true, Some(Path::new("/nonexistent/preset-ca.pem")), &[]);
    assert!(resolve(&quic_only, QuicEnv::default(), Some(&missing)).unwrap_err().contains("--realm-ca-cert"));
    assert!(resolve(&quic_only, env(None, Some("  "), None), None).unwrap_err().contains(ENV_CA_CERT));
}

#[cfg(feature = "quic")]
#[test]
fn spki_pins_follow_cli_then_env_then_preset_and_the_cli_replaces_the_lower_layers() {
    let quic_only = QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..Default::default() };
    let with_cli = QuicCliOptions { spki_pins: vec![fp(1)], ..quic_only.clone() };
    let env_pins = format!("{},{}", hex(2), hex(3));
    let quic_preset = preset(true, None, &[fp(4), fp(5)]);

    assert_eq!(resolve(&with_cli, env(None, None, Some(&env_pins)), Some(&quic_preset)).unwrap().spki_pins, [fp(1)]);
    assert_eq!(resolve(&quic_only, env(None, None, Some(&env_pins)), Some(&quic_preset)).unwrap().spki_pins, [fp(2), fp(3)]);
    assert_eq!(resolve(&quic_only, QuicEnv::default(), Some(&quic_preset)).unwrap().spki_pins, [fp(4), fp(5)]);
    assert!(resolve(&quic_only, QuicEnv::default(), None).unwrap().spki_pins.is_empty());

    // A bad env value never falls back to a lower layer, and a bad preset pin or a repeated CLI pin fails closed.
    let blank = env(None, None, Some(" "));
    assert!(resolve(&quic_only, blank, Some(&quic_preset)).unwrap_err().contains(ENV_SPKI_PINS));
    let mut doubled = quic_preset.clone();
    doubled.spki_pins = vec![fp(4), fp(4)];
    assert!(resolve(&quic_only, QuicEnv::default(), Some(&doubled)).unwrap_err().contains("twice"));
    let repeated = QuicCliOptions { spki_pins: vec![fp(1), fp(1)], ..quic_only.clone() };
    assert!(resolve(&repeated, QuicEnv::default(), None).unwrap_err().contains("twice"));
    let many = QuicCliOptions { spki_pins: (1..=5).map(fp).collect(), ..quic_only };
    assert!(resolve(&many, QuicEnv::default(), None).unwrap_err().contains("at most"));
}

#[test]
fn a_cli_ca_or_pin_under_the_tcp_policy_fails_closed_and_the_env_twins_are_ignored() {
    let pin = QuicCliOptions { spki_pins: vec![fp(1)], ..Default::default() };
    let ca = QuicCliOptions { realm_ca_certs: vec![PathBuf::from("ca.pem")], ..Default::default() };
    let both = QuicCliOptions { spki_pins: vec![fp(1)], realm_ca_certs: vec![PathBuf::from("ca.pem")], ..Default::default() };
    for env in [QuicEnv::default(), env(Some("tcp"), None, None)] {
        assert_eq!(
            resolve(&pin, env, None).unwrap_err(),
            "--realm-spki-pin requires --quic-only (or D2R_REALM_TRANSPORT=dual|quic-only)"
        );
        assert_eq!(
            resolve(&ca, env, None).unwrap_err(),
            "--realm-ca-cert requires --quic-only (or D2R_REALM_TRANSPORT=dual|quic-only)"
        );
        assert!(resolve(&both, env, None).unwrap_err().starts_with("--realm-spki-pin"));
    }
    // A tcp preset is the same plain TCP policy.
    let tcp_preset = preset(false, None, &[]);
    assert!(resolve(&pin, QuicEnv::default(), Some(&tcp_preset)).is_err());
    // A CLI `tcp` beats a QUIC environment, so the CLI CA is still refused.
    let cli_tcp = QuicCliOptions { transport: Some(TransportPolicy::Tcp), ..ca };
    assert!(resolve(&cli_tcp, env(Some("quic-only"), None, None), None).unwrap_err().contains("--realm-ca-cert requires"));

    // The env twins, even unusable ones, are neither loaded nor stored nor an error under plain TCP.
    let none = QuicCliOptions::default();
    let ignored = env(None, Some("/nonexistent/env-ca.pem"), Some("not-a-pin"));
    let settings = resolve(&none, ignored, None).unwrap();
    assert_eq!(settings.policy, TransportPolicy::Tcp);
    assert!(settings.realm_roots_der.is_empty() && settings.spki_pins.is_empty());
    let blank = resolve(&none, env(Some("tcp"), Some(" "), Some(" ")), None).unwrap();
    assert!(blank.realm_roots_der.is_empty() && blank.spki_pins.is_empty());
    // A preset CA and pins that the env transport turned back to TCP are ignored the same way.
    let quic_preset = preset(true, Some(Path::new("/nonexistent/preset-ca.pem")), &[fp(4)]);
    let settings = resolve(&none, env(Some("tcp"), None, None), Some(&quic_preset)).unwrap();
    assert!(settings.realm_roots_der.is_empty() && settings.spki_pins.is_empty());
}

#[test]
fn the_tcp_env_warning_names_only_the_vars_that_no_cli_layer_overrides() {
    let none = QuicCliOptions::default();
    assert!(env_ignored_under_tcp(&none, QuicEnv::default()).is_empty());
    assert!(env_ignored_under_tcp(&none, env(Some("tcp"), None, None)).is_empty());
    assert_eq!(env_ignored_under_tcp(&none, env(None, None, Some("x"))), [ENV_SPKI_PINS]);
    assert_eq!(env_ignored_under_tcp(&none, env(None, Some("x"), None)), [ENV_CA_CERT]);
    assert_eq!(env_ignored_under_tcp(&none, env(None, Some("x"), Some("y"))), [ENV_SPKI_PINS, ENV_CA_CERT]);
    let cli_pin = QuicCliOptions { spki_pins: vec![fp(1)], ..Default::default() };
    assert_eq!(env_ignored_under_tcp(&cli_pin, env(None, Some("x"), Some("y"))), [ENV_CA_CERT]);
}

#[test]
fn preset_defaults_parse_hex_pins_and_realms_compare_by_host_and_port() {
    let pins = [hex(4), hex(5).to_uppercase()];
    let defaults = QuicPresetDefaults::new(true, None, &pins).unwrap();
    assert_eq!((defaults.quic_only, defaults.spki_pins), (true, vec![fp(4), fp(5)]));
    let five: Vec<String> = (1..=5).map(hex).collect();
    for bad in [vec!["abcd".to_owned()], vec![hex(1), hex(1)], vec![String::new()], five] {
        assert!(QuicPresetDefaults::new(true, None, &bad).unwrap_err().contains("spkiPins"), "{bad:?}");
    }

    for same in ["realm.example.invalid", "REALM.example.invalid", "realm.example.invalid:6112"] {
        assert!(same_realm("realm.example.invalid", same), "{same}");
    }
    for other in ["other.example.invalid", "realm.example.invalid:7000", "[::1]", ""] {
        assert!(!same_realm("realm.example.invalid", other), "{other}");
    }
    assert!(same_realm("realm.example.invalid:7000", "Realm.Example.Invalid:7000"));
}

#[test]
fn a_pending_activation_applies_the_preset_and_a_quic_policy_without_ca_stays_refused() {
    let files = EphemeralHostCertFiles::generate().unwrap();
    let quic_preset = preset(true, Some(files.cert_path()), &[fp(4)]);
    let pending = PendingQuic::default();
    let resolved = pending.activate_with_preset(Some("realm.example.invalid"), Some(&quic_preset));
    #[cfg(feature = "quic")]
    {
        let settings = expect_policy(resolved, TransportPolicy::QuicOnly).unwrap();
        assert_eq!((settings.realm_roots_der, settings.spki_pins), (ca_der(&files), vec![fp(4)]));
    }
    #[cfg(not(feature = "quic"))]
    assert!(resolved.unwrap_err().contains("quic feature"));
    // Without the preset the same server stays on plain TCP.
    let plain = pending.activate(Some("realm.example.invalid")).unwrap();
    assert_eq!(plain.policy, TransportPolicy::Tcp);
    assert!(plain.realm_roots_der.is_empty() && plain.spki_pins.is_empty());
    // A CLI `--quic-only` without any CA root is refused, never silently trusted.
    let cli = QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..Default::default() };
    let pending = PendingQuic { cli, ..Default::default() };
    let err = pending.activate_with_preset(Some("other.example.invalid"), None).unwrap_err();
    assert!(err.contains("realm CA root") || err.contains("quic feature"), "{err}");
}

#[test]
fn preflight_gateway_fails_closed_before_any_socket() {
    let with_ca = |policy| QuicSettings { policy, realm_roots_der: vec![vec![1, 2, 3]], ..Default::default() };
    for policy in [TransportPolicy::QuicOnly, TransportPolicy::Dual] {
        let no_ca = QuicSettings { policy, ..Default::default() };
        let why = with_settings_for_test(no_ca, || preflight_gateway("realm.example.invalid")).unwrap_err();
        assert!(why.contains("realm CA root"), "{policy}: {why}");
        assert_eq!(with_settings_for_test(with_ca(policy), || preflight_gateway("realm.example.invalid:7000")), Ok(()), "{policy}");
        assert!(with_settings_for_test(with_ca(policy), || preflight_gateway("realm.example.invalid:0")).is_err(), "{policy}");
        assert!(with_settings_for_test(with_ca(policy), || preflight_gateway("gateway.d2.invalid")).is_err(), "{policy}");
    }
    assert_eq!(with_settings_for_test(QuicSettings::default(), || preflight_gateway("realm.example.invalid")), Ok(()));
}

#[cfg(feature = "quic")]
#[test]
fn realm_ca_files_load_and_a_missing_one_fails_closed() {
    let files = EphemeralHostCertFiles::generate().unwrap();
    let der = d2_realm_tls::load_pem_certs(files.cert_path()).unwrap();
    let quic_only = QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..Default::default() };
    let cli = QuicCliOptions { realm_ca_certs: vec![files.cert_path().to_owned()], ..quic_only.clone() };
    let loaded = resolve(&cli, QuicEnv::default(), None).unwrap();
    assert_eq!(loaded.realm_roots_der, [der[0].as_ref().to_vec()]);
    let from_env = resolve(&quic_only, env(None, files.cert_path().to_str(), None), None).unwrap();
    assert_eq!(from_env.realm_roots_der, loaded.realm_roots_der);

    let missing = QuicCliOptions { realm_ca_certs: vec![PathBuf::from("/nonexistent/realm-ca.pem")], ..quic_only };
    assert!(resolve(&missing, QuicEnv::default(), None).unwrap_err().contains("--realm-ca-cert"));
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
fn quic_non_stash_wire_profile_accepts_vanilla_and_extended_native_profiles() {
    use d2_gs::d2r::{ALL_CAPABILITIES, EXTENDED_CAPABILITIES};
    use d2_tables::DataProfile;
    for build in [93847, 95032] {
        for base in [
            Profile::new(build, ALL_CAPABILITIES),
            Profile::new(build, EXTENDED_CAPABILITIES),
            Profile::for_data_profile(build, ALL_CAPABILITIES, DataProfile::D2r34Vanilla),
            Profile::for_data_profile(build, ALL_CAPABILITIES, DataProfile::D2r34Extended),
        ] {
            let wire = wire_profile(None, Some(base), false).unwrap();
            assert_eq!(wire, base.with_realm_proof(), "{base:?}");
            assert_eq!(wire.data_profile(), base.data_profile(), "{base:?}");
            wire.validate().unwrap();
            assert_eq!(wire_profile(Some(RealmProofProfileMode::D2r), Some(base), false).unwrap(), wire, "{base:?}");
        }
    }
}

#[test]
fn quic_non_stash_wire_profile_rejects_every_other_profile() {
    use d2_gs::d2r::*;
    for rejected in [
        Profile::new(95032, STASH_CAPABILITIES),
        Profile::new(95032, EXTENDED_STASH_CAPABILITIES),
        Profile::new(95032, REQUIRED_CAPABILITIES),
        Profile::new(95032, REQUIRED_CAPABILITIES | CAP_WIDE_STATS),
        Profile::new(95032, ALL_CAPABILITIES & !CAP_MOD_PROTOCOL),
        Profile::new(95032, EXTENDED_CAPABILITIES & !CAP_MOD_PROTOCOL),
        Profile::new(95032, 0),
        Profile::new(95032, CAP_WIDE_STATS),
        Profile::new(95032, ALL_CAPABILITIES | 0x20),
        Profile::new(95032, EXTENDED_CAPABILITIES | (1 << 12)),
        Profile::new(95032, u32::MAX),
        Profile::new(95032, ALL_CAPABILITIES).with_realm_proof(),
        Profile::new(95032, EXTENDED_CAPABILITIES).with_realm_proof(),
        Profile::new(95031, ALL_CAPABILITIES),
        Profile::new(95031, EXTENDED_CAPABILITIES),
        Profile { build: 95032, save_version: SAVE_VERSION + 1, layout: LAYOUT_VERSION, capabilities: EXTENDED_CAPABILITIES },
        Profile { build: 95032, save_version: SAVE_VERSION, layout: LAYOUT_VERSION + 1, capabilities: EXTENDED_CAPABILITIES },
        Profile::extended_114d_proof(),
    ] {
        let error = wire_profile(None, Some(rejected), false).err().unwrap_or_else(|| panic!("accepted {rejected:?}"));
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{rejected:?}");
    }
}

#[test]
fn quic_non_stash_extended_profile_still_conflicts_with_an_explicit_extended_114d_mode() {
    let extended = Profile::new(95032, d2_gs::d2r::EXTENDED_CAPABILITIES);
    let error = wire_profile(Some(RealmProofProfileMode::Extended114d), Some(extended), false).unwrap_err();
    assert_eq!(error.kind(), ErrorKind::InvalidInput);
    assert!(error.to_string().contains("'extended-114d' conflicts with native"), "{error}");
}

#[test]
fn quic_stash_wire_profile_accepts_only_the_stash_profiles() {
    use d2_gs::d2r::*;
    for base in [Profile::new(95032, STASH_CAPABILITIES), Profile::new(95032, EXTENDED_STASH_CAPABILITIES)] {
        assert_eq!(wire_profile(None, Some(base), true).unwrap(), base.with_realm_proof(), "{base:?}");
    }
    for rejected in [
        Profile::new(95032, ALL_CAPABILITIES),
        Profile::new(95032, EXTENDED_CAPABILITIES),
        Profile::new(93847, STASH_CAPABILITIES),
        Profile::new(93847, EXTENDED_STASH_CAPABILITIES),
        Profile::new(95032, REQUIRED_CAPABILITIES),
    ] {
        let error = wire_profile(None, Some(rejected), true).err().unwrap_or_else(|| panic!("accepted {rejected:?}"));
        assert_eq!(error.kind(), ErrorKind::InvalidInput, "{rejected:?}");
    }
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
fn join_over_stream_negotiates_extended_native_proof_and_mods() {
    let base = Profile::new(95032, d2r::EXTENDED_CAPABILITIES);
    let wire = wire_profile(None, Some(base), false).unwrap();
    let (client, server) = PeerStream::test_pair().unwrap();
    let node = spawn_node(server, wire, ProofResult::accepted());
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
    let session = join_over_stream(client, fp(1), None, &logon(), wire, Some(base), &[], &mut build).unwrap();
    assert_eq!(session.d2r_profile(), Some(base));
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

fn phase2_ticket(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8 ^ 0xA5).collect()
}

#[test]
fn join_tickets_must_fit_the_preface_before_anything_is_written() {
    let max = d2_transport::preface::MAX_TICKET_LEN;
    assert_eq!(max, 1014);
    for len in [1, 280, max] {
        assert!(validate_join_ticket(Some(&phase2_ticket(len))).is_ok(), "{len}");
    }
    assert!(validate_join_ticket(None).is_ok());
    for ticket in [Vec::new(), phase2_ticket(max + 1)] {
        let error = validate_join_ticket(Some(&ticket)).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::InvalidInput);
        assert_eq!(ticket_join_error(&error), Some(TicketJoinError::Invalid));
    }
    // join_over_stream refuses first: the node never sees a byte and the error holds no ticket bytes.
    let wire = Profile::extended_114d_proof();
    let (client, server) = PeerStream::test_pair().unwrap();
    server.set_read_timeout(Some(Duration::from_millis(200))).unwrap();
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
    let ticket = phase2_ticket(max + 1);
    let error = join_over_stream(client, fp(1), Some(&ticket), &logon(), wire, None, &[], &mut build).err().unwrap();
    assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput), "{error:?}");
    assert_eq!(error.to_string(), TicketJoinError::Invalid.to_string());
    assert!(!format!("{error:?}").contains(&format!("{:?}", &ticket[..8])), "the ticket bytes leaked: {error:?}");
    let mut seen = [0u8; 1];
    let mut server = server;
    assert!(matches!(server.read(&mut seen), Ok(0) | Err(_)), "nothing was written to the node");
}

#[test]
fn a_node_that_closes_the_stream_before_0xed_refuses_the_ticket_clearly() {
    let wire = Profile::extended_114d_proof();
    let ticket = phase2_ticket(280);
    let (client, server) = PeerStream::test_pair().unwrap();
    drop(server);
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let began = std::cell::Cell::new(false);
    let mut build = |_: &ProofChallenge, _: &[u8; 32]| {
        began.set(true);
        Ok(presentation())
    };
    let error = join_over_stream(client, fp(1), Some(&ticket), &logon(), wire, None, &[], &mut build).err().unwrap();
    let ModNegotiationError::Io(io_error) = &error else { panic!("{error:?}") };
    assert!(matches!(io_error.kind(), ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::BrokenPipe), "{io_error:?}");
    assert_eq!(ticket_join_error(io_error), Some(TicketJoinError::Refused));
    assert!(io_error.to_string().contains("please try joining again"), "{io_error}");
    assert!(!began.get(), "the proof never started");

    // without a ticket the same close stays the raw transport error
    let (client, server) = PeerStream::test_pair().unwrap();
    drop(server);
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let error = join_over_stream(client, fp(1), None, &logon(), wire, None, &[], &mut build).err().unwrap();
    assert!(matches!(&error, ModNegotiationError::Io(e) if ticket_join_error(e).is_none()), "{error:?}");
}

#[test]
fn a_close_after_the_proof_started_is_not_called_a_ticket_refusal() {
    let wire = Profile::extended_114d_proof();
    let ticket = phase2_ticket(280);
    let (client, server) = PeerStream::test_pair().unwrap();
    let node = spawn_node(server, wire, ProofResult::accepted());
    client.set_read_timeout(Some(TIMEOUT)).unwrap();
    let mut lost = |_: &ProofChallenge, _: &[u8; 32]| Err(ProofNegotiationError::Io(io::Error::from(ErrorKind::UnexpectedEof)));
    let error = join_over_stream(client, fp(1), Some(&ticket), &logon(), wire, None, &[], &mut lost).err().unwrap();
    assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::UnexpectedEof && ticket_join_error(e).is_none()), "{error:?}");
    let _ = node.join();
}

#[test]
fn a_stage_b_expired_verdict_keeps_its_proof_reason_even_on_a_ticketed_join() {
    let wire = Profile::extended_114d_proof();
    let ticket = phase2_ticket(280);
    for ticketed in [true, false] {
        let (client, server) = PeerStream::test_pair().unwrap();
        let node = spawn_node(server, wire, ProofResult::rejected(ProofStatus::Expired, "challenge expired"));
        client.set_read_timeout(Some(TIMEOUT)).unwrap();
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        let error = join_over_stream(client, fp(1), ticketed.then_some(ticket.as_slice()), &logon(), wire, None, &[], &mut build)
            .err()
            .unwrap();
        let ModNegotiationError::Io(io_error) = &error else { panic!("{error:?}") };
        assert_eq!(io_error.kind(), ErrorKind::PermissionDenied);
        assert_eq!(ticket_join_error(io_error), None, "Stage-B 0xED Expired must not be relabelled as a ticket error");
        assert!(io_error.to_string().contains("challenge expired"), "{io_error}");
        let _ = node.join();
    }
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
    let pending = PendingQuic { cli: cli.quic, proof_profile, ..Default::default() };
    if let Some(settings) = expect_policy(pending.activate(Some("realm.example")), TransportPolicy::QuicOnly) {
        assert_eq!(settings.proof_profile, Some(RealmProofProfileMode::D2r));
        assert!(!settings.realm_roots_der.is_empty());
    }

    // Without any QUIC config or legacy CA, --realm-proof-profile alone still fails closed.
    let mut orphan = args(&["--realm-proof-profile", "d2r", "realm"]);
    let orphan_cli = take_startup_flags(&mut orphan).unwrap();
    assert!(orphan_cli.resolve_paths_with(None, None, None).is_err());
}

const INVALID: Option<EnvRef<'static>> = Some(EnvRef::InvalidUtf8);

fn invalid_env(transport: Option<&'static str>, ca_cert: bool, spki_pins: bool) -> QuicEnv<'static> {
    QuicEnv {
        transport: transport.map(EnvRef::Value),
        ca_cert: ca_cert.then_some(EnvRef::InvalidUtf8),
        spki_pins: spki_pins.then_some(EnvRef::InvalidUtf8),
    }
}

fn cli_quic_only() -> QuicCliOptions {
    QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..Default::default() }
}

#[test]
fn env_vars_keep_non_unicode_values_and_convert_from_text() {
    assert_eq!(EnvVar::from("x"), EnvVar::Value("x".into()));
    assert_eq!(EnvVar::InvalidUtf8.text(), None);
    assert_eq!(EnvVar::Value("x".into()).text(), Some("x"));
    assert_eq!(EnvVar::from_os("D2R_REALM_TEST_VAR_THAT_IS_NEVER_SET"), None);
    assert_eq!(EnvRef::InvalidUtf8.text(ENV_CA_CERT).unwrap_err(), "D2R_REALM_CA_CERT is not valid UTF-8");
}

#[cfg(unix)]
#[test]
fn from_os_reports_a_non_unicode_process_variable() {
    use std::os::unix::ffi::OsStringExt;
    let name = "D2R_REALM_TEST_NON_UNICODE_VAR";
    // SAFETY: the variable is private to this test and no other test reads it.
    unsafe { std::env::set_var(name, std::ffi::OsString::from_vec(vec![0x66, 0xff, 0x6f])) };
    assert_eq!(EnvVar::from_os(name), Some(EnvVar::InvalidUtf8));
    unsafe { std::env::remove_var(name) };
}

#[test]
fn a_winning_non_unicode_transport_fails_closed_and_a_cli_transport_never_reads_it() {
    let none = QuicCliOptions::default();
    let env = QuicEnv { transport: INVALID, ..Default::default() };
    assert_eq!(resolve(&none, env, None).unwrap_err(), "D2R_REALM_TRANSPORT is not valid UTF-8");
    assert_eq!(QuicSettings::plan_handoff(&none, env, None).unwrap_err(), "D2R_REALM_TRANSPORT is not valid UTF-8");
    let tcp = QuicCliOptions { transport: Some(TransportPolicy::Tcp), ..Default::default() };
    expect_policy(resolve(&tcp, env, None), TransportPolicy::Tcp).unwrap();
    // The preset is the lowest layer, so an invalid env transport still wins over it.
    let quic_preset = preset(true, None, &[]);
    assert!(resolve(&none, env, Some(&quic_preset)).unwrap_err().contains("not valid UTF-8"));
}

#[test]
fn non_unicode_ca_and_pins_are_ignored_with_the_warning_under_tcp() {
    let none = QuicCliOptions::default();
    for env in [invalid_env(None, true, true), invalid_env(Some("tcp"), true, true)] {
        let settings = resolve(&none, env, None).unwrap();
        assert_eq!(settings.policy, TransportPolicy::Tcp);
        assert!(settings.realm_roots_der.is_empty() && settings.spki_pins.is_empty());
        assert_eq!(env_ignored_under_tcp(&none, env), [ENV_SPKI_PINS, ENV_CA_CERT]);
        let plan = QuicSettings::plan_handoff(&none, env, None).unwrap();
        assert_eq!(plan, HandoffQuicPlan { policy: TransportPolicy::Tcp, ca_certs: Vec::new(), spki_pins_hex: Vec::new() });
    }
    // A CLI pin still fails closed under tcp whatever the env holds.
    let cli_pin = QuicCliOptions { spki_pins: vec![fp(1)], ..Default::default() };
    assert!(resolve(&cli_pin, invalid_env(None, true, true), None).unwrap_err().contains("--realm-spki-pin requires"));
}

#[cfg(feature = "quic")]
#[test]
fn winning_non_unicode_ca_or_pins_fail_closed_under_a_quic_policy_and_cli_layers_override_them() {
    let files = EphemeralHostCertFiles::generate().unwrap();
    let quic_env = |ca: bool, pins: bool| invalid_env(Some("quic-only"), ca, pins);
    let none = QuicCliOptions::default();
    assert_eq!(resolve(&none, quic_env(true, false), None).unwrap_err(), "D2R_REALM_CA_CERT is not valid UTF-8");
    let with_ca = QuicCliOptions { realm_ca_certs: vec![files.cert_path().to_owned()], ..Default::default() };
    assert_eq!(resolve(&with_ca, quic_env(false, true), None).unwrap_err(), "D2R_REALM_SPKI_PINS is not valid UTF-8");
    assert_eq!(QuicSettings::plan_handoff(&with_ca, quic_env(false, true), None).unwrap_err(), "D2R_REALM_SPKI_PINS is not valid UTF-8");
    // The CLI CA root and the CLI pins each override their own invalid env twin.
    let cli_pin = QuicCliOptions { spki_pins: vec![fp(1)], ..with_ca };
    let settings = resolve(&cli_pin, quic_env(true, true), None).unwrap();
    assert_eq!((settings.realm_roots_der, settings.spki_pins), (ca_der(&files), vec![fp(1)]));
    // CLI --quic-only overrides an invalid env transport, and the other CLI layers still hide the invalid env twins.
    let cli = QuicCliOptions { transport: Some(TransportPolicy::QuicOnly), ..cli_pin };
    let invalid_all = QuicEnv { transport: INVALID, ca_cert: INVALID, spki_pins: INVALID };
    assert_eq!(resolve(&cli, invalid_all, None).unwrap().policy, TransportPolicy::QuicOnly);
    // A preset CA is the lowest layer: an invalid env twin still wins over it.
    let quic_preset = preset(true, Some(files.cert_path()), &[fp(4)]);
    assert!(resolve(&none, invalid_env(None, true, false), Some(&quic_preset)).unwrap_err().contains("D2R_REALM_CA_CERT"));
}

#[cfg(feature = "quic")]
#[test]
fn plan_handoff_follows_cli_then_env_then_preset_and_keeps_paths_and_lowercase_pins() {
    let files = EphemeralHostCertFiles::generate().unwrap();
    let other = EphemeralHostCertFiles::generate().unwrap();
    let tcp_preset = preset(false, None, &[]);
    let cli = QuicCliOptions { realm_ca_certs: vec![files.cert_path().to_owned()], ..cli_quic_only() };
    let plan = QuicSettings::plan_handoff(&cli, QuicEnv::default(), Some(&tcp_preset)).unwrap();
    assert_eq!(plan, HandoffQuicPlan { policy: TransportPolicy::QuicOnly, ca_certs: vec![files.cert_path().to_owned()], spki_pins_hex: Vec::new() });

    // CLI pins replace env and preset pins, env pins replace preset pins, and the output is lowercase hex.
    let quic_preset = preset(true, Some(other.cert_path()), &[fp(4)]);
    let preset_plan = QuicSettings::plan_handoff(&QuicCliOptions::default(), QuicEnv::default(), Some(&quic_preset)).unwrap();
    assert_eq!(preset_plan.ca_certs, vec![other.cert_path().to_owned()]);
    assert_eq!(preset_plan.spki_pins_hex, [hex(4)]);
    let env_pins = format!("{}, {}", hex(5).to_uppercase(), hex(6));
    let env_plan = QuicSettings::plan_handoff(&QuicCliOptions::default(), env(None, None, Some(&env_pins)), Some(&quic_preset)).unwrap();
    assert_eq!(env_plan.spki_pins_hex, [hex(5), hex(6)]);
    let cli_pins = QuicCliOptions { spki_pins: vec![fp(7)], ..Default::default() };
    let cli_plan = QuicSettings::plan_handoff(&cli_pins, env(None, None, Some(&env_pins)), Some(&quic_preset)).unwrap();
    assert_eq!((cli_plan.policy, cli_plan.spki_pins_hex), (TransportPolicy::QuicOnly, vec![hex(7)]));

    // The env CA path wins over the preset CA; the env transport can turn a quic-only preset into dual or tcp.
    let env_ca = files.cert_path().to_str().unwrap();
    let dual = QuicSettings::plan_handoff(&QuicCliOptions::default(), env(Some("dual"), Some(env_ca), None), Some(&quic_preset)).unwrap();
    assert_eq!((dual.policy, dual.ca_certs), (TransportPolicy::Dual, vec![PathBuf::from(env_ca)]));
    let tcp = QuicSettings::plan_handoff(&QuicCliOptions::default(), env(Some("tcp"), None, None), Some(&quic_preset)).unwrap();
    assert_eq!(tcp, HandoffQuicPlan { policy: TransportPolicy::Tcp, ca_certs: Vec::new(), spki_pins_hex: Vec::new() });
}

#[test]
fn plan_handoff_rejects_what_activation_rejects() {
    let pin = QuicCliOptions { spki_pins: vec![fp(1)], ..Default::default() };
    assert_eq!(
        QuicSettings::plan_handoff(&pin, QuicEnv::default(), None).unwrap_err(),
        "--realm-spki-pin requires --quic-only (or D2R_REALM_TRANSPORT=dual|quic-only)"
    );
    let root = QuicCliOptions { realm_ca_certs: vec![PathBuf::from("root-cert.pem")], ..Default::default() };
    assert!(QuicSettings::plan_handoff(&root, QuicEnv::default(), None).unwrap_err().contains("--realm-ca-cert requires"));
    let err = QuicSettings::plan_handoff(&cli_quic_only(), QuicEnv::default(), None).unwrap_err();
    assert!(err.contains("realm CA root") || err.contains("quic feature"), "{err}");
    let missing = QuicCliOptions { realm_ca_certs: vec![PathBuf::from("/nonexistent/root-cert.pem")], ..cli_quic_only() };
    let err = QuicSettings::plan_handoff(&missing, QuicEnv::default(), None).unwrap_err();
    assert!(err.contains("--realm-ca-cert") || err.contains("quic feature"), "{err}");
    let too_many = QuicCliOptions { spki_pins: (1..=5).map(fp).collect(), ..cli_quic_only() };
    assert!(QuicSettings::plan_handoff(&too_many, QuicEnv::default(), None).is_err());
    let lone_fp = QuicCliOptions { node_fp: Some(fp(1)), ..Default::default() };
    assert!(QuicSettings::plan_handoff(&lone_fp, QuicEnv::default(), None).unwrap_err().contains("together"));
}

#[test]
fn a_pending_non_unicode_proof_profile_blocks_activation_and_the_hand_off_plan() {
    let pending = PendingQuic { proof_profile_env_invalid: true, ..Default::default() };
    let expected = "D2R_REALM_PROOF_PROFILE is not valid UTF-8";
    assert_eq!(pending.activate(Some("realm.example")).unwrap_err(), expected);
    assert_eq!(pending.plan_handoff(None).unwrap_err(), expected);
    // Offline play never activates, so a staged valid profile alone breaks nothing.
    let staged = PendingQuic { proof_profile: Some(RealmProofProfileMode::D2r), ..Default::default() };
    assert_eq!(staged.plan_handoff(None).unwrap().policy, TransportPolicy::Tcp);
}

#[test]
fn pending_child_proof_args_read_the_staged_profile_until_the_settings_are_active() {
    let staged = PendingQuic { proof_profile: Some(RealmProofProfileMode::D2r), ..Default::default() };
    assert_eq!(effective_proof_profile(None, Some(&staged)), Some(RealmProofProfileMode::D2r));
    assert_eq!(effective_proof_profile(None, None), None);
    let active = QuicSettings { proof_profile: Some(RealmProofProfileMode::Extended114d), ..Default::default() };
    assert_eq!(effective_proof_profile(Some(&active), Some(&staged)), Some(RealmProofProfileMode::Extended114d));
    assert_eq!(effective_proof_profile(Some(&QuicSettings::default()), Some(&staged)), None);

    let flags = |mode: RealmProofProfileMode| vec!["--realm-proof-profile".to_owned(), mode.as_cli_value().to_owned()];
    assert_eq!(crate::realm_proof::proof_args_with(Some(RealmProofProfileMode::D2r)), flags(RealmProofProfileMode::D2r));
    assert!(crate::realm_proof::proof_args_with(None).is_empty());
    // The scoped active settings win over the staged inputs, as the thread-local slot does for `settings()`.
    with_settings_for_test(active, || {
        assert_eq!(crate::realm_proof::pending_child_proof_args(), flags(RealmProofProfileMode::Extended114d));
        assert_eq!(crate::realm_proof::child_proof_args(), flags(RealmProofProfileMode::Extended114d));
    });
    with_settings_for_test(QuicSettings::default(), || assert!(crate::realm_proof::pending_child_proof_args().is_empty()));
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

fn v1_ticket_with_nonce(nonce: [u8; 16]) -> Vec<u8> {
    let mut ticket = vec![0x5A; 280];
    ticket[0] = 1;
    ticket[16..32].copy_from_slice(&nonce);
    ticket
}

#[test]
fn ticket_nonce_hash_hashes_v1_nonce_and_rejects_invalid_tickets() {
    use sha2::{Digest, Sha256};

    let nonce = [0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x42];
    let mut ticket = v1_ticket_with_nonce(nonce);
    let expected: [u8; 32] = Sha256::digest(nonce).into();
    assert_eq!(ticket_nonce_hash(&ticket).unwrap(), expected);

    ticket[1] ^= 0xFF;
    ticket[279] ^= 0xFF;
    assert_eq!(ticket_nonce_hash(&ticket).unwrap(), expected);

    let mut different_nonce = ticket.clone();
    different_nonce[16] ^= 0x01;
    assert_ne!(ticket_nonce_hash(&different_nonce).unwrap(), expected);

    for bad_len in [0, 16, 32, 279, 281, d2_transport::preface::MAX_TICKET_LEN] {
        let mut bad = vec![0x33; bad_len];
        if !bad.is_empty() {
            bad[0] = 1;
        }
        let err = ticket_nonce_hash(&bad).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "len={bad_len}");
    }

    for bad_version in [0u8, 2, 0xFF] {
        let mut bad = v1_ticket_with_nonce(nonce);
        bad[0] = bad_version;
        let err = ticket_nonce_hash(&bad).unwrap_err();
        assert_eq!(err.kind(), ErrorKind::InvalidInput, "version={bad_version}");
        let msg = err.to_string();
        assert!(!msg.contains("0x11") && !msg.contains("17, 34"), "nonce bytes leaked: {msg}");
    }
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
            player_hosted: false,
            region_id: None,
            host_name: None,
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
    fn phase2_tickets_ride_the_preface_verbatim_before_the_native_proof_and_mods() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        for len in [280, d2_transport::preface::MAX_TICKET_LEN] {
            let ticket = phase2_ticket(len);
            let seen = accept_node(&node, native().with_realm_proof());
            let target = target(&node, &endpoint, vec![node.addr], Some(ticket.clone()));
            let mut bound = None;
            let mut build = |_: &ProofChallenge, binding: &[u8; 32]| {
                bound = Some(*binding);
                Ok(presentation())
            };
            let session =
                connect_realm_quic_with(&target, &logon(), TIMEOUT, None, Some(native()), false, &[], &mut build).unwrap();
            assert_eq!(session.d2r_profile(), Some(native()));
            assert_eq!(session.mod_manifest(), Some(&ModManifest::default()));
            let seen = seen.join().unwrap();
            assert_eq!(seen.preface.ticket, ticket, "{len}-byte ticket forwarded verbatim");
            assert_eq!(bound, Some(seen.binding));
            assert_eq!(seen.presentation, presentation());
            drop(session);
        }
    }

    #[test]
    fn an_oversized_ticket_is_refused_before_any_dial() {
        let node = node();
        let endpoint = client(Duration::from_millis(300));
        let dead = {
            let socket = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
            socket.local_addr().unwrap()
        };
        let ticket = phase2_ticket(d2_transport::preface::MAX_TICKET_LEN + 1);
        let target = target(&node, &endpoint, vec![dead], Some(ticket.clone()));
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        let error = connect_realm_quic_with(&target, &logon(), TIMEOUT, None, None, false, &[], &mut build).err().unwrap();
        // a dial to the dead candidate would end PermissionDenied or TimedOut, never InvalidInput
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput && ticket_join_error(e) == Some(TicketJoinError::Invalid)), "{error:?}");
        assert!(!format!("{error:?}").contains(&format!("{:?}", &ticket[..8])), "the ticket bytes leaked");
    }

    #[test]
    fn a_node_that_drops_the_stream_after_the_preface_refuses_the_ticket() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let listener = node.listener.try_clone().unwrap();
        let ticket = phase2_ticket(280);
        let served = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let preface = GsPreface::read_from_stream(&mut stream, PREFACE_DEADLINE).unwrap();
            drop(stream);
            preface
        });
        let target = target(&node, &endpoint, vec![node.addr], Some(ticket.clone()));
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        let error = connect_realm_quic_with(&target, &logon(), TIMEOUT, None, None, false, &[], &mut build).err().unwrap();
        let ModNegotiationError::Io(io_error) = &error else { panic!("{error:?}") };
        assert_eq!(ticket_join_error(io_error), Some(TicketJoinError::Refused), "{io_error:?}");
        assert!(io_error.to_string().contains("please try joining again"), "{io_error}");
        assert_eq!(served.join().unwrap().ticket, ticket);
    }

    #[test]
    fn a_preface_write_failure_is_not_classified_as_a_stage_a_ticket_refusal() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let (stream, binding) = open_game_stream(&target(&node, &endpoint, vec![node.addr], None), TIMEOUT).unwrap();
        // Closing the client endpoint aborts the stream before GsPreface can be written.
        endpoint.close();
        let ticket = phase2_ticket(280);
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        let error = join_over_stream(
            stream,
            binding,
            Some(&ticket),
            &logon(),
            Profile::extended_114d_proof(),
            None,
            &[],
            &mut build,
        )
        .err()
        .unwrap();
        let ModNegotiationError::Io(io_error) = &error else { panic!("{error:?}") };
        assert_eq!(
            ticket_join_error(io_error),
            None,
            "preface write failure must not be called TicketJoinError::Refused: {io_error:?}"
        );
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
    fn extended_native_join_over_quic_negotiates_the_wide_stat_profile_with_and_without_a_ticket() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        for build_id in [93847, 95032] {
            let base = Profile::new(build_id, d2r::EXTENDED_CAPABILITIES);
            for ticket in [None, Some(phase2_ticket(280))] {
                let seen = accept_node(&node, base.with_realm_proof());
                let target = target(&node, &endpoint, vec![node.addr], ticket.clone());
                let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
                let session =
                    connect_realm_quic_with(&target, &logon(), TIMEOUT, None, Some(base), false, &[], &mut build).unwrap();
                assert_eq!(session.d2r_profile(), Some(base));
                assert_eq!(session.d2r_profile().map(Profile::data_profile), Some(d2_tables::DataProfile::D2r34Extended));
                assert_eq!(session.mod_manifest(), Some(&ModManifest::default()));
                let seen = seen.join().unwrap();
                assert_eq!(seen.preface.ticket, ticket.unwrap_or_default());
                assert_eq!(seen.presentation, presentation());
                drop(session);
            }
        }
    }

    #[test]
    fn extended_native_join_over_quic_without_proof_negotiates_the_wide_stat_profile() {
        let node = node();
        let endpoint = client(Duration::from_secs(5));
        let base = Profile::new(95032, d2r::EXTENDED_CAPABILITIES);
        let listener = node.listener.try_clone().unwrap();
        let served = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let preface = GsPreface::read_from_stream(&mut stream, PREFACE_DEADLINE).unwrap();
            d2r::negotiate_server_with_mods(&mut stream, base, &ModManifest::default()).unwrap();
            stream.write_all(&open_game::GREETING).unwrap();
            let mut login = [0u8; 37];
            stream.read_exact(&mut login).unwrap();
            finish_join(&mut stream);
            preface
        });
        let target = target(&node, &endpoint, vec![node.addr], None);
        let session = connect_without_proof(&target, &logon(), TIMEOUT, Some(base), false, &[]).unwrap();
        assert_eq!(session.d2r_profile(), Some(base));
        assert!(session.is_compressed());
        assert_eq!(served.join().unwrap(), GsPreface::empty());

        let ticketed = QuicTarget { ticket: Some(vec![9]), ..target };
        let error = connect_without_proof(&ticketed, &logon(), TIMEOUT, Some(base), false, &[]).err().unwrap();
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput && ticket_join_error(e) == Some(TicketJoinError::NeedsProof)), "{error:?}");
    }

    #[test]
    fn a_stash_or_partial_profile_never_reaches_a_quic_dial_on_the_non_stash_join() {
        let node = node();
        let endpoint = client(Duration::from_secs(1));
        let (sentinel, addr) = udp_sentinel();
        let target = target(&node, &endpoint, vec![addr], None);
        let mut build = |_: &ProofChallenge, _: &[u8; 32]| Ok(presentation());
        for caps in [d2r::STASH_CAPABILITIES, d2r::EXTENDED_STASH_CAPABILITIES, d2r::REQUIRED_CAPABILITIES] {
            let base = Profile::new(95032, caps);
            let error = connect_realm_quic_with(&target, &logon(), TIMEOUT, None, Some(base), false, &[], &mut build).err().unwrap();
            assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput), "{caps:#x}: {error:?}");
            let error = connect_realm_quic(&target, &logon(), TIMEOUT, None, Some(base), false, &[]).err().unwrap();
            assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput), "{caps:#x}: {error:?}");
        }
        assert!(sentinel_is_silent(&sentinel), "a QUIC dial happened");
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
        assert!(matches!(&error, ModNegotiationError::Io(e) if e.kind() == ErrorKind::InvalidInput && ticket_join_error(e) == Some(TicketJoinError::NeedsProof)), "{error:?}");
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

    #[test]
    fn prioritize_candidates_places_verified_peer_first_without_duplicates() {
        let dead = sock("192.0.2.1:4000");
        let a = sock("192.0.2.2:4000");
        let b = sock("192.0.2.3:4000");
        let mapped_a = sock("[::ffff:192.0.2.2]:4000");
        let nat_c = sock("198.51.100.9:51234");

        assert_eq!(prioritize_candidates(&[dead, a, b], a), vec![a, dead, b]);
        assert_eq!(prioritize_candidates(&[dead, mapped_a, b], a), vec![a, dead, b]);
        assert_eq!(prioritize_candidates(&[dead, a], nat_c), vec![nat_c, dead, a]);
    }

    #[test]
    fn punch_reach_exchanges_d2pn_on_shared_endpoint_before_opening_game_stream() {
        use d2_transport::JoinReach;
        use d2_transport::quic::{PunchConfig, PunchDirection, PunchOutcome};

        let node = node();
        let endpoint = QuicEndpoint::client_default().unwrap();
        let client_port = endpoint.local_addr().unwrap().port();
        let client_v4 = SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), client_port);

        let nonce = [0xA1; 16];
        let ticket = v1_ticket_with_nonce(nonce);
        let nonce_hash = ticket_nonce_hash(&ticket).unwrap();

        let (dead_sentinel, dead_addr) = udp_sentinel();
        let server_ep = Arc::clone(&node._endpoint);
        let listener = node.listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let outcome = server_ep
                .punch_and_wait(client_v4, &nonce_hash, PunchDirection::NodeToClient, PunchConfig::default())
                .unwrap();
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let binding = stream.channel_binding().unwrap();
            let mut probe = [0u8; 10];
            stream.read_exact(&mut probe).unwrap();
            (outcome, binding, probe)
        });

        let mut punch_target = target(&node, &endpoint, vec![dead_addr, node.addr], Some(ticket));
        punch_target.reach = JoinReach::Punch;
        let started = std::time::Instant::now();
        let (mut stream, client_binding) = open_game_stream(&punch_target, TIMEOUT).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "concurrent punch should finish quickly");
        stream.write_all(b"punch-live").unwrap();
        drop(stream);

        let (outcome, server_binding, probe) = server.join().unwrap();
        assert!(
            matches!(outcome, PunchOutcome::PeerVerified { from, packets_sent, .. } if from == client_v4 && packets_sent >= 1),
            "expected server PeerVerified from {client_v4}, got {outcome:?}"
        );
        assert_eq!(client_binding, server_binding);
        assert_eq!(&probe, b"punch-live");
        drop(dead_sentinel);
    }

    #[test]
    fn punch_reach_rejects_missing_or_invalid_ticket_before_sending_packets() {
        use d2_transport::JoinReach;

        let node = node();
        let endpoint = client(Duration::from_millis(300));
        let (sentinel, addr) = udp_sentinel();

        let mut bad_version = v1_ticket_with_nonce([0x55; 16]);
        bad_version[0] = 2;
        for ticket in [None, Some(vec![1; 100]), Some(bad_version)] {
            let mut punch_target = target(&node, &endpoint, vec![addr], ticket);
            punch_target.reach = JoinReach::Punch;
            let err = open_game_stream(&punch_target, TIMEOUT).unwrap_err();
            assert_eq!(err.kind(), ErrorKind::InvalidInput, "{err}");
        }
        assert!(sentinel_is_silent(&sentinel), "invalid punch ticket must not send UDP packets");
    }

    #[test]
    fn punch_reach_falls_through_to_connect_candidates_after_burst_completed() {
        use d2_transport::JoinReach;
        use d2_transport::quic::{PUNCH_PACKET_LEN, PunchDirection, verify_punch_packet};

        let node = node();
        let endpoint = QuicEndpoint::client_default().unwrap();
        let (sentinel, sentinel_addr) = udp_sentinel();

        let nonce = [0xC3; 16];
        let ticket = v1_ticket_with_nonce(nonce);
        let nonce_hash = ticket_nonce_hash(&ticket).unwrap();

        let listener = node.listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let mut buf = [0u8; 8];
            stream.read_exact(&mut buf).unwrap();
            buf
        });

        let mut punch_target = target(&node, &endpoint, vec![sentinel_addr, node.addr], Some(ticket));
        punch_target.reach = JoinReach::Punch;
        let (mut stream, _) = open_game_stream(&punch_target, TIMEOUT).unwrap();
        stream.write_all(b"fallback").unwrap();
        drop(stream);

        assert_eq!(&server.join().unwrap(), b"fallback");

        let mut saw_valid_punch = false;
        let mut buf = [0u8; 1500];
        while let Ok((n, _)) = sentinel.recv_from(&mut buf) {
            if n == PUNCH_PACKET_LEN && verify_punch_packet(&buf[..n], &nonce_hash, PunchDirection::ClientToNode) {
                saw_valid_punch = true;
            }
        }
        assert!(saw_valid_punch, "expected verified ClientToNode D2PN burst to candidate");
    }

    #[test]
    fn direct_reach_opens_game_stream_without_punch_packets_or_ticket() {
        use d2_transport::quic::is_punch_header;

        let node = node();
        let endpoint = QuicEndpoint::client_default().unwrap();
        let listener = node.listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let binding = stream.channel_binding().unwrap();
            let mut buf = [0u8; 6];
            stream.read_exact(&mut buf).unwrap();
            (binding, buf)
        });

        let direct_target = target(&node, &endpoint, vec![node.addr], None);
        let (mut stream, client_binding) = open_game_stream(&direct_target, TIMEOUT).unwrap();
        stream.write_all(b"direct").unwrap();
        drop(stream);
        let (server_binding, buf) = server.join().unwrap();
        assert_eq!(client_binding, server_binding);
        assert_eq!(&buf, b"direct");

        let probe_endpoint = client(Duration::from_millis(200));
        let (sentinel, sentinel_addr) = udp_sentinel();
        let probe_target = target(&node, &probe_endpoint, vec![sentinel_addr], Some(v1_ticket_with_nonce([0x77; 16])));
        assert!(open_game_stream(&probe_target, Duration::from_millis(200)).is_err());

        let mut received = 0usize;
        let mut pkt = [0u8; 1500];
        while let Ok((n, _)) = sentinel.recv_from(&mut pkt) {
            received += 1;
            assert!(!is_punch_header(&pkt[..n]), "JoinReach::Direct must never send D2PN packets");
        }
        assert!(received > 0, "expected QUIC dial datagrams on sentinel");
    }

    fn dual_stack_node() -> Node {
        let identity = Identity::generate_self_signed(&["localhost".to_owned()]).unwrap();
        let fingerprint = identity.fingerprint();
        let config = ServerEndpointConfig::new(sock("[::]:0"), identity, vec![ALPN_GS.to_vec()]);
        let (endpoint, listener) = QuicEndpoint::server(config).unwrap();
        Node { addr: listener.local_addr().unwrap(), _endpoint: endpoint, listener, fingerprint }
    }

    fn udp_sentinel_v6() -> (std::net::UdpSocket, SocketAddr) {
        let socket = std::net::UdpSocket::bind("[::1]:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let addr = socket.local_addr().unwrap();
        (socket, addr)
    }

    fn sentinel_saw_verified_punch(
        socket: &std::net::UdpSocket,
        nonce_hash: &[u8; 32],
        direction: d2_transport::quic::PunchDirection,
    ) -> bool {
        use d2_transport::quic::{PUNCH_PACKET_LEN, verify_punch_packet};

        socket.set_nonblocking(false).unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(250))).unwrap();
        let mut buf = [0u8; 1500];
        let mut saw = false;
        while let Ok((n, _)) = socket.recv_from(&mut buf) {
            if n == PUNCH_PACKET_LEN && verify_punch_packet(&buf[..n], nonce_hash, direction) {
                saw = true;
                socket.set_nonblocking(true).unwrap();
            }
        }
        saw
    }

    #[test]
    fn compatible_punch_candidates_filters_v6_only_on_v4_sockets() {
        let v4_local = sock("127.0.0.1:5000");
        let v6_local = sock("[::]:5000");
        let v6 = sock("[2001:db8::1]:4000");
        let v4 = sock("192.0.2.10:4000");
        let mapped_v4 = sock("[::ffff:192.0.2.10]:4000");

        assert_eq!(compatible_punch_candidates(v4_local, &[v6, v4, mapped_v4]), vec![v4]);
        assert_eq!(compatible_punch_candidates(v4_local, &[v6]), Vec::<SocketAddr>::new());
        assert_eq!(compatible_punch_candidates(v6_local, &[v6, v4, mapped_v4]), vec![v6, v4]);
        assert_eq!(compatible_punch_candidates(v6_local, &[v4, v6]), vec![v4, v6]);
    }

    #[test]
    fn punch_reach_ipv6_loopback_exchanges_d2pn_and_connects_on_shared_dual_stack_socket() {
        use d2_transport::JoinReach;
        use d2_transport::quic::{PunchConfig, PunchDirection, PunchOutcome};

        let node = dual_stack_node();
        let endpoint = QuicEndpoint::client_default().unwrap();
        let client_local = endpoint.local_addr().unwrap();
        assert!(node.addr.is_ipv6() && client_local.is_ipv6(), "expected dual-stack [::]:0 endpoints");

        let server_v6 = SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), node.addr.port());
        let client_v6 = SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), client_local.port());
        let ticket = v1_ticket_with_nonce([0xB2; 16]);
        let nonce_hash = ticket_nonce_hash(&ticket).unwrap();

        let server_ep = Arc::clone(&node._endpoint);
        let listener = node.listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let outcome = server_ep
                .punch_and_wait(client_v6, &nonce_hash, PunchDirection::NodeToClient, PunchConfig::default())
                .unwrap();
            let (mut stream, peer_addr) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let binding = stream.channel_binding().unwrap();
            let mut probe = [0u8; 10];
            stream.read_exact(&mut probe).unwrap();
            (outcome, binding, peer_addr, probe)
        });

        let mut punch_target = target(&node, &endpoint, vec![server_v6], Some(ticket));
        punch_target.reach = JoinReach::Punch;
        let started = std::time::Instant::now();
        let (mut stream, client_binding) = open_game_stream(&punch_target, TIMEOUT).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "IPv6 loopback punch should finish quickly");
        stream.write_all(b"punch-v6!!").unwrap();
        drop(stream);

        let (outcome, server_binding, peer_addr, probe) = server.join().unwrap();
        assert_eq!(endpoint.local_addr().unwrap(), client_local);
        assert!(
            matches!(outcome, PunchOutcome::PeerVerified { from, packets_sent, .. } if from == client_v6 && packets_sent >= 1),
            "expected server PeerVerified from {client_v6}, got {outcome:?}"
        );
        assert_eq!(d2_transport::udp::canonical_addr(peer_addr), client_v6);
        assert_eq!(client_binding, server_binding);
        assert_eq!(&probe, b"punch-v6!!");
    }

    #[test]
    fn punch_reach_mixed_family_candidates_verify_and_connect_either_order() {
        use d2_transport::JoinReach;
        use d2_transport::quic::{PunchConfig, PunchDirection, PunchOutcome};

        for live_is_v6 in [false, true] {
            let node = dual_stack_node();
            let endpoint = QuicEndpoint::client_default().unwrap();
            let client_local = endpoint.local_addr().unwrap();
            assert!(node.addr.is_ipv6() && client_local.is_ipv6(), "expected dual-stack [::]:0 endpoints");

            let (dead_sentinel, dead_addr, live_addr, expected_client, payload) = if live_is_v6 {
                let (sentinel, dead_v4) = udp_sentinel();
                (
                    sentinel,
                    dead_v4,
                    SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), node.addr.port()),
                    SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), client_local.port()),
                    *b"mixed-v6!!",
                )
            } else {
                let (sentinel, dead_v6) = udp_sentinel_v6();
                (
                    sentinel,
                    dead_v6,
                    SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), node.addr.port()),
                    SocketAddr::new(std::net::Ipv4Addr::LOCALHOST.into(), client_local.port()),
                    *b"mixed-v4!!",
                )
            };

            let ticket = v1_ticket_with_nonce(if live_is_v6 { [0xD4; 16] } else { [0xE5; 16] });
            let nonce_hash = ticket_nonce_hash(&ticket).unwrap();

            let server_ep = Arc::clone(&node._endpoint);
            let listener = node.listener.try_clone().unwrap();
            let server = thread::spawn(move || {
                let outcome = server_ep
                    .punch_and_wait(expected_client, &nonce_hash, PunchDirection::NodeToClient, PunchConfig::default())
                    .unwrap();
                let (mut stream, peer_addr) = listener.accept().unwrap();
                stream.set_read_timeout(Some(TIMEOUT)).unwrap();
                let binding = stream.channel_binding().unwrap();
                let mut probe = [0u8; 10];
                stream.read_exact(&mut probe).unwrap();
                (outcome, binding, peer_addr, probe)
            });

            let mut punch_target = target(&node, &endpoint, vec![dead_addr, live_addr], Some(ticket));
            punch_target.reach = JoinReach::Punch;
            let started = std::time::Instant::now();
            let (mut stream, client_binding) = open_game_stream(&punch_target, TIMEOUT).unwrap();
            assert!(started.elapsed() < Duration::from_secs(1), "mixed-family punch should finish quickly");
            stream.write_all(&payload).unwrap();
            drop(stream);

            let (outcome, server_binding, peer_addr, probe) = server.join().unwrap();
            assert!(
                matches!(outcome, PunchOutcome::PeerVerified { from, packets_sent, .. } if from == expected_client && packets_sent >= 1),
                "expected server PeerVerified from {expected_client}, got {outcome:?}"
            );
            assert_eq!(d2_transport::udp::canonical_addr(peer_addr), expected_client);
            assert_eq!(client_binding, server_binding);
            assert_eq!(probe, payload);
            assert!(
                sentinel_saw_verified_punch(&dead_sentinel, &nonce_hash, PunchDirection::ClientToNode),
                "expected client to punch primary dead candidate {dead_addr} alongside {live_addr}"
            );
        }
    }

    #[test]
    fn punch_reach_ipv4_only_client_skips_ipv6_and_punches_ipv4() {
        use d2_transport::JoinReach;
        use d2_transport::quic::{PunchConfig, PunchDirection, PunchOutcome};

        let node = node();
        let endpoint = QuicEndpoint::client(ClientEndpointConfig {
            bind_addr: Some(sock("127.0.0.1:0")),
            ..Default::default()
        })
        .unwrap();
        let client_v4 = endpoint.local_addr().unwrap();
        assert!(client_v4.is_ipv4(), "expected IPv4-only client socket, got {client_v4}");

        let (v6_sentinel, v6_addr) = udp_sentinel_v6();
        let ticket = v1_ticket_with_nonce([0xF6; 16]);
        let nonce_hash = ticket_nonce_hash(&ticket).unwrap();

        assert_eq!(
            punch_candidates(&endpoint, &[v6_addr], &nonce_hash, PunchConfig::default()).unwrap(),
            None,
            "v4-only socket with only v6 candidates should return Ok(None) cleanly"
        );

        let server_ep = Arc::clone(&node._endpoint);
        let listener = node.listener.try_clone().unwrap();
        let server = thread::spawn(move || {
            let outcome = server_ep
                .punch_and_wait(client_v4, &nonce_hash, PunchDirection::NodeToClient, PunchConfig::default())
                .unwrap();
            let (mut stream, peer_addr) = listener.accept().unwrap();
            stream.set_read_timeout(Some(TIMEOUT)).unwrap();
            let binding = stream.channel_binding().unwrap();
            let mut probe = [0u8; 9];
            stream.read_exact(&mut probe).unwrap();
            (outcome, binding, peer_addr, probe)
        });

        let mut punch_target = target(&node, &endpoint, vec![v6_addr, node.addr], Some(ticket));
        punch_target.reach = JoinReach::Punch;
        let started = std::time::Instant::now();
        let (mut stream, client_binding) = open_game_stream(&punch_target, TIMEOUT).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "v4-only filtered punch should finish quickly");
        stream.write_all(b"v4-only!!").unwrap();
        drop(stream);

        let (outcome, server_binding, peer_addr, probe) = server.join().unwrap();
        assert!(
            matches!(outcome, PunchOutcome::PeerVerified { from, packets_sent, .. } if from == client_v4 && packets_sent >= 1),
            "expected server PeerVerified from {client_v4}, got {outcome:?}"
        );
        assert_eq!(d2_transport::udp::canonical_addr(peer_addr), client_v4);
        assert_eq!(client_binding, server_binding);
        assert_eq!(&probe, b"v4-only!!");
        assert!(sentinel_is_silent(&v6_sentinel), "IPv4-only client must skip incompatible IPv6 candidate");
    }

    #[test]
    fn alt_family_peer_filter_gates_by_socket_and_peer_family() {
        let local_dual = sock("[::]:50000");
        let local_v4 = sock("127.0.0.1:50000");
        let gw_v6 = sock("[::1]:6112");
        let gw_v4 = sock("127.0.0.1:6112");
        let gw_v4_mapped = sock("[::ffff:127.0.0.1]:6112");
        let gw_v4_zero = sock("127.0.0.1:0");

        assert!(has_compatible_alt_family_peer(local_dual, gw_v6, &[gw_v6, gw_v4]));
        assert!(has_compatible_alt_family_peer(local_dual, gw_v4_mapped, &[gw_v6, gw_v4]));
        assert!(!has_compatible_alt_family_peer(local_dual, gw_v4, &[gw_v4]));
        assert!(!has_compatible_alt_family_peer(local_dual, gw_v6, &[gw_v6, gw_v4_zero]));
        assert!(!has_compatible_alt_family_peer(local_v4, gw_v4, &[gw_v6, gw_v4]));
    }
}
