//! classes UI3: the one item request sequencer. Inventory panel requests go out as 1.14d item commands, one
//! at a time, and each next command is sent only after the server answered the previous one.
//!
//! Who does what (one planner, one encoder, one sender):
//! - `crate::live_items::LiveItems::plan_move` checks a panel [`MoveRequest`] against the published item state
//!   (stale source, ownership, cursor, catalog footprint, bag bounds, overlap, slot) and returns the ordered
//!   `ItemCommand` steps. This module does not plan moves and keeps no item view.
//! - `d2_gs::item_commands` is the only wire encoder (`ItemCommand::encode` / `write`, used by root's
//!   `Session::send_item`). Its `ItemInteraction` guard holds only the confirmation state (cursor, owned items,
//!   body locations, the one pending command, the deadline) needed to accept a server answer as the
//!   confirmation of a command.
//! - This module sequences: it hands root one command to send, waits for its confirmation, refusal (0x5A
//!   `CANTDOTHAT`), timeout or send error, then gives the next command or ends the request. It never sends a
//!   command twice and never sends while a command is pending.
//!
//! Plans LiveItems returns:
//! - bag or body location -> bag cell: pick up (0x19 / 0x1C), then place (0x18);
//! - -> bag footprint over exactly one other bag item: pick up, then swap (0x1F); that item ends on the server's
//!   cursor (no third command: the next panel click places it as the server cursor item);
//! - -> empty body location: pick up, then equip (0x1A);
//! - -> occupied body location: pick up, then swap (0x1D). The old item stays on the server's cursor
//!   until the next panel click places it.
//!
//! Placing the server cursor item (window `Action::PlaceCursorItem`, a panel click while the server holds it):
//! `LiveItems::plan_place_cursor` checks the recorded id against the local player's cursor item, the footprint and
//! the body location and returns one command (0x18 bag cell, 0x1F bag footprint over exactly one own item, 0x1A empty
//! body location, 0x1D occupied body location);
//! the equip gate applies to 0x1A / 0x1D as for moves. One step ([`Stage::Place`]): a refused or timed-out place leaves
//! the item on the cursor (no restore), and the cue comes from the server's answer.
//!
//! The ground (window `Action::DropCursorItem` / `Action::PickUpGroundItem`; [`InventoryActions::on_drop_cursor`],
//! [`InventoryActions::on_ground_pickup`], [`plan_drop_cursor`], [`plan_ground_pickup`]), one command each, no restore:
//! - Drop: 0x17 for the local player's cursor item (the recorded id must be it). The server ignores a drop with no
//!   or another cursor item and refuses one from a busy player who is trading with another player. This client opens
//!   no player trade, so that case cannot arise;
//!   a future trade owner must gate the drop. [`Stage::Place`]: a refused or timed-out drop leaves the item on the
//!   cursor, and the cue comes from the server's ground answer.
//! - Pick up: 0x16 (unit type 4) for an item the live items show on the ground (`Place::Ground`, `Holder::World`), only
//!   with an empty server cursor. The server silently ignores items off the ground or farther than 50 units
//!   away. Beyond distance 4 or across a collision it walks the player closer first, so the guard allows
//!   extra time. Skip busy players and occupied cursors. `to_cursor` requests the cursor. Otherwise the
//!   server equips, belts or stores the item, leaving it on the ground if there is no room. See [`Stage::PickUp`].
//! - The distance is not checked here (the server's refusal is silent). Gold, a scroll that joins a tome and an
//!   auto-stack end without a container answer (timeout): UNRESOLVED in the guard's confirmations.
//! - A locally carried panel item (window `Action::DropCarriedItem`, the inventory or stash panel's selection and a
//!   world left press; [`InventoryActions::on_drop_item`], [`plan_drop_item`]): pick up (0x19 bag or stash cell,
//!   0x1C body location), then 0x17. The item must be the character's, still where the window saw it, with an empty
//!   server cursor; a stash cell needs the stash window state of the stash moves below. The pick-up is
//!   [`Stage::PickUp`] and the drop [`Stage::Put`], so a refused or timed-out drop sends the one restore (the item back
//!   where it was). The drop is the same 0x17 as above (no other server rule applies to it).
//! - Input: a world left press while the server holds a cursor item drops it (window note). A free press with nothing
//!   held on a ground item the world renderer drew this frame asks for the pick-up (`crate::ground_pick`, window
//!   `world_pickup`). The window names the item's id and `LiveItem::spawn`,
//!   and [`plan_ground_pickup`] refuses a later spawn of the id (`GroundRejected::Reused`). `to_cursor` = the inventory
//!   panel is open: HYPOTHESIS (`ground_pick` note); the public controls page only says "Click on the name (or the
//!   item itself) to pick it up" (classic.battle.net/diablo2exp/basics/controls.shtml).
//!
//! Personal stash moves (stash panel `StashEvent::Move`, [`InventoryActions::on_stash_move`], [`plan_stash_move`]):
//! - stash cell, bag cell or body location -> stash cell: pick up (0x19 / 0x1C), then place on page 4 (0x18);
//! - stash cell -> bag cell: pick up, then place on page 0; stash cell -> empty body location: pick up, then equip.
//! - Only while the stash is confirmed open (0x77 16, `set_open_page(Stash)`) AND the player is known to be in town
//!   (`set_in_town(true)`); an unknown town keeps every stash move local.
//! - The target footprint must lie inside the server's stash grid (host: `stash_panel::server_grid`, 1.14d 6 x 4 /
//!   6 x 8) and overlap no other own stash item; a stash item without a known size blocks every stash target. The
//!   item must be the character's, at the request's `from`, with an empty server cursor and no request outstanding.
//! - A locally selected item needs a free stash footprint or an empty body location.
//! - The server cursor item into the stash (window `Action::PlaceCursorInStash`, a stash cell click while the server
//!   holds it; [`InventoryActions::on_stash_cursor_place`], [`plan_stash_cursor_place`]): one 0x18 on page 4 for a
//!   free footprint, or one 0x1F for exactly one overlapping stash item. Both require the confirmed open stash,
//!   known town, a matching local cursor item and known footprints. The classic server uses the stored item's page
//!   for 0x1F.
//!   For a swap, both 0x9C updates confirm the request and the displaced item becomes the cursor item. These are
//!   single-step requests ([`Stage::Place`]). A refusal or timeout sends no restore.
//! - The server refuses a place (0x18) on page 4 outside town, on a page other than 0 while the player is not busy,
//!   and on an occupied or out-of-grid cell, and a pick-up (0x19) from page 1; otherwise the inventory rules decide
//!   silently. So every place is checked before the pick-up is sent.
//!
//! When a step after the pick-up fails and the confirmed cursor holds an item, one restore is sent: the moved
//! item back to its original place, or for any other item (the displaced item of a swap) the first free bag cell
//! `LiveItems::return_cursor` names. If there is none, or the restore fails too, the item stays on the cursor
//! ([`InventoryActions::cursor`]) and [`InventoryActions::return_cursor`] can retry later.
//!
//! `d2_gs::item_commands` defines the 1.14d commands, sizes, checks and confirmations.
//!
//! Sound cues ([`Step::cue`]) come only from the server's answers to this client's own requests. The item packets
//! that fill the inventory at join (and any other unrequested item packet) update the state but raise no cue.
//!
//! Equip requirements ([`ItemRules::equip_check`], the `equip` gate of [`InventoryActions::on_action`]): a move whose
//! plan equips (0x1A) or swaps into a body location (0x1D) is started only when every equipped item's requirements
//! are known from the installed tables and met by the published stats, so nothing is picked up that could not be
//! put on. The server refuses an equip (0x1A) whose item fails its requirements after the body location fit. A body
//! location that does not fit is refused silently, and a swap (0x1D) stays silent on failed requirements too.
//!
//! Not checked here, so the server answers them (silently):
//! - Body location fit and two-handed use with an occupied opposite hand.
//! - The Expansion switch slots (body locations 11 and 12) are outside the server's 1..10 range for these commands;
//!   LiveItems refuses them.

use std::collections::{HashMap, HashSet, VecDeque};

use d2r_assets::item_catalog::{ARMOR, CatalogFiles, MISC, WEAPONS};
use d2r_ui::belt_panel::BeltTable;
use d2r_ui::stash_panel::{StashMove, StashPlace};
use d2_gs::belt_commands::ItemFacts;
use d2_items::items::{ItemFlags, ItemQuality};

use d2_gs::cube_commands::UPDATEUI_OPENCUBE;
use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::ui_commands::ServerUiPacket;
use d2_gs::item_commands::{
    BodyLoc, Completion, Cursor, GridCell, ItemCommand, ItemEvent, ItemGuid, ItemInteraction, Outcome, Refusal, SoundCue,
    StoragePage,
};

use crate::live_items::{Holder, LiveItem, LiveItems, MoveRejected, PANEL_BODY_LOCS, Place, UseRejected};
use crate::presentation::{Action, Location, MoveRequest};

mod bag_drop;
mod bag_pickup;
mod equipment_click;
pub use equipment_click::EquipmentClick;
pub use equipment_click::EquipmentFrame;
mod stash_click;
pub use stash_click::StashClick;
pub use bag_drop::BagDrop;
pub use bag_drop::{BagDropPress, CursorBirth, Release as BagDropRelease};
pub use bag_pickup::BagBirth;
use bag_pickup::{Pickup, Receipt};

/// What was asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    Move(MoveRequest),
    PickBagForBelt { birth: BagBirth, slot: u8 },
    /// Use a bag item (potion, scroll, book) at the player's position.
    Use { item_id: u32 },
    /// Put the item left on the cursor into a free bag cell.
    ReturnCursor { item_id: u32 },
    /// Place the server cursor item at a clicked panel location (0x18 / 0x1A / 0x1D).
    PlaceCursor { item_id: u32, to: Location },
    /// Place the server cursor item at a clicked stash cell (0x18 page 4).
    PlaceCursorInStash { item_id: u32, column: u8, row: u8 },
    /// Drop the server cursor item on the ground (0x17).
    DropCursor { item_id: u32 },
    /// Pick up a ground item (0x16), onto the cursor or into storage.
    PickUpGround { item_id: u32, to_cursor: bool },
    /// Drop a locally carried panel item: pick it up from `from` (0x19 / 0x1C), then drop it (0x17).
    DropItem { item_id: u32, from: StashPlace },
    /// A stash panel move to, from or within stash page 4.
    Stash(StashMove),
    PickStash { item_id: u32 },
    /// Immediate 0x19 pickup of a bag item while the stash is open.
    PickBag { birth: BagBirth },
    /// Immediate 0x1C pickup of an equipped item onto the server cursor.
    PickEquipment { item_id: u32, body_loc: u8 },
    /// ui: a cube panel move to, from or within cube page 3 (`crate::cube_actions::plan_cube_move`).
    Cube(d2r_ui::horadric_cube_panel::CubeMove),
    /// ui: place the server cursor item at a clicked cube cell (0x18 page 3 or 0x1F; `crate::cube_actions`).
    PlaceCursorInCube { item_id: u32, column: u8, row: u8 },
    /// A move into, out of or inside our trade grid (page 2; `crate::trade_actions`).
    Trade(crate::trade_actions::TradeItemMove),
}

/// Why a request was not started. Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejected {
    /// Another command is still waiting for its answer.
    Busy,
    /// LiveItems has no plan for the move.
    Plan(MoveRejected),
    /// LiveItems refuses the use (unknown, not in the bag, `useable` 0 or unknown).
    Use(UseRejected),
    /// No confirmed player position for a use (the server checks the point within 50).
    NoPosition,
    /// The guard's confirmed state does not allow the first command (see `Refusal`).
    Refused(Refusal),
    /// LiveItems names no free bag cell for the cursor item, or the cursor is empty.
    NoFreeCell,
    /// The plan equips an item whose requirements are not known or not met (nothing was picked up).
    Equip { item_id: u32, why: EquipRefusal },
    /// No plan for the stash move.
    Stash(StashMoveRejected),
    /// No drop or ground pick-up plan.
    Ground(GroundRejected),
    /// ui: no plan for the cube move or cube cursor place (`crate::cube_actions::CubeMoveRejected`).
    Cube(crate::cube_actions::CubeMoveRejected),
    /// No plan for the trade grid move (`crate::trade_actions::TradeMoveRejected`).
    Trade(crate::trade_actions::TradeMoveRejected),
}

/// Why the cursor item is not dropped or a ground item is not picked up. Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroundRejected {
    UnknownItem,
    /// Another player's item.
    NotTheCharacters,
    /// The server cursor holds another item (the window acted on an old snapshot).
    Stale,
    /// The server cursor is empty; this item is elsewhere.
    NotOnCursor,
    /// The item is not on the ground in the published state.
    NotOnGround,
    /// The server cursor holds this item (the server picks nothing up then).
    CursorBusy(u32),
    /// The carried item is no longer where the window saw it.
    Moved,
    /// The id names a later item than the window picked (a reused server id: `LiveItem::spawn` differs).
    Reused,
}

/// Why a stash move has no plan. Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StashMoveRejected {
    /// The stash is not confirmed open, or the player is not known to be in town (unknown = closed).
    StashClosed,
    /// Neither end is the stash (inventory moves are `Action::MoveItem`).
    NotAStashMove,
    UnknownItem,
    NotTheCharacters,
    /// The published place differs from the request's `from` (the panel acted on an old snapshot).
    Stale,
    /// The server cursor holds this item; it must be placed first.
    CursorBusy(u32),
    SameLocation,
    /// No catalog size for the moved item.
    UnknownSize,
    /// This own stash item has no known size, so no stash footprint can be checked against it.
    BlockerSizeUnknown(u32),
    /// The footprint leaves the server's stash grid.
    OutOfGrid,
    /// The footprint overlaps this own stash item.
    Overlaps(u32),
    /// The bag target, by `LiveItems`' bag check.
    Bag(MoveRejected),
    NoSuchSlot(u8),
    /// The body location holds this item (no swap through the stash).
    SlotOccupied(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// The first command of a move (pick up).
    PickUp,
    /// A later planned command of a move (place, equip, swap, the displaced item's place).
    Put,
    /// The one restore after a failed `Put`.
    Restore,
    Use,
    ReturnCursor,
    /// The one command of a [`Request::PlaceCursor`], [`Request::PlaceCursorInStash`] or [`Request::DropCursor`] (no
    /// restore: the item stays on the cursor on failure).
    Place,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    /// The guard refused the next command (the confirmed state changed under the request).
    Refused(Refusal),
    /// 0x5A `CANTDOTHAT`.
    CantDoThat,
    /// No answer within the timeout.
    TimedOut,
    /// `Session::send_item` failed; that command did not reach the server.
    SendError,
    /// 0x7C ended the use without using the item (the item spell failed or the tome is empty).
    NotUsed,
    /// An explicit owner change interrupted the use of this item.
    OwnershipLost,
    /// The confirmed Bank context ended before a follow-up could be sent.
    StashContextEnded,
    /// A planned free bag placement no longer matches the current cursor and grid.
    BagDestinationChanged,
    /// The chest equip stayed local after the bag lift.
    EquipRequirements(EquipRefusal),
}

/// How a request ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    Done,
    /// `command` (at `stage`) failed. `cursor` is the confirmed cursor afterwards (an item may be on it).
    Failed { stage: Stage, command: ItemCommand, failure: Failure, cursor: Cursor },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    pub request: Request,
    pub ended: Ended,
}

/// What root does after each call:
/// - write `send` with `Session::send_item` right away (on `Err`, call [`InventoryActions::send_failed`]);
/// - hand `cue` to audio;
/// - show `report`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct Step {
    pub send: Option<ItemCommand>,
    pub cue: Option<SoundCue>,
    pub report: Option<Report>,
}

#[derive(Clone, Debug)]
struct Plan {
    scroll: Option<ScrollUse>,
    torso: Option<TorsoContinuation>,
    bag_pickup: Option<Pickup>,
    bag_drop: Option<bag_drop::Pending>,
    stash_click: Option<stash_click::Pending>,
    stash_equipment_spawn: Option<u32>,
    request: Request,
    stage: Stage,
    /// The command waiting for its answer.
    current: ItemCommand,
    /// Planned commands still to send.
    rest: VecDeque<ItemCommand>,
    restored: bool,
    stash_context_ended: bool,
}

#[derive(Clone, Copy, Debug)]
enum TorsoContinuation {
    Lifting(BagBirth),
    Checking { birth: BagBirth, deadline: u64 },
}

// A stored Town Portal scroll can receive 0x7C before its owned removal.
// Keep the original guard and deadline. Never infer consumption from 0x7C.
#[derive(Clone, Copy, Debug)]
struct ScrollUse {
    birth: BagBirth,
    revision: u64,
}

impl ScrollUse {
    fn read(items: &LiveItems, id: u32) -> Option<Self> {
        let item = items.get(id)?;
        if item.code.as_ref()?.as_str() != "tsc" || !items.is_local(item) {
            return None;
        }
        let birth = BagBirth::read(items.player_id()?, item)?;
        Some(Self { birth, revision: items.revision() })
    }

    fn removed(self, items: &LiveItems) -> bool {
        items.player_id() == Some(self.birth.player)
            && items.get(self.birth.id).is_none() && items.cursor().is_none()
            && self.revision.checked_add(1) == Some(items.revision())
    }

    fn receipt(self, packet: &d2_items::items::ItemPacket) -> bool {
        use d2_items::items::{InvPage, ItemAction, ItemBase, ItemLocation, ITEM_OWNED};
        packet.opcode == ITEM_OWNED && packet.action == ItemAction::RemoveFromContainer
            && packet.item_id == self.birth.id
            && packet.owner.is_some_and(|o| o.unit_type == 0 && o.unit_id == self.birth.player)
            && matches!(packet.item.location, Some(ItemLocation::Stored {
                x, y, page: Some(InvPage::Inventory), ..
            }) if [x, y] == self.birth.cell)
            && matches!(&packet.item.base, Some(ItemBase::Code(code)) if code.0 == *b"tsc ")
    }
}

/// One per game session.
#[derive(Clone, Debug, Default)]
pub struct InventoryActions {
    guard: ItemInteraction,
    plan: Option<Plan>,
    /// Mirrors of the guard's window state for the stash planner (both false until the host confirms them).
    in_town: bool,
    stash_open: bool,
    stash_generation: Option<u32>,
    // Persist across coalesced snapshots. The same move can be refused repeatedly.
    stash_unequip_refusal: Option<(u64, u32, StashMove)>,
    /// ui: the guard's open page is the cube (the server's 0x77 21, `crate::cube_actions::open_page`).
    cube_open: bool,
    open_page: Option<StoragePage>,
    stash_cube_open: bool,
    /// Item id of a pending gold pickup
    /// (base code `gld`, read at send time). Its 0x0A removal waits [`GOLD_UPDATE_GRACE_MS`] for the gold update.
    gold_pickup: Option<u32>,
}

/// After a gold pile's 0x0A removal, allow up to 20 game frames (800 ms at 25 Hz) plus network delay
/// for the carried-gold update. In 1.14d a gain of 1..=0xFE can arrive as 0x19, larger gains as stat 14
/// in 0x1D..=0x1F. The ordinary 500 ms removal grace can expire too early.
pub const GOLD_UPDATE_GRACE_MS: u64 = 2_000;

/// Rejoin the belt lane only after this inventory request confirmed its owned cursor.
pub fn belt_after_pickup(
    report: Report, player: Option<u32>, cursor: Cursor, items: &LiveItems,
) -> Option<d2_gs::belt_commands::BeltInput> {
    let (Ended::Done, Request::PickBagForBelt { birth, slot }) = (report.ended, report.request)
        else { return None };
    if player != Some(birth.player)
        || CursorBirth::capture(birth.player, cursor, items) != Some(birth.into())
    {
        return None;
    }
    Some(d2_gs::belt_commands::BeltInput::LeftClick { slot, shown: None })
}

/// 0x1A into an empty hand -> 0x1B when the opposite hand holds another local item that `hands` refuses beside it
/// ([`InventoryActions::on_action_with_hands`]).
/// The hand rule over planned steps ([`replace_opposite_hand`]). After a 0x1E the server has bagged the opposite hand
/// item at a free cell of its own choosing, so a planned follow-up placement of the displaced item could land on it (a
/// failed 0x18 aborts the client): the plan ends there and the displaced item stays on the cursor.
fn hand_rule_steps(steps: Vec<ItemCommand>, items: &LiveItems, hands: &dyn Fn(u32, u32) -> Option<bool>) -> Vec<ItemCommand> {
    let mut out = Vec::with_capacity(steps.len());
    for command in steps {
        let command = replace_opposite_hand(command, items, hands);
        let both = matches!(command, ItemCommand::SwapCursorWithBothHands { .. });
        out.push(command);
        if both {
            break;
        }
    }
    out
}

/// Choose a replacement command when the cursor item conflicts with the opposite hand.
/// - Empty target: 0x1B moves the opposite item to the cursor.
/// - Occupied target with bag space: 0x1E stores the opposite item (0x9D auto-unequip), moves the
///   target to the cursor and equips the cursor item.
/// Keep the ordinary command if compatibility or the required footprint is unknown.
fn replace_opposite_hand(command: ItemCommand, items: &LiveItems, hands: &dyn Fn(u32, u32) -> Option<bool>) -> ItemCommand {
    let (ItemCommand::EquipCursorItem { item, loc } | ItemCommand::SwapCursorWithBody { item, loc }) = command else { return command };
    let other = match loc {
        BodyLoc::RightArm => BodyLoc::LeftArm,
        BodyLoc::LeftArm => BodyLoc::RightArm,
        _ => return command,
    };
    let Some(held) = items.occupant_of(Location::Equipment(other as u8)).filter(|held| *held != item.0) else { return command };
    if hands(item.0, held) != Some(false) {
        return command;
    }
    match command {
        ItemCommand::EquipCursorItem { .. } => ItemCommand::EquipReplacingOppositeHand { item, loc },
        _ if items.occupant_of(Location::Equipment(loc as u8)) != Some(held) && items.bag_has_room_for(held, item.0) == Some(true) => {
            ItemCommand::SwapCursorWithBothHands { item, loc }
        }
        _ => command,
    }
}

fn put_at(item: ItemGuid, at: Location) -> Option<ItemCommand> {
    Some(match at {
        Location::Bag { column, row } => ItemCommand::PlaceCursorItem {
            item,
            cell: GridCell { x: column.into(), y: row.into() },
            page: StoragePage::Inventory,
        },
        Location::Equipment(id) => ItemCommand::EquipCursorItem { item, loc: BodyLoc::from_raw(id.into())? },
    })
}

fn cursor_item(c: &ItemCommand) -> Option<ItemGuid> {
    match *c {
        ItemCommand::PlaceCursorItem { item, .. } | ItemCommand::EquipCursorItem { item, .. } | ItemCommand::DropCursorItem { item } => {
            Some(item)
        }
        _ => None,
    }
}

fn stash_place(item: ItemGuid, column: u8, row: u8) -> ItemCommand {
    ItemCommand::PlaceCursorItem { item, cell: GridCell { x: column.into(), y: row.into() }, page: StoragePage::Stash }
}

/// Plans a stash panel move (module note): the ordered commands, or why there are none. The stash window state is
/// checked by [`InventoryActions::on_stash_move`]; `grid` is the server's stash grid.
pub fn plan_stash_move(items: &LiveItems, request: StashMove, grid: [u8; 2]) -> Result<Vec<ItemCommand>, StashMoveRejected> {
    use StashMoveRejected as R;
    let in_stash = |p: StashPlace| matches!(p, StashPlace::Stash { .. });
    if !in_stash(request.from) && !in_stash(request.to) {
        return Err(R::NotAStashMove);
    }
    let item = items.get(request.item_id).ok_or(R::UnknownItem)?;
    if !items.is_local(item) {
        return Err(R::NotTheCharacters);
    }
    let now = match item.place {
        Place::Stash { x, y } => Some(StashPlace::Stash { column: x, row: y }),
        _ => items.panel_location(item).map(StashPlace::Inventory),
    };
    if now != Some(request.from) {
        return Err(R::Stale);
    }
    if let Some(cursor) = items.cursor() {
        return Err(R::CursorBusy(cursor.id));
    }
    if request.from == request.to {
        return Err(R::SameLocation);
    }
    let (id, guid) = (request.item_id, ItemGuid(request.item_id));
    let slot = |b: u8| PANEL_BODY_LOCS.contains(&b).then(|| BodyLoc::from_raw(b.into())).flatten().ok_or(R::NoSuchSlot(b));
    let pick = match request.from {
        StashPlace::Stash { .. } | StashPlace::Inventory(Location::Bag { .. }) => ItemCommand::PickUpStoredItem { item: guid },
        StashPlace::Inventory(Location::Equipment(b)) => ItemCommand::UnequipToCursor { loc: slot(b)? },
    };
    let put = match request.to {
        StashPlace::Stash { column, row } => {
            let size = items.size_of(item).ok_or(R::UnknownSize)?;
            check_stash_fit(items, size, column, row, grid, &[id])?;
            stash_place(guid, column, row)
        }
        StashPlace::Inventory(Location::Bag { column, row }) => {
            let size = items.size_of(item).ok_or(R::UnknownSize)?;
            items.check_bag_fit(size, column, row, &[id]).map_err(R::Bag)?;
            ItemCommand::PlaceCursorItem { item: guid, cell: GridCell { x: column.into(), y: row.into() }, page: StoragePage::Inventory }
        }
        StashPlace::Inventory(Location::Equipment(b)) => {
            let loc = slot(b)?;
            if let Some(other) = items.items().find(|i| i.id != id && items.panel_location(i) == Some(Location::Equipment(b))) {
                return Err(R::SlotOccupied(other.id));
            }
            ItemCommand::EquipCursorItem { item: guid, loc }
        }
    };
    Ok(vec![pick, put])
}

/// Plans placing the server cursor item at a stash cell with 0x18, or swapping with one stash item with 0x1F.
/// [`InventoryActions::on_stash_cursor_place`] checks the stash window state. `grid` is the server's stash grid.
pub fn plan_stash_cursor_place(items: &LiveItems, item_id: u32, column: u8, row: u8, grid: [u8; 2]) -> Result<ItemCommand, StashMoveRejected> {
    use StashMoveRejected as R;
    let Some(cursor) = items.cursor() else {
        return Err(match items.get(item_id) {
            Some(item) if !items.is_local(item) => R::NotTheCharacters,
            _ => R::UnknownItem,
        });
    };
    if cursor.id != item_id {
        return Err(R::Stale);
    }
    // A failed page 4 place aborts the client (module note): the footprint must be known and free, or cover exactly
    // one own stash item (0x1F; every own stash footprint is known once the fit check passes its blockers).
    let size = items.size_of(cursor).ok_or(R::UnknownSize)?;
    match check_stash_fit(items, size, column, row, grid, &[item_id]) {
        Ok(()) => Ok(stash_place(ItemGuid(item_id), column, row)),
        // Prove the footprint fits once the displaced item is removed, including any items omitted by the view.
        Err(R::Overlaps(stored)) if check_stash_fit(items, size, column, row, grid, &[item_id, stored]).is_ok() => {
            let cell = GridCell { x: column.into(), y: row.into() };
            Ok(ItemCommand::SwapCursorWithStored { cursor: ItemGuid(item_id), stored: ItemGuid(stored), cell })
        }
        Err(why) => Err(why),
    }
}

/// Plans dropping the server cursor item `item_id` on the ground (module note): one 0x17, or why there is none.
pub fn plan_drop_cursor(items: &LiveItems, item_id: u32) -> Result<ItemCommand, GroundRejected> {
    use GroundRejected as R;
    let Some(cursor) = items.cursor() else {
        return Err(match items.get(item_id) {
            None => R::UnknownItem,
            Some(item) if !items.is_local(item) && item.holder != Holder::World => R::NotTheCharacters,
            Some(_) => R::NotOnCursor,
        });
    };
    if cursor.id != item_id {
        return Err(R::Stale);
    }
    Ok(ItemCommand::DropCursorItem { item: ItemGuid(item_id) })
}

/// Plans dropping the locally carried panel item `item_id` from `from` (module note): pick up, then 0x17, or why
/// there is none. The stash window state is checked by [`InventoryActions::on_drop_item`].
pub fn plan_drop_item(items: &LiveItems, item_id: u32, from: StashPlace) -> Result<Vec<ItemCommand>, GroundRejected> {
    use GroundRejected as R;
    if let Some(cursor) = items.cursor() {
        return Err(R::CursorBusy(cursor.id));
    }
    let item = items.get(item_id).ok_or(R::UnknownItem)?;
    if !items.is_local(item) {
        return Err(R::NotTheCharacters);
    }
    let now = match item.place {
        Place::Stash { x, y } => Some(StashPlace::Stash { column: x, row: y }),
        _ => items.panel_location(item).map(StashPlace::Inventory),
    };
    if now != Some(from) {
        return Err(R::Moved);
    }
    let guid = ItemGuid(item_id);
    let pick = match from {
        StashPlace::Stash { .. } | StashPlace::Inventory(Location::Bag { .. }) => ItemCommand::PickUpStoredItem { item: guid },
        // `panel_location` names only the panel's body locations (1..10).
        StashPlace::Inventory(Location::Equipment(b)) => ItemCommand::UnequipToCursor { loc: BodyLoc::from_raw(b.into()).ok_or(R::Moved)? },
    };
    Ok(vec![pick, ItemCommand::DropCursorItem { item: guid }])
}

/// Plans picking up the ground item `item_id` of `spawn` (module note; `crate::ground_pick`, the key the window
/// picked): one 0x16, onto the cursor or into storage, or why there is none.
pub fn plan_ground_pickup(items: &LiveItems, item_id: u32, spawn: u32, to_cursor: bool) -> Result<ItemCommand, GroundRejected> {
    use GroundRejected as R;
    if let Some(cursor) = items.cursor() {
        return Err(R::CursorBusy(cursor.id));
    }
    let item = items.get(item_id).ok_or(R::UnknownItem)?;
    if item.spawn != spawn {
        return Err(R::Reused);
    }
    if !(matches!(item.place, Place::Ground { .. }) && item.holder == Holder::World) {
        return Err(R::NotOnGround);
    }
    Ok(ItemCommand::PickUpFromGround { item: ItemGuid(item_id), to_cursor })
}

/// Requires the target to be in bounds and clear of every non-ignored own stash item with a known footprint.
/// An item with an unknown footprint blocks the target.
fn check_stash_fit(items: &LiveItems, size: [u8; 2], x: u8, y: u8, grid: [u8; 2], ignore: &[u32]) -> Result<(), StashMoveRejected> {
    let (right, bottom) = (u16::from(x) + u16::from(size[0]), u16::from(y) + u16::from(size[1]));
    if right > u16::from(grid[0]) || bottom > u16::from(grid[1]) {
        return Err(StashMoveRejected::OutOfGrid);
    }
    let mut stashed: Vec<&LiveItem> = items.items().filter(|i| !ignore.contains(&i.id) && items.is_local(i) && matches!(i.place, Place::Stash { .. })).collect();
    stashed.sort_unstable_by_key(|i| i.id);
    for other in stashed {
        let Place::Stash { x: column, y: row } = other.place else { continue };
        let s = items.size_of(other).ok_or(StashMoveRejected::BlockerSizeUnknown(other.id))?;
        let overlap_x = u16::from(x) < u16::from(column) + u16::from(s[0]) && u16::from(column) < right;
        let overlap_y = u16::from(y) < u16::from(row) + u16::from(s[1]) && u16::from(row) < bottom;
        if overlap_x && overlap_y {
            return Err(StashMoveRejected::Overlaps(other.id));
        }
    }
    Ok(())
}

/// Shorten in-range ground pickup timeout to `CONFIRM_TIMEOUT_MS`
/// (2 s, since `approach` already walked into range), cap orphaned 0x0A ground removals to 500 ms, and confirm
/// carried-gold pickups via 0x19 / STAT_GOLD 14. `D2R_GROUND_PICKUP_LOCK_FIX=0` restores the previous 10 s wait.
pub fn ground_pickup_lock_fix_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GROUND_PICKUP_LOCK_FIX").map_or(true, |v| v.trim() != "0"))
}

/// Send 0x19 immediately when lifting a bag item while the stash is open,
/// chain fast-click follow-ups onto the in-flight 0x19 plan, and cut the play-loop socket read timeout to 10 ms.
/// `D2R_FAST_STASH_DROP=0` restores the previous 2-RTT drop-time sequence and 50 ms socket timeout.
pub fn fast_stash_drop_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_FAST_STASH_DROP").map_or(true, |v| v.trim() != "0"))
}

/// Lift clicked equipped items immediately to server cursor via C2S `0x1C` so weapon swaps
/// (`W` / tabs I-II) keep the weapon on the cursor and Character Sheet Attack Damage updates immediately.
/// `D2R_EQUIP_PICKUP_CURSOR=0` disables.
pub fn equip_pickup_cursor_on() -> bool {
    std::env::var("D2R_EQUIP_PICKUP_CURSOR").map_or(true, |v| v.trim() != "0")
}

impl InventoryActions {
    pub fn new() -> Self {
        Self::default()
    }

    /// The guard's confirmation state (cursor, owned items, pending command).
    pub fn guard(&self) -> &ItemInteraction {
        &self.guard
    }
    pub fn cursor(&self) -> Cursor {
        self.guard.cursor()
    }
    pub fn busy(&self) -> bool {
        self.plan.is_some()
    }

    /// True only when the active inventory request may hold or acquire the
    /// server cursor. A ground pickup directly into storage (`to_cursor: false`) or an item use (`0x20`/`0x27`)
    /// keeps the cursor empty, so emergency belt potion drinking (`0x26`) need not be blocked by it.
    pub fn busy_with_cursor(&self) -> bool {
        let Some(plan) = self.plan.as_ref() else {
            return false;
        };
        !matches!(
            plan.request,
            Request::PickUpGround { to_cursor: false, .. } | Request::Use { .. }
        )
    }

    pub fn torso_to_check(&self) -> Option<BagBirth> {
        match self.plan.as_ref()?.torso? {
            TorsoContinuation::Checking { birth, .. } => Some(birth),
            TorsoContinuation::Lifting(_) => None,
        }
    }

