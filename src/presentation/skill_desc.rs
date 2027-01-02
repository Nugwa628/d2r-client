//! Skill tooltips composed from the installed skilldesc.txt lines (Skill Tree and skill bar picker).
//!
//! The tooltip computes display values from the installed tables and confirmed character
//! inputs ([`SkillDescInputs`]: hard and effective ranks from 0x21 / 0x22 / the skill list, the confirmed elemental
//! mastery percentages and the character level). The server still owns every outcome.
//!
//! - Installed tables (3.3.93847) include `skills.txt`, `skilldesc.txt` and `missiles.txt`. Strings come from
//!   `data/local/lng/strings/skills.json` (line templates, skill names) and `ui.json` (`scrollbooktext`).
//! - Formula IDs 0..=72 correspond to `skillcalc.txt` rows `ln12` through `skpt`. Skill references use the
//!   referenced skill's total level. Missile references use the current skill level.
//! - D2R-only codes: installed `skillcalc.txt` & `misscalc.txt`, plus public documentation (D2R Data Guide
//!   `#SkillCalc`): `ln91` = par9 + (lvl-1)*pa10, `dm91`, `ln21`, `dm21`, `ln43`/`ln65`/`ln87`/`ln92`,
//!   `dm43`/`dm65`/`dm87`/`dm92`, `par9` and `pa10`..`pa20` = Param9..Param20, `clc5`..`clc9`/`clc0` =
//!   calc5..calc10, `pst6`..`ps14` = passivecalc6..14, `m1nm`..`m3xm` = elemental damage min/max for
//!   `descmissile1..3` with elemental mastery, `miss.rad` = missile `Radius` formula, `pnma`/`pxma`
//!   "Physical Damage Min/Max (Skill Only)", `pnms`/`pxms` in 256ths.
//! - Line functions: classic 1..=73 (except monster-table codes 13, 34, 39, 45) plus D2R 74..=79.
//! - The tree and bar show desc and dsc2 lines in reverse file order and dsc3 lines in file order. For example,
//!   Blizzard shows Casting Delay before Duration and Cold Damage before Mana Cost. Fractions display one decimal.
//!
//! Tentative rules for D2R
//! - `mael` uses confirmed EType mastery. `mapi` and `manc` use the passivestat formulas for `skill_pierce`
//!   and `passive_mastery_noconsume`.
//! - The tree shows "Next Level" (StrSkill1 and desc lines at level + 1) below `maxlvl` and "Required Level"
//!   (skilldesc3) at base rank zero. Use red at maximum rank or below `reqlevel`, white otherwise.
//! - Charged skills show StrSkill117 "(item)" with their charge rank. Truncate fractions to one decimal.
//!
//! UNRESOLVED (the line is left out, never guessed): monster-table line functions (13, 34, 39, 45), unknown
//! line functions, `rand`, a kick skill's physical damage, `sctk`, an unbalanced formula in the installed data
//! (Inferno Sentry, Summon Defiler), or an unknown rank, stat, or mastery input.

pub(crate) mod calc;
mod classic;
mod damage;

pub use damage::DescDamageSpec;

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use calc::Expr;
use super::skill_hover_damage::{FIRE_WALL, FIRE_WALL_DPS, HardSynergy, fire_wall_synergy};
use d2r_game::skills::Tsv;
use d2r_ui::advanced_stats_panel::strings_en;
use d2r_ui::assets::Files;
pub(super) use d2r_ui::item_tooltip::{code_tint, Tint};
use d2_gs::skill_packets::{Effective, HardRank, LocalSkills};

pub const SKILLS: &str = "data/global/excel/skills.txt";
pub const SKILLDESC: &str = "data/global/excel/skilldesc.txt";
pub const MISSILES: &str = "data/global/excel/missiles.txt";
pub const SKILL_STRINGS: &str = "data/local/lng/strings/skills.json";
pub const UI_STRINGS: &str = "data/local/lng/strings/ui.json";
pub const MODIFIER_STRINGS: &str = "data/local/lng/strings/item-modifiers.json";

/// A confirmed rank pair of one skill. `hard`: spent points (None = not published exactly); `effective`: total
/// with bonuses (None = not known exactly).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DescRank {
    pub hard: Option<u8>,
    pub effective: Option<u16>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillDescStats {
    pub joined: bool,
    pub stat_ids: Arc<HashMap<String, u16>>,
    pub base: BTreeMap<u16, i32>,
    pub accr: BTreeMap<u16, i32>,
    pub hidden: BTreeSet<u16>,
}

impl SkillDescStats {
    pub fn from_pairs(joined: bool, pairs: &[(&str, i32, i32)]) -> Self {
        let mut stat_ids = HashMap::with_capacity(pairs.len());
        let mut base = BTreeMap::new();
        let mut accr = BTreeMap::new();
        for &(name, b, a) in pairs {
            let key = name.to_ascii_lowercase();
            let next_id = stat_ids.len() as u16;
            let id = *stat_ids.entry(key).or_insert(next_id);
            base.insert(id, b);
            accr.insert(id, a);
        }
        Self { joined, stat_ids: Arc::new(stat_ids), base, accr, hidden: BTreeSet::new() }
    }
}

/// The confirmed character inputs of the tooltip formulas (a complete skill list: an absent skill is rank 0).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillDescInputs {
    pub ranks: BTreeMap<u16, DescRank>,
    /// passive fire / lightning / cold / poison mastery percent (`passive_*_mastery`); None = unknown.
    pub mastery: [Option<i32>; 4],
    /// The character level (stat 12); None = unknown.
    pub level: Option<u32>,
    pub stats: SkillDescStats,
}

impl SkillDescInputs {
    /// The inputs from the confirmed skill list (None before the list arrives). `mastery`: fire, lightning, cold,
    /// poison percent; `level`: stat 12.
    pub fn confirmed(skills: &LocalSkills, mastery: [Option<i32>; 4], level: Option<u32>) -> Option<Self> {
        if !skills.list_received() {
            return None;
        }
        let ranks = skills.skills().map(|(id, state)| {
            let hard = match state.hard {
                HardRank::Known(rank) => Some(rank),
                _ => None,
            };
            let effective = match state.effective() {
                Effective::Exact(rank) => Some(rank),
                _ => None,
            };
            (id, DescRank { hard, effective })
        }).collect();
        Some(Self { ranks, mastery, level, stats: SkillDescStats::default() })
    }

    pub fn with_stats(mut self, stats: SkillDescStats) -> Self {
        self.stats = stats;
        self
    }

    pub(super) fn hard_rank(&self, id: u16) -> Option<u8> {
        self.ranks.get(&id).map_or(Some(0), |r| r.hard)
    }

    pub(super) fn hard(&self, id: u16) -> Result<i64, Unresolved> {
        self.hard_rank(id).map(i64::from).ok_or(Unresolved::Rank(id))
    }

    pub(super) fn effective(&self, id: u16) -> Result<i64, Unresolved> {
        self.ranks.get(&id).map_or(Ok(0), |r| r.effective.map(i64::from).ok_or(Unresolved::Rank(id)))
    }

