//! Checks against the installed tables and real saves. They need game files, so they run only when asked for:
//! `D2R_GAME_FILES` names the installation and `THEORYCRAFTER_SAVES` a directory with copies of saves.

use std::collections::BTreeMap;
use std::sync::Arc;

use d2_items::item_codec::MODE_BELT;
use d2_save::character::{self, Character, SavedItem};
use d2r_ui::ui::Input;
use serde_json::{Value, json};

use super::*;
use crate::mods::theorycrafter::edits::{self, Builds};
use crate::mods::theorycrafter::{MOD_ID, build, describe, extension, words};
use crate::mods::theorycrafter::hub::Hosted;

/// Builds in memory.
#[derive(Default)]
struct Shelf(Mutex<BTreeMap<String, Vec<u8>>>);

impl Builds for Shelf {
    fn store(&self, name: &str, save: &[u8]) -> Result<(), String> {
        self.0.lock().unwrap().insert(name.into(), save.to_vec());
        Ok(())
    }

    fn load(&self, name: &str) -> Result<Vec<u8>, String> {
        self.0.lock().unwrap().get(name).cloned().ok_or_else(|| "no such build".into())
    }
}

fn read(bytes: &[u8]) -> (Arc<Data>, Character) {
    let version = u32::from_le_bytes(bytes[4..8].try_into().unwrap());
    if version < 97 {
        let data = Data::for_edition(LEGACY).unwrap();
        let c = character::read(bytes, &data.save).unwrap();
        return (data, c);
    }
    let data = Data::for_edition(3).unwrap();
    let c = character::read(bytes, &data.save).unwrap();
    let data = Data::for_edition(c.d2r.as_ref().unwrap().game_version()).unwrap();
    let c = character::read(bytes, &data.save).unwrap();
    (data, c)
}

fn saves() -> Vec<(String, Vec<u8>)> {
    let dir = std::env::var_os("THEORYCRAFTER_SAVES").expect("THEORYCRAFTER_SAVES");
    let mut out: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "d2s"))
        .map(|p| (p.file_stem().unwrap().to_string_lossy().into_owned(), std::fs::read(&p).unwrap())).collect();
    out.sort();
    // A character that was never in a game has only its header.
    out.retain(|(name, bytes)| {
        let fresh = bytes.len() == d2_save::save_header::HEADER_LEN;
        if fresh {
            let error = edits::apply(&Data::for_edition(LEGACY).unwrap(), bytes, &[], &Shelf::default()).unwrap_err();
            assert!(error.contains("play it once"), "{name}: {error}");
        }
        !fresh
    });
    assert!(!out.is_empty(), "no saves");
    // The same heroes as characters of the game without the expansion.
    let classic: Vec<_> = out.iter().filter(|(_, bytes)| bytes[4] == 96).filter_map(|(name, bytes)| {
        let (data, mut c) = read(bytes);
        if c.header.class > 4 || !c.header.expansion {
            return None;
        }
        c.header.expansion = false;
        c.header.merc = Default::default();
        (c.items.player, c.items.corpses, c.items.mercenary, c.items.golem) = Default::default();
        Some((format!("{name} without the expansion"), edits::write(&c, &data).unwrap()))
    }).take(1).collect();
    out.extend(classic);
    out
}

fn expansion(data: &Data, c: &Character) -> bool {
    if data.edition == LEGACY { c.header.expansion } else { data.edition != 1 }
}

/// Applies edits that all have to work.
fn applied(data: &Data, bytes: &[u8], edits: &[Edit]) -> Character {
    let (out, outcomes) = edits::apply(data, bytes, edits, &Shelf::default()).unwrap();
    for o in &outcomes {
        assert!(o.ok, "{}", o.text);
    }
    character::read(&out, &data.save).unwrap()
}

fn refused(data: &Data, bytes: &[u8], edit: Edit) -> String {
    let (out, outcomes) = edits::apply(data, bytes, &[edit], &Shelf::default()).unwrap();
    assert!(!outcomes[0].ok, "{} should be refused", outcomes[0].text);
    let (before, after) = (character::read(bytes, &data.save).unwrap(), character::read(&out, &data.save).unwrap());
    assert!(before.items == after.items && before.stats.stats == after.stats.stats, "a refused edit changes nothing");
    outcomes[0].text.clone()
}

/// An empty bag and stash, so that room is never the reason of a failure.
fn emptied(data: &Data, c: &Character) -> Vec<u8> {
    let mut c = c.clone();
    c.items.player.clear();
    edits::write(&c, data).unwrap()
}

#[test]
#[ignore = "needs the installed game and saves"]
fn installed_saves_keep_everything_without_edits() {
    for (name, bytes) in saves() {
        let (data, before) = read(&bytes);
        let after = applied(&data, &bytes, &[]);
        assert!(before.items == after.items && before.stats.stats == after.stats.stats && before.skills == after.skills, "{name}");
        eprintln!("{name}: edition {}, class {}, {} items", data.edition, before.header.class, before.items.player.len());
    }
}

#[test]
#[ignore = "needs the installed game and saves"]
fn installed_hero_values_stop_at_the_field_width() {
    for (name, bytes) in saves() {
        let (data, before) = read(&bytes);
        for (id, key) in [(0, "strength"), (2, "dexterity"), (3, "vitality"), (1, "energy"), (5, "skill_points"), (4, "stat_points")] {
            let top = data.hero_limit(id);
            let after = applied(&data, &bytes, &[Edit::Hero(json!({ key: top }))]);
            assert_eq!(edits::hero_stat(&after, id), top as u64, "{name} {key}");
            refused(&data, &bytes, Edit::Hero(json!({ key: top + 1 })));
            eprintln!("{name}: {key} up to {top}");
        }
        let after = applied(&data, &bytes, &[Edit::Hero(json!({ "level": 99, "gold": 990_000, "stash_gold": 2_500_000 }))]);
        assert_eq!((after.header.level, edits::hero_stat(&after, 12)), (99, 99), "{name}");
        // Points of attributes come back in full.
        let reset = applied(&data, &bytes, &[Edit::Hero(json!({ "reset_stats": true }))]);
        let sum = |c: &Character| [0, 1, 2, 3, 4].map(|id| edits::hero_stat(c, id)).iter().sum::<u64>();
        assert_eq!(sum(&before), sum(&reset), "{name}");
        let (spent, free) = (before.skills.iter().map(|s| i64::from(*s)).sum::<i64>(), edits::hero_stat(&before, 5) as i64);
        let reset = Edit::Hero(json!({ "reset_skills": true }));
        if spent + free > data.hero_limit(5) {
            // More points than the save can hold unspent are not thrown away.
            assert!(refused(&data, &bytes, reset).contains("at most"));
        } else {
            let after = applied(&data, &bytes, &[reset]);
            assert!(after.skills.iter().all(|s| *s == 0));
            assert_eq!(edits::hero_stat(&after, 5) as i64, spent + free, "{name}");
        }
    }
}

#[test]
#[ignore = "needs the installed game and saves"]
fn installed_item_stats_stop_at_the_field_width() {
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        let bytes = emptied(&data, &c);
        let ring = |stat: &str, value: i64| Edit::Create { spec: json!({ "code": "rin", "quality": "magic", "stats": [{ "stat": stat, "value": value }] }), place: Place::Auto };
        for stat in ["fireresist", "strength", "maxhp", "tohit", "item_magicbonus", "item_allskills", "item_fastercastrate", "maxdamage"] {
            let (_, top) = data.item_range(stat).unwrap();
            let id = data.stat_id(stat).unwrap();
            let after = applied(&data, &bytes, &[ring(stat, top)]);
            let stats = &after.items.player[0].item.ext.as_ref().unwrap().lists;
            assert!(format!("{stats:?}").contains(&top.to_string()), "{name} {stat} ({id}) {top}: {stats:?}");
            refused(&data, &bytes, ring(stat, top + 1));
            eprintln!("{name}: {stat} up to {top}");
        }
        let fire = data.item_range("fireresist").unwrap().1;
        assert_eq!(fire, if data.edition == LEGACY { 205 } else { 311 }, "{name}");
    }
}

