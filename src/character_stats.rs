//! Advanced Stats totals of the local player (vigor-shock): the same sources and reducer as the character sheet
//! resistances (`resistance_feed`, `character_panel::resistance_sources`), for every stat a source carries. A row
//! is published only where its total is complete and nonzero; the panel words it with the installed itemstatcost
//! descriptions (`presentation::model::advanced_stats`). Nothing here formats a value.
//!
//! Per stat S the sources are the base attributes, the player's states, and the items layer read for S and the op
//! stats targeting S (`resistance_items::item_layer` with that filter), reduced by `Sources::reduce_stats` with every
//! itemstatcost.txt op row. So an unknown that touches only other stats (a rolled gem mod, a set list whose
//! activation is open while it carries other stats) leaves S known; an item whose lists are unknown, an open set
//! mask or a worn set bonus leave every stat unknown. Op source stats (per-level rows) get no row of their own.
//!
//! **Hidden passives.** States with `nosend` in states.txt never reach the client (installed: criticalstrike,
//! dodge, avoid, evade, warmth, summonresist, bloodoath, sigil and others). The stats of a skill whose
//! `passivestate` or `aurastate` is such a state (`passivestat1..14`, `aurastat1..6`) are therefore never received:
//! Warmth's `manarecoverybonus`, Critical Strike, Dodge / Avoid / Evade, Summon Resist, Blood Oath, the Warlock
//! sigils. They stay unknown for a player whose class owns the skill (or whose class is not read), and for any
//! player whose merging items grant the skill through `item_nonclassskill` (97, param = skill id).
//! - Local calculation of hidden stats is a hypothesis. Compute only reviewed [`LOCAL_PASSIVES`] and leave
//!   the other hidden contributions unknown.
//! - Skills with `passivestat` columns but no `passivestate` are summons (Valkyrie, golems, Spirit Wolf, sentries):
//!   their stats go to the pet, not the player (installed skills.txt, host 3.3.93847).
//!
//! **Local passives** ([`local_passive_totals`], currently Warmth). D2R parity is unconfirmed.
//!
//! - Evaluate each `passivecalcN` for `passivestatN` using the highest skill instance. A missing instance,
//!   an active aura or a zero level contributes nothing. Skills with `passiveitype` or `aurastate` are unsupported.
//! - Clamp hard rank plus bonuses to the range from 0 to experience.txt `MaxLvl` for class 0 (installed 99).
//! - Bonuses include +2 under `shrine_skill`, `item_allskills` (127), and
//!   for a skill of the player's class + `item_addclassskills` (83, param class) + `item_addskill_tab` (188, param
//!   skilldesc.txt `SkillPage` + 8 * class - 1, when the page is set) + `item_nonclassskill` (97, param skill) capped
//!   at 3; for another class's skill + `item_nonclassskill` uncapped; then + `item_elemskill` (126, param the
//!   skill's elemtypes.txt row) when `EType` is set, + `item_singleskill` (107, param skill). Each is the unit's
//!   total (base + items + states).
//! - Assume no additional level bonus. A current 0x21 bonus (`skill_packets` `Bonus::Reported`) must match
//!   the calculated bonus or the stat stays unknown.
//! - Formulas read: sums of integers, `lvl`, `parN` and `lnXY` (`SkillCalc.txt`: `parX + (lvl - 1) * parY`; public
//!   documentation, D2R Data Guide). Anything else stays unknown.
//! - Hard ranks are the server's (0x94 / 0x21, `skill_packets`); the list must have arrived. An ambiguous or
//!   unpublished rank, an unknown class, an unknown bonus stat source, an op row targeting a bonus stat, or an item
//!   granting the skill before its entry arrived: unknown.
//! - No double counting: the passive state is nosend, so the states layer never holds its list. If the server does
//!   report that state, the stat stays unknown (its list may already be in the states layer). The stat's other
//!   sources (gear, other states, base) are reduced as for every other total; the passive part is added once.
//! - Installed (host 3.3.93847): Warmth (37) `passivestate` warmth (states.txt 70, `nosend` 1), `passivestat1`
//!   `manarecoverybonus` (27), `passivecalc1` `ln12`, Param1 30, Param2 12, skilldesc `SkillPage` 1, `EType` fire
//!   (elemtypes.txt row 1); `shrine_skill` is states.txt 134 (sent).
//!
//! **Unlearned hidden skills** (same reducer, every hidden skill, not only [`LOCAL_PASSIVES`]): a passive or
//! aura list needs a skill instance on the unit. A hidden skill the server's 0x94 list confirms absent
//! ([`Instance::Absent`]) contributes nothing, unless an item stat could give it a level or an instance before its
//! 0x21 entry arrives: any nonzero `item_allskills`, `item_elemskill`, `item_addskill_tab`, `item_addclassskills`
//! of the skill's class (any class when it has none), `item_nonclassskill` / `item_singleskill` of the skill,
//! `item_aura` (151) of the skill, or a skill-event / charged stat (195..=204) of the skill. Those keep the stat
//! unknown. Example: a Warlock without any sigil entry gets its `damagepercent` / `item_armor_percent` rows back.
//!
//! **Resist auras.** Resist Fire / Cold / Lightning have `passivestate`
//! `passive_resistfire` / `passive_resistcold` / `passive_resistltng` (states.txt 181..183, no `nosend`),
//! `passivecalc1` `skill('<self>'.blvl)/2` on `maxfireresist` / `maxcoldresist` / `maxlightresist`, and `aurastate`
//! `resistfire` / `resistcold` / `resistlight` whose `aurastat2` is the full `blvl` (installed, host 3.3.93847).
//! The passive list applies while the aura is off. Starting the aura removes the list and ending it
//! restores the passive. State updates carry a list (0xA8) or mark the state active without one (0xA7).
//! The 0xAA snapshot includes all states and their lists. Since `unit_states` replaces the list on 0xA7
//! or 0xA8, computing this maximum locally would double count it. D2R parity is unconfirmed.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use d2r_ui::character_panel::resistance_sources::{Layer, OpRules, Sources, StatValue, VitalRates};

use crate::resistance_items::{item_layer, item_layer_with_unit, listed_stats, Held, ItemRules};
use crate::skill_requirements::class_ids;

pub const STATES: &str = "data/global/excel/states.txt";
pub const ELEMTYPES: &str = "data/global/excel/elemtypes.txt";
pub const EXPERIENCE: &str = "data/global/excel/experience.txt";

/// itemstatcost.txt `item_nonclassskill`: an item skill any class uses (param = skill id).
const ITEM_NONCLASSSKILL: u16 = 97;
/// Other stats that contribute to skill level bonuses.
const ITEM_ADDCLASSSKILLS: u16 = 83;
const ITEM_SINGLESKILL: u16 = 107;
const ITEM_ELEMSKILL: u16 = 126;
const ITEM_ALLSKILLS: u16 = 127;
const ITEM_ADDSKILL_TAB: u16 = 188;
const BONUS_STATS: [u16; 6] = [ITEM_ADDCLASSSKILLS, ITEM_NONCLASSSKILL, ITEM_SINGLESKILL, ITEM_ELEMSKILL, ITEM_ALLSKILLS, ITEM_ADDSKILL_TAB];
/// Item stats that can give a unit a skill or its aura without a learned rank (module note "Unlearned hidden
/// skills"): `item_aura` (151, param skill) and the skill-event / charged stats 195..=204 (param skill << 6 | level).
const ITEM_AURA: u16 = 151;
const ITEM_SKILL_EVENTS: std::ops::RangeInclusive<u16> = 195..=204;

