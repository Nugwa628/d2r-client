use super::*;
use crate::casts::CastFeed;
use crate::move_script::parse_steps;
use crate::wire::Wire;
use crate::world::ClientWorld;
use LifeState::*;
use Move::*;
use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{Aim, Life128, MonsterAssign, MonsterClassId, MonsterPacket, UnitRef, mode};

const ROUTE: &str = "on 0 Rec
arm 0 ArmImpWatch watch off
hunt 300 Hunt siegebeast 10
walk 5000 Walk -20 -30
watch 10000 Report
off 3000 Rec
close 1500 Report
leave 500 Leave";

fn script(route: &str) -> MoveScript {
    MoveScript { started: true, first: Some(0), stash: Some(parse_steps(route).unwrap()), ..Default::default() }
}

fn dispatch(s: &mut MoveScript, now: u64, life: LifeState, units: &MonsterRegistry) -> Option<Move> {
    s.observe_imp(now, life, units);
    let (_, step) = s.tick(now, &CastFeed::default(), Some((100, 100)), Some(false))?;
    if step == ArmImpWatch {
        s.arm_imp_watch(now, life, units);
    }
    Some(step)
}

fn armed(units: &MonsterRegistry) -> MoveScript {
    let mut s = script(ROUTE);
    assert_eq!(dispatch(&mut s, 0, Alive, units), Some(Rec));
    assert_eq!(dispatch(&mut s, 0, Alive, units), Some(ArmImpWatch));
    s
}

fn cleanup(s: &mut MoveScript, start: u64, units: &MonsterRegistry) {
    assert_eq!(dispatch(s, start + 2999, Alive, units), None);
    assert_eq!(dispatch(s, start + 3000, Alive, units), Some(Rec));
    assert_eq!(dispatch(s, start + 4500, Dead, units), Some(Report));
    assert_eq!(dispatch(s, start + 5000, Dead, units), Some(Leave));
    assert_eq!(dispatch(s, start + 9000, Alive, units), None);
}

const RIDER: ServerUnitId = ServerUnitId(27);
const BEAST: ServerUnitId = ServerUnitId(24);
const OTHER: ServerUnitId = ServerUnitId(5);
const POINT: Position = Position { x: 102, y: 100 };

fn spawn(units: &mut MonsterRegistry, id: ServerUnitId, name: &str) {
    let class = units.catalog().unwrap().by_id(name).unwrap().class.0;
    units.apply(&MonsterPacket::Assign(MonsterAssign {
        id,
        class: MonsterClassId(class.try_into().unwrap()),
        position: POINT,
        life: Life128(128),
        bits: vec![mode::NEUTRAL],
    }));
}

fn actor(id: ServerUnitId) -> UnitRef {
    UnitRef { unit_type: 1, id }
}

fn seat(world: &mut ClientWorld, rider: ServerUnitId, host: Option<ServerUnitId>) {
    if let Some(id) = host {
        world.monsters.apply_cast(rider, Aim::Unit(actor(id)), 330);
    }
    let mut bytes = vec![if host.is_some() { 0xa7 } else { 0xa9 }, 1];
    bytes.extend(rider.0.to_le_bytes());
    bytes.push(crate::monsters::STATE_ATTACHED as u8);
    let event = WorldEvent::UnitState(bytes.clone());
    world.apply(&event);
    assert!(Wire::default().session_step(world, &event, &bytes, 0).is_none());
    let expected = host.map(|id| (id, world.monsters.get(id).unwrap().spawn));
    assert_eq!(world.monsters.get(rider).unwrap().mount, expected);
}

fn world() -> ClientWorld {
    d2r_assets::gamefiles::require();
    let mut w = ClientWorld::new("Watch");
    spawn(&mut w.monsters, BEAST, "siegebeast2");
    spawn(&mut w.monsters, RIDER, "imp2");
    w
}

fn stop(units: &mut MonsterRegistry, id: ServerUnitId) {
    units.apply(&MonsterPacket::Stop { id, position: POINT, life: Life128(128) });
}

