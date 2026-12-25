//! A linked ground effect belongs to a confirmed state on the summoned monster.
//! Bind Demon shares its overlay name but has a different state and lifetime.

use super::{
    OverlayAsset, OverlayAttachment, ClientWorld, OverlayCommand, NoOverlayMonsters, OverlayRecipient, ServerUnitId, aura_turn_on,
};
use crate::wire::state_overlays::StateOverlayCue as Cue;

pub(super) const STATE: u16 = 214;

pub(super) fn command(
    cue: &Cue,
    world: &ClientWorld,
    confirm: impl FnOnce(u16, &str) -> Option<OverlayAsset>,
) -> Option<OverlayCommand> {
    let (id, rows, start) = match cue {
        Cue::Set {
            unit: (1, id),
            state: STATE,
            cast: None,
            holds,
            linked: true,
        } => (*id, holds, true),
        Cue::Off {
            unit: (1, id),
            state: STATE,
            removal: None,
            ends,
        } => (*id, ends, false),
        _ => return None,
    };
    let [row] = rows.as_slice() else { return None };
    let unit = world.monsters.get(ServerUnitId(id))?;
    let monster = unit.class.id.as_deref()?;
    if !matches!(unit.class.class.0, 742..=744) {
        return None;
    }
    let asset = confirm(STATE, monster)?;
    if row.id != asset.id
        || !row.name.eq_ignore_ascii_case(asset.name)
        || !row.path.eq_ignore_ascii_case(asset.definition)
    {
        return None;
    }
    let owner = OverlayRecipient::Monster { id, spawn: unit.spawn };
    // A death retires this state after the registry has changed mode.
    if !start {
        return Some(OverlayCommand::Cut(owner, asset.id));
    }
    if !unit.alive() || NoOverlayMonsters::installed()?.has(monster) {
        return None;
    }
    Some(OverlayCommand::Hold(OverlayAttachment {
        owner,
        asset,
        aura: aura_turn_on().then_some(STATE),
    }))
}

