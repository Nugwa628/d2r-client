//! Clanker's window: the conversation with the prompts of all mods, voice and settings.

use std::collections::HashMap;

use d2r_ui::draw::Rect;
use d2r_ui::text::HAlign;
use d2r_ui::ui::{Input, Ui, UiState};

use super::ai::clanker;
use super::chat::{Speaker, chat};
use super::extensions::extensions;
use super::settings::{Engine, Provider, Settings, Speech};
use super::speech::{Phase, voice};
use super::{names, secret, whisper};
use crate::mods::hotkeys;
use crate::mods::kit::*;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Chat,
    Voice,
    Settings,
}

pub const TABS: [(Tab, &str); 3] = [(Tab::Chat, "Chat"), (Tab::Voice, "Voice"), (Tab::Settings, "Settings")];

#[derive(Default)]
pub struct Panel {
    open: bool,
    tab: Tab,
    widgets: Widgets,
    state: UiState,
    status: Option<(bool, String)>,
    seen_lines: usize,
    /// The chosen row of the model list.
    model: String,
}

impl Panel {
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

    /// Puts a message into the input field for the player to finish.
    pub fn draft(&mut self, text: &str) {
        self.show(Tab::Chat);
        // A pending Enter or mouse press belonged to the previous input.
        self.widgets.submitted = None;
        self.state.clear_overlay_interaction();
        self.widgets.set("ask", text);
        self.widgets.focus = Some("ask".into());
    }

    pub fn close(&mut self) {
        self.open = false;
        self.widgets.focus = None;
        self.state.clear_overlay_interaction();
    }

    pub fn typed(&mut self, text: &str) {
        self.widgets.typed(text);
    }

    pub fn key(&mut self, key: Key) {
        match key {
            Key::Escape if self.widgets.focus.take().is_some() => {}
            Key::Escape => self.close(),
            Key::Enter => self.widgets.submitted = self.widgets.focus.clone(),
            Key::Backspace { word } => self.widgets.backspace(word),
        }
    }

    fn say(&mut self, result: Result<String, String>) {
        self.status = Some(match result {
            Ok(t) => (true, t),
            Err(e) => (false, e),
        });
    }

    pub fn draw(&mut self, ui: &mut Ui<'_>, size: [u32; 2], input: &Input) {
        let (w, h, origin, scale) = window_area(ui, size);
        let mut widgets = std::mem::take(&mut self.widgets);
        let mut k = Kit { ui, w: &mut widgets, origin, scale, pressed: input.pressed };
        let (chosen, close) = k.window(w, h, "CLANKER", &TABS.map(|t| t.1), TABS.iter().position(|t| t.0 == self.tab));
        if let Some(i) = chosen {
            self.tab = TABS[i].0;
            self.status = None;
        }
        if close {
            self.close();
        }
        let body = rect(24.0, 104.0, w - 48.0, h - 104.0 - 96.0);
        match self.tab {
            Tab::Chat => self.chat(&mut k, body),
            Tab::Voice => self.voice(&mut k, body),
            Tab::Settings => self.settings(&mut k, body),
        }
        let footer = rect(24.0, h - 84.0, w - 48.0, 66.0);
        match &self.status {
            Some((ok, text)) => k.label(footer, text, if *ok { GOOD } else { BAD }),
            None => k.label(footer, "Clanker uses your own Codex or Claude Code login and can only use the tools of your mods.", MUTED),
        }
        // Enter belongs to the field that was drawn in this frame.
        k.w.submitted = None;
        self.widgets = widgets;
    }

    // Chat.

    fn chat(&mut self, k: &mut Kit, r: Rect) {
        let settings = chat().settings();
        let busy = clanker().busy();
        let providers = [Provider::Codex, Provider::Claude];
        let labels: Vec<_> = providers.iter().map(|p| p.title()).collect();
        let (chosen, _) = k.chips("provider", r.x, r.y, r.w * 0.4, &labels, |i| providers[i] == settings.provider);
        if let Some(i) = chosen && providers[i] != settings.provider {
            chat().change_settings(|s| s.provider = providers[i]);
            clanker().renew();
        }
        let hint = match hotkeys::label(super::MOD_ID, "talk") {
            Some(key) => format!("Hold {key} and speak. In the chat, start a line with ? to ask."),
            None => "In the chat, start a line with ? to ask.".to_string(),
        };
        k.label_as(rect(r.x + r.w * 0.4, r.y, r.w * 0.6, LINE), &hint, 30.0, MUTED, HAlign::Right);
        let below = rect(r.x, r.y + 66.0, r.w, r.h - 66.0);
        let side = (r.w * 0.28).min(860.0);
        self.prompts(k, rect(below.x, below.y, side, below.h));
        self.conversation(k, rect(below.x + side + 30.0, below.y, below.w - side - 30.0, below.h), busy);
    }

