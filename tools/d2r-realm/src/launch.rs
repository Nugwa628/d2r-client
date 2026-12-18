//! `d2r-realm launch`: the package launcher behind Play.cmd. It replaces the former C# launcher and
//! keeps its prompts, options, environment variables, messages, the `--check` output that
//! the packaging scripts test, the session log and the d2r-client command line.
//!
//! The packaged client is identified by `d2r-realm.manifest` next to d2r-client.exe:
//!
//! ```text
//! revision 5cf0bdb32
//! client-sha256 07132e2c...   (64 lowercase hex digits)
//! source d2r-engine fedcba987...   (optional, one per source repository)
//! source fork/wgpu bb54fda5...     (optional, one per pinned fork)
//! server-sha256 bd98e6c9...    (optional: d2-server.exe of the package, tcpip-package)
//! source d2-server fb4d41d5...     (the server's revisions: d2-server, d2-server/d2-proto, ...)
//! ```
//!
//! The `source` lines name the revisions of the other repositories the client (and the shipped
//! d2-server.exe) was built from. The launcher writes them to the session log and prints them after
//! the revision. `server-sha256` is the digest of the `d2-server.exe` next to the client, which the
//! TCP/IP game (`--tcpip`) starts for a hosted game; `--check` and `--tcpip` verify it.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use d2_bnet::mcp_client as mc;
use d2_bnet::session::{BncsSession, Config, GameTicket, McpSession, NewGame, RealmError, TraceEntry};

use crate::console::{prompt, secret};
use crate::runlog::RunLog;
use crate::{env_value, random_letters, session_error, sha256, text, without_launcher_env, Args, CLASSES, DEFAULT_SERVER, GAME_PASSWORD_ENV, LIST_CAPACITY, PASSWORD_ENV};

pub const MANIFEST: &str = "d2r-realm.manifest";
/// The packaged game server, next to d2r-client.exe (where the client's TCP/IP game looks for it): `d2-server.exe`
/// on Windows, `d2-server` elsewhere.
pub fn server_exe() -> String {
    format!("d2-server{}", std::env::consts::EXE_SUFFIX)
}

/// The client next to this launcher: `d2r-client.exe` on Windows, `d2r-client` elsewhere.
pub fn client_exe() -> String {
    format!("d2r-client{}", std::env::consts::EXE_SUFFIX)
}
/// The tree this launcher was built from, when the build sets it.
const LAUNCHER_REVISION: Option<&str> = option_env!("D2R_REALM_REVISION");

const HELP: &str = "\
Play.cmd with no arguments starts TCP/IP without a realm, just like Play.cmd --tcpip or Play-TCPIP.cmd.
Choose a local character. Play or Host Game starts the packaged d2-server.exe. Join connects by address.
With arguments, Play.cmd forwards them to d2r-realm.exe launch.
For 3.4 rules in offline TCP/IP, use Play.cmd --d2r or Play-TCPIP.cmd --d2r.
Offline and TCP/IP use classic 1.14d-saves (v96) by default and d2r-saves (v105) with --d2r.
The client checks the selected folder beside its executable first, then in the working directory.
Each mode can have a character with the same name. Loose .d2s files are ignored and never moved automatically.
With the client closed, copy loose 1.14d saves into 1.14d-saves. Keep originals and skip existing names.
Keep both folders separate from retail saves. Play can overwrite the selected copy.
Play.cmd --server HOST [--require-email] [--registration-url https://...] opens realm sign-in, character selection and the lobby.
Play.cmd --rust-gateway --server HOST --in-window opens sign-in for an explicit Rust gateway.
Add --d2r for a 3.4 Rust gateway. Play-3.4-Gateway.cmd starts the local services using D2R_GAME (build 95032).
Use --shared-stash only with --d2r, build 95032 and matching services.
Use --realm-terror-zones only with --rust-gateway --d2r and a gateway advertising realm-terror-zones-v1.
Use Play-3.4-Gateway.cmd --check to verify the package without opening the installation or starting services.
Direct d2r-realm.exe launch defaults to the realm on localhost.
Play.cmd --check verifies the package offline. Play.cmd --help shows this help.

Play.cmd --console | --new-profile | --id ACCOUNT --charslot N
         [--create NAME | --join NAME] [--difficulty normal|nightmare|hell] [--quiet] [--server HOST]
Use the password prompt for interactive console sign-in. --console also runs the connected client in the console.
For automation with --id and --charslot, set D2R_REALM_PASSWORD. D2R_REALM_GAME_PASSWORD is optional for a named game.
Avoid passwords on the command line because they can appear in process listings.
With no named game, automation creates a private game without prompts. The character must have reached
the chosen difficulty (default Normal).
For classic rules the client caches the item stat table from your classic Diablo II archives.
Set D2R_CLASSIC_DIR to the classic game folder if the client cannot find it.
For development, --client PATH can run an unverified executable. --dry-run stops before the game.";

const NATIVE_NOTICE: &str = "\
3.4 TCP/IP requires a supported installation. The client checks the installed build and tables at startup.
Play and Host require a local d2-server.exe that supports 3.4. Join requires a 3.4 host with the same game build.
Leave D2R_TCPIP_SERVER_DATA unset or set it to d2r. Package verification alone cannot confirm server compatibility.
Put copies of existing v105 .d2s files in a plain d2r-saves folder beside d2r-client.exe. Avoid links and junctions.
Keep your originals elsewhere. The client sends the selected save to the host and overwrites the copy with returned saves.";

#[derive(Debug, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    pub server: String,
    pub account: Option<String>,
    pub password: Option<String>,
    pub slot: usize,
    pub game: Option<String>,
    pub create: bool,
    pub new_profile: bool,
    pub console: bool,
    pub quiet: bool,
    pub check: bool,
    pub help: bool,
    pub client: Option<PathBuf>,
    pub dry_run: bool,
    /// The in-window realm screens (`d2r-client realm`): the default start; the console flow runs with
    /// `--console`, `--new-profile`, automation (`--id`, `--pwd`, `--charslot`) or a named game.
    pub in_window: bool,
    /// The difficulty of a game this launch creates (`--difficulty`, MCP_CREATEGAME bits 12-13).
    pub difficulty: Difficulty,
    /// `--tcpip`, the window's TCP/IP game without a realm (`d2r-client realm` without `--server`).
    pub tcpip: bool,
    /// Native rules select TCP/IP unless an explicit Rust gateway was requested.
    pub d2r: bool,
    /// Opt in to the Rust gateway's roster extension for one explicit realm host.
    pub rust_gateway: bool,
    pub realm_terror_zones: bool,
    pub shared_stash: bool,
    /// `--server` was given (the TCP/IP game has no realm).
    pub server_given: bool,
    /// Require registering an e-mail address when the realm prompts for one (`SID_SETEMAIL`).
    pub require_email: bool,
    /// Optional validated `https://` account registration page shown on the sign-in screen.
    pub registration_url: Option<String>,
    /// Optional trusted realm TLS CA PEM path forwarded to `d2r-client` (`--realm-proof-ca`).
    pub realm_proof_ca: Option<PathBuf>,
    /// Optional TLS server name / SAN forwarded to `d2r-client` (`--realm-proof-server-name`).
    pub realm_proof_server_name: Option<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Difficulty {
    #[default]
    Normal,
    Nightmare,
    Hell,
}

impl Difficulty {
    fn parse(v: &str) -> Option<Self> {
        match v.to_ascii_lowercase().as_str() {
            "normal" => Some(Self::Normal),
            "nightmare" => Some(Self::Nightmare),
            "hell" => Some(Self::Hell),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Normal => "Normal",
            Self::Nightmare => "Nightmare",
            Self::Hell => "Hell",
        }
    }

    fn bits(self) -> u32 {
        match self {
            Self::Normal => mc::difficulty::NORMAL,
            Self::Nightmare => mc::difficulty::NIGHTMARE,
            Self::Hell => mc::difficulty::HELL,
        }
    }
}

impl LaunchOptions {
    fn automated(&self) -> bool {
        self.account.is_some()
    }
}

pub fn parse(args: &[String]) -> Result<LaunchOptions, String> {
    let mut o = LaunchOptions { server: DEFAULT_SERVER.into(), ..Default::default() };
    // Validate the entire invocation even when the rules switch follows other options.
    let native = args.iter().any(|a| a == "--d2r");
    let gateway = args.iter().any(|a| a == "--rust-gateway");
    let mut a = Args { rest: args.iter() };
    while let Some(option) = a.rest.next() {
        match option.as_str() {
            "--d2r" => {
                if o.d2r {
                    return Err("Supply --d2r once.".into());
                }
                o.d2r = true;
                o.tcpip = !gateway;
            }
            "--shared-stash" => {
                if !native {
                    return Err("--shared-stash requires --d2r.".into());
                }
                if o.shared_stash {
                    return Err("Supply --shared-stash once.".into());
                }
                o.shared_stash = true;
            }
            "--realm-terror-zones" => {
                if !(native && gateway) {
                    return Err("--realm-terror-zones requires --rust-gateway and --d2r.".into());
                }
                if o.realm_terror_zones {
                    return Err("Supply --realm-terror-zones once.".into());
                }
                o.realm_terror_zones = true;
            }
            "--tcpip" if !gateway => o.tcpip = true,
            "--in-window" => o.in_window = true,
            "--quiet" => o.quiet = true,
            "--help" => o.help = true,
            "--dry-run" => o.dry_run = true,
            "--client" => {
                let path = a.value(option)?;
                if (native || gateway)
                    && (path.trim().is_empty() || path.starts_with("--") || o.client.is_some())
                {
                    let mode = if native { "--d2r" } else { "--rust-gateway" };
                    return Err(format!("Supply one --client PATH for {mode}."));
                }
                o.client = Some(path.into());
            }
            "--check" if native && !gateway => return Err("Run Play.cmd --check separately from --d2r.".into()),
            _ if native && !gateway => return Err("Use --d2r for TCP/IP or add --rust-gateway --server HOST for 3.4 realm sign-in.".into()),
            "--rust-gateway" => {
                if o.rust_gateway {
                    return Err("Supply --rust-gateway once.".into());
                }
                o.rust_gateway = true;
                o.in_window = true;
            }
            "--check" => o.check = true,
            "--server" => {
                let v = a.value(option)?;
                if gateway && (o.server_given || v.starts_with('-')) {
                    return Err("--rust-gateway requires exactly one explicit --server HOST.".into());
                }
                if v.is_empty() || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
                    return Err("--server needs a DNS name or an IPv4 address.".into());
                }
                o.server = v.into();
                o.server_given = true;
            }
            "--require-email" => {
                if o.require_email {
                    return Err("Supply --require-email once.".into());
                }
                o.require_email = true;
            }
            "--registration-url" => {
                if o.registration_url.is_some() {
                    return Err("Supply --registration-url once.".into());
                }
                let v = a.value(option)?;
                o.registration_url = Some(validate_registration_url(v)?);
            }
            "--realm-proof-ca" => {
                if o.realm_proof_ca.is_some() {
                    return Err("Supply --realm-proof-ca once.".into());
                }
                let v = a.value(option)?;
                if v.trim().is_empty() || v.starts_with("--") || v.bytes().any(|b| b < 0x20 || b == b'"') {
                    return Err("--realm-proof-ca needs a valid file path.".into());
                }
                o.realm_proof_ca = Some(PathBuf::from(v));
            }
            "--realm-proof-server-name" => {
                if o.realm_proof_server_name.is_some() {
                    return Err("Supply --realm-proof-server-name once.".into());
                }
                let v = a.value(option)?.trim();
                if v.is_empty() || !v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-') {
                    return Err("--realm-proof-server-name needs a DNS name or an IPv4 address.".into());
                }
                o.realm_proof_server_name = Some(v.to_owned());
            }
            _ if gateway => {
                return Err("Use --rust-gateway with in-window sign-in only. Omit TCP/IP and console options.".into());
            }
            "--id" => {
                if o.account.is_some() {
                    return Err("Supply --id once.".into());
                }
                let v = a.value(option)?;
                text(v, "Account name", 1, 31)?;
                o.account = Some(v.into());
            }
            "--pwd" => {
                if o.password.is_some() {
                    return Err("Supply --pwd once.".into());
                }
                o.password = Some(a.value(option)?.into());
            }
            "--charslot" => {
                o.slot = Some(a.value(option)?)
                    .filter(|_| o.slot == 0)
                    .and_then(|v| v.parse().ok())
                    .filter(|n| (1..=LIST_CAPACITY as usize).contains(n))
                    .ok_or("--charslot needs one roster number from 1 to 16.")?;
            }
            "--create" | "--join" => {
                if o.game.is_some() {
                    return Err("Choose one of --create or --join.".into());
                }
                let v = a.value(option)?;
                text(v, "Game name", 1, 15)?;
                o.game = Some(v.into());
                o.create = option == "--create";
            }
            "--new-profile" => o.new_profile = true,
            "--console" => o.console = true,
            "--difficulty" => {
                o.difficulty = Difficulty::parse(a.value(option)?).ok_or("--difficulty needs normal, nightmare or hell.")?;
            }
            _ => return Err("Unknown option. Run Play.cmd --help.".into()),
        }
    }
    if native && gateway && !o.server_given {
        return Err("--d2r with --rust-gateway requires exactly one explicit --server HOST.".into());
    }
    if gateway && !o.server_given {
        return Err("--rust-gateway requires exactly one explicit --server HOST.".into());
    }
    if gateway && o.check && o.help {
        return Err("Run --help separately from --check.".into());
    }
    if o.realm_proof_server_name.is_some() && o.realm_proof_ca.is_none() {
        return Err("--realm-proof-server-name requires --realm-proof-ca.".into());
    }
    if o.help || o.check {
        return Ok(o);
    }
    if o.tcpip {
        if o.server_given {
            return Err("--tcpip starts the TCP/IP game without a realm: use it without --server.".into());
        }
        if o.require_email || o.registration_url.is_some() {
            return Err("--tcpip starts the TCP/IP game without a realm: use it without --require-email and --registration-url.".into());
        }
        if o.realm_proof_ca.is_some() || o.realm_proof_server_name.is_some() {
            return Err("--tcpip starts the TCP/IP game without a realm: use it without --realm-proof-ca and --realm-proof-server-name.".into());
        }
        if o.console || o.new_profile || o.game.is_some() || o.slot != 0 || o.account.is_some() || o.password.is_some() {
            return Err("--tcpip chooses the character and the game in the window: use it without --id, --pwd, --charslot, --create, --join, --new-profile and --console.".into());
        }
        o.in_window = true;
        return Ok(o);
    }
    // The window's realm screens are the default start (sign-in, character select, the lobby).
    let console_flow = o.console || o.new_profile || o.game.is_some() || o.slot != 0 || o.account.is_some() || o.password.is_some();
    if !o.in_window && !console_flow {
        o.in_window = true;
        return Ok(o);
    }
    if o.in_window {
        if o.new_profile || o.game.is_some() || o.slot != 0 || o.console {
            return Err("--in-window chooses the character and the game in the window: use it without --new-profile, --charslot, --create, --join and --console.".into());
        }
        if o.account.is_some() || o.password.is_some() {
            return Err("The window's sign-in screen asks for the account: use --in-window without --id and --pwd.".into());
        }
        return Ok(o);
    }
    if o.require_email || o.registration_url.is_some() {
        return Err("--require-email and --registration-url apply to in-window realm sign-in only.".into());
    }
    if (o.account.is_some() || o.slot != 0 || o.password.is_some()) && (o.account.is_none() || o.slot == 0) {
        return Err("Automation requires both --id and --charslot.".into());
    }
    Ok(o)
}

