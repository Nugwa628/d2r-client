//! The state the game window, the local game worker and the tools share.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use super::damage::{Log, Message, UNIT_MONSTER, UNIT_PLAYER};
use super::data::Data;
use super::edits::{Edit, Outcome, PAGE_CUBE, PAGE_STASH, Place};
use super::view;
use super::settings::Settings;
use crate::mods::NO_GAME;
use crate::mods::clanker::chat::{Speaker, chat};
use crate::presentation::Snapshot;

/// The private local game this client hosts, and its hero. Nothing else may be changed by the mod.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Hosted {
    /// The number of the game, see [`crate::mods::private_game`].
    pub game: u64,
    pub character: String,
    pub edition: u8,
    /// The save, and what it says about the hero as the game starts.
    pub file: PathBuf,
    pub class: u8,
    pub hardcore: bool,
    pub expansion: bool,
    pub level: u8,
    /// When the hero was created. Saves of 1.14d do not tell it.
    pub birth: Option<u32>,
    /// The digest of the save. `None` belongs to no save.
    pub save: Option<String>,
}

impl Hosted {
    /// Whether nothing speaks against `later` being the same hero. That is no proof: another one can have the name and
    /// even the file of a deleted one.
    fn resembles(&self, later: &Self) -> bool {
        let same = |h: &Self| (h.character.to_lowercase(), h.edition, h.file.clone(), h.class, h.hardcore, h.expansion, h.birth);
        // Nobody loses a level.
        same(self) == same(later) && self.level <= later.level
    }

    fn named(&self, other: &Self) -> bool {
        self.character.eq_ignore_ascii_case(&other.character)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Queued {
    pub id: u64,
    /// The hero, with the game in which the edit was asked for or last followed its item. The save is the final one of
    /// that game, and `None` as long as nobody knows that it was written: an older one can have the items elsewhere.
    pub hero: Hosted,
    pub edit: Edit,
}

impl Queued {
    /// Whether this is surely meant for `hero`: the save is the final one of the last game, or the creation time is the
    /// same. The time says nothing about what the hero carries, and where.
    fn is_for(&self, hero: &Hosted) -> bool {
        let (same_save, same_birth) = (self.hero.save.is_some() && self.hero.save == hero.save, hero.birth.is_some());
        // A build takes the items along or replaces them.
        let needs_items = self.edit.target().is_some() || matches!(self.edit, Edit::SaveBuild(_) | Edit::LoadBuild(_));
        self.hero.resembles(hero) && (same_save || (same_birth && !needs_items))
    }

    /// Whether it names `hero`, who plays now, without belonging to the game. Values of another edition never fit.
    fn held_for(&self, hero: &Hosted) -> bool {
        self.hero.game != hero.game && self.hero.named(hero) && self.hero.edition == hero.edition
    }

    /// Continues in the game of `hero`. Ids of the game before mean nothing there, and its save is soon out of date.
    fn move_to(&mut self, hero: &Hosted) {
        self.hero = Hosted { save: None, ..hero.clone() };
        if let Some(t) = self.edit.target_mut() {
            t.id = None;
        }
    }
}

#[derive(Default)]
struct State {
    settings: Settings,
    hosted: Option<Hosted>,
    queue: Vec<Queued>,
    log: Log,
    snapshot: Option<(Instant, Arc<Snapshot>)>,
}

impl State {
    fn game(&self) -> u64 {
        self.hosted.as_ref().map_or(NO_GAME, |h| h.game)
    }

    fn edition(&self) -> u8 {
        self.hosted.as_ref().map_or(3, |h| h.edition)
    }
}

pub struct Hub {
    enabled: AtomicBool,
    next: AtomicU64,
    state: Mutex<State>,
}

/// The hub for what belongs to one hosted game. What is asked for in one game never reaches the next, however long
/// the asking took.
#[derive(Clone, Copy)]
pub struct Game<'h> {
    hub: &'h Hub,
    number: u64,
}

impl std::ops::Deref for Game<'_> {
    type Target = Hub;

    fn deref(&self) -> &Hub {
        self.hub
    }
}

