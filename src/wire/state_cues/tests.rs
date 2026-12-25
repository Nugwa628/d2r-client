//! The classic state cue rules on AUTHORED rows (module notes), then the installed states.txt and one session path
//! through `Wire::on_frame` (`D2R_GAME_FILES`, required). No game data is stored here.

use d2_gs::unit_states::StateMessage;

use super::*;
use crate::wire::Wire;
use crate::world::ClientWorld;

fn row(name: &str, on: Option<&str>, off: Option<&str>, not_on_dead: bool) -> StateRow {
    StateRow {
        name: name.into(),
        on: on.map(Into::into),
        off: off.map(Into::into),
        not_on_dead,
        ..Default::default()
    }
}

/// AUTHORED rows: 0 none, 1 an aura-like state with both cues, 2 a `notondead` state with an onsound.
fn rows() -> StateRows {
    StateRows(vec![row("none", None, None, false), row("aura", Some("aura_on"), Some("aura_off"), false), row("chill", Some("chill_on"), None, true)])
}

#[test]
fn wire_state_cues_classic_rule_on_authored_rows() {
    let rows = rows();
    let mut c = StateCues::default();
    let (on, off) = (|state| StateMessage::On { unit_type: 1, unit_id: 5, state }, |state| StateMessage::Off { unit_type: 1, unit_id: 5, state });
    let set = |state| StateMessage::Set { unit_type: 1, unit_id: 5, state, stats: Vec::new() };
    // Enable: onsound once; a refresh (0xA8 / 0xA7 / 0xAA again) is silent.
    assert!(c.apply(&set(1), Known::Alive, Some(&rows), true));
    assert!(!c.apply(&on(1), Known::Alive, Some(&rows), true));
    assert!(!c.apply(&StateMessage::All { unit_type: 1, unit_id: 5, states: vec![(1, None)] }, Known::Alive, Some(&rows), true));
    assert_eq!(c.sounds, ["aura_on"]);
    // Off: offsound once; a second off is silent. Enable again: onsound again.
    assert!(c.apply(&off(1), Known::Alive, Some(&rows), true));
    assert!(!c.apply(&off(1), Known::Alive, Some(&rows), true));
    c.apply(&set(1), Known::Alive, Some(&rows), true);
    assert_eq!(std::mem::take(&mut c.sounds), ["aura_on", "aura_off", "aura_on"]);
    // 0xAA sets every listed state and turns none off.
    c.apply(&StateMessage::All { unit_type: 1, unit_id: 5, states: vec![(0, None), (2, Some(Vec::new()))] }, Known::Alive, Some(&rows), true);
    assert_eq!(c.units[&(1, 5)].iter().copied().collect::<Vec<_>>(), [0, 1, 2]);
    assert_eq!(std::mem::take(&mut c.sounds), ["chill_on"]);
    // notondead on a dead unit: the state is set, silently. Another state still sounds on a dead unit.
    let mut d = StateCues::default();
    assert!(d.apply(&StateMessage::On { unit_type: 1, unit_id: 6, state: 2 }, Known::Dead, Some(&rows), true));
    d.apply(&StateMessage::On { unit_type: 1, unit_id: 6, state: 1 }, Known::Dead, Some(&rows), true);
    assert_eq!(d.sounds, ["aura_on"]);
    // An unknown unit: nothing stored, nothing heard. A state id past the table: nothing at all.
    assert!(!d.apply(&StateMessage::On { unit_type: 1, unit_id: 7, state: 1 }, Known::No, Some(&rows), true));
    assert!(!d.apply(&StateMessage::On { unit_type: 1, unit_id: 6, state: 3 }, Known::Alive, Some(&rows), true));
    assert!(!d.apply(&StateMessage::Off { unit_type: 1, unit_id: 6, state: 3 }, Known::Alive, Some(&rows), true));
    assert_eq!((d.dropped, d.units.contains_key(&(1, 7)), d.units[&(1, 6)].contains(&3)), (1, false, false));
    // The off switch keeps the facts; without states.txt the facts stay and nothing sounds.
    let mut q = StateCues::default();
    assert!(q.apply(&set(1), Known::Alive, Some(&rows), false) && q.apply(&set(9), Known::Alive, None, true));
    assert!(q.sounds.is_empty() && q.units[&(1, 5)].len() == 2);
    // Removal and act load drop the sets without cues.
    assert!(q.on_removed(1, 5) && !q.on_removed(1, 5));
    c.reset_act();
    assert!(c.units.is_empty() && q.sounds.is_empty());
}

