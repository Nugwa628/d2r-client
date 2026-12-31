//! ground_pick: ground items in the ordinary world pointer path. A left press on a ground item the
//! world renderer drew this frame asks the existing inventory path to pick it up
//! ([`crate::presentation::Action::PickUpGroundItem`] -> `InventoryActions::on_ground_pickup` ->
//! `inventory_actions::plan_ground_pickup` -> the guard's 0x16). This module sends nothing and keeps no unit feed.
//!
//! # Data flow
//!
//! - **Game state (play).** [`ground_items`] reads the confirmed item state that `LiveItems` already keeps: an item
//!   whose last packet put it on the ground (`Place::Ground`, `Holder::World`), its server id and its `spawn` (a
//!   reused id is a new spawn, `live_items` module note). The original name and inventory picture come from the same
//!   catalog resolution the panels use (`LiveItems::resolve_view`). Play publishes the list as `Snapshot::ground_items`;
//!   the item revision in its change key covers it. There is no second item reducer and no second unit feed.
//! - **World renderer (window).** The renderer that draws ground items reports, after each frame, the screen box of
//!   each item it drew: supplier key [`GroundKey::supplier_key`], `[x, y, w, h]` output pixels, y down, in
//!   `world_view::FrameBounds::items`. [`drawn_items`] turns them into [`ItemDrawnBounds`]; [`ground_candidates`] keeps
//!   only the published items whose exact key was drawn. If the world frame supplies no boxes, the list stays empty
//!   (no fallback box or projected footprint).
//! - **One pick (window).** [`frame_pick`] runs the shared `monster_target::pick` over the frame's monster, object and
//!   ground item candidates, so one press is an NPC, the stash or an item, never two. The window's NPC and stash click
//!   runs only when the pick is not an item ([`item_under`]); the pick-up runs when it is ([`pickup_action`]).
//! - **Renderer inputs (`ground_actors::GroundItemInput`).**
//!   [`GroundItemView::action`] is the 0x9C action of the packet that put the item where it is (`LiveItem::last_action`)
//!   and [`GroundItemView::fresh_drop`] its reading: `AddToGround` / `DropToGround` = a fresh drop, `OnGround` = already
//!   lying there. [`GroundItemView::table`] is the base's installed item table (`ItemEntry::table`, the HD folder).
//!   [`GroundItemView::arrival`] is the item's ground arrival revision (`LiveItems::ground_arrival`): a new
//!   value whenever a packet puts the item on the ground (it enters the ground, moves to another subtile, or gets a
//!   fresh-drop action at its place), so a pick-up and re-drop on the same subtile between two frames, which leaves
//!   key, place and flag unchanged, is still told apart; a repeated snapshot keeps it. All of them come from the same
//!   `LiveItems` entry as the key, so the renderer's supplier key, its drawn box, the label and the press all name one
//!   server id and spawn.
//! - **Re-check (play).** `plan_ground_pickup` takes the key's spawn: an id the server gave a later item since the
//!   frame (`spawn` differs) is refused with `GroundRejected::Reused`; an item no longer on the ground with
//!   `NotOnGround`; an unknown id (removed, act change: `LiveItems::reset_ground`) with `UnknownItem`. A pick-up
//!   while another item request waits is `Rejected::Busy`; a server cursor item refuses it (`CursorBusy`).
//!
//! # Rules
//!
//! - The server ignores a 0x16 for an item outside ground mode 3 or farther than 50 units away.
//!   Beyond distance 4 or across a collision it walks the player closer first. The third dword selects
//!   pickup behavior. The server decides range and room. `item_commands::GROUND_PICKUP_TIMEOUT_MS`
//!   allows time for the walk.
//! - **Public documentation (classic.battle.net Lord of Destruction controls page):** "Click on the name (or the item
//!   itself) to pick it up"; "Hold down the Alt key to highlight any items".
//! - **Name labels.** [`labels`] gives `d2r_ui::ground_labels` the original name, its title
//!   colour and the box the renderer drew this frame; an undrawn item, a stale key or an unresolved name has no label.
//!   [`ground_frame`] is the one rule of a frame: the box under the pointer (one shared pick, after the covering UI),
//!   the labels that show (all under Show Items, else the hovered item's), their layout from the drawn boxes, and the
//!   press target: the label under the pointer first (labels draw over the world), else the box. The label press
//!   takes the same guarded path as the item ([`pickup_action`]). The installed look, the Show Items modes and their
//!   UNRESOLVED parts are in the `ground_labels` module note.
//! - **`to_cursor` follows the inventory panel.** Based on community play reports, an open panel sends
//!   the item to the cursor. Otherwise it goes into storage. The plain-click flag and D2R parity are unverified.
//! - **Empty cursor only.** A press with the server's cursor item or a locally carried panel item drops that item
//!   instead (`window::world_drop`); the pick-up needs both empty (the server picks nothing up onto a held cursor).
//! - **Fresh drop or at rest.** Tentative reading of `d2_items::items::ItemAction` from community packet docs:
//!   `AddToGround` is a new item dropped on the ground (a monster or chest drop), `DropToGround` is an item dropped from
//!   a cursor, and `OnGround` is an item already on the ground sent when it comes into view. Any other action on a ground
//!   item counts as at rest. D2R parity is open. The renderer reads the flag by edge (perf `drop_start`), so a
//!   resupplied key keeps its clip start; a new `arrival` with the flag set is a new drop.
//! - **Amount.** [`GroundItemView::amount`] ([`GroundAmount`], [`amount_of`]) reports the gold amount
//!   or stack quantity the item state decoded, else explicitly unknown, never 0.
//!   - Compact gold (`gold` in the itemtypes.txt type chain) carries a bit after the code that selects
//!     a 12- or 32-bit amount (`ItemBits::compact_gold`, `LiveItem::compact_gold`).
//!   - Complete items: `ItemTail::gold` and `ItemTail::quantity` (the tail decoder; the quantity follows 0x3E stat 70).
//!   - A compact stackable item has no quantity field here, so the amount is unknown.
//!   - The label text stays the installed name (`labels`). UNRESOLVED: how the original label shows an amount (for
//!     example "N Gold"). No installed or original text format was found: installed ui.json has `strGoldLabel` "Gold"
//!     and other gold / quantity strings for other panels; the community 1.14 string extraction has "gld" "Gold" and no
//!     ground label format. The amount is published for the presenter, which composes it once a format is proven.
//! - **Priority.** The shared depth rule (`iso_depth`, larger in front; a tie goes to the later kind, items last).
//!   HOST POLICY, as for the stash object: the original item versus unit hover priority is UNRESOLVED.
//!
//! # UNRESOLVED
//!
//! - The stacking of overlapping labels, the label count cap, the Timed duration (`ground_labels` note).
//! - The hover title for a ground item; held-button repeat; the `/nopickup` toggle.

use std::collections::HashMap;

use d2r_assets::item_catalog::{ItemEntry, ItemTable};
use d2r_ui::draw::Rect;
use d2r_ui::ground_labels::{self, GroundLabel, Placed};
use d2r_ui::inventory::Location;
use d2r_ui::item_tooltip::Tint;
use d2r_ui::monster_target::{iso_depth, pick, PickCandidate};

use crate::live_items::{Holder, InstanceTail, LiveItem, LiveItems, Place};
use crate::monster_view::ActorKey;
use crate::presentation::{Action, ItemHover, WorldPicks};
use crate::stash_pick::ObjectKey;
use d2_items::items::{ItemAction, TailField};

/// Identity of one ground item instance: the server item id plus its `LiveItems` spawn. A reused id is a new key, so
/// a box or a press of an earlier frame never names the later item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GroundKey {
    pub id: u32,
    pub spawn: u32,
}

impl GroundKey {
    /// The renderer's supplier key: `(spawn << 32) | id`, below the renderer's external bit (the layout of
    /// `stash_pick::ObjectKey::supplier_key`, reported in its own list). `None` from spawn 2^30 on: such an item is not
    /// given to the renderer, so it is not pickable.
    pub fn supplier_key(self) -> Option<u64> {
        (self.spawn < 1 << 30).then(|| (u64::from(self.spawn) << 32) | u64::from(self.id))
    }

    /// The inverse of [`Self::supplier_key`]; `None` for a key no ground item gives.
    pub fn from_supplier_key(key: u64) -> Option<Self> {
        (key >> 62 == 0 && key >> 32 < 1 << 30).then(|| Self { id: key as u32, spawn: (key >> 32) as u32 })
    }
}

/// One ground item as play publishes it (`Snapshot::ground_items`).
#[derive(Clone, Debug, PartialEq)]
pub struct GroundItemView {
    pub key: GroundKey,
    /// Server position, subtiles (the 0x9C ground location).
    pub subtile: [u16; 2],
    /// Classic draw order of the position (`iso_depth`), the depth rule of the shared pick.
    pub depth: f32,
    /// Base code (the renderer's installed model lookup); `None` until a packet carried it.
    pub code: Option<String>,
    /// The original display name (`LiveItems::resolve_view`); `None` when the catalog does not resolve it.
    pub label: Option<String>,
    /// The original inventory picture (the cursor picture after a pick-up onto the cursor); `None`: UNRESOLVED.
    pub art: Option<String>,
    /// The decoded facts of the panels' item view (quality, flags: the label's title colour); default when the
    /// catalog does not resolve the item.
    pub hover: ItemHover,
    /// The 0x9C action of the packet that put the item where it is (`LiveItem::last_action`, as sent). Read through
    /// [`Self::fresh_drop`].
    pub action: ItemAction,
    /// Wire `ItemMode` of the ground packet (`Dropping` vs `OnGround`).
    pub mode: Option<d2_items::items::ItemMode>,
    /// The arrival was a held item put down with `DropToGround`
    /// (`LiveItems::held_drop`), even when the server sends `ItemMode::OnGround`.
    pub held_drop: bool,
    /// Only a refused pickup waits for its replay clip before showing a name.
    pub refusal_replay: bool,
    /// The base's installed item table (`ItemEntry::table`: weapons, armor, misc; the HD folder). `None` when the
    /// catalog or the base row is unknown.
    pub table: Option<ItemTable>,
    /// The ground arrival revision (`LiveItems::ground_arrival`): session-wide increasing, never repeated (not across
    /// items, spawns or act changes either). It changes when a packet puts the item on the ground (it enters the
    /// ground, moves to another subtile, or gets a fresh-drop action at its place) and stays the same for an
    /// `OnGround` resend at the same place and for repeated snapshots. A new value with [`Self::fresh_drop`] is a new
    /// drop, even at the same subtile. It is not a packet time: an item that arrived before the host first saw it
    /// cannot be told from one that arrived just then.
    pub arrival: u64,
    /// The gold amount or stack quantity ([`amount_of`]); unknown stays explicit.
    pub amount: GroundAmount,
    /// Item inventory footprint `[w, h]` from catalog, for full-bag pickup guard.
    pub size: Option<[u8; 2]>,
    /// Wire item quality number (`5 = Set`, `7 = Unique`), for classic ground art lookup.
    pub quality: Option<u8>,
    /// Decoded `uniqueitems.txt` / `setitems.txt` row index, for classic ground art lookup.
    pub quality_row: Option<u32>,
}

/// The amount carried by a ground item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GroundAmount {
    /// Neither gold nor stackable (the base's type chain and its items table `stackable` cell).
    None,
    /// The gold amount: the compact header (`LiveItem::compact_gold`) or a complete item's `ItemTail::gold`.
    Gold(u32),
    /// The current stack quantity of a complete item (`ItemTail::quantity`, kept current by 0x3E stat 70).
    Quantity(u16),
    /// A gold item whose amount was not decoded.
    UnknownGold,
    /// A stackable item whose quantity was not decoded (a compact stackable item carries none).
    UnknownQuantity,
    /// The base row, its type chain or its `stackable` cell is unknown: whether the item has an amount is unknown.
    #[default]
    Unresolved,
}

/// The amount of an item from the item state ([`GroundAmount`]): a decoded gold amount, else a decoded quantity, else
/// unknown by the base's tables (gold type, then `stackable`).
pub fn amount_of(item: &LiveItem, entry: Option<&ItemEntry>) -> GroundAmount {
    let Some(entry) = entry.filter(|e| !e.type_chain.is_empty()) else { return GroundAmount::Unresolved };
    let (gold, quantity) = match &item.tail {
        InstanceTail::Compact => (item.compact_gold, TailField::Absent),
        InstanceTail::Decoded { tail, .. } => (tail.gold, tail.quantity),
        InstanceTail::NotDecoded | InstanceTail::Unresolved(_) => (TailField::NotDecoded, TailField::NotDecoded),
    };
    if let Some(amount) = gold.value() {
        return GroundAmount::Gold(amount);
    }
    if let Some(amount) = quantity.value() {
        return GroundAmount::Quantity(amount);
    }
    match entry.stackable {
        _ if entry.is_type("gold") => GroundAmount::UnknownGold,
        Some(true) => GroundAmount::UnknownQuantity,
        Some(false) => GroundAmount::None,
        None => GroundAmount::Unresolved,
    }
}

/// Player drops (`DropToGround` of a held item) count as fresh drops
/// (`D2R_GROUND_HELD_DROP=0` off).
pub fn held_drop_on() -> bool {
    std::env::var_os("D2R_GROUND_HELD_DROP").is_none_or(|v| v != "0")
}

impl GroundItemView {
    /// A fresh drop (`ItemMode::Dropping` on D2GS 1.14d; `AddToGround`/`DropToGround` when `mode` is absent),
    /// else at rest (`ItemMode::OnGround` — items already lying on the floor when streaming into AOI on waypoint
    /// travel or walking into range MUST NOT replay drop animations). Off switch: `D2R_GROUND_FRESH_MODE=0`.
    pub fn fresh_drop(&self) -> bool {
        if std::env::var_os("D2R_GROUND_FRESH_MODE").is_none_or(|v| v != "0") {
            match self.mode {
                Some(d2_items::items::ItemMode::Dropping) => true,
                // A player's drop (`DropToGround` of a held item) arrives with
                // `OnGround` and plays its clip. An AOI resend was never held. `D2R_GROUND_HELD_DROP=0`
                // restores the Batch 21 gate (`Dropping` only).
                // The full-bag pickup refusal (`LiveItems::replay_drop`) marks the item the same way.
                Some(_) => self.held_drop && held_drop_on(),
                None => matches!(self.action, ItemAction::AddToGround | ItemAction::DropToGround),
            }
        } else {
            matches!(self.action, ItemAction::AddToGround | ItemAction::DropToGround)
        }
    }
}

/// The items on the ground in the confirmed item state, by key. Only `Place::Ground` with `Holder::World` (a 0x9C
/// ground packet; a pending pick-up stays here until the server's answer moves it).
pub fn ground_items(items: &LiveItems) -> Vec<GroundItemView> {
    let mut out: Vec<GroundItemView> = items
        .items()
        .filter_map(|item| {
            let Place::Ground { x, y } = item.place else { return None };
            if item.holder != Holder::World {
                return None;
            }
            // The location only matters for a panel; the name and picture rules are the panels'.
            let view = items.resolve_view(item, Location::Bag { column: 0, row: 0 }, &mut Vec::new());
            Some(GroundItemView {
                key: GroundKey { id: item.id, spawn: item.spawn },
                subtile: [x, y],
                depth: iso_depth([f32::from(x), f32::from(y)]),
                code: item.code.as_ref().map(|c| c.as_str().trim_end().to_owned()),
                label: view.as_ref().map(|v| v.label.clone()),
                hover: view.as_ref().map(|v| v.hover.clone()).unwrap_or_default(),
                action: item.last_action,
                mode: item.last_mode,
                held_drop: items.held_drop(item.id),
                refusal_replay: items.refusal_replay(item.id),
                table: items.entry(item).map(|e| e.table),
                // Every ground item came through `LiveItems::apply`, which gives it one; 0 is never given.
                arrival: items.ground_arrival(item.id).unwrap_or(0),
                amount: amount_of(item, items.entry(item)),
                size: items.size_of(item),
                quality: item.quality.and_then(crate::worn_colour::quality_number),
                quality_row: match item.quality_row {
                    d2r_assets::item_catalog::WireRow::Row(r) => Some(u32::from(r)),
                    _ => None,
                },
                art: view.and_then(|v| v.art),
            })
        })
        .collect();
    out.sort_unstable_by_key(|g| g.key);
    out
}

/// Per ground item, the screen box the renderer drew this frame (output pixels, y down).
pub type ItemDrawnBounds = HashMap<GroundKey, Rect>;

/// The drawn ground item boxes by key (`world_view::FrameBounds::items`). A key no ground item gives, a non-finite
/// box or an empty one is left out.
pub fn drawn_items(bounds: &[(u64, [f32; 4])]) -> ItemDrawnBounds {
    bounds
        .iter()
        .filter(|(_, r)| r.iter().all(|v| v.is_finite()) && r[2] > 0. && r[3] > 0.)
        .filter_map(|&(k, r)| Some((GroundKey::from_supplier_key(k)?, Rect::new(r[0], r[1], r[2], r[3]))))
        .collect()
}

/// Pick candidates of the published ground items whose exact key the renderer drew this frame.
pub fn ground_candidates(items: &[GroundItemView], drawn: &ItemDrawnBounds) -> Vec<PickCandidate<GroundKey>> {
    items.iter().filter_map(|g| Some(PickCandidate { key: g.key, rect: *drawn.get(&g.key)?, depth: g.depth, selectable: true })).collect()
}

