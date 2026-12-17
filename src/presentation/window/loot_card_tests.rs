//! Ground label integration across rule changes, using the installed font and padding.
mod embedded;

use super::ground_label_tint;
use crate::{
    ground_pick::{self, GroundAmount, GroundItemView, GroundKey, ItemDrawnBounds},
    loot::{Facts, Runtime, advanced::Script},
    presentation::{HoverQuality, ItemHover},
};
use d2_items::items::{ItemAction, ItemMode};
use d2r_ui::{
    assets::{Assets, GameReader},
    draw::{DrawList, Rect, Tex},
    ground_labels::{self, LabelLook},
    item_tooltip::Tint,
    text::{Fonts, HAlign, VAlign},
    ui::{Input, Ui, UiState},
};
use std::{collections::BTreeMap, time::Instant};

fn drop_view(
    id: u32,
    code: &str,
    name: &str,
    amount: GroundAmount,
    hover: ItemHover,
) -> GroundItemView {
    GroundItemView {
        key: GroundKey { id, spawn: 1 },
        arrival: id.into(),
        subtile: [0; 2],
        depth: 1.,
        code: Some(code.into()),
        label: Some(name.into()),
        art: None,
        hover,
        action: ItemAction::OnGround,
        mode: Some(ItemMode::OnGround),
        held_drop: false,
        refusal_replay: false,
        table: None,
        amount,
        size: None,
        quality: None,
        quality_row: None,
    }
}

