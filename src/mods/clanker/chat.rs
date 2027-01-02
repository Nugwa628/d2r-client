//! The state the window, Clanker's programs and other mods share: settings and the conversation.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use super::settings::Settings;
use crate::mods::Origin;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Speaker {
    Player,
    /// The recognizer's own words, where names in them were put right.
    Heard,
    Clanker,
    /// A tool Clanker used.
    Tool,
    Notice,
    Problem,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    pub speaker: Speaker,
    pub text: String,
}

/// What the present conversation is about, when a prompt started it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Topic {
    pub title: String,
    pub instructions: String,
}

enum Draft {
    Direct(String),
    Hook(Topic, String),
}

#[derive(Default)]
struct State {
    settings: Settings,
    lines: VecDeque<Line>,
    /// Lines the game's chat has not shown yet.
    fresh: VecDeque<Line>,
    topic: Option<Topic>,
    /// A message for the input field. The window opens for it.
    draft: Option<Draft>,
    /// Counts how often the mod was switched on or off.
    life: u64,
    /// Counts the conversations.
    talk: u64,
}

/// What work for Clanker belongs to. Its results count only as long as that lasts, so nothing passes from one
/// conversation to the next or over a time in which the mod was off.
#[derive(Clone, Copy)]
pub struct Ticket {
    chat: &'static Chat,
    life: u64,
    /// None for work that serves every conversation.
    talk: Option<u64>,
    /// The game in which it was asked for. A conversation can go on in the next one.
    game: Origin,
}

impl PartialEq for Ticket {
    fn eq(&self, other: &Self) -> bool {
        std::ptr::eq(self.chat, other.chat) && (self.life, self.talk) == (other.life, other.talk)
    }
}

impl Ticket {
    fn holds(self, s: &State) -> bool {
        self.chat.enabled() && self.life == s.life && self.talk.is_none_or(|t| t == s.talk)
    }

    /// What is asked for reaches only this game.
    pub fn game(self) -> Origin {
        self.game
    }

    pub fn valid(self) -> bool {
        self.holds(&self.chat.lock())
    }

    /// For work that goes on in the next conversation, until the mod is switched off.
    pub fn for_every_talk(self) -> Self {
        Self { talk: None, ..self }
    }

    /// Adds a line unless this has ended.
    pub fn line(self, speaker: Speaker, text: &str) {
        let mut s = self.chat.lock();
        if self.holds(&s) {
            s.line(speaker, text);
        }
    }
}

impl State {
    fn start(&mut self, topic: Option<Topic>) {
        self.lines.clear();
        self.topic = topic;
        self.talk += 1;
    }

    fn ticket(&self, chat: &'static Chat) -> Ticket {
        Ticket { chat, life: self.life, talk: Some(self.talk), game: Origin::now() }
    }

    fn line(&mut self, speaker: Speaker, text: &str) {
        let line = Line { speaker, text: drawable(text) };
        if line.text.trim().is_empty() {
            return;
        }
        for lines in [&mut self.lines, &mut self.fresh] {
            if lines.len() >= 400 {
                lines.pop_front();
            }
        }
        self.fresh.push_back(line.clone());
        self.lines.push_back(line);
    }
}

pub struct Chat {
    enabled: AtomicBool,
    state: Mutex<State>,
}

pub fn chat() -> &'static Chat {
    static CHAT: OnceLock<Chat> = OnceLock::new();
    CHAT.get_or_init(Chat::new)
}

