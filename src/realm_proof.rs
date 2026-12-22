//! Pure-Rust TLS 1.3 channel-bound realm eligibility proof wiring for D2GS game joins.
//!
//! Covers every D2GS game-join path in `d2r-client` — both Private Realm (`realm`, `play`,
//! `attach`) and TCP/IP (`open` / `probe`) — while leaving BNCS/MCP gateways and non-opted-in
//! stock 1.14d or standard native D2R connections completely untouched (byte-identical, zero
//! probes, zero repurposed bytes).
//!
//! # Security and Protocol Boundaries
//!
//! - **100% native pure Rust:** uses `d2-gs`, `d2-realm-tls` (`rustls` + `rustls-pure`), and the
//!   embedded `bnet-crypt-vm` program directly. Zero C, Go, FFI, or external native libraries.
//! - **Credential proof via the embedded VM:** the startup gate in [`crate::cookie_check`] runs
//!   `bnet-crypt-vm`'s `prepare_cookie(file, machine_guid, volume_serial)` once at game start and
//!   stores the resulting [`bnet_crypt_vm::PreparedLogin`] here for the rest of the run. On each
//!   join, `ready.prove(nonce, exporter)` generates a fresh 4125-byte zero-knowledge proof bound to
//!   the server's 32-byte single-use `nonce` and this TLS 1.3 connection's 32-byte channel binding,
//!   and sends the format v2 presentation (`proof`, variable-length encrypted `token`, and 20-byte
//!   binary `machine_hash`). The cookie signature, raw `MachineGuid`, and raw volume serial never
//!   leave the client.
//! - **On by default, fail-closed, trust-gated:**
//!   - The join proof runs automatically wherever a trusted realm TLS CA is configured
//!     (`--realm-proof-ca` / `D2R_REALM_PROOF_CA`); `--no-realm-proof` disables ONLY the join
//!     exchange (the startup login check always runs regardless).
//!   - Without a configured trust anchor there is nothing to authenticate the realm against, so the
//!     connection stays stock (no proof bytes) rather than failing.
//!   - Enabled connections require TLS 1.3 (`ALPN = "d2-realm-proof/1"`, session resumption
//!     disabled), export the 32-byte RFC 5705/8446 `EXPORTER-Channel-Binding` value, negotiate
//!     `D2RX` with `CAP_REALM_PROOF` (exact profile match, zero downgrade), answer the `0xED`
//!     Challenge action with the `0xED` format v2 Presentation action, require the `0xED` Result
//!     action to be `Accepted`, and proceed to `0xAF` (or `0xE9..0xEB` + `0xAF` for modded native
//!     profiles) on that same TLS 1.3 stream.
//!   - Any mismatch or failure closes immediately with zero cleartext or capability fallback.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use bnet_crypt_vm::{PreparedLogin, Vm};
use d2_gs::d2gs::{GameLogon, Session};
use d2_gs::d2r::{
    CAP_MOD_PROTOCOL, CAP_REALM_PROOF, ClientModEntry, ModHandshake, ModManifest,
    ModNegotiationError, ModReject, PROFILE_LEN, Profile, ProofChallenge, ProofNegotiationError,
    ProofPresentation, ProofResult, ProofStatus, REALM_PROOF_ALPN, SESSION_EXPIRED_MESSAGE,
    negotiate_client_profile_and_proof,
};
use d2_mod::ModChannelMap;
use d2_realm_tls::{
    EphemeralServerIdentity, build_tls_client_config, build_tls_server_config,
    export_client_channel_binding, export_server_channel_binding, load_pem_certs, server_name,
};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::{
    ClientConfig, ClientConnection, DigitallySignedStruct, ServerConnection, SignatureScheme,
    StreamOwned,
};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

mod gateway_identity;
pub use gateway_identity::{
    ENV_REQUIRE_IDENTITY, GATEWAY_IDENTITY_PROBE_TIMEOUT, GatewayIdentityPresentation, IDENTITY_REQUIRED_MESSAGE,
    complete_gateway_identity, is_identity_notice, realm_identity_refusal_text,
};
#[cfg(feature = "quic")]
pub use gateway_identity::{complete_gateway_identity_with, complete_gateway_identity_with_policy};

mod quic;
pub use quic::{
    ALT_REACH_PROBE_TIMEOUT, ALT_REACH_REFRESH_INTERVAL, ENV_CA_CERT, ENV_SPKI_PINS, ENV_TRANSPORT, EnvVar,
    HandoffQuicPlan, MAX_NODE_CANDIDATES, MAX_SPKI_PINS, PendingQuic, QuicCliOptions, QuicEnv, QuicPresetDefaults,
    QuicSettings, QuicTarget, RealmDial, activate_online as activate_online_quic,
    activate_online_with_preset as activate_online_quic_with_preset, child_args as quic_child_args,
    configure_gateway as configure_quic_gateway, connect_realm_classic_routed, connect_realm_d2r_routed,
    connect_realm_quic, finish_quic_bncs, finish_quic_leave, gateway_endpoint_lost, preflight_gateway,
    plan_handoff_quic, preflight_gateway_with_preset, probe_and_register_alt_reach_addr, same_realm,
    proof_wanted as quic_proof_wanted, realm_dial, recover_gateway_endpoint, settings as quic_settings,
    startup_target as quic_startup_target, TicketJoinError, ticket_join_error, transport_policy, with_settings_for_test,
};
#[cfg(feature = "quic")]
pub use quic::{BuildPresentation, connect_realm_quic_with};

/// Environment variable supplying the trusted realm TLS CA PEM path (`--realm-proof-ca`).
pub const ENV_CA: &str = "D2R_REALM_PROOF_CA";
/// Environment variable supplying the TLS server name / SAN (`--realm-proof-server-name`).
pub const ENV_SERVER_NAME: &str = "D2R_REALM_PROOF_SERVER_NAME";
/// Environment variable supplying the proof profile mode (`--realm-proof-profile`).
pub const ENV_PROFILE: &str = "D2R_REALM_PROOF_PROFILE";

/// Default handshake timeout for TLS 1.3 + `D2RX` + `0xED` realm proof negotiation.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Process-wide embedded `bnet-crypt-vm` instance kept alive for the whole run so the startup
/// [`PreparedLogin`] can hold a `&'static Vm` reference without re-decoding the program image.
static EMBEDDED_VM: OnceLock<Option<Vm>> = OnceLock::new();

/// Return the shared embedded `bnet-crypt-vm` instance, or `None` if the bundled image is damaged.
pub fn embedded_vm() -> Option<&'static Vm> {
    EMBEDDED_VM.get_or_init(Vm::embedded).as_ref()
}

/// Session prepared once at startup by `cookie_check` (`vm.prepare_cookie`), kept alive for the
/// whole run so game joins call `ready.prove(nonce, exporter)` without re-reading `cookie.bin`.
static PREPARED_LOGIN: OnceLock<PreparedLogin<'static>> = OnceLock::new();

/// Store the startup-prepared login session for subsequent game joins. Called once by the startup
/// login check after `prepare_cookie` succeeds; later calls are ignored.
pub fn set_prepared_login(login: PreparedLogin<'static>) {
    let _ = PREPARED_LOGIN.set(login);
}

/// Return the startup-prepared login session, or `None` before the startup login check has run.
pub fn prepared_login() -> Option<&'static PreparedLogin<'static>> {
    PREPARED_LOGIN.get()
}

/// Validate a `MachineGuid` string using the exact format rules enforced by `bnet-crypt-vm`:
/// a 36-character hyphenated ASCII hex GUID without braces (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx`),
/// with no leading or trailing whitespace.
pub fn validate_machine_guid(guid: &str) -> Result<(), String> {
    let valid = guid.len() == 36
        && guid.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        });
    if valid {
        Ok(())
    } else {
        Err(
            "invalid --machine-guid: expected a 36-character hyphenated hex GUID without braces \
             (xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx)"
                .to_owned(),
        )
    }
}

const VOLUME_SERIAL_ERROR: &str = "invalid --volume-serial: expected an 8-digit hex volume serial, \
    as shown by `vol` (XXXX-XXXX) or Win32_LogicalDisk (XXXXXXXX), with an optional 0x prefix";

/// Parse a Windows volume serial in hex to a `u32`.
///
/// Accepts exactly 8 ASCII hex digits (case-insensitive), optionally split by a single hyphen
/// after the 4th digit (`XXXX-XXXX`), and optionally prefixed with `0x` or `0X` on either form
/// (`9A2EC938`, `0x9A2EC938`, `9A2E-C938`, `0x9A2E-C938`). Rejects everything else, including
/// decimal strings, shorter or longer inputs, whitespace, signs, non-hex characters, and hyphens
/// in any other position.
pub fn parse_volume_serial(serial: &str) -> Result<u32, String> {
    let body = serial
        .strip_prefix("0x")
        .or_else(|| serial.strip_prefix("0X"))
        .unwrap_or(serial);
    let bytes = body.as_bytes();
    let hex_buf: [u8; 8] = match bytes.len() {
        8 => {
            if !bytes.iter().all(|b| b.is_ascii_hexdigit()) {
                return Err(VOLUME_SERIAL_ERROR.to_owned());
            }
            let mut buf = [0u8; 8];
            buf.copy_from_slice(bytes);
            buf
        }
        9 if bytes[4] == b'-' => {
            if !bytes[..4].iter().all(|b| b.is_ascii_hexdigit())
                || !bytes[5..].iter().all(|b| b.is_ascii_hexdigit())
            {
                return Err(VOLUME_SERIAL_ERROR.to_owned());
            }
            let mut buf = [0u8; 8];
            buf[..4].copy_from_slice(&bytes[..4]);
            buf[4..].copy_from_slice(&bytes[5..]);
            buf
        }
        _ => return Err(VOLUME_SERIAL_ERROR.to_owned()),
    };
    let hex = std::str::from_utf8(&hex_buf).expect("ASCII hex digits");
    u32::from_str_radix(hex, 16).map_err(|_| VOLUME_SERIAL_ERROR.to_owned())
}

/// Format a parsed volume serial as the normalized 8-digit uppercase hex form without hyphen
/// (`XXXXXXXX`), used when forwarding `--volume-serial` to child processes.
pub fn format_volume_serial_hex(serial: u32) -> String {
    format!("{serial:08X}")
}

/// Validate a `--volume-serial` CLI value using [`parse_volume_serial`].
pub fn validate_volume_serial(serial: &str) -> Result<(), String> {
    parse_volume_serial(serial).map(|_| ())
}

/// Explicit login credential/device overrides forwarded to spawned child game processes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoginDeviceArgs {
    pub cookie_path: Option<PathBuf>,
    pub machine_guid: Option<String>,
    pub volume_serial: Option<String>,
}

impl LoginDeviceArgs {
    pub fn is_empty(&self) -> bool {
        self.cookie_path.is_none()
            && self.machine_guid.is_none()
            && self.volume_serial.is_none()
    }

