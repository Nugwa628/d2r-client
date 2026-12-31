use super::super::{party, plan_ground_hd};
use super::*;
use crate::party_feed::{self, PartyView};
use crate::play::movement::others::{OthersTracker, OthersView};
use crate::wire::Wire;
use crate::world::ClientWorld;
use crate::world_feed::{WorldIdentity, ground_hd};
use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
use d2_gs::d2gs_messages::{ServerMessage, s2c};
use d2_gs::party_roster::{PlayerJoin, RosterPacket, relation};
use d2r_map::generation::automap::Room;

const LOCAL: u32 = 1;
const PEER: u32 = 2;
const PEER_POS: Position = Position { x: 4010, y: 5010 };

fn project(p: [f32; 2]) -> [f32; 2] {
    plan_ground_hd(ground_hd(p), [800, 1000])
}

fn seam() -> AutomapGrid {
    let room = |level, x| Room {
        level,
        rect: [x, 0, 8, 8],
        cells: 0..0,
        at_init: false,
        warp: 0,
    };
    AutomapGrid {
        rooms: vec![room(26, 0), room(27, 8)],
        level_rooms: vec![(26, vec![0]), (27, vec![1])],
        near: vec![vec![0, 1], vec![1, 0]],
        ..Default::default()
    }
}

fn apply(wire: &mut Wire, world: &mut ClientWorld, event: WorldEvent, raw: &[u8]) {
    wire.before_world(world, &event);
    world.apply(&event);
    assert!(wire.session_step(world, &event, raw, 0).is_none());
}

fn paired() -> (Wire, ClientWorld) {
    let mut wire = Wire::new();
    let mut world = ClientWorld::new("Local");
    apply(
        &mut wire,
        &mut world,
        WorldEvent::PlayerAssigned {
            id: LOCAL,
            name: b"Local\0".to_vec(),
            class: 1,
            position: Position { x: 4040, y: 5010 },
        },
        &[],
    );
    for (player, name) in [(LOCAL, "Local"), (PEER, "Peer")] {
        apply(
            &mut wire,
            &mut world,
            WorldEvent::Roster(RosterPacket::Join(PlayerJoin {
                player,
                class: 1,
                name: name.as_bytes().to_vec(),
                level: 30,
                party: 3,
                unknown_1c: 0,
                party_flags: 0,
                guild_flags: 0,
                guild_tag: vec![],
                guild_name: vec![],
            })),
            &[],
        );
    }
    for msg in [
        ServerMessage::AllyPartyInfo(s2c::AllyPartyInfo {
            is_player: 1,
            life_percent: 100,
            unit_id: PEER as i32,
            area: 26,
        }),
        ServerMessage::PartyAutomap(s2c::PartyAutomap {
            unit_id: PEER,
            x: PEER_POS.x.into(),
            y: PEER_POS.y.into(),
        }),
    ] {
        let raw = msg.encode();
        let (event, n) = decode_world_typed(&raw).unwrap().unwrap();
        assert_eq!(n, raw.len());
        apply(&mut wire, &mut world, event, &raw);
    }
    (wire, world)
}

