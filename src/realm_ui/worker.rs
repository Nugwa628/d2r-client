//! The realm worker thread: owns the Battle.net (BNCS) and realm (MCP) sessions for the in-window
//! realm screens. The window thread sends [`Cmd`]s and reads [`Reply`]s; between commands the worker answers
//! Battle.net pings (`BncsSession::pump`), also while the game runs in its own process.
//!
//! The account password lives only in this thread until SID_LOGONRESPONSE2 / SRP is done, then it is dropped.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::Duration;

use d2r_client_core::diag;
use d2r_ui::frontend::character_create::NewCharacter;
use d2r_ui::frontend::chat::ChatLine;
use d2r_ui::frontend::friends::FriendRow;
use d2r_ui::frontend::ladder::{LadderChoice, LadderRow};
use d2r_ui::frontend::lobby::{GameDetailsRow, GameRow, NewGameRequest};
use d2r_ui::frontend::{CharacterRow, RegionOption};
use d2_bnet::bncs_server::{self as bs, chat_event as ev};
use d2_bnet::mcp_client as mc;
use d2_bnet::mcp_server as ms;
use d2_bnet::session::{BncsSession, BncsState, Character, ClassicAuth, Config, GameTicket, McpSession, McpState, NewGame, RealmError, RealmResult, RealmTicket, random_u32};

use crate::realm_proof::QuicTarget;

#[path = "worker_game_return.rs"]
mod game_return;
pub use game_return::{GameGeneration, ReturnTo};
use game_return::{GameReturns, RestoredGame};
use super::entry_timing::{Accepted, Commit};
use super::preview_act::ConfirmedAct;
use super::region_probe::RegionProber;

mod roster_acts;
use roster_acts::RosterActs;

use super::global_chat::{GLOBAL_CHAT_EVENT_FLAG, format_global_chat_line};
use super::refusals::Subject;

#[path = "worker_tcpip.rs"]
#[cfg(test)]
pub(crate) mod tcpip; // The TCP/IP game's worker (no realm)
#[path = "worker_tcpip.rs"]
#[cfg(not(test))]
mod tcpip; // The TCP/IP game's worker (no realm)
pub(super) use tcpip::local_looks;
pub(super) use tcpip::Saves as TcpipSaves;

#[path = "lobby_worker.rs"]
mod lobby_worker; // Lobby members, Join filter, ranks
pub use lobby_worker::{LobbyCmd, LobbyReply};
#[cfg(test)]
pub(super) use lobby_worker::LobbyWorker;

/// The roster size the realm list asks for (the d2r-realm launcher's `LIST_CAPACITY`).
pub const LIST_CAPACITY: u32 = 16;
/// Idle wait between Battle.net pumps.
const IDLE: Duration = Duration::from_millis(250);
/// Send BNCS SID_NULL (0x00) every 180 seconds on the chat connection.
const KEEP_ALIVE: Duration = Duration::from_secs(180);
/// Delay between `SID_LOGONREALMEX` retries when the realm reports `UNAVAILABLE` (`0x80000001`).
const REALM_LOGON_RETRY_INTERVAL: Duration = Duration::from_millis(200);
/// Retry window on post-game return and character reselect while previous game departure commits.
const REALM_LOGON_RETURN_RETRY_BUDGET: Duration = Duration::from_secs(6);
/// Retry window on initial sign-in when a prior game seat is still retiring.
const REALM_LOGON_CONNECT_RETRY_BUDGET: Duration = Duration::from_secs(3);
/// Bounded 0xE5 RegionsCatalog refresh timeout for gateways that have advertised 0xE5 support.
const REGIONS_CATALOG_TIMEOUT: Duration = Duration::from_secs(2);

/// Whether the next SID_NULL is due (`since` = time since the last one). Off: `D2R_REALM_KEEPALIVE=0`.
fn keep_alive_due(since: Duration) -> bool {
    since >= KEEP_ALIVE && keep_alive_on()
}

fn keep_alive_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_REALM_KEEPALIVE").map(|v| v.trim() != "0").unwrap_or(true))
}

/// The QUIC join targets of handed-off games. `GameTicket` and `JoinedGame` stay as LAN and the TCP/IP worker build
/// them, so the target travels beside them, keyed by the game's generation.
#[cfg(feature = "quic")]
static QUIC_TARGETS: std::sync::Mutex<Vec<(GameGeneration, QuicTarget)>> = std::sync::Mutex::new(Vec::new());
/// Older handoffs a window never started are dropped past this many.
#[cfg(feature = "quic")]
const QUIC_TARGETS_KEPT: usize = 4;

#[cfg(feature = "quic")]
fn quic_targets() -> std::sync::MutexGuard<'static, Vec<(GameGeneration, QuicTarget)>> {
    QUIC_TARGETS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(feature = "quic")]
fn stash_quic_target(generation: GameGeneration, target: QuicTarget) {
    let mut targets = quic_targets();
    targets.retain(|(kept, _)| *kept != generation);
    targets.push((generation, target));
    let surplus = targets.len().saturating_sub(QUIC_TARGETS_KEPT);
    targets.drain(..surplus);
}

/// The QUIC join target of the handoff `generation`, once: `None` for TCP, LAN and TCP/IP games.
#[cfg(feature = "quic")]
pub(super) fn take_quic_target(generation: GameGeneration) -> Option<QuicTarget> {
    let mut targets = quic_targets();
    let index = targets.iter().position(|(kept, _)| *kept == generation)?;
    Some(targets.remove(index).1)
}

/// Without the `quic` feature no handoff carries a target.
#[cfg(not(feature = "quic"))]
pub(super) fn take_quic_target(_: GameGeneration) -> Option<QuicTarget> {
    None
}

/// MCP_JOINGAME with the QUIC endpoint beside the unchanged ticket; a QUIC-only session requires the endpoint.
#[cfg(feature = "quic")]
fn join_with_target(mcp: &mut McpSession, name: &str, password: &str) -> RealmResult<(GameTicket, Option<QuicTarget>)> {
    mcp.join_game_ex(name, password)
}

#[cfg(not(feature = "quic"))]
fn join_with_target(mcp: &mut McpSession, name: &str, password: &str) -> RealmResult<(GameTicket, Option<QuicTarget>)> {
    mcp.join_game(name, password).map(|ticket| (ticket, None))
}

/// The gateway address (canonical, fixed per QUIC connection) keying the roster act cache, else the ticket address.
#[cfg(feature = "quic")]
fn session_endpoint(bncs: &BncsSession, ticket: &RealmTicket) -> SocketAddr {
    bncs.quic_conn().map_or(ticket.address, |conn| {
        let peer = conn.remote_address();
        SocketAddr::new(peer.ip().to_canonical(), peer.port())
    })
}

#[cfg(not(feature = "quic"))]
fn session_endpoint(_: &BncsSession, ticket: &RealmTicket) -> SocketAddr {
    ticket.address
}

/// The gateway session `Config` of `server`: its address, the classic auth and the process QUIC policy. Every BNCS
/// session starts here, so no sign-in or account path can dial TCP under a QUIC-only policy.
pub(super) fn gateway_config(server: &str, classic: ClassicAuth) -> RealmResult<Config> {
    let mut config = Config::resolve(server)?;
    config.classic = classic;
    crate::realm_proof::configure_quic_gateway(&mut config, server)?;
    Ok(config)
}

macro_rules! net_log {
    ($($arg:tt)*) => {
        if diag::net_log::is_enabled() {
            diag::net_log::write_line(format!(
                "{} +{}ms {}",
                diag::utc_iso_now(),
                diag::uptime_ms(),
                format_args!($($arg)*)
            ));
        }
    };
}

fn redact_addrs(addrs: &[SocketAddr]) -> String {
    let mut out = String::new();
    for (i, addr) in addrs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&diag::redact_socket_addr(*addr));
    }
    out
}

fn format_region_rtts(rtts: &BTreeMap<String, u16>) -> String {
    let mut out = String::new();
    for (i, (id, ms)) in rtts.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        use std::fmt::Write as _;
        let _ = write!(out, "{id}={ms}ms");
    }
    out
}

/// The region probe's own timeout plus scheduling slack.
const AUTO_REGION_RTT_WAIT: Duration = Duration::from_millis(900);

/// True when Auto has at least two official regions to rank and one of them has no RTT yet.
fn auto_choice_lacks_rtts(catalog: &[ms::RegionBucket], rtts: &BTreeMap<String, u16>) -> bool {
    let mut probeable = catalog
        .iter()
        .filter(|b| b.tier == ms::REGION_TIER_OFFICIAL && !b.player_hosted && !b.probe_addrs.is_empty());
    probeable.clone().count() >= 2 && probeable.any(|b| !rtts.contains_key(&b.region_id))
}

fn best_region_rtt(rtts: &BTreeMap<String, u16>) -> Option<(&str, u16)> {
    rtts.iter()
        .min_by(|(id_a, ms_a), (id_b, ms_b)| (ms_a, id_a).cmp(&(ms_b, id_b)))
        .map(|(id, &ms)| (id.as_str(), ms))
}

/// A short gateway session for one account request, on the transport the process policy allows.
pub(super) fn connect_gateway(server: &str, classic: ClassicAuth) -> RealmResult<BncsSession> {
    let config = gateway_config(server, classic)?;
    let peer = diag::redact_socket_addr(config.server);
    let started = std::time::Instant::now();
    diag::record(
        diag::Category::Net,
        diag::Level::Info,
        &format!("gateway account dial start peer={peer} policy={:?}", config.policy),
    );
    net_log!(
        "gateway account dial start peer={} candidates=[{}] timeout_ms={} policy={:?}",
        peer,
        redact_addrs(config.candidates()),
        config.timeout.as_millis(),
        config.policy
    );
    match BncsSession::connect(config) {
        Ok(bncs) => {
            let transport = if bncs.is_quic() { "quic" } else { "tcp" };
            diag::record(
                diag::Category::Net,
                diag::Level::Info,
                &format!(
                    "gateway account connected transport={transport} peer={peer} elapsed_ms={}",
                    started.elapsed().as_millis()
                ),
            );
            net_log!(
                "gateway account connected transport={} peer={} elapsed_ms={} logon_type={}",
                transport,
                peer,
                started.elapsed().as_millis(),
                bncs.logon_type()
            );
            Ok(bncs)
        }
        Err(e) => {
            let cause = CloseCause::of(&e);
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Warn,
                &format!(
                    "gateway account dial failed peer={peer} cause={cause:?} elapsed_ms={} err={e}",
                    started.elapsed().as_millis()
                ),
            );
            net_log!(
                "gateway account dial failed peer={} cause={:?} elapsed_ms={} err={}",
                peer,
                cause,
                started.elapsed().as_millis(),
                e
            );
            Err(e)
        }
    }
}

fn session_lost(error: &RealmError) -> bool {
    matches!(error, RealmError::Closed | RealmError::Io(_) | RealmError::Wire(_))
}

fn game_unavailable(error: &RealmError) -> bool {
    matches!(error, RealmError::Refused {
        step: "game join", code: ms::result::JOIN_NO_SUCH_GAME, ..
    } | RealmError::Refused {
        step: "game info", code: ms::GAME_INFO_NONE | ms::GAME_LIST_END, ..
    })
}

fn realm_logon_busy(error: &RealmError) -> bool {
    matches!(error, RealmError::Refused { step: "realm logon", code: bs::realm_logon::UNAVAILABLE, .. })
}

/// Wait `delay` before retrying `SID_LOGONREALMEX`, aborting immediately on `Cmd::Quit` or disconnect.
fn wait_realm_logon_retry(
    rx: &Receiver<Cmd>,
    mut later: Option<&mut Vec<Cmd>>,
    delay: Duration,
) -> RealmResult<()> {
    let wake = std::time::Instant::now() + delay;
    loop {
        let remaining = wake.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        match rx.recv_timeout(remaining) {
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => {
                if let Some(queue) = later.as_deref_mut() {
                    queue.clear();
                    queue.push(Cmd::Quit);
                }
                return Err(RealmError::Closed);
            }
            Ok(other) => {
                if let Some(queue) = later.as_deref_mut() {
                    queue.push(other);
                }
            }
            Err(RecvTimeoutError::Timeout) => return Ok(()),
        }
    }
}

/// Retry transient `SID_LOGONREALMEX` `UNAVAILABLE` (`0x80000001`) up to `budget` while pumping BNCS.
fn retry_realm_logon<S, T>(
    state: &mut S,
    rx: &Receiver<Cmd>,
    mut later: Option<&mut Vec<Cmd>>,
    budget: Duration,
    interval: Duration,
    mut attempt: impl FnMut(&mut S) -> RealmResult<T>,
    mut pump: impl FnMut(&mut S, Duration) -> RealmResult<()>,
) -> RealmResult<T> {
    let deadline = std::time::Instant::now() + budget;
    let mut retries = 0u32;
    loop {
        match attempt(state) {
            Ok(value) => {
                if retries > 0 {
                    eprintln!("realm: realm logon succeeded after {retries} retry attempt(s)");
                    diag::emit_stderr(
                        diag::Category::Net,
                        diag::Level::Info,
                        &format!("realm logon succeeded after {retries} retry attempt(s)"),
                    );
                    net_log!("realm logon retry succeeded attempts={}", retries);
                }
                return Ok(value);
            }
            Err(error) if realm_logon_busy(&error) => {
                let remaining = deadline.saturating_duration_since(std::time::Instant::now());
                if remaining.is_zero() {
                    diag::emit_stderr(
                        diag::Category::Net,
                        diag::Level::Error,
                        &format!("realm logon retry budget exhausted after {retries} attempt(s)"),
                    );
                    net_log!("realm logon retry exhausted attempts={}", retries);
                    return Err(error);
                }
                if retries == 0 {
                    eprintln!(
                        "realm: realm logon temporarily unavailable (0x{:08x}); retrying",
                        bs::realm_logon::UNAVAILABLE
                    );
                    diag::emit_stderr(
                        diag::Category::Net,
                        diag::Level::Warn,
                        &format!(
                            "realm logon busy (0x{:08x}); retrying up to {}ms",
                            bs::realm_logon::UNAVAILABLE,
                            budget.as_millis()
                        ),
                    );
                }
                retries += 1;
                let wait = interval.min(remaining);
                net_log!(
                    "realm logon retry attempt={} wait_ms={} remaining_ms={}",
                    retries,
                    wait.as_millis(),
                    remaining.as_millis()
                );
                wait_realm_logon_retry(rx, later.as_deref_mut(), wait)?;
                pump(state, Duration::from_millis(10))?;
            }
            Err(error) => return Err(error),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RegionPreference {
    pub preferred_region: Option<String>,
    pub allow_community: bool,
}

pub enum Cmd {
    CreateCharacter(NewCharacter),
    /// Reconcile the offline roster without retrying a previous write.
    RefreshWarlocks { generation: u64 },
    /// Consume the native offline worker's single-use offer. Never sent to MCP.
    CreateWarlock { generation: u64, profile: d2_gs::d2r::Profile, name: String, class: u8, edition: u8 },
    DeleteCharacter(String),
    ConvertCharacter(String),
    /// MCP_CHARLOGON
    ChooseCharacter(String),
    /// Confirmed Play picker choice. Difficulty is 0 Normal, 1 Nightmare, or 2 Hell.
    PlayPrivate { character: String, difficulty: u8, timing: Option<Commit>, region: RegionPreference },
    PlayPrivateZones { character: String, difficulty: u8, timing: Option<Commit>, terror_zones: bool, region: RegionPreference },
    /// back to character select: a fresh realm logon and MCP session
    BackToCharacters,
    ListGames,
    GameDetails(String),
    /// MCP_CREATEGAME, then the join
    CreateGame(NewGameRequest),
    CreateGameZones { character: String, game: NewGameRequest, terror_zones: bool },
    /// MCP_CANCELGAMECREATE while a create waits in the server's queue
    CancelCreate,
    JoinGame { name: String, password: String, timing: Option<Commit> },
    /// Gameplay has drained. Only the matching active generation can return.
    GameEnded { generation: GameGeneration, confirmed_act: Option<ConfirmedAct> },
    /// SID_CHATCOMMAND: a chat line or a slash command
    Chat(String),
    /// SID_JOINCHANNEL
    JoinChannel(String),
    /// SID_FRIENDSLIST (and again whenever the server announces a friends change)
    Friends,
    /// `/f a account`, then the list
    AddFriend(String),
    /// `/f r account`, then the list
    RemoveFriend(String),
    /// MCP_REQUESTLADDERDATA of the ladder (`super::mcp_ladder_type`) from rank `start`
    Ladder { ladder: LadderChoice, start: u16 },
    Lobby(LobbyCmd),
    /// The answer to the server's e-mail address request (`account`): Some = REGISTER, None = skip
    Email(Option<String>),
    /// Play (private) or Host (public) a TCP/IP game with a local character; difficulty 0 to 2, the
    /// public host's port
    HostTcpip { character: String, difficulty: u8, public: bool, port: u16, terror_zones: bool },
    /// Join the TCP/IP game at `address` (`host[:port]`) with a local character
    JoinTcpip { character: String, address: String },
    Quit,
}

impl std::fmt::Debug for Cmd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::CreateCharacter(c) => f.debug_tuple("CreateCharacter").field(&c.name).finish(),
            Self::RefreshWarlocks { generation } => f.debug_struct("RefreshWarlocks").field("generation", generation).finish(),
            Self::CreateWarlock { generation, name, class, edition, .. } => f
                .debug_struct("CreateWarlock")
                .field("generation", generation)
                .field("name", name)
                .field("class", class)
                .field("edition", edition)
                .finish_non_exhaustive(),
            Self::DeleteCharacter(n) => f.debug_tuple("DeleteCharacter").field(n).finish(),
            Self::ConvertCharacter(n) => f.debug_tuple("ConvertCharacter").field(n).finish(),
            Self::ChooseCharacter(n) => f.debug_tuple("ChooseCharacter").field(n).finish(),
            Self::PlayPrivate { character, difficulty, region, .. } => f
                .debug_struct("PlayPrivate")
                .field("character", character)
                .field("difficulty", difficulty)
                .field("region", region)
                .finish_non_exhaustive(),
            Self::PlayPrivateZones { character, difficulty, terror_zones, region, .. } => f
                .debug_struct("PlayPrivateZones")
                .field("character", character)
                .field("difficulty", difficulty)
                .field("terror_zones", terror_zones)
                .field("region", region)
                .finish_non_exhaustive(),
            Self::BackToCharacters => f.write_str("BackToCharacters"),
            Self::ListGames => f.write_str("ListGames"),
            Self::GameDetails(n) => f.debug_tuple("GameDetails").field(n).finish(),
            Self::CreateGame(g) => f
                .debug_struct("CreateGame")
                .field("name", &g.name)
                .field("has_password", &!g.password.is_empty())
                .finish_non_exhaustive(),
            Self::CreateGameZones { character, game, terror_zones } => f
                .debug_struct("CreateGameZones")
                .field("character", character)
                .field("name", &game.name)
                .field("has_password", &!game.password.is_empty())
                .field("terror_zones", terror_zones)
                .finish_non_exhaustive(),
            Self::CancelCreate => f.write_str("CancelCreate"),
            Self::JoinGame { name, password, .. } => f
                .debug_struct("JoinGame")
                .field("name", name)
                .field("has_password", &!password.is_empty())
                .finish_non_exhaustive(),
            Self::GameEnded { generation, confirmed_act } => {
                f.debug_struct("GameEnded").field("generation", generation).field("confirmed_act", confirmed_act).finish()
            }
            Self::Chat(_) => f.write_str("Chat(..)"),
            Self::JoinChannel(c) => f.debug_tuple("JoinChannel").field(c).finish(),
            Self::Friends => f.write_str("Friends"),
            Self::AddFriend(a) => f.debug_tuple("AddFriend").field(a).finish(),
            Self::RemoveFriend(a) => f.debug_tuple("RemoveFriend").field(a).finish(),
            Self::Ladder { ladder, start } => f.debug_struct("Ladder").field("ladder", ladder).field("start", start).finish(),
            Self::Lobby(cmd) => f.debug_tuple("Lobby").field(cmd).finish(),
            Self::Email(addr) => f.debug_struct("Email").field("provided", &addr.is_some()).finish(),
            Self::HostTcpip { character, difficulty, public, port, terror_zones } => f
                .debug_struct("HostTcpip")
                .field("character", character)
                .field("difficulty", difficulty)
                .field("public", public)
                .field("port", port)
                .field("terror_zones", terror_zones)
                .finish(),
            Self::JoinTcpip { character, address } => f.debug_struct("JoinTcpip").field("character", character).field("address", address).finish(),
            Self::Quit => f.write_str("Quit"),
        }
    }
}