    pub fn to_cli_args(&self) -> Vec<String> {
        let mut out = Vec::new();
        if let Some(ref path) = self.cookie_path {
            out.push("--cookie-path".to_owned());
            out.push(path.to_string_lossy().into_owned());
        }
        if let Some(ref guid) = self.machine_guid {
            out.push("--machine-guid".to_owned());
            out.push(guid.clone());
        }
        if let Some(ref serial) = self.volume_serial {
            out.push("--volume-serial".to_owned());
            let forwarded = parse_volume_serial(serial)
                .map(format_volume_serial_hex)
                .unwrap_or_else(|_| serial.clone());
            out.push(forwarded);
        }
        out
    }
}

/// Optional explicit profile mode selected via `--realm-proof-profile` / `D2R_REALM_PROOF_PROFILE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RealmProofProfileMode {
    /// Explicit opt-in extended 1.14d profile (`Profile::extended_114d_proof()`).
    Extended114d,
    /// Native D2R profile opted into `CAP_REALM_PROOF` (`base_profile.with_realm_proof()`).
    D2r,
}

impl RealmProofProfileMode {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "extended-114d" | "114d" => Ok(Self::Extended114d),
            "d2r" | "native" => Ok(Self::D2r),
            other => Err(format!(
                "invalid realm-proof profile '{other}': expected 'extended-114d' or 'd2r'"
            )),
        }
    }

    pub const fn as_cli_value(self) -> &'static str {
        match self {
            Self::Extended114d => "extended-114d",
            Self::D2r => "d2r",
        }
    }
}

/// Raw CLI options extracted from startup arguments before env fallback and trust loading.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RealmProofCliOptions {
    pub ca_path: Option<PathBuf>,
    pub server_name: Option<String>,
    pub profile_mode: Option<RealmProofProfileMode>,
    /// `--no-realm-proof`: skip ONLY the join proof exchange (the startup gate still runs).
    pub disabled: bool,
    /// Optional explicit login inputs propagated to child game processes.
    pub login: LoginDeviceArgs,
    /// The QUIC realm transport flags (`--quic-only`, `--realm-ca-cert`, `--node-fp`, ...).
    pub quic: QuicCliOptions,
}

impl RealmProofCliOptions {
    pub fn is_empty(&self) -> bool {
        self.ca_path.is_none()
            && self.server_name.is_none()
            && self.profile_mode.is_none()
            && !self.disabled
            && self.login.is_empty()
            && self.quic.is_empty()
    }

    /// Resolve the explicit `--realm-proof-profile` / `D2R_REALM_PROOF_PROFILE` mode without demanding a legacy TCP CA.
    pub fn resolve_profile_mode(&self, env_profile: Option<&str>) -> Result<Option<RealmProofProfileMode>, String> {
        match (self.profile_mode, env_profile) {
            (Some(mode), _) => Ok(Some(mode)),
            (None, Some(raw)) => Ok(Some(RealmProofProfileMode::parse(raw)?)),
            (None, None) => Ok(None),
        }
    }

    /// Merge CLI options with explicit environment values (CLI takes precedence over env).
    /// Returns `Ok(None)` when no legacy TCP realm-proof trust is configured (connection stays stock or uses QUIC).
    pub fn resolve_paths_with(
        &self,
        env_ca: Option<&str>,
        env_server_name: Option<&str>,
        env_profile: Option<&str>,
    ) -> Result<Option<ResolvedRealmProofPaths>, String> {
        self.resolve_paths_with_env(env_ca, env_server_name, env_profile, None, None)
    }

    /// Like [`Self::resolve_paths_with`], also accounting for QUIC realm env vars so pure-QUIC `--realm-proof-profile` does not demand `--realm-proof-ca`.
    pub fn resolve_paths_with_env(
        &self,
        env_ca: Option<&str>,
        env_server_name: Option<&str>,
        env_profile: Option<&str>,
        env_transport: Option<&str>,
        _env_ca_cert: Option<&str>,
    ) -> Result<Option<ResolvedRealmProofPaths>, String> {
        let ca_path = match (&self.ca_path, env_ca) {
            (Some(p), _) => {
                if p.as_os_str().is_empty() {
                    return Err("--realm-proof-ca requires a non-empty path".into());
                }
                Some(p.clone())
            }
            (None, Some(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(format!("{ENV_CA} must not be empty"));
                }
                Some(PathBuf::from(trimmed))
            }
            (None, None) => None,
        };

        let server_name_val = match (&self.server_name, env_server_name) {
            (Some(s), _) => {
                let trimmed = s.trim();
                if trimmed.is_empty() {
                    return Err("--realm-proof-server-name requires a non-empty value".into());
                }
                Some(trimmed.to_owned())
            }
            (None, Some(raw)) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err(format!("{ENV_SERVER_NAME} must not be empty"));
                }
                Some(trimmed.to_owned())
            }
            (None, None) => None,
        };

        let profile_mode = self.resolve_profile_mode(env_profile)?;

        if ca_path.is_none() && server_name_val.is_none() {
            if profile_mode.is_none() || quic_transport_enabled(&self.quic, env_transport) {
                return Ok(None);
            }
        }
        let Some(ca_path) = ca_path else {
            return Err(
                "realm proof requires a trusted realm TLS CA (--realm-proof-ca / D2R_REALM_PROOF_CA)"
                    .into(),
            );
        };
        if let Some(ref sname) = server_name_val {
            let _ = server_name(sname)?;
        }
        Ok(Some(ResolvedRealmProofPaths {
            ca_path,
            server_name: server_name_val,
            profile_mode,
            login: self.login.clone(),
        }))
    }
}

fn quic_transport_enabled(quic: &QuicCliOptions, env_transport: Option<&str>) -> bool {
    if quic.node_fp.is_some() {
        return true;
    }
    match (quic.transport, env_transport.map(str::trim).filter(|s| !s.is_empty())) {
        (Some(policy), _) => policy.allows_quic(),
        (None, Some(raw)) => !raw.eq_ignore_ascii_case("tcp"),
        (None, None) => false,
    }
}

/// True when `token` matches a recognized `d2r-client` CLI switch, preventing value-taking flags from swallowing it.
pub fn is_recognized_cli_flag(token: &str) -> bool {
    const EXACT: &[&str] = &[
        "--help", "--version", "--ui-preview", "--test-drivers",
        "--no-mods", "--mods-dir",
        "--ownership-path", "--realm-proof-test-profile", "--cookie-path",
        "--no-realm-proof", "--realm-proof-ca", "--realm-proof-server-name", "--realm-proof-profile", "--realm-preset",
        "--machine-guid", "--volume-serial",
        "--quic-only", "--realm-ca-cert", "--realm-spki-pin", "--node-fp", "--node",
        "--rust-gateway", "--d2r", "--shared-stash", "--realm-terror-zones",
        "--server", "--require-email", "--registration-url", "--credentials-stdin",
        "--check", "--create-account", "--login-screen", "--refusals",
        "--server-exe", "--server-data", "--server-data-dir",
        "--credits", "--out", "--hud", "--monsters", "--stage-only", "--ledger",
    ];
    const VALUE_PREFIXES: &[&str] = &[
        "--mods-dir=", "--ownership-path=", "--cookie-path=",
        "--realm-proof-ca=", "--realm-proof-server-name=", "--realm-proof-profile=", "--realm-preset=",
        "--machine-guid=", "--volume-serial=",
        "--realm-ca-cert=", "--realm-spki-pin=", "--node-fp=", "--node=",
    ];
    EXACT.contains(&token) || VALUE_PREFIXES.iter().any(|prefix| token.starts_with(prefix))
}

/// Validated trust path and options for loading a [`RealmProofClientConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRealmProofPaths {
    pub ca_path: PathBuf,
    pub server_name: Option<String>,
    pub profile_mode: Option<RealmProofProfileMode>,
    pub login: LoginDeviceArgs,
}

impl ResolvedRealmProofPaths {
    /// Format as CLI arguments for child game processes launched by `d2r-client realm`.
    pub fn to_cli_args(&self) -> Vec<String> {
        let mut out = self.proof_cli_args();
        out.extend(self.login.to_cli_args());
        out
    }

    /// [`Self::to_cli_args`] without the login device flags, which a caller forwards on its own.
    pub fn proof_cli_args(&self) -> Vec<String> {
        let mut out = vec![
            "--realm-proof-ca".to_owned(),
            self.ca_path.to_string_lossy().into_owned(),
        ];
        if let Some(ref sname) = self.server_name {
            out.push("--realm-proof-server-name".to_owned());
            out.push(sname.clone());
        }
        if let Some(mode) = self.profile_mode {
            out.push("--realm-proof-profile".to_owned());
            out.push(mode.as_cli_value().to_owned());
        }
        out
    }
}

/// Extracts `--no-realm-proof`, `--realm-proof-ca`, `--realm-proof-server-name`,
/// `--realm-proof-profile`, `--cookie-path`, `--machine-guid`, `--volume-serial` and the QUIC realm flags
/// (`--quic-only`, `--realm-ca-cert`, `--realm-spki-pin`, `--node-fp`, `--node`) from startup arguments
/// without disturbing other flags (such as `--realm-proof-test-profile`).
pub fn take_startup_flags(args: &mut Vec<String>) -> Result<RealmProofCliOptions, String> {
    let mut opts = RealmProofCliOptions::default();
    let mut i = 0;
    while i < args.len() {
        let current = args[i].clone();
        if current == "--no-realm-proof" {
            opts.disabled = true;
            args.remove(i);
            continue;
        }
        if current == "--quic-only" {
            opts.quic.apply_quic_only();
            args.remove(i);
            continue;
        }
        if let Some((flag, val)) = take_value_flag(args, i, &current)? {
            match flag {
                quic_flag if QuicCliOptions::VALUE_FLAGS.contains(&quic_flag) => opts.quic.apply_value(quic_flag, val)?,
                "--realm-proof-ca" => {
                    if val.trim().is_empty() {
                        return Err("--realm-proof-ca requires a non-empty file path".into());
                    }
                    opts.ca_path = Some(PathBuf::from(val));
                }
                "--realm-proof-server-name" => {
                    if val.trim().is_empty() {
                        return Err("--realm-proof-server-name requires a non-empty host or IP".into());
                    }
                    opts.server_name = Some(val);
                }
                "--realm-proof-profile" => {
                    opts.profile_mode = Some(RealmProofProfileMode::parse(&val)?);
                }
                "--cookie-path" => {
                    if val.trim().is_empty() {
                        return Err("--cookie-path requires a non-empty file path".into());
                    }
                    opts.login.cookie_path = Some(PathBuf::from(val));
                }
                "--machine-guid" => {
                    validate_machine_guid(&val)?;
                    opts.login.machine_guid = Some(val);
                }
                "--volume-serial" => {
                    let parsed = parse_volume_serial(&val)?;
                    opts.login.volume_serial = Some(format_volume_serial_hex(parsed));
                }
                _ => unreachable!(),
            }
            continue;
        }
        i += 1;
    }
    Ok(opts)
}

