//! item-tooltips (2026-12-11): the hint block of the item card and the Shift / Ctrl quick actions it promises.
//!
//! Hint rows use installed `ui.json` strings and the tooltip's `substringColor`. Show Equip or Unequip first,
//! then Drop or Move, then "Hold Shift to Compare". Only offer actions available from confirmed state
//! and existing 1.14d requests.
//!
//! | Hovered item | Shift + Left Click | Ctrl + Left Click |
//! | --- | --- | --- |
//! | bag item | Equip (0x19, 0x1A / 0x1D; a displaced item is placed in the bag, 0x18), requirements met | Drop (no stash / cube), Move (stash open, room), Move to Horadric Cube (cube open, room) |
//! | bag potion | Equip = into the belt (the existing belt move) | as above |
//! | stash item | Equip into an empty body location (stash move), else the worn item first goes to the bag (0x1C, 0x18), or with a full bag to a free stash cell (0x1C, 0x18 page 4; 1212) | Move to Inventory (bag room) |
//! | cube item | none (UNRESOLVED) | Move to Inventory (bag room) |
//! | equipped item | Unequip (0x1C, 0x18 to the first free bag cell) | none |
//! | belt potion | Unequip (0x24 to the cursor, 0x18 to the bag) | Drop (0x24, 0x17) |
//!
//! - "Hold Shift to Compare" whenever an equipped item of that type is compared, also while Shift is held (05, 07).
//! - No body Equip row for explicitly unidentified items or unmet requirements (03 / 04). A broken item keeps its Equip row (HYPOTHESIS).
//! - UNRESOLVED: vendor, trade and NPC screens keep their existing rows (no quick action rows); which hand or ring a
//!   Shift equip replaces when both are worn (HYPOTHESIS: the first body location, the compare card "1"); where the
//!   displaced item goes (HYPOTHESIS: the new item's former bag place when it fits, else the first free cell in the
//!   server's column-major order); a two-handed swap the server refuses is restored (no hint suppression yet).
//! - When equipping from the stash, a displaced item moves into the bag when it
//!   has room, else to the first free stash cell in column-major order while the stash item still holds its cells
//!   (HYPOTHESIS: where retail puts it is not captured; the two existing 1.14d stash requests need no cursor swap).
use std::collections::HashMap;
use std::time::{Duration, Instant};

use d2r_ui::horadric_cube_panel::{CubeMove, CubePlace};
use d2r_ui::inventory::{Location, body_loc};
use d2r_ui::stash_panel::{StashMove, StashPlace};

use super::{Action, Tables};
use crate::inventory_actions::{BagBirth, BagDrop, CursorBirth};
use crate::presentation::{InventoryView, ItemView, MoveRequest, Snapshot, StashView, model};

/// Where the hovered item is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Spot {
    Bag,
    Stash,
    Cube,
    Equipped,
    Belt,
    /// a store, trade or hireling item: no quick action rows
    Other,
}

/// The Ctrl + Left Click row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CtrlHint {
    Drop,
    MoveToStash,
    MoveToInventory,
    MoveToCube,
}

/// The hint rows of one card (module note).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Hints {
    pub equip: bool,
    pub unequip: bool,
    pub ctrl: Option<CtrlHint>,
    pub compare: bool,
}

/// Installed ui.json keys for the hint rows.
pub(super) const EQUIP: &str = "InventoryItemTooltipAppenderEquip";
pub(super) const UNEQUIP: &str = "InventoryItemTooltipAppenderUnequip";
pub(super) const DROP: &str = "InventoryItemTooltipAppenderDrop";
pub(super) const MOVE: &str = "InventoryItemTooltipAppenderMove";
pub(super) const MOVE_INVENTORY: &str = "InventoryItemTooltipAppenderMoveInventory";
pub(super) const MOVE_CUBE: &str = "InventoryItemTooltipAppenderMoveCube";
pub(super) const CTRL_LEFT_CLICK: &str = "InventoryItemTooltipKeyComboCtrlLC";
pub(super) const HOLD_SHIFT: &str = "holdShift";
pub(super) const CURRENTLY_EQUIPPED: &str = "currentEquip";
pub(super) const VIEWING: &str = "CurrentTooltipInfo";
pub(super) const CYCLE: &str = "PCCycleComparisonTooltips";

/// `%s` of a ui.json template filled with `with` (the key combo of `InventoryItemTooltipAppenderMove*`).
pub(super) fn fill_s(template: &str, with: &str) -> String {
    template.replacen("%s", with, 1)
}

impl Hints {
    /// The rows, top to bottom. A key the installed strings lack is left out and named in `missing` (no English
    /// fallback).
    pub fn lines(&self, strings: &HashMap<String, String>, missing: &mut Vec<String>) -> Vec<String> {
        let mut get = |key: &str| {
            let text = strings.get(key).cloned();
            if text.is_none() {
                missing.push(format!("item card hint: ui.json {key} unresolved"));
            }
            text
        };
        let mut out = Vec::new();
        if self.equip {
            out.extend(get(EQUIP));
        } else if self.unequip {
            out.extend(get(UNEQUIP));
        }
        match self.ctrl {
            Some(CtrlHint::Drop) => out.extend(get(DROP)),
            Some(CtrlHint::MoveToStash) => out.extend(get(MOVE)),
            Some(CtrlHint::MoveToInventory) => {
                if let (Some(t), Some(k)) = (get(MOVE_INVENTORY), get(CTRL_LEFT_CLICK)) {
                    out.push(fill_s(&t, &k));
                }
            }
            Some(CtrlHint::MoveToCube) => {
                if let (Some(t), Some(k)) = (get(MOVE_CUBE), get(CTRL_LEFT_CLICK)) {
                    out.push(fill_s(&t, &k));
                }
            }
            None => {}
        }
        if self.compare {
            out.extend(get(HOLD_SHIFT));
        }
        out
    }
}

/// The Ctrl row of a Ctrl quick move the window would send (`ctrl_quick_move_action`).
pub(super) fn ctrl_hint_of(action: Option<&Action>) -> Option<CtrlHint> {
    match action? {
        Action::DropCarriedItem { .. } => Some(CtrlHint::Drop),
        Action::MoveStashItem { request: StashMove { to: StashPlace::Stash { .. }, .. }, .. } => Some(CtrlHint::MoveToStash),
        Action::MoveStashItem { request: StashMove { to: StashPlace::Inventory(_), .. }, .. } => Some(CtrlHint::MoveToInventory),
        Action::MoveCubeItem(CubeMove { to: CubePlace::Cube { .. }, .. }) => Some(CtrlHint::MoveToCube),
        Action::MoveCubeItem(CubeMove { to: CubePlace::Inventory(_), .. }) => Some(CtrlHint::MoveToInventory),
        _ => None,
    }
}