/// Every base, unique, set item and runeword of the tables can be created, written and read back.
#[test]
#[ignore = "needs the installed game and saves"]
fn installed_items_can_all_be_created() {
    let mut done = std::collections::HashSet::new();
    let mut failures = Vec::new();
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        let full = expansion(&data, &c);
        if !done.insert((data.edition, full)) {
            continue;
        }
        let bytes = emptied(&data, &c);
        let mut specs: Vec<(bool, Value)> = Vec::new();
        for b in data.bases.values() {
            specs.push((b.expansion, json!({ "code": b.code })));
            if !b.compact {
                specs.push((b.expansion, json!({ "code": b.code, "quality": "superior", "ethereal": true })));
            }
        }
        for kind in [Kind::Unique, Kind::SetItem, Kind::Runeword] {
            for hit in kb::search(&data, "", Some(kind), usize::MAX) {
                let (key, hit) = (hit.key.clone(), hit);
                match kind {
                    Kind::Unique => specs.push((data.unique(&key).unwrap().expansion, json!({ "unique": hit.key }))),
                    Kind::SetItem => specs.push((false, json!({ "set": hit.key }))),
                    _ => {
                        let w = data.runeword(&key).unwrap();
                        let base = data.bases.values().find(|b| data.fits(&b.code, &w.include, &w.exclude) && data.max_sockets(b, 99) >= w.runes.len() as i64);
                        if let Some(base) = base {
                            specs.push((true, json!({ "code": base.code, "runeword": hit.key })));
                        }
                    }
                }
            }
        }
        let (mut made, mut kept_out) = (0, 0);
        for (needs_expansion, spec) in specs {
            let edit = Edit::Create { spec: spec.clone(), place: Place::Auto };
            let (_, outcomes) = edits::apply(&data, &bytes, &[edit], &Shelf::default()).unwrap();
            match (outcomes[0].ok, full || !needs_expansion) {
                (true, true) => made += 1,
                (false, false) => kept_out += 1,
                (false, true) if !full && outcomes[0].text.contains("expansion") => kept_out += 1,
                (ok, _) => failures.push(format!("{name}: edition {}: {spec}: ok {ok}: {}", data.edition, outcomes[0].text)),
            }
        }
        eprintln!("{name}: edition {}, expansion {full}: {made} kinds created, {kept_out} refused without the expansion", data.edition);
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

#[test]
#[ignore = "needs the installed game and saves"]
fn installed_items_can_be_changed_copied_and_deleted() {
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        let bytes = emptied(&data, &c);
        let (sword, at) = ("crs", Place::At { page: PAGE_INVENTORY, x: 0, y: 0 });
        let target = || edits::Target::at(at, sword);
        let made = applied(&data, &bytes, &[Edit::Create { spec: json!({ "code": sword, "sockets": 3 }), place: Place::Auto }]);
        let bytes = edits::write(&made, &data).unwrap();
        let after = applied(&data, &bytes, &[
            Edit::Modify { target: target(), spec: json!({ "ethereal": true, "max_durability": 33, "durability": 33 }) },
            Edit::Copy { target: target(), place: Place::Page(PAGE_STASH) },
            Edit::Create { spec: json!({ "unique": "The Stone of Jordan" }), place: Place::Worn(6) },
        ]);
        assert_eq!(after.items.player.len(), 3, "{name}");
        let bytes = edits::write(&after, &data).unwrap();
        let after = applied(&data, &bytes, &[Edit::Delete { target: target() }]);
        assert_eq!(after.items.player.len(), 2, "{name}");
        refused(&data, &bytes, Edit::Create { spec: json!({ "unique": "Harlequin Crest" }), place: Place::Worn(6) });
        let shelf = Shelf::default();
        edits::apply(&data, &bytes, &[Edit::SaveBuild("a".into())], &shelf).unwrap();
        let (back, o) = edits::apply(&data, &emptied(&data, &c), &[Edit::LoadBuild("a".into())], &shelf).unwrap();
        assert!(o[0].ok, "{}", o[0].text);
        assert_eq!(character::read(&back, &data.save).unwrap().items.player.len(), 3, "{name}");
    }
}

#[test]
#[ignore = "needs the installed game and saves"]
fn installed_items_can_be_changed_on_the_mercenary_and_in_the_belt() {
    let mut seen = [0, 0];
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        let level = |i: &SavedItem| i.item.ext.as_ref().map(|e| e.ilvl);
        for item in c.items.mercenary.iter().flatten().flatten().filter(|i| i.item.ext.is_some()) {
            let Some(Place::Worn(slot)) = Place::of(&item.item) else { panic!("{name}: a mercenary only wears items") };
            let target = || edits::Target::at(Place::Mercenary(slot), &item.item.code_str());
            let worn = |c: &Character| c.items.mercenary.clone().flatten().unwrap_or_default();
            let after = applied(&data, &bytes, &[Edit::Modify { target: target(), spec: json!({ "ilvl": 77 }) }]);
            let changed = worn(&after).into_iter().find(|i| i.item.body_loc == slot).unwrap();
            assert_eq!((level(&changed), worn(&after).len()), (Some(77), worn(&c).len()), "{name}");
            assert_eq!(after.items.player, c.items.player, "{name}");
            let after = applied(&data, &bytes, &[Edit::Delete { target: target() }]);
            assert_eq!(worn(&after).len() + 1, worn(&c).len(), "{name}");
            seen[0] += 1;
        }
        if let Some(item) = c.items.player.iter().find(|i| i.item.mode == MODE_BELT) {
            let target = edits::Target::at(Place::of(&item.item).unwrap(), &item.item.code_str());
            let after = applied(&data, &bytes, &[Edit::Delete { target }]);
            assert_eq!(after.items.player.len() + 1, c.items.player.len(), "{name}");
            seen[1] += 1;
        }
    }
    eprintln!("{} items of mercenaries, {} belts", seen[0], seen[1]);
    assert!(seen[0] > 0 && seen[1] > 0, "{seen:?}");
}

/// What the client would know about a saved item at a place.
fn seen(data: &Data, item: &SavedItem, place: Place) -> view::Item {
    let ext = item.item.ext.as_ref().unwrap();
    let words = describe::item_text(data, item);
    view::Item {
        place, name: words.name, base: words.base, code: item.item.code_str(), quality: words.quality, level: Some(ext.ilvl as u8), ethereal: false, identified: true,
        sockets: ext.sockets.map(|n| (0, n as u8)), defense: ext.defense, durability: ext.max_dur.map(|m| (ext.cur_dur.unwrap_or(m), m)), quantity: None,
        stats: describe::values(&ext.lists[0]), set_bonuses: Vec::new(), usable: false, id: 1, art: None, affixes: affixes::stored(&ext.quality),
        complete: true,
        seen: edits::Seen {
            quality: Some(words.quality), level: Some(ext.ilvl as u8), ethereal: Some(false), sockets: Some(ext.sockets.unwrap_or(0) as u8),
            affixes: affixes::stored(&ext.quality), stats: Some(edits::Seen::comparable(describe::values(&ext.lists[0]).into_iter())),
        },
    }
}

/// An edit changes the item that was chosen or nothing, whatever the hero and the other edits did with its place.
#[test]
#[ignore = "needs the installed game and saves"]
fn installed_edits_find_the_chosen_item() {
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        let bytes = emptied(&data, &c);
        let ring = |prefix: &str, place| Edit::Create { spec: json!({ "code": "rin", "ilvl": 60, "rare": { "prefixes": [prefix] } }), place };
        let bag = |x| Place::At { page: PAGE_INVENTORY, x, y: 0 };
        let made = applied(&data, &bytes, &[ring("Crimson", bag(0)), ring("Azure", bag(1)), ring("Crimson", Place::Worn(6))]);
        let bytes = edits::write(&made, &data).unwrap();
        let at = |c: &Character, place| c.items.player.iter().find(|i| Place::of(&i.item) == Some(place)).cloned();
        let affix = |c: &Character, place| at(c, place).map(|i| affixes::stored(&i.item.ext.unwrap().quality).unwrap()[0].unwrap());
        let chosen = |place| seen(&data, &at(&made, place).unwrap(), place).target();
        let (red, blue) = (affix(&made, bag(0)), affix(&made, bag(1)));
        assert_ne!(red, blue);

        // The two rings changed places after the choice.
        let mut swapped = made.clone();
        for i in swapped.items.player.iter_mut().filter(|i| matches!(Place::of(&i.item), Some(Place::At { .. }))) {
            i.item.x = 1 - i.item.x;
        }
        let swapped = edits::write(&swapped, &data).unwrap();
        for edit in [
            Edit::Delete { target: chosen(bag(0)) }, Edit::Copy { target: chosen(bag(0)), place: Place::Auto },
            Edit::Modify { target: chosen(bag(0)), spec: json!({ "ilvl": 5 }) },
        ] {
            let error = refused(&data, &swapped, edit);
            assert!(error.contains("not the chosen one, its affixes differs"), "{name}: {error}");
        }
        // It is gone, and the only ring that is left is no stand-in.
        let mut alone = made.clone();
        alone.items.player.retain(|i| Place::of(&i.item) == Some(bag(1)));
        let alone = edits::write(&alone, &data).unwrap();
        assert!(refused(&data, &alone, Edit::Delete { target: chosen(bag(0)) }).contains("is gone"), "{name}");
        let lost = edits::Target { lost: true, ..chosen(bag(0)) };
        assert!(refused(&data, &bytes, Edit::Delete { target: lost }).contains("another one is at"), "{name}");

        // Several edits of one item: each was chosen before the first is applied.
        let after = applied(&data, &bytes, &[
            Edit::Modify { target: chosen(bag(0)), spec: json!({ "ilvl": 70, "affixes": { "prefixes": ["Azure"] } }) },
            Edit::Modify { target: chosen(bag(0)), spec: json!({ "ilvl": 71 }) },
            Edit::Copy { target: chosen(bag(0)), place: bag(5) },
        ]);
        assert_eq!(at(&after, bag(5)).unwrap().item.ext.unwrap().ilvl, 71, "{name}");
        assert_eq!(affix(&after, bag(5)), blue, "{name}");
        // A new ring takes the finger. The edit that follows is for the one that was worn.
        let after = applied(&data, &bytes, &[ring("Azure", Place::Worn(6)), Edit::Delete { target: chosen(Place::Worn(6)) }]);
        assert_eq!((affix(&after, Place::Worn(6)), after.items.player.len()), (blue, 3), "{name}");
        // Nothing changes an item that an earlier edit deleted, nor the one that came to its place.
        let (after, o) = edits::apply(&data, &bytes, &[
            Edit::Delete { target: chosen(bag(0)) }, ring("Azure", bag(0)), Edit::Modify { target: chosen(bag(0)), spec: json!({ "ilvl": 5 }) },
        ], &Shelf::default()).unwrap();
        assert_eq!(o.iter().map(|o| o.ok).collect::<Vec<_>>(), [true, true, false], "{name}");
        assert!(o[2].text.contains("an earlier change deleted"), "{}", o[2].text);
        let (_, after) = read(&after);
        assert_eq!(at(&after, bag(0)).unwrap().item.ext.unwrap().ilvl, 60, "{name}");
        // A build brings its own items.
        let shelf = Shelf::default();
        edits::apply(&data, &swapped, &[Edit::SaveBuild("other".into())], &shelf).unwrap();
        let (_, o) = edits::apply(&data, &bytes, &[Edit::LoadBuild("other".into()), Edit::Delete { target: chosen(bag(0)) }], &shelf).unwrap();
        assert!(o[0].ok && !o[1].ok, "{name}: {o:?}");
    }
}

