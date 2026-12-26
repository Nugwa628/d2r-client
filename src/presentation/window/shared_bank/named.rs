use super::{Snapshot, Target};
use crate::mods::stash_send::{SendError, StashSend, TAB_MATERIALS};
use crate::mods::stash_tabs::{RequestError, StashTabsHandle, tab_permits};
use crate::presentation::{ItemView, Location};
use d2r_ui::inventory::SendToStash;
use d2r_ui::stash_panel::{StashMove, StashPanel, StashPlace};
use d2r_ui::stash_tabs::{NamedTab, StashTabs, StripTab, TabsEvent};
use std::fmt;

/// The hover line added while a carried item would be refused by the tab's filter.
const REFUSED_LINE: &str = "This tab does not accept that item.";

/// What the named-tab requests need from the `stash-tabs` package (the real handle or a test double).
pub(in crate::presentation::window) trait TabsPort {
    fn switch(&self, tab: u8) -> Result<(), RequestError>;
    fn request_move(&self, guid: u32, tab: u8, x: u8, y: u8) -> Result<u32, RequestError>;
}

impl TabsPort for StashTabsHandle {
    fn switch(&self, tab: u8) -> Result<(), RequestError> {
        StashTabsHandle::switch(self, tab)
    }

    fn request_move(&self, guid: u32, tab: u8, x: u8, y: u8) -> Result<u32, RequestError> {
        StashTabsHandle::request_move(self, guid, tab, x, y)
    }
}

/// What a send needs from the `stash-send` package (the real handle or a test double).
pub(in crate::presentation::window) trait SendPort {
    fn available(&self) -> bool;
    fn send(&self, guid: u32, tab: u8) -> Result<(), SendError>;
    fn stackable_pages(&self) -> Vec<u8> {
        Vec::new()
    }
    fn has_code_rules(&self) -> bool {
        false
    }
    fn is_stackable_code(&self, _code: &str) -> bool {
        false
    }
}

impl SendPort for StashSend {
    fn available(&self) -> bool {
        StashSend::available(self)
    }

    fn send(&self, guid: u32, tab: u8) -> Result<(), SendError> {
        StashSend::send(self, guid, tab)
    }

    fn stackable_pages(&self) -> Vec<u8> {
        StashSend::stackable_pages(self)
    }

    fn has_code_rules(&self) -> bool {
        StashSend::has_code_rules(self)
    }

    fn is_stackable_code(&self, code: &str) -> bool {
        StashSend::is_stackable_code(self, code)
    }
}

/// Why a named-tab switch or move request was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::presentation::window) enum NamedError {
    /// The strip index is not in the named tab list.
    NoSuchTab(usize),
    /// The server tab number does not fit the wire's one byte.
    TabOutOfRange(u16),
    Request(RequestError),
}

