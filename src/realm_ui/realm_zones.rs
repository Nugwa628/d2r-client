//! Worker replies are session-correlated full snapshots, never deltas. Only an
//! authenticated, negotiated reply may supply rows. Empty revokes support.
use super::{Frontend, PrivatePlay, ReturnFence, RosterTab, Screen};

type Rows = Vec<(String, u8)>;

#[derive(Default)]
pub(super) struct State {
    required: bool,
    confirmed: Rows,
    pub(super) after_return: Option<Rows>,
}

impl State {
    pub(super) fn new(required: bool) -> Self {
        Self { required, ..Self::default() }
    }

    pub(super) fn bound(&self) -> bool {
        !self.confirmed.is_empty()
    }
}

impl Frontend {
    pub(super) fn clear_realm_zones(&mut self) {
        self.cancel_stage_choice();
        if self.realm_zones.bound() && matches!(self.private_play, Some(PrivatePlay::Picking(_))) {
            // Don't silently downgrade an open choice to ordinary Play.
            self.private_play = None;
        }
        self.realm_zones.confirmed.clear();
        self.realm_zones.after_return = None;
    }

    pub(super) fn block_unconfirmed_creation(&mut self) -> bool {
        if self.select.tcpip.is_some() || !self.realm_zones.required || self.realm_zones.bound() {
            return false;
        }
        self.notice = Some(super::Modal::message(
            "Terror Zone eligibility unavailable. Reconnect to refresh your characters.",
        ));
        true
    }

    pub(super) fn receive_realm_zones(&mut self, rows: Rows) {
        self.clear_realm_zones();
        if !self.realm_zones.required || self.select.tcpip.is_some() || self.account.is_empty() || rows.is_empty() {
            return;
        }
        // GameReturned may precede us in this very drain. Do not compare
        // against the pre-game roster or publish before its commit.
        if matches!(
            self.return_fence,
            ReturnFence::Returning {
                acknowledgement: Some(_),
                ..
            }
        ) {
            self.realm_zones.after_return = Some(rows);
            return;
        }
        if self.return_fence.in_use()
            || !matches!(self.screen, Screen::Select | Screen::Lobby)
            || rows.len() != self.rows.len()
        {
            return;
        }
        let mut names = std::collections::HashSet::new();
        for (name, mask) in &rows {
            if name.is_empty()
                || *mask > 7
                || !names.insert(name.to_ascii_lowercase())
                || !self.rows.iter().any(|(row, _)| row.name == *name)
            {
                return;
            }
        }
        self.realm_zones.confirmed = rows;
    }

    pub(super) fn realm_zone_mask(&self, name: &str) -> Option<[bool; 3]> {
        if self.select.tcpip.is_some()
            || self.select.roster() != RosterTab::Online
            || self.account.is_empty()
            || self.return_fence.in_use()
        {
            return None;
        }
        let (_, bits) = self.realm_zones.confirmed.iter().find(|(n, _)| n == name)?;
        let (index, max) = self.play_character(name)?;
        let row = &self.rows[index].0;
        Some(std::array::from_fn(|i| {
            row.expansion && i <= usize::from(max) && bits & (1 << i) != 0
        }))
    }

    pub(super) fn play_zone_mask(&self, _name: &str) -> Option<[bool; 3]> {
        None
    }

