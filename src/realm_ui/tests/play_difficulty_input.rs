use super::row;
use crate::realm_ui::{Cmd, Frontend, PrivatePlay, Reply, Screen, tcpip};
use d2r_ui::assets::{Assets, GameReader};
use d2r_ui::frontend::Layouts;
use d2r_ui::frontend::text_input::TextKey;
use d2r_ui::frontend::tree::{self, Node};
use d2r_ui::text::Fonts;
use d2r_ui::ui::{Input, Ui, UiState};

fn select(mut front: Frontend, max: u8) -> Frontend {
    front.reply(Reply::Characters(vec![row("First"), (row("Second").0, max)]));
    front.select.selected = Some(1);
    front
}

fn private(max: u8) -> Frontend {
    select(Frontend::tcpip(false, tcpip::DEFAULT_PORT), max)
}

fn assert_picking(front: &Frontend) {
    assert_eq!((front.screen, front.select.selected), (Screen::Select, Some(1)));
    assert!(matches!(&front.private_play, Some(PrivatePlay::Picking(name)) if name == "Second"));
    assert!(!front.busy && front.join_wait.is_none() && front.outbox.is_empty());
}

fn assert_host(front: &Frontend, expected: u8) {
    assert!(
        matches!(
            front.outbox.as_slice(),
            [Cmd::HostTcpip { character, difficulty, public: false, .. }]
                if character == "Second" && *difficulty == expected
        ),
        "expected one private host request for difficulty {expected}, got {:?}",
        front.outbox
    );
}

fn center(ui: &Ui<'_>, node: &Node) -> [f32; 2] {
    let [x, y] = tree::origin(ui, node, [0., 0.]);
    let [w, h] = ui.sheet_px(node.str("filename").expect("button sprite"));
    assert!(w > 0. && h > 0.);
    [x + w * 0.5, y + h * 0.5]
}

#[test]
#[ignore = "requires installed D2R CASC assets for the realm UI"]
fn play_and_difficulty_use_separate_input_frames() {
    use TextKey::{Char, Enter, Escape};

    // Run the real Select and difficulty widgets together, including same-frame state transitions.
    let reader = GameReader::new().expect("installed D2R CASC archives");
    let assets = Assets::load(Box::new(reader)).expect("installed realm UI assets");
    let layouts = Layouts::load(&assets).expect("installed realm layouts");
    let mut fonts = Fonts::new(&assets).expect("installed fonts");
    let mut state = UiState::default();
    let idle = Input {
        cursor: [-1., -1.],
        dt: 1. / 60.,
        ..Input::default()
    };
    let (play, normal) = {
        let ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
        let play = layouts.menu.get("QuickPlayButton").expect("Play button");
        let normal = layouts
            .play_difficulty
            .nodes
            .iter()
            .find(|node| node.str("onClickMessage") == Some("CharacterSelect:LoadCharacter:0"))
            .expect("Normal button");
        (center(&ui, play), center(&ui, normal))
    };
    let mut frame = |front: &mut Frontend, input: &Input, keys: &[TextKey]| {
        let mut ui = Ui::new(&assets, &mut fonts, input, &mut state, 1920, 1080);
        front.draw(&mut ui, &layouts, keys);
        let _ = ui.finish();
    };

    for (max, pick, expected) in [
        (2, Char('n'), 0),
        (2, Char('M'), 1),
        (2, Char('h'), 2),
        (2, Enter, 2),
        (1, Enter, 1),
    ] {
        let mut front = private(max);
        frame(&mut front, &idle, &[Enter]);
        assert_picking(&front);
        frame(&mut front, &idle, &[]);
        assert_picking(&front);
        frame(&mut front, &idle, &[pick]);
        assert_host(&front, expected);
    }

    let mut front = private(1);
    frame(&mut front, &idle, &[Char('N'), Enter]);
    assert_picking(&front);
    frame(&mut front, &idle, &[Char('H')]);
    assert_picking(&front);
    frame(&mut front, &idle, &[Escape]);
    assert!(front.private_play.is_none() && !front.exit && front.outbox.is_empty());
    assert_eq!(front.screen, Screen::Select);
    frame(&mut front, &idle, &[Enter, Enter]);
    assert_picking(&front);
    frame(&mut front, &idle, &[Char('m')]);
    assert_host(&front, 1);

    let mut online = select(Frontend::default(), 2);
    frame(&mut online, &idle, &[Enter]);
    assert_picking(&online);
    frame(&mut online, &idle, &[Char('N')]);
    assert!(
        matches!(online.outbox.as_slice(), [Cmd::PlayPrivate { character, difficulty: 0, .. }] if character == "Second")
    );

    let mut direct = private(0);
    frame(&mut direct, &idle, &[Enter]);
    assert_host(&direct, 0);

    let mut click = |front: &mut Frontend, cursor| {
        frame(
            front,
            &Input {
                cursor,
                pressed: true,
                down: true,
                ..idle.clone()
            },
            &[],
        );
        assert!(front.outbox.is_empty());
        frame(
            front,
            &Input {
                cursor,
                released: true,
                ..idle.clone()
            },
            &[],
        );
    };
    let mut mouse = private(2);
    click(&mut mouse, play);
    assert_picking(&mouse);
    click(&mut mouse, normal);
    assert_host(&mouse, 0);
    let mut direct = private(0);
    click(&mut direct, play);
    assert_host(&direct, 0);

    let mut deferred = private(2);
    stage_frame(&mut deferred, true);
    click(&mut deferred, play);
    assert_picking(&deferred);
    click(&mut deferred, normal);
    assert!(deferred.stage_choice.is_some() && deferred.outbox.is_empty());
    stage_frame(&mut deferred, false);
    frame(&mut deferred, &idle, &[]);
    deferred.flush_stage_choice();
    assert_host(&deferred, 0);
}

