//! `d2r-client realm`: the in-window realm screens over a Battle.net / realm session.
//!
//! The window draws `d2r_ui::frontend` (character select, character create, lobby) from the installed layouts
//! and strings; [`worker`] owns the BNCS and MCP sessions on its own thread. A joined game runs as a child process
//! (`d2r-client play ...`, the C# launcher's command line): winit allows one event loop per process, and the realm
//! session keeps answering Battle.net while the game runs. When the game process ends the worker sends MCP_LEFTGAME
//! and SID_LEAVEGAME. The window returns to the route that started the game.
//!
//! Credentials come from the console launcher (`d2r-realm launch --in-window`) over stdin: account and password, one
//! line each (`--credentials-stdin`), never on the command line or in the environment. The sign-in screen is not
//! built: there is no installed layout for it (a viewer-authored one waits for approval).
//!
//! `--check DIR` drives the same screens headless against the server and writes one PNG per step (create a character
//! with a random name, choose it, create and join a game, enter it with the console client (`attach`), read the list
//! and the game's details while it is in the game, leave, delete the character).
//!
//! The five-second Join refresh, window title and size, and reuse of the confirmation modal for
//! connection messages are client choices. Retail parity is unverified.

#[cfg(d2r_world_host)]
mod stage;
#[cfg(test)]
pub(crate) mod offline_roster;
#[cfg(not(test))]
mod offline_roster;
mod terror_choice;
mod realm_zones;
mod warlock_create;
mod warlock_input;
mod warlock_create_flow;
mod warlock_dialog;
#[cfg(all(test, windows, feature = "world"))]
mod new_character_scene;
mod cinema;
pub(crate) mod preview_act;
#[cfg(test)]
pub(crate) mod worker;
#[cfg(not(test))]
mod worker;
mod region_probe;
mod region_store;
mod return_fence;
#[cfg(d2r_world_host)]
mod embedded;
#[cfg(d2r_world_host)]
mod native_lifecycle;
pub(crate) mod entry_timing;
#[cfg(d2r_world_host)]
pub(crate) mod window_session;
#[cfg(d2r_world_host)]
pub(crate) mod checked_handoff;
#[cfg(d2r_world_host)]
mod device_lease;
#[cfg(d2r_world_host)]
pub(crate) mod game_lease;
#[cfg(d2r_world_host)]
mod leased_open;
pub(crate) mod global_chat;
pub(crate) mod refusals; // Realm refusals in the installed game text (play: 0xB4 ends)
mod tcpip; // The TCP/IP game (no --server): local characters, a hosted or joined open game
mod account; // The account screens and the e-mail address request
mod check_account; // Their live pass (--check --login-screen, D2R_ACCOUNT_CHECK=1)
mod check_refusals; // The live pass of the refusal texts (--check --refusals)
mod login; // The Battle.net sign-in screen (no --credentials-stdin)
pub(crate) mod login_brand;
pub(crate) mod online_handoff;
pub(crate) mod online_preset;
mod lobby_check; // The live check's lobby steps
mod lobby_state; // Lobby members, right click
pub mod lobby_shots; // `d2r-client lobby-shots DIR`
#[cfg(any(test, d2r_world_host))]
mod lobby_capture; // Map lobby scenes to their capture views.
#[cfg(d2r_world_host)]
mod realm_loop; // Unattended full session-loop audit
mod tcpip_auto; // tcpip-mp 1212 (--test-drivers only): the unattended TCP/IP host / join of a two-client run

use std::io::BufRead;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

use d2r_client_core::diag;
use d2r_ui::assets::GameReader;
use d2r_ui::frontend::character_create::{CharacterCreate, CreateEvent, NewCharacter};
use d2r_ui::frontend::chat::{ChatLine, ChatView, HISTORY};
use d2r_ui::frontend::friends::{FriendRow, FriendsView};
use d2r_ui::frontend::ladder::{LadderChoice, LadderRow, LadderView};
use d2r_ui::frontend::character_select::{CharacterSelect, RosterTab, SelectEvent};
use d2r_ui::frontend::lobby::{GameDetailsRow, GameRow, Lobby, LobbyEvent, LobbyFrame, TAB_CREATE, TAB_JOIN, TAB_LADDER};
use d2r_ui::frontend::modal::Modal;
use d2r_ui::frontend::play_difficulty::{self, PlayDifficultyState};
use d2r_ui::frontend::text_input::TextKey;
use d2r_ui::frontend::waiting::{self, JoinModal};
use d2r_ui::frontend::tcpip::{JoinEvent, JoinPanel, JoinState, TcpipMode};
use d2r_ui::frontend::{CharacterRow, Layouts, RegionOption};
use d2r_ui::options::store::Shared as Settings;
use d2r_ui::overlay::{Overlay, Screen as OverlayScreen, VK_ESCAPE};
use d2r_ui::ui::{Input, Ui};
use d2_bnet::session::{ClassicAuth, GameTicket};

use crate::presentation::Wake;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey};
use winit::window::{Window, WindowId};

pub use worker::{Cmd, Reply, Worker};
use worker::{CommittedReturn, GameGeneration, JoinedGame, RegionPreference, ReturnTo};
use preview_act::ConfirmedAct;
use return_fence::{GameKey, ReturnFence};

/// The MCP_REQUESTLADDERDATA ladder type of a ladder the lobby names (the Ladder tab, a member's rank). The engine's
/// lobby UI carries no realm protocol: d2-proto `d2_bnet::mcp_client::ladder_type` (BNETDocs) maps it here.
pub(crate) fn mcp_ladder_type(l: LadderChoice) -> u8 {
    d2_bnet::mcp_client::ladder_type(l.expansion, l.hardcore, l.class)
}

const DEFAULT_SERVER: &str = "127.0.0.1";
/// Launcher secrets removed from the environment of every started game process.
const LAUNCHER_ENV: [&str; 2] = ["D2R_REALM_PASSWORD", "D2R_REALM_GAME_PASSWORD"];
const REFRESH_S: f64 = 5.;
const FRAME: Duration = Duration::from_millis(16);
const USAGE: &str = "Usage: d2r-client realm [--server HOST] [--require-email] [--registration-url HTTPS_URL] [--credentials-stdin] [--check DIR [--create-account | --login-screen] [--refusals COUNT]]\n\
       d2r-client --rust-gateway realm --server HOST [--credentials-stdin --check DIR]\n\
       d2r-client --rust-gateway --d2r realm --server 127.0.0.1 (3.4 private realm, build 95032)\n\
Use --rust-gateway only with a Rust gateway that supports saved character acts. Without --d2r gameplay uses 1.14d rules.\n\
       d2r-client realm [--server-exe PATH] [--server-data legacy|d2r] [--server-data-dir DIR]\n\
Use --shared-stash only with --d2r, build 95032 and a matching game server.\n\
For 3.4 rules, add --d2r to offline TCP/IP or a private Rust gateway. --server-data d2r alone keeps 1.14d rules.\n\
Without --server (and without --check) the window opens the TCP/IP game: the local characters, Play or Host with a\n\
local d2-server (--server-exe, default d2-server.exe beside the client) and Join by address.\n\
With --server and without --credentials-stdin the window opens on the Battle.net sign-in screen. --credentials-stdin is for --check:\n\
the account and password come on stdin. --check --login-screen types them into the screen.\n\
PvPGN realms: the client answers their Diablo II 1.14d version check itself (no classic game files, no CD keys).\n\
--realm-preset PATH (or D2R_REALM_PRESET=PATH) names a realm.json: the offline window then enables its Online tab, which restarts the client online on that realm.\n\
D2R_REALM_SPKI_PINS=HEX[,HEX...] pins the QUIC gateway's public key (with --quic-only, like --realm-spki-pin).\n\
--check --refusals COUNT runs the refusal pass instead: COUNT characters on the account, a missing game, a refused\n\
channel, a friend position update and a duplicate game create.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Screen {
    Connecting,
    Select,
    Create,
    Lobby,
    InGame,
    Closed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DiagScreen {
    Login,
    Connecting,
    Select,
    Create,
    Lobby,
    InGame,
    Closed,
}

impl DiagScreen {
    fn of(screen: Screen, login_active: bool) -> Self {
        if login_active {
            return Self::Login;
        }
        match screen {
            Screen::Connecting => Self::Connecting,
            Screen::Select => Self::Select,
            Screen::Create => Self::Create,
            Screen::Lobby => Self::Lobby,
            Screen::InGame => Self::InGame,
            Screen::Closed => Self::Closed,
        }
    }

    const fn id(self) -> u32 {
        match self {
            Self::Login => 10,
            Self::Connecting => 11,
            Self::Select => 12,
            Self::Create => 13,
            Self::Lobby => 14,
            Self::InGame => 15,
            Self::Closed => 16,
        }
    }

    const fn name(self) -> &'static str {
        match self {
            Self::Login => "realm:login",
            Self::Connecting => "realm:connecting",
            Self::Select => "realm:select",
            Self::Create => "realm:create",
            Self::Lobby => "realm:lobby",
            Self::InGame => "realm:in_game",
            Self::Closed => "realm:closed",
        }
    }
}

// Only a deliberate choice on the checked window's live opening job may wait.
// A roster has no durable incarnation ID. Invalidate on replacement even if all
// displayed fields compare equal, and compare the remaining inputs at dispatch.
#[derive(PartialEq, Eq)]
struct StageChoice {
    index: usize,
    row: CharacterRow,
    max: u8,
    difficulty: u8,
    account: String,
    host: Option<(bool, u16)>,
    zones: Option<[bool; 3]>,
    preference: bool,
}

enum PrivatePlay {
    Picking(String),
    Starting(String),
    Returning(String),
}

/// The realm screens' state machine; commands for the worker collect in `outbox`.
pub struct Frontend {
    pub screen: Screen,
    pub status: String,
    pub rows: Vec<(CharacterRow, u8)>,
    /// Per-character native 3.4 edition (`1` Classic, `2` Expansion, `3` RotW) parallel to `rows` (empty on legacy realms).
    pub(super) online_editions: Vec<Option<u8>>,
    offline_rows: Vec<CharacterRow>,
    /// Native v105 edition (`1` Classic, `2` Expansion, `3` Reign of the Warlock) parallel to `offline_rows`.
    pub(super) offline_editions: Vec<Option<u8>>,
    /// Only the connected client's read-only Offline tab. TCP/IP receives local looks from its worker.
    nearby_looks: Vec<worker::Look>,
    pub chosen: Option<usize>,
    pub select: CharacterSelect,
    pub create: CharacterCreate,
    warlock: warlock_dialog::State,
    pub lobby: Lobby,
    pub regions: Vec<RegionOption>,
    pub play_difficulty: PlayDifficultyState,
    saved_region_id: Option<String>,
    region_store: Option<region_store::RegionStore>,
    pub games: Vec<GameRow>,
    pub details: Option<GameDetailsRow>,
    /// game list replies so far (an empty list is still a reply)
    pub games_seen: u32,
    pub busy: bool,
    /// a realm message over any screen (errors, the closed session)
    pub notice: Option<Modal>,
    // Only a failure reported for this generation explains its disconnected return.
    game_notice_for: Option<GameGeneration>,
    private_play: Option<PrivatePlay>,
    #[cfg_attr(not(test), allow(dead_code))]
    terror_zones: bool,
    realm_zones: realm_zones::State,
    pub joined: Option<JoinedGame>,
    #[cfg(d2r_world_host)]
    witness_roster: Option<GameGeneration>,
    return_fence: ReturnFence,
    stage_entry_blocked: bool,
    stage_opening: bool,
    stage_choice: Option<StageChoice>,
    choice_frame_ready: bool,
    /// tcpip-mp 1212: games joined (`Reply::Joined`); the TCP/IP auto driver counts its games by it, since the select
    /// does not draw while the game runs.
    joined_count: u32,
    /// a create waiting for the server: since when (`now`) and the queue position, once sent
    pub queue: Option<(f64, Option<u32>)>,
    /// the join modal: the join request or the game's D2GS logon is under way, or it failed
    pub join_wait: Option<JoinModal>,
    /// the lobby chat: history, channel, the server's channel list and the channel's users
    pub chat: Vec<ChatLine>,
    pub channel: String,
    pub channels: Vec<String>,
    pub users: Vec<String>,
    /// the signed-in account and its friends list
    pub account: String,
    /// The realm's MCP_MOTD of the last lobby entry (stored only; its D2R placement is UNRESOLVED)
    pub realm_motd: Option<String>,
    pub friends: Vec<FriendRow>,
    /// friends list replies so far
    pub friends_seen: u32,
    /// the ladder entries held for `ladder_choice`, by rank; `ladder_complete` once a reply adds no rank
    pub ladder_choice: Option<LadderChoice>,
    pub ladder: Vec<LadderRow>,
    pub ladder_complete: bool,
    pub exit: bool,
    /// character select's ribbon requests the host window answers (Options, Cinematics, Credits)
    pub host_events: Vec<SelectEvent>,
    pub outbox: Vec<Cmd>,
    /// the roster's statstring appearance (the 3D stage's heroes, `stage`)
    pub looks: Vec<worker::Look>,
    refreshed: f64,
    now: f64,
    pub lobby_ext: lobby_state::LobbyExt,
    /// The sign-in screen until the session signed in (`login`)
    pub login: Option<login::LoginStage>,
    /// Name of a newly created character to auto-select upon returning to Character Select.
    pending_created_name: Option<String>,
    /// The TCP/IP join panel and the character it joins with
    tcpip_join: Option<(JoinPanel, String)>,
    /// The last joined address and the public host's port (the settings store's, synced by the window)
    tcpip_address: String,
    pub tcpip_port: u16,
    diag_screen: Option<DiagScreen>,
    diag_region_summary: Option<(usize, Option<String>, Option<u16>)>,
}

impl Default for Frontend {
    fn default() -> Self {
        Self {
            screen: Screen::Connecting,
            status: "@strConnecting".into(),
            rows: Vec::new(),
            online_editions: Vec::new(),
            offline_rows: Vec::new(),
            offline_editions: Vec::new(),
            nearby_looks: Vec::new(),
            chosen: None,
            select: CharacterSelect::default(),
            create: CharacterCreate::default(),
            warlock: warlock_dialog::State::default(),
            lobby: Lobby::default(),
            regions: Vec::new(),
            play_difficulty: PlayDifficultyState::default(),
            saved_region_id: None,
            region_store: None,
            games: Vec::new(),
            details: None,
            games_seen: 0,
            busy: true,
            notice: None,
            game_notice_for: None,
            private_play: None,
            terror_zones: false,
            realm_zones: realm_zones::State::new(crate::ruleset::realm_terror_zones()),
            joined: None,
            #[cfg(d2r_world_host)]
            witness_roster: None,
            return_fence: ReturnFence::default(),
            stage_entry_blocked: false,
            stage_opening: false,
            stage_choice: None,
            choice_frame_ready: false,
            joined_count: 0,
            queue: None,
            join_wait: None,
            chat: Vec::new(),
            channel: String::new(),
            channels: Vec::new(),
            users: Vec::new(),
            account: String::new(),
            realm_motd: None,
            friends: Vec::new(),
            friends_seen: 0,
            ladder_choice: None,
            ladder: Vec::new(),
            ladder_complete: false,
            exit: false,
            host_events: Vec::new(),
            outbox: Vec::new(),
            looks: Vec::new(),
            refreshed: 0.,
            now: 0.,
            lobby_ext: Default::default(),
            login: None,
            pending_created_name: None,
            tcpip_join: None,
            tcpip_address: String::new(),
            tcpip_port: tcpip::DEFAULT_PORT,
            diag_screen: None,
            diag_region_summary: None,
        }
    }
}

fn format_realm_net_header(ctx: &diag::Context, transport: &str) -> String {
    let version = if ctx.version.is_empty() { env!("CARGO_PKG_VERSION") } else { ctx.version.as_str() };
    let os_arch = if ctx.os_arch.is_empty() {
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
    } else {
        ctx.os_arch.clone()
    };
    let features = if ctx.features.is_empty() { "-" } else { ctx.features.as_str() };
    let transport = if !transport.is_empty() {
        transport
    } else if !ctx.transport.is_empty() {
        ctx.transport.as_str()
    } else {
        "-"
    };
    let gateway = if ctx.gateway.is_empty() { "-" } else { ctx.gateway.as_str() };
    let region = if ctx.region.is_empty() { "-" } else { ctx.region.as_str() };
    let settings = if ctx.settings_dir.is_empty() { "-" } else { ctx.settings_dir.as_str() };
    format!(
        "# SESSION version={version} os={os_arch} features={features} transport={transport} gateway={gateway} region={region} settings={settings}"
    )
}

#[cfg(test)]
static NET_LOG_TEST_LOCK: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn update_realm_net_header() {
    #[cfg(test)]
    let _net_log_guard = NET_LOG_TEST_LOCK.read().unwrap_or_else(|e| e.into_inner());
    let transport = crate::realm_proof::transport_policy().as_str();
    let mut snapshot = diag::Context::default();
    diag::update_context(|ctx| {
        if ctx.transport.is_empty() {
            ctx.transport = transport.to_owned();
        }
        snapshot = ctx.clone();
    });
    diag::net_log::set_header(format_realm_net_header(&snapshot, transport));
}

impl Frontend {
    /// Character select of the TCP/IP game: the Offline tab, Play or Host by `public`.
    pub fn tcpip(public: bool, port: u16) -> Self {
        let mut front = Self { tcpip_port: port, ..Self::default() };
        front.select.tcpip = Some(TcpipMode { public, online: false });
        front.select.set_roster(RosterTab::Offline);
        front
    }

    fn tcpip_from_settings(settings: &Settings) -> Self {
        let mut front = Self::tcpip(false, tcpip::DEFAULT_PORT);
        front.sync_tcpip(settings);
        front.sync_tcpip_buttons();
        front
    }

    pub(super) fn sync_tcpip_buttons(&mut self) {
        if self.select.tcpip.is_none() {
            self.select.tcpip_create = false;
            self.select.tcpip_convertible.clear();
            return;
        }
        if crate::ruleset::d2r() {
            // When a creation offer token is active, `draw_warlock_entry` owns the Create button.
            // When no token is active (e.g. blocked by a duplicate save), keep Create clickable so
            // clicking it triggers a refresh that surfaces the exact blocker to the user.
            self.select.tcpip_create = self.warlock.is_bound() && !self.warlock.has_token();
            let editions = offline_roster::nearby_native_editions();
            self.offline_editions = self
                .offline_rows
                .iter()
                .map(|row| editions.get(&row.name.to_lowercase()).copied())
                .collect();
            self.select.tcpip_convertible = Self::compute_tcpip_convertible(&self.offline_rows, &self.offline_editions);
        } else {
            self.select.tcpip_create = true;
            self.offline_editions.clear();
            self.select.tcpip_convertible.clear();
        }
    }

    /// Classic (edition 1) converts to Expansion; Expansion (edition 2) converts to RotW only while RotW is available.
    pub(super) fn compute_tcpip_convertible(rows: &[CharacterRow], editions: &[Option<u8>]) -> Vec<bool> {
        rows.iter()
            .enumerate()
            .map(|(i, row)| {
                editions.get(i).copied().flatten().is_some_and(|ed| {
                    (ed == d2_save::d2r::game_version::CLASSIC && !row.expansion)
                        || (ed == d2_save::d2r::game_version::EXPANSION
                            && row.expansion
                            && crate::ruleset::edition_available(d2_save::d2r::game_version::WARLOCK))
                })
            })
            .collect()
    }

    /// True when character row `index` on the active roster tab belongs to Reign of the Warlock
    /// and is locked because `ROTW_DLC` is unavailable.
    pub(super) fn is_row_rotw_locked(&self, index: usize) -> bool {
        if crate::ruleset::rotw_available() {
            return false;
        }
        match self.select.roster() {
            RosterTab::Offline => {
                let row = self.offline_rows.get(index);
                let edition = self.offline_editions.get(index).copied().flatten();
                edition == Some(d2_save::d2r::game_version::WARLOCK)
                    || row.is_some_and(|r| r.class == 7)
            }
            RosterTab::Online => {
                let row = self.rows.get(index).map(|(r, _)| r);
                let edition = self.online_editions.get(index).copied().flatten();
                edition == Some(d2_save::d2r::game_version::WARLOCK)
                    || row.is_some_and(|r| r.class == 7)
            }
        }
    }

    /// First character row index on the active roster tab that is not RotW-locked.
    pub(super) fn first_unlocked_row(&self, count: usize) -> Option<usize> {
        (0..count).find(|&i| !self.is_row_rotw_locked(i))
    }

    fn refuse_rotw(&mut self) {
        self.notice = Some(Modal::message(crate::ruleset::ROTW_UNAVAILABLE));
    }

    /// Draw a clear locked visual state over any RotW-locked rows in `CharacterList` and show a
    /// hover tooltip with [`crate::ruleset::ROTW_UNAVAILABLE`] when the pointer hovers over one.
    fn draw_locked_rotw_overlay(
        &self,
        ui: &mut Ui<'_>,
        l: &Layouts,
        locked: &[bool],
    ) {
        use d2r_ui::draw::Rect;
        use d2r_ui::frontend::{tree, wrapped_text};
        use d2r_ui::text::{HAlign, VAlign};

        if !locked.iter().any(|&v| v) {
            return;
        }
        let Some(li) = l.select.index("CharacterList") else {
            return;
        };
        let row_h = l
            .select
            .index_in(li, "CharacterTemplate")
            .map_or(184., |i| l.select.nodes[i].size[1]);
        let view = tree::rect(ui, &l.select.nodes[li], [0., 0.]);
        let scroll = ui
            .st
            .scroll
            .get(&d2r_ui::ui::id(&["frontend/select/scroll"]))
            .copied()
            .unwrap_or(0.);

        let Some(mut badge_style) = l.select.get("Name").map(|n| n.style("style")) else {
            return;
        };
        badge_style.size = (badge_style.size * 0.58).max(16.);
        badge_style.color = [0.98, 0.78, 0.62, 1.0];
        badge_style.h = HAlign::Center;
        badge_style.v = VAlign::Center;

        let badge_text = "LOCKED";
        let badge_w = ui.text_width(badge_text, &badge_style) + ui.px(28.);
        let badge_h = ui.px(44.);
        let border = ui.px(2.).max(1.);
        let mut hovered_rect: Option<Rect> = None;

        ui.push_clip(view);
        for (r, &is_locked) in locked.iter().enumerate() {
            if !is_locked {
                continue;
            }
            let dy = row_h * r as f32 - scroll / ui.scale;
            if (dy + row_h) * ui.scale < 0. || dy * ui.scale > view.h {
                continue;
            }
            let row_rect = Rect::new(view.x, view.y + dy * ui.scale, view.w, ui.px(row_h));
            ui.fill(row_rect, [0.04, 0.03, 0.03, 0.65]);
            let border_color = [0.62, 0.28, 0.22, 0.9];
            ui.fill(Rect::new(row_rect.x, row_rect.y, row_rect.w, border), border_color);
            ui.fill(Rect::new(row_rect.x, row_rect.bottom() - border, row_rect.w, border), border_color);
            ui.fill(Rect::new(row_rect.x, row_rect.y, border, row_rect.h), border_color);
            ui.fill(Rect::new(row_rect.right() - border, row_rect.y, border, row_rect.h), border_color);

            let pill = Rect::new(
                row_rect.right() - badge_w - ui.px(22.),
                row_rect.bottom() - badge_h - ui.px(18.),
                badge_w,
                badge_h,
            );
            ui.fill(pill, [0.22, 0.07, 0.06, 0.94]);
            ui.fill(Rect::new(pill.x, pill.y, pill.w, border), [0.85, 0.42, 0.32, 0.95]);
            ui.fill(Rect::new(pill.x, pill.bottom() - border, pill.w, border), [0.85, 0.42, 0.32, 0.95]);
            ui.fill(Rect::new(pill.x, pill.y, border, pill.h), [0.85, 0.42, 0.32, 0.95]);
            ui.fill(Rect::new(pill.right() - border, pill.y, border, pill.h), [0.85, 0.42, 0.32, 0.95]);
            ui.text(badge_text, &badge_style, pill);

            if !ui.pointer_blocked() && row_rect.contains(ui.input.cursor) {
                hovered_rect = Some(row_rect);
            }
        }
        ui.pop_clip();

        // If every row is locked and selection was forced onto a locked row, dim Play/Host/Join.
        if self.select.selected.is_some_and(|i| locked.get(i) == Some(&true)) {
            for button in ["QuickPlayButton", "SecondaryContextButton"] {
                if let Some(node) = l.menu.get(button) {
                    let r = tree::rect(ui, node, [0., 0.]);
                    ui.fill(r, [0.03, 0.03, 0.03, 0.55]);
                }
            }
        }

        if let Some(row_rect) = hovered_rect {
            let mut tip_style = badge_style;
            tip_style.size = (tip_style.size * 1.05).max(17.);
            tip_style.color = [0.97, 0.91, 0.80, 1.0];
            tip_style.h = HAlign::Left;
            tip_style.v = VAlign::Top;

            let pad = ui.px(20.);
            let tip_w = ui.px(560.).min(view.x - ui.px(32.)).max(ui.px(260.));
            let inner_w = (tip_w - pad * 2.).max(ui.px(120.));
            let text_h = ui.px(130.);
            let tip_h = text_h + pad * 2.;
            let tip_x = (view.x - tip_w - ui.px(18.)).max(ui.px(16.));
            let tip_y = row_rect.y.clamp(ui.px(16.), (ui.h - tip_h - ui.px(16.)).max(ui.px(16.)));
            let tip = Rect::new(tip_x, tip_y, tip_w, tip_h);
            ui.fill(tip, [0.04, 0.04, 0.05, 0.95]);
            let frame_color = [0.76, 0.56, 0.30, 0.95];
            ui.fill(Rect::new(tip.x, tip.y, tip.w, border), frame_color);
            ui.fill(Rect::new(tip.x, tip.bottom() - border, tip.w, border), frame_color);
            ui.fill(Rect::new(tip.x, tip.y, border, tip.h), frame_color);
            ui.fill(Rect::new(tip.right() - border, tip.y, border, tip.h), frame_color);
            let inner = Rect::new(tip.x + pad, tip.y + pad, inner_w, text_h);
            wrapped_text(ui, crate::ruleset::ROTW_UNAVAILABLE, &tip_style, inner);
        }
    }

    fn set_tcpip_public(&mut self, settings: &Settings, public: bool) {
        if let Ok(mut store) = settings.write() {
            store.set(tcpip::PUBLIC_ID, serde_json::Value::Bool(public));
            if let Err(e) = store.save() {
                eprintln!("tcpip-ui: the multiplayer setting was not saved: {e}");
            }
        }
        self.sync_tcpip(settings);
    }

    /// Follow both the multiplayer toggle and the game settings page.
    fn sync_tcpip(&mut self, settings: &Settings) {
        let Some(mode) = &mut self.select.tcpip else {
            return;
        };
        let Ok(store) = settings.read() else {
            // A deferred host must never start with cached visibility or port.
            self.cancel_stage_choice();
            return;
        };
        let choice = tcpip::HostChoice::read(&store);
        mode.public = choice.public;
        self.tcpip_port = choice.port;
    }

    fn send(&mut self, cmd: Cmd) {
        self.busy |= !matches!(cmd, Cmd::GameDetails(_) | Cmd::ListGames | Cmd::GameEnded { .. } | Cmd::CancelCreate | Cmd::Chat(_) | Cmd::JoinChannel(_) | Cmd::Friends | Cmd::AddFriend(_) | Cmd::RemoveFriend(_) | Cmd::Ladder { .. } | Cmd::Lobby(_)); // Cmd::Lobby
        match &cmd {
            Cmd::JoinGame { .. } => {
                self.join_wait = Some(JoinModal::Wait);
                self.lobby.join_password.clear();
            }
            Cmd::CreateGame(_) | Cmd::CreateGameZones { .. } => self.lobby.game_password.clear(),
            _ => {}
        }
        self.outbox.push(cmd);
    }

    pub(super) fn bind_region_store(&mut self, dir: PathBuf, server: impl Into<String>) {
        let store = region_store::RegionStore::new(dir, server);
        self.saved_region_id = store.load();
        self.region_store = Some(store);
        if !self.regions.is_empty() {
            self.apply_online_regions();
        }
    }

    pub(super) fn clear_regions(&mut self) {
        self.regions.clear();
        self.diag_region_summary = None;
        diag::update_context(|ctx| ctx.region.clear());
        update_realm_net_header();
        self.lobby.set_regions(Vec::new());
        self.play_difficulty.set_regions(Vec::new());
    }

    fn persist_saved_region(&self) {
        if let Some(store) = &self.region_store
            && let Err(e) = store.save(self.saved_region_id.as_deref())
        {
            eprintln!("d2r-client realm: region preference was not saved: {e}");
        }
    }

    fn apply_online_regions(&mut self) {
        if self.select.tcpip.is_some() || self.select.roster() != RosterTab::Online {
            self.lobby.set_regions(Vec::new());
            self.play_difficulty.set_regions(Vec::new());
            return;
        }
        self.lobby.set_regions(self.regions.clone());
        self.play_difficulty.set_regions(self.regions.clone());
        let idx = region_store::resolve_region_index(&self.regions, self.saved_region_id.as_deref());
        self.lobby.selected_region = idx;
        self.play_difficulty.selected_region = idx;
    }

    fn apply_lobby_regions(&mut self) {
        if self.select.tcpip.is_some() || self.select.roster() != RosterTab::Online {
            self.lobby.set_regions(Vec::new());
            return;
        }
        self.lobby.set_regions(self.regions.clone());
        self.lobby.selected_region = region_store::resolve_region_index(&self.regions, self.saved_region_id.as_deref());
    }

    fn set_user_region_id(&mut self, region_id: Option<String>) {
        self.saved_region_id = region_store::sanitize_region_id(region_id.as_deref());
        if self.select.tcpip.is_none() && self.select.roster() == RosterTab::Online {
            if !self.lobby.regions.is_empty() {
                self.lobby.selected_region =
                    region_store::resolve_region_index(&self.lobby.regions, self.saved_region_id.as_deref());
            }
            if !self.play_difficulty.regions.is_empty() {
                self.play_difficulty.selected_region =
                    region_store::resolve_region_index(&self.play_difficulty.regions, self.saved_region_id.as_deref());
            }
        }
        self.persist_saved_region();
    }

    fn sync_region_change_from_dropdown(&mut self, from_lobby: bool, prev_idx: usize) {
        if self.select.tcpip.is_some() || self.select.roster() != RosterTab::Online {
            return;
        }
        let (regions, selected_idx) = if from_lobby {
            (&self.lobby.regions, self.lobby.selected_region)
        } else {
            (&self.play_difficulty.regions, self.play_difficulty.selected_region)
        };
        if regions.is_empty() || selected_idx == prev_idx {
            return;
        }
        let chosen_id = regions.get(selected_idx).and_then(|r| r.id.clone());
        self.set_user_region_id(chosen_id);
    }

    fn commit_region_on_create(&mut self, from_lobby: bool) {
        if self.select.tcpip.is_some() || self.select.roster() != RosterTab::Online {
            return;
        }
        let (regions_empty, selected_idx, expected_idx, chosen_id, in_fallback) = {
            let (regions, selected_idx) = if from_lobby {
                (&self.lobby.regions, self.lobby.selected_region)
            } else {
                (&self.play_difficulty.regions, self.play_difficulty.selected_region)
            };
            let expected_idx = region_store::resolve_region_index(regions, self.saved_region_id.as_deref());
            let chosen_id = regions.get(selected_idx).and_then(|r| r.id.clone());
            let in_fallback = self
                .saved_region_id
                .as_deref()
                .is_some_and(|id| !regions.iter().any(|r| r.id.as_deref() == Some(id)));
            (regions.is_empty(), selected_idx, expected_idx, chosen_id, in_fallback)
        };
        if regions_empty {
            return;
        }
        if selected_idx != expected_idx {
            self.set_user_region_id(chosen_id);
        } else if !in_fallback {
            self.persist_saved_region();
        }
    }

    fn sync_diag_screen(&mut self) {
        let next = DiagScreen::of(self.screen, self.login.is_some());
        if self.diag_screen == Some(next) {
            return;
        }
        let prev = self.diag_screen.replace(next);
        diag::set_screen(next.id(), next.name());
        if let Some(prev) = prev {
            diag::emit_stderr(
                diag::Category::Screen,
                diag::Level::Info,
                &format!("realm screen {} -> {}", prev.name(), next.name()),
            );
        } else {
            diag::emit_stderr(
                diag::Category::Screen,
                diag::Level::Info,
                &format!("realm screen {}", next.name()),
            );
        }
    }

