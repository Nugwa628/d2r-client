//! What the window reads from the installed game tables, once when it opens.
//!
//! - Skills: the shared catalogue `d2r_game::skills::Catalogue` (the one the offline host uses), which reads
//!   `skills.txt`, `skilldesc.txt`, `playerclass.txt`, `_profilehd.json` `SkillIconFilenames` and `skills.json`.
//!   The name is its display name and the HUD icon its source icon: the class sheet of the skill's `charclass` and
//!   the `skilldesc` `IconCel` frame. The demo icon assignments of the offline Diablo avatar are not used here.
//! - Classes: `playerclass.txt` `Player Class` in row order with the `Expansion` divider row (empty `Code`) left
//!   out, so the row position is the class id the server sends (ama 0 .. ass 6, then war 7 on the current install).
//!   The shown name is the `ui.json` string whose key is that text ([`Tables::localize_classes`]); HYPOTHESIS for
//!   the key choice (the keys `Amazon` .. `Warlock` are installed with these English values).
//! - Level bounds: `experience.txt`, the class column named by the class's `Player Class` text, rows by their
//!   numeric `Level` value; the `MaxLvl` row is the class's maximum level. Row `L` holds the total experience at
//!   which level `L` ends, so level `L` spans rows `L - 1` .. `L`, and the maximum level has no next level.
//!   STATIC (installed file read 2026-11-27, current install): header `Level, Amazon, Sorceress, Necromancer,
//!   Paladin, Barbarian, Druid, Assassin, Warlock, ExpRatio`; `MaxLvl` 99 for every class; row 0 = 0, row 1 = 500,
//!   row 2 = 1500, row 3 = 3750, row 98 = 3520485254, row 99 = 3837739017. A level 1 character starts at 0 and
//!   reaches level 2 at 500 (row 1), and 3520485254 (row 98) is the experience of level 99, so row 99 is past the
//!   cap and never used.
//! - Belt size: `belts.txt` through the shared `belt_panel::BeltTable` (640x480 block, `numboxes`) and the
//!   equipped belt's `armor.txt` `belt` column. Without a belt the default row
//!   (4 boxes) applies; an equipped code that is not in `armor.txt` gives no size (not drawn above the bottom row).
//!   Only armor rows with type `belt` contribute. The HUD and the belt tooltip use the same lookup.
//! - Skill tree: the shared `skill_tree_panel::SkillTreeTable` of `skills.txt` and `skilldesc.txt`; the tree of a class
//!   is chosen by its `playerclass.txt` `Code` (the class row as above). STATIC (installed files read 2026-11-27):
//!   `Code` ama, sor, nec, pal, bar, (divider), dru, ass, war; `skills.txt` `charclass` uses the same codes, 30 rows
//!   each, 189 rows without a class.
//! - Hand pickers: skills.txt `charclass`, `leftskill`, `rightskill` and `passive` by `*Id`, parsed by the
//!   same reader as the skill command guard. Only native sessions require an explicit right-hand flag.
//! - Resistances: `difficultylevels.txt` through the shared `character_panel::resistance::ResistanceRules`
//!   (`ResistPenalty`, `ResistPenaltyNonExpansion`, `ResistFloor`); read once, a failure leaves the boxes blank.

pub mod shield_tooltip;
pub mod skill_tree_tooltip;
pub mod weapon_speed;

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::classic_tables::TableView;
use d2r_game::skills::{Catalogue, IconRef};
use d2r_ui::advanced_stats_panel::{strings_en, StatDescriptions, ITEMSTATCOST, ITEM_MODIFIERS};
use d2r_ui::assets::Files;
use d2r_ui::belt_panel::BeltTable;
use d2r_ui::character_panel::attack::{AttackDesc, AttackTable};
use d2r_ui::character_panel::resistance::ResistanceRules;
use d2r_ui::item_stat_lines::{SkillNames, StatText, SKILL_STRINGS};
use d2r_ui::skill_tree_panel::SkillTreeTable;
use super::skill_hover_damage::SkillHoverDamageTable;
use crate::portal_pick::MONSTER_STRINGS;
use d2r_assets::monster_catalog::MONSTATS;

pub const PLAYERCLASS: &str = "data/global/excel/playerclass.txt";
pub const EXPERIENCE: &str = "data/global/excel/experience.txt";
pub const BELTS: &str = "data/global/excel/belts.txt";
pub const ARMOR: &str = "data/global/excel/armor.txt";
pub const WEAPONS: &str = "data/global/excel/weapons.txt";
pub const MISC: &str = "data/global/excel/misc.txt";
pub const ITEMTYPES: &str = "data/global/excel/itemtypes.txt";
pub const SKILLS: &str = "data/global/excel/skills.txt";
pub const SKILLDESC: &str = "data/global/excel/skilldesc.txt";
pub const LEVELS: &str = "data/global/excel/levels.txt";
pub const MONLVL: &str = "data/global/excel/monlvl.txt";
pub const LEVEL_STRINGS: &str = "data/local/lng/strings/levels.json";

pub use crate::skill_requirements::SkillRule;
use crate::skill_requirements::skill_rules_of;

/// A skill's display name and HUD icon.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkillArt {
    pub name: String,
    /// None: the catalogue found no source icon (the reason is in `Tables::missing` once per load).
    pub icon: Option<IconRef>,
}

#[derive(Debug, Default)]
pub struct Tables {
    skills: HashMap<u16, SkillArt>,
    /// class id -> (`Player Class` text, shown name)
    classes: Vec<(String, String)>,
    /// class id -> `Code` (skills.txt `charclass`)
    class_codes: Vec<String>,
    skill_tree: Option<SkillTreeTable>,
    skill_hover_damage: SkillHoverDamageTable,
    pub skill_tooltips: skill_tree_tooltip::SkillTooltipText,
    /// Skilldesc.txt tooltip lines (`super::skill_desc`); empty when not read (`missing`).
    pub skill_desc: super::skill_desc::SkillDescTable,
    skill_rules: HashMap<u16, SkillRule>,
    /// skill id -> skilldesc `SkillPage` of its class tree node
    skill_pages: HashMap<u16, u8>,
    /// skill id -> skilldesc `HireableIconCel` (filled only for the hireling skills, STATIC; hireling panel)
    hireling_icons: HashMap<u16, u32>,
    /// skill id -> its skilldesc.txt attack columns (ui `character_panel::attack`): the sheet's row gates.
    attack: AttackTable,
    /// skill id -> skills.json enUS text of its `str alt` key (else `str name`): the sheet's hand caption.
    attack_captions: HashMap<u16, String>,
    /// itemstatcost.txt wording with its item-modifiers.json strings (Advanced Stats rows); None: not read.
    stat_descriptions: Option<StatDescriptions>,
    /// itemstatcost.txt ids with a non-zero `ValShift` (fixed-point raw values; read with the wording).
    shifted_stats: HashSet<u16>,
    /// item-modifiers.json key -> enUS (read once, shared by the stat wording and the item description box).
    item_modifiers: HashMap<String, String>,
    /// classes: itemstatcost.txt descfunc / dgrp wording for the item description box property lines; None: not
    /// read (logged in `missing`; the hover box then draws every decoded stat as `stat <id> <value>`).
    item_stat_text: Option<StatText>,
    /// classes: skill and class names for the skill property lines (default: every skill line unknown).
    item_skill_names: SkillNames,
    /// `Player Class` text -> level -> total experience at the end of that level
    experience: HashMap<String, BTreeMap<u32, u32>>,
    /// `Player Class` text -> `MaxLvl`
    max_level: HashMap<String, u32>,
    belts: Option<BeltTable>,
    /// armor.txt `code` -> `belt` (belts.txt row)
    belt_types: HashMap<String, usize>,
    /// Weapons.txt `code` -> required quiver item code (`aqv` / `cqv`).
    weapon_quivers: HashMap<String, String>,
    /// Base item `code` (`armor.txt` / `weapons.txt` / `misc.txt`) ->
    /// `bodylocs.txt` equipment slots (`body_loc::HEAD..=GLOVES`) inherited from `itemtypes.txt` `BodyLoc1`/`BodyLoc2`.
    item_body_locs: HashMap<String, Vec<u8>>,
    /// Base item `code` -> full `itemtypes.txt` type chain (`type`, `type2`, `Equiv1`, `Equiv2`).
    item_type_chains: HashMap<String, Vec<String>>,
    /// difficultylevels.txt resistance rows; None: not read (logged in `missing`).
    resistance_rules: Option<ResistanceRules>,
    pub shields: shield_tooltip::Shields,
    /// monstats / monlvl / monster names (character sheet tooltips); None: not read (logged in `missing`).
    combat_monsters: Option<super::sheet_tips::CombatMonsters>,
    /// The weapon class and attack speed row and the kick damage row of the item description.
    pub weapon_rows: weapon_speed::WeaponRows,
    /// Installed `levels.txt` `Id` -> localized `levels.json` area name (for Party screen).
    level_names: HashMap<u16, String>,
    pub(super) monster_levels: [HashMap<u16, i32>; 2],
    /// The level entry titles (levels.txt `LevelEntry`, `super::level_banner`).
    level_entries: super::level_banner::EntryTitles,
    /// Tables that could not be read (the values fall back or stay blank; the window still opens).
    pub missing: Vec<String>,
}

