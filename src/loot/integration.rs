//! In-memory snapshots at the play/window boundary. No settings files or wall-clock waits.
use super::*;
use crate::ground_pick::{AutoGoldGate, AutoGoldPicker, GroundAmount};
use crate::presentation::Action;
use d2_items::items::{ItemAction, ItemMode};

mod bh_matrix;

fn drop_at(id: u32, arrival: u64, code: &str, name: &str) -> GroundItemView {
    GroundItemView {
        key: GroundKey { id, spawn: 2 },
        arrival,
        subtile: [5092, 5018],
        depth: 10110.0,
        code: Some(code.into()),
        label: Some(name.into()),
        art: None,
        hover: Default::default(),
        action: ItemAction::AddToGround,
        mode: Some(ItemMode::Dropping),
        held_drop: false,
        refusal_replay: false,
        table: None,
        amount: GroundAmount::None,
        size: Some([1, 1]),
        quality: None,
        quality_row: None,
    }
}

fn snapshot(items: &[GroundItemView]) -> BTreeMap<GroundKey, Facts> {
    items.iter().map(|g| {
        let facts = Facts {
            code: g.code.clone().unwrap(),
            name: g.label.clone().unwrap(),
            equipment: Some(g.code.as_deref() == Some("uit")),
            gold: match g.amount {
                GroundAmount::Gold(n) => Some(n),
                _ => None,
            },
            ..Default::default()
        };
        (g.key, facts)
    }).collect()
}

fn filtered(json: &[u8], plugin: store::Plugin) -> Runtime {
    let mut rt = Runtime::default();
    rt.settings.enabled = true;
    rt.settings.native.rules = vec![
        native::Rule::for_code("Low rune", "r01", false, false).unwrap(),
        native::Rule::for_code("Other rune", "r24", false, false).unwrap(),
        native::Rule {
            enabled: true,
            show: false,
            gold_filter_value: Some(100),
            ..Default::default()
        },
    ];
    rt.settings.advanced_enabled = true;
    rt.settings.advanced = advanced::Script::parse(json).unwrap();
    rt.settings.plugin = Some(plugin);
    rt
}

fn runes() -> Runtime {
    filtered(
        br#"{"rules":[
            {"when":{"code":"r24"},"color":"gold","name":"[%name] %blue(%code)"},
            {"when":{"code":"r02"},"show":false}
        ]}"#,
        store::Plugin::Bh(bh::Filter::parse(
            b"ItemDisplay[RUNE>22]: %RED%%RUNENAME% %RUNENUM%%MAP%%notify-2%%SOUND-item_rune%%GLOW%\nItemDisplay[r02]: %NAME%%GLOW%",
        ).unwrap()),
    )
}

#[test]
fn action_precedence_and_per_arrival_expiry_survive_pickup() {
    let mut rt = runes();
    let t = Instant::now();
    let mut items = vec![
        drop_at(11, 72, "r01", "El Rune"),
        drop_at(13, 71, "r02", "Eld Rune"),
        drop_at(19, 70, "r24", "Ist Rune"),
    ];
    let ist = items[2].key;
    let facts = snapshot(&items);
    rt.update(&items, Some(&facts), t);
    assert!(!rt.visible(items[0].key)); // native hide, no advanced match
    assert!(!rt.visible(items[1].key)); // JSON hide beats plugin show and glow
    assert!(rt.visible(ist)); // plugin show beats native hide
    assert_eq!(rt.name(ist), Some("\u{ff}c4[Ist Rune] \u{ff}c3(r24)"));
    assert_eq!(rt.glowing().collect::<Vec<_>>(), [ist]);
    assert_eq!(rt.alerts().collect::<Vec<_>>(), ["\u{ff}c2Ist 24"]);
    assert_eq!(rt.take_sounds(), ["item_rune"]);

    let later = t + Duration::from_secs(2);
    items.push(drop_at(22, 73, "r30", "Ber Rune"));
    let facts = snapshot(&items);
    rt.update(&items, Some(&facts), later);
    rt.update(&items, Some(&facts), later);
    assert_eq!(rt.name(items[3].key), Some("\u{ff}c1Ber 30"));
    assert_eq!(rt.take_sounds(), ["item_rune"]);
    assert!(rt.take_sounds().is_empty());

    // Even stale facts cannot keep a picked-up item's label or glow alive.
    let expiry = t + Duration::from_secs(5);
    rt.update(&[], Some(&facts), expiry - Duration::from_millis(1));
    assert_eq!(rt.name(ist), None);
    assert_eq!(rt.glowing().count(), 0);
    assert_eq!(rt.alerts().collect::<Vec<_>>(), ["\u{ff}c2Ist 24", "\u{ff}c2Ber 30"]);
    rt.update(&[], None, expiry);
    assert_eq!(rt.alerts().collect::<Vec<_>>(), ["\u{ff}c2Ber 30"]);
    rt.update(&[], None, later + Duration::from_secs(5));
    assert_eq!(rt.alerts().count(), 0);
}

