//! Host registry of the reference panels the enabled mods declare (`[[reference_panels]]` of `mod.toml`).
//!
//! - **Register.** [`RefPanelHost::register_from_manifests`] takes the enabled mods' manifests with their directories. Each declared file is resolved
//!   under its mod directory ([`open_reference_file`]: `d2_mod::confined_fs`, no `..`, no absolute path, no symlink, regular files only, one
//!   handle for check and read); a refused declaration is reported and never registered.
//! - **Bounded.** Panel count, bytes per file, bytes over all files and parsed bytes over all tables are capped ([`MAX_REFERENCE_PANELS`] and the byte limits).
//!   [`OpenSlots`] caps the files [`prepare_decls`] opens before any is read, and [`ParsedMemoryBudget`] charges a parsed table inside the worker, so a table
//!   queued unread is already counted and a dropped one releases its bytes.
//! - **Load once, off the UI thread.** Registering queues the read and parse on the host's one [`BoundedLoader`] worker; the UI thread only calls
//!   [`RefPanelHost::poll_ready`] (a non-blocking channel check). A panel dropped (reloaded, unregistered, cleared) supersedes its job through its [`Lane`].
//!   A panel opened while it loads opens as soon as it is ready.
//! - **Use.** The window toggles a panel by id or manifest key ([`RefPanelHost::toggle_by_id`], [`RefPanelHost::toggle_by_key`]), then forwards
//!   keys and draws [`RefPanelHost::active_panel_mut`] while it is open. One panel is open at a time.
use crate::ui::bounded_loader::{BoundedLoader, Lane, ReadError, Ticket, read_limited};
use d2_mod::confined_fs::open_confined_file;
use d2_mod::data_patch::{ModManifest, ReferencePanelDecl};
use d2r_ui::ref_panel::{RefPanelState, RefTable};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};

/// Most panels registered at once.
pub const MAX_REFERENCE_PANELS: usize = 16;
/// Largest table file a panel reads; a larger file fails to load.
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;
/// Bytes of table files all registered panels may hold together.
pub const MAX_TOTAL_FILE_BYTES: u64 = 64 * 1024 * 1024;
/// Bytes the parsed tables may retain together (`RefTable::retained_bytes`).
pub const MAX_TOTAL_PARSED_BYTES: usize = 96 * 1024 * 1024;

/// A declaration the host refused or adjusted at registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegisterIssue {
    pub mod_id: String,
    pub panel_id: String,
    pub message: String,
    /// The panel was not registered (otherwise it was, with the adjustment the message names).
    pub rejected: bool,
}

/// Where a registered panel's table is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelStatus {
    Loading,
    Ready { entries: usize },
    Failed(String),
}

/// What toggling a panel did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Toggle {
    Opened,
    Closed,
    /// The table is still loading; the panel opens when it is ready (toggle again to cancel).
    Loading,
    Failed(String),
    Unknown,
}

/// A registered panel, as the window lists it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelInfo {
    pub mod_id: String,
    pub id: String,
    pub title: String,
    pub key: Option<String>,
    pub status: PanelStatus,
    pub open: bool,
}

/// A panel whose load finished ([`RefPanelHost::poll_ready`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LoadEvent {
    pub mod_id: String,
    pub panel_id: String,
    /// The table's entry count, or why it failed.
    pub result: Result<usize, String>,
}

/// Parsed bytes all tables (loaded or queued unread) may hold together; shared by every worker job.
#[derive(Clone, Debug)]
pub struct ParsedMemoryBudget {
    used: Arc<AtomicUsize>,
    limit: usize,
}

impl Default for ParsedMemoryBudget {
    fn default() -> Self {
        Self::with_limit(MAX_TOTAL_PARSED_BYTES)
    }
}

impl ParsedMemoryBudget {
    pub fn with_limit(limit: usize) -> Self {
        Self { used: Arc::new(AtomicUsize::new(0)), limit }
    }

    /// Charges `bytes` if the total stays within the limit; the reservation releases them when dropped.
    pub fn try_reserve(&self, bytes: usize) -> Option<BudgetReservation> {
        self.used.try_update(Ordering::SeqCst, Ordering::SeqCst, |used| used.checked_add(bytes).filter(|&sum| sum <= self.limit)).ok()?;
        Some(BudgetReservation { used: Arc::clone(&self.used), bytes })
    }

    /// Bytes currently charged.
    pub fn used(&self) -> usize {
        self.used.load(Ordering::SeqCst)
    }
}

/// Bytes charged to a [`ParsedMemoryBudget`], released on drop (a cancelled, rejected, unregistered or reloaded table).
#[derive(Debug)]
pub struct BudgetReservation {
    used: Arc<AtomicUsize>,
    bytes: usize,
}

impl Drop for BudgetReservation {
    fn drop(&mut self) {
        self.used.fetch_sub(self.bytes, Ordering::SeqCst);
    }
}

/// A parsed table with the budget it holds.
type Loaded = Result<(Arc<RefTable>, BudgetReservation), String>;

enum Load {
    Loading(Receiver<Loaded>),
    Ready(Box<RefPanelState>),
    Failed(String),
}

struct HostPanel {
    mod_id: String,
    id: String,
    title: String,
    key: Option<String>,
    load: Load,
    want_open: bool,
    /// Bytes of the table file counted against [`MAX_TOTAL_FILE_BYTES`] (0 once a load failed).
    reserved: u64,
    /// The parsed bytes of a ready table, charged to the host's [`ParsedMemoryBudget`] until the panel is dropped.
    parsed: Option<BudgetReservation>,
    lane: Lane,
}

impl Drop for HostPanel {
    fn drop(&mut self) {
        self.lane.cancel();
    }
}

impl HostPanel {
    fn is_open(&self) -> bool {
        match &self.load {
            Load::Ready(state) => state.is_open(),
            Load::Loading(_) => self.want_open,
            Load::Failed(_) => false,
        }
    }

