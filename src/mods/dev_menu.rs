//! Client side of the `dev-menu` feature package: a 5-tab developer panel whose actions travel as `0xEC` requests.

use std::collections::VecDeque;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use d2_mod::hooks::{InputAction, InputActionPayload};
use d2_mod::net::builtin_wire::dev_menu::{
    code_string, decode_reply, encode_request, parse_catalog, Catalog, Category, Reply, Request, CATALOG_PATH,
    MAX_CATALOG_BYTES, OP_COMPLETE_QUESTS, OP_SET_LEVEL, OP_SET_STAT, OP_SPAWN, OP_TRAVEL, OP_TRAVEL_UBER,
    OP_UNLOCK_WAYPOINTS, STATUS_DENIED, STATUS_NOT_HOST, STATUS_OK, STATUS_REFUSED,
};
use d2_mod::plugin::CAP_PANEL;
use d2_mod::ui_abi::{PanelEvent, PanelEventKind, PanelNode, PanelRow, SetPanelTree, MAX_TEXT_BYTES};
use d2_mod::{
    HookFlow, LogLevel, ModConfig, ModContext, ModNetSender, ModNetTarget, ModPlugin, ModResult, Phase,
    PluginMetadata, SessionPolicy,
};

use super::package::PackageId;
use crate::ui::mod_panel_bridge::{PanelError, PanelHost};

pub const MOD_ID: &str = "dev-menu";
pub const TOGGLE_ACTION: &str = "dev-menu";
pub const PANEL_ID: &str = "dev-menu.panel";
pub const WINDOW_ID: &str = "dev-menu.window";
pub const TABS_ID: &str = "dev-menu.tabs";
pub const CATEGORIES_ID: &str = "dev-menu.categories";
pub const ITEMS_LIST_ID: &str = "dev-menu.items.list";
pub const TRAVEL_LIST_ID: &str = "dev-menu.travel.list";
pub const HELP_ID: &str = "dev-menu.help";
pub const LEVEL_INPUT_ID: &str = "dev-menu.level_input";
pub const RAISE_ID: &str = "dev-menu.raise";
pub const UNLOCK_ID: &str = "dev-menu.unlock";
pub const QUESTS_ARM_ID: &str = "dev-menu.quests_arm";
pub const QUESTS_ROW_ID: &str = "dev-menu.quests_row";
pub const QUESTS_CONFIRM_ID: &str = "dev-menu.quests_confirm";
pub const QUESTS_CANCEL_ID: &str = "dev-menu.quests_cancel";
pub const QUESTS_WARN_ID: &str = "dev-menu.quests_warn";
pub const STATUS_ID: &str = "dev-menu.status";
pub const ACTIONS_ID: &str = "dev-menu.actions";
pub const RUN_ID: &str = "dev-menu.run";
pub const CLOSE_ID: &str = "dev-menu.close";
pub const MAX_LOG_ENTRIES: usize = 64;

pub const WINDOW_W: f32 = 1794.0;
pub const WINDOW_H: f32 = 1504.0;
pub const ROW_HEIGHT: f32 = 64.0;

pub const TRAVEL_UBERS_HEADING: &str = "-- Uber levels: to the area in brackets --";
pub const TRAVEL_AREAS_HEADING: &str = "-- Areas --";

const SPAWN_KIND_ITEM: u8 = 0;
const SPAWN_KIND_KIT: u8 = 1;
const READY_STATUS: &str = "Pick an entry, then press the button.";

const COLOR_TEXT: u32 = 0xE6E6E6FF;
const COLOR_OK: u32 = 0x7FD97FFF;
const COLOR_BAD: u32 = 0xFF7F7FFF;
const COLOR_HEADING: u32 = 0xD8C99BFF;
const COLOR_UNIQUE: u32 = 0xC8B070FF;
const COLOR_SET: u32 = 0x4CD64CFF;
const COLOR_CHARM: u32 = 0x9FB6FFFF;
const COLOR_QUEST: u32 = 0xFFB24CFF;
const COLOR_RUNEWORD: u32 = 0xD8C99BFF;

/// Whether this seat may see and use the menu (single player or LAN host only).
pub const fn is_host_seat(policy: SessionPolicy) -> bool {
    policy.is_player_owned()
}

/// Top-level tab of the developer menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Section {
    Items,
    Travel,
    Character,
    Unlocks,
    Quests,
}

impl Section {
    pub const ALL: [Section; 5] = [
        Self::Items,
        Self::Travel,
        Self::Character,
        Self::Unlocks,
        Self::Quests,
    ];

    fn index(self) -> usize {
        self as usize
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::Items => "Items",
            Self::Travel => "Travel",
            Self::Character => "Character",
            Self::Unlocks => "Unlocks",
            Self::Quests => "Quests",
        }
    }

    pub const fn list_id(self) -> Option<&'static str> {
        match self {
            Self::Items => Some(ITEMS_LIST_ID),
            Self::Travel => Some(TRAVEL_LIST_ID),
            Self::Character | Self::Unlocks | Self::Quests => None,
        }
    }
}

/// Category sub-tab of the `Items` tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemFilter {
    All,
    Uniques,
    Sets,
    Charms,
    QuestMisc,
    Bases,
    Runewords,
}

impl ItemFilter {
    pub const ALL: [ItemFilter; 7] = [
        Self::All,
        Self::Uniques,
        Self::Sets,
        Self::Charms,
        Self::QuestMisc,
        Self::Bases,
        Self::Runewords,
    ];

    fn index(self) -> usize {
        self as usize
    }

    pub const fn title(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Uniques => "Uniques",
            Self::Sets => "Sets",
            Self::Charms => "Charms",
            Self::QuestMisc => "Quest / misc",
            Self::Bases => "Bases",
            Self::Runewords => "Runewords",
        }
    }

    const fn from_category(cat: Category) -> Self {
        match cat {
            Category::Unique => Self::Uniques,
            Category::Set => Self::Sets,
            Category::Charm => Self::Charms,
            Category::Quest => Self::QuestMisc,
            Category::Base => Self::Bases,
        }
    }
}

/// Selectable travel target in the `Travel` tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TravelRow {
    Uber(usize),
    Area(u16),
}

/// How serious a message-log entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Info,
    Ok,
    Refused,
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
    NotHost,
    NoSender,
    NoChannel,
    Send(String),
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

/// Reads and parses `data/devmenu/catalog.tsv` of the package directory; a failure yields `ok == false`.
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
        OP_TRAVEL | OP_TRAVEL_UBER => "Travel".to_owned(),
        OP_SET_LEVEL => "Set level".to_owned(),
        OP_SET_STAT => "Set stat".to_owned(),
        OP_UNLOCK_WAYPOINTS => "Unlock waypoints".to_owned(),
        OP_COMPLETE_QUESTS => "Complete quests".to_owned(),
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