    pub(super) fn stat(&self, name: &str, part: &str) -> Result<i64, Unresolved> {
        let key = name.to_ascii_lowercase();
        let Some(&id) = self.stats.stat_ids.get(&key) else {
            return if !self.stats.joined && self.stats.stat_ids.is_empty() {
                Err(Unresolved::Stat(name.to_owned()))
            } else {
                Err(Unresolved::Missing(format!("stat {name}")))
            };
        };
        let base = || -> Result<i64, Unresolved> {
            if let Some(v) = self.stats.base.get(&id).copied() {
                Ok(i64::from(v))
            } else if self.stats.joined && !self.stats.hidden.contains(&id) {
                Ok(0)
            } else {
                Err(Unresolved::Stat(name.to_owned()))
            }
        };
        let accr = || -> Result<i64, Unresolved> {
            if !self.stats.joined {
                return Err(Unresolved::Stat(name.to_owned()));
            }
            if let Some(v) = self.stats.accr.get(&id).copied() {
                Ok(i64::from(v))
            } else if self.stats.hidden.contains(&id) {
                Err(Unresolved::Stat(name.to_owned()))
            } else {
                Ok(0)
            }
        };
        if part.eq_ignore_ascii_case("base") {
            base()
        } else if part.eq_ignore_ascii_case("accr") {
            accr()
        } else if part.eq_ignore_ascii_case("mod") {
            Ok(accr()? - base()?)
        } else {
            Err(Unresolved::Code(format!("stat('{name}'.{part})")))
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Unresolved {
    Rank(u16),
    Mastery(usize),
    Level,
    Stat(String),
    Code(String),
    Missing(String),
    Depth,
}

#[derive(Debug, Default)]
pub(super) struct Elemental {
    pub(super) etype: String,
    pub(super) min: i64,
    pub(super) min_lev: [i64; 5],
    pub(super) max: i64,
    pub(super) max_lev: [i64; 5],
    pub(super) sym: Option<Expr>,
    pub(super) len: i64,
    pub(super) lev_len: [i64; 3],
    pub(super) len_sym: Option<Expr>,
    pub(super) hit_shift: i64,
}

#[derive(Debug, Default)]
pub(super) struct PetDamageDesc {
    pub(super) elem: String,
    pub(super) min: Option<Expr>,
    pub(super) max: Option<Expr>,
}

#[derive(Debug, Default)]
pub(super) struct SkillRow {
    pub(super) id: u16,
    pub(super) reqlevel: i64,
    pub(super) maxlvl: i64,
    pub(super) desc: Option<usize>,
    pub(super) params: [i64; 20],
    pub(super) mana: i64,
    pub(super) lvlmana: i64,
    pub(super) manashift: i64,
    pub(super) minmana: i64,
    pub(super) srcdam: i64,
    pub(super) tohit: i64,
    pub(super) levtohit: i64,
    pub(super) tohit_calc: Option<Expr>,
    pub(super) elem: Elemental,
    pub(super) kick: bool,
    pub(super) phys_min: i64,
    pub(super) phys_min_lev: [i64; 5],
    pub(super) phys_max: i64,
    pub(super) phys_max_lev: [i64; 5],
    pub(super) phys_sym: Option<Expr>,
    /// calc1..calc10
    pub(super) calcs: [Option<Expr>; 10],
    pub(super) aura_len: Option<Expr>,
    pub(super) aura_range: Option<Expr>,
    pub(super) aura_stats: [Option<Expr>; 6],
    /// passivestat1..14 name and passivecalc1..14
    pub(super) passives: Vec<(String, Option<Expr>)>,
    pub(super) petmax: Option<Expr>,
    pub(super) skpoints: Option<Expr>,
}

#[derive(Debug, Default)]
pub(super) struct MissileRow {
    pub(super) params: [i64; 5],
    pub(super) range: Option<Expr>,
    pub(super) lev_range: i64,
    pub(super) radius: Option<Expr>,
    pub(super) sub_missile1: Option<usize>,
    pub(super) elem: Elemental,
    pub(super) phys_min: i64,
    pub(super) phys_min_lev: [i64; 5],
    pub(super) phys_max: i64,
    pub(super) phys_max_lev: [i64; 5],
}

#[derive(Debug, Default)]
pub(super) struct DescLine {
    pub(super) func: u8,
    /// Function 76 may display a decimal literal at its authored precision.
    pub(super) decimal_a: Option<Box<str>>,
    pub(super) texta: String,
    pub(super) textb: String,
    pub(super) calca: Option<Expr>,
    pub(super) calcb: Option<Expr>,
}

#[derive(Debug, Default)]
pub(super) struct DescRow {
    pub(super) title: String,
    pub(super) long: String,
    pub(super) str_mana: String,
    pub(super) descdam: u8,
    pub(super) ddam_calc: [Option<Expr>; 2],
    pub(super) p_dm: [PetDamageDesc; 3],
    pub(super) missiles: [Option<usize>; 3],
    pub(super) desc: Vec<DescLine>,
    pub(super) dsc2: Vec<DescLine>,
    pub(super) dsc3: Vec<DescLine>,
}

/// The installed skill description tables and strings.
#[derive(Debug, Default)]
pub struct SkillDescTable {
    fire_wall_synergy: Option<[HardSynergy; 2]>,
    skills: Vec<SkillRow>,
    by_id: HashMap<u16, usize>,
    by_name: HashMap<String, usize>,
    descs: Vec<DescRow>,
    missiles: Vec<MissileRow>,
    missile_by_name: HashMap<String, usize>,
    strings: HashMap<String, String>,
}

/// One tooltip row: text and its colour.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TipLine {
    pub text: String,
    pub tint: Tint,
}

/// What the tooltip describes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TipKind {
    /// A Skill Tree node.
    Tree,
    /// The character's own skill on the bar or in the picker.
    Bar,
    /// A picker tile of an item-owned skill: charges or a book / scroll quantity.
    Item { rank: Option<u8>, quantity: Option<u8> },
}

fn num(text: &str) -> i64 {
    text.trim().parse::<i64>().unwrap_or(0)
}

fn nums<const N: usize>(t: &Tsv, row: &[String], cols: [&str; N]) -> [i64; N] {
    cols.map(|c| num(t.get(row, c)))
}

fn decimal_literal(cell: &str) -> Option<&str> {
    let magnitude = cell.strip_prefix('-').unwrap_or(cell);
    let (whole, fraction) = magnitude.split_once('.')?;
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    (digits(whole) && digits(fraction)).then_some(cell)
}

fn expr(t: &Tsv, row: &[String], col: &str) -> Option<Expr> {
    calc::parse(t.get(row, col))
}

impl Elemental {
    fn parse(t: &Tsv, row: &[String], min_lev: [&str; 5], max_lev: [&str; 5]) -> Self {
        let emax = t.get(row, "EMax");
        let emax = if emax.is_empty() { t.get(row, "Emax") } else { emax };
        Self {
            etype: t.get(row, "EType").to_ascii_lowercase(),
            min: num(t.get(row, "EMin")),
            min_lev: nums(t, row, min_lev),
            max: num(emax),
            max_lev: nums(t, row, max_lev),
            sym: expr(t, row, "EDmgSymPerCalc"),
            len: num(t.get(row, "ELen")),
            lev_len: nums(t, row, ["ELevLen1", "ELevLen2", "ELevLen3"]),
            len_sym: expr(t, row, "ELenSymPerCalc"),
            hit_shift: num(t.get(row, "HitShift")),
        }
    }
}

impl SkillDescTable {
    pub(crate) fn load(files: &dyn Files) -> Result<Self, String> {
        let text = |rel: &str| files.read(rel).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{rel}: {e}"));
        let mut strings = strings_en(&text(SKILL_STRINGS)?).map_err(|e| format!("{SKILL_STRINGS}: {e}"))?;
        strings.extend(strings_en(&text(UI_STRINGS)?).map_err(|e| format!("{UI_STRINGS}: {e}"))?);
        // Some skilldesc lines name item modifier strings (Cold Mastery `Moditemenrescoldsk`, Thorns `ModStr1v`).
        for (key, value) in strings_en(&text(MODIFIER_STRINGS)?).map_err(|e| format!("{MODIFIER_STRINGS}: {e}"))? {
            strings.entry(key).or_insert(value);
        }
        super::tables::overlay_namespaced_strings(&mut strings, files);
        Ok(Self::parse(
            &Tsv::parse(text(SKILLS)?.as_bytes()),
            &Tsv::parse(text(SKILLDESC)?.as_bytes()),
            &Tsv::parse(text(MISSILES)?.as_bytes()),
            strings,
        ))
    }