const MAX_REGISTRATION_URL_LEN: usize = 2048;

/// Validate an `https://` URL for `--registration-url`.
pub fn validate_registration_url(raw: &str) -> Result<String, String> {
    if raw.is_empty() {
        return Err("--registration-url needs an https:// URL.".into());
    }
    if raw.len() > MAX_REGISTRATION_URL_LEN {
        return Err(format!("--registration-url exceeds {MAX_REGISTRATION_URL_LEN} bytes."));
    }
    let Some(rest) = raw.strip_prefix("https://") else {
        return Err("--registration-url must start with https://.".into());
    };
    if !raw.bytes().all(|b| {
        (0x21..=0x7E).contains(&b) && !matches!(b, b'"' | b'\'' | b'`' | b'\\' | b'<' | b'>')
    }) {
        return Err(
            "--registration-url must contain only printable ASCII characters without whitespace or quotes."
                .into(),
        );
    }
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() {
        return Err("--registration-url needs a non-empty host after https://.".into());
    }
    if authority.contains('@') {
        return Err("--registration-url must not include userinfo (@).".into());
    }
    let (host, port) = match authority.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (authority, None),
    };
    let host_ok = !host.is_empty()
        && !host.starts_with('.')
        && !host.ends_with('.')
        && !host.starts_with('-')
        && !host.ends_with('-')
        && !host.contains("..")
        && host.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    if !host_ok {
        return Err("--registration-url needs a valid hostname or IPv4 address.".into());
    }
    if let Some(port) = port {
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().ok().is_none_or(|n| n == 0)
        {
            return Err("--registration-url has an invalid port number.".into());
        }
    }
    Ok(raw.to_string())
}

/// The packaged client's revision and digest.
#[derive(Debug, PartialEq, Eq)]
pub struct Manifest {
    pub revision: String,
    pub client_sha256: String,
    /// The `source <name> <revision>` lines, in manifest order.
    pub sources: Vec<(String, String)>,
    /// The `server-sha256` line, the digest of the packaged d2-server.exe.
    pub server_sha256: Option<String>,
}

pub fn parse_manifest(text: &str) -> Result<Manifest, String> {
    let (mut revision, mut digest, mut server, mut sources) = (None, None, None, Vec::<(String, String)>::new());
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let invalid = || format!("Invalid {MANIFEST} entry on line {}.", index + 1);
        match line.split_once(' ') {
            // One line each: a repeated revision or digest would let another reader pick a different value.
            Some(("revision", v)) if revision.is_none() && !v.is_empty() && v.bytes().all(|b| b.is_ascii_hexdigit()) => revision = Some(v.to_ascii_lowercase()),
            Some(("client-sha256", v)) if digest.is_none() && v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()) => digest = Some(v.to_ascii_lowercase()),
            Some(("server-sha256", v)) if server.is_none() && v.len() == 64 && v.bytes().all(|b| b.is_ascii_hexdigit()) => server = Some(v.to_ascii_lowercase()),
            Some(("source", v)) => {
                let (name, rev) = v.split_once(' ').ok_or_else(invalid)?;
                let name_ok = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_./".contains(&b));
                let rev_ok = (7..=64).contains(&rev.len()) && rev.bytes().all(|b| b.is_ascii_hexdigit());
                if !name_ok || !rev_ok || sources.iter().any(|(n, _)| n == name) {
                    return Err(invalid());
                }
                sources.push((name.into(), rev.to_ascii_lowercase()));
            }
            _ => return Err(invalid()),
        }
    }
    Ok(Manifest {
        revision: revision.ok_or(format!("{MANIFEST} has no revision"))?,
        client_sha256: digest.ok_or(format!("{MANIFEST} has no client-sha256"))?,
        sources,
        server_sha256: server,
    })
}

/// The launcher entry point: handles its own errors as `d2r-realm: <stage>: <message>`.
pub fn run(args: &[String]) -> u8 {
    let quick = args.iter().any(|a| a == "--help" || a == "--check");
    let log = if quick { RunLog::disabled() } else { RunLog::open() };
    run_with_log(args, &log)
}

pub(super) fn run_with_log(args: &[String], log: &Arc<RunLog>) -> u8 {
    let mut stage = "Launcher options";
    log.stage(stage);
    let code = match launch(args, log, &mut stage) {
        Ok(code) => code,
        Err(message) => {
            let message = format!("{stage}: {message}");
            log.note(&message);
            eprintln!("d2r-realm: {message}");
            1
        }
    };
    log.finish(code)
}

