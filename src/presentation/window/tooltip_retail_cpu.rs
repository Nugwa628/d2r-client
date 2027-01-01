//! Exercise the numbered item cards with the window's CPU draw list, without a dump or adapter.
use super::*;

fn check_guard_colors(ui: &mut UiState, list: &draw::DrawList, paladin: bool) {
    use Tint::{Default as White, Magic as Blue, Red, Set as Green, Unique as Gold};
    let [card] = ui.quick.drawn.as_slice() else { panic!("expected just the Guard") };
    let look = item_tooltip::Look::from_assets(&ui.overlay.assets);
    let r = card.rect;
    let bg =
        list.quads.iter().rposition(|q| matches!(q.tex, draw::Tex::White) && q.dst == r.arr() && q.tint == look.background).expect("card background");
    let (mut h, mut top) = (0., 0.);
    ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
        h = u.line_h(&look.font);
        top = u.px(look.padding[1]);
    });
    // The Paladin lacks strength and carries only the Guard. The Barbarian is missing only the Visor.
    let colors: &[Tint] = if paladin {
        &[Green, Green, White, White, White, White, Red, White, Blue, Blue, White, Gold, Green, Red, Red, Red, Red, Red]
    } else {
        &[Green, Green, White, White, White, White, White, Blue, Blue, White, Gold, Green, Green, Green, Green, Red, Green]
    };
    assert_eq!(card.body.len(), colors.len());
    for (row, (text, &color)) in card.body.iter().zip(colors).enumerate() {
        let band = draw::Rect::new(r.x, r.y + top + h * row as f32, r.w, h);
        let actual: Vec<_> = list.quads[bg + 1..]
            .iter()
            .filter_map(|q| {
                let [x, y, w, h] = q.dst;
                (matches!(q.tex, draw::Tex::Glyphs)
                    && band.contains([x + w * 0.5, y + h * 0.5])
                    && !look.font.shadow.is_some_and(|(shadow, _)| shadow == q.tint))
                .then_some(q.tint)
            })
            .collect();
        let text = visible(text);
        let expected: Vec<_> = text
            .chars()
            .filter(|c| !c.is_whitespace())
            .enumerate()
            .map(|(i, _)| {
                // Only the percentage, including the percent sign, belongs to the enhanced span.
                look.color(if row == 3 && i >= "ChancetoBlock:".len() { Blue } else { color })
            })
            .collect();
        assert_eq!(actual, expected, "Guard row {row} {text:?}");
    }
}