    fn status(&self) -> PanelStatus {
        match &self.load {
            Load::Loading(_) => PanelStatus::Loading,
            Load::Ready(state) => PanelStatus::Ready { entries: state.table().entries.len() },
            Load::Failed(why) => PanelStatus::Failed(why.clone()),
        }
    }

    fn close(&mut self) {
        self.want_open = false;
        if let Load::Ready(state) = &mut self.load {
            state.close();
        }
    }
}

/// Opens `rel` as a regular file strictly confined inside `mod_dir` (`d2_mod::confined_fs`): validation and open share one handle, so a swapped
/// symlink, a path escape or a FIFO cannot slip in between a check and the read.
pub fn open_reference_file(mod_dir: &Path, rel: &str) -> Result<File, String> {
    open_confined_file(mod_dir, rel, true).map_err(|err| format!("file {rel:?}: {err}"))
}

/// A declaration whose file was opened (and sized) ahead of registration, so registering does no disk work.
#[derive(Debug)]
pub struct PreparedDecl {
    pub decl: ReferencePanelDecl,
    pub file: Result<(File, u64), String>,
}

/// Reference files that may still be opened before registration; every successful open takes one, so excess declarations never hold a handle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenSlots(usize);

impl OpenSlots {
    pub fn new(slots: usize) -> Self {
        Self(slots)
    }

    pub fn remaining(&self) -> usize {
        self.0
    }

    fn take(&mut self) -> bool {
        let free = self.0 > 0;
        self.0 = self.0.saturating_sub(1);
        free
    }
}

impl Default for OpenSlots {
    fn default() -> Self {
        Self(MAX_REFERENCE_PANELS)
    }
}

/// Opens the declared files confined inside `mod_dir`, each with its size from the open handle. Opening stops with the first `cancelled()`
/// (the rest is not returned) and no file is opened once `slots` is used up; an empty or repeated id is not opened either (registration reports it).
pub fn prepare_decls(mod_dir: &Path, decls: &[ReferencePanelDecl], slots: &mut OpenSlots, cancelled: &dyn Fn() -> bool) -> Vec<PreparedDecl> {
    let mut prepared = Vec::with_capacity(decls.len().min(MAX_REFERENCE_PANELS));
    for decl in decls {
        if cancelled() {
            break;
        }
        let repeated = prepared.iter().any(|p: &PreparedDecl| p.decl.id == decl.id);
        let file = if decl.id.trim().is_empty() || repeated {
            Err("not opened".to_owned())
        } else if !slots.take() {
            Err(format!("more than {MAX_REFERENCE_PANELS} reference panels"))
        } else {
            open_reference_file(mod_dir, &decl.file).and_then(|file| {
                let len = file.metadata().map_err(|e| format!("file {:?}: cannot stat: {e}", decl.file))?.len();
                Ok((file, len))
            })
        };
        prepared.push(PreparedDecl { decl: decl.clone(), file });
    }
    prepared
}

/// Why a load gave no table; `Cancelled` is a superseded job and reports nothing.
fn load_table(file: File, limit: u64, ticket: &Ticket) -> Result<RefTable, String> {
    let cancelled = || !ticket.is_current();
    let bytes = read_limited(file, limit, &cancelled).map_err(|e| match e {
        ReadError::Cancelled => "cancelled".to_owned(),
        other => other.to_string(),
    })?;
    if cancelled() {
        return Err("cancelled".to_owned());
    }
    let text = String::from_utf8(bytes).map_err(|e| format!("not UTF-8 text: {e}"))?;
    RefTable::parse(&text).map_err(|e| e.to_string())
}

/// Queues the read and parse of one table file on the worker, which charges the parsed table to `budget` before it queues it for the UI thread.
fn queue_load(loader: &BoundedLoader, lane: &Lane, budget: &ParsedMemoryBudget, file: File, limit: u64) -> Load {
    let budget = budget.clone();
    let (tx, rx) = mpsc::channel();
    let queued = loader.submit(lane.next(), move |ticket| {
        let loaded = load_table(file, limit, ticket).and_then(|table| {
            let reservation = budget.try_reserve(table.retained_bytes).ok_or_else(|| format!("the reference panels together would hold more than {} bytes", budget.limit))?;
            Ok((Arc::new(table), reservation))
        });
        if ticket.is_current() {
            let _ = tx.send(loaded);
        }
    });
    match queued {
        Ok(()) => Load::Loading(rx),
        Err(why) => Load::Failed(why),
    }
}

fn normal_key(key: &str) -> Option<String> {
    let key = key.trim();
    (!key.is_empty()).then(|| key.to_ascii_uppercase())
}

/// The registered reference panels and which one is open.
#[derive(Default)]
pub struct RefPanelHost {
    panels: Vec<HostPanel>,
    active: Option<usize>,
    limit: Option<u64>,
    total_limit: Option<u64>,
    loader: BoundedLoader,
    budget: ParsedMemoryBudget,
}

impl RefPanelHost {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers every enabled mod's declarations (`directory_manifests` order); returns what was refused or adjusted.
    pub fn register_from_manifests(&mut self, mods: &[(ModManifest, PathBuf)]) -> Vec<RegisterIssue> {
        mods.iter().flat_map(|(manifest, dir)| self.register_mod(&manifest.id, dir, &manifest.reference_panels)).collect()
    }

    /// The host's loader, for other off-thread work that must share its one worker.
    pub fn loader(&self) -> BoundedLoader {
        self.loader.clone()
    }

    /// Registers one mod's declarations, replacing what the mod had registered, and queues their loads ([`prepare_decls`] then
    /// [`RefPanelHost::register_prepared`]); only the panel slots the other mods leave free are opened.
    pub fn register_mod(&mut self, mod_id: &str, mod_dir: &Path, decls: &[ReferencePanelDecl]) -> Vec<RegisterIssue> {
        let others = self.panels.iter().filter(|p| p.mod_id != mod_id).count();
        let mut slots = OpenSlots::new(MAX_REFERENCE_PANELS.saturating_sub(others));
        self.register_prepared(mod_id, prepare_decls(mod_dir, decls, &mut slots, &|| false))
    }

