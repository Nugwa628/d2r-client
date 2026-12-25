//! Item pictures of ground, cursor, belt, hireling, bag, stash, cube and shop items are asked for before their first draw.
use std::sync::Arc;

use d2r_ui::assets::{Assets, UiMode};

use crate::ground_pick::GroundItemView;

use super::super::{legacy_panels::classic_item_invfile, model};
use super::super::{
    BeltView, CubeView, HirelingView, HoverField, HoverSocketSlot, InventoryView, ItemView, SharedBank, Snapshot,
    StashView, VendorView,
};

/// The item views last sent, held so that an unchanged one is recognised by its address.
#[derive(Default)]
pub(super) struct Sent {
    legacy: bool,
    inventory: Option<Arc<InventoryView>>,
    cube: Option<Arc<CubeView>>,
    stash_cube: Option<Arc<CubeView>>,
    stash: Option<Arc<StashView>>,
    extra_pages: Option<Arc<[(u8, Vec<ItemView>)]>>,
    shared_bank: Option<Arc<SharedBank>>,
    vendor: Option<Arc<VendorView>>,
    belt: Option<Arc<BeltView>>,
    hireling: Option<Arc<HirelingView>>,
    ground_items: Option<Arc<Vec<GroundItemView>>>,
    cursor_art: Option<(Option<String>, Option<String>)>,
}

fn keep<T: ?Sized>(held: &mut Option<Arc<T>>, now: &Option<Arc<T>>) -> bool {
    let same = match (held.as_ref(), now.as_ref()) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    };
    if !same {
        held.clone_from(now);
    }
    !same
}

impl Sent {
    /// Whether any item view or the panel art (HD or Legacy 2D) differs from the last call.
    fn changed(&mut self, s: &Snapshot, legacy: bool) -> bool {
        let mode = std::mem::replace(&mut self.legacy, legacy) != legacy;
        let next_cursor = s.cursor_item.as_ref().map(|c| (c.art.clone(), c.classic_art.clone()));
        let cursor_changed = self.cursor_art != next_cursor;
        if cursor_changed {
            self.cursor_art = next_cursor;
        }
        // Every `keep` runs: each records its view.
        [
            mode,
            cursor_changed,
            keep(&mut self.inventory, &s.inventory),
            keep(&mut self.cube, &s.cube),
            keep(&mut self.stash_cube, &s.stash_cube),
            keep(&mut self.stash, &s.stash),
            keep(&mut self.extra_pages, &s.extra_pages),
            keep(&mut self.shared_bank, &s.shared_bank),
            keep(&mut self.vendor, &s.vendor),
            keep(&mut self.belt, &s.belt),
            keep(&mut self.hireling, &s.hireling),
            keep(&mut self.ground_items, &s.ground_items),
        ].contains(&true)
    }

    fn items(&self) -> impl Iterator<Item = &ItemView> {
        let bag = self.inventory.iter().flat_map(|v| &v.items);
        let cubes = self.cube.iter().chain(&self.stash_cube).flat_map(|v| &v.items);
        let stash = self.stash.iter().flat_map(|v| &v.items);
        let pages = self.extra_pages.iter().flat_map(|p| p.iter()).flat_map(|(_, items)| items);
        let shared = self.shared_bank.iter().flat_map(|b| &b.pages).flat_map(|p| &p.items);
        let shop = self.vendor.iter().flat_map(|v| &v.items).map(|s| &s.item);
        let merc = self.hireling.iter().flat_map(|h| &h.equipment);
        bag.chain(cubes).chain(stash).chain(pages).chain(shared).chain(shop).chain(merc)
    }

    fn extra_art_pairs(&self) -> impl Iterator<Item = (Option<&str>, Option<&str>)> {
        let sockets = self
            .items()
            .filter_map(|i| match &i.hover.socket_items {
                HoverField::Value(slots) => Some(slots.as_slice()),
                _ => None,
            })
            .flatten()
            .filter_map(|slot| match slot {
                HoverSocketSlot::Filled(f) => Some((f.art.as_deref(), f.classic_art.as_deref())),
                _ => None,
            });
        let belt = self.belt.iter().flat_map(|b| &b.items).map(|i| (i.art.as_deref(), i.classic_art.as_deref()));
        let ground = self.ground_items.iter().flat_map(|g| g.iter()).map(|i| (i.art.as_deref(), None));
        let cursor = self.cursor_art.iter().map(|(hd, classic)| (hd.as_deref(), classic.as_deref()));
        sockets.chain(belt).chain(ground).chain(cursor)
    }