/// skills.txt `skill` names whose hidden passive is computed locally (module note "Local passives"). Reviewed:
/// Warmth (one plain `passivestat`, no `aurastate`, no `passiveitype`). Others stay unknown until reviewed.
pub const LOCAL_PASSIVES: &[&str] = &["Warmth"];

/// The installed facts of one local passive (module note).
#[derive(Clone, Debug, PartialEq, Eq)]
struct LocalPassive {
    skill: u16,
    /// playerclass.txt id of `charclass`.
    class: Option<u8>,
    /// states.txt `*ID` of `passivestate`.
    state: u16,
    /// skilldesc.txt `SkillPage` (0: none).
    page: i32,
    /// elemtypes.txt row of `EType` (0: none).
    etype: u32,
    /// `aurastate` or `passiveitype` set: not ported.
    unported: bool,
    /// (`passivestatN` stat id, `passivecalcN`)
    stats: Vec<(u16, String)>,
    /// `Param1..8`
    params: Vec<Option<i32>>,
}

/// What the server confirmed of the local player's instance of a skill (`d2_gs::skill_packets`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Instance {
    /// The 0x94 list arrived and holds no entry for the skill, nor did a later 0x21 add one.
    Absent,
    /// The server's hard rank and its last 0x21 bonus while current (`None`: not reported or stale).
    Hard { rank: u8, bonus: Option<u8> },
    /// List not received, an ambiguous or an unpublished rank.
    Unknown,
}

/// A skill whose stats sit in a nosend state.
#[derive(Clone, Debug, PartialEq, Eq)]
struct HiddenSkill {
    skill: u16,
    /// playerclass.txt class id of `charclass`; `None` for a skill no player class owns.
    class: Option<u8>,
    stats: BTreeSet<u16>,
}

/// The hidden passives of the module note, from installed states.txt, skills.txt and playerclass.txt.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HiddenPassives {
    skills: Vec<HiddenSkill>,
    /// [`LOCAL_PASSIVES`] with their installed facts ([`Self::add_local`]); empty: nothing computed.
    local: Vec<LocalPassive>,
    /// states.txt `*ID` of `shrine_skill`; None: not read (no local passive level).
    shrine_state: Option<u16>,
    /// experience.txt `MaxLvl` for class 0, or `None` if unread.
    max_level: Option<i32>,
}

fn rows(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect();
    (header, rows)
}

fn cell<'a>(row: &[&'a str], col: usize) -> &'a str {
    row.get(col).copied().unwrap_or("")
}

fn col(header: &[&str], table: &str, name: &str) -> Result<usize, String> {
    header.iter().position(|h| h.eq_ignore_ascii_case(name)).ok_or_else(|| format!("{table} has no `{name}` column"))
}

