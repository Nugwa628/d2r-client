//! The `Item <op>` steps of the gate route driver through the window's own actions (`crate::item_parity`).

use std::io;

use d2r_ui::horadric_cube_panel::{CubeMove, CubePlace, SERVER_GRID};
use d2r_ui::stash_panel::{StashMove, StashPlace};

use crate::item_parity::{free_cell, Code, Expect, ItemOp, PlaceClass, Snapshot, OP_TIMEOUT_MS, SNAPSHOT_ENV};
use crate::live_items::{Holder, LiveItem, Place};
use crate::presentation::{Action, Location, MoveRequest};

use super::Network;

/// What the first tick of an op does.
enum Start {
    Send(Action, Expect, String),
    Done(Result<String, String>),
}

const BAG_GRID: [u8; 2] = [10, 4];

fn class(item: &LiveItem) -> Option<PlaceClass> {
    Some(match item.place {
        Place::Ground { .. } if item.holder == Holder::World => PlaceClass::Ground,
        Place::Cursor => PlaceClass::Cursor,
        Place::Bag { .. } => PlaceClass::Bag,
        Place::Belt(_) => PlaceClass::Belt,
        Place::Stash { .. } => PlaceClass::Stash,
        Place::Cube { .. } => PlaceClass::Cube,
        _ => return None,
    })
}

fn code_of(item: &LiveItem) -> &str {
    item.code.as_ref().map_or("?", |c| c.as_str())
}

impl Network {
    /// One tick of an `Item` step: the first sends the op's window action, the later ones wait for its server answer.
    pub(super) fn item_parity_step(&mut self, name: &'static str, op: ItemOp) -> (String, io::Result<bool>) {
        let now = self.now_ms();
        let running = self.movement_script.as_ref().and_then(|m| m.item_parity.running.clone()).filter(|r| r.0 == name);
        if let Some((_, since, expect)) = running {
            let verdict = self.item_parity_check(&expect);
            let finished = match verdict {
                Ok(detail) => Some(format!("items-parity {name}: {op:?} PASS {detail}")),
                Err(detail) if now >= since + OP_TIMEOUT_MS => Some(format!("items-parity {name}: {op:?} FAIL no server answer after {} ms: {detail}", now - since)),
                Err(_) => None,
            };
            return match finished {
                Some(line) => {
                    if let Some(m) = self.movement_script.as_mut() {
                        m.item_parity.running = None;
                    }
                    eprintln!("{line}");
                    (line, Ok(true))
                }
                None => {
                    self.again_now();
                    (format!("items-parity {name}: waiting for the server"), Ok(true))
                }
            };
        }
        if self.inventory.busy() || self.belt.busy() || self.cube_buttons.pending() {
            self.again_now();
            return (format!("items-parity {name}: an earlier item request still waits for the server"), Ok(true));
        }
        match self.item_parity_start(op) {
            Start::Send(action, expect, detail) => {
                if let Some(m) = self.movement_script.as_mut() {
                    if let (ItemOp::Drop(_), Expect::At { id, .. }) = (op, &expect) {
                        m.item_parity.dropped = Some(*id);
                    }
                    m.item_parity.running = Some((name, now, expect));
                }
                let sent = self.on_action(action);
                self.again_now();
                (format!("items-parity {name}: {op:?} sent {detail}"), sent)
            }
            Start::Done(r) => {
                let line = match r {
                    Ok(d) => format!("items-parity {name}: {op:?} PASS {d}"),
                    Err(d) => format!("items-parity {name}: {op:?} FAIL {d}"),
                };
                eprintln!("{line}");
                (line, Ok(true))
            }
        }
    }

    fn parity_bag_item(&self, code: Code) -> Option<(u32, u8, u8)> {
        let items = &self.world.items;
        items.items().filter(|i| items.is_local(i) && code.matches(code_of(i))).find_map(|i| match i.place {
            Place::Bag { x, y } => Some((i.id, x, y)),
            _ => None,
        })
    }

    fn parity_free(&self, grid: [u8; 2], page: fn(&Place) -> Option<(u8, u8)>, size: [u8; 2]) -> Option<(u8, u8)> {
        let items = &self.world.items;
        let taken: Vec<_> = items
            .items()
            .filter(|i| items.is_local(i))
            .filter_map(|i| page(&i.place).map(|(x, y)| ([x, y], items.footprint(i).unwrap_or([1, 1]))))
            .collect();
        free_cell(grid, taken, size)
    }

