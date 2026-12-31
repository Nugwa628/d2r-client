//! Party markers for the 1.14d automap. Packet 0x90 updates the roster position by GUID.
//! Packet 0x7F updates player life and area when byte 1 is set, otherwise it updates a pet.
//! Ignore positions for unknown roster members.
//!
//! The classic query covers off-screen members of the local party (party id other than 0xFFFF)
//! when party display is enabled. It requires the same act, clips the cross to the automap and
//! optionally centres the name below it. Positions and areas default to zero until updated.
//! Town ids 1, 40, 75, 103 and 109 start successive acts. Levels 0 and 1024 or higher map to act 0.
//!
//! The connected HUD requires paired areas and points, the current roster and a common automap layer.
//!
//! Off switch: `D2R_CLIENT_AUTOMAP_PARTY=0` (no member is listed).

use std::collections::BTreeMap;
use std::sync::OnceLock;

pub const OFF_ENV: &str = "D2R_CLIENT_AUTOMAP_PARTY";
/// Town level ids followed by the exclusive upper bound.
const TOWN_IDS: [u32; 6] = [1, 40, 75, 103, 109, 1024];
/// No party in the roster.
pub const NO_PARTY: u16 = 0xFFFF;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var(OFF_ENV).map_or(true, |v| v != "0"))
}

/// Zero-based act for a level id.
pub fn act_of_level(level: u32) -> u8 {
    let mut act = 1;
    while level >= TOWN_IDS[act] {
        act += 1;
        if act > 5 {
            return 0;
        }
    }
    (act - 1) as u8
}

/// One roster member as the automap reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Member<'a> {
    pub player: u32,
    pub name: &'a str,
    /// The roster party id; None is 0xFFFF.
    pub party: Option<u16>,
}

/// One cross on the automap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PartyMarker {
    pub player: u32,
    pub name: String,
    /// The roster position in map coordinates (subtiles), (0, 0) before any 0x90.
    pub at: (u32, u32),
    /// The roster area (0 before any 0x7F).
    pub area: u16,
    /// Draw the name under the cross.
    pub named: bool,
}

/// The automap options the rule reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Show party members on the automap.
    pub party: bool,
    /// Show party member names.
    pub names: bool,
}

/// Connected position publication. The HUD binds this to the plan it actually draws.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmedView {
    pub world: crate::world_feed::WorldIdentity,
    pub level: u16,
    pub local: u32,
    pub party: u16,
    pub roster_revision: u64,
    /// Player GUID to the last area and a position received after that area was established.
    pub points: BTreeMap<u32, (u16, [u32; 2])>,
}

/// The area-custody reducer retires old positions on scope changes. Its paired facts can
/// be published only with an explicit local level and the matching current party.
pub(super) fn confirmed_view(
    world: crate::world_feed::WorldIdentity,
    level: u16,
    roster: &crate::party_feed::PartyView,
    areas: &BTreeMap<u32, u16>,
    positions: &BTreeMap<u32, (u32, u32)>,
) -> Option<ConfirmedView> {
    let party = roster.local_party.filter(|&party| party != NO_PARTY)?;
    let in_act = |id: u16| (1..1024).contains(&id) && act_of_level(u32::from(id)) == world.act;
    if !in_act(level) {
        return None;
    }
    let points: BTreeMap<_, _> = roster.members.iter().filter_map(|m| {
        let &area = areas.get(&m.player)?;
        if m.player == roster.local || m.party != Some(party) || !in_act(area) || m.area.is_some_and(|id| id != area) {
            return None;
        }
        let &(x, y) = positions.get(&m.player)?;
        Some((m.player, (area, [x, y])))
    }).collect();
    if points.is_empty() {
        return None;
    }
    Some(ConfirmedView { world, level, local: roster.local, party, roster_revision: roster.revision, points })
}