impl HiddenPassives {
    /// Columns by name; `stat_id` maps an itemstatcost.txt `Stat` name to its `*ID` (`ItemRules::stat_id`).
    pub fn parse(states_txt: &str, skills_txt: &str, playerclass_txt: &str, stat_id: impl Fn(&str) -> Option<u16>) -> Result<Self, String> {
        let (header, states) = rows(states_txt);
        let (state, nosend) = (col(&header, "states.txt", "state")?, col(&header, "states.txt", "nosend")?);
        let hidden: BTreeSet<&str> = states.iter().filter(|r| cell(r, nosend) == "1").map(|r| cell(r, state)).filter(|s| !s.is_empty()).collect();
        let classes = class_ids(playerclass_txt)?;
        let (header, skills) = rows(skills_txt);
        let (id, class) = (col(&header, "skills.txt", "*Id")?, col(&header, "skills.txt", "charclass")?);
        // (state column, its numbered stat columns)
        let mut groups = Vec::new();
        for (state, prefix) in [("passivestate", "passivestat"), ("aurastate", "aurastat")] {
            let numbered: Vec<usize> = (0..header.len())
                .filter(|&c| header[c].strip_prefix(prefix).is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())))
                .collect();
            groups.push((col(&header, "skills.txt", state)?, numbered));
        }
        let mut out = Vec::new();
        for (i, r) in skills.iter().enumerate() {
            let mut stats = BTreeSet::new();
            for (state, numbered) in &groups {
                if !hidden.contains(cell(r, *state)) {
                    continue;
                }
                for &c in numbered {
                    match cell(r, c) {
                        "" => {}
                        name => {
                            stats.insert(stat_id(name).ok_or_else(|| format!("skills.txt `{}`: stat `{name}` unknown", header[c]))?);
                        }
                    }
                }
            }
            if stats.is_empty() {
                continue;
            }
            let skill = match cell(r, id) {
                "" => u16::try_from(i).map_err(|_| format!("skills.txt row {i}"))?,
                v => v.parse().map_err(|_| format!("skills.txt `*Id` `{v}`"))?,
            };
            let class = match cell(r, class) {
                "" => None,
                c => Some(*classes.get(c).ok_or_else(|| format!("skills.txt `charclass` `{c}` is not a playerclass.txt code"))?),
            };
            out.push(HiddenSkill { skill, class, stats });
        }
        Ok(HiddenPassives { skills: out, ..Self::default() })
    }

    /// The installed facts of the [`LOCAL_PASSIVES`] (module note "Local passives"), columns by name. A reviewed
    /// skill without a hidden passive is skipped; a row that cannot be read fails the whole call (nothing computed).
    #[allow(clippy::too_many_arguments)]
    pub fn add_local(
        &mut self,
        states_txt: &str,
        skills_txt: &str,
        skilldesc_txt: &str,
        elemtypes_txt: &str,
        experience_txt: &str,
        playerclass_txt: &str,
        stat_id: impl Fn(&str) -> Option<u16>,
    ) -> Result<(), String> {
        let (header, rows_) = rows(states_txt);
        let (state_c, id_c) = (col(&header, "states.txt", "state")?, col(&header, "states.txt", "*ID")?);
        let state_ids: HashMap<&str, u16> = rows_.iter().filter_map(|r| Some((cell(r, state_c), cell(r, id_c).parse().ok()?))).collect();
        let shrine_state = *state_ids.get("shrine_skill").ok_or("states.txt has no `shrine_skill` row")?;
        let (header, rows_) = rows(skilldesc_txt);
        let (desc_c, page_c) = (col(&header, "skilldesc.txt", "skilldesc")?, col(&header, "skilldesc.txt", "SkillPage")?);
        let pages: HashMap<&str, i32> = rows_.iter().map(|r| (cell(r, desc_c), cell(r, page_c).parse().unwrap_or(0))).collect();
        // Keep elemtypes.txt in row order. Row 0 (`None`) has no code.
        let (header, rows_) = rows(elemtypes_txt);
        let code_c = col(&header, "elemtypes.txt", "Code")?;
        let etypes: Vec<&str> = rows_.iter().map(|r| cell(r, code_c)).collect();
        // experience.txt `MaxLvl` row, class 0's column (its playerclass.txt `Player Class` text).
        let (header, rows_) = rows(playerclass_txt);
        let class0 = cell(rows_.first().ok_or("playerclass.txt has no row")?, col(&header, "playerclass.txt", "Player Class")?).to_owned();
        let (header, rows_) = rows(experience_txt);
        let (level_c, class0_c) = (col(&header, "experience.txt", "Level")?, col(&header, "experience.txt", &class0)?);
        let max_level = rows_
            .iter()
            .find(|r| cell(r, level_c).eq_ignore_ascii_case("MaxLvl"))
            .and_then(|r| cell(r, class0_c).parse().ok())
            .ok_or("experience.txt has no `MaxLvl` value for class 0")?;
        let classes = class_ids(playerclass_txt)?;
        let (header, rows_) = rows(skills_txt);
        let c = |name: &str| col(&header, "skills.txt", name);
        let (name_c, id_c, class_c, desc_c) = (c("skill")?, c("*Id")?, c("charclass")?, c("skilldesc")?);
        let (pstate_c, astate_c, itype_c, etype_c) = (c("passivestate")?, c("aurastate")?, c("passiveitype")?, c("EType")?);
        let numbered = |prefix: &str| -> Vec<(u32, usize)> {
            (0..header.len()).filter_map(|i| Some((header[i].strip_prefix(prefix)?.parse::<u32>().ok()?, i))).collect()
        };
        let (stat_cols, calc_cols, param_cols) = (numbered("passivestat"), numbered("passivecalc"), numbered("Param"));
        let mut local = Vec::new();
        for (i, r) in rows_.iter().enumerate() {
            if !LOCAL_PASSIVES.contains(&cell(r, name_c)) {
                continue;
            }
            let skill: u16 = match cell(r, id_c) {
                "" => u16::try_from(i).map_err(|_| format!("skills.txt row {i}"))?,
                v => v.parse().map_err(|_| format!("skills.txt `*Id` `{v}`"))?,
            };
            if !self.skills.iter().any(|h| h.skill == skill) {
                continue;
            }
            let pstate = cell(r, pstate_c);
            let state = *state_ids.get(pstate).ok_or_else(|| format!("skills.txt `passivestate` `{pstate}` is not a states.txt row"))?;
            let etype = match cell(r, etype_c) {
                "" => 0,
                e => u32::try_from(etypes.iter().position(|t| *t == e).ok_or_else(|| format!("`EType` `{e}` is not an elemtypes.txt code"))?)
                    .map_err(|_| "elemtypes.txt row".to_owned())?,
            };
            let mut stats = Vec::new();
            for &(n, sc) in &stat_cols {
                match cell(r, sc) {
                    "" => {}
                    name => {
                        let id = stat_id(name).ok_or_else(|| format!("skills.txt `passivestat{n}`: stat `{name}` unknown"))?;
                        let calc = calc_cols.iter().find(|(m, _)| *m == n).map_or("", |&(_, cc)| cell(r, cc));
                        stats.push((id, calc.to_owned()));
                    }
                }
            }
            let mut params = vec![None; param_cols.iter().map(|&(n, _)| n as usize).max().unwrap_or(0)];
            for &(n, pc) in &param_cols {
                if n >= 1 {
                    params[n as usize - 1] = cell(r, pc).parse().ok();
                }
            }
            local.push(LocalPassive {
                skill,
                class: match cell(r, class_c) {
                    "" => None,
                    code => Some(*classes.get(code).ok_or_else(|| format!("skills.txt `charclass` `{code}` is not a playerclass.txt code"))?),
                },
                state,
                page: pages.get(cell(r, desc_c)).copied().unwrap_or(0),
                etype,
                unported: !cell(r, astate_c).is_empty() || !cell(r, itype_c).is_empty(),
                stats,
                params,
            });
        }
        self.local = local;
        self.shrine_state = Some(shrine_state);
        self.max_level = Some(max_level);
        Ok(())
    }

    /// The skill ids whose instances [`local_passive_totals`] reads: every hidden skill (the [`LOCAL_PASSIVES`] are
    /// among them; the others only for "Unlearned hidden skills").
    pub fn local_skills(&self) -> Vec<u16> {
        self.skills.iter().map(|h| h.skill).collect()
    }

    /// The hidden skills that apply to a player of `class` with `granted` item skills ([`Self::hidden`]).
    fn applying(&self, class: Option<u8>, granted: Option<&BTreeSet<u16>>) -> impl Iterator<Item = &HiddenSkill> {
        self.skills
            .iter()
            .filter(move |s| (s.class.is_some() && class.is_none_or(|c| s.class == Some(c))) || granted.is_none_or(|g| g.contains(&s.skill)))
    }

    /// The stats that stay unknown for a player of `class` (`None`: not read, every class) whose merging items grant
    /// the skills `granted` (`item_nonclassskill` params; `None`: not known, every skill).
    pub fn hidden(&self, class: Option<u8>, granted: Option<&BTreeSet<u16>>) -> BTreeSet<u16> {
        self.applying(class, granted).flat_map(|s| s.stats.iter().copied()).collect()
    }
}

/// The `item_nonclassskill` skills of the merging items; None: not known.
fn granted_skills(held: &[Held], rules: &ItemRules, level: Option<i32>) -> Option<BTreeSet<u16>> {
    match item_layer(held, rules, level, &|id: u16| id == ITEM_NONCLASSSKILL) {
        Layer::Known(v) => v
            .iter()
            .filter(|s| s.value > 0)
            .map(|s| u16::try_from(s.param).ok())
            .collect::<Option<BTreeSet<u16>>>(),
        Layer::Unknown(_) => None,
    }
}

/// Every skill granted by a merging item without a learned rank:
/// all nonzero `item_nonclassskill` (97, any class) plus own-class `item_singleskill` (107) with `value > 0`.
/// None when the item layer is not known.
pub fn granted_oskills(
    held: &[Held],
    rules: &ItemRules,
    level: Option<i32>,
    is_own_class: impl Fn(u16) -> bool,
) -> Option<BTreeSet<u16>> {
    match item_layer(held, rules, level, &|id: u16| id == ITEM_NONCLASSSKILL || id == ITEM_SINGLESKILL) {
        Layer::Known(v) => {
            let mut out = BTreeSet::new();
            for s in v {
                if s.value <= 0 {
                    continue;
                }
                let Ok(skill) = u16::try_from(s.param) else { continue };
                if s.stat == ITEM_NONCLASSSKILL || (s.stat == ITEM_SINGLESKILL && is_own_class(skill)) {
                    out.insert(skill);
                }
            }
            Some(out)
        }
        Layer::Unknown(_) => None,
    }
}

