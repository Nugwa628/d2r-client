//! The live check's lobby steps, run by `d2r-client realm --check` after the ladder step: the chat
//! gem, a channel join and back, then with a second account in the channel its member entry (statstring), a
//! whisper to it, its global and class rank, block and unblock, the member menu; in the joined game's list the
//! Join filter (MCP_GAMELIST with the search text).
//!
//! The second account comes after the credentials on stdin: account, password and character, one line each (the
//! driver makes it with the hero tool; the password is never printed or written). Without them the member steps
//! are skipped and logged so.

use std::io::BufRead;
use std::time::{Duration, Instant};

use d2r_ui::frontend::chat::ChatLine;
use d2r_ui::frontend::lobby::members;
use d2r_ui::frontend::lobby::LobbyEvent;

use super::{Check, Cmd, GameClient, Reply, Worker};
use crate::realm_link::{ToGame, ToRealm};

const CHANNEL: &str = "lobby";

fn login_stage(front: &mut super::Frontend) -> Result<&mut super::login::LoginStage, String> {
    front.login.as_mut().ok_or_else(|| "the sign-in screen closed".to_string())
}

fn member_credentials() -> Option<(String, String, String)> {
    let stdin = std::io::stdin();
    let mut lines = stdin.lock().lines();
    let mut next = || lines.next().and_then(Result::ok).map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    Some((next()?, next()?, next()?))
}

