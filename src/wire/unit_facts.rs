//! Unit and session facts that no older module consumed.
//!
//! Keep the values supplied by the server.
//!
//! | id | receiver | kept here |
//! |---|---|---|
//! | 0x06 | the game ends | `session_end` (GameExit) -> `Effect::SessionEnd` |
//! | 0xB4 | system error with a code; the game ends | `session_end` (SystemError) -> `Effect::SessionEnd` |
//! | 0x09 | creates a warp unit (type, id, class, position) | `warps` |
//! | 0x0B | sets the client's player unit (type at 1, id at 2) and logs it once per join (W6.2) | `player_unit` |
//! | 0x20 | sets one player stat | `player_stats` and `remote_players` |
//! | 0x40 | edits an item's flags (flag mask, set) | `item_flags` |
//! | 0x42 | removes the cursor item of a unit | `cursor_cleared` |
//! | 0x47, 0x48 | re-check one unit's equipped items (`equip_recheck`) | `equip_rechecks` |
//! | 0x57 | only with byte 5 == 1: a monster's name seed, first three unique mods and champion flag | `monster_kinds`; `Effect::MonsterKind` -> `MonsterRegistry::apply_kind` (W4.2: rank, hover title, descriptor) |
//! | 0x58 | item slot response (unit, action, result) | `cube_result` |
//! | 0x65 | the player's kill count (arena score, signed; `kill_count`) | `kill_counts` |
//! | 0x7D | an item state on a unit (repair or break; `equip_recheck::repair_break`: the broken flag and an equip recheck of the owner) | `item_states`, `broken_items`, `equip_rechecks` |
//! | 0x7E | warm up the monster COF archive for the player's act | `cof_loads`, `WireView::cof_loads` |
//! | 0x90 | a roster player's automap position | `party_positions` |
//! | 0x93 | skill level bonus delta (see [`TabBonus`]) | `skill_tab_bonus`, summed deltas |
//! | 0x98 | word for a known monster (0xFFFF means -1), meaning unresolved | `minion_classes` |
//! | 0xA4 | preload all modes for a monstats id | `precached`, `WireView::precache_monsters` |
//!
//! After 0x59, remote player updates (0x20) include itemstatcost ids 67 (`velocitypercent`),
//! 68 (`attackrate`), 12 (`level`), 0 (`strength`) and 2 (`dexterity`). Later remote changes use
//! 0x20 too. Local updates use 0x1D..0x1F. Level, strength and dexterity changes affect equipment.
//! Publish [`RemoteStats`] per player in `WireView::remote_players` until removal (0x0A).
//! Queue nonzero hitpoints (6) in `life_restored` so the presenter can return a dead player to
//! TownNeutral and restore attackability.
//!
//! The item facts (0x40, 0x42, 0x7D) belong to the item registry (`live_items`) once its owner takes them; until then
//! they are kept here and counted.

use std::collections::{BTreeMap, BTreeSet};

use d2_gs::d2gs_messages::ServerMessage;

use super::{Effect, Facts};