/// Bag footprints `(id, [x, y], [w, h])` of the view, without `except`.
fn bag_rects(inv: &InventoryView, except: &[u32]) -> Vec<(u32, [u8; 2], [u8; 2])> {
    inv.items
        .iter()
        .filter(|i| !except.contains(&i.id))
        .filter_map(|i| match i.location {
            Location::Bag { column, row } => Some((i.id, [column, row], i.size)),
            Location::Equipment(_) => None,
        })
        .collect()
}

fn overlaps(a: ([u8; 2], [u8; 2]), b: ([u8; 2], [u8; 2])) -> bool {
    let ([ax, ay], [aw, ah]) = a;
    let ([bx, by], [bw, bh]) = b;
    ax < bx.saturating_add(bw) && bx < ax.saturating_add(aw) && ay < by.saturating_add(bh) && by < ay.saturating_add(ah)
}

/// A free bag cell for a footprint of `size` once the items `except` have left: `prefer` when free, else the first
/// free top-left cell in column-major order.
pub(super) fn bag_cell_for(inv: &InventoryView, size: [u8; 2], except: &[u32], prefer: Option<[u8; 2]>) -> Option<[u8; 2]> {
    grid_cell_for(bag_rects(inv, except), inv.size, size, prefer)
}

/// A free stash cell for a footprint of `size` (every stash item stays), column-major as [`bag_cell_for`].
pub(super) fn stash_cell_for(stash: &StashView, size: [u8; 2]) -> Option<[u8; 2]> {
    let occupied = stash
        .items
        .iter()
        .filter_map(|i| match i.location {
            Location::Bag { column, row } => Some((i.id, [column, row], i.size)),
            Location::Equipment(_) => None,
        })
        .collect();
    grid_cell_for(occupied, stash.size, size, None)
}

fn grid_cell_for(occupied: Vec<(u32, [u8; 2], [u8; 2])>, grid: [u8; 2], size: [u8; 2], prefer: Option<[u8; 2]>) -> Option<[u8; 2]> {
    let [gw, gh] = grid;
    let [sw, sh] = size;
    if sw == 0 || sh == 0 || sw > gw || sh > gh {
        return None;
    }
    let free = |at: [u8; 2]| at[0] + sw <= gw && at[1] + sh <= gh && occupied.iter().all(|&(_, p, s)| !overlaps((at, size), (p, s)));
    if let Some(at) = prefer.filter(|at| free(*at)) {
        return Some(at);
    }
    (0..=gw - sw).flat_map(|x| (0..=gh - sh).map(move |y| [x, y])).find(|at| free(*at))
}

/// The body location a Shift equip of `item` takes and the worn item it displaces (module note): a worn item of the
/// same kind (shield with shield, weapon with weapon) in a candidate location, else an empty candidate location, else
/// the first candidate. `None`: not equippable here.
pub(super) fn equip_target(item: &ItemView, inv: &InventoryView, tables: &Tables) -> Option<(u8, Option<u32>)> {
    // Both equip gates refuse unidentified gear. Stop before a stash swap can unequip the worn item.
    if item.hover.identified == Some(false) {
        return None;
    }
    body_target(item, inv, tables)
}

/// A refused Shift click on gear still belongs to Equip, even when unidentified.
pub(super) fn body_target(item: &ItemView, inv: &InventoryView, tables: &Tables) -> Option<(u8, Option<u32>)> {
    let code = item.hover.base_code.as_deref().or(item.hover.armor_base_code.as_deref());
    let mut candidates: Vec<u8> = code.map(|c| tables.equip_body_locs(c).to_vec()).unwrap_or_default();
    let shield = tables.shields.contains(&item.hover);
    if candidates.is_empty() && shield {
        candidates = vec![body_loc::RIGHT_ARM, body_loc::LEFT_ARM];
    }
    candidates.retain(|loc| (1..=10).contains(loc));
    let worn = |loc: u8| inv.items.iter().find(|i| i.location == Location::Equipment(loc));
    let arm = |loc: u8| loc == body_loc::RIGHT_ARM || loc == body_loc::LEFT_ARM;
    // Hands: a weapon replaces the worn weapon and a shield the worn shield (no second weapon in the free hand);
    // rings and other pairs fill a free location first.
    if candidates.iter().any(|&loc| arm(loc))
        && let Some(loc) = candidates.iter().copied().find(|&loc| worn(loc).is_some_and(|w| w.id != item.id && tables.shields.contains(&w.hover) == shield))
    {
        return Some((loc, worn(loc).map(|w| w.id)));
    }
    if let Some(loc) = candidates.iter().copied().find(|&loc| worn(loc).is_none()) {
        return Some((loc, None));
    }
    let loc = *candidates.first()?;
    Some((loc, worn(loc).map(|w| w.id)))
}

/// What a Shift + Left Click on the hovered item does: the first action and the follow-up the window keeps.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct ShiftPlan {
    pub action: Action,
    pub follow: Option<Follow>,
}