/// What is not known about an item stays, and mistakes in a request show before it waits.
#[test]
#[ignore = "needs the installed game"]
fn installed_affix_requests_are_checked() {
    let data = Data::for_edition(3).unwrap();
    let hub = crate::mods::theorycrafter::hub::Hub::new();
    hub.set_hosted(Some(Hosted { game: 1, character: "Mira".into(), edition: 3, ..Hosted::default() }));
    let mut b = Builder { data: &data, rng: Rng::seeded(1), class: None, roll: Roll::Max, warnings: Vec::new() };
    let ring = b.create(&json!({ "code": "rin", "ilvl": 60, "rare": { "prefixes": ["Crimson"] } })).unwrap();
    let place = Place::At { page: PAGE_INVENTORY, x: 0, y: 0 };
    let target = seen(&data, &ring, place).target();
    let ask = |target: &edits::Target, spec: Value| tools::queued(&hub.game(), Edit::Modify { target: target.clone(), spec }).map(|_| ());
    let changes = |entry: Value| ask(&target, json!({ "affixes": { "prefixes": [entry] } }));
    for good in [json!("Azure"), json!(null), json!("keep"), json!({ "name": "Azure", "roll": "min" }), json!({ "name": "Azure", "value": 5 })] {
        assert_eq!(changes(good.clone()), Ok(()), "{good}");
    }
    for bad in [
        json!({ "nam": "Azure" }), json!({}), json!({ "name": null }), json!({ "name": "" }), json!({ "id": 3, "name": "Azure" }), json!({ "id": -3 }), json!(-1),
        json!({ "id": 0 }), json!({ "name": "Azure", "valeus": [5] }), json!({ "name": "Azure", "value": 5, "values": [5] }), json!({ "name": "Azure", "value": "five" }),
        json!({ "name": "Azure", "roll": 3 }), json!({ "name": "Azure", "values": [99] }), json!("Azzure"), json!([]),
    ] {
        assert!(changes(bad.clone()).is_err(), "{bad}");
        let new = json!({ "code": "rin", "magic": { "prefix": bad } });
        assert!(tools::queued(&hub.game(), Edit::Create { spec: new.clone(), place: Place::Auto }).is_err(), "{new}");
    }
    for bad in [json!({ "prefixes": ["Azure"], "prefix": "Azure" }), json!({ "prefixs": ["Azure"] }), json!({ "prefixes": "Azure" }), json!(["Azure"])] {
        assert!(ask(&target, json!({ "affixes": bad })).is_err(), "{bad}");
    }
    let plain = seen(&data, &b.create(&json!({ "code": "crs" })).unwrap(), place).target();
    assert!(ask(&plain, json!({ "affixes": { "prefixes": ["Azure"] } })).unwrap_err().contains("only magic, rare and crafted"));
    assert_eq!(hub.queued().len(), 5);

    // An affix that the tables do not have: looking changes nothing, and it cannot be taken off without its stats.
    let mut item = seen(&data, &ring, place);
    let ids = item.affixes.unwrap();
    item.affixes = Some([ids[0], Some(60_000), None, None, None, None]);
    let mut draft = Draft::of(&item);
    let solved = draft.slots(&data).unwrap();
    assert_eq!(affixes::ids(&solved.slots), item.affixes.unwrap());
    assert!(!draft.changed());
    assert!(draft.set_affix(&data, 1, None).is_err() && !draft.changed());
    draft.set_affix(&data, 0, None).unwrap();
    assert_eq!(draft.finished()["affix_ids"], affixes::lists([None, Some(60_000), None, None, None, None]));
    // Affixes are told but not all stats.
    let mut draft = Draft::of(&view::Item { complete: false, ..seen(&data, &ring, place) });
    assert!(draft.slots(&data).is_none() && draft.set_affix(&data, 0, None).is_err() && !draft.changed());
}

/// Stats that an affix shares with something else, and sockets that it opened.
#[test]
#[ignore = "needs the installed game"]
fn installed_affixes_leave_what_others_gave() {
    use d2_items::item_codec::Stat;
    let data = Data::for_edition(3).unwrap();
    let mut b = Builder { data: &data, rng: Rng::seeded(1), class: None, roll: Roll::Min, warnings: Vec::new() };
    // One skill at two levels, as two affixes can give it.
    let hit = data.stat_id("item_skillonhit").unwrap();
    let proc = |level: u32, value| Stat { id: hit, param: (40 << 6) | level, value };
    let mut stats = vec![proc(3, 5), proc(7, 10)];
    affixes::exchange(&data, &mut stats, &[proc(7, 10)], &[]);
    assert_eq!(stats, [proc(3, 5)]);
    let mut stats = vec![proc(3, 15)];
    affixes::exchange(&data, &mut stats, &[proc(3, 5)], &[]);
    assert_eq!(stats, [proc(3, 10)], "chances of one skill and level add up");

    let place = Place::At { page: PAGE_INVENTORY, x: 0, y: 0 };
    // The recipe of a crafted item can give a part of every stat.
    for quality in ["rare", "crafted"] {
        let ring = b.create(&json!({ "code": "rin", "ilvl": 77, quality: { "suffixes": [{ "name": "of the Giant", "roll": "max" }] } })).unwrap();
        let solved = Draft::of(&seen(&data, &ring, place)).slots(&data).unwrap();
        assert_eq!(solved.estimated[1], quality == "crafted", "{quality}");
    }
    // Sockets come and go with their affix, but never with something in them.
    let shield = data.base("Large Shield").unwrap();
    let (id, n) = data.prefixes.iter().filter(|a| a.spawnable && data.fits(&shield.code, &a.include, &a.exclude))
        .find_map(|a| Some((a.id, b.affix_gain(shield, 60, 0, &affixes::Chosen { id: a.id, values: Vec::new() }).ok()?.1?))).unwrap();
    let item = b.create(&json!({ "code": shield.code, "ilvl": 60, "magic": { "prefix": id } })).unwrap();
    let sockets = |i: &SavedItem| i.item.ext.as_ref().unwrap().sockets;
    assert_eq!(sockets(&item).map(i64::from), Some(n));
    let mut draft = Draft::of(&seen(&data, &item, place));
    draft.set_affix(&data, 0, None).unwrap();
    let bare = b.modify(&item, &draft.finished()).unwrap();
    assert_eq!((sockets(&bare), bare.item.flags & d2_items::item_codec::F_SOCKETED), (None, 0));
    let by_tool = b.modify(&item, &json!({ "affixes": { "prefixes": [null] } })).unwrap();
    assert_eq!(sockets(&by_tool), None);
    draft.set_affix(&data, 0, Some(affixes::Chosen { id, values: Vec::new() })).unwrap();
    let shown = draft.sockets();
    assert!(shown >= n, "the editor can choose a better roll");
    assert_eq!(sockets(&b.modify(&item, &draft.finished()).unwrap()).map(i64::from), Some(shown));
    let full = b.modify(&item, &json!({ "socketed": ["El Rune"] })).unwrap();
    assert!(b.modify(&full, &json!({ "affixes": { "prefixes": [null] } })).unwrap_err().contains("empty them first"));
    let mut view = seen(&data, &full, place);
    view.sockets = Some((1, n as u8));
    assert!(Draft::of(&view).set_affix(&data, 0, None).unwrap_err().contains("empty them first"));
}