    fn record_diag_regions(&mut self, regions: &[RegionOption]) {
        let buckets = regions.iter().filter(|r| r.id.is_some()).count();
        let best = regions
            .iter()
            .filter(|r| r.id.is_some() && !r.player_hosted && r.rtt_ms.is_some())
            .min_by_key(|r| r.rtt_ms.unwrap_or(u16::MAX))
            .or_else(|| {
                regions
                    .iter()
                    .filter(|r| r.id.is_some() && r.rtt_ms.is_some())
                    .min_by_key(|r| r.rtt_ms.unwrap_or(u16::MAX))
            })
            .or_else(|| regions.iter().find(|r| r.id.is_some()));
        let best_id = best.and_then(|r| r.id.clone());
        let best_rtt = best.and_then(|r| r.rtt_ms);
        let summary = (buckets, best_id.clone(), best_rtt);
        if self.diag_region_summary.as_ref() == Some(&summary) {
            return;
        }
        self.diag_region_summary = Some(summary);
        let ctx_region = match (&best_id, best_rtt) {
            (Some(id), Some(ms)) => format!("{id} ({ms}ms)"),
            (Some(id), None) => id.clone(),
            (None, _) => String::new(),
        };
        diag::update_context(|ctx| {
            ctx.region = ctx_region;
        });
        update_realm_net_header();
        if buckets == 0 {
            diag::emit_stderr(diag::Category::Net, diag::Level::Info, "realm regions cleared");
        } else if let (Some(id), Some(ms)) = (&best_id, best_rtt) {
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Info,
                &format!("realm regions loaded: count={buckets} best={id} rtt_ms={ms}"),
            );
        } else {
            diag::emit_stderr(
                diag::Category::Net,
                diag::Level::Info,
                &format!("realm regions loaded: count={buckets} best=pending"),
            );
        }
    }

    fn show_play_regions(&self) -> bool {
        self.select.tcpip.is_none()
            && self.select.roster() == RosterTab::Online
            && !self.play_difficulty.regions.is_empty()
    }

    fn name(&self, i: usize) -> Option<String> {
        self.rows.get(i).map(|(r, _)| r.name.clone())
    }

    #[cfg(any(test, d2r_world_host))]
    fn stage_looks(&self) -> &[worker::Look] {
        if self.screen == Screen::Select && self.select.roster() == RosterTab::Offline && self.select.tcpip.is_none() {
            &self.nearby_looks
        } else {
            &self.looks
        }
    }

    #[cfg(any(test, d2r_world_host))]
    fn select_stage_input(&self) -> Option<(&str, Option<ConfirmedAct>)> {
        if self.select.roster() == RosterTab::Offline {
            // Use the row drawn by CharacterSelect. A missing or delayed local look must
            // never select another class or borrow a same-name hero from the realm.
            let row = self.offline_rows.get(self.select.selected?)?;
            let look = self.stage_looks().iter().find(|l| l.name == row.name && l.class == row.class)?;
            return Some((&row.name, look.confirmed_act));
        }
        let (row, _) = self.rows.get(self.select.selected?)?;
        let act = self.looks.iter().find(|look| look.name == row.name).and_then(|look| look.confirmed_act);
        Some((row.name.as_str(), act))
    }

    pub fn reply(&mut self, r: Reply) {
        // Observe boundaries before login filtering and before another reply
        // in this drain can restore the same account, row or receipt.
        if matches!(&r, Reply::Account(_) | Reply::Characters(_) | Reply::OnlineEditions(_)
            | Reply::RealmTerrorZones(_) | Reply::CharacterChosen | Reply::Joined(_)
            | Reply::GameReturned(_) | Reply::Queued(_) | Reply::CreateCancelled
            | Reply::Error(_) | Reply::Closed(..) | Reply::WarlockReady { .. }
            // Looks can start a roster replacement in a separate worker drain.
            | Reply::WarlockCreated { .. } | Reply::WarlockRefreshed { .. } | Reply::Looks(_))
        {
            self.cancel_stage_choice();
        }
        let Some(r) = login::reply(self, r) else {
            self.sync_diag_screen();
            return;
        }; // A sign-in under way
        if self.screen == Screen::Closed {
            self.sync_diag_screen();
            return;
        }
        self.apply_reply(r);
        self.sync_diag_screen();
    }

    fn apply_reply(&mut self, r: Reply) {
        match r {
            Reply::Status(s) => self.status = s,
            Reply::WarlockRefreshed { generation, next, result } => self.warlock_refreshed(generation, next, result),
            Reply::WarlockReady { generation, profile } => self.warlock_ready(generation, profile),
            Reply::WarlockCreated { generation, result } => self.warlock_created(generation, result),
            Reply::Looks(_) | Reply::OnlineEditions(_) | Reply::Characters(_) if self.warlock.waiting() => {}
            Reply::OnlineEditions(editions) => self.online_editions = editions,
            Reply::RealmTerrorZones(rows) => self.receive_realm_zones(rows),
            Reply::Characters(rows) => {
                self.clear_realm_zones();
                if self.warlock.open() { self.invalidate_warlock(); }
                if self.select.tcpip.is_some() {
                    // The Offline tab shows the TCP/IP roster, row for row
                    self.offline_rows = rows.iter().map(|(row, _)| row.clone()).collect();
                    self.sync_tcpip_buttons();
                }
                let previous_rows = std::mem::replace(&mut self.rows, rows);
                self.busy = self.return_fence.returning() || (matches!(self.private_play, Some(PrivatePlay::Starting(_))) && self.screen == Screen::Select);
                match self.private_play.take() {
                    Some(PrivatePlay::Picking(name)) => {
                        if let Some((index, _)) = self.play_character(&name) {
                            self.select.selected = Some(index);
                            self.private_play = Some(PrivatePlay::Picking(name));
                        }
                    }
                    Some(PrivatePlay::Starting(name)) => {
                        self.select.selected = self.rows.iter().position(|(row, _)| row.name == name);
                        self.private_play = Some(PrivatePlay::Starting(name));
                    }
                    Some(PrivatePlay::Returning(name)) => {
                        self.select.selected = self.rows.iter().position(|(row, _)| row.name == name);
                        self.private_play = Some(PrivatePlay::Returning(name));
                    }
                    None => {}
                }
                if !self.return_fence.returning() && matches!(self.screen, Screen::Connecting | Screen::Create | Screen::Lobby) {
                    if self.screen == Screen::Create
                        && let Some(created) = self.pending_created_name.take()
                    {
                        // A refresh can reorder the roster even when the new name is absent.
                        // Keep the previous hero by name, never by its old slot.
                        let find = |name: &str| self.rows.iter().position(|(row, _)| row.name.eq_ignore_ascii_case(name));
                        self.select.selected = find(&created).or_else(|| {
                            let (previous, _) = previous_rows.get(self.select.selected?)?;
                            find(&previous.name)
                        });
                    }
                    self.screen = Screen::Select;
                    self.chosen = None;
                }
            }
            Reply::CharacterChosen => {
                if self.return_fence.in_use() { return; }
                self.busy = false;
                self.chat.clear();
                self.channel.clear();
                self.users.clear();
                self.lobby_ext = Default::default();
                self.screen = Screen::Lobby;
                self.lobby = Lobby::open(TAB_JOIN);
                self.apply_lobby_regions();
                self.games.clear();
                self.details = None;
                self.refreshed = self.now;
                self.outbox.push(Cmd::ListGames);
            }
            Reply::Games(g) => {
                if self.lobby.selected.as_ref().is_some_and(|name| !g.iter().any(|row| row.name.eq_ignore_ascii_case(name))) {
                    let name = self.lobby.selected.take().expect("a selected game");
                    self.details = None;
                    if self.lobby.join_name.text().eq_ignore_ascii_case(&name) {
                        self.lobby.join_name.clear();
                        self.lobby.join_password.clear();
                    }
                }
                self.games = g;
                self.games_seen += 1;
                self.refreshed = self.now;
            }
            Reply::Details(d) => self.details = Some(d),
            Reply::Queued(position) => {
                let since = self.queue.map_or(self.now, |(t, _)| t);
                self.queue = Some((since, position));
                if matches!(self.private_play, Some(PrivatePlay::Starting(_))) {
                    self.join_wait = None;
                }
            }
            Reply::CreateCancelled => {
                self.finish_play_request();
                self.busy = false;
                self.queue = None;
            }
            Reply::Joined(game) => {
                if !self.return_fence.accept(GameKey::of(&game)) { return; }
                self.clear_realm_zones();
                self.invalidate_warlock();
                self.tcpip_join = None;
                self.busy = false;
                self.queue = None;
                self.join_wait = Some(JoinModal::Wait);
                self.screen = Screen::InGame;
                self.joined_count += 1; // tcpip-mp 1212
                self.joined = Some(game);
            }
            Reply::GameReturned(returned) => self.return_fence.observe(returned),
            Reply::Error(e) => {
                if self.screen == Screen::Create {
                    self.pending_created_name = None;
                }
                // A refused ChooseCharacter never entered Lobby. Its index is
                // no longer pending and must not veto a later private Play.
                if self.screen == Screen::Select {
                    self.chosen = None;
                }
                self.finish_play_request();
                self.busy = self.return_fence.returning() || self.warlock.waiting();
                self.queue = None;
                self.join_wait = None;
                // A failed join shows in the join panel
                match self.tcpip_join.as_mut() {
                    Some((panel, _)) => panel.state = JoinState::Failed(e),
                    None => {
                        self.game_notice_for = None;
                        self.notice = Some(Modal::message(e));
                    }
                }
            }
            Reply::Closed(reason, cause) => {
                eprintln!("d2r-client realm: the session closed on the {:?} screen ({cause:?}): {reason:?}", self.screen);
                let prev_diag_screen = self.diag_screen;
                *self = Self {
                    screen: Screen::Closed,
                    warlock: self.warlock.disconnected(),
                    status: reason.clone(),
                    account: std::mem::take(&mut self.account),
                    saved_region_id: self.saved_region_id.take(),
                    region_store: self.region_store.take(),
                    busy: false,
                    notice: Some(Modal::message(reason)),
                    exit: self.exit,
                    diag_screen: prev_diag_screen,
                    ..Self::default()
                };
                self.sync_diag_screen();
            }
            Reply::Chat(lines) => {
                self.chat.extend(lines);
                let over = self.chat.len().saturating_sub(HISTORY);
                self.chat.drain(..over);
            }
            Reply::Channel(name) => self.channel = name,
            Reply::Channels(list) => self.channels = list,
            Reply::Users(list) => self.users = list,
            Reply::Account(name) => {
                self.clear_realm_zones();
                self.account = name;
            }
            Reply::Motd(text) => self.select.motd = text,
            Reply::RealmMotd(text) => {
                println!("realm realm MOTD (MCP 0x12, stored, not drawn): {text:?}");
                self.realm_motd = Some(text);
            }
            Reply::Friends(list) => {
                self.friends = list;
                self.friends_seen += 1;
            }
            Reply::Ladder { ladder, rows } => self.merge_ladder(ladder, rows),
            Reply::Lobby(r) => self.lobby_ext.reply(r),
            Reply::Looks(looks) => self.looks = looks,
            Reply::Regions(regions) => {
                if self.select.tcpip.is_some() {
                    self.clear_regions();
                } else {
                    self.record_diag_regions(&regions);
                    self.regions = regions;
                    self.apply_online_regions();
                }
            }
            Reply::Email(_) => {} // The sign-in screen takes it (login::reply)
        }
    }

    /// A ladder answer: a new ladder replaces the entries, the same ladder adds the ranks not held yet. A reply that
    /// adds no rank ends the list (realmd ignores the start; PvPGN moves a start past the end back).
    fn merge_ladder(&mut self, ladder: LadderChoice, rows: Vec<LadderRow>) {
        if self.ladder_choice != Some(ladder) {
            self.ladder_choice = Some(ladder);
            self.ladder.clear();
        }
        let before = self.ladder.len();
        for r in rows {
            if let Err(at) = self.ladder.binary_search_by_key(&r.rank, |e| e.rank) {
                self.ladder.insert(at, r);
            }
        }
        self.ladder_complete = self.ladder.len() == before;
    }

    /// The game process reported its D2GS logon ("D2GS LoadSuccess").
    pub fn game_connected(&mut self) {
        self.join_wait = None;
    }

    /// Finish phase changes only after draining all available replies. Closed clears the fence.
    fn finish_worker_batch(&mut self) -> Option<CommittedReturn> {
        let returned = self.return_fence.take_acknowledgement()?;
        let zones = self.realm_zones.after_return.take();
        let committed = returned.commit_with_editions(|looks, online_editions, rows| {
            self.apply_reply(Reply::Looks(looks));
            if let Some(rows) = rows {
                self.online_editions = online_editions;
                // A named return can refresh and reorder CHARLIST2. The worker has
                // already verified the logged-on hero by name and class.
                if self.screen == Screen::Lobby {
                    let hero = self.chosen.and_then(|i| self.name(i));
                    self.chosen = hero.and_then(|name| rows.iter().position(|(r, _)| r.name.eq_ignore_ascii_case(&name)));
                    self.select.selected = self.chosen;
                }
                self.apply_reply(Reply::Characters(rows));
            }
        });
        if !self.return_fence.finish(&committed) { return None; }
        let (_, destination) = committed.key();
        self.busy = false;
        match destination {
            ReturnTo::Lobby => self.outbox.push(Cmd::ListGames),
            ReturnTo::CharacterSelect => {
                self.private_play = None;
                #[cfg(d2r_world_host)]
                { self.witness_roster = Some(committed.key().0); }
            }
        }
        self.commit_warlock_return(&committed);
        if let Some(rows) = zones { self.receive_realm_zones(rows); }
        Some(committed)
    }

    #[cfg(any(test, d2r_world_host))]
    fn game_failure_notice(&mut self, message: String) {
        self.game_notice_for = self.return_fence.active().map(|key| key.generation);
        self.notice = Some(Modal::message(message));
    }

    /// The window/check ended the exact game whose ticket it previously received.
    pub fn game_ended(&mut self, generation: GameGeneration, connected: bool) {
        self.game_ended_with_preview_act(generation, connected, None);
    }

    fn game_ended_with_preview_act(&mut self, generation: GameGeneration, connected: bool, confirmed_act: Option<ConfirmedAct>) {
        let Some(game) = self.return_fence.end(generation) else { return };
        self.joined = None;
        let explained = self.game_notice_for.take() == Some(generation);
        self.join_wait = (!connected && !explained).then_some(JoinModal::CannotConnect);
        self.queue = None;
        self.busy = true;
        self.outbox.retain(|cmd| !matches!(cmd, Cmd::GameEnded { .. } | Cmd::ListGames | Cmd::GameDetails(_) |
            Cmd::JoinGame { .. } | Cmd::CreateGame(_) | Cmd::CancelCreate | Cmd::PlayPrivate { .. } |
            Cmd::CreateGameZones { .. } | Cmd::PlayPrivateZones { .. }));
        self.outbox.push(Cmd::GameEnded { generation, confirmed_act: confirmed_act.filter(|_| connected) });
        match game.destination {
            ReturnTo::CharacterSelect => {
                self.screen = Screen::Select;
                if let Some(PrivatePlay::Starting(name)) = self.private_play.take() {
                    self.private_play = Some(PrivatePlay::Returning(name));
                }
            }
            ReturnTo::Lobby => {
                self.screen = Screen::Lobby;
                self.lobby = Lobby::open(TAB_JOIN);
                self.apply_lobby_regions();
                self.details = None;
                self.games.clear();
                self.refreshed = self.now;
            }
        }
        self.sync_diag_screen();
    }

    fn play_character(&self, name: &str) -> Option<(usize, u8)> {
        self.rows.iter().enumerate().find_map(|(i, (row, max))|
            (row.name == name && !(row.hardcore && row.dead)).then_some((i, *max)))
    }

    fn stage_choice_for(&self, difficulty: u8) -> Option<StageChoice> {
        let PrivatePlay::Picking(name) = self.private_play.as_ref()? else { return None };
        let (index, max) = self.play_character(name)?;
        let host = self.select.tcpip.map(|mode| (mode.public, self.tcpip_port));
        let tab = if host.is_some() { RosterTab::Offline } else { RosterTab::Online };
        if self.screen != Screen::Select || self.exit || self.login.is_some() || self.busy
            || self.notice.is_some() || self.queue.is_some() || self.join_wait.is_some()
            || self.joined.is_some() || self.return_fence.in_use() || self.tcpip_join.is_some()
            || self.warlock.open() || self.warlock.waiting() || !self.host_events.is_empty()
            || self.select.modal_open() || self.chosen.is_some() || self.select.selected != Some(index)
            || self.select.roster() != tab
            || self.is_row_rotw_locked(index) || !play_difficulty::eligible(difficulty, max)
            || self.rows.iter().filter(|(row, _)| row.name.eq_ignore_ascii_case(name)).count() != 1
        {
            return None;
        }
        Some(StageChoice {
            index, row: self.rows[index].0.clone(), max, difficulty, account: self.account.clone(),
            host, zones: self.play_zone_mask(name), preference: self.terror_zones,
        })
    }

    fn cancel_stage_choice(&mut self) {
        if self.stage_choice.take().is_some() && matches!(self.private_play, Some(PrivatePlay::Picking(_))) {
            self.private_play = None;
        }
        self.choice_frame_ready = false;
    }

    #[cfg(any(d2r_world_host, test))]
    fn stage_entry(&mut self, blocked: bool, opening: bool) {
        self.stage_entry_blocked = blocked;
        self.stage_opening = blocked && opening;
        if blocked && !opening {
            if self.stage_choice.is_some() {
                eprintln!("d2r-client realm: cancelled Play because the character stage did not open");
            }
            self.cancel_stage_choice();
        }
    }

    // Called after draining worker replies, immediately before flushing commands.
    // Wait for a real UI frame so Escape on adoption still belongs to the picker.
    #[cfg(any(d2r_world_host, test))]
    fn flush_stage_choice(&mut self) {
        let Some(choice) = &self.stage_choice else { return };
        let difficulty = choice.difficulty;
        if self.stage_choice_for(difficulty).as_ref() != Some(choice) {
            self.cancel_stage_choice();
        } else if self.choice_frame_ready && !self.stage_entry_blocked {
            self.stage_choice = None;
            self.choice_frame_ready = false;
            self.resolve_play_difficulty(Some(difficulty));
        }
    }

    fn resolve_play_difficulty(&mut self, difficulty: Option<u8>) {
        let Some(PrivatePlay::Picking(name)) = &self.private_play else { return };
        let Some(difficulty) = difficulty else {
            self.cancel_stage_choice();
            self.private_play = None;
            return;
        };
        if self.stage_choice.is_some() { return; }
        if self.stage_entry_blocked {
            if self.stage_opening {
                self.stage_choice = self.stage_choice_for(difficulty);
            }
            return;
        }
        if !self.play_character(name).is_some_and(|(_, max)| play_difficulty::eligible(difficulty, max)) {
            return;
        }
        let character = name.clone();
        if self.block_unconfirmed_creation() {
            self.private_play = None;
            return;
        }
        let choice = self.realm_choice(&character, difficulty);
        if self.realm_zones.bound() && (choice.is_none() || self.select.selected.and_then(|i| self.name(i)).as_ref() != Some(&character)) {
            self.private_play = None;
            return;
        }
        self.private_play = Some(PrivatePlay::Starting(character.clone()));
        self.join_wait = Some(JoinModal::Wait);
        // Play or Host a TCP/IP game
        if let Some(mode) = self.select.tcpip {
            self.status.clear();
            let terror_zones = self.creator_terror_zones(&character, difficulty);
            self.send(Cmd::HostTcpip { character, difficulty, public: mode.public, port: self.tcpip_port, terror_zones });
            return;
        }
        let (preferred_region, allow_community) = if self.select.roster() == RosterTab::Online {
            self.commit_region_on_create(false);
            self.play_difficulty.selected_preference()
        } else {
            (None, false)
        };
        let region = RegionPreference { preferred_region, allow_community };
        let timing = entry_timing::commit(entry_timing::Route::PrivatePlay);
        let cmd = match choice {
            Some(terror_zones) => Cmd::PlayPrivateZones { character, difficulty, timing, terror_zones, region },
            None => Cmd::PlayPrivate { character, difficulty, timing, region },
        };
        self.send(cmd);
    }

    fn finish_play_request(&mut self) {
        if self.screen == Screen::Select && matches!(self.private_play, Some(PrivatePlay::Starting(_))) {
            self.private_play = None;
            self.join_wait = None;
        }
    }

    /// CharacterSelect emits a tab click after drawing the previous roster's rows.
    fn needs_roster_redraw(&self, drawn_tab: RosterTab) -> bool {
        self.screen == Screen::Select && self.select.roster() != drawn_tab
    }

    pub fn on_select(&mut self, e: SelectEvent) {
        if self.stage_choice.is_some() {
            self.cancel_stage_choice();
            return;
        }
        // The TCP/IP roster supports local play, join, create, delete and convert; Lobby and Online tab switching are realm-only.
        let tcpip = self.select.tcpip.is_some();
        let realm_only = matches!(e, SelectEvent::Lobby(_) | SelectEvent::Roster(_));
        // The offline window's Online tab is the preset hand-off; the realm-only Offline tab stays read-only
        if tcpip && matches!(e, SelectEvent::Roster(RosterTab::Online)) {
            if !self.busy && self.private_play.is_none() {
                self.host_events.push(e);
            }
            return;
        }
        if (tcpip && realm_only) || (!tcpip && self.select.roster() == RosterTab::Offline
            && matches!(e, SelectEvent::Play(_) | SelectEvent::EnterPlay(_) | SelectEvent::Lobby(_) | SelectEvent::Create | SelectEvent::Delete(_) | SelectEvent::Convert(_) | SelectEvent::Join(_)))
        {
            return;
        }
        match e {
            // Join opens the TCP/IP join panel; the toggle and the cog are the window's
            SelectEvent::Join(i) if tcpip && self.private_play.is_none() && !self.busy && self.tcpip_join.is_none() => {
                if self.is_row_rotw_locked(i) {
                    self.refuse_rotw();
                    return;
                }
                if let Some((row, _)) = self.rows.get(i).filter(|(row, _)| !(row.hardcore && row.dead)) {
                    self.select.selected = Some(i);
                    self.tcpip_join = Some((JoinPanel::new(&self.tcpip_address), row.name.clone()));
                }
            }
            SelectEvent::Join(_) => {}
            SelectEvent::SetPublic(_) | SelectEvent::GameSettings => self.host_events.push(e),
            SelectEvent::Roster(tab) => {
                if !self.busy && tab != self.select.roster() {
                    if tab == RosterTab::Offline {
                        let saves = offline_roster::nearby_saves();
                        self.nearby_looks = worker::local_looks(&saves);
                        self.offline_editions = saves.iter().map(|save| save.native_edition).collect();
                        self.offline_rows = saves.into_iter().map(|save| save.row).collect();
                    }
                    self.select.set_roster(tab);
                    self.apply_online_regions();
                }
            }
            SelectEvent::Select(i) => {
                if self.is_row_rotw_locked(i) {
                    self.refuse_rotw();
                }
            }
            SelectEvent::Play(i) | SelectEvent::EnterPlay(i) if self.private_play.is_none() && !self.busy => {
                if self.is_row_rotw_locked(i) {
                    self.refuse_rotw();
                    return;
                }
                if let Some((row, max_diff)) = self.rows.get(i).filter(|(row, _)| !(row.hardcore && row.dead)).cloned() {
                    if self.block_unconfirmed_creation() { return; }
                    self.select.selected = Some(i);
                    // Even a Normal-only row may have a confirmed Normal Baal record.
                    let has_choice = self.play_zone_mask(&row.name).is_some_and(|d| d[0]) || self.show_play_regions();
                    self.private_play = Some(PrivatePlay::Picking(row.name));
                    // Play (mouse) and Enter (keyboard) on a Normal-only character start Normal
                    // without the Difficulty Modal; Nightmare/Hell characters open it. Community reports: D2R offers no
                    // difficulty choice until Nightmare is unlocked (us.forums.blizzard.com/en/d2r/t/167626). D2R parity is
                    // a hypothesis until a retail capture confirms it. `D2R_REALM_KEYNAV_POLISH=0`: always the modal.
                    if max_diff == 0 && !has_choice && d2r_ui::frontend::character_select::realm_keynav_polish_on() {
                        self.resolve_play_difficulty(Some(0));
                    }
                }
            }
            SelectEvent::Lobby(i) if self.private_play.is_none() && !self.busy => {
                if self.is_row_rotw_locked(i) {
                    self.refuse_rotw();
                    return;
                }
                if let Some(name) = self.name(i) {
                    self.chosen = Some(i);
                    self.send(Cmd::ChooseCharacter(name));
                }
            }
            SelectEvent::Play(_) | SelectEvent::EnterPlay(_) | SelectEvent::Lobby(_) => {}
            SelectEvent::Create => {
                if tcpip && crate::ruleset::d2r() {
                    let _ = self.refresh_warlocks();
                } else if !self.busy && self.private_play.is_none() {
                    self.open_create_screen(crate::ruleset::native_realm());
                }
            }
            SelectEvent::Delete(i) if !self.busy && self.private_play.is_none() && !self.warlock.waiting() => {
                if let Some(name) = self.name(i) {
                    if tcpip {
                        self.invalidate_warlock();
                    }
                    self.send(Cmd::DeleteCharacter(name));
                }
            }
            SelectEvent::Delete(_) => {}
            SelectEvent::Convert(i) if !self.busy && self.private_play.is_none() && !self.warlock.waiting() => {
                if self.is_row_rotw_locked(i)
                    || (!crate::ruleset::rotw_available()
                        && ((tcpip
                            && crate::ruleset::d2r()
                            && self.offline_rows.get(i).is_some_and(|r| r.expansion))
                            || (!tcpip
                                && crate::ruleset::native_realm()
                                && self.rows.get(i).is_some_and(|(r, _)| r.expansion))))
                {
                    self.refuse_rotw();
                    return;
                }
                if let Some(name) = self.name(i) {
                    if tcpip {
                        self.invalidate_warlock();
                    }
                    self.send(Cmd::ConvertCharacter(name));
                }
            }
            SelectEvent::Convert(_) => {}
            SelectEvent::Exit | SelectEvent::ExitGame => self.exit = true,
            SelectEvent::Options | SelectEvent::Cinematics | SelectEvent::Credits => self.host_events.push(e),
        }
    }

    /// The join panel's answer.
    fn on_tcpip_join(&mut self, e: JoinEvent) {
        let Some((panel, character)) = self.tcpip_join.as_mut() else { return };
        match e {
            JoinEvent::Join(text) => match tcpip::parse_address(&text) {
                Err(error) => panel.state = JoinState::Failed(error.message()),
                Ok(_) if self.busy || self.private_play.is_some() => {}
                Ok(_) => {
                    panel.state = JoinState::Wait;
                    let character = character.clone();
                    self.tcpip_address = text.clone();
                    self.private_play = Some(PrivatePlay::Starting(character.clone()));
                    self.send(Cmd::JoinTcpip { character, address: text });
                }
            },
            JoinEvent::Cancel => self.tcpip_join = None,
            JoinEvent::Dismissed => {}
        }
    }

    fn open_create_screen(&mut self, native_realm: bool) {
        let tcpip = self.select.tcpip.is_some();
        let class_labels = self.create.class_labels;
        let rotw_enabled = !tcpip && native_realm && crate::ruleset::rotw_available();
        let classic_enabled = crate::ruleset::classic_creatable();
        let version = if rotw_enabled { 2 } else { 1 };
        self.create = CharacterCreate {
            offline: tcpip,
            class_labels,
            rotw_enabled,
            classic_enabled,
            version,
            ..CharacterCreate::default()
        };
        self.screen = Screen::Create;
        self.sync_diag_screen();
    }

    fn sync_create_rotw(&mut self, native_realm: bool, rotw: bool) {
        self.create.rotw_enabled = self.select.tcpip.is_none() && native_realm && rotw;
        self.create.classic_enabled = crate::ruleset::classic_creatable();
        self.create.clamp_version_and_class();
        if !rotw && self.create.class == Some(7) {
            self.create.class = None;
        }
    }

    pub fn on_create(&mut self, e: CreateEvent) {
        if self.warlock.open() || (self.select.tcpip.is_some() && crate::ruleset::d2r()) { return; }
        match e {
            CreateEvent::Back => {
                self.screen = Screen::Select;
                self.sync_diag_screen();
            }
            CreateEvent::Create(mut c) => {
                if !crate::ruleset::classic_creatable() && !c.expansion {
                    self.create.classic_enabled = false;
                    self.create.clamp_version_and_class();
                    self.notice = Some(Modal::message(crate::ruleset::EDITION_NOT_CREATABLE));
                    return;
                }
                if !crate::ruleset::rotw_available() && (c.rotw || c.class == 7) {
                    if c.class == 7 {
                        self.create.class = None;
                    }
                    if self.create.version >= 2 {
                        self.create.version = 1;
                    }
                    self.refuse_rotw();
                    return;
                }
                if self.select.tcpip.is_some() {
                    c.ladder = false;
                } else if matches!(c.class, 5 | 6) {
                    // Keep direct realm events consistent with the creator and the MCP failure subject.
                    c.expansion = true;
                }
                self.pending_created_name = Some(c.name.clone());
                self.send(Cmd::CreateCharacter(c));
            }
        }
    }

    pub fn on_lobby(&mut self, e: LobbyEvent) {
        if self.return_fence.returning() { return; }
        match e {
            LobbyEvent::Exit => {
                self.clear_realm_zones();
                self.send(Cmd::BackToCharacters);
            }
            LobbyEvent::Refresh => self.send(Cmd::ListGames),
            LobbyEvent::Details(name) => {
                self.details = None;
                self.send(Cmd::GameDetails(name));
            }
            LobbyEvent::Create(g) => {
                if self.stage_entry_blocked || self.block_unconfirmed_creation() { return; }
                let cmd = if self.realm_zones.bound() {
                    let Some(character) = self.chosen.and_then(|i| self.name(i)) else { return };
                    let Some((_, max)) = self.play_character(&character) else { return };
                    if !play_difficulty::eligible(g.difficulty, max) { return; }
                    let Some(terror_zones) = self.realm_choice(&character, g.difficulty) else { return };
                    Cmd::CreateGameZones { character, game: g, terror_zones }
                } else {
                    Cmd::CreateGame(g)
                };
                self.commit_region_on_create(true);
                self.send(cmd);
            }
            LobbyEvent::Join { name, password } => {
                if self.stage_entry_blocked { return; }
                let timing = entry_timing::commit(entry_timing::Route::NamedJoin);
                self.send(Cmd::JoinGame { name, password, timing });
            }
            LobbyEvent::Chat(text) => self.send(Cmd::Chat(text)),
            LobbyEvent::JoinChannel(name) => self.send(Cmd::JoinChannel(name)),
            LobbyEvent::Friends => self.send(Cmd::Friends),
            LobbyEvent::AddFriend(account) => self.send(Cmd::AddFriend(account)),
            LobbyEvent::RemoveFriend(account) => self.send(Cmd::RemoveFriend(account)),
            LobbyEvent::Ladder { ladder, start } => {
                if start == 0 {
                    // a fresh read of this ladder
                    self.ladder_choice = None;
                    self.ladder_complete = false;
                }
                self.send(Cmd::Ladder { ladder, start })
            }
            e @ (LobbyEvent::Note(_) | LobbyEvent::Rank { .. } | LobbyEvent::Filter { .. } | LobbyEvent::Commands(_)) => lobby_state::on_lobby(self, e),
        }
    }

    /// One frame of the current screen; `keys` are this frame's text keys.
    pub fn draw(&mut self, ui: &mut Ui<'_>, l: &Layouts, keys: &[TextKey]) {
        self.now += f64::from(ui.input.dt);
        if login::draw(self, ui, keys) {
            self.sync_diag_screen();
            return; // The sign-in screen
        }
        let notice = self.notice.is_some() || self.queue.is_some() || self.join_wait.is_some() || matches!(self.screen, Screen::Connecting | Screen::Closed);
        let picking = matches!(self.private_play, Some(PrivatePlay::Picking(_)));
        let covered = notice || picking || self.return_fence.returning() || self.tcpip_join.is_some(); // The join panel
        let screen_keys: &[TextKey] = if covered { &[] } else { keys };
        // Select owns the opening frame's keys. Only an already open picker can accept a shortcut.
        let difficulty_keys: &[TextKey] = if picking { keys } else { &[] };
        let busy = self.busy;
        let right_click = self.lobby_ext.right_click.take();
        ui.with_pointer_blocked(covered, |ui| match self.screen {
            Screen::Connecting | Screen::Closed => {}
            Screen::Select => {
                let rows: Vec<CharacterRow> = match self.select.roster() {
                    RosterTab::Online => self.rows.iter().map(|(row, _)| row.clone()).collect(),
                    RosterTab::Offline => self.offline_rows.clone(),
                };
                let locked: Vec<bool> = (0..rows.len()).map(|i| self.is_row_rotw_locked(i)).collect();
                let prev_unlocked = self
                    .select
                    .selected
                    .filter(|&i| !locked.get(i).copied().unwrap_or(false));
                if self.select.selected.is_none_or(|i| locked.get(i) == Some(&true)) {
                    if let Some(first) = self.first_unlocked_row(rows.len()) {
                        self.select.selected = Some(first);
                    }
                }
                let modal = self.select.modal_open();
                let ev = self.select.draw(ui, l, &rows, busy, screen_keys);
                if !modal {
                    self.draw_locked_rotw_overlay(ui, l, &locked);
                }
                // Keep locked RotW rows non-selectable by mouse click or keyboard navigation.
                if let Some(SelectEvent::Select(i)) = ev
                    && locked.get(i) == Some(&true)
                {
                    let nav_down = screen_keys.contains(&TextKey::Down) || screen_keys.contains(&TextKey::Home);
                    let nav_up = screen_keys.contains(&TextKey::Up) || screen_keys.contains(&TextKey::End);
                    if nav_down {
                        self.select.selected = (i + 1..rows.len())
                            .find(|&k| !locked[k])
                            .or(prev_unlocked)
                            .or_else(|| self.first_unlocked_row(rows.len()));
                    } else if nav_up {
                        self.select.selected = (0..i)
                            .rev()
                            .find(|&k| !locked[k])
                            .or(prev_unlocked)
                            .or_else(|| self.first_unlocked_row(rows.len()));
                    } else {
                        self.select.selected = prev_unlocked.or_else(|| self.first_unlocked_row(rows.len()));
                        self.refuse_rotw();
                    }
                } else {
                    if self.select.selected.is_some_and(|i| locked.get(i) == Some(&true))
                        && let Some(fallback) = prev_unlocked.or_else(|| self.first_unlocked_row(rows.len()))
                    {
                        self.select.selected = Some(fallback);
                    }
                    if let Some(e) = ev {
                        self.on_select(e);
                    } else if !modal {
                        self.draw_warlock_entry(ui, l);
                    }
                }
            }
            Screen::Create if self.warlock.open() => {
                self.draw_warlock_form(ui, l, screen_keys);
            }
            Screen::Create => {
                let rotw = crate::ruleset::rotw_available();
                self.sync_create_rotw(crate::ruleset::native_realm(), rotw);
                let prev_class = self.create.class;
                let prev_sounds = ui.sounds.len();
                let ev = self.create.draw(ui, l, busy, screen_keys);
                if !rotw {
                    if self.create.class == Some(7) {
                        self.create.class = prev_class;
                        ui.sounds.truncate(prev_sounds);
                        self.create.validation_error = Some(crate::ruleset::ROTW_UNAVAILABLE.to_owned());
                    }
                    if let Some(warlock) = l.create.get("Warlock") {
                        let r = d2r_ui::frontend::tree::rect(ui, warlock, [0., 0.]);
                        ui.fill(r, [0.04, 0.03, 0.03, 0.55]);
                    }
                }
                if let Some(e) = ev {
                    self.on_create(e);
                }
            }
            Screen::InGame if self.private_play.is_some() => {}
            Screen::Lobby | Screen::InGame => {
                let Some((character, max_difficulty)) = self.chosen.and_then(|i| self.rows.get(i)).cloned() else { return };
                let in_game = self.screen == Screen::InGame;
                let chat = ChatView { lines: &self.chat, channel: &self.channel, channels: &self.channels, users: &self.users };
                let friends = FriendsView { me: &self.account, friends: &self.friends, recent: &[] }; // Recent
                let ladder = LadderView { ladder: self.ladder_choice, entries: &self.ladder, complete: self.ladder_complete, me: &character.name };
                let frame = LobbyFrame { character: &character, games: &self.games, details: self.details.as_ref(), max_difficulty, busy: busy || in_game, chat, friends, ladder, members: &self.lobby_ext.members, right_click }; // Members, right_click
                let prev_lobby_region = self.lobby.selected_region;
                let e = self.lobby.draw_with_zone_choice(ui, l, &frame, if in_game { &[] } else { screen_keys }, None);
                if !in_game {
                    self.sync_region_change_from_dropdown(true, prev_lobby_region);
                }
                if let Some(e) = e.filter(|_| !in_game) {
                    self.on_lobby(e);
                }
            }
        });
        if self.screen == Screen::Lobby && self.lobby.tab == TAB_JOIN && !self.busy && self.now - self.refreshed >= REFRESH_S {
            self.refreshed = self.now;
            self.outbox.push(Cmd::ListGames);
        }
        let enter = keys.contains(&TextKey::Enter);
        let escape = keys.contains(&TextKey::Escape);
        let play_region_id = d2r_ui::ui::id(&["frontend/play-difficulty", "RegionDropdown"]);
        if let Some(choice) = &self.stage_choice {
            if escape || notice || self.stage_choice_for(choice.difficulty).as_ref() != Some(choice) {
                self.cancel_stage_choice();
            } else {
                self.choice_frame_ready = !self.stage_entry_blocked;
                // Don't borrow the worker's join_wait or expose its cancellation commands.
                let _ = waiting::draw_join(ui, &l.join_modal, JoinModal::Wait, false);
            }
        } else if !notice && let Some(PrivatePlay::Picking(name)) = &self.private_play {
            let show_regions = self.show_play_regions();
            let region_dropdown_open = show_regions && ui.st.open_dropdown == Some(play_region_id);
            if escape && region_dropdown_open {
                ui.st.open_dropdown = None;
            }
            let play = self.play_character(name).map(|(_, max)| max);
            let eligible = self.play_zone_mask(name);
            match play {
                Some(max) if !escape || region_dropdown_open => {
                    let dropdown_open_before = show_regions && ui.st.open_dropdown == Some(play_region_id);
                    let prev_play_region = self.play_difficulty.selected_region;
                    let clicked = if show_regions {
                        play_difficulty::draw_with_regions(ui, &l.play_difficulty, max, &mut self.play_difficulty)
                            .map(|choice| choice.difficulty)
                    } else {
                        play_difficulty::draw(ui, &l.play_difficulty, max)
                    };
                    if show_regions {
                        self.sync_region_change_from_dropdown(false, prev_play_region);
                    }
                    if let Some(eligible) = eligible {
                        terror_choice::draw(ui, l, eligible, &mut self.terror_zones, show_regions);
                    }
                    let dropdown_open_after = show_regions && ui.st.open_dropdown == Some(play_region_id);
                    let chosen = clicked.or_else(|| {
                        if region_dropdown_open || dropdown_open_before || dropdown_open_after {
                            None
                        } else {
                            play_difficulty::key_choice(difficulty_keys, max)
                        }
                    });
                    if let Some(difficulty) = chosen {
                        if ui.st.open_dropdown == Some(play_region_id) {
                            ui.st.open_dropdown = None;
                        }
                        self.resolve_play_difficulty(Some(difficulty));
                    }
                }
                _ => {
                    if ui.st.open_dropdown == Some(play_region_id) {
                        ui.st.open_dropdown = None;
                    }
                    self.resolve_play_difficulty(None);
                }
            }
        }
        // The TCP/IP join panel
        if !notice || self.tcpip_join.as_ref().is_some_and(|(p, _)| p.state == JoinState::Wait) {
            if let Some(e) = self.tcpip_join.as_mut().and_then(|(panel, _)| panel.draw(ui, l, if notice { &[] } else { keys })) {
                self.on_tcpip_join(e);
            }
        }
        if let Some((since, position)) = self.queue.filter(|_| self.notice.is_none()) {
            if waiting::draw_queue(ui, &l.queue, (self.now - since).max(0.) as u32, position, escape) {
                self.outbox.push(Cmd::CancelCreate);
            }
        }
        if let Some(state) = self.join_wait.filter(|_| self.notice.is_none()) {
            if let Some(text) = tcpip::host_status(self, state) {
                tcpip::draw_host_status(ui, &l.confirm, text);
            } else if waiting::draw_join(ui, &l.join_modal, state, enter || escape) {
                self.join_wait = None;
            }
        }
        // The input that opened a notice must not dismiss it in the same frame.
        if !notice && self.notice.is_some() { return; }
        if let Some(m) = self.notice.as_mut() {
            if m.draw_with_centered_ok(ui, &l.confirm, enter, escape, crate::ruleset::d2r()).is_some() {
                self.notice = None;
            }
        } else if self.screen == Screen::Connecting {
            let mut m = Modal::new(self.status.clone(), "@strCancel", None);
            if m.draw(ui, &l.confirm, false, escape).is_some() {
                self.exit = true;
            }
        }
        self.sync_diag_screen();
    }
}