impl Check<'_> {
    /// `--check --login-screen`: the piped account goes through the sign-in screen. The steps: type it in (the
    /// password box shows stars), Create New Account (the server creates it), the same name again (the server's
    /// refusal shows), Log In with a wrong password (the screen stays with the reason), then Log In with Save
    /// password. With a moved settings folder (`D2R_SETTINGS_DIR`) the saved file is read back: the account in plain
    /// text, the password through the platform store (DPAPI on Windows, the sealed `0600` file on Linux), and no
    /// plain password in the file. The password is never logged.
    pub(super) fn lobby_login(&mut self) -> Result<(), String> {
        use d2r_ui::frontend::login::{Login, LoginEvent, Message};
        use d2r_ui::frontend::text_input::TextKey;
        let Some((account, password)) = self.front.login.as_mut().and_then(|s| s.script.take()) else { return Ok(()) };
        {
            let s = login_stage(&mut self.front)?;
            s.form = Login::default();
            let keys = account.chars().map(TextKey::Char).chain([TextKey::Tab]).chain(password.chars().map(TextKey::Char));
            for k in keys {
                s.form.key(k);
            }
            if s.form.account.text() != account || s.form.password_shown() != "*".repeat(password.chars().count()) {
                return Err(format!("login: the boxes show {:?} / {} characters after typing", s.form.account.text(), s.form.password_shown().len()));
            }
        }
        self.log.push(format!("login: typed {account} and a masked password of {} characters", password.chars().count()));
        self.shot("login-typed.png")?;
        let message = |c: &mut Self| c.front.login.as_ref().and_then(|s| s.form.message.clone());
        // the account creation (mandatory email form, then its own short BNCS session)
        let email = format!("{}@realm.invalid", account.to_lowercase());
        let mut answers = Vec::new();
        for attempt in ["create", "create again"] {
            {
                let s = login_stage(&mut self.front)?;
                s.event(LoginEvent::CreateAccount);
                s.account.form.set_text(2, &email);
                let ev = s.account.form.submit().ok_or_else(|| format!("login: {attempt}: create account form did not submit"))?;
                let (server, classic) = (self.friend_auth.0.clone(), self.friend_auth.1.clone());
                s.account.event(ev, &server, &classic);
            }
            let end = Instant::now() + Duration::from_secs(30);
            while login_stage(&mut self.front)?.busy() {
                if Instant::now() > end {
                    return Err(format!("login: {attempt}: no answer in 30 s"));
                }
                login_stage(&mut self.front)?.account_poll();
                std::thread::sleep(Duration::from_millis(50));
            }
            let m = {
                let s = login_stage(&mut self.front)?;
                if s.account.open {
                    let err = s.account.form.message.clone();
                    s.account.open = false;
                    err
                } else {
                    s.form.message.clone()
                }
            };
            self.log.push(format!("login: {attempt}: {m:?}"));
            self.shot(&format!("login-{}.png", attempt.replace(' ', "-")))?;
            answers.push(m);
        }
        if answers[0] != Some(Message::Info("Account created.".into())) {
            return Err(format!("login: the account was not created: {:?}", answers[0]));
        }
        if !matches!(answers[1], Some(Message::Error(_))) {
            return Err(format!("login: creating the same name again was not refused: {:?}", answers[1]));
        }
        // a wrong password, then the right one with Save password
        for (step, wrong) in [("wrong password", true), ("log in", false)] {
            let s = login_stage(&mut self.front)?;
            s.form.set_password(&if wrong { format!("{password}x") } else { password.clone() });
            s.form.save_password = !wrong;
            s.event(LoginEvent::LogIn);
            let w = super::login::take_worker(&mut self.front).ok_or_else(|| format!("login: {step}: Log In started no session"))?;
            self.worker = w;
            if wrong {
                self.wait(step, |f| f.login.as_ref().is_none_or(|s| !s.busy()))?;
                let m = message(self);
                self.log.push(format!("login: {step}: {m:?}"));
                self.shot("login-wrong-password.png")?;
                if !matches!(m, Some(Message::Error(_))) {
                    return Err(format!("login: a wrong password did not stay on the screen: {m:?}"));
                }
            } else {
                let saved = login_stage(&mut self.front)?.save_dir().map(|d| d.to_path_buf()).zip(Some(login_stage(&mut self.front).map(|s| s.server().to_string())));
                self.wait(step, |f| f.login.is_none())?;
                self.log.push(format!("login: signed in as {}", self.front.account));
                match saved {
                    Some((dir, Ok(server))) => {
                        let text = std::fs::read_to_string(dir.join(super::login::SAVE_FILE)).map_err(|e| format!("login: the saved sign-in: {e}"))?;
                        let back = super::login::load(&dir, &server);
                        let round_trip = back.as_ref().is_some_and(|b| b.account == account && b.password.as_deref() == Some(password.as_str()));
                        if !round_trip || text.contains(password.as_str()) {
                            return Err(format!("login: the saved sign-in does not hold the account and the password ({}; account {:?})", super::login::PASSWORD_BACKEND, back.map(|b| b.account)));
                        }
                        self.log.push(format!("login: saved sign-in {}: account in plain text, password {} and opens to the typed one, no plain password in the file", dir.join(super::login::SAVE_FILE).display(), super::login::PASSWORD_BACKEND));
                    }
                    _ => self.log.push("login: the settings folder is not moved (D2R_SETTINGS_DIR): nothing saved".into()),
                }
            }
        }
        Ok(())
    }

    pub(super) fn lobby(&mut self) -> Result<(), String> {
        self.front.lobby.gem = true;
        self.front.on_lobby(LobbyEvent::Note(ChatLine::Gem(true)));
        let home = self.front.channel.clone();
        self.front.on_lobby(LobbyEvent::JoinChannel(CHANNEL.into()));
        self.wait("channel join", |f| f.channel.eq_ignore_ascii_case(CHANNEL))?;
        self.log.push(format!("lobby: joined {:?} from {home:?}", self.front.channel));
        self.shot("lobby-channel.png")?;
        self.front.on_lobby(LobbyEvent::JoinChannel(home.clone()));
        self.wait("channel back", |f| f.channel.eq_ignore_ascii_case(&home))?;
        match member_credentials() {
            Some((account, password, character)) => self.member_steps(account, password, &character)?,
            None => self.log.push("lobby: no second account on stdin, member steps skipped".into()),
        }
        self.front.lobby.gem = false;
        self.front.on_lobby(LobbyEvent::Note(ChatLine::Gem(false)));
        Ok(())
    }

    /// In the joined game (refs 31 to 36): a said line through D2GS (C2S 0x15, the server's 0x26 in the console's
    /// message log), then the realm session in game: the friends status commands (`/dnd`, `/away`, each twice), the
    /// friends list and a whisper to the own account. Each BNCS reply goes through the in-game link's encoding
    /// (`crate::realm_link`) and must decode to the same message.
    pub(super) fn lobby_in_game(&mut self, game: &mut GameClient) -> Result<(), String> {
        const SAID: &str = "lobby game chat";
        game.input(&format!("say {SAID}"))?;
        std::thread::sleep(Duration::from_millis(1500));
        game.input("log")?;
        let end = Instant::now() + Duration::from_secs(5);
        let mut echoed = None;
        while echoed.is_none() {
            match game.lines.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(l) if l.starts_with("W log ") && l.contains(SAID) => echoed = Some(l),
                Ok(l) if l.starts_with("W c2s 15") || l.starts_with("W chat") || l.starts_with("W refused") => self.log.push(format!("lobby: in game, console {l}")),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        self.log.push(format!("lobby: in game, said line through 0x15, 0x26 in the message log: {echoed:?}"));
        let mut link_ok = true;
        for c in ["/dnd", "/dnd", "/away", "/away"] {
            let seen = self.front.chat.len();
            self.front.on_lobby(LobbyEvent::Commands(vec![c.to_string()]));
            self.settle(Duration::from_millis(1500));
            let said: Vec<ChatLine> = self.front.chat[seen..].to_vec();
            let m = ToGame::Chat(said.clone());
            link_ok &= ToGame::decode(&m.encode()).as_ref() == Some(&m);
            link_ok &= ToRealm::decode(&ToRealm::Chat(c.into()).encode()) == Some(ToRealm::Chat(c.into()));
            // The session refuses SID_CHATCOMMAND outside a channel.
            let refused = self.front.notice.take().map(|n| n.prompt);
            self.log.push(format!("lobby: in game, {c} -> server said {said:?}, refused {refused:?}"));
        }
        let seen = self.front.friends_seen;
        self.front.outbox.push(Cmd::Friends);
        let listed = self.wait("in-game friends", |f| f.friends_seen > seen);
        let m = ToGame::Friends(self.front.friends.clone());
        link_ok &= ToGame::decode(&m.encode()).as_ref() == Some(&m);
        self.log.push(format!("lobby: in game, friends list {} ({} rows)", match &listed { Ok(()) => "read".to_string(), Err(e) => format!("not read: {e}") }, self.front.friends.len()));
        let seen = self.front.chat.len();
        let account = self.front.account.clone();
        self.front.on_lobby(LobbyEvent::Chat(format!("/w *{account} lobby in-game whisper")));
        let whispered = self.wait("in-game whisper", |f| f.chat[seen..].iter().any(|l| matches!(l, ChatLine::WhisperFrom { .. } | ChatLine::Error(_))));
        let lines: Vec<ChatLine> = self.front.chat[seen..].to_vec();
        let m = ToGame::Chat(lines.clone());
        link_ok &= ToGame::decode(&m.encode()).as_ref() == Some(&m);
        let refused = self.front.notice.take().map(|n| n.prompt);
        self.log.push(format!("lobby: in game, whisper to the own account {}: {lines:?}, refused {refused:?}", if whispered.is_ok() { "answered" } else { "no answer" }));
        self.log.push(format!("lobby: in game, every reply decodes through the link: {link_ok}"));
        if !link_ok {
            return Err("in-game link: a message did not round-trip".into());
        }
        if echoed.is_none() {
            return Err("in game: the said line did not come back in 0x26".into());
        }
        Ok(())
    }

    /// The second account's character enters the channel; the steps on its member entry.
    fn member_steps(&mut self, account: String, password: String, character: &str) -> Result<(), String> {
        let (server, classic) = self.friend_auth.clone();
        let other = Worker::spawn(server, account.clone(), password, false, classic);
        let end = Instant::now() + Duration::from_secs(30);
        let listed = loop {
            match other.replies.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(Reply::Characters(rows)) => break rows.iter().any(|(r, _)| r.name.eq_ignore_ascii_case(character)),
                Ok(Reply::Closed(e, _)) => return Err(format!("second account: {e}")),
                Ok(_) => {}
                Err(_) => return Err("second account: no character list in 30 s".into()),
            }
        };
        if !listed {
            return Err("second account: its character is not listed".into());
        }
        other.send(Cmd::ChooseCharacter(character.to_string()));
        self.wait("member in the channel", |f| f.lobby_ext.members.iter().any(|m| m.character.eq_ignore_ascii_case(character)))?;
        let m = self.front.lobby_ext.members.iter().find(|m| m.character.eq_ignore_ascii_case(character)).cloned().expect("listed");
        self.log.push(format!(
            "lobby: member {} class {:?} level {} hardcore {} expansion {} progression {} title {:?}, {} members",
            m.character,
            m.class,
            m.level,
            m.hardcore(),
            m.expansion(),
            m.progression(),
            members::title_key(&m),
            self.front.lobby_ext.members.len()
        ));
        self.shot("lobby-members.png")?;
        // a whisper to the member's account; its worker reads it
        let seen = self.front.chat.len();
        self.front.on_lobby(LobbyEvent::Chat(format!("/w *{account} lobby whisper")));
        self.wait("whisper", |f| f.chat[seen..].iter().any(|l| matches!(l, ChatLine::WhisperTo { .. } | ChatLine::Error(_))))?;
        let sent = self.front.chat[seen..].iter().any(|l| matches!(l, ChatLine::WhisperTo { .. }));
        let end = Instant::now() + Duration::from_secs(5);
        let mut heard = false;
        while !heard {
            match other.replies.recv_timeout(end.saturating_duration_since(Instant::now())) {
                Ok(Reply::Chat(lines)) => heard = lines.iter().any(|l| matches!(l, ChatLine::WhisperFrom { text, .. } if text == "lobby whisper")),
                Ok(_) => {}
                Err(_) => break,
            }
        }
        self.log.push(format!("lobby: whisper to the member sent {sent}, received by the member {heard}"));
        // ranks
        for by_class in [false, true] {
            let seen = self.front.chat.len();
            self.front.on_lobby(LobbyEvent::Rank { member: m.clone(), by_class });
            self.wait("rank", |f| f.chat[seen..].iter().any(|l| matches!(l, ChatLine::Rank { .. } | ChatLine::Error(_))))?;
            let line = self.front.chat[seen..].iter().find(|l| matches!(l, ChatLine::Rank { .. } | ChatLine::Error(_))).cloned();
            self.log.push(format!("lobby: rank (ladder {:#04x}) {line:?}", super::mcp_ladder_type(members::rank_ladder(&m, by_class))));
        }
        // the member menu over the strip (layout units)
        self.front.lobby.members.menu = Some((m.clone(), [1000., 1500.]));
        self.shot("lobby-member-menu.png")?;
        self.front.lobby.members.menu = None;
        // block and unblock: the server's answer lines and the member's squelch flag
        let seen = self.front.chat.len();
        self.front.on_lobby(LobbyEvent::Chat(format!("/ignore {}", m.user)));
        self.settle(Duration::from_millis(1500));
        let squelched = self.front.lobby_ext.members.iter().any(|x| x.user == m.user && x.squelched());
        let said: Vec<String> = self.front.chat[seen..].iter().filter(|l| matches!(l, ChatLine::Info(_) | ChatLine::Error(_))).map(|l| format!("{l:?}")).collect();
        self.log.push(format!("lobby: /ignore -> squelched flag {squelched}; server said {said:?}"));
        self.shot("lobby-member-blocked.png")?;
        let seen = self.front.chat.len();
        self.front.on_lobby(LobbyEvent::Chat(format!("/unignore {}", m.user)));
        self.settle(Duration::from_millis(1500));
        let squelched = self.front.lobby_ext.members.iter().any(|x| x.user == m.user && x.squelched());
        let said: Vec<String> = self.front.chat[seen..].iter().filter(|l| matches!(l, ChatLine::Info(_) | ChatLine::Error(_))).map(|l| format!("{l:?}")).collect();
        self.log.push(format!("lobby: /unignore -> squelched flag {squelched}; server said {said:?}"));
        drop(other);
        self.wait("member left", |f| !f.lobby_ext.members.iter().any(|x| x.user == m.user))?;
        self.log.push("lobby: the member's leave removed it from the strip".into());
        if !sent {
            return Err("whisper to the member: no WhisperTo".into());
        }
        Ok(())
    }

    /// In the joined game's list: the search with the game's first letters shows it, a search for no game hides it.
    pub(super) fn lobby_filter(&mut self, game: &str) -> Result<(), String> {
        let mut found = Vec::new();
        for search in [game.chars().take(4).collect::<String>(), "zzzzzz".to_string(), String::new()] {
            self.front.lobby.search.set_text(&search);
            let seen = self.front.games_seen;
            self.front.on_lobby(LobbyEvent::Filter { difficulty: 0, search: search.clone() });
            self.wait("filtered game list", |f| f.games_seen > seen)?;
            let shown = self.front.lobby.shown_games(&self.front.games).iter().any(|g| g.name.eq_ignore_ascii_case(game));
            self.log.push(format!("lobby: filter search {search:?}: server listed {}, the game shown {shown}", self.front.games.len()));
            if search.len() == 4 {
                self.shot("lobby-join-filter.png")?;
            }
            found.push(shown);
        }
        match found[..] {
            [true, false, true] => Ok(()),
            _ => Err(format!("join filter: shown {found:?}, expected [true, false, true]")),
        }
    }
}