#[cfg(test)]
mod tests {
    use super::super::{HeldSet, StateHolds, aura_turn, state_commands};
    use super::*;
    use crate::wire::{
        Facts,
        state_cues::{StateCues, StateRows},
        state_overlays::OverlayRows,
    };
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, UnitRef, mode};
    use d2_gs::unit_states::StateMessage;

    const ID: u32 = 55;
    const GROUND: OverlayAsset = OverlayAsset {
        id: 304,
        name: "warlockdemonground",
        definition: "data/hd/overlays/warlock/warlockdemonground.json",
    };

    // Exercise the state path without setting the engine's process-wide native registration.
    fn confirmed(state: u16, monster: &str) -> Option<OverlayAsset> {
        (state == STATE && matches!(monster, "wargoatman" | "warbighead" | "warputriddefiler")).then_some(GROUND)
    }

    fn assign(world: &mut ClientWorld, class: u16, mode: u8) {
        world.apply(&WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(ID),
            class: MonsterClassId(class),
            position: Position { x: 14, y: 20 },
            life: Life128(128),
            bits: vec![mode],
        })));
    }

    fn resolve(cues: &mut StateCues) -> Cue {
        let pending = std::mem::take(&mut cues.overlays);
        assert_eq!(pending.len(), 1);
        let mut missing = Default::default();
        let cue = OverlayRows::installed().unwrap().resolve(&pending[0], &mut missing);
        assert!(missing.is_empty());
        cue
    }

    fn receive(cues: &mut StateCues, world: &ClientWorld, message: StateMessage) -> Cue {
        let bytes = message.to_server_message(|_| None).unwrap().encode();
        let facts = Facts { world, now_ms: 0 };
        cues.on_frame(&bytes, &facts, |_| false, StateRows::installed(), false);
        assert_eq!(cues.unreadable, 0);
        resolve(cues)
    }

    fn on() -> StateMessage {
        StateMessage::On {
            unit_type: 1,
            unit_id: ID,
            state: STATE,
        }
    }

    #[test]
    fn installed_ground_reveal_refresh_and_off_use_the_named_row() {
        d2r_assets::gamefiles::require();
        let rows = StateRows::installed().unwrap();
        let state = rows.row(STATE).unwrap();
        assert_eq!(state.name, GROUND.name);
        assert!(state.overlay.aura && !state.overlay.no_overlays && !state.mon_stay_death);
        assert!(aura_turn::turn_states(rows).contains(&STATE));
        let table = OverlayRows::installed().unwrap();
        let row = table.pick(GROUND.name, ID).unwrap();
        assert_eq!(
            (row.id, row.name.as_str(), row.path.as_str()),
            (GROUND.id, GROUND.name, GROUND.definition)
        );
        assert_ne!(table.by_id(GROUND.id).unwrap().name, GROUND.name);
        for class in [742, 743, 744] {
            let mut world = ClientWorld::new("Owner");
            assign(&mut world, class, mode::NEUTRAL);
            let mut cues = StateCues::default();
            let mut order = StateHolds::default();
            let mut held = HeldSet::default();
            let owner = OverlayRecipient::Monster { id: ID, spawn: 1 };
            let hold = OverlayCommand::Hold(OverlayAttachment {
                owner,
                asset: GROUND,
                aura: Some(STATE),
            });
            let baseline = StateMessage::All {
                unit_type: 1,
                unit_id: ID,
                states: vec![(STATE, None)],
            };
            let refresh = StateMessage::Set {
                unit_type: 1,
                unit_id: ID,
                state: STATE,
                stats: vec![],
            };
            for (i, msg) in [baseline, on(), refresh].into_iter().enumerate() {
                let cue = receive(&mut cues, &world, msg);
                assert_eq!(command(&cue, &world, confirmed), Some(hold));
                let commands = order.admit(0, &cue, vec![hold], None);
                assert_eq!(commands.len(), usize::from(i == 0));
                for cmd in &commands {
                    held.apply(cmd);
                }
                assert_eq!(held.commands(), [hold]);
            }
            let off = receive(
                &mut cues,
                &world,
                StateMessage::Off {
                    unit_type: 1,
                    unit_id: ID,
                    state: STATE,
                },
            );
            let cut = command(&off, &world, confirmed).unwrap();
            assert_eq!(cut, OverlayCommand::Cut(owner, GROUND.id));
            for cmd in order.admit(1, &off, vec![cut], None) {
                held.apply(&cmd);
            }
            assert!(held.commands().is_empty());
            assert!(cues.sounds.is_empty());
        }
    }

    #[test]
    fn installed_ground_rejects_unconfirmed_wrong_or_unlinked_rows() {
        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Owner");
        assign(&mut world, 742, mode::NEUTRAL);
        let cue = receive(&mut StateCues::default(), &world, on());
        assert!(command(&cue, &world, confirmed).is_some());
        assert_eq!(command(&cue, &world, |_, _| None), None);
        assert!(state_commands(&cue, &world, |_| None).is_empty());
        for case in 0..6 {
            let mut wrong = cue.clone();
            let Cue::Set {
                unit,
                state,
                holds,
                linked,
                ..
            } = &mut wrong
            else {
                panic!("expected state set")
            };
            match case {
                0 => *state = 207,
                1 => unit.0 = 0,
                2 => *linked = false,
                3 => holds[0].id = 305,
                4 => holds[0].name.clear(),
                _ => holds[0].path.clear(),
            }
            assert_eq!(command(&wrong, &world, |_, _| Some(GROUND)), None);
        }
        assign(&mut world, 2, mode::NEUTRAL);
        assert_eq!(command(&cue, &world, |_, _| Some(GROUND)), None);
    }

    #[test]
    fn installed_ground_death_retirement_and_reset_follow_the_spawn() {
        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Owner");
        assign(&mut world, 744, mode::NEUTRAL);
        let mut cues = StateCues::default();
        let set = receive(&mut cues, &world, on());
        let old = OverlayRecipient::Monster { id: ID, spawn: 1 };
        let mut held = HeldSet::default();
        held.apply(&command(&set, &world, confirmed).unwrap());
        world.monsters.apply(&MonsterPacket::Action {
            id: ServerUnitId(ID),
            action: 8,
            position: Position { x: 14, y: 20 },
            mode_data: 0,
            hit_class: 0,
        });
        assert!(!world.monsters.get(ServerUnitId(ID)).unwrap().alive());
        assert_eq!(command(&set, &world, confirmed), None);
        assert!(
            cues.on_monster_death(
                ID,
                &Facts {
                    world: &world,
                    now_ms: 0
                },
                StateRows::installed()
            )
            .0
        );
        let cut = command(&resolve(&mut cues), &world, confirmed).unwrap();
        assert_eq!(cut, OverlayCommand::Cut(old, GROUND.id));
        held.apply(&cut);
        assert!(held.commands().is_empty());
        cues.on_removed(1, ID);
        assert_eq!(
            state_commands(&resolve(&mut cues), &world, |_| None),
            [OverlayCommand::Retire(old)]
        );
        world.apply(&WorldEvent::Monster(MonsterPacket::Removed {
            unit: UnitRef {
                unit_type: 1,
                id: ServerUnitId(ID),
            },
        }));
        assert_eq!(command(&set, &world, confirmed), None);
        assign(&mut world, 743, mode::NEUTRAL);
        let new = command(&receive(&mut cues, &world, on()), &world, confirmed).unwrap();
        let next = OverlayRecipient::Monster { id: ID, spawn: 2 };
        assert!(matches!(new, OverlayCommand::Hold(a) if a.owner == next));
        held.apply(&new);
        held.apply(&OverlayCommand::Retire(old));
        assert_eq!(held.commands(), [new]);
        cues.reset_act();
        let reset = state_commands(&resolve(&mut cues), &world, |_| None);
        assert_eq!(reset, [OverlayCommand::Reset]);
        held.apply(&reset[0]);
        assert!(held.commands().is_empty());
    }

    #[test]
    fn installed_warlock_debuff_and_link_state_holds_emit_and_cut() {
        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Owner");
        // Fallen (class 19, living demon enemy) receiving Warlock target/link states.
        assign(&mut world, 19, mode::NEUTRAL);
        let owner = OverlayRecipient::Monster { id: ID, spawn: 1 };
        for (state, overlay_id, overlay_name) in [
            (199u16, 299u16, "hexbanedebuff"),
            (201, 300, "hexsyphondebuff"),
            (207, 305, "warlockdemontorso"),
            (210, 311, "healthlink"),
            (212, 307, "death_mark"),
            (215, 305, "warlockdemontorso"),
            (217, 313, "hexpurgedebuff"),
        ] {
            let mut cues = StateCues::default();
            let set = receive(
                &mut cues,
                &world,
                StateMessage::On {
                    unit_type: 1,
                    unit_id: ID,
                    state,
                },
            );
            let cmds = state_commands(&set, &world, |_| None);
            assert!(
                cmds.iter().any(|c| matches!(
                    c,
                    OverlayCommand::Hold(a) if a.owner == owner && a.asset.id == overlay_id && a.asset.name == overlay_name
                )),
                "state {state} missing Hold for {overlay_name} ({overlay_id}): {cmds:?}"
            );
            let off = receive(
                &mut cues,
                &world,
                StateMessage::Off {
                    unit_type: 1,
                    unit_id: ID,
                    state,
                },
            );
            let cuts = state_commands(&off, &world, |_| None);
            assert!(
                cuts.iter().any(|c| matches!(c, OverlayCommand::Cut(o, id) if *o == owner && *id == overlay_id)),
                "state {state} missing Cut for {overlay_name} ({overlay_id}): {cuts:?}"
            );
        }
    }

    #[test]
    #[ignore = "requires installed D2R 3.4 game files (D2R_GAME_FILES)"]
    fn installed_apocalypse_0x11_overlay_296_binds_to_target_monster() {
        use super::super::bind_overlay;
        use crate::wire::unit_overlays::{self, UnitOverlays};

        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Owner");
        assign(&mut world, 2, mode::NEUTRAL);
        let facts = Facts { world: &world, now_ms: 0 };
        let rows = OverlayRows::installed().expect("installed overlay.txt");
        let mut queue = UnitOverlays::default();
        let pkt = [&[0x11u8, 1][..], &ID.to_le_bytes(), &296u16.to_le_bytes()].concat();
        assert!(queue.on_frame(&pkt, &facts, |_| false, Some(rows.len())));
        let mut missing = Vec::new();
        let cues = unit_overlays::resolve(std::mem::take(&mut queue.pending), rows, &mut missing);
        assert!(missing.is_empty(), "missing: {missing:?}");
        assert_eq!(cues.len(), 1);
        let bound = bind_overlay(&cues[0], &world, |_| None).expect("apocalypse 296 must bind");
        assert_eq!(bound.owner, OverlayRecipient::Monster { id: ID, spawn: 1 });
        assert_eq!(bound.asset.id, 296);
        assert_eq!(bound.asset.name, "apocalypse");
        assert_eq!(bound.asset.definition, "data/hd/overlays/common/apocalypse.json");
    }

    #[test]
    #[ignore = "requires installed D2R 3.4 game files (D2R_GAME_FILES)"]
    fn installed_engorge_0x11_overlay_302_binds_to_summoned_demon() {
        use super::super::bind_overlay;
        use crate::wire::unit_overlays::{self, UnitOverlays};

        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Owner");
        assign(&mut world, 742, mode::NEUTRAL);
        let facts = Facts { world: &world, now_ms: 0 };
        let rows = OverlayRows::installed().expect("installed overlay.txt");
        let mut queue = UnitOverlays::default();
        let pkt = [&[0x11u8, 1][..], &ID.to_le_bytes(), &302u16.to_le_bytes()].concat();
        assert!(queue.on_frame(&pkt, &facts, |_| false, Some(rows.len())));
        let mut missing = Vec::new();
        let cues = unit_overlays::resolve(std::mem::take(&mut queue.pending), rows, &mut missing);
        assert!(missing.is_empty(), "missing: {missing:?}");
        assert_eq!(cues.len(), 1);
        let bound = bind_overlay(&cues[0], &world, |_| None).expect("engorgecast 302 must bind");
        assert_eq!(bound.owner, OverlayRecipient::Monster { id: ID, spawn: 1 });
        assert_eq!(bound.asset.id, 302);
        assert_eq!(bound.asset.name, "engorgecast");
        assert_eq!(bound.asset.definition, "data/hd/overlays/warlock/engorgecast.json");
    }
}
