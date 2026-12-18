//! Panel host for mod-owned declarative panels: the `mod:ui.panel.*` sync services, `ui.panel.event` routing and a native Rust API.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt;
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard};

use d2_mod::hooks::{UiPanelEvent, UiPanelEventPayload};
use d2_mod::ui_abi::{
    ClosePanel, OpenPanel, PanelEvent, PanelEventKind, PanelNode, PanelRow, SetPanelRows,
    SetPanelTree, UiAbiCodec, MAX_ID_BYTES, MAX_PANEL_ROWS, SVC_UI_PANEL_CLOSE, SVC_UI_PANEL_OPEN,
    SVC_UI_PANEL_SET_ROWS, SVC_UI_PANEL_SET_TREE, UI_ABI_VERSION,
};
use d2_mod::{HookFlow, HookRegistry, Phase, SerializedHookOutcome};

/// Plugin id the four `mod:ui.panel.*` sync services are registered under.
pub const HOST_ID: &str = "d2r-client.panel-host";
/// Largest encoded request (`open`, `close`, `set_tree`, `set_rows`) the host accepts.
pub const MAX_CHUNK_BYTES: usize = 16 * 1024;
/// Most panels one mod may keep open at once.
pub const MAX_PANELS_PER_PLUGIN: usize = 8;
/// Most rows kept materialised per list (the list itself may be virtually larger).
pub const MAX_LIST_ROWS: usize = 65_536;
/// Events kept for a native panel without a handler; the oldest are dropped first.
pub const MAX_QUEUED_EVENTS: usize = 256;
/// Response of every successful `mod:ui.panel.*` service call: `[abi_ver][ok = 1]`.
pub const ACK: [u8; 2] = [UI_ABI_VERSION, 1];

const EMPTY_REQUEST_FRAME: usize = 1 + 2 + 2 + 2;

/// Why a panel operation was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PanelError {
    /// A service call arrived outside any [`enter_caller`] scope, so no mod can own it.
    NoCaller,
    /// The panel id is already open under another mod.
    OwnedByOther { panel_id: String },
    /// The panel is not open for this mod.
    NotOpen { panel_id: String },
    /// The mod already has [`MAX_PANELS_PER_PLUGIN`] panels open.
    TooManyPanels,
    /// The encoded request is larger than [`MAX_CHUNK_BYTES`].
    ChunkTooLarge { len: usize },
    /// The request failed ABI encoding or decoding (caps, truncation, bad tags).
    Abi(String),
    /// Two nodes of one tree share an id.
    DuplicateNodeId(String),
    /// `set_rows` named a list that is not a `List` node of the panel's tree.
    UnknownList { list_id: String },
    /// A row index is not below the list's `virtual_count`.
    RowOutOfRange { index: u32, virtual_count: u32 },
    /// The list would hold more than [`MAX_LIST_ROWS`] materialised rows.
    ListFull { list_id: String },
}

impl fmt::Display for PanelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoCaller => write!(f, "panel service called outside a mod scope"),
            Self::OwnedByOther { panel_id } => write!(f, "panel '{panel_id}' is owned by another mod"),
            Self::NotOpen { panel_id } => write!(f, "panel '{panel_id}' is not open"),
            Self::TooManyPanels => write!(f, "mod already has {MAX_PANELS_PER_PLUGIN} panels open"),
            Self::ChunkTooLarge { len } => {
                write!(f, "panel request of {len} bytes exceeds the {MAX_CHUNK_BYTES} byte chunk limit")
            }
            Self::Abi(msg) => write!(f, "panel request rejected: {msg}"),
            Self::DuplicateNodeId(id) => write!(f, "duplicate panel node id '{id}'"),
            Self::UnknownList { list_id } => write!(f, "panel has no list '{list_id}'"),
            Self::RowOutOfRange { index, virtual_count } => {
                write!(f, "row index {index} is not below the list's virtual count {virtual_count}")
            }
            Self::ListFull { list_id } => {
                write!(f, "list '{list_id}' would exceed {MAX_LIST_ROWS} materialised rows")
            }
        }
    }
}

impl std::error::Error for PanelError {}

type PanelResult<T> = Result<T, PanelError>;

/// Native handler for a panel's events; returns whether the event was consumed.
pub type NativeEventHandler = Arc<dyn Fn(&PanelEvent) -> bool + Send + Sync>;

