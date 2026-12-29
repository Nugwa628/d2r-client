//! The server's Assassin trap monsters (Charged Bolt Sentry, Lightning Sentry, Fire Blast's sentries,
//! Death Sentry, Wake of Fire / Inferno / Destruction) attack through the monster skill path. The watch turns
//! casts (`0x4C` / `0x4D`) and resolved item effects (`0x99` / `0x9A`) into [`TrapFact`] for the host to draw
//! the skill's missiles from the trap. The server owns hits and damage.

use d2_gs::d2gs::{Position, WorldEvent};
use d2_gs::monsters::{Aim, MonsterPacket, ServerUnitId, UNIT_MONSTER, mode};
use d2_gs::skill_casts::CastPacket;

/// monstats `Id`s of the trap monsters (skills.txt `summon` of 261, 262, 271, 272, 276 and Death Sentry's lightning).
pub const TRAPS: &[&str] = &["chargeboltsentry", "lightningsentry", "infernosentry", "deathsentry", "wakeofdestruction"];

/// Skills whose hard rank the trap calcs read (`skill('Shock Field'.blvl)` in BoltSentry 306 calc1;
/// `skill('Wake of Fire Sentry'.blvl)` in mon inferno sentry 311 calc1/calc2).
pub const BLVL_SKILLS: &[u16] = &[256, 262];

pub fn trap(monstats: Option<&str>) -> bool {
    monstats.is_some_and(|m| TRAPS.iter().any(|t| t.eq_ignore_ascii_case(m.trim())))
}

fn hydra(monstats: Option<&str>) -> bool {
    monstats.is_some_and(|m| matches!(m.trim().to_ascii_lowercase().as_str(), "hydra1" | "hydra2" | "hydra3"))
}

fn friendly_minion(monstats: &str) -> bool {
    matches!(
        monstats.trim().to_ascii_lowercase().as_str(),
        "roguehire"
            | "act2hire"
            | "act3hire"
            | "act5hire1"
            | "act5hire2"
            | "claygolem"
            | "bloodgolem"
            | "irongolem"
            | "firegolem"
            | "necroskeleton"
            | "necromage"
            | "valkyrie"
            | "dopplezon"
            | "shadowwarrior"
            | "shadowmaster"
            | "druidhawk"
            | "spiritwolf"
            | "fenris"
            | "druidbear"
            | "oaksage"
            | "heartofwolverine"
            | "spiritofbarbs"
            | "plaguepoppy"
            | "cycleoflife"
            | "vinecreature"
    )
}

/// One trap attack, positions in act subtiles.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrapFact {
    pub trap: u32,
    pub skill: u32,
    pub level: u8,
    /// A monster target (server id).
    pub target: Option<u32>,
    /// Aim point minus trap position in subtiles, using confirmed positions for unit targets.
    pub aim_delta: Option<[f32; 2]>,
}

/// Connected monster cast, item effect or ranged attack kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonsterProjectileKind {
    SkillCast { skill: u32, level: u8 },
    /// `monmode`: `4` (`mode::ATTACK1` -> `monstats.txt` `MissA1`) or `5` (`mode::ATTACK2` -> `MissA2`).
    RangedAttack { monmode: u8 },
}

/// One non-trap monster cast or ranged attack observed from the server.
#[derive(Clone, Debug, PartialEq)]
pub struct MonsterProjectileFact {
    pub monster: u32,
    pub monstats: String,
    pub kind: MonsterProjectileKind,
    pub target: Option<u32>,
    pub aim_delta: Option<[f32; 2]>,
}

/// Resolve the player for this projectile event. A 0x99 item effect can target any
/// visible player. Sample the current assignment once so removal or ID reuse cannot
/// redirect an emitted effect. Ordinary casts and ranged attacks keep the local input.
pub fn projectile_player(
    event: &WorldEvent,
    local: (Option<u32>, Option<Position>),
    others: &crate::play::movement::others::OthersTracker,
) -> (Option<u32>, Option<Position>) {
    match event {
        WorldEvent::Cast(CastPacket::OnUnit {
            queued: true, unit_type: UNIT_MONSTER, target_type: 0, target_id, ..
        }) if Some(*target_id) != local.0 => {
            (Some(*target_id), others.units.get(target_id).map(|p| p.confirmed))
        }
        _ => local,
    }
}