    /// Registers a mod's prepared declarations (no disk work), replacing its earlier ones; a bad, repeated or over-cap declaration is rejected, a taken key is dropped.
    pub fn register_prepared(&mut self, mod_id: &str, prepared: Vec<PreparedDecl>) -> Vec<RegisterIssue> {
        self.unregister_mod(mod_id);
        let mut issues = Vec::new();
        let issue = |panel_id: &str, message: String, rejected: bool| RegisterIssue { mod_id: mod_id.to_owned(), panel_id: panel_id.to_owned(), message, rejected };
        let limit = self.limit.unwrap_or(MAX_FILE_BYTES);
        for PreparedDecl { decl, file } in prepared {
            if decl.id.trim().is_empty() {
                issues.push(issue(&decl.id, "empty panel id".to_owned(), true));
                continue;
            }
            if self.panels.iter().any(|p| p.mod_id == mod_id && p.id == decl.id) {
                issues.push(issue(&decl.id, format!("panel id {:?} declared twice", decl.id), true));
                continue;
            }
            let (file, len) = match file {
                Ok(opened) => opened,
                Err(err) => {
                    issues.push(issue(&decl.id, err, true));
                    continue;
                }
            };
            if self.panels.len() >= MAX_REFERENCE_PANELS {
                issues.push(issue(&decl.id, format!("more than {MAX_REFERENCE_PANELS} reference panels"), true));
                continue;
            }
            let oversized = len > limit;
            let reserved = if oversized { 0 } else { len };
            let total = self.total_limit.unwrap_or(MAX_TOTAL_FILE_BYTES);
            if self.reserved_bytes() + reserved > total {
                issues.push(issue(&decl.id, format!("reference panel files exceed {total} bytes together"), true));
                continue;
            }
            let mut key = decl.key.as_deref().and_then(normal_key);
            if let Some(k) = &key {
                if let Some(owner) = self.panels.iter().find(|p| p.key.as_ref() == Some(k)) {
                    issues.push(issue(&decl.id, format!("key {k} is already used by panel {}/{}", owner.mod_id, owner.id), false));
                    key = None;
                }
            }
            let title = if decl.title.trim().is_empty() { decl.id.clone() } else { decl.title.clone() };
            let lane = Lane::new();
            let load = if oversized { Load::Failed(format!("larger than {limit} bytes")) } else { queue_load(&self.loader, &lane, &self.budget, file, limit) };
            let reserved = if matches!(load, Load::Failed(_)) { 0 } else { reserved };
            self.panels.push(HostPanel { mod_id: mod_id.to_owned(), id: decl.id.clone(), title, key, load, want_open: false, reserved, parsed: None, lane });
        }
        issues
    }

    fn reserved_bytes(&self) -> u64 {
        self.panels.iter().map(|p| p.reserved).sum()
    }

    /// Removes a mod's panels (a reload, a mod turned off); their loads are superseded (a queued one never runs, a running one stops).
    pub fn unregister_mod(&mut self, mod_id: &str) {
        let active = self.active.map(|i| (self.panels[i].mod_id.clone(), self.panels[i].id.clone()));
        self.panels.retain(|p| p.mod_id != mod_id);
        self.loader.purge();
        self.active = active.and_then(|(m, id)| self.panels.iter().position(|p| p.mod_id == m && p.id == id));
    }

    /// Removes every panel; their loads are superseded.
    pub fn clear(&mut self) {
        self.panels.clear();
        self.loader.purge();
        self.active = None;
    }

    pub fn is_empty(&self) -> bool {
        self.panels.is_empty()
    }

    pub fn len(&self) -> usize {
        self.panels.len()
    }

    /// The registered panels in registration order.
    pub fn panels(&self) -> Vec<PanelInfo> {
        self.panels
            .iter()
            .map(|p| PanelInfo { mod_id: p.mod_id.clone(), id: p.id.clone(), title: p.title.clone(), key: p.key.clone(), status: p.status(), open: p.is_open() })
            .collect()
    }

    /// The manifest keys in use (upper case) with the `(mod id, panel id)` each opens, for the window's key handling.
    pub fn keys(&self) -> Vec<(String, String, String)> {
        self.panels.iter().filter_map(|p| p.key.clone().map(|k| (k, p.mod_id.clone(), p.id.clone()))).collect()
    }

    /// Collects the loads that finished since the last call (never blocks); a panel the player already asked to open opens now.
    pub fn poll_ready(&mut self) -> Vec<LoadEvent> {
        let mut events = Vec::new();
        for panel in &mut self.panels {
            let Load::Loading(rx) = &panel.load else { continue };
            let outcome = match rx.try_recv() {
                Ok(done) => done,
                Err(TryRecvError::Empty) => continue,
                Err(TryRecvError::Disconnected) => Err("the loader ended without a result".to_owned()),
            };
            let result = match outcome {
                Ok((table, reservation)) => {
                    panel.parsed = Some(reservation);
                    let entries = table.entries.len();
                    let mut state = RefPanelState::new(panel.title.clone(), table);
                    if panel.want_open {
                        state.open();
                    }
                    panel.load = Load::Ready(Box::new(state));
                    Ok(entries)
                }
                Err(why) => {
                    panel.want_open = false;
                    panel.reserved = 0;
                    panel.load = Load::Failed(why.clone());
                    Err(why)
                }
            };
            events.push(LoadEvent { mod_id: panel.mod_id.clone(), panel_id: panel.id.clone(), result });
        }
        self.prune_active();
        events
    }

