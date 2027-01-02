//! Queued changes to a local character and their application to its save.
//!
//! The game server owns a running character, so an edit is applied to the save between two games: the client takes
//! the queue when it opens the character, changes the save image and hosts the result.

use d2_items::item_codec::*;
use d2_save::character::{self, Character, SavedItem};
use d2_save::layout::char_stats::CharStat;
use d2r_ui::item_stat_lines::StatValue;
use serde_json::Value;

use super::build::{Builder, Roll, flag, int, text};
use super::data::{Data, LEGACY};
use super::{affixes, describe, view};
use crate::mods::clanker::names::norm;

pub const PAGE_INVENTORY: u32 = 1;
pub const PAGE_CUBE: u32 = 4;
pub const PAGE_STASH: u32 = 5;

/// Where an item is or goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The first free spot of the inventory, then of the stash.
    Auto,
    /// The first free spot of one page.
    Page(u32),
    At { page: u32, x: u32, y: u32 },
    /// A body location, 1 to 12.
    Worn(u32),
    Belt(u32),
    /// A body location of the mercenary. Items there can be changed, copied and deleted.
    Mercenary(u32),
}

const SLOTS: [(&str, u32); 12] = [
    ("head", 1), ("amulet", 2), ("armor", 3), ("weapon", 4), ("shield", 5), ("ring1", 6), ("ring2", 7), ("belt", 8),
    ("boots", 9), ("gloves", 10), ("swap weapon", 11), ("swap shield", 12),
];

impl Place {
    /// `"auto"`, `"inventory"`, `"stash"`, `"cube"`, `"inventory 3,2"`, `"belt 4"`, a worn slot such as `"head"`
    /// or the mercenary's, such as `"mercenary head"`.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim().to_ascii_lowercase();
        if let Some(slot) = text.strip_prefix("mercenary ") {
            return match Self::parse(slot)? {
                Self::Worn(loc) => Ok(Self::Mercenary(loc)),
                _ => Err(format!("unknown place '{text}'")),
            };
        }
        let digits: Vec<u32> = text.split(|c: char| !c.is_ascii_digit()).filter_map(|p| p.parse().ok()).collect();
        let word: String = text.split(|c: char| c.is_ascii_digit() || c == ',' || c == '(').next().unwrap_or("").trim().into();
        let page = match word.as_str() {
            "" | "auto" => return Ok(Self::Auto),
            "inventory" | "bag" => Some(PAGE_INVENTORY),
            "stash" => Some(PAGE_STASH),
            "cube" => Some(PAGE_CUBE),
            _ => None,
        };
        match (page, digits.as_slice()) {
            (Some(page), []) => return Ok(Self::Page(page)),
            (Some(page), [x, y]) => return Ok(Self::At { page, x: *x, y: *y }),
            (None, [slot]) if word == "belt" => return Ok(Self::Belt(*slot)),
            _ => {}
        }
        let wanted = match norm(&text).as_str() {
            "helm" | "helmet" => "head".into(),
            "neck" => "amulet".into(),
            "torso" | "body" | "chest" => "armor".into(),
            "righthand" | "mainhand" => "weapon".into(),
            "lefthand" | "offhand" => "shield".into(),
            "ring" | "rightring" => "ring1".into(),
            "leftring" => "ring2".into(),
            "feet" => "boots".into(),
            "hands" | "glove" => "gloves".into(),
            other => other.to_string(),
        };
        SLOTS
            .iter()
            .find(|(n, _)| norm(n) == wanted)
            .map(|(_, loc)| Self::Worn(*loc))
            .ok_or_else(|| format!("unknown place '{text}', use auto, inventory, stash, cube, 'inventory x,y' or a worn slot such as head"))
    }

    pub fn of(item: &Item) -> Option<Self> {
        match item.mode {
            MODE_EQUIP => Some(Self::Worn(item.body_loc)),
            MODE_BELT => Some(Self::Belt(item.x)),
            MODE_STORED => Some(Self::At { page: item.page, x: item.x, y: item.y }),
            _ => None,
        }
    }

    pub fn describe(self) -> String {
        let page = |p| match p {
            PAGE_STASH => "stash",
            PAGE_CUBE => "cube",
            _ => "inventory",
        };
        match self {
            Self::Auto => "auto".into(),
            Self::Page(p) => page(p).into(),
            Self::At { page: p, x, y } => format!("{} {x},{y}", page(p)),
            Self::Worn(loc) => SLOTS.iter().find(|s| s.1 == loc).map_or_else(|| format!("slot {loc}"), |s| s.0.into()),
            Self::Belt(slot) => format!("belt {slot}"),
            Self::Mercenary(loc) => format!("mercenary {}", Self::Worn(loc).describe()),
        }
    }
}