#[test]
#[ignore = "requires installed 95032 GameFiles and default gold and runeword ground labels"]
fn installed_95032_loot_card_layout_and_hover() {
    d2r_assets::gamefiles::require();
    let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
    let look = LabelLook::from_assets(&assets);
    let mut fonts = Fonts::new(&assets).unwrap();
    let items = [
        drop_view(
            1,
            "gld",
            "Gold",
            GroundAmount::Gold(12500),
            ItemHover::default(),
        ),
        drop_view(
            2,
            "brs",
            "Stealth",
            GroundAmount::None,
            ItemHover {
                quality: Some(HoverQuality::Normal),
                runeword: Some(true),
                base_name: Some("Breast Plate".into()),
                ..Default::default()
            },
        ),
    ];
    let drawn = ItemDrawnBounds::from([
        (items[0].key, Rect::new(600., 600., 40., 40.)),
        (items[1].key, Rect::new(1200., 600., 40., 40.)),
    ]);
    let facts: BTreeMap<_, _> = items
        .iter()
        .map(|item| {
            (
                item.key,
                Facts {
                    code: item.code.clone().unwrap(),
                    name: item.label.clone().unwrap(),
                    gold: match item.amount {
                        GroundAmount::Gold(n) => Some(n),
                        _ => None,
                    },
                    runeword: item.hover.runeword,
                    base_name: item.hover.base_name.clone(),
                    ..Default::default()
                },
            )
        })
        .collect();
    let mut runtime = Runtime::default();
    runtime.settings.advanced_enabled = true;
    let mut original = Vec::new();
    for (case, script) in [
        ("plain", r#"{"rules":[{"when":{},"show":true}]}"#),
        ("tint", r#"{"rules":[{"when":{},"color":"green"}]}"#),
        (
            "replace",
            r#"{"rules":[
            {"when":{"code":"gld"},"name":"%gold"},
            {"when":{"code":"brs"},"name":"[%name]"}
        ]}"#,
        ),
    ] {
        runtime.settings.advanced = Script::parse(script.as_bytes()).unwrap();
        runtime.changed();
        runtime.update(&items, Some(&facts), Instant::now());
        let mut labels = ground_pick::labels_for_frame(&items, &drawn, &[], |h| {
            ground_label_tint(h, None)
        });
        labels.retain(|label| runtime.visible(label.key));
        for label in &mut labels {
            super::style_ground_loot(&runtime, label.key, &mut label.text, || &look.tip);
        }
        let picks = ground_pick::ground_candidates(&items, &drawn);
        let input = Input::default();
        let mut state = UiState::default();
        let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
        let frame = |cursor| {
            ground_pick::ground_frame(None, &picks, &labels, cursor, &[], true, |shown| {
                ground_labels::layout(&ui, &look, shown)
            })
        };
        let visible = frame(None);
        assert_eq!(visible.shown.len(), 2, "{case}");
        assert_eq!(visible.placed.len(), 2, "{case}");
        let style = look.tip.font.align(HAlign::Left, VAlign::Center);
        let [left, top, right, bottom] = look.padding.map(|v| ui.px(v));
        let line = ui.line_h(&style);
        // The formatter stores the base first. These expectations are in screen order.
        let rows: [&[&str]; 2] = if case == "replace" {
            [&["12500"], &["[Stealth]"]]
        } else {
            [&["12500 Gold"], &["Stealth", "Breast Plate"]]
        };
        let mut expected = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let key = item.key;
            let rect = visible.placed.iter().find(|p| p.key == key).unwrap().rect;
            let width = rows[i]
                .iter()
                .map(|s| ui.text_width(s, &style))
                .fold(0., f32::max);
            assert!(
                (rect.w - (width + left + right)).abs() < 0.01,
                "{case}: width {rect:?}"
            );
            assert!(
                (rect.h - (line * rows[i].len() as f32 + top + bottom)).abs() < 0.01,
                "{case}: height {rect:?}"
            );
            for (j, &text) in rows[i].iter().enumerate() {
                let y = rect.y + top + j as f32 * line;
                let w = ui.text_width(text, &style);
                expected.push((
                    text,
                    Rect::new(
                        rect.x + left + (rect.w - left - right - w) * 0.5,
                        y,
                        w + 1.,
                        line,
                    ),
                ));
                for (x, hit) in [
                    (rect.x - 1., None),
                    (rect.x + 1., Some(key)),
                    (rect.right() - 1., Some(key)),
                    (rect.right() + 1., None),
                ] {
                    let hover = frame(Some([x, y + line * 0.5]));
                    assert_eq!(
                        (hover.target, hover.selected),
                        (hit, hit),
                        "{case}: {text} edge {x}"
                    );
                }
            }
            match case {
                "plain" => original.push(rect),
                "tint" => assert_eq!(rect, original[i], "tint changed hover bounds"),
                _ => {
                    let old = original[i];
                    let stale = if i == 0 {
                        [old.x + 1., old.center()[1]]
                    } else {
                        [old.center()[0], old.y + 1.]
                    };
                    assert!(old.contains(stale) && !rect.contains(stale));
                    assert_eq!(frame(Some(stale)).target, None, "stale {case} hit area");
                }
            }
        }
        let shown: Vec<_> = visible.shown.iter().collect();
        ground_labels::paint(&mut ui, &look, &shown, &visible.placed, None, 0);
        for placed in &visible.placed {
            assert!(
                ui.list.quads.iter().any(|q| matches!(q.tex, Tex::White)
                    && q.dst == placed.rect.arr()
                    && q.tint == look.background),
                "{case}: painted background differs from hover rectangle for {:?}",
                placed.key
            );
        }
        let mut reference = DrawList::new();
        for (text, area) in expected {
            ui.fonts.draw(&mut reference, text, &style, area, ui.scale);
        }
        // Compare actual glyphs at their screen positions independently of depth order.
        let glyphs = |list: &DrawList| {
            let mut glyphs: Vec<_> = list
                .quads
                .iter()
                .filter(|q| matches!(q.tex, Tex::Glyphs))
                .map(|q| (q.dst.map(f32::to_bits), q.src.map(f32::to_bits)))
                .collect();
            glyphs.sort_unstable();
            glyphs
        };
        let actual = glyphs(&ui.list);
        assert!(!actual.is_empty());
        assert_eq!(
            actual,
            glyphs(&reference),
            "{case}: painted text or row placement"
        );
        if case == "tint" {
            let green = look.tip.color(Tint::Set);
            assert!(
                ui.list.quads.iter().any(|q| matches!(q.tex, Tex::Glyphs)
                    && q.tint == green
                    && original[0]
                        .contains([q.dst[0] + q.dst[2] * 0.5, q.dst[1] + q.dst[3] * 0.5])),
                "gold tint was not painted"
            );
        }
    }
}