impl Tables {
    /// Both wording readers and the fixed-point flags must use the same stat numbering.
    fn load_stat_text(&mut self, view: TableView<'_>, installed: impl FnOnce() -> Result<Vec<u8>, String>) {
        let adv_by_id = std::env::var("D2R_ADV_STATS_PARSE").map_or(true, |v| v.trim() != "0");
        let table = match view.itemstatcost(installed) {
            Ok(table) => table,
            Err(e) => {
                self.missing.push(format!("{ITEMSTATCOST}: {e}"));
                self.missing.push(format!("item property lines ({ITEMSTATCOST}): {e}"));
                return;
            }
        };
        let isc = String::from_utf8_lossy(&table);
        let read = || -> Result<_, String> {
            let shifted = shifted_stats_of(&Tsv::parse(isc.as_bytes())).ok_or_else(|| "no `*ID` / `ValShift` column".to_owned())?;
            let descs = if adv_by_id {
                StatDescriptions::parse_by_id(&isc, &self.item_modifiers)?
            } else {
                StatDescriptions::parse(&isc, &self.item_modifiers)?
            };
            Ok((descs, shifted))
        };
        match read() {
            Ok((d, shifted)) => (self.stat_descriptions, self.shifted_stats) = (Some(d), shifted),
            Err(e) => self.missing.push(format!("{ITEMSTATCOST}: {e}")),
        }
        match StatText::parse(&isc, &self.item_modifiers) {
            Ok(s) => self.item_stat_text = Some(s),
            Err(e) => self.missing.push(format!("item property lines ({ITEMSTATCOST}): {e}")),
        }
    }