#[test]
#[ignore = "requires installed D2R CASC assets for the realm UI"]
fn fresh_host_join_and_lobby_filter_input() {
    use crate::realm_ui::{JoinState, SelectEvent, worker::LobbyCmd};
    use d2r_ui::frontend::{DIFFICULTY_KEYS, dropdown_list, tcpip as controls};

    let reader = GameReader::new().expect("installed D2R CASC archives");
    let assets = Assets::load(Box::new(reader)).expect("installed realm UI assets");
    let layouts = Layouts::load(&assets).expect("installed realm layouts");
    let mut fonts = Fonts::new(&assets).expect("installed fonts");
    let mut state = UiState::default();
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Input::default() };
    let (left, right, toggle, field, up) = {
        let ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
        let play = layouts.menu.get("QuickPlayButton").unwrap();
        let other = layouts.menu.get("SecondaryContextButton").unwrap();
        let button = assets.sheet(play.str("filename").unwrap()).unwrap().size();
        let icon = assets.sheet(controls::TOGGLE_SPRITE).unwrap().size();
        let [x, y] = ui.anchored(play.anchor, controls::toggle_at(play, button, icon));
        let filter = layouts.join_game.get("DifficultyDropdown").unwrap();
        (
            center(&ui, play),
            center(&ui, other),
            [x + ui.px(icon[0] * 0.5), y + ui.px(icon[1] * 0.5)],
            tree::rect(&ui, filter, [0., 0.]),
            filter.fields.get("expandUpwards").and_then(|v| v.as_bool()) == Some(true),
        )
    };
    let mut click = |front: &mut Frontend, cursor| {
        for pressed in [true, false] {
            let input = Input { cursor, pressed, down: pressed, released: !pressed, ..idle.clone() };
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
            front.draw(&mut ui, &layouts, &[]);
            let _ = ui.finish();
        }
        state.open_dropdown.is_some()
    };

    // Both TCP/IP versions share Select. Keep the settings write outside this fixture.
    let mut local = private(0);
    assert_eq!(local.select.tcpip.unwrap().left_key(), controls::PLAY_KEY);
    click(&mut local, toggle);
    assert!(matches!(local.host_events.as_slice(), [SelectEvent::SetPublic(true)]));
    assert!(local.outbox.is_empty());
    let mut public = select(Frontend::tcpip(true, tcpip::DEFAULT_PORT), 0);
    assert_eq!(assets.text(public.select.tcpip.unwrap().left_key()), "HOST GAME");
    click(&mut public, left);
    assert!(matches!(public.outbox.as_slice(),
        [Cmd::HostTcpip { character, public: true, difficulty: 0, .. }] if character == "Second"));
    assert_eq!(assets.text(controls::JOIN_KEY), "Join");
    for public in [false, true] {
        let mut guest = select(Frontend::tcpip(public, tcpip::DEFAULT_PORT), 0);
        click(&mut guest, right);
        assert!(matches!(&guest.tcpip_join,
            Some((panel, name)) if panel.state == JoinState::Entry && name == "Second"));
        assert!(guest.outbox.is_empty() && guest.private_play.is_none());
    }

    // Both gateways and the third-party realm use Lobby on the same right button.
    let mut online = select(Frontend::default(), 2);
    click(&mut online, right);
    assert!(matches!(online.outbox.as_slice(), [Cmd::ChooseCharacter(name)] if name == "Second"));
    online.outbox.clear();
    online.reply(Reply::CharacterChosen);
    assert!(matches!(online.outbox.as_slice(), [Cmd::ListGames]));
    online.outbox.clear();
    online.reply(Reply::Games(Vec::new()));
    let labels = layouts.join_game.nodes[0].fields["difficultyLabels"].as_array().unwrap();
    assert_eq!(labels.len(), DIFFICULTY_KEYS.len());
    for (i, expected) in ["Normal", "Nightmare", "Hell"].into_iter().enumerate() {
        let key = labels[i].as_str().unwrap();
        assert_eq!(key, DIFFICULTY_KEYS[i]);
        assert!(assets.text(key).eq_ignore_ascii_case(expected));
        assert!(click(&mut online, [field.x + field.w * 0.5, field.y + field.h * 0.5]));
        let row = dropdown_list::row_rect(field, i, labels.len(), up);
        assert!(!click(&mut online, [row.x + row.w * 0.5, row.y + row.h * 0.5]));
        assert_eq!(online.lobby.filter_difficulty, Some(i));
        assert!(matches!(online.outbox.as_slice(),
            [Cmd::Lobby(LobbyCmd::Filter { difficulty, search })]
                if usize::from(*difficulty) == i && search.is_empty()));
        online.outbox.clear();
    }
}

// Model the checked window's opening and adopted frames without starting a GPU job.
fn stage_frame(front: &mut Frontend, opening: bool) {
    front.stage_entry(opening, opening);
}