#[test]
fn attachment_preempts_retry_and_wait_and_preserves_a_sent_run() {
    let mut w = world();
    let mut s = armed(&w.monsters);
    let mut waiting = armed(&w.monsters);
    for route in [&mut s, &mut waiting] {
        assert!(matches!(dispatch(route, 300, Alive, &w.monsters), Some(Hunt { .. })));
    }
    s.sent(&d2_gs::movement::MoveCommand::Run(POINT));
    s.again(300);
    s.retry = Some((s.at, 300));
    s.approach = Some(("hunt", crate::gate_approach::Progress::start(21, None, 300)));
    seat(&mut w, RIDER, Some(BEAST));
    for route in [&mut s, &mut waiting] {
        route.observe_imp(508, Alive, &w.monsters);
        assert_eq!(dispatch(route, 600, Alive, &w.monsters), None);
        assert_eq!(route.step_ms, 508);
        assert!(route.retry.is_none() && route.approach.is_none());
    }
    assert_eq!(s.stray.len(), 1);
    // Link removal and reattachment in one receive must not restart the watch.
    seat(&mut w, RIDER, None);
    s.observe_imp(601, Alive, &w.monsters);
    seat(&mut w, RIDER, Some(BEAST));
    s.observe_imp(601, Alive, &w.monsters);
    cleanup(&mut s, 601, &w.monsters);
    assert_eq!(dispatch(&mut waiting, 5300, Alive, &w.monsters), None);
}

#[test]
fn exact_pair_survives_other_seats_and_same_cell_stops_until_watch_limit() {
    let mut w = world();
    spawn(&mut w.monsters, OTHER, "barricadetower");
    seat(&mut w, RIDER, Some(OTHER));
    seat(&mut w, OTHER, Some(BEAST));
    let mut s = armed(&w.monsters);
    assert!(s.imp_watch.as_ref().unwrap().pair.is_none());
    seat(&mut w, RIDER, Some(BEAST));
    s.observe_imp(100, Alive, &w.monsters);
    seat(&mut w, RIDER, Some(BEAST));
    s.observe_imp(200, Alive, &w.monsters);
    assert_eq!(s.step_ms, 100, "duplicate seat cannot restart the budget");
    spawn(&mut w.monsters, OTHER, "siegebeast1");
    spawn(&mut w.monsters, ServerUnitId(1), "imp1");
    seat(&mut w, ServerUnitId(1), Some(OTHER));
    for t in [3333, 6566, 9799] {
        for id in [BEAST, RIDER] {
            stop(&mut w.monsters, id);
            s.observe_imp(t, Alive, &w.monsters);
        }
        let pair = s.imp_watch.as_ref().unwrap().pair.as_ref().unwrap();
        assert_eq!((pair[0].key, pair[1].key), ((RIDER, 1), (BEAST, 1)));
        assert!(pair.iter().all(|p| p.received == Some(t)));
    }
    assert_eq!(dispatch(&mut s, 10099, Alive, &w.monsters), None);
    assert_eq!(dispatch(&mut s, 10100, Alive, &w.monsters), Some(Report));
    cleanup(&mut s, 10100, &w.monsters);
}

#[test]
fn retained_nearby_position_keep_destination_and_late_sample_cannot_hide_a_gap() {
    let mut w = world();
    seat(&mut w, RIDER, Some(BEAST));
    for stale in [BEAST, RIDER] {
        let mut s = armed(&w.monsters);
        w.monsters.apply(&MonsterPacket::Move {
            id: stale,
            action: 1,
            position: POINT,
            steps_or_distance: 1,
            hit_class: 0,
            path_type: 0,
            velocity_percent: 0,
            max_distance_or_life: 0,
        });
        s.observe_imp(3000, Alive, &w.monsters);
        w.monsters.apply(&MonsterPacket::Action { id: stale, action: 7, position: POINT, mode_data: 0, hit_class: 0 });
        s.observe_imp(4000, Alive, &w.monsters);
        stop(&mut w.monsters, if stale == BEAST { RIDER } else { BEAST });
        s.observe_imp(5000, Alive, &w.monsters);
        let pair = s.imp_watch.as_ref().unwrap().pair.as_ref().unwrap();
        assert_eq!(pair.iter().find(|p| p.key.0 == stale).unwrap().received, None);
        stop(&mut w.monsters, stale);
        s.observe_imp(5001, Alive, &w.monsters);
        cleanup(&mut s, 5001, &w.monsters);
    }
}