fn take_value_flag(
    args: &mut Vec<String>,
    index: usize,
    current: &str,
) -> Result<Option<(&'static str, String)>, String> {
    const FLAGS: &[&str] = &[
        "--realm-proof-ca",
        "--realm-proof-server-name",
        "--realm-proof-profile",
        "--cookie-path",
        "--machine-guid",
        "--volume-serial",
    ];
    for &flag in FLAGS.iter().chain(&QuicCliOptions::VALUE_FLAGS) {
        if current == flag {
            if index + 1 >= args.len() {
                return Err(format!("{flag} requires a value"));
            }
            if is_recognized_cli_flag(&args[index + 1]) {
                return Err(format!("{flag} requires a value, got flag '{}'", args[index + 1]));
            }
            let value = args.remove(index + 1);
            args.remove(index);
            return Ok(Some((flag, value)));
        }
        if let Some(rest) = current.strip_prefix(flag).and_then(|s| s.strip_prefix('=')) {
            let value = rest.to_owned();
            args.remove(index);
            return Ok(Some((flag, value)));
        }
    }
    Ok(None)
}

/// Runtime client configuration for the on-by-default TLS 1.3 realm eligibility proof on D2GS.
#[derive(Clone)]
pub struct RealmProofClientConfig {
    /// Shared embedded `bnet-crypt-vm` program.
    pub vm: &'static Vm,
    pub tls_client_config: Arc<ClientConfig>,
    pub server_name: Option<String>,
    pub profile_mode: Option<RealmProofProfileMode>,
    pub handshake_timeout: Duration,
    source_paths: Option<ResolvedRealmProofPaths>,
}

impl RealmProofClientConfig {
    /// Construct a client configuration from trusted realm TLS root certificates, loading the
    /// shared embedded `bnet-crypt-vm` image.
    pub fn from_parts(
        trusted_roots: &[CertificateDer<'static>],
        explicit_server_name: Option<String>,
        profile_mode: Option<RealmProofProfileMode>,
    ) -> Result<Self, String> {
        if trusted_roots.is_empty() {
            return Err("realm proof requires at least one trusted TLS CA certificate".into());
        }
        if let Some(ref sname) = explicit_server_name {
            let _ = server_name(sname)?;
        }
        let vm = embedded_vm()
            .ok_or("the embedded ownership verifier image is missing or corrupt")?;
        let tls_client_config = build_tls_client_config(trusted_roots, &[REALM_PROOF_ALPN])?;
        Ok(Self {
            vm,
            tls_client_config,
            server_name: explicit_server_name,
            profile_mode,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            source_paths: None,
        })
    }

    /// Load a [`RealmProofClientConfig`] from a resolved trust anchor.
    pub fn load(paths: &ResolvedRealmProofPaths) -> Result<Self, String> {
        let roots = load_pem_certs(&paths.ca_path)
            .map_err(|e| format!("invalid --realm-proof-ca {}: {e}", paths.ca_path.display()))?;
        let mut cfg = Self::from_parts(&roots, paths.server_name.clone(), paths.profile_mode)?;
        cfg.source_paths = Some(paths.clone());
        Ok(cfg)
    }

    /// Resolve CLI options + process environment into `Ok(None)` (not opted in / disabled) or
    /// `Ok(Some(cfg))`. Fails closed on invalid configuration.
    pub fn from_cli_and_env(cli: &RealmProofCliOptions) -> Result<Option<Self>, String> {
        if cli.disabled {
            return Ok(None);
        }
        let env_ca = std::env::var(ENV_CA).ok();
        let env_sn = std::env::var(ENV_SERVER_NAME).ok();
        let env_profile = EnvVar::from_os(ENV_PROFILE);
        let env_transport = EnvVar::from_os(ENV_TRANSPORT);
        let env_ca_cert = EnvVar::from_os(ENV_CA_CERT);
        // A non-Unicode QUIC variable is refused on online entry; here it must not demand a TCP CA or read as TCP-only.
        let transport_text = match &env_transport {
            Some(EnvVar::InvalidUtf8) => Some("dual"),
            other => other.as_ref().and_then(EnvVar::text),
        };
        let Some(resolved) = cli.resolve_paths_with_env(
            env_ca.as_deref(),
            env_sn.as_deref(),
            env_profile.as_ref().and_then(EnvVar::text),
            transport_text,
            env_ca_cert.as_ref().and_then(EnvVar::text),
        )?
        else {
            return Ok(None);
        };
        Ok(Some(Self::load(&resolved)?))
    }

    /// Resolve the TLS server name for `address`: explicit `--realm-proof-server-name` if set,
    /// `"localhost"` for loopback addresses, or the numeric IP string otherwise.
    pub fn resolve_server_name(&self, address: SocketAddr) -> String {
        if let Some(ref explicit) = self.server_name {
            return explicit.clone();
        }
        if address.ip().is_loopback() {
            "localhost".to_owned()
        } else {
            address.ip().to_string()
        }
    }

    /// Resolve the exact `D2RX` [`Profile`] to negotiate over TLS 1.3 for a connection whose
    /// non-proof base profile is `base_native` (`None` = classic 1.14d, `Some(p)` = native D2R).
    /// Fails closed if `--realm-proof-profile` conflicts with the connection's base mode.
    pub fn resolve_wire_profile(&self, base_native: Option<Profile>) -> io::Result<Profile> {
        wire_profile_for_mode(self.profile_mode, base_native)
    }

    /// CLI arguments needed to propagate this proof configuration to a spawned child process.
    pub fn child_cli_args(&self) -> Vec<String> {
        self.source_paths
            .as_ref()
            .map(ResolvedRealmProofPaths::to_cli_args)
            .unwrap_or_default()
    }
}

/// The exact `D2RX` [`Profile`] a realm proof negotiates for `base_native` (`None` = classic 1.14d). Fails closed
/// when an explicit `mode` conflicts with the connection's base.
fn wire_profile_for_mode(mode: Option<RealmProofProfileMode>, base_native: Option<Profile>) -> io::Result<Profile> {
    match (base_native, mode) {
        (None, None | Some(RealmProofProfileMode::Extended114d)) => Ok(Profile::extended_114d_proof()),
        (None, Some(RealmProofProfileMode::D2r)) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "realm-proof profile 'd2r' cannot be used on a classic 1.14d D2GS connection (use --d2r or --realm-proof-profile extended-114d)",
        )),
        (Some(native), None | Some(RealmProofProfileMode::D2r)) => {
            let wire = native.with_realm_proof();
            wire.validate()?;
            Ok(wire)
        }
        (Some(_), Some(RealmProofProfileMode::Extended114d)) => Err(io::Error::new(
            ErrorKind::InvalidInput,
            "realm-proof profile 'extended-114d' conflicts with native --d2r connection (use --realm-proof-profile d2r)",
        )),
    }
}

static ACTIVE_CONFIG: RwLock<Option<Arc<RealmProofClientConfig>>> = RwLock::new(None);
/// Set when `--no-realm-proof` disabled the join exchange, so child processes inherit the opt-out.
static PROOF_DISABLED: AtomicBool = AtomicBool::new(false);
/// Explicit `--cookie-path` / `--machine-guid` / `--volume-serial` overrides from startup args.
static LOGIN_ARGS: RwLock<LoginDeviceArgs> = RwLock::new(LoginDeviceArgs {
    cookie_path: None,
    machine_guid: None,
    volume_serial: None,
});

/// Initialize the process-wide realm-proof configuration from startup CLI flags and environment.
/// Returns `Ok(true)` if the join proof is enabled, `Ok(false)` if stock behavior applies, or `Err`
/// (fail-closed) if configuration is invalid.
pub fn initialize(cli: &RealmProofCliOptions) -> Result<bool, String> {
    if let Some(ref guid) = cli.login.machine_guid {
        validate_machine_guid(guid)?;
    }
    let mut normalized_cli = cli.clone();
    if let Some(ref serial) = cli.login.volume_serial {
        let parsed = parse_volume_serial(serial)?;
        normalized_cli.login.volume_serial = Some(format_volume_serial_hex(parsed));
    }
    PROOF_DISABLED.store(normalized_cli.disabled, Ordering::SeqCst);
    {
        let mut login_guard = LOGIN_ARGS
            .write()
            .map_err(|_| "login device args lock poisoned".to_owned())?;
        *login_guard = normalized_cli.login.clone();
    }
    let env_transport = EnvVar::from_os(ENV_TRANSPORT);
    let env_ca_cert = EnvVar::from_os(ENV_CA_CERT);
    let env_spki_pins = EnvVar::from_os(ENV_SPKI_PINS);
    let env_profile = EnvVar::from_os(ENV_PROFILE);
    let proof_profile_env_invalid = !normalized_cli.disabled
        && normalized_cli.profile_mode.is_none()
        && matches!(env_profile, Some(EnvVar::InvalidUtf8));
    let proof_profile = if normalized_cli.disabled {
        None
    } else {
        normalized_cli.resolve_profile_mode(env_profile.as_ref().and_then(EnvVar::text))?
    };
    // Defer QUIC feature/CA validation until online realm entry so SP/LAN ignores QUIC config.
    quic::stage_pending(PendingQuic {
        cli: normalized_cli.quic.clone(),
        env_transport,
        env_ca_cert,
        env_spki_pins,
        proof_profile,
        proof_profile_env_invalid,
    })?;
    let loaded = RealmProofClientConfig::from_cli_and_env(&normalized_cli)?.map(Arc::new);
    let enabled = loaded.is_some();
    let mut guard = ACTIVE_CONFIG
        .write()
        .map_err(|_| "realm-proof config lock poisoned".to_owned())?;
    *guard = loaded;
    Ok(enabled)
}

/// Return `true` when `--no-realm-proof` disabled the D2GS join proof exchange.
pub fn is_disabled() -> bool {
    PROOF_DISABLED.load(Ordering::SeqCst)
}

/// Return the active process-wide [`RealmProofClientConfig`] for private realm joins (CA-verified),
/// or `None` when no `--realm-proof-ca` is configured or `--no-realm-proof` is set.
pub fn active_config() -> Option<Arc<RealmProofClientConfig>> {
    ACTIVE_CONFIG.read().ok().and_then(|g| g.clone())
}