#[test]
fn uncertain_socket_whitelist_and_missing_snapshot_never_replay() {
    let mut rt = filtered(
        br#"{"rules":[{"when":{"code":"uit","sockets":0},"show":false}]}"#,
        store::Plugin::Plugy(plugy::Filter::parse(
            b"Show\n Code uit\n Sockets = 4\n SetName {Gold}{Name} [{Sockets}]\n ChatNotify True\n Sound item_gold\n Glow True\nHide\n Code uit",
        ).unwrap()),
    );
    let t = Instant::now();
    let mut shield = drop_at(91, 20, "uit", "Monarch");
    shield.size = Some([2, 4]);
    let key = shield.key;
    let items = std::slice::from_ref(&shield);
    let mut facts = snapshot(items);
    rt.update(items, None, t);
    rt.update(items, Some(&facts), t);
    assert!(rt.visible(key));
    assert_eq!(rt.name(key), None);
    for (count, visible) in [(0, false), (3, false), (4, true)] {
        facts.get_mut(&key).unwrap().sockets = Some(count);
        rt.update(items, Some(&facts), t);
        assert_eq!(rt.visible(key), visible);
    }
    assert_eq!(rt.name(key), Some("\u{ff}c4Monarch [4]"));
    assert_eq!(rt.glowing().next(), Some(key));
    assert!(rt.take_sounds().is_empty());
    assert_eq!(rt.alerts().count(), 0);
    facts.clear();
    rt.update(items, Some(&facts), t);
    assert_eq!(rt.name(key), None);
    assert!(rt.visible(key));
    assert_eq!(rt.glowing().count(), 0);
}

#[test]
fn held_drop_refusal_and_reused_id_across_games() {
    let mut rt = runes();
    let t = Instant::now();
    let mut g = drop_at(48, 101, "r24", "Ist Rune");
    let old = g.key;
    g.action = ItemAction::DropToGround;
    g.mode = Some(ItemMode::OnGround);
    g.held_drop = true;
    for replay in [false, true] {
        g.refusal_replay = replay;
        g.arrival += 1;
        let items = std::slice::from_ref(&g);
        rt.update(items, Some(&snapshot(items)), t);
        assert!(rt.visible(old));
        assert!(rt.take_sounds().is_empty());
        assert_eq!(rt.alerts().count(), 0);
        rt.update(&[], None, t);
    }
    let mut fresh = drop_at(old.id, 104, "r24", "Ist Rune");
    fresh.key.spawn += 1;
    let items = std::slice::from_ref(&fresh);
    rt.update(items, Some(&snapshot(items)), t);
    assert_eq!(rt.name(old), None);
    assert_eq!(rt.glowing().collect::<Vec<_>>(), [fresh.key]);
    assert_eq!(rt.alerts().count(), 1);
    rt.reset();
    assert!(rt.take_sounds().is_empty());
    assert_eq!(rt.alerts().count(), 0);
    assert_eq!(rt.glowing().count(), 0);
    let next = [drop_at(old.id, 1, "r24", "Ist Rune")];
    rt.update(&next, Some(&snapshot(&next)), t);
    assert_eq!(rt.take_sounds(), ["item_rune"]);
    assert_eq!(rt.alerts().count(), 1);
}

#[test]
fn unfiltered_pickup_bypasses_hide_without_changing_decisions_or_ownership() {
    let mut rt = filtered(
        br#"{"rules":[{"when":{"gold":{"gte":500}},"show":true}]}"#,
        store::Plugin::Plugy(plugy::Filter::parse(b"Hide\n Gold < 1000").unwrap()),
    );
    let mut items = [drop_at(31, 12, "gld", "Gold"), drop_at(32, 13, "gld", "Gold")];
    items[0].amount = GroundAmount::Gold(25);
    items[1].amount = GroundAmount::Gold(500);
    items[1].subtile[0] += 2;
    let t = Instant::now();
    rt.update(&items, Some(&snapshot(&items)), t);
    let gate = AutoGoldGate { enabled: true, alive: true, cursor_empty: true, ..Default::default() };
    let hero = Some([5092.0, 5018.0]);
    // Mirror the window's temporary bypass at the real auto-pickup boundary.
    for (bypass, target) in [(false, 32), (true, 31), (false, 32)] {
        let mut picker = AutoGoldPicker::default();
        let pick = picker.poll_visible(1000, gate, hero, &items, |key| bypass || rt.visible(key));
        assert_eq!(pick, Some(Action::PickUpGroundItem { item_id: target, spawn: 2, to_cursor: false }));
        assert!(!rt.visible(items[0].key));
    }

    let mut picker = AutoGoldPicker::default();
    picker.note_own_drop(25, 1100, &[]);
    assert_eq!(picker.poll_visible(1200, gate, hero, &items[..1], |k| rt.visible(k)), None);
    assert!(picker.is_player_dropped(items[0].key));
    items[0].amount = GroundAmount::UnknownGold;
    rt.update(&items, Some(&snapshot(&items)), t);
    assert!(rt.visible(items[0].key));
    assert!(picker.is_player_dropped(items[0].key));
}