/// (Round 53 addendum, retail `STEALTH / BREAST PLATE`, `RHYME / BONE SHIELD`):
/// render Runeword ground item labels on 2 centered lines inside the ground plate:
/// Line 1 = Runeword name in Unique gold (`Tint::Unique`), Line 2 = Base item type in Socketed gray (`ÿc5`).
/// `D2R_GROUND_RUNEWORD_LABEL=0` restores single-line Runeword ground labels.
pub fn runeword_ground_label_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GROUND_RUNEWORD_LABEL").map_or(true, |v| v.trim() != "0"))
}

fn gold_ground_label_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GROUND_GOLD_LABEL").map_or(true, |v| v.trim() != "0"))
}

fn stack_ground_labels_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CLIENT_GROUND_LABEL_STACK").map_or(true, |v| v.trim() != "0"))
}

/// format ground gold labels as `"{amount} {name}"` (e.g. `"1000 Gold"`, matching retail D2/D2R)
/// instead of bare `"Gold"`, and Runeword ground labels as 2-line gold + gray (`ÿc5{base}\n{runeword}` because
/// `item_tooltip::rows` reverses `\n` lines, or `ÿc1` red base for a broken Runeword). Default on;
/// `D2R_GROUND_GOLD_LABEL=0` / `D2R_GROUND_RUNEWORD_LABEL=0` disable each independently.
pub fn labels_with_gold(items: &[GroundItemView], drawn: &ItemDrawnBounds, tint: impl Fn(&ItemHover) -> Tint) -> Vec<GroundLabel<GroundKey>> {
    labels_for_frame(items, drawn, &[], tint)
}

pub fn labels_for_frame(
    items: &[GroundItemView],
    drawn: &ItemDrawnBounds,
    flights: &[(u64, u64)],
    tint: impl Fn(&ItemHover) -> Tint,
) -> Vec<GroundLabel<GroundKey>> {
    let show_gold_amount = gold_ground_label_on();
    let show_runeword_base = runeword_ground_label_on();
    items
        .iter()
        .filter_map(|g| {
            let bounds = *drawn.get(&g.key)?;
            if g.refusal_replay && flights.contains(&(g.key.supplier_key()?, g.arrival)) {
                return None;
            }
            let base = g.label.clone()?;
            let text = match g.amount {
                GroundAmount::Gold(amount) if show_gold_amount => format!("{amount} {base}"),
                _ if show_runeword_base
                    && g.hover.runeword == Some(true)
                    && !base.contains('\n')
                    && g.hover.base_name.as_deref().is_some_and(|b| !b.trim().is_empty() && b != base) =>
                {
                    let item_base = g.hover.base_name.as_deref().unwrap_or("");
                    let base_code = if g.hover.broken == Some(true) { "ÿc1" } else { "ÿc5" };
                    format!("{base_code}{item_base}\n{base}")
                }
                _ => base,
            };
            Some(GroundLabel { key: g.key, text, tint: tint(&g.hover), bounds, depth: g.depth })
        })
        .collect()
}

/// The label inputs of the published ground items drawn this frame: the original name, its title colour (`tint`: the
/// hover description's rule, `window::item_title`), the drawn box and the depth. An undrawn item, a stale key or an
/// unresolved name gives none, so a label never outlives its item's box.
pub fn labels(items: &[GroundItemView], drawn: &ItemDrawnBounds, tint: impl Fn(&ItemHover) -> Tint) -> Vec<GroundLabel<GroundKey>> {
    items
        .iter()
        .filter_map(|g| {
            let bounds = *drawn.get(&g.key)?;
            Some(GroundLabel { key: g.key, text: g.label.clone()?, tint: tint(&g.hover), bounds, depth: g.depth })
        })
        .collect()
}

/// The ground item part of one frame ([`ground_frame`]).
#[derive(Clone, Debug, PartialEq)]
pub struct GroundFrame {
    /// The labels that show, back to front, and their rectangles (same order).
    pub shown: Vec<GroundLabel<GroundKey>>,
    pub placed: Vec<Placed<GroundKey>>,
    /// The item a free press picks up: the label under the pointer, else the drawn box the frame pick names.
    pub target: Option<GroundKey>,
    /// The label drawn with the Show Items selected background (only under Show Items).
    pub selected: Option<GroundKey>,
}

/// One frame of ground item pointing (module note). `cursor`: `None` over a panel, the HUD or outside the window;
/// `covered`: the UI rectangles over the world; `layout`: the label rectangles of the shown labels
/// (`ground_labels::layout`).
pub fn ground_frame(
    world: Option<&WorldPicks>,
    items: &[PickCandidate<GroundKey>],
    labels: &[GroundLabel<GroundKey>],
    cursor: Option<[f32; 2]>,
    covered: &[Rect],
    show_all: bool,
    layout: impl FnOnce(&[&GroundLabel<GroundKey>]) -> Vec<Placed<GroundKey>>,
) -> GroundFrame {
    ground_frame_with_corpse(world, None, true, items, labels, cursor, covered, show_all, layout)
}

/// Non-corpse-skill left-click prefers ground loot over un-targetable dead monster corpses
/// (`D2R_GROUND_CORPSE_PRIORITY=0` restores legacy corpse-beats-loot ordering).
pub fn ground_corpse_priority_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GROUND_CORPSE_PRIORITY").map_or(true, |v| v.trim() != "0"))
}

/// When Inventory is closed and the 10x4 bag has no free footprint for a non-gold,
/// non-belt/non-scroll ground item with known size, refuse locally with clean feedback without locking movement
/// (`D2R_GROUND_FULL_INV_GUARD=0` disables).
pub fn ground_full_inv_guard_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GROUND_FULL_INV_GUARD").map_or(true, |v| v.trim() != "0"))
}

/// Returns true when clicking `item` with Inventory closed cannot fit anywhere in the
/// player's confirmed bag grid (gold, belt-storable potions when belt has room, TP/ID scrolls, unknown sizes, and
/// open-inventory cursor pickups are never blocked).
/// This local pre-block (red "strCantCarryAnyMore" text, no request) is off by default.
/// Retail walks to the item and refuses there: the item drops again and the hero says the can't-carry line
/// (`crate::play` full-bag pickup, [`full_bag_retail_on`]). `D2R_FULL_BAG_RETAIL=0` restores the pre-block.
pub fn ground_item_blocked_by_full_bag(
    item: &GroundItemView,
    inventory_open: bool,
    inv: Option<&crate::presentation::InventoryView>,
    belt_full: bool,
) -> bool {
    !full_bag_retail_on() && bag_has_no_room(item, inventory_open, inv, belt_full)
}

/// The retail full-bag pickup (no red text; the item drops again and the hero says
/// "I can't carry any more"). `D2R_FULL_BAG_RETAIL=0` restores the Round 66 red-text pre-block.
pub fn full_bag_retail_on() -> bool {
    std::env::var_os("D2R_FULL_BAG_RETAIL").is_none_or(|v| v != "0")
}

/// Let the server judge a full-bag pickup. A refused 0x16 can first walk the hero to the item.
/// Removal (0x0A type 4) and reappearance at the same place (0x9C/02 OnGround) end the request
/// with `Outcome::Refused`. Replay the drop and use player event 23 for the carry line.
/// `D2R_FULL_BAG_SERVER=0` restores local refusal without sending 0x16 or walking.
pub fn full_bag_server_on() -> bool {
    std::env::var_os("D2R_FULL_BAG_SERVER").is_none_or(|v| v != "0")
}

/// The server's can't-carry event (0x2C event 23) after a refused ground pickup.
pub const CANT_CARRY_EVENT: u16 = 23;
/// `D2R_FULL_BAG_LOG=1` logs every item packet and item removal with the item's place after it (a
/// diagnostic for the server's full-bag answers; off by default).
pub fn full_bag_log() -> bool {
    std::env::var_os("D2R_FULL_BAG_LOG").is_some_and(|v| v == "1")
}
/// How long a late carry event can still match this refusal.
pub const FULL_BAG_EVENT_WINDOW_MS: u64 = 1500;

/// Track a pending bag pickup and refusal ([`full_bag_server_on`]). Event 23 can arrive
/// before or after the item reappears. Both orders produce at most one line per pickup.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FullBagRefusal {
    pickup: Option<u32>,
    refused_at: Option<u64>,
    taken: bool,
}

impl FullBagRefusal {
    /// A 0x16 of `item_id` into the bag was written.
    pub fn sent(&mut self, item_id: u32) {
        *self = Self { pickup: Some(item_id), refused_at: None, taken: false };
    }

    /// The item guard ended the ground pickup of `item_id` as refused (removal, then the item on the ground again).
    pub fn refused(&mut self, item_id: u32, now_ms: u64) {
        self.pickup = Some(item_id);
        self.refused_at = Some(now_ms);
    }

    /// The pickup ended otherwise (stored, equipped, another failure).
    pub fn ended(&mut self) {
        *self = Self::default();
    }

    /// True when the own player's unit event `event` is the can't-carry line of the pickup (taken once): while the
    /// pickup is in flight, or within [`FULL_BAG_EVENT_WINDOW_MS`] after its refusal. The caller speaks it as the
    /// full-bag line instead of the plain event voice.
    pub fn take_event(&mut self, own: bool, event: u16, now_ms: u64) -> bool {
        let hit = own
            && event == CANT_CARRY_EVENT
            && self.pickup.is_some()
            && !self.taken
            && self.refused_at.is_none_or(|at| now_ms.saturating_sub(at) <= FULL_BAG_EVENT_WINDOW_MS);
        if hit {
            self.taken = true;
        }
        hit
    }
}

/// The fit rule of [`ground_item_blocked_by_full_bag`]: true when `item` cannot go anywhere in the confirmed
/// bag grid (gold, TP/ID scrolls, belt potions while the belt has room, unknown sizes and open-inventory cursor
/// pickups always fit).
pub fn bag_has_no_room(
    item: &GroundItemView,
    inventory_open: bool,
    inv: Option<&crate::presentation::InventoryView>,
    belt_full: bool,
) -> bool {
    if inventory_open || matches!(item.amount, GroundAmount::Gold(_) | GroundAmount::UnknownGold) {
        return false;
    }
    if let Some(code) = item.code.as_deref() {
        let lower = code.trim().to_ascii_lowercase();
        if matches!(lower.as_str(), "tsc" | "isc") {
            return false;
        }
        if !belt_full
            && matches!(
                lower.as_str(),
                "hp1" | "hp2" | "hp3" | "hp4" | "hp5" | "mp1" | "mp2" | "mp3" | "mp4" | "mp5" | "rvs" | "rvl" | "vps" | "yps" | "wms"
            )
        {
            return false;
        }
    }
    let (Some([iw, ih]), Some(inv)) = (item.size, inv) else { return false };
    if iw == 0 || ih == 0 || inv.size[0] == 0 || inv.size[1] == 0 {
        return false;
    }
    let (bw, bh) = (usize::from(inv.size[0]), usize::from(inv.size[1]));
    let mut occ = vec![false; bw * bh];
    for bag_item in &inv.items {
        if let Location::Bag { column, row } = bag_item.location {
            let (sw, sh) = (usize::from(bag_item.size[0]), usize::from(bag_item.size[1]));
            if sw == 0 || sh == 0 {
                return false;
            }
            for dy in 0..sh {
                for dx in 0..sw {
                    let (cx, cy) = (usize::from(column) + dx, usize::from(row) + dy);
                    if cx < bw && cy < bh {
                        occ[cy * bw + cx] = true;
                    }
                }
            }
        }
    }
    let (iw, ih) = (usize::from(iw), usize::from(ih));
    if iw > bw || ih > bh {
        return true;
    }
    for y in 0..=(bh - ih) {
        for x in 0..=(bw - iw) {
            let mut free = true;
            'check: for dy in 0..ih {
                for dx in 0..iw {
                    if occ[(y + dy) * bw + (x + dx)] {
                        free = false;
                        break 'check;
                    }
                }
            }
            if free {
                return false;
            }
        }
    }
    true
}

/// [`ground_frame`] with corpse-skill awareness: when `!corpse_skill_active` and `D2R_GROUND_CORPSE_PRIORITY`
/// is on, un-targetable dead monster corpses do not steal hover/clicks from ground loot.
#[allow(clippy::too_many_arguments)]
pub fn ground_frame_with_corpse(
    world: Option<&WorldPicks>,
    world_pointer: Option<&crate::world_pointer::PointerSnapshot>,
    corpse_skill_active: bool,
    items: &[PickCandidate<GroundKey>],
    labels: &[GroundLabel<GroundKey>],
    cursor: Option<[f32; 2]>,
    covered: &[Rect],
    show_all: bool,
    layout: impl FnOnce(&[&GroundLabel<GroundKey>]) -> Vec<Placed<GroundKey>>,
) -> GroundFrame {
    let cursor = cursor.filter(|c| !covered.iter().any(|r| r.contains(*c)));
    let under_box = cursor.and_then(|c| item_under_with_corpse(world, world_pointer, corpse_skill_active, items, c, covered));
    let shown = ground_labels::shown(labels, show_all, under_box);
    let placed = layout(&shown);
    let target = ground_labels::label_under(&placed, cursor).or(under_box);
    GroundFrame { shown: shown.into_iter().cloned().collect(), placed, target, selected: target.filter(|_| show_all) }
}

/// Vertical + horizontal overflow de-overlapping for Alt
/// ground item labels so crowded drops stack cleanly above the lower HUD bar without occluding each other's text
/// or click target. `D2R_CLIENT_GROUND_LABEL_STACK=0` restores raw overlapping placement.
pub fn deoverlap_labels(placed: &mut [Placed<GroundKey>], viewport_h: f32) {
    deoverlap_labels_in_viewport(placed, 1920.0, viewport_h);
}

pub fn deoverlap_labels_in_viewport(placed: &mut [Placed<GroundKey>], viewport_w: f32, viewport_h: f32) {
    deoverlap_labels_in_rect(placed, Rect::new(0.0, 0.0, viewport_w, viewport_h));
}

pub fn deoverlap_labels_in_rect(placed: &mut [Placed<GroundKey>], viewport: Rect) {
    if placed.is_empty() || !stack_ground_labels_on() {
        return;
    }
    const GAP: f32 = 2.0;
    let overlaps = |a: Rect, b: Rect| {
        a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h
    };
    let min_x = viewport.x;
    let min_y = viewport.y;
    let vp_right = viewport.right();
    // Reserve the lower HUD band (~12% of viewport height) when tall enough.
    let max_bottom = if viewport.h >= 400.0 { viewport.y + viewport.h * 0.88 } else { viewport.bottom() };
    for p in placed.iter_mut() {
        let max_x = (vp_right - p.rect.w).max(min_x);
        let max_y = (max_bottom - p.rect.h).max(min_y);
        p.rect.x = p.rect.x.clamp(min_x, max_x);
        p.rect.y = p.rect.y.clamp(min_y, max_y);
    }
    if placed.len() <= 1 {
        return;
    }
    for i in 1..placed.len() {
        let orig = placed[i].rect;
        let max_y = (max_bottom - orig.h).max(min_y);
        let max_x = (vp_right - orig.w).max(min_x);
        let mut r = orig;
        let try_column = |cand: &mut Rect| -> bool {
            let mut going_down = false;
            for _ in 0..=placed.len() * 2 {
                let Some(hit) = placed[..i].iter().map(|p| p.rect).find(|&o| overlaps(*cand, o)) else {
                    return true;
                };
                if !going_down {
                    let up = hit.y - cand.h - GAP;
                    if up >= min_y {
                        cand.y = up;
                    } else {
                        going_down = true;
                        let down = hit.y + hit.h + GAP;
                        if down <= max_y {
                            cand.y = down;
                        } else {
                            return false;
                        }
                    }
                } else {
                    let down = hit.y + hit.h + GAP;
                    if down <= max_y {
                        cand.y = down;
                    } else {
                        return false;
                    }
                }
            }
            placed[..i].iter().all(|p| !overlaps(*cand, p.rect))
        };
        if !try_column(&mut r) {
            let step_x = orig.w.max(80.0) + GAP * 2.0;
            let mut placed_ok = false;
            for ring in 1..=12 {
                for dir in [1.0f32, -1.0f32] {
                    let x = orig.x + dir * step_x * ring as f32;
                    if x < min_x || x > max_x {
                        continue;
                    }
                    let mut alt = Rect::new(x, orig.y.clamp(min_y, max_y), orig.w, orig.h);
                    if try_column(&mut alt) {
                        r = alt;
                        placed_ok = true;
                        break;
                    }
                }
                if placed_ok {
                    break;
                }
            }
            if !placed_ok && max_x > min_x {
                let mut x = min_x;
                while x <= max_x + 0.5 {
                    let mut alt = Rect::new(x.min(max_x), orig.y.clamp(min_y, max_y), orig.w, orig.h);
                    if try_column(&mut alt) {
                        r = alt;
                        placed_ok = true;
                        break;
                    }
                    x += step_x;
                }
            }
            if !placed_ok {
                r.x = r.x.clamp(min_x, max_x);
                r.y = r.y.clamp(min_y, max_y);
            }
        }
        r.x = r.x.clamp(min_x, max_x);
        r.y = r.y.clamp(min_y, max_y);
        placed[i].rect = r;
    }
}

/// Live Auto-Gold Pickup (`gameplay.auto_gold_pickup`, `D2R_AUTO_GOLD_PICKUP=0` off).
pub fn auto_gold_pickup_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_AUTO_GOLD_PICKUP").map_or(true, |v| v.trim() != "0"))
}

