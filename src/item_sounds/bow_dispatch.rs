//! Local Attack 0 from confirmed equipment through the real host queue and admission.
use super::whirlwind_fixture::memory_audio;
use crate::cast_sounds::{AnimData, CastSounds, HeroAnimContext, play_ranged_attack};
use crate::live_items::{Holder, LiveItems};
use d2_items::items::{ItemAction, ItemFlags};
use d2r_assets::item_catalog::ItemCatalog;
use d2r_audio::items::{CueAt, play::Played};
use std::sync::Arc;

#[test]
#[ignore = "installed GameFiles, offline mixer"]
fn equipped_bow_attack_draws_once_and_releases_on_the_action_tick() {
    let files = d2r_assets::gamefiles::require();
    let mut items = LiveItems::new(Some(Arc::new(ItemCatalog::load(files, "enUS"))));
    items.set_player(1);
    let me = Holder::Unit { unit_type: 0, unit_id: 1 };
    items.test_insert_equipped(10, me, 4, "sbw", ItemFlags(0), ItemAction::Equip, None);
    items.test_insert_equipped(11, me, 5, "aqv", ItemFlags(0), ItemAction::Equip, Some(120));
    let ad = AnimData::installed().expect("installed animdata");
    CastSounds::installed().unwrap().row(0).expect("Attack");
    let (mut host, mixer) = memory_audio();
    for (rate, release) in [(100, 6), (127, 5)] {
        let ctx = HeroAnimContext { weapon_class: *b"BOW", attack_rate: rate as i32, ..Default::default() };
        assert_eq!(ad.player_action_ticks(0, "A1", "BOW", rate), Some(release));
        // No fallback delay input. A missing animation lookup cannot pass the faster shot.
        play_ranged_attack(&mut host, &items, Some(0), 0, None, Some(ctx));
        assert_eq!(host.started, ["weapon_bow_draw_1", "weapon_bow_1+delay"]);
        assert_eq!(host.player.as_ref().unwrap().queued(), 1);
        let mut peaks = [0.0_f32; 2];
        for tick in 0..75 {
            if tick > 0 {
                let due = host.player.as_mut().unwrap().advance(0.04);
                if tick == release {
                    assert!(matches!(due.as_slice(), [Played::Started { at: CueAt::Hero, sound, .. }]
                        if sound == "weapon_bow_1"), "{due:?}");
                } else {
                    assert!(due.is_empty(), "unexpected event at tick {tick}: {due:?}");
                }
                host.report(due);
            }
            let block = mixer.lock().unwrap().pull(1920).unwrap();
            let peak = &mut peaks[usize::from(tick >= release)];
            *peak = block.iter().fold(*peak, |v, x| v.max(x.abs()));
        }
        assert_eq!(host.started, ["weapon_bow_draw_1", "weapon_bow_1+delay", "weapon_bow_1"]);
        assert!(peaks.iter().all(|p| *p > 1e-5), "{peaks:?}");
        assert_eq!(host.player.as_ref().unwrap().queued(), 0);
        assert_eq!(mixer.lock().unwrap().active(), 0);
        eprintln!("Attack 0 rate {rate} release tick {release} mixed window peaks {peaks:?}");
        host.started.clear();
    }
}

#[test]
#[ignore = "installed GameFiles, Amazon bow and saturated 2D UI cap"]
fn amazon_bow_and_saturated_ui_cap_still_play_bow_draw_and_release() {
    let files = d2r_assets::gamefiles::require();
    let catalog = Arc::new(ItemCatalog::load(files, "enUS"));
    let ad = AnimData::installed().expect("installed animdata");
    CastSounds::installed().unwrap().row(0).expect("Attack");
    let me = Holder::Unit { unit_type: 0, unit_id: 1 };
    for code in ["sbw", "am1", "amc"] {
        let mut items = LiveItems::new(Some(catalog.clone()));
        items.set_player(1);
        items.test_insert_equipped(10, me, 4, code, ItemFlags(0), ItemAction::Equip, None);
        items.test_insert_equipped(11, me, 5, "aqv", ItemFlags(0), ItemAction::Equip, Some(120));
        let (mut host, mixer) = memory_audio();
        mixer.lock().unwrap().steal = true;
        // Saturate the 4-slot 2D UI cap with distinct priority-255 UI cues.
        for ui in ["cursor_button_click", "cursor_pass", "cursor_select", "cursor_identify_item"] {
            host.play_resolved(ui);
        }
        assert_eq!(mixer.lock().unwrap().active(), 4, "{code}: all 4 2D UI slots filled");
        host.started.clear();
        let release = ad.player_action_ticks(0, "A1", "BOW", 100).unwrap();
        let ctx = HeroAnimContext { weapon_class: *b"BOW", ..Default::default() };
        play_ranged_attack(&mut host, &items, Some(0), 0, None, Some(ctx));
        assert_eq!(host.started, ["weapon_bow_draw_1", "weapon_bow_1+delay"], "{code}: draw + delayed release");
        for tick in 1..=release {
            let due = host.player.as_mut().unwrap().advance(0.04);
            if tick == release {
                assert!(
                    matches!(due.as_slice(), [Played::Started { at: CueAt::Hero, sound, .. }] if sound == "weapon_bow_1"),
                    "{code}: expected weapon_bow_1 release at tick {tick}, got {due:?}"
                );
            }
            host.report(due);
            let _ = mixer.lock().unwrap().pull(1920).unwrap();
        }
        assert_eq!(host.started, ["weapon_bow_draw_1", "weapon_bow_1+delay", "weapon_bow_1"], "{code}: both cues admitted under saturated 2D UI cap");
    }
}
