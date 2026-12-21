//! The in-game chat window and friends panel,
//! drawn with `d2r_ui::frontend::game_chat` and `frontend::friends`.
//!
//! - **Lines.** The D2GS lines (`crate::wire::chat_view`, 0x26 chat and 0x5A events) and the realm's BNCS lines
//!   (`crate::realm_link`: whispers and info lines while in a game) are kept in arrival order (500 lines, the
//!   lobby history's limit). 0x26 chat (types 1 and 4) is the "Game" channel (`@GameChat`). Events, party lines,
//!   whispers and BNCS lines have no channel (HYPOTHESIS for whispers: no reference capture shows one).
//! - **Colours.** D2GS lines use the installed `TooltipStyle` colours. Chat and whispers also accept the extra
//!   inline chat colours and PvPGN pipes, with `|r` restoring the line's base colour. BNCS lines take the lobby
//!   history's colours (`frontend::chat::runs`).
//! - **Closed** shows the last 10 seconds of the All view (`super::message_log::SHOW_MS`).
//! - **Open** shows the filter, history and input text. Enter opens the window or sends the typed line
//!   (`super::chat_box`).
//! - **Trade** hides recent lines while chat is closed. Open chat still shows history over the trade window.
//! - **Friends** toggles the friends panel at its `inGamePosition`. The
//!   list, add, remove and the own status go through the realm window's BNCS session (`crate::realm_link`);
//!   without the realm window (a game started on its own) the list stays empty and the requests are dropped.
//!   Whisper puts `/w *account ` into the chat box; the chat box sends that realm command through the link.
//! - **Realm commands.** A typed line `chat_input::parse_line` hands to the realm (`/w *account text` for a name
//!   outside the game, `/f`, `/dnd`, `/away`, ...) goes to the realm window's BNCS session.
//!
//! UNRESOLVED: the "Trade" channel and BNCS channel lines in a game (the 1.14d realm client leaves chat when it
//! joins a game, so the filter lists "Game" only); the recently-played, blocked and invitation lists (empty groups).

use std::time::Instant;

use d2r_ui::assets::Assets;
use d2r_ui::frontend::chat;
use d2r_ui::frontend::friends::{self, FriendRow, Friends, FriendsAction, FriendsView};
use d2r_ui::frontend::game_chat::{self, GameChat, GameChatAction, GameChatView, GameLine};
use d2r_ui::frontend::text_input::TextKey;
use d2r_ui::frontend::tree::Tree;
use d2r_ui::item_tooltip::{chat_runs, code_tint, runs as tooltip_runs, Look};
use d2r_ui::ui::Ui;

use crate::realm_link::{GameLink, ToGame, ToRealm};
use crate::wire::chat_view::{LineKind, MessageLine};

use super::message_log::SHOW_MS;

/// The lobby history's limit (`frontend::chat::HISTORY`).
const HISTORY: usize = chat::HISTORY;
/// The "Game" channel's index in the filter list.
const GAME: usize = 0;

struct Trees {
    panel: Tree,
    log: Tree,
    friends: Tree,
    add: Tree,
    menu: Tree,
}

pub struct ChatWindow {
    trees: Option<Trees>,
    chat: GameChat,
    friends: Friends,
    link: GameLink,
    account: String,
    friend_rows: Vec<FriendRow>,
    /// lines with the ms (since `start`) they arrived
    history: Vec<(u64, GameLine)>,
    /// the last D2GS line number taken
    seen_seq: u64,
    channels: Vec<String>,
    keys: Vec<TextKey>,
    reported: Vec<u8>,
    start: Instant,
    /// Scrollback line offset while the persistent message log (`M`) is expanded.
    scroll_offset: usize,
    /// Sender name of the most recent incoming BNCS/realm whisper (`ChatLine::WhisperFrom`).
    last_realm_whisper: Option<String>,
}

/// Resolves the active `/r` reply target, preferring an in-game whisper sender when present
/// and falling back to the latest BNCS/realm whisper sender.
pub fn effective_last_whisper<'a>(d2gs: Option<&'a str>, realm: Option<&'a str>) -> Option<&'a str> {
    d2gs.filter(|s| !s.is_empty()).or_else(|| realm.filter(|s| !s.is_empty()))
}