/// Roster markers for the local player's room level.
pub fn markers<'a>(
    local_party: Option<u16>,
    local_level: u32,
    members: impl IntoIterator<Item = Member<'a>>,
    in_view: impl Fn(u32) -> bool,
    areas: &BTreeMap<u32, u16>,
    positions: &BTreeMap<u32, (u32, u32)>,
    options: Options,
) -> Vec<PartyMarker> {
    let Some(party) = local_party.filter(|&p| p != NO_PARTY) else { return Vec::new() };
    if !options.party {
        return Vec::new();
    }
    let act = act_of_level(local_level);
    members
        .into_iter()
        .filter(|m| m.party == Some(party) && !in_view(m.player))
        .filter_map(|m| {
            let area = areas.get(&m.player).copied().unwrap_or(0);
            (act_of_level(u32::from(area)) == act).then(|| PartyMarker {
                player: m.player,
                name: m.name.to_owned(),
                at: positions.get(&m.player).copied().unwrap_or((0, 0)),
                area,
                named: options.names,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_automap_party_keeps_player_area_and_retires_old_points() {
        use crate::wire::Wire;
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{Position, WorldEvent, decode_world_typed};
        use d2_gs::d2gs_messages::{ServerMessage, s2c};
        use d2_gs::hirelings::PetPacket;
        use d2_gs::party_roster::{PlayerJoin, RosterPacket};

        const LOCAL: u32 = 1;
        const ALLY: u32 = 2;
        // The two retained position frames carry a player GUID and subtiles, without an area.
        const FIRST: &[u8] = &[0x90, 2, 0, 0, 0, 0xd8, 0x10, 0, 0, 0x4b, 0x16, 0, 0];
        const SECOND: &[u8] = &[0x90, 2, 0, 0, 0, 0xe0, 0x10, 0, 0, 0x46, 0x16, 0, 0];
        let join = |player, name: &[u8]| WorldEvent::Roster(RosterPacket::Join(PlayerJoin {
            player, class: 1, name: name.to_vec(), level: 12, party: 3, unknown_1c: 0,
            party_flags: 0, guild_flags: 0, guild_tag: Vec::new(), guild_name: Vec::new(),
        }));
        let area = |is_player, unit_id, area| ServerMessage::AllyPartyInfo(s2c::AllyPartyInfo {
            is_player, life_percent: 100, unit_id, area,
        }).encode();
        let remove = |unit_type| ServerMessage::RemoveUnit(s2c::RemoveUnit { unit_type, unit_id: ALLY }).encode();
        let mut world = ClientWorld::new("Sage");
        let mut wire = Wire::new();
        let step = |wire: &mut Wire, world: &mut ClientWorld, event: &WorldEvent, raw: &[u8]| {
            wire.before_world(world, event);
            world.apply(event);
            assert!(wire.session_step(world, event, raw, 0).is_none());
        };
        let feed = |wire: &mut Wire, world: &mut ClientWorld, raw: &[u8]| {
            let (event, consumed) = decode_world_typed(raw).unwrap().unwrap();
            assert_eq!(consumed, raw.len());
            step(wire, world, &event, raw);
            event
        };

        step(&mut wire, &mut world, &WorldEvent::PlayerAssigned {
            id: LOCAL, class: 1, name: b"Sage\0".as_slice().into(), position: Position { x: 180, y: 200 },
        }, &[]);
        step(&mut wire, &mut world, &join(LOCAL, b"Sage"), &[]);
        assert!(matches!(feed(&mut wire, &mut world, &area(1, ALLY as i32, 1)),
            WorldEvent::Pet(PetPacket::UnitLife { is_player: true, unit: ALLY, level: 1, .. })));
        assert!(wire.units.party_areas.is_empty(), "no known roster player");
        step(&mut wire, &mut world, &join(ALLY, b"Ally"), &[]);
        let party = crate::party_feed::view(&world.party, None).unwrap();
        assert_eq!(party.local_party, Some(3));
        assert_eq!((party.members[0].player, party.members[0].party), (ALLY, Some(3)));
        feed(&mut wire, &mut world, FIRST);
        feed(&mut wire, &mut world, &area(0, ALLY as i32, 1));
        assert!(wire.units.party_areas.is_empty(), "same numeric GUID in the pet lane");
        assert_eq!(wire.units.party_positions[&ALLY], (4312, 5707));

        feed(&mut wire, &mut world, &area(1, ALLY as i32, 1));
        assert_eq!(world.ally_life.percent(ALLY), Some(100), "existing life reader also received it");
        assert_eq!(wire.units.party_areas[&ALLY], 1);
        assert!(!wire.units.party_positions.contains_key(&ALLY), "area learning cannot tag the preceding point");
        feed(&mut wire, &mut world, SECOND);
        feed(&mut wire, &mut world, &area(1, ALLY as i32, 1));
        assert_eq!(wire.units.party_positions[&ALLY], (4320, 5702), "same area leaves the new point intact");
        feed(&mut wire, &mut world, &remove(1));
        assert_eq!(wire.units.party_positions[&ALLY], (4320, 5702), "monster removal is independent");
        feed(&mut wire, &mut world, &area(1, ALLY as i32, 3));
        assert_eq!(wire.units.party_areas[&ALLY], 3);
        assert!(!wire.units.party_positions.contains_key(&ALLY), "same-act travel retires the old point");
        feed(&mut wire, &mut world, FIRST);
        feed(&mut wire, &mut world, &remove(0));
        assert_eq!(wire.units.party_areas[&ALLY], 3, "roster survives view loss");
        assert_eq!(wire.units.party_positions[&ALLY], (4312, 5707), "position belongs to the roster");

        feed(&mut wire, &mut world, FIRST);
        feed(&mut wire, &mut world, &[0x8d, 2, 0, 0, 0, 0xff, 0xff]);
        assert!(wire.units.party_areas.is_empty() && wire.units.party_positions.is_empty());
        feed(&mut wire, &mut world, &[0x8d, 2, 0, 0, 0, 3, 0]);
        feed(&mut wire, &mut world, &area(1, ALLY as i32, 3));
        feed(&mut wire, &mut world, SECOND);
        feed(&mut wire, &mut world, &[0x8d, 1, 0, 0, 0, 4, 0]);
        assert!(wire.units.party_areas.is_empty() && wire.units.party_positions.is_empty());
        feed(&mut wire, &mut world, &[0x8d, 1, 0, 0, 0, 3, 0]);
        feed(&mut wire, &mut world, &area(1, ALLY as i32, 3));
        feed(&mut wire, &mut world, SECOND);
        feed(&mut wire, &mut world, &[0x5c, 2, 0, 0, 0]);
        step(&mut wire, &mut world, &join(ALLY, b"New"), &[]);
        assert!(wire.units.party_areas.is_empty() && wire.units.party_positions.is_empty());

        let identity = crate::world_feed::WorldIdentity { act: 0, area: 1, seed: 7 };
        let publication = |wire: &Wire, world: &ClientWorld, level| {
            let roster = crate::party_feed::view(&world.party, None)?;
            confirmed_view(identity, level, &roster, &wire.units.party_areas, &wire.units.party_positions)
        };
        feed(&mut wire, &mut world, &area(1, ALLY as i32, 3));
        feed(&mut wire, &mut world, SECOND);
        assert_eq!(publication(&wire, &world, 3).unwrap().points[&ALLY], (3, [4320, 5702]));
        feed(&mut wire, &mut world, &area(1, ALLY as i32, 27));
        assert!(publication(&wire, &world, 26).is_none(), "a level change invalidates the old coordinate");
        feed(&mut wire, &mut world, FIRST);
        let view = publication(&wire, &world, 26).unwrap();
        assert_eq!(view.level, 26);
        assert_eq!(view.points[&ALLY], (27, [4312, 5707]));
        // An update can precede view loss. There is no guarantee that the next
        // position update will arrive in the same frame as the removal.
        step(&mut wire, &mut world, &WorldEvent::PlayerAssigned {
            id: ALLY, class: 1, name: b"New".to_vec(), position: Position { x: 4312, y: 5707 },
        }, &[]);
        feed(&mut wire, &mut world, SECOND);
        feed(&mut wire, &mut world, &remove(0));
        assert_eq!(publication(&wire, &world, 26).unwrap().points[&ALLY], (27, [4320, 5702]));
        feed(&mut wire, &mut world, FIRST);
        assert_eq!(publication(&wire, &world, 26).unwrap().points[&ALLY], (27, [4312, 5707]));
        for invalid in [0, 40, 1024] {
            assert!(publication(&wire, &world, invalid).is_none());
            feed(&mut wire, &mut world, &area(1, ALLY as i32, invalid));
            feed(&mut wire, &mut world, SECOND);
            assert!(publication(&wire, &world, 26).is_none());
        }
        feed(&mut wire, &mut world, &[0x5c, 1, 0, 0, 0]);
        assert!(wire.units.party_areas.is_empty() && wire.units.party_positions.is_empty());
        step(&mut wire, &mut world, &join(LOCAL, b"Sage"), &[]);
        assert!(publication(&wire, &world, 3).is_none(), "a reused local party cannot inherit its former points");

        feed(&mut wire, &mut world, &area(1, ALLY as i32, 3));
        feed(&mut wire, &mut world, FIRST);
        feed(&mut wire, &mut world, &[0x05]);
        assert!(wire.units.party_areas.is_empty() && wire.units.party_positions.is_empty());
        feed(&mut wire, &mut world, &area(1, ALLY as i32, 3));
        feed(&mut wire, &mut world, SECOND);
        let act = ServerMessage::LoadAct(s2c::LoadAct { act: 1, game_seed: 7, town_area: 40, object_seed: 8 });
        feed(&mut wire, &mut world, &act.encode());
        assert!(wire.units.party_areas.is_empty() && wire.units.party_positions.is_empty());
    }

    #[test]
    fn wire_automap_party_follows_the_roster_rule() {
        // Town ids start each act. Levels 0 and 1024+ map to act 0.
        let acts: Vec<u8> = [0, 1, 39, 40, 74, 75, 102, 103, 108, 109, 136, 1023, 1024].iter().map(|&l| act_of_level(l)).collect();
        assert_eq!(acts, [0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 4, 0]);

        let members = || {
            vec![
                Member { player: 2, name: "Ally", party: Some(0) },
                Member { player: 3, name: "Near", party: Some(0) },
                Member { player: 4, name: "Other", party: Some(1) },
                Member { player: 5, name: "Far", party: Some(0) },
                Member { player: 6, name: "Fresh", party: Some(0) },
            ]
        };
        let areas = BTreeMap::from([(2, 3u16), (3, 3), (4, 3), (5, 40)]);
        let positions = BTreeMap::from([(2, (0x10d8, 0x164b)), (5, (5000, 5000))]);
        let on = Options { party: true, names: true };
        let out = markers(Some(0), 2, members(), |p| p == 3, &areas, &positions, on);
        // 2: same party, not in view, Act I; 3 is in view; 4 another party; 5 in Act II; 6 has no 0x7F / 0x90 yet:
        // area 0 is Act I and the zeroed position stays (0, 0).
        assert_eq!(out.iter().map(|m| (m.player, m.at, m.area)).collect::<Vec<_>>(), [(2, (0x10d8, 0x164b), 3), (6, (0, 0), 0)]);
        assert!(out.iter().all(|m| m.named));
        // No local party, or the option off: nothing.
        assert!(markers(None, 2, members(), |_| false, &areas, &positions, on).is_empty());
        assert!(markers(Some(NO_PARTY), 2, members(), |_| false, &areas, &positions, on).is_empty());
        assert!(markers(Some(0), 2, members(), |_| false, &areas, &positions, Options { party: false, names: true }).is_empty());
        // In Act II only the Act II member shows.
        assert_eq!(markers(Some(0), 41, members(), |_| false, &areas, &positions, on).iter().map(|m| m.player).collect::<Vec<_>>(), [5]);
    }
}