    /// A socketed parent's refreshed children can arrive after its cursor receipt.
    pub fn finish_torso_check(
        &mut self, player: Option<u32>, items: &LiveItems, now: u64, requirements: Result<(), EquipRefusal>,
    ) -> Step {
        let Some(plan) = self.plan.as_ref() else { return Step::default() };
        let Some(TorsoContinuation::Checking { birth, deadline }) = plan.torso else { return Step::default() };
        let command = plan.current;
        let failure = if player != Some(birth.player)
            || CursorBirth::capture(birth.player, self.guard.cursor(), items) != Some(birth.into())
        {
            Some(Failure::OwnershipLost)
        } else if items.plan_place_cursor(birth.id, Location::Equipment(BodyLoc::Torso as u8)) != Ok(command) {
            Some(Failure::EquipRequirements(EquipRefusal::TorsoOccupied))
        } else if now >= deadline {
            Some(Failure::TimedOut)
        } else {
            match requirements {
                Err(EquipRefusal::SocketsUnknown) => return Step::default(),
                Err(why) => Some(Failure::EquipRequirements(why)),
                Ok(()) => self.guard.request(command, now).err().map(Failure::Refused),
            }
        };
        if let Some(failure) = failure {
            let plan = self.plan.take().unwrap();
            return Step { report: Some(self.failed(&plan, failure)), ..Step::default() };
        }
        self.plan.as_mut().unwrap().torso = None;
        Step { send: Some(command), ..Step::default() }
    }

    /// Area and window state the server checks (stash only in town, cube or stash only while open).
    pub fn set_in_town(&mut self, in_town: bool) {
        self.in_town = in_town;
        self.guard.set_in_town(in_town);
        if !in_town {
            self.retire_stash_plan();
        }
    }

    /// Retire outstanding Bank follow-ups on close or a different confirmed open.
    pub fn set_stash_generation(&mut self, generation: Option<u32>) {
        if self.stash_generation != generation {
            self.stash_generation = generation;
            self.retire_stash_plan();
        }
    }

    /// Serial, stash opening and exact move of the last refused unequip or confirmed rollback.
    pub fn stash_unequip_refusal(&self) -> Option<(u64, u32, StashMove)> {
        self.stash_unequip_refusal
    }

    fn retire_stash_plan(&mut self) {
        if let Some(plan) = &mut self.plan
            && matches!(plan.request, Request::Stash(_) | Request::DropItem { from: StashPlace::Stash { .. }, .. })
        {
            plan.stash_context_ended = true;
        }
    }

    pub fn set_open_page(&mut self, page: Option<StoragePage>) {
        self.open_page = page;
        self.stash_open = page == Some(StoragePage::Stash);
        self.cube_open = page == Some(StoragePage::Cube);
        self.guard.set_open_page(page);
    }

    pub fn set_stash_cube_open(&mut self, open: bool) {
        self.stash_cube_open = open;
    }

    fn cube_accessible(&self) -> bool {
        self.cube_open || self.stash_cube_open
    }

    fn request_guard(
        &mut self,
        command: ItemCommand,
        now_ms: u64,
        timeout_ms: Option<u64>,
    ) -> Result<ItemCommand, d2_gs::item_commands::Refusal> {
        let temp_cube = self.stash_cube_open
            && !self.cube_open
            && matches!(command, ItemCommand::PlaceCursorItem { page: StoragePage::Cube, .. });
        if temp_cube {
            self.guard.set_open_page(Some(StoragePage::Cube));
        }
        let result = match timeout_ms {
            Some(t) => self.guard.request_with_timeout(command, now_ms, Some(t)),
            None => self.guard.request(command, now_ms),
        };
        if temp_cube {
            self.guard.set_open_page(self.open_page);
        }
        result
    }

    /// The confirmed local player's unit id (`ClientWorld::player_id`, never another player's assignment).
    pub fn set_player(&mut self, unit_id: u32) {
        self.guard.set_player(unit_id);
        if self.guard.pending().is_none() {
            self.plan = None;
        }
    }

    // Events are delivered after LiveItems::apply. Refresh the witness while
    // the same local source is present. Only a single matching removal may
    // bridge its disappearance. A replacement must never inherit the request.
    fn check_scroll(
        &mut self,
        items: &LiveItems,
        now: u64,
        event: Option<&WorldEvent>,
        removed: Option<u32>,
    ) -> Option<Step> {
        use d2_gs::item_commands::{UseRemoval, UseReply};
        let scroll = self.plan.as_ref()?.scroll?;
        if (event.is_some() || removed.is_some()) && let Some(done) = self.guard.tick(now) {
            return Some(self.advance(Some(done), items, now));
        }
        let id = scroll.birth.id;
        if self.guard.cursor() != Cursor::Empty || items.cursor().is_some() {
            return Some(self.retire_bag_action());
        }
        if scroll.removed(items) {
            if removed == Some(id) {
                return None;
            }
            if let Some(WorldEvent::Item(packet)) = event
                && scroll.receipt(packet)
                && (items.is_local_bag_cursor_removal(packet)
                    || matches!(ItemEvent::from_packet(packet).use_removal(), UseRemoval::Consumed))
            {
                return None;
            }
            return Some(self.retire_bag_action());
        }
        let current = ScrollUse::read(items, id);
        if current.map(|s| s.birth) != Some(scroll.birth) {
            return Some(self.retire_bag_action());
        }
        self.plan.as_mut()?.scroll = current;
        if removed == Some(id) || matches!(event,
            Some(WorldEvent::ItemUse(UseReply::Done(item))) if item.0 == id)
        {
            return Some(Step::default());
        }
        None
    }

    /// Call for every world event, after `ClientWorld::apply` (so `items` already holds it). Uses `Item` and the use
    /// replies `ItemUse` and the Cube-open UI packet.
    pub fn on_world_event(&mut self, event: &WorldEvent, items: &LiveItems, now_ms: u64) -> Step {
        if let Some(mut step) = self.check_scroll(items, now_ms, Some(event), None) {
            if let Some(Report { ended: Ended::Failed { cursor, .. }, .. }) = &mut step.report
                && matches!(event, WorldEvent::Item(_))
            {
                // Even a retired use must observe a real lift or owner change.
                let _ = self.dispatch_world_event(event, items, now_ms);
                *cursor = self.guard.cursor();
            }
            return step;
        }
        self.dispatch_world_event(event, items, now_ms)
    }

    fn dispatch_world_event(&mut self, event: &WorldEvent, items: &LiveItems, now_ms: u64) -> Step {
        match event {
            WorldEvent::Ui(ServerUiPacket::TradeUi(UPDATEUI_OPENCUBE)) => {
                // The packet carries no GUID. Only a pending use of the known Cube can claim it.
                let Some(ItemCommand::UseStoredItem { item, .. }) = self.guard.pending() else {
                    return Step::default();
                };
                let code = items.get(item.0).and_then(|item| item.code.as_ref());
                if !code.is_some_and(|code| code.as_str() == crate::cube_actions::CUBE_CODE) {
                    return Step::default();
                }
                let done = self.guard.on_cube_opened(item);
                self.advance(done, items, now_ms)
            }
            WorldEvent::Item(packet) => {
                use d2_items::items::{InvPage, ItemAction, ItemLocation, ItemMode, ITEM_OWNED};

                if LiveItems::removed_body_stack(packet) {
                    // Only retire the matching worn placement after LiveItems accepted
                    // the removal. Never treat a depleted stack as a lift or a use.
                    let id = ItemGuid(packet.item_id);
                    if packet.owner.is_some_and(|o| o.unit_type == 0 && Some(o.unit_id) == items.player_id())
                        && items.get(packet.item_id).is_none()
                        && let Some(ItemLocation::Stored { body_loc, .. }) = packet.item.location
                        && let Some(loc) = d2_gs::item_commands::BodyLoc::from_raw(u32::from(body_loc.raw()))
                        && self.guard.equipped(loc) == Some(id)
                    {
                        let _ = self.guard.on_unit_removed(id);
                    }
                    return Step::default();
                }
                // A full deposit reports the previous bag cell in cursor mode.
                // Keep short, foreign and stale copies out of the lift trackers.
                if packet.opcode == ITEM_OWNED
                    && packet.action == ItemAction::RemoveFromContainer
                    && packet.item.flags.is_some_and(|f| f.has(ItemFlags::REMOVED_FROM_CONTAINER))
                    && packet.item.mode == Some(ItemMode::OnCursor)
                    && matches!(packet.item.location, None | Some(ItemLocation::Stored { page: Some(InvPage::Inventory), .. }))
                {
                    if !items.is_local_bag_cursor_removal(packet) || items.get(packet.item_id).is_some() {
                        return Step::default();
                    }
                    let item = ItemGuid(packet.item_id);
                    if self.guard.pending() == Some(ItemCommand::PickUpStoredItem { item }) {
                        // A retired source cannot authorize a queued placement or restore.
                        let _ = self.guard.on_unit_removed(item);
                        return self.retire_bag_action();
                    }
                    return self.on_item_removed(packet.item_id, items, now_ms);
                }
                let item_event = ItemEvent::from_packet(packet);
                // LiveItems already applied this frame. A stale stored removal can
                // leave the local scroll intact. Forwarding it would make the guard
                // forget the confirmed placement before advance rejects the use.
                if packet.opcode == ITEM_OWNED && packet.action == ItemAction::RemoveFromContainer
                    && packet.item.mode == Some(ItemMode::Stored)
                    && packet.owner.is_some_and(|o| o.unit_type == 0 && Some(o.unit_id) == items.player_id())
                    && matches!(item_event.use_removal(), d2_gs::item_commands::UseRemoval::Consumed)
                    && let Some(source) = ScrollUse::read(items, packet.item_id)
                {
                    if self.plan.as_ref().and_then(|plan| plan.scroll).is_some_and(|s| s.birth == source.birth) {
                        return self.retire_bag_action();
                    }
                    // An unrelated stash click can also retire on a consumed
                    // packet. Keep this rejected receipt out of every tracker.
                    return Step::default();
                }
                if let Some(pending) = self.plan.as_ref().and_then(|plan| plan.stash_click) {
                    let opened = if self.in_town && self.stash_open { self.stash_generation } else { None };
                    match pending.receipt(items, self.guard.cursor(), opened, packet) {
                        Receipt::Forward => {}
                        Receipt::Wait => return Step::default(),
                        Receipt::Retire => {
                            self.guard.cancel();
                            if !pending.keep_stored_fact(items, packet) {
                                self.guard.on_item_event(&ItemEvent::from_packet(packet));
                            }
                            return self.retire_bag_action();
                        }
                    }
                }
                if let Some(pending) = self.plan.as_ref().and_then(|plan| plan.bag_drop) {
                    match pending.receipt(items, self.guard.cursor(), packet) {
                        Receipt::Forward => {}
                        Receipt::Wait => return Step::default(),
                        Receipt::Retire => {
                            self.guard.cancel();
                            if !pending.is_untyped_cursor_receipt(items, packet) {
                                self.guard.on_item_event(&ItemEvent::from_packet(packet));
                            }
                            return self.retire_bag_action();
                        }
                    }
                }
                if let Some(pickup) = self.plan.as_ref().and_then(|plan| plan.bag_pickup) {
                    match pickup.receipt(items, self.guard.cursor(), packet) {
                        Receipt::Forward => {}
                        Receipt::Wait => return Step::default(),
                        Receipt::Retire => {
                            self.guard.cancel();
                            if !pickup.is_untyped_replacement_receipt(items, packet) {
                                self.guard.on_item_event(&ItemEvent::from_packet(packet));
                            }
                            return self.retire_bag_action();
                        }
                    }
                }
                let done = self.guard.on_item_event(&item_event);
                self.advance(done, items, now_ms)
            }
            WorldEvent::ItemUse(reply) => {
                let done = self.guard.on_use_reply(reply);
                self.advance(done, items, now_ms)
            }
            _ => Step::default(),
        }
    }

    /// The item the server put into targeting mode (0x3F with a spell icon, e.g. an identify scroll after a use).
    pub fn targeting(&self) -> Option<ItemGuid> {
        self.guard.targeting()
    }

    /// The 0x3F cursor icon byte for the active targeting item, if any.
    pub fn targeting_cursor(&self) -> Option<u8> {
        self.guard.targeting_cursor()
    }

    /// Cancels local targeting mode (Right-Click / Esc).
    pub fn clear_targeting(&mut self) {
        self.guard.clear_targeting();
    }

    /// Clears the confirmed cursor item on `S2C 0x42 ClearCursor` for the local player.
    pub fn on_clear_cursor(&mut self) {
        self.guard.on_clear_cursor();
    }

    /// The server removed an item unit (0x0A, unit type 4), after `LiveItems::remove`.
    pub fn on_item_removed(&mut self, item_id: u32, items: &LiveItems, now_ms: u64) -> Step {
        if let Some(step) = self.check_scroll(items, now_ms, None, Some(item_id)) { return step; }
        let done = if ground_pickup_lock_fix_on() {
            // The guard caps the wait to `now + GROUND_REMOVED_GRACE_MS`; a gold pile's pickup waits
            // `GOLD_UPDATE_GRACE_MS` for the status flush's gold update instead.
            let grace_now = if self.gold_pickup == Some(item_id) {
                now_ms.saturating_add(GOLD_UPDATE_GRACE_MS.saturating_sub(d2_gs::item_commands::GROUND_REMOVED_GRACE_MS))
            } else {
                now_ms
            };
            self.guard.on_unit_removed_at(ItemGuid(item_id), Some(grace_now))
        } else {
            self.guard.on_unit_removed(ItemGuid(item_id))
        };
        if self.plan.as_ref().and_then(|plan| plan.stash_click).is_some_and(|pending| pending.names(ItemGuid(item_id))) {
            return self.retire_bag_action();
        }
        if self.plan.as_ref().and_then(|plan| plan.bag_drop).is_some_and(|pending| pending.drop.item_id() == item_id) {
            return self.retire_bag_action();
        }
        if self.plan.as_ref().and_then(|plan| plan.bag_pickup).is_some_and(|pickup| pickup.still_names(ItemGuid(item_id))) {
            return self.retire_bag_action();
        }
        self.advance(done, items, now_ms)
    }

    /// Carried gold changed via 0x19 GoldGain or 0x1D..0x1F stat 14.
    pub fn on_gold_changed(&mut self, items: &LiveItems, now_ms: u64) -> Step {
        if !ground_pickup_lock_fix_on() {
            return Step::default();
        }
        let done = self.guard.on_gold_changed();
        self.advance(done, items, now_ms)
    }

    /// The server's 0x5A event message (`event_type` = byte 1); only `CANTDOTHAT` (14) matters here.
    pub fn on_event_message(&mut self, event_type: u8, items: &LiveItems, now_ms: u64) -> Step {
        let done = self.guard.on_event_message(event_type);
        self.advance(done, items, now_ms)
    }

    /// Call once per loop turn: ends a command the server never answered.
    pub fn tick(&mut self, items: &LiveItems, now_ms: u64) -> Step {
        if let Some(step) = self.check_scroll(items, now_ms, None, None) { return step; }
        if self.plan.as_ref().and_then(|plan| plan.bag_pickup).is_some_and(|pickup| {
            !pickup.birth.current(items) || self.guard.cursor() != Cursor::Empty
        }) {
            return self.retire_bag_action();
        }
        if self.plan.as_ref().and_then(|plan| plan.bag_drop).is_some_and(|pending| {
            !pending.drop.still_held(items, self.guard.cursor())
        }) {
            return self.retire_bag_action();
        }
        if self.plan.as_ref().and_then(|plan| plan.stash_click).is_some_and(|pending| {
            !pending.click.still_stored(items) || self.guard.cursor() != Cursor::Empty
        }) {
            return self.retire_bag_action();
        }
        let done = self.guard.tick(now_ms);
        self.advance(done, items, now_ms)
    }

    /// Arm only the exact pending pickup after its item write completed.
    pub fn bag_pickup_written(&mut self, command: ItemCommand) {
        if let Some(plan) = self.plan.as_mut().filter(|plan| plan.current == command) {
            if let Some(pickup) = plan.bag_pickup.as_mut() {
                pickup.written = true;
            }
        }
    }

    /// Arm only after the actual item writer completed this placement.
    pub fn bag_drop_written(&mut self, command: ItemCommand) {
        if let Some(plan) = self.plan.as_mut().filter(|plan| plan.current == command)
            && let Some(pending) = plan.bag_drop.as_mut()
        {
            pending.written = true;
        }
    }

    /// The ordinary Stash pickup enters the same sound and receipt boundary as other item writes.
    pub fn stash_click_written(&mut self, command: ItemCommand) {
        if let Some(plan) = self.plan.as_mut().filter(|plan| plan.current == command)
            && let Some(pending) = plan.stash_click.as_mut()
        {
            pending.written = true;
        }
    }

    fn retire_bag_action(&mut self) -> Step {
        self.guard.cancel();
        let Some(plan) = self.plan.take() else { return Step::default() };
        Step { report: Some(self.failed(&plan, Failure::OwnershipLost)), ..Step::default() }
    }

    /// `Session::send_item` returned `Err` for the last `Step::send`: the request ends, nothing more is sent.
    pub fn send_failed(&mut self) -> Step {
        self.guard.cancel();
        let Some(plan) = self.plan.take() else { return Step::default() };
        Step { report: Some(self.failed(&plan, Failure::SendError)), ..Step::default() }
    }

    /// Panel actions. `MoveItem` starts the move `LiveItems::plan_move` plans; `UseItem` the use
    /// `LiveItems::plan_use` checks (the installed `useable` flag), at the confirmed player `position`. Other
    /// actions are not item commands (`Ok`, empty).
    ///
    /// `equip` is asked for every item the plan equips (0x1A) or swaps into a body location (0x1D), before the
    /// pick-up is sent (root: [`ItemRules::equip_check`] with the published stats). Any refusal keeps the whole
    /// move local.
    pub fn on_action(
        &mut self,
        action: &Action,
        items: &LiveItems,
        position: Option<Position>,
        now_ms: u64,
        equip: &dyn Fn(u32) -> Result<(), EquipRefusal>,
    ) -> Result<Step, Rejected> {
        self.on_action_with_hands(action, items, position, now_ms, equip, &|_, _| None)
    }

    /// [`Self::on_action`] with the hand rule `hands(cursor item, opposite hand item)` ([`ItemRules::hands_compatible`]).
    /// For an empty hand, use 0x1B to move an incompatible opposite item onto the cursor.
    /// Keep 0x1A when compatibility is unknown.
    pub fn on_action_with_hands(
        &mut self,
        action: &Action,
        items: &LiveItems,
        position: Option<Position>,
        now_ms: u64,
        equip: &dyn Fn(u32) -> Result<(), EquipRefusal>,
        hands: &dyn Fn(u32, u32) -> Option<bool>,
    ) -> Result<Step, Rejected> {
        let opposite = |command: ItemCommand| replace_opposite_hand(command, items, hands);
        let hand_steps = |steps: Vec<ItemCommand>| hand_rule_steps(steps, items, hands);
        if fast_stash_drop_on()
            && let Action::MoveBagItem { request, birth, free_bag } = *action
        {
            if let Some(plan) = self.plan.as_mut()
                && plan.request == (Request::PickBag { birth })
                && plan.stage == Stage::PickUp
                && plan.rest.is_empty()
            {
                if !birth.matches_move(&request) || !birth.current(items) {
                    return Err(Rejected::Plan(MoveRejected::Stale));
                }
                let steps = items.plan_move(request).map_err(Rejected::Plan)?;
                if matches!(request.to, Location::Bag { .. })
                    && free_bag != matches!(steps.get(1), Some(ItemCommand::PlaceCursorItem { page: StoragePage::Inventory, .. }))
                {
                    return Err(Rejected::Plan(MoveRejected::Stale));
                }
                for step in &steps {
                    if let ItemCommand::EquipCursorItem { item, .. } | ItemCommand::SwapCursorWithBody { item, .. } = *step {
                        equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
                    }
                }
                let steps = hand_steps(steps);
                if steps.len() >= 2 && matches!(steps[0], ItemCommand::PickUpStoredItem { item } if item.0 == birth.id) {
                    plan.request = Request::Move(request);
                    plan.rest.extend(steps.into_iter().skip(1));
                    if request.to == Location::Equipment(BodyLoc::Torso as u8)
                        && items.get(request.item_id).and_then(|item| item.flags).is_some_and(|f| f.has(ItemFlags::RUNEWORD))
                    {
                        plan.torso = Some(TorsoContinuation::Lifting(birth));
                    }
                    return Ok(Step::default());
                }
            }
            if self.plan.is_none() && items.cursor().is_some_and(|c| c.id == request.item_id) {
                let command = items.plan_place_cursor(request.item_id, request.to).map_err(Rejected::Plan)?;
                if let ItemCommand::EquipCursorItem { item, .. } | ItemCommand::SwapCursorWithBody { item, .. } = command {
                    equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
                }
                return self.start(Request::PlaceCursor { item_id: request.item_id, to: request.to }, vec![opposite(command)], now_ms);
            }
        }
        if equip_pickup_cursor_on()
            && let Action::MoveItem(request) = *action
            && let Location::Equipment(body_loc) = request.from
        {
            if let Some(plan) = self.plan.as_mut()
                && plan.request == (Request::PickEquipment { item_id: request.item_id, body_loc })
                && plan.stage == Stage::PickUp
                && plan.rest.is_empty()
            {
                let steps = items.plan_move(request).map_err(Rejected::Plan)?;
                for step in &steps {
                    if let ItemCommand::EquipCursorItem { item, .. } | ItemCommand::SwapCursorWithBody { item, .. } = *step {
                        equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
                    }
                }
                let steps = hand_steps(steps);
                if steps.len() >= 2 && matches!(steps[0], ItemCommand::UnequipToCursor { .. }) {
                    plan.request = Request::Move(request);
                    plan.rest.extend(steps.into_iter().skip(1));
                    return Ok(Step::default());
                }
            }
            if self.plan.is_none() && items.cursor().is_some_and(|c| c.id == request.item_id) {
                let command = items.plan_place_cursor(request.item_id, request.to).map_err(Rejected::Plan)?;
                if let ItemCommand::EquipCursorItem { item, .. } | ItemCommand::SwapCursorWithBody { item, .. } = command {
                    equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
                }
                return self.start(Request::PlaceCursor { item_id: request.item_id, to: request.to }, vec![opposite(command)], now_ms);
            }
        }
        if self.plan.is_some() && matches!(action, Action::MoveItem(_) | Action::MoveBagItem { .. } | Action::PlaceBagCursor(_) | Action::PlaceBagTarget { .. } | Action::UseItem(_) | Action::UseItemOnItem { .. } | Action::PlaceCursorItem { .. }) {
            return Err(Rejected::Busy);
        }
        match *action {
            Action::MoveItem(request) | Action::MoveBagItem { request, .. } => {
                let pickup = if let Action::MoveBagItem { birth, .. } = *action {
                    if !birth.matches_move(&request) || !birth.current(items) {
                        return Err(Rejected::Plan(MoveRejected::Stale));
                    }
                    Some(Pickup { birth, written: false })
                } else {
                    None
                };
                let steps = items.plan_move(request).map_err(Rejected::Plan)?;
                if let Action::MoveBagItem { free_bag, .. } = *action
                    && matches!(request.to, Location::Bag { .. })
                    && free_bag != matches!(steps.get(1), Some(ItemCommand::PlaceCursorItem { page: StoragePage::Inventory, .. }))
                {
                    return Err(Rejected::Plan(MoveRejected::Stale));
                }
                for step in &steps {
                    if let ItemCommand::EquipCursorItem { item, .. } | ItemCommand::SwapCursorWithBody { item, .. } = *step {
                        equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
                    }
                }
                let steps = hand_steps(steps);
                let step = self.start(Request::Move(request), steps, now_ms)?;
                if matches!(step.send, Some(ItemCommand::PickUpStoredItem { .. })) {
                    if let Some(plan) = self.plan.as_mut() {
                        plan.bag_pickup = pickup;
                        if let Some(pickup) = pickup
                            && request.to == Location::Equipment(BodyLoc::Torso as u8)
                            && items.get(request.item_id).and_then(|item| item.flags).is_some_and(|f| f.has(ItemFlags::RUNEWORD))
                        {
                            plan.torso = Some(TorsoContinuation::Lifting(pickup.birth));
                        }
                    }
                }
                Ok(step)
            }
            // The used item must still be targeting and in storage or on the belt.
            // The target must be stored or equipped.
            Action::UseItemOnItem { target, used } => {
                if self.guard.targeting() != Some(ItemGuid(used)) || target == used {
                    return Err(Rejected::Plan(MoveRejected::Stale));
                }
                let command = ItemCommand::UseItemOnItem { target: ItemGuid(target), used: ItemGuid(used) };
                self.start(Request::Use { item_id: used }, vec![command], now_ms)
            }
            Action::UseItem(item_id) => {
                let at = position.ok_or(Rejected::NoPosition)?;
                let command = items.plan_use(item_id, at.x.into(), at.y.into()).map_err(Rejected::Use)?;
                let step = self.start(Request::Use { item_id }, vec![command], now_ms)?;
                if let Some(plan) = &mut self.plan {
                    plan.scroll = ScrollUse::read(items, item_id);
                }
                Ok(step)
            }
            Action::PlaceBagCursor(drop) => {
                let command = drop.admit(items, self.guard.cursor()).ok_or(Rejected::Plan(MoveRejected::Stale))?;
                let step = self.start(Request::PlaceCursor { item_id: drop.item_id(), to: drop.destination() }, vec![command], now_ms)?;
                if let Some(plan) = self.plan.as_mut() {
                    plan.bag_drop = Some(bag_drop::Pending { drop, written: false });
                }
                Ok(step)
            }
            Action::PlaceBagTarget { item_id, column, row } => {
                let to = Location::Bag { column, row };
                let command = items.plan_place_cursor(item_id, to).map_err(Rejected::Plan)?;
                if !matches!(command, ItemCommand::SwapCursorWithStored { .. }) {
                    return Err(Rejected::Plan(MoveRejected::Stale));
                }
                self.start(Request::PlaceCursor { item_id, to }, vec![command], now_ms)
            }
            Action::PlaceCursorItem { item_id, to } => {
                let command = items.plan_place_cursor(item_id, to).map_err(Rejected::Plan)?;
                if let ItemCommand::EquipCursorItem { item, .. } | ItemCommand::SwapCursorWithBody { item, .. } = command {
                    equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
                }
                self.start(Request::PlaceCursor { item_id, to }, vec![opposite(command)], now_ms)
            }
            _ => Ok(Step::default()),
        }
    }

    pub fn on_bag_to_belt(
        &mut self, birth: BagBirth, slot: u8, items: &LiveItems, now_ms: u64,
    ) -> Result<Step, Rejected> {
        if fast_stash_drop_on()
            && let Some(plan) = self.plan.as_mut()
            && plan.request == (Request::PickBag { birth })
            && plan.stage == Stage::PickUp
            && plan.rest.is_empty()
        {
            plan.request = Request::PickBagForBelt { birth, slot };
            return Ok(Step::default());
        }
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if !birth.current(items) || items.cursor().is_some() {
            return Err(Rejected::Plan(MoveRejected::Stale));
        }
        let command = ItemCommand::PickUpStoredItem { item: ItemGuid(birth.id) };
        let step = self.start(Request::PickBagForBelt { birth, slot }, vec![command], now_ms)?;
        if let Some(plan) = self.plan.as_mut() {
            plan.bag_pickup = Some(Pickup { birth, written: false });
        }
        Ok(step)
    }

    /// Send 0x19 immediately when a bag item is lifted while the stash is open.
    pub fn on_bag_click(
        &mut self, birth: BagBirth, items: &LiveItems, now_ms: u64,
    ) -> Result<Step, Rejected> {
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if !birth.current(items) || items.cursor().is_some() {
            return Err(Rejected::Plan(MoveRejected::Stale));
        }
        let command = ItemCommand::PickUpStoredItem { item: ItemGuid(birth.id) };
        let step = self.start(Request::PickBag { birth }, vec![command], now_ms)?;
        if let Some(plan) = self.plan.as_mut() {
            plan.bag_pickup = Some(Pickup { birth, written: false });
        }
        Ok(step)
    }

    /// Immediate 0x1C pickup when lifting an equipped item onto the server cursor so
    /// weapon swap (`W` / tabs `I`/`II`) keeps it on cursor and Character Sheet Attack Damage immediately reflects
    /// the unequipped state. `D2R_EQUIP_PICKUP_CURSOR=0` disables.
    pub fn on_equip_click(
        &mut self, item_id: u32, body_loc: u8, items: &LiveItems, now_ms: u64,
    ) -> Result<Step, Rejected> {
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if items.cursor().is_some() {
            return Err(Rejected::Plan(MoveRejected::Stale));
        }
        let Some(item) = items.get(item_id) else {
            return Err(Rejected::Plan(MoveRejected::UnknownItem));
        };
        if !items.is_local(item) || item.place != Place::Equipped(body_loc) {
            return Err(Rejected::Plan(MoveRejected::Stale));
        }
        let loc = BodyLoc::from_raw(body_loc.into()).ok_or(Rejected::Plan(MoveRejected::NoSuchSlot(body_loc)))?;
        let command = ItemCommand::UnequipToCursor { loc };
        self.start(Request::PickEquipment { item_id, body_loc }, vec![command], now_ms)
    }

    /// Put the item on the cursor into the first free bag cell (`LiveItems::return_cursor`).
    pub fn return_cursor(&mut self, items: &LiveItems, now_ms: u64) -> Result<Step, Rejected> {
        let command = items.return_cursor().ok_or(Rejected::NoFreeCell)?;
        let item_id = cursor_item(&command).map_or(0, |g| g.0);
        self.start(Request::ReturnCursor { item_id }, vec![command], now_ms)
    }

    pub fn on_stash_click(&mut self, click: StashClick, items: &LiveItems, now_ms: u64) -> Result<Step, Rejected> {
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if !(self.in_town && self.stash_open && self.stash_generation == Some(click.opened)) {
            return Err(Rejected::Stash(StashMoveRejected::StashClosed));
        }
        if !click.still_stored(items) {
            return Err(Rejected::Stash(StashMoveRejected::Stale));
        }
        if let Some(cursor) = items.cursor() {
            return Err(Rejected::Stash(StashMoveRejected::CursorBusy(cursor.id)));
        }
        let command = ItemCommand::PickUpStoredItem { item: ItemGuid(click.id) };
        let step = self.start(Request::PickStash { item_id: click.id }, vec![command], now_ms)?;
        if let Some(plan) = self.plan.as_mut() {
            plan.stash_click = Some(stash_click::Pending { click, written: false });
        }
        Ok(step)
    }

    /// A stash panel move ([`plan_stash_move`] in the server stash `grid`), only while the stash is confirmed open and
    /// the player is known to be in town. `equip` gates a stash item put on a body location, as in [`Self::on_action`].
    pub fn on_stash_move(
        &mut self,
        request: StashMove,
        items: &LiveItems,
        grid: [u8; 2],
        now_ms: u64,
        equip: &dyn Fn(u32) -> Result<(), EquipRefusal>,
    ) -> Result<Step, Rejected> {
        if fast_stash_drop_on() {
            // Fast click while the pre-sent bag 0x19 is still in flight: chain the page-4 0x18 onto plan.rest
            // so it writes on the exact millisecond 0x9D arrives instead of dropping the click as Busy.
            if let Some(plan) = self.plan.as_mut()
                && let Request::PickBag { birth } = plan.request
                && plan.stage == Stage::PickUp
                && plan.rest.is_empty()
                && request.item_id == birth.id
                && request.from == StashPlace::Inventory(Location::Bag { column: birth.cell[0], row: birth.cell[1] })
            {
                if !(self.in_town && self.stash_open) {
                    return Err(Rejected::Stash(StashMoveRejected::StashClosed));
                }
                let steps = plan_stash_move(items, request, grid).map_err(Rejected::Stash)?;
                if steps.len() == 2 && matches!(steps[0], ItemCommand::PickUpStoredItem { item } if item.0 == birth.id) {
                    plan.request = Request::Stash(request);
                    plan.rest.push_back(steps[1]);
                    return Ok(Step::default());
                }
            }
            // Race: pre-sent bag 0x19 already confirmed onto the server cursor before the window consumed the new
            // snapshot; treat the stale local StashMove as a direct page-4 cursor place (1 RTT).
            if self.plan.is_none()
                && let StashPlace::Stash { column, row } = request.to
                && items.cursor().is_some_and(|c| c.id == request.item_id)
            {
                return self.on_stash_cursor_place(request.item_id, column, row, items, grid, now_ms);
            }
        }
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if !(self.in_town && self.stash_open) {
            return Err(Rejected::Stash(StashMoveRejected::StashClosed));
        }
        let steps = plan_stash_move(items, request, grid).map_err(Rejected::Stash)?;
        for step in &steps {
            if let ItemCommand::EquipCursorItem { item, .. } = *step {
                equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
            }
        }
        let step = self.start(Request::Stash(request), steps, now_ms)?;
        if matches!(request.from, StashPlace::Inventory(Location::Equipment(_)))
            && let Some(plan) = self.plan.as_mut()
        {
            // A later Equip can reuse the same id and slot for a new item.
            plan.stash_equipment_spawn = items.get(request.item_id).map(|item| item.spawn);
        }
        Ok(step)
    }

    /// Places or swaps the server cursor item on stash page 4, with one request at a time while the stash is
    /// confirmed open and the player is known to be in town.
    pub fn on_stash_cursor_place(&mut self, item_id: u32, column: u8, row: u8, items: &LiveItems, grid: [u8; 2], now_ms: u64) -> Result<Step, Rejected> {
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if !(self.in_town && self.stash_open) {
            return Err(Rejected::Stash(StashMoveRejected::StashClosed));
        }
        let command = plan_stash_cursor_place(items, item_id, column, row, grid).map_err(Rejected::Stash)?;
        self.start(Request::PlaceCursorInStash { item_id, column, row }, vec![command], now_ms)
    }