pub fn chat_visible(open: bool, trading: bool) -> bool {
    open || !trading
}

impl ChatWindow {
    pub fn load(a: &Assets) -> Self {
        Self::with_link(a, GameLink::start())
    }

    pub fn with_link(a: &Assets, link: GameLink) -> Self {
        let trees = (|| -> Result<Trees, String> {
            Ok(Trees {
                panel: Tree::load(a, game_chat::FILE)?,
                log: Tree::load(a, game_chat::LOG_FILE)?,
                friends: Tree::load(a, friends::FILE)?,
                add: Tree::load(a, friends::ADD_FILE)?,
                menu: Tree::load(a, friends::MENU_FILE)?,
            })
        })()
        .map_err(|e| eprintln!("d2r-client presentation: chat window: {e}"))
        .ok();
        ChatWindow {
            trees,
            chat: GameChat::default(),
            friends: Friends::default(),
            link,
            account: String::new(),
            friend_rows: Vec::new(),
            history: Vec::new(),
            seen_seq: 0,
            channels: vec![a.text("@GameChat")],
            keys: Vec::new(),
            reported: Vec::new(),
            start: Instant::now(),
            scroll_offset: 0,
            last_realm_whisper: None,
        }
    }

    pub fn is_linked(&self) -> bool {
        self.link.linked()
    }

    /// Most recent incoming BNCS/realm whisper sender (for `/r` reply alongside D2GS whispers).
    pub fn last_whisper_from(&self) -> Option<&str> {
        self.last_realm_whisper.as_deref()
    }

    /// Reload chat window & friends trees live when Large Font Mode toggles.
    pub fn reload_layouts(&mut self, a: &Assets) {
        self.trees = (|| -> Result<Trees, String> {
            Ok(Trees {
                panel: Tree::load(a, game_chat::FILE)?,
                log: Tree::load(a, game_chat::LOG_FILE)?,
                friends: Tree::load(a, friends::FILE)?,
                add: Tree::load(a, friends::ADD_FILE)?,
                menu: Tree::load(a, friends::MENU_FILE)?,
            })
        })()
        .ok();
    }

    /// Append an immediate local client feedback line (e.g. `/fps`, `/nopickup`, `/help`, `/r`)
    /// so it displays in BOTH the closed chat HUD and the open `All` chat window.
    pub fn push_local(&mut self, text: impl Into<String>, color: [f32; 4]) {
        let now = self.now();
        self.push(now, GameLine { runs: vec![(text.into(), color)], channel: None });
    }

    /// Mouse-wheel scrollback while the persistent message log (`M`) is expanded.
    pub fn scroll_wheel(&mut self, notches: i32) {
        if notches > 0 {
            self.scroll_offset = self.scroll_offset.saturating_add(notches as usize * 2);
        } else if notches < 0 {
            self.scroll_offset = self.scroll_offset.saturating_sub((-notches) as usize * 2);
        }
    }

    pub fn reset_scroll(&mut self) {
        self.scroll_offset = 0;
    }

    /// True while any closed-HUD chat line is inside its smooth fade-out tail.
    pub fn has_fading_lines(&self, open: bool, trading: bool, expanded: bool) -> bool {
        if open || trading || expanded || !crate::wire::chat_input::chat_commands_on() {
            return false;
        }
        let now = self.now();
        let fade_start = SHOW_MS.saturating_sub(super::message_log::FADE_TAIL_MS);
        self.history.iter().any(|(at, _)| {
            let age = now.saturating_sub(*at);
            age >= fade_start && age < SHOW_MS
        })
    }

