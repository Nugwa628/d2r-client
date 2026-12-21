//! Installed UI boundary between a realm creation request and a native TCP/IP roster.
//! No server, save generation, or character files are involved.

use d2r_ui::{
    assets::{Assets, GameReader},
    frontend::{
        CharacterRow, Layouts, TextKey,
        character_create::{CharacterCreate, CreateEvent, NewCharacter},
        character_select::{CharacterSelect, RosterTab, SelectEvent},
        tree::{self, Node},
    },
    text::Fonts,
    ui::{Input, Ui, UiState},
};

fn click<E>(
    assets: &Assets,
    fonts: &mut Fonts,
    state: &mut UiState,
    node: &Node,
    mut draw: impl FnMut(&mut Ui<'_>) -> Option<E>,
) -> Option<E> {
    let cursor = {
        let input = Input::default();
        let ui = Ui::new(assets, fonts, &input, state, 1920, 1080);
        let rect = tree::rect(&ui, node, [0.; 2]);
        assert!(rect.w > 0. && rect.h > 0., "{}", node.name);
        [rect.x + rect.w / 2., rect.y + rect.h / 2.]
    };
    let mut event = None;
    for down in [true, false] {
        let input = Input {
            cursor,
            down,
            pressed: down,
            released: !down,
            dt: 1. / 60.,
            ..Default::default()
        };
        let mut ui = Ui::new(assets, fonts, &input, state, 1920, 1080);
        if let Some(next) = draw(&mut ui) {
            assert!(
                event.replace(next).is_none(),
                "duplicate event for {}",
                node.name
            );
        }
        let _ = ui.finish();
    }
    event
}

#[test]
#[ignore = "requires installed Warlock front-end assets (D2R_GAME_FILES)"]
fn installed_warlock_selection_and_creation_routes() {
    d2r_assets::gamefiles::require();
    let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
    let mut fonts = Fonts::new(&assets).unwrap();
    let layouts = Layouts::load(&assets).unwrap();
    let new = layouts.select.get("CreateCharacter").unwrap();
    let play = layouts.menu.get("QuickPlayButton").unwrap();
    let join = layouts.menu.get("SecondaryContextButton").unwrap();

    // A native Warlock enters this screen as an existing, validated save row.
    let mut select = CharacterSelect::default();
    select.tcpip = Some(Default::default());
    select.set_roster(RosterTab::Offline);
    let mut state = UiState::default();
    let mut choose = |node: &Node, rows: &[CharacterRow]| {
        click(&assets, &mut fonts, &mut state, node, |ui| {
            select.draw(ui, &layouts, rows, false, &[])
        })
    };
    for button in [new, play, join] {
        assert_eq!(choose(button, &[]), None, "{}", button.name);
    }
    let rows = [
        CharacterRow {
            name: "First".into(),
            class: 1,
            level: 1,
            expansion: true,
            ..Default::default()
        },
        CharacterRow {
            class: 7,
            name: "R\u{e9}my".into(),
            level: 1,
            expansion: true,
            ..Default::default()
        },
    ];
    assert_eq!(choose(new, &rows), None);
    let mut second = layouts.select.get("CharacterTemplate").unwrap().clone();
    second.at[1] += second.size[1];
    assert_eq!(choose(&second, &rows), Some(SelectEvent::Select(1)));
    assert_eq!(choose(play, &rows), Some(SelectEvent::Play(1)));
    assert_eq!(choose(join, &rows), Some(SelectEvent::Join(1)));

    // Positive control for the same Create button. Only Online emits the realm request.
    let mut online = CharacterSelect::default();
    let mut state = UiState::default();
    let open = click(&assets, &mut fonts, &mut state, new, |ui| {
        online.draw(ui, &layouts, &[], false, &[])
    });
    assert_eq!(open, Some(SelectEvent::Create));

    let mut create = CharacterCreate::default();
    create.class_labels = false;
    let warlock = layouts.create.get("Warlock").unwrap();
    assert_eq!(warlock.str("player/playerClass"), Some("Warlock"));
    for busy in [true, false] {
        let event = click(&assets, &mut fonts, &mut state, warlock, |ui| {
            create.draw(ui, &layouts, busy, &[])
        });
        assert_eq!(event, None);
        assert_eq!(create.class, (!busy).then_some(7));
    }
    let submit = layouts.create.get("ToGame").unwrap();
    let blank = click(&assets, &mut fonts, &mut state, submit, |ui| {
        create.draw(ui, &layouts, false, &[])
    });
    assert_eq!(blank, None);
    let keys: Vec<_> = "1Ash-Veil".chars().map(TextKey::Char).collect();
    let input = Input::default();
    let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
    assert_eq!(create.draw(&mut ui, &layouts, false, &keys), None);
    let _ = ui.finish();
    let request = click(&assets, &mut fonts, &mut state, submit, |ui| {
        create.draw(ui, &layouts, false, &[])
    });
    assert_eq!(
        request,
        Some(CreateEvent::Create(NewCharacter {
            name: "Ash-Veil".into(),
            class: 7,
            hardcore: false,
            ladder: false,
            expansion: true,
            rotw: false,
        }))
    );
}