pub(super) struct Options {
    server: String,
    credentials_stdin: bool,
    check: Option<PathBuf>,
    /// with --check only: create the (disposable) account first
    create_account: bool,
    /// With --check, the piped account goes through the sign-in screen (create, then log in)
    login_screen: bool,
    /// With --check, the refusal pass with this many characters on the account
    refusals: Option<usize>,
    /// --server was given (without it and without --check the window opens the TCP/IP game)
    server_given: bool,
    /// Enforce e-mail registration on the BindEmail prompt (`--require-email`)
    require_email: bool,
    /// Optional validated `https://` account registration page (`--registration-url`)
    registration_url: Option<String>,
    /// The local game server's flags
    tcpip: tcpip::Flags,
}

impl Options {
    /// The TCP/IP game: no --server, no --check and no piped sign-in.
    pub(super) fn tcpip_game(&self) -> bool {
        !self.server_given && self.check.is_none() && !self.credentials_stdin
    }

    pub(super) fn server(&self) -> &str {
        &self.server
    }
}

pub(super) fn classic_realm_options(args: &[String]) -> Result<Options, String> {
    options(args)
}

fn options(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        server: DEFAULT_SERVER.into(),
        credentials_stdin: false,
        check: None,
        create_account: false,
        login_screen: false,
        refusals: None,
        server_given: false,
        require_email: false,
        registration_url: None,
        tcpip: Default::default(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--server" => {
                o.server = it.next().ok_or("--server needs a host")?.clone();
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
                let raw = it.next().ok_or("--registration-url needs an https:// URL.")?;
                o.registration_url = Some(crate::open_url::validate_https_url(raw)?);
            }
            "--credentials-stdin" => o.credentials_stdin = true,
            "--check" => o.check = Some(it.next().ok_or("--check needs a directory")?.into()),
            "--create-account" => o.create_account = true,
            "--login-screen" => o.login_screen = true,
            "--refusals" => o.refusals = Some(it.next().and_then(|n| n.parse().ok()).ok_or("--refusals needs a character count")?),
            other => match o.tcpip.take(other, &mut it) {
                Some(taken) => taken?, // The local game server's flags
                None => return Err(USAGE.into()),
            },
        }
    }
    if o.tcpip_game() && (o.require_email || o.registration_url.is_some()) {
        return Err("--require-email and --registration-url require --server HOST.".into());
    }
    // The window signs in on its own screen; the pipe is for --check only
    // (or --test-drivers automated D2R_REALM_LOOP runs).
    #[cfg(d2r_world_host)]
    let allow_loop_stdin = realm_loop::enabled();
    #[cfg(not(d2r_world_host))]
    let allow_loop_stdin = false;
    let piped = o.check.is_some() == o.credentials_stdin || (allow_loop_stdin && o.credentials_stdin);
    if !piped || (o.create_account && (o.check.is_none() || o.login_screen)) || (o.login_screen && o.check.is_none()) || (o.refusals.is_some() && o.check.is_none()) {
        return Err(USAGE.into());
    }
    Ok(o)
}

/// Never send a gateway extension to an implicit address or a local TCP/IP game.
pub(super) fn rust_gateway_options(args: &[String]) -> Result<Options, String> {
    let o = options(args)?;
    if !o.server_given || o.server.trim().is_empty() || o.server.trim_start().starts_with('-')
        || args.iter().filter(|a| a.as_str() == "--server").count() != 1
    {
        return Err("--rust-gateway requires exactly one explicit --server HOST".into());
    }
    if o.tcpip != tcpip::Flags::default() {
        return Err("--rust-gateway cannot use local TCP/IP host options".into());
    }
    Ok(o)
}

/// The check driver launches a classic ticket child and cannot carry the native profile.
pub(super) fn native_realm_options(args: &[String]) -> Result<Options, String> {
    let o = rust_gateway_options(args)?;
    if o.check.is_some() || o.credentials_stdin {
        return Err("The 3.4 private realm requires interactive sign-in without --check or --credentials-stdin".into());
    }
    if !cfg!(d2r_world_host) {
        return Err("The 3.4 private realm requires the Windows world client".into());
    }
    Ok(o)
}

/// Preflight the same options we will use to open the window, before any client setup.
pub(super) fn d2r_options(args: &[String]) -> Result<Options, String> {
    if args.iter().any(|a| matches!(a.as_str(), "--server" | "--credentials-stdin" | "--check" | "--require-email" | "--registration-url")) {
        return Err("--d2r alone requires offline TCP/IP. For a 3.4 private realm also specify --rust-gateway and --server HOST".into());
    }
    let mut o = options(args)?;
    if o.tcpip.config().data != "d2r" || args.windows(2).any(|w| w[0] == "--server-data" && w[1] == "legacy") {
        return Err("--d2r requires --server-data d2r (check D2R_TCPIP_SERVER_DATA)".into());
    }
    // Off Windows there is no installed-game folder to default to: fail before any setup, not at the first spawn.
    #[cfg(not(windows))]
    if o.tcpip.config().data_dir.as_os_str().is_empty() {
        return Err(tcpip::NO_DATA_DIR.into());
    }
    // Keep the validated source even if the environment changes during setup.
    o.tcpip.data = Some("d2r".into());
    if !cfg!(d2r_world_host) {
        return Err("--d2r requires the Windows world client for offline TCP/IP".into());
    }
    Ok(o)
}

/// Removes the launcher's secrets ([`LAUNCHER_ENV`]) from a started game process's environment.
fn without_launcher_env(command: &mut Command) -> &mut Command {
    for name in LAUNCHER_ENV {
        command.env_remove(name);
    }
    command
}

/// Account and password, one line each; the pipe is then closed by the launcher.
fn read_credentials() -> Result<(String, String), String> {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut line = |what: &str| -> Result<String, String> {
        let l = lines.next().ok_or_else(|| format!("no {what} on stdin"))?.map_err(|e| e.to_string())?;
        Ok(l.trim_end_matches(['\r', '\n']).to_string())
    };
    let account = line("account")?;
    let password = line("password")?;
    if account.is_empty() {
        return Err("empty account on stdin".into());
    }
    Ok((account, password))
}

/// derive/reuse the host's classic 1.14d `itemstatcost.txt` for integrated
/// `d2r-client realm` sessions (matching `d2r-realm launch`) so `ServerColumns` decodes 1.14d
/// item stat bitstreams and state lists with the server's widths. Explicit `D2R_CLASSIC_ITEMSTATCOST` always takes
/// priority. statecols: no opt-out; without this path `ServerColumns::from_env` derives the table itself and
/// never falls back to the D2R 3.3 widths.
fn prepare_classic_itemstatcost() {
    let outcome = d2_tables::classic114::prepare();
    eprintln!("d2r-client realm: {}", outcome.line());
    if let d2_tables::classic114::Outcome::Set { path, .. } = outcome {
        crate::server_stats::ServerColumns::set_realm_default(path);
    }
}

pub fn run(args: &[String]) -> Result<bool, Box<dyn std::error::Error>> {
    if args.iter().any(|a| a == "--help") {
        println!("{USAGE}");
        return Ok(false);
    }
    open(options(args)?)
}

/// The QUIC defaults of the active realm preset, only for the realm it names (never another `--server`'s).
pub(crate) fn preset_quic_defaults(server: Option<&str>) -> Result<Option<crate::realm_proof::QuicPresetDefaults>, String> {
    quic_defaults_for(online_preset::active_preset(), server)
}

fn quic_defaults_for(preset: Option<&online_preset::RealmPreset>, server: Option<&str>) -> Result<Option<crate::realm_proof::QuicPresetDefaults>, String> {
    let (Some(p), Some(server)) = (preset, server) else { return Ok(None) };
    if !crate::realm_proof::same_realm(&p.server(), server) {
        return Ok(None);
    }
    crate::realm_proof::QuicPresetDefaults::new(p.quic_only, p.ca_cert.clone(), &p.spki_pins).map(Some)
}

pub(super) fn open(o: Options) -> Result<bool, Box<dyn std::error::Error>> {
    if crate::ruleset::d2r() {
        if crate::ruleset::native_realm() {
            if !o.server_given || o.check.is_some() || o.credentials_stdin || o.tcpip != tcpip::Flags::default() {
                return Err("The 3.4 private realm requires an explicit online server and interactive sign-in".into());
            }
        } else if !o.tcpip_game() || o.tcpip.data.as_deref() != Some("d2r") {
            return Err("--d2r requires offline TCP/IP with D2R data".into());
        }
    } else {
        prepare_classic_itemstatcost();
    }
    if !o.tcpip_game() {
        let preset_defaults = preset_quic_defaults(Some(&o.server))?;
        crate::realm_proof::activate_online_quic_with_preset(Some(&o.server), preset_defaults.as_ref())?;
    }
    #[cfg(d2r_world_host)]
    let witness = if o.check.is_none() { native_lifecycle::Trace::open()? } else { None };
    crate::play::open_assets()?;
    crate::ruleset::bind_installed_profile()?;
    // The pipe only with --credentials-stdin; else the sign-in screen asks
    let creds = if o.credentials_stdin { Some(read_credentials()?) } else { None };
    // No classic game files and no CD keys; d2-bnet answers the PvPGN 1.14d version check itself
    let classic = ClassicAuth::default();
    let check_dir = o.check.clone();
    // the options window edits the user's settings (the game client's store) except under `--check`
    // The same store every attached game uses (`npc_talk::settings_store`), so neither saves a stale copy
    let store = check_dir.is_none().then(crate::item_sounds::npc_talk::settings_store);
    let mut overlay = Overlay::new(login_brand::wrap_files(Box::new(GameReader::new()?)), store)?;
    login_brand::finalize(&mut overlay.assets);
    overlay.assets.set_large_font(false);
    // the game client's restriction (presentation window): the options window offers only what the client applies
    overlay.options.restrict_to_npc_speech();
    crate::presentation::window::load_keys(None, false); // The Controls page shows conflicts with them
    crate::ui::menu::configure_realm(&mut overlay); // Every page with the client's notes
    let layouts = Layouts::load(&overlay.assets)?;
    let friend_auth = (o.server.clone(), classic.clone());
    // Without --server the TCP/IP game: its own worker, character select at once, no sign-in
    let tcpip_game = o.tcpip_game();
    let server = if tcpip_game { "TCP/IP".to_string() } else { o.server };
    let gateway_ctx = if tcpip_game { "tcpip".to_owned() } else { diag::redact_text(&server) };
    diag::update_context(|ctx| {
        ctx.gateway = gateway_ctx;
        if tcpip_game {
            ctx.region.clear();
        }
    });
    update_realm_net_header();
    let mut diag_logs = crate::ui::live::DiagLogSync::default();
    if check_dir.is_none() {
        diag_logs.sync_shared(&overlay.options.store);
    }
    let login_policy = login::LoginPolicy {
        require_email: o.require_email,
        registration_url: o.registration_url,
    };
    let (worker, login) = if tcpip_game {
        (Worker::tcpip(o.tcpip.config(), worker::TcpipSaves::Nearby), None)
    } else {
        login::start_with_policy(&overlay.assets, &server, creds, o.create_account, classic, o.login_screen, login_policy.clone())?
    };
    let mut front = if tcpip_game {
        let mut front = Frontend::tcpip_from_settings(&overlay.options.store);
        if crate::ruleset::d2r() {
            front.warlock = warlock_dialog::State::bound(crate::ruleset::d2r_profile());
            front.sync_tcpip_buttons();
        }
        if let Some(tcpip) = front.select.tcpip.as_mut() {
            tcpip.online = online_preset::current().is_some(); // A refusing preset enables the tab too, so the click can explain
        }
        front
    } else {
        let mut front = Frontend { login, ..Frontend::default() };
        let allow_save = check_dir.is_none()
            || std::env::var_os(d2r_ui::options::store::file::DIR_ENV).is_some_and(|d| !d.is_empty());
        if allow_save && let Some(dir) = d2r_ui::options::store::file::settings_dir() {
            front.bind_region_store(dir, &server);
        }
        front
    };
    front.sync_diag_screen();
    if let Some(dir) = check_dir {
        return check(&dir, overlay, &layouts, worker, friend_auth, front.login, o.refusals).map(|()| false);
    }
    let (ui_tx, ui_rx) = crate::ui_sounds::channel();
    let sounds = Some(crate::item_sounds::ItemSounds::open());
    let event_loop = EventLoop::<Wake>::with_user_event().build()?;
    event_loop.set_control_flow(ControlFlow::Poll);
    let mut app = App { selecting: false, intro: crate::ui::intro::start_intro(&overlay.options.store), server, login_policy, worker, overlay, layouts, front, gfx: None, input: Pointer::default(), keys: Vec::new(), shift: false, last: Instant::now(), next_frame: None, error: None, ui_tx, ui_rx, sounds, character_scene_audio: Default::default(), class_select_audio: Default::default(), cinema: Default::default(), diag_logs,
        #[cfg(d2r_world_host)]
        stage: stage::StageState::new(),
        #[cfg(d2r_world_host)]
        stage_resize: None,
        #[cfg(d2r_world_host)]
        render_lease: None,
        #[cfg(d2r_world_host)]
        gateway_stage_window: None,
        #[cfg(d2r_world_host)]
        stage_lease_started: false,
        #[cfg(d2r_world_host)]
        embedded: None,
        #[cfg(d2r_world_host)]
        witness,
        #[cfg(d2r_world_host)]
        proxy: event_loop.create_proxy(),
        #[cfg(d2r_world_host)]
        realm_loop: if crate::ruleset::d2r() { None } else { realm_loop::RealmLoop::from_env() },
        // tcpip-mp 1212: only for a `--test-drivers` launch of the TCP/IP game
        tcpip_auto: (tcpip_game && crate::play::REALM_TEST_DRIVERS.load(std::sync::atomic::Ordering::Relaxed))
            .then(tcpip_auto::TcpipAuto::from_env).flatten(),
        star_prompt: crate::star_prompt::ClientExitPrompt::default(),
        #[cfg(not(d2r_world_host))]
        child: None,
    };
    #[cfg(d2r_world_host)]
    crate::diag::async_output::start();
    let event_result = event_loop.run_app(&mut app);
    app.cinema.leave_roster();
    app.retire_character_audio();
    #[cfg(d2r_world_host)]
    let embedded_fatal = app.embedded.as_ref().is_some_and(embedded::Embedded::has_fatal);
    #[cfg(not(d2r_world_host))]
    let embedded_fatal = false;
    #[cfg(d2r_world_host)]
    drop(app.embedded.take());
    #[cfg(d2r_world_host)]
    app.drop_surface_for_exit();
    #[cfg(d2r_world_host)]
    app.stage.close();
    event_result?;
    #[cfg(d2r_world_host)]
    if let Some(trace) = app.witness.as_mut()
        && app.error.is_none()
        && matches!(trace.closing, Some(native_lifecycle::Closing::Complete))
        && app.worker.join_for_witness()
    {
        trace.app_exit();
    }
    #[cfg(not(d2r_world_host))]
    if let Some(mut c) = app.child.take() {
        let status = c.child.wait();
        c.join_reader();
        if matches!(status, Ok(s) if s.success()) && (c.completed || c.just_completed()) {
            app.record_game_completed();
        }
    }
    if let Some(e) = app.error.take() {
        return Err(e.into());
    }
    let allowed = !embedded_fatal && app.star_prompt_allowed();
    let prompt_on_exit = app.star_prompt.should_prompt_on_exit(allowed) && app.worker.join_cleanly();
    Ok(prompt_on_exit)
}

/// The line `d2r-client play` prints once the D2GS logon succeeded (`main.rs`, after `Session::connect`).
#[cfg(not(d2r_world_host))]
const GAME_CONNECTED: &str = "D2GS LoadSuccess";

/// Control line printed by a realm-launched `d2r-client play` child when a presented game ends cleanly.
pub(crate) const GAME_COMPLETED: &str = "D2R_PLAY_COMPLETED";

/// A joined game's process: the C# launcher's command line, without the launcher's secrets. Its stdout is forwarded
/// line by line; the D2GS logon line marks the game as connected.
#[cfg(not(d2r_world_host))]
struct GameProcess {
    generation: GameGeneration,
    child: Child,
    connected_rx: std::sync::mpsc::Receiver<()>,
    connected: bool,
    completed_rx: std::sync::mpsc::Receiver<()>,
    completed: bool,
    reader: Option<std::thread::JoinHandle<()>>,
    link: crate::realm_link::RealmLink, // In-game chat and friends
}

#[cfg(not(d2r_world_host))]
impl GameProcess {
    fn spawn(game: JoinedGame) -> Result<Self, String> {
        if crate::ruleset::d2r() {
            return Err("--d2r cannot launch a separate realm ticket client".into());
        }
        let args = game.ticket.client_args(false).ok_or("no character chosen")?;
        let proof_args = crate::realm_proof::child_process_args();
        let quic_args = crate::realm_proof::quic_child_args(worker::take_quic_target(game.generation).as_ref());
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = without_launcher_env(&mut Command::new(exe))
            .args(&proof_args)
            .args(&quic_args)
            .args(&args)
            .stdout(Stdio::piped())
            .stdin(Stdio::piped()) // The game link (`crate::realm_link`)
            .env(crate::realm_link::ENV, "1")
            .spawn()
            .map_err(|e| format!("the game did not start: {e}"))?;
        if let Some(timing) = game.timing {
            timing.split_spawned();
        }
        let (tx, connected_rx) = std::sync::mpsc::channel();
        let (completed_tx, completed_rx) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().expect("piped");
        let (link_tx, link_rx) = std::sync::mpsc::channel();
        let link = crate::realm_link::RealmLink::new(child.stdin.take(), link_rx);
        let reader = std::thread::spawn(move || {
            use std::io::Write as _;
            let mut diagnostic = Some(std::io::stdout());
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if let Some(m) = crate::realm_link::ToRealm::decode(&line) { let _ = link_tx.send(m); continue; }
                if line == GAME_COMPLETED {
                    let _ = completed_tx.send(());
                    continue;
                }
                if line.starts_with(GAME_CONNECTED) {
                    let _ = tx.send(());
                }
                // Keep draining game stdout and decoding its control lines if the realm's
                // own diagnostic receiver has closed.
                if let Some(out) = diagnostic.as_mut()
                    && writeln!(out, "{line}").is_err()
                {
                    diagnostic = None;
                }
            }
        });
        {
            use std::io::Write as _;
            let _ = writeln!(std::io::stderr(), "d2r-client realm: gameplay process {} started (realm pid {})",
                child.id(), std::process::id());
        }
        Ok(Self {
            generation: game.generation,
            child,
            connected_rx,
            connected: false,
            completed_rx,
            completed: false,
            reader: Some(reader),
            link,
        })
    }

    /// True once, when the D2GS logon line arrives.
    fn just_connected(&mut self) -> bool {
        if !self.connected && self.connected_rx.try_recv().is_ok() {
            self.connected = true;
            return true;
        }
        false
    }

    /// True once, when the child reports a clean interactive game completion.
    fn just_completed(&mut self) -> bool {
        if !self.completed && self.completed_rx.try_recv().is_ok() {
            self.completed = true;
            return true;
        }
        false
    }

    fn join_reader(&mut self) {
        if let Some(handle) = self.reader.take() {
            let _ = handle.join();
        }
    }
}

impl Pointer {
    fn take_intro_skip(&mut self, keys: &mut Vec<TextKey>) -> bool {
        let skip = self.pressed || !keys.is_empty();
        keys.clear();
        self.cut_cinema_gesture();
        skip
    }
}

#[derive(Default)]
struct Pointer {
    cursor: [f32; 2],
    ignore_left_release: bool,
    down: bool,
    pressed: bool,
    released: bool,
    wheel: i32,
}

struct Gfx {
    // Drop the pass and its uploaded planes before the window's device handles.
    cinema_pass: Option<d2r_cinema::gpu::MoviePass>,
    window: Arc<Window>,
    window_state: crate::display::CachedWindowState,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: d2r_ui::gpu::Renderer,
    /// The current request succeeded. A failed replacement can destroy the old presentation.
    configured: bool,
    /// The surface cannot hand out textures (display asleep, a mode change); `surface`.
    loss: Option<crate::surface::SurfaceLoss>,
}

/// Switching stages can create a new surface while the loader is still submitting work.
/// If the initial `Surface::configure` fails, the surface stays unconfigured and
/// `get_current_texture` can panic. Retry through `surface` and skip frames until ready.
/// `D2R_SURFACE_READY=0`: one scoped startup attempt, with failure returned to the caller.
fn surface_ready_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| surface_ready_for(std::env::var("D2R_SURFACE_READY").ok().as_deref()))
}

fn surface_ready_for(v: Option<&str>) -> bool {
    v.map(str::trim) != Some("0")
}

/// The realm window is the checked window (leased app device) unless `D2R_CLIENT_CHECKED_WINDOW=0`.
/// The shipped `Play.cmd` sets the variable to 1, but `d2r-realm.exe` started directly did not, and that window
/// had no app lease: entering a game failed with `Unverified("retired Stage had no app lease")`.
/// `D2R_CLIENT_CHECKED_WINDOW=0`: the plain window, as an unset variable gave before.
#[cfg_attr(not(d2r_world_host), allow(dead_code))]
fn checked_window_for(v: Option<&str>) -> bool {
    v.map(str::trim) != Some("0")
}

/// pfcrash test driver only (`D2R_REALM_LOOP` runs): `D2R_SURFACE_FAULT=<n>` leaves the first `n` new
/// stage surfaces (`Gfx::with_stage`, the crash site) unconfigured, as the lost submit race did, so the unconfigured
/// path is exercised on demand.
#[cfg(d2r_world_host)]
fn surface_fault() -> bool {
    use std::sync::atomic::{AtomicU32, Ordering};
    static LEFT: std::sync::OnceLock<AtomicU32> = std::sync::OnceLock::new();
    let left = LEFT.get_or_init(|| {
        let n = realm_loop::enabled().then(|| std::env::var("D2R_SURFACE_FAULT").ok()?.trim().parse().ok()).flatten();
        AtomicU32::new(n.unwrap_or(0))
    });
    left.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_sub(1)).is_ok()
}
#[cfg(not(d2r_world_host))]
fn surface_fault() -> bool {
    false
}

/// Gameplay can change the internal render size without resizing the window.
#[cfg(d2r_world_host)]
fn stage_extent(surface: [u32; 2], native: bool, current: impl FnOnce() -> Option<[u32; 2]>) -> [u32; 2] {
    if native {
        current().filter(|size| !size.contains(&0)).unwrap_or(surface)
    } else {
        surface
    }
}

/// The first configuration of a new window surface (see [`surface_ready_on`]).
fn configure_new_surface(surface: &wgpu::Surface<'_>, device: &wgpu::Device, config: &wgpu::SurfaceConfiguration, stage: bool) -> Result<bool, String> {
    let retry = surface_ready_on() && crate::surface::recover_on();
    if stage && surface_fault() {
        let error = "test fault: the new window surface is left unconfigured (D2R_SURFACE_FAULT)";
        eprintln!("d2r-client realm pfcrash: {error}");
        return if retry { Ok(false) } else { Err(error.into()) };
    }
    if !retry {
        crate::surface::configure_once(surface, device, config)
            .map_err(|e| format!("realm surface configuration failed: {e}"))?;
        return Ok(true);
    }
    let ok = crate::surface::configure(surface, device, config);
    if !ok {
        eprintln!("d2r-client realm pfcrash: the new window surface is not configured yet; frames wait for it");
    }
    Ok(ok)
}

/// A successful configure permits acquisition, but only an actual image ends a loss episode.
fn replace_surface(
    configured: &mut bool,
    loss: &mut Option<crate::surface::SurfaceLoss>,
    now: Instant,
    recover: bool,
    configure: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    *configured = false;
    if loss.as_ref().is_some_and(|l| !l.due(now)) {
        return Ok(());
    }
    match configure() {
        Ok(()) => *configured = true,
        Err(e) if !recover => return Err(format!("realm surface reconfiguration failed: {e}")),
        Err(e) => {
            let loss = loss.get_or_insert_with(|| crate::surface::SurfaceLoss::new(now));
            if loss.first_time(&e) {
                eprintln!("d2r-client realm pfcrash: reconfiguration failed: {e} (retrying with backoff)");
            }
        }
    }
    if let Some(loss) = loss {
        loss.failed(now);
    }
    Ok(())
}

#[cfg(any(d2r_world_host, test))]
const MIN_STAGE_RENDER_EXTENT: [u32; 2] = [64, 64];

#[cfg(any(d2r_world_host, test))]
const STAGE_RESIZE_SETTLE: Duration = Duration::from_millis(250);

#[cfg(any(d2r_world_host, test))]
fn stage_render_extent(window: [u32; 2]) -> [u32; 2] {
    crate::presentation::window::runtime_render_extent(window).unwrap_or(MIN_STAGE_RENDER_EXTENT)
}

#[cfg(any(d2r_world_host, test))]
fn resolve_stage_open_extent(
    window: [u32; 2],
    established: Option<[u32; 2]>,
    rebase: impl FnOnce([u32; 2]) -> bool,
) -> [u32; 2] {
    let wanted = stage_render_extent(window);
    match established {
        Some(prev) if prev != wanted => {
            if rebase(wanted) { wanted } else { prev }
        }
        _ => wanted,
    }
}

#[cfg(any(d2r_world_host, test))]
fn stage_resize_ready(
    pending: &mut Option<Instant>,
    current_window: [u32; 2],
    open_extent: [u32; 2],
    resize_in_flight: bool,
    now: Instant,
) -> Option<[u32; 2]> {
    if let Some(at) = *pending {
        if now.saturating_duration_since(at) < STAGE_RESIZE_SETTLE {
            return None;
        }
        *pending = None;
    }
    let target = stage_render_extent(current_window);
    (target != open_extent || resize_in_flight).then_some(target)
}

fn stage_swapchain_extent(window: [u32; 2], max_dim: u32) -> [u32; 2] {
    let (w, h) = (window[0].max(1), window[1].max(1));
    if max_dim == 0 { [w, h] } else { [w.min(max_dim), h.min(max_dim)] }
}

impl Gfx {
    fn drawable(&self) -> bool {
        let size = self.window_state.inner_size();
        crate::surface::extent_valid(size.width, size.height)
    }

    /// The optional loading image also checks this, without initiating a retry.
    fn ready(&self) -> bool {
        self.configured && self.drawable()
    }

    fn reconfigure(&mut self) -> Result<(), String> {
        replace_surface(&mut self.configured, &mut self.loss, Instant::now(), crate::surface::recover_on(), || {
            crate::surface::configure_once(&self.surface, &self.device, &self.config)
        })
    }

    /// Open a standalone realm device when the window has no stage device to share.
    fn new(window: Arc<Window>) -> Result<Self, String> {
        let instance = wgpu::Instance::new(crate::presentation::ui_instance_descriptor());
        let surface = instance.create_surface(window.clone()).map_err(|e| format!("surface: {e}"))?;
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("graphics adapter: {e}"))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { label: Some("d2r-client realm"), ..Default::default() }))
            .map_err(|e| format!("graphics device: {e}"))?;
        Self::with_ui_surface(window, surface, &adapter, device, queue)
    }

    fn with_ui_surface(window: Arc<Window>, surface: wgpu::Surface<'static>, adapter: &wgpu::Adapter,
        device: wgpu::Device, queue: wgpu::Queue,
    ) -> Result<Self, String> {
        let window_state = crate::display::CachedWindowState::from_window(&window);
        let size = window_state.inner_size();
        let mut config = surface.get_default_config(adapter, size.width.max(1), size.height.max(1)).ok_or("the window surface does not support this adapter")?;
        let caps = surface.get_capabilities(adapter);
        if let Some(f) = [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Bgra8Unorm].into_iter().find(|f| caps.formats.contains(f)) {
            config.format = f;
        }
        #[cfg(d2r_world_host)]
        if realm_loop::enabled() && caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
            config.usage |= wgpu::TextureUsages::COPY_SRC;
        }
        config.present_mode = crate::display::initial_present_mode(true, &caps.present_modes);
        config.desired_maximum_frame_latency = crate::surface::frame_latency_for_window(&window, config.desired_maximum_frame_latency);
        let configured = configure_new_surface(&surface, &device, &config, false)?;
        let renderer = d2r_ui::gpu::Renderer::with_epoch(&device, &queue, config.format, crate::ui::hud::next_device_epoch()); // The window device epoch keys the UI texture cache
        Ok(Self { window, window_state, surface, device, queue, config, renderer, cinema_pass: None, configured, loss: None })
    }

    /// The window on the 3D stage's device (`stage`; native swapchain extent with `stage_fit` contain pass when needed).
    #[cfg(d2r_world_host)]
    fn with_stage(window: Arc<Window>, stage: &stage::StageState, extent: [u32; 2],
        lease: Option<&leased_open::Borrow>,
    ) -> Result<Self, String> {
        use d2r_render::display_hdr;
        let (instance, device, queue, presentation) = stage.gpu().ok_or("no open stage")?;
        let surface = instance.create_surface(window.clone()).map_err(|e| format!("stage surface: {e}"))?;
        let standalone_adapter = || pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .map_err(|e| format!("stage surface adapter: {e}"));
        let adapter = if let Some(lease) = lease {
            lease.device.check_health()?;
            if device != *lease.device.device() || queue != *lease.device.queue() {
                return Err("Stage did not use the authorized realm app device and queue".into());
            }
            lease.device.adapter().clone()
        } else {
            standalone_adapter()?
        };
        let (shown, drawn) = (adapter.get_info(), device.adapter_info());
        if shown.name != drawn.name || shown.backend != drawn.backend {
            return Err(format!("the surface adapter {} ({:?}) is not the stage device's {} ({:?})", shown.name, shown.backend, drawn.name, drawn.backend));
        }
        let caps = surface.get_capabilities(&adapter);
        let plan = display_hdr::host_present(&caps, None, presentation, extent);
        if let Some(refusal) = plan.refusal {
            return Err(format!("the stage frame cannot be shown on this surface: {refusal:?}"));
        }
        let swap_ext = stage_swapchain_extent(plan.extent, device.limits().max_texture_dimension_2d);
        let mut config = surface.get_default_config(&adapter, swap_ext[0], swap_ext[1]).ok_or("the window surface does not support the stage adapter")?;
        config.format = plan.choice.format;
        config.color_space = plan.choice.color_space;
        if plan.route == Some(display_hdr::PresentRoute::Copy) {
            config.usage |= wgpu::TextureUsages::COPY_DST;
        }
        if realm_loop::enabled() && caps.usages.contains(wgpu::TextureUsages::COPY_SRC) {
            config.usage |= wgpu::TextureUsages::COPY_SRC;
        }
        config.present_mode = crate::display::initial_present_mode(true, &caps.present_modes);
        config.desired_maximum_frame_latency = crate::surface::frame_latency_for_window(&window, config.desired_maximum_frame_latency);
        let configured = configure_new_surface(&surface, &device, &config, true)?;
        let window_state = crate::display::CachedWindowState::from_window(&window);
        let renderer = d2r_ui::gpu::Renderer::with_epoch(&device, &queue, config.format, crate::ui::hud::next_device_epoch()); // The window device epoch keys the UI texture cache
        Ok(Self { window, window_state, surface, device, queue, config, renderer, cinema_pass: None, configured, loss: None })
    }
}

