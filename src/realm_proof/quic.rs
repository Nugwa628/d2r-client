//! The QUIC realm transport of the client: startup settings, the shared gateway endpoint and the D2GS join of a
//! `QuicJoinTarget`. The realm proof binds to the exporter of the game connection itself, so no loopback TLS bridge
//! exists on this path, and under `TransportPolicy::QuicOnly` nothing here ever dials TCP.

use std::io::{self, ErrorKind};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use d2_bnet::session::{BncsSession, Config, DEFAULT_BNCS_PORT, McpSession};
use super::RealmProofProfileMode;
use d2_gs::d2gs::{GameLogon, Session};
use d2_gs::d2r::{ClientModEntry, ModNegotiationError, Profile, ProofChallenge, ProofNegotiationError, ProofPresentation};
use d2_transport::udp::parse_host_port;
use d2_transport::{ServerTrust, TransportPolicy, parse_fingerprint_hex};

use crate::diag::{self, Category, Level};

/// Environment variable of the realm transport policy (`tcp`, `dual` or `quic-only`), the config twin of `--quic-only`.
pub const ENV_TRANSPORT: &str = "D2R_REALM_TRANSPORT";
/// Environment variable of the realm CA root PEM path, the twin of `--realm-ca-cert`.
pub const ENV_CA_CERT: &str = "D2R_REALM_CA_CERT";
/// Environment variable of the comma-separated gateway leaf SPKI SHA-256 pins, the twin of `--realm-spki-pin`.
pub const ENV_SPKI_PINS: &str = "D2R_REALM_SPKI_PINS";
/// The most SPKI pins one realm carries (the current and the backups).
pub const MAX_SPKI_PINS: usize = 4;
/// The most game node addresses one join carries (the `0xE4` limit).
pub const MAX_NODE_CANDIDATES: usize = 4;
/// How long a failed negotiation may flush its last bytes before its stream is dropped.
#[cfg(any(feature = "quic", test))]
const FAILED_JOIN_DRAIN: Duration = Duration::from_secs(2);

/// How long a graceful QUIC exit may wait for the peer to take its final command before the stream is dropped.
const EXIT_DRAIN: Duration = Duration::from_secs(2);
/// Per-attempt timeout for a dual-family `D2RC` reflexive address probe against the gateway.
pub const ALT_REACH_PROBE_TIMEOUT: Duration = Duration::from_millis(800);
/// Interval after which `0xE5 AltReachAddr` is refreshed before a game join.
pub const ALT_REACH_REFRESH_INTERVAL: Duration = Duration::from_secs(60);

/// The QUIC join target: the shared endpoint, the node candidates, its pinned fingerprint and the join ticket.
#[cfg(feature = "quic")]
pub type QuicTarget = d2_bnet::session::QuicJoinTarget;

/// Without the `quic` feature no join target exists, so every `Option<QuicTarget>` is `None`.
#[cfg(not(feature = "quic"))]
#[derive(Clone, Debug)]
pub enum QuicTarget {}

/// The QUIC options of the startup arguments (`--quic-only`, `--realm-ca-cert`, `--realm-spki-pin`, `--node-fp`,
/// `--node`), before the environment and the trust files are applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuicCliOptions {
    pub transport: Option<TransportPolicy>,
    pub realm_ca_certs: Vec<PathBuf>,
    /// The current and the backup SHA-256 of the gateway leaf's SPKI.
    pub spki_pins: Vec<[u8; 32]>,
    pub node_fp: Option<[u8; 32]>,
    pub nodes: Vec<SocketAddr>,
}

impl QuicCliOptions {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The value flags `take_startup_flags` extracts for QUIC.
    pub(super) const VALUE_FLAGS: [&'static str; 4] = ["--realm-ca-cert", "--realm-spki-pin", "--node-fp", "--node"];

    pub(super) fn apply_value(&mut self, flag: &str, value: String) -> Result<(), String> {
        let value = value.trim();
        if value.is_empty() {
            return Err(format!("{flag} requires a non-empty value"));
        }
        match flag {
            "--realm-ca-cert" => self.realm_ca_certs.push(PathBuf::from(value)),
            "--realm-spki-pin" => self.spki_pins.push(parse_fingerprint_hex(value).ok_or_else(|| {
                format!("invalid --realm-spki-pin: expected 64 hex digits (SHA-256 of the gateway leaf SPKI), got {value:?}")
            })?),
            "--node-fp" => {
                let fp = parse_fingerprint_hex(value)
                    .ok_or_else(|| format!("invalid --node-fp: expected 64 hex digits (SHA-256 of the node certificate), got {value:?}"))?;
                if self.node_fp.replace(fp).is_some() {
                    return Err("--node-fp was given more than once".into());
                }
            }
            "--node" => {
                let addr = value.parse::<SocketAddr>().map_err(|e| format!("invalid --node {value:?}: {e} (expected IP:PORT or [IPV6]:PORT)"))?;
                if self.nodes.len() == MAX_NODE_CANDIDATES {
                    return Err(format!("at most {MAX_NODE_CANDIDATES} --node addresses are allowed"));
                }
                self.nodes.push(addr);
            }
            other => unreachable!("not a QUIC value flag: {other}"),
        }
        Ok(())
    }

    pub(super) fn apply_quic_only(&mut self) {
        self.transport = Some(TransportPolicy::QuicOnly);
    }
}

/// The resolved QUIC realm settings of the process.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuicSettings {
    pub policy: TransportPolicy,
    /// DER of the realm CA roots that authenticate the gateway.
    pub realm_roots_der: Vec<Vec<u8>>,
    pub spki_pins: Vec<[u8; 32]>,
    /// Set for an out-of-process `attach` or `play`: the node this process dials, with its own endpoint.
    pub node_fp: Option<[u8; 32]>,
    pub nodes: Vec<SocketAddr>,
    /// Explicit `--realm-proof-profile` / `D2R_REALM_PROOF_PROFILE` for QUIC game joins.
    pub proof_profile: Option<RealmProofProfileMode>,
}

impl Default for QuicSettings {
    fn default() -> Self {
        Self {
            policy: TransportPolicy::Tcp,
            realm_roots_der: Vec::new(),
            spki_pins: Vec::new(),
            node_fp: None,
            nodes: Vec::new(),
            proof_profile: None,
        }
    }
}

/// The QUIC part of a realm preset, the lowest settings layer. The preset type lives in the binary, so the realm
/// window converts it and passes it only for the realm the preset names (see [`same_realm`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuicPresetDefaults {
    pub quic_only: bool,
    pub ca_cert: Option<PathBuf>,
    pub spki_pins: Vec<[u8; 32]>,
}

impl QuicPresetDefaults {
    /// Builds the defaults from a preset's hex pins; a bad, repeated or surplus pin is an error.
    pub fn new(quic_only: bool, ca_cert: Option<PathBuf>, spki_pins: &[String]) -> Result<Self, String> {
        let spki_pins = parse_spki_pins(spki_pins.iter().map(String::as_str), "realm preset spkiPins")?;
        Ok(Self { quic_only, ca_cert, spki_pins })
    }
}

/// True when `a` and `b` (`host[:port]`) name the same gateway; the default gateway port stands in for a missing one.
pub fn same_realm(a: &str, b: &str) -> bool {
    let key = |text: &str| parse_host_port(text, DEFAULT_BNCS_PORT).ok().map(|(host, port)| (host.to_ascii_lowercase(), port));
    key(a).is_some_and(|a| Some(a) == key(b))
}

/// An environment variable that is set: its text, or a value that is not valid Unicode. An unset variable is `None`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EnvVar {
    Value(String),
    InvalidUtf8,
}

impl EnvVar {
    /// Reads the process environment variable `name`; non-Unicode values are kept as [`EnvVar::InvalidUtf8`], never dropped.
    pub fn from_os(name: &str) -> Option<Self> {
        match std::env::var(name) {
            Ok(value) => Some(Self::Value(value)),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => Some(Self::InvalidUtf8),
        }
    }

    /// The text of a valid value.
    pub fn text(&self) -> Option<&str> {
        match self {
            Self::Value(value) => Some(value),
            Self::InvalidUtf8 => None,
        }
    }

    fn as_ref(&self) -> EnvRef<'_> {
        match self {
            Self::Value(value) => EnvRef::Value(value),
            Self::InvalidUtf8 => EnvRef::InvalidUtf8,
        }
    }
}

impl From<&str> for EnvVar {
    fn from(value: &str) -> Self {
        Self::Value(value.to_owned())
    }
}

impl From<String> for EnvVar {
    fn from(value: String) -> Self {
        Self::Value(value)
    }
}

/// A borrowed [`EnvVar`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EnvRef<'a> {
    Value(&'a str),
    InvalidUtf8,
}

impl<'a> EnvRef<'a> {
    /// The text, or the fail-closed error of the winning variable `name`.
    fn text(self, name: &str) -> Result<&'a str, String> {
        match self {
            Self::Value(value) => Ok(value),
            Self::InvalidUtf8 => Err(format!("{name} is not valid UTF-8")),
        }
    }
}