#[test]
fn installed_sash_comparison_tracks_weapon_set_and_belt_slot_without_pointer_motion() {
    use d2r_ui::inventory::WeaponSet::{One, Two};

    let w = Witness::get();
    let rules = ItemRules::load(w.files);
    let worlds = worlds();
    let worn = publish(w, &worlds[0], &rules);
    let empty = publish(w, &worlds[1], &rules);
    let (mut app, publisher, actions) = open_inventory(worn.clone());
    let ui = app.ui.as_mut().unwrap();
    let cursor = point_rect(ui, Point::Bag(5)).unwrap().center();
    ui.cursor_moved(cursor.map(f64::from));
    ui.shift = true;

    // Keep Shift and the pointer fixed. Only confirmed equipment and set changes drive the cards.
    for (state, set, compare) in [
        (&worn, Some(One), true),
        (&worn, Some(Two), true),
        (&empty, Some(Two), false),
        (&worn, Some(Two), true),
        (&worn, None, false),
        (&worn, Some(One), true),
    ] {
        publisher.publish(Snapshot { weapon_set: set, ..state.clone() });
        app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
        let _ = frame(&mut app);
        let ui = app.ui.as_ref().unwrap();
        let cards = &ui.quick.drawn;
        let strings = &ui.overlay.assets.strings;
        assert_eq!(ui.panel.hovered_item(), Some(5));
        assert_eq!(cards.len(), if compare { 2 } else { 1 }, "set {set:?}");
        assert_eq!(visible(&cards[0].body[0]), "Sash");
        let mut hints = vec![hint_text(strings, EQUIP), hint_text(strings, DROP)];
        if compare {
            hints.push(hint_text(strings, SHIFT));
            assert_eq!(visible(&cards[1].body[0]), "Cracked Sash");
            assert_eq!(cards[1].hints, [hint_text(strings, CURRENT)]);
        }
        assert_eq!(cards[0].hints, hints);
    }

    // Neither the worn belt itself nor a potion in a belt cell is a candidate for another belt comparison.
    let other_slots = [(0, Point::Equipped(9), "Cracked Sash", &[UNEQUIP][..]), (3, Point::Belt(2), "Minor Healing Potion", &[UNEQUIP, DROP][..])];
    for (world, point, title, keys) in other_slots {
        publisher.publish(Snapshot { weapon_set: Some(Two), ..publish(w, &worlds[world], &rules) });
        let ui = app.ui.as_mut().unwrap();
        ui.accept_snapshot(app.shared.take_latest().unwrap());
        let cursor = point_rect(ui, point).unwrap().center();
        ui.cursor_moved(cursor.map(f64::from));
        let _ = frame(&mut app);
        let _ = frame(&mut app);
        let ui = app.ui.as_ref().unwrap();
        let [card] = ui.quick.drawn.as_slice() else { panic!("expected one card for {point:?}") };
        assert_eq!(visible(&card.body[0]), title);
        assert_eq!(card.hints, keys.iter().map(|key| hint_text(&ui.overlay.assets.strings, key)).collect::<Vec<_>>());
    }
    while let Some(action) = actions.try_recv() {
        assert!(matches!(action, Action::Wire(crate::wire::commands::WireCommand::TradeUiFacts(_))), "hover sent {action:?}");
    }
}

#[test]
fn installed_paladin_guard_colors_each_row_and_block_value() {
    paladin_guard_colors(true);
}

#[test]
fn installed_paladin_guard_hd_colors_each_row_and_block_value() {
    paladin_guard_colors(false);
}

fn paladin_guard_colors(large: bool) {
    let files = d2r_assets::gamefiles::require();
    let tables = Tables::load(&d2r_ui::assets::GameReader::new().unwrap());
    let snapshot = super::super::combined_panel_preview::make_scene(files, &tables);
    let (mut app, _publisher, _actions) = open_inventory_profile(snapshot, large);
    let ui = app.ui.as_mut().unwrap();
    let anchor = point_rect(ui, Point::Bag(40)).unwrap();
    ui.cursor_moved(anchor.center().map(f64::from));
    let out = frame(&mut app);
    let ui = app.ui.as_mut().unwrap();
    let [card] = ui.quick.drawn.as_slice() else { panic!("expected one shield card") };
    let mut body = vec!["Sigon's Guard", "Tower Shield", "Defense: 23", "Chance to Block: 74%", "Smite Damage: 1 to 5", "Durability: 55 of 60"];
    body.extend_from_slice(&SIGON_ROWS[4..]);
    assert_eq!(card.body.iter().map(|s| visible(s)).collect::<Vec<_>>(), body);
    assert_eq!(card.hints, [DROP, SHIFT].map(|key| hint_text(&ui.overlay.assets.strings, key)));
    check_guard_colors(ui, &out.list, true);
}

