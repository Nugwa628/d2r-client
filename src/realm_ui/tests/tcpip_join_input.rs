//! The visible TCP/IP Join flow, driven only by pointer and key input through
//! `Frontend::draw` with the installed layouts. The worker is replaced by synthetic replies.
use super::{joined_fixture, row};
use crate::realm_ui::{Cmd, Frontend, JoinState, PrivatePlay, Reply, Screen, tcpip};
use d2_bnet::session::GameTicket;
use d2r_ui::assets::{Assets, GameReader};
use d2r_ui::frontend::Layouts;
use d2r_ui::frontend::text_input::TextKey;
use d2r_ui::frontend::tree::{self, Node};
use d2r_ui::text::Fonts;
use d2r_ui::ui::{Input, Ui, UiState};

fn center(ui: &Ui<'_>, node: &Node) -> [f32; 2] {
    let [x, y] = tree::origin(ui, node, [0., 0.]);
    let [w, h] = ui.sheet_px(node.str("filename").expect("button sprite"));
    assert!(w > 0. && h > 0., "{} has no sprite size", node.name);
    [x + w * 0.5, y + h * 0.5]
}

type Draw<'a> = dyn FnMut(&mut Frontend, &Input, &[TextKey]) + 'a;

fn frame(draw: &mut Draw<'_>, front: &mut Frontend, idle: &Input, keys: &[TextKey]) {
    draw(front, idle, keys);
}

/// Press and release over `cursor`, then one idle frame.
fn click(draw: &mut Draw<'_>, front: &mut Frontend, idle: &Input, cursor: [f32; 2]) {
    for pressed in [true, false] {
        let input = Input { cursor, pressed, down: pressed, released: !pressed, ..idle.clone() };
        draw(front, &input, &[]);
    }
    draw(front, idle, &[]);
}

fn typed(text: &str) -> Vec<TextKey> {
    text.chars().map(TextKey::Char).collect()
}

fn panel(front: &Frontend) -> (&JoinState, &str) {
    let (panel, character) = front.tcpip_join.as_ref().expect("the join panel is open");
    assert_eq!(character, "Second");
    (&panel.state, panel.input.text())
}

fn refused_join() -> Frontend {
    use crate::realm_ui::{JoinEvent, SelectEvent};

    let mut front = Frontend::tcpip(false, tcpip::DEFAULT_PORT);
    front.reply(Reply::Characters(vec![row("First"), row("Second")]));
    front.tcpip_address = "127.0.0.1:4100".into();
    front.on_select(SelectEvent::Join(1));
    front.on_tcpip_join(JoinEvent::Join("127.0.0.1:4100".into()));
    assert!(matches!(front.outbox.pop(), Some(Cmd::JoinTcpip { .. })));
    assert_eq!(panel(&front).0, &JoinState::Wait);
    front.reply_with_input(Reply::Error("refused".into()), &mut Vec::new(), &mut Default::default());
    assert_eq!(panel(&front).0, &JoinState::Failed("refused".into()));
    front
}

#[test]
fn refused_join_requires_fresh_enter_to_dismiss() {
    let mut front = refused_join();
    let mut keys = Vec::new();
    front.queue_key(&mut keys, Some(TextKey::Enter), None, true);
    assert!(keys.is_empty());
    front.queue_key(&mut keys, Some(TextKey::Enter), None, false);
    assert_eq!(keys, [TextKey::Enter]);
}

#[test]
fn retained_address_requires_fresh_enter_but_allows_edit_repeats() {
    use TextKey::{Backspace, Char, Enter, Escape, Left, Right};

    let mut front = refused_join();
    // Model the panel's acknowledgement independently of the Failed key filter.
    front.tcpip_join.as_mut().unwrap().0.state = JoinState::Entry;
    let mut keys = Vec::new();
    front.queue_key(&mut keys, Some(Enter), None, true);
    assert!(keys.is_empty());
    front.queue_key(&mut keys, None, Some("nMh"), true);
    for key in [Left, Right, Backspace] {
        front.queue_key(&mut keys, Some(key), None, true);
    }
    front.queue_key(&mut keys, Some(Escape), None, false);
    front.queue_key(&mut keys, Some(Enter), None, false);
    assert_eq!(keys, [Char('n'), Char('M'), Char('h'), Left, Right, Backspace, Escape, Enter]);
}

