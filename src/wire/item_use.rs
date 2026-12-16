//! clientwire W1.7: the server cursor item put onto exactly one own bag item: stack (0x21), socket (0x28), scroll
//! into its tome (0x29) or item into the Horadric Cube (0x2A), before the 0x1F swap the inventory planner offers.
//!
//! For exactly one target, try the following in order. Retail parity remains tentative.
//!
//! 1. Stack (0x21) if class, quality (1..=3), file index, ethereal flag and damage stats match.
//!    Require `stackable` and no sockets. Compare minimum and maximum damage for primary,
//!    secondary and thrown attacks.
//! 2. Socket (0x28) a `sock` filler into an identified, unbroken, socketed target with `hasinv`,
//!    positive socket capacity and an empty socket.
//! 3. Add a `scro` to a `book` (0x29) only when `ScrollSpellCode` and `BookSpellCode` resolve
//!    to the same books.txt row. This ensures matching first suffixes.
//! 4. Insert into the cube (`box `, 0x2A) only if its grid has room. Otherwise send nothing.
//! 5. Fall back to the inventory swap planner (0x1F).
//!
//! - [`decide`] for the play.rs clientwire HOOK in the `PlaceCursorItem` arm: a bag cell whose footprint covers
//!   exactly one own bag item (`LiveItems::bag_swap_partner`, every bag footprint known). `Decision::Swap` keeps the
//!   existing planner (0x18 / 0x1F); an unknown fact (no catalog row, not decoded, books.txt unread) is `Swap` too,
//!   never a guess.
//! - [`CursorUses`]: the 250 ms throttle, and the cursor item stays taken after a send until the server's cursor
//!   changes or [`RELEASE_MS`] passes (AUTHORED: the classic client removes it locally at once).
//! - Interruptibility checks, placement sounds and the full-cube cue (0x13) are omitted.
//!   Stash, cube pages and two-item cube collisions retain their existing planners.

use std::sync::OnceLock;

use d2r_assets::item_catalog::{ItemEntry, WireNames};
use d2_items::items::{ItemFlags, ItemQuality};

use d2_gs::d2gs_messages::ClientMessage;

use super::commands::{Refusal, WireCommand};
use super::Wire;
use crate::live_items::{InstanceTail, LiveItem, LiveItems, OwnStats, Place};
use crate::world::ClientWorld;

/// The installed books.txt.
pub const BOOKS_TXT: &str = "data/global/excel/books.txt";
/// Multiplayer inventory action delay.
pub const THROTTLE_MS: u64 = 250;
/// AUTHORED: how long a sent cursor item stays taken while the server's cursor still holds it.
pub const RELEASE_MS: u64 = 1000;
/// The cube's base code (installed misc.txt).
pub const CUBE_CODE: &str = "box";
/// The vanilla cube grid; a live session reads `LiveItems::cube_grid` (inventory.txt "Transmogrify Box Page 1").
pub const CUBE_GRID: [u8; 2] = d2r_ui::horadric_cube_panel::SERVER_GRID;
/// Itemstatcost.txt ids compared for stacking.
pub const STACK_DAMAGE_STATS: [u16; 6] = [21, 22, 23, 24, 159, 160];

/// What the cursor click on one bag item does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// Send this command.
    Send(WireCommand),
    /// The cube has no room for the cursor item: nothing is sent (classic: the player's sound 0x13).
    CubeFull,
    /// The existing planner (0x1F swap).
    Swap,
}

/// books.txt: (scroll code, book code) per row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BookRows(pub Vec<(String, String)>);

impl BookRows {
    pub fn parse(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let header: Vec<&str> = lines.next().ok_or("books.txt is empty")?.split('\t').collect();
        let col = |name: &str| header.iter().position(|h| h.trim().eq_ignore_ascii_case(name)).ok_or(format!("books.txt has no {name}"));
        let (scroll, book) = (col("ScrollSpellCode")?, col("BookSpellCode")?);
        let rows = lines
            .filter(|l| !l.trim().is_empty())
            .map(|l| {
                let cells: Vec<&str> = l.split('\t').collect();
                let cell = |i: usize| cells.get(i).map(|c| c.trim().to_ascii_lowercase()).unwrap_or_default();
                (cell(scroll), cell(book))
            })
            .collect();
        Ok(Self(rows))
    }

