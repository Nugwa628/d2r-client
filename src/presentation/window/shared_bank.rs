use super::{Action, Snapshot, item_hints};
use crate::presentation::{HoverQuality, ItemView, Location, SharedBank, StashView};
use d2_gs::stash::{Action as Request, Slot, Tab};
use d2r_ui::stash_panel::{GoldTransfer, StashMove, StashPanel, StashPlace};
use d2r_ui::stash_tabs::{AdvancedClick, PERSONAL, SHARED, StashTabs, shared_stash_item_allowed};

#[allow(dead_code)] // the window host and `m4-cl-wiring` consume these
pub(super) mod named;

/// Enforces Shared Stash item rules (no Horadric Cube, no duplicate unique charms per shared tab).
fn shared_item_allowed(item: &ItemView, dest: &StashView) -> bool {
    let is_unique = item.hover.quality == Some(HoverQuality::Unique);
    let existing: Vec<&str> = dest
        .items
        .iter()
        .filter(|other| other.id != item.id && other.hover.quality == Some(HoverQuality::Unique))
        .filter_map(|other| other.hover.base_code.as_deref())
        .collect();
    shared_stash_item_allowed(item.hover.base_code.as_deref(), is_unique, &existing).is_ok()
}

/// A personal open exists independently of projection success, including in classic.
fn epoch(snapshot: &Snapshot) -> Option<(u32, bool, Option<(u64, bool)>)> {
    let image = snapshot.shared_bank.as_ref().map(|bank| (bank.generation, bank.pending));
    Some((snapshot.stash.as_ref()?.opened, snapshot.shared_negotiated, image))
}

/// A bag cell as a stash request may name it: inside the bag, and in the first four rows for a server without
/// [`Snapshot::stash_bag_rows`].
fn bag_slot(snapshot: &Snapshot, x: u8, y: u8) -> Option<Slot> {
    let [columns, rows] = snapshot.inventory.as_ref()?.size;
    let rows = if snapshot.stash_bag_rows { rows } else { rows.min(4) };
    (x < columns && y < rows).then_some(Slot { tab: Tab::Backpack, x, y })
}