// Legacy 0x99 / 0x9A execute item effects immediately, independently of a cast pose.
// The unit form needs a resolved target. Only ordinary casts can retain an unknown
// target for later lookup or fall back to the caster's facing.
fn cast_target<'a>(
    queued: bool,
    target_type: u8,
    target_id: u32,
    unit: impl Fn(ServerUnitId) -> Option<(Option<&'a str>, Position)>,
    player: (Option<u32>, Option<Position>),
) -> Option<(Option<u32>, Option<Position>)> {
    let (target, aim) = match target_type {
        UNIT_MONSTER => (Some(target_id), unit(ServerUnitId(target_id)).map(|t| t.1)),
        0 if player.0 == Some(target_id) => (None, player.1),
        _ => (None, None),
    };
    (!queued || aim.is_some()).then_some((target, aim))
}

fn cast_point(queued: bool, x: u16, y: u16) -> Option<Option<Position>> {
    if queued {
        (x != 0 && y != 0).then_some(Some(Position { x, y }))
    } else if x == 0 && y == 0 {
        Some(None)
    } else {
        Some(Some(Position { x, y }))
    }
}

/// `unit(id)` supplies a registry monster's class and position. Pass the player from [`projectile_player`].
pub fn trap_fact<'a>(event: &WorldEvent, unit: impl Fn(ServerUnitId) -> Option<(Option<&'a str>, Position)>, player: (Option<u32>, Option<Position>)) -> Option<TrapFact> {
    let delta = |from: Position, to: Position| [to.x as f32 - from.x as f32, to.y as f32 - from.y as f32];
    match event {
        WorldEvent::Cast(CastPacket::OnUnit { queued, unit_type: UNIT_MONSTER, unit_id, skill, level, target_type, target_id, .. }) => {
            let (m, at) = unit(ServerUnitId(*unit_id))?;
            if !trap(m) && !(m.is_some_and(|s| s.eq_ignore_ascii_case("necromage")) && *skill == 338) {
                return None;
            }
            let (target, aim) = cast_target(*queued, *target_type, *target_id, unit, player)?;
            Some(TrapFact { trap: *unit_id, skill: u32::from(*skill), level: *level, target, aim_delta: aim.map(|a| delta(at, a)) })
        }
        WorldEvent::Cast(CastPacket::AtPoint { queued, unit_type: UNIT_MONSTER, unit_id, skill, level, x, y, .. }) => {
            let point = cast_point(*queued, *x, *y)?;
            let (m, at) = unit(ServerUnitId(*unit_id))?;
            if !trap(m) && !(m.is_some_and(|s| s.eq_ignore_ascii_case("necromage")) && *skill == 338) {
                return None;
            }
            Some(TrapFact { trap: *unit_id, skill: *skill, level: *level, target: None, aim_delta: point.map(|p| delta(at, p)) })
        }
        _ => None,
    }
}

/// Observe non-trap monster casts, including resolved item effects, or ranged attacks
/// so `d2r-render` can emit its data-driven `skills.txt`/`monstats.txt`/`missiles.txt` projectile VFX.
pub fn monster_projectile_fact<'a>(
    event: &WorldEvent,
    unit: impl Fn(ServerUnitId) -> Option<(Option<&'a str>, Position)>,
    player: (Option<u32>, Option<Position>),
) -> Option<MonsterProjectileFact> {
    monster_projectile_fact_with_allied(event, unit, |_| false, player)
}