    pub(crate) fn parse(skills: &Tsv, desc: &Tsv, missiles: &Tsv, strings: HashMap<String, String>) -> Self {
        let mut t = Self { strings, ..Self::default() };
        let mut sub_missile1_names = Vec::with_capacity(missiles.rows.len());
        for row in &missiles.rows {
            let name = missiles.get(row, "Missile");
            if name.is_empty() {
                continue;
            }
            t.missile_by_name.insert(name.to_ascii_lowercase(), t.missiles.len());
            sub_missile1_names.push(missiles.get(row, "SubMissile1").trim().to_ascii_lowercase());
            t.missiles.push(MissileRow {
                params: nums(missiles, row, ["Param1", "Param2", "Param3", "Param4", "Param5"]),
                range: expr(missiles, row, "Range"),
                lev_range: num(missiles.get(row, "LevRange")),
                radius: expr(missiles, row, "Radius"),
                sub_missile1: None,
                elem: Elemental::parse(
                    missiles, row,
                    ["MinELev1", "MinELev2", "MinELev3", "MinELev4", "MinELev5"],
                    ["MaxELev1", "MaxELev2", "MaxELev3", "MaxELev4", "MaxELev5"],
                ),
                phys_min: num(missiles.get(row, "MinDamage")),
                phys_min_lev: nums(missiles, row, ["MinLevDam1", "MinLevDam2", "MinLevDam3", "MinLevDam4", "MinLevDam5"]),
                phys_max: num(missiles.get(row, "MaxDamage")),
                phys_max_lev: nums(missiles, row, ["MaxLevDam1", "MaxLevDam2", "MaxLevDam3", "MaxLevDam4", "MaxLevDam5"]),
            });
        }
        for (row, sub_name) in t.missiles.iter_mut().zip(sub_missile1_names) {
            if !sub_name.is_empty() {
                row.sub_missile1 = t.missile_by_name.get(&sub_name).copied();
            }
        }
        let mut desc_by_name = HashMap::new();
        for row in &desc.rows {
            let key = desc.get(row, "skilldesc");
            if key.is_empty() {
                continue;
            }
            let lines = |prefix: &str, line: &str, count: usize| -> Vec<DescLine> {
                (1..=count).filter_map(|k| {
                    let func = desc.get(row, &format!("{line}{k}")).parse::<u8>().ok().filter(|&f| f != 0)?;
                    let calca = desc.get(row, &format!("{prefix}calca{k}"));
                    Some(DescLine {
                        func,
                        decimal_a: if func == 76 { decimal_literal(calca).map(Into::into) } else { None },
                        texta: desc.get(row, &format!("{prefix}texta{k}")).to_owned(),
                        textb: desc.get(row, &format!("{prefix}textb{k}")).to_owned(),
                        calca: calc::parse(calca),
                        calcb: expr(desc, row, &format!("{prefix}calcb{k}")),
                    })
                }).collect()
            };
            let missile = |k: usize| {
                let name = desc.get(row, &format!("descmissile{k}")).to_ascii_lowercase();
                t.missile_by_name.get(&name).copied()
            };
            let p_dm = std::array::from_fn(|i| {
                let k = i + 1;
                PetDamageDesc {
                    elem: desc.get(row, &format!("p{k}dmelem")).to_ascii_lowercase(),
                    min: expr(desc, row, &format!("p{k}dmmin")),
                    max: expr(desc, row, &format!("p{k}dmmax")),
                }
            });
            desc_by_name.insert(key.to_owned(), t.descs.len());
            t.descs.push(DescRow {
                title: desc.get(row, "str name").to_owned(),
                long: desc.get(row, "str long").to_owned(),
                str_mana: desc.get(row, "str mana").to_owned(),
                descdam: desc.get(row, "descdam").trim().parse::<u8>().unwrap_or(0),
                ddam_calc: [expr(desc, row, "ddam calc1"), expr(desc, row, "ddam calc2")],
                p_dm,
                missiles: [missile(1), missile(2), missile(3)],
                desc: lines("desc", "descline", 6),
                dsc2: lines("dsc2", "dsc2line", 5),
                dsc3: lines("dsc3", "dsc3line", 7),
            });
        }
        for row in &skills.rows {
            let id_cell = skills.get(row, "*Id");
            let id_cell = if id_cell.is_empty() { skills.get(row, "Id") } else { id_cell };
            let Ok(id) = id_cell.parse::<u16>() else { continue };
            let name = skills.get(row, "skill");
            if id == FIRE_WALL {
                t.fire_wall_synergy = fire_wall_synergy(skills, row);
            }
            let params = std::array::from_fn(|i| num(skills.get(row, &format!("Param{}", i + 1))));
            let calcs = std::array::from_fn(|i| expr(skills, row, &format!("calc{}", i + 1)));
            let aura_stats = std::array::from_fn(|i| expr(skills, row, &format!("aurastatcalc{}", i + 1)));
            let passives = (1..=14)
                .map(|i| (skills.get(row, &format!("passivestat{i}")).to_ascii_lowercase(), expr(skills, row, &format!("passivecalc{i}"))))
                .collect();
            let skill = SkillRow {
                id,
                reqlevel: num(skills.get(row, "reqlevel")),
                maxlvl: num(skills.get(row, "maxlvl")),
                desc: desc_by_name.get(skills.get(row, "skilldesc")).copied(),
                params,
                mana: num(skills.get(row, "mana")),
                lvlmana: num(skills.get(row, "lvlmana")),
                manashift: num(skills.get(row, "manashift")),
                minmana: num(skills.get(row, "minmana")),
                srcdam: num(skills.get(row, "SrcDam")),
                tohit: num(skills.get(row, "ToHit")),
                levtohit: num(skills.get(row, "LevToHit")),
                tohit_calc: expr(skills, row, "ToHitCalc"),
                elem: Elemental::parse(
                    skills, row,
                    ["EMinLev1", "EMinLev2", "EMinLev3", "EMinLev4", "EMinLev5"],
                    ["EMaxLev1", "EMaxLev2", "EMaxLev3", "EMaxLev4", "EMaxLev5"],
                ),
                kick: skills.get(row, "Kick") == "1",
                phys_min: num(skills.get(row, "MinDam")),
                phys_min_lev: nums(skills, row, ["MinLevDam1", "MinLevDam2", "MinLevDam3", "MinLevDam4", "MinLevDam5"]),
                phys_max: num(skills.get(row, "MaxDam")),
                phys_max_lev: nums(skills, row, ["MaxLevDam1", "MaxLevDam2", "MaxLevDam3", "MaxLevDam4", "MaxLevDam5"]),
                phys_sym: expr(skills, row, "DmgSymPerCalc"),
                calcs,
                aura_len: expr(skills, row, "auralencalc"),
                aura_range: expr(skills, row, "aurarangecalc"),
                aura_stats,
                passives,
                petmax: expr(skills, row, "petmax"),
                skpoints: expr(skills, row, "skpoints"),
            };
            if !name.is_empty() {
                t.by_name.insert(name.to_ascii_lowercase(), t.skills.len());
            }
            t.by_id.insert(id, t.skills.len());
            t.skills.push(skill);
        }
        t
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.skills.is_empty()
    }

    pub(super) fn text(&self, key: &str) -> Option<&str> {
        self.strings.get(key.trim_start_matches('@')).map(String::as_str)
    }

    pub(super) fn skill_row(&self, skill: usize) -> &SkillRow {
        &self.skills[skill]
    }

    pub(super) fn desc_row(&self, skill: usize) -> Option<&DescRow> {
        self.skills[skill].desc.map(|d| &self.descs[d])
    }

    pub(super) fn missile_row(&self, missile: usize) -> &MissileRow {
        &self.missiles[missile]
    }

    #[cfg(test)]
    pub(super) fn skill_index_by_id(&self, id: u16) -> Option<usize> {
        self.by_id.get(&id).copied()
    }

