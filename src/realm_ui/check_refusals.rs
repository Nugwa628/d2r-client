//! The live pass of the refusal texts (`realm --check DIR --refusals COUNT`). CPU and network only: the
//! frames are the check's CPU raster. One disposable account, in this order:
//! 1. the character list: characters are created until the account holds COUNT, and the list must show them all
//!    (more than 16 exercises `char_list2` asking again for the account total);
//! 2. a join to a missing game (MCP_JOINGAME 0x2A);
//! 3. a refused channel: `/join Backstage` typed, then the same channel from the channel list (PvPGN's default
//!    `channel.conf` gives Backstage max 0, operators only; realmd accepts every name);
//! 4. a friend position update: two disposable accounts added, `/f p` on the second, the list read back;
//! 5. a duplicate game create: a game is created and entered by the console client, then the same name is created
//!    again (PvPGN without a game server queues the first create, so the step is cancelled there);
//! 6. every created character is deleted again.
//! Each step logs a `verdict:` line with the window's text as the player sees it (the server's answer after
//! `refusals::localize`).
use super::*;
use d2_bnet::{mcp_server::result::GAME_EXISTS, session::RealmError};
use d2r_ui::frontend::lobby::NewGameRequest;

fn submit_create(front: &mut Frontend, request: NewGameRequest, opted_in: bool) -> Result<(), String> {
    if front.realm_zones.bound() != opted_in {
        return Err("duplicate check: unexpected realm choice state".into());
    }
    let start = front.outbox.len();
    front.on_lobby(LobbyEvent::Create(request));
    if !submitted_in_mode(&front.outbox[start..], opted_in) {
        front.outbox.truncate(start);
        return Err("duplicate check: create was not submitted in the requested mode".into());
    }
    Ok(())
}

fn submitted_in_mode(commands: &[Cmd], opted_in: bool) -> bool {
    matches!((commands, opted_in), ([Cmd::CreateGameZones { .. }], true) | ([Cmd::CreateGame(_)], false))
}

// Compare before localization. The worker attaches the requested game name to
// the MCP refusal, even when the displayed translation has no name slot.
fn duplicate_notice(name: &str) -> String {
    refusals::notice(
        &RealmError::Refused { step: "game creation", code: GAME_EXISTS, info: None },
        &refusals::Subject { name: Some(name.into()), ..Default::default() },
    )
}