struct App {
    server: String,
    login_policy: login::LoginPolicy,
    worker: Worker,
    overlay: Overlay,
    layouts: Layouts,
    front: Frontend,
    gfx: Option<Gfx>,
    input: Pointer,
    keys: Vec<TextKey>,
    shift: bool,
    last: Instant,
    next_frame: Option<Instant>,
    #[cfg(not(d2r_world_host))]
    child: Option<GameProcess>,
    #[cfg(d2r_world_host)]
    embedded: Option<embedded::Embedded>,
    #[cfg(d2r_world_host)]
    witness: Option<native_lifecycle::Trace>,
    #[cfg(d2r_world_host)]
    proxy: winit::event_loop::EventLoopProxy<Wake>,
    error: Option<String>,
    /// the installed layout sounds of each frame (`crate::ui_sounds`, off with `D2R_CLIENT_UI_SOUNDS=0`) played
    /// through the item sound player's 2D UI route
    ui_tx: crate::ui_sounds::UiSoundSender,
    ui_rx: crate::ui_sounds::UiSoundReceiver,
    sounds: Option<crate::item_sounds::ItemSounds>,
    character_scene_audio: crate::item_sounds::character_scene_audio::CharacterSceneAudio,
    class_select_audio: crate::item_sounds::character_scene_audio::ClassSelectAudio,
    cinema: cinema::Host,
    /// The start-up logo movie (`viewer.intro_video`, `ui::intro`)
    intro: crate::ui::intro::Movie,
    diag_logs: crate::ui::live::DiagLogSync,
    /// Character select was up on the last frame (its opening starts the loading picture's read).
    selecting: bool,
    /// the 3D stage under character select and create (world builds)
    #[cfg(d2r_world_host)]
    stage: stage::StageState,
    #[cfg(d2r_world_host)]
    stage_resize: Option<Instant>,
    #[cfg(d2r_world_host)]
    render_lease: Option<std::rc::Rc<std::cell::RefCell<leased_open::Lease>>>,
    #[cfg(d2r_world_host)]
    gateway_stage_window: Option<Arc<Window>>,
    #[cfg(d2r_world_host)]
    stage_lease_started: bool,
    #[cfg(d2r_world_host)]
    realm_loop: Option<realm_loop::RealmLoop>,
    /// tcpip-mp 1212: the unattended TCP/IP host / join (`D2R_TCPIP_AUTO`, test drivers only).
    tcpip_auto: Option<tcpip_auto::TcpipAuto>,
    star_prompt: crate::star_prompt::ClientExitPrompt,
}

impl App {
    pub(super) fn record_game_completed(&mut self) {
        self.star_prompt.record_game_completed();
    }

    fn star_prompt_allowed(&self) -> bool {
        #[cfg(d2r_world_host)]
        let platform_ok = self.witness.is_none()
            && self.realm_loop.is_none()
            && !realm_loop::enabled();
        #[cfg(not(d2r_world_host))]
        let platform_ok = true;

        !cfg!(test)
            && self.error.is_none()
            && platform_ok
            && self.tcpip_auto.is_none()
            && crate::star_prompt::allowed_by_env(
                crate::play::REALM_TEST_DRIVERS.load(std::sync::atomic::Ordering::Relaxed),
                |name| std::env::var_os(name).is_some(),
            )
    }
    #[cfg(d2r_world_host)]
    fn initial_surface(&mut self, window: Arc<Window>, checked_window: bool) -> Result<Gfx, String> {
        if !checked_window {
            return Gfx::new(window);
        }
        use d2r_render::world_host::app_device::try_negotiate;
        let (gpu, retained, surface) = try_negotiate(window.clone())?
            .ok_or("no compatible DX12 app device for the checked realm window")?;
        let gfx = Gfx::with_ui_surface(window, surface, gpu.adapter(), gpu.device().clone(), gpu.queue().clone())?;
        self.render_lease = Some(std::rc::Rc::new(std::cell::RefCell::new(device_lease::AppDevice::new(gpu, retained))));
        Ok(gfx)
    }

    #[cfg(d2r_world_host)]
    fn drop_surface_for_exit(&mut self) {
        self.cinema.leave_roster();
        if let Some(gfx) = self.gfx.take() {
            d2r_ui::gpu::retire_device(&gfx.device);
        }
    }

    #[cfg(d2r_world_host)]
    fn restore_checked_surface(&self, window: Arc<Window>) -> Result<Gfx, String> {
        let lease = self.render_lease.as_ref().ok_or("missing realm app device")?;
        let realm = lease.borrow().realm().map_err(str::to_string)?;
        let gpu = &realm.device;
        gpu.check_health()?;
        let surface = gpu.instance().create_surface(window.clone()).map_err(|e| format!("realm return surface: {e}"))?;
        Gfx::with_ui_surface(window, surface, gpu.adapter(), gpu.device().clone(), gpu.queue().clone())
    }

    #[cfg(d2r_world_host)]
    fn poll_witness_close(&mut self, event_loop: &ActiveEventLoop) -> bool {
        use native_lifecycle::Closing;
        let Some(closing) = self.witness.as_ref().and_then(|trace| trace.closing) else { return false };
        match closing {
            Closing::Awaiting { seq, deadline } => {
                if self.witness.as_ref().is_some_and(|trace| trace.close_acknowledged(seq)) {
                    self.retire_character_audio();
                    self.drop_surface_for_exit();
                    if self.stage.start_detach().is_ok() {
                        if let Some(trace) = self.witness.as_mut() { trace.closing = Some(Closing::Draining); }
                    } else {
                        self.error = Some("native lifecycle final stage retirement could not start".into());
                        event_loop.exit();
                    }
                } else if Instant::now() >= deadline {
                    self.error = Some("native lifecycle final census was not acknowledged".into());
                    event_loop.exit();
                }
            }
            Closing::Draining => match self.stage.poll_detach() {
                std::task::Poll::Ready(Ok(())) => {
                    if self.render_lease.is_some() && self.stage.take_live_close().is_err() {
                        self.error = Some("native lifecycle final live Stage receipt is missing".into());
                        event_loop.exit();
                        return true;
                    }
                    if let Some(trace) = self.witness.as_mut() { trace.closing = Some(Closing::Complete); }
                    event_loop.exit();
                }
                std::task::Poll::Ready(Err(_)) => {
                    self.error = Some("native lifecycle final stage retirement was unverified".into());
                    event_loop.exit();
                }
                std::task::Poll::Pending => {}
            },
            Closing::Complete => event_loop.exit(),
        }
        event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + FRAME));
        true
    }

    /// The installed stage list is fixed at open. During a gateway roster change, release
    /// the surface before draining the old scene. Keep this window and realm generation.
    #[cfg(d2r_world_host)]
    fn refresh_gateway_stage(&mut self) -> bool {
        if self.error.is_some() || !self.stage.gateway_update_needed(&self.front, crate::ruleset::rust_gateway()) {
            return false;
        }
        let Some(gfx) = self.gfx.take() else { return false };
        self.retire_character_audio();
        self.gateway_stage_window = Some(gfx.window.clone());
        d2r_ui::gpu::retire_device(&gfx.device);
        drop(gfx);
        self.clear_handoff_input();
        self.front.stage_entry(true, false);
        if let Err(error) = self.stage.start_gateway_refresh() {
            self.error = Some(format!("gateway stage retirement: {error:?}"));
        }
        true
    }

    /// Keep processing window close events while the renderer drains. The next ordinary
    /// stage_tick opens from the latest complete roster and prioritizes the selected act.
    #[cfg(d2r_world_host)]
    fn poll_gateway_stage(&mut self, event_loop: &ActiveEventLoop) -> bool {
        if self.gateway_stage_window.is_none() { return false; }
        if self.error.is_some() {
            event_loop.exit();
            return true;
        }
        match self.stage.poll_detach() {
            std::task::Poll::Pending => {
                event_loop.set_control_flow(ControlFlow::WaitUntil(Instant::now() + FRAME));
                return true;
            }
            std::task::Poll::Ready(Err(error)) => {
                self.error = Some(format!("gateway stage drain: {error:?}"));
                event_loop.exit();
                return true;
            }
            std::task::Poll::Ready(Ok(())) => {}
        }
        let window = self.gateway_stage_window.take().expect("pending gateway window");
        let restored = (|| -> Result<Gfx, String> {
            let realm = self.render_lease.as_ref().map(|lease| lease.borrow().realm()).transpose()?;
            self.stage.finish_gateway_refresh(realm.as_ref())?;
            if realm.is_some() { self.restore_checked_surface(window) } else { Gfx::new(window) }
        })();
        match restored {
            Ok(gfx) => {
                self.gfx = Some(gfx);
                self.stage_lease_started = false;
                false
            }
            Err(error) => {
                self.error = Some(format!("gateway stage restore: {error}"));
                event_loop.exit();
                true
            }
        }
    }

    /// Opens the 3D stage once the roster is known (character select shown) and moves the window onto
    /// its device when it is ready; a refused adoption keeps the window's own device.
    #[cfg(d2r_world_host)]
    fn stage_tick(&mut self) {
        let Some(g) = self.gfx.as_ref() else { return };
        let realm = match self.render_lease.as_ref().map(|lease| lease.borrow().realm()).transpose() {
            Ok(realm) => realm,
            Err(error) => { self.error = Some(error.into()); return; }
        };
        if matches!(self.front.screen, Screen::Select | Screen::Lobby) {
            let extent = stage_render_extent([g.config.width, g.config.height]);
            // Character select shows the selected character's act first (an idle stage only reads it).
            if self.front.screen == Screen::Select {
                self.stage.first_shown(self.front.select_stage_input().and_then(|(_, act)| act));
            }
            // Open with the worker's roster (local for TCP/IP). Keep all connected
            // realm acts even if the read-only Offline tab is active during the open.
            if let Some((lease, realm)) = self.render_lease.as_ref().zip(realm.as_ref()) {
                if !self.stage_lease_started {
                    self.stage_lease_started = true;
                    if let Err(error) = self.stage.want_leased(&self.front.looks, extent, &mut lease.borrow_mut(), realm) {
                        self.error = Some(error);
                        return;
                    }
                }
            } else {
                self.stage.want(&self.front.looks, extent);
            }
        }
        if self.stage.poll() {
            let Some(g) = self.gfx.take() else { return };
            let (window, extent) = (g.window.clone(), [g.config.width, g.config.height]);
            // the window's own swap chain and device go before the stage's surface is made for the same window
            drop(g);
            match Gfx::with_stage(window.clone(), &self.stage, extent, realm.as_ref()) {
                Ok(g) => {
                    eprintln!("d2r-client realm: the window presents the 3D stage ({:?}, {}x{})", g.config.format, g.config.width, g.config.height);
                    self.front.create.class_labels = false;
                    self.gfx = Some(g);
                }
                Err(e) => {
                    self.retire_character_audio();
                    self.stage.refuse(&e);
                    if realm.is_some() {
                        self.error = Some(e);
                        return;
                    }
                    match Gfx::new(window) {
                        Ok(g) => self.gfx = Some(g),
                        Err(e) => self.error = Some(e),
                    }
                }
            }
        }
        if let (Some(open_extent), Some(g)) = (self.stage.extent(), self.gfx.as_ref())
            && let Some(target) = stage_resize_ready(
                &mut self.stage_resize,
                [g.config.width, g.config.height],
                open_extent,
                self.stage.resize_pending(),
                Instant::now(),
            )
            && matches!(self.stage.resize_output(target), d2r_render::world_frame::ResizeOutput::Pending)
        {
            g.window.request_redraw();
        }
    }

    /// Ribbon actions are queued on release. The opener's input stays on the roster.
    fn host_event(&mut self, e: SelectEvent) {
        if self.cinema.screen.is_some() || self.overlay.screen != OverlayScreen::Closed {
            return;
        }
        match e {
            SelectEvent::Options => crate::ui::menu::open_options(&mut self.overlay), // The options layout (the cog shares the window)
            // The multiplayer toggle writes the setting; the cog opens the game settings (public, port)
            SelectEvent::SetPublic(public) => {
                self.front
                    .set_tcpip_public(&self.overlay.options.store, public);
            }
            SelectEvent::GameSettings => crate::ui::menu::open_online_game_settings(&mut self.overlay),
            SelectEvent::Roster(RosterTab::Online) if self.front.select.tcpip.is_some() => match online_preset::current() {
                Some(online_preset::PresetState::Refused(err)) => self.front.notice = Some(Modal::message(err.clone())),
                Some(online_preset::PresetState::Valid(preset)) => match online_handoff::prepare(preset) {
                    Ok(launch) => {
                        online_handoff::arm(launch);
                        self.front.exit = true;
                    }
                    Err(err) => self.front.notice = Some(Modal::message(err)),
                },
                None => {}
            },
            SelectEvent::Cinematics | SelectEvent::Credits if cinema::available(&self.front) && !self.intro.active() => {
                self.keys.clear();
                self.input.cut_cinema_gesture();
                self.front.lobby_ext.right_click = None;
                if let Err(error) = self.cinema.open(e, &self.overlay.assets) {
                    self.front.notice = Some(Modal::message(error));
                }
            }
            _ => {}
        }
    }

    fn retire_character_audio(&mut self) {
        if let Some(sounds) = &mut self.sounds {
            self.character_scene_audio.retire(sounds);
            self.class_select_audio.retire(sounds);
        }
    }

    fn retire_hidden_character_audio(&mut self) {
        if let Some(sounds) = &mut self.sounds {
            if self.front.screen != Screen::Select {
                self.character_scene_audio.retire(sounds);
            }
            if self.front.screen != Screen::Create {
                self.class_select_audio.retire(sounds);
            }
        }
    }

    fn dispatch_reply(&mut self, reply: Reply) {
        if self.overlay.screen == OverlayScreen::Closed && self.cinema.screen.is_none() {
            self.front.route_window_reply(reply, &mut self.keys, &mut self.input, self.intro.active());
            return;
        }
        self.front.reply(reply);
    }

    fn pump(&mut self) {
        if let Some(w) = login::take_worker(&mut self.front) {
            if self.overlay.screen == OverlayScreen::Closed && self.cinema.screen.is_none() {
                self.front.discard_selection_input(&mut self.keys, &mut self.input);
            }
            self.front.detach_warlock();
            self.front.cancel_stage_choice();
            self.worker = w; // Log In started the session
        }
        while let Some(r) = self.front.next_worker_reply(&self.worker) {
            let r = refusals::localize(&self.overlay.assets, r);
            #[cfg(not(d2r_world_host))]
            if let Some(c) = self.child.as_mut() { lobby_state::to_game(&mut c.link, &r); }
            #[cfg(d2r_world_host)]
            if let Some(link) = self.embedded.as_mut().and_then(embedded::Embedded::relay) {
                lobby_state::to_game(link, &r);
            }
            let was_create = self.front.screen == Screen::Create;
            let creating = self.front.warlock.open() || self.front.warlock.waiting();
            self.dispatch_reply(r);
            if creating && !self.front.warlock.open() && !self.front.warlock.waiting() {
                self.keys.clear();
                self.input.cut_cinema_gesture();
            }
            if was_create && self.front.screen != Screen::Create {
                #[cfg(d2r_world_host)]
                self.stage.leave_class_menu();
                if let Some(sounds) = &mut self.sounds { self.class_select_audio.retire(sounds); }
            }
        }
        #[cfg(not(d2r_world_host))]
        self.front.finish_worker_batch();
        #[cfg(d2r_world_host)]
        let ready = self.front.finish_worker_batch();
        // A realm reply can take the screen or open a higher-priority notice between redraws.
        if self.cinema.screen.is_some() && !cinema::available(&self.front) {
            self.cinema.close();
            self.input.cut_cinema_gesture();
            if let Some(g) = &mut self.gfx { g.cinema_pass = None; }
        }
        if self.front.screen != Screen::Select || self.front.exit {
            self.cinema.leave_roster();
        }
        #[cfg(not(d2r_world_host))]
        self.pump_child();
        #[cfg(d2r_world_host)]
        if let Some(mut host) = self.embedded.take() {
            if let Some(ready) = ready { host.ready(self, ready); }
            if self.front.screen == Screen::Closed {
                host.recover_closed(self);
            } else {
                host.rearm_after_sign_in(self);
                if self.front.screen == Screen::InGame
                    && let Some(link) = host.relay()
                {
                    lobby_state::from_game(link, &mut self.front);
                }
                if let Some(game) = self.front.joined.take()
                    && allow_realm_join(host.realm_visible(), &mut self.error, || {
                        realm_device_health(self.render_lease.as_ref())
                    })
                {
                    host.start(self, game);
                }
            }
            self.embedded = Some(host);
        }
        #[cfg(not(d2r_world_host))]
        let no_game = self.child.is_none();
        #[cfg(d2r_world_host)]
        let no_game = self.embedded.as_ref().is_some_and(embedded::Embedded::realm_visible);
        if self.front.screen == Screen::Closed && no_game && !self.front.exit {
            if crate::ruleset::d2r() && !crate::ruleset::native_realm() {
                // A closed offline worker must never lead to a realm sign-in.
                self.error = Some(self.front.status.clone());
                return;
            }
            let classic = ClassicAuth::default();
            match login::LoginStage::recover(&self.overlay.assets, &self.server, classic, &self.front.account, &self.front.status, self.login_policy.clone()) {
                Ok(login) => {
                    self.front.detach_warlock();
                    self.front.clear_regions();
                    self.worker = login::idle_worker();
                    self.front.login = Some(login);
                    self.front.screen = Screen::Connecting;
                    self.front.notice = None;
                    self.front.sync_diag_screen();
                }
                Err(e) => self.error = Some(e),
            }
        }
        self.retire_hidden_character_audio();
        #[cfg(d2r_world_host)]
        if self.front.stage_choice.is_some() {
            if self.error.is_some() || !no_game || self.render_lease.is_none()
                || self.overlay.screen != OverlayScreen::Closed || self.cinema.screen.is_some()
                || self.gateway_stage_window.is_some() || self.stage.gateway_update_needed(&self.front, crate::ruleset::rust_gateway())
                || self.stage.opening() != self.front.stage_opening
                || (!self.stage.opening() && (!self.stage.can_resume_choice() || realm_device_health(self.render_lease.as_ref()).is_err()))
            {
                self.front.cancel_stage_choice();
            } else {
                self.front.sync_tcpip(&self.overlay.options.store);
                self.front.flush_stage_choice();
            }
        }
        let mut offline_lost = false;
        for cmd in self.front.outbox.drain(..) {
            if cmd.is_warlock() {
                offline_lost |= self.worker.commands.send(cmd).is_err();
                continue;
            }
            #[cfg(d2r_world_host)]
            if let Some(trace) = self.witness.as_mut()
                && let Some(host) = self.embedded.as_ref()
            {
                let generation = match &cmd { Cmd::GameEnded { generation, .. } => Some(*generation), _ => None };
                let difficulty = match &cmd { Cmd::PlayPrivate { difficulty, .. } | Cmd::PlayPrivateZones { difficulty, .. } => Some(*difficulty), _ => None };
                // PlayPrivate enters the outbox only after Frontend::resolve_play_difficulty checks eligibility.
                if let Some(difficulty) = difficulty {
                    trace.mark(host.window(), None, "private_choice", serde_json::json!({"difficulty": difficulty, "eligible": true}));
                }
                if self.worker.commands.send(cmd).is_ok()
                    && let Some(generation) = generation
                {
                    host.witness_game_ended(trace, generation);
                }
                continue;
            }
            self.worker.send(cmd);
        }
        if offline_lost && let Some(closed) = self.front.offline_worker_lost() {
            self.dispatch_reply(closed);
        }
    }

    #[cfg(not(d2r_world_host))]
    fn pump_child(&mut self) {
        if self.front.screen != Screen::Closed
            && let Some(c) = self.child.as_mut()
        {
            lobby_state::from_game(&mut c.link, &mut self.front);
        }
        if let Some(c) = self.child.as_mut() {
            // the realm window steps aside once the game is connected
            if c.just_connected() && self.front.screen == Screen::InGame {
                self.front.game_connected();
                if let Some(g) = &mut self.gfx {
                    g.window_state.set_minimized(&g.window, true, Instant::now());
                }
            }
            match c.child.try_wait() {
                Ok(None) => {}
                status => {
                    if matches!(status, Ok(Some(_))) {
                        c.join_reader();
                    }
                    let connected = c.connected || c.just_connected();
                    let completed = matches!(status, Ok(Some(s)) if s.success())
                        && (c.completed || c.just_completed());
                    let generation = c.generation;
                    self.child = None;
                    if completed {
                        self.record_game_completed();
                    }
                    self.front.game_ended(generation, connected);
                    if let Some(g) = &mut self.gfx {
                        g.window_state.set_minimized(&g.window, false, Instant::now());
                        g.window.focus_window();
                    }
                }
            }
        }
        if let Some(game) = self.front.joined.take() {
            self.retire_character_audio();
            let generation = game.generation;
            match GameProcess::spawn(game) {
                Ok(mut c) => { lobby_state::link_started(&mut c.link, &self.front); self.child = Some(c) }
                Err(e) => {
                    self.front.notice = Some(Modal::message(e));
                    self.front.game_ended(generation, true);
                }
            }
        }
    }

    #[cfg(d2r_world_host)]
    fn clear_handoff_input(&mut self) {
        self.front.cancel_stage_choice();
        self.cinema.focus_lost();
        self.input = Pointer { cursor: self.input.cursor, ..Pointer::default() };
        self.keys.clear();
        self.shift = false;
        self.front.lobby_ext.right_click = None;
        self.stage_resize = None;
        self.last = Instant::now();
    }
}

struct PreparedUiFrame {
    w: u32,
    h: u32,
    #[cfg(d2r_world_host)]
    dt: f32,
    fullscreen: bool,
    list: d2r_ui::draw::DrawList,
}

fn should_defer_realm_present(fullscreen: bool, next_fullscreen: bool, roster_changed: bool) -> bool {
    (fullscreen && !next_fullscreen) || roster_changed
}

// Vulkan swapchain `discard_texture` is a no-op in wgpu-hal, so defer before acquiring a frame.
fn run_deferred_acquire_frame<S, Prepared, Frame>(
    state: &mut S,
    prepare: impl FnOnce(&mut S) -> (Prepared, bool),
    on_defer: impl FnOnce(&mut S),
    acquire: impl FnOnce(&mut S) -> Option<Frame>,
    present: impl FnOnce(&mut S, Prepared, Frame),
) -> bool {
    let (prepared, defer) = prepare(state);
    if defer {
        on_defer(state);
        return false;
    }
    let Some(frame) = acquire(state) else {
        return false;
    };
    present(state, prepared, frame);
    true
}

impl App {
    fn acquire_frame(&mut self) -> Option<wgpu::SurfaceTexture> {
        let g = self.gfx.as_mut()?;
        let (acquired, acquire_error) = crate::surface::acquire_named(&g.surface, &g.device);
        let frame = match acquired {
            wgpu::CurrentSurfaceTexture::Success(t) | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            wgpu::CurrentSurfaceTexture::Timeout | wgpu::CurrentSurfaceTexture::Occluded => {
                #[cfg(d2r_world_host)]
                if let Err(error) = note_skipped_acquire(realm_device_health(self.render_lease.as_ref())) {
                    self.error = Some(error);
                    return None;
                }
                self.next_frame = Some(Instant::now() + crate::display::OCCLUDED_RETRY);
                return None;
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                if let Err(error) = crate::surface::begin_loss(
                    &mut g.configured, &mut g.loss, Instant::now(), crate::surface::recover_on(),
                ) {
                    self.error = Some(error);
                    return None;
                }
                if let Err(e) = g.reconfigure() {
                    self.error = Some(e);
                }
                return None;
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                g.configured = false;
                if !crate::surface::recover_on() {
                    self.error = Some("surface texture validation error".into());
                    return None;
                }
                let loss = g.loss.get_or_insert_with(|| crate::surface::SurfaceLoss::new(Instant::now()));
                let named = acquire_error.unwrap_or_else(|| "no error text (not captured by the acquire scope)".into());
                if loss.first_time(&named) {
                    eprintln!("d2r-client realm pfcrash: surface texture unavailable: {named} (the window waits)");
                }
                if let Err(e) = g.reconfigure() {
                    self.error = Some(e);
                }
                return None;
            }
        };
        if let Some(loss) = g.loss.take() {
            eprintln!("d2r-client realm pfcrash: the window surface draws again after {} ms ({} reconfigurations)",
                loss.elapsed(std::time::Instant::now()).as_millis(), loss.tries());
        }
        Some(frame)
    }

    fn present_intro_frame(&mut self, frame: wgpu::SurfaceTexture) {
        let Some(g) = self.gfx.as_mut() else { return };
        crate::ui::intro::realm_encode(&mut self.intro, &g.device, &g.queue, &frame.texture, g.config.format, g.renderer.device_epoch());
        #[cfg(d2r_world_host)]
        if let Some(path) = self.realm_loop.as_mut().and_then(realm_loop::RealmLoop::take_dump) {
            realm_loop::dump_swapchain_png(&g.device, &g.queue, &frame.texture, &path);
        }
        crate::display::pre_present_notify(&g.window, g.window_state.has_focus());
        g.queue.present(frame);
        #[cfg(d2r_world_host)]
        note_presented();
        g.window.request_redraw();
        self.last = Instant::now();
    }

    fn prepare_ui_frame(&mut self, w: u32, h: u32) -> (PreparedUiFrame, bool) {
        let now = Instant::now();
        let input = Input {
            cursor: self.input.cursor,
            down: self.input.down,
            pressed: std::mem::take(&mut self.input.pressed),
            released: std::mem::take(&mut self.input.released),
            wheel: std::mem::take(&mut self.input.wheel),
            dt: (now - self.last).as_secs_f32().min(0.25),
        };
        self.last = now;
        let keys = std::mem::take(&mut self.keys);
        let options_open = self.overlay.screen != OverlayScreen::Closed;
        let screen_input = if options_open { Input { cursor: [-1., -1.], down: false, pressed: false, released: false, wheel: 0, dt: input.dt } } else { input.clone() };
        let screen_keys = if options_open { Vec::new() } else { keys };
        #[cfg(d2r_world_host)]
        let was_create = self.front.screen == Screen::Create;
        let (front, layouts) = (&mut self.front, &self.layouts);
        let drawn_tab = front.select.roster();
        let fullscreen = self.cinema.covers_screen();
        let cinema_keys = self.cinema.frame_keys();
        let mut cinema_event = None;
        let mut out = self.overlay.custom(&screen_input, w, h, |ui| {
            if let Some(screen) = &mut self.cinema.screen {
                if !fullscreen {
                    ui.with_pointer_blocked(true, |ui| front.draw(ui, layouts, &[]));
                }
                cinema_event = screen.draw(ui, cinema_keys);
            } else {
                if front.screen == Screen::Select { self.cinema.tick_roster(); }
                front.draw(ui, layouts, &screen_keys);
            }
        });
        // A keyboard choice can start Wait while a button is still held.
        if self.front.stage_choice.is_some() && !options_open && self.cinema.screen.is_none() {
            self.input.cut_cinema_gesture();
        }
        #[cfg(d2r_world_host)]
        if was_create && self.front.screen != Screen::Create {
            self.stage.leave_class_menu();
        }
        if options_open {
            let menu = self.overlay.frame(&input, w, h);
            out.list.quads.extend(menu.list.quads);
            out.sounds.extend(menu.sounds);
            if self.overlay.screen == OverlayScreen::Pause {
                self.overlay.open(OverlayScreen::Closed);
            }
        }
        let (sound, music, _) = self.overlay.audio_state();
        crate::ui::audio::apply(sound, music, &self.overlay.options.store);
        self.diag_logs.sync_shared(&self.overlay.options.store);
        self.ui_tx.frame(&out.sounds);
        self.cinema.finish_frame(fullscreen, cinema_event, &mut self.input, &mut self.front.notice);
        let next_fullscreen = self.cinema.covers_screen();
        if !next_fullscreen && let Some(g) = self.gfx.as_mut() {
            g.cinema_pass = None;
        }
        let defer = should_defer_realm_present(fullscreen, next_fullscreen, self.front.needs_roster_redraw(drawn_tab));
        (PreparedUiFrame { w, h, #[cfg(d2r_world_host)] dt: input.dt, fullscreen, list: out.list }, defer)
    }

    fn present_ui_frame(&mut self, mut prepared: PreparedUiFrame, frame: wgpu::SurfaceTexture) {
        let Some(g) = self.gfx.as_mut() else { return };
        let (w, h, fullscreen) = (prepared.w, prepared.h, prepared.fullscreen);
        if let Some(sounds) = self.sounds.as_mut() {
            if self.front.screen != Screen::Select {
                self.character_scene_audio.retire(sounds);
            }
            let selected = if self.front.screen == Screen::Create { self.front.create.class } else { None };
            self.class_select_audio.frame(selected, self.front.create.selected_loop(), self.ui_rx.drain(), sounds);
            sounds.tick();
        }
        #[cfg(d2r_world_host)]
        let (staged, select_act) = {
            if matches!(self.front.screen, Screen::Select | Screen::Lobby) {
                self.stage.sync_lobby_roster(self.front.stage_looks());
            }
            let shown = match self.front.screen {
                _ if fullscreen => stage::Shown::Other,
                Screen::Select if self.front.select.roster() == RosterTab::Offline => {
                    stage::Shown::Offline(self.front.select_stage_input())
                }
                Screen::Select => stage::Shown::Select(self.front.select_stage_input()),
                Screen::Create => stage::Shown::Create(self.front.create.class),
                _ => stage::Shown::Other,
            };
            let staged = self.stage.frame(shown, &frame.texture);
            let select_act = if staged { self.stage.presented_roster_act() } else { None };
            (staged, select_act)
        };
        #[cfg(not(d2r_world_host))]
        let staged = false;
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("d2r-client realm") });
        if fullscreen {
            let (fw, fh) = (frame.texture.width(), frame.texture.height());
            let pass = g.cinema_pass.get_or_insert_with(|| d2r_cinema::gpu::MoviePass::new(&g.device, g.config.format));
            let movie = self.cinema.screen.as_ref().and_then(|screen| screen.movie(fw, fh));
            pass.encode(&g.device, &g.queue, &mut encoder, &view, movie.as_ref(), fw, fh);
        } else {
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("d2r-client realm clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations { load: if staged { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(wgpu::Color::BLACK) }, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            }));
        }
        #[cfg(d2r_world_host)]
        let lobby = if self.stage.is_open() && !fullscreen {
            lobby_capture::views(&self.front).map(|(split, views)| {
                (lobby_capture::stage_views(views), lobby_capture::split_list(&mut prepared.list, split))
            })
        } else { None };
        g.renderer.encode(&g.device, &g.queue, &mut encoder, &view, &prepared.list, self.overlay.glyphs(), w, h);
        g.queue.submit([encoder.finish()]);
        #[cfg(d2r_world_host)]
        let mut scene_submitted = staged;
        #[cfg(d2r_world_host)]
        let lobby_views = lobby.as_ref().map(|(views, _)| views.len());
        #[cfg(d2r_world_host)]
        if let Some((views, foreground)) = lobby {
            let mut over = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("d2r-client realm lobby foreground") });
            g.renderer.encode(&g.device, &g.queue, &mut over, &view, &foreground, self.overlay.glyphs(), w, h);
            match self.stage.submit_lobby_batch(&g.queue, over.finish(), &frame.texture, &views) {
                Ok(drawn) => scene_submitted = drawn,
                Err(error) => { self.error = Some(error); return; }
            }
        }
        #[cfg(d2r_world_host)]
        if let Some(driver) = self.realm_loop.as_mut() {
            driver.note_draw(self.front.screen, lobby_views, self.stage.take_lobby_note());
        }
        #[cfg(d2r_world_host)]
        if let Some(path) = self.realm_loop.as_mut().and_then(realm_loop::RealmLoop::take_dump) {
            realm_loop::dump_swapchain_png(&g.device, &g.queue, &frame.texture, &path);
        }
        crate::display::pre_present_notify(&g.window, g.window_state.has_focus());
        g.queue.present(frame);
        #[cfg(d2r_world_host)]
        note_presented();
        #[cfg(d2r_world_host)]
        if let Some(sounds) = &mut self.sounds {
            self.character_scene_audio.update(select_act, f64::from(prepared.dt), sounds);
        }
        #[cfg(d2r_world_host)]
        if scene_submitted && let Some(trace) = self.witness.as_mut() {
            trace.scene(&g.window, self.front.screen);
        }
    }

    fn draw(&mut self) {
        for e in std::mem::take(&mut self.front.host_events) {
            self.host_event(e);
        }
        self.front.sync_tcpip(&self.overlay.options.store);
        let selecting = self.front.screen == Screen::Select;
        if selecting && !self.selecting {
            crate::loadscreen::prefetch(&self.overlay.assets, &self.overlay.options.store);
        }
        self.selecting = selecting;
        #[cfg(d2r_world_host)]
        {
            self.stage_tick();
            if self.refresh_gateway_stage() { return; }
            let leased = self.render_lease.is_some();
            self.front.stage_entry(leased && !self.stage.is_open(), leased && self.stage.opening());
        }
        #[cfg(d2r_world_host)]
        if let Some(driver) = self.realm_loop.as_mut() {
            let stage_open = self.stage.is_open();
            let returning = self.front.return_fence.returning();
            driver.tick(&mut self.front, stage_open, returning);
        }
        if let Some(driver) = self.tcpip_auto.as_mut() {
            #[cfg(d2r_world_host)]
            let stage_ready = self.stage.is_open() && !self.front.stage_entry_blocked;
            #[cfg(not(d2r_world_host))]
            let stage_ready = !self.front.stage_entry_blocked;
            driver.tick(&mut self.front, Instant::now(), stage_ready);
        }
        let (w, h) = {
            let Some(g) = self.gfx.as_mut() else { return };
            if self.error.is_some() || !g.drawable() {
                return;
            }
            if !g.ready() {
                if let Err(e) = g.reconfigure() {
                    self.error = Some(e);
                    return;
                }
                if !g.ready() {
                    return;
                }
            }
            (g.config.width, g.config.height)
        };
        if self.intro.active() {
            let skip = self.input.take_intro_skip(&mut self.keys);
            if crate::ui::intro::realm_advance(&mut self.intro, skip) {
                let Some(frame) = self.acquire_frame() else { return };
                self.present_intro_frame(frame);
                return;
            }
        }
        run_deferred_acquire_frame(
            self,
            |app| app.prepare_ui_frame(w, h),
            |app| {
                if let Some(g) = app.gfx.as_ref() {
                    g.window.request_redraw();
                }
            },
            App::acquire_frame,
            App::present_ui_frame,
        );
    }

    fn key(&mut self, key: &Key, text: Option<&str>, repeat: bool) {
        let k = match key.as_ref() {
            Key::Named(NamedKey::Backspace) => Some(TextKey::Backspace),
            Key::Named(NamedKey::Delete) => Some(TextKey::Delete),
            Key::Named(NamedKey::ArrowLeft) => Some(TextKey::Left),
            Key::Named(NamedKey::ArrowRight) => Some(TextKey::Right),
            Key::Named(NamedKey::ArrowUp) => Some(TextKey::Up),
            Key::Named(NamedKey::ArrowDown) => Some(TextKey::Down),
            Key::Named(NamedKey::Home) => Some(TextKey::Home),
            Key::Named(NamedKey::End) => Some(TextKey::End),
            Key::Named(NamedKey::Tab) => Some(if self.shift { TextKey::BackTab } else { TextKey::Tab }),
            Key::Named(NamedKey::Enter) => Some(TextKey::Enter),
            Key::Named(NamedKey::Escape) => Some(TextKey::Escape),
            _ => None,
        };
        // the open options window takes Escape (close, or cancel an open dropdown)
        if self.overlay.screen != OverlayScreen::Closed {
            if k == Some(TextKey::Escape) {
                self.overlay.key(VK_ESCAPE);
            }
            return;
        }
        self.front.queue_key(&mut self.keys, k, text, repeat);
    }
}

