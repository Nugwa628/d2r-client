//! tcpip-warm-server: the client's one warm d2-server process (`serve-control`, protocol 1; [`super::control`]).
//!
//! Loading server data takes several seconds, so the TCP/IP
//! worker starts ONE `d2-server serve-control --data-dir DIR --data d2r|legacy [--d2r [--shared-stash]]` when the window opens without a
//! gateway (`d2r-client realm` without `--server`: the TCP/IP game, the Offline tab at once) and keeps it warm for
//! the whole session. Each Play or Host is a `host` command on that process.
//! Each game ends with a `stop-host` (or the game's own end), and the window's end a `shutdown`.
//!
//! - Ready: the data load ends with `ready`. A `host` sent before it waits in the server; the worker shows the load
//!   in the start status ([`Waiting::Loading`]).
//! - Saves: the server writes no files; the player's own connection carries each save (0xB3, written back by
//!   `crate::open_game`), and the `save` and `player left` events confirm it. After the game the worker waits
//!   for the client's 0x06, then for the server's `player left` of the character (its leave save was handed over),
//!   and only then ends the game gently ([`Warm::stop_host`]): a private game (one seat) ends by itself
//!   (`host-ended last-player-left`); a public one gets `stop-host` (every remaining player gets 0xB0, its save and
//!   0x06). A kill is the last resort and loses the remaining players' progress since their last save.
//! - Crash: a process that ends on its own is started again after [`Timing::respawn_delay`], at most
//!   [`Timing::respawn_budget`] times per [`Timing::respawn_window`]; a Play or Host click always starts it again.
//!   A data or protocol error is not retried by itself (it would fail again).
//! - Client end: [`Warm::shutdown`] (`shutdown`, stdin closed, `bye`, exit 0). If the client dies instead, its end of
//!   stdin closes and the server ends any game in order and exits by itself (contract: stdin EOF and a broken event
//!   pipe end the host in order). So the process is NOT in a kill-on-close job: a kill would lose the remaining
//!   players' saves. The server has no console (CREATE_NO_WINDOW).

use std::collections::VecDeque;
use std::io::{self, BufRead as _, Write as _};
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::process::{Command as OsCommand, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, TryRecvError};
use std::time::{Duration, Instant};

use d2r_client_core::diag;
use crate::mods::theorycrafter;
use super::control::{self, Command, Event, GameSpec, ParseError};

/// Ephemeral TLS 1.3 realm-proof credentials passed to `d2-server serve-control`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::realm_ui) enum HostProofTls {
    /// No `--realm-proof-cert`/`--realm-proof-key` (test runs without a prepared login or `--no-realm-proof`).
    #[default]
    Disabled,
    /// Ephemeral cert/key PEM files under the client's data directory; deleted on drop.
    Ready(Arc<crate::realm_proof::EphemeralHostCertFiles>),
    /// Fail closed when ephemeral identity setup failed.
    Failed(String),
}

/// Where the server binary and its game data are.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct ServerConfig {
    pub exe: PathBuf,
    /// `legacy` or `d2r`
    pub data: String,
    pub data_dir: PathBuf,
    /// how long the data load may take before `ready`
    pub ready_timeout: Duration,
    /// Ephemeral TLS 1.3 realm-proof identity forwarded to `d2-server serve-control`.
    pub realm_proof_tls: HostProofTls,
}

/// The data source is independent of the rules. Check the effective config on
/// every spawn, including respawns and overrides from the environment.
fn server_args(
    config: &ServerConfig,
    d2r: bool,
    shared_stash: bool,
    mods: &crate::mods::ServerModArgs,
) -> Result<Vec<String>, String> {
    if shared_stash && !d2r {
        return Err("--shared-stash requires --d2r".into());
    }
    if d2r && config.data != "d2r" {
        return Err("--d2r requires --server-data d2r".into());
    }
    #[cfg(not(windows))]
    if config.data_dir.as_os_str().is_empty() {
        return Err(super::NO_DATA_DIR.into());
    }
    let dir = config.data_dir.display().to_string();
    let reserved = [
        "--d2r",
        "--shared-stash",
        "--mods-dir",
        "--no-mods",
        "--realm-proof-cert",
        "--realm-proof-key",
        "--realm-proof-bans",
        "--realm-proof-ttl",
        "--realm-proof-login-limit",
    ];
    if reserved.iter().any(|&flag| dir == flag || config.data == flag) {
        return Err("invalid server data path or source".into());
    }
    if let crate::mods::ServerModArgs::ModsDir(mods_dir) = mods {
        let mods_str = mods_dir.display().to_string();
        if mods_str.trim().is_empty() || reserved.iter().any(|&flag| mods_str == flag) {
            return Err("invalid server mods directory".into());
        }
    }
    let mut args = vec!["serve-control".into(), "--data-dir".into(), dir, "--data".into(), config.data.clone()];
    if d2r {
        args.push("--d2r".into());
        if shared_stash {
            args.push("--shared-stash".into());
        }
    }
    match &config.realm_proof_tls {
        HostProofTls::Disabled => {}
        HostProofTls::Ready(files) => {
            args.push("--realm-proof-cert".into());
            args.push(files.cert_path().display().to_string());
            args.push("--realm-proof-key".into());
            args.push(files.key_path().display().to_string());
        }
        HostProofTls::Failed(err) => {
            return Err(format!("TCP/IP realm-proof TLS setup failed: {err}"));
        }
    }
    mods.push_cli_args(&mut args);
    Ok(args)
}