    #[cfg(test)]
    pub(super) fn missile_index_by_name(&self, name: &str) -> Option<usize> {
        self.missile_by_name.get(&name.to_ascii_lowercase()).copied()
    }

    pub fn desc_damage(&self, inputs: &SkillDescInputs, id: u16, level: i64) -> Option<DescDamageSpec> {
        let skill = *self.by_id.get(&id)?;
        let eval = Eval { t: self, inputs, depth: 0 };
        damage::desc_damage_eval(&eval, skill, level).ok().flatten()
    }

    /// The installed maximum base rank (`maxlvl`) of a skill.
    pub(crate) fn max_level(&self, id: u16) -> Option<i64> {
        self.by_id.get(&id).map(|&i| self.skills[i].maxlvl)
    }

    /// Evaluate the installed requirement passive with the same signed formula as the skill tooltip.
    pub(crate) fn mastery_requirement(&self, id: u16, rank: u16) -> Option<i64> {
        let skill = *self.by_id.get(&id)?;
        let inputs = SkillDescInputs::default();
        Eval { t: self, inputs: &inputs, depth: 0 }.code("mair", skill, i64::from(rank)).ok()
    }

    /// Evaluates one formula cell text on a skill at a level (tests and diagnostics).
    #[cfg(test)]
    pub(crate) fn eval_text(&self, inputs: &SkillDescInputs, id: u16, level: i64, text: &str) -> Result<i64, Unresolved> {
        let e = calc::parse(text).ok_or_else(|| Unresolved::Code(text.to_owned()))?;
        let skill = *self.by_id.get(&id).ok_or(Unresolved::Missing(format!("skill {id}")))?;
        Eval { t: self, inputs, depth: 0 }.expr(&e, skill, level)
    }

    /// The tooltip rows of a skill, top to bottom, or None for a skill without an installed name.
    pub(crate) fn lines(&self, inputs: &SkillDescInputs, id: u16, kind: TipKind) -> Option<Vec<TipLine>> {
        let &skill = self.by_id.get(&id)?;
        let row = &self.skills[skill];
        let desc = &self.descs[row.desc?];
        let title = self.text(&desc.title).filter(|s| !s.trim().is_empty())?;
        let eval = Eval { t: self, inputs, depth: 0 };
        let mut out = Vec::new();
        let push = |out: &mut Vec<TipLine>, text: String, tint: Tint| {
            for part in text.split('\n') {
                out.push(TipLine { text: part.to_owned(), tint });
            }
        };
        let blank = |out: &mut Vec<TipLine>| out.push(TipLine { text: String::new(), tint: Tint::Default });
        let long = self.text(&desc.long).filter(|s| !s.trim().is_empty());
        match kind {
            TipKind::Tree => {
                let base = inputs.hard(id).ok();
                let effective = inputs.effective(id).ok();
                let maxed = base.is_some_and(|b| row.maxlvl > 0 && b >= row.maxlvl);
                let low_level = inputs.level.is_some_and(|l| i64::from(l) < row.reqlevel);
                let body = if maxed || low_level { Tint::Red } else { Tint::Default };
                push(&mut out, title.to_owned(), Tint::Set);
                if let Some(long) = long {
                    push(&mut out, long.to_owned(), body);
                }
                if maxed {
                    if let Some(s) = self.text("StrSkill116") {
                        push(&mut out, s.to_owned(), body);
                    }
                } else if base == Some(0)
                    && let Some(s) = self.text("skilldesc3")
                {
                    push(&mut out, fill(s, &[Arg::Num(row.reqlevel as f64)]), body);
                }
                let level = effective.unwrap_or(0);
                let dsc2 = self.block(&eval, skill, level, &desc.dsc2, true, kind, body);
                if !dsc2.is_empty() {
                    blank(&mut out);
                    out.extend(dsc2);
                }
                if level > 0 {
                    blank(&mut out);
                    match (base, effective) {
                        (Some(b), Some(e)) if b != e => {
                            if let Some(s) = self.text("TooltipSkillLevelBonus") {
                                push(&mut out, fill(s, &[Arg::Num(e as f64), Arg::Num(b as f64)]), body);
                            }
                        }
                        (_, Some(e)) => {
                            if let Some(s) = self.text("StrSkill2") {
                                push(&mut out, fill(s, &[Arg::Num(e as f64)]), body);
                            }
                        }
                        _ => {}
                    }
                    out.extend(self.block(&eval, skill, level, &desc.desc, true, kind, body));
                }
                if !maxed && let Some(e) = effective {
                    let next = self.block(&eval, skill, e + 1, &desc.desc, true, kind, body);
                    if !next.is_empty() {
                        blank(&mut out);
                        if let Some(s) = self.text("StrSkill1") {
                            push(&mut out, s.to_owned(), body);
                        }
                        out.extend(next);
                    }
                }
                let dsc3 = self.block(&eval, skill, level.max(1), &desc.dsc3, false, kind, body);
                if !dsc3.is_empty() {
                    blank(&mut out);
                    out.extend(dsc3);
                }
            }
            TipKind::Bar | TipKind::Item { .. } => {
                push(&mut out, title.to_owned(), Tint::Default);
                if let Some(long) = long {
                    blank(&mut out);
                    push(&mut out, long.to_owned(), Tint::Default);
                }
                let quantity_skill = desc.desc.iter().any(|l| matches!(l.func, 53..=56));
                let (level, level_line) = match kind {
                    TipKind::Item { rank: Some(rank), .. } if !quantity_skill => (
                        i64::from(rank),
                        self.text("StrSkill117").map(|s| fill(s, &[Arg::Num(f64::from(rank))])),
                    ),
                    TipKind::Item { .. } => (1, None),
                    _ => {
                        let level = inputs.effective(id).unwrap_or(0);
                        let line = (level > 0 && !quantity_skill)
                            .then(|| self.text("StrSkill2").map(|s| fill(s, &[Arg::Num(level as f64)])))
                            .flatten();
                        (level, line)
                    }
                };
                let mut body = Vec::new();
                if let Some(line) = level_line {
                    push(&mut body, line, Tint::Default);
                }
                body.extend(self.block(&eval, skill, level, &desc.dsc2, true, kind, Tint::Default));
                for line in desc.desc.iter().rev() {
                    // A missing bar rank evaluates mps to zero. A formatted zero would imply free use.
                    if kind == TipKind::Bar && level == 0 && line.func == 74
                        && line.texta == "StrSkillManaCostPerSecond"
                    {
                        continue;
                    }
                    if id == FIRE_WALL && matches!(kind, TipKind::Item { rank: None, .. })
                        && line.texta == FIRE_WALL_DPS
                    {
                        continue;
                    }
                    if id == 59 && kind == TipKind::Bar && line.func == 75
                        && line.texta == "StrSkill6" && inputs.effective(id).is_err()
                    {
                        // Blizzard's owned damage range needs a confirmed effective rank.
                        continue;
                    }
                    if let Some(l) = self.line(&eval, skill, level, line, kind, Tint::Default) {
                        push_line(&mut body, l, line.func == 18);
                    }
                }
                if !body.is_empty() {
                    blank(&mut out);
                    out.extend(body);
                }
            }
        }
        Some(out)
    }

    fn block(&self, eval: &Eval<'_>, skill: usize, level: i64, lines: &[DescLine], reverse: bool, kind: TipKind, tint: Tint) -> Vec<TipLine> {
        let mut out = Vec::new();
        let mut emit = |l: &DescLine| {
            if let Some(tip) = self.line(eval, skill, level, l, kind, tint) {
                push_line(&mut out, tip, l.func == 18);
            }
        };
        if reverse {
            for l in lines.iter().rev() {
                emit(l);
            }
        } else {
            for l in lines {
                emit(l);
            }
        }
        out
    }

