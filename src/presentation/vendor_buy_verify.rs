//! The classic Buy verify dialog of a left click on a store item (ui `VendorAction::BuyAsk`).
//!
//! On a left click, keep the store item's GUID and computed buy or gamble cost. Show Buy (`VerifyTransaction5`),
//! the first line of the item name, Gold (`VerifyTransaction3`) with the cost and Yes / No. Yes sends client
//! 0x32 with the displayed cost and no multibuy flag. No returns to the shop without sending.
//!
//! - drawn in the installed `ConfirmationModal` like the repair cursor's dialog (ui `transaction` HYPOTHESIS);
//! - the cost is the store item's computed price of the published view (`vendor_prices`, the classic formula); an
//!   unknown price opens the dialog without the Gold line, and the owner then refuses as for a right click;
//! - Yes asks for [`Action::VendorBuy`] with `shown` = that cost, only while the same store open is shown, the item
//!   is still in it and no transaction notice is up; a close, a new open, a notice or the item leaving the store
//!   closes the dialog without a request.
//!
//! Whether D2R uses this dialog is unconfirmed. Its opening cue remains unresolved and the shop plays none.

use d2r_ui::draw::Rect;
use d2r_ui::ui::Ui;
use d2r_ui::vendor_panel::transaction::{ConfirmLayout, Verify, VerifyDialog, VerifyEvent, VerifyKeys};
use d2r_ui::vendor_panel::VendorAction;

use super::{Action, VendorView};

/// The store item the dialog asks about.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    npc: u32,
    opened: u32,
    item_id: u32,
    tab: u8,
    name: String,
    cost: Option<u32>,
}

#[derive(Debug, Default)]
pub(super) struct BuyVerify {
    dialog: VerifyDialog,
    target: Option<Target>,
}

impl BuyVerify {
    /// True while the dialog is open (modal).
    pub(super) fn verifying(&self) -> bool {
        self.dialog.is_open()
    }

    /// A left click on store item `item_id` of `tab`. True: the dialog opened.
    pub(super) fn ask(&mut self, view: &VendorView, item_id: u32, tab: u8) -> bool {
        if view.notice.is_some() || self.dialog.is_open() {
            return false;
        }
        let Some(s) = view.items.iter().find(|s| s.item.id == item_id && s.tab == tab) else { return false };
        let cost = s.price.map(|p| p.gold);
        self.target = Some(Target { npc: view.npc, opened: view.opened, item_id, tab, name: s.item.label.clone(), cost });
        self.dialog.open(Verify { request: VendorAction::Buy { item_id, tab }, cost });
        true
    }

    /// Closes the dialog without a request.
    pub(super) fn leave(&mut self) {
        self.dialog.dismiss();
        self.target = None;
    }

    /// A close, a new store open, a notice or the item leaving the store ends the dialog (module rules).
    pub(super) fn follow(&mut self, view: Option<&VendorView>, shown: bool) {
        let Some(t) = &self.target else { return };
        let keep = view.filter(|v| shown && v.notice.is_none() && v.opened == t.opened && v.npc == t.npc)
            .is_some_and(|v| v.items.iter().any(|s| s.item.id == t.item_id && s.tab == t.tab));
        if !keep {
            self.leave();
        }
    }

    fn on_verify(&mut self, event: VerifyEvent, view: Option<&VendorView>) -> Option<Action> {
        let t = self.target.take()?;
        let VerifyEvent::Confirm(VendorAction::Buy { item_id, tab }) = event else { return None };
        view.filter(|v| v.opened == t.opened && v.npc == t.npc && v.notice.is_none())?
            .items.iter().find(|s| s.item.id == item_id && s.tab == tab)?;
        Some(Action::VendorBuy { npc: t.npc, opened: t.opened, item_id, tab, shift: false, shown: t.cost, asked: true })
    }

    /// Enter (Yes) / Esc (No) while the dialog is open.
    pub(super) fn keys(&mut self, keys: VerifyKeys, view: Option<&VendorView>) -> Option<Action> {
        let event = self.dialog.keys(keys)?;
        self.on_verify(event, view)
    }