    /// The installed table, read once; None (logged once) without it.
    pub fn installed() -> Option<&'static BookRows> {
        static ROWS: OnceLock<Option<BookRows>> = OnceLock::new();
        let files = d2r_assets::gamefiles::active()?;
        ROWS.get_or_init(|| {
            let read = files.read(BOOKS_TXT).map_err(|e| format!("{BOOKS_TXT}: {e}"));
            read.and_then(|b| Self::parse(&String::from_utf8_lossy(&b)))
                .map_err(|e| eprintln!("clientwire: {e}; scrolls are not put into tomes"))
                .ok()
        })
        .as_ref()
    }

    /// Find a books.txt row by scroll or book code.
    pub fn row(&self, code: &str, scroll: bool) -> Option<usize> {
        self.0.iter().position(|(s, b)| if scroll { s == code } else { b == code })
    }
}

/// The throttle and the taken cursor item (module note).
#[derive(Clone, Debug, Default)]
pub struct CursorUses {
    last_ms: Option<u64>,
    taken: Option<(u32, u64)>,
    /// The sent command whose server outcome is still unseen.
    expect: Option<(WireCommand, u64)>,
}

/// What the confirmed server item state says about a sent onto-item command.
///
/// - 0x28 makes the filler a socket child of the target.
/// - 0x29 clears the cursor (0x42), removes the scroll and updates tome quantity (0x3E).
/// - 0x2A moves the item to the cube page.
/// - 0x21 removes the cursor item and changes the target quantity.
/// - A silent refusal releases the wait after [`RELEASE_MS`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OntoOutcome {
    /// The server put the cursor item where the command asked.
    Confirmed { opcode: u8, item: u32 },
    /// The cursor item moved somewhere the command did not ask for (another update won).
    Moved { opcode: u8, item: u32 },
    /// No server answer within [`RELEASE_MS`] (the silent refusal).
    Unanswered { opcode: u8, item: u32 },
}

fn onto_parts(command: &WireCommand) -> Option<(u8, u32, u32)> {
    Some(match *command {
        WireCommand::StackItem { cursor, target: Some(target) } => (0x21, cursor, target),
        WireCommand::InsertSocket { cursor, item } => (0x28, cursor, item),
        WireCommand::ScrollToTome { scroll, tome } => (0x29, scroll, tome),
        WireCommand::ItemToCube { item, cube } => (0x2A, item, cube),
        _ => return None,
    })
}

impl CursorUses {
    /// Whether a decision may send now for the server cursor item `cursor` (the throttle and the taken item).
    pub fn ready(&mut self, cursor: u32, now_ms: u64) -> bool {
        if let Some((id, at)) = self.taken {
            if id == cursor && now_ms.saturating_sub(at) < RELEASE_MS {
                return false;
            }
            self.taken = None;
        }
        self.last_ms.is_none_or(|t| now_ms.saturating_sub(t) > THROTTLE_MS)
    }

    /// A decision was sent for `cursor`.
    pub fn sent(&mut self, cursor: u32, now_ms: u64) {
        self.last_ms = Some(now_ms);
        self.taken = Some((cursor, now_ms));
    }

    /// `command` was written; its outcome is read from the confirmed item state ([`Self::observe`]).
    pub fn sent_command(&mut self, command: &WireCommand, now_ms: u64) {
        if let Some((_, cursor, _)) = onto_parts(command) {
            self.sent(cursor, now_ms);
            self.expect = Some((command.clone(), now_ms));
        }
    }

    /// Whether a sent onto-item command still waits for its server outcome (other item requests wait too).
    pub fn waiting(&self, now_ms: u64) -> bool {
        self.expect.as_ref().is_some_and(|(_, at)| now_ms.saturating_sub(*at) < RELEASE_MS)
    }