impl<'a> From<&'a str> for EnvRef<'a> {
    fn from(value: &'a str) -> Self {
        Self::Value(value)
    }
}

/// The QUIC environment variables, as read at startup.
#[derive(Clone, Copy, Debug, Default)]
pub struct QuicEnv<'a> {
    pub transport: Option<EnvRef<'a>>,
    pub ca_cert: Option<EnvRef<'a>>,
    pub spki_pins: Option<EnvRef<'a>>,
}

/// Unresolved QUIC startup inputs staged at process startup and validated only on online realm entry.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PendingQuic {
    pub cli: QuicCliOptions,
    pub env_transport: Option<EnvVar>,
    pub env_ca_cert: Option<EnvVar>,
    pub env_spki_pins: Option<EnvVar>,
    pub proof_profile: Option<RealmProofProfileMode>,
    /// `D2R_REALM_PROOF_PROFILE` is not valid Unicode and no CLI flag overrides it: online entry fails closed.
    pub proof_profile_env_invalid: bool,
}

impl PendingQuic {
    fn env(&self) -> QuicEnv<'_> {
        QuicEnv {
            transport: self.env_transport.as_ref().map(EnvVar::as_ref),
            ca_cert: self.env_ca_cert.as_ref().map(EnvVar::as_ref),
            spki_pins: self.env_spki_pins.as_ref().map(EnvVar::as_ref),
        }
    }

    fn check_proof_profile_env(&self) -> Result<(), String> {
        if self.proof_profile_env_invalid {
            return Err(format!("{} is not valid UTF-8", super::ENV_PROFILE));
        }
        Ok(())
    }

    /// Resolves and validates QUIC settings for an online realm (`Some(server)`) or `play`/`attach` (`None`), without a preset.
    pub fn activate(&self, gateway_server: Option<&str>) -> Result<QuicSettings, String> {
        self.activate_with_preset(gateway_server, None)
    }

    /// [`Self::activate`] with the realm preset as the lowest layer; the caller passes it only for the realm it names.
    pub fn activate_with_preset(&self, gateway_server: Option<&str>, preset: Option<&QuicPresetDefaults>) -> Result<QuicSettings, String> {
        self.check_proof_profile_env()?;
        let settings = QuicSettings::resolve_with_preset(&self.cli, self.env(), preset, self.proof_profile)?;
        settings.validate_online(gateway_server)?;
        Ok(settings)
    }

    /// The transport the online hand-off child must be given, resolved like [`Self::activate_with_preset`] but read-only.
    pub fn plan_handoff(&self, preset: Option<&QuicPresetDefaults>) -> Result<HandoffQuicPlan, String> {
        self.check_proof_profile_env()?;
        QuicSettings::plan_handoff(&self.cli, self.env(), preset)
    }
}

/// The resolved QUIC transport layers a hand-off child process is started with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffQuicPlan {
    pub policy: TransportPolicy,
    /// The realm CA root PEM files, as given by the winning layer.
    pub ca_certs: Vec<PathBuf>,
    /// The gateway leaf SPKI pins as lowercase 64-digit hex.
    pub spki_pins_hex: Vec<String>,
}

/// The effective QUIC layers before the CA files are loaded.
struct QuicLayers {
    policy: TransportPolicy,
    ca_paths: Vec<PathBuf>,
    spki_pins: Vec<[u8; 32]>,
}

fn tcp_requires_quic(flag: &str) -> String {
    format!("{flag} requires --quic-only (or {ENV_TRANSPORT}=dual|quic-only)")
}

/// Refuses a duplicate pin or more than [`MAX_SPKI_PINS`]; `origin` names the source.
fn check_pin_set(pins: &[[u8; 32]], origin: &str) -> Result<(), String> {
    if pins.len() > MAX_SPKI_PINS {
        return Err(format!("{origin} lists {} SPKI pins, at most {MAX_SPKI_PINS} are allowed", pins.len()));
    }
    if pins.iter().enumerate().any(|(i, pin)| pins[..i].contains(pin)) {
        return Err(format!("{origin} lists the same SPKI pin twice"));
    }
    Ok(())
}

/// Parses SPKI pin tokens; `origin` names the source in errors. Fails closed on a bad token, a duplicate or too many.
fn parse_spki_pins<'a>(tokens: impl Iterator<Item = &'a str>, origin: &str) -> Result<Vec<[u8; 32]>, String> {
    let mut pins = Vec::new();
    for token in tokens {
        let token = token.trim();
        if token.is_empty() {
            return Err(format!("{origin} has an empty SPKI pin"));
        }
        pins.push(parse_fingerprint_hex(token).ok_or_else(|| {
            format!("invalid {origin}: expected 64 hex digits (SHA-256 of the gateway leaf SPKI), got {token:?}")
        })?);
    }
    check_pin_set(&pins, origin)?;
    Ok(pins)
}

/// Parses the comma-separated [`ENV_SPKI_PINS`] value; a blank value or an empty entry is an error.
pub fn parse_env_spki_pins(raw: &str) -> Result<Vec<[u8; 32]>, String> {
    if raw.trim().is_empty() {
        return Err(format!("{ENV_SPKI_PINS} must not be empty"));
    }
    parse_spki_pins(raw.split(','), ENV_SPKI_PINS)
}