/// Writes the new realm trace entries (direction, protocol, id, length) to the log.
#[derive(Default)]
struct Tracer {
    bncs: usize,
    mcp: usize,
}

impl Tracer {
    fn write(log: &RunLog, entries: &[TraceEntry], seen: &mut usize) {
        for e in entries.get(*seen..).unwrap_or_default() {
            log.note(&format!("realm {:?} {:?} 0x{:02x} {} bytes", e.protocol, e.direction, e.id, e.length));
        }
        *seen = entries.len();
    }

    fn bncs(&mut self, log: &RunLog, session: &BncsSession) {
        Self::write(log, session.trace(), &mut self.bncs);
    }

    fn mcp(&mut self, log: &RunLog, session: &McpSession) {
        Self::write(log, session.trace(), &mut self.mcp);
    }
}

fn verify_client(client: &Path, required: bool) -> Result<Option<Manifest>, String> {
    let client_exe = client_exe();
    let manifest = client.with_file_name(MANIFEST);
    if !manifest.is_file() {
        return if required { Err(format!("Extract the full ZIP. {MANIFEST} must be next to {client_exe}.")) } else { Ok(None) };
    }
    let manifest = parse_manifest(&std::fs::read_to_string(&manifest).map_err(|e| format!("{MANIFEST}: {e}"))?)?;
    let digest = sha256::file(client).map_err(|e| format!("Cannot hash {client_exe}: {e}"))?;
    if digest != manifest.client_sha256 {
        return Err(format!("{client_exe} differs from the {} client in this ZIP.", manifest.revision));
    }
    Ok(Some(manifest))
}

/// The packaged d2-server.exe next to the client, checked against the manifest's `server-sha256`.
/// Ok(None) when the manifest names no server (a package from before the server shipped).
fn verify_server(client: &Path, manifest: &Manifest) -> Result<Option<PathBuf>, String> {
    let Some(want) = &manifest.server_sha256 else { return Ok(None) };
    // The client runs in its own directory, even when --client specified a relative path.
    let (server_exe, client_exe) = (server_exe(), client_exe());
    let server = std::path::absolute(client.with_file_name(&server_exe)).map_err(|e| format!("{server_exe}: {e}"))?;
    if !server.is_file() {
        return Err(format!("Extract the full ZIP. {server_exe} must be next to {client_exe}."));
    }
    let digest = sha256::file(&server).map_err(|e| format!("Cannot hash {server_exe}: {e}"))?;
    if &digest != want {
        return Err(format!("{server_exe} differs from the game server in the {} ZIP.", manifest.revision));
    }
    Ok(Some(server))
}

/// The client's command line of the in-window start: the realm screens of `--server`, or the TCP/IP game (no realm).
fn in_window_args(o: &LaunchOptions) -> Vec<String> {
    let mut args = if o.d2r && o.rust_gateway {
        let mut args = vec!["--rust-gateway".into(), "--d2r".into()];
        if o.realm_terror_zones {
            args.push("--realm-terror-zones".into());
        }
        if o.shared_stash {
            args.push("--shared-stash".into());
        }
        args.extend(["realm".into(), "--server".into(), o.server.clone()]);
        args
    } else if o.d2r {
        // Leave server data validation to the client, including conflicting environment settings.
        let mut args = vec!["--d2r".into()];
        if o.shared_stash {
            args.push("--shared-stash".into());
        }
        args.push("realm".into());
        return args;
    } else if o.tcpip {
        return vec!["realm".into()];
    } else if o.rust_gateway {
        vec![
            "--rust-gateway".into(),
            "realm".into(),
            "--server".into(),
            o.server.clone(),
        ]
    } else {
        vec!["realm".into(), "--server".into(), o.server.clone()]
    };
    if o.require_email {
        args.push("--require-email".into());
    }
    if let Some(url) = &o.registration_url {
        args.push("--registration-url".into());
        args.push(url.clone());
    }
    if let Some(ca) = &o.realm_proof_ca {
        args.push("--realm-proof-ca".into());
        args.push(ca.to_string_lossy().into_owned());
    }
    if let Some(sname) = &o.realm_proof_server_name {
        args.push("--realm-proof-server-name".into());
        args.push(sname.clone());
    }
    args
}

