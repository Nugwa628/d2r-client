//! The Horadric Cube, seen from the game state: builds the cube panel's published state
//! (`d2r_ui::horadric_cube_panel`, presenter `presentation::cube`) from state the client already decodes. Nothing
//! here sends a command, holds network state or changes an item.
//!
//! Inputs, all existing decoded state:
//! - the open state: `d2_gs::cube_commands::CubeSession`, fed with every parsed server 0x77 action (21
//!   opens, 12 closes) and closed by the host;
//! - items: the character's own items whose last packet placed them on the cube page (`live_items::Place::Cube`, from
//!   item packets with `InvPage::Cube`, owner = the local player, `LiveItems::is_local`), resolved by the bag view's
//!   catalog rules ([`LiveItems::resolve_view`]). An item of another unit, an unresolved item or a footprint outside
//!   the grid is left out with a note (never a guessed item).
//!
//! The installed `inventory.txt` row "Transmogrify Box Page 1" defines a 3 x 4 grid
//! (`horadric_cube_panel::SERVER_GRID`). `d2_gs::cube_commands` handles the open event (item spell 7,
//! 0x77 21) and the close and transmute commands for 1.14d. D2R parity is unconfirmed.
//!
//! [`build`] requests nothing. [`CubeViews::publish`] enables moves through `crate::cube_actions` while the
//! cube is the guard's open page. The caller supplies `CubeButtons::transmute_ready` from confirmed state
//! before the panel can request 0x4F 24.

use std::sync::Arc;

use d2r_ui::inventory::Location;
use d2_gs::cube_commands::CubeSession;

use crate::live_items::{LiveItems, Place};
use crate::presentation::ItemView;
/// The presentation contract's cube view (one type; the window reads it from the snapshot).
pub use crate::presentation::CubeView;

/// The view of the character's cube page right now (no cache).
pub fn build(items: &mut LiveItems, size: [u8; 2]) -> CubeView {
    let mut notes = Vec::new();
    let mut found: Vec<ItemView> = Vec::new();
    let mut ids: Vec<u32> = items.items().filter(|i| matches!(i.place, Place::Cube { .. })).map(|i| i.id).collect();
    ids.sort_unstable();
    for id in ids {
        let Some(item) = items.get(id) else { continue };
        let Place::Cube { x, y } = item.place else { continue };
        if !items.is_local(item) {
            notes.push(format!("cube item {id}: not the local character's, not drawn"));
            continue;
        }
        let Some(view) = items.resolve_view(item, Location::Bag { column: x, row: y }, &mut notes) else { continue };
        let inside = u16::from(x) + u16::from(view.size[0]) <= u16::from(size[0]) && u16::from(y) + u16::from(view.size[1]) <= u16::from(size[1]);
        if !inside {
            notes.push(format!("cube item {id}: {}x{} at ({x}, {y}) leaves the {}x{} cube grid, not drawn", view.size[0], view.size[1], size[0], size[1]));
            continue;
        }
        found.push(view);
    }
    for note in notes {
        items.note(note);
    }
    CubeView { size, items: found, opened: 0, close_deferrals: 0, requests: false, transmute_ready: false }
}

/// The last published cube view, kept while nothing it depends on changed (one Arc per change).
#[derive(Default)]
pub struct CubeViews {
    cache: Option<((u64, u32, u32, bool), Arc<CubeView>)>,
    embedded_cache: Option<((u64, u32, bool), Arc<CubeView>)>,
}

impl CubeViews {
    /// The published cube while `session` is open, with item move requests on and Transmute armed as `transmute_ready`
    /// says (module note); None while closed.
    pub fn publish(&mut self, session: &CubeSession, items: &mut LiveItems, transmute_ready: bool) -> Option<Arc<CubeView>> {
        if !session.is_open() {
            return None;
        }
        let key = (items.revision(), session.opens(), session.close_deferrals(), transmute_ready);
        if let Some((k, view)) = &self.cache
            && *k == key
        {
            return Some(view.clone());
        }
        let grid = items.cube_grid();
        let view = Arc::new(CubeView {
            opened: session.opens(), close_deferrals: session.close_deferrals(),
            requests: true, transmute_ready, ..build(items, grid)
        });
        self.cache = Some((key, view.clone()));
        Some(view)
    }

