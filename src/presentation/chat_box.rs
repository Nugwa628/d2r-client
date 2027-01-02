//! The chat input box. Enter opens it, Enter sends the line, Escape closes it. It is drawn with the
//! installed `chatpanelhd.json`, and the line goes through `crate::wire::chat_input::parse_line`.
//!
//! - **Place.** `ChatPanel` rect (40, 835) in layout units from the top left. Its children are placed from that
//!   origin: `BackgroundBox` (0, 844, 1200x90, 0.7 black) and `InputBox` (220, 854, 970x70, `fontStyle`). The box sits
//!   right under the message list (`hudmessagepanelhd.json`, bottom at y 1680).
//! - **Keys** (D2R parity unconfirmed)
//!   - Enter opens the box. Enter again parses and sends the line and closes the box. Escape closes it.
//!   - Backspace deletes. Up and Down step through the last eight sent lines.
//!   - Typed characters come from the key event's text; the box keeps up to `maxStringLength` (256) characters.
//!   - While the box is open it takes every key; window.rs does not pass them to the game bindings or movement.
//! - **Sent.** `ChatLine::Send` becomes [`super::Action::Wire`]. The game state owner checks it again and sends it.
//! - **UNRESOLVED.**
//!   - Client commands (`/fps`, `/ignore`, ...), realm commands and the whisper usage line are logged, not run or
//!     printed.
//!   - Not drawn: the channel bar, the channel dropdown, `ChannelName` (empty text), the friends button, the
//!     autocomplete list, the text cursor and the `$TooltipBorderColor` border (no width in the layout).
//!   - Key repeat (window.rs passes presses without repeat).

use d2r_ui::assets::Assets;
use d2r_ui::draw::Rect;
use d2r_ui::jsonc::{color_of, num, rect_of, LRect};
use d2r_ui::style::style_of;
use d2r_ui::text::{HAlign, Style, VAlign};
use d2r_ui::ui::Ui;
use serde_json::Value;

use crate::wire::chat_input::{
    chat_commands_on, parse_client_command, parse_line, ChatLine, ClientCommand,
};

pub(super) const LAYOUT: &str = "chatpanelhd.json";
/// Number of sent lines kept for recall.
const HISTORY: usize = 8;

pub(super) struct ChatBoxLayout {
    panel: LRect,
    background: LRect,
    background_color: [f32; 4],
    input: LRect,
    style: Style,
    max_len: usize,
}

impl ChatBoxLayout {
    pub(super) fn load(a: &Assets) -> Result<Self, String> {
        let panel = a.fields(LAYOUT, "ChatPanel");
        let background = a.fields(LAYOUT, "BackgroundBox");
        let input = a.fields(LAYOUT, "InputBox");
        if panel.is_null() || background.is_null() || input.is_null() {
            return Err(format!("{LAYOUT}: ChatPanel / BackgroundBox / InputBox not read"));
        }
        Ok(ChatBoxLayout {
            panel: rect_of(panel.get("rect")),
            // The first `BackgroundBox` is the input's (the second one, of the channel bar, is not drawn).
            background: rect_of(background.get("rect")),
            background_color: color_of(background.get("color")).ok_or(format!("{LAYOUT}: BackgroundBox colour"))?,
            input: rect_of(input.get("rect")),
            style: style_of(input.get("fontStyle").unwrap_or(&Value::Null)),
            max_len: num(input.get("maxStringLength")).map_or(256, |n| n as usize),
        })
    }
}

/// A key the chat box was offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatKey {
    Enter,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    SelectLeft,
    SelectRight,
    SelectHome,
    SelectEnd,
    SelectAll,
    Up,
    Down,
    Text(String),
    Paste(String),
}

/// What the box did with a key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChatOutcome {
    /// The box is closed and the key is not its own: the game bindings take it.
    NotMine,
    /// The box took the key.
    Taken,
    /// The box sent a line: the action for the game state owner.
    Send(super::Action),
    /// A line for the realm's chat command callback (`ChatLine::Realm`), sent through the realm link.
    Realm(String),
    /// Local client slash command (`/fps`, `/nopickup`, `/help`) handled by the window HUD.
    Client(ClientCommand),
    /// Local message-log notice (e.g. whisper usage or `/r` with no prior whisperer).
    Notice(String),
}

