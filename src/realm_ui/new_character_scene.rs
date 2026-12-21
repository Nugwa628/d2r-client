//! CPU checks at the two character-select boundaries. A local save supplies both a row and its stage look.
//! The realm fixture supplies the appearance a new character gets in the list reply.

use super::*;
use d2_bnet::session::Character;
use d2r_render::world_host::frontend::specs::{LiveColored, stage_specs_lobby_colored};
use d2r_ui::frontend::stage3d;

fn desktop() -> (Overlay, Layouts) {
    d2r_assets::gamefiles::require();
    let mut overlay = Overlay::new(Box::new(GameReader::new().unwrap()), None).unwrap();
    overlay.assets.set_large_font(false);
    crate::ui::menu::configure_realm(&mut overlay);
    let layouts = Layouts::load(&overlay.assets).unwrap();
    (overlay, layouts)
}

fn draw_select(front: &mut Frontend, overlay: &mut Overlay, layouts: &Layouts) {
    assert_eq!((front.screen, front.busy), (Screen::Select, false));
    let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Input::default() };
    overlay.custom(&idle, 1920, 1080, |ui| front.draw(ui, layouts, &[]));
    assert!(front.outbox.is_empty());
}

#[test]
#[ignore = "requires installed character-select layouts and hero models (D2R_GAME_FILES)"]
fn installed_offline_starter_selects_a_local_row_and_hero() {
    let (mut overlay, layouts) = desktop();
    // Roster metadata only. Neither file is used as a game upload. A short creation
    // envelope with a matching size must not be mistaken for a full local header.
    let dir = std::env::temp_dir().join(format!("roster-scene-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    for (name, len) in [("Willow", 765u32), ("Aspen", 335)] {
        let mut bytes = vec![0; len as usize];
        bytes[..4].copy_from_slice(&0xaa55aa55u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&96u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&len.to_le_bytes());
        bytes[20..20 + name.len()].copy_from_slice(name.as_bytes());
        bytes[0x24] = 0x21;
        bytes[0x28] = 1;
        bytes[0x2b] = 1;
        bytes[0x88..0xa8].fill(0xff);
        bytes[0xa8] = 0x80;
        std::fs::write(dir.join(format!("{name}.d2s")), bytes).unwrap();
    }
    let saves = offline_roster::saves_in([dir.clone()]);
    let looks = worker::local_looks(&saves);
    std::fs::remove_file(dir.join("Willow.d2s")).unwrap();
    std::fs::remove_file(dir.join("Aspen.d2s")).unwrap();
    std::fs::remove_dir(dir).unwrap();
    assert_eq!(saves.len(), 1);
    let mut front = Frontend::tcpip(false, tcpip::DEFAULT_PORT);
    front.reply(Reply::Looks(looks));
    front.reply(Reply::Characters(saves.iter().map(|s| (s.row.clone(), s.max_difficulty())).collect()));
    draw_select(&mut front, &mut overlay, &layouts);
    assert_eq!((front.select.roster(), front.select.selected), (RosterTab::Offline, Some(0)));
    let row = &front.offline_rows[0];
    assert_eq!((row.name.as_str(), row.class, row.level, front.rows[0].1), ("Willow", 1, 1, 0));
    assert!(row.expansion && !row.dead);
    let live = [selected_input(&front, "Willow", 1, None)];
    let root = d2r_assets::gamefiles::require().mirror();
    let (stages, shots) = stage_specs_lobby_colored(root, true, false, false, Some(&live)).unwrap();
    let (_, scene, slot) = shots.iter().find(|s| s.0 == "select-willow").expect("local select shot");
    let stage = &stages[*scene];
    assert_eq!(stage.act, Some(1));
    let hero = &stage.heroes[slot.expect("local hero")].hero;
    assert!(hero.class.name.eq_ignore_ascii_case(stage3d::CLASSES[1]));
    assert!(!hero.clip.is_empty() && !hero.definition.models.is_empty());
}

#[test]
#[ignore = "requires installed 3.4 character layouts, fonts and strings (D2R_GAME_FILES)"]
fn installed_empty_online_roster_submits_expansion_warlock_to_realm() {
    use d2r_ui::frontend::tree;

    let (mut overlay, layouts) = desktop();
    let mut front = Frontend::default();
    front.reply(Reply::Characters(Vec::new()));
    draw_select(&mut front, &mut overlay, &layouts);
    assert_eq!(front.select.roster(), RosterTab::Online);
    let mut click = |front: &mut Frontend, node: &tree::Node, text: &str| {
        let idle = Input { cursor: [-1., -1.], dt: 1. / 60., ..Default::default() };
        let mut cursor = idle.cursor;
        overlay.custom(&idle, 1920, 1080, |ui| {
            cursor = tree::rect(ui, node, [0.; 2]).center();
        });
        let keys: Vec<_> = text.chars().map(TextKey::Char).collect();
        for down in [true, false] {
            let input = Input { cursor, down, pressed: down, released: !down, ..idle.clone() };
            overlay.custom(&input, 1920, 1080, |ui| {
                front.draw(ui, &layouts, if down { &keys } else { &[] });
            });
        }
    };
    click(&mut front, layouts.select.get("CreateCharacter").unwrap(), "");
    assert_eq!(front.screen, Screen::Create);
    click(&mut front, layouts.create.get("Warlock").unwrap(), "");
    assert_eq!(front.create.class, Some(7));
    click(&mut front, layouts.create.get("ToGame").unwrap(), "Ash");
    let expected = NewCharacter { name: "Ash".into(), class: 7, expansion: true, hardcore: false, ladder: false, rotw: false };
    assert!(matches!(front.outbox.as_slice(), [Cmd::CreateCharacter(c)] if c == &expected));
    assert!(front.busy && front.rows.is_empty());
}

// The same new PvPGN expansion ladder portrait format as the worker's Sorceress
// fixture. Byte 30 is 1 even before the first game. It is not a confirmed Act II.
fn new_entry(name: &str, class: u8) -> (Character, worker::Look) {
    let statstring = [
        &[0x84u8, 0x80][..], &[0xff; 11], &[class + 1], &[0xff; 11],
        &[1, 0xe1, 0x80, 0x80, 0x80, 1, 0xff, 0xff],
    ].concat();
    let summary = d2_bnet::statstring::parse_character(&statstring).unwrap();
    assert_eq!((summary.class, summary.level, summary.act), (class, 1, 1));
    let look = worker::Look {
        name: name.into(), class: summary.class, appearance: summary.appearance,
        colors: summary.colors, worn: Vec::new(), native_terror: None, confirmed_act: None,
    };
    (Character { name: name.into(), expiration: 0, statstring, summary: Some(summary) }, look)
}

// Adapt the desktop selection to the same CPU input as StageState::start_open.
fn selected_input(front: &Frontend, name: &str, class: u8, expected: Option<ConfirmedAct>) -> LiveColored {
    let (selected, act) = front.select_stage_input().expect("selected character");
    assert_eq!((selected, act), (name, expected));
    let look = front.stage_looks().iter().find(|l| l.name == selected).unwrap();
    assert_eq!(front.rows[front.select.selected.unwrap()].0.class, class);
    assert_eq!(look.class, class);
    (selected.into(), stage3d::CLASSES[usize::from(look.class)].into(),
        look.appearance, look.colors, Vec::new(), preview_act::stage_index(act))
}

#[test]
#[ignore = "requires installed character-select layouts and hero models (D2R_GAME_FILES)"]
fn installed_create_resolves_selected_starters_on_act_one() {
    let (mut overlay, layouts) = desktop();
    let menu = stage3d::select_stage(&layouts.menu).unwrap();
    let mut front = Frontend::default();
    let prior = CharacterRow { name: "Prior".into(), class: 4, level: 32, expansion: true, ..Default::default() };
    front.reply(Reply::Looks(vec![worker::Look {
        name: prior.name.clone(), class: prior.class, appearance: [0xff; 11],
        colors: [0xff; 11], worn: Vec::new(), native_terror: None, confirmed_act: ConfirmedAct::from_world_index(4),
    }]));
    front.reply(Reply::Characters(vec![(prior, 0)]));
    draw_select(&mut front, &mut overlay, &layouts);
    let mut live = vec![selected_input(&front, "Prior", 4, ConfirmedAct::from_world_index(4))];

    // Keep every previous row, so falling back to the first row cannot pass.
    for (name, class) in [("Willow", 1), ("Rowan", 0), ("Ash", 2), ("Oak", 3), ("Elm", 4), ("Pine", 5), ("Yew", 6)] {
        front.on_select(SelectEvent::Create);
        assert_eq!(front.screen, Screen::Create);
        let request = NewCharacter { name: name.to_ascii_lowercase(), class, hardcore: false, ladder: true, expansion: true, rotw: false };
        front.on_create(CreateEvent::Create(request.clone()));
        assert!(matches!(front.outbox.as_slice(), [Cmd::CreateCharacter(sent)] if sent == &request));
        front.outbox.clear();
        let (entry, look) = new_entry(name, class);
        let mut looks = front.looks.clone();
        looks.push(look);
        let mut rows = front.rows.clone();
        rows.push((worker::row(&entry), worker::max_difficulty(&entry)));
        front.reply(Reply::Looks(looks));
        front.reply(Reply::Characters(rows));
        draw_select(&mut front, &mut overlay, &layouts);
        live.push(selected_input(&front, name, class, None));
    }

    // Resolve the selected inputs in one installed CPU stage build. No scene device.
    let root = d2r_assets::gamefiles::require().mirror();
    let (stages, shots) = stage_specs_lobby_colored(root, true, false, false, Some(&live)).unwrap();
    assert_eq!((stages.len(), shots.len()), (2, live.len()));
    for (name, class, ..) in &live {
        let key = format!("select-{}", name.to_ascii_lowercase());
        let (_, scene, slot) = shots.iter().find(|s| s.0 == key).expect("named select shot");
        let stage = &stages[*scene];
        let act = if name == "Prior" { 5 } else { 1 };
        let camp = menu.act(act).unwrap();
        assert_eq!((stage.act, stage.camera.eye), (Some(act), camp.camera.position), "{name}");
        assert_eq!(stage.heroes.len(), if act == 5 { 1 } else { 7 });
        let actor = &stage.heroes[slot.expect("select actor")];
        assert_eq!((actor.at, actor.yaw_degrees), (camp.position, camp.yaw_degrees));
        assert!(actor.hero.class.name.eq_ignore_ascii_case(class), "{name}");
        assert!(actor.hero.state.eq_ignore_ascii_case(&menu.animation), "{name}");
        assert!(!actor.hero.clip.is_empty() && !actor.hero.definition.models.is_empty(), "{name}");
    }
}