/// The environment variables that name a CA or pins which the plain TCP policy ignores (the CLI layer wins over them).
fn env_ignored_under_tcp(cli: &QuicCliOptions, env: QuicEnv<'_>) -> Vec<&'static str> {
    let mut ignored = Vec::new();
    if env.spki_pins.is_some() && cli.spki_pins.is_empty() {
        ignored.push(ENV_SPKI_PINS);
    }
    if env.ca_cert.is_some() && cli.realm_ca_certs.is_empty() {
        ignored.push(ENV_CA_CERT);
    }
    ignored
}

fn missing_ca_root(policy: TransportPolicy) -> String {
    format!("transport policy {policy} needs a realm CA root (--realm-ca-cert or {ENV_CA_CERT})")
}

fn load_realm_roots(ca_paths: &[PathBuf]) -> Result<Vec<Vec<u8>>, String> {
    let mut roots = Vec::new();
    for path in ca_paths {
        let certs = d2_realm_tls::load_pem_certs(path).map_err(|e| format!("invalid --realm-ca-cert {}: {e}", path.display()))?;
        roots.extend(certs.iter().map(|cert| cert.as_ref().to_vec()));
    }
    Ok(roots)
}

impl QuicSettings {
    /// Merges the layers CLI > environment > realm preset > default and loads the CA files. Fails closed.
    ///
    /// Under the plain TCP policy a CLI CA root or pin is an error; the environment twins are ignored with one warning.
    /// A non-Unicode environment variable fails closed only when its layer wins.
    pub fn resolve_with_preset(
        cli: &QuicCliOptions,
        env: QuicEnv<'_>,
        preset: Option<&QuicPresetDefaults>,
        proof_profile: Option<RealmProofProfileMode>,
    ) -> Result<Self, String> {
        let layers = Self::resolve_layers(cli, env, preset)?;
        let realm_roots_der = load_realm_roots(&layers.ca_paths)?;
        Ok(Self { policy: layers.policy, realm_roots_der, spki_pins: layers.spki_pins, node_fp: cli.node_fp, nodes: cli.nodes.clone(), proof_profile })
    }

    /// The transport a hand-off child gets, from the same layers and checks as [`Self::resolve_with_preset`] without
    /// installing anything. A QUIC policy needs a loadable CA root, as the gateway dial will.
    pub fn plan_handoff(cli: &QuicCliOptions, env: QuicEnv<'_>, preset: Option<&QuicPresetDefaults>) -> Result<HandoffQuicPlan, String> {
        let layers = Self::resolve_layers(cli, env, preset)?;
        if layers.policy.allows_quic() {
            if layers.ca_paths.is_empty() {
                return Err(missing_ca_root(layers.policy));
            }
            load_realm_roots(&layers.ca_paths)?;
        }
        Ok(HandoffQuicPlan {
            policy: layers.policy,
            ca_certs: layers.ca_paths,
            spki_pins_hex: layers.spki_pins.iter().map(d2_transport::format_fingerprint_hex).collect(),
        })
    }

    fn resolve_layers(cli: &QuicCliOptions, env: QuicEnv<'_>, preset: Option<&QuicPresetDefaults>) -> Result<QuicLayers, String> {
        let mut policy = match (cli.transport, env.transport) {
            (Some(policy), _) => policy,
            (None, Some(raw)) => {
                TransportPolicy::from_str(raw.text(ENV_TRANSPORT)?.trim()).map_err(|e| format!("{ENV_TRANSPORT}: {e}"))?
            }
            (None, None) => preset.map_or(TransportPolicy::Tcp, |preset| {
                if preset.quic_only { TransportPolicy::QuicOnly } else { TransportPolicy::Tcp }
            }),
        };
        if cli.node_fp.is_some() != !cli.nodes.is_empty() {
            return Err("--node-fp and --node must be given together".into());
        }
        // A child launched with a node target dials it over QUIC even when the parent did not say `--quic-only`.
        if cli.node_fp.is_some() && policy == TransportPolicy::Tcp {
            policy = TransportPolicy::Dual;
        }
        if policy == TransportPolicy::Tcp {
            if !cli.spki_pins.is_empty() {
                return Err(tcp_requires_quic("--realm-spki-pin"));
            }
            if !cli.realm_ca_certs.is_empty() {
                return Err(tcp_requires_quic("--realm-ca-cert"));
            }
            let ignored = env_ignored_under_tcp(cli, env);
            if !ignored.is_empty() {
                eprintln!("warning: {} ignored under transport tcp", ignored.join(" and "));
            }
            return Ok(QuicLayers { policy, ca_paths: Vec::new(), spki_pins: Vec::new() });
        }
        if !cfg!(feature = "quic") {
            return Err(format!("transport policy {policy} requires a client built with the quic feature"));
        }
        let ca_paths: Vec<PathBuf> = if !cli.realm_ca_certs.is_empty() {
            cli.realm_ca_certs.clone()
        } else if let Some(raw) = env.ca_cert {
            let raw = raw.text(ENV_CA_CERT)?.trim();
            if raw.is_empty() {
                return Err(format!("{ENV_CA_CERT} must not be empty"));
            }
            vec![PathBuf::from(raw)]
        } else {
            preset.and_then(|preset| preset.ca_cert.clone()).into_iter().collect()
        };
        let spki_pins = if !cli.spki_pins.is_empty() {
            check_pin_set(&cli.spki_pins, "--realm-spki-pin")?;
            cli.spki_pins.clone()
        } else if let Some(raw) = env.spki_pins {
            parse_env_spki_pins(raw.text(ENV_SPKI_PINS)?)?
        } else {
            let pins = preset.map(|preset| preset.spki_pins.clone()).unwrap_or_default();
            check_pin_set(&pins, "realm preset spkiPins")?;
            pins
        };
        Ok(QuicLayers { policy, ca_paths, spki_pins })
    }

    pub(super) fn validate_online(&self, gateway_server: Option<&str>) -> Result<(), String> {
        if self.policy.allows_quic() && !cfg!(feature = "quic") {
            return Err(format!("transport policy {} requires a client built with the quic feature", self.policy));
        }
        if let Some(server) = gateway_server {
            self.gateway_trust(server).map_err(|e| e.to_string())?;
        } else if self.policy.require_quic() && self.node_fp.is_none() {
            return Err(
                "transport policy quic-only: the join has no QUIC endpoint, and no TCP game connection is allowed"
                    .into(),
            );
        }
        Ok(())
    }

    /// The gateway trust for `server` (`host[:port]`): the realm CA chain, the DNS name and the optional SPKI pins.
    /// `None` under the plain TCP policy. A QUIC policy without a CA root is an error, never a trust-less dial.
    pub fn gateway_trust(&self, server: &str) -> io::Result<Option<ServerTrust>> {
        if !self.policy.allows_quic() {
            return Ok(None);
        }
        if self.realm_roots_der.is_empty() {
            return Err(io::Error::new(ErrorKind::InvalidInput, missing_ca_root(self.policy)));
        }
        let (server_name, _) = parse_host_port(server, DEFAULT_BNCS_PORT)?;
        let trust = ServerTrust::RealmCa { roots_der: self.realm_roots_der.clone(), server_name, spki_pins: self.spki_pins.clone() };
        trust.validate()?;
        Ok(Some(trust))
    }
}

static PENDING: RwLock<Option<PendingQuic>> = RwLock::new(None);
static SETTINGS: RwLock<Option<Arc<QuicSettings>>> = RwLock::new(None);

pub(super) fn stage_pending(pending: PendingQuic) -> Result<(), String> {
    *PENDING.write().map_err(|_| "QUIC pending settings lock poisoned".to_owned())? = Some(pending);
    *SETTINGS.write().map_err(|_| "QUIC realm settings lock poisoned".to_owned())? = None;
    Ok(())
}

/// Validates and installs staged QUIC settings when entering an online realm (`Some(server)`) or `play`/`attach` (`None`).
pub fn activate_online(gateway_server: Option<&str>) -> Result<Arc<QuicSettings>, String> {
    activate_online_with_preset(gateway_server, None)
}

/// [`activate_online`] with the realm preset as the lowest layer. The first activation of the process wins: later calls
/// validate and return its settings, whatever preset they pass.
pub fn activate_online_with_preset(gateway_server: Option<&str>, preset: Option<&QuicPresetDefaults>) -> Result<Arc<QuicSettings>, String> {
    if let Some(existing) = SETTINGS.read().map_err(|_| "QUIC realm settings lock poisoned".to_owned())?.clone() {
        existing.validate_online(gateway_server)?;
        return Ok(existing);
    }
    let pending = PENDING
        .read()
        .map_err(|_| "QUIC pending settings lock poisoned".to_owned())?
        .clone()
        .unwrap_or_default();
    let settings = Arc::new(pending.activate_with_preset(gateway_server, preset)?);
    *SETTINGS.write().map_err(|_| "QUIC realm settings lock poisoned".to_owned())? = Some(Arc::clone(&settings));
    Ok(settings)
}

fn active_or_thread_settings() -> Option<Arc<QuicSettings>> {
    if let Some(scoped) = THREAD_SETTINGS.with(|slot| slot.borrow().clone()) {
        return Some(scoped);
    }
    SETTINGS.read().ok().and_then(|slot| slot.clone())
}

/// The staged startup layers resolved read-only for an online hand-off child; nothing is installed.
pub fn plan_handoff_quic(preset: Option<&QuicPresetDefaults>) -> Result<HandoffQuicPlan, String> {
    let pending = PENDING.read().map_err(|_| "QUIC pending settings lock poisoned".to_owned())?.clone().unwrap_or_default();
    pending.plan_handoff(preset)
}

/// The explicit proof profile in effect: the active settings', else the one staged at startup.
pub(super) fn pending_proof_profile() -> Option<RealmProofProfileMode> {
    let pending = PENDING.read().ok().and_then(|slot| slot.clone());
    effective_proof_profile(active_or_thread_settings().as_deref(), pending.as_ref())
}

fn effective_proof_profile(active: Option<&QuicSettings>, pending: Option<&PendingQuic>) -> Option<RealmProofProfileMode> {
    match active {
        Some(active) => active.proof_profile,
        None => pending.and_then(|pending| pending.proof_profile),
    }
}

/// The process-wide QUIC realm settings; the plain TCP policy until online realm entry activates others.
pub fn settings() -> Arc<QuicSettings> {
    active_or_thread_settings().unwrap_or_default()
}

thread_local! {
    static THREAD_SETTINGS: std::cell::RefCell<Option<Arc<QuicSettings>>> = const { std::cell::RefCell::new(None) };
}

/// Runs `body` with `settings` as this thread's realm settings, so parallel tests never share the process slot.
#[doc(hidden)]
pub fn with_settings_for_test<R>(settings: QuicSettings, body: impl FnOnce() -> R) -> R {
    struct Restore(Option<Arc<QuicSettings>>);
    impl Drop for Restore {
        fn drop(&mut self) {
            THREAD_SETTINGS.with(|slot| *slot.borrow_mut() = self.0.take());
        }
    }
    let _restore = Restore(THREAD_SETTINGS.with(|slot| slot.borrow_mut().replace(Arc::new(settings))));
    body()
}

pub fn transport_policy() -> TransportPolicy {
    settings().policy
}

/// The `--quic-only`, `--node-fp` and `--node` arguments that make a child `attach` or `play` process dial `target`.
pub fn child_args(target: Option<&QuicTarget>) -> Vec<String> {
    child_args_for(transport_policy(), target)
}

fn child_args_for(policy: TransportPolicy, target: Option<&QuicTarget>) -> Vec<String> {
    let mut out = Vec::new();
    if policy.require_quic() {
        out.push("--quic-only".to_owned());
    }
    #[cfg(feature = "quic")]
    if let Some(target) = target {
        out.push("--node-fp".to_owned());
        out.push(d2_transport::format_fingerprint_hex(&target.node_fp));
        for candidate in &target.candidates {
            out.push("--node".to_owned());
            out.push(candidate.to_string());
        }
    }
    #[cfg(not(feature = "quic"))]
    if let Some(target) = target {
        match *target {}
    }
    out
}

/// What a realm game join dials: never TCP under a QUIC-only policy.
pub enum RealmDial<'a> {
    Tcp,
    Quic(&'a QuicTarget),
}

/// Picks the transport of a realm game join. A join target always wins when the policy allows QUIC; a QUIC-only
/// policy without a target is an error before any socket exists.
pub fn realm_dial(policy: TransportPolicy, target: Option<&QuicTarget>) -> io::Result<RealmDial<'_>> {
    match target {
        Some(target) if policy.allows_quic() => Ok(RealmDial::Quic(target)),
        Some(_) => Err(io::Error::new(ErrorKind::InvalidInput, format!("a QUIC join target conflicts with transport policy {policy}"))),
        None if policy.require_quic() => Err(io::Error::new(
            ErrorKind::NotConnected,
            "transport policy quic-only: the join has no QUIC endpoint, and no TCP game connection is allowed",
        )),
        None => Ok(RealmDial::Tcp),
    }
}