    fn parity_free_bag(&self, id: u32) -> Option<(u8, u8)> {
        let size = self.world.items.get(id).and_then(|i| self.world.items.footprint(i))?;
        self.parity_free(BAG_GRID, |p| match *p { Place::Bag { x, y } => Some((x, y)), _ => None }, size)
    }

    fn item_parity_start(&mut self, op: ItemOp) -> Start {
        let miss = |what: String| Start::Done(Err(what));
        let view = self.world.items.view();
        let worn = |loc: u8| view.items.iter().find(|i| i.location == Location::Equipment(loc)).map(|i| i.id);
        let attr = |id: u8| self.world.hud.attributes.get(&u16::from(id)).copied().unwrap_or(0);
        match op {
            ItemOp::Drop(code) => match self.parity_bag_item(code) {
                Some((id, column, row)) => Start::Send(
                    Action::DropCarriedItem { item_id: id, from: StashPlace::Inventory(Location::Bag { column, row }), stash_opened: None },
                    Expect::At { id, place: PlaceClass::Ground },
                    format!("drop {} id {id} from bag ({column},{row})", code.as_str()),
                ),
                None => miss(format!("no bag item {}", code.as_str())),
            },
            ItemOp::PickCursor | ItemOp::PickBag => {
                let to_cursor = op == ItemOp::PickCursor;
                let dropped = self.movement_script.as_ref().and_then(|m| m.item_parity.dropped);
                match dropped.and_then(|id| self.world.items.get(id)).filter(|i| class(i) == Some(PlaceClass::Ground)) {
                    Some(i) => Start::Send(
                        Action::PickUpGroundItem { item_id: i.id, spawn: i.spawn, to_cursor },
                        Expect::At { id: i.id, place: if to_cursor { PlaceClass::Cursor } else { PlaceClass::BagOrBelt } },
                        format!("pick up {} id {} to the {}", code_of(i), i.id, if to_cursor { "cursor" } else { "bag" }),
                    ),
                    None => miss(format!("the dropped item {dropped:?} is not on the ground")),
                }
            }
            ItemOp::PickGround(code) => {
                let hero = self.world.position.map(|p| (i32::from(p.x), i32::from(p.y)));
                let found = self
                    .world
                    .items
                    .items()
                    .filter(|i| class(i) == Some(PlaceClass::Ground) && code.matches(code_of(i)))
                    .min_by_key(|i| match (hero, i.place) {
                        (Some((hx, hy)), Place::Ground { x, y }) => (i32::from(x) - hx).abs() + (i32::from(y) - hy).abs(),
                        _ => i32::MAX,
                    });
                match found {
                    Some(i) => Start::Send(
                        Action::PickUpGroundItem { item_id: i.id, spawn: i.spawn, to_cursor: false },
                        Expect::At { id: i.id, place: PlaceClass::BagOrBelt },
                        format!("pick up ground {} id {} to bag", code_of(i), i.id),
                    ),
                    None => miss(format!("no ground item {}", code.as_str())),
                }
            }
            ItemOp::BagToCursor(code) => {
                let found = self.parity_bag_item(code).and_then(|(id, ..)| {
                    let player = self.world.player_id?;
                    let item = self.world.items.get(id)?;
                    let birth = crate::inventory_actions::BagBirth::read(player, item)?;
                    Some((id, birth))
                });
                match found {
                    Some((id, birth)) => Start::Send(
                        Action::PickBagItem(birth),
                        Expect::At { id, place: PlaceClass::Cursor },
                        format!("lift bag {} id {id} to cursor", code.as_str()),
                    ),
                    None => miss(format!("no bag item {} to lift to cursor", code.as_str())),
                }
            }
            ItemOp::SlotClick => Start::Send(
                Action::Wire(crate::wire::commands::WireCommand::SlotClick),
                Expect::SlotState { placed: true },
                "place cursor item into orifice slot".into(),
            ),
            ItemOp::SlotAccept => Start::Send(
                Action::Wire(crate::wire::commands::WireCommand::SlotAccept),
                Expect::SlotState { placed: false },
                "accept orifice item slot".into(),
            ),
            ItemOp::UseBag(code) => match self.parity_bag_item(code) {
                Some((id, ..)) => Start::Send(
                    Action::UseItem(id),
                    Expect::Targeting(id),
                    format!("use bag {} id {id}", code.as_str()),
                ),
                None => miss(format!("no bag item {}", code.as_str())),
            },
            ItemOp::Identify(code) => {
                let used = self.inventory.targeting().map(|g| g.0);
                let target = self
                    .world
                    .items
                    .items()
                    .find(|i| {
                        self.world.items.is_local(i)
                            && matches!(i.place, Place::Bag { .. })
                            && code.matches(code_of(i))
                            && !i.flags.is_some_and(|f| f.has(d2_items::items::ItemFlags::IDENTIFIED))
                    })
                    .map(|i| i.id);
                match (used, target) {
                    (Some(used), Some(target)) => Start::Send(
                        Action::UseItemOnItem { target, used },
                        Expect::Identified(target),
                        format!("identify {} id {target} with {used}", code.as_str()),
                    ),
                    (None, _) => miss("no active identify targeting item".into()),
                    (_, None) => miss(format!("no unidentified bag item {}", code.as_str())),
                }
            }
            ItemOp::CursorEquip(loc) => match self.world.items.cursor() {
                Some(c) => Start::Send(
                    Action::PlaceCursorItem { item_id: c.id, to: Location::Equipment(loc) },
                    Expect::Worn { id: c.id, loc },
                    format!("cursor {} id {} onto body location {loc} (worn there now: {:?})", code_of(c), c.id, worn(loc)),
                ),
                None => miss("no cursor item".into()),
            },
            ItemOp::CursorBag => match self.world.items.cursor().map(|c| c.id) {
                Some(id) => match self.parity_free_bag(id) {
                    Some((column, row)) => Start::Send(
                        Action::PlaceCursorItem { item_id: id, to: Location::Bag { column, row } },
                        Expect::At { id, place: PlaceClass::Bag },
                        format!("cursor id {id} into bag ({column},{row})"),
                    ),
                    None => miss(format!("no free bag cell for cursor item {id}")),
                },
                None => miss("no cursor item".into()),
            },
            ItemOp::Unequip(loc) => match worn(loc) {
                Some(id) => match self.parity_free_bag(id) {
                    Some((column, row)) => Start::Send(
                        Action::MoveItem(MoveRequest { item_id: id, from: Location::Equipment(loc), to: Location::Bag { column, row } }),
                        Expect::At { id, place: PlaceClass::Bag },
                        format!("body location {loc} id {id} into bag ({column},{row})"),
                    ),
                    None => miss(format!("no free bag cell for worn item {id}")),
                },
                None => miss(format!("nothing worn at body location {loc}")),
            },
            ItemOp::Equip(code, loc) => match self.parity_bag_item(code) {
                Some((id, column, row)) => Start::Send(
                    Action::MoveItem(MoveRequest { item_id: id, from: Location::Bag { column, row }, to: Location::Equipment(loc) }),
                    Expect::Worn { id, loc },
                    format!("bag {} id {id} onto body location {loc} (worn there now: {:?})", code.as_str(), worn(loc)),
                ),
                None => miss(format!("no bag item {}", code.as_str())),
            },
            ItemOp::Swap => {
                use d2_gs::ui_commands::ActiveWeaponSet;
                use crate::presentation::WeaponSet;
                match self.ui.weapon_set() {
                    Some(now) => {
                        let second = now == ActiveWeaponSet::First;
                        let to = if second { WeaponSet::Two } else { WeaponSet::One };
                        Start::Send(Action::SelectWeaponSet(to), Expect::Set(second), format!("weapon set {now:?} -> {to:?}"))
                    }
                    None => miss("no confirmed weapon set".into()),
                }
            }
            ItemOp::BeltUse(slot) => match self.world.items.belt().into_iter().find(|(s, _)| *s == slot) {
                Some((_, i)) => Start::Send(
                    Action::UseBelt { slot, item_id: i.id, on_merc: false },
                    Expect::BeltGone { slot, id: i.id },
                    format!("use belt slot {slot} {} id {}", code_of(i), i.id),
                ),
                None => miss(format!("belt slot {slot} is empty")),
            },
            ItemOp::BeltFill(code) => match self.parity_bag_item(code) {
                Some((id, ..)) => Start::Send(Action::StoredToBelt(id), Expect::At { id, place: PlaceClass::Belt }, format!("bag {} id {id} to the belt", code.as_str())),
                None => miss(format!("no bag item {}", code.as_str())),
            },
            ItemOp::ToStash(code) => match (self.stash.opened(), self.parity_bag_item(code)) {
                (Some(opened), Some((id, column, row))) => {
                    let size = self.world.items.get(id).and_then(|i| self.world.items.footprint(i)).unwrap_or([1, 1]);
                    match self.parity_free(self.stash_grid, |p| match *p { Place::Stash { x, y } => Some((x, y)), _ => None }, size) {
                        Some((sc, sr)) => Start::Send(
                            Action::MoveStashItem { opened, request: StashMove { item_id: id, from: StashPlace::Inventory(Location::Bag { column, row }), to: StashPlace::Stash { column: sc, row: sr } } },
                            Expect::At { id, place: PlaceClass::Stash },
                            format!("bag {} id {id} into stash ({sc},{sr}) of {:?}", code.as_str(), self.stash_grid),
                        ),
                        None => miss(format!("no free stash cell for {}", code.as_str())),
                    }
                }
                (None, _) => miss("the stash is not open".into()),
                (_, None) => miss(format!("no bag item {}", code.as_str())),
            },
            ItemOp::FromStash(code) => {
                let items = &self.world.items;
                let found = items.items().filter(|i| items.is_local(i) && code.matches(code_of(i))).find_map(|i| match i.place {
                    Place::Stash { x, y } => Some((i.id, x, y)),
                    _ => None,
                });
                match (self.stash.opened(), found) {
                    (Some(opened), Some((id, x, y))) => match self.parity_free_bag(id) {
                        Some((column, row)) => Start::Send(
                            Action::MoveStashItem { opened, request: StashMove { item_id: id, from: StashPlace::Stash { column: x, row: y }, to: StashPlace::Inventory(Location::Bag { column, row }) } },
                            Expect::At { id, place: PlaceClass::Bag },
                            format!("stash {} id {id} into bag ({column},{row})", code.as_str()),
                        ),
                        None => miss(format!("no free bag cell for {}", code.as_str())),
                    },
                    (None, _) => miss("the stash is not open".into()),
                    (_, None) => miss(format!("no stash item {}", code.as_str())),
                }
            }
            ItemOp::Deposit(n) | ItemOp::Withdraw(n) => match self.stash.opened() {
                Some(opened) => {
                    let (carried, banked) = (attr(14), attr(15));
                    if op == ItemOp::Deposit(n) {
                        Start::Send(
                            Action::StashDeposit { opened, amount: n },
                            Expect::Gold { carried: carried.saturating_sub(n), banked: banked + n },
                            format!("deposit {n} (carried {carried}, banked {banked})"),
                        )
                    } else {
                        Start::Send(
                            Action::StashWithdraw { opened, amount: n },
                            Expect::Gold { carried: carried + n, banked: banked.saturating_sub(n) },
                            format!("withdraw {n} (carried {carried}, banked {banked})"),
                        )
                    }
                }
                None => miss("the stash is not open".into()),
            },
            ItemOp::CubeOpen => match self.parity_bag_item(Code::parse("box").expect("cube code")) {
                Some((id, ..)) => Start::Send(Action::UseItem(id), Expect::CubeOpen, format!("use the Cube id {id}")),
                None => miss("no Cube in the bag".into()),
            },
            ItemOp::ToCube(code) => match (self.cube.opened(), self.parity_bag_item(code)) {
                (Some(_), Some((id, column, row))) => {
                    let size = self.world.items.get(id).and_then(|i| self.world.items.footprint(i)).unwrap_or([1, 1]);
                    match self.parity_free(SERVER_GRID, |p| match *p { Place::Cube { x, y } => Some((x, y)), _ => None }, size) {
                        Some((cc, cr)) => Start::Send(
                            Action::MoveCubeItem(CubeMove { item_id: id, from: CubePlace::Inventory(Location::Bag { column, row }), to: CubePlace::Cube { column: cc, row: cr } }),
                            Expect::At { id, place: PlaceClass::Cube },
                            format!("bag {} id {id} into Cube ({cc},{cr})", code.as_str()),
                        ),
                        None => miss(format!("no free Cube cell for {}", code.as_str())),
                    }
                }
                (None, _) => miss("the Cube is not open".into()),
                (_, None) => miss(format!("no bag item {}", code.as_str())),
            },
            ItemOp::FromCube(code) => {
                let items = &self.world.items;
                let found = items.items().filter(|i| items.is_local(i) && code.matches(code_of(i))).find_map(|i| match i.place {
                    Place::Cube { x, y } => Some((i.id, x, y)),
                    _ => None,
                });
                match (self.cube.opened(), found) {
                    (Some(_), Some((id, x, y))) => match self.parity_free_bag(id) {
                        Some((column, row)) => Start::Send(
                            Action::MoveCubeItem(CubeMove { item_id: id, from: CubePlace::Cube { column: x, row: y }, to: CubePlace::Inventory(Location::Bag { column, row }) }),
                            Expect::At { id, place: PlaceClass::Bag },
                            format!("Cube {} id {id} at ({x},{y}) into bag ({column},{row})", code.as_str()),
                        ),
                        None => miss(format!("no free bag cell for {}", code.as_str())),
                    },
                    (None, _) => miss("the Cube is not open".into()),
                    (_, None) => miss(format!("no Cube item {}", code.as_str())),
                }
            }
            ItemOp::Transmute(code) => match self.cube.opened() {
                Some(_) => Start::Send(Action::CubeTransmute, Expect::CubeOutput(code), format!("transmute (Cube holds {})", self.parity_cube_codes())),
                None => miss("the Cube is not open".into()),
            },
            ItemOp::CubeClose => match self.cube.opened() {
                Some(opened) => Start::Send(Action::CloseCube { opened }, Expect::CubeClosed, "close the Cube".into()),
                None => miss("the Cube is not open".into()),
            },
            ItemOp::Quests => Start::Send(Action::RequestQuestData, Expect::Quests(self.world.quests.revision()), "quest data request".into()),
            ItemOp::Save => match std::env::var_os(SNAPSHOT_ENV) {
                Some(path) => {
                    let snap = self.parity_snapshot();
                    match std::fs::write(&path, snap.to_text()) {
                        Ok(()) => Start::Done(Ok(format!("{} lines to {}", snap.lines.len(), std::path::Path::new(&path).display()))),
                        Err(e) => miss(format!("write {}: {e}", std::path::Path::new(&path).display())),
                    }
                }
                None => miss(format!("{SNAPSHOT_ENV} is not set")),
            },
            ItemOp::Compare => match std::env::var_os(SNAPSHOT_ENV).map(|p| std::fs::read_to_string(&p).map_err(|e| format!("read {}: {e}", std::path::Path::new(&p).display()))) {
                Some(Ok(text)) => {
                    let saved = Snapshot::from_text(&text);
                    let now = self.parity_snapshot();
                    let diff = saved.diff(&now);
                    if diff.is_empty() {
                        Start::Done(Ok(format!("{} lines equal after the rejoin", now.lines.len())))
                    } else {
                        Start::Done(Err(format!("{} differences after the rejoin: {}", diff.len(), diff.join(" | "))))
                    }
                }
                Some(Err(e)) => miss(e),
                None => miss(format!("{SNAPSHOT_ENV} is not set")),
            },
        }
    }