    /// One skilldesc line, or None when suppressed by a zero threshold or UNRESOLVED.
    fn line(&self, eval: &Eval<'_>, skill: usize, level: i64, line: &DescLine, kind: TipKind, tint: Tint) -> Option<TipLine> {
        match self.line_outcome_for(eval, skill, level, line, kind, tint) {
            LineOutcome::Shown(tip) => Some(tip),
            LineOutcome::Hidden | LineOutcome::Unresolved => None,
        }
    }

    #[cfg(test)]
    fn line_outcome(&self, eval: &Eval<'_>, skill: usize, level: i64, line: &DescLine, tint: Tint) -> LineOutcome {
        self.line_outcome_for(eval, skill, level, line, TipKind::Tree, tint)
    }

    fn line_outcome_for(&self, eval: &Eval<'_>, skill: usize, level: i64, line: &DescLine, kind: TipKind, tint: Tint) -> LineOutcome {
        // An empty cell is 0; a formula that does not evaluate is None.
        let value = |e: &Option<Expr>| -> Option<i64> { e.as_ref().map_or(Some(0), |e| eval.expr(e, skill, level).ok()) };
        let required = |e: &Option<Expr>| -> Option<i64> { eval.expr(e.as_ref()?, skill, level).ok() };
        let text = |key: &str| self.text(key).filter(|s| !s.is_empty());
        let resolved = (|| -> Option<LineOutcome> {
            let (text, tint) = match line.func {
                18 => match self.text(&line.texta) {
                    Some("") => return Some(LineOutcome::Hidden),
                    Some(s) => (s.to_owned(), tint),
                    None => return if line.texta.is_empty() { Some(LineOutcome::Hidden) } else { None },
                },
                40 => {
                    let colour = value(&line.calca).unwrap_or(0);
                    let tint = u32::try_from(colour).ok().and_then(|c| char::from_digit(c, 10)).and_then(code_tint).unwrap_or(Tint::Default);
                    (fill(text(&line.texta)?, &[Arg::Text(text(&line.textb).unwrap_or(""))]), tint)
                }
                74 => {
                    let tmpl = text(&line.texta)?;
                    let a = required(&line.calca)?;
                    // Threshold-gated lines without a format specifier (e.g. Bind Demon affixes, Skeleton Mastery Magi)
                    // are hidden while their condition evaluates to zero.
                    if a == 0 && !tmpl.contains('%') {
                        return Some(LineOutcome::Hidden);
                    }
                    (fill(tmpl, &[Arg::Num(a as f64)]), tint)
                }
                75 if self.skills[skill].id == FIRE_WALL && line.texta == FIRE_WALL_DPS && line.calcb.is_none() => return None,
                // An empty calcb is 0 (Engorge / Levitate: one `%d` in the template; HYPOTHESIS, an absent formula = 0).
                75 => (fill(text(&line.texta)?, &[Arg::Num(required(&line.calca)? as f64), Arg::Num(value(&line.calcb)? as f64)]), tint),
                76 => {
                    let amount = match line.decimal_a.as_deref() {
                        Some(literal) => Arg::Decimal(literal),
                        None => Arg::Num(required(&line.calca)? as f64),
                    };
                    (fill(text(&line.texta)?, &[Arg::Text(text(&line.textb)?), amount]), tint)
                }
                77 => (
                    fill(text(&line.texta)?, &[
                        Arg::Text(text(&line.textb)?),
                        Arg::Num(required(&line.calca)? as f64),
                        Arg::Num(required(&line.calcb)? as f64),
                    ]),
                    tint,
                ),
                78 => (text(&line.textb)?.to_owned(), tint),
                79 => {
                    let a = required(&line.calca)?;
                    let b = if line.calcb.is_some() { required(&line.calcb)? } else { 1 };
                    (fill(text(&line.texta)?, &[Arg::Text(text(&line.textb)?), Arg::Num(ratio(a, b))]), tint)
                }
                1..=73 => return Some(classic::line_outcome(eval, skill, level, line, kind, tint)),
                _ => return None,
            };
            Some(LineOutcome::Shown(TipLine { text, tint }))
        })();
        resolved.unwrap_or(LineOutcome::Unresolved)
    }

