//! Merchant requests and 0x2A replies for the open store. The desk checks confirmed state and tracks
//! pending requests. Item packets and HUD updates determine the actual inventory and gold balances.
//!
//! # Eligibility
//!
//! Each request must name the open store's NPC (server refusal 9 otherwise). Only one request may
//! wait per store opening. A reopened store can send while an earlier opening still awaits a reply.
//!
//! - A buy requires a live vendor item at its confirmed stock location on the clicked tab, an empty
//!   cursor (refusal 7 otherwise) and a known price. The request uses the installed-table price from
//!   `presentation::vendor_prices`. The server computes the charge independently. If both gold
//!   balances are known, carried and stash gold together must cover the price.
//! - Ctrl + left click sells an owned bag item at its confirmed location outside Gamble.
//!   Dropping the confirmed cursor item on either store panel sells it immediately with 0x33 mode 4.
//!   This works after a bag (0x19), belt (0x24) or equipment (0x1C) pickup. A sale clears the cursor
//!   with 0x42. Gamble skips the resale copy. Local quest-item guards cover known codes only.
//!   The server can refuse any unsellable item with code 9.
//! - Repair All requires a Trade/Repair store. The server computes the cost.
//! - The Repair button arms the UI cursor for one item. Only the item click requests a repair.
//!   The D2R confirmation dialog remains unverified. Gamble refresh is also unresolved.
//!
//! ## Single-item repair
//!
//! A smith can repair an owned bag or equipped item at its confirmed location. It must be identified,
//! non-ethereal and free of `item_indesctructible` (152) in the base and runeword lists. Any of
//! these conditions qualifies it for a request.
//!
//! - Current durability is below the nonzero maximum in the item packet.
//! - A stackable item with a repairable throwing type has fewer than its classic base maximum.
//! - A base or runeword `item_charged_skill` (204) has spent charges, even at full durability or
//!   without durability. Blizzard's classic manual describes smiths refilling charges. The recharge
//!   update is 0x3E stat 204. D2R parity for the selected 0x35 exchange remains unverified.
//!
//! The request carries current durability or zero if absent. The server checks its sign and computes
//! the cost. With insufficient gold it can spend all carried gold on a partial repair. Stat increases
//! to maximum durability remain unresolved here. Extra stack capacity can raise the displayed
//! ceiling, but the selected refill check uses the base maximum. Only item updates change quantity.
//!
//! # Click gates
//!
//! - Quick buys, including Gamble, ignore right clicks within 500 ms of the last written transaction.
//!   A buy confirmed through the dialog bypasses this gate.
//! - Repair All ignores repeats within 2,000 ms of the last written Repair All. Its request has no
//!   item, uses mode 0 and carries the `0x80000000` marker.
//! - Gamble buys use transaction type 2 and the item's own mode (stored, 0). As for other purchases,
//!   Shift sets the multibuy bit only for an items-table `multibuy` row.
//!
//! Both gates return [`TradeRefused::ClickGate`] silently.
//!
//! # Lifecycle
//!
//! A successful write records the store opening and starts the waiting notice (`TransactionResults1`).
//! Item clicks are blocked while waiting. The normal deadline is [`TRADE_TIMEOUT_MS`] and fast
//! confirmation uses [`VENDOR_CONFIRM_TIMEOUT_MS`]. A timeout ends the request locally.
//! Whether the original client exits the game on timeout is unverified.
//!
//! Replies settle in send order. A sold result names the item by GUID, so skipped older requests end
//! as `Unanswered`. Some refusals produce no reply. A late reply cannot show a notice in another
//! opening. Success codes 0 through 6 show no text. For refusals, `transaction::message_key` selects
//! the installed message for codes 7 through 16 or falls back to `TransactionResults9`. A refusal
//! stays until dismissed, superseded by a new request or closed with the store. An act load drops
//! pending feedback.

use std::collections::{BTreeSet, VecDeque};

use d2r_assets::item_catalog::{ITEMTYPES, ItemEntry};
use d2r_ui::vendor_panel::transaction::{message_key, PENDING_MESSAGE};
use d2_gs::d2gs_messages::ClientMessage;
use d2_gs::merchant::{MerchantStock, StoreMode};
use d2_items::item_stats::StatListKind;
use d2_gs::merchant_trade::{TradeCommand, TradeOutcome, TradeResult, ITEM_MODE_CURSOR, ITEM_MODE_EQUIPPED, ITEM_MODE_STORED, REPAIR_ALL, RESULT_BOUGHT, RESULT_REPAIRED, RESULT_SOLD};

use crate::live_items::{Holder, InstanceTail, LiveItem, LiveItems, OwnStats, Place};
use crate::presentation::Location;

/// Waiting deadline when fast confirmation is disabled.
pub const TRADE_TIMEOUT_MS: u64 = 60_000;
/// Tighter waiting timeout (4 s) when `D2R_VENDOR_FAST_CONFIRM` is on
/// (default ON), so a silent server refusal never locks the shop modal for 60 seconds.
pub const VENDOR_CONFIRM_TIMEOUT_MS: u64 = 4_000;
/// Tighter multibuy quiet tail (150 ms) for responsive Shift+RightClick restocking.
pub const MULTIBUY_FAST_QUIET_MS: u64 = 150;
/// `D2R_VENDOR_FAST_CONFIRM=0` restores the 60 s waiting deadline, 500 ms multibuy tail, and permanent
/// `other_service_may_reply` fence.
pub fn vendor_fast_confirm_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_VENDOR_FAST_CONFIRM").map_or(true, |v| v.trim() != "0"))
}

/// Vendor Buy/Sell edge-case guards (unsellable quest items, Shift+RMB full Tome/Belt,
/// insufficient-gold refusal notice; `D2R_VENDOR_QOL=0` disables).
pub fn vendor_qol_on() -> bool {
    std::env::var("D2R_VENDOR_QOL").map_or(true, |v| v.trim() != "0")
}

/// Classic D2/D2R quest items that cannot be sold to merchants (`misc.txt`/`weapons.txt`
/// `quest > 0` unsellable codes).
pub fn is_unsellable_quest_item_code(code: &str) -> bool {
    matches!(
        code.trim().to_ascii_lowercase().as_str(),
        "leg" | "hdm" | "bks" | "bkd" | "box" | "tr1" | "msf" | "vip" | "hst" | "j34" | "g34" | "xyz" | "g33" | "bbb"
            | "qey" | "qhr" | "qbr" | "qf1" | "qf2" | "mss" | "hfh" | "ice" | "tr2"
    )
}

/// Minimum cooldown (ms) between consecutive Gamble Refresh requests (`0x30 -> 0x13 -> 0x27 -> 0x2F -> 0x38`).
pub const GAMBLE_REFRESH_COOLDOWN_MS: u64 = 1_000;
/// Maximum scroll charges held by a Tome of Town Portal (`tbk`) or Tome of Identify (`ibk`).
pub const TOME_MAX_SCROLLS: u16 = 20;

fn is_belt_potion_code(code: &str) -> bool {
    matches!(
        code.trim().to_ascii_lowercase().as_str(),
        "hp1" | "hp2" | "hp3" | "hp4" | "hp5" | "mp1" | "mp2" | "mp3" | "mp4" | "mp5" | "vps" | "yps" | "wms"
    )
}

/// Belt slot capacity (`4`, `8`, `12`, or `16`) for an equipped belt item code (`None` = no belt equipped -> 4 slots).
pub fn belt_capacity_for_code(equipped: Option<&str>) -> Option<u8> {
    match equipped {
        None => Some(4),
        Some(c) if c.eq_ignore_ascii_case("lbl") || c.eq_ignore_ascii_case("vbl") => Some(8),
        Some(c) if c.eq_ignore_ascii_case("mbl") || c.eq_ignore_ascii_case("tbl") => Some(12),
        Some(c)
            if matches!(
                c.trim().to_ascii_lowercase().as_str(),
                "hbl" | "zlb" | "zvb" | "zmb" | "ztb" | "zhb" | "ulc" | "uvc" | "umc" | "utc" | "uhc"
            ) =>
        {
            Some(16)
        }
        Some(_) => None,
    }
}

/// Potion column family for `Shift+Right-Click` fill-belt column matching.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PotionFamily {
    Healing,
    Mana,
    Rejuvenation,
    Stamina,
    Antidote,
    Thawing,
}

pub fn potion_family(code: &str) -> Option<PotionFamily> {
    match code.trim().to_ascii_lowercase().as_str() {
        "hp1" | "hp2" | "hp3" | "hp4" | "hp5" => Some(PotionFamily::Healing),
        "mp1" | "mp2" | "mp3" | "mp4" | "mp5" => Some(PotionFamily::Mana),
        "rvs" | "rvl" => Some(PotionFamily::Rejuvenation),
        "vps" => Some(PotionFamily::Stamina),
        "yps" => Some(PotionFamily::Antidote),
        "wms" => Some(PotionFamily::Thawing),
        _ => None,
    }
}

/// Number of scrolls needed to fill all local bag tomes of `tome_code` (`"tbk"` / `"ibk"`).
/// Returns `None` when the player carries no matching tome in Inventory Bag or a tome's quantity is not decoded.
pub fn tome_fill_needed(items: &LiveItems, tome_code: &str) -> Option<u32> {
    let mut found = false;
    let mut needed = 0u32;
    for item in items.items() {
        if !items.is_local(item) || !matches!(item.place, Place::Bag { .. }) {
            continue;
        }
        if item.code.as_ref().is_some_and(|c| c.as_str().eq_ignore_ascii_case(tome_code)) {
            found = true;
            let qty = match &item.tail {
                InstanceTail::Decoded { tail, .. } => tail.quantity.value()?,
                _ => return None,
            };
            needed = needed.saturating_add(u32::from(TOME_MAX_SCROLLS.saturating_sub(qty)));
        }
    }
    found.then_some(needed)
}

/// Number of belt slots that can accept a `Shift+Right-Click` multibuy of `potion_code`:
/// counts empty slots in columns whose row-0 slot is either empty or holds a potion of the same [`PotionFamily`].
/// Returns `None` when the belt capacity cannot be determined or `potion_code` is not a belt potion.
pub fn belt_fill_needed(items: &LiveItems, potion_code: &str) -> Option<u32> {
    let want = potion_family(potion_code)?;
    let equipped = items
        .items()
        .filter(|i| i.place == Place::Equipped(8) && items.is_local(i))
        .min_by_key(|i| i.id)
        .and_then(|i| i.code.as_ref())
        .map(|c| c.as_str());
    let capacity = belt_capacity_for_code(equipped)?;
    let rows = usize::from(capacity / 4);
    let mut occupied = [false; 16];
    let mut col_family: [Option<PotionFamily>; 4] = [None; 4];
    for (slot, item) in items.belt() {
        let idx = usize::from(slot);
        if idx < usize::from(capacity) {
            occupied[idx] = true;
            if idx < 4 {
                col_family[idx] = item.code.as_ref().and_then(|c| potion_family(c.as_str()));
            }
        }
    }
    let mut needed = 0u32;
    for col in 0..4usize {
        let accepts = match col_family[col] {
            None => !occupied[col],
            Some(family) => family == want,
        };
        if !accepts {
            continue;
        }
        for row in 0..rows {
            if !occupied[row * 4 + col] {
                needed += 1;
            }
        }
    }
    Some(needed)
}

/// Maximum number of units affordable with carried + stash gold (`unit_price == 0` yields 0).
pub fn affordable_count(gold: u32, bank: u32, unit_price: u32) -> u32 {
    if unit_price == 0 {
        return 0;
    }
    let total = u64::from(gold) + u64::from(bank);
    u32::try_from(total / u64::from(unit_price)).unwrap_or(u32::MAX)
}

/// Planned `Shift+Right-Click` multibuy quantity for scrolls (`tsc`/`isc`) or belt potions, clamped by gold.
pub fn multibuy_fill_count(items: &LiveItems, item_code: &str, unit_price: u32, gold: u32, bank: u32) -> Option<u32> {
    let needed = if item_code.eq_ignore_ascii_case("tsc") {
        tome_fill_needed(items, "tbk")?
    } else if item_code.eq_ignore_ascii_case("isc") {
        tome_fill_needed(items, "ibk")?
    } else {
        belt_fill_needed(items, item_code)?
    };
    Some(needed.min(affordable_count(gold, bank, unit_price)))
}
/// itemstatcost.txt `item_indesctructible`.
const STAT_INDESTRUCTIBLE: u16 = 152;

/// The current store open (`MerchantStock::opens`) while a store is open.
pub fn store_open(stock: &MerchantStock) -> Option<u32> {
    stock.is_open().then(|| stock.opens())
}

/// Qualifies a queued presenter action by the store open it was drawn from.
pub fn require_store_open(stock: &MerchantStock, opened: u32) -> Result<(), TradeRefused> {
    if store_open(stock) == Some(opened) { Ok(()) } else { Err(TradeRefused::StaleStoreOpen) }
}

/// Why a request was not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradeRefused {
    /// The request came from a store open that has ended.
    StaleStoreOpen,
    /// No store of this NPC is open (`open`: the open store's NPC).
    StoreClosed { open: Option<u32> },
    /// A request of this store open is waiting.
    Pending(TradeCommand),
    /// Not a confirmed live stock item.
    NotInStock,
    /// The stock item is on another page than the clicked tab (an old snapshot).
    OtherTab { page: u8 },
    CursorBusy,
    /// No confirmed price: buy writes the client's price, which is never guessed.
    PriceUnknown,
    NotEnoughGold { price: u32, gold: u32 },
    /// Not the character's own item at that panel location (unknown, someone else's, or moved).
    NotOwnAt,
    /// Only bag items are sold here.
    NotInBag,
    GambleStore,
    /// The item is not the character's confirmed server cursor item.
    NotOnCursor,
    NotSmith,
    /// The item is unidentified, ethereal or indestructible.
    NotRepairable,
    /// A click inside the classic 500 ms quick-buy or 2,000 ms Repair All gate (module note); no notice.
    ClickGate,
    /// Unsellable quest item (Horadric Cube, Staff, Soulstone, etc.) guarded locally.
    UnsellableQuestItem,
    /// Shift+RMB buy-to-fill Tome or Belt when the target Tome/Belt is already full.
    MultibuyAlreadyFull,
    Unresolved(&'static str),
}