#[test]
fn late_facts_and_settings_edits_cannot_replay_a_missed_drop() {
    let mut rt = runes();
    let t = Instant::now();
    let items = [drop_at(73, 42, "r24", "Ist Rune")];
    let key = items[0].key;
    let facts = snapshot(&items);
    rt.update(&items, None, t);
    assert!(rt.visible(key));
    assert_eq!(rt.name(key), None);
    rt.update(&items, Some(&facts), t);
    assert!(rt.name(key).is_some());
    assert_eq!(rt.alerts().count(), 0);
    assert!(rt.take_sounds().is_empty());
    for enabled in [false, true] {
        rt.settings.advanced_enabled = enabled;
        rt.changed();
        rt.update(&items, Some(&facts), t);
        assert_eq!(rt.visible(key), enabled);
        assert_eq!(rt.name(key).is_some(), enabled);
        assert_eq!(rt.glowing().next().is_some(), enabled);
        assert_eq!(rt.alerts().count(), 0);
        assert!(rt.take_sounds().is_empty());
    }
}

#[test]
fn json_stat_and_sockets_refresh_label_without_replaying_alerts() {
    let mut rt = Runtime::default();
    rt.settings.advanced_enabled = true;
    rt.settings.advanced = advanced::Script::parse(br#"{"rules":[{
        "when":{"sockets":4,"stats":{"39":{"gte":20}}},
        "name":"%name [%sockets] +%stat:39",
        "alert":"Found %name: %sockets sockets, +%stat:39",
        "sound":"item_rune"
    }]}"#).unwrap();
    let now = Instant::now();
    let drops = [
        drop_at(81, 1, "uit", "Monarch"),
        drop_at(82, 2, "uit", "Monarch"),
        drop_at(83, 3, "uit", "Monarch"),
    ];
    let mut facts = snapshot(&drops[..2]);
    let first = drops[0].key;
    let second = drops[1].key;
    let label = |rt: &Runtime, key| {
        let mut text = String::from("Monarch");
        rt.style_label(key, &mut text);
        text
    };

    // Each arrival is missing a different input. Neither should match yet.
    facts.get_mut(&first).unwrap().sockets = Some(4);
    facts.get_mut(&second).unwrap().stats.insert(39, 21);
    rt.update(&drops[..2], Some(&facts), now);
    assert_eq!(label(&rt, first), "Monarch");
    assert_eq!(label(&rt, second), "Monarch");
    assert_eq!(rt.alerts().count(), 0);
    assert!(rt.take_sounds().is_empty());

    // Refresh the same keys and arrivals without resetting the decision cache.
    facts.get_mut(&first).unwrap().stats.insert(39, 20);
    facts.get_mut(&second).unwrap().sockets = Some(4);
    rt.update(&drops[..2], Some(&facts), now);
    assert_eq!(label(&rt, first), "Monarch [4] +20");
    assert_eq!(label(&rt, second), "Monarch [4] +21");
    assert_eq!(rt.alerts().count(), 0);
    assert!(rt.take_sounds().is_empty());

    // Only the fresh qualifying drop can notify, even on repeated snapshots.
    let fresh = drops[2].key;
    let mut confirmed = facts[&first].clone();
    confirmed.stats.insert(39, 23);
    facts.insert(fresh, confirmed);
    rt.update(&drops, Some(&facts), now);
    assert_eq!(label(&rt, fresh), "Monarch [4] +23");
    assert_eq!(rt.alerts().collect::<Vec<_>>(), ["Found Monarch: 4 sockets, +23"]);
    assert_eq!(rt.take_sounds(), ["item_rune"]);
    rt.update(&drops, Some(&facts), now);
    assert_eq!(rt.alerts().collect::<Vec<_>>(), ["Found Monarch: 4 sockets, +23"]);
    assert!(rt.take_sounds().is_empty());
}

#[test]
fn hidden_confirmed_player_drop_consumes_only_one_gold_correlation() {
    let mut rt = runes();
    let mut picker = AutoGoldPicker::default();
    let gate = AutoGoldGate {
        enabled: true,
        alive: true,
        cursor_empty: true,
        ..Default::default()
    };
    let hero = Some([5092., 5018.]);
    let t = Instant::now();
    picker.note_own_drop(25, 1000, &[]);

    let mut own = drop_at(61, 110, "gld", "Gold");
    own.amount = GroundAmount::Gold(25);
    own.action = ItemAction::DropToGround;
    own.mode = Some(ItemMode::OnGround);
    own.held_drop = true;
    let items = std::slice::from_ref(&own);
    rt.update(items, Some(&snapshot(items)), t);
    assert!(!rt.visible(own.key));
    assert_eq!(picker.poll_visible(1100, gate, hero, items, |k| rt.visible(k)), None);
    assert!(picker.is_player_dropped(own.key));

    // The same amount drops from a monster while the original request is still
    // inside its correlation window. U exposes both piles, ownership still applies.
    let mut other = drop_at(62, 111, "gld", "Gold");
    other.amount = GroundAmount::Gold(25);
    other.subtile[0] += 1;
    let items = [own, other];
    rt.update(&items, Some(&snapshot(&items)), t + Duration::from_millis(100));
    assert!(items.iter().all(|g| !rt.visible(g.key)));
    let pick = picker.poll_visible(1200, gate, hero, &items, |_| true);
    assert!(picker.is_player_dropped(items[0].key));
    assert!(!picker.is_player_dropped(items[1].key), "one hero drop claimed two piles");
    assert_eq!(pick, Some(Action::PickUpGroundItem {
        item_id: items[1].key.id,
        spawn: items[1].key.spawn,
        to_cursor: false,
    }));
}