    /// Sends the pictures of changed contents to the read-ahead; what was read or asked for is skipped there.
    pub(super) fn send(&mut self, assets: &Assets, snapshot: &Snapshot, mode: UiMode, legacy: bool) {
        assets.set_non_blocking_item_icons(true);
        if !self.changed(snapshot, legacy) {
            return;
        }
        if legacy {
            let mut invfiles: Vec<String> = self.items().filter_map(classic_item_invfile).collect();
            for (_, classic) in self.extra_art_pairs() {
                if let Some(c) = classic {
                    invfiles.push(c.to_owned());
                }
            }
            assets.read_ahead_legacy_items(invfiles.iter().map(String::as_str));
        } else {
            let icons = self
                .items()
                .map(|i| (i.art.as_deref(), i.classic_art.as_deref()))
                .chain(self.extra_art_pairs())
                .filter_map(|(hd, classic)| model::item_icon_for(mode, hd, classic));
            assets.read_ahead_item_icons(mode, icons);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ground_pick::{GroundAmount, GroundKey};
    use crate::presentation::{BeltItemView, CursorItemView, HoverSocketItem};
    use d2_items::items::ItemAction;

    #[test]
    fn contents_are_sent_once_per_change_and_again_when_the_panel_art_switches() {
        let mut sent = Sent::default();
        let mut snapshot = Snapshot::default();
        assert!(!sent.changed(&snapshot, false), "nothing to send yet");
        let item = |id| ItemView {
            id, label: "Cap".into(), size: [2, 2], location: d2r_ui::inventory::Location::Bag { column: 0, row: 0 },
            art: Some("items/armor/helmet/cap".into()), classic_art: None, usable: false, hover: Default::default(),
        };
        snapshot.inventory = Some(Arc::new(InventoryView { size: [10, 4], items: vec![item(1)] }));
        snapshot.stash = Some(Arc::new(StashView { items: vec![item(2), item(3)], ..Default::default() }));
        assert!(sent.changed(&snapshot, false));
        assert_eq!(sent.items().map(|i| i.id).collect::<Vec<_>>(), [1, 2, 3]);
        assert!(!sent.changed(&snapshot, false), "the same views");
        assert!(sent.changed(&snapshot, true), "Legacy 2D draws other files");
        snapshot.stash = None;
        assert!(sent.changed(&snapshot, true));
        assert_eq!(sent.items().count(), 1);
    }

    #[test]
    fn ground_cursor_belt_hireling_and_socket_items_are_read_ahead() {
        let mut sent = Sent::default();
        let mut snapshot = Snapshot::default();
        snapshot.ground_items = Some(Arc::new(vec![GroundItemView {
            key: GroundKey { id: 10, spawn: 1 },
            subtile: [1, 2],
            depth: 0.0,
            code: Some("r05".into()),
            label: Some("Eth Rune".into()),
            art: Some("data/hd/global/ui/items/misc/rune/eth_rune.sprite".into()),
            hover: Default::default(),
            action: ItemAction::AddToGround,
            mode: None,
            held_drop: false,
            refusal_replay: false,
            table: None,
            arrival: 1,
            amount: GroundAmount::None,
            size: Some([1, 1]),
            quality: None,
            quality_row: None,
        }]));
        snapshot.cursor_item = Some(CursorItemView {
            id: 11,
            label: "Ith Rune".into(),
            size: Some([1, 1]),
            art: Some("data/hd/global/ui/items/misc/rune/ith_rune.sprite".into()),
            classic_art: Some("data/global/items/invr06.dc6".into()),
            ethereal: false,
            quantity: None,
        });
        snapshot.belt = Some(Arc::new(BeltView {
            equipped: None,
            items: vec![BeltItemView {
                id: 12,
                slot: 0,
                label: "Healing Potion".into(),
                art: Some("data/hd/global/ui/items/misc/potion/healing_potion.sprite".into()),
                classic_art: None,
            }],
            tips: Vec::new(),
        }));
        let mut socketed = ItemView {
            id: 13,
            label: "Armor".into(),
            size: [2, 3],
            location: d2r_ui::inventory::Location::Equipment(3),
            art: Some("data/hd/global/ui/items/armor/armor/quilted_armor.sprite".into()),
            classic_art: None,
            usable: false,
            hover: Default::default(),
        };
        socketed.hover.socket_items = HoverField::Value(vec![HoverSocketSlot::Filled(HoverSocketItem {
            id: 14,
            label: "El Rune".into(),
            art: Some("data/hd/global/ui/items/misc/rune/el_rune.sprite".into()),
            classic_art: None,
        })]);
        snapshot.hireling = Some(Arc::new(HirelingView { equipment: vec![socketed], ..Default::default() }));

        assert!(sent.changed(&snapshot, false));
        let hd: Vec<_> = sent
            .items()
            .map(|i| (i.art.as_deref(), i.classic_art.as_deref()))
            .chain(sent.extra_art_pairs())
            .filter_map(|(hd, cl)| model::item_icon_for(UiMode::Hd, hd, cl))
            .collect();
        assert_eq!(
            hd,
            vec![
                "items/armor/armor/quilted_armor",
                "items/misc/rune/el_rune",
                "items/misc/potion/healing_potion",
                "items/misc/rune/eth_rune",
                "items/misc/rune/ith_rune",
            ]
        );
        assert!(!sent.changed(&snapshot, false));
    }
}