/// Every affix that can roll: what it rolled is found again from the item's stats, and clearing it leaves no trace.
#[test]
#[ignore = "needs the installed game and saves"]
fn installed_affixes_are_found_and_taken_off() {
    let mut done = std::collections::HashSet::new();
    let mut failures = Vec::new();
    for (name, bytes) in saves() {
        let (data, _) = read(&bytes);
        if !done.insert(data.edition) {
            continue;
        }
        let (mut seen, mut variable) = (0, 0);
        for slot in [0, 1] {
            for a in affixes::table(&data, slot).iter().filter(|a| a.spawnable && !a.mods.is_empty()) {
                let Some(base) = data.bases.values().find(|b| b.spawnable && !b.compact && data.fits(&b.code, &a.include, &a.exclude)) else { continue };
                let mut b = Builder { data: &data, rng: Rng::seeded(u64::from(a.id)), class: None, roll: Roll::Random, warnings: Vec::new() };
                let mut magic = json!({});
                affixes::write(&mut magic, true, slot, Some(&affixes::Chosen { id: a.id, values: Vec::new() }));
                let item = match b.create(&json!({ "code": base.code, "magic": magic })) {
                    Ok(item) => item,
                    Err(e) => {
                        failures.push(format!("{} {}: {e}", a.id, a.name));
                        continue;
                    }
                };
                let stats = item.item.ext.as_ref().unwrap().lists[0].clone();
                let ids = affixes::stored(&item.item.ext.as_ref().unwrap().quality).unwrap();
                let solved = b.solve(base, 99, false, ids, &stats);
                let chosen = solved.slots[slot].clone().unwrap();
                variable += chosen.values.len();
                // The same values make the same item.
                let mut gain = Vec::new();
                affixes::exchange(&data, &mut gain, &[], &b.affix_gain(base, 99, slot, &chosen).unwrap().0);
                let gain = build::finish_list(&data, gain).unwrap_or_default();
                let key = if slot == 0 { "prefixes" } else { "suffixes" };
                let bare = b.modify(&item, &json!({ "affixes": { key: [null] } })).unwrap();
                let bare = bare.item.ext.unwrap();
                if gain != stats || !bare.lists[0].is_empty() || affixes::stored(&bare.quality) != Some([None; 6]) {
                    failures.push(format!("{} {} on {}: {stats:?}, found {chosen:?}, left {:?}", a.id, a.name, base.name, bare.lists[0]));
                }
                seen += 1;
            }
        }
        eprintln!("{name}: edition {}: {seen} affixes with {variable} variable values", data.edition);
        assert!(seen > 500);
    }
    assert!(failures.is_empty(), "{} failures:\n{}", failures.len(), failures.join("\n"));
}

/// An existing rare item changes one affix at a time in the editor and keeps the others, its name and its level.
#[test]
#[ignore = "needs the installed game and saves"]
fn installed_affixes_of_an_item_change_one_by_one() {
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        let bytes = emptied(&data, &c);
        let find = |slot: usize, name: &str, last: bool| {
            let mut fits = affixes::table(&data, slot).iter().filter(|a| a.name == name && a.spawnable && data.fits("rin", &a.include, &a.exclude)).map(|a| a.id);
            if last { fits.next_back() } else { fits.next() }.unwrap_or_else(|| panic!("{name}"))
        };
        let strength = data.stat_id("strength").unwrap();
        // Two suffixes of strength share one stat.
        let (weak, strong) = (find(1, "of Strength", false), find(1, "of the Giant", false));
        // The tables of the editions differ in what these roll.
        let most = |id| {
            let mut b = Builder { data: &data, rng: Rng::seeded(1), class: None, roll: Roll::Max, warnings: Vec::new() };
            b.ranges(data.base("rin").unwrap(), 77, affixes::affix(&data, 1, id).unwrap())[0].unwrap()[1]
        };
        let (low, high) = (most(weak), most(strong));
        let chosen = |id, value: i64| json!({ "id": id, "values": [value] });
        let fire = find(0, "Crimson", false);
        let rare = json!({ "code": "rin", "ilvl": 77, "rare": { "prefixes": [fire], "suffixes": [chosen(weak, low), chosen(strong, high)] } });
        let after = applied(&data, &bytes, &[Edit::Create { spec: rare, place: Place::Auto }]);
        let ring = &after.items.player[0];
        let of = |item: &SavedItem, id: u32| item.item.ext.as_ref().unwrap().lists[0].iter().find(|s| s.id == id).map(|s| s.value);
        let both = of(ring, strength);
        assert_eq!(both.map(i64::from), Some(low + high), "{name}");
        let bytes = edits::write(&after, &data).unwrap();
        let change = |work: &dyn Fn(&mut Draft)| {
            let mut draft = Draft::of(&seen(&data, ring, Place::of(&ring.item).unwrap()));
            assert!(draft.slots(&data).is_some() && !draft.changed(), "looking changes nothing");
            work(&mut draft);
            let preview = draft.preview(&data).unwrap();
            let after = applied(&data, &bytes, &[draft.edit(Place::Auto).unwrap()]);
            let new = after.items.player.into_iter().next().unwrap();
            assert_eq!(describe::item_text(&data, &new).lines, preview.lines, "{name}");
            let (a, b) = (ring.item.ext.as_ref().unwrap(), new.item.ext.as_ref().unwrap());
            assert_eq!((a.ilvl, a.seed, a.gfx), (b.ilvl, b.seed, b.gfx), "{name}");
            assert_eq!(describe::item_text(&data, ring).name, describe::item_text(&data, &new).name, "{name}");
            new
        };
        let ids = |item: &SavedItem| affixes::stored(&item.item.ext.as_ref().unwrap().quality).unwrap();
        // The stronger suffix goes: what is left fits the weaker one.
        let new = change(&|d| d.set_affix(&data, 3, None).unwrap());
        assert_eq!(ids(&new), [Some(fire), Some(weak), None, None, None, None]);
        let rest = of(&new, strength).unwrap();
        assert!((1..=low).contains(&i64::from(rest)), "{name}: {rest}");
        assert_eq!(of(&new, data.stat_id("fireresist").unwrap()), of(ring, data.stat_id("fireresist").unwrap()));
        // One value changes by exactly the difference.
        let new = change(&|d| {
            let mut c = d.slots(&data).unwrap().slots[0].clone().unwrap();
            c.values[0] = c.values[0].map(|v| v - 1);
            d.set_affix(&data, 0, Some(c)).unwrap();
        });
        let fireresist = data.stat_id("fireresist").unwrap();
        assert_eq!(of(&new, fireresist), of(ring, fireresist).map(|v| v - 1));
        assert_eq!((ids(&new), of(&new, strength)), (ids(ring), both));
        // A new one joins with its best values, and one is exchanged.
        let cold = find(0, "Azure", false);
        let new = change(&|d| {
            d.set_affix(&data, 2, Some(affixes::Chosen { id: cold, values: Vec::new() })).unwrap();
            d.set_affix(&data, 0, Some(affixes::Chosen { id: cold, values: Vec::new() })).unwrap();
            d.set_affix(&data, 2, None).unwrap();
        });
        assert_eq!(ids(&new), [Some(cold), Some(weak), None, Some(strong), None, None]);
        assert!(of(&new, data.stat_id("coldresist").unwrap()).is_some() && of(&new, fireresist).is_none());
        // The tool of Clanker does the same by name.
        let target = edits::Target::at(Place::of(&ring.item).unwrap(), "rin");
        let after = applied(&data, &bytes, &[Edit::Modify { target: target.clone(), spec: json!({ "affixes": { "prefixes": [{ "name": "Azure", "roll": "min" }], "suffixes": ["keep", null] } }) }]);
        assert_eq!(ids(&after.items.player[0])[3], None);
        assert!(of(&after.items.player[0], strength).is_some() && of(&after.items.player[0], fireresist).is_none());
        refused(&data, &bytes, Edit::Modify { target, spec: json!({ "affixes": { "suffixes": [{ "id": weak, "values": [99] }] } }) });
    }
}

/// Gives the hero of a picture things to wear and to carry.
fn dress(snapshot: &mut Snapshot) {
    use crate::presentation::{BeltItemView, BeltView, HirelingView, HoverQuality, InventoryView, ItemHover, ItemView};
    use d2r_ui::inventory::Location;
    let catalog = d2r_assets::item_catalog::ItemCatalog::load(d2r_assets::gamefiles::require(), "enUS");
    let mut next = 0;
    let mut item = |code: &str, label: &str, quality, location| {
        next += 1;
        let entry = catalog.resolve(&d2r_assets::item_catalog::ItemCode::new(code).unwrap()).unwrap();
        let hover = ItemHover { base_code: Some(code.into()), base_name: entry.display_name.clone(), quality: Some(quality), ..Default::default() };
        ItemView { id: next, label: label.into(), size: [1, 1], location, art: entry.base_icon.hd.path().map(str::to_owned), classic_art: None, usable: false, hover }
    };
    use HoverQuality::{Magic, Normal, Rare, Set, Unique};
    let worn = [
        (1, "uap", "Harlequin Crest", Unique), (2, "amu", "Tal Rasha's Adjudication", Set), (3, "uui", "Enigma", Unique), (4, "wnd", "Plague Song", Rare),
        (5, "uit", "Spirit", Unique), (6, "rin", "The Stone of Jordan", Unique), (8, "ulc", "Arachnid Mesh", Unique), (9, "xlb", "Waterwalk", Unique), (10, "xtg", "Magefist", Unique),
    ];
    let mut items: Vec<_> = worn.into_iter().map(|(slot, code, name, q)| item(code, name, q, Location::Equipment(slot))).collect();
    items.push(item("cm3", "Shimmering Grand Charm of Vita", Magic, Location::Bag { column: 9, row: 0 }));
    items.push(item("box", "Horadric Cube", Normal, Location::Bag { column: 0, row: 0 }));
    snapshot.inventory = Some(Arc::new(InventoryView { size: [10, 4], items }));
    snapshot.other_weapons = Arc::new(vec![item("crs", "Call to Arms", Unique, Location::Equipment(11)), item("uit", "Spirit", Unique, Location::Equipment(12))]);
    let potion = item("rvl", "Full Rejuvenation Potion", Normal, Location::Bag { column: 1, row: 0 });
    let slot = BeltItemView { id: potion.id, slot: 1, label: potion.label.clone(), art: None, classic_art: None };
    snapshot.belt = Some(Arc::new(BeltView { equipped: None, items: vec![slot], tips: vec![potion] }));
    snapshot.hireling = Some(Arc::new(HirelingView { equipment: vec![
        item("7s8", "Infinity", Unique, Location::Equipment(4)), item("xh9", "Crown of Thieves", Unique, Location::Equipment(1)), item("utp", "Fortitude", Unique, Location::Equipment(3)),
    ], ..Default::default() }));
}

