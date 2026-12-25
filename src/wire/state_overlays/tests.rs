//! The classic state overlay rule on AUTHORED rows (module notes), then the installed states.txt / overlay.txt and one
//! session path through `Wire::on_frame` (`D2R_GAME_FILES`, required). No game data is stored here.

use d2_gs::unit_states::StateMessage;

use super::*;
use crate::wire::state_cues::{Known, StateCues, StateRow, StateRows};
use crate::wire::Wire;
use crate::world::ClientWorld;

fn cols(aura: bool, cast: Option<&str>, holds: &[&str], removal: Option<&str>) -> OverlayColumns {
    OverlayColumns { aura, no_overlays: false, cast: cast.map(Into::into), holds: holds.iter().map(|h| h.to_string()).collect(), removal: removal.map(Into::into), repurposed: false }
}

/// AUTHORED rows: 0 none, 1 an aura state (cast + front/back), 2 a second aura (no cast), 3 a curse (cast + hold,
/// notondead), 4 `nooverlays`, 5 a state with a removal overlay only.
fn rows() -> StateRows {
    let row = |name: &str, overlay: OverlayColumns, not_on_dead| StateRow { name: name.into(), not_on_dead, overlay, ..Default::default() };
    StateRows(vec![
        row("none", OverlayColumns::default(), false),
        row("aura", cols(true, Some("auracast"), &["front", "back"], None), false),
        row("aura2", cols(true, None, &["ring"], None), false),
        row("curse", cols(false, Some("hit"), &["curse"], None), true),
        row("tiers", OverlayColumns { no_overlays: true, ..cols(false, None, &["front"], None) }, false),
        row("gone", cols(false, None, &[], Some("poof")), false),
    ])
}

#[test]
fn wire_state_overlays_classic_rule_on_authored_rows() {
    let rows = rows();
    let mut c = StateCues::default();
    let unit = (1u8, 5u32);
    let set = |state| StateMessage::Set { unit_type: 1, unit_id: 5, state, stats: Vec::new() };
    let off = |state| StateMessage::Off { unit_type: 1, unit_id: 5, state };
    let s = |state: u16, cast: Option<&str>, holds: &[&str], linked| StateOverlay::Set {
        unit,
        state,
        cast: cast.map(Into::into),
        holds: holds.iter().map(|h| h.to_string()).collect(),
        linked,
    };
    // An aura: cast then front/back, linked. A refresh queues the rule again (classic: every set).
    c.apply(&set(1), Known::Alive, Some(&rows), true);
    c.apply(&set(1), Known::Alive, Some(&rows), true);
    // A second aura on the unit: its own holds; the first aura's cast is dropped while another aura is held.
    c.apply(&set(2), Known::Alive, Some(&rows), true);
    c.apply(&set(1), Known::Alive, Some(&rows), true);
    assert_eq!(
        std::mem::take(&mut c.overlays),
        [s(1, Some("auracast"), &["front", "back"], true), s(1, Some("auracast"), &["front", "back"], true), s(2, None, &["ring"], true), s(1, None, &["front", "back"], true)]
    );
    // A curse: cast + hold, unlinked. nooverlays: nothing. The removal overlay plays at the off, had or not.
    c.apply(&set(3), Known::Alive, Some(&rows), true);
    c.apply(&set(4), Known::Alive, Some(&rows), true);
    c.apply(&off(5), Known::Alive, Some(&rows), true);
    c.apply(&off(3), Known::Alive, Some(&rows), true);
    assert_eq!(
        std::mem::take(&mut c.overlays),
        [
            s(3, Some("hit"), &["curse"], false),
            StateOverlay::Off { unit, state: 5, removal: Some("poof".into()), ends: vec![] },
            StateOverlay::Off { unit, state: 3, removal: None, ends: vec!["curse".into()] },
        ]
    );
    // notondead on a dead unit: the bit only, no overlay; monstats2 noOvly: none; unknown unit: none.
    c.apply(&StateMessage::On { unit_type: 1, unit_id: 6, state: 3 }, Known::Dead, Some(&rows), true);
    c.apply_with(&StateMessage::On { unit_type: 1, unit_id: 7, state: 1 }, Known::Alive, true, Some(&rows), true);
    c.apply(&StateMessage::On { unit_type: 1, unit_id: 8, state: 1 }, Known::No, Some(&rows), true);
    assert!(c.overlays.is_empty());
    assert!(c.units[&(1, 6)].contains(&3), "the dead unit keeps the bit");
    // Removal ends the overlays of a unit that got cues; an act load ends all.
    c.on_removed(1, 5);
    c.on_removed(1, 6);
    c.on_removed(1, 7);
    assert_eq!(std::mem::take(&mut c.overlays), [StateOverlay::Clear { unit }]);
    c.apply(&set(2), Known::Alive, Some(&rows), true);
    c.overlays.clear();
    c.reset_act();
    c.reset_act();
    assert_eq!(c.overlays, [StateOverlay::ClearAll]);
    // The off switch: no cues, the facts stay.
    let mut q = StateCues::default();
    q.overlays_off = true;
    assert!(q.apply(&set(1), Known::Alive, Some(&rows), true));
    assert!(q.overlays.is_empty() && q.units[&unit].contains(&1));
}