    /// The outcome of the waiting command on the confirmed server item state, once.
    pub fn observe(&mut self, items: &LiveItems, now_ms: u64) -> Option<OntoOutcome> {
        let (command, at) = self.expect.as_ref()?;
        let (opcode, item, target) = onto_parts(command)?;
        let place = items.get(item).map(|i| i.place);
        let outcome = match (opcode, place) {
            (_, Some(Place::Cursor)) if now_ms.saturating_sub(*at) >= RELEASE_MS => OntoOutcome::Unanswered { opcode, item },
            (_, Some(Place::Cursor)) => return None,
            (0x28, Some(Place::Socket { parent })) if parent == target => OntoOutcome::Confirmed { opcode, item },
            (0x2A, Some(Place::Cube { .. })) => OntoOutcome::Confirmed { opcode, item },
            (0x21 | 0x29, None) if items.get(target).is_some() => OntoOutcome::Confirmed { opcode, item },
            _ => OntoOutcome::Moved { opcode, item },
        };
        self.expect = None;
        self.taken = None;
        Some(outcome)
    }
}

/// True when modifier keys permit socketing: holding `Ctrl` or `Shift` prevents accidental socketing.
pub fn socket_modifiers_safe(ctrl: bool, shift: bool) -> bool {
    !ctrl && !shift
}

/// True when `place` is a container where `0x28` socketing is allowed from the bag onto-item path.
/// Disallows equipped slots, ground, cube, trade, shop, and stash containers (including Shared Stash).
pub fn socket_target_container_allowed(place: Place) -> bool {
    matches!(place, Place::Bag { .. })
}

/// True when socketing is permitted on the given stash tab index: Shared Stash and RotW stackable tabs
/// (Gems / Materials / Runes) never allow direct socketing.
pub fn socket_allowed_in_stash_tab(tab: usize) -> bool {
    tab == d2r_ui::stash_tabs::PERSONAL
}

/// True when an onto-item command should play its placement sound immediately at send time.
/// `0x28` (`InsertSocket`) defers audio until server confirmation (`OntoOutcome::Confirmed { opcode: 0x28, .. }`)
/// so refused attempts stay silent and confirmed insertions never double-play.
pub fn play_sound_on_send(opcode: u8) -> bool {
    opcode != 0x28
}

impl Wire {
    /// play.rs clientwire HOOK: the server cursor item `cursor` clicked at bag cell (`column`, `row`) while no item
    /// request waits. `None`: the inventory planner keeps it (0x18 / 0x1F). `Some(Ok)`: send this message.
    /// `Some(Err(Refusal::Local))`: taken without a send (the throttle, the taken cursor item, a full cube).
    pub fn cursor_onto_item(&mut self, world: &ClientWorld, cursor: u32, column: u8, row: u8, now_ms: u64) -> Option<Result<ClientMessage, Refusal>> {
        self.cursor_onto_item_with_modifiers(world, cursor, column, row, now_ms, false, false)
    }

    /// Like [`Self::cursor_onto_item`], refusing accidental `0x28` socketing while `Ctrl` or `Shift` is held.
    pub fn cursor_onto_item_with_modifiers(
        &mut self,
        world: &ClientWorld,
        cursor: u32,
        column: u8,
        row: u8,
        now_ms: u64,
        ctrl: bool,
        shift: bool,
    ) -> Option<Result<ClientMessage, Refusal>> {
        match decide_with_modifiers(&world.items, BookRows::installed(), cursor, column, row, ctrl, shift) {
            Decision::Swap => None,
            Decision::CubeFull => {
                eprintln!("clientwire: item {cursor} not put into the cube: no room (classic: sound 0x13, not ported)");
                Some(Err(Refusal::Local))
            }
            Decision::Send(_) if !self.item_use.ready(cursor, now_ms) => Some(Err(Refusal::Local)),
            Decision::Send(command) => {
                let message = self.command(&command, world);
                if message.is_ok() {
                    self.item_use.sent_command(&command, now_ms);
                }
                Some(message)
            }
        }
    }
}