#[test]
#[ignore = "requires installed D2R CASC assets for the realm UI"]
fn opening_stage_keeps_only_the_deliberate_choice() {
    use TextKey::{Char, Enter, Escape};
    let reader = GameReader::new().unwrap();
    let assets = Assets::load(Box::new(reader)).unwrap();
    let layouts = Layouts::load(&assets).unwrap();
    let mut fonts = Fonts::new(&assets).unwrap();
    let mut state = UiState::default();
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Input::default() };
    let mut frame = |front: &mut Frontend, opening, keys: &[TextKey]| {
        stage_frame(front, opening);
        let mut ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
        front.draw(&mut ui, &layouts, keys);
        let _ = ui.finish();
        front.flush_stage_choice();
    };

    let mut f = private(2);
    frame(&mut f, true, &[Enter, Enter]);
    assert_picking(&f);
    frame(&mut f, false, &[]);
    assert_picking(&f);
    frame(&mut f, false, &[Escape]);
    assert!(f.private_play.is_none() && f.outbox.is_empty());

    let mut f = private(2);
    frame(&mut f, true, &[Enter]);
    frame(&mut f, true, &[Char('n')]);
    frame(&mut f, true, &[Escape]);
    frame(&mut f, false, &[]);
    assert!(f.private_play.is_none() && !f.exit && f.outbox.is_empty());

    for cancel in [true, false] {
        let mut f = private(2);
        frame(&mut f, true, &[Enter]);
        assert_picking(&f);
        frame(&mut f, true, &[Char('m')]);
        for _ in 0..3 {
            frame(&mut f, true, &[]);
            assert!(!f.busy && f.outbox.is_empty());
        }
        let keys: &[TextKey] = if cancel { &[Escape] } else { &[] };
        frame(&mut f, false, keys);
        frame(&mut f, false, &[]);
        if cancel {
            assert!(f.private_play.is_none() && !f.exit && f.outbox.is_empty());
        } else {
            assert_host(&f, 1);
        }
    }

    let mut f = private(0);
    frame(&mut f, true, &[Enter]);
    assert!(f.outbox.is_empty());
    frame(&mut f, false, &[]);
    assert_host(&f, 0);
}

fn waiting(mut f: Frontend) -> Frontend {
    use crate::realm_ui::SelectEvent;
    stage_frame(&mut f, true);
    f.on_select(SelectEvent::Play(1));
    f.resolve_play_difficulty(Some(1));
    assert!(f.stage_choice.is_some() && f.outbox.is_empty() && !f.busy);
    f
}

fn adopted(f: &mut Frontend) {
    stage_frame(f, false);
    f.choice_frame_ready = true;
    f.flush_stage_choice();
}

#[test]
fn opening_stage_revalidates_before_flushing_once() {
    use crate::realm_ui::{RosterTab, SelectEvent, worker};
    let mut f = waiting(select(Frontend::default(), 2));
    f.resolve_play_difficulty(Some(2));
    f.flush_stage_choice();
    stage_frame(&mut f, false);
    f.flush_stage_choice();
    assert!(f.outbox.is_empty());
    adopted(&mut f);
    f.flush_stage_choice();
    assert!(matches!(f.outbox.as_slice(), [Cmd::PlayPrivate { character, difficulty: 1, .. }] if character == "Second"));

    let mut f = waiting(select(Frontend::tcpip(true, 4500), 2));
    adopted(&mut f);
    assert!(matches!(f.outbox.as_slice(),
        [Cmd::HostTcpip { character, difficulty: 1, public: true, port: 4500, .. }] if character == "Second"));

    let changes: &[fn(&mut Frontend)] = &[
        |f| f.reply(Reply::Characters(f.rows.clone())),
        |f| f.reply(Reply::Characters(vec![row("First")])),
        |f| f.reply(Reply::Characters(vec![f.rows[1].clone(), row("First")])),
        |f| f.reply(Reply::Account(f.account.clone())),
        |f| f.reply(Reply::Closed("gone".into(), worker::CloseCause::Other)),
        |f| f.reply(Reply::Error("refused".into())),
        |f| f.reply(Reply::CreateCancelled),
        |f| f.reply(Reply::Looks(vec![])),
        |f| f.on_select(SelectEvent::SetPublic(true)),
        |f| f.account = "other".into(),
        |f| f.notice = Some(crate::realm_ui::Modal::message("fixture")),
        |f| f.join_wait = Some(crate::realm_ui::JoinModal::Wait),
        |f| f.return_fence = crate::realm_ui::ReturnFence::Active(crate::realm_ui::GameKey {
            generation: worker::GameGeneration::fixture(1),
            destination: worker::ReturnTo::CharacterSelect,
        }),
        |f| f.reply(Reply::RealmTerrorZones(vec![])),
        |f| f.select.selected = Some(0),
        |f| f.select.set_roster(RosterTab::Online),
        |f| f.select.tcpip = None,
        |f| f.select.tcpip.as_mut().unwrap().public = true,
        |f| f.tcpip_port += 1,
        |f| f.terror_zones = !f.terror_zones,
        |f| f.rows.push(row("SECOND")),
        |f| f.rows[1].1 = 0,
        |f| f.rows[1].0.class += 1,
        |f| { f.rows[1].0.hardcore = true; f.rows[1].0.dead = true; },
        |f| f.screen = Screen::Lobby,
        |f| f.exit = true,
        |f| f.busy = true,
        |f| f.queue = Some((0., None)),
        |f| f.stage_entry(true, false),
        |f| f.resolve_play_difficulty(None),
    ];
    for (case, change) in changes.iter().enumerate() {
        let mut f = waiting(private(2));
        change(&mut f);
        adopted(&mut f);
        assert!(f.stage_choice.is_none() && f.outbox.is_empty(), "case {case}");
    }

    let mut f = waiting(private(2));
    f.stage_entry(true, false);
    adopted(&mut f);
    assert!(f.private_play.is_none() && f.outbox.is_empty());
    f.on_select(SelectEvent::Play(1));
    f.resolve_play_difficulty(Some(0));
    assert_host(&f, 0);
}