    fn now(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    fn push(&mut self, at: u64, line: GameLine) {
        self.history.push((at, line));
        if self.history.len() > HISTORY {
            let extra = self.history.len() - HISTORY;
            self.history.drain(..extra);
        }
    }

    /// Read-only view of accumulated chat history lines with arrival timestamps (ms).
    pub fn history(&self) -> &[(u64, GameLine)] {
        &self.history
    }

    /// Takes the new D2GS lines and the realm link's messages.
    pub fn update(&mut self, a: &Assets, lines: &[MessageLine]) {
        let now = self.now();
        let look = Look::from_assets(a);
        let white = [1.; 4];
        let seen = self.seen_seq;
        for l in lines.iter().filter(|l| l.seq > seen) {
            self.seen_seq = l.seq;
            let base = match char::from_digit(u32::from(l.color), 10).and_then(code_tint) {
                Some(t) => look.color(t),
                None => {
                    if !self.reported.contains(&l.color) {
                        self.reported.push(l.color);
                        eprintln!("d2r-client presentation: chat window: colour index {} unresolved, white kept", l.color);
                    }
                    white
                }
            };
            let mut unresolved = Vec::new();
            let runs = match l.kind {
                LineKind::Chat | LineKind::Whisper => chat_runs(&l.text, base, &look, &mut unresolved),
                LineKind::Event | LineKind::Party => tooltip_runs(&l.text, base, &look, &mut unresolved),
            };
            let channel = matches!(l.kind, LineKind::Chat).then_some(GAME);
            self.push(now, GameLine { runs, channel });
        }
        for m in self.link.poll() {
            match m {
                ToGame::Account(name) => self.account = name,
                ToGame::Friends(list) => self.friend_rows = list,
                ToGame::Chat(list) => {
                    for line in list {
                        if let chat::ChatLine::WhisperFrom { who, .. } = &line {
                            let clean = crate::wire::chat_view::strip_colors(who);
                            let trimmed = clean.trim();
                            if !trimmed.is_empty() {
                                self.last_realm_whisper = Some(trimmed.to_owned());
                            }
                        }
                        self.push(now, GameLine { runs: chat::runs(a, &line, white), channel: None });
                    }
                }
            }
        }
    }

    /// A realm command typed into the chat box (`chat_input::ChatLine::Realm`).
    pub fn realm_command(&mut self, line: String) {
        let notice = if !self.link.linked() {
            eprintln!("d2r-client chat: realm command without the realm window, not sent");
            "no realm session: the realm command was not sent"
        } else if d2_bnet::wire::text_bytes(&line, "text").is_err() {
            // SID_CHATCOMMAND requires a NUL-free byte string. Reject before queuing it.
            eprintln!("d2r-client chat: realm command text is not representable in BNCS, not sent");
            "the realm command was not sent"
        } else {
            self.link.send(&ToRealm::Chat(line));
            return;
        };
        self.push(self.now(), GameLine { runs: vec![(notice.into(), [1., 0.3, 0.3, 1.])], channel: None });
    }

    /// Clear the chat's secondary controls when trading takes or releases focus.
    pub fn close_trade_children(&mut self) {
        self.friends.open = false;
        self.friends.adding = None;
        self.friends.menu = None;
        self.friends.status_open = false;
        self.clear_keys();
    }

    pub fn clear_keys(&mut self) {
        self.keys.clear();
    }

    /// The friends add modal takes the keys while it is open.
    pub fn wants_keys(&self) -> bool {
        self.friends.open && self.friends.adding.is_some()
    }

    /// Hit test the chat layers before drawing a lower panel at the same cursor.
    pub fn covers(&mut self, u: &Ui<'_>, chat_open: bool) -> bool {
        let Some(t) = &self.trees else { return false };
        (chat_open && self.chat.covers(u, &t.panel, u.input.cursor))
            || Self::friends_cover(&mut self.friends, u, t)
    }

    fn friends_cover(friends: &mut Friends, u: &Ui<'_>, t: &Trees) -> bool {
        if !friends.open {
            return false;
        }
        friends.anchor = friends::in_game_anchor(u, &t.friends);
        friends.covers(u, &t.friends, &t.menu, u.input.cursor)
    }

    pub fn key(&mut self, k: TextKey) {
        self.keys.push(k);
    }

    /// Under the HUD (HUDMessagePanel priority -2), hide the closed window's recent lines while trading or
    /// while the window is open. When `expanded` is true (Round 42 `M` persistent Message Log toggle), draw the full
    /// history over the installed `MessageBackground` backdrop bypassing the 10 s `SHOW_MS` expiry.
    pub fn draw_closed(&mut self, u: &mut Ui<'_>, lines: Option<&[MessageLine]>, open: bool, trading: bool, expanded: bool) {
        self.update(u.assets, lines.unwrap_or(&[]));
        if !open {
            self.chat.reset_transient();
        }
        let Some(t) = &self.trees else { return };
        if open || trading {
            return;
        }
        if expanded {
            let all: Vec<GameLine> = self.history.iter().map(|(_, l)| l.clone()).collect();
            game_chat::draw_log_expanded_scrolled(u, &t.log, &all, &self.channels, &mut self.scroll_offset);
            return;
        }
        self.scroll_offset = 0;
        let now = self.now();
        let recent: Vec<GameLine> = self
            .history
            .iter()
            .filter_map(|(at, l)| {
                let age = now.saturating_sub(*at);
                if age >= SHOW_MS {
                    return None;
                }
                let alpha = super::message_log::line_fade_alpha(age, false);
                if alpha <= 0.0 {
                    return None;
                }
                let mut line = l.clone();
                if alpha < 0.999 {
                    for (_, color) in &mut line.runs {
                        color[3] *= alpha;
                    }
                }
                Some(line)
            })
            .collect();
        if !recent.is_empty() {
            game_chat::draw_closed(u, &t.log, &recent, &self.channels);
        }
    }

    /// Over the panels (ChatPanel priority 1999999999): the open window and the friends panel. `text` is the chat
    /// box's line while it is open; returns the line the friends panel's Whisper puts into the box. `over` is set
    /// when the pointer is over the window or the panel.
    pub fn draw_open(&mut self, u: &mut Ui<'_>, text: Option<&str>, over: &mut bool) -> Option<String> {
        let cursor = text.map(|t| (t, t.chars().count(), None));
        self.draw_open_with_cursor(u, cursor, over)
    }

    /// Like [`Self::draw_open`], forwarding the chat box's live caret index and selection range.
    pub fn draw_open_with_cursor(
        &mut self,
        u: &mut Ui<'_>,
        cursor: Option<(&str, usize, Option<(usize, usize)>)>,
        over: &mut bool,
    ) -> Option<String> {
        let Some(t) = &self.trees else { return None };
        let mut whisper = None;
        if let Some((text, caret, selection)) = cursor {
            self.chat.set_cursor(caret, selection);
            let lines: Vec<GameLine> = self.history.iter().map(|(_, l)| l.clone()).collect();
            let v = GameChatView { lines: &lines, channels: &self.channels, send: GAME, input: text };
            *over |= self.chat.covers(u, &t.panel, u.input.cursor);
            if self.chat.draw(u, &t.panel, &t.log, &v) == Some(GameChatAction::ToggleFriends) {
                self.friends.open = !self.friends.open;
                if self.friends.open {
                    self.link.send(&ToRealm::Friends);
                }
            }
        }
        if self.friends.open {
            *over |= Self::friends_cover(&mut self.friends, u, t);
            let keys = std::mem::take(&mut self.keys);
            let v = FriendsView { me: &self.account, friends: &self.friend_rows, recent: &[] };
            match self.friends.draw(u, &t.friends, &t.add, &t.menu, &v, &keys) {
                Some(FriendsAction::Add(a)) => self.link.send(&ToRealm::AddFriend(a)),
                Some(FriendsAction::Remove(a)) => self.link.send(&ToRealm::RemoveFriend(a)),
                Some(FriendsAction::Whisper(a)) => whisper = Some(format!("/w *{a} ")),
                Some(FriendsAction::Status(commands)) => {
                    for c in commands {
                        self.link.send(&ToRealm::Chat(c));
                    }
                }
                Some(FriendsAction::Close) | None => {}
            }
        }
        whisper
    }
}

#[cfg(test)]
mod history_tests;

/// Exercise the trade rule and line model without the GPU.
#[cfg(test)]
mod tests {
    use super::*;