#[test]
fn installed_retail_bodies_hints_ring_sprite_and_cycle() {
    let w = Witness::get();
    let rules = ItemRules::load(w.files);
    let worlds = worlds();
    let (mut bodies, mut hints) = (0, 0);
    let (mut boundary_rows, mut boundary_hints) = (0, 0);
    for case in cases().into_iter().filter(|c| !c.rows.is_empty()) {
        let (mut app, _publisher, actions) = open_inventory(publish(w, &worlds[case.world], &rules));
        let ui = app.ui.as_mut().unwrap();
        let cursor = point_rect(ui, case.point).expect(case.name).center();
        ui.cursor_moved(cursor.map(f64::from));
        ui.shift = case.shift;
        let _ = frame(&mut app);
        let _ = frame(&mut app);
        for _ in 0..case.right_clicks {
            let ui = app.ui.as_mut().unwrap();
            let (was, cursor) = (ui.sorc.right_down, ui.cursor);
            MousePress::record(&mut ui.mouse_presses, MouseButton::Right, was, true, cursor, true);
            let _ = frame(&mut app);
            let _ = frame(&mut app);
        }
        let out = frame(&mut app);
        while let Some(action) = actions.try_recv() {
            assert!(matches!(action, Action::Wire(crate::wire::commands::WireCommand::TradeUiFacts(_))), "{} sent {action:?}", case.name);
        }
        let ui = app.ui.as_mut().unwrap();
        let cards = &ui.quick.drawn;
        assert_eq!(cards.len(), case.cards.len(), "{}", case.name);
        assert_eq!(cards.len(), case.compare_bodies.len() + 1, "{}", case.name);
        let primary: Vec<_> = std::iter::once(case.title).chain(case.rows.iter().copied()).collect();
        for (i, (card, keys)) in cards.iter().zip(case.cards).enumerate() {
            let rows = if i == 0 { primary.as_slice() } else { case.compare_bodies[i - 1] };
            assert_eq!(card.body.iter().map(|s| visible(s)).collect::<Vec<_>>(), rows, "{} card {i}", case.name);
            let expected: Vec<_> = keys
                .iter()
                .map(|&key| match key {
                    VIEWING => format!("Viewing {}/2", 1 + case.right_clicks),
                    _ => hint_text(&ui.overlay.assets.strings, key),
                })
                .collect();
            assert_eq!(card.hints.iter().map(|s| visible(s)).collect::<Vec<_>>(), expected, "{} card {i}", case.name);
            if matches!(case.point, Point::Bag(201 | 202)) {
                boundary_rows += rows.len();
                boundary_hints += keys.len();
            } else {
                bodies += rows.len();
                hints += keys.len();
            }
        }
        if let Point::Bag(24) = case.point {
            assert_eq!(ui.panel.hovered_item(), Some(24));
            let ring = ui.overlay.assets.sheet("items/misc/ring/ring5").expect("ring5");
            assert!(out.list.quads.iter().any(|q| {
                let [x, y, w, h] = q.dst;
                matches!(&q.tex, draw::Tex::Sheet(s) if Arc::ptr_eq(s, &ring)) && draw::Rect::new(x, y, w, h).contains(cursor)
            }));
        }
        if matches!(case.point, Point::Stash(40) | Point::Bag(40)) {
            check_guard_colors(ui, &out.list, false);
        }
    }
    assert_eq!((bodies, hints), (156, 35), "numbered cases 07 through 16");
    assert_eq!((boundary_rows, boundary_hints), (20, 4), "level requirement cases 18 and 19");
}

#[test]
fn installed_second_weapon_set_keeps_ring_comparisons_and_hides_primary_hands() {
    let w = Witness::get();
    let rules = ItemRules::load(w.files);
    let mut snapshot = publish(w, &worlds()[2], &rules);
    snapshot.weapon_set = Some(WeaponSet::Two);
    let (mut app, _publisher, _actions) = open_inventory(snapshot);
    for (id, shift, count) in [(24, false, 1), (24, true, 3), (25, true, 1)] {
        let ui = app.ui.as_mut().unwrap();
        let cursor = point_rect(ui, Point::Bag(id)).unwrap().center();
        ui.cursor_moved(cursor.map(f64::from));
        ui.shift = shift;
        let _ = frame(&mut app);
        let _ = frame(&mut app);
        let ui = app.ui.as_ref().unwrap();
        let cards = &ui.quick.drawn;
        assert_eq!(ui.panel.hovered_item(), Some(id));
        assert_eq!(cards.len(), count, "item {id}, shift {shift}");
        let strings = &ui.overlay.assets.strings;
        assert_eq!(cards[0].hints.contains(&hint_text(strings, SHIFT)), id == 24);
        for card in &cards[1..] {
            assert_eq!(card.body.iter().map(|s| visible(s)).collect::<Vec<_>>(), SOJ_ROWS);
            assert_eq!(card.hints, [hint_text(strings, CURRENT)]);
        }
    }
}

