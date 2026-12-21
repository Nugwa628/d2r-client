//! Test-only boundary for a possible local Warlock creator. No commands, persistence or live entry point.
use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, Profile};
use d2_save::d2r::game_version;
use d2r_ui::{
    assets::{Assets, GameReader},
    frontend::{
        CLASS_DESCRIPTIONS, CLASS_KEYS, Layouts, TextKey,
        character_create::{CharacterCreate, CreateEvent, NewCharacter, validate_character_name},
        character_select::{CharacterSelect, RosterTab},
        class_name, stage3d, tree,
    },
    text::Fonts,
    ui::{Input, Ui, UiState},
};

const WARLOCK: u8 = 7;

// The local offer exists only after native startup. Session capabilities are
// unavailable at character select. A profile alone supplies no starter writer.
// The writer argument models a verified, build-specific writer in tests only.
fn admitted(select: &CharacterSelect, native: Option<Profile>, writer: Option<Profile>, busy: bool) -> bool {
    !busy
        && select.tcpip.is_some()
        && select.roster() == RosterTab::Offline
        && native.is_some_and(|p| p.validate().is_ok() && p.supports(CAP_WARLOCK) && writer == Some(p))
}

// NewCharacter only distinguishes Classic from Expansion. An expansion flag
// alone must never authorize a Warlock. Require the explicit local edition.
fn accepts_form(c: &NewCharacter, edition: u8) -> bool {
    c.class == WARLOCK
        && edition == game_version::WARLOCK
        && c.expansion
        && !c.ladder
        && !c.hardcore
        && validate_character_name(&c.name).is_ok()
}

#[test]
fn native_offline_requires_a_matching_warlock_writer_and_an_explicit_edition() {
    let p = Profile::new(93847, ALL_CAPABILITIES);
    let mut select = CharacterSelect::default();
    assert!(!admitted(&select, Some(p), Some(p), false));
    select.set_roster(RosterTab::Offline);
    assert!(!admitted(&select, Some(p), Some(p), false)); // connected Offline tab
    select.tcpip = Some(Default::default());
    assert!(!admitted(&select, None, Some(p), false));
    assert!(!admitted(&select, Some(p), None, false)); // no verified writer today
    assert!(!admitted(&select, Some(p), Some(p), true));
    assert!(!admitted(
        &select,
        Some(p),
        Some(Profile::new(95032, ALL_CAPABILITIES)),
        false
    ));
    for unsupported in [
        Profile::new(p.build, ALL_CAPABILITIES & !CAP_WARLOCK),
        Profile { save_version: 104, ..p },
        Profile { build: 0, ..p },
    ] {
        assert!(!admitted(&select, Some(unsupported), Some(unsupported), false));
    }
    assert!(admitted(&select, Some(p), Some(p), false));
    let form = NewCharacter {
        name: "Ash-Veil".into(),
        class: WARLOCK,
        hardcore: false,
        ladder: false,
        expansion: true,
        rotw: false,
    };
    assert!(accepts_form(&form, game_version::WARLOCK));
    assert!(!accepts_form(&form, game_version::EXPANSION));
    for invalid in [
        NewCharacter {
            class: 6,
            ..form.clone()
        },
        NewCharacter {
            expansion: false,
            ..form.clone()
        },
        NewCharacter {
            ladder: true,
            ..form.clone()
        },
        NewCharacter {
            hardcore: true,
            ..form.clone()
        },
        NewCharacter {
            name: String::new(),
            ..form
        },
    ] {
        assert!(!accepts_form(&invalid, game_version::WARLOCK));
    }
}