    // Some(false) keeps the atomic realm command while forcing Terror Zones off.
    pub(super) fn realm_choice(&self, name: &str, difficulty: u8) -> Option<bool> {
        self.realm_zone_mask(name)
            .and_then(|mask| mask.get(usize::from(difficulty)).map(|_| false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realm_ui::{CharacterRow, Cmd, LobbyEvent, Reply, SelectEvent, tcpip};

    impl Frontend {
        fn install_realm_zones(&mut self, opted_in: bool, rows: Rows) {
            self.realm_zones.required = opted_in;
            self.reply(Reply::RealmTerrorZones(rows));
        }
    }

    fn front(max: u8) -> Frontend {
        let mut f = Frontend::default();
        f.reply(Reply::Account("fixture".into()));
        f.reply(Reply::Characters(vec![(
            CharacterRow {
                name: "Scout".into(),
                expansion: true,
                ..Default::default()
            },
            max,
        )]));
        f
    }

    fn rows(bits: u8) -> Rows {
        vec![("Scout".into(), bits)]
    }

    #[test]
    fn normal_only_both_inputs_and_explicit_off() {
        for mutated in [false, true] {
            for event in [SelectEvent::Play(0), SelectEvent::EnterPlay(0)] {
                let mut f = front(0);
                assert!(!f.terror_zones);
                f.terror_zones = mutated;
                f.install_realm_zones(true, rows(7));
                assert_eq!(f.play_zone_mask("Scout"), None);
                f.on_select(event);
                if d2r_ui::frontend::character_select::realm_keynav_polish_on() {
                    assert!(matches!(f.private_play, Some(PrivatePlay::Starting(_))));
                } else {
                    assert!(matches!(f.private_play, Some(PrivatePlay::Picking(_))));
                    f.resolve_play_difficulty(Some(0));
                }
                assert!(matches!(f.outbox.as_slice(),
                    [Cmd::PlayPrivateZones { character, difficulty: 0, terror_zones: false, .. }]
                    if character == "Scout"));
            }
        }
    }

    #[test]
    #[ignore = "requires installed realm layouts, fonts and strings (D2R_GAME_FILES)"]
    fn installed_named_create_clicks_bind_only_the_eligible_difficulty() {
        use crate::realm_ui::{Layouts, TAB_CREATE};
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::frontend::tree;
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, Ui, UiState};

        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let layouts = Layouts::load(&assets).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let idle = Input { cursor: [-1.; 2], dt: 1. / 60., ..Default::default() };
        for difficulty in [0u8, 1, 2] {
            let mut f = front(2);
            f.install_realm_zones(true, rows(0b101));
            f.chosen = Some(0);
            f.reply(Reply::CharacterChosen);
            assert!(matches!(f.outbox.as_slice(), [Cmd::ListGames]));
            f.outbox.clear();
            f.lobby.tab = TAB_CREATE;
            f.lobby.game_name.set_text("fixture");
            f.lobby.game_password.set_text("example");
            let mut state = UiState::default();
            let mut click = |f: &mut Frontend, name: &str| {
                let cursor = {
                    let ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
                    let node = layouts.create_game.get(name).unwrap();
                    let [x, y] = tree::origin(&ui, node, [0.; 2]);
                    let [w, h] = ui.sheet_px(node.str("filename").unwrap());
                    assert!(w > 0. && h > 0., "{name}");
                    [x + w / 2., y + h / 2.]
                };
                for input in [
                    Input { cursor, pressed: true, down: true, ..idle.clone() },
                    Input { cursor, released: true, ..idle.clone() },
                ] {
                    let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                    f.draw(&mut ui, &layouts, &[]);
                    let _ = ui.finish();
                }
            };
            let toggle = "DesecratedZonesCheckbox";
            f.busy = false;
            click(&mut f, toggle);
            assert!(!f.terror_zones && f.outbox.is_empty());
            if difficulty == 1 {
                click(&mut f, "DifficultyNightmare");
            } else if difficulty == 2 {
                click(&mut f, "DifficultyHell");
            }
            assert_eq!((f.lobby.difficulty, f.terror_zones), (difficulty, false));
            assert!(f.outbox.is_empty());
            let request = f.lobby.create_request().unwrap();
            click(&mut f, "CreateGameButton");
            assert!(matches!(f.outbox.as_slice(),
                [Cmd::CreateGameZones { character, game, terror_zones: false }]
                if character == "Scout" && game == &request));
            assert!(f.busy && f.lobby.game_password.is_empty());
            assert!(!f.terror_zones);
        }
    }

    #[test]
    fn named_snapshots_committed_difficulty_and_leaves_join_alone() {
        for mutated in [false, true] {
            for d in [0u8, 1, 2] {
                let mut f = front(2);
                assert!(!f.terror_zones);
                f.terror_zones = mutated;
                f.install_realm_zones(true, rows(5));
                f.chosen = Some(0);
                f.reply(Reply::CharacterChosen);
                f.outbox.clear();
                f.lobby.game_name.set_text("fixture");
                f.lobby.game_password.set_text("example");
                let mut game = f.lobby.create_request().unwrap();
                game.difficulty = d;
                f.on_lobby(LobbyEvent::Create(game.clone()));
                assert!(f.lobby.game_password.is_empty());
                assert!(matches!(f.outbox.as_slice(),
                    [Cmd::CreateGameZones { character, game: sent, terror_zones: false }]
                    if character == "Scout" && *sent == game));
            }
        }
        let mut f = front(2);
        f.install_realm_zones(true, rows(7));
        f.on_lobby(LobbyEvent::Join {
            name: "fixture".into(),
            password: String::new(),
        });
        assert!(matches!(f.outbox.as_slice(), [Cmd::JoinGame { .. }]));
    }

    #[test]
    fn unsupported_classic_unknown_or_malformed_never_bind() {
        for (enabled, reply) in [
            (false, rows(7)),
            (true, vec![]),
            (true, rows(8)),
            (true, vec![("Other".into(), 1)]),
            (true, vec![("scout".into(), 7)]),
        ] {
            let mut f = front(2);
            f.install_realm_zones(enabled, reply);
            assert_eq!(f.play_zone_mask("Scout"), None);
            f.on_select(SelectEvent::Play(0));
            f.resolve_play_difficulty(Some(1));
            if enabled {
                assert!(f.outbox.is_empty() && f.notice.is_some());
            } else {
                assert!(matches!(f.outbox.as_slice(), [Cmd::PlayPrivate { difficulty: 1, .. }]));
            }
        }
        let mut f = Frontend::tcpip(true, tcpip::DEFAULT_PORT);
        f.account = "fixture".into();
        f.reply(Reply::Characters(front(2).rows));
        f.install_realm_zones(true, rows(7));
        assert!(f.realm_zones.confirmed.is_empty());
    }

    #[test]
    fn replacement_revokes_open_picker_even_for_same_name() {
        let mut f = front(2);
        f.install_realm_zones(true, rows(7));
        f.on_select(SelectEvent::Play(0));
        f.reply(Reply::Characters(front(2).rows));
        f.resolve_play_difficulty(Some(0));
        assert!(f.outbox.is_empty());
        assert_eq!(f.realm_zone_mask("Scout"), None);
        f.install_realm_zones(true, rows(7));
        f.reply(Reply::Account("second".into()));
        assert_eq!(f.realm_zone_mask("Scout"), None);
    }

    #[test]
    fn supported_create_does_not_downgrade_invalid_selection_or_difficulty() {
        let mut f = front(0);
        f.install_realm_zones(true, rows(1));
        f.lobby.game_name.set_text("fixture");
        let mut game = f.lobby.create_request().unwrap();
        f.on_lobby(LobbyEvent::Create(game.clone()));
        f.chosen = Some(0);
        game.difficulty = 1;
        f.on_lobby(LobbyEvent::Create(game.clone()));
        game.difficulty = 255;
        f.on_lobby(LobbyEvent::Create(game));
        assert!(f.outbox.is_empty());
    }

    #[test]
    fn switching_heroes_uses_only_the_selected_mask_and_rejects_duplicate_rows() {
        let mut f = front(2);
        f.rows.push((
            CharacterRow {
                name: "Other".into(),
                expansion: true,
                ..Default::default()
            },
            2,
        ));
        f.install_realm_zones(true, vec![("Scout".into(), 7), ("Scout".into(), 7)]);
        assert!(!f.realm_zones.bound());
        f.install_realm_zones(true, vec![("Other".into(), 2), ("Scout".into(), 1)]);
        f.terror_zones = true;
        f.on_select(SelectEvent::Play(1));
        f.resolve_play_difficulty(Some(1));
        assert!(
            matches!(f.outbox.as_slice(), [Cmd::PlayPrivateZones { character, difficulty: 1, terror_zones: false, .. }] if character == "Other")
        );
    }

    #[test]
    fn ordinary_named_create_ignores_presentation_only_checkbox() {
        let mut f = front(2);
        f.chosen = Some(0);
        f.lobby.game_name.set_text("fixture");
        let game = f.lobby.create_request().unwrap();
        f.on_lobby(LobbyEvent::Create(game.clone()));
        assert!(matches!(f.outbox.as_slice(), [Cmd::CreateGame(sent)] if *sent == game));
    }

    #[test]
    fn unavailable_eligibility_blocks_both_creates_until_refresh() {
        for revoked in [false, true] {
            let mut f = front(0);
            f.realm_zones = State::new(true);
            if revoked {
                f.reply(Reply::RealmTerrorZones(rows(1)));
                f.reply(Reply::RealmTerrorZones(vec![]));
            }
            f.on_select(SelectEvent::EnterPlay(0));
            assert!(f.notice.take().is_some() && f.private_play.is_none());
            assert!(f.outbox.is_empty() && !f.busy && f.join_wait.is_none());
            f.chosen = Some(0);
            f.reply(Reply::CharacterChosen);
            f.outbox.clear();
            f.lobby.game_name.set_text("fixture");
            let game = f.lobby.create_request().unwrap();
            f.on_lobby(LobbyEvent::Create(game.clone()));
            assert!(f.notice.take().is_some() && f.outbox.is_empty() && !f.busy);
            f.reply(Reply::RealmTerrorZones(rows(0)));
            assert!(f.outbox.is_empty());
            f.on_lobby(LobbyEvent::Create(game));
            assert!(matches!(f.outbox.as_slice(), [Cmd::CreateGameZones { terror_zones: false, .. }]));
        }
    }

    #[test]
    fn named_return_rebinds_reordered_hero_and_newly_unlocked_nightmare() {
        use crate::realm_ui::{GameKey, worker::{GameGeneration, ReturnTo, ReturnedGame}};
        for split in [false, true] {
            let mut f = front(0);
            f.realm_zones = State::new(true);
            f.chosen = Some(0);
            let generation = GameGeneration::fixture(3);
            let destination = ReturnTo::Lobby;
            assert!(f.return_fence.accept(GameKey { generation, destination }));
            f.game_ended(generation, true);
            let mut fresh = front(1).rows;
            fresh.insert(0, (CharacterRow { name: "Other".into(), ..Default::default() }, 0));
            f.reply(Reply::GameReturned(ReturnedGame::fixture_with_rows(
                generation, destination, vec![], Some(fresh),
            )));
            assert_eq!(f.rows[0].1, 0);
            if split {
                f.finish_worker_batch().unwrap();
                assert!(!f.realm_zones.bound());
            }
            f.reply(Reply::RealmTerrorZones(vec![("Other".into(), 0), ("Scout".into(), 3)]));
            if !split {
                assert!(!f.realm_zones.bound());
                f.finish_worker_batch().unwrap();
            }
            assert_eq!((f.screen, f.chosen, f.select.selected), (Screen::Lobby, Some(1), Some(1)));
            assert_eq!(f.realm_zone_mask("Scout"), Some([true, true, false]));
            assert_eq!(f.play_zone_mask("Scout"), None);
            f.outbox.clear();
            f.lobby.game_name.set_text("fixture");
            let mut game = f.lobby.create_request().unwrap();
            game.difficulty = 1;
            f.on_lobby(LobbyEvent::Create(game));
            assert!(matches!(f.outbox.as_slice(), [Cmd::CreateGameZones { character, terror_zones: false, .. }] if character == "Scout"));
        }
    }

    #[test]
    fn only_a_matching_return_can_stage_rows_for_the_next_roster() {
        use crate::realm_ui::{
            GameKey,
            worker::{GameGeneration, ReturnTo, ReturnedGame},
        };
        let mut f = front(0);
        let generation = GameGeneration::fixture(1);
        let destination = ReturnTo::CharacterSelect;
        assert!(f.return_fence.accept(GameKey {
            generation,
            destination
        }));
        f.game_ended(generation, true);
        f.install_realm_zones(true, rows(7));
        assert!(f.realm_zones.after_return.is_none());
        f.reply(Reply::GameReturned(ReturnedGame::fixture(
            generation,
            destination,
            Vec::new(),
            front(2).rows,
        )));
        f.install_realm_zones(true, rows(2));
        assert_eq!(f.realm_zones.after_return, Some(rows(2)));
        assert_eq!(f.realm_zone_mask("Scout"), None);
        assert!(f.finish_worker_batch().is_some());
        assert!(f.realm_zones.after_return.is_none());
        assert_eq!(f.rows[0].1, 2);
    }
}