    fn parity_cube_codes(&self) -> String {
        let items = &self.world.items;
        let codes: Vec<String> = items
            .items()
            .filter(|i| items.is_local(i))
            .filter_map(|i| match i.place {
                Place::Cube { x, y } => Some(format!("{} ({x},{y})", code_of(i))),
                _ => None,
            })
            .collect();
        format!("{codes:?}")
    }

    fn item_parity_check(&mut self, expect: &Expect) -> Result<String, String> {
        let items = &self.world.items;
        match *expect {
            Expect::At { id, place } => {
                let Some(i) = items.get(id) else { return Err(format!("item {id} is gone")) };
                let now = class(i);
                let ok = now == Some(place) || (place == PlaceClass::BagOrBelt && matches!(now, Some(PlaceClass::Bag | PlaceClass::Belt)));
                let ground = if place == PlaceClass::Ground {
                    crate::ground_pick::ground_items(items).into_iter().find(|g| g.key.id == id).map(|g| format!(" action {:?} mode {:?} fresh_drop {}", g.action, g.mode, g.fresh_drop())).unwrap_or_default()
                } else {
                    String::new()
                };
                let line = format!("{} id {id} {:?}{ground}", code_of(i), i.place);
                if ok { Ok(line) } else { Err(line) }
            }
            Expect::Worn { id, loc } => {
                let view = self.world.items.view();
                let at = view.items.iter().find(|i| i.id == id).map(|i| i.location);
                let cursor = self.world.items.cursor().map(|c| (c.id, code_of(c).to_string()));
                let line = format!("id {id} at {at:?}, cursor {cursor:?}");
                if at == Some(Location::Equipment(loc)) { Ok(line) } else { Err(line) }
            }
            Expect::Set(second) => {
                use d2_gs::ui_commands::ActiveWeaponSet;
                let now = self.ui.weapon_set();
                let want = if second { ActiveWeaponSet::Second } else { ActiveWeaponSet::First };
                if now == Some(want) { Ok(format!("confirmed {now:?}")) } else { Err(format!("confirmed {now:?}")) }
            }
            Expect::BeltGone { slot, id } => {
                let belt: Vec<(u8, u32)> = items.belt().into_iter().map(|(s, i)| (s, i.id)).collect();
                let line = format!("belt {belt:?}");
                if belt.iter().any(|&(_, i)| i == id) { Err(line) } else { Ok(format!("slot {slot} item {id} used; {line}")) }
            }
            Expect::Gold { carried, banked } => {
                let attr = |id: u8| self.world.hud.attributes.get(&u16::from(id)).copied().unwrap_or(0);
                let line = format!("carried {} banked {} (want {carried} / {banked})", attr(14), attr(15));
                if attr(14) == carried && attr(15) == banked { Ok(line) } else { Err(line) }
            }
            Expect::CubeOpen => self.cube.opened().map(|o| format!("open {o}")).ok_or_else(|| "not open".into()),
            Expect::CubeClosed => match self.cube.opened() {
                None => Ok("closed".into()),
                Some(o) => Err(format!("still open {o}")),
            },
            Expect::CubeOutput(code) => {
                let line = self.parity_cube_codes();
                let cube: Vec<&LiveItem> = items.items().filter(|i| items.is_local(i) && matches!(i.place, Place::Cube { .. })).collect();
                if cube.len() == 1 && code.matches(code_of(cube[0])) { Ok(format!("Cube holds {line}")) } else { Err(format!("Cube holds {line}")) }
            }
            Expect::Quests(rev) => {
                let now = self.world.quests.revision();
                if now != rev { Ok(format!("quest log revision {rev} -> {now}")) } else { Err(format!("quest log revision still {now}")) }
            }
            Expect::Targeting(id) => {
                let cur = self.inventory.targeting().map(|g| g.0);
                if cur == Some(id) { Ok(format!("targeting armed on id {id}")) } else { Err(format!("targeting is {cur:?}")) }
            }
            Expect::Identified(id) => {
                let (code, identified, row) = {
                    let Some(i) = items.get(id) else { return Err(format!("item {id} is gone")) };
                    (code_of(i).to_owned(), i.flags.is_some_and(|f| f.has(d2_items::items::ItemFlags::IDENTIFIED)), i.quality_row)
                };
                let view = self.world.items.view();
                let title = view.items.iter().find(|v| v.id == id).map(|v| (v.label.clone(), v.art.clone()));
                let line = format!("{code} id {id} identified={identified} row={row:?} view={title:?}");
                if identified { Ok(line) } else { Err(line) }
            }
            Expect::SlotState { placed } => {
                let view = &self.wire.item_slot.view;
                let line = format!("slot state={:?} object={:?} item={:?}", view.state, view.object, view.item);
                let ok = if placed {
                    view.state == crate::wire::item_slot::SlotState::Placed && view.item.is_some()
                } else {
                    view.state == crate::wire::item_slot::SlotState::Closed
                };
                if ok { Ok(line) } else { Err(line) }
            }
        }
    }

