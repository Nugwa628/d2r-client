//! equip: an unattended item-move run for the C2S capture (`D2R_CLIENT_ITEM_SCRIPT=moves`), off unless set.
//! A test driver only, beside the cast and gold scripts (`crate::cast_script`, `crate::gold_script`).
//!
//! To exercise the window's inventory path, pass each step as an [`Action`] to
//! `Network::on_action` (the item sequencer `InventoryActions` with its guard and equip gate, or the belt guard). The
//! script never encodes or sends an item command itself. It picks each step's item and target with the window's view
//! (`LiveItems::view`) and the planner's dry run (`LiveItems::plan_move` / `plan_place_cursor`): a step whose plan does
//! not start with the wanted commands is not a candidate.
//!
//! Each step is judged only from the server's answers: the sequencer's report (`Ended::Done` = the guard confirmed the
//! command from the server's item packets; `Failed` = 0x5A, timeout, guard refusal, send error) and the belt guard's
//! completion. One `items script:` line per step names the commands sent and the outcome; a step whose
//! precondition is missing (no free cell, no second belt item, ...) is skipped and logged.
//!
//! Steps (the window's commands; the window sends 0x19 together with its place in one request):
//!
//! | step | window action | commands |
//! |---|---|---|
//! | move | `MoveItem` bag -> free bag cell | 0x19, 0x18 |
//! | swap-stored | `MoveItem` bag -> the cell of exactly one other bag item | 0x19, 0x1F (that item ends on the cursor) |
//! | onto-item | `PlaceCursorItem` onto the one bag item clientwire's `item_use::decide` sends for | 0x21 stack, 0x28 socket, 0x29 tome, 0x2A cube |
//! | place-cursor | `PlaceCursorItem` -> free bag cell | 0x18 |
//! | unequip | `MoveItem` body location -> free bag cell | 0x1C, 0x18 |
//! | equip | `MoveItem` that item -> its empty body location | 0x19, 0x1A |
//! | swap-body | `MoveItem` bag -> occupied body location | 0x19, 0x1D (the old item stays on the cursor, items) |
//! | 0x1B / 0x1E / 0x27 | none: the window produces none of them (logged as skipped) | - |
//! | use | `UseItem` on a usable bag item (potions first) | 0x20 |
//! | drop | `DropCarriedItem` bag -> ground | 0x19, 0x17 |
//! | pick-up | `PickUpGroundItem` (to the cursor) | 0x16 |
//! | onto-item | again, with the picked-up item | 0x21 / 0x28 / 0x29 / 0x2A |
//! | place-back | `PlaceCursorItem` -> free bag cell | 0x18 |
//! | belt-pick | `BeltCell` on a belt item, empty cursor | 0x24 |
//! | belt-swap | `BeltCell` on another belt item | 0x25 |
//! | belt-place | `BeltCell` on the first item's empty slot | 0x23 |
//! | leave | `Command::Leave` | 0x69 |
//!
//! The onto-item messages leave through clientwire's `cursor_onto_item` (play.rs `PlaceCursorItem` arm), not the
//! item sequencer. The server can silently refuse a request involving the player's own item (0x21), so
//! the step is judged from the server's cursor: the cursor item leaves the cursor (Confirmed) or the step times out.
//!
//! The run starts once the world is ready (`CastFeed::ready`, else a position and a player id) for [`READY_HOLD_MS`].

use std::io;

use d2_gs::belt_commands::{BeltCommand, BeltCompletion};
use d2_gs::d2gs::Command;
use d2_gs::item_commands::{ItemCommand, Outcome};

use crate::inventory_actions::{Ended, Report};
use crate::live_items::{Holder, Place};
use crate::presentation::{self, Action, InventoryView, Location, MoveRequest};

pub const ENV: &str = "D2R_CLIENT_ITEM_SCRIPT";
const READY_HOLD_MS: u64 = 3000;
const READY_TIMEOUT_MS: u64 = 300_000;
/// No answer for a sent step after this long: logged as a script timeout, the run goes on.
const STEP_TIMEOUT_MS: u64 = 15_000;
/// Between the end of one step and the next.
const GAP_MS: u64 = 700;
/// After the last step, before Leave.
const LINGER_MS: u64 = 1500;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Move,
    SwapStored,
    OntoItem,
    PlaceCursor,
    Unequip,
    Equip,
    SwapBody,
    Unproduced,
    Use,
    Drop,
    PickUp,
    PlaceBack,
    BeltPick,
    BeltSwap,
    BeltPlace,
    /// One frame of the presented world (`D2R_CLIENT_ITEM_SCRIPT_DUMP`).
    Shot,
    /// `PickUpGroundItem` into the bag (`to_cursor: false`) of the dropped item that has no
    /// free bag cell; the server walks the hero there and refuses (removal, OnGround, event 23).
    FullBagPick,
    /// `MoveItem` of a worn item into the top cell the dropped bag item left (0x1C, 0x18), so
    /// the full bag has no room for it again.
    Block,
    /// `MoveItem` of a worn item the run moved into the bag back to its body location
    /// (0x19, 0x1A), one per step until none is left.
    Rewear,
    /// `MoveItem` of the worn torso item (body location 3) into a free bag cell (0x1C, 0x18).
    ChestOff,
    /// `MoveItem` of the runeword / ordinary body armor from the bag to the empty torso
    /// (0x19, 0x1A).
    ChestOnRuneword,
    ChestOnPlain,
    /// `MoveItem` of the runeword / ordinary body armor from the bag onto the worn torso item
    /// (0x19, 0x1D: the worn one goes to the cursor).
    ChestSwapRuneword,
    ChestSwapPlain,
    /// `PlaceCursorItem` of the cursor item on the torso (0x1A empty, 0x1D worn).
    ChestPlace,
}

/// `D2R_CLIENT_ITEM_SCRIPT=ground` drops [`GROUND_DROPS`] bag items of
/// distinct codes (largest first: armor, boots, belts draw the skinned dropped-item meshes), shoots the drop clip in
/// flight and settled, then picks every one up again and places it back into the bag, and shoots the empty ground.
pub const GROUND_DROPS: usize = 4;
pub const GROUND: [Kind; 15] = [
    Kind::Drop,
    Kind::Drop,
    Kind::Drop,
    Kind::Drop,
    Kind::Shot,
    Kind::Shot,
    Kind::PickUp,
    Kind::PlaceBack,
    Kind::Shot,
    Kind::PickUp,
    Kind::PlaceBack,
    Kind::PickUp,
    Kind::PlaceBack,
    Kind::PickUp,
    Kind::PlaceBack,
];
/// The wait after a shot (the next shot shows the settled items).
const SHOT_GAP_MS: u64 = 1200;

/// `D2R_CLIENT_ITEM_SCRIPT=fullbag` requires all 40 bag cells occupied. Drop a large item
/// such as a 1 x 3 charm and move a worn item into its top cell to prevent a fit. Attempt
/// three pickups through the window. Each refusal (removal, OnGround, event 23) replays the
/// drop with the label hidden until landing. The two-second cooldown suppresses the second
/// speech. Restore the worn item and the dropped item to their original locations.
pub const FULLBAG: [Kind; 17] = [
    Kind::Drop,
    Kind::Block,
    Kind::Shot,
    Kind::Shot,
    Kind::FullBagPick,
    Kind::Shot,
    Kind::FullBagPick,
    Kind::Shot,
    Kind::Shot,
    Kind::Shot,
    Kind::Shot,
    Kind::FullBagPick,
    Kind::Shot,
    Kind::Shot,
    Kind::Rewear,
    Kind::PickUp,
    Kind::PlaceBack,
];
/// The `fullbag` mode's wait after a shot: the second refusal lands well inside the 2 s speech cooldown of the first
/// (`hero_speech::SPEECH_COOLDOWN`), the third after four shots well outside it.
const FULLBAG_SHOT_GAP_MS: u64 = 600;