/// Whether a merging item gives `skill` an instance without a learned rank: a nonzero `item_nonclassskill`
/// (97) or, for the player's class, `item_singleskill` (107), both keyed by skill. These can add an entry
/// with hard rank 0 via 0x21. Removing the last bonus can select Attack and drop that entry silently.
/// None: the item layer is not known.
pub fn item_grants_skill(held: &[Held], rules: &ItemRules, level: Option<i32>, skill: u16, own_class_skill: bool) -> Option<bool> {
    let relevant = |id: u16| id == ITEM_NONCLASSSKILL || (own_class_skill && id == ITEM_SINGLESKILL);
    match item_layer(held, rules, level, &relevant) {
        Layer::Known(v) => Some(v.iter().any(|s| s.value > 0 && s.param == u32::from(skill) && relevant(s.stat))),
        Layer::Unknown(_) => None,
    }
}

/// [`HiddenPassives::hidden`] for the player's class and the `item_nonclassskill` skills of its merging items.
pub fn hidden_for(passives: &HiddenPassives, class: Option<u8>, held: &[Held], rules: &ItemRules, level: Option<i32>) -> BTreeSet<u16> {
    passives.hidden(class, granted_skills(held, rules, level).as_ref())
}

/// A `passivecalc` in the forms of the module note at skill level `lvl`; anything else is an error.
fn evaluate(formula: &str, lvl: i32, params: &[Option<i32>]) -> Result<i32, String> {
    let par = |n: u32| -> Result<i32, String> {
        n.checked_sub(1).and_then(|i| params.get(i as usize).copied().flatten()).ok_or_else(|| format!("`par{n}` is blank"))
    };
    if formula.trim().is_empty() {
        return Err("blank `passivecalc` (UNRESOLVED)".into());
    }
    let mut sum = 0i32;
    for term in formula.split('+').map(str::trim) {
        let digit = |b: u8| u32::from(b - b'0');
        sum += match term.as_bytes() {
            t if !t.is_empty() && t.iter().all(u8::is_ascii_digit) => term.parse::<i32>().map_err(|e| format!("`{term}`: {e}"))?,
            b"lvl" => lvl,
            [b'p', b'a', b'r', n] if n.is_ascii_digit() => par(digit(*n))?,
            [b'l', b'n', x, y] if x.is_ascii_digit() && y.is_ascii_digit() => par(digit(*x))? + (lvl - 1) * par(digit(*y))?,
            _ => return Err(format!("`passivecalc` term `{term}` is not ported")),
        };
    }
    Ok(sum)
}

/// Whether a nonzero item stat of `values` could give the skill (owned by `class`) a level or an instance (module
/// note "Unlearned hidden skills").
fn may_be_granted(skill: u16, class: Option<u8>, values: &[StatValue]) -> bool {
    let skill = u32::from(skill);
    values.iter().filter(|v| v.value != 0).any(|v| match v.stat {
        ITEM_ALLSKILLS | ITEM_ELEMSKILL | ITEM_ADDSKILL_TAB => true,
        ITEM_ADDCLASSSKILLS => class.is_none_or(|c| v.param == u32::from(c)),
        ITEM_NONCLASSSKILL | ITEM_SINGLESKILL | ITEM_AURA => v.param == skill,
        s if ITEM_SKILL_EVENTS.contains(&s) => v.param >> 6 == skill,
        _ => false,
    })
}

/// One local passive's stat values (module note "Local passives"). `values`: the bonus stats' sources (base, items,
/// states) with their params; `has_state`: whether the player has a state (None: not known).
fn passive_values(
    p: &LocalPassive,
    passives: &HiddenPassives,
    class: Option<u8>,
    instance: Instance,
    values: &[StatValue],
    has_state: &dyn Fn(u16) -> Option<bool>,
) -> Result<BTreeMap<u16, i32>, String> {
    let zero = || -> BTreeMap<u16, i32> { p.stats.iter().map(|&(s, _)| (s, 0)).collect() };
    if p.unported {
        return Err(format!("skill {}: `aurastate` / `passiveitype` not ported", p.skill));
    }
    match has_state(p.state) {
        Some(false) => {}
        Some(true) => return Err(format!("state {} reported by the server: its list may already be in the states layer", p.state)),
        None => return Err(format!("state {} not known", p.state)),
    }
    let sum = |stat: u16, param: i64| -> i32 {
        values.iter().filter(|v| v.stat == stat && i64::from(v.param) == param).map(|v| v.value).sum()
    };
    let skill = i64::from(p.skill);
    let (rank, reported) = match instance {
        Instance::Unknown => return Err(format!("skill {}: hard rank not known", p.skill)),
        Instance::Absent if may_be_granted(p.skill, p.class, values) => {
            return Err(format!("skill {}: an item stat may give it a level, entry not arrived", p.skill))
        }
        Instance::Absent => return Ok(zero()),
        Instance::Hard { rank, bonus } => (rank, bonus),
    };
    let class = class.ok_or("player class not known")?;
    let shrine = passives.shrine_state.ok_or("shrine_skill state not read")?;
    let mut bonus = match has_state(shrine).ok_or("shrine_skill state not known")? {
        true => 2,
        false => 0,
    };
    bonus += sum(ITEM_ALLSKILLS, 0);
    if p.class == Some(class) {
        bonus += sum(ITEM_ADDCLASSSKILLS, i64::from(class));
        if p.page != 0 {
            bonus += sum(ITEM_ADDSKILL_TAB, i64::from(p.page) + 8 * i64::from(class) - 1);
        }
        bonus += sum(ITEM_NONCLASSSKILL, skill).min(3);
    } else {
        bonus += sum(ITEM_NONCLASSSKILL, skill);
    }
    if p.etype != 0 {
        bonus += sum(ITEM_ELEMSKILL, i64::from(p.etype));
    }
    bonus += sum(ITEM_SINGLESKILL, skill);
    // The 0x21 byte is the bonus truncated to 8 bits at send time.
    if let Some(r) = reported.filter(|&r| r != bonus as u8) {
        return Err(format!("skill {}: the server's bonus {r} differs from the computed {bonus}", p.skill));
    }
    let level = (i32::from(rank) + bonus).clamp(0, passives.max_level.ok_or("experience.txt MaxLvl not read")?);
    if level == 0 {
        return Ok(zero());
    }
    p.stats.iter().map(|(s, calc)| -> Result<(u16, i32), String> { Ok((*s, evaluate(calc, level, &p.params)?)) }).collect()
}

