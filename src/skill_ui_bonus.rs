//! Presentation-only skill levels at join (the effective ranks of the skill tooltips and the tree's
//! granted counters).
//!
//! The server reports a skill's bonus (C2S-independent S2C 0x21, hard rank + bonus) only when the skill changes;
//! the join's 0x94 list carries hard ranks only. Use confirmed inputs and installed tables for
//! display only. Nothing here is sent or applied.
//!
//! Effective rank rules (D2R parity unverified, also used for Warmth in `character_stats`)
//! - Add the bonus to the hard rank and clamp to 0..experience.txt `MaxLvl` for class 0.
//! - Add `item_allskills` (127). Add 2 if `shrine_skill` is active. For the player's class, add
//!   `item_addclassskills` (83, class) and, when the skill has a page, `item_addskill_tab`
//!   (188, skilldesc.txt `SkillPage` + 8 * class - 1).
//! - Add `item_nonclassskill` (97, skill), capped at 3 only for the player's class. When `EType`
//!   is set, add `item_elemskill` (126, elemtypes.txt row). Add `item_singleskill` (107, skill).
//!   Assume no additional level bonus.
//! - Each stat is the player's total of base, states and the confirmed item layer
//!   (`ResistanceFeed::skill_bonus_sources`, the join gate of the Advanced Stats).
//!
//! **Precedence.** A current 0x21 report (`Effective::Exact`) always wins. Otherwise a known hard rank plus the
//! computed bonus. Anything unknown (list not received, unpublished rank, an item, state or table not known, an op
//! row feeding a bonus stat) leaves the skill without an effective rank, as before. A computed level that differs
//! from a current 0x21 report is not used for that skill (the report wins) and is counted in [`Levels::mismatches`]
//! for the live check.
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use d2r_ui::character_panel::resistance_sources::StatValue;
use d2_gs::skill_packets::{Effective, HardRank};

use crate::world::ClientWorld;

const ITEM_ADDCLASSSKILLS: u16 = 83;
const ITEM_NONCLASSSKILL: u16 = 97;
const ITEM_SINGLESKILL: u16 = 107;
const ITEM_ELEMSKILL: u16 = 126;
const ITEM_ALLSKILLS: u16 = 127;
const ITEM_ADDSKILL_TAB: u16 = 188;
/// The bonus stats (installed itemstatcost.txt ids, as `character_stats`).
pub(crate) const BONUS_STATS: [u16; 6] = [ITEM_ADDCLASSSKILLS, ITEM_NONCLASSSKILL, ITEM_SINGLESKILL, ITEM_ELEMSKILL, ITEM_ALLSKILLS, ITEM_ADDSKILL_TAB];

const STATES: &str = "data/global/excel/states.txt";
const SKILLS: &str = "data/global/excel/skills.txt";
const SKILLDESC: &str = "data/global/excel/skilldesc.txt";
const ELEMTYPES: &str = "data/global/excel/elemtypes.txt";
const EXPERIENCE: &str = "data/global/excel/experience.txt";
const PLAYERCLASS: &str = "data/global/excel/playerclass.txt";

/// The installed facts of one skill that its bonus reads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Fact {
    /// playerclass.txt id of `charclass`; None: no class.
    pub class: Option<u8>,
    /// skilldesc.txt `SkillPage` (0: none).
    pub page: i64,
    /// elemtypes.txt row of `EType` (0: none).
    pub etype: i64,
}

/// The installed tables of the rule.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Facts {
    pub skills: HashMap<u16, Fact>,
    /// states.txt `*ID` of `shrine_skill`.
    pub shrine_state: u16,
    /// experience.txt `MaxLvl` of class 0.
    pub max_level: i64,
}

fn rows(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect();
    (header, rows)
}

fn col(header: &[&str], table: &str, name: &str) -> Result<usize, String> {
    header.iter().position(|h| h.eq_ignore_ascii_case(name)).ok_or_else(|| format!("{table} has no `{name}` column"))
}

fn cell<'a>(row: &[&'a str], c: usize) -> &'a str {
    row.get(c).copied().unwrap_or("")
}