thread_local! {
    static CALLERS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// Scope guard naming the mod whose code is running; see [`enter_caller`].
pub struct CallerGuard(());

impl Drop for CallerGuard {
    fn drop(&mut self) {
        CALLERS.with(|c| {
            c.borrow_mut().pop();
        });
    }
}

/// Attributes `mod:ui.panel.*` service calls made on this thread to `plugin_id` until the guard drops.
///
/// The host dispatch path carries no caller identity, so whoever invokes a guest (wasm or native)
/// wraps that invocation in this scope; calls outside any scope are rejected.
pub fn enter_caller(plugin_id: &str) -> CallerGuard {
    CALLERS.with(|c| c.borrow_mut().push(plugin_id.to_owned()));
    CallerGuard(())
}

fn current_caller() -> Option<String> {
    CALLERS
        .with(|c| c.borrow().last().cloned())
        .or_else(|| d2_mod::hooks::current_dispatch_caller().map(|id| id.as_str().to_owned()))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Delivery {
    Hook,
    Native,
}

struct Panel {
    owner: String,
    delivery: Delivery,
    tree: Option<PanelNode>,
    lists: HashMap<String, BTreeMap<u32, PanelRow>>,
    revision: u64,
}

#[derive(Default)]
struct Inner {
    panels: HashMap<String, Panel>,
    handlers: HashMap<String, NativeEventHandler>,
    queues: HashMap<String, VecDeque<PanelEvent>>,
    revision: u64,
}

impl Inner {
    fn owned_mut(&mut self, plugin_id: &str, panel_id: &str) -> PanelResult<&mut Panel> {
        self.revision += 1;
        let revision = self.revision;
        match self.panels.get_mut(panel_id) {
            Some(p) if p.owner == plugin_id => {
                p.revision = revision;
                Ok(p)
            }
            Some(_) => Err(PanelError::OwnedByOther { panel_id: panel_id.to_owned() }),
            None => Err(PanelError::NotOpen { panel_id: panel_id.to_owned() }),
        }
    }

    fn open(&mut self, plugin_id: &str, panel_id: &str, delivery: Delivery) -> PanelResult<()> {
        if panel_id.is_empty() || panel_id.len() > MAX_ID_BYTES {
            return Err(PanelError::Abi(format!("panel id must be 1..={MAX_ID_BYTES} bytes")));
        }
        if let Some(existing) = self.panels.get(panel_id) {
            return if existing.owner == plugin_id {
                Ok(())
            } else {
                Err(PanelError::OwnedByOther { panel_id: panel_id.to_owned() })
            };
        }
        if self.panels.values().filter(|p| p.owner == plugin_id).count() >= MAX_PANELS_PER_PLUGIN {
            return Err(PanelError::TooManyPanels);
        }
        self.revision += 1;
        self.panels.insert(
            panel_id.to_owned(),
            Panel {
                owner: plugin_id.to_owned(),
                delivery,
                tree: None,
                lists: HashMap::new(),
                revision: self.revision,
            },
        );
        Ok(())
    }
}

fn check_chunk(len: usize) -> PanelResult<()> {
    if len > MAX_CHUNK_BYTES {
        return Err(PanelError::ChunkTooLarge { len });
    }
    Ok(())
}

fn encoded_len<T: UiAbiCodec>(msg: &T) -> PanelResult<usize> {
    let len = msg.encode().map_err(PanelError::Abi)?.len();
    check_chunk(len)?;
    Ok(len)
}

fn decode_chunk<T: UiAbiCodec>(bytes: &[u8]) -> PanelResult<T> {
    check_chunk(bytes.len())?;
    T::decode(bytes).map_err(PanelError::Abi)
}

fn check_unique_ids(node: &PanelNode, seen: &mut Vec<String>) -> PanelResult<()> {
    let (id, children): (&String, &[PanelNode]) = match node {
        PanelNode::Window { id, children, .. } | PanelNode::Row { id, children } => (id, children),
        PanelNode::TabBar { id, .. }
        | PanelNode::List { id, .. }
        | PanelNode::TextBlock { id, .. }
        | PanelNode::Button { id, .. }
        | PanelNode::TextInput { id, .. } => (id, &[]),
    };
    if seen.contains(id) {
        return Err(PanelError::DuplicateNodeId(id.clone()));
    }
    seen.push(id.clone());
    children.iter().try_for_each(|c| check_unique_ids(c, seen))
}

fn list_count(node: &PanelNode, list_id: &str) -> Option<u32> {
    match node {
        PanelNode::List { id, virtual_count, .. } => (id == list_id).then_some(*virtual_count),
        PanelNode::Window { children, .. } | PanelNode::Row { children, .. } => {
            children.iter().find_map(|c| list_count(c, list_id))
        }
        _ => None,
    }
}

fn collect_lists(node: &PanelNode, out: &mut HashMap<String, u32>) {
    match node {
        PanelNode::List { id, virtual_count, .. } => {
            out.insert(id.clone(), *virtual_count);
        }
        PanelNode::Window { children, .. } | PanelNode::Row { children, .. } => {
            children.iter().for_each(|c| collect_lists(c, out));
        }
        _ => {}
    }
}

fn set_list_count(node: &mut PanelNode, list_id: &str, count: u32) -> bool {
    match node {
        PanelNode::List { id, virtual_count, .. } if id == list_id => {
            *virtual_count = count;
            true
        }
        PanelNode::Window { children, .. } | PanelNode::Row { children, .. } => {
            children.iter_mut().any(|c| set_list_count(c, list_id, count))
        }
        _ => false,
    }
}

/// Encoded size of `row` inside a `set_rows` request.
fn row_wire_len(row: &PanelRow) -> usize {
    4 + 2 + row.text.len() + 1 + row.sprite.as_ref().map_or(0, |s| 2 + s.len()) + 4
}

/// Splits `rows` into `set_rows` requests that each encode to at most [`MAX_CHUNK_BYTES`] and [`MAX_PANEL_ROWS`] rows.
pub fn chunk_rows(panel_id: &str, list_id: &str, rows: &[PanelRow]) -> PanelResult<Vec<SetPanelRows>> {
    let frame = EMPTY_REQUEST_FRAME + panel_id.len() + list_id.len();
    let mut chunks = Vec::new();
    let mut cur: Vec<PanelRow> = Vec::new();
    let mut size = frame;
    for row in rows {
        let len = row_wire_len(row);
        if frame + len > MAX_CHUNK_BYTES {
            return Err(PanelError::ChunkTooLarge { len: frame + len });
        }
        if !cur.is_empty() && (size + len > MAX_CHUNK_BYTES || cur.len() >= MAX_PANEL_ROWS) {
            chunks.push(SetPanelRows {
                panel_id: panel_id.to_owned(),
                list_id: list_id.to_owned(),
                rows: std::mem::take(&mut cur),
            });
            size = frame;
        }
        size += len;
        cur.push(row.clone());
    }
    if !cur.is_empty() {
        chunks.push(SetPanelRows { panel_id: panel_id.to_owned(), list_id: list_id.to_owned(), rows: cur });
    }
    Ok(chunks)
}

/// Read-only view of one open panel, handed to the closure of [`PanelHost::with_panel`].
pub struct PanelView<'a>(&'a Panel);

impl PanelView<'_> {
    pub fn owner(&self) -> &str {
        &self.0.owner
    }

    /// The tree last set, `None` while the panel is open but still empty.
    pub fn tree(&self) -> Option<&PanelNode> {
        self.0.tree.as_ref()
    }

    /// Bumps on every change to the panel; compare to skip redundant redraws.
    pub fn revision(&self) -> u64 {
        self.0.revision
    }

    /// Number of materialised rows of `list_id`.
    pub fn row_count(&self, list_id: &str) -> usize {
        self.0.lists.get(list_id).map_or(0, BTreeMap::len)
    }

    /// Materialised rows of `list_id` whose index lies in `range`, in index order.
    pub fn rows(&self, list_id: &str, range: Range<u32>) -> impl Iterator<Item = &PanelRow> {
        self.0.lists.get(list_id).into_iter().flat_map(move |l| l.range(range.clone()).map(|(_, r)| r))
    }
}