impl Frontend {
    fn selection_input(&self) -> bool {
        self.screen == Screen::Select && self.login.is_none() && self.tcpip_join.is_none()
    }

    fn roster_input(&self) -> bool {
        self.selection_input() && self.notice.is_none() && self.queue.is_none() && self.join_wait.is_none()
    }

    fn disabled_selection(&self) -> bool {
        // The realm window can still receive events while the child runs.
        // There may be no intervening draw before the return commits.
        (self.roster_input() && (self.busy || self.return_fence.returning()))
            || (self.screen == Screen::InGame && self.notice.is_none()
                && self.return_fence.active().is_some_and(|game| game.destination == ReturnTo::CharacterSelect))
    }

    fn discard_selection_input(&self, keys: &mut Vec<TextKey>, pointer: &mut Pointer) {
        if self.roster_input() {
            keys.clear();
            pointer.cut_cinema_gesture();
        }
    }

    fn route_window_reply(&mut self, reply: Reply, keys: &mut Vec<TextKey>, pointer: &mut Pointer, intro: bool) {
        // The movie consumes its own skip before the first realm frame.
        if intro {
            self.reply(reply);
        } else {
            self.reply_with_input(reply, keys, pointer);
        }
    }

    fn reply_with_input(&mut self, reply: Reply, keys: &mut Vec<TextKey>, pointer: &mut Pointer) {
        let was_select = self.screen == Screen::Select;
        // TCP/IP Join also submits Starting, while its panel still owns Wait.
        let submitted = was_select && self.login.is_none() && self.notice.is_none()
            && matches!(self.private_play, Some(PrivatePlay::Starting(_)));
        // A specific return error can replace CannotConnect or an earlier notice.
        let new_notice = self.selection_input() && matches!(&reply, Reply::Error(_));
        let queued = self.queue.is_some();
        self.before_selection_reply(&reply, keys, pointer);
        self.reply(reply);
        // Login, Create or Lobby can give way to Select between draws. Drop
        // their queued input now, before the new screen receives its first key.
        // Wait, the cancellable queue and the result each own different
        // gestures. A position update or roster refresh still belongs to
        // the same queue and must keep a pending Escape.
        if new_notice || (!was_select && self.screen == Screen::Select)
            || (submitted && (self.screen != Screen::Select || self.queue.is_some() != queued
                || !matches!(self.private_play, Some(PrivatePlay::Starting(_)))))
        {
            keys.clear();
            pointer.cut_cinema_gesture();
        }
    }

    // Invalidate the old roster's input before reconciliation, even when
    // Picking survives by name or the same button ID is still under the cursor.
    fn before_selection_reply(&self, reply: &Reply, keys: &mut Vec<TextKey>, pointer: &mut Pointer) {
        if matches!(reply, Reply::Account(_) | Reply::Looks(_) | Reply::OnlineEditions(_)
            | Reply::Characters(_) | Reply::RealmTerrorZones(_) | Reply::WarlockRefreshed { .. }
            | Reply::CharacterChosen | Reply::Closed(..))
        {
            self.discard_selection_input(keys, pointer);
        }
    }

    // Decide ownership at receipt. A reply, failed poll or successful flush can
    // remove Wait before the next acquired frame consumes the window queue.
    fn queue_key(&mut self, keys: &mut Vec<TextKey>, key: Option<TextKey>, text: Option<&str>, repeat: bool) {
        // A held Enter must neither dismiss a Join refusal nor submit the
        // retained address. Leave text and navigation repeats to the editor.
        if repeat && key == Some(TextKey::Enter) && self.screen == Screen::Select && self.tcpip_join.is_some() {
            return;
        }
        // A held activation cannot consent to a new selection layer.
        if self.selection_input() && repeat && matches!(key, Some(TextKey::Enter | TextKey::Escape)) {
            return;
        }
        if self.disabled_selection() {
            return;
        }
        if self.stage_choice.is_some() {
            if key == Some(TextKey::Escape) {
                self.cancel_stage_choice();
            }
            return;
        }
        match key {
            Some(k) => keys.push(k),
            None if self.selection_input() && repeat => keys.extend(text.unwrap_or("").chars()
                .filter(|c| !c.is_control() && !matches!(c.to_ascii_lowercase(), 'n' | 'm' | 'h')).map(TextKey::Char)),
            None if self.warlock.open() => keys.extend(text.unwrap_or("").chars().map(TextKey::Char)),
            None => keys.extend(text.unwrap_or("").chars().filter(|c| !c.is_control()).map(TextKey::Char)),
        }
    }

    fn selection_focus_lost(&mut self, keys: &mut Vec<TextKey>, pointer: &mut Pointer) {
        // A roster key can arrive after Characters and before stage_entry
        // samples the first frame. Losing focus revokes that gesture too.
        self.discard_selection_input(keys, pointer);
        // Keep the release suppressed even if blur clears down before the
        // first queue reply. The previous frame may still have Play captured.
        if self.screen == Screen::Select && matches!(self.private_play, Some(PrivatePlay::Starting(_))) {
            pointer.cut_cinema_gesture();
        }
        self.cancel_stage_choice();
    }

    fn selection_left(&self, pointer: &mut Pointer, state: ElementState) {
        pointer.left(state);
        if self.stage_choice.is_some() || self.disabled_selection() {
            pointer.cut_cinema_gesture();
        }
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        #[cfg(d2r_world_host)]
        if self.embedded.is_some() { return; }
        if self.gfx.is_some() {
            return;
        }
        let title = if crate::ruleset::native_realm() {
            format!("Diablo II - 3.4 (95032) - {}", self.server)
        } else {
            format!("Diablo II - {}", self.server)
        };
        let attributes = Window::default_attributes().with_title(title).with_inner_size(LogicalSize::new(1600., 900.));
        #[cfg(d2r_world_host)]
        let checked_window = checked_window_for(std::env::var("D2R_CLIENT_CHECKED_WINDOW").ok().as_deref());
        #[cfg(d2r_world_host)]
        let attributes = attributes.with_visible(!checked_window);
        let window = match event_loop.create_window(attributes) {
            Ok(w) => Arc::new(w),
            Err(e) => {
                self.error = Some(format!("window: {e}"));
                event_loop.exit();
                return;
            }
        };
        #[cfg(d2r_world_host)]
        {
            if checked_window {
                #[cfg(windows)]
                crate::presentation::fit_initial_window(&window);
                window.set_visible(true);
            }
            if let Some(trace) = self.witness.as_mut() {
                trace.mark(&window, None, "window_created", serde_json::json!({}));
            }
            self.embedded.insert(embedded::Embedded::new(window.clone(), self.proxy.clone()));
        }
        #[cfg(d2r_world_host)]
        let surface = self.initial_surface(window, checked_window);
        #[cfg(not(d2r_world_host))]
        let surface = Gfx::new(window);
        match surface {
            Ok(g) => self.gfx = Some(g),
            Err(e) => {
                self.error = Some(e);
                event_loop.exit();
            }
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _: Wake) {
        if crate::gpu_loss::ending(event_loop) { return; }
        #[cfg(d2r_world_host)]
        if let Some(mut host) = self.embedded.take() {
            host.wake(self);
            self.embedded = Some(host);
        }
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        if crate::gpu_loss::ending(event_loop) { return; }
        #[cfg(d2r_world_host)]
        if self.poll_witness_close(event_loop) || self.poll_gateway_stage(event_loop) { return; }
        self.pump();
        #[cfg(d2r_world_host)]
        if let Some(mut host) = self.embedded.take() {
            let deadline = host.poll(self, event_loop);
            let quit = host.quit_ready();
            let owns_game = !host.realm_visible();
            self.embedded = Some(host);
            if quit {
                event_loop.exit();
                return;
            }
            if owns_game {
                let realm_deadline = Instant::now() + FRAME;
                event_loop.set_control_flow(ControlFlow::WaitUntil(deadline.map_or(realm_deadline, |game| game.min(realm_deadline))));
                return;
            }
        }
        if self.front.exit || self.error.is_some() {
            event_loop.exit();
            return;
        }
        let now = Instant::now();
        let (minimized, recheck_deadline) = self.gfx.as_mut().map_or((false, None), |g| {
            g.window_state.poll_pending_minimize_recheck(&g.window, now);
            (g.window_state.is_minimized().unwrap_or(false), g.window_state.next_recheck_deadline())
        });
        // While the game child runs, the realm skips its 3D stage even if restored.
        // The realm event loop still polls the child and can feed its own watchdog.
        #[cfg(d2r_world_host)]
        if let Err(error) = realm_device_health(self.render_lease.as_ref()) {
            self.error = Some(error);
            event_loop.exit();
            return;
        }
        #[cfg(d2r_world_host)]
        note_realm_wait(minimized, self.front.screen == Screen::InGame, self.gfx.as_ref().map(|g| (g.ready(), g.loss.is_some())));
        let now = Instant::now();
        // the worker and the game process are polled: wake at the frame rate, slower while minimized
        let wait = if let Some(g) = &self.gfx
            && !minimized
        {
            let (due, next) = crate::display::poll_paced_redraw(&mut self.next_frame, now, FRAME);
            if due {
                g.window.request_redraw();
            }
            next
        } else {
            self.next_frame = None;
            now + Duration::from_millis(250)
        };
        let wait = recheck_deadline.map_or(wait, |d| wait.min(d));
        event_loop.set_control_flow(ControlFlow::WaitUntil(wait));
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        if crate::gpu_loss::ending(event_loop) { return; }
        #[cfg(d2r_world_host)]
        if let Some(mut host) = self.embedded.take() {
            if !host.owns(id) {
                self.embedded = Some(host);
                return;
            }
            if !host.realm_visible() {
                crate::display::track_cursor(&mut self.input.cursor, &event);
                host.window_event(self, id, event);
                self.embedded = Some(host);
                return;
            }
            self.embedded = Some(host);
        }
        #[cfg(not(d2r_world_host))]
        let _ = id;
        #[cfg(d2r_world_host)]
        if self.witness.as_ref().is_some_and(|trace| trace.closing.is_some()) {
            return;
        }
        #[cfg(d2r_world_host)]
        if let Some(window) = &self.gateway_stage_window {
            if matches!(event, WindowEvent::CloseRequested)
                && !self.witness.as_mut().is_some_and(|trace| trace.close_requested(window))
            {
                event_loop.exit();
            }
            return;
        }
        #[cfg(d2r_world_host)]
        if matches!(event, WindowEvent::RedrawRequested | WindowEvent::Resized(_))
            && let Err(error) = realm_device_health(self.render_lease.as_ref())
        {
            self.error.get_or_insert(error);
            event_loop.exit();
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                self.front.cancel_stage_choice();
                #[cfg(d2r_world_host)]
                if let (Some(trace), Some(gfx)) = (self.witness.as_mut(), self.gfx.as_ref()) {
                    if trace.close_requested(&gfx.window) { return; }
                }
                event_loop.exit();
            }
            WindowEvent::Resized(s) => {
                self.next_frame = None;
                if let Some(g) = self.gfx.as_mut() {
                    let now = Instant::now();
                    g.window_state.on_resized_event(&g.window, s, now);
                    if s.width > 0 && s.height > 0 {
                        let swap_ext = stage_swapchain_extent([s.width, s.height], g.device.limits().max_texture_dimension_2d);
                        g.config.width = swap_ext[0];
                        g.config.height = swap_ext[1];
                        if let Err(e) = g.reconfigure() {
                            self.error = Some(e);
                        }
                        #[cfg(d2r_world_host)]
                        {
                            self.stage_resize = Some(now);
                        }
                    }
                }
            }
            WindowEvent::Occluded(occluded) => {
                if let Some(g) = self.gfx.as_mut() {
                    g.window_state.on_occluded_event(&g.window, occluded, Instant::now());
                }
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(g) = self.gfx.as_mut() {
                    g.window_state.refresh_from_window(&g.window, Instant::now());
                }
            }
            WindowEvent::CursorMoved { .. } | WindowEvent::CursorLeft { .. } => crate::display::track_cursor(&mut self.input.cursor, &event),
            WindowEvent::Focused(false) => {
                self.front.selection_focus_lost(&mut self.keys, &mut self.input);
                if let Some(g) = self.gfx.as_mut() {
                    g.window_state.on_focused_event(&g.window, false, Instant::now());
                }
                if self.cinema.screen.is_some() {
                    self.input.cut_cinema_gesture();
                } else {
                    self.input.down = false;
                    self.input.pressed = false;
                    self.input.released = false;
                    self.input.wheel = 0;
                }
                self.shift = false;
                self.overlay.options.cancel_capture();
                self.cinema.focus_lost();
            }
            WindowEvent::Focused(true) => {
                self.next_frame = None;
                if let Some(g) = self.gfx.as_mut() {
                    g.window_state.on_focused_event(&g.window, true, Instant::now());
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Right, .. } if self.cinema.screen.is_none() => {
                let realm_opt_keys = std::env::var("D2R_REALM_OPTIONS_KEYS").map_or(true, |v| v.trim() != "0");
                if realm_opt_keys && self.overlay.screen == OverlayScreen::Options {
                    if let Some(g) = self.gfx.as_ref() {
                        let _ = self.overlay.mouse_input(d2r_ui::bindings::Input::Mouse(2), self.input.cursor, g.config.width, g.config.height);
                    }
                } else if self.front.stage_choice.is_none() {
                    self.front.lobby_ext.right_click = Some(self.input.cursor);
                }
            }
            WindowEvent::MouseInput { state: ElementState::Pressed, button, .. }
                if matches!(button, MouseButton::Middle | MouseButton::Back | MouseButton::Forward) =>
            {
                let realm_opt_keys = std::env::var("D2R_REALM_OPTIONS_KEYS").map_or(true, |v| v.trim() != "0");
                if realm_opt_keys && self.overlay.screen == OverlayScreen::Options && self.overlay.options.capturing() {
                    let code = match button {
                        MouseButton::Middle => 3,
                        MouseButton::Back => 4,
                        MouseButton::Forward => 5,
                        _ => 3,
                    };
                    self.overlay.options.capture_key(d2r_ui::bindings::Input::Mouse(code));
                }
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                let realm_opt_keys = std::env::var("D2R_REALM_OPTIONS_KEYS").map_or(true, |v| v.trim() != "0");
                let swallowed = realm_opt_keys
                    && state == ElementState::Pressed
                    && self.overlay.screen == OverlayScreen::Options
                    && self.overlay.options.capturing()
                    && self.gfx.as_ref().is_some_and(|g| {
                        self.overlay.mouse_input(d2r_ui::bindings::Input::Mouse(1), self.input.cursor, g.config.width, g.config.height)
                    });
                if !swallowed && self.overlay.screen == OverlayScreen::Closed && self.cinema.screen.is_none() {
                    self.front.selection_left(&mut self.input, state);
                } else if !swallowed {
                    self.input.left(state);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let notches = match delta {
                    MouseScrollDelta::LineDelta(_, y) => y.round() as i32,
                    MouseScrollDelta::PixelDelta(p) => (p.y / 40.).round() as i32,
                };
                let realm_opt_keys = std::env::var("D2R_REALM_OPTIONS_KEYS").map_or(true, |v| v.trim() != "0");
                if realm_opt_keys
                    && notches != 0
                    && self.overlay.screen == OverlayScreen::Options
                    && self.overlay.options.capturing()
                {
                    let input = if notches > 0 {
                        d2r_ui::bindings::Input::WheelUp
                    } else {
                        d2r_ui::bindings::Input::WheelDown
                    };
                    self.overlay.options.capture_key(input);
                } else if self.front.stage_choice.is_none() || self.overlay.screen != OverlayScreen::Closed {
                    self.input.wheel += notches;
                }
            }
            WindowEvent::ModifiersChanged(m) => {
                self.shift = m.state().shift_key();
                self.overlay.options.capture_modifiers(m.state().control_key(), self.shift, m.state().alt_key());
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let realm_opt_keys = std::env::var("D2R_REALM_OPTIONS_KEYS").map_or(true, |v| v.trim() != "0");
                if realm_opt_keys && self.overlay.screen != OverlayScreen::Closed && event.state == ElementState::Pressed && !event.repeat {
                    let _ = crate::ui::menu::key(&mut self.overlay, &event);
                    return;
                }
                let owns_input = self.overlay.screen == OverlayScreen::Closed && self.cinema.screen.is_some();
                if !self.cinema.key(owns_input, event.physical_key, &event.logical_key, event.state, event.repeat)
                    && event.state == ElementState::Pressed
                {
                    if matches!(&event.logical_key, Key::Named(NamedKey::F5))
                        && !event.repeat && self.overlay.screen == OverlayScreen::Closed
                        && self.cinema.screen.is_none() && !self.intro.active()
                        && self.front.stage_choice.is_none() && self.front.refresh_warlocks()
                    {
                        self.keys.clear();
                        self.input.cut_cinema_gesture();
                        return;
                    }
                    if matches!(&event.logical_key, Key::Named(NamedKey::Enter)) && self.front.warlock.ignore_enter(event.repeat) {
                        return;
                    }
                    self.key(&event.logical_key, event.text.as_deref(), event.repeat);
                }
            }
            WindowEvent::RedrawRequested => self.draw(),
            _ => {}
        }
    }
}

/// A small xorshift over the clock for the check's character and game names (letters only).
fn letters(seed: &mut u64, n: usize) -> String {
    (0..n)
        .map(|i| {
            *seed ^= *seed << 13;
            *seed ^= *seed >> 7;
            *seed ^= *seed << 17;
            let c = (b'a' + (*seed % 26) as u8) as char;
            if i == 0 { c.to_ascii_uppercase() } else { c }
        })
        .collect()
}

struct Check<'a> {
    dir: &'a Path,
    overlay: Overlay,
    layouts: &'a Layouts,
    worker: Worker,
    front: Frontend,
    log: Vec<String>,
    /// the character this check created, until it is deleted
    created: Option<String>,
    /// the server and its classic sign-in inputs, for the friend account
    friend_auth: (String, ClassicAuth),
}

impl Check<'_> {
    /// After a failed step: back to character select and delete the check's character (best effort).
    fn clean_up(&mut self) {
        let Some(name) = self.created.take() else { return };
        self.front.notice = None;
        if let Some(game) = self.front.return_fence.active() {
            self.front.game_ended(game.generation, true);
        }
        if self.front.return_fence.returning()
            && self.wait("clean-up: game return", |f| !f.return_fence.returning()).is_err()
        {
            self.log.push(format!("clean-up: {name} left on the account"));
            return;
        }
        if self.front.screen != Screen::Select {
            self.front.on_lobby(LobbyEvent::Exit);
            self.front.screen = Screen::Lobby;
            if self.wait("clean-up: back to characters", |f| f.screen == Screen::Select && !f.busy).is_err() {
                self.log.push(format!("clean-up: {name} left on the account"));
                return;
            }
        }
        match self.delete(&name) {
            Ok(()) => self.log.push(format!("clean-up: {name} deleted")),
            Err(e) => self.log.push(format!("clean-up: {name} left on the account ({e})")),
        }
    }

    /// The realm can refuse deletion (1) until the game server saves the character after leaving.
    /// Retry every 5 s for up to a minute.
    fn delete(&mut self, name: &str) -> Result<(), String> {
        for attempt in 1..=12 {
            let index = self.front.rows.iter().position(|(r, _)| r.name == name).ok_or_else(|| format!("{name} is not listed"))?;
            self.front.on_select(SelectEvent::Delete(index));
            match self.wait("character delete", |f| !f.busy) {
                Ok(()) if !self.front.rows.iter().any(|(r, _)| r.name == name) => return Ok(()),
                Ok(()) => return Err(format!("{name} is still listed after the delete")),
                Err(e) if self.front.notice.is_some() && attempt < 12 => {
                    self.front.notice = None;
                    self.front.busy = false;
                    self.log.push(format!("delete attempt {attempt}: {e}; again in 5 s"));
                    std::thread::sleep(Duration::from_secs(5));
                }
                Err(e) => return Err(e),
            }
        }
        unreachable!("the last attempt returns")
    }

    fn flush(&mut self) {
        for cmd in self.front.outbox.drain(..) {
            self.log.push(format!("send {}", describe_cmd(&cmd)));
            self.worker.send(cmd);
        }
    }

    /// Feeds replies until `done` holds (30 s at most).
    fn wait(&mut self, what: &str, done: impl Fn(&Frontend) -> bool) -> Result<(), String> {
        self.flush();
        let end = Instant::now() + Duration::from_secs(30);
        while !done(&self.front) {
            let left = end.saturating_duration_since(Instant::now());
            match self.worker.replies.recv_timeout(left) {
                Ok(first) => {
                    for r in std::iter::once(first).chain(self.worker.replies.try_iter()) {
                        let r = refusals::localize(&self.overlay.assets, r);
                        self.log.push(format!("reply {}", describe_reply(&r)));
                        self.front.reply(r);
                    }
                    self.front.finish_worker_batch();
                    self.flush();
                }
                Err(_) => return Err(format!("{what}: no reply in 30 s")),
            }
            if let Some(m) = &self.front.notice {
                return Err(format!("{what}: {}", m.prompt));
            }
        }
        Ok(())
    }

    fn shot(&mut self, name: &str) -> Result<(), String> {
        let (w, h) = (1920, 1080);
        let input = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
        let (front, layouts) = (&mut self.front, self.layouts);
        // two frames: scroll offsets and list layouts settle from the previous frame
        let _ = self.overlay.custom(&input, w, h, |ui| front.draw(ui, layouts, &[]));
        let out = self.overlay.custom(&input, w, h, |ui| front.draw(ui, layouts, &[]));
        // the check's frames never auto-refresh the list
        self.front.outbox.retain(|c| !matches!(c, Cmd::ListGames));
        let path = self.dir.join(name);
        d2r_ui::frontend::write_png(&path, &out.list, self.overlay.glyphs(), w, h).map_err(|e| format!("{}: {e}", path.display()))?;
        self.log.push(format!("frame {}", path.display()));
        Ok(())
    }

    fn run(&mut self) -> Result<(), String> {
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9e37_79b9, |d| d.as_nanos() as u64) | 1;
        self.lobby_login()?; // --login-screen
        self.wait("sign-in", |f| f.screen != Screen::Connecting)?;
        self.shot("realm-select.png")?;
        let start_rows = self.front.rows.len();
        self.front.on_select(SelectEvent::Create);
        let name = letters(&mut seed, 10);
        self.front.create.class = Some(1);
        self.front.create.name.set_text(&name);
        self.shot("realm-create.png")?;
        self.front.on_create(CreateEvent::Create(NewCharacter { name: name.clone(), class: 1, hardcore: false, ladder: false, expansion: true, rotw: false }));
        self.wait("character create", |f| !f.busy && f.screen == Screen::Select)?;
        let index = self.front.rows.iter().position(|(r, _)| r.name == name).ok_or_else(|| format!("{name} is not in the list after the create"))?;
        self.created = Some(name.clone());
        self.log.push(format!("created {name} (rows {start_rows} -> {})", self.front.rows.len()));
        self.front.select.selected = Some(index);
        self.shot("realm-select-created.png")?;
        self.front.on_select(SelectEvent::Lobby(index));
        self.wait("character logon", |f| f.screen == Screen::Lobby && !f.busy)?;
        self.chat()?;
        self.friends(&mut seed)?;
        self.ladder()?;
        self.lobby()?;
        let game = letters(&mut seed, 8);
        self.front.lobby.game_name.set_text(&game);
        self.front.lobby.description.set_text("realm check");
        self.shot("realm-lobby-create.png")?;
        let request = self.front.lobby.create_request().ok_or("the create tab refused the request")?;
        self.front.on_lobby(LobbyEvent::Create(request));
        // a server with a creation queue (PvPGN d2cs) sends positions first: the check shows the queue panel and cancels
        let refused = match self.wait("game create and join", |f| f.joined.is_some() || f.queue.is_some_and(|(_, p)| p.is_some())) {
            Ok(()) if self.front.joined.is_some() => {
                self.in_game(&game)?;
                None
            }
            Ok(()) => {
                let position = self.front.queue.and_then(|(_, p)| p);
                self.shot("realm-queue.png")?;
                self.front.outbox.push(Cmd::CancelCreate);
                self.wait("create cancel", |f| f.queue.is_none() && !f.busy)?;
                self.log.push(format!("create queued at position {}, cancelled (MCP_CANCELGAMECREATE)", position.unwrap_or(0)));
                self.join_tab_read_only()?;
                None
            }
            // a refused create (a busy or full game server fleet): the join tab with the server's list instead, read only
            Err(e) if self.front.joined.is_none() && self.front.notice.is_some() => {
                self.front.notice = None;
                self.log.push(format!("create refused, the join tab shows the server's list: {e}"));
                self.join_tab_read_only()?;
                Some(e)
            }
            Err(e) => return Err(e),
        };
        self.front.on_lobby(LobbyEvent::Exit);
        self.wait("back to characters", |f| f.screen == Screen::Select && !f.busy)?;
        self.delete(&name)?;
        self.created = None;
        self.log.push(format!("deleted {name}"));
        match refused {
            Some(e) => Err(format!("every step passed except the game create, refused by the server: {e}")),
            None => Ok(()),
        }
    }

    /// The lobby chat: the channel, a talk line (echoed locally) and a whisper to the account's own name, then a frame
    /// with the channel list open.
    fn chat(&mut self) -> Result<(), String> {
        self.wait("chat channel", |f| !f.channel.is_empty())?;
        let line = "realm check line";
        self.front.on_lobby(LobbyEvent::Chat(line.into()));
        self.wait("chat line", |f| f.chat.iter().any(|l| matches!(l, ChatLine::Talk { text, .. } if text == line)))?;
        let me = self.front.chat.iter().rev().find_map(|l| match l {
            ChatLine::Talk { who, text } if text == line => Some(who.clone()),
            _ => None,
        });
        let me = me.unwrap_or_default();
        let seen = self.front.chat.len();
        self.front.on_lobby(LobbyEvent::Chat(format!("/w {me} realm whisper")));
        self.wait("whisper", |f| f.chat[seen..].iter().any(|l| matches!(l, ChatLine::WhisperTo { .. } | ChatLine::Error(_))))?;
        let answered: Vec<String> = self.front.chat[seen..].iter().map(|l| format!("{l:?}")).collect();
        self.log.push(format!("chat in {:?} ({} channels listed, {} users): whisper to self answered {answered:?}", self.front.channel, self.front.channels.len(), self.front.users.len()));
        self.front.lobby.chat.channels_open = !self.front.channels.is_empty();
        self.shot("realm-lobby-chat.png")?;
        self.front.lobby.chat.channels_open = false;
        Ok(())
    }

    /// Replies that come within `d` (the server's answer lines after a command's reply).
    fn settle(&mut self, d: Duration) {
        self.flush();
        let end = Instant::now() + d;
        while let Ok(r) = self.worker.replies.recv_timeout(end.saturating_duration_since(Instant::now())) {
            let r = refusals::localize(&self.overlay.assets, r);
            self.log.push(format!("reply {}", describe_reply(&r)));
            self.front.reply(r);
            self.flush();
        }
    }

    /// A second disposable account on its own connection, for the friends step: PvPGN adds existing accounts only
    /// (`That user does not exist.`), realmd adds any name. Its random password is dropped unprinted.
    fn friend_account(&self, seed: &mut u64) -> Result<String, String> {
        let name = format!("rf{}", letters(seed, 10).to_lowercase());
        let password = letters(seed, 16);
        let (server, classic) = &self.friend_auth;
        create_disposable_account(server, classic.clone(), &name, &password).map_err(|e| format!("friend account: {e}"))?;
        Ok(name)
    }

    /// The friends list: open it, add a second disposable account with `/f a`, read the list, shoot it and remove the account.
    /// Only the server's info and error answers are logged in full (they name the second account only).
    fn friends(&mut self, seed: &mut u64) -> Result<(), String> {
        let seen = self.front.friends_seen;
        self.front.lobby.friends.open = true;
        self.front.on_lobby(LobbyEvent::Friends);
        self.wait("friends list", |f| f.friends_seen > seen)?;
        let before = self.front.friends.len();
        let other = self.friend_account(seed)?;
        let lines = self.front.chat.len();
        let seen = self.front.friends_seen;
        self.front.on_lobby(LobbyEvent::AddFriend(other.clone()));
        self.wait("friend add", |f| f.friends_seen > seen)?;
        self.settle(Duration::from_millis(500));
        // only the answers that name the second account: other info lines can name other users
        let answer = |f: &Frontend, from: usize, other: &str| -> Vec<String> {
            f.chat[from.min(f.chat.len())..]
                .iter()
                .filter(|l| matches!(l, ChatLine::Info(t) | ChatLine::Error(t) if t.to_lowercase().contains(other)))
                .map(|l| format!("{l:?}"))
                .collect()
        };
        let added = self.front.friends.iter().any(|f| f.account.eq_ignore_ascii_case(&other));
        let said = answer(&self.front, lines, &other);
        self.log.push(format!("friends: {before} listed; /f a of a second disposable account -> listed {added}, {} now; server said {said:?}", self.front.friends.len()));
        self.shot("realm-lobby-friends.png")?;
        if added {
            let lines = self.front.chat.len();
            let seen = self.front.friends_seen;
            self.front.on_lobby(LobbyEvent::RemoveFriend(other.clone()));
            self.wait("friend remove", |f| f.friends_seen > seen)?;
            self.settle(Duration::from_millis(500));
            let gone = !self.front.friends.iter().any(|f| f.account.eq_ignore_ascii_case(&other));
            let said = answer(&self.front, lines, &other);
            self.log.push(format!("friends: /f r -> removed {gone}, {} listed; server said {said:?}", self.front.friends.len()));
            if !gone {
                return Err("friend remove: the second account is still listed".into());
            }
        }
        self.front.lobby.friends.open = false;
        Ok(())
    }

    /// The Ladder tab: the expansion overall ladder (the tab's first type), then Classic Hardcore (type 0x00).
    fn ladder(&mut self) -> Result<(), String> {
        self.front.lobby.tab = TAB_LADDER;
        self.front.lobby.ladder = Default::default();
        // the tab's draw asks for its type
        self.shot("realm-lobby-ladder-asked.png")?;
        self.wait("ladder 0x1b", |f| f.ladder_choice.map(mcp_ladder_type) == Some(0x1B))?;
        self.log.push(format!("ladder 0x1b: {} entries, complete {}", self.front.ladder.len(), self.front.ladder_complete));
        self.shot("realm-lobby-ladder.png")?;
        self.front.lobby.ladder.kind = 3;
        self.shot("realm-lobby-ladder-asked-0x00.png")?;
        self.wait("ladder 0x00", |f| f.ladder_choice.map(mcp_ladder_type) == Some(0x00))?;
        self.log.push(format!("ladder 0x00: {} entries, complete {}", self.front.ladder.len(), self.front.ladder_complete));
        self.front.lobby.tab = TAB_CREATE;
        Ok(())
    }

    /// The joined game: the console client enters it, so the server sees a real join and a real leave (a ticket that
    /// is never used would hold a game server seat until the server times it out). While it is in the game, the join
    /// tab reads the list and the game's details.
    fn in_game(&mut self, game: &str) -> Result<(), String> {
        let joined = self.front.joined.take().expect("joined");
        let ticket = joined.ticket;
        self.log.push(format!("joined {}", ticket.game_name));
        // the join modal waits for the game's D2GS logon
        self.shot("realm-join-wait.png")?;
        let quic_args = crate::realm_proof::quic_child_args(worker::take_quic_target(joined.generation).as_ref());
        let mut game_client = GameClient::enter(&ticket, &quic_args)?;
        self.front.game_connected();
        self.log.push("console client: D2GS world loaded".into());
        self.front.lobby = Lobby::open(TAB_JOIN);
        self.front.apply_lobby_regions();
        self.front.screen = Screen::Lobby;
        self.front.outbox.push(Cmd::ListGames);
        self.front.outbox.push(Cmd::GameDetails(game.to_string()));
        self.front.lobby.selected = Some(game.to_string());
        // The realm compares game names case-insensitively.
        let listed = self.wait("game list and details", |f| f.details.is_some() && f.games.iter().any(|g| g.name.eq_ignore_ascii_case(game)));
        let shot = listed.and_then(|()| self.shot("realm-lobby-join.png"));
        let shot = shot.and_then(|()| self.lobby_filter(game));
        let shot = shot.and_then(|()| self.lobby_in_game(&mut game_client)); // In-game chat and friends
        let left = game_client.leave();
        self.log.push(format!("console client: {}", match &left { Ok(()) => "left the game".to_string(), Err(e) => e.clone() }));
        shot?;
        left?;
        self.front.game_ended(joined.generation, true);
        self.wait("game return", |f| !f.return_fence.returning())
    }

    /// The join tab with the server's list and the first listed game's details (MCP_GAMELIST and MCP_GAMEINFO only).
    fn join_tab_read_only(&mut self) -> Result<(), String> {
        self.front.lobby = Lobby::open(TAB_JOIN);
        self.front.apply_lobby_regions();
        self.front.screen = Screen::Lobby;
        let seen = self.front.games_seen;
        self.front.outbox.push(Cmd::ListGames);
        self.wait("game list", |f| f.games_seen > seen)?;
        if let Some(first) = self.front.games.first().map(|g| g.name.clone()) {
            self.front.details = None;
            self.front.lobby.selected = Some(first.clone());
            self.front.outbox.push(Cmd::GameDetails(first));
            self.wait("game details", |f| f.details.is_some())?;
        }
        self.shot("realm-lobby-join.png")
    }
}