// Exercise the actual hover routing with the cursor stationary across preference changes.
// The retail reference gallery intentionally leaves the extra row disabled.
fn check_panel_level(app: &mut App, cursor: [f32; 2], title: &str, index: usize, level: &str) {
    use d2r_ui::options::store::gameplay::ids::SHOW_ITEM_LEVEL;
    let ui = app.ui.as_mut().unwrap();
    let store = ui.overlay.options.store.clone();
    ui.cursor_moved(cursor.map(f64::from));
    let _ = frame(app);
    let mut baseline = None;
    let initial = store.read().unwrap().get_bool(SHOW_ITEM_LEVEL);
    let global = d2r_ui::options::store::global().is_some_and(|s| Arc::ptr_eq(s, &store));
    assert_eq!(initial, global, "global trade defaults on, retail fixtures start disabled");
    for (step, enabled) in [initial, !initial, initial].into_iter().enumerate() {
        // First frame observes the original value without writing the preference.
        if step != 0 {
            let mut settings = store.write().unwrap();
            if global && step == 2 {
                assert!(settings.set_default(SHOW_ITEM_LEVEL));
            } else {
                assert!(settings.set(SHOW_ITEM_LEVEL, enabled.into()));
            }
        }
        assert_eq!(item_level_enabled(&store), enabled);
        if global {
            assert_eq!(d2r_ui::options::show_item_level(), enabled);
        }
        let _ = frame(app);
        let [card] = app.ui.as_ref().unwrap().quick.drawn.as_slice() else { panic!("expected one {title} card") };
        let mut rows: Vec<_> = card.body.iter().map(|s| visible(s)).collect();
        assert_eq!(rows[0], title);
        if enabled {
            assert_eq!(rows.remove(index), level, "{title}");
        }
        assert!(!rows.iter().chain(&card.hints).any(|s| s.starts_with("Item Level:")), "{title}");
        let current = (rows, card.hints.clone());
        if let Some(expected) = &baseline {
            assert_eq!(&current, expected, "{title}");
        } else {
            baseline = Some(current);
        }
    }
}

#[test]
#[ignore = "installs process-wide options once, run in a fresh binary test process"]
fn installed_item_level_trade_grids() {
    use d2r_ui::options::store::{self, Store, gameplay::ids::{LARGE_FONT, SHOW_ITEM_LEVEL}};
    use crate::wire::{WireView, player_trade::TradeView, trade_items};
    assert!(trade_tooltip_on());
    let w = Witness::get();
    let world = World {
        items: vec![
            (Spec { level: 47, ..leather(81) }, At::TradeLocal(2, 0)),
            (Spec { level: 63, ..leather(82) }, At::TradePartner(2, 0)),
        ],
        strength: 120,
        stash: false,
    };
    let (mut items, wire) = receipts(w, &world);
    let grids = trade_items::build(&mut items);
    assert_eq!(grids.ours.len(), 1);
    assert_eq!(grids.theirs.len(), 1);
    assert_eq!((grids.ours[0].hover.item_level, grids.theirs[0].hover.item_level), (Some(47), Some(63)));
    let mut scene = snapshot(&world, &ItemRules::load(w.files), &mut items, &wire);
    scene.wire = Some(Arc::new(WireView {
        trade: Some(TradeView { window_state: 5, partner_name: Some("Partner".into()), ..Default::default() }),
        trade_items: Some(Arc::new(grids)),
        ..Default::default()
    }));
    let mut defaults = Store::memory();
    defaults.set(LARGE_FONT, true.into());
    assert!(defaults.get_bool(SHOW_ITEM_LEVEL));
    let shared = Arc::new(std::sync::RwLock::new(defaults));
    assert!(store::install(shared.clone()), "requires an isolated options store");
    let (publisher, presenter, _actions) = crate::presentation::channel();
    let mut app = App::new(presenter.shared, presenter.actions, Config { size: SIZE, ..Default::default() });
    app.present_trace = None;
    app.create_ui(App::settings(), None).unwrap();
    publisher.publish(scene);
    app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
    let _ = frame(&mut app);
    let ui = app.ui.as_mut().unwrap();
    assert!(Arc::ptr_eq(&shared, &ui.overlay.options.store));
    assert!(d2r_ui::options::show_item_level());
    let view = ui.snapshot.wire.clone().unwrap();
    let trade = &ui.trade;
    let mut centres = Vec::new();
    let _ = ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
        centres = trade.item_centres(u, view.trade.as_ref(), view.trade_items.as_deref());
    });
    for (id, ours, level) in [(81, true, "Item Level: 47"), (82, false, "Item Level: 63")] {
        let cursor = centres.iter().find(|c| (c.0, c.1) == (id, ours)).unwrap().2;
        check_panel_level(&mut app, cursor, "Leather Armor", 1, level);
        assert_eq!(app.ui.as_ref().unwrap().trade.hovered_item(), Some(id));
        assert!(d2r_ui::options::show_item_level(), "restore the default after each offer");
    }
}