    pub fn load(files: &dyn Files) -> Self {
        let mut t = Self::default();
        let read = |rel: &str| files.read(rel);
        match Catalogue::load(&read) {
            Ok(c) => t.skills = skills_of(&c),
            Err(e) => t.missing.push(format!("skill catalogue: {e}")),
        }
        match files.read(PLAYERCLASS) {
            Ok(b) => {
                let rows = Tsv::parse(&b);
                t.classes = classes_of(&rows);
                t.class_codes = class_codes_of(&rows);
            }
            Err(e) => t.missing.push(format!("{PLAYERCLASS}: {e}")),
        }
        match files.read(EXPERIENCE) {
            Ok(b) => (t.experience, t.max_level) = experience_of(&Tsv::parse(&b)),
            Err(e) => t.missing.push(format!("{EXPERIENCE}: {e}")),
        }
        match files.read(BELTS).map(|b| BeltTable::parse(&String::from_utf8_lossy(&b))) {
            Ok(Ok(table)) => t.belts = Some(table),
            Ok(Err(e)) | Err(e) => t.missing.push(format!("{BELTS}: {e}")),
        }
        let armor_bytes = files.read(ARMOR);
        match &armor_bytes {
            Ok(b) => t.belt_types = belt_types_of(&Tsv::parse(b)),
            Err(e) => t.missing.push(format!("{ARMOR}: {e}")),
        }
        let weapons_bytes = files.read(WEAPONS);
        match &weapons_bytes {
            Ok(b) => t.weapon_quivers = weapon_quivers_of(&Tsv::parse(b)),
            Err(e) => t.missing.push(format!("{WEAPONS}: {e}")),
        }
        if let Ok(it_bytes) = files.read(ITEMTYPES) {
            let misc_bytes = files.read(MISC).ok();
            let it_tsv = Tsv::parse(&it_bytes);
            let a_tsv = armor_bytes.as_deref().ok().map(Tsv::parse);
            let w_tsv = weapons_bytes.as_deref().ok().map(Tsv::parse);
            let m_tsv = misc_bytes.as_deref().map(Tsv::parse);
            t.item_body_locs = item_body_locs_of(&it_tsv, a_tsv.as_ref(), w_tsv.as_ref(), m_tsv.as_ref());
            t.item_type_chains = item_type_chains_of(&it_tsv, a_tsv.as_ref(), w_tsv.as_ref(), m_tsv.as_ref());
        }
        match shield_tooltip::Shields::load(files) {
            Ok(shields) => t.shields = shields,
            Err(e) => t.missing.push(format!("shield tooltip tables: {e}")),
        }
        match weapon_speed::WeaponRows::load(files) {
            Ok(rows) => t.weapon_rows = rows,
            Err(e) => t.missing.push(format!("weapon speed tooltip tables: {e}")),
        }
        match ResistanceRules::load(|p| files.read(p)) {
            Ok(r) => t.resistance_rules = Some(r),
            Err(e) => t.missing.push(format!("resistance rules: {e}")),
        }
        let text = |rel: &str| files.read(rel).map(|b| String::from_utf8_lossy(&b).into_owned());
        match (files.read(MONSTATS), files.read(MONLVL), text(MONSTER_STRINGS).and_then(|s| strings_en(&s))) {
            (Ok(monstats), Ok(monlvl), Ok(mut names)) => {
                overlay_namespaced_strings(&mut names, files);
                t.combat_monsters = Some(super::sheet_tips::CombatMonsters::new(&monstats, &monlvl, names));
            }
            (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => t.missing.push(format!("character sheet monsters: {e}")),
        }
        let skills_txt = text(SKILLS);
        if let Ok(s) = &skills_txt {
            t.skill_rules = skill_rules_of(s.trim_start_matches('\u{feff}'));
        }
        match (skills_txt, text(SKILLDESC)) {
            (Ok(skills), Ok(desc)) => {
                t.hireling_icons = hireling_icons_of(&Tsv::parse(skills.as_bytes()), &Tsv::parse(desc.as_bytes()));
                use d2r_game::skills::Tsv as SkillTsv;
                let skill_rows = SkillTsv::parse(skills.as_bytes());
                let desc_rows = SkillTsv::parse(desc.as_bytes());
                t.skill_hover_damage = SkillHoverDamageTable::parse(&skill_rows, &desc_rows);
                t.skill_tooltips.read_keys(&skill_rows, &desc_rows);
                match AttackTable::parse(&skills, &desc) {
                    Ok(a) => t.attack = a,
                    Err(e) => t.missing.push(format!("attack rows: {e}")),
                }
                match SkillTreeTable::parse(&skills, &desc) {
                    Ok(table) => {
                        t.skill_pages = table.nodes.iter().map(|n| (n.skill_id, n.page)).collect();
                        t.skill_tree = Some(table);
                    }
                    Err(e) => t.missing.push(format!("skill tree: {e}")),
                }
            }
            (Err(e), _) | (_, Err(e)) => t.missing.push(format!("skill tree tables: {e}")),
        }
        // The skilldesc tooltip tables (skills, skilldesc, missiles, skills.json, ui.json).
        match super::skill_desc::SkillDescTable::load(files) {
            Ok(table) => t.skill_desc = table,
            Err(e) => t.missing.push(format!("skill tooltips: {e}")),
        }
        // The hand captions; without the strings the sheet falls back to the skill name.
        match text(SKILL_STRINGS).and_then(|s| strings_en(&s)) {
            Ok(mut strings) => {
                overlay_namespaced_strings(&mut strings, files);
                t.attack_captions = captions_of(&t.attack, &strings);
                t.skill_tooltips.set_strings(strings);
            }
            Err(e) => t.missing.push(format!("{SKILL_STRINGS}: {e}")),
        }
        let mut mods = match text(ITEM_MODIFIERS).and_then(|s| strings_en(&s)) {
            Ok(strings) => strings,
            Err(e) => {
                t.missing.push(format!("{ITEM_MODIFIERS}: {e}"));
                HashMap::new()
            }
        };
        overlay_namespaced_strings(&mut mods, files);
        t.item_modifiers = mods;
        if !t.item_modifiers.is_empty() {
            t.load_stat_text(TableView::current(), || files.read(ITEMSTATCOST));
        }
        match SkillNames::load_from_files(files) {
            Ok(n) => t.item_skill_names = n,
            Err(e) => t.missing.push(format!("item skill names: {e}")),
        }
        let levels = files.read(LEVELS).map(|b| Tsv::parse(&b));
        if let Ok(levels) = &levels {
            t.monster_levels = ["MonLvlEx(N)", "MonLvlEx(H)"].map(|column| {
                level_keys_of(levels, column).into_iter().filter_map(|(id, value)| {
                    Some((id, value.parse::<i32>().ok().filter(|&level| level > 0)?))
                }).collect()
            });
        }
        match (levels, text(LEVEL_STRINGS).and_then(|s| strings_en(&s))) {
            (Ok(levels), Ok(mut strings)) => {
                overlay_namespaced_strings(&mut strings, files);
                t.level_names = level_names_of(&levels, &strings);
                let den_hack = text(super::level_banner::LAYOUT_PATH).ok().and_then(|l| super::level_banner::den_hack_of(&l));
                t.level_entries = super::level_banner::EntryTitles::new(level_keys_of(&levels, "LevelEntry"), &strings, den_hack.as_deref());
            }
            (Err(e), _) | (_, Err(e)) => t.missing.push(format!("level names ({LEVELS}): {e}")),
        }
        t
    }

    /// The installed itemstatcost wording (Advanced Stats rows); None: not read (logged in `missing`).
    pub fn stat_descriptions(&self) -> Option<&StatDescriptions> {
        self.stat_descriptions.as_ref()
    }

    pub(crate) fn combat_monsters(&self) -> Option<&super::sheet_tips::CombatMonsters> {
        self.combat_monsters.as_ref()
    }

    /// `playerclass.txt` `Player Class` of a class id (not localized).
    pub fn class_key(&self, class: u8) -> Option<&str> {
        self.classes.get(usize::from(class)).map(|(key, _)| key.as_str())
    }

    /// The installed resistance rules (character sheet); None: not read (logged in `missing`).
    pub fn resistance_rules(&self) -> Option<&ResistanceRules> {
        self.resistance_rules.as_ref()
    }

    /// Equipment `body_loc` slots (1..=10) this base item code can equip into,
    /// resolved from `itemtypes.txt` + `armor.txt` / `weapons.txt` / `misc.txt`.
    pub fn equip_body_locs(&self, code: &str) -> &[u8] {
        self.item_body_locs.get(code.trim()).map_or(&[], Vec::as_slice)
    }

    /// Full `itemtypes.txt` type chain for `code` (itself plus `Equiv1`/`Equiv2` ancestors).
    pub fn item_types(&self, code: &str) -> Option<&[String]> {
        self.item_type_chains.get(code.trim()).map(Vec::as_slice)
    }

    // Ungated for the bin tests (d2r_client_core split: cfg(test) is per crate).
    #[doc(hidden)]
    pub fn insert_equip_body_locs_for_test(&mut self, code: &str, locs: Vec<u8>) {
        self.item_body_locs.insert(code.to_string(), locs);
    }

    #[doc(hidden)]
    pub fn insert_item_types_for_test(&mut self, code: &str, chain: Vec<String>) {
        self.item_type_chains.insert(code.to_string(), chain);
    }

    /// The stat's raw value is fixed point (itemstatcost `ValShift` above 0).
    pub fn stat_is_shifted(&self, id: u16) -> bool {
        self.shifted_stats.contains(&id)
    }

    /// classes: the item property wording; None: not read (logged in `missing`).
    pub fn item_stat_text(&self) -> Option<&StatText> {
        self.item_stat_text.as_ref()
    }

    /// classes: the skill and class names of the item skill property lines.
    pub fn item_skill_names(&self) -> &SkillNames {
        &self.item_skill_names
    }

    /// The enUS text of an item-modifiers.json key.
    pub fn item_modifier(&self, key: &str) -> Option<String> {
        self.item_modifiers.get(key).cloned()
    }

    /// The class's `Code` (the skills.txt `charclass` of its skills).
    pub fn class_code(&self, class: u8) -> Option<&str> {
        self.class_codes.get(usize::from(class)).map(String::as_str)
    }

    /// Installed localized area name for a `levels.txt` `Id` (from `levels.json`).
    pub fn level_name(&self, id: u16) -> Option<&str> {
        self.level_names.get(&id).map(String::as_str)
    }

    /// The installed level entry titles ("Entering The Blood Moor").
    pub fn level_entries(&self) -> &super::level_banner::EntryTitles {
        &self.level_entries
    }

    pub(crate) fn skill_hover_damage(&self) -> &SkillHoverDamageTable {
        &self.skill_hover_damage
    }

    pub fn skill_tree(&self) -> Option<&SkillTreeTable> {
        self.skill_tree.as_ref()
    }

    pub fn skill_rule(&self, id: u16) -> Option<&SkillRule> {
        self.skill_rules.get(&id)
    }

    /// The skilldesc `SkillPage` of a class skill's tree node.
    pub fn skill_page(&self, id: u16) -> Option<u8> {
        self.skill_pages.get(&id).copied()
    }

    /// The installed `HireableIconCel` of a hireling skill (the `HrSkillIcon` frame, ui `hireling_panel`
    /// HYPOTHESIS); None: an empty cell or no skilldesc row.
    pub fn hireling_icon(&self, id: u16) -> Option<u32> {
        self.hireling_icons.get(&id).copied()
    }

    #[doc(hidden)]
    pub fn load_stat_text_for_test(&mut self, isc: &str, strings: HashMap<String, String>) {
        self.item_modifiers = strings;
        self.load_stat_text(TableView::Classic, || Ok(isc.as_bytes().to_vec()));
    }

    /// Replace the class names by their installed UI strings (`Assets::strings`, `Key` -> `enUS`).
    pub fn localize_classes(&mut self, strings: &HashMap<String, String>) {
        for (key, shown) in &mut self.classes {
            if let Some(s) = strings.get(key.as_str()) {
                shown.clone_from(s);
            }
        }
    }

    pub fn skill(&self, id: u16) -> Option<&SkillArt> {
        self.skills.get(&id)
    }

    /// The installed name of a skill id, else `Skill <id>`.
    pub fn skill_name(&self, id: u16) -> String {
        self.skills.get(&id).map(|s| s.name.clone()).unwrap_or_else(|| format!("Skill {id}"))
    }

    /// The skill's skilldesc.txt attack columns (`character_panel::attack`); None: no row (the gates stay unknown).
    pub fn attack(&self, id: u16) -> Option<&AttackDesc> {
        self.attack.get(id)
    }

    /// The character sheet caption of a skill block: the installed text of `AttackDesc::title_key` (`str alt`, else
    /// `str name`; case as installed, classic upper-casing UNRESOLVED for D2R). None: no row or no string.
    pub fn attack_caption(&self, id: u16) -> Option<&str> {
        self.attack_captions.get(&id).map(String::as_str)
    }

    pub fn class_table_name(&self, class: u8) -> Option<&str> {
        self.classes.get(usize::from(class)).map(|(key, _)| key.as_str())
    }

    pub fn class_name(&self, class: u8) -> Option<&str> {
        self.classes.get(usize::from(class)).map(|(_, shown)| shown.as_str())
    }

    /// Total experience at the start of `level` and of the next level; None at the maximum level or without data.
    pub fn level_bounds(&self, class: u8, level: u32) -> Option<[u32; 2]> {
        let (key, _) = self.classes.get(usize::from(class))?;
        if level == 0 || self.max_level.get(key).is_some_and(|&max| level >= max) {
            return None;
        }
        let rows = self.experience.get(key)?;
        let start = if level == 1 { 0 } else { *rows.get(&(level - 1))? };
        let next = *rows.get(&level)?;
        (next > start).then_some([start, next])
    }

    /// Whether `level` is at or above the class's experience.txt `MaxLvl` (99 installed).
    pub fn at_max_level(&self, class: u8, level: u32) -> bool {
        self.classes.get(usize::from(class)).is_some_and(|(key, _)| self.max_level.get(key).is_some_and(|&max| level >= max))
    }

    /// Box count of the belt: `None` = no belt equipped (the default row), `Some(code)` = the equipped belt's base
    /// code. None when the tables do not give a size.
    pub fn belt_boxes(&self, equipped: Option<&str>) -> Option<u8> {
        let table = self.belts.as_ref()?;
        let belt_type = match equipped {
            None => None,
            Some(code) => Some(*self.belt_types.get(code.trim())?),
        };
        Some(table.boxes(belt_type)).filter(|&b| b > 0)
    }

    /// The equipped belt's extra slots above the default row, for the item description.
    pub fn belt_bonus_slots(&self, code: &str) -> Option<u8> {
        self.belt_boxes(Some(code))?.checked_sub(self.belt_boxes(None)?).filter(|&extra| extra > 0)
    }

    /// Installed weapons.txt `quiver` item code (`"aqv"` for bows, `"cqv"` for crossbows).
    pub fn weapon_quiver(&self, code: &str) -> Option<&str> {
        self.weapon_quivers.get(code.trim()).map(String::as_str)
    }
}

pub(super) fn overlay_namespaced_strings(dst: &mut HashMap<String, String>, files: &dyn Files) {
    let mut paths = files.namespaced_strings();
    paths.sort_unstable_by_key(|p| p.replace('\\', "/").to_ascii_lowercase());
    paths.dedup();
    for rel in &paths {
        if let Ok(bytes) = files.read(rel) {
            d2r_assets::item_catalog::insert_namespaced_strings(
                dst,
                rel,
                &bytes,
                d2r_assets::item_catalog::DEFAULT_LANGUAGE,
            );
        }
    }
}

/// skill id -> the enUS text of its attack title key (`AttackDesc::title_key`).
fn captions_of(attack: &AttackTable, strings: &HashMap<String, String>) -> HashMap<u16, String> {
    attack.skills.iter().filter_map(|(&id, d)| Some((id, strings.get(d.title_key()?)?.clone()))).collect()
}

fn skills_of(c: &Catalogue) -> HashMap<u16, SkillArt> {
    let mut out = HashMap::new();
    for s in &c.skills {
        out.entry(s.id).or_insert_with(|| SkillArt { name: c.display_name(s), icon: c.source_icon(s).ok() });
    }
    out
}

fn classes_of(t: &Tsv) -> Vec<(String, String)> {
    let (Some(name), Some(code)) = (t.col("Player Class"), t.col("Code")) else { return Vec::new() };
    t.rows
        .iter()
        .filter(|r| r.get(code).is_some_and(|c| !c.trim().is_empty()))
        .filter_map(|r| r.get(name).map(|n| (n.clone(), n.clone())))
        .collect()
}

/// skills.txt `*Id` -> the `HireableIconCel` of its `skilldesc` row in skilldesc.txt; rows with an empty cell are left
/// out (the column is filled only for the hireling skills, STATIC).
fn hireling_icons_of(skills: &Tsv, desc: &Tsv) -> HashMap<u16, u32> {
    let (Some(id), Some(sd), Some(key), Some(cel)) = (skills.col("*Id"), skills.col("skilldesc"), desc.col("skilldesc"), desc.col("HireableIconCel")) else {
        return HashMap::new();
    };
    let cell = |r: &Vec<String>, i: usize| r.get(i).map(|v| v.trim().to_owned()).unwrap_or_default();
    let cels: HashMap<String, u32> =
        desc.rows.iter().filter_map(|r| Some((cell(r, key), cell(r, cel).parse().ok()?))).filter(|(k, _)| !k.is_empty()).collect();
    skills.rows.iter().filter_map(|r| Some((cell(r, id).parse::<u16>().ok()?, *cels.get(&cell(r, sd))?))).collect()
}

/// itemstatcost.txt ids (`*ID`) whose `ValShift` is set and not 0; None without those columns.
fn shifted_stats_of(t: &Tsv) -> Option<HashSet<u16>> {
    let (id, shift) = (t.col("*ID")?, t.col("ValShift")?);
    let cell = |r: &Vec<String>, i: usize| r.get(i).map(|v| v.trim().to_owned()).unwrap_or_default();
    Some(
        t.rows
            .iter()
            .filter(|r| !matches!(cell(r, shift).as_str(), "" | "0"))
            .filter_map(|r| cell(r, id).parse().ok())
            .collect(),
    )
}

fn class_codes_of(t: &Tsv) -> Vec<String> {
    let Some(code) = t.col("Code") else { return Vec::new() };
    t.rows.iter().filter_map(|r| r.get(code).map(|c| c.trim().to_owned())).filter(|c| !c.is_empty()).collect()
}

type Experience = (HashMap<String, BTreeMap<u32, u32>>, HashMap<String, u32>);

fn experience_of(t: &Tsv) -> Experience {
    let (mut rows_out, mut max_out): Experience = Default::default();
    let Some(level_col) = t.col("Level") else { return (rows_out, max_out) };
    for row in &t.rows {
        let key = row.get(level_col).map(|v| v.trim()).unwrap_or_default();
        let level = key.parse::<u32>().ok();
        let is_max = key.eq_ignore_ascii_case("MaxLvl");
        if level.is_none() && !is_max {
            continue;
        }
        for (i, head) in t.header.iter().enumerate() {
            let Some(v) = row.get(i).and_then(|v| v.trim().parse::<u32>().ok()).filter(|_| i != level_col) else { continue };
            match level {
                Some(l) => {
                    rows_out.entry(head.clone()).or_default().insert(l, v);
                }
                None => {
                    max_out.insert(head.clone(), v);
                }
            }
        }
    }
    (rows_out, max_out)
}

fn belt_types_of(t: &Tsv) -> HashMap<String, usize> {
    let (Some(code), Some(belt), Some(ty)) = (t.col("code"), t.col("belt"), t.col("type")) else { return HashMap::new() };
    t.rows
        .iter()
        .filter(|r| r.get(ty).is_some_and(|value| value.trim() == "belt"))
        .filter_map(|r| Some((r.get(code)?.trim().to_owned(), r.get(belt)?.trim().parse::<usize>().ok()?)))
        .filter(|(c, _)| !c.is_empty())
        .collect()
}

/// weapons.txt `code` -> `quiver` (`aqv` for bows, `cqv` for crossbows; falls back to `type` `bow`/`abow`/`xbow`
/// if `quiver` is absent).
fn weapon_quivers_of(t: &Tsv) -> HashMap<String, String> {
    let Some(code) = t.col("code") else { return HashMap::new() };
    let quiver = t.col("quiver");
    let ty = t.col("type");
    t.rows
        .iter()
        .filter_map(|r| {
            let c = r.get(code)?.trim();
            if c.is_empty() {
                return None;
            }
            let q = quiver
                .and_then(|col| r.get(col))
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    match ty.and_then(|col| r.get(col)).map(|v| v.trim()) {
                        Some("bow" | "abow") => Some("aqv"),
                        Some("xbow") => Some("cqv"),
                        _ => None,
                    }
                })?;
            Some((c.to_owned(), q.to_owned()))
        })
        .collect()
}