#[test]
fn opening_stage_revokes_even_an_identical_zone_receipt_or_lost_channel() {
    use crate::realm_ui::{SelectEvent, realm_zones, worker};
    use std::sync::mpsc;
    for replace in [true, false] {
        let mut f = select(Frontend::default(), 2);
        f.reply(Reply::Account("fixture".into()));
        f.realm_zones = realm_zones::State::new(true);
        let receipt = || Reply::RealmTerrorZones(vec![("First".into(), 0), ("Second".into(), 2)]);
        f.reply(receipt());
        f.terror_zones = true;
        let mut f = waiting(f);
        if replace {
            f.reply(receipt());
        }
        adopted(&mut f);
        if replace {
            assert!(f.private_play.is_none() && f.outbox.is_empty());
        } else {
            // realm_choice keeps atomic PlayPrivateZones while forcing Terror Zones off.
            assert!(matches!(f.outbox.as_slice(),
                [Cmd::PlayPrivateZones { difficulty: 1, terror_zones: false, .. }]));
        }
    }

    let (commands, _rx) = mpsc::channel();
    let (tx, replies) = mpsc::channel();
    let worker = worker::Worker { commands, replies, thread: None };
    let mut f = waiting(private(2));
    drop(tx);
    assert!(f.next_worker_reply(&worker).is_none());
    adopted(&mut f);
    assert!(f.private_play.is_none() && f.outbox.is_empty());

    let mut f = private(1);
    stage_frame(&mut f, true);
    f.on_select(SelectEvent::Play(1));
    f.resolve_play_difficulty(Some(2));
    adopted(&mut f);
    assert_picking(&f);
}

#[test]
fn opening_stage_dispatch_owns_wait_events_until_revocation() {
    use crate::realm_ui::{Pointer, SelectEvent};
    use winit::event::ElementState::{Pressed, Released};
    use TextKey::{Enter, Escape};

    for key in [Enter, Escape] {
        for boundary in 0..4 {
            let mut f = waiting(private(2));
            let mut keys = Vec::new();
            let mut pointer = Pointer::default();
            f.selection_left(&mut pointer, Pressed);
            f.queue_key(&mut keys, Some(Enter), None, false);
            f.queue_key(&mut keys, Some(key), None, false);
            match boundary {
                0 => f.reply(Reply::Characters(f.rows.clone())),
                1 => f.stage_entry(true, false),
                2 => f.selection_focus_lost(&mut keys, &mut pointer),
                _ => f.reply(Reply::Error("refused".into())),
            }
            f.queue_key(&mut keys, Some(Enter), None, true);
            f.queue_key(&mut keys, Some(Escape), None, true);
            f.selection_left(&mut pointer, Released);
            assert!(!pointer.down && !pointer.pressed && !pointer.released);
            assert!(keys.is_empty() && f.stage_choice.is_none() && f.private_play.is_none());
            adopted(&mut f);
            assert!(!f.exit && f.outbox.is_empty());
            assert_eq!(f.notice.is_some(), boundary == 3);
            // The very next gesture belongs to the new layer, even before a redraw.
            f.selection_left(&mut pointer, Pressed);
            assert!(pointer.pressed && pointer.down);
            f.selection_left(&mut pointer, Released);
            assert!(pointer.released);
            f.queue_key(&mut keys, Some(Enter), None, false);
            assert_eq!(keys, [Enter]);
        }
    }

    let mut keys = Vec::new();
    let mut pointer = Pointer::default();
    let mut f = private(2);
    stage_frame(&mut f, true);
    f.on_select(SelectEvent::Play(1));
    f.queue_key(&mut keys, None, Some("m"), false);
    assert_eq!(keys, [TextKey::Char('m')]);
    f.selection_left(&mut pointer, Pressed);
    f.selection_focus_lost(&mut keys, &mut pointer);
    f.selection_left(&mut pointer, Released);
    assert!(keys.is_empty() && !pointer.pressed && !pointer.released);
    assert_picking(&f);

    // A skipped acquire cannot flush, and Escape needs no subsequent draw.
    let mut f = waiting(private(2));
    stage_frame(&mut f, false);
    f.flush_stage_choice();
    assert!(f.stage_choice.is_some() && f.outbox.is_empty());
    f.queue_key(&mut keys, Some(Escape), None, false);
    f.queue_key(&mut keys, Some(Escape), None, true);
    assert!(keys.is_empty() && f.private_play.is_none());
    adopted(&mut f);
    assert!(f.outbox.is_empty());
}

