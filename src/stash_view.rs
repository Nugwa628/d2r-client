//! The personal stash, seen from the game state: builds the stash panel's published state
//! (`d2r_ui::stash_panel`) from state the client already decodes. Nothing here sends a command, holds network
//! state or changes an item.
//!
//! Inputs, all existing decoded state:
//! - items: the character's own items whose last packet placed them on stash page 4 (`live_items::Place::Stash`,
//!   from 0x9C stored items with `InvPage::Stash`, and 0x9D items of the local player). They are resolved by the bag
//!   view's catalog rules ([`LiveItems::resolve_view`], integration hunk E);
//! - attributes (`world::PlayerHud::attributes`, itemstatcost rows): STAT_LEVEL 12, STAT_GOLD 14, STAT_GOLDBANK 15;
//! - the server's UI packet 0x77 (`d2_gs::ui_commands::ServerUiPacket::TradeUi`), already parsed.
//!
//! Personal stash rules for 1.14d (MIT-licensed reference, D2R parity unverified)
//! - Operating the stash in town opens it with 0x77 action 16. Whether the server sends action 17
//!   to close it is unknown. The client sends 0x4F button 18, so [`StashSession`] also closes locally.
//! - the stash grid is "Big Bank Page 1" in an Expansion game and "Bank Page 1" otherwise; the 1.14d sizes are
//!   `stash_panel::server_grid` (6 x 8 and 6 x 4). The installed D2R art grids (10 x 10, 6 x 4) are the panel's,
//!   not this view's. A negotiated shared Bank instead uses the same 10 x 10 grid as its move planner;
//! - withdraw and deposit maxima: `stash_panel::max_withdraw` / `max_deposit`.
//!
//! Behaviour:
//! - An item whose footprint leaves the server grid, or that the catalog cannot resolve, is left out with a note
//!   (the bag view's rule: no guessed item is drawn). An unknown or partly visible footprint also blocks
//!   positive placement feedback because the drawn item list cannot prove the target free.
//! - An attribute that was not published is unknown (None), never 0, so the gold dialog's OK stays disabled.
//!
//! UNRESOLVED:
//! - whether the server publishes STAT_GOLD / STAT_GOLDBANK when they are 0 (an absent stat stays unknown here);
//! - what closes the stash when the player walks away or leaves town (the host calls [`StashSession::close`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use d2r_ui::inventory::{Location, Variant};
use d2r_ui::stash_panel::{max_deposit, max_withdraw, server_grid};

use crate::live_items::{LiveItems, Place};
use crate::presentation::ItemView;
/// The presentation contract's stash view (one type; the window reads it from the snapshot).
pub use crate::presentation::StashView;

/// itemstatcost rows (public table).
pub const STAT_LEVEL: u16 = 12;
pub const STAT_GOLD: u16 = 14;
pub const STAT_GOLDBANK: u16 = 15;

/// Actions in server packet 0x77.
pub const UPDATEUI_CLOSETRADE: u8 = 12;
pub const UPDATEUI_OPENSTASH: u8 = 16;
pub const UPDATEUI_CLOSESTASH: u8 = 17;

/// The stash interaction as the client saw it: opened by the server's 0x77 16, closed by the host.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StashSession {
    open: bool,
    /// Server opens so far ([`StashView::opened`]).
    opens: u32,
    close_deferrals: u32,
}

impl StashSession {
    pub fn is_open(&self) -> bool {
        self.open
    }

    /// The generation shared by the open Bank and the window snapshot.
    pub fn opened(&self) -> Option<u32> {
        self.open.then_some(self.opens)
    }

    /// Publish that an attempted close of this open wrote no bytes.
    pub fn defer_close(&mut self, opened: u32) {
        if self.opened() == Some(opened) {
            self.close_deferrals = self.close_deferrals.wrapping_add(1);
        }
    }

    /// A confirmed departure retires this Bank. Mixed/unknown rooms suspend
    /// transfers through their own town gate while the close remains available.
    pub fn leave_town(&mut self, in_town: Option<bool>) -> bool {
        if !self.open || in_town != Some(false) {
            return false;
        }
        self.close();
        true
    }

    /// For 0x77, action 16 opens and 17 closes. Action 12 also closes because a trade button
    /// (including stash close, withdraw or deposit) can receive it without an active interaction.
    /// Trade and stash are mutually exclusive. Ignore other actions.
    pub fn on_trade_ui(&mut self, action: u8) {
        match action {
            UPDATEUI_OPENSTASH => {
                self.open = true;
                self.opens = self.opens.wrapping_add(1);
            }
            UPDATEUI_CLOSESTASH | UPDATEUI_CLOSETRADE => self.open = false,
            _ => {}
        }
    }