/// What the client knows about a chosen item, to tell it from another one of its type. `None` is unknown.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Seen {
    pub quality: Option<&'static str>,
    pub level: Option<u8>,
    pub ethereal: Option<bool>,
    pub sockets: Option<u8>,
    pub affixes: Option<[Option<u32>; 6]>,
    /// Own stats and those of a runeword, as [`Self::comparable`] leaves them.
    pub stats: Option<Vec<StatValue>>,
}

impl Seen {
    /// Stats in a fixed order, without values that playing changes: charges, quantity and durability.
    pub fn comparable(stats: impl Iterator<Item = StatValue>) -> Vec<StatValue> {
        const CHARGED_SKILL: u16 = 204;
        let mut out: Vec<_> = stats
            .filter(|s| !(70..=73).contains(&s.id))
            .map(|s| if s.id == CHARGED_SKILL { StatValue { value: 0, ..s } } else { s })
            .collect();
        out.sort_by_key(|s| (s.id, s.param, s.value));
        out
    }

    /// Whether a later look at the same item agrees in everything that both looks told.
    pub fn fits(&self, now: &Self) -> bool {
        fn agree<T: PartialEq>(a: &Option<T>, b: &Option<T>) -> bool {
            a.is_none() || b.is_none() || a == b
        }
        agree(&self.quality, &now.quality) && agree(&self.level, &now.level) && agree(&self.ethereal, &now.ethereal)
            && agree(&self.sockets, &now.sockets) && agree(&self.affixes, &now.affixes) && agree(&self.stats, &now.stats)
    }

    /// Keeps what a later look at the same item tells for the first time, such as the affixes once it is identified.
    /// From then on it counts like what was known when the item was chosen.
    fn learn(&mut self, now: &Self) {
        fn add<T: Clone>(known: &mut Option<T>, now: &Option<T>) {
            if known.is_none() {
                known.clone_from(now);
            }
        }
        add(&mut self.quality, &now.quality);
        add(&mut self.level, &now.level);
        add(&mut self.ethereal, &now.ethereal);
        add(&mut self.sockets, &now.sockets);
        add(&mut self.affixes, &now.affixes);
        add(&mut self.stats, &now.stats);
    }

    /// The first thing in which a saved item differs.
    fn differs(&self, item: &SavedItem) -> Option<&'static str> {
        let ext = item.item.ext.as_ref()?;
        let other = |seen: Option<bool>| seen == Some(false);
        if other(self.quality.map(|q| q == describe::quality_name(&ext.quality))) {
            return Some("quality");
        }
        if other(self.level.map(|l| u32::from(l) == ext.ilvl)) {
            return Some("item level");
        }
        if other(self.ethereal.map(|e| e == (item.item.flags & F_ETHEREAL != 0))) {
            return Some("ethereal state");
        }
        // The game shows fewer sockets than the save has when the item level allows no more.
        let sockets = ext.sockets.unwrap_or(0);
        if other(self.sockets.map(|s| (s > 0) == (sockets > 0) && u32::from(s) <= sockets)) {
            return Some("number of sockets");
        }
        if other(self.affixes.map(|a| affixes::stored(&ext.quality) == Some(a))) {
            return Some("affixes");
        }
        let own = ext.lists.first().into_iter().chain(ext.runeword.and(ext.lists.last()).filter(|_| ext.lists.len() > 1));
        if other(self.stats.as_ref().map(|s| *s == Self::comparable(own.flat_map(|l| describe::values(l))))) {
            return Some("stats");
        }
        None
    }
}

/// An existing item: where it was seen last, and everything that was seen of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub place: Place,
    pub code: String,
    /// The server's id in the running game, as long as it means this item. In a new game it is `None` until the item
    /// shows at its place.
    pub id: Option<u32>,
    pub seen: Seen,
    /// Another item lies at its place or has its id, or it has become another item itself.
    pub lost: bool,
}

impl Target {
    /// An item of which only place and type are known.
    #[cfg(test)]
    pub fn at(place: Place, code: &str) -> Self {
        Self { place, code: code.into(), id: None, seen: Seen::default(), lost: false }
    }

    /// Whether `now` is the item that was chosen, wherever it is.
    pub fn is(&self, now: &view::Item) -> bool {
        self.id == Some(now.id) && self.code == now.code && self.seen.fits(&now.seen)
    }

