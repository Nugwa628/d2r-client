//! Ordered, synthetic Ward receipts. A cast, a presentation claim and the
//! holder's current stat list are three independent observations.
use super::{PLAYER, ResistanceFeed};
use crate::{world::ClientWorld, world_feed::warlock::Feed};
use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
use d2_gs::skill_casts::CastPacket;
use d2_gs::unit_states::{SendWidth, StateMessage, StateStat, decode_state_message};
use d2r_render::world_frame::warcry_recipients::{Recipient, WarlockAction};

const ME: u32 = 8;
const PEER: u32 = 9;
const WARD: u16 = 206;
const POS: Position = Position { x: 120, y: 130 };

fn baseline(unit_id: u32) -> StateMessage {
    StateMessage::All {
        unit_type: PLAYER,
        unit_id,
        states: vec![],
    }
}

fn set(unit_id: u32, current: i32, maximum: i32) -> StateMessage {
    StateMessage::Set {
        unit_type: PLAYER,
        unit_id,
        state: WARD,
        stats: [(350, 387), (351, 1), (361, current), (362, maximum)]
            .into_iter()
            .map(|(stat, value)| StateStat {
                stat,
                param: 0,
                value,
            })
            .collect(),
    }
}

fn cast(unit_id: u32) -> WorldEvent {
    WorldEvent::Cast(CastPacket::AtPoint {
        unit_type: PLAYER,
        unit_id,
        queued: false,
        skill: 387,
        level: 1,
        x: POS.x,
        y: POS.y,
        item_effect: 0,
    })
}

fn vitals(mana: u16) -> WorldEvent {
    WorldEvent::Vitals {
        life: 90,
        mana,
        stamina: 70,
        position: POS,
    }
}

fn start() -> ClientWorld {
    let mut world = ClientWorld::new("Ash");
    // Authored send widths. Do not change global profile negotiation.
    world.resistance = ResistanceFeed::default();
    for (id, bits, signed) in [
        (350, 9, false),
        (351, 8, false),
        (361, 32, true),
        (362, 32, true),
    ] {
        world.resistance.widths.insert(
            id,
            SendWidth {
                bits,
                param_bits: 0,
                signed,
            },
        );
    }
    world.apply(&WorldEvent::PlayerAssigned {
        id: ME,
        class: 7,
        name: b"Ash".to_vec(),
        position: POS,
    });
    world.apply(&vitals(80));
    assert_eq!(world.resistance.player_state(WARD), None);
    receive(&mut world, baseline(ME));
    check(&world, None, 80);
    world
}

fn receive(world: &mut ClientWorld, message: StateMessage) -> StateMessage {
    let feed = &world.resistance;
    let width = |id| feed.send_width(id);
    let bytes = message.to_server_message(width).unwrap().encode();
    let (strict, used) = decode_state_message(&bytes, width).unwrap();
    assert_eq!(used, bytes.len());
    assert_eq!(strict, message);
    let (event, used) = decode_world_typed(&bytes).unwrap().unwrap();
    assert_eq!(used, bytes.len());
    assert!(matches!(&event, WorldEvent::UnitState(_)));
    world.apply(&event);
    strict
}

fn check(world: &ClientWorld, pair: Option<(i32, i32)>, mana: u32) {
    let feed = &world.resistance;
    assert_eq!((world.hud.life, world.hud.mana), (Some(90), Some(mana)));
    assert_eq!(feed.player_state(WARD), Some(pair.is_some()));
    let list = feed
        .states
        .as_ref()
        .unwrap()
        .observe_state(WARD)
        .expect("known baseline");
    let Some((current, maximum)) = pair else {
        assert!(list.is_none());
        return;
    };
    let list = list.unwrap();
    // Require one value of each stat, including zero. No carry-over or sum.
    for (id, value) in [(361, current), (362, maximum)] {
        let values: Vec<_> = list
            .iter()
            .filter(|s| s.stat == id)
            .map(|s| (s.param, s.value))
            .collect();
        assert_eq!(values, [(0, value)]);
    }
}