    /// The host closes the stash: the close was written, the player left town or the game,
    /// or the act changed.
    pub fn close(&mut self) {
        self.open = false;
    }
}

/// The view of the character's stash right now (no cache).
pub fn build(items: &mut LiveItems, attributes: &BTreeMap<u16, u32>, size: [u8; 2]) -> StashView {
    let mut notes = Vec::new();
    let mut found: Vec<ItemView> = Vec::new();
    let mut incomplete_footprints = false;
    let mut ids: Vec<u32> = items.items().filter(|i| matches!(i.place, Place::Stash { .. })).map(|i| i.id).collect();
    ids.sort_unstable();
    for id in ids {
        let Some(item) = items.get(id) else { continue };
        let Place::Stash { x, y } = item.place else { continue };
        if !items.is_local(item) {
            continue;
        }
        let Some(view) = items.resolve_view(item, Location::Bag { column: x, row: y }, &mut notes) else {
            incomplete_footprints = true;
            continue;
        };
        let inside = u16::from(x) + u16::from(view.size[0]) <= u16::from(size[0]) && u16::from(y) + u16::from(view.size[1]) <= u16::from(size[1]);
        if !inside {
            incomplete_footprints |= x < size[0] && y < size[1];
            notes.push(format!("stash item {id}: {}x{} at ({x}, {y}) leaves the {}x{} server grid, not drawn", view.size[0], view.size[1], size[0], size[1]));
            continue;
        }
        found.push(view);
    }
    for note in notes {
        items.note(note);
    }
    let stat = |row: u16| attributes.get(&row).copied();
    let (gold, gold_bank, level) = (stat(STAT_GOLD), stat(STAT_GOLDBANK), stat(STAT_LEVEL));
    StashView {
        size,
        items: found,
        incomplete_footprints,
        withdraw_only: false,
        gold_bank,
        max_withdraw: max_withdraw(gold, gold_bank, level),
        max_deposit: max_deposit(gold, gold_bank, level),
        opened: 0,
        close_deferrals: 0,
        gold_transfer_pending: false,
    }
}

/// The game state owner's stash views, cached until an item, a stash attribute or the grid changes.
#[derive(Default)]
pub struct StashViews {
    cache: Option<(Key, Arc<StashView>)>,
    shared: Option<SharedProjection>,
}

// A failed projection is cached too. A new personal view, open, generation or pending
// transition invalidates it, so corrupt input never falls back to an older Bank.
struct SharedProjection {
    generation: u64,
    pending: bool,
    bank: Option<Arc<crate::presentation::SharedBank>>,
}

type Key = (u64, [u8; 2], [Option<u32>; 3], u32, u32, bool);

impl StashViews {
    /// The published stash while `session` is open; None while closed.
    pub fn publish(&mut self, session: &StashSession, items: &mut LiveItems, attributes: &BTreeMap<u16, u32>, variant: Variant) -> Option<Arc<StashView>> {
        self.publish_grid(session, items, attributes, server_grid(variant))
    }

    /// The network selects one grid for both the personal view and the command planner.
    pub fn publish_grid(
        &mut self, session: &StashSession, items: &mut LiveItems,
        attributes: &BTreeMap<u16, u32>, size: [u8; 2],
    ) -> Option<Arc<StashView>> {
        self.publish_grid_with_pending(session, items, attributes, size, false)
    }

    /// Like [`Self::publish_grid`], also publishing whether a personal stash gold transfer awaits server confirmation.
    pub fn publish_grid_with_pending(
        &mut self, session: &StashSession, items: &mut LiveItems,
        attributes: &BTreeMap<u16, u32>, size: [u8; 2], gold_transfer_pending: bool,
    ) -> Option<Arc<StashView>> {
        if !session.is_open() {
            self.cache = None;
            self.shared = None;
            return None;
        }
        let key = (
            items.revision(),
            size,
            [STAT_GOLD, STAT_GOLDBANK, STAT_LEVEL].map(|r| attributes.get(&r).copied()),
            session.opens,
            session.close_deferrals,
            gold_transfer_pending,
        );
        if let Some((k, view)) = &self.cache
            && *k == key
        {
            return Some(view.clone());
        }
        let view = Arc::new(StashView {
            opened: session.opens,
            close_deferrals: session.close_deferrals,
            gold_transfer_pending,
            ..build(items, attributes, size)
        });
        self.shared = None;
        self.cache = Some((key, view.clone()));
        Some(view)
    }