#[test]
fn own_corpse_survives_room_loss_and_reappears_after_act_reset_before_hero_position() {
    use crate::play::movement::MovementLane;
    use d2_gs::movement::ServerMotion;

    let assign = |id, x| WorldEvent::PlayerAssigned {
        id,
        class: 1,
        name: b"Local".to_vec(),
        position: Position { x, y: 5010 },
    };
    let link = |owner, corpse, player_message, assign| {
        WorldEvent::Motion(ServerMotion::Corpse {
            owner,
            corpse,
            player_message,
            assign,
        })
    };
    let remove = |unit_id| {
        let raw = ServerMessage::RemoveUnit(s2c::RemoveUnit { unit_type: 0, unit_id }).encode();
        decode_world_typed(&raw).unwrap().unwrap().0
    };
    // Two sessions use distinct local and body IDs. A saved body may be linked before its reveal.
    for (local, body) in [(1, 5), (3, 9)] {
        let mut world = ClientWorld::new("Local");
        let mut lane = MovementLane::new(None, false, false);
        let mut party_views = party_feed::PartyViews::default();
        let mut check = |now, event: WorldEvent, has_position, visible| {
            world.apply(&event);
            lane.observe_with_spin(&event, world.position, world.player_id, now, None);
            assert_eq!(world.player_id, Some(local));
            assert_eq!(world.position.is_some(), has_position);
            let view = lane.players.publish_with_world(&world, false);
            let roster = party_views.publish(&world);
            assert_eq!(roster.as_ref().map(|r| r.local), Some(local));
            let hero = world.position.map(|_| local);
            for (id, party) in [(hero, roster.as_deref()), (None, None)] {
                let (icons, primary) = party::live_other_icons_with_show(&view, 20., id, party, false, project);
                let labels = party::own_corpse_plan_labels(&view, 20., id, party, "Fallback", project);
                assert!(primary.is_empty());
                if visible {
                    assert_eq!(icons.len(), 1);
                    assert_eq!((icons[0].plan_hd, icons[0].frame), ([30., 20.], party::FRAME_CORPSE));
                    assert_eq!(labels, [([30., 20.], "Local".to_owned())]);
                } else {
                    assert!(icons.is_empty() && labels.is_empty());
                }
            }
        };
        check(0, assign(local, 4040), true, false);
        check(1, link(local, body, false, true), true, false);
        check(2, assign(body, 4015), true, true);
        check(3, link(local, body, true, false), true, true);
        check(4, remove(body), true, true);
        check(5, WorldEvent::UnloadComplete, false, false);
        check(
            6,
            WorldEvent::ActLoaded {
                act: 0,
                area: 1,
                seed: 7,
            },
            false,
            false,
        );
        check(7, assign(body, 4015), false, true);
        check(8, link(local, body, true, false), false, true);
        check(9, assign(local, 4040), true, true);
        check(10, remove(body), true, true);
        check(11, link(PEER, body, false, false), true, false);
    }
}

fn live_peer() -> std::sync::Arc<OthersView> {
    let mut tracker = OthersTracker::default();
    let assigned = WorldEvent::PlayerAssigned {
        id: PEER,
        name: b"Peer".to_vec(),
        class: 1,
        position: PEER_POS,
    };
    tracker.observe(&assigned, Some(LOCAL), false, &|_| None, 0);
    tracker.publish(&crate::live_items::LiveItems::new(None), false)
}

fn fallback(
    wire: &Wire,
    roster: &PartyView,
    local: u16,
    primary: &[u32],
    visible: impl Fn(u16, [f32; 2]) -> bool,
) -> Vec<PartyIcon> {
    let world = WorldIdentity {
        act: 0,
        area: 26,
        seed: 7,
    };
    let plan = [("left".into(), [0, 0, 8, 8]), ("right".into(), [8, 0, 8, 8])];
    let view = wire
        .confirmed_automap_view(Some(world), Some(local), Some(roster))
        .unwrap();
    let (scope, points) = party::bind_view(&view, world, local, roster, &plan).unwrap();
    let frame = party::Frame {
        scope,
        points: &points,
        show: true,
        primary_players: primary,
    };
    let (icons, labels) = party::project(scope, &frame, roster, project, visible);
    assert_eq!(icons.len(), labels.len());
    if let Some(icon) = icons.first() {
        assert_eq!(labels, [(icon.plan_hd, "Peer".to_owned())]);
        assert_eq!(icon.frame, party::FRAME_PARTY);
    }
    icons
}

#[test]
fn hostile_relation_before_party_departure_withholds_fallback_in_both_directions() {
    let grid = seam();
    let layers = PartyLayers::parse(b"Id\tAct\tLayer\n26\t0\t1\n27\t0\t1\n");
    let visible = |id, hd| layers.allows(&grid, 27, Some([80., 20.]), None, id, hd);
    let peer = live_peer();
    for (from, to) in [(LOCAL, PEER), (PEER, LOCAL)] {
        let (mut wire, mut world) = paired();
        let before = party_feed::view(&world.party, None).unwrap();
        assert_eq!(fallback(&wire, &before, 27, &[], visible).len(), 1);
        // A 0x8C relationship can be published before the 0x8D party change.
        // The point and party ID are still current, but the green cross is not.
        let relation = RosterPacket::Relation {
            from,
            to,
            flags: relation::HOSTILE,
        };
        apply(&mut wire, &mut world, WorldEvent::Roster(relation), &[]);
        let hostile = party_feed::view(&world.party, None).unwrap();
        assert_eq!(hostile.members[0].party, Some(3));
        assert!(!hostile.aim_ally(PEER));
        let (live, ids) = party::live_other_icons(&peer, 1., Some(LOCAL), Some(&hostile), project);
        assert_eq!(ids, [PEER]);
        assert_eq!(live[0].frame, party::FRAME_HOSTILE);
        assert!(fallback(&wire, &hostile, 27, &[], visible).is_empty(), "{from} -> {to}");
    }
}