/// The hosted game of one Play or Host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct HostSpec {
    pub bind: SocketAddrV4,
    /// 1 to 8
    pub seats: u8,
    pub game: GameSpec,
}

/// A 1 to 15 byte printable game name from the character's name.
pub(in crate::realm_ui) fn game_name(character: &str) -> String {
    let name: String = character.chars().filter(|c| c.is_ascii_graphic()).take(15).collect();
    if name.is_empty() { "TCPIP".into() } else { name }
}

/// What the server's pipes said.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum Output {
    Event(Event),
    /// a stdout line that is not an event (logged, ignored)
    Bad(String, ParseError),
    /// a stderr log line
    Log(String),
}

/// The process side the state machine drives (the real child, or a test double).
pub(in crate::realm_ui) trait Process {
    /// Writes one command line.
    fn send(&mut self, line: &str) -> io::Result<()>;
    fn close_stdin(&mut self);
    fn try_wait(&mut self) -> io::Result<Option<i32>>;
    fn kill(&mut self) -> io::Result<()>;
}

/// Starts a server process: the process and its output.
pub(in crate::realm_ui) trait Launch {
    type P: Process;
    fn launch(&mut self) -> Result<(Self::P, Receiver<Output>), String>;
}

/// Why the server is not running.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum Down {
    NotStarted,
    Spawn(String),
    /// `error {code: data}`: the data cannot be read (exit 1)
    Data(String),
    /// `ready` with another protocol than [`control::PROTOCOL`]
    Protocol(u64),
    /// it ended on its own: the exit code
    Exited(Option<i32>),
    Killed,
    Shutdown,
}

impl Down {
    /// Started again by itself ([`Warm::tick`]).
    fn respawns(&self) -> bool {
        matches!(self, Self::Exited(_) | Self::Killed)
    }
}

/// What the warm server is doing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum Phase {
    /// started, reading its data
    Loading,
    Idle,
    Hosting { id: String, addr: String },
    Down(Down),
}

/// The `ready` facts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct ReadyInfo {
    pub server: String,
    pub data: String,
    pub data_build: Option<u64>,
    pub load_ms: u64,
    /// from the spawn to `ready`, as the client saw it
    pub after: Duration,
}

/// One player's use of a seat, from joining until the matching departure.
/// The same seat and name can both be reused while another player keeps the game open.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Visit {
    seat: u8,
    name: String,
    sent: usize,
    departure: Option<String>,
}

impl Visit {
    fn matches(&self, name: &str, exact: bool) -> bool {
        if exact { self.name == name } else { self.name.eq_ignore_ascii_case(name) }
    }
}

/// What the events of one hosted game said.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::realm_ui) struct GameLog {
    pub id: String,
    pub listening: Option<String>,
    pub joined: Vec<String>,
    visits: Vec<Visit>,
    /// (name, cause)
    pub left: Vec<(String, String)>,
    /// (name, bytes, reason)
    pub saves: Vec<(String, u64, String)>,
    /// `host-ended` reason
    pub ended: Option<String>,
}

impl GameLog {
    // The full event history is useful for diagnostics, even for refused hosts.
    pub fn saves_of(&self, name: &str) -> usize {
        self.saves.iter().filter(|(n, ..)| n.eq_ignore_ascii_case(name)).count()
    }

    fn join(&mut self, seat: u8, name: &str) {
        self.joined.push(name.into());
        self.visits.push(Visit {
            seat,
            name: name.into(),
            sent: 0,
            departure: None,
        });
    }

    fn leave(&mut self, seat: u8, name: &str, cause: &str) {
        self.left.push((name.into(), cause.into()));
        if let Some(v) = self
            .visits
            .iter_mut()
            .rev()
            .find(|v| v.departure.is_none() && v.seat == seat && v.name.eq_ignore_ascii_case(name))
        {
            v.departure = Some(cause.into());
        }
    }

    fn save(&mut self, name: &str, bytes: u64, reason: &str) {
        self.saves.push((name.into(), bytes, reason.into()));
        // Save has no seat. The server echoes the spelling used at logon.
        // Never charge an ambiguous send to both seats or to a closed visit.
        let exact = self.visits.iter().any(|v| v.departure.is_none() && v.name == name);
        let mut active = self
            .visits
            .iter_mut()
            .filter(|v| v.departure.is_none() && v.matches(name, exact));
        if let Some(v) = active.next()
            && active.next().is_none()
        {
            v.sent += 1;
        }
    }

    fn visits_for<'a>(&'a self, name: &'a str) -> impl DoubleEndedIterator<Item = &'a Visit> {
        let exact = self.visits.iter().any(|v| v.name == name);
        self.visits.iter().filter(move |v| v.matches(name, exact))
    }

    fn departed(&self, name: &str) -> Option<String> {
        let mut visits = self.visits_for(name).rev();
        let cause = visits.next()?.departure.clone()?;
        // A departure from another seat cannot settle an active namesake.
        (!visits.any(|v| v.departure.is_none())).then_some(cause)
    }