/// A mod's row that takes over the number of a state with its own function draws its own columns.
#[test]
fn a_repurposed_state_number_follows_its_row() {
    let row = |name: &str| {
        let table = d2r_audio::tables::Tsv::parse(format!("state\tcastoverlay\toverlay1\tremoverlay\tnooverlays\n{name}\tflash\tring\tpoof\t1\n").as_bytes());
        OverlayColumns::read(&table, 14, &table.rows[0])
    };
    let unit = (0u8, 1u32);
    assert!(!row("bonearmor").repurposed);
    let own = row("modstate");
    assert!(own.repurposed);
    assert!(own_state_function(14, Some(&row("bonearmor"))) && own_state_function(14, None));
    assert!(!own_state_function(14, Some(&own)), "its loop waits for its cast like any other state");
    assert_eq!(on_set(unit, 14, &own, false), None, "its own nooverlays applies");
    let shown = OverlayColumns { no_overlays: false, ..own };
    assert_eq!(on_set_for_rules(unit, 14, &shown, false, None, true),
        [StateOverlay::Set { unit, state: 14, cast: Some("flash".into()), holds: vec!["ring".into()], linked: false }]);
    assert_eq!(on_off(unit, 14, &shown), Some(StateOverlay::Off { unit, state: 14, removal: Some("poof".into()), ends: vec!["ring".into()] }));
}

#[test]
fn wire_state_overlays_resolve_one_of_n_and_folders() {
    // AUTHORED overlay.txt: row 1 has two 1ofN rows (1, 2).
    let txt = "overlay\t*ID\tCharacter\t1ofN\nnull\t0\tcommon\t1\nhit\t1\tcommon\t2\nhit2\t2\tcommon\t1\nfront\t3\tpaladin\t1\n";
    let rows = OverlayRows::parse(txt.as_bytes()).unwrap();
    let r = |id: u16, name: &str, folder: &str| OverlayRef { id, name: name.into(), path: format!("data/hd/overlays/{folder}/{name}.json") };
    assert_eq!(rows.pick("hit", 4), Some(r(1, "hit", "common")), "even unit: the base row");
    assert_eq!(rows.pick("HIT", 5), Some(r(2, "hit2", "common")), "odd unit: the second 1ofN row, names case-blind");
    assert_eq!(rows.all_of("hit"), [r(1, "hit", "common"), r(2, "hit2", "common")]);
    let mut missing = BTreeSet::new();
    let cue = StateOverlay::Set { unit: (1, 4), state: 9, cast: Some("hit".into()), holds: vec!["front".into(), "nope".into()], linked: false };
    assert_eq!(
        rows.resolve(&cue, &mut missing),
        StateOverlayCue::Set { unit: (1, 4), state: 9, cast: Some(r(1, "hit", "common")), holds: vec![r(3, "front", "paladin")], linked: false }
    );
    assert_eq!(missing.into_iter().collect::<Vec<_>>(), ["nope"]);
    let off = StateOverlay::Off { unit: (1, 4), state: 9, removal: None, ends: vec!["hit".into()] };
    assert_eq!(rows.resolve(&off, &mut BTreeSet::new()), StateOverlayCue::Off { unit: (1, 4), state: 9, removal: None, ends: vec![r(1, "hit", "common"), r(2, "hit2", "common")] });
    // monstats2 noOvly reaches monstats rows through MonStatsEx.
    let m = "Id\tMonStatsEx\nskeleton1\tskeleton1\nbonewall\tbonewall\n";
    let m2 = "Id\tnoOvly\nskeleton1\t\nbonewall\t1\n";
    let no = NoOverlayMonsters::parse(m.as_bytes(), m2.as_bytes()).unwrap();
    assert!(no.has("BoneWall") && !no.has("skeleton1"));
}

