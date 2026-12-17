//! Client side of the `dev-menu` feature package (the developer menu): a searchable catalog panel whose actions travel as `0xEC` requests.
//!
//! The server stays authoritative: every request is re-checked there, and a refusal (`NOT_HOST` and the others) comes back as a
//! reply that this module formats into a bounded message log. The host-seat gate here only hides the menu and stops requests early.

use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use d2_mod::hooks::{InputAction, InputActionPayload};
use d2_mod::net::builtin_wire::dev_menu::{
    code_string, decode_reply, encode_request, parse_catalog, Catalog, Category, Reply, Request, CATALOG_PATH,
    MAX_CATALOG_BYTES, MAX_LEVEL, OP_SET_LEVEL, OP_SET_STAT, OP_SPAWN, OP_TRAVEL, STATUS_DENIED, STATUS_NOT_HOST,
    STATUS_OK, STATUS_REFUSED,
};
use d2_mod::plugin::CAP_PANEL;
use d2_mod::ui_abi::{PanelEvent, PanelEventKind, PanelNode, PanelRow, SetPanelTree, MAX_TEXT_BYTES};
use d2_mod::{
    HookFlow, LogLevel, ModContext, ModNetSender, ModNetTarget, ModPlugin, ModResult, Phase, PluginMetadata,
    SessionPolicy,
};

use super::package::PackageId;
use crate::ui::mod_panel_bridge::{PanelError, PanelHost};

/// Built-in plugin name shared with the server side of the same package.
pub const MOD_ID: &str = "dev-menu";
/// The `input.action` id of the key that opens and closes the menu (the `[[keybinds]]` id of the package manifest).
pub const TOGGLE_ACTION: &str = "dev-menu";
/// Panel id of the catalog window.
pub const PANEL_ID: &str = "dev-menu.panel";
/// Node ids of the panel tree.
pub const WINDOW_ID: &str = "dev-menu.window";
pub const TABS_ID: &str = "dev-menu.tabs";
pub const LIST_ID: &str = "dev-menu.list";
pub const STATUS_ID: &str = "dev-menu.status";
pub const ACTIONS_ID: &str = "dev-menu.actions";
pub const RUN_ID: &str = "dev-menu.run";
pub const CLOSE_ID: &str = "dev-menu.close";
/// The message log keeps this many entries, dropping the oldest.
pub const MAX_LOG_ENTRIES: usize = 64;

/// `OP_SPAWN` kind byte of a catalog item.
const SPAWN_KIND_ITEM: u8 = 0;
/// `OP_SPAWN` kind byte of a runeword kit.
const SPAWN_KIND_KIT: u8 = 1;

const WINDOW_W: f32 = 1200.0;
const WINDOW_H: f32 = 1100.0;
const ROW_HEIGHT: f32 = 44.0;

const COLOR_TEXT: u32 = 0xE6E6E6FF;
const COLOR_OK: u32 = 0x7FD97FFF;
const COLOR_BAD: u32 = 0xFF7F7FFF;
const COLOR_UNIQUE: u32 = 0xC8B070FF;
const COLOR_SET: u32 = 0x4CD64CFF;
const COLOR_CHARM: u32 = 0x9FB6FFFF;
const COLOR_QUEST: u32 = 0xFFB24CFF;
const COLOR_RUNEWORD: u32 = 0xD8C99BFF;

/// Generic stat presets of the `Stats` tab: label, stat id, value (gold, stash gold, stat points, skill points).
const STAT_PRESETS: [(&str, u16, i32); 4] = [
    ("Set gold to 1000000", 14, 1_000_000),
    ("Set stash gold to 2500000", 15, 2_500_000),
    ("Set unspent stat points to 100", 4, 100),
    ("Set unspent skill points to 20", 5, 20),
];

/// Whether this seat may see and use the menu: only a player-owned session (single player, or the host of a LAN game).
///
/// A LAN joiner and every realm or dedicated server connection is [`SessionPolicy::ServerManaged`].
pub const fn is_host_seat(policy: SessionPolicy) -> bool {
    policy.is_player_owned()
}

/// A tab of the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Items,
    Runewords,
    Levels,
    Stats,
}

impl Section {
    pub const ALL: [Section; 4] = [Self::Items, Self::Runewords, Self::Levels, Self::Stats];

    fn index(self) -> usize {
        self as usize
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Items => "Items",
            Self::Runewords => "Runewords",
            Self::Levels => "Levels",
            Self::Stats => "Stats",
        }
    }

    const fn run_label(self) -> &'static str {
        match self {
            Self::Items | Self::Runewords => "Spawn",
            Self::Levels => "Travel",
            Self::Stats => "Apply",
        }
    }
}

/// How serious a message-log entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Local progress, such as a request that was sent.
    Info,
    /// The server carried the request out.
    Ok,
    /// The server (or the host-seat gate) refused: not the host, denied, refused.
    Refused,
    /// A failure: bad target, malformed frame, no channel and the like.
    Error,
}

impl Severity {
    const fn rgba(self) -> u32 {
        match self {
            Self::Info => COLOR_TEXT,
            Self::Ok => COLOR_OK,
            Self::Refused | Self::Error => COLOR_BAD,
        }
    }
}

/// One line of the message log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    pub severity: Severity,
    pub text: String,
}

/// Why a menu action did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DevMenuError {
    /// The session is not a player-owned one, so this seat is not the host.
    NotHost,
    /// No mod network sender is bound yet.
    NoSender,
    /// The session assigned this mod no `0xEC` channel (the server does not run the package).
    NoChannel,
    /// The network sender refused the frame.
    Send(String),
    /// The panel host refused an operation.
    Panel(PanelError),
}