/// The join target of an out-of-process `attach` or `play`: this process opens its own endpoint.
pub fn startup_target() -> io::Result<Option<QuicTarget>> {
    let settings = settings();
    let (Some(node_fp), false) = (settings.node_fp, settings.nodes.is_empty()) else { return Ok(None) };
    target_for(node_fp, settings.nodes.clone()).map(Some)
}

#[cfg(feature = "quic")]
fn target_for(node_fp: [u8; 32], candidates: Vec<SocketAddr>) -> io::Result<QuicTarget> {
    let endpoint = d2_transport::quic::QuicEndpoint::client_default()?;
    Ok(QuicTarget {
        endpoint,
        candidates,
        node_fp,
        reach: d2_transport::JoinReach::Direct,
        ticket: None,
        player_hosted: false,
        region_id: None,
        host_name: None,
    })
}

#[cfg(not(feature = "quic"))]
fn target_for(_: [u8; 32], _: Vec<SocketAddr>) -> io::Result<QuicTarget> {
    Err(io::Error::new(ErrorKind::Unsupported, "the quic feature is not built"))
}

/// True when this process joins realm games over QUIC and so needs the startup login check for the proof.
pub fn proof_wanted() -> bool {
    let settings = settings();
    settings.node_fp.is_some() && !super::is_disabled()
}

/// The settings a gateway session for `server` dials with: the scoped or active ones, else the staged startup inputs.
fn gateway_settings(server: &str, preset: Option<&QuicPresetDefaults>) -> io::Result<Arc<QuicSettings>> {
    if let Some(settings) = active_or_thread_settings() {
        return Ok(settings);
    }
    let staged = PENDING.read().ok().is_some_and(|slot| slot.is_some());
    if !staged {
        return Ok(Arc::new(QuicSettings::default()));
    }
    activate_online_with_preset(Some(server), preset).map_err(|msg| {
        let kind = if msg.contains("quic feature") { ErrorKind::Unsupported } else { ErrorKind::InvalidInput };
        io::Error::new(kind, msg)
    })
}

/// Fails closed before any window or socket when the QUIC settings cannot reach the gateway `server` (`host[:port]`):
/// a CLI CA or pin under the plain TCP policy, a QUIC policy without a CA root or a build without the `quic` feature.
pub fn preflight_gateway(server: &str) -> Result<(), String> {
    preflight_gateway_with_preset(server, None)
}

/// [`preflight_gateway`] with the realm preset as the lowest layer (see [`activate_online_with_preset`]).
pub fn preflight_gateway_with_preset(server: &str, preset: Option<&QuicPresetDefaults>) -> Result<(), String> {
    let settings = gateway_settings(server, preset).map_err(|e| e.to_string())?;
    settings.gateway_trust(server).map(drop).map_err(|e| e.to_string())
}

/// Applies the process QUIC policy to a realm gateway session: the policy, the CA trust and the shared endpoint.
pub fn configure_gateway(config: &mut Config, server: &str) -> io::Result<()> {
    let settings = gateway_settings(server, None)?;
    let Some(trust) = settings.gateway_trust(server)? else { return Ok(()) };
    config.policy = settings.policy;
    config.trust = Some(trust);
    attach_gateway_endpoint(config)
}

#[cfg(feature = "quic")]
fn attach_gateway_endpoint(config: &mut Config) -> io::Result<()> {
    config.quic_endpoint = Some(hub::GATEWAY.current()?);
    Ok(())
}

#[cfg(not(feature = "quic"))]
fn attach_gateway_endpoint(_: &mut Config) -> io::Result<()> {
    Err(io::Error::new(ErrorKind::Unsupported, "the quic feature is not built"))
}

/// True when the gateway session's shared endpoint lost its driver and must be recreated.
#[cfg(feature = "quic")]
pub fn gateway_endpoint_lost(config: &Config) -> bool {
    config.quic_endpoint.as_ref().is_some_and(|endpoint| !endpoint.is_healthy())
}

#[cfg(not(feature = "quic"))]
pub fn gateway_endpoint_lost(_: &Config) -> bool {
    false
}

#[cfg(feature = "quic")]
fn candidate_family_counts(addrs: &[SocketAddr]) -> (usize, usize) {
    let (mut v4, mut v6) = (0usize, 0usize);
    for &addr in addrs {
        if d2_transport::udp::canonical_addr(addr).is_ipv6() {
            v6 += 1;
        } else {
            v4 += 1;
        }
    }
    (v4, v6)
}

#[cfg(feature = "quic")]
fn redact_addr_list(addrs: &[SocketAddr]) -> String {
    addrs
        .iter()
        .map(|&addr| diag::redact_socket_addr(d2_transport::udp::canonical_addr(addr)))
        .collect::<Vec<_>>()
        .join(",")
}

#[cfg(feature = "quic")]
fn compatible_alt_family_peers(
    local_addr: SocketAddr,
    connected_peer: SocketAddr,
    gateway_addrs: &[SocketAddr],
) -> Vec<SocketAddr> {
    let current_is_ipv6 = d2_transport::udp::canonical_addr(connected_peer).is_ipv6();
    let mut peers = Vec::new();
    for &addr in gateway_addrs {
        let canonical = d2_transport::udp::canonical_addr(addr);
        if canonical.port() != 0
            && canonical.is_ipv6() != current_is_ipv6
            && !(local_addr.is_ipv4() && canonical.is_ipv6())
            && !peers.contains(&canonical)
        {
            peers.push(canonical);
        }
    }
    peers
}

#[cfg(all(feature = "quic", test))]
fn has_compatible_alt_family_peer(
    local_addr: SocketAddr,
    connected_peer: SocketAddr,
    gateway_addrs: &[SocketAddr],
) -> bool {
    !compatible_alt_family_peers(local_addr, connected_peer, gateway_addrs).is_empty()
}

/// Probes an alternate-family gateway address via `D2RC` and registers `0xE5 AltReachAddr` when supported.
#[cfg(feature = "quic")]
pub fn probe_and_register_alt_reach_addr(
    mcp: &mut McpSession,
    gateway_addrs: &[SocketAddr],
    timeout: Duration,
) -> bool {
    if !mcp.is_quic() || !mcp.supports_regions() {
        return false;
    }
    let Some(endpoint) = mcp.quic_endpoint().cloned() else {
        return false;
    };
    let Some(connected_peer) = mcp.peer_addr() else {
        return false;
    };
    let Ok(local_addr) = endpoint.local_addr() else {
        return false;
    };
    let alt_peers = compatible_alt_family_peers(local_addr, connected_peer, gateway_addrs);
    if alt_peers.is_empty() {
        return false;
    }
    let current_is_ipv6 = d2_transport::udp::canonical_addr(connected_peer).is_ipv6();
    let alt_family = if current_is_ipv6 { "v4" } else { "v6" };
    diag::emit_stderr(
        Category::Quic,
        Level::Info,
        &format!(
            "D2RC probe start family={alt_family} candidates={} timeout_ms={}",
            alt_peers.len(),
            timeout.as_millis()
        ),
    );
    if diag::net_log::is_enabled() {
        diag::net_log::write_line(format!(
            "{} QUIC D2RC probe start family={alt_family} local={} connected_peer={} targets=[{}] timeout_ms={}",
            diag::utc_iso_now(),
            diag::redact_socket_addr(local_addr),
            diag::redact_socket_addr(connected_peer),
            redact_addr_list(&alt_peers),
            timeout.as_millis()
        ));
    }
    let started = std::time::Instant::now();
    if let Some(att) = endpoint.probe_alt_family_echo(gateway_addrs, current_is_ipv6, timeout) {
        let rtt_ms = started.elapsed().as_millis();
        let reflexive = diag::redact_socket_addr(att.observed_addr);
        diag::emit_stderr(
            Category::Quic,
            Level::Info,
            &format!("D2RC probe ok family={alt_family} reflexive={reflexive} rtt_ms={rtt_ms}"),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC D2RC probe ok family={alt_family} reflexive={reflexive} rtt_ms={rtt_ms} issued_unix={}",
                diag::utc_iso_now(),
                att.issued_unix_secs
            ));
        }
        if let Err(err) = mcp.register_alt_reach_addr(att.observed_addr, att.issued_unix_secs, att.hmac) {
            eprintln!("realm: alt reach address registration (MCP 0xE5) failed: {err}");
            diag::emit_stderr(
                Category::Quic,
                Level::Warn,
                &format!("D2RC alt_reach register (MCP 0xE5) failed: {err}"),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} QUIC D2RC alt_reach_register err reflexive={reflexive} err={err}",
                    diag::utc_iso_now()
                ));
            }
        } else if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC D2RC alt_reach_register ok reflexive={reflexive}",
                diag::utc_iso_now()
            ));
        }
    } else {
        let rtt_ms = started.elapsed().as_millis();
        diag::emit_stderr(
            Category::Quic,
            Level::Warn,
            &format!("D2RC probe timeout family={alt_family} rtt_ms={rtt_ms} timeout_ms={}", timeout.as_millis()),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC D2RC probe timeout family={alt_family} rtt_ms={rtt_ms} timeout_ms={}",
                diag::utc_iso_now(),
                timeout.as_millis()
            ));
        }
    }
    true
}