#[test]
fn wire_state_overlays_installed_tables_and_the_session_path() {
    let files = d2r_assets::gamefiles::require();
    let states = StateRows::installed().expect("installed states.txt");
    let overlays = OverlayRows::installed().expect("installed overlay.txt");
    // Every overlay name of states.txt resolves in overlay.txt; count the HD definitions present by the folder rule.
    let mut names = BTreeSet::new();
    for r in &states.0 {
        names.extend(r.overlay.cast.iter().chain(&r.overlay.holds).chain(&r.overlay.removal).cloned());
    }
    let missing: Vec<_> = names.iter().filter(|n| overlays.id_of(n).is_none()).collect();
    let paths: Vec<_> = names.iter().flat_map(|n| overlays.all_of(n)).collect();
    let absent: Vec<_> = paths.iter().filter(|r| !files.contains(&r.path)).map(|r| r.path.clone()).collect();
    let aura = states.0.iter().filter(|r| r.overlay.aura && !r.overlay.holds.is_empty()).count();
    eprintln!(
        "states.txt overlays: {} names, {} not in overlay.txt {missing:?}; {} rows, {} HD definitions absent {absent:?}; {aura} aura states with holds; {} nooverlays",
        names.len(),
        missing.len(),
        paths.len(),
        absent.len(),
        states.0.iter().filter(|r| r.overlay.no_overlays).count()
    );
    assert!(names.len() > 50 && missing.is_empty(), "every states.txt overlay is an overlay.txt row");
    assert!(absent.len() * 10 < paths.len(), "the folder rule finds most HD definitions");
    let no = NoOverlayMonsters::installed().expect("installed monstats / monstats2");
    eprintln!("noOvly monsters: {}", no.0.len());
    assert!(!no.0.is_empty());

    // The session path: the own player gets the installed Might aura (aura, front/back, no cast) and loses it.
    let might = states.0.iter().position(|r| r.name == "might").expect("might in states.txt") as u8;
    let mut world = ClientWorld::new("CapDuo");
    world.player_id = Some(1);
    let facts = crate::wire::Facts { world: &world, now_ms: 0 };
    let mut wire = Wire::new();
    let frame = |op: u8, id: u32| [&[op, 0][..], &id.to_le_bytes(), &[might]].concat();
    wire.on_frame(&frame(0xA7, 1), &facts);
    wire.on_frame(&frame(0xA9, 1), &facts);
    let cues = wire.take_state_overlays();
    eprintln!("Might cues: {cues:?}");
    let [StateOverlayCue::Set { cast: None, holds, linked: true, .. }, StateOverlayCue::Off { ends, .. }] = cues.as_slice() else {
        panic!("one linked set and one off: {cues:?}");
    };
    assert_eq!(holds.len(), 2, "front and back");
    assert_eq!(ends, holds);
    assert!(holds.iter().all(|h| h.path.starts_with("data/hd/overlays/")));

    // Bone Armor (state 14) has nooverlays=1 in states.txt (classic setfunc 6), yet must emit bonearmor_cast (140) and bonearmor_front (141).
    let bone_armor = states.0.iter().position(|r| r.name == "bonearmor").expect("bonearmor in states.txt") as u8;
    assert_eq!(bone_armor, 14);
    let ba_frame = |op: u8, id: u32| [&[op, 0][..], &id.to_le_bytes(), &[bone_armor]].concat();
    wire.on_frame(&ba_frame(0xA7, 1), &facts);
    wire.on_frame(&ba_frame(0xA9, 1), &facts);
    let ba_cues = wire.take_state_overlays();
    let [StateOverlayCue::Set { cast: Some(cast), holds, .. }, StateOverlayCue::Off { ends, .. }] = ba_cues.as_slice() else {
        panic!("expected Bone Armor set+off: {ba_cues:?}");
    };
    assert_eq!(cast.id, 140);
    assert!(holds.iter().any(|h| h.id == 141), "bonearmor_front hold: {holds:?}");
    assert!(ends.iter().any(|h| h.id == 141), "bonearmor_front end: {ends:?}");

    // Verify progressive charge-up orbs (122..=127), Venom (31), Cloak (156), Stun (21),
    // and check EVERY OVERLAY_ASSETS and HOLDS entry against installed overlay.txt!
    let mut cues_ma = StateCues::default();
    for (state, stat_id, ids) in [
        (122u16, 318u16, [230u16, 231, 232]),
        (123, 319, [233, 234, 235]),
        (124, 320, [236, 237, 238]),
        (125, 321, [239, 240, 241]),
        (126, 322, [244, 245, 246]),
        (127, 323, [249, 250, 251]),
    ] {
        for charge in 1..=3i32 {
            let msg = StateMessage::Set {
                unit_type: 0,
                unit_id: 1,
                state,
                stats: vec![d2_gs::unit_states::StateStat { stat: stat_id, param: 0, value: charge }],
            };
            cues_ma.apply(&msg, Known::Alive, Some(states), false);
            let raw = std::mem::take(&mut cues_ma.overlays);
            let mut missing = BTreeSet::new();
            let resolved: Vec<_> = raw.iter().map(|c| overlays.resolve(c, &mut missing)).collect();
            assert!(missing.is_empty(), "state {state} charge {charge} missing overlays: {missing:?}");
            let expected_id = ids[(charge - 1) as usize];
            assert!(
                resolved.iter().any(|c| matches!(c, StateOverlayCue::Set { holds, .. } if holds.iter().any(|h| h.id == expected_id))),
                "state {state} charge {charge} expected hold id {expected_id}, got {resolved:?}"
            );
        }
    }
    // Check Venom (state 31) resolves to venomclaws (258)
    cues_ma.apply(&StateMessage::Set { unit_type: 0, unit_id: 1, state: 31, stats: Vec::new() }, Known::Alive, Some(states), false);
    let venom_raw = std::mem::take(&mut cues_ma.overlays);
    let mut missing = BTreeSet::new();
    let venom_resolved: Vec<_> = venom_raw.iter().map(|c| overlays.resolve(c, &mut missing)).collect();
    assert!(missing.is_empty(), "venom missing: {missing:?}");
    assert!(
        venom_resolved.iter().any(|c| matches!(c, StateOverlayCue::Set { cast: Some(r), .. } if r.id == 258)),
        "venom expected cast 258, got {venom_resolved:?}"
    );
    // Paladin Redemption (state 99 `redeemed`) emits the corpse soul-rise `redemption_ghost.json` cue (0xFE01).
    let redeemed = on_set_with_stats((1, 19), 99, &OverlayColumns::default(), false, None);
    let redeemed_resolved: Vec<_> = redeemed.iter().map(|c| overlays.resolve(c, &mut BTreeSet::new())).collect();
    assert!(
        redeemed_resolved.iter().any(|c| matches!(
            c,
            StateOverlayCue::Set { cast: Some(r), .. }
                if r.id == 0xFE01 && r.name == "redemption" && r.path == "data/hd/missiles/redemption_ghost.json"
        )),
        "redeemed state 99 expected 0xFE01 redemption_ghost, got {redeemed_resolved:?}"
    );
    // Open Wounds (state 62), Maul (117) and Feral Rage (120) five-tier scaling,
    // Druid Werewolf (139) / Werebear (140) morph into/undo, and Druid Spirit auras (147..149).
    {
        // P6 Open Wounds (state 62) -> holds 0xFE02 blood1 on Set and ends 0xFE02 on Off.
        let mut ow_cues = StateCues::default();
        ow_cues.apply(&StateMessage::Set { unit_type: 1, unit_id: 77, state: 62, stats: Vec::new() }, Known::Alive, Some(states), false);
        let ow_set: Vec<_> = std::mem::take(&mut ow_cues.overlays)
            .iter()
            .map(|c| overlays.resolve(c, &mut BTreeSet::new()))
            .collect();
        assert!(
            ow_set.iter().any(|c| matches!(
                c,
                StateOverlayCue::Set { holds, .. }
                    if holds.iter().any(|h| h.id == 0xFE02 && h.name == "blood1" && h.path == "data/hd/missiles/blood_small_01.json")
            )),
            "Open Wounds state 62 expected hold 0xFE02 blood1, got {ow_set:?}"
        );
        ow_cues.apply(&StateMessage::Off { unit_type: 1, unit_id: 77, state: 62 }, Known::Alive, Some(states), false);
        let ow_end: Vec<_> = std::mem::take(&mut ow_cues.overlays)
            .iter()
            .map(|c| overlays.resolve(c, &mut BTreeSet::new()))
            .collect();
        assert!(
            ow_end.iter().any(|c| matches!(c, StateOverlayCue::Off { ends, .. } if ends.iter().any(|e| e.id == 0xFE02))),
            "Open Wounds state 62 end expected ends 0xFE02, got {ow_end:?}"
        );

        // Druid Maul (117) & Feral Rage (120) 5-tier orbiting balls via confirmed StateStats.
        // The expected overlay ids come from the installed overlay.txt by name (the game path resolves the
        // tier names the same way). The former fixed 215..224 did not match the installed table (maul1 is 260). The
        // cue carries the row's declared `*ID` (`all_of` / `named_at`), not its row position (`id_of`, 261 for maul1).
        let tier_ids = |names: [&str; 5]| {
            names.map(|n| overlays.all_of(n).first().map(|r| r.id).unwrap_or_else(|| panic!("overlay.txt has no {n}")))
        };
        let mut druid_cues = StateCues::default();
        for (state, stat_id, ids) in [
            (117u16, 318u16, tier_ids(["maul1", "maul2", "maul3", "maul4", "maul5"])),
            (120u16, 319u16, tier_ids(["feralrage1", "feralrage2", "feralrage3", "feralrage4", "feralrage5"])),
        ] {
            for tier in 1..=5i32 {
                let msg = StateMessage::Set {
                    unit_type: 0,
                    unit_id: 5,
                    state,
                    stats: vec![d2_gs::unit_states::StateStat { stat: stat_id, param: 0, value: tier }],
                };
                druid_cues.apply(&msg, Known::Alive, Some(states), false);
                let mut missing = BTreeSet::new();
                let resolved: Vec<_> = std::mem::take(&mut druid_cues.overlays)
                    .iter()
                    .map(|c| overlays.resolve(c, &mut missing))
                    .collect();
                assert!(missing.is_empty(), "druid state {state} tier {tier} missing: {missing:?}");
                let want = ids[(tier - 1) as usize];
                assert!(
                    resolved.iter().any(|c| matches!(c, StateOverlayCue::Set { holds, .. } if holds.iter().any(|h| h.id == want))),
                    "druid state {state} tier {tier} expected hold {want}, got {resolved:?}"
                );
            }
        }

        // Druid Werewolf (139) -> wolf_into (198) / wolf_undo (199); Werebear (140) -> bear_into (200) / bear_undo (201).
        for (state, into_id, undo_id) in [(139u16, 198u16, 199u16), (140u16, 200u16, 201u16)] {
            let mut m = StateCues::default();
            m.apply(&StateMessage::Set { unit_type: 0, unit_id: 9, state, stats: Vec::new() }, Known::Alive, Some(states), false);
            let set_res: Vec<_> = std::mem::take(&mut m.overlays).iter().map(|c| overlays.resolve(c, &mut BTreeSet::new())).collect();
            assert!(
                set_res.iter().any(|c| matches!(c, StateOverlayCue::Set { cast: Some(r), .. } if r.id == into_id)),
                "morph state {state} expected cast {into_id}, got {set_res:?}"
            );
            m.apply(&StateMessage::Off { unit_type: 0, unit_id: 9, state }, Known::Alive, Some(states), false);
            let end_res: Vec<_> = std::mem::take(&mut m.overlays).iter().map(|c| overlays.resolve(c, &mut BTreeSet::new())).collect();
            assert!(
                end_res.iter().any(|c| matches!(c, StateOverlayCue::Off { removal: Some(r), .. } if r.id == undo_id)),
                "morph state {state} expected removal {undo_id}, got {end_res:?}"
            );
        }

        // Druid Spirit auras (147 barbs -> 254, 148 wolverine -> 255, 149 oaksage -> 205), Stun (21 -> 148), Poison (2 -> 274).
        for (state, hold_id) in [(147u16, 254u16), (148, 255), (149, 205), (21, 148)] {
            let mut s = StateCues::default();
            s.apply(&StateMessage::Set { unit_type: 0, unit_id: 11, state, stats: Vec::new() }, Known::Alive, Some(states), false);
            let res: Vec<_> = std::mem::take(&mut s.overlays).iter().map(|c| overlays.resolve(c, &mut BTreeSet::new())).collect();
            assert!(
                res.iter().any(|c| matches!(c, StateOverlayCue::Set { holds, .. } if holds.iter().any(|h| h.id == hold_id))),
                "state {state} expected hold {hold_id}, got {res:?}"
            );
        }
        let mut p = StateCues::default();
        p.apply(&StateMessage::Set { unit_type: 1, unit_id: 12, state: 2, stats: Vec::new() }, Known::Alive, Some(states), false);
        let p_res: Vec<_> = std::mem::take(&mut p.overlays).iter().map(|c| overlays.resolve(c, &mut BTreeSet::new())).collect();
        assert!(
            p_res.iter().any(|c| matches!(c, StateOverlayCue::Set { cast: Some(r), .. } if r.id == 274)),
            "poison state 2 expected cast poisonhit 274, got {p_res:?}"
        );
    }

    // Verify overlay.txt folder match for every OVERLAY_ASSETS and HOLDS row (except missile-sourced REDEEMED_GHOST_ID / OPEN_WOUNDS_BLOOD_ID)!
    #[cfg(feature = "world")]
    {
        let mut mismatches = Vec::new();
        for a in d2r_render::world_frame::unit_overlay::OVERLAY_ASSETS
            .iter()
            .chain(d2r_render::world_frame::unit_overlay::HOLDS.iter())
        {
            if matches!(
                a.id,
                d2r_render::world_frame::unit_overlay::REDEEMED_GHOST_ID
                    | d2r_render::world_frame::unit_overlay::OPEN_WOUNDS_BLOOD_ID
            ) {
                continue;
            }
            let Some(r) = overlays.pick(a.name, 0) else {
                mismatches.push(format!("{} ({}) not in overlay.txt", a.name, a.id));
                continue;
            };
            let folder = a.definition.rsplit_once('/').unwrap().0;
            let legacy = format!("{folder}/{}.json", a.name);
            let ok = a.id == r.id
                && a.name.eq_ignore_ascii_case(&r.name)
                && (a.definition.eq_ignore_ascii_case(&r.path) || r.path.eq_ignore_ascii_case(&legacy));
            if !ok {
                mismatches.push(format!("id={} name={} def={} vs overlay.txt id={} name={} path={}", a.id, a.name, a.definition, r.id, r.name, r.path));
            }
        }
        assert!(mismatches.is_empty(), "overlay.txt vs OVERLAY_ASSETS/HOLDS mismatches:\n{}", mismatches.join("\n"));
    }
}