/// TLS 1.3 certificate verifier used ONLY on the ad-hoc TCP/IP join path.
///
/// Why accepting an ephemeral host certificate without CA validation is safe here (and why private
/// realm joins NEVER use this verifier):
/// - An ad-hoc player-hosted TCP/IP game has no CA; the host generates a fresh ephemeral Ed25519
///   certificate on startup (`EphemeralHostCertFiles`).
/// - The `0xED` format v2 login proof is bound to this TLS 1.3 connection's 32-byte
///   `EXPORTER-Channel-Binding`, and `verify_tls13_signature` still verifies that the peer holds
///   the private key matching the presented certificate for this handshake. An active MITM
///   therefore cannot relay the proof across a second TLS session to another host or realm.
/// - The Battle.net cookie RSA signature, raw `MachineGuid`, and raw volume serial never leave
///   the client; TCP/IP joiners already trust their chosen host with character saves.
/// - Private realm joins (`connect_realm_*`) always go through [`active_config`] and enforce full
///   CA + server-name validation against `--realm-proof-ca`.
#[derive(Debug)]
struct TcpipEphemeralCertVerifier {
    provider: Arc<CryptoProvider>,
}

impl ServerCertVerifier for TcpipEphemeralCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General(
            "TLS 1.2 is not permitted for TCP/IP realm proof".to_owned(),
        ))
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

fn build_tcpip_ephemeral_tls_client_config() -> Result<Arc<ClientConfig>, String> {
    // Reuse the pure-Rust `rustls-pure` CryptoProvider owned by `d2-realm-tls`.
    let seed = EphemeralServerIdentity::generate("localhost")?;
    let base = build_tls_client_config(std::slice::from_ref(&seed.cert_der), &[REALM_PROOF_ALPN])?;
    let provider = Arc::clone(base.crypto_provider());
    let verifier = Arc::new(TcpipEphemeralCertVerifier {
        provider: Arc::clone(&provider),
    });
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|e| format!("TCP/IP TLS 1.3 client version config failed: {e}"))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    cfg.alpn_protocols = vec![REALM_PROOF_ALPN.to_vec()];
    cfg.resumption = rustls::client::Resumption::disabled();
    Ok(Arc::new(cfg))
}

static TCPIP_ADHOC_CONFIG: OnceLock<Result<Arc<RealmProofClientConfig>, String>> = OnceLock::new();

/// Build or return the cached TCP/IP-only [`RealmProofClientConfig`] that accepts an ad-hoc
/// host's ephemeral TLS 1.3 certificate. NEVER used for private realm connections.
pub fn tcpip_adhoc_config() -> Result<Arc<RealmProofClientConfig>, String> {
    TCPIP_ADHOC_CONFIG
        .get_or_init(|| {
            let vm = embedded_vm()
                .ok_or("the embedded ownership verifier image is missing or corrupt")?;
            let tls_client_config = build_tcpip_ephemeral_tls_client_config()?;
            Ok(Arc::new(RealmProofClientConfig {
                vm,
                tls_client_config,
                server_name: Some("localhost".to_owned()),
                profile_mode: None,
                handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
                source_paths: None,
            }))
        })
        .clone()
}

/// Active proof config for the TCP/IP join and probe path ONLY:
/// - returns `None` if `--no-realm-proof` is set;
/// - prefers an explicit `--realm-proof-ca` config (`active_config()`) if configured;
/// - otherwise uses [`tcpip_adhoc_config`] whenever startup prepared a [`PreparedLogin`].
pub fn active_tcpip_config() -> Option<Arc<RealmProofClientConfig>> {
    if is_disabled() {
        return None;
    }
    if let Some(explicit) = active_config() {
        return Some(explicit);
    }
    if prepared_login().is_none() {
        return None;
    }
    match tcpip_adhoc_config() {
        Ok(cfg) => Some(cfg),
        Err(e) => {
            eprintln!("d2r-client: failed to build TCP/IP TLS 1.3 proof config: {e}");
            None
        }
    }
}

fn encode_pem(label: &str, der: &[u8]) -> String {
    const TABLE: &[u8; 64] =
        b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
    for chunk in der.chunks(3) {
        let b0 = chunk[0];
        let b1 = *chunk.get(1).unwrap_or(&0);
        let b2 = *chunk.get(2).unwrap_or(&0);
        b64.push(TABLE[(b0 >> 2) as usize] as char);
        b64.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        if chunk.len() > 1 {
            b64.push(TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char);
        } else {
            b64.push('=');
        }
        if chunk.len() > 2 {
            b64.push(TABLE[(b2 & 0x3f) as usize] as char);
        } else {
            b64.push('=');
        }
    }
    let mut out = String::with_capacity(b64.len() + label.len() * 2 + 64);
    out.push_str("-----BEGIN ");
    out.push_str(label);
    out.push_str("-----\n");
    for line in b64.as_bytes().chunks(64) {
        out.push_str(std::str::from_utf8(line).expect("ASCII base64"));
        out.push('\n');
    }
    out.push_str("-----END ");
    out.push_str(label);
    out.push_str("-----\n");
    out
}

fn wipe_string(s: &mut String) {
    // SAFETY: writing ASCII NUL bytes keeps the buffer valid UTF-8.
    unsafe {
        for byte in s.as_bytes_mut() {
            std::ptr::write_volatile(byte, 0);
        }
    }
    s.clear();
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(path)
    }
}

fn write_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    let mut file = opts.open(path)?;
    file.write_all(bytes)?;
    file.flush()
}

fn cleanup_ephemeral_dir(dir: &Path, cert_path: &Path, key_path: &Path) -> io::Result<()> {
    if let Ok(meta) = fs::metadata(key_path) {
        if let Ok(mut f) = fs::OpenOptions::new().write(true).open(key_path) {
            let zeros = vec![0u8; (meta.len() as usize).min(64 * 1024)];
            let _ = f.write_all(&zeros);
            let _ = f.flush();
        }
    }
    let _ = fs::remove_file(key_path);
    let _ = fs::remove_file(cert_path);
    fs::remove_dir(dir)
}

static EPHEMERAL_CERT_SEQ: AtomicU64 = AtomicU64::new(0);

/// Ephemeral TLS 1.3 certificate and PKCS#8 private key written to private temporary PEM files
/// under the client's own data directory for `d2-server serve-control`. Overwrites the key file
/// and removes both PEM files and their directory on [`Drop`].
#[derive(Debug)]
pub struct EphemeralHostCertFiles {
    dir: PathBuf,
    cert_path: PathBuf,
    key_path: PathBuf,
}

impl PartialEq for EphemeralHostCertFiles {
    fn eq(&self, other: &Self) -> bool {
        self.cert_path == other.cert_path && self.key_path == other.key_path
    }
}

impl Eq for EphemeralHostCertFiles {}

impl EphemeralHostCertFiles {
    /// Generate a fresh self-signed Ed25519 identity and write PEM files under the client's own
    /// data directory (`d2r_ui::options::store::file::settings_dir()`).
    pub fn generate() -> Result<Self, String> {
        let base = d2r_ui::options::store::file::settings_dir()
            .unwrap_or_else(std::env::temp_dir)
            .join("tmp");
        Self::generate_in(&base)
    }

    /// Generate a fresh self-signed Ed25519 identity and write PEM files into a private
    /// subdirectory under `base_dir`.
    pub fn generate_in(base_dir: &Path) -> Result<Self, String> {
        let identity = EphemeralServerIdentity::generate("localhost")?;
        let cert_pem = encode_pem("CERTIFICATE", identity.cert_der.as_ref());
        let mut key_pem = encode_pem("PRIVATE KEY", &identity.key_pkcs8_der);

        fs::create_dir_all(base_dir).map_err(|e| {
            wipe_string(&mut key_pem);
            format!(
                "failed to create TCP/IP TLS temp directory root {}: {e}",
                base_dir.display()
            )
        })?;

        let pid = std::process::id();
        let dir = loop {
            let seq = EPHEMERAL_CERT_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = base_dir.join(format!("tcpip-tls-{pid}-{seq}"));
            match create_private_dir(&candidate) {
                Ok(()) => break candidate,
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    wipe_string(&mut key_pem);
                    return Err(format!(
                        "failed to create private TCP/IP TLS dir {}: {e}",
                        candidate.display()
                    ));
                }
            }
        };

        let cert_path = dir.join("cert.pem");
        let key_path = dir.join("key.pem");
        let write_res = (|| -> io::Result<()> {
            write_private_file(&cert_path, cert_pem.as_bytes())?;
            write_private_file(&key_path, key_pem.as_bytes())?;
            Ok(())
        })();
        wipe_string(&mut key_pem);
        if let Err(e) = write_res {
            let _ = cleanup_ephemeral_dir(&dir, &cert_path, &key_path);
            return Err(format!("failed to write ephemeral TCP/IP TLS PEM files: {e}"));
        }
        Ok(Self {
            dir,
            cert_path,
            key_path,
        })
    }

    pub fn cert_path(&self) -> &Path {
        &self.cert_path
    }

    pub fn key_path(&self) -> &Path {
        &self.key_path
    }
}

impl Drop for EphemeralHostCertFiles {
    fn drop(&mut self) {
        let _ = cleanup_ephemeral_dir(&self.dir, &self.cert_path, &self.key_path);
    }
}

/// The explicit `--cookie-path` / `--machine-guid` / `--volume-serial` overrides of this process.
pub fn login_device_args() -> LoginDeviceArgs {
    LOGIN_ARGS.read().map(|guard| guard.clone()).unwrap_or_default()
}

/// The realm-proof flags a spawned child needs to inherit this process's proof setup, without the login device flags:
/// `--no-realm-proof`, the TCP proof trust, or only the QUIC `--realm-proof-profile`.
pub fn child_proof_args() -> Vec<String> {
    proof_args_with(quic::settings().proof_profile)
}

/// [`child_proof_args`] for a hand-off from offline play, where the QUIC settings are not activated yet: a CLI or
/// environment `--realm-proof-profile` still sits in the staged startup inputs.
pub fn pending_child_proof_args() -> Vec<String> {
    proof_args_with(quic::pending_proof_profile())
}

fn proof_args_with(profile: Option<RealmProofProfileMode>) -> Vec<String> {
    if PROOF_DISABLED.load(Ordering::SeqCst) {
        return vec!["--no-realm-proof".to_owned()];
    }
    if let Some(paths) = active_config().and_then(|cfg| cfg.source_paths.as_ref().map(ResolvedRealmProofPaths::proof_cli_args)) {
        return paths;
    }
    let mut out = Vec::new();
    if let Some(mode) = profile {
        out.push("--realm-proof-profile".to_owned());
        out.push(mode.as_cli_value().to_owned());
    }
    out
}

/// CLI arguments to forward when `d2r-client realm` spawns a child `play` or `attach` process: [`child_proof_args`]
/// followed by the explicit `--cookie-path`, `--machine-guid`, and `--volume-serial` overrides.
pub fn child_process_args() -> Vec<String> {
    let mut out = child_proof_args();
    out.extend(login_device_args().to_cli_args());
    out
}