impl Facts {
    /// Columns by name (installed text tables).
    pub(crate) fn parse(states: &str, skills: &str, skilldesc: &str, elemtypes: &str, experience: &str, playerclass: &str) -> Result<Self, String> {
        let (h, r) = rows(states);
        let (state_c, id_c) = (col(&h, "states.txt", "state")?, col(&h, "states.txt", "*ID")?);
        let shrine_state = r.iter().find(|r| cell(r, state_c) == "shrine_skill").and_then(|r| cell(r, id_c).parse().ok())
            .ok_or("states.txt has no `shrine_skill` row")?;
        let (h, r) = rows(skilldesc);
        let (desc_c, page_c) = (col(&h, "skilldesc.txt", "skilldesc")?, col(&h, "skilldesc.txt", "SkillPage")?);
        let pages: HashMap<&str, i64> = r.iter().map(|r| (cell(r, desc_c), cell(r, page_c).parse().unwrap_or(0))).collect();
        // Use the elemtypes.txt row index for the element type. Row 0 (`None`) has no code.
        let (h, r) = rows(elemtypes);
        let code_c = col(&h, "elemtypes.txt", "Code")?;
        let etypes: Vec<&str> = r.iter().map(|r| cell(r, code_c)).collect();
        let (h, r) = rows(playerclass);
        let class0 = cell(r.first().ok_or("playerclass.txt has no row")?, col(&h, "playerclass.txt", "Player Class")?).to_owned();
        let classes = crate::skill_requirements::class_ids(playerclass)?;
        let (h, r) = rows(experience);
        let (level_c, class0_c) = (col(&h, "experience.txt", "Level")?, col(&h, "experience.txt", &class0)?);
        let max_level = r.iter().find(|r| cell(r, level_c).eq_ignore_ascii_case("MaxLvl")).and_then(|r| cell(r, class0_c).parse().ok())
            .ok_or("experience.txt has no `MaxLvl` value for class 0")?;
        let (h, r) = rows(skills);
        let c = |name: &str| col(&h, "skills.txt", name);
        let (id_c, class_c, desc_c, etype_c) = (c("*Id")?, c("charclass")?, c("skilldesc")?, c("EType")?);
        let mut out = HashMap::new();
        for (i, row) in r.iter().enumerate() {
            let skill: u16 = match cell(row, id_c) {
                "" => u16::try_from(i).map_err(|_| format!("skills.txt row {i}"))?,
                v => v.parse().map_err(|_| format!("skills.txt `*Id` `{v}`"))?,
            };
            let class = match cell(row, class_c) {
                "" => None,
                code => Some(*classes.get(code).ok_or_else(|| format!("skills.txt `charclass` `{code}` is not a playerclass.txt code"))?),
            };
            let etype = match cell(row, etype_c) {
                "" => 0,
                e => etypes.iter().position(|t| *t == e).ok_or_else(|| format!("`EType` `{e}` is not an elemtypes.txt code"))? as i64,
            };
            out.insert(skill, Fact { class, page: pages.get(cell(row, desc_c)).copied().unwrap_or(0), etype });
        }
        Ok(Facts { skills: out, shrine_state, max_level })
    }

    /// From the active installed game files, once per process; None (logged once) when a table is missing.
    pub(crate) fn installed() -> Option<&'static Facts> {
        static FACTS: OnceLock<Option<Facts>> = OnceLock::new();
        Self::cached(&FACTS, d2r_assets::gamefiles::active())
    }

    fn cached<'a>(cache: &'a OnceLock<Option<Facts>>, files: Option<&d2r_assets::gamefiles::GameFiles>) -> Option<&'a Facts> {
        // A snapshot can precede game-file activation. Only cache a result after we can read the tables.
        let files = files?;
        cache.get_or_init(|| {
            use d2r_assets::item_catalog::CatalogFiles;
            let read = |p: &str| CatalogFiles::read(files, p).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{p}: {e}"));
            let parsed = (|| {
                Facts::parse(&read(STATES)?, &read(SKILLS)?, &read(SKILLDESC)?, &read(ELEMTYPES)?, &read(EXPERIENCE)?, &read(PLAYERCLASS)?)
            })();
            parsed.map_err(|e| eprintln!("skill levels: {e}; join-time skill levels stay unknown")).ok()
        }).as_ref()
    }
}