#[test]
fn mosaic_confirmed_refresh_spend_switch_and_expiry() {
    use crate::wire::Facts;
    use d2_gs::d2gs::WorldEvent;
    use d2_gs::d2gs_messages::{ServerMessage, s2c::QueueSkillEvent};
    use d2_gs::unit_states::StateStat;

    let mut world = ClientWorld::new("Kicks");
    world.player_id = Some(8);
    world.hud.class = Some(6);
    let mut wire = Wire::new();
    let mut rows = StateRows(vec![StateRow::default(); 128]);
    let unit = (0, 8);
    let mut now_ms = 0;
    for (state, stat, skill, prefix) in [
        (122u16, 318, 254, "progressive_damage"), (123, 319, 265, "progressive_steal"),
        (124, 320, 280, "progressive_other"), (125, 321, 259, "progressive_fire"),
        (126, 322, 274, "progressive_cold"), (127, 323, 269, "progressive_lightning"),
    ] {
        let row = &mut rows.0[usize::from(state)];
        row.on = Some("charge".into());
        row.overlay.no_overlays = true;
        let tiers = [1, 2, 3].map(|n| format!("{prefix}_{n}"));
        // The same server sequence can retain a tier or spend it. Neither the
        // selected finisher nor time since the last packet decides which.
        for (index, tier) in [3, 3, 2, 1].into_iter().enumerate() {
            let stats = vec![StateStat { stat, param: 0, value: tier }];
            let msg = if index == 0 {
                StateMessage::All { unit_type: 0, unit_id: 8, states: vec![(state, Some(stats.clone()))] }
            } else {
                StateMessage::Set { unit_type: 0, unit_id: 8, state, stats: stats.clone() }
            };
            wire.states.apply(&msg, Known::Alive, Some(&rows), true);
            let cues = std::mem::take(&mut wire.states.overlays);
            let cols = &rows.row(state).unwrap().overlay;
            assert_eq!(cues, on_set_for_rules(unit, state, cols, false, Some(&stats), true));
            let active = &tiers[tier as usize - 1];
            let ends = tiers.iter().filter(|name| *name != active).cloned().collect();
            assert_eq!(cues, [
                StateOverlay::Off { unit, state, removal: None, ends },
                StateOverlay::Set { unit, state, cast: None, holds: vec![active.clone()], linked: false },
            ]);
            assert_eq!(std::mem::take(&mut wire.states.sounds).len(), usize::from(index == 0));
            let release = WorldEvent::Message(ServerMessage::QueueSkillEvent(QueueSkillEvent {
                skill, param: tier as u8, unit_id: 8, target_type: 1, target_id: 7, ..Default::default()
            }));
            wire.on_world(&release, &[], &Facts { world: &world, now_ms });
            assert!(wire.states.overlays.is_empty() && wire.states.units[&unit].contains(&state));
            for skill in [skill, 255, 260, 270, 275, 0] {
                let event = WorldEvent::SkillSelected { unit_type: 0, id: 8, hand: 0, skill, source: u32::MAX };
                world.apply(&event);
                now_ms += 10_000;
                wire.on_world(&event, &[], &Facts { world: &world, now_ms });
                assert_eq!(world.hud.right_skill, Some(skill));
                assert!(wire.states.units[&unit].contains(&state));
                assert!(wire.states.overlays.is_empty() && wire.states.sounds.is_empty());
            }
        }
        let off = StateMessage::Off { unit_type: 0, unit_id: 8, state };
        assert!(wire.states.apply(&off, Known::Alive, Some(&rows), true));
        assert!(!wire.states.units.contains_key(&unit));
        assert_eq!(std::mem::take(&mut wire.states.overlays), [
            StateOverlay::Off { unit, state, removal: None, ends: tiers.to_vec() },
        ]);
    }
}