/// Map `itemtypes.txt` `BodyLoc1`/`BodyLoc2` strings to `d2r_ui::inventory::body_loc`
/// rows (`HEAD..=GLOVES`), resolving `Equiv1`/`Equiv2` inheritance, then map every `armor.txt` / `weapons.txt` /
/// `misc.txt` row `code` -> equippable body_locs.
fn item_body_locs_of(
    itemtypes: &Tsv,
    armor: Option<&Tsv>,
    weapons: Option<&Tsv>,
    misc: Option<&Tsv>,
) -> HashMap<String, Vec<u8>> {
    use d2r_ui::inventory::body_loc;
    let map_loc = |s: &str| -> Option<u8> {
        match s.trim().to_ascii_lowercase().as_str() {
            "head" => Some(body_loc::HEAD),
            "neck" => Some(body_loc::NECK),
            "tors" => Some(body_loc::TORSO),
            "rarm" => Some(body_loc::RIGHT_ARM),
            "larm" => Some(body_loc::LEFT_ARM),
            "rrin" => Some(body_loc::RIGHT_RING),
            "lrin" => Some(body_loc::LEFT_RING),
            "belt" => Some(body_loc::BELT),
            "feet" => Some(body_loc::FEET),
            "glov" => Some(body_loc::GLOVES),
            _ => None,
        }
    };
    let Some(code_c) = itemtypes.col("Code") else { return HashMap::new() };
    let eq1_c = itemtypes.col("Equiv1");
    let eq2_c = itemtypes.col("Equiv2");
    let b1_c = itemtypes.col("BodyLoc1");
    let b2_c = itemtypes.col("BodyLoc2");
    let mut type_info: HashMap<String, (Vec<u8>, Vec<String>)> = HashMap::new();
    for r in &itemtypes.rows {
        let Some(c) = r.get(code_c).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
        let mut locs = Vec::new();
        for bc in [b1_c, b2_c].into_iter().flatten() {
            if let Some(loc) = r.get(bc).and_then(|v| map_loc(v)) && !locs.contains(&loc) {
                locs.push(loc);
            }
        }
        let mut equivs = Vec::new();
        for ec in [eq1_c, eq2_c].into_iter().flatten() {
            if let Some(eq) = r.get(ec).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                equivs.push(eq.to_owned());
            }
        }
        type_info.insert(c.to_owned(), (locs, equivs));
    }
    let resolve_type = |start: &str| -> Vec<u8> {
        let mut out = Vec::new();
        let mut stack = vec![start.to_owned()];
        let mut seen = HashSet::new();
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if let Some((locs, equivs)) = type_info.get(&cur) {
                for &loc in locs {
                    if !out.contains(&loc) {
                        out.push(loc);
                    }
                }
                for eq in equivs {
                    stack.push(eq.clone());
                }
            }
        }
        out
    };
    let mut out = HashMap::new();
    for table in [armor, weapons, misc].into_iter().flatten() {
        let (Some(cc), Some(tc)) = (table.col("code"), table.col("type")) else { continue };
        for r in &table.rows {
            let Some(code) = r.get(cc).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
            let Some(ty) = r.get(tc).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
            let locs = resolve_type(ty);
            if !locs.is_empty() {
                out.insert(code.to_owned(), locs);
            }
        }
    }
    out
}

