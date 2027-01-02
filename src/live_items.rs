//! Live item reducer: the character's items as the server's 0x9C/0x9D item packets
//! (`d2_items::items::ItemPacket`) and item unit removals describe them, resolved once per base code through
//! the installed `d2r_assets::item_catalog::ItemCatalog` to a name, inventory size and HD picture, and published as
//! [`crate::presentation::InventoryView`].
//!
//! Root binds it: `WorldEvent::Item(packet)` -> [`LiveItems::apply`], the local player id from
//! `WorldEvent::PlayerAssigned` -> [`LiveItems::set_player`], a 0x0A unit removal of unit type 4 ->
//! [`LiveItems::remove`], `WorldEvent::ActLoaded` -> [`LiveItems::reset_ground`]. It does not print per packet:
//! callers read [`LiveItems::revision`], [`LiveItems::view`], [`LiveItems::take_transitions`] and
//! [`LiveItems::take_notes`] (deduplicated resolution problems).
//!
//! 1.14d packet rules:
//! - An item is keyed by its server unit id. Its base code comes only from a packet that carried it. A later packet
//!   whose bitstream ended before the code (a short update) keeps the stored code; an item first seen without a code
//!   keeps `code: None` and stays out of the view, with a note. Nothing is inferred from position or action.
//! - An ear has no wire code. Use `ear ` when the ear flag is set.
//! - Reused ids: a packet with a different base code for a live id is a new item (the server reuses an id only
//!   after the old unit is gone, so the removal was missed). The old item is dropped (transition `Removed`) and
//!   `spawn` grows, so a consumer keyed by (id, spawn) restarts.
//! - Socket fillers follow a socketed parent's update as 0x9D `ItemInSocket` with the parent as owner,
//!   except for quantity updates. Remove a previously known filler with its own transition if it is
//!   missing at the next unrelated event (another item packet, 0x0A, 0x3E or an act change). An emptied socket
//!   shows empty and the id starts a new spawn when reused. A parent packet with `QUANTITY` or without the
//!   `SOCKETED` flag keeps the known fillers. A removed parent takes its fillers with it.
//! - Owner: 0x9D names its owner. Unit type 0 with the local player id is the character; type 4 is the parent item
//!   of a socketed child (the child belongs to whoever holds the parent); type 6 with id -1 is no owner. 0x9C has no
//!   owner field. Treat stored, belt and cursor items as the character's, ground items as world items
//!   and shop actions as the vendor's. Explicit carried placements can also have the `IN_STORE` bit.
//! - Container: mode 3 / 5 ground, 4 cursor, 1 equipped (body location), 2 belt (slot = grid x), 6 socketed,
//!   0 stored by page (inventory = bag, cube, stash, trade; no page = unplaced).
//! - The view holds the character's bag items and the ten panel body locations (`bodylocs.txt` rows 1..=10, which
//!   are the wire body locations). Weapon-switch slots 11 / 12, the belt, the cube, the stash, trade, the cursor
//!   and the ground are tracked here but not drawn by the current panel.
//! - Sizes and pictures come only from the catalog: no catalog row or no `invwidth`/`invheight` -> the item is left
//!   out of the view (a note says why); an HD picture that is not in storage -> `art: None` (the panel draws the
//!   label as a visible gap).
//! - Instance fields stay apart from the base row: `quality`, `inv_gfx`, the unique / set record (`quality_row`,
//!   the wire's 12-bit file index = uniqueitems / setitems record index; `NotSent` when unidentified), the
//!   runeword string id and the personalized name are the item's own and go to the catalog per item
//!   (`ItemCatalog::packet_icon`), which picks the record's picture and name only when the record's base code is
//!   the item's code. A packet without them keeps the stored values (the row only while the quality is the same);
//!   a reused id starts empty. A normal-quality item whose packet stopped at `NeedsItemType` is decoded again from
//!   the same packet bitstream with the base row's itemtypes facts; without them that tail stays UNRESOLVED.
//! - `ItemView::usable` is the catalog row's `useable` flag (`ItemEntry::useable`, the one reading of the installed
//!   weapons / armor / misc `useable` column). Inside the reducer the flag is `Option<bool>` ([`LiveItems::usable`]):
//!   no catalog, no code, no row, no column or an unreadable cell stay `None` with a note, and only `Some(true)` is
//!   usable in the view or for [`LiveItems::plan_use`].
//! - Names: an identified unique / set shows its record's name; other qualities take the catalog's instance name
//!   (`ItemCatalog::instance_name`: magic affixes, rare / crafted names, runeword, superior, low quality, composed
//!   with the installed name formats) only when every part resolved. Otherwise the label stays the base name and
//!   `ItemHover::name` says why: `NotDecoded`, `Unidentified` (no ids sent) or `Unresolved` (a note names the
//!   part). An ear is named from its decoded owner name (`ItemCatalog::ear_name`: `PlayerNameOnItemstring` and
//!   `PlayerBodyPartFormat`); without the owner name it is `NotDecoded`, and an owner that does not resolve keeps
//!   `Unresolved` with the owner in brackets. A personalized item with a final or provisional name puts its decoded
//!   personalized name before that name line (`ItemCatalog::personalized_name`, always `Provisional`). Without the
//!   name bytes it is `NotDecoded` (never the name of an earlier spawn), and an unidentified one stays
//!   `Unidentified`. The name ids are kept per item like the unique / set record (`names`), a compact item counts
//!   as normal quality. Every item view takes this one name: bag, stash, cube, belt, cursor, socket fillers, the
//!   ground list, vendor and hireling panels, and the tooltip title (`ItemView::label`).
//! - Ear owner: the decoded owner class id and level go to `ItemHover::ear_owner` as raw values. They are kept like
//!   the owner name, and a reused id starts without them.
//! - `ItemView::hover` carries only decoded facts: the complete header's quality, the identified / ethereal /
//!   socketed flags, the name status, the localized base name drawn under a unique / set / rare / crafted /
//!   runeword name, and from the fields after the name ([`InstanceTail`]: the same packet bitstream decoded again
//!   with `ItemCatalog::tail_tables`, the installed itemstatcost.txt widths) the socket total (the reader's clamp,
//!   `ItemEntry::socket_total`) next to the header's filled count, the durability and the quantity (items table
//!   `maxstack` as its base maximum). Each is `Unknown` when it was not decoded or a table fact is missing (a note
//!   says which), and a maximum is `max_final` only when no stat list follows (stats can raise it; unidentified
//!   items send none). Defense and requirements stay unpublished (stats change them).
//!
//! Server requests: this module sends nothing and keeps no request state. [`LiveItems::plan_move`] checks a panel
//! move (`MoveRequest`) against the published state (stale source, ownership, cursor, catalog footprint, bag bounds,
//! overlap, panel slot) and returns the ordered `d2_gs::item_commands::ItemCommand` steps;
//! [`LiveItems::plan_use`] checks a right-click use (own bag item, useable `Some(true)`) and returns the 0x20 step. The one network
//! controller (classes `item_commands` guard, root-bound) sends them one at a time, each only after the
//! previous step's confirmation; it encodes, times out and reports refusals. The server stays the authority (item
//! type, class and stat requirements are checked there; its answer arrives as the next item packets).

#[cfg(test)]
#[path = "live_items/sorceress_mastery_display_tests.rs"]
mod sorceress_mastery_display_tests;

#[cfg(test)]
mod levitation_tests;

mod shared_instance;
mod socket_properties;
mod sunder;
mod weapon_tooltip;

/// What a loose gem or rune adds in a socket of each apply type (weapon, helm, shield); an apply type with a mod that
/// is not known stays empty.
pub fn loose_filler_stats(code: &str) -> Option<[Vec<HoverStat>; 3]> {
    socket_properties::loose(code)
}

/// Item-card damage and the enhanced one-hand marks for a wearer of `level`.
pub fn weapon_damage_at_level(hover: &crate::presentation::ItemHover, level: u32) -> Option<(crate::presentation::WeaponDamage, [bool; 2])> {
    weapon_tooltip::active()?.for_item(hover.base_code.as_deref()?, hover, Some(level))
}

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

/// When swapping a smaller bag item into an occupied equipment slot whose displaced item
/// does not fit back into the exact source bag cell, emit `[PickUp, SwapCursorWithBody]` leaving the displaced item
/// on the server cursor (matching retail D2/D2R) instead of refusing with `DisplacedDoesNotFit`.
/// `D2R_BODY_SWAP_LEAVE_CURSOR=0` restores the refusal.
pub fn body_swap_leave_cursor_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_BODY_SWAP_LEAVE_CURSOR").map_or(true, |v| v.trim() != "0"))
}

/// Gamble preview items (`ItemFlags::GAMBLE`) intentionally stop after their base code on
/// the 1.14d wire without sending an inventory graphic index (`inv_gfx`). Fall back to `InvGfx1` (`Some(0)`) so
/// Gamble rings/amulets render their installed HD sprite instead of bare text. `D2R_GAMBLE_ICON=0` disables.
pub fn gamble_icon_on() -> bool {
    std::env::var("D2R_GAMBLE_ICON").map_or(true, |v| v.trim() != "0")
}

/// Horadric Cube transmutation outputs can arrive as `0x9C PutInContainer`
/// (`InvPage::Cube`) carrying `flags` bit `0x2000` (`ItemFlags::IN_STORE`). Keep `PutInContainer` onto the
/// player's own Cube/Inventory/Stash containers owned by `Holder::Own` instead of misfiling them as vendor shop items.
/// `D2R_CUBE_OUTPUT_FLAG=0` disables this guard.
pub fn cube_output_flag_on() -> bool {
    std::env::var("D2R_CUBE_OUTPUT_FLAG").map_or(true, |v| v.trim() != "0")
}

use d2r_assets::item_catalog::{
    InstanceName, ItemCatalog, ItemCode, ItemEntry, ItemWire, STAT_ITEM_EXTRA_STACK, STAT_ITEM_INDESCTRUCTIBLE, STAT_MAXDURABILITY, ServerItemId,
    WireNames, WireRow, WireRuneword,
};
use d2r_ui::inventory_layout::GridDims;
use d2_gs::item_commands::{self as cmd, GridCell, ItemCommand, ItemGuid, StoragePage};
use d2_items::item_stats::{ItemStat, ItemStats, StatDef, StatDefs, StatListKind, decode_item_stats};
use d2_items::items::{
    CompleteHeader, InvPage, ItemAction, ItemBase, ItemBits, ItemFlags, ItemLocation, ItemMode, ItemPacket, ItemQuality, ItemStop, ItemTail,
    NormalTypes, QualityData, QualityRow, SaveWidth, StatLists, TailField, TailLayout, WireDurability,
};

use crate::presentation::{
    BeltItemView, BeltView, CursorItemView, HoverAffixes, HoverCount, HoverEarOwner, HoverField, HoverQuality, HoverSocketItem, HoverSocketSlot, HoverSockets,
    HoverStat, HoverStatLists, InventoryView, ItemHover, ItemView, Location, MoveRequest, NameStatus,
};

/// Bag columns and rows of the original player inventory (`inventory.txt`, the same 10 x 4 for every class).
pub const BAG: [u8; 2] = GridDims::BACKPACK.cells();
/// `inventory.txt` path in the installed game data.
pub const INVENTORY_TXT: &str = "data/global/excel/inventory.txt";

const PLAYER_CLASS_ROWS: [&str; 8] = ["Amazon", "Sorceress", "Necromancer", "Paladin", "Barbarian", "Druid", "Assassin", "Warlock"];
const CUBE_ROW: &str = "Transmogrify Box Page 1";

/// The backpack and Horadric Cube grids of the server's `inventory.txt` (`gridX`, `gridY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InventoryGrids {
    pub backpack: GridDims,
    pub cube: GridDims,
}

impl InventoryGrids {
    /// Vanilla D2R: a 10 x 4 backpack and a 3 x 4 cube.
    pub const VANILLA: Self = Self { backpack: GridDims::BACKPACK, cube: GridDims::CUBE };

    /// All player class rows must agree on the backpack (the panel has one grid); the cube row is required.
    pub fn parse(inventory_txt: &str) -> Result<Self, String> {
        let mut lines = inventory_txt.trim_start_matches('\u{feff}').lines();
        let header: Vec<&str> = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
        let col = |name: &str| header.iter().position(|h| h.eq_ignore_ascii_case(name)).ok_or_else(|| format!("inventory.txt has no `{name}` column"));
        let (class, x, y) = (col("class")?, col("gridX")?, col("gridY")?);
        let (mut backpack, mut cube) = (None, None);
        for line in lines {
            let row: Vec<&str> = line.split('\t').map(str::trim).collect();
            let name = row.get(class).copied().unwrap_or("");
            let is_player = PLAYER_CLASS_ROWS.iter().any(|c| c.eq_ignore_ascii_case(name));
            if !is_player && !name.eq_ignore_ascii_case(CUBE_ROW) {
                continue;
            }
            let dim = |col: usize, axis: &str| -> Result<u8, String> {
                let cell = row.get(col).copied().unwrap_or("");
                cell.parse::<u8>().ok().filter(|n| *n > 0).ok_or_else(|| format!("inventory.txt {name}: invalid {axis} {cell:?}"))
            };
            let dims = GridDims::new(dim(x, "gridX")?, dim(y, "gridY")?);
            if is_player {
                match backpack.replace(dims) {
                    Some(first) if first != dims => {
                        return Err(format!("inventory.txt {name}: backpack {}x{} differs from {}x{}", dims.cols, dims.rows, first.cols, first.rows));
                    }
                    _ => {}
                }
            } else {
                cube = Some(dims);
            }
        }
        Ok(Self {
            backpack: backpack.ok_or("inventory.txt has no player class row")?,
            cube: cube.ok_or_else(|| format!("inventory.txt has no `{CUBE_ROW}` row"))?,
        })
    }

    /// `read` is any installed-file reader (`data/...` path -> bytes).
    pub fn load(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Self, String> {
        let bytes = read(INVENTORY_TXT).map_err(|e| format!("{INVENTORY_TXT}: {e}"))?;
        Self::parse(&String::from_utf8_lossy(&bytes))
    }
}

#[cfg(test)]
mod inventory_grid_tests {
    use super::*;

    const HEAD: &str = "class\tinvLeft\tgridX\tgridY\tgridLeft\n";

    fn table(rows: &[(&str, &str, &str)]) -> String {
        rows.iter().fold(HEAD.to_owned(), |text, (class, x, y)| format!("{text}{class}\t0\t{x}\t{y}\t0\n"))
    }

    #[test]
    fn vanilla_rows_read_10_by_4_and_3_by_4() {
        let rows = [("Amazon", "10", "4"), ("Sorceress", "10", "4"), ("Monster", "10", "10"), ("Transmogrify Box Page 1", "3", "4"), ("Expansion", "", ""), ("Druid", "10", "4"), ("Warlock", "10", "4"), ("Amazon2", "10", "4")];
        let grids = InventoryGrids::parse(&table(&rows)).unwrap();
        assert_eq!(grids, InventoryGrids::VANILLA);
        assert_eq!((grids.backpack.cells(), grids.cube.cells()), (BAG, [3, 4]));
    }

    #[test]
    fn extended_rows_read_10_by_6_and_10_by_8() {
        let rows = [("Amazon", "10", "6"), ("Necromancer", "10", "6"), ("Trade Page 1", "10", "4"), ("Transmogrify Box Page 1", "10", "8"), ("Big Bank Page 1", "10", "10"), ("Warlock", "10", "6")];
        let grids = InventoryGrids::parse(&format!("\u{feff}{}", table(&rows))).unwrap();
        assert_eq!((grids.backpack, grids.cube), (GridDims::new(10, 6), GridDims::new(10, 8)));
        assert_eq!(InventoryGrids::load(|path| if path == INVENTORY_TXT { Ok(table(&rows).into_bytes()) } else { Err("absent".into()) }), Ok(grids));
    }

    #[test]
    fn the_player_classes_must_agree_and_every_row_must_be_valid() {
        let split = [("Amazon", "10", "6"), ("Sorceress", "10", "4"), ("Transmogrify Box Page 1", "3", "4")];
        assert!(InventoryGrids::parse(&table(&split)).unwrap_err().contains("differs"));
        assert!(InventoryGrids::parse(&table(&[("Amazon", "10", "4")])).unwrap_err().contains("Transmogrify Box Page 1"));
        assert!(InventoryGrids::parse(&table(&[("Transmogrify Box Page 1", "3", "4")])).unwrap_err().contains("player class"));
        for (x, y) in [("0", "4"), ("10", "-1"), ("x", "4"), ("", "4"), ("256", "4")] {
            let rows = [("Amazon", x, y), ("Transmogrify Box Page 1", "3", "4")];
            assert!(InventoryGrids::parse(&table(&rows)).unwrap_err().contains("invalid"), "{x} {y}");
        }
        assert!(InventoryGrids::parse("class\tgridX\nAmazon\t10\n").unwrap_err().contains("gridY"));
        assert!(InventoryGrids::load(|_| Err("no file".into())).unwrap_err().contains(INVENTORY_TXT));
    }

    #[test]
    fn the_store_serves_vanilla_grids_until_the_server_grids_are_set() {
        let mut items = LiveItems::with_server_columns(None, &crate::server_stats::ServerColumns::Installed);
        assert_eq!((items.bag_grid(), items.cube_grid()), (GridDims::BACKPACK, [3, 4]));
        let before = items.revision();
        items.set_grids(InventoryGrids::VANILLA);
        assert_eq!(items.revision(), before, "unchanged grids do not republish the views");
        let extended = InventoryGrids { backpack: GridDims::new(10, 6), cube: GridDims::new(10, 8) };
        items.set_grids(extended);
        assert_eq!((items.bag_grid(), items.cube_grid(), items.revision()), (extended.backpack, [10, 8], before + 1));
        items.set_bag_size([1, 3]);
        assert_eq!(items.bag_grid(), GridDims::new(1, 3));
    }
}
/// Body locations of the inventory panel (`bodylocs.txt` rows; also the wire `BODYLOC_*` values).
pub const PANEL_BODY_LOCS: std::ops::RangeInclusive<u8> = 1..=10;
/// Belt body location in `bodylocs.txt` and on the wire.
pub const BELT_BODY_LOC: u8 = 8;
const UNIT_PLAYER: u8 = 0;
const UNIT_ITEM: u8 = 4;
/// How many flagged own removals [`LiveItems`] remembers for a belt spill's `DropToGround`.
const SPILL_MEMORY: usize = 64;

/// How long a sent 0x50 Drop Gold waits for its ground pile. HOST POLICY, the same window as the
/// Auto-Gold own-drop correlation (`crate::ground_pick::OWN_GOLD_DROP_WINDOW_MS`).
pub const OWN_GOLD_DROP_WINDOW: std::time::Duration =
    std::time::Duration::from_millis(crate::ground_pick::OWN_GOLD_DROP_WINDOW_MS);

/// `D2R_OWN_GOLD_DROP_ARC=0` keeps the own gold drop at rest, as before.
fn own_gold_drop_arc_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_OWN_GOLD_DROP_ARC").is_none_or(|v| v != "0"))
}
/// Owner chains longer than this (socket in socket) are not followed.
const MAX_PARENT_DEPTH: usize = 4;
/// Base code the reader assigns to every ear.
const EAR_CODE: &str = "ear";

/// Where an item is, as its last packet stated.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Bag { x: u8, y: u8 },
    /// Wire body location 1..=12 (11 and 12 are the weapon-switch hands).
    Equipped(u8),
    /// Belt slot (the grid x of a belt item).
    Belt(u8),
    Cube { x: u8, y: u8 },
    Stash { x: u8, y: u8 },
    Trade { x: u8, y: u8 },
    /// An extra personal page: wire page ids 5 and 6 (store page fields 6 and 7), stored with grid cells.
    Extra { page: u8, x: u8, y: u8 },
    /// The partner's offer uses page field 2 (`InvPage::TradeOffer`) in 0x9C PutInContainer.
    /// Our offer uses page field 3 (`Trade`). See `crate::wire::trade_items`.
    TradeOffer { x: u8, y: u8 },
    Shop { x: u8, y: u8 },
    Cursor,
    Ground { x: u16, y: u16 },
    Socket { parent: u32 },
    /// A stored item without a page, or a mode or body location outside the 1.14d enumeration.
    Unplaced,
}

/// Who holds an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Holder {
    /// A 0x9C stored, belt or cursor item: the receiving client's own player.
    Own,
    /// A 0x9D owner unit other than an item.
    Unit { unit_type: u8, unit_id: u32 },
    /// A socketed child: held by whoever holds this parent item.
    Parent(u32),
    /// On the ground.
    World,
    /// In a vendor's store.
    Vendor,
    /// 0x9D with no owner unit (type 6, id -1).
    Unknown,
}

/// One item as the packets describe it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LiveItem {
    pub id: u32,
    /// Grows each time this id is reused for a different item.
    pub spawn: u32,
    /// Base code from the wire (`None` until a packet carried it).
    pub code: Option<ItemCode>,
    /// Ear owner name bytes (ears only).
    pub ear_name: Option<Vec<u8>>,
    /// Ear owner class id and level (ears only), kept like `ear_name`.
    pub ear_owner: Option<HoverEarOwner>,
    /// Last item flags, with a confirmed local armor break or repair applied.
    pub flags: Option<ItemFlags>,
    pub quality: Option<ItemQuality>,
    pub inv_gfx: Option<u8>,
    /// This instance's uniqueitems / setitems record (`*ID`, the record index) for unique and set quality;
    /// `NotSent` when unidentified, `NotDecoded` when the packet stopped before it or for other qualities.
    pub quality_row: WireRow,
    /// The quality data's name ids (magic affixes, rare names, low / superior file index; `NotSent` when not
    /// identified), kept like `quality_row`; `Normal` for a compact item.
    pub names: WireNames,
    /// runes.txt string id of the runeword (flag `RUNEWORD`), once a packet was decoded past it.
    pub runeword: Option<u16>,
    /// Personalized name bytes (flag `PERSONALIZED`), once a packet was decoded past it.
    pub personal_name: Option<Vec<u8>>,
    /// The fields after the name, from the last complete packet decoded past its name.
    pub tail: InstanceTail,
    /// Amount decoded for a compact gold item (`ItemBits::compact_gold`):
    /// `Value` once read; `Absent` for another compact item (its base type chain has no `gold`); `NotDecoded` for a
    /// complete item (its gold is `ItemTail::gold`), without the catalog or the itemtypes chain, or when the stream
    /// ended inside the amount.
    pub compact_gold: TailField<u32>,
    /// Compact quest stat 356, in save units. Unknown table layout or packet data stays `NotDecoded`.
    pub compact_quest_difficulty: TailField<i64>,
    pub place: Place,
    pub holder: Holder,
    pub last_action: ItemAction,
    /// Last wire `ItemMode` (e.g. `Dropping` vs `OnGround`),
    /// distinguishing fresh drops from existing ground items streaming into AOI on waypoint travel or walking into range.
    pub last_mode: Option<ItemMode>,
}

/// An item's fields after the name (`d2_items::items::ItemTail`: armor class, durability, quantity, socket
/// count, whether stat lists follow) with the complete header's item level and filled socket count, and its decoded
/// stat lists.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum InstanceTail {
    /// No complete packet decoded past its name yet (or its bitstream did not decode again to the same header).
    #[default]
    NotDecoded,
    /// A compact item: none of these fields is on the wire.
    Compact,
    /// A table fact the decoder needs is missing (why); the fields stay UNRESOLVED.
    Unresolved(String),
    Decoded {
        item_level: u8,
        sockets_filled: u8,
        tail: ItemTail,
        /// `d2_items::item_stats::decode_item_stats` from [`ItemTail::stats_bit`] with the installed
        /// itemstatcost.txt rows, when `tail.stat_lists` is `Present`; empty otherwise. Only complete lists count
        /// ([`ItemStats::list`], [`ItemStats::complete`]).
        stats: ItemStats,
    },
}

/// An item's own decoded stat lists ([`LiveItem::own_stats`]), for the tooltip's modifier lines and the character
/// totals. Whether the item itself applies (equipped, requirements, weapon set, broken, identified) is the reader's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnStats<'a> {
    /// A compact item, or an identified item whose every list is empty: its own lists hold nothing (a known zero).
    Nothing,
    /// Not identified: the server sent no list, so the client (like the original client) holds none of its stats.
    NotSent,
    /// Every list arrived complete and only byte padding follows ([`lists_trusted`]).
    Lists(&'a ItemStats),
    /// Not decoded, stopped inside a list, or a table fact was missing: nothing may be derived.
    Unknown,
}

impl OwnStats<'_> {
    /// The value of (`id`, `param`) in stat list units ([`ItemStat::internal`]) over the lists that are always on the
    /// item (base, runeword): `Some(0)` for a known zero ([`OwnStats::Nothing`], or complete lists without it);
    /// `None` when unknown or not sent.
    pub fn active_total(&self, id: u16, param: u32) -> Option<i64> {
        match self {
            OwnStats::Nothing => Some(0),
            OwnStats::Lists(stats) => {
                Some(Self::active(stats).flat_map(|l| &l.stats).filter(|s| s.id == id && s.param == param).map(ItemStat::internal).sum())
            }
            OwnStats::NotSent | OwnStats::Unknown => None,
        }
    }

    /// Whether a set list (it applies only with its set bonus, not known here) carries stat `id`; `None` when unknown
    /// or not sent.
    pub fn conditional_carries(&self, id: u16) -> Option<bool> {
        match self {
            OwnStats::Nothing => Some(false),
            OwnStats::Lists(stats) => {
                Some(stats.lists.iter().filter(|l| matches!(l.kind, StatListKind::Set(_))).any(|l| l.stats.iter().any(|s| s.id == id)))
            }
            OwnStats::NotSent | OwnStats::Unknown => None,
        }
    }

    /// The base and runeword lists.
    fn active(stats: &ItemStats) -> impl Iterator<Item = &d2_items::item_stats::StatList> {
        stats.lists.iter().filter(|l| matches!(l.kind, StatListKind::Base | StatListKind::Runeword))
    }
}

impl LiveItem {
    /// The item's own decoded stat lists, as of its last complete packet that decoded past the name ([`OwnStats`]).
    pub fn own_stats(&self) -> OwnStats<'_> {
        self.tail.own_stats()
    }
}

impl InstanceTail {
    /// [`LiveItem::own_stats`] of a held tail (vigor-shock `resistance_items` reads it through its `Held` view).
    pub fn own_stats(&self) -> OwnStats<'_> {
        match self {
            InstanceTail::Compact => OwnStats::Nothing,
            InstanceTail::Decoded { tail, stats, .. } => match tail.stat_lists {
                StatLists::Empty => OwnStats::Nothing,
                StatLists::NotSent => OwnStats::NotSent,
                StatLists::Present if lists_trusted(stats) => OwnStats::Lists(stats),
                StatLists::Present | StatLists::NotDecoded => OwnStats::Unknown,
            },
            InstanceTail::NotDecoded | InstanceTail::Unresolved(_) => OwnStats::Unknown,
        }
    }
}

/// Decoded stat lists that may be read: every list complete ([`ItemStats::complete`]) and fewer than 8 bits after
/// the last one ([`ItemStats::padding_only`]); more would mean the stream was read out of step.
fn lists_trusted(stats: &ItemStats) -> bool {
    stats.complete() && stats.padding_only() == Some(true)
}

/// Item flags that change what the fields after the name hold; an earlier tail is kept only while they are the
/// same.
const TAIL_FLAGS: u32 = ItemFlags::IDENTIFIED
    | ItemFlags::BROKEN
    | ItemFlags::REPAIRED
    | ItemFlags::SOCKETED
    | ItemFlags::NAMED
    | ItemFlags::EAR
    | ItemFlags::COMPACT_SAVE
    | ItemFlags::ETHEREAL
    | ItemFlags::PERSONALIZED
    | ItemFlags::RUNEWORD;

/// Actions that can change an item's contents (quantity, stats, or unnamed ones): an earlier tail is not kept.
fn changes_contents(action: ItemAction) -> bool {
    matches!(action, ItemAction::AddQuantity | ItemAction::UpdateStats | ItemAction::Unknown14 | ItemAction::Unknown16 | ItemAction::Other(_))
}

/// itemstatcost.txt row 72, `durability`.
/// (Round 46 zero-durability / ethereal / unmet-requirement parity):
/// generalize 0x3E durability-0 -> `ItemFlags::BROKEN` inference to ethereal armor, socketed armor, and all weapons,
/// enable red unusable bag/paperdoll backdrops, retail `panel/duroicon.sprite` HUD warning, ethereal -10 reqs on
/// plain equip_check, and wearing broken items when requirements are met. `D2R_BROKEN_EQUIP=0`: off.
pub fn broken_equip_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_BROKEN_EQUIP").map_or(true, |v| v.trim() != "0"))
}

const STAT_DURABILITY: u16 = 72;
const STAT_MAXDURABILITY_PERCENT: u16 = 75;

/// What a 0x3E did to an item's decoded fields ([`stat_update`]).
#[derive(Debug, PartialEq, Eq)]
enum StatUpdate {
    /// The decoded value already is the new one.
    Same,
    /// The lists carry no entry at this layer and a zero does not create one.
    AbsentZero,
    /// The decoded value was replaced.
    Applied,
    /// The decoded fields disagree with it or cannot hold it: that part is not decoded any more (why).
    Dropped(String),
    /// Nothing decoded to update (why); what the item shows stays unknown.
    Kept(String),
}

/// Writes a 0x3E stat into the decoded fields ([`LiveItems::apply_stat`]):
/// - quantity: a decoded quantity takes the value; a value above the 16-bit field drops it;
/// - durability: a decoded current durability takes the value (the stat list value, the same unit as the wire's
///   current durability); a maximum of 0 has no current value on the wire, so 0 is the same and anything else drops
///   the durability;
/// - any other stat: the one entry with that id and param (= the 0x3E layer) in trusted complete stat lists takes
///   the value in save units (`value >> ValShift`, exact only); a value of 0 for a stat the lists do not carry is the
///   same (the writer drops zero values); otherwise the item's own stat lists become unknown.
fn stat_update(tail: &mut InstanceTail, stat: &cmd::ItemStat) -> StatUpdate {
    let v = stat.value;
    let decoded = match tail {
        InstanceTail::Decoded { tail, stats, .. } => Some((tail, stats)),
        _ => None,
    };
    match stat.stat {
        cmd::STAT_QUANTITY => {
            let Some(old) = decoded.as_ref().and_then(|(t, _)| t.quantity.value()) else {
                return StatUpdate::Kept(format!("0x3E quantity {v} for an item without a decoded quantity"));
            };
            let (tail, _) = decoded.expect("quantity read above");
            match u16::try_from(v) {
                Ok(n) if n == old => StatUpdate::Same,
                Ok(n) => {
                    tail.quantity = TailField::Value(n);
                    StatUpdate::Applied
                }
                Err(_) => {
                    tail.quantity = TailField::NotDecoded;
                    StatUpdate::Dropped(format!("0x3E quantity {v} does not fit the wire field; quantity not decoded"))
                }
            }
        }
        STAT_DURABILITY => {
            if stat.layer != 0 {
                return StatUpdate::Kept(format!("0x3E durability at layer {}; expected layer 0", stat.layer));
            }
            let Some((tail, _)) = decoded else {
                return StatUpdate::Kept(format!("0x3E durability {v} for an item without a decoded durability"));
            };
            let n = i64::from(v);
            match tail.durability {
                TailField::Value(WireDurability { current: Some(old), .. }) if old == n => StatUpdate::Same,
                TailField::Value(WireDurability { max, current: Some(_) }) => {
                    tail.durability = TailField::Value(WireDurability { max, current: Some(n) });
                    StatUpdate::Applied
                }
                TailField::Value(WireDurability { current: None, .. }) if n == 0 => StatUpdate::Same,
                TailField::Value(WireDurability { current: None, .. }) => {
                    tail.durability = TailField::NotDecoded;
                    StatUpdate::Dropped(format!("0x3E durability {v} for an item with maximum durability 0; durability not decoded"))
                }
                TailField::NotDecoded | TailField::Absent => StatUpdate::Kept(format!("0x3E durability {v} for an item without a decoded durability")),
            }
        }
        id => {
            let layer = stat.layer;
            let Some((tail, stats)) = decoded else {
                return StatUpdate::Kept(format!("0x3E stat {id} layer {layer} = {v} for an item without decoded stat lists"));
            };
            match tail.stat_lists {
                StatLists::NotSent => return StatUpdate::Kept(format!("0x3E stat {id} layer {layer} = {v} for an item without sent stat lists")),
                StatLists::NotDecoded => return StatUpdate::Kept(format!("0x3E stat {id} layer {layer} = {v} for an item without decoded stat lists")),
                StatLists::Present if !lists_trusted(stats) => {
                    return StatUpdate::Kept(format!("0x3E stat {id} layer {layer} = {v} for an item without decoded stat lists"));
                }
                StatLists::Present | StatLists::Empty => {}
            }
            let param = u32::from(layer);
            let hits: Vec<(usize, usize)> = stats
                .lists
                .iter()
                .enumerate()
                .flat_map(|(i, l)| l.stats.iter().enumerate().filter(|(_, s)| s.id == id && s.param == param).map(move |(j, _)| (i, j)))
                .collect();
            let value = i64::from(v);
            match hits.as_slice() {
                [] if value == 0 => return StatUpdate::AbsentZero,
                &[(i, j)] => {
                    let s = &mut stats.lists[i].stats[j];
                    let shift = u32::from(s.val_shift);
                    if shift < 32 && value & ((1i64 << shift) - 1) == 0 {
                        let n = value >> shift;
                        if s.value == n {
                            return StatUpdate::Same;
                        }
                        s.value = n;
                        return StatUpdate::Applied;
                    }
                }
                _ => {}
            }
            tail.stat_lists = StatLists::NotDecoded;
            *stats = ItemStats::default();
            StatUpdate::Dropped(format!("0x3E stat {id} layer {layer} = {v} is not one entry of the decoded stat lists; the item's own stats are unknown"))
        }
    }
}

/// The selected writer's itemstatcost.txt facts, built once per registry.
struct StatTables {
    defs: Arc<StatDefs>,
    /// The classic writer's columns.
    server: bool,
    /// Use the writer's columns for the fields preceding the stat lists too.
    writer_widths: bool,
    /// Both the installed rule and the selected writer support the same durability operands.
    durability_percent: bool,
    /// `ItemCatalog::stats_with_op_target` of each [`TotalStat`], in its order.
    ops: [Option<Vec<u16>>; 3],
}

impl StatTables {
    /// Missing writer data refuses item stats. Only classic overlays columns onto catalog rows.
    fn new(catalog: &ItemCatalog, server: &crate::server_stats::ServerColumns) -> Option<Self> {
        use crate::server_stats::ServerColumns as S;
        let installed = || StatDefs::new(catalog.stat_defs().iter().map(|r| {
            let def =
                StatDef { name: r.name.clone(), save_bits: r.save_bits, save_add: r.save_add, param_bits: r.param_bits, val_shift: r.val_shift };
            (r.id, def)
        }));
        let (defs, writer_widths, supports_percent) = match server {
            S::Installed => {
                // The tables' own ids select the extended width; an extended data profile selects it too.
                let data = crate::native_profile::data_profile();
                (Arc::new(if data.is_extended() { installed().with_profile(data) } else { installed() }), false, true)
            }
            S::D2r { items, durability_percent, .. } => (Arc::clone(items), true, *durability_percent),
            S::Classic { items, durability_percent, .. } => (Arc::new(installed().with_server_columns(items)), true, *durability_percent),
            S::Missing(_) => return None,
        };
        let durability_percent = catalog.durability_percent && supports_percent;
        Some(StatTables {
            defs,
            server: matches!(server, S::Classic { .. }),
            writer_widths,
            ops: TotalStat::ALL.map(|s| catalog.stats_with_op_target(s.id_name().1)),
            durability_percent,
        })
    }
}

/// A stat whose item total a tooltip maximum needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TotalStat {
    MaxDurability,
    Indestructible,
    ExtraStack,
}

impl TotalStat {
    const ALL: [TotalStat; 3] = [TotalStat::MaxDurability, TotalStat::Indestructible, TotalStat::ExtraStack];

    /// Compiled stat id and name (the installed id comment can be wrong).
    fn id_name(self) -> (u16, &'static str) {
        match self {
            TotalStat::MaxDurability => (STAT_MAXDURABILITY, "maxdurability"),
            TotalStat::Indestructible => (STAT_ITEM_INDESCTRUCTIBLE, "item_indesctructible"),
            TotalStat::ExtraStack => (STAT_ITEM_EXTRA_STACK, "item_extra_stack"),
        }
    }
}

/// What happened to an item, for sounds and effects. The audio side picks the installed sound (items tables
/// `dropsound` / `usesound`); this reducer names none.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TransitionKind {
    /// A new item was put on the ground (`AddToGround`, the drop flip).
    Appeared,
    /// An existing ground item came into view (`OnGround`, silent).
    Seen,
    PickedUp,
    Dropped,
    Stored,
    Equipped,
    Unequipped,
    ToBelt,
    ToCursor,
    Socketed,
    /// Moved between two places of another kind (shop, trade, unplaced).
    Moved,
    Removed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ItemTransition {
    pub id: u32,
    pub spawn: u32,
    pub code: Option<ItemCode>,
    pub action: Option<ItemAction>,
    pub from: Option<Place>,
    pub to: Option<Place>,
    /// The character holds the item (after the change; before it for a removal).
    pub local: bool,
    pub kind: TransitionKind,
}

/// Why a panel move has no plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MoveRejected {
    UnknownItem,
    NotTheCharacters,
    /// The published place differs from the request's `from` (the panel acted on an old snapshot).
    Stale,
    /// The server cursor holds this item; it must be placed first.
    CursorBusy(u32),
    SameLocation,
    /// No catalog size for the item (or for the item it would displace).
    UnknownSize,
    OutOfBag,
    Overlaps(u32),
    NoSuchSlot(u8),
}

/// Why a right-click use has no command.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UseRejected {
    UnknownItem,
    NotTheCharacters,
    /// Only bag items are used from the panel (belt use is a separate command).
    NotInBag,
    /// The installed table row says `useable` 0.
    NotUseable,
    /// No catalog, no row for the code, an absent `useable` column or an unreadable cell.
    UseableUnknown,
}

/// After a socketed parent's 0x9C or 0x9D update, expect one 0x9D `ItemInSocket` per filler with
/// the parent as owner. Quantity updates skip this refresh. At the next unrelated item event, drop
/// any previous fillers that did not return, even if they had no separate removal.
#[derive(Clone, Debug, PartialEq, Eq)]
struct SocketRefresh {
    parent: u32,
    /// Fillers known before the parent packet and not sent again yet.
    waiting: BTreeSet<u32>,
}

// Retain only recent, fully attributed stored removals. Eviction restores ordinary
// server authority. The wire has no spawn number or reliable age for a receipt.
const BAG_REMOVAL_LIMIT: usize = 64;

struct BagRemoval {
    id: u32,
    spawn: u32,
    cell: [u8; 2],
    code: ItemCode,
}

impl BagRemoval {
    // The source is from the receipt, not the item's current page. Visiting
    // this bag cell again retires its history when the placement is applied.
    fn prior_source(recent: &[Self], item: &LiveItem, cell: [u8; 2], code: &ItemCode) -> bool {
        recent.iter().any(|old| old.id == item.id && old.spawn.checked_add(1) == Some(item.spawn)
            && old.cell == cell && &old.code == code)
    }

    // Called only on a local bag consumption receipt in stored mode. Short receipts
    // retain their existing semantics. Only two decoded bases can conflict.
    fn accept(recent: &mut Vec<Self>, item: &LiveItem, packet: &ItemPacket) -> bool {
        let (Some(current), Some(ItemBase::Code(wire))) = (&item.code, &packet.item.base) else { return true };
        let Some(code) = ItemCode::from_wire(&wire.0) else { return true };
        if &code != current {
            return false;
        }
        let Some(ItemLocation::Stored { x, y, page: Some(InvPage::Inventory), .. }) = packet.item.location else {
            return true;
        };
        let id = item.id;
        // A different cell alone can be an ordinary move. Reject only a known
        // prior removal whose source this spawn has never been observed using.
        if item.place != (Place::Bag { x, y })
            && Self::prior_source(recent, item, [x, y], &code)
        {
            return false;
        }
        // Remember the serialized source even when the item moved before removal.
        recent.retain(|old| old.id != id);
        if recent.len() >= BAG_REMOVAL_LIMIT {
            recent.remove(0);
        }
        recent.push(Self { id, spawn: item.spawn, cell: [x, y], code });
        true
    }
}

pub struct LiveItems {
    catalog: Option<Arc<ItemCatalog>>,
    /// From the catalog; `None` without one.
    stat_tables: Option<StatTables>,
    player_id: Option<u32>,
    inventory_loaded: bool,
    set_membership_tables: Option<Arc<crate::set_membership::SetTables>>,
    bag: [u8; 2],
    cube: [u8; 2],
    items: HashMap<u32, LiveItem>,
    /// Complete headers whose name or table-dependent tail could not be decoded.
    /// Decoded tails (including native shared storage) carry their own level.
    header_levels: HashMap<u32, (u32, u8)>,
    /// The spawn and the prefix and suffix slots of rare and crafted items, from the last quality data.
    affix_slots: HashMap<u32, (u32, [(Option<u16>, Option<u16>); 3])>,
    /// Display-only 0x7D receipts keyed by item ID, with the receiving spawn.
    tooltip_broken: HashMap<u32, (u32, bool)>,
    /// Socket index from the wire column. Placement assigns x in insertion order, starting at zero, with y = 0.
    socket_index: HashMap<u32, u8>,
    /// The parent whose filler list the server is sending again right now ([`SocketRefresh`]).
    socket_refresh: Option<SocketRefresh>,
    /// Absolute item stat receipts exclude the same socket-derived keys until the next own-list snapshot.
    absolute_item_stats: HashMap<u32, BTreeSet<(u16, u32)>>,
    spawns: HashMap<u32, u32>,
    transitions: Vec<ItemTransition>,
    notes: Vec<String>,
    noted: BTreeSet<String>,
    revision: u64,
    /// automap: each ground item's arrival revision ([`LiveItems::ground_arrival`]), by id.
    ground_arrivals: HashMap<u32, u64>,
    /// Ground items whose last arrival was a held item (cursor, bag, belt,
    /// body) put down with `DropToGround` ([`LiveItems::held_drop`]).
    held_drops: HashMap<u32, HeldDrop>,
    /// Recently removed bag or belt items, newest last, up to [`SPILL_MEMORY`]. A spill sends
    /// 0x9C RemoveFromBelt, then `DropToGround` for each item without bag space.
    spilled: Vec<u32>,
    bag_removals: Vec<BagRemoval>,
    /// The hero's own 0x50 Drop Gold amounts not yet matched to a ground pile,
    /// with their send time ([`LiveItems::note_own_gold_drop`]).
    own_gold_drops: Vec<(u32, std::time::Instant)>,
    /// automap: the last arrival revision given; never reset, so a value never repeats in a session.
    arrival_seq: u64,
    /// When each item entered a hand (right or left arm) of its holder, from the same counter as
    /// `arrival_seq`; [`LiveItems::hand_arrival`].
    hand_arrivals: HashMap<u32, u64>,
    /// Last wire `component` byte for items currently in a hand (right or left arm).
    hand_components: HashMap<u32, u8>,
    /// When each item entered any equipped body location (1..=10), from `arrival_seq`; [`LiveItems::equip_arrival`].
    equip_arrivals: HashMap<u32, u64>,
    view: Option<(u64, Arc<InventoryView>)>,
    belt_view: Option<(u64, Arc<BeltView>)>,
    other_weapons: Option<(u64, Arc<Vec<ItemView>>)>,
    ignored: u64,
}

/// Exclude `Place::Equipped` items whose last server action was
/// `Unequip` / `AutoUnequip` from `panel_location`, matching `movement::others::worn_of` so the Equipment UI
/// clears immediately on death and re-populates on corpse pickup (`D2R_CORPSE_UNEQUIP_PANEL=0` disables).
/// Allow right-clicking the Horadric Cube (`box`) directly inside Stash to open it
/// via C2S `0x20` (`UseStoredItem`, `pSpell` 7).
/// Kill-switch: `D2R_STASH_CUBE_OPEN=0` disables and restricts `plan_use` to bag-only.
pub fn stash_cube_open() -> bool {
    !matches!(
        std::env::var("D2R_STASH_CUBE_OPEN").ok().as_deref().map(str::trim),
        Some("0" | "false" | "FALSE" | "off" | "OFF")
    )
}

pub(crate) fn corpse_unequip_panel_on() -> bool {
    std::env::var("D2R_CORPSE_UNEQUIP_PANEL").map_or(true, |v| v.trim() != "0")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeldDrop {
    Ordinary,
    Refusal,
}

impl LiveItems {
    pub fn new(catalog: Option<Arc<ItemCatalog>>) -> Self {
        Self::with_server_columns(catalog, crate::server_stats::ServerColumns::from_env())
    }

    /// [`Self::new`] with the given server save columns (`server_stats`).
    pub fn with_server_columns(catalog: Option<Arc<ItemCatalog>>, server: &crate::server_stats::ServerColumns) -> Self {
        let mut items = Self::new_inner(catalog, server);
        if let crate::server_stats::ServerColumns::Missing(why) = server {
            items.note(format!("item stats refused: {why}"));
        }
        items
    }

    fn new_inner(catalog: Option<Arc<ItemCatalog>>, server: &crate::server_stats::ServerColumns) -> Self {
        Self {
            stat_tables: catalog.as_deref().and_then(|c| StatTables::new(c, server)),
            catalog,
            player_id: None,
            inventory_loaded: false,
            set_membership_tables: None,
            bag: BAG,
            cube: GridDims::CUBE.cells(),
            items: HashMap::new(),
            header_levels: HashMap::new(),
            affix_slots: HashMap::new(),
            tooltip_broken: HashMap::new(),
            socket_index: HashMap::new(),
            socket_refresh: None,
            absolute_item_stats: HashMap::new(),
            spawns: HashMap::new(),
            transitions: Vec::new(),
            notes: Vec::new(),
            noted: BTreeSet::new(),
            revision: 0,
            ground_arrivals: HashMap::new(),
            held_drops: HashMap::new(),
            spilled: Vec::new(),
            bag_removals: Vec::new(),
            own_gold_drops: Vec::new(),
            arrival_seq: 0,
            hand_arrivals: HashMap::new(),
            hand_components: HashMap::new(),
            equip_arrivals: HashMap::new(),
            view: None,
            belt_view: None,
            other_weapons: None,
            ignored: 0,
        }
    }

    pub fn with_set_membership_tables(mut self, tables: Option<Arc<crate::set_membership::SetTables>>) -> Self {
        self.set_membership_tables = tables;
        self.view = None;
        self
    }

    pub fn inventory_load_confirmed(&self) -> bool {
        self.inventory_loaded
    }

    pub fn confirm_inventory_loaded(&mut self) {
        if !self.inventory_loaded {
            self.inventory_loaded = true;
            if self.set_membership_tables.is_some() {
                self.revision += 1;
            }
        }
    }

    pub(crate) fn inventory_loaded(&self) -> bool {
        self.player_id.is_some() && self.inventory_loaded
    }

    pub fn set_player(&mut self, id: u32) {
        if self.player_id != Some(id) {
            if self.player_id.is_some() {
                self.inventory_loaded = false;
            }
            self.tooltip_broken.clear();
            self.player_id = Some(id);
            self.bag_removals.clear();
            self.revision += 1;
        }
    }

    /// Drop the prior local inventory when the server replaces this hero.
    pub(crate) fn retire_local_inventory(&mut self) {
        self.bag_removals.clear();
        let roots: Vec<_> = self.items.values()
            .filter(|item| !matches!(item.holder, Holder::Parent(_)) && self.is_local(item))
            .map(|item| item.id)
            .collect();
        for id in roots {
            self.remove_unit(id);
        }
        if self.inventory_loaded {
            self.inventory_loaded = false;
            self.revision += 1;
        }
    }

    /// The item's installed `useable` flag (`ItemEntry::useable`): `None` when the code, the catalog, the row or the
    /// row value is unknown.
    pub fn usable(&self, id: u32) -> Option<bool> {
        self.entry(self.items.get(&id)?)?.useable
    }

    /// Checks a right-click use of a bag item (or Horadric Cube in stash) and returns the command (0x20 with the
    /// player's position, which the server checks within 50). Nothing is sent here.
    pub fn plan_use(&self, id: u32, player_x: u32, player_y: u32) -> Result<ItemCommand, UseRejected> {
        let item = self.items.get(&id).ok_or(UseRejected::UnknownItem)?;
        if !self.is_local(item) {
            return Err(UseRejected::NotTheCharacters);
        }
        let in_bag = matches!(self.panel_location(item), Some(Location::Bag { .. }));
        let cube_in_stash = stash_cube_open()
            && matches!(item.place, Place::Stash { .. })
            && item.code.as_ref().is_some_and(|c| c.as_str() == "box");
        if !in_bag && !cube_in_stash {
            return Err(UseRejected::NotInBag);
        }
        match self.usable(id) {
            Some(true) => Ok(ItemCommand::UseStoredItem { item: ItemGuid(id), x: player_x, y: player_y }),
            Some(false) => Err(UseRejected::NotUseable),
            None => Err(UseRejected::UseableUnknown),
        }
    }

    pub fn set_bag_size(&mut self, size: [u8; 2]) {
        if self.bag != size {
            self.bag = size;
            self.revision += 1;
        }
    }

    /// The server's backpack and cube grids (`inventory.txt`); the vanilla 10 x 4 and 3 x 4 until set.
    pub fn set_grids(&mut self, grids: InventoryGrids) {
        let (bag, cube) = (grids.backpack.cells(), grids.cube.cells());
        if (self.bag, self.cube) != (bag, cube) {
            (self.bag, self.cube) = (bag, cube);
            self.revision += 1;
        }
    }

    pub fn bag_grid(&self) -> GridDims {
        self.bag.into()
    }

    pub fn cube_grid(&self) -> [u8; 2] {
        self.cube
    }

    /// Changes whenever the items or the view inputs changed.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// automap: the ground arrival revision of item `id` (`ground_pick::GroundItemView::arrival`), `None` while it
    /// is not on the ground. A session-wide increasing number, given when a packet puts the item on the ground: it
    /// enters the ground (a new instance, from the cursor or from anywhere else), moves to another subtile, or gets a
    /// fresh-drop action (`AddToGround` / `DropToGround`) at its place. An `OnGround` resend at the same place, a 0x3E,
    /// another item's packet or reading the state again keeps it. So a pick-up and re-drop on the same subtile, which
    /// leaves every other field as it was, still gives a new value.
    pub fn ground_arrival(&self, id: u32) -> Option<u64> {
        self.ground_arrivals.get(&id).copied()
    }

    /// A player drop moves a previously held item (cursor, bag, belt or body) to `DropToGround`.
    /// It can arrive in `ItemMode::OnGround` and still needs a drop clip. Newly visible items stay at rest.
    pub fn held_drop(&self, id: u32) -> bool {
        self.held_drops.contains_key(&id)
    }

    /// Session sequence number for the item's arrival in its current hand, or `None` outside the hands.
    /// The first weapon equipped in packet order stays primary until removal, when the other takes over.
    pub fn hand_arrival(&self, id: u32) -> Option<u64> {
        self.hand_arrivals.get(&id).copied()
    }

    pub fn hand_component(&self, id: u32) -> Option<u8> {
        self.hand_components.get(&id).copied()
    }

    /// Session sequence number for the item's arrival in its current body location (1..=10), or `None` when not worn.
    pub fn equip_arrival(&self, id: u32) -> Option<u64> {
        self.equip_arrivals.get(&id).copied()
    }

    /// The retail refusal of a ground pickup with no bag room. The item
    /// plays its drop clip again where it lies (a new ground arrival marked as a held drop, so
    /// [`crate::ground_pick::GroundItemView::fresh_drop`] replays the fall and its label waits for the landing).
    /// Returns false when the item is not on the ground.
    /// The hero sent 0x50 Drop Gold for `amount`. A gold pile is never on the
    /// cursor, so the held-drop rule above cannot see it. The first new gold pile that arrives with `DropToGround`
    /// and this amount within [`OWN_GOLD_DROP_WINDOW`] is marked as a held drop: it plays the installed drop
    /// clip ([`crate::ground_pick::GroundItemView::fresh_drop`]) and the gold drop sound (`item_sounds`), like an
    /// item dropped from the cursor. A 0x50 response can be a new 0x9C `DropToGround` pile in
    /// `ItemMode::OnGround`. Another player's drop can look identical to a repeat reveal, so leave
    /// it at rest until that ambiguity can be resolved.
    /// `D2R_OWN_GOLD_DROP_ARC=0` turns this off.
    pub fn note_own_gold_drop(&mut self, amount: u32) {
        self.note_own_gold_drop_at(amount, std::time::Instant::now());
    }

    pub(crate) fn note_own_gold_drop_at(&mut self, amount: u32, sent: std::time::Instant) {
        if !own_gold_drop_arc_on() || amount == 0 {
            return;
        }
        self.own_gold_drops.retain(|(_, t)| t.elapsed() <= OWN_GOLD_DROP_WINDOW);
        self.own_gold_drops.push((amount, sent));
        if self.own_gold_drops.len() > 8 {
            self.own_gold_drops.remove(0);
        }
    }

    /// Whether a new `DropToGround` gold pile of `amount` (None: not decoded) answers a pending own
    /// 0x50; the matched drop is consumed.
    fn take_own_gold_drop(&mut self, amount: Option<u32>) -> bool {
        self.own_gold_drops.retain(|(_, t)| t.elapsed() <= OWN_GOLD_DROP_WINDOW);
        let hit = self.own_gold_drops.iter().position(|(a, _)| amount.is_none_or(|g| g == *a));
        hit.map(|i| self.own_gold_drops.remove(i)).is_some()
    }

    pub(crate) fn refusal_replay(&self, id: u32) -> bool {
        matches!(self.held_drops.get(&id), Some(HeldDrop::Refusal))
    }

    pub fn replay_drop(&mut self, id: u32) -> bool {
        if !self.items.get(&id).is_some_and(|i| matches!(i.place, Place::Ground { .. })) {
            return false;
        }
        self.arrival_seq += 1;
        self.ground_arrivals.insert(id, self.arrival_seq);
        self.held_drops.insert(id, HeldDrop::Refusal);
        self.revision += 1;
        true
    }

    pub fn get(&self, id: u32) -> Option<&LiveItem> {
        self.items.get(&id)
    }

    pub fn items(&self) -> impl Iterator<Item = &LiveItem> {
        self.items.values()
    }

    #[cfg(test)]
    pub(crate) fn insert_for_test(&mut self, item: LiveItem) {
        // In insertion order, like a packet.
        if let Place::Equipped(loc @ 1..=10) = item.place {
            self.arrival_seq += 1;
            self.equip_arrivals.insert(item.id, self.arrival_seq);
            if matches!(loc, 4 | 5) {
                self.hand_arrivals.insert(item.id, self.arrival_seq);
            } else {
                self.hand_arrivals.remove(&item.id);
                self.hand_components.remove(&item.id);
            }
        } else {
            self.equip_arrivals.remove(&item.id);
            self.hand_arrivals.remove(&item.id);
            self.hand_components.remove(&item.id);
        }
        self.items.insert(item.id, item);
        self.revision += 1;
    }

    /// The live items in the sockets of item `id` (holder `Holder::Parent(id)`), by socket number (fillers whose
    /// socket is not known last), then id. A socketed child's own lists are its [`LiveItem::own_stats`]; gem and rune
    /// modifiers come from `gems.txt` by the parent's type, which this reducer does not evaluate.
    pub fn socketed(&self, id: u32) -> Vec<&LiveItem> {
        let mut out: Vec<&LiveItem> = self.items.values().filter(|i| i.holder == Holder::Parent(id)).collect();
        out.sort_unstable_by_key(|i| (self.socket_index.get(&i.id).copied().unwrap_or(u8::MAX), i.id));
        out
    }

    /// Whether a socket list is waiting for new child receipts from its parent's refresh.
    pub(crate) fn socket_children_current(&self, parent: u32) -> bool {
        !self.socket_refresh.as_ref().is_some_and(|r| r.parent == parent && !r.waiting.is_empty())
    }

    pub(crate) fn filled_runeword_runes(&self, parent: u32, count: u8) -> Option<Vec<&LiveItem>> {
        if count == 0 || !self.socket_children_current(parent) {
            return None;
        }
        let runes = self.socketed(parent);
        (runes.len() == usize::from(count) && (0..count).zip(&runes).all(|(index, item)| {
            item.place == (Place::Socket { parent })
                && self.socket_index.get(&item.id) == Some(&index)
                && self.entry(item).is_some_and(|row| row.is_type("rune"))
                && matches!(item.tail, InstanceTail::Compact)
                && item.flags.is_some_and(|flags| flags.compact() && flags.identified())
        })).then_some(runes)
    }

    /// The character's cursor item.
    pub fn cursor(&self) -> Option<&LiveItem> {
        self.items.values().find(|i| i.place == Place::Cursor && self.is_local(i))
    }

    /// The character's belt items by slot.
    pub fn belt(&self) -> Vec<(u8, &LiveItem)> {
        let mut out: Vec<_> = self
            .items
            .values()
            .filter_map(|i| match i.place {
                Place::Belt(slot) if self.is_local(i) => Some((slot, i)),
                _ => None,
            })
            .collect();
        out.sort_by_key(|(slot, i)| (*slot, i.id));
        out
    }

    /// Returns true when the player owns at least one matching tome (`"tbk"` / `"ibk"`) in
    /// Inventory Bag and every owned matching tome has confirmed quantity >= 20 (already full).
    pub fn all_own_bag_tomes_full(&self, tome_code: &str) -> bool {
        let mut found = false;
        for item in self.items.values() {
            if !self.is_local(item) || !matches!(item.place, Place::Bag { .. }) {
                continue;
            }
            if item.code.as_ref().is_some_and(|c| c.as_str().eq_ignore_ascii_case(tome_code)) {
                found = true;
                let qty = match &item.tail {
                    InstanceTail::Decoded { tail, .. } => tail.quantity.value(),
                    _ => None,
                };
                if !qty.is_some_and(|q| q >= 20) {
                    return false;
                }
            }
        }
        found
    }

    /// Returns true when the player's confirmed belt slot capacity is known and every belt slot
    /// `0..capacity` is already occupied (so `Shift+RMB` buy-to-fill Belt has no room to place any potion).
    pub fn belt_slots_full(&self) -> bool {
        let equipped = self
            .items
            .values()
            .filter(|i| i.place == Place::Equipped(BELT_BODY_LOC) && self.is_local(i))
            .min_by_key(|i| i.id)
            .and_then(|i| i.code.as_ref())
            .map(|c| c.as_str());
        let capacity: u8 = match equipped {
            None => 4,
            Some(c) if c.eq_ignore_ascii_case("lbl") || c.eq_ignore_ascii_case("vbl") => 8,
            Some(c) if c.eq_ignore_ascii_case("mbl") || c.eq_ignore_ascii_case("tbl") => 12,
            Some(c)
                if matches!(
                    c.to_ascii_lowercase().as_str(),
                    "hbl" | "zlb" | "zvb" | "zmb" | "ztb" | "zhb" | "ulc" | "uvc" | "umc" | "utc" | "uhc"
                ) =>
            {
                16
            }
            Some(_) => return false,
        };
        let mut occupied = [false; 16];
        for (slot, _) in self.belt() {
            if (slot as usize) < occupied.len() {
                occupied[slot as usize] = true;
            }
        }
        (0..usize::from(capacity)).all(|idx| occupied[idx])
    }

    /// Packets for ids that could not be applied (a socketed child without a parent field, ...).
    pub fn ignored(&self) -> u64 {
        self.ignored
    }

    pub fn take_transitions(&mut self) -> Vec<ItemTransition> {
        std::mem::take(&mut self.transitions)
    }

    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }

    /// A removal can serialize the old inventory page in cursor mode. Check this
    /// before forwarding the packet as a lift to the legacy inventory guard.
    /// After apply, only a missing item is eligible for on_item_removed.
    pub(crate) fn is_local_bag_cursor_removal(&self, packet: &ItemPacket) -> bool {
        Self::is_bag_cursor_removal(packet)
            && packet.owner.is_some_and(|o| o.unit_type == UNIT_PLAYER && Some(o.unit_id) == self.player_id)
    }

    fn is_bag_cursor_removal(packet: &ItemPacket) -> bool {
        packet.opcode == d2_items::items::ITEM_OWNED
            && packet.action == ItemAction::RemoveFromContainer
            && packet.item.flags.is_some_and(|f| f.has(ItemFlags::REMOVED_FROM_CONTAINER))
            && packet.item.mode == Some(ItemMode::OnCursor)
            && matches!(packet.item.location, Some(ItemLocation::Stored { page: Some(InvPage::Inventory), .. }))
    }

    /// A depleted body stack is reported in cursor mode before the replacement
    /// arrives. Bit 0x20 has other meanings outside this owned Unequip action.
    pub(crate) fn removed_body_stack(packet: &ItemPacket) -> bool {
        packet.opcode == d2_items::items::ITEM_OWNED
            && packet.action == ItemAction::Unequip
            && packet.item.flags.is_some_and(|flags| flags.has(ItemFlags::REMOVED_FROM_CONTAINER))
            && packet.item.mode == Some(ItemMode::OnCursor)
    }

    /// Applies one decoded 0x9C/0x9D packet.
    pub fn apply(&mut self, packet: &ItemPacket) {
        let id = packet.item_id;
        let flags = packet.item.flags;
        use cmd::{ItemEvent, UseRemoval};
        if Self::removed_body_stack(packet) {
            // A late or incomplete copy cannot remove a new holder of the same id.
            if let Some(owner) = packet.owner
                && owner.unit_type == UNIT_PLAYER && !owner.is_none()
                && let Some(ItemLocation::Stored { body_loc, .. }) = packet.item.location
                && let Some(ItemBase::Code(code)) = &packet.item.base
                && let Some(base) = ItemCode::from_wire(&code.0)
                && let Some(item) = self.items.get(&id)
                && item.place == Place::Equipped(body_loc.raw())
                && item.code.as_ref() == Some(&base)
                && (item.holder == Holder::Unit { unit_type: UNIT_PLAYER, unit_id: owner.unit_id }
                    || (item.holder == Holder::Own && self.player_id == Some(owner.unit_id)))
            {
                self.remove(id);
            }
            return;
        }
        let bag_reply = packet.opcode == d2_items::items::ITEM_OWNED && packet.action == ItemAction::RemoveFromContainer;
        let belt_reply = packet.opcode == d2_items::items::ITEM_WORLD && packet.action == ItemAction::RemoveFromBelt;
        if bag_reply || belt_reply {
            let local = self.items.get(&id).filter(|item| self.is_local(item));
            let source = local.map(|item| item.place);
            let bag_source = bag_reply && matches!(source, Some(Place::Bag { .. }));
            let belt_source = belt_reply && matches!(source, Some(Place::Belt(_)));
            let owner = packet.owner.is_some_and(|owner| owner.unit_type == UNIT_PLAYER && self.player_id == Some(owner.unit_id));
            // Check the serialized source before cube/trade consumption. A late
            // backpack receipt can name a different item now using the same id.
            if Self::is_bag_cursor_removal(packet) {
                let (Some(item), Some(ItemLocation::Stored { x, y, .. })) = (local, packet.item.location) else {
                    return;
                };
                if !owner || item.place != (Place::Bag { x, y }) {
                    return;
                }
                if let (Some(current), Some(ItemBase::Code(wire))) = (&item.code, &packet.item.base) {
                    if ItemCode::from_wire(&wire.0).is_some_and(|sent| &sent != current) {
                        return;
                    }
                }
                self.remove(id);
                return;
            }
            if bag_reply && packet.item.mode == Some(ItemMode::OnCursor) && packet.item.location.is_none()
                && flags.is_some_and(|f| f.has(ItemFlags::REMOVED_FROM_CONTAINER))
            {
                return;
            }
            let other_storage = bag_reply && matches!(source, Some(Place::Cube { .. } | Place::Trade { .. } | Place::TradeOffer { .. }));
            // A stored backpack source can precede a legitimate move to another
            // page. Only a matching removal from the prior lifetime rules it out.
            if other_storage && owner && packet.item.mode == Some(ItemMode::Stored)
                && flags.is_some_and(|f| f.has(ItemFlags::REMOVED_FROM_CONTAINER))
                && let Some(ItemLocation::Stored { x, y, page: Some(InvPage::Inventory), .. }) = packet.item.location
                && let Some(ItemBase::Code(wire)) = &packet.item.base
                && let Some(code) = ItemCode::from_wire(&wire.0)
                && local.is_some_and(|item| BagRemoval::prior_source(&self.bag_removals, item, [x, y], &code))
            {
                return;
            }
            if !other_storage {
                let event = ItemEvent::from_packet(packet);
                match event.use_removal() {
                    UseRemoval::Consumed => {
                        if belt_source || (bag_source && owner) {
                            if bag_source && packet.item.mode == Some(ItemMode::Stored)
                                && let Some(item) = local
                                && !BagRemoval::accept(&mut self.bag_removals, item, packet)
                            {
                                return;
                            }
                            self.remove(id);
                            if self.spilled.len() >= SPILL_MEMORY {
                                self.spilled.remove(0);
                            }
                            self.spilled.push(id);
                        }
                        // The serialized source mode cannot recreate an already-removed item.
                        return;
                    }
                    // A complete, unmarked stored reply can still refresh the item and its owner.
                    UseRemoval::Unresolved if belt_source || (bag_source && event.cell.is_none()) => return,
                    _ => {}
                }
            }
        }
        // The classic cube sends a flagged removal for each consumed input. Use the known local cube
        // location so this action-specific flag does not affect ordinary inventory or cursor updates.
        if packet.opcode == d2_items::items::ITEM_OWNED
            && packet.action == ItemAction::RemoveFromContainer
            && flags.is_some_and(|f| f.has(ItemFlags::REMOVED_FROM_CONTAINER))
            // The trade pages too; live7 removed the traded items with this flag on both sides.
            && self.items.get(&id).is_some_and(|item| {
                self.is_local(item) && matches!(item.place, Place::Cube { .. } | Place::Trade { .. } | Place::TradeOffer { .. })
            })
        {
            self.remove(id);
            return;
        }
        // A filler of the parent sent just before is still in its socket; any other packet ends that list.
        let filler_of = match packet.owner {
            Some(owner) if packet.action == ItemAction::ItemInSocket && owner.unit_type == UNIT_ITEM && !owner.is_none() => Some(owner.unit_id),
            _ => None,
        };
        if !self.socket_refresh.as_ref().is_some_and(|refresh| filler_of == Some(refresh.parent)) {
            self.close_socket_refresh();
        }
        let code = match &packet.item.base {
            Some(ItemBase::Code(code)) => match ItemCode::from_wire(&code.0) {
                Some(code) => Some(code),
                None => {
                    self.note(format!("item {id}: base code bytes {:02x?} are not a table code", code.0));
                    None
                }
            },
            Some(ItemBase::Ear { .. }) => ItemCode::new(EAR_CODE),
            None => None,
        };
        let (ear_name, ear_owner) = match &packet.item.base {
            Some(ItemBase::Ear { class, level, name }) => (Some(name.clone()), Some(HoverEarOwner { class: *class, level: *level })),
            _ => (None, None),
        };
        // An owned 0x9D packet with a unit owner is never vendor stock even when 0x2000 (IN_STORE) is set.
        let owned_unit = packet.owner.is_some_and(|owner| !owner.is_none());
        let trade_grid =
            matches!(packet.item.location, Some(ItemLocation::Stored { page: Some(InvPage::Trade | InvPage::TradeOffer), .. }));
        let personal_grid = match packet.item.location {
            Some(ItemLocation::Stored { page: Some(InvPage::Cube | InvPage::Inventory | InvPage::Stash | InvPage::Belt), .. }) => true,
            Some(ItemLocation::Stored { page: Some(InvPage::Other(page)), .. }) => page == EXTRA_PAGE_IDS[1],
            _ => false,
        };
        // Newly created items carry 0x2000 (ITEMFLAG_NEW / IN_STORE) until save/reload; trade grid
        // placements are never vendor stock even when that bit is set.
        let own_container_put =
            packet.action == ItemAction::PutInContainer && (trade_grid || (cube_output_flag_on() && personal_grid));
        // A newly created item can carry 0x2000 through belt, cursor, grid, equip and stat moves.
        // The ownerless placement replies identify the receiving player's item even with that bit set.
        let carried_move = packet.opcode == d2_items::items::ITEM_WORLD
            && match (packet.action, packet.item.mode) {
                (ItemAction::PutInBelt | ItemAction::SwapInBelt, Some(ItemMode::InBelt)) => {
                    matches!(packet.item.location, Some(ItemLocation::Stored { page: None | Some(InvPage::Belt), .. }))
                }
                (ItemAction::RemoveFromBelt | ItemAction::SwapInBelt, Some(ItemMode::OnCursor)) => {
                    matches!(packet.item.location, Some(ItemLocation::Stored { page: None | Some(InvPage::Belt), .. }))
                }
                (
                    ItemAction::ToCursor
                    | ItemAction::GroundToCursor
                    | ItemAction::RemoveFromContainer
                    | ItemAction::SwapInContainer
                    | ItemAction::Unequip
                    | ItemAction::AutoUnequip
                    | ItemAction::SwapBodyItem
                    | ItemAction::IndirectlySwapBodyItem,
                    Some(ItemMode::OnCursor),
                ) => {
                    matches!(packet.item.location, Some(ItemLocation::Stored { page: None, .. }))
                        || personal_grid
                }
                (ItemAction::SwapInContainer, Some(ItemMode::Stored)) => personal_grid,
                (
                    ItemAction::Equip | ItemAction::SwapBodyItem | ItemAction::IndirectlySwapBodyItem | ItemAction::WeaponSwitch,
                    Some(ItemMode::Equip),
                ) => matches!(
                    packet.item.location,
                    Some(ItemLocation::Stored { body_loc, .. }) if (1..=12).contains(&body_loc.raw())
                ),
                (ItemAction::UpdateStats | ItemAction::AddQuantity, _) => {
                    self.items.get(&id).is_some_and(|i| self.is_local(i))
                }
                _ => false,
            };
        let shop = packet.action == ItemAction::AddToShop
            || packet.action == ItemAction::RemoveFromShop
            || (!owned_unit && !own_container_put && !carried_move && flags.is_some_and(|f| f.has(ItemFlags::IN_STORE)));
        let place = place_of(packet, shop);
        let holder = match packet.owner {
            Some(owner) if owner.is_none() => Holder::Unknown,
            Some(owner) if owner.unit_type == UNIT_ITEM => Holder::Parent(owner.unit_id),
            Some(owner) => Holder::Unit { unit_type: owner.unit_type, unit_id: owner.unit_id },
            None if matches!(place, Some(Place::Ground { .. })) => Holder::World,
            None if shop => Holder::Vendor,
            None => Holder::Own,
        };

        // A different base code for a live id: the old item is gone.
        if let (Some(old), Some(new)) = (self.items.get(&id).and_then(|i| i.code.clone()), code.as_ref())
            && &old != new
        {
            self.remove_unit(id);
        }

        if packet.action == ItemAction::RemoveFromShop {
            self.remove_unit(id);
            return;
        }

        let Some(place) = place.or_else(|| self.items.get(&id).map(|i| i.place)) else {
            // A first packet without a location: nothing to show, nothing invented.
            self.ignored += 1;
            self.note(format!("item {id}: first packet carried no location ({:?})", packet.item.stop));
            return;
        };
        let previous = self.items.get(&id).cloned();
        let spawn = match &previous {
            Some(p) => p.spawn,
            None => {
                let s = self.spawns.entry(id).or_insert(0);
                *s += 1;
                *s
            }
        };
        let complete = packet.item.complete;
        let typed = self.typed_bits(id, &packet.item, code.as_ref());
        let bits = typed.as_ref().unwrap_or(&packet.item);
        let ear_name = ear_name.or_else(|| bits.ear.as_ref().map(|e| e.name.clone()));
        let ear_owner = ear_owner.or_else(|| bits.ear.as_ref().map(|e| HoverEarOwner { class: e.class, level: e.level }));
        let quality = complete.map(|c| c.quality).or(previous.as_ref().and_then(|p| p.quality));
        let quality_row = match bits.quality_data.as_ref().and_then(QualityData::quality_row) {
            Some(QualityRow::Row(row)) => WireRow::Row(row),
            Some(QualityRow::NotSent) => WireRow::NotSent,
            Some(QualityRow::NoRow) => WireRow::NoRow,
            // A short move may retain the row unless its flags hide a native charm or jewel.
            None => match &previous {
                Some(p) if p.quality == quality => sunder::retained_row(p, flags, crate::ruleset::d2r()),
                _ => WireRow::NotDecoded,
            },
        };
        let names = match bits.quality_data.as_ref() {
            Some(data) => wire_names(data, quality),
            None if flags.or(previous.as_ref().and_then(|p| p.flags)).is_some_and(|f| f.compact()) => WireNames::Normal,
            // Not on this packet: the earlier ids hold while the quality is the same.
            None => match &previous {
                Some(p) if p.quality == quality => p.names,
                _ => WireNames::NotDecoded,
            },
        };
        // The runeword and personal name are only known once the decoder got past them (to the table data).
        let past_names = complete.is_some() && bits.stop == Some(ItemStop::Tables);
        let runeword = if past_names { bits.runeword } else { previous.as_ref().and_then(|p| p.runeword) };
        let personal_name =
            if past_names { bits.personal_name.clone() } else { previous.as_ref().and_then(|p| p.personal_name.clone()) };
        // The fields after the name: from a complete packet decoded past its name. A complete packet that did not
        // decode that far may describe a changed item: nothing older is kept. A packet without the complete header
        // keeps the earlier value only for a move (same content flags, no content action); never stale stats.
        let compact = flags.or(previous.as_ref().and_then(|p| p.flags)).is_some_and(|f| f.compact());
        let retain_tail = previous.as_ref().is_some_and(|p| {
            !changes_contents(packet.action)
                && flags.is_none_or(|f| p.flags.is_some_and(|old| old.0 & TAIL_FLAGS == f.0 & TAIL_FLAGS))
        });
        let tail = match complete {
            _ if compact => InstanceTail::Compact,
            Some(header) if past_names => self.tail_of(&packet.item, code.as_ref(), header),
            Some(_) => InstanceTail::NotDecoded,
            None => match &previous {
                Some(p) if retain_tail => p.tail.clone(),
                _ => InstanceTail::NotDecoded,
            },
        };
        if let InstanceTail::Unresolved(why) = &tail {
            self.note(format!("item {id}: sockets / durability / quantity UNRESOLVED ({why})"));
        }
        // Compact gold follows the code when the base type chain includes `gold`.
        // Keep the earlier amount if a later packet ends inside this field.
        let compact_gold = if compact {
            let base = code.as_ref().or(previous.as_ref().and_then(|p| p.code.as_ref()));
            let gold = self.catalog.as_deref().zip(base).and_then(|(c, b)| c.resolve(b)).and_then(|e| (!e.type_chain.is_empty()).then(|| e.is_type("gold")));
            match gold {
                Some(false) => TailField::Absent,
                Some(true) => match packet.item.compact_gold() {
                    Some(amount) => TailField::Value(amount),
                    None => {
                        self.note(format!("item {id}: compact gold amount not decoded"));
                        previous.as_ref().map_or(TailField::NotDecoded, |p| p.compact_gold)
                    }
                },
                None => TailField::NotDecoded,
            }
        } else {
            TailField::NotDecoded
        };
        let compact_quest_difficulty = if !compact {
            TailField::NotDecoded
        } else if let Some(base) = code.as_ref() {
            self.compact_quest_difficulty_of(bits, base)
        } else {
            // Only a partial move of the same item can retain its previously decoded quest field.
            previous.as_ref()
                .filter(|item| {
                    !changes_contents(packet.action)
                        && flags.is_none_or(|f| {
                            item.flags.is_some_and(|old| old.0 & TAIL_FLAGS == f.0 & TAIL_FLAGS)
                        })
                })
                .map_or(TailField::NotDecoded, |item| item.compact_quest_difficulty)
        };
        let item = LiveItem {
            id,
            spawn,
            code: code.or_else(|| previous.as_ref().and_then(|p| p.code.clone())),
            ear_name: ear_name.or_else(|| previous.as_ref().and_then(|p| p.ear_name.clone())),
            ear_owner: ear_owner.or_else(|| previous.as_ref().and_then(|p| p.ear_owner)),
            flags: flags.or(previous.as_ref().and_then(|p| p.flags)).map(|f| kept_flags(f, place, crate::ruleset::d2r())),
            quality,
            inv_gfx: complete.map_or(previous.as_ref().and_then(|p| p.inv_gfx), |c| c.inv_gfx),
            quality_row,
            names,
            runeword,
            personal_name,
            tail,
            compact_gold,
            compact_quest_difficulty,
            place,
            holder,
            last_action: packet.action,
            last_mode: packet.item.mode.or_else(|| previous.as_ref().and_then(|p| p.last_mode)),
        };
        if item.code.is_none() {
            self.note(format!("item {id}: no base code received yet"));
        }
        let from = previous.as_ref().map(|p| p.place);
        let kind = transition_kind(packet.action, from, place);
        // Identification gates the modifiers, not the level. A new header alone
        // can change the tooltip even if both packets stopped before the name.
        let level_changed = match (&item.tail, complete) {
            (InstanceTail::NotDecoded | InstanceTail::Unresolved(_), Some(header)) => {
                let receipt = (spawn, header.item_level);
                self.header_levels.insert(id, receipt) != Some(receipt)
            }
            (InstanceTail::NotDecoded | InstanceTail::Unresolved(_), None) if retain_tail => false,
            _ => self.header_levels.remove(&id).is_some(),
        };
        let slots_changed = match bits.quality_data.as_ref() {
            Some(QualityData::Rare { affixes, .. }) => self.affix_slots.insert(id, (spawn, *affixes)) != Some((spawn, *affixes)),
            // A packet without quality data, such as a move, leaves the slots while the quality is the same.
            None if previous.as_ref().is_some_and(|p| p.quality == quality) => false,
            _ => self.affix_slots.remove(&id).is_some(),
        };
        let changed = previous.as_ref() != Some(&item) || level_changed || slots_changed;
        let custody_changed = previous.as_ref().is_some_and(|p| p.holder != holder)
            || !self.has_tooltip_custody(&item);
        let tooltip_changed = (flags.is_some() || changes_contents(packet.action) || custody_changed)
            && self.tooltip_broken.remove(&id).is_some();
        // automap + drharro (Batch 21, ground item drop replay):
        // an existing item streaming into AOI (`OnGround`) at the same subtile must not bump `arrival_seq`
        // unless `mode == Dropping` (or `D2R_GROUND_FRESH_MODE=0` restores legacy action-only check).
        let mode_gated = std::env::var_os("D2R_GROUND_FRESH_MODE").is_none_or(|v| v != "0");
        let fresh_same_place = if mode_gated {
            packet.item.mode == Some(ItemMode::Dropping)
                || (packet.item.mode.is_none() && matches!(packet.action, ItemAction::AddToGround | ItemAction::DropToGround))
        } else {
            matches!(packet.action, ItemAction::AddToGround | ItemAction::DropToGround)
        };
        let arrived = matches!(place, Place::Ground { .. })
            && (from != Some(place) || fresh_same_place);
        if arrived {
            self.arrival_seq += 1;
            self.ground_arrivals.insert(id, self.arrival_seq);
            // A belt spill's item was removed from the own belt just before
            // (`D2R_GROUND_SPILL_DROP=0` off).
            let spilled = from.is_none()
                && self.spilled.contains(&id)
                && std::env::var_os("D2R_GROUND_SPILL_DROP").is_none_or(|v| v != "0");
            // A new gold pile answering the hero's own 0x50 (`note_own_gold_drop`).
            let own_gold = from.is_none()
                && packet.action == ItemAction::DropToGround
                && !self.own_gold_drops.is_empty()
                && item.code.as_ref().is_some_and(|c| c.as_str() == "gld")
                && {
                    let amount = item.compact_gold.value().or_else(|| match &item.tail {
                        InstanceTail::Decoded { tail, .. } => tail.gold.value(),
                        _ => None,
                    });
                    self.take_own_gold_drop(amount)
                };
            let held_before = from.is_some_and(|f| !matches!(f, Place::Ground { .. })) || spilled || own_gold;
            self.spilled.retain(|&s| s != id);
            if held_before && packet.action == ItemAction::DropToGround {
                self.held_drops.insert(id, HeldDrop::Ordinary);
            } else {
                self.held_drops.remove(&id);
            }
        } else if !matches!(place, Place::Ground { .. }) {
            self.ground_arrivals.remove(&id);
            self.held_drops.remove(&id);
        }
        // The equip and hand arrival order ([`Self::equip_arrival`], [`Self::hand_arrival`]). An item that enters
        // an equipped slot, or is equipped again where an `Unequip` left it, gets a new number; leaving clears it.
        let unequip = |a: ItemAction| matches!(a, ItemAction::Unequip | ItemAction::AutoUnequip);
        if let Place::Equipped(loc @ 1..=10) = place && !unequip(packet.action) {
            let reentered = from != Some(place) || previous.as_ref().is_some_and(|p| unequip(p.last_action));
            if reentered || !self.equip_arrivals.contains_key(&id) {
                self.arrival_seq += 1;
                self.equip_arrivals.insert(id, self.arrival_seq);
                if matches!(loc, 4 | 5) {
                    self.hand_arrivals.insert(id, self.arrival_seq);
                    self.hand_components.insert(id, packet.component);
                } else {
                    self.hand_arrivals.remove(&id);
                    self.hand_components.remove(&id);
                }
            } else if matches!(loc, 4 | 5) {
                if !self.hand_arrivals.contains_key(&id) {
                    self.arrival_seq += 1;
                    self.hand_arrivals.insert(id, self.arrival_seq);
                }
                self.hand_components.insert(id, packet.component);
            }
        } else {
            self.equip_arrivals.remove(&id);
            self.hand_arrivals.remove(&id);
            self.hand_components.remove(&id);
        }
        if matches!(place, Place::Ground { .. }) && std::env::var_os("D2R_GROUND_9C_LOG").is_some_and(|v| v == "1") {
            eprintln!(
                "ground9c item {id} action {:?} mode {:?} from {from:?} -> {place:?}: arrived {arrived}, held drop {}",
                packet.action,
                packet.item.mode,
                self.held_drops.contains_key(&id)
            );
        }
        // A socket filler keeps its socket number; a packet without a location keeps the known one.
        let socket = match (place, packet.item.location) {
            (Place::Socket { .. }, Some(ItemLocation::Stored { x, .. })) => Some(x),
            (Place::Socket { .. }, _) => self.socket_index.get(&id).copied(),
            _ => None,
        };
        let socket_moved = match socket {
            Some(x) => self.socket_index.insert(id, x) != Some(x),
            None => self.socket_index.remove(&id).is_some(),
        };
        if complete.is_some() && self.absolute_item_stats.remove(&id).is_some() {
            self.revision += 1;
        }
        // A retained item code from an earlier receipt does not re-confirm a child during a refresh.
        if let Some(refresh) = &mut self.socket_refresh
            && filler_of == Some(refresh.parent)
            && place == (Place::Socket { parent: refresh.parent })
            && flags.is_some()
            && matches!(&packet.item.base, Some(ItemBase::Code(code)) if ItemCode::from_wire(&code.0).is_some())
            && refresh.waiting.remove(&id) && refresh.waiting.is_empty()
        {
            self.revision += 1;
        }
        // Once the replacement visits the same cell, an identical receipt could
        // legitimately belong to either lifetime, even after another move.
        if from != Some(place) && let Place::Bag { x, y } = place {
            self.bag_removals.retain(|old| old.id != id || old.cell != [x, y]);
        }
        self.items.insert(id, item);
        // A 0x1B reply reports only the equipped cursor item (0x9D IndirectlySwapBodyItem). Move the
        // opposite item to the cursor. A duplicate reply finds that hand empty and moves nothing.
        if packet.opcode == d2_items::items::ITEM_OWNED
            && packet.action == ItemAction::IndirectlySwapBodyItem
            && let Place::Equipped(hand @ (4 | 5)) = place
            && self.is_local(&self.items[&id])
        {
            let other = 9 - hand;
            let displaced: Vec<u32> = self.items.values()
                .filter(|i| i.id != id && i.place == Place::Equipped(other) && self.is_local(i))
                .map(|i| i.id)
                .collect();
            for d in displaced {
                let Some(moved) = self.items.get_mut(&d) else { continue };
                moved.place = Place::Cursor;
                self.equip_arrivals.remove(&d);
                self.hand_arrivals.remove(&d);
                self.hand_components.remove(&d);
                moved.last_action = packet.action;
                let (spawn, code) = (moved.spawn, moved.code.clone());
                if let Some(kind) = transition_kind(packet.action, Some(Place::Equipped(other)), Place::Cursor) {
                    self.transitions.push(ItemTransition {
                        id: d,
                        spawn,
                        code,
                        action: Some(packet.action),
                        from: Some(Place::Equipped(other)),
                        to: Some(Place::Cursor),
                        local: true,
                        kind,
                    });
                }
                self.revision += 1;
            }
        }
        if let Some(kind) = kind {
            let item = &self.items[&id];
            self.transitions.push(ItemTransition {
                id,
                spawn,
                code: item.code.clone(),
                action: Some(packet.action),
                from,
                to: Some(place),
                local: self.is_local(item),
                kind,
            });
        }
        if changed || socket_moved || arrived || tooltip_changed {
            self.revision += 1;
        }
        // A socketed parent's fillers follow this packet; the wire flags are the item's flags with the command
        // flags set, so a `QUANTITY` packet may not be followed by them and keeps the known ones.
        if filler_of.is_none() && flags.is_some_and(|f| f.socketed() && !f.has(ItemFlags::QUANTITY)) {
            let waiting: BTreeSet<u32> = self.items.values().filter(|i| i.holder == Holder::Parent(id)).map(|i| i.id).collect();
            if !waiting.is_empty() {
                self.socket_refresh = Some(SocketRefresh { parent: id, waiting });
                self.revision += 1;
            }
        }
    }

    fn has_tooltip_custody(&self, item: &LiveItem) -> bool {
        matches!(item.place, Place::Bag { .. } | Place::Equipped(_) | Place::Belt(_) | Place::Cube { .. }
            | Place::Stash { .. } | Place::Trade { .. } | Place::Cursor)
            && (item.holder == Holder::Own || matches!(item.holder, Holder::Unit { unit_type: UNIT_PLAYER, unit_id }
                if Some(unit_id) == self.player_id))
    }

    pub(crate) fn apply_tooltip_broken(&mut self, id: u32, owner: u32, broken: bool) {
        if owner == u32::MAX || id == u32::MAX || self.player_id != Some(owner) {
            return;
        }
        let Some(item) = self.items.get(&id).filter(|i| self.has_tooltip_custody(i)) else { return };
        let edit = (item.spawn, broken);
        if self.tooltip_broken.insert(id, edit) != Some(edit) {
            self.revision += 1;
        }
    }

    /// The server switched a worn item of the local player off or on (0x7D with [`ItemFlags::NO_EQUIP`]).
    pub(crate) fn apply_no_equip(&mut self, id: u32, owner: u32, off: bool) {
        if owner == u32::MAX || self.player_id != Some(owner) {
            return;
        }
        let Some(item) = self.items.get(&id).filter(|i| self.is_local(i) && matches!(i.place, Place::Equipped(_))) else { return };
        let Some(flags) = item.flags.filter(|f| f.has(ItemFlags::NO_EQUIP) != off) else { return };
        let Place::Equipped(loc) = item.place else { return };
        let is_weapon = self.entry(item).is_some_and(|e| e.is_type("weap"));
        if let Some(item) = self.items.get_mut(&id) {
            item.flags = Some(ItemFlags(flags.0 ^ ItemFlags::NO_EQUIP));
            self.revision += 1;
        }
        if is_weapon && matches!(loc, 4 | 5) {
            const COMPONENT_DUAL_WIELD: u8 = 6;
            let other_loc = if loc == 4 { 5 } else { 4 };
            let other_weapon = self.items.values().find(|i| {
                self.is_local(i)
                    && i.place == Place::Equipped(other_loc)
                    && self.entry(i).is_some_and(|e| e.is_type("weap") && !e.is_type("tpot"))
                    && i.flags.is_some_and(|f| f.has(ItemFlags::IDENTIFIED) && !f.has(ItemFlags::BROKEN) && !f.has(ItemFlags::NO_EQUIP))
            }).map(|i| i.id);
            if off {
                // Disabling a hand weapon promotes the other enabled arm weapon to primary.
                self.hand_components.remove(&id);
                if let Some(other) = other_weapon {
                    self.hand_components.insert(other, other_loc);
                }
            } else {
                self.arrival_seq += 1;
                self.hand_arrivals.insert(id, self.arrival_seq);
                if let Some(other) = other_weapon {
                    // An enabled weapon in the other hand keeps primary, so the re-enabled weapon becomes secondary.
                    if self.hand_components.get(&other) == Some(&COMPONENT_DUAL_WIELD) {
                        self.hand_components.insert(other, other_loc);
                    }
                    self.hand_components.insert(id, COMPONENT_DUAL_WIELD);
                } else {
                    self.hand_components.insert(id, loc);
                }
            }
        }
    }

    /// Ends the parent's filler list ([`SocketRefresh`]): the fillers it did not send again are gone.
    fn close_socket_refresh(&mut self) {
        let Some(SocketRefresh { parent, waiting }) = self.socket_refresh.take() else { return };
        for id in waiting {
            if self.items.get(&id).is_some_and(|i| i.holder == Holder::Parent(parent)) {
                self.remove_unit(id);
            }
        }
    }

    /// A 0x0A removal of item unit `id` (unit type 4). Its socketed children go with it.
    pub fn remove(&mut self, id: u32) {
        self.close_socket_refresh();
        self.remove_unit(id);
    }

    /// Removes item `id` and its socketed descendants (transition `Removed` each).
    fn remove_unit(&mut self, id: u32) {
        let Some(item) = self.items.get(&id) else { return };
        // Socketed descendants inherit ownership through the parent we are about to remove.
        let local = self.is_local(item);
        let mut pending = vec![id];
        while let Some(id) = pending.pop() {
            let Some(item) = self.items.remove(&id) else { continue };
            self.socket_index.remove(&id);
            self.header_levels.remove(&id);
            self.affix_slots.remove(&id);
            self.tooltip_broken.remove(&id);
            self.absolute_item_stats.remove(&id);
            self.ground_arrivals.remove(&id);
            self.held_drops.remove(&id);
            self.equip_arrivals.remove(&id);
            self.hand_arrivals.remove(&id);
            self.hand_components.remove(&id);
            self.transitions.push(ItemTransition {
                id,
                spawn: item.spawn,
                code: item.code,
                action: None,
                from: Some(item.place),
                to: None,
                local,
                kind: TransitionKind::Removed,
            });
            self.revision += 1;
            pending.extend(self.items.values().filter(|i| i.holder == Holder::Parent(id)).map(|i| i.id));
        }
    }

    /// A 0x3E item stat update (`d2_gs::item_commands::ItemStat`, routed as `WorldEvent::ItemUse`): the
    /// item's new stat value, written into the decoded fields of the live item ([`stat_update`]).
    ///
    /// Treat 0x3E as the updated stat value. D2R parity remains unverified.
    /// - Stat 70 `quantity` covers tome use and refill, stack merges, throwing, shooting and NPC refills.
    /// - Stat 72 `durability` covers wear, repairs, thrown stack refills and Amazon skills.
    /// - Stat 204 `item_charged_skill` carries the skill and level in the layer for use and recharge.
    ///
    /// Never stale: a value the decoded fields cannot hold makes that field not decoded (the quantity or the
    /// durability), or the item's own stat lists unknown, instead of keeping the old value. A stack that runs out is
    /// removed by the server's own 0x0A ([`LiveItems::remove`]), not by a quantity of 0. The item keeps its id and
    /// spawn; a later 0x9C / 0x9D of the item replaces these fields with the packet's own (`apply`).
    pub fn apply_stat(&mut self, stat: &cmd::ItemStat) {
        self.close_socket_refresh();
        let id = stat.item.0;
        let revised_flags = self.items.get(&id).and_then(|item| self.armor_durability_flags(item, stat));
        let Some(item) = self.items.get_mut(&id) else {
            self.note(format!("item {id}: 0x3E stat {} for an unknown item", stat.stat));
            return;
        };
        // A later qualified armor durability endpoint supersedes a title edit even
        // when the underlying flag already agrees with the durability receipt.
        let tooltip_changed = revised_flags.is_some() && self.tooltip_broken.remove(&id).is_some();
        let revised_flags = revised_flags.filter(|flags| Some(*flags) != item.flags);
        if let Some(flags) = revised_flags {
            item.flags = Some(flags);
        }
        let update = stat_update(&mut item.tail, stat);
        // A zero maximum can arrive even when the list contained no flat bonus. Keep that
        // receipt for the hover projection until the next complete item snapshot.
        let absent_max = update == StatUpdate::AbsentZero && stat.stat == STAT_MAXDURABILITY && stat.layer == 0
            && matches!(item.flags, Some(flags) if flags.identified()) && !matches!(item.holder, Holder::Parent(_))
            && matches!(&item.tail, InstanceTail::Decoded { tail, stats, sockets_filled: 0, .. }
                if matches!(tail.durability, TailField::Value(WireDurability { current: Some(_), .. })) && has_durability_percent(stats));
        let new_absolute = (matches!(update, StatUpdate::Same | StatUpdate::Applied) || absent_max)
            && !matches!(stat.stat, cmd::STAT_QUANTITY | STAT_DURABILITY)
            && self.absolute_item_stats.entry(id).or_default().insert((stat.stat, u32::from(stat.layer)));
        match update {
            StatUpdate::Same | StatUpdate::AbsentZero if revised_flags.is_none() && !new_absolute && !tooltip_changed => {}
            StatUpdate::Same | StatUpdate::AbsentZero | StatUpdate::Applied => self.revision += 1,
            StatUpdate::Dropped(why) => {
                self.revision += 1;
                self.note(format!("item {id}: {why}"));
            }
            StatUpdate::Kept(why) => self.note(format!("item {id}: {why}")),
        }
    }

    /// Layer-zero durability falls to zero when worn gear breaks and loses its bonuses.
    /// Repairing non-ethereal gear restores the bonuses and sends positive durability.
    fn armor_durability_flags(&self, item: &LiveItem, stat: &cmd::ItemStat) -> Option<ItemFlags> {
        if stat.stat != STAT_DURABILITY || stat.layer != 0
            || !matches!(item.place, Place::Equipped(slot) if PANEL_BODY_LOCS.contains(&slot))
            || !self.is_local(item)
        {
            return None;
        }
        let flags = item.flags?;
        let extended = broken_equip_on();
        if !flags.identified() || (!extended && (flags.socketed() || flags.ethereal())) {
            return None;
        }
        if stat.value != 0 && !flags.has(ItemFlags::BROKEN)
            && self.tooltip_broken.get(&item.id) != Some(&(item.spawn, true))
        {
            return None;
        }
        let entry = self.entry(item)?;
        let kind_ok = if extended {
            entry.is_type("armo") || entry.is_type("weap")
        } else {
            entry.is_type("armo")
        };
        if !kind_ok || entry.stackable != Some(false) || entry.durability_row != Some(true) {
            return None;
        }
        let InstanceTail::Decoded { tail, stats, .. } = &item.tail else { return None };
        let WireDurability { max, current: Some(current) } = tail.durability.value()? else { return None };
        let total = |stat, base| item_total(stats, tail.stat_lists, self.stat_tables.as_ref(), stat, base).ok();
        let max = total(TotalStat::MaxDurability, max)?;
        if max <= 0 || !(0..=max).contains(&current) || total(TotalStat::Indestructible, 0)? != 0 {
            return None;
        }
        let bits = match i64::from(stat.value) {
            0 => flags.0 | ItemFlags::BROKEN,
            n if n == max && !flags.ethereal() => flags.0 & !ItemFlags::BROKEN,
            _ => return None,
        };
        Some(ItemFlags(bits))
    }

    /// A returning peer sends only current equipment. Retire the prior worn
    /// roots and their descendants without ending another unit's socket list.
    pub(crate) fn retire_peer_equipment(&mut self, id: u32) {
        if self.player_id == Some(id) {
            return;
        }
        let peer = Holder::Unit { unit_type: UNIT_PLAYER, unit_id: id };
        let gone: Vec<_> = self.items.values()
            .filter(|item| item.holder == peer && matches!(item.place, Place::Equipped(_)))
            .map(|item| item.id)
            .collect();
        if self.socket_refresh.as_ref().is_some_and(|r| gone.contains(&r.parent)) {
            self.socket_refresh = None;
        }
        for item in gone {
            self.remove_unit(item);
        }
    }

    /// A new act: ground and vendor items are gone; the character's items stay.
    pub fn reset_ground(&mut self) {
        self.close_socket_refresh();
        let gone: Vec<u32> = self
            .items
            .values()
            .filter(|i| matches!(i.holder, Holder::World | Holder::Vendor))
            .map(|i| i.id)
            .collect();
        for id in gone {
            self.remove_unit(id);
        }
    }

    /// Leaving the game: everything is dropped.
    pub fn clear(&mut self) {
        self.inventory_loaded = false;
        self.items.clear();
        self.header_levels.clear();
        self.affix_slots.clear();
        self.tooltip_broken.clear();
        self.socket_index.clear();
        self.absolute_item_stats.clear();
        self.ground_arrivals.clear();
        self.held_drops.clear();
        self.equip_arrivals.clear();
        self.hand_arrivals.clear();
        self.hand_components.clear();
        self.spilled.clear();
        self.bag_removals.clear();
        self.socket_refresh = None;
        self.revision += 1;
    }

    pub(crate) fn native_writer(&self) -> bool {
        self.stat_tables.as_ref().is_some_and(|t| t.writer_widths && !t.server)
    }

    pub(crate) fn player_id(&self) -> Option<u32> {
        self.player_id
    }

    #[cfg(test)]
    pub(crate) fn test_insert_equipped(
        &mut self,
        id: u32,
        holder: Holder,
        body: u8,
        code: &str,
        flags: ItemFlags,
        last_action: ItemAction,
        quantity: Option<u16>,
    ) {
        self.inventory_loaded = true;
        let tail = match quantity {
            Some(q) => InstanceTail::Decoded {
                item_level: 1,
                sockets_filled: 0,
                tail: ItemTail { quantity: TailField::Value(q), ..ItemTail::default() },
                stats: ItemStats::default(),
            },
            None => InstanceTail::Compact,
        };
        self.items.insert(id, LiveItem {
            id,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::new(code),
            ear_name: None,
            ear_owner: None,
            flags: Some(flags),
            quality: None,
            inv_gfx: None,
            quality_row: WireRow::NotSent,
            names: WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail,
            compact_gold: TailField::Absent,
            compact_quest_difficulty: TailField::Absent,
            place: Place::Equipped(body),
            holder,
            last_action,
            last_mode: None,
        });
        // In insertion order, like a packet.
        if (1..=10).contains(&body) && !matches!(last_action, ItemAction::Unequip | ItemAction::AutoUnequip) {
            self.arrival_seq += 1;
            self.equip_arrivals.insert(id, self.arrival_seq);
            if matches!(body, 4 | 5) {
                self.hand_arrivals.insert(id, self.arrival_seq);
            } else {
                self.hand_arrivals.remove(&id);
                self.hand_components.remove(&id);
            }
        } else {
            self.equip_arrivals.remove(&id);
            self.hand_arrivals.remove(&id);
            self.hand_components.remove(&id);
        }
        self.revision += 1;
    }

    pub fn is_local(&self, item: &LiveItem) -> bool {
        let mut holder = item.holder;
        for _ in 0..MAX_PARENT_DEPTH {
            match holder {
                Holder::Own => return true,
                Holder::Unit { unit_type: UNIT_PLAYER, unit_id } => return self.player_id == Some(unit_id),
                Holder::Parent(parent) => match self.items.get(&parent) {
                    Some(p) => holder = p.holder,
                    None => return false,
                },
                _ => return false,
            }
        }
        false
    }

    pub(crate) fn note(&mut self, note: String) {
        if self.noted.insert(note.clone()) {
            self.notes.push(note);
        }
    }

    /// A normal-quality item stops at its quality data until the item type is known ([`ItemStop::NeedsItemType`]);
    /// the same packet bitstream is decoded again with the base row's itemtypes facts (`char`, `body` but not
    /// `play`, `scro` / `book`, through the Equiv chain). Without the base row or itemtypes.txt the tail stays
    /// UNRESOLVED instead of being guessed.
    fn typed_bits(&mut self, id: u32, bits: &ItemBits, code: Option<&ItemCode>) -> Option<ItemBits> {
        if bits.stop != Some(ItemStop::NeedsItemType) {
            return None;
        }
        let catalog = self.catalog.clone();
        let entry = code.and_then(|c| catalog.as_deref()?.resolve(c));
        match entry {
            Some(e) if !e.type_chain.is_empty() => Some(bits.continue_typed(normal_types(e))),
            Some(_) => {
                self.note(format!("item {id}: normal-quality fields UNRESOLVED (itemtypes.txt not read)"));
                None
            }
            None => {
                self.note(format!("item {id}: normal-quality fields UNRESOLVED (base row unknown)"));
                None
            }
        }
    }

    fn compact_quest_difficulty_of(&self, bits: &ItemBits, code: &ItemCode) -> TailField<i64> {
        let Some(catalog) = self.catalog.as_deref() else { return TailField::NotDecoded };
        let Some(entry) = catalog.resolve(code) else { return TailField::NotDecoded };
        let layout = match catalog.compact_quest_save(entry) {
            Ok(Some(save)) => TailField::Value(SaveWidth { bits: save.bits, add: save.add }),
            Ok(None) => TailField::Absent,
            Err(_) => TailField::NotDecoded,
        };
        bits.compact_quest_difficulty(layout)
    }

    /// The fields after the name ([`InstanceTail`]): the packet bitstream decoded again with the base row's
    /// `ItemCatalog::tail_tables` (and its normal-quality item types). Kept only when that decode reaches the same
    /// complete header and the end of the name.
    fn tail_of(&self, bits: &ItemBits, code: Option<&ItemCode>, header: CompleteHeader) -> InstanceTail {
        let Some(catalog) = self.catalog.as_deref() else { return InstanceTail::Unresolved("no installed item catalog".to_owned()) };
        let Some(entry) = code.and_then(|c| catalog.resolve(c)) else { return InstanceTail::Unresolved("base row unknown".to_owned()) };
        let t = match catalog.tail_tables(entry) {
            Ok(t) => t,
            Err(why) => return InstanceTail::Unresolved(why),
        };
        let width = |w: d2r_assets::item_catalog::StatSave| SaveWidth { bits: w.bits, add: w.add };
        // The selected writer's widths for stats 31, 73, 72 and 194 (`server_stats`).
        let server = self.stat_tables.as_ref().filter(|s| s.writer_widths).map(|s| &s.defs);
        let width_of = |id: u16, installed| server.and_then(|d| d.save_width(id)).unwrap_or_else(|| width(installed));
        let layout = TailLayout {
            armor: t.armor,
            weapon: t.weapon,
            gold: t.gold,
            stackable: t.stackable,
            armor_class: width_of(31, t.armor_class),
            max_durability: width_of(73, t.max_durability),
            durability: width_of(72, t.durability),
            sockets: width_of(194, t.sockets),
        };
        let types = (header.quality == ItemQuality::Normal).then(|| normal_types(entry));
        let profile = self.stat_tables.as_ref().map_or_else(crate::native_profile::data_profile, |t| t.defs.profile());
        let again = bits.continue_tail_for_profile(types, layout, profile);
        match again.tail {
            Some(tail) if again.complete == Some(header) && again.stop == Some(ItemStop::Tables) => {
                let stats = match (&self.stat_tables, tail.stat_lists) {
                    (Some(t), StatLists::Present) => decode_item_stats(&again, &t.defs),
                    _ => ItemStats::default(),
                };
                InstanceTail::Decoded { item_level: header.item_level, sockets_filled: header.sockets_filled, tail, stats }
            }
            _ => InstanceTail::NotDecoded,
        }
    }

    pub fn entry(&self, item: &LiveItem) -> Option<&ItemEntry> {
        self.catalog.as_deref()?.resolve(item.code.as_ref()?)
    }

    /// Reuse the price and tooltip projection for a percentage bonus. The wire maximum
    /// is the base operand. Only a final projection can justify repairs above that base.
    pub(crate) fn percent_durability_max(&self, item: &LiveItem) -> Option<i64> {
        let InstanceTail::Decoded { stats, .. } = &item.tail else { return None };
        if !has_durability_percent(stats) {
            return None;
        }
        match tail_hover(item, self.entry(item)?, self, &mut Vec::new()).1 {
            HoverField::Value(count) if count.max_final => Some(count.max),
            _ => None,
        }
    }

    /// True when `item` is broken (`ItemFlags::BROKEN`, live 0x7D/0x3E
    /// `tooltip_broken`, or decoded durability `0` with `max_durability > 0`). Used to suppress broken equipped
    /// items from the 3D hero model while keeping them in the Inventory UI paperdoll.
    pub(crate) fn is_item_broken(&self, item: &LiveItem) -> bool {
        if item.flags.is_some_and(|f| f.has(ItemFlags::BROKEN)) {
            return true;
        }
        if self.tooltip_broken.get(&item.id) == Some(&(item.spawn, true)) {
            return true;
        }
        if let InstanceTail::Decoded { tail, .. } = &item.tail
            && matches!(tail.durability, TailField::Value(WireDurability { max, current: Some(0) }) if max > 0)
        {
            return true;
        }
        false
    }

    pub(crate) fn size_of(&self, item: &LiveItem) -> Option<[u8; 2]> {
        self.entry(item)?.inv_size.map(|(w, h)| [w, h]).filter(|s| !s.contains(&0))
    }

    /// An item's inventory footprint in cells (`invwidth`, `invheight`), when the installed tables name it.
    pub fn footprint(&self, item: &LiveItem) -> Option<[u8; 2]> {
        self.size_of(item)
    }

    /// The character's item at a panel location.
    pub(crate) fn panel_location(&self, item: &LiveItem) -> Option<Location> {
        if !self.is_local(item) {
            return None;
        }
        match item.place {
            Place::Bag { x, y } => Some(Location::Bag { column: x, row: y }),
            Place::Equipped(b)
                if PANEL_BODY_LOCS.contains(&b)
                    && !(corpse_unequip_panel_on()
                        && matches!(item.last_action, ItemAction::Unequip | ItemAction::AutoUnequip)) =>
            {
                Some(Location::Equipment(b))
            }
            _ => None,
        }
    }

    /// The character's bag and panel equipment, cached until the next change.
    pub fn view(&mut self) -> Arc<InventoryView> {
        if let Some((rev, view)) = &self.view
            && *rev == self.revision
        {
            return view.clone();
        }
        let mut items = Vec::new();
        let mut notes = Vec::new();
        let mut ids: Vec<u32> = self.items.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let item = &self.items[&id];
            let Some(location) = self.panel_location(item) else { continue };
            items.extend(self.resolve_view(item, location, &mut notes));
        }
        for note in notes {
            self.note(note);
        }
        let view = Arc::new(InventoryView { size: self.bag, items });
        self.view = Some((self.revision, view.clone()));
        view
    }

    /// The character's items on the extra personal pages as `(page, views)` in page order, views at their bag cells.
    pub fn extra_page_views(&mut self) -> Vec<(u8, Vec<ItemView>)> {
        let mut notes = Vec::new();
        let mut pages: std::collections::BTreeMap<u8, Vec<ItemView>> = std::collections::BTreeMap::new();
        let mut ids: Vec<u32> = self.items.keys().copied().collect();
        ids.sort_unstable();
        for id in ids {
            let item = &self.items[&id];
            let Place::Extra { page, x, y } = item.place else { continue };
            if !self.is_local(item) {
                continue;
            }
            if let Some(view) = self.resolve_view(item, Location::Bag { column: x, row: y }, &mut notes) {
                pages.entry(page).or_default().push(view);
            }
        }
        for note in notes {
            self.note(note);
        }
        pages.into_iter().collect()
    }

    /// The character's weapon set that is not in use (`bodylocs.txt` rows 11 and 12), cached until the next change.
    pub fn other_weapons(&mut self) -> Arc<Vec<ItemView>> {
        if let Some((rev, view)) = &self.other_weapons
            && *rev == self.revision
        {
            return view.clone();
        }
        let mut worn: Vec<_> = self.items.values().filter(|i| self.is_local(i)).filter_map(|i| match i.place {
            Place::Equipped(slot @ 11..=12) => Some((slot, i.id)),
            _ => None,
        }).collect();
        worn.sort_unstable();
        let mut notes = Vec::new();
        let view: Vec<_> = worn.into_iter().filter_map(|(slot, id)| self.resolve_view(&self.items[&id], Location::Equipment(slot), &mut notes)).collect();
        for note in notes {
            self.note(note);
        }
        let view = Arc::new(view);
        self.other_weapons = Some((self.revision, view.clone()));
        view
    }

    /// Resolve the same installed name, icon and hover facts for inventory and stash items.
    pub(crate) fn resolve_view(&self, item: &LiveItem, location: Location, notes: &mut Vec<String>) -> Option<ItemView> {
        let id = item.id;
        let Some(code) = item.code.as_ref() else {
            notes.push(format!("item {id}: not drawn, base code unknown"));
            return None;
        };
        let Some(catalog) = self.catalog.as_deref() else {
            notes.push("items not drawn: no installed item catalog".to_owned());
            return None;
        };
        let Some(entry) = catalog.resolve(code) else {
            notes.push(format!("item code {}: no row in the installed item tables", code.as_str()));
            return None;
        };
        let Some(size) = self.size_of(item) else {
            notes.push(format!("item code {}: no inventory size in its table row", code.as_str()));
            return None;
        };
        let Named { label, art, classic_art, base_name, status } = self.label_and_art(catalog, entry, item, notes);
        let mut hover = hover_of(item, entry, self, base_name, status, notes);
        if let Some(&(spawn, broken)) = self.tooltip_broken.get(&id) && spawn == item.spawn {
            hover.broken = Some(broken);
        }
        hover.socket_items = self.socket_items(item, hover.sockets, notes);
        hover.socket_properties = socket_properties::project(self, item, entry, &hover);
        hover.poison_receipt = self.absolute_item_stats.get(&id).is_some_and(|keys| keys.iter().any(|&(stat, _)| matches!(stat, 57..=59)));
        if entry.table == d2r_assets::item_catalog::ItemTable::Weapons
            && let Some((damage, one_hand_enhanced)) = weapon_tooltip::active().and_then(|tables| tables.for_entry(entry, &hover, None))
        {
            hover.weapon_damage = damage;
            hover.one_hand_enhanced = one_hand_enhanced;
        }
        if entry.has_inventory == Some(true) {
            hover.rune_letters = self.socket_rune_letters(&hover, catalog.rune_quote());
        }
        if let Some(tables) = &self.set_membership_tables {
            let local = self.items().filter(|i| self.player_id.is_some() && self.is_local(i));
            hover.set_membership = tables.for_item(item, local, self.player_id.is_some() && self.inventory_loaded);
        }
        let usable = entry.useable;
        if usable.is_none() {
            notes.push(format!("item code {}: useable UNRESOLVED (no column or no readable value), not usable", code.as_str()));
        }
        // A transmogrify item is right-click usable too (`wire::transmogrify`, 0x4C).
        let usable = usable == Some(true) || crate::wire::transmogrify::is_transmogrify(code.as_str());
        Some(ItemView { id, label, size, location, art, classic_art, usable, hover })
    }

    /// The fillers of `item` for its socket pictures ([`ItemHover::socket_items`]): one slot per socket of the decoded
    /// `sockets` total, by socket number ([`LiveItems::socketed`]). Fillers occupy slots in placement order
    /// starting at zero. Below the header's filled count, a missing filler means `Unknown` until its packet
    /// arrives. The whole item is `Unknown` while the total is
    /// unknown, or when a filler's socket is unknown, outside the total or taken twice (a note says which).
    fn socket_items(&self, item: &LiveItem, sockets: HoverField<HoverSockets>, notes: &mut Vec<String>) -> HoverField<Vec<HoverSocketSlot>> {
        let s = match sockets {
            HoverField::Value(s) => s,
            HoverField::Absent => return HoverField::Absent,
            HoverField::Unknown => return HoverField::Unknown,
        };
        let id = item.id;
        let mut slots = vec![HoverSocketSlot::Empty; usize::from(s.total)];
        for child in self.socketed(id) {
            let socket = self.socket_index.get(&child.id).copied();
            let slot = match socket {
                Some(x) => slots.get_mut(usize::from(x)),
                None => None,
            };
            let Some(slot) = slot else {
                notes.push(format!("item {id}: filler {} in socket {socket:?} of {}, socket pictures UNRESOLVED", child.id, s.total));
                return HoverField::Unknown;
            };
            if *slot != HoverSocketSlot::Empty {
                notes.push(format!("item {id}: two fillers in socket {socket:?}, socket pictures UNRESOLVED"));
                return HoverField::Unknown;
            }
            *slot = HoverSocketSlot::Filled(self.socket_item(child, notes));
        }
        for slot in slots.iter_mut().take(usize::from(s.filled)) {
            if *slot == HoverSocketSlot::Empty {
                *slot = HoverSocketSlot::Unknown;
            }
        }
        HoverField::Value(slots)
    }

    fn socket_rune_letters(&self, hover: &ItemHover, quote: Option<&str>) -> Option<String> {
        let quote = quote?;
        let (HoverField::Value(sockets), HoverField::Value(slots)) = (hover.sockets, &hover.socket_items) else {
            return None;
        };
        let mut letters = String::new();
        let mut filled = 0;
        for slot in slots {
            let filler = match slot {
                HoverSocketSlot::Empty => continue,
                HoverSocketSlot::Unknown => return None,
                HoverSocketSlot::Filled(filler) => filler,
            };
            filled += 1;
            let entry = self.entry(self.items.get(&filler.id)?)?;
            if entry.type_chain.is_empty() {
                return None;
            }
            if entry.is_type("rune") {
                letters.push_str(entry.rune_letter.as_deref()?);
            }
        }
        (filled == sockets.filled && !letters.is_empty()).then(|| format!("{quote}{letters}{quote}"))
    }

    /// One socket filler: its name and HD picture resolved like a bag item's ([`Self::label_and_art`]); without a
    /// base code or catalog row it keeps its id, no name and no picture.
    fn socket_item(&self, child: &LiveItem, notes: &mut Vec<String>) -> HoverSocketItem {
        let catalog = self.catalog.as_deref();
        match catalog.zip(child.code.as_ref()).and_then(|(c, code)| Some((c, c.resolve(code)?))) {
            Some((catalog, entry)) => {
                let Named { label, art, classic_art, .. } = self.label_and_art(catalog, entry, child, notes);
                HoverSocketItem { id: child.id, label, art, classic_art }
            }
            None => {
                notes.push(format!("socketed item {}: base code or catalog row unknown, no name or picture", child.id));
                HoverSocketItem { id: child.id, label: String::new(), art: None, classic_art: None }
            }
        }
    }

    /// The character's belt for the HUD, resolved like [`LiveItems::view`] (same catalog, same name and picture
    /// rules, same instance fields), cached until the next change. `equipped` is the base code of the
    /// character's item at body location 8 (the window reads its box count from the installed tables); items are
    /// the character's belt items by slot. An item without a base code or catalog row is left out with a note.
    pub fn belt_view(&mut self) -> Arc<BeltView> {
        if let Some((rev, view)) = &self.belt_view
            && *rev == self.revision
        {
            return view.clone();
        }
        let mut notes = Vec::new();
        let equipped = self
            .items
            .values()
            .filter(|i| i.place == Place::Equipped(BELT_BODY_LOC) && self.is_local(i))
            .min_by_key(|i| i.id)
            .and_then(|i| i.code.as_ref())
            .map(|c| c.as_str().to_owned());
        let mut items = Vec::new();
        let mut tips = Vec::new(); // The belt items' descriptions (`ui::belt_tip`)
        for (slot, item) in self.belt() {
            let id = item.id;
            let Some(code) = item.code.as_ref() else {
                notes.push(format!("belt item {id}: not drawn, base code unknown"));
                continue;
            };
            let Some(catalog) = self.catalog.as_deref() else {
                notes.push("items not drawn: no installed item catalog".to_owned());
                continue;
            };
            let Some(entry) = catalog.resolve(code) else {
                notes.push(format!("item code {}: no row in the installed item tables", code.as_str()));
                continue;
            };
            let Named { label, art, classic_art, .. } = self.label_and_art(catalog, entry, item, &mut notes);
            items.push(BeltItemView { id, slot, label, art, classic_art });
            // The inventory's item view of the belt item (`ui::belt_tip`, its location unused)
            tips.extend(self.resolve_view(item, Location::Bag { column: slot % 4, row: slot / 4 }, &mut notes));
        }
        for note in notes {
            self.note(note);
        }
        let view = Arc::new(BeltView { equipped, items, tips }); // Tips
        self.belt_view = Some((self.revision, view.clone()));
        view
    }

    /// S2C 0x92 clears a unit's inventory, including worn items, charms and socketed children.
    /// Trade rollback sends restored items as new units, so discard old ids first. Include 0x9C
    /// items for the local player. For other units, match the owner in 0x9D.
    pub fn clear_unit_inventory(&mut self, unit_type: u8, unit_id: u32) {
        let local = unit_type == UNIT_PLAYER && self.player_id == Some(unit_id);
        if local {
            self.bag_removals.clear();
        }
        let ids: Vec<u32> = self
            .items
            .values()
            .filter(|i| match i.holder {
                Holder::Own => local,
                Holder::Unit { unit_type: t, unit_id: id } => t == unit_type && id == unit_id,
                _ => false,
            })
            .map(|i| i.id)
            .collect();
        if ids.is_empty() {
            return;
        }
        self.close_socket_refresh();
        for id in ids {
            self.remove_unit(id);
        }
    }

    /// Removes any local item still held at `Place::Cursor` when `S2C 0x42 ClearCursor`
    /// arrives for the local player (e.g. after `C2S 0x61 0` equips the cursor item onto a hireling).
    pub fn clear_cursor(&mut self) {
        let ids: Vec<u32> = self.items.values()
            .filter(|i| i.place == Place::Cursor && self.is_local(i))
            .map(|i| i.id)
            .collect();
        for id in ids {
            self.remove(id);
        }
    }

    // Ungated for the bin tests (d2r_client_core split: cfg(test) is per crate).
    #[doc(hidden)]
    pub fn cursor_view(&mut self) -> Option<CursorItemView> {
        let item = self.cursor()?.id;
        self.confirmed_cursor_view(cmd::Cursor::Holding(ItemGuid(item)))
    }

    /// Resolve the window's cursor picture for the item confirmed by the request guard. A swap can report the
    /// displaced item on the cursor before it reports the old cursor item's new cell. The guard still knows the
    /// single cursor id in that interval. An unresolved item keeps its id without guessing its size or art.
    pub fn confirmed_cursor_view(&mut self, cursor: cmd::Cursor) -> Option<CursorItemView> {
        let cmd::Cursor::Holding(ItemGuid(id)) = cursor else { return None };
        let mut notes = Vec::new();
        // The location is unused for the picture at the pointer.
        let view = self.get(id)
            .filter(|item| item.place == Place::Cursor && self.is_local(item))
            .and_then(|item| self.resolve_view(item, Location::Bag { column: 0, row: 0 }, &mut notes));
        let view = match view {
            Some(v) => {
                let ethereal = v.hover.ethereal == Some(true);
                let quantity = match v.hover.quantity {
                    HoverField::Value(c) if c.current >= 0 => u32::try_from(c.current).ok(),
                    _ => None,
                };
                CursorItemView { id, label: v.label, size: Some(v.size), art: v.art, classic_art: v.classic_art, ethereal, quantity }
            }
            None => CursorItemView { id, label: String::new(), size: None, art: None, classic_art: None, ethereal: false, quantity: None },
        };
        for note in notes {
            self.note(note);
        }
        Some(view)
    }

    /// Display name and HD picture of one item instance: the catalog's per-instance picture (quality, unique /
    /// set record, graphic index); the record's name for an identified unique / set, else the catalog's instance
    /// name (magic / rare / crafted / runeword / superior / low quality, only when every part resolved; PROVISIONAL
    /// when composed by an unverified rule), else the base row's name with a [`NameStatus`] that says why
    /// it is not final; an ear's or personalized item's owner through the installed owner formats. A
    /// picture not in storage is `None` with a note. `base_name` is the localized base name drawn under a record,
    /// rare, crafted or runeword name.
    fn matched_runeword_name(
        &self,
        catalog: &ItemCatalog,
        entry: &ItemEntry,
        item: &LiveItem,
    ) -> Option<(String, Option<String>)> {
        if !item.flags.is_some_and(|f| f.has(ItemFlags::RUNEWORD)) || !self.socket_children_current(item.id) {
            return None;
        }
        let fillers = self.socketed(item.id);
        let filler_codes: Vec<&ItemCode> = fillers.iter().map(|child| child.code.as_ref()).collect::<Option<Vec<_>>>()?;
        let socket_total = match &item.tail {
            InstanceTail::Decoded { item_level, tail: ItemTail { sockets: TailField::Value(wire), .. }, .. } => {
                entry.socket_total(*wire, *item_level).unwrap_or(*wire)
            }
            InstanceTail::Decoded { sockets_filled, .. } if *sockets_filled > 0 => *sockets_filled,
            _ => return None,
        };
        let recipe = catalog.match_runeword(entry, socket_total, &filler_codes)?;
        Some((recipe.display_name()?.to_owned(), entry.display_name.clone()))
    }

    fn label_and_art(
        &self,
        catalog: &ItemCatalog,
        entry: &ItemEntry,
        item: &LiveItem,
        notes: &mut Vec<String>,
    ) -> Named {
        let id = item.id;
        let code = &entry.code;
        let wire = ItemWire {
            id: Some(ServerItemId(id)),
            code: Some(code.clone()),
            quality: item.quality.map(quality_number),
            gfx_index: item.inv_gfx.or_else(|| {
                (gamble_icon_on() && item.flags.is_some_and(|f| f.gamble())).then_some(0)
            }),
            row: item.quality_row,
        };
        let picked = catalog.packet_icon(entry, &wire);
        let art = picked.icon.hd.path().map(str::to_owned).or_else(|| {
            if picked.row.is_none() {
                return None;
            }
            let base_wire = ItemWire {
                id: wire.id,
                code: wire.code.clone(),
                quality: None,
                gfx_index: wire.gfx_index,
                row: WireRow::NotDecoded,
            };
            catalog
                .packet_icon(entry, &base_wire)
                .icon
                .hd
                .path()
                .or_else(|| wire.gfx_index.and_then(|_| entry.base_icon.hd.path()))
                .map(str::to_owned)
        });
        let classic_art = picked.icon.classic.path().map(str::to_owned);
        if art.is_none() {
            notes.push(format!("item code {}: HD picture UNRESOLVED ({})", code.as_str(), picked.note));
        }
        let label = entry.display_name.clone().unwrap_or_else(|| {
            notes.push(format!("item code {}: name key {} UNRESOLVED", code.as_str(), entry.name_key));
            if entry.row_name.is_empty() { code.as_str().to_owned() } else { entry.row_name.clone() }
        });
        let base_known = entry.display_name.is_some();
        let (label, base_name, status) = if matches!(item.quality, Some(ItemQuality::Unique | ItemQuality::Set)) {
            // An identified unique / set shows its record's name; without a string the base name stays.
            match picked.row.and_then(|(kind, row)| catalog.quality_row(kind, row)) {
                Some(row) => match row.display_name.clone() {
                    Some(name) => (name, entry.display_name.clone(), NameStatus::Final),
                    None => {
                        notes.push(format!("item {id}: {:?} row {} name key {:?} UNRESOLVED", row.kind, row.id, row.index));
                        (label, None, NameStatus::Unresolved)
                    }
                },
                None => {
                    let status = match item.quality_row {
                        // As in names_of, a later identification flag does not supply the missing name.
                        WireRow::NotSent if item.flags.is_some_and(|f| f.identified()) => NameStatus::NotDecoded,
                        WireRow::NotSent => NameStatus::Unidentified,
                        WireRow::NotDecoded => NameStatus::NotDecoded,
                        WireRow::NoRow | WireRow::Row(_) => {
                            notes.push(format!("item {id}: record name UNRESOLVED, base name shown ({})", picked.note));
                            NameStatus::Unresolved
                        }
                    };
                    (label, None, status)
                }
            }
        } else {
            match catalog.instance_name(entry, names_of(item), runeword_of(item)) {
                InstanceName::Final { name, base_name, .. } => (name, base_name, NameStatus::Final),
                InstanceName::Provisional { name, base_name, note } => {
                    notes.push(format!("item {id}: name PROVISIONAL ({note})"));
                    (name, base_name, NameStatus::Provisional)
                }
                InstanceName::Base if base_known => (label, None, NameStatus::Final),
                InstanceName::Base => (label, None, NameStatus::Unresolved),
                InstanceName::Unidentified => (label, None, NameStatus::Unidentified),
                InstanceName::NotDecoded => (label, None, NameStatus::NotDecoded),
                InstanceName::Unresolved(why) => {
                    if let Some((name, base_name)) = self.matched_runeword_name(catalog, entry, item) {
                        (name, base_name, NameStatus::Final)
                    } else {
                        notes.push(format!("item {id}: name UNRESOLVED, base name shown ({why})"));
                        (label, None, NameStatus::Unresolved)
                    }
                }
            }
        };
        let base_name = base_name.filter(|b| *b != label);
        // Ears and personalized items: the owner's name through the installed owner formats (`ItemCatalog::ear_name`,
        // `ItemCatalog::personalized_name`); a name not decoded keeps the label NotDecoded, never the old owner's.
        let (label, status) = if item.flags.is_some_and(|f| f.ear()) {
            match &item.ear_name {
                Some(owner) => match catalog.ear_name(entry, owner) {
                    InstanceName::Final { name, .. } => (name, NameStatus::Final),
                    InstanceName::Provisional { name, note, .. } => {
                        notes.push(format!("item {id}: name PROVISIONAL ({note})"));
                        (name, NameStatus::Provisional)
                    }
                    other => {
                        notes.push(format!("item {id}: ear name UNRESOLVED, owner shown in brackets ({other:?})"));
                        (format!("{label} ({})", String::from_utf8_lossy(owner)), NameStatus::Unresolved)
                    }
                },
                None => (label, NameStatus::NotDecoded),
            }
        } else if matches!(status, NameStatus::Final | NameStatus::Provisional) && item.flags.is_some_and(|f| f.has(ItemFlags::PERSONALIZED)) {
            match &item.personal_name {
                Some(owner) => match catalog.personalized_name(owner, &label) {
                    Ok((line, note)) => {
                        notes.push(format!("item {id}: name PROVISIONAL ({note})"));
                        (line, NameStatus::Provisional)
                    }
                    Err(why) => {
                        notes.push(format!("item {id}: personalized name UNRESOLVED, name without the owner shown ({why})"));
                        (label, NameStatus::Unresolved)
                    }
                },
                None => (label, NameStatus::NotDecoded),
            }
        } else {
            (label, status)
        };
        Named { label, art, classic_art, base_name, status }
    }

    /// Checks a panel move against the published state and returns the commands that perform it, in order. The
    /// network controller sends each one only after the previous one was confirmed (the item reached the
    /// server cursor, the swap was answered). Nothing is sent or remembered here.
    ///
    /// - Bag or body location -> bag cell: pick up (0x19 / 0x1C), place (0x18, inventory page).
    /// - -> empty body location: pick up, equip (0x1A).
    /// - -> occupied body location: pick up and swap (0x1D). The server's 0x9D moves the old item
    ///   to the cursor for the next panel click.
    /// - -> bag footprint over exactly one other own bag item ([`LiveItems::bag_swap_partner`]): pick up, then 0x1F at
    ///   the cell. That item stays on the server's cursor (the server's swap leaves it there, `plan_place_cursor`);
    ///   the next panel click places it.
    pub fn plan_move(&self, request: MoveRequest) -> Result<Vec<ItemCommand>, MoveRejected> {
        let item = self.items.get(&request.item_id).ok_or(MoveRejected::UnknownItem)?;
        if !self.is_local(item) {
            return Err(MoveRejected::NotTheCharacters);
        }
        if self.panel_location(item) != Some(request.from) {
            return Err(MoveRejected::Stale);
        }
        if let Some(cursor) = self.cursor() {
            return Err(MoveRejected::CursorBusy(cursor.id));
        }
        if request.from == request.to {
            return Err(MoveRejected::SameLocation);
        }
        let id = request.item_id;
        let guid = ItemGuid(id);
        let slot = |b: u8| cmd::BodyLoc::from_raw(b.into()).ok_or(MoveRejected::NoSuchSlot(b));
        let place = |item: u32, column: u8, row: u8| ItemCommand::PlaceCursorItem {
            item: ItemGuid(item),
            cell: GridCell { x: column.into(), y: row.into() },
            page: StoragePage::Inventory,
        };
        let mut steps = vec![match request.from {
            Location::Bag { .. } => ItemCommand::PickUpStoredItem { item: guid },
            Location::Equipment(b) => ItemCommand::UnequipToCursor { loc: slot(b)? },
        }];
        match request.to {
            Location::Bag { column, row } => {
                let size = self.size_of(item).ok_or(MoveRejected::UnknownSize)?;
                match self.check_bag_fit(size, column, row, &[id]) {
                    Ok(()) => steps.push(place(id, column, row)),
                    Err(why) => {
                        let stored = self.bag_swap_partner(size, column, row, id).ok_or(why)?;
                        let cell = GridCell { x: column.into(), y: row.into() };
                        steps.push(ItemCommand::SwapCursorWithStored { cursor: guid, stored: ItemGuid(stored), cell });
                    }
                }
            }
            Location::Equipment(b) => {
                if !PANEL_BODY_LOCS.contains(&b) {
                    return Err(MoveRejected::NoSuchSlot(b));
                }
                let loc = slot(b)?;
                steps.push(match self.occupant(Location::Equipment(b)) {
                    None => ItemCommand::EquipCursorItem { item: guid, loc },
                    // items +: the displaced item always stays on the server's cursor
                    // (matching retail D2/D2R even when a smaller bag item swaps a larger equipped item).
                    Some(_) => ItemCommand::SwapCursorWithBody { item: guid, loc },
                });
            }
        }
        Ok(steps)
    }

    /// A command that puts the character's cursor item back at the first free bag cell in reading order, when one
    /// fits (after a refused or timed-out step left it on the cursor).
    pub fn return_cursor(&self) -> Option<ItemCommand> {
        let cursor = self.cursor()?;
        let size = self.size_of(cursor)?;
        let id = cursor.id;
        (0..self.bag[1]).flat_map(|y| (0..self.bag[0]).map(move |x| (x, y))).find_map(|(x, y)| {
            self.check_bag_fit(size, x, y, &[id]).ok()?;
            Some(ItemCommand::PlaceCursorItem {
                item: ItemGuid(id),
                cell: GridCell { x: x.into(), y: y.into() },
                page: StoragePage::Inventory,
            })
        })
    }

    /// Checks placing the character's server cursor item at a panel location (a click while the server holds it)
    /// and returns the one command. `item_id` is the cursor item the window recorded from the published snapshot.
    /// Nothing is sent or remembered here; the sequencer's guard checks the confirmed cursor again.
    ///
    /// - The cursor must hold exactly that item of the local player ([`LiveItems::cursor`]): an empty cursor or
    ///   another player's item is refused, another cursor item is [`MoveRejected::Stale`].
    /// - Bag cell: the catalog footprint inside the bag, overlapping no other own bag item -> 0x18 (inventory page).
    ///   A failed 0x18 aborts the client (`inventory_actions` module note), so it is checked first.
    /// - Bag cell over exactly one own bag item, with every own bag item's footprint known -> 0x1F (that item comes to
    ///   the cursor). The server takes the stored item onto the cursor first, then places the cursor item at the cell
    ///   on the stored item's page, and refuses the swap when that place fails, so the fit without that item is
    ///   checked first. Two or more items, or an own bag item without a footprint, keep it local.
    /// - Body location 1..=10: empty -> 0x1A; occupied -> 0x1D (the old item comes to the cursor). The body fit and
    ///   the equip requirements are the sequencer's gate and the server's (silent) checks.
    /// - Not planned: the Expansion switch slots (outside the server's 1..10 for these commands).
    pub fn plan_place_cursor(&self, item_id: u32, to: Location) -> Result<ItemCommand, MoveRejected> {
        let Some(cursor) = self.cursor() else {
            return Err(match self.items.get(&item_id) {
                Some(item) if !self.is_local(item) => MoveRejected::NotTheCharacters,
                _ => MoveRejected::UnknownItem,
            });
        };
        if cursor.id != item_id {
            return Err(MoveRejected::Stale);
        }
        let item = ItemGuid(item_id);
        match to {
            Location::Bag { column, row } => {
                let size = self.size_of(cursor).ok_or(MoveRejected::UnknownSize)?;
                let cell = GridCell { x: column.into(), y: row.into() };
                match self.check_bag_fit(size, column, row, &[item_id]) {
                    Ok(()) => Ok(ItemCommand::PlaceCursorItem { item, cell, page: StoragePage::Inventory }),
                    // Exactly one own bag item under the footprint, every bag footprint known: 0x1F (doc above).
                    Err(why) => match self.bag_swap_partner(size, column, row, item_id) {
                        Some(stored) => Ok(ItemCommand::SwapCursorWithStored { cursor: item, stored: ItemGuid(stored), cell }),
                        None => Err(why),
                    },
                }
            }
            Location::Equipment(b) => {
                if !PANEL_BODY_LOCS.contains(&b) {
                    return Err(MoveRejected::NoSuchSlot(b));
                }
                let loc = cmd::BodyLoc::from_raw(b.into()).ok_or(MoveRejected::NoSuchSlot(b))?;
                Ok(match self.occupant(Location::Equipment(b)) {
                    None => ItemCommand::EquipCursorItem { item, loc },
                    Some(_) => ItemCommand::SwapCursorWithBody { item, loc },
                })
            }
        }
    }

    /// The local item at a panel location (the lowest id when several claim it).
    pub(crate) fn occupant_of(&self, location: Location) -> Option<u32> {
        self.occupant(location)
    }

    /// Before 0x1E, check whether `id` fits in the bag after `ignore` leaves it.
    /// Return None if a footprint is unknown.
    pub(crate) fn bag_has_room_for(&self, id: u32, ignore: u32) -> Option<bool> {
        let size = self.size_of(self.items.get(&id)?)?;
        if !self.bag_sizes_known() {
            return None;
        }
        Some((0..self.bag[1]).any(|y| (0..self.bag[0]).any(|x| self.check_bag_fit(size, x, y, &[id, ignore]).is_ok())))
    }

    fn occupant(&self, location: Location) -> Option<u32> {
        let mut ids: Vec<u32> = self
            .items
            .values()
            .filter(|i| self.panel_location(i) == Some(location))
            .map(|i| i.id)
            .collect();
        ids.sort_unstable();
        ids.first().copied()
    }

    /// The 0x1F partner of a `size` footprint at (x, y) for the item `moving` (`plan_place_cursor`, `plan_move`): the
    /// one other own bag item it overlaps, when it overlaps exactly one, fits the bag without it and every own bag item's
    /// footprint is known (a failed 0x1F aborts the client).
    pub(crate) fn bag_swap_partner(&self, size: [u8; 2], x: u8, y: u8, moving: u32) -> Option<u32> {
        match self.check_bag_fit(size, x, y, &[moving]) {
            Err(MoveRejected::Overlaps(other)) if self.check_bag_fit(size, x, y, &[moving, other]).is_ok() && self.bag_sizes_known() => {
                Some(other)
            }
            _ => None,
        }
    }

    /// Whether every own bag item has a catalog footprint (a 0x1F swap is planned only then, `bag_swap_partner`).
    fn bag_sizes_known(&self) -> bool {
        self.items
            .values()
            .filter(|i| matches!(self.panel_location(i), Some(Location::Bag { .. })))
            .all(|i| self.size_of(i).is_some())
    }

    /// A `size` footprint at (x, y) inside the bag, overlapping none of the character's bag items except `ignore`.
    pub(crate) fn check_bag_fit(&self, size: [u8; 2], x: u8, y: u8, ignore: &[u32]) -> Result<(), MoveRejected> {
        let (right, bottom) = (u16::from(x) + u16::from(size[0]), u16::from(y) + u16::from(size[1]));
        if right > u16::from(self.bag[0]) || bottom > u16::from(self.bag[1]) {
            return Err(MoveRejected::OutOfBag);
        }
        let mut ids: Vec<u32> = self.items.keys().copied().filter(|id| !ignore.contains(id)).collect();
        ids.sort_unstable();
        for other in ids {
            let item = &self.items[&other];
            let Some(Location::Bag { column, row }) = self.panel_location(item) else { continue };
            // An item without a known footprint blocks its own cell at least.
            let s = self.size_of(item).unwrap_or([1, 1]);
            let overlap_x = u16::from(x) < u16::from(column) + u16::from(s[0]) && u16::from(column) < right;
            let overlap_y = u16::from(y) < u16::from(row) + u16::from(s[1]) && u16::from(row) < bottom;
            if overlap_x && overlap_y {
                return Err(MoveRejected::Overlaps(other));
            }
        }
        Ok(())
    }
}

/// Wire page ids of the extra pages; the page field holds `page + 1`, so id 5 decodes as `InvPage::Belt` and 6 as `Other(6)`.
const EXTRA_PAGE_IDS: [u8; 2] = [5, 6];

/// The flags kept for an item at `place`. On an equipped item 1.14d's 0x8 (`ItemFlags::DELETED`) only tells the
/// client to leave the cursor alone: the server sets it on a worn stack that could not take the whole cursor stack
/// and on an item equipped by a body swap. The item is still worn, so the flag is not kept there.
fn kept_flags(flags: ItemFlags, place: Place, d2r: bool) -> ItemFlags {
    if !d2r && matches!(place, Place::Equipped(_)) { ItemFlags(flags.0 & !ItemFlags::DELETED) } else { flags }
}

fn place_of(packet: &ItemPacket, shop: bool) -> Option<Place> {
    let mode = packet.item.mode?;
    let location = packet.item.location?;
    Some(match (mode, location) {
        (_, ItemLocation::Ground { x, y }) => Place::Ground { x, y },
        (ItemMode::OnCursor, _) => Place::Cursor,
        (ItemMode::Socketed, _) => match packet.owner {
            Some(owner) if owner.unit_type == UNIT_ITEM && !owner.is_none() => Place::Socket { parent: owner.unit_id },
            _ => Place::Unplaced,
        },
        (ItemMode::Equip, ItemLocation::Stored { body_loc, .. }) => match body_loc.raw() {
            b @ 1..=12 => Place::Equipped(b),
            _ => Place::Unplaced,
        },
        (ItemMode::InBelt, ItemLocation::Stored { x, .. }) => Place::Belt(x),
        (ItemMode::Stored, ItemLocation::Stored { x, y, .. }) if shop => Place::Shop { x, y },
        (ItemMode::Stored, ItemLocation::Stored { x, y, page, .. }) => match page {
            Some(InvPage::Inventory) => Place::Bag { x, y },
            Some(InvPage::Cube) => Place::Cube { x, y },
            Some(InvPage::Stash) => Place::Stash { x, y },
            Some(InvPage::Trade) => Place::Trade { x, y },
            Some(InvPage::TradeOffer) => Place::TradeOffer { x, y }, // Partner's trade grid.
            Some(InvPage::Belt) => Place::Extra { page: EXTRA_PAGE_IDS[0], x, y },
            Some(InvPage::Other(page)) if page == EXTRA_PAGE_IDS[1] => Place::Extra { page, x, y },
            _ => Place::Unplaced,
        },
        _ => Place::Unplaced,
    })
}

fn transition_kind(action: ItemAction, from: Option<Place>, to: Place) -> Option<TransitionKind> {
    use TransitionKind::*;
    let stored = |p: Place| {
        matches!(p, Place::Bag { .. } | Place::Extra { .. } | Place::Cube { .. } | Place::Stash { .. } | Place::Trade { .. } | Place::TradeOffer { .. })
    };
    Some(match (from, to) {
        (None, Place::Ground { .. }) if action == ItemAction::AddToGround => Appeared,
        (None, Place::Ground { .. }) => Seen,
        (Some(Place::Ground { .. }), Place::Cursor) => PickedUp,
        (Some(Place::Cursor), Place::Ground { .. }) => Dropped,
        (Some(f), t) if f == t => return None,
        (_, Place::Equipped(_)) => Equipped,
        (Some(Place::Equipped(_)), Place::Cursor) => Unequipped,
        (_, Place::Belt(_)) => ToBelt,
        (_, Place::Cursor) => ToCursor,
        (_, Place::Socket { .. }) => Socketed,
        (_, t) if stored(t) => Stored,
        (_, Place::Ground { .. }) => Dropped,
        _ => Moved,
    })
}

/// Hover facts the packets decoded for one item; from the tables only the localized base name, the socket clamp
/// and the base maximum stack.
/// - quality: the complete header's quality (`None` for compact items and before a complete packet);
/// - identified, ethereal and socketed flags, or `None` until received,
/// - sockets / durability / quantity: [`tail_hover`];
/// - stats: [`hover_stats`];
/// - name: whether the label is the final name ([`LiveItems::label_and_art`]).
fn hover_of(
    item: &LiveItem,
    entry: &ItemEntry,
    live: &LiveItems,
    base_name: Option<String>,
    name: NameStatus,
    notes: &mut Vec<String>,
) -> ItemHover {
    let (sockets, durability, quantity) = tail_hover(item, entry, live, notes);
    let base_code = Some(entry.code.as_str().to_owned());
    let armor_base_code = (entry.table == d2r_assets::item_catalog::ItemTable::Armor).then(|| entry.code.as_str().to_owned());
    let armor_base_defense = match &item.tail {
        InstanceTail::Decoded { tail, .. } if armor_base_code.is_some() => tail.armor_class.value(),
        _ => None,
    };
    ItemHover {
        name,
        item_level: match &item.tail {
            InstanceTail::Decoded { item_level, .. } => Some(*item_level),
            InstanceTail::Compact => None,
            InstanceTail::NotDecoded | InstanceTail::Unresolved(_) => live.header_levels.get(&item.id)
                .and_then(|&(spawn, level)| (spawn == item.spawn).then_some(level)),
        },
        quality: item.quality.map(|q| match q {
            ItemQuality::Inferior => HoverQuality::Inferior,
            ItemQuality::Normal => HoverQuality::Normal,
            ItemQuality::Superior => HoverQuality::Superior,
            ItemQuality::Magic => HoverQuality::Magic,
            ItemQuality::Set => HoverQuality::Set,
            ItemQuality::Rare => HoverQuality::Rare,
            ItemQuality::Unique => HoverQuality::Unique,
            ItemQuality::Crafted => HoverQuality::Crafted,
            ItemQuality::Tempered => HoverQuality::Tempered,
            ItemQuality::Other(raw) => HoverQuality::Other(raw),
        }),
        base_name,
        base_code,
        armor_base_code,
        armor_base_defense,
        weapon_damage: Default::default(),
        one_hand_enhanced: [false; 2],
        identified: item.flags.map(|f| f.identified()),
        ethereal: item.flags.map(|f| f.ethereal()),
        broken: item.flags.map(|f| f.has(ItemFlags::BROKEN)),
        title_rule: entry.title_rule,
        quest_difficulty: item.compact_quest_difficulty.value(),
        socketed: item.flags.map(|f| f.socketed()),
        // Title colour facts (`d2r_ui::item_title`); an empty type chain = itemtypes.txt not read.
        runeword: item.flags.map(|f| f.has(ItemFlags::RUNEWORD)),
        rune: (!entry.type_chain.is_empty()).then(|| entry.is_type("rune")),
        event_item: entry.event_item,
        sockets,
        durability,
        quantity,
        stats: hover_stats(item),
        // Needs the live fillers: set by `LiveItems::resolve_view`.
        socket_items: HoverField::Unknown,
        socket_properties: HoverField::Unknown,
        poison_receipt: false,
        rune_letters: None,
        ear_owner: item.ear_owner,
        set_membership: None,
        affixes: hover_affixes(item, live),
    }
}

/// The affix slots of an identified magic, rare or crafted item, once its quality data arrived.
fn hover_affixes(item: &LiveItem, live: &LiveItems) -> Option<HoverAffixes> {
    if !item.flags?.identified() {
        return None;
    }
    match (item.quality?, item.names) {
        (ItemQuality::Magic, WireNames::Magic { prefix, suffix }) => Some(HoverAffixes { prefixes: [prefix, 0, 0], suffixes: [suffix, 0, 0] }),
        (ItemQuality::Rare | ItemQuality::Crafted, _) => {
            let (_, slots) = live.affix_slots.get(&item.id).filter(|s| s.0 == item.spawn)?;
            Some(HoverAffixes { prefixes: slots.map(|s| s.0.unwrap_or(0)), suffixes: slots.map(|s| s.1.unwrap_or(0)) })
        }
        _ => None,
    }
}

/// The item's own stat lists for the tooltip's property lines (`ItemHover::stats`): the lists as read, values in save
/// units. A stop keeps the stats read before it (`complete` false: the property lines end with their incomplete
/// marker); complete lists followed by more than byte padding were read out of step and give `Unknown`. `Absent`
/// for a compact or unidentified item. Totals use [`LiveItem::own_stats`], which takes complete lists only.
fn hover_stats(item: &LiveItem) -> HoverField<HoverStatLists> {
    let stats = match &item.tail {
        InstanceTail::Compact => return HoverField::Absent,
        InstanceTail::Decoded { tail, stats, .. } => match tail.stat_lists {
            StatLists::NotSent => return HoverField::Absent,
            StatLists::Empty => return HoverField::Value(HoverStatLists { complete: true, ..HoverStatLists::default() }),
            StatLists::Present => stats,
            StatLists::NotDecoded => return HoverField::Unknown,
        },
        InstanceTail::NotDecoded | InstanceTail::Unresolved(_) => return HoverField::Unknown,
    };
    if stats.lists.is_empty() || (stats.complete() && !lists_trusted(stats)) {
        return HoverField::Unknown;
    }
    let hover = |l: &d2_items::item_stats::StatList| -> Vec<HoverStat> {
        l.stats.iter().map(|s| HoverStat { id: s.id, param: s.param, value: s.value }).collect()
    };
    let mut out = HoverStatLists::default();
    for list in &stats.lists {
        match list.kind {
            StatListKind::Base => out.base = hover(list),
            StatListKind::Runeword => out.runeword = hover(list),
            StatListKind::Set(bit) => out.sets.push((bit, hover(list))),
        }
    }
    out.complete = lists_trusted(stats);
    HoverField::Value(out)
}

/// Socket total and filled count, durability and quantity from the item's [`InstanceTail`]:
/// - sockets (flag socketed): the written count through the reader's clamp (`ItemEntry::socket_total`, item level
///   from the complete header) and the header's filled count; `None` for an item without the flag;
/// - durability (`armo` / `weap`): current and maximum. Check `nodurability`, `durability`, a zero
///   maximum and `item_indesctructible` before showing the line. Tooltip parity is unverified.
/// - quantity (`stackable`): current count and total maximum stack,
/// - a maximum is final when no stat list follows, or when every list is complete and the totals of
///   [`item_total`] resolve; else it is the base value (`max_final` false, not drawn) with a note. `Unknown` for
///   anything not decoded or not resolvable.
fn tail_hover(
    item: &LiveItem,
    entry: &ItemEntry,
    live: &LiveItems,
    notes: &mut Vec<String>,
) -> (HoverField<HoverSockets>, HoverField<HoverCount>, HoverField<HoverCount>) {
    let id = item.id;
    let (item_level, sockets_filled, tail, stats) = match &item.tail {
        InstanceTail::Decoded { item_level, sockets_filled, tail, stats } => (*item_level, *sockets_filled, *tail, stats),
        InstanceTail::Compact => {
            // A compact stackable item's amount is table-dependent data this client does not decode.
            let quantity = if entry.stackable == Some(false) { HoverField::Absent } else { HoverField::Unknown };
            return (HoverField::Absent, HoverField::Absent, quantity);
        }
        InstanceTail::NotDecoded | InstanceTail::Unresolved(_) => {
            let sockets = if item.flags.is_some_and(|f| !f.socketed()) { HoverField::Absent } else { HoverField::Unknown };
            return (sockets, HoverField::Unknown, HoverField::Unknown);
        }
    };
    if let Some(stop) = tail.stop {
        notes.push(format!("item {id}: fields after the name decoded only up to {stop:?}"));
    }
    let tables = live.stat_tables.as_ref();
    let total = |stat: TotalStat, base: i64| item_total(stats, tail.stat_lists, tables, stat, base);
    let sockets = match tail.sockets {
        TailField::Absent => HoverField::Absent,
        TailField::NotDecoded => HoverField::Unknown,
        TailField::Value(wire) => match entry.socket_total(wire, item_level) {
            Some(total) => HoverField::Value(HoverSockets { total, filled: sockets_filled }),
            None => {
                notes.push(format!("item {id}: socket total UNRESOLVED (inventory size, itemtypes socket columns or gemsockets missing)"));
                HoverField::Unknown
            }
        },
    };
    // Capacity alone contributes no stats. Require agreement with the raw count because
    // socket_total clamps zero and excess counts to fit the item and its level.
    let sockets_clear = sockets_filled == 0 && item.flags.is_some_and(|flags| match (flags.socketed(), tail.sockets, sockets) {
        (false, TailField::Absent, HoverField::Absent) => true,
        (true, TailField::Value(raw), HoverField::Value(slot)) => raw > 0 && raw == slot.total,
        _ => false,
    });
    let durability = match tail.durability {
        TailField::Absent | TailField::Value(WireDurability { current: None, .. }) => HoverField::Absent,
        TailField::NotDecoded => HoverField::Unknown,
        TailField::Value(WireDurability { max, current: Some(current) }) => match entry.durability_row {
            None => {
                notes.push(format!("item {id}: durability UNRESOLVED (no readable items nodurability / durability cell)"));
                HoverField::Unknown
            }
            Some(false) => HoverField::Absent,
            Some(true) => match (hover_max_durability(live, item, stats, &tail, sockets_clear, max, current), total(TotalStat::Indestructible, 0)) {
                (Ok(max), _) if max <= 0 => HoverField::Absent,
                (Ok(_), Ok(indestructible)) if indestructible > 0 => HoverField::Absent,
                (Ok(max), Ok(_)) => HoverField::Value(HoverCount { current, max, max_final: true }),
                (Err(why), _) | (_, Err(why)) => {
                    notes.push(format!("item {id}: maximum durability not final ({why})"));
                    HoverField::Value(HoverCount { current, max, max_final: false })
                }
            },
        },
    };
    let quantity = match tail.quantity {
        TailField::Absent => HoverField::Absent,
        TailField::NotDecoded => HoverField::Unknown,
        TailField::Value(current) => match entry.max_stack.map(i64::from) {
            Some(max) => match total(TotalStat::ExtraStack, 0) {
                Ok(extra) => HoverField::Value(HoverCount { current: i64::from(current), max: max + extra, max_final: true }),
                Err(why) => {
                    notes.push(format!("item {id}: maximum quantity not final ({why})"));
                    HoverField::Value(HoverCount { current: i64::from(current), max, max_final: false })
                }
            },
            None => {
                notes.push(format!("item {id}: maximum quantity UNRESOLVED (no readable maxstack)"));
                HoverField::Unknown
            }
        },
    };
    (sockets, durability, quantity)
}

fn has_durability_percent(stats: &ItemStats) -> bool {
    stats.lists.iter().any(|list| list.stats.iter().any(|s| s.id == STAT_MAXDURABILITY_PERCENT))
}

/// The base maximum plus its flat and percent stats. Socket fillers do not change an item's maximum durability.
/// Only a known server writer keeps the parent's own lists apart from its fillers and its rune word.
fn hover_max_durability(
    live: &LiveItems, item: &LiveItem, stats: &ItemStats, tail: &ItemTail, sockets_clear: bool, base: i64, current: i64,
) -> Result<i64, String> {
    let tables = live.stat_tables.as_ref();
    if !has_durability_percent(stats) {
        return item_total(stats, tail.stat_lists, tables, TotalStat::MaxDurability, base);
    }
    let unknown = || "stat 75 maximum durability operands are unconfirmed".to_owned();
    let own_lists = tables.is_some_and(|t| t.writer_widths);
    let plain = || {
        item.flags.is_some_and(|f| !f.has(ItemFlags::RUNEWORD))
            && sockets_clear && !matches!(item.holder, Holder::Parent(_))
            && live.socket_children_current(item.id) && !live.items.values().any(|child| child.holder == Holder::Parent(item.id))
    };
    if !tables.is_some_and(|t| t.durability_percent) || tail.stat_lists != StatLists::Present || !lists_trusted(stats)
        || !item.flags.is_some_and(|f| f.identified()) || !(own_lists || plain())
        || live.absolute_item_stats.get(&item.id).is_some_and(|keys| {
            keys.iter().any(|&(id, _)| matches!(id, STAT_MAXDURABILITY | STAT_MAXDURABILITY_PERCENT | STAT_ITEM_INDESCTRUCTIBLE))
        })
    {
        return Err(unknown());
    }
    let (mut flat, mut percent) = (0, 0);
    for list in &stats.lists {
        for stat in &list.stats {
            let operand = match stat.id {
                STAT_MAXDURABILITY => &mut flat,
                STAT_MAXDURABILITY_PERCENT => &mut percent,
                _ => continue,
            };
            let own = list.kind == StatListKind::Base || (own_lists && list.kind == StatListKind::Runeword);
            if !own || stat.param != 0 || stat.val_shift != 0 {
                return Err(unknown());
            }
            *operand += stat.value;
        }
    }
    let max = base + flat + base * percent / 100;
    if !(0..=max).contains(&current) { return Err(unknown()); }
    Ok(max)
}

/// The item's own total of `stat` is the sum of
/// `base` (the wire value) plus the stat in the active lists. Without stat lists (empty, or not sent for an
/// unidentified item) it is `base`. With lists it needs every list complete and the installed rows; `Err` (why) when
/// a set list carries the stat (its activation is not known here) or a stat whose itemstatcost.txt `op` targets it
/// is present (ops are not ported).
fn item_total(stats: &ItemStats, lists: StatLists, tables: Option<&StatTables>, stat: TotalStat, base: i64) -> Result<i64, String> {
    match lists {
        StatLists::Empty | StatLists::NotSent => return Ok(base),
        StatLists::NotDecoded => return Err("stat lists not decoded".to_owned()),
        StatLists::Present => {}
    }
    let tables = tables.ok_or("no installed itemstatcost.txt")?;
    let (id, name) = stat.id_name();
    if tables.defs.get(id).is_none_or(|d| d.name != name) {
        return Err(format!("itemstatcost.txt row {id} is not `{name}`"));
    }
    let ops = tables.ops[stat as usize].as_deref().ok_or("itemstatcost.txt op stat columns missing")?;
    if !lists_trusted(stats) {
        return Err(format!("stat lists decoded only up to {:?} ({:?} bits after the end)", stats.stop, stats.trailing_bits));
    }
    let mut total = base;
    for list in &stats.lists {
        for s in list.stats.iter().filter(|s| s.id == id || ops.contains(&s.id)) {
            match list.kind {
                StatListKind::Set(bit) => return Err(format!("set list {bit} carries stat {} (its activation is not known)", s.id)),
                _ if s.id != id => return Err(format!("stat {} changes `{name}` through its itemstatcost.txt op (not ported)", s.id)),
                _ => total += s.internal(),
            }
        }
    }
    Ok(total)
}

/// The normal-quality item-type facts of a base row (`char`, `body` but not `play`, `scro` / `book`, through the
/// Equiv chain).
fn normal_types(e: &ItemEntry) -> NormalTypes {
    NormalTypes {
        charm: e.is_type("char"),
        monster_body_part: e.is_type("body") && !e.is_type("play"),
        scroll_or_book: e.is_type("scro") || e.is_type("book"),
    }
}

/// Classic quality numbering, as the catalog's `ItemWire::quality` expects.
fn quality_number(q: ItemQuality) -> u8 {
    match q {
        ItemQuality::Inferior => 1,
        ItemQuality::Normal => 2,
        ItemQuality::Superior => 3,
        ItemQuality::Magic => 4,
        ItemQuality::Set => 5,
        ItemQuality::Rare => 6,
        ItemQuality::Unique => 7,
        ItemQuality::Crafted => 8,
        ItemQuality::Tempered => 9,
        ItemQuality::Other(raw) => raw,
    }
}

/// One item instance's published name ([`LiveItems::label_and_art`]).
struct Named {
    label: String,
    art: Option<String>,
    classic_art: Option<String>,
    /// The localized base name drawn under the label (unique / set / rare / crafted / runeword names).
    base_name: Option<String>,
    status: NameStatus,
}

/// The name ids of decoded quality data, in the catalog's wire numbering.
fn wire_names(data: &QualityData, quality: Option<ItemQuality>) -> WireNames {
    match *data {
        QualityData::FileIndex(index) => match quality {
            Some(q) => WireNames::FileIndex { quality: quality_number(q), index },
            None => WireNames::NotDecoded,
        },
        QualityData::Normal { .. } => WireNames::Normal,
        QualityData::Magic { affixes: Some((prefix, suffix)) } => WireNames::Magic { prefix, suffix },
        QualityData::Rare { names: Some((prefix, suffix)), .. } => WireNames::Rare { prefix: u16::from(prefix), suffix: u16::from(suffix) },
        QualityData::Tempered { names: Some((prefix, suffix)) } => WireNames::Tempered { prefix: u16::from(prefix), suffix: u16::from(suffix) },
        QualityData::Magic { affixes: None } | QualityData::Rare { names: None, .. } | QualityData::Tempered { names: None } => WireNames::NotSent,
        QualityData::Unique(QualityRow::NotSent) | QualityData::Set(QualityRow::NotSent) => WireNames::NotSent,
        QualityData::Unique(_) | QualityData::Set(_) => WireNames::QualityRow,
    }
}

/// The stored name ids, except that ids sent as "not identified" are not known once the flags say identified.
fn names_of(item: &LiveItem) -> WireNames {
    match item.names {
        WireNames::NotSent if item.flags.is_some_and(|f| f.identified()) => WireNames::NotDecoded,
        names => names,
    }
}

/// The runeword field: no flag = none; the flag with a decoded id = that id; otherwise not decoded.
fn runeword_of(item: &LiveItem) -> WireRuneword {
    match item.flags {
        Some(f) if !f.has(ItemFlags::RUNEWORD) => WireRuneword::None,
        Some(_) => item.runeword.map_or(WireRuneword::NotDecoded, WireRuneword::Id),
        None => WireRuneword::NotDecoded,
    }
}

// Compiled outside test builds too: the bin tests use its fixtures (d2r_client_core split: cfg(test) is per
// crate). Its #[test] functions are still test-only.
#[cfg_attr(not(test), allow(dead_code, unused_imports))]
#[doc(hidden)]
pub mod tests {
    //! Hand-built packets and a synthetic catalog in the installed column layout.
    use super::*;
    use d2r_assets::item_catalog::{
        ARMOR, AUTOMAGIC, CatalogFiles, ITEMS_JSON, MAGICPREFIX, MAGICSUFFIX, MISC, NAME_STRING_FILES, RAREPREFIX, RARESUFFIX, RUNES, STRING_FILES,
        UNIQUEITEMS, UNIQUES_JSON, WEAPONS,
    };
    use d2_items::items::{CompleteHeader, ItemBits, ItemCode as WireCode, ItemOwner, ItemStop, BodyLoc};
    use std::collections::HashSet;

    struct Files(HashMap<&'static str, String>, HashSet<String>);

    impl CatalogFiles for Files {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
        }
        fn contains(&self, rel: &str) -> bool {
            self.1.contains(rel)
        }
    }

    fn catalog() -> Arc<ItemCatalog> {
        let mut f = HashMap::new();
        f.insert(WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\nLong Sword\tswor\tlsd\tlsd\t2\t3\tinvlsd\n".to_owned());
        f.insert(ARMOR, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nCap\thelm\tcap\tcap\t2\t2\tinvcap\nCrown\thelm\tcrn\tcrn\t2\t2\tinvcrn\nOdd\thelm\todd\todd\t\t\tinvodd\n".to_owned());
        f.insert(MISC, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nMinor Healing Potion\thpot\thp1\thp1\t1\t1\tinvhp1\nEar\tplay\tear\tear\t1\t1\tinvear\n".to_owned());
        f.insert(ITEMS_JSON, r#"[{"hax":{"asset":"axe/hand_axe"}},{"cap":{"asset":"helmet/cap"}},{"hp1":{"asset":"potion/healing_potion_minor"}}]"#.to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"cap","enUS":"Cap"},{"Key":"hp1","enUS":"Minor Healing Potion"},{"Key":"ear","enUS":"Ear"},{"Key":"crn","enUS":"Crown"},{"Key":"The Gnasher","enUS":"The Gnasher"}]"#.to_owned());
        f.insert(UNIQUEITEMS, "index	*ID	code	invfile
The Gnasher	0	hax	invhaxgn
Nameless\t1\thax\t
".to_owned());
        f.insert(UNIQUES_JSON, r#"[{"the_gnasher":{"normal":"axe/the_gnasher","uber":"axe/the_gnasher","ultra":"axe/the_gnasher"}}]"#.to_owned());
        // Instance-name tables: suffix 1 "of Health", suffix 2 without a string, prefix 1 "Sturdy"; rare 1 "bite",
        // rare 2 "Beast"; runeword string ids 20507 (stock) and 27360 (added after 1.14d).
        f.insert(MAGICSUFFIX, "Name\nof Health\nof Apocalypse\n".to_owned());
        f.insert(MAGICPREFIX, "Name\nSturdy\n".to_owned());
        f.insert(AUTOMAGIC, "Name\n".to_owned());
        f.insert(RARESUFFIX, "name\nbite\n".to_owned());
        f.insert(RAREPREFIX, "name\nBeast\n".to_owned());
        f.insert(RUNES, "Name\nRuneword1\nRuneword171\n".to_owned());
        f.insert(
            STRING_FILES[1],
            r#"[{"id":20507,"Key":"Runeword1","enUS":"Ancients' Pledge"},{"id":27360,"Key":"Runeword171","enUS":"Bulwark"}]"#.to_owned(),
        );
        f.insert(
            STRING_FILES[2],
            r#"[{"Key":"Sturdy","enUS":"Sturdy"},{"Key":"of Health","enUS":"of Health"},{"Key":"bite","enUS":"Bite"},{"Key":"Beast","enUS":"Beast"},{"Key":"Hiquality","enUS":"Superior"}]"#.to_owned(),
        );
        f.insert(
            NAME_STRING_FILES[0],
            r#"[{"Key":"MagicFormat","enUS":"%0 %1 %2"},{"Key":"ItemNameMagicFormatPrefixOnly","enUS":"%0 %1"},{"Key":"ItemNameMagicFormatSuffixOnly","enUS":"%0 %1"},{"Key":"RareFormat","enUS":"%0 %1"},{"Key":"HiqualityFormat","enUS":"%0 %1"},{"Key":"PlayerBodyPartFormat","enUS":"%0 %1"},{"Key":"PlayerNameOnItemstring","enUS":"%s's"},{"Key":"PlayerNameOnItemstringX","enUS":"%s'"}]"#.to_owned(),
        );
        let stored = [
            "data/hd/global/ui/items/weapon/axe/hand_axe.sprite",
            "data/hd/global/ui/items/armor/helmet/cap.sprite",
            "data/hd/global/ui/items/weapon/axe/the_gnasher.sprite",
        ]
            .into_iter()
            .map(String::from)
            .collect();
        Arc::new(ItemCatalog::load(&Files(f, stored), "enUS"))
    }

    pub fn bits(flags: u32, mode: ItemMode, location: ItemLocation, base: Option<ItemBase>) -> ItemBits {
        ItemBits {
            flags: Some(ItemFlags(flags)),
            format: Some(101),
            mode: Some(mode),
            location: Some(location),
            base,
            stop: Some(ItemStop::Tables),
            ..ItemBits::default()
        }
    }

    pub fn code(c: &[u8; 4]) -> Option<ItemBase> {
        Some(ItemBase::Code(WireCode(*c)))
    }

    pub fn stored(x: u8, y: u8, page: Option<InvPage>) -> ItemLocation {
        ItemLocation::Stored { body_loc: BodyLoc::None, x, y, page }
    }

    pub(crate) fn equip(b: BodyLoc) -> ItemLocation {
        ItemLocation::Stored { body_loc: b, x: 0, y: 0, page: None }
    }

    fn world(action: ItemAction, id: u32, item: ItemBits) -> ItemPacket {
        ItemPacket { opcode: 0x9c, action, length: 0, component: 0, item_id: id, owner: None, item }
    }

    pub(crate) fn owned(action: ItemAction, id: u32, owner: (u8, u32), item: ItemBits) -> ItemPacket {
        ItemPacket {
            opcode: 0x9d,
            action,
            length: 0,
            component: 0,
            item_id: id,
            owner: Some(ItemOwner { unit_type: owner.0, unit_id: owner.1 }),
            item,
        }
    }

    pub const F: u32 = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED;
    pub(crate) const ME: u32 = 1;

    #[test]
    fn only_a_worn_1_14d_item_drops_the_cursor_flag() {
        let sent = ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::DELETED);
        assert_eq!(kept_flags(sent, Place::Equipped(5), false).0, ItemFlags::IDENTIFIED);
        assert_eq!(kept_flags(sent, Place::Cursor, false).0, sent.0);
        assert_eq!(kept_flags(sent, Place::Equipped(5), true).0, sent.0, "3.4 keeps the flag as sent");
    }

    #[test]
    #[ignore = "requires installed item tables"]
    fn ordinary_torso_runeword_checks_the_runes_at_lift_and_before_equipping() {
        use crate::inventory_actions::{BagBirth, Ended, EquipRefusal, InventoryActions, ItemRules, PlayerStats, Rejected};
        use crate::item_requirements::{RequirementViews, StatTotals};
        use crate::presentation::Action;
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::item_commands::{Cursor, ItemCommand, ItemGuid, SoundCue};
        use d2_items::item_stats::{ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemQuality, ItemTail, StatLists, TailField};

        const CHEST: u32 = 20;
        let files = d2r_assets::gamefiles::require();
        let rules = ItemRules::load(files);
        let requirements = RequirementViews::load();
        let mut items = LiveItems::new(Some(Arc::new(ItemCatalog::load(files, "enUS"))));
        items.set_player(ME);
        items.set_bag_size([10, 4]);
        let mut actions = InventoryActions::new();
        actions.set_player(ME);
        let server = |items: &mut LiveItems, actions: &mut InventoryActions, p: ItemPacket| {
            items.apply(&p);
            actions.on_world_event(&WorldEvent::Item(p), items, 0)
        };
        let flags = F | ItemFlags::SOCKETED | ItemFlags::RUNEWORD;
        let item_packet = |action, mode, location| {
            owned(action, CHEST, (0, ME), bits(flags, mode, location, code(b"qui ")))
        };
        let rune = |id, n, c| owned(ItemAction::ItemInSocket, id, (UNIT_ITEM, CHEST),
            bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(n, 0, None), code(c)));
        server(&mut items, &mut actions, item_packet(ItemAction::PutInContainer, ItemMode::Stored, stored(8, 0, Some(InvPage::Inventory))));
        // Authored decoded parent and complete modifier lists. The base, runes and thresholds use the installed tables.
        let parent = items.items.get_mut(&CHEST).unwrap();
        parent.quality = Some(ItemQuality::Normal);
        parent.runeword = Some(20638); // Stealth, Tal then Eth.
        parent.tail = InstanceTail::Decoded {
            item_level: 20, sockets_filled: 2,
            tail: ItemTail { sockets: TailField::Value(2), stat_lists: StatLists::Present, ..Default::default() },
            stats: ItemStats {
                lists: [StatListKind::Base, StatListKind::Runeword].into_iter()
                    .map(|kind| StatList { kind, stats: Vec::new(), complete: true }).collect(),
                stop: None, end_bit: Some(64), trailing_bits: Some(0),
            },
        };
        let check = |items: &LiveItems, level, strength| requirements.check_torso_runeword(
            &rules, items, items.get(CHEST).unwrap(),
            PlayerStats { class: Some(4), level: Some(level), ..Default::default() },
            StatTotals { strength, dexterity: Some(20), ..Default::default() },
        );
        server(&mut items, &mut actions, rune(21, 0, b"r07 "));
        assert_eq!(check(&items, 17, Some(12)), Err(EquipRefusal::SocketsUnknown));
        server(&mut items, &mut actions, rune(22, 1, b"r05 "));
        items.socket_index.insert(22, 0);
        assert_eq!(check(&items, 17, Some(12)), Err(EquipRefusal::SocketsUnknown));
        items.socket_index.insert(22, 1);
        assert_eq!(check(&items, 16, Some(12)), Err(EquipRefusal::LevelTooLow { need: 17, have: 16 }));
        assert_eq!(check(&items, 17, Some(11)), Err(EquipRefusal::StrengthTooLow { need: 12, have: 11 }));
        assert_eq!(check(&items, 17, None), Err(EquipRefusal::StatsUnknown));
        let from = Location::Bag { column: 8, row: 0 };
        let to = Location::Equipment(3);
        let birth = BagBirth::read(ME, items.get(CHEST).unwrap()).unwrap();
        let action = Action::MoveBagItem { request: MoveRequest { item_id: CHEST, from, to }, birth, free_bag: true };
        let too_low = actions.on_action(&action, &items, None, 0, &|_| check(&items, 16, Some(12)));
        assert!(matches!(too_low, Err(Rejected::Equip { why: EquipRefusal::LevelTooLow { .. }, .. })));
        let lift = actions.on_action(&action, &items, None, 0, &|_| check(&items, 17, Some(12))).unwrap().send.unwrap();
        assert_eq!(lift, ItemCommand::PickUpStoredItem { item: ItemGuid(CHEST) });
        actions.bag_pickup_written(lift);
        let lifted = server(&mut items, &mut actions, item_packet(ItemAction::RemoveFromContainer, ItemMode::OnCursor, stored(8, 0, None)));
        assert_eq!(lifted.send, None);
        assert_eq!(actions.torso_to_check(), Some(birth));
        assert_eq!(actions.cursor(), Cursor::Holding(ItemGuid(CHEST)));
        let waiting = check(&items, 17, Some(12));
        assert_eq!(waiting, Err(EquipRefusal::SocketsUnknown));
        assert_eq!(actions.finish_torso_check(Some(ME), &items, 10, waiting).send, None);
        server(&mut items, &mut actions, rune(21, 0, b"r07 "));
        server(&mut items, &mut actions, rune(22, 1, b"r05 "));
        let complete = check(&items, 17, Some(12));
        assert_eq!(complete, Ok(()));
        let mut denied = actions.clone();
        let low = denied.finish_torso_check(Some(ME), &items, 20, check(&items, 16, Some(12)));
        assert!(matches!(low.report.unwrap().ended, Ended::Failed { .. }));
        assert_eq!((low.send, denied.cursor()), (None, Cursor::Holding(ItemGuid(CHEST))));
        let direct = Action::PlaceCursorItem { item_id: CHEST, to };
        let expected = ItemCommand::EquipCursorItem { item: ItemGuid(CHEST), loc: cmd::BodyLoc::Torso };
        assert_eq!(denied.on_action(&direct, &items, None, 25, &|_| complete).unwrap().send, Some(expected));
        let mut expired = actions.clone();
        assert_eq!(expired.finish_torso_check(Some(ME), &items, u64::MAX, complete).send, None);
        assert!(!expired.busy());
        let mut changed_player = actions.clone();
        assert_eq!(changed_player.finish_torso_check(Some(ME + 1), &items, 30, complete).send, None);
        assert!(!changed_player.busy());
        let mut changed_birthday = actions.clone();
        items.items.get_mut(&CHEST).unwrap().spawn += 1;
        assert_eq!(changed_birthday.finish_torso_check(Some(ME), &items, 30, complete).send, None);
        items.items.get_mut(&CHEST).unwrap().spawn -= 1;
        assert_eq!(actions.finish_torso_check(Some(ME), &items, 30, complete).send, Some(expected));
        assert_eq!(actions.finish_torso_check(Some(ME), &items, 31, complete).send, None);
        assert_eq!(items.get(CHEST).unwrap().place, Place::Cursor);
        let answer = item_packet(ItemAction::Equip, ItemMode::Equip, equip(BodyLoc::Torso));
        let done = server(&mut items, &mut actions, answer.clone());
        assert_eq!((done.report.unwrap().ended, done.cue), (Ended::Done, Some(SoundCue::Equip)));
        assert_eq!((items.get(CHEST).unwrap().place, actions.cursor()), (Place::Equipped(3), Cursor::Empty));
        assert_eq!(server(&mut items, &mut actions, answer).cue, None);
    }

    /// Rings exist only as magic or better, so the base-row gate refused every one; the
    /// quality route admits an own identified ring whose lines are all known and met. Installed tables; the item's
    /// decoded fields are AUTHORED.
    #[test]
    fn a_magic_or_unique_ring_passes_the_equip_gate_when_every_requirement_is_known_and_met() {
        use crate::inventory_actions::{EquipRefusal, ItemRules, PlayerStats};
        use crate::item_requirements::{RequirementViews, StatTotals};
        use crate::presentation::vendor_prices::HeaderFacts;
        use d2r_assets::item_catalog::{WireNames, WireRow};
        use d2_items::item_stats::{ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemQuality, ItemTail, StatLists};

        const RING: u32 = 30;
        let files = d2r_assets::gamefiles::require();
        let rules = ItemRules::load(files);
        let requirements = RequirementViews::load();
        let mut items = LiveItems::new(Some(Arc::new(ItemCatalog::load(files, "enUS"))));
        items.set_player(ME);
        items.set_bag_size([10, 4]);
        items.apply(&owned(ItemAction::PutInContainer, RING, (0, ME), bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"rin "))));
        let ring = items.items.get_mut(&RING).unwrap();
        ring.quality = Some(ItemQuality::Magic);
        ring.names = WireNames::Magic { prefix: 0, suffix: 0 };
        ring.tail = InstanceTail::Decoded {
            item_level: 20, sockets_filled: 0,
            tail: ItemTail { stat_lists: StatLists::Present, ..Default::default() },
            stats: ItemStats {
                lists: vec![StatList { kind: StatListKind::Base, stats: Vec::new(), complete: true }],
                stop: None, end_bit: Some(64), trailing_bits: Some(0),
            },
        };
        let sorceress = |level| PlayerStats { class: Some(1), level: Some(level), ..Default::default() };
        let totals = StatTotals { strength: Some(10), dexterity: Some(25), ..Default::default() };
        let seen = |_: &LiveItem| Some(HeaderFacts::default());
        let check = |items: &LiveItems, level, header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>| {
            requirements.check_quality_item(&rules, items, items.get(RING).unwrap(), sorceress(level), totals, Some(true), header)
        };
        // The base-row gate refuses it for its quality; the quality route admits it.
        assert!(matches!(rules.equip_check(items.get(RING).unwrap(), &[], None, sorceress(1)), Err(EquipRefusal::QualityRequirements(_))));
        assert_eq!(check(&items, 1, &seen), Ok(()));
        // No complete header for this spawn: the affixes are not known, nothing is sent.
        assert_eq!(check(&items, 99, &|_| None), Err(EquipRefusal::RequirementUnknown));
        // Unidentified, or a plain quality (the base-row gate's items): not this route.
        items.items.get_mut(&RING).unwrap().flags = Some(ItemFlags(F & !ItemFlags::IDENTIFIED));
        assert_eq!(check(&items, 99, &seen), Err(EquipRefusal::RequirementUnknown));
        items.items.get_mut(&RING).unwrap().flags = Some(ItemFlags(F));
        items.items.get_mut(&RING).unwrap().quality = Some(ItemQuality::Normal);
        assert_eq!(check(&items, 99, &seen), Err(EquipRefusal::RequirementUnknown));
        // A unique ring: the installed uniqueitems `lvl req` of its record (The Stone of Jordan, record 122, level 29).
        let ring = items.items.get_mut(&RING).unwrap();
        ring.quality = Some(ItemQuality::Unique);
        ring.names = WireNames::QualityRow;
        ring.quality_row = WireRow::Row(122);
        assert_eq!(check(&items, 28, &seen), Err(EquipRefusal::LevelTooLow { need: 29, have: 28 }));
        assert_eq!(check(&items, 29, &seen), Ok(()));
    }

    pub fn live() -> LiveItems {
        let mut l = LiveItems::new(Some(catalog()));
        l.set_player(ME);
        l
    }

    pub(crate) fn bag_item(l: &mut LiveItems, id: u32, c: &[u8; 4], x: u8, y: u8) {
        l.apply(&world(ItemAction::PutInContainer, id, bits(F, ItemMode::Stored, stored(x, y, Some(InvPage::Inventory)), code(c))));
    }

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/_hook_live_items_tests.rs"));

    #[test]
    fn flagged_backpack_cursor_retires_once_without_a_clear_cursor() {
        use crate::inventory_actions::InventoryActions;
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::item_commands::Cursor;

        let mut l = live();
        let mut actions = InventoryActions::new();
        actions.set_player(ME);
        let cell = stored(2, 1, Some(InvPage::Inventory));
        let send = |l: &mut LiveItems, actions: &mut InventoryActions, p: ItemPacket| {
            l.apply(&p);
            actions.on_world_event(&WorldEvent::Item(p), l, 0)
        };
        let put = || owned(ItemAction::PutInContainer, 37, (UNIT_PLAYER, ME), bits(F, ItemMode::Stored, cell, code(b"tsc ")));
        let lift = |flags| owned(ItemAction::RemoveFromContainer, 37, (UNIT_PLAYER, ME), bits(flags, ItemMode::OnCursor, cell, code(b"tsc ")));
        send(&mut l, &mut actions, put());
        let spawn = l.get(37).unwrap().spawn;
        l.take_transitions();
        for _ in 0..2 {
            send(&mut l, &mut actions, lift(F | ItemFlags::REMOVED_FROM_CONTAINER));
            assert!(l.get(37).is_none() && l.cursor().is_none());
            assert_eq!(actions.cursor(), Cursor::Empty);
        }
        let changes = l.take_transitions();
        assert_eq!(changes.len(), 1);
        assert_eq!((changes[0].kind, changes[0].spawn, changes[0].local), (TransitionKind::Removed, spawn, true));
        send(&mut l, &mut actions, put());
        assert!(l.get(37).unwrap().spawn > spawn);
        send(&mut l, &mut actions, lift(F));
        assert_eq!(l.cursor().unwrap().id, 37);
        assert_eq!(actions.cursor(), Cursor::Holding(ItemGuid(37)));
    }

    /// NET.client-wiring.s2c.42: `S2C 0x42 ClearCursor` names only the owner unit. play.rs applies it to the local
    /// player only; it retires the local cursor birth in the registry and the request guard. Another player's cursor
    /// item stays, a repeated clear changes nothing, and a reused GUID is a new birth the cursor shows again.
    #[test]
    fn clear_cursor_retires_only_the_local_cursor_birth_and_a_reused_id_returns() {
        use crate::inventory_actions::InventoryActions;
        use d2_gs::d2gs::{decode_world_typed, WorldEvent};
        use d2_gs::d2gs_messages::ServerMessage;
        use d2_gs::item_commands::Cursor;

        const THEIRS: u32 = 9;
        let mut l = live();
        let mut actions = InventoryActions::new();
        actions.set_player(ME);
        let cell = stored(2, 1, Some(InvPage::Inventory));
        let send = |l: &mut LiveItems, actions: &mut InventoryActions, p: ItemPacket| {
            l.apply(&p);
            actions.on_world_event(&WorldEvent::Item(p), l, 0)
        };
        let put = || owned(ItemAction::PutInContainer, 44, (UNIT_PLAYER, ME), bits(F, ItemMode::Stored, cell, code(b"hst ")));
        let lift = || owned(ItemAction::RemoveFromContainer, 44, (UNIT_PLAYER, ME), bits(F, ItemMode::OnCursor, cell, code(b"hst ")));
        send(&mut l, &mut actions, owned(ItemAction::PutInContainer, 45, (UNIT_PLAYER, THEIRS), bits(F, ItemMode::Stored, cell, code(b"cap "))));
        send(&mut l, &mut actions, owned(ItemAction::RemoveFromContainer, 45, (UNIT_PLAYER, THEIRS), bits(F, ItemMode::OnCursor, cell, code(b"cap "))));
        send(&mut l, &mut actions, put());
        send(&mut l, &mut actions, lift());
        let spawn = l.get(44).unwrap().spawn;
        assert_eq!(l.cursor().map(|c| c.id), Some(44));
        assert_eq!(actions.cursor(), Cursor::Holding(ItemGuid(44)));
        l.take_transitions();

        // The owner-only clear of the local player: the registry and the guard both retire the cursor birth.
        let frame = [0x42, 0, ME as u8, 0, 0, 0];
        let (clear, _) = decode_world_typed(&frame).unwrap().unwrap();
        assert!(matches!(clear, WorldEvent::Message(ServerMessage::ClearCursor(m)) if m.unit_type == 0 && m.unit_id == ME));
        for _ in 0..2 {
            l.clear_cursor();
            actions.on_clear_cursor();
            assert!(l.get(44).is_none() && l.cursor().is_none());
            assert_eq!(actions.cursor(), Cursor::Empty);
        }
        let changes = l.take_transitions();
        assert_eq!(changes.len(), 1, "one retirement for two clears");
        assert_eq!((changes[0].id, changes[0].kind, changes[0].spawn, changes[0].local), (44, TransitionKind::Removed, spawn, true));
        let theirs = l.get(45).expect("another player's cursor item is not the local cursor");
        assert_eq!((theirs.place, theirs.holder), (Place::Cursor, Holder::Unit { unit_type: UNIT_PLAYER, unit_id: THEIRS }));

        // The reused GUID is a new birth that reaches the cursor again.
        send(&mut l, &mut actions, put());
        assert!(l.get(44).unwrap().spawn > spawn);
        send(&mut l, &mut actions, lift());
        assert_eq!(l.cursor().map(|c| c.id), Some(44));
        assert_eq!(actions.cursor(), Cursor::Holding(ItemGuid(44)));
    }

    #[test]
    fn late_backpack_removal_preserves_a_reused_id_in_other_storage() {
        for page in [InvPage::Stash, InvPage::Cube, InvPage::Trade, InvPage::TradeOffer] {
            let mut l = live();
            bag_item(&mut l, 37, b"cap ", 0, 0);
            let removal = |owner| owned(ItemAction::RemoveFromContainer, 37, (UNIT_PLAYER, owner),
                bits(F | ItemFlags::REMOVED_FROM_CONTAINER, ItemMode::OnCursor, stored(0, 0, Some(InvPage::Inventory)), code(b"cap ")));
            let first = l.get(37).unwrap().spawn;
            l.apply(&removal(ME));
            assert!(l.get(37).is_none());
            l.apply(&world(ItemAction::PutInContainer, 37, bits(F, ItemMode::Stored, stored(0, 0, Some(page)), code(b"cap "))));
            let kept = l.get(37).unwrap().clone();
            assert!(kept.spawn > first && l.is_local(&kept));
            let revision = l.revision();
            l.take_transitions();
            let mut short = removal(ME);
            short.item.location = None;
            short.item.base = None;
            for stale in [removal(ME + 1), removal(ME), short] {
                l.apply(&stale);
                assert_eq!(l.get(37), Some(&kept));
                assert_eq!(l.revision(), revision);
                assert!(l.take_transitions().is_empty() && l.cursor().is_none());
            }
        }
    }

    #[test]
    fn late_backpack_removal_rejects_a_different_cell_or_base_for_the_same_id() {
        let removal = |x, base| owned(ItemAction::RemoveFromContainer, 37, (UNIT_PLAYER, ME),
            bits(F | ItemFlags::REMOVED_FROM_CONTAINER, ItemMode::OnCursor, stored(x, 0, Some(InvPage::Inventory)), code(base)));
        for (x, base) in [(2, b"cap "), (0, b"hax ")] {
            let mut l = live();
            bag_item(&mut l, 37, b"cap ", 0, 0);
            l.apply(&removal(0, b"cap "));
            assert!(l.get(37).is_none());
            bag_item(&mut l, 37, base, x, 0);
            let kept = l.get(37).unwrap().clone();
            let revision = l.revision();
            l.apply(&removal(0, b"cap "));
            assert_eq!(l.get(37), Some(&kept));
            assert_eq!(l.revision(), revision);
            l.apply(&removal(x, base));
            assert!(l.get(37).is_none());
        }
    }

    #[test]
    fn backpack_cursor_removal_requires_local_source_owner_and_decoded_page() {
        let mut l = live();
        bag_item(&mut l, 40, b"key ", 2, 1);
        let cell = stored(2, 1, Some(InvPage::Inventory));
        l.apply(&owned(ItemAction::PutInContainer, 41, (UNIT_PLAYER, ME + 1), bits(F, ItemMode::Stored, cell, code(b"key "))));
        let removal = |id, owner| owned(ItemAction::RemoveFromContainer, id, owner,
            bits(F | ItemFlags::REMOVED_FROM_CONTAINER, ItemMode::OnCursor, cell, code(b"key ")));
        let revision = l.revision();
        l.apply(&removal(40, (UNIT_PLAYER, ME + 1)));
        l.apply(&removal(40, (1, ME)));
        l.apply(&removal(41, (UNIT_PLAYER, ME)));
        let mut short = removal(40, (UNIT_PLAYER, ME));
        short.item.location = None;
        short.item.base = None;
        assert!(!l.is_local_bag_cursor_removal(&short));
        l.apply(&short);
        assert_eq!(l.revision(), revision);
        assert!(l.cursor().is_none());
        assert!(l.is_local(l.get(40).unwrap()));
        assert!(!l.is_local(l.get(41).unwrap()));

        // Partial stack updates keep the original birth in the backpack.
        let spawn = l.get(40).unwrap().spawn;
        let refresh = owned(ItemAction::RemoveFromContainer, 40, (UNIT_PLAYER, ME), bits(F, ItemMode::Stored, cell, code(b"key ")));
        assert!(!l.is_local_bag_cursor_removal(&refresh));
        l.apply(&refresh);
        assert_eq!((l.get(40).unwrap().spawn, l.get(40).unwrap().place), (spawn, Place::Bag { x: 2, y: 1 }));
    }

    #[test]
    fn visibility_loss_retires_only_peer_worn_roots_and_their_socket_children() {
        use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
        let assign = |id, name: &[u8]| WorldEvent::PlayerAssigned {
            id, class: 1, name: name.to_vec(), position: Position { x: 180, y: 200 },
        };
        let event = |bytes: &[u8]| decode_world_typed(bytes).unwrap().unwrap().0;
        let head = |id, owner| WorldEvent::Item(owned(ItemAction::Equip, id, owner,
            bits(F | ItemFlags::SOCKETED, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        let filler = |parent| WorldEvent::Item(owned(ItemAction::ItemInSocket, parent + 1, (UNIT_ITEM, parent),
            bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(0, 0, None), code(b"r01 "))));
        let act = event(&[0x03, 1, 1, 0, 0, 0, 40, 0, 0, 0, 0, 0]);
        for (index, boundary) in [
            event(&[0x0a, 0, 2, 0, 0, 0]), event(&[0x5c, 2, 0, 0, 0]), event(&[0x05]), act,
        ].into_iter().enumerate() {
            let mut world = crate::world::ClientWorld::new("Sage");
            world.items = live();
            world.apply(&event(&[0x03, 0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0]));
            world.apply(&assign(ME, b"Sage"));
            world.apply(&assign(2, b"Peer"));
            world.apply(&assign(3, b"sAgE"));
            world.apply(&event(&[0xaa, 0, 2, 0, 0, 0, 8, 0xff]));
            assert!(world.resistance.unit_states_known(2));
            // The hireling shares the peer's numeric ID. Body 3 is a local saved corpse.
            for (id, owner) in [(10, (0, ME)), (20, (0, 2)), (30, (0, 3)), (40, (1, 2))] {
                world.apply(&head(id, owner));
                world.apply(&filler(id));
                assert_eq!(world.items.socketed(id)[0].id, id + 1);
            }
            bag_item(&mut world.items, 50, b"hp1 ", 1, 0);
            world.apply(&event(&[0x0a, 1, 2, 0, 0, 0]));
            world.apply(&event(&[0x0a, 0, 3, 0, 0, 0]));
            assert!(world.items.get(20).is_some());
            assert!(world.resistance.unit_states_known(2));
            let (parent, owner) = if index < 2 { (10, ME) } else { (20, 2) };
            world.apply(&head(parent, (0, owner)));
            assert!(!world.items.socket_children_current(parent));
            let first = world.items.get(11).unwrap().spawn;
            world.apply(&boundary);
            for id in [10, 11, 30, 31, 40, 41, 50] {
                assert!(world.items.get(id).is_some(), "boundary {index} erased {id}");
            }
            assert!(world.items.get(20).is_none() && world.items.get(21).is_none());
            assert!(!world.items.socket_index.contains_key(&21));
            assert!(world.items.socket_children_current(20));
            assert!(!world.resistance.unit_states_known(2));
            if index < 2 {
                assert!(!world.items.socket_children_current(10));
                world.apply(&filler(10));
                assert!(world.items.socket_children_current(10));
                assert_eq!(world.items.get(11).unwrap().spawn, first);
            }
        }
    }

    #[test]
    fn foreign_body_reveal_preserves_equipment_across_visibility_loss() {
        use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
        let event = |bytes: &[u8]| decode_world_typed(bytes).unwrap().unwrap().0;
        for fresh in [0, 1] {
            let mut world = crate::world::ClientWorld::new("Sage");
            world.items = live();
            for (id, name) in [(ME, b"Sage"), (3, b"Peer")] {
                world.apply(&WorldEvent::PlayerAssigned {
                    id, class: 1, name: name.to_vec(), position: Position { x: 180, y: 200 },
                });
            }
            world.apply(&event(&[0x74, fresh, 2, 0, 0, 0, 3, 0, 0, 0]));
            world.apply(&WorldEvent::Item(owned(ItemAction::Equip, 10, (0, 3),
                bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap ")))));
            world.apply(&event(&[0x0a, 0, 3, 0, 0, 0]));
            assert!(world.items.get(10).is_some());
        }
    }

    #[test]
    fn clear_inventory_frees_the_named_units_items_and_keeps_the_others() {
        const PARTNER: u32 = 2;
        let mut l = live();
        bag_item(&mut l, 31, b"hp1 ", 7, 1);
        l.apply(&owned(ItemAction::Equip, 40, (0, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        l.apply(&owned(ItemAction::ItemInSocket, 41, (UNIT_ITEM, 40), bits(F, ItemMode::Socketed, stored(0, 0, None), code(b"hp1 "))));
        l.apply(&owned(ItemAction::Equip, 50, (0, PARTNER), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"crn "))));
        l.apply(&world(ItemAction::AddToGround, 60, bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 10, y: 10 }, code(b"hax "))));
        assert!([31, 40, 41, 50, 60].iter().all(|id| l.get(*id).is_some()));

        // Another unit's 0x92 frees only that unit's items.
        l.clear_unit_inventory(0, PARTNER);
        assert!(l.get(50).is_none());
        assert!([31, 40, 41, 60].iter().all(|id| l.get(*id).is_some()));

        // Ours frees the bag, the worn items and their socketed children; the ground keeps its item.
        let before = l.revision();
        l.clear_unit_inventory(0, ME);
        assert!([31, 40, 41].iter().all(|id| l.get(*id).is_none()));
        assert!(l.get(60).is_some());
        assert!(l.revision() > before);

        // The restore's new item unit takes the cell again.
        bag_item(&mut l, 70, b"hp1 ", 7, 1);
        assert_eq!(l.get(70).map(|i| i.place), Some(Place::Bag { x: 7, y: 1 }));
        // A unit with nothing left, or an unknown one, changes nothing.
        let before = l.revision();
        l.clear_unit_inventory(0, 99);
        assert_eq!(l.revision(), before);
    }

    #[test]
    fn a_worn_item_follows_the_servers_no_equip_state() {
        use crate::wire::Wire;
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
        use d2_gs::d2gs_messages::{ServerMessage, s2c};
        const HAT: u32 = 77;
        const BAG: u32 = 78;
        let mut world = ClientWorld::new("Sage");
        world.items = live();
        world.apply(&WorldEvent::PlayerAssigned {
            id: ME, class: 1, name: b"Sage\0".as_slice().into(), position: Position { x: 180, y: 200 },
        });
        world.apply(&WorldEvent::Item(owned(ItemAction::Equip, HAT, (0, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap ")))));
        world.apply(&WorldEvent::Item(super::tests::world(ItemAction::PutInContainer, BAG,
            bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"cap ")))));
        let mut wire = Wire::new();
        let mut send = |world: &mut ClientWorld, unit_id, item_id, set| {
            let raw = ServerMessage::SetItemState(s2c::SetItemState { unit_type: 0, unit_id, item_id, flag: ItemFlags::NO_EQUIP, set }).encode();
            let (event, _) = decode_world_typed(&raw).unwrap().unwrap();
            world.apply(&event);
            assert!(wire.session_step(world, &event, &raw, 0).is_none());
            let off = |id| world.items.get(id).and_then(|i| i.flags).unwrap().has(ItemFlags::NO_EQUIP);
            (off(HAT), off(BAG))
        };
        let before = world.items.revision();
        assert_eq!(send(&mut world, 9, HAT, ItemFlags::NO_EQUIP), (false, false), "another player's item");
        assert_eq!(send(&mut world, ME, BAG, ItemFlags::NO_EQUIP), (false, false), "not worn");
        assert_eq!(world.items.revision(), before);
        assert_eq!(send(&mut world, ME, HAT, ItemFlags::NO_EQUIP), (true, false));
        assert!(world.items.revision() > before);
        assert_eq!(send(&mut world, ME, HAT, 0), (false, false));
    }

    #[test]
    fn local_break_repair_tooltip_follows_item_custody() {
        use crate::wire::Wire;
        use crate::world::ClientWorld;
        use d2r_ui::item_title::{TitleFacts, title_tints};
        use d2r_ui::item_tooltip::Tint;
        use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
        use d2_gs::d2gs_messages::{ServerMessage, s2c};

        // Same number as the local player's GUID, as in the retained 0x7D frames.
        const ITEM: u32 = ME;
        let flag = |mask, set| ServerMessage::ItemFlag(s2c::ItemFlag { item_id: ITEM, flag: mask, set });
        let state = |unit_type, unit_id, flag, set| ServerMessage::SetItemState(s2c::SetItemState {
            unit_type, unit_id, item_id: ITEM, flag, set,
        });
        let remove = |unit_type| ServerMessage::RemoveUnit(s2c::RemoveUnit { unit_type, unit_id: ITEM });
        let bag = |flags| WorldEvent::Item(world(ItemAction::PutInContainer, ITEM,
            bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"cap "))));
        let mut world = ClientWorld::new("Sage");
        world.items = live();
        world.apply(&WorldEvent::PlayerAssigned {
            id: ME, class: 1, name: b"Sage\0".as_slice().into(), position: Position { x: 180, y: 200 },
        });
        let mut wire = Wire::new();
        let receive = |wire: &mut Wire, world: &mut ClientWorld, msg: ServerMessage| {
            let raw = msg.encode();
            let (event, width) = decode_world_typed(&raw).unwrap().unwrap();
            assert_eq!(width, raw.len());
            world.apply(&event);
            assert!(wire.session_step(world, &event, &raw, 0).is_none());
        };
        let shown = |world: &mut ClientWorld| {
            let inventory = world.items.view();
            let m = &inventory.items.iter().find(|i| i.id == ITEM).unwrap().hover;
            let name = title_tints(TitleFacts { broken: m.broken, ..Default::default() }).name;
            (m.broken, m.identified, m.ethereal, name)
        };

        receive(&mut wire, &mut world, flag(ItemFlags::BROKEN, 1));
        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        assert!(world.items.get(ITEM).is_none(), "an unknown item cannot accumulate a tooltip edit");
        world.apply(&bag(F));
        assert_eq!(shown(&mut world), (Some(false), Some(true), Some(false), Tint::Default));
        let raw_item = world.items.get(ITEM).unwrap().clone();
        let _ = world.items.take_transitions();

        for (unit_type, unit_id, action) in [(1, ME, 0x100), (0, 9, 0x100), (6, u32::MAX, 0x100), (0, ME, 0x400)] {
            receive(&mut wire, &mut world, state(unit_type, unit_id, action, 1));
        }
        assert_eq!(shown(&mut world).0, Some(false));
        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        assert_eq!(shown(&mut world).3, Tint::Red);
        assert_eq!(world.items.get(ITEM), Some(&raw_item), "the equipment/stat record is untouched");
        assert!(world.items.take_transitions().is_empty(), "a tooltip update is no item action");
        receive(&mut wire, &mut world, state(0, ME, 0x200, 0x200));
        assert_eq!(shown(&mut world).3, Tint::Default);

        receive(&mut wire, &mut world, flag(ItemFlags::BROKEN | ItemFlags::ETHEREAL, 0x100));
        assert_eq!(shown(&mut world), (Some(false), Some(true), Some(false), Tint::Default));
        receive(&mut wire, &mut world, state(0, ME, 0x100, 1));
        assert_eq!(shown(&mut world).0, Some(false), "unwitnessed set word");
        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        receive(&mut wire, &mut world, remove(1));
        receive(&mut wire, &mut world, flag(ItemFlags::BROKEN, 0));
        receive(&mut wire, &mut world, state(0, ME, 0x200, 0));
        assert_eq!(shown(&mut world).0, Some(true), "only a witnessed repair can clear the edit");
        world.apply(&bag(F));
        assert_eq!(world.items.get(ITEM).unwrap().spawn, raw_item.spawn);
        assert_eq!(shown(&mut world).3, Tint::Default, "a repeated header still supersedes an older edit");
        world.apply(&bag(F | ItemFlags::BROKEN));
        receive(&mut wire, &mut world, state(0, ME, 0x200, 0x200));
        assert_eq!(shown(&mut world).3, Tint::Default, "confirmed repair overrides a broken header");
        assert!(world.items.get(ITEM).unwrap().flags.unwrap().has(ItemFlags::BROKEN));
        world.apply(&bag(F));

        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        let mut offer = bits(F, ItemMode::Stored, stored(1, 0, Some(InvPage::TradeOffer)), code(b"cap "));
        offer.flags = None;
        world.apply(&WorldEvent::Item(ItemPacket {
            opcode: 0x9c, action: ItemAction::PutInContainer, length: 0, component: 0,
            item_id: ITEM, owner: None, item: offer,
        }));
        let offered = world.items.get(ITEM).unwrap();
        assert_eq!(offered.holder, Holder::Own, "ownerless trade packets share the generic holder");
        assert!(matches!(offered.place, Place::TradeOffer { .. }));
        assert!(!world.items.tooltip_broken.contains_key(&ITEM), "crossing to the partner offer retires the edit");
        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        assert!(!world.items.tooltip_broken.contains_key(&ITEM), "the generic holder cannot authorize a partner item");
        world.apply(&bag(F));

        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        let mut partial = bits(F, ItemMode::Stored, stored(1, 0, Some(InvPage::Inventory)), code(b"cap "));
        partial.flags = None;
        world.apply(&WorldEvent::Item(owned(ItemAction::PutInContainer, ITEM, (0, 9), partial)));
        // A 0x7D for the local player cannot attach to the same item now held under another owner.
        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        assert!(!world.items.tooltip_broken.contains_key(&ITEM));
        world.apply(&bag(F));
        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        receive(&mut wire, &mut world, remove(4));
        world.apply(&bag(F));
        assert!(world.items.get(ITEM).unwrap().spawn > raw_item.spawn);
        assert_eq!(shown(&mut world).0, Some(false));
        receive(&mut wire, &mut world, state(0, ME, 0x100, 0x100));
        world.items.clear();
        world.apply(&bag(F));
        assert_eq!(shown(&mut world).0, Some(false), "no flag inherited across teardown");
    }


    #[test]
    fn bag_and_equipment_resolve_names_sizes_and_found_art_only() {
        let mut l = live();
        bag_item(&mut l, 10, b"hax ", 0, 0);
        bag_item(&mut l, 11, b"hp1 ", 3, 1);
        l.apply(&owned(ItemAction::Equip, 12, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        let v = l.view();
        assert_eq!(v.size, BAG);
        let got: Vec<_> = v.items.iter().map(|i| (i.id, i.label.as_str(), i.size, i.location, i.art.as_deref())).collect();
        assert_eq!(
            got,
            [
                (10, "Hand Axe", [1, 3], Location::Bag { column: 0, row: 0 }, Some("data/hd/global/ui/items/weapon/axe/hand_axe.sprite")),
                (11, "Minor Healing Potion", [1, 1], Location::Bag { column: 3, row: 1 }, None),
                (12, "Cap", [2, 2], Location::Equipment(1), Some("data/hd/global/ui/items/armor/helmet/cap.sprite")),
            ]
        );
        assert!(l.take_notes().iter().any(|n| n.contains("hp1") && n.contains("UNRESOLVED")));
        assert!(Arc::ptr_eq(&v, &l.view()), "unchanged state reuses the view");
    }

    #[test]
    fn useable_comes_from_the_catalog_row_and_unknown_stays_distinct() {
        let mut f = HashMap::new();
        f.insert(WEAPONS, "name	code	invwidth	invheight	useable
Hand Axe	hax	1	3	0
".to_owned());
        // armor.txt without the column: its codes are unknown, not "not useable".
        f.insert(ARMOR, "name	code	invwidth	invheight
Cap	cap	2	2
".to_owned());
        f.insert(
            MISC,
            "name	code	invwidth	invheight	useable
Minor Healing Potion	hp1	1	1	1
Ear\tear\t1\t1\t
Odd	odd	1	1	x
".to_owned(),
        );
        let cat = Arc::new(ItemCatalog::load(&Files(f, HashSet::new()), "enUS"));

        // No catalog: unknown everywhere, nothing usable.
        let mut bare = LiveItems::new(None);
        bare.set_player(ME);
        bag_item(&mut bare, 30, b"hp1 ", 0, 0);
        assert_eq!((bare.usable(30), bare.plan_use(30, 5, 6)), (None, Err(UseRejected::UseableUnknown)));

        let mut l = LiveItems::new(Some(cat));
        l.set_player(ME);
        bag_item(&mut l, 30, b"hp1 ", 0, 0);
        bag_item(&mut l, 31, b"hax ", 1, 0);
        bag_item(&mut l, 33, b"odd ", 2, 0);
        bag_item(&mut l, 34, b"ear ", 3, 0);
        l.apply(&owned(ItemAction::Equip, 32, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        let usable: Vec<_> = l.view().items.iter().map(|i| (i.id, i.usable)).collect();
        assert_eq!(usable, [(30, true), (31, false), (32, false), (33, false), (34, false)]);
        assert_eq!(
            [30, 31, 32, 33, 34, 99].map(|id| l.usable(id)),
            [Some(true), Some(false), None, None, Some(false), None],
            "no column and an unreadable cell stay unknown; an empty cell reads as 0"
        );
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.contains("cap") && n.contains("useable UNRESOLVED")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("odd") && n.contains("useable UNRESOLVED")), "{notes:?}");
        assert!(!notes.iter().any(|n| n.contains("hax") && n.contains("useable")));

        let used = l.plan_use(30, 5, 6).unwrap();
        assert_eq!(used, ItemCommand::UseStoredItem { item: ItemGuid(30), x: 5, y: 6 });
        assert_eq!(used.encode()[0], 0x20);
        assert_eq!(l.plan_use(31, 5, 6), Err(UseRejected::NotUseable));
        assert_eq!(l.plan_use(33, 5, 6), Err(UseRejected::UseableUnknown));
        assert_eq!(l.plan_use(32, 5, 6), Err(UseRejected::NotInBag));
        assert_eq!(l.plan_use(99, 5, 6), Err(UseRejected::UnknownItem));

        // The panel may still hold the preceding snapshot when the same GUID moves to another player's bag.
        let before = l.view();
        l.apply(&owned(ItemAction::PutInContainer, 30, (UNIT_PLAYER, ME + 1),
            bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"hp1 "))));
        assert!(before.items.iter().any(|item| item.id == 30 && item.usable));
        assert!(!l.view().items.iter().any(|item| item.id == 30));
        assert_eq!(l.plan_use(30, 5, 6), Err(UseRejected::NotTheCharacters));
    }

    #[test]
    fn plan_use_allows_horadric_cube_in_stash() {
        let mut f = HashMap::new();
        f.insert(
            MISC,
            "name\tcode\tinvwidth\tinvheight\tuseable\n\
             Horadric Cube\tbox\t2\t2\t1\n\
             Minor Healing Potion\thp1\t1\t1\t1\n"
                .to_owned(),
        );
        let cat = Arc::new(ItemCatalog::load(&Files(f, HashSet::new()), "enUS"));
        let mut l = LiveItems::new(Some(cat));
        l.set_player(ME);
        // Cube in Stash (page 4): allowed by plan_use (opens Horadric Cube directly from Stash)
        l.apply(&owned(ItemAction::PutInContainer, 40, (UNIT_PLAYER, ME),
            bits(F, ItemMode::Stored, stored(0, 2, Some(InvPage::Stash)), code(b"box "))));
        // Potion in Stash (page 4): still rejected as NotInBag
        l.apply(&owned(ItemAction::PutInContainer, 41, (UNIT_PLAYER, ME),
            bits(F, ItemMode::Stored, stored(2, 2, Some(InvPage::Stash)), code(b"hp1 "))));
        assert_eq!(l.plan_use(40, 5, 6), Ok(ItemCommand::UseStoredItem { item: ItemGuid(40), x: 5, y: 6 }));
        assert_eq!(l.plan_use(41, 5, 6), Err(UseRejected::NotInBag));
    }

    #[test]
    fn partial_updates_keep_the_type_and_unknown_items_stay_out() {
        let mut l = live();
        bag_item(&mut l, 20, b"hax ", 0, 0);
        // Bitstream ended before the code: the code stays, the new cell is taken.
        let mut short = bits(F, ItemMode::Stored, stored(4, 0, Some(InvPage::Inventory)), None);
        short.stop = Some(ItemStop::Truncated { field: "code" });
        l.apply(&world(ItemAction::SwapInContainer, 20, short.clone()));
        assert_eq!(l.get(20).unwrap().code, ItemCode::new("hax"));
        assert_eq!(l.view().items[0].location, Location::Bag { column: 4, row: 0 });
        // A first packet without a code: tracked, not drawn, noted.
        l.apply(&world(ItemAction::PutInContainer, 21, short));
        assert_eq!(l.get(21).unwrap().code, None);
        assert_eq!(l.view().items.len(), 1);
        assert!(l.take_notes().iter().any(|n| n.contains("item 21")));
        // A first packet without a location is ignored.
        l.apply(&world(ItemAction::PutInContainer, 22, ItemBits::default()));
        assert!(l.get(22).is_none());
        assert_eq!(l.ignored(), 1);
        // No size in the table row: tracked, not drawn.
        bag_item(&mut l, 23, b"odd ", 6, 0);
        assert_eq!(l.view().items.len(), 1);
    }

    #[test]
    fn owner_filter_and_containers() {
        let mut l = live();
        l.apply(&owned(ItemAction::Equip, 30, (UNIT_PLAYER, 9), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        l.apply(&world(ItemAction::AddToGround, 31, bits(F | ItemFlags::NEW_ITEM, ItemMode::OnGround, ItemLocation::Ground { x: 100, y: 200 }, code(b"hax "))));
        l.apply(&world(ItemAction::AddToShop, 32, bits(F, ItemMode::Stored, stored(0, 0, None), code(b"hax "))));
        l.apply(&world(ItemAction::PutInContainer, 33, bits(F, ItemMode::Stored, stored(1, 1, Some(InvPage::Stash)), code(b"hax "))));
        l.apply(&owned(ItemAction::PutInBelt, 34, (UNIT_PLAYER, ME), bits(F, ItemMode::InBelt, stored(2, 0, None), code(b"hp1 "))));
        l.apply(&owned(ItemAction::Equip, 35, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::SwitchRightArm), code(b"hax "))));
        l.apply(&world(ItemAction::GroundToCursor, 36, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"hp1 "))));
        assert!(l.view().items.is_empty(), "other player's, ground, shop, stash, belt, switch and cursor items are not drawn");
        assert_eq!(l.get(30).unwrap().holder, Holder::Unit { unit_type: UNIT_PLAYER, unit_id: 9 });
        assert_eq!((l.get(31).unwrap().place, l.get(31).unwrap().holder), (Place::Ground { x: 100, y: 200 }, Holder::World));
        assert_eq!((l.get(32).unwrap().place, l.get(32).unwrap().holder), (Place::Shop { x: 0, y: 0 }, Holder::Vendor));
        assert_eq!(l.get(33).unwrap().place, Place::Stash { x: 1, y: 1 });
        assert_eq!(l.belt().iter().map(|(s, i)| (*s, i.id)).collect::<Vec<_>>(), [(2, 34)]);
        assert_eq!(l.get(35).unwrap().place, Place::Equipped(11));
        assert_eq!(l.cursor().map(|c| c.id), Some(36));
        // The local id arrives late: 0x9D items of that player become the character's.
        let mut late = LiveItems::new(Some(catalog()));
        late.apply(&owned(ItemAction::Equip, 40, (UNIT_PLAYER, 5), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        assert!(late.view().items.is_empty());
        late.set_player(5);
        assert_eq!(late.view().items.len(), 1);
    }

    #[test]
    fn socketed_deposit_retires_subtree_and_withdrawal_lifts_fresh_ids() {
        use crate::inventory_actions::InventoryActions;
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::item_commands::Cursor;

        let mut items = live();
        let mut actions = InventoryActions::new();
        actions.set_player(ME);
        let send = |items: &mut LiveItems, actions: &mut InventoryActions, packet: ItemPacket| {
            items.apply(&packet);
            assert!(actions.on_world_event(&WorldEvent::Item(packet), items, 0).send.is_none());
        };
        let root = |id, x, action, mode, extra| owned(action, id, (UNIT_PLAYER, ME),
            bits(F | ItemFlags::SOCKETED | extra, mode, stored(x, 1, Some(InvPage::Inventory)), code(b"cap ")));
        let fill = |items: &mut LiveItems, actions: &mut InventoryActions, parent, first, second| {
            for (id, slot, base) in [(first, 0, b"gcr "), (second, 1, b"r01 ")] {
                send(items, actions, owned(ItemAction::ItemInSocket, id, (UNIT_ITEM, parent),
                    bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(slot, 0, None), code(base))));
            }
            assert!(items.socket_children_current(parent));
            let children = items.socketed(parent);
            assert_eq!(children.len(), 2);
            for (slot, (child, id)) in children.iter().zip([first, second]).enumerate() {
                assert_eq!((child.id, child.place), (id, Place::Socket { parent }));
                assert_eq!(items.socket_index.get(&id).copied(), Some(slot as u8));
                assert!(items.is_local(child));
            }
        };

        send(&mut items, &mut actions, root(50, 2, ItemAction::PutInContainer, ItemMode::Stored, 0));
        fill(&mut items, &mut actions, 50, 51, 52);
        items.take_transitions();
        // Full deposit ends with the flagged root removal alone.
        send(&mut items, &mut actions, root(50, 2, ItemAction::RemoveFromContainer,
            ItemMode::OnCursor, ItemFlags::REMOVED_FROM_CONTAINER));
        assert!(items.cursor().is_none() && items.socketed(50).is_empty());
        assert_eq!(actions.cursor(), Cursor::Empty);
        let mut removed = items.take_transitions();
        removed.sort_by_key(|t| t.id);
        assert_eq!(removed.len(), 3);
        for (t, id) in removed.iter().zip([50, 51, 52]) {
            assert_eq!((t.id, t.kind, t.local), (id, TransitionKind::Removed, true));
            assert!(items.get(id).is_none() && !items.socket_index.contains_key(&id));
        }

        // Withdrawal assigns fresh IDs. Socket order must not depend on GUID order.
        send(&mut items, &mut actions, root(70, 6, ItemAction::PutInContainer, ItemMode::Stored, 0));
        fill(&mut items, &mut actions, 70, 72, 71);
        assert_eq!(items.get(70).unwrap().place, Place::Bag { x: 6, y: 1 });
        assert!(items.cursor().is_none());
        assert_eq!(actions.cursor(), Cursor::Empty);
        let spawns = [70, 72, 71].map(|id| items.get(id).unwrap().spawn);
        send(&mut items, &mut actions, root(70, 6, ItemAction::RemoveFromContainer, ItemMode::OnCursor, 0));
        fill(&mut items, &mut actions, 70, 72, 71);
        assert_eq!(items.cursor().unwrap().id, 70);
        assert_eq!(actions.cursor(), Cursor::Holding(ItemGuid(70)));
        assert_eq!([70, 72, 71].map(|id| items.get(id).unwrap().spawn), spawns);
        assert!([50, 51, 52].into_iter().all(|id| items.get(id).is_none()));
    }

    #[test]
    fn sockets_removals_reused_ids_and_act_change() {
        let mut l = live();
        l.apply(&owned(ItemAction::Equip, 50, (UNIT_PLAYER, ME), bits(F | ItemFlags::SOCKETED, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        l.apply(&owned(ItemAction::ItemInSocket, 51, (UNIT_ITEM, 50), bits(F, ItemMode::Socketed, stored(0, 0, None), code(b"hp1 "))));
        assert_eq!(l.get(51).unwrap().place, Place::Socket { parent: 50 });
        l.take_transitions();
        l.remove(50);
        assert!(l.get(50).is_none() && l.get(51).is_none(), "children go with the parent");
        let kinds: Vec<_> = l.take_transitions().iter().map(|t| (t.id, t.kind, t.local)).collect();
        assert_eq!(kinds, [(50, TransitionKind::Removed, true), (51, TransitionKind::Removed, true)]);

        bag_item(&mut l, 60, b"hax ", 0, 0);
        let first = l.get(60).unwrap().spawn;
        bag_item(&mut l, 60, b"cap ", 0, 0);
        let item = l.get(60).unwrap();
        assert_eq!((item.code.clone(), item.spawn), (ItemCode::new("cap"), first + 1));
        assert!(l.take_transitions().iter().any(|t| t.id == 60 && t.kind == TransitionKind::Removed && t.code == ItemCode::new("hax")));

        l.apply(&world(ItemAction::OnGround, 61, bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 1, y: 2 }, code(b"hp1 "))));
        l.apply(&world(ItemAction::AddToShop, 62, bits(F, ItemMode::Stored, stored(0, 0, None), code(b"hp1 "))));
        l.apply(&world(ItemAction::RemoveFromShop, 62, bits(F, ItemMode::Stored, stored(0, 0, None), code(b"hp1 "))));
        assert!(l.get(62).is_none());
        l.reset_ground();
        assert!(l.get(61).is_none() && l.get(60).is_some());
    }

    #[test]
    fn fillers_not_sent_again_after_their_parent_leave_the_sockets() {
        let mut l = live();
        let socketed = F | ItemFlags::SOCKETED;
        let filler = |l: &mut LiveItems, id: u32, parent: u32, c: &[u8; 4], socket: u8| {
            let b = bits(F | ItemFlags::COMPACT_SAVE | ItemFlags::DELETED, ItemMode::Socketed, stored(socket, 0, None), code(c));
            l.apply(&owned(ItemAction::ItemInSocket, id, (UNIT_ITEM, parent), b));
        };
        let cap_in_bag = |l: &mut LiveItems, id: u32, flags: u32, x: u8| {
            l.apply(&world(ItemAction::PutInContainer, id, bits(flags, ItemMode::Stored, stored(x, 0, Some(InvPage::Inventory)), code(b"cap "))));
        };
        let ids = |l: &LiveItems, parent: u32| l.socketed(parent).iter().map(|i| i.id).collect::<Vec<_>>();
        l.apply(&owned(ItemAction::Equip, 300, (UNIT_PLAYER, ME), bits(socketed, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        filler(&mut l, 301, 300, b"gcr ", 0);
        filler(&mut l, 302, 300, b"r01 ", 1);
        assert_eq!(ids(&l, 300), [301, 302]);
        l.take_transitions();

        // The parent moves to the bag and the server sends one filler after it: the other left its socket.
        cap_in_bag(&mut l, 300, socketed, 0);
        assert_eq!(ids(&l, 300), [301, 302], "the list may still be on its way");
        filler(&mut l, 301, 300, b"gcr ", 0);
        bag_item(&mut l, 310, b"hp1 ", 4, 0);
        assert_eq!(ids(&l, 300), [301]);
        assert!(l.get(302).is_none() && !l.socket_index.contains_key(&302));
        let removed: Vec<_> = l.take_transitions().into_iter().filter(|t| t.kind == TransitionKind::Removed).map(|t| (t.id, t.local)).collect();
        assert_eq!(removed, [(302, true)]);
        assert_eq!(l.socket_index.get(&301), Some(&0));

        // Sent again with no filler (an emptied socket), then a 0x0A of another item ends the list.
        let first = l.get(301).unwrap().spawn;
        cap_in_bag(&mut l, 300, socketed, 0);
        l.remove(999);
        assert!(ids(&l, 300).is_empty() && l.get(301).is_none());
        // The id comes back as a new gem in the bag: a new spawn.
        bag_item(&mut l, 301, b"gcr ", 6, 0);
        assert_eq!((l.get(301).unwrap().spawn, l.get(301).unwrap().place), (first + 1, Place::Bag { x: 6, y: 0 }));

        // A quantity packet or one without the socketed flag may come without its fillers: they are kept.
        filler(&mut l, 303, 300, b"r01 ", 0);
        cap_in_bag(&mut l, 300, socketed | ItemFlags::QUANTITY, 0);
        bag_item(&mut l, 311, b"hp1 ", 5, 0);
        cap_in_bag(&mut l, 300, F, 0);
        l.reset_ground();
        assert_eq!(ids(&l, 300), [303]);

        // Another parent's filler ends the list too.
        cap_in_bag(&mut l, 320, socketed, 2);
        filler(&mut l, 321, 320, b"gcr ", 0);
        cap_in_bag(&mut l, 300, socketed, 0);
        filler(&mut l, 321, 320, b"gcr ", 0);
        assert!(ids(&l, 300).is_empty() && l.get(303).is_none());
        assert_eq!(ids(&l, 320), [321]);
    }

    #[test]
    fn transitions_for_sound() {
        let mut l = live();
        let ground = |x| ItemLocation::Ground { x, y: 7 };
        l.apply(&world(ItemAction::AddToGround, 70, bits(F | ItemFlags::NEW_ITEM, ItemMode::Dropping, ground(5), code(b"hax "))));
        l.apply(&world(ItemAction::GroundToCursor, 70, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"hax "))));
        l.apply(&world(ItemAction::PutInContainer, 70, bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"hax "))));
        l.apply(&world(ItemAction::PutInContainer, 70, bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"hax "))));
        l.apply(&world(ItemAction::ToCursor, 70, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"hax "))));
        l.apply(&owned(ItemAction::Equip, 70, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::RightArm), code(b"hax "))));
        l.apply(&owned(ItemAction::Unequip, 70, (UNIT_PLAYER, ME), bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"hax "))));
        l.apply(&world(ItemAction::DropToGround, 70, bits(F, ItemMode::Dropping, ground(6), code(b"hax "))));
        l.apply(&world(ItemAction::OnGround, 71, bits(F, ItemMode::OnGround, ground(8), code(b"hp1 "))));
        use TransitionKind::*;
        let kinds: Vec<_> = l.take_transitions().iter().map(|t| (t.id, t.kind)).collect();
        assert_eq!(
            kinds,
            [(70, Appeared), (70, PickedUp), (70, Stored), (70, ToCursor), (70, Equipped), (70, Unequipped), (70, Dropped), (71, Seen)],
            "a repeated packet at the same place is no transition"
        );
    }

    fn place(item: u32, x: u32, y: u32) -> ItemCommand {
        ItemCommand::PlaceCursorItem { item: ItemGuid(item), cell: GridCell { x, y }, page: StoragePage::Inventory }
    }

    #[test]
    fn bag_move_is_pick_then_place() {
        let mut l = live();
        bag_item(&mut l, 80, b"hax ", 0, 0);
        bag_item(&mut l, 81, b"cap ", 2, 0);
        let from = Location::Bag { column: 0, row: 0 };
        let req = |to| MoveRequest { item_id: 80, from, to };
        assert_eq!(l.plan_move(req(Location::Bag { column: 9, row: 2 })), Err(MoveRejected::OutOfBag));
        // Over the cap only: pick up, then 0x1F at the cell; the cap stays on the server's cursor (no third command).
        let swap = ItemCommand::SwapCursorWithStored { cursor: ItemGuid(80), stored: ItemGuid(81), cell: GridCell { x: 2, y: 1 } };
        assert_eq!(l.plan_move(req(Location::Bag { column: 2, row: 1 })), Ok(vec![ItemCommand::PickUpStoredItem { item: ItemGuid(80) }, swap]));
        assert_eq!(l.bag_swap_partner([1, 1], 5, 0, 80), None, "a free cell has no swap partner");
        assert_eq!(l.bag_swap_partner([2, 2], 0, 0, 99), Some(80), "over the axe only");
        assert_eq!(l.bag_swap_partner([3, 2], 0, 0, 99), None, "over the axe and the cap");
        assert_eq!(l.plan_move(MoveRequest { item_id: 81, from: Location::Bag { column: 2, row: 0 }, to: Location::Bag { column: 0, row: 0 } }).map(|s| s.len()), Ok(2), "the cap over the axe only");
        assert_eq!(l.plan_move(req(from)), Err(MoveRejected::SameLocation));
        let stale = MoveRequest { item_id: 80, from: Location::Bag { column: 1, row: 0 }, to: from };
        assert_eq!(l.plan_move(stale), Err(MoveRejected::Stale));
        assert_eq!(l.plan_move(req(Location::Equipment(11))), Err(MoveRejected::NoSuchSlot(11)));
        assert_eq!(l.plan_move(MoveRequest { item_id: 99, from, to: from }), Err(MoveRejected::UnknownItem));
        let plan = l.plan_move(req(Location::Bag { column: 5, row: 1 })).unwrap();
        assert_eq!(plan, [ItemCommand::PickUpStoredItem { item: ItemGuid(80) }, place(80, 5, 1)]);
        assert_eq!(plan[0].encode(), vec![0x19, 80, 0, 0, 0], "the guard's encoder");
        // The item's own cells do not block it.
        assert!(l.plan_move(req(Location::Bag { column: 0, row: 1 })).is_ok());
    }

    #[test]
    fn equip_into_an_occupied_slot_swaps_and_the_old_item_stays_on_the_cursor() {
        let mut l = live();
        bag_item(&mut l, 90, b"crn ", 0, 0);
        l.apply(&owned(ItemAction::Equip, 91, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        let req = MoveRequest { item_id: 90, from: Location::Bag { column: 0, row: 0 }, to: Location::Equipment(1) };
        assert_eq!(
            l.plan_move(req).unwrap(),
            [
                ItemCommand::PickUpStoredItem { item: ItemGuid(90) },
                ItemCommand::SwapCursorWithBody { item: ItemGuid(90), loc: cmd::BodyLoc::Head },
            ],
            "items: no third command, the old cap stays on the server's cursor (the original's swap)"
        );
        // Equipment to an empty slot: unequip to the cursor (0x1C), then equip (0x1A).
        let mut l = live();
        l.apply(&owned(ItemAction::Equip, 95, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::RightArm), code(b"hax "))));
        let plan = l.plan_move(MoveRequest { item_id: 95, from: Location::Equipment(4), to: Location::Equipment(5) }).unwrap();
        assert_eq!(
            plan,
            [
                ItemCommand::UnequipToCursor { loc: cmd::BodyLoc::RightArm },
                ItemCommand::EquipCursorItem { item: ItemGuid(95), loc: cmd::BodyLoc::LeftArm },
            ]
        );
        assert_eq!(plan[0].encode(), vec![0x1c, 4, 0]);
        // Ring to the other occupied ring slot: unequip (0x1C), swap (0x1D); the displaced ring stays on the cursor.
        let mut l = live();
        l.apply(&owned(ItemAction::Equip, 96, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::RightRing), code(b"hp1 "))));
        l.apply(&owned(ItemAction::Equip, 97, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::LeftRing), code(b"hp1 "))));
        let plan = l.plan_move(MoveRequest { item_id: 96, from: Location::Equipment(6), to: Location::Equipment(7) }).unwrap();
        assert_eq!(
            plan,
            [
                ItemCommand::UnequipToCursor { loc: cmd::BodyLoc::RightRing },
                ItemCommand::SwapCursorWithBody { item: ItemGuid(96), loc: cmd::BodyLoc::LeftRing },
            ]
        );
    }

    #[test]
    fn cursor_blocks_moves_and_returns_to_the_bag() {
        let mut l = live();
        bag_item(&mut l, 100, b"hax ", 0, 0);
        l.apply(&world(ItemAction::GroundToCursor, 101, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"cap "))));
        let req = MoveRequest { item_id: 100, from: Location::Bag { column: 0, row: 0 }, to: Location::Bag { column: 4, row: 0 } };
        assert_eq!(l.plan_move(req), Err(MoveRejected::CursorBusy(101)));
        assert_eq!(l.return_cursor(), Some(place(101, 1, 0)));
    }

    #[test]
    fn cursor_view_follows_the_server_cursor_clears_and_changes_id() {
        let mut l = live();
        assert_eq!(l.cursor_view(), None, "empty server cursor");
        let on_cursor = |c: &[u8; 4]| bits(F, ItemMode::OnCursor, stored(0, 0, None), code(c));
        l.apply(&world(ItemAction::GroundToCursor, 101, on_cursor(b"cap ")));
        let cap = CursorItemView { id: 101, label: "Cap".into(), size: Some([2, 2]), art: Some("data/hd/global/ui/items/armor/helmet/cap.sprite".into()), classic_art: None, ethereal: false, quantity: None };
        assert_eq!(l.cursor_view(), Some(cap));
        // The server places it: cleared.
        l.apply(&world(ItemAction::PutInContainer, 101, bits(F, ItemMode::Stored, stored(4, 0, Some(InvPage::Inventory)), code(b"cap "))));
        assert_eq!(l.cursor_view(), None, "placed in the bag");
        // Another item reaches the cursor: the id changes with it.
        l.apply(&world(ItemAction::GroundToCursor, 102, on_cursor(b"hax ")));
        assert_eq!(l.cursor_view().map(|c| (c.id, c.size)), Some((102, Some([1, 3]))));
        // Dropped to the ground: cleared again.
        l.apply(&world(ItemAction::DropToGround, 102, bits(F, ItemMode::Dropping, ItemLocation::Ground { x: 3, y: 4 }, code(b"hax "))));
        assert_eq!(l.cursor_view(), None, "dropped");
        // Another player's cursor item is not the character's.
        l.apply(&owned(ItemAction::Unequip, 103, (UNIT_PLAYER, ME + 1), on_cursor(b"hax ")));
        assert_eq!(l.cursor_view(), None, "not the local player's cursor");
    }

    #[test]
    fn placing_the_cursor_item_checks_id_owner_footprint_and_slot() {
        let mut l = live();
        let at = |column, row| Location::Bag { column, row };
        assert_eq!(l.plan_place_cursor(101, at(0, 0)), Err(MoveRejected::UnknownItem), "empty server cursor");
        bag_item(&mut l, 100, b"hax ", 0, 0);
        l.apply(&owned(ItemAction::Equip, 102, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        l.apply(&world(ItemAction::GroundToCursor, 101, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"cap "))));
        // Recorded id: another cursor item is stale.
        assert_eq!(l.plan_place_cursor(99, at(4, 0)), Err(MoveRejected::Stale));
        // Bag: footprint inside the bag, no overlap (the 1 x 3 axe at 0,0).
        assert_eq!(l.plan_place_cursor(101, at(4, 0)), Ok(place(101, 4, 0)));
        // Only the axe under the footprint: 0x1F, the axe comes to the cursor.
        let swap = ItemCommand::SwapCursorWithStored { cursor: ItemGuid(101), stored: ItemGuid(100), cell: GridCell { x: 0, y: 1 } };
        assert_eq!(l.plan_place_cursor(101, at(0, 1)), Ok(swap));
        assert_eq!(l.plan_place_cursor(101, at(9, 0)), Err(MoveRejected::OutOfBag), "2 wide at the last column");
        assert_eq!(l.plan_place_cursor(101, at(0, 3)), Err(MoveRejected::OutOfBag), "2 high at the last row");
        // Two bag items under it, or an own bag item without a footprint: no 0x1F (a failed one aborts the client).
        bag_item(&mut l, 104, b"hax ", 1, 0);
        assert_eq!(l.plan_place_cursor(101, at(0, 1)), Err(MoveRejected::Overlaps(100)), "the axes at columns 0 and 1");
        bag_item(&mut l, 105, b"odd ", 6, 0);
        assert_eq!(l.plan_place_cursor(101, at(6, 0)), Err(MoveRejected::Overlaps(105)), "a bag item without a footprint");
        assert_eq!(l.plan_place_cursor(101, at(4, 0)), Ok(place(101, 4, 0)), "a free footprint is still placed");
        // Body: empty -> 0x1A, occupied -> 0x1D, switch slots refused.
        let head = cmd::BodyLoc::from_raw(1).unwrap();
        let gloves = cmd::BodyLoc::from_raw(10).unwrap();
        assert_eq!(l.plan_place_cursor(101, Location::Equipment(10)), Ok(ItemCommand::EquipCursorItem { item: ItemGuid(101), loc: gloves }));
        assert_eq!(l.plan_place_cursor(101, Location::Equipment(1)), Ok(ItemCommand::SwapCursorWithBody { item: ItemGuid(101), loc: head }));
        assert_eq!(l.plan_place_cursor(101, Location::Equipment(11)), Err(MoveRejected::NoSuchSlot(11)));
        // No catalog size for the cursor item: no bag place.
        l.apply(&world(ItemAction::DropToGround, 101, bits(F, ItemMode::Dropping, ItemLocation::Ground { x: 1, y: 1 }, code(b"cap "))));
        l.apply(&world(ItemAction::GroundToCursor, 103, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"odd "))));
        assert_eq!(l.plan_place_cursor(103, at(4, 0)), Err(MoveRejected::UnknownSize));
        // Another player's cursor item is not the character's.
        l.apply(&world(ItemAction::DropToGround, 103, bits(F, ItemMode::Dropping, ItemLocation::Ground { x: 1, y: 1 }, code(b"odd "))));
        l.apply(&owned(ItemAction::Unequip, 104, (UNIT_PLAYER, ME + 1), bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"cap "))));
        assert_eq!(l.plan_place_cursor(104, at(4, 0)), Err(MoveRejected::NotTheCharacters));
    }

    #[test]
    fn confirmed_cursor_view_follows_each_swap_reply_in_wire_order() {
        let axe = ItemGuid(101);
        let cap = ItemGuid(102);
        let unresolved = ItemGuid(103);
        for displaced_first in [true, false] {
            let mut items = live();
            let mut guard = cmd::ItemInteraction::new();
            guard.set_player(ME);
            let packet = |action, id: ItemGuid, mode, code_bytes: &[u8; 4]| {
                world(action, id.0, bits(F, mode, stored(4, 0, Some(InvPage::Inventory)), code(code_bytes)))
            };
            let receive = |items: &mut LiveItems, guard: &mut cmd::ItemInteraction, packet| {
                items.apply(&packet);
                guard.on_item_event(&cmd::ItemEvent::from_packet(&packet))
            };
            receive(&mut items, &mut guard, owned(
                ItemAction::GroundToCursor, 104, (UNIT_PLAYER, ME + 1),
                bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"cap ")),
            ));
            assert_eq!(items.confirmed_cursor_view(guard.cursor()), None);
            receive(&mut items, &mut guard, packet(ItemAction::GroundToCursor, axe, ItemMode::OnCursor, b"hax "));
            assert_eq!(items.confirmed_cursor_view(guard.cursor()).map(|item| (item.id, item.size)), Some((axe.0, Some([1, 3]))));
            receive(&mut items, &mut guard, packet(ItemAction::PutInContainer, cap, ItemMode::Stored, b"cap "));
            let swap = ItemCommand::SwapCursorWithStored { cursor: axe, stored: cap, cell: GridCell { x: 4, y: 0 } };
            guard.request(swap, 0).unwrap();

            let displaced = packet(ItemAction::SwapInContainer, cap, ItemMode::OnCursor, b"cap ");
            let placed = packet(ItemAction::SwapInContainer, axe, ItemMode::Stored, b"hax ");
            let [first, second] = if displaced_first { [displaced, placed] } else { [placed, displaced] };
            assert_eq!(receive(&mut items, &mut guard, first), None);
            assert_eq!(guard.pending(), Some(swap));
            let intermediate = items.confirmed_cursor_view(guard.cursor()).map(|item| item.id);
            assert_eq!(intermediate, displaced_first.then_some(cap.0));
            if displaced_first {
                assert_eq!(items.get(axe.0).unwrap().place, Place::Cursor, "the old item's separate reply has not arrived");
            }
            assert_eq!(receive(&mut items, &mut guard, second).unwrap().outcome, cmd::Outcome::Confirmed);
            assert_eq!(items.confirmed_cursor_view(guard.cursor()).map(|item| (item.id, item.size)), Some((cap.0, Some([2, 2]))));

            let drop = world(ItemAction::DropToGround, cap.0, bits(F, ItemMode::OnGround, ItemLocation::Ground { x: 3, y: 4 }, code(b"cap ")));
            receive(&mut items, &mut guard, drop);
            assert_eq!(items.confirmed_cursor_view(guard.cursor()), None);
            receive(&mut items, &mut guard, packet(ItemAction::GroundToCursor, unresolved, ItemMode::OnCursor, b"zzz "));
            let view = items.confirmed_cursor_view(guard.cursor()).unwrap();
            assert_eq!((view.id, view.size, view.art), (unresolved.0, None, None));
        }
    }

    #[test]
    fn cursor_view_keeps_unknown_art_and_size_unresolved() {
        let mut l = live();
        // Crown: catalog row and size, no stored HD picture -> art None (the window draws the name in the box).
        l.apply(&world(ItemAction::GroundToCursor, 120, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"crn "))));
        assert_eq!(l.cursor_view(), Some(CursorItemView { id: 120, label: "Crown".into(), size: Some([2, 2]), art: None, classic_art: None, ethereal: false, quantity: None }));
        assert!(l.take_notes().iter().any(|n| n.contains("crn") && n.contains("UNRESOLVED")));
        // No inventory size in its row: published by id only, nothing drawn at the pointer.
        l.apply(&world(ItemAction::PutInContainer, 120, bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"crn "))));
        l.apply(&world(ItemAction::GroundToCursor, 121, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"odd "))));
        assert_eq!(l.cursor_view(), Some(CursorItemView { id: 121, label: String::new(), size: None, art: None, classic_art: None, ethereal: false, quantity: None }));
    }

    #[test]
    fn ears_and_quality_reach_the_catalog_lookup() {
        let mut l = live();
        let ear = Some(ItemBase::Ear { class: 1, level: 30, name: b"Rival".to_vec() });
        l.apply(&world(ItemAction::PutInContainer, 110, bits(F | ItemFlags::COMPACT_SAVE | ItemFlags::EAR, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), ear)));
        let mut weapon = bits(F, ItemMode::Stored, stored(1, 0, Some(InvPage::Inventory)), code(b"hax "));
        weapon.complete = Some(CompleteHeader { sockets_filled: 0, item_level: 5, quality: ItemQuality::Unique, inv_gfx: None, auto_affix: None });
        l.apply(&world(ItemAction::PutInContainer, 111, weapon));
        let v = l.view();
        assert_eq!((v.items[0].label.as_str(), v.items[0].hover.name), ("Rival's Ear", NameStatus::Final));
        assert_eq!(l.get(111).unwrap().quality, Some(ItemQuality::Unique));
        assert_eq!(v.items[1].art.as_deref(), Some("data/hd/global/ui/items/weapon/axe/hand_axe.sprite"), "no unique row: base picture");
    }

    fn unique_axe(id_flags: u32, data: Option<QualityData>, stop: ItemStop, x: u8) -> ItemBits {
        let mut b = bits(id_flags, ItemMode::Stored, stored(x, 0, Some(InvPage::Inventory)), code(b"hax "));
        b.complete = Some(CompleteHeader { sockets_filled: 0, item_level: 5, quality: ItemQuality::Unique, inv_gfx: None, auto_affix: None });
        b.quality_data = data;
        b.stop = Some(stop);
        b
    }

    #[test]
    fn the_instance_row_picks_name_and_picture_and_survives_partial_packets() {
        let mut l = live();
        let mut b = unique_axe(F | ItemFlags::PERSONALIZED, Some(QualityData::Unique(QualityRow::Row(0))), ItemStop::Tables, 0);
        b.personal_name = Some(b"Bob".to_vec());
        l.apply(&world(ItemAction::PutInContainer, 120, b));
        let v = l.view();
        // The record's name with its personalized owner (`ItemCatalog::personalized_name`) and the record's picture.
        assert_eq!(
            (v.items[0].label.as_str(), v.items[0].art.as_deref()),
            ("Bob's The Gnasher", Some("data/hd/global/ui/items/weapon/axe/the_gnasher.sprite"))
        );
        // A packet without the complete header (and one truncated before the row) keeps the instance fields.
        l.apply(&world(ItemAction::PutInContainer, 120, bits(F, ItemMode::Stored, stored(2, 0, Some(InvPage::Inventory)), code(b"hax "))));
        l.apply(&world(ItemAction::PutInContainer, 120, unique_axe(F, None, ItemStop::Truncated { field: "quality data" }, 2)));
        let item = l.get(120).unwrap();
        assert_eq!((item.quality_row, item.personal_name.as_deref()), (WireRow::Row(0), Some(&b"Bob"[..])));
        // Unidentified: no row on the wire, base name and picture (no uniqueinvfile column here).
        l.apply(&world(ItemAction::PutInContainer, 121, unique_axe(F & !ItemFlags::IDENTIFIED, Some(QualityData::Unique(QualityRow::NotSent)), ItemStop::Tables, 4)));
        // A row without a string or uniques.json entry keeps the base name and falls back to the base HD sprite.
        l.apply(&world(ItemAction::PutInContainer, 122, unique_axe(F, Some(QualityData::Unique(QualityRow::Row(1))), ItemStop::Tables, 6)));
        let v = l.view();
        let by_id = |id| v.items.iter().find(|i| i.id == id).unwrap();
        assert_eq!((by_id(121).label.as_str(), by_id(121).art.as_deref()), ("Hand Axe", Some("data/hd/global/ui/items/weapon/axe/hand_axe.sprite")));
        assert_eq!((by_id(122).label.as_str(), by_id(122).art.as_deref()), ("Hand Axe", Some("data/hd/global/ui/items/weapon/axe/hand_axe.sprite")));
        assert_eq!(l.get(121).unwrap().quality_row, WireRow::NotSent);
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.contains("Unique row 1 name key \"Nameless\" UNRESOLVED")), "{notes:?}");
        // A reused id for another base starts over.
        l.apply(&world(ItemAction::PutInContainer, 120, bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"cap "))));
        let item = l.get(120).unwrap();
        assert_eq!((item.quality_row, item.personal_name.as_ref(), item.quality), (WireRow::NotDecoded, None, None));
    }

    #[test]
    fn unique_and_set_items_fall_back_to_base_hd_sprite_when_record_art_is_absent() {
        use d2r_assets::item_catalog::{DEFAULT_LANGUAGE, ITEMTYPES, SETITEMS};
        let mut f = HashMap::new();
        f.insert(WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\nShort Bow\tbow\tsbw\tsbw\t2\t3\tinvsbw\n".to_owned());
        f.insert(MISC, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nRing\tring\trin\trin\t1\t1\tinvrin\n".to_owned());
        f.insert(ITEMTYPES, "Code\tEquiv1\tVarInvGfx\tInvGfx1\tInvGfx2\naxe\tweap\t0\t\t\nbow\tweap\t0\t\t\nring\tmisc\t2\tinvrin1\tinvrin2\n".to_owned());
        f.insert(ITEMS_JSON, r#"[{"hax":{"asset":"axe/hand_axe"}},{"sbw":{"asset":"bow/short_bow"}},{"rin":{"asset":"ring/ring"}}]"#.to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"sbw","enUS":"Short Bow"},{"Key":"rin","enUS":"Ring"},{"Key":"NoJsonRing","enUS":"Band of Echoes"},{"Key":"MissingSpriteAxe","enUS":"Shadow Cleaver"},{"Key":"MissingBaseBow","enUS":"Phantom Bow"},{"Key":"SetNoJsonAxe","enUS":"Warden Hatchet"}]"#.to_owned());
        f.insert(UNIQUEITEMS, "index\t*ID\tcode\tinvfile\nNoJsonRing\t0\trin\t\nMissingSpriteAxe\t1\thax\tinvcustom\nMissingBaseBow\t2\tsbw\tinvcustom\n".to_owned());
        f.insert(SETITEMS, "index\t*ID\titem\tinvfile\nSetNoJsonAxe\t0\thax\t\n".to_owned());
        f.insert(UNIQUES_JSON, r#"[{"missing_sprite_axe":{"normal":"axe/not_stored","uber":"axe/not_stored","ultra":"axe/not_stored"}}]"#.to_owned());
        let stored_paths = [
            "data/hd/global/ui/items/weapon/axe/hand_axe.sprite",
            "data/hd/global/ui/items/misc/ring/ring.sprite",
            "data/hd/global/ui/items/misc/ring/ring1.sprite",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let cat = Arc::new(ItemCatalog::load(&Files(f, stored_paths), DEFAULT_LANGUAGE));
        let mut l = LiveItems::new(Some(cat));
        l.set_player(ME);

        let put = |id: u32, raw_code: &[u8; 4], quality: ItemQuality, row: QualityData, gfx: Option<u8>, x: u8| {
            let mut b = bits(F, ItemMode::Stored, stored(x, 0, Some(InvPage::Inventory)), code(raw_code));
            b.complete = Some(CompleteHeader { sockets_filled: 0, item_level: 10, quality, inv_gfx: gfx, auto_affix: None });
            b.quality_data = Some(row);
            b.stop = Some(ItemStop::Tables);
            world(ItemAction::PutInContainer, id, b)
        };
        l.apply(&put(201, b"rin ", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(0)), Some(0), 0));
        l.apply(&put(202, b"rin ", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(0)), Some(1), 1));
        l.apply(&put(203, b"hax ", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(1)), None, 2));
        l.apply(&put(204, b"hax ", ItemQuality::Set, QualityData::Set(QualityRow::Row(0)), None, 3));
        l.apply(&put(205, b"sbw ", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(2)), None, 4));

        let v = l.view();
        let by_id = |id| v.items.iter().find(|i| i.id == id).unwrap();
        assert_eq!(by_id(201).art.as_deref(), Some("data/hd/global/ui/items/misc/ring/ring1.sprite"));
        assert_eq!(by_id(202).art.as_deref(), Some("data/hd/global/ui/items/misc/ring/ring.sprite"));
        assert_eq!(by_id(203).art.as_deref(), Some("data/hd/global/ui/items/weapon/axe/hand_axe.sprite"));
        assert_eq!(by_id(204).art.as_deref(), Some("data/hd/global/ui/items/weapon/axe/hand_axe.sprite"));
        assert_eq!(by_id(205).art.as_deref(), None);
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.contains("item code sbw: HD picture UNRESOLVED")), "{notes:?}");
        assert!(!notes.iter().any(|n| n.contains("item code hax: HD picture UNRESOLVED")), "{notes:?}");
        assert!(!notes.iter().any(|n| n.contains("item code rin: HD picture UNRESOLVED")), "{notes:?}");

        l.apply(&put(206, b"rin ", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(0)), None, 6));
        let v = l.view();
        assert_eq!(v.items.iter().find(|i| i.id == 206).unwrap().art.as_deref(), None);
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.contains("item code rin: HD picture UNRESOLVED")), "{notes:?}");

        // An axe record on a ring cannot authorize plain art for its missing second graphic.
        l.apply(&put(207, b"rin ", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(1)), Some(1), 7));
        let view = l.view();
        let parts = crate::presentation::model::InventoryParts::new(Some(view.as_ref()));
        let panel = parts.inventory();
        let mut icons = Vec::new();
        for (id, label, base) in [
            (201, "Band of Echoes", Some("Ring")),
            (202, "Band of Echoes", Some("Ring")),
            (203, "Shadow Cleaver", Some("Hand Axe")),
            (204, "Warden Hatchet", Some("Hand Axe")),
            (205, "Phantom Bow", Some("Short Bow")),
            (206, "Band of Echoes", Some("Ring")),
            (207, "Ring", None),
        ] {
            let item = view.items.iter().find(|i| i.id == id).unwrap();
            let shown = panel.items.iter().find(|i| i.id == id).unwrap();
            assert_eq!((shown.label, item.hover.base_name.as_deref()), (label, base), "item {id}");
            assert_eq!(item.hover.name, if id == 207 { NameStatus::Unresolved } else { NameStatus::Final });
            icons.push(shown.icon);
        }
        let axe = Some("items/weapon/axe/hand_axe");
        assert_eq!(icons, [Some("items/misc/ring/ring1"), Some("items/misc/ring/ring"), axe, axe, None, None, None]);
    }

    #[test]
    fn normal_quality_without_item_types_stays_unresolved() {
        let mut l = live();
        let mut b = bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"hp1 "));
        b.complete = Some(CompleteHeader { sockets_filled: 0, item_level: 1, quality: ItemQuality::Normal, inv_gfx: None, auto_affix: None });
        b.stop = Some(ItemStop::NeedsItemType);
        l.apply(&world(ItemAction::PutInContainer, 130, b));
        let item = l.get(130).unwrap();
        assert_eq!((item.quality, item.quality_row, item.runeword), (Some(ItemQuality::Normal), WireRow::NotDecoded, None));
        assert!(l.take_notes().iter().any(|n| n == "item 130: normal-quality fields UNRESOLVED (itemtypes.txt not read)"));
    }


    #[test]
    fn ownerless_starter_belt_placements_survive_refresh_and_consumption() {
        use d2_gs::d2gs::{WorldEvent, decode_world};
        use d2_gs::d2gs_messages::{ServerMessage, s2c};
        use d2_items::items::{CompactItemPlacement, encode_compact_item_bits};

        let mut client = crate::world::ClientWorld::new("Belt");
        client.items = live();
        let base = ItemFlags::IDENTIFIED | ItemFlags::COMPACT_SAVE | ItemFlags::JUST_SAVED | ItemFlags::START_ITEM;
        for cell in 0..4u8 {
            let id = 100 + u32::from(cell);
            let mut body = encode_compact_item_bits(WireCode(*b"hp1 "), 101, CompactItemPlacement::Belt { cell }).unwrap();
            // A fresh creation retains NEW. A restored inventory clears it.
            let flags = if cell < 2 { base | ItemFlags::IN_STORE } else { base };
            body[..4].copy_from_slice(&flags.to_le_bytes());
            let frame =
                ServerMessage::ItemWorld(s2c::ItemWorld { action: ItemAction::PutInBelt.raw(), component: 0, item_id: id, bits: body }).encode();
            let (event, used) = decode_world(&frame).unwrap().unwrap();
            assert_eq!(used, frame.len());
            assert!(matches!(&event, WorldEvent::Item(packet) if packet.owner.is_none()));
            client.apply(&event);
            let item = client.items.get(id).unwrap();
            assert_eq!((item.place, item.holder, item.flags), (Place::Belt(cell), Holder::Own, Some(ItemFlags(flags))));
            assert!(client.items.is_local(item));
        }
        let l = &mut client.items;
        let slots = |l: &mut LiveItems| l.belt_view().items.iter().map(|i| (i.slot, i.id)).collect::<Vec<_>>();
        assert_eq!(slots(l), [(0, 100), (1, 101), (2, 102), (3, 103)]);
        l.reset_ground();
        assert_eq!(l.belt().len(), 4);
        let removed = base | ItemFlags::IN_STORE | ItemFlags::REMOVED_FROM_CONTAINER;
        l.apply(&world(ItemAction::RemoveFromBelt, 100, bits(removed, ItemMode::InBelt, stored(0, 0, None), code(b"hp1 "))));
        assert!(l.get(100).is_none());
        assert_eq!(slots(l), [(1, 101), (2, 102), (3, 103)]);
    }

    #[test]
    fn flagged_belt_and_grid_swaps_keep_both_halves_local_without_claiming_stock_or_other_owners() {
        use ItemAction::{PutInBelt, RemoveFromBelt, SwapInBelt, SwapInContainer};
        let mut l = live();
        let flags = ItemFlags::IDENTIFIED | ItemFlags::JUST_SAVED | ItemFlags::COMPACT_SAVE | ItemFlags::IN_STORE;
        let belt = |slot| bits(flags, ItemMode::InBelt, stored(slot, 0, None), code(b"hp1 "));
        let cursor = || bits(flags, ItemMode::OnCursor, stored(0, 0, None), code(b"hp1 "));
        let bag = || bits(flags, ItemMode::Stored, stored(1, 0, Some(InvPage::Inventory)), code(b"hp1 "));
        l.apply(&world(PutInBelt, 10, belt(0)));
        l.apply(&world(PutInBelt, 11, belt(1)));
        l.apply(&world(ItemAction::PutInContainer, 12, bag()));
        l.apply(&world(RemoveFromBelt, 10, cursor()));
        assert_eq!(l.cursor().map(|i| i.id), Some(10));
        l.apply(&world(SwapInBelt, 11, cursor()));
        l.apply(&world(SwapInBelt, 10, belt(1)));
        assert_eq!(l.cursor().map(|i| i.id), Some(11));
        assert_eq!(l.belt().iter().map(|(slot, i)| (*slot, i.id)).collect::<Vec<_>>(), [(1, 10)]);
        l.apply(&world(SwapInContainer, 12, cursor()));
        l.apply(&world(SwapInContainer, 11, bag()));
        assert_eq!(l.cursor().map(|i| i.id), Some(12));
        assert_eq!(l.view().items.iter().map(|i| i.id).collect::<Vec<_>>(), [11]);

        l.apply(&world(ItemAction::AddToShop, 13, bag()));
        l.apply(&world(ItemAction::Other(0xfe), 16, bag()));
        l.apply(&owned(PutInBelt, 14, (UNIT_PLAYER, ME + 1), belt(2)));
        l.apply(&owned(PutInBelt, 15, (d2_items::items::NO_OWNER_TYPE, u32::MAX), belt(3)));
        for id in [13, 16] {
            let item = l.get(id).unwrap();
            assert_eq!((item.holder, item.place), (Holder::Vendor, Place::Shop { x: 1, y: 0 }));
        }
        assert_eq!(l.get(14).unwrap().holder, Holder::Unit { unit_type: UNIT_PLAYER, unit_id: ME + 1 });
        assert_eq!(l.get(15).unwrap().holder, Holder::Unknown);
        assert_eq!(l.belt().len(), 1);
    }

    /// A belt drink sends 0x9C RemoveFromBelt with flag 0x20. This removes the
    /// potion, the column's next potion comes down in its own 0x9C, and a lift to the cursor (flag 0) keeps the item.
    #[test]
    fn wire_belt_drink_removes_the_potion_and_the_column_comes_down() {
        let mut l = live();
        let belt = |slot: u8, flags: u32| bits(flags, ItemMode::InBelt, stored(slot, 0, None), code(b"hp1 "));
        l.apply(&world(ItemAction::PutInBelt, 150, belt(1, F)));
        l.apply(&world(ItemAction::PutInBelt, 151, belt(5, F)));
        l.apply(&world(ItemAction::PutInBelt, 152, belt(2, F)));
        let slots = |l: &LiveItems| l.belt().iter().map(|(s, i)| (*s, i.id)).collect::<Vec<_>>();
        assert_eq!(slots(&l), [(1, 150), (2, 152), (5, 151)]);
        l.apply(&world(ItemAction::RemoveFromBelt, 150, belt(1, F | ItemFlags::REMOVED_FROM_CONTAINER)));
        assert!(l.get(150).is_none(), "the drunk potion is gone");
        l.apply(&world(ItemAction::SwapInBelt, 151, belt(1, F | ItemFlags::NEW_ITEM)));
        assert_eq!(slots(&l), [(1, 151), (2, 152)], "the column came down");
        l.apply(&world(ItemAction::RemoveFromBelt, 152, belt(2, F)));
        assert!(l.get(152).is_some(), "a lift to the cursor keeps the item");
        l.apply(&world(ItemAction::ToCursor, 152, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"hp1 "))));
        assert_eq!(slots(&l), [(1, 151)]);
    }

    /// A belt spill (flagged RemoveFromBelt, then `DropToGround` + `OnGround` from no known place)
    /// is a held drop with its clip and sound; an unknown item streaming into the AOI with the same pair is not.
    #[test]
    fn belt_spill_drop_is_a_held_drop_but_an_aoi_arrival_is_not() {
        let mut l = live();
        let belt = |slot: u8, flags: u32| bits(flags, ItemMode::InBelt, stored(slot, 0, None), code(b"hp1 "));
        let ground = |x| ItemLocation::Ground { x, y: 7 };
        l.apply(&world(ItemAction::PutInBelt, 160, belt(5, F)));
        l.apply(&world(ItemAction::RemoveFromBelt, 160, belt(5, F | ItemFlags::REMOVED_FROM_CONTAINER)));
        assert!(l.get(160).is_none());
        l.apply(&world(ItemAction::DropToGround, 160, bits(F, ItemMode::OnGround, ground(3), code(b"hp1 "))));
        assert!(l.held_drop(160), "the spilled potion falls like a held drop");
        l.apply(&world(ItemAction::DropToGround, 161, bits(F, ItemMode::OnGround, ground(4), code(b"hp1 "))));
        assert!(!l.held_drop(161), "an item streaming into the AOI stays at rest");
        // The spill memory ends with the arrival: the same item streaming in again later stays at rest.
        l.apply(&world(ItemAction::GroundToCursor, 160, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"hp1 "))));
        l.remove(160);
        l.apply(&world(ItemAction::DropToGround, 160, bits(F, ItemMode::OnGround, ground(5), code(b"hp1 "))));
        assert!(!l.held_drop(160));
    }

    #[test]
    fn belt_view_resolves_like_the_inventory() {
        let mut l = live();
        let belt = |slot: u8, b: &[u8; 4]| bits(F, ItemMode::InBelt, stored(slot, 0, None), code(b));
        l.apply(&owned(ItemAction::Equip, 140, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Belt), code(b"cap "))));
        l.apply(&owned(ItemAction::PutInBelt, 141, (UNIT_PLAYER, ME), belt(5, b"hp1 ")));
        let mut gnasher = unique_axe(F, Some(QualityData::Unique(QualityRow::Row(0))), ItemStop::Tables, 0);
        gnasher.mode = Some(ItemMode::InBelt);
        gnasher.location = Some(stored(1, 0, None));
        l.apply(&owned(ItemAction::PutInBelt, 142, (UNIT_PLAYER, ME), gnasher));
        l.apply(&owned(ItemAction::PutInBelt, 143, (UNIT_PLAYER, ME), belt(2, b"zzz ")));
        l.apply(&owned(ItemAction::PutInBelt, 144, (UNIT_PLAYER, 9), belt(3, b"hp1 ")));
        let v = l.belt_view();
        assert_eq!(v.equipped.as_deref(), Some("cap"));
        let got: Vec<_> = v.items.iter().map(|i| (i.slot, i.id, i.label.as_str(), i.art.as_deref())).collect();
        assert_eq!(
            got,
            [
                (1, 142, "The Gnasher", Some("data/hd/global/ui/items/weapon/axe/the_gnasher.sprite")),
                (5, 141, "Minor Healing Potion", None),
            ],
            "another player's belt item and a code without a row are left out"
        );
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.contains("zzz") && n.contains("no row")), "{notes:?}");
        assert!(notes.iter().any(|n| n.contains("hp1") && n.contains("HD picture UNRESOLVED")), "{notes:?}");
        assert!(Arc::ptr_eq(&v, &l.belt_view()), "cached until the next change");
        l.remove(141);
        assert_eq!(l.belt_view().items.len(), 1);
    }


    #[test]
    fn compact_event_item_retains_its_base_row_flag_in_hover_facts() {
        let rows = "code\tname\tinvwidth\tinvheight\tEventItem\n\
                    pk1\tKey of Terror\t1\t1\t1\nkey\tKey\t1\t1\t\n";
        let files = Files(HashMap::from([(MISC, rows.to_owned())]), HashSet::new());
        let catalog = Arc::new(ItemCatalog::load(&files, "enUS"));
        let mut live = LiveItems::new(Some(catalog));
        live.set_player(ME);
        bag_item(&mut live, 41, b"pk1 ", 0, 0);
        bag_item(&mut live, 42, b"key ", 1, 0);

        let view = live.view();
        for (id, event_item) in [(41, Some(true)), (42, Some(false))] {
            let item = view.items.iter().find(|item| item.id == id).unwrap();
            assert_eq!((item.hover.quality, item.hover.event_item), (None, event_item));
        }
    }

    #[test]
    fn hover_facts_are_decoded_values_only() {
        let mut l = live();
        l.apply(&world(ItemAction::PutInContainer, 150, unique_axe(F | ItemFlags::ETHEREAL | ItemFlags::BROKEN, Some(QualityData::Unique(QualityRow::Row(0))), ItemStop::Tables, 0)));
        l.apply(&world(ItemAction::PutInContainer, 151, unique_axe(F & !ItemFlags::IDENTIFIED, Some(QualityData::Unique(QualityRow::NotSent)), ItemStop::Tables, 2)));
        // Compact item: no complete header, so no quality; flags only.
        bag_item(&mut l, 152, b"cap ", 4, 0);
        let v = l.view();
        let hover = |id: u32| v.items.iter().find(|i| i.id == id).unwrap().hover.clone();
        assert_eq!(
            hover(150),
            ItemHover {
                name: NameStatus::Final,
                item_level: Some(5),
                quality: Some(HoverQuality::Unique),
                base_name: Some("Hand Axe".into()),
                base_code: Some("hax".into()),
                armor_base_code: None,
                armor_base_defense: None,
                weapon_damage: Default::default(),
                one_hand_enhanced: [false; 2],
                identified: Some(true),
                ethereal: Some(true),
                broken: Some(true),
                title_rule: d2r_assets::item_catalog::ItemTitleRule::Default,
                quest_difficulty: None,
                socketed: Some(false),
                runeword: Some(false),
                // This catalog has no itemtypes.txt: the rune type and the fields after the name are UNRESOLVED.
                rune: None,
                event_item: None,
                sockets: HoverField::Absent,
                durability: HoverField::Unknown,
                quantity: HoverField::Unknown,
                stats: HoverField::Unknown,
                socket_items: HoverField::Absent,
                socket_properties: HoverField::Absent,
                poison_receipt: false,
                rune_letters: None,
                ear_owner: None,
                set_membership: None,
                affixes: None,
            }
        );
        let slots = [(Some(7), None), (None, Some(9)), (None, None)];
        let rare = |flags| axe(153, ItemQuality::Rare, flags, Some(QualityData::Rare { names: Some((2, 1)), affixes: slots }), 1);
        l.apply(&rare(F));
        let affixes = |l: &mut LiveItems| l.view().items.iter().find(|i| i.id == 153).unwrap().hover.affixes;
        assert_eq!(affixes(&mut l), Some(HoverAffixes { prefixes: [7, 0, 0], suffixes: [0, 9, 0] }));
        l.apply(&rare(F & !ItemFlags::IDENTIFIED));
        assert_eq!(affixes(&mut l), None, "an unidentified item keeps its secret");
        let unid = hover(151);
        assert_eq!((unid.quality, unid.identified, unid.base_name), (Some(HoverQuality::Unique), Some(false), None), "label is the base name already");
        assert_eq!(unid.name, NameStatus::Unidentified);
        assert_eq!(unid.item_level, Some(5));
        assert_eq!(hover(152).item_level, None);
        assert_eq!((hover(152).quality, hover(152).identified), (None, Some(true)));
    }

    #[test]
    fn header_level_survives_moves_but_not_unknown_content_or_reuse() {
        let mut l = live();
        let level = |l: &mut LiveItems| l.view().items[0].hover.item_level;
        let header = |level| {
            let mut b = unique_axe(F, None, ItemStop::Truncated { field: "quality data" }, 0);
            b.complete.as_mut().unwrap().item_level = level;
            world(ItemAction::PutInContainer, 150, b)
        };
        l.apply(&header(1));
        assert_eq!(level(&mut l), Some(1));
        l.apply(&header(83));
        assert_eq!(level(&mut l), Some(83), "level alone invalidates the view");
        bag_item(&mut l, 150, b"hax ", 2, 0);
        assert_eq!(level(&mut l), Some(83));
        let partial = bits(F, ItemMode::Stored, stored(2, 0, Some(InvPage::Inventory)), code(b"hax "));
        l.apply(&world(ItemAction::UpdateStats, 150, partial));
        assert_eq!(level(&mut l), None);
        l.apply(&header(72));
        l.remove_unit(150);
        bag_item(&mut l, 150, b"hax ", 0, 0);
        assert_eq!(level(&mut l), None);
        l.apply(&header(63));
        let compact = bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"hax "));
        l.apply(&world(ItemAction::PutInContainer, 150, compact));
        assert_eq!(level(&mut l), None);
    }

    fn axe(id: u32, quality: ItemQuality, flags: u32, data: Option<QualityData>, x: u8) -> ItemPacket {
        let mut b = bits(flags, ItemMode::Stored, stored(x, 0, Some(InvPage::Inventory)), code(b"hax "));
        b.complete = Some(CompleteHeader { sockets_filled: 0, item_level: 5, quality, inv_gfx: None, auto_affix: None });
        b.quality_data = data;
        world(ItemAction::PutInContainer, id, b)
    }

    #[test]
    fn identified_without_a_fresh_record_keeps_the_base_picture_and_pending_name() {
        for (quality, hidden) in [
            (ItemQuality::Unique, QualityData::Unique(QualityRow::NotSent)),
            (ItemQuality::Set, QualityData::Set(QualityRow::NotSent)),
        ] {
            let mut l = live();
            l.apply(&axe(150, quality, F & !ItemFlags::IDENTIFIED, Some(hidden), 0));
            let before = l.view();
            let original = &before.items[0];
            assert_eq!((original.hover.identified, original.hover.name), (Some(false), NameStatus::Unidentified));
            bag_item(&mut l, 150, b"hax ", 1, 0);
            assert_eq!(l.get(150).unwrap().quality_row, WireRow::NotSent);
            let after = l.view();
            let pending = &after.items[0];
            assert_eq!((pending.hover.identified, pending.hover.name), (Some(true), NameStatus::NotDecoded));
            assert_eq!(pending.label, original.label);
            assert_eq!(pending.art, original.art);
            assert_eq!(pending.hover.base_name, None);
        }
    }

    #[test]
    fn instance_names_reach_the_label_only_when_every_part_resolved() {
        let mut l = live();
        let normal = || Some(QualityData::Normal { charm_affix: None, monster_file: None, scroll_type: None });
        l.apply(&axe(160, ItemQuality::Magic, F, Some(QualityData::Magic { affixes: Some((1, 1)) }), 0));
        l.apply(&axe(161, ItemQuality::Rare, F, Some(QualityData::Rare { names: Some((2, 1)), affixes: [(None, None); 3] }), 1));
        l.apply(&axe(162, ItemQuality::Magic, F & !ItemFlags::IDENTIFIED, Some(QualityData::Magic { affixes: None }), 2));
        l.apply(&axe(163, ItemQuality::Magic, F, Some(QualityData::Magic { affixes: Some((0, 2)) }), 3));
        let mut runeword = axe(164, ItemQuality::Normal, F | ItemFlags::RUNEWORD, normal(), 4);
        runeword.item.runeword = Some(20507);
        l.apply(&runeword);
        let mut cut = axe(165, ItemQuality::Normal, F | ItemFlags::RUNEWORD, normal(), 5);
        cut.item.stop = Some(ItemStop::Truncated { field: "runeword" });
        l.apply(&cut);
        l.apply(&world(
            ItemAction::PutInContainer,
            166,
            bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Stored, stored(6, 0, Some(InvPage::Inventory)), code(b"hp1 ")),
        ));
        l.apply(&axe(167, ItemQuality::Superior, F, Some(QualityData::FileIndex(0)), 7));
        let mut named = axe(168, ItemQuality::Magic, F | ItemFlags::PERSONALIZED, Some(QualityData::Magic { affixes: Some((1, 1)) }), 8);
        named.item.personal_name = Some(b"Bob".to_vec());
        l.apply(&named);
        let mut later_runeword = axe(169, ItemQuality::Normal, F | ItemFlags::RUNEWORD, normal(), 9);
        later_runeword.item.runeword = Some(27360);
        l.apply(&later_runeword);
        let v = l.view();
        let got = |id: u32| {
            let i = v.items.iter().find(|i| i.id == id).unwrap();
            (i.label.clone(), i.hover.base_name.clone(), i.hover.name)
        };
        let s = |x: &str| x.to_string();
        assert_eq!(got(160), (s("Sturdy Hand Axe of Health"), None, NameStatus::Final));
        assert_eq!(got(161), (s("Beast Bite"), Some(s("Hand Axe")), NameStatus::Final));
        assert_eq!(got(162), (s("Hand Axe"), None, NameStatus::Unidentified));
        assert_eq!(got(163), (s("Hand Axe"), None, NameStatus::Unresolved), "a part without a string: base name, not final");
        assert_eq!(got(164), (s("Ancients' Pledge"), Some(s("Hand Axe")), NameStatus::Final));
        assert_eq!(got(165), (s("Hand Axe"), None, NameStatus::NotDecoded), "runeword flag, id not decoded");
        assert_eq!(got(166), (s("Minor Healing Potion"), None, NameStatus::Final), "compact item: the base name is the name");
        assert_eq!(got(167), (s("Superior Hand Axe"), None, NameStatus::Final));
        assert_eq!(got(168), (s("Bob's Sturdy Hand Axe of Health"), None, NameStatus::Provisional), "personalized: owner format unconfirmed");
        assert_eq!(got(169), (s("Bulwark"), Some(s("Hand Axe")), NameStatus::Provisional), "runeword id past the stock tables");
        assert_eq!(l.get(161).unwrap().names, WireNames::Rare { prefix: 2, suffix: 1 });
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.starts_with("item 163: name UNRESOLVED") && n.contains("\"of Apocalypse\" has no string")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("item 169: name PROVISIONAL") && n.contains("past the stock 1.14d")), "{notes:?}");
        // Identified later, but the packet stopped before the quality data: the ids are not known yet.
        let mut later = axe(162, ItemQuality::Magic, F, None, 2);
        later.item.stop = Some(ItemStop::Truncated { field: "quality data" });
        l.apply(&later);
        assert_eq!(l.get(162).unwrap().names, WireNames::NotSent);
        let v = l.view();
        let hover = &v.items.iter().find(|i| i.id == 162).unwrap().hover;
        assert_eq!((hover.identified, hover.name), (Some(true), NameStatus::NotDecoded));
    }

    #[test]
    fn owner_names_come_from_the_decoded_owner_and_restart_with_a_reused_id() {
        let mut l = live();
        let ear = |name: &[u8]| Some(ItemBase::Ear { class: 1, level: 30, name: name.to_vec() });
        let ear_bits = |name: &[u8], x: u8| {
            bits(F | ItemFlags::COMPACT_SAVE | ItemFlags::EAR, ItemMode::Stored, stored(x, 0, Some(InvPage::Inventory)), ear(name))
        };
        let magic = || Some(QualityData::Magic { affixes: Some((1, 1)) });
        let personalized = |id: u32, flags: u32, data: Option<QualityData>, x: u8, owner: Option<&[u8]>| {
            let mut p = axe(id, ItemQuality::Magic, flags | ItemFlags::PERSONALIZED, data, x);
            match owner {
                Some(o) => p.item.personal_name = Some(o.to_vec()),
                // The decoder stopped before the personalized name.
                None => p.item.stop = Some(ItemStop::Truncated { field: "personalized name" }),
            }
            p
        };
        l.apply(&world(ItemAction::PutInContainer, 400, ear_bits(b"Marcus", 0)));
        l.apply(&world(ItemAction::PutInContainer, 401, ear_bits(&[0xff], 1)));
        l.apply(&personalized(402, F, magic(), 2, Some(b"Bob")));
        let mut gnasher = unique_axe(F | ItemFlags::PERSONALIZED, Some(QualityData::Unique(QualityRow::Row(0))), ItemStop::Tables, 3);
        gnasher.personal_name = Some(b"Bob".to_vec());
        l.apply(&world(ItemAction::PutInContainer, 403, gnasher));
        // Not identified: no name ids, so no owner line either; the name bytes not decoded: not final.
        l.apply(&personalized(404, F & !ItemFlags::IDENTIFIED, Some(QualityData::Magic { affixes: None }), 4, Some(b"Bob")));
        l.apply(&personalized(405, F, magic(), 5, None));
        let got = |l: &mut LiveItems, id: u32| {
            let v = l.view();
            let i = v.items.iter().find(|i| i.id == id).unwrap();
            (i.label.clone(), i.hover.base_name.clone(), i.hover.name)
        };
        let s = |x: &str| x.to_string();
        assert_eq!(got(&mut l, 400), (s("Marcus' Ear"), None, NameStatus::Provisional), "X form for a name ending in s");
        assert_eq!(got(&mut l, 401), (s("Ear (\u{fffd})"), None, NameStatus::Unresolved), "owner bytes that are not text");
        assert_eq!(got(&mut l, 402), (s("Bob's Sturdy Hand Axe of Health"), None, NameStatus::Provisional));
        assert_eq!(got(&mut l, 403), (s("Bob's The Gnasher"), Some(s("Hand Axe")), NameStatus::Provisional), "the base line stays");
        assert_eq!(got(&mut l, 404), (s("Hand Axe"), None, NameStatus::Unidentified));
        assert_eq!(got(&mut l, 405), (s("Sturdy Hand Axe of Health"), None, NameStatus::NotDecoded));
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.starts_with("item 400: name PROVISIONAL") && n.contains("ending in s")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("item 401: ear name UNRESOLVED") && n.contains("not text")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("item 402: name PROVISIONAL") && n.contains("personalized")), "{notes:?}");
        // The ear's decoded owner class and level reach the hover as raw values; other items have none.
        let owner = |l: &mut LiveItems, id: u32| l.view().items.iter().find(|i| i.id == id).unwrap().hover.ear_owner;
        assert_eq!(owner(&mut l, 400), Some(HoverEarOwner { class: 1, level: 30 }));
        assert_eq!(owner(&mut l, 402), None);

        // Transitions of one live id: each packet's owner bytes replace the last ones, good or not.
        l.apply(&world(ItemAction::PutInContainer, 401, ear_bits(b"Rival", 1)));
        assert_eq!(got(&mut l, 401), (s("Rival's Ear"), None, NameStatus::Final));
        l.apply(&world(ItemAction::PutInContainer, 401, ear_bits(b"50%", 1)));
        assert_eq!(got(&mut l, 401), (s("Ear (50%)"), None, NameStatus::Unresolved), "never the earlier good owner");
        assert!(l.take_notes().iter().any(|n| n.starts_with("item 401: ear name UNRESOLVED") && n.contains("format characters")));
        // A later packet of the same item that stopped before the name keeps the name decoded earlier.
        l.apply(&personalized(402, F, magic(), 2, None));
        assert_eq!(got(&mut l, 402), (s("Bob's Sturdy Hand Axe of Health"), None, NameStatus::Provisional));

        // A reused id: the ear's owner does not carry over to the new item, nor Bob to a new base.
        l.apply(&personalized(400, F, magic(), 0, None));
        assert_eq!(got(&mut l, 400), (s("Sturdy Hand Axe of Health"), None, NameStatus::NotDecoded));
        assert_eq!(l.get(400).unwrap().ear_name, None);
        assert_eq!(owner(&mut l, 400), None);
        l.apply(&world(
            ItemAction::PutInContainer,
            402,
            bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Stored, stored(6, 0, Some(InvPage::Inventory)), code(b"cap ")),
        ));
        assert_eq!(got(&mut l, 402), (s("Cap"), None, NameStatus::Final));
        l.apply(&world(ItemAction::PutInContainer, 402, ear_bits(b"Rival", 6)));
        assert_eq!(got(&mut l, 402), (s("Rival's Ear"), None, NameStatus::Final));
        assert_eq!(owner(&mut l, 402), Some(HoverEarOwner { class: 1, level: 30 }));
    }

    /// Installed table columns, authored headerless compact item bits.
    #[test]
    fn compact_quest_catalogue_layout_reaches_the_offline_item_registry() {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};
        let mut files = HashMap::new();
        files.insert(MISC, "code\ttype\tquest\tquestdiffcheck\nbks\tques\t5\t1\nhp1\thpot\t0\t\nqey\tques\t17\tbad\n".into());
        files.insert(ITEMTYPES, "Code\tEquiv1\tEquiv2\nques\t\t\nhpot\t\t\n".into());
        files.insert(ITEMSTATCOST, "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\nquestitemdifficulty\t356\t2\t0\t\t\n".into());
        let make_registry = |files| {
            let mut registry = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Files(files, HashSet::new()), "enUS"))));
            registry.set_player(ME);
            registry
        };
        let flags = F | ItemFlags::COMPACT_SAVE;
        let send = |registry: &mut LiveItems, action, id, code: Option<&[u8; 4]>, difficulty: Option<u32>| {
            let mut bits = Bits::default();
            bits.put(flags, 32).put(101, 10).put(0, 3).put(0, 4).put(id % 8, 4).put(0, 4).put(1, 3);
            if let Some(code) = code {
                bits.put(u32::from_le_bytes(*code), 32);
                if let Some(difficulty) = difficulty {
                    bits.put(difficulty, 2);
                }
            }
            registry.apply(&world(action, id, d2_items::items::decode_item_bits(&bits.bytes)));
        };
        let difficulty = |registry: &LiveItems, id| registry.get(id).unwrap().compact_quest_difficulty;
        let mut items = make_registry(files.clone());
        send(&mut items, ItemAction::PutInContainer, 460, Some(b"bks "), Some(2));
        assert_eq!(difficulty(&items, 460), TailField::Value(2));
        send(&mut items, ItemAction::PutInContainer, 460, None, None);
        assert_eq!(difficulty(&items, 460), TailField::Value(2), "partial move");
        send(&mut items, ItemAction::UpdateStats, 460, None, None);
        assert_eq!(difficulty(&items, 460), TailField::NotDecoded, "partial content update");
        send(&mut items, ItemAction::PutInContainer, 460, Some(b"bks "), Some(0));
        assert_eq!(difficulty(&items, 460), TailField::Value(0));
        send(&mut items, ItemAction::PutInContainer, 460, Some(b"hp1 "), None);
        assert_eq!(difficulty(&items, 460), TailField::Absent, "reused id");
        send(&mut items, ItemAction::PutInContainer, 461, Some(b"qey "), Some(2));
        assert_eq!(difficulty(&items, 461), TailField::NotDecoded, "unreadable questdiffcheck");

        files.remove(ITEMSTATCOST);
        let mut missing = make_registry(files);
        send(&mut missing, ItemAction::PutInContainer, 460, Some(b"bks "), Some(2));
        assert_eq!(difficulty(&missing, 460), TailField::NotDecoded, "missing stat layout");
        send(&mut missing, ItemAction::PutInContainer, 461, Some(b"hp1 "), None);
        assert_eq!(difficulty(&missing, 461), TailField::Absent, "known absence needs no stat table");
    }

    /// LSB-first bit writer matching the d2-gs parser tests.
    #[derive(Default)]
    struct Bits {
        bytes: Vec<u8>,
        pos: usize,
    }

    impl Bits {
        fn put(&mut self, value: u32, bits: usize) -> &mut Self {
            for i in 0..bits {
                if self.pos % 8 == 0 {
                    self.bytes.push(0);
                }
                *self.bytes.last_mut().unwrap() |= (((value >> i) & 1) as u8) << (self.pos % 8);
                self.pos += 1;
            }
            self
        }
        /// A complete item stored in the bag at column `x`: item level 30, `filled` sockets filled, no graphic or
        /// automatic affix.
        fn complete(flags: u32, code: &[u8; 4], x: u32, filled: u32, quality: u32) -> Self {
            Self::complete_at(flags, code, x, 0, filled, quality)
        }
        /// [`Self::complete`] at bag row `y`.
        fn complete_at(flags: u32, code: &[u8; 4], x: u32, y: u32, filled: u32, quality: u32) -> Self {
            let mut w = Bits::default();
            w.put(flags, 32).put(101, 10).put(0, 3).put(0, 4).put(x, 4).put(y, 4).put(1, 3);
            w.put(u32::from_le_bytes(*code), 32).put(filled, 3).put(30, 7).put(quality, 4).put(0, 1).put(0, 1);
            w
        }
    }

    #[test]
    fn unidentified_wire_level_comes_from_the_seven_header_bits() {
        let mut l = live();
        for level in [1u8, 83] {
            let mut w = Bits::default();
            w.put(F & !ItemFlags::IDENTIFIED, 32).put(101, 10).put(0, 3).put(0, 4).put(0, 4).put(0, 4).put(1, 3);
            w.put(u32::from_le_bytes(*b"hax "), 32).put(0, 3).put(u32::from(level), 7).put(7, 4).put(0, 1).put(0, 1);
            let packet = d2_items::items::decode_item_bits(&w.bytes);
            assert_eq!(packet.complete.map(|h| h.item_level), Some(level));
            l.apply(&world(ItemAction::PutInContainer, 150, packet));
            let view = l.view();
            let hover = &view.items[0].hover;
            assert_eq!(hover.identified, Some(false));
            assert_eq!(hover.item_level, Some(level));
        }
    }

    #[cfg(test)]
    mod belt_vendor_wire {
        use super::*;
        use crate::merchant_price_view::PriceWire;
        use crate::merchant_trade::{TradeDesk, TradeFacts, TradeRefused};
        use crate::merchant_view::MerchantViews;
        use crate::server_stats::{ServerColumns, tests::native_files};
        use ItemAction::{AddToShop, PutInBelt, PutInContainer, RemoveFromBelt, RemoveFromShop, SwapInBelt, SwapInContainer};
        use d2_gs::d2gs::{WorldEvent, decode_world_typed};
        use d2_gs::d2gs_messages::{ServerMessage, s2c};
        use d2_gs::merchant::{MerchantStock, StoreMode};
        use d2_gs::merchant_trade::{RESULT_BOUGHT, RESULT_SOLD, TradeResult};

        const NPC: u32 = 47;
        const POTION: u32 = ItemFlags::IDENTIFIED | ItemFlags::COMPACT_SAVE | ItemFlags::JUST_SAVED;
        const NEW: u32 = d2_items::item_codec::F_NEW;
        const BOUGHT: u32 = 2;

        // The store uses the same page fields as the personal grids. Encode the item header
        // before decoding the whole frame, as on the connected path.
        fn packet(action: ItemAction, id: u32, flags: u32, mode: u32, page: u32, x: u32) -> Vec<u8> {
            let code = if flags & ItemFlags::COMPACT_SAVE == 0 { b"cap " } else { b"hp1 " };
            let mut bits = Bits::default();
            bits.put(flags, 32).put(101, 10).put(mode, 3).put(0, 4).put(x, 4).put(0, 4).put(page, 3).put(u32::from_le_bytes(*code), 32);
            if action == ItemAction::RemoveFromContainer {
                return ServerMessage::ItemOwned(s2c::ItemOwned {
                    action: action.raw(),
                    component: 16,
                    item_id: id,
                    owner_type: UNIT_PLAYER,
                    owner_id: ME,
                    bits: bits.bytes,
                })
                .encode();
            }
            // The preview stops at the code. Its removal has the original unidentified magic cap.
            if flags & (ItemFlags::COMPACT_SAVE | ItemFlags::GAMBLE) == 0 {
                bits.put(0, 3).put(12, 7).put(4, 4).put(0, 2).put(13, 11).put(12, 8).put(12, 9);
            }
            ServerMessage::ItemWorld(s2c::ItemWorld { action: action.raw(), component: 16, item_id: id, bits: bits.bytes }).encode()
        }

        struct Shop {
            items: LiveItems,
            stock: MerchantStock,
            views: MerchantViews,
            prices: PriceWire,
            desk: TradeDesk,
        }

        impl Shop {
            fn new(native: bool) -> Self {
                let columns = if native {
                    ServerColumns::read_d2r(&native_files()).unwrap()
                } else {
                    ServerColumns::Classic {
                        items: d2_items::item_stats::parse_itemstatcost(
                            "Stat\tID\tSave Bits\tSave Add\tSave Param Bits\tValShift\ndurability\t72\t9\t0\t0\t0\n",
                        )
                        .unwrap(),
                        durability_percent: false,
                        state_widths: Ok(Default::default()),
                    }
                };
                let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tmultibuy\n";
                let files = Files(
                    HashMap::from([
                        (WEAPONS, head.into()),
                        (ARMOR, format!("{head}Cap\thelm\tcap\tcap\t2\t2\tinvcap\t0\n")),
                        (MISC, format!("{head}Minor Healing Potion\thpot\thp1\thp1\t1\t1\tinvhp1\t1\n")),
                        (ITEMS_JSON, "[]".into()),
                        (STRING_FILES[0], r#"[{"Key":"hp1","enUS":"Minor Healing Potion"},{"Key":"cap","enUS":"Cap"}]"#.into()),
                    ]),
                    HashSet::new(),
                );
                let mut items = LiveItems::with_server_columns(Some(Arc::new(ItemCatalog::load(&files, "enUS"))), &columns);
                items.set_player(ME);
                let mut stock = MerchantStock::new();
                stock.open(NPC, StoreMode::Trade);
                Self { items, stock, views: MerchantViews::default(), prices: PriceWire::default(), desk: TradeDesk::new() }
            }

            fn receive(&mut self, frame: &[u8]) {
                let (event, used) = decode_world_typed(frame).unwrap().unwrap();
                assert_eq!(used, frame.len());
                match event {
                    WorldEvent::Item(item) => {
                        self.items.apply(&item);
                        self.stock.on_item(&item);
                        self.prices.on_item(&item, &self.items);
                    }
                    WorldEvent::TradeResult(result) => {
                        assert_eq!(self.desk.on_connected_result(&result, Some(self.stock.opens())).len(), 1);
                    }
                    WorldEvent::Message(ServerMessage::ClearCursor(m)) if m.unit_type == UNIT_PLAYER && m.unit_id == ME => {
                        self.items.clear_cursor()
                    }
                    _ => panic!("unexpected frame {:#x}", frame[0]),
                }
            }

            fn facts(&self) -> TradeFacts<'_> {
                TradeFacts { stock: &self.stock, items: &self.items, gold: Some(100), bank: Some(0) }
            }

            fn displayed(&mut self) -> Vec<(u32, u8)> {
                let view = self.views.publish(&self.stock, &mut self.items).unwrap();
                view.items.iter().map(|m| (m.item.id, m.page)).collect()
            }
        }

        #[test]
        fn classic_fixture_belt_frames_never_enter_an_open_store() {
            let mut s = Shop::new(false);
            s.receive(&packet(AddToShop, 0xffff_ff00, POTION | NEW, 0, 4, 0));
            let before = s.stock.revision();
            for body in d2_gs::fixtures::D2GS_LIVE.lines().filter_map(|line| line.strip_prefix("s2c ")) {
                let frame: Vec<_> = (0..body.len()).step_by(2).map(|i| u8::from_str_radix(&body[i..i + 2], 16).unwrap()).collect();
                if frame.starts_with(&[d2_items::items::ITEM_WORLD, PutInBelt.raw()]) {
                    s.receive(&frame);
                }
            }
            assert_eq!(
                s.items.belt().iter().map(|(slot, item)| (*slot, item.code.as_ref().unwrap().as_str())).collect::<Vec<_>>(),
                [(0, "rvl"), (1, "rvl"), (2, "rvl")]
            );
            assert_eq!(s.stock.revision(), before);
            assert_eq!(s.displayed(), [(0xffff_ff00, 3)]);
        }

        #[test]
        fn permanent_stock_buy_to_belt_and_cursor_sale_follow_separate_receipts() {
            for native in [false, true] {
                let mut s = Shop::new(native);
                // Fresh classic creation retains NEW. A native restore has cleared it.
                let starter = POTION | ItemFlags::START_ITEM | if native { 0 } else { NEW };
                for slot in 0..3 {
                    s.receive(&packet(PutInBelt, 10 + slot, starter, 2, 0, slot));
                }
                s.receive(&packet(AddToShop, 30, POTION | NEW, 0, 4, 0));
                assert_eq!(s.displayed(), [(30, 3)]);
                assert_eq!(s.desk.buy(NPC, 10, 3, Some(25), &s.facts()), Err(TradeRefused::NotInStock));
                let buy = s.desk.buy(NPC, 30, 3, Some(25), &s.facts()).unwrap();
                assert_eq!(buy.encode()[0], 0x32);
                s.desk.sent(buy, s.stock.opens(), 10);
                s.receive(&TradeResult { transaction_type: 4, result: RESULT_BOUGHT, unknown: 0, unit_guid: 31, gold: 75 }.encode());
                assert!(s.items.get(31).is_none());
                s.receive(&packet(PutInBelt, 31, POTION | BOUGHT, 2, 0, 3));
                assert_eq!(s.items.belt_view().items.iter().map(|i| i.id).collect::<Vec<_>>(), [10, 11, 12, 31]);
                assert!(s.items.belt_slots_full());
                assert_eq!(s.desk.buy_form(NPC, 30, 3, Some(25), true, &s.facts()), Err(TradeRefused::MultibuyAlreadyFull));
                assert_eq!(s.desk.sell_cursor(NPC, 30, &s.facts()), Err(TradeRefused::NotOnCursor));
                s.receive(&packet(RemoveFromBelt, 10, starter, 4, 0, 0));
                assert_eq!(s.desk.buy(NPC, 30, 3, Some(25), &s.facts()), Err(TradeRefused::CursorBusy));
                let sell = s.desk.sell_cursor(NPC, 10, &s.facts()).unwrap();
                assert_eq!((sell.encode()[0], sell.encode()[9]), (0x33, 4));
                s.desk.sent(sell, s.stock.opens(), 20);
                s.receive(&ServerMessage::ClearCursor(s2c::ClearCursor { unit_type: UNIT_PLAYER, unit_id: ME }).encode());
                s.receive(&TradeResult { transaction_type: 3, result: RESULT_SOLD, unknown: 0, unit_guid: 10, gold: 80 }.encode());
                assert!(s.items.get(10).is_none());
                assert_eq!(s.displayed(), [(30, 3)]);
                assert!(s.items.cursor().is_none());
                assert_eq!(s.items.belt().len(), 3);
            }
        }

        #[test]
        fn only_confirmed_ownerless_moves_override_the_flag() {
            let mut s = Shop::new(false);
            let fresh = POTION | NEW;
            for (action, mode, page) in [(PutInBelt, 2, 1), (SwapInBelt, 4, 4), (SwapInContainer, 0, 2), (SwapInContainer, 0, 3)] {
                s.receive(&packet(action, 70, fresh, mode, page, 0));
                assert!(!s.items.is_local(s.items.get(70).unwrap()));
                assert!(s.displayed().is_empty());
            }
            // A replacement packet can retire an old stock id even without RemoveFromShop.
            s.receive(&packet(AddToShop, 70, POTION, 0, 4, 0));
            assert_eq!(s.displayed(), [(70, 3)]);
            s.receive(&packet(PutInBelt, 70, fresh, 2, 0, 0));
            assert!(s.displayed().is_empty());
            assert!(s.stock.get(70).is_none());
            assert_eq!(s.items.belt()[0].1.id, 70);
            assert_eq!(s.desk.buy(NPC, 70, 3, Some(25), &s.facts()), Err(TradeRefused::NotInStock));
        }

        #[test]
        fn stock_pages_and_gamble_removal_do_not_capture_personal_swaps() {
            let mut s = Shop::new(true);
            for field in 1..=4 {
                s.receive(&packet(AddToShop, 40 + field, POTION | NEW, 0, field, 0));
            }
            assert_eq!(s.displayed(), [(41, 0), (42, 1), (43, 2), (44, 3)]);
            // A new cube output and the shop's misc tab both use field four at (0,0).
            let fresh = POTION | NEW;
            s.receive(&packet(PutInContainer, 50, fresh, 0, 4, 0));
            s.receive(&packet(PutInBelt, 51, fresh, 2, 0, 0));
            s.receive(&packet(PutInBelt, 52, fresh, 2, 0, 1));
            s.receive(&packet(RemoveFromBelt, 51, fresh, 4, 0, 0));
            s.receive(&packet(SwapInContainer, 50, fresh, 4, 0, 0));
            s.receive(&packet(SwapInContainer, 51, fresh, 0, 4, 0));
            assert_eq!(s.items.get(51).unwrap().place, Place::Cube { x: 0, y: 0 });
            assert_eq!(s.items.cursor().unwrap().id, 50);
            s.receive(&packet(SwapInBelt, 52, fresh, 4, 0, 1));
            s.receive(&packet(SwapInBelt, 50, fresh, 2, 0, 1));
            assert_eq!(s.items.cursor().unwrap().id, 52);
            assert_eq!(s.items.belt()[0].1.id, 50);
            assert_eq!(s.displayed(), [(41, 0), (42, 1), (43, 2), (44, 3)]);
            s.receive(&packet(RemoveFromShop, 44, fresh, 4, 4, 0));
            assert_eq!(s.displayed(), [(41, 0), (42, 1), (43, 2)]);
            assert_eq!(s.items.cursor().unwrap().id, 52);

            s.receive(&packet(PutInContainer, 52, fresh, 0, 1, 0));
            let bag = Location::Bag { column: 0, row: 0 };
            assert_eq!(s.desk.sell(NPC, 41, bag, &s.facts()), Err(TradeRefused::NotOwnAt));
            let sell = s.desk.sell(NPC, 52, bag, &s.facts()).unwrap();
            assert_eq!((sell.encode()[0], sell.encode()[9]), (0x33, 0));
            s.desk.sent(sell, s.stock.opens(), 10);
            s.receive(&packet(ItemAction::RemoveFromContainer, 52, fresh | ItemFlags::REMOVED_FROM_CONTAINER, 0, 1, 0));
            s.receive(&TradeResult { transaction_type: 3, result: RESULT_SOLD, unknown: 0, unit_guid: 52, gold: 105 }.encode());
            assert!(s.items.get(52).is_none());
            assert_eq!(s.displayed(), [(41, 0), (42, 1), (43, 2)]);

            s.stock.open(NPC, StoreMode::Gamble);
            let gamble = ItemFlags::JUST_SAVED | ItemFlags::GAMBLE | NEW;
            s.receive(&packet(AddToShop, 60, gamble, 0, 1, 0));
            assert_eq!(s.displayed(), [(60, 0)]);
            let preview = s.items.get(60).unwrap().clone();
            assert!(s.prices.gamble_header(&preview).is_some());
            s.receive(&packet(RemoveFromShop, 60, gamble & !ItemFlags::GAMBLE, 4, 1, 0));
            assert!(s.prices.gamble_header(&preview).is_none());
            assert!(s.displayed().is_empty());
            assert!(s.items.get(60).is_none());
            s.items.reset_ground();
            s.stock.reset_act();
            assert!(s.views.publish(&s.stock, &mut s.items).is_none());
            assert_eq!(s.items.items().count(), 2);
        }
    }

    fn check_d2r_resistances(catalog: Arc<ItemCatalog>, columns: &crate::server_stats::ServerColumns) {
        use crate::server_stats::ServerColumns;

        let mut live = LiveItems::with_server_columns(Some(Arc::clone(&catalog)), columns);
        live.set_player(ME);
        let tables = live.stat_tables.as_ref().unwrap();
        assert!(tables.writer_widths && !tables.server, "native columns");
        let mut cap = Bits::complete(F, b"cap ", 0, 0, 4);
        cap.put(0, 22).put(13, 11).put(12, 8).put(12, 9);
        let values = [(36u16, -200i64), (37, -1), (39, -113), (41, 0), (43, 56), (45, 311)];
        for (id, value) in values {
            cap.put(u32::from(id), 9).put((value + 200) as u32, 9);
        }
        cap.put(511, 9);
        live.apply(&world(ItemAction::PutInContainer, 101, d2_items::items::decode_item_bits(&cap.bytes)));
        let stats = live.get(101).unwrap().own_stats();
        for (id, value) in values {
            assert_eq!(stats.active_total(id, 0), Some(value), "native stat {id}");
        }

        // Same catalog, classic writer. Fire uses an 8-bit biased value before the terminator.
        let classic = ServerColumns::Classic {
            items: d2_items::item_stats::parse_itemstatcost(
                "Stat\tID\tSave Bits\tSave Add\tSave Param Bits\tValShift\nfireresist\t39\t8\t50\t0\t0\n",
            ).unwrap(),
            durability_percent: false,
            state_widths: Ok(Default::default()),
        };
        let mut live = LiveItems::with_server_columns(Some(catalog), &classic);
        assert!(live.stat_tables.as_ref().unwrap().server);
        live.set_player(ME);
        let mut cap = Bits::complete(F, b"cap ", 0, 0, 4);
        cap.put(0, 22).put(13, 11).put(12, 8).put(12, 9).put(39, 9).put(33, 8).put(511, 9);
        live.apply(&world(ItemAction::PutInContainer, 102, d2_items::items::decode_item_bits(&cap.bytes)));
        assert_eq!(live.get(102).unwrap().own_stats().active_total(39, 0), Some(-17));
    }

    #[test]
    fn d2r_live_items_preserve_signed_values_and_classic_offsets() {
        use crate::server_stats::{ServerColumns, tests::native_files};
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};

        let native = ServerColumns::read_d2r(&native_files()).unwrap();
        // Catalog only supplies base and tail facts. It has no resistance rows to borrow.
        let files = Files(HashMap::from([
            (ARMOR, "code\ttype\tstackable\tinvwidth\tinvheight\ncap\thelm\t0\t2\t2\n".into()),
            (ITEMTYPES, "Code\tEquiv1\nhelm\tarmo\narmo\t\n".into()),
            (ITEMSTATCOST, "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\n\
                armorclass\t31\t11\t10\t\t\ndurability\t72\t9\t0\t\t\nmaxdurability\t73\t8\t0\t\t\nitem_numsockets\t194\t4\t0\t\t\n".into()),
        ]), HashSet::new());
        check_d2r_resistances(Arc::new(ItemCatalog::load(&files, "enUS")), &native);
    }

    #[test]
    #[ignore = "requires installed D2R build 95032 (D2R_GAME_FILES)"]
    fn installed_d2r_95032_live_items_and_state_columns() {
        use crate::server_stats::ServerColumns;
        use d2_gs::unit_states::SendWidth;

        let files = d2r_assets::gamefiles::require();
        assert_eq!(crate::native_profile::installed_profile().unwrap().build, 95032);
        let columns = ServerColumns::read_d2r(files).unwrap();
        let ServerColumns::D2r { items, state_widths, .. } = &columns else { panic!("native writer") };
        assert_eq!(items.len(), 368);
        assert_eq!(items.get(212).unwrap().name, "passive_mastery_gethit_rate");
        assert_eq!(items.get(213).unwrap().name, "passive_mastery_attack_speed");
        let (extra, name) = TotalStat::ExtraStack.id_name();
        let row = items.get(extra).unwrap();
        assert_eq!((extra, row.name.as_str(), row.save_bits, row.save_add), (254, name, 8, 0));
        assert_eq!(items.get(112).unwrap().save_add, -1);
        assert_eq!(items.get(83).unwrap().param_bits, 3);
        assert_eq!(items.get(6).unwrap().val_shift, 8);
        for id in [36, 37, 39, 41, 43, 45] {
            assert_eq!(state_widths[&id], SendWidth { bits: 9, param_bits: 0, signed: true });
        }
        for id in [166, 342, 343, 344, 345, 346, 347, 348] {
            assert_eq!(state_widths[&id].param_bits, 16);
        }
        check_d2r_resistances(Arc::new(ItemCatalog::load(files, "enUS")), &columns);
    }

    /// Every identified fixture item must decode its stat lists to the end with the
    /// classic server's columns (`server_stats`, the host 1.14d itemstatcost.txt in `D2R_CLASSIC_ITEMSTATCOST`),
    /// and a missing table refuses the stats. The installed columns are counted for comparison.
    #[test]
    #[ignore = "requires the installed archive (D2R_GAME_FILES) and the host 1.14d table (D2R_CLASSIC_ITEMSTATCOST)"]
    fn installed_wire_live_items_decode_with_the_server_columns() {
        use crate::server_stats::ServerColumns;
        const LIVE: &str = d2_gs::fixtures::D2GS_LIVE;
        let files = d2r_assets::gamefiles::require();
        let catalog = Arc::new(ItemCatalog::load(files, "enUS"));
        let path = std::env::var_os("D2R_CLASSIC_ITEMSTATCOST").expect("set D2R_CLASSIC_ITEMSTATCOST");
        let classic = ServerColumns::read(std::path::Path::new(&path));
        assert!(matches!(classic, ServerColumns::Classic { .. }), "{classic:?}");
        let packets: Vec<ItemPacket> = LIVE
            .lines()
            .filter_map(|l| l.strip_prefix("s2c "))
            .map(|hex| (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap()).collect::<Vec<u8>>())
            .filter(|f| matches!(f[0], 0x9c | 0x9d))
            .filter_map(|f| d2_items::items::decode_item_packet(&f).ok().flatten().map(|(p, _)| p))
            .collect();
        let count = |server: &ServerColumns| {
            let (mut complete, mut broken) = (0, Vec::new());
            for packet in &packets {
                let mut items = LiveItems::with_server_columns(Some(catalog.clone()), server);
                items.apply(packet);
                let Some(item) = items.items().next() else { continue };
                if let InstanceTail::Decoded { tail, stats, .. } = &item.tail
                    && tail.stat_lists == StatLists::Present
                {
                    if stats.stop.is_none() && stats.end_bit.is_some() { complete += 1 } else { broken.push(item.id) }
                }
            }
            (complete, broken)
        };
        let (ok, broken) = count(&classic);
        let (installed_ok, installed_broken) = count(&ServerColumns::Installed);
        println!("live item fixture: {} item frames; 1.14d columns {ok} complete {} broken; installed {installed_ok} complete {} broken",
            packets.len(), broken.len(), installed_broken.len());
        assert!(ok > 0 && broken.is_empty(), "1.14d columns broke items {broken:?}");
        let missing = ServerColumns::Missing("test".into());
        let items = LiveItems::with_server_columns(Some(catalog.clone()), &missing);
        assert!(items.stat_tables.is_none());
    }

    #[test]
    #[ignore = "requires installed French item naming tables (D2R_GAME_FILES)"]
    fn installed_french_instance_names_reach_the_inventory_view() {
        let files = d2r_assets::gamefiles::require();
        let mut items = LiveItems::new(Some(Arc::new(ItemCatalog::load(files, "frFR"))));
        items.set_player(ME);
        // Authored item bits using installed name records, under the known legacy packet layout.
        let mut rare = Bits::complete(F, b"hax ", 0, 0, 6);
        rare.put(156, 8).put(1, 8).put(0, 6).put(0, 22).put(28, 8).put(20, 9).put(511, 9);
        let mut pledge = Bits::complete(F | ItemFlags::RUNEWORD | ItemFlags::SOCKETED, b"lrg ", 2, 3, 2);
        pledge.put(20507, 16).put(0, 22).put(23, 11).put(24, 8).put(18, 9).put(3, 4).put(511, 9).put(511, 9);
        for (id, packet) in [(460, rare), (461, pledge)] {
            let decoded = d2_items::items::decode_item_bits(&packet.bytes);
            items.apply(&world(ItemAction::PutInContainer, id, decoded));
        }
        let view = items.view();
        for (id, title, base) in [(460, "Morsure de la bête", "Hache de poing"), (461, "Anathème des Anciens", "Grand bouclier")] {
            let item = view.items.iter().find(|item| item.id == id).unwrap();
            assert_eq!((item.label.as_str(), item.hover.base_name.as_deref(), item.hover.name),
                (title, Some(base), NameStatus::Final));
        }
    }

    // The native writer keeps the filler rolls out of the host's lists. Check the hover inputs after each receipt.
    #[cfg(test)]
    fn check_native_jewel_socket(live: &mut LiveItems, bytes: &[u8], row: u16, title: &str, art: &str, classic_art: Option<&str>) {
        const HOST: u32 = 92;
        const CHILD: u32 = 93;
        let mut cap = Bits::complete(F | ItemFlags::SOCKETED, b"cap ", 2, 1, 2);
        cap.put(13, 11).put(12, 8).put(12, 9).put(1, 4);
        let mut expected = Vec::new();
        if row == 420 {
            cap.put(57, 9).put(975, 10).put(975, 10).put(25, 9);
            for (id, value) in [(57, 975), (58, 975), (59, 25)] {
                expected.push(HoverStat { id, param: 0, value });
            }
        }
        cap.put(79, 9).put(137, 9).put(511, 9);
        live.apply(&world(ItemAction::PutInContainer, HOST, d2_items::items::decode_item_bits(&cap.bytes)));

        // `filler`: the gold the jewel adds of its own, `None` while its rolls are not known.
        let check = |live: &mut LiveItems, slot: HoverSocketSlot, gold: i64, filler: Option<i64>| {
            let bag = live.view();
            assert!(bag.items.iter().all(|i| i.id != CHILD));
            let hover = &bag.items.iter().find(|i| i.id == HOST).unwrap().hover;
            assert_eq!(hover.socket_items, HoverField::Value(vec![slot]), "{title}");
            match (&hover.socket_properties, filler) {
                (HoverField::Value(children), Some(own)) => {
                    let [child] = children.as_slice() else { panic!("{title}: {children:?}") };
                    assert_eq!((child.id, child.source), (CHILD, crate::presentation::HoverSocketPropertySource::JewelBase));
                    assert_eq!(child.stats.iter().filter(|s| s.id == 79).map(|s| s.value).sum::<i64>(), own, "{title}");
                    assert!(child.stats.iter().any(|s| s.id == 201), "{title}");
                }
                (HoverField::Unknown, None) => assert!(hover.socket_tooltip_stats().is_none()),
                got => panic!("{title}: {got:?}"),
            }
            let HoverField::Value(lists) = &hover.stats else { panic!("missing host stats for {title}") };
            let mut stats = expected.clone();
            stats.push(HoverStat { id: 79, param: 0, value: gold });
            assert!(lists.complete);
            assert_eq!(lists.base, stats, "{title}");
            assert_eq!(lists.own_poison_sources(), (row == 420).then_some(1));
        };
        // Reuse the full loose-jewel payload and supply its new decoded socket location.
        let attach = |live: &mut LiveItems, raw: &[u8]| {
            let mut child = d2_items::items::decode_item_bits(raw);
            child.mode = Some(ItemMode::Socketed);
            child.location = Some(stored(0, 0, None));
            live.apply(&owned(ItemAction::ItemInSocket, CHILD, (UNIT_ITEM, HOST), child));
        };
        let filled = HoverSocketSlot::Filled(HoverSocketItem {
            id: CHILD, label: title.into(), art: Some(art.into()), classic_art: classic_art.map(str::to_owned),
        });
        check(live, HoverSocketSlot::Unknown, 37, None);
        attach(live, bytes);
        assert_eq!(live.get(CHILD).unwrap().own_stats().active_total(79, 0), Some(37));
        check(live, filled.clone(), 37, Some(37));
        live.apply_stat(&cmd::ItemStat { item: ItemGuid(HOST), stat: 79, layer: 0, value: 44 });
        check(live, filled.clone(), 44, Some(0));

        // A truncated stat list can still carry a complete identity. No stale rolls.
        attach(live, &bytes[..bytes.len() - 2]);
        assert!(matches!(live.get(CHILD).unwrap().own_stats(), OwnStats::Unknown));
        check(live, filled, 44, None);
        let hidden = Bits::complete(F & !ItemFlags::IDENTIFIED, b"cjw ", 0, 0, 7);
        attach(live, &hidden.bytes);
        let bag = live.view();
        let host = bag.items.iter().find(|i| i.id == HOST).unwrap();
        let HoverField::Value(slots) = &host.hover.socket_items else { panic!("missing socket") };
        let [HoverSocketSlot::Filled(child)] = slots.as_slice() else { panic!("missing jewel") };
        assert_eq!(child.id, CHILD);
        assert_eq!(child.label, "Jewel");
        assert!(!child.art.as_deref().is_some_and(|p| p.contains("/fragment_")));
        check(live, slots[0].clone(), 44, None);
        live.remove(CHILD);
        check(live, HoverSocketSlot::Unknown, 44, None);
        live.remove(HOST);
    }

    #[test]
    #[ignore = "requires installed native RotW tables and item art (D2R_GAME_FILES)"]
    fn installed_native_colossal_jewel_identity_and_tooltips() {
        check_installed_colossal_jewels(|live, bytes, _, _, _| {
            live.apply(&owned(ItemAction::PutInContainer, 91, (0, ME), d2_items::items::decode_item_bits(bytes)));
        });
    }

    #[cfg(test)]
    fn native_jewel_case(name: &str) {
        // Process-wide rules must be selected before any item observation.
        let module = module_path!().split_once("::").unwrap().1;
        let case = format!("{module}::{name}");
        let args: Vec<_> = std::env::args().skip(1).collect();
        assert_eq!(args, ["realm", "--ignored", "--exact", "--test-threads=1", "--nocapture", case.as_str(), "--", "--d2r"]);
        crate::ruleset::startup_args().unwrap();
        d2r_assets::gamefiles::require();
        assert!(!d2r_assets::gamefiles::offline());
        crate::ruleset::bind_installed_profile().unwrap();
        assert_eq!(crate::ruleset::d2r_profile().build, 95032);
    }

    #[test]
    #[ignore = "isolated native 95032 process, installed English item tables and art"]
    fn installed_colossal_jewels_require_confirmed_ground_pickup() {
        use crate::ground_pick::{ground_items, pickup_action};
        use crate::inventory_actions::{GroundRejected, plan_ground_pickup};
        use crate::presentation::Action;
        use d2_items::items::decode_item_bits;

        native_jewel_case("installed_colossal_jewels_require_confirmed_ground_pickup");
        let mut previous_key = None;
        check_installed_colossal_jewels(|live, bytes, row, _, _| {
            // Reuse the removed item's GUID for each new, still unidentified drop.
            live.remove(91);
            let hidden = F & !ItemFlags::IDENTIFIED;
            let mut first = None;
            for (action, mode, expected) in [
                (ItemAction::AddToGround, 5, ItemMode::Dropping),
                (ItemAction::OnGround, 3, ItemMode::OnGround),
            ] {
                let mut ground = Bits::default();
                ground.put(hidden, 32).put(101, 10).put(mode, 3).put(5001, 16).put(5100, 16);
                ground.put(u32::from_le_bytes(*b"cjw "), 32).put(0, 3).put(30, 7).put(7, 4).put(0, 2);
                let decoded = decode_item_bits(&ground.bytes);
                assert_eq!(decoded.mode, Some(expected));
                live.apply(&world(action, 91, decoded));
                let items = ground_items(live);
                let [g] = items.as_slice() else { panic!("expected one ground jewel for row {row}") };
                assert_eq!((g.key.id, g.subtile, g.code.as_deref()), (91, [5001, 5100], Some("cjw")));
                assert_ne!(previous_key, Some(g.key), "stale spawn for row {row}");
                assert_ne!(g.arrival, 0);
                assert_eq!(*first.get_or_insert((g.key, g.arrival)), (g.key, g.arrival));
                assert_eq!((g.label.as_deref(), g.hover.name, g.hover.identified), (Some("Jewel"), NameStatus::Unidentified, Some(false)));
                assert!(!g.art.as_deref().is_some_and(|p| p.contains("/fragment_")));
                assert_eq!(live.get(91).unwrap().quality_row, WireRow::NotSent);
                assert!(live.get(91).unwrap().own_stats().active_total(79, 0).is_none());
            }
            let (key, _) = first.unwrap();
            if let Some(old) = previous_key.replace(key) {
                assert_eq!(plan_ground_pickup(live, old.id, old.spawn, true), Err(GroundRejected::Reused));
            }
            assert!(matches!(pickup_action(Some(key), true, true),
                Some(Action::PickUpGroundItem { item_id: 91, spawn, to_cursor: true }) if spawn == key.spawn));
            assert_eq!(plan_ground_pickup(live, key.id, key.spawn, true),
                Ok(ItemCommand::PickUpFromGround { item: ItemGuid(91), to_cursor: true }));
            assert!(live.cursor().is_none() && live.view().items.is_empty());
            assert_eq!(ground_items(live)[0].key, key);

            let cursor = bits(hidden, ItemMode::OnCursor, stored(0, 0, None), code(b"cjw "));
            live.apply(&world(ItemAction::GroundToCursor, 91, cursor));
            assert!(ground_items(live).is_empty() && live.view().items.is_empty());
            let held = live.cursor_view().unwrap();
            assert_eq!((held.id, held.label.as_str(), held.size), (91, "Jewel", Some([1, 1])));
            assert!(!held.art.as_deref().is_some_and(|p| p.contains("/fragment_")));

            let bag = Bits::complete(hidden, b"cjw ", 0, 0, 7);
            live.apply(&owned(ItemAction::PutInContainer, 91, (0, ME), decode_item_bits(&bag.bytes)));
            assert!(live.cursor().is_none() && ground_items(live).is_empty());
            let view = live.view();
            let [item] = view.items.as_slice() else { panic!("missing unidentified pickup") };
            assert_eq!((item.id, item.label.as_str(), item.hover.name), (91, "Jewel", NameStatus::Unidentified));
            assert!(!item.art.as_deref().is_some_and(|p| p.contains("/fragment_")));
            live.apply(&owned(ItemAction::UpdateStats, 91, (0, ME), decode_item_bits(bytes)));
            assert_eq!(live.get(91).unwrap().spawn, key.spawn);
            assert_eq!(plan_ground_pickup(live, key.id, key.spawn, true), Err(GroundRejected::NotOnGround));
            eprintln!("confirmed jewel row={row} spawn={} ground -> cursor -> bag -> identified", key.spawn);
        });
    }

    #[test]
    #[ignore = "isolated native 95032 process, installed English item tables and art"]
    fn installed_colossal_jewels_short_updates_require_fresh_identity() {
        use d2_items::items::decode_item_bits;

        native_jewel_case("installed_colossal_jewels_short_updates_require_fresh_identity");
        check_installed_colossal_jewels(|live, bytes, row, title, art| {
            let full = owned(ItemAction::PutInContainer, 91, (0, ME), decode_item_bits(bytes));
            let short = |flags| {
                // Twelve bytes reach the base code, but end before quality and row.
                let payload = Bits::complete(flags, b"cjw ", 1, 0, 7);
                let item = decode_item_bits(&payload.bytes[..12]);
                assert_eq!(item.flags, Some(ItemFlags(flags)));
                assert_eq!(item.location, Some(stored(1, 0, Some(InvPage::Inventory))));
                assert_eq!(item.base, code(b"cjw "));
                assert!(item.complete.is_none() && item.quality_data.is_none());
                owned(ItemAction::PutInContainer, 91, (0, ME), item)
            };
            let hidden = F & !ItemFlags::IDENTIFIED;
            live.apply(&full);
            live.apply(&short(F));
            let known = live.get(91).unwrap();
            assert_eq!(known.quality_row, WireRow::Row(row));
            assert_eq!(known.place, Place::Bag { x: 1, y: 0 });
            assert_eq!(known.own_stats().active_total(79, 0), Some(37));
            assert_eq!(sunder::retained_row(known, Some(ItemFlags(hidden)), false), WireRow::Row(row));
            assert_eq!(sunder::retained_row(known, None, true), WireRow::Row(row));
            let mut other = (*known).clone();
            other.code = ItemCode::new("jew");
            assert_eq!(sunder::retained_row(&other, Some(ItemFlags(hidden)), true), WireRow::Row(row));
            other.code = ItemCode::new("cjw");
            other.quality_row = WireRow::Row(419);
            assert_eq!(sunder::retained_row(&other, Some(ItemFlags(hidden)), true), WireRow::Row(419));
            let bag = live.view();
            let item = &bag.items[0];
            assert_eq!((item.label.as_str(), item.art.as_deref()), (title, Some(art)));

            let check_hidden = |live: &mut LiveItems, identified| {
                let current = live.get(91).unwrap();
                assert_eq!(current.quality_row, WireRow::NotSent, "stale identity {row}");
                assert!(current.own_stats().active_total(79, 0).is_none());
                let bag = live.view();
                let [item] = bag.items.as_slice() else { panic!("missing jewel {row}") };
                assert_eq!(item.hover.identified, Some(identified));
                let status = if identified { NameStatus::NotDecoded } else { NameStatus::Unidentified };
                assert_eq!((item.label.as_str(), item.hover.name), ("Jewel", status));
                assert!(!item.art.as_deref().is_some_and(|p| p.contains("/fragment_")));
                assert!(!matches!(&item.hover.stats, HoverField::Value(lists) if !lists.base.is_empty()));
            };
            live.apply(&short(hidden));
            check_hidden(live, false);
            live.apply(&short(F));
            check_hidden(live, true);
            live.apply(&full);
            assert_eq!(live.get(91).unwrap().quality_row, WireRow::Row(row));
            let explicit = Bits::complete(hidden, b"cjw ", 0, 0, 7);
            live.apply(&owned(ItemAction::PutInContainer, 91, (0, ME), decode_item_bits(&explicit.bytes)));
            check_hidden(live, false);
            live.apply(&full);
            eprintln!("jewel row={row} short move, hide, flags only, explicit hide and fresh identity");
        });
    }

    // Share all installed row, sprite, modifier and socket assertions across receipt paths.
    #[cfg(test)]
    fn check_installed_colossal_jewels(mut receive: impl FnMut(&mut LiveItems, &[u8], u16, &str, &str)) {
        use crate::classic_tables::{ClassicFiles, TableView};
        use crate::server_stats::ServerColumns;
        use d2_tables::table::Table;
        use d2r_ui::item_stat_lines::{self, SkillNames, StatSource, StatText, StatValue};

        let files = d2r_assets::gamefiles::require();
        let columns = ServerColumns::read_d2r(files).unwrap();
        let ServerColumns::D2r { itemstatcost, .. } = &columns else { panic!("native columns") };
        let view = ClassicFiles::with_view(files, TableView::D2r(Ok(itemstatcost.as_ref())));
        let catalog = Arc::new(ItemCatalog::load(&view, "enUS"));
        let entry = catalog.resolve(&ItemCode::new("cjw").unwrap()).unwrap();
        assert_eq!(entry.type_code, "cjwl");
        assert!(entry.is_type("jewl") && entry.is_type("sock"));
        let unique = Table::parse(UNIQUEITEMS, &view.read(UNIQUEITEMS).unwrap());
        let records = unique.records();
        let names = SkillNames::load(|path| view.read(path)).unwrap();
        let text = StatText::load(|path| view.read(path)).unwrap();
        let mut live = LiveItems::with_server_columns(Some(catalog), &columns);
        live.set_player(ME);

        // Authored owned items. Use distinct interior rolls for skill damage, pierce and the three common bonuses.
        for (row, title, element, skill, level, spell, mastery, pierce, damage) in [
            (420u16, "Defender's Bile", "Poison", 68u32, 25u32, "Bone Armor", 332u32, 336u32, "+95 poison damage over 1 second"),
            (421, "Guardian's Thunder", "Lightning", 235, 25, "Cyclone Armor", 330, 334, "Adds 1-75 lightning damage"),
            (422, "Protector's Frost", "Cold", 40, 25, "Frozen Armor", 331, 335, "Adds 10-30 cold damage"),
            (423, "Defender's Fire", "Fire", 46, 25, "Blaze", 329, 333, "Adds 20-60 fire damage"),
            (424, "Protector's Stone", "Physical", 267, 15, "Fade", 17, 366, "Adds 10-30 damage"),
            (425, "Guardian's Light", "Magic", 387, 25, "Psychic Ward", 357, 358, "Adds 15-35 magic damage"),
        ] {
            let record = records[usize::from(row)];
            assert_eq!(unique.int(record, "*ID"), i64::from(row));
            let cell = |key| unique.get(record, key);
            assert_eq!((cell("index"), cell("code"), cell("lvl req")), (title, "cjw", "75"));
            assert!(cell("prop1").eq_ignore_ascii_case("gethit-skill"));
            let proc = (unique.int(record, "par1"), cell("min1"), unique.int(record, "max1"));
            assert_eq!(proc, (i64::from(skill), "1", i64::from(level)));

            let param = (skill << 6) | level;
            let mut bits = Bits::complete(F, b"cjw ", 0, 0, 7);
            bits.put(u32::from(row), 12);
            match row {
                420 => bits.put(57, 9).put(975, 10).put(975, 10).put(25, 9),
                421 => bits.put(50, 9).put(1, 6).put(75, 10),
                422 => bits.put(54, 9).put(10, 8).put(30, 9).put(125, 8),
                423 => bits.put(48, 9).put(20, 8).put(60, 9),
                424 => bits.put(17, 9).put(41, 9).put(41, 9).put(21, 9).put(10, 6).put(22, 9).put(30, 7),
                425 => bits.put(52, 9).put(15, 8).put(35, 9),
                _ => unreachable!(),
            };
            bits.put(79, 9).put(137, 9).put(80, 9).put(123, 8).put(85, 9).put(54, 9);
            bits.put(201, 9).put(param, 16).put(1, 7);
            if mastery != 17 {
                bits.put(mastery, 9).put(57, 9);
            }
            bits.put(pierce, 9).put(9, 8).put(511, 9);
            let path = format!("data/hd/global/ui/items/misc/body_part/fragment_{}.sprite", element.to_ascii_lowercase());
            receive(&mut live, &bits.bytes, row, title, &path);
            assert_eq!(live.get(91).unwrap().quality_row, WireRow::Row(row));
            let bag = live.view();
            let [item] = bag.items.as_slice() else { panic!("missing {title}") };
            assert_eq!((item.label.as_str(), item.hover.name, item.size), (title, NameStatus::Final, [1, 1]));
            assert_eq!((item.hover.base_code.as_deref(), item.hover.base_name.as_deref()), (Some("cjw"), Some("Jewel")));
            assert_eq!(item.art.as_deref(), Some(path.as_str()), "{title}");
            let HoverField::Value(lists) = &item.hover.stats else { panic!("missing stats on {title}") };
            assert!(lists.complete, "{title}");
            assert!(lists.base.contains(&HoverStat { id: 201, param, value: 1 }), "{title}");
            let stats = lists.base.iter().map(|s| StatValue { id: s.id, param: s.param, value: s.value }).collect();
            let source = match lists.own_poison_sources() {
                Some(n) => StatSource::Socketed { stats, poison_sources: Some(n) },
                None => StatSource::Lists { stats, complete: lists.complete },
            };
            let lines = item_stat_lines::property_lines_with_level(Some(&text), &names, &source, None);
            let shown = item_stat_lines::snapshot(Some(&text), &lines);
            assert_eq!(shown.len(), 7, "{title} {shown:?}");
            assert_eq!(shown[0], format!("1% Chance to cast level {level} {spell} when struck"), "{title}");
            // The installed poison template can use the plural even for one second.
            let has_damage = shown.iter().any(|line| line == damage || (row == 420 && line.strip_suffix('s') == Some(damage)));
            assert!(has_damage, "{title} {shown:?}");
            let (bonus, resist) = if row == 424 {
                ("+41% Enhanced Damage".to_owned(), "Physical Damage")
            } else {
                (format!("+7% to {element} Skill Damage"), element)
            };
            assert!(shown.contains(&bonus), "{title} {shown:?}");
            assert!(shown.contains(&format!("-9% to Enemy {resist} Resistance")), "{title} {shown:?}");
            assert_eq!(&shown[4..], &[
                "+4% to Experience Gained", "37% Extra Gold from Monsters", "23% Better Chance of Getting Magic Items",
            ], "{title}");
            let classic = item.classic_art.clone();
            check_native_jewel_socket(&mut live, &bits.bytes, row, title, &path, classic.as_deref());
        }

        // An unidentified update cannot disclose the unique. An ordinary jewel cannot use its row either.
        for (code, flags, status) in [
            (b"cjw ", F & !ItemFlags::IDENTIFIED, NameStatus::Unidentified),
            (b"jew ", F, NameStatus::Unresolved),
        ] {
            let mut bits = Bits::complete(flags, code, 0, 0, 7);
            if flags == F {
                bits.put(420, 12).put(511, 9);
            }
            live.apply(&owned(ItemAction::PutInContainer, 91, (0, ME), d2_items::items::decode_item_bits(&bits.bytes)));
            let bag = live.view();
            let item = &bag.items[0];
            assert_eq!((item.label.as_str(), item.hover.name), ("Jewel", status));
            assert!(!matches!(&item.hover.stats, HoverField::Value(lists) if !lists.base.is_empty()));
            assert!(!item.art.as_deref().is_some_and(|p| p.contains("/fragment_")));
        }
    }

    // Authored 0x9C inventory packets. The archive supplies item records and available art.
    fn sunder_inventory_packet(
        id: u32,
        column: u32,
        base: &[u8; 4],
        quality: u32,
        quality_row: u32,
        gfx: Option<u32>,
        identified: bool,
    ) -> ItemPacket {
        let flags = if identified { F } else { F & !ItemFlags::IDENTIFIED };
        let mut bits = Bits::default();
        bits.put(flags, 32).put(101, 10).put(0, 3).put(0, 4).put(column, 4).put(0, 4).put(1, 3);
        bits.put(u32::from_le_bytes(*base), 32).put(0, 3).put(83, 7).put(quality, 4);
        if let Some(gfx) = gfx {
            bits.put(1, 1).put(gfx, 3);
        } else {
            bits.put(0, 1);
        }
        bits.put(0, 1);
        if identified {
            if quality == 4 {
                bits.put(0, 22);
            } else {
                bits.put(quality_row, 12);
            }
        }
        let mut bytes = vec![0x9c, 4, (8 + bits.bytes.len()) as u8, 0];
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&bits.bytes);
        let (packet, used) = d2_items::items::decode_item_packet(&bytes).unwrap().unwrap();
        assert_eq!(used, bytes.len());
        packet
    }

    #[test]
    #[ignore = "requires the installed D2R 3.3.93847 archive"]
    fn installed_sunder_inventory_art_respects_rows_wire_indices_and_overrides() {
        use d2r_assets::gamefiles;
        use d2r_assets::item_catalog::{Art, QualityKind};

        const STEM: &str = "data/hd/global/ui/items/misc/charm/charm_large";
        const HD_1: &str = "data/hd/global/ui/items/misc/charm/charm_large1.sprite";
        const HD_3: &str = "data/hd/global/ui/items/misc/charm/charm_large3.sprite";
        const LOW_1: &str = "data/hd/global/ui/items/misc/charm/charm_large1.lowend.sprite";
        const LOW_3: &str = "data/hd/global/ui/items/misc/charm/charm_large3.lowend.sprite";
        const OVERRIDE_DC6: &str = "data/global/items/invch3.dc6";

        // The archive is read as installed. Each optional control substitutes only one table or path in memory.
        struct FixtureFiles<'a> {
            installed: &'a gamefiles::GameFiles,
            unique_rows: Option<&'a str>,
            hd_rows: Option<&'a str>,
            missing_path: Option<&'a str>,
        }
        impl CatalogFiles for FixtureFiles<'_> {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                let replacement = match rel {
                    UNIQUEITEMS => self.unique_rows,
                    UNIQUES_JSON => self.hd_rows,
                    _ => None,
                };
                match replacement {
                    Some(text) => Ok(text.as_bytes().to_vec()),
                    None => CatalogFiles::read(self.installed, rel),
                }
            }

            fn contains(&self, rel: &str) -> bool {
                self.missing_path != Some(rel) && self.installed.contains(rel)
            }
        }

        let cases: [(u16, &str, &str, &[u8; 4], &str); 12] = [
            (426, "PreCrafted Cold Rupture", "pre_crafted_cold_rupture", b"cm3 ", "lcha"),
            (427, "Crafted Cold Rupture", "crafted_cold_rupture", b"cs2 ", "csch"),
            (428, "PreCrafted Flame Rift", "pre_crafted_flame_rift", b"cm3 ", "lcha"),
            (429, "PreCrafted Crack of the Heavens", "pre_crafted_crack_of_the_heavens", b"cm3 ", "lcha"),
            (430, "PreCrafted Rotting Fissure", "pre_crafted_rotting_fissure", b"cm3 ", "lcha"),
            (431, "PreCrafted Bone Break", "pre_crafted_bone_break", b"cm3 ", "lcha"),
            (432, "PreCrafted Black Cleft", "pre_crafted_black_cleft", b"cm3 ", "lcha"),
            (433, "Crafted Flame Rift", "crafted_flame_rift", b"cs2 ", "csch"),
            (434, "Crafted Crack of the Heavens", "crafted_crack_of_the_heavens", b"cs2 ", "csch"),
            (435, "Crafted Rotting Fissure", "crafted_rotting_fissure", b"cs2 ", "csch"),
            (436, "Crafted Bone Break", "crafted_bone_break", b"cs2 ", "csch"),
            (437, "Crafted Black Cleft", "crafted_black_cleft", b"cs2 ", "csch"),
        ];
        let storage = gamefiles::init_from_env().unwrap().expect("set D2R_GAME_FILES to a private cache");
        let catalog = Arc::new(ItemCatalog::from_active("enUS").unwrap());
        let load = |unique_rows, hd_rows, missing_path| {
            Arc::new(ItemCatalog::load(&FixtureFiles { installed: storage, unique_rows, hd_rows, missing_path }, "enUS"))
        };

        let mut classic_overrides = String::from("index\t*ID\tcode\tinvfile\n");
        let mut hd_overrides = serde_json::Map::new();
        for &(id, name, key, base, _) in &cases {
            let code = std::str::from_utf8(base).unwrap().trim_end();
            classic_overrides.push_str(&format!("{name}\t{id}\t{code}\tinvch3\n"));
            hd_overrides.insert(
                key.to_owned(),
                serde_json::json!({"normal":"charm/charm_large1","uber":"charm/charm_large1","ultra":"charm/charm_large1"}),
            );
        }
        let hd_overrides = serde_json::to_string(&[hd_overrides]).unwrap();
        let masked = load(None, None, Some(LOW_3));
        let classic = load(Some(&classic_overrides), None, None);
        let explicit = load(None, Some(&hd_overrides), None);
        let missing_explicit = load(None, Some(&hd_overrides), Some(HD_1));

        let mut covered = std::collections::BTreeSet::new();
        let mut check_bag = |items: &mut LiveItems, id: u16, gfx: u8, column: u8| {
            let item_id = u32::from(id);
            let item = items.get(item_id).unwrap();
            assert_eq!(item.quality_row, WireRow::Row(id), "row {id}");
            assert_eq!(item.inv_gfx, Some(gfx), "row {id}");
            let view = items.view();
            let shown = view.items.iter().find(|item| item.id == item_id).unwrap();
            assert_eq!(shown.location, Location::Bag { column, row: 0 }, "row {id}");
            let art = format!("{STEM}{}.sprite", gfx + 1);
            assert_eq!(shown.art.as_deref(), Some(art.as_str()), "row {id} gfx {gfx}");
            assert!(covered.insert((id, gfx)), "duplicate row {id} gfx {gfx}");
        };

        // Original charms use cm3. The mixed inventory below already exercises 401/1.
        let original = ItemCode::new("cm3").unwrap();
        for id in 401u16..=406 {
            let row = catalog.quality_row(QualityKind::Unique, id).unwrap();
            assert_eq!(row.code.as_ref(), Some(&original), "row {id}");
            let mut items = LiveItems::new(Some(catalog.clone()));
            items.set_player(ME);
            let item_id = u32::from(id);
            for gfx in 0u8..3 {
                if (id, gfx) == (401, 1) {
                    continue;
                }
                let index = u32::from(gfx);
                items.apply(&sunder_inventory_packet(item_id, index, b"cm3 ", 7, item_id, Some(index), true));
                check_bag(&mut items, id, gfx, gfx);
            }
        }

        for &(id, name, key, base, item_type) in &cases {
            let code = ItemCode::new(std::str::from_utf8(base).unwrap()).unwrap();
            let entry = catalog.resolve(&code).unwrap();
            let row = catalog.quality_row(QualityKind::Unique, id).unwrap();
            assert_eq!(row.index, name, "row {id}");
            assert_eq!(row.code.as_ref(), Some(&code), "{name}");
            assert_eq!(row.hd_key, key, "{name}");
            assert!(row.classic_icon.is_none() && row.hd_tiers.is_none(), "{name}");
            assert_eq!(entry.type_code, item_type, "{name}");
            assert!(entry.unique_icon.is_none(), "{name}");
            assert_eq!(entry.hd_asset.as_deref(), Some("charm/charm_large"), "{name}");
            assert_eq!(entry.alternates.len(), 3, "{name}");

            let wire = |gfx_index| ItemWire {
                id: None, code: Some(code.clone()), quality: Some(7), gfx_index, row: WireRow::Row(id),
            };
            let item_id = u32::from(id);
            let mut items = LiveItems::new(Some(catalog.clone()));
            items.set_player(ME);
            for (gfx, classic_file) in ["invch3", "invch6", "invch9"].into_iter().enumerate() {
                let art = format!("{STEM}{}.sprite", gfx + 1);
                let low = format!("{STEM}{}.lowend.sprite", gfx + 1);
                let dc6 = format!("data/global/items/{classic_file}.dc6");
                let alt = &entry.alternates[gfx];
                assert_eq!(alt.classic.path(), Some(dc6.as_str()), "{name}");
                assert_eq!(alt.hd.path(), Some(art.as_str()), "{name}");
                assert_eq!(alt.hd_lowend.path(), Some(low.as_str()), "{name}");

                items.apply(&sunder_inventory_packet(item_id, gfx as u32, base, 7, item_id, Some(gfx as u32), true));
                check_bag(&mut items, id, gfx as u8, gfx as u8);

                let picked = catalog.packet_icon(entry, &wire(Some(gfx as u8)));
                assert_eq!(picked.row, Some((QualityKind::Unique, id)));
                assert_eq!(picked.icon.classic.path(), Some(dc6.as_str()), "{name}");
                assert_eq!(picked.icon.hd_lowend.path(), Some(low.as_str()), "{name}");
            }

            items.apply(&sunder_inventory_packet(item_id, 0, base, 7, item_id, None, true));
            assert!(items.get(item_id).unwrap().inv_gfx.is_none(), "{name}");
            assert!(items.view().items[0].art.is_none(), "{name}");
            let unknown = catalog.packet_icon(entry, &wire(None));
            assert!(unknown.icon.hd.path().is_none() && unknown.icon.hd_lowend.path().is_none(), "{name}");

            let missing_low = masked.packet_icon(masked.resolve(&code).unwrap(), &wire(Some(2)));
            assert_eq!(missing_low.icon.hd.path(), Some(HD_3), "{name}");
            assert!(matches!(missing_low.icon.hd_lowend, Art::Unresolved { candidate: Some(path), .. } if path == LOW_3), "{name}");
            // A classic-only override has no bearing on the indexed HD fallback.
            let classic_override = classic.packet_icon(classic.resolve(&code).unwrap(), &wire(Some(2)));
            assert_eq!(classic_override.icon.classic.path(), Some(OVERRIDE_DC6), "{name}");
            assert_eq!(classic_override.icon.hd.path(), Some(HD_3), "{name}");
            assert_eq!(classic_override.icon.hd_lowend.path(), Some(LOW_3), "{name}");
            let mut entry_with_base_override = entry.clone();
            entry_with_base_override.unique_icon = Some(entry.base_icon.clone());
            let base_override = catalog.packet_icon(&entry_with_base_override, &wire(Some(2)));
            assert_eq!(base_override.icon.classic, entry.base_icon.classic, "{name}");
            assert_eq!(base_override.icon.hd.path(), Some(HD_3), "{name}");
            assert_eq!(base_override.icon.hd_lowend.path(), Some(LOW_3), "{name}");

            let mut exact = LiveItems::new(Some(explicit.clone()));
            exact.set_player(ME);
            exact.apply(&sunder_inventory_packet(item_id, 2, base, 7, item_id, Some(2), true));
            assert_eq!(exact.get(item_id).unwrap().inv_gfx, Some(2), "{name}");
            assert_eq!(exact.view().items[0].art.as_deref(), Some(HD_1), "{name}");
            let assigned = explicit.packet_icon(explicit.resolve(&code).unwrap(), &wire(Some(2)));
            assert_eq!(assigned.icon.hd_lowend.path(), Some(LOW_1), "{name}");
            // The declared low-end file still exists. Falling back must switch the pair together.
            let masked_row = missing_explicit.quality_row(QualityKind::Unique, id).unwrap();
            let tier = &masked_row.hd_tiers.as_ref().unwrap()[0];
            assert!(matches!(&tier.hd, Art::Unresolved { candidate: Some(path), .. } if path == HD_1), "{name}");
            assert_eq!(tier.hd_lowend.path(), Some(LOW_1), "{name}");
            let missing = missing_explicit.packet_icon(missing_explicit.resolve(&code).unwrap(), &wire(Some(2)));
            assert_eq!(missing.icon.hd.path(), Some(HD_3), "{name}");
            assert_eq!(missing.icon.hd_lowend.path(), Some(LOW_3), "{name}");
            assert!(missing.note.contains("base HD fallback"), "{name}");
        }

        let mut controls = LiveItems::new(Some(catalog.clone()));
        controls.set_player(ME);
        for (id, column, base, quality, row, gfx, identified) in [
            (263, 0, b"rin ", 7, 263, Some(1), true),
            (999, 1, b"rin ", 7, 426, Some(1), true),
            (401, 2, b"cm3 ", 7, 401, Some(1), true),
            (800, 3, b"cm3 ", 7, 0, Some(2), false),
            (302, 4, b"amu ", 7, 302, Some(0), true),
            (40, 5, b"tow ", 5, 40, None, true),
            (801, 7, b"cm3 ", 4, 0, Some(1), true),
        ] {
            controls.apply(&sunder_inventory_packet(id, column, base, quality, row, gfx, identified));
        }
        let view = controls.view();
        let art = |id| view.items.iter().find(|item| item.id == id).unwrap().art.as_deref();
        assert_eq!(art(263), Some("data/hd/global/ui/items/misc/ring/ring2.sprite"));
        assert!(!art(999).is_some_and(|path| path.starts_with(STEM)));
        assert_eq!(art(401), Some("data/hd/global/ui/items/misc/charm/charm_large2.sprite"));
        check_bag(&mut controls, 401, 1, 2);
        let expected = (401u16..=406).chain(426..=437).flat_map(|id| (0u8..3).map(move |gfx| (id, gfx)));
        assert!(covered.into_iter().eq(expected), "expected all 18 Sunder rows with three indices each");
        assert_eq!(controls.get(800).unwrap().quality_row, WireRow::NotSent);
        assert_eq!(art(800), Some(HD_3));
        assert_eq!(art(302), Some("data/hd/global/ui/items/misc/amulet/amulet2.sprite"));
        assert!(art(40).is_some_and(|path| storage.contains(path)));
        assert_eq!(art(801), Some("data/hd/global/ui/items/misc/charm/charm_large2.sprite"));

        let other = load(
            Some("index\t*ID\tcode\tinvfile\nCrafted Other\t427\tcs2\t\nCrafted Cold Rupture\t438\tcs2\t\n"),
            None,
            None,
        );
        let code = ItemCode::new("cs2").unwrap();
        let entry = other.resolve(&code).unwrap();
        for id in [427, 438] {
            let packet = ItemWire { id: None, code: Some(code.clone()), quality: Some(7), gfx_index: Some(2), row: WireRow::Row(id) };
            let picked = other.packet_icon(entry, &packet);
            assert_eq!(picked.row, Some((QualityKind::Unique, id)));
            assert_eq!(picked.icon.hd.path(), Some(HD_3), "row {id}");
            assert_eq!(picked.icon.hd_lowend.path(), Some(LOW_3), "row {id}");
            assert!(picked.note.contains("base HD fallback"), "row {id}");
        }
    }

    pub fn counted_backpack_stack(classic: bool, quantity: u32) -> (LiveItems, ItemPacket) {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};
        let mut f = HashMap::new();
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tminstack\tmaxstack\tspawnstack\tgemsockets\tnodurability\tdurability\n";
        f.insert(WEAPONS, format!("{head}Throwing Knife\ttkni\ttkf\ttkf\t1\t2\tinvtkf\t1\t60\t240\t120\t0\t0\t20\n"));
        f.insert(ARMOR, head.to_owned());
        f.insert(MISC, head.to_owned());
        f.insert(
            ITEMTYPES,
            "Code\tEquiv1\tMaxSockets1\tMaxSocketsLevelThreshold1\tMaxSockets2\tMaxSocketsLevelThreshold2\tMaxSockets3\n\
             tkni\tthro\t0\t25\t0\t40\t0\nthro\tweap\t0\t25\t0\t40\t0\nweap\t\t0\t25\t0\t40\t0\n"
                .to_owned(),
        );
        f.insert(
            ITEMSTATCOST,
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
             armorclass\t31\t11\t10\t\t\t\t\t\t\ndurability\t72\t9\t0\t\t\t\t\t\t\n\
             maxdurability\t73\t8\t0\t\t\t\t\t\t\nitem_numsockets\t194\t4\t0\t\t\t\t\t\t\n"
                .to_owned(),
        );
        const KNIFE: u32 = 181;
        let mut w = Bits::complete(F, b"tkf ", 3, 0, 4);
        w.put(0, 22).put(20, 8).put(15, 9).put(quantity, 9).put(511, 9);
        let knife = d2_items::items::decode_item_bits(&w.bytes);
        let files = Files(f, HashSet::new());
        let catalog = if classic {
            ItemCatalog::load(&crate::classic_tables::ClassicFiles::new(&files), "enUS")
        } else {
            ItemCatalog::load(&files, "enUS")
        };
        let mut items = LiveItems::with_server_columns(Some(Arc::new(catalog)), &crate::server_stats::ServerColumns::Installed);
        items.set_player(ME);
        (items, world(ItemAction::PutInContainer, KNIFE, knife))
    }

    /// The "Quantity: x of y" line of a throwing knife stack (`ItemHover::quantity`, its total
    /// maximum `maxstack` + `item_extra_stack`) reads the 1.14d `maxstack` through the world's classic catalog view
    /// (`crate::classic_tables::ClassicFiles`), not the installed one: 120 of 160 where the installed row said 120 of
    /// 240. Synthetic rows use the installed `tkf` stack cells (60 / 240 / 120). The test packet uses
    /// the knife from the 0x3E test below without its charged skill.
    #[test]
    fn classic_stacks_the_quantity_line_reads_the_1_14d_maximum() {
        for (classic, max) in [(false, 240), (true, 160)] {
            let (mut l, packet) = counted_backpack_stack(classic, 120);
            l.apply(&packet);
            let shown = l.view().items.iter().find(|i| i.id == packet.item_id).map(|i| i.hover.quantity.clone());
            assert_eq!(shown, Some(HoverField::Value(HoverCount { current: 120, max, max_final: true })), "classic view {classic}");
        }
    }

    /// Synthetic 1.14d packets exercise 0x3E quantity 119, durability 14 and a used charge on a thrown
    /// knife stack. Stat 204 carries skill and level in its layer. Later full updates (0x9D action 5)
    /// replace those values while preserving id and spawn. A reused id starts another item. Values
    /// that do not fit invalidate the field. The fixture uses installed itemstatcost save widths.
    #[test]
    fn a_0x3e_stat_update_follows_into_the_next_server_item_packets() {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};
        let mut f = HashMap::new();
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";
        f.insert(
            WEAPONS,
            format!("{head}Throwing Knife\ttkni\ttkf\ttkf\t1\t2\tinvtkf\t1\t160\t0\t0\t20\nDagger\tknif\tdgr\tdgr\t1\t2\tinvdgr\t0\t0\t0\t0\t16\n"),
        );
        f.insert(ARMOR, head.to_owned());
        f.insert(MISC, head.to_owned());
        f.insert(
            ITEMTYPES,
            "Code\tEquiv1\tMaxSockets1\tMaxSocketsLevelThreshold1\tMaxSockets2\tMaxSocketsLevelThreshold2\tMaxSockets3\n\
             tkni\tthro\t0\t25\t0\t40\t0\nthro\tweap\t0\t25\t0\t40\t0\nknif\tweap\t0\t25\t0\t40\t0\nweap\t\t0\t25\t0\t40\t0\n"
                .to_owned(),
        );
        f.insert(
            ITEMSTATCOST,
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
             armorclass\t31\t11\t10\t\t\t\t\t\t\ndurability\t72\t9\t0\t\t\t\t\t\t\n\
             maxdurability\t73\t8\t0\t\t\t\t\t\t\nitem_numsockets\t194\t4\t0\t\t\t\t\t\t\n\
             item_charged_skill\t204\t16\t0\t16\t\t\t\t\t\n"
                .to_owned(),
        );
        let catalog = ItemCatalog::load(&Files(f, HashSet::new()), "enUS");
        let mut l = LiveItems::with_server_columns(Some(Arc::new(catalog)), &crate::server_stats::ServerColumns::Installed);
        l.set_player(ME);
        const KNIFE: u32 = 181;
        // charged skill layer: skill 54 (Teleport) << 6 | level 3; value: 10 of 12 charges (max << 8 | charges)
        const LAYER: u16 = (54 << 6) | 3;
        // Magic throwing knife in the bag: durability 15 of 20, quantity `q`, one charged skill.
        let knife = |durability: u32, q: u32, charges: u32| {
            let mut w = Bits::complete(F, b"tkf ", 3, 0, 4);
            w.put(0, 22).put(20, 8).put(durability, 9).put(q, 9);
            w.put(204, 9).put(u32::from(LAYER), 16).put((12 << 8) | charges, 16).put(511, 9);
            d2_items::items::decode_item_bits(&w.bytes)
        };
        l.apply(&world(ItemAction::PutInContainer, KNIFE, knife(15, 120, 10)));
        let fields = |l: &LiveItems| match &l.get(KNIFE).unwrap().tail {
            InstanceTail::Decoded { tail, stats, .. } => (
                tail.quantity,
                tail.durability.value().and_then(|d| d.current),
                stats.sum(d2_items::item_stats::StatListKind::Base, 204, u32::from(LAYER)),
            ),
            other => panic!("{KNIFE} not decoded: {other:?}"),
        };
        assert_eq!(fields(&l), (TailField::Value(120), Some(15), Some((12 << 8) | 10)));
        let spawn = l.get(KNIFE).unwrap().spawn;
        let stat = |item: u32, stat: u16, value: u32, layer: u16| cmd::ItemStat { item: ItemGuid(item), stat, value, layer };
        // The quantity the HUD snapshot publishes: `play.rs` republishes `view()` when the revision changes.
        let shown = |l: &mut LiveItems| match l.view().items.iter().find(|i| i.id == KNIFE).map(|i| i.hover.quantity.clone()) {
            Some(HoverField::Value(HoverCount { current, .. })) => Some(current),
            _ => None,
        };
        assert_eq!(shown(&mut l), Some(120));
        let _ = l.take_transitions();

        // The throw: quantity 119, durability 14; a charge used: 9 of 12.
        let before = l.revision();
        l.apply_stat(&stat(KNIFE, cmd::STAT_QUANTITY, 119, 0));
        l.apply_stat(&stat(KNIFE, STAT_DURABILITY, 14, 0));
        l.apply_stat(&stat(KNIFE, 204, (12 << 8) | 9, LAYER));
        assert_eq!(fields(&l), (TailField::Value(119), Some(14), Some((12 << 8) | 9)));
        assert!(l.revision() > before, "the snapshot key changes: the hover and the views redraw");
        assert_eq!(shown(&mut l), Some(119), "the cached view is rebuilt");
        assert!(l.take_transitions().is_empty(), "a stat update is no move: no item sound route, no second use cue");
        let before = l.revision();
        l.apply_stat(&stat(KNIFE, cmd::STAT_QUANTITY, 119, 0));
        l.apply_stat(&stat(KNIFE, 204, 0, 99));
        assert_eq!(l.revision(), before, "the same values, and a zero for a stat the lists do not carry, change nothing");

        // The full update (0x9D action 5) repeats the 0x3E values and keeps the same spawn.
        l.apply(&owned(ItemAction::RemoveFromContainer, KNIFE, (0, ME), knife(14, 119, 9)));
        assert_eq!(fields(&l), (TailField::Value(119), Some(14), Some((12 << 8) | 9)));
        assert_eq!(l.get(KNIFE).unwrap().spawn, spawn, "the same item keeps its spawn");
        // A later full packet with other values replaces the 0x3E values: nothing stale is kept.
        l.apply(&owned(ItemAction::PutInContainer, KNIFE, (0, ME), knife(20, 160, 12)));
        assert_eq!(fields(&l), (TailField::Value(160), Some(20), Some((12 << 8) | 12)));

        // Values the fields cannot hold: the field is dropped, never kept stale.
        l.apply_stat(&stat(KNIFE, cmd::STAT_QUANTITY, 70_000, 0));
        assert_eq!(fields(&l).0, TailField::NotDecoded);
        l.apply_stat(&stat(KNIFE, 204, 5, LAYER + 1));
        assert!(matches!(l.get(KNIFE).unwrap().own_stats(), OwnStats::Unknown), "a stat outside the lists: own stats unknown");
        // An unknown item, and a reused id: the new item has its own fields and a new spawn.
        l.apply_stat(&stat(999, cmd::STAT_QUANTITY, 3, 0));
        l.remove(KNIFE);
        let mut dagger = Bits::complete(F, b"dgr ", 3, 0, 4);
        dagger.put(0, 22).put(16, 8).put(16, 9).put(511, 9);
        l.apply(&owned(ItemAction::PutInContainer, KNIFE, (0, ME), d2_items::items::decode_item_bits(&dagger.bytes)));
        let reused = l.get(KNIFE).unwrap();
        assert!(reused.spawn > spawn, "another item under the same id");
        assert!(matches!(&reused.tail, InstanceTail::Decoded { tail, .. } if tail.quantity == TailField::Absent && tail.durability.value().and_then(|d| d.current) == Some(16)));
        let notes = l.take_notes();
        for want in [
            "item 181: 0x3E quantity 70000 does not fit the wire field",
            "item 181: 0x3E stat 204 layer 3460 = 5 is not one entry",
            "item 999: 0x3E stat 70 for an unknown item",
        ] {
            assert!(notes.iter().any(|n| n.starts_with(want)), "{want}: {notes:?}");
        }
    }

    mod socket_durability {
        use super::*;
        use crate::server_stats::ServerColumns;
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES, has_durability_percent_rule};

        const ID: u32 = 309;
        const STATS: &str = concat!(
            "Stat\tID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n",
            "armorclass\t31\t11\t10\t0\t0\t0\t\t\t\n",
            "durability\t72\t9\t0\t0\t0\t0\t\t\t\n",
            "maxdurability\t73\t8\t0\t0\t0\t0\t\t\t\n",
            "item_maxdurability_percent\t75\t7\t20\t0\t0\t13\tmaxdurability\t\t\n",
            "item_indesctructible\t152\t1\t0\t0\t0\t0\t\t\t\n",
            "item_numsockets\t194\t4\t0\t0\t0\t0\t\t\t\n",
        );

        fn fixture(native: bool, installed: bool, writer: bool) -> LiveItems {
            let header = "name\tcode\ttype\tnamestr\tinvfile\tinvwidth\tinvheight\tgemsockets\tstackable\tnodurability\tdurability\n";
            let rules = |enabled| if enabled { STATS.to_owned() } else { STATS.replace("\t13\t", "\t12\t") };
            let files = Files(HashMap::from([
                (WEAPONS, format!("{header}Bardiche\tbar\tpole\tbar\tinvbar\t2\t4\t3\t0\t0\t50\n")),
                (ARMOR, format!("{header}Cap\tcap\thelm\tcap\tinvcap\t2\t2\t3\t0\t0\t12\n")),
                (MISC, header.to_owned()),
                (ITEMTYPES, concat!(
                    "Code\tEquiv1\tMaxSockets1\tMaxSocketsLevelThreshold1\tMaxSockets2\tMaxSocketsLevelThreshold2\tMaxSockets3\n",
                    "helm\tarmo\t1\t25\t2\t40\t3\narmo\t\t0\t25\t0\t40\t0\npole\tweap\t3\t25\t3\t40\t3\nweap\t\t0\t25\t0\t40\t0\n",
                ).into()),
                (ITEMSTATCOST, rules(installed).replace("\tID\t", "\t*ID\t")),
            ]), HashSet::new());
            let catalog = Arc::new(ItemCatalog::load(&files, "enUS"));
            assert_eq!(catalog.durability_percent, installed);
            let text = rules(writer);
            let items = d2_items::item_stats::parse_itemstatcost(&text).unwrap();
            let durability_percent = has_durability_percent_rule(text.as_bytes());
            assert_eq!(durability_percent, writer);
            let columns = if native {
                ServerColumns::D2r {
                    items: Arc::new(items), durability_percent, state_widths: Default::default(),
                    itemstatcost: text.replace("\tID\t", "\t*ID\t").into(),
                }
            } else {
                ServerColumns::Classic { items, durability_percent, state_widths: Ok(Default::default()) }
            };
            let mut live = LiveItems::with_server_columns(Some(catalog), &columns);
            live.set_player(ME);
            live
        }

        fn snapshot(live: &mut LiveItems, capacity: Option<u32>, filled: u32, quality: u32, current: u32, extra: &[(u32, u32, usize)]) {
            let flags = if capacity.is_some() { F | ItemFlags::SOCKETED } else { F };
            let mut packet = Bits::complete(flags, b"bar ", 0, filled, quality);
            packet.put(0, match quality { 3 => 3, 4 => 22, _ => panic!() });
            packet.put(50, 8).put(current, 9);
            if let Some(total) = capacity {
                packet.put(total, 4);
            }
            packet.put(75, 9).put(30, 7);
            for &(stat, value, width) in extra {
                packet.put(stat, 9).put(value, width);
            }
            packet.put(511, 9);
            live.apply(&world(ItemAction::PutInContainer, ID, d2_items::items::decode_item_bits(&packet.bytes)));
        }

        fn shown(live: &mut LiveItems) -> HoverField<HoverCount> {
            live.view().items.iter().find(|row| row.id == ID).unwrap().hover.durability
        }

        fn count(current: i64, max: i64, max_final: bool) -> HoverField<HoverCount> {
            HoverField::Value(HoverCount { current, max, max_final })
        }

        #[test]
        fn armor_respects_level_cap_and_same_flat_receipt_invalidates_cached_views() {
            for native in [false, true] {
                let mut live = fixture(native, true, true);
                for (raw, expected) in [(3, count(12, 12, false)), (2, count(12, 18, true))] {
                    // Level 30 allows two sockets despite three on the row and four inventory cells.
                    let mut packet = Bits::complete(F | ItemFlags::SOCKETED, b"cap ", 0, 0, 3);
                    packet.put(0, 3).put(13, 11).put(12, 8).put(12, 9).put(raw, 4);
                    packet.put(75, 9).put(30, 7).put(73, 9).put(5, 8).put(511, 9);
                    live.apply(&world(ItemAction::PutInContainer, ID, d2_items::items::decode_item_bits(&packet.bytes)));
                    assert_eq!(shown(&mut live), expected);
                }
                let revision = live.revision();
                live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 73, layer: 0, value: 5 });
                assert!(live.revision() > revision);
                assert_eq!(shown(&mut live), count(12, 12, false));
            }
        }

        #[test]
        fn empty_capacity_preserves_the_confirmed_current_and_base_operands() {
            for native in [false, true] {
                for capacity in [None, Some(1), Some(3)] {
                    let mut live = fixture(native, true, true);
                    snapshot(&mut live, capacity, 0, 3, 55, &[]);
                    assert_eq!(live.get(ID).unwrap().quality, Some(ItemQuality::Superior));
                    assert_eq!(shown(&mut live), count(55, 55, true));
                    live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 72, layer: 0, value: 41 });
                    assert_eq!(shown(&mut live), count(41, 55, true));
                    snapshot(&mut live, capacity, 0, 4, 38, &[(73, 11, 8)]);
                    assert_eq!(live.get(ID).unwrap().quality, Some(ItemQuality::Magic));
                    assert_eq!(shown(&mut live), count(38, 66, true), "only the base receives the percentage");
                    snapshot(&mut live, capacity, 0, 3, 44, &[(152, 1, 1)]);
                    assert_eq!(shown(&mut live), HoverField::Absent);
                }
            }
        }

        #[test]
        fn absolute_zero_without_a_flat_operand_invalidates_until_replacement() {
            for native in [false, true] {
                let mut live = fixture(native, true, true);
                snapshot(&mut live, Some(3), 0, 3, 31, &[]);
                live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 73, layer: 1, value: 0 });
                assert!(!live.absolute_item_stats.contains_key(&ID));
                let _ = live.view();
                live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 73, layer: 0, value: 0 });
                assert!(live.absolute_item_stats.get(&ID).is_some_and(|keys| keys.contains(&(73, 0))));
                assert_eq!(shown(&mut live), count(31, 50, false));
                live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 72, layer: 0, value: 30 });
                assert_eq!(shown(&mut live), count(30, 50, false));
                snapshot(&mut live, Some(3), 0, 3, 30, &[]);
                assert_eq!(shown(&mut live), count(30, 55, true));
                live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 75, layer: 0, value: 10 });
                assert_eq!(shown(&mut live), count(30, 50, false));
                snapshot(&mut live, Some(3), 0, 3, 30, &[(152, 1, 1)]);
                live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 152, layer: 0, value: 0 });
                assert_eq!(shown(&mut live), count(30, 50, false));
            }
        }

        #[test]
        fn selected_repair_accepts_damage_above_the_wire_base() {
            use crate::merchant_trade::{TradeDesk, TradeFacts};
            use d2_gs::merchant::{MerchantStock, StoreMode};
            use d2_gs::merchant_trade::{ITEM_MODE_STORED, TradeCommand};

            let mut stock = MerchantStock::new();
            stock.open(64, StoreMode::Trade);
            stock.set_repair(true);
            let desk = TradeDesk::new();
            let bag = Location::Bag { column: 0, row: 0 };
            for native in [false, true] {
                let mut live = fixture(native, true, true);
                for (capacity, current) in [(Some(3), 49), (Some(3), 55), (Some(3), 50), (Some(3), 54), (None, 53)] {
                    snapshot(&mut live, capacity, 0, 3, current, &[]);
                    assert_eq!(shown(&mut live), count(i64::from(current), 55, true));
                    let facts = TradeFacts { stock: &stock, items: &live, gold: None, bank: None };
                    let request = desk.repair(64, ID, bag, &facts);
                    if current == 55 {
                        assert!(request.is_err());
                    } else {
                        assert_eq!(request, Ok(TradeCommand::Repair {
                            npc: 64, item: ID, item_mode: ITEM_MODE_STORED, durability: current,
                        }));
                    }
                }
            }
        }

        #[test]
        fn selected_repair_cannot_infer_extra_wear_from_unresolved_operands() {
            use crate::merchant_trade::{TradeDesk, TradeFacts};
            use d2_gs::merchant::{MerchantStock, StoreMode};

            let mut stock = MerchantStock::new();
            stock.open(64, StoreMode::Trade);
            stock.set_repair(true);
            let desk = TradeDesk::new();
            let request = |live: &LiveItems| {
                let facts = TradeFacts { stock: &stock, items: live, gold: None, bank: None };
                desk.repair(64, ID, Location::Bag { column: 0, row: 0 }, &facts)
            };
            let mut live = fixture(false, true, true);
            for (capacity, filled) in [(0, 0), (4, 0), (3, 1)] {
                snapshot(&mut live, Some(capacity), filled, 3, 50, &[]);
                assert!(request(&live).is_err());
            }
            snapshot(&mut live, Some(3), 0, 3, 50, &[]);
            assert!(request(&live).is_ok());
            live.apply_stat(&cmd::ItemStat { item: ItemGuid(ID), stat: 73, layer: 0, value: 0 });
            assert!(request(&live).is_err());
        }

        #[test]
        fn inserts_and_pending_children_prevent_parent_only_totals() {
            for native in [false, true] {
                for filled in [0, 1] {
                    let mut live = fixture(native, true, true);
                    snapshot(&mut live, Some(3), filled, 3, 49, &[]);
                    if filled == 1 {
                        assert_eq!(shown(&mut live), count(49, 50, false));
                    }
                    let child = bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(0, 0, None), code(b"r01 "));
                    live.apply(&owned(ItemAction::ItemInSocket, 310, (UNIT_ITEM, ID), child));
                    assert_eq!(live.get(310).unwrap().holder, Holder::Parent(ID));
                    assert_eq!(shown(&mut live), count(49, 50, false));
                }
                let mut live = fixture(native, true, true);
                snapshot(&mut live, Some(3), 0, 3, 49, &[]);
                live.socket_refresh = Some(SocketRefresh { parent: ID, waiting: [310].into() });
                assert_eq!(shown(&mut live), count(49, 50, false));
            }
        }

        #[test]
        fn malformed_capacity_or_untrusted_operands_keep_the_base_nonfinal() {
            for native in [false, true] {
                for (installed, writer) in [(false, true), (true, false)] {
                    let mut live = fixture(native, installed, writer);
                    snapshot(&mut live, Some(3), 0, 3, 49, &[]);
                    assert_eq!(shown(&mut live), count(49, 50, false));
                }
                let mut live = fixture(native, true, true);
                for (capacity, current, extra) in [
                    (0, 49, &[][..]), (4, 49, &[][..]), (3, 56, &[][..]),
                    (3, 49, &[(75, 30, 7)][..]), (3, 49, &[(400, 1, 8)][..]),
                ] {
                    snapshot(&mut live, Some(capacity), 0, 3, current, extra);
                    assert_eq!(shown(&mut live), count(i64::from(current), 50, false));
                }
                snapshot(&mut live, Some(3), 0, 3, 49, &[]);
                let project = |item: &LiveItem| {
                    hover_of(item, live.entry(item).unwrap(), &live, None, NameStatus::Final, &mut vec![]).durability
                };
                let mut child = live.get(ID).unwrap().clone();
                child.holder = Holder::Parent(311);
                assert_eq!(project(&child), count(49, 50, false));
                for capacity in [TailField::Absent, TailField::NotDecoded] {
                    let mut item = live.get(ID).unwrap().clone();
                    let InstanceTail::Decoded { tail, .. } = &mut item.tail else { panic!() };
                    tail.sockets = capacity;
                    assert_eq!(project(&item), count(49, 50, false));
                }
                for flags in [F, F | ItemFlags::SOCKETED | ItemFlags::RUNEWORD, (F & !ItemFlags::IDENTIFIED) | ItemFlags::SOCKETED] {
                    let mut item = live.get(ID).unwrap().clone();
                    item.flags = Some(ItemFlags(flags));
                    assert_eq!(project(&item), count(49, 50, false));
                }
            }
        }
    }

    /// A 0x3E durability or stat for an item whose decoded fields cannot hold it. A knife with maximum
    /// durability 0 has no current durability on the wire: 0 is the same, another value drops the durability. An
    /// unidentified item has no stat list, so nothing is written. Synthetic bits and placeholder ids.
    #[test]
    fn a_0x3e_stat_without_a_decoded_field_is_kept_unknown() {
        let mut tail = InstanceTail::Decoded {
            item_level: 1,
            sockets_filled: 0,
            tail: d2_items::items::ItemTail {
                durability: TailField::Value(WireDurability { max: 0, current: None }),
                quantity: TailField::Value(3),
                stat_lists: StatLists::NotSent,
                ..Default::default()
            },
            stats: ItemStats::default(),
        };
        let stat = |stat: u16, value: u32| cmd::ItemStat { item: ItemGuid(1), stat, value, layer: 0 };
        assert_eq!(stat_update(&mut tail, &stat(STAT_DURABILITY, 0)), StatUpdate::Same);
        assert!(matches!(stat_update(&mut tail, &stat(204, 7)), StatUpdate::Kept(_)), "unidentified: no stat list sent");
        assert!(matches!(stat_update(&mut tail, &stat(STAT_DURABILITY, 5)), StatUpdate::Dropped(_)));
        assert!(matches!(&tail, InstanceTail::Decoded { tail, .. } if tail.durability == TailField::NotDecoded && tail.quantity == TailField::Value(3)));
        assert!(matches!(stat_update(&mut tail, &stat(STAT_DURABILITY, 5)), StatUpdate::Kept(_)), "not decoded any more");
        assert!(matches!(stat_update(&mut InstanceTail::Compact, &stat(cmd::STAT_QUANTITY, 5)), StatUpdate::Kept(_)));
    }

    #[test]
    fn maximum_durability_adds_the_own_and_rune_word_percent_of_the_base() {
        use StatListKind::{Base, Runeword, Set};
        let mut l = LiveItems::new(None);
        l.set_player(ME);
        l.apply(&owned(ItemAction::PutInContainer, 1, (0, ME), bits(F, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"cap "))));
        let max = |l: &mut LiveItems, known_writer: bool, flags: u32, current: i64, lists: &[(StatListKind, u16, i64)]| {
            l.stat_tables = Some(StatTables {
                defs: Arc::default(), server: false, writer_widths: known_writer, durability_percent: true, ops: Default::default(),
            });
            let mut item = l.get(1).unwrap().clone();
            item.flags = Some(ItemFlags(F | flags));
            let socketed = flags & ItemFlags::SOCKETED != 0;
            let tail = ItemTail { stat_lists: StatLists::Present, sockets: if socketed { TailField::Value(2) } else { TailField::Absent }, ..Default::default() };
            let stats = ItemStats {
                lists: lists.iter().map(|&(kind, id, value)| d2_items::item_stats::StatList {
                    kind, complete: true, stats: vec![d2_items::item_stats::ItemStat { id, param: 0, value, val_shift: 0 }],
                }).collect(),
                stop: None, end_bit: Some(64), trailing_bits: Some(0),
            };
            hover_max_durability(l, &item, &stats, &tail, u8::from(socketed) * 2, 45, current).ok()
        };
        let runeword = ItemFlags::SOCKETED | ItemFlags::RUNEWORD;
        assert_eq!(max(&mut l, true, 0, 74, &[(Base, 75, 65)]), Some(74), "45 + 45 * 65 / 100");
        assert_eq!(max(&mut l, true, runeword, 40, &[(Base, 75, 15), (Runeword, 75, 50), (Runeword, 73, 10)]), Some(84));
        assert_eq!(max(&mut l, true, 0, 5, &[(Base, 75, -90)]), Some(5));
        assert_eq!(max(&mut l, true, 0, 5, &[(Set(0), 75, 50)]), None, "a set bonus may be inactive");
        assert_eq!(max(&mut l, false, runeword, 40, &[(Base, 75, 15)]), None, "another writer may merge the fillers");
        assert_eq!(max(&mut l, false, 0, 40, &[(Base, 75, 15)]), Some(51));
    }

    #[test]
    fn sockets_durability_and_quantity_come_from_the_fields_after_the_name() {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};
        let mut f = HashMap::new();
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";
        f.insert(WEAPONS, format!("{head}Throwing Knife\ttkni\ttkf\ttkf\t1\t2\tinvtkf\t1\t160\t0\t0\t0\n"));
        f.insert(ARMOR, format!("{head}Cap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t2\t0\t12\n"));
        f.insert(MISC, head.to_owned());
        f.insert(
            ITEMTYPES,
            "Code\tEquiv1\tMaxSockets1\tMaxSocketsLevelThreshold1\tMaxSockets2\tMaxSocketsLevelThreshold2\tMaxSockets3\n\
             helm\tarmo\t1\t25\t2\t40\t3\narmo\t\t0\t25\t0\t40\t0\ntkni\tthro\t0\t25\t0\t40\t0\nthro\tweap\t0\t25\t0\t40\t0\nweap\t\t0\t25\t0\t40\t0\n"
                .to_owned(),
        );
        // The installed widths and op columns of these rows.
        f.insert(
            ITEMSTATCOST,
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
             armorclass\t31\t11\t10\t\t\t\t\t\t\ndurability\t72\t9\t0\t\t\t\t\t\t\nmaxdurability\t73\t8\t0\t\t\t\t\t\t\n\
             item_maxdurability_percent\t75\t7\t20\t\t\t13\tmaxdurability\t\t\nitem_indesctructible\t152\t1\t\t\t\t\t\t\t\n\
             item_numsockets\t194\t4\t0\t\t\t\t\t\t\nitem_extra_stack\t254\t8\t0\t\t\t\t\t\t\n"
                .to_owned(),
        );
        let mut l = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Files(f, HashSet::new()), "enUS"))));
        l.set_player(ME);
        let send = |l: &mut LiveItems, id: u32, w: &Bits| {
            l.apply(&world(ItemAction::PutInContainer, id, d2_items::items::decode_item_bits(&w.bytes)))
        };
        // Normal socketed ethereal cap, 1 of 3 written sockets filled: defense 3, durability 8 of 12, no stats.
        let mut w = Bits::complete(F | ItemFlags::SOCKETED | ItemFlags::ETHEREAL, b"cap ", 0, 1, 2);
        w.put(3 + 10, 11).put(12, 8).put(8, 9).put(3, 4).put(511, 9);
        send(&mut l, 180, &w);
        // Magic throwing knife: maximum durability 0 (no current value), quantity 120, one stat follows.
        let mut w = Bits::complete(F, b"tkf ", 3, 0, 4);
        w.put(0, 22).put(0, 8).put(120, 9).put(400, 9).put(0, 7);
        send(&mut l, 181, &w);
        // The bitstream ends inside the current durability.
        let mut w = Bits::complete(F | ItemFlags::SOCKETED, b"cap ", 5, 0, 2);
        w.put(3 + 10, 11).put(12, 8);
        send(&mut l, 182, &w);
        // Magic caps (no affix ids), current durability 10, base maximum 12.
        let magic_cap = |l: &mut LiveItems, id: u32, x: u32, stats: &[(u32, u32, usize)]| {
            let mut w = Bits::complete_at(F, b"cap ", x, 2, 0, 4);
            w.put(0, 22).put(3 + 10, 11).put(12, 8).put(10, 9);
            for &(stat, value, width) in stats {
                w.put(stat, 9).put(value, width);
            }
            w.put(511, 9);
            send(l, id, &w);
        };
        magic_cap(&mut l, 183, 0, &[(73, 5, 8)]);
        magic_cap(&mut l, 184, 2, &[(73, 5, 8), (75, 20 + 20, 7)]);
        magic_cap(&mut l, 186, 4, &[(152, 1, 1)]);
        magic_cap(&mut l, 187, 6, &[(75, 40, 7), (400, 1, 8)]);
        l.apply_stat(&cmd::ItemStat { item: ItemGuid(184), stat: STAT_DURABILITY, value: 9, layer: 0 });
        let mut w = Bits::complete(F, b"tkf ", 9, 0, 4);
        w.put(0, 22).put(0, 8).put(120, 9).put(254, 9).put(40, 8).put(511, 9);
        send(&mut l, 185, &w);

        let v = l.view();
        let hover = |id: u32| v.items.iter().find(|i| i.id == id).unwrap().hover.clone();
        let fields = |id: u32| {
            let h = hover(id);
            (h.sockets, h.durability, h.quantity)
        };
        assert_eq!(hover(180).item_level, Some(30));
        // Level 30, helm maximum 2, gemsockets 2, area 4: the written 3 is clamped to 2.
        assert_eq!(
            fields(180),
            (
                HoverField::Value(HoverSockets { total: 2, filled: 1 }),
                HoverField::Value(HoverCount { current: 8, max: 12, max_final: true }),
                HoverField::Absent
            )
        );
        assert_eq!(
            fields(181),
            (HoverField::Absent, HoverField::Absent, HoverField::Value(HoverCount { current: 120, max: 160, max_final: false })),
            "a stat follows: the maximum is the base value"
        );
        assert_eq!(fields(182), (HoverField::Unknown, HoverField::Unknown, HoverField::Absent));
        let count = |current, max, max_final| HoverField::Value(HoverCount { current, max, max_final });
        assert_eq!(fields(183).1, count(10, 17, true), "maxdurability in the base list adds to the wire maximum");
        assert_eq!(fields(184).1, count(9, 19, true), "wire base 12 + flat 5 + trunc(12 * 20 / 100), with confirmed current 9");
        assert_eq!(fields(187).1, count(10, 12, false), "an incomplete list can hide another operand");
        assert_eq!(fields(185).2, count(120, 200, true), "maxstack + item_extra_stack");
        assert_eq!(fields(186).1, HoverField::Absent, "indestructible: no durability");
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.starts_with("item 182: fields after the name") && n.contains("durability")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("item 181: maximum quantity not final") && n.contains("UnknownStat(400)")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("item 187: maximum durability not final")), "{notes:?}");
        assert!(
            matches!(&l.get(180).unwrap().tail, InstanceTail::Decoded { item_level: 30, sockets_filled: 1, tail, .. } if tail.armor_class == TailField::Value(3))
        );
        let InstanceTail::Decoded { stats, .. } = &l.get(185).unwrap().tail else { panic!("185 not decoded") };
        assert_eq!(stats.sum(StatListKind::Base, 254, 0), Some(40), "the decoded lists are kept for the tooltip and other readers");

        // A 0x3E maximum is absolute. It cannot serve as the flat component in the calculation.
        l.apply_stat(&cmd::ItemStat { item: ItemGuid(184), stat: STAT_MAXDURABILITY, value: 17, layer: 0 });
        let updated = l.view();
        assert_eq!(updated.items.iter().find(|i| i.id == 184).unwrap().hover.durability, count(9, 12, false));

        // A later packet that stops before the name keeps the decoded fields.
        l.apply(&world(
            ItemAction::PutInContainer,
            180,
            bits(F | ItemFlags::SOCKETED | ItemFlags::ETHEREAL, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"cap ")),
        ));
        assert_eq!(l.view().items.iter().find(|i| i.id == 180).unwrap().hover.sockets, HoverField::Value(HoverSockets { total: 2, filled: 1 }));
    }

    #[test]
    fn own_stats_keep_known_zero_conditional_and_unknown_apart_and_never_go_stale() {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};
        let mut f = HashMap::new();
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";
        f.insert(WEAPONS, format!("{head}Throwing Knife\ttkni\ttkf\ttkf\t1\t2\tinvtkf\t1\t160\t0\t0\t0\n"));
        f.insert(ARMOR, format!("{head}Cap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t2\t0\t12\n"));
        f.insert(MISC, format!("{head}Ruby\tgema\tgcr\tgcr\t1\t1\tinvgcr\t0\t0\t0\t0\t0\n"));
        f.insert(ITEMTYPES, "Code\tEquiv1\nhelm\tarmo\narmo\t\ntkni\tthro\nthro\tweap\nweap\t\ngema\tgem\ngem\tsocket\nsocket\t\n".to_owned());
        f.insert(
            ITEMSTATCOST,
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
             armorclass\t31\t11\t10\t\t\t\t\t\t\nfireresist\t39\t8\t50\t\t\t\t\t\t\ndurability\t72\t9\t0\t\t\t\t\t\t\n\
             maxdurability\t73\t8\t0\t\t\t\t\t\t\nitem_numsockets\t194\t4\t0\t\t\t\t\t\t\n"
                .to_owned(),
        );
        let mut l = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Files(f, HashSet::new()), "enUS"))));
        l.set_player(ME);
        let send = |l: &mut LiveItems, action: ItemAction, id: u32, w: &Bits| {
            l.apply(&world(action, id, d2_items::items::decode_item_bits(&w.bytes)))
        };
        // Normal cap, no stats (known zero).
        let mut w = Bits::complete(F, b"cap ", 0, 0, 2);
        w.put(3 + 10, 11).put(12, 8).put(12, 9).put(511, 9);
        send(&mut l, ItemAction::PutInContainer, 190, &w);
        // Magic cap: fire resist +10 (written 60, Save Add 50).
        let magic = |fire: u32| {
            let mut w = Bits::complete(F, b"cap ", 2, 0, 4);
            w.put(0, 22).put(3 + 10, 11).put(12, 8).put(12, 9).put(39, 9).put(fire + 50, 8).put(511, 9);
            w
        };
        send(&mut l, ItemAction::PutInContainer, 191, &magic(10));
        // Set cap (set row 0, mask bit 0): an empty base list, a set list with maxdurability +3.
        let mut w = Bits::complete(F, b"cap ", 4, 0, 5);
        w.put(0, 12).put(3 + 10, 11).put(12, 8).put(12, 9).put(1, 5).put(511, 9).put(73, 9).put(3, 8).put(511, 9);
        send(&mut l, ItemAction::PutInContainer, 192, &w);
        // Unidentified magic cap: no affix ids, no list sent.
        let mut w = Bits::complete(F & !ItemFlags::IDENTIFIED, b"cap ", 6, 0, 4);
        w.put(3 + 10, 11).put(12, 8).put(12, 9);
        send(&mut l, ItemAction::PutInContainer, 193, &w);
        // Magic cap whose list stops at a stat without a row.
        let mut w = Bits::complete(F, b"cap ", 8, 0, 4);
        w.put(0, 22).put(3 + 10, 11).put(12, 8).put(12, 9).put(400, 9).put(0, 8);
        send(&mut l, ItemAction::PutInContainer, 194, &w);

        // Complete lists followed by two more bytes: out of step, not read.
        let mut w = magic(10);
        w.put(0, 16);
        send(&mut l, ItemAction::PutInContainer, 196, &w);
        assert_eq!(l.get(196).unwrap().own_stats(), OwnStats::Unknown, "more than byte padding after the last list");

        let own = |l: &LiveItems, id: u32| {
            let s = l.get(id).unwrap().own_stats();
            (s.active_total(39, 0), s.conditional_carries(73))
        };
        assert_eq!(l.get(190).unwrap().own_stats(), OwnStats::Nothing);
        assert_eq!(own(&l, 190), (Some(0), Some(false)), "empty lists: a known zero");
        assert!(matches!(l.get(191).unwrap().own_stats(), OwnStats::Lists(_)));
        assert_eq!(own(&l, 191), (Some(10), Some(false)));
        assert_eq!(l.get(191).unwrap().own_stats().active_total(73, 0), Some(0), "complete lists without the stat: zero");
        assert_eq!(own(&l, 192), (Some(0), Some(true)), "the set list is conditional, not active");
        assert_eq!((l.get(193).unwrap().own_stats(), own(&l, 193)), (OwnStats::NotSent, (None, None)));
        assert_eq!((l.get(194).unwrap().own_stats(), own(&l, 194)), (OwnStats::Unknown, (None, None)), "incomplete is not zero");

        let v = l.view();
        let stats = |id: u32| v.items.iter().find(|i| i.id == id).unwrap().hover.stats.clone();
        let st = |id, value| HoverStat { id, param: 0, value };
        let lists = |base: Vec<HoverStat>, sets: Vec<(u8, Vec<HoverStat>)>, complete| {
            HoverField::Value(HoverStatLists { base, runeword: Vec::new(), sets, complete })
        };
        assert_eq!(stats(190), lists(vec![], vec![], true), "no modifiers");
        assert_eq!(stats(191), lists(vec![st(39, 10)], vec![], true));
        assert_eq!(stats(192), lists(vec![], vec![(0, vec![st(73, 3)])], true));
        assert_eq!(stats(193), HoverField::Absent, "unidentified");
        assert_eq!(stats(194), lists(vec![], vec![], false), "stopped at its first stat: an empty prefix, not complete");
        assert_eq!(stats(196), HoverField::Unknown, "read out of step");

        // A move without the complete header keeps the lists; new content (an update action, other content flags,
        // a complete packet that stops early) never keeps the earlier ones.
        let short = |flags: u32, x: u8| bits(flags, ItemMode::Stored, stored(x, 0, Some(InvPage::Inventory)), code(b"cap "));
        l.apply(&world(ItemAction::PutInContainer, 191, short(F, 2)));
        assert_eq!(own(&l, 191), (Some(10), Some(false)), "moved: same item");
        l.apply(&world(ItemAction::UpdateStats, 191, short(F, 2)));
        assert_eq!(own(&l, 191), (None, None), "an update without a decodable item: unknown, not the old +10");
        send(&mut l, ItemAction::PutInContainer, 191, &magic(25));
        assert_eq!(own(&l, 191), (Some(25), Some(false)), "the new complete packet replaces the lists");
        l.apply(&world(ItemAction::PutInContainer, 191, short(F | ItemFlags::ETHEREAL, 2)));
        assert_eq!(own(&l, 191), (None, None), "other content flags");
        let mut cut = Bits::complete(F, b"cap ", 0, 0, 2);
        cut.put(3 + 10, 11);
        send(&mut l, ItemAction::PutInContainer, 190, &cut);
        assert_eq!(l.get(190).unwrap().own_stats(), OwnStats::Unknown, "a complete packet that stops early");

        // Socketed child: listed under its parent and gone with it; a re-used id starts unknown.
        let mut ruby = Bits::complete(F, b"gcr ", 0, 0, 2);
        ruby.put(511, 9);
        l.apply(&owned(ItemAction::ItemInSocket, 195, (UNIT_ITEM, 191), d2_items::items::decode_item_bits(&ruby.bytes)));
        assert_eq!(l.socketed(191).iter().map(|i| i.id).collect::<Vec<_>>(), [195]);
        l.remove(191);
        assert!(l.get(191).is_none() && l.get(195).is_none() && l.socketed(191).is_empty());
        l.apply(&world(ItemAction::PutInContainer, 191, short(F, 2)));
        assert_eq!(own(&l, 191), (None, None), "removed then seen again: no stale lists");
        // A different base code for a live id replaces the item.
        send(&mut l, ItemAction::PutInContainer, 192, &magic(10));
        let tkf = bits(F, ItemMode::Stored, stored(4, 0, Some(InvPage::Inventory)), code(b"tkf "));
        l.apply(&world(ItemAction::PutInContainer, 192, tkf));
        assert_eq!(l.get(192).unwrap().own_stats(), OwnStats::Unknown);
    }

    #[test]
    fn extended_item_tails_decode_ten_bit_stat_lists_from_0x9c_and_0x9d() {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};
        let mut f = HashMap::new();
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";
        f.insert(WEAPONS, head.to_owned());
        f.insert(ARMOR, format!("{head}Cap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t2\t0\t12\n"));
        f.insert(MISC, head.to_owned());
        f.insert(ITEMTYPES, "Code\tEquiv1\nhelm\tarmo\narmo\t\n".to_owned());
        f.insert(
            ITEMSTATCOST,
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
             armorclass\t31\t11\t10\t\t\t\t\t\t\nfireresist\t39\t8\t50\t\t\t\t\t\t\ndurability\t72\t9\t0\t\t\t\t\t\t\n\
             maxdurability\t73\t8\t0\t\t\t\t\t\t\nitem_numsockets\t194\t4\t0\t\t\t\t\t\t\nwidestat511\t511\t8\t0\t\t\t\t\t\t\nwidestat538\t538\t8\t0\t\t\t\t\t\t\n"
                .to_owned(),
        );
        let catalog = Arc::new(ItemCatalog::load(&Files(f, HashSet::new()), "enUS"));
        let mut l = LiveItems::with_server_columns(Some(catalog), &crate::server_stats::ServerColumns::Installed);
        l.set_player(ME);
        assert!(l.stat_tables.as_ref().unwrap().defs.profile().is_extended(), "a stat above 510 selects the ten-bit stat id");
        // Magic cap whose list starts with stat 511 = 5 (the nine-bit terminator), then fire resist +10 (written 60, Save Add 50), stat 538 = 7.
        let mut w = Bits::complete(F, b"cap ", 2, 0, 4);
        w.put(0, 22).put(3 + 10, 11).put(12, 8).put(12, 9).put(511, 10).put(5, 8).put(39, 10).put(60, 8).put(538, 10).put(7, 8).put(0x3ff, 10);
        let bits = d2_items::items::decode_item_bits(&w.bytes);
        l.apply(&world(ItemAction::PutInContainer, 301, bits.clone()));
        l.apply(&owned(ItemAction::PutInContainer, 302, (0, ME), bits));
        for id in [301, 302] {
            let stats = l.get(id).unwrap().own_stats();
            assert_eq!([39, 511, 538].map(|stat| stats.active_total(stat, 0)), [Some(10), Some(5), Some(7)], "item {id}");
        }
        // Normal runeword cap: an empty base list, then a runeword list with stat 538. A nine-bit terminator misreads both.
        let mut w = Bits::complete(F | ItemFlags::RUNEWORD | ItemFlags::SOCKETED, b"cap ", 4, 0, 2);
        w.put(20507, 16).put(3 + 10, 11).put(12, 8).put(12, 9).put(2, 4).put(0x3ff, 10).put(538, 10).put(7, 8).put(0x3ff, 10);
        l.apply(&world(ItemAction::PutInContainer, 303, d2_items::items::decode_item_bits(&w.bytes)));
        let stats = l.get(303).unwrap().own_stats();
        assert_eq!((stats.active_total(538, 0), stats.active_total(39, 0)), (Some(7), Some(0)), "runeword list");
    }

    #[cfg(test)]
    pub(super) fn socket_catalog() -> Arc<ItemCatalog> {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};
        let mut f = HashMap::new();
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";
        f.insert(WEAPONS, head.to_owned());
        let armor_head = format!("{}\thasinv\n", head.trim_end());
        f.insert(ARMOR, format!("{armor_head}Cap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t2\t0\t12\t1\n"));
        f.insert(d2r_assets::item_catalog::GEMS, "code\tletter\nr01\tr01L\nr08\tr08L\n".into());
        f.insert(STRING_FILES[1], r#"[{"Key":"r01L","enUS":"El"},{"Key":"r08L","enUS":"Ral"},{"Key":"RuneQuote","enUS":"'"}]"#.into());
        f.insert(MISC, format!("{head}Chipped Ruby\tgemr\tgcr\tgcr\t1\t1\tinvgsrc\t0\t0\t0\t0\t0\nEl Rune\trune\tr01\tr01\t1\t1\tinvrEl\t0\t0\t0\t0\t0\nRal Rune\trune\tr08\tr08\t1\t1\tinvrRal\t0\t0\t0\t0\t0\n"));
        f.insert(
            ITEMTYPES,
            "Code\tEquiv1\tMaxSockets1\tMaxSocketsLevelThreshold1\tMaxSockets2\tMaxSocketsLevelThreshold2\tMaxSockets3\n\
             helm\tarmo\t1\t25\t2\t40\t3\narmo\t\t0\t25\t0\t40\t0\n"
                .to_owned(),
        );
        f.insert(
            ITEMSTATCOST,
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
             armorclass\t31\t11\t10\t\t\t\t\t\t\ndurability\t72\t9\t0\t\t\t\t\t\t\nmaxdurability\t73\t8\t0\t\t\t\t\t\t\n\
             item_numsockets\t194\t4\t0\t\t\t\t\t\t\n"
                .to_owned(),
        );
        f.insert(ITEMS_JSON, r#"[{"cap":{"asset":"helmet/cap"}},{"gcr":{"asset":"gem/chipped_ruby"}}]"#.to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"cap","enUS":"Cap"},{"Key":"gcr","enUS":"Chipped Ruby"},{"Key":"r01","enUS":"El Rune"}]"#.to_owned());
        // The installed storage holds the chipped ruby picture; this catalog gives the rune no items.json asset.
        let pictures = ["data/hd/global/ui/items/armor/helmet/cap.sprite", "data/hd/global/ui/items/misc/gem/chipped_ruby.sprite"];
        Arc::new(ItemCatalog::load(&Files(f, pictures.into_iter().map(String::from).collect()), "enUS"))
    }

    #[test]
    fn socket_items_follow_the_socket_number_and_keep_unknown_fillers_apart() {
        let mut l = LiveItems::new(Some(socket_catalog()));
        l.set_player(ME);
        // Normal caps at level 30 (2 sockets allowed): armor class 3, durability 12 of 12, 2 sockets, empty list.
        let cap = |l: &mut LiveItems, id: u32, x: u32, flags: u32, filled: u32| {
            let mut w = Bits::complete(flags, b"cap ", x, filled, 2);
            w.put(3 + 10, 11).put(12, 8).put(12, 9);
            if flags & ItemFlags::SOCKETED != 0 {
                w.put(2, 4);
            }
            w.put(511, 9);
            l.apply(&world(ItemAction::PutInContainer, id, d2_items::items::decode_item_bits(&w.bytes)));
        };
        cap(&mut l, 200, 0, F | ItemFlags::SOCKETED, 2);
        cap(&mut l, 203, 2, F | ItemFlags::SOCKETED, 1);
        cap(&mut l, 204, 4, F | ItemFlags::SOCKETED, 0);
        cap(&mut l, 206, 8, F, 0);
        // The bitstream ends inside the durability: socket total unknown.
        let mut w = Bits::complete(F | ItemFlags::SOCKETED, b"cap ", 6, 1, 2);
        w.put(3 + 10, 11).put(12, 8);
        l.apply(&world(ItemAction::PutInContainer, 205, d2_items::items::decode_item_bits(&w.bytes)));
        // Compact fillers in their parent's sockets; the wire column is the socket number.
        let filler = |l: &mut LiveItems, id: u32, parent: u32, c: &[u8; 4], socket: u8| {
            let b = bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(socket, 0, None), code(c));
            l.apply(&owned(ItemAction::ItemInSocket, id, (UNIT_ITEM, parent), b));
        };
        filler(&mut l, 210, 200, b"gcr ", 1);
        filler(&mut l, 211, 200, b"r01 ", 0);

        let slots = |l: &mut LiveItems, id: u32| l.view().items.iter().find(|i| i.id == id).unwrap().hover.socket_items.clone();
        let ruby = |id| {
            HoverSocketSlot::Filled(HoverSocketItem {
                id,
                label: "Chipped Ruby".into(),
                art: Some("data/hd/global/ui/items/misc/gem/chipped_ruby.sprite".into()),
                classic_art: None,
            })
        };
        let el = HoverSocketSlot::Filled(HoverSocketItem { id: 211, label: "El Rune".into(), art: None, classic_art: None });
        use HoverSocketSlot::{Empty, Unknown};
        assert_eq!(slots(&mut l, 200), HoverField::Value(vec![el, ruby(210)]), "by socket number, not by arrival or id");
        assert_eq!(l.socketed(200).iter().map(|i| i.id).collect::<Vec<_>>(), [211, 210]);
        let letters = |l: &mut LiveItems, id| l.view().items.iter().find(|i| i.id == id).unwrap().hover.rune_letters.clone();
        assert_eq!(letters(&mut l, 200).as_deref(), Some("'El'"), "mixed rune and gem");
        assert_eq!(letters(&mut l, 203), None, "a pending filler cannot yield a partial row");
        assert_eq!(letters(&mut l, 204), None, "empty sockets");
        assert_eq!(slots(&mut l, 203), HoverField::Value(vec![Unknown, Empty]), "1 filled, its filler not received: not empty");
        assert_eq!(slots(&mut l, 204), HoverField::Value(vec![Empty, Empty]));
        assert_eq!(slots(&mut l, 205), HoverField::Unknown, "socket total unknown");
        assert_eq!(slots(&mut l, 206), HoverField::Absent, "no sockets");
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.starts_with("item code r01: HD picture UNRESOLVED")), "{notes:?}");

        // A filler outside the decoded total, then two fillers in one socket: nothing is placed by guess.
        filler(&mut l, 212, 204, b"gcr ", 3);
        assert_eq!(slots(&mut l, 204), HoverField::Unknown, "socket 3 of 2");
        l.remove(212);
        assert_eq!(slots(&mut l, 204), HoverField::Value(vec![Empty, Empty]), "the filler is gone");
        filler(&mut l, 213, 203, b"gcr ", 0);
        assert_eq!(slots(&mut l, 203), HoverField::Value(vec![ruby(213), Empty]), "the missing filler arrived");
        // The parent moves (the server sends it again at its new bag cell, then its filler): its filled and empty
        // socket stay.
        let mut w = Bits::complete_at(F | ItemFlags::SOCKETED, b"cap ", 2, 2, 1, 2);
        w.put(3 + 10, 11).put(12, 8).put(12, 9).put(2, 4).put(511, 9);
        l.apply(&world(ItemAction::PutInContainer, 203, d2_items::items::decode_item_bits(&w.bytes)));
        filler(&mut l, 213, 203, b"gcr ", 0);
        assert_eq!(l.view().items.iter().find(|i| i.id == 203).unwrap().location, Location::Bag { column: 2, row: 2 });
        assert_eq!(slots(&mut l, 203), HoverField::Value(vec![ruby(213), Empty]), "filled and empty socket across the move");
        filler(&mut l, 214, 203, b"r01 ", 0);
        assert_eq!(slots(&mut l, 203), HoverField::Unknown, "two fillers in socket 0");
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.starts_with("item 204: filler 212 in socket Some(3) of 2")), "{notes:?}");
        assert!(notes.iter().any(|n| n.starts_with("item 203: two fillers in socket Some(0)")), "{notes:?}");

        cap(&mut l, 204, 4, F | ItemFlags::SOCKETED, 2);
        filler(&mut l, 219, 204, b"r01 ", 1);
        assert_eq!(letters(&mut l, 204), None, "a known rune with another filler pending");
        filler(&mut l, 220, 204, b"r08 ", 0);
        assert_eq!(letters(&mut l, 204).as_deref(), Some("'RalEl'"), "order follows socket numbers");
        assert_eq!(letters(&mut l, 203), None, "conflicting fillers remain unresolved");

        // The parent's removal takes its fillers and their socket numbers.
        l.remove(200);
        assert!(l.get(210).is_none() && l.get(211).is_none() && l.socketed(200).is_empty());
        assert!(!l.socket_index.contains_key(&210) && !l.socket_index.contains_key(&211));
    }

    #[test]
    fn smaller_bag_item_swapping_larger_equipped_weapon_leaves_displaced_on_cursor() {
        let mut l = live();
        // `cap ` is 2x2; `hax ` is 1x3. Put `cap ` equipped in slot 4 (rarm) and `hax ` in bag at (9, 0)
        // (right edge of 10x4 bag where a 2x2 item cannot fit at x=9).
        l.apply(&owned(ItemAction::Equip, 10, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::RightArm), code(b"cap "))));
        l.apply(&world(ItemAction::PutInContainer, 11, bits(F, ItemMode::Stored, stored(9, 0, Some(InvPage::Inventory)), code(b"hax "))));
        let steps = l.plan_move(MoveRequest {
            item_id: 11,
            from: Location::Bag { column: 9, row: 0 },
            to: Location::Equipment(4),
        }).expect("swap must succeed and leave larger displaced item on cursor");
        assert_eq!(
            steps,
            vec![
                ItemCommand::PickUpStoredItem { item: ItemGuid(11) },
                ItemCommand::SwapCursorWithBody { item: ItemGuid(11), loc: cmd::BodyLoc::RightArm },
            ]
        );
    }

    #[test]
    #[ignore = "requires installed item tables (D2R_GAME_FILES)"]
    fn installed_sorceress_swords_follow_confirmed_arm_receipts() {
        use crate::play::movement::others::worn_of;
        use crate::server_stats::ServerColumns;
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{Position, WorldEvent};

        let files = d2r_assets::gamefiles::require();
        let catalog = Arc::new(ItemCatalog::load(files, "enUS"));
        let mut world = ClientWorld::new("Sage");
        world.items = LiveItems::with_server_columns(Some(catalog), &ServerColumns::Installed);
        world.apply(&WorldEvent::PlayerAssigned {
            id: ME, class: 1, name: b"Sage".to_vec(), position: Position { x: 50, y: 50 },
        });
        assert_eq!(world.player_id, Some(ME));
        for (n, raw) in [b"2hs ", b"clm ", b"gis ", b"bsw ", b"flb ", b"gsd "].into_iter().enumerate() {
            let id = 100 + n as u32;
            let name = std::str::from_utf8(raw).unwrap().trim_end();
            let receipt = |action, arm| WorldEvent::Item(owned(
                action, id, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(arm), code(raw)),
            ));
            let check = |world: &mut ClientWorld, active: bool| {
                let view = world.items.view();
                let visible: Vec<_> = view.items.iter().map(|item| (item.id, item.location)).collect();
                let worn = worn_of(&world.items, ME);
                if active {
                    assert_eq!(visible, [(id, Location::Equipment(4))], "{name}");
                    assert_eq!(worn, [(name.to_owned(), "rarm".to_owned())], "{name}");
                } else {
                    assert!(visible.is_empty() && worn.is_empty(), "{name}: {visible:?}, {worn:?}");
                }
            };
            world.apply(&receipt(ItemAction::Equip, BodyLoc::RightArm));
            check(&mut world, true);
            world.apply(&receipt(ItemAction::WeaponSwitch, BodyLoc::SwitchRightArm));
            check(&mut world, false);
            world.apply(&receipt(ItemAction::WeaponSwitch, BodyLoc::RightArm));
            check(&mut world, true);
            world.apply(&receipt(ItemAction::AutoUnequip, BodyLoc::RightArm));
            check(&mut world, false);
            world.items.remove_unit(id);
        }
    }

    #[test]
    fn death_auto_unequip_and_corpse_recovery_sync_panel_and_worn() {
        const CORPSE: u32 = ME + 100;
        let mut l = live();
        l.apply(&owned(ItemAction::Equip, 10, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        assert_eq!(l.view().items.len(), 1);
        assert_eq!(crate::play::movement::others::worn_of(&l, ME), vec![("cap".to_string(), "head".to_string())]);
        // Death: server sends AutoUnequip on local player (still in ItemMode::Equip), then equips item on corpse.
        l.apply(&owned(ItemAction::AutoUnequip, 10, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        assert!(l.view().items.is_empty(), "AutoUnequip must clear Equipment panel slot immediately");
        assert!(crate::play::movement::others::worn_of(&l, ME).is_empty(), "AutoUnequip must clear worn_of immediately");
        l.apply(&owned(ItemAction::Equip, 10, (UNIT_PLAYER, CORPSE), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        assert!(l.view().items.is_empty());
        assert_eq!(crate::play::movement::others::worn_of(&l, CORPSE), vec![("cap".to_string(), "head".to_string())]);
        // Corpse recovery: server re-equips item onto local player.
        l.apply(&owned(ItemAction::Equip, 10, (UNIT_PLAYER, ME), bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        assert_eq!(l.view().items.len(), 1);
        assert_eq!(l.view().items[0].location, Location::Equipment(1));
        assert_eq!(crate::play::movement::others::worn_of(&l, ME), vec![("cap".to_string(), "head".to_string())]);
    }

    #[test]
    fn cube_transmute_output_with_in_store_flag_stays_in_own_cube() {
        let mut l = live();
        // Cube transmutation output can carry 0x0080_2010 (JUST_SAVED, IN_STORE, IDENTIFIED) on 0x9C PutInContainer.
        let flags = ItemFlags::JUST_SAVED | ItemFlags::IN_STORE | ItemFlags::IDENTIFIED;
        l.apply(&world(
            ItemAction::PutInContainer,
            105,
            bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Cube)), code(b"cap ")),
        ));
        let it = l.get(105).expect("transmuted output tracked");
        assert_eq!(it.place, Place::Cube { x: 0, y: 0 }, "PutInContainer on Cube with 0x2000 flag must stay in Place::Cube");
        assert_eq!(it.holder, Holder::Own, "PutInContainer on Cube with 0x2000 flag must belong to Holder::Own");
        // True vendor stock (AddToShop) still classifies as Place::Shop / Holder::Vendor.
        l.apply(&world(
            ItemAction::AddToShop,
            106,
            bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"cap ")),
        ));
        let shop_it = l.get(106).expect("shop item tracked");
        assert_eq!(shop_it.place, Place::Shop { x: 0, y: 0 });
        assert_eq!(shop_it.holder, Holder::Vendor);
    }

    #[test]
    fn trade_grid_put_with_in_store_flag_stays_on_trade_grids() {
        let mut l = live();
        // Starter and newly created items carry 0x2000 (ITEMFLAG_NEW / IN_STORE) until save/reload.
        let flags = ItemFlags::IDENTIFIED | ItemFlags::JUST_SAVED | ItemFlags::COMPACT_SAVE | ItemFlags::IN_STORE;
        l.apply(&world(
            ItemAction::PutInContainer,
            24,
            bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Trade)), code(b"cap ")),
        ));
        let own = l.get(24).expect("own trade item tracked");
        assert_eq!(own.place, Place::Trade { x: 0, y: 0 });
        assert_eq!(own.holder, Holder::Own);
        assert!(l.is_local(own));

        l.apply(&world(
            ItemAction::PutInContainer,
            25,
            bits(flags, ItemMode::Stored, stored(2, 1, Some(InvPage::TradeOffer)), code(b"hax ")),
        ));
        let partner = l.get(25).expect("partner trade item tracked");
        assert_eq!(partner.place, Place::TradeOffer { x: 2, y: 1 });
        assert_eq!(partner.holder, Holder::Own);
        assert!(l.is_local(partner));

        // Vendor stock still classifies as shop.
        l.apply(&world(
            ItemAction::AddToShop,
            26,
            bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"cap ")),
        ));
        let shop = l.get(26).expect("shop item tracked");
        assert_eq!((shop.place, shop.holder), (Place::Shop { x: 0, y: 0 }, Holder::Vendor));
    }

    #[test]
    fn broken_equipped_items_suppressed_from_3d_worn_but_kept_in_inventory() {
        let mut l = live();
        l.set_player(ME);
        let ok_flags = ItemFlags::ITEM | ItemFlags::IDENTIFIED;
        let broken_eth = ItemFlags::ITEM | ItemFlags::IDENTIFIED | ItemFlags::ETHEREAL | ItemFlags::BROKEN;
        let broken_noneth = ItemFlags::ITEM | ItemFlags::IDENTIFIED | ItemFlags::BROKEN;
        // Intact cap on head, broken non-ethereal cap on torso, broken ethereal hand axe in right hand (all in mock catalog).
        l.apply(&owned(ItemAction::Equip, 10, (UNIT_PLAYER, ME), bits(ok_flags, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "))));
        l.apply(&owned(ItemAction::Equip, 11, (UNIT_PLAYER, ME), bits(broken_noneth, ItemMode::Equip, equip(BodyLoc::Torso), code(b"cap "))));
        l.apply(&owned(ItemAction::Equip, 12, (UNIT_PLAYER, ME), bits(broken_eth, ItemMode::Equip, equip(BodyLoc::RightArm), code(b"hax "))));
        // 3D hero worn appearance excludes broken torso & broken ethereal sword, keeping only the intact cap.
        assert_eq!(
            crate::play::movement::others::worn_of(&l, ME),
            vec![("cap".to_string(), "head".to_string())],
            "broken ethereal and non-ethereal equipped items must not render on 3D hero model"
        );
        // Inventory UI paperdoll still displays all 3 equipped items.
        assert_eq!(l.view().items.len(), 3, "broken items stay visible in Inventory UI");
    }

    /// Stored item bits as the server writes them: the store page field is the page id plus one.
    fn stored_wire(mode: u32, x: u32, y: u32, page_id: u32) -> ItemBits {
        let mut w = Bits::default();
        w.put(F, 32).put(101, 10).put(mode, 3).put(0, 4).put(x, 4).put(y, 4).put(page_id + 1, 3);
        w.put(u32::from_le_bytes(*b"cap "), 32);
        d2_items::items::decode_item_bits(&w.bytes)
    }

    #[test]
    fn extra_pages_map_from_the_wire_page_ids_and_the_vanilla_pages_stay() {
        let mut l = live();
        for (id, page_id, expected) in [
            (201, 0, Place::Bag { x: 3, y: 2 }),
            (202, 3, Place::Cube { x: 3, y: 2 }),
            (203, 4, Place::Stash { x: 3, y: 2 }),
            (204, 5, Place::Extra { page: 5, x: 3, y: 2 }),
            (205, 6, Place::Extra { page: 6, x: 3, y: 2 }),
        ] {
            l.apply(&world(ItemAction::PutInContainer, id, stored_wire(0, 3, 2, page_id)));
            assert_eq!(l.get(id).unwrap().place, expected, "wire page id {page_id}");
        }
        let decoded = |page_id| stored_wire(0, 3, 2, page_id).location;
        assert_eq!(decoded(5), Some(stored(3, 2, Some(InvPage::Belt))), "id 5 is field 6");
        assert_eq!(decoded(6), Some(stored(3, 2, Some(InvPage::Other(6)))), "id 6 is field 7");
        // Other page fields stay unplaced, and a belt-mode item keeps its belt slot.
        l.apply(&world(ItemAction::PutInContainer, 206, ItemBits { location: Some(stored(1, 0, Some(InvPage::Other(5)))), ..stored_wire(0, 1, 0, 0) }));
        assert_eq!(l.get(206).unwrap().place, Place::Unplaced);
        l.apply(&world(ItemAction::PutInContainer, 207, bits(F, ItemMode::InBelt, stored(2, 0, None), code(b"hp1 "))));
        assert_eq!(l.get(207).unwrap().place, Place::Belt(2));
    }

    #[test]
    fn classic_dc6_art_populates_item_belt_cursor_and_socket_views() {
        use d2r_assets::item_catalog::{ITEMSTATCOST, ITEMTYPES};

        let mut f = HashMap::new();
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";
        f.insert(WEAPONS, format!("{head}Hand Axe\taxe\thax\thax\t1\t3\tinvhax\t0\t0\t0\t0\t0\n"));
        let armor_head = format!("{}\thasinv\n", head.trim_end());
        f.insert(ARMOR, format!("{armor_head}Cap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t2\t0\t12\t1\n"));
        f.insert(MISC, format!("{head}Minor Healing Potion\thpot\thp1\thp1\t1\t1\tinvhp1\t0\t0\t0\t0\t0\nChipped Ruby\tgemr\tgcr\tgcr\t1\t1\tinvgsrc\t0\t0\t0\t0\t0\n"));
        f.insert(
            ITEMTYPES,
            "Code\tEquiv1\tMaxSockets1\tMaxSocketsLevelThreshold1\tMaxSockets2\tMaxSocketsLevelThreshold2\tMaxSockets3\n\
             helm\tarmo\t1\t25\t2\t40\t3\narmo\t\t0\t25\t0\t40\t0\n"
                .to_owned(),
        );
        f.insert(
            ITEMSTATCOST,
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
             armorclass\t31\t11\t10\t\t\t\t\t\t\ndurability\t72\t9\t0\t\t\t\t\t\t\nmaxdurability\t73\t8\t0\t\t\t\t\t\t\n\
             item_numsockets\t194\t4\t0\t\t\t\t\t\t\n"
                .to_owned(),
        );
        f.insert(ITEMS_JSON, r#"[{"hax":{"asset":"axe/hand_axe"}},{"cap":{"asset":"helmet/cap"}},{"hp1":{"asset":"potion/healing_potion_minor"}},{"gcr":{"asset":"gem/chipped_ruby"}}]"#.to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"cap","enUS":"Cap"},{"Key":"hp1","enUS":"Minor Healing Potion"},{"Key":"gcr","enUS":"Chipped Ruby"}]"#.to_owned());
        let stored_files = [
            "data/hd/global/ui/items/weapon/axe/hand_axe.sprite",
            "data/hd/global/ui/items/armor/helmet/cap.sprite",
            "data/hd/global/ui/items/misc/potion/healing_potion_minor.sprite",
            "data/hd/global/ui/items/misc/gem/chipped_ruby.sprite",
            "data/global/items/invhax.dc6",
            "data/global/items/invcap.dc6",
            "data/global/items/invhp1.dc6",
            "data/global/items/invgsrc.dc6",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let mut l = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Files(f, stored_files), "enUS"))));
        l.set_player(ME);

        let mut cap_bits = Bits::complete(F | ItemFlags::SOCKETED, b"cap ", 0, 1, 2);
        cap_bits.put(3 + 10, 11).put(12, 8).put(12, 9).put(1, 4).put(511, 9);
        l.apply(&world(ItemAction::PutInContainer, 1, d2_items::items::decode_item_bits(&cap_bits.bytes)));
        l.apply(&owned(ItemAction::ItemInSocket, 2, (UNIT_ITEM, 1), bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(0, 0, None), code(b"gcr "))));
        l.apply(&world(ItemAction::PutInContainer, 3, bits(F, ItemMode::InBelt, stored(0, 0, None), code(b"hp1 "))));
        l.apply(&world(ItemAction::GroundToCursor, 4, bits(F, ItemMode::OnCursor, stored(0, 0, None), code(b"hax "))));

        let bag = l.view();
        let cap = bag.items.iter().find(|i| i.id == 1).unwrap();
        assert_eq!(cap.classic_art.as_deref(), Some("data/global/items/invcap.dc6"));
        let HoverField::Value(slots) = &cap.hover.socket_items else { panic!("expected socket list") };
        assert_eq!(
            slots,
            &[HoverSocketSlot::Filled(HoverSocketItem {
                id: 2,
                label: "Chipped Ruby".into(),
                art: Some("data/hd/global/ui/items/misc/gem/chipped_ruby.sprite".into()),
                classic_art: Some("data/global/items/invgsrc.dc6".into()),
            })]
        );

        let belt = l.belt_view();
        assert_eq!(belt.items[0].classic_art.as_deref(), Some("data/global/items/invhp1.dc6"));

        let cursor = l.cursor_view().unwrap();
        assert_eq!(cursor.classic_art.as_deref(), Some("data/global/items/invhax.dc6"));
    }

    #[test]
    fn owned_update_stats_with_in_store_flag_keeps_socketed_runeword_in_personal_grids() {
        let mut l = live();
        let initial_flags = F | ItemFlags::IN_STORE | ItemFlags::SOCKETED;
        let runeword_flags = initial_flags | ItemFlags::RUNEWORD;
        let filler_flags = F | ItemFlags::IN_STORE;
        let cases = [
            (InvPage::Inventory, Place::Bag { x: 2, y: 1 }, 301u32, 311u32, 2u8, 1u8),
            (InvPage::Stash, Place::Stash { x: 1, y: 2 }, 302, 312, 1, 2),
            (InvPage::Cube, Place::Cube { x: 0, y: 0 }, 303, 313, 0, 0),
            (InvPage::Belt, Place::Extra { page: EXTRA_PAGE_IDS[0], x: 1, y: 1 }, 304, 314, 1, 1),
        ];

        for (page, expected_place, parent_id, filler_id, x, y) in cases {
            l.apply(&world(
                ItemAction::PutInContainer,
                parent_id,
                bits(initial_flags, ItemMode::Stored, stored(x, y, Some(page)), code(b"cap ")),
            ));
            l.apply(&owned(
                ItemAction::UpdateStats,
                parent_id,
                (UNIT_PLAYER, ME),
                bits(runeword_flags, ItemMode::Stored, stored(x, y, Some(page)), code(b"cap ")),
            ));
            l.apply(&owned(
                ItemAction::ItemInSocket,
                filler_id,
                (UNIT_ITEM, parent_id),
                bits(filler_flags, ItemMode::Socketed, stored(0, 0, None), code(b"hp1 ")),
            ));

            let parent = l.get(parent_id).expect("updated socketed parent tracked");
            assert_eq!(parent.place, expected_place);
            assert_eq!(parent.holder, Holder::Unit { unit_type: UNIT_PLAYER, unit_id: ME });
            assert!(l.is_local(parent));
            assert!(parent.flags.is_some_and(|f| f.has(ItemFlags::RUNEWORD)));

            let filler = l.get(filler_id).expect("socket filler tracked");
            assert_eq!(filler.place, Place::Socket { parent: parent_id });
            assert_eq!(filler.holder, Holder::Parent(parent_id));
            assert_eq!(l.socketed(parent_id).iter().map(|i| i.id).collect::<Vec<_>>(), [filler_id]);
        }

        let bag_view = l.view();
        assert_eq!(bag_view.items.iter().map(|i| (i.id, i.location)).collect::<Vec<_>>(), [(301, Location::Bag { column: 2, row: 1 })]);
        assert!(l.items().all(|item| !matches!(item.place, Place::Shop { .. })));
    }

    #[test]
    fn add_quantity_with_in_store_flag_keeps_stackable_in_bag() {
        let mut l = live();
        let flags = F | ItemFlags::IN_STORE;
        l.apply(&world(
            ItemAction::PutInContainer,
            401,
            bits(flags, ItemMode::Stored, stored(3, 0, Some(InvPage::Inventory)), code(b"hp1 ")),
        ));
        l.apply(&world(
            ItemAction::AddQuantity,
            401,
            bits(flags, ItemMode::Stored, stored(3, 0, Some(InvPage::Inventory)), code(b"hp1 ")),
        ));

        let item = l.get(401).expect("stackable item tracked");
        assert_eq!(item.place, Place::Bag { x: 3, y: 0 });
        assert_eq!(item.holder, Holder::Own);
        assert!(l.is_local(item));
        assert_eq!(l.view().items.iter().map(|i| (i.id, i.location)).collect::<Vec<_>>(), [(401, Location::Bag { column: 3, row: 0 })]);

        l.apply(&world(
            ItemAction::AddToShop,
            402,
            bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), code(b"hp1 ")),
        ));
        let shop = l.get(402).expect("vendor stock tracked");
        assert_eq!((shop.place, shop.holder), (Place::Shop { x: 0, y: 0 }, Holder::Vendor));
    }

    #[test]
    fn idless_namespaced_runeword_resolves_via_socket_fillers() {
        use d2r_assets::item_catalog::ITEMTYPES;

        struct NsFiles {
            files: HashMap<&'static str, String>,
            namespaced: Vec<String>,
        }
        impl CatalogFiles for NsFiles {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.files.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
            }
            fn contains(&self, _rel: &str) -> bool {
                false
            }
            fn namespaced_strings(&self) -> Vec<String> {
                self.namespaced.clone()
            }
        }

        let ns_path = "data/local/lng/strings/samplepack/runewords.json";
        let files = NsFiles {
            files: HashMap::from([
                (ITEMTYPES, "Code\tEquiv1\tEquiv2\tMaxSockets1\tMaxSockets2\tMaxSockets3\nweap\t\t\t6\t6\t6\naxe\tweap\t\t6\t6\t6\nrune\t\t\t0\t0\t0\n".to_owned()),
                (WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tgemsockets\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\t2\n".to_owned()),
                (MISC, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nEl Rune\trune\tr01\tr01\t1\t1\tinvr01\nEld Rune\trune\tr02\tr02\t1\t1\tinvr02\n".to_owned()),
                (RUNES, "Name\tcomplete\titype1\tRune1\tRune2\nsamplepack:IronWord\t1\tweap\tr01\t\n".to_owned()),
                (STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"r01","enUS":"El Rune"},{"Key":"r02","enUS":"Eld Rune"}]"#.to_owned()),
                (ns_path, r#"[{"Key":"IronWord","enUS":"Iron Word"}]"#.to_owned()),
            ]),
            namespaced: vec![ns_path.to_owned()],
        };
        let mut l = LiveItems::new(Some(Arc::new(ItemCatalog::load(&files, "enUS"))));
        l.set_player(ME);
        l.set_bag_size([10, 4]);

        let normal = || Some(QualityData::Normal { charm_affix: None, monster_file: None, scroll_type: None });
        let mut matched = axe(500, ItemQuality::Normal, F | ItemFlags::SOCKETED | ItemFlags::RUNEWORD, normal(), 0);
        matched.item.runeword = Some(0);
        l.apply(&matched);
        l.items.get_mut(&500).unwrap().tail = InstanceTail::Decoded {
            item_level: 10,
            sockets_filled: 1,
            tail: ItemTail { sockets: TailField::Value(1), ..Default::default() },
            stats: ItemStats::default(),
        };
        l.apply(&owned(
            ItemAction::ItemInSocket,
            501,
            (UNIT_ITEM, 500),
            bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(0, 0, None), code(b"r01 ")),
        ));

        let mut unmatched = axe(510, ItemQuality::Normal, F | ItemFlags::SOCKETED | ItemFlags::RUNEWORD, normal(), 2);
        unmatched.item.runeword = Some(0);
        l.apply(&unmatched);
        l.items.get_mut(&510).unwrap().tail = InstanceTail::Decoded {
            item_level: 10,
            sockets_filled: 1,
            tail: ItemTail { sockets: TailField::Value(1), ..Default::default() },
            stats: ItemStats::default(),
        };
        l.apply(&owned(
            ItemAction::ItemInSocket,
            511,
            (UNIT_ITEM, 510),
            bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(0, 0, None), code(b"r02 ")),
        ));

        let mut undecoded = axe(520, ItemQuality::Normal, F | ItemFlags::SOCKETED | ItemFlags::RUNEWORD, normal(), 4);
        undecoded.item.runeword = Some(0);
        l.apply(&undecoded);
        l.apply(&owned(
            ItemAction::ItemInSocket,
            521,
            (UNIT_ITEM, 520),
            bits(F | ItemFlags::COMPACT_SAVE, ItemMode::Socketed, stored(0, 0, None), code(b"r01 ")),
        ));

        let v = l.view();
        let rw = v.items.iter().find(|i| i.id == 500).expect("matched runeword in bag");
        assert_eq!(rw.label, "Iron Word");
        assert_eq!(rw.hover.base_name.as_deref(), Some("Hand Axe"));
        assert_eq!(rw.hover.name, NameStatus::Final);

        let bad = v.items.iter().find(|i| i.id == 510).expect("unmatched runeword in bag");
        assert_eq!(bad.label, "Hand Axe");
        assert_eq!(bad.hover.name, NameStatus::Unresolved);

        let pending = v.items.iter().find(|i| i.id == 520).expect("undecoded-tail runeword in bag");
        assert_eq!(pending.label, "Hand Axe");
        assert_eq!(pending.hover.name, NameStatus::Unresolved);
    }

    #[test]
    fn ownerless_in_store_cursor_equip_belt_and_stat_updates_stay_local() {
        let mut l = live();
        let flags = ItemFlags::IDENTIFIED | ItemFlags::JUST_SAVED | ItemFlags::COMPACT_SAVE | ItemFlags::IN_STORE;
        let potion = code(b"hp1 ");
        let cap = code(b"cap ");

        // PutInBelt / SwapInBelt carrying explicit InvPage::Belt keep bought potions local and rendered.
        l.apply(&world(ItemAction::PutInBelt, 200, bits(flags, ItemMode::InBelt, stored(0, 0, Some(InvPage::Belt)), potion.clone())));
        l.apply(&world(ItemAction::SwapInBelt, 201, bits(flags, ItemMode::InBelt, stored(1, 0, Some(InvPage::Belt)), potion.clone())));
        assert_eq!(l.belt_view().items.iter().map(|i| (i.slot, i.id)).collect::<Vec<_>>(), [(0, 200), (1, 201)]);
        for id in [200, 201] {
            let item = l.get(id).unwrap();
            assert_eq!(item.holder, Holder::Own);
            assert!(l.is_local(item));
        }

        // ToCursor, GroundToCursor, and RemoveFromContainer -> OnCursor (with page None or personal grids).
        for (id, action, page) in [
            (202, ItemAction::ToCursor, None),
            (203, ItemAction::GroundToCursor, None),
            (204, ItemAction::RemoveFromContainer, None),
            (205, ItemAction::RemoveFromContainer, Some(InvPage::Inventory)),
            (206, ItemAction::RemoveFromContainer, Some(InvPage::Cube)),
            (207, ItemAction::RemoveFromContainer, Some(InvPage::Stash)),
        ] {
            l.apply(&world(action, id, bits(flags, ItemMode::OnCursor, stored(0, 0, page), potion.clone())));
            let item = l.get(id).unwrap();
            assert_eq!((item.holder, item.place), (Holder::Own, Place::Cursor), "{action:?} page={page:?}");
            assert!(l.is_local(item));
            l.clear_cursor();
        }

        // Equip / SwapBodyItem / IndirectlySwapBodyItem / WeaponSwitch with valid body_loc (1..=12),
        // plus Unequip / AutoUnequip / SwapBodyItem -> OnCursor.
        for (id, action, loc) in [
            (210, ItemAction::Equip, BodyLoc::Head),
            (211, ItemAction::SwapBodyItem, BodyLoc::Torso),
            (212, ItemAction::IndirectlySwapBodyItem, BodyLoc::RightArm),
            (213, ItemAction::WeaponSwitch, BodyLoc::SwitchRightArm),
        ] {
            l.apply(&world(action, id, bits(flags, ItemMode::Equip, equip(loc), cap.clone())));
            let item = l.get(id).unwrap();
            assert_eq!((item.holder, item.place), (Holder::Own, Place::Equipped(loc.raw())), "{action:?}");
            assert!(l.is_local(item));
        }
        for (id, action) in [
            (210, ItemAction::Unequip),
            (211, ItemAction::AutoUnequip),
            (212, ItemAction::SwapBodyItem),
            (213, ItemAction::IndirectlySwapBodyItem),
        ] {
            l.apply(&world(action, id, bits(flags, ItemMode::OnCursor, stored(0, 0, None), cap.clone())));
            let item = l.get(id).unwrap();
            assert_eq!((item.holder, item.place), (Holder::Own, Place::Cursor), "{action:?} -> cursor");
            assert!(l.is_local(item));
            l.clear_cursor();
        }

        // UpdateStats / AddQuantity preserve ownership for an existing local item, never for vendor/unknown items.
        l.apply(&world(ItemAction::PutInContainer, 220, bits(flags, ItemMode::Stored, stored(2, 1, Some(InvPage::Inventory)), potion.clone())));
        l.apply(&world(ItemAction::UpdateStats, 220, bits(flags, ItemMode::Stored, stored(2, 1, Some(InvPage::Inventory)), potion.clone())));
        l.apply(&world(ItemAction::AddQuantity, 220, bits(flags, ItemMode::Stored, stored(2, 1, Some(InvPage::Inventory)), potion.clone())));
        assert_eq!((l.get(220).unwrap().holder, l.get(220).unwrap().place), (Holder::Own, Place::Bag { x: 2, y: 1 }));

        l.apply(&world(ItemAction::AddToShop, 221, bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), potion.clone())));
        l.apply(&world(ItemAction::UpdateStats, 221, bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), potion.clone())));
        assert_eq!((l.get(221).unwrap().holder, l.get(221).unwrap().place), (Holder::Vendor, Place::Shop { x: 0, y: 0 }));
        l.apply(&world(ItemAction::UpdateStats, 222, bits(flags, ItemMode::Stored, stored(0, 0, Some(InvPage::Inventory)), potion.clone())));
        assert_eq!((l.get(222).unwrap().holder, l.get(222).unwrap().place), (Holder::Vendor, Place::Shop { x: 0, y: 0 }));

        // Negative guards: invalid body_loc, wrong cursor page, wrong belt page, and shop actions stay non-local.
        l.apply(&world(ItemAction::Equip, 230, bits(flags, ItemMode::Equip, equip(BodyLoc::None), cap.clone())));
        l.apply(&world(ItemAction::Equip, 231, bits(flags, ItemMode::Equip, equip(BodyLoc::Other(13)), cap.clone())));
        l.apply(&world(ItemAction::RemoveFromContainer, 232, bits(flags, ItemMode::OnCursor, stored(0, 0, Some(InvPage::TradeOffer)), potion.clone())));
        l.apply(&world(ItemAction::PutInBelt, 233, bits(flags, ItemMode::InBelt, stored(0, 0, Some(InvPage::Inventory)), potion.clone())));
        l.apply(&world(ItemAction::SwapInBelt, 234, bits(flags, ItemMode::OnCursor, stored(0, 0, Some(InvPage::Cube)), potion.clone())));
        for id in [230, 231, 232, 233, 234] {
            let item = l.get(id).unwrap();
            assert_eq!(item.holder, Holder::Vendor, "item {id} must not be claimed as Holder::Own");
            assert!(!l.is_local(item), "item {id} must stay non-local");
        }
    }
}