    /// The prepared conversations of each mod.
    fn prompts(&mut self, k: &mut Kit, r: Rect) {
        k.title(rect(r.x, r.y, r.w, 56.0), "START A TALK");
        let mut rows = Vec::new();
        for (mod_id, title, prompts) in extensions().prompts() {
            let shown: Vec<_> = prompts.into_iter().filter(|p| p.chat).collect();
            if !shown.is_empty() {
                rows.push((mod_id.clone(), title, None));
                rows.extend(shown.into_iter().map(|p| (mod_id.clone(), p.title.clone(), Some(p))));
            }
        }
        let view = rect(r.x, r.y + 60.0, r.w, r.h - 60.0);
        if rows.is_empty() {
            for (i, line) in k.wrapped("Mods can put prepared talks here. None of the mods that are switched on has one.", r.w).iter().enumerate() {
                k.label(rect(view.x, view.y + i as f32 * 44.0, view.w, 44.0), line, MUTED);
            }
            return;
        }
        let mut picked = None;
        k.list("prompts", view, 88.0, rows.len(), |k, i, at| {
            let (mod_id, title, prompt) = &rows[i];
            let Some(prompt) = prompt else {
                k.label(rect(at.x + 4.0, at.y + 26.0, at.w - 8.0, 56.0), title, GOLD);
                return;
            };
            let note = match hotkeys::talk_label(mod_id, &prompt.id) {
                Some(key) => format!("{key}  {}", prompt.description),
                None => prompt.description.clone(),
            };
            if k.row(&format!("prompt/{mod_id}/{}", prompt.id), at, i, title, note.trim(), LIGHT, false) {
                picked = Some((mod_id.clone(), prompt.id.clone()));
            }
        });
        if let Some((mod_id, prompt)) = picked
            && let Err(e) = super::launch(&mod_id, &prompt, &HashMap::new())
        {
            self.say(Err(e));
        }
    }

    fn conversation(&mut self, k: &mut Kit, r: Rect, busy: bool) {
        let topic = chat().topic();
        k.title(rect(r.x, r.y, r.w, 56.0), &topic.map_or_else(|| "CONVERSATION".to_string(), |t| t.title.to_uppercase()));
        let mut lines: Vec<(String, Color)> = Vec::new();
        for l in chat().lines() {
            let (who, color) = match l.speaker {
                Speaker::Player => ("You: ", LIGHT),
                Speaker::Clanker => ("", TEXT),
                Speaker::Heard => ("   heard: ", MUTED),
                Speaker::Tool => ("   uses ", MUTED),
                Speaker::Notice => ("", GOOD),
                Speaker::Problem => ("", BAD),
            };
            lines.extend(k.wrapped(&format!("{who}{}", l.text), r.w - 100.0).into_iter().map(|t| (t, color)));
        }
        if lines.is_empty() {
            let tools = extensions().tools().len();
            let text = if tools == 0 {
                "No mod that is switched on offers a tool. Clanker can talk, but it cannot look into the game.".to_string()
            } else {
                format!("Ask something or give an order. {tools} tools of your mods are ready.")
            };
            lines.extend(k.wrapped(&text, r.w - 100.0).into_iter().map(|t| (t, MUTED)));
        }
        if busy {
            lines.push(("...".into(), MUTED));
        }
        let view = rect(r.x, r.y + 60.0, r.w, r.h - 60.0 - 76.0);
        if lines.len() != self.seen_lines {
            // New lines are at the end: a large offset is cut to the end by the list.
            self.seen_lines = lines.len();
            k.scroll_to_end("conversation");
        }
        k.lines("conversation", view, &lines);
        let y = r.bottom() - 60.0;
        k.field("ask", rect(r.x, y, r.w - 660.0, 60.0), "Ask or order something");
        let entered = k.submitted("ask");
        if (k.button("ask/send", rect(r.right() - 645.0, y, 205.0, 60.0), "Send", !busy) || entered) && !busy {
            let text = k.w.value("ask").trim().to_string();
            if !text.is_empty() {
                clanker().ask_input(text);
                k.w.set("ask", "");
            }
        }
        if k.button("ask/stop", rect(r.right() - 430.0, y, 205.0, 60.0), "Stop", busy) {
            clanker().stop();
        }
        if k.button("ask/new", rect(r.right() - 215.0, y, 215.0, 60.0), "New talk", true) {
            super::new_conversation();
        }
    }