/// One roster character's statstring appearance (the 3D stage's hero, `stage`).
#[derive(Clone, Debug)]
pub struct Look {
    pub name: String,
    /// MCP class, Amazon = 0
    pub class: u8,
    /// the 11 appearance components (0xFF: none)
    pub appearance: [u8; 11],
    /// The 11 statstring item color transform bytes (0xFF: none)
    pub colors: [u8; 11],
    /// Exact active (code, body location) pairs from this local return only.
    /// Empty for realm characters, cold listings and unconfirmed saves.
    pub worn: Vec<(String, String)>,
    /// Last observed game act, falling back to the saved act from the optional Rust gateway.
    pub confirmed_act: Option<ConfirmedAct>,
    /// Local creator eligibility, refreshed with the roster, including fenced returns.
    #[cfg_attr(not(test), allow(dead_code))]
    pub native_terror: Option<[bool; 3]>,
}

/// The one ticket transferred to the game host, with its separate worker return identity.
pub struct JoinedGame {
    pub generation: GameGeneration,
    pub destination: ReturnTo,
    pub ticket: GameTicket,
    pub(super) timing: Option<Accepted>,
    #[cfg(d2r_world_host)]
    pub(super) direct_named_join: bool,
}

impl std::fmt::Debug for JoinedGame {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JoinedGame")
            .field("generation", &self.generation)
            .field("destination", &self.destination)
            .finish_non_exhaustive()
    }
}

/// One committed realm update from the worker. Looks and any refreshed character list
/// travel with the return acknowledgment in one mailbox message.
#[derive(Debug)]
pub struct ReturnedGame {
    restored: RestoredGame,
    looks: Vec<Look>,
    online_editions: Vec<Option<u8>>,
    rows: Option<CharacterRows>,
}

type CharacterRows = Vec<(CharacterRow, u8)>;

impl ReturnedGame {
    pub(crate) fn key(&self) -> (GameGeneration, ReturnTo) { self.restored.key() }

    pub(crate) fn accept(self, expected: (GameGeneration, ReturnTo)) -> Option<AcceptedReturn> {
        (self.key() == expected).then_some(AcceptedReturn(self))
    }

    #[cfg(test)]
    pub(crate) fn fixture(generation: GameGeneration, destination: ReturnTo, looks: Vec<Look>, rows: CharacterRows) -> Self {
        Self::fixture_with_rows(generation, destination, looks, (destination == ReturnTo::CharacterSelect).then_some(rows))
    }

    #[cfg(test)]
    pub(crate) fn fixture_with_rows(generation: GameGeneration, destination: ReturnTo, looks: Vec<Look>, rows: Option<CharacterRows>) -> Self {
        let (restored, rows) = game_return::fixture(generation, destination, rows);
        Self { restored, looks, online_editions: Vec::new(), rows }
    }
}

/// Held by the matching frontend return fence until the reply batch ends.
pub(crate) struct AcceptedReturn(ReturnedGame);

/// Move-only authority for the committed ordinary realm/roster return.
pub(crate) struct CommittedReturn(RestoredGame);

impl AcceptedReturn {
    /// Call at the end of the reply batch. Any private roster must be installed before the
    /// capability is released. The frontend discards the accepted return on Closed.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn commit(self, install: impl FnOnce(Vec<Look>, Option<CharacterRows>)) -> CommittedReturn {
        self.commit_with_editions(|looks, _editions, rows| install(looks, rows))
    }

    pub(crate) fn commit_with_editions(
        self,
        install: impl FnOnce(Vec<Look>, Vec<Option<u8>>, Option<CharacterRows>),
    ) -> CommittedReturn {
        let ReturnedGame { restored, looks, online_editions, rows } = self.0;
        install(looks, online_editions, rows);
        CommittedReturn(restored)
    }
}

impl CommittedReturn {
    pub(crate) fn key(&self) -> (GameGeneration, ReturnTo) { self.0.key() }
}

/// Why the sessions closed, for a screen that words it itself (the sign-in screen).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum CloseCause {
    /// The server refused the account logon with this status (`d2_bnet::bncs_server::logon`).
    AccountLogon { code: u32, info: Option<String> },
    /// The connection failed or closed, or the server did not answer in time.
    Connection,
    #[default]
    Other,
}

impl CloseCause {
    pub fn of(e: &RealmError) -> Self {
        match e {
            RealmError::Refused { step: "account logon", code, info } => Self::AccountLogon { code: *code, info: info.clone() },
            RealmError::Io(_) | RealmError::Timeout { .. } | RealmError::Closed => Self::Connection,
            _ => Self::Other,
        }
    }
}

/// The close of a failed step: its notice for the user and its cause.
fn closed(e: &RealmError, subject: &Subject) -> Reply {
    let cause = CloseCause::of(e);
    eprintln!("d2r-client realm: the realm session closes after {e} ({cause:?})");
    diag::emit_stderr(
        diag::Category::Net,
        diag::Level::Error,
        &format!("realm session closed cause={cause:?} err={e}"),
    );
    net_log!("realm session closed cause={:?} err={}", cause, e);
    Reply::Closed(super::refusals::notice(e, subject), cause)
}

/// A strict read-only rescan. It does not confirm a previous submission.
#[derive(Debug)]
pub struct WarlockRoster {
    pub profile: d2_gs::d2r::Profile,
    pub looks: Vec<Look>,
    pub rows: CharacterRows,
}

/// One reconciled offline roster. Apply its looks and rows together only for
/// the pending generation, then select the exact name.
#[derive(Debug)]
pub struct CreatedWarlock {
    pub name: String,
    pub looks: Vec<Look>,
    pub rows: Vec<(CharacterRow, u8)>,
}

#[derive(Debug)]
pub enum Reply {
    WarlockRefreshed { generation: u64, next: Option<u64>, result: Result<WarlockRoster, String> },
    WarlockReady { generation: u64, profile: Option<d2_gs::d2r::Profile> },
    WarlockCreated { generation: u64, result: Result<CreatedWarlock, String> },
    Status(String),
    /// rows with the highest difficulty each may create
    Characters(Vec<(CharacterRow, u8)>),
    /// Complete current private realm roster in character-list order. Empty clears support.
    RealmTerrorZones(Vec<(String, u8)>),
    /// the roster's appearance, sent just before each `Characters`
    Looks(Vec<Look>),
    /// Per-character native 3.4 editions (`1` Classic, `2` Expansion, `3` RotW), parallel to
    /// `Characters`, sent just before each `Characters` on native realms (empty on legacy realms).
    OnlineEditions(Vec<Option<u8>>),
    CharacterChosen,
    Regions(Vec<RegionOption>),
    Games(Vec<GameRow>),
    Details(GameDetailsRow),
    Joined(JoinedGame),
    /// A restored destination carries its fresh roster whenever it reselected characters.
    GameReturned(ReturnedGame),
    /// the create waits: sent once when it goes out, then whenever MCP_CREATEQUEUE moves the position
    Queued(Option<u32>),
    /// the queued create was cancelled
    CreateCancelled,
    /// a refused or failed step; the screen stays
    Error(String),
    /// the sessions are gone: the notice and its cause
    Closed(String, CloseCause),
    /// new chat history lines
    Chat(Vec<ChatLine>),
    /// the channel the account entered (SID_CHATEVENT channel)
    Channel(String),
    /// SID_GETCHANNELLIST
    Channels(Vec<String>),
    /// the channel's users (show-user and join events, minus leaves)
    Users(Vec<String>),
    /// the signed-in account
    Account(String),
    /// the realm's message of the day (SID_NEWS_INFO, the entry with timestamp 0); empty without one
    Motd(String),
    /// Request MCP_MOTD (0x12) on every lobby entry. Store and log it while its display location is unknown.
    RealmMotd(String),
    Friends(Vec<FriendRow>),
    /// one MCP_REQUESTLADDERDATA answer, every list's entries with their ranks
    Ladder { ladder: LadderChoice, rows: Vec<LadderRow> },
    Lobby(LobbyReply),
    /// The server's e-mail address request during the sign-in (`account`)
    Email(super::account::EmailReply),
}

pub struct Worker {
    pub commands: Sender<Cmd>,
    pub replies: Receiver<Reply>,
    pub thread: Option<JoinHandle<()>>,
}

impl Worker {
    /// `create_account`: SID_CREATEACCOUNT2 first (the headless check's disposable accounts only). `classic`: the
    /// classic SID_AUTH_CHECK (game files and CD keys) for a server that checks it (PvPGN); empty for realmd.
    pub fn spawn(server: String, account: String, password: String, create_account: bool, classic: ClassicAuth) -> Self {
        Self::spawn_with_email_policy(server, account, password, create_account, classic, false)
    }

    pub fn spawn_with_email_policy(server: String, account: String, password: String, create_account: bool, classic: ClassicAuth, require_email: bool) -> Self {
        Self::spawn_with_email(server, account, password, create_account, classic, require_email, None)
    }

    pub fn spawn_with_email(
        server: String,
        account: String,
        password: String,
        create_account: bool,
        classic: ClassicAuth,
        require_email: bool,
        initial_email: Option<String>,
    ) -> Self {
        let (commands, cmd_rx) = mpsc::channel();
        let (reply_tx, replies) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("realm worker".into())
            .spawn(move || run(&server, account, password, create_account, classic, require_email, initial_email, cmd_rx, reply_tx))
            .ok();
        Self { commands, replies, thread }
    }

    pub fn send(&self, cmd: Cmd) {
        let _ = self.commands.send(cmd);
    }

    #[cfg(d2r_world_host)]
    pub(super) fn join_for_witness(&mut self) -> bool {
        let _ = self.commands.send(Cmd::Quit);
        self.thread.take().is_some_and(|thread| thread.join().is_ok())
    }

    /// Stop the worker thread (including any local TCP/IP host) and confirm it joined without panicking.
    pub(super) fn join_cleanly(&mut self) -> bool {
        let _ = self.commands.send(Cmd::Quit);
        self.thread.take().map_or(true, |thread| thread.join().is_ok())
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.commands.send(Cmd::Quit);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// A refusal in the user's words (the step and the server's code).
pub fn describe(e: &RealmError) -> String {
    match e {
        RealmError::Refused { step: "game info", code: ms::GAME_INFO_NONE | ms::GAME_LIST_END, .. } => "The realm has no details for this game.".into(),
        RealmError::Refused { step: "version check", code, info } => version_check_text(*code, info.as_deref()),
        RealmError::Protocol(m) if unsupported_check(m) => unsupported_check_text(m),
        // A local RotW refusal, not a fault of the realm.
        RealmError::Protocol(m) if m == crate::ruleset::ROTW_UNAVAILABLE => m.clone(),
        RealmError::Protocol(m) if crate::realm_proof::is_identity_notice(m) => m.clone(),
        RealmError::Refused { step: "realm identity", code, .. } => crate::realm_proof::realm_identity_refusal_text(*code).to_owned(),
        RealmError::Refused { step, code, info } => match info {
            Some(i) => format!("The realm refused the {step} (code 0x{code:02x}): {i}"),
            None => format!("The realm refused the {step} (code 0x{code:02x})."),
        },
        other => other.to_string(),
    }
}

/// d2-bnet's refusal to answer a version check it does not know (another archive or equation, lockdown, an unknown
/// challenge): only PvPGN's default Lord of Destruction 1.14 check is answered, with no game files.
fn unsupported_check(m: &str) -> bool {
    ["the realm asks for the classic version check", "the realm asks for the lockdown check", "the version challenge for"].iter().any(|p| m.starts_with(p))
}

pub fn unsupported_check_text(m: &str) -> String {
    format!("This realm's version check is not supported: the client answers only the Diablo II: Lord of Destruction 1.14d check of PvPGN realms. Details: {m}")
}

/// A refused SID_AUTH_CHECK (BNETDocs result codes: 0x100-0x102 and 0x0NN the version, 0x200-0x203 the classic CD
/// key, 0x210-0x213 the expansion key). The PvPGN version response identifies Diablo II 1.14d and sends no CD keys.
pub fn version_check_text(code: u32, info: Option<&str>) -> String {
    let info = info.map(str::trim).filter(|i| !i.is_empty());
    let text = match code {
        0x100 => "The realm asks for a newer game version than Diablo II 1.14d.".to_string(),
        0x102 => "The realm asks for an older game version than Diablo II 1.14d.".to_string(),
        0x200..=0x2ff => {
            let key = if code & 0x10 != 0 { "expansion CD key" } else { "classic CD key" };
            let why = match code & 0xf {
                0 => "a valid",
                1 => "an unused",
                2 => "an unbanned",
                3 => "a matching",
                _ => "a",
            };
            format!("The realm asks for {why} {key}. This client does not send CD keys.")
        }
        _ => "The realm did not accept this client's Diablo II 1.14d version answer.".to_string(),
    };
    match info {
        Some(i) => format!("{text} (code 0x{code:03x}: {i})"),
        None => format!("{text} (code 0x{code:03x})"),
    }
}

/// The statstring summary as a character select row. The title is the installed `PlayerTitle` key of the title
/// progression ([`d2r_ui::frontend::title_key`]; the screen shows its word without the name slot).
pub fn row(c: &Character) -> CharacterRow {
    let s = c.summary.as_ref();
    let hardcore = s.is_some_and(|s| s.hardcore());
    // In Diablo II statstrings, bit 0x08 (`FLAG_DIED`) means "has died at least once" on
    // softcore too; ONLY Hardcore characters become permanently dead/unplayable (`offline_roster.rs:77`).
    let dead = hardcore && s.is_some_and(|s| s.dead());
    CharacterRow {
        name: c.name.clone(),
        class: s.map_or(0, |s| s.class),
        level: s.map_or(1, |s| s.level),
        hardcore,
        dead,
        expansion: s.is_some_and(|s| s.expansion()),
        ladder: s.is_some_and(|s| s.ladder()),
        title: s.and_then(|s| d2r_ui::frontend::title_key(s.class, s.expansion(), s.hardcore(), s.title_progression())).map(str::to_string),
    }
}

/// The highest difficulty a character may create: the title progression counts completed difficulties in steps of
/// four (classic) or five (expansion; BNETDocs statstring and The Arreat Summit titles, public documentation).
/// The server still decides (it refuses a game the character may not enter).
pub fn max_difficulty(c: &Character) -> u8 {
    c.summary.as_ref().map_or(0, |s| (s.title_progression() / if s.expansion() { 5 } else { 4 }).min(2))
}

fn private_play_choice(roster: &[Character], name: &str, difficulty: u8) -> RealmResult<((String, u8), u32, Subject)> {
    let c = roster.iter().find(|c| c.name.eq_ignore_ascii_case(name))
        .ok_or(RealmError::Refused { step: "character logon", code: d2_bnet::mcp_server::result::CHAR_NOT_FOUND, info: None })?;
    let summary = c.summary.as_ref().ok_or_else(|| RealmError::Protocol("the selected character has no realm summary".into()))?;
    if summary.hardcore() && summary.dead() {
        return Err(RealmError::Refused { step: "game creation", code: d2_bnet::mcp_server::result::DEAD_HARDCORE, info: None });
    }
    let wire = [mc::difficulty::NORMAL, mc::difficulty::NIGHTMARE, mc::difficulty::HELL];
    let difficulty = wire.get(usize::from(difficulty)).filter(|_| difficulty <= max_difficulty(c))
        .ok_or_else(|| RealmError::Protocol("that difficulty is unavailable for the selected character".into()))?;
    let subject = Subject { name: None, expansion: summary.expansion(), ladder: Some(summary.ladder()), class: Some(summary.class) };
    Ok(((c.name.clone(), summary.class), *difficulty, subject))
}

/// The legacy launcher's unnamed private-game settings (`d2r-realm/launch.rs`), with the
/// confirmed difficulty. The generated name and password are used only on the realm wire.
fn private_game(difficulty: u32, mut random: impl FnMut() -> u32) -> NewGame {
    let mut letters = |count| -> String {
        (0..count).map(|_| {
            let r = random();
            let c = (b'a' + (r % 26) as u8) as char;
            if r & 0x100 != 0 { c.to_ascii_uppercase() } else { c }
        }).collect()
    };
    let name = format!("d2r-{}", letters(5));
    NewGame { difficulty, ..NewGame::normal(&name, &letters(7)) }
}

enum CreateInput {
    Continue,
    Cancel,
    Quit,
}

fn create_input(rx: &Receiver<Cmd>, later: &mut Vec<Cmd>) -> CreateInput {
    let mut input = CreateInput::Continue;
    loop {
        match rx.try_recv() {
            Ok(Cmd::CancelCreate) => input = CreateInput::Cancel,
            Ok(Cmd::Quit) | Err(mpsc::TryRecvError::Disconnected) => {
                later.clear();
                later.push(Cmd::Quit);
                return CreateInput::Quit;
            }
            // A second game request during a create must not run when this one ends.
            Ok(Cmd::CreateGame(_) | Cmd::CreateGameZones { .. } | Cmd::PlayPrivateZones { .. } | Cmd::JoinGame { .. } | Cmd::PlayPrivate { .. } | Cmd::HostTcpip { .. } | Cmd::JoinTcpip { .. }) => {}
            Ok(other) => later.push(other),
            Err(mpsc::TryRecvError::Empty) => return input,
        }
    }
}

fn realm_max_level(native_realm: bool) -> u8 {
    let profile = if native_realm {
        crate::native_profile::data_profile()
    } else {
        d2_tables::DataProfile::Legacy114d
    };
    profile.max_character_level()
}

/// The level range of a game's details. `0xFF` is unrestricted (the create request: BNETDocs MCP_CREATEGAME, PvPGN). realmd enforces no
/// range and sends difference 0 with the highest level present, which its source notes the client shows as one
/// level (open-source server code); with no level (an empty game) there is nothing to show.
fn details_row(name: &str, d: &d2_bnet::mcp_server::GameDetails) -> GameDetailsRow {
    details_row_for(name, d, realm_max_level(crate::ruleset::native_realm()))
}

fn details_row_for(name: &str, d: &d2_bnet::mcp_server::GameDetails, max_level: u8) -> GameDetailsRow {
    let level_range = (d.level_difference != 0xff && d.level > 0)
        .then(|| (d.level.saturating_sub(d.level_difference).max(1), d.level.saturating_add(d.level_difference).min(max_level)));
    let players = d.players.iter().enumerate().map(|(i, p)| (p.clone(), d.classes.get(i).copied().unwrap_or(0), d.levels.get(i).copied().unwrap_or(0))).collect();
    GameDetailsRow { name: name.into(), elapsed_s: d.uptime, level_range, description: d.description.clone(), players }
}

/// Refresh `self.roster` from fresh `SID_ENTERCHAT` /
/// `SID_CHATEVENT` chat statstrings on `ReturnTo::Lobby` and dynamically reload changed Character Select hero
/// appearances on `StageState`. `D2R_LOBBY_APPEARANCE_REFRESH=0` restores the previous frozen behavior.
pub(crate) fn lobby_appearance_refresh_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_LOBBY_APPEARANCE_REFRESH").map_or(true, |v| v.trim() != "0"))
}

/// Update the matching roster entry from a chat statstring (`SID_ENTERCHAT` reply or own `SHOW_USER`/`JOIN`).
/// Returns true if the stored `CharacterSummary` changed.
pub(crate) fn apply_chat_statstring_to_roster(
    roster: &mut [Character],
    fallback_hero: Option<&str>,
    statstring: &[u8],
) -> bool {
    let Some(parsed) = d2_bnet::statstring::parse_chat(statstring) else {
        return false;
    };
    let Some(summary) = parsed.summary else {
        return false;
    };
    let target = parsed
        .character
        .as_deref()
        .filter(|name| !name.is_empty())
        .or(fallback_hero);
    let Some(name) = target else {
        return false;
    };
    let Some(entry) = roster.iter_mut().find(|c| c.name.eq_ignore_ascii_case(name)) else {
        return false;
    };
    if entry.summary.as_ref() == Some(&summary) {
        return false;
    }
    entry.summary = Some(summary);
    true
}

fn send_with_zones(tx: &Sender<Reply>, reply: Reply, opted_in: bool, zones: &[(String, u8)]) {
    let publish = opted_in && matches!(reply, Reply::Characters(_) | Reply::GameReturned(_));
    let _ = tx.send(reply);
    if publish {
        let _ = tx.send(Reply::RealmTerrorZones(zones.to_vec()));
    }
}

fn wait_for_zone_create(
    rx: &Receiver<Cmd>,
    later: &mut Vec<Cmd>,
    timeout: Duration,
    cancelled: &mut bool,
    mut poll: impl FnMut(Duration) -> RealmResult<bool>,
) -> RealmResult<Option<()>> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        match create_input(rx, later) {
            CreateInput::Quit => return Ok(None),
            CreateInput::Cancel => *cancelled = true,
            CreateInput::Continue => {}
        }
        let remaining = deadline.saturating_duration_since(std::time::Instant::now());
        if remaining.is_zero() {
            return Err(RealmError::Timeout { step: "game creation" });
        }
        let result = poll(IDLE.min(remaining));
        if matches!(result, Ok(false)) {
            continue;
        }
        // Esc may have arrived in the same poll as a successful response.
        *cancelled |= !matches!(create_input(rx, later), CreateInput::Continue);
        return match result {
            Err(e) if session_lost(&e) || !*cancelled => Err(e),
            _ if *cancelled => Ok(None),
            _ => Ok(Some(())),
        };
    }
}