impl Check<'_> {
    pub(super) fn refusals(&mut self, count: usize) -> Result<(), String> {
        let mut created = Vec::new();
        let result = self.refusal_steps(count, &mut created);
        // clean-up even after a failed step: back to character select, then every created character
        self.front.notice = None;
        self.front.busy = false;
        if self.front.screen != Screen::Select {
            self.front.on_lobby(LobbyEvent::Exit);
            self.front.screen = Screen::Lobby;
            let _ = self.wait("back to characters", |f| f.screen == Screen::Select && !f.busy);
        }
        self.log.push(format!("verdict: list on return: {} rows", self.front.rows.len()));
        let mut left = Vec::new();
        for name in &created {
            if let Err(e) = self.delete(name) {
                left.push(format!("{name} ({e})"));
            }
        }
        self.log.push(format!("clean-up: {} of {} created characters deleted{}", created.len() - left.len(), created.len(), if left.is_empty() { String::new() } else { format!("; left: {}", left.join(", ")) }));
        result?;
        if !left.is_empty() {
            return Err("characters left on the account".into());
        }
        Ok(())
    }

    fn refusal_steps(&mut self, count: usize, created: &mut Vec<String>) -> Result<(), String> {
        let mut seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9e37_79b9, |d| d.as_nanos() as u64) | 1;
        self.lobby_login()?;
        self.wait("sign-in", |f| f.screen != Screen::Connecting)?;
        // 1. the character list
        let start = self.front.rows.len();
        while self.front.rows.len() < count {
            let name = letters(&mut seed, 10);
            self.front.on_select(SelectEvent::Create);
            self.front.create.class = Some(1);
            self.front.create.name.set_text(&name);
            self.front.on_create(CreateEvent::Create(NewCharacter { name: name.clone(), class: 1, hardcore: false, ladder: false, expansion: true, rotw: false }));
            match self.wait("character create", |f| !f.busy && f.screen == Screen::Select) {
                Ok(()) => created.push(name),
                Err(e) => {
                    self.log.push(format!("verdict: character create {}: refused: {e}", self.front.rows.len() + 1));
                    self.shot("refusals-create-refused.png")?;
                    self.front.notice = None;
                    break;
                }
            }
        }
        let listed = created.iter().filter(|n| self.front.rows.iter().any(|(r, _)| &r.name == *n)).count();
        self.log.push(format!("verdict: character list: {start} at sign-in, {} created, {} rows listed, {listed} of the created listed", created.len(), self.front.rows.len()));
        self.front.select.selected = Some(self.front.rows.len().saturating_sub(1));
        self.shot("refusals-select.png")?;
        if listed != created.len() {
            return Err(format!("the list shows {listed} of {} created characters", created.len()));
        }
        let play = created.first().cloned().ok_or("no character was created")?;
        let index = self.front.rows.iter().position(|(r, _)| r.name == play).ok_or("the first created character is not listed")?;
        self.front.on_select(SelectEvent::Lobby(index));
        self.wait("character logon", |f| f.screen == Screen::Lobby && !f.busy)?;
        self.wait("chat channel", |f| !f.channel.is_empty())?;
        let home = self.front.channel.clone();
        // 2. a missing game
        let missing = letters(&mut seed, 12);
        self.front.lobby = Lobby::open(TAB_JOIN);
        self.front.on_lobby(LobbyEvent::Join { name: missing, password: String::new() });
        match self.wait("join of a missing game", |f| f.joined.is_some()) {
            Err(e) if self.front.notice.is_some() => {
                self.log.push(format!("verdict: missing game join: {e}"));
                self.shot("refusals-join-missing.png")?;
            }
            Err(e) => return Err(e),
            Ok(()) => return Err("a missing game was joined".into()),
        }
        self.front.notice = None;
        self.front.join_wait = None;
        self.front.busy = false;
        // 3. a refused channel, typed and from the channel list
        self.front.lobby.tab = TAB_CREATE;
        let lines = self.chat_after(|c| c.front.on_lobby(LobbyEvent::Chat("/join Backstage".into())));
        self.log.push(format!("verdict: typed /join Backstage: channel now {:?}; lines {lines:?}", self.front.channel));
        self.shot("refusals-join-channel-typed.png")?;
        let lines = self.chat_after(|c| c.front.on_lobby(LobbyEvent::JoinChannel("Backstage".into())));
        self.log.push(format!("verdict: channel list join Backstage: channel now {:?}; lines {lines:?}", self.front.channel));
        if !self.front.channel.eq_ignore_ascii_case(&home) {
            let lines = self.chat_after(|c| c.front.on_lobby(LobbyEvent::JoinChannel(home.clone())));
            self.log.push(format!("back to {home:?}: channel now {:?}; lines {lines:?}", self.front.channel));
        }
        // 4. a friend position update
        self.friend_position(&mut seed)?;
        // 5. a duplicate game create
        self.duplicate_create(&mut seed)?;
        Ok(())
    }

    /// The chat lines the server sends within 1.5 s of `act`.
    fn chat_after(&mut self, act: impl FnOnce(&mut Self)) -> Vec<String> {
        let from = self.front.chat.len();
        act(self);
        self.settle(Duration::from_millis(1500));
        self.front.chat[from.min(self.front.chat.len())..].iter().map(|l| format!("{l:?}")).collect()
    }

    fn friend_order(&self, names: &[&String]) -> Vec<Option<usize>> {
        names.iter().map(|n| self.front.friends.iter().position(|f| f.account.eq_ignore_ascii_case(n))).collect()
    }

    fn friend_position(&mut self, seed: &mut u64) -> Result<(), String> {
        self.front.lobby.friends.open = true;
        let seen = self.front.friends_seen;
        self.front.on_lobby(LobbyEvent::Friends);
        self.wait("friends list", |f| f.friends_seen > seen)?;
        let (first, second) = (self.friend_account(seed)?, self.friend_account(seed)?);
        for other in [&first, &second] {
            let seen = self.front.friends_seen;
            self.front.on_lobby(LobbyEvent::AddFriend(other.clone()));
            self.wait("friend add", |f| f.friends_seen > seen)?;
        }
        self.settle(Duration::from_millis(500));
        let before = self.friend_order(&[&first, &second]);
        let seen = self.front.friends_seen;
        let lines = self.chat_after(|c| c.front.on_lobby(LobbyEvent::Chat(format!("/f p {second}"))));
        let after = self.friend_order(&[&first, &second]);
        // only the answer lines that name the second account
        let said: Vec<&String> = lines.iter().filter(|l| l.to_lowercase().contains(&second.to_lowercase())).collect();
        self.log.push(format!(
            "verdict: friend position: /f p of the second of two added accounts: positions {before:?} -> {after:?}; {} list reads after the command; server said {said:?}",
            self.front.friends_seen - seen
        ));
        self.shot("refusals-friends-promoted.png")?;
        let moved = matches!((before.as_slice(), after.as_slice()), ([Some(a), Some(b)], [Some(a2), Some(b2)]) if a < b && b2 < a2);
        for other in [&first, &second] {
            let seen = self.front.friends_seen;
            self.front.on_lobby(LobbyEvent::RemoveFriend(other.clone()));
            self.wait("friend remove", |f| f.friends_seen > seen)?;
        }
        self.settle(Duration::from_millis(500));
        self.front.lobby.friends.open = false;
        if !moved {
            return Err(format!("friend position: the order did not change ({before:?} -> {after:?})"));
        }
        Ok(())
    }

    fn duplicate_create(&mut self, seed: &mut u64) -> Result<(), String> {
        let game = letters(seed, 8);
        self.front.lobby = Lobby::open(TAB_CREATE);
        self.front.lobby.game_name.set_text(&game);
        // Use at most 15 characters for servers that treat the description as a 16-byte name.
        // `D2R_REFUSALS_DESC` overrides the test value.
        let desc = std::env::var("D2R_REFUSALS_DESC").unwrap_or_else(|_| "realm dup".into());
        self.front.lobby.description.set_text(&desc);
        let request = self.front.lobby.create_request().ok_or("the create tab refused the request")?;
        let opted_in = crate::ruleset::realm_terror_zones();
        submit_create(&mut self.front, request.clone(), opted_in)?;
        self.wait("game create and join", |f| f.joined.is_some() || f.queue.is_some_and(|(_, p)| p.is_some()))?;
        let Some(joined) = self.front.joined.take() else {
            // PvPGN without a game server: the first create waits in d2cs's queue, so no game of that name exists
            self.front.outbox.push(Cmd::CancelCreate);
            self.wait("create cancel", |f| f.queue.is_none() && !f.busy)?;
            self.log.push("verdict: duplicate game create: not reachable, the first create queued (no game server) and was cancelled".into());
            return Ok(());
        };
        let quic_args = crate::realm_proof::quic_child_args(super::worker::take_quic_target(joined.generation).as_ref());
        let ticket = joined.ticket;
        let mut game_client = GameClient::enter(&ticket, &quic_args)?;
        self.front.game_connected();
        self.front.screen = Screen::Lobby;
        self.log.push(format!("console client: in {}", ticket.game_name));
        // The same name again while the game runs. The realm session leaves its joined state first (MCP and BNCS
        // leave, as at a game's end) and the console client stays in the game, so the game still exists on the
        // server. The realm refuses a second create while joined.
        self.front.game_ended(joined.generation, true);
        let verdict = self.check_duplicate_reply(request, opted_in);
        let left = game_client.leave();
        self.log.push(format!("console client: {}", match &left { Ok(()) => "left the game".to_string(), Err(e) => e.clone() }));
        self.log.push(verdict?);
        left
    }

    fn check_duplicate_reply(&mut self, request: NewGameRequest, opted_in: bool) -> Result<String, String> {
        // GameReturned and its fresh eligibility snapshot can arrive in separate drains.
        self.wait("duplicate check: game return", |f| {
            !f.return_fence.returning() && (!opted_in || f.realm_zones.bound())
        })?;
        let expected = duplicate_notice(&request.name);
        submit_create(&mut self.front, request, opted_in)?;
        self.flush();
        // Check::wait localizes before exposing the notice, losing its origin.
        let end = Instant::now() + Duration::from_secs(30);
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let first = self.worker.replies.recv_timeout(left)
                .map_err(|e| format!("duplicate game create: {e}"))?;
            let mut duplicate = false;
            for reply in std::iter::once(first).chain(self.worker.replies.try_iter()) {
                if let Reply::Error(raw) = &reply {
                    duplicate = raw == &expected;
                }
                let reply = refusals::localize(&self.overlay.assets, reply);
                self.log.push(format!("reply {}", describe_reply(&reply)));
                self.front.reply(reply);
            }
            self.front.finish_worker_batch();
            self.flush();
            if let Some(game) = self.front.return_fence.active() {
                self.front.game_ended(game.generation, true);
                return Err("the duplicate create was accepted".into());
            }
            if self.front.screen == Screen::Closed {
                return Err(format!("duplicate game create: {}", self.front.status));
            }
            if let Some(m) = &self.front.notice {
                if !duplicate {
                    return Err(format!("duplicate game create: expected GAME_EXISTS, got {}", m.prompt));
                }
                let verdict = format!("verdict: duplicate game create: GAME_EXISTS: {}", m.prompt);
                self.shot("refusals-create-duplicate.png")?;
                self.front.notice = None;
                return Ok(verdict);
            }
            if Instant::now() >= end {
                return Err("duplicate game create: no refusal in 30 s".into());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_requires_named_game_exists_before_localization() {
        let expected = duplicate_notice("Camp");
        let subject = refusals::Subject { name: Some("Camp".into()), ..Default::default() };
        assert_ne!(expected, duplicate_notice("Other"));
        for error in [
            RealmError::Protocol("missing realm creation choice".into()),
            RealmError::Refused { step: "game join", code: GAME_EXISTS, info: None },
            RealmError::Refused { step: "game creation", code: d2_bnet::mcp_server::result::GAME_INVALID_NAME, info: None },
        ] {
            assert_ne!(expected, refusals::notice(&error, &subject));
        }
    }

    #[test]
    fn duplicate_never_downgrades_while_waiting_for_eligibility() {
        let mut front = Frontend::default();
        front.lobby = Lobby::open(TAB_CREATE);
        front.lobby.game_name.set_text("Camp");
        let game = front.lobby.create_request().unwrap();
        assert!(submit_create(&mut front, game.clone(), true).is_err());
        assert!(front.outbox.is_empty());
        submit_create(&mut front, game.clone(), false).unwrap();
        assert!(!submitted_in_mode(&front.outbox, true));
        for terror_zones in [false, true] {
            let explicit = [Cmd::CreateGameZones { character: "Scout".into(), game: game.clone(), terror_zones }];
            assert!(submitted_in_mode(&explicit, true));
            assert!(!submitted_in_mode(&explicit, false));
        }
        assert!(matches!(front.outbox.as_slice(), [Cmd::CreateGame(sent)] if *sent == game));
    }
}
