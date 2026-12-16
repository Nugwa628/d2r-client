//! The installed skills.txt rows as [`SkillRequirements`] for the skill-point guard
//! (`d2_gs::skill_packets::LocalSkills::request_skill_point`). A row this loader cannot read exactly is
//! [`Unavailable`]: the client then sends no skill-point request for that skill.
//!
//! Table assumptions remain unverified for D2R.
//! - Skill ids follow file order. [`SkillRequirementsTable::parse`] checks the comment column `*Id`
//!   against each row index.
//! - Resolve `charclass` to a playerclass.txt byte and `reqskill1..3` by `skill` name to 16-bit ids.
//!   `maxlvl`, `reqlevel`, `reqstr`, `reqdex`, `reqint` and `reqvit` are 16-bit values. `InGame` is a flag.
//! - Skip the `Expansion` divider (empty `Code`) when matching class ids to the player. The resulting
//!   ids are ama 0, sor 1, nec 2, pal 3, bar 4, dru 5 and ass 6. The installed D2R table adds war 7.
//!   Class 7 is available only in a native session with negotiated Warlock support.
//! - Blank `skpoints` costs one point, an integer is that many, any other cell is a `d2_tables::calc` formula.
//!   [`SkillRequirementsTable::requirements`] evaluates it per request; a formula that does not compile is [`Unavailable::PointFormula`].
//!
//! Installed skills.txt (3.3.93847) has 429 rows with `*Id` equal to the row index. All 240 class rows
//! (30 per class, ama..ass and war) have `skpoints` blank, `InGame` 1, `maxlvl` 20 and blank `reqstr` / `reqdex` /
//! `reqint` / `reqvit`; `reqskill` names resolve to `skill` rows.
//!
//! The point-spend guard requires a known cost: use [`SkillRequirementsTable::requirements`] for formula rows.

use std::collections::{BTreeMap, HashMap};

use d2_gs::skill_packets::{Effective, HardRank, LocalSkills, SkillRequirements};
use d2_tables::calc::{self, CalcEvalContext, CalcFrame, CalcKind, MapResolver};
use d2_tables::{DataProfile, table::Table};
use d2r_ui::playtest_hud::Side;

pub const SKILLS: &str = "data/global/excel/skills.txt";
pub const PLAYERCLASS: &str = "data/global/excel/playerclass.txt";
pub const SKILLCALC: &str = "data/global/excel/skillcalc.txt";
pub const ITEMSTATCOST: &str = "data/global/excel/itemstatcost.txt";
pub const MISSILES: &str = "data/global/excel/missiles.txt";

/// Character level attribute (stat 12).
const STAT_LEVEL: u8 = 12;
/// skillcalc.txt rows of `clc1..clc4` (the skills.txt `calc1..calc4` columns), `par1..par8` (`Param1..Param8`).
const CALC_SLOTS: [(u8, &str); 4] = [(0x37, "calc1"), (0x38, "calc2"), (0x39, "calc3"), (0x3A, "calc4")];
const PARAM_COLUMNS: [&str; 8] = ["Param1", "Param2", "Param3", "Param4", "Param5", "Param6", "Param7", "Param8"];

/// Why a skill's requirements are not known exactly. The client sends no skill-point request for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unavailable {
    /// The table could not be read (the whole table is unavailable).
    Table(String),
    /// No such skills.txt row.
    NotInTable,
    /// `charclass` blank: no player class can spend points on it.
    NoClass,
    /// `charclass` is not a playerclass.txt `Code`.
    UnknownClass(String),
    /// A `reqskill` name that is no skills.txt `skill`.
    UnknownRequiredSkill(String),
    /// `skpoints` is an expression that does not compile against the installed tables.
    PointFormula(String),
    /// A numeric column holds a value that is not a plain integer of the compiled width.
    BadNumber { column: &'static str, value: String },
}

/// What a `skpoints` formula reads from the live character.
pub trait CostState {
    /// `ulvl`: the character level.
    fn character_level(&self) -> i32;
    /// `blvl`: the skill's own rank without item bonuses, 0 when absent.
    fn base_level(&self, skill: u16) -> i32;
    /// `skill('x'.lvl)`: the skill's rank with item bonuses, 0 when absent.
    fn skill_level(&self, skill: u16) -> i32;
    /// `stat('x')`: a published attribute, 0 when unknown.
    fn stat(&self, stat: u16) -> i32;
}

/// [`CostState`] over the published skill list and attributes of the local character.
pub struct LiveCostState<'a> {
    pub skills: &'a LocalSkills,
    pub attributes: &'a BTreeMap<u16, u32>,
}