/// Match a complete snapshot before exposing any of it. Never bind a partial answer
/// by position or keep a mask from a previous roster.
fn canonical_zones(roster: &[Character], rows: Vec<ms::TerrorCharacter>) -> Vec<(String, u8)> {
    if rows.len() != roster.len() {
        return Vec::new();
    }
    let mut masks = std::collections::HashMap::new();
    for row in rows {
        if row.name.is_empty() || row.mask & !7 != 0 || masks.insert(row.name.to_ascii_lowercase(), row.mask).is_some() {
            return Vec::new();
        }
    }
    roster
        .iter()
        .map(|hero| {
            let mask = masks.remove(&hero.name.to_ascii_lowercase())?;
            Some((hero.name.clone(), mask))
        })
        .collect::<Option<Vec<_>>>()
        .unwrap_or_default()
}

fn validate_zones(
    opted_in: bool,
    rows: &[(String, u8)],
    hero: &(String, u8),
    character: &str,
    difficulty: u8,
    enabled: Option<bool>,
) -> RealmResult<()> {
    match enabled {
        None if !opted_in => Ok(()),
        Some(on)
            if opted_in
                && difficulty < 3
                && hero.0.eq_ignore_ascii_case(character)
                && rows
                    .iter()
                    .any(|(name, mask)| name == &hero.0 && (!on || mask & (1 << difficulty) != 0)) =>
        {
            Ok(())
        }
        _ => Err(RealmError::Protocol(
            "game creation requires a current realm choice for this character and difficulty".into(),
        )),
    }
}