    /// Blocks until every load is done or `timeout` passes per panel (tests only; the window uses [`RefPanelHost::poll_ready`]).
    #[cfg(test)]
    fn wait_ready(&mut self, timeout: std::time::Duration) -> Vec<LoadEvent> {
        for panel in &mut self.panels {
            let Load::Loading(rx) = &panel.load else { continue };
            let outcome = match rx.recv_timeout(timeout) {
                Ok(done) => done,
                Err(_) => Err("load timed out".to_owned()),
            };
            let (tx, new_rx) = mpsc::channel();
            let _ = tx.send(outcome);
            panel.load = Load::Loading(new_rx);
        }
        self.poll_ready()
    }

    fn prune_active(&mut self) {
        if self.active.is_some_and(|i| !self.panels[i].is_open()) {
            self.active = None;
        }
    }

    fn index_of_id(&self, id: &str) -> Option<usize> {
        match id.split_once('/') {
            Some((m, p)) => self.panels.iter().position(|x| x.mod_id == m && x.id == p),
            None => self.panels.iter().position(|x| x.id == id),
        }
    }

    /// Toggles the panel `id` (its panel id, or `mod id/panel id` when two mods use one id); the first registered match wins.
    pub fn toggle_by_id(&mut self, id: &str) -> Toggle {
        match self.index_of_id(id) {
            Some(i) => self.toggle_at(i),
            None => Toggle::Unknown,
        }
    }

    /// Toggles the panel whose manifest `key` is `key` (trimmed, ASCII case-insensitive).
    pub fn toggle_by_key(&mut self, key: &str) -> Toggle {
        let Some(k) = normal_key(key) else { return Toggle::Unknown };
        match self.panels.iter().position(|p| p.key.as_ref() == Some(&k)) {
            Some(i) => self.toggle_at(i),
            None => Toggle::Unknown,
        }
    }

    fn toggle_at(&mut self, i: usize) -> Toggle {
        self.prune_active();
        if self.panels[i].is_open() {
            self.panels[i].close();
            self.active = None;
            return Toggle::Closed;
        }
        if let Load::Failed(why) = &self.panels[i].load {
            return Toggle::Failed(why.clone());
        }
        for (j, p) in self.panels.iter_mut().enumerate() {
            if j != i {
                p.close();
            }
        }
        self.active = Some(i);
        let panel = &mut self.panels[i];
        match &mut panel.load {
            Load::Ready(state) => {
                state.open();
                Toggle::Opened
            }
            _ => {
                panel.want_open = true;
                Toggle::Loading
            }
        }
    }

    /// Closes the open panel, if any.
    pub fn close_all(&mut self) {
        for p in &mut self.panels {
            p.close();
        }
        self.active = None;
    }

    /// Whether a panel is open (or opens when its load ends).
    pub fn any_open(&self) -> bool {
        self.active.is_some_and(|i| self.panels[i].is_open())
    }

    /// Whether the open panel has the keyboard (its search box has focus).
    pub fn captures_keyboard(&self) -> bool {
        self.active_panel().is_some_and(RefPanelState::captures_keyboard)
    }

    /// The open panel, once its table is ready.
    pub fn active_panel(&self) -> Option<&RefPanelState> {
        match &self.panels.get(self.active?)?.load {
            Load::Ready(state) if state.is_open() => Some(state),
            _ => None,
        }
    }

    /// The open panel to forward keys to and draw, once its table is ready.
    pub fn active_panel_mut(&mut self) -> Option<&mut RefPanelState> {
        let i = self.active?;
        match &mut self.panels.get_mut(i)?.load {
            Load::Ready(state) if state.is_open() => Some(state),
            _ => None,
        }
    }

    /// `(mod id, panel id)` of the open panel.
    pub fn active_id(&self) -> Option<(&str, &str)> {
        let p = self.panels.get(self.active?)?;
        p.is_open().then_some((p.mod_id.as_str(), p.id.as_str()))
    }

    #[cfg(test)]
    fn with_limit(limit: u64) -> Self {
        RefPanelHost { limit: Some(limit), ..Default::default() }
    }

    #[cfg(test)]
    fn with_parsed_limit(limit: usize) -> Self {
        RefPanelHost { budget: ParsedMemoryBudget::with_limit(limit), ..Default::default() }
    }

