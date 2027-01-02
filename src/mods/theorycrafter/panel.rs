//! The editor window: items, hero, monsters, damage and settings.
//!
//! It only fills in what the tools and edits take; `tools` and `edits` check every value.

use std::sync::{Arc, Mutex};

use d2r_ui::draw::Rect;
use d2r_ui::text::HAlign;
use d2r_ui::ui::{Input, Ui, UiState};
use serde_json::{Value, json};

use super::calc::{DIFFICULTIES, monster_life, time_to_kill};
use super::damage::{ELEMENTS, Fight, Log, Message, UNIT_MONSTER};
use super::data::{Data, LEGACY};
use super::affixes::{self, Chosen, Solved};
use super::build::{Builder, Rng, Roll};
use super::describe::{property_text, stat_texts, values};
use super::draft::{Draft, Preview};
use super::edits::{Edit, PAGE_CUBE, PAGE_INVENTORY, PAGE_STASH, Place, class_skills};
use super::hub::{Game, hub};
use super::kb::{self, Hit, Kind};
use super::{tools, view};
use d2r_ui::inventory::icon_sheet;
use d2r_ui::item_stat_lines::StatValue;
use crate::mods::clanker;
use crate::mods::clanker::ai::clanker as worker;
use crate::mods::clanker::chat::{Speaker, chat};
use crate::mods::clanker::names::norm;
use crate::mods::devtools::{self, link::{Session, link}};
use crate::mods::hotkeys;
use crate::mods::kit::*;
use crate::presentation::Snapshot;

/// What the window has to do for the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wish {
    /// Save and leave the game, so that the queued changes are applied.
    LeaveGame,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Items,
    Hero,
    Monsters,
    Damage,
    Settings,
}

pub const TABS: [(Tab, &str); 5] = [
    (Tab::Items, "Items"), (Tab::Hero, "Hero"), (Tab::Monsters, "Monsters"), (Tab::Damage, "Damage"),
    (Tab::Settings, "Settings"),
];

/// Item classes as groups of item types.
const CLASSES: [(&str, &[&str]); 25] = [
    ("All", &[]), ("Helms", &["helm"]), ("Armor", &["tors"]), ("Shields", &["shld"]), ("Gloves", &["glov"]), ("Belts", &["belt"]),
    ("Boots", &["boot"]), ("Rings", &["ring"]), ("Amulets", &["amul"]), ("Charms", &["char"]), ("Jewels", &["jewl"]),
    ("Runes", &["rune"]), ("Gems", &["gem"]), ("Swords", &["swor"]), ("Axes", &["axe"]), ("Maces", &["mace", "club", "hamm"]),
    ("Daggers", &["knif"]), ("Polearms", &["pole"]), ("Spears", &["spea"]), ("Staves", &["staf"]), ("Wands, orbs", &["wand", "orb", "scep"]),
    ("Bows", &["bow", "xbow"]), ("Claws", &["h2h"]), ("Throwing", &["thro", "jave", "tkni", "taxe"]), ("Potions", &["poti"]),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    Carried,
    Of(Kind),
}

/// The worn items as the inventory lays them out: slot, its name while it is empty, and the box in cells.
const WORN: [(u32, &str, [f32; 4]); 12] = [
    (1, "Head", [4.0, 0.0, 2.0, 2.0]), (2, "Amulet", [6.5, 1.0, 1.0, 1.0]), (3, "Armor", [4.0, 2.2, 2.0, 3.0]),
    (4, "Weapon", [0.0, 0.0, 2.0, 4.0]), (5, "Shield", [8.0, 0.0, 2.0, 4.0]), (6, "Ring", [2.5, 5.4, 1.0, 1.0]),
    (7, "Ring", [6.5, 5.4, 1.0, 1.0]), (8, "Belt", [4.0, 5.4, 2.0, 1.0]), (9, "Boots", [8.0, 4.4, 2.0, 2.0]),
    (10, "Gloves", [0.0, 4.4, 2.0, 2.0]), (11, "Weapon", [10.8, 0.8, 2.0, 4.0]), (12, "Shield", [13.0, 0.8, 2.0, 4.0]),
];
const WORN_CELLS: [f32; 2] = [15.0, 6.4];
/// What the mercenary wears, in a strip below the hero's items.
const MERCENARY: [(u32, &str, [f32; 4]); 4] = [
    (4, "Weapon", [0.0, 0.0, 2.0, 3.2]), (1, "Head", [4.0, 0.6, 2.0, 2.0]), (3, "Armor", [8.0, 0.1, 2.0, 3.0]), (5, "Shield", [13.0, 0.0, 2.0, 3.2]),
];
const MERCENARY_CELLS: f32 = 3.2;

const SOURCES: [(Source, &str); 5] = [
    (Source::Carried, "My items"), (Source::Of(Kind::Base), "Bases"), (Source::Of(Kind::Unique), "Uniques"),
    (Source::Of(Kind::SetItem), "Sets"), (Source::Of(Kind::Runeword), "Runewords"),
];

/// What a click in the left list chooses while the editor waits for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Picking {
    Affix { prefix: bool, slot: usize },
    Runeword,
    Socket,
    Stat,
    /// The skill, class or monster of a stat.
    Parameter { stat: u16, kind: Kind },
}

const QUALITIES: [&str; 5] = ["normal", "superior", "magic", "rare", "crafted"];
const ROLLS: [&str; 4] = ["max", "average", "min", "random"];
const PLACES: [&str; 5] = ["auto", "inventory", "stash", "cube", "wear"];

const NOTE: f32 = 27.0;

/// A row below the numbers of the item form.
enum FormRow {
    Cards([Card; 2]),
    Note(Vec<String>),
    Title,
    Stat(StatValue, Vec<String>),
}

impl FormRow {
    fn height(&self) -> f32 {
        match self {
            Self::Cards(cards) => cards.iter().map(Card::height).fold(0.0, f32::max) + 8.0,
            Self::Note(lines) => lines.len() as f32 * SIZE * 1.24 + 24.0,
            Self::Title => 70.0,
            Self::Stat(_, lines) => (lines.len() as f32 * SIZE * 1.24 + 14.0).max(62.0),
        }
    }
}

/// The range and the value of an affix property that rolls. `None` rolls by chance when the item is made.
type Rolled = ([i64; 2], Option<i64>);

/// One affix of an item with its whole text, and what each of its variable values rolled.
struct Card {
    slot: usize,
    chosen: Option<Chosen>,
    name: String,
    parts: Vec<(Vec<String>, Option<Rolled>)>,
    note: Vec<String>,
}

enum CardAct {
    Pick,
    Set(Option<Chosen>),
}

impl Card {
    const HEAD: f32 = 54.0;

    /// `roll` is that of an item which is made anew, for values the player has not chosen.
    #[allow(clippy::too_many_arguments)]
    fn new(k: &Kit, data: &Data, base: &super::data::Base, ilvl: i64, roll: Option<Roll>, slot: usize, solved: &Solved, width: f32) -> Self {
        let chosen = solved.slots[slot].clone();
        let mut card = Self { slot, chosen, name: String::new(), parts: Vec::new(), note: Vec::new() };
        let Some(affix) = card.chosen.as_ref().and_then(|c| affixes::affix(data, slot, c.id)) else {
            if let Some(c) = &card.chosen {
                card.name = format!("Affix {}", c.id);
                card.note = k.wrapped_as("Not in the installed tables. It stays as it is.", width - 28.0, NOTE);
            }
            return card;
        };
        card.name.clone_from(&affix.name);
        let given = card.chosen.as_ref().map(|c| c.values.clone()).unwrap_or_default();
        let mut b = Builder { data, rng: Rng::seeded(1), class: None, roll: roll.unwrap_or_default(), warnings: Vec::new() };
        let mut variable = 0;
        for (p, range) in affix.mods.iter().zip(b.ranges(base, ilvl, affix)) {
            let value = range.and_then(|[min, max]| {
                variable += 1;
                given.get(variable - 1).copied().flatten().or_else(|| (roll != Some(Roll::Random)).then(|| b.roll.pick(min, max, &mut b.rng)))
            });
            let text = match value {
                Some(v) => b.raw(base, ilvl, p, Roll::At(v)).map(|(stats, _)| stat_texts(data, &values(&stats)).join(", ")).unwrap_or_default(),
                None => String::new(),
            };
            let text = if text.is_empty() { property_text(data, &base.code, p) } else { text };
            card.parts.push((k.wrapped(&text, width - 28.0), range.map(|r| (r, value))));
        }
        if solved.estimated[slot] {
            card.note = k.wrapped_as("Another bonus of the item gives this stat too, so the split is estimated.", width - 28.0, NOTE);
        }
        card
    }

    fn height(&self) -> f32 {
        let part = |p: &(Vec<String>, Option<Rolled>)| p.0.len() as f32 * SIZE * 1.24 + if p.1.is_some() { 62.0 } else { 0.0 };
        let text = self.parts.iter().map(part).sum::<f32>() + self.note.len() as f32 * NOTE * 1.24;
        Self::HEAD + if text > 0.0 { text + 14.0 } else { 0.0 }
    }