impl fmt::Display for NamedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoSuchTab(index) => write!(f, "no named stash tab at position {index}"),
            Self::TabOutOfRange(tab) => write!(f, "stash tab {tab} is out of range"),
            Self::Request(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for NamedError {}

fn wire_tab(tab: &NamedTab) -> Result<u8, NamedError> {
    u8::try_from(tab.tab).map_err(|_| NamedError::TabOutOfRange(tab.tab))
}

fn wire_send_page(tab: &NamedTab) -> Result<u8, SendRefusal> {
    u8::try_from(tab.page)
        .ok()
        .filter(|&page| page != TAB_MATERIALS)
        .ok_or(SendRefusal::TabOutOfRange(tab.page))
}

/// Publishes the server's named tabs on the panel's strip (after the stock tabs); true when the list changed.
/// A chosen named tab follows its server tab number and falls back to Personal when the server dropped it.
pub(in crate::presentation::window) fn sync_named_tabs(tabs: &mut StashTabs, list: Vec<NamedTab>) -> bool {
    if tabs.named_tabs() == list.as_slice() {
        return false;
    }
    let chosen = tabs.selected_named().map(|named| named.tab);
    tabs.set_named_tabs(list);
    if let Some(number) = chosen {
        let moved = tabs.named_tabs().iter().position(|named| named.tab == number);
        if !moved.is_some_and(|index| tabs.select_named(index)) {
            tabs.select(d2r_ui::stash_tabs::PERSONAL);
        }
    }
    true
}

/// A strip click on a named tab asks the server to switch; `None` for every stock event, which keeps its own path.
pub(in crate::presentation::window) fn switch_named(
    tabs: &StashTabs,
    event: TabsEvent,
    port: &impl TabsPort,
) -> Option<Result<(), NamedError>> {
    let TabsEvent::NamedTab(index) = event else { return None };
    let sent = tabs
        .named_tabs()
        .get(index)
        .ok_or(NamedError::NoSuchTab(index))
        .and_then(wire_tab)
        .and_then(|tab| port.switch(tab).map_err(NamedError::Request));
    Some(sent)
}

/// The hover hint of named tab `index`: its allow / deny lines, plus a refusal line when the carried item's
/// type chain (`carried`, if known) fails the filter. A UI hint only, the server stays authoritative.
pub(in crate::presentation::window) fn hover_hint(tabs: &StashTabs, index: usize, carried: Option<&[&str]>) -> Option<String> {
    let tab = tabs.named_tabs().get(index)?;
    let refused = carried.is_some_and(|types| !tab_permits(tab, types)).then(|| REFUSED_LINE.to_owned());
    let lines: Vec<String> = [tab.hover_hint(), refused].into_iter().flatten().collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Why a move onto a named tab was not planned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::presentation::window) enum MoveRefusal {
    /// The stash was reopened since the target was taken.
    Stale,
    /// Named tabs take bag items dropped on a cell only.
    NotBagToStash,
    /// The item is not in the bag cell the request names.
    ItemMissing,
    /// The item's footprint leaves the tab's grid.
    OutOfBounds,
    /// The tab's allow / deny filter refuses the item's type.
    Filtered,
    TabOutOfRange(u16),
}

/// A planned `request_move` of the `stash-tabs` package.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::presentation::window) struct NamedMove {
    pub guid: u32,
    pub tab: u8,
    pub x: u8,
    pub y: u8,
}

impl NamedMove {
    /// Sends the request; the answer arrives later in the package's message log. Returns the request's sequence number.
    pub fn send(self, port: &impl TabsPort) -> Result<u32, NamedError> {
        port.request_move(self.guid, self.tab, self.x, self.y).map_err(NamedError::Request)
    }
}

/// The chosen named tab of an open stash, the only place `request_move` is used (stock pages keep their stock actions).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::presentation::window) struct NamedTarget {
    opened: u32,
    tab: NamedTab,
}

impl NamedTarget {
    pub fn current(snapshot: &Snapshot, panel: &StashPanel) -> Option<Self> {
        if !panel.is_open() {
            return None;
        }
        let tab = panel.tabs.selected_named()?.clone();
        Some(Self { opened: snapshot.stash.as_ref()?.opened, tab })
    }

    pub fn tab(&self) -> &NamedTab {
        &self.tab
    }

    /// Plans dropping a bag item on a cell of this tab; `item_types` is the item's type chain when the caller knows it.
    pub fn plan_move(
        &self,
        snapshot: &Snapshot,
        request: StashMove,
        item_types: Option<&[&str]>,
    ) -> Result<NamedMove, MoveRefusal> {
        if snapshot.stash.as_ref().map(|grid| grid.opened) != Some(self.opened) {
            return Err(MoveRefusal::Stale);
        }
        let (StashPlace::Inventory(from @ Location::Bag { .. }), StashPlace::Stash { column, row }) = (request.from, request.to) else {
            return Err(MoveRefusal::NotBagToStash);
        };
        let item = bag_item(snapshot, request.item_id, from).ok_or(MoveRefusal::ItemMissing)?;
        let [w, h] = item.size;
        let inside = |origin: u8, extent: u8, limit: u8| extent > 0 && u16::from(origin) + u16::from(extent) <= u16::from(limit);
        if !inside(column, w, self.tab.w) || !inside(row, h, self.tab.h) {
            return Err(MoveRefusal::OutOfBounds);
        }
        if item_types.is_some_and(|types| !tab_permits(&self.tab, types)) {
            return Err(MoveRefusal::Filtered);
        }
        let tab = wire_tab(&self.tab).map_err(|_| MoveRefusal::TabOutOfRange(self.tab.tab))?;
        Ok(NamedMove { guid: item.id, tab, x: column, y: row })
    }
}

