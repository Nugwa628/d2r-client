// Separate test binary: the ruleset is chosen once per process.
use d2_gs::d2gs::{Position, WorldEvent};
use d2r_client_core::{ruleset, world::ClientWorld};

#[test]
#[ignore = "requires installed D2R game files (D2R_GAME_FILES)"]
fn d2r_join_anchors_preload_experience_on_load_complete() {
    let mut args = vec!["--d2r".to_owned(), "realm".to_owned()];
    ruleset::apply_startup_args(&mut args).unwrap();
    assert!(ruleset::d2r());
    d2r_assets::gamefiles::require();
    ruleset::bind_installed_profile().unwrap();
    let assigned = || {
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned { id: 9, class: 1, name: b"Sage".to_vec(), position: Position { x: 5646, y: 5524 } });
        world.apply(&WorldEvent::Attribute { id: 12, raw: 3 });
        world
    };

    let mut joined = assigned();
    joined.apply(&WorldEvent::ExperienceGain(3200));
    assert_eq!(joined.hud.attributes.get(&13), None);
    joined.apply(&WorldEvent::LoadComplete);
    assert_eq!(joined.hud.attributes.get(&13), Some(&3200));

    // The post-load shortcut is classic only.
    let mut late = assigned();
    late.apply(&WorldEvent::LoadComplete);
    late.apply(&WorldEvent::ExperienceGain(75));
    assert_eq!(late.hud.attributes.get(&13), None);
}