    fn draw(&self, k: &mut Kit, r: Rect, here: bool, color: Color) -> Option<CardAct> {
        let name = format!("affix/{}", self.slot);
        let kind = if affixes::is_prefix(self.slot) { "prefix" } else { "suffix" };
        let Some(chosen) = &self.chosen else {
            return k.chip(&name, rect(r.x, r.y, r.w, Self::HEAD), &format!("+ {kind}"), here, true).then_some(CardAct::Pick);
        };
        let mut act = None;
        k.frame(r, if here { SELECTED } else { PANE }, if here { SELECTED_BORDER } else { BORDER });
        // The name and the words change the affix, the small buttons its values.
        let press = |k: &mut Kit, part: usize, at: Rect| {
            let (clicked, hovered) = k.clicked(&format!("{name}/{part}"), at, true);
            if hovered {
                k.fill(at, HOVER);
            }
            clicked
        };
        let head = rect(r.x + 3.0, r.y + 3.0, r.w - Self::HEAD - 3.0, Self::HEAD - 3.0);
        if press(k, 0, head) {
            act = Some(CardAct::Pick);
        }
        k.label(rect(head.x + 11.0, head.y, head.w - 11.0, head.h), &self.name, color);
        if k.button(&format!("{name}/clear"), rect(r.right() - Self::HEAD, r.y, Self::HEAD, Self::HEAD), "x", true) {
            act = Some(CardAct::Set(None));
        }
        let (mut y, mut index) = (r.y + Self::HEAD, 0);
        for (i, (lines, rolled)) in self.parts.iter().enumerate() {
            let at = rect(r.x + 3.0, y, r.w - 6.0, lines.len() as f32 * SIZE * 1.24);
            if press(k, i + 1, at) {
                act = Some(CardAct::Pick);
            }
            k.paragraph(rect(at.x + 11.0, at.y, at.w - 22.0, at.h), lines, SIZE, TEXT);
            y += at.h;
            let Some(([min, max], value)) = rolled else { continue };
            let line = rect(r.x + 14.0, y + 3.0, r.w - 28.0, 54.0);
            let set = |v: i64| {
                let mut c = chosen.clone();
                c.values.resize(c.values.len().max(index + 1), None);
                c.values[index] = Some(v);
                CardAct::Set(Some(c))
            };
            let range = format!("{min} to {max}");
            let label = (k.width(&range, NOTE) + 14.0).min(line.w * 0.34);
            let best = k.width("max", SIZE) + 30.0;
            k.label_as(rect(line.x, line.y, label, line.h), &range, NOTE, MUTED, HAlign::Left);
            if k.button(&format!("{name}/max/{i}"), rect(line.right() - best, line.y, best, line.h), "max", *value != Some(*max)) {
                act = Some(set(*max));
            }
            let middle = rect(line.x + label, line.y, line.w - label - best - 8.0, line.h);
            match value {
                Some(v) => {
                    if let Some(v) = k.number(&format!("{name}/{}/{i}", chosen.id), middle, *v, [*min, *max], 1) {
                        act = Some(set(v));
                    }
                }
                None => {
                    if k.button(&format!("{name}/choose/{i}"), middle, "random", true) {
                        act = Some(set((min + max) / 2));
                    }
                }
            }
            y += 62.0;
            index += 1;
        }
        k.paragraph(rect(r.x + 14.0, y, r.w - 28.0, self.note.len() as f32 * NOTE * 1.24), &self.note, NOTE, GOLD);
        act
    }
}

#[derive(Default)]
struct Found {
    key: String,
    hits: Vec<Hit>,
    /// The notes of the hits in lines, where a list shows them in full.
    notes: Vec<Vec<String>>,
}

#[derive(Default)]
struct HeroForm {
    /// The values the form started from, by field name.
    start: Vec<(&'static str, i64)>,
    values: Vec<(&'static str, i64)>,
    skills: Vec<(u32, i64, i64)>,
    character: String,
}

pub struct Panel {
    /// The game that the window shows: what the player does here is meant for it.
    game: Option<Game<'static>>,
    /// The commands of the DevTools mod in that game.
    commands: Option<Session<'static>>,
    open: bool,
    tab: Tab,
    widgets: Widgets,
    state: UiState,
    source: Source,
    class: usize,
    found: Found,
    picking: Option<Picking>,
    draft: Option<Draft>,
    preview: (String, Result<Preview, String>),
    place: usize,
    hero: HeroForm,
    monster: Option<u32>,
    level: Option<u32>,
    count: i64,
    distance: i64,
    players: i64,
    areas: bool,
    builds: Vec<String>,
    status: Arc<Mutex<Option<(bool, String)>>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            game: None, commands: None, open: false, tab: Tab::Items, widgets: Widgets::default(), state: UiState::default(), source: Source::Carried, class: 0,
            found: Found::default(), picking: None, draft: None, preview: (String::new(), Ok(Preview::default())), place: 0, hero: HeroForm::default(),
            monster: None, level: None, count: 5, distance: 6, players: 1, areas: false, builds: Vec::new(),
            status: Arc::default(),
        }
    }
}

fn quality_color(quality: &str) -> Color {
    match quality {
        "magic" => [0.43, 0.43, 1.0, 1.0],
        "rare" => [1.0, 1.0, 0.39, 1.0],
        "set" => [0.0, 0.9, 0.2, 1.0],
        "unique" => [0.78, 0.70, 0.47, 1.0],
        "crafted" => [1.0, 0.66, 0.0, 1.0],
        _ => TEXT,
    }
}

pub fn element_color(element: usize) -> Color {
    [[0.92, 0.90, 0.86, 1.0], [0.62, 0.62, 1.0, 1.0], [1.0, 0.45, 0.2, 1.0], [1.0, 0.95, 0.35, 1.0], [0.45, 0.72, 1.0, 1.0], [0.4, 0.9, 0.35, 1.0]][element.min(5)]
}

pub fn thousands(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    if n < 0 { format!("-{out}") } else { out }
}

impl Panel {
    /// The game that the panel is about, and the commands that run in it.
    pub fn play(&mut self, game: Game<'static>, commands: Session<'static>) {
        (self.game, self.commands) = (Some(game), Some(commands));
    }