#[test]
fn mosaic_expiring_a_retained_stack_leaves_other_charges_intact() {
    use d2_gs::unit_states::StateStat;

    let rows = StateRows(vec![StateRow::default(); 128]);
    let mut cues = StateCues::default();
    let tiger = StateStat { stat: 318, param: 0, value: 3 };
    let phoenix = StateStat { stat: 320, param: 0, value: 2 };
    let snapshot = StateMessage::All {
        unit_type: 0, unit_id: 8, states: vec![(122, Some(vec![tiger])), (124, Some(vec![phoenix]))],
    };
    let refresh = StateMessage::Set { unit_type: 0, unit_id: 8, state: 122, stats: vec![tiger] };
    let expiry = StateMessage::Off { unit_type: 0, unit_id: 8, state: 122 };
    cues.apply(&snapshot, Known::Alive, Some(&rows), false);
    cues.apply(&refresh, Known::Alive, Some(&rows), false);
    cues.overlays.clear();
    cues.apply(&expiry, Known::Alive, Some(&rows), false);
    assert_eq!(cues.units[&(0, 8)], BTreeSet::from([124]));
    assert_eq!(cues.overlays, [StateOverlay::Off {
        unit: (0, 8), state: 122, removal: None,
        ends: (1..=3).map(|t| format!("progressive_damage_{t}")).collect(),
    }]);
}