/// How a buy was clicked (module note, click gates).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BuyClick {
    /// a right click (sent at once); false: confirmed in the verify dialog
    pub quick: bool,
    /// the click time (ms, the desk's clock)
    pub now: u64,
}

/// A finished request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TradeCompletion {
    pub command: TradeCommand,
    /// the store open it was sent in
    pub opened: u32,
    /// false: its store open had ended when it finished (a stale reply; no notice)
    pub current: bool,
    pub end: TradeEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradeEnd {
    /// The server's feedback; `result` carries raw fields whose meaning depends on the sender.
    Answered { outcome: TradeOutcome, result: TradeResult },
    /// A later answer named a newer request (module note).
    Unanswered,
    TimedOut,
}

/// The transaction notice of the current store open, for the presenter (presentation-client contract).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TradeNotice {
    /// The pending notice uses `transaction::PENDING_MESSAGE` and has no dismissal button.
    /// `VendorPanel::set_pending` receives the traded item or None for Repair All.
    Waiting { item: Option<u32> },
    /// The server refused this store open's request. `text`: the installed string key (`transaction::message_key`),
    /// shown in a box with one button. A `serial` change is a new refusal.
    Refused { code: u8, text: &'static str, serial: u32 },
    /// The current stock was confirmed, but no confirmed price was available for the request.
    PriceUnavailable { serial: u32 },
}

impl TradeNotice {
    /// The installed `ui` string key of the box text.
    pub fn text(&self) -> &'static str {
        match self {
            Self::Waiting { .. } => PENDING_MESSAGE,
            Self::Refused { text, .. } => text,
            Self::PriceUnavailable { .. } => "@TransactionResults9",
        }
    }

    /// The serial for the dismissable notice. Waiting has no dismissal.
    pub fn refusal_serial(self) -> Option<u32> {
        match self {
            Self::Refused { serial, .. } | Self::PriceUnavailable { serial } => Some(serial),
            Self::Waiting { .. } => None,
        }
    }
}

/// The facts a check reads, all from their owners.
pub struct TradeFacts<'a> {
    pub stock: &'a MerchantStock,
    pub items: &'a LiveItems,
    /// STAT_GOLD (14) and STAT_GOLDBANK (15), when known
    pub gold: Option<u32>,
    pub bank: Option<u32>,
}

/// How long to wait after the last result of a multibuy. Each item gets a separate reply
/// and the server sends no end marker.
pub const MULTIBUY_QUIET_MS: u64 = 500;

#[derive(Clone, Copy, Debug)]
struct MultibuyTail {
    command: TradeCommand,
    /// None until the next tick after the last absorbed result.
    until: Option<u64>,
}

#[derive(Clone, Copy, Debug)]
struct Waiting {
    command: TradeCommand,
    opened: u32,
    deadline: u64,
}

/// Only these original success shapes distinguish merchant work from other NPC services.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum MerchantReceipt {
    Buy,
    Sell(u32),
    Repair,
}

impl MerchantReceipt {
    fn for_command(command: TradeCommand) -> Self {
        match command {
            TradeCommand::Buy { .. } => Self::Buy,
            TradeCommand::Sell { item, .. } => Self::Sell(item),
            TradeCommand::Repair { .. } | TradeCommand::RepairAll { .. } => Self::Repair,
        }
    }

    fn from_success(result: &TradeResult) -> Option<Self> {
        match (result.transaction_type, result.result) {
            (4 | 5, RESULT_BOUGHT) => Some(Self::Buy),
            (3, RESULT_SOLD) => Some(Self::Sell(result.unit_guid)),
            (1, RESULT_REPAIRED) => Some(Self::Repair),
            _ => None,
        }
    }
}

/// The desk (module note).
#[derive(Debug, Default)]
pub struct TradeDesk {
    queue: VecDeque<Waiting>,
    /// A settled multibuy whose further per-item 0x2A results may still arrive.
    multibuy_tail: Option<MultibuyTail>,
    /// Retired requests with no provable reply. Keep the shape across opens and act changes.
    unanswered: BTreeSet<MerchantReceipt>,
    other_service_may_reply: bool,
    /// The store open and its shown refusal.
    refusal: Option<(u32, TradeNotice)>,
    serial: u32,
    /// When the last transaction, Repair All, and Gamble Refresh were written (module note, click gates).
    last_sent: Option<u64>,
    last_repair_all: Option<u64>,
    last_gamble_refresh: Option<u64>,
}

impl TradeDesk {
    pub fn new() -> Self {
        Self::default()
    }

    fn common(&self, npc: u32, facts: &TradeFacts<'_>) -> Result<StoreMode, TradeRefused> {
        let open = facts.stock.npc();
        if open != Some(npc) {
            return Err(TradeRefused::StoreClosed { open });
        }
        if let Some(w) = self.queue.iter().find(|w| Some(w.opened) == store_open(facts.stock)) {
            return Err(TradeRefused::Pending(w.command));
        }
        if let Some(tail) = self.multibuy_tail {
            return Err(TradeRefused::Pending(tail.command));
        }
        facts.stock.mode().ok_or(TradeRefused::StoreClosed { open })
    }

    /// A buy of store `item` on `tab` at `price` (None: unknown, refused).
    pub fn buy(&self, npc: u32, item: u32, tab: u8, price: Option<u32>, facts: &TradeFacts<'_>) -> Result<TradeCommand, TradeRefused> {
        self.buy_form(npc, item, tab, price, false, facts)
    }

    /// Shift requests a multibuy only when the installed item row enables `multibuy`.
    /// An unknown cell keeps the ordinary buy form.
    pub fn buy_form(&self, npc: u32, item: u32, tab: u8, price: Option<u32>, shift: bool, facts: &TradeFacts<'_>) -> Result<TradeCommand, TradeRefused> {
        let mode = self.common(npc, facts)?;
        let entry = facts.stock.get(item).ok_or(TradeRefused::NotInStock)?;
        if entry.page != tab {
            return Err(TradeRefused::OtherTab { page: entry.page });
        }
        let live = facts.items.get(item).ok_or(TradeRefused::NotInStock)?;
        if live.holder != Holder::Vendor || live.place != (Place::Shop { x: entry.x, y: entry.y }) {
            return Err(TradeRefused::NotInStock);
        }
        if facts.items.cursor().is_some() {
            return Err(TradeRefused::CursorBusy);
        }
        let cost = price.ok_or(TradeRefused::PriceUnknown)?;
        if let (Some(gold), Some(bank)) = (facts.gold, facts.bank)
            && u64::from(gold) + u64::from(bank) < u64::from(cost)
        {
            return Err(TradeRefused::NotEnoughGold { price: cost, gold: gold.saturating_add(bank) });
        }
        let gamble = mode == StoreMode::Gamble;
        // A gamble buy is the ordinary buy path (module note, click gates)
        let multibuy = shift && facts.items.entry(live).and_then(|entry| entry.multibuy) == Some(true);
        if multibuy && vendor_qol_on()
            && let Some(code) = live.code.as_ref().map(|c| c.as_str())
        {
            let already_full = if code.eq_ignore_ascii_case("tsc") {
                facts.items.all_own_bag_tomes_full("tbk")
            } else if code.eq_ignore_ascii_case("isc") {
                facts.items.all_own_bag_tomes_full("ibk")
            } else if is_belt_potion_code(code) {
                facts.items.belt_slots_full()
            } else {
                false
            };
            if already_full {
                return Err(TradeRefused::MultibuyAlreadyFull);
            }
        }
        Ok(TradeCommand::Buy { npc, item, gamble, item_mode: ITEM_MODE_STORED, cost, multibuy })
    }

    /// A buy from the open the presenter actually showed. A missing price after the stock checks
    /// is a local refusal, so it does not start a pending transaction or produce a server result.
    pub fn request_buy(
        &mut self,
        npc: u32,
        opened: u32,
        item: u32,
        tab: u8,
        price: Option<u32>,
        shift: bool,
        facts: &TradeFacts<'_>,
    ) -> Result<TradeCommand, TradeRefused> {
        require_store_open(facts.stock, opened)?;
        let request = self.buy_form(npc, item, tab, price, shift, facts);
        if self.notice(Some(opened)).is_none() {
            match request {
                Err(TradeRefused::PriceUnknown) => {
                    self.serial = self.serial.wrapping_add(1);
                    self.refusal = Some((opened, TradeNotice::PriceUnavailable { serial: self.serial }));
                }
                Err(TradeRefused::NotEnoughGold { .. }) if vendor_qol_on() => {
                    self.serial = self.serial.wrapping_add(1);
                    self.refusal = Some((opened, TradeNotice::Refused { code: 12, text: "@TransactionResults10", serial: self.serial }));
                }
                Err(TradeRefused::MultibuyAlreadyFull) if vendor_qol_on() => {
                    self.serial = self.serial.wrapping_add(1);
                    self.refusal = Some((opened, TradeNotice::Refused { code: 10, text: "@TransactionResults4", serial: self.serial }));
                }
                _ => {}
            }
        }
        request
    }

    /// [`Self::request_buy`] behind the classic click gates (module note). A gated click is refused
    /// silently before any other check.
    #[allow(clippy::too_many_arguments)]
    pub fn request_buy_clicked(
        &mut self,
        npc: u32,
        opened: u32,
        item: u32,
        tab: u8,
        price: Option<u32>,
        shift: bool,
        click: BuyClick,
        facts: &TradeFacts<'_>,
    ) -> Result<TradeCommand, TradeRefused> {
        let within = |last: Option<u64>, ms: u64| last.is_some_and(|t| click.now.saturating_sub(t) < ms);
        if click.quick && within(self.last_sent, 500) {
            return Err(TradeRefused::ClickGate);
        }
        self.request_buy(npc, opened, item, tab, price, shift, facts)
    }

    /// [`Self::repair_all`] behind the classic 2,000 ms Repair All tick (module note,
    /// click gates). A gated click is refused silently before any other check.
    pub fn request_repair_all_clicked(&self, npc: u32, now: u64, facts: &TradeFacts<'_>) -> Result<TradeCommand, TradeRefused> {
        if self.last_repair_all.is_some_and(|t| now.saturating_sub(t) < 2_000) {
            return Err(TradeRefused::ClickGate);
        }
        self.repair_all(npc, facts)
    }

    /// Sell the character's `item` at `from`. Send zero for the price because the server computes it.
    pub fn sell(&self, npc: u32, item: u32, from: Location, facts: &TradeFacts<'_>) -> Result<TradeCommand, TradeRefused> {
        if self.common(npc, facts)? == StoreMode::Gamble {
            return Err(TradeRefused::GambleStore);
        }
        let live = facts.items.get(item).ok_or(TradeRefused::NotOwnAt)?;
        let at = facts.items.panel_location(live).ok_or(TradeRefused::NotOwnAt)?;
        if at != from {
            return Err(TradeRefused::NotOwnAt);
        }
        if !matches!(at, Location::Bag { .. }) {
            return Err(TradeRefused::NotInBag);
        }
        if vendor_qol_on()
            && live.code.as_ref().is_some_and(|c| is_unsellable_quest_item_code(c.as_str()))
        {
            return Err(TradeRefused::UnsellableQuestItem);
        }
        Ok(TradeCommand::Sell { npc, item, item_mode: ITEM_MODE_STORED, shown_value: None })
    }

    /// Sell with local refusal feedback for unsellable quest items (Horadric Cube, Staff,
    /// Soulstone, etc.) so Ctrl+LMB refuses cleanly without ground-drop or cursor loss.
    pub fn request_sell(
        &mut self,
        npc: u32,
        opened: u32,
        item: u32,
        from: Location,
        facts: &TradeFacts<'_>,
    ) -> Result<TradeCommand, TradeRefused> {
        require_store_open(facts.stock, opened)?;
        let request = self.sell(npc, item, from, facts);
        if request == Err(TradeRefused::UnsellableQuestItem) && self.notice(Some(opened)).is_none() {
            self.serial = self.serial.wrapping_add(1);
            self.refusal = Some((opened, TradeNotice::Refused { code: 9, text: "@TransactionResults9", serial: self.serial }));
        }
        request
    }

    /// A sale of the character's cursor `item`, dropped on the store or gamble panel
    /// (module note, cursor sale). Mode 4 (cursor), no price (the server computes it).
    pub fn sell_cursor(&self, npc: u32, item: u32, facts: &TradeFacts<'_>) -> Result<TradeCommand, TradeRefused> {
        self.common(npc, facts)?;
        let live = facts.items.cursor().filter(|live| live.id == item).ok_or(TradeRefused::NotOnCursor)?;
        if vendor_qol_on()
            && live.code.as_ref().is_some_and(|c| is_unsellable_quest_item_code(c.as_str()))
        {
            return Err(TradeRefused::UnsellableQuestItem);
        }
        Ok(TradeCommand::Sell { npc, item, item_mode: ITEM_MODE_CURSOR, shown_value: None })
    }

    /// [`Self::sell_cursor`] from the store open the presenter showed, with the same local
    /// quest-item refusal notice as [`Self::request_sell`].
    pub fn request_sell_cursor(
        &mut self,
        npc: u32,
        opened: u32,
        item: u32,
        facts: &TradeFacts<'_>,
    ) -> Result<TradeCommand, TradeRefused> {
        require_store_open(facts.stock, opened)?;
        let request = self.sell_cursor(npc, item, facts);
        if request == Err(TradeRefused::UnsellableQuestItem) && self.notice(Some(opened)).is_none() {
            self.serial = self.serial.wrapping_add(1);
            self.refusal = Some((opened, TradeNotice::Refused { code: 9, text: "@TransactionResults9", serial: self.serial }));
        }
        request
    }