#[cfg(not(feature = "quic"))]
pub fn probe_and_register_alt_reach_addr(
    _mcp: &mut McpSession,
    _gateway_addrs: &[SocketAddr],
    _timeout: Duration,
) -> bool {
    false
}

/// Recreates a lost shared endpoint (keeping its token store) so the next sign-in dials a live one.
#[cfg(feature = "quic")]
pub fn recover_gateway_endpoint(config: &mut Config) -> io::Result<()> {
    if let Some(lost) = config.quic_endpoint.as_ref().filter(|endpoint| !endpoint.is_healthy()) {
        match hub::GATEWAY.replace(lost) {
            Ok(recreated) => {
                config.quic_endpoint = Some(recreated);
                diag::emit_stderr(Category::Quic, Level::Warn, "QUIC gateway endpoint driver lost; recreated");
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!("{} QUIC gateway_endpoint recreated", diag::utc_iso_now()));
                }
            }
            Err(err) => {
                diag::emit_stderr(
                    Category::Quic,
                    Level::Error,
                    &format!("QUIC gateway endpoint recreate failed: kind={:?} err={err}", err.kind()),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} QUIC gateway_endpoint recreate_failed kind={:?} err={err}",
                        diag::utc_iso_now(),
                        err.kind()
                    ));
                }
                return Err(err);
            }
        }
    }
    Ok(())
}

#[cfg(not(feature = "quic"))]
pub fn recover_gateway_endpoint(_: &mut Config) -> io::Result<()> {
    Ok(())
}

#[cfg(feature = "quic")]
pub(super) mod hub {
    use std::io;
    use std::sync::{Arc, Mutex};

    use d2_transport::quic::QuicEndpoint;

    /// The one shared dual-stack client endpoint (`[::]:0`) of the realm window. All gateway and game dials share its
    /// socket and token store; it is recreated once its driver exits fatally.
    pub struct EndpointHub {
        slot: Mutex<Option<Arc<QuicEndpoint>>>,
    }

    pub static GATEWAY: EndpointHub = EndpointHub::new();

    impl EndpointHub {
        pub const fn new() -> Self {
            Self { slot: Mutex::new(None) }
        }

        /// The shared endpoint: created on first use, recreated when unhealthy.
        pub fn current(&self) -> io::Result<Arc<QuicEndpoint>> {
            let mut slot = self.slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            let next = match slot.as_ref() {
                Some(endpoint) if endpoint.is_healthy() => return Ok(Arc::clone(endpoint)),
                Some(lost) => lost.recreate()?,
                None => QuicEndpoint::client_default()?,
            };
            *slot = Some(Arc::clone(&next));
            Ok(next)
        }

        /// Replaces `lost` with a recreated endpoint unless another caller already did.
        pub fn replace(&self, lost: &Arc<QuicEndpoint>) -> io::Result<Arc<QuicEndpoint>> {
            let mut slot = self.slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(current) = slot.as_ref().filter(|current| !Arc::ptr_eq(current, lost) && current.is_healthy()) {
                return Ok(Arc::clone(current));
            }
            let next = lost.recreate()?;
            *slot = Some(Arc::clone(&next));
            Ok(next)
        }
    }
}

/// The `0xED` presentation of the startup-prepared login for one challenge and channel binding.
pub(super) fn prepared_presentation(
    ready: &bnet_crypt_vm::PreparedLogin<'_>,
    challenge: &ProofChallenge,
    channel_binding: &[u8; 32],
) -> Result<ProofPresentation, ProofNegotiationError> {
    let proof = ready.prove(challenge.nonce, *channel_binding).ok_or_else(|| {
        ProofNegotiationError::Io(io::Error::new(ErrorKind::PermissionDenied, d2_gs::d2r::SESSION_EXPIRED_MESSAGE))
    })?;
    Ok(ProofPresentation::new(proof.to_vec(), ready.token().to_vec(), ready.machine_hash()))
}

/// The wire profile of a QUIC game join: classic 1.14d with the proof, or the native profile with it. `mode` is the
/// explicit `--realm-proof-profile`, which fails closed on a conflicting base as it does on the TCP joins. `stash`
/// demands the shared-stash profile, otherwise the full native profile, vanilla or wide-stat extended.
#[cfg(any(feature = "quic", test))]
pub(super) fn wire_profile(mode: Option<RealmProofProfileMode>, base_native: Option<Profile>, stash: bool) -> io::Result<Profile> {
    let Some(native) = base_native else {
        return super::wire_profile_for_mode(mode, None);
    };
    let fits = if stash {
        native.shared_stash()
    } else {
        matches!(native.capabilities, d2_gs::d2r::ALL_CAPABILITIES | d2_gs::d2r::EXTENDED_CAPABILITIES)
    };
    if !fits {
        let wanted = if stash { "shared stash" } else { "native realm" };
        return Err(io::Error::new(ErrorKind::InvalidInput, format!("expected the {wanted} profile")));
    }
    super::wire_profile_for_mode(mode, Some(native))
}

/// Why a ticketed QUIC join ended before the game. The text is the player-facing reason and never holds ticket bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TicketJoinError {
    /// The ticket is empty or longer than [`d2_transport::preface::MAX_TICKET_LEN`]; nothing was dialed or written.
    Invalid,
    /// The node closed the stream right after the preface, before its `0xED` challenge.
    Refused,
    /// `--no-realm-proof` cannot carry a ticket.
    NeedsProof,
}

impl std::fmt::Display for TicketJoinError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid => write!(f, "the join ticket is empty or longer than {} bytes", d2_transport::preface::MAX_TICKET_LEN),
            Self::Refused => f.write_str("Join ticket expired or was refused by the game server \u{2014} please try joining again."),
            Self::NeedsProof => f.write_str("a join ticket needs the realm proof; drop --no-realm-proof"),
        }
    }
}

impl std::error::Error for TicketJoinError {}

/// The ticket join reason carried by `error`, if it came from a ticketed QUIC join.
pub fn ticket_join_error(error: &io::Error) -> Option<TicketJoinError> {
    error.get_ref()?.downcast_ref::<TicketJoinError>().copied()
}

/// A join ticket must be absent or fit the preface (`1..=MAX_TICKET_LEN` bytes); checked before any dial or write.
#[cfg(any(feature = "quic", test))]
fn validate_join_ticket(ticket: Option<&[u8]>) -> io::Result<()> {
    match ticket {
        Some(bytes) if bytes.is_empty() || bytes.len() > d2_transport::preface::MAX_TICKET_LEN => {
            Err(io::Error::new(ErrorKind::InvalidInput, TicketJoinError::Invalid))
        }
        _ => Ok(()),
    }
}

/// A stream the node closed after receiving the preface and before sending its `0xED` challenge is how a node refuses
/// a ticket at Stage A; the I/O error kind stays intact.
#[cfg(any(feature = "quic", test))]
fn stage_a_ticket_refusal(error: ModNegotiationError) -> ModNegotiationError {
    match error {
        ModNegotiationError::Io(io_error)
            if matches!(
                io_error.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted | ErrorKind::BrokenPipe
            ) =>
        {
            ModNegotiationError::Io(io::Error::new(io_error.kind(), TicketJoinError::Refused))
        }
        other => other,
    }
}

/// How a QUIC join proves the realm login: the startup-prepared login, or a test's own presentation.
#[cfg(any(feature = "quic", test))]
pub type BuildPresentation<'a> = &'a mut dyn FnMut(&ProofChallenge, &[u8; 32]) -> Result<ProofPresentation, ProofNegotiationError>;