/// Allow normal Inventory bag-to-bag clicks (local carry, without Stash/Cube/Trade open)
/// to trigger `0x21` stack, `0x28` socket, `0x29` scroll-to-tome and `0x2A` item-to-cube by lifting the source
/// item (`0x19`) and immediately dispatching `cursor_onto_item` once the pickup confirms. `D2R_BAG_ONTO_ITEM=0`
/// disables and keeps the plain `0x1F` swap planner.
pub fn bag_onto_item_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_BAG_ONTO_ITEM").map_or(true, |v| v.trim() != "0"))
}

/// The classic decision for the server cursor item `cursor` placed at bag cell (`column`, `row`) (module note).
pub fn decide(items: &LiveItems, books: Option<&BookRows>, cursor: u32, column: u8, row: u8) -> Decision {
    decide_with_modifiers(items, books, cursor, column, row, false, false)
}

/// Like [`decide`], preventing accidental `0x28` socketing while `Ctrl` or `Shift` is held.
pub fn decide_with_modifiers(
    items: &LiveItems,
    books: Option<&BookRows>,
    cursor: u32,
    column: u8,
    row: u8,
    ctrl: bool,
    shift: bool,
) -> Decision {
    let Some(held) = items.cursor().filter(|c| c.id == cursor) else { return Decision::Swap };
    let Some(size) = items.size_of(held) else { return Decision::Swap };
    let Some(target) = items.bag_swap_partner(size, column, row, cursor).and_then(|id| items.get(id)) else {
        return Decision::Swap;
    };
    pair_with_modifiers(items, books, held, target, ctrl, shift)
}

/// The same classic onto-item decision (`0x21` / `0x28` / `0x29` / `0x2A`) for an own bag item
/// `item_id` clicked onto bag cell (`column`, `row`) while the server cursor is empty (normal Inventory local carry).
pub fn decide_bag_move(items: &LiveItems, books: Option<&BookRows>, item_id: u32, column: u8, row: u8) -> Decision {
    decide_bag_move_with_modifiers(items, books, item_id, column, row, false, false)
}

/// Like [`decide_bag_move`], preventing accidental `0x28` socketing while `Ctrl` or `Shift` is held.
pub fn decide_bag_move_with_modifiers(
    items: &LiveItems,
    books: Option<&BookRows>,
    item_id: u32,
    column: u8,
    row: u8,
    ctrl: bool,
    shift: bool,
) -> Decision {
    if items.cursor().is_some() {
        return Decision::Swap;
    }
    let Some(held) = items.get(item_id).filter(|i| items.is_local(i) && matches!(i.place, Place::Bag { .. })) else {
        return Decision::Swap;
    };
    let Some(size) = items.size_of(held) else { return Decision::Swap };
    let Some(target) = items.bag_swap_partner(size, column, row, item_id).and_then(|id| items.get(id)) else {
        return Decision::Swap;
    };
    pair_with_modifiers(items, books, held, target, ctrl, shift)
}

/// The decision for the cursor item `held` onto the one item `target` (steps 1 to 5 of the module note).
#[cfg(test)]
pub(crate) fn pair(items: &LiveItems, books: Option<&BookRows>, held: &LiveItem, target: &LiveItem) -> Decision {
    pair_with_modifiers(items, books, held, target, false, false)
}

pub(crate) fn pair_with_modifiers(
    items: &LiveItems,
    books: Option<&BookRows>,
    held: &LiveItem,
    target: &LiveItem,
    ctrl: bool,
    shift: bool,
) -> Decision {
    let cursor = held.id;
    let (Some(a), Some(b), Some(size)) = (items.entry(held), items.entry(target), items.size_of(held)) else { return Decision::Swap };
    if stackables_equal(held, a, target, b) {
        return Decision::Send(WireCommand::StackItem { cursor, target: Some(target.id) });
    }
    if socket_modifiers_safe(ctrl, shift) && can_socket(held, a, target, b) {
        return Decision::Send(WireCommand::InsertSocket { cursor, item: target.id });
    }
    if a.is_type("scro") && b.is_type("book") {
        let rows = books.and_then(|t| Some((t.row(a.code.as_str(), true)?, t.row(b.code.as_str(), false)?)));
        if rows.is_some_and(|(s, t)| s == t) {
            return Decision::Send(WireCommand::ScrollToTome { scroll: cursor, tome: target.id });
        }
    }
    if b.code.as_str() == CUBE_CODE {
        return match cube_has_room(items, size) {
            Some(true) => Decision::Send(WireCommand::ItemToCube { item: cursor, cube: target.id }),
            Some(false) => Decision::CubeFull,
            None => Decision::Swap,
        };
    }
    Decision::Swap
}