    /// Repair All at a smith.
    pub fn repair_all(&self, npc: u32, facts: &TradeFacts<'_>) -> Result<TradeCommand, TradeRefused> {
        self.common(npc, facts)?;
        if !facts.stock.repair() {
            return Err(TradeRefused::NotSmith);
        }
        Ok(TradeCommand::RepairAll { npc })
    }

    /// The Repair button arms the cursor. Clicking an item calls [`Self::repair`].
    pub fn repair_item(&self) -> Result<TradeCommand, TradeRefused> {
        Err(TradeRefused::Unresolved("the Repair button enters the repair cursor; the item click asks for the repair"))
    }

    /// A single-item repair of the character's `item` at panel location `from` (module note).
    pub fn repair(&self, npc: u32, item: u32, from: Location, facts: &TradeFacts<'_>) -> Result<TradeCommand, TradeRefused> {
        self.common(npc, facts)?;
        if !facts.stock.repair() {
            return Err(TradeRefused::NotSmith);
        }
        let live = facts.items.get(item).ok_or(TradeRefused::NotOwnAt)?;
        let at = facts.items.panel_location(live).ok_or(TradeRefused::NotOwnAt)?;
        if at != from {
            return Err(TradeRefused::NotOwnAt);
        }
        let item_mode = match at {
            Location::Bag { .. } => ITEM_MODE_STORED,
            Location::Equipment(_) => ITEM_MODE_EQUIPPED,
        };
        let durability = repair_durability(live, facts.items)?;
        Ok(TradeCommand::Repair { npc, item, item_mode, durability })
    }

    /// The Gamble refresh request is unresolved on the single-packet `0x32/0x33/0x35` path (1.14d uses
    /// `0x30 -> 0x13 -> 0x27 -> 0x2F -> 0x38` reopen).
    pub fn refresh(&self) -> Result<TradeCommand, TradeRefused> {
        Err(TradeRefused::Unresolved("gamble refresh: no request source"))
    }

    /// Validates whether a 1.14d Gamble Refresh (`0x30 -> 0x13 -> 0x27 -> 0x2F -> 0x38`) may start now:
    /// requires an open Gamble store for `npc`, no pending trade or multibuy tail, empty cursor, and cooldown elapsed.
    pub fn can_refresh_gamble(&self, npc: u32, now_ms: u64, facts: &TradeFacts<'_>) -> Result<(), TradeRefused> {
        if self.last_gamble_refresh.is_some_and(|t| now_ms.saturating_sub(t) < GAMBLE_REFRESH_COOLDOWN_MS) {
            return Err(TradeRefused::ClickGate);
        }
        let mode = self.common(npc, facts)?;
        if mode != StoreMode::Gamble {
            return Err(TradeRefused::GambleStore);
        }
        if facts.items.cursor().is_some() {
            return Err(TradeRefused::CursorBusy);
        }
        Ok(())
    }

    /// Records a started Gamble Refresh at `now_ms` so rapid double-clicks respect [`GAMBLE_REFRESH_COOLDOWN_MS`].
    pub fn note_gamble_refresh(&mut self, now_ms: u64) {
        self.last_gamble_refresh = Some(now_ms);
    }

    /// Clears the Gamble Refresh cooldown (e.g. after a fresh Gamble store open completes).
    pub fn clear_gamble_refresh(&mut self) {
        self.last_gamble_refresh = None;
    }

    /// The request was written in store open `opened` (call only after the send succeeded). A refusal notice of
    /// that store open ends: the user moved on.
    pub fn sent(&mut self, command: TradeCommand, opened: u32, now_ms: u64) {
        self.sent_with(command, opened, now_ms, false);
    }

    /// Like [`Self::sent`], with fast-confirm mode capping the waiting box
    /// deadline at [`VENDOR_CONFIRM_TIMEOUT_MS`] (4 s) and clearing any stale `other_service_may_reply` fence
    /// left over from an earlier Cain Identify / Hire / Resurrect NPC menu action so future vendor `0x2A` refusals
    /// settle immediately instead of freezing the shop modal for 60 seconds.
    pub fn sent_with(&mut self, command: TradeCommand, opened: u32, now_ms: u64, fast_confirm: bool) {
        if self.refusal.is_some_and(|(o, _)| o == opened) {
            self.refusal = None;
        }
        if fast_confirm {
            self.other_service_may_reply = false;
            if self.queue.is_empty() {
                self.unanswered.clear();
            }
        }
        let timeout = if fast_confirm { VENDOR_CONFIRM_TIMEOUT_MS } else { TRADE_TIMEOUT_MS };
        self.queue.push_back(Waiting { command, opened, deadline: now_ms.saturating_add(timeout) });
        self.last_sent = Some(now_ms);
        if matches!(command, TradeCommand::RepairAll { .. }) {
            self.last_repair_all = Some(now_ms);
        }
    }

    /// A written or partially written service can still answer after its menu is gone.
    /// There is no request identity in a generic 0x2A refusal to clear this fence.
    pub fn note_npc_service_write(&mut self, message: &ClientMessage) {
        if matches!(message, ClientMessage::Hire(_) | ClientMessage::CainIdentify(_) | ClientMessage::ResurrectMerc(_)) {
            self.other_service_may_reply = true;
        }
    }

    /// A failed local write has no verified receipt boundary. Keep its shape in the session fence.
    pub fn note_uncertain_merchant_write(&mut self, command: TradeCommand) {
        self.unanswered.insert(MerchantReceipt::for_command(command));
    }

    /// Qualify the ordinary world event once, before the existing feedback reducer.
    pub fn on_connected_result(&mut self, result: &TradeResult, current: Option<u32>) -> Vec<TradeCompletion> {
        if let Some(receipt) = MerchantReceipt::from_success(result) {
            let candidates = self.queue.iter().filter(|w| MerchantReceipt::for_command(w.command) == receipt);
            if self.unanswered.contains(&receipt) || candidates.take(2).count() != 1 {
                return Vec::new();
            }
            // Only a sold receipt names the requested item. Other successes follow the existing FIFO.
            if !matches!(receipt, MerchantReceipt::Sell(_))
                && self.pending().map(MerchantReceipt::for_command) != Some(receipt)
            {
                return Vec::new();
            }
        } else if result.transaction_type != 0
            || !matches!(result.result, 7..=16)
            || self.other_service_may_reply
            || !self.unanswered.is_empty()
            || self.queue.len() != 1
        {
            return Vec::new();
        }
        self.on_result(result, current)
    }

    /// A server 0x2A with the current store open (`store_open`). Returns the finished requests in send order: older
    /// ones a sold result skipped, then the one it answers. Empty: unsolicited.
    pub fn on_result(&mut self, result: &TradeResult, current: Option<u32>) -> Vec<TradeCompletion> {
        let mut done = Vec::new();
        // The further items of a settled multibuy (one 0x2A per item).
        if let Some(tail) = self.multibuy_tail.as_mut()
            && self.queue.is_empty()
            && result.result == RESULT_BOUGHT
        {
            tail.until = None;
            return done;
        }
        // A sold result names its item. Ignore unmatched results and leave other requests waiting.
        let skip = if result.result == RESULT_SOLD {
            let Some(position) = self.queue.iter().position(
                |w| matches!(w.command, TradeCommand::Sell { item, .. } if item == result.unit_guid),
            ) else {
                return done;
            };
            position
        } else {
            0
        };
        for w in self.queue.drain(..skip) {
            self.unanswered.insert(MerchantReceipt::for_command(w.command));
            done.push(TradeCompletion { command: w.command, opened: w.opened, current: current == Some(w.opened), end: TradeEnd::Unanswered });
        }
        let Some(w) = self.queue.pop_front() else { return done };
        let outcome = w.command.kind().settle(result.result);
        if matches!((w.command, outcome), (TradeCommand::Buy { multibuy: true, .. }, TradeOutcome::Bought)) {
            self.multibuy_tail = Some(MultibuyTail { command: w.command, until: None });
        }
        let current_open = current == Some(w.opened);
        if let TradeOutcome::Refused(code) = outcome
            && current_open
            && let Some(text) = message_key(code)
        {
            self.serial = self.serial.wrapping_add(1);
            self.refusal = Some((w.opened, TradeNotice::Refused { code, text, serial: self.serial }));
        }
        done.push(TradeCompletion { command: w.command, opened: w.opened, current: current_open, end: TradeEnd::Answered { outcome, result: *result } });
        done
    }

    /// Ends the requests whose deadline passed (send order), with the current store open.
    pub fn tick(&mut self, now_ms: u64, current: Option<u32>) -> Vec<TradeCompletion> {
        self.tick_with(now_ms, current, false)
    }

    /// Like [`Self::tick`], using [`MULTIBUY_FAST_QUIET_MS`] (150 ms) when
    /// `fast_confirm` is enabled.
    pub fn tick_with(&mut self, now_ms: u64, current: Option<u32>, fast_confirm: bool) -> Vec<TradeCompletion> {
        let mut done = Vec::new();
        let quiet_ms = if fast_confirm { MULTIBUY_FAST_QUIET_MS } else { MULTIBUY_QUIET_MS };
        if let Some(tail) = self.multibuy_tail.as_mut() {
            match tail.until {
                None => tail.until = Some(now_ms.saturating_add(quiet_ms)),
                Some(until) if now_ms >= until => self.multibuy_tail = None,
                Some(_) => {}
            }
        }
        while let Some(w) = self.queue.front().copied().filter(|w| now_ms >= w.deadline) {
            self.queue.pop_front();
            self.note_uncertain_merchant_write(w.command);
            done.push(TradeCompletion { command: w.command, opened: w.opened, current: current == Some(w.opened), end: TradeEnd::TimedOut });
        }
        done
    }

    /// An act load drops feedback. The session fence still guards against late receipts.
    pub fn reset(&mut self) -> Vec<TradeCommand> {
        self.refusal = None;
        self.multibuy_tail = None;
        self.last_gamble_refresh = None;
        let dropped: Vec<_> = self.queue.drain(..).map(|w| w.command).collect();
        self.unanswered.extend(dropped.iter().copied().map(MerchantReceipt::for_command));
        dropped
    }

    /// The refusal box's button (or its dismissal) in store open `current`.
    pub fn dismiss(&mut self, current: Option<u32>) -> bool {
        let shown = self.refusal.is_some_and(|(o, _)| Some(o) == current);
        if shown {
            self.refusal = None;
        }
        shown
    }

    /// The notice of store open `current`; None while closed, idle, or for another store open's requests.
    pub fn notice(&self, current: Option<u32>) -> Option<TradeNotice> {
        let current = current?;
        if let Some((opened, notice)) = self.refusal
            && opened == current
        {
            return Some(notice);
        }
        self.queue.iter().find(|w| w.opened == current).map(|w| TradeNotice::Waiting { item: w.command.item() })
    }

    /// The oldest waiting request of any store open.
    pub fn pending(&self) -> Option<TradeCommand> {
        self.queue.front().map(|w| w.command)
    }

    /// The waiting item of store open `current` (for ui `VendorPanel::set_pending`).
    pub fn pending_item(&self, current: Option<u32>) -> Option<u32> {
        match self.notice(current) {
            Some(TradeNotice::Waiting { item }) => item,
            _ => None,
        }
    }
}

/// The catalog exposes the first type's Throwable flag but not Repair. Read that column
/// from the same installed itemtypes table, without inheriting flags from parent types.
fn repair_types(bytes: &[u8]) -> BTreeSet<String> {
    let table = d2r_game::skills::Tsv::parse(bytes);
    table.rows.iter()
        .filter(|row| table.get(row, "Repair") == "1")
        .map(|row| table.get(row, "Code"))
        .filter(|code| !code.is_empty())
        .map(str::to_owned)
        .collect()
}

fn refill_types() -> Option<&'static BTreeSet<String>> {
    static TYPES: std::sync::OnceLock<BTreeSet<String>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    Some(TYPES.get_or_init(|| files.read(ITEMTYPES).map(|bytes| repair_types(&bytes)).unwrap_or_default()))
}

/// Pre-warms the vendor refillable item-type set once game files are active.
pub(crate) fn prewarm() {
    let _ = refill_types();
}

fn needs_refill(entry: &ItemEntry, quantity: u16) -> bool {
    if entry.stackable != Some(true) || entry.services.throwable != Some(true)
        || !entry.max_stack.is_some_and(|max| u32::from(quantity) < max.min(511))
    {
        return false;
    }
    let Some(types) = refill_types() else { return false };
    types.contains(&entry.type_code)
}

/// Compute the single-item repair field after checking the available item facts.
fn repair_durability(live: &LiveItem, items: &LiveItems) -> Result<u32, TradeRefused> {
    use d2_items::items::{TailField, WireDurability};
    let flags = live.flags.ok_or(TradeRefused::Unresolved("repair: the item flags are not decoded"))?;
    if !flags.identified() || flags.ethereal() {
        return Err(TradeRefused::NotRepairable);
    }
    let InstanceTail::Decoded { tail, .. } = &live.tail else {
        return Err(TradeRefused::Unresolved("repair: the durability is not decoded"));
    };
    match live.own_stats() {
        OwnStats::Lists(stats) => {
            if let Some(list) = stats.lists.iter().find(|l| l.stats.iter().any(|s| s.id == STAT_INDESTRUCTIBLE && s.value > 0)) {
                return Err(if matches!(list.kind, StatListKind::Base | StatListKind::Runeword) {
                    TradeRefused::NotRepairable
                } else {
                    TradeRefused::Unresolved("repair: indestructible from a set bonus is not evaluated")
                });
            }
        }
        OwnStats::Nothing => {}
        OwnStats::NotSent | OwnStats::Unknown => return Err(TradeRefused::Unresolved("repair: the item's stat lists are not known")),
    }
    let refill = || items.entry(live).zip(tail.quantity.value()).is_some_and(|(row, n)| needs_refill(row, n));
    let current = match tail.durability {
        TailField::Value(d) if d.max > 0 => {
            let n = d.current.ok_or(TradeRefused::Unresolved("repair: the current durability is not decoded"))?;
            // Match the smith's quote without changing the current durability sent to the server.
            let max = items.percent_durability_max(live).unwrap_or(d.max);
            let needed = n < max || used_charge(live) || (n == d.max && refill());
            if !needed {
                return Err(TradeRefused::Unresolved("repair: no confirmed damage, spent charge or refillable stack deficit"));
            }
            n
        }
        _ if used_charge(live) => 0,
        TailField::Absent | TailField::Value(WireDurability { max: 0, current: None }) if refill() => 0,
        _ => return Err(TradeRefused::Unresolved("repair: no confirmed durability, spent charge or refillable stack deficit")),
    };
    let durability = u32::try_from(current)
        .ok()
        .filter(|v| v & REPAIR_ALL == 0)
        .ok_or(TradeRefused::Unresolved("repair: durability out of range"))?;
    Ok(durability)
}