/// Only a known disconnect permits a replacement ticket on the opted-in realm.
/// Probe before sending any roster request. Never replay a partially completed refresh.
fn needs_reopen(dropped: bool, probe: impl FnOnce() -> RealmResult<()>) -> RealmResult<bool> {
    if dropped {
        return Ok(true);
    }
    match probe() {
        Ok(()) => Ok(false),
        Err(e) if session_lost(&e) => {
            eprintln!("realm: the realm closed the MCP connection ({e})");
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Warn,
                &format!("mcp probe detected drop: {e}"),
            );
            net_log!("mcp probe detected drop err={}", e);
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

fn at_character_select(state: McpState, opted_in: bool, chosen: bool) -> bool {
    // CHARLIST2 keeps the previous MCP selection. Back and private returns
    // clear the worker selection until the player explicitly chooses a hero.
    state == McpState::Started || (opted_in && state == McpState::CharacterChosen && !chosen)
}

/// Enforces that Auto (`preferred_region: None`) and official catalog buckets never allow community hosts.
fn sanitize_region_preference(pref: RegionPreference, catalog: &[ms::RegionBucket]) -> (Option<String>, bool) {
    let preferred = pref.preferred_region.filter(|id| mc::is_valid_region_id(id));
    let official_bucket = preferred.as_deref().is_some_and(|id| {
        catalog
            .iter()
            .find(|b| b.region_id == id)
            .is_some_and(|b| b.tier == ms::REGION_TIER_OFFICIAL && !b.player_hosted)
    });
    let allow_community = preferred.is_some() && pref.allow_community && !official_bucket;
    (preferred, allow_community)
}

fn build_region_options(catalog: &[ms::RegionBucket], rtts: &BTreeMap<String, u16>) -> Vec<RegionOption> {
    if catalog.is_empty() {
        return Vec::new();
    }
    let mut official = Vec::new();
    let mut community = Vec::new();
    for bucket in catalog {
        let is_community = bucket.tier == ms::REGION_TIER_COMMUNITY || bucket.player_hosted;
        let option = RegionOption {
            id: Some(bucket.region_id.clone()),
            label: bucket.label.clone(),
            rtt_ms: rtts.get(&bucket.region_id).copied(),
            player_hosted: is_community,
            host_name: bucket.host_name.clone(),
            free_seats: bucket.free_seats,
        };
        if is_community {
            community.push(option);
        } else {
            official.push(option);
        }
    }
    official.sort_by(|a, b| {
        (a.rtt_ms.unwrap_or(u16::MAX), a.label.as_str(), a.id.as_deref().unwrap_or(""))
            .cmp(&(b.rtt_ms.unwrap_or(u16::MAX), b.label.as_str(), b.id.as_deref().unwrap_or("")))
    });
    community.sort_by(|a, b| {
        (a.rtt_ms.unwrap_or(u16::MAX), a.host_name.as_str(), a.label.as_str(), a.id.as_deref().unwrap_or(""))
            .cmp(&(b.rtt_ms.unwrap_or(u16::MAX), b.host_name.as_str(), b.label.as_str(), b.id.as_deref().unwrap_or("")))
    });
    let mut options = Vec::with_capacity(1 + official.len() + community.len());
    options.push(RegionOption::auto());
    options.extend(official);
    options.extend(community);
    options
}

fn build_game_rows_from(
    games: &[(String, u8)],
    meta: &[ms::GameRegionMeta],
    catalog: &[ms::RegionBucket],
    rtts: &BTreeMap<String, u16>,
) -> Vec<GameRow> {
    games
        .iter()
        .map(|(name, players)| match meta.iter().find(|m| m.game_name.eq_ignore_ascii_case(name)) {
            Some(entry) => {
                let region_label = catalog
                    .iter()
                    .find(|b| b.region_id == entry.region_id)
                    .map(|b| b.label.clone())
                    .unwrap_or_else(|| entry.region_id.clone());
                GameRow {
                    name: name.clone(),
                    players: *players,
                    region_label,
                    ping_ms: rtts.get(&entry.region_id).copied(),
                    player_hosted: entry.player_hosted,
                    host_name: entry.host_name.clone(),
                }
            }
            None => GameRow {
                name: name.clone(),
                players: *players,
                ..GameRow::default()
            },
        })
        .collect()
}

struct Realm {
    config: Config,
    bncs: BncsSession,
    mcp: Option<McpSession>,
    roster: Vec<Character>,
    zones: Vec<(String, u8)>,
    chosen: Option<(String, u8)>,
    game_returns: GameReturns,
    /// the realm's title (the chat statstring's first part)
    realm: String,
    preview_acts: RosterActs,
    /// the channel to return to after a game
    channel: Option<String>,
    users: Vec<String>,
    /// the window has read the friends list: friends changes re-read it
    friends_watch: bool,
    lobby: lobby_worker::LobbyWorker,
    /// The realm closed the MCP connection while the character was in a game (PvPGN); the game's
    /// end logs on to the realm again ([`Self::mcp_after_game`]).
    mcp_dropped: bool,
    region_prober: RegionProber,
    region_rtts: BTreeMap<String, u16>,
    supports_regions: bool,
    session_has_catalog: bool,
    last_catalog: Vec<ms::RegionBucket>,
    last_regions_emitted: Vec<RegionOption>,
    last_games: Vec<(String, u8)>,
    last_games_emitted: Vec<GameRow>,
    last_alt_reach_at: Option<std::time::Instant>,
}

impl Realm {
    fn mcp(&self) -> RealmResult<&McpSession> {
        self.mcp.as_ref().ok_or(RealmError::Closed)
    }

    fn mcp_mut(&mut self) -> RealmResult<&mut McpSession> {
        self.mcp.as_mut().ok_or(RealmError::Closed)
    }

    #[cfg(test)]
    fn connect(server: &str, account: &str, password: String, create_account: bool, classic: ClassicAuth, rx: &Receiver<Cmd>, tx: &Sender<Reply>) -> RealmResult<Self> {
        Self::connect_with_email_policy(server, account, password, create_account, classic, false, None, rx, tx)
    }

    fn connect_with_email_policy(
        server: &str,
        account: &str,
        password: String,
        create_account: bool,
        classic: ClassicAuth,
        require_email: bool,
        initial_email: Option<&str>,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
    ) -> RealmResult<Self> { // Rx
        if let Some(email) = initial_email {
            if !d2r_ui::frontend::account::valid_email(email) {
                return Err(RealmError::Protocol("e-mail address is invalid".into()));
            }
        }
        let config = gateway_config(server, classic)?;
        Self::connect_with_config(config, server, account, password, create_account, require_email, initial_email, rx, tx)
    }

    /// The sign-in over `config`: the transport (TCP, or the QUIC gateway session) is already chosen.
    fn connect_with_config(
        config: Config,
        server: &str,
        account: &str,
        password: String,
        create_account: bool,
        require_email: bool,
        initial_email: Option<&str>,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
    ) -> RealmResult<Self> {
        Self::connect_with_identity(config, server, account, password, create_account, require_email, initial_email, rx, tx, crate::realm_proof::complete_gateway_identity)
    }

    /// [`Self::connect_with_config`] with the gateway identity step (`0xE6`, right behind the account logon) of the caller.
    #[allow(clippy::too_many_arguments)]
    fn connect_with_identity(
        config: Config,
        server: &str,
        account: &str,
        password: String,
        create_account: bool,
        require_email: bool,
        initial_email: Option<&str>,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
        identity: impl FnOnce(&mut BncsSession) -> RealmResult<()>,
    ) -> RealmResult<Self> {
        let _ = tx.send(Reply::Status(format!("Connecting to {server}")));
        let peer = diag::redact_socket_addr(config.server);
        let gateway_ctx = diag::redact_text(server);
        let policy_ctx = format!("{:?}", config.policy);
        diag::update_context(|ctx| {
            ctx.gateway = gateway_ctx;
            ctx.transport = policy_ctx;
        });
        let dial_started = std::time::Instant::now();
        diag::emit_stderr(
            diag::Category::Net,
            diag::Level::Info,
            &format!(
                "gateway dial start peer={peer} candidates={} policy={:?}",
                config.candidates().len(),
                config.policy
            ),
        );
        net_log!(
            "gateway dial start peer={} candidates=[{}] timeout_ms={} policy={:?}",
            peer,
            redact_addrs(config.candidates()),
            config.timeout.as_millis(),
            config.policy
        );
        let mut bncs = match BncsSession::connect(config.clone()) {
            Ok(bncs) => {
                let transport = if bncs.is_quic() { "quic" } else { "tcp" };
                let elapsed_ms = dial_started.elapsed().as_millis();
                diag::update_context(|ctx| ctx.transport = transport.to_owned());
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Info,
                    &format!("gateway connected transport={transport} peer={peer} elapsed_ms={elapsed_ms}"),
                );
                net_log!(
                    "gateway connected transport={} peer={} elapsed_ms={} logon_type={}",
                    transport,
                    peer,
                    elapsed_ms,
                    bncs.logon_type()
                );
                bncs
            }
            Err(e) => {
                let cause = CloseCause::of(&e);
                let elapsed_ms = dial_started.elapsed().as_millis();
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Error,
                    &format!("gateway dial failed peer={peer} cause={cause:?} elapsed_ms={elapsed_ms} err={e}"),
                );
                net_log!(
                    "gateway dial failed peer={} cause={:?} elapsed_ms={} err={}",
                    peer,
                    cause,
                    elapsed_ms,
                    e
                );
                return Err(e);
            }
        };
        let auth_started = std::time::Instant::now();
        let created = if create_account { bncs.create_account(account, &password).map(|_| ()) } else { Ok(()) };
        let signed_in = created.and_then(|()| bncs.logon(account, &password));
        drop(password);
        match &signed_in {
            Ok(()) => {
                let elapsed_ms = auth_started.elapsed().as_millis();
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Info,
                    &format!("gateway auth ok create_account={create_account} elapsed_ms={elapsed_ms}"),
                );
                net_log!(
                    "gateway auth ok create_account={} logon_type={} elapsed_ms={}",
                    create_account,
                    bncs.logon_type(),
                    elapsed_ms
                );
            }
            Err(e) => {
                let cause = CloseCause::of(e);
                let elapsed_ms = auth_started.elapsed().as_millis();
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Warn,
                    &format!("gateway auth failed create_account={create_account} cause={cause:?} elapsed_ms={elapsed_ms} err={e}"),
                );
                net_log!(
                    "gateway auth failed create_account={} cause={:?} elapsed_ms={} err={}",
                    create_account,
                    cause,
                    elapsed_ms,
                    e
                );
            }
        }
        signed_in?;
        if let Err(e) = identity(&mut bncs) {
            let cause = CloseCause::of(&e);
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Warn,
                &format!("gateway identity failed cause={cause:?} err={e}"),
            );
            net_log!("gateway identity failed cause={:?} err={}", cause, e);
            return Err(e);
        }
        net_log!("gateway identity ok");
        super::account::email_request(&mut bncs, rx, tx, require_email, initial_email)?; // The e-mail address request
        // Request the news after logon.
        // SOURCE (public documentation, BNETDocs SID_NEWS_INFO): the entry with timestamp 0 is the message of the day.
        // HYPOTHESIS: D2R's character select shows it in the ribbon's MotD section. A refusal or no answer leaves it
        // empty; the sign-in goes on.
        let motd = bncs.news(0).ok().and_then(|n| n.entries.into_iter().find(|e| e.timestamp == 0)).map(|e| e.text).unwrap_or_default();
        let _ = tx.send(Reply::Motd(motd));
        let (mcp, realm, endpoint) = Self::realm_logon(
            &mut bncs,
            &config,
            rx,
            None,
            REALM_LOGON_CONNECT_RETRY_BUDGET,
            REALM_LOGON_RETRY_INTERVAL,
        )?;
        let preview_acts = RosterActs::new(realm.clone(), endpoint);
        let region_prober = RegionProber::from_config(&config);
        let mut realm = Self {
            config,
            bncs,
            mcp: Some(mcp),
            roster: Vec::new(),
            zones: Vec::new(),
            chosen: None,
            game_returns: Default::default(),
            realm,
            preview_acts,
            channel: None,
            users: Vec::new(),
            friends_watch: false,
            lobby: Default::default(),
            mcp_dropped: false,
            region_prober,
            region_rtts: BTreeMap::new(),
            supports_regions: false,
            session_has_catalog: false,
            last_catalog: Vec::new(),
            last_regions_emitted: Vec::new(),
            last_games: Vec::new(),
            last_games_emitted: Vec::new(),
            last_alt_reach_at: None,
        };
        realm.maybe_register_alt_reach_addr(false);
        Ok(realm) // Lobby
    }

    #[cfg_attr(not(d2r_private_overlay), allow(unused_variables))] // the overlay hook reads `config`
    fn realm_logon(
        bncs: &mut BncsSession,
        config: &Config,
        rx: &Receiver<Cmd>,
        later: Option<&mut Vec<Cmd>>,
        retry_budget: Duration,
        retry_interval: Duration,
    ) -> RealmResult<(McpSession, String, SocketAddr)> {
        // the launcher's rule: the first realm the server lists, else realmd's name
        let realm = bncs.query_realms().ok().and_then(|r| r.first().map(|r| r.title.clone())).unwrap_or_else(|| "Local D2".into());
        let ticket = retry_realm_logon(
            bncs,
            rx,
            later,
            retry_budget,
            retry_interval,
            |bncs| bncs.logon_realm(&realm),
            |bncs, wait| bncs.pump(wait),
        )?;
        #[cfg(d2r_private_overlay)]
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/realm_ui/worker/_hook_worker_stmt.rs"));
        // Stream IDs 4, 8, 12... of the gateway's QUIC connection, or the ticket's TCP address.
        let endpoint = session_endpoint(bncs, &ticket);
        let peer = diag::redact_socket_addr(endpoint);
        let started = std::time::Instant::now();
        net_log!(
            "mcp connect start realm={} peer={} quic={}",
            realm,
            peer,
            bncs.is_quic()
        );
        match McpSession::connect_via(bncs, &ticket) {
            Ok(mcp) => {
                let transport = if mcp.is_quic() { "quic" } else { "tcp" };
                let elapsed_ms = started.elapsed().as_millis();
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Info,
                    &format!("mcp connected realm={realm} transport={transport} peer={peer} elapsed_ms={elapsed_ms}"),
                );
                net_log!(
                    "mcp connected realm={} transport={} peer={} elapsed_ms={}",
                    realm,
                    transport,
                    peer,
                    elapsed_ms
                );
                Ok((mcp, realm, endpoint))
            }
            Err(e) => {
                let elapsed_ms = started.elapsed().as_millis();
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Error,
                    &format!("mcp connect failed realm={realm} peer={peer} elapsed_ms={elapsed_ms} err={e}"),
                );
                net_log!(
                    "mcp connect failed realm={} peer={} elapsed_ms={} err={}",
                    realm,
                    peer,
                    elapsed_ms,
                    e
                );
                Err(e)
            }
        }
    }

    fn select_again(&mut self, rx: &Receiver<Cmd>, later: &mut Vec<Cmd>) -> RealmResult<Reply> {
        self.reselect_roster(rx, later).map(Reply::Characters)
    }

    fn reselect_roster(&mut self, rx: &Receiver<Cmd>, later: &mut Vec<Cmd>) -> RealmResult<CharacterRows> {
        if !crate::ruleset::realm_terror_zones() || self.mcp_needs_reopen()? {
            self.relogon_realm(rx, later)?;
        }
        self.chosen = None;
        self.last_games.clear();
        self.last_games_emitted.clear();
        self.refresh_roster()
    }

    /// SID_LOGONREALMEX and a new MCP connection (MCP_STARTUP) on the signed-in Battle.net session.
    fn relogon_realm(&mut self, rx: &Receiver<Cmd>, later: &mut Vec<Cmd>) -> RealmResult<()> {
        self.relogon_realm_with(rx, later, REALM_LOGON_RETURN_RETRY_BUDGET, REALM_LOGON_RETRY_INTERVAL)
    }

    fn relogon_realm_with(
        &mut self,
        rx: &Receiver<Cmd>,
        later: &mut Vec<Cmd>,
        retry_budget: Duration,
        retry_interval: Duration,
    ) -> RealmResult<()> {
        self.zones.clear();
        diag::emit_stderr(
            diag::Category::Net,
            diag::Level::Info,
            &format!("mcp reconnect start realm={}", self.realm),
        );
        net_log!(
            "mcp reconnect start realm={} retry_budget_ms={}",
            self.realm,
            retry_budget.as_millis()
        );
        // Drop the previous MCP connection before requesting a new realm ticket so a gateway that
        // allows only one active MCP lease per account can release it before SID_LOGONREALMEX.
        self.mcp = None;
        self.mcp_dropped = true;
        self.session_has_catalog = false;
        self.last_alt_reach_at = None;
        let (mcp, realm, endpoint) = Self::realm_logon(
            &mut self.bncs,
            &self.config,
            rx,
            Some(later),
            retry_budget,
            retry_interval,
        )?;
        self.preview_acts.reopen(&realm, endpoint);
        self.mcp = Some(mcp);
        self.realm = realm;
        self.mcp_dropped = false;
        self.session_has_catalog = false;
        self.last_alt_reach_at = None;
        diag::emit_stderr(
            diag::Category::Net,
            diag::Level::Info,
            &format!(
                "mcp reconnected realm={} peer={}",
                self.realm,
                diag::redact_socket_addr(endpoint)
            ),
        );
        net_log!(
            "mcp reconnected realm={} peer={}",
            self.realm,
            diag::redact_socket_addr(endpoint)
        );
        Ok(())
    }

    fn mcp_needs_reopen(&mut self) -> RealmResult<bool> {
        let dropped = self.mcp_dropped || self.mcp.is_none();
        needs_reopen(dropped, || self.mcp_mut()?.pump(Duration::from_millis(1)))
    }

    /// The realm connection after a game, before the lobby. A PvPGN realm (MadWars, z54b) closed
    /// the MCP connection while the character was in the game. SOURCE (community note, vL forum 2005,
    /// https://vl.bnetdocs.org/index.php?msg=134420): the classic client drops the realm socket once the game
    /// server accepts it and, after the game, queries the realms and logs on to the realm again. HYPOTHESIS: the
    /// 1.14d client does this after every game; this client keeps a live MCP connection (realmd keeps it) and logs
    /// on again only when it was closed: SID_LOGONREALMEX, MCP_STARTUP, then MCP_CHARLOGON of the game's character.
    fn mcp_after_game(&mut self, rx: &Receiver<Cmd>, later: &mut Vec<Cmd>) -> RealmResult<()> {
        if !self.mcp_needs_reopen()? {
            return Ok(());
        }
        let (hero, _) = self.chosen.clone().ok_or_else(|| RealmError::Protocol("the realm logon after a game requires the game's character".into()))?;
        eprintln!("realm: logging on to the realm again after the game (SID_LOGONREALMEX, MCP_STARTUP, MCP_CHARLOGON {hero})");
        diag::emit_stderr(diag::Category::Net, diag::Level::Info, "mcp post-game reconnect");
        net_log!("mcp post-game reconnect realm={}", self.realm);
        self.relogon_realm(rx, later)?;
        let res = self.mcp_mut()?.char_logon(&hero);
        match &res {
            Ok(()) => net_log!("mcp post-game char_logon ok"),
            Err(e) => {
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Warn,
                    &format!("mcp post-game char_logon failed: {e}"),
                );
                net_log!("mcp post-game char_logon failed err={}", e);
            }
        }
        res
    }

    /// One idle step of the worker: Battle.net and MCP traffic. realm-classic: an MCP close while a game is
    /// active is noted for [`Self::mcp_after_game`]; the session goes on (the window stays in the game).
    fn idle_pump(&mut self) -> RealmResult<()> {
        if crate::realm_proof::gateway_endpoint_lost(&self.config) {
            // The shared QUIC endpoint's driver is gone: recreate it for the next sign-in and end this session.
            crate::realm_proof::recover_gateway_endpoint(&mut self.config)?;
            eprintln!("realm: the QUIC endpoint stopped; the realm session closes and the next sign-in dials a new one");
            diag::emit_stderr(
                diag::Category::Quic,
                diag::Level::Error,
                "quic gateway endpoint stopped; closing realm session",
            );
            net_log!("quic gateway endpoint stopped; recovered endpoint for next sign-in");
            return Err(RealmError::Closed);
        }
        self.bncs.pump(Duration::from_millis(20))?;
        if self.mcp_dropped {
            return Ok(());
        }
        let result = self.mcp_mut()?.pump(Duration::from_millis(1));
        match result {
            Err(e) if session_lost(&e) && self.game_returns.active() => {
                eprintln!("realm: the realm closed the MCP connection during the game ({e}); the realm logon follows after the game");
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Warn,
                    &format!("mcp dropped during active game: {e}"),
                );
                net_log!("mcp dropped during active game (deferred reconnect) err={}", e);
                self.mcp = None;
                self.mcp_dropped = true;
                self.session_has_catalog = false;
                self.last_alt_reach_at = None;
                Ok(())
            }
            Ok(()) => {
                self.sync_regions_state();
                Ok(())
            }
            other => other,
        }
    }

    fn request_regions_catalog_if_quic(&mut self) -> RealmResult<()> {
        let Some(mcp) = self.mcp.as_mut() else {
            return Ok(());
        };
        if !mcp.is_quic() {
            return Ok(());
        }
        let has_catalog = !mcp.regions_catalog().is_empty();
        if has_catalog || !mcp.game_meta().is_empty() {
            self.supports_regions = true;
        }
        if !self.supports_regions {
            return Ok(());
        }
        if has_catalog && !self.session_has_catalog {
            self.session_has_catalog = true;
            return Ok(());
        }
        let wait = REGIONS_CATALOG_TIMEOUT.min(self.config.timeout);
        mcp.set_timeout(wait);
        let result = mcp.request_regions_catalog();
        mcp.set_timeout(self.config.timeout);
        match result {
            Ok(_) => {
                self.session_has_catalog = true;
                net_log!("mcp regions_catalog request ok");
                Ok(())
            }
            Err(RealmError::Timeout { .. }) => {
                net_log!("mcp regions_catalog request timeout wait_ms={}", wait.as_millis());
                Ok(())
            }
            Err(e) if session_lost(&e) => Err(e),
            Err(e) => {
                eprintln!("realm: regions catalog (MCP 0xE5) unavailable: {e}");
                net_log!("mcp regions_catalog unavailable err={}", e);
                Ok(())
            }
        }
    }

    fn sync_regions_state(&mut self) {
        if let Some(mcp) = self.mcp.as_ref() {
            let catalog = mcp.regions_catalog();
            if mcp.is_quic() && (!catalog.is_empty() || !mcp.game_meta().is_empty()) {
                self.supports_regions = true;
            }
            if !catalog.is_empty() {
                self.session_has_catalog = true;
            }
            if (self.session_has_catalog || !catalog.is_empty()) && catalog != self.last_catalog.as_slice() {
                self.last_catalog = catalog.to_vec();
                self.region_rtts.retain(|id, _| self.last_catalog.iter().any(|b| &b.region_id == id));
                let community = self
                    .last_catalog
                    .iter()
                    .filter(|b| b.tier == ms::REGION_TIER_COMMUNITY || b.player_hosted)
                    .count();
                let official = self.last_catalog.len().saturating_sub(community);
                diag::emit_stderr(
                    diag::Category::Net,
                    diag::Level::Info,
                    &format!(
                        "region catalog updated: buckets={} official={} community={}",
                        self.last_catalog.len(),
                        official,
                        community
                    ),
                );
                if diag::net_log::is_enabled() {
                    let ts = diag::utc_iso_now();
                    let up = diag::uptime_ms();
                    diag::net_log::write_line(format!(
                        "{ts} +{up}ms region catalog buckets={} official={} community={}",
                        self.last_catalog.len(),
                        official,
                        community
                    ));
                    for b in &self.last_catalog {
                        diag::net_log::write_line(format!(
                            "{ts} +{up}ms region bucket id={} tier={} player_hosted={} active_games={} free_seats={} probes=[{}]",
                            b.region_id,
                            b.tier,
                            b.player_hosted,
                            b.active_games,
                            b.free_seats,
                            redact_addrs(&b.probe_addrs)
                        ));
                    }
                }
                let targets = self
                    .last_catalog
                    .iter()
                    .map(|b| (b.region_id.clone(), b.probe_addrs.clone()))
                    .collect();
                self.region_prober.set_targets(targets);
            }
        }
        if let Some(measured) = self.region_prober.poll() {
            self.apply_region_rtts(measured);
        }
        self.maybe_register_alt_reach_addr(false);
    }

    fn apply_region_rtts(&mut self, mut measured: BTreeMap<String, u16>) {
        if !self.last_catalog.is_empty() {
            measured.retain(|id, _| self.last_catalog.iter().any(|b| &b.region_id == id));
        }
        // A pass with no answer at all ranks nothing, so the last ranking stands.
        if measured.is_empty() && !self.region_rtts.is_empty() {
            return;
        }
        let prev_empty = self.region_rtts.is_empty();
        let prev_best = best_region_rtt(&self.region_rtts).map(|(id, _)| id.to_owned());
        let changed = measured != self.region_rtts;
        self.region_rtts = measured;
        if changed {
            let next_best = best_region_rtt(&self.region_rtts);
            let msg = match next_best {
                Some((id, ms)) => format!(
                    "region rtt probe: measured={} best={} rtt_ms={ms}",
                    self.region_rtts.len(),
                    id
                ),
                None => format!("region rtt probe: measured={}", self.region_rtts.len()),
            };
            let best_changed = prev_empty
                || next_best.map(|(id, _)| id) != prev_best.as_deref();
            if best_changed {
                diag::emit_stderr(diag::Category::Net, diag::Level::Info, &msg);
            } else {
                diag::record(diag::Category::Net, diag::Level::Info, &msg);
            }
            net_log!(
                "region rtt probe measured={} rtts=[{}]",
                self.region_rtts.len(),
                format_region_rtts(&self.region_rtts)
            );
        }
    }

    fn maybe_register_alt_reach_addr(&mut self, refresh_if_stale: bool) {
        let due = match self.last_alt_reach_at {
            None => true,
            Some(at) => refresh_if_stale && at.elapsed() > crate::realm_proof::ALT_REACH_REFRESH_INTERVAL,
        };
        if !due {
            return;
        }
        let Some(mcp) = self.mcp.as_mut() else {
            return;
        };
        if crate::realm_proof::probe_and_register_alt_reach_addr(
            mcp,
            self.config.candidates(),
            crate::realm_proof::ALT_REACH_PROBE_TIMEOUT,
        ) {
            self.last_alt_reach_at = Some(std::time::Instant::now());
            net_log!("alt_reach_addr registered refresh_if_stale={}", refresh_if_stale);
        }
    }

    fn build_game_rows(&self) -> Vec<GameRow> {
        let meta = self.mcp.as_ref().map_or(&[][..], McpSession::game_meta);
        build_game_rows_from(&self.last_games, meta, &self.last_catalog, &self.region_rtts)
    }

    fn publish_regions(&mut self, tx: &Sender<Reply>) {
        self.sync_regions_state();
        let options = build_region_options(&self.last_catalog, &self.region_rtts);
        if options != self.last_regions_emitted {
            self.last_regions_emitted = options.clone();
            let _ = tx.send(Reply::Regions(options));
        }
        if !self.last_games.is_empty() && self.chosen.is_some() && !self.game_returns.active() {
            let rows = self.build_game_rows();
            if rows != self.last_games_emitted {
                self.last_games_emitted = rows.clone();
                let _ = tx.send(Reply::Games(rows));
            }
        }
    }

    fn send_create_game_preference_if_quic(&mut self, region: RegionPreference) -> RealmResult<()> {
        self.sync_regions_state();
        if !self.supports_regions {
            return Ok(());
        }
        let (preferred_region, allow_community) = sanitize_region_preference(region, &self.last_catalog);
        let Some(mcp) = self.mcp.as_ref() else {
            return Ok(());
        };
        if !mcp.is_quic() || mcp.state() != McpState::CharacterChosen {
            return Ok(());
        }
        if preferred_region.is_none()
            && auto_choice_lacks_rtts(&self.last_catalog, &self.region_rtts)
            && let Some(measured) = self.region_prober.wait_for_result(AUTO_REGION_RTT_WAIT)
        {
            self.apply_region_rtts(measured);
        }
        let client_rtts: Vec<(String, u16)> = self
            .region_rtts
            .iter()
            .filter(|(id, _)| mc::is_valid_region_id(id))
            .take(mc::MAX_REGION_CATALOG_ENTRIES)
            .map(|(id, &ms)| (id.clone(), ms))
            .collect();
        let Some(mcp) = self.mcp.as_mut() else {
            return Ok(());
        };
        if self.last_catalog.is_empty() && preferred_region.is_none() && client_rtts.is_empty() {
            return Ok(());
        }
        let request_id = mcp.next_request_id();
        net_log!(
            "mcp create_game_preference request_id={} preferred={} allow_community={} rtt_count={}",
            request_id,
            preferred_region.as_deref().unwrap_or("auto"),
            allow_community,
            client_rtts.len()
        );
        mcp.send_create_game_preference(request_id, preferred_region, allow_community, client_rtts)
    }

    /// SID_ENTERCHAT with the realm character ("realm,character"), SID_GETCHANNELLIST and SID_JOINCHANNEL: the last
    /// channel, else the first the server lists. Normal entry reports a refusal in chat.
    /// Return requires confirmation so it cannot acknowledge a failed Lobby restoration.
    /// Forced join (flags 2) is assumed. The original first-join flags are unconfirmed.
    fn enter_chat(&mut self, tx: &Sender<Reply>, require_ready: bool) -> RealmResult<()> {
        let Some((hero, _)) = self.chosen.clone() else {
            return Err(RealmError::Protocol("lobby entry requires a selected character".into()));
        };
        let statstring = format!("{},{hero}", self.realm);
        match self.bncs.enter_chat(&hero, statstring.as_bytes()) {
            Ok(reply) => {
                if lobby_appearance_refresh_on()
                    && apply_chat_statstring_to_roster(&mut self.roster, Some(&hero), &reply.statstring.0)
                {
                    let _ = tx.send(Reply::Looks(self.looks()));
                }
            }
            Err(e) => {
                if require_ready || session_lost(&e) {
                    return Err(e);
                }
                let _ = tx.send(Reply::Chat(vec![ChatLine::Error(super::refusals::notice(&e, &Default::default()))]));
                return Ok(());
            }
        }
        let channels = match self.bncs.channel_list() {
            Ok(channels) => channels,
            Err(e) if session_lost(&e) => return Err(e),
            Err(_) => Vec::new(),
        };
        let channel = self.channel.clone().or_else(|| channels.first().cloned()).unwrap_or_else(|| "Diablo II".into());
        let _ = tx.send(Reply::Channels(channels));
        self.join_channel(&channel, tx, require_ready)?;
        self.realm_motd(tx)
    }

    /// MCP_MOTD on lobby entry (protod2gs coverage gap 2). Off: `D2R_REALM_MOTD=0`. A refusal or
    /// timeout costs no line in the chat; the session stays.
    fn realm_motd(&mut self, tx: &Sender<Reply>) -> RealmResult<()> {
        if std::env::var("D2R_REALM_MOTD").is_ok_and(|v| v.trim() == "0") {
            return Ok(());
        }
        match self.mcp_mut()?.motd() {
            Ok(text) => {
                let _ = tx.send(Reply::RealmMotd(text));
            }
            Err(e) if session_lost(&e) => return Err(e),
            Err(e) => eprintln!("realm realm MOTD (MCP 0x12) not read: {e}"),
        }
        Ok(())
    }

    fn join_channel(&mut self, channel: &str, tx: &Sender<Reply>, require_ready: bool) -> RealmResult<()> {
        match self.bncs.join_channel(2, channel) {
            Ok(events) => self.forward(events, tx),
            Err(e) if require_ready || session_lost(&e) => return Err(e),
            Err(e) => {
                let _ = tx.send(Reply::Chat(vec![ChatLine::Error(super::refusals::notice(&e, &Default::default()))]));
            }
        }
        Ok(())
    }

    /// SID_LEAVECHAT when the account is in chat.
    fn leave_chat(&mut self) -> RealmResult<()> {
        if self.bncs.state() == BncsState::InChat {
            self.bncs.leave_chat()?;
        }
        Ok(())
    }

    fn clear_presence(&mut self, tx: &Sender<Reply>) {
        self.users.clear();
        self.lobby.members.clear();
        let _ = tx.send(Reply::Users(Vec::new()));
        let _ = tx.send(Reply::Lobby(LobbyReply::Members(Vec::new())));
    }

    /// Chat events as history lines, the channel and its users.
    fn forward(&mut self, events: Vec<bs::ChatEvent>, tx: &Sender<Reply>) {
        let mut lines = Vec::new();
        let users_before = self.users.clone();
        for e in events {
            self.lobby.event(&e);
            let (who, text) = (e.username.clone(), e.text());
            match e.event_id {
                ev::TALK => lines.push(ChatLine::Talk { who, text }),
                ev::EMOTE => lines.push(ChatLine::Emote { who, text }),
                ev::WHISPER => lines.push(ChatLine::WhisperFrom { who, text }),
                ev::WHISPER_SENT => lines.push(ChatLine::WhisperTo { who, text }),
                ev::INFO => lines.push(ChatLine::Info(text)),
                ev::ERROR => lines.push(ChatLine::Error(text)),
                ev::BROADCAST => {
                    if (e.flags & GLOBAL_CHAT_EVENT_FLAG) != 0 {
                        lines.push(format_global_chat_line(&who, &text));
                    } else {
                        lines.push(ChatLine::Broadcast(text));
                    }
                }
                ev::CHANNEL => {
                    self.users.clear();
                    self.channel = Some(text.clone());
                    let _ = tx.send(Reply::Channel(text.clone()));
                    lines.push(ChatLine::ChannelJoined(text));
                }
                ev::SHOW_USER | ev::JOIN => {
                    if !self.users.contains(&who) {
                        self.users.push(who.clone());
                    }
                    if lobby_appearance_refresh_on()
                        && self.bncs.unique_name().is_some_and(|u| u.eq_ignore_ascii_case(&who))
                    {
                        let fallback = self.chosen.as_ref().map(|(name, _)| name.as_str());
                        if apply_chat_statstring_to_roster(&mut self.roster, fallback, &e.text.0) {
                            let _ = tx.send(Reply::Looks(self.looks()));
                        }
                    }
                }
                ev::LEAVE => self.users.retain(|u| *u != who),
                // A typed `/join` the server refuses
                ev::CHANNEL_FULL | ev::CHANNEL_DOES_NOT_EXIST | ev::CHANNEL_RESTRICTED => lines.extend(super::refusals::channel_refused(e.event_id, &text)),
                _ => {}
            }
        }
        if self.users != users_before {
            let _ = tx.send(Reply::Users(self.users.clone()));
        }
        self.lobby.flush(tx);
        if !lines.is_empty() {
            let _ = tx.send(Reply::Chat(lines));
        }
    }

    /// The events the session queued since the last call. Other unasked messages are dropped here (no request is
    /// open between commands); SID_FRIENDSUPDATE, SID_FRIENDSADD and SID_FRIENDSREMOVE (0x66 to 0x68, which PvPGN
    /// sends) re-read the list while the window shows it. realm: SID_FRIENDSPOSITION (0x69, BNETDocs) re-reads it
    /// too; SID_MESSAGEBOX and SID_FLOODDETECTED go to the chat history (`refusals::unasked`).
    fn pending_events(&mut self, tx: &Sender<Reply>) {
        let events = self.bncs.take_events();
        if !events.is_empty() {
            self.forward(events, tx);
        }
        let unasked = self.bncs.take_unsolicited();
        let lines: Vec<ChatLine> = unasked.iter().filter_map(super::refusals::unasked).collect();
        if !lines.is_empty() {
            let _ = tx.send(Reply::Chat(lines));
        }
        let changed = unasked.iter().any(|m| (0x66..=0x69).contains(&m.id()));
        if changed && self.friends_watch {
            if let Ok(r) = self.friends() {
                let _ = tx.send(r);
            }
        }
        self.publish_regions(tx);
    }

    fn friends(&mut self) -> RealmResult<Reply> {
        let list = self.bncs.friends()?;
        Ok(Reply::Friends(
            list.into_iter().map(|f| FriendRow { account: f.account, status: f.status, location: f.location, location_name: f.location_name }).collect(),
        ))
    }

    /// `/f a` or `/f r` (the server answers with an info or error line), then the list.
    fn friend_command(&mut self, command: &str, account: &str) -> RealmResult<Reply> {
        self.bncs.send_chat(&format!("/f {command} {account}"))?;
        self.friends_watch = true;
        self.friends()
    }

    /// MCP_REQUESTLADDERDATA: every list of the answer; rank = the list's rank base + index + 1. Slots without a name
    /// are dropped: PvPGN d2dbs pads each ladder of its ladder file with zeroed entries (`d2ladder_writetofile`
    /// `emptydata`) and its own readers skip an empty `charname` (open-source server code); d2cs sends them as they are.
    fn ladder(&mut self, ladder: LadderChoice, start: u16) -> RealmResult<Reply> {
        let (_, lists) = self.mcp_mut()?.ladder(super::mcp_ladder_type(ladder), start)?;
        Ok(Reply::Ladder { ladder, rows: ladder_rows(&lists) })
    }

    fn characters(&mut self) -> RealmResult<Reply> {
        self.refresh_roster().map(Reply::Characters)
    }

    fn refresh_roster(&mut self) -> RealmResult<CharacterRows> {
        self.zones.clear();
        let mcp = self.mcp.as_mut().ok_or(RealmError::Closed)?;
        let roster = mcp.char_list2(LIST_CAPACITY)?;
        // char_list2 may retry for a larger account. Resolve the final roster before publishing Looks.
        self.preview_acts.refresh(&roster, crate::ruleset::rust_gateway(), || mcp.character_acts())?;
        self.roster = roster;
        if crate::ruleset::realm_terror_zones() {
            match self.request_zones() {
                Ok(rows) => self.zones = canonical_zones(&self.roster, rows),
                Err(e) if session_lost(&e) => return Err(e),
                Err(e) => eprintln!("realm: terror zone eligibility unavailable: {e}"),
            }
        }
        self.request_regions_catalog_if_quic()?;
        self.sync_regions_state();
        for c in &self.roster {
            if let Some(s) = c.summary.as_ref() {
                eprintln!(
                    "realm: charlist {} class={} lvl={} flags=0x{:04x} act={} appearance={:02x?} colors={:02x?}",
                    c.name, s.class, s.level, s.flags, s.act, s.appearance, s.colors
                );
            }
        }
        Ok(self.roster.iter().map(|c| (row(c), max_difficulty(c))).collect())
    }

    fn request_zones(&mut self) -> RealmResult<Vec<ms::TerrorCharacter>> {
        let nonce = self.mcp_mut()?.begin_terror_eligibility()?;
        let deadline = std::time::Instant::now() + self.config.timeout;
        loop {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            if remaining.is_zero() {
                return Err(RealmError::Timeout {
                    step: "terror zone eligibility",
                });
            }
            if let Some(rows) = self.mcp_mut()?.poll_terror_eligibility(nonce, IDLE.min(remaining))? {
                return Ok(rows);
            }
            self.bncs.pump(Duration::from_millis(20))?;
        }
    }

    fn looks(&self) -> Vec<Look> {
        self.roster
            .iter()
            .map(|c| Look {
                name: c.name.clone(),
                class: c.summary.as_ref().map_or(0, |s| s.class),
                appearance: c.summary.as_ref().map_or([0xFF; 11], |s| s.appearance),
                colors: c.summary.as_ref().map_or([0xFF; 11], |s| s.colors),
                worn: Vec::new(),
                native_terror: None,
                confirmed_act: c.summary.as_ref().and_then(|summary| self.preview_acts.get(&c.name, summary.class)),
            })
            .collect()
    }

    fn online_editions(&self) -> Vec<Option<u8>> {
        if !crate::ruleset::native_realm() {
            return Vec::new();
        }
        self.roster
            .iter()
            .map(|c| {
                c.summary
                    .as_ref()
                    .map(|s| crate::ruleset::native_summary_edition(s.flags, s.class))
            })
            .collect()
    }

    /// Sends `r`; a character list goes after the roster's looks and native editions.
    fn send(&self, tx: &Sender<Reply>, r: Reply) {
        if matches!(r, Reply::Characters(_)) {
            let _ = tx.send(Reply::Looks(self.looks()));
            let _ = tx.send(Reply::OnlineEditions(self.online_editions()));
        }
        send_with_zones(tx, r, crate::ruleset::realm_terror_zones(), &self.zones);
    }

    fn games(&mut self) -> RealmResult<Reply> {
        let filter = lobby_worker::filter_word(self.lobby.difficulty);
        let search = self.lobby.search.clone();
        let list = self.mcp_mut()?.game_list_filtered(filter, &search)?; // The Join filter
        self.sync_regions_state();
        self.last_games = list.into_iter().filter_map(|g| Some((g.game_name?, g.players))).collect();
        let rows = self.build_game_rows();
        self.last_games_emitted = rows.clone();
        Ok(Reply::Games(rows))
    }

    fn join_game(&mut self, name: &str, password: &str, destination: ReturnTo, timing: Option<Commit>) -> RealmResult<Reply> {
        let (character, class) = self.chosen.clone().ok_or_else(|| RealmError::Protocol("game join requires a selected character".into()))?;
        let game = self.game_returns.reserve(destination).ok_or_else(|| RealmError::Protocol("game handoff is unavailable".into()))?;
        self.maybe_register_alt_reach_addr(true);
        let join_started = std::time::Instant::now();
        diag::emit_stderr(
            diag::Category::Net,
            diag::Level::Info,
            &format!("d2gs join request dest={destination:?}"),
        );
        net_log!(
            "d2gs join request dest={:?} has_password={}",
            destination,
            !password.is_empty()
        );
        let (mut ticket, quic) = match join_with_target(self.mcp_mut()?, name, password) {
            Ok(ok) => ok,
            Err(e) => {
                let elapsed_ms = join_started.elapsed().as_millis();
                match &e {
                    RealmError::Timeout { step } => {
                        diag::emit_stderr(
                            diag::Category::Net,
                            diag::Level::Warn,
                            &format!("d2gs join timeout step={step} dest={destination:?} elapsed_ms={elapsed_ms}"),
                        );
                    }
                    RealmError::Refused { step, code, .. } => {
                        diag::emit_stderr(
                            diag::Category::Net,
                            diag::Level::Warn,
                            &format!("d2gs join refused step={step} code=0x{code:02x} dest={destination:?} elapsed_ms={elapsed_ms}"),
                        );
                    }
                    _ => {
                        diag::emit_stderr(
                            diag::Category::Net,
                            diag::Level::Error,
                            &format!("d2gs join failed dest={destination:?} elapsed_ms={elapsed_ms} err={e}"),
                        );
                    }
                }
                net_log!(
                    "d2gs join failed dest={:?} elapsed_ms={} err={}",
                    destination,
                    elapsed_ms,
                    e
                );
                return Err(e);
            }
        };
        let gs_peer = diag::redact_socket_addr(SocketAddr::new(std::net::IpAddr::V4(ticket.address), ticket.port));
        let timing = timing.map(Commit::mcp_accepted);
        // HYPOTHESIS: the client leaves chat before SID_NOTIFYJOIN and enters it again after the game
        if let Err(e) = self.leave_chat().and_then(|()| self.bncs.notify_join(name, password)) {
            if let Some(mcp) = self.mcp.as_mut() {
                mcp.left_game();
            }
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Warn,
                &format!("d2gs join notify_join failed peer={gs_peer} err={e}"),
            );
            net_log!("d2gs join notify_join failed peer={} err={}", gs_peer, e);
            return Err(e);
        }
        if destination == ReturnTo::CharacterSelect {
            ticket.game_name = String::new();
        }
        ticket.character = Some((character, class));
        let generation = self.game_returns.handoff(game);
        let elapsed_ms = join_started.elapsed().as_millis();
        #[cfg(feature = "quic")]
        if let Some(target) = quic {
            let candidates_len = target.candidates.len();
            let ticket_bytes = target.ticket.as_ref().map_or(0, Vec::len);
            let region_id = target.region_id.clone();
            let reach = target.reach;
            let player_hosted = target.player_hosted;
            if let Some(ref rid) = region_id {
                diag::update_context(|ctx| ctx.region = rid.clone());
            }
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Info,
                &format!(
                    "d2gs join handoff transport=quic peer={gs_peer} dest={destination:?} region={} candidates={candidates_len} ticket_bytes={ticket_bytes} elapsed_ms={elapsed_ms}",
                    region_id.as_deref().unwrap_or("-")
                ),
            );
            net_log!(
                "d2gs join handoff transport=quic peer={} dest={:?} region={} reach={:?} player_hosted={} candidates=[{}] ticket_bytes={} elapsed_ms={}",
                gs_peer,
                destination,
                region_id.as_deref().unwrap_or("-"),
                reach,
                player_hosted,
                redact_addrs(&target.candidates),
                ticket_bytes,
                elapsed_ms
            );
            stash_quic_target(generation, target);
        } else {
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Info,
                &format!("d2gs join handoff transport=tcp peer={gs_peer} dest={destination:?} elapsed_ms={elapsed_ms}"),
            );
            net_log!(
                "d2gs join handoff transport=tcp peer={} dest={:?} elapsed_ms={}",
                gs_peer,
                destination,
                elapsed_ms
            );
        }
        #[cfg(not(feature = "quic"))]
        {
            if let Some(target) = quic {
                match target {}
            }
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Info,
                &format!("d2gs join handoff transport=tcp peer={gs_peer} dest={destination:?} elapsed_ms={elapsed_ms}"),
            );
            net_log!(
                "d2gs join handoff transport=tcp peer={} dest={:?} elapsed_ms={}",
                gs_peer,
                destination,
                elapsed_ms
            );
        }
        self.last_games.clear();
        self.last_games_emitted.clear();
        self.region_prober.set_paused(true);
        Ok(Reply::Joined(JoinedGame { generation, destination, ticket, timing,
            #[cfg(d2r_world_host)]
            direct_named_join: false,
        }))
    }

    fn game_ended(
        &mut self,
        generation: GameGeneration,
        confirmed_act: Option<ConfirmedAct>,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
        later: &mut Vec<Cmd>,
    ) -> Option<Reply> {
        let game = self.game_returns.take(generation)?;
        // The worker still owns the character selected for this handoff. A private return
        // may reopen on a different MCP endpoint, which clears these observations.
        if let (Some((character, class)), Some(act)) = (self.chosen.as_ref(), confirmed_act)
            && self.roster.iter().any(|entry| listed_as(entry, character, *class))
        {
            self.preview_acts.remember(character, *class, act);
        }
        if let Some(mcp) = self.mcp.as_mut() {
            mcp.left_game();
        }
        self.clear_presence(tx);
        self.last_games.clear();
        self.last_games_emitted.clear();
        let restored = self.bncs.leave_game().and_then(|()| match game.destination {
            ReturnTo::Lobby => {
                let rows = if crate::ruleset::realm_terror_zones() {
                    // Refresh eligibility and validate the hero even on a surviving MCP.
                    let (name, class) = self.chosen.clone().ok_or_else(|| RealmError::Protocol("missing lobby character".into()))?;
                    let rows = self.reselect_roster(rx, later)?;
                    let hero_name = self.roster.iter().find(|c| listed_as(c, &name, class))
                        .map(|c| c.name.clone())
                        .ok_or_else(|| RealmError::Protocol("the lobby character changed during the game".into()))?;
                    // left_game retains CharacterChosen. Only a new MCP needs CHARLOGON.
                    if self.mcp()?.state() == McpState::Started {
                        self.mcp_mut()?.char_logon(&hero_name)?;
                    }
                    self.chosen = Some((hero_name, class));
                    Some(rows)
                } else {
                    self.mcp_after_game(rx, later)?;
                    None
                };
                self.enter_chat(tx, true)?;
                // Detect an MCP EOF here even when the optional MOTD request is disabled.
                self.mcp_mut()?.pump(Duration::from_millis(1))?;
                let _ = self.mcp_mut()?.take_unsolicited();
                self.request_regions_catalog_if_quic()?;
                Ok(rows)
            }
            ReturnTo::CharacterSelect => self.reselect_roster(rx, later).map(Some),
        });
        if restored.is_ok() {
            self.region_prober.set_paused(false);
            self.publish_regions(tx);
        }
        Some(match game.restored(restored) {
            Ok((restored, rows)) => Reply::GameReturned(ReturnedGame {
                restored,
                looks: self.looks(),
                online_editions: self.online_editions(),
                rows,
            }),
            Err(e) => closed(&e, &Default::default()),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn play_private(
        &mut self,
        character: &str,
        difficulty: u8,
        timing: Option<Commit>,
        zones: Option<bool>,
        region: RegionPreference,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
        later: &mut Vec<Cmd>,
    ) -> RealmResult<Reply> {
        if self.game_returns.active()
            || !at_character_select(self.mcp()?.state(), crate::ruleset::realm_terror_zones(), self.chosen.is_some())
        {
            return Err(RealmError::Protocol("private Play requires character select".into()));
        }
        let (hero, wire, subject) = private_play_choice(&self.roster, character, difficulty)?;
        validate_zones(crate::ruleset::realm_terror_zones(), &self.zones, &hero, character, difficulty, zones)?;
        if !matches!(create_input(rx, later), CreateInput::Continue) {
            return Ok(Reply::CreateCancelled);
        }
        let attempt = self.mcp_mut()?.char_logon(&hero.0).and_then(|()| {
            self.chosen = Some(hero);
            let game = private_game(wire, random_u32);
            if self.create(&game, zones, region, rx, tx, later)?.is_none() {
                return Ok(None);
            }
            self.join_game(&game.name, &game.password, ReturnTo::CharacterSelect, timing).map(Some)
        });
        let result = match attempt {
            Ok(Some(joined)) => return Ok(joined),
            Ok(None) => Reply::CreateCancelled,
            Err(e @ (RealmError::Closed | RealmError::Io(_) | RealmError::Wire(_))) => return Err(e),
            Err(e) => Reply::Error(super::refusals::notice(&e, &subject)),
        };
        // On refusal, timeout or cancellation the old MCP session may still have the
        // character selected. Restore select over the signed-in BNCS connection.
        match self.select_again(rx, later) {
            Ok(r) => {
                self.send(tx, r);
                self.publish_regions(tx);
            }
            Err(e) => return Ok(closed(&e, &Default::default())),
        }
        Ok(result)
    }

    /// MCP_CREATEGAME and its wait. A server with a creation queue (PvPGN d2cs) sends MCP_CREATEQUEUE positions first;
    /// each change goes to the window. While waiting, Battle.net pings are answered and `CancelCreate` sends
    /// MCP_CANCELGAMECREATE; other commands wait in `later`.
    /// HYPOTHESIS: once the server has queued the create there is no client deadline (the queue panel has only a
    /// waiting prompt and the elapsed time; the user cancels). Before any queue message, the session timeout applies.
    #[allow(clippy::too_many_arguments)]
    fn create(
        &mut self,
        new: &NewGame,
        zones: Option<bool>,
        region: RegionPreference,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
        later: &mut Vec<Cmd>,
    ) -> RealmResult<Option<()>> {
        if !matches!(create_input(rx, later), CreateInput::Continue) {
            return Ok(None);
        }
        self.send_create_game_preference_if_quic(region)?;
        // The preference may have waited for the region probe; a cancel sent meanwhile stops the create here.
        if !matches!(create_input(rx, later), CreateInput::Continue) {
            return Ok(None);
        }
        if let Some(enabled) = zones {
            return self.create_zones(new, enabled, rx, tx, later);
        }
        let request_id = self.mcp_mut()?.begin_create_game(new)?;
        let _ = tx.send(Reply::Queued(None));
        let deadline = std::time::Instant::now() + self.config.timeout;
        let mut shown = None;
        loop {
            match create_input(rx, later) {
                CreateInput::Continue => {}
                CreateInput::Cancel => {
                    self.mcp_mut()?.cancel_create()?;
                    return Ok(None);
                }
                CreateInput::Quit => {
                    if let Some(mcp) = self.mcp.as_mut() {
                        let _ = mcp.cancel_create();
                    }
                    return Ok(None);
                }
            }
            match self.mcp_mut()?.poll_create_game(request_id, IDLE) {
                Ok(Some(_)) => {
                    net_log!("mcp create_game accepted request_id={}", request_id);
                    // The realm may accept creation while Esc is in flight. Once creation
                    // has completed, cancellation suppresses the join without cancelling it again.
                    return Ok(matches!(create_input(rx, later), CreateInput::Continue).then_some(()));
                }
                Ok(None) => {}
                Err(e) => {
                    if let RealmError::Refused { step, code, .. } = &e {
                        diag::emit_stderr(
                            diag::Category::Net,
                            diag::Level::Warn,
                            &format!("game creation refused step={step} code=0x{code:02x}"),
                        );
                    }
                    net_log!("mcp create_game failed request_id={} err={}", request_id, e);
                    return Err(e);
                }
            }
            let position = self.mcp()?.queue_position();
            if position != shown {
                shown = position;
                net_log!("mcp create_game queue position={:?}", position);
                let _ = tx.send(Reply::Queued(position));
            }
            if shown.is_none() && std::time::Instant::now() >= deadline {
                diag::emit_stderr(diag::Category::Net, diag::Level::Warn, "game creation timeout");
                net_log!("mcp create_game timeout request_id={}", request_id);
                return Err(RealmError::Timeout { step: "game creation" });
            }
            self.bncs.pump(Duration::from_millis(20))?;
        }
    }

    // An atomic private create has no classic queue or cancel packet. Drain the
    // correlated reply even on Esc, suppress the join, and never retry as 0x03.
    fn create_zones(
        &mut self,
        new: &NewGame,
        enabled: bool,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
        later: &mut Vec<Cmd>,
    ) -> RealmResult<Option<()>> {
        let nonce = self.mcp_mut()?.begin_create_game_with_terror_zones(new, enabled)?;
        let _ = tx.send(Reply::Queued(None));
        let mut cancelled = false;
        let outcome = wait_for_zone_create(rx, later, self.config.timeout, &mut cancelled, |wait| {
            let reply = self.mcp_mut()?.poll_create_game_with_terror_zones(nonce, wait)?;
            if reply.is_none() {
                self.bncs.pump(Duration::from_millis(20))?;
            }
            Ok(reply.is_some())
        });
        if matches!(outcome, Err(RealmError::Timeout { .. })) {
            diag::emit_stderr(diag::Category::Net, diag::Level::Warn, "game creation (zones) timeout");
            net_log!("mcp create_zones timeout nonce={}", nonce);
            // The nonce can still be outstanding. Require a fresh roster before another create.
            self.zones.clear();
            let _ = tx.send(Reply::RealmTerrorZones(Vec::new()));
            if cancelled {
                return Ok(None);
            }
        } else if let Err(RealmError::Refused { step, code, .. }) = &outcome {
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Warn,
                &format!("game creation (zones) refused step={step} code=0x{code:02x}"),
            );
            net_log!("mcp create_zones refused nonce={} step={} code=0x{:02x}", nonce, step, code);
        }
        outcome
    }

    fn create_named(
        &mut self,
        g: NewGameRequest,
        choice: Option<(String, bool)>,
        rx: &Receiver<Cmd>,
        tx: &Sender<Reply>,
        later: &mut Vec<Cmd>,
    ) -> RealmResult<Reply> {
        let opted_in = crate::ruleset::realm_terror_zones();
        let zones = match choice {
            Some((character, enabled)) => {
                let (hero, _, _) = private_play_choice(&self.roster, &character, g.difficulty)?;
                if self.game_returns.active() || self.mcp()?.state() != McpState::CharacterChosen || self.chosen.as_ref() != Some(&hero) {
                    return Err(RealmError::Protocol("the selected lobby character changed".into()));
                }
                validate_zones(opted_in, &self.zones, &hero, &character, g.difficulty, Some(enabled))?;
                Some(enabled)
            }
            None if !opted_in => None,
            None => return Err(RealmError::Protocol("missing realm creation choice".into())),
        };
        let difficulty = [mc::difficulty::NORMAL, mc::difficulty::NIGHTMARE, mc::difficulty::HELL][usize::from(g.difficulty.min(2))];
        let region = RegionPreference {
            preferred_region: g.preferred_region,
            allow_community: g.allow_community,
        };
        let new = NewGame {
            name: g.name,
            password: g.password,
            description: g.description,
            difficulty,
            level_difference: g.level_difference,
            max_players: g.max_players,
        };
        match self.create(&new, zones, region, rx, tx, later)? {
            Some(()) => self.join_game(&new.name, &new.password, ReturnTo::Lobby, None),
            None => Ok(Reply::CreateCancelled),
        }
    }

    /// What a command is about, for its refusal text (`refusals`).
    fn subject(&self, cmd: &Cmd) -> Subject {
        let name = match cmd {
            Cmd::CreateCharacter(c) => Some(c.name.clone()),
            Cmd::DeleteCharacter(n) | Cmd::ConvertCharacter(n) | Cmd::ChooseCharacter(n) => Some(n.clone()),
            Cmd::JoinGame { name, .. } => Some(name.clone()),
            Cmd::CreateGame(g) | Cmd::CreateGameZones { game: g, .. } => Some(g.name.clone()),
            _ => None,
        };
        let target = match cmd {
            Cmd::PlayPrivate { character, .. }
            | Cmd::PlayPrivateZones { character, .. }
            | Cmd::CreateGameZones { character, .. }
            | Cmd::ConvertCharacter(character)
            | Cmd::ChooseCharacter(character) => Some(character.as_str()),
            _ => self.chosen.as_ref().map(|(name, _)| name.as_str()),
        };
        let summary = target
            .and_then(|name| self.roster.iter().find(|c| c.name.eq_ignore_ascii_case(name)))
            .and_then(|c| c.summary.as_ref());
        let expansion = match cmd {
            Cmd::CreateCharacter(c) => c.expansion || c.rotw,
            _ => summary.is_some_and(|s| s.expansion()),
        };
        let ladder = summary.map(|s| s.ladder());
        let class = match cmd {
            Cmd::CreateCharacter(c) => Some(c.class),
            _ => summary.map(|s| s.class).or_else(|| self.chosen.as_ref().map(|(_, class)| *class)),
        };
        Subject { name, expansion, ladder, class }
    }

    fn handle(&mut self, cmd: Cmd, rx: &Receiver<Cmd>, tx: &Sender<Reply>, later: &mut Vec<Cmd>) -> RealmResult<Option<Reply>> {
        if rotw_refused(
            &cmd,
            crate::ruleset::rotw_available(),
            crate::ruleset::native_realm(),
            &self.roster,
            self.chosen.as_ref(),
        ) {
            return Err(RealmError::Protocol(crate::ruleset::ROTW_UNAVAILABLE.into()));
        }
        Ok(Some(match cmd {
            Cmd::RefreshWarlocks { generation } => Reply::WarlockRefreshed {
                generation,
                next: None,
                result: Err("Roster refresh requires offline TCP/IP with 3.4 rules.".into()),
            },
            Cmd::CreateWarlock { generation, .. } => Reply::WarlockCreated {
                generation,
                result: Err("Warlock creation requires offline TCP/IP with 3.4 rules.".into()),
            },
            Cmd::CreateCharacter(c) => {
                if !crate::ruleset::classic_creatable() && !c.expansion {
                    return Err(RealmError::Protocol(crate::ruleset::EDITION_NOT_CREATABLE.into()));
                }
                let flags = creation_flags(&c);
                self.mcp_mut()?.char_create(u32::from(c.class), flags, &c.name)?;
                self.preview_acts.forget(&c.name);
                self.characters()?
            }
            Cmd::DeleteCharacter(name) => {
                self.mcp_mut()?.char_delete(&name)?;
                self.preview_acts.forget(&name);
                self.characters()?
            }
            Cmd::ConvertCharacter(name) => {
                self.mcp_mut()?.char_upgrade(&name)?;
                self.characters()?
            }
            Cmd::ChooseCharacter(_) | Cmd::BackToCharacters if self.game_returns.active() => {
                return Err(RealmError::Protocol("character selection requires the current game to return".into()));
            }
            Cmd::ChooseCharacter(name) => {
                self.mcp_mut()?.char_logon(&name)?;
                let class = self.roster.iter().find(|c| c.name == name).and_then(|c| c.summary.as_ref()).map_or(0, |s| s.class);
                self.chosen = Some((name.clone(), class));
                self.channel = None;
                self.last_games.clear();
                self.last_games_emitted.clear();
                let _ = tx.send(Reply::CharacterChosen);
                self.enter_chat(tx, false)?;
                self.request_regions_catalog_if_quic()?;
                self.publish_regions(tx);
                return Ok(None);
            }
            Cmd::PlayPrivate { character, difficulty, timing, region } => {
                self.play_private(&character, difficulty, timing, None, region, rx, tx, later)?
            }
            Cmd::PlayPrivateZones { character, difficulty, timing, terror_zones, region } => {
                self.play_private(&character, difficulty, timing, Some(terror_zones), region, rx, tx, later)?
            }
            Cmd::BackToCharacters => {
                self.leave_chat()?;
                self.clear_presence(tx);
                match self.select_again(rx, later) {
                    Ok(r) => r,
                    Err(e) => closed(&e, &Default::default()),
                }
            }
            Cmd::Chat(text) => {
                if d2_bnet::wire::text_bytes(&text, "text").is_err() {
                    let _ = tx.send(Reply::Chat(vec![ChatLine::Error(
                        "Chat message contains unsupported characters.".into(),
                    )]));
                    return Ok(None);
                }
                self.bncs.send_chat(&text)?;
                // A typed `/f a|r|p|d` changes the list; realmd sends no SID_FRIENDSADD to POSITION
                // (0x66 to 0x69, bncs.zig answers with info lines), so the window re-reads it
                if super::refusals::changes_friends(&text) {
                    self.friends_watch = true;
                    return self.friends().map(Some);
                }
                // the server does not echo a talk line to its sender; slash commands answer with events
                if !text.starts_with('/') {
                    let who = self.bncs.unique_name().map(str::to_string).or_else(|| self.chosen.as_ref().map(|c| c.0.clone())).unwrap_or_default();
                    let _ = tx.send(Reply::Chat(vec![ChatLine::Talk { who, text }]));
                }
                return Ok(None);
            }
            Cmd::JoinChannel(name) => {
                self.join_channel(&name, tx, false)?;
                return Ok(None);
            }
            Cmd::Friends => {
                self.friends_watch = true;
                self.friends()?
            }
            Cmd::AddFriend(account) => self.friend_command("a", &account)?,
            Cmd::RemoveFriend(account) => self.friend_command("r", &account)?,
            Cmd::Ladder { ladder, start } => self.ladder(ladder, start)?,
            Cmd::Lobby(c) => self.lobby_cmd(c)?,
            Cmd::ListGames => self.games()?,
            Cmd::GameDetails(name) => {
                let info = self.mcp_mut()?.game_info(&name)?;
                let Some(details) = info.details else {
                    return Err(RealmError::Refused { step: "game info", code: info.status, info: None });
                };
                Reply::Details(details_row(&name, &details))
            }
            Cmd::CreateGame(g) => self.create_named(g, None, rx, tx, later)?,
            Cmd::CreateGameZones { character, game, terror_zones } =>
                self.create_named(game, Some((character, terror_zones)), rx, tx, later)?,
            // a cancel that arrives after the create ended has nothing to cancel
            Cmd::CancelCreate => return Ok(None),
            Cmd::JoinGame { name, password, timing } => {
                let reply = self.join_game(&name, &password, ReturnTo::Lobby, timing)?;
                #[cfg(d2r_world_host)]
                let reply = match reply {
                    Reply::Joined(game) => Reply::Joined(JoinedGame { direct_named_join: true, ..game }),
                    other => other,
                };
                reply
            }
            Cmd::GameEnded { generation, confirmed_act } => return Ok(self.game_ended(generation, confirmed_act, rx, tx, later)),
            Cmd::Email(_) => return Ok(None), // Only the sign-in reads it
            // Only the TCP/IP worker hosts or joins an open game
            Cmd::HostTcpip { .. } | Cmd::JoinTcpip { .. } => return Err(RealmError::Protocol("a TCP/IP game needs the TCP/IP character select".into())),
            Cmd::Quit => return Ok(None),
        }))
    }
}

pub(super) fn creation_flags(c: &NewCharacter) -> u16 {
    create_char_flags(c, crate::ruleset::native_realm())
}

/// Encode MCP `CharCreate.flags` (`0x02`) from a `NewCharacter` request.
/// On native 3.4 realms (`native_realm == true`), `c.rotw` sets `EXPANSION | NATIVE_FLAG_ROTW` (`0x20 | 0x2000`).
/// Legacy 1.14d realms (`native_realm == false`) never set `NATIVE_FLAG_ROTW`.
fn create_char_flags(c: &NewCharacter, native_realm: bool) -> u16 {
    let mut flags = if native_realm && c.rotw {
        mc::char_flags::EXPANSION | crate::ruleset::NATIVE_FLAG_ROTW
    } else if c.expansion {
        mc::char_flags::EXPANSION
    } else {
        mc::char_flags::CLASSIC
    };
    if c.hardcore {
        flags |= mc::char_flags::HARDCORE;
    }
    if c.ladder {
        flags |= mc::char_flags::LADDER;
    }
    flags
}

fn is_rotw_character(roster: &[Character], name: &str, native_realm: bool) -> bool {
    roster
        .iter()
        .find(|c| c.name.eq_ignore_ascii_case(name))
        .and_then(|c| c.summary.as_ref())
        .is_some_and(|s| {
            s.class == 7
                || (native_realm
                    && crate::ruleset::native_summary_edition(s.flags, s.class)
                        == d2_save::d2r::game_version::WARLOCK)
        })
}

/// Realm commands that would create, upgrade to, select, or enter Reign of the Warlock
/// (edition 3) content while `ROTW_DLC` is unavailable. Classic (edition 1) and Expansion
/// (edition 2) characters stay playable on both native 3.4 and legacy 1.14d realms.
fn rotw_refused(
    cmd: &Cmd,
    rotw: bool,
    native_realm: bool,
    roster: &[Character],
    chosen: Option<&(String, u8)>,
) -> bool {
    const WARLOCK: u8 = 7;
    if rotw {
        return false;
    }
    match cmd {
        Cmd::CreateCharacter(c) => c.class == WARLOCK || c.rotw,
        Cmd::ChooseCharacter(name) => is_rotw_character(roster, name, native_realm),
        Cmd::ConvertCharacter(name) => {
            if is_rotw_character(roster, name, native_realm) {
                return true;
            }
            // On a native 3.4 realm, upgrading an Expansion character targets edition 3 (RotW);
            // upgrading a Classic character targets Expansion (edition 2) and remains allowed.
            native_realm
                && roster
                    .iter()
                    .find(|c| c.name.eq_ignore_ascii_case(name))
                    .and_then(|c| c.summary.as_ref())
                    .is_some_and(|s| s.expansion())
        }
        Cmd::PlayPrivate { character, .. }
        | Cmd::PlayPrivateZones { character, .. }
        | Cmd::CreateGameZones { character, .. } => is_rotw_character(roster, character, native_realm),
        Cmd::CreateGame(_) | Cmd::JoinGame { .. } => chosen.is_some_and(|(name, class)| {
            *class == WARLOCK || is_rotw_character(roster, name, native_realm)
        }),
        _ => false,
    }
}

fn listed_as(entry: &Character, name: &str, class: u8) -> bool {
    entry.name.eq_ignore_ascii_case(name) && entry.summary.as_ref().is_some_and(|summary| summary.class == class)
}

/// The rows of one ladder answer (see `Realm::ladder`).
fn ladder_rows(lists: &[d2_bnet::mcp_server::LadderData]) -> Vec<LadderRow> {
    lists
        .iter()
        .flat_map(|l| {
            l.entries.iter().enumerate().filter(|(_, e)| !e.name().is_empty()).map(move |(i, e)| LadderRow {
                rank: l.rank_base + i as u32 + 1,
                name: e.name(),
                class: e.class(),
                level: e.level(),
                experience: e.experience,
                died: e.died(),
            })
        })
        .collect()
}

fn run(
    server: &str,
    account: String,
    password: String,
    create_account: bool,
    classic: ClassicAuth,
    require_email: bool,
    initial_email: Option<String>,
    rx: Receiver<Cmd>,
    tx: Sender<Reply>,
) {
    let mut realm = match Realm::connect_with_email_policy(server, &account, password, create_account, classic, require_email, initial_email.as_deref(), &rx, &tx) {
        Ok(r) => r,
        Err(e) => {
            let _ = tx.send(closed(&e, &Default::default()));
            return;
        }
    };
    let _ = tx.send(Reply::Status(format!("Signed in to {server}")));
    let _ = tx.send(Reply::Account(account));
    match realm.characters() {
        Ok(r) => {
            realm.send(&tx, r);
            realm.publish_regions(&tx);
        }
        Err(e) => {
            let _ = tx.send(closed(&e, &Default::default()));
            return;
        }
    }
    // commands that came while a create waited in the queue
    let mut later: Vec<Cmd> = Vec::new();
    let mut keep_alive = std::time::Instant::now();
    loop {
        if keep_alive_due(keep_alive.elapsed()) {
            keep_alive = std::time::Instant::now();
            match realm.bncs.send(d2_bnet::bncs_client::KeepAlive {}.into()) {
                Ok(()) => net_log!("bncs keepalive SID_NULL sent"),
                Err(e) => {
                    net_log!("bncs keepalive SID_NULL failed err={}", e);
                    let _ = tx.send(closed(&e, &Default::default()));
                    return;
                }
            }
        }
        let next = if later.is_empty() { rx.recv_timeout(IDLE) } else { Ok(later.remove(0)) };
        match next {
            Ok(Cmd::Quit) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(cmd) => {
                let subject = realm.subject(&cmd); // The refusal's name and kind
                let reply = match realm.handle(cmd, &rx, &tx, &mut later) {
                    Ok(r) => r,
                    Err(e) if session_lost(&e) => {
                        realm.send(&tx, closed(&e, &subject));
                        return;
                    }
                    Err(e) if game_unavailable(&e) => {
                        // The shown list may still contain the unavailable row. Clear it now,
                        // then request a fresh list without retrying the rejected join.
                        realm.last_games.clear();
                        realm.last_games_emitted.clear();
                        realm.send(&tx, Reply::Games(Vec::new()));
                        later.retain(|c| !matches!(c, Cmd::ListGames));
                        later.push(Cmd::ListGames);
                        Some(Reply::Error(super::refusals::notice(&e, &subject)))
                    }
                    Err(e) => Some(Reply::Error(super::refusals::notice(&e, &subject))),
                };
                let closed = matches!(&reply, Some(Reply::Closed(..)));
                if let Some(r) = reply {
                    realm.send(&tx, r);
                }
                if closed {
                    return;
                }
                realm.pending_events(&tx);
            }
            Err(RecvTimeoutError::Timeout) => {
                if let Err(e) = realm.idle_pump() {
                    let _ = tx.send(closed(&e, &Default::default()));
                    return;
                }
                // There is no MCP request outstanding while the worker is idle.
                if !realm.mcp_dropped {
                    if let Some(mcp) = realm.mcp.as_mut() {
                        let _ = mcp.take_unsolicited();
                    }
                }
                realm.pending_events(&tx);
            }
        }
    }
    if realm.game_returns.active() {
        if let Some(mcp) = realm.mcp.as_mut() {
            mcp.left_game();
        }
        let _ = realm.bncs.leave_game();
    }
}

#[cfg(test)]
mod pvpgn_tests;
#[cfg(test)]
mod global_chat_e2e_tests;

#[cfg(all(test, feature = "quic"))]
mod quic_tests;
#[cfg(test)]
mod gateway_tests;

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/realm_ui/worker/_hook_worker.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    use d2_bnet::statstring::CharacterSummary;

    #[test]
    fn without_rotw_native_realm_locks_only_edition_three_and_allows_classic_and_expansion() {
        let make_char = |name: &str, class: u8, flags: u16| Character {
            name: name.into(),
            expiration: 0,
            statstring: Vec::new(),
            summary: Some(CharacterSummary {
                class,
                level: 40,
                flags,
                act: 0,
                appearance: [0; 11],
                colors: [0; 11],
                guild_tag: Vec::new(),
            }),
        };
        let roster = [
            make_char("ClassicHero", 1, 0x0000),
            make_char("ExpHero", 1, 0x0020),
            make_char("RotwSorc", 1, 0x0020 | crate::ruleset::NATIVE_FLAG_ROTW),
            make_char("WarlockHero", 7, 0x0020 | crate::ruleset::NATIVE_FLAG_ROTW),
        ];
        let create = |class, expansion, rotw| {
            Cmd::CreateCharacter(NewCharacter {
                name: "Hero".into(),
                class,
                hardcore: false,
                ladder: false,
                expansion,
                rotw,
            })
        };

        // Classic & Expansion character creation remain allowed on native realm; Warlock (class 7) and rotw=true are refused.
        assert!(!rotw_refused(&create(1, false, false), false, true, &roster, None));
        assert!(!rotw_refused(&create(1, true, false), false, true, &roster, None));
        assert!(rotw_refused(&create(1, true, true), false, true, &roster, None));
        assert!(rotw_refused(&create(1, true, true), false, false, &roster, None));
        assert!(!rotw_refused(&create(1, true, true), true, true, &roster, None));
        assert!(rotw_refused(&create(7, true, false), false, true, &roster, None));
        assert!(rotw_refused(&create(7, true, true), false, true, &roster, None));
        assert!(rotw_refused(&create(7, true, true), false, false, &roster, None));
        assert!(!rotw_refused(&create(7, true, true), true, true, &roster, None));

        // Convert: Classic -> Expansion is allowed; Expansion -> RotW and already-RotW are refused on native realm.
        assert!(!rotw_refused(&Cmd::ConvertCharacter("ClassicHero".into()), false, true, &roster, None));
        assert!(rotw_refused(&Cmd::ConvertCharacter("ExpHero".into()), false, true, &roster, None));
        assert!(rotw_refused(&Cmd::ConvertCharacter("RotwSorc".into()), false, true, &roster, None));
        assert!(!rotw_refused(&Cmd::ConvertCharacter("ExpHero".into()), true, true, &roster, None));

        // Play, choose, and terror-zone create: allowed for Classic & Expansion, refused for edition 3 (bit 0x2000 or class 7).
        for hero in ["ClassicHero", "ExpHero"] {
            for cmd in [
                Cmd::ChooseCharacter(hero.into()),
                Cmd::PlayPrivate { character: hero.into(), difficulty: 0, timing: None, region: RegionPreference::default() },
                Cmd::PlayPrivateZones { character: hero.into(), difficulty: 0, timing: None, terror_zones: true, region: RegionPreference::default() },
            ] {
                assert!(!rotw_refused(&cmd, false, true, &roster, None), "expected {hero} allowed: {cmd:?}");
            }
        }
        for hero in ["RotwSorc", "WarlockHero"] {
            for cmd in [
                Cmd::ChooseCharacter(hero.into()),
                Cmd::PlayPrivate { character: hero.into(), difficulty: 0, timing: None, region: RegionPreference::default() },
                Cmd::PlayPrivateZones { character: hero.into(), difficulty: 0, timing: None, terror_zones: true, region: RegionPreference::default() },
            ] {
                assert!(rotw_refused(&cmd, false, true, &roster, None), "expected {hero} refused: {cmd:?}");
                assert!(!rotw_refused(&cmd, true, true, &roster, None), "expected {hero} allowed with RotW: {cmd:?}");
            }
        }

        // Lobby join/create: allowed for an Expansion chosen hero, refused for an edition-3 chosen hero.
        let exp_chosen = ("ExpHero".into(), 1u8);
        let rotw_chosen = ("RotwSorc".into(), 1u8);
        let join = Cmd::JoinGame { name: "game".into(), password: String::new(), timing: None };
        assert!(!rotw_refused(&join, false, true, &roster, Some(&exp_chosen)));
        assert!(rotw_refused(&join, false, true, &roster, Some(&rotw_chosen)));
        assert!(!rotw_refused(&join, true, true, &roster, Some(&rotw_chosen)));

        // Lists and chat stay usable.
        for cmd in [Cmd::ListGames, Cmd::Friends, Cmd::Chat("hi".into())] {
            assert!(!rotw_refused(&cmd, false, true, &roster, Some(&exp_chosen)), "{cmd:?}");
        }
        let notice = describe(&RealmError::Protocol(crate::ruleset::ROTW_UNAVAILABLE.into()));
        assert_eq!(notice, crate::ruleset::ROTW_UNAVAILABLE);
    }

    #[test]
    fn create_char_flags_encodes_native_rotw_expansion_classic_and_legacy() {
        let make = |class, expansion, rotw, hardcore, ladder| NewCharacter {
            name: "Hero".into(),
            class,
            hardcore,
            ladder,
            expansion,
            rotw,
        };
        let rotw_bit = crate::ruleset::NATIVE_FLAG_ROTW;
        // Native 3.4 realm: RotW sets EXPANSION | NATIVE_FLAG_ROTW (0x20 | 0x2000), Expansion sets 0x20 only, Classic sets 0.
        assert_eq!(
            create_char_flags(&make(1, true, true, false, false), true),
            mc::char_flags::EXPANSION | rotw_bit
        );
        assert_eq!(
            create_char_flags(&make(7, true, true, true, true), true),
            mc::char_flags::EXPANSION | rotw_bit | mc::char_flags::HARDCORE | mc::char_flags::LADDER
        );
        assert_eq!(
            create_char_flags(&make(1, true, false, false, false), true),
            mc::char_flags::EXPANSION
        );
        assert_eq!(
            create_char_flags(&make(4, false, false, false, false), true),
            mc::char_flags::CLASSIC
        );
        assert_eq!(
            create_char_flags(&make(4, false, false, true, false), true),
            mc::char_flags::HARDCORE
        );

        // Legacy 1.14d realm (!native_realm): never sends NATIVE_FLAG_ROTW.
        assert_eq!(
            create_char_flags(&make(1, true, true, false, false), false),
            mc::char_flags::EXPANSION
        );
        assert_eq!(
            create_char_flags(&make(1, true, false, true, true), false),
            mc::char_flags::EXPANSION | mc::char_flags::HARDCORE | mc::char_flags::LADDER
        );
        assert_eq!(
            create_char_flags(&make(4, false, false, false, false), false),
            mc::char_flags::CLASSIC
        );
    }

    #[test]
    fn version_check_refusals_read_as_version_or_cd_key() {
        let v = |code, info: Option<&str>| describe(&RealmError::Refused { step: "version check", code, info: info.map(Into::into) });
        assert_eq!(v(0x101, Some("")), "The realm did not accept this client's Diablo II 1.14d version answer. (code 0x101)");
        assert_eq!(v(0x100, Some("ver-IX86-1.mpq")), "The realm asks for a newer game version than Diablo II 1.14d. (code 0x100: ver-IX86-1.mpq)");
        assert_eq!(v(0x102, None), "The realm asks for an older game version than Diablo II 1.14d. (code 0x102)");
        assert_eq!(v(0x200, None), "The realm asks for a valid classic CD key. This client does not send CD keys. (code 0x200)");
        assert_eq!(v(0x211, Some("someone")), "The realm asks for an unused expansion CD key. This client does not send CD keys. (code 0x211: someone)");
        assert_eq!(v(0x01, None), "The realm did not accept this client's Diablo II 1.14d version answer. (code 0x001)");
        let unknown = RealmError::Protocol("the realm asks for the classic version check ver-IX86-3.mpq with the equation \"A=1\"; only ...".into());
        assert!(describe(&unknown).starts_with("This realm's version check is not supported: the client answers only the Diablo II: Lord of Destruction 1.14d check of PvPGN realms. Details: the realm asks for the classic version check ver-IX86-3.mpq"));
        let lockdown = RealmError::Protocol("the realm asks for the lockdown check lockdown-IX86-07.mpq; configure ...".into());
        assert!(describe(&lockdown).starts_with("This realm's version check is not supported"));
        assert_eq!(describe(&RealmError::Protocol("other".into())), "protocol error: other");
        // other steps keep the generic text
        assert_eq!(describe(&RealmError::Refused { step: "account logon", code: 1, info: None }), "The realm refused the account logon (code 0x01).");
    }

    #[test]
    fn keep_alive_every_180_seconds() {
        assert!(!keep_alive_due(Duration::from_secs(179)));
        assert!(keep_alive_due(Duration::from_secs(180)));
        let body = d2_bnet::bncs_client::BncsClient::from(d2_bnet::bncs_client::KeepAlive {});
        assert_eq!((body.id(), body.encode_body().unwrap()), (0x00, vec![]));
    }

    #[test]
    fn recovery_distinguishes_lost_session_unavailable_game_and_other_refusals() {
        assert!(session_lost(&RealmError::Closed));
        assert!(session_lost(&std::io::Error::from(std::io::ErrorKind::ConnectionReset).into()));
        for (step, code) in [
            ("game join", ms::result::JOIN_NO_SUCH_GAME),
            ("game info", ms::GAME_INFO_NONE),
            ("game info", ms::GAME_LIST_END),
        ] {
            let e = RealmError::Refused { step, code, info: None };
            assert!(game_unavailable(&e));
            assert!(!session_lost(&e));
        }
        assert!(!game_unavailable(&RealmError::Refused { step: "game join", code: ms::result::JOIN_WRONG_PASSWORD, info: None }));
        let timeout = RealmError::Timeout { step: "game info" };
        assert!(!game_unavailable(&timeout));
        assert!(!session_lost(&timeout));
    }

    /// A new PvPGN character has 0xFF in 11 appearance, 11 colour and two trailing bytes.
    /// Status combines creation flags with 0x01 for a character that has never entered a game.
    /// The ladder byte (1 or 0xFF) occupies the act position.
    /// BNETDocs "Diablo II statstrings": 0xFF in a gfx slot is "nothing there". The row is a playable level 1
    /// expansion ladder Sorceress; the 0x01 bit changes nothing here.
    #[test]
    fn a_new_pvpgn_sorceress_reads_as_a_playable_expansion_ladder_sorceress() {
        let mut blob = vec![0x84, 0x80];
        blob.extend([0xFF; 11]); // gfx
        blob.push(1 + 1); // class + 1: Sorceress
        blob.extend([0xFF; 11]); // colors
        blob.push(1); // level
        blob.extend([0x61 | 0x80, 0x80, 0x80, 0x80]); // status | 0x80, u1 (mask)
        blob.push(1); // ladder byte (the act field)
        blob.extend([0xFF, 0xFF]); // u2; the end byte 0 terminates the C string
        let summary = d2_bnet::statstring::parse_character(&blob).expect("statstring");
        assert_eq!((summary.class, summary.level, summary.flags, summary.act), (1, 1, 0x61, 1));
        assert_eq!((summary.appearance, summary.colors), ([0xFF; 11], [0xFF; 11]));
        assert!(summary.expansion() && summary.ladder() && !summary.hardcore() && !summary.dead());
        let c = Character { name: "PleaseWork".into(), expiration: 0, statstring: blob, summary: Some(summary) };
        let r = row(&c);
        assert!((r.class, r.level, r.expansion, r.ladder, r.hardcore, r.dead) == (1, 1, true, true, false, false), "{r:?}");
        assert_eq!(max_difficulty(&c), 0, "a new character plays Normal");
    }

    fn character(flags: u16, level: u8) -> Character {
        Character {
            name: "Ab".into(),
            expiration: 0,
            statstring: Vec::new(),
            summary: Some(CharacterSummary { class: 3, level, flags, act: 0, appearance: [0; 11], colors: [0; 11], guild_tag: Vec::new() }),
        }
    }

    #[test]
    fn rows_and_difficulty_limits() {
        // expansion, hardcore, ladder; progression 10 (two difficulties done in expansion)
        let c = character(0x20 | 0x04 | 0x40 | (10 << 8), 61);
        let r = row(&c);
        assert!((r.expansion, r.hardcore, r.ladder, r.dead) == (true, true, true, false) && r.level == 61 && r.class == 3);
        assert_eq!(max_difficulty(&c), 2);
        assert_eq!(max_difficulty(&character(0x20 | (5 << 8), 40)), 1);
        assert_eq!(max_difficulty(&character(4 << 8, 30)), 1, "classic: four steps per difficulty");
        assert_eq!(max_difficulty(&character(0x20 | (4 << 8), 30)), 0);
    }

    #[test]
    fn softcore_died_flag_stays_playable_while_hardcore_died_blocks_play() {
        let mut sc = character(0x20 | 0x08, 12); // Expansion Softcore + FLAG_DIED
        sc.name = "Asd".into();
        let sc_row = row(&sc);
        assert!(!sc_row.hardcore && !sc_row.dead, "softcore character that died before must stay playable");
        assert!(private_play_choice(&[sc], "Asd", 0).is_ok());

        let mut hc = character(0x20 | 0x04 | 0x08, 12); // Expansion Hardcore + FLAG_DIED
        hc.name = "DeadHC".into();
        let hc_row = row(&hc);
        assert!(hc_row.hardcore && hc_row.dead, "hardcore character that died must remain locked");
        assert!(private_play_choice(&[hc], "DeadHC", 0).is_err());
    }

    #[test]
    fn private_play_revalidates_the_confirmed_character_and_difficulty() {
        for (flags, max) in [(0, 0), (0x20 | (5 << 8), 1), (0x20 | (10 << 8), 2), (0x40 | (8 << 8), 2)] {
            let roster = [character(flags, 61)];
            for (choice, wire) in [mc::difficulty::NORMAL, mc::difficulty::NIGHTMARE, mc::difficulty::HELL].into_iter().enumerate() {
                let result = private_play_choice(&roster, "ab", choice as u8);
                if choice <= max {
                    let (hero, difficulty, subject) = result.unwrap();
                    assert_eq!((hero, difficulty), (("Ab".into(), 3), wire));
                    assert_eq!(subject.expansion, flags & 0x20 != 0);
                    assert_eq!(subject.ladder, Some(flags & 0x40 != 0));
                } else {
                    assert!(result.is_err());
                }
            }
            assert!(private_play_choice(&roster, "Ab", 3).is_err());
            assert!(private_play_choice(&roster, "SomeoneElse", 0).is_err());
        }
        assert!(private_play_choice(&[character(0x04 | 0x08, 61)], "Ab", 0).is_err());
        let mut no_summary = character(0, 61);
        no_summary.summary = None;
        assert!(private_play_choice(&[no_summary], "Ab", 0).is_err());
    }

    #[test]
    fn private_play_uses_the_launcher_settings_for_each_difficulty() {
        for difficulty in [mc::difficulty::NORMAL, mc::difficulty::NIGHTMARE, mc::difficulty::HELL] {
            let mut values = (0..12).map(|i| if i % 2 == 0 { i } else { i | 0x100 });
            let game = private_game(difficulty, || values.next().expect("12 draws"));
            assert!(values.next().is_none());
            assert!(game.name.starts_with("d2r-") && game.name.len() == 9);
            assert!(game.name[4..].bytes().all(|c| c.is_ascii_alphabetic()));
            assert!(game.password.len() == 7 && game.password.bytes().all(|c| c.is_ascii_alphabetic()));
            assert_eq!((game.difficulty, game.level_difference, game.max_players), (difficulty, 0, 8));
            assert!(game.description.is_empty());
        }
    }

    #[test]
    fn realm_zones_reselect_probes_once_only_when_needed() {
        assert!(!needs_reopen(false, || Ok(())).unwrap());
        assert!(needs_reopen(true, || panic!("already disconnected")).unwrap());
        assert!(needs_reopen(false, || Err(RealmError::Closed)).unwrap());
        let timeout = || Err(RealmError::Timeout { step: "probe" });
        assert!(matches!(needs_reopen(false, timeout), Err(RealmError::Timeout { .. })));
    }

    #[test]
    fn realm_zones_reselect_private_play_after_back_or_private_return() {
        use McpState::*;
        assert!(at_character_select(Started, false, false));
        assert!(at_character_select(Started, true, false));
        assert!(at_character_select(CharacterChosen, true, false));
        assert!(!at_character_select(CharacterChosen, false, false));
        assert!(!at_character_select(CharacterChosen, true, true));
        assert!(!at_character_select(Joined, true, false));
    }

    #[test]
    fn realm_zones_publish_after_roster_and_return_only_when_opted_in() {
        let (tx, rx) = mpsc::channel();
        let rows = [("Ab".into(), 1)];
        send_with_zones(&tx, Reply::Characters(Vec::new()), false, &rows);
        assert!(matches!(rx.try_recv(), Ok(Reply::Characters(_))));
        assert!(rx.try_recv().is_err());
        send_with_zones(&tx, Reply::Characters(Vec::new()), true, &[]);
        assert!(matches!(rx.try_recv(), Ok(Reply::Characters(_))));
        assert!(matches!(rx.try_recv(), Ok(Reply::RealmTerrorZones(v)) if v.is_empty()));
        for dest in [ReturnTo::Lobby, ReturnTo::CharacterSelect] {
            let returned = ReturnedGame::fixture(GameGeneration::fixture(1), dest, Vec::new(), Vec::new());
            send_with_zones(&tx, Reply::GameReturned(returned), true, &rows);
            assert!(matches!(rx.try_recv(), Ok(Reply::GameReturned(_))));
            assert!(matches!(rx.try_recv(), Ok(Reply::RealmTerrorZones(v)) if v == rows));
        }
        send_with_zones(&tx, Reply::CharacterChosen, true, &rows);
        assert!(matches!(rx.try_recv(), Ok(Reply::CharacterChosen)));
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn realm_zones_complete_canonical_roster_or_clear() {
        let mut other = character(0x20, 42);
        other.name = "Cd".into();
        let roster = [character(0x20, 61), other];
        let row = |name: &str, mask| ms::TerrorCharacter { name: name.into(), mask };
        assert_eq!(
            canonical_zones(&roster, vec![row("cD", 0), row("AB", 5)]),
            vec![("Ab".into(), 5), ("Cd".into(), 0)]
        );
        for rows in [
            vec![],
            vec![row("Ab", 1)],
            vec![row("AB", 1), row("ab", 2)],
            vec![row("Ab", 1), row("Ef", 2)],
            vec![row("Ab", 1), row("Cd", 8)],
            vec![row("Ab", 1), row("Cd", 2), row("Ef", 3)],
        ] {
            assert!(canonical_zones(&roster, rows).is_empty());
        }
        let mut duplicate = roster;
        duplicate[1].name = "aB".into();
        assert!(canonical_zones(&duplicate, vec![row("Ab", 1), row("Cd", 2)]).is_empty());
    }

    #[test]
    fn realm_zones_explicit_choice_matches_session_hero_and_difficulty() {
        let hero = ("Ab".into(), 3);
        let rows = [("Ab".into(), 5), ("Cd".into(), 2)];
        for difficulty in 0..=3 {
            for on in [false, true] {
                assert_eq!(
                    validate_zones(true, &rows, &hero, "ab", difficulty, Some(on)).is_ok(),
                    difficulty < 3 && (!on || difficulty != 1)
                );
                assert!(validate_zones(false, &rows, &hero, "Ab", difficulty, Some(on)).is_err());
                assert!(validate_zones(true, &rows, &hero, "Cd", difficulty, Some(on)).is_err());
                assert!(validate_zones(true, &[], &hero, "Ab", difficulty, Some(on)).is_err());
            }
        }
        assert!(validate_zones(false, &[], &hero, "Ab", 0, None).is_ok());
        assert!(validate_zones(true, &rows, &hero, "Ab", 0, None).is_err());
    }

    #[test]
    fn realm_zones_cancel_drains_reply_and_suppresses_late_join() {
        for cancel_poll in [0, 1, 2] {
            let (tx, rx) = mpsc::channel();
            let mut later = Vec::new();
            let mut polls = 0;
            let mut cancelled = false;
            let result = wait_for_zone_create(&rx, &mut later, Duration::from_secs(5), &mut cancelled, |wait| {
                assert!(wait <= IDLE);
                polls += 1;
                if polls == cancel_poll {
                    tx.send(Cmd::PlayPrivateZones {
                        character: "Ab".into(),
                        difficulty: 0,
                        timing: None,
                        terror_zones: true,
                        region: RegionPreference::default(),
                    })
                    .unwrap();
                    tx.send(Cmd::CancelCreate).unwrap();
                    tx.send(Cmd::Friends).unwrap();
                }
                Ok(polls == 2)
            })
            .unwrap();
            assert_eq!(polls, 2);
            assert_eq!(result.is_some(), cancel_poll == 0);
            assert_eq!(matches!(later.as_slice(), [Cmd::Friends]), cancel_poll != 0);
        }
    }

    #[test]
    fn realm_zones_bounded_wait_and_refusal_do_not_join() {
        let (_tx, rx) = mpsc::channel();
        let mut later = Vec::new();
        let mut cancelled = false;
        let result = wait_for_zone_create(&rx, &mut later, Duration::ZERO, &mut cancelled, |_| panic!("expired"));
        assert!(matches!(result, Err(RealmError::Timeout { .. })));
        let result = wait_for_zone_create(&rx, &mut later, Duration::from_secs(5), &mut cancelled, |_| {
            Err(RealmError::Refused {
                step: "game creation",
                code: 1,
                info: None,
            })
        });
        assert!(matches!(result, Err(RealmError::Refused { .. })));
    }

    #[test]
    fn private_play_queue_cancel_discards_duplicate_game_requests() {
        let (tx, rx) = mpsc::channel();
        let mut later = Vec::new();
        tx.send(Cmd::PlayPrivate { character: "Ab".into(), difficulty: 0, timing: None, region: RegionPreference::default() }).unwrap();
        tx.send(Cmd::CancelCreate).unwrap();
        tx.send(Cmd::JoinGame { name: "fixture".into(), password: String::new(), timing: None }).unwrap();
        tx.send(Cmd::Friends).unwrap();
        assert!(matches!(create_input(&rx, &mut later), CreateInput::Cancel));
        assert!(matches!(later.as_slice(), [Cmd::Friends]));
        assert!(matches!(create_input(&rx, &mut later), CreateInput::Continue));
        drop(tx);
        assert!(matches!(create_input(&rx, &mut later), CreateInput::Quit));
        assert!(matches!(later.as_slice(), [Cmd::Quit]));
    }

    #[test]
    fn level_range_follows_the_difference() {
        use d2_tables::DataProfile;

        let d = d2_bnet::mcp_server::GameDetails { uptime: 9, level: 5, level_difference: 10, max_players: 8, classes: [0; 16], levels: [0; 16], description: String::new(), players: vec!["a".into()] };
        assert_eq!(details_row("g", &d).level_range, Some((1, 15)));
        let d = d2_bnet::mcp_server::GameDetails { level_difference: 0xff, ..d };
        assert_eq!(details_row("g", &d).level_range, None);
        // realmd: difference 0 and the highest level present; an empty game has none
        let d = d2_bnet::mcp_server::GameDetails { level_difference: 0, level: 30, ..d };
        assert_eq!(details_row("g", &d).level_range, Some((30, 30)));
        let d = d2_bnet::mcp_server::GameDetails { level: 0, ..d };
        assert_eq!(details_row("g", &d).level_range, None);

        let vanilla = DataProfile::D2r34Vanilla.max_character_level();
        let legacy = DataProfile::Legacy114d.max_character_level();
        let extended = DataProfile::D2r34Extended.max_character_level();
        assert_eq!((vanilla, legacy, extended), (99, 99, 127));
        assert_eq!(realm_max_level(false), 99);

        let high = d2_bnet::mcp_server::GameDetails { level: 95, level_difference: 10, ..d.clone() };
        assert_eq!(details_row_for("g", &high, vanilla).level_range, Some((85, 99)));
        assert_eq!(details_row_for("g", &high, extended).level_range, Some((85, 105)));

        let cap = d2_bnet::mcp_server::GameDetails { level: 120, level_difference: 10, ..d.clone() };
        assert_eq!(details_row_for("g", &cap, extended).level_range, Some((110, 127)));
        let exact = d2_bnet::mcp_server::GameDetails { level: 120, level_difference: 0, ..d };
        assert_eq!(details_row_for("g", &exact, extended).level_range, Some((120, 120)));
    }

    #[test]
    fn ladder_rows_rank_and_drop_empty_slots() {
        use d2_bnet::mcp_server::{LadderData, LadderEntry};
        let entry = |name: &str, stats: u32| {
            let mut n = name.as_bytes().to_vec();
            n.resize(16, 0);
            LadderEntry { experience: 7, stats, name: n }
        };
        // PvPGN d2dbs pads a ladder with zeroed slots
        let lists = [LadderData { rank_base: 4, name_size: 16, entries: vec![entry("first", 0x0301), entry("second", 0x0502), entry("", 0), entry("", 0)] }];
        let rows = ladder_rows(&lists);
        assert_eq!(rows.iter().map(|r| (r.rank, r.name.as_str())).collect::<Vec<_>>(), [(5, "first"), (6, "second")]);
        assert_eq!(rows[0].class, 1);
        assert!(ladder_rows(&[LadderData { rank_base: 0, name_size: 16, entries: vec![entry("", 0)] }]).is_empty());
    }

    #[test]
    fn chat_statstring_refreshes_lobby_roster_appearance() {
        let mut roster = vec![character(0x20, 40)];
        // Build a synthetic D2XP chat statstring (`PX2DLocal,Ab,<33-byte statstring>`) with armor byte 0x05 in slot 1.
        let mut raw = [0xffu8; 33];
        raw[0] = 0x84; // version / count lo
        raw[1] = 0x80; // count hi
        raw[2] = 0x02; // helm (appearance[0])
        raw[3] = 0x05; // torso armor (appearance[1])
        raw[13] = 4; // class 3 -> wire class 4 (Paladin)
        raw[25] = 41; // level
        raw[26] = 0x20; // flags low (expansion)
        raw[27] = 0x01; // flags high
        let mut stat = b"PX2DLocal,Ab,".to_vec();
        stat.extend_from_slice(&raw);

        assert!(apply_chat_statstring_to_roster(&mut roster, Some("Ab"), &stat));
        let summary = roster[0].summary.as_ref().unwrap();
        assert_eq!(summary.appearance[0], 0x02);
        assert_eq!(summary.appearance[1], 0x05);
        assert_eq!(summary.level, 41);
        // Same statstring again reports no change.
        assert!(!apply_chat_statstring_to_roster(&mut roster, Some("Ab"), &stat));
        // Another character's statstring does not overwrite Ab.
        let mut other = b"PX2DLocal,Other,".to_vec();
        other.extend_from_slice(&raw);
        assert!(!apply_chat_statstring_to_roster(&mut roster, Some("Ab"), &other));
    }

    #[test]
    fn realm_logon_retries_transient_unavailable_until_clear() {
        let (tx, rx) = mpsc::channel();
        let mut later = Vec::new();
        let mut state = (0usize, 0usize);
        let value = retry_realm_logon(
            &mut state,
            &rx,
            Some(&mut later),
            Duration::from_secs(2),
            Duration::from_millis(10),
            |(attempts, _)| {
                *attempts += 1;
                if *attempts == 2 {
                    tx.send(Cmd::Friends).unwrap();
                }
                if *attempts < 4 {
                    Err(RealmError::Refused {
                        step: "realm logon",
                        code: bs::realm_logon::UNAVAILABLE,
                        info: None,
                    })
                } else {
                    Ok("ticket")
                }
            },
            |(_, pumps), _| {
                *pumps += 1;
                Ok(())
            },
        )
        .expect("transient unavailable clears within budget");
        assert_eq!(value, "ticket");
        assert_eq!(state, (4, 3));
        assert!(matches!(later.as_slice(), [Cmd::Friends]));
    }

    #[test]
    fn realm_logon_fails_cleanly_when_unavailable_budget_exhausted() {
        let (_tx, rx) = mpsc::channel();
        let mut later = Vec::new();
        let mut attempts = 0usize;
        let started = std::time::Instant::now();
        let err = retry_realm_logon(
            &mut attempts,
            &rx,
            Some(&mut later),
            Duration::from_millis(75),
            Duration::from_millis(15),
            |n| {
                *n += 1;
                Err::<(), _>(RealmError::Refused {
                    step: "realm logon",
                    code: bs::realm_logon::UNAVAILABLE,
                    info: None,
                })
            },
            |_, _| Ok(()),
        )
        .unwrap_err();
        assert!(matches!(
            err,
            RealmError::Refused { step: "realm logon", code: bs::realm_logon::UNAVAILABLE, info: None }
        ));
        assert!(attempts >= 2, "expected bounded retries before exhaustion, got {attempts}");
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(later.is_empty());
    }

    #[test]
    fn realm_logon_does_not_retry_other_refusals_and_aborts_promptly_on_quit() {
        let (_tx, rx) = mpsc::channel();
        for non_retryable in [
            RealmError::Refused { step: "realm logon", code: bs::realm_logon::FAILED, info: None },
            RealmError::Closed,
            RealmError::Timeout { step: "realm logon" },
        ] {
            let mut attempts = 0usize;
            let mut err = Some(non_retryable);
            let got = retry_realm_logon(
                &mut attempts,
                &rx,
                None,
                Duration::from_secs(2),
                Duration::from_millis(10),
                |n| {
                    *n += 1;
                    Err::<(), _>(err.take().unwrap())
                },
                |_, _| panic!("non-retryable error must not pump or retry"),
            );
            assert!(got.is_err());
            assert_eq!(attempts, 1);
        }

        // Cmd::Quit during retry backoff must abort promptly instead of waiting out the interval.
        let (tx, rx) = mpsc::channel();
        let mut later = vec![Cmd::Friends];
        let mut attempts = 0usize;
        let started = std::time::Instant::now();
        let got = retry_realm_logon(
            &mut attempts,
            &rx,
            Some(&mut later),
            Duration::from_secs(10),
            Duration::from_secs(5),
            |n| {
                *n += 1;
                tx.send(Cmd::Quit).unwrap();
                Err::<(), _>(RealmError::Refused {
                    step: "realm logon",
                    code: bs::realm_logon::UNAVAILABLE,
                    info: None,
                })
            },
            |_, _| panic!("quit must abort before pumping"),
        );
        assert!(matches!(got, Err(RealmError::Closed)));
        assert_eq!(attempts, 1);
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(later.as_slice(), [Cmd::Quit]));

        // Channel disconnect also aborts immediately.
        let (tx, rx) = mpsc::channel();
        drop(tx);
        let mut attempts = 0usize;
        let started = std::time::Instant::now();
        let got = retry_realm_logon(
            &mut attempts,
            &rx,
            None,
            Duration::from_secs(10),
            Duration::from_secs(5),
            |n| {
                *n += 1;
                Err::<(), _>(RealmError::Refused {
                    step: "realm logon",
                    code: bs::realm_logon::UNAVAILABLE,
                    info: None,
                })
            },
            |_, _| panic!("disconnect must abort before pumping"),
        );
        assert!(matches!(got, Err(RealmError::Closed)));
        assert_eq!(attempts, 1);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn sanitize_region_preference_never_allows_community_for_auto_or_official_buckets() {
        let catalog = vec![
            ms::RegionBucket {
                region_id: "us-east".into(),
                label: "US East".into(),
                tier: ms::REGION_TIER_OFFICIAL,
                player_hosted: false,
                host_name: String::new(),
                probe_addrs: Vec::new(),
                active_games: 1,
                free_seats: 16,
            },
            ms::RegionBucket {
                region_id: "host-eu".into(),
                label: "EU Community".into(),
                tier: ms::REGION_TIER_COMMUNITY,
                player_hosted: true,
                host_name: "HostEU".into(),
                probe_addrs: Vec::new(),
                active_games: 1,
                free_seats: 8,
            },
        ];
        assert_eq!(
            sanitize_region_preference(RegionPreference { preferred_region: None, allow_community: true }, &catalog),
            (None, false)
        );
        assert_eq!(
            sanitize_region_preference(
                RegionPreference { preferred_region: Some("BAD ID!".into()), allow_community: true },
                &catalog,
            ),
            (None, false)
        );
        assert_eq!(
            sanitize_region_preference(
                RegionPreference { preferred_region: Some("us-east".into()), allow_community: false },
                &catalog,
            ),
            (Some("us-east".into()), false)
        );
        assert_eq!(
            sanitize_region_preference(
                RegionPreference { preferred_region: Some("us-east".into()), allow_community: true },
                &catalog,
            ),
            (Some("us-east".into()), false)
        );
        assert_eq!(
            sanitize_region_preference(
                RegionPreference { preferred_region: Some("host-eu".into()), allow_community: true },
                &catalog,
            ),
            (Some("host-eu".into()), true)
        );
    }

    #[test]
    fn publish_regions_does_not_reemit_stale_pre_game_list_after_join_and_return() {
        use super::pvpgn_tests::{Peer, serve_bncs};
        use d2_bnet::mcp_client::McpClient;
        use d2_bnet::mcp_server as msrv;
        use d2_bnet::wire::{CBytes, Ipv4};
        use std::io::Read;
        use std::net::{Ipv4Addr, TcpListener};
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let bncs_log = Arc::new(Mutex::new(Vec::new()));
        let b = bncs_log.clone();
        std::thread::spawn(move || {
            let blob = [&[0x84u8, 0x80][..], &[0xff; 11], &[2], &[0xff; 11], &[1], &[0x61 | 0x80, 0x80, 0x80, 0x80], &[1], &[0xff, 0xff]].concat();
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { break };
                stream.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
                let mut protocol = [0u8; 1];
                if stream.read_exact(&mut protocol).is_err() {
                    continue;
                }
                let mut peer = Peer { stream: stream.into(), buffer: Vec::new(), mcp: false };
                if !peer.fill() {
                    continue;
                }
                peer.mcp = peer.buffer[0] != 0xff;
                if peer.mcp {
                    let blob = blob.clone();
                    std::thread::spawn(move || {
                        while let Some((id, body)) = peer.next() {
                            match McpClient::decode(id, &body).unwrap() {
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
                                McpClient::Motd(_) => peer.send_mcp(msrv::Motd { unknown: 0, text: "motd".into() }.into()),
                                McpClient::GameList(m) => {
                                    peer.send_mcp(
                                        msrv::GameList {
                                            request_id: m.request_id,
                                            index: 1,
                                            players: 2,
                                            status: 0x0030_0004,
                                            game_name: Some("PreGame".into()),
                                            description: Some(String::new()),
                                        }
                                        .into(),
                                    );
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
                                McpClient::JoinGame(m) => peer.send_mcp(
                                    msrv::JoinGame {
                                        request_id: m.request_id,
                                        game_token: 0x21,
                                        unknown: 0,
                                        game_server_ip: Ipv4([127, 0, 0, 1]),
                                        game_hash: 0x0bad_cafe,
                                        result: 0,
                                    }
                                    .into(),
                                ),
                                _ => {}
                            }
                        }
                    });
                } else {
                    let log = b.clone();
                    std::thread::spawn(move || serve_bncs(peer, address.port(), log, 0));
                }
            }
        });

        let (tx, replies) = mpsc::channel();
        let (_cmds, rx) = mpsc::channel();
        let mut later = Vec::new();
        let mut realm = Realm::connect(
            &address.to_string(),
            "loopacc",
            "loopback-only".into(),
            false,
            ClassicAuth::default(),
            &rx,
            &tx,
        )
        .expect("connect");
        let _ = realm.characters().expect("characters");
        assert!(realm.handle(Cmd::ChooseCharacter("PleaseWork".into()), &rx, &tx, &mut later).expect("choose").is_none());

        let Some(Reply::Games(rows)) = realm.handle(Cmd::ListGames, &rx, &tx, &mut later).expect("list games") else {
            panic!("expected Games");
        };
        assert_eq!(rows.len(), 1);
        assert_eq!(realm.last_games.len(), 1);

        let Reply::Joined(joined) = realm.join_game("PreGame", "", ReturnTo::Lobby, None).expect("join") else {
            panic!("expected Joined");
        };
        assert!(realm.last_games.is_empty() && realm.last_games_emitted.is_empty());
        let _ = replies.try_iter().count();

        // Also seed a stale entry to prove game_ended clears before publish_regions.
        realm.last_games.push(("StalePreGame".into(), 1));
        let returned = realm.game_ended(joined.generation, None, &rx, &tx, &mut later).expect("return");
        assert!(matches!(returned, Reply::GameReturned(_)));
        assert!(realm.last_games.is_empty() && realm.last_games_emitted.is_empty());
        realm.publish_regions(&tx);
        let emitted_games: Vec<_> = replies
            .try_iter()
            .filter(|r| matches!(r, Reply::Games(_)))
            .collect();
        assert!(emitted_games.is_empty(), "stale pre-game Reply::Games must not be re-emitted: {emitted_games:?}");

        let Some(Reply::Games(fresh)) = realm.handle(Cmd::ListGames, &rx, &tx, &mut later).expect("fresh list") else {
            panic!("expected fresh Games");
        };
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].name, "PreGame");
        drop(realm);
    }

    #[test]
    fn build_region_options_sorts_auto_then_official_then_community_by_rtt() {
        assert!(build_region_options(&[], &BTreeMap::new()).is_empty());
        let bucket = |region_id: &str, label: &str, tier: u8, player_hosted: bool, host_name: &str, free_seats: u16| {
            ms::RegionBucket {
                region_id: region_id.into(),
                label: label.into(),
                tier,
                player_hosted,
                host_name: host_name.into(),
                probe_addrs: Vec::new(),
                active_games: 1,
                free_seats,
            }
        };
        let catalog = vec![
            bucket("comm-slow", "Community Slow", ms::REGION_TIER_COMMUNITY, true, "Zed", 4),
            bucket("eu-west", "EU West", ms::REGION_TIER_OFFICIAL, false, "", 16),
            bucket("ap-east", "AP East", ms::REGION_TIER_OFFICIAL, false, "", 8),
            bucket("us-east", "US East", ms::REGION_TIER_OFFICIAL, false, "", 32),
            bucket("comm-fast", "Community Fast", ms::REGION_TIER_COMMUNITY, true, "Alice", 6),
        ];
        let mut rtts = BTreeMap::new();
        rtts.insert("eu-west".into(), 95);
        rtts.insert("us-east".into(), 22);
        rtts.insert("comm-fast".into(), 18);

        let options = build_region_options(&catalog, &rtts);
        let ids: Vec<Option<&str>> = options.iter().map(|o| o.id.as_deref()).collect();
        assert_eq!(ids, vec![None, Some("us-east"), Some("eu-west"), Some("ap-east"), Some("comm-fast"), Some("comm-slow")]);
        assert_eq!(options[0], RegionOption::auto());
        assert_eq!((options[1].rtt_ms, options[1].player_hosted, options[1].free_seats), (Some(22), false, 32));
        assert_eq!((options[3].rtt_ms, options[3].player_hosted), (None, false));
        assert_eq!((options[4].rtt_ms, options[4].player_hosted, options[4].host_name.as_str()), (Some(18), true, "Alice"));
        assert_eq!((options[5].rtt_ms, options[5].player_hosted), (None, true));
    }

    #[test]
    fn build_game_rows_joins_case_insensitive_meta_catalog_label_and_live_ping() {
        let catalog = vec![ms::RegionBucket {
            region_id: "eu-west".into(),
            label: "EU West".into(),
            tier: ms::REGION_TIER_COMMUNITY,
            player_hosted: true,
            host_name: "HostA".into(),
            probe_addrs: Vec::new(),
            active_games: 1,
            free_seats: 7,
        }];
        let meta = vec![
            ms::GameRegionMeta {
                game_name: "BaalRun1".into(),
                region_id: "eu-west".into(),
                player_hosted: true,
                host_name: "HostA".into(),
            },
            ms::GameRegionMeta {
                game_name: "TradeRoom".into(),
                region_id: "us-west".into(),
                player_hosted: false,
                host_name: String::new(),
            },
        ];
        let mut rtts = BTreeMap::new();
        rtts.insert("eu-west".into(), 31);
        let games = vec![("baalrun1".into(), 4), ("TradeRoom".into(), 2), ("LegacyGame".into(), 1)];

        let rows = build_game_rows_from(&games, &meta, &catalog, &rtts);
        assert_eq!(
            rows,
            vec![
                GameRow {
                    name: "baalrun1".into(),
                    players: 4,
                    region_label: "EU West".into(),
                    ping_ms: Some(31),
                    player_hosted: true,
                    host_name: "HostA".into(),
                },
                GameRow {
                    name: "TradeRoom".into(),
                    players: 2,
                    region_label: "us-west".into(),
                    ping_ms: None,
                    player_hosted: false,
                    host_name: String::new(),
                },
                GameRow {
                    name: "LegacyGame".into(),
                    players: 1,
                    ..GameRow::default()
                },
            ]
        );
    }

    #[test]
    fn diag_helpers_redact_non_loopback_addrs_and_pick_best_rtt() {
        let addrs = [
            "127.0.0.1:6112".parse::<SocketAddr>().unwrap(),
            "203.0.113.42:4000".parse::<SocketAddr>().unwrap(),
        ];
        let redacted = redact_addrs(&addrs);
        assert!(redacted.contains("loopback:6112"), "{redacted}");
        assert!(redacted.contains("v4:peer#"), "{redacted}");
        assert!(!redacted.contains("203.0.113.42"), "{redacted}");

        let mut rtts = BTreeMap::new();
        rtts.insert("eu-west".into(), 65);
        rtts.insert("us-east".into(), 18);
        assert_eq!(best_region_rtt(&rtts), Some(("us-east", 18)));
        assert_eq!(format_region_rtts(&rtts), "eu-west=65ms,us-east=18ms");
    }
}