/// Same as [`monster_projectile_fact`], with an `is_allied` predicate covering dynamically allied monsters
/// (e.g. Necromancer Revive pets carrying their original monster class such as `quillrat1` or `fallenshaman1`)
/// so untargeted ranged attacks fall back to facing rather than aiming back at the local player.
pub fn monster_projectile_fact_with_allied<'a>(
    event: &WorldEvent,
    unit: impl Fn(ServerUnitId) -> Option<(Option<&'a str>, Position)>,
    is_allied: impl Fn(ServerUnitId) -> bool,
    player: (Option<u32>, Option<Position>),
) -> Option<MonsterProjectileFact> {
    let delta = |from: Position, to: Position| [to.x as f32 - from.x as f32, to.y as f32 - from.y as f32];
    match event {
        WorldEvent::Cast(CastPacket::OnUnit { queued, unit_type: UNIT_MONSTER, unit_id, skill, level, target_type, target_id, .. }) => {
            let (m, at) = unit(ServerUnitId(*unit_id))?;
            let monstats = m?.trim();
            if monstats.is_empty()
                || trap(Some(monstats))
                || hydra(Some(monstats))
                || (monstats.eq_ignore_ascii_case("necromage") && *skill == 338)
            {
                return None;
            }
            let (target, aim) = cast_target(*queued, *target_type, *target_id, unit, player)?;
            Some(MonsterProjectileFact {
                monster: *unit_id,
                monstats: monstats.to_owned(),
                kind: MonsterProjectileKind::SkillCast { skill: u32::from(*skill), level: *level },
                target,
                aim_delta: aim.map(|a| delta(at, a)),
            })
        }
        WorldEvent::Cast(CastPacket::AtPoint { queued, unit_type: UNIT_MONSTER, unit_id, skill, level, x, y, .. }) => {
            let point = cast_point(*queued, *x, *y)?;
            let (m, at) = unit(ServerUnitId(*unit_id))?;
            let monstats = m?.trim();
            if monstats.is_empty()
                || trap(Some(monstats))
                || hydra(Some(monstats))
                || (monstats.eq_ignore_ascii_case("necromage") && *skill == 338)
            {
                return None;
            }
            Some(MonsterProjectileFact {
                monster: *unit_id,
                monstats: monstats.to_owned(),
                kind: MonsterProjectileKind::SkillCast { skill: *skill, level: *level },
                target: None,
                aim_delta: point.map(|p| delta(at, p)),
            })
        }
        WorldEvent::Monster(packet) => {
            let (MonsterPacket::TargetActionAt { id, .. }
            | MonsterPacket::TargetAction { id, .. }
            | MonsterPacket::ActionAt { id, .. }
            | MonsterPacket::Action { id, .. }) = packet
            else {
                return None;
            };
            let monmode = *packet.modes().first()?;
            if !matches!(monmode, mode::ATTACK1 | mode::ATTACK2 | mode::CAST) {
                return None;
            }
            let (m, at) = unit(*id)?;
            let monstats = m?.trim();
            if monstats.is_empty() || trap(Some(monstats)) || hydra(Some(monstats)) {
                return None;
            }
            let (target, aim) = match packet.aim() {
                Some(Aim::Unit(u)) if u.unit_type == UNIT_MONSTER => (Some(u.id.0), unit(u.id).map(|t| t.1)),
                Some(Aim::Unit(u)) if u.unit_type == 0 && player.0 == Some(u.id.0) => (None, player.1),
                Some(Aim::Point(p)) if p != (Position { x: 0, y: 0 }) => (None, Some(p)),
                // Hirelings, player summons, and revived monsters fight hostile monsters, never the local player;
                // fall back to facing when untargeted.
                _ if friendly_minion(monstats) || is_allied(*id) => (None, None),
                _ => (None, player.1),
            };
            Some(MonsterProjectileFact {
                monster: id.0,
                monstats: monstats.to_owned(),
                kind: MonsterProjectileKind::RangedAttack { monmode },
                target,
                aim_delta: aim.map(|a| delta(at, a)),
            })
        }
        _ => None,
    }
}

/// Live server monster IDs on the opposing side of a monster projectile caster.
pub fn monster_projectile_foes(
    caster_allied: bool,
    units: impl IntoIterator<Item = (ServerUnitId, bool)>,
    is_allied: impl Fn(ServerUnitId) -> bool,
) -> Vec<u32> {
    units
        .into_iter()
        .filter(|&(id, alive)| alive && is_allied(id) != caster_allied)
        .map(|(id, _)| id.0)
        .collect()
}

/// The cast whose skills.txt `castoverlay` the host draws on a server monster: (unit id, skill id) of a non-queued
/// monster `0x4C` / `0x4D`. Queued casts (`0x99` / `0x9A`) add no cast overlay.
pub fn monster_cast_overlay_fact(event: &WorldEvent) -> Option<(u32, u16)> {
    match event {
        WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: UNIT_MONSTER, unit_id, skill, .. }) => Some((*unit_id, *skill)),
        WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: UNIT_MONSTER, unit_id, skill, .. }) => Some((*unit_id, u16::try_from(*skill).ok()?)),
        _ => None,
    }
}