/// Whether a `size` item finds a free rectangle in the bag of `view` (the bag items' cells and sizes).
fn bag_has_room(view: &InventoryView, size: [u8; 2]) -> bool {
    let (bw, bh) = (usize::from(view.size[0]), usize::from(view.size[1]));
    let (w, h) = (usize::from(size[0].max(1)), usize::from(size[1].max(1)));
    let mut occ = vec![false; bw * bh];
    for item in bag_items(view) {
        let Location::Bag { column, row } = item.location else { continue };
        for dy in 0..usize::from(item.size[1].max(1)) {
            for dx in 0..usize::from(item.size[0].max(1)) {
                let (x, y) = (usize::from(column) + dx, usize::from(row) + dy);
                if x < bw && y < bh {
                    occ[y * bw + x] = true;
                }
            }
        }
    }
    (0..bh.saturating_sub(h - 1)).any(|y| (0..bw.saturating_sub(w - 1)).any(|x| (0..h).all(|dy| (0..w).all(|dx| !occ[(y + dy) * bw + x + dx]))))
}
pub const DUMP_ENV: &str = "D2R_CLIENT_ITEM_SCRIPT_DUMP";

/// Set `D2R_CLIENT_ITEM_SCRIPT=chest` with a worn
/// runeword body armor and an ordinary body armor in the bag (code `D2R_CLIENT_ITEM_SCRIPT_CHEST_PLAIN`, default
/// `aar`). Exercise both armors on the torso via a bag move (0x19, 0x1A) into the empty slot,
/// the bag swap (0x19, 0x1D) onto the worn one, and the cursor placement (`PlaceCursorItem`, the log's lines 237-241)
/// onto the worn one. The server must confirm each placement; the client must not refuse one locally. The character
/// ends as it started (the runeword armor worn, the ordinary one in the bag).
pub const CHEST: [Kind; 10] = [
    Kind::ChestOff,
    Kind::ChestOnRuneword,
    Kind::ChestSwapPlain,
    Kind::ChestPlace,
    Kind::ChestPlace,
    Kind::PlaceCursor,
    Kind::ChestOff,
    Kind::ChestOnPlain,
    Kind::ChestSwapRuneword,
    Kind::PlaceCursor,
];
/// The wait after the world is ready before the first step (`chest` mode; a hand script runs first).
pub const DELAY_ENV: &str = "D2R_CLIENT_ITEM_SCRIPT_DELAY_MS";
pub const CHEST_PLAIN_ENV: &str = "D2R_CLIENT_ITEM_SCRIPT_CHEST_PLAIN";
const TORSO: Location = Location::Equipment(3);

pub const STEPS: [Kind; 17] = [
    Kind::Move,
    Kind::SwapStored,
    Kind::OntoItem,
    Kind::PlaceCursor,
    Kind::Unequip,
    Kind::Equip,
    Kind::SwapBody,
    Kind::PlaceCursor, // items: the swapped-out item stays on the cursor (the original's swap)
    Kind::Unproduced,
    Kind::Use,
    Kind::Drop,
    Kind::PickUp,
    Kind::OntoItem,
    Kind::PlaceBack,
    Kind::BeltPick,
    Kind::BeltSwap,
    Kind::BeltPlace,
];

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Self::Move => "move",
            Self::SwapStored => "swap-stored",
            Self::OntoItem => "onto-item",
            Self::PlaceCursor => "place-cursor",
            Self::Unequip => "unequip",
            Self::Equip => "equip",
            Self::SwapBody => "swap-body",
            Self::Unproduced => "0x1B/0x1E/0x27",
            Self::Use => "use",
            Self::Drop => "drop",
            Self::PickUp => "pick-up",
            Self::PlaceBack => "place-back",
            Self::BeltPick => "belt-pick",
            Self::BeltSwap => "belt-swap",
            Self::BeltPlace => "belt-place",
            Self::Shot => "shot",
            Self::FullBagPick => "full-bag-pick",
            Self::Block => "block",
            Self::Rewear => "rewear",
            Self::ChestOff => "chest-off",
            Self::ChestOnRuneword => "chest-on-runeword",
            Self::ChestOnPlain => "chest-on-plain",
            Self::ChestSwapRuneword => "chest-swap-runeword",
            Self::ChestSwapPlain => "chest-swap-plain",
            Self::ChestPlace => "chest-place",
        }
    }

    fn belt(self) -> bool {
        matches!(self, Self::BeltPick | Self::BeltSwap | Self::BeltPlace)
    }
}

/// What a step needs to know (the window's view and the planner's dry runs).
pub struct Facts<'a> {
    pub view: &'a InventoryView,
    /// The server's cursor item of the local player.
    pub cursor: Option<u32>,
    /// `MoveItem`'s planned opcodes (None: the planner refuses it).
    pub plan: &'a dyn Fn(MoveRequest) -> Option<Vec<u8>>,
    /// `PlaceCursorItem`'s planned opcode.
    pub place: &'a dyn Fn(u32, Location) -> Option<u8>,
    /// The equip gate (`play::equip_gate`) of an item.
    pub equip_ok: &'a dyn Fn(u32) -> bool,
    /// An item's code.
    pub code: &'a dyn Fn(u32) -> Option<String>,
    /// The ground item `id` with its spawn (None: not on the ground).
    pub ground: &'a dyn Fn(u32) -> Option<u32>,
    /// The local player's belt items (slot, id).
    pub belt: Vec<(u8, u32)>,
    /// The bag cell and opcode the window's cursor-onto-item path sends for the cursor item (None: it would swap).
    pub onto: &'a dyn Fn(u32) -> Option<(Location, u8)>,
}

/// The next window action of a step, with the item it concerns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chosen {
    pub action: Action,
    pub item: u32,
}

#[derive(Debug)]
struct Waiting {
    kind: Kind,
    since: u64,
    item: u32,
    /// The commands handed to the session for this step.
    sent: Vec<u8>,
}

#[derive(Debug, Default)]
pub struct ItemScript {
    first: Option<u64>,
    ready_since: Option<u64>,
    started: bool,
    at: usize,
    waiting: Option<Waiting>,
    next_ms: u64,
    /// The item unequipped by `unequip` and its body location (for `equip`).
    unequipped: Option<(u32, u8)>,
    /// The item `drop` put on the ground (for `pick-up`).
    dropped: Option<u32>,
    /// The belt item `belt-pick` took and its slot.
    belt_first: Option<(u32, u8)>,
    leave_at: Option<u64>,
    done: bool,
    pub lines: Vec<String>,
    /// `ground` mode, the items its drops put on the ground (picked up last first), the frame folder and
    /// the frame the window should write now.
    ground: bool,
    dropped_items: Vec<u32>,
    from: Vec<(u32, Location)>,
    pub dump: Option<std::path::PathBuf>,
    pub shot: Option<std::path::PathBuf>,
    /// `fullbag` mode (with `ground`: place-back to where the item was worn).
    fullbag: bool,
    /// The worn items in the bag that `rewear` wears again (item, body location), and the `block` move waiting.
    absorbed: Vec<(u32, u8)>,
    block: Option<(u32, u8)>,
    /// `chest` mode, its extra start delay, the ordinary armor's code and the two armors found at the start.
    chest: bool,
    delay: u64,
    chest_plain_code: String,
    chest_runeword: Option<u32>,
    chest_plain: Option<u32>,
}