#[test]
#[ignore = "requires installed character creation layout, fonts and strings (D2R_GAME_FILES)"]
fn installed_warlock_labels_and_create_navigation_stop_at_the_form() {
    d2r_assets::gamefiles::require();
    let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
    let layouts = Layouts::load(&assets).unwrap();
    let panel = &layouts.create;
    let class = usize::from(WARLOCK);
    let node = panel.get(CLASS_KEYS[class]).unwrap();
    assert_eq!(node.kind, "HDCharacterSelectorWidget");
    assert_eq!(node.str("player/playerClass"), Some(stage3d::CLASSES[class]));
    let label = |key: &str| {
        let value = assets
            .strings
            .get(key)
            .unwrap_or_else(|| panic!("missing translation {key}"));
        assert!(!value.trim().is_empty());
        assert_eq!(assets.text(&format!("@{key}")), value.as_str());
    };
    assert_eq!(CLASS_KEYS[class], "Warlock");
    assert_eq!(CLASS_DESCRIPTIONS[class], "strWarlockDesc");
    label(CLASS_KEYS[class]);
    label(CLASS_DESCRIPTIONS[class]);
    assert_eq!(class_name(&assets, WARLOCK), assets.text("@Warlock"));
    for (widget, field, key) in [
        ("Title", "text", "@strSelectHeroClass"),
        ("NameLabel", "text", "@strCharacterName"),
        ("ToGame", "textString", "@UICreate"),
        ("ToMainMenu", "textString", "@UIBack"),
    ] {
        assert_eq!(panel.get(widget).unwrap().str(field), Some(key));
        label(&key[1..]);
    }
    let names = &panel.get("CharacterCreatePanel").unwrap().fields["gameVersionNames"];
    assert_eq!(
        names[usize::from(game_version::WARLOCK) - 1].as_str(),
        Some("@RotWLong")
    );
    label("RotWLong");
    assert_eq!(panel.get("InputText").unwrap().num("maxStringLength"), Some(15.));

    let mut fonts = Fonts::new(&assets).unwrap();
    let mut state = UiState::default();
    let mut form = CharacterCreate::default();
    form.class_labels = false;
    let mut frame = |form: &mut CharacterCreate, target: &str, down: bool, busy: bool, keys: &[TextKey]| {
        let mut input = Input {
            cursor: [-1., -1.],
            dt: 1. / 60.,
            ..Default::default()
        };
        if !target.is_empty() {
            let button = panel.get(target).unwrap();
            // Measuring a button must not clear the live press before release.
            let r = {
                let mut measure = UiState::default();
                let ui = Ui::new(&assets, &mut fonts, &input, &mut measure, 1920, 1080);
                tree::rect(&ui, button, [0.; 2])
            };
            assert!(r.w > 0. && r.h > 0.);
            input.cursor = [r.x + r.w * 0.5, r.y + r.h * 0.5];
            input.down = down;
            input.pressed = down;
            input.released = !down;
        }
        let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
        let event = form.draw(&mut ui, &layouts, busy, keys);
        let _ = ui.finish();
        event
    };
    for down in [true, false] {
        assert_eq!(frame(&mut form, "Warlock", down, false, &[]), None);
    }
    assert_eq!(form.class, Some(WARLOCK));
    assert_eq!(frame(&mut form, "", false, false, &[TextKey::Enter]), None);
    let keys: Vec<_> = "Ash-Veil".chars().map(TextKey::Char).collect();
    assert_eq!(frame(&mut form, "", false, false, &keys), None);
    assert_eq!(frame(&mut form, "", false, true, &[TextKey::Enter]), None);
    let Some(CreateEvent::Create(request)) = frame(&mut form, "", false, false, &[TextKey::Enter]) else {
        panic!("no create event")
    };
    assert_eq!(request.name, "Ash-Veil");
    assert!(accepts_form(&request, game_version::WARLOCK));
    assert!(!accepts_form(&request, game_version::EXPANSION));
    assert_eq!(
        frame(&mut form, "", false, false, &[TextKey::Escape]),
        Some(CreateEvent::Back)
    );
    let back: Vec<_> = [true, false]
        .into_iter()
        .filter_map(|down| frame(&mut form, "ToMainMenu", down, false, &[]))
        .collect();
    assert_eq!(back, [CreateEvent::Back]);
}

#[cfg(all(windows, feature = "world"))]
#[test]
#[ignore = "requires installed Warlock creation model and animation files (D2R_GAME_FILES)"]
fn installed_warlock_create_pose_and_grimoire_resolve_on_cpu() {
    use d2r_assets::source::ExtractedFolder;
    use d2r_render::frontend_hero::{Pose, resolve_heroes, spec_from_stage};

    let game = d2r_assets::gamefiles::require();
    let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
    let layout = Layouts::load(&assets).unwrap();
    let scene = stage3d::create_stage(&layout.create).unwrap();
    let selector = scene.heroes.iter().find(|h| h.class == WARLOCK).unwrap();
    let book = selector.right_hand.as_deref().unwrap();
    assert_eq!(book, "data/hd/items/armor/grimoires/fe_grimoire.json");
    let spec = spec_from_stage(selector, Pose::Create).unwrap();
    let mut source = ExtractedFolder::new(game.mirror()).unwrap();
    let heroes = resolve_heroes(&mut source, &[spec]).unwrap();
    let hero = &heroes[0];
    assert_eq!(hero.class_id, u32::from(WARLOCK));
    assert!(
        hero.class
            .name
            .eq_ignore_ascii_case(stage3d::CLASSES[usize::from(WARLOCK)])
    );
    assert_eq!(hero.entity, "data/hd/character/player/warlock.json");
    assert!(!hero.definition.models.is_empty() && !hero.clip.is_empty());
    assert!(hero.state.eq_ignore_ascii_case(scene.animation));
    let clips = hero.selected.as_ref().unwrap();
    assert!(!clips.intro.is_empty() && !clips.selected.is_empty() && !clips.outro.is_empty());
    assert!(
        hero.items
            .iter()
            .any(|i| i.slot == 5 && i.unit == book && !i.models.is_empty())
    );
}
