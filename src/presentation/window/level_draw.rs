//! Installed CPU tooltip frame using synthetic items and the default Gameplay preference.
use super::{Tables, build_item_tooltip_lines, compare_equipped_targets};
use crate::presentation::{HoverQuality, InventoryView, ItemHover, ItemView, NameStatus};
use d2r_ui::assets::{Assets, GameReader};
use d2r_ui::draw::{self, Rect, Tex};
use d2r_ui::inventory::{Location, body_loc};
use d2r_ui::item_tooltip::{self, Card, Look};
use d2r_ui::text::Fonts;
use d2r_ui::ui::{Input, Ui, UiState};

const W: u32 = 1920;
const H: u32 = 1080;

#[test]
#[ignore = "requires installed GameFiles and CPU rasterization"]
fn installed_item_level_tooltips() {
    d2r_assets::gamefiles::require();
    assert!(d2r_ui::options::show_item_level(), "item level should default on");
    let reader = GameReader::new().unwrap();
    let tables = Tables::load(&reader);
    let assets = Assets::load(Box::new(reader)).unwrap();
    let bag = Location::Bag { column: 0, row: 0 };
    let cap = |id, location| ItemView {
        id,
        label: assets.strings["cap"].clone(),
        size: [2, 2],
        location,
        art: None,
        classic_art: None,
        usable: false,
        hover: ItemHover {
            base_code: Some("cap".into()),
            name: NameStatus::Final,
            quality: Some(HoverQuality::Normal),
            identified: Some(true),
            item_level: Some(83),
            ..Default::default()
        },
    };
    let mut unidentified = cap(1, bag);
    unidentified.hover.name = NameStatus::Unidentified;
    unidentified.hover.quality = Some(HoverQuality::Rare);
    unidentified.hover.identified = Some(false);
    let compact = ItemView {
        id: 2,
        label: assets.strings["hp1"].clone(),
        size: [1, 1],
        location: Location::Bag { column: 2, row: 0 },
        art: None,
        classic_art: None,
        usable: true,
        hover: ItemHover { name: NameStatus::Final, base_code: Some("hp1".into()), ..Default::default() },
    };
    let inv = InventoryView {
        size: [10, 4],
        items: vec![unidentified, compact, cap(3, Location::Equipment(body_loc::HEAD))],
    };
    let card = |item: &ItemView, gamble: bool, context: &str, expected: &str| {
        let lines = build_item_tooltip_lines(
            item, gamble, d2r_ui::options::show_item_level(), Some(&inv), &tables, None, Some(30), None, None, None,
            &assets.strings, &|key| tables.item_modifier(key),
        );
        let levels: Vec<_> = item_tooltip::rows(&lines).into_iter()
            .map(|(text, _)| text).filter(|text| text.starts_with("Item Level:")).collect();
        assert_eq!(levels, [expected], "{context}");
        Card::new(lines.into_iter().map(|line| item_tooltip::Line::new(line.text.into_owned(), line.tint)).collect(), vec![])
    };
    let known = "Item Level: 83";
    let primary = card(&inv.items[0], false, "unidentified", known);
    assert!(primary.body.iter().any(|line| line.text.contains("Unidentified")));
    card(&inv.items[1], false, "compact", "Item Level: Unknown");
    // Trade and regular vendor offers both reach the presenter as unowned, non-gamble items.
    let offer = cap(4, bag);
    let mut store = card(&offer, false, "trade/vendor", known);
    use d2r_ui::vendor_panel::{BUY_APPENDER, COST_LINE};
    super::vendor_card_order(&mut store.body, &mut store.hints, None, vec![
        (COST_LINE, "Cost".into()), (BUY_APPENDER, "Buy".into()),
    ]);
    assert_eq!(store.body[0].text, "Cost");
    assert_eq!(store.body[2].text, known);
    card(&offer, true, "gamble", known);
    // Gamble uses a name-only description. Toggle the live preference on the same
    // offer without exposing hidden properties or replacing an unknown level.
    use d2r_ui::options::store::{Store, gameplay::ids::SHOW_ITEM_LEVEL};
    let settings = std::sync::Arc::new(std::sync::RwLock::new(Store::memory()));
    for (item, expected) in [(&inv.items[0], known), (&inv.items[1], "Item Level: Unknown")] {
        let original = item.hover.item_level;
        for enabled in [true, false, true] {
            if super::item_level_enabled(&settings) != enabled {
                assert!(settings.write().unwrap().set(SHOW_ITEM_LEVEL, enabled.into()));
            }
            let mut lines = build_item_tooltip_lines(
                item, true, super::item_level_enabled(&settings), Some(&inv), &tables, None, Some(30), None, None, None,
                &assets.strings, &|key| tables.item_modifier(key),
            );
            let mut hints = Vec::new();
            super::vendor_card_order(&mut lines, &mut hints, None, vec![
                (COST_LINE, "Cost".into()), (BUY_APPENDER, "Buy".into()),
            ]);
            let body: Vec<_> = lines.iter().map(|line| line.text.as_ref()).collect();
            let mut wanted = vec!["Cost", item.label.as_str()];
            if enabled {
                wanted.push(expected);
            }
            let unid = tables.item_modifier("ItemStats1b").unwrap_or_else(|| "ItemStats1b".into());
            wanted.push(unid.as_str());
            assert_eq!(body, wanted);
            assert_eq!(hints.len(), 1);
            assert_eq!(hints[0].text, "Buy");
            assert_eq!(item.hover.item_level, original);
        }
    }
    let targets = compare_equipped_targets(&offer, false, Some(&inv), &tables);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].id, 3);
    let compare = card(targets[0], false, "equipped comparison", known);

    let mut fonts = Fonts::new(&assets).unwrap();
    let mut state = UiState::default();
    let input = Input::default();
    let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, W, H);
    let look = Look::from_assets(&assets);
    let anchor = Rect::new(940., 620., 40., 40.);
    let rect = item_tooltip::draw_card(&mut ui, &look, anchor, &primary).unwrap();
    let drawn = item_tooltip::draw_compare(&mut ui, &look, rect, &[compare], 0, &|_, _| vec![]);
    assert_eq!(drawn.rects.len(), 1);
    let (list, _, _) = ui.finish();
    for bounds in [rect, drawn.rects[0]] {
        assert!(list.quads.iter().any(|q| {
            let [x, y, w, h] = q.dst;
            matches!(q.tex, Tex::Glyphs) && bounds.contains([x + w * 0.5, y + h * 0.5])
        }), "missing tooltip text in {bounds:?}");
    }
    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/_hook_level_draw_stmt.rs"));
    let mut pixels = vec![0; (W * H * 4) as usize];
    draw::raster(&list, &fonts.atlas, &mut pixels, W, H);
    assert!(pixels.chunks_exact(4).any(|p| p[0] > 0 || p[1] > 0 || p[2] > 0));
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/_hook_level_draw_tests.rs"));