    #[cfg(test)]
    pub(super) fn diagnose_line(&self, eval: &Eval<'_>, skill: usize, level: i64, line: &DescLine, kind: TipKind, tint: Tint) -> Option<String> {
        let outcome = self.line_outcome_for(eval, skill, level, line, kind, tint);
        if outcome != LineOutcome::Unresolved {
            return None;
        }
        if matches!(line.func, 1..=73) && !matches!(line.func, 18 | 40) {
            return classic::diagnose_line(eval, skill, level, line, kind, tint);
        }
        let check_expr = |label: &str, expr: &Option<Expr>| -> Option<String> {
            let Some(e) = expr else { return Some(format!("missing {label}")) };
            eval.expr(e, skill, level).err().map(|err| format!("{label}: {err:?}"))
        };
        let check_text = |label: &str, key: &str| -> Option<String> {
            match self.text(key) {
                None => Some(format!("missing {label} string {key:?}")),
                Some("") => Some(format!("empty {label} string {key:?}")),
                Some(_) => None,
            }
        };
        match line.func {
            18 => check_text("texta", &line.texta),
            40 => check_text("texta", &line.texta),
            74 => check_text("texta", &line.texta).or_else(|| check_expr("calca", &line.calca)),
            75 => check_text("texta", &line.texta)
                .or_else(|| check_expr("calca", &line.calca))
                .or_else(|| line.calcb.as_ref().and_then(|e| eval.expr(e, skill, level).err().map(|err| format!("calcb: {err:?}")))),
            76 => check_text("texta", &line.texta)
                .or_else(|| check_text("textb", &line.textb))
                .or_else(|| if line.decimal_a.is_some() { None } else { check_expr("calca", &line.calca) }),
            77 => check_text("texta", &line.texta)
                .or_else(|| check_text("textb", &line.textb))
                .or_else(|| check_expr("calca", &line.calca))
                .or_else(|| check_expr("calcb", &line.calcb)),
            78 => check_text("textb", &line.textb),
            79 => check_text("texta", &line.texta)
                .or_else(|| check_text("textb", &line.textb))
                .or_else(|| check_expr("calca", &line.calca))
                .or_else(|| line.calcb.as_ref().and_then(|e| eval.expr(e, skill, level).err().map(|err| format!("calcb: {err:?}")))),
            other => Some(format!("unsupported func {other}")),
        }
        .or_else(|| Some(format!("unresolved func {}", line.func)))
    }
}

fn advance_tint(line: &str, mut active: Tint) -> Tint {
    let mut rest = line;
    while let Some(idx) = rest.find("ÿc") {
        let after = &rest[idx + "ÿc".len()..];
        let mut chars = after.chars();
        if let Some(code) = chars.next() {
            if let Some(t) = code_tint(code) {
                active = t;
            }
            rest = chars.as_str();
        } else {
            break;
        }
    }
    active
}

fn push_line(out: &mut Vec<TipLine>, tip: TipLine, reverse_multiline: bool) {
    if !tip.text.contains('\n') {
        out.push(tip);
        return;
    }
    let mut active = tip.tint;
    let mut lines = Vec::new();
    for part in tip.text.split('\n') {
        let cleaned = part.trim_end_matches('\r');
        lines.push(TipLine { text: cleaned.to_owned(), tint: active });
        active = advance_tint(cleaned, active);
    }
    if reverse_multiline {
        lines.reverse();
    }
    out.extend(lines);
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) enum LineOutcome {
    Shown(TipLine),
    Hidden,
    Unresolved,
}

pub(super) fn ratio(a: i64, b: i64) -> f64 {
    if b == 0 { 0.0 } else { a as f64 / b as f64 }
}

pub(crate) enum Arg<'a> {
    Num(f64),
    Decimal(&'a str),
    Text(&'a str),
}

/// Number text: an integral value as an integer, else one decimal (truncated, HYPOTHESIS).
pub(super) fn number(v: f64, plus: bool) -> String {
    let tenths = (v * 10.0).trunc() as i64;
    let mut s = if tenths % 10 == 0 { format!("{}", tenths / 10) } else { format!("{:.1}", tenths as f64 / 10.0) };
    if plus && v >= 0.0 {
        s.insert(0, '+');
    }
    s
}

pub(super) struct Conversion {
    pub(super) len: usize,
    pub(super) position: Option<usize>,
    pub(super) plus: bool,
    pub(super) space: bool,
    pub(super) precision: Option<usize>,
    pub(super) spec: u8,
}

pub(super) fn parse_conversion(bytes: &[u8]) -> Option<Conversion> {
    if bytes.len() < 2 || bytes[0] != b'%' || bytes[1] == b'%' {
        return None;
    }
    let mut i = 1;
    let mut position = None;
    let mut j = i;
    while j < bytes.len() && bytes[j].is_ascii_digit() {
        j += 1;
    }
    if j > i && bytes.get(j) == Some(&b'$') {
        let pos = std::str::from_utf8(&bytes[i..j]).ok()?.parse::<usize>().ok()?;
        if pos == 0 {
            return None;
        }
        position = Some(pos);
        i = j + 1;
    }
    let mut plus = false;
    let mut space = false;
    while let Some(&b) = bytes.get(i) {
        match b {
            b'+' => plus = true,
            b' ' => space = true,
            b'-' | b'#' | b'0' => {}
            _ => break,
        }
        i += 1;
    }
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    let mut precision = None;
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        let p_start = i;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
        let prec = if i > p_start {
            std::str::from_utf8(&bytes[p_start..i]).ok()?.parse::<usize>().ok()?
        } else {
            0
        };
        precision = Some(prec);
    }
    let &spec = bytes.get(i)?;
    if !b"diusf".contains(&spec) {
        return None;
    }
    let len = i + 1;
    // Reject plain percent prose like "50% damage" or "+50% for 10 seconds" from matching a space flag.
    if space && bytes.get(len).is_some_and(u8::is_ascii_alphabetic) {
        return None;
    }
    Some(Conversion { len, position, plus, space, precision, spec })
}

pub(crate) fn fill(template: &str, args: &[Arg<'_>]) -> String {
    let mut out = String::with_capacity(template.len());
    let mut next_arg = 0usize;
    let bytes = template.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'%' {
            let next = bytes[i..].iter().position(|&b| b == b'%').map_or(bytes.len(), |off| i + off);
            out.push_str(&template[i..next]);
            i = next;
            continue;
        }
        if bytes.get(i + 1) == Some(&b'%') {
            out.push('%');
            i += 2;
            continue;
        }
        let Some(conv) = parse_conversion(&bytes[i..]) else {
            out.push('%');
            i += 1;
            continue;
        };
        let arg = match conv.position {
            Some(pos) => args.get(pos - 1),
            None => {
                let a = args.get(next_arg);
                next_arg += 1;
                a
            }
        };
        if let Some(arg) = arg {
            match arg {
                Arg::Num(v) => {
                    if conv.spec == b'f'
                        && let Some(prec) = conv.precision
                    {
                        let mut s = format!("{v:.prec$}");
                        if conv.plus && *v >= 0.0 {
                            s.insert(0, '+');
                        } else if conv.space && *v >= 0.0 {
                            s.insert(0, ' ');
                        }
                        out.push_str(&s);
                    } else {
                        let mut s = number(*v, conv.plus);
                        if !conv.plus && conv.space && *v >= 0.0 {
                            s.insert(0, ' ');
                        }
                        out.push_str(&s);
                    }
                }
                Arg::Decimal(s) => {
                    if conv.plus && !s.starts_with('-') {
                        out.push('+');
                    } else if conv.space && !s.starts_with('-') {
                        out.push(' ');
                    }
                    out.push_str(s);
                }
                Arg::Text(t) => out.push_str(t),
            }
        }
        i += conv.len;
    }
    out
}

pub(super) fn shl_clamped(v: i64, shift: i64) -> i64 {
    if shift <= 0 {
        return v;
    }
    v.saturating_mul(1_i64 << shift.min(62) as u32)
}

pub(super) fn apply_ratio(v: i64, m: i64, d: i64) -> i64 {
    if d == 0 { 0 } else { v * m / d }
}

/// Accumulate per-level damage increments across five bands, starting at level 2.
pub(super) fn bonus_by_level(level: i64, lev: &[i64; 5]) -> i64 {
    if level <= 1 {
        return 0;
    }
    match level {
        ..=8 => lev[0] * (level - 1),
        ..=16 => 7 * lev[0] + lev[1] * (level - 8),
        ..=22 => 7 * lev[0] + 8 * lev[1] + lev[2] * (level - 16),
        ..=28 => 7 * lev[0] + 8 * lev[1] + 6 * lev[2] + lev[3] * (level - 22),
        _ => 7 * lev[0] + 8 * lev[1] + 6 * (lev[2] + lev[3]) + lev[4] * (level - 28),
    }
}

pub(super) fn length_by_level(level: i64, base: i64, lev: &[i64; 3]) -> i64 {
    base + match level {
        ..=8 => lev[0] * (level - 1),
        ..=16 => 7 * lev[0] + lev[1] * (level - 8),
        _ => 7 * lev[0] + 8 * lev[1] + lev[2] * (level - 16),
    }
}

/// Diminishing returns use integer percentages and clamp between `low` and `high`.
pub(super) fn diminishing(level: i64, low: i64, high: i64) -> i64 {
    if level <= 0 {
        return low;
    }
    let v = low + (high - low) * (110 * level / (level + 6)) / 100;
    v.clamp(low.min(high), low.max(high))
}

pub(super) fn mastery_index(etype: &str) -> Option<usize> {
    match etype {
        "fire" => Some(0),
        "ltng" => Some(1),
        "cold" | "frze" => Some(2),
        "pois" => Some(3),
        _ => None,
    }
}

pub(super) struct Eval<'a> {
    pub(super) t: &'a SkillDescTable,
    pub(super) inputs: &'a SkillDescInputs,
    pub(super) depth: u8,
}

#[derive(Clone, Copy)]
pub(super) enum Target {
    Skill(usize),
    Missile(usize),
}