#[cfg(test)]
mod queued_casts;

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(x: u16, y: u16) -> Position {
        Position { x, y }
    }

    #[test]
    fn trap_casts_become_facts_and_other_monsters_do_not() {
        let unit = |id: ServerUnitId| match id.0 {
            7 => Some((Some("chargeboltsentry"), pos(100, 100))),
            8 => Some((Some("fallen1"), pos(110, 104))),
            _ => None,
        };
        let on = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: UNIT_MONSTER, unit_id: 7, skill: 306, level: 3, target_type: UNIT_MONSTER, target_id: 8, item_effect: 0 });
        assert_eq!(trap_fact(&on, unit, (None, None)), Some(TrapFact { trap: 7, skill: 306, level: 3, target: Some(8), aim_delta: Some([10.0, 4.0]) }));
        let at = WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: UNIT_MONSTER, unit_id: 7, skill: 313, level: 5, x: 95, y: 103, item_effect: 0 });
        assert_eq!(trap_fact(&at, unit, (None, None)), Some(TrapFact { trap: 7, skill: 313, level: 5, target: None, aim_delta: Some([-5.0, 3.0]) }));
        let other = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: UNIT_MONSTER, unit_id: 8, skill: 0, level: 1, target_type: 0, target_id: 1, item_effect: 0 });
        assert_eq!(trap_fact(&other, unit, (Some(1), Some(pos(0, 0)))), None);
    }

    #[test]
    fn non_queued_monster_casts_start_cast_overlays() {
        let resurrect = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: UNIT_MONSTER, unit_id: 8, skill: 181, level: 1, target_type: UNIT_MONSTER, target_id: 9, item_effect: 0 });
        assert_eq!(monster_cast_overlay_fact(&resurrect), Some((8, 181)));
        let at = WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: UNIT_MONSTER, unit_id: 8, skill: 184, level: 1, x: 95, y: 103, item_effect: 0 });
        assert_eq!(monster_cast_overlay_fact(&at), Some((8, 184)));
        let queued = WorldEvent::Cast(CastPacket::OnUnit { queued: true, unit_type: UNIT_MONSTER, unit_id: 8, skill: 181, level: 1, target_type: UNIT_MONSTER, target_id: 9, item_effect: 0 });
        assert_eq!(monster_cast_overlay_fact(&queued), None);
        let queued_at = WorldEvent::Cast(CastPacket::AtPoint { queued: true, unit_type: UNIT_MONSTER, unit_id: 8, skill: 184, level: 1, x: 95, y: 103, item_effect: 0 });
        assert_eq!(monster_cast_overlay_fact(&queued_at), None);
        let player = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: 0, unit_id: 1, skill: 117, level: 1, target_type: UNIT_MONSTER, target_id: 9, item_effect: 0 });
        assert_eq!(monster_cast_overlay_fact(&player), None);
        let no_row = WorldEvent::Cast(CastPacket::AtPoint { queued: false, unit_type: UNIT_MONSTER, unit_id: 8, skill: 0x1_0000, level: 1, x: 95, y: 103, item_effect: 0 });
        assert_eq!(monster_cast_overlay_fact(&no_row), None);
    }

    #[test]
    fn monster_casts_and_ranged_attacks_become_projectile_facts() {
        let unit = |id: ServerUnitId| match id.0 {
            7 => Some((Some("chargeboltsentry"), pos(100, 100))),
            8 => Some((Some("fallenshaman1"), pos(110, 104))),
            9 => Some((Some("cr_archer1"), pos(120, 100))),
            _ => None,
        };
        let player = (Some(1), Some(pos(100, 100)));
        // Trap skill is skipped by monster_projectile_fact (handled by trap_fact).
        let trap_cast = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: UNIT_MONSTER, unit_id: 7, skill: 306, level: 3, target_type: 0, target_id: 1, item_effect: 0 });
        assert_eq!(monster_projectile_fact(&trap_cast, unit, player), None);
        // Fallen Shaman 0x4C ShamanFire (160) -> SkillCast.
        let shaman = WorldEvent::Cast(CastPacket::OnUnit { queued: false, unit_type: UNIT_MONSTER, unit_id: 8, skill: 160, level: 2, target_type: 0, target_id: 1, item_effect: 0 });
        assert_eq!(
            monster_projectile_fact(&shaman, unit, player),
            Some(MonsterProjectileFact {
                monster: 8,
                monstats: "fallenshaman1".into(),
                kind: MonsterProjectileKind::SkillCast { skill: 160, level: 2 },
                target: None,
                aim_delta: Some([-10.0, -4.0]),
            })
        );
        // Rogue Archer 0x6C ATTACK1 (targeted action 10 -> mode::ATTACK1 = 4) -> RangedAttack.
        let archer = WorldEvent::Monster(MonsterPacket::TargetActionAt {
            id: ServerUnitId(9),
            action: 10,
            position: pos(120, 100),
            target: d2_gs::monsters::UnitRef { unit_type: 0, id: ServerUnitId(1) },
            mode_data: 0,
        });
        assert_eq!(
            monster_projectile_fact(&archer, unit, player),
            Some(MonsterProjectileFact {
                monster: 9,
                monstats: "cr_archer1".into(),
                kind: MonsterProjectileKind::RangedAttack { monmode: mode::ATTACK1 },
                target: None,
                aim_delta: Some([-20.0, 0.0]),
            })
        );
        // Rogue Scout hireling 0x4C RogueMissile (336) aimed at a monster -> SkillCast; untargeted 0x6C does not aim at player.
        let hire_unit = |id: ServerUnitId| match id.0 {
            10 => Some((Some("roguehire"), pos(105, 100))),
            11 => Some((Some("fallen1"), pos(130, 104))),
            12 => Some((Some("firegolem"), pos(108, 102))),
            _ => None,
        };
        let rogue_cast = WorldEvent::Cast(CastPacket::OnUnit {
            queued: false,
            unit_type: UNIT_MONSTER,
            unit_id: 10,
            skill: 336,
            level: 5,
            target_type: UNIT_MONSTER,
            target_id: 11,
            item_effect: 0,
        });
        assert_eq!(
            monster_projectile_fact(&rogue_cast, hire_unit, player),
            Some(MonsterProjectileFact {
                monster: 10,
                monstats: "roguehire".into(),
                kind: MonsterProjectileKind::SkillCast { skill: 336, level: 5 },
                target: Some(11),
                aim_delta: Some([25.0, 4.0]),
            })
        );
        let rogue_untargeted = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(10),
            action: 11, // untargeted mode::ATTACK1
            position: pos(105, 100),
            mode_data: 0,
            hit_class: 0,
        });
        assert_eq!(
            monster_projectile_fact(&rogue_untargeted, hire_unit, player),
            Some(MonsterProjectileFact {
                monster: 10,
                monstats: "roguehire".into(),
                kind: MonsterProjectileKind::RangedAttack { monmode: mode::ATTACK1 },
                target: None,
                aim_delta: None,
            })
        );
        // Fire Golem untargeted attack also never aims back at the local player.
        let golem_untargeted = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(12),
            action: 11,
            position: pos(108, 102),
            mode_data: 0,
            hit_class: 0,
        });
        assert_eq!(
            monster_projectile_fact(&golem_untargeted, hire_unit, player),
            Some(MonsterProjectileFact {
                monster: 12,
                monstats: "firegolem".into(),
                kind: MonsterProjectileKind::RangedAttack { monmode: mode::ATTACK1 },
                target: None,
                aim_delta: None,
            })
        );
    }

    #[test]
    fn revived_quill_rat_and_fallen_shaman_target_hostiles_and_never_aim_untargeted_at_player() {
        let unit = |id: ServerUnitId| match id.0 {
            20 => Some((Some("quillrat1"), pos(105, 100))),
            21 => Some((Some("fallenshaman1"), pos(106, 102))),
            22 => Some((Some("zombie1"), pos(120, 106))),
            _ => None,
        };
        let is_allied = |id: ServerUnitId| matches!(id.0, 20 | 21);
        let player = (Some(1), Some(pos(90, 90)));

        // Revived Quill Rat targeted A2 spikes aim at the hostile monster target.
        let qr_targeted = WorldEvent::Monster(MonsterPacket::TargetActionAt {
            id: ServerUnitId(20),
            action: 16, // targeted mode::ATTACK2 = 5
            position: pos(105, 100),
            target: d2_gs::monsters::UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(22) },
            mode_data: 0,
        });
        assert_eq!(
            monster_projectile_fact_with_allied(&qr_targeted, unit, is_allied, player),
            Some(MonsterProjectileFact {
                monster: 20,
                monstats: "quillrat1".into(),
                kind: MonsterProjectileKind::RangedAttack { monmode: mode::ATTACK2 },
                target: Some(22),
                aim_delta: Some([15.0, 6.0]),
            })
        );

        // Revived Quill Rat untargeted A2 falls back to facing (aim_delta: None), never aiming back at the player.
        let qr_untargeted = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(20),
            action: 17, // untargeted mode::ATTACK2 = 5
            position: pos(105, 100),
            mode_data: 0,
            hit_class: 0,
        });
        assert_eq!(
            monster_projectile_fact_with_allied(&qr_untargeted, unit, is_allied, player),
            Some(MonsterProjectileFact {
                monster: 20,
                monstats: "quillrat1".into(),
                kind: MonsterProjectileKind::RangedAttack { monmode: mode::ATTACK2 },
                target: None,
                aim_delta: None,
            })
        );

        // Revived Fallen Shaman 0x4C ShamanFire (160) on a hostile monster routes cleanly through SkillCast.
        let shaman_cast = WorldEvent::Cast(CastPacket::OnUnit {
            queued: false,
            unit_type: UNIT_MONSTER,
            unit_id: 21,
            skill: 160,
            level: 1,
            target_type: UNIT_MONSTER,
            target_id: 22,
            item_effect: 0,
        });
        assert_eq!(
            monster_projectile_fact_with_allied(&shaman_cast, unit, is_allied, player),
            Some(MonsterProjectileFact {
                monster: 21,
                monstats: "fallenshaman1".into(),
                kind: MonsterProjectileKind::SkillCast { skill: 160, level: 1 },
                target: Some(22),
                aim_delta: Some([14.0, 4.0]),
            })
        );
    }

    #[test]
    fn unqueued_origin_point_casts_have_no_aim_delta() {
        let unit = |id: ServerUnitId| match id.0 {
            7 => Some((Some("chargeboltsentry"), pos(100, 100))),
            8 => Some((Some("baalthrone"), pos(110, 104))),
            _ => None,
        };
        let trap_origin = WorldEvent::Cast(CastPacket::AtPoint {
            queued: false,
            unit_type: UNIT_MONSTER,
            unit_id: 7,
            skill: 313,
            level: 5,
            x: 0,
            y: 0,
            item_effect: 0,
        });
        assert_eq!(
            trap_fact(&trap_origin, unit, (None, None)),
            Some(TrapFact { trap: 7, skill: 313, level: 5, target: None, aim_delta: None })
        );

        let monster_origin = WorldEvent::Cast(CastPacket::AtPoint {
            queued: false,
            unit_type: UNIT_MONSTER,
            unit_id: 8,
            skill: 285,
            level: 2,
            x: 0,
            y: 0,
            item_effect: 0,
        });
        assert_eq!(
            monster_projectile_fact(&monster_origin, unit, (None, None)),
            Some(MonsterProjectileFact {
                monster: 8,
                monstats: "baalthrone".into(),
                kind: MonsterProjectileKind::SkillCast { skill: 285, level: 2 },
                target: None,
                aim_delta: None,
            })
        );

        let monster_valid = WorldEvent::Cast(CastPacket::AtPoint {
            queued: false,
            unit_type: UNIT_MONSTER,
            unit_id: 8,
            skill: 160,
            level: 2,
            x: 118,
            y: 100,
            item_effect: 0,
        });
        assert_eq!(
            monster_projectile_fact(&monster_valid, unit, (None, None)),
            Some(MonsterProjectileFact {
                monster: 8,
                monstats: "baalthrone".into(),
                kind: MonsterProjectileKind::SkillCast { skill: 160, level: 2 },
                target: None,
                aim_delta: Some([8.0, -4.0]),
            })
        );
    }

    #[test]
    fn monster_projectile_foes_selects_live_opposing_units() {
        let units = [
            (ServerUnitId(10), true),
            (ServerUnitId(11), false),
            (ServerUnitId(20), true),
            (ServerUnitId(21), false),
            (ServerUnitId(22), true),
        ];
        let is_allied = |id: ServerUnitId| matches!(id.0, 10 | 11);

        assert_eq!(monster_projectile_foes(true, units, is_allied), vec![20, 22]);
        assert_eq!(monster_projectile_foes(false, units, is_allied), vec![10]);
    }
}