#[test]
#[ignore = "needs the installed game"]
fn installed_worn_items_are_listed_by_their_place() {
    let mut snapshot = Snapshot::default();
    dress(&mut snapshot);
    let places: Vec<_> = view::items(&snapshot).iter().map(|i| i.place.describe()).collect();
    assert_eq!(places, [
        "head", "amulet", "armor", "weapon", "shield", "ring1", "belt", "boots", "gloves", "swap weapon", "swap shield",
        "inventory 0,0", "inventory 9,0", "belt 1", "mercenary head", "mercenary armor", "mercenary weapon",
    ]);
    for (item, place) in view::items(&snapshot).iter().zip(&places) {
        assert_eq!(Place::parse(place).unwrap(), item.place);
    }
}

#[test]
#[ignore = "needs the installed game"]
fn installed_knowledge_answers() {
    let data = Data::for_edition(3).unwrap();
    for (query, kind, want) in [
        ("harlequin", Kind::Unique, "Harlequin Crest"), ("enigma", Kind::Runeword, "Enigma"), ("baal", Kind::Monster, "Baal"),
        ("blizzard", Kind::Skill, "Blizzard"), ("chaos sanctuary", Kind::Level, "Chaos Sanctuary"), ("archon plate", Kind::Base, "Archon Plate"),
    ] {
        let hits = kb::search(&data, query, Some(kind), 5);
        assert!(hits.iter().any(|h| h.name.contains(want)), "{query}: {:?}", hits.iter().map(|h| &h.name).collect::<Vec<_>>());
        let found = kb::lookup(&data, kind, want).unwrap_or_else(|e| panic!("{want}: {e}"));
        eprintln!("{want}: {found}");
        assert!(!found.to_string().contains("_perlevel"), "{want}");
    }
    // Typed or misheard names.
    for (query, want) in [("harlekin crest", "Harlequin Crest"), ("shaako", "Shako"), ("stone jordan", "The Stone of Jordan"), ("mefisto", "Mephisto")] {
        let hits = kb::search(&data, query, None, 3);
        assert!(hits.iter().any(|h| h.name == want), "{query}: {:?}", hits.iter().map(|h| &h.name).collect::<Vec<_>>());
    }
    assert!(kb::search(&data, "xqzzvw", None, 3).is_empty());
    for name in ["Baal", "Diablo", "Mephisto", "Andariel", "Duriel", "Zombie"] {
        let m = data.monster(name).unwrap();
        eprintln!("{name}: row {} {} killable {} level {:?} life {:?}", m.id, m.key, m.killable, m.level, m.life);
        assert!(m.level[0] < 70, "{name} is the one of the normal game");
    }
}

/// Draws every tab to `THEORYCRAFTER_SHOTS/<name>.rgba` (1920x1080, RGBA).
#[test]
#[ignore = "needs the installed game"]
fn installed_panel_pictures() {
    use d2r_ui::options::store::{MemBackend, Store};
    let dir = std::path::PathBuf::from(std::env::var_os("THEORYCRAFTER_SHOTS").expect("THEORYCRAFTER_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let data = Data::for_edition(3).unwrap();
    let reader = d2r_ui::assets::GameReader::new().unwrap();
    let settings = Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
    let mut overlay = crate::presentation::window::configured_overlay(Box::new(reader), settings).unwrap();
    let mut snapshot = Snapshot::default();
    snapshot.hud.class = Some(1);
    for (id, v) in [(0, 156), (1, 35), (2, 25), (3, 320), (4, 5), (5, 3), (12, 92)] {
        snapshot.hud.attributes.insert(id, v);
    }
    snapshot.gold = Some(412_000);
    hub().set_hosted(Some(Hosted { game: 1, character: "Preview".into(), edition: 3, ..Hosted::default() }));
    let (w, h) = (1920u32, 1080u32);
    let mut shoot = |draw: &mut dyn FnMut(&mut d2r_ui::ui::Ui<'_>), name: &str| {
        // The second frame has the sizes the first one measured.
        for _ in 0..2 {
            let out = overlay.custom(&Input::default(), w, h, |u| draw(u));
            let mut rgba = vec![0u8; (w * h * 4) as usize];
            d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
            std::fs::write(dir.join(format!("{name}.rgba")), &rgba).unwrap();
            assert!(rgba.chunks(4).filter(|p| p[3] > 0).count() > 500_000, "{name} is empty");
        }
    };
    let mut panel = Panel::default();
    dress(&mut snapshot);
    panel.open_item(view::items(&snapshot).iter().find(|i| i.place == Place::Worn(1)).unwrap());
    shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, "items-worn");
    panel.source = Source::Of(Kind::Unique);
    panel.draft = Some(Draft::new(json!({ "unique": "Harlequin Crest" })));
    shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, "items-unique");
    panel.source = Source::Of(Kind::Runeword);
    panel.draft = Some(Draft::new(json!({ "code": "uui", "runeword": "Enigma" })));
    shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, "items-runeword");
    let affix = |prefix: bool, name: &str| {
        let list = if prefix { &data.prefixes } else { &data.suffixes };
        list.iter().filter(|a| a.name == name && data.fits("amu", &a.include, &a.exclude)).map(|a| a.id).next_back().unwrap_or_else(|| panic!("{name}"))
    };
    let mut rare = Draft::new(json!({ "code": "amu", "rare": { "prefixes": [affix(true, "Chromatic")], "suffixes": [affix(false, "of the Apprentice")] } }));
    rare.add_stat(data.stat_id("strength").unwrap() as u16, 0, 30);
    panel.draft = Some(rare);
    panel.picking = Some(Picking::Affix { prefix: true, slot: 1 });
    shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, "items-affix");
    panel.picking = None;
    // A rare amulet of the hero with all its affixes, one of them exchanged and one cleared.
    let id = |slot: usize, name: &str| affixes::table(&data, slot).iter().filter(|a| a.name == name && data.fits("amu", &a.include, &a.exclude)).map(|a| a.id).next_back().unwrap_or_else(|| panic!("{name}"));
    let mut b = Builder { data: &data, rng: Rng::seeded(5), class: None, roll: Roll::Random, warnings: Vec::new() };
    let owned = b.create(&json!({ "code": "amu", "ilvl": 89, "rare": {
        "prefixes": [id(0, "Chromatic"), id(0, "Dragon's"), id(0, "Ruby")], "suffixes": [id(1, "of the Apprentice"), id(1, "of the Titan"), id(1, "of Strength")],
    } })).unwrap();
    let mut owned = Draft::of(&seen(&data, &owned, Place::Worn(2)));
    panel.draft = Some(owned.clone());
    shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, "items-owned");
    owned.set_affix(&data, 2, None).unwrap();
    owned.set_affix(&data, 1, Some(affixes::Chosen { id: id(1, "of the Whale"), values: Vec::new() })).unwrap();
    panel.draft = Some(owned);
    shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, "items-changed");
    hub().game().queue(Edit::Create { spec: json!({ "unique": "Harlequin Crest" }), place: Place::Auto }).unwrap();
    for (tab, name) in [(Tab::Hero, "hero"), (Tab::Monsters, "monsters"), (Tab::Damage, "damage"), (Tab::Settings, "settings")] {
        panel.show(tab);
        if tab == Tab::Monsters {
            panel.monster = data.monster("Baal").map(|m| m.id);
        }
        shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, name);
    }
    // Another hero of this name had a change waiting.
    let other = Hosted { game: 2, character: "Preview".into(), edition: 3, save: Some("older".into()), ..Hosted::default() };
    hub().set_hosted(Some(other.clone()));
    hub().game().queue(Edit::Delete { target: edits::Target::at(Place::Worn(2), "amu") }).unwrap();
    hub().set_hosted(Some(Hosted { game: 3, save: Some("newer".into()), ..other }));
    panel.show(Tab::Hero);
    shoot(&mut |u| { panel.draw(u, [w, h], &Input::default(), &snapshot); }, "held");
    // Clanker with what this mod gives it.
    use crate::mods::clanker::{chat, extensions, panel as talk};
    extensions::extensions().register(MOD_ID, extension(hub()));
    chat::chat().set_enabled(true);
    chat::chat().begin(Some(chat::Topic { title: "Check my hero".into(), instructions: String::new() }), None).unwrap();
    for (who, text) in [
        (Speaker::Player, "How much cast rate do I need for the next step?"), (Speaker::Tool, "breakpoints"),
        (Speaker::Clanker, "This is a sample answer to show the layout."),
    ] {
        chat::chat().line(who, text);
    }
    let mut clanker = talk::Panel::default();
    for (tab, name) in [(talk::Tab::Chat, "chat"), (talk::Tab::Voice, "voice"), (talk::Tab::Settings, "clanker-settings")] {
        clanker.show(tab);
        shoot(&mut |u| clanker.draw(u, [w, h], &Input::default()), name);
    }
    chat::chat().set_enabled(false);
    extensions::extensions().remove(MOD_ID);
    hub().set_hosted(None);
}