/// Bonus for one skill of a player of `class`, using parameterized stat values and the `shrine_skill` flag.
pub(crate) fn bonus(fact: &Fact, skill: u16, class: u8, values: &[StatValue], shrine: bool) -> i64 {
    let sum = |stat: u16, param: i64| -> i64 {
        values.iter().filter(|v| v.stat == stat && i64::from(v.param) == param).map(|v| i64::from(v.value)).sum()
    };
    let skill = i64::from(skill);
    let mut b = if shrine { 2 } else { 0 };
    b += sum(ITEM_ALLSKILLS, 0);
    if fact.class == Some(class) {
        b += sum(ITEM_ADDCLASSSKILLS, i64::from(class));
        if fact.page != 0 {
            b += sum(ITEM_ADDSKILL_TAB, fact.page + 8 * i64::from(class) - 1);
        }
        b += sum(ITEM_NONCLASSSKILL, skill).min(3);
    } else {
        b += sum(ITEM_NONCLASSSKILL, skill);
    }
    if fact.etype != 0 {
        b += sum(ITEM_ELEMSKILL, fact.etype);
    }
    b + sum(ITEM_SINGLESKILL, skill)
}

/// True when equipped items or states directly grant `skill` (`item_nonclassskill` 97 or own-class `item_singleskill` 107).
pub(crate) fn has_direct_grant(fact: &Fact, skill: u16, class: u8, values: &[StatValue]) -> bool {
    let skill = u32::from(skill);
    let oskill: i64 = values.iter().filter(|v| v.stat == ITEM_NONCLASSSKILL && v.param == skill).map(|v| i64::from(v.value)).sum();
    if oskill > 0 {
        return true;
    }
    if fact.class == Some(class) {
        let single: i64 = values.iter().filter(|v| v.stat == ITEM_SINGLESKILL && v.param == skill).map(|v| i64::from(v.value)).sum();
        if single > 0 {
            return true;
        }
    }
    false
}

/// The effective ranks of this frame (module note "Precedence").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Levels {
    /// skill -> effective rank (reported or computed).
    pub ranks: BTreeMap<u16, u16>,
    /// Skills whose rank came from the computed bonus.
    pub computed: usize,
    /// (skill, reported, computed) where a current 0x21 report and the computed level differ.
    pub mismatches: Vec<(u16, u16, u16)>,
    /// Why nothing was computed (None: computed, or nothing to compute).
    pub unknown: Option<String>,
}

/// The effective ranks of the local player's skills (module note).
pub fn levels(world: &ClientWorld) -> Levels {
    let mut out = Levels::default();
    let computed = computed_bonus(world);
    for (id, state) in world.skills.skills() {
        let reported = match state.effective() {
            Effective::Exact(rank) => Some(rank),
            _ => None,
        };
        let mine = match (&computed, &state.hard) {
            (Ok((facts, class, values, shrine)), &HardRank::Known(hard)) => facts.skills.get(&id).map(|fact| {
                // Global / class / tab / shrine bonuses only apply when hard > 0 or a direct item grant is active.
                if hard == 0 && !has_direct_grant(fact, id, *class, values) {
                    return 0;
                }
                let level = i64::from(hard) + bonus(fact, id, *class, values, *shrine);
                level.clamp(0, facts.max_level) as u16
            }),
            _ => None,
        };
        match (reported, mine) {
            (Some(r), Some(m)) if r != m => {
                out.mismatches.push((id, r, m));
                out.ranks.insert(id, r);
            }
            (Some(r), _) => {
                out.ranks.insert(id, r);
            }
            (None, Some(m)) => {
                out.computed += 1;
                out.ranks.insert(id, m);
            }
            (None, None) => {}
        }
    }
    // Also compute effective ranks for item-granted o-skills (stat 97) and
    // own-class single-skill bonuses (stat 107) that may be absent from the initial 0x94 class skill list (e.g.
    // Enigma Teleport on Paladin).
    if let Ok((facts, class, values, shrine)) = &computed {
        for s in values {
            if s.value <= 0 || !matches!(s.stat, ITEM_NONCLASSSKILL | ITEM_SINGLESKILL) {
                continue;
            }
            let Ok(id) = u16::try_from(s.param) else { continue };
            if out.ranks.contains_key(&id) {
                continue;
            }
            let Some(fact) = facts.skills.get(&id) else { continue };
            if s.stat == ITEM_SINGLESKILL && fact.class != Some(*class) {
                continue;
            }
            let level = bonus(fact, id, *class, values, *shrine).clamp(0, facts.max_level) as u16;
            if level > 0 {
                out.computed += 1;
                out.ranks.insert(id, level);
            }
        }
    }
    out.unknown = computed.err();
    out
}