/// Stay inside the four-subtile immediate pickup range to avoid walking or interrupting casts.
pub const AUTO_GOLD_RADIUS_SUBTILES: f32 = 3.75;
/// Minimum interval between any two auto-gold pickup requests (prevents server spam on multi-pile bursts).
/// Used only with [`auto_gold_overlap_on`] off (one pickup at a time).
pub const AUTO_GOLD_GLOBAL_COOLDOWN_MS: u64 = 250;
/// The interval between two overlapping Auto-Gold pickups: one 1.14d server frame
/// (25 Hz). HOST POLICY: the 1.14d server takes an in-reach pile in the frame its 0x16 arrives (`SERVER_PickToInventory`
/// has no per-player pickup lock), so one request per server frame never queues behind another.
pub const AUTO_GOLD_OVERLAP_SPACING_MS: u64 = 40;
/// At most this many Auto-Gold pickups wait for their answer at once (HOST POLICY).
pub const AUTO_GOLD_MAX_IN_FLIGHT: usize = 8;
/// Per-gold-pile retry cooldown in case a pickup is still in flight or transiently refused.
pub const AUTO_GOLD_ITEM_COOLDOWN_MS: u64 = 1200;

/// Frame safety gate for Auto-Gold Pickup (`AutoGoldPicker::poll`).
#[derive(Clone, Copy, Debug, Default)]
pub struct AutoGoldGate {
    pub enabled: bool,
    pub alive: bool,
    pub cursor_empty: bool,
    pub modal_open: bool,
    pub gold_full: bool,
}

/// How long after the hero's own 0x50 Drop Gold its pile may arrive and still be recognised.
pub const OWN_GOLD_DROP_WINDOW_MS: u64 = 3000;

/// Auto-Gold collects monster, object and map gold. Skip manual drops and death gold from any player.
/// `D2R_AUTO_GOLD_SKIP_PLAYER_DROP=0` restores picking it up.
///
/// Manual drops (0x50), death gold and sale overflow can arrive as 0x9C action 2 `DropToGround`,
/// including on later reveals. Monster, chest and urn drops arrive as `AddToGround`.
/// HOST POLICY: a gold pile seen with `DropToGround` is player gold for the rest of the area (kept across visibility
/// until [`AutoGoldPicker::reset`]). Match each local 0x50 once within [`OWN_GOLD_DROP_WINDOW_MS`].
/// Prefer a matching player drop in the snapshot before falling back to amount correlation for servers
/// that send another action. Some servers send `AddToGround` for later reveals. Player gold first seen
/// then is indistinguishable from monster gold.
/// Auto-Gold also picks player gold from now
/// on, so the run back over its own piles exercises the walk-over pickup. Never set outside the gold script.
pub static PICK_PLAYER_GOLD: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn auto_gold_skip_player_drop_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_AUTO_GOLD_SKIP_PLAYER_DROP").map_or(true, |v| v.trim() != "0"))
}

/// The hero's own 0x50 Drop Gold that has not yet been matched to a ground pile.
#[derive(Clone, Copy, Debug)]
struct OwnGoldDrop {
    amount: u32,
    sent_ms: u64,
    /// The highest ground arrival revision when the drop was sent: only later arrivals can be the pile.
    arrival_floor: u64,
}

/// Rate-limited Auto-Gold Pickup tracker (pure deterministic ms clock for unit tests & live `Instant` ticks).
#[derive(Clone, Debug, Default)]
pub struct AutoGoldPicker {
    last_send_ms: Option<u64>,
    per_item_ms: HashMap<GroundKey, u64>,
    /// Own drops not yet matched, and the piles recognised as player-dropped.
    own_drops: Vec<OwnGoldDrop>,
    player_dropped: std::collections::HashSet<GroundKey>,
    /// The sent gold pickups (auto or manual) awaiting the server's answer, oldest first
    /// (several with [`auto_gold_overlap_on`], else at most one).
    pending: Vec<PendingGold>,
    /// The gold on hand the next confirmed rise is measured from (the last frame's while nothing waits).
    gold_base: Option<u32>,
    /// Confirmed pile cues not yet played (one per frame).
    cues: std::collections::VecDeque<usize>,
    /// Test seam: `Some` overrides [`auto_gold_overlap_on`].
    overlap: Option<bool>,
}

/// A sent Auto-Gold pickup the server has not answered within this time plays nothing.
pub const AUTO_GOLD_SOUND_WINDOW_MS: u64 = 3000;
/// Allow extra confirmation time for a manual pickup that first walks to the pile (`approach`).
pub const MANUAL_GOLD_SOUND_WINDOW_MS: u64 = 10_000;

/// The pile size tier of `amount` (the gold pile size selector's thresholds 100 / 500 / 5000,
/// `d2r_render::gold_ground::gold_size`; for the sound a HYPOTHESIS, `crate::ui_sounds::AUTO_GOLD_PICKUP_SOUNDS`).
pub fn gold_pile_tier(amount: u32) -> usize {
    match amount {
        0..=99 => 0,
        100..=499 => 1,
        500..=4999 => 2,
        _ => 3,
    }
}

/// Auto-Gold sends overlapping walk-over pickups (several piles in flight, one per
/// server frame, outside the one-request item sequencer: `presentation::Action::AutoGoldPickup`), so a hero running
/// through a cluster takes every pile that passes through reach. `D2R_AUTO_GOLD_OVERLAP=0` restores
/// one pickup at a time through the item sequencer, 250 ms apart.
pub fn auto_gold_overlap_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_AUTO_GOLD_OVERLAP").is_none_or(|v| v != "0"))
}

fn one_at_a_time_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_AUTO_GOLD_ONE_AT_A_TIME").is_none_or(|v| v != "0"))
}

/// A sent gold pickup (auto or manual) awaiting the server's answer.
#[derive(Clone, Copy, Debug)]
struct PendingGold {
    key: GroundKey,
    amount: Option<u32>,
    sent_ms: u64,
    window_ms: u64,
}

fn auto_gold_sound_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_AUTO_GOLD_SOUND").map_or(true, |v| v != "0"))
}

impl AutoGoldPicker {
    pub fn reset(&mut self) {
        self.last_send_ms = None;
        self.per_item_ms.clear();
        self.own_drops.clear();
        self.player_dropped.clear();
        self.pending.clear();
        self.gold_base = None;
        self.cues.clear();
    }

    fn overlap(&self) -> bool {
        self.overlap.unwrap_or_else(auto_gold_overlap_on)
    }

    /// Test seam: force overlapping (`true`) or one-at-a-time (`false`) pickups.
    #[cfg(test)]
    pub(crate) fn with_overlap(overlap: bool) -> Self {
        Self { overlap: Some(overlap), ..Self::default() }
    }

    /// How many gold pickups still wait for their answer.
    pub fn in_flight(&self) -> usize {
        self.pending.len()
    }

    fn track(&mut self, key: GroundKey, amount: Option<u32>, now_ms: u64, window_ms: u64) {
        if !self.overlap() {
            self.pending.clear(); // one at a time: a new pickup replaces the tracked one
        }
        self.pending.retain(|p| p.key != key);
        self.pending.push(PendingGold { key, amount, sent_ms: now_ms, window_ms });
    }

    /// The pile size tier to play once the server confirms the
    /// last Auto-Gold pickup: the pile left the ground and the gold on hand rose. Called every frame with the
    /// confirmed gold on hand and the ground items shown (None: no ground list this frame). The tier comes from the
    /// pile's amount, else from the confirmed rise. `D2R_AUTO_GOLD_SOUND=0`: silent, as before.
    pub fn pickup_sound(&mut self, now_ms: u64, gold: Option<u32>, items: Option<&[GroundItemView]>) -> Option<usize> {
        self.pending.retain(|p| now_ms.saturating_sub(p.sent_ms) <= p.window_ms);
        let Some(on_hand) = gold else { return self.next_cue() };
        let base = match self.gold_base {
            // A spend or drop while a pickup waits lowers the base; a rise is measured from the lowest point.
            Some(base) if !self.pending.is_empty() => base.min(on_hand),
            // Nothing waits (or the first frame after a send): this frame's gold is the base.
            _ => {
                self.gold_base = Some(on_hand);
                return self.next_cue();
            }
        };
        // The confirmed rise pays the piles that left the ground in send order; a
        // pile of known amount takes at most its amount, an unknown one the rest (the carry limit can cut a pile).
        let mut rise = on_hand.saturating_sub(base);
        let mut paid = 0u32;
        let mut i = 0;
        while rise > 0 && i < self.pending.len() {
            let p = self.pending[i];
            let gone = items.is_none_or(|items| !items.iter().any(|g| g.key == p.key));
            if !gone {
                i += 1;
                continue;
            }
            let take = p.amount.map_or(rise, |a| a.min(rise));
            rise -= take;
            paid += take;
            self.pending.remove(i);
            if auto_gold_sound_on() {
                self.cues.push_back(gold_pile_tier(p.amount.unwrap_or(take)));
            }
        }
        self.gold_base = Some(if self.pending.is_empty() { on_hand } else { base.saturating_add(paid) });
        self.next_cue()
    }

    fn next_cue(&mut self) -> Option<usize> {
        self.cues.pop_front()
    }

    /// On confirmation, a manually selected gold pile plays the same size-dependent cue as Auto-Gold.
    /// `item_sounds` handles other items.
    pub fn note_manual_pickup(&mut self, key: GroundKey, now_ms: u64, items: &[GroundItemView]) {
        let Some(g) = items.iter().find(|g| g.key == key) else { return };
        let amount = match g.amount {
            GroundAmount::Gold(a) => Some(a),
            GroundAmount::UnknownGold => None,
            _ if g.code.as_deref() == Some("gld") => None,
            _ => return,
        };
        self.track(key, amount, now_ms, MANUAL_GOLD_SOUND_WINDOW_MS);
    }

    /// The hero sent 0x50 Drop Gold for `amount`; `items` are the ground items shown now.
    pub fn note_own_drop(&mut self, amount: u32, now_ms: u64, items: &[GroundItemView]) {
        let arrival_floor = items.iter().map(|g| g.arrival).max().unwrap_or(0);
        self.own_drops.push(OwnGoldDrop { amount, sent_ms: now_ms, arrival_floor });
    }

    /// Whether the pile `key` was recognised as player-dropped (skipped by Auto-Gold Pickup).
    pub fn is_player_dropped(&self, key: GroundKey) -> bool {
        self.player_dropped.contains(&key)
    }

    /// Remember every gold pile shown with action `DropToGround` (player gold, any player:
    /// manual drop, death gold, sale overflow; see [`auto_gold_skip_player_drop_on`]). Kept until `reset`.
    fn note_player_gold(&mut self, items: &[GroundItemView]) {
        for g in items {
            let gold = matches!(g.amount, GroundAmount::Gold(_) | GroundAmount::UnknownGold) || g.code.as_deref() == Some("gld");
            if gold && g.action == ItemAction::DropToGround && self.player_dropped.insert(g.key) {
                eprintln!("d2r-client: auto-gold skips player gold {:?} ({:?}, DropToGround)", g.key, g.amount);
            }
        }
        if self.player_dropped.len() > 4096 {
            // Bound the memory of a very long stay: forget piles no longer on the ground.
            self.player_dropped.retain(|k| items.iter().any(|g| g.key == *k));
        }
    }

    /// Match pending own drops against newly arrived gold piles.
    fn match_own_drops(&mut self, now_ms: u64, items: &[GroundItemView]) {
        self.own_drops.retain(|d| now_ms.saturating_sub(d.sent_ms) <= OWN_GOLD_DROP_WINDOW_MS);
        let mut i = 0;
        while i < self.own_drops.len() {
            let d = self.own_drops[i];
            let pile = items.iter()
                // A refused pickup receives a new arrival but cannot acknowledge a manual gold drop.
                .filter(|g| !g.refusal_replay && g.arrival > d.arrival_floor && !self.player_dropped.contains(&g.key))
                .filter(|g| match g.amount {
                    GroundAmount::Gold(a) => a == d.amount.min(2_000_000_000),
                    GroundAmount::UnknownGold => true,
                    GroundAmount::Unresolved => g.action == ItemAction::DropToGround && g.code.as_deref() == Some("gld"),
                    _ => false,
                })
                // A monster pile of the same value may precede the reply in this snapshot.
                .min_by_key(|g| (g.action != ItemAction::DropToGround, !g.held_drop, g.arrival));
            if let Some(g) = pile {
                eprintln!("d2r-client: auto-gold skips the hero's own dropped gold {} ({:?}, arrival {})", d.amount, g.key, g.arrival);
                self.player_dropped.insert(g.key);
                self.own_drops.remove(i);
            } else {
                i += 1;
            }
        }
    }

    pub fn poll(
        &mut self,
        now_ms: u64,
        gate: AutoGoldGate,
        player_pos: Option<[f32; 2]>,
        items: &[GroundItemView],
    ) -> Option<Action> {
        self.poll_visible(now_ms, gate, player_pos, items, |_| true)
    }

    /// Keep ownership and receipt tracking on the complete snapshot even when a pile is hidden.
    pub fn poll_visible(
        &mut self,
        now_ms: u64,
        gate: AutoGoldGate,
        player_pos: Option<[f32; 2]>,
        items: &[GroundItemView],
        visible: impl Fn(GroundKey) -> bool,
    ) -> Option<Action> {
        // Prune stale per-item entries for piles no longer on the ground.
        self.per_item_ms.retain(|k, _| items.iter().any(|g| g.key == *k));
        // Correlation ignores already classified keys. Consume the reply before
        // marking all player drops, or the request can claim a second pile.
        self.match_own_drops(now_ms, items);
        self.note_player_gold(items);
        if !auto_gold_pickup_on()
            || !gate.enabled
            || !gate.alive
            || !gate.cursor_empty
            || gate.modal_open
            || gate.gold_full
        {
            return None;
        }
        let overlap = self.overlap();
        let spacing = if overlap { AUTO_GOLD_OVERLAP_SPACING_MS } else { AUTO_GOLD_GLOBAL_COOLDOWN_MS };
        if self.last_send_ms.is_some_and(|t| now_ms.saturating_sub(t) < spacing) {
            return None;
        }
        let waiting = self.pending.iter().filter(|p| now_ms.saturating_sub(p.sent_ms) <= p.window_ms).count();
        if overlap {
            // Only count piles still on the ground toward the in-flight send bound: once 0x0A removes a pile,
            // its pickup is already completed on the server and it remains in `pending` solely for the delayed
            // carried-gold status flush cue.
            let still_on_ground = self
                .pending
                .iter()
                .filter(|p| {
                    now_ms.saturating_sub(p.sent_ms) <= p.window_ms
                        && items.iter().any(|g| g.key == p.key)
                })
                .count();
            if still_on_ground >= AUTO_GOLD_MAX_IN_FLIGHT {
                return None;
            }
        } else if one_at_a_time_on() && waiting > 0 {
            // Wait for confirmation or timeout before tracking another pile. Otherwise a request ignored
            // by the inventory guard can replace the pending cue. Disable with `D2R_AUTO_GOLD_ONE_AT_A_TIME=0`.
            return None;
        }
        let p = player_pos?;
        let r2_max = AUTO_GOLD_RADIUS_SUBTILES * AUTO_GOLD_RADIUS_SUBTILES;
        let mut best: Option<(f32, GroundKey)> = None;
        for g in items {
            if !matches!(g.amount, GroundAmount::Gold(_) | GroundAmount::UnknownGold) {
                continue;
            }
            if !visible(g.key) {
                continue;
            }
            if self.per_item_ms.get(&g.key).is_some_and(|&t| now_ms.saturating_sub(t) < AUTO_GOLD_ITEM_COOLDOWN_MS) {
                continue;
            }
            if auto_gold_skip_player_drop_on()
                && !PICK_PLAYER_GOLD.load(std::sync::atomic::Ordering::Relaxed)
                && self.player_dropped.contains(&g.key)
            {
                continue;
            }
            let dx = f32::from(g.subtile[0]) - p[0];
            let dy = f32::from(g.subtile[1]) - p[1];
            let d2 = dx * dx + dy * dy;
            if d2 <= r2_max && best.is_none_or(|(bd2, _)| d2 < bd2) {
                best = Some((d2, g.key));
            }
        }
        let (_, key) = best?;
        self.last_send_ms = Some(now_ms);
        self.per_item_ms.insert(key, now_ms);
        let amount = items.iter().find(|g| g.key == key).and_then(|g| match g.amount { GroundAmount::Gold(a) => Some(a), _ => None });
        self.track(key, amount, now_ms, AUTO_GOLD_SOUND_WINDOW_MS);
        Some(Action::PickUpGroundItem { item_id: key.id, spawn: key.spawn, to_cursor: false })
    }
}

/// What the pointer is over in one frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramePick {
    Monster(ActorKey),
    Object(ObjectKey),
    Item(GroundKey),
}

/// One shared `monster_target::pick` over the frame's monster and object candidates (`world`) and its ground item
/// candidates. `covered`: UI rectangles drawn over the world this frame (the UI takes the pointer first).
pub fn frame_pick(world: Option<&WorldPicks>, items: &[PickCandidate<GroundKey>], cursor: [f32; 2], covered: &[Rect]) -> Option<FramePick> {
    frame_pick_with_corpse(world, None, true, items, cursor, covered)
}

