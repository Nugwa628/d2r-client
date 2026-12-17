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
//! - **Credential proof via the embedded VM:** the join presentation is produced by
//!   `bnet-crypt-vm`'s `prove_cookie`, run over the player's own Battle.net ClientSdk cookie (the
//!   same file the startup gate in [`crate::cookie_check`] verified). The issuer key lives only
//!   inside the opaque VM image; the live session token is read into memory only for the VM's
//!   internal computation and the buffer is wiped immediately after. Only the server's 32-byte
//!   single-use `nonce` (S->C) and the fixed-size VM proof blob (C->S) ever cross the wire — never
//!   the token, the signature, the channel binding, or the audience.
//! - **On by default, fail-closed, trust-gated:**
//!   - The join proof runs automatically wherever a trusted realm TLS CA is configured
//!     (`--realm-proof-ca` / `D2R_REALM_PROOF_CA`); `--no-realm-proof` disables ONLY the join
//!     exchange (the startup ownership gate always runs regardless).
//!   - Without a configured trust anchor there is nothing to authenticate the realm against, so the
//!     connection stays stock (no proof bytes) rather than failing.
//!   - Enabled connections require TLS 1.3 (`ALPN = "d2-realm-proof/1"`, session resumption
//!     disabled), export the 32-byte RFC 5705/8446 `EXPORTER-Channel-Binding` value, negotiate
//!     `D2RX` with `CAP_REALM_PROOF` (exact profile match, zero downgrade), answer the `0xED`
//!     Challenge action with the `0xED` Presentation action (the 4125-byte VM proof), require the
//!     `0xED` Result action to be `Accepted`, and proceed to `0xAF` (or `0xE9..0xEB` + `0xAF` for
//!     modded native profiles) on that same TLS 1.3 stream.
//!   - Any mismatch or failure closes immediately with zero cleartext or capability fallback.

use std::collections::VecDeque;
use std::fs;
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use bnet_crypt_vm::Vm;
use d2_gs::d2gs::{GameLogon, Session};
use d2_gs::d2r::{
    CAP_MOD_PROTOCOL, CAP_REALM_PROOF, ClientModEntry, ModHandshake, ModManifest,
    ModNegotiationError, ModReject, PROFILE_LEN, Profile, ProofChallenge, ProofNegotiationError,
    ProofPresentation, REALM_PROOF_ALPN, negotiate_client_profile_and_proof,
};
use d2_mod::ModChannelMap;
use d2_realm_tls::{
    EphemeralServerIdentity, build_tls_client_config, build_tls_server_config,
    export_client_channel_binding, export_server_channel_binding, load_pem_certs, server_name,
};
use rustls::{ClientConfig, ClientConnection, ServerConnection, StreamOwned};
use rustls_pki_types::CertificateDer;

/// Environment variable supplying the trusted realm TLS CA PEM path (`--realm-proof-ca`).
pub const ENV_CA: &str = "D2R_REALM_PROOF_CA";
/// Environment variable supplying the TLS server name / SAN (`--realm-proof-server-name`).
pub const ENV_SERVER_NAME: &str = "D2R_REALM_PROOF_SERVER_NAME";
/// Environment variable supplying the proof profile mode (`--realm-proof-profile`).
pub const ENV_PROFILE: &str = "D2R_REALM_PROOF_PROFILE";

/// Default handshake timeout for TLS 1.3 + `D2RX` + `0xED` realm proof negotiation.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// The largest cookie file the realm proof reader will load (matches the startup gate cap).
const MAX_COOKIE_BYTES: u64 = 64 * 1024;

/// The cookie path the startup ownership gate resolved and accepted. The bin crate's startup gate
/// stores it here after a successful verification so the realm proof join reads the same credential
/// (honouring `--cookie-path`) without re-parsing startup flags or reaching back into the gate.
static VERIFIED_COOKIE_PATH: OnceLock<PathBuf> = OnceLock::new();

/// Record the cookie path the startup gate verified this run. Called once by the bin crate's
/// `cookie_check` gate after the embedded VM accepts the cookie; later calls are ignored.
pub fn set_verified_cookie_path(path: PathBuf) {
    let _ = VERIFIED_COOKIE_PATH.set(path);
}

/// The cookie path the startup gate verified this run, or `None` before the gate has succeeded.
fn verified_cookie_path() -> Option<PathBuf> {
    VERIFIED_COOKIE_PATH.get().cloned()
}