#[test]
fn unallied_live_peer_never_uses_party_name_or_stale_seam_point() {
    use d2_gs::party_roster::NO_PARTY;

    let identity = WorldIdentity { act: 0, area: 26, seed: 7 };
    let plan = [("left".into(), [0, 0, 8, 8]), ("right".into(), [8, 0, 8, 8])];
    let peer = live_peer();
    // Cover a remote departure, another party, and the local player's departure.
    for (player, party_id) in [(PEER, NO_PARTY), (PEER, 4), (LOCAL, NO_PARTY)] {
        let (mut wire, mut world) = paired();
        let roster = party_feed::view(&world.party, None).unwrap();
        let old = wire.confirmed_automap_view(Some(identity), Some(27), Some(&roster)).unwrap();
        assert_eq!(old.points[&PEER], (26, [4010, 5010]));
        let assign = |party| WorldEvent::Roster(RosterPacket::PartyAssign { player, party });
        apply(&mut wire, &mut world, assign(party_id), &[]);
        // A missing relationship and explicit zero flags are distinct roster states.
        for flags in [None, Some(0), Some(relation::HOSTILE), Some(0)] {
            if let Some(flags) = flags {
                let relation = RosterPacket::Relation { from: PEER, to: LOCAL, flags };
                apply(&mut wire, &mut world, WorldEvent::Roster(relation), &[]);
            }
            let now = party_feed::view_with_areas(&world.party, None, |_| Some(26)).unwrap();
            assert_eq!(now.members[0].flags_to_you, flags);
            assert_eq!(now.members[0].area, None);
            assert!(!now.aim_ally(PEER));
            assert!(party::bind_view(&old, identity, 27, &now, &plan).is_none());
            assert!(wire.confirmed_automap_view(Some(identity), Some(27), Some(&now)).is_none());
            let hostile = flags == Some(relation::HOSTILE);
            for show in [false, true] {
                let (icons, ids) = party::live_other_icons_with_show(&peer, 1., Some(LOCAL), Some(&now), show, project);
                let labels = party::other_player_plan_labels(&peer, 1., Some(&now), show, project);
                assert_eq!(ids, [PEER]);
                assert_eq!(icons.len(), 1);
                assert_eq!(icons[0].plan_hd, [20., 20.]);
                assert_eq!(icons[0].frame, if hostile { party::FRAME_HOSTILE } else { party::FRAME_NEUTRAL });
                if hostile {
                    assert_eq!(labels, [([20., 20.], "Peer".to_owned(), party::PlayerLabelKind::Hostile)]);
                } else {
                    assert!(labels.is_empty());
                }
            }
        }
        apply(&mut wire, &mut world, assign(3), &[]);
        let restored = party_feed::view(&world.party, None).unwrap();
        assert!(restored.aim_ally(PEER));
        assert!(party::bind_view(&old, identity, 27, &restored, &plan).is_none());
        assert!(wire.confirmed_automap_view(Some(identity), Some(27), Some(&restored)).is_none());
    }
}

#[test]
fn dead_peer_in_view_cannot_restore_an_old_party_cross_or_name() {
    use crate::play::movement::others::OtherLife;

    let grid = seam();
    let layers = PartyLayers::parse(b"Id\tAct\tLayer\n26\t0\t1\n27\t0\t1\n");
    let visible = |id, hd| layers.allows(&grid, 27, Some([80., 20.]), None, id, hd);
    let (mut wire, mut world) = paired();
    let mut tracker = OthersTracker::default();
    let items = crate::live_items::LiveItems::new(None);
    let assigned = WorldEvent::PlayerAssigned {
        id: PEER,
        name: b"Peer".to_vec(),
        class: 1,
        position: Position { x: 4015, y: 5010 },
    };
    tracker.observe(&assigned, Some(LOCAL), false, &|_| None, 0);
    apply(&mut wire, &mut world, assigned, &[]);
    for (mode, life, expected) in [(0x09, 0, OtherLife::Dead), (0x07, 100, OtherLife::Alive)] {
        let raw = d2_gs::d2gs_messages::ServerOwnerLayout::PlayerHit(s2c::PlayerHit {
            unit_type: 0, unit_id: PEER, hit_class: mode, x: 4015, y: 5010, hit_type: 0, life,
        }).encode();
        let (event, n) = decode_world_typed(&raw).unwrap().unwrap();
        assert_eq!(n, raw.len());
        tracker.observe(&event, Some(LOCAL), false, &|_| None, 1);
        apply(&mut wire, &mut world, event, &raw);
        let peers = tracker.publish(&items, false);
        assert_eq!(peers.units[0].0.life, expected);
        let roster = party_feed::view(&world.party, None).unwrap();
        let (live, ids) = party::live_other_icons(&peers, 2., Some(LOCAL), Some(&roster), project);
        let names = party::other_player_plan_labels(&peers, 2., Some(&roster), true, project);
        if expected == OtherLife::Dead {
            assert!(live.is_empty() && names.is_empty());
        } else {
            assert_eq!(live.len(), 1);
            assert_eq!(live[0].frame, party::FRAME_PARTY);
            assert_eq!(live[0].plan_hd, [30., 20.]);
            assert_eq!(names, [([30., 20.], "Peer".to_owned(), party::PlayerLabelKind::Party)]);
        }
        // The last roster position remains valid for a player outside the view.
        assert_eq!(fallback(&wire, &roster, 27, &[], visible)[0].plan_hd, [20., 20.]);
        assert!(fallback(&wire, &roster, 27, &ids, visible).is_empty(),
            "a tracked player must suppress the roster point, even when the live marker is hidden");
    }
}