fn item_type_chains_of(
    itemtypes: &Tsv,
    armor: Option<&Tsv>,
    weapons: Option<&Tsv>,
    misc: Option<&Tsv>,
) -> HashMap<String, Vec<String>> {
    let Some(code_c) = itemtypes.col("Code") else { return HashMap::new() };
    let eq1_c = itemtypes.col("Equiv1");
    let eq2_c = itemtypes.col("Equiv2");
    let mut equivs_map: HashMap<String, Vec<String>> = HashMap::new();
    for r in &itemtypes.rows {
        let Some(c) = r.get(code_c).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
        let mut equivs = Vec::new();
        for ec in [eq1_c, eq2_c].into_iter().flatten() {
            if let Some(eq) = r.get(ec).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                equivs.push(eq.to_owned());
            }
        }
        equivs_map.insert(c.to_owned(), equivs);
    }
    let resolve = |starts: &[&str]| -> Vec<String> {
        let mut chain = Vec::new();
        let mut stack: Vec<String> = starts.iter().map(|s| (*s).to_owned()).collect();
        let mut seen = HashSet::new();
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            chain.push(cur.clone());
            if let Some(equivs) = equivs_map.get(&cur) {
                for eq in equivs {
                    stack.push(eq.clone());
                }
            }
        }
        chain
    };
    let mut out = HashMap::new();
    for table in [armor, weapons, misc].into_iter().flatten() {
        let (Some(cc), Some(tc)) = (table.col("code"), table.col("type")) else { continue };
        let t2c = table.col("type2");
        for r in &table.rows {
            let Some(code) = r.get(cc).map(|v| v.trim()).filter(|v| !v.is_empty()) else { continue };
            let mut starts = Vec::new();
            if let Some(ty) = r.get(tc).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                starts.push(ty);
            }
            if let Some(ty2) = t2c.and_then(|c| r.get(c)).map(|v| v.trim()).filter(|v| !v.is_empty()) {
                starts.push(ty2);
            }
            if !starts.is_empty() {
                out.insert(code.to_owned(), resolve(&starts));
            }
        }
    }
    out
}