fn bag_item(snapshot: &Snapshot, id: u32, at: Location) -> Option<&ItemView> {
    snapshot.inventory.as_deref()?.items.iter().find(|item| item.id == id && item.location == at)
}

/// Where a move onto the visible tab goes: a stock page keeps its stock stash actions, a named tab uses `request_move`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::presentation::window) enum MoveRoute {
    Stock(Target),
    Named(NamedTarget),
}

impl MoveRoute {
    pub fn current(snapshot: &Snapshot, panel: &StashPanel) -> Option<Self> {
        if panel.tabs.selected_named().is_some() {
            NamedTarget::current(snapshot, panel).map(Self::Named)
        } else {
            Target::current(snapshot, panel).map(Self::Stock)
        }
    }
}

/// Why a send to the stash was not sent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::presentation::window) enum SendRefusal {
    /// Neither a named tab is chosen nor does the request name one: stock pages are no send target.
    NoNamedTab,
    TabOutOfRange(u16),
    /// The item is not a stored bag item.
    ItemNotInBag,
    Filtered,
    Send(SendError),
}

impl fmt::Display for SendRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoNamedTab => f.write_str("Choose a named stash tab to send to."),
            Self::TabOutOfRange(tab) => write!(f, "Stash tab {tab} is out of range."),
            Self::ItemNotInBag => f.write_str("That item is not in your backpack."),
            Self::Filtered => f.write_str(REFUSED_LINE),
            Self::Send(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for SendRefusal {}

/// The named tab a [`SendToStash`] goes to: the chosen one, else the strip entry the request's tab index names.
fn send_tab(tabs: &StashTabs, request: SendToStash) -> Option<&NamedTab> {
    if let Some(chosen) = tabs.selected_named() {
        return Some(chosen);
    }
    match tabs.strip_tabs().get(request.tab)? {
        StripTab::Named(index) => tabs.named_tabs().get(*index),
        StripTab::Fixed(_) => None,
    }
}

fn route_named_tab<'a>(
    tabs: &'a StashTabs,
    item_types: Option<&[&str]>,
    stackable_pages: &[u8],
) -> Option<&'a NamedTab> {
    let matches_page = |named: &NamedTab| {
        stackable_pages.is_empty()
            || wire_send_page(named).is_ok_and(|page| stackable_pages.contains(&page))
    };
    if let Some(types) = item_types {
        if let Some(named) = tabs.named_tabs().iter().find(|n| matches_page(n) && tab_permits(n, types)) {
            return Some(named);
        }
        return tabs.named_tabs().iter().find(|n| tab_permits(n, types));
    }
    tabs.selected_named()
        .or_else(|| tabs.named_tabs().iter().find(|n| matches_page(n)))
        .or_else(|| tabs.named_tabs().first())
}

/// Summary of a bulk Send-to-Stash click over the backpack.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::presentation::window) struct BulkSendOutcome {
    pub sent: usize,
    pub rate_limited: bool,
}

impl BulkSendOutcome {
    pub fn summary(self) -> String {
        if self.sent > 0 {
            format!("Sent {} item(s) to stash.", self.sent)
        } else {
            "No storable items to send.".to_owned()
        }
    }
}