#[test]
#[ignore = "requires installed D2R CASC assets for the realm UI"]
fn opening_stage_dispatch_never_replays_wait_input_on_select_or_notice() {
    use crate::realm_ui::Pointer;
    use winit::event::ElementState::{Pressed, Released};
    use TextKey::{Enter, Escape};
    let reader = GameReader::new().unwrap();
    let assets = Assets::load(Box::new(reader)).unwrap();
    let layouts = Layouts::load(&assets).unwrap();
    let mut fonts = Fonts::new(&assets).unwrap();
    let mut state = UiState::default();
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Input::default() };
    let play = {
        let ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
        center(&ui, layouts.menu.get("QuickPlayButton").unwrap())
    };
    let mut frame = |f: &mut Frontend, keys: &mut Vec<TextKey>, p: &mut Pointer| {
        let input = Input {
            cursor: p.cursor, down: p.down,
            pressed: std::mem::take(&mut p.pressed),
            released: std::mem::take(&mut p.released),
            ..idle.clone()
        };
        let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
        let keys = std::mem::take(keys);
        f.draw(&mut ui, &layouts, &keys);
        let _ = ui.finish();
    };
    // A repeat between Account and Characters still belongs to sign-in.
    // A fresh press after Characters must survive even before the first draw.
    // Blur revokes that press even before stage_entry has run. After
    // refocus a new physical press is needed, and must still work.
    for (fresh, blur, repress) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, true, true),
    ] {
        let mut f = Frontend::default();
        let mut keys = Vec::new();
        let mut p = Pointer { cursor: play, ..Pointer::default() };
        f.reply_with_input(Reply::Account("Test".into()), &mut keys, &mut p);
        assert_eq!(f.screen, Screen::Connecting);
        f.queue_key(&mut keys, Some(Enter), None, true);
        f.selection_left(&mut p, Pressed);
        assert!(!keys.is_empty() && p.down);
        f.reply_with_input(Reply::Looks(Default::default()), &mut keys, &mut p);
        f.reply_with_input(Reply::OnlineEditions(Vec::new()), &mut keys, &mut p);
        f.reply_with_input(Reply::Characters(vec![row("First")]), &mut keys, &mut p);
        assert_eq!(f.screen, Screen::Select);
        f.selection_left(&mut p, Released);
        assert!(keys.is_empty() && !p.pressed && !p.down && !p.released, "sign-in input leaked into Select");
        if fresh {
            f.queue_key(&mut keys, Some(Enter), None, false);
        }
        if blur {
            f.selection_focus_lost(&mut keys, &mut p);
            if repress {
                f.queue_key(&mut keys, Some(Enter), None, false);
            }
        }
        stage_frame(&mut f, true);
        frame(&mut f, &mut keys, &mut p);
        stage_frame(&mut f, false);
        frame(&mut f, &mut keys, &mut p);
        f.flush_stage_choice();
        f.flush_stage_choice();
        if (fresh && !blur) || repress {
            assert!(matches!(f.outbox.as_slice(),
                [Cmd::PlayPrivate { character, difficulty: 0, .. }] if character == "First"));
        } else {
            assert!(f.private_play.is_none() && f.stage_choice.is_none() && f.outbox.is_empty());
        }
    }

    // Escape belongs to the queue. An intervening Play click or Enter
    // must not restart the request when the cancellation arrives.
    for click in [false, true] {
        let mut f = submitted_play();
        let mut keys = Vec::new();
        let mut p = Pointer { cursor: play, ..Pointer::default() };
        f.reply_with_input(Reply::Queued(None), &mut keys, &mut p);
        f.queue_key(&mut keys, Some(Escape), None, false);
        frame(&mut f, &mut keys, &mut p);
        assert!(matches!(f.outbox.pop(), Some(Cmd::CancelCreate)));
        if click {
            f.selection_left(&mut p, Pressed);
            f.selection_left(&mut p, Released);
        } else {
            f.queue_key(&mut keys, Some(Enter), None, false);
        }
        f.reply_with_input(Reply::Characters(vec![row("Second")]), &mut keys, &mut p);
        f.reply_with_input(Reply::CreateCancelled, &mut keys, &mut p);
        frame(&mut f, &mut keys, &mut p);
        assert!(f.private_play.is_none() && f.outbox.is_empty() && !f.exit);
        f.queue_key(&mut keys, Some(Enter), None, false);
        frame(&mut f, &mut keys, &mut p);
        assert!(matches!(f.outbox.as_slice(),
            [Cmd::PlayPrivate { character, difficulty: 0, .. }] if character == "Second"));
    }

    // A held Enter must not select Hell on the next acquired frame.
    let mut keys = Vec::new();
    let mut p = Pointer { cursor: play, ..Pointer::default() };
    let mut f = private(2);
    stage_frame(&mut f, true);
    f.queue_key(&mut keys, Some(Enter), None, false);
    frame(&mut f, &mut keys, &mut p);
    assert_picking(&f);
    f.queue_key(&mut keys, Some(Enter), None, true);
    f.queue_key(&mut keys, None, Some("nMH"), true);
    frame(&mut f, &mut keys, &mut p);
    assert!(f.stage_choice.is_none());
    f.queue_key(&mut keys, None, Some("m"), false);
    let replacement = Reply::Characters(f.rows.clone());
    f.before_selection_reply(&replacement, &mut keys, &mut p);
    f.reply(replacement);
    frame(&mut f, &mut keys, &mut p);
    assert_picking(&f);
    assert!(f.stage_choice.is_none());
    f.queue_key(&mut keys, Some(Enter), None, false);
    frame(&mut f, &mut keys, &mut p);
    adopted(&mut f);
    assert_host(&f, 2);

    // UiState captured Play on the previous roster. The release must
    // not click the same widget for a different hero.
    let mut f = private(0);
    stage_frame(&mut f, true);
    f.selection_left(&mut p, Pressed);
    frame(&mut f, &mut keys, &mut p);
    f.queue_key(&mut keys, Some(Enter), None, false);
    let replacement = Reply::Characters(vec![row("First"), row("Other")]);
    f.before_selection_reply(&replacement, &mut keys, &mut p);
    f.reply(replacement);
    f.selection_left(&mut p, Released);
    assert!(keys.is_empty() && !p.released);
    frame(&mut f, &mut keys, &mut p);
    assert!(f.private_play.is_none() && f.stage_choice.is_none() && f.outbox.is_empty());

    for key in [Enter, Escape] {
        for replacement in [true, false] {
            let mut f = private(0);
            let mut keys = vec![Enter];
            let mut p = Pointer { cursor: play, ..Pointer::default() };
            stage_frame(&mut f, true);
            frame(&mut f, &mut keys, &mut p);
            assert!(f.stage_choice.is_some());
            f.selection_left(&mut p, Pressed);
            f.queue_key(&mut keys, Some(key), None, false);
            if replacement {
                f.reply(Reply::Characters(f.rows.clone()));
            } else {
                f.stage_entry(true, false);
            }
            f.selection_left(&mut p, Released);
            stage_frame(&mut f, false);
            for _ in 0..2 {
                frame(&mut f, &mut keys, &mut p);
                f.flush_stage_choice();
                assert!(!f.exit && f.private_play.is_none() && f.stage_choice.is_none() && f.outbox.is_empty());
            }
            if replacement {
                f.selection_left(&mut p, Pressed);
                frame(&mut f, &mut keys, &mut p);
                assert!(f.outbox.is_empty());
                f.selection_left(&mut p, Released);
            } else {
                f.queue_key(&mut keys, Some(Enter), None, false);
            }
            frame(&mut f, &mut keys, &mut p);
            assert_host(&f, 0);
        }

        let mut f = waiting(private(2));
        let mut keys = Vec::new();
        let mut p = Pointer { cursor: idle.cursor, ..Pointer::default() };
        f.queue_key(&mut keys, Some(key), None, false);
        f.selection_focus_lost(&mut keys, &mut p);
        stage_frame(&mut f, false);
        frame(&mut f, &mut keys, &mut p);
        f.flush_stage_choice();
        assert!(!f.exit && f.private_play.is_none() && f.stage_choice.is_none() && f.outbox.is_empty());
        f.queue_key(&mut keys, Some(Enter), None, false);
        frame(&mut f, &mut keys, &mut p);
        assert_picking(&f);
        f.queue_key(&mut keys, None, Some("m"), false);
        frame(&mut f, &mut keys, &mut p);
        assert_host(&f, 1);

        let mut f = waiting(private(2));
        stage_frame(&mut f, false);
        frame(&mut f, &mut keys, &mut p);
        assert!(f.choice_frame_ready && f.outbox.is_empty());
        f.queue_key(&mut keys, Some(key), None, false);
        f.flush_stage_choice();
        f.flush_stage_choice();
        if key == Escape {
            assert!(f.outbox.is_empty() && f.private_play.is_none());
        } else {
            assert_host(&f, 1);
            f.outbox.clear();
        }
        f.reply(Reply::Error("refused".into()));
        f.queue_key(&mut keys, Some(key), None, true);
        frame(&mut f, &mut keys, &mut p);
        assert!(f.notice.is_some() && !f.exit && f.outbox.is_empty());
        f.queue_key(&mut keys, Some(Escape), None, false);
        frame(&mut f, &mut keys, &mut p);
        assert!(f.notice.is_none() && !f.exit);
    }
}