/// Runs the preface, the proof and the mod negotiation on a game stream that is already open and has its timeouts
/// set, then resumes the session. A failed negotiation finishes and drains the stream so its last bytes arrive.
#[cfg(any(feature = "quic", test))]
#[allow(clippy::too_many_arguments)]
pub(super) fn join_over_stream(
    mut stream: d2_transport::PeerStream,
    channel_binding: [u8; 32],
    ticket: Option<&[u8]>,
    logon: &GameLogon<'_>,
    wire: Profile,
    expected_base: Option<Profile>,
    installed_mods: &[ClientModEntry],
    build: BuildPresentation<'_>,
) -> Result<Session, ModNegotiationError> {
    validate_join_ticket(ticket)?;
    let ticketed = ticket.is_some();
    let peer_label = stream.peer_addr().ok().map(diag::redact_socket_addr);
    let mut preface_written = false;
    let mut proof_began = false;
    let negotiated = d2_gs::d2gs::write_gs_preface(&mut stream, ticket).map_err(ModNegotiationError::Io).and_then(|()| {
        preface_written = true;
        d2_gs::d2r::negotiate_client_proof_and_mods(&mut stream, wire, installed_mods, |challenge| {
            proof_began = true;
            build(challenge, &channel_binding)
        })
        .map_err(|error| match error {
            d2_gs::d2r::ProofAndModsError::Proof(error) => ModNegotiationError::Io(super::proof_negotiation_error_to_io(error)),
            d2_gs::d2r::ProofAndModsError::Mods(error) => error,
        })
    });
    let outcome = match negotiated {
        Ok(outcome) => outcome,
        Err(error) => {
            let _ = stream.finish_and_drain(FAILED_JOIN_DRAIN);
            let final_err = if ticketed && preface_written && !proof_began { stage_a_ticket_refusal(error) } else { error };
            let stage = if !preface_written { "preface" } else if !proof_began { "challenge" } else { "proof_or_mods" };
            let peer = peer_label.as_deref().unwrap_or("unknown");
            diag::emit_stderr(
                Category::Quic,
                Level::Error,
                &format!("QUIC stream closed/error stage={stage} peer={peer} ticketed={ticketed} err={final_err}"),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} QUIC join_over_stream failed stage={stage} peer={peer} ticketed={ticketed} preface_written={preface_written} proof_began={proof_began} err={final_err}",
                    diag::utc_iso_now()
                ));
            }
            return Err(final_err);
        }
    };
    if expected_base.is_some_and(|expected| outcome.base_profile != expected) {
        let _ = stream.finish_and_drain(FAILED_JOIN_DRAIN);
        let peer = peer_label.as_deref().unwrap_or("unknown");
        diag::emit_stderr(
            Category::Quic,
            Level::Error,
            &format!("QUIC stream closed stage=profile_mismatch peer={peer}"),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC join_over_stream profile_mismatch peer={peer}",
                diag::utc_iso_now()
            ));
        }
        return Err(io::Error::new(ErrorKind::InvalidData, "the realm negotiated a different base profile").into());
    }
    Session::resume_after_proof(stream, logon, outcome).map_err(|err| {
        let peer = peer_label.as_deref().unwrap_or("unknown");
        diag::emit_stderr(
            Category::Quic,
            Level::Error,
            &format!("QUIC stream closed/error stage=resume peer={peer} kind={:?} err={err}", err.kind()),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC join_over_stream resume_failed peer={peer} kind={:?} err={err}",
                diag::utc_iso_now(),
                err.kind()
            ));
        }
        ModNegotiationError::Io(err)
    })
}

#[cfg(any(feature = "quic", test))]
const JOIN_TICKET_V1_LEN: usize = 280;
#[cfg(any(feature = "quic", test))]
const JOIN_TICKET_V1_VERSION: u8 = 1;
#[cfg(any(feature = "quic", test))]
const JOIN_TICKET_NONCE_OFFSET: usize = 16;
#[cfg(any(feature = "quic", test))]
const JOIN_TICKET_NONCE_LEN: usize = 16;

#[cfg(any(feature = "quic", test))]
pub(crate) fn ticket_nonce_hash(ticket: &[u8]) -> io::Result<[u8; 32]> {
    use sha2::{Digest, Sha256};

    if ticket.len() != JOIN_TICKET_V1_LEN {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            format!("join ticket must be {JOIN_TICKET_V1_LEN} bytes"),
        ));
    }
    if ticket[0] != JOIN_TICKET_V1_VERSION {
        return Err(io::Error::new(ErrorKind::InvalidInput, "unsupported join ticket version"));
    }
    let nonce = &ticket[JOIN_TICKET_NONCE_OFFSET..JOIN_TICKET_NONCE_OFFSET + JOIN_TICKET_NONCE_LEN];
    Ok(Sha256::digest(nonce).into())
}

#[cfg(feature = "quic")]
fn dedup_candidates(candidates: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut unique = Vec::with_capacity(candidates.len());
    for &addr in candidates {
        let canonical = d2_transport::udp::canonical_addr(addr);
        if !unique.contains(&canonical) {
            unique.push(canonical);
        }
    }
    unique
}

#[cfg(feature = "quic")]
fn prioritize_candidates(candidates: &[SocketAddr], verified: SocketAddr) -> Vec<SocketAddr> {
    let verified = d2_transport::udp::canonical_addr(verified);
    let mut ordered = Vec::with_capacity(candidates.len() + 1);
    ordered.push(verified);
    for &addr in candidates {
        let canonical = d2_transport::udp::canonical_addr(addr);
        if !ordered.contains(&canonical) {
            ordered.push(canonical);
        }
    }
    ordered
}

#[cfg(feature = "quic")]
fn compatible_punch_candidates(local: SocketAddr, candidates: &[SocketAddr]) -> Vec<SocketAddr> {
    let mut unique = dedup_candidates(candidates);
    unique.retain(|addr| addr.port() != 0 && (!local.is_ipv4() || addr.is_ipv4()));
    unique
}

#[cfg(feature = "quic")]
fn record_punch_outcome(outcome: d2_transport::quic::PunchOutcome) -> Option<SocketAddr> {
    use d2_transport::quic::PunchOutcome;
    match outcome {
        PunchOutcome::PeerVerified { from, packets_sent, elapsed } => {
            let peer = diag::redact_socket_addr(from);
            diag::emit_stderr(
                Category::Quic,
                Level::Info,
                &format!("D2PN punch verified peer={peer} rtt_ms={} packets={packets_sent}", elapsed.as_millis()),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} QUIC D2PN punch verified peer={peer} rtt_ms={} packets={packets_sent}",
                    diag::utc_iso_now(),
                    elapsed.as_millis()
                ));
            }
            Some(from)
        }
        PunchOutcome::BurstCompleted { packets_sent, elapsed } => {
            diag::emit_stderr(
                Category::Quic,
                Level::Warn,
                &format!(
                    "D2PN punch fallback=direct reason=no_reply elapsed_ms={} packets={packets_sent}",
                    elapsed.as_millis()
                ),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} QUIC D2PN punch burst_completed fallback=direct elapsed_ms={} packets={packets_sent}",
                    diag::utc_iso_now(),
                    elapsed.as_millis()
                ));
            }
            None
        }
    }
}

#[cfg(feature = "quic")]
fn punch_candidates(
    endpoint: &d2_transport::quic::QuicEndpoint,
    candidates: &[SocketAddr],
    nonce_hash: &[u8; 32],
    config: d2_transport::quic::PunchConfig,
) -> io::Result<Option<SocketAddr>> {
    use d2_transport::quic::{PunchDirection, encode_punch_packet};
    use std::sync::{Condvar, Mutex};

    let local_addr = endpoint.local_addr()?;
    let unique = compatible_punch_candidates(local_addr, candidates);
    let Some((&primary, rest)) = unique.split_first() else {
        let (raw_v4, raw_v6) = candidate_family_counts(candidates);
        diag::emit_stderr(
            Category::Quic,
            Level::Warn,
            &format!("D2PN punch skipped fallback=direct compatible=0 raw={} v4={raw_v4} v6={raw_v6}", candidates.len()),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC D2PN punch skipped local={} raw=[{}] v4={raw_v4} v6={raw_v6}",
                diag::utc_iso_now(),
                diag::redact_socket_addr(local_addr),
                redact_addr_list(candidates)
            ));
        }
        return Ok(None);
    };
    let (v4, v6) = candidate_family_counts(&unique);
    diag::emit_stderr(
        Category::Quic,
        Level::Info,
        &format!("D2PN punch start candidates={} v4={v4} v6={v6}", unique.len()),
    );
    if diag::net_log::is_enabled() {
        diag::net_log::write_line(format!(
            "{} QUIC D2PN punch start local={} candidates={} v4={v4} v6={v6} burst={} interval_ms={} peers=[{}]",
            diag::utc_iso_now(),
            diag::redact_socket_addr(local_addr),
            unique.len(),
            config.burst_count,
            config.interval.as_millis(),
            redact_addr_list(&unique)
        ));
    }
    if rest.is_empty() {
        let outcome = endpoint.punch_and_wait(primary, nonce_hash, PunchDirection::ClientToNode, config)?;
        return Ok(record_punch_outcome(outcome));
    }

    // One punch_and_wait waiter matches any candidate's reply while a cancellable helper bursts the rest.
    let done = (Mutex::new(false), Condvar::new());
    let packet = encode_punch_packet(nonce_hash, PunchDirection::ClientToNode);
    let socket = endpoint.socket();
    let initial_wait = config.initial_delay + (config.interval / 4).min(Duration::from_millis(15));

    std::thread::scope(|scope| {
        let sender = scope.spawn(|| {
            let (lock, cv) = &done;
            let mut stopped = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if !initial_wait.is_zero() {
                (stopped, _) =
                    cv.wait_timeout_while(stopped, initial_wait, |s| !*s).unwrap_or_else(|p| p.into_inner());
            }
            let mut any_sent = false;
            let mut last_err = None;
            for burst in 0..config.burst_count {
                if *stopped {
                    break;
                }
                drop(stopped);
                for &addr in rest {
                    match socket.send_punch_datagram(addr, &packet) {
                        Ok(()) => any_sent = true,
                        Err(error) => last_err = Some(error),
                    }
                }
                stopped = lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if *stopped || burst + 1 == config.burst_count {
                    break;
                }
                (stopped, _) =
                    cv.wait_timeout_while(stopped, config.interval, |s| !*s).unwrap_or_else(|p| p.into_inner());
            }
            match (any_sent, last_err) {
                (false, Some(error)) => Err(error),
                _ => Ok(any_sent),
            }
        });

        let outcome = endpoint.punch_and_wait(primary, nonce_hash, PunchDirection::ClientToNode, config);
        {
            let (lock, cv) = &done;
            *lock.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            cv.notify_all();
        }
        let sender_res = sender.join().unwrap_or_else(|_| Err(io::Error::other("punch sender panicked")));
        match (outcome, sender_res) {
            (Ok(outcome), _) => Ok(record_punch_outcome(outcome)),
            (Err(error), Ok(true)) => {
                diag::emit_stderr(
                    Category::Quic,
                    Level::Warn,
                    &format!("D2PN punch primary error fallback=direct kind={:?} err={error}", error.kind()),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} QUIC D2PN punch primary_err_fallback kind={:?} err={error}",
                        diag::utc_iso_now(),
                        error.kind()
                    ));
                }
                Ok(None)
            }
            (Err(error), _) => Err(error),
        }
    })
}