#[test]
fn installed_item_level_hireling_socketed_weapon() {
    let w = Witness::get();
    let mut scene = publish(w, &World { items: Vec::new(), strength: 120, stash: false }, &ItemRules::load(w.files));
    let mut merc = w.socketed_hireling();
    let weapon = merc.equipment.iter().find(|i| i.id == 99).unwrap();
    assert_eq!(weapon.hover.item_level, Some(99));
    // Both viewers differ from the parent item and from each other.
    merc.level = Some(72);
    scene.hud.attributes.insert(12, 88);
    scene.hireling = Some(Arc::new(merc));
    let (mut app, _publisher, _actions) = open_inventory(scene);
    app.ui.as_mut().unwrap().toggle_hireling();
    let _ = frame(&mut app);
    let ui = app.ui.as_mut().unwrap();
    let hireling = &ui.hireling;
    let mut cursor = None;
    let _ = ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
        cursor = hireling.slot_centres(u).into_iter().find(|c| c.0 == RIGHT_ARM).map(|c| c.1);
    });
    check_panel_level(&mut app, cursor.unwrap(), "Insight", 3, "Item Level: 99");
    assert_eq!(app.ui.as_ref().unwrap().hireling.hovered_item(), Some(99));
}

#[test]
fn installed_item_level_cube() {
    use d2r_ui::horadric_cube_panel::{CubeLayout, SERVER_GRID};
    let w = Witness::get();
    let world = World {
        items: vec![(Spec { level: 51, ..leather(83) }, At::Cube(0, 0))],
        strength: 120,
        stash: false,
    };
    let (mut items, wire) = receipts(w, &world);
    let mut cube = crate::cube_view::build(&mut items, SERVER_GRID);
    cube.opened = 1;
    assert_eq!(cube.items.len(), 1);
    let size = cube.items[0].size;
    let mut scene = snapshot(&world, &ItemRules::load(w.files), &mut items, &wire);
    scene.cube = Some(Arc::new(cube));
    let (mut app, _publisher, _actions) = open_inventory(scene);
    let layout = CubeLayout::load(&app.ui.as_ref().unwrap().overlay.assets).unwrap();
    let cursor = layout.transform(EXTENT).rect(layout.grid.footprint(0, 0, size)).center();
    check_panel_level(&mut app, cursor, "Leather Armor", 1, "Item Level: 51");
    assert_eq!(app.ui.as_ref().unwrap().cube.hovered_item(), Some(83));
}

#[test]
fn installed_item_level_stash_equipped_and_belt() {
    let w = Witness::get();
    let rules = ItemRules::load(w.files);
    let scenes = worlds();
    for (scene, point, title, index, level) in [
        (6, Point::Stash(40), "Sigon's Guard", 2, "Item Level: 30"),
        (0, Point::Equipped(9), "Cracked Sash", 1, "Item Level: 30"),
        (3, Point::Belt(2), "Minor Healing Potion", 1, "Item Level: Unknown"),
    ] {
        let (mut app, _publisher, _actions) = open_inventory(publish(w, &scenes[scene], &rules));
        let cursor = point_rect(app.ui.as_mut().unwrap(), point).unwrap().center();
        check_panel_level(&mut app, cursor, title, index, level);
    }
}