pub struct ChatBox {
    /// None: the installed layout could not be read (logged); the box still opens and sends, it is not drawn.
    layout: Option<ChatBoxLayout>,
    open: bool,
    text: String,
    /// Caret position in characters (`0..=self.text.chars().count()`).
    caret: usize,
    /// Optional selection anchor in characters; active selection spans `min(anchor, caret)..max(anchor, caret)`.
    selection: Option<usize>,
    /// Saved unsent draft while stepping through history with Up/Down.
    draft: String,
    history: Vec<String>,
    /// The history line shown (0 = newest); None: the typed line.
    browsing: Option<usize>,
}

impl ChatBox {
    pub fn load(a: &Assets) -> Self {
        let layout = ChatBoxLayout::load(a).map_err(|e| eprintln!("d2r-client presentation: chat box: {e}")).ok();
        ChatBox {
            layout,
            open: false,
            text: String::new(),
            caret: 0,
            selection: None,
            draft: String::new(),
            history: Vec::new(),
            browsing: None,
        }
    }

    /// Reload chat box font/rect when Large Font Mode toggles live.
    pub fn reload_layout(&mut self, a: &Assets) {
        self.layout = ChatBoxLayout::load(a).ok();
    }

    pub fn is_open(&self) -> bool {
        self.open
    }

    /// Opening or closing a trade closes the chat input (`window::trade_window`).
    pub fn close(&mut self) {
        self.open = false;
        self.browsing = None;
        self.selection = None;
    }

    /// Caret position in characters (`0..=char_len`).
    pub fn caret(&self) -> usize {
        self.caret.min(self.text.chars().count())
    }

    /// Active selection range `(start, end)` in characters, or `None` when empty.
    pub fn selection_range(&self) -> Option<(usize, usize)> {
        let anchor = self.selection?;
        let len = self.text.chars().count();
        let a = anchor.min(len);
        let b = self.caret.min(len);
        (a != b).then(|| (a.min(b), a.max(b)))
    }

    fn byte_at(&self, char_idx: usize) -> usize {
        self.text.char_indices().nth(char_idx).map_or(self.text.len(), |(i, _)| i)
    }

    /// Returns the currently selected slice, or `None` when no text is selected.
    pub fn selected_text(&self) -> Option<&str> {
        let (a, b) = self.selection_range()?;
        Some(&self.text[self.byte_at(a)..self.byte_at(b)])
    }

    /// Returns the selected text for clipboard copy (or the full line if nothing is selected and non-empty).
    pub fn copy_selection(&self) -> Option<String> {
        if let Some(sel) = self.selected_text() {
            return Some(sel.to_string());
        }
        (!self.text.is_empty()).then(|| self.text.clone())
    }

    /// Cuts the active selection (returning it), or returns `None` when nothing is selected.
    pub fn cut_selection(&mut self) -> Option<String> {
        let copied = self.selected_text()?.to_string();
        self.delete_selection();
        self.browsing = None;
        Some(copied)
    }

    fn delete_selection(&mut self) -> bool {
        let Some((a, b)) = self.selection_range() else {
            self.selection = None;
            return false;
        };
        let start = self.byte_at(a);
        let end = self.byte_at(b);
        self.text.replace_range(start..end, "");
        self.caret = a;
        self.selection = None;
        true
    }

    fn insert_text(&mut self, incoming: &str) {
        self.delete_selection();
        let max = self.max_len();
        let mut count = self.text.chars().count();
        let mut at = self.byte_at(self.caret);
        for c in incoming.chars().filter(|c| !c.is_control()) {
            if count >= max {
                break;
            }
            self.text.insert(at, c);
            at += c.len_utf8();
            self.caret += 1;
            count += 1;
        }
    }

