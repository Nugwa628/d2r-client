//! Native Play and Host share a creator preference. Only the server activates zones.
use super::{Frontend, Layouts, Ui};
use d2r_ui::draw::Rect;
use d2r_ui::frontend::tree;
use d2r_ui::text::{HAlign, VAlign};
use d2r_ui::ui::id;

impl Frontend {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn terror_difficulties(&self, _name: &str) -> Option<[bool; 3]> {
        None
    }

    pub(super) fn creator_terror_zones(&self, _name: &str, _difficulty: u8) -> bool {
        false
    }
}

// Clears d2r-ui play_difficulty's 12px gap + 124px region panel + 12px separation.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const REGION_PANEL_CLEARANCE: f32 = 148.;

#[allow(dead_code)]
pub(super) fn draw(ui: &mut Ui<'_>, l: &Layouts, eligible: [bool; 3], preference: &mut bool, below_region_panel: bool) {
    let Some(toggle) = l.create_game.get("DesecratedZonesCheckbox") else {
        return;
    };
    let Some(frame) = l.play_difficulty.get("Frame") else {
        return;
    };
    let Some(prompt) = l.play_difficulty.get("Prompt") else {
        return;
    };
    let Some(sheet) = toggle.str("filename") else { return };
    let [w, h] = ui.sheet_px(sheet);
    if w <= 0. || h <= 0. {
        return;
    }
    let mut label = ui.assets.text("@TerrorZonesEnabled");
    let names: Vec<_> = l
        .play_difficulty
        .nodes
        .iter()
        .filter_map(|node| {
            let i = node
                .str("onClickMessage")?
                .strip_prefix("CharacterSelect:LoadCharacter:")?
                .parse::<usize>()
                .ok()?;
            eligible
                .get(i)
                .copied()?
                .then(|| ui.assets.text(node.str("textString").unwrap_or_default()))
        })
        .collect();
    if !names.is_empty() {
        label.push_str(&format!(" ({})", names.join(", ")));
    }
    let enabled = eligible.contains(&true);
    let mut style = prompt.style("style").align(HAlign::Left, VAlign::Center);
    style.size = style.size.min(46.);
    style.wrap = false;
    if !enabled {
        style.color[3] *= 0.55;
    }
    let gap = ui.px(16.);
    let max_width = (ui.w - w - 5. * gap).max(1.);
    let width = ui.text_width(&label, &style);
    if width > max_width {
        style.size *= max_width / width;
    }
    let width = ui.text_width(&label, &style).ceil() + ui.px(2.);
    let height = h.max(ui.px(style.size * 1.6));
    let frame = tree::rect(ui, frame, [0.; 2]);
    let x = (ui.w - w - gap - width) / 2.;
    let region_clearance = if below_region_panel { ui.px(REGION_PANEL_CLEARANCE) } else { 0. };
    let y = (frame.y + frame.h + region_clearance + gap).min(ui.h - height - gap);
    ui.fill(
        Rect::new(x - gap, y - gap, w + width + 3. * gap, height + 2. * gap),
        [0., 0., 0., 0.8],
    );
    let origin = tree::origin(ui, toggle, [0.; 2]);
    let offset = [
        (x - origin[0]) / ui.scale,
        (y + (height - h) / 2. - origin[1]) / ui.scale,
    ];
    let clicked = tree::toggle(ui, "tcpip/terror", toggle, offset, enabled && *preference, enabled);
    let text = Rect::new(x + w + gap, y, width, height);
    ui.text(&label, &style, text);
    if ui.interact(id(&["tcpip/terror/label"]), text, enabled).clicked || clicked {
        *preference = !*preference;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::realm_ui::{CharacterRow, Cmd, PrivatePlay, Reply, SelectEvent, tcpip, worker::Look};

    fn creator(public: bool, max: u8, eligible: [bool; 3]) -> Frontend {
        let mut f = Frontend::tcpip(public, tcpip::DEFAULT_PORT);
        f.reply(Reply::Looks(vec![Look {
            name: "Scout".into(),
            class: 1,
            appearance: [0xff; 11],
            colors: [0xff; 11],
            worn: Vec::new(),
            native_terror: Some(eligible),
            confirmed_act: None,
        }]));
        let row = CharacterRow {
            name: "Scout".into(),
            class: 1,
            expansion: true,
            level: 80,
            ..Default::default()
        };
        f.reply(Reply::Characters(vec![(row, max)]));
        f
    }

    #[test]
    fn terror_choice_play_and_host_always_disable_terror_zones() {
        for mutated in [false, true] {
            for public in [false, true] {
                for difficulty in [0u8, 1, 2] {
                    let mut f = creator(public, 2, [true, true, true]);
                    assert!(!f.terror_zones);
                    assert_eq!(f.terror_difficulties("Scout"), None);
                    assert_eq!(f.play_zone_mask("Scout"), None);
                    f.terror_zones = mutated;
                    f.on_select(SelectEvent::EnterPlay(0));
                    f.resolve_play_difficulty(Some(difficulty));
                    assert!(matches!(f.outbox.as_slice(),
                        [Cmd::HostTcpip { difficulty: d, public: host, terror_zones: false, .. }]
                        if (*d, *host) == (difficulty, public)));
                }
            }
        }
        let mut f = creator(false, 0, [true; 3]);
        assert_eq!(f.terror_difficulties("Scout"), None);
        assert_eq!(f.play_zone_mask("Scout"), None);
        f.on_select(SelectEvent::Play(0));
        if d2r_ui::frontend::character_select::realm_keynav_polish_on() {
            assert!(matches!(f.private_play, Some(PrivatePlay::Starting(_))));
            assert!(matches!(
                f.outbox.as_slice(),
                [Cmd::HostTcpip { difficulty: 0, public: false, terror_zones: false, .. }]
            ));
        } else {
            assert!(matches!(f.private_play, Some(PrivatePlay::Picking(_))));
            f.resolve_play_difficulty(None);
        }
        f.looks[0].native_terror = None;
        assert_eq!(f.terror_difficulties("Scout"), None);
    }

    #[test]
    fn terror_choice_join_never_overrides_the_host() {
        let mut f = creator(true, 2, [true; 3]);
        assert!(!f.terror_zones);
        f.on_select(SelectEvent::Join(0));
        f.on_tcpip_join(super::super::JoinEvent::Join("127.0.0.1:4000".into()));
        assert!(matches!(f.outbox.as_slice(), [Cmd::JoinTcpip { character, .. }] if character == "Scout"));
        assert!(!f.terror_zones);
    }
    #[test]
    fn terror_choice_region_clearance_avoids_overlap_with_play_difficulty_region_panel() {
        assert!(REGION_PANEL_CLEARANCE >= 12. + 124. + 12.);
    }

    #[test]
    #[ignore = "requires installed D2R CASC assets for the realm UI"]
    fn terror_choice_installed_picker_toggles_before_the_difficulty_shortcut() {
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::frontend::text_input::TextKey;
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, UiState};

        let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
        let layouts = Layouts::load(&assets).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let label = assets.text("@TerrorZonesEnabled");
        assert!(!label.is_empty() && label != "TerrorZonesEnabled");
        let idle = Input {
            cursor: [-1.; 2],
            dt: 1. / 60.,
            ..Default::default()
        };
        let cursor = {
            let ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
            let toggle = layouts.create_game.get("DesecratedZonesCheckbox").unwrap();
            let [w, h] = ui.sheet_px(toggle.str("filename").unwrap());
            assert!(w > 0. && h > 0.);
            let frame = tree::rect(&ui, layouts.play_difficulty.get("Frame").unwrap(), [0.; 2]);
            let button = layouts
                .play_difficulty
                .nodes
                .iter()
                .find(|n| n.str("onClickMessage") == Some("CharacterSelect:LoadCharacter:0"))
                .unwrap();
            assert!(!assets.text(button.str("textString").unwrap()).is_empty());
            // The centre of the text strip is part of the clickable label.
            let y = frame.y + frame.h + ui.px(16.) + h / 2.;
            assert!(y < ui.h);
            [ui.w / 2., y]
        };
        let mut frame = |front: &mut Frontend, input: &Input, keys: &[TextKey]| {
            let mut ui = Ui::new(&assets, &mut fonts, input, &mut state, 1920, 1080);
            front.draw(&mut ui, &layouts, keys);
            let _ = ui.finish();
        };
        for (public, eligible) in [(false, true), (true, true), (true, false)] {
            let mut f = creator(public, 1, [eligible, false, false]);
            f.on_select(SelectEvent::Play(0));
            frame(
                &mut f,
                &Input {
                    cursor,
                    pressed: true,
                    down: true,
                    ..idle.clone()
                },
                &[],
            );
            assert!(!f.terror_zones && f.outbox.is_empty());
            frame(
                &mut f,
                &Input {
                    cursor,
                    released: true,
                    ..idle.clone()
                },
                &[],
            );
            assert!(!f.terror_zones);
            assert!(f.outbox.is_empty());
            frame(&mut f, &idle, &[TextKey::Char('n')]);
            assert!(matches!(
                f.outbox.as_slice(),
                [Cmd::HostTcpip {
                    difficulty: 0,
                    terror_zones: false,
                    ..
                }]
            ));
        }
    }
}