/// How the server ended the game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    /// 0x06 game exit successful.
    GameExit,
    /// 0xB4 system error with its code.
    SystemError(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Warp {
    pub unit_type: u8,
    pub unit_id: u32,
    pub class_id: u8,
    pub x: u16,
    pub y: u16,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonsterKind {
    pub name_seed: u16,
    pub unique_mods: Vec<u8>,
    pub champion: u16,
}

/// One remote player's stats from 0x20 (module note W4.1); `None` until the server sent the stat.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RemoteStats {
    pub velocity_percent: Option<i32>,
    pub attack_rate: Option<i32>,
    pub level: Option<i32>,
    pub strength: Option<i32>,
    pub dexterity: Option<i32>,
    pub life: Option<i32>,
}

impl RemoteStats {
    /// Keeps one 0x20 stat; true when the value changed. Other stats stay in `UnitFacts::player_stats` only.
    pub fn set(&mut self, stat: u16, value: i32) -> bool {
        let slot = match stat {
            67 => &mut self.velocity_percent,
            68 => &mut self.attack_rate,
            12 => &mut self.level,
            0 => &mut self.strength,
            2 => &mut self.dexterity,
            6 => &mut self.life,
            _ => return false,
        };
        slot.replace(value) != Some(value)
    }
}

#[derive(Default)]
pub struct UnitFacts {
    /// Other players' stats from 0x20 by unit id (module note W4.1).
    pub remote_players: BTreeMap<u32, RemoteStats>,
    pub session_end: Option<SessionEnd>,
    pub player_unit: Option<(u8, u32)>,
    pub warps: Vec<Warp>,
    pub player_stats: BTreeMap<(u32, u16), i32>,
    pub item_flags: BTreeMap<u32, (u32, u32)>,
    pub cursor_cleared: Option<(u8, u32)>,
    pub monster_kinds: BTreeMap<u32, MonsterKind>,
    pub cube_result: Option<(i32, u8, u8)>,
    /// 0x65 by player GUID, sign-extended (`kill_count::score`).
    pub kill_counts: BTreeMap<u32, i32>,
    pub item_states: BTreeMap<(u8, u32, u32), (u32, u32)>,
    pub cof_loads: u32,
    pub party_positions: BTreeMap<u32, (u32, u32)>,
    /// 0x93 by (player, element type, page): the summed signed deltas ([`TabBonus`]).
    pub skill_tab_bonus: BTreeMap<(u32, u8, u8), i32>,
    pub minion_classes: BTreeMap<u32, u16>,
    pub precached: BTreeSet<u16>,
    /// other players whose 0x20 `hitpoints` arrived not 0 (the revive check, module note W4.1).
    pub life_restored: Vec<u32>,
    /// 0x47 / 0x48: units whose equipped items the client re-checks (`equip_recheck`), oldest first, each once.
    pub equip_rechecks: Vec<(u8, u32)>,
    /// 0x7D: each item's broken flag after its last break or repair (`equip_recheck::repair_break`).
    pub broken_items: BTreeMap<u32, bool>,
    /// 0x7F (player byte set): each roster player's area (`automap_party`).
    pub party_areas: BTreeMap<u32, u16>,
}

impl UnitFacts {
    fn queue_recheck(&mut self, unit_type: u8, unit_id: u32) {
        if super::equip_recheck::enabled() && !self.equip_rechecks.contains(&(unit_type, unit_id)) {
            self.equip_rechecks.push((unit_type, unit_id));
        }
    }

    /// One 0x20 stat of a unit, with the one-byte stat id of the classic frame or the two-byte id of the extended one.
    pub fn on_unit_stat(&mut self, unit_id: u32, stat: u16, value: i32, facts: &Facts<'_>) -> bool {
        self.player_stats.insert((unit_id, stat), value);
        let changed = self.remote_players.entry(unit_id).or_default().set(stat, value);
        if stat == u16::from(LIFE_STAT) && value != 0 && Some(unit_id) != facts.world.player_id {
            self.life_restored.push(unit_id);
        }
        changed
    }

    /// Returns (the view changed, an effect for the session loop).
    pub fn on_message(&mut self, message: &ServerMessage, facts: &Facts<'_>) -> (bool, Option<Effect>) {
        use ServerMessage as M;
        match message {
            M::GameExitSuccessful(_) => return self.end(SessionEnd::GameExit),
            M::SystemError(m) => return self.end(SessionEnd::SystemError(m.error_code)),
            M::AssignWarp(m) => {
                self.warps.retain(|w| w.unit_id != m.unit_id);
                self.warps.push(Warp { unit_type: m.unit_type, unit_id: m.unit_id, class_id: m.class_id, x: m.x, y: m.y });
            }
            M::GameHandshake(m) => {
                // W6.2: log only (the session's own player unit comes from the older decoders).
                if self.player_unit != Some((m.unit_type, m.unit_id)) {
                    eprintln!("clientwire: 0x0B game handshake: player unit type {} id {}", m.unit_type, m.unit_id);
                }
                self.player_unit = Some((m.unit_type, m.unit_id));
            }
            M::UnitStat(m) => return (self.on_unit_stat(m.unit_id, u16::from(m.stat), m.value, facts), None),
            M::ItemFlag(m) => {
                self.item_flags.insert(m.item_id, (m.flag, m.set));
            }
            M::ClearCursor(m) => self.cursor_cleared = Some((m.unit_type, m.unit_id)),
            // 0x47 / 0x48: re-check this unit's equipped items (`equip_recheck`); one entry per unit until taken.
            M::Relator1(m) => self.queue_recheck(m.unit_type, m.unit_id),
            M::Relator2(m) => self.queue_recheck(m.unit_type, m.unit_id),
            M::MonsterKind(m) => {
                // The classic receiver acts only on byte 5 == 1 (a monster); W4.2: the registry applies it.
                if m.unit_type == 1 {
                    self.monster_kinds.insert(
                        m.unit_id,
                        MonsterKind { name_seed: m.name_seed, unique_mods: m.unique_mods.clone(), champion: m.champion },
                    );
                    let mut umods = [0u8; 3];
                    for (slot, m) in umods.iter_mut().zip(&m.unique_mods) {
                        *slot = *m;
                    }
                    let effect = Effect::MonsterKind { unit_id: m.unit_id, name_seed: m.name_seed, umods, champion: m.champion != 0 };
                    return (false, Some(effect));
                }
            }
            M::UnitActionResult(m) => self.cube_result = Some((m.unit_id, m.action, m.success)),
            M::PlayerKillCount(m) => {
                self.kill_counts.insert(m.unit_id, super::kill_count::score(m.kill_count));
            }
            M::SetItemState(m) => {
                self.item_states.insert((m.unit_type, m.unit_id, m.item_id), (m.flag, m.set));
                if m.flag == d2_items::items::ItemFlags::NO_EQUIP {
                    let own = m.unit_type == 0 && Some(m.unit_id) == facts.world.player_id;
                    return (false, own.then_some(Effect::ItemNoEquip { item_id: m.item_id, owner: m.unit_id, off: m.set != 0 }));
                }
                if let Some(broken) = super::equip_recheck::repair_break(m.unit_type, m.flag, m.set) {
                    self.broken_items.insert(m.item_id, broken);
                    self.queue_recheck(m.unit_type, m.unit_id);
                    // Only these local break/repair pairs have an ordered item witness.
                    if m.unit_type == 0 && Some(m.unit_id) == facts.world.player_id
                        && matches!((m.flag, m.set), (0x100, 0x100) | (0x200, 0x200))
                    {
                        return (false, Some(Effect::ItemTooltipBroken { item_id: m.item_id, owner: m.unit_id, broken }));
                    }
                }
            }
            M::LoadMonsterCofs(_) => {
                self.cof_loads += 1;
                return (true, None);
            }
            M::PartyAutomap(m) if facts.world.party.member(m.unit_id).is_some() => {
                self.party_positions.insert(m.unit_id, (m.x, m.y));
            }
            M::SkillTabBonus(m) => {
                let t = TabBonus::from_wire(m.bonus, m.class_id, m.skill_tab);
                *self.skill_tab_bonus.entry((m.unit_id, t.element, t.page)).or_default() += t.delta;
            }
            M::MinionSpawn(m) => {
                self.minion_classes.insert(m.unit_id, m.monstats);
            }
            M::MonsterPrecache(m) => {
                return (self.precached.insert(m.monstats), None);
            }
            _ => {}
        }
        (false, None)
    }

    fn end(&mut self, end: SessionEnd) -> (bool, Option<Effect>) {
        let changed = self.session_end.as_ref() != Some(&end);
        self.session_end = Some(end.clone());
        (changed, Some(Effect::SessionEnd(end)))
    }

    pub(super) fn set_party_area(&mut self, player: u32, area: u16) {
        if area == 0 {
            self.clear_party_player(player);
        } else if self.party_areas.insert(player, area) != Some(area) {
            // A coordinate received before the new scope was established cannot inherit it.
            self.party_positions.remove(&player);
        }
    }

    pub(super) fn clear_party_player(&mut self, player: u32) {
        self.party_areas.remove(&player);
        self.party_positions.remove(&player);
    }

    pub(super) fn reset_party_map(&mut self) {
        self.party_areas.clear();
        self.party_positions.clear();
    }

    /// View loss removes the unit, but 0x90 updates belong to the roster even while
    /// the player is visible. Retire that point on area or roster changes instead.
    pub fn on_removed(&mut self, unit_type: u8, unit_id: u32) -> bool {
        self.warps.retain(|w| (w.unit_type, w.unit_id) != (unit_type, unit_id));
        if unit_type == 0 {
            self.player_stats.retain(|&(id, _), _| id != unit_id);
            self.life_restored.retain(|&id| id != unit_id);
            return self.remote_players.remove(&unit_id).is_some();
        }
        false
    }

    pub fn reset_act(&mut self) {
        self.reset_party_map();
        self.warps.clear();
        self.monster_kinds.clear();
        self.minion_classes.clear();
    }
}

/// Packet 0x93 carries the player GUID, a delta in byte 5 (subtract 256 only above 0x80,
/// so 0x80 stays +128), element in byte 6 (`class_id`) and page in byte 7 (`skill_tab`).
/// The server trigger is unknown. Sum deltas per element and page. This cannot reproduce
/// per-update decisions based on the effective level of an owned skill, including removal
/// at level zero and recalculation of passives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabBonus {
    pub delta: i32,
    /// elemtypes.txt row; 0 = any element.
    pub element: u8,
    /// 0..3 = skilldesc.txt `SkillPage` - 1; 4 = every page.
    pub page: u8,
}