    fn move_caret(&mut self, target: usize, extend_selection: bool) {
        let len = self.text.chars().count();
        let target = target.min(len);
        if extend_selection {
            if self.selection.is_none() {
                self.selection = Some(self.caret.min(len));
            }
            self.caret = target;
            if self.selection == Some(self.caret) {
                self.selection = None;
            }
        } else {
            self.caret = target;
            self.selection = None;
        }
    }

    /// A pressed key. `roster` lists the other players' names (the `/w` check).
    #[allow(dead_code)]
    pub fn key(&mut self, key: ChatKey, roster: &[String]) -> ChatOutcome {
        self.key_with_reply(key, roster, None)
    }

    /// Like [`Self::key`], also resolving `/r` against `last_whisper`, executing
    /// local client slash commands (`/fps`, `/nopickup`, `/help`), and restoring the draft on Down past newest history.
    pub fn key_with_reply(&mut self, key: ChatKey, roster: &[String], last_whisper: Option<&str>) -> ChatOutcome {
        if !self.open {
            if key == ChatKey::Enter {
                self.open = true;
                self.text.clear();
                self.caret = 0;
                self.selection = None;
                self.draft.clear();
                self.browsing = None;
                return ChatOutcome::Taken;
            }
            return ChatOutcome::NotMine;
        }
        match key {
            ChatKey::Escape => {
                self.open = false;
                self.browsing = None;
                self.selection = None;
            }
            ChatKey::Backspace => {
                self.browsing = None;
                if !self.delete_selection() && self.caret > 0 {
                    self.caret -= 1;
                    let at = self.byte_at(self.caret);
                    self.text.remove(at);
                }
            }
            ChatKey::Delete => {
                self.browsing = None;
                let len = self.text.chars().count();
                if !self.delete_selection() && self.caret < len {
                    let at = self.byte_at(self.caret);
                    self.text.remove(at);
                }
            }
            ChatKey::Left => {
                if let Some((a, _)) = self.selection_range() {
                    self.move_caret(a, false);
                } else {
                    self.move_caret(self.caret.saturating_sub(1), false);
                }
            }
            ChatKey::Right => {
                if let Some((_, b)) = self.selection_range() {
                    self.move_caret(b, false);
                } else {
                    self.move_caret(self.caret.saturating_add(1), false);
                }
            }
            ChatKey::Home => self.move_caret(0, false),
            ChatKey::End => self.move_caret(self.text.chars().count(), false),
            ChatKey::SelectLeft => self.move_caret(self.caret.saturating_sub(1), true),
            ChatKey::SelectRight => self.move_caret(self.caret.saturating_add(1), true),
            ChatKey::SelectHome => self.move_caret(0, true),
            ChatKey::SelectEnd => self.move_caret(self.text.chars().count(), true),
            ChatKey::SelectAll => {
                let len = self.text.chars().count();
                if len > 0 {
                    self.selection = Some(0);
                    self.caret = len;
                }
            }
            ChatKey::Text(t) | ChatKey::Paste(t) => {
                self.browsing = None;
                self.insert_text(&t);
            }
            ChatKey::Up | ChatKey::Down if self.history.is_empty() => {}
            ChatKey::Up => {
                if self.browsing.is_none() {
                    self.draft = self.text.clone();
                }
                let i = self.browsing.map_or(0, |i| (i + 1).min(self.history.len() - 1));
                self.browsing = Some(i);
                self.text = self.history[self.history.len() - 1 - i].clone();
                self.caret = self.text.chars().count();
                self.selection = None;
            }
            ChatKey::Down => {
                if chat_commands_on() {
                    match self.browsing {
                        None => {}
                        Some(0) => {
                            self.browsing = None;
                            self.text = std::mem::take(&mut self.draft);
                            self.caret = self.text.chars().count();
                            self.selection = None;
                        }
                        Some(i) => {
                            let next = i - 1;
                            self.browsing = Some(next);
                            self.text = self.history[self.history.len() - 1 - next].clone();
                            self.caret = self.text.chars().count();
                            self.selection = None;
                        }
                    }
                } else {
                    let i = self.browsing.map_or(0, |i| i.saturating_sub(1));
                    self.browsing = Some(i);
                    self.text = self.history[self.history.len() - 1 - i].clone();
                    self.caret = self.text.chars().count();
                    self.selection = None;
                }
            }
            ChatKey::Enter => return self.submit(roster, last_whisper, crate::ruleset::native_realm()),
        }
        ChatOutcome::Taken
    }