/// The check's game process: `d2r-client attach ...` (the console client). It stays in the game while its stdin is
/// open; closing stdin makes it send the leave and exit.
struct GameClient {
    child: Child,
    pub(super) lines: std::sync::mpsc::Receiver<String>, // The console's `W` lines (in-game chat step)
}

impl GameClient {
    fn enter(ticket: &GameTicket, quic_args: &[String]) -> Result<Self, String> {
        if crate::ruleset::d2r() {
            return Err("--d2r cannot launch a realm check client".into());
        }
        let args = ticket.client_args(true).ok_or("no character chosen")?;
        let proof_args = crate::realm_proof::child_process_args();
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let mut child = without_launcher_env(&mut Command::new(exe))
            .args(&proof_args)
            .args(quic_args)
            .args(&args)
            .env("D2R_WIRE_CONSOLE", "1") // The wire console (`say` sends 0x15, `W log` shows 0x26)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("the console client did not start: {e}"))?;
        let (tx, rx) = std::sync::mpsc::channel();
        let (lines_tx, lines) = std::sync::mpsc::channel();
        let stdout = child.stdout.take().expect("piped");
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines().map_while(Result::ok) {
                if line == "D2GS world loaded." || line == "LOADED" { // LOADED is the wire console's line
                    let _ = tx.send(());
                }
                if line.starts_with("W ") { let _ = lines_tx.send(line); }
            }
        });
        let mut client = Self { child, lines };
        if rx.recv_timeout(Duration::from_secs(60)).is_err() {
            let _ = client.leave();
            return Err("the console client did not load the world in 60 s".into());
        }
        Ok(client)
    }

    /// lane lobby: one line to the wire console's stdin (`say <line>`, `log`).
    pub(super) fn input(&mut self, line: &str) -> Result<(), String> {
        use std::io::Write as _;
        let stdin = self.child.stdin.as_mut().ok_or("the console's stdin is closed")?;
        writeln!(stdin, "{line}").and_then(|()| stdin.flush()).map_err(|e| e.to_string())
    }

    /// Closes stdin and waits up to 30 s for the client to leave and exit.
    fn leave(&mut self) -> Result<(), String> {
        drop(self.child.stdin.take());
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            match self.child.try_wait() {
                Ok(Some(s)) if s.success() => return Ok(()),
                Ok(Some(s)) => return Err(format!("the console client exited with {s}")),
                Ok(None) if Instant::now() < end => std::thread::sleep(Duration::from_millis(100)),
                Ok(None) => return Err("the console client did not exit in 30 s".into()),
                Err(e) => return Err(e.to_string()),
            }
        }
    }
}

fn describe_cmd(c: &Cmd) -> String {
    match c {
        Cmd::CreateWarlock { .. } => "CreateWarlock".into(),
        Cmd::JoinGame { name, .. } => format!("JoinGame {{ name: {name:?}, password: <hidden> }}"),
        Cmd::CreateGameZones { game, .. } => format!("CreateGameZones (difficulty {})", game.difficulty),
        Cmd::PlayPrivateZones { difficulty, .. } => format!("PlayPrivateZones (difficulty {difficulty})"),
        Cmd::PlayPrivate { difficulty, .. } => format!("Private Play (difficulty {difficulty})"),
        Cmd::Email(a) => format!("Email({})", if a.is_some() { "register" } else { "skip" }), // No address in the log
        Cmd::CreateGame(g) => format!("CreateGame {{ name: {:?}, difficulty: {}, max_players: {}, level_difference: {} }}", g.name, g.difficulty, g.max_players, g.level_difference),
        other => format!("{other:?}"),
    }
}

fn describe_reply(r: &Reply) -> String {
    match r {
        Reply::WarlockRefreshed { result, .. } => format!("WarlockRefreshed (success {})", result.is_ok()),
        Reply::WarlockCreated { result, .. } => format!("WarlockCreated (success {})", result.is_ok()),
        Reply::RealmTerrorZones(rows) => format!("RealmTerrorZones ({} rows)", rows.len()),
        Reply::Characters(rows) => format!("Characters ({} rows)", rows.len()),
        Reply::Looks(l) => format!("Looks ({})", l.len()),
        Reply::Regions(r) => format!("Regions ({})", r.len()),
        Reply::OnlineEditions(e) => format!("OnlineEditions ({})", e.len()),
        Reply::Games(g) => format!("Games ({} rows: {:?})", g.len(), g.iter().map(|g| g.name.as_str()).collect::<Vec<_>>()),
        Reply::Joined(g) => format!("Joined {:?}", g.destination),
        Reply::GameReturned(returned) => format!("GameReturned {:?}", returned.key().1),
        // other users' names and lines stay out of the log: counts and kinds only, the check's own lines in full
        Reply::Users(u) => format!("Users ({})", u.len()),
        Reply::Channels(c) => format!("Channels ({})", c.len()),
        Reply::Friends(f) => format!("Friends ({})", f.len()),
        Reply::Ladder { ladder, rows } => format!("Ladder {{ type: {:#04x}, entries: {} }}", mcp_ladder_type(*ladder), rows.len()),
        Reply::Account(_) => "Account".into(),
        Reply::Motd(text) => format!("Motd ({} chars)", text.chars().count()),
        Reply::RealmMotd(text) => format!("RealmMotd ({} chars)", text.chars().count()),
        Reply::Chat(lines) => format!(
            "Chat {:?}",
            lines
                .iter()
                .map(|l| match l {
                    ChatLine::Talk { text, .. } | ChatLine::WhisperTo { text, .. } | ChatLine::WhisperFrom { text, .. } if text.starts_with("realm") => format!("{l:?}"),
                    ChatLine::ChannelJoined(c) => format!("ChannelJoined({c:?})"),
                    ChatLine::Error(e) => format!("Error({e:?})"),
                    other => format!("{}", format!("{other:?}").split([' ', '(', '{']).next().unwrap_or("")),
                })
                .collect::<Vec<_>>()
        ),
        other => format!("{other:?}"),
    }
}

/// A disposable account on its own short gateway session, over the transport the process policy allows.
fn create_disposable_account(server: &str, classic: ClassicAuth, name: &str, password: &str) -> Result<(), d2_bnet::session::RealmError> {
    let mut bncs = worker::connect_gateway(server, classic)?;
    bncs.create_account(name, password)?;
    crate::realm_proof::finish_quic_bncs(&mut bncs);
    Ok(())
}

fn check(dir: &Path, overlay: Overlay, layouts: &Layouts, worker: Worker, friend_auth: (String, ClassicAuth), login: Option<login::LoginStage>, refusals: Option<usize>) -> Result<(), Box<dyn std::error::Error>> {
    std::fs::create_dir_all(dir)?;
    let mut c = Check { dir, overlay, layouts, worker, front: Frontend { login, ..Frontend::default() }, log: Vec::new(), created: None, friend_auth };
    let result = match refusals {
        Some(count) => c.refusals(count),
        None if std::env::var("D2R_ACCOUNT_CHECK").is_ok_and(|v| v == "1") => c.account(),
        None => c.run(),
    };
    if result.is_err() {
        c.clean_up();
    }
    for line in &c.log {
        println!("realm check: {line}");
    }
    match result {
        Ok(()) => {
            println!("realm check: ok");
            Ok(())
        }
        Err(e) => Err(format!("realm check failed: {e}").into()),
    }
}

#[cfg(all(test, windows, feature = "world"))]
pub(crate) use tests::picker_return::picker_lobby_visits;

/// A queued join can arrive between a failed draw and the next wait check.
/// Fail before the game can take the lease or submit its loading frame.
#[cfg(d2r_world_host)]
fn allow_realm_join(visible: bool, error: &mut Option<String>, check: impl FnOnce() -> Result<(), String>) -> bool {
    if !visible || error.is_some() {
        return false;
    }
    if let Err(reason) = check() {
        *error = Some(reason);
        return false;
    }
    true
}

/// Only the active realm generation can vouch for the current surface.
#[cfg(d2r_world_host)]
fn realm_device_health(lease: Option<&std::rc::Rc<std::cell::RefCell<leased_open::Lease>>>) -> Result<(), String> {
    if let Some(lease) = lease {
        lease.borrow().realm()?.device.check_health()?;
    }
    Ok(())
}

/// A completed Timeout or Occluded acquire proves the event loop is responsive.
/// Keep recovery state intact and never arm a new watchdog here.
#[cfg(d2r_world_host)]
fn note_skipped_acquire(health: Result<(), String>) -> Result<bool, String> {
    health?;
    Ok(d2r_render::world_limits::heartbeat_waiting())
}

/// Called only from the responsive realm loop, after handing off to any embedded game.
/// A configuration attempt is not a presented image. Keep the existing watchdog
/// alive until the first image arrives, without arming it during startup.
#[cfg(d2r_world_host)]
fn note_realm_wait(minimized: bool, in_game: bool, surface: Option<(bool, bool)>) -> bool {
    let pending = surface.is_some_and(|(ready, recovering)| !ready || recovering);
    (minimized || in_game || pending) && d2r_render::world_limits::heartbeat_waiting()
}