impl fmt::Display for DevMenuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotHost => write!(f, "only the host of a single-player or LAN game may use the dev menu"),
            Self::NoSender => write!(f, "no network connection to send on"),
            Self::NoChannel => write!(f, "the game does not offer the dev menu channel"),
            Self::Send(e) => write!(f, "could not send: {e}"),
            Self::Panel(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for DevMenuError {}

impl From<PanelError> for DevMenuError {
    fn from(e: PanelError) -> Self {
        Self::Panel(e)
    }
}

/// Reads and parses `data/devmenu/catalog.tsv` of the package directory; a failure is a catalog with `ok == false`.
pub fn read_catalog(mod_dir: &Path) -> Catalog {
    let path = mod_dir.join(CATALOG_PATH);
    match std::fs::metadata(&path) {
        Ok(meta) if meta.len() > MAX_CATALOG_BYTES => return Catalog::failed("catalog is too large"),
        Ok(_) => {}
        Err(e) => return Catalog::failed(&format!("cannot read catalog: {e}")),
    }
    match std::fs::read_to_string(&path) {
        Ok(text) => parse_catalog(&text),
        Err(e) => Catalog::failed(&format!("cannot read catalog: {e}")),
    }
}

fn op_label(op: u8) -> String {
    match op {
        OP_SPAWN => "Spawn".to_owned(),
        OP_TRAVEL => "Travel".to_owned(),
        OP_SET_LEVEL => "Set level".to_owned(),
        OP_SET_STAT => "Set stat".to_owned(),
        other => format!("Request 0x{other:02x}"),
    }
}

fn status_label(status: u8) -> String {
    let label = match status {
        1 => "unsupported",
        STATUS_REFUSED => "refused",
        STATUS_NOT_HOST => "not the host",
        4 => "rate limited",
        5 => "malformed request",
        6 => "bad target",
        7 => "no catalog",
        STATUS_DENIED => "denied",
        9 => "unknown opcode",
        other => return format!("status {other}"),
    };
    label.to_owned()
}

/// Turns a server reply into a message-log line; `NOT_HOST` reads as a clear refusal.
pub fn format_reply(reply: &Reply) -> LogEntry {
    let op = op_label(reply.op);
    let message = reply.message.trim();
    let with_message = |head: String| if message.is_empty() { head } else { format!("{head}: {message}") };
    match reply.status {
        STATUS_OK => LogEntry {
            severity: Severity::Ok,
            text: if message.is_empty() { format!("{op}: done") } else { format!("{op}: {message}") },
        },
        STATUS_NOT_HOST => LogEntry {
            severity: Severity::Refused,
            text: with_message(format!("{op} refused, you are not the host of this game")),
        },
        status @ (STATUS_REFUSED | STATUS_DENIED) => {
            LogEntry { severity: Severity::Refused, text: with_message(format!("{op} {}", status_label(status))) }
        }
        status => LogEntry {
            severity: Severity::Error,
            text: with_message(format!("{op} failed ({})", status_label(status))),
        },
    }
}

fn clip(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

#[derive(Clone, Debug)]
struct Entry {
    text: String,
    haystack: String,
    rgba: u32,
    request: Request,
}

impl Entry {
    fn new(text: String, rgba: u32, request: Request) -> Self {
        let text = clip(&text, MAX_TEXT_BYTES);
        Self { haystack: text.to_lowercase(), text, rgba, request }
    }
}

const fn category_label(cat: Category) -> (&'static str, u32) {
    match cat {
        Category::Unique => ("Unique", COLOR_UNIQUE),
        Category::Set => ("Set", COLOR_SET),
        Category::Charm => ("Charm", COLOR_CHARM),
        Category::Quest => ("Quest", COLOR_QUEST),
        Category::Base => ("Base", COLOR_TEXT),
    }
}

fn build_sections(catalog: &Catalog) -> [Vec<Entry>; 4] {
    let items = catalog
        .items
        .iter()
        .enumerate()
        .filter_map(|(i, item)| {
            let index = u16::try_from(i).ok()?;
            let (label, rgba) = category_label(item.cat);
            let mut text = format!("{} ({label}, {}", item.name, code_string(item.code));
            if item.sockets > 0 {
                text.push_str(&format!(", {} sockets", item.sockets));
            }
            if !item.tag.is_empty() {
                text.push_str(&format!(", {}", item.tag));
            }
            text.push(')');
            Some(Entry::new(text, rgba, Request::Spawn { kind: SPAWN_KIND_ITEM, index }))
        })
        .collect();
    let kits = catalog
        .kits
        .iter()
        .enumerate()
        .filter_map(|(i, kit)| {
            let index = u16::try_from(i).ok()?;
            let runes: Vec<String> = kit.runes.iter().map(|&r| code_string(r)).collect();
            let text = format!(
                "{} ({} base, {} sockets: {})",
                kit.name,
                code_string(kit.base),
                kit.sockets,
                runes.join(" ")
            );
            Some(Entry::new(text, COLOR_RUNEWORD, Request::Spawn { kind: SPAWN_KIND_KIT, index }))
        })
        .collect();
    [items, kits, build_levels(catalog), build_stats(catalog)]
}

fn build_levels(catalog: &Catalog) -> Vec<Entry> {
    let is_uber = |id: i32| catalog.ubers.iter().any(|u| u.id == id);
    let mut out: Vec<Entry> = catalog
        .levels
        .iter()
        .filter(|l| l.note != 1 && !is_uber(l.id))
        .filter_map(|l| {
            let level = u16::try_from(l.id).ok()?;
            Some(Entry::new(format!("{} (act {}, id {})", l.name, l.act + 1, l.id), COLOR_TEXT, Request::Travel { level }))
        })
        .collect();
    out.extend(catalog.ubers.iter().filter_map(|u| {
        let level = u16::try_from(u.id).ok()?;
        let entry = catalog.find_level(u.entry)?;
        let door = if u.how == 1 { "red portal" } else { "entrance" };
        Some(Entry::new(
            format!("{} (arrive in {}, {door} there, id {})", u.name, entry.name, u.id),
            COLOR_QUEST,
            Request::Travel { level },
        ))
    }));
    out
}

fn build_stats(catalog: &Catalog) -> Vec<Entry> {
    let has_threshold = |target: usize| catalog.thresholds.iter().any(|t| t[target - 1] >= 0);
    let mut out: Vec<Entry> = (2..=MAX_LEVEL)
        .filter(|&target| has_threshold(target))
        .filter_map(|target| {
            let target = u8::try_from(target).ok()?;
            Some(Entry::new(format!("Raise character level to {target}"), COLOR_TEXT, Request::SetLevel { target }))
        })
        .collect();
    out.extend(
        STAT_PRESETS
            .iter()
            .map(|&(label, stat, value)| Entry::new(format!("{label} (stat {stat})"), COLOR_TEXT, Request::SetStat { stat, value })),
    );
    out
}

struct State {
    policy: SessionPolicy,
    catalog_dir: Option<PathBuf>,
    catalog_error: Option<String>,
    sections: [Vec<Entry>; 4],
    section: Section,
    search: String,
    visible: Vec<usize>,
    selected: Option<usize>,
    log: VecDeque<LogEntry>,
    status: String,
    status_rgba: u32,
    sender: Option<Arc<dyn ModNetSender>>,
}

impl State {
    fn new() -> Self {
        Self {
            policy: SessionPolicy::default(),
            catalog_dir: None,
            catalog_error: Some("no catalog loaded".to_owned()),
            sections: Default::default(),
            section: Section::Items,
            search: String::new(),
            visible: Vec::new(),
            selected: None,
            log: VecDeque::new(),
            status: "no catalog loaded".to_owned(),
            status_rgba: COLOR_BAD,
            sender: None,
        }
    }

    fn entries(&self) -> &[Entry] {
        &self.sections[self.section.index()]
    }

    fn recompute_visible(&mut self) {
        let terms: Vec<String> = self.search.to_lowercase().split_whitespace().map(str::to_owned).collect();
        self.visible = self
            .entries()
            .iter()
            .enumerate()
            .filter(|(_, e)| terms.iter().all(|t| e.haystack.contains(t.as_str())))
            .map(|(i, _)| i)
            .collect();
        self.selected = None;
    }

    fn set_status(&mut self, text: &str, rgba: u32) {
        self.status = clip(text, MAX_TEXT_BYTES);
        self.status_rgba = rgba;
    }

    fn note(&mut self, severity: Severity, text: String) {
        self.set_status(&text, severity.rgba());
        if self.log.len() >= MAX_LOG_ENTRIES {
            self.log.pop_front();
        }
        self.log.push_back(LogEntry { severity, text });
    }

    fn selected_entry(&self) -> Option<&Entry> {
        self.selected.and_then(|i| self.entries().get(i))
    }

    fn tree(&self) -> SetPanelTree {
        let runnable = self.selected.is_some() && self.catalog_error.is_none();
        SetPanelTree {
            panel_id: PANEL_ID.to_owned(),
            root: PanelNode::Window {
                id: WINDOW_ID.to_owned(),
                title: "Developer menu".to_owned(),
                w: WINDOW_W,
                h: WINDOW_H,
                children: vec![
                    PanelNode::TabBar {
                        id: TABS_ID.to_owned(),
                        tabs: Section::ALL.iter().map(|s| s.title().to_owned()).collect(),
                        selected: self.section.index() as u16,
                    },
                    PanelNode::List {
                        id: LIST_ID.to_owned(),
                        virtual_count: self.visible.len() as u32,
                        search: true,
                        row_height: ROW_HEIGHT,
                    },
                    PanelNode::TextBlock { id: STATUS_ID.to_owned(), text: self.status.clone(), rgba: self.status_rgba },
                    PanelNode::Row {
                        id: ACTIONS_ID.to_owned(),
                        children: vec![
                            PanelNode::Button {
                                id: RUN_ID.to_owned(),
                                label: self.section.run_label().to_owned(),
                                enabled: runnable,
                            },
                            PanelNode::Button { id: CLOSE_ID.to_owned(), label: "Close".to_owned(), enabled: true },
                        ],
                    },
                ],
            },
        }
    }

    fn rows(&self) -> Vec<PanelRow> {
        let entries = self.entries();
        self.visible
            .iter()
            .enumerate()
            .map(|(i, &e)| PanelRow { index: i as u32, text: entries[e].text.clone(), sprite: None, rgba: entries[e].rgba })
            .collect()
    }
}

struct Shared {
    panels: PanelHost,
    state: Mutex<State>,
    package: PackageId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Refresh {
    Nothing,
    Tree,
    TreeAndRows,
}

/// Shared handle of the developer menu: cheap to clone, all clones drive the same menu.
#[derive(Clone)]
pub struct DevMenu {
    shared: Arc<Shared>,
}

impl DevMenu {
    pub fn new(panels: PanelHost) -> Self {
        Self { shared: Arc::new(Shared { panels, state: Mutex::new(State::new()), package: PackageId::default() }) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.shared.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn downgrade(&self) -> Weak<Shared> {
        Arc::downgrade(&self.shared)
    }

    pub fn panels(&self) -> &PanelHost {
        &self.shared.panels
    }

    /// The id the panel is owned under: the package's manifest id once enabled.
    fn owner(&self) -> String {
        self.shared.package.get(MOD_ID)
    }

    /// Whether the package is enabled under its manifest id.
    pub fn is_enabled(&self) -> bool {
        self.shared.package.is_bound()
    }

    pub fn session_policy(&self) -> SessionPolicy {
        self.state().policy
    }

    /// Whether this seat may see and open the menu (see [`is_host_seat`]).
    pub fn is_available(&self) -> bool {
        is_host_seat(self.session_policy())
    }

    /// Sets who owns the session; the open panel closes when this seat stops being the host.
    pub fn set_session_policy(&self, policy: SessionPolicy) {
        self.state().policy = policy;
        if !is_host_seat(policy) {
            let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
        }
    }

    /// Binds the network sender the requests leave through (the `ModContext` one, or the host's).
    pub fn bind_sender(&self, sender: Arc<dyn ModNetSender>) {
        self.state().sender = Some(sender);
    }

    pub fn is_open(&self) -> bool {
        self.shared.panels.is_open(PANEL_ID)
    }

    /// The message log, oldest first.
    pub fn messages(&self) -> Vec<LogEntry> {
        self.state().log.iter().cloned().collect()
    }

    pub fn latest_message(&self) -> Option<LogEntry> {
        self.state().log.back().cloned()
    }

    pub fn clear_messages(&self) {
        self.state().log.clear();
    }

    /// Reads the catalog of the package directory and rebuilds the sections.
    pub fn load_catalog(&self, mod_dir: &Path) {
        self.state().catalog_dir = Some(mod_dir.to_owned());
        self.set_catalog(&read_catalog(mod_dir));
    }

    /// Installs a parsed catalog; a failed one leaves the sections empty and the reason in the status line.
    pub fn set_catalog(&self, catalog: &Catalog) {
        {
            let mut s = self.state();
            if catalog.ok {
                s.sections = build_sections(catalog);
                s.catalog_error = None;
                s.set_status("Pick an entry, then press the button.", COLOR_TEXT);
            } else {
                s.sections = Default::default();
                s.catalog_error = Some(catalog.error.clone());
                s.note(Severity::Error, format!("dev menu catalog unavailable: {}", catalog.error));
            }
            s.recompute_visible();
        }
        self.refresh(Refresh::TreeAndRows);
    }

    fn refresh(&self, what: Refresh) {
        if what == Refresh::Nothing || !self.is_open() {
            return;
        }
        let (tree, rows) = {
            let s = self.state();
            (s.tree(), (what == Refresh::TreeAndRows).then(|| s.rows()))
        };
        let result = self.shared.panels.set_tree(&self.owner(), tree).and_then(|()| match rows {
            Some(rows) => self.shared.panels.replace_list(&self.owner(), PANEL_ID, LIST_ID, rows),
            None => Ok(()),
        });
        if let Err(e) = result {
            self.state().note(Severity::Error, format!("panel update failed: {e}"));
        }
    }

    fn note_error(&self, error: &DevMenuError) {
        let severity = if matches!(error, DevMenuError::NotHost) { Severity::Refused } else { Severity::Error };
        self.state().note(severity, error.to_string());
    }

    /// Opens the panel; refused unless this seat is the host.
    pub fn open(&self) -> Result<(), DevMenuError> {
        let result = self.try_open();
        if let Err(e) = &result {
            self.note_error(e);
        }
        result
    }

    fn try_open(&self) -> Result<(), DevMenuError> {
        if !self.is_available() {
            return Err(DevMenuError::NotHost);
        }
        let reload = {
            let s = self.state();
            s.catalog_error.is_some().then(|| s.catalog_dir.clone()).flatten()
        };
        if let Some(dir) = reload {
            self.load_catalog(&dir);
        }
        self.shared.panels.open(&self.owner(), PANEL_ID)?;
        let (tree, rows) = {
            let s = self.state();
            (s.tree(), s.rows())
        };
        let shown = self
            .shared
            .panels
            .set_tree(&self.owner(), tree)
            .and_then(|()| self.shared.panels.replace_list(&self.owner(), PANEL_ID, LIST_ID, rows));
        if let Err(e) = shown {
            let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn close(&self) -> Result<bool, DevMenuError> {
        Ok(self.shared.panels.close(&self.owner(), PANEL_ID)?)
    }

    /// Closes the panel when open, otherwise opens it (subject to the host-seat gate).
    pub fn toggle(&self) -> Result<(), DevMenuError> {
        if !self.is_open() {
            return self.open();
        }
        let closed = self.close().map(drop);
        if let Err(e) = &closed {
            self.note_error(e);
        }
        closed
    }

    /// The `input.action` handler: the toggle key of this mod, pressed, opens or closes the panel and is consumed.
    ///
    /// A seat that is not the host leaves the action unconsumed.
    pub fn on_input_action(&self, payload: &mut InputActionPayload) {
        if !self.shared.package.matches(MOD_ID, payload.mod_id.as_deref()) || payload.action != TOGGLE_ACTION || !payload.pressed {
            return;
        }
        payload.consumed = !matches!(self.toggle(), Err(DevMenuError::NotHost));
    }

    /// Encodes `request` and sends it to the server over the mod's `0xEC` channel.
    pub fn send(&self, request: Request) -> Result<(), DevMenuError> {
        let result = self.try_send(request);
        if let Err(e) = &result {
            self.note_error(e);
        }
        result
    }

    fn try_send(&self, request: Request) -> Result<(), DevMenuError> {
        let sender = {
            let s = self.state();
            if !is_host_seat(s.policy) {
                return Err(DevMenuError::NotHost);
            }
            s.sender.clone().ok_or(DevMenuError::NoSender)?
        };
        let channel = sender.channel_for_mod(MOD_ID).ok_or(DevMenuError::NoChannel)?;
        sender
            .send_mod_message(ModNetTarget::Server, channel, &encode_request(request))
            .map_err(DevMenuError::Send)
    }

    /// Handles one inbound `0xEC` frame of this mod: a reply goes into the message log.
    pub fn on_reply_frame(&self, frame: &[u8]) {
        let entry = match decode_reply(frame) {
            Some(reply) => format_reply(&reply),
            None => LogEntry { severity: Severity::Error, text: "malformed reply from the server".to_owned() },
        };
        self.state().note(entry.severity, entry.text);
        self.refresh(Refresh::Tree);
    }

    /// Routes a panel interaction; returns whether the event was consumed.
    pub fn handle_event(&self, event: &PanelEvent) -> bool {
        if event.panel_id != PANEL_ID {
            return false;
        }
        if event.kind == PanelEventKind::Close {
            return true;
        }
        if !self.is_available() {
            let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
            return true;
        }
        let refresh = match &event.kind {
            PanelEventKind::TabSelect { node_id, index } if node_id == TABS_ID => {
                let Some(&section) = Section::ALL.get(usize::from(*index)) else { return true };
                let mut s = self.state();
                s.section = section;
                s.search.clear();
                s.recompute_visible();
                Refresh::TreeAndRows
            }
            PanelEventKind::SearchChange { node_id, text } if node_id == LIST_ID => {
                let mut s = self.state();
                s.search = text.clone();
                s.recompute_visible();
                Refresh::TreeAndRows
            }
            PanelEventKind::ListSelect { node_id, index } if node_id == LIST_ID => {
                let mut s = self.state();
                s.selected = s.visible.get(*index as usize).copied();
                let text = s.selected_entry().map(|e| format!("Selected: {}", e.text));
                if let Some(text) = text {
                    s.set_status(&text, COLOR_TEXT);
                }
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == RUN_ID => {
                self.run_selected();
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == CLOSE_ID => {
                let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
                Refresh::Nothing
            }
            _ => Refresh::Nothing,
        };
        self.refresh(refresh);
        true
    }

    fn run_selected(&self) {
        let picked = self.state().selected_entry().map(|e| (e.request, e.text.clone()));
        let Some((request, text)) = picked else { return };
        if self.send(request).is_ok() {
            self.state().note(Severity::Info, format!("Sent: {text}"));
        }
    }
}

/// The client plugin of the `dev-menu` package.
pub struct DevMenuPlugin {
    menu: DevMenu,
}

impl DevMenuPlugin {
    pub fn new(panels: PanelHost) -> Self {
        Self { menu: DevMenu::new(panels) }
    }

    /// The shared menu handle, for the host to set the session policy and read the message log.
    pub fn menu(&self) -> DevMenu {
        self.menu.clone()
    }
}

impl ModPlugin for DevMenuPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(MOD_ID, "Dev Menu", "0.1.0");
        meta.required = false;
        meta.capabilities = CAP_PANEL;
        meta.description = "Spawn items, travel and raise levels or stats in games the player owns.".to_owned();
        meta
    }

    fn on_enable(&mut self, ctx: &mut ModContext) -> ModResult<()> {
        match ctx.mod_dir() {
            Some(dir) => self.menu.load_catalog(dir),
            None => self.menu.set_catalog(&Catalog::failed("the package has no directory")),
        }
        if let Some(error) = self.menu.state().catalog_error.clone() {
            ctx.log(LogLevel::Warn, &format!("dev menu catalog unavailable: {error}"));
        }
        self.menu.shared.package.bind(ctx);
        if let Some(sender) = ctx.net_sender() {
            self.menu.bind_sender(self.menu.shared.package.sender(MOD_ID, sender));
        }
        let menu = self.menu.clone();
        let _ = ctx.register_hook::<InputAction, _>(Phase::Before, 0, move |payload| {
            menu.on_input_action(payload);
            HookFlow::Continue
        });
        let shared = self.menu.downgrade();
        self.menu.panels().set_event_handler(&self.menu.owner(), move |event| {
            shared.upgrade().is_some_and(|shared| DevMenu { shared }.handle_event(event))
        });
        Ok(())
    }

    fn on_disable(&mut self, _ctx: &mut ModContext) -> ModResult<()> {
        self.menu.panels().clear_plugin(&self.menu.owner());
        self.menu.state().sender = None;
        self.menu.shared.package.unbind();
        Ok(())
    }

    fn on_net_message(&mut self, ctx: &mut ModContext, _sender_id: u32, _channel_id: u16, payload: &[u8]) -> ModResult<()> {
        if let Some(sender) = ctx.net_sender() {
            self.menu.bind_sender(self.menu.shared.package.sender(MOD_ID, sender));
        }
        self.menu.on_reply_frame(payload);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_mod::net::builtin_wire::dev_menu::{
        decode_request, encode_reply, make_code, STATUS_BAD_TARGET, STATUS_UNSUPPORTED,
    };
    use d2_mod::plugin::StderrLogger;
    use d2_mod::{HookRegistry, PluginId};

    const CHANNEL: u16 = 7;

    fn xline(class: usize) -> String {
        let cells: Vec<String> = (0..MAX_LEVEL).map(|i| (i * 1000).to_string()).collect();
        format!("X\t{class}\t{}", cells.join("\t"))
    }

    fn sample() -> String {
        let rows = [
            "#devmenu\t4\tabc\t133",
            "I\tU\tvip\t7\t0\t0\tAmulet of the Viper",
            "I\tC\ta56\t7\t180\t0\tSample Charm\tretired row",
            "I\tS\tlrg\t5\t0\t4\tSample Set Shield",
            "I\tQ\tbox\t0\t-1\t0\tHoradric Cube",
            "I\tB\tswd\t0\t-1\t2\tShort Sword",
            "K\tcrs\t2\tr01,r02\tSample Word",
            "I\tU\tjew\t7\t1803\t0\tSample Jewel A",
            "I\tU\tjew\t7\t1804\t0\tSample Jewel B",
            "I\tU\tjew\t7\t1960\t0\tSample Jewel C",
            "I\tB\tlrg\t0\t-1\t4\tLarge Shield",
            "I\tU\tswd\t7\t12\t2\tGull",
            "L\t1\t0\t0\t0\tRogue Encampment",
            "L\t59\t1\t0\t255\tHidden Grove",
            "L\t125\t4\t1\t255\tSunless Isle",
            "L\t55\t1\t0\t255\tTomb Level 1",
            "L\t111\t4\t0\t31\tFrigid Highlands",
            "L\t115\t4\t0\t34\tGlacial Trail",
            "U\t59\t55\t0\tHidden Grove",
            "U\t116\t115\t0\tSunless Isle",
            "U\t125\t111\t1\tSunless Isle",
        ];
        format!("{}\n{}\n{}\n", rows.join("\n"), xline(0), xline(4))
    }

    #[derive(Default)]
    struct Recorder {
        channel: Option<u16>,
        sent: Mutex<Vec<(ModNetTarget, u16, Vec<u8>)>>,
    }

    impl ModNetSender for Recorder {
        fn send_mod_message(&self, target: ModNetTarget, channel_id: u16, payload: &[u8]) -> Result<(), String> {
            self.sent.lock().unwrap().push((target, channel_id, payload.to_vec()));
            Ok(())
        }

        fn channel_for_mod(&self, mod_id: &str) -> Option<u16> {
            (mod_id == MOD_ID).then_some(self.channel).flatten()
        }
    }

    impl Recorder {
        fn with_channel() -> Arc<Self> {
            Arc::new(Self { channel: Some(CHANNEL), ..Self::default() })
        }

        fn frames(&self) -> Vec<Vec<u8>> {
            self.sent.lock().unwrap().iter().map(|(_, _, p)| p.clone()).collect()
        }
    }

    fn menu_with(policy: SessionPolicy) -> (DevMenu, Arc<Recorder>) {
        let menu = DevMenu::new(PanelHost::new());
        let recorder = Recorder::with_channel();
        menu.bind_sender(recorder.clone());
        menu.set_catalog(&parse_catalog(&sample()));
        menu.set_session_policy(policy);
        (menu, recorder)
    }

    fn event(kind: PanelEventKind) -> PanelEvent {
        PanelEvent { panel_id: PANEL_ID.to_owned(), kind }
    }

    fn pick(menu: &DevMenu, section: Section, search: &str) {
        assert!(menu.handle_event(&event(PanelEventKind::TabSelect { node_id: TABS_ID.into(), index: section.index() as u16 })));
        assert!(menu.handle_event(&event(PanelEventKind::SearchChange { node_id: LIST_ID.into(), text: search.into() })));
        assert!(menu.handle_event(&event(PanelEventKind::ListSelect { node_id: LIST_ID.into(), index: 0 })));
    }

    fn run(menu: &DevMenu) {
        assert!(menu.handle_event(&event(PanelEventKind::ButtonClick { node_id: RUN_ID.into() })));
    }

    fn rows_of(menu: &DevMenu) -> Vec<String> {
        menu.panels()
            .with_panel(PANEL_ID, |v| {
                let n = v.row_count(LIST_ID) as u32;
                v.rows(LIST_ID, 0..n).map(|r| r.text.clone()).collect()
            })
            .unwrap_or_default()
    }

    fn search_rows(menu: &DevMenu, section: Section, search: &str) -> Vec<String> {
        menu.handle_event(&event(PanelEventKind::TabSelect { node_id: TABS_ID.into(), index: section.index() as u16 }));
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: LIST_ID.into(), text: search.into() }));
        rows_of(menu)
    }

    fn status_text(menu: &DevMenu) -> String {
        menu.panels()
            .with_panel(PANEL_ID, |v| match v.tree() {
                Some(PanelNode::Window { children, .. }) => children.iter().find_map(|c| match c {
                    PanelNode::TextBlock { text, .. } => Some(text.clone()),
                    _ => None,
                }),
                _ => None,
            })
            .flatten()
            .unwrap_or_default()
    }

    #[test]
    fn mod_id_matches_the_server_package() {
        assert_eq!(MOD_ID, "dev-menu");
    }

    #[test]
    fn the_catalog_becomes_a_searchable_panel_over_all_sections() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        assert!(menu.is_open());
        let tree = menu.panels().with_panel(PANEL_ID, |v| v.tree().cloned()).flatten().unwrap();
        let PanelNode::Window { children, .. } = tree else { panic!("window root") };
        assert!(matches!(&children[0], PanelNode::TabBar { tabs, selected: 0, .. } if tabs == &["Items", "Runewords", "Levels", "Stats"]));
        assert!(matches!(&children[1], PanelNode::List { search: true, virtual_count: 10, .. }));

        let items = rows_of(&menu);
        assert_eq!(items.len(), 10);
        assert_eq!(items[0], "Amulet of the Viper (Unique, vip)");
        assert_eq!(items[1], "Sample Charm (Charm, a56, retired row)");
        assert_eq!(items[2], "Sample Set Shield (Set, lrg, 4 sockets)");
        assert_eq!(search_rows(&menu, Section::Runewords, ""), ["Sample Word (crs base, 2 sockets: r01 r02)"]);
        let levels = search_rows(&menu, Section::Levels, "");
        assert_eq!(levels.len(), 7, "{levels:?}");
        assert!(levels.iter().all(|l| !l.starts_with("Sunless Isle (act")), "gated level hidden: {levels:?}");
        assert_eq!(search_rows(&menu, Section::Stats, "").len(), 119 + STAT_PRESETS.len());
    }

    #[test]
    fn search_filters_every_section() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        assert_eq!(search_rows(&menu, Section::Items, "viper"), ["Amulet of the Viper (Unique, vip)"]);
        assert_eq!(search_rows(&menu, Section::Items, "JEWEL").len(), 3);
        assert_eq!(search_rows(&menu, Section::Items, "unique").len(), 5);
        assert_eq!(search_rows(&menu, Section::Items, "shield set").len(), 1);
        assert!(search_rows(&menu, Section::Items, "nothing like this").is_empty());
        assert_eq!(search_rows(&menu, Section::Runewords, "r02").len(), 1);
        assert!(search_rows(&menu, Section::Runewords, "viper").is_empty());
        assert_eq!(
            search_rows(&menu, Section::Levels, "frigid"),
            ["Frigid Highlands (act 5, id 111)", "Sunless Isle (arrive in Frigid Highlands, red portal there, id 125)"]
        );
        assert_eq!(search_rows(&menu, Section::Levels, "sunless").len(), 2, "both uber rows");
        assert_eq!(search_rows(&menu, Section::Stats, "level 50"), ["Raise character level to 50"]);
        assert_eq!(search_rows(&menu, Section::Stats, "gold").len(), 2);
        assert_eq!(search_rows(&menu, Section::Stats, "").len(), 119 + STAT_PRESETS.len(), "clearing the search restores the list");
    }

    #[test]
    fn every_request_opcode_sends_its_golden_bytes() {
        let (menu, recorder) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        let cases: [(Section, &str, Request, &[u8]); 7] = [
            (Section::Items, "large shield", Request::Spawn { kind: 0, index: 8 }, &[0x01, 0, 8, 0]),
            (Section::Runewords, "sample word", Request::Spawn { kind: 1, index: 0 }, &[0x01, 1, 0, 0]),
            (Section::Levels, "frigid", Request::Travel { level: 111 }, &[0x02, 111, 0]),
            (Section::Levels, "sunless isle", Request::Travel { level: 116 }, &[0x02, 116, 0]),
            (Section::Stats, "level 50", Request::SetLevel { target: 50 }, &[0x03, 50]),
            (Section::Stats, "stash gold", Request::SetStat { stat: 15, value: 2_500_000 }, &[0x04, 15, 0, 0xA0, 0x25, 0x26, 0]),
            (Section::Stats, "set gold", Request::SetStat { stat: 14, value: 1_000_000 }, &[0x04, 14, 0, 0x40, 0x42, 0x0F, 0]),
        ];
        for (section, search, request, bytes) in cases {
            pick(&menu, section, search);
            run(&menu);
            let frame = recorder.frames().pop().unwrap();
            assert_eq!(frame, bytes, "{search}");
            assert_eq!(frame, encode_request(request));
            assert_eq!(decode_request(&frame), Ok(request));
        }
        let sent = recorder.sent.lock().unwrap();
        assert_eq!(sent.len(), 7);
        assert!(sent.iter().all(|(target, channel, _)| *target == ModNetTarget::Server && *channel == CHANNEL));
    }

    #[test]
    fn running_needs_a_selection_and_logs_what_was_sent() {
        let (menu, recorder) = menu_with(SessionPolicy::LanHost);
        menu.open().unwrap();
        run(&menu);
        assert!(recorder.frames().is_empty(), "nothing selected");
        pick(&menu, Section::Items, "viper");
        assert_eq!(status_text(&menu), "Selected: Amulet of the Viper (Unique, vip)");
        run(&menu);
        assert_eq!(recorder.frames().len(), 1);
        assert_eq!(menu.latest_message().unwrap(), LogEntry { severity: Severity::Info, text: "Sent: Amulet of the Viper (Unique, vip)".into() });
        assert_eq!(status_text(&menu), "Sent: Amulet of the Viper (Unique, vip)");
    }

    #[test]
    fn replies_land_in_the_message_log() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        menu.on_reply_frame(&encode_reply(OP_SPAWN, STATUS_OK, "spawned Large Shield"));
        menu.on_reply_frame(&encode_reply(OP_SET_LEVEL, STATUS_OK, ""));
        menu.on_reply_frame(&encode_reply(OP_TRAVEL, STATUS_BAD_TARGET, "that entry is not valid any more"));
        menu.on_reply_frame(&encode_reply(OP_SET_STAT, STATUS_UNSUPPORTED, ""));
        menu.on_reply_frame(&encode_reply(OP_SPAWN, STATUS_DENIED, "not now"));
        menu.on_reply_frame(&[0x80, 1]);
        let log = menu.messages();
        let got: Vec<(Severity, &str)> = log.iter().map(|e| (e.severity, e.text.as_str())).collect();
        assert_eq!(
            got,
            [
                (Severity::Ok, "Spawn: spawned Large Shield"),
                (Severity::Ok, "Set level: done"),
                (Severity::Error, "Travel failed (bad target): that entry is not valid any more"),
                (Severity::Error, "Set stat failed (unsupported)"),
                (Severity::Refused, "Spawn denied: not now"),
                (Severity::Error, "malformed reply from the server"),
            ]
        );
        assert_eq!(status_text(&menu), "malformed reply from the server", "the open panel shows the latest line");
    }

    #[test]
    fn a_not_host_reply_reads_as_a_refusal() {
        let (menu, _) = menu_with(SessionPolicy::LanHost);
        menu.open().unwrap();
        menu.on_reply_frame(&encode_reply(OP_TRAVEL, STATUS_NOT_HOST, "only the host of the game may use the dev menu"));
        let entry = menu.latest_message().unwrap();
        assert_eq!(entry.severity, Severity::Refused);
        assert_eq!(entry.text, "Travel refused, you are not the host of this game: only the host of the game may use the dev menu");
        assert_eq!(status_text(&menu), entry.text);
        menu.on_reply_frame(&encode_reply(OP_SPAWN, STATUS_NOT_HOST, ""));
        assert_eq!(menu.latest_message().unwrap().text, "Spawn refused, you are not the host of this game");
    }

    #[test]
    fn the_message_log_is_bounded() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        for i in 0..MAX_LOG_ENTRIES + 10 {
            menu.on_reply_frame(&encode_reply(OP_SPAWN, STATUS_OK, &format!("n{i}")));
        }
        let log = menu.messages();
        assert_eq!(log.len(), MAX_LOG_ENTRIES);
        assert_eq!(log[0].text, "Spawn: n10");
        assert_eq!(log.last().unwrap().text, format!("Spawn: n{}", MAX_LOG_ENTRIES + 9));
        menu.clear_messages();
        assert!(menu.messages().is_empty());
    }

    #[test]
    fn only_the_host_seat_may_open_or_send() {
        assert!(is_host_seat(SessionPolicy::SinglePlayer) && is_host_seat(SessionPolicy::LanHost));
        assert!(!is_host_seat(SessionPolicy::ServerManaged));
        for (policy, allowed) in [
            (SessionPolicy::SinglePlayer, true),
            (SessionPolicy::LanHost, true),
            (SessionPolicy::ServerManaged, false),
        ] {
            let (menu, recorder) = menu_with(policy);
            assert_eq!(menu.is_available(), allowed);
            assert_eq!(menu.open().is_ok(), allowed);
            assert_eq!(menu.is_open(), allowed);
            let sent = menu.send(Request::SetLevel { target: 50 });
            assert_eq!(sent.is_ok(), allowed);
            assert_eq!(recorder.frames().len(), usize::from(allowed));
            if !allowed {
                assert_eq!(sent, Err(DevMenuError::NotHost));
                let entry = menu.latest_message().unwrap();
                assert_eq!(entry.severity, Severity::Refused);
                assert!(entry.text.contains("only the host"), "{}", entry.text);
            }
        }
        assert_eq!(DevMenu::new(PanelHost::new()).session_policy(), SessionPolicy::ServerManaged, "fails closed by default");
    }

    #[test]
    fn losing_the_host_seat_closes_the_panel_and_blocks_events() {
        let (menu, recorder) = menu_with(SessionPolicy::LanHost);
        menu.open().unwrap();
        pick(&menu, Section::Items, "viper");
        menu.set_session_policy(SessionPolicy::ServerManaged);
        assert!(!menu.is_open());
        run(&menu);
        assert!(recorder.frames().is_empty());
        menu.set_session_policy(SessionPolicy::LanHost);
        menu.open().unwrap();
        menu.set_session_policy(SessionPolicy::ServerManaged);
        menu.open().unwrap_err();
        assert!(!menu.is_open());
    }

    #[test]
    fn sending_without_a_channel_or_sender_fails_visibly() {
        let menu = DevMenu::new(PanelHost::new());
        menu.set_session_policy(SessionPolicy::SinglePlayer);
        assert_eq!(menu.send(Request::SetLevel { target: 5 }), Err(DevMenuError::NoSender));
        menu.bind_sender(Arc::new(Recorder::default()));
        assert_eq!(menu.send(Request::SetLevel { target: 5 }), Err(DevMenuError::NoChannel));
        let log = menu.messages();
        assert_eq!(log.len(), 2);
        assert!(log.iter().all(|e| e.severity == Severity::Error));
    }

    fn toggle_payload(mod_id: Option<&str>, action: &str, pressed: bool) -> InputActionPayload {
        InputActionPayload { mod_id: mod_id.map(str::to_owned), action: action.to_owned(), pressed, consumed: false }
    }

    #[test]
    fn the_toggle_key_opens_and_closes_and_is_consumed() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        let mut press = toggle_payload(Some(MOD_ID), TOGGLE_ACTION, true);
        menu.on_input_action(&mut press);
        assert!(press.consumed && menu.is_open());
        let mut again = toggle_payload(Some(MOD_ID), TOGGLE_ACTION, true);
        menu.on_input_action(&mut again);
        assert!(again.consumed && !menu.is_open());
    }

    #[test]
    fn the_toggle_ignores_other_mods_actions_and_releases() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        for mut payload in [
            toggle_payload(Some("other-mod"), TOGGLE_ACTION, true),
            toggle_payload(None, TOGGLE_ACTION, true),
            toggle_payload(Some(MOD_ID), "something-else", true),
            toggle_payload(Some(MOD_ID), TOGGLE_ACTION, false),
        ] {
            menu.on_input_action(&mut payload);
            assert!(!payload.consumed, "{payload:?}");
            assert!(!menu.is_open());
        }
    }

    #[test]
    fn the_toggle_key_is_not_consumed_off_the_host_seat() {
        let (menu, _) = menu_with(SessionPolicy::ServerManaged);
        let mut press = toggle_payload(Some(MOD_ID), TOGGLE_ACTION, true);
        menu.on_input_action(&mut press);
        assert!(!press.consumed && !menu.is_open());
        assert_eq!(menu.latest_message().unwrap().severity, Severity::Refused);
    }

    #[test]
    fn a_missing_catalog_shows_its_reason_and_cannot_run() {
        let menu = DevMenu::new(PanelHost::new());
        menu.set_session_policy(SessionPolicy::SinglePlayer);
        let missing = std::env::temp_dir().join(format!("dev_menu_missing_{}", std::process::id()));
        menu.load_catalog(&missing);
        menu.open().unwrap();
        assert!(rows_of(&menu).is_empty());
        assert!(status_text(&menu).starts_with("dev menu catalog unavailable: cannot read catalog"), "{}", status_text(&menu));
        assert!(!read_catalog(&missing).ok);
        let Some(PanelNode::Window { children, .. }) = menu.panels().with_panel(PANEL_ID, |v| v.tree().cloned()).flatten() else {
            panic!("window root")
        };
        let PanelNode::Row { children: buttons, .. } = &children[3] else { panic!("actions row") };
        assert!(matches!(&buttons[0], PanelNode::Button { enabled: false, .. }));
    }

    #[test]
    fn the_catalog_loads_from_the_package_directory() {
        let dir = std::env::temp_dir().join(format!("dev_menu_pkg_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data/devmenu")).unwrap();
        std::fs::write(dir.join(CATALOG_PATH), sample()).unwrap();
        let catalog = read_catalog(&dir);
        assert!(catalog.ok, "{}", catalog.error);
        assert_eq!(catalog.items.len(), 10);
        assert_eq!(catalog.kits[0].base, make_code(b"crs"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_plugin_wires_hooks_panel_events_and_replies() {
        let dir = std::env::temp_dir().join(format!("dev_menu_plugin_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("data/devmenu")).unwrap();
        std::fs::write(dir.join(CATALOG_PATH), sample()).unwrap();

        let hooks = Arc::new(HookRegistry::new());
        let recorder = Recorder::with_channel();
        let mut ctx = ModContext::new(PluginId::from(MOD_ID), hooks.clone(), None, Arc::new(StderrLogger), Some(dir.clone()))
            .with_net_sender(Some(recorder.clone() as Arc<dyn ModNetSender>));
        let panels = PanelHost::new();
        let mut plugin = DevMenuPlugin::new(panels.clone());
        let menu = plugin.menu();
        assert_eq!(plugin.metadata().id.as_str(), MOD_ID);
        plugin.on_enable(&mut ctx).unwrap();
        menu.set_session_policy(SessionPolicy::SinglePlayer);

        let mut press = toggle_payload(Some(MOD_ID), TOGGLE_ACTION, true);
        let report = hooks.dispatch::<InputAction>(&mut press);
        assert_eq!(report.invoked, 1);
        assert!(press.consumed && panels.is_open(PANEL_ID));
        assert_eq!(rows_of(&menu).len(), 10);

        let select = event(PanelEventKind::ListSelect { node_id: LIST_ID.into(), index: 0 });
        assert!(panels.dispatch_event(&hooks, select));
        assert!(panels.dispatch_event(&hooks, event(PanelEventKind::ButtonClick { node_id: RUN_ID.into() })));
        assert_eq!(recorder.frames(), [vec![OP_SPAWN, 0, 0, 0]]);

        plugin.on_net_message(&mut ctx, 0, CHANNEL, &encode_reply(OP_SPAWN, STATUS_NOT_HOST, "")).unwrap();
        assert_eq!(menu.latest_message().unwrap().severity, Severity::Refused);

        assert!(panels.dispatch_event(&hooks, event(PanelEventKind::ButtonClick { node_id: CLOSE_ID.into() })));
        assert!(!panels.is_open(PANEL_ID));
        panels.open(MOD_ID, PANEL_ID).unwrap();
        plugin.on_disable(&mut ctx).unwrap();
        assert!(!panels.is_open(PANEL_ID));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn foreign_panel_events_are_not_consumed() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        let foreign = PanelEvent { panel_id: "other.panel".into(), kind: PanelEventKind::Close };
        assert!(!menu.handle_event(&foreign));
    }
}