    fn commands(&self) -> Session<'static> {
        self.commands.unwrap_or_else(|| link().session())
    }

    fn game(&self) -> Game<'static> {
        self.game.unwrap_or_else(|| hub().game())
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    pub fn tab(&self) -> Tab {
        self.tab
    }

    pub fn toggle(&mut self) {
        if self.open { self.close() } else { self.open = true }
    }

    pub fn show(&mut self, tab: Tab) {
        (self.open, self.tab) = (true, tab);
    }

    pub fn close(&mut self) {
        self.open = false;
        self.picking = None;
        self.widgets.focus = None;
        self.state.clear_overlay_interaction();
    }

    pub fn open_item(&mut self, item: &view::Item) {
        self.show(Tab::Items);
        self.source = Source::Carried;
        self.picking = None;
        self.draft = Some(Draft::of(item));
    }

    pub fn typed(&mut self, text: &str) {
        self.widgets.typed(text);
    }

    pub fn key(&mut self, key: Key) {
        match key {
            Key::Escape if self.widgets.focus.take().is_some() => {}
            Key::Escape if self.picking.take().is_some() => {}
            Key::Escape => self.close(),
            Key::Enter => self.widgets.submitted = self.widgets.focus.clone(),
            Key::Backspace { word } => self.widgets.backspace(word),
        }
    }

    fn say(&self, result: Result<String, String>) {
        let (ok, text) = match result {
            Ok(t) => (true, t),
            Err(e) => (false, e),
        };
        *self.status.lock().unwrap_or_else(|e| e.into_inner()) = Some((ok, text));
    }

    /// Runs a tool on its own thread: it waits for the game server, the window must not.
    fn run(&self, tool: &'static str, arguments: Value, done: &'static str) {
        // The player means this game, not the one that runs when the thread gets its turn.
        let game = self.game();
        self.wait(move || tools::call(&game, tool, &arguments), done);
    }

    /// Runs a command of the DevTools mod.
    fn command(&self, name: &'static str, arguments: Value, done: &'static str) {
        let commands = self.commands();
        self.wait(move || devtools::tools::call(commands, name, &arguments), done);
    }

    /// Shows a result when it comes.
    fn wait(&self, work: impl FnOnce() -> Result<Value, String> + Send + 'static, done: &'static str) {
        let status = self.status.clone();
        let _ = std::thread::Builder::new().name("theorycrafter action".into()).spawn(move || {
            let result = match work() {
                Ok(v) => (true, v.get("queued").and_then(Value::as_str).map_or_else(|| done.to_string(), |q| format!("Waiting for the next game: {q}"))),
                Err(e) => (false, e),
            };
            *status.lock().unwrap_or_else(|e| e.into_inner()) = Some(result);
        });
    }

    /// Starts a talk with one of the mod's prompts.
    fn ask(&self, prompt: &str, values: &[(&str, String)]) {
        let values = values.iter().map(|(k, v)| (k.to_string(), v.clone())).collect();
        if let Err(e) = clanker::launch(super::MOD_ID, prompt, &values) {
            self.say(Err(e));
        }
    }

    fn queue(&self, edit: Edit) {
        self.say(tools::queued(&self.game(), edit).map(|v| format!("Waiting for the next game: {}", v["queued"].as_str().unwrap_or(""))));
    }

    pub fn draw(&mut self, ui: &mut Ui<'_>, size: [u32; 2], input: &Input, snapshot: &Snapshot) -> Option<Wish> {
        let (w, h, origin, scale) = window_area(ui, size);
        let mut widgets = std::mem::take(&mut self.widgets);
        let mut k = Kit { ui, w: &mut widgets, origin, scale, pressed: input.pressed };
        let mut wish = None;
        let (chosen, close) = k.window(w, h, "THEORYCRAFTER", &TABS.map(|t| t.1), TABS.iter().position(|t| t.0 == self.tab));
        if let Some(i) = chosen {
            self.tab = TABS[i].0;
            self.picking = None;
        }
        if close {
            self.close();
        }
        let body = rect(24.0, 104.0, w - 48.0, h - 104.0 - 96.0);
        match hub().data() {
            Err(e) => {
                k.label(body, &format!("The game tables cannot be read: {e}"), BAD);
            }
            Ok(data) => match self.tab {
                Tab::Items => self.items(&mut k, body, &data, snapshot),
                Tab::Hero => self.hero(&mut k, body, &data, snapshot),
                Tab::Monsters => self.monsters(&mut k, body, &data, snapshot),
                Tab::Damage => self.damage(&mut k, body, &data),
                Tab::Settings => self.settings(&mut k, body),
            },
        }
        if self.footer(&mut k, rect(24.0, h - 84.0, w - 48.0, 66.0)) {
            wish = Some(Wish::LeaveGame);
        }
        // Enter belongs to the field that was drawn in this frame.
        k.w.submitted = None;
        self.widgets = widgets;
        wish
    }

    fn footer(&mut self, k: &mut Kit, r: Rect) -> bool {
        let (waiting, held) = (self.game().waiting().unwrap_or_default(), self.game().held().unwrap_or_default());
        let held = held.first();
        let (mut right, mut leave) = (r.right(), false);
        let mut button = |k: &mut Kit, name: &str, label: &str| {
            let w = k.width(label, SIZE) + 50.0;
            right -= w + 10.0;
            k.button(name, rect(right + 10.0, r.y, w, r.h), label, true)
        };
        if !waiting.is_empty() {
            leave = button(k, "apply", "Apply: save and leave");
            if button(k, "clear", "Drop all") {
                self.say(self.game().cancel_all().map(|n| format!("{n} changes dropped")));
            }
            if button(k, "undo", "Undo last") {
                let undone = self.game().cancel(None).and_then(|q| Ok((q.ok_or("Nothing waits any more")?, hub().data()?)));
                self.say(undone.map(|(q, d)| format!("Taken back: {}", q.edit.describe(&d))));
            }
            if let Some(q) = held && button(k, "confirm", "Use for this hero") {
                self.say(self.game().confirm(q.id).and_then(|q| Ok(format!("For this hero now: {}", q.edit.describe(&*hub().data()?)))));
            }
            let text = format!("{} waiting", waiting.len());
            let w = k.width(&text, SIZE) + 20.0;
            right -= w + 10.0;
            k.label(rect(right, r.y, w, r.h), &text, GOLD);
        }
        let status = self.status.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let area = rect(r.x, r.y, right - r.x - 20.0, r.h);
        match status {
            _ if let Some(q) = held => {
                let what = hub().data().map(|d| q.edit.describe(&d)).unwrap_or_default();
                k.label(area, &format!("Is this for the present hero? {what}"), GOLD)
            }
            Some((ok, text)) => k.label(area, &text, if ok { GOOD } else { BAD }),
            None if worker().busy() => k.label(area, "Clanker is thinking...", MUTED),
            None if let Some(answer) = chat().lines().iter().rev().find(|l| l.speaker == Speaker::Clanker) => k.label(area, &answer.text.replace('\n', " "), TEXT),
            None if hub().hosted().is_none() => k.label(area, "Changes work only in a private local game. You can look around here.", MUTED),
            None => k.label(area, "Changes apply when you enter the game again. The save is backed up.", MUTED),
        }
        leave
    }

    // Items.

    fn items(&mut self, k: &mut Kit, r: Rect, data: &Data, snapshot: &Snapshot) {
        let (left, right) = (r.w * 0.31, r.w * 0.31);
        self.item_list(k, rect(r.x, r.y, left, r.h), data, snapshot);
        self.item_form(k, rect(r.x + left + 20.0, r.y, r.w - left - right - 40.0, r.h), data);
        self.item_preview(k, rect(r.right() - right, r.y, right, r.h), data, snapshot);
    }

    fn in_class(data: &Data, class: usize, code: &str) -> bool {
        let types = CLASSES[class].1;
        types.is_empty() || types.iter().any(|t| data.item_is(code, t))
    }

    /// Searches again only when the question changed.
    fn find(&mut self, key: String, search: impl FnOnce() -> Vec<Hit>) {
        if self.found.key != key {
            self.found = Found { hits: search(), key, notes: Vec::new() };
        }
    }

    fn item_list(&mut self, k: &mut Kit, r: Rect, data: &Data, snapshot: &Snapshot) {
        let mut y = r.y;
        if let Some(picking) = self.picking {
            self.pick_list(k, r, data, picking);
            return;
        }
        let labels: Vec<_> = SOURCES.iter().map(|s| s.1).collect();
        let (chosen, h) = k.chips("source", r.x, y, r.w, &labels, |i| SOURCES[i].0 == self.source);
        if let Some(i) = chosen {
            self.source = SOURCES[i].0;
        }
        y += h + 10.0;
        k.field("search", rect(r.x, y, r.w, 56.0), "Search by name, type or rune");
        y += 66.0;
        let query = k.w.value("search").to_string();
        if let Source::Of(kind) = self.source {
            let labels: Vec<_> = CLASSES.iter().map(|c| c.0).collect();
            let (chosen, h) = k.chips("class", r.x, y, r.w, &labels, |i| i == self.class);
            if let Some(i) = chosen {
                self.class = i;
            }
            y += h + 10.0;
            let class = self.class;
            self.find(format!("{kind:?}/{class}/{query}/{}", data.edition), || {
                let keep = |h: &Hit| match kind {
                    Kind::Base => Self::in_class(data, class, &h.key),
                    Kind::Unique => data.unique(&h.key).is_some_and(|u| Self::in_class(data, class, &u.code)),
                    Kind::SetItem => data.set_item(&h.key).is_some_and(|u| Self::in_class(data, class, &u.code)),
                    _ => class == 0 || data.runeword(&h.key).is_some_and(|w| {
                        data.bases.values().any(|b| Self::in_class(data, class, &b.code) && data.fits(&b.code, &w.include, &w.exclude))
                    }),
                };
                let mut hits: Vec<_> = kb::search(data, &query, Some(kind), usize::MAX).into_iter().filter(keep).collect();
                if query.trim().is_empty() {
                    hits.sort_by(|a, b| a.name.cmp(&b.name));
                }
                hits
            });
            let mut picked = None;
            let color = quality_color(match kind {
                Kind::Unique | Kind::Runeword => "unique",
                Kind::SetItem => "set",
                _ => "normal",
            });
            let hits = &self.found.hits;
            k.list("items", rect(r.x, y, r.w, r.bottom() - y), 88.0, hits.len(), |k, i, row| {
                if k.row(&format!("item/{i}"), row, i, &hits[i].name, &hits[i].note, color, false) {
                    picked = Some(i);
                }
            });
            if let Some(i) = picked {
                let key = self.found.hits[i].key.clone();
                self.draft = Some(Draft::new(match kind {
                    Kind::Unique => json!({ "unique": key }),
                    Kind::SetItem => json!({ "set": key }),
                    Kind::Runeword => {
                        // The best plain base of the word, which the player can exchange.
                        let word = data.runeword(&key);
                        let fits = |b: &&super::data::Base| word.is_some_and(|w| {
                            data.fits(&b.code, &w.include, &w.exclude) && data.max_sockets(b, 99) >= w.runes.len() as i64 && Self::in_class(data, self.class, &b.code)
                        });
                        let base = data.bases.values().filter(|b| b.spawnable).filter(fits).max_by_key(|b| b.level).map_or("", |b| b.code.as_str());
                        json!({ "code": base, "runeword": key })
                    }
                    _ => json!({ "code": key }),
                }));
            }
            return;
        }
        let wanted = norm(&query);
        let all = view::items(snapshot);
        let chosen = self.draft.as_ref().and_then(|d| d.target.as_ref()).map(|t| t.id);
        let (worn, h) = Self::worn(k, rect(r.x, y, r.w, 0.0), &all, chosen);
        y += h + 12.0;
        let hired = all.iter().any(|i| matches!(i.place, Place::Mercenary(_)));
        let shown = |place| match place {
            Place::Worn(_) => true,
            Place::Mercenary(slot) => hired && MERCENARY.iter().any(|m| m.0 == slot),
            _ => false,
        };
        // The list has what the pictures do not show, and a search finds everything.
        let listed = |i: &&view::Item| !wanted.is_empty() || !shown(i.place);
        let items: Vec<_> = all.iter().filter(listed).filter(|i| norm(&format!("{} {}", i.name, i.base)).contains(&wanted)).collect();
        let mut picked = None;
        k.list("carried", rect(r.x, y, r.w, r.bottom() - y), 88.0, items.len(), |k, i, row| {
            let item = items[i];
            if k.row(&format!("carried/{i}"), row, i, &item.name, &format!("{}, {}", item.place.describe(), item.base), quality_color(item.quality), chosen == Some(item.id)) {
                picked = Some(i);
            }
        });
        if items.is_empty() {
            let text = if wanted.is_empty() { "Nothing carried. Open the stash to edit it." } else { "Nothing found." };
            k.label(rect(r.x + 20.0, y + 10.0, r.w - 60.0, LINE), text, MUTED);
        }
        if let Some(item) = picked.map(|i| items[i]).or(worn) {
            self.draft = Some(Draft::of(item));
        }
    }

    /// The worn items with their pictures. Returns the clicked one and the height.
    fn worn<'i>(k: &mut Kit, r: Rect, items: &'i [view::Item], chosen: Option<u32>) -> (Option<&'i view::Item>, f32) {
        let cell = (r.w / WORN_CELLS[0]).min(66.0);
        let left = r.x + (r.w - cell * WORN_CELLS[0]) * 0.5;
        let (mut picked, mut named) = (None, None);
        let hired = items.iter().any(|i| matches!(i.place, Place::Mercenary(_)));
        let title = r.y + WORN_CELLS[1] * cell + 4.0;
        let below = title + LINE;
        let hero = WORN.iter().map(|w| (Place::Worn(w.0), w, r.y));
        let boxes = hero.chain(MERCENARY.iter().filter(|_| hired).map(|w| (Place::Mercenary(w.0), w, below)));
        for (place, (_, empty, [x, y, w, h]), top) in boxes {
            let area = rect(left + x * cell, top + y * cell, w * cell, h * cell);
            let Some(item) = items.iter().find(|i| i.place == place) else {
                k.frame(area, PANE, BORDER);
                k.label_as(area, empty, 24.0, MUTED, HAlign::Center);
                continue;
            };
            let (clicked, hovered) = k.clicked(&format!("worn/{}", place.describe()), area, true);
            let here = chosen == Some(item.id);
            k.frame(area, if here { SELECTED } else if hovered { HOVER } else { PANE }, if here { SELECTED_BORDER } else { BORDER });
            let tint = [1.0, 1.0, 1.0, if item.ethereal { 0.6 } else { 1.0 }];
            let sheet = item.art.as_deref().map(|art| icon_sheet(art).unwrap_or(art));
            if !sheet.is_some_and(|s| k.picture(s, rect(area.x + 3.0, area.y + 3.0, area.w - 6.0, area.h - 6.0), tint)) {
                k.label_as(area, &item.name, 24.0, quality_color(item.quality), HAlign::Center);
            }
            if clicked {
                picked = Some(item);
            }
            if hovered || here && named.is_none() {
                named = Some(item);
            }
        }
        k.label_as(rect(left + 10.8 * cell, r.y, 4.2 * cell, 0.7 * cell), "Other weapons", 26.0, MUTED, HAlign::Center);
        let y = if hired {
            k.label_as(rect(left, title, WORN_CELLS[0] * cell, LINE), "Mercenary", 30.0, GOLD, HAlign::Center);
            below + MERCENARY_CELLS * cell + 4.0
        } else {
            title
        };
        let (text, color) = named.map_or(("Click an item to change it.", MUTED), |i| (i.name.as_str(), quality_color(i.quality)));
        k.label_as(rect(r.x, y, r.w, LINE), text, SIZE, color, HAlign::Center);
        (picked, y + LINE - r.y)
    }

    fn pick_list(&mut self, k: &mut Kit, r: Rect, data: &Data, picking: Picking) {
        let (title, kinds): (&str, &[Kind]) = match &picking {
            Picking::Affix { prefix: true, .. } => ("CHOOSE A PREFIX", &[Kind::Prefix]),
            Picking::Affix { .. } => ("CHOOSE A SUFFIX", &[Kind::Suffix]),
            Picking::Runeword => ("CHOOSE A RUNEWORD", &[Kind::Runeword]),
            Picking::Socket => ("CHOOSE A RUNE, GEM OR JEWEL", &[Kind::Base, Kind::Unique]),
            Picking::Stat => ("CHOOSE A STAT", &[Kind::Stat]),
            Picking::Parameter { kind, .. } => ("FOR WHICH ONE?", std::slice::from_ref(kind)),
        };
        k.title(rect(r.x, r.y, r.w - 220.0, 56.0), title);
        if k.button("pick/cancel", rect(r.right() - 200.0, r.y, 200.0, 56.0), "Cancel", true) {
            self.picking = None;
            return;
        }
        k.field("pick", rect(r.x, r.y + 68.0, r.w, 56.0), "Search");
        let query = k.w.value("pick").to_string();
        let Some(draft) = self.draft.as_ref() else { return };
        let code = draft.base(data).map(|b| b.code.clone()).unwrap_or_default();
        self.find(format!("{picking:?}/{code}/{query}/{}/{}", data.edition, r.w), || {
            let keep = |h: &Hit| match picking {
                Picking::Affix { prefix, .. } => {
                    let list = if prefix { &data.prefixes } else { &data.suffixes };
                    list.iter().find(|a| a.id.to_string() == h.key).is_some_and(|a| data.fits(&code, &a.include, &a.exclude))
                }
                Picking::Runeword => data.runeword(&h.key).is_some_and(|w| data.fits(&code, &w.include, &w.exclude)),
                Picking::Socket if h.kind == Kind::Base => data.item_is(&h.key, "sock"),
                Picking::Socket => data.unique(&h.key).is_some_and(|u| data.item_is(&u.code, "sock")),
                Picking::Parameter { kind: Kind::Skill, .. } => h.note != "monster or item skill" || !query.is_empty(),
                _ => true,
            };
            kinds.iter().flat_map(|kind| kb::search(data, &query, Some(*kind), usize::MAX)).filter(keep).collect()
        });
        // Name and note of a stat change places: the game's words come first.
        let words = |h: &Hit| if h.kind == Kind::Stat && !h.note.is_empty() { (h.note.clone(), h.name.clone()) } else { (h.name.clone(), h.note.clone()) };
        let width = k.row_width(r.w) - 28.0;
        if self.found.notes.len() != self.found.hits.len() {
            self.found.notes = self.found.hits.iter().map(|h| k.wrapped_as(&words(h).1, width, NOTE)).collect();
        }
        let Found { hits, notes, .. } = &self.found;
        let heights: Vec<f32> = notes.iter().map(|n| 54.0 + n.len() as f32 * NOTE * 1.24).collect();
        let mut picked = None;
        let y = r.y + 136.0;
        k.stack("pick", rect(r.x, y, r.w, r.bottom() - y), &heights, |k, i, row| {
            if k.row(&format!("pick/{i}"), row, i, "", "", TEXT, false) {
                picked = Some(i);
            }
            k.label(rect(row.x + 14.0, row.y + 4.0, width, 42.0), &words(&hits[i]).0, TEXT);
            k.paragraph(rect(row.x + 14.0, row.y + 46.0, width, row.h - 50.0), &notes[i], NOTE, MUTED);
        });
        if let Some(i) = picked {
            let hit = self.found.hits[i].clone();
            self.picked(data, picking, &hit);
            k.w.set("pick", "");
        }
    }

    fn picked(&mut self, data: &Data, picking: Picking, hit: &Hit) {
        let Some(draft) = self.draft.as_mut() else { return };
        self.picking = None;
        let id: u32 = hit.key.parse().unwrap_or(0);
        match picking {
            Picking::Affix { prefix, slot } => {
                let slot = slot * 2 + usize::from(!prefix);
                if let Err(e) = draft.set_affix(data, slot, Some(Chosen { id, values: Vec::new() })) {
                    self.say(Err(e));
                }
            }
            Picking::Runeword => {
                if !draft.replaces() || !matches!(draft.quality(), "normal" | "superior") {
                    draft.spec.remove("socketed");
                }
                draft.spec.remove("sockets");
                draft.spec.remove("socketed");
                draft.set("runeword", hit.key.clone());
            }
            Picking::Socket => {
                let mut list = draft.socketed();
                list.push(if hit.kind == Kind::Unique { json!({ "unique": hit.key }) } else { json!({ "code": hit.key }) });
                if draft.sockets() < list.len() as i64 {
                    draft.set("sockets", list.len() as i64);
                }
                draft.set("socketed", list);
                draft.spec.remove("runeword");
            }
            Picking::Stat => {
                let Some(stat) = data.stats.get(&id) else { return };
                let kind = match (stat.name.as_str(), stat.encode) {
                    ("item_addclassskills", _) => Some(Kind::Class),
                    ("item_addskill_tab" | "item_singleskill" | "item_nonclassskill" | "item_aura", _) | (_, 2 | 3) => Some(Kind::Skill),
                    _ => None,
                };
                match kind {
                    Some(kind) => self.picking = Some(Picking::Parameter { stat: id as u16, kind }),
                    None => draft.add_stat(id as u16, 0, 1),
                }
            }
            Picking::Parameter { stat, .. } => {
                let Some(info) = data.stats.get(&u32::from(stat)) else { return };
                let (param, value) = if info.name == "item_addskill_tab" {
                    let skill = data.skills.get(&id);
                    (u32::from(skill.and_then(|s| s.class).unwrap_or(0)) * 8 + skill.map_or(0, |s| (s.page - 1).clamp(0, 2)) as u32, 1)
                } else if matches!(info.encode, 2 | 3) {
                    // A skill at level 20: 20 charges or a chance of 10 percent.
                    (super::build::leveled_skill(20, i64::from(id)), if info.encode == 3 { 20 | (20 << 8) } else { 10 })
                } else {
                    (id, 1)
                };
                draft.add_stat(stat, param, value);
            }
        }
    }

    fn item_form(&mut self, k: &mut Kit, r: Rect, data: &Data) {
        let Some(draft) = self.draft.as_mut() else {
            k.frame(r, PANE, BORDER);
            k.label_as(rect(r.x, r.y + r.h * 0.4, r.w, LINE), "Choose an item on the left.", SIZE, MUTED, HAlign::Center);
            return;
        };
        let Some(base) = draft.base(data).cloned() else {
            k.label(rect(r.x, r.y, r.w, LINE), "This item is not in the tables.", BAD);
            return;
        };
        let mut y = r.y;
        let before = self.picking;
        let mut picking = before;
        k.title(rect(r.x, y, r.w, 56.0), if draft.target.is_some() { "CHANGE THIS ITEM" } else { "NEW ITEM" });
        y += 64.0;
        // Base and its better or plainer versions.
        let tiers: Vec<_> = base.tiers.iter().filter(|t| !t.is_empty()).filter_map(|t| data.bases.get(t)).collect();
        if tiers.len() > 1 {
            let labels: Vec<_> = tiers.iter().map(|b| b.name.as_str()).collect();
            let (chosen, h) = k.chips("tier", r.x, y, r.w, &labels, |i| tiers[i].code == base.code);
            if let Some(i) = chosen {
                draft.set("code", tiers[i].code.clone());
            }
            y += h + 10.0;
        } else {
            k.label(rect(r.x, y, r.w, LINE), &base.name, TEXT);
            y += LINE + 6.0;
        }
        if base.compact {
            k.label(rect(r.x, y, r.w, LINE), "A simple item without quality, stats or sockets.", MUTED);
            return;
        }
        let quality = draft.quality().to_string();
        let (chosen, h) = k.chips("quality", r.x, y, r.w, &QUALITIES, |i| QUALITIES[i] == quality);
        if let Some(i) = chosen {
            match QUALITIES[i] {
                q @ ("magic" | "rare" | "crafted") => draft.identify(q, json!({})),
                q => draft.identify("quality", json!(q)),
            }
        }
        y += h + 10.0;
        if draft.replaces() {
            let roll = draft.text("roll").unwrap_or("max").to_string();
            k.label(rect(r.x, y, 170.0, LINE), "Rolls", MUTED);
            let (chosen, h) = k.chips("roll", r.x + 170.0, y, r.w - 170.0, &ROLLS, |i| ROLLS[i] == roll);
            if let Some(i) = chosen {
                draft.set("roll", ROLLS[i]);
            }
            y += h + 10.0;
        }
        // Numbers two by two, only those this item has.
        let armor = data.item_is(&base.code, "armo");
        let worn_out = armor || data.item_is(&base.code, "weap");
        let target = draft.target.clone().filter(|_| !draft.replaces());
        let range = |stat: &str| data.item_range(stat).map_or([0, 0], |r| [r.0.max(0), r.1]);
        let now_ethereal = draft.flag("ethereal").unwrap_or(target.as_ref().is_some_and(|t| t.ethereal));
        let up = |v: i64| if now_ethereal { v * 3 / 2 } else { v };
        let max_sockets = (i64::from(base.size[0] * base.size[1])).min(6) * i64::from(base.gem_sockets > 0);
        let durability = target.as_ref().and_then(|t| t.durability);
        let numbers = [
            (true, "ilvl", "Item level", target.as_ref().and_then(|t| t.level).map_or(99, i64::from), [1, 99], 1),
            (max_sockets > 0, "sockets", "Sockets", draft.sockets(), [0, max_sockets], 1),
            (armor, "defense", "Defense", target.as_ref().and_then(|t| t.defense).unwrap_or(up(base.ac[1])), range("armorclass"), 10),
            (worn_out && !base.no_durability, "max_durability", "Durability", durability.map_or(base.durability, |d| d.1), range("maxdurability"), 5),
            (base.stackable, "quantity", "Quantity", target.as_ref().and_then(|t| t.quantity).unwrap_or(base.max_stack), [0, 511], 10),
        ];
        let half = (r.w - 20.0) * 0.5;
        for (i, (_, key, label, start, range, step)) in numbers.into_iter().filter(|n| n.0).enumerate() {
            let x = r.x + (i % 2) as f32 * (half + 20.0);
            if i > 0 && i % 2 == 0 {
                y += 62.0;
            }
            k.label(rect(x, y, half * 0.45, 54.0), label, MUTED);
            let value = draft.number(key).unwrap_or(start);
            if let Some(next) = k.number(&format!("form/{key}"), rect(x + half * 0.45, y, half * 0.55, 54.0), value, range, step) {
                draft.set(key, next);
                if key == "max_durability" {
                    draft.set("durability", next);
                }
            }
        }
        y += 66.0;
        for (i, (key, label, value)) in [
            ("ethereal", "Ethereal", now_ethereal),
            ("identified", "Identified", draft.flag("identified").unwrap_or(target.as_ref().is_none_or(|t| t.identified))),
        ].into_iter().enumerate() {
            if k.check(key, rect(r.x + i as f32 * 320.0, y, 300.0, LINE), label, value) {
                draft.set(key, !value);
            }
        }
        y += LINE + 10.0;
        // Sockets and runeword.
        if max_sockets > 0 {
            let children = draft.socketed();
            let names: Vec<_> = children.iter().map(|c| format!("{}  x", super::edits::spec_name(c, data))).collect();
            let mut labels: Vec<&str> = names.iter().map(String::as_str).collect();
            if (children.len() as i64) < max_sockets {
                labels.push("+ rune, gem or jewel");
            }
            let word = draft.text("runeword").and_then(|w| data.runeword(w)).map(|w| format!("Runeword: {}", w.name));
            let plain = matches!(quality.as_str(), "normal" | "superior");
            if plain {
                labels.push(word.as_deref().unwrap_or("+ runeword"));
            }
            let adds = (children.len() as i64) < max_sockets;
            let (clicked, h) = k.chips("socket", r.x, y, r.w, &labels, |i| {
                picking == Some(Picking::Socket) && adds && i == names.len() || picking == Some(Picking::Runeword) && plain && i + 1 == labels.len()
            });
            match clicked {
                Some(i) if i < children.len() => {
                    let mut left = children;
                    left.remove(i);
                    draft.set("socketed", left);
                }
                Some(i) if adds && i == names.len() => picking = Some(Picking::Socket),
                Some(_) => picking = Some(Picking::Runeword),
                None => {}
            }
            y += h + 10.0;
        }
        self.picking = picking;
        self.affixes_and_stats(k, rect(r.x, y, r.w, r.bottom() - y), data, &base);
        let picking = std::mem::replace(&mut self.picking, before);
        if picking != self.picking {
            k.w.set("pick", "");
            k.w.focus = Some("pick".into());
        }
        self.picking = picking;
    }

    /// The affixes as cards side by side and the stats, in one list that scrolls.
    fn affixes_and_stats(&mut self, k: &mut Kit, r: Rect, data: &Data, base: &super::data::Base) {
        let Some(draft) = self.draft.as_mut() else { return };
        let mut picking = self.picking;
        let width = k.row_width(r.w);
        let half = (width - 30.0) * 0.5;
        let quality = draft.quality().to_string();
        let mut rows = Vec::new();
        let solved = draft.slots(data);
        if let Some(solved) = &solved {
            let roll = draft.replaces().then(|| draft.text("roll").and_then(|r| Roll::parse(r).ok()).unwrap_or_default());
            let ilvl = draft.level();
            let pairs = if quality == "magic" { 1 } else { 3 };
            for pair in 0..pairs {
                let cards = [pair * 2, pair * 2 + 1].map(|i| Card::new(k, data, base, ilvl, roll, i, solved, half));
                rows.push(FormRow::Cards(cards));
            }
        } else if matches!(quality.as_str(), "magic" | "rare" | "crafted") && draft.knows_stats() {
            rows.push(FormRow::Note(k.wrapped("The server has not told the affixes of this item. Identify it to see them.", width - 28.0)));
        }
        if !draft.knows_stats() {
            let unidentified = draft.target.as_ref().is_some_and(|t| !t.identified);
            let text = if unidentified { "Identify the item to see and change its stats." } else { "The server has not told all stats of this item, so they cannot be changed." };
            rows.push(FormRow::Note(k.wrapped(text, width - 28.0)));
        } else {
            rows.push(FormRow::Title);
        }
        let wide = width * 0.34;
        let stats = if draft.knows_stats() { draft.stats.clone() } else { Vec::new() };
        for stat in &stats {
            rows.push(FormRow::Stat(*stat, k.wrapped(&draft.stat_text(data, *stat), width - wide - 90.0)));
        }
        let heights: Vec<f32> = rows.iter().map(FormRow::height).collect();
        let title = if draft.replaces() { "EXTRA STATS" } else { "STATS" };
        let (mut change, mut remove, mut affix) = (None, None, None);
        k.stack("form", r, &heights, |k, i, row| match &rows[i] {
            FormRow::Cards(cards) => {
                for (side, card) in cards.iter().enumerate() {
                    let at = rect(row.x + 10.0 + side as f32 * (half + 10.0), row.y + 8.0, half, row.h - 8.0);
                    let here = Picking::Affix { prefix: side == 0, slot: card.slot / 2 };
                    match card.draw(k, at, picking == Some(here), quality_color(&quality)) {
                        Some(CardAct::Pick) => picking = Some(here),
                        Some(CardAct::Set(chosen)) => affix = Some((card.slot, chosen)),
                        None => {}
                    }
                }
            }
            FormRow::Note(lines) => k.paragraph(rect(row.x + 14.0, row.y, row.w - 28.0, row.h), lines, SIZE, MUTED),
            FormRow::Title => {
                k.title(rect(row.x + 14.0, row.y + 8.0, row.w - 260.0, 54.0), title);
                if k.chip("stat/add", rect(row.right() - 250.0, row.y + 8.0, 240.0, 54.0), "+ stat", matches!(picking, Some(Picking::Stat | Picking::Parameter { .. })), true) {
                    picking = Some(Picking::Stat);
                }
            }
            FormRow::Stat(stat, lines) => {
                k.fill(row, ROWS[i % 2]);
                k.paragraph(rect(row.x + 14.0, row.y, row.w - wide - 90.0, row.h), lines, SIZE, TEXT);
                let info = data.stats.get(&u32::from(stat.id));
                // Only what the field of this save format holds can be entered.
                let range = info.map_or([stat.value; 2], |s| [s.item_range().0, s.item_range().1]);
                let name = format!("stat/{}/{}", stat.id, stat.param);
                let top = row.y + (row.h - 54.0) * 0.5;
                if let Some(v) = k.number(&name, rect(row.right() - wide - 64.0, top, wide, 54.0), stat.value, range, 1) {
                    change = Some((*stat, v));
                }
                if k.button(&format!("{name}/remove"), rect(row.right() - 58.0, top, 54.0, 54.0), "x", true) {
                    remove = Some(*stat);
                }
            }
        });
        if let Some((stat, v)) = change
            && let Some(s) = draft.stats.iter_mut().find(|s| s.id == stat.id && s.param == stat.param)
        {
            s.value = v;
        }
        if let Some(stat) = remove {
            draft.remove_stat(stat);
        }
        let failed = affix.and_then(|(slot, chosen)| draft.set_affix(data, slot, chosen).err());
        self.picking = picking;
        if let Some(e) = failed {
            self.say(Err(e));
        }
    }

    fn place(&self, data: &Data, draft: &Draft) -> Result<Place, String> {
        Ok(match PLACES[self.place] {
            "inventory" => Place::Page(PAGE_INVENTORY),
            "stash" => Place::Page(PAGE_STASH),
            "cube" => Place::Page(PAGE_CUBE),
            "wear" => {
                let base = draft.base(data).ok_or("choose an item")?;
                // Body locations by the item type's name for them.
                let slots = [("head", 1), ("neck", 2), ("tors", 3), ("rarm", 4), ("larm", 5), ("rrin", 6), ("belt", 8), ("feet", 9), ("glov", 10)];
                let locations: Vec<_> = base.types.iter().filter_map(|t| data.types.get(t)).flat_map(|t| &t.body_locs).collect();
                slots.iter().find(|s| locations.iter().any(|l| *l == s.0)).map(|s| Place::Worn(s.1)).ok_or("this item cannot be worn")?
            }
            _ => Place::Auto,
        })
    }

    fn item_preview(&mut self, k: &mut Kit, r: Rect, data: &Data, snapshot: &Snapshot) {
        let Some(draft) = self.draft.as_ref() else {
            k.frame(r, PANE, BORDER);
            return;
        };
        let key = format!("{}{:?}{:?}", draft.finished(), draft.target.as_ref().map(|t| t.id), data.edition);
        if self.preview.0 != key {
            self.preview = (key, draft.preview(data));
        }
        let buttons = 4.0 * 66.0 + LINE + 20.0;
        let text = rect(r.x, r.y + 64.0, r.w, r.h - 64.0 - buttons);
        // A change is compared with the item as it is, a new item with the one worn in its place.
        let worn = match (&draft.target, draft.base(data)) {
            (Some(t), _) => Some(t.clone()),
            (None, Some(base)) => {
                let same = |i: &view::Item| matches!(i.place, Place::Worn(l) if l <= 10) && base.types.iter().any(|t| !t.is_empty() && data.types.get(t).is_some_and(|t| {
                    let other = data.bases.get(&i.code).and_then(|b| data.types.get(&b.types[0]));
                    !t.body_locs[0].is_empty() && other.is_some_and(|o| o.body_locs[0] == t.body_locs[0])
                }));
                view::items(snapshot).into_iter().find(same)
            }
            _ => None,
        };
        let mut lines: Vec<(String, Color)> = Vec::new();
        match &self.preview.1 {
            Err(e) => {
                k.title(rect(r.x, r.y, r.w, 56.0), "NOT POSSIBLE");
                lines.extend(k.wrapped(e, text.w - 90.0).into_iter().map(|l| (l, BAD)));
            }
            Ok(p) => {
                k.label_as(rect(r.x, r.y, r.w, 56.0), &p.name, 42.0, quality_color(&p.quality), HAlign::Left);
                if p.name != p.base {
                    lines.push((p.base.clone(), MUTED));
                }
                let before = worn.as_ref().map(|w| view::lines(data, w)).unwrap_or_default();
                for l in &p.lines {
                    let new = worn.is_some() && !before.contains(l);
                    lines.extend(k.wrapped(l, text.w - 90.0).into_iter().map(|t| (t, if new { GOOD } else { TEXT })));
                }
                if let Some(worn) = &worn {
                    let lost: Vec<_> = before.iter().filter(|l| !p.lines.contains(l)).collect();
                    if !lost.is_empty() {
                        lines.push((String::new(), TEXT));
                        lines.push((if draft.target.is_some() { "Before:".into() } else { format!("Instead of {}:", worn.name) }, MUTED));
                        lines.extend(lost.iter().flat_map(|l| k.wrapped(l, text.w - 90.0)).map(|t| (t, BAD)));
                    }
                }
                for note in &p.notes {
                    lines.extend(k.wrapped(&format!("Note: {note}"), text.w - 90.0).into_iter().map(|l| (l, GOLD)));
                }
            }
        }
        k.lines("preview", text, &lines);
        let ready = self.preview.1.is_ok();
        let mut y = text.bottom() + 12.0;
        let (chosen, _) = k.chips("place", r.x, y, r.w, &PLACES, |i| i == self.place);
        y += LINE + 12.0;
        let half = (r.w - 10.0) * 0.5;
        let place = self.place(data, draft);
        if let Some(target) = draft.target.clone() {
            if k.button("do/change", rect(r.x, y, r.w, 58.0), "Change the item", ready && draft.changed()) {
                match draft.edit(Place::Auto) {
                    Ok(edit) => self.queue(edit),
                    Err(e) => self.say(Err(e)),
                }
            }
            y += 66.0;
            if k.button("do/copy", rect(r.x, y, half, 58.0), "Copy it", true) {
                match &place {
                    Ok(place) => self.queue(Edit::Copy { target: target.target(), place: *place }),
                    Err(e) => self.say(Err(e.clone())),
                }
            }
            if k.button("do/delete", rect(r.x + half + 10.0, y, half, 58.0), "Delete it", true) {
                self.queue(Edit::Delete { target: target.target() });
            }
        } else {
            if k.button("do/create", rect(r.x, y, r.w, 58.0), "Create with these values", ready) {
                match place.clone().and_then(|place| draft.edit(place)) {
                    Ok(edit) => self.queue(edit),
                    Err(e) => self.say(Err(e)),
                }
            }
            y += 66.0;
            let spec = draft.finished();
            let simple = ready && tools::droppable(data, &spec).is_some();
            let can_drop = simple && self.commands().has("spawn-item");
            let label = if can_drop { "Drop one now, random rolls" } else if simple { "Dropping it now needs DevTools" } else { "Exact items come with the next game" };
            if k.button("do/drop", rect(r.x, y, r.w, 58.0), label, can_drop) {
                self.run("create_item", json!({ "item": spec, "when": "now" }), "Dropped next to the hero");
            }
        }
        y += 66.0;
        if k.button("do/ask", rect(r.x, y, r.w, 58.0), "Ask Clanker about it", ready)
            && let Ok(p) = &self.preview.1
        {
            let kind = if p.name == p.base { String::new() } else { format!(" ({})", p.base) };
            self.ask("item", &[("item", format!("{}{kind}: {}", p.name, p.lines.join("; ")))]);
        }
        if let Some(i) = chosen {
            self.place = i;
        }
    }

    // Hero.

    fn load_hero(&mut self, data: &Data, s: &Snapshot) {
        let attribute = |id: u16| s.hud.attributes.get(&id).map_or(0, |v| i64::from(*v));
        let values = vec![
            ("level", attribute(12)), ("strength", attribute(0)), ("dexterity", attribute(2)), ("vitality", attribute(3)), ("energy", attribute(1)),
            ("stat_points", attribute(4)), ("skill_points", attribute(5)), ("gold", s.gold.map_or(0, i64::from)),
        ];
        let rank = |id: u32| s.skills.iter().flat_map(|k| &k.ranks).find(|r| u32::from(r.0) == id).map_or(0, |r| i64::from(r.1));
        let skills = s.hud.class.map(|c| class_skills(data, c)).unwrap_or_default();
        self.hero = HeroForm {
            start: values.clone(), values, skills: skills.into_iter().map(|id| (id, rank(id), rank(id))).collect(),
            character: hub().hosted().map(|h| h.character).unwrap_or_default(),
        };
        self.builds = super::builds_of(&self.hero.character);
    }

    fn hero(&mut self, k: &mut Kit, r: Rect, data: &Data, s: &Snapshot) {
        let character = hub().hosted().map(|h| h.character).unwrap_or_default();
        if self.hero.start.is_empty() || self.hero.character != character {
            self.load_hero(data, s);
        }
        let third = (r.w - 40.0) / 3.0;
        // Values.
        let mut y = r.y;
        k.title(rect(r.x, y, third, 56.0), "VALUES");
        y += 64.0;
        let stat_ids = [("strength", 0), ("dexterity", 2), ("vitality", 3), ("energy", 1), ("stat_points", 4), ("skill_points", 5), ("gold", 14)];
        for (key, value) in &mut self.hero.values {
            // The save's field widths are the limit; they differ between the 1.14d and the 3.4 format.
            let top = if *key == "level" { 99 } else { stat_ids.iter().find(|s| s.0 == *key).map_or(0, |s| data.hero_limit(s.1)) };
            k.label(rect(r.x, y, third * 0.45, 54.0), &key.replace('_', " "), TEXT);
            let step = if *key == "gold" { 10_000 } else { 1 };
            let low = i64::from(!key.contains("points") && *key != "gold");
            if let Some(v) = k.number(&format!("hero/{key}"), rect(r.x + third * 0.45, y, third * 0.55, 54.0), *value, [low, top], step) {
                *value = v;
            }
            y += 62.0;
        }
        let mut changes = serde_json::Map::new();
        for ((key, old), (_, new)) in self.hero.start.iter().zip(&self.hero.values) {
            if old != new {
                changes.insert((*key).into(), json!(new));
            }
        }
        let skills: serde_json::Map<_, _> = self.hero.skills.iter().filter(|s| s.1 != s.2).map(|s| (s.0.to_string(), json!(s.2))).collect();
        if !skills.is_empty() {
            changes.insert("skills".into(), skills.into());
        }
        let half = (third - 10.0) * 0.5;
        if k.button("hero/apply", rect(r.x, y, half, 58.0), "Change the hero", !changes.is_empty()) {
            self.queue(Edit::Hero(changes.into()));
        }
        if k.button("hero/reload", rect(r.x + half + 10.0, y, half, 58.0), "Reset the form", true) {
            self.load_hero(data, s);
        }
        y += 66.0;
        if k.button("hero/stats", rect(r.x, y, half, 58.0), "Free all stats", true) {
            self.queue(Edit::Hero(json!({ "reset_stats": true })));
        }
        if k.button("hero/skills", rect(r.x + half + 10.0, y, half, 58.0), "Free all skills", true) {
            self.queue(Edit::Hero(json!({ "reset_skills": true })));
        }
        y += 84.0;
        k.title(rect(r.x, y, third, 56.0), if self.commands().has("heal") { "RIGHT NOW" } else { "RIGHT NOW, WITH DEVTOOLS" });
        y += 64.0;
        let now = [("Heal", "heal", json!({})), ("Respec", "respec", json!({})), ("God mode on", "god", json!({ "on": true })), ("God mode off", "god", json!({ "on": false }))];
        for (i, (label, op, arguments)) in now.into_iter().enumerate() {
            let x = r.x + (i % 2) as f32 * (half + 10.0);
            if k.button(&format!("hero/now/{i}"), rect(x, y + (i / 2) as f32 * 66.0, half, 58.0), label, self.commands().has(op)) {
                self.command(op, arguments, "Done");
            }
        }
        y += 2.0 * 66.0 + 18.0;
        k.title(rect(r.x, y, third, 56.0), "ASK CLANKER");
        y += 64.0;
        for (i, (label, prompt)) in [("Check my hero", "hero-check"), ("Plan a build", "build-plan")].into_iter().enumerate() {
            if k.button(&format!("hero/ask/{prompt}"), rect(r.x + i as f32 * (half + 10.0), y, half, 58.0), label, true) {
                self.ask(prompt, &[]);
            }
        }
        // Skills.
        let x = r.x + third + 20.0;
        k.title(rect(x, r.y, third, 56.0), "SKILL POINTS");
        let skills = &mut self.hero.skills;
        let rows: Vec<_> = skills.clone();
        let mut change = None;
        k.list("skills", rect(x, r.y + 64.0, third, r.h - 64.0), 62.0, rows.len(), |k, i, row| {
            let (id, _, points) = rows[i];
            k.fill(row, ROWS[i % 2]);
            let Some(skill) = data.skills.get(&id) else { return };
            k.label(rect(row.x + 14.0, row.y, row.w * 0.58, row.h), &skill.name, if points > 0 { LIGHT } else { TEXT });
            if let Some(v) = k.number(&format!("skill/{id}"), rect(row.right() - row.w * 0.36, row.y + 4.0, row.w * 0.35, 54.0), points, [0, skill.max_level.max(1)], 1) {
                change = Some((i, v));
            }
        });
        if let Some((i, v)) = change {
            skills[i].2 = v;
        }
        // Speeds, resistances and builds.
        let x = r.x + 2.0 * (third + 20.0);
        k.title(rect(x, r.y, third, 56.0), "SPEEDS AND RESISTANCES");
        let mut lines: Vec<(String, Color)> = view::speeds(data, s).into_iter().map(|(speed, bonus, frames, next)| {
            let next = next.map_or(" (fastest)".into(), |(bonus, frames)| format!(", {frames} at {bonus}%"));
            (format!("{} {bonus}: {} frames{next}", speed.label(), frames.unwrap_or(0)), TEXT)
        }).collect();
        for (name, value) in ["Fire", "Cold", "Lightning", "Poison"].into_iter().zip(view::resistances(s)) {
            if let Some(v) = value {
                lines.push((format!("{name} resistance {v} (before the cap)"), if v < 75 { BAD } else { GOOD }));
            }
        }
        k.lines("speeds", rect(x, r.y + 64.0, third, 420.0), &lines);
        let mut y = r.y + 510.0;
        k.title(rect(x, y, third, 56.0), "STORED BUILDS");
        y += 64.0;
        k.field("build", rect(x, y, third - 190.0, 56.0), "Name of the build");
        let named = k.submitted("build");
        if (k.button("build/store", rect(x + third - 180.0, y, 180.0, 56.0), "Store", true) || named) && !k.w.value("build").trim().is_empty() {
            match super::build_name(k.w.value("build")) {
                Ok(name) => self.queue(Edit::SaveBuild(name)),
                Err(e) => self.say(Err(e)),
            }
        }
        y += 68.0;
        let builds = self.builds.clone();
        let mut load = None;
        k.list("builds", rect(x, y, third, r.bottom() - y), 62.0, builds.len(), |k, i, row| {
            if k.row(&format!("build/{i}"), row, i, &builds[i], "click to load", TEXT, false) {
                load = Some(i);
            }
        });
        if let Some(i) = load {
            self.queue(Edit::LoadBuild(builds[i].clone()));
        }
    }

    // Monsters and areas.

    fn monsters(&mut self, k: &mut Kit, r: Rect, data: &Data, s: &Snapshot) {
        let left = r.w * 0.40;
        let (chosen, _) = k.chips("monster/kind", r.x, r.y, left, &["Monsters", "Areas"], |i| (i == 1) == self.areas);
        if let Some(i) = chosen {
            self.areas = i == 1;
        }
        k.field("monster/search", rect(r.x, r.y + 60.0, left, 56.0), "Search");
        let query = k.w.value("monster/search").to_string();
        let kind = if self.areas { Kind::Level } else { Kind::Monster };
        self.find(format!("{kind:?}/{query}/{}", data.edition), || kb::search(data, &query, Some(kind), usize::MAX));
        let current = if self.areas { self.level } else { self.monster };
        let hits = &self.found.hits;
        let mut picked = None;
        k.list("monsters", rect(r.x, r.y + 128.0, left, r.h - 128.0), 62.0, hits.len(), |k, i, row| {
            if k.row(&format!("monster/{i}"), row, i, &hits[i].name, &hits[i].note, TEXT, current.is_some_and(|c| c.to_string() == hits[i].key)) {
                picked = Some(i);
            }
        });
        if let Some(i) = picked {
            let id = self.found.hits[i].key.parse().ok();
            if self.areas { self.level = id } else { self.monster = id }
        }
        let x = r.x + left + 30.0;
        let w = r.right() - x;
        const HINT: &str = "Travel, spawn and kill need the DevTools mod in a game that you host.";
        let mut y = r.y;
        if self.areas {
            let Some(level) = self.level.and_then(|id| data.levels.iter().find(|l| l.id == id)) else {
                k.label(rect(x, y, w, LINE), "Choose an area to go there.", MUTED);
                return;
            };
            k.title(rect(x, y, w, 56.0), &level.name);
            k.label(rect(x, y + 64.0, w, LINE), &format!("Act {}, monster level {} / {} / {}", level.act, level.monster_level[0], level.monster_level[1], level.monster_level[2]), TEXT);
            if k.button("travel", rect(x, y + 130.0, 420.0, 58.0), "Go there", self.commands().has("warp")) {
                self.command("travel", json!({ "area": level.id.to_string() }), "Arrived");
            }
            if !self.commands().has("warp") {
                k.label(rect(x, y + 200.0, w, LINE), HINT, MUTED);
            }
            return;
        }
        if let Some(m) = self.monster.and_then(|id| data.monsters.iter().find(|m| m.id == id)) {
            k.title(rect(x, y, w, 56.0), &m.name);
            y += 64.0;
            k.label(rect(x, y, 300.0, 54.0), "Players", MUTED);
            if let Some(v) = k.number("monster/players", rect(x + 300.0, y, 360.0, 54.0), self.players, [1, 8], 1) {
                self.players = v;
            }
            y += 70.0;
            // In nightmare and hell a monster has the level of its area, a boss its own.
            let area = s.hero_level.or(s.world_level).and_then(|l| data.levels.iter().find(|x| x.id == u32::from(l)));
            let dps = self.game().log(|log| log.fight.parts.map(|p| p / log.fight.seconds.max(1.0))).unwrap_or_default();
            let columns = [0.0, 0.13, 0.24, 0.44, 0.535, 0.63, 0.725, 0.82, 0.91];
            let table = |k: &mut Kit, y: f32, cells: &[(String, Color)]| {
                for (i, (text, color)) in cells.iter().enumerate() {
                    let next = columns.get(i + 1).copied().unwrap_or(1.0);
                    k.label_as(rect(x + columns[i] * w, y, (next - columns[i]) * w - 10.0, LINE), text, 30.0, *color, HAlign::Left);
                }
            };
            let mut head: Vec<_> = ["", "Level", "Life"].map(|t| (t.to_string(), MUTED)).into();
            head.extend(ELEMENTS.iter().enumerate().map(|(i, e)| ((*e).to_string(), element_color(i))));
            table(k, y, &head);
            y += LINE;
            let mut kill = Vec::new();
            for (d, name) in DIFFICULTIES.iter().enumerate() {
                let level = if d == 0 || m.boss { m.level[d] } else { area.map(|a| a.monster_level[d]).filter(|l| *l > 0).unwrap_or(m.level[d]) };
                let life = monster_life(data, m, d, Some(level), self.players);
                let mut cells = vec![((*name).to_string(), TEXT), (level.to_string(), TEXT), (life.map_or("?".into(), |[a, b]| if a == b { thousands(a) } else { format!("{} to {}", thousands(a), thousands(b)) }), TEXT)];
                cells.extend(m.resist[d].iter().map(|v| (v.to_string(), if *v >= 100 { BAD } else if *v > 0 { GOLD } else { TEXT })));
                k.fill(rect(x, y, w, LINE), ROWS[d % 2]);
                table(k, y, &cells);
                y += LINE;
                if let Some(seconds) = life.and_then(|l| time_to_kill(l[1], m.resist[d], dps)) {
                    kill.push(format!("{name} {seconds:.1} s"));
                }
            }
            y += 10.0;
            let text = if kill.is_empty() { "Hit something and this shows how long this monster takes.".into() } else { format!("At the last fight's damage: {}", kill.join(", ")) };
            k.label(rect(x, y, w, LINE), &text, MUTED);
            y += 74.0;
            let third = (w - 40.0) / 3.0;
            for (i, (label, value, top)) in [("Count", &mut self.count, 40), ("Distance", &mut self.distance, 20)].into_iter().enumerate() {
                let at = x + i as f32 * (third + 20.0);
                k.label(rect(at, y, third * 0.4, 54.0), label, MUTED);
                if let Some(v) = k.number(&format!("monster/{label}"), rect(at + third * 0.4, y, third * 0.6, 54.0), *value, [1, top], 1) {
                    *value = v;
                }
            }
            y += 70.0;
            let body = json!({ "monster": m.id.to_string(), "count": self.count, "distance": self.distance });
            if k.button("monster/spawn", rect(x, y, third, 58.0), "Spawn", self.commands().has("spawn-monster")) {
                self.command("spawn_monsters", body.clone(), "Spawned");
            }
            if k.button("monster/corpses", rect(x + third + 20.0, y, third, 58.0), "Spawn corpses", self.commands().has("spawn-corpse")) {
                let mut body = body;
                body["corpses"] = json!(true);
                self.command("spawn_monsters", body, "Spawned");
            }
        } else {
            k.label(rect(x, y, w, LINE), "Choose a monster to see its life and resistances and to spawn it.", MUTED);
        }
        if !self.commands().has("killall") {
            k.label(rect(x, r.bottom() - 120.0, w, LINE), HINT, MUTED);
        }
        if k.button("monster/kill", rect(x, r.bottom() - 60.0, 560.0, 58.0), "Kill all monsters nearby", self.commands().has("killall")) {
            self.command("killall", json!({}), "Killed");
        }
    }

    // Damage.

    fn damage(&mut self, k: &mut Kit, r: Rect, data: &Data) {
        let name = |class: i32| u32::try_from(class).ok().and_then(|c| data.monsters.iter().find(|m| m.id == c)).map_or_else(|| "unknown".to_string(), |m| m.name.clone());
        let half = (r.w - 30.0) * 0.5;
        let (fight, session, entries) = self.game().log(|log| {
            let entries: Vec<_> = log.entries.iter().rev().take(400).map(|e| match e.message {
                Message::Hit(h) => {
                    let strongest = (0..6).max_by_key(|i| h.parts[*i]).unwrap_or(0);
                    let parts: Vec<_> = h.parts.iter().enumerate().filter(|p| *p.1 > 0).map(|(i, p)| format!("{} {}", ELEMENTS[i], p / 256)).collect();
                    let victim = if h.victim_kind == UNIT_MONSTER { Some(h.victim_class) } else { None };
                    (e.at.as_secs_f64(), victim, h.total / 256, parts.join(", "), strongest)
                }
                Message::Kill { victim_class, .. } => (e.at.as_secs_f64(), Some(victim_class), -1, String::new(), 0),
            }).collect();
            (log.fight.clone(), log.session.clone(), entries)
        }).unwrap_or_default();
        let mut y = r.y;
        for (title, f) in [("LAST FIGHT", &fight), ("SESSION", &session)] {
            k.title(rect(r.x, y, half, 56.0), title);
            y += 60.0;
            y = Self::fight(k, rect(r.x, y, half, 0.0), f) + 24.0;
        }
        let mut victims: Vec<_> = session.by_victim.iter().collect();
        victims.sort_by(|a, b| b.1.total_cmp(a.1));
        let rows: Vec<_> = victims.into_iter().map(|(c, d)| (format!("{}: {}", name(*c), thousands(d.round() as i64)), TEXT)).collect();
        k.lines("victims", rect(r.x, y, half, (r.bottom() - 136.0 - y).max(0.0)), &rows);
        if k.button("damage/ask", rect(r.x, r.bottom() - 124.0, half, 58.0), "Ask Clanker to explain my damage", fight.hits > 0) {
            self.ask("damage", &[]);
        }
        let third = (half - 20.0) / 3.0;
        if k.button("damage/reset", rect(r.x, r.bottom() - 58.0, third, 58.0), "Start again", true) {
            if let Err(e) = self.game().log(Log::clear) {
                self.say(Err(e));
            }
        }
        if k.button("damage/export", rect(r.x + third + 10.0, r.bottom() - 58.0, third, 58.0), "Write CSV", true) {
            self.say(tools::export_log(&self.game()).map(|p| format!("Written: {p}")));
        }
        let settings = hub().settings();
        if k.check("damage/numbers", rect(r.x + 2.0 * (third + 10.0), r.bottom() - 58.0, third, 58.0), "Numbers in the world", settings.numbers) {
            hub().change_settings(|s| s.numbers = !s.numbers);
        }
        let x = r.x + half + 30.0;
        k.title(rect(x, r.y, half, 56.0), "LOG");
        k.list("log", rect(x, r.y + 60.0, half, r.h - 60.0), LINE, entries.len(), |k, i, row| {
            let (at, victim, total, parts, strongest) = &entries[i];
            k.fill(row, ROWS[i % 2]);
            k.label_as(rect(row.x + 10.0, row.y, 130.0, row.h), &format!("{at:.1} s"), 28.0, MUTED, HAlign::Left);
            let who = victim.map_or("You".to_string(), &name);
            k.label_as(rect(row.x + 150.0, row.y, row.w * 0.33, row.h), &who, 30.0, if victim.is_none() { BAD } else { TEXT }, HAlign::Left);
            let (text, color) = if *total < 0 { ("killed".to_string(), GOLD) } else { (format!("{}  ({parts})", thousands((*total).into())), element_color(*strongest)) };
            k.label_as(rect(row.x + 160.0 + row.w * 0.33, row.y, row.w * 0.67 - 170.0, row.h), &text, 30.0, color, HAlign::Left);
        });
    }

    /// A fight's numbers and its bar of elements. Returns the lower end.
    fn fight(k: &mut Kit, r: Rect, f: &Fight) -> f32 {
        let line = format!("{} damage, {} per second, {} hits, {} kills", thousands(f.total.round() as i64), thousands(f.dps().round() as i64), f.hits, f.kills);
        k.label(rect(r.x, r.y, r.w, LINE), &line, LIGHT);
        k.label(rect(r.x, r.y + LINE, r.w, LINE), &format!("Biggest hit {}, taken {}, {:.1} seconds", thousands(f.biggest.round() as i64), thousands(f.taken.round() as i64), f.seconds), TEXT);
        let mut y = r.y + 2.0 * LINE + 6.0;
        k.fill(rect(r.x, y, r.w, 30.0), ROWS[1]);
        let sum: f64 = f.parts.iter().sum();
        let mut x = r.x;
        let mut words = Vec::new();
        for (i, part) in f.parts.iter().enumerate().filter(|p| *p.1 > 0.0 && sum > 0.0) {
            let w = (part / sum) as f32 * r.w;
            k.fill(rect(x, y, w, 30.0), element_color(i));
            x += w;
            words.push(format!("{} {:.0}%", ELEMENTS[i], part / sum * 100.0));
        }
        y += 34.0;
        k.label_as(rect(r.x, y, r.w, 40.0), &words.join(", "), 28.0, MUTED, HAlign::Left);
        y + 40.0
    }

    // Settings.

    fn settings(&mut self, k: &mut Kit, r: Rect) {
        let s = hub().settings();
        let half = (r.w - 60.0) * 0.5;
        let mut y = r.y;
        k.title(rect(r.x, y, half, 56.0), "EDITOR");
        y += 64.0;
        for (id, text) in [("open", "Open this window"), ("edit-item", "Open the item under the cursor")] {
            k.label(rect(r.x, y, half * 0.6, 58.0), text, TEXT);
            k.label(rect(r.x + half * 0.6, y, half * 0.4, 58.0), hotkeys::label(super::MOD_ID, id).as_deref().unwrap_or("No key"), LIGHT);
            y += 54.0;
        }
        k.label(rect(r.x, y, half, 44.0), "Change it in Options > Controls.", MUTED);
        y += 58.0;
        for (key, label, value) in [("numbers", "Damage numbers in the world", s.numbers), ("meter", "Damage meter on the screen", s.meter)] {
            if k.check(&format!("set/{key}"), rect(r.x, y, half, LINE), label, value) {
                hub().change_settings(|s| match key {
                    "numbers" => s.numbers = !s.numbers,
                    _ => s.meter = !s.meter,
                });
            }
            y += LINE + 10.0;
        }
        y += 20.0;
        k.label(rect(r.x, y, half, LINE), &hotkeys::label(crate::mods::clanker::MOD_ID, "open").map_or_else(|| "Clanker has its own window and settings.".to_string(), |key| format!("Clanker has its own window and settings: {key}")), MUTED);
        y += LINE + 16.0;
        if hub().hosted().is_some_and(|h| h.edition == LEGACY) {
            k.label(rect(r.x, y, half, LINE), "This character has a 1.14d save: its smaller limits are used.", GOLD);
        }
    }
}

#[cfg(test)]
#[path = "installed_tests.rs"]
mod installed_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_goes_back_one_step_at_a_time() {
        let mut p = Panel::default();
        p.show(Tab::Items);
        p.picking = Some(Picking::Stat);
        p.widgets.focus = Some("pick".into());
        p.key(Key::Escape);
        assert!(p.widgets.focus.is_none() && p.picking.is_some());
        p.key(Key::Escape);
        assert!(p.picking.is_none() && p.is_open());
        p.key(Key::Escape);
        assert!(!p.is_open());
    }

    #[test]
    fn typing_goes_to_the_field_with_the_focus() {
        let mut p = Panel::default();
        p.typed("lost");
        p.widgets.focus = Some("search".into());
        p.typed("harle\u{8}quin crest");
        p.key(Key::Backspace { word: true });
        assert_eq!(p.widgets.value("search"), "harlequin ");
    }

    #[test]
    fn numbers_are_grouped() {
        assert_eq!([0, 999, 1000, 1_234_567, -1500].map(thousands), ["0", "999", "1 000", "1 234 567", "-1 500"]);
    }
}