#[test]
fn mosaic_retained_tiers_are_scoped_to_player_and_act() {
    use d2_gs::unit_states::StateStat;

    let mut rows = StateRows(vec![StateRow::default(); 128]);
    rows.0[122].on = Some("charge".into());
    let mut cues = StateCues::default();
    let set = |unit_id, value| StateMessage::Set {
        unit_type: 0, unit_id, state: 122, stats: vec![StateStat { stat: 318, param: 0, value }],
    };
    // Valid tiers agree in both rulesets. Exercise the native decision explicitly
    // without changing the library test process's global rules.
    for (id, tier, first) in [(8, 3, true), (9, 2, true), (8, 3, false), (9, 1, false)] {
        let message = set(id, tier);
        let StateMessage::Set { stats, .. } = &message else { unreachable!() };
        assert_eq!(cues.apply(&message, Known::Alive, Some(&rows), true), first);
        let emitted = std::mem::take(&mut cues.overlays);
        assert_eq!(emitted, on_set_for_rules((0, id), 122, &rows.0[122].overlay, false, Some(stats), true));
        assert!(matches!(emitted.as_slice(), [StateOverlay::Off { .. }, StateOverlay::Set { unit, holds, .. }]
            if *unit == (0, id) && holds.as_slice() == [format!("progressive_damage_{tier}")]));
        assert_eq!(std::mem::take(&mut cues.sounds).len(), usize::from(first));
    }
    assert!(cues.on_removed(0, 8));
    assert!(!cues.on_removed(0, 8));
    assert_eq!(std::mem::take(&mut cues.overlays), [StateOverlay::Clear { unit: (0, 8) }]);
    assert!(!cues.apply(&set(8, 3), Known::No, Some(&rows), true));
    assert!(!cues.units.contains_key(&(0, 8)));
    assert_eq!(cues.units[&(0, 9)], BTreeSet::from([122]));
    assert!(cues.overlays.is_empty() && cues.sounds.is_empty());

    cues.reset_act();
    cues.reset_act();
    assert!(cues.units.is_empty());
    assert_eq!(std::mem::take(&mut cues.overlays), [StateOverlay::ClearAll]);
    assert!(cues.apply(&set(9, 1), Known::Alive, Some(&rows), true));
    assert_eq!(cues.sounds, ["charge"]);
}