    // Voice.

    fn voice(&mut self, k: &mut Kit, r: Rect) {
        let s = chat().settings();
        let half = (r.w - 60.0) * 0.5;
        let x = r.x + half + 60.0;
        let mut y = r.y;
        k.title(rect(r.x, y, half, 56.0), "WHO WRITES DOWN YOUR WORDS");
        y += 60.0;
        let choices = [
            (Speech::CodexLive, "Codex, while you speak", "Needs a Codex login. Experimental."),
            (Speech::Codex, "Codex, after you speak", "Needs a Codex login."),
            (Speech::Whisper, "Whisper on this computer", "Needs the downloads on the right. Nothing you say leaves the computer."),
        ];
        for (i, (speech, title, note)) in choices.into_iter().enumerate() {
            let row = rect(r.x, y, half, 84.0);
            if k.row(&format!("speech/{i}"), row, i, title, note, if s.speech == speech { LIGHT } else { TEXT }, s.speech == speech) && s.speech != speech {
                chat().change_settings(|s| s.speech = speech);
                voice().renew();
            }
            y += 86.0;
        }
        y += 14.0;
        for (key, label, on) in [("check", "Show me the words before they are sent", s.check_words), ("names", "Put misheard game names right", s.fix_names)] {
            if k.check(&format!("voice/{key}"), rect(r.x, y, half, LINE), label, on) {
                chat().change_settings(|s| if key == "check" { s.check_words = !s.check_words } else { s.fix_names = !s.fix_names });
            }
            y += LINE + 8.0;
        }
        y += 12.0;
        k.title(rect(r.x, y, half, 56.0), "TRY IT");
        y += 60.0;
        k.label(rect(r.x, y, half, LINE), &hotkeys::label(super::MOD_ID, "talk").map_or_else(|| "The voice command has no key. Choose one in Options > Controls.".to_string(), |key| format!("Hold {key} and speak. On this tab nothing is sent.")), TEXT);
        y += LINE + 6.0;
        let last = voice().view().last;
        let (text, heard) = (names::joined(&last), super::speech::heard(&last));
        let written = if last.is_empty() { "Your words appear here.".to_string() } else { text };
        let box_height = 214.0;
        k.frame(rect(r.x, y, half, box_height), PANE, BORDER);
        for (i, line) in k.wrapped(&written, half - 40.0).into_iter().take(2).enumerate() {
            k.label(rect(r.x + 18.0, y + 8.0 + i as f32 * 44.0, half - 30.0, 44.0), &line, if last.is_empty() { MUTED } else { LIGHT });
        }
        if let Some(heard) = heard {
            for (i, line) in k.wrapped(&format!("Heard: {heard}"), half - 40.0).into_iter().take(2).enumerate() {
                k.label(rect(r.x + 18.0, y + 104.0 + i as f32 * 44.0, half - 30.0, 44.0), &line, MUTED);
            }
        }
        y += box_height + 24.0;
        k.title(rect(r.x, y, half, 56.0), "OTHER DICTATION");
        y += 60.0;
        for line in k.wrapped("Claude Desktop's Quick write, or any other dictation, puts your words on the clipboard. Paste them on the Chat tab with Ctrl+V. Give it these names so that it knows them:", half) {
            k.label(rect(r.x, y, half, 44.0), &line, MUTED);
            y += 44.0;
        }
        y += 8.0;
        if k.button("voice/copy", rect(r.x, y, 520.0, 58.0), "Copy game names", true) {
            let list: Vec<_> = extensions().words().1.likely.into_iter().take(200).collect();
            self.say(crate::loot::store::set_clipboard_text(&list.join("\n")).map(|()| format!("{} names are on the clipboard.", list.len())));
        }
        self.whisper(k, rect(x, r.y, half, r.h), &s);
    }

