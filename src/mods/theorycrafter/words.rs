//! The names of the running game for speech recognition.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use super::data::Data;
use super::hub::Hub;
use super::view;
use crate::mods::clanker::extensions::Words;
use crate::mods::clanker::names::norm;
use crate::presentation::Snapshot;

/// Words that are no names but belong to the game.
const TERMS: [&str; 6] = ["Runeword", "Breakpoint", "Ethereal", "Waypoint", "Resistances", "Hellforge"];

/// The names asked for most, in the order the recognizer gets them.
const FAVOURITES: [&str; 18] = [
    "Harlequin Crest", "Stone of Jordan", "Arachnid Mesh", "Enigma", "Tal Rasha", "Infinity", "Call to Arms", "Mephisto", "Andariel", "Spirit",
    "War Traveler", "Mara's Kaleidoscope", "Chance Guards", "Griffon's Eye", "Herald of Zakarum", "Annihilus", "Hellfire Torch", "Arcane Sanctuary",
];

/// What players say to the editor's tools. The recognizer hears such words better when it has read them before.
const ORDERS: &str = "Spawn monsters, create items.";

/// The words for the next recording.
pub fn words(hub: &Hub) -> Option<Words> {
    static MADE: Mutex<Option<HashMap<u8, Arc<Vec<String>>>>> = Mutex::new(None);
    let data = hub.data().ok()?;
    let mut made = MADE.lock().unwrap_or_else(|e| e.into_inner());
    let names = made.get_or_insert_default().entry(data.edition).or_insert_with(|| Arc::new(all(&data))).clone();
    Some(Words { names, likely: likely(&data, hub.game().snapshot().ok().as_deref()), orders: ORDERS.into() })
}

/// Every installed name.
pub fn all(data: &Data) -> Vec<String> {
    let items = data.uniques.iter().chain(&data.set_items).filter(|u| u.enabled).map(|u| &u.name);
    let names = items
        .chain(data.runewords.iter().map(|r| &r.name))
        .chain(data.sets.iter().map(|s| &s.name))
        .chain(data.skills.values().map(|s| &s.name))
        .chain(data.monsters.iter().filter(|m| m.enabled).map(|m| &m.name))
        .chain(data.levels.iter().map(|l| &l.name))
        .chain(data.classes.iter().map(|c| &c.name))
        .chain(data.bases.values().filter(|b| b.spawnable || b.quest).map(|b| &b.name));
    TERMS.into_iter().map(String::from).chain(names.cloned()).collect()
}

/// The names likely to be said now, the likeliest first: favourites, the hero's items, monsters around, the class's
/// skills, then runewords, uniques and sets.
pub fn likely(data: &Data, snapshot: Option<&Snapshot>) -> Vec<String> {
    let installed: HashSet<String> = data
        .uniques
        .iter()
        .chain(&data.set_items)
        .map(|u| &u.name)
        .chain(data.runewords.iter().map(|r| &r.name))
        .chain(data.monsters.iter().map(|m| &m.name))
        .chain(data.levels.iter().map(|l| &l.name))
        .map(|n| norm(n))
        .collect();
    let mut names: Vec<String> = FAVOURITES.iter().filter(|f| installed.contains(&norm(f)) || **f == "Tal Rasha").map(|f| f.to_string()).collect();
    if let Some(s) = snapshot {
        names.extend(view::items(s).into_iter().filter(|i| i.identified && i.quality != "normal").map(|i| i.name).take(12));
        names.extend(view::monsters(s)["monsters"].as_array().into_iter().flatten().filter_map(|m| m["name"].as_str().map(str::to_string)).take(8));
        names.extend(data.skills.values().filter(|k| s.hud.class.is_some() && k.class == s.hud.class).map(|k| k.name.clone()));
    }
    names.extend(data.runewords.iter().map(|r| r.name.clone()));
    names.extend(data.uniques.iter().filter(|u| u.enabled).map(|u| u.name.clone()));
    names.extend(data.sets.iter().map(|s| s.name.clone()));
    let mut seen = HashSet::new();
    names.retain(|n| !n.trim().is_empty() && !n.chars().any(char::is_control) && seen.insert(norm(n)));
    names
}