impl Eval<'_> {
    pub(super) fn deeper(&self) -> Result<Eval<'_>, Unresolved> {
        if self.depth > 12 {
            return Err(Unresolved::Depth);
        }
        Ok(Eval { t: self.t, inputs: self.inputs, depth: self.depth + 1 })
    }

    pub(super) fn expr(&self, e: &Expr, skill: usize, level: i64) -> Result<i64, Unresolved> {
        self.eval(e, Target::Skill(skill), skill, level)
    }

    pub(super) fn eval_opt(&self, e: &Option<Expr>, skill: usize, level: i64) -> Result<Option<i64>, Unresolved> {
        match e {
            Some(e) => self.expr(e, skill, level).map(Some),
            None => Ok(None),
        }
    }

    /// `owner`: the skill whose unit the references read (the missile formulas' owner skill).
    pub(super) fn eval(&self, e: &Expr, target: Target, owner: usize, level: i64) -> Result<i64, Unresolved> {
        let again = |e: &Expr| self.eval(e, target, owner, level);
        Ok(match e {
            Expr::Num(n) => *n,
            Expr::Neg(e) => -again(e)?,
            Expr::Bin(op, a, b) => op.apply(again(a)?, again(b)?),
            Expr::Cond(c, a, b) => if again(c)? != 0 { again(a)? } else { again(b)? },
            Expr::Call(name, args) => {
                let v: Vec<i64> = args.iter().map(&again).collect::<Result<_, _>>()?;
                match (name.as_str(), v.as_slice()) {
                    ("min", [a, b]) => *a.min(b),
                    ("max", [a, b]) => *a.max(b),
                    _ => return Err(Unresolved::Code(name.clone())),
                }
            }
            Expr::Code(code) => match target {
                Target::Skill(s) => self.deeper()?.code(code, s, level)?,
                Target::Missile(m) => self.deeper()?.missile_code(code, m, owner, level)?,
            },
            Expr::Skill(name, code) => {
                let &s = self.t.by_name.get(&name.to_ascii_lowercase()).ok_or_else(|| Unresolved::Missing(name.clone()))?;
                // `blvl` reads only the confirmed hard rank, so a synergy does not wait for the referenced
                // skill's effective rank, which the server reports only after a change (0x21).
                let lvl = if code.eq_ignore_ascii_case("blvl") { 0 } else { self.inputs.effective(self.t.skills[s].id)? };
                self.deeper()?.code(code, s, lvl)?
            }
            Expr::Missile(name, code) => {
                let &m = self.t.missile_by_name.get(&name.to_ascii_lowercase()).ok_or_else(|| Unresolved::Missing(name.clone()))?;
                self.deeper()?.missile_code(code, m, owner, level)?
            }
            Expr::SkillAt(name, level_code, code) => {
                let &s = self.t.by_name.get(&name.to_ascii_lowercase()).ok_or_else(|| Unresolved::Missing(name.clone()))?;
                let lvl = self.deeper()?.code(level_code, owner, level)?;
                self.deeper()?.code(code, s, lvl)?
            }
            Expr::Stat(name, field) => self.inputs.stat(name, field)?,
        })
    }

    pub(super) fn formula(&self, e: &Option<Expr>, skill: usize, level: i64) -> Result<i64, Unresolved> {
        match e {
            Some(e) => self.expr(e, skill, level),
            None => Ok(0),
        }
    }

    pub(super) fn elemental(&self, skill: usize, level: i64, max: bool, mastery: bool) -> Result<i64, Unresolved> {
        let row = &self.t.skills[skill];
        let e = &row.elem;
        if level <= 0 {
            if row.id == FIRE_WALL && self.t.fire_wall_synergy.is_some() {
                return Err(Unresolved::Rank(FIRE_WALL));
            }
            return Ok(0);
        }
        let (base, lev) = if max { (e.max, &e.max_lev) } else { (e.min, &e.min_lev) };
        let mut n = shl_clamped(base + bonus_by_level(level, lev), e.hit_shift);
        if row.id == FIRE_WALL && e.sym.is_none()
            && let Some(terms) = self.t.fire_wall_synergy.as_ref()
        {
            let b = HardSynergy::total(terms, |id| self.inputs.hard_rank(id))
                .ok_or_else(|| Unresolved::Missing("Fire Wall hard ranks".into()))?;
            n += apply_ratio(n, b, 100);
        } else if let Some(sym) = &e.sym && (max || n > shl_clamped(1, e.hit_shift) || e.min_lev[0] != 0) {
            let b = self.expr(sym, skill, level)?;
            n += apply_ratio(n, b, 100);
        }
        if mastery && let Some(i) = mastery_index(&e.etype) {
            let m = self.inputs.mastery[i].ok_or(Unresolved::Mastery(i))?;
            n += apply_ratio(n, i64::from(m), 100);
        }
        Ok(n)
    }

    pub(super) fn elem_len(&self, skill: usize, level: i64) -> Result<i64, Unresolved> {
        let e = &self.t.skills[skill].elem;
        if level <= 0 {
            return Ok(0);
        }
        let mut n = length_by_level(level, e.len, &e.lev_len);
        if let Some(sym) = &e.len_sym {
            let b = self.expr(sym, skill, level)?;
            n += apply_ratio(n, b, 100);
        }
        Ok(n)
    }

    pub(super) fn physical(&self, skill: usize, level: i64, max: bool) -> Result<i64, Unresolved> {
        if level <= 0 {
            return Ok(0);
        }
        let row = &self.t.skills[skill];
        if row.kick {
            return Err(Unresolved::Code("kick damage".into()));
        }
        let (base, lev) = if max { (row.phys_max, &row.phys_max_lev) } else { (row.phys_min, &row.phys_min_lev) };
        let mut n = base + bonus_by_level(level, lev);
        if let Some(sym) = &row.phys_sym {
            let b = self.expr(sym, skill, level)?;
            n += apply_ratio(n, b, 100);
        }
        Ok(shl_clamped(n, row.elem.hit_shift))
    }

    pub(super) fn mana_cost_256(&self, skill: usize, level: i64) -> i64 {
        if level <= 0 {
            return 0;
        }
        let row = &self.t.skills[skill];
        let raw = shl_clamped(row.mana + (level - 1) * row.lvlmana, row.manashift);
        raw.max(shl_clamped(row.minmana, 8))
    }

    pub(super) fn to_hit(&self, skill: usize, level: i64) -> Result<i64, Unresolved> {
        if level <= 0 {
            return Ok(0);
        }
        let row = &self.t.skills[skill];
        match &row.tohit_calc {
            Some(e) => self.expr(e, skill, level),
            None => Ok(row.tohit + (level - 1) * row.levtohit),
        }
    }

    pub(super) fn descmissile(&self, skill: usize, index: usize) -> Result<usize, Unresolved> {
        self.t.skills[skill].desc.and_then(|d| self.t.descs[d].missiles[index]).ok_or(Unresolved::Missing("descmissile".into()))
    }

    pub(super) fn code(&self, code: &str, s: usize, l: i64) -> Result<i64, Unresolved> {
        let row = &self.t.skills[s];
        let p = |i: usize| row.params[i];
        let ln = |a: usize, b: usize| if l > 0 { p(a) + (l - 1) * p(b) } else { 0 };
        let dm = |a: usize, b: usize| if l > 0 { diminishing(l, p(a), p(b)) } else { 0 };
        Ok(match code {
            "ln12" => ln(0, 1),
            "dm12" => dm(0, 1),
            "ln34" => ln(2, 3),
            "dm34" => dm(2, 3),
            "ln56" => ln(4, 5),
            "dm56" => dm(4, 5),
            "ln78" => ln(6, 7),
            "dm78" => dm(6, 7),
            "ln91" => ln(8, 9),
            "dm91" => dm(8, 9),
            "ln21" => ln(10, 11),
            "dm21" => dm(10, 11),
            "ln43" => ln(12, 13),
            "dm43" => dm(12, 13),
            "ln65" => ln(14, 15),
            "dm65" => dm(14, 15),
            "ln87" => ln(16, 17),
            "dm87" => dm(16, 17),
            "ln92" => ln(18, 19),
            "dm92" => dm(18, 19),
            c if c.len() == 4 && c.starts_with("par") && c.as_bytes()[3].is_ascii_digit() && c.as_bytes()[3] != b'0' => {
                p(usize::from(c.as_bytes()[3] - b'1'))
            }
            c if c.len() == 4 && c.starts_with("pa") && c[2..].parse::<usize>().is_ok_and(|n| (10..=20).contains(&n)) => {
                p(c[2..].parse::<usize>().unwrap_or(1) - 1)
            }
            "lvl" => l,
            "edmn" => self.elemental(s, l, false, false)? >> 8,
            "edmx" => self.elemental(s, l, true, false)? >> 8,
            "edln" | "edma" => self.elem_len(s, l)?,
            "damn" => self.physical(s, l, false)? >> 8,
            "damx" => self.physical(s, l, true)? >> 8,
            "toht" => self.to_hit(s, l)?,
            "mana" => self.mana_cost_256(s, l) >> 8,
            "usmc" => self.mana_cost_256(s, l),
            "mps" => (self.mana_cost_256(s, l).saturating_mul(25) / 2) >> 8,
            "mair" => {
                // Levitate's skilldesc requests Item Requirements Mastery at the displayed rank.
                let formula = row.passives.iter()
                    .find(|(stat, _)| stat == "passive_mastery_item_req_percent")
                    .and_then(|(_, expr)| expr.as_ref())
                    .filter(|_| l > 0)
                    .ok_or_else(|| Unresolved::Code(code.into()))?;
                self.expr(formula, s, l)?
            }
            "math" | "madm" | "macr" | "mapi" | "manc" => {
                // mapi / manc (D2R): HYPOTHESIS by the guide's names ("Throwing Pierce / No Consume Mastery") and the
                // Evaluate the passive formula for the matching stat.
                let stats: [&str; 2] = match code {
                    "math" => ["passive_mastery_melee_th", "passive_mastery_throw_th"],
                    "madm" => ["passive_mastery_melee_dmg", "passive_mastery_throw_dmg"],
                    "mapi" => ["skill_pierce", "skill_pierce"],
                    "manc" => ["passive_mastery_noconsume", "passive_mastery_noconsume"],
                    _ => ["passive_mastery_melee_crit", "passive_mastery_throw_crit"],
                };
                match row.passives.iter().take(5).find(|(stat, _)| stats.contains(&stat.as_str())) {
                    Some((_, e)) if l > 0 => self.formula(e, s, l)?,
                    _ => 0,
                }
            }
            "m1en" | "m2en" | "m3en" | "m1ex" | "m2ex" | "m3ex" | "m1el" | "m2el" | "m3el" | "m1rn" | "m2rn" | "m3rn"
            | "m1eo" | "m2eo" | "me3o" | "m1ey" | "m2ey" | "me3y"
            | "m1nm" | "m2nm" | "m3nm" | "m1xm" | "m2xm" | "m3xm" => {
                if l <= 0 {
                    return Ok(0);
                }
                let index = match &code[..2] {
                    "m1" => 0,
                    "m2" => 1,
                    _ => 2,
                };
                let m = self.descmissile(s, index)?;
                let kind = match code {
                    "me3o" => "eo",
                    "me3y" => "ey",
                    _ => &code[2..],
                };
                match kind {
                    "en" => self.missile_elemental(m, s, l, false, false)? >> 8,
                    "ex" => self.missile_elemental(m, s, l, true, false)? >> 8,
                    "nm" => self.missile_elemental(m, s, l, false, true)? >> 8,
                    "xm" => self.missile_elemental(m, s, l, true, true)? >> 8,
                    "el" => self.missile_length(m, l),
                    "rn" => self.missile_range(m, s, l)?,
                    "eo" => self.missile_elemental(m, s, l, false, false)?,
                    _ => self.missile_elemental(m, s, l, true, false)?,
                }
            }
            "edns" => self.elemental(s, l, false, false)?,
            "edxs" => self.elemental(s, l, true, false)?,
            "ulvl" => i64::from(self.inputs.level.ok_or(Unresolved::Level)?),
            "blvl" => self.inputs.hard(row.id)?,
            "enma" => self.elemental(s, l, false, true)? >> 8,
            // mael (D2R, guide: "Elemental Damage Mastery"): HYPOTHESIS, the confirmed mastery percent of the skill's
            // own EType (0 for an element without a mastery stat); used as `(mael+100)/100` on descmissile damage.
            "mael" => match mastery_index(&row.elem.etype) {
                Some(i) => i64::from(self.inputs.mastery[i].ok_or(Unresolved::Mastery(i))?),
                None => 0,
            },
            "exma" => self.elemental(s, l, true, true)? >> 8,
            "enms" => self.elemental(s, l, false, true)?,
            "exms" => self.elemental(s, l, true, true)?,
            "pnma" => self.physical(s, l, false)? >> 8,
            "pxma" => self.physical(s, l, true)? >> 8,
            "pnms" => self.physical(s, l, false)?,
            "pxms" => self.physical(s, l, true)?,
            "len" => self.formula(&row.aura_len, s, l)?,
            "rng" => self.formula(&row.aura_range, s, l)?,
            "clc1" | "clc2" | "clc3" | "clc4" | "clc5" | "clc6" | "clc7" | "clc8" | "clc9" | "clc0" => {
                let n = usize::from(code.as_bytes()[3] - b'0');
                self.formula(&row.calcs[if n == 0 { 9 } else { n - 1 }], s, l)?
            }
            "ast1" | "ast2" | "ast3" | "ast4" | "ast5" | "ast6" => {
                self.formula(&row.aura_stats[usize::from(code.as_bytes()[3] - b'1')], s, l)?
            }
            c if (c.starts_with("pst") || c.starts_with("ps")) && c.len() == 4 => {
                let n: usize = c[if c.starts_with("pst") { 3 } else { 2 }..].parse().map_err(|_| Unresolved::Code(c.to_owned()))?;
                match row.passives.get(n.wrapping_sub(1)) {
                    Some((_, e)) if (1..=14).contains(&n) => self.formula(e, s, l)?,
                    _ => return Err(Unresolved::Code(c.to_owned())),
                }
            }
            "pets" => self.formula(&row.petmax, s, l)?,
            "skpt" => self.formula(&row.skpoints, s, l)?,
            other => return Err(Unresolved::Code(other.to_owned())),
        })
    }

    pub(super) fn missile_elemental(&self, m: usize, owner: usize, level: i64, max: bool, mastery: bool) -> Result<i64, Unresolved> {
        if level <= 0 {
            return Ok(0);
        }
        let e = &self.t.missiles[m].elem;
        let (base, lev) = if max { (e.max, &e.max_lev) } else { (e.min, &e.min_lev) };
        let mut n = shl_clamped(base + bonus_by_level(level, lev), e.hit_shift);
        if let Some(sym) = &e.sym {
            let b = self.eval(sym, Target::Missile(m), owner, level)?;
            n += apply_ratio(n, b, 100);
        }
        if mastery && let Some(i) = mastery_index(&e.etype) {
            let m = self.inputs.mastery[i].ok_or(Unresolved::Mastery(i))?;
            n += apply_ratio(n, i64::from(m), 100);
        }
        Ok(n)
    }

    pub(super) fn missile_length(&self, m: usize, level: i64) -> i64 {
        let e = &self.t.missiles[m].elem;
        if level <= 0 { e.len } else { length_by_level(level, e.len, &e.lev_len) }
    }

    pub(super) fn missile_range(&self, m: usize, owner: usize, level: i64) -> Result<i64, Unresolved> {
        let row = &self.t.missiles[m];
        let base = match &row.range {
            Some(e) => self.eval(e, Target::Missile(m), owner, level)?,
            None => 0,
        };
        Ok(base + (level - 1).max(0) * row.lev_range)
    }

    /// Missile codes used by installed formulas.
    pub(super) fn missile_code(&self, code: &str, m: usize, owner: usize, level: i64) -> Result<i64, Unresolved> {
        let row = &self.t.missiles[m];
        Ok(match code {
            "par1" | "par2" | "par3" | "par4" | "par5" => row.params[usize::from(code.as_bytes()[3] - b'1')],
            "lvl" => level,
            "edmn" => self.missile_elemental(m, owner, level, false, false)? >> 8,
            "edmx" => self.missile_elemental(m, owner, level, true, false)? >> 8,
            "edln" => self.missile_length(m, level),
            "edns" => self.missile_elemental(m, owner, level, false, false)?,
            "edxs" => self.missile_elemental(m, owner, level, true, false)?,
            "rang" => self.missile_range(m, owner, level)?,
            "rad" => match &row.radius {
                Some(e) => self.eval(e, Target::Missile(m), owner, level)?,
                None => 0,
            },
            "sl12" | "sl34" | "sd12" | "sd34"
            | "damn" | "damx" | "dmns" | "dmxs" | "pnma" | "pxma" | "pnms" | "pxms"
            | "enma" | "exma" | "enms" | "exms" => damage::eval_missile_code(self, m, owner, level, code)?,
            other => return Err(Unresolved::Code(format!("miss.{other}"))),
        })
    }
}

#[cfg(test)]
mod tests;