#[test]
fn opening_stage_dispatch_rejects_disabled_input_and_preserves_editing() {
    use crate::realm_ui::{Pointer, SelectEvent};
    use winit::event::ElementState::{Pressed, Released};
    use TextKey::{Char, Down, Enter, Escape};
    let mut f = select(Frontend::default(), 0);
    stage_frame(&mut f, true);
    f.select.selected = Some(0);
    f.on_select(SelectEvent::Delete(0));
    assert!(f.busy && matches!(f.outbox.pop(), Some(Cmd::DeleteCharacter(name)) if name == "First"));
    let mut keys = Vec::new();
    let mut p = Pointer::default();
    f.queue_key(&mut keys, Some(Enter), None, false);
    f.selection_left(&mut p, Pressed);
    assert!(keys.is_empty() && !p.down && !p.pressed);
    let replacement = Reply::Characters(vec![row("Second")]);
    f.before_selection_reply(&replacement, &mut keys, &mut p);
    f.reply(replacement);
    f.selection_left(&mut p, Released);
    assert!(!f.busy && !p.released && keys.is_empty());
    f.queue_key(&mut keys, Some(Down), None, true);
    f.queue_key(&mut keys, Some(Enter), None, false);
    f.queue_key(&mut keys, Some(Enter), None, true);
    f.queue_key(&mut keys, Some(Enter), None, false);
    assert_eq!(keys, [Down, Enter, Enter]);
    keys.clear();
    let mut f = private(0);
    f.on_select(SelectEvent::Join(1));
    assert!(f.tcpip_join.is_some());
    f.queue_key(&mut keys, None, Some("nhm"), true);
    f.queue_key(&mut keys, Some(Escape), None, false);
    assert_eq!(keys, [Char('n'), Char('h'), Char('m'), Escape]);
}

#[test]
fn opening_stage_refused_lobby_allows_another_hero_to_play_once() {
    use crate::realm_ui::SelectEvent;
    let mut f = select(Frontend::default(), 2);
    stage_frame(&mut f, true);
    f.select.selected = Some(0);
    f.on_select(SelectEvent::Lobby(0));
    assert!(matches!(f.outbox.pop(), Some(Cmd::ChooseCharacter(name)) if name == "First"));
    f.reply(Reply::Error("refused".into()));
    assert!(f.notice.take().is_some() && !f.busy && f.chosen.is_none());
    f.on_select(SelectEvent::Play(1));
    f.resolve_play_difficulty(Some(1));
    assert!(f.stage_choice.is_some() && f.outbox.is_empty());
    adopted(&mut f);
    f.flush_stage_choice();
    assert!(matches!(f.outbox.as_slice(),
        [Cmd::PlayPrivate { character, difficulty: 1, .. }] if character == "Second"));
}