fn flag(item: &LiveItem, f: u32) -> Option<bool> {
    item.flags.map(|flags| flags.has(f))
}

/// Check stack compatibility. Missing facts return false.
fn stackables_equal(x: &LiveItem, xe: &ItemEntry, y: &LiveItem, ye: &ItemEntry) -> bool {
    let low_quality = |q: Option<ItemQuality>| matches!(q, Some(ItemQuality::Inferior | ItemQuality::Normal | ItemQuality::Superior));
    // The quality file index: inferior / superior carry it; normal stackables have none (0).
    let file_index = |n: &WireNames| match n {
        WireNames::Normal => Some(0u8),
        WireNames::FileIndex { index, .. } => Some(*index),
        _ => None,
    };
    let damage_equal = || {
        let (sx, sy) = (x.own_stats(), y.own_stats());
        let known = |s: &OwnStats| matches!(s, OwnStats::Nothing | OwnStats::Lists(_));
        known(&sx) && known(&sy) && STACK_DAMAGE_STATS.iter().all(|&id| sx.active_total(id, 0) == sy.active_total(id, 0))
    };
    xe.code == ye.code
        && xe.stackable == Some(true)
        && x.quality.is_some()
        && x.quality == y.quality
        && low_quality(x.quality)
        && file_index(&x.names).is_some()
        && file_index(&x.names) == file_index(&y.names)
        && flag(x, ItemFlags::ETHEREAL).is_some()
        && flag(x, ItemFlags::ETHEREAL) == flag(y, ItemFlags::ETHEREAL)
        && flag(x, ItemFlags::SOCKETED) == Some(false)
        && flag(y, ItemFlags::SOCKETED) == Some(false)
        && damage_equal()
}

/// Check socket compatibility. Missing facts return false.
fn can_socket(cursor_item: &LiveItem, cursor: &ItemEntry, target: &LiveItem, te: &ItemEntry) -> bool {
    let InstanceTail::Decoded { item_level, sockets_filled, tail, .. } = &target.tail else { return false };
    cursor.is_type("sock")
        && flag(cursor_item, ItemFlags::IDENTIFIED) == Some(true)
        && socket_target_container_allowed(target.place)
        && flag(target, ItemFlags::SOCKETED) == Some(true)
        && flag(target, ItemFlags::RUNEWORD) != Some(true)
        && te.has_inventory == Some(true)
        && te.max_sockets(*item_level).is_some_and(|m| m > 0)
        && flag(target, ItemFlags::IDENTIFIED) == Some(true)
        && flag(target, ItemFlags::BROKEN) == Some(false)
        && tail.sockets.value().and_then(|w| te.socket_total(w, *item_level)).is_some_and(|total| total > *sockets_filled)
}

/// Check room for `size` on the cube grid. An unknown item footprint yields `None`.
fn cube_has_room(items: &LiveItems, size: [u8; 2]) -> Option<bool> {
    let mut taken = Vec::new();
    for item in items.items().filter(|i| items.is_local(i)) {
        if let Place::Cube { x, y } = item.place {
            taken.push((x, y, items.size_of(item)?));
        }
    }
    let [w, h] = items.cube_grid();
    if size[0] > w || size[1] > h {
        return Some(false);
    }
    let free = |cx: u8, cy: u8| {
        taken.iter().all(|&(x, y, s)| {
            let overlap_x = cx < x + s[0] && x < cx + size[0];
            let overlap_y = cy < y + s[1] && y < cy + size[1];
            !(overlap_x && overlap_y)
        })
    };
    Some((0..=h - size[1]).any(|cy| (0..=w - size[0]).any(|cx| free(cx, cy))))
}

#[cfg(test)]
mod tests;