/// Shared panel registry; cheap to clone, all clones see the same panels.
#[derive(Clone, Default)]
pub struct PanelHost {
    inner: Arc<Mutex<Inner>>,
}

impl PanelHost {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn open_with(&self, plugin_id: &str, panel_id: &str, delivery: Delivery) -> PanelResult<()> {
        self.lock().open(plugin_id, panel_id, delivery)
    }

    /// Opens `panel_id` for `plugin_id`; reopening an own open panel is a no-op.
    pub fn open(&self, plugin_id: &str, panel_id: &str) -> PanelResult<()> {
        self.open_with(plugin_id, panel_id, Delivery::Native)
    }

    /// Closes and clears `panel_id`; closing a panel that is not open is a no-op returning `false`.
    pub fn close(&self, plugin_id: &str, panel_id: &str) -> PanelResult<bool> {
        let mut inner = self.lock();
        match inner.panels.get(panel_id) {
            None => return Ok(false),
            Some(p) if p.owner != plugin_id => {
                return Err(PanelError::OwnedByOther { panel_id: panel_id.to_owned() });
            }
            Some(_) => {}
        }
        inner.panels.remove(panel_id);
        Ok(true)
    }

    /// Replaces the whole tree of an open panel; rows of lists that vanished or shrank are dropped.
    pub fn set_tree(&self, plugin_id: &str, msg: SetPanelTree) -> PanelResult<()> {
        encoded_len(&msg)?;
        check_unique_ids(&msg.root, &mut Vec::new())?;
        let mut counts = HashMap::new();
        collect_lists(&msg.root, &mut counts);
        let mut inner = self.lock();
        let panel = inner.owned_mut(plugin_id, &msg.panel_id)?;
        panel.lists.retain(|id, rows| match counts.get(id) {
            Some(&count) => {
                rows.retain(|&i, _| i < count);
                true
            }
            None => false,
        });
        panel.tree = Some(msg.root);
        Ok(())
    }

    /// Upserts the rows of a list by index (the append/chunk step of a large list).
    pub fn set_rows(&self, plugin_id: &str, msg: SetPanelRows) -> PanelResult<()> {
        encoded_len(&msg)?;
        let mut inner = self.lock();
        let panel = inner.owned_mut(plugin_id, &msg.panel_id)?;
        let count = panel
            .tree
            .as_ref()
            .and_then(|t| list_count(t, &msg.list_id))
            .ok_or_else(|| PanelError::UnknownList { list_id: msg.list_id.clone() })?;
        if let Some(bad) = msg.rows.iter().find(|r| r.index >= count) {
            return Err(PanelError::RowOutOfRange { index: bad.index, virtual_count: count });
        }
        let list = panel.lists.entry(msg.list_id.clone()).or_default();
        let new = msg.rows.iter().filter(|r| !list.contains_key(&r.index)).count();
        if list.len() + new > MAX_LIST_ROWS {
            return Err(PanelError::ListFull { list_id: msg.list_id });
        }
        list.extend(msg.rows.into_iter().map(|r| (r.index, r)));
        Ok(())
    }

    /// Drops every materialised row of `list_id`.
    pub fn clear_rows(&self, plugin_id: &str, panel_id: &str, list_id: &str) -> PanelResult<()> {
        let mut inner = self.lock();
        inner.owned_mut(plugin_id, panel_id)?.lists.remove(list_id);
        Ok(())
    }

    /// Sets a list's `virtual_count` in place (for example to a search result size), dropping rows past it.
    pub fn set_list_count(&self, plugin_id: &str, panel_id: &str, list_id: &str, count: u32) -> PanelResult<()> {
        let mut inner = self.lock();
        let panel = inner.owned_mut(plugin_id, panel_id)?;
        let found = panel.tree.as_mut().is_some_and(|t| set_list_count(t, list_id, count));
        if !found {
            return Err(PanelError::UnknownList { list_id: list_id.to_owned() });
        }
        if let Some(rows) = panel.lists.get_mut(list_id) {
            rows.retain(|&i, _| i < count);
        }
        Ok(())
    }

    /// Replaces a whole list: sets its `virtual_count` to `rows.len()`, clears it and loads `rows` in chunks.
    ///
    /// Row indices are reassigned `0..len`, so a catalog (items, runeword kits, levels, stats) or a
    /// search result passes its entries in display order.
    pub fn replace_list(&self, plugin_id: &str, panel_id: &str, list_id: &str, rows: Vec<PanelRow>) -> PanelResult<()> {
        let count = u32::try_from(rows.len()).map_err(|_| PanelError::ListFull { list_id: list_id.to_owned() })?;
        if rows.len() > MAX_LIST_ROWS {
            return Err(PanelError::ListFull { list_id: list_id.to_owned() });
        }
        let indexed: Vec<PanelRow> =
            rows.into_iter().enumerate().map(|(i, r)| PanelRow { index: i as u32, ..r }).collect();
        let chunks = chunk_rows(panel_id, list_id, &indexed)?;
        self.set_list_count(plugin_id, panel_id, list_id, count)?;
        self.clear_rows(plugin_id, panel_id, list_id)?;
        chunks.into_iter().try_for_each(|c| self.set_rows(plugin_id, c))
    }

    pub fn is_open(&self, panel_id: &str) -> bool {
        self.lock().panels.contains_key(panel_id)
    }

    pub fn owner_of(&self, panel_id: &str) -> Option<String> {
        self.lock().panels.get(panel_id).map(|p| p.owner.clone())
    }

    /// Ids of the panels `plugin_id` has open, sorted.
    pub fn open_panels(&self, plugin_id: &str) -> Vec<String> {
        let mut ids: Vec<String> =
            self.lock().panels.iter().filter(|(_, p)| p.owner == plugin_id).map(|(id, _)| id.clone()).collect();
        ids.sort();
        ids
    }