/// The (`Id`, key) pairs of a levels.txt string key column.
fn level_keys_of(t: &Tsv, column: &str) -> Vec<(u16, String)> {
    let (Some(id_col), Some(key_col)) = (t.col("Id"), t.col(column)) else { return Vec::new() };
    t.rows
        .iter()
        .filter_map(|r| Some((r.get(id_col)?.trim().parse::<u16>().ok()?, r.get(key_col)?.trim().to_owned())))
        .collect()
}

fn level_names_of(t: &Tsv, strings: &HashMap<String, String>) -> HashMap<u16, String> {
    let (Some(id_col), Some(name_col)) = (t.col("Id"), t.col("LevelName")) else { return HashMap::new() };
    t.rows
        .iter()
        .filter_map(|r| {
            let id = r.get(id_col)?.trim().parse::<u16>().ok().filter(|&id| id > 0)?;
            let key = r.get(name_col)?.trim();
            if key.is_empty() {
                return None;
            }
            let text = strings.get(key).cloned().unwrap_or_else(|| key.to_owned());
            Some((id, text))
        })
        .collect()
}

/// A tab-separated table with a header row.
struct Tsv {
    header: Vec<String>,
    rows: Vec<Vec<String>>,
}

impl Tsv {
    fn parse(bytes: &[u8]) -> Self {
        let text = String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes)).into_owned();
        let mut lines = text.lines().map(|l| l.split('\t').map(str::to_owned).collect::<Vec<_>>());
        let header = lines.next().unwrap_or_default();
        let rows = lines.filter(|r| r.iter().any(|v| !v.is_empty())).collect();
        Self { header, rows }
    }

    fn col(&self, name: &str) -> Option<usize> {
        self.header.iter().position(|h| h.eq_ignore_ascii_case(name))
    }
}

#[cfg(test)]
impl Tables {
    /// The attack rows and hand captions from table text (model tests).
    pub(super) fn with_attack(mut self, skills_txt: &str, skilldesc_txt: &str, strings: &HashMap<String, String>) -> Self {
        self.attack = AttackTable::parse(skills_txt, skilldesc_txt).unwrap();
        self.attack_captions = captions_of(&self.attack, strings);
        self
    }
}