    /// The published cube for the embedded Stash Cube while Stash is open and the player owns a cube.
    pub fn publish_embedded(&mut self, stash_opened: u32, items: &mut LiveItems, transmute_ready: bool) -> Arc<CubeView> {
        let key = (items.revision(), stash_opened, transmute_ready);
        if let Some((k, view)) = &self.embedded_cache
            && *k == key
        {
            return view.clone();
        }
        let grid = items.cube_grid();
        let view = Arc::new(CubeView {
            opened: stash_opened,
            close_deferrals: 0,
            requests: true,
            transmute_ready,
            ..build(items, grid)
        });
        self.embedded_cache = Some((key, view.clone()));
        view
    }
}

#[cfg(test)]
mod tests {
    //! Synthetic packets and a synthetic catalog in the installed column layout.
    use super::*;
    use d2r_ui::horadric_cube_panel::SERVER_GRID;
    use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMS_JSON, ItemCatalog, MISC, STRING_FILES, WEAPONS};
    use d2_gs::cube_commands::{UPDATEUI_CLOSETRADE, UPDATEUI_OPENCUBE};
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

    #[test]
    fn own_cube_page_items_only_inside_the_cube_grid() {
        let mut l = live();
        own(&mut l, 10, b"hax ", stored(0, 0, InvPage::Cube));
        own(&mut l, 11, b"cap ", stored(1, 2, InvPage::Cube));
        own(&mut l, 12, b"cap ", stored(2, 0, InvPage::Cube)); // 2 wide at column 2 of 3
        own(&mut l, 13, b"cap ", stored(0, 0, InvPage::Inventory));
        own(&mut l, 14, b"cap ", stored(0, 0, InvPage::Stash));
        own(&mut l, 15, b"zzz ", stored(1, 0, InvPage::Cube)); // no catalog row
        other(&mut l, 16, b"cap ", stored(1, 0, InvPage::Cube));
        let view = build(&mut l, SERVER_GRID);
        assert_eq!((view.size, view.requests, view.transmute_ready), ([3, 4], false, false), "build alone requests nothing");
        let got: Vec<(u32, Location, [u8; 2], &str)> = view.items.iter().map(|i| (i.id, i.location, i.size, i.label.as_str())).collect();
        assert_eq!(
            got,
            [(10, Location::Bag { column: 0, row: 0 }, [1, 3], "Hand Axe"), (11, Location::Bag { column: 1, row: 2 }, [2, 2], "Cap")],
            "bag, stash, other unit's, unresolved and out-of-grid items are left out"
        );
        let notes = l.take_notes();
        assert!(notes.iter().any(|n| n.contains("cube item 12") && n.contains("3x4")), "{notes:?}");
        assert_eq!(l.get(11).unwrap().place, Place::Cube { x: 1, y: 2 }, "nothing was moved by the view");
    }

    #[test]
    fn published_views_follow_the_server_open_and_are_cached() {
        let mut l = live();
        let mut views = CubeViews::default();
        let mut s = CubeSession::default();
        assert!(views.publish(&s, &mut l, true).is_none(), "closed");
        s.on_trade_ui(16);
        assert!(views.publish(&s, &mut l, true).is_none(), "the stash open is not the cube's");
        s.on_trade_ui(UPDATEUI_OPENCUBE);
        let a = views.publish(&s, &mut l, false).unwrap();
        let b = views.publish(&s, &mut l, false).unwrap();
        assert!(Arc::ptr_eq(&a, &b) && a.opened == 1 && a.items.is_empty());
        assert!(a.requests && !a.transmute_ready, "moves go to the planner; Transmute as the caller arms it");
        own(&mut l, 10, b"cap ", stored(0, 0, InvPage::Cube));
        let c = views.publish(&s, &mut l, false).unwrap();
        assert!(!Arc::ptr_eq(&b, &c) && c.items.len() == 1, "an item change rebuilds");
        let armed = views.publish(&s, &mut l, true).unwrap();
        assert!(!Arc::ptr_eq(&c, &armed) && armed.transmute_ready, "the arming is part of the change key");
        s.on_trade_ui(UPDATEUI_CLOSETRADE);
        assert!(views.publish(&s, &mut l, true).is_none(), "12: the server holds no interaction");
        s.on_trade_ui(UPDATEUI_OPENCUBE);
        let d = views.publish(&s, &mut l, false).unwrap();
        assert_eq!(d.opened, 2, "a new server open is a new view (a locally closed panel reopens)");
        s.close();
        assert!(views.publish(&s, &mut l, false).is_none());
    }
}
