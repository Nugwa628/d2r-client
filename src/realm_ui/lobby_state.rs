//! The lobby screens' host state: the channel members the worker reads from the chat statstrings,
//! the window's right click, and the lobby events that become realm messages. The layouts' `sound` fields (the
//! ChatGem's `cursor_lobby_gem_hd`) play through the realm window's own UI sound path.

use d2r_ui::frontend::lobby::members::LobbyMember;
use d2r_ui::frontend::lobby::LobbyEvent;

use super::worker::{LobbyCmd, LobbyReply};
use super::{Cmd, Frontend, Reply};

#[derive(Default)]
pub struct LobbyExt {
    /// the channel's other members, in the server's order
    pub members: Vec<LobbyMember>,
    /// the right click since the last frame, in pixels
    pub right_click: Option<[f32; 2]>,
}

impl LobbyExt {
    pub fn reply(&mut self, r: LobbyReply) {
        match r {
            LobbyReply::Members(m) => self.members = m,
        }
    }
}

/// The lobby events forwarded to the realm worker and frontend state.
pub fn on_lobby(f: &mut Frontend, e: LobbyEvent) {
    match e {
        // the client's own history line: kept like a server line
        LobbyEvent::Note(line) => f.reply(Reply::Chat(vec![line])),
        LobbyEvent::Rank { member, by_class } => f.send(Cmd::Lobby(LobbyCmd::Rank { member, by_class })),
        LobbyEvent::Filter { difficulty, search } => {
            f.games.clear();
            f.details = None;
            f.refreshed = f.now;
            f.send(Cmd::Lobby(LobbyCmd::Filter { difficulty: difficulty.min(2), search }));
        }
        // the own status (friends panel): `/dnd` and `/away` in order
        LobbyEvent::Commands(commands) => {
            for c in commands {
                f.send(Cmd::Chat(c));
            }
        }
        _ => {}
    }
}

/// A game process started: it learns the account and the friends list the realm window holds.
pub fn link_started(link: &mut crate::realm_link::RealmLink, f: &Frontend) {
    use crate::realm_link::ToGame;
    link.send(&ToGame::Account(f.account.clone()));
    link.send(&ToGame::Friends(f.friends.clone()));
}

/// The worker's replies the game shows: BNCS history lines (whispers, info lines while in a game) and the friends list.
pub fn to_game(link: &mut crate::realm_link::RealmLink, r: &Reply) {
    use crate::realm_link::ToGame;
    match r {
        Reply::Chat(lines) => link.send(&ToGame::Chat(lines.clone())),
        Reply::Friends(list) => link.send(&ToGame::Friends(list.clone())),
        Reply::Account(name) => link.send(&ToGame::Account(name.clone())),
        _ => {}
    }
}