    /// The control stream does not identify which connection is local. Each
    /// completed write requires one send in a single visit. If multiple visits
    /// could be ours, only a shortfall common to all of them is established.
    pub fn local_sends(&self, name: &str, written: usize) -> usize {
        let mut visits = self.visits_for(name).map(|v| v.sent);
        let Some(first) = visits.next() else {
            return self.saves_of(name);
        };
        std::iter::once(first)
            .chain(visits)
            .filter(|&n| n >= written)
            .min()
            .unwrap_or(first)
    }
}

/// A hosted game: its id and listening address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct Hosted {
    pub id: String,
    pub addr: String,
}

/// The start of a host, for the window's status.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum Waiting {
    /// the server still reads its data (since its spawn)
    Loading(Duration),
    /// ready: the game is being set up
    Hosting,
}

/// Why a host did not start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum HostFailure {
    Down { down: Down, errors: Vec<String> },
    /// `error` for the host: its code (busy, bind, bad-command, internal) and message
    Refused { code: String, message: String },
    Timeout { loading: bool, after: Duration },
}

fn last_error(errors: &[String]) -> String {
    errors.iter().rev().find(|l| !l.trim().is_empty()).map_or(String::new(), |l| format!(": {}", l.trim()))
}

impl HostFailure {
    /// The user's message (AUTHORED English: no installed key names a local server failure).
    pub fn message(&self) -> String {
        match self {
            Self::Down { down, errors } => match down {
                Down::NotStarted | Down::Shutdown => "The game server is not running.".into(),
                Down::Spawn(e) => format!("The game server did not start: {e}"),
                Down::Data(m) => format!("The game server cannot read the game data: {m}"),
                Down::Protocol(p) => format!("The game server speaks control protocol {p}; this client speaks {}.", control::PROTOCOL),
                Down::Exited(Some(c)) => format!("The game server ended with status {c}{}", last_error(errors)),
                Down::Exited(None) => format!("The game server ended{}", last_error(errors)),
                Down::Killed => "The game server was stopped.".into(),
            },
            Self::Refused { code, message } if code == "bind" => format!("The game server cannot use that address: {message}"),
            Self::Refused { code, message } => format!("The game server refused the game ({code}): {message}"),
            Self::Timeout { loading: true, after } => format!("The game server was still loading its data after {} s", after.as_secs()),
            Self::Timeout { loading: false, after } => format!("The game server did not open the game within {} s", after.as_secs()),
        }
    }
}

/// How a game ends: the game's own end, then `stop-host`, then the kill.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct StopPlan {
    /// the wait for `host-ended` without a command (a one-seat game ends with its player's leave)
    pub natural: Duration,
    /// the wait for `host-ended` after `stop-host`
    pub after_stop: Duration,
}

impl StopPlan {
    /// Private Play (one seat): the game ends with the player's leave (`host-ended last-player-left`); `stop-host` if
    /// it does not.
    pub const PRIVATE: Self = Self { natural: Duration::from_secs(10), after_stop: Duration::from_secs(20) };
    /// A public host: other players may still be in the game, so `stop-host` at once: every player gets 0xB0, its
    /// save and 0x06.
    pub const PUBLIC: Self = Self { natural: Duration::ZERO, after_stop: Duration::from_secs(20) };
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum StopOutcome {
    /// `host-ended` without a command: its reason
    Ended(String),
    /// `host-ended` after `stop-host`: its reason
    Stopped(String),
    /// no `host-ended` in time: the process was killed (respawned later)
    Killed,
    /// the process was already gone
    Gone,
}

/// How the player of a game left, as the server saw it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum Departure {
    /// `player left`: its cause
    Left(String),
    /// `host-ended` first: its reason
    Ended(String),
    Timeout,
    Gone,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) enum ShutdownOutcome {
    /// `bye`, then the exit code
    Bye(Option<i32>),
    /// it exited without `bye`
    Exited(Option<i32>),
    Killed,
    NotRunning,
}

/// The waits of the state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::realm_ui) struct Timing {
    pub poll: Duration,
    /// `host` to `listening` on a ready server (Linux 0.1 to 0.3 s)
    pub host_timeout: Duration,
    pub respawn_delay: Duration,
    pub respawn_budget: usize,
    pub respawn_window: Duration,
    /// how often [`Waiting::Loading`] is reported
    pub report_every: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            poll: Duration::from_millis(50),
            host_timeout: Duration::from_secs(30),
            respawn_delay: Duration::from_secs(2),
            respawn_budget: 3,
            respawn_window: Duration::from_secs(600),
            report_every: Duration::from_secs(1),
        }
    }
}

struct Run<P> {
    process: P,
    output: Receiver<Output>,
    started: Instant,
    bye: bool,
}

/// The warm server and its state machine.
pub(in crate::realm_ui) struct Warm<L: Launch> {
    launch: L,
    run: Option<Run<L::P>>,
    phase: Phase,
    ready: Option<ReadyInfo>,
    game: Option<GameLog>,
    next_id: u64,
    errors: VecDeque<String>,
    respawns: VecDeque<Instant>,
    retry_at: Option<Instant>,
    respawn_budget_logged: bool,
    shutting_down: bool,
    /// the last process end: its exit code and whether `bye` came first
    last_exit: Option<(Option<i32>, bool)>,
    ready_timeout: Duration,
    pub timing: Timing,
    /// ids of [`Warm::command`] commands and the events they caused (the last 64), for a later command lane
    commands: VecDeque<String>,
    replies: VecDeque<Event>,
    /// The mods of this client that have a part in the server and are on.
    mods: Vec<&'static str>,
}