#[test]
fn wire_state_cues_installed_states_and_the_session_path() {
    let _files = d2r_assets::gamefiles::require();
    let rows = StateRows::installed().expect("installed states.txt");
    // Log installed values without storing them in the source.
    let cued: Vec<_> = rows.0.iter().enumerate().filter(|(_, r)| r.on.is_some() || r.off.is_some()).collect();
    eprintln!("states.txt: {} rows, {} with cues, {} notondead", rows.0.len(), cued.len(), rows.0.iter().filter(|r| r.not_on_dead).count());
    for (id, r) in &cued {
        eprintln!("  state {id} {}: on {:?} off {:?} notondead {}", r.name, r.on, r.off, r.not_on_dead);
    }
    assert!(rows.0.len() > 100 && !cued.is_empty());
    assert_eq!(rows.row(0).map(|r| r.name.as_str()), Some("none"), "row 0 is the state id 0");

    // The session path: the own player enters and leaves the first cued state with an onsound; a stranger is dropped.
    let (state, row) = cued.iter().find(|(_, r)| r.on.is_some()).map(|(i, r)| (*i as u16, r)).unwrap();
    let mut world = ClientWorld::new("CapDuo");
    world.player_id = Some(1);
    let facts = crate::wire::Facts { world: &world, now_ms: 0 };
    let mut wire = Wire::new();
    let frame = |op: u8, id: u32| [&[op, 0][..], &id.to_le_bytes(), &[state as u8]].concat();
    let before = wire.publish().revision;
    assert!(wire.on_frame(&frame(0xA7, 1), &facts).is_empty());
    wire.on_frame(&frame(0xA7, 1), &facts);
    wire.on_frame(&frame(0xA7, 2), &facts);
    let view = wire.publish();
    assert!(view.revision > before);
    assert_eq!(view.unit_states, [((0, 1), vec![state])]);
    let mut heard = row.on.iter().cloned().collect::<Vec<_>>();
    wire.on_frame(&frame(0xA9, 1), &facts);
    heard.extend(row.off.iter().cloned());
    if sounds_enabled() {
        assert_eq!(wire.take_sounds(), heard);
    }
    assert!(wire.publish().unit_states.is_empty());
    assert_eq!(wire.states.dropped, 1);
}

/// Only the local player's selected Paladin aura plays its activation cue. Auras received by or from a hireling
/// stay silent. Non-aura states keep the classic sound rule.
#[test]
fn aura_state_cue_plays_for_the_own_selected_aura_only() {
    let rows = rows();
    let mut c = StateCues::default();
    c.own_auras = Some(confirmed_auras::OwnCue { own: (0, 1), selected: [None, Some(1)], auras: vec![1, 3], aura_casters: Vec::new() });
    let set = |unit_type, state| StateMessage::Set { unit_type, unit_id: 1, state, stats: Vec::new() };
    // the hireling (monster 1) receives the hero's aura first: silent; the hero's own: the cue
    c.apply_with(&set(1, 1), Known::Alive, false, Some(&rows), true);
    c.apply_with(&set(0, 1), Known::Alive, false, Some(&rows), true);
    assert_eq!(std::mem::take(&mut c.sounds), ["aura_on"]);
    // another aura state on the hero, not selected (received from the hireling): silent; a non-aura state sounds
    c.own_auras = Some(confirmed_auras::OwnCue { own: (0, 1), selected: [None, Some(3)], auras: vec![1], aura_casters: Vec::new() });
    c.apply_with(&StateMessage::Off { unit_type: 0, unit_id: 1, state: 1 }, Known::Alive, false, Some(&rows), true);
    c.apply_with(&set(0, 1), Known::Alive, false, Some(&rows), true);
    c.apply_with(&set(0, 2), Known::Alive, false, Some(&rows), true);
    assert_eq!(c.sounds, ["aura_off", "chill_on"]);
}

/// An Aura Enchanted monster (monumod 30 `aura`) is the caster of its aura and plays the activation cue once when it
/// newly gets the state; its minions (no umod 30) only receive it and stay silent; a refresh is silent; the state
/// again after 0xA9 plays again.
#[test]
fn monster_aura_caster_plays_its_cue_once_receivers_silent() {
    let rows = rows();
    let mut c = StateCues::default();
    let casters = confirmed_auras::aura_casters([(7u32, &[30u8, 5][..]), (8, &[5][..]), (9, &[][..])].into_iter());
    assert_eq!(casters, [7]);
    c.own_auras = Some(confirmed_auras::OwnCue { own: (0, 1), selected: [None, None], auras: vec![1, 3], aura_casters: casters });
    let set = |unit_id, state| StateMessage::Set { unit_type: 1, unit_id, state, stats: Vec::new() };
    // the minions receive it first (silent), then the caster gets it (the cue), then a refresh (silent)
    c.apply_with(&set(8, 1), Known::Alive, false, Some(&rows), true);
    c.apply_with(&set(9, 1), Known::Alive, false, Some(&rows), true);
    c.apply_with(&set(7, 1), Known::Alive, false, Some(&rows), true);
    c.apply_with(&set(7, 1), Known::Alive, false, Some(&rows), true);
    assert_eq!(std::mem::take(&mut c.sounds), ["aura_on"]);
    // the aura ends and comes back on the caster: the cue again
    c.apply_with(&StateMessage::Off { unit_type: 1, unit_id: 7, state: 1 }, Known::Alive, false, Some(&rows), true);
    let _ = std::mem::take(&mut c.sounds);
    c.apply_with(&set(7, 1), Known::Alive, false, Some(&rows), true);
    assert_eq!(c.sounds, ["aura_on"]);
}