    /// Draws the open dialog (installed `ConfirmationModal`); returns its request and its frame.
    pub(super) fn draw(&mut self, u: &mut Ui<'_>, layout: &ConfirmLayout, view: Option<&VendorView>) -> (Option<Action>, Option<Rect>) {
        if !self.dialog.is_open() {
            return (None, None);
        }
        let origin = u.anchored(layout.anchor, layout.frame.at);
        let size = u.sheet_px(&layout.frame.sheet);
        if size[0] <= 0. || size[1] <= 0. || u.sheet(&layout.confirm.sheet).is_none() || u.sheet(&layout.dismiss.sheet).is_none() {
            self.leave();
            return (None, None);
        }
        let frame = Rect::new(origin[0], origin[1], size[0], size[1]);
        let name = self.target.as_ref().map(|t| t.name.clone());
        let action = self.dialog.draw_named(u, layout, VerifyKeys::default(), name.as_deref()).and_then(|e| self.on_verify(e, view));
        (action, Some(frame))
    }
}

#[cfg(test)]
mod tests {
    //! AUTHORED store view (no game data, no layout): the dialog's states and the one request Yes asks for.
    use super::*;
    use crate::merchant_trade::TradeNotice;
    use crate::presentation::{ComputedPrice, ItemView, Location, StoreItemView, VendorMode};
    use d2r_ui::merchant_prices::Transaction;

    fn view() -> VendorView {
        let item = ItemView {
            id: 5,
            label: "Minor Healing Potion\nsecond line".into(),
            size: [1, 1],
            location: Location::Bag { column: 9, row: 0 },
            art: None,
            classic_art: None,
            usable: true,
            hover: Default::default(),
        };
        VendorView {
            npc: 31,
            opened: 1,
            items: vec![StoreItemView { tab: 3, item, price: Some(ComputedPrice { gold: 27, transaction: Transaction::Buy }) }],
            ..VendorView::empty(VendorMode::Trade)
        }
    }

    #[test]
    fn yes_asks_for_the_shown_price_and_no_asks_for_nothing() {
        let v = view();
        let mut b = BuyVerify::default();
        assert!(!b.ask(&v, 6, 3) && !b.ask(&v, 5, 0), "only a published store item of that tab");
        assert!(b.ask(&v, 5, 3) && b.verifying());
        assert_eq!(b.dialog.current(), Some(Verify { request: VendorAction::Buy { item_id: 5, tab: 3 }, cost: Some(27) }));
        assert_eq!(b.target.as_ref().map(|t| t.name.as_str()), Some("Minor Healing Potion\nsecond line"));
        assert!(!b.ask(&v, 5, 3), "one dialog at a time");
        assert_eq!(b.keys(VerifyKeys { enter: true, escape: false }, Some(&v)),
            Some(Action::VendorBuy { npc: 31, opened: 1, item_id: 5, tab: 3, shift: false, shown: Some(27), asked: true }));
        assert!(!b.verifying());
        assert!(b.ask(&v, 5, 3));
        assert_eq!(b.keys(VerifyKeys { enter: true, escape: true }, Some(&v)), None, "Esc wins: No");
        assert!(!b.verifying());
    }

    #[test]
    fn an_unknown_price_still_asks_and_the_owner_decides() {
        let mut v = view();
        v.items[0].price = None;
        let mut b = BuyVerify::default();
        assert!(b.ask(&v, 5, 3));
        assert_eq!(b.dialog.current().and_then(|d| d.cost), None, "no Gold line");
        assert_eq!(b.keys(VerifyKeys { enter: true, escape: false }, Some(&v)),
            Some(Action::VendorBuy { npc: 31, opened: 1, item_id: 5, tab: 3, shift: false, shown: None, asked: true }));
    }

    #[test]
    fn a_notice_a_new_open_or_a_sold_item_ends_the_dialog_without_a_request() {
        let v = view();
        let mut b = BuyVerify::default();
        let mut busy = v.clone();
        busy.notice = Some(TradeNotice::Waiting { item: None });
        assert!(!b.ask(&busy, 5, 3), "no dialog over a notice");
        for changed in [busy.clone(), VendorView { opened: 2, ..v.clone() }, VendorView { items: Vec::new(), ..v.clone() }] {
            assert!(b.ask(&v, 5, 3));
            b.follow(Some(&changed), true);
            assert!(!b.verifying(), "{changed:?}");
            assert_eq!(b.keys(VerifyKeys { enter: true, escape: false }, Some(&v)), None);
        }
        assert!(b.ask(&v, 5, 3));
        b.follow(Some(&v), false);
        assert!(!b.verifying(), "hidden: closed");
        assert!(b.ask(&v, 5, 3));
        b.follow(Some(&v), true);
        assert!(b.verifying(), "unchanged: kept");
        // Yes after the item left the store: nothing is asked
        assert_eq!(b.keys(VerifyKeys { enter: true, escape: false }, Some(&VendorView { items: Vec::new(), ..v })), None);
    }
}
