//! A D2GS 0xB4 refusal on the realm route reaches the window as the classic
//! game text of its code, before GameFlags (logon) and after it (a server end of a started game). CPU only: synthetic
//! errors, a lookup in place of the installed tables and the presentation channel without a window.
use super::*;
use crate::wire::unit_facts::SessionEnd;
use d2_gs::system_error::code;

/// Stand-ins for the installed texts of the keys these cases use (the tests read no game files).
fn lookup(key: &str) -> Option<String> {
    Some(match key {
        "strgamefailbadcharwaypoint" => "Unable to enter game. Bad character waypoint data",
        "strgamefailillegaljoinD" => "You must first defeat Diablo in Normal difficulty.",
        "strgamefailillegaljoinXD" => "You must first defeat Baal in Normal difficulty.",
        "strgamefailillegaljoinF" => "Unable to enter game, game is full",
        "strgamefailunknown" => "Unable to enter game",
        _ => return None,
    }.into())
}

fn shown(notice: &str) -> String {
    refusals::resolve(notice, lookup)
}

#[test]
fn system_error_codes_show_their_classic_text_with_expansion_variants_and_fallback() {
    assert_eq!(shown(&refusals::system_error(code::BAD_WAYPOINTS, true, "detail")), "Unable to enter game. Bad character waypoint data");
    assert_eq!(shown(&refusals::system_error(code::NIGHTMARE_LOCKED, false, "detail")), "You must first defeat Diablo in Normal difficulty.");
    assert_eq!(shown(&refusals::system_error(code::NIGHTMARE_LOCKED, true, "detail")), "You must first defeat Baal in Normal difficulty.");
    // codes 0, 22 and above 26 fall back to the unknown failure, as the classic client does
    assert_eq!(shown(&refusals::system_error(0x99, true, "detail")), "Unable to enter game");
    // a key the install lacks shows the detail
    assert_eq!(refusals::resolve(&refusals::system_error(code::BAD_ITEM, true, "the detail"), |_| None), "the detail");
}

#[test]
fn a_started_realm_game_ended_by_0xb4_publishes_its_reason_and_a_game_exit_does_not() {
    assert_eq!(crate::play::server_end_reason(SessionEnd::GameExit, true), None);
    let notice = crate::play::server_end_reason(SessionEnd::SystemError(code::BAD_WAYPOINTS), true).expect("0xB4 notice");
    assert_eq!(shown(&notice), "Unable to enter game. Bad character waypoint data");
    assert_eq!(refusals::resolve(&notice, |_| None), "The game server ended the game (0xB4 code 3).");

    // The network publishes the reason before its end-first guard drops; the window's wake reads it.
    let (publisher, presenter, _actions) = crate::presentation::channel();
    let end_first = publisher.end_first();
    publisher.disconnect(notice.clone());
    drop(end_first);
    drop(publisher);
    assert!(presenter.shared.ended());
    assert_eq!(presenter.shared.end_reason(), Some(notice));
}

#[test]
fn unrelated_notice_does_not_hide_a_disconnected_return() {
    for destination in [ReturnTo::Lobby, ReturnTo::CharacterSelect] {
        let mut f = Frontend::default();
        f.screen = Screen::Lobby;
        f.reply(Reply::Error("details unavailable".into()));
        let Reply::Joined(mut game) = joined_fixture(GameTicket {
            address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2,
            game_name: "g".into(), character: Some(("Ab".into(), 1)),
        }) else { unreachable!() };
        game.destination = destination;
        f.reply(Reply::Joined(game));
        assert_eq!(f.join_wait, Some(JoinModal::Wait));
        // No specific refusal came back from this attempt.
        f.game_ended(GameGeneration::fixture(1), false);
        f.reply(returned_fixture(destination));
        f.finish_worker_batch().expect("matching return");
        assert_eq!(f.notice.take().unwrap().prompt, "details unavailable");
        assert_eq!(f.join_wait, Some(JoinModal::CannotConnect));
    }
}

#[test]
fn replacing_a_game_notice_invalidates_its_origin_even_for_identical_text() {
    let mut f = Frontend::default();
    f.screen = Screen::InGame;
    let generation = GameGeneration::fixture(1);
    assert!(f.return_fence.accept(GameKey { generation, destination: ReturnTo::Lobby }));
    f.game_failure_notice("unavailable".into());
    f.reply(Reply::Error("unavailable".into()));
    f.game_ended(generation, false);
    assert_eq!(f.notice.take().unwrap().prompt, "unavailable");
    assert_eq!(f.join_wait, Some(JoinModal::CannotConnect));
}