    #[cfg(test)]
    fn with_limits(limit: u64, total_limit: u64) -> Self {
        RefPanelHost { limit: Some(limit), total_limit: Some(total_limit), ..Default::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Duration;

    const WAIT: Duration = Duration::from_secs(60);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let dir = std::env::temp_dir().join(format!("d2r-ref-host-{}-{}", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
            std::fs::create_dir_all(&dir).unwrap();
            TempDir(dir)
        }
        fn write(&self, rel: &str, text: &str) {
            let path = self.0.join(rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn table_text(entries: u32) -> String {
        let mut t = String::from("V\t1\nC\tc\tCategory\n");
        for i in 0..entries {
            t.push_str(&format!("E\tc\tEntry {i}\tsub\tentry {i}\nL\twhite\tbody {i}\n"));
        }
        t
    }

    fn decl(id: &str, file: &str, key: Option<&str>) -> ReferencePanelDecl {
        ReferencePanelDecl { id: id.to_owned(), title: format!("Title {id}"), file: file.to_owned(), key: key.map(str::to_owned) }
    }

    fn read_all(mut file: File) -> String {
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        text
    }

    #[test]
    fn open_accepts_files_under_the_mod_dir() {
        let dir = TempDir::new();
        dir.write("docs/a.tsv", "x");
        for rel in ["docs/a.tsv", "./docs/a.tsv", "docs/./a.tsv"] {
            assert_eq!(read_all(open_reference_file(&dir.0, rel).unwrap()), "x", "{rel}");
        }
    }

    #[test]
    fn open_refuses_escapes_and_non_files() {
        let dir = TempDir::new();
        dir.write("docs/a.tsv", "x");
        let outside = TempDir::new();
        outside.write("secret.tsv", "x");
        let abs = outside.0.join("secret.tsv").to_string_lossy().into_owned();
        for rel in ["", "  ", "../x.tsv", "docs/../../x.tsv", "docs\\..\\..\\x.tsv", "C:evil.tsv", abs.as_str(), "missing.tsv", "docs"] {
            assert!(open_reference_file(&dir.0, rel).is_err(), "{rel:?} must be refused");
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_refuses_every_symlink() {
        let dir = TempDir::new();
        let outside = TempDir::new();
        dir.write("real.tsv", "x");
        outside.write("secret.tsv", "x");
        std::os::unix::fs::symlink(dir.0.join("real.tsv"), dir.0.join("inside.tsv")).unwrap();
        std::os::unix::fs::symlink(outside.0.join("secret.tsv"), dir.0.join("escape.tsv")).unwrap();
        std::os::unix::fs::symlink(&outside.0, dir.0.join("linkdir")).unwrap();
        for rel in ["inside.tsv", "escape.tsv", "linkdir/secret.tsv"] {
            assert!(open_reference_file(&dir.0, rel).is_err(), "{rel:?} must be refused");
        }
        assert!(open_reference_file(&dir.0, "real.tsv").is_ok());
    }

    #[cfg(unix)]
    #[test]
    fn a_symlink_declaration_is_rejected_at_registration() {
        let dir = TempDir::new();
        let outside = TempDir::new();
        outside.write("secret.tsv", &table_text(1));
        std::os::unix::fs::symlink(outside.0.join("secret.tsv"), dir.0.join("escape.tsv")).unwrap();
        let mut host = RefPanelHost::new();
        let issues = host.register_mod("m", &dir.0, &[decl("esc", "escape.tsv", None)]);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].rejected, "{issues:?}");
        assert!(host.is_empty());
    }

    #[test]
    fn manifests_register_and_load_off_thread() {
        let dir = TempDir::new();
        dir.write("docs/help.tsv", &table_text(3));
        dir.write("docs/other.tsv", &table_text(5));
        let manifest = ModManifest::parse_toml(
            "id = 'testmod'\nname = 'Test'\n[[reference_panels]]\nid = 'help'\ntitle = 'Help'\nfile = 'docs/help.tsv'\nkey = 'f1'\n[[reference_panels]]\nid = 'other'\ntitle = 'Other'\nfile = 'docs/other.tsv'\n",
        )
        .unwrap();
        let mut host = RefPanelHost::new();
        let issues = host.register_from_manifests(&[(manifest, dir.0.clone())]);
        assert!(issues.is_empty(), "{issues:?}");
        assert_eq!(host.len(), 2);
        assert!(host.panels().iter().all(|p| p.status == PanelStatus::Loading), "nothing is ready before the first poll");
        assert_eq!(host.keys(), [("F1".to_owned(), "testmod".to_owned(), "help".to_owned())]);
        let mut events = host.wait_ready(WAIT);
        events.sort_by(|a, b| a.panel_id.cmp(&b.panel_id));
        assert_eq!(events.iter().map(|e| e.result.clone()).collect::<Vec<_>>(), [Ok(3), Ok(5)]);
        assert_eq!(host.panels()[0].status, PanelStatus::Ready { entries: 3 });
        assert!(host.poll_ready().is_empty());
    }

    #[test]
    fn bad_declarations_are_reported_not_registered() {
        let dir = TempDir::new();
        dir.write("ok.tsv", &table_text(1));
        let decls = [
            decl("good", "ok.tsv", Some("F2")),
            decl("good", "ok.tsv", None),
            decl("", "ok.tsv", None),
            decl("escape", "../ok.tsv", None),
            decl("absent", "missing.tsv", None),
            decl("clash", "ok.tsv", Some(" f2 ")),
        ];
        let mut host = RefPanelHost::new();
        let issues = host.register_mod("m", &dir.0, &decls);
        let rejected: Vec<_> = issues.iter().filter(|i| i.rejected).map(|i| i.panel_id.as_str()).collect();
        assert_eq!(rejected, ["good", "", "escape", "absent"]);
        let kept = issues.iter().find(|i| !i.rejected).unwrap();
        assert_eq!(kept.panel_id, "clash");
        assert!(kept.message.contains("F2") && kept.message.contains("m/good"), "{}", kept.message);
        let ids: Vec<_> = host.panels().into_iter().map(|p| (p.id, p.key)).collect();
        assert_eq!(ids, [("good".to_owned(), Some("F2".to_owned())), ("clash".to_owned(), None)]);
    }

    #[test]
    fn toggle_opens_ready_panels_and_closes_the_previous_one() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(2));
        dir.write("b.tsv", &table_text(2));
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", Some("F1")), decl("b", "b.tsv", Some("F3"))]);
        host.wait_ready(WAIT);
        assert!(host.active_panel_mut().is_none());
        assert_eq!(host.toggle_by_key("f1"), Toggle::Opened);
        assert_eq!(host.active_id(), Some(("m", "a")));
        assert_eq!(host.active_panel_mut().unwrap().title(), "Title a");
        assert_eq!(host.toggle_by_id("m/b"), Toggle::Opened);
        assert_eq!(host.active_id(), Some(("m", "b")));
        assert!(!host.panels()[0].open);
        assert_eq!(host.toggle_by_id("b"), Toggle::Closed);
        assert!(!host.any_open());
        assert_eq!(host.toggle_by_key("F9"), Toggle::Unknown);
        assert_eq!(host.toggle_by_key(""), Toggle::Unknown);
        assert_eq!(host.toggle_by_id("nope"), Toggle::Unknown);
    }

    #[test]
    fn a_panel_closed_by_its_own_escape_toggles_open_again() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(2));
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None)]);
        host.wait_ready(WAIT);
        assert_eq!(host.toggle_by_id("a"), Toggle::Opened);
        assert!(host.active_panel_mut().unwrap().key(&d2r_ui::search_list::Key::Escape));
        assert!(!host.any_open());
        assert!(host.active_panel_mut().is_none());
        assert_eq!(host.toggle_by_id("a"), Toggle::Opened);
    }

    #[test]
    fn opening_while_loading_opens_when_ready() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(2));
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None)]);
        assert_eq!(host.toggle_by_id("a"), Toggle::Loading);
        assert!(host.any_open());
        assert!(host.active_panel_mut().is_none(), "no state before the table is ready");
        host.wait_ready(WAIT);
        assert!(host.active_panel_mut().is_some_and(|p| p.is_open()));
        host.close_all();
        assert_eq!(host.toggle_by_id("a"), Toggle::Opened);
    }

    #[test]
    fn toggling_a_loading_panel_twice_cancels_the_open() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(2));
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None)]);
        assert_eq!(host.toggle_by_id("a"), Toggle::Loading);
        assert_eq!(host.toggle_by_id("a"), Toggle::Closed);
        host.wait_ready(WAIT);
        assert!(!host.any_open());
    }

    #[test]
    fn unreadable_tables_fail_with_a_reason() {
        let dir = TempDir::new();
        dir.write("bad.tsv", "just some text\n");
        dir.write("empty.tsv", "V\t1\n");
        std::fs::write(dir.0.join("binary.tsv"), [0xff, 0xfe, 0x00, 0x9f]).unwrap();
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("bad", "bad.tsv", None), decl("empty", "empty.tsv", None), decl("binary", "binary.tsv", None)]);
        let events = host.wait_ready(WAIT);
        assert_eq!(events.len(), 3);
        let reasons: Vec<_> = host.panels().into_iter().map(|p| p.status).collect();
        assert_eq!(reasons[0], PanelStatus::Failed("no format line".to_owned()));
        assert_eq!(reasons[1], PanelStatus::Failed("no categories".to_owned()));
        assert!(matches!(&reasons[2], PanelStatus::Failed(why) if why.contains("UTF-8")));
        assert_eq!(host.toggle_by_id("bad"), Toggle::Failed("no format line".to_owned()));
        assert!(!host.any_open());
    }

    #[test]
    fn a_failed_open_request_does_not_stay_open() {
        let dir = TempDir::new();
        dir.write("bad.tsv", "nonsense\n");
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("bad", "bad.tsv", None)]);
        assert_eq!(host.toggle_by_id("bad"), Toggle::Loading);
        host.wait_ready(WAIT);
        assert!(!host.any_open());
    }

    #[test]
    fn oversized_files_fail_to_load() {
        let dir = TempDir::new();
        dir.write("big.tsv", &table_text(50));
        let mut host = RefPanelHost::with_limit(100);
        host.register_mod("m", &dir.0, &[decl("big", "big.tsv", None)]);
        host.wait_ready(WAIT);
        assert!(matches!(&host.panels()[0].status, PanelStatus::Failed(why) if why.contains("larger than 100")));
    }

    #[test]
    fn unregister_and_clear_drop_panels_and_keep_the_active_one() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(1));
        let mut host = RefPanelHost::new();
        host.register_mod("one", &dir.0, &[decl("a", "a.tsv", Some("F1"))]);
        host.register_mod("two", &dir.0, &[decl("a", "a.tsv", Some("F2"))]);
        host.wait_ready(WAIT);
        assert_eq!(host.toggle_by_id("two/a"), Toggle::Opened);
        host.unregister_mod("one");
        assert_eq!(host.len(), 1);
        assert_eq!(host.active_id(), Some(("two", "a")));
        host.register_mod("two", &dir.0, &[decl("c", "a.tsv", None)]);
        assert_eq!(host.panels().iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["c"]);
        assert!(!host.any_open());
        host.clear();
        assert!(host.is_empty());
        assert_eq!(host.toggle_by_id("c"), Toggle::Unknown);
    }

    #[test]
    fn a_large_table_loads_without_blocking_registration() {
        let dir = TempDir::new();
        dir.write("big.tsv", &table_text(90_000));
        let mut host = RefPanelHost::new();
        let started = std::time::Instant::now();
        let issues = host.register_mod("m", &dir.0, &[decl("big", "big.tsv", Some("F4"))]);
        let registered = started.elapsed();
        assert!(issues.is_empty());
        assert_eq!(host.panels()[0].status, PanelStatus::Loading);
        assert_eq!(host.toggle_by_key("F4"), Toggle::Loading);
        host.wait_ready(WAIT);
        let ready = started.elapsed();
        eprintln!("ref_panel_host 90k entries: register returned in {registered:?}, ready after {ready:?}");
        let panel = host.active_panel_mut().expect("opened when ready");
        assert_eq!(panel.table().entries.len(), 90_000);
        assert_eq!(panel.results().len(), 90_000);
        assert!(panel.set_query("entry 8999"));
        assert_eq!(panel.results().len(), 19, "8999 itself, 18999..78999 and 89990..89999");
    }

    #[test]
    fn the_panel_count_is_capped() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(1));
        let decls: Vec<_> = (0..MAX_REFERENCE_PANELS + 3).map(|i| decl(&format!("p{i}"), "a.tsv", None)).collect();
        let mut host = RefPanelHost::new();
        let issues = host.register_mod("m", &dir.0, &decls);
        assert_eq!(host.len(), MAX_REFERENCE_PANELS);
        assert_eq!(issues.len(), 3);
        assert!(issues.iter().all(|i| i.rejected && i.message.contains("16 reference panels")), "{issues:?}");
        let other = host.register_mod("other", &dir.0, &[decl("late", "a.tsv", None)]);
        assert_eq!(other.len(), 1, "the cap counts every mod's panels");
        host.wait_ready(WAIT);
        assert!(host.panels().iter().all(|p| p.status == PanelStatus::Ready { entries: 1 }));
    }

    #[test]
    fn the_total_file_budget_is_capped() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(5));
        let size = std::fs::metadata(dir.0.join("a.tsv")).unwrap().len();
        let mut host = RefPanelHost::with_limits(size, size * 2);
        let issues = host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None), decl("b", "a.tsv", None), decl("c", "a.tsv", None)]);
        assert_eq!(host.len(), 2);
        assert_eq!(issues.len(), 1);
        assert!(issues[0].rejected && issues[0].message.contains("together"), "{issues:?}");
        host.unregister_mod("m");
        assert!(host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None)]).is_empty(), "unregistering frees the budget");
    }

    #[test]
    fn an_oversized_file_registers_failed_without_using_the_budget() {
        let dir = TempDir::new();
        dir.write("big.tsv", &table_text(50));
        dir.write("ok.tsv", &table_text(1));
        let ok_len = std::fs::metadata(dir.0.join("ok.tsv")).unwrap().len();
        let mut host = RefPanelHost::with_limits(ok_len, ok_len);
        let issues = host.register_mod("m", &dir.0, &[decl("big", "big.tsv", None), decl("ok", "ok.tsv", None)]);
        assert!(issues.is_empty(), "{issues:?}");
        assert!(matches!(&host.panels()[0].status, PanelStatus::Failed(why) if why.contains("larger than")));
        host.wait_ready(WAIT);
        assert_eq!(host.panels()[1].status, PanelStatus::Ready { entries: 1 });
    }

    #[test]
    fn reload_and_clear_supersede_queued_loads() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(3));
        let mut host = RefPanelHost::new();
        let loader = host.loader();
        let gate = Lane::new();
        let (release, held) = mpsc::channel::<()>();
        let (started_tx, started_rx) = mpsc::channel();
        loader
            .submit(gate.next(), move |_| {
                started_tx.send(()).unwrap();
                let _ = held.recv_timeout(WAIT);
            })
            .unwrap();
        started_rx.recv_timeout(WAIT).unwrap();
        let decls = [decl("a", "a.tsv", None), decl("b", "a.tsv", None), decl("c", "a.tsv", None)];
        host.register_mod("m", &dir.0, &decls);
        assert_eq!(loader.queued(), 3);
        host.register_mod("m", &dir.0, &decls[..1]);
        assert_eq!(loader.queued(), 1, "a reload dropped the old mod's three queued loads and queued one");
        host.clear();
        assert_eq!(loader.queued(), 0, "clear dropped the queue");
        release.send(()).unwrap();
        host.register_mod("n", &dir.0, &decls[..1]);
        let events = host.wait_ready(WAIT);
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].result, Ok(3));
    }

    #[test]
    fn a_running_load_is_abandoned_when_its_panel_is_dropped() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(3));
        let (file, len) = prepare_decls(&dir.0, &[decl("a", "a.tsv", None)], &mut OpenSlots::default(), &|| false).remove(0).file.unwrap();
        assert!(len > 0);
        let lane = Lane::new();
        let ticket = lane.next();
        lane.cancel();
        assert_eq!(load_table(file, MAX_FILE_BYTES, &ticket).unwrap_err(), "cancelled");
    }

    #[test]
    fn parsed_tables_share_one_memory_budget() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(40));
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None), decl("b", "a.tsv", None)]);
        let first = host.wait_ready(WAIT);
        assert!(first.iter().all(|e| e.result.is_ok()));
        assert_eq!(host.panels()[0].status, PanelStatus::Ready { entries: 40 });
        let retained = host.budget.used();
        assert!(retained > 0 && retained < MAX_TOTAL_PARSED_BYTES, "both tables are charged once");
        assert_eq!(retained, host.panels.iter().map(|p| p.parsed.as_ref().unwrap().bytes).sum::<usize>());
    }

    #[test]
    fn excess_declarations_are_never_opened_and_cancellation_stops_preparing() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(1));
        let mut decls: Vec<_> = (0..MAX_REFERENCE_PANELS).map(|i| decl(&format!("p{i}"), "a.tsv", None)).collect();
        decls.extend((0..5).map(|i| decl(&format!("x{i}"), "missing.tsv", None)));
        let prepared = prepare_decls(&dir.0, &decls, &mut OpenSlots::default(), &|| false);
        assert_eq!(prepared.len(), decls.len());
        assert_eq!(prepared.iter().filter(|p| p.file.is_ok()).count(), MAX_REFERENCE_PANELS, "16 handles at most");
        for excess in &prepared[MAX_REFERENCE_PANELS..] {
            let why = excess.file.as_ref().unwrap_err();
            assert!(why.contains("16 reference panels"), "an excess declaration is refused before any open (a missing file would say so): {why}");
        }
        let mut slots = OpenSlots::new(2);
        let checks = std::cell::Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() > 3
        };
        let prepared = prepare_decls(&dir.0, &decls, &mut slots, &cancelled);
        assert_eq!(prepared.len(), 3, "preparing stops at the first cancelled check");
        assert_eq!(prepared.iter().filter(|p| p.file.is_ok()).count(), 2, "and the slots cap the opens");
        assert_eq!(slots.remaining(), 0);
        assert!(prepare_decls(&dir.0, &decls, &mut OpenSlots::default(), &|| true).is_empty(), "a cancelled sync opens nothing");
    }

    #[test]
    fn registering_opens_only_the_panel_slots_other_mods_leave() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(1));
        let mut host = RefPanelHost::new();
        let first: Vec<_> = (0..14).map(|i| decl(&format!("a{i}"), "a.tsv", None)).collect();
        assert!(host.register_mod("one", &dir.0, &first).is_empty());
        let second: Vec<_> = (0..4).map(|i| decl(&format!("b{i}"), "missing.tsv", None)).collect();
        let issues = host.register_mod("two", &dir.0, &second);
        assert_eq!(issues.len(), 4);
        assert!(issues[..2].iter().all(|i| !i.message.contains("16 reference panels")), "the two free slots were tried: {issues:?}");
        assert!(issues[2..].iter().all(|i| i.message.contains("16 reference panels")), "{issues:?}");
    }

    #[test]
    fn queued_tables_are_charged_before_the_ui_polls_and_release_when_dropped() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(40));
        let one = RefTable::parse(&table_text(40)).unwrap().retained_bytes;
        let mut host = RefPanelHost::with_parsed_limit(one * 2 + one / 2);
        let loader = host.loader();
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None), decl("b", "a.tsv", None), decl("c", "a.tsv", None)]);
        let (done_tx, done_rx) = mpsc::channel();
        loader.submit(Lane::new().next(), move |_| done_tx.send(()).unwrap()).unwrap();
        done_rx.recv_timeout(WAIT).unwrap();
        assert_eq!(host.budget.used(), one * 2, "two parsed tables sit unread in their channels and are already charged");
        let events = host.poll_ready();
        let failed: Vec<_> = events.iter().filter(|e| e.result.is_err()).collect();
        assert_eq!(failed.len(), 1, "the third table was rejected inside the worker: {events:?}");
        assert!(failed[0].result.as_ref().unwrap_err().contains("would hold more than"));
        assert_eq!(host.budget.used(), one * 2, "polling moves the charge to the panels, nothing is counted twice");
        host.unregister_mod("m");
        assert_eq!(host.budget.used(), 0, "unregistering releases every reservation");
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None), decl("b", "a.tsv", None)]);
        let (done_tx, done_rx) = mpsc::channel();
        loader.submit(Lane::new().next(), move |_| done_tx.send(()).unwrap()).unwrap();
        done_rx.recv_timeout(WAIT).unwrap();
        assert_eq!(host.budget.used(), one * 2);
        host.clear();
        assert_eq!(host.budget.used(), 0, "dropping the unread channels frees the budget for a fresh load");
        host.register_mod("n", &dir.0, &[decl("a", "a.tsv", None)]);
        assert_eq!(host.wait_ready(WAIT)[0].result, Ok(40));
    }

    #[test]
    fn a_reservation_releases_on_drop() {
        let budget = ParsedMemoryBudget::with_limit(10);
        let a = budget.try_reserve(6).unwrap();
        assert!(budget.try_reserve(5).is_none());
        let b = budget.try_reserve(4).unwrap();
        assert_eq!(budget.used(), 10);
        drop(a);
        assert_eq!(budget.used(), 4);
        drop(b);
        assert_eq!(budget.used(), 0);
        assert!(budget.try_reserve(usize::MAX).is_none());
    }

    #[test]
    fn captures_keyboard_follows_the_active_panels_search_box() {
        let dir = TempDir::new();
        dir.write("a.tsv", &table_text(3));
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("a", "a.tsv", None)]);
        host.wait_ready(WAIT);
        assert!(!host.captures_keyboard());
        host.toggle_by_id("a");
        let panel = host.active_panel_mut().unwrap();
        assert!(!panel.key(&d2r_ui::search_list::Key::Char('e')), "unfocused plain chars pass through");
        assert!(!host.captures_keyboard());
        let layout = d2r_ui::ref_panel::RefPanelLayout::new([1920., 1080.], d2r_ui::mod_panel::PanelScale::Hd);
        let click = d2r_ui::ui::Input { cursor: layout.search.center(), pressed: true, down: true, ..Default::default() };
        host.active_panel_mut().unwrap().pointer(&layout, &click, 0., &|s| s.chars().count() as f32 * 6.);
        assert!(host.captures_keyboard());
        assert!(host.active_panel_mut().unwrap().key(&d2r_ui::search_list::Key::Char('e')));
        assert_eq!(host.active_panel().unwrap().query(), "e");
        host.toggle_by_id("a");
        assert!(!host.captures_keyboard());
    }

    #[test]
    fn toggle_auto_selects_welcome_and_preserves_query_across_escape() {
        let dir = TempDir::new();
        dir.write(
            "guide.tsv",
            "V\t1\nC\tpages\tPages\nC\titems\tItems\nE\titems\tBlade\tweapon\tblade\nL\twhite\tSharp\nE\tpages\tWelcome\tintro\twelcome\nL\tgold\tStart here\nE\titems\tJavelin\tweapon\tjavelin\nL\twhite\tThrown\n",
        );
        let mut host = RefPanelHost::new();
        host.register_mod("m", &dir.0, &[decl("guide", "guide.tsv", Some("J"))]);
        host.wait_ready(WAIT);

        assert_eq!(host.toggle_by_key("J"), Toggle::Opened);
        let panel = host.active_panel().unwrap();
        assert_eq!(panel.selected_entry(), Some(1), "opening auto-selects Welcome");
        assert!(!host.captures_keyboard());

        // Unfocused J does not type into search and closes via toggle_by_key.
        assert!(!host.active_panel_mut().unwrap().key(&d2r_ui::search_list::Key::Char('j')));
        assert_eq!(host.toggle_by_key("J"), Toggle::Closed);
        assert!(!host.any_open());

        // Reopen, focus search box, type 'j' without closing, then Escape preserves query.
        assert_eq!(host.toggle_by_key("J"), Toggle::Opened);
        let layout = d2r_ui::ref_panel::RefPanelLayout::new([1920., 1080.], d2r_ui::mod_panel::PanelScale::Hd);
        let click = d2r_ui::ui::Input { cursor: layout.search.center(), pressed: true, down: true, ..Default::default() };
        host.active_panel_mut().unwrap().pointer(&layout, &click, 0., &|s| s.chars().count() as f32 * 6.);
        assert!(host.captures_keyboard());
        assert!(host.active_panel_mut().unwrap().key(&d2r_ui::search_list::Key::Char('j')));
        assert!(host.any_open());
        assert_eq!(host.active_panel().unwrap().query(), "j");

        assert!(host.active_panel_mut().unwrap().key(&d2r_ui::search_list::Key::Escape));
        assert!(!host.any_open());
        assert_eq!(host.toggle_by_key("J"), Toggle::Opened);
        assert_eq!(host.active_panel().unwrap().query(), "j", "query is preserved on reopen");
    }
}