#[test]
#[ignore = "requires installed D2R CASC assets for the realm UI"]
fn visible_join_panel_round_trip() {
    use TextKey::{Backspace, Enter, Escape};

    let reader = GameReader::new().expect("installed D2R CASC archives");
    let assets = Assets::load(Box::new(reader)).expect("installed realm UI assets");
    let layouts = Layouts::load(&assets).expect("installed realm layouts");
    let mut fonts = Fonts::new(&assets).expect("installed fonts");
    let mut state = UiState::default();
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Input::default() };
    let (join, ok, close) = {
        let ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
        let join = layouts.menu.get("SecondaryContextButton").expect("Join button");
        let ok = layouts
            .join_modal
            .nodes
            .iter()
            .find(|n| n.kind == "ButtonWidget" && n.name == "Ok")
            .expect("joingamemodalhd Ok button");
        let close = layouts.tcpip.as_ref().and_then(|t| t.get("Cancel")).expect("tcpippanelhd close button");
        (center(&ui, join), center(&ui, ok), center(&ui, close))
    };
    let mut draw = |front: &mut Frontend, input: &Input, keys: &[TextKey]| {
        let mut ui = Ui::new(&assets, &mut fonts, input, &mut state, 1920, 1080);
        front.draw(&mut ui, &layouts, keys);
        let _ = ui.finish();
    };

    // A dead hardcore character cannot open the join panel.
    let mut dead = Frontend::tcpip(false, tcpip::DEFAULT_PORT);
    let (mut gone, max) = row("Second");
    (gone.hardcore, gone.dead) = (true, true);
    dead.reply(Reply::Characters(vec![row("First"), (gone, max)]));
    dead.select.selected = Some(1);
    click(&mut draw, &mut dead, &idle, join);
    assert!(dead.tcpip_join.is_none() && dead.outbox.is_empty());

    for public in [false, true] {
        let mut front = Frontend::tcpip(public, tcpip::DEFAULT_PORT);
        front.reply(Reply::Characters(vec![row("First"), row("Second")]));
        front.select.selected = Some(1);

        // Join opens the empty entry; typing reaches only the field.
        click(&mut draw, &mut front, &idle, join);
        assert_eq!(panel(&front), (&JoinState::Entry, ""));
        frame(&mut draw, &mut front, &idle, &typed("127.0.0.1:4100"));
        assert_eq!(panel(&front), (&JoinState::Entry, "127.0.0.1:4100"));
        assert!(front.outbox.is_empty() && front.private_play.is_none() && !front.exit);

        // Ok sends the join and holds the panel in Wait; Escape and the close button cannot leave it.
        click(&mut draw, &mut front, &idle, ok);
        assert!(
            matches!(front.outbox.as_slice(), [Cmd::JoinTcpip { character, address }]
                if character == "Second" && address == "127.0.0.1:4100"),
            "public {public}: {:?}",
            front.outbox
        );
        front.outbox.clear();
        assert_eq!(panel(&front).0, &JoinState::Wait);
        assert!(matches!(&front.private_play, Some(PrivatePlay::Starting(name)) if name == "Second"));
        frame(&mut draw, &mut front, &idle, &[Escape]);
        click(&mut draw, &mut front, &idle, close);
        assert_eq!(panel(&front).0, &JoinState::Wait);
        assert!(front.outbox.is_empty() && !front.exit && front.screen == Screen::Select);

        // A refused join shows its text in the panel and frees the character for another attempt.
        front.reply(Reply::Error("Unable to connect".into()));
        assert_eq!(panel(&front).0, &JoinState::Failed("Unable to connect".into()));
        assert!(front.private_play.is_none() && front.notice.is_none() && front.join_wait.is_none());
        let mut pending = Vec::new();
        front.queue_key(&mut pending, Some(Enter), None, true);
        frame(&mut draw, &mut front, &idle, &pending);
        assert_eq!(panel(&front), (&JoinState::Failed("Unable to connect".into()), "127.0.0.1:4100"));
        assert!(front.outbox.is_empty());
        pending.clear();
        front.queue_key(&mut pending, Some(Enter), None, false);
        frame(&mut draw, &mut front, &idle, &pending);
        assert_eq!(panel(&front), (&JoinState::Entry, "127.0.0.1:4100"));
        pending.clear();
        front.queue_key(&mut pending, Some(Enter), None, true);
        frame(&mut draw, &mut front, &idle, &pending);
        assert_eq!(panel(&front), (&JoinState::Entry, "127.0.0.1:4100"));
        assert!(front.outbox.is_empty() && front.private_play.is_none());

        // A typed address that is not one fails in the panel without a request.
        let mut keys = vec![Backspace; "127.0.0.1:4100".len()];
        keys.extend(typed("a b"));
        frame(&mut draw, &mut front, &idle, &keys);
        frame(&mut draw, &mut front, &idle, &[Enter]);
        assert_eq!(panel(&front).0, &JoinState::Failed("a b is not an address.".into()));
        assert!(front.outbox.is_empty() && front.private_play.is_none());
        frame(&mut draw, &mut front, &idle, &[Escape]);
        assert_eq!(panel(&front), (&JoinState::Entry, "a b"));

        // Escape and the close button leave the entry without leaving character select.
        frame(&mut draw, &mut front, &idle, &[Escape]);
        assert!(front.tcpip_join.is_none() && !front.exit && front.screen == Screen::Select);
        click(&mut draw, &mut front, &idle, join);
        assert_eq!(panel(&front), (&JoinState::Entry, "127.0.0.1:4100"), "the last sent address is offered again");
        click(&mut draw, &mut front, &idle, close);
        assert!(front.tcpip_join.is_none() && !front.exit && front.outbox.is_empty());

        // Enter joins again and the joined reply closes the panel for the game.
        click(&mut draw, &mut front, &idle, join);
        pending.clear();
        front.queue_key(&mut pending, Some(Enter), None, false);
        frame(&mut draw, &mut front, &idle, &pending);
        assert!(matches!(front.outbox.as_slice(), [Cmd::JoinTcpip { address, .. }] if address == "127.0.0.1:4100"));
        front.outbox.clear();
        front.reply(joined_fixture(GameTicket {
            address: std::net::Ipv4Addr::LOCALHOST,
            port: 4100,
            game_hash: 1,
            game_token: 2,
            game_name: "Second".into(),
            character: Some(("Second".into(), 1)),
        }));
        assert!(front.tcpip_join.is_none());
        assert_eq!(front.screen, Screen::InGame);
    }
}
