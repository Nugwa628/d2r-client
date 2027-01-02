//! The NPC shop, presenter side: shows the shared `d2r_ui::vendor_panel` (ui note FROM-ui-vendor-panel)
//! while the snapshot carries a server-confirmed shop ([`super::VendorView`]), and turns its clicks into
//! [`super::Action`] requests for the game state owner. It decides no stock, price, purchase, sale or repair.
//!
//! Rules:
//! - Open state comes only from the snapshot: the game state owner publishes the view while it holds a confirmed NPC
//!   trade or gamble interaction, with the store items the server added (0x9C `AddToShop`), joined in play from
//!   `crate::merchant_view` ([`super::vendor_of`]). The NPC open (client 0x38) belongs to the NPC menu owner; no key
//!   opens it.
//! - Art, tabs, buttons, grid and gold box are the installed `vendorpanellayouthd.json` (one file for Classic and
//!   Expansion, ui SOURCE). Only published facts are drawn: store items whose store page the owner confirmed, the
//!   title when given, the stash gold (`STAT_GOLDBANK`) when given, prices only when the owner gives them (no price
//!   line otherwise). The store grid is the server's 10 x 10 (`SERVER_GRID`, installed inventory.txt "Monster").
//! - It takes the left panel's place (`PanelKind::Vendor`, installed priority 5) and opens the inventory beside it,
//!   as the stash does (HYPOTHESIS). Closing the inventory closes it (HYPOTHESIS, the stash pairing).
//! - Close button, Esc, Clear Screen, closing the inventory or another left panel close it locally until the next
//!   server open ([`super::VendorView::opened`]) or until the snapshot drops the shop. A local close asks for
//!   [`super::Action::CloseVendor`] once per open (the owner ends the NPC interaction). Esc and Clear Screen use the
//!   panel's own `dismiss`, which does nothing while a modal blocks it.
//! - Right click on a store item of the selected tab asks for [`super::Action::VendorBuy`]; Ctrl + left click on a
//!   bag item asks for [`super::Action::VendorSell`] while the window blocks the inventory panel's own input
//!   (`takes_inventory_clicks`). Repair All and Refresh ask for their actions; Repair enters the smith's repair cursor
//!   (classes [`super::vendor_repair`]: a click on an own bag or worn item, then Yes, asks for
//!   [`super::Action::VendorRepairItem`]). Each one is a request:
//!   nothing changes until the server's packets say so. Their command fields are UNRESOLVED (ui note), so the
//!   owner holds them until it has read the server handlers. Tabs are local.
//! - vendor-drop-sell: a left press anywhere on the store or gamble panel while the character's confirmed server
//!   cursor item is carried asks for [`super::Action::VendorSellCursor`] at once, without the verify dialog (classic
//!   store-grid drop, `crate::merchant_trade` module note, cursor sale). The item leaves the cursor only with the
//!   server's 0x42; meanwhile the press and its release buy nothing. Items reach the server cursor from the bag (the
//!   window's fast pick while the shop is open), the belt and the body.
//! - The drop gold dialog blocks it (shared dialog HYPOTHESIS, as for the stash).
//! - The item tooltip appends `tooltip_appenders`: the price line only with the owner's price, then the action line
//!   ("Right Click to Buy" / "Ctrl + Left Click to Sell"); drawn in the default tooltip colour (HYPOTHESIS).
//! - Transactions come only from the merchant transaction owner ([`super::VendorView::notice`],
//!   `crate::merchant_trade::TradeNotice` of the current store open):
//!   - Pending: the waiting buy / sell item goes to `VendorPanel::set_pending` every frame, so the panel offers no
//!     second request for it. Tabs are local panel state and never touch it: a tab change keeps the transaction and
//!     its pending item (only a new server open clears the panel's copy, and the owner republishes it).
//!   - Text: the owner's installed `ui` string key (`TransactionResults1` "Waiting for confirmation of
//!     transaction...", or the refusal's `TransactionResultsN` by ui `message_key`), resolved from the installed
//!     strings, drawn in the installed `ConfirmationModal` frame and `Prompt` (`confirmationmodalhd.json`, ui
//!     `transaction::ConfirmLayout`, anchor 0.5 / 0.5).
//!   - The waiting box blocks the shop, inventory and stash, including hotkeys and hovers. It has no buttons.
//!     Enter and Esc do nothing. The owner times out a request if the server never replies.
//!   - The refusal box is modal: it blocks the shop, the inventory and the stash, takes the keys (Enter / Esc
//!     dismiss it; Esc does not close the shop), and its one button sits in the modal's `Dismiss` slot. The button
//!     uses the installed `dismissablemodalhd.json` `Dismiss` `textString` when available. Otherwise it uses the
//!     project's one-button message acknowledgement (retail refusal wording unconfirmed). A dismissal asks for
//!     [`super::Action::DismissTradeNotice`] once per refusal serial.
//!   - A local buy refusal for an unavailable price uses the same refusal box with the installed generic wording.
//!     It belongs to the store open that was clicked, with no pending item or server result.
//!   - Without the installed modal layout no box is drawn and nothing blocks; each notice is traced once.
//!   - Right-click Buy and Ctrl + left-click Sell send immediately. Left-click Buy opens a confirmation dialog
//!     ([`super::vendor_buy_verify`], D2R parity unconfirmed). Repair always asks for confirmation
//!     ([`super::vendor_repair`]). Both dialogs block the underlying panels.

use d2r_ui::assets::{Assets, UiMode};
use d2r_ui::draw::Rect;
use d2r_ui::text::{HAlign, VAlign};
use d2r_ui::ui::id;
use d2r_ui::vendor_panel::transaction::{ConfirmLayout, VerifyKeys};
use d2r_ui::inventory::Inventory;
use d2r_ui::inventory_layout::InventoryLayout;
use d2r_ui::ui::{Input, Ui};
use d2r_ui::vendor_panel::{
    tooltip_appenders, Appender, StoreItem, VendorAction, VendorFrame, VendorHover, VendorInput, VendorLayout, VendorPanel, SERVER_GRID,
};

use crate::merchant_trade::TradeNotice;

use super::model::{panel_item_for, socket_pictures_for};
use super::vendor_buy_verify::BuyVerify;
use super::vendor_repair::RepairCursor;
use super::{Action, ItemView, VendorView};

/// Cooldown (ms) before a Gamble Refresh button click in the same store open can fire again
/// if a server reopen has not yet arrived (guards against rapid double-click spam).
pub const GAMBLE_REFRESH_COOLDOWN_MS: u64 = 1_500;

/// The installed one-button message box whose `Dismiss` label the refusal box borrows (module note).
const DISMISSABLE_LAYOUT: &str = "dismissablemodalhd.json";

fn load_dismiss_label(assets: &Assets) -> Option<String> {
    let tree = d2r_ui::inventory_layout::merged(assets, DISMISSABLE_LAYOUT, 0);
    let fields = d2r_ui::jsonc::fields(&tree, &assets.profile, "Dismiss");
    let explicit = fields.as_ref().and_then(|f| f.get("textString")?.as_str());
    let label = choose_dismiss_label(assets, explicit);
    if label.is_none() {
        eprintln!("d2r-client presentation: no installed refusal label or localized acknowledgement");
    }
    label
}

fn choose_dismiss_label(assets: &Assets, explicit: Option<&str>) -> Option<String> {
    // Assets::text would display an unknown key verbatim. Check the table before accepting it.
    let message = d2r_ui::frontend::modal::Modal::message("");
    explicit.into_iter()
        .chain([message.confirm.as_str(), "@ok"])
        .find(|label| {
            let body = label.trim_start_matches(' ');
            match body.strip_prefix('@') {
                Some(key) => assets.strings.get(key).is_some_and(|text| !text.trim().is_empty()),
                None => !body.trim().is_empty() && !body.starts_with('$'),
            }
        })
        .map(str::to_owned)
}

/// A newly published store must be drawn before it accepts a press. An old held press
/// stays blocked through its release; a new press can take over after the first draw.
#[derive(Default)]
enum OpeningInput {
    FirstDraw,
    OldPress,
    #[default]
    Ready,
}

impl OpeningInput {
    fn blocks(&mut self, input: &Input) -> bool {
        match self {
            Self::Ready => false,
            Self::OldPress if input.pressed => {
                *self = Self::Ready;
                false
            }
            Self::FirstDraw | Self::OldPress => {
                *self = if input.down { Self::OldPress } else { Self::Ready };
                true
            }
        }
    }
}

/// A bag widget identifies an item by ID, which can be reused during a click.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SaleRecipient {
    actor: crate::monster_view::ActorKey,
    opened: u32,
    item_id: u32,
    spawn: u32,
}

impl SaleRecipient {
    fn from_offer(view: &VendorView, item_id: u32) -> Option<Self> {
        let offer = view.trade_offer.as_ref()?;
        let &(_, spawn) = offer.items.iter().find(|(id, _)| *id == item_id)?;
        Some(Self { actor: offer.actor, opened: view.opened, item_id, spawn })
    }
}

/// The window's shop state (module note).
#[derive(Default)]
pub struct VendorPresenter {
    /// None: the installed layout could not be read (logged); the shop stays closed.
    layout: Option<VendorLayout>,
    sale_press: Option<SaleRecipient>,
    panel: VendorPanel,
    shown: Option<(u32, u32)>,
    opening_input: OpeningInput,
    opening_blocked: bool,
    /// The server open the user closed locally; None once the snapshot drops the shop.
    dismissed: Option<u32>,
    /// This frame's requests (and those of the keys since the last frame) for the game state owner.
    requests: Vec<Action>,
    /// The installed `ConfirmationModal` for the transaction box; None: not read (logged), no box is drawn.
    confirm: Option<ConfirmLayout>,
    /// The refusal box's button label (installed `@Key` or text, module note); None: unresolved, no label.
    dismiss_label: Option<String>,
    /// The refusal serial the user dismissed locally (one request per refusal).
    notice_dismissed: Option<u32>,
    /// The box drawn last frame (the window's covered areas).
    notice_rect: Option<Rect>,
    /// The last notice traced.
    traced: Option<TradeNotice>,
    /// classes: the smith's repair cursor and its verify dialog ([`super::vendor_repair`]).
    repair: RepairCursor,
    /// The Buy verify dialog of a left click on a store item ([`super::vendor_buy_verify`]).
    buy_verify: BuyVerify,
    /// presentation-client: the verify dialog opened in this frame's `draw` (a pick). `draw_notice` then leaves it
    /// undrawn for this frame, so the press and release that picked the item cannot also be its Yes: only a click on
    /// the displayed dialog confirms (ui `Ui::interact` clicks on a release; a fast click delivers both in one frame).
    repair_picked: bool,
    /// presentation-client: picked in `draw` and not drawn yet; Enter is then not its Yes (`modal_key`; Esc stays No).
    repair_unshown: bool,
    /// The character's confirmed server cursor item (the window sets it every frame).
    server_cursor: Option<u32>,
    /// A local inventory selection can precede confirmation. It cannot authorize a sale.
    local_carry: bool,
    /// A carried press blocks purchases through release, even if no sale was queued.
    drop_press: bool,
    /// Gamble refresh already requested for `(opened, at)`: blocks double-clicks until reopen or cooldown expiry.
    refresh_sent: Option<(u32, std::time::Instant)>,
    external_refresh_pending: bool,
}