fn bag_cells(view: &InventoryView) -> impl Iterator<Item = Location> + '_ {
    (0..view.size[1]).flat_map(move |row| (0..view.size[0]).map(move |column| Location::Bag { column, row }))
}

fn bag_items(view: &InventoryView) -> impl Iterator<Item = &presentation::ItemView> {
    view.items.iter().filter(|i| matches!(i.location, Location::Bag { .. }))
}

fn body_items(view: &InventoryView) -> impl Iterator<Item = &presentation::ItemView> {
    view.items.iter().filter(|i| matches!(i.location, Location::Equipment(_)))
}

/// A `MoveItem` of `item` to the first target whose plan is exactly `want` (or starts with it when `prefix`).
fn first_move(facts: &Facts, item: &presentation::ItemView, targets: impl IntoIterator<Item = Location>, want: &[u8], prefix: bool) -> Option<Chosen> {
    targets.into_iter().filter(|to| *to != item.location).find_map(|to| {
        let request = MoveRequest { item_id: item.id, from: item.location, to };
        let plan = (facts.plan)(request)?;
        let ok = if prefix { plan.starts_with(want) } else { plan == want };
        ok.then_some(Chosen { action: Action::MoveItem(request), item: item.id })
    })
}

fn free_place(facts: &Facts, item: u32) -> Option<Chosen> {
    bag_cells(facts.view).find(|to| (facts.place)(item, *to) == Some(0x18)).map(|to| Chosen { action: Action::PlaceCursorItem { item_id: item, to }, item })
}

/// Potions first (`hp`, `mp`, `rv` codes), then any other usable bag item except the tomes.
fn use_rank(code: Option<&str>) -> u8 {
    match code {
        Some(c) if c.starts_with("hp") || c.starts_with("mp") || c.starts_with("rv") => 0,
        Some("tbk" | "ibk") => 9,
        Some(_) => 1,
        None => 5,
    }
}

impl ItemScript {
    pub fn from_env() -> Option<Self> {
        let v = std::env::var(ENV).ok()?;
        if v.trim() == "chest" {
            let delay = std::env::var(DELAY_ENV).ok().and_then(|d| d.trim().parse().ok()).unwrap_or(0);
            let plain = std::env::var(CHEST_PLAIN_ENV).ok().map(|c| c.trim().to_string()).filter(|c| !c.is_empty()).unwrap_or_else(|| "aar".into());
            eprintln!("items script: chest ({} steps, then Leave), start {delay} ms after ready, ordinary armor {plain:?}", CHEST.len());
            return Some(Self { chest: true, delay, chest_plain_code: plain, ..Self::default() });
        }
        if v.trim() == "fullbag" {
            let dump = std::env::var_os(DUMP_ENV).map(std::path::PathBuf::from);
            if let Some(d) = &dump {
                let _ = std::fs::create_dir_all(d);
            }
            eprintln!("items script: fullbag ({} steps, then Leave), frames {:?}", FULLBAG.len(), dump);
            return Some(Self { ground: true, fullbag: true, dump, ..Self::default() });
        }
        if v.trim() == "ground" {
            let dump = std::env::var_os(DUMP_ENV).map(std::path::PathBuf::from);
            if let Some(d) = &dump {
                let _ = std::fs::create_dir_all(d);
            }
            eprintln!("items script: ground ({} steps, then Leave), frames {:?}", GROUND.len(), dump);
            return Some(Self { ground: true, dump, ..Self::default() });
        }
        if v.trim() != "moves" {
            eprintln!("items script: {ENV}={v:?} is not \"moves\"; off");
            return None;
        }
        eprintln!("items script: moves ({} steps, then Leave)", STEPS.len());
        Some(Self::default())
    }

    fn log(&mut self, line: String) {
        eprintln!("items script: {line}");
        self.lines.push(line);
    }