fn launch(args: &[String], log: &Arc<RunLog>, stage: &mut &'static str) -> Result<u8, String> {
    let o = parse(args)?;
    if o.help {
        println!("{HELP}\n\n{NATIVE_NOTICE}");
        return Ok(0);
    }

    *stage = "Client preflight";
    log.stage(stage);
    let native_gateway = o.d2r && o.rust_gateway;
    let packaged = o.client.is_none();
    let client = match &o.client {
        Some(path) => path.clone(),
        None => std::env::current_exe().map_err(|e| e.to_string())?.with_file_name(client_exe()),
    };
    let manifest = if client.is_file() {
        verify_client(&client, packaged || o.check || native_gateway)?
    } else if o.dry_run && !o.check && !o.d2r && !o.rust_gateway {
        // Classic development dry runs can preview a command before the client is built.
        None
    } else {
        return Err(if packaged {
            format!("Extract the full ZIP. {} must be next to d2r-realm{}.", client_exe(), std::env::consts::EXE_SUFFIX)
        } else {
            "The file specified by --client was not found.".into()
        });
    };
    let revision = manifest.as_ref().map(|m| m.revision.clone()).unwrap_or_else(|| "unrecorded".into());
    log.note(&format!("Client revision {revision}"));
    log.note(&format!(
        "Launcher d2r-realm {} revision {}",
        env!("CARGO_PKG_VERSION"),
        LAUNCHER_REVISION.unwrap_or(if manifest.is_some() { "of the packaged client" } else { "unrecorded" })
    ));
    println!("Client revision {revision}");
    for (name, rev) in manifest.iter().flat_map(|m| &m.sources) {
        log.note(&format!("Source {name} {rev}"));
        println!("Source {name} {rev}");
    }
    // The packaged game server (its revisions are the `source d2-server...` lines above).
    let verified_server = if let Some(m) = manifest.as_ref().filter(|_| o.check || o.tcpip || native_gateway) {
        if native_gateway {
            for source in ["d2-gateway", "d2-server"] {
                if !m.sources.iter().any(|(name, rev)| name == source && rev.len() == 40) {
                    return Err(format!("3.4 gateway requires a pinned {source} revision in {MANIFEST}."));
                }
            }
            if m.server_sha256.is_none() {
                return Err(format!("3.4 gateway requires server-sha256 in {MANIFEST}."));
            }
        }
        let verified = verify_server(&client, m)?;
        if verified.is_some() {
            let line = format!("Server {} SHA-256 verified.", server_exe());
            log.note(&line);
            println!("{line}");
        } else if o.tcpip {
            log.note(&format!("This package names no {}; the client looks for one next to it", server_exe()));
        }
        verified
    } else {
        None
    };
    if native_gateway {
        let line = format!("3.4 gateway client arguments: {}", in_window_args(&o).join(" "));
        log.note(&line);
        println!("{line}");
    }
    if o.check {
        println!("Packaged client SHA-256 verified. No realm connection made.");
        return Ok(0);
    }

    if native_gateway {
        log.note("3.4 private realm sign-in. Saves are managed by the gateway.");
    } else if o.d2r {
        for line in NATIVE_NOTICE.lines() {
            log.note(line);
            println!("{line}");
        }
    } else {
        // The classic itemstatcost.txt from the user's own classic archives (never shipped).
        *stage = "Classic tables";
        log.stage(stage);
        use crate::classic114::Outcome;
        let classic = match crate::classic114::prepare() {
            Outcome::Kept(_) => "Classic item stat table: using D2R_CLASSIC_ITEMSTATCOST.",
            Outcome::Set { cached: true, .. } => "Classic item stat table: using the cached table.",
            Outcome::Set { cached: false, .. } => "Classic item stat table: extracted from the classic archives.",
            Outcome::NoInstall => "Classic item stat table: no classic install found. Set D2R_CLASSIC_DIR to the classic game folder.",
            Outcome::Failed(_) => "Classic item stat table: extraction failed. Check the classic archives and local cache access.",
        };
        log.note(classic);
        println!("{classic}");
    }

    if o.in_window {
        // The window's sign-in screen asks for the account (no console prompts, no credentials pipe).
        // --tcpip opens the TCP/IP game instead (no realm, no sign-in).
        *stage = if native_gateway {
            "Start 3.4 gateway realm"
        } else if o.d2r {
            "Start 3.4 TCP/IP game"
        } else if o.tcpip {
            "Start TCP/IP game"
        } else {
            "Start in-window realm"
        };
        log.stage(stage);
        return in_window(&o, &client, verified_server.as_deref(), log);
    }

    *stage = "Account input";
    log.stage(stage);
    let automated = o.automated();
    if !automated && o.new_profile && !prompt("Create a new test account and character? [y/N]: ")?.eq_ignore_ascii_case("y") {
        return Ok(0);
    }
    let account = match &o.account {
        Some(a) => a.clone(),
        None => prompt(if o.new_profile { "New account name: " } else { "Account name: " })?,
    };
    text(&account, "Account name", 1, 31)?;
    let password = match o.password.clone() {
        Some(p) => p,
        None if automated => env_value(PASSWORD_ENV).ok_or("Set D2R_REALM_PASSWORD for automation.")?,
        None => secret("Account password: ")?,
    };
    text(&password, "Account password", 1, 64)?;

    *stage = "Realm connection";
    log.stage(stage);
    let config = Config::resolve(&o.server).map_err(|e| format!("{}. Check the LAN connection and --server.", session_error(e)))?;
    let mut tracer = Tracer::default();
    let mut bncs = BncsSession::connect(config.clone()).map_err(session_error)?;
    tracer.bncs(log, &bncs);

    *stage = "Account sign-in";
    log.stage(stage);
    if o.new_profile {
        bncs.create_account(&account, &password).map_err(session_error)?;
    }
    let signed_in = bncs.logon(&account, &password);
    drop(password);
    tracer.bncs(log, &bncs);
    signed_in.map_err(session_error)?;
    if !o.quiet {
        println!("Signed in to the realm.");
    }
    let realm = bncs.query_realms().ok().and_then(|r| r.first().map(|r| r.title.clone())).unwrap_or_else(|| "Local D2".into());
    let ticket = bncs.logon_realm(&realm).map_err(session_error)?;
    let mut mcp = McpSession::connect(&ticket, &config).map_err(session_error)?;
    tracer.bncs(log, &bncs);
    tracer.mcp(log, &mcp);
    if o.new_profile {
        *stage = "Create test character";
        log.stage(stage);
        let name = random_letters(12, false).to_ascii_uppercase();
        mcp.char_create(mc::class::SORCERESS, mc::char_flags::EXPANSION, &name).map_err(session_error)?;
    }

    *stage = "Character list";
    log.stage(stage);
    let roster = mcp.char_list2(LIST_CAPACITY).map_err(session_error)?;
    if roster.is_empty() {
        return Err("This account has no existing characters on the realm.".into());
    }
    let slot = if o.slot != 0 {
        if o.slot > roster.len() {
            return Err("The roster has fewer characters than --charslot.".into());
        }
        o.slot
    } else {
        for (i, c) in roster.iter().enumerate() {
            let (level, class) = c.summary.as_ref().map(|s| (s.level, CLASSES.get(usize::from(s.class)).copied().unwrap_or("?"))).unwrap_or((0, "?"));
            println!("{}. {} - level {level} {class}", i + 1, c.name);
        }
        loop {
            if let Ok(n) = prompt("Character number: ")?.trim().parse::<usize>() {
                if (1..=roster.len()).contains(&n) {
                    break n;
                }
            }
        }
    };
    let hero = roster[slot - 1].clone();
    let class = hero.summary.as_ref().map(|s| s.class).unwrap_or(0);

    *stage = "Character sign-in";
    log.stage(stage);
    mcp.char_logon(&hero.name).map_err(session_error)?;
    tracer.mcp(log, &mcp);
    if !o.quiet {
        println!("Character accepted.");
    }

    *stage = "Game selection";
    log.stage(stage);
    let named = match &o.game {
        Some(g) => Some(g.clone()),
        None if !automated => Some(prompt("Game name (Enter creates a private Normal test game): ")?).filter(|g| !g.is_empty()),
        None => None,
    };
    let (game, game_password, create, private) = match named {
        Some(name) => {
            text(&name, "Game name", 1, 15)?;
            let pw = if automated { env_value(GAME_PASSWORD_ENV).unwrap_or_default() } else { secret("Game password (Enter if none): ")? };
            text(&pw, "Game password", 0, 15)?;
            (name, pw, o.create, false)
        }
        None => (format!("d2r-{}", random_letters(5, true)), random_letters(7, true), true, true),
    };
    if o.dry_run {
        // Stops before the realm makes a game: D2GS may serve only one.
        println!("dry run: would {} a game with class {class} and start the client", if create { "create and join" } else { "join" });
        return Ok(0);
    }
    if create {
        let level = o.difficulty.name();
        *stage = match o.difficulty {
            Difficulty::Normal => "Create Normal game",
            Difficulty::Nightmare => "Create Nightmare game",
            Difficulty::Hell => "Create Hell game",
        };
        log.stage(stage);
        let new = NewGame { difficulty: o.difficulty.bits(), ..NewGame::normal(&game, &game_password) };
        mcp.create_game(&new).map_err(session_error)?;
        if !o.quiet {
            println!("{}", if private { format!("Private {level} test game created.") } else { format!("Named {level} game created.") });
        }
    }
    *stage = "Join game";
    log.stage(stage);
    let ticket = match mcp.join_game(&game, &game_password) {
        Err(RealmError::Refused { code: 0x2a, .. }) => return Err("the game no longer exists; choose another game or use --create.".into()),
        other => other.map_err(session_error)?,
    };
    if bncs.notify_join(&game, &game_password).is_err() {
        log.note("SID_NOTIFYJOIN was not sent");
    }
    drop(game_password);
    tracer.mcp(log, &mcp);
    tracer.bncs(log, &bncs);
    let ticket = GameTicket { character: Some((hero.name.clone(), class)), ..ticket };
    let mut client_args = ticket.client_args(o.console).expect("character set above");
    if let Some(ca) = &o.realm_proof_ca {
        client_args.push("--realm-proof-ca".into());
        client_args.push(ca.to_string_lossy().into_owned());
    }
    if let Some(sname) = &o.realm_proof_server_name {
        client_args.push("--realm-proof-server-name".into());
        client_args.push(sname.clone());
    }

    *stage = "Start connected client";
    log.stage(stage);
    if !o.quiet {
        println!("Game accepted. Starting the connected {}.", if o.console { "console" } else { "client" });
    }
    let mut command = Command::new(&client);
    without_launcher_env(&mut command)
        .args(&client_args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    crate::classic114::apply(&mut command);
    if std::env::var_os("D2R_PACKET_HEADERS").is_none() {
        command.env("D2R_PACKET_HEADERS", "1");
    }
    if std::env::var_os("RUST_BACKTRACE").is_none_or(|v| v.is_empty()) {
        command.env("RUST_BACKTRACE", "1");
    }
    if let Some(dir) = client.parent().filter(|d| !d.as_os_str().is_empty()) {
        command.current_dir(dir);
    }
    let mut child = command.spawn().map_err(|e| format!("Windows could not start the client: {e}"))?;
    log.note(&format!("Client process {} started", child.id()));
    let readers = log.attach(&mut child);
    // Keep both realm connections open while the game runs and answer Battle.net pings.
    let status = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break status;
        }
        let _ = bncs.pump(Duration::from_millis(500));
    };
    join_readers(readers, drain_after_exit(), log);
    let code = status.code().unwrap_or(1);
    log.note(&format!("Client exit {code} (0x{:08X})", code as u32));
    mcp.left_game();
    let _ = bncs.leave_game();
    tracer.mcp(log, &mcp);
    tracer.bncs(log, &bncs);
    Ok(code.clamp(0, 255) as u8)
}

/// `d2r-client realm --server HOST`; its sign-in screen asks for the account. tcpip-package:
/// `--tcpip` starts `d2r-client realm` without `--server`: the TCP/IP game with the local characters.
fn in_window(o: &LaunchOptions, client: &Path, verified_server: Option<&Path>, log: &Arc<RunLog>) -> Result<u8, String> {
    let args = in_window_args(o);
    let mode = if o.d2r && o.rust_gateway {
        "3.4 Rust gateway realm client"
    } else if o.d2r {
        "3.4 TCP/IP game"
    } else if o.tcpip {
        "TCP/IP game"
    } else if o.rust_gateway {
        "Rust gateway realm client"
    } else {
        "realm client"
    };
    log.note(&format!("In-window {mode} selected"));
    if o.dry_run {
        println!("Dry run: the in-window {mode} is not started.");
        return Ok(0);
    }
    let mut command = Command::new(client);
    in_window_env(&mut command, o, verified_server);
    command.args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
    if let Some(dir) = client.parent().filter(|d| !d.as_os_str().is_empty()) {
        command.current_dir(dir);
    }
    let mut child = command.spawn().map_err(|e| format!("Windows could not start the client: {e}"))?;
    log.note(&format!("In-window realm client process {} started", child.id()));
    let readers = log.attach(&mut child);
    wait_in_window(child, readers, log)
}

fn in_window_env(command: &mut Command, o: &LaunchOptions, verified_server: Option<&Path>) {
    without_launcher_env(command);
    // The client's executable override takes precedence over sibling discovery. Pin only a verified bundle.
    if let Some(server) = verified_server.filter(|_| o.tcpip) {
        command.env("D2R_TCPIP_SERVER_EXE", server);
    }
    if o.d2r {
        command.env_remove(crate::classic114::ENV);
    } else {
        crate::classic114::apply(command);
    }
    if std::env::var_os("D2R_PACKET_HEADERS").is_none() {
        command.env("D2R_PACKET_HEADERS", "1");
    }
    if std::env::var_os("RUST_BACKTRACE").is_none_or(|v| v.is_empty()) {
        command.env("RUST_BACKTRACE", "1");
    }
}

fn wait_in_window(mut child: std::process::Child, readers: Vec<std::thread::JoinHandle<()>>, log: &Arc<RunLog>) -> Result<u8, String> {
    let status = child.wait().map_err(|e| e.to_string())?;
    let code = status.code().unwrap_or(1);
    // In-game children inherit the realm's stderr, so its reader may outlive the realm.
    log.note(&format!("In-window realm client exit {code} (0x{:08X})", code as u32));
    join_readers(readers, drain_after_exit(), log);
    Ok(code.clamp(0, 255) as u8)
}

/// slow-exit 1210: how long the launcher keeps reading the client's output after the client's process has ended
/// (`D2R_REALM_DRAIN_MS`, default 2000 ms). Processes the client starts (the shader translator's serve workers and
/// its idle-class warm-up) inherit the client's stdout and stderr, so the pipes reach their end only when the last
/// of them has ended; the warm-up ends when it notices its parent's end, which an idle-class process on a busy host
/// can take minutes to do. The client's own lines are complete when its process has ended.
pub(crate) const DRAIN_ENV: &str = "D2R_REALM_DRAIN_MS";

fn drain_after_exit() -> Duration {
    drain_from(std::env::var(DRAIN_ENV).ok().as_deref())
}

fn drain_from(value: Option<&str>) -> Duration {
    Duration::from_millis(value.and_then(|v| v.trim().parse().ok()).unwrap_or(2000))
}