#[test]
fn opening_stage_rechecks_roster_and_zone_boundaries() {
    use crate::realm_ui::{GameKey, ReturnFence, RosterTab, SelectEvent, realm_zones, worker};
    let mut f = waiting(select(Frontend::default(), 2));
    f.reply(Reply::Looks(vec![]));
    adopted(&mut f);
    assert!(f.private_play.is_none() && f.outbox.is_empty());
    f.reply(Reply::OnlineEditions(vec![]));
    f.reply(Reply::Characters(f.rows.clone()));
    adopted(&mut f);
    assert!(f.private_play.is_none() && f.outbox.is_empty());

    let mut f = select(Frontend::default(), 2);
    f.select.set_roster(RosterTab::Offline);
    stage_frame(&mut f, true);
    f.on_select(SelectEvent::Play(1));
    assert!(f.stage_choice.is_none() && f.private_play.is_none() && f.outbox.is_empty());

    let mut f = select(Frontend::default(), 2);
    f.realm_zones = realm_zones::State::new(true);
    stage_frame(&mut f, true);
    f.on_select(SelectEvent::Play(1));
    assert!(f.notice.is_some() && f.stage_choice.is_none() && f.outbox.is_empty());

    let mut f = waiting(private(2));
    f.return_fence = ReturnFence::Returning {
        key: GameKey { generation: worker::GameGeneration::fixture(1), destination: worker::ReturnTo::CharacterSelect },
        acknowledgement: None,
    };
    adopted(&mut f);
    assert!(f.private_play.is_none() && f.outbox.is_empty());

    if !crate::ruleset::rotw_available() {
        let mut f = waiting(private(2));
        f.offline_editions = vec![None, Some(d2_save::d2r::game_version::WARLOCK)];
        adopted(&mut f);
        assert!(f.private_play.is_none() && f.outbox.is_empty());
    }

    for preference in [true, false] {
        let mut f = private(2);
        f.terror_zones = preference;
        f.reply(Reply::Looks(vec![worker::Look {
            name: "Second".into(), class: 1, appearance: [0xff; 11], colors: [0xff; 11],
            worn: Vec::new(), native_terror: Some([false, true, false]), confirmed_act: None,
        }]));
        let mut f = waiting(f);
        adopted(&mut f);
        // creator_terror_zones forces Terror Zones off.
        assert!(matches!(f.outbox.as_slice(), [Cmd::HostTcpip { difficulty: 1, terror_zones: false, .. }]));
    }
}

fn submitted_play() -> Frontend {
    let mut f = select(Frontend::default(), 0);
    f.on_select(crate::realm_ui::SelectEvent::EnterPlay(1));
    assert!(matches!(f.outbox.pop(), Some(Cmd::PlayPrivate { character, difficulty: 0, .. }) if character == "Second"));
    f
}

#[test]
fn roster_owner_queue_cancel_drops_keys_even_after_blur() {
    use TextKey::{Enter, Escape};
    for blur in [true, false] {
        let mut f = submitted_play();
        let mut keys = Vec::new();
        let mut p = Default::default();
        f.reply_with_input(Reply::Queued(None), &mut keys, &mut p);
        f.queue_key(&mut keys, Some(Escape), None, false);
        f.reply_with_input(Reply::Queued(Some(2)), &mut keys, &mut p);
        assert_eq!(keys, [Escape]);
        keys.clear();
        f.queue_key(&mut keys, Some(Enter), None, false);
        f.queue_key(&mut keys, Some(Escape), None, false);
        if blur {
            f.selection_focus_lost(&mut keys, &mut p);
        }
        f.reply_with_input(Reply::Characters(vec![row("Second")]), &mut keys, &mut p);
        assert!(f.busy && f.queue.is_some());
        f.reply_with_input(Reply::CreateCancelled, &mut keys, &mut p);
        assert!(keys.is_empty() && f.roster_input() && !f.busy && f.outbox.is_empty());
        f.queue_key(&mut keys, Some(Enter), None, true);
        f.queue_key(&mut keys, Some(Escape), None, true);
        f.queue_key(&mut keys, None, Some("nMH"), true);
        f.queue_key(&mut keys, Some(Enter), None, false);
        assert_eq!(keys, [Enter]);
    }
}

#[test]
fn roster_owner_queue_cancel_cuts_complete_and_held_clicks() {
    use winit::event::ElementState::{Pressed, Released};
    for held in [false, true] {
        let mut f = submitted_play();
        let mut keys = Vec::new();
        let mut p = Default::default();
        f.reply_with_input(Reply::Queued(None), &mut keys, &mut p);
        f.selection_left(&mut p, Pressed);
        if !held {
            f.selection_left(&mut p, Released);
        }
        f.reply_with_input(Reply::CreateCancelled, &mut keys, &mut p);
        if held {
            f.selection_left(&mut p, Released);
        }
        assert!(!p.down && !p.pressed && !p.released);
        f.selection_left(&mut p, Pressed);
        f.selection_left(&mut p, Released);
        assert!(p.pressed && p.released);
    }
}

#[test]
fn roster_owner_wait_escape_does_not_cancel_a_new_queue() {
    let mut f = submitted_play();
    let mut keys = Vec::new();
    let mut p = Default::default();
    f.queue_key(&mut keys, Some(TextKey::Escape), None, false);
    f.reply_with_input(Reply::Queued(None), &mut keys, &mut p);
    assert!(keys.is_empty() && f.busy && f.queue.is_some());
}

#[test]
fn roster_owner_refusal_needs_its_own_acknowledgement() {
    let mut f = submitted_play();
    let mut keys = Vec::new();
    let mut p = Default::default();
    f.reply_with_input(Reply::Queued(None), &mut keys, &mut p);
    f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
    f.reply_with_input(Reply::Error("refused".into()), &mut keys, &mut p);
    assert!(f.notice.is_some() && keys.is_empty());
    f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
    f.reply_with_input(Reply::Characters(vec![row("Second")]), &mut keys, &mut p);
    assert_eq!(keys, [TextKey::Enter]);
}