impl<L: Launch> Warm<L> {
    pub fn new(launch: L, ready_timeout: Duration) -> Self {
        Self {
            launch,
            run: None,
            phase: Phase::Down(Down::NotStarted),
            ready: None,
            game: None,
            next_id: 0,
            errors: VecDeque::new(),
            respawns: VecDeque::new(),
            retry_at: None,
            respawn_budget_logged: false,
            shutting_down: false,
            last_exit: None,
            ready_timeout,
            timing: Timing::default(),
            commands: VecDeque::new(),
            replies: VecDeque::new(),
            mods: Vec::new(),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn ready_info(&self) -> Option<&ReadyInfo> {
        self.ready.as_ref()
    }

    /// The events of the current (or last) game.
    pub fn game(&self) -> Option<&GameLog> {
        self.game.as_ref()
    }

    /// Starts the process (a running one is kept).
    pub fn start(&mut self) {
        if self.run.is_some() {
            return;
        }
        self.shutting_down = false;
        self.respawn_budget_logged = false;
        self.game = None;
        self.commands.clear();
        self.replies.clear();
        self.ready = None;
        self.errors.clear();
        match self.launch.launch() {
            Ok((process, output)) => {
                self.run = Some(Run { process, output, started: Instant::now(), bye: false });
                self.phase = Phase::Loading;
                diag::emit_stderr(diag::Category::Server, diag::Level::Info, "warm d2-server spawned");
            }
            Err(e) => {
                eprintln!("tcpip-ui: the game server did not start: {e}");
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Error,
                    &format!("warm d2-server spawn failed: {}", diag::redact_path(Path::new(&e))),
                );
                self.phase = Phase::Down(Down::Spawn(e));
            }
        }
    }

    fn new_id(&mut self) -> String {
        self.next_id += 1;
        format!("g{}", self.next_id)
    }

    fn send(&mut self, command: &Command) -> io::Result<()> {
        let Some(run) = self.run.as_mut() else { return Err(io::ErrorKind::NotConnected.into()) };
        let line = command.line();
        eprintln!("tcpip-ui: to d2-server: {line}");
        run.process.send(&line)
    }

    /// Tells which mods the server has to run. It reads them only at its start, so a server with others is replaced.
    pub fn use_mods(&mut self, mods: Vec<&'static str>, wait: Duration) {
        if self.mods == mods {
            return;
        }
        self.mods = mods;
        if self.run.is_some() {
            self.shutdown(wait);
            self.start();
        }
    }

    /// Sends any other command object, for commands the server gets later. Without a string `id` it gets a fresh one (`c<n>`);
    /// returns the id. The events with that id are kept for [`Warm::replies`]; the state machine ignores them.
    pub fn command(&mut self, mut command: serde_json::Value) -> io::Result<String> {
        let Some(object) = command.as_object_mut().filter(|o| o.get("cmd").is_some_and(serde_json::Value::is_string)) else {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a command is an object with a string `cmd`"));
        };
        let id = match object.get("id").and_then(serde_json::Value::as_str) {
            Some(id) => id.to_string(),
            None => {
                self.next_id += 1;
                let id = format!("c{}", self.next_id);
                object.insert("id".into(), id.clone().into());
                id
            }
        };
        self.send(&Command::Raw(command))?;
        self.commands.push_back(id.clone());
        if self.commands.len() > 64 {
            self.commands.pop_front();
        }
        Ok(id)
    }

    /// Takes the events that the [`Warm::command`] with this id caused so far (after [`Warm::tick`] or a wait).
    pub fn replies(&mut self, id: &str) -> Vec<Event> {
        let (mine, rest): (Vec<Event>, Vec<Event>) = std::mem::take(&mut self.replies).into_iter().partition(|e| e.id() == Some(id));
        self.replies = rest.into();
        mine
    }

    fn game_mut(&mut self, id: Option<&str>) -> Option<&mut GameLog> {
        self.game.as_mut().filter(|g| id == Some(g.id.as_str()))
    }

    /// Applies one output; returns its event.
    fn apply(&mut self, output: Output) -> Option<Event> {
        let event = match output {
            Output::Event(e) => e,
            Output::Bad(line, e) => {
                eprintln!("tcpip-ui: d2-server printed a line that is not an event ({e:?}): {line}");
                return None;
            }
            Output::Log(line) => {
                self.errors.push_back(line);
                if self.errors.len() > 20 {
                    self.errors.pop_front();
                }
                return None;
            }
        };
        match &event {
            Event::Ready { protocol, server, data, data_build, load_ms } => {
                let after = self.run.as_ref().map_or(Duration::ZERO, |r| r.started.elapsed());
                if *protocol != control::PROTOCOL {
                    eprintln!("tcpip-ui: d2-server {server} speaks control protocol {protocol}, not {}: shut down", control::PROTOCOL);
                    diag::emit_stderr(
                        diag::Category::Server,
                        diag::Level::Error,
                        &format!(
                            "warm d2-server protocol mismatch: got={protocol} expected={}",
                            control::PROTOCOL
                        ),
                    );
                    self.phase = Phase::Down(Down::Protocol(*protocol));
                    if let Some(run) = self.run.as_mut() {
                        let _ = run.process.send(&Command::Shutdown.line());
                        run.process.close_stdin();
                    }
                    self.shutting_down = true;
                } else {
                    eprintln!("tcpip-ui: game server {server} ready after {} ms (its load {load_ms} ms, data {data} build {data_build:?})", after.as_millis());
                    diag::emit_stderr(
                        diag::Category::Server,
                        diag::Level::Info,
                        &format!(
                            "warm d2-server ready: server={server} data={} build={data_build:?} load_ms={load_ms} after_ms={}",
                            diag::redact_path(Path::new(data)),
                            after.as_millis()
                        ),
                    );
                    self.ready = Some(ReadyInfo { server: server.clone(), data: data.clone(), data_build: *data_build, load_ms: *load_ms, after });
                    if self.phase == Phase::Loading {
                        self.phase = Phase::Idle;
                    }
                }
            }
            Event::Listening { id, addr } => {
                if let Some(g) = self.game_mut(id.as_deref()) {
                    g.listening = Some(addr.clone());
                    let id = g.id.clone();
                    if !matches!(self.phase, Phase::Down(_)) {
                        self.phase = Phase::Hosting { id, addr: addr.clone() };
                    }
                }
                // A timed-out host already has a stop queued. A second stop here could end
                // the next game, since the command id only identifies the reply.
            }
            Event::Joined { id, seat, name, .. } => {
                if let Some(g) = self.game_mut(id.as_deref()) {
                    g.join(*seat, name);
                }
            }
            Event::Left { id, seat, name, cause } => {
                if let Some(g) = self.game_mut(id.as_deref()) {
                    g.leave(*seat, name, cause);
                }
            }
            Event::Save { id, name, bytes, reason } => {
                if let Some(g) = self.game_mut(id.as_deref()) {
                    g.save(name, *bytes, reason);
                }
            }
            Event::HostEnded { id, reason } => {
                if let Some(g) = self.game_mut(id.as_deref()) {
                    g.ended = Some(reason.clone());
                }
                if matches!(&self.phase, Phase::Hosting { id: h, .. } if id.as_deref() == Some(h.as_str())) {
                    self.phase = Phase::Idle;
                }
            }
            Event::Error { code, message, .. } if code == "data" => {
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Error,
                    &format!("warm d2-server data error: {message}"),
                );
                self.phase = Phase::Down(Down::Data(message.clone()));
            }
            Event::Bye => {
                if let Some(run) = self.run.as_mut() {
                    run.bye = true;
                }
            }
            Event::Game { .. } | Event::Prepared { .. } | Event::Error { .. } | Event::Status { .. } | Event::Created { .. } | Event::Other { .. } => {}
        }
        if event.id().is_some_and(|id| self.commands.iter().any(|c| c == id)) {
            self.replies.push_back(event.clone());
            if self.replies.len() > 64 {
                self.replies.pop_front();
            }
        }
        Some(event)
    }