/// Misheard names become names of the installed tables, and ordinary sentences stay as they are.
#[test]
#[ignore = "needs the installed game files"]
fn installed_names_are_put_right() {
    use crate::mods::clanker::names::{Names, joined};
    for edition in [LEGACY, 3] {
        let names = Names::current(&[Arc::new(words::all(&Data::for_edition(edition).unwrap()))]);
        let mut wrong = Vec::new();
        for (heard, want) in [
            ("give me a harlekin crest", "Harlequin Crest"),
            ("spawn mefisto here", "Mephisto"),
            ("an a racnid mesh please", "Arachnid Mesh"),
            ("make me tall russia's guardianship", "Tal Rasha's Guardianship"),
            ("compare it with stone of jordon", "Stone of Jordan"),
            ("travel to the arcane sanctuary", "Arcane Sanctuary"),
        ] {
            let got = joined(&names.correct(heard));
            if !got.to_lowercase().contains(&want.to_lowercase()) {
                wrong.push(format!("{edition}: {heard:?} -> {got:?}, wanted {want}"));
            }
        }
        for plain in [
            "how much damage do I do against a boss in hell",
            "please spawn ten monsters near me and then kill all of them",
            "what is the next step for faster cast rate",
            "give me more life and set my level to ninety nine",
            "add two hundred strength to my hero and make the item perfect",
            "can you show me the last hits in the damage log",
            "I would like to have better resistances, what should I change",
            "remove the third ring from my inventory and copy the other one",
            "why does this take so long, stop it now",
            "how many hits until he is dead when I use my strongest skill",
            "set all stats to the highest value this save can store",
            "which weapon is better for a sorceress, the staff or the orb",
        ] {
            let pieces = names.correct(plain);
            if pieces.iter().any(|p| p.heard.is_some()) {
                wrong.push(format!("{edition}: changed {plain:?} to {:?}", joined(&pieces)));
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    }
}

/// Draws the end of the Controls page with the commands of mods to `THEORYCRAFTER_SHOTS/controls.rgba`.
#[test]
#[ignore = "needs the installed game"]
fn installed_controls_list_the_commands_of_mods() {
    use crate::mods::clanker::extensions::Manifest;
    use crate::mods::{clanker, hotkeys};
    use d2r_ui::bindings::mod_keys;
    use d2r_ui::options::{Page, store::Store};
    use d2r_ui::overlay::Screen;
    let dir = std::path::PathBuf::from(std::env::var_os("THEORYCRAFTER_SHOTS").expect("THEORYCRAFTER_SHOTS"));
    std::fs::create_dir_all(&dir).unwrap();
    let _one = hotkeys::INSTALLING.lock().unwrap_or_else(|e| e.into_inner());
    let manifest = |id: &str, name: &str, toml: &str| Manifest { mod_id: id.into(), name: name.into(), toml: toml.into() };
    let counter = include_str!("../../../mods/sdk/examples/rust-clanker-tools/mod.toml");
    // It wants the key of another mod and one of the game.
    let late = "[[hotkeys]]\nid = \"roll\"\ntitle = \"Roll the Dice\"\nkey = \"Ctrl+F10\"\n[[hotkeys]]\nid = \"map\"\ntitle = \"Large Map\"\nkey = \"F1\"";
    let manifests = vec![
        manifest(clanker::MOD_ID, "Clanker", clanker::BUNDLED_MANIFEST_TOML), manifest(MOD_ID, "Theorycrafter", crate::mods::theorycrafter::BUNDLED_MANIFEST_TOML),
        manifest("kill-counter", "Kill Counter", counter), manifest("late", "Late Mod", late),
    ];
    // The keys of prompts come from Clanker's side.
    let declare = |all| clanker::extensions::extensions().declare(all);
    assert_eq!(declare(manifests.clone()), []);
    let (commands, wrong) = hotkeys::commands(&manifests);
    assert!(wrong.is_empty(), "{wrong:?}");
    let store = Arc::new(std::sync::RwLock::new(Store::memory()));
    mod_keys::install(&store, commands).unwrap();
    let mut overlay = crate::presentation::window::configured_overlay(Box::new(d2r_ui::assets::GameReader::new().unwrap()), store.clone()).unwrap();
    overlay.options.set_host(crate::ui::support::CLIENT);
    let (commands, slots) = overlay.options.mod_keys();
    let works: Vec<_> = commands.iter().zip(&slots).map(|(c, pair)| (c.title.as_str(), pair[0].works())).collect();
    assert_eq!(works, [
        ("Open Clanker", true), ("Hold to Talk", true), ("Open the Editor", true), ("Edit Hovered Item", true), ("Reset the Count", true),
        ("How is my hunt going?", true),
        ("Roll the Dice", false), ("Large Map", false),
    ]);
    overlay.open(Screen::Options);
    let panel = overlay.options.panel;
    overlay.options.tab = (0..10).find(|t| d2r_ui::options::page_in(&overlay.assets, panel, *t) == Page::KeyBindings).unwrap();
    let (w, h) = (1920u32, 1080u32);
    for name in ["controls", "controls-tip"] {
        // The cursor rests on the contested key for its tooltip.
        let cursor = if name == "controls" { [960.0, 500.0] } else { [860.0, 735.0] };
        let mut list = None;
        for i in 0..60 {
            let wheel = if i > 0 && i < 30 { -20 } else { 0 };
            list = Some(overlay.frame(&Input { cursor, wheel, dt: 0.05, ..Default::default() }, w, h).list);
        }
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        d2r_ui::draw::raster(&list.unwrap(), overlay.glyphs(), &mut rgba, w, h);
        std::fs::write(dir.join(format!("{name}.rgba")), &rgba).unwrap();
    }
    declare(Vec::new());
    mod_keys::install(&store, Vec::new()).unwrap();
}

/// What the window gets from the server for a saved item.
fn drawn(data: &Data, saved: &SavedItem, id: u32) -> crate::presentation::ItemView {
    use crate::presentation::{HoverAffixes, HoverField, HoverQuality, HoverSockets, HoverStat, HoverStatLists, ItemHover, ItemView};
    let words = describe::item_text(data, saved);
    let ext = saved.item.ext.as_ref().unwrap();
    let quality = match words.quality {
        "rare" => HoverQuality::Rare,
        "crafted" => HoverQuality::Crafted,
        "magic" => HoverQuality::Magic,
        other => panic!("{other}"),
    };
    let ids = affixes::stored(&ext.quality).unwrap().map(|i| i.unwrap_or(0) as u16);
    let base = describe::values(&ext.lists[0]).into_iter().map(|s| HoverStat { id: s.id, param: s.param, value: s.value }).collect();
    let filled = saved.socketed.len() as u8;
    ItemView {
        id, label: words.name, size: [1, 1], art: None, classic_art: None, usable: false,
        location: d2r_ui::inventory::Location::Bag { column: saved.item.x as u8, row: saved.item.y as u8 },
        hover: ItemHover {
            base_code: Some(saved.item.code_str()), base_name: Some(words.base), quality: Some(quality), item_level: Some(ext.ilvl as u8), ethereal: Some(false),
            sockets: ext.sockets.map_or(HoverField::Absent, |n| HoverField::Value(HoverSockets { total: n as u8, filled })),
            affixes: Some(HoverAffixes { prefixes: [ids[0], ids[2], ids[4]], suffixes: [ids[1], ids[3], ids[5]] }),
            stats: HoverField::Value(HoverStatLists { base, complete: true, ..Default::default() }), ..Default::default()
        },
    }
}

/// A frame of the window with everything in the bag of a save. The ids follow the order of `ids`.
fn frame(data: &Data, c: &Character, ids: &[u32]) -> Snapshot {
    use crate::presentation::InventoryView;
    let bag = c.items.player.iter().zip(ids).filter(|(i, _)| i.item.page == PAGE_INVENTORY).map(|(i, id)| drawn(data, i, *id)).collect();
    let mut s = Snapshot { inventory: Some(Arc::new(InventoryView { size: [10, 4], items: bag })), ..Default::default() };
    s.hud.character_name = "Mira".into();
    s
}

/// From the choice in the window over the frames of the game to the save: a change reaches the chosen item or nothing.
#[test]
#[ignore = "needs the installed game and saves"]
fn installed_waiting_changes_reach_their_item_or_nothing() {
    use crate::mods::theorycrafter::hub::Hub;
    let now = std::time::Instant::now();
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        let bytes = emptied(&data, &c);
        let bag = |x| Place::At { page: PAGE_INVENTORY, x, y: 0 };
        let ring = |prefix: &str, place| Edit::Create { spec: json!({ "code": "rin", "ilvl": 60, "rare": { "prefixes": [prefix] } }), place };
        // Charges and durability that playing uses up.
        let sword = Edit::Create { spec: json!({ "code": "ssd", "ilvl": 60, "rare": {}, "stats": [{ "stat": 204, "param": (40 << 6) | 3, "value": (20 << 8) | 20 }] }), place: bag(2) };
        let start = applied(&data, &bytes, &[ring("Crimson", bag(0)), ring("Azure", bag(1)), sword]);
        let ids = [7, 8, 9];
        let with = |work: &dyn Fn(&mut Vec<SavedItem>)| {
            let mut c = start.clone();
            work(&mut c.items.player);
            read(&edits::write(&c, &data).unwrap()).1
        };
        let edit = |kind, target| match kind {
            0 => Edit::Modify { target, spec: json!({ "ilvl": 5 }) },
            1 => Edit::Delete { target },
            _ => Edit::Copy { target, place: bag(9) },
        };
        // What the waiting edits make of the save `last`.
        let meet = |hub: &Hub, hero: &Hosted, last: &Character| {
            hub.set_hosted(None);
            hub.saved(hero.game, hero.save.as_ref().unwrap());
            let (waiting, _) = hub.edits_for(hero);
            let wanted: Vec<_> = waiting.into_iter().map(|q| q.edit).collect();
            let before = edits::write(last, &data).unwrap();
            let (bytes, o) = edits::apply(&data, &before, &wanted, &Shelf::default()).unwrap();
            (o[0].clone(), read(&bytes).1.items.player)
        };
        let hero = Hosted { game: 1, character: "Mira".into(), edition: data.edition, save: Some("start".into()), ..Hosted::default() };
        // The chosen item is number `n` of `first`. The hero sees the frames, leaves, and the changes meet the save `last`.
        let chosen = |first: Snapshot, n: usize, kind: usize, frames: &[(&Character, [u32; 3])], last: &Character| {
            let hub = Hub::new();
            hub.set_hosted(Some(hero.clone()));
            let game = hub.game();
            game.publish(&first, now);
            let target = view::item(&game.snapshot().unwrap(), ids[n]).unwrap().target();
            game.queue(edit(kind, target)).unwrap();
            for (c, ids) in frames {
                game.publish(&frame(&data, c, ids), now);
            }
            meet(&hub, &hero, last)
        };
        let play = |first: &Character, n, kind, frames: &[_], last: &Character| chosen(frame(&data, first, &ids), n, kind, frames, last);
        // At first the chosen item keeps its affixes and stats to itself.
        let vague = || {
            let mut s = frame(&data, &start, &ids);
            let bag = s.inventory.as_ref().unwrap();
            let mut items = bag.items.clone();
            for hover in items.iter_mut().map(|i| &mut i.hover) {
                (hover.identified, hover.affixes, hover.stats) = (Some(false), None, crate::presentation::HoverField::Unknown);
            }
            s.inventory = Some(Arc::new(crate::presentation::InventoryView { size: bag.size, items }));
            s
        };
        // What became of the items of `before` when the one at `x` was meant.
        let reached = |what: &str, kind: usize, before: &Character, x: u32, (o, after): (edits::Outcome, Vec<SavedItem>)| {
            assert!(o.ok, "{name}, {what}: {}", o.text);
            let mut wanted = before.items.player.clone();
            let n = wanted.iter().position(|i| i.item.x == x).unwrap();
            match kind {
                0 => wanted[n].item.ext.as_mut().unwrap().ilvl = 5,
                1 => drop(wanted.remove(n)),
                _ => {
                    let copy = after.iter().find(|i| i.item.x == 9).unwrap();
                    let (a, b) = (copy.item.ext.as_ref().unwrap(), wanted[n].item.ext.as_ref().unwrap());
                    assert!(a.quality == b.quality && a.lists == b.lists, "{name}, {what}");
                    wanted.push(copy.clone());
                }
            }
            assert!(wanted.len() == after.len() && wanted.iter().all(|i| after.contains(i)), "{name}, {what}: something else changed");
        };
        let moved = with(&|items| items[0].item.x = 5);
        let used = with(&|items| {
            let ext = items[2].item.ext.as_mut().unwrap();
            ext.cur_dur = ext.cur_dur.map(|d| d - 1);
            ext.lists[0].iter_mut().find(|s| s.id == 204).unwrap().value = (20 << 8) | 7;
        });
        let twins = with(&|items| {
            let x = items[1].item.x;
            items[1] = items[0].clone();
            items[1].item.x = x;
        });
        let crossed = with(&|items| {
            items[1] = items[0].clone();
            (items[0].item.x, items[1].item.x) = (1, 0);
        });
        let swapped = with(&|items| {
            items[1] = items[0].clone();
            (items[0].item.x, items[1].item.x) = (5, 0);
        });
        // Two swords, the first with all its charges.
        let charged = with(&|items| {
            let sword = items[2].clone();
            for (x, item) in items.iter_mut().take(2).enumerate() {
                *item = sword.clone();
                item.item.x = x as u32;
            }
            items.truncate(2);
            items[1].item.ext.as_mut().unwrap().lists[0].iter_mut().find(|s| s.id == 204).unwrap().value = (20 << 8) | 7;
        });
        let traded = {
            let mut c = charged.clone();
            (c.items.player[0].item.x, c.items.player[1].item.x) = (1, 0);
            read(&edits::write(&c, &data).unwrap()).1
        };
        // The id 7 means the other ring now, at the place of the chosen one or elsewhere.
        let other = with(&|items| {
            items.remove(0);
            items[0].item.x = 0;
        });
        for kind in 0..3 {
            reached("moved", kind, &moved, 5, play(&start, 0, kind, &[(&moved, ids)], &moved));
            reached("used", kind, &used, 2, play(&start, 2, kind, &[(&used, ids)], &used));
            reached("twins changed places", kind, &crossed, 1, play(&twins, 0, kind, &[(&crossed, ids)], &crossed));
            for frames in [&[(&other, [7, 9, 0])][..], &[(&other, [7, 9, 0]), (&start, ids)]] {
                let (o, after) = play(&start, 0, kind, frames, &other);
                assert!(!o.ok && o.text.contains("the chosen item changed"), "{name}: {}", o.text);
                assert!(after == other.items.player, "{name}: a refused change changes nothing");
            }
            // It is identified, and then its id means the other ring, or only the save has that one.
            reached("identified", kind, &moved, 5, chosen(vague(), 0, kind, &[(&start, ids), (&moved, ids)], &moved));
            for (frames, reason) in [(&[(&start, ids), (&other, [7, 9, 0])][..], "the chosen item changed"), (&[(&start, ids)], "its affixes differs")] {
                let (o, after) = chosen(vague(), 0, kind, frames, &other);
                assert!(!o.ok && o.text.contains(reason), "{name}: {}", o.text);
                assert!(after == other.items.player, "{name}: a refused change changes nothing");
            }
            // The save could not be edited, and the hero plays on with other ids. The chosen ring moves, and its twin
            // comes to the old place.
            let hub = Hub::new();
            hub.set_hosted(Some(hero.clone()));
            hub.game().publish(&frame(&data, &twins, &ids), now);
            let target = view::item(&hub.game().snapshot().unwrap(), 7).unwrap().target();
            hub.game().queue(edit(kind, target)).unwrap();
            hub.set_hosted(None);
            hub.saved(1, "first");
            let next = Hosted { game: 2, save: Some("first".into()), ..hero.clone() };
            hub.set_hosted(Some(next.clone()));
            for shown in [&twins, &swapped] {
                hub.game().publish(&frame(&data, shown, &[21, 22, 23]), now);
            }
            reached("played on", kind, &swapped, 5, meet(&hub, &next, &swapped));

            // Two swords that differ only in their charges change places. In a save from before that, the other one is
            // where the chosen one was seen last.
            let after_game = |hub: &Hub, game: u64, save: &str, written: Option<&str>| {
                hub.set_hosted(Some(Hosted { game, save: Some(save.into()), ..hero.clone() }));
                let ids = [10 * game as u32, 10 * game as u32 + 1, 0];
                let (first, then) = if game == 1 { (&charged, &traded) } else { (&traded, &charged) };
                hub.game().publish(&frame(&data, first, &ids), now);
                if game == 1 {
                    let target = view::item(&hub.game().snapshot().unwrap(), ids[0]).unwrap().target();
                    hub.game().queue(edit(kind, target)).unwrap();
                }
                hub.game().publish(&frame(&data, then, &ids), now);
                hub.set_hosted(None);
                if let Some(written) = written {
                    hub.saved(game, written);
                }
            };
            let saved_as = |save: &str| Hosted { game: 9, save: Some(save.into()), ..hero.clone() };
            let waits = |hub: &Hub, save: &str| {
                let (own, held) = hub.edits_for(&saved_as(save));
                (own.len(), held)
            };
            let hub = Hub::new();
            after_game(&hub, 1, "before", None);
            assert_eq!(waits(&hub, "before"), (0, 1), "{name}: the final save was lost");
            hub.set_hosted(Some(saved_as("before")));
            assert_eq!(hub.game().held().unwrap().len(), 1, "{name}: the player decides");
            let hub = Hub::new();
            after_game(&hub, 1, "before", Some("after"));
            assert_eq!((waits(&hub, "before"), waits(&hub, "after")), ((0, 1), (1, 0)), "{name}");
            let wanted: Vec<_> = hub.edits_for(&saved_as("after")).0.into_iter().map(|q| q.edit).collect();
            let (bytes, o) = edits::apply(&data, &edits::write(&traded, &data).unwrap(), &wanted, &Shelf::default()).unwrap();
            reached("charged", kind, &traded, 1, (o[0].clone(), read(&bytes).1.items.player));
            // The edit could not be written, and the final save of the next game is lost as well.
            let hub = Hub::new();
            after_game(&hub, 1, "before", Some("between"));
            after_game(&hub, 2, "between", None);
            assert_eq!(waits(&hub, "between"), (0, 1), "{name}: an edit that went on is no better");
        }
        // The stash is closed while the hero plays on.
        let stored = with(&|items| items[0].item.page = PAGE_STASH);
        let mut target = seen(&data, &stored.items.player[0], Place::At { page: PAGE_STASH, x: 0, y: 0 }).target();
        target.id = Some(7);
        let hub = Hub::new();
        hub.set_hosted(Some(Hosted { game: 1, character: "Mira".into(), edition: data.edition, ..Hosted::default() }));
        hub.game().queue(Edit::Delete { target: target.clone() }).unwrap();
        hub.game().publish(&frame(&data, &stored, &ids), now);
        assert_eq!(hub.queued()[0].edit, Edit::Delete { target });
        let after = applied(&data, &edits::write(&stored, &data).unwrap(), &[hub.queued().remove(0).edit]);
        assert!(after.items.player == stored.items.player[1..], "{name}");
    }
}

/// A report and its file tell of the game in which they were asked for, or there is none.
#[test]
#[ignore = "needs the installed game"]
fn installed_damage_reports_stay_in_their_game() {
    use crate::mods::theorycrafter::damage::{Hit, Message, UNIT_MONSTER, UNIT_PLAYER};
    use crate::mods::theorycrafter::hub::Hub;
    let hub = Hub::new();
    let host = |game| hub.set_hosted(Some(Hosted { game, character: "Mira".into(), edition: 3, ..Hosted::default() }));
    let hit = |damage: i32| {
        let parts = [damage * 256, 0, 0, 0, 0, 0];
        let hit = Hit { attacker: 1, attacker_kind: UNIT_PLAYER, victim: 2, victim_kind: UNIT_MONSTER, victim_class: 0, parts, total: damage * 256, flags: 0 };
        hub.damage(Message::Hit(hit), std::time::Instant::now());
    };
    let logs = || {
        let dir = crate::mods::theorycrafter::settings::directory().unwrap().join("logs");
        std::fs::read_dir(dir).map_or(0, |files| files.count())
    };
    let told = || crate::mods::clanker::chat::chat().lines().iter().filter(|l| l.text.starts_with("Damage log:")).count();
    let total = |v: &Value| v["session"]["damage"].as_f64().unwrap();
    host(1);
    hit(11);
    let old = hub.game();
    host(2);
    hit(222);
    let (files, notices) = (logs(), told());
    for arguments in [json!({}), json!({ "export": true }), json!({ "export": true, "reset": true }), json!({ "reset": true })] {
        assert_eq!(tools::call(&old, "damage_report", &arguments).unwrap_err(), "the game this was asked for has ended", "{arguments}");
    }
    assert!(tools::export_log(&old).is_err() && tools::call(&old, "time_to_kill", &json!({ "monster": "Baal" })).is_err());
    assert_eq!((logs(), told()), (files, notices));
    let new = hub.game();
    let ask = |arguments: Value| tools::call(&new, "damage_report", &arguments).unwrap();
    assert_eq!(total(&ask(json!({}))), 222.0, "the old calls took nothing away");
    let report = ask(json!({ "export": true, "reset": true }));
    assert_eq!(total(&report), 222.0);
    let file = report["file"].as_str().unwrap();
    assert!(std::fs::read_to_string(file).unwrap().contains(",222.00,"));
    std::fs::remove_file(file).unwrap();
    assert_eq!(total(&ask(json!({}))), 0.0);
    hit(5);
    assert_eq!(total(&ask(json!({ "reset": true }))), 5.0);
    assert_eq!(total(&ask(json!({}))), 0.0);
}

/// Stats that affixes share with each other and with a recipe, from the window's item to the save and back.
#[test]
#[ignore = "needs the installed game and saves"]
fn installed_shared_rolls_change_by_the_difference() {
    use crate::mods::theorycrafter::hub::Hub;
    use d2_items::item_codec::Stat;
    for (name, bytes) in saves() {
        let (data, c) = read(&bytes);
        if !expansion(&data, &c) {
            continue;
        }
        let bytes = emptied(&data, &c);
        let strength = data.stat_id("strength").unwrap();
        // Two suffixes of strength alone, each with several rolls.
        let base = data.base("Breast Plate").unwrap();
        let mut b = Builder { data: &data, rng: Rng::seeded(1), class: None, roll: Roll::Max, warnings: Vec::new() };
        let giants: Vec<_> = affixes::table(&data, 1).iter().filter(|a| a.spawnable && data.fits(&base.code, &a.include, &a.exclude)).filter_map(|a| {
            let (gain, _) = b.affix_gain(base, 77, 1, &affixes::Chosen { id: a.id, values: Vec::new() }).ok()?;
            let &[Some([min, max])] = b.ranges(base, 77, a).as_slice() else { return None };
            (gain.len() == 1 && gain[0].id == strength && max - min >= 2).then_some((a.id, min, max))
        }).take(2).collect();
        let &[(weak, low, _), (strong, high, _)] = giants.as_slice() else { panic!("{name}: {giants:?}") };
        let hit = data.stat_id("item_skillonhit").unwrap();
        let procs = json!([{ "stat": hit, "param": (40 << 6) | 3, "value": 5 }, { "stat": hit, "param": (40 << 6) | 7, "value": 10 }]);
        let at = |id, v: i64| json!({ "id": id, "values": [v] });
        let cases = [
            // The recipe gives strength too.
            ("crafted", json!({ "suffixes": [at(weak, low + 1)] }), 1, 4),
            // Empty slots lie between the affixes, and neither roll is the least or the best.
            ("rare", json!({ "suffixes": [null, at(weak, low + 1), at(strong, high + 1)] }), 5, 0),
        ];
        for (quality, rolled, slot, recipe) in cases {
            let spec = json!({ "code": base.code, "ilvl": 77, quality: rolled, "stats": procs, "socketed": ["El Rune"], "sockets": 2 });
            let mut made = applied(&data, &bytes, &[Edit::Create { spec, place: Place::At { page: PAGE_INVENTORY, x: 0, y: 0 } }]);
            let lists = &mut made.items.player[0].item.ext.as_mut().unwrap().lists;
            lists[0].iter_mut().find(|s| s.id == strength).unwrap().value += recipe;
            let bytes = edits::write(&made, &data).unwrap();
            let before = read(&bytes).1.items.player.remove(0);

            let hub = Hub::new();
            let hero = Hosted { game: 1, character: "Mira".into(), edition: data.edition, save: Some("start".into()), ..Hosted::default() };
            hub.set_hosted(Some(hero.clone()));
            hub.game().publish(&frame(&data, &made, &[7]), std::time::Instant::now());
            let shown = view::item(&hub.game().snapshot().unwrap(), 7).unwrap();
            let mut draft = Draft::of(&shown);
            let solved = draft.slots(&data).unwrap();
            assert!(solved.estimated[slot], "{name} {quality}: the split is a guess, and the editor says so");
            let mut new = solved.slots[slot].clone().unwrap();
            let [_, top] = b.ranges(base, 77, affixes::affix(&data, slot, new.id).unwrap())[0].unwrap();
            let old = new.values[0].unwrap();
            let step = if old < top { 1 } else { -1 };
            new.values[0] = Some(old + step);
            draft.set_affix(&data, slot, Some(new)).unwrap();
            tools::queued(&hub.game(), draft.edit(Place::Auto).unwrap()).unwrap();
            hub.saved(1, "start");
            let wanted: Vec<_> = hub.edits_for(&hero).0.into_iter().map(|q| q.edit).collect();
            let after = applied(&data, &bytes, &wanted).items.player.remove(0);

            let mut expected = before.clone();
            expected.item.ext.as_mut().unwrap().lists[0].iter_mut().filter(|s| s.id == strength).for_each(|s: &mut Stat| s.value += step);
            assert_eq!(after, expected, "{name} {quality}: only the sum changes, by the difference");
            assert_eq!((after.socketed.len(), after.item.ext.as_ref().unwrap().sockets), (1, Some(2)), "{name} {quality}");
        }
    }
}