#[test]
fn mosaic_missing_or_ambiguous_tiers_cut_only_the_native_hold() {
    use d2_gs::unit_states::StateStat;

    let unit = (0, 8);
    let cols = OverlayColumns { no_overlays: true, removal: Some("expiry".into()), ..Default::default() };
    let count = StateStat { stat: 318, param: 0, value: 2 };
    for (stats, classic) in [
        (None, 1),
        (Some(vec![]), 1),
        (Some(vec![StateStat { stat: 319, ..count }]), 1),
        (Some(vec![StateStat { param: 1, ..count }]), 2),
        (Some(vec![StateStat { value: 0, ..count }]), 1),
        (Some(vec![StateStat { value: 4, ..count }]), 3),
        (Some(vec![count, StateStat { value: 3, ..count }]), 2),
    ] {
        let cues = |native| on_set_for_rules(unit, 122, &cols, false, stats.as_deref(), native);
        let ends = (1..=3).map(|t| format!("progressive_damage_{t}")).collect();
        assert_eq!(cues(true), [StateOverlay::Off { unit, state: 122, removal: None, ends }]);
        let legacy = cues(false);
        assert!(matches!(&legacy[..], [StateOverlay::Off { .. }, StateOverlay::Set { holds, .. }]
            if holds.as_slice() == [format!("progressive_damage_{classic}")]));
    }
}