impl CostState for LiveCostState<'_> {
    fn character_level(&self) -> i32 {
        self.stat(u16::from(STAT_LEVEL))
    }

    fn base_level(&self, skill: u16) -> i32 {
        match self.skills.skill(skill).map(|s| &s.hard) {
            Some(HardRank::Known(rank)) => i32::from(*rank),
            _ => 0,
        }
    }

    fn skill_level(&self, skill: u16) -> i32 {
        match self.skills.skill(skill).map(|s| (s.effective(), &s.hard)) {
            Some((Effective::Exact(rank), _)) => i32::from(rank),
            Some((Effective::HardOnly(rank), _)) => i32::from(rank),
            _ => 0,
        }
    }

    fn stat(&self, stat: u16) -> i32 {
        self.attributes.get(&stat).map_or(0, |v| i32::try_from(*v).unwrap_or(i32::MAX))
    }
}

/// The installed tables a formula resolves names against (all optional).
#[derive(Clone, Copy, Debug, Default)]
pub struct FormulaTables<'a> {
    pub itemstatcost: Option<&'a str>,
    pub missiles: Option<&'a str>,
    pub skillcalc: Option<&'a str>,
}

/// One `skpoints` cell: a constant, or a formula that compiled against the installed names.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Cost {
    Fixed(u32),
    Formula(String),
}

/// skills.txt requirements by skill id.
#[derive(Clone, Debug, Default)]
pub struct SkillRequirementsTable {
    rows: Vec<Result<SkillRequirements, Unavailable>>,
    costs: HashMap<u16, Cost>,
    hands: HashMap<u16, SkillRule>,
    resolver: MapResolver,
    /// Compiled formula slots by (skill, skillcalc code): `skpt`, `clc1..clc4`.
    slots: HashMap<(u16, u8), Vec<u8>>,
    /// `Param1..Param8` by skill.
    params: HashMap<u16, [i32; 8]>,
    profile: DataProfile,
}

/// The installed hand flags are independent of rank, item ownership and point requirements.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillRule {
    pub charclass: String,
    pub left: bool,
    pub right: bool,
    pub passive: bool,
}

/// Session policy shared by the picker and its action consumer. Never cache capabilities in
/// installed tables, which can load before a connection is negotiated.
#[derive(Clone, Copy, Debug)]
pub struct SkillSession {
    native: bool,
    warlock: bool,
}

impl SkillSession {
    pub fn current() -> Self {
        Self::new(crate::ruleset::d2r(), crate::ruleset::negotiated_caps())
    }

    pub fn new(native: bool, caps: u32) -> Self {
        use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, REQUIRED_CAPABILITIES};
        let needed = REQUIRED_CAPABILITIES | CAP_WARLOCK;
        Self { native, warlock: native && caps & needed == needed && caps & !ALL_CAPABILITIES == 0 }
    }

    pub fn allows_class(self, class: Option<u8>) -> bool {
        class != Some(7) || self.warlock
    }

    pub(crate) fn offers(self, rule: &SkillRule, side: Side) -> bool {
        (rule.charclass != "war" || self.warlock)
            && !rule.passive
            && match side {
                Side::Left => rule.left,
                Side::Right => !self.native || rule.right,
            }
    }

    /// Recheck native selections, including saved hotkeys that did not come from a painted tile.
    /// Keep the classic command path unchanged for its existing skills.
    pub fn allows_hand(self, rules: Option<&SkillRequirementsTable>, skill: u16, side: Side) -> bool {
        let rule = rules.and_then(|table| table.hands.get(&skill));
        if self.native {
            rule.is_some_and(|r| self.offers(r, side))
        } else {
            !rule.is_some_and(|r| r.charclass == "war")
        }
    }
}

pub(crate) fn skill_rules_of(skills_txt: &str) -> HashMap<u16, SkillRule> {
    let (header, rows) = rows(skills_txt);
    hand_rules(&header, &rows)
}

fn hand_rules(header: &[&str], rows: &[Vec<&str>]) -> HashMap<u16, SkillRule> {
    let col = |key| header.iter().position(|name| name.eq_ignore_ascii_case(key));
    let (Some(id), Some(class), Some(left), Some(passive)) = (col("*Id"), col("charclass"), col("leftskill"), col("passive")) else {
        return HashMap::new();
    };
    let right = col("rightskill");
    rows.iter().filter_map(|row| {
        let id = cell(row, id).parse::<u16>().ok()?;
        Some((id, SkillRule {
            charclass: cell(row, class).to_owned(),
            left: cell(row, left) == "1",
            right: right.is_some_and(|i| cell(row, i) == "1"),
            passive: cell(row, passive) == "1",
        }))
    }).collect()
}

/// The skills.txt / playerclass.txt columns this loader reads.
const COLUMNS: [&str; 14] = [
    "skill", "*Id", "charclass", "InGame", "reqlevel", "reqstr", "reqdex", "reqint", "reqvit", "reqskill1", "reqskill2", "reqskill3", "maxlvl", "skpoints",
];

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).into_owned()
}