pub fn frame_pick_with_corpse(
    world: Option<&WorldPicks>,
    world_pointer: Option<&crate::world_pointer::PointerSnapshot>,
    corpse_skill_active: bool,
    items: &[PickCandidate<GroundKey>],
    cursor: [f32; 2],
    covered: &[Rect],
) -> Option<FramePick> {
    if covered.iter().any(|r| r.contains(cursor)) {
        return None;
    }
    let (monsters, objects) = match world {
        Some(w) => (w.monsters.as_slice(), w.objects.as_slice()),
        None => (&[][..], &[][..]),
    };
    let skip_corpses = ground_corpse_priority_on() && !corpse_skill_active && world_pointer.is_some();
    let m = monsters
        .iter()
        .filter(|c| {
            if !skip_corpses {
                return true;
            }
            !world_pointer
                .and_then(|p| p.units.iter().find(|u| u.key == c.key))
                .is_some_and(|u| u.corpse)
        })
        .map(|c| PickCandidate { key: FramePick::Monster(c.key), rect: c.rect, depth: c.depth, selectable: c.selectable });
    let o = objects.iter().map(|c| PickCandidate { key: FramePick::Object(c.key), rect: c.rect, depth: c.depth, selectable: c.selectable });
    let i = items.iter().map(|c| PickCandidate { key: FramePick::Item(c.key), rect: c.rect, depth: c.depth, selectable: c.selectable });
    pick(m.chain(o).chain(i), cursor)
}

/// The ground item the frame's single pick names; `None` for nothing, a monster or an object (their paths).
pub fn item_under(world: Option<&WorldPicks>, items: &[PickCandidate<GroundKey>], cursor: [f32; 2], covered: &[Rect]) -> Option<GroundKey> {
    match frame_pick(world, items, cursor, covered)? {
        FramePick::Item(key) => Some(key),
        FramePick::Monster(_) | FramePick::Object(_) => None,
    }
}

pub fn item_under_with_corpse(
    world: Option<&WorldPicks>,
    world_pointer: Option<&crate::world_pointer::PointerSnapshot>,
    corpse_skill_active: bool,
    items: &[PickCandidate<GroundKey>],
    cursor: [f32; 2],
    covered: &[Rect],
) -> Option<GroundKey> {
    match frame_pick_with_corpse(world, world_pointer, corpse_skill_active, items, cursor, covered)? {
        FramePick::Item(key) => Some(key),
        FramePick::Monster(_) | FramePick::Object(_) => None,
    }
}

/// The pick-up request for a free world press on `item` (module rules): only with an empty server cursor and no
/// local carry; onto the cursor while the inventory panel is open (HYPOTHESIS).
pub fn pickup_action(item: Option<GroundKey>, cursor_empty: bool, inventory_open: bool) -> Option<Action> {
    let key = item?;
    cursor_empty.then_some(Action::PickUpGroundItem { item_id: key.id, spawn: key.spawn, to_cursor: inventory_open })
}

#[cfg(test)]
pub(crate) mod tests {
    //! Synthetic fixtures use the live_items test catalog (hand axe 1 x 3, cap 2 x 2), 1.14d ground
    //! packets (0x9C) and screen boxes for one frame.
    use super::*;
    use crate::live_items::tests::{bits, bag_item, code, live, F};
    use crate::monster_view::ActorKey;
    use d2_items::items::{ItemAction, ItemLocation, ItemMode, ItemPacket};
    use d2_gs::monsters::ServerUnitId;

    fn on_ground(l: &mut LiveItems, action: ItemAction, id: u32, c: &[u8; 4], x: u16, y: u16) {
        let mode = match action {
            ItemAction::AddToGround | ItemAction::DropToGround => ItemMode::Dropping,
            _ => ItemMode::OnGround,
        };
        l.apply(&ItemPacket { opcode: 0x9c, action, length: 0, component: 0, item_id: id, owner: None, item: bits(F, mode, ItemLocation::Ground { x, y }, code(c)) });
    }

    fn boxed(key: GroundKey, r: [f32; 4]) -> (u64, [f32; 4]) {
        (key.supplier_key().unwrap(), r)
    }

    #[test]
    fn only_the_current_refusal_flight_hides_a_label() {
        let mut l = live();
        on_ground(&mut l, ItemAction::OnGround, 40, b"hax ", 5010, 5104);
        on_ground(&mut l, ItemAction::DropToGround, 41, b"cap ", 5003, 5100);
        assert!(l.replay_drop(40));
        let items = ground_items(&l);
        let axe = &items[0];
        let cap = &items[1];
        assert_eq!(axe.key.id, 40);
        let a = axe.key.supplier_key().unwrap();
        let c = cap.key.supplier_key().unwrap();
        let drawn = drawn_items(&[(a, [10., 20., 30., 40.]), (c, [90., 20., 30., 40.])]);
        let flights = [(a, axe.arrival), (c, cap.arrival)];
        let names = |rows: &[GroundItemView], active: &[(u64, u64)]| {
            labels_for_frame(rows, &drawn, active, |_| Tint::Default).into_iter().map(|g| g.key).collect::<Vec<_>>()
        };
        assert_eq!(ground_candidates(&items, &drawn).len(), 2);
        assert_eq!(names(&items, &flights), [cap.key]);
        assert_eq!(names(&items, &[]), [axe.key, cap.key]);
        on_ground(&mut l, ItemAction::OnGround, 40, b"hax ", 5010, 5104);
        assert_eq!(names(&ground_items(&l), &flights), [cap.key]);
        assert!(l.replay_drop(40));
        assert_eq!(names(&ground_items(&l), &flights), [axe.key, cap.key], "stale arrival");
        on_ground(&mut l, ItemAction::DropToGround, 40, b"hax ", 5010, 5104);
        assert!(!ground_items(&l)[0].refusal_replay);
    }

    #[test]
    fn supplier_keys_round_trip_and_refuse_foreign_ranges() {
        let key = GroundKey { id: 0x1122_3344, spawn: 7 };
        assert_eq!(GroundKey::from_supplier_key(key.supplier_key().unwrap()), Some(key));
        assert_eq!(GroundKey { id: 1, spawn: 1 << 30 }.supplier_key(), None, "spawn 2^30 is never given to the renderer");
        assert_eq!(GroundKey::from_supplier_key(1 << 62), None, "the renderer's external bit");
        let drawn = drawn_items(&[boxed(key, [10., 20., 30., 40.]), (5, [0., 0., 0., 10.]), (6, [f32::NAN, 0., 1., 1.])]);
        assert_eq!((drawn.len(), drawn.get(&key)), (1, Some(&Rect::new(10., 20., 30., 40.))));
    }

    #[test]
    fn only_confirmed_ground_items_are_published_with_the_original_name_and_picture() {
        let mut l = live();
        on_ground(&mut l, ItemAction::AddToGround, 30, b"hax ", 5001, 5100);
        on_ground(&mut l, ItemAction::OnGround, 31, b"cap ", 5003, 5100);
        bag_item(&mut l, 32, b"hax ", 0, 0);
        let g = ground_items(&l);
        assert_eq!(g.iter().map(|g| g.key.id).collect::<Vec<_>>(), [30, 31], "the bag item is not on the ground");
        assert_eq!((g[0].subtile, g[0].depth, g[0].code.as_deref()), ([5001, 5100], 10101., Some("hax")));
        assert_eq!(g[0].label.as_deref(), Some("Hand Axe"));
        assert_eq!(g[0].art.as_deref(), Some("data/hd/global/ui/items/weapon/axe/hand_axe.sprite"));
        // Picked up (to the cursor): it leaves the list; the same id dropped again keeps its spawn.
        let spawn = g[0].key.spawn;
        l.apply(&ItemPacket { opcode: 0x9c, action: ItemAction::GroundToCursor, length: 0, component: 0, item_id: 30, owner: None, item: bits(F, ItemMode::OnCursor, crate::live_items::tests::stored(0, 0, None), code(b"hax ")) });
        assert_eq!(ground_items(&l).iter().map(|g| g.key.id).collect::<Vec<_>>(), [31]);
        on_ground(&mut l, ItemAction::DropToGround, 30, b"hax ", 5001, 5100);
        assert_eq!(ground_items(&l)[0].key, GroundKey { id: 30, spawn });
        // A reused id (removed, then a new item with the same id): a new key.
        l.remove(30);
        on_ground(&mut l, ItemAction::AddToGround, 30, b"cap ", 5002, 5100);
        assert_eq!(ground_items(&l)[0].key, GroundKey { id: 30, spawn: spawn + 1 });
        // An act change drops every ground item.
        l.reset_ground();
        assert!(ground_items(&l).is_empty());
    }

    #[test]
    fn only_drawn_items_are_candidates_and_one_pick_decides_between_units_objects_and_items() {
        let mut l = live();
        on_ground(&mut l, ItemAction::AddToGround, 30, b"hax ", 5001, 5100);
        on_ground(&mut l, ItemAction::AddToGround, 31, b"cap ", 5003, 5100);
        let g = ground_items(&l);
        let (axe, cap) = (g[0].key, g[1].key);
        // Only the axe was drawn; a box of an earlier spawn of the cap's id names no published item.
        let drawn = drawn_items(&[boxed(axe, [100., 100., 20., 60.]), boxed(GroundKey { spawn: cap.spawn + 1, ..cap }, [200., 100., 40., 40.])]);
        let items = ground_candidates(&g, &drawn);
        assert_eq!(items.iter().map(|c| c.key).collect::<Vec<_>>(), [axe]);
        assert_eq!(item_under(None, &items, [110., 120.], &[]), Some(axe));
        assert_eq!(item_under(None, &items, [210., 120.], &[]), None, "the cap was not drawn this frame");
        assert_eq!(item_under(None, &[], [110., 120.], &[]), None, "no drawn frame: nothing to pick");
        // A panel drawn over the item takes the pointer.
        assert_eq!(item_under(None, &items, [110., 120.], &[Rect::new(90., 90., 50., 50.)]), None);
        // A monster in front (larger depth) wins the press; behind, the item wins; one press is never both.
        let unit = |depth| PickCandidate { key: ActorKey { id: ServerUnitId(9), spawn: 1 }, rect: Rect::new(95., 80., 40., 80.), depth, selectable: true };
        let front = WorldPicks { monsters: vec![unit(10_200.)], objects: Vec::new() };
        assert_eq!(frame_pick(Some(&front), &items, [110., 120.], &[]), Some(FramePick::Monster(ActorKey { id: ServerUnitId(9), spawn: 1 })));
        assert_eq!(item_under(Some(&front), &items, [110., 120.], &[]), None);
        let behind = WorldPicks { monsters: vec![unit(10_000.)], objects: Vec::new() };
        assert_eq!(item_under(Some(&behind), &items, [110., 120.], &[]), Some(axe));
        // The press asks for the pick-up only with an empty cursor; the open inventory chooses the cursor.
        assert_eq!(pickup_action(Some(axe), true, false), Some(Action::PickUpGroundItem { item_id: 30, spawn: axe.spawn, to_cursor: false }));
        assert_eq!(pickup_action(Some(axe), true, true), Some(Action::PickUpGroundItem { item_id: 30, spawn: axe.spawn, to_cursor: true }));
        assert_eq!(pickup_action(Some(axe), false, true), None, "a held item is dropped instead");
        assert_eq!(pickup_action(None, true, true), None);
    }

    #[test]
    fn labels_come_only_from_drawn_boxes_and_a_label_press_takes_the_guarded_pickup() {
        let mut l = live();
        on_ground(&mut l, ItemAction::AddToGround, 30, b"hax ", 5001, 5100);
        on_ground(&mut l, ItemAction::AddToGround, 31, b"cap ", 5003, 5100);
        on_ground(&mut l, ItemAction::AddToGround, 32, b"hax ", 5004, 5100);
        let g = ground_items(&l);
        let (axe, cap, far) = (g[0].key, g[1].key, g[2].key);
        let axe_view = l.resolve_view(l.items().find(|i| i.id == 30).unwrap(), Location::Bag { column: 0, row: 0 }, &mut Vec::new());
        assert_eq!(g[0].hover, axe_view.unwrap().hover, "the panels' decoded facts");
        // The axe and the cap were drawn; item 32 was not, and a box of an earlier spawn names nothing.
        let drawn = drawn_items(&[
            boxed(axe, [100., 500., 20., 60.]),
            boxed(cap, [400., 500., 40., 40.]),
            boxed(GroundKey { spawn: far.spawn + 1, ..far }, [700., 500., 20., 60.]),
        ]);
        let tint = |h: &ItemHover| if h.quality.is_some() { Tint::Magic } else { Tint::Default };
        let labels = labels(&g, &drawn, tint);
        assert_eq!(labels.iter().map(|l| l.key).collect::<Vec<_>>(), [axe, cap]);
        assert_eq!((labels[0].text.as_str(), labels[0].bounds), ("Hand Axe", Rect::new(100., 500., 20., 60.)));
        assert_eq!(labels[0].tint, tint(&g[0].hover));
        let items = ground_candidates(&g, &drawn);
        // 10 px per character, a 20 px line, no padding: the axe label is 80 x 20 over x 110, from y 480 to 500.
        let layout = |s: &[&GroundLabel<GroundKey>]| ground_labels::layout_with(s, |t| 10. * t.chars().count() as f32, 20., [0.; 4], [1920., 1080.]);
        let on_axe_label = [80., 490.];
        let on_axe = [110., 520.];

        // Without Show Items: only the hovered item's label; nothing hovered, nothing shown or pressed.
        let f = ground_frame(None, &items, &labels, Some(on_axe_label), &[], false, layout);
        assert_eq!((f.shown.len(), f.target), (0, None), "no label without a hover");
        let f = ground_frame(None, &items, &labels, Some(on_axe), &[], false, layout);
        assert_eq!((f.shown.iter().map(|l| l.key).collect::<Vec<_>>(), f.target, f.selected), (vec![axe], Some(axe), None));
        assert_eq!(f.placed[0].rect, Rect::new(70., 480., 80., 20.));

        // Show Items: every drawn label shows; a press on the axe's name picks the axe up, even with a monster in front of
        // the label (labels draw over the world); the label under the pointer is selected.
        let monster = PickCandidate { key: ActorKey { id: ServerUnitId(9), spawn: 1 }, rect: Rect::new(60., 470., 40., 40.), depth: 20_000., selectable: true };
        let world = WorldPicks { monsters: vec![monster], objects: Vec::new() };
        let f = ground_frame(Some(&world), &items, &labels, Some(on_axe_label), &[], true, layout);
        assert_eq!(f.shown.iter().map(|l| l.key).collect::<Vec<_>>(), [axe, cap], "back to front");
        assert_eq!((f.target, f.selected), (Some(axe), Some(axe)));
        assert_eq!(pickup_action(f.target, true, false), Some(Action::PickUpGroundItem { item_id: 30, spawn: axe.spawn, to_cursor: false }));
        assert_eq!(pickup_action(f.target, false, false), None, "a held item is dropped instead");
        // Off the labels the monster in front of the box keeps the pointer.
        let f = ground_frame(Some(&world), &items, &labels, Some([75., 505.]), &[], true, layout);
        assert_eq!((f.target, f.selected), (None, None));
        // A panel over the label or the pointer over the HUD (no cursor): the label is drawn but takes nothing.
        let f = ground_frame(None, &items, &labels, Some(on_axe_label), &[Rect::new(0., 0., 300., 495.)], true, layout);
        assert_eq!((f.shown.len(), f.target), (2, None));
        let f = ground_frame(None, &items, &labels, None, &[], true, layout);
        assert_eq!((f.shown.len(), f.target), (2, None));

        // The item leaves the ground (picked up) or the renderer stops drawing it: its label is gone before the next press.
        l.apply(&ItemPacket { opcode: 0x9c, action: ItemAction::GroundToCursor, length: 0, component: 0, item_id: 30, owner: None, item: bits(F, ItemMode::OnCursor, crate::live_items::tests::stored(0, 0, None), code(b"hax ")) });
        let g = ground_items(&l);
        let labels = super::labels(&g, &drawn, tint);
        let f = ground_frame(None, &ground_candidates(&g, &drawn), &labels, Some(on_axe_label), &[], true, layout);
        assert_eq!((f.shown.iter().map(|l| l.key).collect::<Vec<_>>(), f.target), (vec![cap], None));
        // A reused id: the old box names the old spawn, so the new item has no label until it is drawn.
        l.remove(31);
        on_ground(&mut l, ItemAction::AddToGround, 31, b"cap ", 5003, 5100);
        let g = ground_items(&l);
        assert!(super::labels(&g, &drawn, tint).iter().all(|l| l.key.id != 31));
    }