/// The hovered item's shop lines (module note).
#[derive(Default)]
pub struct VendorTip<'v> {
    /// The hovered store item.
    pub store: Option<&'v ItemView>,
    /// The hovered bag item id (the inventory panel reports no hover while Ctrl blocks it).
    pub bag: Option<u32>,
    /// The item the lines belong to.
    pub id: Option<u32>,
    pub lines: Vec<Appender>,
}

impl VendorPresenter {
    pub fn load(assets: &Assets) -> Self {
        Self::load_for(assets, UiMode::Hd)
    }

    pub fn load_for(assets: &Assets, mode: UiMode) -> Self {
        let layout = VendorLayout::load_for(assets, mode).map_err(|e| eprintln!("d2r-client presentation: vendor layout not read: {e}")).ok();
        let confirm = ConfirmLayout::load(assets).map_err(|e| eprintln!("d2r-client presentation: vendor confirm layout not read: {e}")).ok();
        let dismiss_label = load_dismiss_label(assets);
        Self { layout, confirm, dismiss_label, ..Self::default() }
    }

    /// Reload Vendor panel & confirmation modal layouts live when Large Font Mode toggles.
    pub fn reload_layouts(&mut self, assets: &Assets) {
        self.reload_layouts_for(assets, UiMode::Hd);
    }

    pub fn reload_layouts_for(&mut self, assets: &Assets, mode: UiMode) {
        if let Ok(layout) = VendorLayout::load_for(assets, mode) {
            self.layout = Some(layout);
        }
        if let Ok(confirm) = ConfirmLayout::load(assets) {
            self.confirm = Some(confirm);
        }
        if let Some(label) = load_dismiss_label(assets) {
            self.dismiss_label = Some(label);
        }
    }

    pub fn has_footer_refresh_button(&self, view: Option<&VendorView>) -> bool {
        let (Some(layout), Some(v)) = (self.layout.as_ref(), view) else { return false };
        layout.footer_refresh_button(v.mode).is_some()
    }

    pub fn set_external_refresh_pending(&mut self, pending: bool) {
        self.external_refresh_pending = pending;
    }

    pub fn is_open(&self) -> bool {
        self.panel.is_open()
    }

    /// true while the smith's single-item Repair cursor is active (pre-verify).
    pub fn repair_active(&self) -> bool {
        self.panel.is_open() && self.repair.active() && !self.repair.verifying()
    }

    /// True while a vendor confirmation modal (Repair or Buy verify) is open.
    pub fn verifying(&self) -> bool {
        self.repair.verifying() || self.buy_verify.verifying()
    }

    /// True when the last drawn vendor frame hovered a store item.
    pub fn hovered_store(&self) -> bool {
        self.panel.is_open() && matches!(self.panel.hovered(), Some(d2r_ui::vendor_panel::VendorHover::Store { .. }))
    }

    /// True when the last drawn vendor frame hovered a sellable inventory bag item.
    pub fn hovered_inventory(&self) -> bool {
        self.panel.is_open() && matches!(self.panel.hovered(), Some(d2r_ui::vendor_panel::VendorHover::Inventory { .. }))
    }

    /// Follow the confirmed act palette for vendor store cell fills.
    pub fn follow_act_palette(&mut self, assets: &Assets, act: Option<u8>) {
        self.panel.follow_act_palette(assets, act);
    }

    /// Store items drawn with the unusable crimson backdrop this frame.
    pub fn set_red_items(&mut self, ids: Vec<u32>) {
        self.panel.set_red_items(ids);
    }

    /// Per-item ethereal translucency and quantity badges for store items this frame.
    pub fn set_item_visuals(&mut self, visuals: d2r_ui::inventory::ItemVisuals) {
        self.panel.set_item_visuals(visuals);
    }

    /// exits the smith's single-item Repair cursor cleanly (e.g. on Escape) without closing the shop.
    pub fn cancel_repair(&mut self) -> bool {
        if self.repair_active() {
            self.repair.leave();
            true
        } else {
            false
        }
    }

    /// Round 40 (`--test-drivers`-only): select vendor tab `tab` (0=Armor, 1=Weapons, 2=Misc).
    pub fn select_tab(&mut self, tab: usize, view: Option<&VendorView>) -> bool {
        let Some(v) = self.shown_view(view) else { return false };
        self.panel.select_tab(tab, v.available.unwrap_or([true; 4]))
    }

    /// Round 40 (`--test-drivers`-only): toggle single-item Repair cursor on a smith.
    pub fn trigger_repair(&mut self, view: Option<&VendorView>) -> bool {
        let Some(v) = self.shown_view(view) else { return false };
        let drawable = self.confirm.is_some();
        self.repair.press(v, drawable)
    }

    /// Follows the snapshot (module note). True when a server open shows the panel this frame.
    pub fn follow(&mut self, view: Option<&VendorView>) -> bool {
        if view.is_none() {
            self.dismissed = None;
        }
        let next = view
            .filter(|v| self.layout.is_some() && self.dismissed != Some(v.opened))
            .map(|v| (v.npc, v.opened));
        if next == self.shown {
            self.repair.follow(view, self.panel.is_open());
            self.buy_verify.follow(view, self.panel.is_open());
            return false;
        }
        self.follow_open(next);
        next.is_some()
    }

    fn follow_open(&mut self, shown: Option<(u32, u32)>) {
        self.drop_press = false;
        self.sale_press = None;
        self.shown = shown;
        self.panel.set_open(shown.is_some());
        self.opening_input = if shown.is_some() { OpeningInput::FirstDraw } else { OpeningInput::Ready };
        self.opening_blocked = false;
        self.notice_rect = None;
        self.notice_dismissed = None;
        self.traced = None;
        self.repair.leave();
        self.buy_verify.leave();
        self.repair_picked = false;
        self.repair_unshown = false;
        self.refresh_sent = None;
    }

    fn refresh_in_flight(&self, opened: u32, now: std::time::Instant) -> bool {
        self.refresh_sent.is_some_and(|(sent_open, at)| {
            sent_open == opened && now.saturating_duration_since(at) < std::time::Duration::from_millis(GAMBLE_REFRESH_COOLDOWN_MS)
        })
    }