#[test]
fn corpse_pickup_retires_marker_before_room_removal() {
    use d2_gs::movement::ServerMotion;

    let mut world = ClientWorld::new("Local");
    let mut tracker = OthersTracker::default();
    let mut receive = |message: ServerMessage, now| {
        let raw = message.encode();
        let (event, n) = decode_world_typed(&raw).unwrap().unwrap();
        assert_eq!(n, raw.len());
        world.apply(&event);
        assert_eq!(world.player_id, Some(LOCAL));
        tracker.observe(&event, world.player_id, false, &|_| None, now);
        tracker.publish_with_world(&world, false)
    };
    let assign = |unit_id, x| {
        ServerMessage::CreatePlayer(s2c::CreatePlayer {
            unit_id,
            class_id: 1,
            name: b"Local".to_vec(),
            x,
            y: 5010,
        })
    };
    let body = |corpse, player_message, assign| {
        ServerMessage::Motion(ServerMotion::Corpse {
            player_message,
            assign,
            owner: LOCAL,
            corpse,
        })
    };
    let markers = |view: &OthersView| {
        let (icons, primary) = party::live_other_icons_with_show(view, 10., Some(LOCAL), None, false, project);
        assert!(primary.is_empty());
        let points: Vec<_> = icons.iter().map(|icon| (icon.plan_hd, icon.frame)).collect();
        let labels = party::own_corpse_plan_labels(view, 10., Some(LOCAL), None, "Fallback", project);
        (points, labels)
    };

    receive(assign(LOCAL, 4040), 0);
    receive(assign(5, 4015), 1);
    receive(body(5, true, false), 2); // 0x74 reveals an older body.
    receive(assign(7, 4020), 3);
    let before = receive(body(7, true, true), 4);
    let first = ([30., 20.], party::FRAME_CORPSE);
    let second = ([40., 20.], party::FRAME_CORPSE);
    let name = |point| (point, "Local".to_owned());
    assert_eq!(
        markers(&before),
        (vec![first, second], vec![name(first.0), name(second.0)])
    );

    // A receive batch can end after the pickup unlink and before the room removes the actor.
    let picked = receive(body(5, false, false), 5);
    assert!(
        picked
            .units
            .iter()
            .any(|(u, _)| u.id == 5 && u.corpse_of == Some(LOCAL))
    );
    assert_eq!(picked.own_corpses.iter().map(|c| c.0).collect::<Vec<_>>(), [7]);
    let remaining = (vec![second], vec![name(second.0)]);
    assert_eq!(markers(&picked), remaining);
    let removed = receive(
        ServerMessage::RemoveUnit(s2c::RemoveUnit {
            unit_type: 0,
            unit_id: 5,
        }),
        6,
    );
    assert!(removed.units.iter().all(|(u, _)| u.id != 5));
    assert_eq!(markers(&removed), remaining);
}

