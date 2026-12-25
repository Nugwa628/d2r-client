//! Pet portraits for negotiated Warlock rosters. A snapshot confirms membership even
//! before a monster enters view. It never creates a world unit or supplies its life.

use crate::monsters::MonsterRegistry;
use crate::ui::pets::{self, PetPortrait, PetTypes};
use crate::wire::native::NativeView;
use crate::world::ClientWorld;
use d2_gs::d2r::WarlockMinion;
use d2_gs::hirelings::PetSession;
use d2_gs::monsters::ServerUnitId;

/// Called only in D2R mode. The wire view already enforces negotiation and owner cleanup.
pub fn inputs(world: &ClientWorld, native: &NativeView) -> Vec<PetPortrait> {
    inputs_with_states(world, native, &[])
}

/// [`inputs`] with confirmed server unit states (`STATE_POISON`) applied to both classic pets and Warlock demons.
pub fn inputs_with_states(
    world: &ClientWorld,
    native: &NativeView,
    unit_states: &[((u8, u32), Vec<u16>)],
) -> Vec<PetPortrait> {
    let Some(player) = world.player_id.filter(|_| pets::enabled()) else {
        return Vec::new();
    };
    let Some(types) = PetTypes::installed() else {
        return Vec::new();
    };
    portraits_with_states(types, player, native, &world.pets, &world.monsters, unit_states)
}

#[cfg(test)]
fn portraits(
    types: &PetTypes,
    player: u32,
    native: &NativeView,
    session: &PetSession,
    monsters: &MonsterRegistry,
) -> Vec<PetPortrait> {
    portraits_with_states(types, player, native, session, monsters, &[])
}

fn portraits_with_states(
    types: &PetTypes,
    player: u32,
    native: &NativeView,
    session: &PetSession,
    monsters: &MonsterRegistry,
    unit_states: &[((u8, u32), Vec<u16>)],
) -> Vec<PetPortrait> {
    let mut out = pets::portraits_with_poison(
        types,
        session.entries(),
        player,
        |id| session.life_percent(id),
        |id| pets::unit_poisoned(unit_states, 1, id),
    );
    // The full roster replaces these two rows, including on an empty update.
    // A surviving ordinary assignment must not resurrect a removed portrait.
    out.retain(|p| {
        let kind = &types.rows[usize::from(p.pet_type)].kind;
        !kind.eq_ignore_ascii_case("demon") && !kind.eq_ignore_ascii_case("binddemon")
    });
    let Some(state) = native.warlock_state.get(&player).filter(|s| s.owner_id == player) else {
        return out;
    };

    // Owner snapshots are replaced independently. While a unit is claimed by
    // two owners, neither can safely display its portrait or its life. The same
    // applies if one list disagrees about the unit's class or binding.
    let disputed = |m: &WarlockMinion| {
        native.warlock_state.iter().any(|(&owner, roster)| {
            roster.minions.iter().any(|other| {
                other.unit_id == m.unit_id
                    && (owner != player || other.class_id != m.class_id || other.bound != m.bound)
            })
        })
    };

    for (index, row) in types.rows.iter().enumerate() {
        let bound = row.kind.eq_ignore_ascii_case("binddemon");
        if !bound && !row.kind.eq_ignore_ascii_case("demon") {
            continue;
        }
        let Ok(pet_type) = u8::try_from(index) else { break };
        let mut group = state.minions.iter().enumerate().filter_map(|(i, m)| {
            if m.bound != bound || state.minions[..i].iter().any(|prior| prior.unit_id == m.unit_id) || disputed(m) {
                return None;
            }
            portrait(row, pet_type, player, m, session, monsters, unit_states)
        });
        // Presentation hypothesis for icontype 3: separate bars in packet order,
        // even for two summons of the same class. Type 1 keeps one portrait.
        match row.icon_type {
            3 => out.extend(group),
            1 => out.extend(group.next_back()),
            _ => {}
        }
    }
    out.sort_by_key(|p| p.pet_type);
    out
}