/// Authenticated TLS 1.3 D2GS stream positioned immediately after `0xED ProofResult::Accepted`.
pub struct AuthenticatedProofStream {
    pub stream: StreamOwned<ClientConnection, TcpStream>,
    pub challenge: ProofChallenge,
    pub channel_binding: [u8; 32],
    pub presentation: ProofPresentation,
    pub wire_profile: Profile,
}

/// Format a server-sent [`ProofResult`] rejection into a clear player-facing message.
pub fn format_proof_rejection(res: &ProofResult) -> String {
    match res.status {
        ProofStatus::Accepted => String::new(),
        ProofStatus::SessionExpired => SESSION_EXPIRED_MESSAGE.to_owned(),
        ProofStatus::EntitlementMissing => {
            if res.detail.is_empty() {
                "Your Battle.net account does not have the required entitlement to join this game."
                    .to_owned()
            } else {
                res.detail.clone()
            }
        }
        ProofStatus::Busy => {
            if res.detail.is_empty() {
                "The server login verifier is busy. Please try joining again shortly.".to_owned()
            } else {
                res.detail.clone()
            }
        }
        ProofStatus::DuplicateIdentity => {
            if res.detail.is_empty() {
                "This Battle.net account already has an active session on this server.".to_owned()
            } else {
                res.detail.clone()
            }
        }
        status => {
            if res.detail.is_empty() {
                format!("realm proof rejected ({status:?})")
            } else {
                format!("realm proof rejected ({status:?}): {}", res.detail)
            }
        }
    }
}

/// Convert a [`ProofNegotiationError`] into a descriptive [`io::Error`].
pub fn proof_negotiation_error_to_io(err: ProofNegotiationError) -> io::Error {
    match err {
        ProofNegotiationError::Rejected(res) => {
            let kind = match res.status {
                ProofStatus::Busy => ErrorKind::WouldBlock,
                ProofStatus::VersionMismatch => ErrorKind::Unsupported,
                _ => ErrorKind::PermissionDenied,
            };
            io::Error::new(kind, format_proof_rejection(&res))
        }
        ProofNegotiationError::Io(io_err) => io_err,
    }
}

/// Connect to `address` over mandatory pure-Rust TLS 1.3 (`ALPN = d2-realm-proof/1`), verify the
/// server certificate, export the 32-byte `EXPORTER-Channel-Binding`, negotiate `D2RX` with
/// `wire_profile` (requiring `CAP_REALM_PROOF`), and complete the `0xED` format v2 realm proof
/// exchange using the [`PreparedLogin`] stored at startup.
pub fn connect_tls_proof(
    address: SocketAddr,
    config: &RealmProofClientConfig,
    wire_profile: Profile,
    timeout: Duration,
) -> Result<AuthenticatedProofStream, ProofNegotiationError> {
    let tls_name = config.resolve_server_name(address);
    let effective_timeout = timeout.max(config.handshake_timeout);
    let ready = prepared_login().ok_or_else(|| {
        ProofNegotiationError::Io(io::Error::new(
            ErrorKind::PermissionDenied,
            "realm proof requires the startup Battle.net login check to run first",
        ))
    })?;
    connect_tls_proof_with_custom_presentation(
        address,
        &tls_name,
        Arc::clone(&config.tls_client_config),
        wire_profile,
        effective_timeout,
        |challenge, channel_binding| quic::prepared_presentation(ready, challenge, channel_binding),
    )
}

/// Low-level TLS 1.3 + `D2RX` + `0xED` proof actions client dialer allowing custom presentation
/// construction (for end-to-end negative testing of replays, swaps, malformed proofs, etc.).
pub fn connect_tls_proof_with_custom_presentation(
    address: SocketAddr,
    tls_server_name: &str,
    tls_client_config: Arc<ClientConfig>,
    wire_profile: Profile,
    timeout: Duration,
    build_presentation: impl FnOnce(
        &ProofChallenge,
        &[u8; 32],
    ) -> Result<ProofPresentation, ProofNegotiationError>,
) -> Result<AuthenticatedProofStream, ProofNegotiationError> {
    if !wire_profile.supports(CAP_REALM_PROOF) {
        return Err(io::Error::new(
            ErrorKind::InvalidInput,
            "realm proof connection requires CAP_REALM_PROOF",
        )
        .into());
    }
    wire_profile.validate()?;

    let mut sock = TcpStream::connect_timeout(&address, timeout)?;
    let _ = sock.set_nodelay(true);
    let _ = sock.set_read_timeout(Some(timeout));
    let _ = sock.set_write_timeout(Some(timeout));

    let sname = server_name(tls_server_name)
        .map_err(|e| io::Error::new(ErrorKind::InvalidInput, e))?;
    let mut conn = ClientConnection::new(tls_client_config, sname)
        .map_err(|e| io::Error::other(format!("TLS 1.3 client init failed: {e}")))?;

    let deadline = Instant::now() + timeout;
    while conn.is_handshaking() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(ErrorKind::TimedOut, "TLS 1.3 handshake timed out").into());
        }
        let (rd, wr) = conn.complete_io(&mut sock)?;
        if rd == 0 && wr == 0 && conn.is_handshaking() {
            return Err(io::Error::new(
                ErrorKind::UnexpectedEof,
                "server closed during TLS 1.3 handshake",
            )
            .into());
        }
    }

    let channel_binding = export_client_channel_binding(&conn)?;
    let mut stream = StreamOwned::new(conn, sock);
    let mut built_presentation: Option<ProofPresentation> = None;
    let challenge = negotiate_client_profile_and_proof(&mut stream, wire_profile, |ch| {
        let pres = build_presentation(ch, &channel_binding)?;
        built_presentation = Some(pres.clone());
        Ok(pres)
    })?;
    let presentation = built_presentation.ok_or_else(|| {
        io::Error::other("realm proof negotiation completed without building presentation")
    })?;

    Ok(AuthenticatedProofStream {
        stream,
        challenge,
        channel_binding,
        presentation,
        wire_profile,
    })
}

/// Spawn a single-use localhost loopback bridge connecting a local [`d2_gs::d2gs::Session`]
/// socket to the already-authenticated remote TLS 1.3 [`AuthenticatedProofStream`].
///
/// When `inner_native_profile` is `Some(profile)`, the bridge completes the local `D2RX` block
/// (without `CAP_REALM_PROOF`) with `Session::connect_*_d2r_with_mods`, then transparently pumps
/// `0xE9..0xEB` + `0xAF` + world traffic over the authenticated TLS 1.3 tunnel.
fn spawn_local_bridge(
    auth: AuthenticatedProofStream,
    inner_native_profile: Option<Profile>,
) -> io::Result<SocketAddr> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let local_addr = listener.local_addr()?;
    listener.set_nonblocking(true)?;

    thread::Builder::new()
        .name("d2r-realm-proof-tunnel".into())
        .spawn(move || {
            run_local_bridge(listener, auth.stream, inner_native_profile);
        })?;

    Ok(local_addr)
}

fn run_local_bridge(
    listener: TcpListener,
    auth_stream: StreamOwned<ClientConnection, TcpStream>,
    inner_native_profile: Option<Profile>,
) {
    let accept_deadline = Instant::now() + Duration::from_secs(10);
    let mut local_sock = loop {
        match listener.accept() {
            Ok((sock, _)) => break sock,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                if Instant::now() >= accept_deadline {
                    return;
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return,
        }
    };
    // Close the listener immediately so only the single local Session can attach.
    drop(listener);

    let _ = local_sock.set_nodelay(true);
    let (mut tls_conn, mut remote_sock) = auth_stream.into_parts();

    if let Some(inner_profile) = inner_native_profile {
        let _ = local_sock.set_nonblocking(false);
        let _ = local_sock.set_read_timeout(Some(Duration::from_secs(10)));
        let _ = local_sock.set_write_timeout(Some(Duration::from_secs(10)));
        let local_d2rx = (|| -> io::Result<()> {
            local_sock.write_all(&inner_profile.hello()?)?;
            local_sock.flush()?;
            let mut select = [0u8; PROFILE_LEN];
            local_sock.read_exact(&mut select)?;
            let (result, accepted) = inner_profile.answer(&select)?;
            local_sock.write_all(&result)?;
            local_sock.flush()?;
            if !accepted {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "local D2R profile mismatch on realm-proof bridge",
                ));
            }
            Ok(())
        })();
        if local_d2rx.is_err() {
            tls_conn.send_close_notify();
            let _ = flush_client_tls(&mut tls_conn, &mut remote_sock);
            let _ = local_sock.shutdown(Shutdown::Both);
            let _ = remote_sock.shutdown(Shutdown::Both);
            return;
        }
    }

    pump_client_tls_bridge(tls_conn, remote_sock, local_sock);
}

fn flush_client_tls(conn: &mut ClientConnection, sock: &mut TcpStream) -> io::Result<()> {
    while conn.wants_write() {
        match conn.write_tls(sock) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => break,
            Err(e) => return Err(e),
        }
    }
    let _ = sock.flush();
    Ok(())
}