#[test]
#[ignore = "installed automap sprites and DX12 under gpu_run"]
fn dx12_live_and_fallback_crosses_at_a_shared_layer_seam() {
    use d2r_ui::assets::{Files, GameReader};

    d2r_assets::gamefiles::require();
    let reader = GameReader::new().unwrap();
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    desc.backends = wgpu::Backends::DX12;
    let instance = wgpu::Instance::new(desc);
    let adapter = pollster::block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default())).unwrap();
    let mut map = Automap::from_map(
        &device,
        &queue,
        wgpu::TextureFormat::Rgba8Unorm,
        seam(),
        Path::new(""),
        Layout::Center,
    )
    .unwrap();
    map.release_gpu();
    map.party_slots = 2;
    map.party_layers = OverlayTables::load(&mut |path| reader.read(path)).party_layers;
    let (wire, world) = paired();
    let ally = party_feed::view_with_areas(&world.party, None, |_| Some(26)).unwrap();
    let peer = live_peer();
    let bg = vec![48; 960 * 540 * 4];
    let render = |map: &Automap, icons: &[PartyIcon]| {
        d2r_ui::gpu::Renderer::composite_rgba_with(&device, &queue, &bg, 960, 540, |encoder, target| {
            map.encode_with_party(&queue, encoder, target, 960, 540, icons);
        })
        .unwrap()
    };
    for (level, x) in [(26, 4039.), (27, 4040.), (26, 4039.)] {
        let local = project([x, 5010.]);
        map.update(&device, &queue, [local[0], 0., local[1]]);
        assert_eq!(map.current_level(), Some(i32::from(level)));
        let visible = |id, hd| map.contains_party_point(level, Some(local), None, id, hd);
        let (live, ids) = party::live_other_icons(&peer, 1., Some(LOCAL), Some(&ally), project);
        assert_eq!(ids, [PEER]);
        assert!(fallback(&wire, &ally, level, &ids, visible).is_empty());
        let remote = fallback(&wire, &ally, level, &[], visible);
        assert_eq!(remote.len(), 1);
        assert_eq!(remote[0].plan_hd, [20., 20.]);
        let base = render(&map, &[]);
        let expected = render(&map, &live);
        assert!(expected != base && render(&map, &remote) == expected);
    }

    // Keep confirmed non-party, unknown relationships and missing roster
    // distinct inputs. The strip alone cannot establish the selection rule.
    let mut neutral = ally.clone();
    let member = &mut neutral.members[0];
    member.party = None;
    member.area = None;
    member.flags = Some(0);
    member.flags_to_you = Some(0);
    let mut unknown = neutral.clone();
    unknown.members[0].flags = None;
    unknown.members[0].flags_to_you = None;
    let mut hostile = neutral.clone();
    hostile.members[0].flags_to_you = Some(relation::HOSTILE);
    let image = |roster: Option<&PartyView>, show, frame| {
        let (icons, primary) = party::live_other_icons_with_show(&peer, 1., Some(LOCAL), roster, show, project);
        assert_eq!(primary, [PEER]);
        assert_eq!(icons.len(), 1);
        assert_eq!(icons[0].frame, frame);
        render(&map, &icons)
    };
    let white = image(Some(&neutral), false, 6);
    let red = image(Some(&hostile), false, 5);
    let green = image(Some(&ally), true, 1);
    assert!(white == image(Some(&neutral), true, 6));
    assert!(white == image(Some(&unknown), false, 6));
    assert!(white == image(None, false, 6));
    let base = render(&map, &[]);
    let (hidden, ids) = party::live_other_icons_with_show(&peer, 1., Some(LOCAL), Some(&ally), false, project);
    assert_eq!(ids, [PEER]);
    assert!(hidden.is_empty() && render(&map, &hidden) == base);
    let ([x, y], scale) = map.project_plan_hd([20., 20.], 960, 540).unwrap();
    for (name, image) in [("neutral", white), ("hostile", red), ("party", green)] {
        let mut peak = [0u8; 3];
        let mut changed = 0;
        for (i, (p, b)) in image.chunks_exact(4).zip(base.chunks_exact(4)).enumerate() {
            if p == b {
                continue;
            }
            assert!(((i % 960) as f32 + 0.5 - x).abs() <= 34. * scale + 1.);
            assert!(((i / 960) as f32 + 0.5 - y).abs() <= 18. * scale + 1.);
            for c in 0..3 {
                peak[c] = peak[c].max(p[c]);
            }
            changed += 1;
        }
        let [r, g, b] = peak;
        assert!(changed > 0);
        match name {
            "neutral" => assert!(r > 48 && g > 48 && b > 48),
            "hostile" => assert!(r > g && r > b),
            _ => assert!(g > r && g > b),
        }
        eprintln!("{name} cross: changed={changed} peak={peak:?}");
    }
}