pub(super) fn retire_changed(
    previous: &Snapshot,
    next: &Snapshot,
    queue: &mut std::collections::VecDeque<super::MousePress>,
    trace: bool,
    over_bank: impl Fn([f32; 2]) -> bool,
) -> bool {
    if epoch(previous) == epoch(next) {
        return false;
    }
    queue.retain_mut(|press| {
        if !over_bank(press.cursor) {
            return true;
        }
        if trace {
            super::press_trace::finish(&mut press.trace, "bank-changed");
        }
        false
    });
    true
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Target {
    opened: u32,
    generation: u64,
    pub(super) view: (usize, u8),
}

/// The panel clears its local selection when an arrow changes the displayed page.
/// Keep only the original grid address and draw handle across that transition.
#[derive(Clone, Copy, Debug)]
pub(super) struct PageCarry {
    source: Target,
    id: u32,
    location: Location,
}

impl PageCarry {
    pub(super) fn pick(source: Target, item: &d2r_ui::inventory::Item<'_>) -> Self {
        Self { source, id: item.id, location: item.location }
    }

    pub(super) fn navigate(self, snapshot: &Snapshot, panel: &StashPanel, event: d2r_ui::stash_tabs::TabsEvent) -> Option<Self> {
        let d2r_ui::stash_tabs::TabsEvent::SharedPage(page) = event else { return None };
        let next = Target::current(snapshot, panel)?;
        if next.view != (SHARED, page) || snapshot.cursor_item.is_some() {
            return None;
        }
        self.item(snapshot.shared_bank.as_deref()?, next)?;
        Some(self)
    }

    pub(super) fn item(self, bank: &SharedBank, dest: Target) -> Option<&crate::presentation::ItemView> {
        let (Tab::Shared(a), Tab::Shared(b)) = (self.source.tab()?, dest.tab()?) else { return None };
        if a == b || a >= 5 || b >= 5 || bank.pending || bank.generation != self.source.generation
            || self.source.opened != dest.opened || self.source.generation != dest.generation
        {
            return None;
        }
        let source = bank.pages.get(usize::from(a))?;
        let destination = bank.pages.get(usize::from(b))?;
        if [source, destination].iter().any(|p| p.opened != dest.opened || p.size != [10, 10] || p.incomplete_footprints) {
            return None;
        }
        let item = source.items.iter().find(|i| i.id == self.id && i.location == self.location)?;
        let Location::Bag { column, row } = item.location else { return None };
        let [w, h] = item.size;
        (w > 0 && h > 0 && column.saturating_add(w) <= 10 && row.saturating_add(h) <= 10).then_some(item)
    }

    pub(super) fn movement(self, snapshot: &Snapshot, dest: Target, request: StashMove) -> Option<Action> {
        let item = self.item(snapshot.shared_bank.as_deref()?, dest)?;
        let Location::Bag { column: x, row: y } = item.location else { return None };
        let StashPlace::Stash { column, row } = request.to else { return None };
        let page = dest.grid(snapshot)?;
        if page.withdraw_only || request.item_id != self.id || request.from != StashPlace::Inventory(self.location)
            || !shared_item_allowed(item, page)
            || !d2r_ui::stash_panel::fits(&super::StashParts::new(page).inventory(), self.id, item.size, column, row)
        {
            return None;
        }
        dest.wrap(snapshot, Request::Move {
            from: Slot { tab: self.source.tab()?, x, y },
            to: Slot { tab: dest.tab()?, x: column, y: row },
            count: 0,
        })
    }
}

impl Target {
    pub(super) fn current(snapshot: &Snapshot, panel: &StashPanel) -> Option<Self> {
        let (opened, true, image) = epoch(snapshot)? else { return None };
        let (generation, pending) = image?;
        // A chosen named tab reads as Personal to the panel; its moves never take a stock stash action.
        if pending || !panel.is_open() || panel.tabs.selected_named().is_some() {
            return None;
        }
        let tab = panel.tabs.tab();
        let page = if tab == SHARED { panel.tabs.page() } else { 0 };
        let target = Self {
            opened,
            generation,
            view: (tab, page),
        };
        if tab <= SHARED {
            let grid = target.grid(snapshot)?;
            if grid.opened != opened || grid.size != [10, 10] {
                return None;
            }
        } else if !panel.tabs.is_advanced(tab) {
            return None;
        }
        Some(target)
    }

    fn tab(self) -> Option<Tab> {
        match self.view {
            (PERSONAL, 0) => Some(Tab::Personal),
            (SHARED, page) => Some(Tab::Shared(page)),
            _ => None,
        }
    }

    fn grid(self, snapshot: &Snapshot) -> Option<&StashView> {
        match self.tab()? {
            Tab::Personal => snapshot.stash.as_deref(),
            Tab::Shared(page) => snapshot.shared_bank.as_ref()?.pages.get(usize::from(page)),
            _ => None,
        }
    }

    pub(super) fn limit(self, snapshot: &Snapshot, direction: GoldTransfer) -> Option<u32> {
        let page = self.grid(snapshot)?;
        match direction {
            GoldTransfer::Deposit => page.max_deposit,
            GoldTransfer::Withdraw => page.max_withdraw,
        }
    }

    fn wrap(self, snapshot: &Snapshot, action: Request) -> Option<Action> {
        if epoch(snapshot) != Some((self.opened, true, Some((self.generation, false)))) || snapshot.cursor_item.is_some() {
            return None;
        }
        Some(Action::SharedBank {
            opened: self.opened,
            generation: self.generation,
            action,
        })
    }

    pub(super) fn deposit_all(self, snapshot: &Snapshot) -> Option<Action> {
        if !snapshot.shared_bank.as_deref().is_some_and(|b| b.advanced_enabled) {
            return None;
        }
        self.wrap(snapshot, Request::DepositAll)
    }

    pub(super) fn gold(self, snapshot: &Snapshot, direction: GoldTransfer, amount: u32) -> Option<Action> {
        if amount == 0 || amount > self.limit(snapshot, direction)? {
            return None;
        }
        let value = i32::try_from(amount).ok()?;
        let amount = match direction {
            GoldTransfer::Deposit => value,
            GoldTransfer::Withdraw => -value,
        };
        self.wrap(
            snapshot,
            Request::Gold {
                tab: self.tab()?,
                amount,
            },
        )
    }

    pub(super) fn movement(self, snapshot: &Snapshot, request: StashMove) -> Option<Action> {
        let page = self.grid(snapshot)?;
        if page.incomplete_footprints || (page.withdraw_only && matches!(request.to, StashPlace::Stash { .. })) {
            return None;
        }
        let slot = |place| match place {
            StashPlace::Stash { column: x, row: y } if x < 10 && y < 10 => Some(Slot { tab: self.tab()?, x, y }),
            StashPlace::Inventory(Location::Bag { column: x, row: y }) => bag_slot(snapshot, x, y),
            _ => None,
        };
        let from = slot(request.from)?;
        let to = slot(request.to)?;
        let items = if from.tab == Tab::Backpack {
            &snapshot.inventory.as_ref()?.items
        } else {
            &page.items
        };
        let Some(item) = items.iter().find(|i| {
            i.id == request.item_id
                && i.location
                    == (Location::Bag {
                        column: from.x,
                        row: from.y,
                    })
        }) else {
            return None;
        };
        if matches!(to.tab, Tab::Shared(_)) && from.tab != to.tab && !shared_item_allowed(item, page) {
            return None;
        }
        self.wrap(snapshot, Request::Move { from, to, count: 0 })
    }

    pub(super) fn shortcut(
        self,
        snapshot: &Snapshot,
        tabs: &StashTabs,
        bag: Option<u32>,
        stash: Option<u32>,
        ctrl: bool,
        shift: bool,
    ) -> Option<Action> {
        if !ctrl && !shift {
            return None;
        }
        let inv = snapshot.inventory.as_deref()?;
        if let Some(id) = bag {
            let item = inv.items.iter().find(|i| i.id == id)?;
            let Location::Bag { column: x, row: y } = item.location else {
                return None;
            };
            let from = bag_slot(snapshot, x, y)?;
            let personal_grid = ctrl && shift && self.view == (PERSONAL, 0);
            let advanced_enabled = snapshot.shared_bank.as_deref().is_some_and(|b| b.advanced_enabled);
            let code = item.hover.base_code.as_deref();
            let is_cube = code.is_some_and(|code| code.trim().eq_ignore_ascii_case("box"));
            let material = advanced_enabled && code.is_some_and(|code| tabs.has_material_slot(code));
            let slot_full = code.is_some_and(|code| tabs.slot_count(code) >= u32::from(d2_save::stash::MATERIAL_LIMIT));
            if !ctrl && shift && !advanced_enabled {
                return None;
            }
            if ((!ctrl && shift)
                || (material && !personal_grid && !(slot_full && self.grid(snapshot).is_some())))
                && !is_cube
            {
                return self.wrap(
                    snapshot,
                    Request::Deposit { from },
                );
            }
            let [column, row] = item_hints::stash_cell_for(self.grid(snapshot)?, item.size)?;
            self.movement(
                snapshot,
                StashMove {
                    item_id: id,
                    from: StashPlace::Inventory(item.location),
                    to: StashPlace::Stash { column, row },
                },
            )
        } else {
            let id = stash?;
            let item = self.grid(snapshot)?.items.iter().find(|i| i.id == id)?;
            let Location::Bag { column, row } = item.location else {
                return None;
            };
            if column >= 10 || row >= 10 {
                return None;
            }
            if shift && self.tab()? == Tab::Personal && snapshot.shared_bank.as_deref().is_some_and(|b| b.advanced_enabled) {
                return self.wrap(
                    snapshot,
                    Request::Deposit {
                        from: Slot {
                            tab: Tab::Personal,
                            x: column,
                            y: row,
                        },
                    },
                );
            }
            let [x, y] = item_hints::bag_cell_for(inv, item.size, &[], None)?;
            self.movement(
                snapshot,
                StashMove {
                    item_id: id,
                    from: StashPlace::Stash { column, row },
                    to: StashPlace::Inventory(Location::Bag { column: x, row: y }),
                },
            )
        }
    }

    pub(super) fn deposit_carried(
        self,
        snapshot: &Snapshot,
        tabs: &StashTabs,
        bag_item_id: u32,
    ) -> Option<Action> {
        if self.view.0 <= SHARED || !tabs.is_advanced(self.view.0) {
            return None;
        }
        let inv = snapshot.inventory.as_deref()?;
        let item = inv.items.iter().find(|i| i.id == bag_item_id)?;
        let Location::Bag { column: x, row: y } = item.location else {
            return None;
        };
        let from = bag_slot(snapshot, x, y)?;
        let code = item.hover.base_code.as_deref()?;
        if code.trim().eq_ignore_ascii_case("box") || !tabs.has_material_slot(code) {
            return None;
        }
        self.wrap(
            snapshot,
            Request::Deposit { from },
        )
    }

    pub(super) fn withdraw(self, snapshot: &Snapshot, tabs: &StashTabs, click: AdvancedClick, size: [u8; 2]) -> Option<Action> {
        if self.view != (click.tab, 0) || click.tab <= SHARED || !tabs.is_advanced(click.tab) {
            return None;
        }
        let bank: &SharedBank = snapshot.shared_bank.as_deref()?;
        let (_, index, available) = bank
            .materials
            .iter()
            .find(|(code, _, _)| code.trim().eq_ignore_ascii_case(click.code.trim()))?;
        if *available == 0 {
            return None;
        }
        let from = Slot::material(*index);
        let [x, y] = item_hints::bag_cell_for(snapshot.inventory.as_deref()?, size, &[], None)?;
        let to = bag_slot(snapshot, x, y)?;
        self.wrap(snapshot, Request::Move { from, to, count: 1 })
    }
}

#[cfg(test)]
mod tests {
    mod cross_page;
    mod named_tabs;
    use super::*;
    use crate::presentation::{InventoryView, ItemView};
    use d2r_ui::stash_tabs::StashCaps;
    use std::sync::Arc;

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/shared_bank/_hook_shared_bank_tests.rs"));

    fn item(id: u32, column: u8, row: u8) -> ItemView {
        ItemView {
            id,
            label: String::new(),
            size: [1, 1],
            location: Location::Bag { column, row },
            art: None,
            classic_art: None,
            usable: false,
            hover: Default::default(),
        }
    }

    fn fixture() -> (Snapshot, StashPanel) {
        let grid = StashView {
            opened: 4,
            size: [10, 10],
            items: vec![item(1, 9, 9)],
            max_withdraw: Some(5),
            ..Default::default()
        };
        let page = StashView {
            items: vec![item(2, 9, 9)],
            max_withdraw: Some(50),
            max_deposit: Some(30),
            ..grid.clone()
        };
        let bank = SharedBank {
            generation: 77,
            pages: vec![grid.clone(), page],
            materials: vec![("r01".into(), 0x1234, 2)],
            ..Default::default()
        };
        let snapshot = Snapshot {
            stash: Some(grid.into()),
            shared_negotiated: true,
            stash_advanced: true,
            shared_bank: Some(bank.into()),
            inventory: Some(
                InventoryView {
                    size: [10, 4],
                    items: vec![item(3, 0, 0)],
                }
                .into(),
            ),
            ..Default::default()
        };
        let mut panel = StashPanel::default();
        panel.set_open(true);
        panel.tabs.set_caps(StashCaps {
            shared_pages: 2,
            advanced: Some(vec![]),
            ..Default::default()
        });
        panel.tabs.load(
            || serde_json::json!({
                "fields": {"backgroundFile": ["personal"]},
                "children": [{"name": "advancedstash_gems", "children": [
                    {"type": "AdvancedStashSlotWidget", "fields": {"itemCode": "xyz"}}
                ]}]
            }),
            &Default::default(),
        );
        assert!(panel.tabs.select(SHARED));
        panel.tabs.set_page(1);
        (snapshot, panel)
    }

    #[test]
    fn stash_requests_reach_every_row_of_the_bag_only_when_the_server_takes_them() {
        let (mut snapshot, panel) = fixture();
        let target = Target::current(&snapshot, &panel).unwrap();
        for (height, offered, row, allowed) in [
            (4, false, 3, true), (4, true, 3, true), (4, true, 4, false),
            (6, false, 3, true), (6, false, 4, false), (6, false, 5, false),
            (6, true, 4, true), (6, true, 5, true), (6, true, 6, false),
        ] {
            snapshot.stash_bag_rows = offered;
            snapshot.inventory = Some(InventoryView { size: [10, height], items: vec![item(3, 0, row)] }.into());
            let bag = Slot { tab: Tab::Backpack, x: 0, y: row };
            let into = target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false);
            assert_eq!(into, expected(Request::Move { from: bag, to: Slot { tab: Tab::Shared(1), x: 0, y: 0 }, count: 0 }).filter(|_| allowed), "{height} rows, offered {offered}, row {row}");
            let back = StashMove { item_id: 2, from: StashPlace::Stash { column: 9, row: 9 }, to: StashPlace::Inventory(Location::Bag { column: 0, row }) };
            assert_eq!(target.movement(&snapshot, back).is_some(), allowed, "back to row {row}");
        }
    }

    fn expected(action: Request) -> Option<Action> {
        Some(Action::SharedBank {
            opened: 4,
            generation: 77,
            action,
        })
    }

    #[test]
    fn personal_requires_negotiation_and_a_ready_image_even_after_recovery() {
        let (mut snapshot, mut panel) = fixture();
        assert!(panel.tabs.select(PERSONAL));
        let target = Target::current(&snapshot, &panel).unwrap();
        let check_locked = |s: &Snapshot| {
            assert_eq!(Target::current(s, &panel), None);
            assert_eq!(target.shortcut(s, &panel.tabs, Some(3), None, true, false), None);
            assert_eq!(target.gold(s, GoldTransfer::Withdraw, 1), None);
            assert!((Action::CloseStash { opened: 4 }).matches_stash(s.stash.as_ref().map(|grid| grid.opened), None));
        };
        snapshot.shared_negotiated = false;
        check_locked(&snapshot);
        snapshot.shared_negotiated = true;
        let image = snapshot.shared_bank.take();
        check_locked(&snapshot); // Both initial absence and projection errors publish None.
        snapshot.shared_bank = image;
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).pending = true;
        check_locked(&snapshot);
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).pending = false;
        let ready = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(
            ready.gold(&snapshot, GoldTransfer::Withdraw, 1),
            expected(Request::Gold { tab: Tab::Personal, amount: -1 })
        );
        assert_eq!(
            ready.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false),
            expected(Request::Move {
                from: Slot { tab: Tab::Backpack, x: 0, y: 0 },
                to: Slot { tab: Tab::Personal, x: 0, y: 0 },
                count: 0,
            })
        );
    }

    #[test]
    fn queued_bank_press_cannot_cross_opens_or_projection_changes() {
        use super::super::{MouseButton, MousePress};
        let (ready, _) = fixture();
        let mut missing = ready.clone();
        missing.shared_bank = None;
        let mut classic = missing.clone();
        classic.shared_negotiated = false;
        let check = |a: &Snapshot, b: &Snapshot, via_closed: bool| {
            let mut queue = std::collections::VecDeque::new();
            let bag = [20., 30.];
            let outside = [500., 300.];
            assert!(MousePress::record(&mut queue, MouseButton::Left, false, true, bag, false));
            queue.back_mut().unwrap().bank_ctrl = true;
            assert!(MousePress::record(&mut queue, MouseButton::Right, false, true, outside, false));
            let hit = |cursor| cursor == bag;
            assert!(!retire_changed(a, a, &mut queue, false, hit));
            assert!(queue.front().unwrap().bank_ctrl);
            if via_closed {
                let closed = Snapshot::default();
                assert!(retire_changed(a, &closed, &mut queue, false, hit));
                assert!(retire_changed(&closed, b, &mut queue, false, hit));
            } else {
                assert!(retire_changed(a, b, &mut queue, false, hit));
            }
            assert_eq!(queue.len(), 1);
            assert_eq!(queue.pop_front().unwrap().cursor, outside);
        };
        for a in [&classic, &missing, &ready] {
            let mut b = (*a).clone();
            Arc::make_mut(b.stash.as_mut().unwrap()).opened += 1;
            check(a, &b, false);
            check(a, &b, true);
        }
        check(&classic, &missing, false);
        check(&missing, &ready, false);
        check(&ready, &missing, false);
        let mut pending = ready.clone();
        Arc::make_mut(pending.shared_bank.as_mut().unwrap()).pending = true;
        check(&ready, &pending, false);
        check(&pending, &ready, false);
    }

    #[test]
    fn grid_permission_is_independent_of_gold_and_allows_withdrawals() {
        let (mut snapshot, panel) = fixture();
        let target = Target::current(&snapshot, &panel).unwrap();
        let request = StashMove {
            item_id: 3,
            from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }),
            to: StashPlace::Stash { column: 0, row: 0 },
        };
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).pages[1].max_deposit = Some(0);
        let deposit = expected(Request::Move {
            from: Slot { tab: Tab::Backpack, x: 0, y: 0 },
            to: Slot { tab: Tab::Shared(1), x: 0, y: 0 },
            count: 0,
        });
        assert_eq!(target.gold(&snapshot, GoldTransfer::Deposit, 1), None);
        assert_eq!(target.movement(&snapshot, request), deposit);
        assert_eq!(target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), deposit);
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).pages[1].withdraw_only = true;
        assert_eq!(target.movement(&snapshot, request), None);
        assert_eq!(target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), None);
        let rearrange = StashMove { item_id: 2, from: StashPlace::Stash { column: 9, row: 9 }, ..request };
        assert_eq!(target.movement(&snapshot, rearrange), None);
        assert!(target.shortcut(&snapshot, &panel.tabs, None, Some(2), true, false).is_some());
    }

    #[test]
    fn page_and_gold_are_bound_to_the_visible_grid() {
        let (snapshot, mut panel) = fixture();
        let target = Target::current(&snapshot, &panel).unwrap();
        let tab = Tab::Shared(1);
        assert_eq!(
            target.gold(&snapshot, GoldTransfer::Withdraw, 50),
            expected(Request::Gold { tab, amount: -50 })
        );
        assert_eq!(
            target.gold(&snapshot, GoldTransfer::Deposit, 30),
            expected(Request::Gold { tab, amount: 30 })
        );
        assert_eq!(target.gold(&snapshot, GoldTransfer::Deposit, 31), None);
        assert_eq!(target.shortcut(&snapshot, &panel.tabs, None, Some(1), true, false), None);
        assert_eq!(
            target.shortcut(&snapshot, &panel.tabs, None, Some(2), true, false),
            expected(Request::Move {
                from: Slot { tab, x: 9, y: 9 },
                to: Slot {
                    tab: Tab::Backpack,
                    x: 0,
                    y: 1
                },
                count: 0
            })
        );
        assert!(panel.tabs.select(PERSONAL));
        let personal = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(personal.view, (PERSONAL, 0));
        assert_eq!(personal.gold(&snapshot, GoldTransfer::Withdraw, 6), None);
        assert_eq!(
            personal.shortcut(&snapshot, &panel.tabs, None, Some(1), false, true),
            expected(Request::Deposit {
                from: Slot {
                    tab: Tab::Personal,
                    x: 9,
                    y: 9
                }
            })
        );
    }

    #[test]
    fn ctrl_material_uses_empty_installed_slot_on_any_page_and_ctrl_shift_overrides_personal() {
        let (mut snapshot, mut panel) = fixture();
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).materials.clear();
        Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0].hover.base_code = Some("xyz".into());
        let from = Slot { tab: Tab::Backpack, x: 0, y: 0 };
        for tab in [SHARED, PERSONAL, 2, 3, 4] {
            assert!(panel.tabs.select(tab));
            let target = Target::current(&snapshot, &panel).unwrap();
            let shortcut = |shift| target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, shift);
            assert_eq!(shortcut(false), expected(Request::Deposit { from }));
            if tab == PERSONAL {
                assert_eq!(
                    shortcut(true),
                    expected(Request::Move {
                        from,
                        to: Slot { tab: Tab::Personal, x: 0, y: 0 },
                        count: 0,
                    })
                );
            } else {
                assert_eq!(shortcut(true), expected(Request::Deposit { from }));
            }
        }
    }

    #[test]
    fn ctrl_nonmaterial_moves_to_selected_grid_and_plain_click_is_not_a_shortcut() {
        let (mut snapshot, mut panel) = fixture();
        Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0].hover.base_code = Some("abc".into());
        let target = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(target.shortcut(&snapshot, &panel.tabs, Some(3), None, false, false), None);
        assert_eq!(
            target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false),
            expected(Request::Move {
                from: Slot { tab: Tab::Backpack, x: 0, y: 0 },
                to: Slot { tab: Tab::Shared(1), x: 0, y: 0 },
                count: 0,
            })
        );
        assert!(panel.tabs.select(2));
        let advanced = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(advanced.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), None);
    }

    #[test]
    fn advanced_slot_uses_canonical_index_and_shift_uses_backpack() {
        let (mut snapshot, mut panel) = fixture();
        assert!(panel.tabs.select(4));
        let target = Target::current(&snapshot, &panel).unwrap();
        let click = AdvancedClick {
            tab: 4,
            code: "r01".into(),
            ctrl: false,
            shift: false,
        };
        assert_eq!(
            target.withdraw(&snapshot, &panel.tabs, click.clone(), [1, 1]),
            expected(Request::Move {
                from: Slot {
                    tab: Tab::Materials,
                    x: 0x34,
                    y: 0x12
                },
                to: Slot {
                    tab: Tab::Backpack,
                    x: 0,
                    y: 1
                },
                count: 1,
            })
        );
        assert_eq!(
            target.shortcut(&snapshot, &panel.tabs, Some(3), None, false, true),
            expected(Request::Deposit {
                from: Slot {
                    tab: Tab::Backpack,
                    x: 0,
                    y: 0
                }
            })
        );
        assert_eq!(target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), None);
        assert_eq!(target.withdraw(&snapshot, &panel.tabs, click.clone(), [10, 4]), None);
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).materials[0].2 = 0;
        assert_eq!(target.withdraw(&snapshot, &panel.tabs, click, [1, 1]), None);
    }

    #[test]
    fn direct_deposits_reject_sources_outside_the_wire_grid() {
        let (mut snapshot, mut panel) = fixture();
        assert!(panel.tabs.select(PERSONAL));
        let target = Target::current(&snapshot, &panel).unwrap();
        for (column, row) in [(10, 0), (0, 4)] {
            let bag = &mut Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0];
            bag.hover.base_code = Some("xyz".into());
            bag.location = Location::Bag { column, row };
            assert_eq!(target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), None);
        }
        for (column, row) in [(10, 0), (0, 10)] {
            Arc::make_mut(snapshot.stash.as_mut().unwrap()).items[0].location = Location::Bag { column, row };
            assert_eq!(target.shortcut(&snapshot, &panel.tabs, None, Some(1), false, true), None);
        }
    }

    #[test]
    fn recovered_material_image_with_99_dispatches_one_from_the_new_generation() {
        let (mut snapshot, mut panel) = fixture();
        assert!(panel.tabs.select(2));
        let old = Target::current(&snapshot, &panel).unwrap();
        let click = AdvancedClick { tab: 2, code: "xyz".into(), ctrl: true, shift: false };
        let mut image = snapshot.shared_bank.take().unwrap();
        assert_eq!(Target::current(&snapshot, &panel), None);
        assert_eq!(old.withdraw(&snapshot, &panel.tabs, click.clone(), [1, 1]), None);
        let bank = Arc::make_mut(&mut image);
        bank.generation += 1;
        bank.materials = vec![("xyz".into(), 42, 99)];
        snapshot.shared_bank = Some(image);
        assert_eq!(old.withdraw(&snapshot, &panel.tabs, click.clone(), [1, 1]), None);
        let ready = Target::current(&snapshot, &panel).unwrap();
        let Some(Action::SharedBank { opened: 4, generation, action }) = ready.withdraw(&snapshot, &panel.tabs, click, [1, 1]) else {
            panic!("expected a material withdrawal");
        };
        assert_eq!(generation, 78);
        assert_eq!(
            action,
            Request::Move {
                from: Slot::material(42),
                to: Slot { tab: Tab::Backpack, x: 0, y: 1 },
                count: 1,
            }
        );
        let request = d2_gs::stash::Request { nonce: 1, generation, action };
        assert_eq!(d2_gs::stash::Request::decode(&request.encode().unwrap()).unwrap(), request);
        assert_eq!(snapshot.shared_bank.as_ref().unwrap().materials[0].2, 99);
    }

    #[test]
    fn stale_pending_and_closed_banks_reject_requests() {
        let (mut snapshot, mut panel) = fixture();
        let target = Target::current(&snapshot, &panel).unwrap();
        let tabs = panel.tabs.clone();
        let send = |snapshot: &Snapshot| target.shortcut(snapshot, &tabs, Some(3), None, false, true);
        let action = send(&snapshot).unwrap();
        assert!(action.matches_stash(Some(4), Some(true)));
        assert!(!action.matches_stash(Some(5), Some(true)));
        assert!(!action.matches_stash(Some(4), None));
        panel.set_open(false);
        assert!(Target::current(&snapshot, &panel).is_none());
        panel.set_open(true);
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).pending = true;
        assert!(Target::current(&snapshot, &panel).is_none());
        assert_eq!(send(&snapshot), None);
        let bank = Arc::make_mut(snapshot.shared_bank.as_mut().unwrap());
        bank.pending = false;
        bank.generation += 1;
        assert_eq!(send(&snapshot), None);
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).generation = 77;
        Arc::make_mut(snapshot.stash.as_mut().unwrap()).opened += 1;
        assert_eq!(send(&snapshot), None);
        snapshot.stash = None;
        assert!(Target::current(&snapshot, &panel).is_none());
        assert_eq!(send(&snapshot), None);
    }

    #[test]
    fn shared_stash_refuses_horadric_cube_and_duplicate_unique_charms() {
        let (mut snapshot, mut panel) = fixture();
        // Put Horadric Cube in backpack slot (0, 0).
        {
            let bag_item = &mut Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0];
            bag_item.hover.base_code = Some("box".into());
        }
        let shared_target = Target::current(&snapshot, &panel).unwrap();
        let move_to_shared = StashMove {
            item_id: 3,
            from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }),
            to: StashPlace::Stash { column: 0, row: 0 },
        };
        assert_eq!(shared_target.movement(&snapshot, move_to_shared), None, "Cube refused in Shared Stash");
        assert_eq!(shared_target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), None, "Ctrl+Click Cube refused in Shared Stash");
        assert_eq!(shared_target.shortcut(&snapshot, &panel.tabs, Some(3), None, false, true), None, "Shift+Click Cube never deposits to Materials");

        // Personal Stash still accepts the Horadric Cube.
        assert!(panel.tabs.select(PERSONAL));
        let personal_target = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(
            personal_target.movement(&snapshot, move_to_shared),
            expected(Request::Move {
                from: Slot { tab: Tab::Backpack, x: 0, y: 0 },
                to: Slot { tab: Tab::Personal, x: 0, y: 0 },
                count: 0,
            })
        );

        // Unique Small Charm (`cm1`, Annihilus) cannot duplicate into a Shared tab that already has one.
        assert!(panel.tabs.select(SHARED));
        panel.tabs.set_page(1);
        let shared_target = Target::current(&snapshot, &panel).unwrap();
        {
            let existing = &mut Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).pages[1].items[0];
            existing.hover.base_code = Some("cm1".into());
            existing.hover.quality = Some(HoverQuality::Unique);
            let bag_item = &mut Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0];
            bag_item.hover.base_code = Some("cm1".into());
            bag_item.hover.quality = Some(HoverQuality::Unique);
        }
        assert_eq!(shared_target.movement(&snapshot, move_to_shared), None, "duplicate unique cm1 refused");
        assert_eq!(shared_target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), None);

        // A non-unique Small Charm or a different Unique Charm (`cm2` Torch) is allowed.
        {
            let bag_item = &mut Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0];
            bag_item.hover.quality = Some(HoverQuality::Magic);
        }
        assert!(shared_target.movement(&snapshot, move_to_shared).is_some(), "magic cm1 allowed");
        {
            let bag_item = &mut Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0];
            bag_item.hover.base_code = Some("cm2".into());
            bag_item.hover.quality = Some(HoverQuality::Unique);
        }
        assert!(shared_target.movement(&snapshot, move_to_shared).is_some(), "distinct unique cm2 allowed");
    }

    fn seven_tab_layout_tree() -> serde_json::Value {
        let slot = |code: &str, x: i32, y: i32| {
            serde_json::json!({
                "type": "AdvancedStashSlotWidget",
                "fields": { "rect": { "x": x, "y": y, "width": 98, "height": 98 }, "itemCode": code }
            })
        };
        let overlay = |name: &str, file: &str| {
            serde_json::json!({
                "type": "ImageWidget",
                "name": name,
                "fields": { "rect": { "x": 86, "y": 212 }, "filename": file, "visible": false }
            })
        };
        let selector = |name: &str, label: &str| {
            serde_json::json!({
                "type": "ImageWidget",
                "name": name,
                "fields": { "rect": { "x": 98, "y": 1236, "width": 250, "height": 150 }, "filename": "sel_bg", "visible": false },
                "children": [
                    { "type": "TextBoxWidget", "fields": { "rect": { "x": 0, "y": 0, "width": 250, "height": 40 }, "text": label } },
                    { "type": "ButtonWidget", "fields": { "rect": { "x": 45, "y": 74, "width": 64, "height": 64 }, "filename": "left", "onClickMessage": "PanelManager:OpenPanel:SubPage" } },
                    { "type": "ButtonWidget", "fields": { "rect": { "x": 141, "y": 74, "width": 64, "height": 64 }, "filename": "right", "onClickMessage": "PanelManager:OpenPanel:SubPage" } }
                ]
            })
        };
        serde_json::json!({
            "type": "BankPanel",
            "fields": { "backgroundFile": ["personal", "shared", "gems", "materials", "runes"] },
            "children": [
                {
                    "type": "TabBarWidget",
                    "name": "BankTabs",
                    "fields": {
                        "textStrings": ["Personal", "Shared", "Gems", "Materials", "Runes", "Relics", "Orbs"]
                    }
                },
                {
                    "type": "Widget",
                    "name": "advancedstash_gems",
                    "children": [slot("gcv", 100, 220)]
                },
                overlay("mat_ov", "ov_mat"),
                {
                    "type": "Widget",
                    "name": "advancedstash_materials",
                    "children": [
                        slot("rvs", 200, 500),
                        slot("m01", 100, 220)
                    ]
                },
                overlay("relics_ov", "ov_relics"),
                overlay("orbs_ov", "ov_orbs"),
                {
                    "type": "Widget",
                    "name": "advancedstash_runes",
                    "children": [
                        slot("r01", 100, 220),
                        slot("A0+", 100, 220),
                        slot("!_B", 100, 220)
                    ]
                },
                selector("sel_p0", "Page 1"),
                selector("sel_p1", "Page 2")
            ]
        })
    }

    fn seven_tab_fixture() -> (Snapshot, StashPanel) {
        let (mut snapshot, mut panel) = fixture();
        panel.tabs.reload_layout();
        panel.tabs.load(seven_tab_layout_tree, &Default::default());
        panel.tabs.normalize_codes(|code| matches!(code, "!@B" | "A0+" | "gcv" | "rvs" | "m01" | "r01"));
        let bank = Arc::make_mut(snapshot.shared_bank.as_mut().unwrap());
        bank.materials = vec![
            ("a0+".into(), 0x0205, 4),
            ("!@b".into(), 0x0306, 2),
            ("m01".into(), 0x0103, 9),
        ];
        (snapshot, panel)
    }

    #[test]
    fn extended_advanced_tabs_withdraw_case_insensitively() {
        let (snapshot, mut panel) = seven_tab_fixture();
        assert!(panel.tabs.select(5));
        let tab5 = Target::current(&snapshot, &panel).unwrap();
        let click5 = AdvancedClick { tab: 5, code: "A0+".into(), ctrl: false, shift: false };
        assert_eq!(
            tab5.withdraw(&snapshot, &panel.tabs, click5.clone(), [1, 1]),
            expected(Request::Move {
                from: Slot::material(0x0205),
                to: Slot { tab: Tab::Backpack, x: 0, y: 1 },
                count: 1,
            })
        );
        assert!(panel.tabs.select(6));
        let tab6 = Target::current(&snapshot, &panel).unwrap();
        let click6 = AdvancedClick { tab: 6, code: "!@B".into(), ctrl: false, shift: false };
        assert_eq!(
            tab6.withdraw(&snapshot, &panel.tabs, click6, [1, 1]),
            expected(Request::Move {
                from: Slot::material(0x0306),
                to: Slot { tab: Tab::Backpack, x: 0, y: 1 },
                count: 1,
            })
        );
        assert_eq!(tab6.withdraw(&snapshot, &panel.tabs, click5, [1, 1]), None);
        let invalid = AdvancedClick { tab: 7, code: "A0+".into(), ctrl: false, shift: false };
        assert_eq!(tab6.withdraw(&snapshot, &panel.tabs, invalid, [1, 1]), None);
    }

    #[test]
    fn deposit_carried_deposits_stackable_items_and_ignores_non_stackable() {
        let (mut snapshot, mut panel) = seven_tab_fixture();
        let mut non_stack = item(4, 1, 0);
        non_stack.hover.base_code = Some("swd".into());
        let mut cube = item(5, 2, 0);
        cube.hover.base_code = Some("box".into());
        let mut equipped = item(6, 0, 0);
        equipped.location = Location::Equipment(1);
        equipped.hover.base_code = Some("a0+".into());
        {
            let inv = Arc::make_mut(snapshot.inventory.as_mut().unwrap());
            inv.items[0].hover.base_code = Some("!@b".into());
            inv.items.extend([non_stack, cube, equipped]);
        }
        let from = Slot { tab: Tab::Backpack, x: 0, y: 0 };
        for tab in [2, 3, 4, 5, 6] {
            assert!(panel.tabs.select(tab));
            let target = Target::current(&snapshot, &panel).unwrap();
            assert_eq!(target.deposit_carried(&snapshot, &panel.tabs, 3), expected(Request::Deposit { from }));
            assert_eq!(target.deposit_carried(&snapshot, &panel.tabs, 4), None);
            assert_eq!(target.deposit_carried(&snapshot, &panel.tabs, 5), None);
            assert_eq!(target.deposit_carried(&snapshot, &panel.tabs, 6), None);
        }
        assert!(panel.tabs.select(PERSONAL));
        let personal = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(personal.deposit_carried(&snapshot, &panel.tabs, 3), None);
    }

    #[test]
    fn ctrl_shortcut_deposits_across_extended_tabs_and_sub_pages() {
        let (mut snapshot, mut panel) = seven_tab_fixture();
        Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0].hover.base_code = Some("m01".into());
        let from = Slot { tab: Tab::Backpack, x: 0, y: 0 };

        assert!(panel.tabs.select(3));
        panel.tabs.set_sub_page(3, 1);
        assert_eq!(panel.tabs.sub_page(3), 1);
        let mat_p1 = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(mat_p1.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), expected(Request::Deposit { from }));

        for tab in [5, 6] {
            assert!(panel.tabs.select(tab));
            let target = Target::current(&snapshot, &panel).unwrap();
            assert_eq!(target.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), expected(Request::Deposit { from }));
        }
    }

    #[test]
    fn without_advanced_tabs_ctrl_moves_materials_to_visible_grid_and_blocks_deposit() {
        let (mut snapshot, mut panel) = seven_tab_fixture();
        snapshot.stash_bag_rows = true;
        snapshot.stash_advanced = false;
        Arc::make_mut(snapshot.shared_bank.as_mut().unwrap()).advanced_enabled = false;
        panel.tabs.set_caps(StashCaps { shared_pages: 2, advanced: None, shared_gold: None, cube: false });
        assert!(panel.tabs.select(SHARED));
        panel.tabs.set_page(1);
        Arc::make_mut(snapshot.inventory.as_mut().unwrap()).size = [10, 6];
        let bag = &mut Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0];
        bag.location = Location::Bag { column: 1, row: 5 };
        let from = Slot { tab: Tab::Backpack, x: 1, y: 5 };
        let to_shared = Slot { tab: Tab::Shared(1), x: 0, y: 0 };
        let to_personal = Slot { tab: Tab::Personal, x: 0, y: 0 };

        for code in ["r01", "gcv", "rvs", "!@b", "a0+", "m01"] {
            Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0].hover.base_code = Some(code.into());
            assert!(panel.tabs.select(SHARED));
            panel.tabs.set_page(1);
            let shared = Target::current(&snapshot, &panel).unwrap();
            assert_eq!(
                shared.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false),
                expected(Request::Move { from, to: to_shared, count: 0 }),
                "code {code} on shared page without advanced tabs"
            );
            assert_eq!(shared.shortcut(&snapshot, &panel.tabs, Some(3), None, false, true), None);
            assert_eq!(shared.deposit_all(&snapshot), None);

            assert!(panel.tabs.select(PERSONAL));
            let personal = Target::current(&snapshot, &panel).unwrap();
            assert_eq!(
                personal.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false),
                expected(Request::Move { from, to: to_personal, count: 0 }),
                "code {code} on personal page without advanced tabs"
            );
            assert_eq!(
                personal.shortcut(&snapshot, &panel.tabs, None, Some(1), false, true),
                expected(Request::Move {
                    from: Slot { tab: Tab::Personal, x: 9, y: 9 },
                    to: Slot { tab: Tab::Backpack, x: 0, y: 0 },
                    count: 0,
                })
            );
        }
    }

    #[test]
    fn full_material_slot_falls_back_to_visible_grid_on_ctrl_and_keeps_deposit_on_advanced_tab() {
        use d2r_ui::stash_tabs::AdvancedCount;
        let (mut snapshot, mut panel) = seven_tab_fixture();
        panel.tabs.set_caps(StashCaps {
            shared_pages: 2,
            advanced: Some(vec![
                AdvancedCount { code: "r01".into(), icon: None, count: 99 },
                AdvancedCount { code: "gcv".into(), icon: None, count: 98 },
            ]),
            shared_gold: None,
            cube: false,
        });
        let from = Slot { tab: Tab::Backpack, x: 0, y: 0 };

        // Slot at 98 still deposits directly into the material slot.
        Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0].hover.base_code = Some("gcv".into());
        assert!(panel.tabs.select(SHARED));
        panel.tabs.set_page(1);
        let shared = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(shared.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), expected(Request::Deposit { from }));

        // Slot at 99 falls back to the active grid on Ctrl+click, while Shift+click still sends Deposit.
        Arc::make_mut(snapshot.inventory.as_mut().unwrap()).items[0].hover.base_code = Some("r01".into());
        assert_eq!(
            shared.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false),
            expected(Request::Move { from, to: Slot { tab: Tab::Shared(1), x: 0, y: 0 }, count: 0 })
        );
        assert_eq!(shared.shortcut(&snapshot, &panel.tabs, Some(3), None, false, true), expected(Request::Deposit { from }));

        // On an advanced tab there is no grid to fall back to, so Deposit is still sent (server refuses at 99).
        assert!(panel.tabs.select(4));
        let runes = Target::current(&snapshot, &panel).unwrap();
        assert_eq!(runes.shortcut(&snapshot, &panel.tabs, Some(3), None, true, false), expected(Request::Deposit { from }));
    }
}
