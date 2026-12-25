//! One attached worker owns the inbox from negotiated logon through the last leave frame.
use std::time::{Duration, Instant};
use std::{cell::RefCell, io, marker::PhantomData, rc::Rc, sync::Arc};

use crate::{inventory_actions::BagBirth, live_items::{LiveItems, Place}};
use crate::open_game::SaveSink;
use d2_gs::{
    d2gs::Session,
    stash::{Action, Inbox, Request, Update},
};

thread_local! {
    static ACTIVE: RefCell<Option<State>> = const { RefCell::new(None) };
}

// The guard must be dropped on the thread that installed it.
pub(crate) struct Guard(PhantomData<Rc<()>>);

pub(crate) fn install(sink: Option<Arc<SaveSink>>) -> Guard {
    let edition = sink.as_ref().and_then(|s| s.native_edition());
    install_with_edition(sink, edition)
}

pub(crate) fn install_with_edition(sink: Option<Arc<SaveSink>>, edition: Option<u8>) -> Guard {
    let advanced_stash = edition.is_none_or(|ed| ed == d2_save::d2r::game_version::WARLOCK);
    ACTIVE.with_borrow_mut(|slot| {
        assert!(slot.is_none(), "nested shared stash session");
        *slot = Some(State {
            inbox: if sink.is_some() { Inbox::new(0) } else { Inbox::realm() },
            sink,
            published: None,
            chronicle: Default::default(),
            pending: None,
            retiring: Vec::new(),
            last_nonce: 0,
            closed: false,
            advanced_stash,
        });
    });
    Guard(PhantomData)
}

impl Drop for Guard {
    fn drop(&mut self) {
        ACTIVE.set(None);
    }
}

// One budget from the successful write through confirmation. Periodic saves
// and the acceptance itself must never renew an outstanding request.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

struct Pending {
    sent_at: Instant,
    nonce: u32,
    base: u64,
    accepted: bool,
    source: Option<BagBirth>,
}

struct State {
    inbox: Inbox,
    chronicle: crate::chronicle::Cache,
    sink: Option<Arc<SaveSink>>,
    published: Option<(u64, Arc<[u8]>)>,
    pending: Option<Pending>,
    retiring: Vec<(BagBirth, Instant)>,
    last_nonce: u32,
    closed: bool,
    advanced_stash: bool,
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

impl State {
    fn fail(&mut self, error: &io::Error) {
        self.closed = true;
        self.published = None;
        self.pending = None;
        self.retiring.clear();
        self.chronicle = Default::default();
        if let Some(sink) = &self.sink {
            sink.shared_failure(error);
        }
    }

    fn check_timeout(&self, now: Instant) -> io::Result<()> {
        if let Some(request) = &self.pending
            && now.duration_since(request.sent_at) >= REQUEST_TIMEOUT
        {
            let message = if request.accepted {
                "timed out waiting for shared stash snapshot after acceptance"
            } else {
                "timed out waiting for shared stash result"
            };
            return Err(io::Error::new(io::ErrorKind::TimedOut, message));
        }
        Ok(())
    }

    fn frame(&mut self, raw: &[u8], drops: usize) -> io::Result<()> {
        if drops != 0 {
            return Err(invalid("lost shared stash frames"));
        }
        match raw.first() {
            Some(0xb3) => return Err(invalid("unpaired character save in shared stash session")),
            Some(0xe5 | 0xe6) if self.closed => return Err(invalid("shared stash stream already closed")),
            Some(0xe5 | 0xe6) => (),
            _ => return Ok(()),
        }
        if let Some(update) = self.inbox.push(raw)? {
            self.apply(update)?;
        }
        Ok(())
    }

    fn apply(&mut self, update: Update) -> io::Result<()> {
        let current = self.published.as_ref().map(|(generation, _)| *generation);
        // The loop also polls on idle reads. A reply can cross the deadline
        // inside a receive batch and clear pending before that poll.
        let received_at = Instant::now();
        match update {
            Update::Rewards { owner_id, enabled } => self.chronicle.rewards(owner_id, enabled),
            Update::Snapshot(snapshot) => {
                if current.is_some_and(|generation| snapshot.generation <= generation) {
                    return Err(invalid("stale shared stash snapshot"));
                }
                if let Some(sink) = &self.sink {
                    sink.shared_snapshot(&snapshot)?;
                }
                self.check_timeout(received_at)?;
                // Persist a valid pair even if the server sealed the stream without
                // answering us. A checkpoint alone cannot establish the outcome.
                if let Some(request) = self.pending.as_ref().filter(|request| request.accepted) {
                    if let Some(source) = request.source
                        && !self.retiring.iter().any(|&(old, _)| old == source)
                    {
                        self.retiring.push((source, request.sent_at));
                    }
                    self.chronicle.finish(true);
                    self.pending = None;
                } else if snapshot.final_save && self.pending.is_some() {
                    return Err(invalid("final shared stash save without request result"));
                }
                self.closed = snapshot.final_save;
                self.published = Some((snapshot.generation, snapshot.stash.into()));
            }
            Update::Result {
                nonce,
                generation,
                accepted,
            } => {
                self.check_timeout(received_at)?;
                let Some(pending) = &mut self.pending else {
                    return Err(invalid("unsolicited shared stash result"));
                };
                if nonce != pending.nonce
                    || pending.accepted
                    || current != Some(generation)
                    || (accepted && generation != pending.base)
                {
                    return Err(invalid("stale shared stash result"));
                }
                if accepted {
                    pending.accepted = true;
                } else {
                    self.chronicle.finish(false);
                    self.pending = None;
                }
            }
        }
        Ok(())
    }