// Ungated for the bin tests (d2r_client_core split: cfg(test) is per crate).
#[doc(hidden)]
pub fn sample() -> Tables {
    let mut t = Tables::default();
    t.skills.insert(0, SkillArt { name: "Attack".into(), icon: None });
    t.skills.insert(
        36,
        SkillArt {
            name: "Fire Bolt".into(),
            icon: Some(IconRef { sheet: "data/hd/global/ui/spells/sorceress/soskillicon.sprite".into(), frame: 2, source: d2r_game::skills::IconSource::Source }),
        },
    );
    let classes = Tsv::parse(b"Player Class\tCode\nAmazon\tama\nSorceress\tsor\nExpansion\t\nDruid\tdru\n");
    t.classes = classes_of(&classes);
    t.class_codes = class_codes_of(&classes);
    // The installed values of rows 0..3 and 98..99 (module note), MaxLvl lowered to 4 to test the cap.
    (t.experience, t.max_level) = experience_of(&Tsv::parse(
        b"Level\tAmazon\tSorceress\tExpRatio\r\nMaxLvl\t4\t4\t10\r\n0\t0\t0\t1024\r\n1\t500\t500\t1024\r\n2\t1500\t1500\t1024\r\n3\t3750\t3750\t1024\r\n98\t3520485254\t3520485254\t6\r\n99\t3837739017\t3837739017\t5\r\n",
    ));
    t.belts = BeltTable::parse("name\tnumboxes\nbelt\t12\nsash\t8\ndefault\t4\ngirdle\t16\nExpansion\t\nbelt2\t12\n").ok();
    t.belt_types = belt_types_of(&Tsv::parse(
        b"name\tcode\tbelt\ttype\nSash\tlbl\t1\tbelt\nBelt\tmbl\t0\tbelt\nPlated Belt\thbl\t3\tbelt\nCap\tcap\t0\thel\n",
    ));
    t.weapon_quivers = weapon_quivers_of(&Tsv::parse(
        b"name\tcode\ttype\tquiver\nShort Bow\tsbw\tbow\taqv\nGrand Matron Bow\tamc\tabow\taqv\nLight Crossbow\tlxb\txbow\tcqv\nShort Sword\tssd\tswor\t\n",
    ));
    // The installed rule values of these rows (module note); the icons are test values.
    t.skill_rules = skill_rules_of(
        "skill\t*Id\tcharclass\tleftskill\tpassive\nAttack\t0\t\t1\t\nFire Bolt\t36\tsor\t1\t\nWarmth\t37\tsor\t0\t1\nTeleport\t54\tsor\t0\t\nScroll of Identify\t217\t\t0\t\n",
    );
    t.skill_pages = HashMap::from([(36, 1), (37, 1), (54, 2)]);
    // Installed itemstatcost rows 0 strength, 7 maxhp (ValShift 8), 105 item_fastercastrate and 216 item_hp_perlevel
    // (ValShift 8), all descfunc 19, with their installed item-modifiers strings; row 99 keeps descfunc 19 but its key
    // is replaced by a missing one (test value). Every other row is blank.
    t.item_modifiers = HashMap::from([
        ("ModStr1a".to_owned(), "%+d to Strength".to_owned()),
        ("ModStr1u".to_owned(), "%+d to Life".to_owned()),
        ("ModStr4v".to_owned(), "%+d%% Faster Cast Rate".to_owned()),
    ]);
    let mut isc = String::from("Stat\t*ID\tdescfunc\tdescpriority\tdescstrpos\tdescstrneg\tValShift\n");
    for id in 0..=216u16 {
        let (name, func, key, shift) = match id {
            0 => ("strength", "19", "ModStr1a", ""),
            7 => ("maxhp", "19", "ModStr1u", "8"),
            99 => ("item_fastergethitrate", "19", "NoSuchKey", ""),
            105 => ("item_fastercastrate", "19", "ModStr4v", ""),
            216 => ("item_hp_perlevel", "19", "ModStr1u", "8"),
            _ => ("unused", "", "", ""),
        };
        isc.push_str(&format!("{name}\t{id}\t{func}\t\t{key}\t{key}\t{shift}\n"));
    }
    t.stat_descriptions = StatDescriptions::parse(&isc, &t.item_modifiers).ok();
    // difficultylevels.txt: the installed resistance columns (host 3.3.93847), the other columns left out.
    t.resistance_rules = ResistanceRules::parse(
        "Name\tResistPenalty\tResistPenaltyNonExpansion\tResistFloor\nNormal\t0\t0\t-100\nNightmare\t-40\t-20\t-100\nHell\t-100\t-50\t-100\n",
    )
    .ok();
    t.shifted_stats = shifted_stats_of(&Tsv::parse(isc.as_bytes())).unwrap_or_default();
    for (id, name) in [(37, "Warmth"), (54, "Teleport"), (217, "Scroll of Identify")] {
        let icon = IconRef { sheet: format!("test/icons/{id}"), frame: 0, source: d2r_game::skills::IconSource::Source };
        t.skills.insert(id, SkillArt { name: name.into(), icon: Some(icon) });
    }
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_catalog_wording_and_shift_flags_share_compiled_ids() {
        let compiled = "Stat\t*ID\tValShift\tSave Param Bits\top\tdescpriority\tdescfunc\tdescstrpos\tdescstrneg\tdescstr2\tdgrp\tdgrpfunc\tdgrpstrpos\tdgrpstrneg\tdgrpstr2\n\
            test_stat\t0\t8\t0\t\t12\t19\tTestKey\t\t\t\t\t\t\t\n";
        let mut t = Tables::default();
        t.item_modifiers.insert("TestKey".into(), "Sample %d".into());
        t.load_stat_text(TableView::D2r(Ok(compiled)), || panic!("native presentation read raw comment IDs"));
        assert!(t.missing.is_empty(), "{:?}", t.missing);
        assert!(t.stat_is_shifted(0));
        assert_eq!(t.stat_descriptions().unwrap().get(0).unwrap().pos.as_deref(), Some("Sample %d"));
        assert_eq!(t.item_stat_text().unwrap().get(0).unwrap().stat, "test_stat");

        let mut missing = Tables::default();
        missing.load_stat_text(TableView::D2r(Err("invalid native columns")), || panic!("raw fallback"));
        assert!(missing.stat_descriptions().is_none() && missing.item_stat_text().is_none());
        assert!(!missing.stat_is_shifted(0));
        assert!(missing.missing.iter().any(|e| e.contains("invalid native columns")));
    }

    #[test]
    fn classes_skip_the_divider_and_take_the_installed_strings() {
        let mut t = sample();
        assert_eq!((t.class_name(1), t.class_name(2), t.class_name(3)), (Some("Sorceress"), Some("Druid"), None));
        assert_eq!((t.class_code(0), t.class_code(2), t.class_code(3)), (Some("ama"), Some("dru"), None));
        t.localize_classes(&HashMap::from([("Sorceress".to_owned(), "Zauberin".to_owned())]));
        assert_eq!(t.class_name(1), Some("Zauberin"));
    }

    #[test]
    fn level_bounds_span_the_previous_and_own_row_and_stop_at_the_cap() {
        let t = sample();
        assert_eq!(t.level_bounds(1, 1), Some([0, 500]));
        assert_eq!(t.level_bounds(1, 2), Some([500, 1500]));
        assert_eq!(t.level_bounds(1, 3), Some([1500, 3750]));
        assert_eq!(t.level_bounds(1, 4), None, "MaxLvl: no next level");
        assert!(t.at_max_level(1, 4) && !t.at_max_level(1, 3) && !t.at_max_level(2, 4), "move (Round 68)");
        assert_eq!(t.level_bounds(1, 0), None);
        assert_eq!(t.level_bounds(2, 1), None, "no Druid column in the sample");
        // the localized name does not change which column is read
        let mut t = t;
        t.localize_classes(&HashMap::from([("Sorceress".to_owned(), "Zauberin".to_owned())]));
        assert_eq!(t.level_bounds(1, 2), Some([500, 1500]));
    }

    #[test]
    fn belt_boxes_follow_the_equipped_belt_row() {
        let t = sample();
        assert_eq!(t.belt_boxes(None), Some(4), "no belt: the default row");
        assert_eq!(t.belt_boxes(Some("lbl")), Some(8));
        assert_eq!(t.belt_boxes(Some("mbl")), Some(12));
        assert_eq!(t.belt_boxes(Some("hbl")), Some(16));
        assert_eq!(["lbl", "mbl", "hbl", "cap", "xyz"].map(|code| t.belt_bonus_slots(code)),
            [Some(4), Some(8), Some(12), None, None]);
        assert_eq!(t.belt_boxes(Some("xyz")), None, "unknown code: no size");
        assert_eq!(Tables::default().belt_boxes(None), None, "no belts.txt");
    }

    #[test]
    fn skill_rules_read_the_hand_and_passive_columns() {
        let t = sample();
        let r = |id| t.skill_rule(id).map(|r| (r.charclass.as_str(), r.left, r.passive));
        assert_eq!((r(0), r(36), r(37), r(54)), (Some(("", true, false)), Some(("sor", true, false)), Some(("sor", false, true)), Some(("sor", false, false))));
        assert_eq!((r(1), t.skill_page(54), t.skill_page(0)), (None, Some(2), None));
    }

    #[test]
    fn skill_names_fall_back_to_the_id() {
        let t = sample();
        assert_eq!((t.skill_name(36), t.skill_name(7)), ("Fire Bolt".to_owned(), "Skill 7".to_owned()));
        assert!(t.skill(36).and_then(|s| s.icon.as_ref()).is_some());
    }

    #[test]
    fn item_body_locs_inherits_itemtypes_for_armor_weapons_and_misc() {
        use d2r_ui::inventory::body_loc;
        let itemtypes = Tsv::parse(
            b"Code\tEquiv1\tEquiv2\tBodyLoc1\tBodyLoc2\n\
              armo\t\t\t\t\n\
              helm\tarmo\t\thead\t\n\
              shie\tarmo\t\trarm\tlarm\n\
              weap\t\t\trarm\tlarm\n\
              swor\tweap\t\t\t\n\
              ring\t\t\trrin\tlrin\n\
              amul\t\t\tneck\t\n",
        );
        let armor = Tsv::parse(b"name\tcode\ttype\nCap\tcap\thelm\nBuckler\tbuc\tshie\n");
        let weapons = Tsv::parse(b"name\tcode\ttype\nShort Sword\tssd\tswor\n");
        let misc = Tsv::parse(b"name\tcode\ttype\nRing\trin\tring\nAmulet\tamu\tamul\nPotion\thp1\thpot\n");
        let map = item_body_locs_of(&itemtypes, Some(&armor), Some(&weapons), Some(&misc));
        assert_eq!(map.get("cap").map(Vec::as_slice), Some(&[body_loc::HEAD][..]));
        assert_eq!(map.get("buc").map(Vec::as_slice), Some(&[body_loc::RIGHT_ARM, body_loc::LEFT_ARM][..]));
        assert_eq!(map.get("ssd").map(Vec::as_slice), Some(&[body_loc::RIGHT_ARM, body_loc::LEFT_ARM][..]));
        assert_eq!(map.get("rin").map(Vec::as_slice), Some(&[body_loc::RIGHT_RING, body_loc::LEFT_RING][..]));
        assert_eq!(map.get("amu").map(Vec::as_slice), Some(&[body_loc::NECK][..]));
        assert_eq!(map.get("hp1"), None);
    }

    #[test]
    fn tables_load_resolves_namespaced_skill_names_for_extended_oskill_tooltips() {
        use d2r_ui::item_stat_lines::{self, StatSource, StatValue};
        use d2r_ui::item_tooltip::Tint;

        struct MemFiles {
            files: HashMap<&'static str, Vec<u8>>,
            namespaced: Vec<String>,
        }
        impl Files for MemFiles {
            fn read(&self, path: &str) -> Result<Vec<u8>, String> {
                self.files.get(path).cloned().ok_or_else(|| format!("missing {path}"))
            }
            fn namespaced_strings(&self) -> Vec<String> {
                self.namespaced.clone()
            }
        }

        let ns_path = "data/local/lng/strings/custompack/strings.json";
        let files = MemFiles {
            files: HashMap::from([
                (ITEM_MODIFIERS, br#"[{"Key":"ItemModifierNonClassSkill","enUS":"%+d to %s"}]"#.to_vec()),
                (SKILL_STRINGS, br#"[{"Key":"SkTeleport","enUS":"Teleport"}]"#.to_vec()),
                (ns_path, br#"[{"Key":"SkillnameDarkSummon","enUS":"Dark Summoning"}]"#.to_vec()),
                (ITEMSTATCOST, b"Stat\t*ID\tValShift\tSave Param Bits\top\tdescpriority\tdescfunc\tdescstrpos\tdescstrneg\tdescstr2\tdgrp\tdgrpfunc\tdgrpstrpos\tdgrpstrneg\tdgrpstr2\nitem_nonclassskill\t97\t\t11\t\t81\t28\tItemModifierNonClassSkill\tItemModifierNonClassSkill\t\t\t\t\t\t\n".to_vec()),
                (SKILLS, b"skill\t*Id\tcharclass\tskilldesc\nSummon Quest\t596\t\tquest_summon\n".to_vec()),
                (SKILLDESC, b"skilldesc\tstr name\nquest_summon\tcustompack:SkillnameDarkSummon\n".to_vec()),
                (PLAYERCLASS, b"Player Class\tCode\nAmazon\tama\n".to_vec()),
                (item_stat_lines::CHARSTATS, b"class\tStrAllSkills\tStrSkillTab1\tStrSkillTab2\tStrSkillTab3\tStrClassOnly\nAmazon\t\t\t\t\t\n".to_vec()),
            ]),
            namespaced: vec![ns_path.to_string()],
        };

        let tables = Tables::load(&files);
        assert_eq!(tables.item_skill_names().skill(596).and_then(|s| s.name.as_deref()), Some("Dark Summoning"));
        let stat_text = tables.item_stat_text().expect("loaded itemstatcost");
        let src = StatSource::Lists { stats: vec![StatValue { id: 97, param: 596, value: 1 }], complete: true };
        let lines = item_stat_lines::property_lines_with_level(Some(stat_text), tables.item_skill_names(), &src, Some(6));
        let rendered: Vec<(String, Tint)> = item_stat_lines::tooltip_lines(Some(stat_text), &lines)
            .into_iter()
            .map(|l| (l.text.into_owned(), l.tint))
            .collect();
        assert_eq!(rendered, [("+1 to Dark Summoning".to_string(), Tint::Magic)]);
    }

    #[test]
    fn tables_load_overlays_namespaced_and_d2r_overrides_for_modifiers_skills_and_levels() {
        use super::super::skill_desc::{MISSILES, UI_STRINGS};

        struct MemFiles {
            files: HashMap<&'static str, Vec<u8>>,
            namespaced: Vec<String>,
        }
        impl Files for MemFiles {
            fn read(&self, path: &str) -> Result<Vec<u8>, String> {
                self.files.get(path).cloned().ok_or_else(|| format!("missing {path}"))
            }
            fn namespaced_strings(&self) -> Vec<String> {
                self.namespaced.clone()
            }
        }

        let ns_a = "data/local/lng/strings/samplepack/a_base.json";
        let ns_b = "data/local/lng/strings/samplepack/z_override.json";
        let files = MemFiles {
            files: HashMap::from([
                (ITEM_MODIFIERS, br#"[{"Key":"ModStr1a","enUS":"Vanilla Strength"}]"#.to_vec()),
                (SKILL_STRINGS, br#"[{"Key":"SkStrike","enUS":"Vanilla Strike"}]"#.to_vec()),
                (UI_STRINGS, br#"[{"Key":"UiHint","enUS":"Vanilla Hint"}]"#.to_vec()),
                (LEVEL_STRINGS, br#"[{"Key":"LvlTown","enUS":"Vanilla Town"}]"#.to_vec()),
                (SKILLS, b"skill\t*Id\tcharclass\tskilldesc\nStrike\t10\tama\tstrike_desc\n".to_vec()),
                (SKILLDESC, b"skilldesc\tdescdam\tdescatt\tstr name\tstr long\tstr alt\tdescline1\tdesctexta1\nstrike_desc\t1\t1\tSkStrike\tsamplepack:StrikeLong\tSkStrike\t18\tUiHint\n".to_vec()),
                (MISSILES, b"Missile\n".to_vec()),
                (LEVELS, b"Name\tId\tLevelName\tLevelEntry\nTown\t1\tLvlTown\tLvlTown\nZone\t2\tsamplepack:ZoneName\tsamplepack:ZoneEntry\n".to_vec()),
                (ns_a, br#"[{"Key":"d2r:ModStr1a","enUS":"Early Override"},{"Key":"PackMod","enUS":"Pack Modifier"},{"Key":"d2r:SkStrike","enUS":"Overridden Strike"},{"Key":"StrikeLong","enUS":"Custom Strike Long"},{"Key":"d2r:UiHint","enUS":"Overridden Hint"},{"Key":"d2r:LvlTown","enUS":"Overridden Town"},{"Key":"ZoneName","enUS":"Shadow Basin"},{"Key":"ZoneEntry","enUS":"Entering Shadow Basin"}]"#.to_vec()),
                (ns_b, br#"[{"Key":"d2r:ModStr1a","enUS":"Final Strength Override"}]"#.to_vec()),
            ]),
            // Reverse order intentionally to verify deterministic path sorting (later file wins).
            namespaced: vec![ns_b.to_owned(), ns_a.to_owned()],
        };

        let tables = Tables::load(&files);
        assert_eq!(tables.item_modifier("ModStr1a").as_deref(), Some("Final Strength Override"));
        assert_eq!(tables.item_modifier("samplepack:PackMod").as_deref(), Some("Pack Modifier"));
        assert_eq!(tables.item_modifier("PackMod").as_deref(), Some("Pack Modifier"));
        assert_eq!(tables.attack_caption(10), Some("Overridden Strike"));
        assert_eq!(tables.level_name(1), Some("Overridden Town"));
        assert_eq!(tables.level_name(2), Some("Shadow Basin"));
        let mut inputs = super::super::skill_desc::SkillDescInputs::default();
        inputs.ranks.insert(10, super::super::skill_desc::DescRank { hard: Some(1), effective: Some(1) });
        let tip = tables.skill_desc.lines(&inputs, 10, super::super::skill_desc::TipKind::Bar).expect("skill tooltip resolved");
        assert!(tip.iter().any(|l| l.text == "Overridden Strike"), "{tip:?}");
        assert!(tip.iter().any(|l| l.text == "Custom Strike Long"), "{tip:?}");
        assert!(tip.iter().any(|l| l.text == "Overridden Hint"), "{tip:?}");
    }
}