/// The game's requests become realm commands.
pub fn from_game(link: &mut crate::realm_link::RealmLink, f: &mut Frontend) {
    use crate::realm_link::ToRealm;
    while let Ok(m) = link.requests.try_recv() {
        match m {
            ToRealm::Friends => f.send(Cmd::Friends),
            ToRealm::AddFriend(a) => f.send(Cmd::AddFriend(a)),
            ToRealm::RemoveFriend(a) => f.send(Cmd::RemoveFriend(a)),
            ToRealm::Chat(text) => f.send(Cmd::Chat(text)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_ui::frontend::chat::ChatLine;
    use d2r_ui::frontend::lobby::{GameDetailsRow, GameRow};

    #[test]
    fn filter_event_clears_stale_games_and_details_and_clamps_difficulty() {
        let mut f = Frontend::default();
        f.games = vec![GameRow { name: "stale-norm".into(), players: 3, ..Default::default() }];
        f.details = Some(GameDetailsRow { name: "stale-norm".into(), elapsed_s: 42, ..Default::default() });
        f.now = 12.5;
        f.refreshed = 0.0;

        on_lobby(&mut f, LobbyEvent::Filter { difficulty: 9, search: "baal".into() });

        assert!(f.games.is_empty(), "difficulty/filter switch must clear stale games immediately");
        assert!(f.details.is_none(), "difficulty/filter switch must clear stale details immediately");
        assert_eq!(f.refreshed, 12.5, "filter refresh resets periodic timer");
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::Lobby(LobbyCmd::Filter { difficulty: 2, search })] if search == "baal"
        ));
    }

    #[test]
    fn note_and_commands_forward_cleanly() {
        let mut f = Frontend::default();
        on_lobby(&mut f, LobbyEvent::Note(ChatLine::Gem(true)));
        assert_eq!(f.chat, vec![ChatLine::Gem(true)]);

        on_lobby(&mut f, LobbyEvent::Commands(vec!["/dnd".into(), "/away".into()]));
        assert!(matches!(
            f.outbox.as_slice(),
            [Cmd::Chat(a), Cmd::Chat(b)] if a == "/dnd" && b == "/away"
        ));
    }

    #[test]
    fn engine_lobby_character_select_login_and_members_fixes_work_end_to_end() {
        use d2r_ui::frontend::character_select::{CharacterSelect, RosterTab};
        use d2r_ui::frontend::lobby::{Lobby, TAB_CREATE};
        use d2r_ui::frontend::lobby::members::{LobbyMember, Members, FLAG_SQUELCHED};
        use d2r_ui::frontend::login::{Login, LoginEvent};
        use d2r_ui::frontend::text_input::TextKey;
        use d2r_ui::frontend::CharacterRow;

        // Create Game validation & difficulty gating + masked Debug output.
        let mut l = Lobby::open(TAB_CREATE);
        l.game_name.set_text("   ");
        assert_eq!(l.create_request_for(2), None);
        l.game_name.set_text("  cow-1 ");
        l.game_password.set_text("topsecret");
        l.difficulty = 2;
        l.max_players = 99;
        l.limit_level = true;
        l.level_difference = 200;
        let req = l.create_request_for(0).expect("normal-gated create request");
        assert_eq!((req.name.as_str(), req.difficulty, req.max_players, req.level_difference), ("cow-1", 0, 8, 99));
        let dbg = format!("{l:?}");
        assert!(!dbg.contains("topsecret") && dbg.contains("*********"), "{dbg}");

        // Search filter trims whitespace.
        let games = [GameRow { name: "Cow-1".into(), players: 3, ..Default::default() }, GameRow { name: "Baal".into(), players: 8, ..Default::default() }];
        l.search.set_text("   ");
        assert_eq!(l.shown_games(&games).len(), 2);
        l.search.set_text("  baal ");
        assert_eq!(l.shown_games(&games).len(), 1);

        // Lobby member strip pruning & case-insensitive flag refresh.
        let mut strip = Members::default();
        let alice = LobbyMember { user: "Alice*acct".into(), ..Default::default() };
        strip.selected = Some("alice*acct".into());
        strip.menu = Some((alice.clone(), [10., 20.]));
        let mut alice_muted = alice;
        alice_muted.user_flags = FLAG_SQUELCHED;
        strip.sync_members(&[alice_muted]);
        assert!(strip.menu.as_ref().is_some_and(|(m, _)| m.squelched()));
        strip.sync_members(&[]);
        assert!(strip.selected.is_none() && strip.menu.is_none());

        // Character Select name-based persistence across reorders & Online/Offline switches.
        let row = |name: &str| CharacterRow { name: name.into(), class: 1, level: 10, expansion: true, ..Default::default() };
        let mut sel = CharacterSelect::default();
        let initial = vec![row("Alpha"), row("Bravo"), row("Charlie")];
        sel.reconcile_selection(&initial);
        assert!(sel.select_by_name("Charlie", &initial));
        let reordered = vec![row("Charlie"), row("Alpha"), row("Bravo")];
        sel.reconcile_selection(&reordered);
        assert_eq!((sel.selected, sel.selected_name()), (Some(0), Some("Charlie")));
        sel.set_roster(RosterTab::Offline);
        sel.reconcile_selection(&[row("Local")]);
        sel.set_roster(RosterTab::Online);
        sel.reconcile_selection(&[row("Alpha"), row("Charlie")]);
        assert_eq!((sel.selected, sel.selected_name()), (Some(1), Some("Charlie")));

        // Busy Login ignores text edits while preserving Escape quit.
        let mut login = Login::new("acc", Some("pw"));
        login.busy = true;
        assert_eq!(login.key(TextKey::Char('x')), None);
        assert_eq!(login.take_password(), "pw");
        assert_eq!(login.key(TextKey::Escape), Some(LoginEvent::Quit));
    }
}
