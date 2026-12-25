//! Exercise the live state, overlay and cast consumers together. A visual
//! refresh is not a second sound request. Skill starts and recipient debuffs
//! have separate ownership from the six caster states below.

use super::*;
use crate::wire::{
    Facts,
    state_cues::{StateCues, StateRows},
    state_overlays::{OVERLAY_TXT, OverlayRows, StateOverlayCue},
    unit_overlays::UnitOverlays,
};
use d2_gs::unit_states::StateMessage::{All, Off, On, Set};
use d2r_assets::item_catalog::CatalogFiles;
use d2r_audio::tables::{Bank, Tsv};
use std::collections::BTreeSet;

const ROUTES: [(u16, u32, u16); 6] = [
    (198, 385, 309), (200, 386, 309), (202, 389, 309),
    (206, 387, 297), (208, 381, 306), (221, 384, 325),
];

fn state_frame(s: &mut Session, cues: &mut StateCues, ms: u64, message: StateMessage) {
    let bytes = message.to_server_message(|_| None).unwrap().encode();
    s.receive(ms, WorldEvent::UnitState(bytes.clone()));
    let facts = Facts { world: &s.world, now_ms: ms };
    cues.on_frame(&bytes, &facts, |id| s.players.units.contains_key(&id), StateRows::installed(), true);
    assert_eq!((cues.dropped, cues.unreadable), (0, 0));
    assert!(cues.sounds.is_empty(), "{message:?} queued {:?}", cues.sounds);
}

fn baseline(unit_id: u32, states: &[u16]) -> StateMessage {
    All { unit_type: 0, unit_id, states: states.iter().map(|&id| (id, None)).collect() }
}

#[test]
fn warlock_overlay_audio_installed_routes_and_shared_ward_group() {
    let files = d2r_assets::gamefiles::require();
    let skills = Tsv::parse(&CatalogFiles::read(files, SKILLS_TXT).unwrap());
    let overlays = Tsv::parse(&CatalogFiles::read(files, OVERLAY_TXT).unwrap());
    let bank = Bank::load(&|path| CatalogFiles::read(files, path)).unwrap();
    let states = StateRows::installed().unwrap();
    let sounds = CastSounds::installed().unwrap();
    assert!(overlays.has("StartSound"));
    for (state, skill, id) in ROUTES {
        let row = states.row(state).unwrap();
        let k = skills.rows.iter().find(|r| skills.get(r, "*Id").parse::<u32>() == Ok(skill)).unwrap();
        assert_eq!(skills.get(k, "aurastate"), row.name.as_str());
        assert!(row.on.is_none() && row.off.is_none() && row.overlay.removal.is_none());
        let refs: Vec<_> = row.overlay.cast.iter().chain(&row.overlay.holds).collect();
        let o = overlays.rows.iter().find(|r| overlays.get(r, "*ID").parse::<u16>() == Ok(id)).unwrap();
        assert_eq!(refs.len(), 1);
        assert_eq!(refs[0].as_str(), overlays.get(o, "overlay"));
        let start = overlays.get(o, "StartSound");
        assert!(!overlays.has("StopSound") || overlays.get(o, "StopSound").is_empty());
        if state != 206 {
            assert!(start.is_empty(), "{state} now has an independent overlay sound");
            continue;
        }
        let cast = sounds.row(skill).unwrap();
        assert_eq!(cast.dosound.as_deref(), Some(start));
        let group = bank.resolve(start).unwrap();
        assert_ne!(bank.resolve(cast.stsound.as_deref().unwrap()).unwrap().base, group.base);
        assert_eq!(group.count, 3);
        for member in &bank.rows[group.base..group.base + group.count] {
            assert!(!member.is_2d && !member.looped && member.delay == 0 && member.volume_max > 0);
            assert!(member.paths().iter().any(|path| files.contains(path)));
        }
    }
}

#[test]
fn warlock_overlay_audio_state_and_direct_overlay_do_not_replay_cast_sounds() {
    let mut s = Session::new();
    s.receive(1, assign(1, "Listener", WARLOCK, 50));
    let overlays = OverlayRows::installed().unwrap();
    let mut direct = UnitOverlays::default();
    let mut cues = StateCues::default();
    for unit_id in [1u32, 2] {
        for (state, _, id) in ROUTES {
            let on = On { unit_type: 0, unit_id, state };
            let off = Off { unit_type: 0, unit_id, state };
            state_frame(&mut s, &mut cues, 10, on.clone());
            assert!(cues.units[&(0, unit_id)].contains(&state));
            let mut missing = BTreeSet::new();
            let cue = cues.overlays.iter().find(|c| matches!(c,
                crate::wire::state_overlays::StateOverlay::Set { unit, state: v, .. }
                    if *unit == (0, unit_id) && *v == state
            )).expect("state must reach the visual receiver");
            let StateOverlayCue::Set { cast, holds, .. } = overlays.resolve(cue, &mut missing) else {
                panic!("unexpected overlay kind");
            };
            assert!(missing.is_empty(), "{missing:?}");
            assert_eq!(cast.iter().chain(&holds).map(|o| o.id).collect::<Vec<_>>(), [id]);
            let frame = [&[0x11, 0][..], &unit_id.to_le_bytes(), &id.to_le_bytes()].concat();
            let facts = Facts { world: &s.world, now_ms: 10 };
            assert!(direct.on_frame(&frame, &facts, |peer| s.players.units.contains_key(&peer), Some(overlays.len())));
            assert!(direct.pending.pop().unwrap().sound.is_none());
            for message in [
                on.clone(), Set { unit_type: 0, unit_id, state, stats: vec![] },
                baseline(unit_id, &[state]), baseline(unit_id, &[]), off.clone(), off.clone(), on, off,
            ] {
                state_frame(&mut s, &mut cues, 10, message);
            }
            assert!(!cues.units.get(&(0, unit_id)).is_some_and(|set| set.contains(&state)));
            cues.overlays.clear();
        }
    }
    assert!(s.heard.is_empty());
}