/// The Advanced Stats rows of hidden stats that the [`LOCAL_PASSIVES`] and unlearned hidden skills make complete
/// (module note): for each hidden stat S whose every applying hidden skill is a local passive with known values or
/// an unlearned, ungrantable skill (0), the reduced total of S's other sources plus those values, when nonzero. Every other hidden stat gets no row. `instance`: the server's view of a
/// skill (local player); `has_state`: whether the player has a state (None: not known).
#[allow(clippy::too_many_arguments)]
pub fn local_passive_totals(
    passives: &HiddenPassives,
    class: Option<u8>,
    instance: &dyn Fn(u16) -> Instance,
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    rules: &ItemRules,
    ops: &OpRules,
    level: Option<i32>,
    has_state: &dyn Fn(u16) -> Option<bool>,
) -> Vec<(u16, i32)> {
    let granted = granted_skills(held, rules, level);
    let hidden = passives.hidden(class, granted.as_ref());
    // The bonus and grant stats' sources; an op row that targets one of them is not ported.
    let input = |id: u16| BONUS_STATS.contains(&id) || id == ITEM_AURA || ITEM_SKILL_EVENTS.contains(&id);
    let feeds_bonus = |id: u16| input(id) || ops.stats.get(&id).is_some_and(|o| o.targets.iter().any(|&t| input(t)));
    let values: Option<Vec<StatValue>> = match item_layer(held, rules, level, &feeds_bonus) {
        Layer::Known(items) => {
            let all: Vec<StatValue> = base.iter().chain(states).filter(|s| feeds_bonus(s.stat)).copied().chain(items).collect();
            all.iter().all(|s| input(s.stat)).then_some(all)
        }
        Layer::Unknown(_) => None,
    };
    let mut out = Vec::new();
    for &stat in &hidden {
        let applying: Vec<&HiddenSkill> = passives.applying(class, granted.as_ref()).filter(|s| s.stats.contains(&stat)).collect();
        let mut part = 0i32;
        let mut known = values.is_some();
        for h in &applying {
            let value = match passives.local.iter().find(|l| l.skill == h.skill) {
                Some(l) => values
                    .as_deref()
                    .and_then(|v| passive_values(l, passives, class, instance(l.skill), v, has_state).ok())
                    .and_then(|m| m.get(&stat).copied()),
                // Not computed: only an unlearned, ungrantable skill is known (no list, contribution 0).
                None => values
                    .as_deref()
                    .filter(|v| instance(h.skill) == Instance::Absent && !may_be_granted(h.skill, h.class, v))
                    .map(|_| 0),
            };
            match value {
                Some(v) => part += v,
                None => known = false,
            }
        }
        if !known || applying.is_empty() {
            continue;
        }
        let mut others = hidden.clone();
        others.remove(&stat);
        let rest = totals(base, states, held, rules, ops, level, &others, Some(stat)).into_iter().find(|&(s, _)| s == stat);
        if let Some((_, rest)) = rest {
            if rest + part != 0 {
                out.push((stat, rest + part));
            }
        }
    }
    out
}

/// Compute boosted Max Life / Max Mana / Max Stamina denominators and effective
/// Vitality / Energy totals from installed `charstats.txt` + `itemstatcost.txt` op 1/2/8/9/11 rules.
/// Kill-switch: `D2R_BOOSTED_VITALS_MAX=0` disables and reverts to raw base 0x1D..0x1F maxima.
pub fn boosted_vitals_max() -> bool {
    !matches!(
        std::env::var("D2R_BOOSTED_VITALS_MAX").ok().as_deref().map(str::trim),
        Some("0" | "false" | "FALSE" | "off" | "OFF")
    )
}

/// Installed `charstats.txt` vital growth rates for ops 8 and 9, in quarter-points per attribute point.
/// Shift left by 6 to convert to 8.8 fixed point.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VitalClassRates {
    pub life_per_vitality: i32,
    pub stamina_per_vitality: i32,
    pub mana_per_magic: i32,
}

/// `charstats.txt` vital rates by class id (`playerclass.txt` order, `Expansion` separator skipped).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VitalsRules {
    pub classes: Vec<VitalClassRates>,
}

impl VitalsRules {
    pub fn parse(charstats_txt: &str) -> Result<Self, String> {
        let (h, r) = rows(charstats_txt);
        let col_ci = |name: &str| {
            h.iter()
                .position(|c| c.eq_ignore_ascii_case(name))
                .ok_or_else(|| format!("charstats.txt has no `{name}` column"))
        };
        let (life_c, stam_c, mana_c) = (
            col_ci("LifePerVitality")?,
            col_ci("StaminaPerVitality")?,
            col_ci("ManaPerMagic")?,
        );
        let classes = r
            .iter()
            .filter(|row| row.first().copied() != Some("Expansion"))
            .map(|row| VitalClassRates {
                life_per_vitality: cell(row, life_c).parse::<i32>().unwrap_or(0),
                stamina_per_vitality: cell(row, stam_c).parse::<i32>().unwrap_or(0),
                mana_per_magic: cell(row, mana_c).parse::<i32>().unwrap_or(0),
            })
            .collect();
        Ok(Self { classes })
    }
}

/// Presentation-only boosted Max Life (stat 7), Max Mana (stat 9), Max Stamina (stat 11)
/// and 8.8 fixed-point Max Stamina from confirmed base attributes, merged items, states, `itemstatcost.txt` op
/// rules (`Sources::vital_total`) and `charstats.txt` per-point class rates.
/// Any unknown item/state layer or unsupported nonzero op leaves that vital `None` (never partial).
#[allow(clippy::too_many_arguments)]
pub fn vital_maxima(
    vitals: &VitalsRules,
    class: Option<u8>,
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    rules: &ItemRules,
    ops: &OpRules,
    level: Option<i32>,
    hidden: &BTreeSet<u16>,
) -> ([Option<u32>; 3], Option<u32>) {
    if !boosted_vitals_max() {
        return ([None; 3], None);
    }
    let Some(rates) = class.and_then(|c| vitals.classes.get(usize::from(c))).copied() else {
        return ([None; 3], None);
    };
    let rates = VitalRates { life: rates.life_per_vitality, stamina: rates.stamina_per_vitality, mana: rates.mana_per_magic };
    let [hp_q8, mana_q8, stam_q8] = [7, 9, 11].map(|target| -> Option<i32> {
        let inputs = ops.inputs(target);
        if inputs.iter().any(|stat| hidden.contains(stat)) || !base.iter().any(|s| s.stat == target) {
            return None;
        }
        let sources = Sources {
            base: Layer::Known(base.to_vec()),
            items: item_layer_with_unit(base, states, held, rules, level, &|id| inputs.contains(&id)),
            states: Layer::Known(states.to_vec()),
            level,
        };
        Some(sources.vital_total(ops, rates, target)?.max(0))
    });
    let to_display = |q8: Option<i32>| q8.and_then(|v| u32::try_from(v >> 8).ok());
    (
        [to_display(hp_q8), to_display(mana_q8), to_display(stam_q8)],
        stam_q8.and_then(|v| u32::try_from(v).ok()),
    )
}