#[test]
fn partial_ward_recast_waits_for_replacement_then_tracks_each_value() {
    let mut world = start();
    let (id, assignment) = world.hud.skill_owner.unwrap().assignment();
    let owner = Recipient::Local { id, assignment };
    let mut feed = Feed::default();
    world.apply(&cast(ME));
    check(&world, None, 80);
    let first = receive(&mut world, set(ME, 11_520, 11_520));
    feed.state(&first, owner, &world);
    check(&world, Some((11_520, 11_520)), 80);
    let original = feed.snapshot(|_| true);
    assert_eq!(original.len(), 1);
    assert_eq!(original[0].action, WarlockAction::WardApplied);
    assert!(original[0].take());
    world.apply(&vitals(60));
    check(&world, Some((11_520, 11_520)), 60);

    let partial = receive(&mut world, set(ME, 6_401, 11_520));
    feed.state(&partial, owner, &world);
    check(&world, Some((6_401, 11_520)), 60);
    world.apply(&cast(ME));
    check(&world, Some((6_401, 11_520)), 60);
    world.apply(&vitals(40));
    check(&world, Some((6_401, 11_520)), 40);

    // A repeat of the depleted list still carries the old values.
    let repeat = receive(&mut world, partial);
    feed.state(&repeat, owner, &world);
    check(&world, Some((6_401, 11_520)), 40);

    // Every Set is a full list. Vary one field at a time after the
    // replacement to catch swapped, cached or derived values.
    for pair in [
        (11_520, 11_520),
        (8_000, 11_520),
        (8_000, 12_345),
        (5_119, 12_345),
    ] {
        let update = receive(&mut world, set(ME, pair.0, pair.1));
        feed.retain(|_| true);
        feed.state(&update, owner, &world);
        check(&world, Some(pair), 40);
        assert_eq!(feed.snapshot(|_| true), original);
        assert!(!original[0].pending());
    }
    let off = receive(
        &mut world,
        StateMessage::Off {
            unit_type: PLAYER,
            unit_id: ME,
            state: WARD,
        },
    );
    feed.state(&off, owner, &world);
    check(&world, None, 40);
    assert!(feed.is_empty());
}

#[test]
fn peer_updates_and_retired_ward_claims_cannot_replace_the_local_list() {
    let mut world = start();
    let (id, assignment) = world.hud.skill_owner.unwrap().assignment();
    let owner = Recipient::Local { id, assignment };
    let peer = Recipient::OtherPlayer {
        id: PEER,
        generation: 1,
    };
    let mut feed = Feed::default();
    let local = receive(&mut world, set(ME, 4_321, 11_520));
    feed.state(&local, owner, &world);
    let stale = feed.snapshot(|_| true);
    assert_eq!(stale.len(), 1);
    assert!(stale[0].pending());

    world.apply(&WorldEvent::PlayerAssigned {
        id: PEER,
        class: 7,
        name: b"Peer".to_vec(),
        position: POS,
    });
    // A delta before the peer baseline cannot establish a trusted list.
    receive(&mut world, set(PEER, 901, 902));
    assert!(!world.resistance.unit_states_known(PEER));
    check(&world, Some((4_321, 11_520)), 80);
    receive(&mut world, baseline(PEER));
    world.apply(&cast(PEER));
    for (current, maximum) in [(7_000, 9_000), (6_000, 9_000), (6_000, 10_000)] {
        let update = receive(&mut world, set(PEER, current, maximum));
        feed.state(&update, peer, &world);
        assert_eq!(
            world.resistance.unit_state_totals(PEER),
            [(350, 387), (351, 1), (361, current), (362, maximum)]
        );
        check(&world, Some((4_321, 11_520)), 80);
        assert_eq!(feed.snapshot(|o| o == owner), stale);
    }
    // Same numeric ID, different unit type. Neither holder loses Ward.
    let foreign = receive(
        &mut world,
        StateMessage::Off {
            unit_type: 1,
            unit_id: ME,
            state: WARD,
        },
    );
    feed.state(&foreign, owner, &world);
    check(&world, Some((4_321, 11_520)), 80);
    assert_eq!(feed.snapshot(|o| o == owner), stale);
    let clear = receive(&mut world, baseline(ME));
    feed.state(&clear, owner, &world);
    check(&world, None, 80);
    assert!(feed.snapshot(|o| o == owner).is_empty());
    assert_eq!(world.resistance.unit_states(PEER), Some(vec![WARD]));

    let fresh = receive(&mut world, set(ME, 11_520, 11_520));
    feed.state(&fresh, owner, &world);
    assert!(!stale[0].take());
    let off = receive(
        &mut world,
        StateMessage::Off {
            unit_type: PLAYER,
            unit_id: PEER,
            state: WARD,
        },
    );
    feed.state(&off, peer, &world);
    assert_eq!(world.resistance.unit_states(PEER), Some(vec![]));
    check(&world, Some((11_520, 11_520)), 80);
    let remaining = feed.snapshot(|_| true);
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].owner, owner);
    assert!(remaining[0].take());
}

#[test]
fn ward_presence_does_not_supply_missing_amounts() {
    let mut world = start();
    receive(&mut world, set(ME, 0, 11_520));
    check(&world, Some((0, 11_520)), 80);

    // A list-free baseline confirms presence only. It cannot provide
    // either previous value, even if the previous current value was zero.
    receive(
        &mut world,
        StateMessage::All {
            unit_type: PLAYER,
            unit_id: ME,
            states: vec![(WARD, None)],
        },
    );
    assert_eq!(world.resistance.player_state(WARD), Some(true));
    let states = world.resistance.states.as_ref().unwrap();
    assert!(states.observe_state(WARD).unwrap().unwrap().is_empty());
    assert!(states.stats().unwrap().is_empty());
    receive(&mut world, baseline(ME));
    check(&world, None, 80);
}

#[path = "ward_receipts/play_recast.rs"]
mod ward;