#[test]
fn a_refusal_notice_replaces_the_generic_cannot_connect_modal() {
    for refused in [false, true] {
        let mut f = Frontend::default();
        f.reply(Reply::Characters(vec![row("Ab")]));
        f.on_select(SelectEvent::Lobby(0));
        f.reply(Reply::CharacterChosen);
        f.reply(joined_fixture(GameTicket {
            address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2,
            game_name: "g".into(), character: Some(("Ab".into(), 1)),
        }));
        assert_eq!(f.screen, Screen::InGame);
        if refused {
            // the window set the refusal before the game's completion returned it to the lobby
            f.game_failure_notice(shown(&refusals::system_error(code::GAME_FULL, true, "full")));
            f.game_ended(GameGeneration::fixture(2), false);
            assert_eq!(f.screen, Screen::InGame);
        }
        f.game_ended(GameGeneration::fixture(1), false);
        assert_eq!(f.screen, Screen::Lobby);
        assert_eq!(f.join_wait, (!refused).then_some(JoinModal::CannotConnect));
        assert_eq!(f.notice.as_ref().map(|m| m.prompt.as_str()), refused.then_some("Unable to enter game, game is full"));
    }
}

#[cfg(all(windows, feature = "world"))]
#[test]
fn realm_logon_refusals_are_shown_but_tcpip_and_transport_failures_keep_their_routes() {
    use std::io::{Error, ErrorKind};
    let refusal = |c: u32| Error::new(ErrorKind::ConnectionRefused,
        format!("D2GS refused the join with code {c} ({}) while waiting for GameFlags", d2_gs::system_error::system_error_key(c, false)));
    let realm = crate::realm_ui::embedded::logon_refusal(false, &refusal(code::GAME_FULL), true).expect("realm refusal notice");
    assert_eq!(shown(&realm), "Unable to enter game, game is full");
    // the character's expansion flag selects the Baal text the server-side key (expansion false) does not name
    let locked = crate::realm_ui::embedded::logon_refusal(false, &refusal(code::NIGHTMARE_LOCKED), true).unwrap();
    assert_eq!(shown(&locked), "You must first defeat Baal in Normal difficulty.");
    // TCP/IP: the save sink presents the refusal (`worker_tcpip::notices`); no second notice here
    assert_eq!(crate::realm_ui::embedded::logon_refusal(true, &refusal(code::GAME_FULL), true), None);
    // a transport failure is not a refusal: Cannot Connect stays
    for e in [Error::new(ErrorKind::ConnectionRefused, "connection refused"), Error::new(ErrorKind::TimedOut, "with code 15")] {
        assert_eq!(crate::realm_ui::embedded::logon_refusal(false, &e, true), None);
    }
    // Mod-handshake rejections on Realm surface their structured mod list instead of a generic disconnect.
    let mod_reject = d2_gs::d2r::ModReject::rejected(
        "Required server mods missing or outdated: custom-loot (>= 1.2.0, missing)",
        vec![d2_gs::d2r::ModRejectIssue {
            reason: d2_gs::d2r::ModRejectReason::Missing,
            mod_id: "custom-loot".into(),
            min_version: "1.2.0".into(),
            client_version: String::new(),
        }],
    );
    let mod_err = crate::wire::mod_protocol::mod_negotiation_error_to_io(
        d2_gs::d2r::ModNegotiationError::Rejected(mod_reject),
    );
    let realm_mod_notice = crate::realm_ui::embedded::logon_refusal(false, &mod_err, true)
        .expect("realm mod rejection notice");
    assert!(realm_mod_notice.contains("custom-loot: requires >= 1.2.0 (not installed)"));
    assert_eq!(crate::realm_ui::embedded::logon_refusal(true, &mod_err, true), None);
}

#[cfg(all(windows, feature = "world"))]
#[test]
fn a_game_ended_during_loading_is_not_attached_and_keeps_its_reason() {
    // still running: attach proceeds
    let (publisher, presenter, _actions) = crate::presentation::channel();
    assert_eq!(crate::realm_ui::embedded::ended_before_attach(&presenter), None);
    assert!(!publisher.is_closed());
    // a 0xB4 during loading: the network published its reason and ended before the window attached
    let notice = crate::play::server_end_reason(SessionEnd::SystemError(code::BAD_WAYPOINTS), false).unwrap();
    let end = publisher.end_first();
    publisher.disconnect(notice.clone());
    drop(end);
    assert_eq!(crate::realm_ui::embedded::ended_before_attach(&presenter), Some(Some(notice)));
    // the window side is closed, as a failed attach closes it
    assert!(publisher.is_closed());
    // an end without a reason (EOF) is still not attached
    let (publisher, presenter, _actions) = crate::presentation::channel();
    drop(publisher);
    assert_eq!(crate::realm_ui::embedded::ended_before_attach(&presenter), Some(None));
}