/// The 0x93 page byte meaning every page.
pub const TAB_BONUS_ALL_PAGES: u8 = 4;
/// itemstatcost `hitpoints` (0x20 revive check).
pub const LIFE_STAT: u8 = 6;

impl TabBonus {
    pub fn from_wire(bonus: u8, element: u8, page: u8) -> Self {
        let delta = if bonus > 0x80 { i32::from(bonus) - 0x100 } else { i32::from(bonus) };
        Self { delta, element, page }
    }

    /// Require `enhanceable`, matching `EType` if specified, and `SkillPage` equal to page + 1
    /// unless the bonus applies to every page.
    pub fn applies(&self, enhanceable: bool, skill_element: u8, skill_page: u8) -> bool {
        enhanceable && (self.element == 0 || skill_element == self.element) && (self.page == TAB_BONUS_ALL_PAGES || u16::from(skill_page) == u16::from(self.page) + 1)
    }

    /// The summed level bonus of one own skill from the facts (`UnitFacts::skill_tab_bonus`).
    pub fn level_bonus(facts: &BTreeMap<(u32, u8, u8), i32>, player: u32, enhanceable: bool, skill_element: u8, skill_page: u8) -> i32 {
        facts
            .range((player, 0, 0)..=(player, u8::MAX, u8::MAX))
            .filter(|&(&(_, element, page), _)| TabBonus { delta: 0, element, page }.applies(enhanceable, skill_element, skill_page))
            .map(|(_, d)| d)
            .sum()
    }
}