#[test]
fn roster_owner_child_input_cannot_survive_private_return() {
    use crate::realm_ui::{GameGeneration, GameTicket, JoinModal, ReturnTo, worker::ReturnedGame};
    use winit::event::ElementState::{Pressed, Released};
    for connected in [true, false] {
        let mut f = submitted_play();
        let mut keys = Vec::new();
        let mut p = Default::default();
        let Reply::Joined(mut game) = super::joined_fixture(GameTicket {
            address: std::net::Ipv4Addr::LOCALHOST, port: 4000, game_hash: 1, game_token: 2,
            game_name: String::new(), character: Some(("Second".into(), 1)),
        }) else { unreachable!() };
        game.destination = ReturnTo::CharacterSelect;
        let generation = game.generation;
        f.reply_with_input(Reply::Queued(None), &mut keys, &mut p);
        f.queue_key(&mut keys, Some(TextKey::Escape), None, false);
        f.reply_with_input(Reply::Joined(game), &mut keys, &mut p);
        f.joined.take();
        if connected {
            f.game_connected();
        }
        f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
        f.selection_left(&mut p, Pressed);
        f.game_ended(generation, connected);
        assert!(matches!(f.outbox.pop(), Some(Cmd::GameEnded { .. })));
        f.selection_left(&mut p, Released);
        assert!(keys.is_empty() && !p.pressed && !p.released);
        f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
        if !connected {
            f.selection_left(&mut p, Pressed);
        }
        let returned = |id| Reply::GameReturned(ReturnedGame::fixture(
            id, ReturnTo::CharacterSelect, Vec::new(), vec![row("Second")],
        ));
        f.reply_with_input(returned(GameGeneration::fixture(2)), &mut keys, &mut p);
        assert!(f.finish_worker_batch().is_none() && f.busy);
        f.reply_with_input(returned(generation), &mut keys, &mut p);
        f.finish_worker_batch().unwrap();
        assert!(!f.busy && f.outbox.is_empty());
        if connected {
            assert!(keys.is_empty());
        } else {
            f.selection_left(&mut p, Released);
            assert!(p.pressed && p.released);
            assert_eq!(f.join_wait, Some(JoinModal::CannotConnect));
            assert_eq!(keys, [TextKey::Enter]);
        }
    }
}

#[test]
fn roster_owner_intro_skip_survives_characters_without_replay() {
    use winit::event::ElementState::{Pressed, Released};
    for click in [false, true] {
        let mut f = Frontend::default();
        let mut keys = Vec::new();
        let mut p = Default::default();
        if click {
            f.selection_left(&mut p, Pressed);
        } else {
            f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
        }
        f.route_window_reply(Reply::Characters(vec![row("First")]), &mut keys, &mut p, true);
        assert!(p.take_intro_skip(&mut keys));
        if click {
            f.selection_left(&mut p, Released);
        }
        assert!(keys.is_empty() && !p.pressed && !p.released && !p.down);
        assert!(!p.take_intro_skip(&mut keys));
        f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
        assert_eq!(keys, [TextKey::Enter]);
    }
}

#[test]
fn roster_owner_tcpip_wait_cannot_authorize_return_or_failure() {
    use crate::realm_ui::{GameTicket, JoinEvent, ReturnTo, SelectEvent};
    use winit::event::ElementState::{Pressed, Released};
    for joined in [true, false] {
        let mut f = private(0);
        f.on_select(SelectEvent::Join(1));
        f.on_tcpip_join(JoinEvent::Join("127.0.0.1:4100".into()));
        assert!(matches!(f.outbox.pop(), Some(Cmd::JoinTcpip { .. })));
        let mut keys = Vec::new();
        let mut p = Default::default();
        f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
        f.selection_left(&mut p, Pressed);
        if joined {
            let Reply::Joined(mut game) = super::joined_fixture(GameTicket {
                address: std::net::Ipv4Addr::LOCALHOST, port: 4100, game_hash: 1, game_token: 2,
                game_name: String::new(), character: Some(("Second".into(), 1)),
            }) else { unreachable!() };
            game.destination = ReturnTo::CharacterSelect;
            f.reply_with_input(Reply::Joined(game), &mut keys, &mut p);
            assert_eq!(f.screen, Screen::InGame);
        } else {
            f.reply_with_input(Reply::Error("refused".into()), &mut keys, &mut p);
        }
        assert!(keys.is_empty() && !p.pressed && !p.down);
        f.selection_left(&mut p, Released);
        assert!(!p.released);
    }
}

#[test]
fn roster_owner_replaced_notice_requires_fresh_input() {
    use crate::realm_ui::JoinModal;
    use winit::event::ElementState::{Pressed, Released};
    let mut f = private(0);
    f.join_wait = Some(JoinModal::CannotConnect);
    let mut keys = Vec::new();
    let mut p = Default::default();
    for message in ["refused", "save failed"] {
        f.queue_key(&mut keys, Some(TextKey::Enter), None, false);
        f.selection_left(&mut p, Pressed);
        assert_eq!(keys, [TextKey::Enter]);
        f.reply_with_input(Reply::Error(message.into()), &mut keys, &mut p);
        f.selection_left(&mut p, Released);
        assert!(keys.is_empty() && !p.pressed && !p.released);
        assert_eq!(f.notice.as_ref().unwrap().prompt, message);
    }
}

#[test]
fn roster_owner_blur_during_wait_suppresses_captured_release() {
    use winit::event::ElementState::{Pressed, Released};
    let mut f = submitted_play();
    let mut keys = Vec::new();
    let mut p = crate::realm_ui::Pointer { down: true, ..Default::default() };
    f.selection_focus_lost(&mut keys, &mut p);
    p.down = false;
    f.reply_with_input(Reply::Queued(None), &mut keys, &mut p);
    f.reply_with_input(Reply::CreateCancelled, &mut keys, &mut p);
    f.selection_left(&mut p, Released);
    assert!(!p.released);
    f.selection_left(&mut p, Pressed);
    f.selection_left(&mut p, Released);
    assert!(p.pressed && p.released);
}