    fn shown_view<'v>(&self, view: Option<&'v VendorView>) -> Option<&'v VendorView> {
        view.filter(|v| self.shown == Some((v.npc, v.opened)))
    }

    /// The shown refusal of the view, unless dismissed locally.
    fn refusal(&self, view: Option<&VendorView>) -> Option<(u32, u32, u32)> {
        let v = self.shown_view(view)?;
        let serial = v.notice?.refusal_serial()?;
        (self.notice_dismissed != Some(serial)).then_some((v.npc, v.opened, serial))
    }

    /// True while the refusal box, the waiting box or the repair verify dialog is drawn: each is modal (module note).
    pub fn notice_modal(&self, view: Option<&VendorView>) -> bool {
        self.confirm.is_some() && self.shown_view(view).is_some()
            && (self.refusal(view).is_some() || self.waiting(view) || self.repair.verifying() || self.buy_verify.verifying())
    }

    /// classes: a request of the shown store waits (the waiting box, module note).
    fn waiting(&self, view: Option<&VendorView>) -> bool {
        view.filter(|_| self.panel.is_open()).is_some_and(|v| matches!(v.notice, Some(TradeNotice::Waiting { .. })))
    }

    /// classes: Enter / Esc while a modal box is shown (the window's key path): the repair verify dialog's Yes /
    /// No, else the refusal box's dismissal; the waiting box takes them and does nothing.
    pub fn modal_key(&mut self, view: Option<&VendorView>, keys: VerifyKeys) {
        let Some(v) = self.shown_view(view) else { return };
        if self.repair.verifying() {
            // presentation-client: Yes only for the displayed dialog (field note)
            let keys = VerifyKeys { enter: keys.enter && !self.repair_unshown, ..keys };
            self.requests.extend(self.repair.keys(keys, Some(v)));
        } else if self.buy_verify.verifying() {
            // As the repair dialog, Yes only once the dialog was displayed
            let keys = VerifyKeys { enter: keys.enter && !self.repair_unshown, ..keys };
            self.requests.extend(self.buy_verify.keys(keys, Some(v)));
        } else if keys.enter || keys.escape {
            self.dismiss_notice(view);
        }
    }

    /// Keep the on-demand window drawing until the repair confirmation has had a frame.
    pub fn needs_repair_redraw(&self) -> bool {
        self.repair_unshown && (self.repair.verifying() || self.buy_verify.verifying())
    }

    /// The refusal box's button, Enter or Esc: one dismissal request per refusal; the shop stays open.
    pub(super) fn dismiss_notice(&mut self, view: Option<&VendorView>) {
        if let Some((npc, opened, serial)) = self.refusal(view) {
            self.requests.push(Action::DismissTradeNotice { npc, opened, serial });
            self.notice_dismissed = Some(serial);
        }
    }

    /// The transaction box drawn last frame.
    pub fn notice_bounds(&self) -> Option<Rect> {
        self.notice_rect
    }

    /// The owner's pending item into the panel (module note): every frame, so tabs never drop it.
    fn sync_pending(&mut self, view: &VendorView) {
        self.panel.set_pending(view.pending());
        let gamble_busy = view.mode == super::VendorMode::Gamble
            && (self.refresh_in_flight(view.opened, std::time::Instant::now())
                || view.notice.is_some()
                || self.server_cursor.is_some());
        let external_busy = view.mode != super::VendorMode::Gamble && self.external_refresh_pending;
        self.panel.set_refresh_pending(gamble_busy || external_busy);
    }

    /// The transaction box (module note): the owner's waiting text, or its refusal with one button.
    pub fn draw_notice(&mut self, u: &mut Ui<'_>, view: Option<&VendorView>) {
        self.notice_rect = None;
        let picked = std::mem::take(&mut self.repair_picked);
        // classes: the repair cursor's verify dialog in the same installed frame; only its Yes asks for a request
        if let Some(l) = self.confirm.as_ref().filter(|_| self.repair.verifying()) {
            // presentation-client: shown from the frame after the pick (field note); it is modal from then on
            if picked {
                return;
            }
            self.repair_unshown = false;
            let (action, rect) = self.repair.draw(u, l, view);
            self.requests.extend(action);
            self.notice_rect = rect;
            return;
        }
        // The Buy verify dialog in the same installed frame; opened after this frame's draw, so no pick guard
        if let Some(l) = self.confirm.as_ref().filter(|_| self.buy_verify.verifying()) {
            self.repair_unshown = false;
            let (action, rect) = self.buy_verify.draw(u, l, view);
            self.requests.extend(action);
            self.notice_rect = rect;
            return;
        }
        let Some(notice) = self.shown_view(view).and_then(|v| v.notice) else { return };
        let refused = notice.refusal_serial().is_some();
        if refused && self.refusal(view).is_none() {
            return;
        }
        if self.traced != Some(notice) {
            eprintln!("d2r-client presentation: vendor transaction {notice:?}: {}", u.assets.text(notice.text()));
            self.traced = Some(notice);
        }
        let Some(l) = self.confirm.as_ref() else { return };
        let origin = u.anchored(l.anchor, l.frame.at);
        let size = u.sheet_px(&l.frame.sheet);
        let frame = Rect::new(origin[0], origin[1], size[0], size[1]);
        // Waiting and refusal dialogs consume clicks over the panels.
        u.interact(id(&["vendor_notice", "click_catcher"]), frame, true);
        u.image(&l.frame.sheet, l.frame.frame, origin, [1.; 4]);
        let text = u.assets.text(notice.text());
        l.draw_prompt(u, origin, &text);
        self.notice_rect = Some(frame);
        if !refused {
            return;
        }
        let b = &l.dismiss;
        let at = [origin[0] + u.px(b.at[0]), origin[1] + u.px(b.at[1])];
        let label = self.dismiss_label.as_deref().map(|k| u.assets.text(k)).unwrap_or_default();
        let style = b.style.clone().align(HAlign::Center, VAlign::Center);
        if u.button("vendor_notice/dismiss", &b.sheet, b.frames, at, &label, &style, !self.opening_blocked, false, None).clicked {
            self.dismiss_notice(view);
        }
    }

    /// Esc / Clear Screen: the panel's own dismissal (nothing while a modal blocks it).
    pub fn dismiss(&mut self, view: Option<&VendorView>) {
        if self.panel.dismiss().is_some() {
            self.closed(view);
        }
    }

    /// Another opening or the inventory closed it.
    pub fn close(&mut self, view: Option<&VendorView>) {
        if self.panel.is_open() {
            self.closed(view);
        }
    }

    /// Closed locally: one close request per server open.
    fn closed(&mut self, view: Option<&VendorView>) {
        self.repair.leave();
        if let Some(v) = self.shown_view(view) {
            self.requests.push(Action::CloseVendor { npc: v.npc, opened: v.opened });
        }
        self.dismissed = self.shown.map(|(_, opened)| opened);
        self.follow_open(None);
    }

    pub fn block_input(&mut self, blocked: bool) {
        self.panel.block_input(blocked);
    }

    /// The character's confirmed server cursor item for the drop sale (module note).
    pub fn set_server_cursor(&mut self, item: Option<u32>) {
        self.server_cursor = item;
    }

    /// Suppress store purchases while the inventory holds an unconfirmed selection.
    pub fn set_local_carry(&mut self, carrying: bool) {
        self.local_carry = carrying;
    }

    /// Harden Vendor Ctrl+Left-Click safety (never block inventory in Gamble mode where selling
    /// is refused, and never sell while carrying an item on cursor; `D2R_VENDOR_QOL=0` off).
    pub fn vendor_qol_on() -> bool {
        std::env::var("D2R_VENDOR_QOL").map_or(true, |v| v.trim() != "0")
    }

    /// True while the window must block the inventory panel's input (Ctrl + left click sells).
    pub(super) fn takes_inventory_clicks(&self, input: VendorInput) -> bool {
        self.takes_inventory_clicks_in_view(input, None)
    }

    /// Same as [`Self::takes_inventory_clicks`], except Gamble stores do not intercept
    /// `Ctrl+Left-Click` as a sell (the server refuses Gamble sells).
    pub fn takes_inventory_clicks_in_view(&self, input: VendorInput, view: Option<&VendorView>) -> bool {
        if self.repair.active() && self.panel.is_open() && !self.panel.is_blocked() {
            return true;
        }
        if Self::vendor_qol_on()
            && self.shown_view(view).is_some_and(|v| v.mode == super::VendorMode::Gamble)
        {
            return false;
        }
        // classes: the repair cursor picks bag and worn items itself
        self.panel.takes_inventory_clicks(input)
    }

    pub fn bounds(&self, u: &Ui<'_>) -> Option<Rect> {
        self.layout.as_ref().filter(|_| self.panel.is_open()).map(|l| VendorPanel::bounds(u, l))
    }

    /// Draws the open shop with the published view; `inventory` = the open inventory panel (for selling).
    pub fn draw(
        &mut self,
        u: &mut Ui<'_>,
        view: Option<&VendorView>,
        inventory: Option<(&InventoryLayout, &Inventory<'_>)>,
        input: VendorInput,
    ) -> Option<VendorAction> {
        self.draw_with_grid_release_guard(u, view, inventory, input, false)
    }

    /// The window can identify a release that predates the queued grid press.
    pub fn draw_with_grid_release_guard(
        &mut self,
        u: &mut Ui<'_>,
        view: Option<&VendorView>,
        inventory: Option<(&InventoryLayout, &Inventory<'_>)>,
        input: VendorInput,
        stale_release: bool,
    ) -> Option<VendorAction> {
        let prior_sale = self.sale_press.take();
        self.opening_blocked = self.opening_input.blocks(u.input);
        let Some(v) = self.shown_view(view) else { return None };
        self.sync_pending(v);
        let Some(layout) = self.layout.as_ref() else { return None };
        let store: Vec<StoreItem<'_>> = v.items.iter().map(|s| StoreItem { tab: s.tab, item: panel_item_for(&s.item, u.mode) }).collect();
        let frame = VendorFrame {
            mode: v.mode,
            title: v.title.as_deref(),
            store: &store,
            grid: SERVER_GRID,
            gold_bank: v.gold_bank,
            available: v.available,
            repair_all_cost: v.repair_all_cost.map(|p| p.gold),
            inventory,
        };
        // classes: in repair cursor mode the cursor owns the bag clicks (no Ctrl sell) and picks bag and worn items
        let cursor = self.repair.active();
        let input = if cursor { VendorInput { ctrl: false, ..input } } else { input };
        let blocked = self.panel.is_blocked();
        // The drop sale (module note); checked before the panel takes the press
        let live = !u.pointer_blocked() && !blocked && !self.opening_blocked && !cursor;
        let over = VendorPanel::bounds(u, layout).contains(u.input.cursor);
        let drop_sale = self.drop_sale(v, live && over && u.input.pressed);
        self.panel.block_input(blocked || self.opening_blocked);
        let action = self.panel.draw_with_grid_release_guard(u, layout, &frame, input, stale_release);
        // Bind only the drawn Ctrl press. A refresh may invalidate it, never retarget it.
        let recipient = if u.input.pressed {
            match self.panel.hovered() {
                Some(VendorHover::Inventory { item_id }) if live && self.panel.takes_inventory_clicks(input) => {
                    SaleRecipient::from_offer(v, item_id)
                }
                _ => None,
            }
        } else {
            prior_sale.filter(|r| SaleRecipient::from_offer(v, r.item_id) == Some(*r))
        };
        let action = action.filter(|a| match a {
            VendorAction::Sell { item_id, .. } => recipient.is_some_and(|r| r.item_id == *item_id),
            _ => true,
        });
        // A masked release still ends the gesture. A stale release belongs to an older press.
        if u.input.down && (!u.input.released || stale_release) {
            self.sale_press = recipient;
        }
        self.panel.block_input(blocked);
        let action = self.store_click(action, drop_sale, u.input);
        if let Some((l, inv)) = inventory.filter(|_| cursor && !self.opening_blocked)
            && let Some((item_id, from)) = self.repair.hit(u, l, inv, !self.panel.is_blocked())
        {
            self.pick_repair_item(v, item_id, from);
        }
        action
    }

    fn store_click(
        &mut self,
        action: Option<VendorAction>,
        sale: Option<Action>,
        input: &d2r_ui::ui::Input,
    ) -> Option<VendorAction> {
        let carrying = self.local_carry || self.server_cursor.is_some() || sale.is_some();
        let blocked = self.drop_blocks_buy(carrying, input);
        self.requests.extend(sale);
        action.filter(|a| !(blocked && matches!(a, VendorAction::Buy { .. } | VendorAction::BuyAsk { .. })))
    }

    /// Whether this frame belongs to a carried click, from its press through its release. Store clicks land on the
    /// release, and the server may have emptied the cursor by then, so the release frame still counts.
    fn drop_blocks_buy(&mut self, carrying: bool, input: &d2r_ui::ui::Input) -> bool {
        // After cancellation (for example focus loss) the button can be up
        // without a release. Do not spend the next click on the old gesture.
        let prior = self.drop_press && !input.pressed && (input.down || input.released);
        let blocks = carrying || prior;
        self.drop_press = blocks && input.down;
        blocks
    }

    /// The sale of the carried server cursor item for a press on the panel (module note).
    fn drop_sale(&self, view: &VendorView, pressed: bool) -> Option<Action> {
        let item_id = self.server_cursor.filter(|_| pressed)?;
        let offer = view.trade_offer.as_ref()?;
        let Some((_, spawn)) = offer.cursor.filter(|(id, _)| *id == item_id) else {
            eprintln!("d2r-client presentation: vendor drop sale of {item_id}: not the offered cursor item ({:?})", offer.cursor);
            return None;
        };
        Some(Action::VendorSellCursor { actor: offer.actor, opened: view.opened, item_id, spawn })
    }

    fn pick_repair_item(&mut self, view: &VendorView, item_id: u32, from: d2r_ui::inventory::Location) {
        if self.repair.pick(view, item_id, from) {
            self.repair_picked = true;
            self.repair_unshown = true;
        }
    }

    /// `(item_id, label, screen_centre)` of store items on the currently open tab.
    pub fn store_item_centres(&self, u: &Ui<'_>, view: Option<&VendorView>) -> Vec<(u32, String, [f32; 2])> {
        if !self.panel.is_open() {
            return Vec::new();
        }
        let (Some(layout), Some(v), Some(tab)) = (self.layout.as_ref(), view, self.panel.tab()) else {
            return Vec::new();
        };
        let transform = layout.transform_for_ui(u);
        v.items
            .iter()
            .filter(|s| usize::from(s.tab) == tab)
            .filter_map(|s| {
                let d2r_ui::inventory::Location::Bag { column, row } = s.item.location else { return None };
                let r = transform.rect(layout.grid.footprint(column, row, s.item.size));
                Some((s.item.id, s.item.label.clone(), [r.x + r.w * 0.5, r.y + r.h * 0.5]))
            })
            .collect()
    }

    /// The hovered store item's socket pictures over the shop ([`super::model::socket_pictures`], ui
    /// `VendorPanel::draw_sockets`); a bag item under the shop is the inventory panel's. Returns the pictures drawn.
    pub fn draw_sockets(&self, u: &mut Ui<'_>, view: Option<&VendorView>) -> usize {
        let (Some(layout), Some(v), Some(VendorHover::Store { item_id, .. })) = (self.layout.as_ref(), view, self.panel.hovered()) else {
            return 0;
        };
        let Some(s) = v.items.iter().find(|s| s.item.id == item_id) else { return 0 };
        let store = [StoreItem { tab: s.tab, item: panel_item_for(&s.item, u.mode) }];
        self.panel.draw_sockets(u, layout, &store, SERVER_GRID, item_id, &socket_pictures_for(&s.item, u.mode))
    }

    /// Screen footprint of the hovered store or bag item from the last drawn frame.
    pub fn hovered_tooltip_anchor(&self, item_id: u32) -> Option<Rect> {
        self.panel.hovered_tooltip_anchor(item_id).filter(|_| self.panel.is_open())
    }

    /// The hovered store or bag item and its shop lines (module note).
    pub fn hover<'v>(&self, view: Option<&'v VendorView>) -> VendorTip<'v> {
        // classes: the repair cursor's line of the character's bag or worn item ([`super::vendor_repair`])
        if let Some((id, lines)) = self.repair.hover(view.filter(|_| self.panel.is_open())) {
            return VendorTip { store: None, bag: Some(id), id: Some(id), lines };
        }
        let (Some(h), Some(v)) = (self.panel.hovered().filter(|_| self.panel.is_open()), view) else { return VendorTip::default() };
        match h {
            VendorHover::Store { item_id, .. } => {
                let s = v.items.iter().find(|s| s.item.id == item_id);
                VendorTip { store: s.map(|s| &s.item), bag: None, id: Some(item_id), lines: tooltip_appenders(h, s.and_then(|s| s.price).map(|p| p.gold)) }
            }
            VendorHover::Inventory { item_id } => {
                if v.mode == super::VendorMode::Gamble && std::env::var("D2R_GAMBLE_UX").map_or(true, |val| val.trim() != "0") {
                    VendorTip { store: None, bag: Some(item_id), id: None, lines: Vec::new() }
                } else {
                    VendorTip { store: None, bag: Some(item_id), id: Some(item_id), lines: tooltip_appenders(h, v.sell_price(item_id).map(|p| p.gold)) }
                }
            }
        }
    }

    /// One panel request of this frame (module note).
    pub fn on_event(&mut self, action: VendorAction, view: Option<&VendorView>) {
        self.on_event_with(action, view, false);
    }

    /// The game state owner checks Shift at press time and the item's installed row to choose multibuy.
    pub fn on_event_with(&mut self, action: VendorAction, view: Option<&VendorView>, shift: bool) {
        if action == VendorAction::Close {
            // The panel closed itself before it returned Close.
            self.closed(view);
            return;
        }
        let Some(v) = self.shown_view(view) else { return };
        let (npc, opened) = (v.npc, v.opened);
        // classes: the Repair button enters or leaves the repair cursor; when it cannot start (no dialog layout,
        // not a smith, a notice shown) the owner's no-request answer stays
        let drawable = self.confirm.is_some();
        if action == VendorAction::Repair && self.repair.press(v, drawable) {
            return;
        }
        // A left click on a store item asks first; without the installed dialog layout nothing is asked
        if let VendorAction::BuyAsk { item_id, tab } = action {
            if drawable && !self.repair.active() && self.buy_verify.ask(v, item_id, tab) {
                self.repair_unshown = true;
            }
            return;
        }
        self.requests.push(match action {
            VendorAction::Buy { item_id, tab } => Action::VendorBuy { npc, opened, item_id, tab, shift, shown: None, asked: false },
            VendorAction::Sell { item_id, from } => {
                let Some(offer) = &v.trade_offer else { return };
                let Some((_, spawn)) = offer.items.iter().find(|(id, _)| *id == item_id) else { return };
                Action::VendorSell { actor: offer.actor, opened, item_id, spawn: *spawn, from }
            },
            VendorAction::Repair => Action::VendorRepair { npc },
            VendorAction::RepairAll => {
                let Some(offer) = &v.trade_offer else { return };
                if v.mode != super::VendorMode::Repair {
                    return;
                }
                Action::VendorRepairAll { actor: offer.actor, opened }
            },
            VendorAction::Refresh => {
                if v.mode != super::VendorMode::Gamble
                    || v.notice.is_some()
                    || self.server_cursor.is_some()
                    || self.refresh_in_flight(opened, std::time::Instant::now())
                {
                    return;
                }
                self.refresh_sent = Some((opened, std::time::Instant::now()));
                self.panel.set_refresh_pending(true);
                Action::VendorRefresh { npc }
            }
            VendorAction::Close | VendorAction::BuyAsk { .. } => unreachable!("handled above"),
        });
    }

    pub fn take_requests(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.requests)
    }

    /// ui: only the queued closes (client 0x30), so the window writes them before the frame's walk.
    pub fn take_closes(&mut self) -> Vec<Action> {
        let (closes, rest) = std::mem::take(&mut self.requests).into_iter().partition(|a| matches!(a, Action::CloseVendor { .. }));
        self.requests = rest;
        closes
    }
}