    fn whisper(&mut self, k: &mut Kit, r: Rect, s: &Settings) {
        let mut y = r.y;
        k.title(rect(r.x, y, r.w, 56.0), "WHISPER PROGRAM");
        y += 60.0;
        let engines = [(Engine::Processor, "Processor"), (Engine::Nvidia, "NVIDIA graphics card"), (Engine::Own, "My own")];
        let (chosen, height) = k.chips("engine", r.x, y, r.w, &engines.map(|e| e.1), |i| engines[i].0 == s.engine);
        if let Some(i) = chosen && engines[i].0 != s.engine {
            chat().change_settings(|s| s.engine = engines[i].0);
            voice().renew();
        }
        y += height + 10.0;
        match whisper::PROGRAMS.iter().find(|p| p.engine == s.engine) {
            Some(p) => {
                let note = if !cfg!(windows) {
                    "The downloads are for Windows. Choose your own program.".to_string()
                } else if p.engine == Engine::Nvidia && !whisper::nvidia_present() {
                    "This computer has no NVIDIA driver.".into()
                } else {
                    format!("{} to download, {} on the disk.", bytes(p.size), bytes(p.unpacked))
                };
                let usable = cfg!(windows) && (p.engine != Engine::Nvidia || whisper::nvidia_present());
                match self.transfer(k, rect(r.x, y, r.w, 58.0), p.key(), &note, p.installed(), usable) {
                    Some(true) => p.download(),
                    Some(false) => {
                        voice().renew();
                        self.say(p.remove().map(|()| "The program was removed.".into()));
                    }
                    None => {}
                }
            }
            None => {
                if let Some(path) = self.setting(k, rect(r.x, y, r.w, 58.0), "voice/program", "Path of whisper-server", &s.whisper_path, "a build for your graphics card") {
                    chat().change_settings(|s| s.whisper_path = path);
                    voice().renew();
                }
            }
        }
        y += 70.0;
        k.title(rect(r.x, y, r.w, 56.0), "SPEECH MODEL");
        y += 60.0;
        // One row for each model that can be had or is there, with its key, size and note.
        let mut rows: Vec<(String, String, String, u64)> =
            whisper::MODELS.iter().map(|m| (m.file.to_string(), m.title.to_string(), m.note.to_string(), m.size)).collect();
        rows.extend(whisper::other_models().into_iter().map(|(file, size)| (file.clone(), file, "your own choice".into(), size)));
        if std::path::Path::new(&s.whisper_model).is_absolute() {
            rows.push((s.whisper_model.clone(), s.whisper_model.clone(), "a file of yours".into(), 0));
        }
        let found = whisper::found();
        let remotes = found.iter().flatten().flatten().filter(|m| !rows.iter().any(|r| r.0 == m.file())).cloned().collect::<Vec<_>>();
        rows.extend(remotes.iter().map(|m| (m.file(), m.path.clone(), "found on Hugging Face".into(), m.size)));
        if !rows.iter().any(|r| r.0 == self.model) {
            self.model = if s.whisper_model.is_empty() { "ggml-base.bin".into() } else { s.whisper_model.clone() };
        }
        let bottom = 3.0 * 68.0 + 76.0;
        let view = rect(r.x, y, r.w, r.bottom() - y - bottom);
        let mut pick = None;
        k.list("models", view, 52.0, rows.len(), |k, i, at| {
            let (key, title, note, size) = &rows[i];
            let there = whisper::model_path(key).is_some();
            let used = there && *key == s.whisper_model;
            let state = if used { "in use".into() } else if there { "downloaded".into() } else { bytes(*size) };
            let color = if used { GOOD } else if there { LIGHT } else { TEXT };
            if k.row(&format!("model/{key}"), at, i, title, &format!("{note}, {state}"), color, self.model == *key) {
                pick = Some(key.clone());
            }
        });
        if let Some(key) = pick {
            self.model = key;
        }
        y = view.bottom() + 12.0;
        let key = self.model.clone();
        let there = whisper::model_path(&key).is_some();
        let used = key == s.whisper_model;
        let row = rect(r.x, y, r.w - if there { 285.0 } else { 0.0 }, 58.0);
        let title = rows.iter().find(|r| r.0 == key).map_or("", |r| &r.1).to_string();
        match self.transfer(k, row, &key, &title, there, true) {
            Some(true) => match (whisper::MODELS.iter().find(|m| m.file == key), remotes.iter().find(|m| m.file() == key)) {
                (Some(m), _) => whisper::download_model(m),
                (_, Some(m)) => whisper::download_remote(m),
                _ => {}
            },
            Some(false) => {
                voice().renew();
                self.say(whisper::remove_model(&key).map(|()| "The model was removed.".into()));
            }
            None => {}
        }
        if there && k.button("model/use", rect(r.right() - 270.0, y, 270.0, 58.0), if used { "In use" } else { "Use" }, !used) {
            chat().change_settings(|s| (s.whisper_model, s.speech) = (key.clone(), Speech::Whisper));
            voice().renew();
        }
        y += 76.0;
        let side = 270.0;
        k.field("voice/custom", rect(r.x, y, r.w - side - 10.0, 58.0), "Other model: owner/repository, a link or a .bin file");
        let entered = k.submitted("voice/custom");
        if k.button("voice/find", rect(r.right() - side, y, side, 58.0), "Find", true) || entered {
            match whisper::find(k.w.value("voice/custom")) {
                Ok(Some(path)) => {
                    let path = path.to_string_lossy().into_owned();
                    self.model = path.clone();
                    chat().change_settings(|s| (s.whisper_model, s.speech) = (path, Speech::Whisper));
                    voice().renew();
                }
                Ok(None) => {}
                Err(e) => self.say(Err(e)),
            }
        }
        if let Some(Err(e)) = &found {
            k.label_as(rect(r.x, y - 26.0, r.w, 24.0), e, 24.0, BAD, HAlign::Left);
        }
        y += 68.0;
        let stored = secret::present();
        k.secret_field("voice/token", rect(r.x, y, r.w - side - 10.0, 58.0), if stored { "A Hugging Face token is stored" } else { "Hugging Face token, only for models that ask for it" });
        let typed = !k.w.value("voice/token").trim().is_empty();
        let entered = k.submitted("voice/token") && typed;
        if k.button("voice/token/save", rect(r.right() - side, y, side, 58.0), if stored && !typed { "Forget" } else { "Save" }, stored || typed) || entered {
            if typed {
                self.say(secret::store(k.w.value("voice/token")).map(|()| "The token is stored encrypted and sent only to huggingface.co.".into()));
                k.w.set("voice/token", "");
            } else {
                secret::remove();
                self.say(Ok("The token was deleted.".into()));
            }
        }
        y += 68.0;
        if let Some(language) = self.setting(k, rect(r.x, y, r.w, 58.0), "voice/language", "Language of your speech", &s.language, "any, recognized by itself") {
            chat().change_settings(|s| s.language = language.to_lowercase().chars().filter(char::is_ascii_lowercase).take(3).collect());
        }
    }

