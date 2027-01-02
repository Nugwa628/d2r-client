//! Voice input: turns a recording into words, shows them while they are spoken, puts misheard names right and
//! hands them to Clanker.

use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use super::ai::{Ask, Clanker, Codex, clanker};
use super::chat::{Chat, Speaker, Ticket, chat};
use super::extensions::extensions;
use super::names::{self, Names, Piece};
use super::settings::{Provider, Settings, Speech};
use super::voice::{Recording, Sound};
use super::whisper;

/// Without speech for this long the recognizer's processes end and free their memory.
const IDLE: Duration = Duration::from_secs(600);
/// Whisper reads at most 224 tokens of context, and names take about one token for three letters.
const WHISPER_NAMES: usize = 560;
const CODEX_NAMES: usize = 4_000;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Idle,
    Listening,
    /// The key is released; the last words are being written.
    Writing,
    /// The words wait for the player's Enter.
    Check,
}

/// What the window shows of the voice input.
#[derive(Clone, Debug, Default)]
pub struct View {
    pub phase: Phase,
    pub words: Vec<Piece>,
    /// What the recognizer is busy with before it can write.
    pub note: String,
    /// The words as the player edits them before sending.
    pub edited: String,
    /// The last finished recording.
    pub last: Vec<Piece>,
}

struct Talk {
    number: u64,
    /// The conversation the words are for.
    ticket: Ticket,
    sound: Arc<Sound>,
    /// Only shown, not sent.
    trial: bool,
}

enum Message {
    Talk(Talk),
    Renew,
}

/// What is shown, and the recording that may change it.
#[derive(Default)]
struct Shown {
    view: View,
    number: u64,
}

pub struct Voice {
    chat: &'static Chat,
    clanker: &'static Clanker,
    talks: Mutex<Sender<Message>>,
    view: Mutex<Shown>,
    recording: Mutex<Option<Recording>>,
}

pub fn voice() -> &'static Voice {
    static VOICE: OnceLock<&'static Voice> = OnceLock::new();
    VOICE.get_or_init(|| {
        let mut tools = Recognizers::default();
        Voice::new(chat(), clanker(), move |me, talk| match talk {
            Some(talk) => recognize(me, &mut tools, talk),
            None => {
                tools = Recognizers::default();
                Ok(())
            }
        })
    })
}

impl Voice {
    /// `recognize` turns a recording into words. Without a recording it gives back what it holds.
    fn new(chat: &'static Chat, clanker: &'static Clanker, recognize: impl FnMut(&Voice, Option<&Talk>) -> Result<(), String> + Send + 'static) -> &'static Self {
        let (tx, rx) = channel();
        let me: &'static Self = Box::leak(Box::new(Self { chat, clanker, talks: Mutex::new(tx), view: Mutex::default(), recording: Mutex::new(None) }));
        if let Err(e) = std::thread::Builder::new().name("clanker speech".into()).spawn(move || me.work(&rx, recognize)) {
            chat.line(Speaker::Problem, format!("Voice input cannot start: {e}"));
        }
        me
    }

    fn lock(&self) -> MutexGuard<'_, Shown> {
        self.view.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn held(&self) -> MutexGuard<'_, Option<Recording>> {
        self.recording.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, message: Message) -> bool {
        self.talks.lock().unwrap_or_else(|e| e.into_inner()).send(message).is_ok()
    }

    pub fn view(&self) -> View {
        self.lock().view.clone()
    }

    pub fn phase(&self) -> Phase {
        self.lock().view.phase
    }

    /// The voice key went down. A `trial` only shows the words. Nothing is recorded while the mod is off. Returns the
    /// number of the recording.
    pub fn begin(&self, record: impl FnOnce() -> Result<Recording, String>, trial: bool) -> Option<u64> {
        // Held until the recording can be found here, so that `cancel` never misses it.
        let mut held = self.held();
        let (ticket, _) = self.chat.entry()?;
        let number = {
            let mut s = self.lock();
            if matches!(s.view.phase, Phase::Listening | Phase::Writing) {
                return None;
            }
            s.view = View { phase: Phase::Listening, last: std::mem::take(&mut s.view.last), ..Default::default() };
            s.number += 1;
            s.number
        };
        let started = record().and_then(|r| {
            let sent = self.send(Message::Talk(Talk { number, ticket, sound: r.sound.clone(), trial }));
            *held = Some(r);
            if sent { Ok(()) } else { Err("Voice input has ended.".into()) }
        });
        if let Err(e) = started {
            *held = None;
            self.lock().view.phase = Phase::Idle;
            ticket.line(Speaker::Problem, &e);
            return None;
        }
        Some(number)
    }

