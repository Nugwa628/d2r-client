//! Item pictures of the bag, stash, cube and shop are asked for as their contents arrive, before the first draw.
use std::sync::Arc;

use d2r_ui::assets::{Assets, UiMode};

use super::super::{legacy_panels::classic_item_invfile, model};
use super::super::{CubeView, InventoryView, ItemView, SharedBank, Snapshot, StashView, VendorView};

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
        // Every `keep` runs: each records its view.
        [
            mode,
            keep(&mut self.inventory, &s.inventory),
            keep(&mut self.cube, &s.cube),
            keep(&mut self.stash_cube, &s.stash_cube),
            keep(&mut self.stash, &s.stash),
            keep(&mut self.extra_pages, &s.extra_pages),
            keep(&mut self.shared_bank, &s.shared_bank),
            keep(&mut self.vendor, &s.vendor),
        ].contains(&true)
    }

    fn items(&self) -> impl Iterator<Item = &ItemView> {
        let bag = self.inventory.iter().flat_map(|v| &v.items);
        let cubes = self.cube.iter().chain(&self.stash_cube).flat_map(|v| &v.items);
        let stash = self.stash.iter().flat_map(|v| &v.items);
        let pages = self.extra_pages.iter().flat_map(|p| p.iter()).flat_map(|(_, items)| items);
        let shared = self.shared_bank.iter().flat_map(|b| &b.pages).flat_map(|p| &p.items);
        let shop = self.vendor.iter().flat_map(|v| &v.items).map(|s| &s.item);
        bag.chain(cubes).chain(stash).chain(pages).chain(shared).chain(shop)
    }

    /// Sends the pictures of changed contents to the read-ahead; what was read or asked for is skipped there.
    pub(super) fn send(&mut self, assets: &Assets, snapshot: &Snapshot, mode: UiMode, legacy: bool) {
        if !self.changed(snapshot, legacy) {
            return;
        }
        if legacy {
            let invfiles: Vec<String> = self.items().filter_map(classic_item_invfile).collect();
            assets.read_ahead_legacy_items(invfiles.iter().map(String::as_str));
        } else {
            assets.read_ahead_item_icons(mode, self.items().filter_map(|i| model::item_icon_for(mode, i.art.as_deref(), i.classic_art.as_deref())));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