/// Read the cookie credential bytes for the realm proof presentation under the same regular-file
/// and size constraints the startup gate enforces. The caller wipes the buffer after the VM runs.
fn read_cookie_bytes(path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::metadata(path).map_err(|err| {
        format!("the Battle.net cookie at `{}` could not be read ({err})", path.display())
    })?;
    if !meta.is_file() {
        return Err(format!("the cookie path `{}` is not a regular file", path.display()));
    }
    if meta.len() > MAX_COOKIE_BYTES {
        return Err(format!(
            "the cookie file `{}` is {} bytes, too large to be a Battle.net cookie",
            path.display(),
            meta.len()
        ));
    }
    fs::read(path)
        .map_err(|err| format!("the cookie file `{}` could not be read ({err})", path.display()))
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
}

impl RealmProofCliOptions {
    pub fn is_empty(&self) -> bool {
        self.ca_path.is_none()
            && self.server_name.is_none()
            && self.profile_mode.is_none()
            && !self.disabled
    }

    /// Merge CLI options with explicit environment values (CLI takes precedence over env).
    /// Returns `Ok(None)` when no realm-proof trust is configured (connection stays stock).
    pub fn resolve_paths_with(
        &self,
        env_ca: Option<&str>,
        env_server_name: Option<&str>,
        env_profile: Option<&str>,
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

        let profile_mode = match (self.profile_mode, env_profile) {
            (Some(mode), _) => Some(mode),
            (None, Some(raw)) => Some(RealmProofProfileMode::parse(raw)?),
            (None, None) => None,
        };

        if ca_path.is_none() && server_name_val.is_none() && profile_mode.is_none() {
            return Ok(None);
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
        }))
    }
}

/// Validated trust path and options for loading a [`RealmProofClientConfig`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedRealmProofPaths {
    pub ca_path: PathBuf,
    pub server_name: Option<String>,
    pub profile_mode: Option<RealmProofProfileMode>,
}