#[test]
fn removal_reuse_death_or_transfer_ends_only_the_original_pair() {
    let mut w = world();
    spawn(&mut w.monsters, OTHER, "siegebeast1");
    for change in 0..7 {
        spawn(&mut w.monsters, BEAST, "siegebeast2");
        spawn(&mut w.monsters, RIDER, "imp2");
        seat(&mut w, RIDER, Some(BEAST));
        let mut s = armed(&w.monsters);
        match change {
            0 | 1 => {
                w.monsters.apply(&MonsterPacket::Removed { unit: actor(if change == 0 { BEAST } else { RIDER }) });
            }
            2 => spawn(&mut w.monsters, BEAST, "siegebeast2"),
            3 => {
                spawn(&mut w.monsters, RIDER, "imp2");
                seat(&mut w, RIDER, Some(BEAST));
            }
            4 | 5 => {
                let id = if change == 4 { BEAST } else { RIDER };
                w.monsters.apply(&MonsterPacket::Action { id, action: 8, position: POINT, mode_data: 0, hit_class: 0 });
                assert!(first_pair(&w.monsters).is_none(), "dead actors cannot start another watch");
            }
            _ => seat(&mut w, RIDER, Some(OTHER)),
        }
        s.observe_imp(100, Alive, &w.monsters);
        cleanup(&mut s, 100, &w.monsters);
    }
}

#[test]
fn loss_of_life_wins_even_on_attachment_and_never_resumes() {
    let mut w = world();
    let mut pending = armed(&w.monsters);
    seat(&mut w, RIDER, Some(BEAST));
    assert_eq!(dispatch(&mut pending, 300, Dying, &w.monsters), None);
    assert!(pending.imp_watch.is_none());
    cleanup(&mut pending, 300, &w.monsters);
    for life in [Dying, Dead, Resurrecting] {
        let mut s = armed(&w.monsters);
        assert_eq!(dispatch(&mut s, 200, life, &w.monsters), None);
        cleanup(&mut s, 200, &w.monsters);
    }
}

#[test]
fn search_fallthrough_timeout_and_deadline() {
    let units = MonsterRegistry::new(None);
    let mut s = armed(&units);
    assert!(matches!(dispatch(&mut s, 300, Alive, &units), Some(Hunt { .. })));
    assert!(matches!(dispatch(&mut s, 5300, Alive, &units), Some(Walk { .. })));
    s.observe_imp(5301, Alive, &units);
    cleanup(&mut s, 5301, &units);
    let mut s = armed(&units);
    assert_eq!(dispatch(&mut s, SEARCH_MS, Alive, &units), None);
    cleanup(&mut s, SEARCH_MS, &units);
    let mut s = armed(&units);
    s.deadline = Some(6200);
    assert_eq!(dispatch(&mut s, 200, Alive, &units), None);
    cleanup(&mut s, 200, &units);
    let mut s = armed(&units);
    s.deadline = Some(6200);
    assert_eq!(dispatch(&mut s, 6200, Alive, &units), Some(Leave));
    assert_eq!(dispatch(&mut s, 6201, Alive, &units), None);
}

#[test]
fn scenes_and_invalid_routes() {
    let route = |json: &str| {
        let scene: serde_json::Value = serde_json::from_str(json).unwrap();
        scene["steps"].as_array().unwrap().iter().map(|s| s.as_str().unwrap()).collect::<Vec<_>>().join("\n")
    };
    let watch = route(include_str!("../../../tools/recorder/scenes/imp-watch.json"));
    let old = route(include_str!("../../../tools/recorder/scenes/imp-mount.json"));
    assert_eq!(parse_steps(&watch).unwrap().iter().filter(|s| s.2 == ArmImpWatch).count(), 1);
    assert!(!parse_steps(&old).unwrap().iter().any(|s| s.2 == ArmImpWatch));
    let mut s = script("old 300 Walk 1 1");
    assert!(matches!(dispatch(&mut s, 300, Dead, &MonsterRegistry::new(None)), Some(Walk { .. })));
    for (from, to) in [
        ("watch off", "watch"),
        ("watch off", "missing off"),
        ("watch off", "off watch"),
        ("watch off", "on off"),
        ("walk 5000", "watch 5000"),
        ("on 0 Rec", "on 0 Report"),
        ("arm 0", "arm 1"),
        ("Walk -20 -30", "ArmImpWatch watch off"),
        ("Walk -20 -30", "CastRight 0 0"),
        ("Walk -20 -30", "SelectRight 154"),
        ("10000 Report", "0 Report"),
        ("10000 Report", "150001 Report"),
        ("10000 Report", "10000 Walk 1 1"),
        ("3000 Rec", "3000 Report"),
        ("3000 Rec", "5001 Rec"),
        ("1500 Report", "1500 Rec"),
        ("500 Leave", "500 Hunt siegebeast 4"),
    ] {
        assert!(parse_steps(&ROUTE.replace(from, to)).is_err(), "{from} -> {to}");
    }
}