fn portrait(
    row: &pets::PetTypeRow,
    pet_type: u8,
    player: u32,
    minion: &WarlockMinion,
    session: &PetSession,
    monsters: &MonsterRegistry,
    unit_states: &[((u8, u32), Vec<u16>)],
) -> Option<PetPortrait> {
    let id = minion.unit_id;
    let unit = monsters.get(ServerUnitId(id));
    // A monster assignment can identify a hireling before the pet list arrives.
    // The optional stored owner carries only the low 28 player GUID bits. It
    // can disprove a match but cannot establish membership in the roster.
    const OWNER_BITS: u32 = 0x0fff_ffff;
    if unit.is_some_and(|u| {
        !u.alive()
            || u.class.class.0 != minion.class_id
            || u.unique_info().is_some_and(|info| info.hireling_owner.is_some())
            || u.stored_owner
                .is_some_and(|owner| (owner & OWNER_BITS) != (player & OWNER_BITS))
    }) {
        return None;
    }
    let assignment = session.entries().iter().find(|p| p.pet == id);
    if assignment.is_some_and(|p| p.owner != player || p.monster_class != minion.class_id || p.pet_type != pet_type) {
        return None;
    }
    // Prefer a matching current pet percentage. Otherwise use only the registry's
    // confirmed 128-scale life. A missing value leaves the bar hidden.
    let percent = session
        .assignment(id)
        .and_then(|_| session.life_percent(id))
        .or_else(|| {
            let life = unit?.life;
            (life.0 <= 128).then(|| (life.fraction() * 100.0).round() as u16)
        });
    Some(PetPortrait {
        pet_type,
        icon: row.icon(minion.class_id)?.to_owned(),
        name_key: row.name_key(minion.class_id).to_owned(),
        count: None,
        life_percent: percent.filter(|p| row.draw_hp && (1..=100).contains(p)),
        poisoned: pets::unit_poisoned(unit_states, 1, id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::d2gs::Position;
    use d2_gs::d2r::WarlockState;
    use d2_gs::hirelings::PetPacket;
    use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, mode};

    fn types() -> PetTypes {
        PetTypes::parse(concat!(
            "pet type\ticontype\tdrawhp\tname\tbaseicon\tmclass1\tmicon1\toverridename1\n",
            "none\n",
            "demon\t3\t1\tgeneric\tdefault\t42\tfirst\tclass_key\n",
            "wolf\t2\t1\twolf_key\twolf\n",
            "binddemon\t1\t1\tbound_key\tbound\n",
        ))
        .unwrap()
    }

    fn minion(unit_id: u32, class_id: u16, bound: bool) -> WarlockMinion {
        WarlockMinion {
            unit_id,
            class_id,
            skill_id: match (bound, class_id) {
                (true, _) => 382,
                (false, 743) => 376,
                (false, 744) => 377,
                _ => 373,
            },
            skill_level: 1,
            bound,
        }
    }

    fn roster(minions: Vec<WarlockMinion>) -> NativeView {
        let mut view = NativeView::default();
        view.warlock_state.insert(1, WarlockState { owner_id: 1, minions });
        view
    }

    fn assign(session: &mut PetSession, owner: u32, pet: u32, pet_type: u8, monster_class: u16) {
        session.apply(&PetPacket::Update {
            added: true,
            owner,
            pet,
            pet_type,
            monster_class,
        });
    }

    fn monster(monsters: &mut MonsterRegistry, id: u32, class: u16, life: u8, mode: u8) {
        monsters.apply(&MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(id),
            class: MonsterClassId(class),
            position: Position { x: 1, y: 2 },
            life: Life128(life),
            bits: vec![mode],
        }));
    }

    #[test]
    fn separate_summons_and_binding_preserve_table_order_and_pet_counts() {
        let mut session = PetSession::new();
        assign(&mut session, 1, 21, 2, 8);
        assign(&mut session, 1, 22, 2, 8);
        assign(&mut session, 2, 23, 2, 8);
        let view = roster(vec![
            minion(6, 42, true),
            minion(3, 42, false),
            minion(4, 44, false),
            minion(5, 42, false),
            minion(3, 42, false),
        ]);
        let mut monsters = MonsterRegistry::new(None);
        monster(&mut monsters, 3, 42, 64, mode::NEUTRAL);
        monster(&mut monsters, 5, 42, 32, mode::NEUTRAL);
        let got = portraits(&types(), 1, &view, &session, &monsters);
        let rows: Vec<_> = got
            .iter()
            .map(|p| {
                (
                    p.pet_type,
                    p.icon.as_str(),
                    p.name_key.as_str(),
                    p.count,
                    p.life_percent,
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                (1, "first", "class_key", None, Some(50)),
                (1, "default", "generic", None, None),
                (1, "first", "class_key", None, Some(25)),
                (2, "wolf", "wolf_key", Some(2), None),
                (3, "bound", "bound_key", None, None),
            ]
        );
    }

    #[test]
    fn owner_replacement_and_clear_override_lingering_assignments() {
        let mut session = PetSession::new();
        assign(&mut session, 1, 3, 1, 42);
        let monsters = MonsterRegistry::new(None);
        let mut view = roster(vec![minion(3, 42, false)]);
        view.warlock_state.insert(
            2,
            WarlockState {
                owner_id: 2,
                minions: vec![minion(9, 44, false)],
            },
        );
        let read = |player, view: &NativeView| portraits(&types(), player, view, &session, &monsters);
        let mine = read(1, &view);
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].life_percent, None);
        let theirs = read(2, &view);
        assert_eq!(theirs.len(), 1);
        assert!(read(7, &view).is_empty());
        view.warlock_state.get_mut(&1).unwrap().minions = vec![minion(8, 44, true)];
        let replaced = read(1, &view);
        assert_eq!(replaced.len(), 1);
        assert_eq!(replaced[0].icon, "bound");
        view.warlock_state.remove(&1);
        assert!(read(1, &view).is_empty());
        assert_eq!(read(2, &view), theirs);
    }

    #[test]
    fn matching_life_only_and_no_bar_for_zero_or_unknown() {
        let mut session = PetSession::new();
        let mut monsters = MonsterRegistry::new(None);
        let view = roster(vec![minion(3, 42, false)]);
        let read = |s: &PetSession, m: &MonsterRegistry| portraits(&types(), 1, &view, s, m);
        assert_eq!(read(&session, &monsters)[0].life_percent, None);
        monster(&mut monsters, 3, 42, 96, mode::NEUTRAL);
        assert_eq!(read(&session, &monsters)[0].life_percent, Some(75));
        assign(&mut session, 1, 3, 1, 42);
        let life = |percent| PetPacket::UnitLife {
            is_player: false,
            percent,
            unit: 3,
            level: 1,
        };
        session.apply(&life(38));
        assert_eq!(read(&session, &monsters)[0].life_percent, Some(38));
        session.apply(&life(0));
        assert_eq!(read(&session, &monsters)[0].life_percent, None);
        session.retire_aim_assignments();
        assert_eq!(read(&session, &monsters)[0].life_percent, Some(75));
        assign(&mut session, 2, 3, 1, 42);
        assert!(read(&session, &monsters).is_empty());
        assign(&mut session, 1, 3, 1, 42);
        monster(&mut monsters, 3, 44, 128, mode::NEUTRAL);
        assert!(read(&session, &monsters).is_empty());
        monster(&mut monsters, 3, 42, 0, mode::DEAD);
        assert!(read(&session, &monsters).is_empty());
    }

    fn assigned_actor(class: u16, hireling: Option<u32>, stored_owner: Option<u32>) -> MonsterRegistry {
        use d2_gs::monsters::{AssignBits, AssignStop, UniqueInfo, encode_assign_bits};

        let class = MonsterClassId(class);
        let bits = AssignBits {
            mode: mode::NEUTRAL,
            components: None,
            unique: hireling.map(|owner| UniqueInfo {
                hireling_owner: Some(ServerUnitId(owner)),
                ..Default::default()
            }),
            stored_owner,
            stats: Vec::new(),
            padding_bits: 1,
            stop: AssignStop::Complete,
        };
        let mut monsters = MonsterRegistry::new(None);
        monsters.apply(&MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(9),
            class,
            position: Position { x: 1, y: 2 },
            life: Life128(64),
            bits: encode_assign_bits(class, &bits, None).unwrap(),
        }));
        monsters
    }

    #[test]
    fn roster_cannot_show_a_confirmed_hireling_as_a_bound_demon_before_pet_list() {
        use d2_gs::hirelings::{HirelingAssign, PET_TYPE_HIREABLE};

        let types = types();
        let view = roster(vec![minion(9, 338, true), minion(10, 742, false)]);
        for owner in [1, 2] {
            let monsters = assigned_actor(338, Some(owner), None);
            let mut session = PetSession::new();
            let read = |pets: &PetSession| portraits(&types, 1, &view, pets, &monsters);
            let before = read(&session);
            assert_eq!(before.len(), 1);
            assert_eq!(before[0].pet_type, 1);
            assert_eq!(before[0].life_percent, None);
            session.apply(&PetPacket::Hireling(HirelingAssign {
                pet_type: PET_TYPE_HIREABLE,
                monster_class: 338,
                owner,
                pet: 9,
                name_seed: 1,
                name_string: 2,
            }));
            assert_eq!(read(&session), before);
            assert!(session.local_hireling(owner).is_some());
        }
    }

    #[test]
    fn roster_rejects_another_stored_owner_without_requiring_an_owner_field() {
        let player = 0xf000_0001;
        let mut view = NativeView::default();
        view.warlock_state.insert(
            player,
            WarlockState {
                owner_id: player,
                minions: vec![minion(9, 19, true)],
            },
        );
        let session = PetSession::new();
        let types = types();
        let read = |stored| portraits(&types, player, &view, &session, &assigned_actor(19, None, stored));
        let matching = read(Some(1));
        assert_eq!(matching.len(), 1);
        assert_eq!(matching[0].life_percent, Some(50));
        assert_eq!(read(None), matching);
        assert!(read(Some(2)).is_empty());
        assert!(read(Some(0x0800_0001)).is_empty());
        let no_roster = NativeView::default();
        assert!(portraits(&types, player, &no_roster, &session, &assigned_actor(19, None, Some(1))).is_empty());
    }

    #[test]
    fn installed_repeated_summons_keep_each_owners_life_and_ordinary_counts() {
        d2r_assets::gamefiles::require();
        let types = PetTypes::installed().expect("installed pet types");
        let monsters = MonsterRegistry::new(None);
        for (class, icon) in [(742, "Khazra"), (743, "Tainted"), (744, "Defiler")] {
            let mut session = PetSession::new();
            let mut view = NativeView::default();
            for owner in [1, 2] {
                let first = owner * 10;
                let second = first + 1;
                let bound = first + 2;
                for (id, kind, monster_class) in [(first, 20, class), (second, 20, class), (bound, 21, 19)] {
                    assign(&mut session, owner, id, kind, monster_class);
                    session.apply(&PetPacket::UnitLife {
                        is_player: false,
                        percent: id as u16,
                        unit: id,
                        level: 1,
                    });
                }
                view.warlock_state.insert(
                    owner,
                    WarlockState {
                        owner_id: owner,
                        minions: vec![
                            minion(bound, 19, true),
                            minion(second, class, false),
                            minion(first, class, false),
                        ],
                    },
                );
            }
            assign(&mut session, 1, 30, 12, 421);
            assign(&mut session, 1, 31, 12, 421);
            assign(&mut session, 2, 32, 12, 421);
            let ordinary = pets::portraits(types, session.entries(), 1, |id| session.life_percent(id));
            assert_eq!(ordinary.len(), 3);
            assert_eq!((ordinary[0].count, ordinary[0].life_percent), (Some(2), None));
            assert_eq!((ordinary[1].pet_type, ordinary[1].life_percent), (20, Some(11)));

            let read = |player, view: &NativeView| portraits(types, player, view, &session, &monsters);
            let mine = read(1, &view);
            let peer = read(2, &view);
            assert_eq!(mine[0], ordinary[0]);
            for (list, first) in [(&mine, 10u16), (&peer, 20)] {
                let rows: Vec<_> = list[1..]
                    .iter()
                    .map(|p| (p.icon.as_str(), p.count, p.life_percent))
                    .collect();
                assert_eq!(
                    rows,
                    [
                        (icon, None, Some(first + 1)),
                        (icon, None, Some(first)),
                        ("BindDemon", None, Some(first + 2)),
                    ]
                );
            }
            view.warlock_state.remove(&1);
            assert_eq!(read(1, &view), ordinary[..1]);
            assert_eq!(read(2, &view), peer);
        }
    }

    #[test]
    fn overlapping_owner_lists_hide_only_disputed_summons_and_bind_until_replaced() {
        d2r_assets::gamefiles::require();
        let types = PetTypes::installed().expect("installed pet types");
        let session = PetSession::new();
        let mut monsters = MonsterRegistry::new(None);
        monster(&mut monsters, 31, 742, 64, mode::NEUTRAL);
        monster(&mut monsters, 32, 743, 32, mode::NEUTRAL);
        monster(&mut monsters, 33, 19, 96, mode::NEUTRAL);
        let mut view = roster(vec![
            minion(31, 742, false),
            minion(32, 743, false),
            minion(33, 19, true),
        ]);
        let read = |player, view: &NativeView| portraits(types, player, view, &session, &monsters);
        let original = read(1, &view);
        assert_eq!(
            original.iter().map(|p| p.life_percent).collect::<Vec<_>>(),
            [Some(50), Some(25), Some(75)]
        );
        view.warlock_state.insert(
            2,
            WarlockState {
                owner_id: 2,
                minions: vec![minion(31, 742, false), minion(34, 744, false), minion(33, 19, true)],
            },
        );
        assert_eq!(read(1, &view), original[1..2]);
        let peer = read(2, &view);
        assert_eq!(peer.len(), 1);
        assert_eq!(peer[0].icon, "Defiler");
        assert_eq!(peer[0].life_percent, None);

        // A replacement can resolve one conflict before the other.
        view.warlock_state.get_mut(&1).unwrap().minions.remove(0);
        let moved = read(2, &view);
        assert_eq!(moved, [original[0].clone(), peer[0].clone()]);
        assert_eq!(read(1, &view), original[1..2]);
        view.warlock_state.get_mut(&2).unwrap().minions.truncate(2);
        assert_eq!(read(1, &view), original[1..]);
        assert_eq!(read(2, &view), moved);
    }

    #[test]
    fn contradictory_identity_within_one_list_cannot_depend_on_packet_order() {
        let types = types();
        let session = PetSession::new();
        let monsters = MonsterRegistry::new(None);
        for other in [minion(7, 42, true), minion(7, 44, false)] {
            let mut view = roster(vec![minion(7, 42, false), other, minion(8, 42, false)]);
            for _ in 0..2 {
                let rows = portraits(&types, 1, &view, &session, &monsters);
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].icon, "first");
                view.warlock_state.get_mut(&1).unwrap().minions.reverse();
            }
        }
    }

    #[test]
    fn installed_demon_icons_and_override_keys_resolve() {
        let files = d2r_assets::gamefiles::require();
        let types = PetTypes::installed().expect("installed pet types");
        let view = roster(vec![
            minion(1, 742, false),
            minion(2, 743, false),
            minion(3, 744, false),
            minion(4, 42, true),
        ]);
        let got = portraits(types, 1, &view, &PetSession::new(), &MonsterRegistry::new(None));
        assert_eq!(got.len(), 4);
        for (p, (key, icon)) in got.iter().zip([
            ("WarGoatman", "Khazra"),
            ("Tainted", "Tainted"),
            ("WarDefiler", "Defiler"),
            ("StrUIDemonicServant", "BindDemon"),
        ]) {
            assert_eq!(p.icon, icon);
            assert_eq!(p.name_key, key);
            assert!(pets::name_of(&Default::default(), key).is_some_and(|s| !s.is_empty()));
            let sheet = d2r_ui::hireables_panel::icon_sheet(&p.icon);
            assert!(files.contains(&format!("data/hd/global/ui/{sheet}.sprite")));
            assert_eq!((p.count, p.life_percent), (None, None));
        }
    }

    #[test]
    fn warlock_demons_track_poison_death_consume_and_act_change_without_stale_ghosts() {
        let types = PetTypes::parse(concat!(
            "pet type\ticontype\tdrawhp\tname\tbaseicon\tmclass1\tmicon1\toverridename1\tmclass2\tmicon2\toverridename2\tmclass3\tmicon3\toverridename3\n",
            "none\n",
            "demon\t3\t1\tStrUIDemonicServant\tBindDemon\t743\tTainted\tTainted\t744\tDefiler\tWarDefiler\t742\tKhazra\tWarGoatman\n",
            "binddemon\t1\t1\tStrUIDemonicServant\tBindDemon\n",
        ))
        .unwrap();
        let mut session = PetSession::new();
        let mut monsters = MonsterRegistry::new(None);
        for (id, kind, class, life) in [(10, 1, 742, 128), (11, 1, 743, 64), (12, 1, 744, 32), (13, 2, 19, 96)] {
            assign(&mut session, 1, id, kind, class);
            monster(&mut monsters, id, class, life, mode::NEUTRAL);
        }
        let mut view = roster(vec![
            minion(10, 742, false),
            minion(11, 743, false),
            minion(12, 744, false),
            minion(13, 19, true),
        ]);

        // Poison Goatman (10) and Bind Demon (13); Tainted (11) and Defiler (12) stay unpoisoned.
        let poisoned_states = vec![
            ((1u8, 10u32), vec![pets::STATE_POISON]),
            ((1u8, 13u32), vec![pets::STATE_POISON]),
        ];
        let got = portraits_with_states(&types, 1, &view, &session, &monsters, &poisoned_states);
        let summary: Vec<_> = got
            .iter()
            .map(|p| (p.icon.as_str(), p.name_key.as_str(), p.life_percent, p.poisoned))
            .collect();
        assert_eq!(
            summary,
            [
                ("Khazra", "WarGoatman", Some(100), true),
                ("Tainted", "Tainted", Some(50), false),
                ("Defiler", "WarDefiler", Some(25), false),
                ("BindDemon", "StrUIDemonicServant", Some(75), true),
            ]
        );

        // Clearing poison clears the green tint immediately.
        let cleared = portraits_with_states(&types, 1, &view, &session, &monsters, &[]);
        assert!(cleared.iter().all(|p| !p.poisoned));

        // Death: Defiler (12) enters mode::DEAD -> portrait disappears immediately even before 0xE1 update.
        monster(&mut monsters, 12, 744, 0, mode::DEAD);
        let after_death = portraits_with_states(&types, 1, &view, &session, &monsters, &[]);
        assert_eq!(after_death.len(), 3);
        assert!(after_death.iter().all(|p| p.icon != "Defiler"));

        // Consume: Tainted (11) consumed -> server sends 0x7A add=0 and updated 0xE1 without unit 11.
        session.apply(&PetPacket::Update { added: false, pet_type: 0, monster_class: 0, owner: 0, pet: 11 });
        view.warlock_state.get_mut(&1).unwrap().minions.retain(|m| m.unit_id != 11 && m.unit_id != 12);
        let after_consume = portraits_with_states(&types, 1, &view, &session, &monsters, &[]);
        assert_eq!(after_consume.iter().map(|p| p.icon.as_str()).collect::<Vec<_>>(), ["Khazra", "BindDemon"]);

        // Act transition: old act monsters reset, assignments retire, empty 0xE1 / removal drops every stale portrait.
        monsters.reset_act(1);
        session.retire_aim_assignments();
        let after_act_wait = portraits_with_states(&types, 1, &view, &session, &monsters, &[]);
        assert_eq!(
            after_act_wait.iter().map(|p| (p.icon.as_str(), p.life_percent)).collect::<Vec<_>>(),
            [("Khazra", None), ("BindDemon", None)],
            "retired act assignments never show stale previous-act HP"
        );
        view.warlock_state.remove(&1);
        assert!(portraits_with_states(&types, 1, &view, &session, &monsters, &[]).is_empty());
    }
}