    fn submit(&mut self, roster: &[String], last_whisper: Option<&str>, native_realm: bool) -> ChatOutcome {
        let in_roster = |name: &str| roster.iter().any(|r| r.eq_ignore_ascii_case(name));
        let parsed = parse_line(&self.text, in_roster);
        // Classic parsing can turn an incomplete @ line into public chat. Check the
        // actual outgoing command before closing the editor or changing its history.
        if native_realm && self.text.trim_start().starts_with('@') {
            use crate::wire::commands::WireCommand;
            let valid = matches!(&parsed, Ok(ChatLine::Send(WireCommand::Whisper { to, text }))
                if !to.as_bytes().iter().any(|&b| char::from(b).is_whitespace())
                    && text.as_bytes().iter().any(|&b| !char::from(b).is_whitespace()));
            if !valid {
                return ChatOutcome::Notice("Whisper not sent. Use @name message.".into());
            }
        }
        self.open = false;
        self.browsing = None;
        self.draft.clear();
        self.caret = 0;
        self.selection = None;
        let line = std::mem::take(&mut self.text);
        if !line.trim_start_matches(' ').is_empty() && self.history.last() != Some(&line) {
            self.history.push(line.clone());
            if self.history.len() > HISTORY {
                self.history.remove(0);
            }
        }
        use crate::mods::clanker::{ai, chat::chat};
        if chat().enabled() && let Some(question) = line.trim_start().strip_prefix('?') {
            // A line for Clanker is never sent to the game.
            if !question.trim().is_empty() {
                ai::clanker().ask(ai::Ask::Text(question.trim().to_string()));
            }
            return ChatOutcome::Taken;
        }
        if chat_commands_on()
            && let Some(cmd) = parse_client_command(&line)
        {
            match cmd {
                ClientCommand::ToggleFps
                | ClientCommand::ToggleNoPickup
                | ClientCommand::Help
                | ClientCommand::SetPlayers(_) => {
                    return ChatOutcome::Client(cmd);
                }
                ClientCommand::PlayersUsage => {
                    return ChatOutcome::Notice(crate::wire::chat_input::PLAYERS_USAGE.into());
                }
                ClientCommand::PlayersInvalid => {
                    return ChatOutcome::Notice(crate::wire::chat_input::PLAYERS_INVALID.into());
                }
                ClientCommand::ReplyUsage => {
                    return ChatOutcome::Notice("Correct usage: /r (message)".into());
                }
                ClientCommand::Reply { text } => {
                    let Some(target) = last_whisper.filter(|n| !n.is_empty()) else {
                        return ChatOutcome::Notice("No one has whispered you yet.".into());
                    };
                    let rewritten = format!("/w {target} {text}");
                    match parse_line(&rewritten, in_roster) {
                        Ok(ChatLine::Send(command)) => return ChatOutcome::Send(super::Action::Wire(command)),
                        Ok(ChatLine::Realm(r)) => return ChatOutcome::Realm(r),
                        Ok(ChatLine::Usage(u)) => return ChatOutcome::Notice(u),
                        _ => return ChatOutcome::Taken,
                    }
                }
            }
        }
        match parsed {
            Ok(ChatLine::Send(command)) => return ChatOutcome::Send(super::Action::Wire(command)),
            Ok(ChatLine::Nothing) => {}
            Ok(ChatLine::Realm(line)) => return ChatOutcome::Realm(line),
            Ok(ChatLine::Usage(msg)) if chat_commands_on() => return ChatOutcome::Notice(msg),
            Ok(other) => eprintln!("d2r-client chat: not run here (UNRESOLVED): {other:?}"),
            Err(why) => eprintln!("d2r-client chat: line not sent: {why:?}"),
        }
        ChatOutcome::Taken
    }