    /// Drops the server cursor item on the ground ([`plan_drop_cursor`]); one request at a time.
    pub fn on_drop_cursor(&mut self, item_id: u32, items: &LiveItems, now_ms: u64) -> Result<Step, Rejected> {
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        let command = plan_drop_cursor(items, item_id).map_err(Rejected::Ground)?;
        self.start(Request::DropCursor { item_id }, vec![command], now_ms)
    }

    /// Picks up a ground item ([`plan_ground_pickup`]), onto the cursor (`to_cursor`) or into storage; one request at
    /// a time.
    pub fn on_ground_pickup(&mut self, item_id: u32, spawn: u32, to_cursor: bool, items: &LiveItems, now_ms: u64) -> Result<Step, Rejected> {
        self.on_ground_pickup_timeout(item_id, spawn, to_cursor, items, now_ms, None)
    }

    /// Ground pickup when the hero is already in range (after
    /// `approach`), using `CONFIRM_TIMEOUT_MS` (2 s) instead of the 10 s server-walk timeout.
    pub fn on_ground_pickup_in_range(&mut self, item_id: u32, spawn: u32, to_cursor: bool, items: &LiveItems, now_ms: u64) -> Result<Step, Rejected> {
        let timeout_ms = (ground_pickup_lock_fix_on() && crate::play::approach_core::enabled())
            .then_some(d2_gs::item_commands::CONFIRM_TIMEOUT_MS);
        self.on_ground_pickup_timeout(item_id, spawn, to_cursor, items, now_ms, timeout_ms)
    }

    fn on_ground_pickup_timeout(&mut self, item_id: u32, spawn: u32, to_cursor: bool, items: &LiveItems, now_ms: u64, timeout_ms: Option<u64>) -> Result<Step, Rejected> {
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        let command = plan_ground_pickup(items, item_id, spawn, to_cursor).map_err(Rejected::Ground)?;
        let gold = items.get(item_id).and_then(|item| item.code.as_ref()).is_some_and(|code| code.as_str() == "gld");
        let step = self.start_with_timeout(Request::PickUpGround { item_id, to_cursor }, vec![command], now_ms, timeout_ms)?;
        self.gold_pickup = gold.then_some(item_id);
        Ok(step)
    }

    /// Drops a locally carried panel item ([`plan_drop_item`]): pick up, then 0x17; a stash cell only while the stash
    /// is confirmed open and the player known to be in town. One request at a time.
    pub fn on_drop_item(&mut self, item_id: u32, from: StashPlace, items: &LiveItems, now_ms: u64) -> Result<Step, Rejected> {
        if fast_stash_drop_on() {
            if let Some(plan) = self.plan.as_mut()
                && let Request::PickBag { birth } = plan.request
                && plan.stage == Stage::PickUp
                && plan.rest.is_empty()
                && item_id == birth.id
                && from == StashPlace::Inventory(Location::Bag { column: birth.cell[0], row: birth.cell[1] })
            {
                let steps = plan_drop_item(items, item_id, from).map_err(Rejected::Ground)?;
                if steps.len() == 2 && matches!(steps[0], ItemCommand::PickUpStoredItem { item } if item.0 == birth.id) {
                    plan.request = Request::DropItem { item_id, from };
                    plan.rest.push_back(steps[1]);
                    return Ok(Step::default());
                }
            }
            if self.plan.is_none() && items.cursor().is_some_and(|c| c.id == item_id) {
                return self.on_drop_cursor(item_id, items, now_ms);
            }
        }
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if matches!(from, StashPlace::Stash { .. }) && !(self.in_town && self.stash_open) {
            return Err(Rejected::Stash(StashMoveRejected::StashClosed));
        }
        let steps = plan_drop_item(items, item_id, from).map_err(Rejected::Ground)?;
        self.start(Request::DropItem { item_id, from }, steps, now_ms)
    }

    /// ui: a cube panel move ([`crate::cube_actions::plan_cube_move`] in the server cube `grid`), only while the
    /// cube is the open page. `equip` gates a cube item put on a body location, as in [`Self::on_stash_move`].
    pub fn on_cube_move(
        &mut self,
        request: d2r_ui::horadric_cube_panel::CubeMove,
        items: &LiveItems,
        grid: [u8; 2],
        now_ms: u64,
        equip: &dyn Fn(u32) -> Result<(), EquipRefusal>,
    ) -> Result<Step, Rejected> {
        use crate::cube_actions::{CubeMoveRejected, plan_cube_move};
        use d2r_ui::horadric_cube_panel::CubePlace;
        if fast_stash_drop_on() {
            // Fast click while pre-sent bag 0x19 is still in flight: chain page-3 0x18 onto plan.rest.
            let cube_ok = self.cube_accessible();
            if let Some(plan) = self.plan.as_mut()
                && let Request::PickBag { birth } = plan.request
                && plan.stage == Stage::PickUp
                && plan.rest.is_empty()
                && request.item_id == birth.id
                && request.from == CubePlace::Inventory(Location::Bag { column: birth.cell[0], row: birth.cell[1] })
            {
                if !cube_ok {
                    return Err(Rejected::Cube(CubeMoveRejected::CubeClosed));
                }
                let steps = plan_cube_move(items, request, grid).map_err(Rejected::Cube)?;
                if steps.len() == 2 && matches!(steps[0], ItemCommand::PickUpStoredItem { item } if item.0 == birth.id) {
                    plan.request = Request::Cube(request);
                    plan.rest.push_back(steps[1]);
                    return Ok(Step::default());
                }
            }
            // Race: pre-sent bag 0x19 already confirmed onto server cursor before window consumed the new snapshot.
            if self.plan.is_none()
                && let CubePlace::Cube { column, row } = request.to
                && items.cursor().is_some_and(|c| c.id == request.item_id)
            {
                return self.on_cube_cursor_place(request.item_id, column, row, items, grid, now_ms);
            }
        }
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if !self.cube_accessible() {
            return Err(Rejected::Cube(CubeMoveRejected::CubeClosed));
        }
        let steps = plan_cube_move(items, request, grid).map_err(Rejected::Cube)?;
        for step in &steps {
            if let ItemCommand::EquipCursorItem { item, .. } = *step {
                equip(item.0).map_err(|why| Rejected::Equip { item_id: item.0, why })?;
            }
        }
        self.start(Request::Cube(request), steps, now_ms)
    }

    /// Chains a bag-to-trade offer onto an in-flight `Request::PickBag`
    /// plan or converts the already-on-cursor race into a single-step `TradeItemMove::PlaceCursor`.
    pub(crate) fn on_trade_offer_fast(
        &mut self,
        request: crate::trade_actions::TradeItemMove,
        trade_page_open: bool,
        items: &LiveItems,
        now_ms: u64,
    ) -> Option<Result<Step, Rejected>> {
        use crate::trade_actions::{TradeItemMove, TradeMoveRejected, plan_trade_cursor_place, plan_trade_offer};
        if !fast_stash_drop_on() {
            return None;
        }
        let TradeItemMove::Offer { item_id, from, column, row } = request else {
            return None;
        };
        if let Some(plan) = self.plan.as_mut()
            && let Request::PickBag { birth } = plan.request
            && plan.stage == Stage::PickUp
            && plan.rest.is_empty()
            && item_id == birth.id
            && from == (Location::Bag { column: birth.cell[0], row: birth.cell[1] })
        {
            if !trade_page_open {
                return Some(Err(Rejected::Trade(TradeMoveRejected::TradeClosed)));
            }
            let steps = match plan_trade_offer(items, item_id, from, column, row) {
                Ok(steps) => steps,
                Err(e) => return Some(Err(Rejected::Trade(e))),
            };
            if steps.len() == 2 && matches!(steps[0], ItemCommand::PickUpStoredItem { item } if item.0 == birth.id) {
                plan.request = Request::Trade(request);
                plan.rest.push_back(steps[1]);
                return Some(Ok(Step::default()));
            }
        }
        if self.plan.is_none() && items.cursor().is_some_and(|c| c.id == item_id) {
            if !trade_page_open {
                return Some(Err(Rejected::Trade(TradeMoveRejected::TradeClosed)));
            }
            let place = TradeItemMove::PlaceCursor { item_id, column, row };
            let cmd = match plan_trade_cursor_place(items, item_id, column, row) {
                Ok(cmd) => cmd,
                Err(e) => return Some(Err(Rejected::Trade(e))),
            };
            return Some(self.start(Request::Trade(place), vec![cmd], now_ms));
        }
        None
    }

    /// ui: places the server cursor item on cube page 3 ([`crate::cube_actions::plan_cube_cursor_place`]), only
    /// while the cube is the open page; one request at a time.
    pub fn on_cube_cursor_place(&mut self, item_id: u32, column: u8, row: u8, items: &LiveItems, grid: [u8; 2], now_ms: u64) -> Result<Step, Rejected> {
        use crate::cube_actions::{CubeMoveRejected, plan_cube_cursor_place};
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        if !self.cube_accessible() {
            return Err(Rejected::Cube(CubeMoveRejected::CubeClosed));
        }
        let command = plan_cube_cursor_place(items, item_id, column, row, grid).map_err(Rejected::Cube)?;
        self.start(Request::PlaceCursorInCube { item_id, column, row }, vec![command], now_ms)
    }

    /// Starts planned `steps` (the first one is sent now). `on_action` uses it with `LiveItems::plan_move`.
    pub fn start(&mut self, request: Request, steps: Vec<ItemCommand>, now_ms: u64) -> Result<Step, Rejected> {
        self.start_with_timeout(request, steps, now_ms, None)
    }

    fn start_with_timeout(&mut self, request: Request, steps: Vec<ItemCommand>, now_ms: u64, timeout_ms: Option<u64>) -> Result<Step, Rejected> {
        if self.plan.is_some() {
            return Err(Rejected::Busy);
        }
        let mut rest = VecDeque::from(steps);
        let Some(first) = rest.pop_front() else { return Ok(Step::default()) };
        let send = self.request_guard(first, now_ms, timeout_ms).map_err(Rejected::Refused)?;
        let stage = match request {
            Request::Move(_) | Request::PickBagForBelt { .. } | Request::PickBag { .. } | Request::PickEquipment { .. } | Request::Stash(_) | Request::PickStash { .. } | Request::PickUpGround { .. } | Request::DropItem { .. } => Stage::PickUp,
            Request::Use { .. } => Stage::Use,
            Request::ReturnCursor { .. } => Stage::ReturnCursor,
            Request::PlaceCursor { .. } | Request::PlaceCursorInStash { .. } | Request::DropCursor { .. } => Stage::Place,
            // ui: the cube move picks up first; the cube cursor place is one step (no restore).
            Request::Cube(_) => Stage::PickUp,
            Request::PlaceCursorInCube { .. } => Stage::Place,
            // The offer and the pick-up pick up first; the cursor place is one step (no restore).
            Request::Trade(crate::trade_actions::TradeItemMove::PlaceCursor { .. }) => Stage::Place,
            Request::Trade(_) => Stage::PickUp,
        };
        self.plan = Some(Plan { scroll: None, torso: None, bag_pickup: None, bag_drop: None, stash_click: None, stash_equipment_spawn: None, request, stage, current: send, rest, restored: false, stash_context_ended: false });
        Ok(Step { send: Some(send), ..Step::default() })
    }

    fn failed(&self, plan: &Plan, failure: Failure) -> Report {
        Report {
            request: plan.request,
            ended: Ended::Failed { stage: plan.stage, command: plan.current, failure, cursor: self.guard.cursor() },
        }
    }

    /// The restore after a failed `Put`, when the confirmed cursor holds an item.
    fn restore_command(&self, plan: &Plan, items: &LiveItems) -> Option<ItemCommand> {
        let Cursor::Holding(held) = self.guard.cursor() else { return None };
        if let Request::Move(m) = plan.request {
            if held.0 == m.item_id {
                return put_at(held, m.from);
            }
        }
        if let Request::DropItem { item_id, from } = plan.request {
            if held.0 == item_id {
                // Back where it was (the stash cell under the same window gate as its pick-up).
                return match from {
                    StashPlace::Stash { column, row } => Some(stash_place(held, column, row)),
                    StashPlace::Inventory(at) => put_at(held, at),
                };
            }
        }
        if let Request::Stash(m) = plan.request {
            if held.0 == m.item_id {
                // Back where it was; the guard checks the stash page (open, in town) again.
                return match m.from {
                    StashPlace::Stash { column, row } => Some(stash_place(held, column, row)),
                    StashPlace::Inventory(at) => put_at(held, at),
                };
            }
        }
        if let Request::Cube(m) = plan.request {
            if held.0 == m.item_id {
                // ui: back where it was; the guard checks the cube page (open) again.
                return match m.from {
                    d2r_ui::horadric_cube_panel::CubePlace::Cube { column, row } => Some(crate::cube_actions::cube_place(held, column, row)),
                    d2r_ui::horadric_cube_panel::CubePlace::Inventory(at) => put_at(held, at),
                };
            }
        }
        // A failed trade grid place puts the offered item back where it was.
        if let Request::Trade(crate::trade_actions::TradeItemMove::Offer { item_id, from, .. }) = plan.request
            && held.0 == item_id
        {
            return put_at(held, from);
        }
        items.return_cursor().filter(|c| cursor_item(c) == Some(held))
    }

    /// Next command after the guard finished one (or nothing finished).
    fn advance(&mut self, done: Option<Completion>, items: &LiveItems, now_ms: u64) -> Step {
        let Some(done) = done else { return Step::default() };
        let Some(mut plan) = self.plan.take() else {
            return Step::default(); // every guard request comes from a plan
        };
        if let Some(scroll) = plan.scroll
            && matches!(done.outcome, Outcome::Confirmed)
            && !scroll.removed(items)
        {
            return Step { report: Some(self.failed(&plan, Failure::OwnershipLost)), ..Step::default() };
        }
        let picked = plan.bag_pickup.take();
        let attempted = plan.bag_drop.take();
        let cue = done.cue;
        let failure = match done.outcome {
            Outcome::Confirmed => None,
            Outcome::Refused => Some(Failure::CantDoThat),
            Outcome::TimedOut => Some(Failure::TimedOut),
            Outcome::NotUsed => Some(Failure::NotUsed),
            Outcome::OwnershipLost => Some(Failure::OwnershipLost),
        };
        // Let the sent command reach its authoritative result. A retired plan
        // cannot send a placement, drop, or automatic restore after that result.
        if plan.stash_context_ended
            && let Some(failure) = failure.or_else(|| (!plan.rest.is_empty()).then_some(Failure::StashContextEnded))
        {
            return Step { cue, report: Some(self.failed(&plan, failure)), send: None };
        }
        // The restored equipment can replace the lift before the window reads it.
        // Retire only the matching stash follow once the original slot is confirmed.
        if failure.is_none() && plan.stage == Stage::Restore && !plan.stash_context_ended
            && self.in_town && self.stash_open
            && let Some(opened) = self.stash_generation
            && let Request::Stash(request) = plan.request
            && let StashPlace::Inventory(Location::Equipment(slot)) = request.from
            && matches!(request.to, StashPlace::Stash { .. })
            && let ItemCommand::EquipCursorItem { item, loc } = plan.current
            && item.0 == request.item_id && loc as u8 == slot
            && self.guard.cursor() == Cursor::Empty && items.cursor().is_none()
            && items.get(item.0).is_some_and(|i| {
                items.is_local(i) && i.place == Place::Equipped(slot) && plan.stash_equipment_spawn == Some(i.spawn)
            })
        {
            let serial = self.stash_unequip_refusal.map_or(1, |(n, ..)| n.wrapping_add(1));
            self.stash_unequip_refusal = Some((serial, opened, request));
        }
        let next = match failure {
            None => match plan.rest.pop_front() {
                Some(command) => (Stage::Put, command),
                None => return Step { cue, report: Some(Report { request: plan.request, ended: Ended::Done }), send: None },
            },
            Some(failure) => {
                // No cursor or item change can signal a refusal before the lift.
                // A retired stash plan already returned above.
                if failure == Failure::CantDoThat
                    && plan.stage == Stage::PickUp
                    && matches!(plan.current, ItemCommand::UnequipToCursor { .. })
                    && let Request::Stash(request) = plan.request
                    && let Some(opened) = self.stash_generation
                {
                    let serial = self.stash_unequip_refusal.map_or(1, |(n, ..)| n.wrapping_add(1));
                    self.stash_unequip_refusal = Some((serial, opened, request));
                }
                let restore = match plan.stage {
                    Stage::Put if !plan.restored => self.restore_command(&plan, items),
                    _ => None,
                };
                let Some(command) = restore else {
                    return Step { cue, report: Some(self.failed(&plan, failure)), send: None };
                };
                plan.restored = true;
                plan.rest.clear();
                (Stage::Restore, command)
            }
        };
        // Recheck the ordinary bag cell immediately before the post-pickup write or its restore.
        if let Some(TorsoContinuation::Lifting(birth)) = plan.torso
            && let (Stage::Put, ItemCommand::EquipCursorItem { loc: BodyLoc::Torso, .. }) = next
        {
            (plan.stage, plan.current) = next;
            plan.torso = Some(TorsoContinuation::Checking {
                birth, deadline: now_ms.saturating_add(d2_gs::item_commands::CONFIRM_TIMEOUT_MS),
            });
            self.plan = Some(plan);
            return Step { cue, ..Step::default() };
        }
        // The equipment, ground, trade, and storage routes keep their own commands.
        let birth = match (next.0, plan.request) {
            (Stage::Put, Request::Move(m)) if matches!(m.to, Location::Bag { .. })
                && matches!(next.1, ItemCommand::PlaceCursorItem { page: StoragePage::Inventory, .. }) =>
            {
                picked.map(|pickup| pickup.birth.into())
            }
            (Stage::Restore, _) => attempted.map(|pending| pending.drop.birth()),
            _ => None,
        };
        if let Some(birth) = birth {
            let Some(drop) = BagDrop::for_command(birth, next.1).filter(|drop| drop.admit(items, self.guard.cursor()).is_some()) else {
                (plan.stage, plan.current) = next;
                let failure = failure.unwrap_or(Failure::BagDestinationChanged);
                return Step { report: Some(self.failed(&plan, failure)), cue, send: None };
            };
            plan.bag_drop = Some(bag_drop::Pending { drop, written: false });
        }
        match self.request_guard(next.1, now_ms, None) {
            Ok(send) => {
                (plan.stage, plan.current) = (next.0, send);
                self.plan = Some(plan);
                Step { send: Some(send), cue, report: None }
            }
            Err(refusal) => {
                let report = match failure {
                    Some(f) => self.failed(&plan, f),
                    None => {
                        (plan.stage, plan.current) = (next.0, next.1);
                        self.failed(&plan, Failure::Refused(refusal))
                    }
                };
                Step { cue, report: Some(report), send: None }
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Installed item rules: belt facts (`belt_commands::ItemFacts`) and equip requirements, read once per session.
// ---------------------------------------------------------------------------------------------------------------

pub const ITEMTYPES: &str = "data/global/excel/itemtypes.txt";
pub const PLAYERCLASS: &str = "data/global/excel/playerclass.txt";
pub const BELTS: &str = "data/global/excel/belts.txt";
pub const CHARSTATS: &str = "data/global/excel/charstats.txt";

/// Why an equip is kept local. Nothing was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EquipRefusal {
    /// No installed item tables (no game files).
    NoTables,
    /// LiveItems has no such item.
    UnknownItem,
    /// Magic, set, rare, unique, crafted, tempered or an unread quality: affixes and the quality row add level and
    /// attribute requirements the client does not compute.
    QualityRequirements(Option<ItemQuality>),
    /// A runeword: its requirements are not computed here.
    Runeword,
    TorsoOccupied,
    /// Socketed, and the filled count or one of the socketed items is not known.
    SocketsUnknown,
    /// A socketed item (by unit id) without a known level requirement (jewel, unknown code or quality).
    SocketedRequirementUnknown(u32),
    /// No items table row for the base code, an unknown item type, or a requirement cell that is not a number.
    RequirementUnknown,
    /// A class item and the character's class is not published.
    ClassUnknown,
    /// Another class's item.
    WrongClass,
    /// Level, strength or dexterity not published yet.
    StatsUnknown,
    LevelTooLow { need: u32, have: u32 },
    StrengthTooLow { need: u32, have: u32 },
    DexterityTooLow { need: u32, have: u32 },
}

/// The local character's published values the requirements are compared with (`PlayerHud`: class, attributes 12,
/// 0 and 2). HYPOTHESIS (as in `skill_packets`): the 0x1D..0x1F values are the base values while the server compares
/// totals, so with no negative item bonus the check here can only be stricter than the server's.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PlayerStats {
    pub class: Option<u8>,
    pub level: Option<u32>,
    pub strength: Option<u32>,
    pub dexterity: Option<u32>,
}

/// One base row of weapons.txt / armor.txt / misc.txt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct BaseRow {
    /// `type`, `type2` (lower case; empty when blank).
    types: [String; 2],
    /// `invwidth` x `invheight`.
    size: Option<[u8; 2]>,
    level: Option<u32>,
    strength: Option<u32>,
    dexterity: Option<u32>,
    /// `belt`: the belts.txt row of a belt (armor.txt).
    belt: Option<usize>,
    /// weapons.txt `2handed` and `1or2handed`. Armor and misc rows default to `Some(false)`.
    /// A nonnumeric weapon cell gives `None`.
    two_handed: Option<bool>,
    one_or_two: Option<bool>,
}

/// One itemtypes.txt row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct TypeRow {
    beltable: bool,
    torso_only: bool,
    /// `Class` (lower case; empty for every class).
    class: String,
    equiv: [String; 2],
    /// Lowercase `Shoots` and `Quiver` values, empty when blank.
    shoots: String,
    quiver: String,
}

/// The installed item tables this controller needs. Never fails: an unreadable table or a missing column is listed
/// in [`ItemRules::notes`] and what depends on it stays unknown, so the guards send nothing for it.
///
/// - Items: `weapons.txt`, `armor.txt`, `misc.txt` in this order (the first row with a code wins, like the item
///   catalog): `code`, `type`, `type2`, `invwidth`, `invheight`, `levelreq`, `reqstr`, `reqdex`, `belt`.
/// - `itemtypes.txt`: `Code`, `Equiv1`, `Equiv2`, `Beltable`, `Class`.
/// - `playerclass.txt` `Code` in row order without the empty divider row: the row position is the class id the
///   server sends (ama 0 .. ass 6).
/// - `belts.txt` `numboxes` (640x480 block) through `d2r_ui::belt_panel::BeltTable`.
///
/// Numbers: an empty cell is 0 (the game's table loader reads empty numbers as 0); a value that is not a number is
/// unknown. STATIC (installed headers read 2026-11-27, current install): every column above is present.
#[derive(Clone, Debug, Default)]
pub struct ItemRules {
    bases: HashMap<String, BaseRow>,
    types: HashMap<String, TypeRow>,
    classes: Vec<String>,
    two_handed_offhand_restrict: Vec<String>,
    belts: Option<BeltTable>,
    notes: Vec<String>,
}

struct Tsv<'a> {
    head: Vec<String>,
    rows: Vec<Vec<&'a str>>,
}

impl<'a> Tsv<'a> {
    fn parse(text: &'a str) -> Self {
        let mut lines = text.lines();
        let head = lines
            .next()
            .unwrap_or_default()
            .trim_start_matches('\u{feff}')
            .split('\t')
            .map(|h| h.trim().to_ascii_lowercase())
            .collect();
        Self { head, rows: lines.map(|l| l.split('\t').collect()).collect() }
    }
    fn col(&self, name: &str) -> Option<usize> {
        self.head.iter().position(|h| h.eq_ignore_ascii_case(name))
    }
}

fn cell<'a>(row: &[&'a str], col: Option<usize>) -> &'a str {
    col.and_then(|c| row.get(c)).map_or("", |v| v.trim())
}

/// `None` for an absent column or a value that is not a number; an empty cell is 0.
fn number(row: &[&str], col: Option<usize>) -> Option<u32> {
    col?;
    match cell(row, col) {
        "" => Some(0),
        v => v.parse().ok(),
    }
}

impl ItemRules {
    /// Reads the tables from the installed storage.
    pub fn load(files: &dyn CatalogFiles) -> Self {
        let read = |rel: &str| files.read(rel).map(|b| String::from_utf8_lossy(&b).into_owned());
        let texts: Vec<(&str, Result<String, String>)> =
            [WEAPONS, ARMOR, MISC, ITEMTYPES, PLAYERCLASS, BELTS].into_iter().map(|rel| (rel, read(rel))).collect();
        let mut notes = Vec::new();
        let get = |i: usize| texts[i].1.as_deref().ok();
        for (rel, text) in &texts {
            if let Err(e) = text {
                notes.push(format!("{rel}: {e}"));
            }
        }
        let charstats = read(CHARSTATS).ok();
        let mut rules = Self::parse_with_charstats([get(0), get(1), get(2)], get(3), get(4), get(5), charstats.as_deref());
        notes.append(&mut rules.notes);
        rules.notes = notes;
        rules
    }

    /// Builds the rules from table texts (`None` = unreadable). `items` = weapons, armor, misc.
    pub fn parse(items: [Option<&str>; 3], itemtypes: Option<&str>, playerclass: Option<&str>, belts: Option<&str>) -> Self {
        Self::parse_with_charstats(items, itemtypes, playerclass, belts, None)
    }

    /// Builds the rules from table texts including optional `charstats.txt`.
    pub fn parse_with_charstats(
        items: [Option<&str>; 3],
        itemtypes: Option<&str>,
        playerclass: Option<&str>,
        belts: Option<&str>,
        charstats: Option<&str>,
    ) -> Self {
        let mut rules = Self::default();
        for (rel, text) in [WEAPONS, ARMOR, MISC].into_iter().zip(items) {
            let Some(text) = text else { continue };
            let t = Tsv::parse(text);
            let Some(code) = t.col("code") else {
                rules.notes.push(format!("{rel}: no code column"));
                continue;
            };
            let c = |n: &str| t.col(n);
            let (type1, type2, w, h, level, strength, dexterity, belt) =
                (c("type"), c("type2"), c("invwidth"), c("invheight"), c("levelreq"), c("reqstr"), c("reqdex"), c("belt"));
            let (two, one_or_two) = (c("2handed"), c("1or2handed"));
            let hand = |col: Option<usize>, row: &[&str]| match col {
                Some(_) => number(row, col).map(|v| v != 0),
                None if rel == WEAPONS => None,
                None => Some(false),
            };
            for (name, col) in [("type", type1), ("invwidth", w), ("invheight", h), ("levelreq", level), ("reqstr", strength), ("reqdex", dexterity)] {
                if col.is_none() {
                    rules.notes.push(format!("{rel}: no {name} column, its items stay unknown for it"));
                }
            }
            for row in &t.rows {
                let key = cell(row, Some(code)).to_ascii_lowercase();
                if key.is_empty() || rules.bases.contains_key(&key) {
                    continue;
                }
                let size = match (number(row, w), number(row, h)) {
                    (Some(w), Some(h)) => u8::try_from(w).ok().zip(u8::try_from(h).ok()).map(|(w, h)| [w, h]),
                    _ => None,
                };
                let base = BaseRow {
                    types: [cell(row, type1).to_ascii_lowercase(), cell(row, type2).to_ascii_lowercase()],
                    size,
                    level: number(row, level),
                    strength: number(row, strength),
                    dexterity: number(row, dexterity),
                    belt: cell(row, belt).parse().ok(),
                    two_handed: hand(two, row),
                    one_or_two: hand(one_or_two, row),
                };
                rules.bases.insert(key, base);
            }
        }
        if let Some(text) = itemtypes {
            let t = Tsv::parse(text);
            match (t.col("code"), t.col("beltable")) {
                (Some(code), Some(beltable)) => {
                    let (class, e1, e2) = (t.col("class"), t.col("equiv1"), t.col("equiv2"));
                    let (body, loc1, loc2) = (t.col("body"), t.col("bodyloc1"), t.col("bodyloc2"));
                    let (shoots, quiver) = (t.col("shoots"), t.col("quiver"));
                    if class.is_none() {
                        rules.notes.push(format!("{ITEMTYPES}: no Class column, class items stay unknown"));
                    }
                    for row in &t.rows {
                        let key = cell(row, Some(code)).to_ascii_lowercase();
                        if key.is_empty() {
                            continue;
                        }
                        let class = if class.is_some() { cell(row, class).to_ascii_lowercase() } else { "?".to_owned() };
                        let row = TypeRow {
                            beltable: number(row, Some(beltable)).unwrap_or(0) != 0,
                            torso_only: number(row, body) == Some(1) && cell(row, loc1).eq_ignore_ascii_case("tors")
                                && cell(row, loc2).eq_ignore_ascii_case("tors"),
                            class,
                            equiv: [cell(row, e1).to_ascii_lowercase(), cell(row, e2).to_ascii_lowercase()],
                            shoots: cell(row, shoots).to_ascii_lowercase(),
                            quiver: cell(row, quiver).to_ascii_lowercase(),
                        };
                        rules.types.entry(key).or_insert(row);
                    }
                }
                _ => rules.notes.push(format!("{ITEMTYPES}: no Code or Beltable column")),
            }
        }
        if let Some(text) = playerclass {
            let t = Tsv::parse(text);
            match t.col("code") {
                Some(code) => {
                    rules.classes = t.rows.iter().map(|r| cell(r, Some(code)).to_ascii_lowercase()).filter(|c| !c.is_empty()).collect();
                }
                None => rules.notes.push(format!("{PLAYERCLASS}: no Code column")),
            }
        }
        if let Some(text) = belts {
            match BeltTable::parse(text) {
                Ok(table) => rules.belts = Some(table),
                Err(e) => rules.notes.push(format!("{BELTS}: {e}")),
            }
        }
        if let Some(text) = charstats {
            let t = Tsv::parse(text);
            if let (Some(class_col), Some(restrict_col)) = (t.col("class"), t.col("twohandedoffhandrestrictitemtype")) {
                rules.two_handed_offhand_restrict = t
                    .rows
                    .iter()
                    .filter(|r| {
                        let name = cell(r, Some(class_col));
                        !name.is_empty() && !name.eq_ignore_ascii_case("expansion")
                    })
                    .map(|r| cell(r, Some(restrict_col)).to_ascii_lowercase())
                    .collect();
            }
        }
        rules
    }

    fn two_handed_offhand_restrict(&self, class: u8) -> Option<&str> {
        self.two_handed_offhand_restrict
            .get(usize::from(class))
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }

    /// Unreadable tables and missing columns.
    pub fn notes(&self) -> &[String] {
        &self.notes
    }

    pub(crate) fn torso_only(&self, type_code: &str) -> bool {
        self.types.get(type_code).is_some_and(|kind| kind.torso_only)
    }

    /// `levelreq`, `reqstr`, `reqdex` of the
    /// base row of `code`, the cells `equip_check` reads (a field `None`: not a number or no column); `None`: no row.
    pub fn requirement_cells(&self, code: &str) -> Option<[Option<u32>; 3]> {
        self.bases.get(code).map(|b| [b.level, b.strength, b.dexterity])
    }

    /// The playerclass.txt `Code` of a class id (`PlayerStats::class`), as `equip_check` compares it.
    pub fn class_code(&self, id: u8) -> Option<&str> {
        self.classes.get(usize::from(id)).map(String::as_str)
    }

    /// The class `equip_check` requires for the base
    /// row of `code` ([`ItemRules::item_class`]): `Some(Some(class))` a class item, `Some(None)` every class, `None` not
    /// known (no row, an unknown type or no `Class` column).
    pub fn class_requirement(&self, code: &str) -> Option<Option<&str>> {
        self.bases.get(code).and_then(|b| self.item_class(b).ok())
    }

    fn base(&self, item: &LiveItem) -> Option<&BaseRow> {
        self.bases.get(item.code.as_ref()?.as_str())
    }

    /// The base item's `type` and `type2` codes and all their itemtypes.txt `Equiv` parents.
    /// `None` when a type row is missing.
    fn type_chain(&self, base: &BaseRow) -> Option<HashSet<String>> {
        let mut todo: Vec<&str> = base.types.iter().map(String::as_str).filter(|t| !t.is_empty()).collect();
        let mut seen = HashSet::new();
        while let Some(code) = todo.pop() {
            if !seen.insert(code.to_owned()) {
                continue;
            }
            let row = self.types.get(code)?;
            todo.extend(row.equiv.iter().map(String::as_str).filter(|e| !e.is_empty()));
        }
        (!seen.is_empty()).then_some(seen)
    }

    pub(crate) fn is_weapon(&self, code: &str) -> Option<bool> {
        Some(self.type_chain(self.bases.get(code)?)?.contains("weap"))
    }