#[test]
fn hidden_ground_box_and_label_yield_to_world_and_ignore_stale_bounds() {
    use crate::ground_pick::{self, FramePick};
    use crate::presentation::WorldPicks;
    use crate::stash_pick::ObjectKey;
    use d2r_ui::{draw::Rect, ground_labels, item_tooltip::Tint, monster_target::PickCandidate};

    let mut rt = runes();
    let t = Instant::now();
    let mut items = [drop_at(81, 50, "r01", "El Rune")];
    let key = items[0].key;
    let drawn = ground_pick::drawn_items(&[(key.supplier_key().unwrap(), [100., 500., 20., 60.])]);
    let object = ObjectKey { guid: 9, generation: 1 };
    let world = WorldPicks {
        monsters: vec![],
        objects: vec![PickCandidate {
            key: object,
            rect: Rect::new(60., 460., 100., 120.),
            depth: 1.,
            selectable: true,
        }],
    };
    rt.update(&items, Some(&snapshot(&items)), t);
    assert!(!rt.visible(key));
    let on_box = [110., 520.];
    let on_label = [110., 490.];
    for bypass in [false, true, false] {
        let mut picks = ground_pick::ground_candidates(&items, &drawn);
        let mut labels = ground_pick::labels_for_frame(&items, &drawn, &[], |_| Tint::Default);
        if !bypass {
            picks.retain(|p| rt.visible(p.key));
            labels.retain(|l| rt.visible(l.key));
        }
        let expected = if bypass { FramePick::Item(key) } else { FramePick::Object(object) };
        assert_eq!(ground_pick::frame_pick(Some(&world), &picks, on_box, &[]), Some(expected));
        for (cursor, show_all) in [(on_box, false), (on_box, true), (on_label, true)] {
            let frame = ground_pick::ground_frame(
                Some(&world), &picks, &labels, Some(cursor), &[], show_all,
                |shown| ground_labels::layout_with(
                    shown, |s| 10. * s.chars().count() as f32, 20., [0.; 4], [1920., 1080.],
                ),
            );
            assert_eq!(frame.shown.len(), bypass as usize);
            assert_eq!(frame.target, bypass.then_some(key));
            assert_eq!(frame.selected, (show_all && bypass).then_some(key));
            assert_eq!(ground_pick::pickup_action(frame.target, true, false).is_some(), bypass);
        }
    }

    // Same numeric id, new spawn. The old supplier cannot supply its box or label.
    items[0] = drop_at(key.id, 51, "r24", "Ist Rune");
    items[0].key.spawn += 1;
    rt.update(&items, Some(&snapshot(&items)), t);
    assert!(rt.visible(items[0].key));
    assert!(rt.visible(key), "the old hidden decision must have been retired");
    assert!(ground_pick::ground_candidates(&items, &drawn).is_empty());
    assert!(ground_pick::labels_for_frame(&items, &drawn, &[], |_| Tint::Default).is_empty());
}

// Pass raw item.filter bytes to the same dispatcher as store::load_in.
// A BH marker in a comment or a label is not a format declaration.
fn weighted_drops(json: &[u8]) -> Runtime {
    let source = concat!(
        "\u{feff}# ItemDisplay[rin]: example of a different dialect\r\n",
        "Style Signal\r\n",
        "\tSetName ItemDisplay[{Name}]\r\n",
        "\tChatNotify True # keep the pre-JSON label\r\n",
        "\tSound item_gold\r\n",
        "\tGlow True\r\n",
        "\r\n",
        "Hide # accumulate before applying the threshold\r\n",
        "  Code rin, amu, jew\r\n",
        "  Weight \"Strength\" * 2\r\n",
        "  # Second contribution can arrive later\r\n",
        "  Weight Stat(1)\r\n",
        "  Continue # do not terminate here\r\n",
        "# threshold\r\n",
        "Show\r\n",
        "  Code rin, amu, jew\r\n",
        "  HasWeight >= 10\r\n",
        "  SetStyle Signal\r\n",
        "  Continue\r\n",
        "Show\r\n",
        "  Code rin, amu, jew\r\n",
        "  HasWeight >= 10\r\n",
        "  SetName +{Name}\r\n",
        "Hide\r\n",
        "  Code rin, amu, jew, cap # fallback without final newline",
    );
    let plugin = store::Plugin::parse(source.as_bytes()).unwrap();
    assert!(matches!(plugin, store::Plugin::Plugy(_)));
    let mut rt = filtered(json, plugin);
    rt.settings
        .native
        .rules
        .push(native::Rule::for_code("Rings", "rin", false, false).unwrap());
    rt
}