    /// The renderer inputs over an ordinary lifecycle: initial assignment (an item already lying there, a fresh drop, an
    /// unknown base), a new drop of the same item, movement, and id reuse. The renderer's supplier key, its drawn box,
    /// the label and the press keep naming the same server id and spawn.
    #[test]
    fn renderer_inputs_follow_the_item_lifecycle_and_keep_one_key() {
        let view = |l: &LiveItems, id: u32| ground_items(l).into_iter().find(|g| g.key.id == id);
        let mut l = live();
        // Initial assignment: the axe was already on the ground when it came into view; the cap is a new drop; item 42
        // has a base the catalog does not know.
        on_ground(&mut l, ItemAction::OnGround, 40, b"hax ", 5001, 5100);
        on_ground(&mut l, ItemAction::AddToGround, 41, b"cap ", 5003, 5100);
        on_ground(&mut l, ItemAction::AddToGround, 42, b"zzz ", 5005, 5100);
        let axe = view(&l, 40).unwrap();
        assert_eq!((axe.action, axe.fresh_drop(), axe.table), (ItemAction::OnGround, false, Some(ItemTable::Weapons)));
        let cap = view(&l, 41).unwrap();
        assert_eq!((cap.action, cap.fresh_drop(), cap.table), (ItemAction::AddToGround, true, Some(ItemTable::Armor)));
        let odd = view(&l, 42).unwrap();
        assert_eq!((odd.fresh_drop(), odd.table, odd.label.as_deref()), (true, None, None), "unknown base: no table, no label");
        let first = axe.key;

        // The same key through the renderer and the window: supplier key -> drawn box -> label -> press.
        let press_on = |l: &LiveItems, key: GroundKey, r: [f32; 4]| {
            let g = ground_items(l);
            let drawn = drawn_items(&[boxed(key, r)]);
            let labels = labels(&g, &drawn, |_| Tint::Default);
            let layout = |s: &[&GroundLabel<GroundKey>]| ground_labels::layout_with(s, |t| 10. * t.chars().count() as f32, 20., [0.; 4], [1920., 1080.]);
            let on_box = [r[0] + 1., r[1] + 1.];
            let f = ground_frame(None, &ground_candidates(&g, &drawn), &labels, Some(on_box), &[], true, layout);
            let on_label = f.placed.first().map(|p| [p.rect.x + 1., p.rect.y + 1.]);
            let by_label = on_label.and_then(|c| ground_frame(None, &ground_candidates(&g, &drawn), &labels, Some(c), &[], true, layout).target);
            (f.target, by_label, f.shown.iter().map(|l| l.key).collect::<Vec<_>>())
        };
        assert_eq!(press_on(&l, first, [100., 500., 20., 60.]), (Some(first), Some(first), vec![first]));
        assert_eq!(pickup_action(Some(first), true, false), Some(Action::PickUpGroundItem { item_id: 40, spawn: first.spawn, to_cursor: false }));

        // A new drop of the same item (picked up to the cursor, dropped elsewhere): same key, new place, fresh drop.
        l.apply(&ItemPacket { opcode: 0x9c, action: ItemAction::GroundToCursor, length: 0, component: 0, item_id: 40, owner: None, item: bits(F, ItemMode::OnCursor, crate::live_items::tests::stored(0, 0, None), code(b"hax ")) });
        assert!(view(&l, 40).is_none(), "off the ground while on the cursor: the renderer drops the key");
        on_ground(&mut l, ItemAction::DropToGround, 40, b"hax ", 5010, 5104);
        let dropped = view(&l, 40).unwrap();
        assert_eq!((dropped.key, dropped.subtile, dropped.action, dropped.fresh_drop()), (first, [5010, 5104], ItemAction::DropToGround, true));
        assert_eq!(dropped.depth, iso_depth([5010., 5104.]));
        assert_eq!(press_on(&l, first, [300., 400., 20., 60.]), (Some(first), Some(first), vec![first]));

        // Movement while on the ground (the server sends it again at another place, already lying there): same key,
        // new place, at rest.
        on_ground(&mut l, ItemAction::OnGround, 40, b"hax ", 5012, 5104);
        let moved = view(&l, 40).unwrap();
        assert_eq!((moved.key, moved.subtile, moved.fresh_drop(), moved.table), (first, [5012, 5104], false, Some(ItemTable::Weapons)));

        // Id reuse: the server removes the axe and gives its id to a new cap. A new key; the old key's box names nothing.
        l.remove(40);
        assert!(view(&l, 40).is_none());
        on_ground(&mut l, ItemAction::AddToGround, 40, b"cap ", 5012, 5104);
        let reused = view(&l, 40).unwrap();
        assert_eq!((reused.key, reused.fresh_drop(), reused.table, reused.label.as_deref()), (GroundKey { id: 40, spawn: first.spawn + 1 }, true, Some(ItemTable::Armor), Some("Cap")));
        assert_ne!(reused.key.supplier_key(), first.supplier_key());
        assert_eq!(press_on(&l, first, [300., 400., 20., 60.]), (None, None, vec![]), "a box of the old spawn gives no label and no press");
        assert_eq!(press_on(&l, reused.key, [300., 400., 20., 60.]), (Some(reused.key), Some(reused.key), vec![reused.key]));
        assert_eq!(pickup_action(Some(reused.key), true, false), Some(Action::PickUpGroundItem { item_id: 40, spawn: reused.key.spawn, to_cursor: false }));
    }

    #[test]
    fn arrival_revision_tells_a_same_place_re_drop_apart_and_stays_for_repeated_snapshots() {
        let view = |l: &LiveItems, id: u32| ground_items(l).into_iter().find(|g| g.key.id == id);
        let mut l = live();
        on_ground(&mut l, ItemAction::DropToGround, 40, b"hax ", 5010, 5104);
        on_ground(&mut l, ItemAction::OnGround, 41, b"cap ", 5003, 5100);
        let first = view(&l, 40).unwrap();
        assert!(first.arrival > 0 && view(&l, 41).unwrap().arrival > first.arrival, "given in packet order, never 0");

        // Repeated snapshots, an OnGround resend at the same place and another item's packets keep it.
        assert_eq!(ground_items(&l), ground_items(&l));
        let rev = l.revision();
        on_ground(&mut l, ItemAction::OnGround, 40, b"hax ", 5010, 5104);
        on_ground(&mut l, ItemAction::OnGround, 41, b"cap ", 5004, 5100);
        let resent = view(&l, 40).unwrap();
        assert_eq!(resent.arrival, first.arrival);
        assert_eq!(GroundItemView { action: first.action, mode: first.mode, ..resent }, first);
        assert!(l.revision() > rev, "the other item moved");

        // Pick-up and re-drop on the same subtile between two frames: every other field is as it was.
        l.apply(&ItemPacket { opcode: 0x9c, action: ItemAction::GroundToCursor, length: 0, component: 0, item_id: 40, owner: None, item: bits(F, ItemMode::OnCursor, crate::live_items::tests::stored(0, 0, None), code(b"hax ")) });
        assert_eq!(l.ground_arrival(40), None, "off the ground: no arrival");
        on_ground(&mut l, ItemAction::DropToGround, 40, b"hax ", 5010, 5104);
        let again = view(&l, 40).unwrap();
        assert!(again.arrival > view(&l, 41).unwrap().arrival);
        assert!(again.held_drop && !first.held_drop, "harro: a drop from the cursor is a held drop (its fall plays)");
        assert_eq!(GroundItemView { arrival: first.arrival, held_drop: first.held_drop, ..again.clone() }, first, "only the arrival and the held-drop flag tell the re-drop apart");
        assert_eq!(view(&l, 40).unwrap().arrival, again.arrival, "and it stays for the next snapshot");

        // A fresh action at the same place without a pick-up, and a move at rest, are arrivals too.
        let rev = l.revision();
        on_ground(&mut l, ItemAction::DropToGround, 40, b"hax ", 5010, 5104);
        let fresh = view(&l, 40).unwrap();
        assert!(fresh.arrival > again.arrival && l.revision() > rev, "the snapshot key changes with it");
        on_ground(&mut l, ItemAction::OnGround, 40, b"hax ", 5012, 5104);
        let moved = view(&l, 40).unwrap();
        assert!(moved.arrival > fresh.arrival && !moved.fresh_drop());

        // Id reuse and a new game never repeat a value.
        l.remove(40);
        on_ground(&mut l, ItemAction::AddToGround, 40, b"cap ", 5012, 5104);
        let reused = view(&l, 40).unwrap();
        assert!(reused.key.spawn > first.key.spawn && reused.arrival > moved.arrival);
        l.clear();
        assert_eq!(l.ground_arrival(40), None);
        on_ground(&mut l, ItemAction::OnGround, 40, b"cap ", 5012, 5104);
        assert!(view(&l, 40).unwrap().arrival > reused.arrival);
    }