fn rows(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let mut lines = text.lines();
    let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect();
    (header, rows)
}

fn cell<'a>(row: &[&'a str], col: usize) -> &'a str {
    row.get(col).copied().unwrap_or("")
}

/// A WORD column: blank = 0.
fn word(column: &'static str, v: &str) -> Result<u16, Unavailable> {
    if v.is_empty() {
        return Ok(0);
    }
    v.parse().map_err(|_| Unavailable::BadNumber { column, value: v.to_string() })
}

/// Blank `skpoints` costs one point, a plain non-negative integer that many, anything else must compile as a formula.
fn cost_of(skpoints: &str, resolver: &MapResolver) -> Result<Cost, Unavailable> {
    if skpoints.is_empty() {
        return Ok(Cost::Fixed(1));
    }
    if let Ok(points) = skpoints.parse::<u32>() {
        return Ok(Cost::Fixed(points));
    }
    match calc::compile_strict(skpoints.as_bytes(), CalcKind::Skills, resolver) {
        Ok(_) => Ok(Cost::Formula(skpoints.to_owned())),
        Err(_) => Err(Unavailable::PointFormula(skpoints.to_string())),
    }
}

struct FormulaContext<'a> {
    table: &'a SkillRequirementsTable,
    state: &'a dyn CostState,
    frame: CalcFrame,
}

impl CalcEvalContext for FormulaContext<'_> {
    fn frame(&self) -> CalcFrame {
        self.frame
    }

    fn profile(&self) -> DataProfile {
        self.table.profile
    }

    fn character_level(&self) -> i32 {
        self.state.character_level()
    }

    fn skill_level(&self, skill: i32) -> i32 {
        u16::try_from(skill).map_or(0, |id| self.state.skill_level(id))
    }

    fn base_skill_level(&self, skill: i32) -> i32 {
        u16::try_from(skill).map_or(0, |id| self.state.base_level(id))
    }

    fn stat_value(&self, stat: i32, _part: i32) -> i32 {
        u16::try_from(stat).map_or(0, |id| self.state.stat(id))
    }

    fn skill_param(&mut self, skill: i32, code: u8, level: i32) -> i32 {
        let Some(p) = u16::try_from(skill).ok().and_then(|id| self.table.params.get(&id)) else { return 0 };
        match code {
            0 | 2 | 4 | 6 if level <= 0 => 0,
            0 | 2 | 4 | 6 => (level - 1).wrapping_mul(p[usize::from(code) + 1]).wrapping_add(p[usize::from(code)]),
            1 | 3 | 5 | 7 if level <= 0 => 0,
            1 | 3 | 5 | 7 => {
                let (low, high) = (p[usize::from(code) - 1], p[usize::from(code)]);
                (level * 0x6E / (level + 6)).wrapping_mul(high.wrapping_sub(low)) / 100 + low
            }
            8..=0xF => p[usize::from(code - 8)],
            _ => 0,
        }
    }

    fn skill_calc(&self, skill: i32, code: u8, _level: i32) -> Option<Vec<u8>> {
        self.table.slots.get(&(u16::try_from(skill).ok()?, code)).cloned()
    }
}

/// The names a skills formula resolves: skills by row, plus the optional stat, missile and skillcalc rows.
fn symbols(skill_ids: &BTreeMap<&str, u16>, tables: FormulaTables<'_>) -> MapResolver {
    let mut resolver = MapResolver::default().d2r_schema(true);
    for (name, id) in skill_ids {
        resolver = resolver.skill(name, i32::from(*id));
    }
    let rows = |source: Option<&str>, file: &str, column: &str| -> Vec<(String, i32)> {
        let Some(source) = source else { return Vec::new() };
        let table = Table::parse(file, source.as_bytes());
        table.records().iter().enumerate().map(|(index, row)| (table.get(row, column).trim().to_owned(), index as i32)).collect()
    };
    for (name, index) in rows(tables.itemstatcost, ITEMSTATCOST, "Stat") {
        resolver = resolver.stat(&name, index);
    }
    for (name, index) in rows(tables.missiles, MISSILES, "Missile") {
        resolver = resolver.missile(&name, index);
    }
    for (name, index) in rows(tables.skillcalc, SKILLCALC, "code") {
        resolver = resolver.skill_calc(&name, index);
    }
    resolver
}

/// playerclass.txt `Code` -> class id (rows in order, the divider with an empty `Code` left out).
pub fn class_ids(playerclass_txt: &str) -> Result<HashMap<String, u8>, String> {
    let (header, rows) = rows(playerclass_txt);
    let code = header.iter().position(|h| h.eq_ignore_ascii_case("Code")).ok_or("playerclass.txt has no `Code` column")?;
    let codes: Vec<&str> = rows.iter().map(|r| cell(r, code)).filter(|c| !c.is_empty()).collect();
    codes.iter().enumerate().map(|(i, c)| Ok((c.to_string(), u8::try_from(i).map_err(|_| "playerclass.txt has more than 256 classes".to_string())?))).collect()
}