/// Every Paladin aura activation cue (including Meditation state 48) plays once on enable, stays silent
/// on periodic refresh, and plays again after switching away and re-enabling.
#[test]
fn paladin_aura_enable_refresh_switch_and_reenable() {
    let rows = rows();
    let mut c = StateCues::default();
    let set = |state| StateMessage::Set { unit_type: 0, unit_id: 1, state, stats: Vec::new() };
    let off = |state| StateMessage::Off { unit_type: 0, unit_id: 1, state };
    // Enable own aura 1 -> plays once.
    c.own_auras = Some(confirmed_auras::OwnCue { own: (0, 1), selected: [None, Some(1)], auras: vec![1, 3], aura_casters: Vec::new() });
    c.apply_with(&set(1), Known::Alive, false, Some(&rows), true);
    // Periodic server refresh while still active -> silent.
    c.apply_with(&set(1), Known::Alive, false, Some(&rows), true);
    assert_eq!(std::mem::take(&mut c.sounds), ["aura_on"]);
    // Switch away to aura 3 (off 1), then re-enable aura 1 -> plays again once!
    c.own_auras = Some(confirmed_auras::OwnCue { own: (0, 1), selected: [None, Some(3)], auras: vec![1, 3], aura_casters: Vec::new() });
    c.apply_with(&off(1), Known::Alive, false, Some(&rows), true);
    let _ = std::mem::take(&mut c.sounds);
    c.own_auras = Some(confirmed_auras::OwnCue { own: (0, 1), selected: [None, Some(1)], auras: vec![1, 3], aura_casters: Vec::new() });
    c.apply_with(&set(1), Known::Alive, false, Some(&rows), true);
    assert_eq!(c.sounds, ["aura_on"]);
}

/// Rapid switch away and back before 0xA9 clears a lingering aura replays once on re-select,
/// and a subsequent delayed 0xA9 + 0xA8 boundary while continuously selected must not double-play.
#[test]
fn paladin_aura_rapid_switch_back_and_delayed_off_does_not_double_play() {
    let mut list = vec![row("none", None, None, false); 50];
    list[40] = row("blessedaim", Some("paladin_aura_blessedaim"), None, false);
    list[41] = row("stamina", Some("paladin_aura_stamina"), None, false);
    list[46] = row("holyshock", Some("paladin_aura_holylight"), None, false);
    let rows = StateRows(list);
    let auras = vec![40u16, 41, 46];
    let own = |sel: Option<u16>| confirmed_auras::OwnCue {
        own: (0, 1),
        selected: [None, sel],
        auras: auras.clone(),
        aura_casters: Vec::new(),
    };
    let set = |state| StateMessage::Set { unit_type: 0, unit_id: 1, state, stats: Vec::new() };
    let off = |state| StateMessage::Off { unit_type: 0, unit_id: 1, state };
    let mut c = StateCues::default();
    for (state, expected, other) in [
        (40u16, "paladin_aura_blessedaim", 41u16),
        (41u16, "paladin_aura_stamina", 46u16),
        (46u16, "paladin_aura_holylight", 40u16),
    ] {
        // Initial enable -> plays once.
        c.sync_selected_aura(Some(own(Some(state))), Some(&rows), true);
        c.apply_with(&set(state), Known::Alive, false, Some(&rows), true);
        assert_eq!(std::mem::take(&mut c.sounds), [expected]);
        // Rapid switch away and back before server 0xA9 arrives -> replays once.
        c.sync_selected_aura(Some(own(Some(other))), Some(&rows), true);
        c.sync_selected_aura(Some(own(Some(state))), Some(&rows), true);
        assert_eq!(std::mem::take(&mut c.sounds), [expected]);
        // Delayed 0xA9 from the old pulse followed by a fresh 0xA8 while still selected -> silent.
        c.apply_with(&off(state), Known::Alive, false, Some(&rows), true);
        c.apply_with(&set(state), Known::Alive, false, Some(&rows), true);
        assert!(c.sounds.is_empty(), "state {state}: delayed 0xA9+0xA8 while selected must not double-play");
        // Clean leave before next aura.
        c.sync_selected_aura(Some(own(None)), Some(&rows), true);
        c.apply_with(&off(state), Known::Alive, false, Some(&rows), true);
        assert!(c.sounds.is_empty());
    }
}