    /// The action of step `kind` from `facts` (None: its precondition is missing; the reason).
    pub fn choose(&self, kind: Kind, facts: &Facts) -> Result<Chosen, String> {
        let view = facts.view;
        let empty_cursor = facts.cursor.is_none();
        match kind {
            Kind::Move => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                bag_items(view).find_map(|i| first_move(facts, i, bag_cells(view), &[0x19, 0x18], false)).ok_or_else(|| "no bag item with a free cell".into())
            }
            Kind::SwapStored => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let others: Vec<Location> = bag_items(view).map(|i| i.location).collect();
                bag_items(view).find_map(|i| first_move(facts, i, others.iter().copied(), &[0x19, 0x1F], false)).ok_or_else(|| "no bag item over exactly one other".into())
            }
            Kind::OntoItem => {
                let item = facts.cursor.ok_or("no cursor item")?;
                let (to, _) = (facts.onto)(item).ok_or_else(|| format!("no bag item takes cursor item {item} (stack, socket, tome or cube)"))?;
                Ok(Chosen { action: Action::PlaceCursorItem { item_id: item, to }, item })
            }
            Kind::PlaceBack if self.ground => {
                // Back to the cell or body location it was dropped from.
                let item = facts.cursor.ok_or("no cursor item")?;
                match self.from.iter().find(|(id, _)| *id == item).map(|(_, at)| *at) {
                    // A body location only when the equip gate admits the item (it refuses the non-plain qualities,
                    // whose requirements the client does not compute). Otherwise use a free bag cell to avoid blocking the cursor.
                    Some(to) if (facts.place)(item, to).is_some() && (!matches!(to, Location::Equipment(_)) || (facts.equip_ok)(item)) => {
                        Ok(Chosen { action: Action::PlaceCursorItem { item_id: item, to }, item })
                    }
                    _ => free_place(facts, item).ok_or_else(|| "no free cell for the cursor item".into()),
                }
            }
            Kind::PlaceCursor | Kind::PlaceBack => {
                let item = facts.cursor.ok_or("no cursor item")?;
                free_place(facts, item).ok_or_else(|| "no free cell for the cursor item".into())
            }
            Kind::Unequip => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                body_items(view).find_map(|i| first_move(facts, i, bag_cells(view), &[0x1C, 0x18], false)).ok_or_else(|| "no worn item with a free cell".into())
            }
            Kind::Equip => {
                let (item, loc) = self.unequipped.ok_or("nothing was unequipped")?;
                let item = bag_items(view).find(|i| i.id == item).ok_or("the unequipped item is not in the bag")?;
                if !(facts.equip_ok)(item.id) {
                    return Err(format!("the equip gate refuses item {}", item.id));
                }
                first_move(facts, item, [Location::Equipment(loc)], &[0x19, 0x1A], false).ok_or_else(|| format!("no 0x19, 0x1A plan to body location {loc}"))
            }
            Kind::SwapBody => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let worn: Vec<Location> = body_items(view).map(|i| i.location).collect();
                bag_items(view)
                    .filter(|i| (facts.equip_ok)(i.id))
                    .find_map(|i| first_move(facts, i, worn.iter().copied(), &[0x19, 0x1D], true))
                    .ok_or_else(|| "no bag item that fits an occupied body location".into())
            }
            Kind::Unproduced => Err("the window produces no 0x1B, 0x1E or 0x27 (live_items plans 0x18 / 0x19 / 0x1A / 0x1C / 0x1D / 0x1F; the cursor-onto-item path 0x21 / 0x28 / 0x29 / 0x2A; 0x22 has no 1.14d sender)".into()),
            Kind::Use => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let mut usable: Vec<&presentation::ItemView> = bag_items(view).filter(|i| i.usable).collect();
                usable.sort_by_key(|i| use_rank((facts.code)(i.id).as_deref()));
                let item = usable.first().ok_or("no usable bag item")?;
                if use_rank((facts.code)(item.id).as_deref()) == 9 {
                    return Err("only tomes are usable".into());
                }
                Ok(Chosen { action: Action::UseItem(item.id), item: item.id })
            }
            Kind::Drop => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                // A 1 x 1 bag item first (small to pick up again).
                let mut bag: Vec<&presentation::ItemView> = bag_items(view).collect();
                bag.sort_by_key(|i| u16::from(i.size[0]) * u16::from(i.size[1]));
                if self.ground {
                    // The worn items first (armor, boots, belts, gloves draw the skinned dropped-item
                    // meshes), then the bag; the largest first, one per code. Each goes back where it was.
                    let dropped: Vec<Option<String>> = self.dropped_items.iter().map(|&id| (facts.code)(id)).collect();
                    bag = body_items(view).chain(bag_items(view)).collect();
                    bag.sort_by_key(|i| (!matches!(i.location, Location::Equipment(_)), std::cmp::Reverse(u16::from(i.size[0]) * u16::from(i.size[1]))));
                    bag.retain(|i| !dropped.contains(&(facts.code)(i.id)));
                    // A worn item goes on the ground only when it can be worn again (the equip gate admits it).
                    bag.retain(|i| !matches!(i.location, Location::Equipment(_)) || (facts.equip_ok)(i.id));
                }
                if self.fullbag {
                    // The largest bag charm of more than one cell (`cm2` / `cm3`: the charm item types have
                    // no body location in itemtypes.txt. The equip gate admits charms and the planner checks no
                    // item type), so the server can neither store nor equip it once its top cell is blocked.
                    if bag_has_room(view, [1, 1]) {
                        return Err("the bag has a free cell: not full".into());
                    }
                    let charm = |i: &presentation::ItemView| matches!((facts.code)(i.id).as_deref().map(str::trim), Some("cm1" | "cm2" | "cm3"));
                    bag = bag_items(view).filter(|i| u16::from(i.size[0]) * u16::from(i.size[1]) > 1 && charm(i)).collect();
                    bag.sort_by_key(|i| std::cmp::Reverse(u16::from(i.size[0]) * u16::from(i.size[1])));
                    if bag.is_empty() {
                        return Err("no bag charm of more than one cell".into());
                    }
                }
                let item = bag.first().ok_or("no bag item")?;
                Ok(Chosen { action: Action::DropCarriedItem { item_id: item.id, from: d2r_ui::stash_panel::StashPlace::Inventory(item.location), stash_opened: None }, item: item.id })
            }
            Kind::PickUp => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let item = if self.ground { self.dropped_items.last().copied() } else { self.dropped }.ok_or("nothing was dropped")?;
                let spawn = (facts.ground)(item).ok_or("the dropped item is not on the ground")?;
                Ok(Chosen { action: Action::PickUpGroundItem { item_id: item, spawn, to_cursor: true }, item })
            }
            Kind::FullBagPick => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let item = self.dropped_items.last().copied().ok_or("nothing was dropped")?;
                let spawn = (facts.ground)(item).ok_or("the dropped item is not on the ground")?;
                Ok(Chosen { action: Action::PickUpGroundItem { item_id: item, spawn, to_cursor: false }, item })
            }
            Kind::Block => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let item = self.dropped_items.last().copied().ok_or("nothing was dropped")?;
                let at = self.from.iter().find(|(id, _)| *id == item).map(|(_, at)| *at).ok_or("the dropped item's cell is unknown")?;
                if !matches!(at, Location::Bag { .. }) {
                    return Err(format!("the dropped item came from {at:?}, not the bag"));
                }
                body_items(view).find_map(|i| first_move(facts, i, [at], &[0x1C, 0x18], false)).ok_or_else(|| format!("no worn item with a 0x1C, 0x18 plan to {at:?}"))
            }
            Kind::Rewear => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let &(id, loc) = self.absorbed.last().ok_or("no worn item in the bag to wear again")?;
                let item = bag_items(view).find(|i| i.id == id).ok_or_else(|| format!("item {id} is not in the bag"))?;
                first_move(facts, item, [Location::Equipment(loc)], &[0x19, 0x1A], false).ok_or_else(|| format!("no 0x19, 0x1A plan of item {id} to body location {loc}"))
            }
            Kind::BeltPick => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let (slot, item) = *facts.belt.first().ok_or("no belt item")?;
                Ok(Chosen { action: Action::BeltCell { slot, item_id: Some(item) }, item })
            }
            Kind::BeltSwap => {
                let (first, _) = self.belt_first.ok_or("belt-pick took nothing")?;
                if facts.cursor != Some(first) {
                    return Err("the first belt item is not on the cursor".into());
                }
                let (slot, item) = *facts.belt.iter().find(|(_, id)| *id != first).ok_or("no second belt item")?;
                Ok(Chosen { action: Action::BeltCell { slot, item_id: Some(item) }, item })
            }
            Kind::BeltPlace => {
                let (_, slot) = self.belt_first.ok_or("belt-pick took nothing")?;
                let item = facts.cursor.ok_or("no cursor item")?;
                if facts.belt.iter().any(|(s, _)| *s == slot) {
                    return Err(format!("belt slot {slot} is not empty"));
                }
                Ok(Chosen { action: Action::BeltCell { slot, item_id: None }, item })
            }
            Kind::ChestOff => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let worn = body_items(view).find(|i| i.location == TORSO).ok_or("nothing is worn on the torso")?;
                first_move(facts, worn, bag_cells(view), &[0x1C, 0x18], false).ok_or_else(|| format!("no 0x1C, 0x18 plan of torso item {} to a bag cell", worn.id))
            }
            Kind::ChestOnRuneword | Kind::ChestOnPlain | Kind::ChestSwapRuneword | Kind::ChestSwapPlain => {
                if !empty_cursor {
                    return Err("the cursor holds an item".into());
                }
                let runeword = matches!(kind, Kind::ChestOnRuneword | Kind::ChestSwapRuneword);
                let id = if runeword { self.chest_runeword } else { self.chest_plain }
                    .ok_or_else(|| format!("no {} body armor was found at the start", if runeword { "runeword" } else { "ordinary" }))?;
                let item = bag_items(view).find(|i| i.id == id).ok_or_else(|| format!("item {id} is not in the bag"))?;
                let want: &[u8] = if matches!(kind, Kind::ChestOnRuneword | Kind::ChestOnPlain) { &[0x19, 0x1A] } else { &[0x19, 0x1D] };
                first_move(facts, item, [TORSO], want, false).ok_or_else(|| format!("no {want:02X?} plan of item {id} to the torso"))
            }
            Kind::ChestPlace => {
                let item = facts.cursor.ok_or("no cursor item")?;
                (facts.place)(item, TORSO).ok_or_else(|| format!("no plan places cursor item {item} on the torso"))?;
                Ok(Chosen { action: Action::PlaceCursorItem { item_id: item, to: TORSO }, item })
            }
            Kind::Shot => Err("a shot is no window action".into()),
        }
    }

    /// The sequencer's report of the request the script started.
    pub fn report(&mut self, report: &Report, cursor: Option<u32>) {
        let Some(w) = self.waiting.as_ref() else { return };
        if w.kind.belt() {
            return;
        }
        let outcome = match report.ended {
            Ended::Done => "Confirmed".to_string(),
            Ended::Failed { stage, command, failure, .. } => format!("{failure:?} at {stage:?} (0x{:02X})", command.opcode()),
        };
        self.finish(outcome, cursor);
    }

    /// The belt guard's completion.
    pub fn belt_done(&mut self, done: &BeltCompletion, cursor: Option<u32>) {
        let Some(w) = self.waiting.as_mut() else { return };
        if !w.kind.belt() {
            return;
        }
        w.sent.push(match done.command {
            BeltCommand::PlaceCursorItem { .. } => 0x23,
            BeltCommand::PickUp { .. } => 0x24,
            BeltCommand::SwapCursorItem { .. } => 0x25,
            BeltCommand::Use { .. } => 0x26,
            BeltCommand::StoredToBelt { .. } => 0x63,
        });
        let outcome = match done.outcome {
            Outcome::Confirmed => "Confirmed".to_string(),
            Outcome::Refused => "Refused (0x5A)".to_string(),
            Outcome::TimedOut => "timeout".to_string(),
            o => format!("{o:?}"),
        };
        self.finish(outcome, cursor);
    }

    /// An item command the session wrote for the step.
    pub fn sent(&mut self, command: &ItemCommand) {
        self.sent_opcode(command.opcode());
    }

    /// A message the window's cursor-onto-item path wrote for the step (play.rs equip HOOK).
    pub fn sent_opcode(&mut self, opcode: u8) {
        if let Some(w) = self.waiting.as_mut() {
            w.sent.push(opcode);
        }
    }

    fn finish(&mut self, outcome: String, cursor: Option<u32>) {
        let Some(w) = self.waiting.take() else { return };
        let sent: Vec<String> = w.sent.iter().map(|o| format!("0x{o:02X}")).collect();
        let confirmed = outcome == "Confirmed";
        let mut next = self.at + 1;
        match (w.kind, confirmed) {
            // The worn item now blocks the dropped item's cell (worn again by `rewear`).
            (Kind::Block, true) => {
                if let Some(b) = self.block.take() {
                    self.absorbed.push(b);
                }
            }
            // The server took the item after all (it found room): no full-bag test; logged, the run goes on.
            (Kind::FullBagPick, true) => {
                self.dropped_items.retain(|&id| id != w.item);
                self.log(format!("fullbag: the server took item {} (no refusal: the bag had room)", w.item));
            }
            (Kind::Rewear, _) => {
                self.absorbed.pop();
                if !self.absorbed.is_empty() {
                    next = self.at;
                }
            }
            (Kind::Unequip, true) => {}
            (Kind::Drop, true) => {
                self.dropped = Some(w.item);
                self.dropped_items.push(w.item);
            }
            (Kind::PickUp, true) => self.dropped_items.retain(|&id| id != w.item),
            (Kind::BeltPick, true) => {}
            _ => {}
        }
        let from = self.from.iter().find(|(id, _)| *id == w.item).map(|(_, at)| format!(" (from {at:?})")).unwrap_or_default();
        self.log(format!("{} item {}{from} sent [{}] -> {outcome}; cursor {cursor:?}", w.kind.name(), w.item, sent.join(", ")));
        self.at = next;
    }

    /// Records what a chosen step needs later (before it is sent).
    fn remember(&mut self, kind: Kind, chosen: &Chosen, facts: &Facts) {
        if let (Kind::Drop, Action::DropCarriedItem { item_id, from: d2r_ui::stash_panel::StashPlace::Inventory(at), .. }) = (kind, chosen.action) {
            self.from.push((item_id, at));
        }
        match (kind, chosen.action) {
            (Kind::Unequip, Action::MoveItem(MoveRequest { from: Location::Equipment(loc), .. })) => self.unequipped = Some((chosen.item, loc)),
            (Kind::BeltPick, Action::BeltCell { slot, .. }) => self.belt_first = Some((chosen.item, slot)),
            (Kind::Block, Action::MoveItem(MoveRequest { from: Location::Equipment(loc), .. })) => self.block = Some((chosen.item, loc)),
            _ => {}
        }
        let _ = facts;
    }

    /// The next action (None: nothing this tick; `Err(())`: send Leave).
    pub fn tick(&mut self, now: u64, ready: bool, facts: &Facts, busy: bool) -> Result<Option<Chosen>, ()> {
        if self.done {
            return Ok(None);
        }
        let first = *self.first.get_or_insert(now);
        if !self.started {
            if ready {
                let since = *self.ready_since.get_or_insert(now);
                if now >= since + READY_HOLD_MS + self.delay {
                    self.started = true;
                    self.next_ms = now;
                    let bag = bag_items(facts.view).count();
                    let worn = body_items(facts.view).count();
                    self.log(format!("world ready at {now} ms: {bag} bag items, {worn} worn, {} belt items, cursor {:?}", facts.belt.len(), facts.cursor));
                    if self.fullbag {
                        let bag: Vec<String> = bag_items(facts.view).map(|i| format!("{}:{:?}@{:?}{}x{}", i.id, (facts.code)(i.id), i.location, i.size[0], i.size[1])).collect();
                        self.log(format!("fullbag: bag {:?} items {bag:?}", facts.view.size));
                        let worn: Vec<String> = body_items(facts.view)
                            .map(|i| format!("{}:{:?}{}x{} room {}", i.id, (facts.code)(i.id), i.size[0], i.size[1], bag_has_room(facts.view, i.size)))
                            .collect();
                        self.log(format!("fullbag: worn items {worn:?}"));
                    }
                    if self.chest {
                        // The worn torso item is the runeword armor, the bag item of the ordinary code the other.
                        self.chest_runeword = body_items(facts.view).find(|i| i.location == TORSO).map(|i| i.id);
                        let plain = self.chest_plain_code.clone();
                        self.chest_plain = bag_items(facts.view).find(|i| (facts.code)(i.id).is_some_and(|c| c.trim() == plain)).map(|i| i.id);
                        let describe = |id: Option<u32>| id.map(|id| format!("{id} {:?} equip gate {}", (facts.code)(id), (facts.equip_ok)(id)));
                        let (rw, plain) = (describe(self.chest_runeword), describe(self.chest_plain));
                        self.log(format!("chest: worn torso (runeword) {rw:?}, bag armor {plain:?}"));
                    }
                }
            } else {
                self.ready_since = None;
                if now >= first + READY_TIMEOUT_MS {
                    self.log(format!("the world was not ready in {} s; leaving", READY_TIMEOUT_MS / 1000));
                    self.done = true;
                    return Err(());
                }
            }
            return Ok(None);
        }
        if let Some(w) = &self.waiting {
            // onto-item: the server's cursor no longer holds the item (stacked, socketed, in the tome or the cube).
            if w.kind == Kind::OntoItem && !w.sent.is_empty() && facts.cursor != Some(w.item) {
                self.finish("Confirmed (the server's cursor no longer holds it)".into(), facts.cursor);
                self.next_ms = now + GAP_MS;
                return Ok(None);
            }
            if now >= w.since + STEP_TIMEOUT_MS {
                self.finish(format!("no answer in {} s (script timeout)", STEP_TIMEOUT_MS / 1000), facts.cursor);
                self.next_ms = now + GAP_MS;
            }
            return Ok(None);
        }
        if busy || now < self.next_ms {
            return Ok(None);
        }
        let steps: &[Kind] = if self.chest { &CHEST } else if self.fullbag { &FULLBAG } else if self.ground { &GROUND } else { &STEPS };
        let Some(&kind) = steps.get(self.at) else {
            let at = *self.leave_at.get_or_insert(now + LINGER_MS);
            if now >= at {
                self.log("done; Leave (0x69)".into());
                self.done = true;
                return Err(());
            }
            return Ok(None);
        };
        if kind == Kind::Shot {
            let name = format!("{:02}-shot-{now}.png", self.at);
            self.log(format!("shot {name}: {} item(s) on the ground {:?}", self.dropped_items.len(), self.dropped_items));
            self.shot = self.dump.as_ref().map(|d| d.join(name));
            self.at += 1;
            self.next_ms = now + if self.fullbag { FULLBAG_SHOT_GAP_MS } else { SHOT_GAP_MS };
            return Ok(None);
        }
        match self.choose(kind, facts) {
            Ok(chosen) => {
                if self.chest {
                    let gate = (facts.equip_ok)(chosen.item);
                    self.log(format!("{}: {:?} (item {} {:?}, client equip gate {gate})", kind.name(), chosen.action, chosen.item, (facts.code)(chosen.item)));
                }
                self.remember(kind, &chosen, facts);
                self.waiting = Some(Waiting { kind, since: now, item: chosen.item, sent: Vec::new() });
                self.next_ms = now + GAP_MS;
                Ok(Some(chosen))
            }
            Err(why) => {
                self.log(format!("{} skipped: {why}", kind.name()));
                self.at += 1;
                Ok(None)
            }
        }
    }

    /// After the action was handed to the window path: nothing pending and no report means it was not sent.
    pub fn after_action(&mut self, busy: bool, cursor: Option<u32>) {
        if busy {
            return;
        }
        if self.waiting.as_ref().is_some_and(|w| w.sent.is_empty()) {
            self.finish("not sent (refused by the window path; see its inventory / belt line)".into(), cursor);
        }
    }
}