impl<'h> Game<'h> {
    /// The shared state while nothing has changed since: the same game runs, or still none. Checks and changes belong
    /// under one lock: the worker ends the game at any moment.
    fn current(&self) -> Result<MutexGuard<'h, State>, String> {
        let s = self.hub.lock();
        if s.game() != self.number {
            return Err("the game this was asked for has ended".into());
        }
        Ok(s)
    }

    /// The shared state while this game runs.
    fn running(&self) -> Result<MutexGuard<'h, State>, String> {
        if self.number == NO_GAME {
            return Err("this works only in a private local game that this client hosts".into());
        }
        self.current()
    }

    /// Takes back one queued edit, or the latest one.
    pub fn cancel(&self, id: Option<u64>) -> Result<Option<Queued>, String> {
        let queue = &mut self.current()?.queue;
        let at = match id {
            Some(id) => queue.iter().position(|q| q.id == id),
            None => queue.len().checked_sub(1),
        };
        Ok(at.map(|i| queue.remove(i)))
    }

    pub fn cancel_all(&self) -> Result<usize, String> {
        Ok(std::mem::take(&mut self.current()?.queue).len())
    }

    /// The queued edits of every hero.
    pub fn waiting(&self) -> Result<Vec<Queued>, String> {
        Ok(self.current()?.queue.clone())
    }

    /// The edits of an earlier game that name this hero, but for which nothing proves that they mean it.
    pub fn held(&self) -> Result<Vec<Queued>, String> {
        let s = self.running()?;
        let hero = s.hosted.as_ref().expect("the game runs");
        Ok(s.queue.iter().filter(|q| q.held_for(hero)).cloned().collect())
    }

    /// The player says that a held edit is for the hero who plays now.
    pub fn confirm(&self, id: u64) -> Result<Queued, String> {
        let mut s = self.running()?;
        let s = &mut *s;
        let hero = s.hosted.as_ref().expect("the game runs");
        let items = view::items(&s.snapshot.as_ref().ok_or("the game has not started yet")?.1);
        let q = s.queue.iter_mut().find(|q| q.id == id && q.held_for(hero)).ok_or("no such change")?;
        q.move_to(hero);
        if let Some(t) = q.edit.target_mut() {
            t.follow(&items);
            // Only an item in a closed stash or cube can still show up at its place.
            let closed = matches!(t.place, Place::At { page: PAGE_STASH | PAGE_CUBE, .. });
            t.lost |= t.id.is_none() && !closed;
        }
        Ok(q.clone())
    }

    /// Reads or changes the damage log of this game.
    pub fn log<T>(&self, work: impl FnOnce(&mut Log) -> T) -> Result<T, String> {
        Ok(work(&mut self.current()?.log))
    }

    /// The installed tables of this game, for what is said about it. [`Hub::data`] has those of whatever runs.
    pub fn own_data(&self) -> Result<Arc<Data>, String> {
        let edition = self.current()?.edition();
        Data::for_edition(edition)
    }

    /// The window that shows this game publishes what it draws. Others see it a few times a second.
    pub fn publish(&self, snapshot: &Snapshot, now: Instant) {
        let Ok(mut s) = self.running() else { return };
        let s = &mut *s;
        if !s.hosted.as_ref().is_some_and(|h| h.character.eq_ignore_ascii_case(&snapshot.hud.character_name)) {
            return;
        }
        // The hero goes on playing with items that have a change waiting. The last move before the end counts too.
        let mut waiting: Vec<_> = s.queue.iter_mut().filter(|q| q.hero.game == self.number).filter_map(|q| q.edit.target_mut()).collect();
        if !waiting.is_empty() {
            let items = view::items(snapshot);
            waiting.iter_mut().for_each(|t| t.follow(&items));
        }
        if s.snapshot.as_ref().is_none_or(|(at, _)| now.saturating_duration_since(*at) >= Duration::from_millis(200)) {
            s.snapshot = Some((now, Arc::new(snapshot.clone())));
        }
    }

    /// Queues a change of the hero's save.
    pub fn queue(&self, edit: Edit) -> Result<u64, String> {
        let mut s = self.running()?;
        let hero = Hosted { save: None, ..s.hosted.clone().expect("the game runs") };
        let id = self.hub.next.fetch_add(1, Ordering::Relaxed);
        s.queue.push(Queued { id, hero, edit });
        Ok(id)
    }

    pub fn snapshot(&self) -> Result<Arc<Snapshot>, String> {
        self.running()?.snapshot.as_ref().map(|s| s.1.clone()).ok_or_else(|| "the game has not started yet".into())
    }

    /// The name of the hero who plays.
    pub fn character(&self) -> Result<String, String> {
        Ok(self.running()?.hosted.as_ref().expect("the game runs").character.clone())
    }
}