    /// Legacy hand compatibility for `class`, with D2R parity unverified. Launchers pair with their
    /// own ammunition (`Shoots` in the other's type chain). Other quivers fail. Two-handed weapons
    /// require both hands except `1or2handed` for Barbarians. Only Barbarians and Assassins with two
    /// `h2h` weapons can dual wield. Otherwise exactly one item must be a weapon. Missing facts give `None`.
    pub fn hands_compatible(&self, a: &LiveItem, b: &LiveItem, class: Option<u8>) -> Option<bool> {
        const BARBARIAN: u8 = 4;
        const ASSASSIN: u8 = 6;
        let (base_a, base_b) = (self.base(a)?, self.base(b)?);
        let (chain_a, chain_b) = (self.type_chain(base_a)?, self.type_chain(base_b)?);
        let primary = |base: &BaseRow| self.types.get(&base.types[0]);
        let (type_a, type_b) = (primary(base_a)?, primary(base_b)?);
        if (!type_a.shoots.is_empty() && chain_b.contains(&type_a.shoots)) || (!type_b.shoots.is_empty() && chain_a.contains(&type_b.shoots)) {
            return Some(true);
        }
        if !type_a.quiver.is_empty() || !type_b.quiver.is_empty() {
            return Some(false);
        }
        let two = |base: &BaseRow| -> Option<bool> {
            Some(match (base.two_handed?, base.one_or_two?) {
                (false, _) => false,
                (true, false) => true,
                (true, true) => class? != BARBARIAN,
            })
        };
        let (two_a, two_b) = (two(base_a)?, two(base_b)?);
        if two_a || two_b {
            let allows_pair = |weap: &HashSet<String>, other: &HashSet<String>| -> Option<bool> {
                if !weap.contains("mele") {
                    return Some(false);
                }
                match class {
                    Some(c) => Some(self.two_handed_offhand_restrict(c).is_some_and(|r| other.contains(r))),
                    None if self.two_handed_offhand_restrict.iter().any(|r| !r.is_empty() && other.contains(r)) => None,
                    None => Some(false),
                }
            };
            return match (two_a, two_b) {
                (true, false) => allows_pair(&chain_a, &chain_b),
                (false, true) => allows_pair(&chain_b, &chain_a),
                _ => Some(false),
            };
        }
        let (weapon_a, weapon_b) = (chain_a.contains("weap"), chain_b.contains("weap"));
        Some(match (weapon_a, weapon_b) {
            (true, true) => match class? {
                BARBARIAN => true,
                ASSASSIN => chain_a.contains("h2h") && chain_b.contains("h2h"),
                _ => false,
            },
            (true, false) | (false, true) => true,
            (false, false) => false,
        })
    }

    /// The belt guard's facts of one item: beltable from the itemtypes row of its first type
    /// (`belt_commands::beltable_types`), size from its row, the
    /// installed `useable` flag as LiveItems resolves it, and the page of a stored item of the local player.
    /// `local` is the caller's `LiveItems::is_local` verdict ([`Self::belt_facts_of`]): a 0x9C stored item
    /// (`Holder::Own`) and a 0x9D stored item whose owner is the local player (`Holder::Unit { 0, id }`) both count.
    /// A 0x9D action 5 can update a stored item in place, with the player as owner and the page
    /// in the stored location. D2R parity remains unverified.
    pub fn belt_facts(&self, item: Option<&LiveItem>, useable: Option<bool>, local: bool) -> ItemFacts {
        let Some(item) = item else { return ItemFacts::default() };
        let base = self.base(item);
        let beltable = base.filter(|b| !b.types[0].is_empty()).and_then(|b| self.types.get(&b.types[0])).map(|t| t.beltable);
        let stored_page = match (local, item.place) {
            (true, Place::Bag { .. }) => Some(0),
            (true, Place::Cube { .. }) => Some(3),
            (true, Place::Stash { .. }) => Some(4),
            _ => None,
        };
        ItemFacts { beltable, size: base.and_then(|b| b.size), useable, stored_page }
    }

    /// [`Self::belt_facts`] of the live item `id`: its installed `useable` flag and whether it is the local
    /// player's (`LiveItems::is_local`, so an unknown local id counts only 0x9C items).
    pub fn belt_facts_of(&self, items: &LiveItems, id: u32) -> ItemFacts {
        let item = items.get(id);
        self.belt_facts(item, items.usable(id), item.is_some_and(|i| items.is_local(i)))
    }

    /// belts.txt `numboxes` for the equipped belt (`belt` = the character's body location 8 item, `None` = no belt:
    /// the default row). `None` when the tables do not give a size.
    pub fn belt_boxes(&self, belt: Option<&LiveItem>) -> Option<u8> {
        let table = self.belts.as_ref()?;
        let belt_type = match belt {
            None => None,
            Some(b) => Some(self.base(b)?.belt?),
        };
        Some(table.boxes(belt_type)).filter(|&n| n > 0)
    }

    /// The class code of a class item (`Class` of its types or their `Equiv` parents), `None` for every class.
    fn item_class<'s>(&'s self, base: &'s BaseRow) -> Result<Option<&'s str>, EquipRefusal> {
        let mut todo: Vec<&str> = base.types.iter().map(String::as_str).filter(|t| !t.is_empty()).collect();
        if todo.is_empty() {
            return Err(EquipRefusal::RequirementUnknown);
        }
        let mut seen = HashSet::new();
        let mut class: Option<&str> = None;
        while let Some(code) = todo.pop() {
            if !seen.insert(code) {
                continue;
            }
            let row = self.types.get(code).ok_or(EquipRefusal::RequirementUnknown)?;
            match row.class.as_str() {
                "" => {}
                "?" => return Err(EquipRefusal::RequirementUnknown),
                c if class.is_none_or(|k| k == c) => class = Some(c),
                _ => return Err(EquipRefusal::RequirementUnknown),
            }
            todo.extend(row.equiv.iter().map(String::as_str).filter(|e| !e.is_empty()));
        }
        Ok(class)
    }

    /// Check the local character's equip requirements against the installed tables:
    /// - only identified inferior, normal and superior items (no affix, quality row or runeword requirements);
    /// - a socketed item needs its filled count (`sockets_filled` from its last complete item packet) and every
    ///   socketed item (`socketed`, the LiveItems items with `Place::Socket` of this item) of normal-like quality with
    ///   a known `levelreq`; the highest level requirement applies;
    /// - `levelreq` <= level, `reqstr` <= strength, `reqdex` <= dexterity, and a class item only for its class.
    ///
    /// Ethereal items need 10 less strength and dexterity on the server; the full value is checked here (stricter).
    pub fn equip_check(&self, item: &LiveItem, socketed: &[&LiveItem], sockets_filled: Option<u8>, player: PlayerStats) -> Result<(), EquipRefusal> {
        use EquipRefusal as R;
        let plain = |q: Option<ItemQuality>| matches!(q, Some(ItemQuality::Inferior | ItemQuality::Normal | ItemQuality::Superior));
        if !plain(item.quality) {
            return Err(R::QualityRequirements(item.quality));
        }
        let flags = item.flags.ok_or(R::RequirementUnknown)?;
        // Require the identified flag even for plain items.
        if !flags.has(ItemFlags::IDENTIFIED) {
            return Err(R::RequirementUnknown);
        }
        if flags.has(ItemFlags::RUNEWORD) {
            return Err(R::Runeword);
        }
        let base = self.base(item).ok_or(R::RequirementUnknown)?;
        let (mut level, strength, dexterity) = match (base.level, base.strength, base.dexterity) {
            (Some(l), Some(s), Some(d)) => (l, s, d),
            _ => return Err(R::RequirementUnknown),
        };
        if flags.has(ItemFlags::SOCKETED) {
            let filled = sockets_filled.ok_or(R::SocketsUnknown)?;
            if socketed.len() != usize::from(filled) {
                return Err(R::SocketsUnknown);
            }
            for child in socketed {
                let need = if plain(child.quality) { self.base(child).and_then(|b| b.level) } else { None };
                level = level.max(need.ok_or(R::SocketedRequirementUnknown(child.id))?);
            }
        }
        if let Some(class) = self.item_class(base)? {
            let own = player.class.ok_or(R::ClassUnknown)?;
            if self.classes.get(usize::from(own)).map(String::as_str) != Some(class) {
                return Err(R::WrongClass);
            }
        }
        let eth_reduction = if flags.ethereal() && crate::live_items::broken_equip_on() { 10 } else { 0 };
        let strength = strength.saturating_sub(eth_reduction);
        let dexterity = dexterity.saturating_sub(eth_reduction);
        let have = |v: Option<u32>| v.ok_or(R::StatsUnknown);
        let (lvl, st, dx) = (have(player.level)?, have(player.strength)?, have(player.dexterity)?);
        if level > lvl {
            return Err(R::LevelTooLow { need: level, have: lvl });
        }
        if strength > st {
            return Err(R::StrengthTooLow { need: strength, have: st });
        }
        if dexterity > dx {
            return Err(R::DexterityTooLow { need: dexterity, have: dx });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    //! Hand-built server item headers in the 1.14d layout (no capture), decoded by
    //! `d2_items::items::decode_item_packet`. The steps are the plans `LiveItems::plan_move` returns
    //! (its own tests cover the planning); an empty `LiveItems` stands for "no free bag cell".
    use super::*;
    use d2_gs::item_commands::CONFIRM_TIMEOUT_MS;
    use d2_items::items::decode_item_packet;

    const ME: u32 = 7;
    const SWORD: u32 = 0x40;
    /// An equip gate that allows everything (these tests cover the sequencing).
    const ANY: fn(u32) -> Result<(), EquipRefusal> = |_| Ok(());
    const AXE: u32 = 0x41;

    fn decoded_item(opcode: u8, action: u8, id: u32, tail: &[u8]) -> WorldEvent {
        let mut b = vec![opcode, action, 0, 0];
        b.extend(id.to_le_bytes());
        if opcode == 0x9D {
            b.push(0);
            b.extend(ME.to_le_bytes());
        }
        b.extend_from_slice(tail);
        b[2] = b.len() as u8;
        let (packet, _) = decode_item_packet(&b).expect("header").expect("whole packet");
        WorldEvent::Item(packet)
    }
    fn item(opcode: u8, action: u8, id: u32) -> WorldEvent {
        decoded_item(opcode, action, id, &[0; 4])
    }

    fn body_item(action: u8, id: u32, mode: u8, loc: u8) -> WorldEvent {
        let prefix = (101u64 << 32) | (u64::from(mode) << 42) | (u64::from(loc) << 45);
        decoded_item(0x9D, action, id, &prefix.to_le_bytes())
    }

    /// The server's 0x9C PutInContainer for a stored item at inventory cell (x, y): a 0x18 place is confirmed only by
    /// its stored mode, page and cell (`item_commands` explicit-cell path), so a header-only packet does not answer it.
    fn placed(id: u32, x: u8, y: u8) -> WorldEvent {
        use d2_items::items::{BodyLoc as WireLoc, InvPage, ItemAction, ItemBits, ItemLocation, ItemMode, ItemPacket};
        let item = ItemBits {
            mode: Some(ItemMode::Stored),
            location: Some(ItemLocation::Stored { body_loc: WireLoc::None, x, y, page: Some(InvPage::Inventory) }),
            ..ItemBits::default()
        };
        WorldEvent::Item(ItemPacket { opcode: 0x9C, action: ItemAction::PutInContainer, length: 0, component: 0, item_id: id, owner: None, item })
    }
    fn ready(live: &LiveItems) -> InventoryActions {
        let mut a = InventoryActions::new();
        a.set_player(ME);
        let join = a.on_world_event(&item(0x9C, 0x04, SWORD), live, 0);
        assert_eq!(join, Step::default(), "join-time item packet: no cue, nothing to send");
        a
    }
    const BAG0: Location = Location::Bag { column: 0, row: 0 };
    const BAG5: Location = Location::Bag { column: 5, row: 2 };
    const RARM: Location = Location::Equipment(4);
    fn mv(from: Location, to: Location) -> Request {
        Request::Move(MoveRequest { item_id: SWORD, from, to })
    }
    fn pick(id: u32) -> ItemCommand {
        ItemCommand::PickUpStoredItem { item: ItemGuid(id) }
    }
    fn place(id: u32, x: u32, y: u32) -> ItemCommand {
        ItemCommand::PlaceCursorItem { item: ItemGuid(id), cell: GridCell { x, y }, page: StoragePage::Inventory }
    }
    fn equip(id: u32) -> ItemCommand {
        ItemCommand::EquipCursorItem { item: ItemGuid(id), loc: BodyLoc::RightArm }
    }

    #[test]
    fn planned_steps_go_out_one_per_confirmation() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let s = a.start(mv(BAG0, RARM), vec![pick(SWORD), equip(SWORD)], 0).unwrap();
        assert_eq!(s.send, Some(pick(SWORD)));
        assert_eq!(a.start(mv(BAG0, RARM), vec![pick(SWORD)], 1), Err(Rejected::Busy));
        assert_eq!(a.tick(&live, 10), Step::default());
        let s = a.on_world_event(&item(0x9D, 0x05, SWORD), &live, 20);
        assert_eq!((s.send, s.cue, s.report), (Some(equip(SWORD)), Some(SoundCue::PickUp), None));
        let s = a.on_world_event(&body_item(0x06, SWORD, 1, 4), &live, 30);
        assert_eq!((s.send, s.cue), (None, Some(SoundCue::Equip)));
        assert_eq!(s.report.unwrap().ended, Ended::Done);
        assert!(!a.busy());
        assert_eq!(a.guard().equipped(BodyLoc::RightArm), Some(ItemGuid(SWORD)));

        // Back to the bag: 0x1C, then 0x18.
        let unequip = ItemCommand::UnequipToCursor { loc: BodyLoc::RightArm };
        let s = a.start(mv(RARM, BAG5), vec![unequip, place(SWORD, 5, 2)], 40).unwrap();
        assert_eq!(s.send, Some(unequip));
        let s = a.on_world_event(&item(0x9D, 0x08, SWORD), &live, 50);
        assert_eq!(s.send, Some(place(SWORD, 5, 2)));
        let s = a.on_world_event(&placed(SWORD, 5, 2), &live, 60);
        assert_eq!((s.cue, s.report.unwrap().ended), (Some(SoundCue::Place), Ended::Done));
    }

    #[test]
    fn swap_into_an_occupied_slot_places_the_displaced_item() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        // The axe is equipped in the right arm.
        let _ = a.on_world_event(&item(0x9C, 0x04, AXE), &live, 0);
        let _ = a.start(Request::Move(MoveRequest { item_id: AXE, from: BAG5, to: RARM }), vec![pick(AXE), equip(AXE)], 0);
        let _ = a.on_world_event(&item(0x9D, 0x05, AXE), &live, 1);
        let _ = a.on_world_event(&body_item(0x06, AXE, 1, 4), &live, 2);
        assert_eq!(a.guard().equipped(BodyLoc::RightArm), Some(ItemGuid(AXE)));

        let swap = ItemCommand::SwapCursorWithBody { item: ItemGuid(SWORD), loc: BodyLoc::RightArm };
        let s = a.start(mv(BAG0, RARM), vec![pick(SWORD), swap, place(AXE, 0, 0)], 10).unwrap();
        assert_eq!(s.send, Some(pick(SWORD)));
        assert_eq!(a.on_world_event(&item(0x9D, 0x05, SWORD), &live, 11).send, Some(swap));
        // Both local replies must show the expected destination before placing the displaced axe.
        assert_eq!(a.on_world_event(&body_item(0x09, SWORD, 1, 5), &live, 11), Step::default());
        assert_eq!(a.guard().equipped(BodyLoc::LeftArm), Some(ItemGuid(SWORD)));
        assert_eq!(a.on_world_event(&body_item(0x09, AXE, 1, 4), &live, 12), Step::default());
        assert!(a.busy());
        assert_eq!(a.on_world_event(&body_item(0x09, SWORD, 1, 4), &live, 12), Step::default());
        let s = a.on_world_event(&body_item(0x09, AXE, 4, 0), &live, 13);
        assert_eq!((s.send, s.cue), (Some(place(AXE, 0, 0)), Some(SoundCue::Equip)));
        assert_eq!(a.cursor(), Cursor::Holding(ItemGuid(AXE)));
        let s = a.on_world_event(&placed(AXE, 0, 0), &live, 14);
        assert_eq!(s.report.unwrap().ended, Ended::Done);
        assert_eq!((a.cursor(), a.guard().equipped(BodyLoc::RightArm)), (Cursor::Empty, Some(ItemGuid(SWORD))));
    }

    /// A move ending at 0x1D completes once the old item reaches the
    /// server's cursor; it stays there (no restore, no third command).
    #[test]
    fn a_move_ending_at_the_body_swap_leaves_the_old_item_on_the_cursor() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let _ = a.on_world_event(&item(0x9C, 0x04, AXE), &live, 0);
        let _ = a.start(Request::Move(MoveRequest { item_id: AXE, from: BAG5, to: RARM }), vec![pick(AXE), equip(AXE)], 0);
        let _ = a.on_world_event(&item(0x9D, 0x05, AXE), &live, 1);
        let _ = a.on_world_event(&body_item(0x06, AXE, 1, 4), &live, 2);
        assert_eq!(a.guard().equipped(BodyLoc::RightArm), Some(ItemGuid(AXE)));

        let swap = ItemCommand::SwapCursorWithBody { item: ItemGuid(SWORD), loc: BodyLoc::RightArm };
        let s = a.start(mv(BAG0, RARM), vec![pick(SWORD), swap], 10).unwrap();
        assert_eq!(s.send, Some(pick(SWORD)));
        assert_eq!(a.on_world_event(&item(0x9D, 0x05, SWORD), &live, 11).send, Some(swap));
        let _ = a.on_world_event(&body_item(0x09, SWORD, 1, 5), &live, 11);
        let _ = a.on_world_event(&body_item(0x09, AXE, 1, 4), &live, 12);
        let _ = a.on_world_event(&body_item(0x09, SWORD, 1, 4), &live, 12);
        let s = a.on_world_event(&body_item(0x09, AXE, 4, 0), &live, 13);
        assert_eq!(s.send, None, "no third command");
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert!(!a.busy());
        assert_eq!((a.cursor(), a.guard().equipped(BodyLoc::RightArm)), (Cursor::Holding(ItemGuid(AXE)), Some(ItemGuid(SWORD))));
    }

    #[test]
    fn timed_out_put_restores_the_moved_item_once() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let _ = a.start(mv(BAG0, RARM), vec![pick(SWORD), equip(SWORD)], 0).unwrap();
        let _ = a.on_world_event(&item(0x9D, 0x05, SWORD), &live, 10);
        let s = a.tick(&live, 10 + CONFIRM_TIMEOUT_MS);
        assert_eq!((s.send, s.report), (Some(place(SWORD, 0, 0)), None));
        let s = a.on_world_event(&placed(SWORD, 0, 0), &live, 3_000);
        assert_eq!(s.report.unwrap().ended, Ended::Done, "restore done");
        assert_eq!(a.cursor(), Cursor::Empty);
    }

    #[test]
    fn failed_restore_leaves_the_item_on_the_cursor() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let _ = a.start(mv(BAG0, BAG5), vec![pick(SWORD), place(SWORD, 5, 2)], 0).unwrap();
        let _ = a.on_world_event(&item(0x9D, 0x05, SWORD), &live, 1);
        assert_eq!(a.on_event_message(14, &live, 2).send, Some(place(SWORD, 0, 0)));
        let s = a.on_event_message(14, &live, 3);
        assert_eq!(s.send, None, "one restore only");
        let held = Cursor::Holding(ItemGuid(SWORD));
        let ended = Ended::Failed { stage: Stage::Restore, command: place(SWORD, 0, 0), failure: Failure::CantDoThat, cursor: held };
        assert_eq!(s.report.unwrap().ended, ended);
        // No free cell in an empty LiveItems: nothing is sent.
        assert_eq!(a.return_cursor(&live, 4), Err(Rejected::NoFreeCell));
    }

    #[test]
    fn cant_do_that_on_pick_up_ends_without_a_second_step() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let _ = a.start(mv(BAG0, BAG5), vec![pick(SWORD), place(SWORD, 5, 2)], 0).unwrap();
        let s = a.on_event_message(14, &live, 5);
        assert_eq!((s.send, s.cue), (None, Some(SoundCue::CantDoThat)));
        let ended = Ended::Failed { stage: Stage::PickUp, command: pick(SWORD), failure: Failure::CantDoThat, cursor: Cursor::Empty };
        assert_eq!(s.report.unwrap().ended, ended);
    }

    #[test]
    fn send_error_clears_the_pending_step() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let _ = a.start(mv(BAG0, BAG5), vec![pick(SWORD), place(SWORD, 5, 2)], 0).unwrap();
        let s = a.send_failed();
        let ended = Ended::Failed { stage: Stage::PickUp, command: pick(SWORD), failure: Failure::SendError, cursor: Cursor::Empty };
        assert_eq!(s.report.unwrap().ended, ended);
        assert!(!a.busy());
        assert_eq!(a.tick(&live, 10_000), Step::default(), "no late timeout for the cleared command");
        assert!(a.start(mv(BAG0, BAG5), vec![pick(SWORD)], 1).is_ok(), "a new request can start");
    }

    #[test]
    fn plan_rejections_unknown_items_and_use() {
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let action = Action::MoveItem(MoveRequest { item_id: SWORD, from: BAG0, to: BAG5 });
        assert_eq!(a.on_action(&action, &live, None, 0, &ANY), Err(Rejected::Plan(MoveRejected::UnknownItem)));
        assert_eq!(a.on_action(&Action::UseItem(SWORD), &live, None, 0, &ANY), Err(Rejected::NoPosition));
        let at = Some(Position { x: 100, y: 100 });
        assert_eq!(a.on_action(&Action::UseItem(SWORD), &live, at, 0, &ANY), Err(Rejected::Use(UseRejected::UnknownItem)));
        assert_eq!(a.on_action(&Action::DropGold { amount: 1 }, &live, at, 0, &ANY), Ok(Step::default()));
        assert_eq!(a.start(mv(BAG0, BAG5), vec![pick(0x99)], 0), Err(Rejected::Refused(Refusal::NotStored)));
        assert!(!a.busy());

        let s = a.start(Request::Use { item_id: SWORD }, vec![ItemCommand::UseStoredItem { item: ItemGuid(SWORD), x: 100, y: 100 }], 0).unwrap();
        assert_eq!(s.send, Some(ItemCommand::UseStoredItem { item: ItemGuid(SWORD), x: 100, y: 100 }));
        let s = a.on_item_removed(SWORD, &live, 5);
        assert_eq!((s.cue, s.report.unwrap().ended), (Some(SoundCue::Use), Ended::Done));
    }

    /// Use replies routed as `WorldEvent::ItemUse` (collide; layouts in `item_commands` / `d2gs` fixtures).
    #[test]
    fn interrupted_use_releases_the_plan_and_ignores_late_guid_replies() {
        use d2_gs::d2gs::{Position, decode_world};

        let mut world = crate::world::ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned {
            id: ME, class: 1, name: b"Sage".to_vec(), position: Position { x: 100, y: 100 },
        });
        let mut a = InventoryActions::new();
        a.set_player(world.player_id.unwrap());
        let mut feed = |a: &mut InventoryActions, event: &WorldEvent, now| {
            world.apply(event);
            a.on_world_event(event, &world.items, now)
        };
        let decoded = |bytes: &[u8]| {
            let (event, len) = decode_world(bytes).unwrap().unwrap();
            assert_eq!(len, bytes.len());
            event
        };

        assert_eq!(feed(&mut a, &item(0x9D, 0x04, SWORD), 0), Step::default());
        assert_eq!(feed(&mut a, &item(0x9D, 0x04, AXE), 0), Step::default());
        let old = ItemCommand::UseStoredItem { item: ItemGuid(SWORD), x: 100, y: 100 };
        let next = ItemCommand::UseStoredItem { item: ItemGuid(AXE), x: 100, y: 100 };
        let first = Request::Use { item_id: SWORD };
        assert_eq!(a.start(first, vec![old], 0).unwrap().send, Some(old));
        let quantity = decoded(&[0x3E, 7, 0x80, 0x1A, 0x21, 0, 0]);
        assert_eq!(feed(&mut a, &quantity, 1), Step::default());
        // UpdateStats of the exact item, explicitly owned by another player. The stopped payload is
        // sufficient to decode the owner-qualified header.
        let foreign = decoded(&[0x9D, 0x15, 17, 0, 0x40, 0, 0, 0, 0, 8, 0, 0, 0, 0, 0, 0, 0]);
        let step = feed(&mut a, &foreign, 2);
        assert_eq!(step, Step {
            send: None,
            cue: None,
            report: Some(Report { request: first, ended: Ended::Failed {
                stage: Stage::Use, command: old, failure: Failure::OwnershipLost, cursor: Cursor::Empty,
            }}),
        });
        assert!(!a.busy());

        assert_eq!(a.start(Request::Use { item_id: AXE }, vec![next], 3).unwrap().send, Some(next));
        assert_eq!(feed(&mut a, &quantity, 4), Step::default());
        assert_eq!(feed(&mut a, &decoded(&[0x7C, 4, 0x40, 0, 0, 0]), 5), Step::default());
        assert!(a.busy(), "the old GUID cannot settle another item's request");
        let event = decoded(&[0x9D, 0x05, 21, 0, 0x41, 0, 0, 0, 0, 7, 0, 0, 0, 0x20, 0, 0, 0, 101, 0, 0, 0]);
        let step = feed(&mut a, &event, 6);
        assert_eq!((step.report.unwrap().ended, step.cue), (Ended::Done, Some(SoundCue::Use)));
        assert!(!a.busy());
    }

    #[test]
    fn decoded_use_removal_reports_cursor_transfer_without_a_use_cue() {
        use d2_gs::d2gs::decode_world;

        let live = LiveItems::new(None);
        let mut actions = ready(&live);
        let command = ItemCommand::UseStoredItem { item: ItemGuid(SWORD), x: 100, y: 100 };
        let request = Request::Use { item_id: SWORD };
        assert_eq!(actions.start(request, vec![command], 0).unwrap().send, Some(command));

        let no_body = [0x9D, 0x05, 13, 0, 0x40, 0, 0, 0, 0, 7, 0, 0, 0];
        let (event, _) = decode_world(&no_body).unwrap().unwrap();
        assert_eq!(actions.on_world_event(&event, &live, 1), Step::default());
        assert!(actions.busy());
        assert_eq!(actions.cursor(), Cursor::Empty);

        let mut moved = no_body.to_vec();
        moved.extend(((101u64 << 32) | (4u64 << 42)).to_le_bytes());
        moved[2] = moved.len() as u8;
        let (event, _) = decode_world(&moved).unwrap().unwrap();
        let ended = actions.on_world_event(&event, &live, 2);
        assert_eq!(ended, Step {
            send: None,
            cue: None,
            report: Some(Report { request, ended: Ended::Failed {
                stage: Stage::Use, command, failure: Failure::NotUsed, cursor: Cursor::Holding(ItemGuid(SWORD)),
            }}),
        });
        assert!(!actions.busy());

        let (done, _) = decode_world(&[0x7C, 4, 0x40, 0, 0, 0]).unwrap().unwrap();
        assert_eq!(actions.on_world_event(&done, &live, 3), Step::default());
        assert_eq!(actions.cursor(), Cursor::Holding(ItemGuid(SWORD)));
    }

    /// Use 0x27 on the clicked inventory item only with the targeting item named by 0x3F.
    #[test]
    fn the_targeting_item_is_used_on_the_clicked_item() {
        use d2_gs::item_commands::UseReply;
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let _ = a.on_world_event(&item(0x9C, 0x04, AXE), &live, 0);
        let on = |target, used| Action::UseItemOnItem { target, used };
        assert_eq!(a.on_action(&on(SWORD, AXE), &live, None, 0, &ANY), Err(Rejected::Plan(MoveRejected::Stale)), "nothing targets yet");
        let use_scroll = ItemCommand::UseStoredItem { item: ItemGuid(AXE), x: 100, y: 100 };
        let _ = a.start(Request::Use { item_id: AXE }, vec![use_scroll], 1).unwrap();
        let s = a.on_world_event(&WorldEvent::ItemUse(UseReply::Cursor { item: ItemGuid(AXE), cursor: 3 }), &live, 2);
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(a.targeting(), Some(ItemGuid(AXE)));
        assert_eq!(a.on_action(&on(AXE, AXE), &live, None, 3, &ANY), Err(Rejected::Plan(MoveRejected::Stale)), "the item on itself");
        assert_eq!(a.on_action(&on(SWORD, 0x99), &live, None, 3, &ANY), Err(Rejected::Plan(MoveRejected::Stale)), "another item");
        let s = a.on_action(&on(SWORD, AXE), &live, None, 3, &ANY).unwrap();
        assert_eq!(s.send, Some(ItemCommand::UseItemOnItem { target: ItemGuid(SWORD), used: ItemGuid(AXE) }));
        assert_eq!(a.on_action(&on(SWORD, AXE), &live, None, 4, &ANY), Err(Rejected::Busy));
    }

    #[test]
    fn use_replies_end_the_use_request() {
        use d2_gs::item_commands::{ItemStat, UseReply, CURSOR_CLEAR, STAT_QUANTITY};
        let live = LiveItems::new(None);
        let mut a = ready(&live);
        let use_sword = ItemCommand::UseStoredItem { item: ItemGuid(SWORD), x: 100, y: 100 };
        let reply = |r| WorldEvent::ItemUse(r);

        // Decode 0x3E (GUID 0x40, quantity 2, layer 0) and 0x7C as separate world events.
        let stat = [0x3E, 7, 0x80, 0x1A, 0x21, 0, 0];
        let done = [0x7C, 4, 0x40, 0, 0, 0];
        let (stat_event, stat_len) = d2_gs::d2gs::decode_world(&stat).unwrap().unwrap();
        let (done_event, done_len) = d2_gs::d2gs::decode_world(&done).unwrap().unwrap();
        assert_eq!((stat_len, done_len), (stat.len(), done.len()));
        assert_eq!(stat_event, reply(UseReply::Stat(ItemStat { item: ItemGuid(SWORD), stat: STAT_QUANTITY, value: 2, layer: 0 })));

        let _ = a.start(Request::Use { item_id: SWORD }, vec![use_sword], 0).unwrap();
        assert_eq!(a.on_world_event(&reply(UseReply::Cursor { item: ItemGuid(SWORD), cursor: CURSOR_CLEAR }), &live, 1), Step::default());
        assert_eq!(a.on_world_event(&stat_event, &live, 2), Step::default());
        assert_eq!(a.start(Request::Use { item_id: SWORD }, vec![use_sword], 3), Err(Rejected::Busy));
        let s = a.on_world_event(&done_event, &live, 4);
        assert_eq!((s.cue, s.report.unwrap().ended), (Some(SoundCue::Use), Ended::Done));
        assert_eq!(a.on_world_event(&done_event, &live, 5), Step::default(), "one completion");

        // Identify: 0x3F with an icon confirms without a cue and leaves the item targeting.
        let _ = a.start(Request::Use { item_id: SWORD }, vec![use_sword], 10).unwrap();
        let s = a.on_world_event(&reply(UseReply::Cursor { item: ItemGuid(SWORD), cursor: 3 }), &live, 11);
        assert_eq!((s.cue, s.report.unwrap().ended), (None, Ended::Done));
        assert_eq!(a.targeting(), Some(ItemGuid(SWORD)));

        // Failed spell: 0x7C ends it as NotUsed.
        let _ = a.start(Request::Use { item_id: SWORD }, vec![use_sword], 20).unwrap();
        let s = a.on_world_event(&reply(UseReply::Done(ItemGuid(SWORD))), &live, 21);
        let ended = Ended::Failed { stage: Stage::Use, command: use_sword, failure: Failure::NotUsed, cursor: Cursor::Empty };
        assert_eq!((s.cue, s.report.unwrap().ended), (None, ended));
        assert!(!a.busy());
    }

    // Item rules: synthetic tables in the installed column layout (no game data).
    const WEAPONS_TXT: &str = "name\ttype\ttype2\tcode\treqstr\treqdex\tlevelreq\tinvwidth\tinvheight\n\
        Short Sword\tswor\t\tssd\t\t\t\t1\t3\n\
        Long Sword\tswor\t\tlsd\t55\t39\t\t2\t3\n\
        Eagle Orb\torb\t\tob1\t\t\t\t1\t2\n\
        Odd\tswor\t\todd\tx\t\t\t1\t3\n";
    const ARMOR_TXT: &str = "name\treqstr\treqdex\tlevelreq\tcode\tinvwidth\tinvheight\ttype\ttype2\tbelt\n\
        Sash\t\t\t\tlbl\t2\t1\tbelt\t\t1\n\
        Plated Belt\t60\t\t\thbl\t2\t1\tbelt\t\t5\n";
    const MISC_TXT: &str = "name\tlevelreq\treqstr\treqdex\tcode\tinvwidth\tinvheight\ttype\ttype2\tbelt\n\
        Minor Healing Potion\t\t\t\thp1\t1\t1\thpot\t\t\n\
        Ruby\t15\t\t\tgsr\t1\t1\tgem\t\t\n\
        Jewel\t\t\t\tjew\t1\t1\tjewl\t\t\n";
    const ITEMTYPES_TXT: &str = "ItemType\tCode\tEquiv1\tEquiv2\tBeltable\tClass\n\
        Sword\tswor\tmele\t\t\t\n\
        Melee Weapon\tmele\tweap\t\t\t\n\
        Weapon\tweap\t\t\t\t\n\
        Orb\torb\tweap\t\t\tsor\n\
        Belt\tbelt\t\t\t\t\n\
        Healing Potion\thpot\t\t\t1\t\n\
        Gem\tgem\t\t\t\t\n\
        Jewel\tjewl\t\t\t\t\n";
    const PLAYERCLASS_TXT: &str = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\nNecromancer\tnec\nPaladin\tpal\nBarbarian\tbar\nExpansion\t\nDruid\tdru\nAssassin\tass\n";
    const BELTS_TXT: &str = "name\tnumboxes\nsash\t8\nlight belt\t8\nno belt\t4\nbelt\t12\nheavy belt\t12\nplated belt\t16\nExpansion\t\n";

    fn rules() -> ItemRules {
        ItemRules::parse([Some(WEAPONS_TXT), Some(ARMOR_TXT), Some(MISC_TXT)], Some(ITEMTYPES_TXT), Some(PLAYERCLASS_TXT), Some(BELTS_TXT))
    }

    /// Synthetic hand rules use the installed column layout. A bow shoots `bowq` and a bow quiver
    /// has `Quiver` set to `bow`.
    #[test]
    fn hands_rule_follows_two_handed_launcher_and_class_columns() {
        const W: &str = "name\ttype\ttype2\tcode\t2handed\t1or2handed\tinvwidth\tinvheight\n\
            Short Staff\tstaf\t\tsst\t1\t0\t1\t3\n\
            Bastard Sword\tswor\t\tbsw\t1\t1\t2\t4\n\
            Short Sword\tswor\t\tssd\t0\t0\t1\t3\n\
            Short Bow\tbow\t\tsbw\t1\t0\t2\t3\n\
            Katar\th2h\t\tktr\t0\t0\t1\t3\n\
            Unknown Hands\tswor\t\tunk\t\t\t1\t3\n";
        const A: &str = "name\ttype\ttype2\tcode\tinvwidth\tinvheight\nBuckler\tshie\t\tbuc\t2\t2\n";
        const M: &str = "name\ttype\ttype2\tcode\tinvwidth\tinvheight\nArrows\tbowq\t\taqv\t1\t3\nBolts\txboq\t\tcqv\t1\t3\n";
        const T: &str = "ItemType\tCode\tEquiv1\tEquiv2\tShoots\tQuiver\tBeltable\tClass\n\
            Staff\tstaf\tmele\t\t\t\t\t\n\
            Sword\tswor\tmele\t\t\t\t\t\n\
            Hand to Hand\th2h\tmele\t\t\t\t\tass\n\
            Melee Weapon\tmele\tweap\t\t\t\t\t\n\
            Missile Weapon\tmiss\tweap\t\t\t\t\t\n\
            Weapon\tweap\t\t\t\t\t\t\n\
            Bow\tbow\tmiss\t\tbowq\t\t\t\n\
            Shield\tshie\tarmo\t\t\t\t\t\n\
            Any Armor\tarmo\t\t\t\t\t\t\n\
            Bow Quiver\tbowq\tmisl\t\t\tbow\t\t\n\
            Crossbow Quiver\txboq\tmisl\t\t\txbow\t\t\n\
            Missile\tmisl\t\t\t\t\t\t\n";
        let r = ItemRules::parse([Some(W), Some(A), Some(M)], Some(T), Some(PLAYERCLASS_TXT), Some(BELTS_TXT));
        let it = |code: &str| live(1, code, ItemQuality::Normal, ItemFlags::IDENTIFIED, BAG);
        let pair = |a: &str, b: &str, class: Option<u8>| r.hands_compatible(&it(a), &it(b), class);
        let (sorc, barb, assn) = (Some(1), Some(4), Some(6));
        assert_eq!(pair("sst", "buc", sorc), Some(false), "a two-handed staff pairs with nothing");
        assert_eq!(pair("buc", "sst", sorc), Some(false));
        assert_eq!(pair("bsw", "buc", barb), Some(true), "1or2handed is one-handed for the Barbarian");
        assert_eq!(pair("bsw", "buc", sorc), Some(false));
        assert_eq!(pair("bsw", "buc", None), None, "the class decides");
        assert_eq!(pair("ssd", "buc", sorc), Some(true), "a weapon beside a shield");
        assert_eq!(pair("ssd", "ssd", sorc), Some(false), "two weapons");
        assert_eq!(pair("ssd", "ssd", barb), Some(true), "the Barbarian holds two weapons");
        assert_eq!(pair("ktr", "ktr", assn), Some(true), "the Assassin holds two claws");
        assert_eq!(pair("ktr", "ssd", assn), Some(false));
        assert_eq!(pair("sbw", "aqv", sorc), Some(true), "a bow with its own arrows");
        assert_eq!(pair("aqv", "sbw", sorc), Some(true));
        assert_eq!(pair("sbw", "cqv", sorc), Some(false), "a bow with bolts");
        assert_eq!(pair("ssd", "aqv", sorc), Some(false), "arrows beside a sword");
        assert_eq!(pair("buc", "buc", sorc), Some(false), "two non-weapons");
        // Installed weapons.txt writes a one-handed weapon's 0 as a blank cell (170 rows); a missing column is unknown.
        assert_eq!(pair("unk", "buc", sorc), Some(true), "a blank 2handed cell is one-handed");
        let no_columns = rules();
        let ssd = it("ssd");
        assert_eq!(no_columns.hands_compatible(&ssd, &ssd, barb), None, "weapons.txt without the hand columns");
    }

    #[test]
    fn warlock_two_handed_melee_offhand_restrict_allows_grim_and_qgrm() {
        const W: &str = "name\ttype\ttype2\tcode\t2handed\t1or2handed\tinvwidth\tinvheight\n\
            Short Staff\tstaf\t\tsst\t1\t0\t1\t3\n\
            Bastard Sword\tswor\t\tbsw\t1\t1\t2\t4\n\
            Short Bow\tbow\t\tsbw\t1\t0\t2\t3\n\
            Light Crossbow\txbow\t\tlxb\t1\t0\t2\t3\n\
            Dagger\tknif\t\tdgr\t0\t0\t1\t2\n";
        const A: &str = "name\ttype\ttype2\tcode\tinvwidth\tinvheight\n\
            Buckler\tshie\t\tbuc\t2\t2\n\
            Occult Tome\tgrim\ttier\tv11\t2\t2\n\
            Abyssal Grimoire\tqgrm\t\t@v5\t2\t2\n";
        const M: &str = "name\ttype\ttype2\tcode\tinvwidth\tinvheight\n";
        const T: &str = "ItemType\tCode\tEquiv1\tEquiv2\tShoots\tQuiver\tBeltable\tClass\n\
            Staff\tstaf\tmele\t\t\t\t\t\n\
            Sword\tswor\tmele\t\t\t\t\t\n\
            Knife\tknif\tmele\t\t\t\t\t\n\
            Melee Weapon\tmele\tweap\t\t\t\t\t\n\
            Missile Weapon\tmiss\tweap\t\t\t\t\t\n\
            Weapon\tweap\t\t\t\t\t\t\n\
            Bow\tbow\tmiss\t\tbowq\t\t\t\n\
            Crossbow\txbow\tmiss\t\txboq\t\t\t\n\
            Shield\tshie\tshld\t\t\t\t\t\n\
            Grimoire\tgrim\tshld\twarl\t\t\t\twar\n\
            Sacred Grimoire\tqgrm\tgrim\tct1a\t\t\t\twar\n\
            Warlock Item\twarl\t\t\t\t\t\twar\n\
            Tiered\ttier\t\t\t\t\t\t\n\
            Craftable\tct1a\t\t\t\t\t\t\n\
            Any Shield\tshld\tarmo\t\t\t\t\t\n\
            Any Armor\tarmo\t\t\t\t\t\t\n";
        const CS_WITH_EXP: &str = "class\tTwoHandedOffHandRestrictItemType\n\
            Amazon\t\nSorceress\t\nNecromancer\t\nPaladin\t\nBarbarian\t\nExpansion\t\nDruid\t\nAssassin\t\nWarlock\tgrim\n";
        const CS_NO_EXP: &str = "class\tTwoHandedOffHandRestrictItemType\n\
            Amazon\t\nSorceress\t\nNecromancer\t\nPaladin\t\nBarbarian\t\nDruid\t\nAssassin\t\nWarlock\tgrim\n";
        for cs in [CS_WITH_EXP, CS_NO_EXP] {
            let r = ItemRules::parse_with_charstats([Some(W), Some(A), Some(M)], Some(T), Some(PLAYERCLASS_TXT), Some(BELTS_TXT), Some(cs));
            let it = |code: &str| live(1, code, ItemQuality::Normal, ItemFlags::IDENTIFIED, BAG);
            let pair = |a: &str, b: &str, class: Option<u8>| r.hands_compatible(&it(a), &it(b), class);
            let (sorc, barb, war) = (Some(1), Some(4), Some(7));
            for weap in ["sst", "bsw"] {
                for grim in ["v11", "@v5"] {
                    assert_eq!(pair(weap, grim, war), Some(true), "Warlock {weap} + {grim}");
                    assert_eq!(pair(grim, weap, war), Some(true), "Warlock {grim} + {weap}");
                    assert_eq!(pair(weap, grim, sorc), Some(false), "Sorceress {weap} + {grim}");
                }
            }
            assert_eq!(pair("sst", "v11", barb), Some(false));
            assert_eq!(pair("sst", "v11", None), None);
            assert_eq!(pair("sbw", "v11", war), Some(false));
            assert_eq!(pair("v11", "sbw", war), Some(false));
            assert_eq!(pair("lxb", "@v5", war), Some(false));
            assert_eq!(pair("sst", "buc", war), Some(false));
            assert_eq!(pair("bsw", "buc", war), Some(false));
            assert_eq!(pair("sst", "dgr", war), Some(false));
            assert_eq!(pair("dgr", "@v5", war), Some(true));
            assert_eq!(pair("v11", "@v5", war), Some(false));
        }
    }
    fn live(id: u32, code: &str, quality: ItemQuality, flags: u32, place: Place) -> LiveItem {
        LiveItem {
            id,
            spawn: 0,
            code: d2r_assets::item_catalog::ItemCode::new(code),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(flags)),
            quality: Some(quality),
            quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
            names: d2r_assets::item_catalog::WireNames::NotDecoded,
            personal_name: None,
            runeword: None,
            inv_gfx: None,
            tail: crate::live_items::InstanceTail::NotDecoded,
            compact_gold: d2_items::items::TailField::NotDecoded,
            compact_quest_difficulty: d2_items::items::TailField::NotDecoded,
            place,
            holder: Holder::Own,
            last_action: d2_items::items::ItemAction::PutInContainer,
            last_mode: None,
        }
    }
    const SORC: PlayerStats = PlayerStats { class: Some(1), level: Some(10), strength: Some(50), dexterity: Some(40) };
    const BAG: Place = Place::Bag { x: 0, y: 0 };

    #[test]
    fn equip_check_allows_known_plain_gear_and_keeps_the_rest_local() {
        let r = rules();
        assert!(r.notes().is_empty(), "{:?}", r.notes());
        let id = ItemFlags::IDENTIFIED;
        assert_eq!(r.equip_check(&live(1, "ssd", ItemQuality::Normal, id, BAG), &[], None, SORC), Ok(()));
        assert_eq!(
            r.equip_check(&live(1, "lsd", ItemQuality::Superior, id, BAG), &[], None, SORC),
            Err(EquipRefusal::StrengthTooLow { need: 55, have: 50 })
        );
        assert_eq!(r.equip_check(&live(1, "ob1", ItemQuality::Normal, id, BAG), &[], None, SORC), Ok(()), "sorceress orb");
        let ama = PlayerStats { class: Some(0), ..SORC };
        assert_eq!(r.equip_check(&live(1, "ob1", ItemQuality::Normal, id, BAG), &[], None, ama), Err(EquipRefusal::WrongClass));
        let unknown_class = PlayerStats { class: None, ..SORC };
        assert_eq!(r.equip_check(&live(1, "ob1", ItemQuality::Normal, id, BAG), &[], None, unknown_class), Err(EquipRefusal::ClassUnknown));
        assert_eq!(
            r.equip_check(&live(1, "ssd", ItemQuality::Magic, id, BAG), &[], None, SORC),
            Err(EquipRefusal::QualityRequirements(Some(ItemQuality::Magic)))
        );
        assert_eq!(r.equip_check(&live(1, "ssd", ItemQuality::Normal, id | ItemFlags::RUNEWORD, BAG), &[], None, SORC), Err(EquipRefusal::Runeword));
        assert_eq!(r.equip_check(&live(1, "odd", ItemQuality::Normal, id, BAG), &[], None, SORC), Err(EquipRefusal::RequirementUnknown));
        assert_eq!(r.equip_check(&live(1, "zzz", ItemQuality::Normal, id, BAG), &[], None, SORC), Err(EquipRefusal::RequirementUnknown));
        assert_eq!(r.equip_check(&live(1, "ssd", ItemQuality::Normal, id, BAG), &[], None, PlayerStats::default()), Err(EquipRefusal::StatsUnknown));
    }

    #[test]
    fn equip_check_applies_ethereal_minus_ten_and_allows_broken() {
        let r = rules();
        let eth = ItemFlags::IDENTIFIED | ItemFlags::ETHEREAL;
        // Long Sword base reqstr is 55: non-ethereal fails at 50 Str, ethereal needs 45 Str and passes at 50 Str!
        assert_eq!(r.equip_check(&live(1, "lsd", ItemQuality::Normal, eth, BAG), &[], None, SORC), Ok(()));
        let low = PlayerStats { strength: Some(44), ..SORC };
        assert_eq!(
            r.equip_check(&live(1, "lsd", ItemQuality::Normal, eth, BAG), &[], None, low),
            Err(EquipRefusal::StrengthTooLow { need: 45, have: 44 })
        );
        // Broken item whose requirements are met is equippable (red slot, 0 stats).
        let broken = ItemFlags::IDENTIFIED | ItemFlags::BROKEN;
        assert_eq!(r.equip_check(&live(2, "ssd", ItemQuality::Normal, broken, BAG), &[], None, SORC), Ok(()));
    }

    #[test]
    fn equip_check_takes_the_socketed_items_level() {
        let r = rules();
        let socketed = ItemFlags::IDENTIFIED | ItemFlags::SOCKETED;
        let sword = live(1, "ssd", ItemQuality::Normal, socketed, BAG);
        let ruby = live(2, "gsr", ItemQuality::Normal, 0, Place::Socket { parent: 1 });
        let jewel = live(3, "jew", ItemQuality::Magic, 0, Place::Socket { parent: 1 });
        assert_eq!(r.equip_check(&sword, &[], Some(0), SORC), Ok(()), "empty sockets");
        assert_eq!(r.equip_check(&sword, &[], None, SORC), Err(EquipRefusal::SocketsUnknown));
        assert_eq!(r.equip_check(&sword, &[], Some(1), SORC), Err(EquipRefusal::SocketsUnknown), "child not seen yet");
        assert_eq!(r.equip_check(&sword, &[&ruby], Some(1), SORC), Err(EquipRefusal::LevelTooLow { need: 15, have: 10 }));
        let high = PlayerStats { level: Some(15), ..SORC };
        assert_eq!(r.equip_check(&sword, &[&ruby], Some(1), high), Ok(()));
        assert_eq!(r.equip_check(&sword, &[&ruby, &jewel], Some(2), high), Err(EquipRefusal::SocketedRequirementUnknown(3)));
    }

    #[test]
    fn belt_facts_and_boxes_come_from_the_installed_rows() {
        let r = rules();
        let potion = live(5, "hp1", ItemQuality::Normal, 0, BAG);
        let facts = r.belt_facts(Some(&potion), Some(true), true);
        assert_eq!(facts, ItemFacts { beltable: Some(true), size: Some([1, 1]), useable: Some(true), stored_page: Some(0) });
        assert_eq!(r.belt_facts(Some(&potion), Some(true), false).stored_page, None, "not the local player's");
        let sword = live(6, "ssd", ItemQuality::Normal, 0, Place::Cursor);
        assert_eq!(r.belt_facts(Some(&sword), None, true), ItemFacts { beltable: Some(false), size: Some([1, 3]), useable: None, stored_page: None });
        assert_eq!(r.belt_facts(None, None, true), ItemFacts::default());
        assert_eq!(r.belt_boxes(None), Some(4), "no belt: the default row");
        assert_eq!(r.belt_boxes(Some(&live(7, "lbl", ItemQuality::Normal, 0, Place::Equipped(8)))), Some(8));
        assert_eq!(r.belt_boxes(Some(&live(7, "hbl", ItemQuality::Normal, 0, Place::Equipped(8)))), Some(16));
        assert_eq!(r.belt_boxes(Some(&live(7, "zzz", ItemQuality::Normal, 0, Place::Equipped(8)))), None);
    }

    /// A 0x9D action 5 update preserves shift-click to the belt (0x63) for the local player's bag
    /// potion. Refuse when the player is unknown or the item belongs to someone else. Synthetic 1.14d packets.
    #[test]
    fn a_bag_item_updated_for_the_local_player_goes_to_the_belt() {
        use d2_gs::belt_commands::{BeltCommand, BeltContext, BeltGuard, BeltInput, BeltRefusal};
        use d2_items::items::{
            BodyLoc as WireLoc, InvPage, ItemAction, ItemBase, ItemBits, ItemCode as WireCode, ItemLocation, ItemMode, ItemOwner, ItemPacket,
        };
        const POTION: u32 = 0x50;
        const THEIRS: u32 = 0x51;
        let stored = |id: u32, opcode: u8, action: ItemAction, owner: Option<u32>| ItemPacket {
            opcode,
            action,
            length: 0,
            component: 0,
            item_id: id,
            owner: owner.map(|unit_id| ItemOwner { unit_type: 0, unit_id }),
            item: ItemBits {
                flags: Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::ITEM)),
                mode: Some(ItemMode::Stored),
                location: Some(ItemLocation::Stored { body_loc: WireLoc::None, x: 2, y: 1, page: Some(InvPage::Inventory) }),
                base: Some(ItemBase::Code(WireCode(*b"hp1 "))),
                ..ItemBits::default()
            },
        };
        let r = rules();
        let shift_click = |items: &LiveItems, item: u32| {
            let mut guard = BeltGuard::new();
            guard.set_player(ME);
            let facts = |g: ItemGuid| r.belt_facts_of(items, g.0);
            let ctx = BeltContext { cursor: Cursor::Empty, boxes: Some(4), other_request_pending: false, facts: &facts };
            guard.request(BeltInput::ShiftLeftClickStored { item: ItemGuid(item) }, &ctx, 0)
        };
        let mut items = LiveItems::new(None);
        items.apply(&stored(POTION, 0x9C, ItemAction::PutInContainer, None));
        items.apply(&stored(POTION, 0x9D, ItemAction::RemoveFromContainer, Some(ME)));
        items.apply(&stored(THEIRS, 0x9D, ItemAction::PutInContainer, Some(ME + 1)));
        assert_eq!(items.get(POTION).map(|i| (i.place, i.holder)), Some((Place::Bag { x: 2, y: 1 }, Holder::Unit { unit_type: 0, unit_id: ME })));
        assert_eq!(shift_click(&items, POTION), Err(BeltRefusal::NotInInventory), "local id not known yet");
        items.set_player(ME);
        assert_eq!(shift_click(&items, POTION), Ok(BeltCommand::StoredToBelt { item: ItemGuid(POTION) }));
        assert_eq!(shift_click(&items, THEIRS), Err(BeltRefusal::NotInInventory), "another player's stored item");
    }
}