/// itemstatcost.txt `item_charged_skill`: param = skill id << 6 | level, value = max << 8 | remaining.
const STAT_CHARGED_SKILL: u16 = 204;

/// Whether a base or runeword charged skill has fewer than its maximum charges.
fn used_charge(live: &LiveItem) -> bool {
    let OwnStats::Lists(stats) = live.own_stats() else { return false };
    stats.lists.iter().filter(|l| matches!(l.kind, StatListKind::Base | StatListKind::Runeword)).any(|l| {
        l.stats.iter().filter(|s| s.id == STAT_CHARGED_SKILL && s.val_shift == 0).any(|s| {
            u16::try_from(s.value).is_ok_and(|value| {
                let [remaining, maximum] = value.to_le_bytes();
                remaining < maximum
            })
        })
    })
}

#[cfg(test)]
mod tests {
    //! Item packets and 0x2A replies exercise the transaction checks with and without a catalog.
    mod selected_repair;

    use super::*;
    use d2_items::items::{BodyLoc, InvPage, ItemAction, ItemBase, ItemBits, ItemCode as WireCode, ItemFlags, ItemLocation, ItemMode, ItemPacket, ItemStop};

    const NPC: u32 = 0x40;

    fn packet(action: ItemAction, id: u32, mode: ItemMode, page: Option<InvPage>, x: u8, y: u8) -> ItemPacket {
        let mut flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM;
        if action == ItemAction::AddToShop {
            flags |= ItemFlags::IN_STORE;
        }
        ItemPacket {
            opcode: 0x9c,
            action,
            length: 0,
            component: 0,
            item_id: id,
            owner: None,
            item: ItemBits {
                flags: Some(ItemFlags(flags)),
                format: Some(101),
                mode: Some(mode),
                location: Some(ItemLocation::Stored { body_loc: BodyLoc::None, x, y, page }),
                base: Some(ItemBase::Code(WireCode(*b"cap "))),
                stop: Some(ItemStop::Tables),
                ..ItemBits::default()
            },
        }
    }

    fn feed(l: &mut LiveItems, s: &mut MerchantStock, p: ItemPacket) {
        l.apply(&p);
        s.on_item(&p);
    }

    fn decoded_receipt(frame: &[u8]) -> TradeResult {
        use d2_gs::d2gs::{WorldEvent, decode_world_typed};
        assert!(decode_world_typed(&frame[..14]).unwrap().is_none());
        let (event, length) = decode_world_typed(frame).unwrap().unwrap();
        assert_eq!(length, 15);
        let WorldEvent::TradeResult(result) = event else { panic!("expected 0x2A receipt") };
        result
    }

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/_hook_merchant_trade_tests.rs"));

    #[test]
    fn wire_s2c2a_overlapping_hire_and_repair_never_share_feedback() {
        use crate::wire::{Facts, Wire};
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{WorldEvent, decode_world_typed};
        use d2_gs::d2gs_messages::c2s;

        let mut world = ClientWorld::new("Sage");
        world.hud.attributes.insert(14, 147);
        let items = world.items.revision();
        let mut wire = Wire::new();
        wire.hire.waiting = Some((0xd57, 60_000));
        let mut desk = TradeDesk::new();
        desk.note_npc_service_write(&ClientMessage::Hire(c2s::Hire { npc_id: 4, hireling_id: 0xd57 }));
        desk.sent(TradeCommand::Repair { npc: NPC, item: 56, item_mode: ITEM_MODE_STORED, durability: 1 }, 1, 0);

        let packets = [
            result(0, 9, u32::MAX), // The refusal body can belong to either request.
            result(0, 5, 14),       // Hire and revive send this same shape.
            result(1, RESULT_REPAIRED, u32::MAX),
        ];
        for (i, packet) in packets.into_iter().enumerate() {
            let frame = packet.encode();
            let receipt = decoded_receipt(&frame);
            let (event, _) = decode_world_typed(&frame).unwrap().unwrap();
            assert!(matches!(&event, WorldEvent::TradeResult(_)));
            world.apply(&event);
            let done = desk.on_connected_result(&receipt, Some(1));
            wire.on_world(&event, &frame, &Facts { world: &world, now_ms: 10 });
            assert_eq!(wire.hire.waiting, Some((0xd57, 60_000)));
            assert_eq!(done.len(), if i == 2 { 1 } else { 0 });
            if i == 2 {
                assert!(matches!(done[0].end, TradeEnd::Answered { outcome: TradeOutcome::Repaired, .. }));
            }
            assert_eq!(world.hud.attributes.get(&14), Some(&147));
            assert_eq!(world.items.revision(), items);
        }
    }

    #[test]
    fn wire_s2c2a_late_service_after_stop_cannot_settle_next_store() {
        use crate::wire::{Facts, Wire};
        use crate::world::ClientWorld;
        use d2_gs::d2gs::decode_world_typed;
        use d2_gs::d2gs_messages::c2s;

        let world = ClientWorld::new("Sage");
        let mut wire = Wire::new();
        let mut desk = TradeDesk::new();
        let mut stock = MerchantStock::new();
        stock.open(NPC, StoreMode::Trade);
        let old_open = stock.opens();
        desk.sent(TradeCommand::RepairAll { npc: NPC }, old_open, 0);
        desk.note_npc_service_write(&ClientMessage::ResurrectMerc(c2s::ResurrectMerc { npc_id: 4 }));
        wire.hire.waiting = Some((0xd57, 60_000));
        let stop = [0x62, 1, 4, 0, 0, 0, 0xff];
        let (event, _) = decode_world_typed(&stop).unwrap().unwrap();
        wire.on_world(&event, &stop, &Facts { world: &world, now_ms: 12 });
        assert_eq!(wire.hire.waiting, None);
        // The separate 0x62 donor closes the stock through the same local transition.
        assert_eq!(stock.close(), Some(NPC));
        stock.open(NPC, StoreMode::Trade);
        let current = store_open(&stock);
        let sale = TradeCommand::Sell { npc: NPC, item: 48, item_mode: ITEM_MODE_STORED, shown_value: None };
        desk.sent(sale, stock.opens(), 13);

        assert!(desk.on_connected_result(&decoded_receipt(&result(0, 12, u32::MAX).encode()), current).is_empty());
        assert!(desk.on_connected_result(&decoded_receipt(&result(0, 5, 14).encode()), current).is_empty());
        let old = desk.on_connected_result(&decoded_receipt(&result(1, RESULT_REPAIRED, u32::MAX).encode()), current);
        assert!(matches!(old[..], [TradeCompletion { opened, current: false, .. }] if opened == old_open));
        assert_eq!(desk.notice(current), Some(TradeNotice::Waiting { item: Some(48) }));
        // This 0x2A sale has a nonzero value in bytes 3..7 before the item GUID.
        let sold = decoded_receipt(&[0x2a, 3, 1, 0, 8, 0x80, 0xc5, 48, 0, 0, 0, 0x30, 0x1b, 0x0f, 0]);
        let next = desk.on_connected_result(&sold, current);
        assert!(matches!(next[..], [TradeCompletion { command, current: true, end: TradeEnd::Answered { outcome: TradeOutcome::Sold, .. }, .. }] if command == sale));
        assert_eq!(desk.notice(current), None);
    }

    #[test]
    fn wire_s2c2a_overlapping_repair_opens_and_abandoned_receipts_fail_closed() {
        let mut desk = TradeDesk::new();
        let repair = TradeCommand::RepairAll { npc: NPC };
        desk.sent(repair, 7, 0);
        desk.sent(repair, 8, 1);
        let result = decoded_receipt(&result(1, RESULT_REPAIRED, u32::MAX).encode());
        assert!(desk.on_connected_result(&result, Some(8)).is_empty());
        assert!(matches!(desk.tick(TRADE_TIMEOUT_MS, Some(8))[..], [TradeCompletion { opened: 7, current: false, .. }]));
        assert!(desk.on_connected_result(&result, Some(8)).is_empty(), "a timeout does not identify a late body");
        assert_eq!(desk.reset(), [repair]);
        assert_eq!(desk.pending(), None);
        desk.sent(repair, 9, TRADE_TIMEOUT_MS + 2);
        assert!(desk.on_connected_result(&result, Some(9)).is_empty(), "act reset preserves the session fence");
    }

    #[test]
    fn wire_s2c2a_lone_merchant_refusal_keeps_existing_notice() {
        let mut desk = TradeDesk::new();
        desk.sent(TradeCommand::RepairAll { npc: NPC }, 1, 0);
        let receipt = decoded_receipt(&result(0, 12, u32::MAX).encode());
        let done = desk.on_connected_result(&receipt, Some(1));
        assert!(matches!(done[..], [TradeCompletion { current: true, end: TradeEnd::Answered { outcome: TradeOutcome::Refused(12), .. }, .. }]));
        assert!(matches!(desk.notice(Some(1)), Some(TradeNotice::Refused { code: 12, .. })));
    }