    fn line(seq: u64, kind: LineKind, text: &str) -> MessageLine {
        MessageLine { text: text.into(), color: 0, kind, at_ms: 0, seq }
    }

    #[test]
    fn chat_location_reset_uses_default_even_with_a_coloured_base() {
        use d2r_ui::item_tooltip::Tint;

        d2r_assets::gamefiles::require();
        let reader = d2r_ui::assets::GameReader::new().expect("installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let look = Look::from_assets(&assets);
        let (_realm, link) = crate::realm_link::RealmLink::local_pair();
        let mut w = ChatWindow::with_link(&assets, link);
        let mut message = line(1, LineKind::Chat, "At \u{ff}c;Act 1\u{ff}c0 and \u{ff}c;Stone Ridge\u{ff}c0!|r End");
        message.color = 3;
        w.update(&assets, &[message]);
        let base = look.color(Tint::Magic);
        let default = look.color(Tint::Default);
        let purple = [174. / 255., 0., 1., 1.];
        assert_eq!(w.history[0].1.channel, Some(GAME));
        assert_eq!(
            w.history[0].1.runs,
            vec![
                ("At ".to_owned(), base),
                ("Act 1".to_owned(), purple),
                (" and ".to_owned(), default),
                ("Stone Ridge".to_owned(), purple),
                ("!".to_owned(), default),
                (" End".to_owned(), base),
            ]
        );
    }

    #[test]
    fn game_chat_is_the_game_channel_and_lines_are_taken_once() {
        let reader = d2r_ui::assets::GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut w = ChatWindow::load(&assets);
        let lines = vec![line(1, LineKind::Event, "Corrupted tremors"), line(2, LineKind::Chat, "Scampi: hi")];
        w.update(&assets, &lines);
        w.update(&assets, &lines);
        assert_eq!(w.history.len(), 2);
        assert_eq!(w.history[0].1.channel, None);
        assert_eq!(w.history[1].1.channel, Some(GAME));
        assert_eq!(w.channels, ["Game"]);
    }

    #[test]
    fn realm_whisper_tracks_clean_reply_target_and_effective_fallback() {
        assert_eq!(effective_last_whisper(Some("InGame"), Some("RealmFriend")), Some("InGame"));
        assert_eq!(effective_last_whisper(None, Some("RealmFriend")), Some("RealmFriend"));
        assert_eq!(effective_last_whisper(Some(""), Some("RealmFriend")), Some("RealmFriend"));
        assert_eq!(effective_last_whisper(None, None), None);

        let reader = d2r_ui::assets::GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let (mut realm, link) = crate::realm_link::RealmLink::local_pair();
        let mut w = ChatWindow::with_link(&assets, link);
        realm.send(&ToGame::Chat(vec![chat::ChatLine::WhisperFrom {
            who: " ÿc4Ally*Accÿc0 ".into(),
            text: "ready?".into(),
        }]));
        w.update(&assets, &[]);
        assert_eq!(w.last_whisper_from(), Some("Ally*Acc"));
    }

    #[test]
    fn global_chat_broadcast_renders_exact_rgb_runs_in_chat_window() {
        let profile = d2r_ui::jsonc::Profile::from_value(
            d2r_ui::jsonc::parse(
                r#"{ "FontColorLightBlue": { "r": 100, "g": 180, "b": 255, "a": 255 } }"#,
            )
            .unwrap(),
        );
        let assets = Assets::synthetic(profile, Vec::new(), std::collections::HashMap::new());
        let (mut realm, link) = crate::realm_link::RealmLink::local_pair();
        let mut linked_window = ChatWindow::with_link(&assets, link);
        assert!(linked_window.is_linked());

        let global_line = chat::ChatLine::Broadcast(
            "|c00FFA500[Global] |c00FFCC66Hero: |c00FFE8C0200ed | 15ias".into(),
        );
        let plain_broadcast = chat::ChatLine::Broadcast("[Global] Fake: spoofed".into());
        realm.send(&ToGame::Chat(vec![global_line, plain_broadcast]));
        linked_window.update(&assets, &[]);

        assert_eq!(linked_window.history.len(), 2);
        assert_eq!(linked_window.history[0].1.channel, None);
        assert_eq!(
            linked_window.history[0].1.runs,
            vec![
                ("[Global] ".to_owned(), [1.0, 165.0 / 255.0, 0.0, 1.0]),
                ("Hero: ".to_owned(), [1.0, 204.0 / 255.0, 102.0 / 255.0, 1.0]),
                ("200ed | 15ias".to_owned(), [1.0, 232.0 / 255.0, 192.0 / 255.0, 1.0]),
            ]
        );
        assert_eq!(
            linked_window.history[1].1.runs,
            vec![(
                "[Global] Fake: spoofed".to_owned(),
                [100.0 / 255.0, 180.0 / 255.0, 1.0, 1.0],
            )]
        );
    }
}