#[test]
fn plugy_file_dispatch_weight_and_per_action_precedence() {
    let mut rt = weighted_drops(
        br#"{"rules":[
        {"when":{"code":"rin"},"name":"JSON %name","color":"gold"},
        {"when":{"code":"amu"},"show":false,"alert":"amulet","sound":"item_rune"},
        {"when":{"code":"cap"},"show":true}
    ]}"#,
    );
    let items = [
        drop_at(1, 1, "rin", "Ring"),
        drop_at(2, 2, "amu", "Amulet"),
        drop_at(3, 3, "jew", "Jewel"),
        drop_at(4, 4, "cap", "Cap"),
        drop_at(5, 5, "r01", "El Rune"),
    ];
    let [ring, amulet, jewel, cap, rune] = items.each_ref().map(|g| g.key);
    let mut facts = snapshot(&items);
    for (key, energy) in [(ring, 2), (amulet, 3), (jewel, 1)] {
        facts
            .get_mut(&key)
            .unwrap()
            .stats
            .extend([(0, 4), (1, energy)]);
    }
    let now = Instant::now();
    rt.update(&items, Some(&facts), now);
    assert!(rt.visible(ring)); // 10, plugin overrides native
    assert_eq!(rt.name(ring), Some("\u{ff}c4JSON Ring"));
    assert!(!rt.visible(amulet)); // 11, JSON overrides plugin
    assert!(!rt.visible(jewel)); // 9, no weight carried from previous drops
    assert!(rt.visible(cap)); // JSON beats explicit plugin Hide
    assert!(!rt.visible(rune)); // no advanced decision, native applies
    assert_eq!(rt.glowing().collect::<Vec<_>>(), [ring]);
    assert_eq!(
        rt.alerts().collect::<Vec<_>>(),
        ["+ItemDisplay[Ring]", "amulet"]
    );
    assert_eq!(rt.take_sounds(), ["item_gold", "item_rune"]);

    rt.settings.advanced_enabled = false;
    rt.changed();
    rt.update(&items, Some(&facts), now);
    assert!(!rt.visible(ring));
    assert!(rt.visible(amulet) && rt.visible(jewel));
    assert_eq!(rt.name(ring), None);
    rt.settings.advanced_enabled = true;
    rt.changed();
    rt.update(&items, Some(&facts), now);
    assert!(rt.visible(ring));
    assert!(rt.take_sounds().is_empty());
    assert_eq!(rt.alerts().count(), 0);
}

#[test]
fn plugy_file_dispatch_reports_original_line_after_comments() {
    let error = store::Plugin::parse(
        b"\xef\xbb\xbf# ItemDisplay[amu]:\r\n\r\nHide\r\n # note\r\n Weight Stat(1) * bad\r\nContinue",
    ).unwrap_err();
    assert!(
        error.contains("item.filter line 5:") && error.contains("Weight"),
        "{error}"
    );
    assert!(matches!(
        store::Plugin::parse(b"\xef\xbb\xbfItemDisplay[amu]:\r\n"),
        Ok(store::Plugin::Bh(_))
    ));
}