/// Skills granted purely by equipped items (class `item_singleskill`
/// 107 such as a Sorceress's starting Short Staff `+1 Fire Bolt`, or `item_nonclassskill` 97 oskills), even when
/// `world.skills` has no `0x94` list entry yet (newbie join).
pub fn item_granted_skills(world: &ClientWorld) -> Vec<(u16, u16)> {
    let Ok((facts, class, values, _)) = computed_bonus(world) else {
        return Vec::new();
    };
    let mut granted: BTreeMap<u16, i64> = BTreeMap::new();
    for v in &values {
        if v.value <= 0 {
            continue;
        }
        let Ok(skill) = u16::try_from(v.param) else { continue };
        let Some(fact) = facts.skills.get(&skill) else { continue };
        match v.stat {
            ITEM_SINGLESKILL if fact.class == Some(class) => {
                *granted.entry(skill).or_default() += i64::from(v.value);
            }
            ITEM_NONCLASSSKILL => {
                let add = if fact.class == Some(class) { v.value.min(3) } else { v.value };
                *granted.entry(skill).or_default() += i64::from(add);
            }
            _ => {}
        }
    }
    granted
        .into_iter()
        .filter_map(|(id, total)| (total > 0).then(|| (id, total.clamp(0, facts.max_level) as u16)))
        .collect()
}

/// A current owner report wins. A stale zero-base entry requires an active direct item grant
/// before all-skills, class, tab or shrine bonuses can count.
pub(crate) fn levitation_level(world: &ClientWorld) -> Option<u16> {
    use crate::item_requirements::LEVITATE;
    if !world.skills.list_received() {
        return None;
    }
    if world.levitation_removed {
        return Some(0);
    }
    let hard = match world.skills.skill(LEVITATE) {
        Some(s) => {
            if let Effective::Exact(rank) = s.effective() {
                return Some(rank);
            }
            let HardRank::Known(rank) = s.hard else { return None };
            rank
        }
        None => 0,
    };
    let facts = Facts::installed()?;
    let fact = facts.skills.get(&LEVITATE)?;
    let class = world.hud.class?;
    if fact.class != Some(class) {
        return None;
    }
    let (values, shrine, count) = world.resistance.skill_bonus_sources(
        &world.hud.attributes, &world.items, Some(class), &BONUS_STATS, Some(facts.shrine_state),
    ).ok()?;
    let grants = |stat: u16| values[values.len() - count..].iter()
        .filter(|s| s.stat == stat && s.param == u32::from(LEVITATE))
        .map(|s| i64::from(s.value)).sum::<i64>() != 0;
    if hard == 0 && !grants(ITEM_SINGLESKILL) && !grants(ITEM_NONCLASSSKILL) {
        return Some(0);
    }
    let rank = i64::from(hard) + bonus(fact, LEVITATE, class, &values, shrine?);
    Some(rank.clamp(0, facts.max_level) as u16)
}