#[cfg(test)]
mod stash_move_tests {
    //! Stash moves use synthetic item packets and a small catalog in the installed column
    //! layout (no game data). The window state (open, town) is PLACEHOLDER host state for these fixtures only.
    use super::*;
    use d2r_assets::item_catalog::{ITEMS_JSON, ItemCatalog, STRING_FILES};
    use d2_gs::item_commands::{CONFIRM_TIMEOUT_MS, EVENT_CANT_DO_THAT};
    use d2_items::items::{
        BodyLoc as WireLoc, InvPage, ItemAction, ItemBase, ItemBits, ItemCode as WireCode, ItemLocation, ItemMode, ItemOwner, ItemPacket,
        ItemStop,
    };
    use std::sync::Arc;

    struct Files(HashMap<&'static str, String>);

    impl CatalogFiles for Files {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
        }
        fn contains(&self, _: &str) -> bool {
            false
        }
    }

    const ME: u32 = 1;
    const AXE: u32 = 10; // 1 x 3
    const CAP: u32 = 11; // 2 x 2
    const ODD: u32 = 12; // no catalog row
    const THEIRS: u32 = 13;
    const EXPANSION: [u8; 2] = [6, 8];
    const NONE: fn(u32) -> Result<(), EquipRefusal> = |_| Ok(());