/// Dials the node of `target`, running `D2PN` hole punching first when `target.reach == JoinReach::Punch`.
#[cfg(feature = "quic")]
fn open_game_stream(target: &QuicTarget, timeout: Duration) -> io::Result<(d2_transport::PeerStream, [u8; 32])> {
    use d2_transport::JoinReach;
    use d2_transport::quic::{ALPN_GS, PunchConfig};

    let trust = ServerTrust::Pinned { fingerprint: target.node_fp };
    let dial_start = std::time::Instant::now();
    let conn = match target.reach {
        JoinReach::Direct => {
            let (v4, v6) = candidate_family_counts(&target.candidates);
            diag::emit_stderr(
                Category::Quic,
                Level::Info,
                &format!("QUIC dial start reach=direct candidates={} v4={v4} v6={v6}", target.candidates.len()),
            );
            if diag::net_log::is_enabled() {
                diag::net_log::write_line(format!(
                    "{} QUIC dial start reach=direct candidates={} v4={v4} v6={v6} peers=[{}]",
                    diag::utc_iso_now(),
                    target.candidates.len(),
                    redact_addr_list(&target.candidates)
                ));
            }
            target.endpoint.connect_candidates(&target.candidates, ALPN_GS, &trust).map_err(|err| {
                diag::emit_stderr(
                    Category::Quic,
                    Level::Error,
                    &format!(
                        "QUIC dial failed reach=direct elapsed_ms={} kind={:?} err={err}",
                        dial_start.elapsed().as_millis(),
                        err.kind()
                    ),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} QUIC dial failed reach=direct elapsed_ms={} kind={:?} err={err}",
                        diag::utc_iso_now(),
                        dial_start.elapsed().as_millis(),
                        err.kind()
                    ));
                }
                err
            })?
        }
        JoinReach::Punch => {
            let ticket = target.ticket.as_deref().ok_or_else(|| {
                io::Error::new(ErrorKind::InvalidInput, "hole punching requires a v1 join ticket")
            })?;
            let nonce_hash = ticket_nonce_hash(ticket)?;
            let verified = match punch_candidates(&target.endpoint, &target.candidates, &nonce_hash, PunchConfig::default()) {
                Ok(peer) => peer,
                Err(err) => {
                    eprintln!("warning: UDP hole punch failed ({err}); falling back to direct QUIC candidates");
                    diag::emit_stderr(
                        Category::Quic,
                        Level::Warn,
                        &format!("D2PN punch failed fallback=direct kind={:?} err={err}", err.kind()),
                    );
                    if diag::net_log::is_enabled() {
                        diag::net_log::write_line(format!(
                            "{} QUIC D2PN punch failed fallback=direct kind={:?} err={err}",
                            diag::utc_iso_now(),
                            err.kind()
                        ));
                    }
                    None
                }
            };
            match verified {
                Some(peer) => {
                    let ordered = prioritize_candidates(&target.candidates, peer);
                    match target.endpoint.connect(ordered[0], ALPN_GS, &trust, None) {
                        Ok(conn) => conn,
                        Err(err) if ordered.len() == 1 => {
                            let peer_redacted = diag::redact_socket_addr(ordered[0]);
                            diag::emit_stderr(
                                Category::Quic,
                                Level::Error,
                                &format!(
                                    "QUIC dial failed reach=punch peer={peer_redacted} elapsed_ms={} kind={:?} err={err}",
                                    dial_start.elapsed().as_millis(),
                                    err.kind()
                                ),
                            );
                            if diag::net_log::is_enabled() {
                                diag::net_log::write_line(format!(
                                    "{} QUIC dial failed reach=punch peer={peer_redacted} elapsed_ms={} kind={:?} err={err}",
                                    diag::utc_iso_now(),
                                    dial_start.elapsed().as_millis(),
                                    err.kind()
                                ));
                            }
                            return Err(err);
                        }
                        Err(err) => {
                            let peer_redacted = diag::redact_socket_addr(ordered[0]);
                            diag::emit_stderr(
                                Category::Quic,
                                Level::Warn,
                                &format!(
                                    "D2PN verified peer={peer_redacted} QUIC dial failed ({err}); fallback=direct remaining={}",
                                    ordered.len() - 1
                                ),
                            );
                            if diag::net_log::is_enabled() {
                                diag::net_log::write_line(format!(
                                    "{} QUIC D2PN verified_dial_failed peer={peer_redacted} kind={:?} fallback_peers=[{}] err={err}",
                                    diag::utc_iso_now(),
                                    err.kind(),
                                    redact_addr_list(&ordered[1..])
                                ));
                            }
                            target.endpoint.connect_candidates(&ordered[1..], ALPN_GS, &trust).map_err(|err| {
                                diag::emit_stderr(
                                    Category::Quic,
                                    Level::Error,
                                    &format!(
                                        "QUIC dial failed reach=punch_fallback elapsed_ms={} kind={:?} err={err}",
                                        dial_start.elapsed().as_millis(),
                                        err.kind()
                                    ),
                                );
                                if diag::net_log::is_enabled() {
                                    diag::net_log::write_line(format!(
                                        "{} QUIC dial failed reach=punch_fallback elapsed_ms={} kind={:?} err={err}",
                                        diag::utc_iso_now(),
                                        dial_start.elapsed().as_millis(),
                                        err.kind()
                                    ));
                                }
                                err
                            })?
                        }
                    }
                }
                None => target.endpoint.connect_candidates(&target.candidates, ALPN_GS, &trust).map_err(|err| {
                    diag::emit_stderr(
                        Category::Quic,
                        Level::Error,
                        &format!(
                            "QUIC dial failed reach=punch_direct_fallback elapsed_ms={} kind={:?} err={err}",
                            dial_start.elapsed().as_millis(),
                            err.kind()
                        ),
                    );
                    if diag::net_log::is_enabled() {
                        diag::net_log::write_line(format!(
                            "{} QUIC dial failed reach=punch_direct_fallback elapsed_ms={} kind={:?} err={err}",
                            diag::utc_iso_now(),
                            dial_start.elapsed().as_millis(),
                            err.kind()
                        ));
                    }
                    err
                })?,
            }
        }
    };
    let peer_redacted = diag::redact_socket_addr(conn.remote_address());
    let rtt_ms = conn.rtt().as_millis();
    let dial_ms = dial_start.elapsed().as_millis();
    diag::emit_stderr(
        Category::Quic,
        Level::Info,
        &format!("QUIC connected peer={peer_redacted} rtt_ms={rtt_ms} dial_ms={dial_ms} reach={:?}", target.reach),
    );
    if diag::net_log::is_enabled() {
        diag::net_log::write_line(format!(
            "{} QUIC connected conn={} peer={peer_redacted} rtt_ms={rtt_ms} dial_ms={dial_ms} reach={:?} player_hosted={} region={:?}",
            diag::utc_iso_now(),
            conn.conn_id(),
            target.reach,
            target.player_hosted,
            target.region_id
        ));
    }
    let binding = conn.channel_binding().map_err(|err| {
        diag::emit_stderr(
            Category::Quic,
            Level::Error,
            &format!("QUIC transport error stage=channel_binding peer={peer_redacted} close_code={:?} kind={:?} err={err}", conn.close_code(), err.kind()),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC transport_error stage=channel_binding peer={peer_redacted} close_code={:?} kind={:?} err={err}",
                diag::utc_iso_now(),
                conn.close_code(),
                err.kind()
            ));
        }
        err
    })?;
    let stream = d2_transport::PeerStream::from(conn.open_bi_timeout(timeout).map_err(|err| {
        diag::emit_stderr(
            Category::Quic,
            Level::Error,
            &format!("QUIC transport error stage=open_bi peer={peer_redacted} close_code={:?} kind={:?} err={err}", conn.close_code(), err.kind()),
        );
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} QUIC transport_error stage=open_bi peer={peer_redacted} close_code={:?} kind={:?} err={err}",
                diag::utc_iso_now(),
                conn.close_code(),
                err.kind()
            ));
        }
        err
    })?);
    stream.set_read_timeout(Some(timeout))?;
    stream.set_write_timeout(Some(timeout))?;
    stream.set_nodelay(true)?;
    Ok((stream, binding))
}