/// A presented realm frame shows that the window thread runs, so it refreshes an armed frame watchdog. Realm screens
/// without a 3D frame (a closed session, the Lobby between two captures) otherwise let the heartbeat age until the
/// watchdog ends a running window. A hang inside the stage or a capture never reaches the present and is still caught.
#[cfg(d2r_world_host)]
fn note_presented() {
    d2r_render::world_limits::heartbeat_waiting();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(d2r_world_host)]
    #[test]
    fn stage_extent_tracks_live_resolution_only_in_native_scenes() {
        let surface = [3840, 2160];
        for size in [[1920, 1080], [2560, 1440]] {
            assert_eq!(stage_extent(surface, true, || Some(size)), size);
        }
        for missing in [None, Some([0, 1440]), Some([1920, 0])] {
            assert_eq!(stage_extent(surface, true, || missing), surface);
        }
        assert_eq!(stage_extent(surface, false, || panic!("classic queried world extent")), surface);
    }

    #[test]
    #[ignore = "requires installed confirmation layout, sprites and fonts"]
    fn installed_notice_clicks_follow_centered_button_edges() {
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::frontend::{modal::CONFIRM_FILE, tree};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::UiState;

        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let layout = tree::Tree::load(&assets, CONFIRM_FILE).unwrap();
        let confirm = layout.get("Confirm").unwrap();
        for (w, h) in [(1280, 720), (1920, 1080), (3840, 2160)] {
            let mut state = UiState::default();
            let idle = Input::default();
            let ui = Ui::new(&assets, &mut fonts, &idle, &mut state, w, h);
            let frame = Modal::frame_rect(&ui, &layout).unwrap();
            let [bw, bh] = ui.sheet_px(confirm.str("filename").unwrap());
            assert!(bw > 2. && bh > 0. && frame.w > bw);
            let origin = tree::origin(&ui, confirm, [0., 0.]);
            let y = origin[1] + bh / 2.;
            let center = frame.x + frame.w / 2.;
            let _ = ui.finish();
            for (native, left) in [(false, origin[0]), (true, (center - bw / 2.).round())] {
                for (x, hit) in [(left - 1., false), (left + 1., true), (left + bw - 1., true), (left + bw + 1., false)] {
                    let mut modal = Modal::message("Notice");
                    for pressed in [true, false] {
                        let input = Input { cursor: [x, y], pressed, down: pressed, released: !pressed, ..Default::default() };
                        let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, w, h);
                        let result = modal.draw_with_centered_ok(&mut ui, &layout, false, false, native);
                        assert_eq!(result, (!pressed && hit).then_some(true), "{w}x{h} native={native} x={x}");
                        let _ = ui.finish();
                    }
                }
            }
        }
    }

    #[cfg(d2r_world_host)]
    mod realm_watchdog;

    #[cfg(d2r_world_host)]
    pub(super) mod picker_return;

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/realm_ui/tests/_hook_realm_ui_tests.rs"));

    mod play_difficulty_input;
    mod refusal_return; // D2GS 0xB4 refusals on the realm route
    mod tcpip_settings;
    mod tcpip_join_input;

    /// The MCP ladder types of the lobby's ladders (moved from d2r-ui `ladder_types` / `titles_and_ladders` when
    /// the engine dropped d2-bnet): the Ladder tab's choices and a member's overall or class ladder.
    #[test]
    fn ladder_type_of_the_lobby_ladders() {
        use d2r_ui::frontend::ladder::Ladder;
        use d2r_ui::frontend::lobby::members::{rank_ladder, LobbyMember};
        let mut l = Ladder::default();
        assert_eq!(mcp_ladder_type(l.choice()), 0x1B);
        l.class = 2; // assassin
        assert_eq!(mcp_ladder_type(l.choice()), 0x1B + 6 + 1);
        l.kind = 3;
        l.class = 1; // amazon
        assert_eq!(mcp_ladder_type(l.choice()), 0x01);
        l.kind = 2;
        l.class = 0;
        assert_eq!(mcp_ladder_type(l.choice()), 0x09);
        l.kind = 1;
        assert_eq!(mcp_ladder_type(l.choice()), 0x13);
        let member = |class: u8, flags: u16| LobbyMember { class: Some(class), flags, ..LobbyMember::default() };
        assert_eq!(mcp_ladder_type(rank_ladder(&member(1, 0x20), false)), 0x1B);
        assert_eq!(mcp_ladder_type(rank_ladder(&member(1, 0x20), true)), 0x1B + 2);
        assert_eq!(mcp_ladder_type(rank_ladder(&member(1, 0x04), true)), 0x02);
    }

    #[test]
    fn failed_replacement_blocks_acquisition_until_a_due_success() {
        let now = Instant::now();
        let mut configured = true;
        let mut loss = None;
        replace_surface(&mut configured, &mut loss, now, true, || Err("refused".into())).unwrap();
        assert!(!configured);
        replace_surface(&mut configured, &mut loss, now, true, || panic!("early retry")).unwrap();
        assert!(!configured);
        let due = now + loss.as_ref().unwrap().wait(now);
        replace_surface(&mut configured, &mut loss, due, true, || Ok(())).unwrap();
        assert!(configured);
        // Lost again before an image arrived. The previous success cannot bypass backoff.
        replace_surface(&mut configured, &mut loss, due, true, || panic!("early retry")).unwrap();
        assert!(!configured);
        assert_eq!(loss.unwrap().tries(), 2);
    }

    #[test]
    fn disabled_recovery_returns_the_configuration_error() {
        let mut configured = true;
        let mut loss = None;
        let result = replace_surface(&mut configured, &mut loss, Instant::now(), false, || Err("refused".into()));
        assert!(result.unwrap_err().contains("refused"));
        assert!(!configured && loss.is_none());
    }

    #[test]
    fn surface_ready_switch() {
        assert!(surface_ready_for(None));
        assert!(surface_ready_for(Some("1")));
        assert!(!surface_ready_for(Some("0")));
    }

    #[test]
    fn started_games_inherit_no_launcher_secret() {
        let mut command = Command::new("d2r-client");
        without_launcher_env(&mut command);
        let removed: Vec<_> = command.get_envs().filter(|(_, v)| v.is_none()).map(|(k, _)| k.to_string_lossy().into_owned()).collect();
        for name in ["D2R_REALM_PASSWORD", "D2R_REALM_GAME_PASSWORD"] {
            assert!(removed.iter().any(|r| r.eq_ignore_ascii_case(name)), "{name} not removed: {removed:?}");
        }
    }

    #[test]
    fn checked_window_is_the_default() {
        assert!(checked_window_for(None));
        assert!(checked_window_for(Some("1")));
        assert!(checked_window_for(Some("")));
        assert!(!checked_window_for(Some("0")));
    }

    fn row(name: &str) -> (CharacterRow, u8) {
        (CharacterRow { name: name.into(), class: 1, level: 1, hardcore: false, dead: false, expansion: true, ladder: false, title: None }, 0)
    }

    fn joined_fixture(ticket: GameTicket) -> Reply {
        Reply::Joined(JoinedGame { ticket, generation: GameGeneration::fixture(1), destination: ReturnTo::Lobby, timing: None,
            #[cfg(d2r_world_host)]
            direct_named_join: false,
        })
    }

    fn returned_fixture(destination: ReturnTo) -> Reply {
        Reply::GameReturned(worker::ReturnedGame::fixture(GameGeneration::fixture(1), destination, Vec::new(), vec![(row("Cd").0, 2), row("Ab")]))
    }

    #[test]
    fn terror_choice_off_survives_a_fenced_return_and_switch_to_host() {
        let mut f = Frontend::tcpip(false, tcpip::DEFAULT_PORT);
        assert!(!f.terror_zones);
        let look = worker::Look {
            name: "Scout".into(), class: 1, appearance: [0xff; 11], colors: [0xff; 11],
            worn: Vec::new(), native_terror: Some([true; 3]), confirmed_act: None,
        };
        let rows = vec![(row("Scout").0, 2)];
        f.reply(Reply::Looks(vec![look.clone()]));
        f.reply(Reply::Characters(rows.clone()));
        assert_eq!(f.terror_difficulties("Scout"), None);
        f.on_select(SelectEvent::Play(0));
        f.resolve_play_difficulty(Some(0));
        assert!(matches!(f.outbox.pop(), Some(Cmd::HostTcpip { public: false, terror_zones: false, .. })));
        let Reply::Joined(mut game) = joined_fixture(GameTicket {
            address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2,
            game_name: String::new(), character: Some(("Scout".into(), 1)),
        }) else { unreachable!() };
        game.destination = ReturnTo::CharacterSelect;
        let generation = game.generation;
        f.reply(Reply::Joined(game));
        f.game_ended(generation, true);
        assert!(matches!(f.outbox.pop(), Some(Cmd::GameEnded { .. })));
        f.reply(Reply::GameReturned(worker::ReturnedGame::fixture(
            generation, ReturnTo::CharacterSelect, vec![look], rows,
        )));
        f.finish_worker_batch().expect("returned to the roster");
        f.select.tcpip = Some(TcpipMode { public: true, online: false });
        f.on_select(SelectEvent::EnterPlay(0));
        assert_eq!(f.terror_difficulties("Scout"), None);
        assert!(!f.terror_zones);
        f.terror_zones = true;
        f.resolve_play_difficulty(Some(2));
        assert!(matches!(f.outbox.as_slice(), [Cmd::HostTcpip { public: true, terror_zones: false, .. }]));
    }

    #[test]
    fn offline_stage_follows_tcpip_rows_late_looks_and_return() {
        let mut f = Frontend::tcpip(false, tcpip::DEFAULT_PORT);
        f.reply(Reply::Characters(vec![row("Ab"), (row("Cd").0, 2)]));
        assert_eq!((f.screen, f.select.roster()), (Screen::Select, RosterTab::Offline));
        assert_eq!(f.offline_rows, [row("Ab").0, row("Cd").0]);
        f.select.selected = Some(1);
        assert_eq!(f.select_stage_input(), None);
        let mut look = worker::Look {
            name: "Cd".into(), class: 1, appearance: [0xff; 11], colors: [0xff; 11], worn: Vec::new(), native_terror: None, confirmed_act: None,
        };
        f.reply(Reply::Looks(vec![look.clone()]));
        assert_eq!(f.select_stage_input(), Some(("Cd", None)));
        f.select.selected = Some(0);
        assert_eq!(f.select_stage_input(), None, "no look for the selected row");
        f.on_select(SelectEvent::Play(1));
        f.resolve_play_difficulty(Some(2));
        assert!(matches!(f.outbox.as_slice(), [Cmd::HostTcpip { .. }]));
        f.outbox.clear();
        let Reply::Joined(mut game) = joined_fixture(GameTicket {
            address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2,
            game_name: String::new(), character: Some(("Cd".into(), 1)),
        }) else { unreachable!() };
        game.destination = ReturnTo::CharacterSelect;
        f.reply(Reply::Joined(game));
        f.game_ended(GameGeneration::fixture(1), true);
        look.colors[0] = 3;
        look.appearance[5] = 0x35;
        look.worn = vec![("oba".into(), "rarm".into())];
        f.reply(Reply::GameReturned(worker::ReturnedGame::fixture(
            GameGeneration::fixture(2), ReturnTo::CharacterSelect, vec![look.clone()], vec![row("Cd")],
        )));
        assert!(f.finish_worker_batch().is_none());
        assert!(f.stage_looks()[0].worn.is_empty());
        f.reply(Reply::GameReturned(worker::ReturnedGame::fixture(
            GameGeneration::fixture(1), ReturnTo::CharacterSelect, vec![look], vec![row("Cd"), row("Ab")],
        )));
        assert_eq!(f.stage_looks()[0].colors[0], 0xff);
        assert!(f.stage_looks()[0].worn.is_empty());
        f.finish_worker_batch().expect("TCP/IP return");
        assert_eq!(f.offline_rows[0].name, "Cd");
        assert_eq!(f.select.selected, Some(0));
        assert_eq!(f.select_stage_input(), Some(("Cd", None)));
        assert_eq!(f.stage_looks()[0].colors[0], 3);
        assert_eq!(f.stage_looks()[0].worn, [("oba".to_owned(), "rarm".to_owned())]);
        f.reply(Reply::Characters(Vec::new()));
        assert_eq!(f.select_stage_input(), None, "removed row");
    }

    #[test]
    fn offline_tab_redraw_only_on_committed_switch() {
        let mut f = Frontend::default();
        reply_roster(&mut f, &[("OnlineHero", 4, None)]);
        f.select.selected = Some(0);
        let online = f.select.roster();
        assert!(!f.needs_roster_redraw(online));

        // Seed the tab without scanning local saves. The first visit has no saved selection.
        f.select.set_roster(RosterTab::Offline);
        assert!(f.needs_roster_redraw(online));
        let offline = f.select.roster();
        assert!(!f.needs_roster_redraw(offline));
        f.busy = true;
        f.on_select(SelectEvent::Roster(RosterTab::Online));
        assert!(!f.needs_roster_redraw(offline), "blocked switch");
        f.busy = false;
        f.on_select(SelectEvent::Roster(RosterTab::Online));
        assert_eq!(f.select_stage_input(), Some(("OnlineHero", None)));
        assert!(f.needs_roster_redraw(offline), "old list would cover the restored hero");
        assert!(!f.needs_roster_redraw(online), "next frame");
    }

    #[test]
    fn offline_stage_isolates_same_name_on_connected_tabs() {
        let mut f = Frontend::default();
        let act = ConfirmedAct::from_world_index(4);
        reply_roster(&mut f, &[("Shared", 4, act)]);
        f.select.selected = Some(0);
        f.offline_rows = vec![row("Shared").0];
        f.select.set_roster(RosterTab::Offline);
        f.select.selected = Some(0);
        assert!(f.stage_looks().is_empty());
        assert_eq!(f.select_stage_input(), None);
        f.nearby_looks = f.looks.clone();
        assert_eq!(f.select_stage_input(), None, "stale class");
        f.nearby_looks[0].class = 1;
        f.nearby_looks[0].confirmed_act = None;
        assert_eq!(f.select_stage_input(), Some(("Shared", None)));
        assert_eq!(f.stage_looks()[0].class, 1);
        f.on_select(SelectEvent::Roster(RosterTab::Online));
        assert_eq!(f.select_stage_input(), Some(("Shared", act)));
        assert_eq!(f.stage_looks()[0].class, 4);
    }

    #[test]
    fn offline_tab_restores_online_selection_and_cannot_send_realm_actions() {
        let mut f = Frontend::default();
        f.screen = Screen::Select;
        f.busy = false;
        f.rows = vec![row("First"), row("Second")];
        f.select.selected = Some(1);

        f.on_select(SelectEvent::Roster(RosterTab::Offline));
        assert_eq!(f.select.roster(), RosterTab::Offline);
        assert_eq!(f.select.selected, None);
        for event in [SelectEvent::Play(0), SelectEvent::Lobby(0), SelectEvent::Create, SelectEvent::Delete(0), SelectEvent::Convert(0)] {
            f.on_select(event);
        }
        assert!(f.outbox.is_empty() && f.private_play.is_none());
        assert_eq!(f.screen, Screen::Select);
        f.on_select(SelectEvent::Roster(RosterTab::Online));
        assert_eq!(f.select.roster(), RosterTab::Online);
        assert_eq!(f.select.selected, Some(1));
        assert_eq!(f.rows.len(), 2);
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "requires installed D2R CASC assets for the realm UI"]
    fn offline_roster_populated_row_click_restores_online_selection() {
        use d2r_ui::draw::Rect;
        use d2r_ui::frontend::tree;
        use d2r_ui::jsonc::xy_of;
        use d2r_ui::ui::id;

        let reader = GameReader::new().expect("installed D2R CASC archives (D2R_GAME)");
        let mut overlay = Overlay::new(Box::new(reader), None).expect("installed realm UI assets");
        overlay.assets.set_large_font(false);
        crate::ui::menu::configure_realm(&mut overlay);
        let layouts = Layouts::load(&overlay.assets).expect("installed realm layouts");

        let mut front = Frontend {
            screen: Screen::Select,
            busy: false,
            rows: vec![row("OnlineFirst"), row("OnlineSecond"), row("OnlinePrior")],
            offline_rows: vec![row("LocalFirst").0, row("LocalSecond").0],
            ..Frontend::default()
        };
        front.select.selected = Some(2);

        let (w, h) = (1920, 1080);
        let idle = Input {
            cursor: [-1., -1.],
            dt: 1. / 60.,
            ..Input::default()
        };
        let mut offline_row = [0.; 2];
        let mut online_tab = [0.; 2];
        overlay.custom(&idle, w, h, |ui| {
            let select = &layouts.select;
            let list = select.index("CharacterList").expect("character list");
            let template = select
                .index_in(list, "CharacterTemplate")
                .expect("row template");
            let row_height = ui.px(select.nodes[template].size[1]);
            let view = tree::rect(ui, &select.nodes[list], [0., 0.]);
            let second =
                Rect::new(view.x, view.y + row_height, view.w, row_height).intersect(&view);
            assert!(
                second.w > 0. && second.h > 0.,
                "second roster row is visible"
            );
            offline_row = second.center();

            let tabs = select.get("Tabs").expect("roster tabs");
            let [tab_w, tab_h] = xy_of(tabs.fields.get("tabSize"));
            assert!(tab_w > 0. && tab_h > 0., "Online tab is visible");
            let [x, y] = tree::origin(ui, tabs, [0., 0.]);
            online_tab = Rect::new(x, y, ui.px(tab_w), ui.px(tab_h)).center();

            front.draw(ui, &layouts, &[]);
        });
        assert_eq!(
            (front.select.roster(), front.select.selected),
            (RosterTab::Online, Some(2))
        );

        // Seed the Offline tab directly so the test never scans for the user's local saves.
        front.select.set_roster(RosterTab::Offline);
        let mut frame = |front: &mut Frontend, input: &Input| {
            let drawn_tab = front.select.roster();
            let mut active = None;
            let output = overlay.custom(input, w, h, |ui| {
                front.draw(ui, &layouts, &[]);
                active = ui.st.active;
            });
            (output.consumed, active, front.needs_roster_redraw(drawn_tab))
        };
        assert!(!frame(&mut front, &idle).2);
        assert_eq!(front.select.selected, Some(0));

        let row_release = Input {
            cursor: offline_row,
            released: true,
            ..idle.clone()
        };
        assert_eq!(frame(&mut front, &row_release), (false, None, false));
        assert_eq!(front.select.selected, Some(0), "release without a press");

        for (cursor, widget, before, after) in [
            (
                offline_row,
                id(&["frontend/select/row", "1"]),
                (RosterTab::Offline, Some(0)),
                (RosterTab::Offline, Some(1)),
            ),
            (
                online_tab,
                id(&["frontend/select", "Tabs", "0"]),
                (RosterTab::Offline, Some(1)),
                (RosterTab::Online, Some(2)),
            ),
        ] {
            let press = Input {
                cursor,
                down: true,
                pressed: true,
                ..idle.clone()
            };
            assert_eq!(frame(&mut front, &press), (true, Some(widget), false));
            assert_eq!(
                (front.select.roster(), front.select.selected),
                before,
                "selection on press"
            );
            let release = Input {
                cursor,
                released: true,
                ..idle.clone()
            };
            assert_eq!(frame(&mut front, &release), (true, None, before.0 != after.0));
            assert_eq!(
                (front.select.roster(), front.select.selected),
                after,
                "selection on release"
            );
        }

        assert!(!frame(&mut front, &idle).2, "the fresh Online list can present");
        assert_eq!(
            front
                .select
                .selected
                .and_then(|i| front.rows.get(i))
                .map(|(r, _)| r.name.as_str()),
            Some("OnlinePrior")
        );
        assert!(front.outbox.is_empty() && front.private_play.is_none());
    }

    #[test]
    fn the_realm_motd_is_stored_apart_from_the_news_motd() {
        let mut f = Frontend::default();
        f.reply(Reply::Motd("news".into()));
        f.reply(Reply::RealmMotd("realm text".into()));
        assert_eq!((f.select.motd.as_str(), f.realm_motd.as_deref()), ("news", Some("realm text")));
    }

    fn reply_roster(f: &mut Frontend, roster: &[(&str, u8, Option<ConfirmedAct>)]) {
        let looks = roster.iter().map(|&(name, class, confirmed_act)| worker::Look {
            name: name.into(), class, appearance: [0xff; 11], colors: [0xff; 11], worn: Vec::new(), native_terror: None, confirmed_act,
        }).collect();
        let rows = roster.iter().map(|&(name, class, _)| {
            let mut entry = row(name);
            entry.0.class = class;
            entry
        }).collect();
        let before = (f.screen, f.busy, f.select.selected);
        f.reply(Reply::Looks(looks));
        assert_eq!((f.screen, f.busy, f.select.selected), before);
        f.reply(Reply::Characters(rows));
        assert_eq!((f.screen, f.busy), (Screen::Select, false));
    }

    fn submit_new_character(f: &mut Frontend, name: &str) {
        f.on_select(SelectEvent::Create);
        assert_eq!((f.screen, f.busy), (Screen::Create, false));
        let request = NewCharacter { name: name.into(), class: 1, hardcore: false, ladder: false, expansion: true, rotw: false };
        f.on_create(CreateEvent::Create(request.clone()));
        assert_eq!((f.screen, f.busy), (Screen::Create, true));
        assert!(matches!(f.outbox.as_slice(), [Cmd::CreateCharacter(sent)] if sent == &request));
        f.outbox.clear();
    }

    #[test]
    fn classic_create_events_keep_realm_flags_consistent() {
        use d2_bnet::mcp_client::char_flags;
        for class in 0..=6 {
            for expansion in [false, true] {
                let mut front = Frontend::default();
                front.screen = Screen::Create;
                front.busy = false;
                front.on_create(CreateEvent::Create(NewCharacter {
                    name: "Willow".into(), class, expansion, rotw: false, hardcore: true, ladder: true,
                }));
                let [Cmd::CreateCharacter(sent)] = front.outbox.as_slice() else { panic!("missing create command") };
                let expected = expansion || matches!(class, 5 | 6);
                assert_eq!((sent.class, sent.expansion), (class, expected));
                let edition = if expected { char_flags::EXPANSION } else { char_flags::CLASSIC };
                assert_eq!(worker::creation_flags(sent), edition | char_flags::HARDCORE | char_flags::LADDER);
            }
        }
    }

    #[test]
    fn new_character_create_selects_returned_name() {
        let older = ("Older", 4, ConfirmedAct::from_world_index(4));
        for (prior, submitted, returned) in [(false, "FirstHero", "fIRSTHero"), (true, "NextHero", "nEXTHero")] {
            let mut f = Frontend::default();
            let mut roster = if prior { vec![older] } else { Vec::new() };
            reply_roster(&mut f, &roster);
            if prior {
                f.select.selected = Some(0);
                assert_eq!(f.select_stage_input(), Some((older.0, older.2)));
            }
            submit_new_character(&mut f, submitted);
            let index = roster.len();
            roster.push((returned, 1, None));
            reply_roster(&mut f, &roster);
            assert_eq!(f.select.selected, Some(index));
            assert_eq!(f.rows[index].0.class, 1);
            let (name, act) = f.select_stage_input().expect("online hero");
            assert_eq!((name, act), (returned, None));
            assert!(f.looks.iter().any(|look| look.name == name && look.class == 1));
            assert_eq!(preview_act::stage_index(act), 0);
            assert!(f.pending_created_name.is_none() && f.outbox.is_empty());

            f.select.set_roster(RosterTab::Offline);
            f.select.selected = Some(0);
            assert_eq!(f.select_stage_input(), None);
        }
    }

    #[test]
    fn created_character_keeps_the_main_lobby_view_across_member_refreshes() {
        use d2r_ui::frontend::lobby::members::{Figure, LobbyMember};
        use lobby_capture::{Who, views};

        let mut f = Frontend::default();
        let prior = ("Prior", 1, ConfirmedAct::from_world_index(4));
        let other = ("Other", 1, None);
        reply_roster(&mut f, &[prior, other]);
        f.select.selected = Some(0);
        submit_new_character(&mut f, "willow");
        // Neither the old slot nor the last row identifies the new hero.
        reply_roster(&mut f, &[other, ("Willow", 1, None), prior]);
        let index = f.select.selected.expect("created row");
        assert_eq!(f.select_stage_input(), Some(("Willow", None)));
        f.on_select(SelectEvent::Lobby(index));
        assert!(matches!(f.outbox.pop(), Some(Cmd::ChooseCharacter(name)) if name == "Willow"));
        f.reply(Reply::CharacterChosen);
        assert!(matches!(f.outbox.as_slice(), [Cmd::ListGames]));

        let member = |user: &str, byte| LobbyMember {
            user: user.into(), statstring: vec![byte], ..Default::default()
        };
        f.reply(Reply::Lobby(worker::LobbyReply::Members(vec![member("Ash", 1), member("Elm", 2)])));
        // A membership update can arrive between layout and the stage request.
        f.lobby.members.capture_split = Some(7);
        for (view, user) in [None, Some("Ash"), Some("Elm")].into_iter().enumerate() {
            let rect = d2r_ui::draw::Rect { x: view as f32 * 40., y: 0., w: 40., h: 60. };
            f.lobby.members.figures.push(Figure { view, rect, user: user.map(String::from) });
        }
        let (_, initial) = views(&f).unwrap();
        assert_eq!(initial.len(), 3);
        assert_eq!(initial[2].who, Who::Member { user: "Elm", statstring: &[2] });

        f.reply(Reply::Lobby(worker::LobbyReply::Members(vec![member("Elm", 3), member("Oak", 4)])));
        let (split, next) = views(&f).unwrap();
        assert_eq!((split, next.len()), (7, 2));
        assert_eq!(next[0].view, 0);
        assert_eq!(next[0].who, Who::Own("Willow"));
        assert_eq!(next[1].view, 2);
        assert_eq!(next[1].who, Who::Member { user: "Elm", statstring: &[3] });
    }

    #[test]
    fn new_character_missing_from_refresh_does_not_select_an_unrelated_slot() {
        let mut f = Frontend::default();
        let prior = ("Prior", 4, ConfirmedAct::from_world_index(3));
        let other = ("Other", 2, None);
        let last = ("Last", 0, None);
        reply_roster(&mut f, &[prior, other, last]);
        f.select.selected = Some(0);
        submit_new_character(&mut f, "Missing");
        reply_roster(&mut f, &[other, prior, last]);
        assert_eq!(f.select.selected, Some(1));
        assert_eq!(f.select_stage_input(), Some((prior.0, prior.2)));
        assert!(f.pending_created_name.is_none() && f.outbox.is_empty());

        // If neither name survived, leave the normal default to CharacterSelect::draw.
        submit_new_character(&mut f, "Absent");
        reply_roster(&mut f, &[other, last]);
        assert_eq!(f.select.selected, None);
        assert_eq!(f.select_stage_input(), None);
        assert!(f.pending_created_name.is_none() && f.outbox.is_empty());
    }

    #[test]
    fn new_character_refusal_keeps_previous_selection() {
        let mut f = Frontend::default();
        reply_roster(&mut f, &[("Taken", 1, None), ("Chosen", 3, None)]);
        f.select.selected = Some(1);
        submit_new_character(&mut f, "taken");
        f.reply(Reply::Error("refused".into()));
        assert_eq!((f.screen, f.busy), (Screen::Create, false));
        assert!(f.notice.take().is_some() && f.pending_created_name.is_none());
        f.on_create(CreateEvent::Back);
        assert_eq!((f.screen, f.select.selected), (Screen::Select, Some(1)));
        assert_eq!(f.select_stage_input(), Some(("Chosen", None)));
        assert!(f.outbox.is_empty());
    }

    #[test]
    fn screens_follow_the_replies() {
        let mut f = Frontend::default();
        f.reply(Reply::Characters(vec![row("Ab"), row("Cd")]));
        assert_eq!((f.screen, f.busy), (Screen::Select, false));
        f.on_select(SelectEvent::Lobby(1));
        assert!(f.busy && matches!(f.outbox.pop(), Some(Cmd::ChooseCharacter(n)) if n == "Cd"));
        f.reply(Reply::CharacterChosen);
        assert_eq!((f.screen, f.lobby.tab), (Screen::Lobby, TAB_JOIN));
        assert!(matches!(f.outbox.pop(), Some(Cmd::ListGames)));
        f.reply(Reply::Error("refused".into()));
        assert!(!f.busy && f.notice.is_some());
        assert_eq!(f.chosen, Some(1));
        f.notice = None;
        f.reply(joined_fixture(GameTicket { address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2, game_name: "g".into(), character: Some(("Cd".into(), 1)) }));
        assert_eq!(f.screen, Screen::InGame);
        assert!(f.joined.take().is_some());
        f.game_ended(GameGeneration::fixture(1), true);
        assert_eq!(f.screen, Screen::Lobby);
        assert!(matches!(f.outbox.as_slice(), [Cmd::GameEnded { .. }]));
        f.outbox.clear();
        f.reply(returned_fixture(ReturnTo::Lobby));
        f.finish_worker_batch().expect("matching return");
        f.on_lobby(LobbyEvent::Exit);
        f.reply(Reply::Characters(vec![row("Ab")]));
        assert_eq!((f.screen, f.chosen), (Screen::Select, None));
        f.reply(Reply::Closed("gone".into(), Default::default()));
        assert_eq!(f.screen, Screen::Closed);
    }

    #[test]
    fn the_create_queue_and_the_join_waits() {
        let mut f = Frontend::default();
        f.reply(Reply::Characters(vec![row("Ab")]));
        f.on_select(SelectEvent::Lobby(0));
        f.reply(Reply::CharacterChosen);
        f.outbox.clear();
        // a queued create: the position moves, the start time stays, a cancel keeps the screen
        f.now = 10.;
        f.reply(Reply::Queued(None));
        f.now = 12.;
        f.reply(Reply::Queued(Some(3)));
        assert_eq!(f.queue, Some((10., Some(3))));
        f.reply(Reply::CreateCancelled);
        assert!(f.queue.is_none() && !f.busy && f.screen == Screen::Lobby);
        // a refused create clears the queue
        f.reply(Reply::Queued(Some(1)));
        f.reply(Reply::Error("full".into()));
        assert!(f.queue.is_none() && f.notice.is_some());
        f.notice = None;
        // join: the wait modal from the request until the game's D2GS logon
        f.on_lobby(LobbyEvent::Join { name: "g".into(), password: String::new() });
        assert_eq!(f.join_wait, Some(JoinModal::Wait));
        f.reply(joined_fixture(GameTicket { address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2, game_name: "g".into(), character: Some(("Ab".into(), 1)) }));
        assert_eq!((f.join_wait, f.screen), (Some(JoinModal::Wait), Screen::InGame));
        f.game_connected();
        assert_eq!(f.join_wait, None);
        f.game_ended(GameGeneration::fixture(1), true);
        assert_eq!((f.join_wait, f.screen), (None, Screen::Lobby));
        f.reply(returned_fixture(ReturnTo::Lobby));
        f.finish_worker_batch().expect("matching return");
        // a game process that ends before its D2GS logon: cannot connect
        f.reply(joined_fixture(GameTicket { address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2, game_name: "g".into(), character: Some(("Ab".into(), 1)) }));
        f.game_ended(GameGeneration::fixture(1), false);
        assert_eq!((f.join_wait, f.screen), (Some(JoinModal::CannotConnect), Screen::Lobby));
    }

    #[test]
    fn private_play_only_dispatches_a_confirmed_eligible_difficulty() {
        let mut f = Frontend::default();
        let mut dead = row("Dead");
        dead.0.hardcore = true;
        dead.0.dead = true;
        f.reply(Reply::Characters(vec![row("Normal"), (row("Nightmare").0, 1), dead]));
        f.on_select(SelectEvent::Play(2));
        assert!(f.private_play.is_none());
        // A Nightmare-unlocked character opens the modal; Hell and out-of-range choices are refused.
        f.on_select(SelectEvent::Play(1));
        f.resolve_play_difficulty(Some(2));
        f.resolve_play_difficulty(Some(255));
        assert!(f.outbox.is_empty() && !f.busy);
        f.resolve_play_difficulty(None);
        assert!(f.private_play.is_none() && f.outbox.is_empty() && f.screen == Screen::Select);

        f.on_select(SelectEvent::Play(1));
        // A roster reorder preserves the selected character, and the fresh max still gates the request.
        f.reply(Reply::Characters(vec![row("Nightmare"), row("Normal")]));
        f.resolve_play_difficulty(Some(1));
        assert!(f.outbox.is_empty() && f.select.selected == Some(0));
        f.reply(Reply::Characters(vec![(row("Nightmare").0, 1)]));
        f.resolve_play_difficulty(Some(1));
        f.resolve_play_difficulty(Some(0));
        assert!(matches!(f.outbox.as_slice(), [Cmd::PlayPrivate { character, difficulty: 1, .. }] if character == "Nightmare"));
        f.reply(Reply::Queued(Some(2)));
        assert!(f.busy && f.queue.is_some() && f.join_wait.is_none());
        f.reply(Reply::CreateCancelled);
        assert!(f.private_play.is_none() && f.queue.is_none() && !f.busy && f.screen == Screen::Select);

        f.outbox.clear();
        f.on_select(SelectEvent::Play(0));
        f.resolve_play_difficulty(Some(0));
        f.reply(Reply::Error("refused".into()));
        assert!(f.private_play.is_none() && !f.busy && f.notice.is_some() && f.screen == Screen::Select);
    }

    #[test]
    fn private_play_returns_to_a_fresh_roster_and_lobby_remains_available() {
        let mut f = Frontend::default();
        f.reply(Reply::Characters(vec![row("Ab"), (row("Cd").0, 2)]));
        f.on_select(SelectEvent::Play(1));
        f.resolve_play_difficulty(Some(2));
        f.outbox.clear();
        let Reply::Joined(mut game) = joined_fixture(GameTicket { address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2, game_name: String::new(), character: Some(("Cd".into(), 1)) }) else { unreachable!() };
        game.destination = ReturnTo::CharacterSelect;
        f.reply(Reply::Joined(game));
        assert_eq!((f.screen, f.join_wait), (Screen::InGame, Some(JoinModal::Wait)));
        f.joined.take();
        f.game_ended(GameGeneration::fixture(1), false);
        f.game_ended(GameGeneration::fixture(1), false);
        assert_eq!((f.screen, f.join_wait, f.busy), (Screen::Select, Some(JoinModal::CannotConnect), true));
        f.on_select(SelectEvent::Lobby(0));
        assert!(matches!(f.outbox.as_slice(), [Cmd::GameEnded { .. }]));
        f.reply(Reply::Characters(vec![(row("Cd").0, 2), row("Ab")]));
        assert_eq!((f.screen, f.select.selected, f.busy), (Screen::Select, Some(0), true));
        f.reply(returned_fixture(ReturnTo::CharacterSelect));
        f.finish_worker_batch().expect("matching private return");
        assert!(!f.busy);
        f.outbox.clear();
        f.join_wait = None;
        f.on_select(SelectEvent::Lobby(0));
        assert!(matches!(f.outbox.as_slice(), [Cmd::ChooseCharacter(name)] if name == "Cd"));
        f.outbox.clear();
        f.reply(Reply::CharacterChosen);
        assert_eq!((f.screen, f.lobby.tab), (Screen::Lobby, TAB_JOIN));
        assert!(matches!(f.outbox.as_slice(), [Cmd::ListGames]));
    }

    #[test]
    fn recovery_clears_a_pending_handoff_when_the_session_closes() {
        let mut f = Frontend { screen: Screen::Lobby, account: "account".into(), chosen: Some(0), ..Frontend::default() };
        f.rows.push(row("Ab"));
        f.on_lobby(LobbyEvent::Join { name: "g".into(), password: "fixture".into() });
        let ticket = GameTicket { address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2, game_name: "g".into(), character: Some(("Ab".into(), 1)) };
        f.reply(joined_fixture(ticket.clone()));
        f.reply(Reply::Closed("gone".into(), Default::default()));
        f.game_ended(GameGeneration::fixture(1), false);
        f.reply(joined_fixture(ticket));
        assert_eq!((f.screen, f.account.as_str(), f.chosen), (Screen::Closed, "account", None));
        assert!(f.joined.is_none() && f.join_wait.is_none() && f.queue.is_none() && f.outbox.is_empty());
        assert!(f.rows.is_empty() && f.games.is_empty() && f.details.is_none());
    }

    #[test]
    fn recovery_refreshes_once_without_replaying_a_join_after_game_exit() {
        let mut f = Frontend { screen: Screen::InGame, account: "account".into(), chosen: Some(0), ..Frontend::default() };
        f.return_fence.accept(GameKey { generation: GameGeneration::fixture(1), destination: ReturnTo::Lobby });
        f.lobby.join_password.set_text("fixture");
        f.outbox.push(Cmd::JoinGame { name: "g".into(), password: "fixture".into(), timing: None });
        f.game_ended(GameGeneration::fixture(1), false);
        f.game_ended(GameGeneration::fixture(1), false);
        assert_eq!((f.screen, f.account.as_str(), f.chosen), (Screen::Lobby, "account", Some(0)));
        assert_eq!(f.join_wait, Some(JoinModal::CannotConnect));
        assert!(f.lobby.join_password.is_empty());
        assert!(matches!(f.outbox.as_slice(), [Cmd::GameEnded { .. }]));
    }

    #[test]
    fn game_return_requires_matching_ack_and_closed_wins_the_batch() {
        let mut f = Frontend::default();
        for closed in [false, true] {
            f.screen = Screen::InGame;
            let key = GameKey { generation: GameGeneration::fixture(1), destination: ReturnTo::Lobby };
            assert!(f.return_fence.accept(key));
            f.game_ended(key.generation, true);
            f.reply(Reply::Games(Vec::new()));
            f.reply(Reply::Characters(vec![row("Ab")]));
            f.reply(returned_fixture(ReturnTo::CharacterSelect));
            assert!(f.busy && f.screen == Screen::Lobby && f.finish_worker_batch().is_none());
            f.reply(returned_fixture(ReturnTo::Lobby));
            if closed {
                f.reply(Reply::Closed("gone".into(), Default::default()));
                assert!(f.finish_worker_batch().is_none() && f.outbox.is_empty());
            } else {
                assert!(f.busy);
                assert_eq!(f.finish_worker_batch().map(|ready| ready.key()), Some((key.generation, key.destination)));
                assert!(matches!(f.outbox.as_slice(), [Cmd::GameEnded { .. }, Cmd::ListGames]));
                f.outbox.clear();
            }
        }
    }

    #[test]
    fn recovery_clears_a_selected_game_after_list_removal() {
        let mut f = Frontend { screen: Screen::Lobby, ..Frontend::default() };
        f.lobby.selected = Some("old game".into());
        f.lobby.join_name.set_text("Old Game");
        f.lobby.join_password.set_text("fixture");
        f.reply(Reply::Games(vec![GameRow { name: "other".into(), players: 1, ..Default::default() }]));
        assert!(f.lobby.selected.is_none() && f.lobby.join_name.is_empty() && f.lobby.join_password.is_empty());
        assert_eq!(f.games[0].name, "other");
    }

    #[test]
    fn rust_gateway_preflight_requires_one_explicit_online_host() {
        let check = |words: &[&str]| rust_gateway_options(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        for words in [
            &[][..],
            &["--server"],
            &["--server", "  "],
            &["--server", "--check"],
            &["--credentials-stdin", "--check", "out"],
            &["--server", "one.test", "--server", "two.test"],
            &["--server", "one.test", "--server-data", "d2r"],
            &["--server", "one.test", "--server-data-dir", "data"],
            &["--server", "one.test", "--server-exe", "local.exe"],
        ] {
            assert!(check(words).is_err(), "{words:?}");
        }
        let login = check(&["--server", "gateway.test"]).unwrap();
        assert_eq!(login.server, "gateway.test");
        assert!(!login.tcpip_game() && !login.credentials_stdin);
        let scripted = check(&["--server", "gateway.test", "--credentials-stdin", "--check", "out"]).unwrap();
        assert!(scripted.credentials_stdin);
        assert_eq!(scripted.check.as_deref(), Some(Path::new("out")));
    }

    #[test]
    fn realm_help_distinguishes_rules_from_server_data() {
        assert!(USAGE.contains("For 3.4 rules, add --d2r"));
        assert!(USAGE.contains("offline TCP/IP or a private Rust gateway"));
        assert!(USAGE.contains("--server-data d2r alone keeps 1.14d rules"));
    }

    #[test]
    fn native_realm_requires_an_explicit_interactive_gateway() {
        let check = |words: &[&str]| native_realm_options(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        for words in [
            &[][..],
            &["--server", ""],
            &["--server", "one", "--server", "two"],
            &["--server", "one", "--server-data", "d2r"],
            &["--server", "one", "--server-data-dir", "data"],
            &["--server", "one", "--server-exe", "local.exe"],
            &["--server", "one", "--credentials-stdin", "--check", "out"],
        ] {
            assert!(check(words).is_err(), "{words:?}");
        }
        let login = check(&["--server", "127.0.0.1"]);
        assert_eq!(login.is_ok(), cfg!(d2r_world_host));
        if let Ok(o) = login {
            assert_eq!(o.server, "127.0.0.1");
            assert!(!o.tcpip_game());
        }
    }

    #[test]
    fn d2r_preflight_requires_offline_tcpip_and_d2r_data() {
        let check = |words: &[&str]| d2r_options(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        for words in [
            &["--server", "realm.test"][..],
            &["--credentials-stdin"],
            &["--credentials-stdin", "--check", "dir"],
            &["--login-screen"],
            &["--create-account"],
            &["--server-data", "legacy"],
            &["--server-data", "legacy", "--server-data", "d2r"],
            &["--server-data", "unknown"],
            &["--server-exe"],
        ] {
            assert!(check(words).is_err(), "{words:?}");
        }
        let offline = check(&["--server-data", "d2r", "--server-exe", "a server.exe", "--server-data-dir", "game data"]);
        assert_eq!(offline.is_ok(), cfg!(d2r_world_host));
        if let Ok(o) = offline {
            assert!(o.tcpip_game());
            assert_eq!(o.tcpip.config().data_dir, PathBuf::from("game data"));
        }
    }

    #[test]
    fn options_need_the_credentials_pipe() {
        let a = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        // Without the pipe the window opens on the sign-in screen; the check still needs the pipe
        assert!(!options(&a(&["--server", "realm.test"])).unwrap().credentials_stdin);
        assert!(options(&a(&["--check", "d"])).is_err());
        assert!(options(&a(&["--login-screen"])).is_err());
        assert!(options(&a(&["--credentials-stdin", "--check", "d", "--login-screen", "--create-account"])).is_err());
        assert!(options(&a(&["--credentials-stdin", "--check", "d", "--login-screen"])).unwrap().login_screen);
        assert!(options(&a(&["--credentials-stdin", "--server", "192.0.2.1"])).is_err());
        assert!(options(&a(&["--password", "x", "--credentials-stdin"])).is_err());
        assert!(options(&a(&["--credentials-stdin", "--create-account"])).is_err(), "disposable accounts belong to the check");
        // The classic game files are gone; the client answers the PvPGN version check itself
        assert!(options(&a(&["--credentials-stdin", "--check", "d", "--classic-file", "a.exe"])).is_err());
    }

    #[test]
    fn realm_options_parse_and_validate_registration_flags() {
        let a = |w: &[&str]| w.iter().map(|s| s.to_string()).collect::<Vec<_>>();

        let o = options(&a(&[
            "--server", "realm.test",
            "--require-email",
            "--registration-url", "https://example.invalid/register",
        ])).expect("valid flags");
        assert!(o.require_email);
        assert_eq!(o.registration_url.as_deref(), Some("https://example.invalid/register"));

        let gw = rust_gateway_options(&a(&[
            "--server", "realm.test",
            "--require-email",
            "--registration-url", "https://example.invalid/register",
        ])).expect("gateway accepts flags");
        assert!(gw.require_email);
        assert_eq!(gw.registration_url.as_deref(), Some("https://example.invalid/register"));

        // Default leaves both disabled.
        let def = options(&a(&["--server", "realm.test"])).unwrap();
        assert!(!def.require_email && def.registration_url.is_none());

        // Duplicates, missing values, invalid URLs, and offline TCP/IP combinations are rejected.
        for bad in [
            &["--require-email"][..],
            &["--registration-url", "https://example.invalid/register"],
            &["--server", "realm.test", "--require-email", "--require-email"],
            &["--server", "realm.test", "--registration-url"],
            &["--server", "realm.test", "--registration-url", "https://a.invalid", "--registration-url", "https://b.invalid"],
            &["--server", "realm.test", "--registration-url", "http://example.invalid/register"],
            &["--server", "realm.test", "--registration-url", "file:///C:/Windows/calc.exe"],
            &["--server", "realm.test", "--registration-url", "javascript:alert(1)"],
            &["--server", "realm.test", "--registration-url", "https://"],
            &["--server", "realm.test", "--registration-url", "https://example.invalid/a b"],
        ] {
            assert!(options(&a(bad)).is_err(), "expected error for {bad:?}");
        }
        assert!(d2r_options(&a(&["--require-email"])).is_err());
        assert!(d2r_options(&a(&["--registration-url", "https://example.invalid/register"])).is_err());
    }

    #[test]
    fn check_names_are_letters() {
        let mut seed = 12345;
        let n = letters(&mut seed, 10);
        assert!(n.len() == 10 && n.chars().all(|c| c.is_ascii_alphabetic()) && n.chars().next().unwrap().is_ascii_uppercase());
    }

    #[test]
    fn enter_play_launches_normal_only_and_opens_modal_for_nightmare() {
        let mut f = Frontend::default();
        f.reply(Reply::Characters(vec![row("NormalHero"), (row("NightmareHero").0, 1)]));
        // Normal-only character: mouse Play and keyboard Enter both start Normal (difficulty 0) without the modal.
        f.on_select(SelectEvent::Play(0));
        assert!(matches!(f.outbox.as_slice(), [Cmd::PlayPrivate { difficulty: 0, .. }]), "Play: {:?}", f.outbox);
        f.outbox.clear();
        f.private_play = None;
        f.busy = false;
        f.join_wait = None;
        f.on_select(SelectEvent::EnterPlay(0));
        assert!(
            matches!(f.outbox.as_slice(), [Cmd::PlayPrivate { character, difficulty: 0, .. }] if character == "NormalHero"),
            "Normal-only Enter must launch directly: {:?}",
            f.outbox
        );
        // Reset state, test Nightmare-unlocked character: EnterPlay opens Difficulty Modal (PrivatePlay::Picking).
        f.outbox.clear();
        f.private_play = None;
        f.busy = false;
        f.join_wait = None;
        f.on_select(SelectEvent::EnterPlay(1));
        assert!(f.outbox.is_empty(), "Nightmare character Enter must open Difficulty Modal before launching");
        assert!(matches!(f.private_play, Some(PrivatePlay::Picking(ref n)) if n == "NightmareHero"));
        // Escape cleanly closes Difficulty Modal back to Character Select.
        f.resolve_play_difficulty(None);
        assert!(f.private_play.is_none() && f.screen == Screen::Select);
    }

    #[test]
    fn star_prompt_never_triggers_inside_realm_window() {
        let embedded = include_str!("realm_ui/embedded.rs");
        assert!(
            !embedded.contains("after_client_exit") && !embedded.contains("after_game"),
            "embedded gameplay return must only record played_game, never show the star prompt",
        );
        assert!(
            embedded.contains("app.record_game_completed()"),
            "embedded gameplay completion must mark played_game for client exit",
        );
    }

    #[test]
    fn rotw_off_locks_edition_three_roster_rows_hides_upgrade_and_blocks_realm_warlock() {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};

        let make_tcpip = || {
            let mut f = Frontend::tcpip(false, tcpip::DEFAULT_PORT);
            let rows = vec![
                (CharacterRow { name: "ExpHero".into(), class: 1, level: 81, expansion: true, ..Default::default() }, 2),
                (CharacterRow { name: "RotwHero".into(), class: 7, level: 42, expansion: true, ..Default::default() }, 1),
                (CharacterRow { name: "RotwSorc".into(), class: 1, level: 55, expansion: true, ..Default::default() }, 1),
                (CharacterRow { name: "ClassicHero".into(), class: 4, level: 30, expansion: false, ..Default::default() }, 0),
            ];
            f.apply_reply(Reply::Characters(rows));
            f.busy = false;
            f.offline_editions = vec![Some(EXPANSION), Some(WARLOCK), Some(WARLOCK), Some(CLASSIC)];
            f
        };

        // With RotW OFF: edition-3 rows (both Warlock and non-Warlock classes) are locked;
        // Classic and Expansion stay unlocked; Expansion upgrade to RotW is hidden.
        crate::ruleset::override_rotw_for_thread(Some(false));
        let mut f = make_tcpip();
        assert!(!f.is_row_rotw_locked(0));
        assert!(f.is_row_rotw_locked(1));
        assert!(f.is_row_rotw_locked(2));
        assert!(!f.is_row_rotw_locked(3));
        assert_eq!(f.first_unlocked_row(4), Some(0));

        // Convert buttons: Classic -> Expansion stays enabled; Expansion -> RotW is hidden.
        let conv_off = Frontend::compute_tcpip_convertible(&f.offline_rows, &f.offline_editions);
        assert_eq!(conv_off, vec![false, false, false, true]);

        // Clicking, playing, joining, or converting a locked RotW row refuses with ROTW_UNAVAILABLE.
        for ev in [
            SelectEvent::Select(1),
            SelectEvent::Play(1),
            SelectEvent::EnterPlay(2),
            SelectEvent::Join(1),
            SelectEvent::Convert(1),
        ] {
            f.notice = None;
            f.outbox.clear();
            f.private_play = None;
            f.tcpip_join = None;
            f.on_select(ev);
            assert!(f.notice.is_some(), "locked RotW action must surface ROTW_UNAVAILABLE");
            assert!(f.outbox.is_empty(), "locked RotW action must emit no commands");
            assert!(f.private_play.is_none() && f.tcpip_join.is_none());
        }

        // Classic & Expansion rows remain playable and joinable.
        f.notice = None;
        f.on_select(SelectEvent::Join(0));
        assert!(f.tcpip_join.is_some());

        // Realm online roster: with RotW off, only edition-3 rows (bit 0x2000 or class 7) are locked;
        // Classic (1) and Expansion (2) rows remain selectable and playable.
        let mut online = Frontend::default();
        online.apply_reply(Reply::OnlineEditions(vec![Some(CLASSIC), Some(EXPANSION), Some(WARLOCK), Some(WARLOCK)]));
        online.apply_reply(Reply::Characters(vec![
            (CharacterRow { name: "RealmClassic".into(), class: 4, level: 25, expansion: false, ..Default::default() }, 0),
            (CharacterRow { name: "RealmExp".into(), class: 1, level: 80, expansion: true, ..Default::default() }, 2),
            (CharacterRow { name: "RealmRotwSorc".into(), class: 1, level: 70, expansion: true, ..Default::default() }, 2),
            (CharacterRow { name: "RealmWarlock".into(), class: 7, level: 60, expansion: true, ..Default::default() }, 1),
        ]));
        online.busy = false;
        assert!(!online.is_row_rotw_locked(0));
        assert!(!online.is_row_rotw_locked(1));
        assert!(online.is_row_rotw_locked(2));
        assert!(online.is_row_rotw_locked(3));
        assert_eq!(online.first_unlocked_row(4), Some(0));

        // Clicking or launching a locked native-realm edition-3 row refuses with ROTW_UNAVAILABLE.
        for ev in [SelectEvent::Select(2), SelectEvent::Play(2), SelectEvent::Lobby(3), SelectEvent::Convert(2)] {
            online.notice = None;
            online.outbox.clear();
            online.private_play = None;
            online.on_select(ev);
            assert!(online.notice.is_some(), "locked online RotW action must surface ROTW_UNAVAILABLE");
            assert!(online.outbox.is_empty());
        }
        // Selecting/lobby-entering an Expansion row on the native realm works with RotW off.
        online.notice = None;
        online.on_select(SelectEvent::Lobby(1));
        assert!(online.notice.is_none());
        assert!(matches!(online.outbox.as_slice(), [Cmd::ChooseCharacter(n)] if n == "RealmExp"));

        // Realm creator refuses Warlock (class 7) and rotw=true when RotW is off, but permits Expansion/Classic classes.
        let mut realm = Frontend::default();
        realm.screen = Screen::Create;
        realm.busy = false;
        realm.on_create(CreateEvent::Create(NewCharacter {
            name: "Ashveil".into(),
            class: 7,
            hardcore: false,
            ladder: false,
            expansion: true,
            rotw: true,
        }));
        assert!(realm.notice.is_some());
        assert!(realm.outbox.is_empty());

        realm.notice = None;
        realm.on_create(CreateEvent::Create(NewCharacter {
            name: "RotwSorc".into(),
            class: 1,
            hardcore: false,
            ladder: false,
            expansion: true,
            rotw: true,
        }));
        assert!(realm.notice.is_some());
        assert!(realm.outbox.is_empty());

        realm.notice = None;
        realm.on_create(CreateEvent::Create(NewCharacter {
            name: "SorcHero".into(),
            class: 1,
            hardcore: false,
            ladder: false,
            expansion: true,
            rotw: false,
        }));
        assert!(realm.notice.is_none());
        assert!(matches!(realm.outbox.as_slice(), [Cmd::CreateCharacter(c)] if c.class == 1 && !c.rotw));

        // With RotW ON: no row is locked, Expansion -> RotW convert is offered, and Warlock creation succeeds.
        crate::ruleset::override_rotw_for_thread(Some(true));
        let f_on = make_tcpip();
        assert!((0..4).all(|i| !f_on.is_row_rotw_locked(i)));
        let conv_on = Frontend::compute_tcpip_convertible(&f_on.offline_rows, &f_on.offline_editions);
        assert_eq!(conv_on, vec![true, false, false, true]);

        let mut realm_on = Frontend::default();
        realm_on.screen = Screen::Create;
        realm_on.busy = false;
        realm_on.on_create(CreateEvent::Create(NewCharacter {
            name: "Ashveil".into(),
            class: 7,
            hardcore: false,
            ladder: false,
            expansion: true,
            rotw: true,
        }));
        assert!(realm_on.notice.is_none());
        assert!(matches!(realm_on.outbox.as_slice(), [Cmd::CreateCharacter(c)] if c.class == 7 && c.rotw));
        crate::ruleset::override_rotw_for_thread(None);
    }

    #[test]
    fn online_native_realm_create_defaults_to_rotw_and_hides_when_unavailable() {
        // Native 3.4 online realm with RotW available: enables 3 editions and defaults to RotW (version 2).
        crate::ruleset::override_rotw_for_thread(Some(true));
        let mut online = Frontend { busy: false, ..Frontend::default() };
        online.open_create_screen(true);
        assert_eq!(online.screen, Screen::Create);
        assert!(online.create.rotw_enabled);
        assert_eq!(online.create.version, 2);
        assert_eq!(online.create.version_keys(), &["@Classic", "@Expansion", "@RotWLong"]);

        // Syncing while RotW turns off hides RotW, clamps version 2 -> 1, and clears Warlock selection.
        online.create.class = Some(7);
        online.sync_create_rotw(true, false);
        assert!(!online.create.rotw_enabled);
        assert_eq!(online.create.version, 1);
        assert_eq!(online.create.class, None);
        assert_eq!(online.create.version_keys(), &["@Classic", "@Expansion"]);

        // Native 3.4 online realm opened while RotW is unavailable: 2 editions only, defaults to Expansion (1).
        crate::ruleset::override_rotw_for_thread(Some(false));
        let mut no_rotw = Frontend { busy: false, ..Frontend::default() };
        no_rotw.open_create_screen(true);
        assert!(!no_rotw.create.rotw_enabled);
        assert_eq!(no_rotw.create.version, 1);
        assert_eq!(no_rotw.create.version_keys(), &["@Classic", "@Expansion"]);

        // Legacy 1.14d online realm (!native_realm): never enables RotW even when rotw_available() is true.
        crate::ruleset::override_rotw_for_thread(Some(true));
        let mut legacy = Frontend { busy: false, ..Frontend::default() };
        legacy.open_create_screen(false);
        assert!(!legacy.create.rotw_enabled);
        assert_eq!(legacy.create.version, 1);
        assert_eq!(legacy.create.version_keys(), &["@Classic", "@Expansion"]);
        crate::ruleset::override_rotw_for_thread(None);
    }

    #[test]
    fn online_create_hides_and_refuses_classic_when_profile_requires_expansion() {
        crate::ruleset::override_rotw_for_thread(Some(false));
        crate::ruleset::override_classic_for_thread(Some(false));
        let mut online = Frontend { busy: false, ..Frontend::default() };
        online.open_create_screen(true);
        assert!(!online.create.classic_enabled);
        assert_eq!(online.create.version, 1);
        assert_eq!(online.create.version_keys(), &["@Expansion"]);

        online.create.version = 0;
        online.sync_create_rotw(true, false);
        assert_eq!(online.create.version, 1);

        online.on_create(CreateEvent::Create(NewCharacter {
            name: "ClassicTry".into(),
            class: 1,
            hardcore: false,
            ladder: false,
            expansion: false,
            rotw: false,
        }));
        assert!(online.pending_created_name.is_none());
        assert!(online.notice.is_some());

        crate::ruleset::override_classic_for_thread(Some(true));
        let mut vanilla = Frontend { busy: false, ..Frontend::default() };
        vanilla.open_create_screen(true);
        assert!(vanilla.create.classic_enabled);
        assert_eq!(vanilla.create.version_keys(), &["@Classic", "@Expansion"]);
        crate::ruleset::override_classic_for_thread(None);
        crate::ruleset::override_rotw_for_thread(None);
    }

    #[test]
    fn online_tab_in_the_offline_window_queues_the_handoff_only_when_idle() {
        let online = || SelectEvent::Roster(RosterTab::Online);
        let idle = || Frontend { busy: false, ..Frontend::tcpip(false, tcpip::DEFAULT_PORT) };
        let mut f = idle();
        f.on_select(online());
        assert_eq!(f.host_events, [online()]);
        assert_eq!(f.select.roster(), RosterTab::Offline, "the tab itself never switches");

        let mut busy = Frontend { busy: true, ..idle() };
        busy.on_select(online());
        assert!(busy.host_events.is_empty());

        let mut starting = idle();
        starting.private_play = Some(PrivatePlay::Starting("Scout".into()));
        starting.on_select(online());
        assert!(starting.host_events.is_empty());
    }

    #[test]
    fn realm_mode_tabs_never_start_a_handoff() {
        let mut f = Frontend::default();
        assert!(f.select.tcpip.is_none());
        f.select.set_roster(RosterTab::Online);
        f.on_select(SelectEvent::Roster(RosterTab::Offline));
        f.on_select(SelectEvent::Roster(RosterTab::Online));
        assert!(f.host_events.is_empty());
    }

    #[test]
    fn preset_quic_defaults_apply_only_to_the_realm_the_preset_names() {
        let preset = online_preset::RealmPreset {
            name: String::new(),
            host: "realm.example.invalid".into(),
            port: None,
            rust_gateway: true,
            d2r: true,
            quic_only: true,
            ca_cert: Some("/opt/example/ca-root.pem".into()),
            spki_pins: vec!["11".repeat(32)],
        };
        let own = quic_defaults_for(Some(&preset), Some("REALM.example.invalid:6112")).unwrap().expect("the preset's realm");
        assert!(own.quic_only);
        assert_eq!(own.ca_cert.as_deref(), Some(std::path::Path::new("/opt/example/ca-root.pem")));
        assert_eq!(own.spki_pins, [[0x11; 32]]);
        assert_eq!(quic_defaults_for(Some(&preset), Some("other.example.invalid")), Ok(None));
        assert_eq!(quic_defaults_for(Some(&preset), Some("realm.example.invalid:7000")), Ok(None));
        assert_eq!(quic_defaults_for(Some(&preset), None), Ok(None));
        assert_eq!(quic_defaults_for(None, Some("realm.example.invalid")), Ok(None));
        let bad = online_preset::RealmPreset { spki_pins: vec!["zz".into()], ..preset };
        assert!(quic_defaults_for(Some(&bad), Some("realm.example.invalid")).is_err());
    }

    /// The brand's backdrop is the first quad of the frame under the sign-in form and under the account form.
    #[test]
    fn login_brand_draws_before_the_sign_in_and_account_forms() {
        use d2r_ui::assets::Sheet;
        use d2r_ui::frontend::brand::{Backdrop, FrontendBrand};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::UiState;
        // Fonts and layouts come from the installed game files, as in the other asset-backed tests
        if !matches!(d2r_assets::gamefiles::init_from_env(), Ok(Some(_))) {
            eprintln!("skipped: {} is not set", d2r_assets::gamefiles::ENV);
            return;
        }
        let assets = d2r_ui::assets::Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        assets.insert_sheet("brand/backdrop", Sheet::solid("backdrop", 64, 36, 1, [1, 2, 3, 255]));
        let brand = FrontendBrand::default().with_backdrop(Backdrop::new("brand/backdrop"));
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut frame = |stage: &mut login::LoginStage| {
            let input = Input::default();
            let mut state = UiState::default();
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
            stage.draw(&mut ui, &[]);
            ui.finish().0.quads
        };
        let mut sign_in = login::LoginStage::new(&assets, "realm.example.invalid", ClassicAuth::default(), None, login::LoginPolicy::default()).unwrap();
        sign_in.form.brand = brand.clone();
        let quads = frame(&mut sign_in);
        assert!(quads.len() > 1, "the form draws after the brand");
        assert_eq!(quads[0].dst, [0., 0., 1920., 1080.]);

        let mut account = login::LoginStage::new(&assets, "realm.example.invalid", ClassicAuth::default(), None, login::LoginPolicy::default()).unwrap();
        account.form.brand = brand;
        account.event(d2r_ui::frontend::login::LoginEvent::CreateAccount);
        assert!(account.account.open);
        let quads = frame(&mut account);
        assert!(quads.len() > 1, "the account form draws after the brand");
        assert_eq!(quads[0].dst, [0., 0., 1920., 1080.]);
    }

    #[test]
    fn usage_names_the_preset_flag_and_env() {
        for needle in ["--realm-preset", "D2R_REALM_PRESET", "D2R_REALM_SPKI_PINS"] {
            assert!(USAGE.contains(needle), "{needle}");
        }
    }

    fn sample_regions() -> Vec<RegionOption> {
        vec![
            RegionOption::auto(),
            RegionOption {
                id: Some("us-east".into()),
                label: "US East".into(),
                rtt_ms: Some(32),
                player_hosted: false,
                host_name: String::new(),
                free_seats: 64,
            },
            RegionOption {
                id: Some("comm-7".into()),
                label: "EU".into(),
                rtt_ms: Some(68),
                player_hosted: true,
                host_name: "Akara".into(),
                free_seats: 8,
            },
        ]
    }

    #[test]
    fn regions_reply_populates_lobby_and_play_difficulty_and_survives_lobby_open() {
        let regions = sample_regions();
        let mut f = Frontend::default();
        f.reply(Reply::Characters(vec![row("Hero")]));
        f.reply(Reply::Regions(regions.clone()));
        assert_eq!(f.regions, regions);
        assert_eq!(f.lobby.regions, regions);
        assert_eq!(f.play_difficulty.regions, regions);

        f.on_select(SelectEvent::Lobby(0));
        f.reply(Reply::CharacterChosen);
        assert_eq!((f.screen, f.lobby.tab), (Screen::Lobby, TAB_JOIN));
        assert_eq!(f.lobby.regions, regions);

        let key = GameKey { generation: GameGeneration::fixture(1), destination: ReturnTo::Lobby };
        f.screen = Screen::InGame;
        assert!(f.return_fence.accept(key));
        f.game_ended(key.generation, true);
        assert_eq!(f.screen, Screen::Lobby);
        assert_eq!(f.lobby.regions, regions);

        f.reply(Reply::Closed("signed out".into(), Default::default()));
        assert!(f.regions.is_empty());
        assert!(f.lobby.regions.is_empty());
        assert!(f.play_difficulty.regions.is_empty());
    }

    #[test]
    fn play_private_emits_auto_default_and_explicit_region_preferences() {
        let regions = sample_regions();

        let mut auto = Frontend::default();
        auto.reply(Reply::Characters(vec![(row("Hero").0, 2)]));
        auto.reply(Reply::Regions(regions.clone()));
        auto.on_select(SelectEvent::Play(0));
        auto.resolve_play_difficulty(Some(1));
        assert!(matches!(
            auto.outbox.as_slice(),
            [Cmd::PlayPrivate { character, difficulty: 1, region, .. }]
                if character == "Hero"
                    && *region == RegionPreference { preferred_region: None, allow_community: false }
        ));

        let mut official = Frontend::default();
        official.reply(Reply::Characters(vec![(row("Hero").0, 2)]));
        official.reply(Reply::Regions(regions.clone()));
        official.on_select(SelectEvent::Play(0));
        official.play_difficulty.selected_region = 1;
        official.resolve_play_difficulty(Some(2));
        assert!(matches!(
            official.outbox.as_slice(),
            [Cmd::PlayPrivate { character, difficulty: 2, region, .. }]
                if character == "Hero"
                    && *region == RegionPreference { preferred_region: Some("us-east".into()), allow_community: false }
        ));

        let mut community = Frontend::default();
        community.reply(Reply::Characters(vec![row("NormHero")]));
        community.reply(Reply::Regions(regions));
        community.on_select(SelectEvent::Play(0));
        assert!(matches!(community.private_play, Some(PrivatePlay::Picking(ref n)) if n == "NormHero"));
        assert!(community.outbox.is_empty());
        community.play_difficulty.selected_region = 2;
        community.resolve_play_difficulty(Some(0));
        assert!(matches!(
            community.outbox.as_slice(),
            [Cmd::PlayPrivate { character, difficulty: 0, region, .. }]
                if character == "NormHero"
                    && *region == RegionPreference { preferred_region: Some("comm-7".into()), allow_community: true }
        ));
    }

    #[test]
    fn lobby_create_game_emits_selected_official_and_community_regions() {
        let mut f = Frontend::default();
        f.reply(Reply::Characters(vec![(row("Hero").0, 2)]));
        f.reply(Reply::Regions(sample_regions()));
        f.on_select(SelectEvent::Lobby(0));
        f.reply(Reply::CharacterChosen);
        f.outbox.clear();
        f.lobby.game_name.set_text("baal-01");

        let auto_req = f.lobby.create_request_for(2).expect("auto request");
        f.on_lobby(LobbyEvent::Create(auto_req));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::CreateGame(g)] if g.preferred_region.is_none() && !g.allow_community
        ));

        f.outbox.clear();
        f.busy = false;
        f.lobby.selected_region = 1;
        let official_req = f.lobby.create_request_for(2).expect("official request");
        f.on_lobby(LobbyEvent::Create(official_req));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::CreateGame(g)] if g.preferred_region.as_deref() == Some("us-east") && !g.allow_community
        ));

        f.outbox.clear();
        f.busy = false;
        f.lobby.selected_region = 2;
        let community_req = f.lobby.create_request_for(2).expect("community request");
        f.on_lobby(LobbyEvent::Create(community_req));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::CreateGame(g)] if g.preferred_region.as_deref() == Some("comm-7") && g.allow_community
        ));
    }

    #[test]
    fn offline_and_tcpip_modes_ignore_and_clear_online_regions() {
        let regions = sample_regions();

        let mut tcp = Frontend::tcpip(false, tcpip::DEFAULT_PORT);
        tcp.reply(Reply::Characters(vec![row("LocalHero")]));
        tcp.reply(Reply::Regions(regions.clone()));
        assert!(tcp.regions.is_empty());
        assert!(tcp.lobby.regions.is_empty());
        assert!(tcp.play_difficulty.regions.is_empty());
        assert!(!tcp.show_play_regions());
        tcp.on_select(SelectEvent::Play(0));
        assert!(matches!(
            tcp.outbox.as_slice(),
            [Cmd::HostTcpip { character, difficulty: 0, public: false, .. }] if character == "LocalHero"
        ));

        let mut online = Frontend::default();
        online.reply(Reply::Characters(vec![row("RealmHero")]));
        online.reply(Reply::Regions(regions.clone()));
        assert!(online.show_play_regions());
        online.on_select(SelectEvent::Roster(RosterTab::Offline));
        assert!(online.lobby.regions.is_empty());
        assert!(online.play_difficulty.regions.is_empty());
        assert!(!online.show_play_regions());
        online.on_select(SelectEvent::Roster(RosterTab::Online));
        assert!(online.show_play_regions());
        assert_eq!(online.lobby.regions, regions);
        assert_eq!(online.play_difficulty.regions, regions);
    }

    fn temp_region_dir(tag: &str) -> PathBuf {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "d2r-client-realm-region-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn persisted_region_survives_game_return_char_switch_reorder_and_restart() {
        let dir = temp_region_dir("persist-flow");
        let regions = sample_regions();

        let mut f = Frontend::default();
        f.bind_region_store(dir.clone(), "realm-persist.test");
        f.reply(Reply::Characters(vec![(row("HeroA").0, 2), (row("HeroB").0, 2)]));
        f.reply(Reply::Regions(regions.clone()));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (0, 0));

        // Pick community node on Lobby Create Game; both Lobby and Play Private sync and persist.
        f.on_select(SelectEvent::Lobby(0));
        f.reply(Reply::CharacterChosen);
        f.lobby.selected_region = 2;
        f.sync_region_change_from_dropdown(true, 0);
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (2, 2));
        assert_eq!(region_store::load(&dir, "realm-persist.test"), Some("comm-7".into()));

        f.outbox.clear();
        f.lobby.game_name.set_text("persist-01");
        let req = f.lobby.create_request_for(2).expect("create request");
        f.on_lobby(LobbyEvent::Create(req));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::CreateGame(g)] if g.preferred_region.as_deref() == Some("comm-7") && g.allow_community
        ));

        // Returning from a Lobby game recreates Lobby and restores the saved region.
        let key = GameKey { generation: GameGeneration::fixture(1), destination: ReturnTo::Lobby };
        f.screen = Screen::InGame;
        assert!(f.return_fence.accept(key));
        f.game_ended(key.generation, true);
        assert_eq!(f.screen, Screen::Lobby);
        assert_eq!(f.lobby.selected_region, 2);
        assert_eq!(f.lobby.selected_region_preference(), (Some("comm-7".into()), true));

        // Switching characters and re-entering Lobby keeps the saved region.
        f.return_fence = ReturnFence::default();
        f.busy = false;
        f.on_lobby(LobbyEvent::Exit);
        f.reply(Reply::Characters(vec![(row("HeroA").0, 2), (row("HeroB").0, 2)]));
        f.on_select(SelectEvent::Lobby(1));
        f.reply(Reply::CharacterChosen);
        assert_eq!(f.lobby.selected_region, 2);

        // Toggling Offline and back to Online keeps the saved region on both screens.
        f.on_lobby(LobbyEvent::Exit);
        f.reply(Reply::Characters(vec![(row("HeroA").0, 2), (row("HeroB").0, 2)]));
        f.on_select(SelectEvent::Roster(RosterTab::Offline));
        assert!(f.lobby.regions.is_empty() && f.play_difficulty.regions.is_empty());
        f.on_select(SelectEvent::Roster(RosterTab::Online));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (2, 2));

        // Reordered catalog tracks by region_id rather than dropdown index.
        let reordered = vec![regions[0].clone(), regions[2].clone(), regions[1].clone()];
        f.reply(Reply::Regions(reordered));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (1, 1));
        assert_eq!(f.lobby.selected_region_preference(), (Some("comm-7".into()), true));
        assert_eq!(f.play_difficulty.selected_preference(), (Some("comm-7".into()), true));

        // Reconnect after Reply::Closed preserves store and restores saved region on next catalog.
        f.reply(Reply::Closed("connection lost".into(), Default::default()));
        f.clear_regions();
        f.screen = Screen::Connecting;
        f.reply(Reply::Account("acct".into()));
        f.reply(Reply::Characters(vec![(row("HeroA").0, 2)]));
        f.reply(Reply::Regions(regions.clone()));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (2, 2));

        // Full client restart + re-login loads persisted region from disk (case/default-port normalized).
        let mut restarted = Frontend::default();
        restarted.bind_region_store(dir.clone(), "REALM-PERSIST.TEST:6112");
        restarted.reply(Reply::Characters(vec![(row("HeroA").0, 2)]));
        restarted.reply(Reply::Regions(regions));
        assert_eq!((restarted.lobby.selected_region, restarted.play_difficulty.selected_region), (2, 2));
        assert_eq!(restarted.play_difficulty.selected_preference(), (Some("comm-7".into()), true));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lobby_and_play_private_sync_and_explicit_auto_overwrites_saved_preference() {
        let dir = temp_region_dir("sync-auto");
        let regions = sample_regions();

        let mut f = Frontend::default();
        f.bind_region_store(dir.clone(), "realm-sync.test");
        f.reply(Reply::Characters(vec![(row("Hero").0, 2)]));
        f.reply(Reply::Regions(regions.clone()));

        // Picking official region on Play Private immediately updates Lobby and disk.
        f.play_difficulty.selected_region = 1;
        f.sync_region_change_from_dropdown(false, 0);
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (1, 1));
        assert_eq!(region_store::load(&dir, "realm-sync.test"), Some("us-east".into()));
        assert_eq!(f.play_difficulty.selected_preference(), (Some("us-east".into()), false));

        // Picking community region on Lobby immediately updates Play Private and disk.
        f.lobby.selected_region = 2;
        f.sync_region_change_from_dropdown(true, 1);
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (2, 2));
        assert_eq!(region_store::load(&dir, "realm-sync.test"), Some("comm-7".into()));

        // Explicit user pick of Auto (0) overwrites saved preference to None on disk.
        f.play_difficulty.selected_region = 0;
        f.sync_region_change_from_dropdown(false, 2);
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (0, 0));
        assert_eq!(region_store::load(&dir, "realm-sync.test"), None);

        // Fresh catalog and fresh Frontend restart both stay on Auto.
        f.reply(Reply::Regions(regions.clone()));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (0, 0));

        let mut restarted = Frontend::default();
        restarted.bind_region_store(dir.clone(), "realm-sync.test");
        restarted.reply(Reply::Characters(vec![(row("Hero").0, 2)]));
        restarted.reply(Reply::Regions(regions));
        assert_eq!((restarted.lobby.selected_region, restarted.play_difficulty.selected_region), (0, 0));
        assert_eq!(restarted.lobby.selected_region_preference(), (None, false));
        assert_eq!(restarted.play_difficulty.selected_preference(), (None, false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn offline_saved_community_node_falls_back_to_auto_without_clobbering_then_reselects() {
        let dir = temp_region_dir("offline-node");
        let regions = sample_regions();
        let without_comm = vec![regions[0].clone(), regions[1].clone()];

        region_store::save(&dir, "realm-node.test", Some("comm-7")).expect("seed saved node");

        let mut f = Frontend::default();
        f.bind_region_store(dir.clone(), "realm-node.test");
        f.reply(Reply::Characters(vec![(row("Hero").0, 2)]));

        // Before first catalog arrives, Play Private sends Auto without clobbering disk.
        f.on_select(SelectEvent::Play(0));
        f.resolve_play_difficulty(Some(1));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::PlayPrivate { region, .. }]
                if *region == RegionPreference { preferred_region: None, allow_community: false }
        ));
        assert_eq!(region_store::load(&dir, "realm-node.test"), Some("comm-7".into()));
        f.outbox.clear();
        f.private_play = None;
        f.busy = false;

        // Catalog without comm-7 shows Auto (0) cleanly without clobbering saved preference.
        f.reply(Reply::Regions(without_comm.clone()));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (0, 0));
        assert_eq!(f.play_difficulty.selected_preference(), (None, false));
        assert_eq!(f.lobby.selected_region_preference(), (None, false));

        f.on_select(SelectEvent::Play(0));
        f.resolve_play_difficulty(Some(2));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::PlayPrivate { region, .. }]
                if *region == RegionPreference { preferred_region: None, allow_community: false }
        ));
        assert_eq!(region_store::load(&dir, "realm-node.test"), Some("comm-7".into()));
        f.outbox.clear();
        f.private_play = None;
        f.busy = false;

        f.on_select(SelectEvent::Lobby(0));
        f.reply(Reply::CharacterChosen);
        f.outbox.clear();
        f.lobby.game_name.set_text("fallback-01");
        let req = f.lobby.create_request_for(2).expect("fallback lobby create");
        f.on_lobby(LobbyEvent::Create(req));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::CreateGame(g)] if g.preferred_region.is_none() && !g.allow_community
        ));
        assert_eq!(region_store::load(&dir, "realm-node.test"), Some("comm-7".into()));

        // When comm-7 comes back in a later catalog refresh, both dropdowns auto-reselect it.
        f.reply(Reply::Regions(regions.clone()));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (2, 2));
        assert_eq!(f.lobby.selected_region_preference(), (Some("comm-7".into()), true));
        assert_eq!(f.play_difficulty.selected_preference(), (Some("comm-7".into()), true));

        // If the user explicitly picks another region while comm-7 is offline, disk updates to the new choice.
        f.reply(Reply::Regions(without_comm));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (0, 0));
        f.lobby.selected_region = 1;
        f.sync_region_change_from_dropdown(true, 0);
        assert_eq!(region_store::load(&dir, "realm-node.test"), Some("us-east".into()));
        f.reply(Reply::Regions(regions));
        assert_eq!((f.lobby.selected_region, f.play_difficulty.selected_region), (1, 1));
        assert_eq!(f.lobby.selected_region_preference(), (Some("us-east".into()), false));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn stage_render_extent_preserves_native_and_enforces_runtime_limits() {
        use crate::presentation::window::{
            RUNTIME_MAX_ASPECT_DEN, RUNTIME_MAX_ASPECT_NUM, RUNTIME_MAX_DIM, RUNTIME_MAX_PIXELS, RUNTIME_MIN_DIM,
        };
        let assert_valid = |e: [u32; 2]| {
            assert!(e[0] >= RUNTIME_MIN_DIM && e[0] <= RUNTIME_MAX_DIM && e[1] >= RUNTIME_MIN_DIM && e[1] <= RUNTIME_MAX_DIM, "bounds {e:?}");
            assert!(u64::from(e[0]) * u64::from(e[1]) <= RUNTIME_MAX_PIXELS, "pixels {e:?}");
            assert!(u64::from(e[0]) * RUNTIME_MAX_ASPECT_DEN <= u64::from(e[1]) * RUNTIME_MAX_ASPECT_NUM, "aspect {e:?}");
        };

        for native in [
            [2560, 1600],
            [1920, 1200],
            [2560, 1369],
            [1366, 768],
            [1280, 960],
            [1920, 1080],
            [3840, 2160],
        ] {
            let got = stage_render_extent(native);
            assert_eq!(got, native, "native {native:?}");
            assert_valid(got);
        }

        for (raw, expected) in [
            ([3440, 1440], [3040, 1440]),
            ([5120, 1440], [3040, 1440]),
            ([5120, 2160], [4095, 1940]),
            ([7680, 2160], [4095, 1940]),
            ([5120, 2880], [3861, 2172]),
            ([3840, 2400], [3663, 2289]),
        ] {
            let got = stage_render_extent(raw);
            assert_eq!(got, expected, "raw {raw:?}");
            assert_eq!(stage_render_extent(got), got, "idempotent {raw:?}");
            assert!(got[0] <= raw[0] && got[1] <= raw[1], "fit within {raw:?}: {got:?}");
            assert_valid(got);
        }

        for tiny in [[0, 0], [1, 1], [10, 10], [63, 64], [64, 63]] {
            let got = stage_render_extent(tiny);
            assert_eq!(got, MIN_STAGE_RENDER_EXTENT, "tiny {tiny:?}");
            assert_valid(got);
        }
    }

    #[test]
    fn resolve_stage_open_extent_rebases_or_keeps_established() {
        let mut rebased = Vec::new();
        assert_eq!(
            resolve_stage_open_extent([2560, 1369], None, |e| { rebased.push(e); true }),
            [2560, 1369]
        );
        assert!(rebased.is_empty());

        assert_eq!(
            resolve_stage_open_extent([2560, 1369], Some([2560, 1369]), |e| { rebased.push(e); true }),
            [2560, 1369]
        );
        assert!(rebased.is_empty());

        assert_eq!(
            resolve_stage_open_extent([3440, 1440], Some([1600, 900]), |e| { rebased.push(e); true }),
            [3040, 1440]
        );
        assert_eq!(rebased, [[3040, 1440]]);

        assert_eq!(
            resolve_stage_open_extent([3440, 1440], Some([1600, 900]), |_| false),
            [1600, 900]
        );
    }

    #[test]
    fn stage_swapchain_extent_preserves_native_window_and_clamps_limits() {
        for native in [[2560, 1369], [1920, 1200], [3440, 1440], [5120, 1440], [1366, 768], [5120, 2880], [3840, 2400]] {
            assert_eq!(stage_swapchain_extent(native, 16384), native);
        }
        assert_eq!(stage_swapchain_extent([0, 0], 16384), [1, 1]);
        assert_eq!(stage_swapchain_extent([5120, 2880], 4096), [4096, 2880]);
        assert_eq!(stage_swapchain_extent([5120, 1440], 4096), [4096, 1440]);
    }

    #[test]
    fn stage_resize_ready_debounces_and_triggers_after_settle() {
        let t0 = Instant::now();
        let mut pending = Some(t0);
        assert_eq!(stage_resize_ready(&mut pending, [2560, 1369], [1600, 900], false, t0 + Duration::from_millis(100)), None);
        assert!(pending.is_some());

        assert_eq!(stage_resize_ready(&mut pending, [2560, 1369], [1600, 900], false, t0 + STAGE_RESIZE_SETTLE), Some([2560, 1369]));
        assert!(pending.is_none());

        assert_eq!(stage_resize_ready(&mut pending, [2560, 1369], [2560, 1369], false, t0 + STAGE_RESIZE_SETTLE), None);
        assert_eq!(stage_resize_ready(&mut pending, [1600, 900], [1600, 900], true, t0 + STAGE_RESIZE_SETTLE), Some([1600, 900]));
        assert_eq!(stage_resize_ready(&mut pending, [3440, 1440], [1600, 900], false, t0 + STAGE_RESIZE_SETTLE), Some([3040, 1440]));
    }

    #[cfg(d2r_world_host)]
    #[test]
    fn stage_fit_contain_handles_native_ultrawide_5k_and_transient_resize() {
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;

        for swap in [[2560, 1600], [1920, 1200], [2560, 1369], [1366, 768], [1280, 960], [1920, 1080]] {
            let stage = stage_render_extent(swap);
            assert_eq!(stage, swap);
            assert_eq!(stage::stage_fit::contain_rect(stage, swap), [0.0, 0.0, swap[0] as f32, swap[1] as f32]);
        }

        assert_eq!(
            stage::stage_fit::contain_rect(stage_render_extent([3440, 1440]), [3440, 1440]),
            [200.0, 0.0, 3040.0, 1440.0]
        );
        assert_eq!(
            stage::stage_fit::contain_rect(stage_render_extent([5120, 1440]), [5120, 1440]),
            [1040.0, 0.0, 3040.0, 1440.0]
        );

        let [vx, vy, vw, vh] = stage::stage_fit::contain_rect(stage_render_extent([5120, 2880]), [5120, 2880]);
        let expected_w = 3861.0 * (2880.0 / 2172.0);
        assert!(near(vy, 0.0) && near(vh, 2880.0) && near(vw, expected_w) && near(vx, (5120.0 - expected_w) * 0.5));

        let [vx, vy, vw, vh] = stage::stage_fit::contain_rect([1600, 900], [2560, 1369]);
        let expected_w = 1600.0 * (1369.0 / 900.0);
        assert!(near(vy, 0.0) && near(vh, 1369.0) && near(vw, expected_w) && near(vx, (2560.0 - expected_w) * 0.5));

        let [vx, vy, vw, vh] = stage::stage_fit::contain_rect([1600, 900], [1920, 1200]);
        assert!(near(vx, 0.0) && near(vy, 60.0) && near(vw, 1920.0) && near(vh, 1080.0));
    }

    #[test]
    fn online_offline_tab_switches_never_acquire_or_leak_swapchain_frames() {
        use std::cell::Cell;
        use std::rc::Rc;

        #[derive(Default)]
        struct SwapCounts {
            free: Cell<usize>,
            acquired: Cell<usize>,
            presented: Cell<usize>,
            leaked: Cell<usize>,
        }

        struct MockFrame {
            counts: Rc<SwapCounts>,
            presented: bool,
        }

        impl MockFrame {
            fn present(mut self) {
                self.presented = true;
                self.counts.free.set(self.counts.free.get() + 1);
                self.counts.presented.set(self.counts.presented.get() + 1);
            }
        }

        impl Drop for MockFrame {
            fn drop(&mut self) {
                if !self.presented {
                    self.counts.leaked.set(self.counts.leaked.get() + 1);
                }
            }
        }

        struct Harness {
            front: Frontend,
            swap: Rc<SwapCounts>,
            redraw_requests: usize,
        }

        impl Harness {
            fn acquire(&self) -> Option<MockFrame> {
                let free = self.swap.free.get();
                if free == 0 {
                    return None;
                }
                self.swap.free.set(free - 1);
                self.swap.acquired.set(self.swap.acquired.get() + 1);
                Some(MockFrame { counts: Rc::clone(&self.swap), presented: false })
            }
        }

        let mut front = Frontend::default();
        front.screen = Screen::Select;
        front.busy = false;
        front.rows = vec![row("OnlineHero")];
        front.offline_rows = vec![row("LocalHero").0];
        front.select.selected = Some(0);

        let swap = Rc::new(SwapCounts { free: Cell::new(3), ..Default::default() });
        let mut harness = Harness { front, swap: Rc::clone(&swap), redraw_requests: 0 };

        for round in 0..10 {
            for target in [RosterTab::Offline, RosterTab::Online] {
                let acquired_before = swap.acquired.get();
                let redraws_before = harness.redraw_requests;
                let presented_switch = run_deferred_acquire_frame(
                    &mut harness,
                    |h| {
                        let drawn_tab = h.front.select.roster();
                        h.front.on_select(SelectEvent::Roster(target));
                        ((), should_defer_realm_present(false, false, h.front.needs_roster_redraw(drawn_tab)))
                    },
                    |h| h.redraw_requests += 1,
                    |h| h.acquire(),
                    |_, _, frame| frame.present(),
                );
                assert!(!presented_switch, "round {round} switch to {target:?} must defer before acquire");
                assert_eq!(harness.redraw_requests, redraws_before + 1);
                assert_eq!(swap.acquired.get(), acquired_before, "switch frame must not acquire a swapchain image");
                assert_eq!(swap.leaked.get(), 0, "switch frame must not leak a swapchain image");
                assert_eq!(swap.free.get(), 3, "all 3 swapchain images remain free");

                let presented_followup = run_deferred_acquire_frame(
                    &mut harness,
                    |h| {
                        let drawn_tab = h.front.select.roster();
                        ((), should_defer_realm_present(false, false, h.front.needs_roster_redraw(drawn_tab)))
                    },
                    |h| h.redraw_requests += 1,
                    |h| h.acquire(),
                    |_, _, frame| frame.present(),
                );
                assert!(presented_followup, "round {round} follow-up frame for {target:?} must present");
                assert_eq!(swap.acquired.get(), acquired_before + 1);
                assert_eq!(swap.leaked.get(), 0);
                assert_eq!(swap.free.get(), 3);
            }
        }
        assert_eq!(swap.acquired.get(), 20);
        assert_eq!(swap.presented.get(), 20);
        assert_eq!(swap.leaked.get(), 0);
        assert_eq!(harness.redraw_requests, 20);

        harness.front.busy = true;
        let presented_blocked = run_deferred_acquire_frame(
            &mut harness,
            |h| {
                let drawn_tab = h.front.select.roster();
                h.front.on_select(SelectEvent::Roster(RosterTab::Offline));
                ((), should_defer_realm_present(false, false, h.front.needs_roster_redraw(drawn_tab)))
            },
            |h| h.redraw_requests += 1,
            |h| h.acquire(),
            |_, _, frame| frame.present(),
        );
        assert!(presented_blocked, "blocked tab switch stays on current tab and presents normally");
        assert_eq!(swap.leaked.get(), 0);
        assert_eq!(swap.free.get(), 3);
    }

    #[test]
    fn exiting_fullscreen_cinema_never_acquires_or_leaks_swapchain_frame() {
        struct State {
            free: usize,
            acquired: usize,
            presented: usize,
            redraws: usize,
        }

        let mut state = State { free: 3, acquired: 0, presented: 0, redraws: 0 };
        assert!(!should_defer_realm_present(false, true, false));
        assert!(should_defer_realm_present(true, false, false));

        for cycle in 0..10 {
            let drew_cinema = run_deferred_acquire_frame(
                &mut state,
                |_| ((), should_defer_realm_present(true, true, false)),
                |s| s.redraws += 1,
                |s| {
                    assert!(s.free > 0);
                    s.free -= 1;
                    s.acquired += 1;
                    Some(())
                },
                |s, _, _| {
                    s.free += 1;
                    s.presented += 1;
                },
            );
            assert!(drew_cinema, "cycle {cycle} active fullscreen cinema must present");

            let acquired_before_exit = state.acquired;
            let redraws_before_exit = state.redraws;
            let drew_exit = run_deferred_acquire_frame(
                &mut state,
                |_| ((), should_defer_realm_present(true, false, false)),
                |s| s.redraws += 1,
                |s| {
                    s.free -= 1;
                    s.acquired += 1;
                    Some(())
                },
                |s, _, _| {
                    s.free += 1;
                    s.presented += 1;
                },
            );
            assert!(!drew_exit, "cycle {cycle} fullscreen cinema exit must defer before acquire");
            assert_eq!(state.acquired, acquired_before_exit, "cinema exit must not acquire a swapchain image");
            assert_eq!(state.redraws, redraws_before_exit + 1);
            assert_eq!(state.free, 3);

            let drew_roster = run_deferred_acquire_frame(
                &mut state,
                |_| ((), should_defer_realm_present(false, false, false)),
                |s| s.redraws += 1,
                |s| {
                    assert!(s.free > 0);
                    s.free -= 1;
                    s.acquired += 1;
                    Some(())
                },
                |s, _, _| {
                    s.free += 1;
                    s.presented += 1;
                },
            );
            assert!(drew_roster, "cycle {cycle} post-exit roster frame must present");
            assert_eq!(state.free, 3);
        }
        assert_eq!(state.acquired, 20);
        assert_eq!(state.presented, 20);
        assert_eq!(state.redraws, 10);
        assert!(!crate::ui::intro::realm_advance(&mut crate::ui::intro::Movie::none(), false));
        assert!(!crate::ui::intro::realm_advance(&mut crate::ui::intro::Movie::none(), true));
    }

    #[test]
    fn diag_screen_and_regions_debounce_repeated_state() {
        let mut f = Frontend::default();
        assert_eq!(f.diag_screen, None);
        f.sync_diag_screen();
        assert_eq!(f.diag_screen, Some(DiagScreen::Connecting));
        f.sync_diag_screen();
        assert_eq!(f.diag_screen, Some(DiagScreen::Connecting));

        f.screen = Screen::Select;
        f.sync_diag_screen();
        assert_eq!(f.diag_screen, Some(DiagScreen::Select));

        let regions = vec![
            RegionOption::auto(),
            RegionOption {
                id: Some("eu-west".into()),
                label: "EU West".into(),
                rtt_ms: Some(42),
                player_hosted: false,
                host_name: String::new(),
                free_seats: 16,
            },
            RegionOption {
                id: Some("us-east".into()),
                label: "US East".into(),
                rtt_ms: Some(19),
                player_hosted: false,
                host_name: String::new(),
                free_seats: 32,
            },
        ];
        f.reply(Reply::Regions(regions.clone()));
        assert_eq!(f.diag_region_summary, Some((2, Some("us-east".into()), Some(19))));
        f.reply(Reply::Regions(regions));
        assert_eq!(f.diag_region_summary, Some((2, Some("us-east".into()), Some(19))));

        f.reply(Reply::Closed("connection lost".into(), worker::CloseCause::Connection));
        assert_eq!(f.diag_screen, Some(DiagScreen::Closed));
        assert_eq!(f.diag_region_summary, None);
    }

    #[test]
    fn realm_diag_sync_enables_net_log_before_game_window_and_closes_on_disable() {
        use std::sync::{Arc, RwLock};
        use d2r_ui::options::store;

        let _serial = NET_LOG_TEST_LOCK.write().unwrap_or_else(|e| e.into_inner());

        let dir = std::env::temp_dir().join(format!("d2r-realm-diag-sync-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                diag::net_log::set_enabled(false);
                diag::perf_log::set_enabled(false);
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(dir.clone());
        diag::net_log::set_enabled(false);
        diag::perf_log::set_enabled(false);

        let before_settings_dir = diag::settings_dir();
        let mut ctx = diag::Context::default();
        ctx.version = "0.1.0".to_owned();
        ctx.os_arch = "linux/x86_64".to_owned();
        ctx.features = "world,quic".to_owned();
        ctx.gateway = "realm.example".to_owned();
        ctx.region = "us-east (19ms)".to_owned();
        ctx.settings_dir = "~/.d2r-client".to_owned();
        diag::net_log::set_header(format_realm_net_header(&ctx, "quic-only"));

        let mut startup_store = store::Store::memory();
        startup_store.set(store::gameplay::ids::NETWORK_LOG, true.into());
        crate::ui::live::sync_diag_options_store_in(&startup_store, &dir);
        assert!(diag::net_log::is_enabled(), "startup sync must enable net_log before any game window opens");
        diag::net_log::write_line("realm dial started".to_owned());
        diag::net_log::flush();

        let shared: store::Shared = Arc::new(RwLock::new(startup_store));
        let mut realm_sync = crate::ui::live::DiagLogSync::default();
        realm_sync.sync_shared_in(&shared, &dir);
        assert!(diag::net_log::is_enabled());

        shared.write().unwrap().set(store::gameplay::ids::NETWORK_LOG, false.into());
        realm_sync.sync_shared_in(&shared, &dir);
        assert!(!diag::net_log::is_enabled(), "toggling OFF in realm options must disable net_log");

        let net_log_path = dir.join("net-log.txt");
        let body = std::fs::read_to_string(&net_log_path).unwrap();
        assert!(
            body.starts_with("# SESSION version=0.1.0 os=linux/x86_64 features=world,quic transport=quic-only gateway=realm.example region=us-east (19ms) settings=~/.d2r-client\n"),
            "{body}"
        );
        assert!(body.contains("realm dial started"), "{body}");

        let moved = dir.join("net-log-closed.txt");
        std::fs::rename(&net_log_path, &moved).expect("disabling net_log must close file handle immediately");
        assert_eq!(diag::settings_dir(), before_settings_dir);
    }
}