/// The Advanced Stats totals (module note): every stat a source carries or an op row of a carried stat targets,
/// whose total is complete and nonzero, ascending by stat id. Also return a complete zero for an explicitly
/// requested stat when another consumer needs to distinguish zero from a missing total.
pub fn totals(
    base: &[StatValue],
    states: &[StatValue],
    held: &[Held],
    rules: &ItemRules,
    ops: &OpRules,
    level: Option<i32>,
    hidden: &BTreeSet<u16>,
    requested: Option<u16>,
) -> Vec<(u16, i32)> {
    let mut candidates: BTreeSet<u16> = base.iter().chain(states).map(|s| s.stat).collect();
    candidates.extend(requested);
    candidates.extend(listed_stats(held));
    candidates.extend(rules.base_stat_ids(held)); // Armor base speed (stat 67) outside the lists
    candidates.extend(rules.gem_stat_ids());
    candidates.extend(rules.set_stat_ids(held));
    let mut carried: Vec<u16> = candidates.iter().copied().collect();
    while let Some(s) = carried.pop() {
        for &target in ops.stats.get(&s).into_iter().flat_map(|op| &op.targets) {
            if candidates.insert(target) {
                carried.push(target);
            }
        }
    }
    let admit_primary_op = boosted_vitals_max();
    let mut out = Vec::new();
    for &stat in candidates.iter().filter(|&&s| {
        if hidden.contains(&s) {
            return false;
        }
        match ops.stats.get(&s) {
            None => true,
            // Energy (stat 1, op 8 -> maxmana) and Vitality (stat 3, op 9 -> maxhp/maxstamina) have outgoing ops
            // but are still primary character totals in their own right when the base attribute is present.
            Some(op) if admit_primary_op && matches!((s, op.op), (1, 8) | (3, 9)) => {
                base.iter().any(|b| b.stat == s)
            }
            Some(_) => false,
        }
    }) {
        let inputs = ops.inputs(stat);
        if inputs.iter().any(|s| hidden.contains(s)) {
            continue;
        }
        let relevant = |id: u16| inputs.contains(&id);
        let sources = Sources {
            base: Layer::Known(base.to_vec()),
            items: item_layer_with_unit(base, states, held, rules, level, &relevant),
            states: Layer::Known(states.to_vec()),
            level,
        };
        if let Some(&Some(v)) = sources.reduce_stats(Some(ops), &[stat]).get(&stat) {
            if v != 0 || requested == Some(stat) {
                out.push((stat, v));
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Authored rows in the installed column layout (names as installed).
    const STATES_TXT: &str = "state\t*ID\tnosend\nwarmth\t0\t1\nfiremastery\t1\t\ncriticalstrike\t2\t1\nsigil\t3\t1\n";
    const SKILLS_TXT: &str = "skill\t*Id\tcharclass\tpassivestate\tpassivestat1\tpassivestat2\taurastate\taurastat1\n\
                              Warmth\t0\tsor\twarmth\tmanarecoverybonus\t\t\t\n\
                              Fire Mastery\t1\tsor\tfiremastery\tpassive_fire_mastery\t\t\t\n\
                              Critical Strike\t2\tama\tcriticalstrike\tpassive_critical_strike\t\t\t\n\
                              Valkyrie\t3\tama\t\ttohit\t\t\t\n\
                              Sigil Rancor\t4\twar\t\t\t\tsigil\tdamagepercent\n";
    const PLAYERCLASS_TXT: &str = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\nExpansion\t\nWarlock\twar\n";

    fn stat_id(name: &str) -> Option<u16> {
        Some(match name {
            "manarecoverybonus" => 27,
            "passive_fire_mastery" => 329,
            "passive_critical_strike" => 337,
            "tohit" => 19,
            "damagepercent" => 25,
            _ => return None,
        })
    }

    #[test]
    fn nosend_passive_and_aura_stats_by_class_and_item_skill() {
        let p = HiddenPassives::parse(STATES_TXT, SKILLS_TXT, PLAYERCLASS_TXT, stat_id).unwrap();
        // sorceress (class 1): Warmth only; a sent passive state (Fire Mastery) and a summon (Valkyrie) never hide
        let none = BTreeSet::new();
        assert_eq!(p.hidden(Some(1), Some(&none)), BTreeSet::from([27]));
        assert_eq!(p.hidden(Some(0), Some(&none)), BTreeSet::from([337]));
        // the Warlock after the Expansion separator is class 2; its sigil aura stat hides
        assert_eq!(p.hidden(Some(2), Some(&none)), BTreeSet::from([25]));
        // an item granting Warmth to an Amazon; an unknown class or unknown item skills hide every one
        assert_eq!(p.hidden(Some(0), Some(&BTreeSet::from([0]))), BTreeSet::from([27, 337]));
        assert_eq!(p.hidden(None, Some(&none)), BTreeSet::from([25, 27, 337]));
        assert_eq!(p.hidden(Some(1), None), BTreeSet::from([25, 27, 337]));
        // a stat name itemstatcost.txt does not know: the reader fails instead of dropping it
        assert!(HiddenPassives::parse(STATES_TXT, SKILLS_TXT, PLAYERCLASS_TXT, |n| (n != "manarecoverybonus").then(|| stat_id(n)).flatten()).is_err());
    }

    fn s(stat: u16, value: i32) -> StatValue {
        StatValue { stat, param: 0, value }
    }

    /// One per-level op row (`item_tohit_perlevel` 224: op 2, param 1, base level, target tohit 19).
    const ISC: &str = "Stat\t*ID\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                       level\t12\t0\t\t\t\t\t\t\n\
                       tohit\t19\t0\t\t\t\t\t\t\n\
                       item_tohit_perlevel\t224\t0\t2\t1\tlevel\ttohit\t\t\n";

    #[test]
    fn complete_nonzero_totals_with_op_rows_and_hidden_stats() {
        let ops = OpRules::parse_for(ISC, |_| true).unwrap();
        let rules = ItemRules::default();
        // base tohit 50, attack rating per level 2/2 at level 10 (+10), velocity 0 from states, MF 20, hidden 27
        let base = [s(12, 10), s(19, 50), s(224, 2)];
        let states = [s(80, 20), s(67, 0), s(27, 30), StatValue { stat: 107, param: 54, value: 1 }];
        let hidden = BTreeSet::from([27]);
        let got = totals(&base, &states, &[], &rules, &ops, Some(10), &hidden, None);
        // level 12 is a total too (the panel model drops the character page stats); 224 is an op source: no row;
        // 67 is zero: no row; 107 carries a param: no param-free total
        assert_eq!(got, [(12, 10), (19, 60), (80, 20)]);
        // without the character level the per-level contribution is not evaluated: tohit is not published
        let got = totals(&base[1..], &states, &[], &rules, &ops, None, &hidden, None);
        assert_eq!(got, [(80, 20)]);
    }

    /// Authored rows in the installed column layout; the Warmth values are the installed ones (host 3.3.93847).
    const LOCAL_STATES: &str = "state\t*ID\tnosend\nwarmth\t70\t1\nshrine_skill\t134\t\n";
    const LOCAL_SKILLS: &str = "skill\t*Id\tcharclass\tskilldesc\tpassivestate\tpassivestat1\tpassivecalc1\tpassiveitype\taurastate\taurastat1\tEType\tParam1\tParam2\n\
                                Warmth\t37\tsor\twarmth\twarmth\tmanarecoverybonus\tln12\t\t\t\tfire\t30\t12\n";
    const LOCAL_SKILLDESC: &str = "skilldesc\tSkillPage\nwarmth\t1\n";
    const LOCAL_ELEMTYPES: &str = "Elemental Type\tCode\nNone\t\nFire\tfire\nLightning\tltng\n";
    const LOCAL_CLASSES: &str = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\n";

    fn warmth(max_level: u32) -> HiddenPassives {
        let experience = format!("Level\tAmazon\tSorceress\tExpRatio\nMaxLvl\t{max_level}\t{max_level}\t10\n0\t0\t0\t1024\n");
        let mut p = HiddenPassives::parse(LOCAL_STATES, LOCAL_SKILLS, LOCAL_CLASSES, stat_id).unwrap();
        p.add_local(LOCAL_STATES, LOCAL_SKILLS, LOCAL_SKILLDESC, LOCAL_ELEMTYPES, &experience, LOCAL_CLASSES, stat_id).unwrap();
        p
    }

    fn sp(stat: u16, param: u32, value: i32) -> StatValue {
        StatValue { stat, param, value }
    }

    #[test]
    fn warmth_regenerate_mana_from_the_hard_rank_and_the_bonus_stats_or_blank() {
        let p = warmth(99);
        assert_eq!(p.local_skills(), [37]);
        let (rules, ops) = (ItemRules::default(), OpRules::default());
        let sorceress = Some(1);
        let no_shrine = |_: u16| Some(false);
        let run = |p: &HiddenPassives, class: Option<u8>, inst: Instance, states: &[StatValue], has: &dyn Fn(u16) -> Option<bool>| {
            local_passive_totals(p, class, &|_| inst, &[s(12, 30)], states, &[], &rules, &ops, Some(30), has)
        };
        let hard = |rank: u8| Instance::Hard { rank, bonus: None };
        let none: Vec<(u16, i32)> = Vec::new();

        // Known: hard rank 1, no bonus: ln12 = 30; the only source of 27.
        assert_eq!(run(&p, sorceress, hard(1), &[], &no_shrine), [(27, 30)]);
        // Known: rank 5 + shrine 2 + all skills 1 + sorceress skills 2 + tab (page 1 + 8 * 1 - 1 = 8) 1 + fire skills 1
        // + oskill 5 capped at 3 + single skill 1 = level 16: 30 + 15 * 12 = 210, plus 10 from another state's 27.
        // Another class's skills (param 0), another tab (9) and another element (2) do not count.
        let bonus_states = [
            sp(127, 0, 1),
            sp(83, 1, 2),
            sp(83, 0, 4),
            sp(188, 8, 1),
            sp(188, 9, 3),
            sp(126, 1, 1),
            sp(126, 2, 5),
            sp(97, 37, 5),
            sp(107, 37, 1),
            sp(27, 0, 10),
        ];
        let shrine = |id: u16| Some(id == 134);
        assert_eq!(run(&p, sorceress, hard(5), &bonus_states, &shrine), [(27, 220)]);
        // A current 0x21 bonus equal to the computed one confirms it; a different one blanks the row.
        assert_eq!(run(&p, sorceress, Instance::Hard { rank: 5, bonus: Some(11) }, &bonus_states, &shrine), [(27, 220)]);
        assert_eq!(run(&p, sorceress, Instance::Hard { rank: 5, bonus: Some(10) }, &bonus_states, &shrine), none);
        // No Warmth entry in the server's list: no passive list, the other sources only; nothing at all: no row.
        assert_eq!(run(&p, sorceress, Instance::Absent, &[sp(27, 0, 10)], &no_shrine), [(27, 10)]);
        assert_eq!(run(&p, sorceress, Instance::Absent, &[], &no_shrine), none);
        // An entry of rank 0 with no bonus (level 0): no passive list.
        assert_eq!(run(&p, sorceress, hard(0), &[sp(27, 0, 10)], &no_shrine), [(27, 10)]);
        // The level is clamped to experience.txt MaxLvl of class 0 (lowered to 10 here): 30 + 9 * 12.
        assert_eq!(run(&warmth(10), sorceress, hard(20), &[], &no_shrine), [(27, 138)]);

        // Incomplete: blank, never the other sources alone.
        let ten = [sp(27, 0, 10)];
        assert_eq!(run(&p, sorceress, Instance::Unknown, &ten, &no_shrine), none, "hard rank not confirmed");
        assert_eq!(run(&p, None, hard(1), &ten, &no_shrine), none, "class not known");
        assert_eq!(run(&p, sorceress, Instance::Absent, &[sp(97, 37, 1), sp(27, 0, 10)], &no_shrine), none, "granted, entry not arrived");
        // Item bonuses without a learned rank may add the instance (a +Warmth or +all skills item): blank, while an
        // item bonus to another skill or class leaves the unlearned Warmth at 0.
        assert_eq!(run(&p, sorceress, Instance::Absent, &[sp(107, 37, 1), sp(27, 0, 10)], &no_shrine), none, "+1 to Warmth");
        assert_eq!(run(&p, sorceress, Instance::Absent, &[sp(127, 0, 1), sp(27, 0, 10)], &no_shrine), none, "+1 to all skills");
        assert_eq!(run(&p, sorceress, Instance::Absent, &[sp(107, 36, 1), sp(83, 0, 2), sp(27, 0, 10)], &no_shrine), [(27, 10)]);
        assert_eq!(run(&p, sorceress, hard(1), &ten, &|id: u16| (id != 134).then_some(false)), none, "shrine state not known");
        // The warmth state reported after all: its list may already be in the states layer (no double count).
        assert_eq!(run(&p, sorceress, hard(1), &ten, &|id: u16| Some(id == 70)), none, "passive state reported");
        // Without the local tables nothing is computed (the stat stays hidden as before).
        let bare = HiddenPassives::parse(LOCAL_STATES, LOCAL_SKILLS, LOCAL_CLASSES, stat_id).unwrap();
        assert_eq!(run(&bare, sorceress, hard(1), &ten, &no_shrine), none);
        // An op row that feeds a bonus stat is not ported.
        let op_isc = "Stat\t*ID\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                      level\t12\t0\t\t\t\t\t\t\n\
                      item_allskills\t127\t0\t\t\t\t\t\t\n\
                      allskills_perlevel\t500\t0\t2\t3\tlevel\titem_allskills\t\t\n";
        let op_rules = OpRules::parse_for(op_isc, |_| true).unwrap();
        let got = local_passive_totals(&p, sorceress, &|_| hard(1), &[s(12, 30)], &[sp(500, 0, 8)], &[], &rules, &op_rules, Some(30), &no_shrine);
        assert_eq!(got, none);
    }

    #[test]
    fn unlearned_hidden_skills_count_zero_learned_or_grantable_ones_stay_blank() {
        // Warlock (class 2): Sigil Rancor (4) puts `damagepercent` (25) in the nosend `sigil` aura state.
        let p = HiddenPassives::parse(STATES_TXT, SKILLS_TXT, PLAYERCLASS_TXT, stat_id).unwrap();
        let (rules, ops) = (ItemRules::default(), OpRules::default());
        let warlock = Some(2);
        let run = |inst: Instance, states: &[StatValue]| {
            let instance = |id: u16| if id == 4 { inst } else { Instance::Unknown };
            local_passive_totals(&p, warlock, &instance, &[s(12, 30)], states, &[], &rules, &ops, Some(30), &|_: u16| Some(false))
        };
        let none: Vec<(u16, i32)> = Vec::new();
        let ed = sp(25, 0, 15);

        // Known: no sigil entry in the server's list and no item stat that could grant one: the sigil list is
        // absent, 25 is the other sources' total. An item bonus to another skill does not change that.
        assert_eq!(run(Instance::Absent, &[ed]), [(25, 15)]);
        assert_eq!(run(Instance::Absent, &[ed, sp(107, 5, 3), sp(97, 54, 1), sp(151, 5, 4), sp(204, 5 << 6 | 3, 10)]), [(25, 15)]);
        // Incomplete: a learned rank (aura stats not computed), an unconfirmed list, or an item stat that may give
        // the sigil a level or an instance: +skill, +Warlock skills, +all skills, its aura, a charged sigil.
        assert_eq!(run(Instance::Hard { rank: 1, bonus: None }, &[ed]), none, "learned");
        assert_eq!(run(Instance::Unknown, &[ed]), none, "list not received");
        for grant in [sp(107, 4, 1), sp(83, 2, 1), sp(127, 0, 1), sp(126, 1, 1), sp(188, 17, 1), sp(97, 4, 1), sp(151, 4, 3), sp(204, 4 << 6 | 3, 10)] {
            assert_eq!(run(Instance::Absent, &[ed, grant]), none, "{grant:?}");
        }
        // Another class's skills (Amazon, param 0) do not count.
        assert_eq!(run(Instance::Absent, &[ed, sp(83, 0, 2)]), [(25, 15)]);
    }

    #[test]
    fn passive_formulas_in_the_ported_forms_only() {
        let params = [Some(30), Some(12), None];
        assert_eq!(evaluate("ln12", 1, &params), Ok(30));
        assert_eq!(evaluate("ln12", 20, &params), Ok(258));
        assert_eq!(evaluate("par1 + lvl + 4", 3, &params), Ok(37));
        assert!(evaluate("par3", 1, &params).is_err(), "a blank param");
        assert!(evaluate("min(lvl,20)", 1, &params).is_err());
        assert!(evaluate("skill('Fire Bolt'.blvl)*2", 1, &params).is_err());
        assert!(evaluate("", 1, &params).is_err());
    }

    #[test]
    fn boosted_vitals_max_and_primary_energy_vitality_totals() {
        const CHARSTATS: &str = "class\tLifePerVitality\tStaminaPerVitality\tManaPerMagic\n\
                                 Amazon\t12\t4\t6\n\
                                 Sorceress\t8\t4\t8\n\
                                 Necromancer\t8\t4\t8\n\
                                 Paladin\t12\t4\t6\n\
                                 Barbarian\t16\t4\t4\n\
                                 Expansion\t\t\t\n\
                                 Druid\t8\t4\t8\n";
        const VITALS_ISC: &str = "Stat\t*ID\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                  energy\t1\t0\t8\t\t\tmaxmana\t\t\n\
                                  vitality\t3\t0\t9\t\t\tmaxhp\tmaxstamina\t\n\
                                  maxhp\t7\t8\t\t\t\t\t\t\n\
                                  maxmana\t9\t8\t\t\t\t\t\t\n\
                                  maxstamina\t11\t8\t\t\t\t\t\t\n\
                                  level\t12\t0\t\t\t\t\t\t\n\
                                  item_maxhp_percent\t76\t0\t11\t\t\tmaxhp\t\t\n\
                                  item_maxmana_percent\t77\t0\t11\t\t\tmaxmana\t\t\n\
                                  skill_staminapercent\t162\t0\t1\t\t\tmaxstamina\t\t\n\
                                  item_hp_perlevel\t216\t8\t2\t3\tlevel\tmaxhp\t\t\n\
                                  item_mana_perlevel\t217\t8\t2\t3\tlevel\tmaxmana\t\t\n\
                                  item_energy_perlevel\t222\t0\t2\t3\tlevel\tenergy\t\t\n\
                                  item_vitality_perlevel\t223\t0\t2\t3\tlevel\tvitality\t\t\n\
                                  item_stamina_perlevel\t242\t8\t2\t3\tlevel\tmaxstamina\t\t\n";
        let vitals = VitalsRules::parse(CHARSTATS).unwrap();
        assert_eq!(vitals.classes.len(), 6, "Expansion separator skipped");
        assert_eq!(vitals.classes[3], VitalClassRates { life_per_vitality: 12, stamina_per_vitality: 4, mana_per_magic: 6 });

        let ops = OpRules::parse_for(VITALS_ISC, |_| true).unwrap();
        let rules = ItemRules::default();
        let none = BTreeSet::new();
        // Level 99 Paladin (class 3): base vit 359, base enr 15, base maxhp 1253<<8, base maxmana 162<<8, base maxstamina 521<<8
        let base = [
            s(1, 15),
            s(3, 359),
            s(7, 1253 << 8),
            s(9, 162 << 8),
            s(11, 521 << 8),
            s(12, 99),
        ];
        // States/items: +79 vitality (adds 79*3=237 life, 79*1=79 stamina; NOT multiplied by BO!),
        // +20 energy (adds 20*1.5=30 mana), +200 flat life, +100 flat mana, +50% maxhp (BO on 1253+200=1453 -> +726),
        // +50% maxmana (BO on 162+100=262 -> +131), Shako hp/lvl 12<<8 ((99*3072)>>3 = 38016 -> +148 life).
        let states = [
            s(1, 20),
            s(3, 79),
            s(7, 200 << 8),
            s(9, 100 << 8),
            s(76, 50),
            s(77, 50),
            s(216, 12 << 8),
        ];
        // Effective primary totals must include both Energy (35) and Vitality (438)!
        let primary = totals(&base, &states, &[], &rules, &ops, Some(99), &none, None);
        assert!(primary.contains(&(1, 35)), "Energy total must be included: {primary:?}");
        assert!(primary.contains(&(3, 438)), "Vitality total must be included: {primary:?}");

        // Expected boosted maxima:
        // Life: (1253 + 200) = 1453; +50% = +726.5 (floor q8: (1453*256*50)/100 = 185984);
        //       +79*3 = +237 (60672); +148.5 (38016) => total q8 = 371968 + 185984 + 60672 + 38016 = 656640 >> 8 = 2565
        // Mana: (162 + 100) = 262; +50% = +131; +20*1.5 = +30 => 423
        // Stamina: 521 + 79*1 = 600
        let (maxima, stam_q8) = vital_maxima(&vitals, Some(3), &base, &states, &[], &rules, &ops, Some(99), &none);
        assert_eq!(maxima, [Some(2565), Some(423), Some(600)]);
        assert_eq!(stam_q8, Some(600 << 8));

        // Unknown class leaves all None (never partial)
        assert_eq!(vital_maxima(&vitals, None, &base, &states, &[], &rules, &ops, Some(99), &none), ([None; 3], None));
    }
}