/// Joins a realm game over QUIC: classic 1.14d when `base_native` is `None`, otherwise the native profile (or the
/// shared-stash profile with `stash`). The proof runs on the startup-prepared login unless `--no-realm-proof`; `mode`
/// is the explicit `--realm-proof-profile`, checked against the base before any dial.
#[cfg(feature = "quic")]
pub fn connect_realm_quic(
    target: &QuicTarget,
    logon: &GameLogon<'_>,
    timeout: Duration,
    mode: Option<RealmProofProfileMode>,
    base_native: Option<Profile>,
    stash: bool,
    installed_mods: &[ClientModEntry],
) -> Result<Session, ModNegotiationError> {
    wire_profile(mode, base_native, stash)?;
    if super::is_disabled() {
        return connect_without_proof(target, logon, timeout, base_native, stash, installed_mods);
    }
    let ready = super::prepared_login().ok_or_else(|| {
        io::Error::new(ErrorKind::PermissionDenied, "realm proof requires the startup Battle.net login check to run first")
    })?;
    let mut build = |challenge: &ProofChallenge, binding: &[u8; 32]| prepared_presentation(ready, challenge, binding);
    connect_realm_quic_with(target, logon, timeout, mode, base_native, stash, installed_mods, &mut build)
}

/// [`connect_realm_quic`] with the caller's presentation, bound to the exporter of the game connection itself.
#[cfg(feature = "quic")]
#[allow(clippy::too_many_arguments)]
pub fn connect_realm_quic_with(
    target: &QuicTarget,
    logon: &GameLogon<'_>,
    timeout: Duration,
    mode: Option<RealmProofProfileMode>,
    base_native: Option<Profile>,
    stash: bool,
    installed_mods: &[ClientModEntry],
    build: BuildPresentation<'_>,
) -> Result<Session, ModNegotiationError> {
    let wire = wire_profile(mode, base_native, stash)?;
    validate_join_ticket(target.ticket.as_deref())?;
    let (stream, binding) = open_game_stream(target, timeout)?;
    join_over_stream(stream, binding, target.ticket.as_deref(), logon, wire, base_native, installed_mods, build)
}

/// The `--no-realm-proof` join: the preface goes out inside the session's own `_over` entry, so a ticket cannot ride it.
#[cfg(feature = "quic")]
fn connect_without_proof(
    target: &QuicTarget,
    logon: &GameLogon<'_>,
    timeout: Duration,
    base_native: Option<Profile>,
    stash: bool,
    installed_mods: &[ClientModEntry],
) -> Result<Session, ModNegotiationError> {
    if target.ticket.is_some() {
        return Err(io::Error::new(ErrorKind::InvalidInput, TicketJoinError::NeedsProof).into());
    }
    let (stream, _) = open_game_stream(target, timeout)?;
    match (base_native, stash) {
        (None, _) => Session::connect_over(stream, logon, timeout).map_err(ModNegotiationError::Io),
        (Some(profile), false) => Session::connect_realm_d2r_with_mods_over(stream, logon, timeout, profile, installed_mods),
        (Some(profile), true) => Session::connect_realm_stash_d2r_with_mods_over(stream, logon, timeout, profile, installed_mods),
    }
}

/// After `Command::Leave` on a graceful exit: a QUIC game stream finishes and drains within [`EXIT_DRAIN`], so the
/// peer reads the `0x69` before the stream closes. Other transports, and a peer that never answers, change nothing.
pub fn finish_quic_leave(session: &mut Session) {
    if session.is_quic() {
        match session.finish_and_drain(EXIT_DRAIN) {
            Ok(()) => {
                diag::record(Category::Quic, Level::Info, "QUIC game stream close drain ok");
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!("{} QUIC leave_drain ok", diag::utc_iso_now()));
                }
            }
            Err(err) => {
                diag::emit_stderr(
                    Category::Quic,
                    Level::Warn,
                    &format!("QUIC game stream close drain failed: kind={:?} err={err}", err.kind()),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} QUIC leave_drain err kind={:?} err={err}",
                        diag::utc_iso_now(),
                        err.kind()
                    ));
                }
            }
        }
    }
}

/// The same for a short gateway session whose last command (`SID_SETEMAIL`, `SID_RESETPASSWORD`, ...) must arrive.
pub fn finish_quic_bncs(bncs: &mut BncsSession) {
    if bncs.is_quic() {
        match bncs.finish_and_drain(EXIT_DRAIN) {
            Ok(()) => {
                diag::record(Category::Quic, Level::Info, "QUIC gateway stream close drain ok");
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!("{} QUIC bncs_drain ok", diag::utc_iso_now()));
                }
            }
            Err(err) => {
                diag::emit_stderr(
                    Category::Quic,
                    Level::Warn,
                    &format!("QUIC gateway stream close drain failed: kind={:?} err={err}", err.kind()),
                );
                if diag::net_log::is_enabled() {
                    diag::net_log::write_line(format!(
                        "{} QUIC bncs_drain err kind={:?} err={err}",
                        diag::utc_iso_now(),
                        err.kind()
                    ));
                }
            }
        }
    }
}

fn require_tcp_proof_when_profile_requested(proof: Option<&super::RealmProofClientConfig>) -> io::Result<()> {
    if proof.is_none() && settings().proof_profile.is_some() {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "realm proof profile requires --realm-proof-ca / D2R_REALM_PROOF_CA on a TCP route (or a QUIC join target)",
        ));
    }
    Ok(())
}

/// A classic 1.14d realm join routed by `policy`: over QUIC when there is a target, else the TCP join. A QUIC-only
/// policy without a target fails before any socket exists.
pub fn connect_realm_classic_routed(
    policy: TransportPolicy,
    address: SocketAddr,
    logon: &GameLogon<'_>,
    timeout: Duration,
    proof: Option<&super::RealmProofClientConfig>,
    target: Option<&QuicTarget>,
) -> io::Result<Session> {
    match realm_dial(policy, target)? {
        RealmDial::Quic(target) => {
            let mode = proof.and_then(|config| config.profile_mode).or_else(|| settings().proof_profile);
            connect_realm_quic(target, logon, timeout, mode, None, false, &[])
                .map_err(crate::wire::mod_protocol::mod_negotiation_error_to_io)
        }
        RealmDial::Tcp => {
            require_tcp_proof_when_profile_requested(proof)?;
            super::connect_realm_classic(address, logon, timeout, proof)
        }
    }
}

/// A native realm join routed like [`connect_realm_classic_routed`]; `stash` selects the shared-stash profile.
#[allow(clippy::too_many_arguments)]
pub fn connect_realm_d2r_routed(
    policy: TransportPolicy,
    address: SocketAddr,
    logon: &GameLogon<'_>,
    timeout: Duration,
    profile: Profile,
    stash: bool,
    installed_mods: &[ClientModEntry],
    proof: Option<&super::RealmProofClientConfig>,
    target: Option<&QuicTarget>,
) -> Result<Session, ModNegotiationError> {
    match realm_dial(policy, target)? {
        RealmDial::Quic(target) => {
            let mode = proof.and_then(|config| config.profile_mode).or_else(|| settings().proof_profile);
            connect_realm_quic(target, logon, timeout, mode, Some(profile), stash, installed_mods)
        }
        RealmDial::Tcp => {
            require_tcp_proof_when_profile_requested(proof)?;
            if stash {
                super::connect_realm_stash_d2r_with_mods(address, logon, timeout, profile, installed_mods, proof)
            } else {
                super::connect_realm_d2r_with_mods(address, logon, timeout, profile, installed_mods, proof)
            }
        }
    }
}

/// Without the `quic` feature a join target cannot exist.
#[cfg(not(feature = "quic"))]
pub fn connect_realm_quic(
    target: &QuicTarget,
    _: &GameLogon<'_>,
    _: Duration,
    _: Option<RealmProofProfileMode>,
    _: Option<Profile>,
    _: bool,
    _: &[ClientModEntry],
) -> Result<Session, ModNegotiationError> {
    match *target {}
}

#[cfg(test)]
mod tests;