    /// Project only a complete session image against the currently published personal page.
    pub fn publish_shared(
        &mut self, current: Option<(u64, Arc<[u8]>, bool)>, items: &mut LiveItems,
        project: impl FnOnce(u64, &[u8], bool, &StashView, &mut LiveItems) -> std::io::Result<crate::presentation::SharedBank>,
    ) -> Option<Arc<crate::presentation::SharedBank>> {
        let (Some((generation, bytes, pending)), Some((key, personal))) = (current, &self.cache) else {
            self.shared = None;
            return None;
        };
        if let Some(cached) = &self.shared
            && (cached.generation, cached.pending) == (generation, pending)
        {
            return cached.bank.clone();
        }
        // Supply the character's limits before clipping to any bank. The personal
        // page may already be full or empty, and its balance can be unknown.
        let [carried, _, level] = key.2;
        let limits = StashView {
            opened: personal.opened,
            close_deferrals: personal.close_deferrals,
            max_deposit: carried,
            max_withdraw: max_withdraw(carried, Some(u32::MAX), level),
            ..Default::default()
        };
        let bank = match project(generation, &bytes, pending, &limits, items) {
            Ok(view) => Some(Arc::new(view)),
            Err(error) => {
                eprintln!("stash: shared Bank generation {generation} unavailable: {error}");
                None
            }
        };
        self.shared = Some(SharedProjection { generation, pending, bank: bank.clone() });
        bank
    }

    /// Reject events from an old open or a generation that was never drawable.
    pub fn shared_ready(&self, opened: u32, generation: u64) -> bool {
        self.cache.as_ref().is_some_and(|(_, page)| page.opened == opened)
            && self.shared.as_ref().is_some_and(|view| {
                view.generation == generation && !view.pending && view.bank.is_some()
            })
    }
}