    /// The typed line while the box is open (the chat window draws it).
    pub fn open_text(&self) -> Option<&str> {
        self.open.then_some(self.text.as_str())
    }

    /// The typed line, caret index, and selection range while open (for `ChatWindow::draw_open_with_cursor`).
    pub fn open_cursor(&self) -> Option<(&str, usize, Option<(usize, usize)>)> {
        self.open.then(|| (self.text.as_str(), self.caret(), self.selection_range()))
    }

    /// Opens the box with `text` (the friends panel's Whisper).
    pub fn open_with(&mut self, text: &str) {
        self.open = true;
        self.browsing = None;
        self.draft.clear();
        self.selection = None;
        self.text = text.chars().filter(|c| !c.is_control()).take(self.max_len()).collect();
        self.caret = self.text.chars().count();
    }

    fn max_len(&self) -> usize {
        self.layout.as_ref().map_or(256, |l| l.max_len)
    }

    pub(super) fn draw(&self, u: &mut Ui<'_>) {
        let (true, Some(l)) = (self.open, &self.layout) else { return };
        let at = |r: LRect| {
            let o = u.anchored([0., 0.], [l.panel.x + r.x, l.panel.y + r.y]);
            Rect::new(o[0], o[1], u.px(r.w), u.px(r.h))
        };
        let (background, input) = (at(l.background), at(l.input));
        u.fill(background, l.background_color);
        u.push_clip(input);
        let style = l.style.align(HAlign::Left, VAlign::Center);
        let w = u.text_width(&self.text, &style);
        let caret_byte = self.byte_at(self.caret());
        let caret_x = u.text_width(&self.text[..caret_byte], &style);
        let caret_w = u.px(3.).max(1.);
        let x = input.x + (input.w - caret_x - caret_w - 1.).min(0.);
        if let Some((a, b)) = self.selection_range() {
            let sx0 = x + u.text_width(&self.text[..self.byte_at(a)], &style);
            let sx1 = x + u.text_width(&self.text[..self.byte_at(b)], &style);
            u.fill(Rect::new(sx0, input.y, (sx1 - sx0).max(1.), input.h), [0.30, 0.50, 0.85, 0.45]);
        }
        if !self.text.is_empty() {
            u.text(&self.text, &style, Rect::new(x, input.y, w + 1., input.h));
        }
        u.fill(Rect::new(x + caret_x, input.y, caret_w, input.h), [85. / 255., 86. / 255., 85. / 255., 1.]);
        u.pop_clip();
    }
}