impl ResolvedRealmProofPaths {
    /// Format as CLI arguments for child game processes launched by `d2r-client realm`.
    pub fn to_cli_args(&self) -> Vec<String> {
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

/// Extracts `--no-realm-proof`, `--realm-proof-ca`, `--realm-proof-server-name`, and
/// `--realm-proof-profile` from startup arguments without disturbing other flags (such as
/// `--realm-proof-test-profile`).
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
        if let Some((flag, val)) = take_value_flag(args, i, &current)? {
            match flag {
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
    ];
    for &flag in FLAGS {
        if current == flag {
            if index + 1 >= args.len() {
                return Err(format!("{flag} requires a value"));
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
    /// Embedded `bnet-crypt-vm` program that turns the cookie credential into a channel-bound proof.
    pub vm: Arc<Vm>,
    pub tls_client_config: Arc<ClientConfig>,
    pub server_name: Option<String>,
    pub profile_mode: Option<RealmProofProfileMode>,
    pub handshake_timeout: Duration,
    source_paths: Option<ResolvedRealmProofPaths>,
}

impl RealmProofClientConfig {
    /// Construct a client configuration from trusted realm TLS root certificates, loading the
    /// embedded `bnet-crypt-vm` image.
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
        let vm = Vm::embedded()
            .ok_or("the embedded ownership verifier image is missing or corrupt")?;
        let tls_client_config = build_tls_client_config(trusted_roots, &[REALM_PROOF_ALPN])?;
        Ok(Self {
            vm: Arc::new(vm),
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
        let env_profile = std::env::var(ENV_PROFILE).ok();
        let Some(resolved) =
            cli.resolve_paths_with(env_ca.as_deref(), env_sn.as_deref(), env_profile.as_deref())?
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
        match (base_native, self.profile_mode) {
            (None, None | Some(RealmProofProfileMode::Extended114d)) => {
                Ok(Profile::extended_114d_proof())
            }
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

    /// CLI arguments needed to propagate this proof configuration to a spawned child process.
    pub fn child_cli_args(&self) -> Vec<String> {
        self.source_paths
            .as_ref()
            .map(ResolvedRealmProofPaths::to_cli_args)
            .unwrap_or_default()
    }
}

static ACTIVE_CONFIG: RwLock<Option<Arc<RealmProofClientConfig>>> = RwLock::new(None);
/// Set when `--no-realm-proof` disabled the join exchange, so child processes inherit the opt-out.
static PROOF_DISABLED: AtomicBool = AtomicBool::new(false);

/// Initialize the process-wide realm-proof configuration from startup CLI flags and environment.
/// Returns `Ok(true)` if the join proof is enabled, `Ok(false)` if stock behavior applies, or `Err`
/// (fail-closed) if configuration is invalid.
pub fn initialize(cli: &RealmProofCliOptions) -> Result<bool, String> {
    PROOF_DISABLED.store(cli.disabled, Ordering::SeqCst);
    let loaded = RealmProofClientConfig::from_cli_and_env(cli)?.map(Arc::new);
    let enabled = loaded.is_some();
    let mut guard = ACTIVE_CONFIG
        .write()
        .map_err(|_| "realm-proof config lock poisoned".to_owned())?;
    *guard = loaded;
    Ok(enabled)
}

/// Return the active process-wide [`RealmProofClientConfig`], or `None` when not opted in.
pub fn active_config() -> Option<Arc<RealmProofClientConfig>> {
    ACTIVE_CONFIG.read().ok().and_then(|g| g.clone())
}

/// CLI arguments to forward when `d2r-client realm` spawns a child `play` or `attach` process.
pub fn child_process_args() -> Vec<String> {
    if PROOF_DISABLED.load(Ordering::SeqCst) {
        return vec!["--no-realm-proof".to_owned()];
    }
    active_config()
        .map(|cfg| cfg.child_cli_args())
        .unwrap_or_default()
}

/// Authenticated TLS 1.3 D2GS stream positioned immediately after `0xED ProofResult::Accepted`.
pub struct AuthenticatedProofStream {
    pub stream: StreamOwned<ClientConnection, TcpStream>,
    pub challenge: ProofChallenge,
    pub channel_binding: [u8; 32],
    pub presentation: ProofPresentation,
    pub wire_profile: Profile,
}

/// Convert a [`ProofNegotiationError`] into a descriptive [`io::Error`].
pub fn proof_negotiation_error_to_io(err: ProofNegotiationError) -> io::Error {
    match err {
        ProofNegotiationError::Rejected(res) => {
            let msg = if res.detail.is_empty() {
                format!("realm proof rejected ({:?})", res.status)
            } else {
                format!("realm proof rejected ({:?}): {}", res.status, res.detail)
            };
            io::Error::new(ErrorKind::PermissionDenied, msg)
        }
        ProofNegotiationError::Io(io_err) => io_err,
    }
}

/// Connect to `address` over mandatory pure-Rust TLS 1.3 (`ALPN = d2-realm-proof/1`), verify the
/// server certificate, export the 32-byte `EXPORTER-Channel-Binding`, negotiate `D2RX` with
/// `wire_profile` (requiring `CAP_REALM_PROOF`), and complete the `0xED` realm proof exchange by
/// proving over the player's Battle.net ClientSdk cookie with the embedded `bnet-crypt-vm`.
pub fn connect_tls_proof(
    address: SocketAddr,
    config: &RealmProofClientConfig,
    wire_profile: Profile,
    timeout: Duration,
) -> Result<AuthenticatedProofStream, ProofNegotiationError> {
    let tls_name = config.resolve_server_name(address);
    let effective_timeout = timeout.max(config.handshake_timeout);
    // Read the player's cookie credential for this join from the path the startup gate verified.
    let cookie_path = verified_cookie_path().ok_or_else(|| {
        ProofNegotiationError::Io(io::Error::new(
            ErrorKind::PermissionDenied,
            "realm proof requires the startup ownership gate to run first",
        ))
    })?;
    let mut cookie = read_cookie_bytes(&cookie_path)
        .map_err(|e| ProofNegotiationError::Io(io::Error::new(ErrorKind::InvalidData, e)))?;
    let result = connect_tls_proof_with_custom_presentation(
        address,
        &tls_name,
        Arc::clone(&config.tls_client_config),
        wire_profile,
        effective_timeout,
        |challenge, channel_binding| {
            let ctx = bnet_crypt_vm::Session {
                nonce: challenge.nonce,
                exporter: *channel_binding,
                audience: &challenge.audience,
            };
            let proof = config.vm.prove_cookie(&cookie, &ctx).ok_or_else(|| {
                io::Error::new(
                    ErrorKind::InvalidData,
                    "failed to build realm proof from the Battle.net cookie",
                )
            })?;
            Ok(ProofPresentation::new(proof.to_vec()))
        },
    );
    // Wipe our heap copy of the credential file; the VM surfaced nothing from it.
    cookie.iter_mut().for_each(|b| *b = 0);
    std::hint::black_box(&cookie);
    drop(cookie);
    result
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

    let vm_present = Vm::embedded().is_some();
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
    use d2_gs::d2r::{PROOF_SIZE, ProofChallenge, ProofPresentation, ProofResult, ProofStatus};

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn parses_space_and_equals_realm_proof_flags() {
        let mut argv = args(&[
            "play",
            "--realm-proof-ca",
            "ca.pem",
            "--realm-proof-server-name=realm.example",
            "--realm-proof-profile",
            "extended-114d",
        ]);
        let opts = take_startup_flags(&mut argv).unwrap();
        assert_eq!(opts.ca_path.as_deref(), Some(Path::new("ca.pem")));
        assert_eq!(opts.server_name.as_deref(), Some("realm.example"));
        assert_eq!(opts.profile_mode, Some(RealmProofProfileMode::Extended114d));
        assert!(!opts.disabled);
        // Unrelated args are left untouched.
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
    fn empty_flag_values_fail_closed() {
        assert!(take_startup_flags(&mut args(&["--realm-proof-ca"])).is_err());
        assert!(take_startup_flags(&mut args(&["--realm-proof-ca", "   "])).is_err());
        assert!(take_startup_flags(&mut args(&["--realm-proof-profile", "bogus"])).is_err());
    }

    #[test]
    fn resolve_paths_requires_ca_when_any_option_present() {
        // Nothing configured: connection stays stock.
        let none = RealmProofCliOptions::default();
        assert_eq!(none.resolve_paths_with(None, None, None).unwrap(), None);

        // Server name without a CA cannot authenticate the realm: fail closed.
        let sn_only = RealmProofCliOptions {
            server_name: Some("realm.example".to_owned()),
            ..Default::default()
        };
        assert!(sn_only.resolve_paths_with(None, None, None).is_err());

        // CA present: resolves.
        let with_ca = RealmProofCliOptions {
            ca_path: Some(PathBuf::from("ca.pem")),
            ..Default::default()
        };
        let resolved = with_ca.resolve_paths_with(None, None, None).unwrap().unwrap();
        assert_eq!(resolved.ca_path, PathBuf::from("ca.pem"));
    }

    #[test]
    fn disabled_config_is_never_active() {
        let disabled = RealmProofCliOptions {
            ca_path: Some(PathBuf::from("ca.pem")),
            disabled: true,
            ..Default::default()
        };
        assert_eq!(
            RealmProofClientConfig::from_cli_and_env(&disabled).unwrap().is_none(),
            true
        );
    }

    #[test]
    fn to_cli_args_roundtrips_through_take_startup_flags() {
        let resolved = ResolvedRealmProofPaths {
            ca_path: PathBuf::from("ca.pem"),
            server_name: Some("realm.example".to_owned()),
            profile_mode: Some(RealmProofProfileMode::D2r),
        };
        let mut forwarded = resolved.to_cli_args();
        let parsed = take_startup_flags(&mut forwarded).unwrap();
        assert_eq!(parsed.ca_path.as_deref(), Some(Path::new("ca.pem")));
        assert_eq!(parsed.server_name.as_deref(), Some("realm.example"));
        assert_eq!(parsed.profile_mode, Some(RealmProofProfileMode::D2r));
        assert!(forwarded.is_empty());
    }

    #[test]
    fn proof_presentation_carries_fixed_size_vm_blob() {
        let pres = ProofPresentation::new(vec![0xAB; PROOF_SIZE]);
        let wire = pres.encode().unwrap();
        assert_eq!(ProofPresentation::decode(&wire).unwrap(), pres);
        // A short blob is rejected (fixed VM proof size).
        assert!(ProofPresentation::new(vec![0u8; PROOF_SIZE - 1]).encode().is_err());

        let challenge = ProofChallenge::new(60, [7u8; 32], b"realm.example".to_vec());
        assert_eq!(ProofChallenge::decode(&challenge.encode().unwrap()).unwrap(), challenge);

        let rejected = ProofResult::rejected(ProofStatus::InvalidProof, "bad proof");
        assert!(!rejected.is_accepted());
        assert_eq!(ProofResult::decode(&rejected.encode().unwrap()).unwrap(), rejected);
    }

    #[test]
    fn loopback_tls_demo_matches_channel_binding() {
        run_demo().expect("pure-Rust TLS 1.3 realm proof demo must succeed");
    }
}