    /// This recording goes on.
    pub fn records(&self, number: u64) -> bool {
        self.held().is_some() && self.lock().number == number
    }

    /// The voice key went up that started this recording. A later one goes on.
    pub fn end(&self, number: u64) {
        let mut held = self.held();
        let mut s = self.lock();
        if s.number != number {
            return;
        }
        held.take();
        let v = &mut s.view;
        if v.phase == Phase::Listening {
            v.phase = Phase::Writing;
        }
    }

    /// Ends the recording and drops its words. With `all` the words that wait for the player's Enter go too.
    pub fn cancel(&self, all: bool) {
        let recording = self.held().take();
        if let Some(r) = recording {
            r.sound.cancel();
        }
        let mut s = self.lock();
        if all {
            s.view = View::default();
        } else if matches!(s.view.phase, Phase::Listening | Phase::Writing) {
            s.view = View { last: std::mem::take(&mut s.view.last), ..Default::default() };
        } else {
            return;
        }
        s.number += 1;
    }

    /// The recording has ended by itself: a test file, or the longest time is over.
    pub fn run_out(&self) -> bool {
        self.held().as_ref().is_some_and(|r| r.sound.ended())
    }

    /// Changed settings count from the next recording on.
    pub fn renew(&self) {
        self.send(Message::Renew);
    }

    pub fn typed(&self, text: &str) {
        let v = &mut self.lock().view;
        v.edited.extend(text.chars().filter(|c| !c.is_control()));
    }

    pub fn backspace(&self, word: bool) {
        let v = &mut self.lock().view;
        v.edited.pop();
        while word && v.edited.chars().last().is_some_and(|c| !c.is_whitespace()) {
            v.edited.pop();
        }
    }

    /// Ends the check: sends the words as they stand now, or drops them.
    pub fn decide(&self, send: bool) {
        if send && self.clanker.busy() {
            return;
        }
        let v = {
            let shown = &mut self.lock().view;
            let v = std::mem::take(shown);
            shown.last = v.last.clone();
            v
        };
        if send && v.phase == Phase::Check && !v.edited.trim().is_empty() {
            self.clanker.ask(Ask::Spoken { text: v.edited.trim().into(), heard: heard(&v.words) });
        }
    }

    /// Changes what is shown while the recording is the present one.
    fn change(&self, talk: &Talk, change: impl FnOnce(&mut View)) {
        let mut s = self.lock();
        if s.number == talk.number {
            change(&mut s.view);
        }
    }

    fn show(&self, talk: &Talk, words: Vec<Piece>) {
        self.change(talk, |v| {
            v.note.clear();
            v.words = words;
        });
    }

    fn note(&self, talk: &Talk, text: &str) {
        self.change(talk, |v| v.note = text.into());
    }