#[test]
fn warlock_overlay_audio_one_remote_action_across_refresh_and_removal() {
    let mut s = Session::new();
    let mut cues = StateCues::default();
    let row = CastSounds::installed().unwrap().row(WARD).unwrap();
    let start = row.stsound.clone().unwrap();
    let action = row.dosound.clone().unwrap();
    let on = On { unit_type: 0, unit_id: 2, state: 206 };
    let refresh = Set { unit_type: 0, unit_id: 2, state: 206, stats: vec![] };
    s.receive(10, point_cast(2, WARD, false));
    s.receive(15, unit_cast(2, 0, false));
    state_frame(&mut s, &mut cues, 20, on.clone());
    state_frame(&mut s, &mut cues, 30, refresh.clone());
    s.receive(40, WorldEvent::Position { unit_type: 0, id: 2, position: Position { x: 59, y: 82 } });
    s.receive(50, WorldEvent::Position { unit_type: 0, id: 1, position: Position { x: 47, y: 79 } });
    s.step(329, None);
    assert_eq!(s.heard, [(start.clone(), [55., 80.], [50., 80.])]);
    s.step(330, None);
    state_frame(&mut s, &mut cues, 340, refresh);
    state_frame(&mut s, &mut cues, 350, baseline(2, &[206]));
    state_frame(&mut s, &mut cues, 360, Off { unit_type: 0, unit_id: 2, state: 206 });
    s.step(660, None);
    assert_eq!(s.heard.len(), 2);
    assert_eq!(s.heard[1], (action.clone(), [59., 82.], [47., 79.]));
    s.receive(700, unit_cast(2, 0, false));
    s.step(1020, None);
    state_frame(&mut s, &mut cues, 1040, on);
    state_frame(&mut s, &mut cues, 1050, baseline(2, &[]));
    s.step(1400, None);
    assert_eq!(s.heard.len(), 4);
    assert_eq!(s.heard[2].0, start);
    assert_eq!(s.heard[3].0, action);
    s.receive(1500, unit_cast(2, 0, false));
    s.receive(1550, remove(2));
    s.receive(1560, assign(2, "Replacement", WARLOCK, 62));
    state_frame(&mut s, &mut cues, 1570, baseline(2, &[206]));
    s.step(2000, None);
    assert_eq!(s.heard.len(), 5);
}

#[test]
fn warlock_overlay_audio_local_ward_and_confirmed_consume_have_distinct_owners() {
    let mut s = Session::new();
    s.receive(1, assign(1, "Listener", WARLOCK, 50));
    let files = d2r_assets::gamefiles::require();
    let read = |path: &str| CatalogFiles::read(files, path).unwrap();
    let mut rows = CastSounds::parse(&read(SKILLS_TXT), &read(PLAYERCLASS_TXT)).unwrap();
    rows.d2r = true;
    let mut cues = StateCues::default();
    let mut sounds = crate::item_sounds::ItemSounds::silent("overlay test");
    play_do(&mut sounds, Some(WARLOCK), WARD, None);
    let ward = rows.row(WARD).unwrap().dosound.as_deref().unwrap();
    let mut success = WarlockStartSounds::default();
    assert!(rows.at_send(Some(WARLOCK), 381, None).play.is_empty());
    for state in [206, 208] {
        state_frame(&mut s, &mut cues, 10, On { unit_type: 0, unit_id: 1, state });
        state_frame(&mut s, &mut cues, 20, Set { unit_type: 0, unit_id: 1, state, stats: vec![] });
        state_frame(&mut s, &mut cues, 30, Off { unit_type: 0, unit_id: 1, state });
    }
    assert_eq!(sounds.resolved_sounds(), [format!("{ward}+8")]);
    assert_eq!(success.take_start(&rows, ALL_CAPABILITIES, 1, 381), rows.row(381).unwrap().stsound.as_deref());
    assert!(success.take_start(&rows, ALL_CAPABILITIES, 1, 381).is_none());
    assert!(s.heard.is_empty());
}