    /// The character as this session's server messages describe it (`crate::item_parity::Snapshot`).
    fn parity_snapshot(&self) -> Snapshot {
        let items = &self.world.items;
        let lines = items.items().filter(|i| items.is_local(i)).map(|i| {
            let place = match i.place {
                Place::Bag { x, y } => format!("bag {x} {y}"),
                Place::Equipped(l) => format!("worn {l}"),
                Place::Belt(s) => format!("belt {s}"),
                Place::Cube { x, y } => format!("cube {x} {y}"),
                Place::Stash { x, y } => format!("stash {x} {y}"),
                Place::Socket { parent } => format!("socket in {}", items.get(parent).map_or("?", code_of)),
                other => format!("{other:?}"),
            };
            format!("{} {place} {:?}", code_of(i), i.quality)
        });
        let skills = self.world.skills.skills().filter_map(|(id, s)| match &s.hard {
            d2_gs::skill_packets::HardRank::Known(h) => Some((id, *h)),
            _ => None,
        });
        let quest_log = self.world.quests.log_status().map(|s| s.status.iter().map(|b| format!("{b:02x}")).collect::<String>());
        let waypoints = self.world.waypoints.availability().map(|a| a.activated().map(|w| w.to_string()).collect::<Vec<_>>().join(","));
        Snapshot::build(lines, &self.world.hud.attributes, skills, self.world.quest_record.as_ref().map(|q| &q.bytes[..]), quest_log, waypoints)
    }
}