    fn work(&self, messages: &Receiver<Message>, mut recognize: impl FnMut(&Self, Option<&Talk>) -> Result<(), String>) {
        loop {
            match messages.recv_timeout(IDLE) {
                Ok(Message::Talk(talk)) => {
                    // It can be cancelled before it gets here.
                    let done = if talk.ticket.valid() { recognize(self, Some(&talk)) } else { Ok(()) };
                    // A recognizer that failed early leaves the key held down.
                    while done.is_err() && !talk.sound.ended() {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                    if let Err(e) = done {
                        talk.ticket.line(Speaker::Problem, &e);
                    }
                    self.change(&talk, |v| if v.phase != Phase::Check {
                        (v.phase, v.note) = (Phase::Idle, String::new());
                        v.words.clear();
                    });
                }
                Ok(Message::Renew) | Err(RecvTimeoutError::Timeout) => drop(recognize(self, None)),
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
    }

    /// Takes the finished words, unless the recording was cancelled meanwhile.
    fn finish(&self, talk: &Talk, check: bool, words: Vec<Piece>) -> Result<(), String> {
        let text = names::joined(&words);
        if !text.chars().any(char::is_alphanumeric) {
            return Err("No words were heard.".into());
        }
        let busy = self.clanker.busy();
        let mut s = self.lock();
        if s.number != talk.number || !talk.ticket.valid() {
            return Ok(());
        }
        let v = &mut s.view;
        v.last = words.clone();
        if talk.trial {
            return Ok(());
        }
        // Words also wait while Clanker still answers.
        if check || busy {
            (v.phase, v.edited, v.words) = (Phase::Check, text, words);
            v.note.clear();
            return Ok(());
        }
        drop(s);
        self.clanker.ask_in(talk.ticket, Ask::Spoken { text, heard: heard(&words) });
        Ok(())
    }
}

/// The recognizer's own words, when the correction changed them.
pub fn heard(words: &[Piece]) -> Option<String> {
    words.iter().any(|p| p.heard.is_some()).then(|| words.iter().map(|p| p.heard.as_deref().unwrap_or(&p.text)).collect::<Vec<_>>().join(" "))
}

#[derive(Default)]
struct Recognizers {
    whisper: Option<whisper::Server>,
    codex: Option<Codex>,
}

fn recognize(me: &Voice, tools: &mut Recognizers, talk: &Talk) -> Result<(), String> {
    let settings = me.chat.settings();
    let (lists, words) = extensions().words();
    let likely = words.likely;
    let known = settings.fix_names.then(|| Names::current(&lists));
    let pieces = |text: &str| match &known {
        Some(k) => k.correct(text),
        None => vec![Piece { text: text.to_string(), heard: None }],
    };
    let mut live = |text: &str| me.show(talk, pieces(text));
    let text = match settings.speech {
        Speech::Whisper => {
            me.note(talk, "Loading the speech model. The first time takes up to a minute.");
            whisper::listen(&mut tools.whisper, &settings, &talk.sound, &format!("Diablo II. {} {}.", words.orders, names::within(&likely, WHISPER_NAMES)), &mut live)?
        }
        Speech::CodexLive => {
            me.note(talk, "Connecting...");
            match codex_live(&mut tools.codex, &settings, talk.ticket, &names::within(&likely, CODEX_NAMES), &talk.sound, &mut live) {
                Ok(text) => text,
                Err(e) => {
                    tools.codex = None;
                    talk.ticket.line(Speaker::Problem, &format!("Live words failed: {e} The recording is sent instead."));
                    return after_release(me, tools, &settings, &likely, talk, &pieces);
                }
            }
        }
        Speech::Codex => return after_release(me, tools, &settings, &likely, talk, &pieces),
    };
    me.finish(talk, settings.check_words, pieces(&text))
}

#[cfg(windows)]
fn codex_live(slot: &mut Option<Codex>, s: &Settings, ticket: Ticket, names: &str, sound: &Sound, live: &mut dyn FnMut(&str)) -> Result<String, String> {
    if slot.is_none() {
        *slot = Some(Codex::start(s, ticket.for_every_talk())?);
    }
    super::realtime::listen(slot.as_mut().expect("started above"), s, names, sound, live)
}

#[cfg(not(windows))]
fn codex_live(_: &mut Option<Codex>, _: &Settings, _: Ticket, _: &str, _: &Sound, _: &mut dyn FnMut(&str)) -> Result<String, String> {
    Err("They are available only on Windows.".into())
}

/// Codex gets the whole recording. Unless the words have to be seen first, its chat model hears it directly.
fn after_release(me: &Voice, tools: &mut Recognizers, s: &Settings, likely: &[String], talk: &Talk, pieces: &dyn Fn(&str) -> Vec<Piece>) -> Result<(), String> {
    me.note(talk, "The words follow when you release the key.");
    while !talk.sound.ended() {
        std::thread::sleep(Duration::from_millis(20));
    }
    let wav = talk.sound.wav()?;
    if s.provider == Provider::Codex && !s.check_words && !talk.trial && !me.clanker.busy() {
        me.clanker.ask_in(talk.ticket, Ask::Voice(wav));
        return Ok(());
    }
    me.note(talk, "Codex writes down the words...");
    if tools.codex.is_none() {
        tools.codex = Some(Codex::start(s, talk.ticket.for_every_talk())?);
    }
    let text = tools.codex.as_mut().expect("started above").transcribe(s, &wav, &names::within(likely, CODEX_NAMES), &|| !talk.ticket.valid());
    if text.is_err() {
        tools.codex = None;
    }
    me.finish(talk, s.check_words, pieces(&text?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::clanker::ai::tests::{Log, launch, mocked, texts, until};
    use std::sync::atomic::{AtomicU64, Ordering};

    /// Counts the starts and stops of a microphone.
    #[derive(Default)]
    struct Microphone {
        starts: AtomicU64,
        stops: AtomicU64,
    }

    impl Microphone {
        fn record(self: &Arc<Self>) -> Result<Recording, String> {
            self.starts.fetch_add(1, Ordering::AcqRel);
            let stop = Stop(self.clone());
            Recording::with(move |_, stopped| {
                let _stop = stop;
                let _ = stopped.recv();
                Ok(())
            })
        }

        fn count(&self) -> (u64, u64) {
            (self.starts.load(Ordering::Acquire), self.stops.load(Ordering::Acquire))
        }
    }

    struct Stop(Arc<Microphone>);

    impl Drop for Stop {
        fn drop(&mut self) {
            self.0.stops.fetch_add(1, Ordering::AcqRel);
        }
    }

    /// Voice input whose recognizer writes `word` and its number when `words` lets it.
    fn recognizing() -> (&'static Voice, Arc<Log>, Arc<Microphone>, Sender<()>, Arc<AtomicU64>) {
        let (clanker, log) = mocked();
        let (words, next) = channel::<()>();
        let begun = Arc::new(AtomicU64::new(0));
        let count = begun.clone();
        let me = Voice::new(clanker.chat(), clanker, move |me, talk| {
            let Some(talk) = talk else { return Ok(()) };
            let n = count.fetch_add(1, Ordering::AcqRel) + 1;
            me.show(talk, vec![Piece { text: "so far".into(), heard: None }]);
            let _ = next.recv();
            me.show(talk, vec![Piece { text: "late".into(), heard: None }]);
            me.finish(talk, false, vec![Piece { text: format!("word {n}"), heard: None }])
        });
        (me, log, Arc::default(), words, begun)
    }

    #[test]
    fn a_mod_that_is_off_never_opens_the_microphone() {
        let (me, log, mic, words, begun) = recognizing();
        me.chat.switch(None);
        assert_eq!(me.begin(|| mic.record(), false), None);
        assert_eq!((mic.count(), me.phase()), ((0, 0), Phase::Idle));
        me.chat.switch(Some(Settings::default()));
        let old = me.begin(|| mic.record(), false).unwrap();
        assert!(me.records(old));
        // The key repeats.
        assert_eq!(me.begin(|| mic.record(), false), None);
        until("the recognizer works", || begun.load(Ordering::Acquire) == 1);
        // The mod is switched off while the key is held and the recognizer is busy.
        me.chat.switch(None);
        me.cancel(true);
        until("the microphone stops", || mic.count() == (1, 1));
        assert!(!me.records(old));
        me.end(old);
        me.cancel(true);
        me.chat.switch(Some(Settings::default()));
        let new = me.begin(|| mic.record(), false).unwrap();
        // The key that started the old recording goes up only now.
        me.end(old);
        assert!(me.records(new) && me.phase() == Phase::Listening && mic.count() == (2, 1));
        // The old words come while the new recording runs.
        words.send(()).unwrap();
        until("the next recording is read", || begun.load(Ordering::Acquire) == 2);
        until("only its words are shown", || me.view().words.first().is_some_and(|w| w.text == "so far"));
        me.end(new);
        words.send(()).unwrap();
        until("the new words are answered", || texts(me.clanker).len() == 2);
        assert_eq!(texts(me.clanker), ["word 2", "answer to word 2"]);
        assert_eq!(log.asked(), [(String::new(), "word 2".to_string())]);
        until("the microphone stops again", || mic.count() == (2, 2));
    }

    #[test]
    fn words_for_an_old_conversation_are_dropped() {
        let (me, log, mic, words, begun) = recognizing();
        let old = me.begin(|| mic.record(), false).unwrap();
        me.end(old);
        until("the recognizer works", || begun.load(Ordering::Acquire) == 1);
        launch(me.clanker, "topic", "hello");
        me.cancel(false);
        assert_eq!(me.phase(), Phase::Idle);
        words.send(()).unwrap();
        let new = me.begin(|| mic.record(), false).unwrap();
        until("the next recording is read", || begun.load(Ordering::Acquire) == 2);
        until("the first message is answered", || !me.clanker.busy());
        me.end(new);
        words.send(()).unwrap();
        until("the words are sent", || log.asked().len() == 2);
        assert_eq!(log.asked(), [("topic".to_string(), "hello".to_string()), ("topic".into(), "word 2".into())]);
    }

    #[test]
    fn a_cancelled_recording_keeps_no_sound() {
        let r = Recording::with(|_, stopped| {
            let _ = stopped.recv();
            Ok(())
        }).unwrap();
        let sound = r.sound.clone();
        sound.cancel();
        drop(r);
        assert!(sound.ended() && sound.seconds() == 0.0);
        assert!(sound.wav().unwrap_err().contains("cancelled") && sound.at_rate(8_000, 0, 1).is_err());
    }

    #[test]
    fn the_words_before_the_correction_are_kept() {
        let plain = Piece { text: "give me a".into(), heard: None };
        assert_eq!(heard(std::slice::from_ref(&plain)), None);
        let fixed = Piece { text: "Tal Rasha".into(), heard: Some("tall russia".into()) };
        assert_eq!(heard(&[plain, fixed]).as_deref(), Some("give me a tall russia"));
    }
}