#[cfg(all(test, windows))]
#[path = "vendor_gpu.rs"]
mod vendor_gpu;

#[cfg(test)]
mod tests {
    //! AUTHORED view (no game data, no layout): the requests the shop hands to the game state owner.
    use super::*;
    use crate::presentation::{Location, VendorMode};

    fn shown() -> (VendorPresenter, VendorView) {
        let mut p = VendorPresenter::default();
        p.follow_open(Some((31, 1)));
        (p, VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Trade) })
    }

    #[test]
    fn a_local_close_asks_once_per_open_and_names_the_npc() {
        let (mut p, v) = shown();
        p.dismiss(Some(&v));
        assert_eq!(p.take_requests(), vec![Action::CloseVendor { npc: 31, opened: 1 }]);
        p.close(Some(&v));
        p.dismiss(Some(&v));
        assert!(p.take_requests().is_empty(), "already closed");
        // The close button: the panel closed itself before it returned Close.
        let (mut p, v) = shown();
        p.panel.set_open(false);
        p.on_event(VendorAction::Close, Some(&v));
        assert_eq!(p.take_requests(), vec![Action::CloseVendor { npc: 31, opened: 1 }]);
        let (mut p, _) = shown();
        p.close(None);
        assert!(p.take_requests().is_empty(), "no published shop: nothing to name");
    }

    #[test]
    fn the_close_is_taken_apart_for_the_walk_frame() {
        let (mut p, v) = shown();
        p.dismiss(Some(&v));
        assert_eq!(p.take_closes(), vec![Action::CloseVendor { npc: 31, opened: 1 }]);
        assert!(p.take_requests().is_empty() && p.take_closes().is_empty());
    }

    #[test]
    fn a_replacement_store_starts_with_fresh_widgets_and_rejects_old_actions() {
        use d2r_ui::vendor_panel::TAB_COUNT;

        let (mut p, mut old) = shown();
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 };
        old.mode = VendorMode::Repair;
        p.on_event(VendorAction::RepairAll, Some(&old));
        assert!(p.take_requests().is_empty(), "the shop has no accepted actor");
        old.trade_offer = Some(crate::presentation::VendorTradeOffer { actor, items: Vec::new(), cursor: None });
        let mut replacement = old.clone();
        replacement.opened += 1;
        assert!(p.panel.select_tab(3, [true; TAB_COUNT]));
        p.panel.set_pending(Some(5));
        p.on_event(VendorAction::RepairAll, Some(&old));
        p.follow_open(Some((replacement.npc, replacement.opened)));
        assert!(p.is_open());
        assert_eq!((p.panel.tab(), p.panel.pending()), (None, None));
        p.on_event(VendorAction::RepairAll, Some(&old));
        assert_eq!(p.take_requests(), [Action::VendorRepairAll { actor, opened: 1 }]);
        p.on_event(VendorAction::RepairAll, Some(&replacement));
        assert_eq!(p.take_requests(), [Action::VendorRepairAll { actor, opened: 2 }]);

        let (mut p, _) = shown();
        p.dismiss(Some(&replacement)); // Escape arrived after the snapshot but before the redraw.
        assert!(p.take_requests().is_empty(), "must not close the replacement");
        assert_ne!(p.dismissed, Some(replacement.opened));
    }

    #[test]
    fn a_store_open_blocks_queued_input_and_an_inherited_primary_release() {
        let mut opening = OpeningInput::FirstDraw;
        assert!(opening.blocks(&Input { pressed: true, down: true, ..Input::default() }));
        assert!(opening.blocks(&Input { down: true, ..Input::default() }));
        assert!(opening.blocks(&Input { released: true, ..Input::default() }));
        assert!(!opening.blocks(&Input { pressed: true, released: true, ..Input::default() }));

        let mut opening = OpeningInput::FirstDraw;
        assert!(opening.blocks(&Input { down: true, ..Input::default() }));
        assert!(!opening.blocks(&Input { pressed: true, released: true, ..Input::default() }));
    }

    #[test]
    fn a_blocked_shop_ignores_esc_but_another_opening_closes_it() {
        let (mut p, v) = shown();
        p.block_input(true);
        p.dismiss(Some(&v));
        assert!(p.is_open() && p.take_requests().is_empty(), "the modal keeps it");
        p.close(Some(&v));
        assert_eq!(p.take_requests(), vec![Action::CloseVendor { npc: 31, opened: 1 }]);
    }

    #[test]
    fn the_owner_s_pending_item_survives_a_tab_change() {
        use d2r_ui::vendor_panel::TAB_COUNT;
        let (mut p, mut v) = shown();
        v.notice = Some(TradeNotice::Waiting { item: Some(30) });
        p.sync_pending(&v);
        assert!(p.panel.select_tab(1, [true; TAB_COUNT]) && p.panel.select_tab(3, [true; TAB_COUNT]));
        assert_eq!(p.panel.pending(), Some(30), "tabs are local and keep the transaction");
        assert!(!p.notice_modal(Some(&v)) && p.take_requests().is_empty(), "without the installed confirmation layout the waiting box is unavailable");
        v.notice = None;
        p.sync_pending(&v);
        assert_eq!(p.panel.pending(), None, "answered: the owner cleared it");
    }

    #[test]
    fn a_refusal_is_dismissed_once_per_serial_and_keeps_the_shop() {
        let (mut p, mut v) = shown();
        v.notice = Some(TradeNotice::Refused { code: 12, text: "@TransactionResults10", serial: 3 });
        assert!(!p.notice_modal(Some(&v)), "no installed modal layout in this fixture: no box, nothing blocks");
        p.dismiss_notice(Some(&v));
        p.dismiss_notice(Some(&v));
        assert_eq!(p.take_requests(), vec![Action::DismissTradeNotice { npc: 31, opened: 1, serial: 3 }]);
        assert!(p.is_open(), "the shop stays open");
        v.notice = Some(TradeNotice::Refused { code: 7, text: "@TransactionResults6", serial: 4 });
        p.dismiss_notice(Some(&v));
        assert_eq!(p.take_requests(), vec![Action::DismissTradeNotice { npc: 31, opened: 1, serial: 4 }]);
    }

    #[test]
    fn shift_right_click_buy_forwards_shift_and_gamble_does_not_block_inventory_ctrl() {
        let (mut p, v) = shown();
        p.on_event_with(VendorAction::Buy { item_id: 99, tab: 3 }, Some(&v), true);
        assert_eq!(
            p.take_requests(),
            vec![Action::VendorBuy { npc: 31, opened: 1, item_id: 99, tab: 3, shift: true, shown: None, asked: false }],
            "Shift+Right-Click on a store item must forward shift=true for 0x32 multibuy"
        );
        p.on_event_with(VendorAction::Buy { item_id: 99, tab: 3 }, Some(&v), false);
        assert_eq!(
            p.take_requests(),
            vec![Action::VendorBuy { npc: 31, opened: 1, item_id: 99, tab: 3, shift: false, shown: None, asked: false }],
            "ordinary Right-Click keeps shift=false"
        );
        let ctrl_input = VendorInput { secondary_pressed: false, ctrl: true };
        assert!(p.takes_inventory_clicks_in_view(ctrl_input, Some(&v)), "normal Trade shop claims Ctrl+Left-Click sell");
        let mut gamble = v.clone();
        gamble.mode = VendorMode::Gamble;
        assert!(
            !p.takes_inventory_clicks_in_view(ctrl_input, Some(&gamble)),
            "Gamble store must not steal Ctrl+Left-Click from Inventory"
        );
    }

    #[test]
    fn refusal_label_prefers_valid_layout_text_then_localized_acknowledgements() {
        let mut assets = Assets::synthetic(Default::default(), vec![], Default::default());
        assert_eq!(choose_dismiss_label(&assets, Some("@missing")), None);
        assets.strings.insert("ok".into(), "A".into());
        assets.strings.insert("strOk".into(), " ".into());
        assert_eq!(choose_dismiss_label(&assets, None).as_deref(), Some("@ok"));
        assets.strings.insert("strOk".into(), "B".into());
        assets.strings.insert("custom".into(), "C".into());
        for explicit in [None, Some(" "), Some("@missing"), Some("$unresolved")] {
            assert_eq!(choose_dismiss_label(&assets, explicit).as_deref(), Some("@strOk"));
        }
        for explicit in ["  @custom", "D"] {
            assert_eq!(choose_dismiss_label(&assets, Some(explicit)).as_deref(), Some(explicit));
        }
    }

    #[test]
    #[ignore = "requires the installed D2R archives"]
    fn installed_refusal_dismiss_label() {
        use d2r_ui::{assets::GameReader, draw::Tex, text::Fonts, ui::UiState};

        let mut assets = Assets::load(Box::new(GameReader::new().expect("installed D2R archives"))).unwrap();
        let mut p = VendorPresenter::load(&assets);
        let mut view = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Trade) };
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(view.npc), spawn: 2 };
        view.trade_offer = Some(crate::presentation::VendorTradeOffer {
            actor, items: Vec::new(), cursor: Some((40, 3)),
        });
        view.items.push(crate::presentation::StoreItemView {
            tab: 3, price: None,
            item: ItemView {
                id: 99, label: assets.strings["hp1"].clone(), size: [1, 1],
                location: Location::Bag { column: 0, row: 0 }, art: None, classic_art: None,
                usable: false, hover: Default::default(),
            },
        });
        let mut state = UiState::default();
        for (large, notice) in [
            (false, TradeNotice::PriceUnavailable { serial: 1 }),
            (true, TradeNotice::Refused { code: 12, text: "@TransactionResults10", serial: 1 }),
        ] {
            let previous = view.clone();
            view.notice = None;
            if large {
                // Same merchant, stock ID and refusal serial, different open and stock.
                view.opened += 1;
                view.items[0].item.label = assets.strings["cap"].clone();
                view.items[0].item.size = [2, 2];
                assets.set_large_font(true);
                p.reload_layouts(&assets);
            }
            assert_eq!(assets.large_font(), large);
            assert!(p.follow(Some(&view)));
            assert!(p.hover(Some(&view)).id.is_none());
            assert!(p.notice_bounds().is_none());
            p.set_server_cursor(Some(40));
            let panel = |p: &mut VendorPresenter, ui: &mut Ui<'_>, v: &VendorView| {
                p.block_input(p.notice_modal(Some(v)));
                assert_eq!(p.draw(ui, Some(v), None, VendorInput::default()), None);
            };
            let mut fonts = Fonts::new(&assets).unwrap();
            let idle = Input { cursor: [-1., -1.], ..Default::default() };
            let mut ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
            panel(&mut p, &mut ui, &view);
            let stock = p.store_item_centres(&ui, Some(&view))[0].2;
            drop(ui);
            let over = Input { cursor: stock, ..Default::default() };
            let mut ui = Ui::new(&assets, &mut fonts, &over, &mut state, 1920, 1080);
            panel(&mut p, &mut ui, &view);
            let hovered = p.hover(Some(&view)).store.unwrap();
            assert_eq!(hovered.id, 99);
            assert_eq!(hovered.label, view.items[0].item.label);
            drop(ui);

            view.notice = Some(notice);
            assert!(!p.follow(Some(&view)));
            if large {
                p.dismiss_notice(Some(&previous));
                assert!(p.take_requests().is_empty(), "old open cannot dismiss a new refusal");
            }
            assert!(p.notice_modal(Some(&view)));
            // A press that would otherwise sell the carried item is blocked by the refusal.
            assert!(p.drop_sale(&view, true).is_some());
            for down in [true, false] {
                let input = Input { cursor: stock, pressed: down, down, released: !down, ..Default::default() };
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                panel(&mut p, &mut ui, &view);
                p.draw_notice(&mut ui, Some(&view));
                let tip = p.hover(Some(&view));
                assert!(tip.store.is_none() && tip.bag.is_none() && tip.id.is_none() && tip.lines.is_empty());
                assert!(p.notice_modal(Some(&view)) && p.take_requests().is_empty());
            }
            let serial = notice.refusal_serial().unwrap();
            let key = ["strOk", "ok"].into_iter().find(|k| {
                assets.strings.get(*k).is_some_and(|s| !s.trim().is_empty())
            }).expect("installed message acknowledgement");
            assert_eq!(p.dismiss_label.as_deref().and_then(|s| s.strip_prefix('@')), Some(key));

            let mut ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
            let layout = p.confirm.as_ref().unwrap();
            let origin = ui.anchored(layout.anchor, layout.frame.at);
            let b = &layout.dismiss;
            let [w, h] = ui.sheet_px(&b.sheet);
            let button = Rect::new(origin[0] + ui.px(b.at[0]), origin[1] + ui.px(b.at[1]), w, h);
            let glyphs = |ui: &Ui<'_>| ui.list.quads.iter()
                .filter(|q| matches!(q.tex, Tex::Glyphs) && q.tint[3] > 0.)
                .map(|q| (q.src, q.dst)).collect::<Vec<_>>();
            layout.draw_prompt(&mut ui, origin, &assets.text(notice.text()));
            let prompt = glyphs(&ui).len();
            assert!(prompt > 0);
            ui.text(&assets.strings[key], &b.style.clone().align(HAlign::Center, VAlign::Center), button);
            let expected = glyphs(&ui);
            assert!(expected.len() > prompt);
            for &(_, [x, y, w, h]) in &expected[prompt..] {
                assert!(w > 0. && h > 0. && button.contains([x + w * 0.5, y + h * 0.5]));
            }
            drop(ui);

            let mut ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
            panel(&mut p, &mut ui, &view);
            let shop_glyphs = glyphs(&ui).len();
            p.draw_notice(&mut ui, Some(&view));
            assert_eq!(&glyphs(&ui)[shop_glyphs..], expected.as_slice(), "large={large}, key={key}");
            eprintln!("vendor refusal large={large}: @{key}, {} visible label glyphs", expected.len() - prompt);
            assert!(p.notice_modal(Some(&view)) && p.take_requests().is_empty());
            drop(ui);

            for down in [true, false] {
                let input = Input { cursor: button.center(), pressed: down, down, released: !down, ..Default::default() };
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                panel(&mut p, &mut ui, &view);
                p.draw_notice(&mut ui, Some(&view));
                if down {
                    assert!(p.take_requests().is_empty());
                }
            }
            assert!(!p.notice_modal(Some(&view)) && p.is_open());
            p.modal_key(Some(&view), VerifyKeys { enter: true, escape: false });
            assert_eq!(p.take_requests(), [Action::DismissTradeNotice { npc: 31, opened: view.opened, serial }]);
            assert_eq!(p.server_cursor, Some(40));
            let mut ui = Ui::new(&assets, &mut fonts, &over, &mut state, 1920, 1080);
            panel(&mut p, &mut ui, &view);
            p.draw_notice(&mut ui, Some(&view));
            assert!(p.notice_bounds().is_none() && p.take_requests().is_empty());
            assert_eq!(p.hover(Some(&view)).id, Some(99));
        }
    }

    #[test]
    #[ignore = "requires the installed D2R archives"]
    fn installed_waiting_and_refusal_use_the_shared_merchant_prompt() {
        use d2r_ui::{assets::GameReader, draw::Tex, text::Fonts, ui::UiState};

        let mut assets = Assets::load(Box::new(GameReader::new().expect("installed D2R archives"))).unwrap();
        let (mut p, mut view) = shown();
        let layout = ConfirmLayout::load(&assets).unwrap();
        p.confirm = Some(layout.clone());
        let states = [
            TradeNotice::Waiting { item: Some(5) },
            TradeNotice::PriceUnavailable { serial: 1 },
            TradeNotice::Refused { code: 12, text: "@TransactionResults10", serial: 2 },
        ];
        // Exercise localized strings that need more than one line in the installed Prompt.
        for notice in states {
            let phrase = assets.text(notice.text());
            let text = [phrase.as_str(); 4].join(" ");
            assets.strings.insert(notice.text().trim_start_matches('@').to_owned(), text);
        }
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let input = Input { cursor: [-1., -1.], ..Default::default() };

        for [w, h] in [[1920, 1080], [1440, 810]] {
            for notice in states {
                view.notice = Some(notice);
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, w, h);
                let origin = ui.anchored(layout.anchor, layout.frame.at);
                let text = assets.text(notice.text());
                layout.draw_prompt(&mut ui, origin, &text);
                let prompt = |ui: &Ui<'_>| ui.list.quads.iter()
                    .filter(|q| matches!(q.tex, Tex::Glyphs)).map(|q| q.dst).collect::<Vec<_>>();
                let expected = prompt(&ui);
                assert!(!expected.is_empty());
                assert!(ui.text_width(&text, &layout.prompt.style) > ui.px(layout.prompt.rect.w));
                drop(ui);

                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, w, h);
                assert!(p.notice_modal(Some(&view)));
                p.draw_notice(&mut ui, Some(&view));
                assert_eq!(prompt(&ui), expected, "{notice:?} at {w}x{h}");
                assert!(p.notice_bounds().is_some());
                assert!(p.take_requests().is_empty(), "drawing must not dismiss or send a request");
            }
        }
    }

    #[test]
    fn a_local_price_refusal_republishes_and_dismisses_in_the_merchant_modal() {
        use crate::merchant_view::MerchantView;
        use crate::presentation::{VendorFacts, VendorViews};
        use d2r_ui::jsonc::{self, Profile};
        use d2_gs::merchant::StoreMode;
        use std::sync::Arc;

        let (mut p, _) = shown();
        // The layout shape used by the original modal. No sprites, fonts or game files are needed for input gating.
        let layout = jsonc::parse(r#"{
            "type": "ConfirmationModal",
            "children": [
                {"name": "Frame", "fields": {"filename": "fixture"}},
                {"name": "Prompt", "fields": {}},
                {"name": "Confirm", "fields": {"filename": "fixture"}},
                {"name": "Dismiss", "fields": {"filename": "fixture"}}
            ]
        }"#).unwrap();
        p.confirm = Some(ConfirmLayout::from_tree(&layout, &Profile::default()).unwrap());

        let store = Arc::new(MerchantView { npc: 31, mode: StoreMode::Trade, opened: 1, grid: SERVER_GRID, items: vec![] });
        let mut views = VendorViews::default();
        let initial = views.publish(Some(&store), VendorFacts::default()).unwrap();
        p.on_event(VendorAction::Buy { item_id: 5, tab: 3 }, Some(&initial));
        p.on_event_with(VendorAction::Buy { item_id: 5, tab: 3 }, Some(&initial), true);
        assert_eq!(p.take_requests(), [
            Action::VendorBuy { npc: 31, opened: 1, item_id: 5, tab: 3, shift: false, shown: None, asked: false },
            Action::VendorBuy { npc: 31, opened: 1, item_id: 5, tab: 3, shift: true, shown: None, asked: false },
        ]);
        assert!(!p.notice_modal(Some(&initial)), "the click alone does not start a notice");

        let notice = Some(TradeNotice::PriceUnavailable { serial: 1 });
        let refused = views.publish(Some(&store), VendorFacts { notice, ..Default::default() }).unwrap();
        assert!(!Arc::ptr_eq(&initial, &refused), "a new notice wakes the presenter for the same stock");
        assert!(p.notice_modal(Some(&refused)));
        assert_eq!(refused.pending(), None);
        p.dismiss_notice(Some(&refused));
        p.dismiss_notice(Some(&refused));
        assert_eq!(p.take_requests(), [Action::DismissTradeNotice { npc: 31, opened: 1, serial: 1 }]);
        assert!(!p.notice_modal(Some(&refused)) && p.is_open());

        let again = views.publish(Some(&store), VendorFacts { notice: Some(TradeNotice::PriceUnavailable { serial: 2 }), ..Default::default() }).unwrap();
        assert!(p.notice_modal(Some(&again)), "the next refusal can be shown in the same shop");
    }

    #[test]
    fn panel_requests_become_owner_actions() {
        let (mut p, mut v) = shown();
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 };
        v.mode = VendorMode::Repair;
        v.trade_offer = Some(crate::presentation::VendorTradeOffer { actor, items: vec![(6, 8)], cursor: None });
        p.on_event(VendorAction::Sell { item_id: 7, from: Location::Bag { column: 1, row: 2 } }, Some(&v));
        p.on_event(VendorAction::Buy { item_id: 5, tab: 3 }, Some(&v));
        p.on_event(VendorAction::Sell { item_id: 6, from: Location::Bag { column: 1, row: 2 } }, Some(&v));
        p.on_event(VendorAction::RepairAll, Some(&v));
        assert_eq!(
            p.take_requests(),
            vec![
                Action::VendorBuy { npc: 31, opened: 1, item_id: 5, tab: 3, shift: false, shown: None, asked: false },
                Action::VendorSell { actor, opened: 1, item_id: 6, spawn: 8, from: Location::Bag { column: 1, row: 2 } },
                Action::VendorRepairAll { actor, opened: 1 },
            ]
        );
        assert!(p.is_open(), "a request changes nothing until the server answers");
    }

    /// A press on the trade or gamble panel with the offered server cursor item asks for the
    /// cursor sale; without a carried item, without the offer or with another cursor item nothing is asked.
    #[test]
    fn vendor_drop_sell_press_with_the_server_cursor_item_asks_for_the_cursor_sale() {
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 };
        for mode in [VendorMode::Trade, VendorMode::Gamble] {
            let (mut p, mut v) = shown();
            v.mode = mode;
            assert_eq!(p.drop_sale(&v, true), None, "nothing carried");
            p.set_server_cursor(Some(40));
            assert_eq!(p.drop_sale(&v, true), None, "no accepted actor");
            v.trade_offer = Some(crate::presentation::VendorTradeOffer { actor, items: vec![(6, 8)], cursor: Some((41, 3)) });
            assert_eq!(p.drop_sale(&v, true), None, "the offer names another cursor item");
            v.trade_offer = Some(crate::presentation::VendorTradeOffer { actor, items: vec![(6, 8)], cursor: Some((40, 3)) });
            assert_eq!(p.drop_sale(&v, false), None, "no press");
            assert_eq!(p.drop_sale(&v, true), Some(Action::VendorSellCursor { actor, opened: 1, item_id: 40, spawn: 3 }), "{mode:?}");
        }
    }

    #[test]
    fn carried_press_without_a_sale_cannot_buy_replacement_stock_on_release() {
        use crate::presentation::{ItemView, StoreItemView, VendorTradeOffer};
        use d2r_ui::jsonc::{self, Profile};
        use d2r_ui::ui::Input;

        let layout = jsonc::parse(r#"{
            "type": "ConfirmationModal",
            "children": [
                {"name": "Frame", "fields": {"filename": "fixture"}},
                {"name": "Prompt", "fields": {}},
                {"name": "Confirm", "fields": {"filename": "fixture"}},
                {"name": "Dismiss", "fields": {"filename": "fixture"}}
            ]
        }"#).unwrap();
        let press = Input { pressed: true, down: true, ..Default::default() };
        let hold = Input { down: true, ..Default::default() };
        let release = Input { released: true, ..Default::default() };
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 };
        for offer in [None, Some(VendorTradeOffer { actor, items: vec![], cursor: Some((41, 3)) })] {
            for ask in [true, false] {
                let (mut p, mut view) = shown();
                p.confirm = Some(ConfirmLayout::from_tree(&layout, &Profile::default()).unwrap());
                view.trade_offer = offer.clone();
                view.items.push(StoreItemView {
                    tab: 3, price: None,
                    item: ItemView {
                        id: 5, label: "Stock".into(), size: [1, 1],
                        location: Location::Bag { column: 0, row: 0 }, art: None, classic_art: None,
                        usable: false, hover: Default::default(),
                    },
                });
                p.set_server_cursor(Some(40));
                let sale = p.drop_sale(&view, press.pressed);
                assert_eq!(sale, None);
                assert_eq!(p.store_click(None, sale, &press), None);
                assert!(p.take_requests().is_empty());
                p.set_server_cursor(None);
                assert_eq!(p.store_click(None, None, &hold), None);

                // The grid owns the press. The release resolves the item now under the pointer.
                view.items[0].item.id = 6;
                assert!(!p.buy_verify.ask(&view, 5, 3), "removed stock cannot open a dialog");
                let candidate = || Some(if ask {
                    VendorAction::BuyAsk { item_id: 6, tab: 3 }
                } else {
                    VendorAction::Buy { item_id: 6, tab: 3 }
                });
                if let Some(action) = p.store_click(candidate(), None, &release) {
                    p.on_event(action, Some(&view));
                }
                assert!(!p.buy_verify.verifying(), "the drop opened a buy dialog");
                assert!(p.take_requests().is_empty(), "the drop bought stock");

                assert_eq!(p.store_click(None, None, &press), None);
                let action = p.store_click(candidate(), None, &release).expect("fresh click");
                p.on_event(action, Some(&view));
                assert_eq!(p.buy_verify.verifying(), ask);
                if ask {
                    assert!(p.take_requests().is_empty());
                } else {
                    assert_eq!(p.take_requests(), [Action::VendorBuy {
                        npc: 31, opened: 1, item_id: 6, tab: 3, shift: false, shown: None, asked: false,
                    }]);
                }
            }
        }
    }

    #[test]
    fn refused_cursor_sale_keeps_the_release_blocked_and_allows_a_fresh_press() {
        use d2r_ui::ui::Input;
        let (mut p, mut view) = shown();
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 };
        view.trade_offer = Some(crate::presentation::VendorTradeOffer {
            actor, items: vec![], cursor: Some((40, 3)),
        });
        let press = Input { pressed: true, down: true, ..Default::default() };
        let release = Input { released: true, ..Default::default() };
        let fast = Input { pressed: true, released: true, ..Default::default() };
        let ask = || Some(VendorAction::BuyAsk { item_id: 6, tab: 3 });
        p.set_server_cursor(Some(40));
        let sale = p.drop_sale(&view, press.pressed);
        assert_eq!(p.store_click(None, sale, &press), None);
        assert_eq!(p.take_requests(), [Action::VendorSellCursor { actor, opened: 1, item_id: 40, spawn: 3 }]);
        view.notice = Some(TradeNotice::Refused { code: 7, text: "@TransactionResults6", serial: 4 });
        p.sync_pending(&view);
        assert_eq!(p.store_click(ask(), None, &release), None);
        assert!(p.take_requests().is_empty());
        view.notice = None;
        p.sync_pending(&view);
        assert_eq!(p.store_click(ask(), None, &fast), None, "still carrying");
        assert_eq!(p.store_click(None, None, &press), None);
        p.set_server_cursor(None);
        assert_eq!(p.store_click(ask(), None, &fast), ask(), "new press replaces stale hold");
    }

    #[test]
    fn local_carry_blocks_store_release_without_authorizing_a_sale() {
        use d2r_ui::ui::Input;
        let (mut p, mut view) = shown();
        view.trade_offer = Some(crate::presentation::VendorTradeOffer {
            actor: crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 },
            items: vec![], cursor: Some((40, 3)),
        });
        let press = Input { pressed: true, down: true, ..Default::default() };
        let release = Input { released: true, ..Default::default() };
        let ask = || Some(VendorAction::BuyAsk { item_id: 6, tab: 3 });
        p.set_local_carry(true);
        assert_eq!(p.drop_sale(&view, true), None);
        assert_eq!(p.store_click(None, None, &press), None);
        p.set_local_carry(false);
        assert_eq!(p.store_click(ask(), None, &release), None);
        assert_eq!(p.store_click(None, None, &press), None);
        assert_eq!(p.store_click(ask(), None, &release), ask());
        assert!(p.take_requests().is_empty());
    }

    #[test]
    fn cancelled_carry_does_not_consume_a_fresh_quick_purchase() {
        use d2r_ui::ui::Input;
        let buy = || Some(VendorAction::Buy { item_id: 6, tab: 3 });
        let press = Input { pressed: true, down: true, ..Default::default() };
        let held = Input { down: true, ..Default::default() };
        let release = Input { released: true, ..Default::default() };
        for cancel in [false, true] {
            let (mut panel, _) = shown();
            panel.set_local_carry(true);
            assert_eq!(panel.store_click(None, None, &press), None);
            panel.set_local_carry(false);
            assert_eq!(panel.store_click(buy(), None, &held), None);
            if !cancel {
                assert_eq!(panel.store_click(buy(), None, &release), None);
            }
            // Right presses produce a purchase independently of the left button.
            assert_eq!(panel.store_click(buy(), None, &Input::default()), buy());
            assert!(panel.take_requests().is_empty());
        }
    }

    #[test]
    fn reopening_a_store_forgets_the_old_carried_press() {
        use d2r_ui::ui::Input;
        let (mut panel, _) = shown();
        panel.set_server_cursor(Some(40));
        let press = Input { pressed: true, down: true, ..Default::default() };
        assert_eq!(panel.store_click(None, None, &press), None);
        assert!(panel.drop_press);
        panel.set_server_cursor(None);
        panel.follow_open(Some((31, 2)));
        assert!(!panel.drop_press);
    }

    #[test]
    fn cursor_sale_acknowledged_before_release_does_not_buy_underneath() {
        use d2r_ui::ui::Input;
        let actor = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(31), spawn: 2 };
        let press = Input { down: true, pressed: true, ..Default::default() };
        let release = Input { released: true, ..Default::default() };
        for ask in [true, false] {
            let buy = || Some(if ask {
                VendorAction::BuyAsk { item_id: 6, tab: 3 }
            } else {
                VendorAction::Buy { item_id: 6, tab: 3 }
            });
            let (mut p, mut view) = shown();
            view.trade_offer = Some(crate::presentation::VendorTradeOffer {
                actor, items: vec![(6, 8)], cursor: Some((40, 3)),
            });
            p.set_server_cursor(Some(40));
            let sale = p.drop_sale(&view, press.pressed);
            assert_eq!(p.store_click(None, sale, &press), None);
            assert_eq!(p.take_requests(), [Action::VendorSellCursor { actor, opened: 1, item_id: 40, spawn: 3 }]);
            p.set_server_cursor(None);
            assert_eq!(p.store_click(buy(), None, &release), None);
            assert_eq!(p.store_click(None, None, &press), None);
            assert_eq!(p.store_click(buy(), None, &release), buy());
            assert!(p.take_requests().is_empty());
        }
    }

    /// The server can empty the cursor before the button comes up: the drop's release still buys nothing.
    #[test]
    fn a_drop_sale_blocks_store_buys_through_its_release() {
        use d2r_ui::ui::Input;
        let press = Input { down: true, pressed: true, ..Default::default() };
        let hold = Input { down: true, ..Default::default() };
        let release = Input { released: true, ..Default::default() };
        let (mut p, _) = shown();
        assert!(p.drop_blocks_buy(true, &press));
        assert!(p.drop_blocks_buy(false, &hold));
        assert!(p.drop_blocks_buy(false, &release), "the release of the drop");
        assert!(!p.drop_blocks_buy(false, &press) && !p.drop_blocks_buy(false, &release), "the next click buys");
        // Press and release in one frame.
        let fast = Input { pressed: true, released: true, ..Default::default() };
        assert!(p.drop_blocks_buy(true, &fast));
        assert!(!p.drop_blocks_buy(false, &fast), "the next click buys");
    }

    #[test]
    fn the_repair_button_enters_the_cursor_and_only_yes_asks_for_the_item() {
        // classes (`super::super::vendor_repair`)
        let (mut p, _) = shown();
        let v = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Repair) };
        let bag = Location::Bag { column: 0, row: 0 };
        p.on_event(VendorAction::Repair, Some(&v));
        assert_eq!(p.take_requests(), vec![Action::VendorRepair { npc: 31 }], "no dialog layout here: the owner's no-request answer");
        assert!(p.repair.press(&v, true) && p.takes_inventory_clicks(VendorInput::default()), "the cursor owns the bag clicks");
        p.on_event(VendorAction::Repair, Some(&v));
        assert!(!p.repair.active() && p.take_requests().is_empty(), "pressed again: left, nothing sent");
        p.repair.press(&v, true);
        assert!(p.repair.pick(&v, 7, bag));
        p.modal_key(Some(&v), VerifyKeys { enter: false, escape: true });
        assert!(p.take_requests().is_empty(), "No asks for nothing");
        p.repair.press(&v, true);
        p.repair.pick(&v, 7, bag);
        p.modal_key(Some(&v), VerifyKeys { enter: true, escape: false });
        assert_eq!(p.take_requests(), vec![Action::VendorRepairItem { npc: 31, opened: 1, item_id: 7, from: bag }]);
        p.repair.press(&v, true);
        p.repair.pick(&v, 7, bag);
        p.close(Some(&v));
        p.modal_key(Some(&v), VerifyKeys { enter: true, escape: false });
        assert_eq!(p.take_requests(), vec![Action::CloseVendor { npc: 31, opened: 1 }], "closed: the dialog went without a request");
    }

    /// The left click opens the Buy dialog (modal, no request);
    /// Enter before its first frame asks for nothing; Yes asks for the shown price with no quick-click gate; without
    /// the dialog layout a left click asks for nothing.
    #[test]
    fn a_left_click_asks_with_the_buy_dialog_and_yes_sends_the_shown_price() {
        use crate::presentation::{ComputedPrice, ItemView, StoreItemView};
        use d2r_ui::jsonc::{self, Profile};
        use d2r_ui::merchant_prices::Transaction;

        let (mut p, mut v) = shown();
        let item = ItemView { id: 5, label: "Stamina Potion".into(), size: [1, 1], location: Location::Bag { column: 0, row: 0 }, art: None, classic_art: None, usable: true, hover: Default::default() };
        v.items = vec![StoreItemView { tab: 3, item, price: Some(ComputedPrice { gold: 22, transaction: Transaction::Buy }) }];
        p.on_event(VendorAction::BuyAsk { item_id: 5, tab: 3 }, Some(&v));
        assert!(p.take_requests().is_empty() && !p.notice_modal(Some(&v)), "no dialog layout: nothing asked");

        let layout = jsonc::parse(r#"{
            "type": "ConfirmationModal",
            "children": [
                {"name": "Frame", "fields": {"filename": "fixture"}},
                {"name": "Prompt", "fields": {}},
                {"name": "Confirm", "fields": {"filename": "fixture"}},
                {"name": "Dismiss", "fields": {"filename": "fixture"}}
            ]
        }"#).unwrap();
        p.confirm = Some(ConfirmLayout::from_tree(&layout, &Profile::default()).unwrap());
        p.on_event(VendorAction::BuyAsk { item_id: 5, tab: 3 }, Some(&v));
        assert!(p.take_requests().is_empty() && p.notice_modal(Some(&v)) && p.needs_repair_redraw());
        p.modal_key(Some(&v), VerifyKeys { enter: true, escape: false });
        assert!(p.take_requests().is_empty() && p.buy_verify.verifying(), "not displayed yet: Enter asks for nothing");
        p.repair_unshown = false; // the dialog's first frame (draw_notice)
        p.modal_key(Some(&v), VerifyKeys { enter: true, escape: false });
        assert_eq!(p.take_requests(), [Action::VendorBuy { npc: 31, opened: 1, item_id: 5, tab: 3, shift: false, shown: Some(22), asked: true }]);
        assert!(!p.notice_modal(Some(&v)));
        p.on_event(VendorAction::BuyAsk { item_id: 5, tab: 3 }, Some(&v));
        p.repair_unshown = false;
        p.modal_key(Some(&v), VerifyKeys { enter: false, escape: true });
        assert!(p.take_requests().is_empty() && !p.buy_verify.verifying(), "No asks for nothing");
        p.on_event(VendorAction::Buy { item_id: 5, tab: 3 }, Some(&v));
        assert_eq!(p.take_requests(), [Action::VendorBuy { npc: 31, opened: 1, item_id: 5, tab: 3, shift: false, shown: None, asked: false }],
            "the right click buys at once");
    }

    #[test]
    fn repair_confirmation_requests_a_frame_before_accepting_enter() {
        // presentation-client (AUTHORED): a pick in `draw` leaves the dialog undrawn for that frame (`repair_unshown`)
        let (mut p, _) = shown();
        let v = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Repair) };
        let bag = Location::Bag { column: 0, row: 0 };
        p.repair.press(&v, true);
        p.pick_repair_item(&v, 7, bag);
        assert!(p.needs_repair_redraw(), "the item click schedules the confirmation frame");
        p.modal_key(Some(&v), VerifyKeys { enter: true, escape: false });
        assert!(p.repair.verifying() && p.take_requests().is_empty(), "not displayed yet: Enter asks for nothing");
        p.modal_key(Some(&v), VerifyKeys { enter: false, escape: true });
        assert!(!p.repair.verifying() && p.take_requests().is_empty(), "Esc is No at any time");
        assert!(!p.needs_repair_redraw(), "cancelled confirmation needs no frame");
    }

    #[test]
    fn gamble_refresh_blocks_double_clicks_cursor_items_and_non_gamble_modes() {
        let mut p = VendorPresenter::default();
        p.follow_open(Some((31, 1)));
        let trade = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Trade) };
        p.on_event(VendorAction::Refresh, Some(&trade));
        assert!(p.take_requests().is_empty(), "Trade store ignores Refresh");

        let mut gamble = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Gamble) };
        // Holding an item on cursor or showing a transaction notice blocks Refresh.
        p.set_server_cursor(Some(99));
        p.on_event(VendorAction::Refresh, Some(&gamble));
        assert!(p.take_requests().is_empty(), "cursor item blocks Gamble Refresh");
        p.sync_pending(&gamble);
        assert!(p.panel.refresh_pending());
        p.set_server_cursor(None);

        gamble.notice = Some(TradeNotice::Waiting { item: Some(5) });
        p.on_event(VendorAction::Refresh, Some(&gamble));
        assert!(p.take_requests().is_empty(), "waiting notice blocks Gamble Refresh");
        gamble.notice = None;

        // First Refresh succeeds and sets refresh_pending; immediate double-click is suppressed.
        p.on_event(VendorAction::Refresh, Some(&gamble));
        assert_eq!(p.take_requests(), [Action::VendorRefresh { npc: 31 }]);
        assert!(p.panel.refresh_pending());
        p.on_event(VendorAction::Refresh, Some(&gamble));
        assert!(p.take_requests().is_empty(), "double-click in same open is ignored");

        // Reopened Gamble store (opened = 2) clears the guard and allows a fresh Refresh.
        let reopened = VendorView { npc: 31, opened: 2, ..VendorView::empty(VendorMode::Gamble) };
        p.follow_open(Some((31, 2)));
        assert!(!p.panel.refresh_pending());
        p.on_event(VendorAction::Refresh, Some(&reopened));
        assert_eq!(p.take_requests(), [Action::VendorRefresh { npc: 31 }]);
    }

    fn vendor_mode_assets() -> Assets {
        use d2r_ui::jsonc;
        use d2r_ui::vendor_panel::{CLASSIC_LAYOUT_FILE, LAYOUT_FILE};

        let mut assets = Assets::synthetic(Default::default(), vec![], Default::default());
        assets.strings.insert("strOk".into(), "OK".into());
        assets.insert_layout(
            LAYOUT_FILE,
            jsonc::parse(r#"{
                "type": "VendorPanel",
                "fields": {"rect": {"x": 236, "y": -651, "width": 1162, "height": 1507}},
                "children": [
                    {"name": "tabs", "fields": {"rect": {"x": 82, "y": 162}, "tabSize": {"x": 249, "y": 75}}},
                    {"name": "grid", "fields": {"rect": {"x": 91, "y": 233}, "cellCount": {"x": 10, "y": 10}, "cellSize": {"x": 98, "y": 98}}},
                    {"name": "button_refresh", "type": "ButtonWidget", "fields": {"rect": {"x": 877, "y": 1277}, "filename": "refresh", "onClickMessage": "VendorPanelMessage:RefreshAll"}}
                ]
            }"#).unwrap(),
        );
        assets.insert_layout(
            CLASSIC_LAYOUT_FILE,
            jsonc::parse(r#"{
                "type": "VendorPanel",
                "fields": {"rect": {"x": 80, "y": 60, "width": 320, "height": 432}},
                "children": [
                    {"name": "tabs", "fields": {"rect": {"x": 16, "y": 64}, "tabSize": {"x": 72, "y": 24}}},
                    {"name": "grid", "fields": {"rect": {"x": 16, "y": 96}, "cellCount": {"x": 10, "y": 10}, "cellSize": {"x": 29, "y": 29}}},
                    {"name": "button_refresh", "type": "ButtonWidget", "fields": {"rect": {"x": 200, "y": 392}, "filename": "refresh", "onClickMessage": "VendorPanelMessage:RefreshAll"}},
                    {"name": "vendor_refresh_slot", "fields": {"rect": {"x": 152, "y": 392, "width": 32, "height": 32}}}
                ]
            }"#).unwrap(),
        );
        assets
    }

    #[test]
    fn has_footer_refresh_button_tracks_layout_and_mode() {
        let trade = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Trade) };
        let repair = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Repair) };
        let gamble = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Gamble) };

        let empty = VendorPresenter::default();
        assert!(!empty.has_footer_refresh_button(None));
        assert!(!empty.has_footer_refresh_button(Some(&trade)));
        assert!(!empty.has_footer_refresh_button(Some(&gamble)));

        let assets = vendor_mode_assets();
        let mut p = VendorPresenter::load(&assets);
        assert!(!p.has_footer_refresh_button(None));
        assert!(!p.has_footer_refresh_button(Some(&trade)));
        assert!(!p.has_footer_refresh_button(Some(&repair)));
        assert!(p.has_footer_refresh_button(Some(&gamble)));

        let classic = UiMode::classic(Rect::new(0., 0., 800., 600.), UiMode::CLASSIC_REF_SIZE);
        p.reload_layouts_for(&assets, classic);
        assert!(!p.has_footer_refresh_button(None));
        assert!(p.has_footer_refresh_button(Some(&trade)));
        assert!(p.has_footer_refresh_button(Some(&repair)));
        assert!(p.has_footer_refresh_button(Some(&gamble)));
    }

    #[test]
    fn reload_layouts_for_preserves_open_tab_state_and_confirm_layout() {
        use d2r_ui::jsonc::{self, Profile};

        let assets = vendor_mode_assets();
        let mut p = VendorPresenter::load(&assets);
        let confirm_tree = jsonc::parse(r#"{
            "type": "ConfirmationModal",
            "children": [
                {"name": "Frame", "fields": {"filename": "fixture"}},
                {"name": "Prompt", "fields": {}},
                {"name": "Confirm", "fields": {"filename": "fixture"}},
                {"name": "Dismiss", "fields": {"filename": "fixture"}}
            ]
        }"#).unwrap();
        p.confirm = Some(ConfirmLayout::from_tree(&confirm_tree, &Profile::default()).unwrap());

        let v = VendorView { npc: 31, opened: 1, ..VendorView::empty(VendorMode::Trade) };
        assert!(p.follow(Some(&v)));
        assert!(p.select_tab(2, Some(&v)));
        assert_eq!(p.layout.as_ref().unwrap().rect.w, 1162.);

        let classic = UiMode::classic(Rect::new(0., 0., 800., 600.), UiMode::CLASSIC_REF_SIZE);
        p.reload_layouts_for(&assets, classic);
        assert_eq!(p.layout.as_ref().unwrap().rect.w, 320.);
        assert!(p.is_open());
        assert_eq!(p.shown, Some((31, 1)));
        assert_eq!(p.panel.tab(), Some(2));
        assert!(p.confirm.is_some());
        assert_eq!(p.dismiss_label.as_deref(), Some("@strOk"));

        p.reload_layouts(&assets);
        assert_eq!(p.layout.as_ref().unwrap().rect.w, 1162.);
        assert!(p.is_open());
        assert_eq!(p.panel.tab(), Some(2));
    }

    #[test]
    fn external_refresh_pending_gates_trade_and_repair_without_conflicting_with_gamble() {
        let (mut p, trade) = shown();
        let repair = VendorView { mode: VendorMode::Repair, ..trade.clone() };
        let gamble = VendorView { mode: VendorMode::Gamble, ..trade.clone() };

        p.set_external_refresh_pending(true);
        p.sync_pending(&trade);
        assert!(p.panel.refresh_pending());
        p.sync_pending(&repair);
        assert!(p.panel.refresh_pending());
        p.sync_pending(&gamble);
        assert!(!p.panel.refresh_pending(), "external cooldown must not disable Gamble refresh");

        p.set_external_refresh_pending(false);
        p.sync_pending(&trade);
        assert!(!p.panel.refresh_pending());
    }
}