    /// Keeps track of the item's place while the hero plays on, and of what shows about it. What is known never
    /// changes. An item that is not among `items` may be in a closed stash.
    pub fn follow(&mut self, items: &[view::Item]) {
        let Some(id) = self.id else { return self.find_again(items) };
        match items.iter().find(|i| i.id == id) {
            Some(now) if self.is(now) => {
                (self.place, self.lost) = (now.place, false);
                self.seen.learn(&now.seen);
            }
            // The id says nothing about the chosen item any more, whatever has it later.
            Some(_) => (self.id, self.lost) = (None, true),
            None if items.iter().any(|i| i.place == self.place) => self.lost = true,
            None => {}
        }
    }

    /// The next game of the same save has it where it was, under another id.
    fn find_again(&mut self, items: &[view::Item]) {
        let Some(now) = items.iter().find(|i| i.place == self.place).filter(|_| !self.lost) else { return };
        self.id = Some(now.id);
        if self.is(now) {
            self.seen.learn(&now.seen);
        } else {
            (self.id, self.lost) = (None, true);
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Edit {
    Create { spec: Value, place: Place },
    Modify { target: Target, spec: Value },
    Delete { target: Target },
    Copy { target: Target, place: Place },
    Hero(Value),
    SaveBuild(String),
    LoadBuild(String),
}

impl Edit {
    pub fn target(&self) -> Option<&Target> {
        match self {
            Self::Modify { target, .. } | Self::Delete { target } | Self::Copy { target, .. } => Some(target),
            _ => None,
        }
    }

    pub fn target_mut(&mut self) -> Option<&mut Target> {
        match self {
            Self::Modify { target, .. } | Self::Delete { target } | Self::Copy { target, .. } => Some(target),
            _ => None,
        }
    }

    pub fn describe(&self, data: &Data) -> String {
        let base = |code: &str| data.bases.get(code).map_or(code.to_string(), |b| b.name.clone());
        match self {
            Self::Create { spec, place } => format!("Create {} ({})", spec_name(spec, data), place.describe()),
            Self::Modify { target, .. } => format!("Change {} ({})", base(&target.code), target.place.describe()),
            Self::Delete { target } => format!("Delete {} ({})", base(&target.code), target.place.describe()),
            Self::Copy { target, place } => format!("Copy {} ({} to {})", base(&target.code), target.place.describe(), place.describe()),
            Self::Hero(v) => {
                let keys: Vec<_> = v.as_object().into_iter().flatten().map(|(k, v)| match v {
                    Value::Object(o) => format!("{k} ({})", o.len()),
                    v => format!("{k} {v}"),
                }).collect();
                format!("Hero: {}", keys.join(", "))
            }
            Self::SaveBuild(name) => format!("Store build '{name}'"),
            Self::LoadBuild(name) => format!("Load build '{name}'"),
        }
    }
}

pub fn spec_name(spec: &Value, data: &Data) -> String {
    if let Some(row) = text(spec, "unique").and_then(|n| data.unique(n)).or_else(|| data.set_item(text(spec, "set")?)) {
        return row.name.clone();
    }
    ["unique", "set", "runeword"]
        .iter()
        .find_map(|k| text(spec, k).map(str::to_string))
        .or_else(|| text(spec, "code").or(spec.as_str()).map(|c| data.base(c).map_or(c.to_string(), |b| b.name.clone())))
        .unwrap_or_else(|| "item".into())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    pub ok: bool,
    pub text: String,
}

struct Grid {
    width: u32,
    height: u32,
    used: Vec<bool>,
}

impl Grid {
    fn of(items: &[SavedItem], data: &Data, expansion: bool, page: u32) -> Self {
        let (width, height) = page_size(data, expansion, page);
        let mut grid = Self { width, height, used: vec![false; (width * height) as usize] };
        for item in items.iter().map(|i| &i.item).filter(|i| i.mode == MODE_STORED && i.page == page) {
            let size = item_size(data, item);
            grid.cells(item.x, item.y, size).for_each(|c| grid.used[c] = true);
        }
        grid
    }

    fn cells(&self, x: u32, y: u32, [w, h]: [u32; 2]) -> impl Iterator<Item = usize> + use<> {
        let (width, height) = (self.width, self.height);
        (y..(y + h).min(height)).flat_map(move |y| (x..(x + w).min(width)).map(move |x| (y * width + x) as usize))
    }

    fn free(&self, x: u32, y: u32, size: [u32; 2]) -> bool {
        x + size[0] <= self.width && y + size[1] <= self.height && self.cells(x, y, size).all(|c| !self.used[c])
    }

    fn find(&self, size: [u32; 2]) -> Option<(u32, u32)> {
        (0..self.width).flat_map(|x| (0..self.height).map(move |y| (x, y))).find(|(x, y)| self.free(*x, *y, size))
    }
}

pub fn page_size(data: &Data, expansion: bool, page: u32) -> (u32, u32) {
    match page {
        PAGE_CUBE => (3, 4),
        PAGE_STASH if data.edition == LEGACY && expansion => (6, 8),
        PAGE_STASH if data.edition == LEGACY || data.edition == 1 => (6, 4),
        PAGE_STASH => (10, 10),
        _ => (10, 4),
    }
}

fn item_size(data: &Data, item: &Item) -> [u32; 2] {
    data.bases.get(&item.code_str()).map_or([1, 1], |b| b.size)
}

fn wearable(data: &Data, code: &str, loc: u32) -> bool {
    let wanted = match loc {
        1 => "head",
        2 => "neck",
        3 => "tors",
        4 | 11 => "rarm",
        5 | 12 => "larm",
        6 => "rrin",
        7 => "lrin",
        8 => "belt",
        9 => "feet",
        10 => "glov",
        _ => return false,
    };
    data.bases.get(code).is_some_and(|b| b.types.iter().filter_map(|t| data.types.get(t)).any(|t| t.body_locs.iter().any(|l| l == wanted)))
}

/// Items that changed their place, in order, and `None` for one that was deleted. No two items share a place.
type Moves = Vec<(Place, Option<Place>)>;

/// Finds a spot for `item` and puts it there. An item worn at the spot moves to the inventory or stash.
fn put(items: &mut Vec<SavedItem>, mut new: SavedItem, place: Place, data: &Data, expansion: bool, moves: &mut Moves) -> Result<Place, String> {
    if !expansion && let Some(name) = expansion_only(data, &new) {
        return Err(format!("{name} needs a character of the expansion"));
    }
    // The items of one save share the format number of its game version.
    let format = items.first().map_or(if expansion { 101 } else { 1 }, |i| i.item.format);
    new.item.format = format;
    new.socketed.iter_mut().for_each(|s| s.item.format = format);
    let size = item_size(data, &new.item);
    let code = new.item.code_str();
    let spot = |items: &[SavedItem], page: u32| Grid::of(items, data, expansion, page).find(size).map(|(x, y)| Place::At { page, x, y });
    let found = match place {
        Place::Auto => spot(items, PAGE_INVENTORY).or_else(|| spot(items, PAGE_STASH)).ok_or("the inventory and the stash are full")?,
        Place::Page(page) => spot(items, page).ok_or_else(|| format!("the {} has no room", place.describe()))?,
        Place::At { page, x, y } => {
            if !Grid::of(items, data, expansion, page).free(x, y, size) {
                return Err(format!("{} is not free", place.describe()));
            }
            place
        }
        Place::Worn(loc) => {
            if !wearable(data, &code, loc) {
                return Err(format!("this item is not worn on {}", place.describe()));
            }
            if let Some(i) = items.iter().position(|i| i.item.mode == MODE_EQUIP && i.item.body_loc == loc) {
                let old = items.remove(i);
                match put(items, old.clone(), Place::Auto, data, expansion, moves) {
                    Ok(now) => moves.push((place, Some(now))),
                    Err(e) => {
                        items.insert(i, old);
                        return Err(format!("no room for the item worn on {}: {e}", place.describe()));
                    }
                }
            }
            place
        }
        Place::Belt(_) => return Err("put belt items into the inventory".into()),
        Place::Mercenary(_) => return Err("give it to the mercenary in the game".into()),
    };
    let item = &mut new.item;
    (item.mode, item.body_loc, item.x, item.y, item.page) = match found {
        Place::Worn(loc) => (MODE_EQUIP, loc, 0, 0, 0),
        Place::At { page, x, y } => (MODE_STORED, 0, x, y, page),
        _ => unreachable!("resolved above"),
    };
    items.push(new);
    Ok(found)
}

/// The first part of an item that a game without the expansion does not have.
fn expansion_only(data: &Data, item: &SavedItem) -> Option<String> {
    let base = data.bases.get(&item.item.code_str())?;
    let quality = item.item.ext.as_ref().map(|e| &e.quality);
    let unique = match quality {
        Some(Quality::Unique(id)) => data.uniques.iter().find(|u| u.id == *id).filter(|u| u.expansion),
        _ => None,
    };
    unique.map(|u| u.name.clone())
        .or_else(|| base.expansion.then(|| base.name.clone()))
        .or_else(|| item.socketed.iter().find_map(|s| expansion_only(data, s)))
}

/// The gold a hero of `level` can store.
fn stash_gold(data: &Data, level: i64) -> i64 {
    let rule = match data.edition {
        LEGACY if level < 31 => (level / 10 + 1) * 50_000,
        LEGACY => (level / 2 + 1) * 50_000,
        _ => 2_500_000,
    };
    rule.min(data.hero_limit(STASH_GOLD))
}

/// The list of the save with the items of this place.
fn items_at(c: &mut Character, place: Place) -> Result<&mut Vec<SavedItem>, String> {
    match place {
        Place::Mercenary(_) => c.items.mercenary.as_mut().and_then(Option::as_mut).ok_or_else(|| "the mercenary has no items".into()),
        _ => Ok(&mut c.items.player),
    }
}

/// The index of the item at a place in the list of [`items_at`].
fn index_at(items: &[SavedItem], place: Place) -> Result<usize, String> {
    let within = match place {
        Place::Mercenary(loc) => Place::Worn(loc),
        place => place,
    };
    items.iter().position(|i| Place::of(&i.item) == Some(within)).ok_or_else(|| format!("the item at {} is gone", place.describe()))
}

/// Where the chosen item is in the save. Nothing that only resembles it is taken.
fn locate(c: &mut Character, target: &Target) -> Result<Place, String> {
    let place = target.place.describe();
    if target.lost {
        return Err(format!("the chosen item changed in the game, or another one is at {place} now"));
    }
    let items = items_at(c, target.place)?;
    let item = &items[index_at(items, target.place)?];
    let differs = if item.item.code_str() == target.code { target.seen.differs(item) } else { Some("type") };
    match differs {
        Some(what) => Err(format!("the item at {place} is not the chosen one, its {what} differs")),
        None => Ok(target.place),
    }
}

pub const STRENGTH: u16 = 0;
pub const ENERGY: u16 = 1;
pub const DEXTERITY: u16 = 2;
pub const VITALITY: u16 = 3;
const STAT_POINTS: u16 = 4;
const SKILL_POINTS: u16 = 5;
const LIFE: [u16; 2] = [6, 7];
const MANA: [u16; 2] = [8, 9];
const STAMINA: [u16; 2] = [10, 11];
const LEVEL: u16 = 12;
const EXPERIENCE: u16 = 13;
const GOLD: u16 = 14;
const STASH_GOLD: u16 = 15;
const STAT_END: u16 = 511;

pub fn hero_stat(c: &Character, id: u16) -> u64 {
    c.stats.stats.iter().find(|s| s.id == id).and_then(|s| s.value).unwrap_or(0)
}

fn set_hero_stat(c: &mut Character, id: u16, value: u64) {
    let stats = &mut c.stats.stats;
    if let Some(s) = stats.iter_mut().find(|s| s.id == id) {
        s.value = Some(value);
    } else {
        let at = stats.iter().position(|s| s.id == STAT_END || s.id > id).unwrap_or(stats.len());
        // Hero values have no parameter: the codec reads its zero bits as 0.
        stats.insert(at, CharStat { id, param: Some(0), value: Some(value) });
    }
}

/// The skills of a class in save order.
pub fn class_skills(data: &Data, class: u8) -> Vec<u32> {
    data.skills.values().filter(|s| s.class == Some(class)).map(|s| s.id).take(30).collect()
}

pub const HERO_FIELDS: [&str; 12] = [
    "level", "strength", "dexterity", "vitality", "energy", "stat_points", "skill_points", "gold", "stash_gold", "skills",
    "reset_skills", "reset_stats",
];

const ATTRIBUTES: [(u16, &str, usize); 4] = [(STRENGTH, "strength", 0), (DEXTERITY, "dexterity", 1), (VITALITY, "vitality", 2), (ENERGY, "energy", 3)];

/// Checks the values of a hero edit that do not depend on the character, so that a bad one never waits in the queue.
/// Without a level in the edit, gold is checked for the highest level only.
pub fn check_hero_values(v: &Value, data: &Data) -> Result<(), String> {
    let fields = v.as_object().ok_or("hero changes are an object")?;
    if let Some(unknown) = fields.keys().find(|k| !HERO_FIELDS.contains(&k.as_str())) {
        return Err(format!("unknown hero field '{unknown}', use {}", HERO_FIELDS.join(", ")));
    }
    if let Some(level) = int(v, "level").filter(|l| !(1..=99).contains(l)) {
        return Err(format!("the level is 1 to 99, not {level}"));
    }
    for (id, key, _) in ATTRIBUTES {
        let top = data.hero_limit(id);
        if int(v, key).is_some_and(|value| !(1..=top).contains(&value)) {
            return Err(format!("{key} is 1 to {top} in this save"));
        }
    }
    for (_, key, top) in purse(data, int(v, "level").unwrap_or(99)) {
        if int(v, key).is_some_and(|value| !(0..=top).contains(&value)) {
            return Err(format!("{key} is 0 to {top} here"));
        }
    }
    for (name, points) in v.get("skills").and_then(Value::as_object).into_iter().flatten() {
        skill_points(data, name, points)?;
    }
    Ok(())
}

/// Unspent points and gold with their largest values.
fn purse(data: &Data, level: i64) -> [(u16, &'static str, i64); 4] {
    [
        (STAT_POINTS, "stat_points", data.hero_limit(STAT_POINTS)),
        (SKILL_POINTS, "skill_points", data.hero_limit(SKILL_POINTS)),
        (GOLD, "gold", (level * 10_000).min(data.hero_limit(GOLD))),
        (STASH_GOLD, "stash_gold", stash_gold(data, level)),
    ]
}

fn skill_points(data: &Data, name: &str, points: &Value) -> Result<(u32, u8), String> {
    let id = data.skill_id(name).ok_or_else(|| format!("unknown skill '{name}'"))?;
    let max = data.skills[&id].max_level.max(1);
    let points = points.as_i64().filter(|p| (0..=max).contains(p)).ok_or_else(|| format!("{name} takes 0 to {max} points"))?;
    Ok((id, points as u8))
}

fn edit_hero(c: &mut Character, v: &Value, data: &Data) -> Result<(), String> {
    check_hero_values(v, data)?;
    let class_id = c.header.class;
    let class = data.classes.get(usize::from(class_id)).ok_or("unknown class")?;
    let max_level = data.experience.get(usize::from(class_id)).map_or(99, Vec::len).min(99) as i64;
    let old_level = hero_stat(c, LEVEL) as i64;
    let mut level = old_level;
    if let Some(wanted) = int(v, "level") {
        if !(1..=max_level).contains(&wanted) {
            return Err(format!("the level is 1 to {max_level}"));
        }
        level = wanted;
        set_hero_stat(c, LEVEL, level as u64);
        c.header.level = level as u8;
        set_hero_stat(c, EXPERIENCE, data.experience[usize::from(class_id)][level as usize - 1]);
        // A raised level brings its points, like levelling in the game.
        let gained = level - old_level;
        for (id, per_level, key) in [(STAT_POINTS, class.stats_per_level, "stat_points"), (SKILL_POINTS, class.skills_per_level, "skill_points")] {
            if gained > 0 && v.get(key).is_none() {
                let now = hero_stat(c, id);
                set_hero_stat(c, id, now + (gained * per_level) as u64);
            }
        }
    }
    let (old_vitality, old_energy) = (hero_stat(c, VITALITY) as i64, hero_stat(c, ENERGY) as i64);
    if flag(v, "reset_stats") == Some(true) {
        let mut freed = 0;
        for (id, _, base) in ATTRIBUTES {
            freed += (hero_stat(c, id) as i64 - class.stats[base]).max(0);
            set_hero_stat(c, id, class.stats[base] as u64);
        }
        let now = hero_stat(c, STAT_POINTS);
        set_hero_stat(c, STAT_POINTS, now + freed as u64);
    }
    for (id, key, _) in ATTRIBUTES {
        if let Some(value) = int(v, key) {
            set_hero_stat(c, id, value as u64);
        }
    }
    let vitality = hero_stat(c, VITALITY) as i64 - old_vitality;
    let energy = hero_stat(c, ENERGY) as i64 - old_energy;
    let levels = level - old_level;
    // The tables count growth in fourths, the save in 256ths.
    for (ids, per_level, per_point, points) in [
        (LIFE, class.life_per_level, class.life_per_vitality, vitality),
        (STAMINA, class.stamina_per_level, class.stamina_per_vitality, vitality),
        (MANA, class.mana_per_level, class.mana_per_energy, energy),
    ] {
        let delta = (levels * per_level + points * per_point) * 64;
        if delta != 0 {
            let max = (hero_stat(c, ids[1]) as i64 + delta).clamp(256, data.hero_limit(ids[0]).min(data.hero_limit(ids[1])));
            ids.into_iter().for_each(|id| set_hero_stat(c, id, max as u64));
        }
    }
    let skill_ids = class_skills(data, class_id);
    if flag(v, "reset_skills") == Some(true) {
        let freed: u64 = c.skills.iter().map(|s| u64::from(*s)).sum();
        c.skills.fill(0);
        let now = hero_stat(c, SKILL_POINTS);
        set_hero_stat(c, SKILL_POINTS, now + freed);
    }
    for (name, points) in v.get("skills").and_then(Value::as_object).into_iter().flatten() {
        let (id, points) = skill_points(data, name, points)?;
        let slot = skill_ids.iter().position(|s| *s == id).ok_or_else(|| format!("{name} is not a {} skill", class.name))?;
        *c.skills.get_mut(slot).ok_or("the save has no such skill slot")? = points;
    }
    for (id, key, max) in purse(data, level) {
        if let Some(value) = int(v, key) {
            if !(0..=max).contains(&value) {
                return Err(format!("{key} is 0 to {max} here"));
            }
            set_hero_stat(c, id, value as u64);
        }
    }
    check_hero(c, data)
}

/// No character value may exceed its field: the writer would cut off the upper bits.
fn check_hero(c: &Character, data: &Data) -> Result<(), String> {
    for s in c.stats.stats.iter().filter(|s| s.id != STAT_END) {
        let top = data.hero_limit(s.id);
        if let Some(value) = s.value.filter(|v| *v > top as u64) {
            let name = data.stats.get(&u32::from(s.id)).map_or("value", |s| s.name.as_str());
            return Err(format!("{name} can be at most {top} in this save, not {value}"));
        }
    }
    Ok(())
}

/// Stored builds of one character: copies of its save.
pub trait Builds {
    fn store(&self, name: &str, save: &[u8]) -> Result<(), String>;
    fn load(&self, name: &str) -> Result<Vec<u8>, String>;
}

/// Applies `edits` in order. A failed edit leaves the character as it was before that edit.
///
/// All of them were chosen in the game as it was left, so every item is looked up before the first change and then
/// followed through the changes.
pub fn apply(data: &Data, bytes: &[u8], edits: &[Edit], builds: &dyn Builds) -> Result<(Vec<u8>, Vec<Outcome>), String> {
    if data.edition == LEGACY && bytes.len() == d2_save::save_header::HEADER_LEN {
        // The server gives such a character its first values and items when it enters a game.
        return Err("this character was never in a game, play it once first".into());
    }
    let mut c = character::read(bytes, &data.save).map_err(|e| format!("cannot read the save: {e}"))?;
    // Field widths differ between the formats, so the tables must be those of this save.
    if c.d2r.is_none() != (data.edition == LEGACY) {
        return Err("the save has another format than the loaded tables".into());
    }
    let mut outcomes = Vec::new();
    let locate_all = |c: &mut Character, edits: &[Edit]| -> Vec<Result<Place, String>> {
        edits.iter().map(|e| e.target().map_or(Ok(Place::Auto), |t| locate(c, t))).collect()
    };
    let mut places = locate_all(&mut c, edits);
    for (n, edit) in edits.iter().enumerate() {
        let (mut trial, mut moves) = (c.clone(), Moves::new());
        let result = places[n].clone().and_then(|at| apply_one(data, &mut trial, edit, at, builds, &mut moves)).and_then(|text| {
            // Every edit must survive the codec on its own, so that one bad item cannot spoil the others.
            write(&trial, data)?;
            Ok(text)
        });
        if result.is_ok() {
            let later = &mut places[n + 1..];
            if matches!(edit, Edit::LoadBuild(_)) {
                // The build has its own items. One of them can be the chosen one.
                later.clone_from_slice(&locate_all(&mut trial, &edits[n + 1..]));
            }
            for (from, to) in moves {
                for place in later.iter_mut().filter(|p| **p == Ok(from)) {
                    *place = to.ok_or_else(|| "an earlier change deleted the item".into());
                }
            }
        }
        outcomes.push(match result {
            Ok(text) => {
                c = trial;
                Outcome { ok: true, text }
            }
            Err(e) => Outcome { ok: false, text: format!("{}: {e}", edit.describe(data)) },
        });
    }
    Ok((write(&c, data)?, outcomes))
}

/// Encodes a character and checks that it reads back the same.
pub fn write(c: &Character, data: &Data) -> Result<Vec<u8>, String> {
    let bytes = character::write(c, c.format(), &data.save).map_err(|e| e.to_string())?;
    let again = character::read(&bytes, &data.save).map_err(|e| format!("the edited save does not read back: {e}"))?;
    if again.items != c.items || again.stats.stats != c.stats.stats || again.skills != c.skills {
        return Err("the edited save reads back differently".into());
    }
    Ok(bytes)
}

/// `at` is the present place of the item that the edit is about.
fn apply_one(data: &Data, c: &mut Character, edit: &Edit, at: Place, builds: &dyn Builds, moves: &mut Moves) -> Result<String, String> {
    let mut builder = Builder::new(data, Some(c.header.class), Roll::Max);
    let has_expansion = expansion(c);
    let warned = |text: String, b: &Builder<'_>| if b.warnings.is_empty() { text } else { format!("{text} (note: {})", b.warnings.join("; ")) };
    match edit {
        Edit::Create { spec, place } => {
            let count = int(spec, "count").unwrap_or(1).clamp(1, 40);
            let mut at = *place;
            for _ in 0..count {
                let new = builder.create(spec)?;
                at = put(&mut c.items.player, new, *place, data, has_expansion, moves)?;
            }
            let count = if count > 1 { format!("{count} x ") } else { String::new() };
            Ok(warned(format!("Created {count}{} ({})", spec_name(spec, data), at.describe()), &builder))
        }
        Edit::Modify { spec, .. } => {
            let items = items_at(c, at)?;
            let i = index_at(items, at)?;
            let old = items.remove(i);
            let mut new = builder.modify(&old, spec)?;
            new.socketed.iter_mut().for_each(|s| s.item.format = old.item.format);
            if !has_expansion && let Some(name) = expansion_only(data, &new) {
                return Err(format!("{name} needs a character of the expansion"));
            }
            if item_size(data, &new.item) == item_size(data, &old.item) || matches!(at, Place::Worn(_) | Place::Mercenary(_)) {
                super::build::place_like(&mut new.item, &old.item);
                items.insert(i, new);
            } else if put(items, new.clone(), at, data, has_expansion, moves).is_err() {
                let now = put(items, new, Place::Auto, data, has_expansion, moves)?;
                moves.push((at, Some(now)));
            }
            Ok(warned(edit.describe(data).replacen("Change", "Changed", 1), &builder))
        }
        Edit::Delete { .. } => {
            let items = items_at(c, at)?;
            items.remove(index_at(items, at)?);
            moves.push((at, None));
            Ok(edit.describe(data).replacen("Delete", "Deleted", 1))
        }
        Edit::Copy { place, .. } => {
            let items = items_at(c, at)?;
            let copy = items[index_at(items, at)?].clone();
            put(&mut c.items.player, copy, *place, data, has_expansion, moves)?;
            Ok(edit.describe(data).replacen("Copy", "Copied", 1))
        }
        Edit::Hero(v) => {
            edit_hero(c, v, data)?;
            Ok(edit.describe(data))
        }
        Edit::SaveBuild(name) => {
            builds.store(name, &write(c, data)?)?;
            Ok(format!("Stored build '{name}'"))
        }
        Edit::LoadBuild(name) => {
            let build = character::read(&builds.load(name)?, &data.save).map_err(|e| format!("cannot read build '{name}': {e}"))?;
            if build.header.class != c.header.class || build.format() != c.format() || edition(&build) != edition(c) || expansion(&build) != expansion(c) {
                return Err(format!("build '{name}' is for another kind of character"));
            }
            // Progress, quests and waypoints stay, the hero and everything carried come from the build.
            c.stats = build.stats;
            c.skills = build.skills;
            c.header.level = build.header.level;
            c.items.player = build.items.player;
            c.items.mercenary = build.items.mercenary;
            c.header.merc = build.header.merc;
            Ok(format!("Loaded build '{name}'"))
        }
    }
}

/// Newer 3.4 saves no longer set the expansion flag of the status byte, their edition number says it.
fn expansion(c: &Character) -> bool {
    match &c.d2r {
        Some(d) => d.game_version() != 1,
        None => c.header.expansion,
    }
}

fn edition(c: &Character) -> u8 {
    c.d2r.as_ref().map_or(0, |d| d.game_version())
}