impl SkillRequirementsTable {
    /// `read` is any installed-file reader (`data/...` path -> bytes): `CatalogFiles::read` on the active
    /// `d2r_assets::gamefiles::GameFiles`, or `d2r_ui::assets::Files::read` on the window's reader. The formula name
    /// tables are optional.
    pub fn load(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Result<Self, String> {
        let skills = read(SKILLS).map_err(|e| format!("{SKILLS}: {e}"))?;
        let classes = read(PLAYERCLASS).map_err(|e| format!("{PLAYERCLASS}: {e}"))?;
        let optional = |path: &str| read(path).ok().map(|bytes| text(&bytes));
        let (stats, missiles, calc) = (optional(ITEMSTATCOST), optional(MISSILES), optional(SKILLCALC));
        let tables = FormulaTables { itemstatcost: stats.as_deref(), missiles: missiles.as_deref(), skillcalc: calc.as_deref() };
        Self::parse_with_tables(&text(&skills), &text(&classes), tables, crate::native_profile::data_profile())
    }

    /// [`Self::parse_with_tables`] without formula name tables: constants only, a formula row is unavailable.
    pub fn parse(skills_txt: &str, playerclass_txt: &str) -> Result<Self, String> {
        Self::parse_with_tables(skills_txt, playerclass_txt, FormulaTables::default(), DataProfile::D2r34Vanilla)
    }

    /// Fails only when a column is missing or a `*Id` differs from its row index (record order not the id order).
    pub fn parse_with_tables(skills_txt: &str, playerclass_txt: &str, tables: FormulaTables<'_>, profile: DataProfile) -> Result<Self, String> {
        let classes = class_ids(playerclass_txt)?;
        let (header, rows) = rows(skills_txt);
        let col = |name: &str| header.iter().position(|h| *h == name).ok_or(format!("skills.txt has no `{name}` column"));
        for name in COLUMNS {
            col(name)?;
        }
        let c = |name: &str| col(name).unwrap_or(usize::MAX);
        let (name, id, class, in_game, max) = (c("skill"), c("*Id"), c("charclass"), c("InGame"), c("maxlvl"));
        let (level, str_, dex, int, vit, points) = (c("reqlevel"), c("reqstr"), c("reqdex"), c("reqint"), c("reqvit"), c("skpoints"));
        let reqs = [c("reqskill1"), c("reqskill2"), c("reqskill3")];
        let mut ids: BTreeMap<&str, u16> = BTreeMap::new();
        for (i, r) in rows.iter().enumerate() {
            let star = cell(r, id);
            if !star.is_empty() && star.parse::<usize>().ok() != Some(i) {
                return Err(format!("skills.txt row {i} has `*Id` {star}"));
            }
            let i = u16::try_from(i).map_err(|_| "skills.txt has more than 65535 rows")?;
            // the linker keeps the first row of a name
            ids.entry(cell(r, name)).or_insert(i);
        }
        let resolver = symbols(&ids, tables);
        let calc_columns: Vec<(u8, Option<usize>)> = CALC_SLOTS.iter().map(|(code, name)| (*code, header.iter().position(|h| h.eq_ignore_ascii_case(name)))).collect();
        let param_columns: Vec<Option<usize>> = PARAM_COLUMNS.iter().map(|name| header.iter().position(|h| h.eq_ignore_ascii_case(name))).collect();
        let mut costs = HashMap::new();
        let mut slots = HashMap::new();
        let mut params = HashMap::new();
        let mut row = |index: usize, r: &Vec<&str>| -> Result<SkillRequirements, Unavailable> {
            let skill = u16::try_from(index).unwrap_or(u16::MAX);
            let mut compile_slot = |code: u8, formula: &str| {
                if let (false, Ok(bytes)) = (formula.is_empty(), calc::compile_strict(formula.as_bytes(), CalcKind::Skills, &resolver)) {
                    slots.insert((skill, code), bytes);
                }
            };
            for (code, column) in &calc_columns {
                if let Some(column) = column {
                    compile_slot(*code, cell(r, *column));
                }
            }
            compile_slot(calc::code::SKPOINTS, cell(r, points));
            let values: [i32; 8] = std::array::from_fn(|i| param_columns[i].and_then(|col| cell(r, col).parse().ok()).unwrap_or(0));
            if values != [0; 8] {
                params.insert(skill, values);
            }
            let code = cell(r, class);
            if code.is_empty() {
                return Err(Unavailable::NoClass);
            }
            let class = *classes.get(code).ok_or_else(|| Unavailable::UnknownClass(code.to_string()))?;
            let mut req_skills = [None; 3];
            for (slot, &col) in req_skills.iter_mut().zip(&reqs) {
                let n = cell(r, col);
                if !n.is_empty() {
                    *slot = Some(*ids.get(n).ok_or_else(|| Unavailable::UnknownRequiredSkill(n.to_string()))?);
                }
            }
            Ok(SkillRequirements {
                class: Some(class),
                in_game: word("InGame", cell(r, in_game))? != 0,
                req_level: word("reqlevel", cell(r, level))?,
                req_str: word("reqstr", cell(r, str_))?,
                req_dex: word("reqdex", cell(r, dex))?,
                req_int: word("reqint", cell(r, int))?,
                req_vit: word("reqvit", cell(r, vit))?,
                req_skills,
                max_level: i32::from(word("maxlvl", cell(r, max))?),
                points: match cost_of(cell(r, points), &resolver)? {
                    Cost::Fixed(n) => Some(n),
                    formula => {
                        costs.insert(skill, formula);
                        None
                    }
                },
            })
        };
        let rows_out: Vec<_> = rows.iter().enumerate().map(|(index, r)| row(index, r)).collect();
        Ok(Self { rows: rows_out, costs, hands: hand_rules(&header, &rows), resolver, slots, params, profile })
    }

    /// The requirements of `skill` for the live character, with a formula `skpoints` evaluated.
    pub fn requirements(&self, skill: u16, state: &dyn CostState) -> Result<SkillRequirements, Unavailable> {
        let mut req = *self.get(skill)?;
        if let Some(Cost::Formula(text)) = self.costs.get(&skill) {
            let frame = CalcFrame { skill: i32::from(skill), level: state.base_level(skill) };
            let mut ctx = FormulaContext { table: self, state, frame };
            let points = calc::eval_formula_str(text, &self.resolver, &mut ctx).map_err(|_| Unavailable::PointFormula(text.clone()))?;
            req.points = Some(u32::try_from(points).unwrap_or(0));
        }
        Ok(req)
    }

    /// The requirements of `skill`, or why a request must not be sent; a formula row has `points` unset.
    pub fn get(&self, skill: u16) -> Result<&SkillRequirements, Unavailable> {
        match self.rows.get(usize::from(skill)) {
            Some(Ok(r)) => Ok(r),
            Some(Err(e)) => Err(e.clone()),
            None => Err(Unavailable::NotInTable),
        }
    }

    /// Rows read (skill ids `0..len`).
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLASSES: &str = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\nNecromancer\tnec\nPaladin\tpal\nBarbarian\tbar\nExpansion\t\nDruid\tdru\nAssassin\tass\nWarlock\twar\n";
    const HEAD: &str = "skill\t*Id\tcharclass\tInGame\treqlevel\treqstr\treqdex\treqint\treqvit\treqskill1\treqskill2\treqskill3\tmaxlvl\tskpoints\n";

    fn table(rows: &str) -> SkillRequirementsTable {
        SkillRequirementsTable::parse(&format!("{HEAD}{rows}"), CLASSES).unwrap()
    }

    #[test]
    fn native_warlock_needs_the_negotiated_class_and_installed_hand_flags() {
        use d2_gs::d2r::{ALL_CAPABILITIES, CAP_WARLOCK, REQUIRED_CAPABILITIES};
        let native = SkillSession::new(true, REQUIRED_CAPABILITIES | CAP_WARLOCK);
        let mut table = SkillRequirementsTable::default();
        table.hands = skill_rules_of(
            "*Id\tcharclass\tleftskill\trightskill\tpassive\n\
             300\twar\t\t1\t\n301\twar\t1\t0\t\n302\twar\t1\t1\t1\n303\tsor\t1\t0\t\n",
        );
        for session in [
            SkillSession::new(false, ALL_CAPABILITIES),
            SkillSession::new(true, 0),
            SkillSession::new(true, REQUIRED_CAPABILITIES),
            SkillSession::new(true, CAP_WARLOCK),
            SkillSession::new(true, u32::MAX),
        ] {
            assert!(session.allows_class(Some(6)));
            assert!(!session.allows_class(Some(7)));
            assert!(!session.allows_hand(Some(&table), 300, Side::Right));
        }
        assert!(native.allows_class(Some(7)));
        let hands = |id| [Side::Left, Side::Right].map(|side| native.allows_hand(Some(&table), id, side));
        assert_eq!(hands(300), [false, true]);
        assert_eq!(hands(301), [true, false]);
        assert_eq!(hands(302), [false, false]);
        assert_eq!(hands(44), [false, false], "the low byte of 300 is a different skill");
        assert!(!native.allows_hand(None, 300, Side::Right));
        assert!(SkillSession::new(false, 0).offers(&table.hands[&303], Side::Right));
    }

    #[test]
    fn class_ids_skip_the_divider() {
        let ids = class_ids(CLASSES).unwrap();
        let get = |c: &str| ids.get(c).copied();
        assert_eq!(["ama", "sor", "nec", "pal", "bar", "dru", "ass", "war"].map(get), [0, 1, 2, 3, 4, 5, 6, 7].map(Some));
        assert!(class_ids("Player Class\n").is_err());
    }

    #[test]
    fn installed_style_rows_give_exact_requirements() {
        let t = table(
            "Attack\t0\t\t1\t\t\t\t\t\t\t\t\t\t\n\
             Prayer\t1\tpal\t1\t1\t\t\t\t\t\t\t\t20\t\n\
             Cleansing\t2\tpal\t1\t12\t\t\t\t\tPrayer\t\t\t20\t\n\
             Redemption\t3\tpal\t1\t30\t\t\t\t\tPrayer\tCleansing\t\t20\t\n",
        );
        assert_eq!(t.len(), 4);
        assert_eq!(t.get(0), Err(Unavailable::NoClass));
        let r = *t.get(3).unwrap();
        assert_eq!((r.class, r.in_game, r.req_level, r.req_skills, r.max_level, r.points), (Some(3), true, 30, [Some(1), Some(2), None], 20, Some(1)));
        assert_eq!((r.req_str, r.req_dex, r.req_int, r.req_vit), (0, 0, 0, 0));
        assert_eq!(t.get(4), Err(Unavailable::NotInTable));
    }

    #[test]
    fn unknown_values_make_the_skill_unavailable() {
        let t = table(
            "A\t0\txyz\t1\t1\t\t\t\t\t\t\t\t20\t\n\
             B\t1\tsor\t1\t1\t\t\t\t\tNope\t\t\t20\t\n\
             C\t2\tsor\t1\t1\t\t\t\t\t\t\t\t20\tlvl+1\n\
             D\t3\tsor\t1\tsix\t\t\t\t\t\t\t\t20\t\n\
             E\t4\tsor\t1\t1\t25\t\t\t\t\t\t\t0\t2\n",
        );
        assert_eq!(t.get(0), Err(Unavailable::UnknownClass("xyz".into())));
        assert_eq!(t.get(1), Err(Unavailable::UnknownRequiredSkill("Nope".into())));
        assert_eq!(t.get(2), Err(Unavailable::PointFormula("lvl+1".into())), "no skillcalc.txt: `lvl` is unknown");
        assert_eq!(t.get(3), Err(Unavailable::BadNumber { column: "reqlevel", value: "six".into() }));
        let e = *t.get(4).unwrap();
        assert_eq!((e.class, e.req_str, e.max_level, e.points), (Some(1), 25, 0, Some(2)), "maxlvl 0 stays 0 (the guard reads it as 20)");
    }

    #[test]
    fn table_errors_and_constant_costs() {
        assert!(SkillRequirementsTable::parse("skill\t*Id\n", CLASSES).is_err(), "missing columns");
        assert!(SkillRequirementsTable::parse(&format!("{HEAD}A\t5\tsor\t1\t1\t\t\t\t\t\t\t\t20\t\n"), CLASSES).is_err(), "*Id differs from the row");
        let t = table("A\t0\tsor\t1\t1\t\t\t\t\t\t\t\t20\t\nB\t1\tsor\t1\t1\t\t\t\t\t\t\t\t20\t1\nC\t2\tsor\t1\t1\t\t\t\t\t\t\t\t20\t3\n");
        assert_eq!([0, 1, 2].map(|i| t.get(i).unwrap().points), [Some(1), Some(1), Some(3)]);
    }

    /// A skillcalc.txt whose rows sit at the codes the evaluator reads (`lvl` 0x10, `ulvl` 0x28, `blvl` 0x29, `skpt` 0x48).
    fn skillcalc() -> String {
        let mut text = String::from("code\tDescription\n");
        for row in 0..73 {
            let name = match row {
                8 => "par1".to_owned(),
                0x10 => "lvl".to_owned(),
                0x28 => "ulvl".to_owned(),
                0x29 => "blvl".to_owned(),
                0x37 => "clc1".to_owned(),
                0x48 => "skpt".to_owned(),
                other => format!("row{other}"),
            };
            text.push_str(&format!("{name}\td\n"));
        }
        text
    }

    const STATS: &str = "Stat\t*ID\nstrength\t0\nenergy\t1\ndexterity\t2\nvitality\t3\nstat4\t4\n";
    const MISSILE_ROWS: &str = "Missile\t*ID\narrow\t0\n";

    fn formula_table(rows: &str) -> SkillRequirementsTable {
        let skills = format!("{HEAD}{rows}");
        let tables = FormulaTables { itemstatcost: Some(STATS), missiles: Some(MISSILE_ROWS), skillcalc: Some(&skillcalc()) };
        SkillRequirementsTable::parse_with_tables(&skills, CLASSES, tables, DataProfile::D2r34Vanilla).unwrap()
    }

    #[derive(Default)]
    struct Hero {
        level: i32,
        base: HashMap<u16, i32>,
        bonus: HashMap<u16, i32>,
        stats: HashMap<u16, i32>,
    }

    impl CostState for Hero {
        fn character_level(&self) -> i32 {
            self.level
        }
        fn base_level(&self, skill: u16) -> i32 {
            self.base.get(&skill).copied().unwrap_or(0)
        }
        fn skill_level(&self, skill: u16) -> i32 {
            self.base_level(skill) + self.bonus.get(&skill).copied().unwrap_or(0)
        }
        fn stat(&self, stat: u16) -> i32 {
            self.stats.get(&stat).copied().unwrap_or(0)
        }
    }

    fn row(name: &str, id: u16, points: &str) -> String {
        format!("{name}\t{id}\tsor\t1\t1\t\t\t\t\t\t\t\t20\t{points}\n")
    }

    fn cost(t: &SkillRequirementsTable, skill: u16, hero: &Hero) -> Result<Option<u32>, Unavailable> {
        t.requirements(skill, hero).map(|r| r.points)
    }

    #[test]
    fn blank_and_fixed_skpoints_cost_without_a_formula() {
        let t = formula_table(&(row("Blank", 0, "") + &row("One", 1, "1") + &row("Three", 2, "3") + &row("Free", 3, "0")));
        let hero = Hero::default();
        assert_eq!([0, 1, 2, 3].map(|i| cost(&t, i, &hero)), [Ok(Some(1)), Ok(Some(1)), Ok(Some(3)), Ok(Some(0))]);
        assert_eq!([0, 2].map(|i| t.get(i).unwrap().points), [Some(1), Some(3)], "constants are known without a character");
    }

    #[test]
    fn formula_skpoints_follow_the_rank_and_character_level() {
        let t = formula_table(
            &(row("Rank", 0, "1 + (blvl >= 1 ? 1 : 0)") + &row("Plain", 1, "lvl + 1") + &row("Level", 2, "(ulvl >= 30) ? 3 : 1")
                + &row("Stat", 3, "stat('strength'.base) / 10") + &row("Skill", 4, "skill('Rank'.lvl) * 2 + 1")),
        );
        assert_eq!(t.get(0).unwrap().points, None, "a formula row has no static cost");
        let mut hero = Hero { level: 12, ..Hero::default() };
        assert_eq!([0, 1, 2, 3, 4].map(|i| cost(&t, i, &hero)), [Ok(Some(1)), Ok(Some(1)), Ok(Some(1)), Ok(Some(0)), Ok(Some(1))]);
        hero.base.insert(0, 1);
        hero.base.insert(1, 4);
        hero.bonus.insert(0, 2);
        hero.level = 30;
        hero.stats.insert(0, 95);
        assert_eq!(cost(&t, 0, &hero), Ok(Some(2)), "rank 1 costs 2");
        assert_eq!(cost(&t, 1, &hero), Ok(Some(5)), "lvl is the own rank");
        assert_eq!(cost(&t, 2, &hero), Ok(Some(3)));
        assert_eq!(cost(&t, 3, &hero), Ok(Some(9)));
        assert_eq!(cost(&t, 4, &hero), Ok(Some(7)), "skill('x'.lvl) includes the bonus rank 1 + 2");
    }

    #[test]
    fn rival_skills_exclude_each_other_through_their_cost() {
        let t = formula_table(&(row("Fire Wall", 0, "(skill('Ice Wall'.lvl) > 0) ? 99 : 1") + &row("Ice Wall", 1, "(skill('Fire Wall'.lvl) > 0) ? 99 : 1")));
        let mut hero = Hero::default();
        assert_eq!([0, 1].map(|i| cost(&t, i, &hero)), [Ok(Some(1)), Ok(Some(1))]);
        hero.base.insert(1, 3);
        assert_eq!([0, 1].map(|i| cost(&t, i, &hero)), [Ok(Some(99)), Ok(Some(1))], "the rival's rank prices Fire Wall out");
        hero.base.insert(0, 1);
        assert_eq!(cost(&t, 1, &hero), Ok(Some(99)));
    }

    #[test]
    fn the_guard_refuses_a_rival_priced_cost_and_unknown_cost() {
        let t = formula_table(&(row("Fire Wall", 0, "(skill('Ice Wall'.lvl) > 0) ? 99 : 1") + &row("Ice Wall", 1, "")));
        let mut skills = LocalSkills::new();
        skills.set_player(1, 1);
        skills.on_packet(&d2_gs::skill_packets::SkillPacket::List { unit_id: 1, entries: Vec::new() });
        skills.on_attribute(12, 30);
        skills.on_attribute(5, 3);
        let attributes = BTreeMap::from([(12u16, 30u32)]);
        let state = LiveCostState { skills: &skills, attributes: &attributes };
        let req = t.requirements(0, &state).unwrap();
        assert_eq!(req.points, Some(1));
        assert!(skills.can_request_skill_point(0, &req));
        let unknown = t.get(0).unwrap();
        assert_eq!(unknown.points, None);
        assert!(!skills.can_request_skill_point(0, unknown), "the static row alone never spends points");
    }

    #[test]
    fn live_cost_state_reads_wide_stats_like_the_character_state_does() {
        let padding: String = (5..538).map(|id| format!("pad{id}\t{id}\n")).collect();
        let stats = format!("{STATS}{padding}widestat\t538\n");
        let skills = format!("{HEAD}{}", row("Wide", 0, "stat('widestat'.base) / 10 + 1"));
        let tables = FormulaTables { itemstatcost: Some(&stats), missiles: Some(MISSILE_ROWS), skillcalc: Some(&skillcalc()) };
        let t = SkillRequirementsTable::parse_with_tables(&skills, CLASSES, tables, DataProfile::D2r34Extended).unwrap();
        let local = LocalSkills::new();
        let attributes = BTreeMap::from([(0u16, 5u32), (255, 9), (538, 70), (1022, 3)]);
        let live = LiveCostState { skills: &local, attributes: &attributes };
        assert_eq!([0, 255, 538, 1022, 300].map(|id| live.stat(id)), [5, 9, 70, 3, 0], "stats above 255 are stored, an absent one is 0");
        let reference = Hero { stats: HashMap::from([(538, 70)]), ..Hero::default() };
        assert_eq!(t.requirements(0, &live).map(|r| r.points), Ok(Some(8)));
        assert_eq!(t.requirements(0, &live).map(|r| r.points), t.requirements(0, &reference).map(|r| r.points));
    }

    #[test]
    fn malformed_and_unknown_formulas_are_point_formula_errors_only() {
        let bad = ["1 +", "(1", "nosuchname + 1", "skill('Missing'.lvl)", "@"];
        let rows: String = bad.iter().enumerate().map(|(i, f)| row(&format!("B{i}"), i as u16, f)).collect();
        let t = formula_table(&(rows + &row("Good", 5, "blvl + 1")));
        let hero = Hero::default();
        for (i, f) in bad.iter().enumerate() {
            assert_eq!(t.get(i as u16), Err(Unavailable::PointFormula((*f).to_owned())), "{f}");
            assert_eq!(cost(&t, i as u16, &hero), Err(Unavailable::PointFormula((*f).to_owned())), "{f}");
        }
        assert_eq!(cost(&t, 5, &hero), Ok(Some(1)), "one bad row never spoils another");
        assert_eq!(t.requirements(9, &hero), Err(Unavailable::NotInTable));
    }

    #[test]
    fn formulas_without_the_name_tables_are_unavailable_not_guessed() {
        let t = table(&row("Rank", 0, "blvl + 1"));
        assert_eq!(t.get(0), Err(Unavailable::PointFormula("blvl + 1".into())));
    }

    #[test]
    fn calc_slots_and_params_feed_the_formula() {
        let head = "skill\t*Id\tcharclass\tInGame\treqlevel\treqstr\treqdex\treqint\treqvit\treqskill1\treqskill2\treqskill3\tmaxlvl\tskpoints\tcalc1\tParam1\tParam2\n";
        let skills = format!("{head}Slot\t0\tsor\t1\t1\t\t\t\t\t\t\t\t20\t(clc1 + par1) * 2\tblvl * 10\t3\t4\n");
        let tables = FormulaTables { itemstatcost: Some(STATS), missiles: Some(MISSILE_ROWS), skillcalc: Some(&skillcalc()) };
        let t = SkillRequirementsTable::parse_with_tables(&skills, CLASSES, tables, DataProfile::D2r34Vanilla).unwrap();
        let mut hero = Hero::default();
        assert_eq!(cost(&t, 0, &hero), Ok(Some(6)), "calc1 reads 0 at rank 0, par1 is 3");
        hero.base.insert(0, 2);
        assert_eq!(cost(&t, 0, &hero), Ok(Some(46)), "(20 + 3) * 2");
    }

    #[test]
    fn load_reads_both_installed_tables() {
        let skills = format!("\u{feff}{HEAD}Prayer\t0\tpal\t1\t1\t\t\t\t\t\t\t\t20\t\n");
        let read = |rel: &str| match rel {
            SKILLS => Ok(skills.as_bytes().to_vec()),
            PLAYERCLASS => Ok(CLASSES.as_bytes().to_vec()),
            _ => Err(format!("no {rel}")),
        };
        let t = SkillRequirementsTable::load(read).unwrap();
        assert_eq!(t.get(0).map(|r| r.class), Ok(Some(3)), "the BOM is stripped before the header");
        assert!(SkillRequirementsTable::load(|rel: &str| Err(format!("no {rel}"))).is_err());
    }
}