    /// Ids of every open panel, sorted, for the window to lay out.
    pub fn all_open_panels(&self) -> Vec<String> {
        let mut ids: Vec<String> = self.lock().panels.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Runs `f` on a read-only view of `panel_id` while the host is locked; `None` when it is not open.
    pub fn with_panel<R>(&self, panel_id: &str, f: impl FnOnce(&PanelView<'_>) -> R) -> Option<R> {
        self.lock().panels.get(panel_id).map(|p| f(&PanelView(p)))
    }

    /// Closes and clears every panel of a disabled or unregistered mod, plus its native handler and queued events.
    ///
    /// Returns the closed panel ids, sorted.
    pub fn clear_plugin(&self, plugin_id: &str) -> Vec<String> {
        let mut inner = self.lock();
        let mut ids: Vec<String> =
            inner.panels.iter().filter(|(_, p)| p.owner == plugin_id).map(|(id, _)| id.clone()).collect();
        ids.sort();
        for id in &ids {
            inner.panels.remove(id);
        }
        inner.handlers.remove(plugin_id);
        inner.queues.remove(plugin_id);
        ids
    }

    /// Routes panel input to the native handler of `plugin_id` instead of the drain queue.
    pub fn set_event_handler(&self, plugin_id: &str, handler: impl Fn(&PanelEvent) -> bool + Send + Sync + 'static) {
        self.lock().handlers.insert(plugin_id.to_owned(), Arc::new(handler));
    }

    pub fn clear_event_handler(&self, plugin_id: &str) {
        self.lock().handlers.remove(plugin_id);
    }

    /// Takes the queued events of `plugin_id`'s native panels, oldest first.
    pub fn drain_events(&self, plugin_id: &str) -> Vec<PanelEvent> {
        self.lock().queues.get_mut(plugin_id).map(|q| q.drain(..).collect()).unwrap_or_default()
    }

    /// Delivers a user interaction to the owner of `event.panel_id` and reports whether it was consumed.
    ///
    /// A `Close` event closes the panel first. Hook panels (opened through the services) get the
    /// `ui.panel.event` hook on `hooks`; native panels get their handler's verdict, or the drain queue
    /// (consumed) when no handler is set. Events for panels that are not open are not consumed.
    pub fn dispatch_event(&self, hooks: &HookRegistry, event: PanelEvent) -> bool {
        let (delivery, handler) = {
            let mut inner = self.lock();
            let Some(panel) = inner.panels.get(&event.panel_id) else {
                return false;
            };
            let (owner, delivery) = (panel.owner.clone(), panel.delivery);
            if event.kind == PanelEventKind::Close {
                inner.panels.remove(&event.panel_id);
            }
            let handler = inner.handlers.get(&owner).cloned();
            if delivery == Delivery::Native && handler.is_none() {
                let queue = inner.queues.entry(owner).or_default();
                if queue.len() >= MAX_QUEUED_EVENTS {
                    queue.pop_front();
                }
                queue.push_back(event);
                return true;
            }
            (delivery, handler)
        };
        match (delivery, handler) {
            (Delivery::Native, Some(handler)) => handler(&event),
            _ => {
                let mut payload = UiPanelEventPayload { event };
                let report = hooks.dispatch::<UiPanelEvent>(&mut payload);
                report.invoked > 0 || report.cancelled
            }
        }
    }

    fn service_caller() -> PanelResult<String> {
        current_caller().ok_or(PanelError::NoCaller)
    }

    fn serve_open(&self, bytes: &[u8]) -> PanelResult<()> {
        let req: OpenPanel = decode_chunk(bytes)?;
        self.open_with(&Self::service_caller()?, &req.panel_id, Delivery::Hook)
    }

    fn serve_close(&self, bytes: &[u8]) -> PanelResult<()> {
        let req: ClosePanel = decode_chunk(bytes)?;
        self.close(&Self::service_caller()?, &req.panel_id).map(drop)
    }

    fn serve_set_tree(&self, bytes: &[u8]) -> PanelResult<()> {
        let req: SetPanelTree = decode_chunk(bytes)?;
        self.set_tree(&Self::service_caller()?, req)
    }

    fn serve_set_rows(&self, bytes: &[u8]) -> PanelResult<()> {
        let req: SetPanelRows = decode_chunk(bytes)?;
        self.set_rows(&Self::service_caller()?, req)
    }
}

/// Registers the four `mod:ui.panel.*` synchronous services onto `hooks`, backed by `host`.
///
/// Each answers [`ACK`] on success and fails the dispatch with the [`PanelError`] text otherwise.
/// Safe on an isolated test `HookRegistry` or on `global_hooks()`; a second call is a no-op.
pub fn register_host_services(hooks: &HookRegistry, host: &PanelHost) {
    if hooks.plugin_hook_count(HOST_ID) > 0 {
        return;
    }
    type Serve = fn(&PanelHost, &[u8]) -> PanelResult<()>;
    let services: [(&str, Serve); 4] = [
        (SVC_UI_PANEL_OPEN, PanelHost::serve_open),
        (SVC_UI_PANEL_CLOSE, PanelHost::serve_close),
        (SVC_UI_PANEL_SET_TREE, PanelHost::serve_set_tree),
        (SVC_UI_PANEL_SET_ROWS, PanelHost::serve_set_rows),
    ];
    for (id, serve) in services {
        let host = host.clone();
        hooks.register_serialized(id, HOST_ID, Phase::Replace, 0, move |bytes| {
            serve(&host, bytes).map_err(|e| e.to_string())?;
            Ok(SerializedHookOutcome::Mutated { payload_json: ACK.to_vec(), flow: HookFlow::Continue })
        });
    }
}

/// Removes the services [`register_host_services`] added.
pub fn unregister_host_services(hooks: &HookRegistry) -> usize {
    hooks.deregister_plugin(HOST_ID)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use d2_mod::ui_abi::golden;

    use super::*;

    const PLUGIN: &str = "plug-a";

    fn setup() -> (HookRegistry, PanelHost) {
        let hooks = HookRegistry::new();
        let host = PanelHost::new();
        register_host_services(&hooks, &host);
        (hooks, host)
    }

    fn call(hooks: &HookRegistry, plugin: &str, svc: &str, req: &[u8]) -> Result<Vec<u8>, String> {
        let _scope = enter_caller(plugin);
        let mut bytes = req.to_vec();
        let report = hooks.dispatch_serialized(svc, &mut bytes);
        match report.errors.first() {
            Some(err) => Err(err.message.clone()),
            None => Ok(bytes),
        }
    }

    fn open(hooks: &HookRegistry, plugin: &str, panel: &str) -> Result<Vec<u8>, String> {
        call(hooks, plugin, SVC_UI_PANEL_OPEN, &OpenPanel { panel_id: panel.to_owned() }.encode().unwrap())
    }

    fn tree(panel: &str, list_count: u32) -> SetPanelTree {
        SetPanelTree {
            panel_id: panel.to_owned(),
            root: PanelNode::Window {
                id: "w".into(),
                title: "Catalog".into(),
                w: 400.0,
                h: 300.0,
                children: vec![
                    PanelNode::List { id: "l".into(), virtual_count: list_count, search: true, row_height: 16.0 },
                    PanelNode::Button { id: "b".into(), label: "Go".into(), enabled: true },
                ],
            },
        }
    }

    fn row(index: u32, text: &str) -> PanelRow {
        PanelRow { index, text: text.to_owned(), sprite: None, rgba: 0xFFFF_FFFF }
    }

    fn click(panel: &str) -> PanelEvent {
        PanelEvent { panel_id: panel.to_owned(), kind: PanelEventKind::ButtonClick { node_id: "b".into() } }
    }

    #[test]
    fn registers_exactly_the_four_services_once() {
        let (hooks, host) = setup();
        for id in [SVC_UI_PANEL_OPEN, SVC_UI_PANEL_CLOSE, SVC_UI_PANEL_SET_TREE, SVC_UI_PANEL_SET_ROWS] {
            assert_eq!(hooks.hook_count(id), 1, "{id}");
        }
        assert_eq!(hooks.plugin_hook_count(HOST_ID), 4);
        register_host_services(&hooks, &host);
        assert_eq!(hooks.plugin_hook_count(HOST_ID), 4);
        assert_eq!(unregister_host_services(&hooks), 4);
        assert_eq!(hooks.plugin_hook_count(HOST_ID), 0);
    }

    #[test]
    fn open_set_tree_set_rows_close_round_trip_over_the_wire() {
        let (hooks, host) = setup();
        assert_eq!(open(&hooks, PLUGIN, "p").unwrap(), ACK);
        assert!(host.is_open("p"));
        assert_eq!(host.owner_of("p").as_deref(), Some(PLUGIN));
        assert_eq!(open(&hooks, PLUGIN, "p").unwrap(), ACK, "reopen is idempotent");

        let t = tree("p", 100);
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_TREE, &t.encode().unwrap()).unwrap(), ACK);
        let rows = SetPanelRows { panel_id: "p".into(), list_id: "l".into(), rows: vec![row(3, "c"), row(1, "a")] };
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_ROWS, &rows.encode().unwrap()).unwrap(), ACK);

        host.with_panel("p", |v| {
            assert_eq!(v.tree(), Some(&t.root));
            assert_eq!(v.row_count("l"), 2);
            let texts: Vec<&str> = v.rows("l", 0..10).map(|r| r.text.as_str()).collect();
            assert_eq!(texts, ["a", "c"], "index order");
            assert_eq!(v.rows("l", 2..10).count(), 1);
        })
        .unwrap();

        let close = ClosePanel { panel_id: "p".into() }.encode().unwrap();
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_CLOSE, &close).unwrap(), ACK);
        assert!(!host.is_open("p"));
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_CLOSE, &close).unwrap(), ACK, "closing a closed panel is fine");
    }

    #[test]
    fn golden_payloads_are_accepted_byte_exact() {
        let (hooks, host) = setup();
        open(&hooks, PLUGIN, "p").unwrap();
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_TREE, golden::SET_PANEL_TREE_BYTES).unwrap(), ACK);
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_ROWS, golden::SET_PANEL_ROWS_BYTES).unwrap(), ACK);
        host.with_panel("p", |v| {
            assert_eq!(v.tree(), Some(&golden::set_panel_tree().root));
            let rows: Vec<PanelRow> = v.rows("l", 0..u32::MAX).cloned().collect();
            assert_eq!(rows, golden::set_panel_rows().rows);
        })
        .unwrap();
    }

    #[test]
    fn requests_over_16_kib_are_rejected_before_decoding() {
        let (hooks, host) = setup();
        open(&hooks, PLUGIN, "p").unwrap();
        call(&hooks, PLUGIN, SVC_UI_PANEL_SET_TREE, &tree("p", 5000).encode().unwrap()).unwrap();

        let fat = |n: u32| (0..n).map(|i| row(i, &"x".repeat(200))).collect::<Vec<_>>();
        let over = SetPanelRows { panel_id: "p".into(), list_id: "l".into(), rows: fat(90) };
        assert!(over.encode().unwrap().len() > MAX_CHUNK_BYTES);
        let err = call(&hooks, PLUGIN, SVC_UI_PANEL_SET_ROWS, &over.encode().unwrap()).unwrap_err();
        assert!(err.contains("chunk limit"), "{err}");

        let garbage = vec![0u8; MAX_CHUNK_BYTES + 1];
        assert!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_ROWS, &garbage).unwrap_err().contains("chunk limit"));

        let fits = SetPanelRows { panel_id: "p".into(), list_id: "l".into(), rows: fat(70) };
        let len = fits.encode().unwrap().len();
        assert!(len <= MAX_CHUNK_BYTES, "{len}");
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_ROWS, &fits.encode().unwrap()).unwrap(), ACK);
        assert_eq!(host.with_panel("p", |v| v.row_count("l")), Some(70));
    }

    #[test]
    fn exactly_16_kib_is_accepted_and_one_byte_more_is_not() {
        let host = PanelHost::new();
        host.open(PLUGIN, "p").unwrap();
        host.set_tree(PLUGIN, tree("p", 1000)).unwrap();
        let mk = |rows: Vec<PanelRow>| SetPanelRows { panel_id: "p".into(), list_id: "l".into(), rows };
        let mut remaining = MAX_CHUNK_BYTES - mk(Vec::new()).encode().unwrap().len();
        let mut rows = Vec::new();
        while remaining > 0 {
            let text = (remaining - 11).min(100);
            rows.push(row(rows.len() as u32, &"y".repeat(text)));
            remaining -= 11 + text;
        }
        let exact = mk(rows);
        assert_eq!(exact.encode().unwrap().len(), MAX_CHUNK_BYTES);
        host.set_rows(PLUGIN, exact.clone()).unwrap();

        let mut over = exact;
        over.rows[0].text.push('y');
        assert_eq!(host.set_rows(PLUGIN, over), Err(PanelError::ChunkTooLarge { len: MAX_CHUNK_BYTES + 1 }));
    }

    #[test]
    fn abi_limits_are_enforced() {
        let host = PanelHost::new();
        host.open(PLUGIN, "p").unwrap();

        let mut deep = PanelNode::TextBlock { id: "leaf".into(), text: String::new(), rgba: 0 };
        for i in 0..9 {
            deep = PanelNode::Row { id: format!("r{i}"), children: vec![deep] };
        }
        let too_deep = SetPanelTree { panel_id: "p".into(), root: deep };
        assert!(matches!(host.set_tree(PLUGIN, too_deep), Err(PanelError::Abi(m)) if m.contains("deeper")));

        let many = SetPanelTree {
            panel_id: "p".into(),
            root: PanelNode::Row {
                id: "root".into(),
                children: (0..300).map(|i| PanelNode::TextBlock { id: format!("t{i}"), text: String::new(), rgba: 0 }).collect(),
            },
        };
        assert!(matches!(host.set_tree(PLUGIN, many), Err(PanelError::Abi(m)) if m.contains("child")));

        let long_id = "i".repeat(MAX_ID_BYTES + 1);
        assert!(matches!(host.open(PLUGIN, &long_id), Err(PanelError::Abi(_))));
        assert!(matches!(host.open(PLUGIN, ""), Err(PanelError::Abi(_))));

        host.set_tree(PLUGIN, tree("p", 10)).unwrap();
        let too_many_rows = SetPanelRows {
            panel_id: "p".into(),
            list_id: "l".into(),
            rows: (0..=MAX_PANEL_ROWS as u32).map(|i| row(i, "")).collect(),
        };
        assert!(matches!(host.set_rows(PLUGIN, too_many_rows), Err(PanelError::Abi(m)) if m.contains("row")));

        let mut bad_version = golden::SET_PANEL_TREE_BYTES.to_vec();
        bad_version[0] = 9;
        let (hooks, _) = setup();
        open(&hooks, PLUGIN, "p").unwrap();
        assert!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_TREE, &bad_version).unwrap_err().contains("version"));
        let truncated = &golden::SET_PANEL_TREE_BYTES[..20];
        assert!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_TREE, truncated).is_err());
    }

    #[test]
    fn tree_and_row_validation() {
        let host = PanelHost::new();
        assert_eq!(
            host.set_tree(PLUGIN, tree("p", 1)),
            Err(PanelError::NotOpen { panel_id: "p".into() })
        );
        host.open(PLUGIN, "p").unwrap();

        let dup = SetPanelTree {
            panel_id: "p".into(),
            root: PanelNode::Row {
                id: "x".into(),
                children: vec![PanelNode::Button { id: "x".into(), label: String::new(), enabled: true }],
            },
        };
        assert_eq!(host.set_tree(PLUGIN, dup), Err(PanelError::DuplicateNodeId("x".into())));

        let rows = |list: &str, i: u32| SetPanelRows { panel_id: "p".into(), list_id: list.into(), rows: vec![row(i, "r")] };
        assert_eq!(host.set_rows(PLUGIN, rows("l", 0)), Err(PanelError::UnknownList { list_id: "l".into() }));
        host.set_tree(PLUGIN, tree("p", 10)).unwrap();
        assert_eq!(host.set_rows(PLUGIN, rows("nope", 0)), Err(PanelError::UnknownList { list_id: "nope".into() }));
        assert_eq!(
            host.set_rows(PLUGIN, rows("l", 10)),
            Err(PanelError::RowOutOfRange { index: 10, virtual_count: 10 })
        );
        host.set_rows(PLUGIN, rows("l", 9)).unwrap();

        host.set_tree(PLUGIN, tree("p", 5)).unwrap();
        assert_eq!(host.with_panel("p", |v| v.row_count("l")), Some(0), "a shrunken list drops rows past the new count");
    }

    #[test]
    fn ownership_and_caps_are_enforced() {
        let (hooks, host) = setup();
        open(&hooks, PLUGIN, "p").unwrap();
        assert!(open(&hooks, "plug-b", "p").unwrap_err().contains("owned by another"));
        assert!(call(&hooks, "plug-b", SVC_UI_PANEL_CLOSE, &ClosePanel { panel_id: "p".into() }.encode().unwrap())
            .unwrap_err()
            .contains("owned by another"));
        assert!(call(&hooks, "plug-b", SVC_UI_PANEL_SET_TREE, &tree("p", 1).encode().unwrap())
            .unwrap_err()
            .contains("owned by another"));
        assert!(host.is_open("p"));

        for i in 1..MAX_PANELS_PER_PLUGIN {
            open(&hooks, PLUGIN, &format!("q{i}")).unwrap();
        }
        assert!(open(&hooks, PLUGIN, "one-too-many").unwrap_err().contains("panels open"));
        open(&hooks, "plug-b", "other").unwrap();
    }

    #[test]
    fn service_calls_outside_a_caller_scope_are_rejected() {
        let (hooks, host) = setup();
        let mut bytes = OpenPanel { panel_id: "p".into() }.encode().unwrap();
        let report = hooks.dispatch_serialized(SVC_UI_PANEL_OPEN, &mut bytes);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].message.contains("outside a mod scope"));
        assert!(!host.is_open("p"));
        {
            let _outer = enter_caller("plug-a");
            let _inner = enter_caller("plug-b");
        }
        assert_eq!(current_caller(), None);
    }

    #[test]
    fn hook_panel_events_reach_the_subscribed_owner_and_report_consumption() {
        let (hooks, host) = setup();
        open(&hooks, PLUGIN, "p").unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        hooks.register::<UiPanelEvent, _>(PLUGIN, Phase::Replace, 0, move |payload: &mut UiPanelEventPayload| {
            sink.lock().unwrap().push(payload.event.clone());
            HookFlow::Cancel
        });

        assert!(host.dispatch_event(&hooks, click("p")));
        assert_eq!(*seen.lock().unwrap(), vec![click("p")]);
        assert!(!host.dispatch_event(&hooks, click("closed")), "unknown panel is not consumed");
        assert_eq!(seen.lock().unwrap().len(), 1);

        let wire = PanelEvent { panel_id: "p".into(), kind: PanelEventKind::ListSelect { node_id: "l".into(), index: 4 } };
        assert!(host.dispatch_event(&hooks, wire.clone()));
        assert_eq!(seen.lock().unwrap().last(), Some(&wire));
    }

    #[test]
    fn hook_panel_without_a_subscriber_does_not_consume() {
        let (hooks, host) = setup();
        open(&hooks, PLUGIN, "p").unwrap();
        assert!(!host.dispatch_event(&hooks, click("p")));
    }

    #[test]
    fn close_event_closes_the_panel_then_notifies_the_owner() {
        let (hooks, host) = setup();
        open(&hooks, PLUGIN, "p").unwrap();
        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let probe = host.clone();
        hooks.register::<UiPanelEvent, _>(PLUGIN, Phase::After, 0, move |payload: &mut UiPanelEventPayload| {
            assert_eq!(payload.event.kind, PanelEventKind::Close);
            assert!(!probe.is_open("p"), "closed before the owner hears of it");
            counter.fetch_add(1, Ordering::SeqCst);
            HookFlow::Continue
        });
        let event = PanelEvent { panel_id: "p".into(), kind: PanelEventKind::Close };
        assert!(host.dispatch_event(&hooks, event));
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        assert!(!host.is_open("p"));
    }

    #[test]
    fn clear_plugin_closes_only_that_plugins_panels() {
        let (hooks, host) = setup();
        open(&hooks, "plug-a", "a1").unwrap();
        open(&hooks, "plug-a", "a2").unwrap();
        open(&hooks, "plug-b", "b1").unwrap();
        call(&hooks, "plug-a", SVC_UI_PANEL_SET_TREE, &tree("a1", 4).encode().unwrap()).unwrap();
        call(&hooks, "plug-b", SVC_UI_PANEL_SET_TREE, &tree("b1", 4).encode().unwrap()).unwrap();
        host.open("plug-a", "native").unwrap();
        host.set_event_handler("plug-a", |_| true);
        assert!(host.dispatch_event(&HookRegistry::new(), click("native")));

        assert_eq!(host.clear_plugin("plug-a"), ["a1", "a2", "native"]);
        assert!(host.open_panels("plug-a").is_empty());
        assert_eq!(host.open_panels("plug-b"), ["b1"]);
        assert!(host.with_panel("b1", |v| v.tree().is_some()).unwrap(), "other mod untouched");
        assert!(host.drain_events("plug-a").is_empty());
        assert!(!host.dispatch_event(&HookRegistry::new(), click("a1")));
        assert!(host.clear_plugin("plug-a").is_empty(), "second teardown is a no-op");
        open(&hooks, "plug-c", "a1").unwrap();
    }

    #[test]
    fn chunk_rows_packs_within_the_wire_limits() {
        let rows: Vec<PanelRow> = (0..5000)
            .map(|i| PanelRow { index: i, text: format!("Row {i} {}", "z".repeat((i % 40) as usize)), sprite: (i % 3 == 0).then(|| format!("spr{i}")), rgba: i })
            .collect();
        let chunks = chunk_rows("panel", "list", &rows).unwrap();
        assert!(chunks.len() > 1);
        let mut total = 0;
        for c in &chunks {
            let len = c.encode().unwrap().len();
            assert!(len <= MAX_CHUNK_BYTES && c.rows.len() <= MAX_PANEL_ROWS, "{len}");
            total += c.rows.len();
        }
        assert_eq!(total, rows.len());
        let flat: Vec<PanelRow> = chunks.into_iter().flat_map(|c| c.rows).collect();
        assert_eq!(flat, rows);

        let huge = PanelRow { index: 0, text: "h".repeat(255), sprite: None, rgba: 0 };
        assert_eq!(row_wire_len(&huge) + EMPTY_REQUEST_FRAME + "panel".len() + "list".len(),SetPanelRows { panel_id: "panel".into(), list_id: "list".into(), rows: vec![huge] }.encode().unwrap().len());
        assert!(chunk_rows("p", "l", &[]).unwrap().is_empty());
    }

    #[test]
    fn replace_list_loads_a_searchable_catalog_and_refilters() {
        let host = PanelHost::new();
        host.open(PLUGIN, "cat").unwrap();
        host.set_tree(PLUGIN, tree("cat", 0)).unwrap();
        let items: Vec<PanelRow> = (0..3000).map(|i| row(0, &format!("Item {i:04}"))).collect();
        host.replace_list(PLUGIN, "cat", "l", items).unwrap();
        host.with_panel("cat", |v| {
            assert_eq!(v.row_count("l"), 3000);
            assert!(matches!(v.tree(), Some(PanelNode::Window { children, .. }) if matches!(&children[0], PanelNode::List { virtual_count: 3000, .. })));
            assert_eq!(v.rows("l", 1500..1501).next().unwrap().text, "Item 1500");
        })
        .unwrap();

        host.replace_list(PLUGIN, "cat", "l", vec![row(7, "Only hit")]).unwrap();
        host.with_panel("cat", |v| {
            assert_eq!(v.row_count("l"), 1);
            assert_eq!(v.rows("l", 0..5).next().unwrap().index, 0, "indices are reassigned");
        })
        .unwrap();
        host.replace_list(PLUGIN, "cat", "l", Vec::new()).unwrap();
        assert_eq!(host.with_panel("cat", |v| v.row_count("l")), Some(0));
        assert_eq!(
            host.replace_list(PLUGIN, "cat", "missing", Vec::new()),
            Err(PanelError::UnknownList { list_id: "missing".into() })
        );
        let too_many: Vec<PanelRow> = (0..=MAX_LIST_ROWS).map(|_| row(0, "")).collect();
        assert_eq!(host.replace_list(PLUGIN, "cat", "l", too_many), Err(PanelError::ListFull { list_id: "l".into() }));
    }

    #[test]
    fn revision_bumps_on_every_change() {
        let host = PanelHost::new();
        host.open(PLUGIN, "p").unwrap();
        let rev = |h: &PanelHost| h.with_panel("p", |v| v.revision()).unwrap();
        let r0 = rev(&host);
        host.set_tree(PLUGIN, tree("p", 5)).unwrap();
        let r1 = rev(&host);
        host.set_rows(PLUGIN, SetPanelRows { panel_id: "p".into(), list_id: "l".into(), rows: vec![row(0, "a")] }).unwrap();
        let r2 = rev(&host);
        assert!(r0 < r1 && r1 < r2);
    }

    #[test]
    fn native_api_end_to_end_with_drain_queue() {
        let hooks = HookRegistry::new();
        let host = PanelHost::new();

        host.open(PLUGIN, "dev").unwrap();
        host.set_tree(PLUGIN, tree("dev", 0)).unwrap();
        host.replace_list(PLUGIN, "dev", "l", vec![row(0, "Axe"), row(0, "Sword")]).unwrap();
        assert_eq!(host.open_panels(PLUGIN), ["dev"]);
        assert_eq!(host.all_open_panels(), ["dev"]);

        let search = PanelEvent {
            panel_id: "dev".into(),
            kind: PanelEventKind::SearchChange { node_id: "l".into(), text: "ax".into() },
        };
        assert!(host.dispatch_event(&hooks, search.clone()), "queued native events are consumed");
        assert!(host.dispatch_event(&hooks, click("dev")));
        assert_eq!(host.drain_events(PLUGIN), vec![search, click("dev")]);
        assert!(host.drain_events(PLUGIN).is_empty());

        host.replace_list(PLUGIN, "dev", "l", vec![row(0, "Axe")]).unwrap();
        assert_eq!(host.with_panel("dev", |v| v.row_count("l")), Some(1));

        assert_eq!(host.close(PLUGIN, "dev"), Ok(true));
        assert_eq!(host.close(PLUGIN, "dev"), Ok(false));
        assert!(!host.is_open("dev"));
        assert!(!host.dispatch_event(&hooks, click("dev")));
    }

    #[test]
    fn native_handler_decides_consumption_and_queue_is_bounded() {
        let hooks = HookRegistry::new();
        let host = PanelHost::new();
        host.open(PLUGIN, "dev").unwrap();

        let clicks = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&clicks);
        host.set_event_handler(PLUGIN, move |e| {
            counter.fetch_add(1, Ordering::SeqCst);
            matches!(e.kind, PanelEventKind::ButtonClick { .. })
        });
        assert!(host.dispatch_event(&hooks, click("dev")));
        let scroll = PanelEvent { panel_id: "dev".into(), kind: PanelEventKind::ListScroll { node_id: "l".into(), first_visible: 3 } };
        assert!(!host.dispatch_event(&hooks, scroll));
        assert_eq!(clicks.load(Ordering::SeqCst), 2);
        assert!(host.drain_events(PLUGIN).is_empty(), "a handler replaces the queue");

        host.clear_event_handler(PLUGIN);
        for i in 0..(MAX_QUEUED_EVENTS as u32 + 10) {
            let e = PanelEvent { panel_id: "dev".into(), kind: PanelEventKind::ListScroll { node_id: "l".into(), first_visible: i } };
            assert!(host.dispatch_event(&hooks, e));
        }
        let drained = host.drain_events(PLUGIN);
        assert_eq!(drained.len(), MAX_QUEUED_EVENTS);
        assert!(matches!(&drained[0].kind, PanelEventKind::ListScroll { first_visible: 10, .. }), "oldest dropped");
    }

    #[test]
    fn native_and_wire_panels_share_one_host_and_one_id_space() {
        let (hooks, host) = setup();
        host.open("native-mod", "shared").unwrap();
        assert!(open(&hooks, "wasm-mod", "shared").unwrap_err().contains("owned by another"));
        open(&hooks, "wasm-mod", "wire").unwrap();
        assert_eq!(host.owner_of("wire").as_deref(), Some("wasm-mod"));
        assert_eq!(host.all_open_panels(), ["shared", "wire"]);
    }

    #[test]
    fn text_input_unique_id_validation_and_text_change_round_trip() {
        let (hooks, host) = setup();
        open(&hooks, PLUGIN, "form").unwrap();

        let dup = SetPanelTree {
            panel_id: "form".into(),
            root: PanelNode::Window {
                id: "w".into(),
                title: "Form".into(),
                w: 360.0,
                h: 220.0,
                children: vec![
                    PanelNode::TextInput { id: "dup".into(), value: "10".into(), placeholder: "Number".into() },
                    PanelNode::Button { id: "dup".into(), label: "Apply".into(), enabled: true },
                ],
            },
        };
        assert_eq!(host.set_tree(PLUGIN, dup), Err(PanelError::DuplicateNodeId("dup".into())));

        let valid = SetPanelTree {
            panel_id: "form".into(),
            root: PanelNode::Window {
                id: "w".into(),
                title: "Form".into(),
                w: 360.0,
                h: 220.0,
                children: vec![
                    PanelNode::TextInput { id: "lvl".into(), value: "50".into(), placeholder: "1-99".into() },
                    PanelNode::Button { id: "apply".into(), label: "Apply".into(), enabled: true },
                ],
            },
        };
        assert_eq!(call(&hooks, PLUGIN, SVC_UI_PANEL_SET_TREE, &valid.encode().unwrap()).unwrap(), ACK);
        host.with_panel("form", |v| assert_eq!(v.tree(), Some(&valid.root))).unwrap();

        let change = PanelEvent {
            panel_id: "form".into(),
            kind: PanelEventKind::TextChange { node_id: "lvl".into(), text: "99".into() },
        };
        let encoded = change.encode().unwrap();
        let decoded = PanelEvent::decode(&encoded).unwrap();
        assert_eq!(decoded, change);

        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&seen);
        hooks.register::<UiPanelEvent, _>(PLUGIN, Phase::Replace, 0, move |payload: &mut UiPanelEventPayload| {
            sink.lock().unwrap().push(payload.event.clone());
            HookFlow::Cancel
        });
        assert!(host.dispatch_event(&hooks, decoded.clone()));
        assert_eq!(*seen.lock().unwrap(), vec![decoded]);

        host.open(PLUGIN, "native-form").unwrap();
        let native_change = PanelEvent {
            panel_id: "native-form".into(),
            kind: PanelEventKind::TextChange { node_id: "lvl".into(), text: "75".into() },
        };
        assert!(host.dispatch_event(&hooks, native_change.clone()));
        assert_eq!(host.drain_events(PLUGIN), vec![native_change]);
    }
}