    fn catalog() -> Arc<ItemCatalog> {
        let mut f = HashMap::new();
        f.insert(WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\n".to_owned());
        f.insert(ARMOR, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nCap\thelm\tcap\tcap\t2\t2\tinvcap\n".to_owned());
        f.insert(MISC, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\n".to_owned());
        f.insert(ITEMS_JSON, "[]".to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"cap","enUS":"Cap"}]"#.to_owned());
        Arc::new(ItemCatalog::load(&Files(f), "enUS"))
    }

    fn packet(opcode: u8, action: ItemAction, id: u32, code: &[u8; 4], mode: ItemMode, at: ItemLocation) -> ItemPacket {
        let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM;
        let owner = (opcode == 0x9d).then_some(ItemOwner { unit_type: 0, unit_id: if id == THEIRS { 9 } else { ME } });
        let item = ItemBits {
            flags: Some(ItemFlags(flags)),
            format: Some(101),
            mode: Some(mode),
            location: Some(at),
            base: Some(ItemBase::Code(WireCode(*code))),
            stop: Some(ItemStop::Tables),
            ..ItemBits::default()
        };
        ItemPacket { opcode, action, length: 0, component: 0, item_id: id, owner, item }
    }
    fn stored(x: u8, y: u8, page: InvPage) -> ItemLocation {
        ItemLocation::Stored { body_loc: WireLoc::None, x, y, page: Some(page) }
    }

    /// Both the planner's item state and the sequencer's guard see each server packet.
    struct Game {
        items: LiveItems,
        actions: InventoryActions,
    }

    impl Game {
        fn new() -> Self {
            let mut items = LiveItems::new(Some(catalog()));
            items.set_player(ME);
            items.set_bag_size([10, 4]);
            let mut actions = InventoryActions::new();
            actions.set_player(ME);
            let mut g = Game { items, actions };
            g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(0, 0, InvPage::Stash)));
            g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(0, 0, InvPage::Inventory)));
            g.server(packet(0x9d, ItemAction::PutInContainer, THEIRS, b"cap ", ItemMode::Stored, stored(4, 0, InvPage::Stash)));
            g
        }
        fn server(&mut self, p: ItemPacket) -> Step {
            self.items.apply(&p);
            self.actions.on_world_event(&WorldEvent::Item(p), &self.items, 0)
        }
        fn open_in_town(&mut self) {
            self.actions.set_open_page(Some(StoragePage::Stash));
            self.actions.set_in_town(true);
        }
        fn request(&mut self, item_id: u32, from: StashPlace, to: StashPlace) -> Result<Step, Rejected> {
            self.actions.on_stash_move(StashMove { item_id, from, to }, &self.items, EXPANSION, 0, &NONE)
        }
    }

    const fn cell(column: u8, row: u8) -> StashPlace {
        StashPlace::Stash { column, row }
    }
    const fn bag(column: u8, row: u8) -> StashPlace {
        StashPlace::Inventory(Location::Bag { column, row })
    }
    fn pick(id: u32) -> ItemCommand {
        ItemCommand::PickUpStoredItem { item: ItemGuid(id) }
    }
    fn stash(id: u32, x: u32, y: u32) -> ItemCommand {
        ItemCommand::PlaceCursorItem { item: ItemGuid(id), cell: GridCell { x, y }, page: StoragePage::Stash }
    }
    fn place(id: u32, x: u32, y: u32) -> ItemCommand {
        ItemCommand::PlaceCursorItem { item: ItemGuid(id), cell: GridCell { x, y }, page: StoragePage::Inventory }
    }

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/inventory_actions/_hook_restore_refusal.rs"));

    mod portal_scroll {
        #[cfg(d2r_private_overlay)]
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/inventory_actions/stash_move_tests/portal_scroll/_hook_portal_scroll.rs"));
        use super::*;
        use d2_gs::item_commands::UseReply;

        const ID: u32 = 41;
        const START: u64 = 10;

        fn scroll(action: ItemAction, mode: ItemMode) -> ItemPacket {
            packet(0x9d, action, ID, b"tsc ", mode, stored(1, 0, InvPage::Inventory))
        }

        fn begin() -> Game {
            let files = Files(HashMap::from([(
                MISC, "name\tcode\tinvwidth\tinvheight\tuseable\nPortal\ttsc\t1\t1\t1\n".to_owned(),
            )]));
            let mut g = Game {
                items: LiveItems::new(Some(Arc::new(ItemCatalog::load(&files, "enUS")))),
                actions: InventoryActions::new(),
            };
            g.items.set_player(ME);
            g.actions.set_player(ME);
            let _ = g.server(scroll(ItemAction::PutInContainer, ItemMode::Stored));
            let step = g.actions.on_action(&Action::UseItem(ID), &g.items,
                Some(Position { x: 200, y: 201 }), START, &NONE).unwrap();
            assert_eq!(step.send, Some(ItemCommand::UseStoredItem { item: ItemGuid(ID), x: 200, y: 201 }));
            assert!(step.report.is_none());
            g
        }

        fn ack(g: &mut Game, now: u64) {
            let event = WorldEvent::ItemUse(UseReply::Done(ItemGuid(ID)));
            assert_eq!(g.actions.on_world_event(&event, &g.items, now), Step::default());
        }

        fn removal(mode: ItemMode) -> ItemPacket {
            let mut p = scroll(ItemAction::RemoveFromContainer, mode);
            p.item.flags.as_mut().unwrap().0 |= ItemFlags::REMOVED_FROM_CONTAINER;
            p
        }

        fn feed(g: &mut Game, packet: ItemPacket, now: u64) -> Step {
            g.items.apply(&packet);
            let step = g.actions.on_world_event(&WorldEvent::Item(packet), &g.items, now);
            assert!(step.send.is_none());
            step
        }

        #[test]
        fn early_done_waits_for_owned_removal_once() {
            for mode in [ItemMode::Stored, ItemMode::OnCursor] {
                let mut g = begin();
                ack(&mut g, 20);
                assert!(g.actions.busy() && g.items.get(ID).is_some());
                let step = feed(&mut g, removal(mode), 23);
                assert_eq!(step.report, Some(Report { request: Request::Use { item_id: ID }, ended: Ended::Done }));
                assert_eq!(step.cue, Some(SoundCue::Use));
                assert!(g.items.get(ID).is_none() && !g.actions.busy());
                assert_eq!(feed(&mut g, removal(mode), 24), Step::default());
                ack(&mut g, 25);
            }
        }

        #[test]
        fn early_done_preserves_deadline_refusal_and_cancel() {
            let deadline = START + CONFIRM_TIMEOUT_MS;
            for expected in [Failure::TimedOut, Failure::CantDoThat, Failure::SendError] {
                let mut g = begin();
                ack(&mut g, 20);
                ack(&mut g, deadline - 1);
                let step = match expected {
                    Failure::TimedOut => feed(&mut g, removal(ItemMode::OnCursor), deadline),
                    Failure::CantDoThat => g.actions.on_event_message(EVENT_CANT_DO_THAT, &g.items, deadline - 1),
                    _ => g.actions.send_failed(),
                };
                assert!(step.send.is_none() && !g.actions.busy());
                assert!(matches!(step.report.unwrap().ended, Ended::Failed { failure, .. } if failure == expected));
                assert!(feed(&mut g, removal(ItemMode::OnCursor), deadline + 1).report.is_none());
            }
        }

        #[test]
        fn cursor_lift_or_replacement_retires_use_before_stale_removal() {
            for case in 0..4 {
                let mut g = begin();
                ack(&mut g, 20);
                let mut p = scroll(ItemAction::PutInContainer, ItemMode::Stored);
                match case {
                    0 => p = scroll(ItemAction::RemoveFromContainer, ItemMode::OnCursor),
                    1 => p.item.location = Some(stored(2, 0, InvPage::Inventory)),
                    2 => p.item.base = Some(ItemBase::Code(WireCode(*b"isc "))),
                    _ => p.owner.as_mut().unwrap().unit_id += 1,
                }
                let step = feed(&mut g, p, 21);
                assert!(matches!(step.report.unwrap().ended, Ended::Failed { .. }));
                assert!(step.cue.is_none() && !g.actions.busy());
                if case == 0 {
                    assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(ID)));
                }
                assert_eq!(feed(&mut g, removal(ItemMode::Stored), 23), Step::default());
            }
        }

        #[test]
        fn unrelated_cursor_prevents_success_even_if_scroll_disappears() {
            let mut g = begin();
            ack(&mut g, 20);
            let held = packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ",
                ItemMode::OnCursor, stored(2, 0, InvPage::Inventory));
            let step = feed(&mut g, held, 21);
            assert!(matches!(step.report.unwrap().ended, Ended::Failed { .. }));
            assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
            assert_eq!(feed(&mut g, removal(ItemMode::Stored), 23), Step::default());
            assert!(g.items.get(ID).is_none());
        }

        #[cfg(d2r_private_overlay)]
        include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/inventory_actions/_hook_portal_scroll_tests.rs"));

        #[test]
        fn late_receipt_cannot_confirm_mismatched_or_reused_scroll() {
            for case in 0..6 {
                let mut g = begin();
                ack(&mut g, 20);
                let mut p = removal(ItemMode::Stored);
                match case {
                    0 => p.owner.as_mut().unwrap().unit_id += 1,
                    1 => p.owner.as_mut().unwrap().unit_type = 1,
                    2 => p.item.location = Some(stored(2, 0, InvPage::Inventory)),
                    3 => p.item.base = Some(ItemBase::Code(WireCode(*b"isc "))),
                    4 => {
                        g.items.remove(ID);
                        g.items.apply(&scroll(ItemAction::PutInContainer, ItemMode::Stored));
                    }
                    _ => p.item.location = None,
                }
                let step = feed(&mut g, p, 23);
                assert!(!matches!(step.report, Some(Report { ended: Ended::Done, .. })));
                assert_eq!(step.cue, None);
            }
        }
    }

    #[test]
    fn identify_uses_world_coordinates_and_keeps_zero_icon_after_carried_cursor_clear() {
        use d2_gs::d2gs::decode_world_typed;
        use d2_gs::d2gs_messages::ServerMessage;

        const SCROLL: u32 = 41;
        const RING: u32 = 42;
        let files = Files(HashMap::from([(
            MISC,
            "name\tcode\tinvwidth\tinvheight\tuseable\nIdentify\tisc\t1\t1\t1\nRing\trin\t1\t1\t0\n".to_owned(),
        )]));
        let mut g = Game {
            items: LiveItems::new(Some(Arc::new(ItemCatalog::load(&files, "enUS")))),
            actions: InventoryActions::new(),
        };
        g.items.set_player(ME);
        g.actions.set_player(ME);
        let _ = g.server(packet(0x9c, ItemAction::PutInContainer, SCROLL, b"isc ", ItemMode::Stored, stored(1, 0, InvPage::Inventory)));
        let mut ring = packet(0x9c, ItemAction::PutInContainer, RING, b"rin ", ItemMode::Stored, stored(2, 0, InvPage::Inventory));
        ring.item.flags = Some(ItemFlags(ItemFlags::ITEM));
        let _ = g.server(ring);

        let at = Some(Position { x: 5000, y: 4800 });
        let start = g.actions.on_action(&Action::UseItem(SCROLL), &g.items, at, 1, &NONE).unwrap();
        assert_eq!(start.send.unwrap().encode(), [0x20, 41, 0, 0, 0, 0x88, 0x13, 0, 0, 0xc0, 0x12, 0, 0]);
        let (icon, _) = decode_world_typed(&[0x3f, 0, 41, 0, 0, 0, 0xda, 0]).unwrap().unwrap();
        let _ = g.actions.on_world_event(&icon, &g.items, 2);
        let (clear, _) = decode_world_typed(&[0x42, 0, 1, 0, 0, 0]).unwrap().unwrap();
        assert!(matches!(clear, WorldEvent::Message(ServerMessage::ClearCursor(m))
            if m.unit_type == 0 && m.unit_id == ME));
        g.items.clear_cursor();
        g.actions.on_clear_cursor();
        assert_eq!(g.actions.targeting_cursor(), Some(0));
        let used = g.actions.targeting().unwrap().0;
        let click = Action::UseItemOnItem { target: RING, used };
        let apply = g.actions.on_action(&click, &g.items, at, 3, &NONE).unwrap();
        assert_eq!(apply.send.unwrap().encode(), [0x27, 42, 0, 0, 0, 41, 0, 0, 0]);
    }

    #[test]
    fn stash_moves_stay_local_until_the_stash_is_open_and_the_town_known() {
        let mut g = Game::new();
        let closed = Err(Rejected::Stash(StashMoveRejected::StashClosed));
        assert_eq!(g.request(AXE, cell(0, 0), bag(5, 0)), closed);
        g.actions.set_open_page(Some(StoragePage::Stash));
        assert_eq!(g.request(AXE, cell(0, 0), bag(5, 0)), closed, "town unknown");
        g.actions.set_in_town(true);
        g.actions.set_open_page(None);
        assert_eq!(g.request(AXE, cell(0, 0), bag(5, 0)), closed, "stash closed");
        g.actions.set_open_page(Some(StoragePage::Stash));
        assert_eq!(g.request(AXE, cell(0, 0), bag(5, 0)).unwrap().send, Some(pick(AXE)));
        assert_eq!(g.request(CAP, bag(0, 0), cell(2, 0)), Err(Rejected::Busy), "one request at a time");
    }

    #[test]
    fn pending_stash_pickup_cannot_continue_after_its_context_ends() {
        for change_town in [false, true] {
            let mut g = Game::new();
            g.open_in_town();
            g.actions.set_stash_generation(Some(1));
            assert_eq!(g.request(AXE, cell(0, 0), bag(5, 1)).unwrap().send, Some(pick(AXE)));
            if change_town {
                g.actions.set_in_town(false);
                g.actions.set_in_town(true);
            } else {
                g.actions.set_stash_generation(None);
                g.actions.set_stash_generation(Some(2));
            }
            assert!(g.actions.busy(), "the sent command still owns its reply");
            let step = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Stash)));
            assert_eq!((step.send, step.cue), (None, Some(SoundCue::PickUp)));
            assert!(matches!(
                step.report.map(|r| r.ended),
                Some(Ended::Failed { failure: Failure::StashContextEnded, cursor: Cursor::Holding(ItemGuid(AXE)), .. })
            ));
            assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(AXE)));
            assert!(!g.actions.busy());
            let fresh = g.actions.on_stash_cursor_place(AXE, 3, 0, &g.items, EXPANSION, 1).unwrap();
            assert_eq!(fresh.send, Some(stash(AXE, 3, 0)));
        }
    }

    #[test]
    fn the_planner_checks_ownership_place_cursor_grid_and_overlap() {
        let mut g = Game::new();
        g.server(packet(0x9c, ItemAction::PutInContainer, ODD, b"zzz ", ItemMode::Stored, stored(9, 3, InvPage::Inventory)));
        let plan = |g: &Game, id, from, to| plan_stash_move(&g.items, StashMove { item_id: id, from, to }, EXPANSION);
        use StashMoveRejected as R;
        assert_eq!(plan(&g, CAP, bag(0, 0), bag(4, 0)), Err(R::NotAStashMove));
        assert_eq!(plan(&g, 99, cell(0, 0), bag(4, 0)), Err(R::UnknownItem));
        assert_eq!(plan(&g, THEIRS, cell(4, 0), bag(4, 0)), Err(R::NotTheCharacters));
        assert_eq!(plan(&g, AXE, cell(1, 0), bag(4, 0)), Err(R::Stale));
        assert_eq!(plan(&g, AXE, cell(0, 0), cell(0, 0)), Err(R::SameLocation));
        assert_eq!(plan(&g, ODD, bag(9, 3), cell(3, 3)), Err(R::UnknownSize));
        assert_eq!(plan(&g, CAP, bag(0, 0), cell(5, 0)), Err(R::OutOfGrid), "2 wide at column 5 of 6");
        assert_eq!(plan(&g, AXE, cell(0, 0), cell(0, 6)), Err(R::OutOfGrid), "3 high at row 6 of 8");
        assert_eq!(plan(&g, CAP, bag(0, 0), cell(0, 2)), Err(R::Overlaps(AXE)), "the axe covers rows 0..3");
        assert_eq!(plan(&g, AXE, cell(0, 0), bag(1, 0)), Err(R::Bag(MoveRejected::Overlaps(CAP))));
        assert_eq!(plan(&g, AXE, cell(0, 0), bag(0, 2)), Err(R::Bag(MoveRejected::OutOfBag)));
        assert_eq!(plan(&g, AXE, cell(0, 0), StashPlace::Inventory(Location::Equipment(11))), Err(R::NoSuchSlot(11)));
        // another player's stash item is not ours to avoid (its cells are not in our stash)
        assert_eq!(plan(&g, CAP, bag(0, 0), cell(4, 0)), Ok(vec![pick(CAP), stash(CAP, 4, 0)]));
        // within the stash: the moved item's own cells do not block it
        assert_eq!(plan(&g, AXE, cell(0, 0), cell(0, 1)), Ok(vec![pick(AXE), stash(AXE, 0, 1)]));
        // an own stash item of unknown size blocks every stash target
        g.server(packet(0x9c, ItemAction::PutInContainer, ODD, b"zzz ", ItemMode::Stored, stored(5, 7, InvPage::Stash)));
        assert_eq!(plan(&g, CAP, bag(0, 0), cell(2, 0)), Err(R::BlockerSizeUnknown(ODD)));
        // a confirmed cursor item blocks every move
        g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
        assert_eq!(plan(&g, AXE, cell(0, 0), bag(5, 0)), Err(R::CursorBusy(CAP)));
    }

    #[test]
    fn stash_to_bag_and_back_go_out_one_command_per_answer() {
        let mut g = Game::new();
        g.open_in_town();
        assert_eq!(g.request(AXE, cell(0, 0), bag(5, 1)).unwrap().send, Some(pick(AXE)));
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Stash)));
        assert_eq!((s.send, s.cue), (Some(place(AXE, 5, 1)), Some(SoundCue::PickUp)));
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(5, 1, InvPage::Inventory)));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(g.items.get(AXE).unwrap().place, Place::Bag { x: 5, y: 1 }, "moved only by the server's packets");

        assert_eq!(g.request(AXE, bag(5, 1), cell(3, 2)).unwrap().send, Some(pick(AXE)));
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(5, 1, InvPage::Inventory)));
        assert_eq!(s.send, Some(stash(AXE, 3, 2)));
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(3, 2, InvPage::Stash)));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(g.items.get(AXE).unwrap().place, Place::Stash { x: 3, y: 2 });
    }

    #[test]
    fn a_failed_stash_place_restores_the_item_where_it_was() {
        let mut g = Game::new();
        g.open_in_town();
        let _ = g.request(CAP, bag(0, 0), cell(2, 0)).unwrap();
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
        assert_eq!(s.send, Some(stash(CAP, 2, 0)));
        let s = g.actions.on_event_message(EVENT_CANT_DO_THAT, &g.items, 10);
        assert_eq!(s.send, Some(place(CAP, 0, 0)), "back to its bag cell");
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(0, 0, InvPage::Inventory)));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done), "the restore is done (the sequencer's rule)");
        assert_eq!(g.items.get(CAP).unwrap().place, Place::Bag { x: 0, y: 0 });

        // within the stash, a silent refusal: the axe goes back to its stash cell
        let _ = g.request(AXE, cell(0, 0), cell(3, 4)).unwrap();
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Stash)));
        assert_eq!(s.send, Some(stash(AXE, 3, 4)));
        let s = g.actions.tick(&g.items, 20 + CONFIRM_TIMEOUT_MS);
        assert_eq!(s.send, Some(stash(AXE, 0, 0)), "back to its stash cell");
    }

    #[test]
    fn stash_to_body_needs_an_empty_slot_and_the_equip_gate() {
        let mut g = Game::new();
        g.open_in_town();
        let head = StashPlace::Inventory(Location::Equipment(1));
        g.server(packet(0x9c, ItemAction::PutInContainer, 14, b"cap ", ItemMode::Stored, stored(2, 0, InvPage::Stash)));
        let refuse: &dyn Fn(u32) -> Result<(), EquipRefusal> = &|_| Err(EquipRefusal::StatsUnknown);
        assert_eq!(
            g.actions.on_stash_move(StashMove { item_id: 14, from: cell(2, 0), to: head }, &g.items, EXPANSION, 0, refuse),
            Err(Rejected::Equip { item_id: 14, why: EquipRefusal::StatsUnknown })
        );
        g.server(packet(0x9c, ItemAction::Equip, CAP, b"cap ", ItemMode::Equip, ItemLocation::Stored { body_loc: WireLoc::Head, x: 0, y: 0, page: None }));
        assert_eq!(g.request(14, cell(2, 0), head), Err(Rejected::Stash(StashMoveRejected::SlotOccupied(CAP))));
        assert_eq!(
            plan_stash_move(&g.items, StashMove { item_id: CAP, from: head, to: cell(4, 4) }, EXPANSION),
            Ok(vec![ItemCommand::UnequipToCursor { loc: BodyLoc::Head }, stash(CAP, 4, 4)])
        );
    }

    // The server cursor item into the stash (automap): the bag cap (2 x 2) is put on the server's cursor first.
    fn cap_on_cursor(g: &mut Game) {
        g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
        assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
    }

    fn removed_cap() -> ItemPacket {
        let mut p = packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory));
        p.item.flags.as_mut().unwrap().0 |= ItemFlags::REMOVED_FROM_CONTAINER;
        p
    }

    #[test]
    fn full_deposit_does_not_create_a_command_cursor_or_need_a_clear() {
        let mut g = Game::new();
        g.open_in_town();
        let reply = g.server(removed_cap());
        assert_eq!(reply, Step::default());
        assert!(g.items.get(CAP).is_none() && g.items.cursor().is_none());
        assert_eq!(g.actions.guard().placement(ItemGuid(CAP)), None);
        assert_eq!(g.actions.cursor(), Cursor::Empty);
        assert_eq!(g.request(AXE, cell(0, 0), bag(5, 1)).unwrap().send, Some(pick(AXE)));

        // The unmarked action still confirms an ordinary lift.
        let lift = packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Stash));
        assert_eq!(g.server(lift).send, Some(place(AXE, 5, 1)));
        assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(AXE)));
    }

    #[test]
    fn short_duplicate_after_full_deposit_cannot_recreate_the_command_cursor() {
        let mut g = Game::new();
        assert_eq!(g.server(removed_cap()), Step::default());
        let mut short = removed_cap();
        short.item.location = None;
        short.item.base = None;
        assert_eq!(g.server(short), Step::default());
        assert!(g.items.get(CAP).is_none() && g.items.cursor().is_none());
        assert_eq!(g.actions.cursor(), Cursor::Empty);
        assert_eq!(g.actions.guard().placement(ItemGuid(CAP)), None);
    }

    #[test]
    fn duplicate_bag_removal_cannot_lift_a_reused_stash_id() {
        use d2_gs::item_commands::Placement;

        let mut g = Game::new();
        let original = g.items.get(CAP).unwrap().spawn;
        assert_eq!(g.server(removed_cap()), Step::default());
        let replacement = packet(0x9d, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(2, 0, InvPage::Stash));
        assert_eq!(g.server(replacement), Step::default());
        let spawn = g.items.get(CAP).unwrap().spawn;
        assert_ne!(spawn, original);
        assert_eq!(g.server(removed_cap()), Step::default());
        let kept = g.items.get(CAP).unwrap();
        assert_eq!((kept.spawn, kept.place), (spawn, Place::Stash { x: 2, y: 0 }));
        assert!(g.items.cursor().is_none());
        assert_eq!(g.actions.cursor(), Cursor::Empty);
        assert_eq!(g.actions.guard().placement(ItemGuid(CAP)), Some(Placement::Stored { page: Some(4) }));
    }

    #[test]
    fn peer_bag_removal_cannot_cancel_or_confirm_a_local_lift() {
        let mut g = Game::new();
        g.open_in_town();
        assert_eq!(g.request(CAP, bag(0, 0), cell(2, 0)).unwrap().send, Some(pick(CAP)));
        let mut peer = removed_cap();
        peer.owner.as_mut().unwrap().unit_id = ME + 1;
        assert_eq!(g.server(peer), Step::default());
        assert_eq!(g.actions.guard().pending(), Some(pick(CAP)));
        assert_eq!(g.actions.cursor(), Cursor::Empty);
        assert!(matches!(g.items.get(CAP).unwrap().place, Place::Bag { .. }));

        let lift = packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory));
        assert_eq!(g.server(lift).send, Some(stash(CAP, 2, 0)));
    }

    #[test]
    fn retired_source_does_not_take_an_unrelated_command_cursor() {
        let mut g = Game::new();
        let lift = packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Stash));
        let _ = g.server(lift);
        // Supply the post-reduction state required by on_world_event.
        g.items.remove(CAP);
        let event = WorldEvent::Item(removed_cap());
        for now in [1, 2] {
            assert_eq!(g.actions.on_world_event(&event, &g.items, now), Step::default());
            assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(AXE)));
            assert_eq!(g.actions.guard().placement(ItemGuid(CAP)), None);
        }
    }

    #[test]
    fn retired_source_cannot_confirm_a_pending_stash_lift() {
        let mut g = Game::new();
        g.open_in_town();
        assert_eq!(g.request(CAP, bag(0, 0), cell(2, 0)).unwrap().send, Some(pick(CAP)));
        g.items.remove(CAP);
        let step = g.actions.on_world_event(&WorldEvent::Item(removed_cap()), &g.items, 1);
        assert_eq!((step.send, step.cue), (None, None));
        assert!(matches!(step.report.map(|r| r.ended),
            Some(Ended::Failed { failure: Failure::OwnershipLost, cursor: Cursor::Empty, .. })));
        assert!(!g.actions.busy());
        assert_eq!(g.actions.guard().pending(), None);
        assert_eq!(g.actions.guard().placement(ItemGuid(CAP)), None);
    }

    #[test]
    fn the_cursor_item_goes_to_page_4_only_while_open_in_town() {
        let mut g = Game::new();
        cap_on_cursor(&mut g);
        let closed = Err(Rejected::Stash(StashMoveRejected::StashClosed));
        let place = |g: &mut Game| g.actions.on_stash_cursor_place(CAP, 2, 0, &g.items, EXPANSION, 0);
        assert_eq!(place(&mut g), closed, "stash not open");
        g.actions.set_open_page(Some(StoragePage::Stash));
        assert_eq!(place(&mut g), closed, "town unknown");
        g.actions.set_in_town(false);
        assert_eq!(place(&mut g), closed, "outside town: page 4 would abort the client");
        g.actions.set_in_town(true);
        g.actions.set_open_page(None);
        assert_eq!(place(&mut g), closed, "stash closed again");
        g.open_in_town();
        let s = place(&mut g).unwrap();
        assert_eq!((s.send, s.cue), (Some(stash(CAP, 2, 0)), None), "no cue before the answer");
        // One request at a time, for every item request.
        assert_eq!(place(&mut g), Err(Rejected::Busy));
        assert_eq!(g.request(AXE, cell(0, 0), cell(3, 4)), Err(Rejected::Busy));
        assert_eq!(g.items.cursor_view().map(|c| c.id), Some(CAP), "unchanged until the server's packet");
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(2, 0, InvPage::Stash)));
        assert_eq!(s.cue, Some(SoundCue::Place));
        let request = Request::PlaceCursorInStash { item_id: CAP, column: 2, row: 0 };
        assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((request, Ended::Done)));
        assert_eq!((g.items.cursor_view(), g.actions.cursor()), (None, Cursor::Empty));
        assert_eq!(g.items.get(CAP).unwrap().place, Place::Stash { x: 2, y: 0 });
    }

    #[test]
    fn the_stash_cursor_planner_checks_id_owner_grid_and_page_4_items() {
        let mut g = Game::new();
        use StashMoveRejected as R;
        let plan = |g: &Game, id, column, row, grid| plan_stash_cursor_place(&g.items, id, column, row, grid);
        // Empty server cursor: an unknown id, or another player's item.
        assert_eq!(plan(&g, 99, 2, 0, EXPANSION), Err(R::UnknownItem));
        assert_eq!(plan(&g, THEIRS, 2, 0, EXPANSION), Err(R::NotTheCharacters));
        assert_eq!(plan(&g, CAP, 2, 0, EXPANSION), Err(R::UnknownItem), "the cap is still in the bag");
        cap_on_cursor(&mut g);
        assert_eq!(plan(&g, AXE, 2, 0, EXPANSION), Err(R::Stale), "the recorded id is not the cursor item");
        // Footprints in both 1.14d server grids (Expansion 6 x 8, Classic 6 x 4).
        const CLASSIC: [u8; 2] = [6, 4];
        let swap = ItemCommand::SwapCursorWithStored { cursor: ItemGuid(CAP), stored: ItemGuid(AXE), cell: GridCell { x: 0, y: 2 } };
        assert_eq!(plan(&g, CAP, 0, 2, EXPANSION), Ok(swap), "only the axe covers the target");
        assert_eq!(plan(&g, CAP, 5, 0, EXPANSION), Err(R::OutOfGrid), "2 wide at column 5 of 6");
        assert_eq!(plan(&g, CAP, 1, 7, EXPANSION), Err(R::OutOfGrid), "2 high at row 7 of 8");
        assert_eq!(plan(&g, CAP, 1, 6, EXPANSION), Ok(stash(CAP, 1, 6)));
        assert_eq!(plan(&g, CAP, 1, 3, CLASSIC), Err(R::OutOfGrid), "2 high at row 3 of 4");
        assert_eq!(plan(&g, CAP, 1, 2, CLASSIC), Ok(stash(CAP, 1, 2)));
        // Page 4 ownership: another player's stash item is not in our stash; an own item of unknown size blocks.
        assert_eq!(plan(&g, CAP, 4, 0, EXPANSION), Ok(stash(CAP, 4, 0)));
        g.server(packet(0x9c, ItemAction::PutInContainer, ODD, b"zzz ", ItemMode::Stored, stored(5, 7, InvPage::Stash)));
        assert_eq!(plan(&g, CAP, 2, 0, EXPANSION), Err(R::BlockerSizeUnknown(ODD)));
        assert_eq!(plan(&g, CAP, 0, 2, EXPANSION), Err(R::Overlaps(AXE)), "the unknown footprint also blocks the swap retry without the axe");
    }

    // The shared inventory / stash fixture (automap): which item the confirmed server cursor holds after each
    // accepted move, and the overlap rule of the place-or-swap path.
    #[test]
    fn accepted_moves_leave_the_server_cursor_empty_or_holding_the_swapped_item() {
        let mut g = Game::new();
        const SECOND: u32 = 17; // 1 x 3 axe, bag 3,0
        const THIRD: u32 = 18; // 1 x 3 axe, bag 4,1
        g.server(packet(0x9c, ItemAction::PutInContainer, SECOND, b"hax ", ItemMode::Stored, stored(3, 0, InvPage::Inventory)));
        let mv = |g: &mut Game, id, from, to| {
            let a = Action::MoveItem(MoveRequest { item_id: id, from, to });
            g.actions.on_action(&a, &g.items, None, 0, &NONE)
        };
        let at = |column, row| Location::Bag { column, row };
        // A free footprint: pick up, place; the cursor is empty again after the place.
        assert_eq!(mv(&mut g, CAP, at(0, 0), at(6, 0)).unwrap().send, Some(pick(CAP)));
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
        assert_eq!(s.send, Some(place(CAP, 6, 0)));
        assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)), "between the two answers");
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(6, 0, InvPage::Inventory)));
        assert_eq!((s.cue, s.report.map(|r| r.ended)), (Some(SoundCue::Place), Some(Ended::Done)));
        assert_eq!((g.actions.cursor(), g.items.cursor_view()), (Cursor::Empty, None));
        // Over two items (the second axe at column 3 and a third at column 4): refused, nothing sent.
        g.server(packet(0x9c, ItemAction::PutInContainer, THIRD, b"hax ", ItemMode::Stored, stored(4, 1, InvPage::Inventory)));
        assert_eq!(mv(&mut g, CAP, at(6, 0), at(3, 1)), Err(Rejected::Plan(MoveRejected::Overlaps(SECOND))));
        assert!(!g.actions.busy(), "nothing was sent");
        // Over exactly one (the second axe): pick up, 0x1F; the second axe ends on the server's cursor.
        let swap = ItemCommand::SwapCursorWithStored { cursor: ItemGuid(CAP), stored: ItemGuid(SECOND), cell: GridCell { x: 2, y: 0 } };
        assert_eq!(mv(&mut g, CAP, at(6, 0), at(2, 0)).unwrap().send, Some(pick(CAP)));
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(6, 0, InvPage::Inventory)));
        assert_eq!(s.send, Some(swap));
        let s = g.server(packet(0x9c, ItemAction::SwapInContainer, SECOND, b"hax ", ItemMode::OnCursor, stored(3, 0, InvPage::Inventory)));
        assert_eq!(s.report, None, "the first swap packet alone does not confirm it");
        let s = g.server(packet(0x9c, ItemAction::SwapInContainer, CAP, b"cap ", ItemMode::Stored, stored(2, 0, InvPage::Inventory)));
        assert_eq!((s.cue, s.send), (Some(SoundCue::Place), None), "no third command");
        let request = Request::Move(MoveRequest { item_id: CAP, from: at(6, 0), to: at(2, 0) });
        assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((request, Ended::Done)));
        assert_eq!((g.actions.cursor(), g.items.cursor_view().map(|c| c.id)), (Cursor::Holding(ItemGuid(SECOND)), Some(SECOND)));
        // Every panel request now waits for that cursor item: moves, stash moves and drops are refused.
        assert_eq!(mv(&mut g, THIRD, at(4, 1), at(8, 0)), Err(Rejected::Plan(MoveRejected::CursorBusy(SECOND))));
        g.open_in_town();
        assert_eq!(g.request(AXE, cell(0, 0), cell(3, 4)), Err(Rejected::Stash(StashMoveRejected::CursorBusy(SECOND))));
        assert_eq!(g.actions.on_drop_item(THIRD, bag(4, 1), &g.items, 0), Err(Rejected::Ground(GroundRejected::CursorBusy(SECOND))));
        // It goes to the stash as the server cursor item (0x18 page 4); the cursor is empty after that answer.
        let s = g.actions.on_stash_cursor_place(SECOND, 3, 4, &g.items, EXPANSION, 0).unwrap();
        assert_eq!(s.send, Some(stash(SECOND, 3, 4)));
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, SECOND, b"hax ", ItemMode::Stored, stored(3, 4, InvPage::Stash)));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!((g.actions.cursor(), g.items.cursor_view()), (Cursor::Empty, None));
        assert_eq!(g.items.get(SECOND).unwrap().place, Place::Stash { x: 3, y: 4 });
    }

    #[test]
    fn a_carried_panel_item_is_picked_up_then_dropped_and_restored_when_the_drop_fails() {
        let mut g = Game::new();
        use GroundRejected as R;
        let drop = |g: &mut Game, id, from| g.actions.on_drop_item(id, from, &g.items, 0);
        let ground = ItemLocation::Ground { x: 5000, y: 5100 };
        // Checks before anything is sent.
        assert_eq!(drop(&mut g, 99, bag(0, 0)), Err(Rejected::Ground(R::UnknownItem)));
        assert_eq!(plan_drop_item(&g.items, THEIRS, cell(4, 0)), Err(R::NotTheCharacters));
        assert_eq!(drop(&mut g, CAP, bag(1, 0)), Err(Rejected::Ground(R::Moved)), "the window saw an old place");
        assert_eq!(drop(&mut g, AXE, cell(0, 0)), Err(Rejected::Stash(StashMoveRejected::StashClosed)), "stash not open in town");
        assert!(!g.actions.busy(), "nothing was sent");
        // The bag cap: 0x19, then on its cursor answer 0x17; the ground answer ends it with the drop cue.
        let s = drop(&mut g, CAP, bag(0, 0)).unwrap();
        assert_eq!((s.send, s.cue), (Some(pick(CAP)), None));
        assert_eq!(drop(&mut g, CAP, bag(0, 0)), Err(Rejected::Busy));
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
        assert_eq!(s.send, Some(ItemCommand::DropCursorItem { item: ItemGuid(CAP) }));
        let s = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground));
        assert_eq!(s.cue, Some(SoundCue::Drop));
        let request = Request::DropItem { item_id: CAP, from: bag(0, 0) };
        assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((request, Ended::Done)));
        assert_eq!((g.actions.cursor(), g.items.get(CAP).map(|i| i.holder)), (Cursor::Empty, Some(Holder::World)));
        // The stash axe, open in town: a refused drop sends the one restore to its stash cell.
        g.open_in_town();
        let s = drop(&mut g, AXE, cell(0, 0)).unwrap();
        assert_eq!(s.send, Some(pick(AXE)));
        let s = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(0, 0, InvPage::Stash)));
        assert_eq!(s.send, Some(ItemCommand::DropCursorItem { item: ItemGuid(AXE) }));
        assert_eq!(plan_drop_item(&g.items, CAP, bag(0, 0)), Err(R::CursorBusy(AXE)), "the server cursor holds the axe");
        let s = g.actions.on_event_message(EVENT_CANT_DO_THAT, &g.items, 1);
        assert_eq!(s.send, Some(stash(AXE, 0, 0)), "back to its stash cell");
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(0, 0, InvPage::Stash)));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done), "the restore is done (the sequencer's rule)");
        assert_eq!(g.items.get(AXE).unwrap().place, Place::Stash { x: 0, y: 0 });
    }

    #[test]
    fn the_cursor_item_swaps_with_exactly_one_stash_item_on_page_4() {
        use crate::stash_view::{StashSession, StashViews, UPDATEUI_OPENSTASH};
        use d2r_ui::{inventory::Variant, stash_panel::server_grid};
        use std::collections::BTreeMap;

        const SECOND: u32 = 16;
        let attributes = BTreeMap::new();
        let swap = ItemCommand::SwapCursorWithStored { cursor: ItemGuid(CAP), stored: ItemGuid(SECOND), cell: GridCell { x: 1, y: 2 } };
        let request = Request::PlaceCursorInStash { item_id: CAP, column: 1, row: 2 };
        for (variant, displaced_first) in [
            (Variant::Classic, true),
            (Variant::Classic, false),
            (Variant::Expansion, true),
            (Variant::Expansion, false),
        ] {
            let mut g = Game::new();
            g.server(packet(0x9c, ItemAction::PutInContainer, SECOND, b"hax ", ItemMode::Stored, stored(1, 0, InvPage::Stash)));
            cap_on_cursor(&mut g);
            let grid = server_grid(variant);
            let place = |g: &mut Game, column, row| g.actions.on_stash_cursor_place(CAP, column, row, &g.items, grid, 0);
            assert_eq!(place(&mut g, 1, 2), Err(Rejected::Stash(StashMoveRejected::StashClosed)));
            g.open_in_town();
            let mut session = StashSession::default();
            session.on_trade_ui(UPDATEUI_OPENSTASH);
            let mut views = StashViews::default();
            let before = views.publish(&session, &mut g.items, &attributes, variant).unwrap();
            assert_eq!(before.items.iter().map(|item| item.id).collect::<Vec<_>>(), [AXE, SECOND]);
            assert_eq!(place(&mut g, 0, 2), Err(Rejected::Stash(StashMoveRejected::Overlaps(AXE))));
            assert!(!g.actions.busy(), "a footprint over both axes sends nothing");

            let sent = place(&mut g, 1, 2).unwrap();
            assert_eq!((sent.send, sent.cue), (Some(swap), None));
            assert_eq!(swap.encode(), [0x1f, 11, 0, 0, 0, 16, 0, 0, 0, 1, 0, 0, 0, 2, 0, 0, 0]);
            let pending = views.publish(&session, &mut g.items, &attributes, variant).unwrap();
            assert!(Arc::ptr_eq(&before, &pending), "sending the request leaves the published stash alone");
            let displaced = packet(0x9c, ItemAction::SwapInContainer, SECOND, b"hax ", ItemMode::OnCursor, stored(1, 0, InvPage::Stash));
            let placed = packet(0x9c, ItemAction::SwapInContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 2, InvPage::Stash));
            let [first, second] = if displaced_first { [displaced, placed] } else { [placed, displaced] };
            let partial = g.server(first);
            assert_eq!((partial.send, partial.cue, partial.report), (None, None, None));
            assert_eq!(place(&mut g, 1, 2), Err(Rejected::Busy));
            let done = g.server(second);
            assert_eq!(
                (done.send, done.cue, done.report.map(|r| (r.request, r.ended))),
                (None, Some(SoundCue::Place), Some((request, Ended::Done))),
            );
            assert_eq!((g.actions.cursor(), g.items.cursor_view().map(|c| c.id)), (Cursor::Holding(ItemGuid(SECOND)), Some(SECOND)));

            let after = views.publish(&session, &mut g.items, &attributes, variant).unwrap();
            let published: Vec<_> = after.items.iter().map(|item| (item.id, item.location)).collect();
            assert_eq!(published, [(AXE, Location::Bag { column: 0, row: 0 }), (CAP, Location::Bag { column: 1, row: 2 })]);
            assert_eq!(after.opened, before.opened, "a swap keeps the stash session open");
            let next = g.actions.on_stash_cursor_place(SECOND, 4, 0, &g.items, grid, 0).unwrap();
            assert_eq!(next.send, Some(stash(SECOND, 4, 0)), "the displaced item uses ordinary page-4 place");
            let next = g.server(packet(0x9c, ItemAction::PutInContainer, SECOND, b"hax ", ItemMode::Stored, stored(4, 0, InvPage::Stash)));
            assert_eq!(next.report.map(|r| r.ended), Some(Ended::Done));
            assert_eq!((g.actions.cursor(), g.items.cursor_view()), (Cursor::Empty, None));
        }
    }

    #[test]
    fn an_unknown_size_cursor_item_and_a_refused_place_stay_on_the_cursor() {
        let mut g = Game::new();
        g.open_in_town();
        // An item without a catalog row on the cursor: no page 4 place (a failed one aborts the client).
        g.server(packet(0x9c, ItemAction::PutInContainer, ODD, b"zzz ", ItemMode::Stored, stored(9, 3, InvPage::Inventory)));
        g.server(packet(0x9d, ItemAction::RemoveFromContainer, ODD, b"zzz ", ItemMode::OnCursor, stored(9, 3, InvPage::Inventory)));
        let unknown = Err(Rejected::Stash(StashMoveRejected::UnknownSize));
        assert_eq!(g.actions.on_stash_cursor_place(ODD, 2, 0, &g.items, EXPANSION, 0), unknown);
        assert!(!g.actions.busy(), "nothing was sent");
        // The cap instead (after the odd item went back): a refusal and a timeout end at once, no restore.
        g.server(packet(0x9c, ItemAction::PutInContainer, ODD, b"zzz ", ItemMode::Stored, stored(9, 3, InvPage::Inventory)));
        cap_on_cursor(&mut g);
        let _ = g.actions.on_stash_cursor_place(CAP, 2, 0, &g.items, EXPANSION, 0).unwrap();
        let s = g.actions.on_event_message(EVENT_CANT_DO_THAT, &g.items, 1);
        assert_eq!((s.send, s.cue), (None, Some(SoundCue::CantDoThat)));
        let ended = s.report.unwrap().ended;
        assert!(matches!(ended, Ended::Failed { stage: Stage::Place, failure: Failure::CantDoThat, cursor: Cursor::Holding(ItemGuid(CAP)), .. }), "{ended:?}");
        let _ = g.actions.on_stash_cursor_place(CAP, 2, 0, &g.items, EXPANSION, 10).unwrap();
        let s = g.actions.tick(&g.items, 20 + CONFIRM_TIMEOUT_MS);
        assert_eq!(s.send, None);
        assert!(matches!(s.report.unwrap().ended, Ended::Failed { stage: Stage::Place, failure: Failure::TimedOut, .. }));
        assert_eq!(g.items.cursor_view().map(|c| c.id), Some(CAP));
    }

    /// Clicking a bag item while the stash is open immediately sends `0x19`
    /// (`on_bag_click`), chaining a fast stash click onto `plan.rest` and handling the cursor-already-confirmed
    /// race cleanly so bag->stash drops pay one RTT instead of two.
    #[test]
    fn fast_bag_pick_chains_stash_drop_and_handles_cursor_race() {
        let mut g = Game::new();
        g.open_in_town();
        let cap_birth = BagBirth::read(ME, g.items.get(CAP).unwrap()).unwrap();

        // Case 1: fast click on stash while 0x19 is still in flight chains 0x18 onto the pending PickBag plan.
        let picked = g.actions.on_bag_click(cap_birth, &g.items, 10).unwrap();
        assert_eq!(picked.send, Some(pick(CAP)));
        g.actions.bag_pickup_written(picked.send.unwrap());
        assert!(g.actions.busy());
        let chained = g.request(CAP, bag(0, 0), cell(2, 0)).unwrap();
        assert_eq!(chained.send, None, "0x19 already in flight; 0x18 waits for 0x9D");
        let confirmed = g.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
        assert_eq!(confirmed.send, Some(stash(CAP, 2, 0)), "0x9D immediately chains 0x18 to stash");
        let placed = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(2, 0, InvPage::Stash)));
        assert_eq!(placed.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(g.items.get(CAP).unwrap().place, Place::Stash { x: 2, y: 0 });
        assert!(!g.actions.busy());

        // Case 2: 0x9D confirms before the window's stale Inventory carry turns into Server carry;
        // on_stash_move delegates to on_stash_cursor_place instead of rejecting CursorBusy.
        let mut g2 = Game::new();
        g2.open_in_town();
        let picked2 = g2.actions.on_bag_click(cap_birth, &g2.items, 10).unwrap();
        assert_eq!(picked2.send, Some(pick(CAP)));
        g2.actions.bag_pickup_written(picked2.send.unwrap());
        let done_pick = g2.server(packet(0x9d, ItemAction::RemoveFromContainer, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, InvPage::Inventory)));
        assert_eq!(done_pick.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(g2.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
        let placed_cmd = g2.request(CAP, bag(0, 0), cell(3, 1)).unwrap();
        assert_eq!(placed_cmd.send, Some(stash(CAP, 3, 1)));
        let placed = g2.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(3, 1, InvPage::Stash)));
        assert_eq!(placed.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(g2.items.get(CAP).unwrap().place, Place::Stash { x: 3, y: 1 });
    }
}

#[cfg(test)]
mod cursor_place_tests {
    //! Placing the server cursor item uses hand-built 1.14d item packets and
    //! a tiny synthetic catalog in the installed column layout (no game data). Planner and guard see every packet.
    use super::*;
    use d2r_assets::item_catalog::{ITEMS_JSON, ItemCatalog, STRING_FILES};
    use d2_gs::item_commands::{CONFIRM_TIMEOUT_MS, EVENT_CANT_DO_THAT};
    use d2_items::items::{
        BodyLoc as WireLoc, InvPage, ItemAction, ItemBase, ItemBits, ItemCode as WireCode, ItemLocation, ItemMode, ItemOwner, ItemPacket,
        ItemStop,
    };
    use std::sync::Arc;

    struct Files(HashMap<&'static str, String>);

    impl CatalogFiles for Files {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
        }
        fn contains(&self, _: &str) -> bool {
            false
        }
    }

    const ME: u32 = 1;
    const AXE: u32 = 20; // 1 x 3, in the bag at 0,0
    const CAP: u32 = 21; // 2 x 2, on the cursor
    const HELM: u32 = 22; // 2 x 2, on the head
    const ANY: fn(u32) -> Result<(), EquipRefusal> = |_| Ok(());

    fn catalog() -> Arc<ItemCatalog> {
        let mut f = HashMap::new();
        f.insert(WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\n".to_owned());
        f.insert(ARMOR, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nCap\thelm\tcap\tcap\t2\t2\tinvcap\n".to_owned());
        f.insert(MISC, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\n".to_owned());
        f.insert(ITEMS_JSON, "[]".to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"cap","enUS":"Cap"}]"#.to_owned());
        Arc::new(ItemCatalog::load(&Files(f), "enUS"))
    }

    fn packet(opcode: u8, action: ItemAction, id: u32, code: &[u8; 4], mode: ItemMode, at: ItemLocation) -> ItemPacket {
        let item = ItemBits {
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::ITEM)),
            format: Some(101),
            mode: Some(mode),
            location: Some(at),
            base: Some(ItemBase::Code(WireCode(*code))),
            stop: Some(ItemStop::Tables),
            ..ItemBits::default()
        };
        let owner = (opcode == 0x9d).then_some(ItemOwner { unit_type: 0, unit_id: ME });
        ItemPacket { opcode, action, length: 0, component: 0, item_id: id, owner, item }
    }
    fn stored(x: u8, y: u8, page: Option<InvPage>) -> ItemLocation {
        ItemLocation::Stored { body_loc: WireLoc::None, x, y, page }
    }
    fn body(b: WireLoc) -> ItemLocation {
        ItemLocation::Stored { body_loc: b, x: 0, y: 0, page: None }
    }