    /// The process's end: Some(exit code) once it is gone (the run is dropped).
    fn check_exit(&mut self) -> Option<(Option<i32>, bool)> {
        let run = self.run.as_mut()?;
        let code = match run.process.try_wait() {
            Ok(None) => return None,
            Ok(Some(code)) => Some(code),
            Err(_) => None,
        };
        // the last lines may still be in the channel
        while let Some(o) = self.run.as_ref().and_then(|r| r.output.try_recv().ok()) {
            self.apply(o);
        }
        let bye = self.run.take().is_some_and(|r| r.bye);
        self.last_exit = Some((code, bye));
        if let Phase::Hosting { .. } | Phase::Idle | Phase::Loading = self.phase {
            self.phase = Phase::Down(if self.shutting_down { Down::Shutdown } else { Down::Exited(code) });
        }
        if let Phase::Down(d) = &self.phase {
            eprintln!("tcpip-ui: game server exited with {code:?} ({d:?}){}", if bye { " after bye" } else { "" });
            if self.shutting_down {
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Info,
                    &format!("warm d2-server exited during shutdown: code={code:?} bye={bye}"),
                );
            } else {
                let tail = self
                    .errors
                    .iter()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .map_or(String::new(), |l| format!(" detail={}", l.trim()));
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Error,
                    &format!("warm d2-server unexpected exit: code={code:?} bye={bye} state={d:?}{tail}"),
                );
            }
        }
        Some((code, bye))
    }

    /// One output (waiting up to `wait`), applied; None on silence. Notices the process's end.
    fn pump(&mut self, wait: Duration) -> Option<Event> {
        let received = self.run.as_ref().map(|r| r.output.recv_timeout(wait));
        match received {
            None => {
                std::thread::sleep(wait);
                None
            }
            Some(Ok(o)) => self.apply(o),
            Some(Err(RecvTimeoutError::Timeout)) => {
                self.check_exit();
                None
            }
            Some(Err(RecvTimeoutError::Disconnected)) => {
                // both pipes ended: the process is ending
                if self.check_exit().is_none() {
                    std::thread::sleep(wait);
                }
                None
            }
        }
    }

    /// Applies what is waiting, without blocking.
    fn drain(&mut self) {
        loop {
            let next = self.run.as_ref().map(|r| r.output.try_recv());
            match next {
                Some(Ok(o)) => {
                    self.apply(o);
                }
                Some(Err(TryRecvError::Empty | TryRecvError::Disconnected)) | None => break,
            }
        }
        self.check_exit();
    }

    /// The worker's idle step: applies the output, notices a crash and starts the server again (with a budget).
    pub fn tick(&mut self) {
        self.drain();
        let Phase::Down(down) = &self.phase else {
            self.retry_at = None;
            return;
        };
        if !down.respawns() || self.shutting_down {
            return;
        }
        let now = Instant::now();
        let retry_at = *self.retry_at.get_or_insert(now + self.timing.respawn_delay);
        if now < retry_at {
            return;
        }
        while self.respawns.front().is_some_and(|t| now.duration_since(*t) > self.timing.respawn_window) {
            self.respawns.pop_front();
        }
        if self.respawns.len() >= self.timing.respawn_budget {
            if !self.respawn_budget_logged {
                self.respawn_budget_logged = true;
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Warn,
                    &format!(
                        "warm d2-server respawn budget exhausted ({}/{})",
                        self.respawns.len(),
                        self.timing.respawn_budget
                    ),
                );
            }
            return; // a Play or Host click still starts it
        }
        eprintln!("tcpip-ui: the game server ended ({down:?}): started again");
        diag::emit_stderr(
            diag::Category::Server,
            diag::Level::Warn,
            &format!(
                "warm d2-server respawning ({}/{}) after {down:?}",
                self.respawns.len() + 1,
                self.timing.respawn_budget
            ),
        );
        self.respawns.push_back(now);
        self.retry_at = None;
        self.start();
    }

    /// Hosts `spec`: Ok once the server listens. `on_wait` hears the load and the start (the window's status).
    pub fn host(&mut self, spec: &HostSpec, on_wait: &mut dyn FnMut(Waiting)) -> Result<Hosted, HostFailure> {
        self.drain();
        if let Phase::Hosting { id, .. } = self.phase.clone() {
            // a game left from before (its stop did not finish): end it first
            eprintln!("tcpip-ui: the game {id} still runs: stopped before the next");
            self.stop_host(&id, StopPlan::PUBLIC);
        }
        if let Phase::Down(down) = &self.phase {
            if !matches!(down, Down::NotStarted) {
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Info,
                    &format!("warm d2-server restarting on demand after {down:?}"),
                );
            }
            // a click always starts the server again
            self.start();
        }
        if let Phase::Down(down) = &self.phase {
            return Err(HostFailure::Down { down: down.clone(), errors: self.errors.iter().cloned().collect() });
        }
        let id = self.new_id();
        self.game = Some(GameLog { id: id.clone(), ..GameLog::default() });
        let command = Command::Host { id: id.clone(), listen: spec.bind, seats: spec.seats, game_seed: None, game: Some(spec.game.clone()) };
        if self.send(&command).is_err() {
            // the process is gone (its stdin broke): it reports below
            self.check_exit();
        }
        let started = Instant::now();
        let mut loading = self.phase == Phase::Loading;
        let mut deadline = started + if loading { self.ready_timeout } else { self.timing.host_timeout };
        let mut reported: Option<Instant> = None;
        if !loading {
            on_wait(Waiting::Hosting);
        }
        loop {
            if loading {
                if self.phase != Phase::Loading {
                    loading = false;
                    deadline = Instant::now() + self.timing.host_timeout;
                    on_wait(Waiting::Hosting);
                } else if reported.is_none_or(|r| r.elapsed() >= self.timing.report_every) {
                    reported = Some(Instant::now());
                    on_wait(Waiting::Loading(self.run.as_ref().map_or(Duration::ZERO, |r| r.started.elapsed())));
                }
            }
            match self.pump(self.timing.poll) {
                Some(Event::Listening { id: Some(i), addr }) if i == id => {
                    diag::record(
                        diag::Category::Server,
                        diag::Level::Info,
                        &format!("warm d2-server listening id={id} addr={}", diag::redact_text(&addr)),
                    );
                    return Ok(Hosted { id, addr });
                }
                Some(Event::Error { id: Some(i), code, message }) if i == id => {
                    diag::emit_stderr(
                        diag::Category::Server,
                        diag::Level::Warn,
                        &format!("warm d2-server host refused id={id} code={code}: {message}"),
                    );
                    return Err(HostFailure::Refused { code, message });
                }
                _ => {}
            }
            if let Phase::Down(down) = &self.phase {
                return Err(HostFailure::Down { down: down.clone(), errors: self.errors.iter().cloned().collect() });
            }
            if Instant::now() >= deadline {
                // Commands run in order, even during preload. Cancel once before any retry.
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Warn,
                    &format!(
                        "warm d2-server host timeout id={id} loading={loading} after_ms={}",
                        started.elapsed().as_millis()
                    ),
                );
                self.game = None;
                let _ = self.send(&Command::StopHost { id });
                return Err(HostFailure::Timeout { loading, after: started.elapsed() });
            }
        }
    }

    /// Asks the warm server (started when down) for a level-one starter built from its loaded mod tables.
    pub fn create_character(&mut self, name: &str, class: u8, edition: u8, wait: Duration) -> Result<Vec<u8>, String> {
        crate::warlock_writer::check_edition_class(edition, class)?;
        if !crate::ruleset::edition_available(edition) {
            return Err(crate::ruleset::ROTW_UNAVAILABLE.into());
        }
        self.drain();
        if matches!(self.phase, Phase::Down(_)) {
            self.start();
        }
        if let Phase::Down(down) = &self.phase {
            return Err(format!("The game server is not running ({down:?})."));
        }
        let command = control::create_character_command(name, class, edition);
        let id = self.command(command).map_err(|e| format!("The game server did not take the request: {e}"))?;
        let answered = |warm: &Self| warm.replies.iter().any(|e| e.id() == Some(id.as_str()));
        if !self.wait_until(wait, |warm, _| answered(warm)) {
            return Err(match &self.phase {
                Phase::Down(down) => format!("The game server stopped before it answered ({down:?})."),
                _ => "The game server did not answer in time.".into(),
            });
        }
        match self.replies(&id).into_iter().next() {
            Some(Event::Created { name: made, class: kind, save, .. }) if made == name && kind == class => Ok(save),
            Some(Event::Created { .. }) => Err("The game server built another character than requested.".into()),
            Some(Event::Error { message, .. }) => Err(message),
            _ => Err("The game server answered with an unexpected event.".into()),
        }
    }

    fn ended(&self, id: &str) -> Option<String> {
        self.game.as_ref().filter(|g| g.id == id).and_then(|g| g.ended.clone())
    }

    /// Waits up to `wait` for `done` (checked after every output); false on the timeout or the process's end.
    fn wait_until(&mut self, wait: Duration, mut done: impl FnMut(&Self, Option<&Event>) -> bool) -> bool {
        let deadline = Instant::now() + wait;
        if done(self, None) {
            return true;
        }
        while Instant::now() < deadline {
            let event = self.pump(self.timing.poll.min(deadline.saturating_duration_since(Instant::now())));
            if done(self, event.as_ref()) {
                return true;
            }
            if self.run.is_none() {
                return false;
            }
        }
        false
    }

    /// Waits for the server's `player left` of `name` in game `id` (its leave save went out before it), or the game's
    /// end.
    pub fn wait_departed(&mut self, id: &str, name: &str, wait: Duration) -> Departure {
        if self.game.as_ref().is_none_or(|g| g.id != id) || self.run.is_none() {
            return Departure::Gone;
        }
        // A previous guest's departure may already be logged while the next
        // join is waiting in the same pipe. Apply the queued events together.
        let deadline = Instant::now() + wait;
        loop {
            self.drain();
            if let Some(cause) = self.game.as_ref().filter(|g| g.id == id).and_then(|g| g.departed(name)) {
                return Departure::Left(cause);
            }
            if let Some(reason) = self.ended(id) {
                return Departure::Ended(reason);
            }
            if self.run.is_none() {
                return Departure::Gone;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Departure::Timeout;
            }
            self.pump(self.timing.poll.min(remaining));
        }
    }

    /// Ends game `id` gently: its own end, then `stop-host`, then the kill.
    pub fn stop_host(&mut self, id: &str, plan: StopPlan) -> StopOutcome {
        self.drain();
        if let Some(reason) = self.ended(id) {
            return StopOutcome::Ended(reason);
        }
        if !matches!(&self.phase, Phase::Hosting { id: hosted, .. } if hosted == id) || self.run.is_none() {
            return StopOutcome::Gone;
        }
        if self.wait_until(plan.natural, |s, _| s.ended(id).is_some()) {
            return StopOutcome::Ended(self.ended(id).unwrap_or_default());
        }
        if self.run.is_none() {
            return StopOutcome::Gone;
        }
        if self.send(&Command::StopHost { id: id.into() }).is_err() {
            self.check_exit();
            return StopOutcome::Gone;
        }
        let mut idle = false;
        let ended = self.wait_until(plan.after_stop, |s, e| {
            // `idle`: no game runs any more (it ended between our wait and the command)
            idle |= matches!(e, Some(Event::Error { id: Some(i), code, .. }) if i == id && code == "idle");
            idle || s.ended(id).is_some()
        });
        if ended {
            return StopOutcome::Stopped(self.ended(id).unwrap_or_else(|| "idle".into()));
        }
        if self.run.is_none() {
            return StopOutcome::Gone;
        }
        eprintln!("tcpip-ui: game {id} did not end within {:?} after stop-host: the server is killed (started again later)", plan.after_stop);
        diag::emit_stderr(
            diag::Category::Server,
            diag::Level::Warn,
            &format!("warm d2-server killed: game {id} stop-host timed out after {:?}", plan.after_stop),
        );
        if let Some(mut run) = self.run.take() {
            let _ = run.process.kill();
        }
        self.phase = Phase::Down(Down::Killed);
        StopOutcome::Killed
    }

    /// The client's end: `shutdown` and stdin closed (any game ends in order), `bye`, the exit; the kill after `wait`.
    pub fn shutdown(&mut self, wait: Duration) -> ShutdownOutcome {
        self.shutting_down = true;
        let Some(run) = self.run.as_mut() else {
            self.phase = Phase::Down(Down::Shutdown);
            return ShutdownOutcome::NotRunning;
        };
        let _ = run.process.send(&Command::Shutdown.line());
        run.process.close_stdin();
        let deadline = Instant::now() + wait;
        self.last_exit = None;
        while self.run.is_some() && Instant::now() < deadline {
            self.pump(self.timing.poll);
        }
        let outcome = match (self.run.take(), self.last_exit) {
            (Some(mut run), _) => {
                eprintln!("tcpip-ui: the game server did not exit within {wait:?} after shutdown: killed");
                diag::emit_stderr(
                    diag::Category::Server,
                    diag::Level::Warn,
                    &format!("warm d2-server killed: shutdown timed out after {wait:?}"),
                );
                let _ = run.process.kill();
                ShutdownOutcome::Killed
            }
            (None, Some((code, true))) => ShutdownOutcome::Bye(code),
            (None, Some((code, false))) => ShutdownOutcome::Exited(code),
            (None, None) => ShutdownOutcome::Exited(None),
        };
        self.phase = Phase::Down(Down::Shutdown);
        outcome
    }
}