    /// A label and a text field for one setting. Returns the new text after a change.
    fn setting(&self, k: &mut Kit, r: Rect, name: &str, label: &str, value: &str, hint: &str) -> Option<String> {
        k.label(rect(r.x, r.y, r.w * 0.4, r.h), label, TEXT);
        let had = k.w.focus.as_deref() == Some(name);
        if !had {
            k.w.set(name, value);
        }
        k.field(name, rect(r.x + r.w * 0.4, r.y, r.w * 0.6, r.h), hint);
        if k.submitted(name) {
            k.w.focus = None;
        }
        let typed = k.w.value(name).trim().to_string();
        (had && typed != value).then_some(typed)
    }

    /// One thing to download with its state and button. True: download it. False: remove it.
    fn transfer(&self, k: &mut Kit, r: Rect, key: &str, note: &str, there: bool, usable: bool) -> Option<bool> {
        let side = 270.0;
        let text = rect(r.x, r.y, r.w - side - 16.0, r.h);
        let button = rect(r.right() - side, r.y, side, r.h);
        match whisper::transfer(key) {
            Some(t) if t.failed.is_none() => {
                let part = (t.done as f32 / t.total.max(1) as f32).clamp(0.0, 1.0);
                k.frame(text, PANE, BORDER);
                k.fill(rect(text.x + 3.0, text.y + 3.0, (text.w - 6.0) * part, text.h - 6.0), SELECTED);
                k.label(rect(text.x + 14.0, text.y, text.w - 20.0, text.h), &format!("{}, {} of {}", t.step, bytes(t.done), bytes(t.total)), LIGHT);
                if k.button(&format!("{key}/cancel"), button, "Cancel", true) {
                    whisper::cancel(key);
                }
                None
            }
            state => {
                let failed = state.and_then(|t| t.failed);
                k.label(text, failed.as_deref().unwrap_or(note), if failed.is_some() { BAD } else if there { GOOD } else { TEXT });
                let label = if there { "Remove" } else if failed.is_some() { "Try again" } else { "Download" };
                k.button(&format!("{key}/get"), button, label, there || usable).then_some(!there)
            }
        }
    }