#[test]
fn plugy_unknown_weight_keeps_possible_show_above_native_hide() {
    let mut rt = weighted_drops(br#"{"rules":[{"when":{"code":"amu"},"show":false}]}"#);
    let items = [drop_at(1, 1, "rin", "Ring"), drop_at(2, 2, "amu", "Amulet")];
    let ring = items[0].key;
    let mut facts = snapshot(&items);
    for f in facts.values_mut() {
        f.stats.insert(0, 4);
    }
    let now = Instant::now();
    rt.update(&items, Some(&facts), now);
    assert!(
        rt.visible(ring),
        "a missing second contribution is not zero"
    );
    assert!(!rt.visible(items[1].key), "explicit JSON Hide still wins");
    assert_eq!(rt.name(ring), None);
    assert_eq!(rt.glowing().count(), 0);
    for (energy, visible) in [(0, false), (2, true)] {
        facts.get_mut(&ring).unwrap().stats.insert(1, energy);
        rt.update(&items, Some(&facts), now);
        assert_eq!(rt.visible(ring), visible);
    }
    assert_eq!(rt.name(ring), Some("+ItemDisplay[Ring]"));
    assert_eq!(rt.glowing().collect::<Vec<_>>(), [ring]);
    assert_eq!(rt.alerts().count(), 0);
    assert!(rt.take_sounds().is_empty());
}

#[test]
fn documented_socket_filters_render_gold_names_and_blue_counts() {
    for source in [
        "Show\n    Sockets >= 4\n    SetName {Gold}{Name} {Blue}[{Sockets}]\n    ChatNotify True\n    Sound item_rune\n    Glow True",
        "ItemDisplay[SOCK>=4]: %GOLD%%NAME% %BLUE%[%SOCKETS%]%NOTIFY%%SOUND-item_rune%%GLOW%",
    ] {
        for (sockets, expected) in [
            (None, None),
            (Some(3), None),
            (Some(4), Some("\u{ff}c4Phase Blade \u{ff}c3[4]")),
            (Some(5), Some("\u{ff}c4Phase Blade \u{ff}c3[5]")),
        ] {
            // Each case starts with a fresh arrival, never a late facts update.
            let mut rt = filtered(br#"{"rules":[]}"#, store::Plugin::parse(source.as_bytes()).unwrap());
            let items = [drop_at(1, 1, "7cr", "Phase Blade")];
            let key = items[0].key;
            let mut facts = snapshot(&items);
            let blade = facts.get_mut(&key).unwrap();
            blade.equipment = Some(true);
            blade.sockets = sockets;
            rt.update(&items, Some(&facts), Instant::now());

            assert!(rt.visible(key));
            assert_eq!(rt.name(key), expected, "{source} / {sockets:?}");
            let mut label = String::from("Phase Blade");
            rt.style_label(key, &mut label);
            assert_eq!(label, expected.unwrap_or("Phase Blade"), "{source} / {sockets:?}");
            assert!(rt.alerts().eq(expected), "{source} / {sockets:?}");
            assert!(rt.glowing().eq(expected.map(|_| key)), "{source} / {sockets:?}");
            let sounds = rt.take_sounds();
            assert!(sounds.iter().map(String::as_str).eq(expected.map(|_| "item_rune")), "{source} / {sockets:?}");
        }
    }
}

#[test]
fn reconnect_restores_visible_glow_but_only_new_drops_request_cues() {
    // The documented BH socket example, with JSON hiding one matching base.
    let plugin = store::Plugin::parse(
        b"ItemDisplay[SOCK>=4]: %GOLD%%NAME% %BLUE%[%SOCKETS%]%NOTIFY%%SOUND-item_rune%%GLOW%",
    ).unwrap();
    let mut rt = filtered(br#"{"rules":[{"when":{"code":"uth"},"show":false}]}"#, plugin);
    let now = Instant::now();
    let mut items = [
        drop_at(1, 1, "uit", "Monarch"),
        drop_at(2, 2, "uth", "Lacquered Plate"),
        drop_at(3, 3, "r01", "El Rune"),
    ];
    let [shield, armor, rune] = items.each_ref().map(|g| g.key);
    let mut facts = snapshot(&items);
    facts.get_mut(&shield).unwrap().sockets = Some(4);
    facts.get_mut(&armor).unwrap().sockets = Some(4);
    facts.get_mut(&rune).unwrap().sockets = Some(0);
    let pillars = |rt: &Runtime| rt.glowing().filter_map(GroundKey::supplier_key).collect::<Vec<_>>();

    // Leave a pending sound and a live selection in the old session.
    rt.update(&items[..1], Some(&facts), now);
    assert_eq!(pillars(&rt), [shield.supplier_key().unwrap()]);
    rt.reset();
    assert!(pillars(&rt).is_empty());
    assert!(rt.take_sounds().is_empty());
    assert!(rt.take_glow_arrivals().is_empty());
    assert_eq!(rt.alerts().count(), 0);

    // Reused keys and arrivals. The first snapshot has AddToGround for all
    // three, but these items were already on the ground when we entered.
    for item in &mut items {
        item.mode = Some(ItemMode::OnGround);
    }
    rt.update(&items, Some(&facts), now);
    assert!(!rt.visible(armor));
    assert!(!rt.visible(rune));
    assert_eq!(pillars(&rt), [shield.supplier_key().unwrap()]);
    assert!(rt.take_sounds().is_empty());
    assert!(rt.take_glow_arrivals().is_empty());
    assert_eq!(rt.alerts().count(), 0);

    // Stale facts alone cannot keep a selection alive.
    rt.update(&[], Some(&facts), now);
    assert!(pillars(&rt).is_empty());
    assert!(rt.take_sounds().is_empty());

    // Fresh drops may explicitly request sound even when JSON hides them.
    // The native-only Hide has no action. Check before mixer deduplication.
    for item in &mut items {
        item.arrival += 3;
        item.mode = Some(ItemMode::Dropping);
        rt.update(std::slice::from_ref(item), Some(&facts), now);
        if item.key == shield {
            assert_eq!(pillars(&rt), [shield.supplier_key().unwrap()]);
        } else {
            assert!(pillars(&rt).is_empty());
        }
        assert!(rt.take_glow_arrivals().into_iter().eq((item.key == shield).then_some(shield)));
        if item.key != rune {
            assert_eq!(rt.take_sounds(), ["item_rune"]);
        } else {
            assert!(rt.take_sounds().is_empty());
        }
        rt.update(std::slice::from_ref(item), Some(&facts), now);
        assert!(rt.take_sounds().is_empty());
        assert!(rt.take_glow_arrivals().is_empty());
    }
    assert_eq!(rt.alerts().count(), 2);
}

#[test]
fn advanced_quality_highlights_only_cue_fresh_drops() {
    const PROFILE: &[u8] = br#"{
  "rules": [
    { "when": { "quality": "rare" }, "show": true, "glow": true },
    { "when": { "quality": "set" }, "show": true, "glow": true, "color": "green" },
    { "when": { "quality": "unique" }, "show": true, "glow": true, "color": "gold", "sound": "item_rune" }
  ]
}
"#;
    let mut rt = Runtime::default();
    rt.settings.advanced = advanced::Script::parse(PROFILE).unwrap();
    rt.settings.advanced_enabled = true;
    let now = Instant::now();
    for (quality, expected_label, glow, sound) in [
        ("rare", "Cap", true, false),
        ("set", "\u{ff}c2Cap", true, false),
        ("unique", "\u{ff}c4Cap", true, true),
        ("normal", "Cap", false, false),
    ] {
        rt.reset();
        let mut drops = [drop_at(81, 1, "cap", "Cap")];
        let key = drops[0].key;
        let mut facts = snapshot(&drops);
        facts.get_mut(&key).unwrap().rarity = Some(quality.into());
        let check_selection = |rt: &Runtime| {
            assert!(rt.visible(key), "{quality}");
            let mut label = String::from("Cap");
            rt.style_label(key, &mut label);
            assert_eq!(label, expected_label, "{quality}");
            assert!(rt.glowing().eq(glow.then_some(key)), "{quality}");
            assert_eq!(rt.alerts().count(), 0, "{quality}");
        };

        rt.update(&drops, Some(&facts), now);
        check_selection(&rt);
        assert!(rt.take_glow_arrivals().into_iter().eq(glow.then_some(key)), "{quality}");
        let sounds = rt.take_sounds();
        assert!(sounds.iter().map(String::as_str).eq(sound.then_some("item_rune")), "{quality}");
        rt.update(&drops, Some(&facts), now);
        check_selection(&rt);
        assert!(rt.take_glow_arrivals().is_empty() && rt.take_sounds().is_empty(), "{quality}");

        // On reconnect the same AddToGround describes an already settled item.
        // Its label and persistent glow return without a fresh animation or sound.
        rt.reset();
        assert!(rt.glowing().next().is_none());
        drops[0].mode = Some(ItemMode::OnGround);
        rt.update(&drops, Some(&facts), now);
        check_selection(&rt);
        assert!(rt.take_glow_arrivals().is_empty() && rt.take_sounds().is_empty(), "{quality}");
    }
}

#[test]
fn json_original_overrides_plugin_rename_without_stealing_its_alert() {
    for plugin in [
        "ItemDisplay[]: %RED%Loot %NAME%%NOTIFY%%GLOW%",
        "Show\n SetName {Red}Loot {Name}\n ChatNotify True\n Glow True",
    ] {
        for (code, raw, formatted) in [
            ("gld", "Gold", "202 Gold"),
            ("uit", "Spirit", "\u{ff}c5Monarch\nSpirit"),
        ] {
            for (actions, prefix, own_alert) in [
                (r#""name":"%name""#, "", false),
                (r#""name":"%name","color":"green""#, "\u{ff}c2", false),
                (r#""name":"%color:gold%name","color":"blue","alert":"Found %name""#, "\u{ff}c4", true),
            ] {
                let json = format!(r#"{{"rules":[{{"when":{{}},{actions}}}]}}"#);
                let mut rt = filtered(json.as_bytes(), store::Plugin::parse(plugin.as_bytes()).unwrap());
                let mut item = drop_at(610, 1, code, raw);
                if code == "gld" {
                    item.amount = GroundAmount::Gold(202);
                }
                let items = [item];
                let key = items[0].key;
                let facts = snapshot(&items);
                let now = Instant::now();
                rt.update(&items, Some(&facts), now);
                let mut text = formatted.to_owned();
                rt.style_label(key, &mut text);
                assert_eq!(text, format!("{prefix}{formatted}"), "{plugin} {actions}");
                let mut probe = String::new();
                rt.style_label(key, &mut probe);
                assert_eq!(probe, prefix);
                assert_ne!(rt.name(key), Some(probe.as_str()));
                assert!(rt.visible(key));
                assert_eq!(rt.glowing().collect::<Vec<_>>(), [key]);
                let alert = if own_alert { format!("Found {raw}") } else { format!("\u{ff}c1Loot {raw}") };
                rt.update(&items, Some(&facts), now);
                assert_eq!(rt.alerts().collect::<Vec<_>>(), [alert.as_str()]);
            }
        }
    }
}

#[test]
fn tint_only_and_missing_json_actions_keep_independent_plugin_actions() {
    for (plugin, alert, replacement) in [
        ("ItemDisplay[]: %RED%%BLUE%%NAME%%WHITE%%NOTIFY%", "\u{ff}c1\u{ff}c3Gold\u{ff}c0", false),
        ("Show\n SetName {Red}{Blue}{Name}{White}\n ChatNotify True", "\u{ff}c1\u{ff}c3Gold\u{ff}c0", false),
        ("ItemDisplay[]: Loot %NAME%%NOTIFY%", "Loot Gold", true),
        ("Show\n SetName Loot {Name}\n ChatNotify True", "Loot Gold", true),
    ] {
        for (actions, tint) in [
            (r#""color":"green""#, "\u{ff}c2"),
            (r#""name":"%name [%sockets]""#, if replacement { "" } else { "\u{ff}c3" }),
        ] {
            let json = format!(r#"{{"rules":[{{"when":{{}},{actions}}}]}}"#);
            let mut rt = filtered(json.as_bytes(), store::Plugin::parse(plugin.as_bytes()).unwrap());
            let mut item = drop_at(611, 1, "gld", "Gold");
            item.amount = GroundAmount::Gold(202);
            let items = [item];
            rt.update(&items, Some(&snapshot(&items)), Instant::now());
            let mut text = "202 Gold".to_owned();
            rt.style_label(items[0].key, &mut text);
            let visible = if replacement { "Loot Gold" } else { "202 Gold" };
            assert_eq!(text, format!("{tint}{visible}"), "{plugin} {actions}");
            assert_eq!(rt.alerts().collect::<Vec<_>>(), [alert]);
        }
    }
}

#[test]
fn custom_sound_filenames_flow_from_all_three_filter_formats_to_mixer() {
    use d2r_audio::mix::Mixer;
    use std::sync::{Arc, Mutex};

    let dir = std::env::temp_dir().join(format!("d2r-loot-int-sounds-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    // Minimal valid stereo 16-bit PCM WAV (44.1 kHz, 1024 frames).
    let wav = |amp: i16| {
        let frames = 1024u32;
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&(36 + frames * 4).to_le_bytes());
        out.extend_from_slice(b"WAVEfmt ");
        for v in [16u32, 0x0002_0001, 44_100, 176_400, 0x0010_0004] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        out.extend_from_slice(b"data");
        out.extend_from_slice(&(frames * 4).to_le_bytes());
        for i in 0..frames {
            let s = if (i / 16) % 2 == 0 { amp } else { -amp };
            out.extend_from_slice(&s.to_le_bytes());
            out.extend_from_slice(&s.to_le_bytes());
        }
        out
    };
    std::fs::write(dir.join("high_rune.wav"), wav(10_000)).unwrap();
    std::fs::write(dir.join("drop-alert.wav"), wav(8_000)).unwrap();

    let (tx, mut rx) = crate::ui_sounds::channel();
    let mixer = Arc::new(Mutex::new(Mixer::new(48_000, [8, 8])));
    let mut player = sounds::CustomSoundPlayer::new();

    for (json, plugin_src, expected) in [
        (
            br#"{"rules":[{"when":{"code":"r30"},"sound":"high_rune.wav"}]}"#.as_slice(),
            "Show\n Code r30\n Sound item_rune",
            "high_rune.wav",
        ),
        (
            br#"{"rules":[]}"#.as_slice(),
            "Show\n Code r30\n Sound drop-alert.wav",
            "drop-alert.wav",
        ),
        (
            br#"{"rules":[]}"#.as_slice(),
            "ItemDisplay[r30]: %RED%%NAME%%SOUND-high_rune.wav%",
            "high_rune.wav",
        ),
    ] {
        let mut rt = filtered(json, store::Plugin::parse(plugin_src.as_bytes()).unwrap());
        let items = [drop_at(701, 1, "r30", "Ber Rune")];
        rt.update(&items, Some(&snapshot(&items)), Instant::now());
        let queued = rt.take_sounds();
        assert_eq!(queued, [expected], "{plugin_src}");
        tx.loot_alerts(queued);
        assert!(rx.drain().is_empty());
        let custom = rx.take_custom_loot();
        assert_eq!(custom, [expected]);
        for file in custom {
            assert!(player.play_in(&dir, &mixer, &file), "{file}");
        }
    }
    assert_eq!(mixer.lock().unwrap().active(), 3);
    let pcm = mixer.lock().unwrap().pull(256).unwrap();
    assert!(pcm.iter().any(|x| x.abs() > 1e-3));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn classic_114d_and_d2r_34_item_codes_match_across_all_filter_formats() {
    let cases = [
        // Classic 1.14d codes preserved identically in D2R 3.4
        ("uit", "Monarch", true, vec!["shld", "armo"], vec!["shlds", "armo"]),
        ("r30", "Ber Rune", false, vec!["rune", "sock"], vec!["runes", "misc"]),
        ("cm3", "Grand Charm", false, vec!["lcha", "char", "misc"], vec!["charm", "misc"]),
        // D2R 3.4 additions: Warlock grimoire, Colossal Jewel, Worldstone Shard, Uber/Material, Crafted Sunder
        ("wa1", "Old Book", true, vec!["grim", "shld", "warl", "armo"], vec!["warlo", "armo"]),
        ("waf", "Blasphemous Grimoire", true, vec!["grim", "shld", "warl", "armo"], vec!["warlo", "armo"]),
        ("cjw", "Colossal Jewel", false, vec!["cjwl", "jewl", "sock"], vec!["jewel", "misc"]),
        ("cs2", "Latent Sunder Charm", false, vec!["csch", "char", "misc"], vec!["charm", "misc"]),
        ("xa1", "Western Worldstone Shard", false, vec!["misc"], vec!["misc"]),
        ("ua1", "Ancient Statue", false, vec!["misc"], vec!["misc"]),
        ("um1", "Latent Material", false, vec!["misc"], vec!["misc"]),
    ];

    for (code, name, equipment, types, categories) in cases {
        let facts = Facts {
            code: code.into(),
            name: name.into(),
            equipment: Some(equipment),
            types: types.into_iter().map(str::to_owned).collect(),
            categories: categories.into_iter().map(str::to_owned).collect(),
            ..Default::default()
        };
        let native = native::Profile {
            name: "Audit".into(),
            rules: vec![native::Rule::for_code("Hide", code, equipment, false).unwrap()],
        };
        assert!(!native.visible(&facts), "native code {code}");

        let json = format!(r#"{{"rules":[{{"when":{{"code":"{code}"}},"show":true,"glow":true}}]}}"#);
        let adv = advanced::Script::parse(json.as_bytes()).unwrap();
        assert!(adv.evaluate(&facts).glow, "advanced.json code {code}");

        let plugy = format!("Show\n Code {code}\n Glow True");
        let pf = plugy::Filter::parse(plugy.as_bytes()).unwrap();
        assert!(pf.evaluate(&facts).is_some_and(|o| o.glow), "PlugY code {code}");

        let bh = format!("ItemDisplay[{code}]: %NAME%%GLOW%");
        let bf = bh::Filter::parse(bh.as_bytes()).unwrap();
        assert!(bf.evaluate(&facts).is_some_and(|o| o.glow), "BH code {code}");
    }
}