    /// The first 0x2A settles a multibuy. Absorb later per-item results and block new requests
    /// until a quiet tick.
    #[test]
    fn clientitems_multibuy_results_are_one_per_item_and_hold_the_desk() {
        let (mut l, mut s, mut desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
        l.set_player(1);
        s.open(NPC, StoreMode::Trade);
        feed(&mut l, &mut s, packet(ItemAction::AddToShop, 10, ItemMode::Stored, Some(InvPage::Inventory), 2, 3));
        let (page, open) = (s.get(10).unwrap().page, store_open(&s));
        let f = TradeFacts { stock: &s, items: &l, gold: Some(500), bank: Some(0) };
        let multibuy = TradeCommand::Buy { npc: NPC, item: 10, gamble: false, item_mode: ITEM_MODE_STORED, cost: 30, multibuy: true };
        desk.sent(multibuy, s.opens(), 1_000);
        let first = desk.on_result(&result(4, RESULT_BOUGHT, 40), open);
        assert!(matches!(first[..], [TradeCompletion { end: TradeEnd::Answered { outcome: TradeOutcome::Bought, .. }, .. }]));
        assert!(desk.on_result(&result(4, RESULT_BOUGHT, 41), open).is_empty(), "the second potion");
        assert_eq!(desk.buy(NPC, 10, page, Some(30), &f), Err(TradeRefused::Pending(multibuy)));
        assert!(desk.tick(1_100, open).is_empty());
        assert!(desk.on_result(&result(4, RESULT_BOUGHT, 42), open).is_empty(), "the third potion restarts the quiet time");
        assert!(desk.tick(1_200, open).is_empty());
        assert!(desk.tick(1_200 + MULTIBUY_QUIET_MS - 1, open).is_empty());
        assert_eq!(desk.buy(NPC, 10, page, Some(30), &f), Err(TradeRefused::Pending(multibuy)));
        assert!(desk.tick(1_200 + MULTIBUY_QUIET_MS, open).is_empty());
        let plain = desk.buy(NPC, 10, page, Some(30), &f).unwrap();
        // A refused multibuy (nothing bought) leaves no tail; a plain buy never opens one.
        desk.sent(multibuy, s.opens(), 3_000);
        assert!(matches!(desk.on_result(&result(0, 12, u32::MAX), open)[..], [TradeCompletion { end: TradeEnd::Answered { outcome: TradeOutcome::Refused(12), .. }, .. }]));
        desk.dismiss(open);
        assert_eq!(desk.buy(NPC, 10, page, Some(30), &f), Ok(plain));
        desk.sent(plain, s.opens(), 4_000);
        desk.on_result(&result(4, RESULT_BOUGHT, 43), open);
        assert!(desk.on_result(&result(4, RESULT_BOUGHT, 44), open).is_empty(), "unsolicited");
        assert_eq!(desk.buy(NPC, 10, page, Some(30), &f), Ok(plain));
    }

    fn result(transaction_type: u8, result: u8, unit_guid: u32) -> TradeResult {
        TradeResult { transaction_type, result, unknown: 0, unit_guid, gold: 500 }
    }

    fn bag_item(l: &mut LiveItems, id: u32, x: u8) {
        l.apply(&packet(ItemAction::PutInContainer, id, ItemMode::Stored, Some(InvPage::Inventory), x, 0));
    }

    #[test]
    fn buy_needs_the_confirmed_stock_item_an_empty_cursor_and_a_known_price() {
        let (mut l, mut s, mut desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
        l.set_player(1);
        s.open(NPC, StoreMode::Trade);
        feed(&mut l, &mut s, packet(ItemAction::AddToShop, 10, ItemMode::Stored, Some(InvPage::Inventory), 2, 3));
        let page = s.get(10).unwrap().page;
        let open = store_open(&s);
        let f = TradeFacts { stock: &s, items: &l, gold: Some(20), bank: Some(10) };
        assert_eq!(desk.buy(NPC + 1, 10, page, Some(5), &f), Err(TradeRefused::StoreClosed { open: Some(NPC) }));
        assert_eq!(desk.buy(NPC, 11, page, Some(5), &f), Err(TradeRefused::NotInStock));
        assert_eq!(desk.buy(NPC, 10, page + 1, Some(5), &f), Err(TradeRefused::OtherTab { page }));
        assert_eq!(desk.buy(NPC, 10, page, None, &f), Err(TradeRefused::PriceUnknown), "no guessed price");
        assert_eq!(desk.buy(NPC, 10, page, Some(31), &f), Err(TradeRefused::NotEnoughGold { price: 31, gold: 30 }));
        let unknown_gold = TradeFacts { gold: None, ..f };
        assert!(desk.buy(NPC, 10, page, Some(31), &unknown_gold).is_ok(), "unknown gold: the server decides");
        let buy = desk.buy(NPC, 10, page, Some(30), &f).unwrap();
        assert_eq!(buy, TradeCommand::Buy { npc: NPC, item: 10, gamble: false, item_mode: ITEM_MODE_STORED, cost: 30, multibuy: false });
        assert_eq!(desk.buy_form(NPC, 10, page, Some(30), true, &f), Ok(buy), "Shift without a known multibuy row: plain");
        desk.sent(buy, s.opens(), 1_000);
        assert_eq!((desk.pending_item(open), desk.notice(open).map(|n| n.text())), (Some(10), Some(PENDING_MESSAGE)));
        assert_eq!(desk.buy(NPC, 10, page, Some(30), &f), Err(TradeRefused::Pending(buy)));
        let done = desk.on_result(&result(0, RESULT_BOUGHT, 2), open);
        assert_eq!(done, [TradeCompletion { command: buy, opened: s.opens(), current: true, end: TradeEnd::Answered { outcome: TradeOutcome::Bought, result: result(0, RESULT_BOUGHT, 2) } }]);
        assert_eq!((desk.pending(), desk.notice(open)), (None, None), "a success shows no text");
        assert!(desk.on_result(&result(0, RESULT_BOUGHT, 2), open).is_empty(), "unsolicited");

        // the cursor holds an item: refused before anything is written
        l.apply(&packet(ItemAction::ToCursor, 20, ItemMode::OnCursor, None, 0, 0));
        let f = TradeFacts { stock: &s, items: &l, gold: Some(20), bank: Some(10) };
        assert_eq!(desk.buy(NPC, 10, page, Some(30), &f), Err(TradeRefused::CursorBusy));

        // a gamble store writes the gamble type
        let (mut l, mut s) = (LiveItems::new(None), MerchantStock::new());
        l.set_player(1);
        s.open(NPC, StoreMode::Gamble);
        feed(&mut l, &mut s, packet(ItemAction::AddToShop, 12, ItemMode::Stored, Some(InvPage::Inventory), 0, 0));
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        let page = s.get(12).unwrap().page;
        assert!(matches!(desk.buy(NPC, 12, page, Some(9), &f), Ok(TradeCommand::Buy { gamble: true, .. })));
    }

    /// An authored catalog whose `cap ` row has a set items-table `multibuy` cell (installed column name). No game data.
    fn multibuy_catalog_items() -> LiveItems {
        use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMS_JSON, ITEMSTATCOST, ITEMTYPES, ItemCatalog, MISC, STRING_FILES, WEAPONS};
        use std::collections::HashMap;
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
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tmultibuy\n";
        let mut f = HashMap::new();
        f.insert(WEAPONS, head.to_owned());
        f.insert(ARMOR, format!("{head}Cap\thelm\tcap\tcap\t1\t1\tinvcap\t0\t0\t1\n"));
        f.insert(MISC, format!("{head}Minor Healing Potion\thpot\thp1\thp1\t1\t1\tinvhp1\t0\t0\t1\n"));
        f.insert(ITEMS_JSON, "[]".to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"cap","enUS":"Cap"},{"Key":"hp1","enUS":"Minor Healing Potion"}]"#.to_owned());
        f.insert(ITEMTYPES, "Code\tEquiv1\nhelm\t\nhpot\t\n".to_owned());
        f.insert(ITEMSTATCOST, "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\n".to_owned());
        let mut l = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Files(f), "enUS"))));
        l.set_player(1);
        l
    }

    /// The computed price reaches the request; the classic 500 ms quick-buy gate. vendor-gamble-gate-
    /// A gamble buy is the ordinary buy (type 2, the item's stored mode, the 500 ms quick gate only, the
    /// items-table multibuy rule); the 2,000 ms tick is Repair All's (module note, click gates).
    #[test]
    fn vendor_buy_price_click_gates_and_the_gamble_form() {
        let (mut l, mut s, mut desk) = (multibuy_catalog_items(), MerchantStock::new(), TradeDesk::new());
        s.open(NPC, StoreMode::Trade);
        feed(&mut l, &mut s, packet(ItemAction::AddToShop, 10, ItemMode::Stored, Some(InvPage::Inventory), 2, 3));
        let (page, opened) = (s.get(10).unwrap().page, s.opens());
        assert_eq!(l.get(10).and_then(|i| l.entry(i)).and_then(|e| e.multibuy), Some(true), "the fixture row is multibuy");
        let f = TradeFacts { stock: &s, items: &l, gold: Some(100), bank: Some(0) };
        let quick = |now| BuyClick { quick: true, now };
        let asked = |now| BuyClick { quick: false, now };
        let plain = TradeCommand::Buy { npc: NPC, item: 10, gamble: false, item_mode: ITEM_MODE_STORED, cost: 27, multibuy: false };
        let shift = TradeCommand::Buy { npc: NPC, item: 10, gamble: false, item_mode: ITEM_MODE_STORED, cost: 27, multibuy: true };
        assert_eq!(desk.request_buy_clicked(NPC, opened, 10, page, Some(27), false, quick(0), &f), Ok(plain), "the computed price is written");
        assert_eq!(desk.request_buy_clicked(NPC, opened, 10, page, Some(27), true, quick(0), &f), Ok(shift), "Shift on a multibuy row");
        desk.sent(plain, opened, 1_000);
        desk.on_result(&result(4, RESULT_BOUGHT, 40), Some(opened));
        assert_eq!(desk.request_buy_clicked(NPC, opened, 10, page, Some(27), false, quick(1_499), &f), Err(TradeRefused::ClickGate));
        assert_eq!(desk.notice(Some(opened)), None, "the gate shows nothing");
        assert_eq!(desk.request_buy_clicked(NPC, opened, 10, page, Some(27), false, asked(1_100), &f), Ok(plain), "the dialog has no gate");
        assert_eq!(desk.request_buy_clicked(NPC, opened, 10, page, Some(27), false, quick(1_500), &f), Ok(plain));
        assert_eq!(desk.request_buy_clicked(NPC, opened, 10, page, None, false, quick(1_500), &f), Err(TradeRefused::PriceUnknown));
        assert_eq!(desk.request_buy_clicked(NPC, opened, 10, page, Some(101), false, quick(1_500), &f),
            Err(TradeRefused::NotEnoughGold { price: 101, gold: 100 }));
        desk.dismiss(Some(opened));

        // gamble: type 2, the store item's stored mode (0); the 500 ms quick gate only, no 2,000 ms gate
        let (mut l, mut s) = (multibuy_catalog_items(), MerchantStock::new());
        s.open(NPC, StoreMode::Gamble);
        feed(&mut l, &mut s, packet(ItemAction::AddToShop, 12, ItemMode::Stored, Some(InvPage::Inventory), 0, 0));
        let (page, opened) = (s.get(12).unwrap().page, s.opens());
        let f = TradeFacts { stock: &s, items: &l, gold: Some(90_000), bank: Some(0) };
        let gamble = TradeCommand::Buy { npc: NPC, item: 12, gamble: true, item_mode: ITEM_MODE_STORED, cost: 12_583, multibuy: false };
        assert_eq!(desk.request_buy_clicked(NPC, opened, 12, page, Some(12_583), false, quick(10_000), &f), Ok(gamble));
        assert_eq!(&gamble.encode()[9..13], &[2, 0, 0, 0], "transaction type 2, item mode 0 (stored), no bit 31");
        desk.sent(gamble, opened, 10_000);
        desk.on_result(&result(4, RESULT_BOUGHT, 41), Some(opened));
        assert_eq!(desk.request_buy_clicked(NPC, opened, 12, page, Some(12_583), false, quick(10_499), &f), Err(TradeRefused::ClickGate));
        assert_eq!(desk.request_buy_clicked(NPC, opened, 12, page, Some(12_583), false, asked(10_100), &f), Ok(gamble), "no gamble gate");
        assert_eq!(desk.request_buy_clicked(NPC, opened, 12, page, Some(12_583), false, quick(10_500), &f), Ok(gamble), "no 2,000 ms gate");
        // the multibuy bit follows the items-table row and Shift, as in any store (this fixture row is multibuy)
        let gamble_shift = TradeCommand::Buy { npc: NPC, item: 12, gamble: true, item_mode: ITEM_MODE_STORED, cost: 12_583, multibuy: true };
        assert_eq!(desk.request_buy_clicked(NPC, opened, 12, page, Some(12_583), true, quick(10_500), &f), Ok(gamble_shift));

        // Repair All: 2,000 ms after the last written Repair All, whatever the click
        let (l, mut s) = (multibuy_catalog_items(), MerchantStock::new());
        s.open(NPC, StoreMode::Trade);
        s.set_repair(true);
        let opened = s.opens();
        let f = TradeFacts { stock: &s, items: &l, gold: Some(90_000), bank: Some(0) };
        let repair = TradeCommand::RepairAll { npc: NPC };
        assert_eq!(desk.request_repair_all_clicked(NPC, 20_000, &f), Ok(repair));
        desk.sent(repair, opened, 20_000);
        desk.on_result(&result(1, RESULT_REPAIRED, u32::MAX), Some(opened));
        assert_eq!(desk.request_repair_all_clicked(NPC, 21_999, &f), Err(TradeRefused::ClickGate));
        assert_eq!(desk.notice(Some(opened)), None, "the gate shows nothing");
        assert_eq!(desk.request_repair_all_clicked(NPC, 22_000, &f), Ok(repair));
    }

    #[test]
    fn a_queued_store_action_is_valid_only_for_its_original_open() {
        let mut stock = MerchantStock::new();
        stock.open(31, StoreMode::Trade);
        let old = stock.opens();
        assert_eq!(require_store_open(&stock, old), Ok(()));
        stock.close();
        assert_eq!(require_store_open(&stock, old), Err(TradeRefused::StaleStoreOpen));
        stock.open(31, StoreMode::Trade);
        assert_eq!(stock.npc(), Some(31));
        assert_eq!(require_store_open(&stock, old), Err(TradeRefused::StaleStoreOpen));
        assert_eq!(require_store_open(&stock, stock.opens()), Ok(()));
    }

    #[test]
    fn local_buy_refusal_is_scoped_to_confirmed_stock_and_its_store_open() {
        let (mut l, mut s, mut desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
        l.set_player(1);
        s.open(NPC, StoreMode::Trade);
        feed(&mut l, &mut s, packet(ItemAction::AddToShop, 10, ItemMode::Stored, Some(InvPage::Inventory), 2, 3));
        let page = s.get(10).unwrap().page;
        let opened = s.opens();
        let f = TradeFacts { stock: &s, items: &l, gold: Some(0), bank: Some(0) };
        assert_eq!(desk.request_buy(NPC, opened, 99, page, None, false, &f), Err(TradeRefused::NotInStock));
        assert_eq!(desk.notice(Some(opened)), None);

        assert_eq!(desk.request_buy(NPC, opened, 10, page, None, false, &f), Err(TradeRefused::PriceUnknown));
        let local = TradeNotice::PriceUnavailable { serial: 1 };
        assert_eq!(desk.notice(Some(opened)), Some(local));
        assert_eq!(local.text(), "@TransactionResults9", "missing price says nothing about the balance");
        assert_eq!(desk.pending(), None);
        assert_eq!(desk.request_buy(NPC, opened, 10, page, None, false, &f), Err(TradeRefused::PriceUnknown));
        assert_eq!(desk.notice(Some(opened)), Some(local), "another click cannot replace the shown refusal");
        assert!(desk.dismiss(Some(opened)));

        // Only a written request starts waiting. A server response keeps its own wording and serial.
        let funded = TradeFacts { gold: Some(5), ..f };
        let buy = desk.request_buy(NPC, opened, 10, page, Some(5), false, &funded).unwrap();
        assert_eq!(desk.notice(Some(opened)), None);
        desk.sent(buy, opened, 0);
        assert_eq!(desk.request_buy(NPC, opened, 10, page, None, false, &funded), Err(TradeRefused::Pending(buy)));
        assert_eq!(desk.notice(Some(opened)), Some(TradeNotice::Waiting { item: Some(10) }));
        desk.on_result(&result(0, 12, u32::MAX), Some(opened));
        assert_eq!(desk.request_buy(NPC, opened, 10, page, None, false, &funded), Err(TradeRefused::PriceUnknown));
        assert_eq!(desk.notice(Some(opened)), Some(TradeNotice::Refused { code: 12, text: "@TransactionResults10", serial: 2 }));

        s.close();
        s.open(NPC, StoreMode::Trade);
        feed(&mut l, &mut s, packet(ItemAction::AddToShop, 10, ItemMode::Stored, Some(InvPage::Inventory), 2, 3));
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        assert_eq!(desk.request_buy(NPC, opened, 10, page, None, false, &f), Err(TradeRefused::StaleStoreOpen));
        assert_eq!(desk.notice(store_open(&s)), None, "same NPC and item, newer open");
        assert_eq!(desk.request_buy(NPC, s.opens(), 10, page, None, false, &f), Err(TradeRefused::PriceUnknown));
        assert_eq!(desk.notice(store_open(&s)), Some(TradeNotice::PriceUnavailable { serial: 3 }));
    }

    #[test]
    fn sell_and_repair_all_checks_refusal_wording_timeout_and_reset() {
        let (mut l, mut s, mut desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
        l.set_player(1);
        bag_item(&mut l, 30, 1);
        s.open(NPC, StoreMode::Trade);
        let open = store_open(&s);
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        let bag = Location::Bag { column: 1, row: 0 };
        assert_eq!(desk.sell(NPC, 30, Location::Bag { column: 0, row: 0 }, &f), Err(TradeRefused::NotOwnAt), "moved");
        assert_eq!(desk.sell(NPC, 31, bag, &f), Err(TradeRefused::NotOwnAt), "unknown");
        let sell = desk.sell(NPC, 30, bag, &f).unwrap();
        assert_eq!(sell, TradeCommand::Sell { npc: NPC, item: 30, item_mode: ITEM_MODE_STORED, shown_value: None });
        assert_eq!(desk.repair_all(NPC, &f), Err(TradeRefused::NotSmith));
        assert!(matches!(desk.repair_item(), Err(TradeRefused::Unresolved(_))) && matches!(desk.refresh(), Err(TradeRefused::Unresolved(_))));

        // a refusal shows the original wording until dismissed or the next request
        desk.sent(sell, s.opens(), 100);
        let done = desk.on_result(&result(0, 12, u32::MAX), open);
        assert!(matches!(done[..], [TradeCompletion { current: true, end: TradeEnd::Answered { outcome: TradeOutcome::Refused(12), .. }, .. }]));
        assert_eq!(desk.notice(open), Some(TradeNotice::Refused { code: 12, text: "@TransactionResults10", serial: 1 }));
        assert_eq!(desk.pending_item(open), None);
        assert!(desk.dismiss(open) && !desk.dismiss(open));
        desk.sent(sell, s.opens(), 100);
        desk.on_result(&result(0, 7, u32::MAX), open);
        assert_eq!(desk.notice(open).map(|n| n.text()), Some("@TransactionResults6"));
        desk.sent(sell, s.opens(), 100);
        assert_eq!(desk.notice(open), Some(TradeNotice::Waiting { item: Some(30) }), "the next request replaces the refusal");
        assert!(matches!(desk.on_result(&result(3, RESULT_SOLD, 30), open)[..], [TradeCompletion { end: TradeEnd::Answered { outcome: TradeOutcome::Sold, .. }, .. }]));
        assert_eq!(desk.notice(open), None);
        // a success code of another kind: no text (the classic success branches show none)
        desk.sent(sell, s.opens(), 100);
        desk.on_result(&result(0, RESULT_BOUGHT, 30), open);
        assert_eq!(desk.notice(open), None);

        desk.sent(sell, s.opens(), 100);
        assert!(desk.tick(100 + TRADE_TIMEOUT_MS - 1, open).is_empty());
        assert_eq!(desk.tick(100 + TRADE_TIMEOUT_MS, open), [TradeCompletion { command: sell, opened: s.opens(), current: true, end: TradeEnd::TimedOut }]);

        s.set_repair(true);
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        let repair = desk.repair_all(NPC, &f).unwrap();
        assert_eq!((repair, repair.item()), (TradeCommand::RepairAll { npc: NPC }, None));
        desk.sent(repair, s.opens(), 0);
        assert_eq!((desk.notice(open), desk.pending_item(open)), (Some(TradeNotice::Waiting { item: None }), None));
        assert!(matches!(desk.on_result(&result(1, RESULT_REPAIRED, u32::MAX), open)[..], [TradeCompletion { end: TradeEnd::Answered { outcome: TradeOutcome::Repaired, .. }, .. }]));
        desk.sent(repair, s.opens(), 0);
        desk.on_result(&result(0, 12, u32::MAX), open);
        assert!(desk.reset().is_empty());
        assert_eq!(desk.notice(open), None, "an act load drops the notice");
        desk.sent(repair, s.opens(), 0);
        assert_eq!(desk.reset(), [repair]);

        let mut g = MerchantStock::new();
        g.open(NPC, StoreMode::Gamble);
        let f = TradeFacts { stock: &g, items: &l, gold: None, bank: None };
        assert_eq!(desk.sell(NPC, 30, bag, &f), Err(TradeRefused::GambleStore));
    }

    /// A cursor sale uses mode 4 for trade and gamble. Synthetic lifts use 0x9D RemoveFromContainer
    /// for a bag item, 0x9C RemoveFromBelt for a belt item and 0x9D Unequip for a worn item.
    /// The server sends 0x42 ClearCursor, gold and then 0x2A with the sold item's GUID.
    #[test]
    fn vendor_drop_sell_cursor_item_from_bag_belt_or_body_sells_on_trade_and_gamble() {
        use d2_items::items::ItemOwner;
        const ME: u32 = 1;
        let owned = |mut p: ItemPacket| {
            p.opcode = 0x9d;
            p.owner = Some(ItemOwner { unit_type: 0, unit_id: ME });
            p
        };
        let lifted = |mut p: ItemPacket| {
            p.item.mode = Some(ItemMode::OnCursor);
            p.item.location = Some(ItemLocation::Stored { body_loc: BodyLoc::None, x: 0, y: 0, page: None });
            p
        };
        // (source, the placing packet, the lift reply)
        let bag = |id| (owned(packet(ItemAction::PutInContainer, id, ItemMode::Stored, Some(InvPage::Inventory), 3, 1)),
            lifted(owned(packet(ItemAction::RemoveFromContainer, id, ItemMode::Stored, Some(InvPage::Inventory), 3, 1))));
        let belt = |id| {
            let mut put = packet(ItemAction::PutInBelt, id, ItemMode::InBelt, None, 2, 0);
            put.item.base = Some(ItemBase::Code(WireCode(*b"hp1 ")));
            let mut lift = lifted(put.clone());
            lift.action = ItemAction::RemoveFromBelt;
            (put, lift)
        };
        let body = |id| {
            let mut put = owned(packet(ItemAction::Equip, id, ItemMode::Equip, None, 0, 0));
            put.item.location = Some(ItemLocation::Stored { body_loc: BodyLoc::Head, x: 0, y: 0, page: None });
            let mut lift = lifted(put.clone());
            lift.action = ItemAction::Unequip;
            (put, lift)
        };
        let mut id = 300;
        for mode in [StoreMode::Trade, StoreMode::Gamble] {
            let cases: [(&str, &dyn Fn(u32) -> (ItemPacket, ItemPacket)); 3] = [("bag", &bag), ("belt", &belt), ("body", &body)];
            for (name, case) in cases {
                id += 1;
                let (mut l, mut s, mut desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
                l.set_player(ME);
                s.open(NPC, mode);
                let (opened, open) = (s.opens(), store_open(&s));
                let (put, lift) = case(id);
                l.apply(&put);
                {
                    let f = TradeFacts { stock: &s, items: &l, gold: Some(100), bank: Some(0) };
                    assert_eq!(desk.request_sell_cursor(NPC, opened, id, &f), Err(TradeRefused::NotOnCursor), "{name} {mode:?}: not lifted yet");
                }
                l.apply(&lift);
                assert_eq!(l.cursor().map(|i| i.id), Some(id), "{name} {mode:?}: the lift reply puts the item on the cursor");
                let f = TradeFacts { stock: &s, items: &l, gold: Some(100), bank: Some(0) };
                assert_eq!(desk.request_sell_cursor(NPC, opened + 1, id, &f), Err(TradeRefused::StaleStoreOpen));
                assert_eq!(desk.request_sell_cursor(NPC + 1, opened, id, &f), Err(TradeRefused::StoreClosed { open: Some(NPC) }));
                assert_eq!(desk.request_sell_cursor(NPC, opened, id + 1000, &f), Err(TradeRefused::NotOnCursor));
                let sell = desk.request_sell_cursor(NPC, opened, id, &f).unwrap();
                assert_eq!(sell, TradeCommand::Sell { npc: NPC, item: id, item_mode: ITEM_MODE_CURSOR, shown_value: None });
                // C2S 0x33: npc, item, mode 4 (the server reads a u16 at offset 9), price dword 0 (the server ignores it)
                let mut wire = vec![0x33];
                for word in [NPC, id, 4, 0] {
                    wire.extend_from_slice(&word.to_le_bytes());
                }
                assert_eq!(sell.encode().to_vec(), wire, "{name} {mode:?}: wire");
                desk.sent(sell, opened, 1_000);
                assert_eq!(desk.notice(open), Some(TradeNotice::Waiting { item: Some(id) }));
                assert_eq!(desk.request_sell_cursor(NPC, opened, id, &f), Err(TradeRefused::Pending(sell)), "one request per store open");
                assert_eq!(l.cursor().map(|i| i.id), Some(id), "{name} {mode:?}: the item stays on the cursor until the server answers");
                // S2C 0x42 ClearCursor (play.rs applies it to the items), then 0x2A sold
                l.clear_cursor();
                assert!(l.cursor().is_none() && l.get(id).is_none(), "{name} {mode:?}: sold item gone");
                let receipt = TradeResult { transaction_type: 3, result: RESULT_SOLD, unknown: 0, unit_guid: id, gold: 0 };
                let done = desk.on_result(&decoded_receipt(&receipt.encode()), open);
                assert!(matches!(done[..], [TradeCompletion { command, current: true, end: TradeEnd::Answered { outcome: TradeOutcome::Sold, .. }, .. }] if command == sell), "{name} {mode:?}");
                assert_eq!(desk.notice(open), None);
            }
        }
    }

    /// A quest item dropped on the panel is refused locally with the Ctrl + left click
    /// refusal box and stays on the cursor (nothing is written); a server refusal keeps it on the cursor too.
    #[test]
    fn vendor_drop_sell_quest_item_and_server_refusal_keep_the_cursor_item() {
        let (mut l, mut s, mut desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
        l.set_player(1);
        s.open(NPC, StoreMode::Gamble);
        let (opened, open) = (s.opens(), store_open(&s));
        let mut cube = packet(ItemAction::ToCursor, 77, ItemMode::OnCursor, None, 0, 0);
        cube.item.base = Some(ItemBase::Code(WireCode(*b"box ")));
        l.apply(&cube);
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        assert_eq!(desk.request_sell_cursor(NPC, opened, 77, &f), Err(TradeRefused::UnsellableQuestItem));
        assert_eq!(desk.notice(open), Some(TradeNotice::Refused { code: 9, text: "@TransactionResults9", serial: 1 }));
        assert!(desk.dismiss(open));
        assert_eq!(l.cursor().map(|i| i.id), Some(77));
        // the player puts the cube away (the server holds one cursor item at a time)
        l.clear_cursor();

        let mut cap = packet(ItemAction::ToCursor, 78, ItemMode::OnCursor, None, 0, 0);
        cap.item.base = Some(ItemBase::Code(WireCode(*b"cap ")));
        l.apply(&cap);
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        let sell = desk.request_sell_cursor(NPC, opened, 78, &f).unwrap();
        desk.sent(sell, opened, 0);
        // d2-server answers BAD_NPC (9) when it refuses the item; no 0x42, so the item stays on the cursor
        desk.on_result(&result(0, 9, u32::MAX), open);
        assert_eq!(desk.notice(open).map(|n| n.text()), Some("@TransactionResults9"));
        assert_eq!(l.cursor().map(|i| i.id), Some(78));
    }

    /// Regression fixture: store close and reopen while a request waits. The old store's late refusal settles its
    /// own request and never reaches the new store's UI; the reopened store can trade at once; replies stay in send
    /// order; a sold reply naming a newer sell ends a silently refused older request.
    #[test]
    fn stale_replies_after_a_store_close_and_reopen_leave_the_new_store_alone() {
        let (mut l, mut s, mut desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
        l.set_player(1);
        bag_item(&mut l, 30, 0);
        bag_item(&mut l, 31, 2);
        bag_item(&mut l, 32, 4);
        let at = |x| Location::Bag { column: x, row: 0 };

        // open 1: sell 30, then the store closes before the answer
        s.open(NPC, StoreMode::Trade);
        let first = s.opens();
        let sell30 = desk.sell(NPC, 30, at(0), &TradeFacts { stock: &s, items: &l, gold: None, bank: None }).unwrap();
        desk.sent(sell30, first, 0);
        assert_eq!(desk.notice(store_open(&s)), Some(TradeNotice::Waiting { item: Some(30) }));
        s.close();
        assert_eq!((store_open(&s), desk.notice(store_open(&s))), (None, None), "closed: no notice");

        // open 2: nothing of open 1 shows; a new sell is allowed while the old one still waits
        s.open(NPC, StoreMode::Trade);
        let second = s.opens();
        assert_ne!(first, second);
        let now = store_open(&s);
        assert_eq!((desk.notice(now), desk.pending_item(now)), (None, None));
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        let sell31 = desk.sell(NPC, 31, at(2), &f).unwrap();
        desk.sent(sell31, second, 10);
        assert_eq!(desk.sell(NPC, 32, at(4), &f), Err(TradeRefused::Pending(sell31)), "one waiting request per store open");
        assert_eq!(desk.notice(now), Some(TradeNotice::Waiting { item: Some(31) }));

        // the old store's refusal arrives first (send order): it settles sell 30, stale, and shows nothing
        let done = desk.on_result(&result(0, 9, u32::MAX), now);
        assert_eq!(done, [TradeCompletion { command: sell30, opened: first, current: false, end: TradeEnd::Answered { outcome: TradeOutcome::Refused(9), result: result(0, 9, u32::MAX) } }]);
        assert_eq!(desk.notice(now), Some(TradeNotice::Waiting { item: Some(31) }), "the new store still waits for its own answer");
        let done = desk.on_result(&result(3, RESULT_SOLD, 31), now);
        assert!(matches!(done[..], [TradeCompletion { command, opened, current: true, end: TradeEnd::Answered { outcome: TradeOutcome::Sold, .. } }] if command == sell31 && opened == second));
        assert_eq!(desk.notice(now), None);

        // open 2: a refusal is shown, then the store closes and reopens: open 3 starts clean
        let sell32 = desk.sell(NPC, 32, at(4), &f).unwrap();
        desk.sent(sell32, second, 20);
        desk.on_result(&result(0, 11, u32::MAX), now);
        assert_eq!(desk.notice(now).map(|n| n.text()), Some("@TransactionResults8"));
        s.close();
        s.open(NPC, StoreMode::Trade);
        let third = store_open(&s);
        assert_eq!(desk.notice(third), None, "a refusal belongs to its store open");
        assert!(!desk.dismiss(third));

        // a silently refused old sell (no 0x2A) and a reopened store's sell: the sold GUID ends the old one
        desk.sent(sell30, third.unwrap(), 30); // the server never answers this one
        s.close();
        s.open(NPC, StoreMode::Trade);
        let fourth = store_open(&s);
        let f4 = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        let sell31 = desk.sell(NPC, 31, at(2), &f4).unwrap();
        desk.sent(sell31, fourth.unwrap(), 40);
        let done = desk.on_result(&result(3, RESULT_SOLD, 31), fourth);
        assert_eq!(done.iter().map(|d| (d.command.item(), d.current, matches!(d.end, TradeEnd::Unanswered))).collect::<Vec<_>>(), [(Some(30), false, true), (Some(31), true, false)]);
        assert_eq!((desk.pending(), desk.notice(fourth)), (None, None));
    }

    /// The item as decoded with a durability (authored values) and optional one-stat lists.
    fn with_durability(l: &LiveItems, id: u32, flags: u32, max: i64, current: Option<i64>, lists: Vec<(StatListKind, u16)>) -> LiveItem {
        use d2_items::item_stats::{ItemStat, ItemStats, StatList};
        use d2_items::items::{ItemTail, StatLists, TailField, WireDurability};
        let stats = ItemStats {
            lists: lists
                .into_iter()
                .map(|(kind, id)| StatList { kind, stats: vec![ItemStat { id, param: 0, value: 1, val_shift: 0 }], complete: true })
                .collect(),
            stop: None,
            end_bit: Some(100),
            trailing_bits: Some(2),
        };
        let stat_lists = if stats.lists.is_empty() { StatLists::Empty } else { StatLists::Present };
        let tail = ItemTail { durability: TailField::Value(WireDurability { max, current }), stat_lists, ..ItemTail::default() };
        LiveItem { flags: Some(ItemFlags(flags)), tail: InstanceTail::Decoded { item_level: 5, sockets_filled: 0, tail, stats }, ..l.get(id).expect("applied").clone() }
    }

    #[test]
    fn single_repair_needs_a_smith_the_own_item_at_its_place_and_a_repairable_durability() {
        let (mut l, mut s, desk) = (LiveItems::new(None), MerchantStock::new(), TradeDesk::new());
        l.set_player(1);
        bag_item(&mut l, 30, 1);
        s.open(NPC, StoreMode::Trade);
        let bag = Location::Bag { column: 1, row: 0 };
        let f = TradeFacts { stock: &s, items: &l, gold: Some(0), bank: None };
        assert_eq!(desk.repair(NPC, 30, bag, &f), Err(TradeRefused::NotSmith));
        s.set_repair(true);
        let f = TradeFacts { stock: &s, items: &l, gold: Some(0), bank: None };
        assert_eq!(desk.repair(NPC + 1, 30, bag, &f), Err(TradeRefused::StoreClosed { open: Some(NPC) }));
        assert_eq!(desk.repair(NPC, 30, Location::Bag { column: 0, row: 0 }, &f), Err(TradeRefused::NotOwnAt), "moved");
        assert_eq!(desk.repair(NPC, 31, bag, &f), Err(TradeRefused::NotOwnAt), "unknown");
        // no catalog: the tail is not decoded, so no durability and no request (no gold check either way)
        assert!(matches!(desk.repair(NPC, 30, bag, &f), Err(TradeRefused::Unresolved(_))));

        let id = ItemFlags::IDENTIFIED | ItemFlags::ITEM;
        let repair_durability = |item: &LiveItem| super::repair_durability(item, &l);
        assert_eq!(repair_durability(&with_durability(&l, 30, id, 20, Some(7), vec![])), Ok(7), "the current value is written");
        assert_eq!(repair_durability(&with_durability(&l, 30, id, 20, Some(0), vec![])), Ok(0), "broken: zero");
        assert_eq!(repair_durability(&with_durability(&l, 30, ItemFlags::ITEM, 20, Some(7), vec![])), Err(TradeRefused::NotRepairable), "unidentified");
        assert_eq!(repair_durability(&with_durability(&l, 30, id | ItemFlags::ETHEREAL, 20, Some(7), vec![])), Err(TradeRefused::NotRepairable), "ethereal");
        let base = vec![(StatListKind::Base, STAT_INDESTRUCTIBLE)];
        assert_eq!(repair_durability(&with_durability(&l, 30, id, 20, Some(7), base)), Err(TradeRefused::NotRepairable), "indestructible");
        let set = vec![(StatListKind::Set(0), STAT_INDESTRUCTIBLE)];
        assert!(matches!(repair_durability(&with_durability(&l, 30, id, 20, Some(7), set)), Err(TradeRefused::Unresolved(_))), "set bonus");
        assert!(matches!(repair_durability(&with_durability(&l, 30, id, 20, Some(20), vec![])), Err(TradeRefused::Unresolved(_))), "full is not confirmed");
        assert!(matches!(repair_durability(&with_durability(&l, 30, id, 0, None, vec![])), Err(TradeRefused::Unresolved(_))), "no durability");

        // Spent charges qualify even at full durability or without durability.
        let charged = |max: i64, current: Option<i64>, kind: StatListKind, value: i64| {
            let mut item = with_durability(&l, 30, id, max, current, vec![(kind, STAT_CHARGED_SKILL)]);
            let InstanceTail::Decoded { stats, .. } = &mut item.tail else { unreachable!() };
            stats.lists[0].stats[0].param = (54 << 6) | 3; // Teleport level 3 (authored)
            stats.lists[0].stats[0].value = value;
            item
        };
        assert_eq!(repair_durability(&charged(30, Some(30), StatListKind::Base, 12 << 8)), Ok(30), "0/12 charges, 30/30 durability");
        assert_eq!(repair_durability(&charged(30, Some(27), StatListKind::Base, 12 << 8)), Ok(27), "worn and used");
        assert_eq!(repair_durability(&charged(0, None, StatListKind::Base, (12 << 8) | 5)), Ok(0), "no durability, 5/12");
        assert!(matches!(repair_durability(&charged(30, Some(30), StatListKind::Base, (12 << 8) | 12)), Err(TradeRefused::Unresolved(_))), "fully charged and full");
        assert!(matches!(repair_durability(&charged(0, None, StatListKind::Base, (12 << 8) | 12)), Err(TradeRefused::Unresolved(_))), "fully charged, no durability");
        assert!(matches!(repair_durability(&charged(30, Some(30), StatListKind::Set(0), 12 << 8)), Err(TradeRefused::Unresolved(_))), "set-bonus charges are not the item's own");
        let mut ethereal = charged(30, Some(30), StatListKind::Base, 12 << 8);
        ethereal.flags = Some(ItemFlags(id | ItemFlags::ETHEREAL));
        assert_eq!(repair_durability(&ethereal), Err(TradeRefused::NotRepairable), "ethereal stays unrepairable");
    }

    /// LSB-first writer for synthetic item bitstreams.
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
    }

    /// A tiny authored catalog in the installed column layout: one helm (Cap, base durability 12) and the
    /// itemstatcost rows its fields after the name need (installed save widths). No game data.
    fn catalog_items() -> LiveItems {
        use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMS_JSON, ITEMSTATCOST, ITEMTYPES, ItemCatalog, MISC, STRING_FILES, WEAPONS};
        use std::collections::HashMap;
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
        let head = "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tmaxstack\tgemsockets\tnodurability\tdurability\n";
        let mut f = HashMap::new();
        f.insert(WEAPONS, head.to_owned());
        f.insert(ARMOR, format!("{head}Cap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t2\t0\t12\n"));
        f.insert(MISC, head.to_owned());
        f.insert(ITEMS_JSON, "[]".to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"cap","enUS":"Cap"}]"#.to_owned());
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
             item_indesctructible\t152\t1\t\t\t\t\t\t\t\nitem_numsockets\t194\t4\t0\t\t\t\t\t\t\n"
                .to_owned(),
        );
        let mut l = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Files(f), "enUS"))));
        l.set_player(1);
        l
    }

    /// The character's complete normal-quality Cap: in the bag at column `x` (`body_loc` 0) or worn at `body_loc`;
    /// item level 30, defense 3, durability `current` of 12, an empty stat list.
    fn own_cap(l: &mut LiveItems, id: u32, body_loc: u32, x: u32, current: u32) {
        let (mode, page, action) = if body_loc == 0 { (0, 1, ItemAction::PutInContainer) } else { (1, 0, ItemAction::Equip) };
        let mut w = Bits::default();
        w.put(ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED, 32).put(101, 10).put(mode, 3).put(body_loc, 4).put(x, 4).put(0, 4).put(page, 3);
        w.put(u32::from_le_bytes(*b"cap "), 32).put(0, 3).put(30, 7).put(2, 4).put(0, 1).put(0, 1);
        w.put(3 + 10, 11).put(12, 8).put(current, 9).put(511, 9);
        let bits = d2_items::items::decode_item_bits(&w.bytes);
        l.apply(&crate::live_items::tests::owned(action, id, (0, 1), bits));
    }

    /// The successful single-item repair through the real item store (catalog-decoded durability), then the original
    /// answer, refusal and store-close handling for it.
    #[test]
    fn repair_through_the_real_item_store() {
        let (mut l, mut s, mut desk) = (catalog_items(), MerchantStock::new(), TradeDesk::new());
        own_cap(&mut l, 50, 0, 1, 5);
        own_cap(&mut l, 51, 1, 0, 0); // worn on the head, broken (0 of 12)
        own_cap(&mut l, 52, 0, 4, 12); // full
        let decoded = |id| matches!(l.get(id).map(|i| &i.tail), Some(InstanceTail::Decoded { .. }));
        assert!(decoded(50) && decoded(51) && decoded(52), "the authored catalog decodes the fields after the name");
        s.open(NPC, StoreMode::Trade);
        s.set_repair(true);
        let open = store_open(&s);
        let f = TradeFacts { stock: &s, items: &l, gold: Some(0), bank: Some(0) };
        let bag = Location::Bag { column: 1, row: 0 };
        let bag_repair = desk.repair(NPC, 50, bag, &f).unwrap();
        assert_eq!(bag_repair, TradeCommand::Repair { npc: NPC, item: 50, item_mode: ITEM_MODE_STORED, durability: 5 }, "no gold check");
        let worn = desk.repair(NPC, 51, Location::Equipment(1), &f).unwrap();
        assert_eq!(worn, TradeCommand::Repair { npc: NPC, item: 51, item_mode: ITEM_MODE_EQUIPPED, durability: 0 });
        assert_eq!(desk.repair(NPC, 51, bag, &f), Err(TradeRefused::NotOwnAt), "not where it was clicked");
        assert!(matches!(desk.repair(NPC, 52, Location::Bag { column: 4, row: 0 }, &f), Err(TradeRefused::Unresolved(_))), "full is not confirmed");

        // the original lifecycle: waiting box, one request per store open, the repaired answer ends it silently
        desk.sent(bag_repair, s.opens(), 0);
        assert_eq!((desk.notice(open), desk.pending_item(open)), (Some(TradeNotice::Waiting { item: Some(50) }), Some(50)));
        assert_eq!(desk.repair(NPC, 51, Location::Equipment(1), &f), Err(TradeRefused::Pending(bag_repair)));
        let done = desk.on_result(&result(1, RESULT_REPAIRED, 50), open);
        assert!(matches!(done[..], [TradeCompletion { command, current: true, end: TradeEnd::Answered { outcome: TradeOutcome::Repaired, .. }, .. }] if command == bag_repair));
        assert_eq!(desk.notice(open), None);

        // a refusal shows its original wording
        desk.sent(worn, s.opens(), 10);
        desk.on_result(&result(0, 12, u32::MAX), open);
        assert_eq!(desk.notice(open).map(|n| n.text()), Some("@TransactionResults10"));
        assert!(desk.dismiss(open));

        // the store closes while a repair waits: the late answer settles it as stale and the reopened store is clean
        desk.sent(worn, s.opens(), 20);
        s.close();
        s.open(NPC, StoreMode::Trade);
        s.set_repair(true);
        let now = store_open(&s);
        assert_eq!(desk.notice(now), None);
        let done = desk.on_result(&result(0, 12, u32::MAX), now);
        assert!(matches!(done[..], [TradeCompletion { command, current: false, end: TradeEnd::Answered { outcome: TradeOutcome::Refused(12), .. }, .. }] if command == worn));
        assert_eq!(desk.notice(now), None, "a late refusal of a closed store shows nothing");
        // and the deadline ends an unanswered repair
        let f = TradeFacts { stock: &s, items: &l, gold: None, bank: None };
        let again = desk.repair(NPC, 51, Location::Equipment(1), &f).unwrap();
        desk.sent(again, s.opens(), 100);
        assert!(matches!(desk.tick(100 + TRADE_TIMEOUT_MS, now)[..], [TradeCompletion { end: TradeEnd::TimedOut, .. }]));
    }

    #[test]
    fn cain_identify_does_not_freeze_future_vendor_refusals_and_fast_confirm_bounds_waits() {
        let mut s = MerchantStock::new();
        let mut desk = TradeDesk::new();
        // Calling Cain Identify earlier in the session previously set `other_service_may_reply = true` forever.
        desk.note_npc_service_write(&ClientMessage::CainIdentify(d2_gs::d2gs_messages::c2s::CainIdentify { npc_id: 99 }));
        s.open(NPC, StoreMode::Trade);
        let open = store_open(&s);
        let buy = TradeCommand::Buy { npc: NPC, item: 42, gamble: false, item_mode: ITEM_MODE_STORED, cost: 500, multibuy: false };
        desk.sent_with(buy, s.opens(), 100, true);
        // Server answers with a generic 0x2A refusal (e.g. 12 = Not Enough Gold): must settle immediately!
        let done = desk.on_connected_result(&result(0, 12, u32::MAX), open);
        assert_eq!(done.len(), 1, "vendor refusal after Cain Identify must settle immediately");
        assert!(matches!(done[0].end, TradeEnd::Answered { outcome: TradeOutcome::Refused(12), .. }));
        assert!(desk.pending().is_none());

        // A silent refusal expires in VENDOR_CONFIRM_TIMEOUT_MS (4 s) instead of 60 s.
        desk.sent_with(buy, s.opens(), 1_000, true);
        assert!(desk.tick_with(1_000 + VENDOR_CONFIRM_TIMEOUT_MS - 1, open, true).is_empty());
        let timed = desk.tick_with(1_000 + VENDOR_CONFIRM_TIMEOUT_MS, open, true);
        assert_eq!(timed.len(), 1);
        assert!(matches!(timed[0].end, TradeEnd::TimedOut));

        // Multibuy quiet tail clears after MULTIBUY_FAST_QUIET_MS (150 ms).
        let multi = TradeCommand::Buy { npc: NPC, item: 43, gamble: false, item_mode: ITEM_MODE_STORED, cost: 50, multibuy: true };
        desk.sent_with(multi, s.opens(), 6_000, true);
        assert_eq!(desk.on_connected_result(&result(4, RESULT_BOUGHT, 43), open).len(), 1);
        assert!(desk.tick_with(6_050, open, true).is_empty());
        assert!(desk.tick_with(6_050 + MULTIBUY_FAST_QUIET_MS - 1, open, true).is_empty());
        assert!(desk.tick_with(6_050 + MULTIBUY_FAST_QUIET_MS, open, true).is_empty());
        assert!(desk.multibuy_tail.is_none());
    }

    #[test]
    fn quest_sell_guard_and_shift_rmb_full_belt_or_low_gold_refusal() {
        let mut l = multibuy_catalog_items();
        let mut s = MerchantStock::new();
        let mut desk = TradeDesk::new();
        s.open(NPC, StoreMode::Trade);
        let opened = s.opens();
        // Add a Horadric Cube ("box") in player's bag at (2, 0).
        let mut cube_pkt = packet(ItemAction::PutInContainer, 77, ItemMode::Stored, Some(InvPage::Inventory), 2, 0);
        cube_pkt.item.base = Some(ItemBase::Code(WireCode(*b"box ")));
        l.apply(&cube_pkt);
        assert!(is_unsellable_quest_item_code("box"));
        assert!(is_unsellable_quest_item_code("hst"));
        assert!(is_unsellable_quest_item_code("mss"));
        assert!(!is_unsellable_quest_item_code("hp1"));

        let f = TradeFacts { stock: &s, items: &l, gold: Some(500), bank: Some(0) };
        let res = desk.request_sell(NPC, opened, 77, Location::Bag { column: 2, row: 0 }, &f);
        assert_eq!(res, Err(TradeRefused::UnsellableQuestItem));
        assert_eq!(desk.notice(Some(opened)).map(|n| n.text()), Some("@TransactionResults9"));
        assert!(desk.dismiss(Some(opened)));

        // Shift+RMB buy potion when belt is full (no belt equipped => 4 slots 0..4 all occupied).
        for slot in 0..4u8 {
            let mut p = packet(ItemAction::PutInBelt, 200 + u32::from(slot), ItemMode::InBelt, None, slot, 0);
            p.item.base = Some(ItemBase::Code(WireCode(*b"hp1 ")));
            l.apply(&p);
        }
        assert!(l.belt_slots_full());
        let mut pot_shop = packet(ItemAction::AddToShop, 10, ItemMode::Stored, Some(InvPage::Inventory), 2, 3);
        pot_shop.item.base = Some(ItemBase::Code(WireCode(*b"hp1 ")));
        feed(&mut l, &mut s, pot_shop);
        let page = s.get(10).unwrap().page;
        let f_full = TradeFacts { stock: &s, items: &l, gold: Some(500), bank: Some(0) };
        assert_eq!(
            desk.request_buy(NPC, opened, 10, page, Some(25), true, &f_full),
            Err(TradeRefused::MultibuyAlreadyFull),
            "Shift+RMB on potion when belt is already full refuses cleanly"
        );
        assert_eq!(desk.notice(Some(opened)).map(|n| n.text()), Some("@TransactionResults4"));
        assert!(desk.dismiss(Some(opened)));

        // Insufficient gold sets a clean dismissable refusal notice without sending a packet.
        let f_poor = TradeFacts { stock: &s, items: &l, gold: Some(10), bank: Some(5) };
        assert_eq!(
            desk.request_buy(NPC, opened, 10, page, Some(50), true, &f_poor),
            Err(TradeRefused::NotEnoughGold { price: 50, gold: 15 })
        );
        assert_eq!(desk.notice(Some(opened)).map(|n| n.text()), Some("@TransactionResults10"));
    }

    #[test]
    fn repair_all_and_gamble_refresh_state_guards_enforce_cooldown_mode_and_cursor() {
        let mut l = multibuy_catalog_items();
        let mut s = MerchantStock::new();
        let mut desk = TradeDesk::new();

        // Repair All requires a smith and enforces the 2,000 ms click gate.
        s.open(NPC, StoreMode::Trade);
        {
            let f = TradeFacts { stock: &s, items: &l, gold: Some(1000), bank: Some(0) };
            assert_eq!(desk.request_repair_all_clicked(NPC, 5_000, &f), Err(TradeRefused::NotSmith));
        }
        s.set_repair(true);
        let cmd = {
            let f = TradeFacts { stock: &s, items: &l, gold: Some(1000), bank: Some(0) };
            desk.request_repair_all_clicked(NPC, 5_000, &f).unwrap()
        };
        assert_eq!(cmd, TradeCommand::RepairAll { npc: NPC });
        desk.sent(cmd, s.opens(), 5_000);
        // Settle the pending Repair All so only the 2,000 ms click gate guards the next click.
        desk.on_result(&result(1, RESULT_REPAIRED, u32::MAX), store_open(&s));
        {
            let f = TradeFacts { stock: &s, items: &l, gold: Some(1000), bank: Some(0) };
            assert_eq!(desk.request_repair_all_clicked(NPC, 6_999, &f), Err(TradeRefused::ClickGate));
            assert_eq!(desk.request_repair_all_clicked(NPC, 7_000, &f), Ok(cmd));
            // Gamble Refresh guard: refuses Trade store, pending transaction, busy cursor, and cooldown.
            assert_eq!(desk.can_refresh_gamble(NPC, 10_000, &f), Err(TradeRefused::GambleStore));
        }
        s.open(NPC, StoreMode::Gamble);
        let fg = TradeFacts { stock: &s, items: &l, gold: Some(50_000), bank: Some(0) };
        assert_eq!(desk.can_refresh_gamble(NPC, 10_000, &fg), Ok(()));
        desk.note_gamble_refresh(10_000);
        assert_eq!(desk.can_refresh_gamble(NPC, 10_000 + GAMBLE_REFRESH_COOLDOWN_MS - 1, &fg), Err(TradeRefused::ClickGate));
        assert_eq!(desk.can_refresh_gamble(NPC, 10_000 + GAMBLE_REFRESH_COOLDOWN_MS, &fg), Ok(()));
        desk.clear_gamble_refresh();

        // Busy cursor blocks Gamble Refresh.
        let mut held = packet(ItemAction::ToCursor, 88, ItemMode::OnCursor, None, 0, 0);
        held.item.base = Some(ItemBase::Code(WireCode(*b"hp1 ")));
        l.apply(&held);
        let fg_busy = TradeFacts { stock: &s, items: &l, gold: Some(50_000), bank: Some(0) };
        assert_eq!(desk.can_refresh_gamble(NPC, 12_000, &fg_busy), Err(TradeRefused::CursorBusy));
        l.remove(88);

        // Pending transaction also blocks Gamble Refresh until settled.
        let mut gamble_pot = packet(ItemAction::AddToShop, 15, ItemMode::Stored, Some(InvPage::Inventory), 0, 0);
        gamble_pot.item.base = Some(ItemBase::Code(WireCode(*b"hp1 ")));
        feed(&mut l, &mut s, gamble_pot);
        let page = s.get(15).unwrap().page;
        let fg_clean = TradeFacts { stock: &s, items: &l, gold: Some(50_000), bank: Some(0) };
        let gbuy = desk.buy_form(NPC, 15, page, Some(1000), false, &fg_clean).unwrap();
        desk.sent(gbuy, s.opens(), 12_000);
        assert_eq!(desk.can_refresh_gamble(NPC, 12_100, &fg_clean), Err(TradeRefused::Pending(gbuy)));
        desk.on_result(&result(4, RESULT_BOUGHT, 15), store_open(&s));
        assert_eq!(desk.can_refresh_gamble(NPC, 12_200, &fg_clean), Ok(()));
    }

    #[test]
    fn shift_right_click_fill_belt_and_tome_math_covers_tiers_columns_and_gold() {
        // Belt tier capacities: no belt = 4, Sash/Light = 8, Belt/Heavy = 12, Plated/Exceptional/Elite = 16.
        assert_eq!(belt_capacity_for_code(None), Some(4));
        assert_eq!(belt_capacity_for_code(Some("lbl")), Some(8));
        assert_eq!(belt_capacity_for_code(Some("vbl")), Some(8));
        assert_eq!(belt_capacity_for_code(Some("mbl")), Some(12));
        assert_eq!(belt_capacity_for_code(Some("tbl")), Some(12));
        for code in ["hbl", "zlb", "zvb", "zmb", "ztb", "zhb", "ulc", "uvc", "umc", "utc", "uhc"] {
            assert_eq!(belt_capacity_for_code(Some(code)), Some(16), "belt {code}");
        }
        assert_eq!(belt_capacity_for_code(Some("unknown")), None);

        // Equip a Plated Belt (16 slots = 4 rows x 4 cols).
        let mut l = LiveItems::new(None);
        l.set_player(1);
        let equip_belt = |l: &mut LiveItems, id: u32, code: &[u8; 4]| {
            let bits = ItemBits {
                flags: Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::ITEM)),
                format: Some(101),
                mode: Some(ItemMode::Equip),
                location: Some(ItemLocation::Stored { body_loc: BodyLoc::Belt, x: 0, y: 0, page: None }),
                base: Some(ItemBase::Code(WireCode(*code))),
                stop: Some(ItemStop::Tables),
                ..ItemBits::default()
            };
            l.apply(&crate::live_items::tests::owned(ItemAction::Equip, id, (0, 1), bits));
        };
        let put_belt = |l: &mut LiveItems, id: u32, slot: u8, code: &[u8; 4]| {
            let mut p = packet(ItemAction::PutInBelt, id, ItemMode::InBelt, None, slot, 0);
            p.item.base = Some(ItemBase::Code(WireCode(*code)));
            l.apply(&p);
        };
        equip_belt(&mut l, 1, b"hbl ");
        assert_eq!(belt_fill_needed(&l, "hp1"), Some(16), "empty 4-row belt takes 16 healing potions");

        // Col 0: 2 healing pots (2 empty left); Col 1: 1 mana pot (3 empty left); Col 2: 1 rejuv (3 empty left); Col 3: empty (4 empty).
        put_belt(&mut l, 10, 0, b"hp1 ");
        put_belt(&mut l, 11, 4, b"hp5 ");
        put_belt(&mut l, 12, 1, b"mp1 ");
        put_belt(&mut l, 13, 2, b"rvl ");
        // Healing fills col 0 (2 slots) + empty col 3 (4 slots) = 6 slots!
        assert_eq!(belt_fill_needed(&l, "hp3"), Some(6));
        // Mana fills col 1 (3 slots) + empty col 3 (4 slots) = 7 slots!
        assert_eq!(belt_fill_needed(&l, "mp4"), Some(7));
        // Stamina fills only empty col 3 (4 slots)!
        assert_eq!(belt_fill_needed(&l, "vps"), Some(4));
        // Clamped by gold: 6 needed at 50g each, with 120g carried + 100g stash = 220g -> 4 affordable!
        assert_eq!(affordable_count(120, 100, 50), 4);
        assert_eq!(affordable_count(120, 100, 0), 0);
        assert_eq!(multibuy_fill_count(&l, "hp3", 50, 120, 100), Some(4));
        assert_eq!(multibuy_fill_count(&l, "hp3", 50, 500, 0), Some(6));

        // Tome fill math across multiple carried bag tomes (`tbk` & `ibk`):
        let add_tome = |l: &mut LiveItems, id: u32, code: &[u8; 4], x: u8, qty: u16| {
            let mut p = packet(ItemAction::PutInContainer, id, ItemMode::Stored, Some(InvPage::Inventory), x, 0);
            p.item.base = Some(ItemBase::Code(WireCode(*code)));
            l.apply(&p);
            let mut item = l.get(id).unwrap().clone();
            let mut tail = d2_items::items::ItemTail::default();
            tail.quantity = d2_items::items::TailField::Value(qty);
            item.tail = InstanceTail::Decoded { item_level: 1, sockets_filled: 0, tail, stats: Default::default() };
            l.insert_for_test(item);
        };
        assert_eq!(tome_fill_needed(&l, "tbk"), None, "no tome carried");
        add_tome(&mut l, 20, b"tbk ", 0, 14); // needs 6
        add_tome(&mut l, 21, b"tbk ", 2, 20); // full (needs 0)
        add_tome(&mut l, 22, b"ibk ", 4, 17); // needs 3
        assert_eq!(tome_fill_needed(&l, "tbk"), Some(6));
        assert_eq!(tome_fill_needed(&l, "ibk"), Some(3));
        assert_eq!(multibuy_fill_count(&l, "tsc", 100, 350, 100), Some(4), "450g buys 4 of 6 needed TP scrolls");
        assert_eq!(multibuy_fill_count(&l, "isc", 100, 500, 0), Some(3), "500g fills all 3 missing ID scrolls");
        // Fill the first TP tome to 20 -> 0 scrolls needed.
        add_tome(&mut l, 20, b"tbk ", 0, 20);
        assert_eq!(tome_fill_needed(&l, "tbk"), Some(0));
        assert_eq!(multibuy_fill_count(&l, "tsc", 100, 5000, 0), Some(0));
    }
}