    fn send(&mut self, generation: u64, write: impl FnOnce(u32) -> io::Result<()>) -> io::Result<bool> {
        if self.closed || self.pending.is_some() || self.published.as_ref().map(|p| p.0) != Some(generation) {
            return Ok(false);
        }
        let nonce = self
            .last_nonce
            .checked_add(1)
            .ok_or_else(|| invalid("shared stash nonce exhausted"))?;
        write(nonce)?;
        self.last_nonce = nonce;
        self.pending = Some(Pending {
            nonce,
            base: generation,
            accepted: false,
            source: None,
            sent_at: Instant::now(),
        });
        Ok(true)
    }
}

fn active<T>(inactive: T, f: impl FnOnce(&mut State) -> io::Result<T>) -> io::Result<T> {
    ACTIVE.with_borrow_mut(|slot| {
        let Some(state) = slot else { return Ok(inactive) };
        f(state).inspect_err(|error| state.fail(error))
    })
}

// Poll from the play loop even on an idle socket. As with receive errors,
// active() invalidates publication and records the failure in the local sink.
pub(crate) fn check_timeout() -> io::Result<()> {
    active((), |state| state.check_timeout(Instant::now()))
}

// Called when a shared leave drain ends without a confirmed final save and exit.
// Retires confirmed rewards and published views immediately, before the guard drops.
pub(crate) fn retire_failed(error: &io::Error) {
    ACTIVE.with_borrow_mut(|slot| {
        if let Some(state) = slot {
            state.fail(error);
        }
    });
}

pub(crate) fn receive(raw: &[u8], drops: usize) -> io::Result<()> {
    active((), |state| state.frame(raw, drops))
}

pub(crate) fn current() -> Option<(u64, Arc<[u8]>, bool)> {
    ACTIVE.with_borrow(|slot| {
        let state = slot.as_ref()?;
        let (generation, stash) = state.published.as_ref()?;
        Some((*generation, stash.clone(), state.pending.is_some()))
    })
}

pub(crate) fn advanced_enabled() -> bool {
    ACTIVE.with_borrow(|slot| slot.as_ref().is_some_and(|state| state.advanced_stash))
}

pub(crate) fn chronicle<T>(f: impl FnOnce(&mut crate::chronicle::Cache) -> T) -> Option<T> {
    ACTIVE.with_borrow_mut(|slot| Some(f(&mut slot.as_mut()?.chronicle)))
}

pub(crate) fn chronicle_entries(bytes: &[u8]) -> io::Result<Vec<d2_save::stash::ChronicleEntry>> {
    super::shared_projection::chronicle_entries(bytes)
}

// A shared checkpoint can precede the local source removal. Only the
// competing ground drop of that same backpack birth needs this extra check.
pub(super) fn send_bank(
    generation: u64, action: Action, player: Option<u32>, items: &LiveItems,
    write: impl FnOnce(&Request) -> io::Result<()>,
) -> io::Result<bool> {
    use d2_gs::stash::Tab;
    active(false, |state| {
        let source = match &action {
            Action::Move { from, to, count: 0 } if from.tab == Tab::Backpack && matches!(to.tab, Tab::Shared(_)) => {
                let mut local = items.items().filter(|item| {
                    item.place == (Place::Bag { x: from.x, y: from.y }) && items.is_local(item)
                });
                local.next().and_then(|item| {
                    if local.next().is_some() { return None; }
                    // Quantity-bearing stacks can survive a transfer. Unknown
                    // layouts do not establish that a source must disappear.
                    match items.entry(item).and_then(|entry| entry.stackable) {
                        Some(true) => return None,
                        None if !item.flags.is_some_and(|flags| flags.compact()) => return None,
                        _ => {}
                    }
                    BagBirth::read(player?, item)
                })
            }
            _ => None,
        };
        let sent = state.send(generation, |nonce| write(&Request { generation, nonce, action }))?;
        if sent && let Some(pending) = &mut state.pending {
            pending.source = source;
        }
        Ok(sent)
    })
}

fn still_stored(source: BagBirth, player: Option<u32>, items: &LiveItems) -> bool {
    player == Some(source.player) && items.get(source.id).is_some_and(|item| {
        items.is_local(item) && BagBirth::read(source.player, item) == Some(source)
    })
}

pub(super) fn blocks_drop(action: crate::presentation::Action, player: Option<u32>, items: &LiveItems) -> bool {
    use d2r_ui::{inventory::Location, stash_panel::StashPlace};
    let crate::presentation::Action::DropCarriedItem {
        item_id, from: StashPlace::Inventory(Location::Bag { column, row }), ..
    } = action else { return false };
    ACTIVE.with_borrow(|slot| slot.as_ref().is_some_and(|state| {
        state.retiring.iter().any(|&(source, _)| {
            source.id == item_id && source.cell == [column, row] && still_stored(source, player, items)
        })
    }))
}

// Poll before dispatch, including on idle reads. Never infer an item removal
// from elapsed time or poison the save sink before the normal leave drain.
pub(super) fn retirement_expired(player: Option<u32>, items: &LiveItems, now: Instant) -> bool {
    ACTIVE.with_borrow_mut(|slot| {
        let Some(state) = slot else { return false };
        state.retiring.retain(|&(source, _)| still_stored(source, player, items));
        state.retiring.iter().any(|&(_, sent)| now.saturating_duration_since(sent) >= REQUEST_TIMEOUT)
    })
}

pub(crate) fn submit(session: &mut Session, generation: u64, action: Action) -> io::Result<bool> {
    active(false, |state| {
        state.send(generation, |nonce| {
            session.send_shared_stash(&Request {
                nonce,
                generation,
                action,
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::stash::Snapshot;

    include!("shared_session/restore_tests.rs");

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/play/_hook_shared_session_tests.rs"));

    #[test]
    fn installed_checkpoint_updates_scrolled_chronicle_without_reopening() {
        use d2_save::stash::{ChronicleEntry, ChronicleKind, Stash};
        use d2_tables::TxtSaveTables;
        use d2r_ui::{
            assets::{Assets, GameReader},
            chronicle::{ChroniclePanel, model::{Key, Kind}},
            draw::{Quad, Rect, Tex},
            frontend::tree::{self, Tree},
            text::Fonts,
            ui::{Input, Ui, UiState, id},
        };

        fn glyphs(quads: &[Quad], area: Rect) -> Vec<[[f32; 4]; 3]> {
            quads.iter().filter_map(|q| {
                let [x, y, w, h] = q.dst;
                (matches!(&q.tex, Tex::Glyphs) && area.contains([x + w * 0.5, y + h * 0.5]))
                    .then_some([q.src, q.dst, q.tint])
            }).collect()
        }

        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let layout = Tree::load(&assets, "chroniclebaselistpanelhd.json").unwrap();
        let step = layout.get("ItemSlotTemplate").unwrap().size[1];
        let parent = layout.index("ItemSlotBackground_Unlocked").unwrap();
        let source = &layout.nodes[layout.index_in(parent, "ItemSlotSpawnerName").unwrap()];
        let mut widgets = UiState::default();
        let input = Input::default();
        let mut panel = ChroniclePanel::default();
        let _guard = install(None);
        checkpoint(1, false).unwrap();
        let initial = crate::chronicle::view().unwrap();
        assert!(initial.progress.found.is_empty());
        panel.open();
        {
            // Let the first draw consume the open-time scroll reset.
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut widgets, 1920, 1080);
            assert_eq!(panel.draw(&mut ui, &initial.progress, initial.pending, 7), None);
        }

        let key = Key { kind: Kind::Unique, id: 120 };
        let mut stash = Stash::empty();
        assert!(stash.record_discovery(ChronicleEntry {
            kind: ChronicleKind::Unique, id: key.id, source: 27774, minutes: 29_953_453,
        }).unwrap());
        let bytes = stash.encode_native(&TxtSaveTables::default()).unwrap();
        let scroll = id(&["chronicle/items"]);
        // English 95032 Nagelring is row 215. Leave the preceding locked row visible.
        let mut positioned = None;
        for generation in 1..=3 {
            if generation > 1 {
                // Generation three republishes identical bytes through the cache.
                let snapshot = Snapshot {
                    generation, final_save: false, character: Vec::new(), stash: bytes.clone(),
                };
                for frame in snapshot.frames().unwrap() {
                    receive(&frame, 0).unwrap();
                }
            }
            let view = crate::chronicle::view().unwrap();
            assert_eq!(crate::play::chronicle_publication_key(Some(&view)), Some((generation, false, [false; 3])));
            assert_eq!(view.progress.found.len(), usize::from(generation > 1));
            if generation > 1 {
                let found = &view.progress.found[&key];
                assert_eq!((found.minutes, found.source.as_str()), (29_953_453, "???"));
            }
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut widgets, 1920, 1080);
            let offset = ui.px(214. * step);
            if generation == 1 {
                ui.st.scroll.insert(scroll, offset);
            }
            assert_eq!(panel.draw(&mut ui, &view.progress, view.pending, 7), None);
            assert!(panel.is_open());
            assert_eq!(ui.st.scroll.get(&scroll), Some(&offset));
            let area = tree::rect(&ui, source, [0., step]);
            let drawn = glyphs(&ui.list.quads, area);
            if generation == 1 {
                assert!(drawn.is_empty());
            } else {
                ui.list.quads.clear();
                ui.text("Dropped By: ???", &source.style("style"), area);
                let expected = glyphs(&ui.list.quads, area);
                assert!(!expected.is_empty());
                assert_eq!(drawn, expected);
                assert_eq!(positioned.get_or_insert_with(|| drawn.clone()).as_slice(), drawn.as_slice());
            }
        }
        assert!(initial.progress.found.is_empty());
    }

    #[test]
    fn only_a_competing_bag_drop_waits_for_the_marked_source_removal() {
        use crate::inventory_actions::plan_drop_item;
        use crate::live_items::tests::{bits, code, stored};
        use crate::presentation::Action as Input;
        use d2_gs::stash::{Slot, Tab};
        use d2_items::items::{InvPage, ItemAction, ItemFlags, ItemMode, ItemOwner, ItemPacket, ITEM_OWNED};
        use d2r_ui::{inventory::Location, stash_panel::StashPlace};

        let player = Some(7);
        let mut items = LiveItems::with_server_columns(None, &crate::server_stats::ServerColumns::Installed);
        items.set_player(7);
        let packet = |owner, lift, removed| ItemPacket {
            opcode: ITEM_OWNED, item_id: 42, component: 0, length: 0,
            owner: Some(ItemOwner { unit_type: 0, unit_id: owner }),
            action: if lift { ItemAction::RemoveFromContainer } else { ItemAction::PutInContainer },
            item: bits(
                ItemFlags::IDENTIFIED | ItemFlags::COMPACT_SAVE | if removed { ItemFlags::REMOVED_FROM_CONTAINER } else { 0 },
                if lift { ItemMode::OnCursor } else { ItemMode::Stored },
                stored(3, 1, Some(InvPage::Inventory)), code(b"isc "),
            ),
        };
        let from = Slot { tab: Tab::Backpack, x: 3, y: 1 };
        let to = Slot { tab: Tab::Shared(0), x: 0, y: 0 };
        let movement = |count| Action::Move { from, to, count };
        let cell = StashPlace::Inventory(Location::Bag { column: 3, row: 1 });
        let drop_item = |item_id| Input::DropCarriedItem { item_id, from: cell, stash_opened: None };
        let blocked = |items: &LiveItems| blocks_drop(drop_item(42), player, items);
        let open = |items: &LiveItems, action, accepted| {
            let guard = install(None);
            checkpoint(1, false).unwrap();
            let mut answer = None;
            assert!(send_bank(1, action, player, items, |request| {
                answer = Some(request.result(1, accepted).unwrap());
                Ok(())
            }).unwrap());
            receive(&answer.unwrap(), 0).unwrap();
            assert_eq!(current().unwrap().2, accepted);
            assert!(!blocked(items));
            checkpoint(2, false).unwrap();
            assert!(!current().unwrap().2);
            guard
        };

        items.apply(&packet(7, false, false));
        {
            let _guard = open(&items, movement(0), true);
            // The old bag still passes the ordinary drop planner after the checkpoint.
            assert!(plan_drop_item(&items, 42, cell).is_ok());
            assert!(blocked(&items));
            assert!(!blocks_drop(drop_item(43), player, &items));
            assert!(!blocks_drop(Input::DropCursorItem { item_id: 42 }, player, &items));
            assert!(!blocks_drop(drop_item(42), Some(8), &items));
            items.apply(&packet(8, true, true));
            assert!(blocked(&items));
            items.apply(&packet(7, true, true));
            assert!(items.get(42).is_none() && items.cursor().is_none());
            assert!(!blocked(&items));
            assert!(plan_drop_item(&items, 42, cell).is_err());
            items.apply(&packet(7, false, false));
            assert!(!blocked(&items), "a new birth can reuse the same cell and id");
            assert!(!retirement_expired(player, &items, Instant::now() + REQUEST_TIMEOUT));
        }

        // A removal can arrive before publication. Reusing the id and cell
        // before the next poll must not attach the old timeout to the new item.
        {
            let _guard = install(None);
            checkpoint(1, false).unwrap();
            let mut answer = None;
            assert!(send_bank(1, movement(0), player, &items, |request| {
                answer = Some(request.result(1, true).unwrap());
                Ok(())
            }).unwrap());
            receive(&answer.unwrap(), 0).unwrap();
            items.apply(&packet(7, true, true));
            items.apply(&packet(7, true, true));
            assert!(items.get(42).is_none());
            items.apply(&packet(7, false, false));
            checkpoint(2, false).unwrap();
            assert!(!blocked(&items));
            assert!(!retirement_expired(player, &items, Instant::now() + REQUEST_TIMEOUT));
        }
        {
            let _guard = open(&items, movement(0), true);
            let first = ACTIVE.with_borrow(|slot| slot.as_ref().unwrap().retiring.clone());
            assert_eq!(first.len(), 1);
            let mut answer = None;
            assert!(send_bank(2, movement(0), player, &items, |request| {
                answer = Some(request.result(2, true).unwrap());
                Ok(())
            }).unwrap());
            receive(&answer.unwrap(), 0).unwrap();
            checkpoint(3, false).unwrap();
            ACTIVE.with_borrow(|slot| assert_eq!(slot.as_ref().unwrap().retiring, first));
            assert!(retirement_expired(player, &items, first[0].1 + REQUEST_TIMEOUT));
            assert!(receive(&[], 1).is_err());
            assert!(current().is_none());
            assert!(!blocked(&items));
            assert!(!retirement_expired(player, &items, first[0].1 + REQUEST_TIMEOUT));
        }
        for (action, accepted) in [(movement(1), true), (Action::Deposit { from }, true),
            (Action::DepositAll, true), (movement(0), false)] {
            let _guard = open(&items, action, accepted);
            assert!(!blocked(&items));
            assert!(!retirement_expired(player, &items, Instant::now() + REQUEST_TIMEOUT));
        }
        {
            let _guard = open(&items, movement(0), true);
            let start = ACTIVE.with_borrow(|slot| slot.as_ref().unwrap().retiring[0].1);
            checkpoint(3, false).unwrap();
            assert!(!retirement_expired(player, &items, start + REQUEST_TIMEOUT - Duration::from_millis(1)));
            assert!(retirement_expired(player, &items, start + REQUEST_TIMEOUT));
            assert!(blocked(&items));
            checkpoint(4, true).unwrap();
        }
        {
            let _guard = open(&items, movement(0), true);
            assert!(blocked(&items));
        }
        let _fresh = install(None);
        assert!(!blocked(&items));
        items.apply(&packet(7, true, false));
        assert_eq!(items.cursor().unwrap().id, 42);
    }

    #[test]
    fn send_bank_retained_stack_never_waits_for_retirement() {
        use crate::live_items::tests::counted_backpack_stack;
        use crate::presentation::{Action as Input, HoverCount, HoverField};
        use d2_gs::item_commands::{ItemGuid, ItemStat, STAT_QUANTITY};
        use d2_gs::stash::{Slot, Tab};
        use d2r_ui::{inventory::Location, stash_panel::StashPlace};

        let _guard = install(None);
        checkpoint(1, false).unwrap();
        let (mut items, initial) = counted_backpack_stack(true, 120);
        let id = initial.item_id;
        items.apply(&initial);
        let item = items.get(id).unwrap();
        assert_eq!(items.entry(item).unwrap().stackable, Some(true));
        let birth = BagBirth::read(1, item).unwrap();
        assert_eq!(birth.cell, [3, 0]);
        let player = Some(1);
        assert!(still_stored(birth, player, &items));

        // Use the same zero-count move that arms retirement for an unstackable item.
        let action = Action::Move {
            from: Slot { tab: Tab::Backpack, x: 3, y: 0 },
            to: Slot { tab: Tab::Shared(0), x: 0, y: 0 },
            count: 0,
        };
        let mut answer = None;
        assert!(send_bank(1, action, player, &items, |request| {
            answer = Some(request.result(1, true).unwrap());
            Ok(())
        }).unwrap());
        receive(&answer.unwrap(), 0).unwrap();
        assert!(current().unwrap().2);
        checkpoint(2, false).unwrap();
        assert!(!current().unwrap().2);

        let drop_stack = || Input::DropCarriedItem {
            item_id: id,
            from: StashPlace::Inventory(Location::Bag { column: 3, row: 0 }),
            stash_opened: None,
        };
        assert!(!blocks_drop(drop_stack(), player, &items));
        items.apply_stat(&ItemStat { item: ItemGuid(id), stat: STAT_QUANTITY, value: 119, layer: 0 });
        assert!(still_stored(birth, player, &items));
        let view = items.view();
        let row = view.items.iter().find(|row| row.id == id).unwrap();
        assert_eq!(row.hover.quantity, HoverField::Value(HoverCount { current: 119, max: 160, max_final: true }));
        assert!(!retirement_expired(player, &items, Instant::now() + REQUEST_TIMEOUT));
        assert!(!blocks_drop(drop_stack(), player, &items));
    }

    #[test]
    fn deposit_checkpoint_keeps_the_confirmed_backpack_remainder() {
        use crate::live_items::{LiveItems, Place, tests::counted_backpack_stack};
        use crate::presentation::{HoverCount, HoverField};
        use crate::inventory_actions::InventoryActions;
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::item_commands::{Cursor, ItemGuid, ItemStat, STAT_QUANTITY};
        use d2_gs::stash::{Slot, Tab};
        use d2_items::items::{ItemAction, ItemOwner};

        // Capture the backpack shortcut at the session write boundary. A
        // checkpoint advances the shared generation, never the local quantity.
        let deposit = |generation| {
            let mut captured = None;
            let sent = active(false, |state| state.send(generation, |nonce| {
                captured = Some(Request {
                    generation,
                    nonce,
                    action: Action::Deposit { from: Slot { tab: Tab::Backpack, x: 3, y: 0 } },
                });
                Ok(())
            })).unwrap();
            assert_eq!(sent, captured.is_some());
            captured
        };

        for stat_first in [true, false] {
            let _guard = install(None);
            checkpoint(1, false).unwrap();
            let (mut items, initial) = counted_backpack_stack(true, 120);
            let id = initial.item_id;
            let mut actions = InventoryActions::new();
            actions.set_player(1);
            items.apply(&initial);
            let _ = actions.on_world_event(&WorldEvent::Item(initial), &items, 0);
            let spawn = items.get(id).unwrap().spawn;
            let _ = items.take_transitions();
            let assert_stack = |items: &mut LiveItems, expected| {
                let item = items.get(id).unwrap();
                assert!(items.is_local(item));
                assert_eq!((item.spawn, item.place), (spawn, Place::Bag { x: 3, y: 0 }));
                assert!(items.cursor().is_none());
                let view = items.view();
                let row = view.items.iter().find(|row| row.id == id).unwrap();
                assert_eq!(row.hover.quantity, HoverField::Value(HoverCount { current: expected, max: 160, max_final: true }));
            };
            assert_stack(&mut items, 120);
            let req = deposit(1).unwrap();
            receive(&req.result(1, true).unwrap(), 0).unwrap();
            assert!(deposit(1).is_none());
            let stat = ItemStat { item: ItemGuid(id), stat: STAT_QUANTITY, value: 119, layer: 0 };
            if stat_first {
                items.apply_stat(&stat);
            }
            let revision = items.revision();
            checkpoint(2, false).unwrap();
            assert_eq!(items.revision(), revision);
            assert_stack(&mut items, if stat_first { 119 } else { 120 });
            assert!(deposit(1).is_none());
            if !stat_first {
                items.apply_stat(&stat);
            }
            assert_stack(&mut items, 119);
            assert!(items.take_transitions().is_empty());

            // A stored action 5 refresh carries the same birth through a retry.
            let retry = deposit(2).unwrap();
            assert_eq!(retry.nonce, 2);
            let (_, mut refresh) = counted_backpack_stack(true, 119);
            refresh.opcode = d2_items::items::ITEM_OWNED;
            refresh.owner = Some(ItemOwner { unit_type: 0, unit_id: 1 });
            refresh.action = ItemAction::RemoveFromContainer;
            items.apply(&refresh);
            let step = actions.on_world_event(&WorldEvent::Item(refresh), &items, 1);
            assert!(step.send.is_none());
            assert_eq!(actions.cursor(), Cursor::Empty);
            assert!(current().unwrap().2);
            receive(&retry.result(2, false).unwrap(), 0).unwrap();
            assert!(!current().unwrap().2);
            assert_stack(&mut items, 119);
        }
    }


    fn snapshot(generation: u64) -> io::Result<()> {
        active((), |state| {
            state.apply(Update::Snapshot(Snapshot {
                generation,
                final_save: false,
                character: Vec::new(),
                stash: vec![generation as u8],
            }))
        })
    }

    fn result(nonce: u32, generation: u64, accepted: bool) -> io::Result<()> {
        active((), |state| {
            state.apply(Update::Result {
                nonce,
                generation,
                accepted,
            })
        })
    }

    fn send(generation: u64, expected_nonce: Option<u32>) {
        let sent = active(false, |state| {
            state.send(generation, |nonce| {
                assert_eq!(Some(nonce), expected_nonce);
                Ok(())
            })
        })
        .unwrap();
        assert_eq!(sent, expected_nonce.is_some());
    }

    #[test]
    fn chronicle_player_masks_are_scoped_to_the_session() {
        use crate::chronicle::{enabled, mask, owners, portal_enabled, set_local_player};

        {
            let _guard = install(None);
            for (owner_id, enabled) in [(12, 6), (7, 1), (15, 0)] {
                active((), |state| state.apply(Update::Rewards { owner_id, enabled })).unwrap();
            }
            assert_eq!(enabled(), [false; 3]);
            assert_eq!(owners(), vec![(7, 1), (12, 6), (15, 0)]);
            set_local_player(Some(12));
            assert_eq!(enabled(), [true, false, true]);
            assert!(portal_enabled());
            assert_eq!(mask(7), 1);
            set_local_player(Some(7));
            assert_eq!(enabled(), [false, true, false]);
            assert!(!portal_enabled());
            set_local_player(None);
            assert_eq!(enabled(), [false; 3]);
        }
        assert_eq!(mask(12), 0);
        assert!(owners().is_empty());
        let _guard = install(None);
        set_local_player(Some(7));
        assert_eq!(mask(7), 0);
        assert_eq!(enabled(), [false; 3]);
    }

    #[test]
    fn failed_stream_retires_confirmed_rewards_before_the_session_ends() {
        use crate::chronicle::{enabled, mask, owners, portal_enabled, set_local_player};

        let _guard = install(None);
        for (owner_id, enabled) in [(12, 4), (7, 1)] {
            active((), |state| state.apply(Update::Rewards { owner_id, enabled })).unwrap();
        }
        set_local_player(Some(12));
        assert!(portal_enabled());
        assert_eq!(owners(), vec![(7, 1), (12, 4)]);
        // Lost frames fail the stream while the guard and the game remain.
        // Portals and Footsteps must return to the default on the next sync.
        assert!(receive(&[0xe6], 1).is_err());
        assert!(owners().is_empty());
        assert_eq!((mask(12), mask(7)), (0, 0));
        set_local_player(Some(12));
        assert!(!portal_enabled());
        assert_eq!(enabled(), [false; 3]);
        // A late broadcast cannot revive a reward on the closed stream.
        assert!(receive(&[0xe6], 0).is_err());
        assert!(owners().is_empty() && !portal_enabled());
        assert!(current().is_none() && crate::chronicle::view().is_none());
    }

    #[test]
    fn only_a_confirmed_snapshot_can_complete_an_accepted_action() {
        send(0, None);
        let _guard = install(None);
        send(0, None);
        snapshot(7).unwrap();
        send(6, None);
        send(7, Some(1));
        result(1, 7, true).unwrap();
        assert_eq!(current(), Some((7, Arc::from([7]), true)));
        send(7, None);
        snapshot(8).unwrap();
        assert_eq!(current(), Some((8, Arc::from([8]), false)));
        send(8, Some(2));
        result(2, 8, false).unwrap();
        assert!(!current().unwrap().2);
        send(8, Some(3));
        snapshot(9).unwrap();
        assert!(current().unwrap().2);
        result(3, 9, false).unwrap();
        assert!(!current().unwrap().2);
    }

    fn checkpoint(generation: u64, final_save: bool) -> io::Result<()> {
        let snapshot = Snapshot {
            generation,
            final_save,
            character: Vec::new(),
            stash: d2_save::stash::Stash::empty_bytes(),
        };
        for frame in snapshot.frames()? {
            receive(&frame, 0)?;
        }
        Ok(())
    }

    #[test]
    fn unchanged_periodic_checkpoint_preserves_first_gold_nonce() {
        use d2_gs::stash::Tab;
        use d2_save::stash::Stash;

        let _guard = install(None);
        let mut items = LiveItems::with_server_columns(None, &crate::server_stats::ServerColumns::Installed);
        items.set_player(7);
        let deposit = || Action::Gold { tab: Tab::Shared(0), amount: 1 };

        checkpoint(1, false).unwrap();
        let empty = current().unwrap().1;
        checkpoint(2, false).unwrap();
        assert_eq!(current(), Some((2, empty.clone(), false)));

        // A click from the old view must never reach the writer or spend nonce 1.
        assert!(!send_bank(1, deposit(), Some(7), &items, |_| panic!("stale deposit written")).unwrap());
        assert_eq!(current(), Some((2, empty.clone(), false)));
        let mut reply = None;
        assert!(send_bank(2, deposit(), Some(7), &items, |request| {
            assert_eq!((request.generation, request.nonce), (2, 1));
            reply = Some(request.result(2, true).unwrap());
            Ok(())
        }).unwrap());
        assert_eq!(current(), Some((2, empty.clone(), true)));
        receive(&reply.unwrap(), 0).unwrap();
        assert_eq!(current(), Some((2, empty, true)));

        let mut bank = Stash::empty();
        bank.pages[0].gold = 1;
        let funded = bank.encode_native(&d2_tables::TxtSaveTables::default()).unwrap();
        let snapshot = Snapshot {
            generation: 3, final_save: false, character: Vec::new(), stash: funded.clone(),
        };
        for frame in snapshot.frames().unwrap() {
            receive(&frame, 0).unwrap();
        }
        assert_eq!(current(), Some((3, Arc::<[u8]>::from(funded), false)));
    }

    fn request() -> Request {
        Request {
            nonce: 1,
            generation: 1,
            action: Action::DepositAll,
        }
    }

    #[test]
    fn expired_reply_cannot_clear_pending_before_loop_poll() {
        for answer in [None, Some(false), Some(true)] {
            let _guard = install(None);
            checkpoint(1, false).unwrap();
            send(1, Some(1));
            if answer.is_none() {
                receive(&request().result(1, true).unwrap(), 0).unwrap();
            }
            ACTIVE.with_borrow_mut(|slot| {
                slot.as_mut().unwrap().pending.as_mut().unwrap().sent_at -= REQUEST_TIMEOUT;
            });
            let error = match answer {
                Some(accepted) => receive(&request().result(1, accepted).unwrap(), 0),
                None => checkpoint(2, false),
            }.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert!(current().is_none());
            send(2, None);
        }
    }

    #[test]
    fn missing_result_or_snapshot_expires_without_another_frame() {
        check_timeout().unwrap();
        for accepted in [false, true] {
            let _guard = install(None);
            checkpoint(1, false).unwrap();
            send(1, Some(1));
            let sent = ACTIVE.with_borrow(|slot| slot.as_ref().unwrap().pending.as_ref().unwrap().sent_at);
            let deadline = sent + REQUEST_TIMEOUT;
            if accepted {
                receive(&request().result(1, true).unwrap(), 0).unwrap();
            } else {
                checkpoint(2, false).unwrap();
                checkpoint(3, false).unwrap();
            }
            receive(&[0x01], 0).unwrap();
            active((), |state| state.check_timeout(deadline - Duration::from_millis(1))).unwrap();
            let (generation, _, pending) = current().unwrap();
            assert!(pending);
            send(generation, None);
            let error = active((), |state| state.check_timeout(deadline)).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::TimedOut);
            assert!(error.to_string().contains(if accepted { "snapshot" } else { "result" }));
            assert!(current().is_none());
            send(generation, None);
            assert!(checkpoint(generation + 1, true).is_err());
        }
    }

    #[test]
    fn inbox_rejects_old_acceptance_but_allows_current_rejection() {
        for accepted in [false, true] {
            let _guard = install(None);
            checkpoint(1, false).unwrap();
            send(1, Some(1));
            checkpoint(2, false).unwrap();
            let frame = request().result(if accepted { 1 } else { 2 }, accepted).unwrap();
            if accepted {
                assert!(receive(&frame, 0).is_err());
                assert!(current().is_none());
                send(2, None);
            } else {
                receive(&frame, 0).unwrap();
                send(2, Some(2));
            }
        }
    }

    #[test]
    fn final_before_b0_requires_an_answer_only_for_an_outstanding_request() {
        {
            let _guard = install(None);
            checkpoint(1, true).unwrap();
            send(1, None);
            receive(&[0xb0], 0).unwrap();
        }
        for answer in [None, Some(false), Some(true)] {
            let _guard = install(None);
            checkpoint(1, false).unwrap();
            send(1, Some(1));
            if let Some(accepted) = answer {
                receive(&request().result(1, accepted).unwrap(), 0).unwrap();
                checkpoint(2, true).unwrap();
                let (generation, _, pending) = current().unwrap();
                assert_eq!(generation, 2);
                assert!(!pending);
            } else {
                let error = checkpoint(2, true).unwrap_err();
                assert!(error.to_string().contains("without request result"));
                assert!(current().is_none());
            }
            send(2, None);
            receive(&[0xb0], 0).unwrap();
            receive(&[0x06], 0).unwrap();
        }
    }

    #[test]
    fn stale_updates_and_failed_writes_disable_further_actions() {
        for case in 0..4 {
            let _guard = install(None);
            snapshot(4).unwrap();
            let error = if case == 0 {
                active(false, |state| state.send(4, |_| Err(io::ErrorKind::BrokenPipe.into()))).unwrap_err()
            } else {
                send(4, Some(1));
                match case {
                    1 => result(1, 3, true),
                    2 => result(2, 5, true),
                    _ => snapshot(4),
                }
                .unwrap_err()
            };
            assert_eq!(
                error.kind(),
                if case == 0 {
                    io::ErrorKind::BrokenPipe
                } else {
                    io::ErrorKind::InvalidData
                }
            );
            assert!(current().is_none());
            send(4, None);
        }
    }

    #[test]
    fn failed_pair_write_cannot_publish_or_unlock_the_session() {
        // An unadmitted sink rejects the snapshot before touching disk.
        let sink = SaveSink::new(Default::default());
        let _guard = install(Some(sink.clone()));
        assert!(snapshot(1).is_err());
        assert_eq!(sink.report().written, 0);
        assert!(current().is_none());
        send(1, None);
        assert!(receive(&[0xe5], 0).is_err());
    }

    #[test]
    fn legacy_frames_are_untouched_and_shared_errors_are_scoped() {
        receive(&[0xb3], 1).unwrap();
        for (frame, drops) in [(0xb3, 0), (0xb0, 1), (0xe5, 0), (0xe6, 0)] {
            let _guard = install(None);
            snapshot(1).unwrap();
            receive(&[0xb0], 0).unwrap();
            assert!(receive(&[frame], drops).is_err());
            assert!(current().is_none());
        }
        assert!(
            std::panic::catch_unwind(|| {
                let _guard = install(None);
                snapshot(2).unwrap();
                panic!("simulated leave unwinding");
            })
            .is_err()
        );
        assert!(current().is_none());
        receive(&[0xb3], 0).unwrap();
    }

    #[test]
    fn advanced_stash_follows_native_edition() {
        use d2_save::d2r::game_version::{CLASSIC, EXPANSION, WARLOCK};
        assert!(!advanced_enabled());
        {
            let _guard = install_with_edition(None, Some(CLASSIC));
            assert!(!advanced_enabled());
        }
        {
            let _guard = install_with_edition(None, Some(EXPANSION));
            assert!(!advanced_enabled());
        }
        {
            let _guard = install_with_edition(None, Some(WARLOCK));
            assert!(advanced_enabled());
        }
        {
            let _guard = install_with_edition(None, None);
            assert!(advanced_enabled());
        }
        assert!(!advanced_enabled());
    }
}