    // Settings.

    fn settings(&mut self, k: &mut Kit, r: Rect) {
        let s = chat().settings();
        let half = (r.w - 60.0) * 0.5;
        let mut y = r.y;
        k.title(rect(r.x, y, half, 56.0), "KEYS");
        y += 64.0;
        for (label, id) in [("Open this window", "open"), ("Hold to talk", "talk")] {
            k.label(rect(r.x, y, half * 0.5, 50.0), label, TEXT);
            let key = hotkeys::label(super::MOD_ID, id);
            k.label(rect(r.x + half * 0.5, y, half * 0.5, 50.0), key.as_deref().unwrap_or("No key"), LIGHT);
            y += 54.0;
        }
        k.label(rect(r.x, y, half, 44.0), "Change them in Options > Controls.", MUTED);
        y += 44.0;
        y += 20.0;
        k.title(rect(r.x, y, half, 56.0), "OTHER PROGRAMS");
        y += 64.0;
        k.label(rect(r.x, y, half * 0.5, 56.0), "MCP port, 0 is off", TEXT);
        if let Some(v) = k.number("set/port", rect(r.x + half * 0.5, y, half * 0.5, 56.0), s.external_port.into(), [0, 65_535], 1) {
            chat().change_settings(|s| s.external_port = v as u16);
        }
        y += 66.0;
        let text = if s.external_port == 0 {
            "With a port, Codex, Claude or another program outside the game can use the same tools.".to_string()
        } else {
            let token = super::settings::directory().map_or_else(String::new, |d| d.join("mcp-token.txt").display().to_string());
            format!("Address http://127.0.0.1:{}/mcp with the header Authorization: Bearer and the token in {token}. It starts with the mod.", s.external_port)
        };
        for line in k.wrapped(&text, half) {
            k.label(rect(r.x, y, half, 44.0), &line, MUTED);
            y += 44.0;
        }
        let x = r.x + half + 60.0;
        let mut y = r.y;
        k.title(rect(x, y, half, 56.0), "PROGRAMS AND MODELS");
        y += 64.0;
        for (key, label, value, hint) in [
            ("codex_model", "Codex model", &s.codex_model, "the voice model"), ("voice_model", "Model for voice", &s.voice_model, ""),
            ("claude_model", "Claude model", &s.claude_model, "your default"), ("codex_path", "Codex program", &s.codex_path, "found by itself"),
            ("claude_path", "Claude program", &s.claude_path, "found by itself"),
        ] {
            k.label(rect(x, y, half * 0.35, 56.0), label, TEXT);
            let name = format!("set/{key}");
            let had = k.w.focus.as_deref() == Some(&name);
            if !had {
                k.w.set(&name, value.clone());
            }
            k.field(&name, rect(x + half * 0.35, y, half * 0.65, 56.0), hint);
            if k.submitted(&name) {
                k.w.focus = None;
            }
            let typed = k.w.value(&name).trim().to_string();
            if had && typed != *value {
                chat().change_settings(|s| match key {
                    "codex_model" => s.codex_model = typed,
                    "voice_model" => s.voice_model = typed,
                    "claude_model" => s.claude_model = typed,
                    "codex_path" => s.codex_path = typed,
                    _ => s.claude_path = typed,
                });
                clanker().renew();
                voice().renew();
            }
            y += 66.0;
        }
        if k.check("set/api", rect(x, y, half, LINE), "Use an API key from the environment instead of the login", s.api_key) {
            chat().change_settings(|s| s.api_key = !s.api_key);
            clanker().renew();
        }
        y += LINE + 16.0;
        y += 20.0;
        k.title(rect(x, y, half, 56.0), "WHAT YOUR MODS OFFER");
        y += 64.0;
        let prompts = extensions().prompts();
        let mut mods: std::collections::BTreeMap<String, (usize, usize)> = Default::default();
        for tool in extensions().tools() {
            mods.entry(tool.mod_id).or_default().0 += 1;
        }
        for (mod_id, _, list) in &prompts {
            mods.entry(mod_id.clone()).or_default().1 = list.len();
        }
        let rows: Vec<_> = mods.into_iter().map(|(id, (tools, prompts))| (format!("{id}: {tools} tools, {prompts} prompts"), TEXT)).collect();
        k.lines("offers", rect(x, y, half, (r.bottom() - y).max(0.0)), &rows);
    }
}