fn pump_client_tls_bridge(
    mut tls: ClientConnection,
    mut remote_sock: TcpStream,
    mut local_sock: TcpStream,
) {
    let _ = remote_sock.set_read_timeout(None);
    let _ = remote_sock.set_write_timeout(None);
    let _ = local_sock.set_read_timeout(None);
    let _ = local_sock.set_write_timeout(None);
    if remote_sock.set_nonblocking(true).is_err() || local_sock.set_nonblocking(true).is_err() {
        let _ = remote_sock.shutdown(Shutdown::Both);
        let _ = local_sock.shutdown(Shutdown::Both);
        return;
    }

    let mut to_local: VecDeque<u8> = VecDeque::new();
    let mut remote_eof = false;
    let mut local_eof = false;
    let mut local_write_shutdown = false;
    let mut local_closed_at: Option<Instant> = None;
    let mut buf = [0u8; 8192];

    loop {
        let mut progressed = false;

        // A. Drain any already-decrypted TLS plaintext (including bytes buffered right after the proof result).
        loop {
            match tls.reader().read(&mut buf) {
                Ok(0) => {
                    remote_eof = true;
                    break;
                }
                Ok(n) => {
                    to_local.extend(&buf[..n]);
                    progressed = true;
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                Err(_) => {
                    remote_eof = true;
                    break;
                }
            }
        }

        // B. Read encrypted TLS records from remote server and decrypt into plaintext buffer.
        if !remote_eof && to_local.len() < 64 * 1024 {
            match tls.read_tls(&mut remote_sock) {
                Ok(0) => {
                    remote_eof = true;
                    progressed = true;
                }
                Ok(_) => {
                    progressed = true;
                    match tls.process_new_packets() {
                        Ok(io_state) => {
                            if io_state.peer_has_closed() {
                                remote_eof = true;
                            }
                        }
                        Err(_) => {
                            remote_eof = true;
                        }
                    }
                    loop {
                        match tls.reader().read(&mut buf) {
                            Ok(0) => {
                                remote_eof = true;
                                break;
                            }
                            Ok(n) => {
                                to_local.extend(&buf[..n]);
                            }
                            Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                            Err(_) => {
                                remote_eof = true;
                                break;
                            }
                        }
                    }
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => {
                    remote_eof = true;
                }
            }
        }

        // C. Flush queued remote plaintext to local Session socket.
        while !to_local.is_empty() && !local_write_shutdown {
            let (front, _) = to_local.as_slices();
            match local_sock.write(front) {
                Ok(0) => {
                    local_write_shutdown = true;
                    local_eof = true;
                    break;
                }
                Ok(n) => {
                    to_local.drain(..n);
                    progressed = true;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    break;
                }
                Err(_) => {
                    local_write_shutdown = true;
                    local_eof = true;
                    break;
                }
            }
        }

        if remote_eof && to_local.is_empty() && !local_write_shutdown {
            let _ = local_sock.shutdown(Shutdown::Write);
            local_write_shutdown = true;
        }

        // D. Read plaintext commands from local Session socket and feed into TLS writer.
        if !local_eof {
            match local_sock.read(&mut buf) {
                Ok(0) => {
                    local_eof = true;
                    local_closed_at = Some(Instant::now());
                    tls.send_close_notify();
                    progressed = true;
                }
                Ok(n) => {
                    if tls.writer().write_all(&buf[..n]).is_err() {
                        break;
                    }
                    progressed = true;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {}
                Err(_) => {
                    local_eof = true;
                    local_closed_at = Some(Instant::now());
                    tls.send_close_notify();
                    progressed = true;
                }
            }
        }

        // E. Flush encrypted TLS records to remote server.
        while tls.wants_write() {
            match tls.write_tls(&mut remote_sock) {
                Ok(0) => {
                    remote_eof = true;
                    break;
                }
                Ok(_) => {
                    progressed = true;
                }
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted) => {
                    break;
                }
                Err(_) => {
                    remote_eof = true;
                    break;
                }
            }
        }

        if local_eof && !tls.wants_write() {
            if remote_eof && (to_local.is_empty() || local_write_shutdown) {
                break;
            }
            if local_closed_at.is_some_and(|t| t.elapsed() >= Duration::from_secs(2)) {
                break;
            }
        }
        if remote_eof && to_local.is_empty() && local_write_shutdown && local_eof {
            break;
        }
        if !progressed {
            thread::sleep(Duration::from_millis(1));
        }
    }

    let _ = local_sock.shutdown(Shutdown::Both);
    let _ = remote_sock.shutdown(Shutdown::Both);
}

// ---------------------------------------------------------------------------
// High-level D2GS Session connectors (stock byte-identical when proof is None)
// ---------------------------------------------------------------------------

/// Join a classic 1.14d Private Realm D2GS game, transparently wrapping the connection in
/// TLS 1.3 + `D2RX` (`Profile::extended_114d_proof()`) + `0xED` proof actions when `proof` is `Some`.
pub fn connect_realm_classic(
    address: SocketAddr,
    logon: &GameLogon<'_>,
    timeout: Duration,
    proof: Option<&RealmProofClientConfig>,
) -> io::Result<Session> {
    let Some(cfg) = proof else {
        return Session::connect(address, logon, timeout);
    };
    let wire_profile = cfg.resolve_wire_profile(None)?;
    let auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    let bridge_addr = spawn_local_bridge(auth, None)?;
    Session::connect(bridge_addr, logon, timeout)
}

/// Join a classic 1.14d TCP/IP open D2GS game, wrapping in TLS 1.3 + realm proof when `proof` is `Some`.
pub fn connect_open_classic(
    address: SocketAddr,
    logon: &GameLogon<'_>,
    save: &[u8],
    timeout: Duration,
    proof: Option<&RealmProofClientConfig>,
) -> io::Result<Session> {
    let Some(cfg) = proof else {
        return Session::connect_open(address, logon, save, timeout);
    };
    let wire_profile = cfg.resolve_wire_profile(None)?;
    let auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    let bridge_addr = spawn_local_bridge(auth, None)?;
    Session::connect_open(bridge_addr, logon, save, timeout)
}

/// Join a native D2R Private Realm D2GS game (with optional mod handshake), wrapping in
/// TLS 1.3 + `D2RX` (`profile.with_realm_proof()`) + `0xED` proof actions when `proof` is `Some`.
pub fn connect_realm_d2r_with_mods(
    address: SocketAddr,
    logon: &GameLogon<'_>,
    timeout: Duration,
    profile: Profile,
    installed_mods: &[ClientModEntry],
    proof: Option<&RealmProofClientConfig>,
) -> Result<Session, ModNegotiationError> {
    let Some(cfg) = proof else {
        return Session::connect_realm_d2r_with_mods(address, logon, timeout, profile, installed_mods);
    };
    let wire_profile = cfg.resolve_wire_profile(Some(profile))?;
    let auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    let bridge_addr = spawn_local_bridge(auth, Some(profile))?;
    Session::connect_realm_d2r_with_mods(bridge_addr, logon, timeout, profile, installed_mods)
}

/// Join a native D2R TCP/IP open D2GS game (with optional mod handshake), wrapping in
/// TLS 1.3 + `D2RX` (`profile.with_realm_proof()`) + `0xED` proof actions when `proof` is `Some`.
pub fn connect_open_d2r_with_mods(
    address: SocketAddr,
    logon: &GameLogon<'_>,
    save: &[u8],
    timeout: Duration,
    profile: Profile,
    installed_mods: &[ClientModEntry],
    proof: Option<&RealmProofClientConfig>,
) -> Result<Session, ModNegotiationError> {
    let Some(cfg) = proof else {
        return Session::connect_open_d2r_with_mods(
            address,
            logon,
            save,
            timeout,
            profile,
            installed_mods,
        );
    };
    let wire_profile = cfg.resolve_wire_profile(Some(profile))?;
    let auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    let bridge_addr = spawn_local_bridge(auth, Some(profile))?;
    Session::connect_open_d2r_with_mods(bridge_addr, logon, save, timeout, profile, installed_mods)
}

/// Join a native D2R Private Realm shared-stash D2GS game, wrapping in TLS 1.3 + realm proof
/// when `proof` is `Some`.
pub fn connect_realm_stash_d2r_with_mods(
    address: SocketAddr,
    logon: &GameLogon<'_>,
    timeout: Duration,
    profile: Profile,
    installed_mods: &[ClientModEntry],
    proof: Option<&RealmProofClientConfig>,
) -> Result<Session, ModNegotiationError> {
    let Some(cfg) = proof else {
        return Session::connect_realm_stash_d2r_with_mods(
            address,
            logon,
            timeout,
            profile,
            installed_mods,
        );
    };
    let wire_profile = cfg.resolve_wire_profile(Some(profile))?;
    let auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    let bridge_addr = spawn_local_bridge(auth, Some(profile))?;
    Session::connect_realm_stash_d2r_with_mods(bridge_addr, logon, timeout, profile, installed_mods)
}

/// Join a native D2R TCP/IP shared-stash D2GS game, wrapping in TLS 1.3 + realm proof when
/// `proof` is `Some`.
#[allow(clippy::too_many_arguments)]
pub fn connect_open_stash_d2r_with_mods(
    address: SocketAddr,
    logon: &GameLogon<'_>,
    save: &[u8],
    stash: &[u8],
    generation: u64,
    timeout: Duration,
    profile: Profile,
    installed_mods: &[ClientModEntry],
    proof: Option<&RealmProofClientConfig>,
) -> Result<Session, ModNegotiationError> {
    let Some(cfg) = proof else {
        return Session::connect_open_stash_d2r_with_mods(
            address,
            logon,
            save,
            stash,
            generation,
            timeout,
            profile,
            installed_mods,
        );
    };
    let wire_profile = cfg.resolve_wire_profile(Some(profile))?;
    let auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    let bridge_addr = spawn_local_bridge(auth, Some(profile))?;
    Session::connect_open_stash_d2r_with_mods(
        bridge_addr,
        logon,
        save,
        stash,
        generation,
        timeout,
        profile,
        installed_mods,
    )
}

/// Probe a classic 1.14d TCP/IP host for a `0xAF` greeting, running TLS 1.3 + realm proof first
/// when `proof` is `Some`.
pub fn probe_open_classic(
    address: SocketAddr,
    timeout: Duration,
    proof: Option<&RealmProofClientConfig>,
) -> io::Result<()> {
    let Some(cfg) = proof else {
        return d2_gs::d2gs::probe_open(address, timeout);
    };
    let wire_profile = cfg.resolve_wire_profile(None)?;
    let mut auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    verify_greeting(&mut auth.stream)
}

/// Probe a native D2R TCP/IP host (including `0xE9`–`0xEB` mod negotiation and `0xAF` greeting),
/// running TLS 1.3 + realm proof first when `proof` is `Some`.
pub fn probe_open_d2r_with_mods(
    address: SocketAddr,
    timeout: Duration,
    profile: Profile,
    installed_mods: &[ClientModEntry],
    proof: Option<&RealmProofClientConfig>,
) -> Result<(ModManifest, ModChannelMap), ModNegotiationError> {
    let Some(cfg) = proof else {
        return crate::wire::mod_protocol::probe_open_d2r_with_mods(
            address,
            timeout,
            profile,
            installed_mods,
        );
    };
    let wire_profile = cfg.resolve_wire_profile(Some(profile))?;
    let mut auth = connect_tls_proof(address, cfg, wire_profile, timeout)
        .map_err(proof_negotiation_error_to_io)?;
    let (manifest, channels) = if profile.supports(CAP_MOD_PROTOCOL) {
        let manifest = ModManifest::read_from(&mut auth.stream)?;
        let matching_mods = installed_mods
            .iter()
            .filter(|m| manifest.mods.iter().any(|s| s.mod_id == m.mod_id))
            .cloned()
            .collect();
        let handshake = ModHandshake {
            mods: matching_mods,
            refusal_reason: None,
        };
        auth.stream.write_all(&handshake.encode()?)?;
        auth.stream.flush()?;
        let outcome = ModReject::read_from(&mut auth.stream)?;
        if !outcome.accepted {
            return Err(ModNegotiationError::Rejected(outcome));
        }
        let channels = crate::wire::mod_protocol::build_channel_map(&manifest)
            .map_err(|e| ModNegotiationError::Io(io::Error::new(ErrorKind::InvalidData, e.to_string())))?;
        (manifest, channels)
    } else {
        (ModManifest::default(), ModChannelMap::new())
    };
    verify_greeting(&mut auth.stream)?;
    Ok((manifest, channels))
}

fn verify_greeting(stream: &mut impl Read) -> io::Result<()> {
    let mut first = [0u8; 1];
    stream.read_exact(&mut first)?;
    match first[0] {
        0xAF => stream.read_exact(&mut first).map(|_| ()),
        0xB0 => Err(io::Error::new(
            ErrorKind::ConnectionRefused,
            "D2GS probe: the server ended the connection",
        )),
        op => Err(io::Error::new(
            ErrorKind::InvalidData,
            format!("D2GS probe: first message 0x{op:02x}, not the greeting"),
        )),
    }
}

// ---------------------------------------------------------------------------
// Pure-Rust self-contained demo (`d2r-client realm-proof-demo`)
// ---------------------------------------------------------------------------

/// Self-contained pure-Rust demonstration of the realm proof transport.
///
/// Loads the embedded `bnet-crypt-vm` image, stands up a loopback TLS 1.3 session with an ephemeral
/// self-signed Ed25519 identity, and confirms both ends export the identical 32-byte channel
/// binding (the value the proof is bound to). Touches zero game files and zero Battle.net
/// credentials; producing a real proof requires a genuine signed cookie via the startup gate.
pub fn run_demo() -> Result<(), Box<dyn std::error::Error>> {
    println!(
        "d2r-client realm-proof-demo (100% pure Rust: bnet-crypt-vm + TLS 1.3 rustls-pure, no credentials)"
    );

    let vm_present = embedded_vm().is_some();
    println!("embedded bnet-crypt-vm image: {}", if vm_present { "loaded" } else { "MISSING" });
    if !vm_present {
        return Err("embedded bnet-crypt-vm image is missing or corrupt".into());
    }

    let identity = EphemeralServerIdentity::generate("localhost")?;
    let server_cfg =
        build_tls_server_config(vec![identity.cert_der.clone()], identity.private_key_der())?;
    let client_cfg = build_tls_client_config(std::slice::from_ref(&identity.cert_der), &[REALM_PROOF_ALPN])?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let addr = listener.local_addr()?;
    let server = thread::spawn(move || -> io::Result<[u8; 32]> {
        let (mut sock, _) = listener.accept()?;
        let mut conn = ServerConnection::new(server_cfg)
            .map_err(|e| io::Error::other(format!("server TLS init: {e}")))?;
        while conn.is_handshaking() {
            conn.complete_io(&mut sock)?;
        }
        export_server_channel_binding(&conn)
    });

    let mut sock = TcpStream::connect(addr)?;
    let mut conn = ClientConnection::new(client_cfg, server_name("localhost").map_err(io::Error::other)?)
        .map_err(|e| io::Error::other(format!("client TLS init: {e}")))?;
    while conn.is_handshaking() {
        conn.complete_io(&mut sock)?;
    }
    let client_binding = export_client_channel_binding(&conn)?;
    let _ = StreamOwned::new(conn, sock);
    let server_binding = server.join().map_err(|_| "server thread panicked")??;

    if client_binding != server_binding {
        return Err("channel bindings did not match".into());
    }
    println!(
        "TLS 1.3 established, ALPN = d2-realm-proof/1, matching 32-byte channel binding: {}",
        hex32(&client_binding)
    );
    println!("the realm proof binds the VM credential proof to this exact per-connection value.");
    Ok(())
}

fn hex32(bytes: &[u8; 32]) -> String {
    let mut s = String::with_capacity(64);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2r::{
        MACHINE_HASH_SIZE, MAX_TOKEN_LEN, PROOF_SIZE, ProofChallenge, ProofPresentation,
        ProofResult, ProofStatus,
    };
    use std::path::Path;

    const SAMPLE_GUID: &str = "01234567-89ab-cdef-0123-456789abcdef";
    const SAMPLE_SERIAL: &str = "9A2EC938";
    const SAMPLE_SERIAL_U32: u32 = 0x9A2E_C938;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn validates_machine_guid_and_volume_serial_hex() {
        // Valid GUIDs: lowercase and uppercase hex, exact 36-char hyphenated layout.
        assert!(validate_machine_guid(SAMPLE_GUID).is_ok());
        assert!(validate_machine_guid("01234567-89AB-CDEF-0123-456789ABCDEF").is_ok());
        // Invalid GUIDs: braces, whitespace, short/long, wrong hyphen slots, non-hex.
        for bad in [
            "",
            "{01234567-89ab-cdef-0123-456789abcdef}",
            " 01234567-89ab-cdef-0123-456789abcdef",
            "01234567-89ab-cdef-0123-456789abcdef ",
            "0123456789abcdef0123456789abcdef",
            "01234567-89ab-cdef-0123-456789abcde",
            "01234567-89ab-cdef-0123-456789abcdef0",
            "01234567_89ab-cdef-0123-456789abcdef",
            "01234567-89ab-cdef-0123-456789abcdeg",
        ] {
            assert!(validate_machine_guid(bad).is_err(), "expected GUID rejection: {bad:?}");
        }

        // Valid serials: 8 hex digits (case-insensitive), optional hyphen after 4th digit,
        // optional 0x/0X prefix on either form.
        for (input, expected_u32, expected_hex, expected_dec) in [
            ("9A2EC938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("9a2ec938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("9A2E-C938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("9a2e-c938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("0x9A2EC938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("0X9A2EC938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("0x9A2E-C938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("0X9a2e-c938", SAMPLE_SERIAL_U32, "9A2EC938", "2586757432"),
            ("00000000", 0, "00000000", "0"),
            ("0000-0000", 0, "00000000", "0"),
            ("0000002a", 42, "0000002A", "42"),
            ("FFFFFFFF", u32::MAX, "FFFFFFFF", "4294967295"),
            ("0xffff-ffff", u32::MAX, "FFFFFFFF", "4294967295"),
        ] {
            let parsed = parse_volume_serial(input)
                .unwrap_or_else(|e| panic!("expected serial ok for {input:?}, got {e}"));
            assert_eq!(parsed, expected_u32, "u32 mismatch for {input:?}");
            assert_eq!(format_volume_serial_hex(parsed), expected_hex, "hex mismatch for {input:?}");
            assert_eq!(parsed.to_string(), expected_dec, "decimal mismatch for {input:?}");
            assert!(validate_volume_serial(input).is_ok(), "expected validate ok: {input:?}");
        }

        // Invalid serials: empty, short/long, 10-digit decimal, whitespace, signs, non-hex,
        // misplaced/extra hyphens, bare or repeated prefixes.
        for bad in [
            "",
            "0",
            "0123",
            "0x",
            "0X",
            "9A2EC93",
            "9A2EC9380",
            "0x9A2EC93",
            "0x9A2EC9380",
            "2586721080",
            "2586757432",
            "4294967295",
            "4294967296",
            " 9A2EC938",
            "9A2EC938 ",
            " 9A2E-C938",
            "9A2E-C938 ",
            "9A2E C938",
            "+9A2EC938",
            "-9A2EC938",
            "+0x9A2EC938",
            "-0x9A2EC938",
            "0x+9A2EC938",
            "0x-9A2EC938",
            "9A2EC93G",
            "9A2E-C93Z",
            "9A2E_C938",
            "9A2-EC938",
            "9A2EC-938",
            "9A2EC938-",
            "9A2E--C938",
            "9A-2E-C938",
            "0x0x9A2EC938",
        ] {
            let err = parse_volume_serial(bad).expect_err(&format!("expected serial rejection: {bad:?}"));
            assert!(
                err.contains("8-digit hex volume serial") && err.contains("XXXX-XXXX"),
                "error should name expected hex format: {err}"
            );
            assert!(validate_volume_serial(bad).is_err(), "expected serial rejection: {bad:?}");
        }
    }

    #[test]
    fn parses_space_and_equals_realm_proof_and_device_flags() {
        let mut argv = args(&[
            "play",
            "--realm-proof-ca",
            "ca.pem",
            "--realm-proof-server-name=realm.example",
            "--realm-proof-profile",
            "extended-114d",
            "--cookie-path",
            "/synthetic/cookie.bin",
            "--machine-guid",
            SAMPLE_GUID,
            "--volume-serial=0x9a2e-c938",
        ]);
        let opts = take_startup_flags(&mut argv).unwrap();
        assert_eq!(opts.ca_path.as_deref(), Some(Path::new("ca.pem")));
        assert_eq!(opts.server_name.as_deref(), Some("realm.example"));
        assert_eq!(opts.profile_mode, Some(RealmProofProfileMode::Extended114d));
        assert_eq!(opts.login.cookie_path.as_deref(), Some(Path::new("/synthetic/cookie.bin")));
        assert_eq!(opts.login.machine_guid.as_deref(), Some(SAMPLE_GUID));
        assert_eq!(opts.login.volume_serial.as_deref(), Some(SAMPLE_SERIAL));
        assert!(!opts.disabled);
        assert_eq!(argv, vec!["play".to_owned()]);
    }

    #[test]
    fn no_realm_proof_flag_sets_disabled_and_is_consumed() {
        let mut argv = args(&["realm", "--no-realm-proof"]);
        let opts = take_startup_flags(&mut argv).unwrap();
        assert!(opts.disabled);
        assert!(!opts.is_empty());
        assert_eq!(argv, vec!["realm".to_owned()]);
    }

    #[test]
    fn empty_and_invalid_flag_values_fail_closed() {
        assert!(take_startup_flags(&mut args(&["--realm-proof-ca"])).is_err());
        assert!(take_startup_flags(&mut args(&["--realm-proof-ca", "   "])).is_err());
        assert!(take_startup_flags(&mut args(&["--realm-proof-profile", "bogus"])).is_err());
        assert!(take_startup_flags(&mut args(&["--machine-guid"])).is_err());
        assert!(take_startup_flags(&mut args(&["--machine-guid", "{01234567-89ab-cdef-0123-456789abcdef}"])).is_err());
        assert!(take_startup_flags(&mut args(&["--volume-serial"])).is_err());
        assert!(take_startup_flags(&mut args(&["--volume-serial", "0123"])).is_err());
        assert!(take_startup_flags(&mut args(&["--volume-serial=2586757432"])).is_err());
        assert!(take_startup_flags(&mut args(&["--volume-serial=9A2-EC938"])).is_err());
        assert!(take_startup_flags(&mut args(&["--cookie-path", "   "])).is_err());
    }

    #[test]
    fn resolve_paths_requires_ca_when_any_proof_option_present_but_allows_login_overrides_alone() {
        // Nothing configured: connection stays stock.
        let none = RealmProofCliOptions::default();
        assert_eq!(none.resolve_paths_with(None, None, None).unwrap(), None);

        // Login device overrides alone do not enable TLS realm proof and do not require a CA.
        let login_only = RealmProofCliOptions {
            login: LoginDeviceArgs {
                cookie_path: Some(PathBuf::from("/synthetic/cookie.bin")),
                machine_guid: Some(SAMPLE_GUID.to_owned()),
                volume_serial: Some(SAMPLE_SERIAL.to_owned()),
            },
            ..Default::default()
        };
        assert_eq!(login_only.resolve_paths_with(None, None, None).unwrap(), None);

        // Server name without a CA cannot authenticate the realm: fail closed.
        let sn_only = RealmProofCliOptions {
            server_name: Some("realm.example".to_owned()),
            ..Default::default()
        };
        assert!(sn_only.resolve_paths_with(None, None, None).is_err());

        // CA present: resolves and carries login overrides forward.
        let with_ca = RealmProofCliOptions {
            ca_path: Some(PathBuf::from("ca.pem")),
            login: login_only.login.clone(),
            ..Default::default()
        };
        let resolved = with_ca.resolve_paths_with(None, None, None).unwrap().unwrap();
        assert_eq!(resolved.ca_path, PathBuf::from("ca.pem"));
        assert_eq!(resolved.login, login_only.login);
    }

    #[test]
    fn disabled_config_is_never_active() {
        let disabled = RealmProofCliOptions {
            ca_path: Some(PathBuf::from("ca.pem")),
            disabled: true,
            ..Default::default()
        };
        assert!(RealmProofClientConfig::from_cli_and_env(&disabled).unwrap().is_none());
    }

    #[test]
    fn to_cli_args_and_child_propagation_roundtrip_through_take_startup_flags() {
        let login = LoginDeviceArgs {
            cookie_path: Some(PathBuf::from("/synthetic/cookie.bin")),
            machine_guid: Some(SAMPLE_GUID.to_owned()),
            volume_serial: Some(SAMPLE_SERIAL.to_owned()),
        };
        let resolved = ResolvedRealmProofPaths {
            ca_path: PathBuf::from("ca.pem"),
            server_name: Some("realm.example".to_owned()),
            profile_mode: Some(RealmProofProfileMode::D2r),
            login: login.clone(),
        };
        let mut forwarded = resolved.to_cli_args();
        let parsed = take_startup_flags(&mut forwarded).unwrap();
        assert_eq!(parsed.ca_path.as_deref(), Some(Path::new("ca.pem")));
        assert_eq!(parsed.server_name.as_deref(), Some("realm.example"));
        assert_eq!(parsed.profile_mode, Some(RealmProofProfileMode::D2r));
        assert_eq!(parsed.login, login);
        assert!(forwarded.is_empty());

        // LoginDeviceArgs alone (e.g. without --realm-proof-ca or with --no-realm-proof) round-trips too.
        let mut login_only = login.to_cli_args();
        let parsed_login = take_startup_flags(&mut login_only).unwrap();
        assert_eq!(parsed_login.login, login);
        assert!(login_only.is_empty());

        // Non-canonical accepted inputs normalize to 8-digit uppercase hex without hyphen on forwarding.
        for raw in ["9a2ec938", "9A2E-C938", "0x9a2ec938", "0x9a2e-c938"] {
            let raw_login = LoginDeviceArgs {
                volume_serial: Some(raw.to_owned()),
                ..Default::default()
            };
            let mut forwarded = raw_login.to_cli_args();
            assert_eq!(forwarded, vec!["--volume-serial".to_owned(), SAMPLE_SERIAL.to_owned()]);
            let parsed = take_startup_flags(&mut forwarded).unwrap();
            assert_eq!(parsed.login.volume_serial.as_deref(), Some(SAMPLE_SERIAL));
            assert!(forwarded.is_empty());
        }
    }

    #[test]
    fn v2_presentation_roundtrips_for_token_lengths_one_typical_and_max() {
        let machine_hash: [u8; MACHINE_HASH_SIZE] = [
            0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x10, 0x20,
            0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xA0, 0xB0, 0xC0,
        ];
        for token_len in [1usize, 180, MAX_TOKEN_LEN] {
            let token: Vec<u8> = (0..token_len).map(|i| (i as u8).wrapping_mul(37)).collect();
            let pres = ProofPresentation::new(vec![0xAB; PROOF_SIZE], token, machine_hash);
            let wire = pres.encode().unwrap();
            assert_eq!(ProofPresentation::decode(&wire).unwrap(), pres);
            // read_from consumes the exact frame without over-reading trailing bytes.
            let mut framed = wire.clone();
            framed.extend_from_slice(&[0xAF, 0x01]);
            let mut cur = io::Cursor::new(framed);
            assert_eq!(ProofPresentation::read_from(&mut cur).unwrap(), pres);
            assert_eq!(cur.position() as usize, wire.len());
        }
        // Invalid proof/token lengths fail closed.
        assert!(ProofPresentation::new(vec![0u8; PROOF_SIZE - 1], vec![1], machine_hash).encode().is_err());
        assert!(ProofPresentation::new(vec![0u8; PROOF_SIZE], Vec::new(), machine_hash).encode().is_err());
        assert!(ProofPresentation::new(vec![0u8; PROOF_SIZE], vec![1u8; MAX_TOKEN_LEN + 1], machine_hash).encode().is_err());

        // Challenge has no audience field in v2.
        let challenge = ProofChallenge::new(60, [7u8; 32]);
        assert_eq!(ProofChallenge::decode(&challenge.encode().unwrap()).unwrap(), challenge);

        let rejected = ProofResult::rejected(ProofStatus::InvalidProof, "bad proof");
        assert!(!rejected.is_accepted());
        assert_eq!(ProofResult::decode(&rejected.encode().unwrap()).unwrap(), rejected);
    }

    #[test]
    fn proof_rejection_formatting_maps_expiry_entitlement_busy_and_duplicate() {
        let expired = ProofResult::rejected(ProofStatus::SessionExpired, "ignored");
        assert_eq!(format_proof_rejection(&expired), SESSION_EXPIRED_MESSAGE);
        let io_exp = proof_negotiation_error_to_io(ProofNegotiationError::Rejected(expired));
        assert_eq!(io_exp.kind(), ErrorKind::PermissionDenied);
        assert_eq!(io_exp.to_string(), SESSION_EXPIRED_MESSAGE);

        let missing = ProofResult::rejected(ProofStatus::EntitlementMissing, "");
        assert!(format_proof_rejection(&missing).contains("entitlement"));

        let busy = ProofResult::rejected(ProofStatus::Busy, "");
        let io_busy = proof_negotiation_error_to_io(ProofNegotiationError::Rejected(busy));
        assert_eq!(io_busy.kind(), ErrorKind::WouldBlock);
        assert!(io_busy.to_string().contains("busy"));

        let dup = ProofResult::rejected(ProofStatus::DuplicateIdentity, "");
        assert!(format_proof_rejection(&dup).contains("active session"));
    }

    #[test]
    fn ephemeral_host_cert_files_roundtrip_with_d2_realm_tls_and_delete_on_drop() {
        let root = std::env::temp_dir().join(format!("d2r-ephemeral-cert-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let files = EphemeralHostCertFiles::generate_in(&root).expect("ephemeral PEM generation");
        let cert_path = files.cert_path().to_path_buf();
        let key_path = files.key_path().to_path_buf();
        let dir_path = cert_path.parent().unwrap().to_path_buf();
        assert!(cert_path.is_file() && key_path.is_file());

        // Must load cleanly with the exact PEM loaders used by `d2-server serve-control`.
        let certs = load_pem_certs(&cert_path).expect("d2_realm_tls::load_pem_certs");
        let key = d2_realm_tls::load_pem_private_key(&key_path)
            .expect("d2_realm_tls::load_pem_private_key");
        let _server_cfg = build_tls_server_config(certs, key).expect("build_tls_server_config");

        drop(files);
        assert!(!cert_path.exists(), "cert.pem must be deleted on drop");
        assert!(!key_path.exists(), "key.pem must be deleted on drop");
        assert!(!dir_path.exists(), "ephemeral dir must be deleted on drop");
        let _ = fs::remove_dir(&root);
    }

    #[test]
    fn tcpip_adhoc_tls_verifier_matches_channel_binding_and_never_affects_realm_config() {
        use d2_gs::d2r::negotiate_server_profile_and_proof;

        // Ad-hoc TCP/IP config must never leak into the realm `active_config()`.
        assert!(active_config().is_none());

        let root = std::env::temp_dir().join(format!("d2r-tcpip-adhoc-tls-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let files = EphemeralHostCertFiles::generate_in(&root).unwrap();
        let certs = load_pem_certs(files.cert_path()).unwrap();
        let key = d2_realm_tls::load_pem_private_key(files.key_path()).unwrap();
        let server_cfg = build_tls_server_config(certs, key).unwrap();

        let client_cfg = tcpip_adhoc_config().expect("tcpip_adhoc_config");
        assert!(active_config().is_none(), "realm active_config must stay CA-gated");

        let wire_profile = Profile::extended_114d_proof();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();

        // Case 1: ad-hoc TLS 1.3 handshake + matching EXPORTER-Channel-Binding + EntitlementMissing wire refusal.
        let server = thread::spawn(move || -> io::Result<[u8; 32]> {
            let (mut sock, _) = listener.accept()?;
            let mut conn = ServerConnection::new(server_cfg)
                .map_err(|e| io::Error::other(format!("server TLS init: {e}")))?;
            while conn.is_handshaking() {
                conn.complete_io(&mut sock)?;
            }
            let exporter = export_server_channel_binding(&conn)?;
            let mut stream = StreamOwned::new(conn, sock);
            let challenge = ProofChallenge::new(30, [0x44u8; 32]);
            let _ = negotiate_server_profile_and_proof(&mut stream, wire_profile, &challenge, |_pres| {
                ProofResult::rejected(
                    ProofStatus::EntitlementMissing,
                    "Reign of the Warlock entitlement (ROTW_DLC) is required",
                )
            });
            Ok(exporter)
        });

        let mut client_binding = [0u8; 32];
        let res = connect_tls_proof_with_custom_presentation(
            addr,
            "localhost",
            Arc::clone(&client_cfg.tls_client_config),
            wire_profile,
            Duration::from_secs(5),
            |_challenge, cb| {
                client_binding = *cb;
                Ok(ProofPresentation::new(
                    vec![0xAB; PROOF_SIZE],
                    vec![0xCD; 64],
                    [0x12; MACHINE_HASH_SIZE],
                ))
            },
        );
        match res {
            Err(ProofNegotiationError::Rejected(r)) => {
                assert_eq!(r.status, ProofStatus::EntitlementMissing);
            }
            Err(other) => panic!("expected EntitlementMissing over ad-hoc TLS, got {other:?}"),
            Ok(_) => panic!("expected EntitlementMissing over ad-hoc TLS, got Ok"),
        }
        let server_binding = server.join().unwrap().unwrap();
        assert_eq!(
            client_binding, server_binding,
            "ad-hoc TCP/IP TLS 1.3 channel binding must match host exporter exactly"
        );
        drop(files);
        let _ = fs::remove_dir(&root);
    }

    #[test]
    fn loopback_tls_demo_matches_channel_binding() {
        run_demo().expect("pure-Rust TLS 1.3 realm proof demo must succeed");
    }
}