/// The opcode of a cursor-onto-item command (`crate::wire::commands` table).
fn onto_opcode(command: &crate::wire::commands::WireCommand) -> Option<u8> {
    use crate::wire::commands::WireCommand as W;
    match command {
        W::StackItem { .. } => Some(0x21),
        W::InsertSocket { .. } => Some(0x28),
        W::ScrollToTome { .. } => Some(0x29),
        W::ItemToCube { .. } => Some(0x2A),
        _ => None,
    }
}

impl super::Network {
    /// equip: one tick of the item-move script (false: it sent Leave).
    pub(super) fn item_script(&mut self) -> io::Result<bool> {
        if self.item_script.is_none() {
            return Ok(true);
        }
        let now = self.now_ms();
        let ready = match &self.cast_feed {
            Some(feed) => feed.ready() && self.world.position.is_some(),
            None => self.world.position.is_some() && self.world.player_id.is_some(),
        };
        let view = self.world.items.view();
        let busy = self.inventory.busy() || self.belt.busy();
        let step = {
            let items = &self.world.items;
            let stats = self.player_stats();
            let (rules, sockets) = (self.rules.as_ref(), &self.sockets_filled);
            let reqs = &self.requirement_views;
            let price_wire = &self.price_wire;
            let expansion = Some(self.session.flags.expansion);
            let totals = self.quality_totals();
            let plan = |r: MoveRequest| items.plan_move(r).ok().map(|p| p.iter().map(ItemCommand::opcode).collect());
            let place = |id: u32, to: Location| items.plan_place_cursor(id, to).ok().map(|c| c.opcode());
            // Full equip gate across all qualities & runewords when enabled, else quality route.
            let quality = super::QualityGate { views: &self.requirement_views, prices: &self.price_wire, totals, expansion: self.session.flags.expansion };
            let equip_ok = |id: u32| {
                if crate::item_requirements::equip_all_qualities_on() {
                    match super::equip_check(rules, items, sockets, id, stats) {
                        Ok(()) => true,
                        Err(
                            crate::inventory_actions::EquipRefusal::QualityRequirements(_)
                            | crate::inventory_actions::EquipRefusal::Runeword
                            | crate::inventory_actions::EquipRefusal::SocketedRequirementUnknown(_)
                            | crate::inventory_actions::EquipRefusal::StrengthTooLow { .. }
                            | crate::inventory_actions::EquipRefusal::DexterityTooLow { .. },
                        ) => {
                            let Some(r) = rules else { return false };
                            let Some(item) = items.get(id) else { return false };
                            reqs.check_equip(r, items, sockets.get(&id).copied(), item, stats, totals, expansion, &|l| price_wire.header(l)).is_ok()
                        }
                        Err(_) => false,
                    }
                } else {
                    super::equip_gate(rules, items, sockets, id, stats, &quality).is_ok()
                }
            };
            let code = |id: u32| items.get(id).and_then(|i| i.code.as_ref().map(|c| c.as_str().to_string()));
            let ground = |id: u32| items.get(id).filter(|i| matches!(i.place, Place::Ground { .. }) && i.holder == Holder::World).map(|i| i.spawn);
            let belt = items.belt().into_iter().map(|(s, i)| (s, i.id)).collect();
            // The dry run of clientwire's cursor-onto-item decision (read only) on each bag item's cell.
            let books = crate::wire::item_use::BookRows::installed();
            let onto = |cursor: u32| {
                view.items.iter().find_map(|i| {
                    let Location::Bag { column, row } = i.location else { return None };
                    match crate::wire::item_use::decide(items, books, cursor, column, row) {
                        crate::wire::item_use::Decision::Send(c) => onto_opcode(&c).map(|op| (i.location, op)),
                        _ => None,
                    }
                })
            };
            let facts = Facts { view: &view, cursor: items.cursor().map(|c| c.id), plan: &plan, place: &place, equip_ok: &equip_ok, code: &code, ground: &ground, belt, onto: &onto };
            self.item_script.as_mut().map(|s| s.tick(now, ready, &facts, busy))
        };
        if let (Some(path), Some(feed)) = (self.item_script.as_mut().and_then(|s| s.shot.take()), self.cast_feed.as_ref()) {
            feed.dump(path); // The ground mode's frame
        }
        match step {
            Some(Err(())) => {
                self.session.send(Command::Leave)?;
                Ok(false)
            }
            Some(Ok(Some(chosen))) => {
                eprintln!("items script: {:?} (code {:?})", chosen.action, self.world.items.get(chosen.item).and_then(|i| i.code.as_ref().map(|c| c.as_str().to_string())));
                let go = self.on_action(chosen.action)?;
                let busy = self.inventory.busy() || self.belt.busy();
                let cursor = self.world.items.cursor().map(|c| c.id);
                if let Some(s) = self.item_script.as_mut() {
                    s.after_action(busy, cursor);
                }
                Ok(go)
            }
            _ => Ok(true),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(id: u32, location: Location, size: [u8; 2], usable: bool) -> presentation::ItemView {
        presentation::ItemView { id, label: String::new(), size, location, art: None, classic_art: None, usable, hover: Default::default() }
    }

    /// The fullbag mode drops the largest bag item no body location takes, blocks its top cell with a worn
    /// item, picks it up into the bag, wears the worn item again and puts the dropped item back.
    #[test]
    fn fullbag_mode_drops_a_charm_blocks_its_cell_and_restores_the_character() {
        // A full 3 x 3 bag: a 1 x 3 charm (9), six 1 x 1 items; a worn ring (7) and armor (8).
        let mut items = vec![item(9, Location::Bag { column: 0, row: 0 }, [1, 3], false)];
        for (n, (c, r)) in [(1, 0), (2, 0), (1, 1), (2, 1), (1, 2), (2, 2)].into_iter().enumerate() {
            items.push(item(20 + n as u32, Location::Bag { column: c, row: r }, [1, 1], false));
        }
        items.push(item(7, Location::Equipment(6), [1, 1], false));
        items.push(item(8, Location::Equipment(3), [2, 3], false));
        let view = InventoryView { size: [3, 3], items };
        assert!(!bag_has_room(&view, [1, 1]));
        let plan = |r: MoveRequest| match (r.item_id, r.to) {
            (7, Location::Bag { column: 0, row: 0 }) => Some(vec![0x1C, 0x18]),
            (7, Location::Equipment(6)) => Some(vec![0x19, 0x1A]),
            _ => None,
        };
        let place = |_: u32, to: Location| (to == Location::Bag { column: 0, row: 0 }).then_some(0x18);
        let worn_only = |_: u32| true; // The equip gate also admits charms.
        let code = |id: u32| Some(if id == 9 { "cm3".to_string() } else { format!("c{id}") });
        let ground = |id: u32| (id == 9).then_some(99);
        let onto = |_: u32| None;
        let facts = Facts { view: &view, cursor: None, plan: &plan, place: &place, equip_ok: &worn_only, code: &code, ground: &ground, belt: vec![], onto: &onto };
        let mut s = ItemScript { ground: true, fullbag: true, ..ItemScript::default() };
        let drop = s.choose(Kind::Drop, &facts).unwrap();
        assert!(matches!(drop.action, Action::DropCarriedItem { item_id: 9, .. }), "the charm, not a worn item");
        s.remember(Kind::Drop, &drop, &facts);
        s.dropped_items.push(9);
        // After the drop: the charm's three cells are free; the ring blocks the top one.
        let dropped = InventoryView { size: [3, 3], items: view.items.iter().filter(|i| i.id != 9).cloned().collect() };
        let facts = Facts { view: &dropped, ..facts };
        let block = s.choose(Kind::Block, &facts).unwrap();
        assert!(matches!(block.action, Action::MoveItem(MoveRequest { item_id: 7, from: Location::Equipment(6), to: Location::Bag { column: 0, row: 0 } })));
        s.remember(Kind::Block, &block, &facts);
        s.waiting = Some(Waiting { kind: Kind::Block, since: 0, item: 7, sent: vec![0x1C, 0x18] });
        s.finish("Confirmed".into(), None);
        assert_eq!(s.absorbed, vec![(7, 6)]);
        assert_eq!(s.choose(Kind::FullBagPick, &facts).unwrap().action, Action::PickUpGroundItem { item_id: 9, spawn: 99, to_cursor: false });
        // A refusal keeps the charm on the ground for the next pick-up.
        s.waiting = Some(Waiting { kind: Kind::FullBagPick, since: 0, item: 9, sent: vec![0x16] });
        s.finish("CantDoThat at Confirm (0x16)".into(), None);
        assert_eq!(s.dropped_items, vec![9]);
        // The ring goes back to its body location, then nothing is left to wear.
        let blocked = InventoryView {
            size: [3, 3],
            items: dropped.items.iter().map(|i| if i.id == 7 { item(7, Location::Bag { column: 0, row: 0 }, [1, 1], false) } else { i.clone() }).collect(),
        };
        let facts = Facts { view: &blocked, ..facts };
        assert!(matches!(s.choose(Kind::Rewear, &facts).unwrap().action, Action::MoveItem(MoveRequest { item_id: 7, to: Location::Equipment(6), .. })));
        s.waiting = Some(Waiting { kind: Kind::Rewear, since: 0, item: 7, sent: vec![0x19, 0x1A] });
        s.finish("Confirmed".into(), None);
        assert!(s.absorbed.is_empty() && s.choose(Kind::Rewear, &facts).is_err());
        // The charm goes back to its cell from the cursor.
        let held = Facts { cursor: Some(9), ..facts };
        assert_eq!(s.choose(Kind::PlaceBack, &held).unwrap().action, Action::PlaceCursorItem { item_id: 9, to: Location::Bag { column: 0, row: 0 } });
        assert_eq!(FULLBAG.iter().filter(|k| **k == Kind::FullBagPick).count(), 3);
    }

    /// Chest mode puts each armor on the torso by
    /// every route (bag move, bag swap, cursor placement) and ends with the runeword armor worn again.
    #[test]
    fn chest_mode_puts_both_armors_on_the_torso_by_every_route() {
        let armor = |id: u32, at: Location| item(id, at, [2, 3], false);
        let start = InventoryView { size: [10, 4], items: vec![armor(4, TORSO), armor(5, Location::Bag { column: 0, row: 0 })] };
        let plan = |r: MoveRequest| match (r.from, r.to) {
            (TORSO, Location::Bag { column: 2, row: 0 }) => Some(vec![0x1C, 0x18]),
            (Location::Bag { .. }, TORSO) => Some(vec![0x19, 0x1A]),
            _ => None,
        };
        let place = |_: u32, to: Location| (to == TORSO).then_some(0x1D).or((to == Location::Bag { column: 2, row: 0 }).then_some(0x18));
        let gate = |_: u32| true;
        let code = |id: u32| Some(if id == 5 { "aar".to_string() } else { "xtp".to_string() });
        let ground = |_: u32| None;
        let onto = |_: u32| None;
        let facts = Facts { view: &start, cursor: None, plan: &plan, place: &place, equip_ok: &gate, code: &code, ground: &ground, belt: vec![], onto: &onto };
        let mut s = ItemScript { chest: true, chest_plain_code: "aar".into(), chest_runeword: Some(4), chest_plain: Some(5), ..ItemScript::default() };
        assert_eq!(s.choose(Kind::ChestOff, &facts).unwrap().action, Action::MoveItem(MoveRequest { item_id: 4, from: TORSO, to: Location::Bag { column: 2, row: 0 } }));
        let both_in_bag = InventoryView { size: [10, 4], items: vec![armor(4, Location::Bag { column: 2, row: 0 }), armor(5, Location::Bag { column: 0, row: 0 })] };
        let facts = Facts { view: &both_in_bag, ..facts };
        assert_eq!(s.choose(Kind::ChestOnRuneword, &facts).unwrap().action, Action::MoveItem(MoveRequest { item_id: 4, from: Location::Bag { column: 2, row: 0 }, to: TORSO }));
        assert_eq!(s.choose(Kind::ChestOnPlain, &facts).unwrap().item, 5);
        assert!(s.choose(Kind::ChestSwapPlain, &facts).is_err(), "the 0x1D plan needs a worn torso item");
        let plan_swap = |r: MoveRequest| matches!((r.from, r.to), (Location::Bag { .. }, TORSO)).then(|| vec![0x19, 0x1D]);
        let worn = Facts { view: &start, plan: &plan_swap, belt: vec![], ..facts };
        assert_eq!(s.choose(Kind::ChestSwapPlain, &worn).unwrap().action, Action::MoveItem(MoveRequest { item_id: 5, from: Location::Bag { column: 0, row: 0 }, to: TORSO }));
        let held = Facts { cursor: Some(4), ..worn };
        assert_eq!(s.choose(Kind::ChestPlace, &held).unwrap().action, Action::PlaceCursorItem { item_id: 4, to: TORSO });
        assert!(s.choose(Kind::ChestOff, &held).is_err(), "nothing moves while the cursor holds an item");
        assert_eq!(CHEST.iter().filter(|k| matches!(k, Kind::ChestPlace)).count(), 2);
        assert_eq!(CHEST.last(), Some(&Kind::PlaceCursor));
        s.chest_plain = None;
        assert!(s.choose(Kind::ChestOnPlain, &facts).is_err());
    }

    /// The ground mode drops a worn item only when the equip gate admits it, and a cursor
    /// item whose body location the gate refuses goes to a free bag cell instead of staying on the cursor.
    #[test]
    fn ground_mode_keeps_refused_worn_items_and_places_them_in_the_bag() {
        let view = InventoryView { size: [3, 1], items: vec![item(5, Location::Bag { column: 0, row: 0 }, [1, 1], false), item(7, Location::Equipment(1), [2, 2], false)] };
        let plan = |_: MoveRequest| -> Option<Vec<u8>> { None };
        let place = |_: u32, to: Location| matches!(to, Location::Bag { column: 2, row: 0 } | Location::Equipment(1)).then_some(0x18);
        let only5 = |id: u32| id == 5;
        let code = |id: u32| Some(format!("c{id}"));
        let ground = |_: u32| None;
        let onto = |_: u32| None;
        let facts = Facts { view: &view, cursor: None, plan: &plan, place: &place, equip_ok: &only5, code: &code, ground: &ground, belt: vec![], onto: &onto };
        let mut s = ItemScript { ground: true, ..ItemScript::default() };
        assert!(matches!(s.choose(Kind::Drop, &facts).unwrap().action, Action::DropCarriedItem { item_id: 5, .. }), "refused worn item 7 stays worn");
        s.from.push((7, Location::Equipment(1)));
        let held = Facts { cursor: Some(7), belt: vec![], ..facts };
        assert_eq!(s.choose(Kind::PlaceBack, &held).unwrap().action, Action::PlaceCursorItem { item_id: 7, to: Location::Bag { column: 2, row: 0 } });
        let yes = |_: u32| true;
        let admitted = Facts { cursor: Some(7), equip_ok: &yes, belt: vec![], ..facts };
        assert_eq!(s.choose(Kind::PlaceBack, &admitted).unwrap().action, Action::PlaceCursorItem { item_id: 7, to: Location::Equipment(1) });
    }

    /// The step choice against a fake planner: a 2 x 1 bag with one potion, a worn helm, two belt potions.
    #[test]
    fn item_script_steps_follow_the_planner_and_skip_missing_preconditions() {
        let view = InventoryView { size: [3, 1], items: vec![item(5, Location::Bag { column: 0, row: 0 }, [1, 1], true), item(7, Location::Equipment(1), [2, 2], false)] };
        let plan = |r: MoveRequest| -> Option<Vec<u8>> {
            match (r.from, r.to) {
                (Location::Bag { .. }, Location::Bag { column: 1, .. }) => Some(vec![0x19, 0x18]),
                (Location::Equipment(_), Location::Bag { column: 1, .. }) => Some(vec![0x1C, 0x18]),
                (Location::Bag { .. }, Location::Equipment(1)) => Some(vec![0x19, 0x1A]),
                _ => None,
            }
        };
        let place = |_: u32, to: Location| (to == Location::Bag { column: 2, row: 0 }).then_some(0x18);
        let yes = |_: u32| true;
        let code = |id: u32| (id == 5).then(|| "hp1".to_string());
        let ground = |id: u32| (id == 5).then_some(77);
        // The cursor-onto-item dry run: only item 30 stacks, onto the potion's cell.
        let onto = |c: u32| (c == 30).then_some((Location::Bag { column: 0, row: 0 }, 0x21));
        let facts = Facts { view: &view, cursor: None, plan: &plan, place: &place, equip_ok: &yes, code: &code, ground: &ground, belt: vec![(0, 20), (1, 21)], onto: &onto };
        let mut s = ItemScript::default();
        let mv = s.choose(Kind::Move, &facts).unwrap();
        assert_eq!(mv.action, Action::MoveItem(MoveRequest { item_id: 5, from: Location::Bag { column: 0, row: 0 }, to: Location::Bag { column: 1, row: 0 } }));
        assert!(s.choose(Kind::SwapStored, &facts).is_err(), "one bag item: no 0x1F");
        assert!(s.choose(Kind::PlaceCursor, &facts).is_err(), "empty cursor");
        assert!(s.choose(Kind::OntoItem, &facts).is_err(), "empty cursor");
        assert!(s.choose(Kind::OntoItem, &Facts { cursor: Some(31), belt: vec![], ..facts }).is_err(), "31 would swap");
        let onto_step = s.choose(Kind::OntoItem, &Facts { cursor: Some(30), belt: vec![], ..facts }).unwrap();
        assert_eq!(onto_step.action, Action::PlaceCursorItem { item_id: 30, to: Location::Bag { column: 0, row: 0 } });
        let un = s.choose(Kind::Unequip, &facts).unwrap();
        s.remember(Kind::Unequip, &un, &facts);
        assert_eq!(s.unequipped, Some((7, 1)));
        assert!(s.choose(Kind::Unproduced, &facts).is_err());
        assert_eq!(s.choose(Kind::Use, &facts).unwrap().action, Action::UseItem(5));
        assert!(matches!(s.choose(Kind::Drop, &facts).unwrap().action, Action::DropCarriedItem { item_id: 5, .. }));
        assert!(s.choose(Kind::PickUp, &facts).is_err(), "nothing dropped yet");
        s.dropped = Some(5);
        assert_eq!(s.choose(Kind::PickUp, &facts).unwrap().action, Action::PickUpGroundItem { item_id: 5, spawn: 77, to_cursor: true });
        let pick = s.choose(Kind::BeltPick, &facts).unwrap();
        s.remember(Kind::BeltPick, &pick, &facts);
        let held = Facts { cursor: Some(20), belt: vec![(1, 21)], ..facts };
        assert_eq!(s.choose(Kind::BeltSwap, &held).unwrap().action, Action::BeltCell { slot: 1, item_id: Some(21) });
        let swapped = Facts { cursor: Some(21), belt: vec![(1, 20)], ..held };
        assert_eq!(s.choose(Kind::BeltPlace, &swapped).unwrap().action, Action::BeltCell { slot: 0, item_id: None });
        assert_eq!(s.choose(Kind::PlaceBack, &swapped).unwrap().action, Action::PlaceCursorItem { item_id: 21, to: Location::Bag { column: 2, row: 0 } });
        // The run: not ready -> nothing; ready for 3 s -> the first step; a skip advances without an action.
        let mut run = ItemScript::default();
        let facts = Facts { cursor: None, belt: vec![], ..swapped };
        assert_eq!(run.tick(0, false, &facts, false), Ok(None));
        assert_eq!(run.tick(10, true, &facts, false), Ok(None));
        assert_eq!(run.tick(3010, true, &facts, false), Ok(None), "started");
        assert!(matches!(run.tick(3020, true, &facts, false), Ok(Some(Chosen { action: Action::MoveItem(_), .. }))));
        run.after_action(false, None);
        assert!(run.lines.last().unwrap().contains("not sent"), "{:?}", run.lines);
        assert_eq!(run.at, 1);
        // onto-item is judged from the server's cursor: held -> waiting; gone -> Confirmed.
        let mut run = ItemScript { started: true, at: 2, ..Default::default() };
        let held30 = Facts { cursor: Some(30), belt: vec![], ..facts };
        assert!(matches!(run.tick(5000, true, &held30, false), Ok(Some(Chosen { item: 30, .. }))));
        run.sent_opcode(0x21);
        run.after_action(false, Some(30));
        assert!(run.waiting.is_some(), "sent, waiting for the server");
        assert_eq!(run.tick(5100, true, &held30, false), Ok(None));
        assert!(run.waiting.is_some());
        assert_eq!(run.tick(5200, true, &facts, false), Ok(None));
        assert!(run.lines.last().unwrap().contains("onto-item item 30 sent [0x21] -> Confirmed"), "{:?}", run.lines);
        assert_eq!(run.at, 3);
    }
}