#[cfg(test)]
mod tests {
    //! Synthetic packets, placeholder attributes and a catalog in the installed column layout.
    use super::*;
    use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMS_JSON, ItemCatalog, MISC, STRING_FILES, WEAPONS};
    use d2_items::items::{
        BodyLoc, InvPage, ItemAction, ItemBase, ItemBits, ItemCode as WireCode, ItemFlags, ItemLocation, ItemMode, ItemOwner, ItemPacket,
        ItemStop,
    };
    use std::collections::HashMap;

    struct Files(HashMap<&'static str, String>);

    impl CatalogFiles for Files {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
        }
        fn contains(&self, _: &str) -> bool {
            false
        }
    }

    fn live() -> LiveItems {
        let mut f = HashMap::new();
        f.insert(WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\n".to_owned());
        f.insert(ARMOR, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nCap\thelm\tcap\tcap\t2\t2\tinvcap\n".to_owned());
        f.insert(MISC, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\n".to_owned());
        f.insert(ITEMS_JSON, "[]".to_owned());
        f.insert(STRING_FILES[0], r#"[{"Key":"hax","enUS":"Hand Axe"},{"Key":"cap","enUS":"Cap"}]"#.to_owned());
        let mut l = LiveItems::new(Some(Arc::new(ItemCatalog::load(&Files(f), "enUS"))));
        l.set_player(ME);
        l
    }

    const F: u32 = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED;
    const ME: u32 = 1;
    const UNIT_PLAYER: u8 = 0;

    fn bits(location: ItemLocation, c: &[u8; 4]) -> ItemBits {
        ItemBits {
            flags: Some(ItemFlags(F)),
            format: Some(101),
            mode: Some(ItemMode::Stored),
            location: Some(location),
            base: Some(ItemBase::Code(WireCode(*c))),
            stop: Some(ItemStop::Tables),
            ..ItemBits::default()
        }
    }

    fn stored(x: u8, y: u8, page: InvPage) -> ItemLocation {
        ItemLocation::Stored { body_loc: BodyLoc::None, x, y, page: Some(page) }
    }

    /// 0x9C: the receiving client's own stored item.
    fn own(l: &mut LiveItems, id: u32, c: &[u8; 4], at: ItemLocation) {
        l.apply(&ItemPacket { opcode: 0x9c, action: ItemAction::PutInContainer, length: 0, component: 0, item_id: id, owner: None, item: bits(at, c) });
    }

    /// 0x9D: a stored item of another player.
    fn other(l: &mut LiveItems, id: u32, c: &[u8; 4], at: ItemLocation) {
        let owner = Some(ItemOwner { unit_type: UNIT_PLAYER, unit_id: 9 });
        l.apply(&ItemPacket { opcode: 0x9d, action: ItemAction::PutInContainer, length: 0, component: 0, item_id: id, owner, item: bits(at, c) });
    }

    fn attributes(pairs: &[(u16, u32)]) -> BTreeMap<u16, u32> {
        pairs.iter().copied().collect()
    }

    #[test]
    fn own_page_four_items_only_inside_the_server_grid() {
        let mut l = live();
        own(&mut l, 10, b"hax ", stored(0, 0, InvPage::Stash));
        own(&mut l, 11, b"cap ", stored(4, 6, InvPage::Stash));
        own(&mut l, 12, b"cap ", stored(5, 0, InvPage::Stash)); // 2 wide at column 5 of 6
        own(&mut l, 13, b"cap ", stored(0, 0, InvPage::Inventory));
        own(&mut l, 14, b"zzz ", stored(2, 0, InvPage::Stash)); // no catalog row
        other(&mut l, 15, b"cap ", stored(2, 2, InvPage::Stash));
        let view = build(&mut l, &BTreeMap::new(), server_grid(Variant::Expansion));
        assert_eq!(view.size, [6, 8]);
        let got: Vec<(u32, Location, [u8; 2], &str)> = view.items.iter().map(|i| (i.id, i.location, i.size, i.label.as_str())).collect();
        assert_eq!(
            got,
            [(10, Location::Bag { column: 0, row: 0 }, [1, 3], "Hand Axe"), (11, Location::Bag { column: 4, row: 6 }, [2, 2], "Cap")],
            "bag, other player's, unresolved and out-of-grid items are left out"
        );
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.contains("stash item 12") && n.contains("6x8")), "{notes:?}");
        // the Classic server grid (6 x 4) leaves item 11 (rows 6..8) out
        let classic = build(&mut l, &BTreeMap::new(), server_grid(Variant::Classic));
        assert_eq!(classic.items.iter().map(|i| i.id).collect::<Vec<_>>(), [10]);
        // nothing was moved or changed by the view
        assert_eq!(l.get(11).unwrap().place, Place::Stash { x: 4, y: 6 });
    }

    #[test]
    fn extended_personal_grid_and_planner_share_the_same_edge() {
        use crate::inventory_actions::plan_stash_move;
        use d2r_ui::stash_panel::{StashMove, StashPlace};
        let mut items = live();
        own(&mut items, 10, b"cap ", stored(0, 0, InvPage::Inventory));
        let request = StashMove {
            item_id: 10,
            from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }),
            to: StashPlace::Stash { column: 8, row: 8 },
        };
        assert!(plan_stash_move(&items, request, [10, 10]).is_ok());
        assert!(plan_stash_move(&items, request, [6, 8]).is_err());
        assert!(plan_stash_move(&items, StashMove {
            to: StashPlace::Stash { column: 9, row: 8 }, ..request
        }, [10, 10]).is_err());
        own(&mut items, 10, b"cap ", stored(8, 8, InvPage::Stash));
        let mut views = StashViews::default();
        let mut session = StashSession::default();
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        let attrs = BTreeMap::new();
        let page = views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        assert_eq!((page.size, page.items[0].id), ([10, 10], 10));
        assert!(views.publish(&session, &mut items, &attrs, Variant::Expansion).unwrap().items.is_empty());
    }

    #[test]
    fn shared_projection_reuses_only_the_current_confirmed_view() {
        let mut items = live();
        let mut views = StashViews::default();
        let mut session = StashSession::default();
        let attrs = BTreeMap::new();
        let project = |generation, _: &[u8], pending, _: &StashView, _: &mut LiveItems| {
            Ok(crate::presentation::SharedBank { generation, pending, ..Default::default() })
        };
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        let image = Some((7, Arc::<[u8]>::from([]), false));
        let bank = views.publish_shared(image.clone(), &mut items, project).unwrap();
        views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        let again = views.publish_shared(image.clone(), &mut items, project).unwrap();
        assert!(Arc::ptr_eq(&bank, &again));
        assert!(views.shared_ready(1, 7));
        assert!(!views.shared_ready(2, 7));
        assert!(!views.shared_ready(1, 6));
        let pending = views.publish_shared(Some((7, Arc::from([]), true)), &mut items, project).unwrap();
        assert!(pending.pending && !views.shared_ready(1, 7));
        assert!(views.publish_shared(None, &mut items, project).is_none());
        assert!(!views.shared_ready(1, 7));
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        let reopened = views.publish_shared(image, &mut items, project).unwrap();
        assert!(!Arc::ptr_eq(&bank, &reopened));
        assert!(!views.shared_ready(1, 7));
        assert!(views.shared_ready(2, 7));
    }

    #[test]
    fn shared_gold_ignores_personal_bank_limits() {
        let mut items = live();
        let mut views = StashViews::default();
        let mut session = StashSession::default();
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        // Keep the shared generation fixed while confirmed character inputs change.
        for (balance, carried, level, deposit, withdraw) in [
            (Some(2_500_000), Some(80_000), Some(12), Some(80_000), Some(40_000)),
            (Some(0), Some(80_000), Some(12), Some(80_000), Some(40_000)),
            (None, Some(80_000), Some(12), Some(80_000), Some(40_000)),
            (None, Some(80_000), None, Some(80_000), None),
            (None, None, Some(12), None, None),
        ] {
            let mut attrs = BTreeMap::new();
            for (stat, value) in [(STAT_GOLDBANK, balance), (STAT_GOLD, carried), (STAT_LEVEL, level)] {
                if let Some(value) = value {
                    attrs.insert(stat, value);
                }
            }
            let personal = views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
            match balance {
                // The flat 1.14d stash gold limit (2,500,000) is full.
                Some(2_500_000) => assert_eq!(personal.max_deposit, Some(0)),
                Some(0) => assert_eq!(personal.max_withdraw, Some(0)),
                _ => assert_eq!((personal.max_deposit, personal.max_withdraw), (None, None)),
            }
            let image = Some((7, Arc::<[u8]>::from([]), false));
            let bank = views.publish_shared(image, &mut items, |generation, _, pending, limits, _| {
                Ok(crate::presentation::SharedBank {
                    generation, pending, pages: vec![limits.clone()], ..Default::default()
                })
            }).unwrap();
            let page = &bank.pages[0];
            assert_eq!((page.max_deposit, page.max_withdraw), (deposit, withdraw));
            assert_eq!(page.opened, personal.opened);
        }
    }

    #[test]
    fn failed_shared_projection_is_hidden_and_retried_only_on_change() {
        let mut items = live();
        let mut views = StashViews::default();
        let mut session = StashSession::default();
        let attrs = BTreeMap::new();
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        let calls = std::cell::Cell::new(0);
        let reject = |_: u64, _: &[u8], _: bool, _: &StashView, _: &mut LiveItems| {
            calls.set(calls.get() + 1);
            Err(std::io::Error::other("invalid image"))
        };
        for (generation, pending, expected) in [(7, false, 1), (7, false, 1), (7, true, 2), (8, true, 3)] {
            views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
            assert!(views.publish_shared(Some((generation, Arc::from([]), pending)), &mut items, reject).is_none());
            assert!(!views.shared_ready(1, generation));
            assert_eq!(calls.get(), expected);
        }
        session.close();
        assert!(views.publish_grid(&session, &mut items, &attrs, [10, 10]).is_none());
        assert!(views.publish_shared(Some((8, Arc::from([]), true)), &mut items, reject).is_none());
        assert_eq!(calls.get(), 3);
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        assert!(views.publish_shared(Some((8, Arc::from([]), true)), &mut items, reject).is_none());
        assert_eq!(calls.get(), 4);
    }

    #[test]
    fn gold_comes_from_the_published_attributes_only() {
        let mut l = live();
        let view = build(&mut l, &attributes(&[(STAT_LEVEL, 12), (STAT_GOLD, 100_000), (STAT_GOLDBANK, 2_500_000)]), [6, 8]);
        assert_eq!((view.gold_bank, view.max_withdraw, view.max_deposit), (Some(2_500_000), Some(20_000), Some(0)));
        let view = build(&mut l, &attributes(&[(STAT_LEVEL, 12), (STAT_GOLD, 80_000), (STAT_GOLDBANK, 2_460_000)]), [6, 8]);
        assert_eq!((view.max_withdraw, view.max_deposit), (Some(40_000), Some(40_000)));
        let view = build(&mut l, &attributes(&[(STAT_LEVEL, 12), (STAT_GOLDBANK, 60_000)]), [6, 8]);
        assert_eq!((view.gold_bank, view.max_withdraw, view.max_deposit), (Some(60_000), None, None), "gold not published: unknown, not 0");
    }

    #[test]
    fn the_session_follows_the_server_open_and_the_host_close() {
        let mut s = StashSession::default();
        assert!(!s.is_open());
        for action in [0, 1, 6, 12, 15] {
            s.on_trade_ui(action);
        }
        assert!(!s.is_open(), "trade and other UI actions do not open the stash");
        s.on_trade_ui(UPDATEUI_OPENSTASH);
        assert!(s.is_open());
        s.on_trade_ui(6);
        assert!(s.is_open());
        s.on_trade_ui(UPDATEUI_CLOSETRADE);
        assert!(!s.is_open(), "12: the server holds no interaction");
        s.on_trade_ui(UPDATEUI_OPENSTASH);
        s.close();
        assert!(!s.is_open());
        s.on_trade_ui(UPDATEUI_OPENSTASH);
        s.on_trade_ui(UPDATEUI_CLOSESTASH);
        assert!(!s.is_open());
    }

    #[test]
    fn acknowledged_moves_retire_the_selection_before_a_same_cell_return() {
        use crate::inventory_actions::{Ended, InventoryActions};
        use d2r_ui::{
            assets::{Assets, GameReader},
            inventory::{Inventory, Item, icon_sheet},
            stash_panel::{StashFrame, StashLayout, StashMove, StashPanel, StashPlace},
            text::Fonts,
            ui::{Input, Ui, UiState},
        };
        use d2_gs::{d2gs::WorldEvent, item_commands::{GridCell, ItemCommand, ItemGuid, StoragePage}};

        let reader = GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut ui_state = UiState::default();

        for variant in [Variant::Classic, Variant::Expansion] {
            let layout = StashLayout::load(&assets, variant).unwrap();
            let grid = server_grid(variant);
            let mut items = live();
            let mut actions = InventoryActions::new();
            actions.set_player(ME);
            actions.set_in_town(true);
            actions.set_open_page(Some(StoragePage::Stash));
            let mut session = StashSession::default();
            let mut views = StashViews::default();
            let mut panel = StashPanel::default();
            let old = StashPlace::Stash { column: 1, row: 0 };
            let bag_location = Location::Bag { column: 4, row: 1 };
            let bag = StashPlace::Inventory(bag_location);
            let id = 60;
            let guid = ItemGuid(id);
            let mut attrs = attributes(&[(STAT_LEVEL, 1), (STAT_GOLD, 10), (STAT_GOLDBANK, 20)]);

            let reply = |items: &mut LiveItems, actions: &mut InventoryActions, action, mode, at, now| {
                let item = ItemBits { mode: Some(mode), ..bits(at, b"cap ") };
                let owner = (action == ItemAction::RemoveFromContainer).then_some(ItemOwner { unit_type: UNIT_PLAYER, unit_id: ME });
                let packet = ItemPacket { opcode: if owner.is_some() { 0x9d } else { 0x9c }, action, length: 0, component: 0, item_id: id, owner, item };
                items.apply(&packet);
                actions.on_world_event(&WorldEvent::Item(packet), items, now)
            };
            let stash_cell = stored(1, 0, InvPage::Stash);
            let inventory_cell = stored(4, 1, InvPage::Inventory);
            let _ = reply(&mut items, &mut actions, ItemAction::PutInContainer, ItemMode::Stored, stash_cell, 0);

            let mut frame = |panel: &mut StashPanel, view: &StashView, select: bool, modal: bool| {
                let borrowed: Vec<_> = view.items.iter().map(|item| Item {
                    id: item.id, label: &item.label, location: item.location, size: item.size,
                    icon: item.art.as_deref().and_then(icon_sheet),
                }).collect();
                let stash = Inventory { size: view.size, equipment: &[], items: &borrowed };
                panel.set_page(Some(view.opened), view.incomplete_footprints);
                panel.set_open(true);
                // The network has processed both replies before this frame, so the cursor is empty in its snapshot.
                panel.set_server_cursor(None);
                panel.block_input(modal);
                if select {
                    assert!(panel.activate_stash(&stash, None, (2, 1)).is_none(), "select the lower-right cell");
                }
                let input = Input::default();
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
                let snapshot = StashFrame { stash: &stash, gold_bank: view.gold_bank, carried: None, inventory: None };
                assert_eq!(panel.draw(&mut ui, &layout, &snapshot), None);
                panel.selected_item(&stash)
            };

            session.on_trade_ui(UPDATEUI_OPENSTASH);
            let original = views.publish(&session, &mut items, &attrs, variant).unwrap();
            assert_eq!(frame(&mut panel, &original, true, false), Some(id));
            let pending = actions.on_stash_move(StashMove { item_id: id, from: old, to: bag }, &items, grid, 1, &|_| Ok(())).unwrap();
            assert_eq!(pending.send, Some(ItemCommand::PickUpStoredItem { item: guid }));
            assert!(Arc::ptr_eq(&views.publish(&session, &mut items, &attrs, variant).unwrap(), &original));
            let cursor = reply(&mut items, &mut actions, ItemAction::RemoveFromContainer, ItemMode::OnCursor, stash_cell, 2);
            assert_eq!(cursor.send, Some(ItemCommand::PlaceCursorItem { item: guid, cell: GridCell { x: 4, y: 1 }, page: StoragePage::Inventory }));
            let placed = reply(&mut items, &mut actions, ItemAction::PutInContainer, ItemMode::Stored, inventory_cell, 3);
            assert_eq!(placed.report.map(|report| report.ended), Some(Ended::Done));
            assert!(items.cursor_view().is_none());
            let empty = views.publish(&session, &mut items, &attrs, variant).unwrap();
            assert_eq!(empty.opened, original.opened);
            assert!(empty.items.is_empty());
            assert_eq!(frame(&mut panel, &empty, false, variant == Variant::Classic), None);

            let pending = actions.on_stash_move(StashMove { item_id: id, from: bag, to: old }, &items, grid, 4, &|_| Ok(())).unwrap();
            assert_eq!(pending.send, Some(ItemCommand::PickUpStoredItem { item: guid }));
            let cursor = reply(&mut items, &mut actions, ItemAction::RemoveFromContainer, ItemMode::OnCursor, inventory_cell, 5);
            assert_eq!(cursor.send, Some(ItemCommand::PlaceCursorItem { item: guid, cell: GridCell { x: 1, y: 0 }, page: StoragePage::Stash }));
            let placed = reply(&mut items, &mut actions, ItemAction::PutInContainer, ItemMode::Stored, stash_cell, 6);
            assert_eq!(placed.report.map(|report| report.ended), Some(Ended::Done));
            let returned = views.publish(&session, &mut items, &attrs, variant).unwrap();
            assert_eq!(returned.opened, original.opened);
            assert_eq!(returned.items.iter().map(|item| (item.id, item.location)).collect::<Vec<_>>(), [(id, Location::Bag { column: 1, row: 0 })]);
            assert_eq!(frame(&mut panel, &returned, false, false), None, "same GUID and cell do not revive the old carry");

            assert_eq!(frame(&mut panel, &returned, true, false), Some(id), "a fresh click can select it again");
            session.close();
            assert!(views.publish(&session, &mut items, &attrs, variant).is_none());
            attrs.insert(STAT_GOLDBANK, 25);
            session.on_trade_ui(UPDATEUI_OPENSTASH);
            let reopened = views.publish(&session, &mut items, &attrs, variant).unwrap();
            assert_eq!((reopened.opened, reopened.gold_bank), (original.opened + 1, Some(25)));
            assert_eq!(frame(&mut panel, &reopened, false, false), None, "the window may skip the closed snapshot");
        }
    }

    #[test]
    fn deposit_prefill_follows_confirmed_updates_in_one_open() {
        use crate::presentation::{Snapshot, model::gold_frame};
        use d2r_ui::{
            assets::{Assets, GameReader},
            inventory::gold_drop::{GoldDropDialog, GoldDropEvent, GoldDropKey, GoldDropLayout},
            stash_panel::GoldTransfer,
            text::Fonts,
            ui::{Input, Ui, UiState},
        };

        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(GameReader::new().expect("installed game files"))).unwrap();
        let layout = GoldDropLayout::load(&assets).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let input = Input::default();
        let mut session = StashSession::default();
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        let mut views = StashViews::default();
        let mut items = live();
        let mut snapshot = Snapshot::default();
        let mut dialog = GoldDropDialog::default();
        let mut first = true;
        // Keep the carried amount and open generation fixed. Only confirmed bank updates change.
        for (bank, expected, enter, sent) in [
            (0, 989_997, false, None),
            (2_499_990, 10, false, None),
            (0, 989_997, false, None),
            (2_500_000, 0, false, None),
            (2_499_990, 10, false, None),
            (0, 989_997, true, None),
            (0, 989_997, true, Some(GoldDropEvent::Confirm(989_997))),
        ] {
            let attrs = attributes(&[(STAT_LEVEL, 99), (STAT_GOLD, 989_997), (STAT_GOLDBANK, bank)]);
            snapshot.gold = attrs.get(&STAT_GOLD).copied();
            snapshot.stash = views.publish_grid(&session, &mut items, &attrs, [6, 8]);
            let stash = snapshot.stash.as_ref().unwrap();
            assert_eq!((stash.opened, stash.gold_bank), (1, Some(bank)));
            let frame = gold_frame(&snapshot, Some(GoldTransfer::Deposit));
            assert_eq!(frame.max, Some(expected));
            if first {
                dialog.open_transfer(frame.max);
                first = false;
            }
            assert!(dialog.is_open());
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
            let event = dialog.draw_with_key_events(&mut ui, &layout, &frame, enter.then_some(GoldDropKey::Enter));
            assert_eq!(event, sent);
            assert_eq!(dialog.amount(), if event.is_some() { None } else { frame.max });
        }
        assert!(!dialog.is_open());
    }

    #[test]
    fn deferred_stash_close_republishes_only_the_matching_open() {
        let mut items = live();
        let mut views = StashViews::default();
        let mut session = StashSession::default();
        let attrs = attributes(&[(STAT_LEVEL, 1), (STAT_GOLD, 10), (STAT_GOLDBANK, 20)]);
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        let before = views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        session.defer_close(before.opened);
        let retry = views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        assert_eq!(retry.opened, before.opened);
        assert_eq!(retry.close_deferrals, before.close_deferrals.wrapping_add(1));
        assert_eq!((retry.gold_bank, retry.size), (Some(20), [10, 10]));
        session.close();
        session.defer_close(before.opened);
        assert!(views.publish_grid(&session, &mut items, &attrs, [10, 10]).is_none());
        session.on_trade_ui(UPDATEUI_OPENSTASH);
        let next = views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        assert_ne!(next.opened, before.opened);
        session.defer_close(before.opened);
        let unchanged = views.publish_grid(&session, &mut items, &attrs, [10, 10]).unwrap();
        assert!(Arc::ptr_eq(&next, &unchanged));
    }

    #[test]
    fn published_views_are_cached_until_a_change_and_none_while_closed() {
        let mut l = live();
        let mut views = StashViews::default();
        let mut s = StashSession::default();
        let attrs = attributes(&[(STAT_LEVEL, 1), (STAT_GOLD, 10), (STAT_GOLDBANK, 20)]);
        assert!(views.publish(&s, &mut l, &attrs, Variant::Expansion).is_none(), "closed");
        s.on_trade_ui(UPDATEUI_OPENSTASH);
        let a = views.publish(&s, &mut l, &attrs, Variant::Expansion).unwrap();
        let b = views.publish(&s, &mut l, &attrs, Variant::Expansion).unwrap();
        assert!(Arc::ptr_eq(&a, &b), "unchanged state: the cached view");
        own(&mut l, 10, b"hax ", stored(0, 0, InvPage::Stash));
        let c = views.publish(&s, &mut l, &attrs, Variant::Expansion).unwrap();
        assert!(!Arc::ptr_eq(&b, &c) && c.items.len() == 1, "an item change rebuilds");
        let d = views.publish(&s, &mut l, &attributes(&[(STAT_LEVEL, 1), (STAT_GOLD, 5), (STAT_GOLDBANK, 25)]), Variant::Expansion).unwrap();
        assert_eq!((d.gold_bank, d.max_withdraw), (Some(25), Some(25)), "a stash attribute change rebuilds");
        let e = views.publish(&s, &mut l, &attrs, Variant::Classic).unwrap();
        assert_eq!(e.size, [6, 4]);
        assert_eq!((c.size, c.items[0].id, c.opened), ([6, 8], 10, 1), "the presenter's stash (presentation model test)");
        let f = views.publish(&s, &mut l, &attrs, Variant::Classic).unwrap();
        s.on_trade_ui(UPDATEUI_OPENSTASH);
        let g = views.publish(&s, &mut l, &attrs, Variant::Classic).unwrap();
        assert!(!Arc::ptr_eq(&f, &g) && g.opened == 2, "a new server open is a new view (a locally closed panel reopens)");
    }
}