type Computed = (&'static Facts, u8, Vec<StatValue>, bool);

fn computed_bonus(world: &ClientWorld) -> Result<Computed, String> {
    let facts = Facts::installed().ok_or("installed skill tables not read")?;
    let class = world.hud.class.ok_or("player class not known")?;
    let (values, shrine, _) = world.resistance.skill_bonus_sources(&world.hud.attributes, &world.items, Some(class), &BONUS_STATS, Some(facts.shrine_state))?;
    Ok((facts, class, values, shrine.ok_or("shrine_skill state not known")?))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sv(stat: u16, param: u32, value: i32) -> StatValue {
        StatValue { stat, param, value }
    }

    /// Sorceress (class 1) Frozen Orb: Cold Spells page 1 (tab param 1 + 8 - 1 = 8), EType cold (row 3 here).
    #[test]
    fn bonus_sums_applicable_skill_modifiers() {
        let orb = Fact { class: Some(1), page: 1, etype: 3 };
        let values = [
            sv(ITEM_ALLSKILLS, 0, 2),
            sv(ITEM_ADDCLASSSKILLS, 1, 3),
            sv(ITEM_ADDCLASSSKILLS, 0, 9), // another class: ignored
            sv(ITEM_ADDSKILL_TAB, 8, 2),
            sv(ITEM_ADDSKILL_TAB, 9, 5), // another tab: ignored
            sv(ITEM_NONCLASSSKILL, 64, 5), // own class: capped at 3
            sv(ITEM_ELEMSKILL, 3, 1),
            sv(ITEM_SINGLESKILL, 64, 4),
        ];
        assert_eq!(bonus(&orb, 64, 1, &values, false), 2 + 3 + 2 + 3 + 1 + 4);
        assert_eq!(bonus(&orb, 64, 1, &values, true), 2 + 2 + 3 + 2 + 3 + 1 + 4, "shrine_skill +2");
        // Another class's skill: only all skills, the uncapped item_nonclassskill, elemental and single.
        assert_eq!(bonus(&orb, 64, 3, &values, false), 2 + 5 + 1 + 4);
        let classless = Fact::default();
        assert_eq!(bonus(&classless, 220, 1, &values, false), 2);
    }

    #[test]
    #[ignore = "requires installed skill tables"]
    fn skill_facts_survive_a_snapshot_before_game_files_are_active() {
        // A local cache makes the cold-start ordering independent of other tests in this process.
        let cache = OnceLock::new();
        assert!(Facts::cached(&cache, None).is_none());
        assert!(cache.get().is_none());
        let files = d2r_assets::gamefiles::require();
        let facts = Facts::cached(&cache, Some(files)).expect("installed skill facts after activation");
        assert_eq!(facts.skills[&36].class, Some(1));
        assert!(std::ptr::eq(facts, Facts::cached(&cache, Some(files)).unwrap()));
    }

    #[test]
    fn installed_facts_read_the_sorceress_rows() {
        let reader = d2r_ui::assets::GameReader::new().expect("the installed game files");
        use d2r_ui::assets::Files;
        let read = |p: &str| String::from_utf8_lossy(&reader.read(p).unwrap()).into_owned();
        let f = Facts::parse(&read(STATES), &read(SKILLS), &read(SKILLDESC), &read(ELEMTYPES), &read(EXPERIENCE), &read(PLAYERCLASS)).unwrap();
        assert_eq!(f.max_level, 99);
        let orb = f.skills[&64];
        assert_eq!(orb.class, Some(1), "Frozen Orb: Sorceress");
        assert_ne!(orb.page, 0, "Frozen Orb has a skill page");
        assert_ne!(orb.etype, 0, "Frozen Orb EType cold");
        assert_eq!(f.skills[&220].class, None, "Book of Townportal: no class");
    }

    #[test]
    fn zero_hard_skill_needs_direct_grant_for_all_or_class_bonuses() {
        let lycanthropy = Fact { class: Some(5), page: 2, etype: 0 };
        let global_only = [
            sv(ITEM_ALLSKILLS, 0, 2),
            sv(ITEM_ADDCLASSSKILLS, 5, 2),
            sv(ITEM_ADDSKILL_TAB, 2 + 8 * 5 - 1, 3),
        ];
        assert!(!has_direct_grant(&lycanthropy, 224, 5, &global_only));
        // Own-class Druid pelt granting +2 Lycanthropy enables global bonuses too.
        let pelt = [
            sv(ITEM_ALLSKILLS, 0, 1),
            sv(ITEM_SINGLESKILL, 224, 2),
        ];
        assert!(has_direct_grant(&lycanthropy, 224, 5, &pelt));
        assert!(!has_direct_grant(&lycanthropy, 224, 4, &pelt), "class-specific +singleskill does not grant to Barbarian");
        assert_eq!(bonus(&lycanthropy, 224, 5, &pelt, false), 3);
        // Non-class oskill (e.g. Wolfhowl +3 Lycanthropy on Barbarian) directly grants to any class.
        let oskill = [sv(ITEM_NONCLASSSKILL, 224, 3), sv(ITEM_ALLSKILLS, 0, 1)];
        assert!(has_direct_grant(&lycanthropy, 224, 4, &oskill));
        assert_eq!(bonus(&lycanthropy, 224, 4, &oskill, false), 4);
    }
}