    struct Game {
        items: LiveItems,
        actions: InventoryActions,
    }

    impl Game {
        /// The axe in the bag, a helm on the head, the cap on the server cursor.
        fn new() -> Self {
            let mut items = LiveItems::new(Some(catalog()));
            items.set_player(ME);
            items.set_bag_size([10, 4]);
            let mut actions = InventoryActions::new();
            actions.set_player(ME);
            let mut g = Game { items, actions };
            let _ = g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory))));
            let _ = g.server(packet(0x9d, ItemAction::Equip, HELM, b"cap ", ItemMode::Equip, body(WireLoc::Head)));
            let _ = g.server(packet(0x9c, ItemAction::GroundToCursor, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, None)));
            assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
            g
        }
        fn server(&mut self, p: ItemPacket) -> Step {
            self.items.apply(&p);
            self.actions.on_world_event(&WorldEvent::Item(p), &self.items, 0)
        }
        fn place(&mut self, item_id: u32, to: Location, equip: &dyn Fn(u32) -> Result<(), EquipRefusal>) -> Result<Step, Rejected> {
            self.actions.on_action(&Action::PlaceCursorItem { item_id, to }, &self.items, None, 0, equip)
        }
    }

    mod depleted_stack {
        use super::*;
        use crate::world::ClientWorld;

        const WORN: u32 = 61;
        const RESERVE: u32 = 62;

        struct Replay {
            world: ClientWorld,
            actions: InventoryActions,
        }

        impl Replay {
            fn new() -> Self {
                let mut world = ClientWorld::new("Ash");
                world.items = LiveItems::new(Some(catalog()));
                world.apply(&WorldEvent::PlayerAssigned {
                    id: ME, class: 0, name: b"Ash".to_vec(), position: Position { x: 100, y: 100 },
                });
                world.items.set_bag_size([10, 4]);
                let mut actions = InventoryActions::new();
                actions.set_player(world.player_id.unwrap());
                let mut replay = Self { world, actions };
                replay.observe(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory))));
                replay
            }

            fn dispatch(&mut self, packet: ItemPacket) -> Step {
                let event = WorldEvent::Item(packet);
                self.world.apply(&event);
                self.actions.on_world_event(&event, &self.world.items, 10)
            }

            fn observe(&mut self, packet: ItemPacket) {
                assert_eq!(self.dispatch(packet), Step::default());
            }

            fn cursors(&self) -> (Option<u32>, Cursor) {
                (self.world.items.cursor().map(|item| item.id), self.actions.cursor())
            }

            fn click_axe(&mut self) -> Result<(), Rejected> {
                let items = &self.world.items;
                let birth = BagBirth::read(ME, items.get(AXE).unwrap()).unwrap();
                let pick = ItemCommand::PickUpStoredItem { item: ItemGuid(AXE) };
                assert_eq!(self.actions.on_bag_click(birth, items, 10)?.send, Some(pick));
                self.actions.bag_pickup_written(pick);
                Ok(())
            }

            fn confirm_axe(&mut self) {
                assert_eq!(self.actions.guard().pending(), Some(ItemCommand::PickUpStoredItem { item: ItemGuid(AXE) }));
                let step = self.dispatch(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor,
                    stored(0, 0, Some(InvPage::Inventory))));
                assert_eq!(step.report.map(|r| r.ended), Some(Ended::Done));
                assert_eq!(self.cursors(), (Some(AXE), Cursor::Holding(ItemGuid(AXE))));
            }
        }

        fn marked(mut packet: ItemPacket) -> ItemPacket {
            packet.item.flags = Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::ITEM | 0x20));
            packet
        }

        fn quiver(action: ItemAction, id: u32, mode: ItemMode) -> ItemPacket {
            packet(0x9d, action, id, b"aqv ", mode, body(WireLoc::LeftArm))
        }

        #[test]
        fn reload_leaves_the_next_bag_click_free() {
            let mut r = Replay::new();
            r.observe(quiver(ItemAction::Equip, WORN, ItemMode::Equip));
            r.observe(packet(0x9c, ItemAction::PutInContainer, RESERVE, b"aqv ", ItemMode::Stored, stored(3, 0, Some(InvPage::Inventory))));
            assert_eq!(r.actions.guard().equipped(BodyLoc::LeftArm), Some(ItemGuid(WORN)));
            assert_eq!(r.world.items.get(WORN).unwrap().place, Place::Equipped(5));

            r.observe(marked(quiver(ItemAction::Unequip, WORN, ItemMode::OnCursor)));
            let before_reload = r.cursors();
            r.observe(quiver(ItemAction::Unknown14, RESERVE, ItemMode::Equip));
            assert_eq!(r.actions.guard().equipped(BodyLoc::LeftArm), Some(ItemGuid(RESERVE)));
            assert_eq!(r.world.items.get(RESERVE).unwrap().place, Place::Equipped(5));
            let empty = (None, Cursor::Empty);
            let after_reload = r.cursors();
            let click = r.click_axe();
            assert_eq!((before_reload, after_reload, click), (empty, empty, Ok(())));
            assert!(r.world.items.get(WORN).is_none());
            assert_eq!(r.actions.guard().placement(ItemGuid(WORN)), None);
            r.confirm_axe();
        }

        #[test]
        fn thrown_stack_removal_does_not_finish_a_pending_pickup() {
            let mut r = Replay::new();
            let hand = |action, id, mode| packet(0x9d, action, id, b"jav ", mode, body(WireLoc::RightArm));
            r.observe(hand(ItemAction::Equip, WORN, ItemMode::Equip));
            r.click_axe().unwrap();
            r.observe(marked(hand(ItemAction::Unequip, WORN, ItemMode::OnCursor)));
            r.observe(hand(ItemAction::Unknown14, RESERVE, ItemMode::Equip));
            assert_eq!(r.world.items.get(RESERVE).unwrap().place, Place::Equipped(4));
            assert_eq!(r.actions.guard().equipped(BodyLoc::RightArm), Some(ItemGuid(RESERVE)));
            assert_eq!(r.cursors(), (None, Cursor::Empty));
            r.confirm_axe();
        }

        #[test]
        fn observing_another_archer_keeps_our_hand_and_pickup() {
            let mut r = Replay::new();
            let peer = |action, id, mode| {
                let mut p = quiver(action, id, mode);
                p.owner = Some(ItemOwner { unit_type: 0, unit_id: ME + 1 });
                p
            };
            r.observe(quiver(ItemAction::Equip, WORN, ItemMode::Equip));
            r.observe(peer(ItemAction::Equip, 71, ItemMode::Equip));
            r.click_axe().unwrap();
            r.observe(marked(peer(ItemAction::Unequip, 71, ItemMode::OnCursor)));
            assert_eq!(r.cursors(), (None, Cursor::Empty));
            r.observe(peer(ItemAction::Unknown14, 72, ItemMode::Equip));
            assert!(!r.world.items.is_local(r.world.items.get(72).unwrap()));
            assert_eq!(r.world.items.get(WORN).unwrap().place, Place::Equipped(5));
            assert_eq!(r.actions.guard().equipped(BodyLoc::LeftArm), Some(ItemGuid(WORN)));
            assert_eq!(r.cursors(), (None, Cursor::Empty));
            r.confirm_axe();
        }

        #[test]
        fn ordinary_unequip_lifts_the_item() {
            let mut r = Replay::new();
            r.observe(quiver(ItemAction::Equip, WORN, ItemMode::Equip));
            r.observe(quiver(ItemAction::Unequip, WORN, ItemMode::OnCursor));
            assert_eq!(r.cursors(), (Some(WORN), Cursor::Holding(ItemGuid(WORN))));
        }

        #[test]
        fn world_unequip_does_not_imply_owned_removal() {
            let mut r = Replay::new();
            r.observe(quiver(ItemAction::Equip, WORN, ItemMode::Equip));
            r.observe(marked(packet(0x9c, ItemAction::Unequip, WORN, b"aqv ", ItemMode::OnCursor, body(WireLoc::LeftArm))));
            assert_eq!(r.cursors(), (Some(WORN), Cursor::Holding(ItemGuid(WORN))));
        }

        #[test]
        fn stale_removal_cannot_delete_a_different_owner_slot_or_base() {
            let mut r = Replay::new();
            r.observe(quiver(ItemAction::Equip, WORN, ItemMode::Equip));
            for case in 0..5 {
                let mut stale = marked(quiver(ItemAction::Unequip, WORN, ItemMode::OnCursor));
                match case {
                    0 => stale.owner.as_mut().unwrap().unit_id += 1,
                    1 => stale.item.location = Some(body(WireLoc::RightArm)),
                    2 => stale.item.base = Some(ItemBase::Code(WireCode(*b"jav "))),
                    3 => stale.item.location = None,
                    _ => stale.owner = None,
                }
                r.observe(stale);
                assert_eq!(r.world.items.get(WORN).unwrap().place, Place::Equipped(5));
                assert_eq!(r.actions.guard().equipped(BodyLoc::LeftArm), Some(ItemGuid(WORN)));
                assert_eq!(r.cursors(), (None, Cursor::Empty));
            }
        }

        #[test]
        fn depletion_without_a_spare_retires_once() {
            let mut r = Replay::new();
            r.observe(quiver(ItemAction::Equip, WORN, ItemMode::Equip));
            for _ in 0..2 {
                r.observe(marked(quiver(ItemAction::Unequip, WORN, ItemMode::OnCursor)));
                assert!(r.world.items.get(WORN).is_none());
                assert_eq!(r.actions.guard().equipped(BodyLoc::LeftArm), None);
                assert_eq!(r.cursors(), (None, Cursor::Empty));
            }
            r.click_axe().unwrap();
            r.confirm_axe();
        }

        #[test]
        fn quantity_bit_on_a_stat_update_keeps_the_quiver() {
            let mut r = Replay::new();
            r.observe(quiver(ItemAction::Equip, WORN, ItemMode::Equip));
            r.observe(marked(quiver(ItemAction::UpdateStats, WORN, ItemMode::Equip)));
            assert_eq!(r.world.items.get(WORN).unwrap().place, Place::Equipped(5));
            assert_eq!(r.actions.guard().equipped(BodyLoc::LeftArm), Some(ItemGuid(WORN)));
            assert_eq!(r.cursors(), (None, Cursor::Empty));
        }
    }

    /// Arrows that do not all fit: 1.14d sends the worn quiver (0x9C AddQuantity) with flag 0x8 and the rest stays on
    /// the cursor. The quiver is still worn, so the bow keeps its arrows.
    #[test]
    fn a_topped_up_quiver_stays_worn_with_the_rest_on_the_cursor() {
        const QUIVER: u32 = 40;
        let mut g = Game::new();
        let worn = |g: &Game| crate::play::movement::others::worn_items(&g.items, ME).any(|(b, i)| (b, i.id) == (5, QUIVER));
        let _ = g.server(packet(0x9d, ItemAction::Equip, QUIVER, b"aqv ", ItemMode::Equip, body(WireLoc::LeftArm)));
        assert!(worn(&g));
        let mut full = packet(0x9c, ItemAction::AddQuantity, QUIVER, b"aqv ", ItemMode::Equip, body(WireLoc::LeftArm));
        full.item.flags = Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::DELETED));
        let _ = g.server(full);
        assert_eq!(g.items.get(QUIVER).map(|i| i.place), Some(Place::Equipped(5)));
        assert!(worn(&g), "the topped-up quiver is still worn");
        assert_eq!(g.items.cursor().map(|c| c.id), Some(CAP), "the cursor item stays");
        assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
        // A later equipment-state packet still controls whether the quiver is usable.
        g.items.apply_no_equip(QUIVER, ME, true);
        assert!(!worn(&g));
        g.items.apply_no_equip(QUIVER, ME, false);
        assert!(worn(&g));
        assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(CAP)));
    }

    #[test]
    fn a_bag_place_waits_for_the_server_and_cues_from_its_answer() {
        let mut g = Game::new();
        let to = Location::Bag { column: 4, row: 1 };
        let put = ItemCommand::PlaceCursorItem { item: ItemGuid(CAP), cell: GridCell { x: 4, y: 1 }, page: StoragePage::Inventory };
        let s = g.place(CAP, to, &ANY).unwrap();
        assert_eq!((s.send, s.cue), (Some(put), None), "no cue before the answer");
        // One request at a time, for moves too.
        assert_eq!(g.place(CAP, to, &ANY), Err(Rejected::Busy));
        let mv = Action::MoveItem(MoveRequest { item_id: AXE, from: Location::Bag { column: 0, row: 0 }, to: Location::Bag { column: 8, row: 0 } });
        assert_eq!(g.actions.on_action(&mv, &g.items, None, 0, &ANY), Err(Rejected::Busy));
        // Unchanged until the server's packet: still on the cursor.
        assert_eq!(g.items.cursor_view().map(|c| c.id), Some(CAP));
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(4, 1, Some(InvPage::Inventory))));
        assert_eq!(s.cue, Some(SoundCue::Place));
        assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((Request::PlaceCursor { item_id: CAP, to }, Ended::Done)));
        assert_eq!((g.items.cursor_view(), g.actions.cursor()), (None, Cursor::Empty));
    }

    /// The hand rule selects 0x1B or 0x1E. Synthetic server replies move the displaced items.
    #[test]
    fn hand_rule_sends_0x1b_and_0x1e_and_the_displaced_items_follow_the_server() {
        const RIGHT: u32 = 26; // hand axe, right arm
        const LEFT: u32 = 27; // hand axe, left arm
        let never: &dyn Fn(u32, u32) -> Option<bool> = &|_, _| Some(false);
        let unknown: &dyn Fn(u32, u32) -> Option<bool> = &|_, _| None;
        let place = |g: &mut Game, to: Location, hands: &dyn Fn(u32, u32) -> Option<bool>| {
            g.actions.on_action_with_hands(&Action::PlaceCursorItem { item_id: CAP, to }, &g.items, None, 0, &ANY, hands)
        };
        let equip = |id: u32, b: WireLoc| packet(0x9d, ItemAction::Equip, id, b"hax ", ItemMode::Equip, body(b));

        // 0x1B: an empty left hand beside a right-hand item the cursor item cannot be held with.
        let mut g = Game::new();
        let _ = g.server(equip(RIGHT, WireLoc::RightArm));
        let left = Location::Equipment(BodyLoc::LeftArm as u8);
        assert_eq!(place(&mut g, left, unknown).unwrap().send, Some(ItemCommand::EquipCursorItem { item: ItemGuid(CAP), loc: BodyLoc::LeftArm }), "unknown rule: plain 0x1A");
        let mut g = Game::new();
        let _ = g.server(equip(RIGHT, WireLoc::RightArm));
        let replace = ItemCommand::EquipReplacingOppositeHand { item: ItemGuid(CAP), loc: BodyLoc::LeftArm };
        assert_eq!(place(&mut g, left, never).unwrap().send, Some(replace));
        let reply = packet(0x9d, ItemAction::IndirectlySwapBodyItem, CAP, b"cap ", ItemMode::Equip, body(WireLoc::LeftArm));
        let s = g.server(reply.clone());
        assert_eq!((s.cue, s.report.map(|r| r.ended)), (Some(SoundCue::Equip), Some(Ended::Done)), "the one 0x9D action 7 ends it");
        assert_eq!(g.items.get(CAP).map(|i| i.place), Some(Place::Equipped(5)));
        assert_eq!(g.items.get(RIGHT).map(|i| i.place), Some(Place::Cursor), "the displaced item has no packet of its own");
        assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(RIGHT)));
        let s = g.server(reply);
        assert_eq!((s.cue, g.items.get(RIGHT).map(|i| i.place)), (None, Some(Place::Cursor)), "a repeated reply moves nothing");

        // 0x1E: both hands held; the right one is the target.
        let both = |g: &mut Game| {
            let _ = g.server(equip(RIGHT, WireLoc::RightArm));
            let _ = g.server(equip(LEFT, WireLoc::LeftArm));
        };
        let right = Location::Equipment(BodyLoc::RightArm as u8);
        let mut g = Game::new();
        both(&mut g);
        let swap = ItemCommand::SwapCursorWithBothHands { item: ItemGuid(CAP), loc: BodyLoc::RightArm };
        assert_eq!(place(&mut g, right, never).unwrap().send, Some(swap));
        let s = g.server(packet(0x9d, ItemAction::AutoUnequip, LEFT, b"hax ", ItemMode::Stored, stored(2, 0, Some(InvPage::Inventory))));
        assert_eq!(s.report, None);
        let s = g.server(packet(0x9d, ItemAction::Unequip, RIGHT, b"hax ", ItemMode::OnCursor, stored(0, 0, None)));
        assert_eq!(s.report, None, "the equip comes last");
        let s = g.server(packet(0x9d, ItemAction::Equip, CAP, b"cap ", ItemMode::Equip, body(WireLoc::RightArm)));
        assert_eq!((s.cue, s.report.map(|r| r.ended)), (Some(SoundCue::Equip), Some(Ended::Done)));
        assert_eq!(g.items.get(LEFT).map(|i| i.place), Some(Place::Bag { x: 2, y: 0 }));
        assert_eq!((g.items.get(RIGHT).map(|i| i.place), g.actions.cursor()), (Some(Place::Cursor), Cursor::Holding(ItemGuid(RIGHT))));

        // No free bag position for the opposite item: the server answers 0 to a 0x1E, so the plain 0x1D stays.
        let mut g = Game::new();
        both(&mut g);
        g.items.set_bag_size([1, 3]);
        assert_eq!(place(&mut g, right, never).unwrap().send, Some(ItemCommand::SwapCursorWithBody { item: ItemGuid(CAP), loc: BodyLoc::RightArm }));

        // A planned move ends at the 0x1E: the displaced item stays on the cursor (the server chose the bag cell).
        let mut g = Game::new();
        both(&mut g);
        let pick = ItemCommand::PickUpStoredItem { item: ItemGuid(AXE) };
        let back = ItemCommand::PlaceCursorItem { item: ItemGuid(RIGHT), cell: GridCell { x: 0, y: 0 }, page: StoragePage::Inventory };
        let planned = vec![pick, ItemCommand::SwapCursorWithBody { item: ItemGuid(AXE), loc: BodyLoc::RightArm }, back];
        assert_eq!(hand_rule_steps(planned.clone(), &g.items, never), vec![pick, ItemCommand::SwapCursorWithBothHands { item: ItemGuid(AXE), loc: BodyLoc::RightArm }]);
        assert_eq!(hand_rule_steps(planned.clone(), &g.items, unknown), planned);
    }

    #[test]
    fn warlock_grimoire_equip_emits_0x1a_and_swap_emits_0x1d_beside_two_handed_melee() {
        const W: &str = "name\ttype\ttype2\tcode\t2handed\t1or2handed\tinvwidth\tinvheight\n\
            Short Staff\tstaf\t\tsst\t1\t0\t1\t3\n\
            Short Bow\tbow\t\tsbw\t1\t0\t2\t3\n";
        const A: &str = "name\ttype\ttype2\tcode\tinvwidth\tinvheight\n\
            Occult Tome\tgrim\ttier\tv11\t2\t2\n\
            Abyssal Grimoire\tqgrm\t\t@v5\t2\t2\n";
        const M: &str = "name\ttype\ttype2\tcode\tinvwidth\tinvheight\n";
        const T: &str = "ItemType\tCode\tEquiv1\tEquiv2\tShoots\tQuiver\tBeltable\tClass\n\
            Staff\tstaf\tmele\t\t\t\t\t\n\
            Melee Weapon\tmele\tweap\t\t\t\t\t\n\
            Bow\tbow\tmiss\t\tbowq\t\t\t\n\
            Missile Weapon\tmiss\tweap\t\t\t\t\t\n\
            Weapon\tweap\t\t\t\t\t\t\n\
            Grimoire\tgrim\tshld\twarl\t\t\t\twar\n\
            Sacred Grimoire\tqgrm\tgrim\tct1a\t\t\t\twar\n\
            Warlock Item\twarl\t\t\t\t\t\twar\n\
            Tiered\ttier\t\t\t\t\t\t\n\
            Craftable\tct1a\t\t\t\t\t\t\n\
            Any Shield\tshld\tarmo\t\t\t\t\t\n\
            Any Armor\tarmo\t\t\t\t\t\t\n";
        const CS: &str = "class\tTwoHandedOffHandRestrictItemType\n\
            Amazon\t\nSorceress\t\nNecromancer\t\nPaladin\t\nBarbarian\t\nDruid\t\nAssassin\t\nWarlock\tgrim\n";
        let rules = ItemRules::parse_with_charstats([Some(W), Some(A), Some(M)], Some(T), None, None, Some(CS));
        const STAFF: u32 = 30;
        const GRIM: u32 = 31;
        let left = Location::Equipment(BodyLoc::LeftArm as u8);
        let right = Location::Equipment(BodyLoc::RightArm as u8);

        let mut g = Game::new();
        let _ = g.server(packet(0x9d, ItemAction::Equip, STAFF, b"sst ", ItemMode::Equip, body(WireLoc::RightArm)));
        let _ = g.server(packet(0x9c, ItemAction::ToCursor, CAP, b"@v5 ", ItemMode::OnCursor, stored(0, 0, None)));
        let hands = |a: u32, b: u32| rules.hands_compatible(g.items.get(a)?, g.items.get(b)?, Some(7));
        let equip_step = g.actions.on_action_with_hands(
            &Action::PlaceCursorItem { item_id: CAP, to: left },
            &g.items,
            None,
            0,
            &ANY,
            &hands,
        ).unwrap();
        assert_eq!(equip_step.send, Some(ItemCommand::EquipCursorItem { item: ItemGuid(CAP), loc: BodyLoc::LeftArm }));

        let mut g = Game::new();
        let _ = g.server(packet(0x9d, ItemAction::Equip, STAFF, b"sst ", ItemMode::Equip, body(WireLoc::RightArm)));
        let _ = g.server(packet(0x9d, ItemAction::Equip, GRIM, b"v11 ", ItemMode::Equip, body(WireLoc::LeftArm)));
        let _ = g.server(packet(0x9c, ItemAction::ToCursor, CAP, b"@v5 ", ItemMode::OnCursor, stored(0, 0, None)));
        let hands = |a: u32, b: u32| rules.hands_compatible(g.items.get(a)?, g.items.get(b)?, Some(7));
        let swap_step = g.actions.on_action_with_hands(
            &Action::PlaceCursorItem { item_id: CAP, to: left },
            &g.items,
            None,
            0,
            &ANY,
            &hands,
        ).unwrap();
        assert_eq!(swap_step.send, Some(ItemCommand::SwapCursorWithBody { item: ItemGuid(CAP), loc: BodyLoc::LeftArm }));

        let mut g = Game::new();
        let _ = g.server(packet(0x9d, ItemAction::Equip, GRIM, b"v11 ", ItemMode::Equip, body(WireLoc::LeftArm)));
        let _ = g.server(packet(0x9c, ItemAction::ToCursor, CAP, b"sbw ", ItemMode::OnCursor, stored(0, 0, None)));
        let hands = |a: u32, b: u32| rules.hands_compatible(g.items.get(a)?, g.items.get(b)?, Some(7));
        let bow_step = g.actions.on_action_with_hands(
            &Action::PlaceCursorItem { item_id: CAP, to: right },
            &g.items,
            None,
            0,
            &ANY,
            &hands,
        ).unwrap();
        assert_eq!(bow_step.send, Some(ItemCommand::EquipReplacingOppositeHand { item: ItemGuid(CAP), loc: BodyLoc::RightArm }));
    }

    #[test]
    fn a_bag_footprint_over_exactly_one_item_swaps_and_that_item_reaches_the_cursor() {
        let mut g = Game::new();
        const SECOND: u32 = 25; // 1 x 3 axe beside the first one, bag 1,0
        let _ = g.server(packet(0x9c, ItemAction::PutInContainer, SECOND, b"hax ", ItemMode::Stored, stored(1, 0, Some(InvPage::Inventory))));
        // Over both axes: no command (a failed 0x1F aborts the client).
        assert_eq!(g.place(CAP, Location::Bag { column: 0, row: 1 }, &ANY), Err(Rejected::Plan(MoveRejected::Overlaps(AXE))));
        assert!(!g.actions.busy(), "nothing was sent");
        // Over the second axe only: one 0x1F at the clicked cell.
        let to = Location::Bag { column: 1, row: 1 };
        let swap = ItemCommand::SwapCursorWithStored { cursor: ItemGuid(CAP), stored: ItemGuid(SECOND), cell: GridCell { x: 1, y: 1 } };
        let s = g.place(CAP, to, &ANY).unwrap();
        assert_eq!((s.send, s.cue), (Some(swap), None), "no cue before the answer");
        assert_eq!(g.place(CAP, to, &ANY), Err(Rejected::Busy));
        // The stored item is queued first. Both swap packets confirm the exchange.
        let s = g.server(packet(0x9c, ItemAction::SwapInContainer, SECOND, b"hax ", ItemMode::OnCursor, stored(1, 0, Some(InvPage::Inventory))));
        assert_eq!(s.report, None, "the first packet alone does not confirm it");
        let s = g.server(packet(0x9c, ItemAction::SwapInContainer, CAP, b"cap ", ItemMode::Stored, stored(1, 1, Some(InvPage::Inventory))));
        assert_eq!(s.cue, Some(SoundCue::Place));
        assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((Request::PlaceCursor { item_id: CAP, to }, Ended::Done)));
        assert_eq!((g.actions.cursor(), g.items.cursor_view().map(|c| c.id)), (Cursor::Holding(ItemGuid(SECOND)), Some(SECOND)));
        assert_eq!(g.items.get(CAP).map(|i| i.place), Some(Place::Bag { x: 1, y: 1 }));
        // The second axe is the cursor item now: the next click places it (nothing was restored).
        let put = ItemCommand::PlaceCursorItem { item: ItemGuid(SECOND), cell: GridCell { x: 8, y: 0 }, page: StoragePage::Inventory };
        assert_eq!(g.place(SECOND, Location::Bag { column: 8, row: 0 }, &ANY).map(|s| s.send), Ok(Some(put)));
    }

    #[test]
    fn checks_before_sending_and_no_restore_after_a_refusal() {
        let mut g = Game::new();
        let plan = |m| -> Result<Step, Rejected> { Err(Rejected::Plan(m)) };
        assert_eq!(g.place(AXE, Location::Bag { column: 4, row: 0 }, &ANY), plan(MoveRejected::Stale), "recorded id");
        assert_eq!(g.place(CAP, Location::Bag { column: 9, row: 0 }, &ANY), plan(MoveRejected::OutOfBag));
        assert_eq!(g.place(CAP, Location::Equipment(12), &ANY), plan(MoveRejected::NoSuchSlot(12)));
        // Restrictions: the equip gate keeps a 0x1A / 0x1D local.
        let refuse = |_: u32| -> Result<(), EquipRefusal> { Err(EquipRefusal::StatsUnknown) };
        let why: Result<Step, Rejected> = Err(Rejected::Equip { item_id: CAP, why: EquipRefusal::StatsUnknown });
        assert_eq!(g.place(CAP, Location::Equipment(10), &refuse), why);
        assert_eq!(g.place(CAP, Location::Equipment(1), &refuse), why);
        assert!(!g.actions.busy(), "nothing was sent");
        // A refused place ends at once; the item stays on the cursor (no restore, no second command).
        let s = g.place(CAP, Location::Bag { column: 4, row: 0 }, &ANY).unwrap();
        assert!(s.send.is_some());
        let s = g.actions.on_event_message(EVENT_CANT_DO_THAT, &g.items, 1);
        assert_eq!((s.send, s.cue), (None, Some(SoundCue::CantDoThat)));
        let ended = s.report.unwrap().ended;
        assert!(matches!(ended, Ended::Failed { stage: Stage::Place, failure: Failure::CantDoThat, cursor: Cursor::Holding(ItemGuid(CAP)), .. }), "{ended:?}");
        // A timed-out place ends the same way.
        let _ = g.place(CAP, Location::Bag { column: 4, row: 0 }, &ANY).unwrap();
        let s = g.actions.tick(&g.items, 10 + CONFIRM_TIMEOUT_MS);
        assert_eq!(s.send, None);
        let ended = s.report.unwrap().ended;
        assert!(matches!(ended, Ended::Failed { stage: Stage::Place, failure: Failure::TimedOut, .. }), "{ended:?}");
    }

    #[test]
    fn an_empty_body_location_equips_on_the_confirmed_answer() {
        let mut g = Game::new();
        let gloves = BodyLoc::from_raw(10).unwrap();
        let s = g.place(CAP, Location::Equipment(10), &ANY).unwrap();
        assert_eq!(s.send, Some(ItemCommand::EquipCursorItem { item: ItemGuid(CAP), loc: gloves }));
        let s = g.server(packet(0x9d, ItemAction::Equip, CAP, b"cap ", ItemMode::Equip, body(WireLoc::Gloves)));
        assert_eq!((s.cue, s.report.map(|r| r.ended)), (Some(SoundCue::Equip), Some(Ended::Done)));
        assert_eq!(g.items.cursor_view(), None);
    }

    #[test]
    fn pending_cube_transfer_blocks_both_equipment_placement_forms() {
        use crate::presentation::WeaponSet;
        use crate::wire::commands::WireCommand;
        use crate::wire::item_use::{CursorUses, RELEASE_MS};

        let mut g = Game::new();
        let set = Some(WeaponSet::One);
        let frame = EquipmentFrame::capture(Some(ME), g.actions.cursor(), &g.items, set).unwrap();
        let head = BodyLoc::Head as u8;
        let click = frame.released(&frame, CAP, head, Some(HELM)).unwrap();
        let direct = Action::PlaceCursorItem { item_id: CAP, to: Location::Equipment(head) };
        let captured = Action::PlaceBodyCursor(click);
        let mut uses = CursorUses::default();
        uses.sent_command(&WireCommand::ItemToCube { item: CAP, cube: 900 }, 0);

        // A delayed reply leaves the original slot and cursor valid. A stale-click
        // check alone cannot prevent a second command for the same item.
        assert_eq!(uses.observe(&g.items, RELEASE_MS - 1), None);
        assert_eq!(click.admit(Some(ME), g.actions.cursor(), &g.items, set), Some(direct));
        let blocked = |action: Action, now| action.requires_inventory_idle() && uses.waiting(now);
        assert!(blocked(direct, RELEASE_MS - 1));
        assert!(blocked(captured, RELEASE_MS - 1));
        assert!(!blocked(Action::Resurrect, RELEASE_MS - 1));
        assert!(!blocked(captured, RELEASE_MS));
        assert!(!blocked(direct, RELEASE_MS));
        assert!(g.actions.on_action(&direct, &g.items, None, RELEASE_MS, &ANY).unwrap().send.is_some());
    }

    #[test]
    fn queued_equipment_click_keeps_the_cursor_and_displayed_slot_until_dispatch() {
        use crate::presentation::WeaponSet;

        let mut g = Game::new();
        let frame = |g: &Game, set| EquipmentFrame::capture(Some(ME), g.actions.cursor(), &g.items, set).unwrap();
        let remove = |g: &mut Game, id| {
            g.items.remove(id);
            g.actions.on_item_removed(id, &g.items, 0);
        };
        let head = BodyLoc::Head as u8;
        let arm = BodyLoc::RightArm as u8;
        let set = Some(WeaponSet::One);
        let occupied = frame(&g, set);
        let swap = occupied.released(&occupied, CAP, head, Some(HELM)).unwrap();
        let legacy = Action::PlaceCursorItem { item_id: CAP, to: Location::Equipment(head) };
        assert_eq!(swap.admit(Some(ME), g.actions.cursor(), &g.items, set), Some(legacy));
        assert!(occupied.released(&occupied, CAP, head, None).is_none());
        let hand = occupied.released(&occupied, CAP, arm, None).unwrap();
        assert!(hand.admit(Some(ME), g.actions.cursor(), &g.items, Some(WeaponSet::Two)).is_none());
        assert_eq!(swap.admit(Some(ME), g.actions.cursor(), &g.items, Some(WeaponSet::Two)), Some(legacy));

        remove(&mut g, HELM);
        let empty = frame(&g, set);
        let equip = empty.released(&empty, CAP, head, None).unwrap();
        assert_eq!(equip.admit(Some(ME), g.actions.cursor(), &g.items, set), Some(legacy));
        assert!(empty.released(&occupied, CAP, head, None).is_none());
        assert!(swap.admit(Some(ME), g.actions.cursor(), &g.items, set).is_none());

        g.server(packet(0x9d, ItemAction::Equip, HELM, b"cap ", ItemMode::Equip, body(WireLoc::Head)));
        // With only the queued GUID and slot, the original planner now elects a swap.
        assert_eq!(g.items.plan_place_cursor(CAP, Location::Equipment(head)),
                   Ok(ItemCommand::SwapCursorWithBody { item: ItemGuid(CAP), loc: BodyLoc::Head }));
        let replacement = frame(&g, set);
        assert!(replacement.released(&empty, CAP, head, Some(HELM)).is_none());
        assert!(equip.admit(Some(ME), g.actions.cursor(), &g.items, set).is_none());
        assert!(swap.admit(Some(ME), g.actions.cursor(), &g.items, set).is_none());
        assert!(replacement.released(&occupied, CAP, head, Some(HELM)).is_none());
        assert!(hand.admit(Some(ME), g.actions.cursor(), &g.items, set).is_some());
        let fresh = replacement.released(&replacement, CAP, head, Some(HELM)).unwrap();
        assert!(fresh.admit(None, g.actions.cursor(), &g.items, set).is_none());
        assert!(fresh.admit(Some(ME), Cursor::Empty, &g.items, set).is_none());

        remove(&mut g, CAP);
        g.server(packet(0x9c, ItemAction::GroundToCursor, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, None)));
        let replaced_cursor = frame(&g, set);
        assert!(fresh.admit(Some(ME), g.actions.cursor(), &g.items, set).is_none());
        assert!(replaced_cursor.released(&replacement, CAP, head, Some(HELM)).is_none());
        assert!(!g.actions.busy());
    }

    #[test]
    fn an_occupied_body_location_swaps_and_the_old_item_reaches_the_cursor() {
        let mut g = Game::new();
        let head = BodyLoc::from_raw(1).unwrap();
        let s = g.place(CAP, Location::Equipment(1), &ANY).unwrap();
        assert_eq!(s.send, Some(ItemCommand::SwapCursorWithBody { item: ItemGuid(CAP), loc: head }));
        // Both items' swap packets confirm it; the first alone does not.
        assert_eq!(g.server(packet(0x9d, ItemAction::SwapBodyItem, CAP, b"cap ", ItemMode::Equip, body(WireLoc::Head))), Step::default());
        let s = g.server(packet(0x9d, ItemAction::SwapBodyItem, HELM, b"cap ", ItemMode::OnCursor, stored(0, 0, None)));
        assert_eq!((s.cue, s.report.map(|r| r.ended)), (Some(SoundCue::Equip), Some(Ended::Done)));
        // The server's cursor now holds the old helm: the window draws that one.
        assert_eq!((g.actions.cursor(), g.items.cursor_view().map(|c| c.id)), (Cursor::Holding(ItemGuid(HELM)), Some(HELM)));
    }


    // The ground (automap): the cap on the server cursor is dropped, then picked up again (onto the cursor), and a
    // second ground item goes into storage.
    fn ground(x: u16, y: u16) -> ItemLocation {
        ItemLocation::Ground { x, y }
    }

    #[test]
    fn the_cursor_item_drops_only_as_the_cursor_item_and_leaves_on_the_ground_answer() {
        let mut g = Game::new();
        use GroundRejected as R;
        assert_eq!(g.actions.on_drop_cursor(AXE, &g.items, 0), Err(Rejected::Ground(R::Stale)), "the axe is in the bag");
        assert_eq!(plan_drop_cursor(&g.items, 99), Err(R::Stale), "the cursor holds the cap");
        let drop = ItemCommand::DropCursorItem { item: ItemGuid(CAP) };
        let s = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        assert_eq!((s.send, s.cue), (Some(drop), None), "no cue before the answer");
        // One request at a time, for every item request.
        assert_eq!(g.actions.on_drop_cursor(CAP, &g.items, 0), Err(Rejected::Busy));
        assert_eq!(g.place(CAP, Location::Bag { column: 4, row: 1 }, &ANY), Err(Rejected::Busy));
        assert_eq!(g.items.cursor_view().map(|c| c.id), Some(CAP), "unchanged until the server's packet");
        let s = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        assert_eq!(s.cue, Some(SoundCue::Drop));
        assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((Request::DropCursor { item_id: CAP }, Ended::Done)));
        assert_eq!((g.items.cursor_view(), g.actions.cursor()), (None, Cursor::Empty));
        assert_eq!(g.items.get(CAP).map(|i| (i.place, i.holder)), Some((Place::Ground { x: 5000, y: 5100 }, Holder::World)));
        // An empty cursor: nothing to drop (a ground item, a bag item, an unknown id).
        assert_eq!(plan_drop_cursor(&g.items, CAP), Err(R::NotOnCursor));
        assert_eq!(plan_drop_cursor(&g.items, AXE), Err(R::NotOnCursor));
        assert_eq!(plan_drop_cursor(&g.items, 99), Err(R::UnknownItem));
    }

    #[test]
    fn a_refused_or_unanswered_drop_keeps_the_item_on_the_cursor() {
        let mut g = Game::new();
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let s = g.actions.on_event_message(EVENT_CANT_DO_THAT, &g.items, 1);
        assert_eq!((s.send, s.cue), (None, Some(SoundCue::CantDoThat)));
        let ended = s.report.unwrap().ended;
        assert!(matches!(ended, Ended::Failed { stage: Stage::Place, failure: Failure::CantDoThat, cursor: Cursor::Holding(ItemGuid(CAP)), .. }), "{ended:?}");
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 10).unwrap();
        let s = g.actions.tick(&g.items, 10 + CONFIRM_TIMEOUT_MS);
        assert_eq!(s.send, None, "no restore: the item never left the cursor");
        assert!(matches!(s.report.unwrap().ended, Ended::Failed { stage: Stage::Place, failure: Failure::TimedOut, .. }));
        assert_eq!(g.items.cursor_view().map(|c| c.id), Some(CAP));
    }

    #[test]
    fn a_ground_item_is_picked_up_only_with_an_empty_cursor() {
        let mut g = Game::new();
        use GroundRejected as R;
        const DROPPED: u32 = 30; // 1 x 3 axe that came into view on the ground
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, DROPPED, b"hax ", ItemMode::OnGround, ground(5001, 5100)));
        assert_eq!(g.items.get(DROPPED).map(|i| i.holder), Some(Holder::World));
        let spawn = |g: &Game, id: u32| g.items.get(id).unwrap().spawn;
        let (dropped, cap, axe) = (spawn(&g, DROPPED), spawn(&g, CAP), spawn(&g, AXE));
        // The cap is on the cursor: the server would pick nothing up.
        assert_eq!(g.actions.on_ground_pickup(DROPPED, dropped, true, &g.items, 0), Err(Rejected::Ground(R::CursorBusy(CAP))));
        assert_eq!(plan_ground_pickup(&g.items, DROPPED, dropped, false), Err(R::CursorBusy(CAP)));
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        assert_eq!(plan_ground_pickup(&g.items, 99, 1, true), Err(R::UnknownItem));
        assert_eq!(plan_ground_pickup(&g.items, AXE, axe, true), Err(R::NotOnGround), "a bag item");
        // Onto the cursor: one 0x16, confirmed by the ground-to-cursor packet.
        let s = g.actions.on_ground_pickup(CAP, cap, true, &g.items, 10).unwrap();
        assert_eq!((s.send, s.cue), (Some(ItemCommand::PickUpFromGround { item: ItemGuid(CAP), to_cursor: true }), None));
        assert_eq!(g.actions.on_ground_pickup(DROPPED, dropped, false, &g.items, 10), Err(Rejected::Busy));
        // The server may walk the player there first: no timeout at the normal confirmation time.
        assert_eq!(g.actions.tick(&g.items, 10 + CONFIRM_TIMEOUT_MS).report, None);
        let s = g.server(packet(0x9c, ItemAction::GroundToCursor, CAP, b"cap ", ItemMode::OnCursor, stored(0, 0, None)));
        assert_eq!(s.cue, Some(SoundCue::PickUp));
        let request = Request::PickUpGround { item_id: CAP, to_cursor: true };
        assert_eq!(s.report.map(|r| (r.request, r.ended)), Some((request, Ended::Done)));
        assert_eq!((g.actions.cursor(), g.items.cursor_view().map(|c| c.id)), (Cursor::Holding(ItemGuid(CAP)), Some(CAP)));
        // Into storage: drop the cap again, then the server stores the other item where it chooses.
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 20).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        let s = g.actions.on_ground_pickup(DROPPED, dropped, false, &g.items, 30).unwrap();
        assert_eq!(s.send, Some(ItemCommand::PickUpFromGround { item: ItemGuid(DROPPED), to_cursor: false }));
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, DROPPED, b"hax ", ItemMode::Stored, stored(8, 0, Some(InvPage::Inventory))));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(g.items.get(DROPPED).map(|i| i.place), Some(Place::Bag { x: 8, y: 0 }));
        assert_eq!(g.actions.cursor(), Cursor::Empty);
    }

    // The window's ground pick (`crate::ground_pick`) names an id and the spawn it saw; the planner re-checks both.
    #[test]
    fn a_window_pick_of_a_reused_or_gone_ground_id_is_refused_and_a_pending_pickup_waits() {
        let mut g = Game::new();
        use GroundRejected as R;
        const DROPPED: u32 = 31;
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, DROPPED, b"hax ", ItemMode::OnGround, ground(5001, 5100)));
        let first = g.items.get(DROPPED).unwrap().spawn;
        let cap = g.items.get(CAP).unwrap().spawn;
        // Empty the server cursor: the cap goes to the ground (same item, same spawn).
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        assert_eq!(g.items.get(CAP).unwrap().spawn, cap);
        // The id comes back as another item (its removal was missed): the window's pick of the earlier spawn is
        // refused before anything is sent.
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, DROPPED, b"cap ", ItemMode::OnGround, ground(5002, 5100)));
        let second = g.items.get(DROPPED).unwrap().spawn;
        assert_eq!(second, first + 1);
        assert_eq!(g.actions.on_ground_pickup(DROPPED, first, false, &g.items, 0), Err(Rejected::Ground(R::Reused)));
        assert!(!g.actions.busy(), "nothing was sent");
        // A normal pick of the cap; while it waits, every other pick-up (the same item again too) waits.
        let s = g.actions.on_ground_pickup(CAP, cap, false, &g.items, 10).unwrap();
        assert_eq!(s.send, Some(ItemCommand::PickUpFromGround { item: ItemGuid(CAP), to_cursor: false }));
        assert_eq!(g.actions.on_ground_pickup(DROPPED, second, false, &g.items, 10), Err(Rejected::Busy));
        assert_eq!(g.actions.on_ground_pickup(CAP, cap, false, &g.items, 10), Err(Rejected::Busy));
        assert_eq!(plan_ground_pickup(&g.items, CAP, cap, false), Ok(ItemCommand::PickUpFromGround { item: ItemGuid(CAP), to_cursor: false }), "still on the ground until the answer");
        let s = g.server(packet(0x9c, ItemAction::PutInContainer, CAP, b"cap ", ItemMode::Stored, stored(6, 0, Some(InvPage::Inventory))));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!((g.actions.cursor(), g.items.get(CAP).map(|i| i.place)), (Cursor::Empty, Some(Place::Bag { x: 6, y: 0 })));
        assert_eq!(plan_ground_pickup(&g.items, CAP, cap, false), Err(R::NotOnGround), "an old pick of the stored cap");
        // An act change drops the ground items: an old pick names nothing.
        g.items.reset_ground();
        assert_eq!(plan_ground_pickup(&g.items, DROPPED, second, false), Err(R::UnknownItem));
    }

    /// A refused 0x16 removes the type-4 unit and returns it to the same spot (0x9C/02 OnGround).
    /// End the request as Refused, replay the drop with the label hidden until landing and accept
    /// the local player's event 23 once within the refusal window.
    #[test]
    fn full_bag_server_refusal_ends_the_pickup_replays_the_drop_and_takes_event_23() {
        use crate::ground_pick::{FULL_BAG_EVENT_WINDOW_MS, FullBagRefusal, ground_items};
        let mut g = Game::new();
        // The fixture starts with the cap on the cursor: drop it (the server's answer puts it on the ground).
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        const POTION: u32 = 172;
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, POTION, b"hp1 ", ItemMode::OnGround, ground(5718, 5233)));
        let _ = g.server(packet(0x9c, ItemAction::OnGround, POTION, b"hp1 ", ItemMode::OnGround, ground(5718, 5233)));
        let spawn = g.items.get(POTION).unwrap().spawn;
        let s = g.actions.on_ground_pickup_in_range(POTION, spawn, false, &g.items, 100).unwrap();
        assert_eq!(s.send, Some(ItemCommand::PickUpFromGround { item: ItemGuid(POTION), to_cursor: false }), "the 0x16 goes to the server");
        g.items.remove(POTION);
        assert_eq!(g.actions.on_item_removed(POTION, &g.items, 140).report, None, "the removal alone does not end it");
        let s = g.server(packet(0x9c, ItemAction::OnGround, POTION, b"hp1 ", ItemMode::OnGround, ground(5718, 5233)));
        let Some(Report { ended: Ended::Failed { command, failure, .. }, .. }) = s.report else { panic!("not ended: {:?}", s.report) };
        assert_eq!((command, failure), (ItemCommand::PickUpFromGround { item: ItemGuid(POTION), to_cursor: false }, Failure::CantDoThat));
        assert!(!g.actions.busy(), "the next click is free at once");
        let before = ground_items(&g.items).into_iter().find(|i| i.key.id == POTION).expect("still on the ground");
        assert!(!before.fresh_drop(), "the server's OnGround refresh is no drop");
        assert!(g.items.replay_drop(POTION));
        let after = ground_items(&g.items).into_iter().find(|i| i.key.id == POTION).unwrap();
        assert_eq!((after.key, after.subtile), (before.key, before.subtile));
        assert!(after.arrival > before.arrival && after.fresh_drop(), "the replay is a fresh drop at the same place");
        let mut r = FullBagRefusal::default();
        assert!(!r.take_event(true, 23, 0), "no pickup: the plain voice");
        // Event during the pending pickup, then refusal.
        r.sent(POTION);
        assert!(!r.take_event(false, 23, 210), "another player's event");
        assert!(!r.take_event(true, 19, 210), "another event");
        assert!(r.take_event(true, 23, 220), "the pickup's can't-carry event");
        assert!(!r.take_event(true, 23, 225), "taken once");
        r.refused(POTION, 230);
        assert!(!r.take_event(true, 23, 240), "the refusal after the taken event speaks nothing more");
        // Refusal first, then the event within the window.
        r.sent(POTION);
        r.refused(POTION, 2000);
        assert!(r.take_event(true, 23, 2100), "event after the refusal");
        r.sent(POTION);
        r.refused(POTION, 3000);
        assert!(!r.take_event(true, 23, 3000 + FULL_BAG_EVENT_WINDOW_MS + 1), "past the window");
        // A pickup that ended otherwise speaks no line.
        r.sent(POTION);
        r.ended();
        assert!(!r.take_event(true, 23, 4000), "stored or equipped");
    }

    /// Gold pickup confirms via carried-gold update + 0x0A removal,
    /// orphaned 0x0A clears in 500 ms, and an in-range ground pickup clears at CONFIRM_TIMEOUT_MS (2 s) instead of 10 s.
    #[test]
    fn ground_pickup_gold_scroll_and_timeout_unblock() {
        let mut g = Game::new();
        const GOLD_PILE: u32 = 124;
        const NEXT_ITEM: u32 = 65;
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, GOLD_PILE, b"gld ", ItemMode::OnGround, ground(5001, 5100)));
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, NEXT_ITEM, b"hax ", ItemMode::OnGround, ground(5002, 5100)));
        let gold_spawn = g.items.get(GOLD_PILE).unwrap().spawn;
        let next_spawn = g.items.get(NEXT_ITEM).unwrap().spawn;

        // 1. Gold pickup (to_cursor: true, inventory open): 0x0A then GoldGain confirms immediately, unblocking NEXT_ITEM.
        let _ = g.actions.on_ground_pickup_in_range(GOLD_PILE, gold_spawn, true, &g.items, 100).unwrap();
        assert!(g.actions.busy());
        g.items.remove(GOLD_PILE);
        assert_eq!(g.actions.on_item_removed(GOLD_PILE, &g.items, 150).report, None);
        let done = g.actions.on_gold_changed(&g.items, 160);
        assert_eq!(done.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(done.cue, Some(SoundCue::PickUp));
        assert!(!g.actions.busy());

        // 2. Unanswered in-range ground pickup clears at CONFIRM_TIMEOUT_MS (2 s) instead of 10 s.
        let _ = g.actions.on_ground_pickup_in_range(NEXT_ITEM, next_spawn, true, &g.items, 200).unwrap();
        assert_eq!(g.actions.tick(&g.items, 200 + CONFIRM_TIMEOUT_MS - 1).report, None);
        let timed = g.actions.tick(&g.items, 200 + CONFIRM_TIMEOUT_MS);
        assert!(matches!(timed.report.unwrap().ended, Ended::Failed { failure: Failure::TimedOut, .. }));
        assert!(!g.actions.busy());
    }

    /// A manual pickup of three gold sends `0A 04 <pile>` and the player event `2C 00 <player> 01 00`.
    /// The gain `19 03` may follow up to 20 frames later. Simulate 800 ms plus 100 ms of network delay,
    /// beyond the ordinary 500 ms removal timeout.
    #[test]
    fn realm_live_gold_pickup_completes_from_the_legacy_server_bytes() {
        use d2_gs::d2gs::decode_world;
        use d2_gs::monsters::MonsterPacket;
        use d2_gs::ui_commands::ServerUiPacket;
        const PILE: u32 = 13;
        let mut g = Game::new();
        let mut world = crate::world::ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned { id: ME, class: 1, name: b"Sage".to_vec(), position: d2_gs::d2gs::Position { x: 6009, y: 5082 } });
        world.apply(&WorldEvent::Attribute { id: 12, raw: 3 }); // level known, stat 14 omitted: 0 gold
        assert_eq!(world.hud.attributes.get(&14), None);
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, PILE, b"gld ", ItemMode::OnGround, ground(6007, 5085)));
        let spawn = g.items.get(PILE).unwrap().spawn;
        let sent = g.actions.on_ground_pickup_in_range(PILE, spawn, false, &g.items, 1_000).unwrap();
        assert_eq!(sent.send, Some(ItemCommand::PickUpFromGround { item: ItemGuid(PILE), to_cursor: false }));
        assert_eq!(sent.send.unwrap().encode(), [0x16, 4, 0, 0, 0, PILE as u8, 0, 0, 0, 0, 0, 0, 0]);
        // The play loop's dispatch (`play.rs`): the world applies first, then the inventory sequencer.
        let feed = |frame: &[u8], now: u64, g: &mut Game, world: &mut crate::world::ClientWorld| -> Step {
            let (event, len) = decode_world(frame).unwrap().unwrap();
            assert_eq!(len, frame.len(), "{frame:02x?}");
            world.apply(&event);
            match &event {
                WorldEvent::Monster(MonsterPacket::Removed { unit }) if unit.unit_type == 4 => {
                    g.items.remove(unit.id.0);
                    g.actions.on_item_removed(unit.id.0, &g.items, now)
                }
                WorldEvent::Ui(ServerUiPacket::GoldGain(_)) => g.actions.on_gold_changed(&g.items, now),
                WorldEvent::Attribute { id: 14, .. } => g.actions.on_gold_changed(&g.items, now),
                _ => g.actions.on_world_event(&event, &g.items, now),
            }
        };
        assert_eq!(feed(&[0x0A, 4, PILE as u8, 0, 0, 0], 1_200, &mut g, &mut world).report, None);
        assert_eq!(feed(&[0x2C, 0, ME as u8, 0, 0, 0, 1, 0], 1_200, &mut g, &mut world).report, None);
        assert_eq!(g.actions.tick(&g.items, 1_200 + 500).report, None, "the 500 ms orphan grace does not apply to gold");
        assert_eq!(g.actions.tick(&g.items, 1_200 + 900 - 1).report, None);
        let done = feed(&[0x19, 3], 1_200 + 900, &mut g, &mut world);
        assert_eq!(done.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(done.cue, Some(SoundCue::PickUp));
        assert!(!g.actions.busy());
        assert_eq!(world.hud.attributes.get(&14), Some(&3), "0x19 on an omitted stat 14 starts from 0");
        // A later rise adds; an absolute 0x1D stat 14 replaces.
        let _ = feed(&[0x19, 0xFE], 5_000, &mut g, &mut world);
        assert_eq!(world.hud.attributes.get(&14), Some(&257));
        let _ = feed(&[0x1E, 14, 0x2C, 0x01], 6_000, &mut g, &mut world);
        assert_eq!(world.hud.attributes.get(&14), Some(&300));

        // Another player takes a non-gold pile: the orphaned removal still ends after 500 ms.
        let _ = g.server(packet(0x9c, ItemAction::AddToGround, PILE + 1, b"hax ", ItemMode::OnGround, ground(6010, 5085)));
        let spawn = g.items.get(PILE + 1).unwrap().spawn;
        let _ = g.actions.on_ground_pickup_in_range(PILE + 1, spawn, false, &g.items, 7_000).unwrap();
        assert_eq!(feed(&[0x0A, 4, PILE as u8 + 1, 0, 0, 0], 7_100, &mut g, &mut world).report, None);
        let timed = g.actions.tick(&g.items, 7_100 + d2_gs::item_commands::GROUND_REMOVED_GRACE_MS);
        assert!(matches!(timed.report.unwrap().ended, Ended::Failed { failure: Failure::TimedOut, .. }));
    }

    /// Walk over a pile with zero gold and check the window's sound decision, world state and inventory
    /// sequencer for both possible replies:
    /// - `0A 04 <pile>` and `2C 00 <player> 01 00`, then the delta `19 03` up to 20 frames later.
    /// - The absolute value `1D 0E 03` during the pickup update.
    ///
    /// Before realm-live 1211 the 0x19 of a hero without stat 14 changed nothing, so the HUD stayed at 0 and the
    /// size-keyed cue (keyed on the confirmed rise) never played; the guard timed out 500 ms after the removal.
    #[test]
    fn realm_live_auto_gold_walk_over_completes_for_both_server_answers() {
        use crate::ground_pick::{ground_items, AutoGoldGate, AutoGoldPicker, GroundAmount};
        use crate::presentation::Action;
        use d2_gs::d2gs::decode_world;
        use d2_gs::monsters::MonsterPacket;
        use d2_gs::ui_commands::ServerUiPacket;
        const PILE: u32 = 13;
        let cases: [(&str, &[u8], u64); 2] = [
            ("legacy 1.14d status flush 0x19", &[0x19, 3], 900),
            ("d2-server loot pass 0x1D stat 14", &[0x1D, 14, 3], 0),
        ];
        for (label, update, delay) in cases {
            let mut g = Game::new();
            let mut world = crate::world::ClientWorld::new("Sage");
            world.apply(&WorldEvent::PlayerAssigned { id: ME, class: 1, name: b"Sage".to_vec(), position: d2_gs::d2gs::Position { x: 6008, y: 5085 } });
            world.apply(&WorldEvent::Attribute { id: 12, raw: 3 });
            let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
            let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
            let _ = g.server(packet(0x9c, ItemAction::AddToGround, PILE, b"gld ", ItemMode::OnGround, ground(6007, 5085)));
            // The installed tables read the pile as 3 gold (no catalog in this test).
            let shown = |items: &LiveItems| {
                let mut v = ground_items(items);
                for g in &mut v {
                    if g.key.id == PILE {
                        g.amount = GroundAmount::Gold(3);
                    }
                }
                v.retain(|g| g.key.id == PILE);
                v
            };
            // The HUD / inventory gold of `play::confirmed_gold` (bin crate): stat 14, else 0 once the level is known.
            let gold = |w: &crate::world::ClientWorld| w.hud.attributes.get(&14).copied().or_else(|| w.hud.attributes.contains_key(&12).then_some(0));
            assert_eq!(gold(&world), Some(0), "{label}: a known level shows 0 gold");
            let mut picker = AutoGoldPicker::default();
            let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
            let Some(Action::PickUpGroundItem { item_id, spawn, to_cursor }) = picker.poll(1_000, gate, Some([6008., 5085.]), &shown(&g.items)) else {
                panic!("{label}: the pile in reach is picked")
            };
            assert_eq!((item_id, to_cursor), (PILE, false));
            assert_eq!(picker.pickup_sound(1_000, gold(&world), Some(&shown(&g.items))), None, "{label}: the gold before");
            let sent = g.actions.on_ground_pickup_in_range(item_id, spawn, to_cursor, &g.items, 1_000).unwrap();
            assert_eq!(sent.send.unwrap().encode(), [0x16, 4, 0, 0, 0, PILE as u8, 0, 0, 0, 0, 0, 0, 0]);
            let feed = |frame: &[u8], now: u64, g: &mut Game, world: &mut crate::world::ClientWorld| -> Step {
                let (event, len) = decode_world(frame).unwrap().unwrap();
                assert_eq!(len, frame.len(), "{frame:02x?}");
                world.apply(&event);
                match &event {
                    WorldEvent::Monster(MonsterPacket::Removed { unit }) if unit.unit_type == 4 => {
                        g.items.remove(unit.id.0);
                        g.actions.on_item_removed(unit.id.0, &g.items, now)
                    }
                    WorldEvent::Ui(ServerUiPacket::GoldGain(_)) | WorldEvent::Attribute { id: 14, .. } => g.actions.on_gold_changed(&g.items, now),
                    _ => g.actions.on_world_event(&event, &g.items, now),
                }
            };
            let removed_at = 1_150;
            assert_eq!(feed(&[0x0A, 4, PILE as u8, 0, 0, 0], removed_at, &mut g, &mut world).report, None);
            assert_eq!(feed(&[0x2C, 0, ME as u8, 0, 0, 0, 1, 0], removed_at, &mut g, &mut world).report, None);
            // The window's frames until the update lands: the pile is gone, the gold has not risen, no cue.
            let mut now = removed_at;
            while now < removed_at + delay {
                assert_eq!(picker.pickup_sound(now, gold(&world), Some(&shown(&g.items))), None, "{label}: no rise yet at {now}");
                assert_eq!(g.actions.tick(&g.items, now).report, None, "{label}: the guard waits for the gold at {now}");
                now += 50;
            }
            let done = feed(update, removed_at + delay, &mut g, &mut world);
            assert_eq!(done.report.map(|r| r.ended), Some(Ended::Done), "{label}");
            assert_eq!(gold(&world), Some(3), "{label}: the HUD and the inventory panel show the 3 gold");
            assert_eq!(picker.pickup_sound(removed_at + delay + 7, gold(&world), Some(&shown(&g.items))), Some(0), "{label}: the tiny pile cue");
            assert_eq!(picker.pickup_sound(removed_at + delay + 40, gold(&world), Some(&shown(&g.items))), None, "{label}: once");
        }
    }

    /// Lifting a bag item while the Horadric Cube or Trade window
    /// is open chains a fast drop onto the in-flight 0x19 plan and turns the already-on-cursor race into a single
    /// 0x18 placement command.
    #[test]
    fn fast_bag_prepick_chains_and_resolves_race_for_cube_and_trade() {
        use d2r_ui::horadric_cube_panel::{CubeMove, CubePlace, SERVER_GRID as CUBE_GRID};
        use crate::trade_actions::{self, TradeItemMove};

        let mut g = Game::new();
        // Clear initial CAP from cursor so bag item AXE (id 2, at bag (2, 0)) can be picked up.
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        assert_eq!(g.actions.cursor(), Cursor::Empty);

        // 1. Horadric Cube fast-click chaining: pre-sent 0x19 in flight -> CubeMove chains 0x18 page 3 onto plan.rest.
        g.actions.set_open_page(Some(StoragePage::Cube));
        let birth = BagBirth::read(ME, g.items.get(AXE).unwrap()).unwrap();
        let [bx, by] = birth.cell;
        let pick = g.actions.on_bag_click(birth, &g.items, 100).unwrap();
        assert_eq!(pick.send, Some(ItemCommand::PickUpStoredItem { item: ItemGuid(AXE) }));
        g.actions.bag_pickup_written(pick.send.unwrap());
        let cube_req = CubeMove {
            item_id: AXE,
            from: CubePlace::Inventory(Location::Bag { column: bx, row: by }),
            to: CubePlace::Cube { column: 0, row: 0 },
        };
        let chained = g.actions.on_cube_move(cube_req, &g.items, CUBE_GRID, 110, &|_| Ok(())).unwrap();
        assert_eq!(chained.send, None, "chained onto in-flight 0x19");
        let after_pick = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(bx, by, Some(InvPage::Inventory))));
        assert_eq!(
            after_pick.send,
            Some(ItemCommand::PlaceCursorItem { item: ItemGuid(AXE), cell: GridCell { x: 0, y: 0 }, page: StoragePage::Cube })
        );
        let after_place = g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(0, 0, Some(InvPage::Cube))));
        assert_eq!(after_place.report.map(|r| r.ended), Some(Ended::Done));

        // 2. Trade already-on-cursor race: 0x19 already confirmed onto cursor -> Offer becomes single 0x18 page 2.
        let _ = g.server(packet(0x9c, ItemAction::PutInContainer, AXE, b"hax ", ItemMode::Stored, stored(bx, by, Some(InvPage::Inventory))));
        g.actions.set_open_page(Some(StoragePage::Trade));
        let birth = BagBirth::read(ME, g.items.get(AXE).unwrap()).unwrap();
        let pick2 = g.actions.on_bag_click(birth, &g.items, 200).unwrap();
        g.actions.bag_pickup_written(pick2.send.unwrap());
        let done_pick = g.server(packet(0x9d, ItemAction::RemoveFromContainer, AXE, b"hax ", ItemMode::OnCursor, stored(bx, by, Some(InvPage::Inventory))));
        assert_eq!(done_pick.report.map(|r| r.ended), Some(Ended::Done));
        let offer = TradeItemMove::Offer { item_id: AXE, from: Location::Bag { column: bx, row: by }, column: 1, row: 0 };
        let race = trade_actions::start(&mut g.actions, offer, true, &g.items, 220).unwrap();
        assert_eq!(
            race.send,
            Some(ItemCommand::PlaceCursorItem { item: ItemGuid(AXE), cell: GridCell { x: 1, y: 0 }, page: StoragePage::Trade })
        );
    }

    #[test]
    fn equip_click_lifts_weapon_to_server_cursor() {
        let mut g = Game::new();
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        assert_eq!(g.actions.cursor(), Cursor::Empty);
        let _ = g.server(packet(0x9d, ItemAction::Equip, AXE, b"hax ", ItemMode::Equip, crate::live_items::tests::equip(d2_items::items::BodyLoc::RightArm)));
        let step = g.actions.on_equip_click(AXE, BodyLoc::RightArm as u8, &g.items, 100).unwrap();
        assert_eq!(step.send, Some(ItemCommand::UnequipToCursor { loc: BodyLoc::RightArm }));
        let done = g.server(packet(0x9d, ItemAction::Unequip, AXE, b"hax ", ItemMode::OnCursor, crate::live_items::tests::equip(d2_items::items::BodyLoc::RightArm)));
        assert_eq!(done.report.map(|r| r.ended), Some(Ended::Done));
        assert_eq!(g.items.cursor().map(|c| c.id), Some(AXE), "weapon stays on real server cursor for W swap & unarmed sheet");
    }

    /// ZIP 44: lift the right-hand weapon, press W, then put it into the other set's right hand. The weapon switch
    /// moves only the other set's items (0x9D action 0x17), so the lifted weapon keeps its cursor ID and birth until
    /// the placement's own 0x9D Equip.
    #[test]
    fn weapon_swap_keeps_the_lifted_weapon_on_the_cursor_until_it_is_placed_in_set_two() {
        const SECOND: u32 = 30; // hand axe in set II's left hand
        let mut g = Game::new();
        let _ = g.actions.on_drop_cursor(CAP, &g.items, 0).unwrap();
        let _ = g.server(packet(0x9c, ItemAction::DropToGround, CAP, b"cap ", ItemMode::OnGround, ground(5000, 5100)));
        let arm = body;
        use d2_gs::ui_commands::ServerUiPacket;
        let _ = g.server(packet(0x9d, ItemAction::Equip, AXE, b"hax ", ItemMode::Equip, arm(WireLoc::RightArm)));
        let _ = g.server(packet(0x9d, ItemAction::Equip, SECOND, b"hax ", ItemMode::Equip, arm(WireLoc::SwitchLeftArm)));
        assert_eq!(g.actions.cursor(), Cursor::Empty);

        // The lift: 0x1C, answered by the axe's 0x9D Unequip onto the cursor.
        let s = g.actions.on_equip_click(AXE, BodyLoc::RightArm as u8, &g.items, 100).unwrap();
        assert_eq!(s.send, Some(ItemCommand::UnequipToCursor { loc: BodyLoc::RightArm }));
        let s = g.server(packet(0x9d, ItemAction::Unequip, AXE, b"hax ", ItemMode::OnCursor, arm(WireLoc::RightArm)));
        assert_eq!(s.report.map(|r| r.ended), Some(Ended::Done));
        assert!(!g.actions.busy(), "a held weapon does not hold back W");
        let held = g.items.cursor().map(|c| (c.id, c.spawn));
        assert_eq!((held.map(|h| h.0), g.actions.cursor()), (Some(AXE), Cursor::Holding(ItemGuid(AXE))));

        // W: the server's 0x97 and the other set's item moving into the active left hand.
        let s = g.actions.on_world_event(&WorldEvent::Ui(ServerUiPacket::WeaponSwitch), &g.items, 200);
        assert_eq!(s, Step::default(), "0x97 is not an item answer");
        let s = g.server(packet(0x9d, ItemAction::WeaponSwitch, SECOND, b"hax ", ItemMode::Equip, arm(WireLoc::LeftArm)));
        assert_eq!((s.send, s.cue, s.report), (None, None, None), "the swap neither sends nor ends a request");
        assert_eq!(g.items.get(SECOND).map(|i| i.place), Some(Place::Equipped(BodyLoc::LeftArm as u8)));
        assert_eq!(g.items.cursor().map(|c| (c.id, c.spawn)), held, "same cursor ID and birth after W");
        assert_eq!(g.actions.cursor(), Cursor::Holding(ItemGuid(AXE)), "the guard still holds the axe");

        // The placement into set II's empty right hand: 0x1A, confirmed by the axe's own 0x9D Equip.
        let s = g.place(AXE, Location::Equipment(BodyLoc::RightArm as u8), &ANY).unwrap();
        assert_eq!((s.send, s.cue), (Some(ItemCommand::EquipCursorItem { item: ItemGuid(AXE), loc: BodyLoc::RightArm }), None));
        assert_eq!(g.items.cursor().map(|c| (c.id, c.spawn)), held, "unchanged until the server's packet");
        let s = g.server(packet(0x9d, ItemAction::Equip, AXE, b"hax ", ItemMode::Equip, arm(WireLoc::RightArm)));
        assert_eq!((s.cue, s.report.map(|r| r.ended)), (Some(SoundCue::Equip), Some(Ended::Done)));
        assert_eq!((g.items.cursor().map(|c| c.id), g.actions.cursor()), (None, Cursor::Empty));
        assert_eq!(g.items.get(AXE).map(|i| (i.place, i.spawn)), Some((Place::Equipped(BodyLoc::RightArm as u8), held.unwrap().1)));
        assert_eq!(
            (g.actions.guard().equipped(BodyLoc::RightArm), g.actions.guard().equipped(BodyLoc::LeftArm)),
            (Some(ItemGuid(AXE)), Some(ItemGuid(SECOND))),
        );
    }
}