    #[test]
    fn confirmed_carried_drop_can_be_repicked_and_same_subtile_redrop_respects_open_inventory() {
        use crate::inventory_actions::{Ended, InventoryActions, Step};
        use crate::live_items::tests::{ME, owned, stored};
        use d2r_ui::{
            assets::{Assets, GameReader},
            inventory::{InventoryLayout, Variant, panel_rect},
            panel_slots::borders::PanelBorders,
            stash_panel::StashPlace,
            text::Fonts,
            ui::{Input, Ui, UiState},
        };
        use d2_gs::{d2gs::WorldEvent, item_commands::{ItemCommand, ItemGuid}};
        use d2_items::items::InvPage;

        let reader = GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let borders = PanelBorders::load(&assets).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut ui_state = UiState::default();
        let size = [1920., 1080.];
        let input = Input::default();
        let free = [960., 450.];

        for variant in [Variant::Classic, Variant::Expansion] {
            let layout = InventoryLayout::load(&assets, variant).unwrap();
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, size[0] as u32, size[1] as u32);
            let [left, right] = borders.draw(&mut ui, [false, true]);
            assert_eq!(left, None);
            let holder = right.expect("visible inventory holder catcher");
            let panel = panel_rect(&ui, &layout);
            let holder_only = [holder.center()[0], holder.y + 1.];
            assert!(!panel.contains(holder_only), "{variant:?}: the holder extends beyond the panel");
            let covered = [holder, panel];

            let mut items = live();
            let mut actions = InventoryActions::new();
            actions.set_player(ME);
            let id = 40;
            let code = code(b"hax ");
            let guid = ItemGuid(id);
            let source = Location::Bag { column: 1, row: 0 };
            let subtile = [5010, 5104];
            let bag = stored(1, 0, Some(InvPage::Inventory));
            let cursor = stored(0, 0, None);
            let server = |items: &mut LiveItems, actions: &mut InventoryActions, packet: ItemPacket, now| {
                items.apply(&packet);
                actions.on_world_event(&WorldEvent::Item(packet), items, now)
            };
            let world = |action, mode, location| ItemPacket {
                opcode: 0x9c,
                action,
                length: 0,
                component: 0,
                item_id: id,
                owner: None,
                item: bits(F, mode, location, code.clone()),
            };
            let drop_reply = || world(ItemAction::DropToGround, ItemMode::Dropping, ItemLocation::Ground { x: subtile[0], y: subtile[1] });
            let _ = server(&mut items, &mut actions, world(ItemAction::PutInContainer, ItemMode::Stored, bag), 0);
            let key = GroundKey { id, spawn: items.get(id).unwrap().spawn };

            // This frame's renderer bounds are fixture input. The picker still requires the live view for this key.
            let aim = |items: &LiveItems, at: [f32; 2], covered: &[Rect], inventory_open| {
                let exact_box = [at[0] - 1., at[1] - 1., 2., 2.];
                let drawn = drawn_items(&[boxed(key, exact_box)]);
                let published = ground_items(items);
                let candidates = ground_candidates(&published, &drawn);
                let labels = labels(&published, &drawn, |_| Tint::Default);
                let over_ui = covered.iter().any(|area| area.contains(at));
                let pointer = crate::world_pointer::window_cursor(at, size, over_ui);
                let frame = ground_frame(None, &candidates, &labels, pointer, covered, false, |shown| {
                    ground_labels::layout_with(shown, |s| 10. * s.chars().count() as f32, 20., [0.; 4], size)
                });
                (frame.target, pickup_action(frame.target, items.cursor().is_none(), inventory_open))
            };

            let requested = actions.on_drop_item(id, StashPlace::Inventory(source), &items, 1).unwrap();
            assert_eq!(requested.send, Some(ItemCommand::PickUpStoredItem { item: guid }));
            assert_eq!(aim(&items, free, &covered, true), (None, None));
            let picked = owned(ItemAction::RemoveFromContainer, id, (0, ME), bits(F, ItemMode::OnCursor, bag, code.clone()));
            let confirm_pick = server(&mut items, &mut actions, picked, 2);
            assert_eq!(confirm_pick.send, Some(ItemCommand::DropCursorItem { item: guid }));
            assert_eq!(items.cursor_view().map(|c| c.id), Some(id));
            assert_eq!(aim(&items, free, &covered, true), (None, None));
            let confirm_drop = server(&mut items, &mut actions, drop_reply(), 3);
            assert_eq!((confirm_drop.send, confirm_drop.report.map(|r| r.ended)), (None, Some(Ended::Done)));
            assert!(items.cursor_view().is_none());
            let first = ground_items(&items).pop().unwrap();
            assert_eq!((first.key, first.subtile, first.fresh_drop()), (key, subtile, true));
            assert!(first.arrival > 0);

            for at in [panel.center(), holder_only] {
                assert_eq!(aim(&items, at, &covered, true), (None, None), "{variant:?}, {at:?}");
            }
            let (target, action) = aim(&items, free, &covered, true);
            assert_eq!(target, Some(key));
            let Some(Action::PickUpGroundItem { item_id, spawn, to_cursor }) = action else {
                panic!("exposed scene should target the dropped item");
            };
            assert_eq!((item_id, spawn, to_cursor), (id, key.spawn, true));
            let pickup = actions.on_ground_pickup(item_id, spawn, to_cursor, &items, 4).unwrap();
            assert_eq!(pickup.send, Some(ItemCommand::PickUpFromGround { item: guid, to_cursor: true }));
            assert_eq!(ground_items(&items).as_slice(), &[first.clone()], "request alone does not move the item");
            let held = server(&mut items, &mut actions, world(ItemAction::GroundToCursor, ItemMode::OnCursor, cursor), 5);
            assert_eq!(held.report.map(|r| r.ended), Some(Ended::Done));
            assert_eq!(items.cursor_view().map(|c| c.id), Some(id));
            assert_eq!(items.ground_arrival(id), None);
            assert_eq!(aim(&items, free, &covered, true), (None, None), "leftover box cannot name a carried item");

            assert_eq!(actions.on_drop_cursor(id, &items, 6).unwrap().send, Some(ItemCommand::DropCursorItem { item: guid }));
            let Step { report, send, .. } = server(&mut items, &mut actions, drop_reply(), 7);
            assert_eq!((send, report.map(|r| r.ended)), (None, Some(Ended::Done)));
            let second = ground_items(&items).pop().unwrap();
            assert!(second.arrival > first.arrival);
            assert_eq!(GroundItemView { arrival: first.arrival, ..second }, first);
            assert_eq!(aim(&items, free, &covered, true).0, Some(key));
            assert_eq!(aim(&items, holder_only, &covered, true), (None, None));
            assert_eq!(aim(&items, holder_only, &[], false),
                (Some(key), Some(Action::PickUpGroundItem { item_id: id, spawn: key.spawn, to_cursor: false })));
        }
    }

    /// An AUTHORED catalog with an itemtypes chain: misc rows gld (type gold), key (stackable, maxstack 12) and hp1 (not
    /// stackable); no game data.
    pub(crate) fn gold_catalog() -> std::sync::Arc<d2r_assets::item_catalog::ItemCatalog> {
        use d2r_assets::item_catalog::{CatalogFiles, ItemCatalog, ITEMTYPES, MISC, STRING_FILES};
        struct Files(HashMap<&'static str, &'static str>);
        impl CatalogFiles for Files {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
            }
            fn contains(&self, _: &str) -> bool {
                false
            }
        }
        let files = Files(HashMap::from([
            (
                MISC,
                "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\n\
                 Gold\tgold\tgld\tgld\t1\t1\tinvgld\t0\t0\n\
                 Key\tkey\tkey\tkey\t1\t1\tinvkey\t1\t12\n\
                 Minor Healing Potion\thpot\thp1\thp1\t1\t1\tinvhp1\t0\t0\n",
            ),
            (ITEMTYPES, "ItemType\tCode\tEquiv1\tEquiv2\nGold\tgold\t\t\nKey\tkey\tmisc\t\nHealing Potion\thpot\tmisc\t\nMiscellaneous\tmisc\t\t\n"),
            (STRING_FILES[0], r#"[{"Key":"gld","enUS":"Gold"},{"Key":"key","enUS":"Key"},{"Key":"hp1","enUS":"Minor Healing Potion"}]"#),
        ]));
        std::sync::Arc::new(ItemCatalog::load(&files, "enUS"))
    }

    // The bits after the code: the "32-bit amount" bit, then the amount (least significant bit first).
    fn gold_stream(big: bool, amount: u32) -> Vec<u8> {
        (u64::from(big) | u64::from(amount) << 1).to_le_bytes()[..if big { 5 } else { 2 }].to_vec()
    }

    // The whole compact ground item (flags, format, mode, position, code), then the tail, LSB first.
    fn compact_ground_packet(action: ItemAction, id: u32, c: &[u8; 4], x: u16, tail: Vec<u8>) -> ItemPacket {
        use d2_items::items::ItemFlags;
        let (mut bytes, mut pos) = (Vec::new(), 0usize);
        let mut put = |value: u32, n: usize| {
            for i in 0..n {
                if pos % 8 == 0 {
                    bytes.push(0u8);
                }
                *bytes.last_mut().unwrap() |= (((value >> i) & 1) as u8) << (pos % 8);
                pos += 1;
            }
        };
        put(F | ItemFlags::COMPACT_SAVE, 32);
        put(101, 10);
        put(3, 3);
        put(u32::from(x), 16);
        put(5100, 16);
        put(u32::from_le_bytes(*c), 32);
        for byte in tail {
            put(u32::from(byte), 8);
        }
        let b = d2_items::items::decode_item_bits(&bytes);
        assert_eq!((b.mode, b.location, &b.base), (Some(ItemMode::OnGround), Some(ItemLocation::Ground { x, y: 5100 }), &code(c)));
        ItemPacket { opcode: 0x9c, action, length: 0, component: 0, item_id: id, owner: None, item: b }
    }

    pub(crate) fn compact_gold_packet(action: ItemAction, id: u32, x: u16, amount: u32) -> ItemPacket {
        compact_ground_packet(action, id, b"gld ", x, gold_stream(amount > 4095, amount))
    }

    /// Ground item amounts include compact gold of 12 and 32 bits, an amount the stream cuts
    /// (unknown, or the amount read earlier for the same item), a compact stackable item (unknown quantity), a plain
    /// item (none), complete gold and quantity, and a catalog without the itemtypes chain (unresolved). Unknown is
    /// never 0, and the label keeps the installed name.
    #[test]
    fn ground_amounts_come_from_the_decoded_gold_or_quantity_and_stay_explicit_when_unknown() {
        use d2_items::item_stats::ItemStats;
        use d2_items::items::{ItemFlags, ItemTail};
        let lay = |l: &mut LiveItems, id, c: &[u8; 4], x, tail| {
            l.apply(&compact_ground_packet(ItemAction::AddToGround, id, c, x, tail));
        };
        let amount = |l: &LiveItems, id: u32| ground_items(l).into_iter().find(|g| g.key.id == id).map(|g| g.amount);

        let mut l = LiveItems::new(Some(gold_catalog()));
        lay(&mut l, 50, b"gld ", 5001, gold_stream(false, 250));
        lay(&mut l, 51, b"gld ", 5003, gold_stream(false, 4095));
        lay(&mut l, 52, b"gld ", 5005, gold_stream(true, 123_456));
        lay(&mut l, 53, b"gld ", 5007, Vec::new());
        lay(&mut l, 54, b"key ", 5009, Vec::new());
        lay(&mut l, 55, b"hp1 ", 5011, Vec::new());
        assert_eq!(amount(&l, 50), Some(GroundAmount::Gold(250)));
        assert_eq!(amount(&l, 51), Some(GroundAmount::Gold(4095)));
        assert_eq!(amount(&l, 52), Some(GroundAmount::Gold(123_456)));
        assert_eq!(amount(&l, 53), Some(GroundAmount::UnknownGold), "an amount the stream does not carry is unknown, not 0");
        assert_eq!(amount(&l, 54), Some(GroundAmount::UnknownQuantity), "a compact stackable item carries no quantity");
        assert_eq!(amount(&l, 55), Some(GroundAmount::None));
        assert_eq!(l.get(55).map(|i| i.compact_gold), Some(TailField::Absent));

        // A resend that ends inside the amount keeps the amount read for this item; a new item with that id does not.
        lay(&mut l, 50, b"gld ", 5001, gold_stream(true, 9)[..1].to_vec());
        assert_eq!(amount(&l, 50), Some(GroundAmount::Gold(250)));
        l.remove(50);
        lay(&mut l, 50, b"gld ", 5001, Vec::new());
        assert_eq!(amount(&l, 50), Some(GroundAmount::UnknownGold));

        // The label keeps the installed name; the amount is published beside it (format UNRESOLVED).
        let g = ground_items(&l);
        let key = g.iter().find(|g| g.key.id == 52).unwrap().key;
        let drawn = drawn_items(&[boxed(key, [100., 500., 20., 20.])]);
        let shown = labels(&g, &drawn, |_| Tint::Default);
        assert_eq!(shown.iter().map(|l| (l.key, l.text.as_str())).collect::<Vec<_>>(), vec![(key, "Gold")]);
        let shown_gold = labels_with_gold(&g, &drawn, |_| Tint::Default);
        assert_eq!(shown_gold.iter().map(|l| (l.key, l.text.as_str())).collect::<Vec<_>>(), vec![(key, "123456 Gold")]);

        // Complete items: the tail's gold or quantity; a tail that was not decoded leaves the quantity unknown.
        let key_item = l.get(54).unwrap().clone();
        let decoded = |tail: ItemTail| LiveItem {
            flags: Some(ItemFlags(F)),
            tail: InstanceTail::Decoded { item_level: 1, sockets_filled: 0, tail, stats: ItemStats::default() },
            compact_gold: TailField::NotDecoded,
            ..key_item.clone()
        };
        let entry = l.entry(&key_item);
        assert_eq!(amount_of(&decoded(ItemTail { quantity: TailField::Value(7), ..ItemTail::default() }), entry), GroundAmount::Quantity(7));
        assert_eq!(amount_of(&decoded(ItemTail { quantity: TailField::Value(0), ..ItemTail::default() }), entry), GroundAmount::Quantity(0));
        assert_eq!(amount_of(&LiveItem { tail: InstanceTail::NotDecoded, ..decoded(ItemTail::default()) }, entry), GroundAmount::UnknownQuantity);
        let gold_item = l.get(51).unwrap().clone();
        let complete_gold = LiveItem { tail: InstanceTail::Decoded { item_level: 1, sockets_filled: 0, tail: ItemTail { gold: TailField::Value(5000), ..ItemTail::default() }, stats: ItemStats::default() }, compact_gold: TailField::NotDecoded, ..gold_item.clone() };
        assert_eq!(amount_of(&complete_gold, l.entry(&gold_item)), GroundAmount::Gold(5000));
        assert_eq!(amount_of(&gold_item, None), GroundAmount::Unresolved);

        // The shared test catalog has no itemtypes.txt: whether an item has an amount is unresolved.
        let mut plain = live();
        lay(&mut plain, 60, b"hp1 ", 5001, Vec::new());
        assert_eq!(amount(&plain, 60), Some(GroundAmount::Unresolved));
        assert_eq!(plain.get(60).map(|i| i.compact_gold), Some(TailField::NotDecoded));
    }

    #[test]
    fn deoverlap_labels_stacks_colliding_ground_labels() {
        let k1 = GroundKey { id: 1, spawn: 1 };
        let k2 = GroundKey { id: 2, spawn: 1 };
        let mut placed = vec![
            Placed { key: k1, rect: Rect::new(500., 400., 120., 24.) },
            Placed { key: k2, rect: Rect::new(510., 408., 90., 24.) },
        ];
        deoverlap_labels(&mut placed, 1080.);
        assert_eq!(placed[0].rect.y, 400.);
        assert!(placed[1].rect.y + placed[1].rect.h <= placed[0].rect.y, "colliding label must stack above without overlap: {placed:?}");

        // Top-edge downward fallback: 4 stacked labels near y=4 must all separate with zero pairwise overlap.
        let mut top: Vec<_> = (1..=4)
            .map(|id| Placed { key: GroundKey { id, spawn: 1 }, rect: Rect::new(500., 4., 120., 24.) })
            .collect();
        deoverlap_labels(&mut top, 1080.);
        for i in 0..top.len() {
            for j in (i + 1)..top.len() {
                let (a, b) = (top[i].rect, top[j].rect);
                let hit = a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!hit, "top-edge labels {i} and {j} must not overlap: {top:?}");
            }
        }
    }

    /// Runeword items on the ground emit
    /// `"ÿc5<BaseType>\n<RunewordName>"` with `Tint::Unique` (which `ground_labels::paint` renders top-to-bottom as
    /// gold Runeword name over gray base type), while Unique/Socketed/Gold items keep their single-line labels.
    #[test]
    fn runeword_ground_label_formats_two_line_gold_and_gray() {
        let mk = |id: u32, label: &str, base: &str, runeword: bool, unique: bool, amount: GroundAmount| {
            let key = GroundKey { id, spawn: 1 };
            let mut hover = ItemHover::default();
            hover.base_name = Some(base.into());
            hover.runeword = Some(runeword);
            hover.quality = Some(if unique { crate::presentation::HoverQuality::Unique } else { crate::presentation::HoverQuality::Normal });
            GroundItemView {
                key,
                arrival: id as u64,
                code: Some("brs".into()),
                art: None,
                table: Some(ItemTable::Armor),
                subtile: [5000, 5100],
                depth: 100.,
                action: ItemAction::OnGround,
                mode: Some(ItemMode::OnGround),
                held_drop: false,
                refusal_replay: false,
                label: Some(label.into()),
                amount,
                size: None,
                quality: if unique { Some(7) } else { Some(2) },
                quality_row: None,
                hover,
            }
        };
        let items = vec![
            mk(1, "Stealth", "Breast Plate", true, false, GroundAmount::None),
            mk(2, "Rhyme", "Bone Shield", true, false, GroundAmount::None),
            mk(3, "Nagelring", "Ring", false, true, GroundAmount::None),
            mk(4, "Breast Plate", "Breast Plate", false, false, GroundAmount::None),
            mk(5, "Gold", "Gold", false, false, GroundAmount::Gold(2500)),
        ];
        let drawn = drawn_items(&[
            boxed(items[0].key, [100., 500., 20., 20.]),
            boxed(items[1].key, [200., 500., 20., 20.]),
            boxed(items[2].key, [300., 500., 20., 20.]),
            boxed(items[3].key, [400., 500., 20., 20.]),
            boxed(items[4].key, [500., 500., 20., 20.]),
        ]);
        let tint_fn = |h: &ItemHover| {
            if h.runeword == Some(true) || h.quality == Some(crate::presentation::HoverQuality::Unique) {
                Tint::Unique
            } else {
                Tint::Default
            }
        };
        let out = labels_with_gold(&items, &drawn, tint_fn);
        let pairs: Vec<(u32, &str, Tint)> = out.iter().map(|l| (l.key.id, l.text.as_str(), l.tint)).collect();
        assert_eq!(
            pairs,
            vec![
                (1, "ÿc5Breast Plate\nStealth", Tint::Unique),
                (2, "ÿc5Bone Shield\nRhyme", Tint::Unique),
                (3, "Nagelring", Tint::Unique),
                (4, "Breast Plate", Tint::Default),
                (5, "2500 Gold", Tint::Default),
            ]
        );
    }

    /// A held item sent as `DropToGround` + `OnGround` plays its drop clip. An unseen item's
    /// first reveal and an `AddToGround` + `OnGround` resend stay at rest.
    #[test]
    fn player_drop_with_on_ground_mode_plays_the_drop_clip() {
        let mut l = live();
        let packet = |id: u32, action, mode, location| ItemPacket { opcode: 0x9c, action, length: 0, component: 0, item_id: id, owner: None, item: bits(F, mode, location, code(b"hax ")) };
        l.apply(&packet(70, ItemAction::PutInContainer, ItemMode::Stored, crate::live_items::tests::stored(1, 0, Some(d2_items::items::InvPage::Inventory))));
        l.apply(&packet(70, ItemAction::DropToGround, ItemMode::OnGround, ItemLocation::Ground { x: 5001, y: 5100 }));
        l.apply(&packet(71, ItemAction::DropToGround, ItemMode::OnGround, ItemLocation::Ground { x: 5003, y: 5100 }));
        l.apply(&packet(72, ItemAction::AddToGround, ItemMode::OnGround, ItemLocation::Ground { x: 5005, y: 5100 }));
        let g = ground_items(&l);
        let by_id = |id: u32| g.iter().find(|x| x.key.id == id).unwrap().clone();
        assert!(by_id(70).held_drop && by_id(70).fresh_drop(), "a held item dropped (DropToGround + OnGround) plays its drop clip");
        assert!(!by_id(71).fresh_drop(), "DropToGround + OnGround of an item never held (AOI) stays at rest");
        assert!(!by_id(72).fresh_drop(), "AddToGround + OnGround (AOI) stays at rest");
        // An OnGround resend at the same place keeps the drop's arrival and does not restart it as a new drop.
        let arrival = by_id(70).arrival;
        l.apply(&packet(70, ItemAction::OnGround, ItemMode::OnGround, ItemLocation::Ground { x: 5001, y: 5100 }));
        let again = ground_items(&l).into_iter().find(|x| x.key.id == 70).unwrap();
        assert_eq!(again.arrival, arrival);
        assert!(!again.held_drop || again.arrival == arrival);
    }

    #[test]
    fn aoi_on_ground_items_do_not_replay_drop_animation() {
        let mut l = live();
        l.apply(&ItemPacket {
            opcode: 0x9c,
            action: ItemAction::AddToGround,
            length: 0,
            component: 0,
            item_id: 90,
            owner: None,
            item: bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 5001, y: 5100 }, code(b"hax ")),
        });
        l.apply(&ItemPacket {
            opcode: 0x9c,
            action: ItemAction::DropToGround,
            length: 0,
            component: 0,
            item_id: 91,
            owner: None,
            item: bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 5003, y: 5100 }, code(b"cap ")),
        });
        l.apply(&ItemPacket {
            opcode: 0x9c,
            action: ItemAction::DropToGround,
            length: 0,
            component: 0,
            item_id: 92,
            owner: None,
            item: bits(F, ItemMode::Dropping, ItemLocation::Ground { x: 5005, y: 5100 }, code(b"hax ")),
        });
        let g = ground_items(&l);
        let by_id = |id: u32| g.iter().find(|x| x.key.id == id).unwrap().clone();
        assert!(!by_id(90).fresh_drop(), "AddToGround + OnGround (AOI) must not replay drop animation");
        assert!(!by_id(91).fresh_drop(), "DropToGround + OnGround (AOI) must not replay drop animation");
        assert!(by_id(92).fresh_drop(), "DropToGround + Dropping must play drop animation");
        let seq90 = by_id(90).arrival;
        l.apply(&ItemPacket {
            opcode: 0x9c,
            action: ItemAction::AddToGround,
            length: 0,
            component: 0,
            item_id: 90,
            owner: None,
            item: bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 5001, y: 5100 }, code(b"hax ")),
        });
        assert_eq!(ground_items(&l).iter().find(|x| x.key.id == 90).unwrap().arrival, seq90);
    }

    /// Crowded 16-item boss drop pile de-overlaps with zero pairwise collisions and stays
    /// above the lower HUD band; broken Runewords use `ÿc1` (red) for their base line.
    #[test]
    fn crowded_drop_pile_and_broken_runeword_label() {
        let mut broken_rw = ItemHover::default();
        broken_rw.base_name = Some("Monarch".into());
        broken_rw.runeword = Some(true);
        broken_rw.broken = Some(true);
        broken_rw.quality = Some(crate::presentation::HoverQuality::Normal);
        let key = GroundKey { id: 90, spawn: 1 };
        let items = vec![GroundItemView {
            key,
            arrival: 1,
            code: Some("uit".into()),
            art: None,
            table: Some(ItemTable::Armor),
            subtile: [5000, 5100],
            depth: 100.,
            action: ItemAction::OnGround,
            mode: Some(ItemMode::OnGround),
            held_drop: false,
            refusal_replay: false,
            label: Some("Spirit".into()),
            amount: GroundAmount::None,
            size: None,
            quality: None,
            quality_row: None,
            hover: broken_rw,
        }];
        let drawn = drawn_items(&[boxed(key, [400., 500., 20., 20.])]);
        let out = labels_with_gold(&items, &drawn, |_| Tint::Unique);
        assert_eq!(out[0].text, "ÿc1Monarch\nSpirit", "broken Runeword base line uses red colour code");

        // 16 items dropped on the same spot in a compact 600px-tall viewport: must spill horizontally with 0 overlaps.
        let mut pile: Vec<_> = (1..=16)
            .map(|id| Placed { key: GroundKey { id, spawn: 1 }, rect: Rect::new(900., 240., 160., 36.) })
            .collect();
        deoverlap_labels_in_viewport(&mut pile, 1920., 600.);
        for i in 0..pile.len() {
            assert!(pile[i].rect.y >= 0.0 && pile[i].rect.y + pile[i].rect.h <= 600. * 0.88 + 0.5, "label {i} inside safe HUD height: {:?}", pile[i]);
            assert!(pile[i].rect.x >= 0.0 && pile[i].rect.x + pile[i].rect.w <= 1920., "label {i} inside viewport width: {:?}", pile[i]);
            for j in (i + 1)..pile.len() {
                let (a, b) = (pile[i].rect, pile[j].rect);
                let hit = a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!hit, "crowded pile labels {i} and {j} must not overlap: {a:?} vs {b:?}");
            }
        }
    }

    /// Auto-Gold Pickup gates (option on/off, alive, empty cursor, non-modal, gold cap),
    /// immediate-pickup subtile radius (`<= 3.75`), nearest-pile selection, and global + per-item rate limits.
    #[test]
    fn auto_gold_picker_respects_radius_gates_gold_cap_and_rate_limit() {
        let gold = |id: u32, x: u16, y: u16, amt: u32| GroundItemView {
            key: GroundKey { id, spawn: 1 },
            arrival: u64::from(id),
            code: Some("gld".into()),
            art: None,
            table: Some(ItemTable::Misc),
            subtile: [x, y],
            depth: f32::from(x + y),
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::OnGround),
            held_drop: false,
            refusal_replay: false,
            label: Some("Gold".into()),
            amount: GroundAmount::Gold(amt),
            size: None,
            quality: None,
            quality_row: None,
            hover: ItemHover::default(),
        };
        let non_gold = GroundItemView {
            amount: GroundAmount::None,
            code: Some("hax".into()),
            label: Some("Hand Axe".into()),
            ..gold(9, 5000, 5000, 0)
        };
        let items = vec![
            non_gold,
            gold(1, 5003, 5000, 120), // distance 3.0 (in range)
            gold(2, 5001, 5001, 450), // distance ~1.41 (nearest!)
            gold(3, 5008, 5000, 999), // distance 8.0 (out of immediate pickup radius)
        ];
        let mut picker = AutoGoldPicker::with_overlap(false);
        let ok_gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
        let hero = Some([5000.0, 5000.0]);

        // Safety gates block pickup cleanly without recording cooldowns.
        assert_eq!(picker.poll(1000, AutoGoldGate { enabled: false, ..ok_gate }, hero, &items), None);
        assert_eq!(picker.poll(1000, AutoGoldGate { alive: false, ..ok_gate }, hero, &items), None);
        assert_eq!(picker.poll(1000, AutoGoldGate { cursor_empty: false, ..ok_gate }, hero, &items), None);
        assert_eq!(picker.poll(1000, AutoGoldGate { modal_open: true, ..ok_gate }, hero, &items), None);
        assert_eq!(picker.poll(1000, AutoGoldGate { gold_full: true, ..ok_gate }, hero, &items), None);

        // First live tick picks nearest gold pile (id=2), never the non-gold item on tile (5000, 5000).
        assert_eq!(
            picker.poll(1000, ok_gate, hero, &items),
            Some(Action::PickUpGroundItem { item_id: 2, spawn: 1, to_cursor: false })
        );
        // Global rate limit (250ms) blocks immediate follow-up.
        assert_eq!(picker.poll(1100, ok_gate, hero, &items), None);
        // Past the 250 ms limit the next pick still waits for the server's answer to pile 2 (the
        // inventory guard takes one item request at a time); out-of-range pile 3 (dist 8.0) is never picked.
        assert_eq!(picker.poll(1300, ok_gate, hero, &items), None);
        assert_eq!(picker.poll(1600, ok_gate, hero, &items), None);
        // The unanswered pickup's window ends (1000 + 3000): uncollected pile 2 (its 1200 ms cooldown long over)
        // retries cleanly, and pile 1 stays on its turn.
        assert_eq!(
            picker.poll(1000 + AUTO_GOLD_SOUND_WINDOW_MS + 1, ok_gate, hero, &items),
            Some(Action::PickUpGroundItem { item_id: 2, spawn: 1, to_cursor: false })
        );
        // Answered (pile 2 gone, gold risen), pile 1 (dist 3.0) is next.
        let rest: Vec<_> = items.iter().filter(|g| g.key.id != 2).cloned().collect();
        let t = 1000 + AUTO_GOLD_SOUND_WINDOW_MS + 20;
        let _ = picker.pickup_sound(t, Some(100), Some(&items));
        assert_eq!(picker.pickup_sound(t + 17, Some(550), Some(&rest)), Some(1), "the 450 pile cue");
        assert_eq!(
            picker.poll(t + 300, ok_gate, hero, &rest),
            Some(Action::PickUpGroundItem { item_id: 1, spawn: 1, to_cursor: false })
        );
    }

    /// Crowded 18-item piles dropped at extreme viewport corners (off-left, under-HUD bottom-right)
    /// clamp strictly inside `[0, W] x [0, 0.88*H]` (including index 0) with 0 overlaps and exact 1-to-1 click mapping.
    #[test]
    fn crowded_ground_labels_clamp_strictly_inside_viewport_and_map_clicks_exact() {
        let (vw, vh) = (1280.0f32, 720.0f32);
        let max_bottom = vh * 0.88;
        let mut edge_pile: Vec<_> = (1..=18)
            .map(|id| {
                let (x, y) = if id <= 9 { (-40.0, vh - 10.0) } else { (vw - 20.0, vh - 5.0) };
                Placed { key: GroundKey { id, spawn: 1 }, rect: Rect::new(x, y, 175.0, 28.0) }
            })
            .collect();
        deoverlap_labels_in_viewport(&mut edge_pile, vw, vh);
        for (i, p) in edge_pile.iter().enumerate() {
            assert!(
                p.rect.x >= 0.0 && p.rect.x + p.rect.w <= vw + 0.5,
                "corner label {i} must stay horizontally inside viewport: {:?}",
                p.rect
            );
            assert!(
                p.rect.y >= 0.0 && p.rect.y + p.rect.h <= max_bottom + 0.5,
                "corner label {i} must stay above HUD band: {:?}",
                p.rect
            );
            for (j, q) in edge_pile.iter().enumerate().skip(i + 1) {
                let (a, b) = (p.rect, q.rect);
                let hit = a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
                assert!(!hit, "corner labels {i} and {j} must not overlap: {a:?} vs {b:?}");
            }
            // Exact 1-to-1 click-to-item accuracy at the center of every single label.
            let center = [p.rect.x + p.rect.w * 0.5, p.rect.y + p.rect.h * 0.5];
            assert_eq!(
                ground_labels::label_under(&edge_pile, Some(center)),
                Some(p.key),
                "click on center of label {} must map exactly to {:?}",
                i,
                p.key
            );
        }
    }

    /// Non-corpse-skill left-click prefers ground loot over an un-targetable dead corpse;
    /// corpse-targeting skill still picks the corpse; full-bag refusal blocks non-gold/non-belt items without
    /// blocking gold, open-inventory cursor pickups, or potions when belt has room; and auto-gold pickup removal
    /// leaves zero ghost labels across Hold / Toggle / Timed modes.
    #[test]
    fn a_confirmed_auto_gold_pickup_plays_its_pile_size_sound() {
        let gold = |id: u32, amount: u32| GroundItemView {
            key: GroundKey { id, spawn: 1 },
            arrival: 1,
            code: Some("gld".into()),
            art: None,
            table: Some(ItemTable::Misc),
            subtile: [5001, 5001],
            depth: 0.,
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::OnGround),
            held_drop: false,
            refusal_replay: false,
            label: Some("Gold".into()),
            amount: GroundAmount::Gold(amount),
            size: None,
            quality: None,
            quality_row: None,
            hover: ItemHover::default(),
        };
        let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
        let hero = Some([5000.0, 5000.0]);
        let pile = gold(4, 650);
        let items = vec![pile.clone()];
        let mut picker = AutoGoldPicker::default();
        assert!(picker.poll(1000, gate, hero, &items).is_some());
        assert_eq!(picker.pickup_sound(1000, Some(5000), Some(&items)), None, "sent: the gold before");
        assert_eq!(picker.pickup_sound(1100, Some(5000), Some(&items)), None, "not answered yet");
        assert_eq!(picker.pickup_sound(1200, Some(5650), Some(&items)), None, "the pile still shows");
        assert_eq!(picker.pickup_sound(1300, Some(5650), Some(&[])), Some(2), "650: the medium pile sound (tier 2)");
        assert_eq!(picker.pickup_sound(1400, Some(5650), Some(&[])), None, "once");
        // the pile left but the server gave no gold (refused): silent, then the window ends
        let mut refused = AutoGoldPicker::default();
        assert!(refused.poll(0, gate, hero, &[gold(5, 40)]).is_some());
        assert_eq!(refused.pickup_sound(0, Some(100), None), None);
        assert_eq!(refused.pickup_sound(500, Some(100), None), None);
        assert_eq!(refused.pickup_sound(AUTO_GOLD_SOUND_WINDOW_MS + 1, Some(140), None), None, "too late");
        // Allow time for a manual pickup to walk to the pile.
        let mut manual = AutoGoldPicker::default();
        let one = gold(6, 1);
        manual.note_manual_pickup(one.key, 0, std::slice::from_ref(&one));
        assert_eq!(manual.pickup_sound(0, Some(100), Some(std::slice::from_ref(&one))), None);
        assert_eq!(manual.pickup_sound(6000, Some(101), Some(&[])), Some(0), "1 gold after a walk: the tiny pile sound");
        let mut not_gold = AutoGoldPicker::default();
        let mut ring = gold(7, 0);
        ring.code = Some("rin".into());
        ring.amount = GroundAmount::None;
        not_gold.note_manual_pickup(ring.key, 0, std::slice::from_ref(&ring));
        assert_eq!(not_gold.pickup_sound(0, Some(100), None), None);
        assert_eq!(not_gold.pickup_sound(100, Some(200), Some(&[])), None, "not gold: item_sounds plays it");
        assert_eq!([0, 99, 100, 499, 500, 4999, 5000].map(gold_pile_tier), [0, 0, 1, 1, 2, 2, 3]);
        assert_eq!(crate::ui_sounds::sound_of(&crate::ui_sounds::UiCue::AutoGoldPickup(0)).as_deref(), Ok("item_auto_gold_tiny_pickup_hd"));
        assert_eq!(crate::ui_sounds::sound_of(&crate::ui_sounds::UiCue::AutoGoldPickup(3)).as_deref(), Ok("item_auto_gold_large_pickup_hd"));
    }

    #[test]
    fn auto_gold_skips_the_heros_own_dropped_gold() {
        let gold = |id: u32, arrival: u64, amount: GroundAmount| GroundItemView {
            key: GroundKey { id, spawn: 1 },
            arrival,
            code: Some("gld".into()),
            art: None,
            table: Some(ItemTable::Misc),
            subtile: [5001, 5001],
            depth: 0.,
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::OnGround),
            held_drop: false,
            refusal_replay: false,
            label: Some("Gold".into()),
            amount,
            size: None,
            quality: None,
            quality_row: None,
            hover: ItemHover::default(),
        };
        let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
        let hero = Some([5000.0, 5000.0]);
        let old = gold(1, 10, GroundAmount::Gold(500));
        let mut picker = AutoGoldPicker::default();
        picker.note_own_drop(777, 1000, std::slice::from_ref(&old));
        // A monster pile with another amount arrives first, then the hero's own 777 pile.
        let monster = gold(2, 11, GroundAmount::Gold(40));
        let own = gold(3, 12, GroundAmount::Gold(777));
        let items = vec![old.clone(), monster.clone(), own.clone()];
        let first = picker.poll(1100, gate, hero, &items);
        assert!(picker.is_player_dropped(own.key), "the own drop is recognised by amount after the drop");
        assert!(!picker.is_player_dropped(monster.key) && !picker.is_player_dropped(old.key));
        // The server answers each pickup before the next frame's poll (realm-live: one pickup at a time).
        let mut items = items;
        let mut on_hand = 1_000u32;
        let mut answer = first;
        let mut picked = vec![first];
        for t in (1400..=3200).step_by(300) {
            let _ = picker.pickup_sound(t, Some(on_hand), Some(&items));
            if let Some(Action::PickUpGroundItem { item_id, .. }) = answer.take() {
                if let Some(i) = items.iter().position(|g| g.key.id == item_id) {
                    if let GroundAmount::Gold(a) = items[i].amount {
                        on_hand += a;
                    }
                    items.remove(i);
                }
            }
            let _ = picker.pickup_sound(t + 1, Some(on_hand), Some(&items));
            answer = picker.poll(t + 2, gate, hero, &items);
            picked.push(answer);
        }
        assert!(!picked.contains(&Some(Action::PickUpGroundItem { item_id: 3, spawn: 1, to_cursor: false })), "never the own pile");
        assert!(picked.contains(&Some(Action::PickUpGroundItem { item_id: 2, spawn: 1, to_cursor: false })), "monster gold still");
        // A drop whose pile never shows expires; a later pile with that amount is ordinary gold.
        let mut late = AutoGoldPicker::default();
        late.note_own_drop(50, 0, &[]);
        late.poll(OWN_GOLD_DROP_WINDOW_MS + 1, gate, None, &[]);
        late.poll(OWN_GOLD_DROP_WINDOW_MS + 2, gate, hero, &[gold(7, 1, GroundAmount::Gold(50))]);
        assert!(!late.is_player_dropped(GroundKey { id: 7, spawn: 1 }));
        // An undecoded amount after the drop is taken as the own pile.
        let mut unknown = AutoGoldPicker::default();
        unknown.note_own_drop(50, 0, &[]);
        unknown.poll(10, gate, hero, &[gold(8, 1, GroundAmount::UnknownGold)]);
        assert!(unknown.is_player_dropped(GroundKey { id: 8, spawn: 1 }));
    }

    /// With piles of 600 and 25 in reach, wait for the first pickup to finish. Tracking the second
    /// pile too early would lose the cue for the confirmed 600 gold.
    #[test]
    fn realm_live_auto_gold_waits_for_the_pending_pickup() {
        let gold = |id: u32, amount: u32| GroundItemView {
            key: GroundKey { id, spawn: 1 },
            arrival: u64::from(id),
            code: Some("gld".into()),
            art: None,
            table: Some(ItemTable::Misc),
            subtile: [5123, 5168],
            depth: 0.,
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::OnGround),
            held_drop: false,
            refusal_replay: false,
            label: Some("Gold".into()),
            amount: GroundAmount::Gold(amount),
            size: None,
            quality: None,
            quality_row: None,
            hover: ItemHover::default(),
        };
        let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
        let hero = Some([5123.0, 5168.0]);
        let mut picker = AutoGoldPicker::with_overlap(false);
        let mut items = vec![gold(105, 600), gold(103, 25)];
        let pick = |id| Some(Action::PickUpGroundItem { item_id: id, spawn: 1, to_cursor: false });
        assert_eq!(picker.poll(0, gate, hero, &items), pick(105));
        let mut on_hand = 502_443u32;
        // Frames while the server has not answered: no cue, and no second pick past the 250 ms cooldown.
        for t in (17..=850).step_by(17) {
            assert_eq!(picker.pickup_sound(t, Some(on_hand), Some(&items)), None);
            assert_eq!(picker.poll(t, gate, hero, &items), None, "the 25 pile waits for the 600 pickup at {t}");
        }
        // The pile leaves and the server confirms the 600 gold increase.
        items.retain(|g| g.key.id != 105);
        on_hand += 600;
        assert_eq!(picker.pickup_sound(867, Some(on_hand), Some(&items)), Some(2), "the 600 pile's medium cue");
        assert_eq!(picker.poll(884, gate, hero, &items), pick(103), "then the 25 pile");
        assert_eq!(picker.pickup_sound(901, Some(on_hand), Some(&items)), None);
        items.clear();
        on_hand += 25;
        assert_eq!(picker.pickup_sound(1_200, Some(on_hand), Some(&items)), Some(0), "the 25 pile's tiny cue");
        // An unanswered pickup holds the next one only for its window.
        let mut silent = AutoGoldPicker::with_overlap(false);
        let both = vec![gold(1, 50), gold(2, 60)];
        assert_eq!(silent.poll(0, gate, hero, &both), pick(1));
        assert_eq!(silent.poll(AUTO_GOLD_SOUND_WINDOW_MS, gate, hero, &both), None);
        assert!(silent.poll(AUTO_GOLD_SOUND_WINDOW_MS + 1, gate, hero, &both).is_some(), "the window ended");
    }

    /// A hero running through a cluster of five piles (9 sub-tiles/s, frames 17 ms
    /// apart) against the 1.14d answer timing: the 0x0A removal one round trip (60 ms) after the 0x16, the carried
    /// gold only at the next status flush (every 800 ms, 20 server frames). Overlapping pickups take every pile, each
    /// asked for once, with one size cue per pile in send order; the realm-live 1211 one-at-a-time order leaves piles
    /// behind (the live run 2 finding).
    #[test]
    fn realm_gold_pickup_pacing_run_through_a_cluster_takes_every_pile() {
        let pile = |id: u32, x: u16, amount: u32| GroundItemView {
            key: GroundKey { id, spawn: 1 },
            arrival: u64::from(id),
            code: Some("gld".into()),
            art: None,
            table: Some(ItemTable::Misc),
            subtile: [x, 5001],
            depth: 0.,
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::OnGround),
            held_drop: false,
            refusal_replay: false,
            label: Some("Gold".into()),
            amount: GroundAmount::Gold(amount),
            size: None,
            quality: None,
            quality_row: None,
            hover: ItemHover::default(),
        };
        let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
        let cluster = [(1u32, 5010u16, 30u32), (2, 5011, 150), (3, 5012, 700), (4, 5013, 6000), (5, 5014, 99)];
        let run = |overlap: bool| {
            let mut picker = AutoGoldPicker::with_overlap(overlap);
            let mut ground: Vec<GroundItemView> = cluster.iter().map(|&(id, x, a)| pile(id, x, a)).collect();
            let mut on_hand = 10_000u32;
            let mut removals: Vec<(u64, u32)> = Vec::new(); // (due ms, pile id)
            let mut credits: Vec<(u64, u32)> = Vec::new(); // (due ms, amount)
            let (mut asked, mut cues, mut peak) = (Vec::new(), Vec::new(), 0usize);
            for t in (0..=3_400u64).step_by(17) {
                for &(_, id) in removals.iter().filter(|(due, _)| *due <= t) {
                    let amount = cluster.iter().find(|c| c.0 == id).unwrap().2;
                    ground.retain(|g| g.key.id != id);
                    credits.push(((t / 800 + 1) * 800 + 20, amount));
                }
                removals.retain(|(due, _)| *due > t);
                on_hand += credits.iter().filter(|(due, _)| *due <= t).map(|c| c.1).sum::<u32>();
                credits.retain(|(due, _)| *due > t);
                let hero = Some([5000.0 + 9.0 * t as f32 / 1000.0, 5000.0]);
                if let Some(Action::PickUpGroundItem { item_id, .. }) = picker.poll(t, gate, hero, &ground) {
                    asked.push(item_id);
                    if ground.iter().any(|g| g.key.id == item_id) && !removals.iter().any(|r| r.1 == item_id) {
                        removals.push((t + 60, item_id));
                    }
                }
                peak = peak.max(picker.in_flight());
                cues.extend(picker.pickup_sound(t, Some(on_hand), Some(&ground)));
            }
            (asked, cues, ground.iter().map(|g| g.key.id).collect::<Vec<_>>(), on_hand, peak)
        };
        let (asked, cues, left, on_hand, peak) = run(true);
        assert_eq!(left, Vec::<u32>::new(), "every pile taken while running through");
        assert_eq!(asked, [1, 2, 3, 4, 5], "each pile asked for once, as it comes into reach");
        assert_eq!(on_hand, 10_000 + 30 + 150 + 700 + 6000 + 99);
        assert_eq!(cues, [0, 1, 2, 3, 0], "one size cue per pile, in send order");
        assert!(peak >= 2, "pickups overlapped ({peak} in flight)");
        let (_, old_cues, old_left, _, old_peak) = run(false);
        assert!(!old_left.is_empty(), "one at a time leaves piles behind: {old_left:?}");
        assert_eq!(old_cues.len(), 5 - old_left.len());
        assert_eq!(old_peak, 1);
        // Two piles answered by one flush: both cues play, one per frame; a pile still on the ground takes no rise.
        let mut picker = AutoGoldPicker::with_overlap(true);
        let hero = Some([5012.0, 5000.0]);
        let mut ground = vec![pile(7, 5011, 40), pile(8, 5012, 4000), pile(9, 5013, 500)];
        assert_eq!(picker.pickup_sound(0, Some(100), Some(&ground)), None);
        let mut asked = Vec::new();
        for t in [0u64, 20, 40, 80, 120] {
            if let Some(Action::PickUpGroundItem { item_id, .. }) = picker.poll(t, gate, hero, &ground) {
                asked.push((t, item_id));
            }
        }
        assert_eq!(asked, [(0, 8), (40, 7), (80, 9)], "nearest first, one server frame apart, no repeats");
        ground.retain(|g| g.key.id == 9);
        assert_eq!(picker.pickup_sound(200, Some(100), Some(&ground)), None, "removed, no gold yet");
        assert_eq!(picker.pickup_sound(820, Some(4140), Some(&ground)), Some(2), "the 4000 pile (500..=4999)");
        assert_eq!(picker.pickup_sound(837, Some(4140), Some(&ground)), Some(0), "then the 40 pile");
        assert_eq!(picker.pickup_sound(854, Some(4140), Some(&ground)), None);
        assert_eq!(picker.in_flight(), 1, "pile 9 still waits");
        ground.clear();
        assert_eq!(picker.pickup_sound(1_620, Some(4640), Some(&ground)), Some(2), "the 500 pile");
        assert_eq!(picker.in_flight(), 0);
        // The in-flight bound while piles remain unremoved on the ground.
        let mut busy = AutoGoldPicker::with_overlap(true);
        let many: Vec<_> = (0..12u32).map(|i| pile(20 + i, 5012, 10)).collect();
        let sent = (0..12u64).filter(|i| busy.poll(i * AUTO_GOLD_OVERLAP_SPACING_MS, gate, hero, &many).is_some()).count();
        assert_eq!(sent, AUTO_GOLD_MAX_IN_FLIGHT);

        // Once 0x0A removes earlier piles while carried gold still waits for the ~800 ms flush,
        // a 12-pile cluster completes smoothly without stalling at AUTO_GOLD_MAX_IN_FLIGHT.
        let mut burst = AutoGoldPicker::with_overlap(true);
        let mut ground: Vec<_> = (0..12u32).map(|i| pile(100 + i, 5012, 50)).collect();
        assert_eq!(burst.pickup_sound(0, Some(1_000), Some(&ground)), None);
        let mut asked = Vec::new();
        for i in 0..12u64 {
            let t = i * AUTO_GOLD_OVERLAP_SPACING_MS;
            if let Some(Action::PickUpGroundItem { item_id, .. }) = burst.poll(t, gate, hero, &ground) {
                asked.push(item_id);
                // Server removes the pile immediately via 0x0A before the 800 ms carried-gold flush.
                ground.retain(|g| g.key.id != item_id);
            }
        }
        assert_eq!(asked.len(), 12, "all 12 piles sent smoothly without stalling on the 800 ms flush");
        assert!(ground.is_empty());
        // A transiently unremoved pile is not spammed within AUTO_GOLD_ITEM_COOLDOWN_MS, then retries cleanly.
        let mut retry = AutoGoldPicker::with_overlap(true);
        let single = vec![pile(200, 5012, 75)];
        assert!(retry.poll(0, gate, hero, &single).is_some());
        assert_eq!(retry.poll(AUTO_GOLD_ITEM_COOLDOWN_MS - 1, gate, hero, &single), None);
        assert!(retry.poll(AUTO_GOLD_ITEM_COOLDOWN_MS, gate, hero, &single).is_some());
    }

    #[test]
    fn hidden_refusal_cannot_consume_the_manual_gold_drop_match() {
        let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, ..Default::default() };
        let hero = Some([5000., 5100.]);
        let mut live = LiveItems::new(Some(gold_catalog()));
        let mut picker = AutoGoldPicker::default();
        live.apply(&compact_gold_packet(ItemAction::AddToGround, 61, 5002, 25));
        picker.note_own_drop(25, 1000, &ground_items(&live));
        live.remove(61);
        live.apply(&compact_gold_packet(ItemAction::OnGround, 61, 5002, 25));
        assert!(live.replay_drop(61));
        let refused = ground_items(&live);
        assert!(refused[0].refusal_replay);
        assert_eq!(picker.poll_visible(1100, gate, hero, &refused, |_| false), None);
        assert!(!picker.is_player_dropped(refused[0].key));

        // The actual reply uses the amount fallback. Keep the refused pile hidden.
        live.apply(&compact_gold_packet(ItemAction::AddToGround, 62, 5000, 25));
        let items = ground_items(&live);
        assert_eq!(items[1].key.id, 62);
        assert_eq!(picker.poll_visible(1200, gate, hero, &items, |k| k.id == 62), None);
        assert!(picker.is_player_dropped(items[1].key));
    }

    #[test]
    fn auto_gold_one_manual_drop_cannot_claim_an_equal_monster_pile() {
        let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, ..Default::default() };
        let hero = Some([5000., 5100.]);
        for same_frame in [false, true] {
            let mut live = LiveItems::new(Some(gold_catalog()));
            let mut picker = AutoGoldPicker::default();
            picker.note_own_drop(25, 1000, &[]);
            live.note_own_gold_drop(25);
            let monster = compact_gold_packet(ItemAction::AddToGround, 61, 5002, 25);
            if same_frame {
                live.apply(&monster);
            }
            live.apply(&compact_gold_packet(ItemAction::DropToGround, 62, 5000, 25));
            live.apply(&compact_gold_packet(ItemAction::DropToGround, 63, 5001, 80));
            // Hidden piles still participate in ownership tracking.
            assert_eq!(picker.poll_visible(1100, gate, hero, &ground_items(&live), |_| false), None);
            if !same_frame {
                live.apply(&monster);
            }
            let items = ground_items(&live);
            let pick = picker.poll_visible(1200, gate, hero, &items, |_| true);
            let key = |id| items.iter().find(|g| g.key.id == id).unwrap().key;
            assert!(picker.is_player_dropped(key(62)));
            assert!(picker.is_player_dropped(key(63)), "another player's gold stays protected");
            assert!(!picker.is_player_dropped(key(61)), "same_frame={same_frame}");
            assert_eq!(pick, Some(Action::PickUpGroundItem { item_id: 61, spawn: key(61).spawn, to_cursor: false }));
        }
    }

    #[test]
    fn auto_gold_skips_any_players_gold_and_keeps_monster_and_map_gold() {
        let gold = |id: u32, arrival: u64, action: ItemAction, x: u16| GroundItemView {
            key: GroundKey { id, spawn: 1 },
            arrival,
            code: Some("gld".into()),
            art: None,
            table: Some(ItemTable::Misc),
            subtile: [x, 5001],
            depth: 0.,
            action,
            mode: None,
            held_drop: false,
            refusal_replay: false,
            label: Some("Gold".into()),
            amount: GroundAmount::Gold(100 + id),
            size: None,
            quality: None,
            quality_row: None,
            hover: ItemHover::default(),
        };
        let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
        let hero = Some([5000.0, 5000.0]);
        // Manual drops by others and death gold both arrive as DropToGround without a local 0x50.
        let other = gold(1, 1, ItemAction::DropToGround, 5000);
        let death = gold(2, 2, ItemAction::DropToGround, 5001);
        let monster = gold(3, 3, ItemAction::AddToGround, 5002);
        let map = gold(4, 4, ItemAction::OnGround, 5003);
        let mut picker = AutoGoldPicker::default();
        let mut picked = Vec::new();
        // The server takes each picked pile (realm-live: the next pick waits for the answer or its window).
        let mut ground = vec![other.clone(), death.clone(), monster.clone(), map.clone()];
        for t in 0..16u64 {
            let p = picker.poll(t * 300, gate, hero, &ground);
            if let Some(Action::PickUpGroundItem { item_id, .. }) = p {
                ground.retain(|g| g.key.id != item_id);
            }
            picked.push(p);
        }
        let ids: Vec<u32> = picked.iter().flatten().map(|a| match a { Action::PickUpGroundItem { item_id, .. } => *item_id, _ => 0 }).collect();
        assert!(ids.contains(&3) && ids.contains(&4), "monster and map gold are picked: {ids:?}");
        assert!(!ids.contains(&1) && !ids.contains(&2), "never player gold: {ids:?}");
        // Out of view and back (a later reveal at rest): still player gold until the area resets.
        picker.poll(10_000, gate, hero, &[]);
        let back = gold(1, 9, ItemAction::OnGround, 5000);
        for t in 0..8u64 {
            assert_eq!(picker.poll(11_000 + t * 300, gate, hero, std::slice::from_ref(&back)), None);
        }
        assert!(picker.is_player_dropped(back.key));
        picker.reset();
        assert!(!picker.is_player_dropped(back.key));
    }

    #[test]
    fn corpse_priority_full_bag_guard_and_auto_gold_zero_ghost_labels() {
        use crate::presentation::{InventoryView, ItemView};
        use crate::world_pointer::{PointerSnapshot, PointerUnit};
        use d2_gs::monsters::ServerUnitId;

        // 1. Loot over un-targetable corpse when non-corpse skill is active.
        let corpse_key = ActorKey { id: ServerUnitId(50), spawn: 1 };
        let live_key = ActorKey { id: ServerUnitId(51), spawn: 1 };
        let loot_key = GroundKey { id: 900, spawn: 1 };
        let rect = Rect::new(400., 300., 60., 60.);
        let world = WorldPicks {
            monsters: vec![
                PickCandidate { key: corpse_key, rect, depth: 500., selectable: true },
            ],
            objects: vec![],
        };
        let ptr = PointerSnapshot {
            units: vec![
                PointerUnit { key: corpse_key, depth: 500., hoverable: true, corpse: true, allied_pet: false, owned_pet_assignment: None, pet: false, interact: false, title: None },
                PointerUnit { key: live_key, depth: 500., hoverable: true, corpse: false, allied_pet: false, owned_pet_assignment: None, pet: false, interact: false, title: None },
            ],
            ..Default::default()
        };
        let loot_cand = vec![PickCandidate { key: loot_key, rect, depth: 100., selectable: true }];
        // Non-corpse skill: ground loot beats dead corpse!
        assert_eq!(
            item_under_with_corpse(Some(&world), Some(&ptr), false, &loot_cand, [430., 330.], &[]),
            Some(loot_key),
            "non-corpse skill must prefer ground loot over un-targetable dead corpse"
        );
        // Corpse skill (e.g. Corpse Explosion): corpse still wins by depth!
        assert_eq!(
            item_under_with_corpse(Some(&world), Some(&ptr), true, &loot_cand, [430., 330.], &[]),
            None,
            "corpse-targeting skill keeps corpse priority"
        );
        // Live monster still wins over lower-depth loot!
        let live_world = WorldPicks {
            monsters: vec![PickCandidate { key: live_key, rect, depth: 500., selectable: true }],
            objects: vec![],
        };
        assert_eq!(
            item_under_with_corpse(Some(&live_world), Some(&ptr), false, &loot_cand, [430., 330.], &[]),
            None,
            "live monster keeps priority over lower-depth ground loot"
        );

        // 2. Full-bag refusal guard (10x4 bag completely full of 1x1 charms).
        let mut full_inv = InventoryView { size: [10, 4], items: Vec::new() };
        for row in 0..4u8 {
            for col in 0..10u8 {
                full_inv.items.push(ItemView {
                    id: 1000 + u32::from(row) * 10 + u32::from(col),
                    location: Location::Bag { column: col, row },
                    size: [1, 1],
                    art: None,
                    classic_art: None,
                    label: "Charm".into(),
                    usable: false,
                    hover: ItemHover::default(),
                });
            }
        }
        let axe = GroundItemView {
            key: loot_key,
            subtile: [5000, 5000],
            depth: 100.,
            code: Some("hax".into()),
            label: Some("Hand Axe".into()),
            art: None,
            hover: ItemHover::default(),
            action: ItemAction::AddToGround,
            mode: Some(ItemMode::OnGround),
            held_drop: false,
            refusal_replay: false,
            table: Some(ItemTable::Weapons),
            arrival: 1,
            amount: GroundAmount::None,
            size: Some([1, 3]),
            quality: None,
            quality_row: None,
        };
        assert!(bag_has_no_room(&axe, false, Some(&full_inv), true), "full bag blocks closed-inventory pickup");
        assert!(
            !ground_item_blocked_by_full_bag(&axe, false, Some(&full_inv), true),
            "harro: retail walks to the item and refuses there, so the window never pre-blocks it with red text"
        );
        assert!(!bag_has_no_room(&axe, true, Some(&full_inv), true), "open inventory allows pickup to cursor");
        let gold = GroundItemView { amount: GroundAmount::Gold(500), code: Some("gld".into()), size: Some([1, 1]), ..axe.clone() };
        assert!(!bag_has_no_room(&gold, false, Some(&full_inv), true), "gold is never blocked by full bag");
        let pot = GroundItemView { code: Some("hp5".into()), size: Some([1, 1]), ..axe.clone() };
        assert!(!bag_has_no_room(&pot, false, Some(&full_inv), false), "potion allowed when belt has room");
        assert!(bag_has_no_room(&pot, false, Some(&full_inv), true), "potion blocked when both bag and belt are full");

        // 3. Auto-gold pickup removal prunes tracker and leaves zero ghost labels.
        let mut picker = AutoGoldPicker::default();
        let ok_gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, modal_open: false, gold_full: false };
        let items_before = vec![gold.clone()];
        assert_eq!(
            picker.poll(1000, ok_gate, Some([5000.0, 5000.0]), &items_before),
            Some(Action::PickUpGroundItem { item_id: gold.key.id, spawn: gold.key.spawn, to_cursor: false })
        );
        // Server confirms gold pickup -> item removed from ground list -> zero ghost labels + pruned tracker!
        let items_after: Vec<GroundItemView> = Vec::new();
        assert_eq!(picker.poll(1300, ok_gate, Some([5000.0, 5000.0]), &items_after), None);
        assert!(picker.per_item_ms.is_empty(), "removed gold pile pruned from AutoGoldPicker");
        let drawn = drawn_items(&[boxed(gold.key, [400., 300., 20., 20.])]);
        assert!(labels_with_gold(&items_after, &drawn, |_| Tint::Default).is_empty(), "zero ghost labels after gold removal");
    }

    #[test]
    fn deoverlap_labels_in_rect_clamps_pillarbox_4x3_and_widescreen_16x9() {
        let pillarbox = Rect::new(240.0, 0.0, 1440.0, 1080.0);
        let widescreen = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        for (tag, vp) in [("pillarbox", pillarbox), ("widescreen", widescreen)] {
            let mut pile: Vec<_> = (1..=20)
                .map(|id| {
                    let (x, y) = if id <= 10 {
                        (vp.x - 120.0, vp.bottom() - 10.0)
                    } else {
                        (vp.right() + 40.0, vp.y - 30.0)
                    };
                    Placed { key: GroundKey { id, spawn: 1 }, rect: Rect::new(x, y, 180.0, 28.0) }
                })
                .collect();
            deoverlap_labels_in_rect(&mut pile, vp);
            let max_bottom = vp.y + vp.h * 0.88;
            for (i, p) in pile.iter().enumerate() {
                assert!(
                    p.rect.x >= vp.x && p.rect.x + p.rect.w <= vp.right() + 0.5,
                    "{tag} label {i} escaped horizontal viewport {vp:?}: {:?}",
                    p.rect
                );
                assert!(
                    p.rect.y >= vp.y && p.rect.y + p.rect.h <= max_bottom + 0.5,
                    "{tag} label {i} escaped vertical safe band {vp:?}: {:?}",
                    p.rect
                );
                for (j, q) in pile.iter().enumerate().skip(i + 1) {
                    let (a, b) = (p.rect, q.rect);
                    let hit = a.x < b.x + b.w && b.x < a.x + a.w && a.y < b.y + b.h && b.y < a.y + a.h;
                    assert!(!hit, "{tag} labels {i} and {j} overlapped: {a:?} vs {b:?}");
                }
            }
        }
    }

    #[test]
    fn ground_items_carries_classic_quality_and_quality_row() {
        use d2_items::items::{CompleteHeader, ItemQuality, QualityData, QualityRow};

        let mut l = live();
        let mut uniq = bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 5001, y: 5100 }, code(b"hax "));
        uniq.complete = Some(CompleteHeader {
            sockets_filled: 0,
            item_level: 85,
            quality: ItemQuality::Unique,
            inv_gfx: None,
            auto_affix: None,
        });
        uniq.quality_data = Some(QualityData::Unique(QualityRow::Row(250)));
        l.apply(&ItemPacket {
            opcode: 0x9c,
            action: ItemAction::AddToGround,
            length: 0,
            component: 0,
            item_id: 401,
            owner: None,
            item: uniq,
        });

        let mut set_item = bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 5002, y: 5100 }, code(b"cap "));
        set_item.complete = Some(CompleteHeader {
            sockets_filled: 0,
            item_level: 70,
            quality: ItemQuality::Set,
            inv_gfx: None,
            auto_affix: None,
        });
        set_item.quality_data = Some(QualityData::Set(QualityRow::Row(79)));
        l.apply(&ItemPacket {
            opcode: 0x9c,
            action: ItemAction::AddToGround,
            length: 0,
            component: 0,
            item_id: 402,
            owner: None,
            item: set_item,
        });

        let items = ground_items(&l);
        let u = items.iter().find(|g| g.key.id == 401).expect("unique ground item");
        assert_eq!(u.quality, Some(7));
        assert_eq!(u.quality_row, Some(250));
        let s = items.iter().find(|g| g.key.id == 402).expect("set ground item");
        assert_eq!(s.quality, Some(5));
        assert_eq!(s.quality_row, Some(79));
    }
}