/// Joins the output readers that reach their pipe's end within `drain`; the others are left running (they end
/// with this process) and the session log names them.
fn join_readers(readers: Vec<std::thread::JoinHandle<()>>, drain: Duration, log: &RunLog) -> usize {
    let deadline = std::time::Instant::now() + drain;
    while readers.iter().any(|r| !r.is_finished()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    let open = readers.iter().filter(|r| !r.is_finished()).count();
    if open > 0 {
        log.note(&format!(
            "Client output: {open} pipe(s) still open {} ms after the client ended (held by a process the client started); the launcher stops reading",
            drain.as_millis()
        ));
    }
    for reader in readers.into_iter().filter(|r| r.is_finished()) {
        let _ = reader.join();
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_follow_the_csharp_launcher() {
        let o = parse(&args(&["--id", "acc", "--charslot", "2", "--join", "game", "--console", "--quiet"])).unwrap();
        assert_eq!((o.account.as_deref(), o.slot, o.game.as_deref(), o.create, o.console, o.quiet), (Some("acc"), 2, Some("game"), false, true, true));
        assert_eq!(parse(&args(&["--id", "acc"])).unwrap_err(), "Automation requires both --id and --charslot.");
        assert_eq!(parse(&args(&["--pwd", "x"])).unwrap_err(), "Automation requires both --id and --charslot.");
        assert_eq!(parse(&args(&["--charslot", "17"])).unwrap_err(), "--charslot needs one roster number from 1 to 16.");
        assert_eq!(parse(&args(&["--create", "a", "--join", "b"])).unwrap_err(), "Choose one of --create or --join.");
        assert_eq!(parse(&args(&["--bogus"])).unwrap_err(), "Unknown option. Run Play.cmd --help.");
        assert_eq!(parse(&args(&["--server", "bad host"])).unwrap_err(), "--server needs a DNS name or an IPv4 address.");
        assert!(parse(&args(&["--check", "--id", "x"])).unwrap().check);
        let o = parse(&args(&["--id", "acc", "--charslot", "1", "--difficulty", "Hell"])).unwrap();
        assert_eq!((o.difficulty, o.difficulty.bits()), (Difficulty::Hell, 0x2000));
        assert_eq!(parse(&args(&["--id", "acc", "--charslot", "1"])).unwrap().difficulty, Difficulty::Normal);
        assert_eq!(parse(&args(&["--difficulty", "easy"])).unwrap_err(), "--difficulty needs normal, nightmare or hell.");
        assert!(parse(&args(&["--create", "sixteen-letters!"])).is_err());
        // The window chooses the character and the game.
        let o = parse(&args(&["--in-window", "--server", "192.0.2.1"])).unwrap();
        assert!(o.in_window && o.account.is_none());
        // the window is the default start; the console flow only on request
        assert!(parse(&args(&[])).unwrap().in_window);
        assert!(parse(&args(&["--server", "192.0.2.1", "--quiet"])).unwrap().in_window);
        assert!(parse(&args(&["--dry-run"])).unwrap().in_window);
        for console in [&["--console"][..], &["--new-profile"], &["--id", "acc", "--charslot", "1"], &["--create", "game"]] {
            assert!(!parse(&args(console)).unwrap().in_window, "{console:?}");
        }
        assert!(!parse(&args(&["--check"])).unwrap().in_window);
        // the window's sign-in screen asks for the account
        assert!(parse(&args(&["--in-window", "--id", "acc"])).is_err());
        assert!(parse(&args(&["--in-window", "--pwd", "x"])).is_err());
        assert_eq!(parse(&args(&["--console-sign-in"])).unwrap_err(), "Unknown option. Run Play.cmd --help.");
        assert!(parse(&args(&["--in-window", "--charslot", "1"])).is_err());
        assert!(parse(&args(&["--in-window", "--new-profile"])).is_err());
    }

    /// `--tcpip` starts the window's TCP/IP game, `d2r-client realm` without `--server`.
    #[test]
    fn tcpip_starts_the_client_without_a_realm() {
        let o = parse(&args(&["--tcpip"])).unwrap();
        assert!(o.tcpip && o.in_window && !o.server_given);
        assert_eq!(in_window_args(&o), ["realm"]);
        let o = parse(&args(&["--tcpip", "--in-window", "--quiet", "--dry-run"])).unwrap();
        assert_eq!(in_window_args(&o), ["realm"]);
        // the realm start keeps --server (the default realm or the chosen one)
        assert_eq!(in_window_args(&parse(&args(&[])).unwrap()), ["realm", "--server", "localhost"]);
        assert_eq!(in_window_args(&parse(&args(&["--server", "192.0.2.1"])).unwrap()), ["realm", "--server", "192.0.2.1"]);
        assert_eq!(parse(&args(&["--tcpip", "--server", "localhost"])).unwrap_err(), "--tcpip starts the TCP/IP game without a realm: use it without --server.");
        for flow in [&["--console"][..], &["--new-profile"], &["--id", "acc", "--charslot", "1"], &["--create", "game"], &["--pwd", "x"]] {
            let mut a = vec!["--tcpip"];
            a.extend_from_slice(flow);
            assert!(parse(&args(&a)).unwrap_err().starts_with("--tcpip chooses the character and the game in the window"), "{flow:?}");
        }
        // --check verifies the package whatever the mode
        assert!(parse(&args(&["--tcpip", "--check"])).unwrap().check);
        assert!(HELP.contains("Play.cmd --tcpip") && HELP.contains("Play-TCPIP.cmd"), "{HELP}");
    }

    #[test]
    fn rust_gateway_forwards_only_the_explicit_realm_command() {
        for words in [
            &["--rust-gateway", "--server", "127.0.0.1", "--in-window"][..],
            &["--server", "127.0.0.1", "--in-window", "--rust-gateway"],
            &["--quiet", "--rust-gateway", "--server", "127.0.0.1"],
        ] {
            for check in [false, true] {
                let mut argv = args(words);
                if check {
                    argv.insert(0, "--check".into());
                }
                let o = parse(&argv).unwrap();
                assert!(o.rust_gateway && o.in_window && o.server_given);
                assert!(!o.d2r && !o.tcpip && !o.automated());
                assert_eq!(o.check, check);
                assert_eq!(
                    in_window_args(&o),
                    ["--rust-gateway", "realm", "--server", "127.0.0.1"]
                );
            }
        }
        let plain = parse(&args(&["--server", "127.0.0.1", "--in-window"])).unwrap();
        assert_eq!(in_window_args(&plain), ["realm", "--server", "127.0.0.1"]);
        assert!(HELP.contains("--rust-gateway --server HOST --in-window"));
    }

    #[test]
    fn rust_gateway_rejects_implicit_hosts_and_mixed_modes_even_on_check() {
        for check in [false, true] {
            let mut gateway = args(&["--rust-gateway"]);
            if check {
                gateway.push("--check".into());
            }
            for tail in [
                &[][..],
                &["--server"],
                &["--server", ""],
                &["--server", "bad host"],
                &["--server", "--tcpip"],
                &["--server", "--check"],
            ] {
                let mut argv = gateway.clone();
                argv.extend(args(tail));
                assert!(parse(&argv).is_err(), "{argv:?}");
            }
            gateway.extend(args(&["--server", "127.0.0.1", "--in-window"]));
            for conflict in [
                &["--rust-gateway"][..],
                &["--server", "other.test"],
                &["--d2r", "--d2r"],
                &["--tcpip"],
                &["--server-data", "legacy"],
                &["--server-exe", "local.exe"],
                &["--console"],
                &["--new-profile"],
                &["--id", "sample", "--charslot", "1"],
                &["--pwd", "synthetic-secret"],
                &["--create", "game"],
                &["--join", "game"],
                &["--difficulty", "hell"],
                &["--client", "--tcpip"],
                &["--help", "--check"],
            ] {
                for at in [0, gateway.len()] {
                    let mut argv = gateway.clone();
                    argv.splice(at..at, args(conflict));
                    assert!(!parse(&argv).unwrap_err().contains("synthetic-secret"));
                }
            }
        }
        for flag in ["--server", "--client", "--pwd"] {
            assert!(parse(&args(&[flag, "--rust-gateway", "--server", "127.0.0.1"])).is_err());
        }
    }

    #[test]
    fn native_gateway_uses_explicit_sign_in_even_on_check() {
        for words in [
            &["--server", "127.0.0.1", "--in-window", "--rust-gateway", "--d2r"][..],
            &["--d2r", "--rust-gateway", "--server", "127.0.0.1", "--dry-run", "--quiet"],
        ] {
            for check in [false, true] {
                let mut argv = args(words);
                if check {
                    argv.insert(0, "--check".into());
                }
                let o = parse(&argv).unwrap();
                assert!(o.d2r && o.rust_gateway && o.in_window && o.server_given);
                assert!(!o.tcpip && !o.automated());
                assert_eq!(o.check, check);
                assert_eq!(in_window_args(&o), ["--rust-gateway", "--d2r", "realm", "--server", "127.0.0.1"]);
                for conflict in [
                    &["--tcpip"][..], &["--console"], &["--id", "sample"], &["--pwd", "synthetic-secret"],
                    &["--d2r"], &["--rust-gateway"], &["--server", "example.test"], &["--server-data", "legacy"],
                ] {
                    for at in [0, argv.len()] {
                        let mut invalid = argv.clone();
                        invalid.splice(at..at, args(conflict));
                        assert!(!parse(&invalid).unwrap_err().contains("synthetic-secret"));
                    }
                }
            }
        }
        assert!(parse(&args(&["--check", "--rust-gateway", "--d2r"])).is_err());
    }

    #[test]
    fn realm_terror_zones_are_native_gateway_only_even_on_check() {
        let flag = "--realm-terror-zones";
        for check in [false, true] {
            let mut base = args(&["--rust-gateway", "--d2r", "--server", "127.0.0.1"]);
            if check {
                base.push("--check".into());
            }
            for at in [0, base.len()] {
                let mut argv = base.clone();
                argv.insert(at, flag.into());
                let o = parse(&argv).unwrap();
                assert!(o.realm_terror_zones && o.in_window && !o.tcpip);
                assert_eq!(o.check, check);
                assert_eq!(in_window_args(&o), ["--rust-gateway", "--d2r", flag, "realm", "--server", "127.0.0.1"]);
                for conflict in [flag, "--tcpip", "--console"] {
                    let mut invalid = argv.clone();
                    invalid.push(conflict.into());
                    assert!(parse(&invalid).is_err());
                }
            }
            for words in [
                &[flag][..],
                &[flag, "--d2r"],
                &["--tcpip", flag],
                &["--rust-gateway", "--server", "127.0.0.1", flag],
                &["--rust-gateway", "--d2r", flag],
                &["--rust-gateway", "--d2r", "--server", flag],
            ] {
                let mut invalid = args(words);
                if check {
                    invalid.push("--check".into());
                }
                assert!(parse(&invalid).is_err());
            }
        }
    }

    #[test]
    fn shared_stash_requires_explicit_native_mode_and_survives_launch() {
        let flag = "--shared-stash";
        for words in [
            &[flag][..],
            &["--tcpip", flag],
            &["--rust-gateway", flag, "--server", "localhost"],
            &["--d2r", flag, flag],
            &["--d2r", flag, "--rust-gateway"],
        ] {
            assert!(parse(&args(words)).is_err(), "{words:?}");
        }
        let tcp = parse(&args(&[flag, "--tcpip", "--d2r"])).unwrap();
        assert_eq!(in_window_args(&tcp), ["--d2r", flag, "realm"]);
        let realm = parse(&args(&[
            "--check", flag, "--rust-gateway", "--d2r", "--realm-terror-zones", "--server", "localhost",
        ])).unwrap();
        assert_eq!(in_window_args(&realm), [
            "--rust-gateway", "--d2r", "--realm-terror-zones", flag, "realm", "--server", "localhost",
        ]);
    }

    #[test]
    fn native_launcher_passes_only_the_offline_client_switch() {
        for words in [
            &["--d2r"][..],
            &["--tcpip", "--d2r"],
            &["--d2r", "--tcpip", "--in-window", "--dry-run", "--quiet"],
            &["--client", "Game Files/client.exe", "--d2r"],
        ] {
            let o = parse(&args(words)).unwrap();
            assert!(o.d2r && o.tcpip && o.in_window && !o.server_given && !o.automated());
            assert_eq!(in_window_args(&o), ["--d2r", "realm"], "{words:?}");
        }
        assert!(parse(&args(&["--d2r", "--help"])).unwrap().help);
        assert!(HELP.contains("Play.cmd --d2r") && HELP.contains("Play-TCPIP.cmd --d2r"));
        assert!(HELP.contains("3.4") && NATIVE_NOTICE.contains("3.4 TCP/IP"));
        for warning in ["v105 .d2s", "d2r-saves", "overwrites the copy", "sends the selected save", "d2-server.exe"] {
            assert!(NATIVE_NOTICE.contains(warning), "{warning}");
        }
    }

    #[test]
    fn native_launcher_rejects_mixed_modes_before_preflight() {
        for conflict in [
            &["--d2r"][..], &["--server", "localhost"], &["--rust-gateway"], &["--console"],
            &["--id", "sample"], &["--pwd", "synthetic-secret"], &["--charslot", "1"],
            &["--new-profile"], &["--create", "game"], &["--join", "game"], &["--difficulty", "normal"],
            &["--check"], &["--credentials-stdin"], &["--test-drivers"], &["--server-data", "legacy"],
            &["--server-exe", "other.exe"], &["--help", "--server", "localhost"],
        ] {
            for at in [0, conflict.len()] {
                let mut words = args(conflict);
                words.insert(at, "--d2r".into());
                let error = parse(&words).unwrap_err();
                assert!(error.contains("--d2r") && !error.contains("synthetic-secret"), "{error}");
            }
        }
        for words in [
            &["--client", "--d2r"][..], &["--server", "--d2r"], &["--d2r", "--client", "--console"],
            &["--d2r", "--client", ""], &["--d2r", "--client", "one", "--client", "two"],
        ] {
            assert!(parse(&args(words)).is_err(), "{words:?}");
        }
    }

    #[test]
    fn tcpip_child_pins_only_the_verified_server() {
        use std::ffi::OsStr;

        let bundled = Path::new("Jocuri Ș 日本/d2-server.exe");
        let developer = Path::new("dev/server.exe");
        let data_dir = Path::new("custom install/Date 日本");
        let game = Path::new("Instalare Ș 日本");
        let cache = Path::new("Cache Ș 日本/Game Files");
        let tcpip = parse(&args(&["--tcpip"])).unwrap();
        let unbundled = parse(&args(&["--tcpip", "--client", "dev/client.exe"])).unwrap();
        let native = parse(&args(&["--d2r"])).unwrap();
        let realm = parse(&args(&["--server", "localhost"])).unwrap();
        let gateway = parse(&args(&["--rust-gateway", "--server", "127.0.0.1"])).unwrap();
        let native_gateway = parse(&args(&["--rust-gateway", "--d2r", "--server", "127.0.0.1"])).unwrap();
        for (options, verified, expected) in [
            (&tcpip, Some(bundled), bundled),
            (&native, Some(bundled), bundled),
            (&native, None, developer),
            (&tcpip, None, developer), // older manifest without server-sha256
            (&unbundled, None, developer),
            (&realm, Some(bundled), developer),
            (&gateway, Some(bundled), developer),
            (&native_gateway, Some(bundled), developer),
        ] {
            // Seed the child command directly so concurrent tests never share environment changes.
            let mut command = Command::new("d2r-client.exe");
            command
                .env(crate::classic114::ENV, "classic.txt")
                .env("D2R_GAME", game)
                .env("D2R_GAME_FILES", cache)
                .env("D2R_TCPIP_SERVER_EXE", developer)
                .env("D2R_TCPIP_SERVER_DATA_DIR", data_dir)
                .env("D2R_TCPIP_SERVER_DATA", "legacy");
            in_window_env(&mut command, options, verified);
            let env = |name: &str| command.get_envs().find(|(k, _)| *k == OsStr::new(name)).unwrap().1;
            assert_eq!(env("D2R_GAME"), Some(game.as_os_str()));
            assert_eq!(env("D2R_GAME_FILES"), Some(cache.as_os_str()));
            if options.d2r {
                assert_eq!(env(crate::classic114::ENV), None);
            }
            assert_eq!(env("D2R_TCPIP_SERVER_EXE"), Some(expected.as_os_str()));
            assert_eq!(env("D2R_TCPIP_SERVER_DATA_DIR"), Some(data_dir.as_os_str()));
            assert_eq!(env("D2R_TCPIP_SERVER_DATA"), Some(OsStr::new("legacy")));
            for name in crate::LAUNCHER_ENV {
                assert_eq!(env(name), None, "{name}");
            }
        }
    }

    #[test]
    fn help_names_the_neutral_launcher_and_variables() {
        let wrapper = include_str!("../../package/Play.cmd").replace("\r\n", "\n");
        assert!(wrapper.contains(concat!(
            "if \"%~1\"==\"\" goto default\n",
            "\"%~dp0d2r-realm.exe\" launch %*\n",
            "exit /b %errorlevel%\n",
        )));
        let (_, default) = wrapper.split_once("\n:default\n").unwrap();
        assert!(default.contains("if not [%1]==[] exit /b 1\n\"%~dp0d2r-realm.exe\" launch --tcpip\n"));
        assert!(HELP.contains("Play.cmd with no arguments starts TCP/IP without a realm"));
        assert!(HELP.contains("With arguments, Play.cmd forwards them"));
        assert!(HELP.contains("1.14d-saves (v96)") && HELP.contains("d2r-saves (v105)"));
        assert!(HELP.contains("Loose .d2s files are ignored"));
        assert!(HELP.contains("Play.cmd --server HOST") && HELP.contains(&format!("realm on {DEFAULT_SERVER}")));
        assert!(HELP.contains("password prompt") && HELP.contains("process listings") && !HELP.contains("--pwd"));
        for name in [PASSWORD_ENV, GAME_PASSWORD_ENV] {
            assert!(HELP.contains(name) && crate::LAUNCHER_ENV.contains(&name), "{name}");
        }
        let explicit = parse(&args(&["--id", "fixture", "--charslot", "1", "--pwd", "synthetic-secret"])).unwrap();
        assert_eq!(explicit.password.as_deref(), Some("synthetic-secret"));
        assert_eq!(parse(&args(&["--legacy-launcher"])).unwrap_err(), "Unknown option. Run Play.cmd --help.");
    }

    #[test]
    fn malformed_manifest_reports_physical_line_without_contents() {
        let header = format!("# package\r\n\r\nrevision 1\r\nclient-sha256 {}\r\n", "a".repeat(64));
        for bad in [
            "synthetic-secret",
            "revision synthetic-secret",
            "client-sha256 synthetic-secret",
            "server-sha256 synthetic-secret",
            "source synthetic-secret",
            "source synthetic-secret xyz",
            "source synthetic-secret 1234567\r\nsource synthetic-secret 1234567",
        ] {
            let line = 4 + bad.lines().count();
            let error = parse_manifest(&format!("{header}{bad}\r\n")).unwrap_err();
            assert_eq!(error, format!("Invalid {MANIFEST} entry on line {line}."));
        }
    }

    #[test]
    fn manifest_lines() {
        let m = parse_manifest(&format!("# d2r-realm\nrevision 5CF0BDB32\nclient-sha256 {}\n", "AB".repeat(32))).unwrap();
        assert_eq!(m, Manifest { revision: "5cf0bdb32".into(), client_sha256: "ab".repeat(32), sources: vec![], server_sha256: None });
        assert!(parse_manifest("revision 1\n").is_err());
        assert!(parse_manifest(&format!("revision 1\nclient-sha256 {}\nextra 1\n", "a".repeat(64))).is_err());
        let digest = "a".repeat(64);
        let m = parse_manifest(&format!("revision 1\nclient-sha256 {digest}\nsource d2r-engine FEDCBA987\nsource fork/wgpu bb54fda5\n")).unwrap();
        assert_eq!(m.sources, vec![("d2r-engine".into(), "fedcba987".into()), ("fork/wgpu".into(), "bb54fda5".into())]);
        for bad in ["source d2r-engine", "source d2r-engine xyz1234", "source d2r-engine 12", "source a b 1234567", "source d2r-engine 1234567\nsource d2r-engine 1234567"] {
            assert!(parse_manifest(&format!("revision 1\nclient-sha256 {digest}\n{bad}\n")).is_err(), "{bad}");
        }
        // The packaged server's digest and revisions (as package_server.manifest_lines writes them)
        let server = "BD".repeat(32);
        let m = parse_manifest(&format!(
            "revision 1\nclient-sha256 {digest}\nsource d2r-engine fedcba987\nserver-sha256 {server}\nsource d2-server fb4d41d5b86017f5ffbfb8837a620f1082007d79\n\
             source d2-server/d2-proto 89f10498fc9f5355e5cafecaf16fa4c14d2747d0\nsource d2-server/casc-reader-rs ada365cbdb53d823afef0359b4d26d12a4d2f8d2\n"
        ))
        .unwrap();
        assert_eq!(m.server_sha256, Some("bd".repeat(32)));
        assert_eq!(m.sources.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>(), ["d2r-engine", "d2-server", "d2-server/d2-proto", "d2-server/casc-reader-rs"]);
        for bad in [format!("server-sha256 {}", "a".repeat(63)), format!("server-sha256 {server}\nserver-sha256 {server}"), "server-sha256 xyz".into()] {
            assert!(parse_manifest(&format!("revision 1\nclient-sha256 {digest}\n{bad}\n")).is_err(), "{bad}");
        }
    }

    /// LocalRealm.ps1 accepts a manifest when any line matches BUILD.json, while this parser keeps one value.
    /// A repeated revision or client digest, even an identical one, is refused so both readers verify the same line.
    #[test]
    fn manifest_refuses_a_repeated_revision_or_client_digest() {
        let (a, b) = ("a".repeat(64), "b".repeat(64));
        for (text, line) in [
            (format!("revision 1\nclient-sha256 {a}\nclient-sha256 {b}\n"), 3),
            (format!("revision 1\nclient-sha256 {a}\nclient-sha256 {a}\n"), 3),
            (format!("revision 1\nrevision 2\nclient-sha256 {a}\n"), 2),
            (format!("revision 1\nclient-sha256 {a}\nrevision 1\n"), 3),
        ] {
            assert_eq!(parse_manifest(&text), Err(format!("Invalid {MANIFEST} entry on line {line}.")), "{text}");
        }
        assert_eq!(parse_manifest(&format!("revision 1\nclient-sha256 {a}\n")).unwrap().client_sha256, a);
    }

    /// Relocate only this test harness. The client and server are inert bytes, and the
    /// caller has a second valid package so resolving either sibling from CWD fails the test.
    #[cfg(windows)]
    #[test]
    fn packaged_native_preflight_uses_the_launcher_directory() {
        use std::{env, fs};

        const FOLDER: &str = "Jocuri Ș 日本";
        const MARKER: &str = "D2R_TEST_PACKAGED_LAUNCH";
        let exe = env::current_exe().unwrap();
        if let Ok(expected) = env::var(MARKER) {
            assert_eq!(exe, env::current_dir().unwrap().join(FOLDER).join("d2r-realm.exe"));
            assert_eq!(env::var("D2R_CLIENT_CHECKED_WINDOW").unwrap(), "1");
            let words: Vec<_> = env::args().skip_while(|a| a != "--").skip(1).collect();
            assert!(words.iter().map(String::as_str).eq(expected.split_whitespace()), "{words:?}");
            assert_eq!(words[0], "launch");
            let options = parse(&words[1..]).unwrap();
            assert!(options.client.is_none() && options.dry_run);
            assert!(options.check || options.d2r);
            let mut stage = "";
            let result = launch(&words[1..], &RunLog::disabled(), &mut stage);
            println!("package preflight {stage} {result:?}");
            return;
        }

        let caller = env::temp_dir().join(format!("realm-layout-{}", std::process::id()));
        fs::create_dir(&caller).unwrap();
        let package = caller.join(FOLDER);
        fs::create_dir(&package).unwrap();
        fs::copy(exe, package.join("d2r-realm.exe")).unwrap();
        // Keep the quoted executable and forwarded arguments intact. Insert the libtest
        // selector and end-of-options marker so this test can receive the actual launch tail.
        let play = include_str!("../../package/Play.cmd").replace(
            " launch %*",
            " --exact launch::tests::packaged_native_preflight_uses_the_launcher_directory --nocapture -- launch %*",
        );
        fs::write(package.join("Play.cmd"), play.replace("\r\n", "\n").replace('\n', "\r\n")).unwrap();
        let preset = include_str!("../../package/Play-TCPIP.cmd");
        fs::write(package.join("Play-TCPIP.cmd"), preset.replace("\r\n", "\n").replace('\n', "\r\n")).unwrap();
        for (dir, rev) in [(&caller, "aaaaaaaa"), (&package, "bbbbbbbb")] {
            let client = dir.join(client_exe());
            let server = dir.join(server_exe());
            fs::write(&client, format!("client {rev}")).unwrap();
            fs::write(&server, format!("server {rev}")).unwrap();
            let manifest = format!(
                "revision {rev}\nclient-sha256 {}\nserver-sha256 {}\nsource d2-gateway abcdef1234567890abcdef1234567890abcdef12\nsource d2-server 0123456789abcdef0123456789abcdef01234567\n",
                sha256::file(&client).unwrap(), sha256::file(&server).unwrap(),
            );
            fs::write(dir.join(MANIFEST), manifest).unwrap();
        }
        let proof = "Packaged client SHA-256 verified. No realm connection made.";
        let check = |script: &str, flag: &str, want: &str| {
            let preset = if script == "Play-TCPIP.cmd" { "--tcpip " } else { "" };
            let system = PathBuf::from(env::var_os("SystemRoot").unwrap());
            // cmd scans its own command line for /c, even inside a quoted executable path.
            // A forward slash before cmd.exe would start the command at "md.exe".
            let output = Command::new(system.join("System32").join("cmd.exe"))
                .current_dir(&caller)
                .env_clear()
                .env("SystemRoot", &system)
                .env("PATH", system.join("System32"))
                .env("TEMP", &caller)
                .env("TMP", &caller)
                .env("LOCALAPPDATA", &caller)
                .env(MARKER, format!("launch {preset}{flag} --dry-run"))
                .args(["/d", "/v:off", "/c", "call"])
                .arg(Path::new(FOLDER).join(script))
                .args(flag.split_whitespace())
                .arg("--dry-run")
                .stdin(Stdio::null())
                .output()
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success() && stdout.contains(want), "{stdout} {}", String::from_utf8_lossy(&output.stderr));
            if want.ends_with("Ok(0)") {
                assert!(stdout.contains("Client revision bbbbbbbb") && stdout.contains("Server d2-server.exe SHA-256 verified."));
                assert!(stdout.contains("Source d2-gateway abcdef12"));
                if flag.contains("--check") {
                    assert!(stdout.contains(proof));
                }
                if flag.contains("--rust-gateway") && flag.contains("--d2r") {
                    let extra = if flag.contains("--realm-terror-zones") { " --realm-terror-zones" } else { "" };
                    let stash = if flag.contains("--shared-stash") { " --shared-stash" } else { "" };
                    let expected = format!("3.4 gateway client arguments: --rust-gateway --d2r{extra}{stash} realm --server 127.0.0.1");
                    assert!(stdout.lines().any(|line| line == expected));
                    assert!(!stdout.contains("3.4 TCP/IP") && !stdout.contains("Classic item stat table"));
                }
            }
        };
        let native = "package preflight Start 3.4 TCP/IP game Ok(0)";
        check("Play.cmd", "--d2r", native);
        check("Play-TCPIP.cmd", "--d2r", native);
        let verified = "package preflight Client preflight Ok(0)";
        check("Play.cmd", "--check", verified);
        let gateway = "--rust-gateway --server 127.0.0.1 --in-window --check";
        check("Play.cmd", gateway, verified);
        let native_gateway = "--server 127.0.0.1 --in-window --rust-gateway --d2r";
        check("Play.cmd", native_gateway, "package preflight Start 3.4 gateway realm Ok(0)");
        check("Play.cmd", &format!("--check {native_gateway}"), verified);
        check("Play.cmd", &format!("--check {native_gateway} --realm-terror-zones"), verified);
        check("Play.cmd", &format!("--check {native_gateway} --realm-terror-zones --shared-stash"), verified);
        fs::remove_file(package.join(server_exe())).unwrap();
        let missing = format!("Extract the full ZIP. {} must be next to {}.", server_exe(), client_exe());
        check("Play.cmd", gateway, &missing);
        check("Play.cmd", native_gateway, &missing);
        check("Play.cmd", &format!("--check {native_gateway}"), &missing);
        check("Play.cmd", "--d2r", &missing);
        fs::remove_file(package.join(client_exe())).unwrap();
        for flag in ["--check", "--d2r"] {
            check("Play.cmd", flag, "Extract the full ZIP. d2r-client.exe must be next to d2r-realm.exe.");
        }
        fs::remove_dir_all(caller).unwrap();
    }

    #[test]
    fn dry_run_cannot_skip_check_or_native_preflight() {
        let dir = std::env::temp_dir().join(format!("d2r-realm-missing-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let client = dir.join("missing.exe");
        for mode in ["--check", "--d2r"] {
            for pair in [[mode, "--dry-run"], ["--dry-run", mode]] {
                let words = args(&[pair[0], pair[1], "--client", client.to_str().unwrap()]);
                let mut stage = "";
                assert_eq!(launch(&words, &RunLog::disabled(), &mut stage).unwrap_err(), "The file specified by --client was not found.");
                assert_eq!(stage, "Client preflight");
            }
        }
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn verify_client_checks_the_digest() {
        let dir = std::env::temp_dir().join(format!("d2r-realm-verify-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let client = dir.join(client_exe());
        std::fs::write(&client, b"abc").unwrap();
        let check = args(&["--check", "--dry-run", "--client", client.to_str().unwrap()]);
        let mut stage = "";
        assert!(launch(&check, &RunLog::disabled(), &mut stage).unwrap_err().contains("Extract the full ZIP"));
        assert!(verify_client(&client, true).unwrap_err().contains("Extract the full ZIP"));
        assert_eq!(verify_client(&client, false).unwrap(), None);
        let good = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        std::fs::write(dir.join(MANIFEST), format!("revision 1234abcd\nclient-sha256 {good}\n")).unwrap();
        assert_eq!(verify_client(&client, true).unwrap().unwrap().revision, "1234abcd");
        assert_eq!(launch(&check, &RunLog::disabled(), &mut stage), Ok(0));
        let native = args(&["--d2r", "--dry-run", "--client", client.to_str().unwrap()]);
        // A client-only manifest leaves server discovery to the client. A dry run never opens assets or saves.
        assert_eq!(launch(&native, &RunLog::disabled(), &mut stage), Ok(0));
        assert_eq!(stage, "Start 3.4 TCP/IP game");
        // A declared but missing server must stop TCP/IP preflight before the client command is built.
        std::fs::write(dir.join(MANIFEST), format!("revision 1234abcd\nclient-sha256 {good}\nserver-sha256 {good}\n")).unwrap();
        let launch_args = args(&["--tcpip", "--dry-run", "--client", client.to_str().unwrap()]);
        for words in [&launch_args, &native, &check] {
            assert_eq!(launch(words, &RunLog::disabled(), &mut stage).unwrap_err(), format!("Extract the full ZIP. {} must be next to {}.", server_exe(), client_exe()));
            assert_eq!(stage, "Client preflight");
        }
        std::fs::write(&client, b"abd").unwrap();
        assert_eq!(verify_client(&client, true).unwrap_err(), format!("{} differs from the 1234abcd client in this ZIP.", client_exe()));
        for words in [&native, &check] {
            assert_eq!(launch(words, &RunLog::disabled(), &mut stage).unwrap_err(), format!("{} differs from the 1234abcd client in this ZIP.", client_exe()));
        }
        std::fs::write(&client, b"abc").unwrap();
        // The packaged d2-server.exe
        let manifest = |server: Option<&str>| Manifest { revision: "1234abcd".into(), client_sha256: good.into(), sources: vec![], server_sha256: server.map(String::from) };
        assert_eq!(verify_server(&client, &manifest(None)).unwrap(), None, "an older package names no server");
        assert_eq!(verify_server(&client, &manifest(Some(good))).unwrap_err(), format!("Extract the full ZIP. {} must be next to {}.", server_exe(), client_exe()));
        std::fs::write(dir.join(server_exe()), b"abc").unwrap();
        assert_eq!(verify_server(&client, &manifest(Some(good))).unwrap(), Some(dir.join(server_exe())));
        assert_eq!(launch(&native, &RunLog::disabled(), &mut stage), Ok(0));
        std::fs::write(dir.join(server_exe()), b"abd").unwrap();
        assert_eq!(verify_server(&client, &manifest(Some(good))).unwrap_err(), format!("{} differs from the game server in the 1234abcd ZIP.", server_exe()));
        for words in [&native, &check] {
            assert_eq!(launch(words, &RunLog::disabled(), &mut stage).unwrap_err(), format!("{} differs from the game server in the 1234abcd ZIP.", server_exe()));
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn drain_setting() {
        assert_eq!(drain_from(None), Duration::from_millis(2000));
        assert_eq!(drain_from(Some(" 250 ")), Duration::from_millis(250));
        assert_eq!(drain_from(Some("0")), Duration::ZERO);
        assert_eq!(drain_from(Some("x")), Duration::from_millis(2000));
    }

    /// slow-exit 1210 (CPU): the client ends at once, a process it started keeps the inherited stdout and stderr
    /// open for about 8 s (`start /b`, as the shader translator's warm-up and serve workers inherit them). The
    /// launcher's wait ends within the drain after the client's end, not with the holder; with no holder the
    /// pipes end with the client and nothing waits.
    #[cfg(windows)]
    #[test]
    fn readers_do_not_wait_for_a_process_the_client_started() {
        let log = RunLog::disabled();
        let spawn = |script: &str| {
            let mut c = Command::new("cmd.exe");
            c.args(["/d", "/c", script]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
            c.spawn().unwrap()
        };
        let mut held = spawn("start /b ping -n 9 127.0.0.1 >nul & echo started");
        let readers = log.attach(&mut held);
        assert!(held.wait().unwrap().success());
        let t = std::time::Instant::now();
        let open = join_readers(readers, Duration::from_millis(1000), &log);
        let waited = t.elapsed();
        assert!(open >= 1, "a pipe stays open while the started process lives");
        assert!(waited < Duration::from_millis(3000), "the wait ended with the drain, not the holder ({waited:?})");

        let mut alone = spawn("echo alone");
        let readers = log.attach(&mut alone);
        assert!(alone.wait().unwrap().success());
        let t = std::time::Instant::now();
        assert_eq!(join_readers(readers, Duration::from_millis(5000), &log), 0);
        assert!(t.elapsed() < Duration::from_millis(2000), "both pipes end with the client");
    }

    #[test]
    fn registration_flags_parse_validate_and_forward() {
        let o = parse(&args(&[
            "--server", "192.0.2.1",
            "--in-window",
            "--require-email",
            "--registration-url", "https://example.invalid/register",
        ]))
        .expect("valid registration flags");
        assert!(o.in_window && o.require_email);
        assert_eq!(o.registration_url.as_deref(), Some("https://example.invalid/register"));
        assert_eq!(
            in_window_args(&o),
            [
                "realm",
                "--server", "192.0.2.1",
                "--require-email",
                "--registration-url", "https://example.invalid/register",
            ],
        );

        // Rust gateway also forwards both flags when requested.
        let gw = parse(&args(&[
            "--rust-gateway",
            "--server", "192.0.2.1",
            "--require-email",
            "--registration-url", "https://example.invalid/signup",
        ]))
        .expect("gateway with flags");
        assert_eq!(
            in_window_args(&gw),
            [
                "--rust-gateway",
                "realm",
                "--server", "192.0.2.1",
                "--require-email",
                "--registration-url", "https://example.invalid/signup",
            ],
        );

        // --check keeps working with or without the flags.
        assert!(parse(&args(&["--check"])).unwrap().check);
        assert!(parse(&args(&["--check", "--require-email", "--registration-url", "https://example.invalid/register"])).unwrap().check);

        // Invalid URLs and incompatible modes are rejected cleanly.
        for bad in [
            &["--server", "192.0.2.1", "--registration-url"][..],
            &["--server", "192.0.2.1", "--registration-url", "http://example.invalid/register"],
            &["--server", "192.0.2.1", "--registration-url", "file:///etc/passwd"],
            &["--server", "192.0.2.1", "--registration-url", "javascript:alert(1)"],
            &["--server", "192.0.2.1", "--registration-url", "https://"],
            &["--server", "192.0.2.1", "--registration-url", "https://example.invalid/has space"],
            &["--server", "192.0.2.1", "--registration-url", "https://example.invalid/\"quote\""],
            &["--server", "192.0.2.1", "--require-email", "--require-email"],
            &["--server", "192.0.2.1", "--registration-url", "https://a.invalid", "--registration-url", "https://b.invalid"],
            &["--tcpip", "--require-email"],
            &["--tcpip", "--registration-url", "https://example.invalid/register"],
            &["--d2r", "--require-email"],
            &["--console", "--require-email"],
            &["--id", "acc", "--charslot", "1", "--registration-url", "https://example.invalid/register"],
        ] {
            assert!(parse(&args(bad)).is_err(), "expected error for {bad:?}");
        }
    }

    #[test]
    fn realm_proof_ca_and_server_name_parse_validate_and_forward() {
        let gw34 = parse(&args(&[
            "--server", "127.0.0.1",
            "--in-window",
            "--rust-gateway",
            "--d2r",
            "--realm-terror-zones",
            "--shared-stash",
            "--realm-proof-ca", "C:\\Local\\tls\\cert.pem",
            "--realm-proof-server-name", "localhost",
        ]))
        .expect("3.4 gateway with realm proof CA");
        assert_eq!(
            in_window_args(&gw34),
            [
                "--rust-gateway",
                "--d2r",
                "--realm-terror-zones",
                "--shared-stash",
                "realm",
                "--server", "127.0.0.1",
                "--realm-proof-ca", "C:\\Local\\tls\\cert.pem",
                "--realm-proof-server-name", "localhost",
            ]
        );

        let gw114 = parse(&args(&[
            "--server", "127.0.0.1",
            "--in-window",
            "--rust-gateway",
            "--realm-proof-ca", "/tmp/local ca/cert.pem",
            "--realm-proof-server-name", "localhost",
        ]))
        .expect("1.14d gateway with realm proof CA");
        assert_eq!(
            in_window_args(&gw114),
            [
                "--rust-gateway",
                "realm",
                "--server", "127.0.0.1",
                "--realm-proof-ca", "/tmp/local ca/cert.pem",
                "--realm-proof-server-name", "localhost",
            ]
        );

        for bad in [
            &["--server", "127.0.0.1", "--realm-proof-ca"][..],
            &["--server", "127.0.0.1", "--realm-proof-ca", "   "],
            &["--server", "127.0.0.1", "--realm-proof-ca", "--in-window"],
            &["--server", "127.0.0.1", "--realm-proof-server-name", "localhost"],
            &["--server", "127.0.0.1", "--realm-proof-ca", "a.pem", "--realm-proof-ca", "b.pem"],
            &["--server", "127.0.0.1", "--realm-proof-ca", "a.pem", "--realm-proof-server-name", "bad host"],
            &["--tcpip", "--realm-proof-ca", "a.pem"],
            &["--d2r", "--realm-proof-ca", "a.pem"],
        ] {
            assert!(parse(&args(bad)).is_err(), "expected error for {bad:?}");
        }
    }
}