#[test]
fn weapon_card_level_follows_hireling_equipment_membership() {
    let w = Witness::get();
    let rules = ItemRules::load(w.files);
    let scene = |items| publish(w, &World { items, strength: 200, stash: false }, &rules);
    let sword = |id, stats: &'static [(u16, i64)]| Spec { durability: (50, 50), stats, ..spec(id, b"7gd ") };
    let equipped = |spec| {
        let view = scene(vec![(spec, At::Equip(RIGHT_ARM))]);
        view.inventory.unwrap().items[0].clone()
    };
    let scaled = equipped(sword(41, &[(218, 20)]));
    let plain = equipped(sword(42, &[]));
    let mut snapshot = scene(vec![]);
    snapshot.hud.attributes.insert(u16::from(model::stat::LEVEL), 80);
    snapshot.hireling = Some(Arc::new(crate::presentation::HirelingView {
        unit: 100,
        monster_class: Some(561),
        life_percent: Some(100),
        level: Some(41),
        equipment: vec![scaled],
        ..Default::default()
    }));
    let (mut app, publisher, _actions) = open_inventory(snapshot.clone());
    app.ui.as_mut().unwrap().toggle_hireling();
    let _ = frame(&mut app);
    let ui = app.ui.as_mut().unwrap();
    let hireling = &ui.hireling;
    let mut cursor = None;
    let _ = ui.overlay.custom(&d2r_ui::ui::Input::default(), WIDTH, HEIGHT, |u| {
        cursor = hireling.slot_centres(u).into_iter().find(|c| c.0 == RIGHT_ARM).map(|c| c.1);
    });
    ui.cursor_moved(cursor.unwrap().map(f64::from));

    let check = |app: &mut App, expected: &[&str]| {
        let _ = frame(app);
        let _ = frame(app);
        let [card] = app.ui.as_ref().unwrap().quick.drawn.as_slice() else { panic!("expected one sword card") };
        let mut damage: Vec<_> = card.body.iter().map(|s| visible(s))
            .filter(|s| s.starts_with("One-Hand Damage:") || s.starts_with("Two-Hand Damage:")).collect();
        damage.sort_unstable();
        assert_eq!(damage, expected, "{:?}", card.body);
    };
    // Keep the pointer over the same slot while the published level changes.
    for (level, expected) in [
        (Some(41), &["One-Hand Damage: 25 to 167", "Two-Hand Damage: 58 to 217"][..]),
        (Some(60), &["One-Hand Damage: 25 to 215", "Two-Hand Damage: 58 to 265"][..]),
        (None, &[][..]),
    ] {
        Arc::make_mut(snapshot.hireling.as_mut().unwrap()).level = level;
        publisher.publish(snapshot.clone());
        app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
        check(&mut app, expected);
        assert_eq!(app.ui.as_ref().unwrap().hireling.hovered_item(), Some(41));
    }

    // Move the same id to the bag. The replacement needs no level.
    let mut bag = scene(vec![(sword(41, &[(218, 20)]), At::Bag(2, 0))]);
    bag.hud.attributes.insert(u16::from(model::stat::LEVEL), 80);
    bag.hireling = snapshot.hireling;
    Arc::make_mut(bag.hireling.as_mut().unwrap()).equipment = vec![plain];
    publisher.publish(bag);
    app.ui.as_mut().unwrap().accept_snapshot(app.shared.take_latest().unwrap());
    check(&mut app, &["One-Hand Damage: 25 to 65", "Two-Hand Damage: 58 to 115"]);
    let ui = app.ui.as_mut().unwrap();
    assert_eq!(ui.hireling.hovered_item(), Some(42));
    let cursor = point_rect(ui, Point::Bag(41)).unwrap().center();
    ui.cursor_moved(cursor.map(f64::from));
    check(&mut app, &["One-Hand Damage: 25 to 265", "Two-Hand Damage: 58 to 315"]);
    assert_eq!(app.ui.as_ref().unwrap().panel.hovered_item(), Some(41));
}