impl Chat {
    pub(super) fn new() -> Self {
        Self { enabled: AtomicBool::new(false), state: Mutex::default() }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Relaxed)
    }

    /// Every switch ends the conversation, and nothing of it is left.
    pub fn set_enabled(&self, on: bool) {
        self.switch(on.then(Settings::load));
    }

    pub(super) fn switch(&self, on: Option<Settings>) {
        let s = &mut *self.lock();
        let enabled = on.is_some();
        *s = State { settings: on.unwrap_or_else(|| s.settings.clone()), life: s.life + 1, talk: s.talk + 1, ..State::default() };
        self.enabled.store(enabled, Ordering::Relaxed);
    }

    /// For work in the present conversation, and its topic. None while the mod is off.
    pub fn entry(&'static self) -> Option<(Ticket, Option<Topic>)> {
        let s = self.lock();
        self.enabled().then(|| (s.ticket(self), s.topic.clone()))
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
            self.line(Speaker::Problem, format!("The settings were not saved: {e}"));
        }
    }

    pub fn line(&self, speaker: Speaker, text: impl Into<String>) {
        let mut s = self.lock();
        if self.enabled() {
            s.line(speaker, &text.into());
        }
    }

    pub fn lines(&self) -> Vec<Line> {
        self.lock().lines.iter().cloned().collect()
    }

    pub fn take_fresh(&self) -> Vec<Line> {
        self.lock().fresh.drain(..).collect()
    }

    /// Empties the conversation for the next one. With `show` the window opens with that text in its input field.
    pub fn begin(&'static self, topic: Option<Topic>, show: Option<String>) -> Option<(Ticket, Option<Topic>)> {
        let mut s = self.lock();
        if !self.enabled() {
            return None;
        }
        s.start(topic);
        s.draft = show.map(Draft::Direct);
        Some((s.ticket(self), s.topic.clone()))
    }

    /// Changed settings count from the next message on, which starts a new conversation with the same topic.
    pub fn renew(&self) {
        self.lock().talk += 1;
    }

    pub fn topic(&self) -> Option<Topic> {
        self.lock().topic.clone()
    }

    /// A hook arriving after the frame's exchange must leave the visible input's topic alone.
    pub(super) fn queue_hook(&self, topic: Topic, text: String) -> Result<(), String> {
        let mut s = self.lock();
        if !self.enabled() {
            return Err("the Clanker mod is switched off".into());
        }
        if matches!(s.draft, Some(Draft::Direct(_))) {
            return Err("a selected conversation is still opening".into());
        }
        s.draft = Some(Draft::Hook(topic, text));
        Ok(())
    }

    /// A direct selection changes the topic before the window replaces the old field.
    /// A queued hook leaves the displayed conversation current.
    pub(super) fn input_entry(&'static self) -> Option<(Ticket, Option<Topic>)> {
        let s = self.lock();
        if !self.enabled() || matches!(s.draft, Some(Draft::Direct(_))) {
            return None;
        }
        Some((s.ticket(self), s.topic.clone()))
    }

    /// Take the text and activate its topic under one lock. Direct launches already started.
    pub(super) fn take_draft(&self, ended: impl FnOnce()) -> Option<String> {
        let mut s = self.lock();
        match s.draft.take()? {
            Draft::Direct(text) => Some(text),
            Draft::Hook(topic, text) => {
                s.start(Some(topic));
                drop(s);
                ended();
                Some(text)
            }
        }
    }
}

/// Writes signs the game's fonts do not have with those they have.
fn drawable(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{2192}' | '\u{21D2}' => out += "->",
            '\u{2190}' | '\u{21D0}' => out += "<-",
            '\u{2265}' => out += ">=",
            '\u{2264}' => out += "<=",
            '\u{2248}' => out.push('~'),
            '\u{2212}' | '\u{2011}' => out.push('-'),
            '\u{00A0}' | '\u{202F}' | '\u{2009}' => out.push(' '),
            c => out.push(c),
        }
    }
    // Models mark bold words although they are told not to.
    out.replace("**", "")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_launch_or_switch_supersedes_a_pending_hook() {
        let chat: &'static Chat = Box::leak(Box::new(Chat::new()));
        let queue = || chat.queue_hook(Topic::default(), "proposed".into());
        assert!(queue().is_err());
        chat.switch(Some(Settings::default()));
        queue().unwrap();
        let direct = chat.begin(None, Some(String::new())).unwrap().0;
        assert_eq!(chat.take_draft(|| unreachable!()).as_deref(), Some(""));
        assert!(direct.valid());
        queue().unwrap();
        chat.switch(None);
        chat.switch(Some(Settings::default()));
        assert!(chat.take_draft(|| unreachable!()).is_none());
    }

    #[test]
    fn signs_without_a_glyph_are_written_out() {
        assert_eq!(drawable("15\u{2192}9, \u{2265}\u{00A0}3 \u{2014} ok"), "15->9, >= 3 \u{2014} ok");
        assert_eq!(drawable("Wear **Shako** for 2 * 3"), "Wear Shako for 2 * 3");
    }

    #[test]
    fn a_new_conversation_starts_empty_with_its_topic() {
        let chat: &'static Chat = Box::leak(Box::new(Chat::new()));
        chat.line(Speaker::Player, "nobody is there");
        assert!(chat.begin(None, Some(String::new())).is_none() && chat.take_draft(|| unreachable!()).is_none() && chat.lines().is_empty(), "the mod is off");
        chat.switch(Some(Settings::default()));
        chat.line(Speaker::Player, "hello");
        chat.line(Speaker::Clanker, "  ");
        assert_eq!(chat.lines().len(), 1);
        let old = chat.entry().unwrap().0;
        let (now, topic) = chat.begin(Some(Topic { title: "Farming".into(), instructions: String::new() }), Some("I farm".into())).unwrap();
        assert!(chat.lines().is_empty() && topic == chat.topic());
        assert_eq!(chat.topic().unwrap().title, "Farming");
        assert_eq!(chat.take_fresh().len(), 1, "the game's chat still shows what was said");
        assert_eq!(chat.take_draft(|| unreachable!()).as_deref(), Some("I farm"));
        assert!(chat.take_draft(|| unreachable!()).is_none());
        // What belongs to an old conversation has no voice in the next one.
        old.line(Speaker::Clanker, "late");
        now.line(Speaker::Clanker, "in time");
        assert_eq!(chat.lines().iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["in time"]);
        assert!(old.for_every_talk().valid() && !old.valid() && now.valid());
        for on in [None, Some(Settings::default())] {
            chat.switch(on);
            now.line(Speaker::Clanker, "late");
            assert!(!now.valid() && !now.for_every_talk().valid());
            assert!(chat.lines().is_empty() && chat.take_fresh().is_empty() && chat.topic().is_none());
        }
    }
}