/// The second step of a quick action, sent once the confirmed state allows it (module note).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Follow {
    ReturnDisplaced(SwapReturn),
    /// Equip only after the displaced item reaches its planned bag or stash cell.
    StashEquip(StashEquip),
    /// After the belt pick: the potion on the cursor into the bag.
    BeltToBag { item_id: u32 },
    /// After the belt pick: the potion on the cursor onto the ground.
    BeltDrop { item_id: u32 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct StashEquip {
    item_id: u32,
    opened: u32,
    column: u8,
    row: u8,
    loc: u8,
    displaced: u32,
    destination: StashPlace,
    stage: StashStage,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StashStage {
    Worn,
    Lifted,
    Stored,
}

impl StashEquip {
    fn observe(mut self, previous: &Snapshot, next: &Snapshot) -> Option<Self> {
        let stash = next.stash.as_deref()?;
        let inv = next.inventory.as_deref()?;
        let source = stash.items.iter().find(|i| i.id == self.item_id)?;
        // Connected snapshots also bind the source to its player and spawn, even
        // when a replacement has the same ID and cell. Previews have no offers.
        if previous.stash_clicks.is_some() || next.stash_clicks.is_some() {
            let offer = |s: &Snapshot| s.stash_clicks.as_deref()?.iter().find(|c| c.id == self.item_id).copied();
            if offer(previous)? != offer(next)? {
                return None;
            }
        }
        if stash.opened != self.opened || source.location != (Location::Bag { column: self.column, row: self.row })
            || source.hover.identified == Some(false) || next.item_requirements.as_deref().is_some_and(|r| r.has_unmet(self.item_id))
        {
            return None;
        }
        let slot = Location::Equipment(self.loc);
        if self.stage == StashStage::Worn
            && next.stash_unequip_refusal != previous.stash_unequip_refusal
            && let Some((_, opened, request)) = next.stash_unequip_refusal
            && opened == self.opened
            && request.item_id == self.displaced
            && request.from == StashPlace::Inventory(slot)
            && request.to == self.destination
        {
            return None;
        }
        let worn = inv.items.iter().find(|i| i.location == slot);
        // The sequencer waits for Unequip before sending Place. The window can
        // receive both confirmations in a single snapshot, or draw between them.
        if let Some(cursor) = &next.cursor_item {
            if cursor.id != self.displaced || self.stage == StashStage::Stored || worn.is_some_and(|i| i.id != self.displaced) {
                return None;
            }
            self.stage = StashStage::Lifted;
        } else if !next.bag_belt_cursor_empty {
            return None;
        } else if let Some(item) = worn {
            if item.id != self.displaced || self.stage != StashStage::Worn {
                return None;
            }
            // A restore can replace the cursor snapshot before the window reads it.
            // A new arrival of this same item in any equipped slot distinguishes that from waiting for Unequip.
            let arrival = |s: &Snapshot| {
                s.equip_arrivals
                    .into_iter()
                    .flatten()
                    .find(|&(id, _)| id == item.id)
                    .or_else(|| s.hand_arrivals.into_iter().flatten().find(|&(id, _)| id == item.id))
            };
            if arrival(previous).zip(arrival(next)).is_some_and(|(a, b)| a != b) {
                return None;
            }
        } else {
            let (items, at) = match self.destination {
                StashPlace::Inventory(at) => (&inv.items, at),
                StashPlace::Stash { column, row } => (&stash.items, Location::Bag { column, row }),
            };
            if !items.iter().any(|i| i.id == self.displaced && i.location == at) {
                return None;
            }
            self.stage = StashStage::Stored;
        }
        Some(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SwapReturn {
    source: BagBirth,
    target: u8,
    worn_at: u8,
    displaced: u32,
    size: [u8; 2],
    stage: SwapStage,
}

// The two ordinary body swap replies can arrive in either order. The window can also
// skip intermediate snapshots. Never let a restoration or a different pickup resume a swap.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SwapStage {
    InBag,
    Lifted,
    EquippedFirst,
    DisplacedFirst(CursorBirth),
    Ready(CursorBirth),
}

impl SwapReturn {
    fn observe(self, snapshot: &Snapshot) -> Option<SwapStage> {
        use SwapStage::*;
        let inv = snapshot.inventory.as_deref()?;
        let target = Location::Equipment(self.target);
        let worn = Location::Equipment(self.worn_at);
        let moved = inv.items.iter().find(|i| i.id == self.source.id).map(|i| i.location);
        let old = inv.items.iter().find(|i| i.id == self.displaced);
        if old.is_some_and(|i| i.location != worn || i.size != self.size)
            || inv.items.iter().any(|i| (i.location == target || i.location == worn)
                && i.id != self.source.id && i.id != self.displaced)
        {
            return None;
        }
        let Some(cursor) = &snapshot.cursor_item else {
            if !snapshot.bag_belt_cursor_empty || old.is_none() {
                return None;
            }
            if moved == Some(target) {
                // An indirect swap (0x1B) updates both hands and the cursor together.
                // If the opposite item is still worn, the empty-hand equip is complete.
                return (target == worn && matches!(self.stage, InBag | Lifted | EquippedFirst)).then_some(EquippedFirst);
            }
            let [column, row] = self.source.cell;
            return (self.stage == InBag && moved == Some(Location::Bag { column, row })
                && snapshot.bag_move_births.as_deref()?.contains(&self.source)).then_some(InBag);
        };
        let birth = snapshot.bag_drop_birth?;
        if cursor.id == self.source.id {
            return (matches!(self.stage, InBag | Lifted) && birth == CursorBirth::from(self.source)
                && moved.is_none() && old.is_some()).then_some(Lifted);
        }
        if cursor.id != self.displaced || old.is_some() || cursor.size.is_some_and(|s| s != self.size)
            || matches!(self.stage, DisplacedFirst(previous) | Ready(previous) if previous != birth)
        {
            return None;
        }
        match moved {
            Some(at) if at == target => Some(Ready(birth)),
            None if target == worn && !matches!(self.stage, EquippedFirst | Ready(_)) => Some(DisplacedFirst(birth)),
            _ => None,
        }
    }
}

/// How long a follow-up waits for its confirmed state (a 1.14d request confirms well within this).
pub(super) const FOLLOW_TIMEOUT: Duration = Duration::from_secs(3);

/// Shift + Left Click on a bag item: equip it (module note). `unmet` = an explicitly unmet requirement.
pub(super) fn shift_equip_from_bag(item: &ItemView, snapshot: &Snapshot, tables: &Tables, unmet: bool) -> Option<ShiftPlan> {
    if unmet || !snapshot.bag_belt_cursor_empty || snapshot.cursor_item.is_some() {
        return None;
    }
    let inv = snapshot.inventory.as_deref()?;
    let (loc, displaced) = equip_target(item, inv, tables)?;
    let request = MoveRequest { item_id: item.id, from: item.location, to: Location::Equipment(loc) };
    let source = *snapshot.bag_move_births.as_deref()?.iter().find(|b| b.matches_move(&request))?;
    // Only the game state owner knows whether the opposite hand conflicts. Preserve the
    // empty-hand action either way, and require the actual indirect swap before returning it.
    let worn_at = match (displaced, loc) {
        (Some(_), _) => loc,
        (None, body_loc::RIGHT_ARM) => body_loc::LEFT_ARM,
        (None, body_loc::LEFT_ARM) => body_loc::RIGHT_ARM,
        _ => loc,
    };
    let mut worn = inv.items.iter().filter(|i| i.location == Location::Equipment(worn_at));
    let follow = if let Some(old) = worn.next() {
        if worn.next().is_some() || old.id == item.id {
            return None;
        }
        if displaced.is_some() {
            bag_cell_for(inv, old.size, &[item.id], Some(source.cell))?;
        }
        Some(Follow::ReturnDisplaced(SwapReturn {
            source, target: loc, worn_at, displaced: old.id, size: old.size, stage: SwapStage::InBag,
        }))
    } else {
        None
    };
    Some(ShiftPlan { action: Action::MoveBagItem { request, birth: source, free_bag: false }, follow })
}

/// Shift + Left Click on a stash item: equip it (module note).
pub(super) fn shift_equip_from_stash(item: &ItemView, stash: &StashView, inv: &InventoryView, tables: &Tables, unmet: bool) -> Option<ShiftPlan> {
    let Location::Bag { column, row } = item.location else { return None };
    if unmet {
        return None;
    }
    let (loc, displaced) = equip_target(item, inv, tables)?;
    let stash_move = Action::MoveStashItem {
        opened: stash.opened,
        request: StashMove { item_id: item.id, from: StashPlace::Stash { column, row }, to: StashPlace::Inventory(Location::Equipment(loc)) },
    };
    let Some(old) = displaced else { return Some(ShiftPlan { action: stash_move, follow: None }) };
    let old = inv.items.iter().find(|i| i.id == old)?;
    let follow = |destination| Some(Follow::StashEquip(StashEquip {
        item_id: item.id, opened: stash.opened, column, row, loc, displaced: old.id, destination, stage: StashStage::Worn,
    }));
    if let Some([c, r]) = bag_cell_for(inv, old.size, &[], None) {
        let to = Location::Bag { column: c, row: r };
        return Some(ShiftPlan {
            action: Action::MoveItem(MoveRequest { item_id: old.id, from: old.location, to }),
            follow: follow(StashPlace::Inventory(to)),
        });
    }
    // With a full bag, find free stash space for the displaced item first.
    let [c, r] = stash_cell_for(stash, old.size)?;
    let to = StashPlace::Stash { column: c, row: r };
    Some(ShiftPlan {
        action: Action::MoveStashItem {
            opened: stash.opened,
            request: StashMove { item_id: old.id, from: StashPlace::Inventory(old.location), to },
        },
        follow: follow(to),
    })
}

/// Shift + Left Click on an equipped item: unequip it into the first free bag cell.
pub(super) fn shift_unequip(item: &ItemView, inv: &InventoryView) -> Option<ShiftPlan> {
    let Location::Equipment(_) = item.location else { return None };
    let [column, row] = bag_cell_for(inv, item.size, &[], None)?;
    Some(ShiftPlan {
        action: Action::MoveItem(crate::presentation::MoveRequest { item_id: item.id, from: item.location, to: Location::Bag { column, row } }),
        follow: None,
    })
}

/// A belt potion's Shift row: Unequip when a 1 x 1 bag cell is free.
pub(super) fn belt_unequip_room(inv: &InventoryView) -> bool {
    bag_cell_for(inv, [1, 1], &[], None).is_some()
}

/// The window's follow-up state (module note).
#[derive(Debug, Default)]
pub(super) struct Quick {
    /// the compare card shown in cycle mode (counts right clicks; taken modulo the card count)
    pub compare_cycle: usize,
    /// the last drawn compare was in cycle mode: a Shift + right click cycles
    pub compare_cycle_shown: bool,
    /// the hovered item the cycle counts for (another item starts at card 1)
    pub compare_for: Option<u32>,
    pub follow: Option<(Follow, Instant)>,
    /// test record: the cards the last frame drew (the hovered card first, then the compare cards)
    #[cfg(test)]
    pub drawn: Vec<DrawnCard>,
}

/// Test record of one drawn item card: its visible row texts and its rect.
#[cfg(test)]
#[derive(Clone, Debug)]
pub(super) struct DrawnCard {
    pub body: Vec<String>,
    pub hints: Vec<String>,
    pub rect: d2r_ui::draw::Rect,
}

#[cfg(test)]
impl DrawnCard {
    pub fn of(body: &[d2r_ui::item_tooltip::Line<'_>], hints: &[d2r_ui::item_tooltip::Line<'_>], rect: d2r_ui::draw::Rect) -> Self {
        let rows = |lines: &[d2r_ui::item_tooltip::Line<'_>]| {
            d2r_ui::item_tooltip::rows(lines).into_iter().map(|(t, _)| t.to_owned()).collect()
        };
        Self { body: rows(body), hints: rows(hints), rect }
    }
}

impl Quick {
    pub fn start(&mut self, follow: Option<Follow>, now: Instant) {
        self.follow = follow.map(|f| (f, now));
    }

    pub fn cancel_swap(&mut self) {
        if matches!(self.follow, Some((Follow::ReturnDisplaced(_), _))) {
            self.follow = None;
        }
    }

    /// Observe every accepted snapshot, including changes between two draws.
    pub fn accept_snapshot(&mut self, previous: &Snapshot, next: &Snapshot, change: model::PanelContextChange) {
        let Some((follow, since)) = self.follow else { return };
        let session = |s: &Snapshot| s.movement.map(|m| (m.session_start, m.life));
        let changed = || change != model::PanelContextChange::Unchanged || session(previous) != session(next)
            || previous.world_identity != next.world_identity || previous.weapon_set != next.weapon_set
            || previous.cube.as_ref().map(|c| c.opened) != next.cube.as_ref().map(|c| c.opened)
            || next.wire.as_ref().is_some_and(|w| w.session_end.is_some());
        self.follow = match follow {
            Follow::BeltToBag { .. } | Follow::BeltDrop { .. } => return,
            _ if changed() => None,
            Follow::ReturnDisplaced(swap) => swap.observe(next).map(|stage| Follow::ReturnDisplaced(SwapReturn { stage, ..swap })),
            Follow::StashEquip(equip) => equip.observe(previous, next).map(Follow::StashEquip),
        }.map(|f| (f, since));
    }

    /// The follow-up's action once the confirmed state allows it; drops a follow-up after [`FOLLOW_TIMEOUT`].
    /// `held` = the confirmed server cursor item.
    pub fn poll(&mut self, held: Option<u32>, inv: Option<&InventoryView>, now: Instant) -> Option<Action> {
        let (follow, since) = self.follow?;
        if now.duration_since(since) > FOLLOW_TIMEOUT {
            self.follow = None;
            return None;
        }
        // A confirmed swap is terminal even when the bag filled up in the meantime.
        let action = inv.and_then(|inv| next_action(follow, held, inv));
        if action.is_some() || matches!(follow, Follow::ReturnDisplaced(SwapReturn { stage: SwapStage::Ready(_), .. })) {
            self.follow = None;
        }
        action
    }
}

/// The follow-up's action in the confirmed state, or `None` while it must wait.
pub(super) fn next_action(follow: Follow, held: Option<u32>, inv: &InventoryView) -> Option<Action> {
    match follow {
        Follow::ReturnDisplaced(swap) => {
            let SwapStage::Ready(birth) = swap.stage else { return None };
            let id = held.filter(|id| *id == swap.displaced)?;
            let [column, row] = bag_cell_for(inv, swap.size, &[], Some(swap.source.cell))?;
            // Recheck the exact cursor lifetime and free cell at dispatch, too.
            BagDrop::displayed(birth, id, Location::Bag { column, row }).map(Action::PlaceBagCursor)
        }
        Follow::StashEquip(StashEquip { item_id, opened, column, row, loc, stage, .. }) => {
            if stage != StashStage::Stored {
                return None;
            }
            let empty = held.is_none() && !inv.items.iter().any(|i| i.location == Location::Equipment(loc));
            empty.then_some(Action::MoveStashItem {
                opened,
                request: StashMove { item_id, from: StashPlace::Stash { column, row }, to: StashPlace::Inventory(Location::Equipment(loc)) },
            })
        }
        Follow::BeltToBag { item_id } => {
            (held == Some(item_id)).then_some(())?;
            let [column, row] = bag_cell_for(inv, [1, 1], &[item_id], None)?;
            Some(Action::PlaceCursorItem { item_id, to: Location::Bag { column, row } })
        }
        Follow::BeltDrop { item_id } => (held == Some(item_id)).then_some(Action::DropCursorItem { item_id }),
    }
}

#[cfg(test)]
mod stash_equip_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::{CursorItemView, ItemHover, WeaponSet};

    fn item(id: u32, size: [u8; 2], location: Location, code: &str) -> ItemView {
        ItemView {
            id,
            label: format!("item {id}"),
            size,
            location,
            art: None,
            classic_art: None,
            usable: false,
            hover: ItemHover { base_code: Some(code.into()), ..Default::default() },
        }
    }

    fn frame(inv: InventoryView, held: Option<u32>) -> Snapshot {
        let births = inv.items.iter().filter_map(|i| {
            let Location::Bag { column, row } = i.location else { return None };
            Some(BagBirth { player: 1, id: i.id, spawn: 1, cell: [column, row] })
        }).collect();
        Snapshot {
            inventory: Some(inv.into()),
            bag_move_births: Some(births),
            bag_belt_cursor_empty: held.is_none(),
            cursor_item: held.map(|id| CursorItemView { id, label: format!("item {id}"), size: None, art: None, classic_art: None, ethereal: false, quantity: None }),
            bag_drop_birth: held.map(|id| BagBirth { player: 1, id, spawn: 1, cell: [0, 0] }.into()),
            ..Default::default()
        }
    }

    fn update(q: &mut Quick, previous: &Snapshot, next: &Snapshot, now: Instant) -> Option<Action> {
        q.accept_snapshot(previous, next, model::panel_context_change(previous, next));
        q.poll(next.cursor_item.as_ref().map(|c| c.id), next.inventory.as_deref(), now)
    }

    fn returned(snapshot: &Snapshot, id: u32, column: u8, row: u8) -> Action {
        Action::PlaceBagCursor(BagDrop::displayed(snapshot.bag_drop_birth.unwrap(), id, Location::Bag { column, row }).unwrap())
    }

    fn strings() -> HashMap<String, String> {
        [
            (EQUIP, "Shift + Left Click to Equip"),
            (UNEQUIP, "Shift + Left Click to Unequip"),
            (DROP, "Ctrl + Left Click to Drop"),
            (MOVE, "Ctrl + Left Click to Move"),
            (MOVE_INVENTORY, "%s to Move to Inventory"),
            (MOVE_CUBE, "%s to Move to Horadric Cube"),
            (CTRL_LEFT_CLICK, "Ctrl + Left Click"),
            (HOLD_SHIFT, "Hold Shift to Compare"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
    }

    /// Expected hint rows in display order.
    #[test]
    fn hint_rows_follow_the_retail_screenshots() {
        let s = strings();
        let rows = |h: Hints| h.lines(&s, &mut Vec::new());
        // 06: bag item, nothing of the type worn: Equip, Drop.
        assert_eq!(rows(Hints { equip: true, ctrl: Some(CtrlHint::Drop), ..Default::default() }), ["Shift + Left Click to Equip", "Ctrl + Left Click to Drop"]);
        // 05 / 08: an item of the type is worn: + Hold Shift to Compare, last.
        assert_eq!(
            rows(Hints { equip: true, ctrl: Some(CtrlHint::Drop), compare: true, ..Default::default() }),
            ["Shift + Left Click to Equip", "Ctrl + Left Click to Drop", "Hold Shift to Compare"]
        );
        // 03 / 04: unmet requirement: no Equip.
        assert_eq!(rows(Hints { ctrl: Some(CtrlHint::Drop), ..Default::default() }), ["Ctrl + Left Click to Drop"]);
        // 02: equipped item.
        assert_eq!(rows(Hints { unequip: true, ..Default::default() }), ["Shift + Left Click to Unequip"]);
        // 11: belt potion.
        assert_eq!(rows(Hints { unequip: true, ctrl: Some(CtrlHint::Drop), ..Default::default() }), ["Shift + Left Click to Unequip", "Ctrl + Left Click to Drop"]);
        // 13: stash open, bag item: Equip, Move.
        assert_eq!(rows(Hints { equip: true, ctrl: Some(CtrlHint::MoveToStash), ..Default::default() }), ["Shift + Left Click to Equip", "Ctrl + Left Click to Move"]);
        // 15: stash item with bag room.
        assert_eq!(
            rows(Hints { equip: true, ctrl: Some(CtrlHint::MoveToInventory), compare: true, ..Default::default() }),
            ["Shift + Left Click to Equip", "Ctrl + Left Click to Move to Inventory", "Hold Shift to Compare"]
        );
        // 14 / 16: the other side full: no Move row.
        assert_eq!(rows(Hints { equip: true, ..Default::default() }), ["Shift + Left Click to Equip"]);
        assert_eq!(rows(Hints { ctrl: Some(CtrlHint::MoveToCube), ..Default::default() }), ["Ctrl + Left Click to Move to Horadric Cube"]);
        // A missing key is left out and named, never invented.
        let mut missing = Vec::new();
        assert!(Hints { compare: true, ..Default::default() }.lines(&HashMap::new(), &mut missing).is_empty());
        assert_eq!(missing, ["item card hint: ui.json holdShift unresolved"]);
    }

    #[test]
    fn ctrl_rows_name_the_ctrl_quick_move() {
        let stash = |to| Action::MoveStashItem { opened: 1, request: StashMove { item_id: 1, from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }), to } };
        assert_eq!(ctrl_hint_of(Some(&stash(StashPlace::Stash { column: 0, row: 0 }))), Some(CtrlHint::MoveToStash));
        assert_eq!(ctrl_hint_of(Some(&stash(StashPlace::Inventory(Location::Bag { column: 0, row: 0 })))), Some(CtrlHint::MoveToInventory));
        let drop = Action::DropCarriedItem { item_id: 1, from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }), stash_opened: None };
        assert_eq!(ctrl_hint_of(Some(&drop)), Some(CtrlHint::Drop));
        let cube = |to| Action::MoveCubeItem(CubeMove { item_id: 1, from: CubePlace::Inventory(Location::Bag { column: 0, row: 0 }), to });
        assert_eq!(ctrl_hint_of(Some(&cube(CubePlace::Cube { column: 0, row: 0 }))), Some(CtrlHint::MoveToCube));
        assert_eq!(ctrl_hint_of(None), None, "no room: no Move row (14, 16)");
    }

    #[test]
    fn bag_cells_prefer_the_vacated_place_then_column_major() {
        let inv = InventoryView {
            size: [10, 4],
            items: vec![item(1, [2, 3], Location::Bag { column: 0, row: 0 }, "lea"), item(2, [1, 1], Location::Bag { column: 2, row: 0 }, "rin")],
        };
        assert_eq!(bag_cell_for(&inv, [1, 1], &[], None), Some([0, 3]), "column-major: x 0 first, then down");
        assert_eq!(bag_cell_for(&inv, [2, 3], &[1], Some([0, 0])), Some([0, 0]), "the vacated place");
        assert_eq!(bag_cell_for(&inv, [2, 3], &[], Some([0, 0])), Some([2, 1]), "x 2 row 1 is the first free column-major place");
        let full = InventoryView { size: [1, 1], items: vec![item(3, [1, 1], Location::Bag { column: 0, row: 0 }, "rin")] };
        assert_eq!(bag_cell_for(&full, [1, 1], &[], None), None);
    }

    #[test]
    fn shift_equip_refuses_explicitly_unidentified_gear_before_displacing_anything() {
        let mut tables = Tables::default();
        tables.insert_equip_body_locs_for_test("crs", vec![body_loc::RIGHT_ARM]);
        let worn = item(10, [2, 3], Location::Equipment(body_loc::RIGHT_ARM), "crs");
        let inv = InventoryView { size: [10, 4], items: vec![worn.clone()] };
        for (identified, allowed) in [(Some(true), true), (Some(false), false), (None, true)] {
            let mut sword = item(11, [2, 3], Location::Bag { column: 0, row: 0 }, "crs");
            sword.hover.identified = identified;
            let bag = frame(InventoryView { size: inv.size, items: vec![worn.clone(), sword.clone()] }, None);
            let stash = StashView { size: [10, 10], items: vec![sword.clone()], opened: 7, ..Default::default() };
            assert_eq!(shift_equip_from_bag(&sword, &bag, &tables, false).is_some(), allowed, "bag {identified:?}");
            assert_eq!(shift_equip_from_stash(&sword, &stash, &inv, &tables, false).is_some(), allowed, "stash {identified:?}");
        }
    }

    #[test]
    fn shift_equip_swaps_and_returns_the_displaced_item() {
        let mut tables = Tables::default();
        tables.insert_equip_body_locs_for_test("rin", vec![body_loc::RIGHT_RING, body_loc::LEFT_RING]);
        tables.insert_equip_body_locs_for_test("lea", vec![body_loc::TORSO]);
        let worn_ring = item(10, [1, 1], Location::Equipment(body_loc::RIGHT_RING), "rin");
        let bag_ring = item(11, [1, 1], Location::Bag { column: 4, row: 1 }, "rin");
        let armor = item(12, [2, 3], Location::Bag { column: 0, row: 0 }, "lea");
        let inv = InventoryView { size: [10, 4], items: vec![worn_ring.clone(), bag_ring.clone(), armor.clone()] };
        // One ring worn: the empty ring finger, nothing displaced.
        let before = frame(inv.clone(), None);
        let plan = shift_equip_from_bag(&bag_ring, &before, &tables, false).unwrap();
        let request = MoveRequest { item_id: 11, from: bag_ring.location, to: Location::Equipment(body_loc::LEFT_RING) };
        assert_eq!(plan.action, Action::MoveBagItem { request, birth: before.bag_move_births.as_ref().unwrap()[0], free_bag: false });
        assert_eq!(plan.follow, None);
        let now = Instant::now();
        let mut q = Quick::default();
        q.start(plan.follow, now);
        let left = item(11, [1, 1], Location::Equipment(body_loc::LEFT_RING), "rin");
        let equipped = frame(InventoryView { size: inv.size, items: vec![worn_ring.clone(), left, armor.clone()] }, None);
        assert_eq!(update(&mut q, &before, &equipped, now), None);
        assert!(q.follow.is_none(), "immediate next Shift click is available");
        let next = shift_equip_from_bag(&armor, &equipped, &tables, false).unwrap();
        assert!(matches!(next.action, Action::MoveBagItem { request: MoveRequest { item_id: 12, to: Location::Equipment(body_loc::TORSO), .. }, .. }));
        q.start(next.follow, now);
        assert_eq!(q.follow, None);
        for outcome in [&before, &equipped] {
            let unrelated = frame(outcome.inventory.as_deref().unwrap().clone(), Some(99));
            assert_eq!(update(&mut q, outcome, &unrelated, now), None);
        }
        // Both rings worn: the first ring location is replaced (HYPOTHESIS: compare card 1).
        let both = InventoryView { size: [10, 4], items: vec![worn_ring.clone(), item(13, [1, 1], Location::Equipment(body_loc::LEFT_RING), "rin"), bag_ring.clone()] };
        assert_eq!(equip_target(&bag_ring, &both, &tables), Some((body_loc::RIGHT_RING, Some(10))));
        // A weapon replaces the worn weapon even with a free hand.
        tables.insert_equip_body_locs_for_test("ssd", vec![body_loc::RIGHT_ARM, body_loc::LEFT_ARM]);
        let sword = item(14, [1, 3], Location::Equipment(body_loc::RIGHT_ARM), "ssd");
        let other = item(15, [1, 3], Location::Bag { column: 6, row: 0 }, "ssd");
        let hands = InventoryView { size: [10, 4], items: vec![sword, other.clone()] };
        assert_eq!(equip_target(&other, &hands, &tables), Some((body_loc::RIGHT_ARM, Some(14))));
        // Unmet requirement: nothing (03 / 04).
        assert_eq!(shift_equip_from_bag(&armor, &before, &tables, true), None);
        assert_eq!(equip_target(&armor, &inv, &tables), Some((body_loc::TORSO, None)));
        // The displaced item comes back to the vacated place once it is on the cursor.
        let both = frame(both, None);
        q.start(shift_equip_from_bag(&bag_ring, &both, &tables, false).unwrap().follow, now);
        let after = frame(InventoryView { size: inv.size, items: vec![
            item(11, [1, 1], Location::Equipment(body_loc::RIGHT_RING), "rin"),
            item(13, [1, 1], Location::Equipment(body_loc::LEFT_RING), "rin"),
        ] }, Some(10));
        assert_eq!(update(&mut q, &both, &after, now), Some(returned(&after, 10, 4, 1)));
        assert_eq!(update(&mut q, &after, &after, now), None);
    }

    fn armor_swap() -> (Snapshot, Follow, Snapshot) {
        let mut tables = Tables::default();
        tables.insert_equip_body_locs_for_test("lea", vec![body_loc::TORSO]);
        let torso = Location::Equipment(body_loc::TORSO);
        let incoming = item(11, [2, 3], Location::Bag { column: 0, row: 0 }, "lea");
        let worn = item(10, [2, 3], torso, "qui");
        let before = frame(InventoryView { size: [4, 3], items: vec![incoming.clone(), worn] }, None);
        let plan = shift_equip_from_bag(&incoming, &before, &tables, false).unwrap();
        // The preferred top left is free, but another item occupies the bottom right of the footprint.
        let blocker = item(12, [1, 1], Location::Bag { column: 1, row: 2 }, "rin");
        let done = frame(InventoryView { size: [4, 3], items: vec![ItemView { location: torso, ..incoming }, blocker] }, Some(10));
        (before, plan.follow.unwrap(), done)
    }

    #[test]
    fn shift_equip_waits_for_both_swap_replies_and_checks_the_whole_worn_footprint_once() {
        let (before, follow, done) = armor_swap();
        let now = Instant::now();
        let worn = before.inventory.as_ref().unwrap().items[1].clone();
        let equipped = done.inventory.as_ref().unwrap().items[0].clone();
        let lifted = frame(InventoryView { size: [4, 3], items: vec![worn.clone()] }, Some(11));
        let equipped_first = frame(InventoryView { size: [4, 3], items: vec![worn, equipped.clone()] }, None);
        let displaced_first = frame(InventoryView { size: [4, 3], items: vec![] }, Some(10));
        for intermediate in [&equipped_first, &displaced_first] {
            let mut q = Quick::default();
            q.start(Some(follow), now);
            assert_eq!(update(&mut q, &before, &lifted, now), None);
            assert_eq!(update(&mut q, &lifted, intermediate, now), None);
            assert_eq!(update(&mut q, intermediate, &done, now), Some(returned(&done, 10, 2, 0)));
            assert_eq!(update(&mut q, &done, &done, now), None);
        }
        let full = frame(InventoryView { size: [4, 3], items: vec![equipped, item(12, [2, 2], Location::Bag { column: 1, row: 0 }, "cap")] }, Some(10));
        let mut q = Quick::default();
        q.start(Some(follow), now);
        assert_eq!(update(&mut q, &before, &full, now), None);
        assert_eq!(q.follow, None, "no fit at confirmation leaves the cursor alone");
        assert_eq!(update(&mut q, &full, &done, now), None);
    }

    #[test]
    fn shift_equip_retires_on_refusal_replacement_context_change_or_timeout() {
        let (before, follow, done) = armor_swap();
        let now = Instant::now();
        let mut q = Quick::default();
        let worn = before.inventory.as_ref().unwrap().items[1].clone();
        let lifted = frame(InventoryView { size: [4, 3], items: vec![worn] }, Some(11));
        q.start(Some(follow), now);
        assert_eq!(update(&mut q, &before, &lifted, now), None);
        assert_eq!(update(&mut q, &lifted, &before, now), None, "refused and restored");
        assert_eq!(q.follow, None);
        let unrelated = frame(before.inventory.as_deref().unwrap().clone(), Some(99));
        assert_eq!(update(&mut q, &before, &unrelated, now), None);
        let mut changed_character = done.clone();
        changed_character.hud.character_name = "Other".into();
        let mut replaced = done.clone();
        replaced.cursor_item.as_mut().unwrap().size = Some([1, 1]);
        let mut wrong_slot = done.inventory.as_deref().unwrap().clone();
        wrong_slot.items[0].location = Location::Equipment(body_loc::HEAD);
        let mut replacement = before.inventory.as_deref().unwrap().clone();
        replacement.items[1].id = 33;
        let mut reused = before.clone();
        reused.bag_move_births = Some(vec![BagBirth { player: 1, id: 11, spawn: 2, cell: [0, 0] }].into());
        for invalid in [
            unrelated,
            frame(done.inventory.as_deref().unwrap().clone(), Some(99)),
            frame(before.inventory.as_deref().unwrap().clone(), Some(10)),
            frame(wrong_slot, Some(10)),
            frame(replacement, None),
            replaced,
            reused,
            changed_character,
            Snapshot { bag_belt_cursor_empty: false, ..before.clone() },
            Snapshot { bag_drop_birth: Some(BagBirth { player: 1, id: 11, spawn: 2, cell: [0, 0] }.into()), ..lifted.clone() },
            Snapshot { inventory: None, ..done.clone() },
            Snapshot { bag_drop_birth: None, ..done.clone() },
            Snapshot { weapon_set: Some(WeaponSet::Two), ..done.clone() },
            Snapshot { stash: Some(StashView { opened: 4, ..Default::default() }.into()), ..done.clone() },
        ] {
            q.start(Some(follow), now);
            assert_eq!(update(&mut q, &before, &invalid, now), None);
            assert_eq!(q.follow, None);
            assert_eq!(update(&mut q, &invalid, &done, now), None, "later matching IDs cannot revive a cancelled swap");
        }
        let displaced = frame(InventoryView { size: [4, 3], items: vec![] }, Some(10));
        q.start(Some(follow), now);
        assert_eq!(update(&mut q, &before, &displaced, now), None);
        let recycled = Snapshot { bag_drop_birth: Some(BagBirth { player: 1, id: 10, spawn: 2, cell: [0, 0] }.into()), ..done.clone() };
        assert_eq!(update(&mut q, &displaced, &recycled, now), None);
        assert_eq!(q.follow, None);
        q.start(Some(follow), now);
        assert_eq!(update(&mut q, &before, &done, now + FOLLOW_TIMEOUT + Duration::from_millis(1)), None);
        assert_eq!(q.follow, None);
        q.start(Some(follow), now);
        q.cancel_swap();
        assert_eq!(update(&mut q, &before, &done, now), None);
        // A confirmed cursor can be replaced before the next draw polls it.
        q.start(Some(follow), now);
        q.accept_snapshot(&before, &done, model::PanelContextChange::Unchanged);
        q.accept_snapshot(&done, &recycled, model::PanelContextChange::Unchanged);
        assert_eq!(q.poll(Some(10), recycled.inventory.as_deref(), now), None);
        assert_eq!(q.follow, None);
    }

    #[test]
    fn shift_equip_empty_hand_only_returns_a_confirmed_opposite_hand_displacement() {
        let mut tables = Tables::default();
        tables.insert_equip_body_locs_for_test("ssd", vec![body_loc::RIGHT_ARM]);
        let incoming = item(11, [1, 3], Location::Bag { column: 3, row: 0 }, "ssd");
        let opposite = item(10, [2, 3], Location::Equipment(body_loc::LEFT_ARM), "lrg");
        let before = frame(InventoryView { size: [4, 3], items: vec![incoming.clone(), opposite.clone()] }, None);
        let plan = shift_equip_from_bag(&incoming, &before, &tables, false).unwrap();
        let equipped = ItemView { location: Location::Equipment(body_loc::RIGHT_ARM), ..incoming };
        let compatible = frame(InventoryView { size: [4, 3], items: vec![equipped.clone(), opposite] }, None);
        let indirect = frame(InventoryView { size: [4, 3], items: vec![equipped] }, Some(10));
        let now = Instant::now();
        let mut q = Quick::default();
        q.start(plan.follow, now);
        assert_eq!(update(&mut q, &before, &compatible, now), None);
        assert_eq!(q.follow, None);
        assert_eq!(update(&mut q, &compatible, &indirect, now), None, "later manual pickup");
        q.start(plan.follow, now);
        assert_eq!(update(&mut q, &before, &indirect, now), Some(returned(&indirect, 10, 0, 0)));
    }

    #[test]
    fn stash_equip_unequips_first_and_belt_follow_ups_wait_for_the_cursor() {
        let mut tables = Tables::default();
        tables.insert_equip_body_locs_for_test("cap", vec![body_loc::HEAD]);
        let worn = item(20, [2, 2], Location::Equipment(body_loc::HEAD), "cap");
        let stashed = item(21, [2, 2], Location::Bag { column: 1, row: 1 }, "cap");
        let inv = InventoryView { size: [10, 4], items: vec![worn.clone()] };
        let stash = StashView { size: [10, 10], items: vec![stashed.clone()], opened: 7, ..Default::default() };
        let plan = shift_equip_from_stash(&stashed, &stash, &inv, &tables, false).unwrap();
        assert_eq!(plan.action, Action::MoveItem(MoveRequest { item_id: 20, from: worn.location, to: Location::Bag { column: 0, row: 0 } }));
        let follow = plan.follow.unwrap();
        assert_eq!(next_action(follow, None, &inv), None, "the head is still worn");
        let emptied = InventoryView { size: [10, 4], items: vec![item(20, [2, 2], Location::Bag { column: 0, row: 0 }, "cap")] };
        let before = Snapshot { stash: Some(stash.clone().into()), ..frame(inv.clone(), None) };
        let after = Snapshot { stash: before.stash.clone(), ..frame(emptied, None) };
        let mut quick = Quick::default();
        let now = Instant::now();
        quick.start(Some(follow), now);
        assert_eq!(update(&mut quick, &before, &after, now), Some(Action::MoveStashItem {
            opened: 7,
            request: StashMove { item_id: 21, from: StashPlace::Stash { column: 1, row: 1 }, to: StashPlace::Inventory(Location::Equipment(body_loc::HEAD)) },
        }));
        // With a full bag, place the worn cap in the first free stash cell in column-major order.
        let full_bag = InventoryView { size: [2, 2], items: vec![worn.clone(), item(50, [2, 2], Location::Bag { column: 0, row: 0 }, "rin")] };
        let plan = shift_equip_from_stash(&stashed, &stash, &full_bag, &tables, false).unwrap();
        assert_eq!(plan.action, Action::MoveStashItem {
            opened: 7,
            request: StashMove { item_id: 20, from: StashPlace::Inventory(worn.location), to: StashPlace::Stash { column: 0, row: 3 } },
        });
        assert!(matches!(plan.follow, Some(Follow::StashEquip(StashEquip {
            displaced: 20, destination: StashPlace::Stash { column: 0, row: 3 }, ..
        }))));
        // and nothing when the stash has no room either
        let packed = StashView { size: [3, 3], items: vec![stashed.clone(), item(51, [1, 3], Location::Bag { column: 0, row: 0 }, "rin")], opened: 7, ..Default::default() };
        assert_eq!(shift_equip_from_stash(&stashed, &packed, &full_bag, &tables, false), None);
        // Nothing worn: one stash move.
        let bare = InventoryView { size: [10, 4], items: vec![] };
        assert!(matches!(shift_equip_from_stash(&stashed, &stash, &bare, &tables, false), Some(ShiftPlan { action: Action::MoveStashItem { .. }, follow: None })));
        // Equipped item: unequip to the first free cell; a full bag: nothing.
        assert!(shift_unequip(&worn, &inv).is_some());
        let full = InventoryView { size: [1, 1], items: vec![worn.clone(), item(30, [1, 1], Location::Bag { column: 0, row: 0 }, "rin")] };
        assert_eq!(shift_unequip(&worn, &full), None);
        assert!(!belt_unequip_room(&full));
        // Belt potion: into the bag / onto the ground once it is on the cursor.
        assert_eq!(next_action(Follow::BeltToBag { item_id: 40 }, None, &bare), None);
        assert_eq!(next_action(Follow::BeltToBag { item_id: 40 }, Some(40), &bare), Some(Action::PlaceCursorItem { item_id: 40, to: Location::Bag { column: 0, row: 0 } }));
        assert_eq!(next_action(Follow::BeltDrop { item_id: 40 }, Some(40), &bare), Some(Action::DropCursorItem { item_id: 40 }));
        // A follow-up expires.
        let mut q = Quick::default();
        let t0 = Instant::now();
        q.start(Some(Follow::BeltDrop { item_id: 40 }), t0);
        assert_eq!(q.poll(None, Some(&bare), t0 + FOLLOW_TIMEOUT + Duration::from_millis(1)), None);
        assert_eq!(q.follow, None);
    }

    #[test]
    fn stash_equip_helmet_retires_after_coalesced_restore() {
        let mut tables = Tables::default();
        tables.insert_equip_body_locs_for_test("cap", vec![body_loc::HEAD]);
        let worn = item(20, [2, 2], Location::Equipment(body_loc::HEAD), "cap");
        let stashed = item(21, [2, 2], Location::Bag { column: 0, row: 0 }, "cap");
        let full_bag = InventoryView { size: [2, 2], items: vec![worn.clone(), item(50, [2, 2], Location::Bag { column: 0, row: 0 }, "rin")] };
        let stash = StashView { size: [4, 4], items: vec![stashed.clone()], opened: 7, ..Default::default() };
        let plan = shift_equip_from_stash(&stashed, &stash, &full_bag, &tables, false).unwrap();
        let mut before = Snapshot { stash: Some(stash.clone().into()), ..frame(full_bag.clone(), None) };
        before.equip_arrivals[usize::from(body_loc::HEAD - 1)] = Some((20, 1));
        let mut restored = before.clone();
        restored.equip_arrivals[usize::from(body_loc::HEAD - 1)] = Some((20, 2));

        let mut quick = Quick::default();
        let now = Instant::now();
        quick.start(plan.follow, now);
        // Unchanged arrival while waiting for Unequip keeps the follow-up alive.
        assert_eq!(update(&mut quick, &before, &before, now), None);
        assert!(quick.follow.is_some());
        // Coalesced restore bumps the Head slot arrival and immediately retires the follow-up so Shift retry works.
        assert_eq!(update(&mut quick, &before, &restored, now), None);
        assert!(quick.follow.is_none());
    }
}