pub fn hub() -> &'static Hub {
    static HUB: OnceLock<Hub> = OnceLock::new();
    HUB.get_or_init(Hub::new)
}

impl Hub {
    pub(super) fn new() -> Self {
        Self { enabled: AtomicBool::new(false), next: AtomicU64::new(1), state: Mutex::default() }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    pub fn set_enabled(&self, on: bool) {
        if on {
            self.lock().settings = Settings::load();
        }
        self.enabled.store(on, Ordering::Relaxed);
    }

    pub fn settings(&self) -> Settings {
        self.lock().settings.clone()
    }

    pub fn change_settings(&self, change: impl FnOnce(&mut Settings)) {
        let settings = {
            let mut s = self.lock();
            change(&mut s.settings);
            s.settings.clone()
        };
        if let Err(e) = settings.save() {
            chat().line(Speaker::Problem, format!("The settings were not saved: {e}"));
        }
    }

    pub fn hosted(&self) -> Option<Hosted> {
        self.lock().hosted.clone()
    }

    /// The game that runs now. Take it when the player or Clanker asks for something, not when the answer is ready.
    pub fn game(&self) -> Game<'_> {
        self.numbered(self.lock().game())
    }

    /// The game with the number that [`crate::mods::private_game`] gave when something was asked for.
    pub fn numbered(&self, number: u64) -> Game<'_> {
        Game { hub: self, number }
    }

    /// The worker reports each game it starts to host, and `None` when that ended.
    pub fn set_hosted(&self, hosted: Option<Hosted>) {
        let mut s = self.lock();
        if s.hosted.is_none() && hosted.is_none() {
            return;
        }
        // What could not be applied before this game follows its items in it.
        if let Some(hero) = &hosted {
            s.queue.iter_mut().filter(|q| q.is_for(hero)).for_each(|q| q.move_to(hero));
        }
        s.hosted = hosted;
        s.log.clear();
        s.snapshot = None;
    }

    /// The worker reports the digest of the save with which a game left the hero. Only for a game whose final save was
    /// surely written, or that nobody entered. Without this its edits wait for the player's word.
    pub fn saved(&self, game: u64, save: &str) {
        self.lock().queue.iter_mut().filter(|q| q.hero.game == game).for_each(|q| q.hero.save = Some(save.into()));
    }

    /// The hero in this file was deleted. Whoever is in it later is another one, however similar.
    pub fn deleted(&self, file: &Path) {
        for q in self.lock().queue.iter_mut().filter(|q| q.hero.file == file) {
            (q.hero.save, q.hero.birth) = (None, None);
        }
    }

    /// The installed tables of the running game, else of the newest edition.
    pub fn data(&self) -> Result<Arc<Data>, String> {
        let edition = self.lock().edition();
        Data::for_edition(edition)
    }

    // Queued save edits.

    #[cfg(test)]
    pub fn queued(&self) -> Vec<Queued> {
        self.lock().queue.clone()
    }

    /// The edits waiting for this hero, which leave the queue with [`Self::applied`], and the number of those for the
    /// same name that may mean another hero or an older save.
    pub fn edits_for(&self, hero: &Hosted) -> (Vec<Queued>, usize) {
        let s = self.lock();
        let (own, others): (Vec<_>, Vec<_>) = s.queue.iter().filter(|q| q.hero.named(hero)).partition(|q| q.is_for(hero));
        (own.into_iter().cloned().collect(), others.len())
    }

    pub fn applied(&self, done: &[Queued], outcomes: &[Outcome]) {
        self.lock().queue.retain(|q| !done.iter().any(|d| d.id == q.id));
        for o in outcomes {
            chat().line(if o.ok { Speaker::Notice } else { Speaker::Problem }, o.text.clone());
        }
    }

    // Damage.

    pub fn damage(&self, message: Message, now: Instant) {
        let mut s = self.lock();
        if s.hosted.is_none() {
            return;
        }
        let pets = s.snapshot.as_ref().and_then(|s| s.1.world_pointer.clone());
        s.log.push(message, now, |kind, id| match kind {
            // The game has one seat: every player in it is this one.
            UNIT_PLAYER => true,
            UNIT_MONSTER => pets.as_ref().is_some_and(|p| p.units.iter().any(|u| u.key.id.0 == id && (u.allied_pet || u.pet))),
            _ => false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn nothing_runs_outside_a_hosted_game() {
        let hub = Hub::new();
        let game = hub.game();
        assert!(game.queue(Edit::Hero(json!({}))).is_err());
        assert!(game.snapshot().is_err());
    }

    /// Each call is another game.
    fn hosted(character: &str) -> Option<Hosted> {
        static GAMES: AtomicU64 = AtomicU64::new(1);
        Some(Hosted { game: GAMES.fetch_add(1, Ordering::Relaxed), character: character.into(), edition: 3, save: Some("start".into()), ..Hosted::default() })
    }

    /// A tool takes its game first and asks later. The game can end, and the same hero can enter the next one, between
    /// any two of its steps.
    #[test]
    fn nothing_asked_for_in_one_game_reaches_the_next() {
        let hub = Hub::new();
        hub.set_hosted(hosted("Mira"));
        let old = hub.game();
        hub.set_hosted(None);
        hub.set_hosted(hosted("Mira"));
        let ended = "the game this was asked for has ended";
        assert_eq!(old.queue(Edit::Hero(json!({}))).unwrap_err(), ended);
        assert_eq!(old.snapshot().unwrap_err(), ended);
        assert!(hub.queued().is_empty());
        let new = hub.game();
        // The window of the old game draws its last frames.
        let mut last = Snapshot::default();
        last.hud.character_name = "Mira".into();
        old.publish(&last, Instant::now());
        assert!(new.snapshot().is_err(), "the hero has the same name");
        new.publish(&last, Instant::now());
        assert!(new.snapshot().is_ok());
        // Nor does it take back what was asked for in the new one.
        new.queue(Edit::Hero(json!({}))).unwrap();
        assert_eq!(old.cancel_all().unwrap_err(), ended);
        assert_eq!(old.cancel(None).unwrap_err(), ended);
        assert_eq!(old.log(Log::clear).unwrap_err(), ended);
        assert_eq!(old.own_data().err().as_deref(), Some(ended));
        assert_eq!(old.waiting().unwrap_err(), ended);
        assert_eq!(old.held().unwrap_err(), ended);
        assert_eq!(old.confirm(1).unwrap_err(), ended);
        assert_eq!((hub.queued().len(), new.cancel_all()), (1, Ok(1)));
        // A game that follows without a report of the end is another one too.
        hub.set_hosted(hosted("Mira"));
        assert_eq!(new.queue(Edit::Hero(json!({}))).unwrap_err(), ended);
    }

    #[test]
    fn a_waiting_change_follows_its_item() {
        use super::super::edits::{PAGE_INVENTORY, Place};
        use crate::presentation::{HoverQuality, InventoryView, ItemHover, ItemView};
        use d2r_ui::inventory::Location;
        let hub = Hub::new();
        hub.set_hosted(hosted("Mira"));
        let start = Instant::now();
        let time = std::cell::Cell::new(Duration::ZERO);
        // Rings by id, each at a column of the first row.
        let show = |rings: &[(u32, u8)]| {
            time.set(time.get() + Duration::from_secs(1));
            let ring = |&(id, column): &(u32, u8)| ItemView {
                id, label: "Ring".into(), size: [1, 1], location: Location::Bag { column, row: 0 }, art: None, classic_art: None, usable: false,
                hover: ItemHover { base_code: Some("rin".into()), quality: Some(HoverQuality::Rare), ..Default::default() },
            };
            let mut s = Snapshot { inventory: Some(Arc::new(InventoryView { size: [10, 4], items: rings.iter().map(ring).collect() })), ..Default::default() };
            s.hud.character_name = "Mira".into();
            hub.game().publish(&s, start + time.get());
        };
        show(&[(7, 0), (8, 1)]);
        let first = view::items(&hub.game().snapshot().unwrap()).remove(0);
        assert_eq!(first.id, 7);
        hub.game().queue(Edit::Delete { target: first.target() }).unwrap();
        let target = || match &hub.queued()[0].edit {
            Edit::Delete { target } => target.clone(),
            other => panic!("{other:?}"),
        };
        let at = |x| Place::At { page: PAGE_INVENTORY, x, y: 0 };
        show(&[(8, 0), (7, 1)]);
        assert_eq!((target().place, target().lost), (at(1), false), "two rings changed places");
        show(&[(8, 1)]);
        assert!(target().lost, "another ring lies where it was");
        show(&[(8, 1), (7, 4)]);
        assert_eq!((target().place, target().lost), (at(4), false), "it was only on the cursor");
        show(&[]);
        assert_eq!((target().place, target().lost), (at(4), false), "a closed stash tells nothing");
        // The last move before the end, sooner than the next copy of the snapshot.
        time.set(time.get() - Duration::from_millis(950));
        show(&[(7, 5)]);
        assert_eq!(target().place, at(5));
        // The change could not be applied, and the hero plays on. The item has another id, and a twin comes to its
        // place once it has been moved.
        let played = hub.game().number;
        hub.set_hosted(None);
        hub.saved(played, "start");
        hub.set_hosted(hosted("Mira"));
        assert_eq!(target().id, None, "ids of the next game are others");
        show(&[(7, 9)]);
        assert_eq!((target().place, target().id, target().lost), (at(5), None, false), "the bag is not complete yet");
        show(&[(7, 9), (20, 5)]);
        assert_eq!(target().id, Some(20));
        show(&[(7, 5), (20, 2)]);
        assert_eq!((target().place, target().id, target().lost), (at(2), Some(20), false));
    }

    #[test]
    fn a_waiting_change_never_takes_over_another_item() {
        use super::super::edits::{PAGE_INVENTORY, Place, Target};
        use crate::presentation::HoverQuality::{Magic, Rare};
        use crate::presentation::{HoverField, InventoryView, ItemHover, ItemView};
        use d2r_ui::inventory::Location;
        let item = |id, code: &str, quality, level, column| ItemView {
            id, label: "Ring".into(), size: [1, 1], location: Location::Bag { column, row: 0 }, art: None, classic_art: None, usable: false,
            hover: ItemHover { base_code: Some(code.into()), quality, item_level: level, ..Default::default() },
        };
        let first = item(7, "rin", Some(Rare), Some(60), 0);
        let chosen = view::Item::of(&first, PAGE_INVENTORY).unwrap().target();
        // What a queued change is about after the window has shown these in turn.
        let after = |shown: &[ItemView]| -> Target {
            let hub = Hub::new();
            hub.set_hosted(hosted("Mira"));
            hub.game().queue(Edit::Delete { target: chosen.clone() }).unwrap();
            for view in shown {
                let mut s = Snapshot { inventory: Some(Arc::new(InventoryView { size: [10, 4], items: vec![view.clone()] })), ..Default::default() };
                s.hud.character_name = "Mira".into();
                hub.game().publish(&s, Instant::now());
            }
            let Edit::Delete { target } = hub.queued().remove(0).edit else { panic!() };
            target
        };
        let at = |x| Place::At { page: PAGE_INVENTORY, x, y: 0 };
        for other in [item(7, "amu", Some(Rare), Some(60), 1), item(7, "rin", Some(Magic), Some(60), 1), item(7, "rin", Some(Rare), Some(61), 1)] {
            let gone = Target { id: None, lost: true, ..chosen.clone() };
            assert_eq!(after(std::slice::from_ref(&other)), gone, "its id belongs to another item");
            assert_eq!(after(&[other, item(7, "rin", Some(Rare), Some(60), 2)]), gone, "and is not trusted again");
        }
        // Less is told about it now, and it used up some charges and durability.
        let mut vague = item(7, "rin", None, None, 3);
        vague.hover.durability = HoverField::Unknown;
        assert_eq!(after(std::slice::from_ref(&vague)), Target { place: at(3), ..chosen.clone() });
        assert!(after(&[vague.clone(), item(7, "rin", Some(Rare), Some(61), 3)]).lost, "what was known at first still counts");
        // Nothing but the type was known at first. What shows later counts from then on.
        let chosen = view::Item::of(&item(7, "rin", None, None, 0), PAGE_INVENTORY).unwrap().target();
        let mut learned = chosen.clone();
        let look = |quality, level| [view::Item::of(&item(7, "rin", quality, level, 0), PAGE_INVENTORY).unwrap()];
        learned.follow(&look(Some(Rare), Some(60)));
        assert_eq!((learned.seen.quality, learned.seen.level, learned.lost), (Some("rare"), Some(60), false));
        learned.follow(&look(None, None));
        assert!(learned.seen.level == Some(60) && !learned.lost);
        learned.follow(&look(Some(Rare), Some(61)));
        assert!(learned.lost && learned.id.is_none());
    }

    /// Saves of 1.14d have no creation time: the save itself has to show that the hero is the same.
    #[test]
    fn a_recreated_legacy_hero_gets_changes_only_when_the_player_says_so() {
        use super::super::edits::{PAGE_INVENTORY, Place, Target};
        let hero = |game, save: &str| Hosted {
            game, character: "Mira".into(), edition: 2, file: "a/Mira.d2s".into(), class: 1, level: 1, save: Some(save.into()), ..Hosted::default()
        };
        let hub = Hub::new();
        let level = Edit::Hero(json!({ "level": 90 }));
        let ring = Edit::Delete { target: Target { id: Some(7), ..Target::at(Place::At { page: PAGE_INVENTORY, x: 0, y: 0 }, "rin") } };
        let count = |h: &Hosted| {
            let (own, others) = hub.edits_for(h);
            (own.len(), others)
        };
        hub.set_hosted(Some(hero(1, "one")));
        hub.game().queue(level.clone()).unwrap();
        hub.game().queue(ring).unwrap();
        // The game ends and leaves its last save. Only that one goes on.
        hub.set_hosted(None);
        assert_eq!((count(&hero(0, "one")), count(&hero(0, "two"))), ((0, 2), (0, 2)), "its final save is not known");
        hub.saved(1, "two");
        assert_eq!(count(&hero(0, "two")), (2, 0), "the same hero goes on");
        assert_eq!(count(&hero(0, "one")), (0, 2), "another save with the same name, class and level");
        // The changes cannot be written, and the hero plays on.
        hub.set_hosted(Some(hero(2, "two")));
        assert!(hub.game().held().unwrap().is_empty());
        hub.set_hosted(None);
        assert_eq!(count(&hero(0, "two")), (0, 2), "the save before the second game proves nothing after it");
        hub.saved(2, "three");
        hub.saved(1, "old");
        assert_eq!(count(&hero(0, "three")), (2, 0));
        // Deleted and made again, down to the same bytes.
        hub.deleted("b/Mira.d2s".as_ref());
        assert_eq!(count(&hero(0, "three")), (2, 0));
        hub.deleted("a/Mira.d2s".as_ref());
        assert_eq!(count(&hero(0, "three")), (0, 2));
        hub.set_hosted(Some(hero(3, "three")));
        let game = hub.game();
        let held = game.held().unwrap();
        assert_eq!(held.len(), 2);
        assert!(game.confirm(held[0].id).is_err(), "nobody sees the hero yet");
        let mut s = Snapshot::default();
        s.hud.character_name = "Mira".into();
        game.publish(&s, Instant::now());
        assert_eq!(game.confirm(held[0].id).unwrap().edit, level);
        assert!(game.confirm(held[0].id).is_err(), "once is enough");
        assert!(game.confirm(held[1].id).unwrap().edit.target().unwrap().lost, "this hero has no such ring");
        assert!(game.held().unwrap().is_empty());
        assert_eq!(count(&hero(0, "three")), (0, 2), "the word of the player is for this game");
        hub.saved(3, "four");
        assert_eq!(count(&hero(0, "four")), (2, 0));
        // Not in the game of another edition, whatever the name.
        hub.set_hosted(Some(Hosted { edition: 3, ..hero(4, "four") }));
        assert!(hub.game().held().unwrap().is_empty() && hub.game().confirm(held[0].id).is_err());
    }

    #[test]
    fn a_change_waits_for_its_hero_and_no_namesake() {
        let hub = Hub::new();
        let hero = Hosted { character: "Mira".into(), edition: 3, file: "a/Mira.d2s".into(), class: 1, level: 20, birth: Some(7), ..hosted("Mira").unwrap() };
        hub.set_hosted(Some(hero.clone()));
        hub.game().queue(Edit::Hero(json!({ "level": 90 }))).unwrap();
        let waits = |now: &Hosted| {
            let (own, others) = hub.edits_for(now);
            (own.len(), others)
        };
        assert_eq!(waits(&Hosted { game: 900, character: "mira".into(), level: 21, ..hero.clone() }), (1, 0));
        for other in [
            Hosted { birth: Some(8), ..hero.clone() }, Hosted { edition: 2, ..hero.clone() }, Hosted { file: "b/Mira.d2s".into(), ..hero.clone() },
            Hosted { class: 2, ..hero.clone() }, Hosted { hardcore: true, ..hero.clone() }, Hosted { expansion: true, ..hero.clone() },
            Hosted { level: 1, ..hero.clone() },
        ] {
            assert_eq!(waits(&other), (0, 1), "{other:?}");
        }
        // The creation time proves the hero, but not that an item is still where it was.
        let played = Hosted { save: Some("played elsewhere".into()), ..hero.clone() };
        assert_eq!(waits(&played), (1, 0));
        let target = super::super::edits::Target::at(super::super::edits::Place::Worn(1), "cap");
        hub.game().queue(Edit::Delete { target }).unwrap();
        assert_eq!(waits(&hero), (1, 1), "nobody knows yet what the game leaves");
        hub.saved(hero.game, "start");
        assert_eq!((waits(&played), waits(&hero)), ((1, 1), (2, 0)));
        assert_eq!(waits(&Hosted { character: "Other".into(), ..hero.clone() }), (0, 0));
        // Nor does it prove what the hero carries: a build stores all of that, or replaces it.
        for build in [Edit::SaveBuild("fire".into()), Edit::LoadBuild("fire".into())] {
            hub.game().cancel_all().unwrap();
            hub.game().queue(build.clone()).unwrap();
            assert_eq!(waits(&hero), (0, 1), "{build:?}: its final save is not known");
            hub.saved(hero.game, "start");
            assert_eq!((waits(&played), waits(&hero)), ((0, 1), (1, 0)), "{build:?}");
        }
    }

    #[test]
    fn edits_wait_for_their_character() {
        let _one = crate::mods::hotkeys::INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
        chat().set_enabled(true);
        let hub = Hub::new();
        hub.set_hosted(hosted("Mira"));
        let first = hub.game().queue(Edit::Hero(json!({ "level": 5 }))).unwrap();
        hub.game().queue(Edit::Hero(json!({ "level": 6 }))).unwrap();
        let hero = |name| Hosted { character: String::from(name), edition: 3, save: Some("start".into()), ..Hosted::default() };
        assert!(hub.edits_for(&hero("Other")) == (Vec::new(), 0));
        assert_eq!(hub.game().cancel(None).unwrap().unwrap().edit, Edit::Hero(json!({ "level": 6 })));
        hub.saved(hub.game().number, "start");
        let (waiting, _) = hub.edits_for(&hero("mira"));
        assert_eq!(waiting.iter().map(|q| q.id).collect::<Vec<_>>(), [first]);
        hub.set_hosted(None);
        // The queue outlives the game: it is applied when the character is opened again.
        assert_eq!(hub.edits_for(&hero("Mira")).0.len(), 1);
        hub.applied(&waiting, &[Outcome { ok: true, text: "the edit is done".into() }]);
        assert!(hub.queued().is_empty());
        let told = chat().lines().iter().any(|l| l.text == "the edit is done");
        chat().set_enabled(false);
        assert!(told);
    }
}