#[cfg(test)]
mod tab_bonus_tests {
    use super::*;

    #[test]
    fn wire_skill_tab_bonus_is_a_signed_delta_with_the_original_filter() {
        assert_eq!(TabBonus::from_wire(0x02, 0, 1).delta, 2);
        assert_eq!(TabBonus::from_wire(0xFE, 0, 1).delta, -2);
        assert_eq!(TabBonus::from_wire(0x80, 0, 1).delta, 128, "0x80 stays positive (the original's > 0x80)");
        let fire_page1 = TabBonus { delta: 1, element: 1, page: 0 };
        assert!(fire_page1.applies(true, 1, 1));
        assert!(!fire_page1.applies(false, 1, 1) && !fire_page1.applies(true, 2, 1) && !fire_page1.applies(true, 1, 2));
        let any = TabBonus { delta: 1, element: 0, page: TAB_BONUS_ALL_PAGES };
        assert!(any.applies(true, 3, 2));
        let mut facts = BTreeMap::new();
        facts.insert((7, 1, 0), 2);
        facts.insert((7, 0, TAB_BONUS_ALL_PAGES), -1);
        facts.insert((8, 0, TAB_BONUS_ALL_PAGES), 5);
        assert_eq!(TabBonus::level_bonus(&facts, 7, true, 1, 1), 1);
        assert_eq!(TabBonus::level_bonus(&facts, 7, true, 2, 1), -1);
        assert_eq!(TabBonus::level_bonus(&facts, 7, false, 1, 1), 0);
    }

    #[test]
    fn wire_remote_player_life_queues_the_revive_check() {
        use d2_gs::d2gs_messages::s2c;
        let mut world = crate::world::ClientWorld::new("Sage");
        world.player_id = Some(1);
        let facts = Facts { world: &world, now_ms: 0 };
        let mut u = UnitFacts::default();
        let stat = |unit_id, stat, value| ServerMessage::UnitStat(s2c::UnitStat { unit_id, stat, value });
        for m in [stat(5, LIFE_STAT, 0), stat(5, LIFE_STAT, 120), stat(1, LIFE_STAT, 80), stat(6, 12, 30), stat(6, LIFE_STAT, 40)] {
            u.on_message(&m, &facts);
        }
        assert_eq!(u.life_restored, [5, 6], "life not 0 of another player; not the own player, not another stat");
        assert_eq!(u.remote_players[&5].life, Some(120));
    }

    #[test]
    fn wide_unit_stats_are_kept_with_their_full_stat_id() {
        use d2_gs::d2gs::WorldEvent;
        let mut world = crate::world::ClientWorld::new("Sage");
        world.player_id = Some(1);
        let mut wire = crate::wire::Wire::new();
        let mut receive = |unit_id, stat, value| {
            wire.on_world(&WorldEvent::WideUnitStat { unit_id, stat, value }, &[], &Facts { world: &world, now_ms: 0 });
        };
        receive(5, 538, 63);
        receive(5, 12, 30);
        receive(5, LIFE_STAT.into(), 120);
        receive(1, LIFE_STAT.into(), 80);
        assert_eq!(wire.units.player_stats[&(5, 538)], 63);
        assert_eq!((wire.units.remote_players[&5].level, wire.units.remote_players[&5].life), (Some(30), Some(120)));
        assert_eq!(wire.units.life_restored, [5], "the revive check reads the wide frame too, never for the own player");
    }
}