const fn category_rgba(cat: Category) -> u32 {
    match cat {
        Category::Unique => COLOR_UNIQUE,
        Category::Set => COLOR_SET,
        Category::Charm => COLOR_CHARM,
        Category::Quest => COLOR_QUEST,
        Category::Base => COLOR_TEXT,
    }
}

fn kit_base_name(catalog: &Catalog, code: u32) -> String {
    if let Some(item) = catalog.items.iter().find(|it| it.cat == Category::Base && it.code == code) {
        return item.name.clone();
    }
    let fallback = code_string(code);
    if fallback.is_empty() { "base".to_owned() } else { fallback }
}

#[derive(Clone, Debug)]
struct ItemEntry {
    filter: ItemFilter,
    text: String,
    haystack: String,
    rgba: u32,
    kind: u8,
    index: u16,
}

#[derive(Clone, Debug)]
struct TravelEntry {
    text: String,
    haystack: String,
    rgba: u32,
    target: TravelRow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RowAction {
    Spawn { kind: u8, index: u16 },
    Travel(TravelRow),
}

impl RowAction {
    fn request(self) -> Option<Request> {
        match self {
            Self::Spawn { kind, index } => Some(Request::Spawn { kind, index }),
            Self::Travel(TravelRow::Uber(index)) => u16::try_from(index).ok().map(|index| Request::TravelUber { index }),
            Self::Travel(TravelRow::Area(level)) => Some(Request::Travel { level }),
        }
    }
}

#[derive(Clone, Debug)]
struct VisibleRow {
    text: String,
    rgba: u32,
    action: Option<RowAction>,
}

fn build_items(catalog: &Catalog) -> Vec<ItemEntry> {
    let mut out = Vec::with_capacity(catalog.items.len() + catalog.kits.len());
    for (i, item) in catalog.items.iter().enumerate() {
        let Ok(index) = u16::try_from(i) else { continue };
        let raw = if item.tag.is_empty() {
            item.name.clone()
        } else {
            format!("{} ({})", item.name, item.tag)
        };
        let text = clip(&raw, MAX_TEXT_BYTES);
        out.push(ItemEntry {
            filter: ItemFilter::from_category(item.cat),
            haystack: text.to_lowercase(),
            text,
            rgba: category_rgba(item.cat),
            kind: SPAWN_KIND_ITEM,
            index,
        });
    }
    for (i, kit) in catalog.kits.iter().enumerate() {
        let Ok(index) = u16::try_from(i) else { continue };
        let base_name = kit_base_name(catalog, kit.base);
        let raw = format!("[Kit] {}: {base_name} + {} runes, socket in order", kit.name, kit.runes.len());
        out.push(ItemEntry {
            filter: ItemFilter::Runewords,
            haystack: kit.name.to_lowercase(),
            text: clip(&raw, MAX_TEXT_BYTES),
            rgba: COLOR_RUNEWORD,
            kind: SPAWN_KIND_KIT,
            index,
        });
    }
    out
}

fn build_travel(catalog: &Catalog) -> (Vec<TravelEntry>, Vec<TravelEntry>) {
    let ubers = catalog
        .ubers
        .iter()
        .enumerate()
        .filter_map(|(i, uber)| {
            u16::try_from(i).ok()?;
            let entry_name = catalog
                .find_level(uber.entry)
                .map(|l| l.name.clone())
                .unwrap_or_else(|| format!("level {}", uber.entry));
            let suffix = if uber.how == 1 { " portal" } else { "" };
            let raw = format!("{} ({entry_name}{suffix})", uber.name);
            Some(TravelEntry {
                text: clip(&raw, MAX_TEXT_BYTES),
                haystack: format!("uber {} {entry_name}", uber.name).to_lowercase(),
                rgba: COLOR_QUEST,
                target: TravelRow::Uber(i),
            })
        })
        .collect();
    let areas = catalog
        .levels
        .iter()
        .filter_map(|level| {
            let level_id = u16::try_from(level.id).ok()?;
            let note = match level.note {
                1 => " [map only, the fight needs its normal summon]",
                2 => " [portal area]",
                _ => "",
            };
            let raw = format!("{} (Act {}){note}", level.name, level.act + 1);
            Some(TravelEntry {
                text: clip(&raw, MAX_TEXT_BYTES),
                haystack: format!("{} (act {})", level.name, level.act + 1).to_lowercase(),
                rgba: COLOR_TEXT,
                target: TravelRow::Area(level_id),
            })
        })
        .collect();
    (ubers, areas)
}

struct State {
    policy: SessionPolicy,
    catalog_dir: Option<PathBuf>,
    raw_catalog: Option<Catalog>,
    uber_config: Option<ModConfig>,
    catalog: Catalog,
    catalog_error: Option<String>,
    items: Vec<ItemEntry>,
    travel_ubers: Vec<TravelEntry>,
    travel_areas: Vec<TravelEntry>,
    section: Section,
    item_filter: ItemFilter,
    search: String,
    level_input: String,
    quest_armed: bool,
    visible: Vec<VisibleRow>,
    selected: Option<(RowAction, String)>,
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
            raw_catalog: None,
            uber_config: None,
            catalog: Catalog::default(),
            catalog_error: Some("no catalog loaded".to_owned()),
            items: Vec::new(),
            travel_ubers: Vec::new(),
            travel_areas: Vec::new(),
            section: Section::Items,
            item_filter: ItemFilter::All,
            search: String::new(),
            level_input: String::new(),
            quest_armed: false,
            visible: Vec::new(),
            selected: None,
            log: VecDeque::new(),
            status: "no catalog loaded".to_owned(),
            status_rgba: COLOR_BAD,
            sender: None,
        }
    }

    fn rebuild_catalog(&mut self, update_status: bool) {
        let Some(raw) = self.raw_catalog.clone() else { return };
        if raw.ok {
            let mut effective = raw;
            if let Some(cfg) = &self.uber_config {
                effective.apply_uber_config(cfg);
            }
            self.items = build_items(&effective);
            let (ubers, areas) = build_travel(&effective);
            self.travel_ubers = ubers;
            self.travel_areas = areas;
            self.catalog = effective;
            self.catalog_error = None;
            if update_status {
                self.set_status(READY_STATUS, COLOR_TEXT);
            }
        } else {
            self.items.clear();
            self.travel_ubers.clear();
            self.travel_areas.clear();
            self.catalog = Catalog::default();
            self.catalog_error = Some(raw.error.clone());
            if update_status {
                self.note(Severity::Error, format!("dev menu catalog unavailable: {}", raw.error));
            }
        }
        self.recompute_visible();
    }

    fn recompute_visible(&mut self) {
        let terms: Vec<String> = self.search.to_lowercase().split_whitespace().map(str::to_owned).collect();
        let matches = |haystack: &str| terms.iter().all(|t| haystack.contains(t.as_str()));
        self.visible.clear();
        match self.section {
            Section::Items => {
                for entry in &self.items {
                    if (self.item_filter == ItemFilter::All || entry.filter == self.item_filter) && matches(&entry.haystack) {
                        self.visible.push(VisibleRow {
                            text: entry.text.clone(),
                            rgba: entry.rgba,
                            action: Some(RowAction::Spawn { kind: entry.kind, index: entry.index }),
                        });
                    }
                }
            }
            Section::Travel => {
                let mut added_ubers = false;
                for entry in &self.travel_ubers {
                    if matches(&entry.haystack) {
                        if !added_ubers {
                            self.visible.push(VisibleRow {
                                text: TRAVEL_UBERS_HEADING.to_owned(),
                                rgba: COLOR_HEADING,
                                action: None,
                            });
                            added_ubers = true;
                        }
                        self.visible.push(VisibleRow {
                            text: entry.text.clone(),
                            rgba: entry.rgba,
                            action: Some(RowAction::Travel(entry.target)),
                        });
                    }
                }
                let mut added_areas_heading = false;
                for entry in &self.travel_areas {
                    if matches(&entry.haystack) {
                        if added_ubers && !added_areas_heading {
                            self.visible.push(VisibleRow {
                                text: TRAVEL_AREAS_HEADING.to_owned(),
                                rgba: COLOR_HEADING,
                                action: None,
                            });
                            added_areas_heading = true;
                        }
                        self.visible.push(VisibleRow {
                            text: entry.text.clone(),
                            rgba: entry.rgba,
                            action: Some(RowAction::Travel(entry.target)),
                        });
                    }
                }
            }
            Section::Character | Section::Unlocks | Section::Quests => {}
        }
        self.selected = None;
    }

    fn clear_stale_selection_status(&mut self) {
        if self.catalog_error.is_none() && self.status.starts_with("Selected: ") {
            self.set_status(READY_STATUS, COLOR_TEXT);
        }
    }

    fn reset_transient(&mut self) {
        self.quest_armed = false;
        self.search.clear();
        self.selected = None;
        self.recompute_visible();
        self.clear_stale_selection_status();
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

    fn tree(&self) -> SetPanelTree {
        let ready = self.catalog_error.is_none();
        let max_level = self.catalog.max_level();
        let mut children = vec![PanelNode::TabBar {
            id: TABS_ID.to_owned(),
            tabs: Section::ALL.iter().map(|s| s.title().to_owned()).collect(),
            selected: self.section.index() as u16,
        }];
        let mut action_buttons = Vec::new();
        match self.section {
            Section::Items => {
                children.push(PanelNode::TabBar {
                    id: CATEGORIES_ID.to_owned(),
                    tabs: ItemFilter::ALL.iter().map(|f| f.title().to_owned()).collect(),
                    selected: self.item_filter.index() as u16,
                });
                children.push(PanelNode::List {
                    id: ITEMS_LIST_ID.to_owned(),
                    virtual_count: self.visible.len() as u32,
                    search: true,
                    row_height: ROW_HEIGHT,
                });
                action_buttons.push(PanelNode::Button {
                    id: RUN_ID.to_owned(),
                    label: "Spawn".to_owned(),
                    enabled: ready && self.selected.is_some(),
                });
            }
            Section::Travel => {
                children.push(PanelNode::List {
                    id: TRAVEL_LIST_ID.to_owned(),
                    virtual_count: self.visible.len() as u32,
                    search: true,
                    row_height: ROW_HEIGHT,
                });
                action_buttons.push(PanelNode::Button {
                    id: RUN_ID.to_owned(),
                    label: "Travel".to_owned(),
                    enabled: ready && self.selected.is_some(),
                });
            }
            Section::Character => {
                children.push(PanelNode::TextBlock {
                    id: HELP_ID.to_owned(),
                    text: format!("Raise character level (1-{max_level}). Only raises; grants normal stat and skill points."),
                    rgba: COLOR_TEXT,
                });
                children.push(PanelNode::TextInput {
                    id: LEVEL_INPUT_ID.to_owned(),
                    value: self.level_input.clone(),
                    placeholder: format!("Target level (1-{max_level})"),
                });
                children.push(PanelNode::Button {
                    id: RAISE_ID.to_owned(),
                    label: "Raise to level".to_owned(),
                    enabled: ready,
                });
            }
            Section::Unlocks => {
                children.push(PanelNode::TextBlock {
                    id: HELP_ID.to_owned(),
                    text: "Unlock all waypoints across Normal, Nightmare, and Hell and open all Act tabs.".to_owned(),
                    rgba: COLOR_TEXT,
                });
                children.push(PanelNode::Button {
                    id: UNLOCK_ID.to_owned(),
                    label: "Unlock all waypoints".to_owned(),
                    enabled: ready,
                });
            }
            Section::Quests => {
                if self.quest_armed {
                    children.push(PanelNode::Row {
                        id: QUESTS_ROW_ID.to_owned(),
                        children: vec![
                            PanelNode::Button {
                                id: QUESTS_CONFIRM_ID.to_owned(),
                                label: "Confirm: complete quests".to_owned(),
                                enabled: ready,
                            },
                            PanelNode::Button {
                                id: QUESTS_CANCEL_ID.to_owned(),
                                label: "Cancel".to_owned(),
                                enabled: true,
                            },
                        ],
                    });
                    children.push(PanelNode::TextBlock {
                        id: QUESTS_WARN_ID.to_owned(),
                        text: "Sure? Completes quests on this difficulty. Rewards are not guaranteed.".to_owned(),
                        rgba: COLOR_BAD,
                    });
                } else {
                    children.push(PanelNode::Button {
                        id: QUESTS_ARM_ID.to_owned(),
                        label: "Advanced: complete quests".to_owned(),
                        enabled: ready,
                    });
                    children.push(PanelNode::TextBlock {
                        id: QUESTS_WARN_ID.to_owned(),
                        text: "Completes quests on the current difficulty (rewards not guaranteed).".to_owned(),
                        rgba: COLOR_QUEST,
                    });
                }
            }
        }
        children.push(PanelNode::TextBlock {
            id: STATUS_ID.to_owned(),
            text: self.status.clone(),
            rgba: self.status_rgba,
        });
        action_buttons.push(PanelNode::Button { id: CLOSE_ID.to_owned(), label: "Close".to_owned(), enabled: true });
        children.push(PanelNode::Row { id: ACTIONS_ID.to_owned(), children: action_buttons });
        SetPanelTree {
            panel_id: PANEL_ID.to_owned(),
            root: PanelNode::Window {
                id: WINDOW_ID.to_owned(),
                title: "Developer menu".to_owned(),
                w: WINDOW_W,
                h: WINDOW_H,
                children,
            },
        }
    }

    fn rows(&self) -> Vec<PanelRow> {
        self.visible
            .iter()
            .enumerate()
            .map(|(i, row)| PanelRow { index: i as u32, text: row.text.clone(), sprite: None, rgba: row.rgba })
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

    fn owner(&self) -> String {
        self.shared.package.get(MOD_ID)
    }

    pub fn is_enabled(&self) -> bool {
        self.shared.package.is_bound()
    }

    pub fn session_policy(&self) -> SessionPolicy {
        self.state().policy
    }

    pub fn is_available(&self) -> bool {
        is_host_seat(self.session_policy())
    }

    /// Sets who owns the session; closes the panel and disarms quest confirm when leaving the host seat.
    pub fn set_session_policy(&self, policy: SessionPolicy) {
        {
            let mut s = self.state();
            s.policy = policy;
            if !is_host_seat(policy) {
                s.reset_transient();
            }
        }
        if !is_host_seat(policy) {
            let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
        }
    }

    pub fn bind_sender(&self, sender: Arc<dyn ModNetSender>) {
        self.state().sender = Some(sender);
    }

    pub fn is_open(&self) -> bool {
        self.shared.panels.is_open(PANEL_ID)
    }

    pub fn messages(&self) -> Vec<LogEntry> {
        self.state().log.iter().cloned().collect()
    }

    pub fn latest_message(&self) -> Option<LogEntry> {
        self.state().log.back().cloned()
    }

    pub fn clear_messages(&self) {
        self.state().log.clear();
    }

    /// Stores `[config.dev-menu]` settings and reapplies `uber_levels` onto any loaded catalog.
    pub fn set_config(&self, config: Option<ModConfig>) {
        let should_refresh = {
            let mut s = self.state();
            s.uber_config = config;
            if s.raw_catalog.is_some() {
                s.rebuild_catalog(false);
                true
            } else {
                false
            }
        };
        if should_refresh {
            self.refresh(Refresh::TreeAndRows);
        }
    }

    /// Reads the catalog of the package directory and rebuilds the sections.
    pub fn load_catalog(&self, mod_dir: &Path) {
        self.state().catalog_dir = Some(mod_dir.to_owned());
        self.set_catalog(&read_catalog(mod_dir));
    }

    /// Installs a parsed catalog; reapplies any stored config override and reports failures in the status line.
    pub fn set_catalog(&self, catalog: &Catalog) {
        {
            let mut s = self.state();
            s.raw_catalog = Some(catalog.clone());
            s.rebuild_catalog(true);
        }
        self.refresh(Refresh::TreeAndRows);
    }

    fn refresh(&self, what: Refresh) {
        if what == Refresh::Nothing || !self.is_open() {
            return;
        }
        let (tree, rows) = {
            let s = self.state();
            let rows = (what == Refresh::TreeAndRows).then(|| s.section.list_id().map(|id| (id, s.rows()))).flatten();
            (s.tree(), rows)
        };
        let result = self.shared.panels.set_tree(&self.owner(), tree).and_then(|()| match rows {
            Some((list_id, rows)) => self.shared.panels.replace_list(&self.owner(), PANEL_ID, list_id, rows),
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
            let mut s = self.state();
            s.reset_transient();
            (s.tree(), s.section.list_id().map(|id| (id, s.rows())))
        };
        let shown = self.shared.panels.set_tree(&self.owner(), tree).and_then(|()| match rows {
            Some((list_id, rows)) => self.shared.panels.replace_list(&self.owner(), PANEL_ID, list_id, rows),
            None => Ok(()),
        });
        if let Err(e) = shown {
            let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
            return Err(e.into());
        }
        Ok(())
    }

    pub fn close(&self) -> Result<bool, DevMenuError> {
        self.state().reset_transient();
        Ok(self.shared.panels.close(&self.owner(), PANEL_ID)?)
    }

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

    /// Opens or closes the panel on the toggle key press; unconsumed off the host seat.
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
            self.state().reset_transient();
            return true;
        }
        if !self.is_available() {
            self.state().reset_transient();
            let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
            return true;
        }
        let refresh = match &event.kind {
            PanelEventKind::TabSelect { node_id, index } if node_id == TABS_ID => {
                let Some(&section) = Section::ALL.get(usize::from(*index)) else { return true };
                let mut s = self.state();
                s.section = section;
                s.search.clear();
                s.quest_armed = false;
                s.recompute_visible();
                s.clear_stale_selection_status();
                Refresh::TreeAndRows
            }
            PanelEventKind::TabSelect { node_id, index } if node_id == CATEGORIES_ID => {
                let Some(&filter) = ItemFilter::ALL.get(usize::from(*index)) else { return true };
                let mut s = self.state();
                s.item_filter = filter;
                s.recompute_visible();
                s.clear_stale_selection_status();
                Refresh::TreeAndRows
            }
            PanelEventKind::SearchChange { node_id, text } => {
                let mut s = self.state();
                if s.section.list_id() != Some(node_id.as_str()) {
                    return true;
                }
                s.search = text.clone();
                s.recompute_visible();
                s.clear_stale_selection_status();
                Refresh::TreeAndRows
            }
            PanelEventKind::TextChange { node_id, text } if node_id == LEVEL_INPUT_ID => {
                self.state().level_input = clip(text, MAX_TEXT_BYTES);
                Refresh::Tree
            }
            PanelEventKind::ListSelect { node_id, index } => {
                let mut s = self.state();
                if s.section.list_id() != Some(node_id.as_str()) {
                    return true;
                }
                let picked = s.visible.get(*index as usize).and_then(|row| row.action.map(|a| (a, row.text.clone())));
                s.selected = picked;
                match s.selected.clone() {
                    Some((_, text)) => s.set_status(&format!("Selected: {text}"), COLOR_TEXT),
                    None => s.clear_stale_selection_status(),
                }
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == RUN_ID => {
                self.run_selected();
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == RAISE_ID => {
                self.run_raise_level();
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == UNLOCK_ID => {
                self.run_unlock_waypoints();
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == QUESTS_ARM_ID => {
                let mut s = self.state();
                if s.catalog_error.is_none() {
                    s.quest_armed = true;
                }
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == QUESTS_CONFIRM_ID => {
                self.run_complete_quests();
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == QUESTS_CANCEL_ID => {
                self.state().quest_armed = false;
                Refresh::Tree
            }
            PanelEventKind::ButtonClick { node_id } if node_id == CLOSE_ID => {
                self.state().reset_transient();
                let _ = self.shared.panels.close(&self.owner(), PANEL_ID);
                Refresh::Nothing
            }
            _ => Refresh::Nothing,
        };
        self.refresh(refresh);
        true
    }

    fn run_selected(&self) {
        let picked = {
            let s = self.state();
            if s.catalog_error.is_some() {
                return;
            }
            s.selected.clone()
        };
        let Some((action, text)) = picked else { return };
        let Some(request) = action.request() else { return };
        if self.send(request).is_ok() {
            self.state().note(Severity::Info, format!("Sent: {text}"));
        }
    }

    fn run_raise_level(&self) {
        let parsed = {
            let mut s = self.state();
            if s.catalog_error.is_some() {
                return;
            }
            let max_level = s.catalog.max_level();
            match s.level_input.trim().parse::<u8>() {
                Ok(target) if target >= 1 && target <= max_level => Some(target),
                _ => {
                    s.note(Severity::Error, format!("Enter a level from 1 to {max_level}."));
                    None
                }
            }
        };
        let Some(target) = parsed else { return };
        if self.send(Request::SetLevel { target }).is_ok() {
            self.state().note(Severity::Info, format!("Sent: Raise to level {target}"));
        }
    }

    fn run_unlock_waypoints(&self) {
        if self.state().catalog_error.is_some() {
            return;
        }
        if self.send(Request::UnlockWaypoints).is_ok() {
            self.state().note(Severity::Info, "Sent: Unlock all waypoints".to_owned());
        }
    }

    fn run_complete_quests(&self) {
        let armed = {
            let mut s = self.state();
            if s.catalog_error.is_some() || !s.quest_armed {
                return;
            }
            s.quest_armed = false;
            true
        };
        if armed && self.send(Request::CompleteQuests).is_ok() {
            self.state().note(Severity::Info, "Sent: Complete quests".to_owned());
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

    pub fn menu(&self) -> DevMenu {
        self.menu.clone()
    }
}

impl ModPlugin for DevMenuPlugin {
    fn metadata(&self) -> PluginMetadata {
        let mut meta = PluginMetadata::new(MOD_ID, "Dev Menu", "0.1.0");
        meta.required = false;
        meta.capabilities = CAP_PANEL;
        meta.description = "Spawn items, travel, raise levels, unlock waypoints, and complete quests in games the player owns.".to_owned();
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
        {
            let mut s = self.menu.state();
            s.sender = None;
            s.reset_transient();
        }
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
        decode_request, encode_reply, make_code, MAX_LEVEL, STATUS_BAD_TARGET, STATUS_UNSUPPORTED,
    };
    use d2_mod::plugin::StderrLogger;
    use d2_mod::{HookRegistry, ModManifest, PluginId};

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
            "I\tU\tjew\t7\t1803\t0\tSkill Stone: Frost Bolt (Sorceress)",
            "I\tU\tjew\t7\t1804\t0\tSkill Stone: Whirlwind (Barbarian)",
            "I\tB\tcrs\t0\t-1\t3\tCrystal Sword",
            "I\tB\tlrg\t0\t-1\t4\tLarge Shield",
            "I\tU\tswd\t7\t12\t2\tGull",
            "L\t1\t0\t0\t0\tRogue Encampment",
            "L\t39\t0\t2\t255\tSecret Meadow",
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

    fn select_tab(menu: &DevMenu, section: Section) {
        assert!(menu.handle_event(&event(PanelEventKind::TabSelect { node_id: TABS_ID.into(), index: section.index() as u16 })));
    }

    fn select_category(menu: &DevMenu, filter: ItemFilter) {
        assert!(menu.handle_event(&event(PanelEventKind::TabSelect { node_id: CATEGORIES_ID.into(), index: filter.index() as u16 })));
    }

    fn click(menu: &DevMenu, node_id: &str) {
        assert!(menu.handle_event(&event(PanelEventKind::ButtonClick { node_id: node_id.into() })));
    }

    fn active_list_id(menu: &DevMenu) -> &'static str {
        menu.state().section.list_id().expect("active tab has a list")
    }

    fn rows_of(menu: &DevMenu) -> Vec<String> {
        let list_id = active_list_id(menu);
        menu.panels()
            .with_panel(PANEL_ID, |v| {
                let n = v.row_count(list_id) as u32;
                v.rows(list_id, 0..n).map(|r| r.text.clone()).collect()
            })
            .unwrap_or_default()
    }

    fn tree_of(menu: &DevMenu) -> PanelNode {
        menu.panels().with_panel(PANEL_ID, |v| v.tree().cloned()).flatten().expect("panel tree")
    }

    fn find_node<'a>(node: &'a PanelNode, target: &str) -> Option<&'a PanelNode> {
        let id = match node {
            PanelNode::Window { id, .. }
            | PanelNode::TabBar { id, .. }
            | PanelNode::List { id, .. }
            | PanelNode::TextBlock { id, .. }
            | PanelNode::Button { id, .. }
            | PanelNode::Row { id, .. }
            | PanelNode::TextInput { id, .. } => id.as_str(),
        };
        if id == target {
            return Some(node);
        }
        match node {
            PanelNode::Window { children, .. } | PanelNode::Row { children, .. } => {
                children.iter().find_map(|c| find_node(c, target))
            }
            _ => None,
        }
    }

    fn status_text(menu: &DevMenu) -> String {
        match find_node(&tree_of(menu), STATUS_ID) {
            Some(PanelNode::TextBlock { text, .. }) => text.clone(),
            _ => String::new(),
        }
    }

    fn button_enabled(menu: &DevMenu, id: &str) -> Option<bool> {
        match find_node(&tree_of(menu), id) {
            Some(PanelNode::Button { enabled, .. }) => Some(*enabled),
            _ => None,
        }
    }

    #[test]
    fn mod_id_matches_the_server_package() {
        assert_eq!(MOD_ID, "dev-menu");
    }

    #[test]
    fn five_tabs_and_window_sizing_match_spec() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        let tree = tree_of(&menu);
        let PanelNode::Window { w, h, children, .. } = &tree else { panic!("window root") };
        assert_eq!((*w, *h), (1794.0, 1504.0));
        assert!(matches!(
            &children[0],
            PanelNode::TabBar { id, tabs, selected: 0 }
                if id == TABS_ID && tabs == &["Items", "Travel", "Character", "Unlocks", "Quests"]
        ));
        assert!(matches!(
            &children[1],
            PanelNode::TabBar { id, tabs, selected: 0 }
                if id == CATEGORIES_ID
                    && tabs == &["All", "Uniques", "Sets", "Charms", "Quest / misc", "Bases", "Runewords"]
        ));
        assert!(matches!(
            &children[2],
            PanelNode::List { id, search: true, row_height, virtual_count: 11 }
                if id == ITEMS_LIST_ID && (*row_height - 64.0).abs() < f32::EPSILON
        ));
        select_tab(&menu, Section::Travel);
        assert!(matches!(
            find_node(&tree_of(&menu), TRAVEL_LIST_ID),
            Some(PanelNode::List { id, search: true, row_height, .. })
                if id == TRAVEL_LIST_ID && (*row_height - 64.0).abs() < f32::EPSILON
        ));
        assert!(find_node(&tree_of(&menu), ITEMS_LIST_ID).is_none());
        assert_ne!(ITEMS_LIST_ID, TRAVEL_LIST_ID);
    }

    #[test]
    fn items_seven_category_filters_per_skill_search_and_spawn_opcodes() {
        let (menu, recorder) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();

        let all = rows_of(&menu);
        assert_eq!(all.len(), 11);
        assert_eq!(all[0], "Amulet of the Viper");
        assert_eq!(all[1], "Sample Charm (retired row)");
        assert_eq!(all.last().unwrap(), "[Kit] Sample Word: Crystal Sword + 2 runes, socket in order");

        select_category(&menu, ItemFilter::Uniques);
        assert_eq!(
            rows_of(&menu),
            [
                "Amulet of the Viper",
                "Skill Stone: Frost Bolt (Sorceress)",
                "Skill Stone: Whirlwind (Barbarian)",
                "Gull",
            ]
        );
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: ITEMS_LIST_ID.into(), text: "frost sorceress".into() }));
        assert_eq!(rows_of(&menu), ["Skill Stone: Frost Bolt (Sorceress)"]);
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: ITEMS_LIST_ID.into(), index: 0 }));
        assert_eq!(button_enabled(&menu, RUN_ID), Some(true));
        assert_eq!(status_text(&menu), "Selected: Skill Stone: Frost Bolt (Sorceress)");
        click(&menu, RUN_ID);
        assert_eq!(decode_request(recorder.frames().last().unwrap()), Ok(Request::Spawn { kind: 0, index: 5 }));

        // Switching category preserves active search query while clearing selection and stale Selected status.
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: ITEMS_LIST_ID.into(), index: 0 }));
        assert_eq!(status_text(&menu), "Selected: Skill Stone: Frost Bolt (Sorceress)");
        select_category(&menu, ItemFilter::All);
        assert_eq!(rows_of(&menu), ["Skill Stone: Frost Bolt (Sorceress)"]);
        assert_eq!(button_enabled(&menu, RUN_ID), Some(false));
        assert_eq!(status_text(&menu), READY_STATUS);

        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: ITEMS_LIST_ID.into(), text: String::new() }));
        select_category(&menu, ItemFilter::Sets);
        assert_eq!(rows_of(&menu), ["Sample Set Shield"]);
        select_category(&menu, ItemFilter::Charms);
        assert_eq!(rows_of(&menu), ["Sample Charm (retired row)"]);
        select_category(&menu, ItemFilter::QuestMisc);
        assert_eq!(rows_of(&menu), ["Horadric Cube"]);
        select_category(&menu, ItemFilter::Bases);
        assert_eq!(rows_of(&menu), ["Short Sword", "Crystal Sword", "Large Shield"]);
        select_category(&menu, ItemFilter::Runewords);
        assert_eq!(rows_of(&menu), ["[Kit] Sample Word: Crystal Sword + 2 runes, socket in order"]);
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: ITEMS_LIST_ID.into(), index: 0 }));
        click(&menu, RUN_ID);
        assert_eq!(decode_request(recorder.frames().last().unwrap()), Ok(Request::Spawn { kind: 1, index: 0 }));
    }

    #[test]
    fn travel_lists_ubers_first_headings_unselectable_labels_and_opcodes() {
        let (menu, recorder) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        select_tab(&menu, Section::Travel);

        let all = rows_of(&menu);
        assert_eq!(all[0], TRAVEL_UBERS_HEADING);
        assert_eq!(all[1], "Hidden Grove (Tomb Level 1)");
        assert_eq!(all[2], "Sunless Isle (Glacial Trail)");
        assert_eq!(all[3], "Sunless Isle (Frigid Highlands portal)");
        assert_eq!(all[4], TRAVEL_AREAS_HEADING);
        assert_eq!(all[5], "Rogue Encampment (Act 1)");
        assert_eq!(all[6], "Secret Meadow (Act 1) [portal area]");
        assert_eq!(all[8], "Sunless Isle (Act 5) [map only, the fight needs its normal summon]");

        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: TRAVEL_LIST_ID.into(), index: 0 }));
        assert_eq!(button_enabled(&menu, RUN_ID), Some(false));
        click(&menu, RUN_ID);
        assert!(recorder.frames().is_empty());

        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: TRAVEL_LIST_ID.into(), index: 3 }));
        assert_eq!(button_enabled(&menu, RUN_ID), Some(true));
        assert_eq!(status_text(&menu), "Selected: Sunless Isle (Frigid Highlands portal)");
        click(&menu, RUN_ID);
        assert_eq!(decode_request(recorder.frames().last().unwrap()), Ok(Request::TravelUber { index: 2 }));

        // Selecting a valid target then clicking a heading clears both selection and stale Selected status.
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: TRAVEL_LIST_ID.into(), index: 3 }));
        assert_eq!(status_text(&menu), "Selected: Sunless Isle (Frigid Highlands portal)");
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: TRAVEL_LIST_ID.into(), index: 4 }));
        assert_eq!(button_enabled(&menu, RUN_ID), Some(false), "clicking the Areas heading clears selection");
        assert_eq!(status_text(&menu), READY_STATUS, "clicking a heading clears stale Selected status");

        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: TRAVEL_LIST_ID.into(), text: "uber".into() }));
        assert_eq!(
            rows_of(&menu),
            [
                TRAVEL_UBERS_HEADING,
                "Hidden Grove (Tomb Level 1)",
                "Sunless Isle (Glacial Trail)",
                "Sunless Isle (Frigid Highlands portal)",
            ]
        );

        // When no uber matches, the redundant Areas heading is omitted.
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: TRAVEL_LIST_ID.into(), text: "rogue".into() }));
        assert_eq!(rows_of(&menu), ["Rogue Encampment (Act 1)"]);

        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: TRAVEL_LIST_ID.into(), text: "frigid".into() }));
        assert_eq!(
            rows_of(&menu),
            [
                TRAVEL_UBERS_HEADING,
                "Sunless Isle (Frigid Highlands portal)",
                TRAVEL_AREAS_HEADING,
                "Frigid Highlands (Act 5)",
            ]
        );
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: TRAVEL_LIST_ID.into(), index: 3 }));
        click(&menu, RUN_ID);
        assert_eq!(decode_request(recorder.frames().last().unwrap()), Ok(Request::Travel { level: 111 }));
    }

    #[test]
    fn close_and_reopen_clears_search_and_selection_and_distinct_list_ids_isolate_events() {
        let (menu, recorder) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: ITEMS_LIST_ID.into(), text: "viper".into() }));
        assert_eq!(rows_of(&menu), ["Amulet of the Viper"]);
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: ITEMS_LIST_ID.into(), index: 0 }));
        assert_eq!(button_enabled(&menu, RUN_ID), Some(true));
        assert_eq!(status_text(&menu), "Selected: Amulet of the Viper");

        // Close via API and reopen: search filter, selection, and Selected status are reset.
        menu.close().unwrap();
        menu.open().unwrap();
        assert_eq!(rows_of(&menu).len(), 11);
        assert_eq!(button_enabled(&menu, RUN_ID), Some(false));
        assert_eq!(status_text(&menu), READY_STATUS);

        // Events tagged with the inactive tab's list id are ignored.
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: TRAVEL_LIST_ID.into(), text: "uber".into() }));
        assert_eq!(rows_of(&menu).len(), 11);

        // Close via PanelEventKind::Close and reopen on Travel tab: filter and selection are reset.
        select_tab(&menu, Section::Travel);
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: TRAVEL_LIST_ID.into(), text: "rogue".into() }));
        assert_eq!(rows_of(&menu), ["Rogue Encampment (Act 1)"]);
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: TRAVEL_LIST_ID.into(), index: 0 }));
        assert_eq!(button_enabled(&menu, RUN_ID), Some(true));
        menu.handle_event(&event(PanelEventKind::Close));
        menu.open().unwrap();
        assert_eq!(rows_of(&menu)[0], TRAVEL_UBERS_HEADING);
        assert_eq!(button_enabled(&menu, RUN_ID), Some(false));
        assert_eq!(status_text(&menu), READY_STATUS);
        click(&menu, RUN_ID);
        assert!(recorder.frames().is_empty());
    }

    #[test]
    fn uber_config_override_works_before_and_after_catalog_load_and_falls_back() {
        let cfg = ModManifest::parse_toml(
            r#"
            id = 'dev'
            name = 'Dev'
            [[config.dev-menu.uber_levels]]
            name = 'Config Trial'
            level_id = 59
            entry_level_id = 55
            portal = true
            map_only = true
            "#,
        )
        .unwrap()
        .config;

        // Config arrives before catalog load (before on_enable).
        let before = DevMenu::new(PanelHost::new());
        before.set_session_policy(SessionPolicy::SinglePlayer);
        before.set_config(Some(cfg.clone()));
        before.set_catalog(&parse_catalog(&sample()));
        before.open().unwrap();
        select_tab(&before, Section::Travel);
        let rows = rows_of(&before);
        assert_eq!(rows[0], TRAVEL_UBERS_HEADING);
        assert_eq!(rows[1], "Config Trial (Tomb Level 1 portal)");
        assert_eq!(rows[2], TRAVEL_AREAS_HEADING);
        assert!(rows.iter().any(|r| r == "Hidden Grove (Act 2) [map only, the fight needs its normal summon]"), "{rows:?}");

        // Config arrives after catalog load (after on_enable), then clears back to catalog fallback.
        let (after, _) = menu_with(SessionPolicy::SinglePlayer);
        after.open().unwrap();
        select_tab(&after, Section::Travel);
        assert_eq!(rows_of(&after)[1], "Hidden Grove (Tomb Level 1)");
        after.set_config(Some(cfg));
        assert_eq!(rows_of(&after)[1], "Config Trial (Tomb Level 1 portal)");
        after.set_config(None);
        assert_eq!(rows_of(&after)[1], "Hidden Grove (Tomb Level 1)");
    }

    #[test]
    fn character_tab_text_input_validates_and_sends_set_level() {
        let (menu, recorder) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        select_tab(&menu, Section::Character);

        assert!(matches!(
            find_node(&tree_of(&menu), HELP_ID),
            Some(PanelNode::TextBlock { text, .. })
                if text == "Raise character level (1-120). Only raises; grants normal stat and skill points."
        ));
        assert!(matches!(
            find_node(&tree_of(&menu), LEVEL_INPUT_ID),
            Some(PanelNode::TextInput { value, placeholder, .. })
                if value.is_empty() && placeholder == "Target level (1-120)"
        ));

        for bad in ["", "   ", "0", "121", "999", "-5", "abc"] {
            menu.handle_event(&event(PanelEventKind::TextChange { node_id: LEVEL_INPUT_ID.into(), text: bad.into() }));
            click(&menu, RAISE_ID);
            assert!(recorder.frames().is_empty(), "invalid input {bad:?} must not send");
            assert_eq!(status_text(&menu), "Enter a level from 1 to 120.");
        }

        menu.handle_event(&event(PanelEventKind::TextChange { node_id: LEVEL_INPUT_ID.into(), text: " 50 ".into() }));
        assert!(matches!(
            find_node(&tree_of(&menu), LEVEL_INPUT_ID),
            Some(PanelNode::TextInput { value, .. }) if value == " 50 "
        ));
        click(&menu, RAISE_ID);
        assert_eq!(recorder.frames(), [encode_request(Request::SetLevel { target: 50 })]);

        // Custom catalog max_level (e.g. 99-cap thresholds) updates bounds and placeholder.
        let mut cap99 = parse_catalog(&sample());
        cap99.thresholds = [[-1; MAX_LEVEL]; 8];
        for lvl in 0..99 {
            cap99.thresholds[0][lvl] = (lvl as i32) * 1000;
        }
        menu.set_catalog(&cap99);
        assert!(matches!(
            find_node(&tree_of(&menu), LEVEL_INPUT_ID),
            Some(PanelNode::TextInput { placeholder, .. }) if placeholder == "Target level (1-99)"
        ));
        menu.handle_event(&event(PanelEventKind::TextChange { node_id: LEVEL_INPUT_ID.into(), text: "100".into() }));
        click(&menu, RAISE_ID);
        assert_eq!(recorder.frames().len(), 1);
        assert_eq!(status_text(&menu), "Enter a level from 1 to 99.");
    }

    #[test]
    fn unlocks_tab_sends_unlock_waypoints() {
        let (menu, recorder) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        select_tab(&menu, Section::Unlocks);

        assert!(matches!(
            find_node(&tree_of(&menu), HELP_ID),
            Some(PanelNode::TextBlock { text, .. })
                if text == "Unlock all waypoints across Normal, Nightmare, and Hell and open all Act tabs."
        ));
        click(&menu, UNLOCK_ID);
        assert_eq!(recorder.frames(), [vec![OP_UNLOCK_WAYPOINTS]]);
    }

    #[test]
    fn quests_tab_requires_two_step_confirm_and_disarms_on_cancel_tab_switch_and_close() {
        let (menu, recorder) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        select_tab(&menu, Section::Quests);

        assert!(find_node(&tree_of(&menu), QUESTS_ARM_ID).is_some());
        assert!(find_node(&tree_of(&menu), QUESTS_CONFIRM_ID).is_none());
        assert!(matches!(
            find_node(&tree_of(&menu), QUESTS_WARN_ID),
            Some(PanelNode::TextBlock { text, .. })
                if text == "Completes quests on the current difficulty (rewards not guaranteed)."
        ));

        // Arming does not send; cancel disarms.
        click(&menu, QUESTS_ARM_ID);
        assert!(recorder.frames().is_empty());
        assert!(find_node(&tree_of(&menu), QUESTS_CONFIRM_ID).is_some());
        assert!(find_node(&tree_of(&menu), QUESTS_CANCEL_ID).is_some());
        assert!(matches!(
            find_node(&tree_of(&menu), QUESTS_WARN_ID),
            Some(PanelNode::TextBlock { text, .. })
                if text == "Sure? Completes quests on this difficulty. Rewards are not guaranteed."
        ));
        click(&menu, QUESTS_CANCEL_ID);
        assert!(find_node(&tree_of(&menu), QUESTS_ARM_ID).is_some());
        assert!(recorder.frames().is_empty());

        // Tab switch disarms.
        click(&menu, QUESTS_ARM_ID);
        select_tab(&menu, Section::Items);
        select_tab(&menu, Section::Quests);
        assert!(find_node(&tree_of(&menu), QUESTS_ARM_ID).is_some());

        // Panel close (API, Close button, and PanelEventKind::Close) disarms.
        click(&menu, QUESTS_ARM_ID);
        menu.close().unwrap();
        menu.open().unwrap();
        assert!(find_node(&tree_of(&menu), QUESTS_ARM_ID).is_some());

        click(&menu, QUESTS_ARM_ID);
        click(&menu, CLOSE_ID);
        menu.open().unwrap();
        assert!(find_node(&tree_of(&menu), QUESTS_ARM_ID).is_some());

        click(&menu, QUESTS_ARM_ID);
        menu.handle_event(&event(PanelEventKind::Close));
        menu.open().unwrap();
        assert!(find_node(&tree_of(&menu), QUESTS_ARM_ID).is_some());

        // Confirm sends OP_COMPLETE_QUESTS and disarms.
        click(&menu, QUESTS_ARM_ID);
        click(&menu, QUESTS_CONFIRM_ID);
        assert_eq!(recorder.frames(), [vec![OP_COMPLETE_QUESTS]]);
        assert!(find_node(&tree_of(&menu), QUESTS_ARM_ID).is_some());
    }

    #[test]
    fn running_needs_a_selection_and_logs_what_was_sent() {
        let (menu, recorder) = menu_with(SessionPolicy::LanHost);
        menu.open().unwrap();
        click(&menu, RUN_ID);
        assert!(recorder.frames().is_empty(), "nothing selected");
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: ITEMS_LIST_ID.into(), text: "viper".into() }));
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: ITEMS_LIST_ID.into(), index: 0 }));
        assert_eq!(status_text(&menu), "Selected: Amulet of the Viper");
        click(&menu, RUN_ID);
        assert_eq!(recorder.frames().len(), 1);
        assert_eq!(menu.latest_message().unwrap(), LogEntry { severity: Severity::Info, text: "Sent: Amulet of the Viper".into() });
        assert_eq!(status_text(&menu), "Sent: Amulet of the Viper");
    }

    #[test]
    fn replies_land_in_the_message_log() {
        let (menu, _) = menu_with(SessionPolicy::SinglePlayer);
        menu.open().unwrap();
        menu.on_reply_frame(&encode_reply(OP_SPAWN, STATUS_OK, "spawned Large Shield"));
        menu.on_reply_frame(&encode_reply(OP_SET_LEVEL, STATUS_OK, ""));
        menu.on_reply_frame(&encode_reply(OP_TRAVEL, STATUS_BAD_TARGET, "that entry is not valid any more"));
        menu.on_reply_frame(&encode_reply(OP_SET_STAT, STATUS_UNSUPPORTED, ""));
        menu.on_reply_frame(&encode_reply(OP_UNLOCK_WAYPOINTS, STATUS_OK, "unlocked 39 waypoints"));
        menu.on_reply_frame(&encode_reply(OP_COMPLETE_QUESTS, STATUS_OK, "completed quests"));
        menu.on_reply_frame(&encode_reply(OP_TRAVEL_UBER, STATUS_OK, "arrived in Tomb Level 1"));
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
                (Severity::Ok, "Unlock waypoints: unlocked 39 waypoints"),
                (Severity::Ok, "Complete quests: completed quests"),
                (Severity::Ok, "Travel: arrived in Tomb Level 1"),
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
        menu.handle_event(&event(PanelEventKind::SearchChange { node_id: ITEMS_LIST_ID.into(), text: "viper".into() }));
        menu.handle_event(&event(PanelEventKind::ListSelect { node_id: ITEMS_LIST_ID.into(), index: 0 }));
        menu.set_session_policy(SessionPolicy::ServerManaged);
        assert!(!menu.is_open());
        click(&menu, RUN_ID);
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
        assert_eq!(button_enabled(&menu, RUN_ID), Some(false));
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
        assert_eq!(rows_of(&menu).len(), 11);

        let select = event(PanelEventKind::ListSelect { node_id: ITEMS_LIST_ID.into(), index: 0 });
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