/// The roster names for the `/w` check.
pub fn roster_names(party: Option<&crate::party_feed::PartyView>) -> Vec<String> {
    party.map(|p| p.members.iter().map(|m| m.name.clone()).collect()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::commands::WireCommand;

    #[test]
    fn native_directed_lines_do_not_fall_back_to_say() {
        let mut b = closed_box();
        b.open = true;
        for line in ["@", "@Hero", "@ Hero", "@Hero   ", "  @Hero", "\t@Hero hello", "@Hero\tthere",
                     "@Hero\tthere hello", "@RecipientNameTooLong hi"] {
            b.text = line.into();
            b.caret = line.chars().count();
            assert!(matches!(b.submit(&[], None, true), ChatOutcome::Notice(_)), "{line:?}");
            assert!(b.open && b.history.is_empty());
            assert_eq!(b.text, line);
            assert_eq!(b.caret, line.chars().count());
        }
        b.text = "  @Hero hello".into();
        assert!(matches!(b.submit(&[], None, true),
            ChatOutcome::Send(super::super::Action::Wire(WireCommand::Whisper { to, text }))
                if to.text() == "Hero" && text.text() == "hello"));
        assert!(!b.open);
        assert_eq!(b.history, ["  @Hero hello"]);
        for (line, native) in [("hi", true), ("@Hero", false)] {
            b.open = true;
            b.text = line.into();
            assert!(matches!(b.submit(&[], None, native),
                ChatOutcome::Send(super::super::Action::Wire(WireCommand::Say { .. }))));
        }
    }

    fn closed_box() -> ChatBox {
        ChatBox {
            layout: None,
            open: false,
            text: String::new(),
            caret: 0,
            selection: None,
            draft: String::new(),
            history: Vec::new(),
            browsing: None,
        }
    }

    #[test]
    fn wire_chat_box_keys() {
        let mut b = closed_box();
        let roster = vec!["CapDuoB".to_string()];
        assert_eq!(b.key(ChatKey::Text("a".into()), &roster), ChatOutcome::NotMine);
        assert_eq!(b.key(ChatKey::Enter, &roster), ChatOutcome::Taken);
        assert!(b.is_open());
        b.key(ChatKey::Text("hix".into()), &roster);
        b.key(ChatKey::Backspace, &roster);
        let sent = b.key(ChatKey::Enter, &roster);
        let ChatOutcome::Send(super::super::Action::Wire(WireCommand::Say { text })) = sent else { panic!("{sent:?}") };
        assert_eq!(text.text(), "hi");
        assert!(!b.is_open());
        // History: Up shows the last line; Escape closes without sending.
        b.key(ChatKey::Enter, &roster);
        b.key(ChatKey::Up, &roster);
        assert_eq!(b.text, "hi");
        assert_eq!(b.key(ChatKey::Escape, &roster), ChatOutcome::Taken);
        assert!(!b.is_open());
        // `/w` to a roster player sends the whisper; an empty line sends nothing.
        b.key(ChatKey::Enter, &roster);
        b.key(ChatKey::Text("/w capduob yo".into()), &roster);
        assert!(matches!(b.key(ChatKey::Enter, &roster), ChatOutcome::Send(super::super::Action::Wire(WireCommand::Whisper { .. }))));
        b.key(ChatKey::Enter, &roster);
        assert_eq!(b.key(ChatKey::Enter, &roster), ChatOutcome::Taken);
        // The length limit.
        b.key(ChatKey::Enter, &roster);
        b.key(ChatKey::Text("x".repeat(300)), &roster);
        assert_eq!(b.text.len(), 256);
    }

    #[test]
    fn chat_box_history_draft_restore_and_slash_commands() {
        let mut b = closed_box();
        let roster = vec!["CapDuoB".to_string()];
        // Send two lines to populate history
        b.key_with_reply(ChatKey::Enter, &roster, None);
        b.key_with_reply(ChatKey::Text("first".into()), &roster, None);
        b.key_with_reply(ChatKey::Enter, &roster, None);
        b.key_with_reply(ChatKey::Enter, &roster, None);
        b.key_with_reply(ChatKey::Text("second".into()), &roster, None);
        b.key_with_reply(ChatKey::Enter, &roster, None);
        // Start typing a draft, browse Up -> Up -> Down -> Down back to draft!
        b.key_with_reply(ChatKey::Enter, &roster, None);
        b.key_with_reply(ChatKey::Text("my draft".into()), &roster, None);
        b.key_with_reply(ChatKey::Up, &roster, None);
        assert_eq!(b.text, "second");
        b.key_with_reply(ChatKey::Up, &roster, None);
        assert_eq!(b.text, "first");
        b.key_with_reply(ChatKey::Down, &roster, None);
        assert_eq!(b.text, "second");
        b.key_with_reply(ChatKey::Down, &roster, None);
        assert_eq!(b.text, "my draft");
        b.key_with_reply(ChatKey::Escape, &roster, None);

        // /fps, /nopickup, /help return ClientCommand
        for (cmd, want) in [
            ("/fps", ClientCommand::ToggleFps),
            ("/nopickup", ClientCommand::ToggleNoPickup),
            ("/help", ClientCommand::Help),
        ] {
            b.key_with_reply(ChatKey::Enter, &roster, None);
            b.key_with_reply(ChatKey::Text(cmd.into()), &roster, None);
            assert_eq!(b.key_with_reply(ChatKey::Enter, &roster, None), ChatOutcome::Client(want));
        }

        // /r without prior whisper -> Notice
        b.key_with_reply(ChatKey::Enter, &roster, None);
        b.key_with_reply(ChatKey::Text("/r hello".into()), &roster, None);
        assert!(matches!(b.key_with_reply(ChatKey::Enter, &roster, None), ChatOutcome::Notice(_)));

        // /r with prior whisper from roster player -> Whisper command
        b.key_with_reply(ChatKey::Enter, &roster, Some("CapDuoB"));
        b.key_with_reply(ChatKey::Text("/r omw".into()), &roster, Some("CapDuoB"));
        assert!(matches!(
            b.key_with_reply(ChatKey::Enter, &roster, Some("CapDuoB")),
            ChatOutcome::Send(super::super::Action::Wire(WireCommand::Whisper { .. }))
        ));

        // /r with prior whisper from external realm friend -> Realm "/w ..."
        b.key_with_reply(ChatKey::Enter, &roster, Some("FriendOutside"));
        b.key_with_reply(ChatKey::Text("/r brb".into()), &roster, Some("FriendOutside"));
        assert_eq!(
            b.key_with_reply(ChatKey::Enter, &roster, Some("FriendOutside")),
            ChatOutcome::Realm("/w FriendOutside brb".into())
        );

        // /players commands route to Client(SetPlayers) or Notice on usage/invalid
        use crate::wire::chat_input::PlayersScaling;
        for (typed, expected) in [
            ("/players 6", ChatOutcome::Client(ClientCommand::SetPlayers(PlayersScaling::Custom(6)))),
            ("/players auto", ChatOutcome::Client(ClientCommand::SetPlayers(PlayersScaling::Auto))),
            ("/players 0", ChatOutcome::Client(ClientCommand::SetPlayers(PlayersScaling::Auto))),
            ("/players reset", ChatOutcome::Client(ClientCommand::SetPlayers(PlayersScaling::Auto))),
        ] {
            b.key_with_reply(ChatKey::Enter, &roster, None);
            b.key_with_reply(ChatKey::Text(typed.into()), &roster, None);
            assert_eq!(b.key_with_reply(ChatKey::Enter, &roster, None), expected, "{typed}");
        }
        for bad in ["/players", "/players 9", "/players bogus"] {
            b.key_with_reply(ChatKey::Enter, &roster, None);
            b.key_with_reply(ChatKey::Text(bad.into()), &roster, None);
            assert!(matches!(b.key_with_reply(ChatKey::Enter, &roster, None), ChatOutcome::Notice(_)), "{bad}");
        }
    }

    #[test]
    fn chat_box_caret_selection_copy_cut_paste_and_history_dedup() {
        let mut b = closed_box();
        let roster: Vec<String> = Vec::new();
        b.key(ChatKey::Enter, &roster);
        b.key(ChatKey::Text("café world".into()), &roster);
        assert_eq!(b.caret(), 10);

        // Move caret left into multibyte UTF-8 text, insert and delete cleanly.
        b.key(ChatKey::Home, &roster);
        assert_eq!(b.caret(), 0);
        b.key(ChatKey::Right, &roster);
        b.key(ChatKey::Right, &roster);
        b.key(ChatKey::Right, &roster);
        b.key(ChatKey::Right, &roster);
        b.key(ChatKey::Backspace, &roster);
        assert_eq!(b.text, "caf world");
        assert_eq!(b.caret(), 3);
        b.key(ChatKey::Text("é".into()), &roster);
        assert_eq!(b.text, "café world");
        b.key(ChatKey::Delete, &roster);
        assert_eq!(b.text, "caféworld");

        // Select "world" via SelectEnd, copy, cut, and paste replacement.
        b.key(ChatKey::SelectEnd, &roster);
        assert_eq!(b.selection_range(), Some((4, 9)));
        assert_eq!(b.copy_selection().as_deref(), Some("world"));
        assert_eq!(b.cut_selection().as_deref(), Some("world"));
        assert_eq!(b.text, "café");
        assert_eq!(b.selection_range(), None);
        b.key(ChatKey::SelectAll, &roster);
        assert_eq!(b.selection_range(), Some((0, 4)));
        b.key(ChatKey::Paste("hello\n\tthere".into()), &roster);
        assert_eq!(b.text, "hellothere");
        assert_eq!(b.caret(), 10);

        // Consecutive duplicate sends are deduplicated in recall history.
        b.key(ChatKey::Enter, &roster);
        for _ in 0..2 {
            b.key(ChatKey::Enter, &roster);
            b.key(ChatKey::Text("gg".into()), &roster);
            b.key(ChatKey::Enter, &roster);
        }
        assert_eq!(b.history, vec!["hellothere", "gg"]);

        // open_with clears stale draft and places caret at end.
        b.open_with("/w *Bob ");
        assert_eq!(b.open_cursor(), Some(("/w *Bob ", 8, None)));
        assert!(b.draft.is_empty());
    }

    /// Needs the installed game files; skipped without them. Draws the open box with the message lines.
    #[test]
    fn wire_chat_box_draws_the_installed_panel() {
        use d2r_ui::assets::GameReader;
        use d2r_ui::options::store::{MemBackend, Store};
        let reader = GameReader::new().expect("the installed game files");
        let settings = std::sync::Arc::new(std::sync::RwLock::new(Store::load(Box::new(MemBackend::default()), |_| None)));
        let mut overlay = super::super::window::configured_overlay(Box::new(reader), settings).expect("overlay");
        let mut b = ChatBox::load(&overlay.assets);
        let l = b.layout.as_ref().expect("installed chatpanelhd.json");
        assert_eq!((l.panel.x, l.panel.y), (40., 835.));
        assert_eq!((l.background.x, l.background.y, l.background.w, l.background.h), (0., 844., 1200., 90.));
        assert_eq!((l.input.x, l.input.y, l.input.w, l.input.h), (220., 854., 970., 70.));
        assert_eq!((l.background_color, l.max_len), ([0., 0., 0., 0.7], 256));
        let mut log = super::super::message_log::MessageLogPresenter::load(&overlay.assets);
        let lines: Vec<_> = ["CapDuoB joined our world. Diablo's minions grow stronger.", "CapDuoB: hello"]
            .iter()
            .enumerate()
            .map(|(i, t)| crate::wire::chat_view::MessageLine {
                text: t.to_string(),
                color: if i == 0 { 4 } else { 0 },
                kind: crate::wire::chat_view::LineKind::Event,
                at_ms: 0,
                seq: i as u64 + 1,
            })
            .collect();
        b.key(ChatKey::Enter, &[]);
        b.key(ChatKey::Text("/w CapDuoB meet me at the waypoint".into()), &[]);
        let (w, h) = (1920u32, 1080u32);
        let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| {
            log.draw_at(u, &lines, 0);
            b.draw(u);
        });
        let mut rgba = vec![0u8; (w * h * 4) as usize];
        d2r_ui::draw::raster(&out.list, overlay.glyphs(), &mut rgba, w, h);
        // The box: (40, 1679) to (1240, 1769) layout units at 1080 / 2160; its centre row is drawn.
        let s = h as f32 / 2160.;
        let (bx0, by0, bx1, by1) = ((40. * s) as u32, (1679. * s) as u32, (1240. * s).ceil() as u32, (1769. * s).ceil() as u32);
        let alpha = |x: u32, y: u32| rgba[((y * w + x) * 4 + 3) as usize];
        assert!(alpha((bx0 + bx1) / 2, (by0 + by1) / 2) > 0, "the box background");
        assert_eq!(alpha(bx0.saturating_sub(4), (by0 + by1) / 2), 0, "nothing left of the box");
        assert_eq!(alpha(bx1 + 4, (by0 + by1) / 2), 0, "nothing right of the box");
        if let Ok(dir) = std::env::var("WIRE_DUMP_DIR") {
            let path = std::path::Path::new(&dir).join("chat_box_1920x1080.rgba");
            std::fs::write(&path, &rgba).expect("dump");
            eprintln!("wire_chat_box: wrote {}", path.display());
        }
        b.key(ChatKey::Escape, &[]);
        let out = overlay.custom(&d2r_ui::ui::Input::default(), w, h, |u| b.draw(u));
        assert!(out.list.quads.is_empty(), "a closed box draws nothing");
    }
}