/// A size in the units of download pages.
fn bytes(n: u64) -> String {
    match n {
        1_000_000_000.. => format!("{:.1} GB", n as f64 / 1e9),
        10_000_000.. => format!("{:.0} MB", n as f64 / 1e6),
        _ => format!("{:.1} MB", n as f64 / 1e6),
    }
}

/// The spoken words in the middle of the screen while they are written, and for the check before they are sent.
pub fn words_box(ui: &mut Ui<'_>, size: [u32; 2]) {
    let v = voice().view();
    if v.phase == Phase::Idle {
        return;
    }
    let scale = ui.px(1.0);
    let screen = [size[0] as f32 / scale, size[1] as f32 / scale];
    let width = (screen[0] - 200.0).min(2000.0);
    let mut widgets = Widgets::default();
    let mut k = Kit { ui, w: &mut widgets, origin: [(screen[0] - width) * 0.5 * scale, 0.0], scale, pressed: false };
    // Words in order with their colour; names that were put right stand out.
    let words: Vec<(String, Color)> = if v.phase == Phase::Check {
        format!("{}_", v.edited).split_whitespace().map(|w| (w.to_string(), LIGHT)).collect()
    } else {
        v.words.iter().flat_map(|p| p.text.split_whitespace().map(|w| (w.to_string(), if p.heard.is_some() { GOLD } else { LIGHT }))).collect()
    };
    const BIG: f32 = 44.0;
    let space = k.width("n n", BIG) - 2.0 * k.width("n", BIG);
    let mut lines: Vec<Vec<(f32, String, Color)>> = vec![Vec::new()];
    let mut at = 0.0;
    for (word, color) in words {
        let w = k.width(&word, BIG);
        if at + w > width - 80.0 && at > 0.0 {
            lines.push(Vec::new());
            at = 0.0;
        }
        lines.last_mut().expect("starts with one line").push((at, word, color));
        at += w + space;
    }
    // The end of a long speech stays in sight.
    let lines = &lines[lines.len().saturating_sub(5)..];
    let heard = super::speech::heard(&v.words);
    let head = match v.phase {
        Phase::Check if clanker().busy() => "Clanker still answers. Enter sends this when it is done, Escape drops it.",
        Phase::Check => "Enter sends this, Escape drops it. You can change it first.",
        Phase::Listening => "Listening...",
        _ => "Writing the last words...",
    };
    let notes = [Some(v.note.clone()).filter(|n| !n.is_empty()), heard.map(|h| format!("Heard: {h}"))];
    let notes: Vec<String> = notes.into_iter().flatten().collect();
    let height = 64.0 + lines.len() as f32 * 58.0 + notes.len() as f32 * 44.0 + 20.0;
    let y = screen[1] * 0.78 - height;
    k.frame(rect(0.0, y, width, height), PANE, if v.phase == Phase::Check { SELECTED_BORDER } else { BORDER });
    k.label_as(rect(40.0, y + 8.0, width - 80.0, 48.0), head, 32.0, if v.phase == Phase::Listening { GOOD } else { MUTED }, HAlign::Left);
    for (i, line) in lines.iter().enumerate() {
        for (x, word, color) in line {
            k.label_as(rect(40.0 + x, y + 60.0 + i as f32 * 58.0, width - 60.0 - x, 58.0), word, BIG, *color, HAlign::Left);
        }
    }
    for (i, note) in notes.iter().enumerate() {
        k.label_as(rect(40.0, y + 64.0 + lines.len() as f32 * 58.0 + i as f32 * 44.0, width - 80.0, 44.0), note, 30.0, MUTED, HAlign::Left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_draft_waits_in_the_input_field() {
        let mut p = Panel::default();
        p.draft("Earlier");
        p.key(Key::Enter);
        p.draft("About this: ");
        assert!(p.widgets.submitted.is_none());
        p.typed("why?");
        assert!(p.is_open() && p.tab() == Tab::Chat);
        assert_eq!(p.widgets.value("ask"), "About this: why?");
        p.key(Key::Escape);
        assert!(p.is_open());
        p.key(Key::Escape);
        assert!(!p.is_open());
    }
}