/// Handles a drained [`SendToStash`]: resolves the active named tab and sends through `stash-send` when it is available.
/// Returns the sent (item, server tab); `item_types` is the item's type chain when the caller knows it.
pub(in crate::presentation::window) fn send_to_stash(
    snapshot: &Snapshot,
    tabs: &StashTabs,
    request: SendToStash,
    item_types: Option<&[&str]>,
    port: &impl SendPort,
) -> Result<(u32, u8), SendRefusal> {
    if !port.available() {
        return Err(SendRefusal::Send(SendError::Unavailable));
    }
    let bag_item = snapshot.inventory.as_deref().and_then(|inv| {
        inv.items
            .iter()
            .find(|item| item.id == request.item && matches!(item.location, Location::Bag { .. }))
    });
    if snapshot.shared_negotiated
        && snapshot.stash_advanced
        && tabs.selected_named().is_none()
        && let Some(item) = bag_item
        && item.hover.base_code.as_deref().is_some_and(|code| tabs.layout_has_material_slot(code))
    {
        port.send(request.item, TAB_MATERIALS).map_err(SendRefusal::Send)?;
        return Ok((request.item, TAB_MATERIALS));
    }
    let stackable_pages = port.stackable_pages();
    let tab = if let Some(chosen) = tabs.selected_named() {
        chosen
    } else if item_types.is_some() {
        route_named_tab(tabs, item_types, &stackable_pages).or_else(|| send_tab(tabs, request)).ok_or(SendRefusal::NoNamedTab)?
    } else {
        send_tab(tabs, request).ok_or(SendRefusal::NoNamedTab)?
    };
    let wire = wire_send_page(tab)?;
    if bag_item.is_none() {
        return Err(SendRefusal::ItemNotInBag);
    }
    if item_types.is_some_and(|types| !tab_permits(tab, types)) {
        return Err(SendRefusal::Filtered);
    }
    port.send(request.item, wire).map_err(SendRefusal::Send)?;
    Ok((request.item, wire))
}

/// Bulk-sends all eligible bag items to their primary stackable materials slot or matching named stash tab.
pub(in crate::presentation::window) fn send_all_to_stash<'a>(
    snapshot: &Snapshot,
    tabs: &StashTabs,
    mut item_types_of: impl FnMut(&str) -> Option<Vec<&'a str>>,
    mut is_material_slot: impl FnMut(&str) -> bool,
    mut skip_item: impl FnMut(&ItemView) -> bool,
    port: &impl SendPort,
) -> Result<BulkSendOutcome, SendRefusal> {
    if !port.available() {
        return Err(SendRefusal::Send(SendError::Unavailable));
    }
    let Some(inv) = snapshot.inventory.as_deref() else {
        return Ok(BulkSendOutcome::default());
    };
    let stackable_pages = port.stackable_pages();
    let check_codes = port.has_code_rules();
    let mut out = BulkSendOutcome::default();
    for item in &inv.items {
        if !matches!(item.location, Location::Bag { .. }) || skip_item(item) {
            continue;
        }
        let code = item.hover.base_code.as_deref();
        let wire = if code.is_some_and(&mut is_material_slot) {
            TAB_MATERIALS
        } else {
            if check_codes && !code.is_some_and(|c| port.is_stackable_code(c)) {
                continue;
            }
            let owned_types = code.and_then(&mut item_types_of);
            let types_slice = owned_types.as_deref();
            let Some(target) = route_named_tab(tabs, types_slice, &stackable_pages) else {
                continue;
            };
            if types_slice.is_some_and(|types| !tab_permits(target, types)) {
                continue;
            }
            let Ok(wire) = wire_send_page(target) else {
                continue;
            };
            wire
        };
        match port.send(item.id, wire) {
            Ok(()) => out.sent += 1,
            Err(SendError::RateLimited) => {
                out.rate_limited = true;
                break;
            }
            Err(err) => {
                if out.sent == 0 {
                    return Err(SendRefusal::Send(err));
                }
                break;
            }
        }
    }
    Ok(out)
}