impl<L: Launch> Drop for Warm<L> {
    fn drop(&mut self) {
        if self.run.is_some() {
            let _ = self.shutdown(Duration::from_secs(10));
        }
    }
}

/// The real server: `serve-control`, stdin piped (the lifeline), no console window.
pub(in crate::realm_ui) struct Spawner(pub ServerConfig);

pub(in crate::realm_ui) struct Child {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
}

impl Process for Child {
    fn send(&mut self, line: &str) -> io::Result<()> {
        let stdin = self.stdin.as_mut().ok_or(io::ErrorKind::BrokenPipe)?;
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    fn close_stdin(&mut self) {
        drop(self.stdin.take());
    }

    fn try_wait(&mut self) -> io::Result<Option<i32>> {
        Ok(self.child.try_wait()?.map(|s| s.code().unwrap_or(-1)))
    }

    fn kill(&mut self) -> io::Result<()> {
        self.child.kill()?;
        self.child.wait().map(|_| ())
    }
}

#[cfg(test)]
impl Warm<Spawner> {
    pub(in crate::realm_ui) fn server_pid(&self) -> Option<u32> {
        self.run.as_ref().map(|r| r.process.child.id())
    }
}

impl Launch for Spawner {
    type P = Child;

    fn launch(&mut self) -> Result<(Child, Receiver<Output>), String> {
        let config = &self.0;
        let mod_args = crate::mods::active_server_mod_args();
        let args = server_args(config, crate::ruleset::d2r(), crate::ruleset::shared_stash(), &mod_args)?;
        eprintln!("tcpip-ui: starting the warm game server {} {}", config.exe.display(), args.join(" "));
        let mut command = OsCommand::new(&config.exe);
        crate::realm_ui::without_launcher_env(&mut command);
        command.args(&args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt as _;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        let mut child = command.spawn().map_err(|e| format!("{}: {e}", diag::redact_path(&config.exe)))?;
        diag::record(
            diag::Category::Server,
            diag::Level::Info,
            &format!(
                "warm d2-server process pid={} data={} d2r={}",
                child.id(),
                diag::redact_path(Path::new(&config.data)),
                crate::ruleset::d2r()
            ),
        );
        let (tx, rx) = mpsc::channel();
        if let Some(out) = child.stdout.take() {
            let tx = tx.clone();
            let _events = std::thread::Builder::new().name("d2-server events".into()).spawn(move || {
                for line in io::BufReader::new(out).lines().map_while(Result::ok) {
                    eprintln!("d2-server: {line}");
                    // keep draining after the receiver is gone: a full pipe would block the server
                    let _ = tx.send(match control::parse(&line) {
                        Ok(e) => Output::Event(e),
                        Err(e) => Output::Bad(line, e),
                    });
                }
            }).map_err(|e| e.to_string())?;
        }
        if let Some(err) = child.stderr.take() {
            let _log = std::thread::Builder::new().name("d2-server log".into()).spawn(move || {
                for line in io::BufReader::new(err).lines().map_while(Result::ok) {
                    if let Some(message) = theorycrafter::damage::from_log(&line) {
                        theorycrafter::hub::hub().damage(message, Instant::now());
                        continue;
                    }
                    eprintln!("d2-server (log): {line}");
                    let _ = tx.send(Output::Log(line));
                }
            }).map_err(|e| e.to_string())?;
        }
        let stdin = child.stdin.take();
        Ok((Child { child, stdin }, rx))
    }
}

#[cfg(test)]
#[path = "server_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "occupancy_tests.rs"]
mod occupancy_tests;

#[cfg(test)]
mod diag_path_redaction_tests {
    use super::*;

    #[test]
    fn spawner_launch_error_redacts_home_dir_in_exe_path() {
        let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) else {
            return;
        };
        let home_str = PathBuf::from(&home).to_string_lossy().into_owned();
        if home_str.trim_end_matches(['/', '\\']).len() <= 2 {
            return;
        }
        let missing = PathBuf::from(&home).join("definitely-missing-d2-server-diag-test");
        let cfg = ServerConfig {
            exe: missing,
            data: "legacy".into(),
            data_dir: PathBuf::from("/tmp"),
            ready_timeout: Duration::from_secs(1),
            realm_proof_tls: HostProofTls::Disabled,
        };
        let mut spawner = Spawner(cfg);
        let err = match spawner.launch() {
            Ok(_) => panic!("missing server binary should fail to spawn"),
            Err(err) => err,
        };
        assert!(!err.contains(&home_str), "spawn error leaked home dir: {err}");
        assert!(err.starts_with('~'), "expected redacted ~ prefix: {err}");
    }
}
