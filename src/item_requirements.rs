//! The hovered item's requirement lines (Required Level / Strength / Dexterity, and the class line) for
//! `d2r_ui::item_tooltip::ItemFacts`. The values come from the installed base rows the equip gate already reads
//! (`ItemRules`, loaded once in play.rs), the uniqueitems / setitems `lvl req` columns ([`QualityLevels`], read
//! once by [`RequirementViews::load`]) and the item's decoded packet (`LiveItem`). This module does no text
//! formatting. item_tooltip draws the strings `ItemStats1p` / `ItemStats1e` / `ItemStats1f` and turns a line red when
//! `met == Some(false)`.
//!
//! Legacy requirement rules, with D2R parity unverified:
//! - Compute required level in this order:
//!   1. magic / rare / crafted affix levels, or the unique / set `lvl req`;
//!   2. max with the base `levelreq`;
//!   3. max with every socketed item's own required level;
//!   4. max with the skill levels of `item_singleskill` (107) and `item_nonclassskill` (97);
//!   5. plus `item_levelreq` (92), never below 0.
//! - Strength and dexterity start at `reqstr` and `reqdex`. Apply the percentage from
//!   `item_req_percent` (91, an item or skill stat), minus 10 each for an ethereal item.
//!   - Strength / dexterity are met when the unit's stat total is above 0 and at least that value.
//!   - Level is met when the level stat is at least the required level.
//!
//! The active mercenary equipment view supplies the owner and level for its hovered items. The 0x9E strength and
//! dexterity values are base stats, so the owner checks for those rows have no tint. Other tooltips keep the
//! character context.
//!
//! Published ("confirmed") lines only. Decoded stat lists count only when `StatLists::Empty`, or `Present` with every
//! list complete (`ItemStats::complete`); a compact item has no lists.
//! - **Level:** publish only for identified items with every term known.
//!   - Inferior, normal, superior and compact items contribute zero for quality. In the installed tables,
//!     qualityitems.txt adds only att, dmg%, ac% and dur%, and lowqualityitems.txt contains names only.
//!     Unique items use the uniqueitems record's `lvl req` when the character is
//!     an expansion character or the item format is at least 1, and otherwise 0. A classic or unknown game mode with
//!     the format not seen leaves a unique with a nonzero `lvl req` unknown. Set: the setitems record's `lvl req`.
//!     An absent record (4095 or outside the installed table) contributes zero.
//!   - Magic / rare / crafted: the affixes `crate::item_affixes::level_affixes` gives (sormastery61: magic prefix 0,
//!     suffix 0 and the automagic affix; rare: the filled slots and the automagic affix; crafted: the filled slots
//!     only). Their source is the live item's names and `merchant_price_view::PriceWire::header`, the complete-header
//!     facts the vendor prices read, passed to [`RequirementViews::publish`]. Each affix adds its `classlevelreq`
//!     when its `class` matches the player's class, else its `levelreq`. Use the highest value, floored
//!     at zero. Crafted items add 10 + 3 per affix, capped at one below the first class column's
//!     `MaxLvl` in experience.txt. Each wire id `w > 0` is record `w - 1` of its own table
//!     (magicprefix / magicsuffix / automagic; `Expansion` separator rows are not records, the item_catalog and
//!     merchant_prices rule). Unknown: an affix gap (`AffixGap`: flags or quality not decoded, unidentified, magic
//!     names not decoded, no complete header for this spawn, rare slots not sent), an id outside its table, a
//!     non-number cell, a class affix while the player's class is unknown, or a table not read. STATIC (installed
//!     2026-11-27):
//!     - magicprefix.txt has 722 rows and magicsuffix.txt 786, each with one `Expansion` row; automagic.txt has 44.
//!     - Empty `levelreq` cells (40 prefix, 23 suffix) are 0, the loader rule.
//!     - Only magicsuffix rows carry a `class` (214 rows: sor 51, ama 42, nec 54, pal 14, bar 26, dru 18, war 8).
//!       Each of them has a numeric `classlevelreq`.
//!     - experience.txt `MaxLvl` is 99.
//!   - The level rule for tempered items is unknown.
//!   - Unique `lvl req` gate: applied when the character is an expansion character or the item format is at least 1.
//!     The format is `HeaderFacts::format`, the 10-bit item format of the same spawn.
//!   - Take the maximum with the base `levelreq` and each socketed child's own level. A child carrying
//!     stat 92 leaves the result unknown because the parent might already count it. Tracked fillers
//!     (`LiveItems::socketed`) must match the decoded filled count. A compact gem or rune uses its
//!     installed `levelreq`. A jewel is resolved by its own
//!     quality (magic / rare affixes, unique `lvl req`). There is no runeword term: a runeword's level is its runes'.
//!   - max with the skill terms, over the always-active lists (`Base`, `Runeword`; a set bonus list carrying 97 /
//!     107 stays unknown): each `item_singleskill` (107) adds its skill's skills.txt `reqlevel`; each
//!     `item_nonclassskill` (97) adds `reqlevel`, plus 6 unless the skill's `charclass` is the player's class (an
//!     empty `charclass` always adds 6). A param without a skills.txt record adds nothing (the record lookup fails).
//!     The classic check accepts class indices below 7. A native Warlock can also resolve an item granting
//!     Levitate at index 7. Other unknown or unsupported class codes stay unresolved. A 97 skill of a
//!     listed class needs the player's class. STATIC (installed 2026-11-27): skills.txt has 429 rows with `*Id` equal
//!     to the record index; `charclass` is empty on 189 rows and one of ama sor nec pal bar dru ass war on 30 rows
//!     each. Every `reqlevel` is numeric except 5 empty cells (SwapWeapons, Map, ShowItems, RunToggle, Hex Purge
//!     Explosion), and an empty cell counts as 0. itemstatcost `item_nonclassskill` / `item_singleskill` have 9
//!     `Save Param Bits`, `Encode` 1 and no ValShift. The raw parameter is the stat layer and gives the skill id.
//!   - plus `item_levelreq` (92) summed over the always-active lists (`Base`, `Runeword`), never below 0. A set bonus
//!     list carrying it stays unknown. STATIC 2026-11-27: only property `levelreq` maps to 92 (no ValShift); in the
//!     installed tables only cubemain.txt upgrade recipes add it (15 rows), so an upgraded unique / set / rare shows
//!     the raised level.
//! - **Strength / dexterity:** quality does not affect the calculation. For each identified item:
//!   - Start with `reqstr` or `reqdex`, add `base * item_req_percent / 100` truncated toward zero,
//!     then subtract 10 if ethereal. Sum stat 91 over the item's always-active lists
//!     (`StatListKind::Base` and `Runeword`). Installed properties.txt
//!     maps only `ease` to `item_req_percent`. Blizzard D2R forum t/137121 reports Strength 46 for
//!     upgraded Cathan's Mesh (`ease` -50, Mesh Armor `reqstr` 92). A PureDiablo forum stash check
//!     reports 47 -> 37 and 30 -> 20 for ethereal items.
//!   - A value of 0 or less is [`Line::Zero`] (an ethereal item on a 0 base).
//!   - Include socket bonuses in the parent's total `item_req_percent`. Each 0x9D filler tracked by
//!     `LiveItems::socketed` contributes as follows:
//!     - a gem or rune (a gems.txt row with the filler's code): the mods of the set the parent's base row
//!       `gemapplytype` selects (0 weapon, 1 helm, 2 shield). In properties.txt, `func` 1 picks a value
//!       in min..max and 3 reuses that value. A fixed mod (min = max) contributes min.
//!     - any other filler (a jewel): its own always-active lists (`Base`, `Runeword`), decoded completely.
//!     Unknown: gems.txt / properties.txt / the base `gemapplytype` not read, a parent row without an apply type of
//!     0..=2, a mod code without a property, a rolled range or another `func` on such a stat, a non-gem filler that
//!     is compact, unidentified or not completely decoded. The decoded filled count must match the fillers.
//!     STATIC (installed 2026-11-27): gems.txt has 69 rows (35 gems, 33 runes, one separator without a code). Only
//!     these properties name `item_req_percent` / `strength` / `dexterity`: `ease` (func 1, item_req_percent),
//!     `str` / `dex` (func 1) and `all-stats` (func 1 strength, func 3 dexterity). Gem mods with them: Hel `ease`
//!     -20 weapon / -15 helm / -15 shield, Amethysts `str` (helm), Emeralds `dex` (helm), Ko `dex` 10 and Fal `str`
//!     10 in every set; every one is fixed. `gemapplytype`: weapons 0 (every row), armor 1 (103 helm / body rows),
//!     2 (69 shields) or 0 (45 rows without a socket inventory), misc 0 except amulet / ring 1. Jewels have no gems.txt
//!     row. D2R parity is a HYPOTHESIS.
//!     - It is unclear whether the tooltip excludes an equipped item's own socket bonuses when checking
//!       strength or dexterity. Leave the met state unknown for each affected attribute.
//!   - Unknown: an unidentified item (no lists are sent), lists not decoded, a set bonus list (`StatListKind::Set`,
//!     active only with that bonus) carrying 91 (installed setitems.txt `aprop*` carry no `ease`, STATIC), a filled
//!     socket whose filler or table is not confirmed, or an unknown class. Native Warlocks combine the
//!     installed Levitate percentage with the item's and fillers' percentages on weapons only.
//!     An unknown weapon rank leaves those attributes unresolved.
//!
//! Every other case is [`Line::Unknown`] and draws no line. That covers:
//! - the level of magic / rare / crafted / tempered and unidentified items, and of unique / set items whose row was
//!   not decoded or whose table was not read;
//! - sockets with unknown children.
//!
//! Display rules:
//! - A confirmed zero (`Line::Zero`) hides the line. Classic tooltip parity is unverified.
//! - Met, level: compared with the published level (attribute 12). This is exact: no item adds levels.
//! - Met, strength / dexterity: the unit's stat total must be
//!   above 0 and at least the shown value (after the percent and the ethereal -10). The published attributes 0 / 2
//!   are base values (`Snapshot::resistance_totals` note) and are never compared. The totals are the local Advanced
//!   Stats totals ([`StatTotals`] from `ResistanceFeed::stat_totals` / `crate::character_stats::totals`: complete
//!   totals only, behind the join gate). itemstatcost `strength` (0) / `dexterity` (2) have no ValShift (STATIC,
//!   installed 2026-11-27), so a total compares 1:1 with the value. A stat missing from that list (before the join,
//!   an incomplete source, or a complete 0, which the list drops) has no met state and keeps the default colour.
//! - An unmet line draws `FontColorRed` (ui `item_tooltip`); the installed profile names no separate requirement
//!   colour, so the red stays the classic HYPOTHESIS.
//!
//! Class line (`ItemFacts::class_only`, "(Sorceress Only)"):
//! - The required class comes from the
//!   itemtypes.txt `Class` of its base row's first type; a class item fails the check for every other class. The
//!   equip gate (`ItemRules::item_class`) also follows `Equiv` parents; STATIC (installed itemtypes / weapons / armor /
//!   misc, 2026-11-27): both rules give the same class for every base row (20 typed classes, no `Equiv`-only class).
//! - Strings: installed item-modifiers.json `AmaOnly`, `SorOnly`, `NecOnly`, `PalOnly`, `BarOnly`, `DruOnly`,
//!   `AssOnly`, `WarOnly` ("(Amazon Only)" .. "(Warlock Only)"), one per installed itemtypes `Class` code (ama sor
//!   nec pal bar dru ass war). A class code without such a key draws no line.
//! - The class depends on the base row only, so the line is published for every quality and also for unidentified
//!   items (HYPOTHESIS: the classic tooltip shows it on any class item; retail capture pending). Met: the player's
//!   class code equals the item's; red when it does not (HYPOTHESIS, the classic red of an unmet requirement); no met
//!   state while the player's class is unknown. The line order (after durability, before the attribute lines) is the
//!   ui HYPOTHESIS.
//!
//! CPU tests: authored fixture rows and items only (no game data). Not built or run by prep.

use std::collections::HashMap;
use std::sync::Arc;

use d2r_assets::item_catalog::{CatalogFiles, WireRow};
use d2r_ui::item_tooltip::{ClassOnly, ItemFacts, Requirement};
use d2_items::item_stats::StatListKind;
use d2_items::items::{ItemAction, ItemFlags, ItemQuality, StatLists};

use crate::inventory_actions::{EquipRefusal, ItemRules, PlayerStats};
use crate::item_affixes::{AffixGap, LevelAffixes, level_affixes};
use crate::live_items::{Holder, InstanceTail, LiveItem, LiveItems, Place};
use crate::presentation::{HirelingView, HoverField, HoverSocketSlot, ItemView, Location, vendor_prices::HeaderFacts};

/// Installed itemstatcost.txt ids for `item_req_percent`, `item_levelreq`, `item_nonclassskill`
/// and `item_singleskill`.
const STAT_ITEM_REQ_PERCENT: u16 = 91;
const STAT_ITEM_LEVELREQ: u16 = 92;
const STAT_ITEM_NONCLASSSKILL: u16 = 97;
const STAT_ITEM_SINGLESKILL: u16 = 107;
const CHANGING: [u16; 4] = [STAT_ITEM_REQ_PERCENT, STAT_ITEM_LEVELREQ, STAT_ITEM_NONCLASSSKILL, STAT_ITEM_SINGLESKILL];

/// playerclass.txt codes with a skill that grants `passive_mastery_item_req_percent` (installed skills.txt, module
/// note). Only a confirmed native session can resolve these classes.
const REQUIREMENT_MASTERY_CLASSES: &[&str] = &["war"];

pub(crate) const LEVITATE: u16 = 383;

/// The active local player's weapon requirement modifier, for display and request checks only.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Levitation {
    #[default]
    Unavailable,
    Native(Option<i64>),
}

fn weapon_percent(rank: u16) -> Option<i64> {
    use crate::presentation::skill_desc::SkillDescTable;
    use d2r_game::skills::Tsv;
    static FORMULA: std::sync::OnceLock<Option<SkillDescTable>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    let table = FORMULA.get_or_init(|| {
        // Parse just the installed passive. No description strings or missile rows are needed.
        let bytes = CatalogFiles::read(files, SKILLS).ok()?;
        let text = String::from_utf8_lossy(&bytes);
        let mut lines = text.lines();
        let header = lines.next()?.trim_start_matches('\u{feff}');
        let id = header.split('\t').position(|s| s.trim() == "*Id")?;
        let mut rows = lines.filter(|s| s.split('\t').nth(id).and_then(|v| v.trim().parse::<u16>().ok()) == Some(LEVITATE));
        let skills = Tsv::parse(format!("{header}\n{}", rows.next()?).as_bytes());
        let row = skills.rows.first()?;
        if rows.next().is_some() || skills.get(row, "charclass") != "war" || skills.get(row, "passiveitype") != "weap"
            || skills.get(row, "passivestate").is_empty() || !skills.get(row, "aurastate").is_empty()
            || ["Param7", "Param8"].iter().any(|key| skills.get(row, key).parse::<i32>().is_err())
        {
            return None;
        }
        let empty = Tsv::parse(b"");
        Some(SkillDescTable::parse(&skills, &empty, &empty, HashMap::new()))
    }).as_ref()?;
    if rank == 0 { Some(0) } else { table.mastery_requirement(LEVITATE, rank).filter(|p| *p <= 0) }
}

/// Pre-warms the passive requirement-formula table once game files are active.
pub(crate) fn prewarm() {
    let _ = weapon_percent(0);
}

/// itemstatcost.txt `*ID`s of `strength` / `dexterity` (installed, STATIC 2026-11-27; no ValShift).
const STAT_STRENGTH: u16 = 0;
const STAT_DEXTERITY: u16 = 2;

/// The player's weapon mastery and strength / dexterity totals for the met state (module note); `None`: no complete total published.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StatTotals {
    pub strength: Option<i32>,
    pub dexterity: Option<i32>,
    pub(crate) levitation: Levitation,
}

impl StatTotals {
    /// From the Advanced Stats totals (`ResistanceFeed::stat_totals`: `(stat, value)` of every complete nonzero total).
    pub fn from_totals(totals: &[(u16, i32)]) -> Self {
        let total = |id: u16| totals.iter().find(|&&(stat, _)| stat == id).map(|&(_, value)| value);
        Self { strength: total(STAT_STRENGTH), dexterity: total(STAT_DEXTERITY), ..Self::default() }
    }

    /// Read the current session on every snapshot and action so a cached tooltip cannot authorize a request.
    pub fn for_player(
        totals: &[(u16, i32)], world: &crate::world::ClientWorld, session: crate::skill_requirements::SkillSession, expansion: bool,
    ) -> Self {
        let mut out = Self::from_totals(totals);
        let [strength, dexterity] = world.resistance.requirement_totals(&world.hud.attributes, &world.items, world.hud.class);
        if out.strength.is_none() {
            out.strength = strength;
        }
        if out.dexterity.is_none() {
            out.dexterity = dexterity;
        }
        if expansion && world.hud.class == Some(7) && session.allows_class(Some(7)) && world.items.native_writer()
            && world.player_id.is_some() && world.player_id == world.skills.player_id() && world.player_id == world.items.player_id()
        {
            out.levitation = Levitation::Native(crate::skill_ui_bonus::levitation_level(world).and_then(weapon_percent));
        }
        out
    }
}

/// Published inputs of the viewer or the active hireling that owns the equipment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Owner {
    is_mercenary: bool,
    stats: PlayerStats,
    totals: StatTotals,
    /// The character is an expansion character (session flags); `None`: not known.
    expansion: Option<bool>,
}

impl Owner {
    fn mercenary(mercenary: &HirelingView, expansion: Option<bool>) -> Self {
        Self {
            is_mercenary: true,
            stats: PlayerStats { class: None, level: mercenary.level, ..PlayerStats::default() },
            expansion,
            ..Self::default()
        }
    }
}

const UNIQUEITEMS: &str = "data/global/excel/uniqueitems.txt";
const SETITEMS: &str = "data/global/excel/setitems.txt";
const SKILLS: &str = "data/global/excel/skills.txt";

const MAGICPREFIX: &str = "data/global/excel/magicprefix.txt";
const MAGICSUFFIX: &str = "data/global/excel/magicsuffix.txt";
const AUTOMAGIC: &str = "data/global/excel/automagic.txt";
const EXPERIENCE: &str = "data/global/excel/experience.txt";
const GEMS: &str = "data/global/excel/gems.txt";
const PROPERTIES: &str = "data/global/excel/properties.txt";
/// The base tables whose `gemapplytype` selects a socketed gem's mod set.
const BASE_TABLES: [&str; 3] = ["data/global/excel/weapons.txt", "data/global/excel/armor.txt", "data/global/excel/misc.txt"];

/// The gems.txt mod sets in `gemapplytype` order (0 weapon, 1 helm, 2 shield).
const GEM_SETS: [&str; 3] = ["weapon", "helm", "shield"];

/// One gems.txt socket mod: its property code and `min` / `max` (`None`: not a number).
#[derive(Clone, Debug, PartialEq, Eq)]
struct GemMod {
    code: String,
    min: Option<i64>,
    max: Option<i64>,
}

/// The `func` (`None`: not a number) / `stat` pairs of one properties.txt code, the pairs with a stat only.
type PropertyStats = Vec<(Option<i64>, String)>;

/// What socket fillers add to the parent's stats the lines read (module note).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct FillerStats {
    /// `item_req_percent`.
    percent: i64,
    strength: i64,
    dexterity: i64,
}

impl FillerStats {
    fn plus(self, other: Self) -> Self {
        FillerStats {
            percent: self.percent + other.percent,
            strength: self.strength + other.strength,
            dexterity: self.dexterity + other.dexterity,
        }
    }
}

/// Classic `item_nonclassskill` accepts class indices 0 through 6.
const CLASSIC_SKILL_CLASSES: u8 = 7;

/// The affix tables of the magic / rare / crafted level term.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AffixTable {
    Prefix,
    Suffix,
    Automagic,
}

/// The cells of one affix record the level term reads (`None`: not a number; an empty cell is 0).
#[derive(Clone, Debug, PartialEq, Eq)]
struct AffixRow {
    levelreq: Option<i64>,
    /// The playerclass.txt code of a class affix; `None`: empty.
    class: Option<String>,
    classlevelreq: Option<i64>,
}

/// The facts one item's level reads beyond `LiveItem`: its affixes and its item format (module note).
#[derive(Clone, Debug, PartialEq, Eq)]
struct LevelFacts {
    affixes: Result<LevelAffixes, AffixGap>,
    /// `HeaderFacts::format`; `None`: no complete header seen for this spawn.
    format: Option<u16>,
}

impl LevelFacts {
    fn of(item: &LiveItem, header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>) -> Self {
        let head = header(item);
        LevelFacts { affixes: level_affixes(item, head), format: head.and_then(|h| h.format) }
    }
}

/// The skills.txt cells of the skill terms: `reqlevel` (`None`: not a number) and `charclass` (`None`: empty).
#[derive(Clone, Debug, PartialEq, Eq)]
struct SkillRow {
    reqlevel: Option<i32>,
    charclass: Option<String>,
}

/// The quality tables of the level term.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum QualityKind {
    Unique,
    Set,
}

/// The installed level tables: uniqueitems / setitems `lvl req` by record index (`*ID`, the wire row id:
/// `d2r_assets::item_catalog` module note) and skills.txt `reqlevel` / `charclass` by skill id (`*Id`); each table is
/// `Err(why)` when it could not be read.
#[derive(Debug)]
pub struct QualityLevels {
    uniques: Result<HashMap<u16, Option<u32>>, String>,
    sets: Result<HashMap<u16, Option<u32>>, String>,
    skills: Result<HashMap<u16, SkillRow>, String>,
    /// magicprefix / magicsuffix / automagic records in record order.
    prefixes: Result<Vec<AffixRow>, String>,
    suffixes: Result<Vec<AffixRow>, String>,
    automagic: Result<Vec<AffixRow>, String>,
    /// The first class column's `MaxLvl` in experience.txt.
    max_level: Result<u32, String>,
    /// gems.txt mods by gem / rune code, in [`GEM_SETS`] order.
    gems: Result<HashMap<String, [Vec<GemMod>; 3]>, String>,
    /// properties.txt `func` / `stat` pairs by code.
    properties: Result<HashMap<String, PropertyStats>, String>,
    /// weapons / armor / misc `gemapplytype` by base code (`None`: not a number).
    gem_apply: Result<HashMap<String, Option<u8>>, String>,
}

impl Default for QualityLevels {
    fn default() -> Self {
        let unread = "not read".to_owned();
        QualityLevels {
            uniques: Err(unread.clone()),
            sets: Err(unread.clone()),
            skills: Err(unread.clone()),
            prefixes: Err(unread.clone()),
            suffixes: Err(unread.clone()),
            automagic: Err(unread.clone()),
            max_level: Err(unread.clone()),
            gems: Err(unread.clone()),
            properties: Err(unread.clone()),
            gem_apply: Err(unread),
        }
    }
}

impl QualityLevels {
    /// Reads the tables from the installed storage.
    pub fn load(files: &dyn CatalogFiles) -> Self {
        let text = |rel: &str| files.read(rel).map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
        QualityLevels {
            uniques: text(UNIQUEITEMS).and_then(|t| parse_levels(&t)),
            sets: text(SETITEMS).and_then(|t| parse_levels(&t)),
            skills: text(SKILLS).and_then(|t| parse_skills(&t)),
            prefixes: text(MAGICPREFIX).and_then(|t| parse_affixes(&t)),
            suffixes: text(MAGICSUFFIX).and_then(|t| parse_affixes(&t)),
            automagic: text(AUTOMAGIC).and_then(|t| parse_affixes(&t)),
            max_level: text(EXPERIENCE).and_then(|t| parse_max_level(&t)),
            gems: text(GEMS).and_then(|t| parse_gems(&t)),
            properties: text(PROPERTIES).and_then(|t| parse_properties(&t)),
            gem_apply: BASE_TABLES.iter().try_fold(HashMap::new(), |mut all, rel| {
                all.extend(text(rel).and_then(|t| parse_gem_apply(&t)).map_err(|why| format!("{rel}: {why}"))?);
                Ok(all)
            }),
        }
    }

    /// Why a table is missing, one line each.
    pub fn notes(&self) -> Vec<String> {
        let why = |table: Result<(), &String>| table.err().cloned();
        [
            (UNIQUEITEMS, why(self.uniques.as_ref().map(|_| ()))),
            (SETITEMS, why(self.sets.as_ref().map(|_| ()))),
            (SKILLS, why(self.skills.as_ref().map(|_| ()))),
            (MAGICPREFIX, why(self.prefixes.as_ref().map(|_| ()))),
            (MAGICSUFFIX, why(self.suffixes.as_ref().map(|_| ()))),
            (AUTOMAGIC, why(self.automagic.as_ref().map(|_| ()))),
            (EXPERIENCE, why(self.max_level.as_ref().map(|_| ()))),
            (GEMS, why(self.gems.as_ref().map(|_| ()))),
            (PROPERTIES, why(self.properties.as_ref().map(|_| ()))),
            ("gemapplytype", why(self.gem_apply.as_ref().map(|_| ()))),
        ]
        .into_iter()
        .filter_map(|(rel, why)| why.map(|why| format!("{rel}: {why}")))
        .collect()
    }
}

/// `*Id` -> `reqlevel` / `charclass` of a skills.txt text. Rows without an `*Id` number are left out; an empty
/// `reqlevel` is 0 (the game's table loader); `None`: not a number.
fn parse_skills(text: &str) -> Result<HashMap<u16, SkillRow>, String> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split('\t').map(str::trim).collect();
    let col = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| format!("no `{name}` column"));
    let (id, level, class) = (col("*Id")?, col("reqlevel")?, col("charclass")?);
    Ok(lines
        .filter_map(|line| {
            let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
            let cell = |c: usize| cells.get(c).copied().unwrap_or("");
            let row = cell(id).parse::<u16>().ok()?;
            let reqlevel = if cell(level).is_empty() { Some(0) } else { cell(level).parse::<i32>().ok() };
            let charclass = Some(cell(class)).filter(|c| !c.is_empty()).map(str::to_owned);
            Some((row, SkillRow { reqlevel, charclass }))
        })
        .collect())
}

/// The records of a magicprefix / magicsuffix / automagic text in record order: every row except the `Expansion`
/// separator (module note). Empty cells are 0; `None`: not a number.
fn parse_affixes(text: &str) -> Result<Vec<AffixRow>, String> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split('\t').map(str::trim).collect();
    let col = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| format!("no `{name}` column"));
    let (level, class, class_level) = (col("levelreq")?, col("class")?, col("classlevelreq")?);
    let number = |c: &str| if c.is_empty() { Some(0) } else { c.parse::<i64>().ok() };
    Ok(lines
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.split('\t').map(str::trim).collect::<Vec<_>>())
        .filter(|cells| cells.first() != Some(&"Expansion"))
        .map(|cells| {
            let cell = |c: usize| cells.get(c).copied().unwrap_or("");
            AffixRow {
                levelreq: number(cell(level)),
                class: Some(cell(class)).filter(|c| !c.is_empty()).map(str::to_owned),
                classlevelreq: number(cell(class_level)),
            }
        })
        .collect())
}

/// Read the `MaxLvl` row from the first class column in experience.txt.
fn parse_max_level(text: &str) -> Result<u32, String> {
    let row = text
        .trim_start_matches('\u{feff}')
        .lines()
        .map(|line| line.split('\t').map(str::trim).collect::<Vec<_>>())
        .find(|cells| cells.first() == Some(&"MaxLvl"))
        .ok_or_else(|| "no `MaxLvl` row".to_owned())?;
    row.get(1).and_then(|c| c.parse::<u32>().ok()).ok_or_else(|| "`MaxLvl` of class 0 is not a number".to_owned())
}

/// A tab table's header columns and its rows (blank lines left out), cells trimmed.
fn tab_rows(text: &str) -> (Vec<&str>, Vec<Vec<&str>>) {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header = lines.next().unwrap_or_default().split('\t').map(str::trim).collect();
    let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()).collect();
    (header, rows)
}

fn column(header: &[&str], name: &str) -> Result<usize, String> {
    header.iter().position(|h| *h == name).ok_or_else(|| format!("no `{name}` column"))
}

/// An empty cell is 0 (the game's table loader); `None`: not a number.
fn number(cell: &str) -> Option<i64> {
    if cell.is_empty() { Some(0) } else { cell.parse::<i64>().ok() }
}

/// gems.txt: the weapon / helm / shield mods (`<set>Mod<n>Code` / `Min` / `Max`, n 1..=3) of every row with a
/// `code`; a mod with an empty code is no mod.
fn parse_gems(text: &str) -> Result<HashMap<String, [Vec<GemMod>; 3]>, String> {
    let (header, rows) = tab_rows(text);
    let code = column(&header, "code")?;
    let mut sets: Vec<Vec<[usize; 3]>> = Vec::new();
    for set in GEM_SETS {
        let mut mods = Vec::new();
        for n in 1..=3 {
            let col = |field: &str| column(&header, &format!("{set}Mod{n}{field}"));
            mods.push([col("Code")?, col("Min")?, col("Max")?]);
        }
        sets.push(mods);
    }
    Ok(rows
        .iter()
        .filter_map(|cells| {
            let cell = |c: usize| cells.get(c).copied().unwrap_or("");
            let gem = cell(code);
            if gem.is_empty() {
                return None;
            }
            let set = |s: usize| -> Vec<GemMod> {
                sets[s]
                    .iter()
                    .filter(|[c, _, _]| !cell(*c).is_empty())
                    .map(|&[c, min, max]| GemMod { code: cell(c).to_owned(), min: number(cell(min)), max: number(cell(max)) })
                    .collect()
            };
            Some((gem.to_ascii_lowercase(), [set(0), set(1), set(2)]))
        })
        .collect())
}

/// properties.txt: `func<n>` / `stat<n>` (n 1..=7) of every code, the pairs with a stat.
fn parse_properties(text: &str) -> Result<HashMap<String, PropertyStats>, String> {
    let (header, rows) = tab_rows(text);
    let code = column(&header, "code")?;
    let pair = |n: u8| -> Result<(usize, usize), String> {
        Ok((column(&header, &format!("func{n}"))?, column(&header, &format!("stat{n}"))?))
    };
    let pairs = (1..=7).map(pair).collect::<Result<Vec<_>, String>>()?;
    Ok(rows
        .iter()
        .filter_map(|cells| {
            let cell = |c: usize| cells.get(c).copied().unwrap_or("");
            let property = cell(code);
            (!property.is_empty()).then(|| {
                let stats = pairs
                    .iter()
                    .filter(|&&(_, stat)| !cell(stat).is_empty())
                    .map(|&(func, stat)| (number(cell(func)), cell(stat).to_owned()))
                    .collect();
                (property.to_owned(), stats)
            })
        })
        .collect())
}

/// weapons / armor / misc: `gemapplytype` by `code` (`None`: not a number; an empty cell is 0).
fn parse_gem_apply(text: &str) -> Result<HashMap<String, Option<u8>>, String> {
    let (header, rows) = tab_rows(text);
    let (code, apply) = (column(&header, "code")?, column(&header, "gemapplytype")?);
    Ok(rows
        .iter()
        .filter_map(|cells| {
            let cell = |c: usize| cells.get(c).copied().unwrap_or("");
            let base = cell(code);
            (!base.is_empty()).then(|| (base.to_ascii_lowercase(), number(cell(apply)).and_then(|v| u8::try_from(v).ok())))
        })
        .collect())
}

/// What gem / rune `filler` adds in a socket of base `parent` (module note); `Ok(None)`: no gems.txt row (not a gem
/// or rune).
fn gem_stats(
    gems: Result<&HashMap<String, [Vec<GemMod>; 3]>, &String>,
    properties: Result<&HashMap<String, PropertyStats>, &String>,
    apply: Result<&HashMap<String, Option<u8>>, &String>,
    filler: &str,
    parent: &str,
) -> Result<Option<FillerStats>, Unknown> {
    use Unknown as U;
    let Some(sets) = gems.map_err(|_| U::SocketTableUnknown)?.get(filler) else { return Ok(None) };
    let set = match apply.map_err(|_| U::SocketTableUnknown)?.get(parent) {
        Some(Some(t)) if usize::from(*t) < GEM_SETS.len() => usize::from(*t),
        Some(None) => return Err(U::CellNotNumber),
        _ => return Err(U::GemApplyUnknown),
    };
    let properties = properties.map_err(|_| U::SocketTableUnknown)?;
    let mut out = FillerStats::default();
    for m in &sets[set] {
        for (func, stat) in properties.get(&m.code).ok_or(U::GemModUnknown)? {
            let slot = match stat.as_str() {
                "item_req_percent" => &mut out.percent,
                "strength" => &mut out.strength,
                "dexterity" => &mut out.dexterity,
                _ => continue,
            };
            // func 1: a value in min..max; func 3: the same value. Only a fixed mod is known.
            match (func, m.min, m.max) {
                (Some(1 | 3), Some(min), Some(max)) if min == max => *slot += min,
                _ => return Err(U::GemModUnknown),
            }
        }
    }
    Ok(Some(out))
}

/// The affix record of wire id `wire` (record `wire - 1`, module note); an id outside the table is unknown.
fn affix_record<'a>(table: Result<&'a Vec<AffixRow>, &String>, wire: u16) -> Result<&'a AffixRow, Unknown> {
    let table = table.map_err(|_| Unknown::AffixTableUnknown)?;
    usize::from(wire).checked_sub(1).and_then(|record| table.get(record)).ok_or(Unknown::AffixRecordUnknown)
}

/// A skill's `reqlevel` and `charclass`; `Ok(None)`: no record under this id (the term skips it, module note).
fn skill_record<'a>(table: Result<&'a HashMap<u16, SkillRow>, &String>, skill: u32) -> Result<Option<(i32, Option<&'a str>)>, Unknown> {
    let table = table.map_err(|_| Unknown::SkillTableUnknown)?;
    match u16::try_from(skill).ok().and_then(|s| table.get(&s)) {
        None => Ok(None),
        Some(row) => Ok(Some((row.reqlevel.ok_or(Unknown::CellNotNumber)?, row.charclass.as_deref()))),
    }
}

/// Maps each uniqueitems / setitems record id (`*ID`, or 0-based record index when blank) to `lvl req` (`Some(0)` if empty, `None` if non-numeric).
fn parse_levels(text: &str) -> Result<HashMap<u16, Option<u32>>, String> {
    let mut lines = text.trim_start_matches('\u{feff}').lines();
    let header: Vec<&str> = lines.next().unwrap_or_default().split('\t').map(str::trim).collect();
    let col = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| format!("no `{name}` column"));
    let (id, level) = (col("*ID")?, col("lvl req")?);
    let index_col = header.iter().position(|h| *h == "index");
    let code_col = header.iter().position(|h| *h == "code" || *h == "item");
    let mut out = HashMap::new();
    let mut record = 0u32;
    for line in lines {
        if line.trim().is_empty() {
            continue;
        }
        let cells: Vec<&str> = line.split('\t').map(str::trim).collect();
        let cell = |c: usize| cells.get(c).copied().unwrap_or("");
        if index_col.map_or_else(|| cell(0), cell) == "Expansion" {
            continue;
        }
        let id_cell = cell(id);
        let row = if id_cell.is_empty() { u16::try_from(record).ok() } else { id_cell.parse::<u16>().ok() };
        record += 1;
        if id_cell.is_empty() && code_col.is_some_and(|c| cell(c).is_empty()) {
            continue;
        }
        let Some(row) = row else { continue };
        let lvl = if cell(level).is_empty() { Some(0) } else { cell(level).parse::<u32>().ok() };
        out.insert(row, lvl);
    }
    Ok(out)
}

/// A record's `lvl req`: a row outside the table names no record, so it adds nothing (module note).
fn record_level(table: Result<&HashMap<u16, Option<u32>>, &String>, row: u16) -> Result<u32, Unknown> {
    match table.map_err(|_| Unknown::QualityTableUnknown)?.get(&row) {
        None => Ok(0),
        Some(level) => level.ok_or(Unknown::CellNotNumber),
    }
}

/// itemtypes.txt `Class` code -> item-modifiers.json key of the class line (module note, installed keys).
const CLASS_ONLY_KEYS: [(&str, &str); 8] = [
    ("ama", "AmaOnly"),
    ("sor", "SorOnly"),
    ("nec", "NecOnly"),
    ("pal", "PalOnly"),
    ("bar", "BarOnly"),
    ("dru", "DruOnly"),
    ("ass", "AssOnly"),
    ("war", "WarOnly"),
];

/// Why a line is not published.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unknown {
    /// No base code on the wire yet.
    NoCode,
    /// No weapons / armor / misc row for the code.
    NoBaseRow,
    /// The requirement cell is not a number or its column is missing (`ItemRules::notes`).
    CellNotNumber,
    /// A quality with an unknown level rule (tempered), an invalid id or no decoded value.
    Quality(Option<ItemQuality>),
    /// The affixes of a magic / rare / crafted item are not known (`crate::item_affixes::AffixGap`).
    Affixes(AffixGap),
    /// A magicprefix / magicsuffix / automagic table was not read.
    AffixTableUnknown,
    /// An affix wire id outside its table.
    AffixRecordUnknown,
    /// experience.txt `MaxLvl` was not read (the crafted cap).
    MaxLevelUnknown,
    FlagsUnknown,
    Unidentified,
    /// A unique / set item whose row was not decoded.
    QualityRowUnknown,
    /// The uniqueitems / setitems table was not read.
    QualityTableUnknown,
    /// A classic character's unique with a level, and the item format the rule reads not seen.
    ClassicUnique,
    /// Whether the character is an expansion character is not known.
    GameModeUnknown,
    /// The stat lists were not decoded (or not completely).
    StatListsUnknown,
    /// The skills.txt table was not read (an item carrying `item_singleskill` / `item_nonclassskill`).
    SkillTableUnknown,
    /// An `item_nonclassskill` skill whose `charclass` is outside the classic class bound or not a playerclass.txt
    /// code (module note).
    SkillClassUnresolved,
    /// Socketed, and the filled count is not decoded or does not match the socketed children.
    SocketsUnknown,
    /// A socketed child (unit id) without a confirmed level.
    SocketedChild(u32),
    /// gems.txt, properties.txt or the base tables' `gemapplytype` were not read (a filled socket).
    SocketTableUnknown,
    /// A gem / rune in a parent whose base row has no `gemapplytype` of 0..=2.
    GemApplyUnknown,
    /// A gem mod without a properties.txt code, or one that sets a read stat with a range or another `func`.
    GemModUnknown,
    /// A socket filler (unit id) that is no gem / rune and has no complete own lists (compact, unidentified, not
    /// decoded).
    SocketFiller(u32),
    /// A set bonus list (active only with that bonus) carries `item_req_percent`, `item_levelreq` or a skill stat.
    SetBonusChangesIt,
    /// The character's class (or its playerclass.txt code) is not known.
    ClassUnknown,
    /// The class has a requirement mastery ([`REQUIREMENT_MASTERY_CLASSES`]).
    RequirementMastery,
    /// The base row's class is not known (an unknown item type or no `Class` column).
    ItemClassUnknown,
    /// A class code without an installed class line key ([`CLASS_ONLY_KEYS`]).
    ClassLineUnknown,
}

/// One requirement line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    Shown(Requirement),
    /// Confirmed 0: no line (module note, HYPOTHESIS).
    Zero,
    Unknown(Unknown),
}

impl Line {
    /// What item_tooltip draws: only a shown line.
    fn shown(self) -> Option<Requirement> {
        match self {
            Line::Shown(r) => Some(r),
            Line::Zero | Line::Unknown(_) => None,
        }
    }
}

/// The class line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ClassLine {
    Shown(ClassOnly),
    /// Not a class item: no line.
    EveryClass,
    Unknown(Unknown),
}

/// The requirement lines of one item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Lines {
    level: Line,
    strength: Line,
    dexterity: Line,
    class: ClassLine,
}

impl Lines {
    fn unknown(why: Unknown) -> Self {
        let line = Line::Unknown(why);
        Lines { level: line, strength: line, dexterity: line, class: ClassLine::Unknown(why) }
    }

    /// Sets the tooltip's requirement fields (`None` for every line not shown).
    fn fill(&self, facts: &mut ItemFacts<'_>) {
        facts.required_level = self.level.shown().filter(|r| r.value > 1);
        facts.required_strength = self.strength.shown();
        facts.required_dexterity = self.dexterity.shown();
        facts.class_only = match self.class {
            ClassLine::Shown(c) => Some(c),
            ClassLine::EveryClass | ClassLine::Unknown(_) => None,
        };
    }
}

/// The installed facts this module needs: `ItemRules` (prep HOOK accessors `requirement_cells` /
/// `class_code` / `class_requirement`) with [`QualityLevels`], or an authored test fixture.
trait RequirementTables {
    /// `levelreq`, `reqstr`, `reqdex` of the base row (`None` field: not a number / no column); `None`: no row.
    fn base_requirements(&self, code: &str) -> Option<[Option<u32>; 3]>;
    /// playerclass.txt `Code` of a class id (`PlayerStats::class`).
    fn class_code(&self, id: u8) -> Option<&str>;
    /// The class code of a class item's base row: `Some(None)` every class, `None` not known.
    fn item_class(&self, code: &str) -> Option<Option<&str>>;
    fn is_weapon(&self, code: &str) -> Option<bool>;
    /// `lvl req` of a uniqueitems / setitems record ([`record_level`]).
    fn quality_level(&self, kind: QualityKind, row: u16) -> Result<u32, Unknown>;
    /// skills.txt `reqlevel` / `charclass` of a skill ([`skill_record`]).
    fn skill_level(&self, skill: u32) -> Result<Option<(i32, Option<&str>)>, Unknown>;
    /// The affix record of a wire id above 0 ([`affix_record`]).
    fn affix(&self, table: AffixTable, wire: u16) -> Result<&AffixRow, Unknown>;
    /// Maximum level from the first class column in experience.txt.
    fn max_level(&self) -> Result<u32, Unknown>;
    /// What gem / rune `filler` adds in a socket of base `parent` ([`gem_stats`]); `Ok(None)`: not a gem or rune.
    fn gem_stats(&self, filler: &str, parent: &str) -> Result<Option<FillerStats>, Unknown>;
}

/// The installed tables of one publish.
struct Tables<'a> {
    rules: &'a ItemRules,
    levels: &'a QualityLevels,
}

impl RequirementTables for Tables<'_> {
    fn base_requirements(&self, code: &str) -> Option<[Option<u32>; 3]> {
        self.rules.requirement_cells(code)
    }
    fn class_code(&self, id: u8) -> Option<&str> {
        self.rules.class_code(id)
    }
    fn item_class(&self, code: &str) -> Option<Option<&str>> {
        self.rules.class_requirement(code)
    }
    fn is_weapon(&self, code: &str) -> Option<bool> {
        self.rules.is_weapon(code)
    }
    fn quality_level(&self, kind: QualityKind, row: u16) -> Result<u32, Unknown> {
        record_level(
            match kind {
                QualityKind::Unique => self.levels.uniques.as_ref(),
                QualityKind::Set => self.levels.sets.as_ref(),
            },
            row,
        )
    }
    fn skill_level(&self, skill: u32) -> Result<Option<(i32, Option<&str>)>, Unknown> {
        skill_record(self.levels.skills.as_ref(), skill)
    }
    fn affix(&self, table: AffixTable, wire: u16) -> Result<&AffixRow, Unknown> {
        affix_record(
            match table {
                AffixTable::Prefix => self.levels.prefixes.as_ref(),
                AffixTable::Suffix => self.levels.suffixes.as_ref(),
                AffixTable::Automagic => self.levels.automagic.as_ref(),
            },
            wire,
        )
    }
    fn max_level(&self) -> Result<u32, Unknown> {
        self.levels.max_level.as_ref().copied().map_err(|_| Unknown::MaxLevelUnknown)
    }
    fn gem_stats(&self, filler: &str, parent: &str) -> Result<Option<FillerStats>, Unknown> {
        let l = self.levels;
        gem_stats(l.gems.as_ref(), l.properties.as_ref(), l.gem_apply.as_ref(), filler, parent)
    }
}

/// The item fields the rules read.
#[derive(Clone, Copy, Debug)]
struct ItemInput<'a> {
    id: u32,
    code: Option<&'a str>,
    quality: Option<ItemQuality>,
    flags: Option<ItemFlags>,
    /// The uniqueitems / setitems record (`LiveItem::quality_row`).
    row: WireRow,
    tail: &'a InstanceTail,
    /// The magic / rare / crafted affixes (`crate::item_affixes::level_affixes`).
    affixes: Result<&'a LevelAffixes, AffixGap>,
    /// The item format of the same spawn (`HeaderFacts::format`); `None`: not seen.
    format: Option<u16>,
    /// Worn (`Place::Equipped`): the met state of socket strength / dexterity (module note).
    equipped: bool,
    /// The already qualified child requirement percent, excluding keys received as absolute host stats.
    merc_socket_percent: Option<i64>,
}

impl<'a> ItemInput<'a> {
    fn new(i: &'a LiveItem, facts: &'a LevelFacts) -> Self {
        let code = i.code.as_ref().map(|c| c.as_str());
        ItemInput {
            id: i.id,
            code,
            quality: i.quality,
            flags: i.flags,
            row: i.quality_row,
            tail: &i.tail,
            affixes: facts.affixes.as_ref().map_err(|gap| *gap),
            format: facts.format,
            equipped: matches!(i.place, Place::Equipped(_)),
            merc_socket_percent: None,
        }
    }
}

fn base_row(tables: &dyn RequirementTables, item: &ItemInput) -> Result<[Option<u32>; 3], Unknown> {
    tables.base_requirements(item.code.ok_or(Unknown::NoCode)?).ok_or(Unknown::NoBaseRow)
}

/// The requirement-changing stats of the item's own lists ([`CHANGING`] ids present).
fn changing_stats(tail: &InstanceTail) -> Result<Vec<u16>, Unknown> {
    match tail {
        InstanceTail::Compact => Ok(Vec::new()),
        InstanceTail::Decoded { tail, stats, .. } => match tail.stat_lists {
            StatLists::Empty => Ok(Vec::new()),
            StatLists::Present if stats.complete() => {
                let mut ids: Vec<u16> =
                    stats.lists.iter().flat_map(|l| l.stats.iter()).map(|s| s.id).filter(|id| CHANGING.contains(id)).collect();
                ids.sort_unstable();
                ids.dedup();
                Ok(ids)
            }
            _ => Err(Unknown::StatListsUnknown),
        },
        InstanceTail::NotDecoded | InstanceTail::Unresolved(_) => Err(Unknown::StatListsUnknown),
    }
}

/// The sum of `item_req_percent` over the item's always-active lists (module note).
fn requirement_percent(tail: &InstanceTail) -> Result<i64, Unknown> {
    always_active_sum(tail, STAT_ITEM_REQ_PERCENT)
}

/// The sum of stat `id` over the item's always-active lists ([`always_active`]).
fn always_active_sum(tail: &InstanceTail, id: u16) -> Result<i64, Unknown> {
    Ok(always_active(tail, id)?.iter().map(|&(_, value)| value).sum())
}

/// `(param, stat list value)` of every stat `id` in the item's always-active lists (`Base`, `Runeword`); a set bonus
/// list carrying it is unknown (module note).
fn always_active(tail: &InstanceTail, id: u16) -> Result<Vec<(u32, i64)>, Unknown> {
    match tail {
        InstanceTail::Compact => Ok(Vec::new()),
        InstanceTail::Decoded { tail, stats, .. } => match tail.stat_lists {
            StatLists::Empty => Ok(Vec::new()),
            StatLists::Present if stats.complete() => {
                let mut found = Vec::new();
                for list in &stats.lists {
                    for stat in list.stats.iter().filter(|s| s.id == id) {
                        match list.kind {
                            StatListKind::Set(_) => return Err(Unknown::SetBonusChangesIt),
                            StatListKind::Base | StatListKind::Runeword => found.push((stat.param, stat.internal())),
                        }
                    }
                }
                Ok(found)
            }
            _ => Err(Unknown::StatListsUnknown),
        },
        InstanceTail::NotDecoded | InstanceTail::Unresolved(_) => Err(Unknown::StatListsUnknown),
    }
}

/// The skill contribution is the highest skills.txt `reqlevel` of the item's
/// `item_singleskill` skills, and of its `item_nonclassskill` skills plus 6 unless the skill is of the player's class.
/// A negative `reqlevel` requires nothing.
fn skill_level(tables: &dyn RequirementTables, tail: &InstanceTail, player: Owner) -> Result<u32, Unknown> {
    use Unknown as U;
    let mut need = 0;
    for (skill, _) in always_active(tail, STAT_ITEM_SINGLESKILL)? {
        if let Some((level, _)) = tables.skill_level(skill)? {
            need = need.max(level);
        }
    }
    for (skill, _) in always_active(tail, STAT_ITEM_NONCLASSSKILL)? {
        let Some((level, class)) = tables.skill_level(skill)? else { continue };
        let own = match class {
            _ if player.is_mercenary => false,
            None => false,
            Some(code) => {
                let index = (0..=u8::MAX).find(|&id| tables.class_code(id) == Some(code)).ok_or(U::SkillClassUnresolved)?;
                let native_levitate = skill == u32::from(LEVITATE) && index == 7 && code == "war"
                    && player.stats.class == Some(7) && matches!(player.totals.levitation, Levitation::Native(_));
                if index >= CLASSIC_SKILL_CLASSES && !native_levitate {
                    return Err(U::SkillClassUnresolved);
                }
                player.stats.class.ok_or(U::ClassUnknown)? == index
            }
        };
        need = need.max(level.saturating_add(if own { 0 } else { 6 }));
    }
    Ok(need.max(0) as u32)
}

/// Add `base * percent / 100` truncated toward zero, then subtract 10 for ethereal items.
/// Clamp at zero and omit a zero requirement.
fn attribute_value(base: Option<u32>, percent: i64, ethereal: bool) -> Result<u32, Unknown> {
    let base = i64::from(base.ok_or(Unknown::CellNotNumber)?);
    let value = base + base * percent / 100 - if ethereal { 10 } else { 0 };
    Ok(u32::try_from(value.max(0)).unwrap_or(u32::MAX))
}

/// The decoded filled socket count.
fn filled(tail: &InstanceTail) -> Result<u8, Unknown> {
    match tail {
        InstanceTail::Decoded { sockets_filled, .. } => Ok(*sockets_filled),
        _ => Err(Unknown::SocketsUnknown),
    }
}

/// The decoded filled count of a socketed item, checked against its socketed children; 0 without `SOCKETED`.
fn socket_count(item: &ItemInput, flags: ItemFlags, children: &[ItemInput]) -> Result<u8, Unknown> {
    if !flags.has(ItemFlags::SOCKETED) {
        return Ok(0);
    }
    filled(item.tail).and_then(|n| if children.len() == usize::from(n) { Ok(n) } else { Err(Unknown::SocketsUnknown) })
}

/// Quality contribution to the required level.
fn quality_level(tables: &dyn RequirementTables, item: &ItemInput, player: Owner) -> Result<u32, Unknown> {
    use Unknown as U;
    let kind = match item.quality {
        _ if item.flags.is_some_and(|f| f.compact()) => return Ok(0),
        Some(ItemQuality::Inferior | ItemQuality::Normal | ItemQuality::Superior) => return Ok(0),
        Some(ItemQuality::Magic | ItemQuality::Rare) => return affix_level(tables, item, player),
        Some(ItemQuality::Crafted) => {
            // Add 10 + 3 per present affix and cap the result below `MaxLvl`.
            let affixes = item.affixes.map_err(U::Affixes)?;
            let count = u32::try_from(affixes.prefixes.len() + affixes.suffixes.len()).unwrap_or(u32::MAX);
            let level = affix_level(tables, item, player)?.saturating_add(10).saturating_add(count.saturating_mul(3));
            let max = tables.max_level()?;
            return Ok(if level >= max { max.saturating_sub(1) } else { level });
        }
        Some(ItemQuality::Unique) => QualityKind::Unique,
        Some(ItemQuality::Set) => QualityKind::Set,
        other => return Err(U::Quality(other)),
    };
    let level = match item.row {
        WireRow::Row(row) => tables.quality_level(kind, row)?,
        WireRow::NoRow => 0,
        WireRow::NotSent => return Err(U::Unidentified),
        WireRow::NotDecoded => return Err(U::QualityRowUnknown),
    };
    if kind == QualityKind::Unique && level > 0 {
        // Apply the unique level for expansion characters or items with format at least 1.
        let format = item.format.map(|f| f >= 1);
        return match (player.expansion, format) {
            (Some(true), _) | (_, Some(true)) => Ok(level),
            (Some(false), Some(false)) => Ok(0),
            (Some(false), None) => Err(U::ClassicUnique),
            (None, _) => Err(U::GameModeUnknown),
        };
    }
    Ok(level)
}

/// The highest affix level of a magic / rare / crafted item, never below 0 (module note): `classlevelreq` for an
/// affix of the player's class, else `levelreq`.
fn affix_level(tables: &dyn RequirementTables, item: &ItemInput, player: Owner) -> Result<u32, Unknown> {
    use Unknown as U;
    let affixes = item.affixes.map_err(U::Affixes)?;
    let ids = affixes
        .prefixes
        .iter()
        .map(|&id| (AffixTable::Prefix, id))
        .chain(affixes.suffixes.iter().map(|&id| (AffixTable::Suffix, id)))
        .chain(affixes.automagic.map(|id| (AffixTable::Automagic, id)));
    let mut need = 0i64;
    for (table, id) in ids {
        let row = tables.affix(table, id)?;
        let level = match row.class.as_deref() {
            _ if player.is_mercenary => row.levelreq,
            None => row.levelreq,
            Some(class) => {
                let own = player.stats.class.and_then(|c| tables.class_code(c)).ok_or(U::ClassUnknown)?;
                if own == class { row.classlevelreq } else { row.levelreq }
            }
        };
        need = need.max(level.ok_or(U::CellNotNumber)?);
    }
    Ok(u32::try_from(need).unwrap_or(u32::MAX))
}

/// Take the highest quality, base, socket and skill requirement, then add `item_levelreq`
/// from the always-active lists and clamp at zero.
fn required_level(
    tables: &dyn RequirementTables,
    item: &ItemInput,
    children: &[ItemInput],
    player: Owner,
) -> Result<u32, Unknown> {
    use Unknown as U;
    let flags = item.flags.ok_or(U::FlagsUnknown)?;
    if !flags.identified() {
        return Err(U::Unidentified);
    }
    let mut need = quality_level(tables, item, player)?.max(base_row(tables, item)?[0].ok_or(U::CellNotNumber)?);
    socket_count(item, flags, children)?;
    for child in children {
        need = need.max(child_level(tables, child, player).map_err(|_| U::SocketedChild(child.id))?);
    }
    need = need.max(skill_level(tables, item.tail, player)?);
    let levelreq = always_active_sum(item.tail, STAT_ITEM_LEVELREQ)?;
    Ok(u32::try_from((i64::from(need) + levelreq).max(0)).unwrap_or(u32::MAX))
}

/// A socketed child's own level ([`required_level`] without children); a child whose lists carry
/// `item_levelreq` stays unknown (module note).
fn child_level(tables: &dyn RequirementTables, child: &ItemInput, player: Owner) -> Result<u32, Unknown> {
    if changing_stats(child.tail)?.contains(&STAT_ITEM_LEVELREQ) {
        return Err(Unknown::SocketedChild(child.id));
    }
    required_level(tables, child, &[], player)
}

/// What socket filler `filler` adds to its parent `parent` (module note): a gem / rune its gems.txt mods by the
/// parent's `gemapplytype`, any other filler (a jewel) its own complete always-active lists.
fn filler_stats(
    tables: &dyn RequirementTables,
    parent: &ItemInput,
    filler: &ItemInput,
) -> Result<FillerStats, Unknown> {
    use Unknown as U;
    let unknown = U::SocketFiller(filler.id);
    let code = filler.code.ok_or(unknown)?;
    if let Some(stats) = tables.gem_stats(code, parent.code.ok_or(U::NoCode)?)? {
        return Ok(stats);
    }
    if matches!(filler.tail, InstanceTail::Compact) || !filler.flags.is_some_and(|f| f.identified()) {
        return Err(unknown);
    }
    let sum = |id| always_active_sum(filler.tail, id).map_err(|_| unknown);
    Ok(FillerStats { percent: sum(STAT_ITEM_REQ_PERCENT)?, strength: sum(STAT_STRENGTH)?, dexterity: sum(STAT_DEXTERITY)? })
}

fn line(need: Result<u32, Unknown>, met: impl FnOnce(u32) -> Option<bool>) -> Line {
    match need {
        Err(why) => Line::Unknown(why),
        Ok(0) => Line::Zero,
        Ok(v) => Line::Shown(Requirement { value: i64::from(v), met: met(v) }),
    }
}

/// The class line of `item` (module note): any quality and identification state, from the base row only.
fn class_line(tables: &dyn RequirementTables, item: &ItemInput, player: PlayerStats) -> ClassLine {
    let Some(code) = item.code else { return ClassLine::Unknown(Unknown::NoCode) };
    if tables.base_requirements(code).is_none() {
        return ClassLine::Unknown(Unknown::NoBaseRow);
    }
    match tables.item_class(code) {
        None => ClassLine::Unknown(Unknown::ItemClassUnknown),
        Some(None) => ClassLine::EveryClass,
        Some(Some(class)) => match CLASS_ONLY_KEYS.iter().find(|(c, _)| *c == class) {
            None => ClassLine::Unknown(Unknown::ClassLineUnknown),
            Some(&(_, key)) => {
                let met = player.class.and_then(|id| tables.class_code(id)).map(|own| own == class);
                ClassLine::Shown(ClassOnly { key, met })
            }
        },
    }
}

/// The requirement lines of `item` (module note). `children` are its tracked socket fillers (`LiveItems::socketed`).
fn requirement_lines(tables: &dyn RequirementTables, item: &ItemInput, children: &[ItemInput], player: Owner) -> Lines {
    Lines { class: class_line(tables, item, player.stats), ..attribute_lines(tables, item, children, player) }
}

/// The level / strength / dexterity lines (module note); the class line is set by [`requirement_lines`].
fn attribute_lines(tables: &dyn RequirementTables, item: &ItemInput, children: &[ItemInput], player: Owner) -> Lines {
    use Unknown as U;
    let base = match base_row(tables, item) {
        Ok(b) => b,
        Err(why) => return Lines::unknown(why),
    };
    // Publish level only when every term is known.
    let level = required_level(tables, item, children, player)
        .map(|need| if player.is_mercenary && need == 1 { 0 } else { need });

    // Strength / dexterity: every identified quality (module note); the percent and the ethereal flag.
    let attribute_gate = (|| {
        let flags = item.flags.ok_or(U::FlagsUnknown)?;
        if !flags.identified() {
            return Err(U::Unidentified);
        }
        let mut own = requirement_percent(item.tail)?;
        // Filled sockets: what every tracked filler adds (module note).
        let mut sockets = FillerStats::default();
        if socket_count(item, flags, children)? > 0 {
            if player.is_mercenary {
                sockets.percent = item.merc_socket_percent.ok_or(U::SocketTableUnknown)?;
            } else {
                for child in children {
                    sockets = sockets.plus(filler_stats(tables, item, child)?);
                }
            }
        }
        if !player.is_mercenary {
            let code = player.stats.class.and_then(|c| tables.class_code(c)).ok_or(U::ClassUnknown)?;
            if REQUIREMENT_MASTERY_CLASSES.contains(&code)
                && tables.is_weapon(item.code.ok_or(U::NoCode)?).ok_or(U::RequirementMastery)?
            {
                let Levitation::Native(percent) = player.totals.levitation else { return Err(U::RequirementMastery) };
                if player.stats.class != Some(7) {
                    return Err(U::RequirementMastery);
                }
                own += percent.ok_or(U::RequirementMastery)?;
            }
        }
        Ok((own + sockets.percent, flags.has(ItemFlags::ETHEREAL), sockets))
    })();
    let attribute = |value: Option<u32>| attribute_gate.and_then(|(percent, ethereal, _)| attribute_value(value, percent, ethereal));
    // A positive total must reach the requirement. Leave the result unknown if the total is missing
    // or a worn item's own socket bonus decides the comparison.
    let sockets = attribute_gate.map(|(_, _, s)| s).unwrap_or_default();
    let total_met = |total: Option<i32>, bonus: i64| {
        move |need: u32| {
            let reaches = |total: i64| total > 0 && total >= i64::from(need);
            let total = i64::from(total?);
            (!item.equipped || reaches(total) == reaches(total - bonus)).then(|| reaches(total))
        }
    };

    Lines {
        level: line(level, |need| player.stats.level.map(|l| l >= need)),
        strength: line(attribute(base[1]), total_met(player.totals.strength, sockets.strength)),
        dexterity: line(attribute(base[2]), total_met(player.totals.dexterity, sockets.dexterity)),
        class: ClassLine::EveryClass,
    }
}

/// An item whose requirements are compared with the local character:
/// - its own items: own 0x9C items, or 0x9D items of the local player unit (the same rule as play.rs `is_local`);
/// - a vendor's store items (the hover shows them while trading).
///
/// Active hireling equipment has a separate owner context in `build_view`.
fn relevant(holder: Holder, player: Option<u32>) -> bool {
    match holder {
        Holder::Own | Holder::Vendor => true,
        Holder::Unit { unit_type: 0, unit_id } => player == Some(unit_id),
        _ => false,
    }
}

/// Requirement lines by server item id for the character, store, and active hireling's gear.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequirementsView {
    lines: HashMap<u32, Lines>,
}

impl RequirementsView {
    /// Sets the tooltip's requirement fields of `item_id`. An item without an entry keeps them unset.
    pub fn fill(&self, item_id: u32, facts: &mut ItemFacts<'_>) {
        if let Some(lines) = self.lines.get(&item_id) {
            lines.fill(facts);
        }
    }

    /// True when any confirmed requirement (class, strength, dexterity, or level) of `item_id`
    /// is explicitly unmet (`met == Some(false)`).
    pub fn has_unmet(&self, item_id: u32) -> bool {
        let Some(lines) = self.lines.get(&item_id) else { return false };
        let unmet = |line: Line| matches!(line, Line::Shown(r) if r.met == Some(false));
        let class_unmet = matches!(lines.class, ClassLine::Shown(c) if c.met == Some(false));
        class_unmet || unmet(lines.level) || unmet(lines.strength) || unmet(lines.dexterity)
    }
}

/// Builds the view from the live items (no table read). `header`: `PriceWire::header` of each live item (module note).
fn build_view(
    tables: &dyn RequirementTables,
    items: &LiveItems,
    player: Option<u32>,
    stats: Owner,
    mercenary: Option<&HirelingView>,
    header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>,
) -> RequirementsView {
    let equipped = |i: &LiveItem| mercenary.and_then(|h| mercenary_item(i, h));
    let shown = |i: &LiveItem| relevant(i.holder, player) && !matches!(i.place, Place::Socket { .. }) || equipped(i).is_some();
    // A socket filler: held through its parent (`Holder::Parent`, the tracked 0x9D fillers of `LiveItems::socketed`).
    let filler = |i: &LiveItem| matches!(i.holder, Holder::Parent(_));
    // The affixes and format of every item the view reads: the shown items and every socket filler.
    let facts: HashMap<u32, LevelFacts> =
        items.items().filter(|i| shown(*i) || filler(*i)).map(|i| (i.id, LevelFacts::of(i, header))).collect();
    let lines = items
        .items()
        .filter(|i| shown(*i))
        .filter_map(|i| {
            let mut item = input(&facts, i)?;
            let mut owner = stats;
            let mut custody_current = true;
            if let Some((mercenary, view)) = equipped(i) {
                owner = Owner::mercenary(mercenary, stats.expansion);
                custody_current = mercenary_sockets_current(items, &item, view);
                if let HoverField::Value(children) = &view.hover.socket_properties {
                    item.merc_socket_percent = Some(children.iter().flat_map(|child| &child.stats)
                        .filter(|stat| stat.id == STAT_ITEM_REQ_PERCENT && stat.param == 0)
                        .map(|stat| stat.value).sum());
                }
            }
            // Stale or missing socket facts leave the input count short of the decoded filled count.
            let children = if custody_current { items.socketed(i.id) } else { Vec::new() };
            let children: Vec<_> = children.into_iter().filter_map(|c| input(&facts, c)).collect();
            Some((i.id, requirement_lines(tables, &item, &children, owner)))
        })
        .collect();
    RequirementsView { lines }
}

fn mercenary_item<'a>(item: &LiveItem, owner: &'a HirelingView) -> Option<(&'a HirelingView, &'a ItemView)> {
    let holder = Holder::Unit { unit_type: 1, unit_id: owner.unit };
    if item.holder != holder || item.last_action == ItemAction::Unequip {
        return None;
    }
    let Place::Equipped(slot) = item.place else { return None };
    let view = owner.equipment.iter().find(|view| view.id == item.id && view.location == Location::Equipment(slot))?;
    Some((owner, view))
}

fn mercenary_sockets_current(items: &LiveItems, item: &ItemInput, view: &ItemView) -> bool {
    if !item.flags.is_some_and(|flags| flags.socketed()) {
        return true;
    }
    let (Ok(filled), HoverField::Value(slots)) = (filled(item.tail), &view.hover.socket_items) else {
        return false;
    };
    let Some((occupied, free)) = slots.split_at_checked(usize::from(filled)) else { return false };
    items.socket_children_current(item.id)
        && occupied.iter().all(|slot| matches!(slot, HoverSocketSlot::Filled(_)))
        && free.iter().all(|slot| *slot == HoverSocketSlot::Empty)
}

/// The rule input of a live item whose level facts were gathered.
fn input<'a>(facts: &'a HashMap<u32, LevelFacts>, item: &'a LiveItem) -> Option<ItemInput<'a>> {
    facts.get(&item.id).map(|f| ItemInput::new(item, f))
}

/// The published view, rebuilt only when the item revision, the local player id, the player's values, the
/// strength / dexterity totals, hireling owner/level or the game mode change.
#[derive(Debug, Default)]
pub struct RequirementViews {
    key: Option<ViewKey>,
    view: Option<Arc<RequirementsView>>,
    levels: QualityLevels,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ViewKey {
    item_revision: u64,
    player: Option<u32>,
    stats: Owner,
    mercenary: Option<(u32, Option<u32>)>,
}

impl RequirementViews {
    /// Resolve the underlying rules anew for an owned runeword moving into an empty torso slot.
    pub fn check_torso_runeword(
        &self, rules: &ItemRules, items: &LiveItems, item: &LiveItem, stats: PlayerStats, totals: StatTotals,
    ) -> Result<(), EquipRefusal> {
        let flags = item.flags.ok_or(EquipRefusal::RequirementUnknown)?;
        if !items.is_local(item) || !matches!(item.place, Place::Cursor | Place::Bag { .. })
            || !items.entry(item).is_some_and(|row| row.table == d2r_assets::item_catalog::ItemTable::Armor
                && row.is_type("tors") && rules.torso_only(&row.type_code))
            || !flags.identified() || !flags.socketed() || !flags.has(ItemFlags::RUNEWORD)
            || flags.has(ItemFlags::BROKEN) || flags.has(ItemFlags::NO_EQUIP)
            || item.runeword.is_none() || !matches!(item.quality, Some(ItemQuality::Normal | ItemQuality::Superior))
        {
            return Err(EquipRefusal::RequirementUnknown);
        }
        if items.items().any(|other| items.is_local(other) && other.place == Place::Equipped(3)) {
            return Err(EquipRefusal::TorsoOccupied);
        }
        let InstanceTail::Decoded { sockets_filled, tail, stats: lists, .. } = &item.tail else {
            return Err(EquipRefusal::RequirementUnknown);
        };
        if tail.stop.is_some() || tail.sockets.value() != Some(*sockets_filled)
            || tail.stat_lists != StatLists::Present || !lists.complete()
            || lists.list(StatListKind::Base).is_none() || lists.list(StatListKind::Runeword).is_none()
        {
            return Err(EquipRefusal::RequirementUnknown);
        }
        let runes = items.filled_runeword_runes(item.id, *sockets_filled).ok_or(EquipRefusal::SocketsUnknown)?;
        // Plain parents and compact runes do not use quality or affix records.
        let plain = |_: &LiveItem| None;
        let parent = LevelFacts::of(item, &plain);
        let rune_facts: Vec<_> = runes.iter().map(|r| LevelFacts::of(r, &plain)).collect();
        let children: Vec<_> = runes.iter().zip(&rune_facts).map(|(r, f)| ItemInput::new(r, f)).collect();
        let owner = Owner { stats, totals, ..Owner::default() };
        let tables = Tables { rules, levels: &self.levels };
        let lines = requirement_lines(&tables, &ItemInput::new(item, &parent), &children, owner);
        admit_runeword_requirements(lines, owner)
    }

    /// The equip gate of an own identified magic / rare / crafted / set / unique item,
    /// which `ItemRules::equip_check` refuses as `QualityRequirements` (it reads the base row only). The tooltip's
    /// rule ([`requirement_lines`]: affix levels, `lvl req`, socketed items, skill terms, `item_levelreq`,
    /// `item_req_percent`, ethereal) is resolved anew; the item is admitted only when the class, level, strength
    /// and dexterity lines are all known and met, as the runeword torso route does. Any unknown term refuses: the
    /// 1.14d server can reject 0x1A as invalid when requirements fail. D2R parity is unverified.
    /// `header`: `PriceWire::header`, as [`Self::publish`] takes it.
    pub fn check_quality_item(
        &self, rules: &ItemRules, items: &LiveItems, item: &LiveItem, stats: PlayerStats, totals: StatTotals,
        expansion: Option<bool>, header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>,
    ) -> Result<(), EquipRefusal> {
        let flags = item.flags.ok_or(EquipRefusal::RequirementUnknown)?;
        if !items.is_local(item) || !flags.identified() || flags.has(ItemFlags::RUNEWORD)
            || flags.has(ItemFlags::BROKEN) || flags.has(ItemFlags::NO_EQUIP)
            || !matches!(item.quality, Some(ItemQuality::Magic | ItemQuality::Rare | ItemQuality::Crafted | ItemQuality::Set | ItemQuality::Unique))
        {
            return Err(EquipRefusal::RequirementUnknown);
        }
        let fillers = items.socketed(item.id);
        let parent = LevelFacts::of(item, header);
        let filler_facts: Vec<_> = fillers.iter().map(|f| LevelFacts::of(f, header)).collect();
        let children: Vec<_> = fillers.iter().zip(&filler_facts).map(|(f, facts)| ItemInput::new(f, facts)).collect();
        let owner = Owner { stats, totals, expansion, is_mercenary: false };
        let tables = Tables { rules, levels: &self.levels };
        let lines = requirement_lines(&tables, &ItemInput::new(item, &parent), &children, owner);
        admit_runeword_requirements(lines, owner)
    }

    /// Allow equipping Magic, Rare, Unique, Set, Crafted,
    /// and Runeword items (any slot, not only plain items or torso runewords) by running the full installed
    /// requirements (`requirement_lines`). `D2R_EQUIP_ALL_QUALITIES=0` restores legacy.
    pub fn check_equip(
        &self,
        rules: &ItemRules,
        items: &LiveItems,
        sockets_filled: Option<u8>,
        item: &LiveItem,
        stats: PlayerStats,
        totals: StatTotals,
        expansion: Option<bool>,
        header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>,
    ) -> Result<(), EquipRefusal> {
        let flags = item.flags.ok_or(EquipRefusal::RequirementUnknown)?;
        let broken_blocked = flags.has(ItemFlags::BROKEN) && !crate::live_items::broken_equip_on();
        if !items.is_local(item) || !flags.identified() || broken_blocked || flags.has(ItemFlags::NO_EQUIP) {
            return Err(EquipRefusal::RequirementUnknown);
        }
        let children_items: Vec<&LiveItem> = if flags.socketed() {
            let expected = match &item.tail {
                InstanceTail::Decoded { sockets_filled: n, .. } => Some(*n),
                _ => sockets_filled,
            }
            .ok_or(EquipRefusal::SocketsUnknown)?;
            let fillers: Vec<&LiveItem> = items.socketed(item.id);
            if fillers.len() != usize::from(expected) {
                return Err(EquipRefusal::SocketsUnknown);
            }
            fillers
        } else {
            Vec::new()
        };
        let parent = LevelFacts::of(item, header);
        let child_facts: Vec<_> = children_items.iter().map(|c| LevelFacts::of(c, header)).collect();
        let children: Vec<_> = children_items
            .iter()
            .zip(&child_facts)
            .map(|(c, f)| ItemInput::new(c, f))
            .collect();
        let owner = Owner { stats, totals, expansion, ..Owner::default() };
        let tables = Tables { rules, levels: &self.levels };
        let lines = requirement_lines(&tables, &ItemInput::new(item, &parent), &children, owner);
        admit_equip_requirements(lines, owner)
    }

    /// With the installed level tables ([`QualityLevels`]: uniqueitems / setitems `lvl req`, skills.txt, the
    /// affix tables and experience.txt `MaxLvl`); without game files the levels that need them stay unknown.
    pub fn load() -> Self {
        let levels = d2r_assets::gamefiles::active().map_or_else(QualityLevels::default, |files| QualityLevels::load(files));
        for note in levels.notes() {
            eprintln!("item requirements: {note}");
        }
        RequirementViews { levels, ..Self::default() }
    }

    /// `None` without installed item rules (no line is drawn). `totals`: the Advanced Stats totals
    /// (`ResistanceFeed::stat_totals`), read for strength / dexterity only; `expansion`: the session's character is
    /// an expansion character (the unique level rule); `header`: `merchant_price_view::PriceWire::header`, the
    /// complete-header facts of each live item (affixes and item format). The play reducer feeds the price wire right
    /// after `LiveItems::apply` on the same packets, so the item revision in the key covers its changes.
    pub fn publish(
        &mut self,
        rules: Option<&ItemRules>,
        items: &LiveItems,
        player: Option<u32>,
        stats: PlayerStats,
        totals: &[(u16, i32)],
        expansion: Option<bool>,
        mercenary: Option<&HirelingView>,
        header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>,
    ) -> Option<Arc<RequirementsView>> {
        self.publish_with_totals(rules, items, player, stats, StatTotals::from_totals(totals), expansion, mercenary, header)
    }

    /// Connected view. The complete comparison inputs are also part of the cache key.
    pub fn publish_with_totals(
        &mut self, rules: Option<&ItemRules>, items: &LiveItems, player: Option<u32>, stats: PlayerStats,
        totals: StatTotals, expansion: Option<bool>, mercenary: Option<&HirelingView>,
        header: &dyn Fn(&LiveItem) -> Option<HeaderFacts>,
    ) -> Option<Arc<RequirementsView>> {
        let rules = rules?;
        let stats = Owner { stats, totals, expansion, is_mercenary: false };
        let key = ViewKey {
            item_revision: items.revision(),
            player,
            stats,
            mercenary: mercenary.map(|h| (h.unit, h.level)),
        };
        if self.key != Some(key) || self.view.is_none() {
            let tables = Tables { rules, levels: &self.levels };
            self.view = Some(Arc::new(build_view(&tables, items, player, stats, mercenary, header)));
            self.key = Some(key);
        }
        self.view.clone()
    }
}

fn admit_runeword_requirements(lines: Lines, owner: Owner) -> Result<(), EquipRefusal> {
    match lines.class {
        ClassLine::EveryClass | ClassLine::Shown(ClassOnly { met: Some(true), .. }) => {}
        ClassLine::Shown(ClassOnly { met: Some(false), .. }) => return Err(EquipRefusal::WrongClass),
        _ => return Err(EquipRefusal::ClassUnknown),
    }
    let needed = |line| match line {
        Line::Zero => Ok(0),
        Line::Shown(Requirement { value, .. }) => u32::try_from(value).map_err(|_| EquipRefusal::RequirementUnknown),
        Line::Unknown(_) => Err(EquipRefusal::RequirementUnknown),
    };
    let level = owner.stats.level.ok_or(EquipRefusal::StatsUnknown)?;
    let positive = |total: Option<i32>| total.filter(|&v| v > 0).map(|v| v as u32).ok_or(EquipRefusal::StatsUnknown);
    let strength = positive(owner.totals.strength)?;
    let dexterity = positive(owner.totals.dexterity)?;
    let (l, s, d) = (needed(lines.level)?, needed(lines.strength)?, needed(lines.dexterity)?);
    if level < l { return Err(EquipRefusal::LevelTooLow { need: l, have: level }); }
    if strength < s { return Err(EquipRefusal::StrengthTooLow { need: s, have: strength }); }
    if dexterity < d { return Err(EquipRefusal::DexterityTooLow { need: d, have: dexterity }); }
    Ok(())
}

/// Kill-switch for admitting Magic/Rare/Unique/Set/Crafted/Runeword
/// equips through `RequirementViews::check_equip`. `D2R_EQUIP_ALL_QUALITIES=0` restores plain-only.
pub fn equip_all_qualities_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_EQUIP_ALL_QUALITIES").map_or(true, |v| v.trim() != "0"))
}

/// A runeword armour placed onto a worn torso item (the 0x1D swap) takes the equip rule instead of
/// the empty-slot torso route (Play's chest gate). D2R_TORSO_SWAP_PLACE=0 off.
pub fn torso_swap_place() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TORSO_SWAP_PLACE").map_or(true, |v| v.trim() != "0"))
}

/// Whether a torso placement of a runeword item takes the empty-slot torso route
/// ([`RequirementViews::check_torso_runeword`]). With a worn torso item (the 0x1D swap) and the switch on it does
/// not: the runeword then goes through the general equip rule, as the bag-move swap does.
pub fn torso_runeword_route(runeword: bool, torso_worn: bool, swap_place: bool) -> bool {
    runeword && !(swap_place && torso_worn)
}

fn admit_equip_requirements(lines: Lines, owner: Owner) -> Result<(), EquipRefusal> {
    match lines.class {
        ClassLine::EveryClass | ClassLine::Shown(ClassOnly { met: Some(true), .. }) => {}
        ClassLine::Shown(ClassOnly { met: Some(false), .. }) => return Err(EquipRefusal::WrongClass),
        _ => return Err(EquipRefusal::ClassUnknown),
    }
    let needed = |line| match line {
        Line::Zero => Ok(0),
        Line::Shown(Requirement { value, .. }) => u32::try_from(value).map_err(|_| EquipRefusal::RequirementUnknown),
        Line::Unknown(_) => Err(EquipRefusal::RequirementUnknown),
    };
    let (l, s, d) = (needed(lines.level)?, needed(lines.strength)?, needed(lines.dexterity)?);
    let level = owner.stats.level.ok_or(EquipRefusal::StatsUnknown)?;
    // A native reduction cannot rescue a nonpositive attribute, even at a zero requirement.
    if matches!(owner.totals.levitation, Levitation::Native(_)) {
        let positive = |total: Option<i32>, base: Option<u32>| total.map_or_else(|| base.is_some_and(|v| v > 0), |v| v > 0);
        if !positive(owner.totals.strength, owner.stats.strength) || !positive(owner.totals.dexterity, owner.stats.dexterity) {
            return Err(EquipRefusal::StatsUnknown);
        }
    }
    // Use complete stat totals when available; fall back to confirmed base attributes so an unrelated
    // unresolved stat elsewhere on the character never blocks equipping an item whose base requirements are met.
    let strength = owner
        .totals
        .strength
        .filter(|&v| v > 0)
        .map(|v| v as u32)
        .or(owner.stats.strength)
        .ok_or(EquipRefusal::StatsUnknown)?;
    let dexterity = owner
        .totals
        .dexterity
        .filter(|&v| v > 0)
        .map(|v| v as u32)
        .or(owner.stats.dexterity)
        .ok_or(EquipRefusal::StatsUnknown)?;
    if level < l { return Err(EquipRefusal::LevelTooLow { need: l, have: level }); }
    if strength < s { return Err(EquipRefusal::StrengthTooLow { need: s, have: strength }); }
    if dexterity < d { return Err(EquipRefusal::DexterityTooLow { need: d, have: dexterity }); }
    Ok(())
}

#[cfg(test)]
mod tests {
    //! AUTHORED fixture rows, codes and items (not installed data).
    use super::*;
    use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
    use d2_items::items::ItemTail;

    struct Fixture {
        bases: HashMap<&'static str, [Option<u32>; 3]>,
        classes: Vec<&'static str>,
        /// The class of a base row; a code that is absent here has an unknown class.
        item_classes: HashMap<&'static str, Option<&'static str>>,
        uniques: Result<HashMap<u16, Option<u32>>, String>,
        sets: Result<HashMap<u16, Option<u32>>, String>,
        skills: Result<HashMap<u16, SkillRow>, String>,
        prefixes: Result<Vec<AffixRow>, String>,
        suffixes: Result<Vec<AffixRow>, String>,
        automagic: Result<Vec<AffixRow>, String>,
        max_level: Result<u32, String>,
        gems: Result<HashMap<String, [Vec<GemMod>; 3]>, String>,
        properties: Result<HashMap<String, PropertyStats>, String>,
        gem_apply: Result<HashMap<String, Option<u8>>, String>,
    }

    /// A runeword armour placed onto a worn torso item
    /// (cursor 0x1D swap) leaves the empty-slot torso route, which answers `TorsoOccupied`, for the general equip rule;
    /// an empty torso keeps the route, and the off switch restores the old refusal path.
    #[test]
    fn torso_runeword_route_skips_a_worn_torso() {
        assert!(torso_runeword_route(true, false, true), "empty torso: the runeword torso route");
        assert!(!torso_runeword_route(true, true, true), "worn torso: the general equip rule (0x1D swap)");
        assert!(torso_runeword_route(true, true, false), "D2R_TORSO_SWAP_PLACE=0: the old route");
        assert!(!torso_runeword_route(false, false, true) && !torso_runeword_route(false, true, false));
    }

    fn gem_mod(code: &str, min: Option<i64>, max: Option<i64>) -> GemMod {
        GemMod { code: code.to_owned(), min, max }
    }

    fn affix(levelreq: Option<i64>, class: Option<&str>, classlevelreq: Option<i64>) -> AffixRow {
        AffixRow { levelreq, class: class.map(str::to_owned), classlevelreq }
    }

    fn skill(reqlevel: Option<i32>, charclass: Option<&str>) -> SkillRow {
        SkillRow { reqlevel, charclass: charclass.map(str::to_owned) }
    }

    impl RequirementTables for Fixture {
        fn base_requirements(&self, code: &str) -> Option<[Option<u32>; 3]> {
            self.bases.get(code).copied()
        }
        fn class_code(&self, id: u8) -> Option<&str> {
            self.classes.get(usize::from(id)).copied()
        }
        fn item_class(&self, code: &str) -> Option<Option<&str>> {
            self.item_classes.get(code).copied()
        }
        fn is_weapon(&self, code: &str) -> Option<bool> {
            self.bases.get(code).map(|_| code == "zw1")
        }
        fn quality_level(&self, kind: QualityKind, row: u16) -> Result<u32, Unknown> {
            record_level(if kind == QualityKind::Unique { self.uniques.as_ref() } else { self.sets.as_ref() }, row)
        }
        fn skill_level(&self, skill: u32) -> Result<Option<(i32, Option<&str>)>, Unknown> {
            skill_record(self.skills.as_ref(), skill)
        }
        fn affix(&self, table: AffixTable, wire: u16) -> Result<&AffixRow, Unknown> {
            let rows = match table {
                AffixTable::Prefix => self.prefixes.as_ref(),
                AffixTable::Suffix => self.suffixes.as_ref(),
                AffixTable::Automagic => self.automagic.as_ref(),
            };
            affix_record(rows, wire)
        }
        fn max_level(&self) -> Result<u32, Unknown> {
            self.max_level.as_ref().copied().map_err(|_| Unknown::MaxLevelUnknown)
        }
        fn gem_stats(&self, filler: &str, parent: &str) -> Result<Option<FillerStats>, Unknown> {
            gem_stats(self.gems.as_ref(), self.properties.as_ref(), self.gem_apply.as_ref(), filler, parent)
        }
    }

    fn fixture() -> Fixture {
        Fixture {
            bases: HashMap::from([
                ("zw1", [Some(5), Some(20), Some(0)]),
                ("zg1", [Some(3), Some(0), Some(0)]),
                ("zg2", [Some(12), Some(0), Some(0)]),
                ("zbad", [None, Some(1), Some(1)]),
                ("zo1", [Some(2), Some(0), Some(0)]),
                ("zr1", [Some(1), Some(63), Some(25)]),
                ("xhn", [Some(25), Some(92), Some(0)]),
                ("zx1", [Some(2), Some(0), Some(0)]),
                ("zs1", [Some(1), Some(30), Some(10)]),
                ("zg3", [Some(1), Some(0), Some(0)]),
                ("zg4", [Some(1), Some(0), Some(0)]),
                ("zg5", [Some(1), Some(0), Some(0)]),
                ("zj1", [Some(1), Some(0), Some(0)]),
            ]),
            // Index 7 ("w7") is past the classic skill class bound.
            classes: vec!["aaa", "sor", "war", "c3", "c4", "c5", "c6", "w7"],
            item_classes: HashMap::from([("zw1", None), ("zg1", None), ("zg2", None), ("zo1", Some("sor")), ("zx1", Some("zzz"))]),
            uniques: Ok(HashMap::from([(3, Some(29)), (4, Some(0)), (5, None)])),
            sets: Ok(HashMap::from([(7, Some(9))])),
            skills: Ok(HashMap::from([
                (0, skill(Some(1), None)),
                (54, skill(Some(18), Some("sor"))),
                (60, skill(Some(30), Some("w7"))),
                (61, skill(None, None)),
                (62, skill(Some(6), Some("zzz"))),
            ])),
            // Wire ids 1.. (record id - 1).
            prefixes: Ok(vec![affix(Some(3), None, Some(0)), affix(Some(12), None, Some(0)), affix(None, None, Some(0))]),
            suffixes: Ok(vec![affix(Some(5), None, Some(0)), affix(Some(20), Some("sor"), Some(14)), affix(Some(40), None, Some(0))]),
            automagic: Ok(vec![affix(Some(8), None, Some(0))]),
            max_level: Ok(99),
            // Sets: weapon, helm, shield. zg1: no read stat; zg2: ease -20 / str 6 / ease -15 (a Hel-like rune with a
            // helm strength mod); zg3: a rolled ease; zg4: a code without a property; zg5: all-stats-like 4.
            gems: Ok(HashMap::from([
                ("zg1".to_owned(), [vec![gem_mod("ac", Some(8), Some(8))], vec![], vec![]]),
                (
                    "zg2".to_owned(),
                    [
                        vec![gem_mod("ease", Some(-20), Some(-20))],
                        vec![gem_mod("str", Some(6), Some(6))],
                        vec![gem_mod("ease", Some(-15), Some(-15))],
                    ],
                ),
                ("zg3".to_owned(), [vec![gem_mod("ease", Some(-20), Some(-10))], vec![], vec![]]),
                ("zg4".to_owned(), [vec![gem_mod("nope", Some(1), Some(1))], vec![], vec![]]),
                ("zg5".to_owned(), [vec![gem_mod("all", Some(4), Some(4))], vec![], vec![]]),
            ])),
            properties: Ok(HashMap::from([
                ("ease".to_owned(), vec![(Some(1), "item_req_percent".to_owned())]),
                ("str".to_owned(), vec![(Some(1), "strength".to_owned())]),
                (
                    "all".to_owned(),
                    vec![(Some(1), "strength".to_owned()), (Some(3), "dexterity".to_owned()), (Some(3), "vitality".to_owned())],
                ),
                ("ac".to_owned(), vec![(Some(1), "armorclass".to_owned())]),
            ])),
            // zw1 a weapon, xhn a helm, zs1 a shield; zr1 has no row, zx1 a non-number cell.
            gem_apply: Ok(HashMap::from([
                ("zw1".to_owned(), Some(0)),
                ("xhn".to_owned(), Some(1)),
                ("zs1".to_owned(), Some(2)),
                ("zo1".to_owned(), Some(3)),
                ("zx1".to_owned(), None),
            ])),
        }
    }

    /// The level / strength / dexterity lines only.
    fn attributes(l: Lines) -> [Line; 3] {
        [l.level, l.strength, l.dexterity]
    }

    const ID: u32 = 0x40;
    /// Base strength / dexterity 25 / 10 (never compared) and no stat totals.
    const ME_STATS: PlayerStats = PlayerStats { class: Some(0), level: Some(4), strength: Some(25), dexterity: Some(10) };
    const ME: Owner = Owner { is_mercenary: false, stats: ME_STATS, totals: StatTotals { strength: None, dexterity: None, levitation: Levitation::Unavailable }, expansion: Some(true) };

    /// ME with other published values.
    fn with(stats: PlayerStats) -> Owner {
        Owner { stats, ..ME }
    }

    fn decoded(sockets_filled: u8, lists: StatLists, stats: ItemStats) -> InstanceTail {
        InstanceTail::Decoded { item_level: 10, sockets_filled, tail: ItemTail { stat_lists: lists, ..Default::default() }, stats }
    }
    fn empty() -> InstanceTail {
        decoded(0, StatLists::Empty, ItemStats::default())
    }
    fn with_stats(ids: &[u16], complete: bool) -> InstanceTail {
        let stats = ids.iter().map(|&id| ItemStat { id, param: 0, value: -20, val_shift: 0 }).collect();
        let list = StatList { kind: StatListKind::Base, stats, complete };
        let (stop, end_bit) = if complete {
            (None, Some(64))
        } else {
            (Some(d2_items::item_stats::StatStop::UnknownStat(500)), None)
        };
        decoded(0, StatLists::Present, ItemStats { lists: vec![list], stop, end_bit, trailing_bits: end_bit.map(|_| 3) })
    }
    /// Complete lists of `(kind, [(stat id, value)])`.
    fn lists_of(lists: &[(StatListKind, &[(u16, i64)])]) -> InstanceTail {
        let lists = lists
            .iter()
            .map(|(kind, stats)| StatList {
                kind: *kind,
                stats: stats.iter().map(|&(id, value)| ItemStat { id, param: 0, value, val_shift: 0 }).collect(),
                complete: true,
            })
            .collect();
        decoded(0, StatLists::Present, ItemStats { lists, stop: None, end_bit: Some(64), trailing_bits: Some(3) })
    }
    fn item<'a>(id: u32, code: &'a str, quality: ItemQuality, flags: u32, tail: &'a InstanceTail) -> ItemInput<'a> {
        let flags = Some(ItemFlags(ItemFlags::IDENTIFIED | flags));
        let affixes = Err(AffixGap::NoCompleteHeader);
        let row = WireRow::NotDecoded;
        ItemInput { id, code: Some(code), quality: Some(quality), flags, row, tail, affixes, format: None, equipped: false, merc_socket_percent: None }
    }
    fn shown(value: i64, met: Option<bool>) -> Line {
        Line::Shown(Requirement { value, met })
    }

    #[test]
    fn plain_item_shows_its_base_requirements_and_only_the_level_met_state_from_base_attributes() {
        let f = fixture();
        let tail = empty();
        let sword = item(ID, "zw1", ItemQuality::Normal, 0, &tail);
        let lines = requirement_lines(&f, &sword, &[], ME);
        assert_eq!(lines.level, shown(5, Some(false)), "level 4 < 5: red");
        assert_eq!(lines.strength, shown(20, None), "no stat totals: no met state");
        assert_eq!(lines.dexterity, Line::Zero, "a confirmed 0 draws no line");
        let weak = with(PlayerStats { strength: Some(0), ..ME_STATS });
        assert_eq!(requirement_lines(&f, &sword, &[], weak).strength, shown(20, None), "base strength is never compared");
        let unknown_level = with(PlayerStats { level: None, ..ME_STATS });
        assert_eq!(requirement_lines(&f, &sword, &[], unknown_level).level, shown(5, None));
        let compact = InstanceTail::Compact;
        let superior = item(ID, "zw1", ItemQuality::Superior, 0, &compact);
        assert_eq!(requirement_lines(&f, &superior, &[], ME).level, shown(5, Some(false)));
    }

    #[test]
    fn quality_dependent_unidentified_and_unknown_items_publish_nothing() {
        let f = fixture();
        let tail = empty();
        // Only level depends on quality. Strength and dexterity use the same rule across qualities.
        for q in [ItemQuality::Magic, ItemQuality::Rare, ItemQuality::Set, ItemQuality::Unique, ItemQuality::Crafted, ItemQuality::Tempered] {
            let lines = requirement_lines(&f, &item(ID, "zw1", q, 0, &tail), &[], ME);
            let why = match q {
                ItemQuality::Set | ItemQuality::Unique => Unknown::QualityRowUnknown,
                ItemQuality::Tempered => Unknown::Quality(Some(q)),
                _ => Unknown::Affixes(AffixGap::NoCompleteHeader),
            };
            assert_eq!(lines.level, Line::Unknown(why), "{q:?}");
            assert_eq!((lines.strength, lines.dexterity), (shown(20, None), Line::Zero), "{q:?}");
        }
        let rw = item(ID, "zw1", ItemQuality::Normal, ItemFlags::RUNEWORD, &tail);
        let lines = requirement_lines(&f, &rw, &[], ME);
        assert_eq!((lines.level, lines.strength), (shown(5, Some(false)), shown(20, None)), "no runeword term");
        let unid = ItemInput { flags: Some(ItemFlags(0)), ..item(ID, "zw1", ItemQuality::Normal, 0, &tail) };
        let lines = requirement_lines(&f, &unid, &[], ME);
        assert_eq!(attributes(lines), attributes(Lines::unknown(Unknown::Unidentified)), "no lists are sent");
        let no_flags = ItemInput { flags: None, ..item(ID, "zw1", ItemQuality::Normal, 0, &tail) };
        assert_eq!(requirement_lines(&f, &no_flags, &[], ME).strength, Line::Unknown(Unknown::FlagsUnknown));
        let no_row = item(ID, "zzz", ItemQuality::Normal, 0, &tail);
        assert_eq!(requirement_lines(&f, &no_row, &[], ME).level, Line::Unknown(Unknown::NoBaseRow));
        let bad = item(ID, "zbad", ItemQuality::Normal, 0, &tail);
        let lines = requirement_lines(&f, &bad, &[], ME);
        assert_eq!(lines.level, Line::Unknown(Unknown::CellNotNumber));
        assert_eq!(lines.strength, shown(1, None), "each cell stands alone");
        let not_decoded = InstanceTail::NotDecoded;
        let early = item(ID, "zw1", ItemQuality::Normal, 0, &not_decoded);
        assert_eq!(attributes(requirement_lines(&f, &early, &[], ME)), attributes(Lines::unknown(Unknown::StatListsUnknown)));
    }

    #[test]
    fn requirement_stats_in_the_items_own_lists_change_or_hide_their_lines() {
        let f = fixture();
        let incomplete = with_stats(&[], false);
        let it = item(ID, "zw1", ItemQuality::Superior, 0, &incomplete);
        assert_eq!(attributes(requirement_lines(&f, &it, &[], ME)), attributes(Lines::unknown(Unknown::StatListsUnknown)));
        let unrelated = with_stats(&[16, 75], true);
        let it = item(ID, "zw1", ItemQuality::Superior, 0, &unrelated);
        assert_eq!(requirement_lines(&f, &it, &[], ME).strength, shown(20, None));
        let pct = with_stats(&[STAT_ITEM_REQ_PERCENT], true);
        let lines = requirement_lines(&f, &item(ID, "zw1", ItemQuality::Superior, 0, &pct), &[], ME);
        assert_eq!(lines.strength, shown(16, None), "20 + 20 * -20 / 100");
        assert_eq!(lines.level, shown(5, Some(false)), "91 does not change the level");
        // Skill stats (with_stats writes param 0: the fixture's skill 0, reqlevel 1, no class): 107 adds its reqlevel
        // (max with the base 5), 97 adds it plus 6. Strength does not change.
        for (id, level) in [(STAT_ITEM_SINGLESKILL, 5), (STAT_ITEM_NONCLASSSKILL, 7)] {
            let t = with_stats(&[id], true);
            let lines = requirement_lines(&f, &item(ID, "zw1", ItemQuality::Superior, 0, &t), &[], ME);
            assert_eq!((lines.level, lines.strength), (shown(level, Some(false)), shown(20, None)), "{id}");
        }
        // item_levelreq adds (with_stats writes -20): 5 - 20 is below 0, so no line.
        let t = with_stats(&[STAT_ITEM_LEVELREQ], true);
        let lines = requirement_lines(&f, &item(ID, "zw1", ItemQuality::Superior, 0, &t), &[], ME);
        assert_eq!((lines.level, lines.strength), (Line::Zero, shown(20, None)));
    }

    #[test]
    fn requirement_percent_applies_the_original_ratio_to_every_identified_quality() {
        let f = fixture();
        // D2R forum t/137121: Cathan's Mesh upgraded to Mesh Armor (reqstr 92) with `ease` -50 shows Strength 46.
        let mesh_tail = lists_of(&[(StatListKind::Base, &[(31, 15), (STAT_ITEM_REQ_PERCENT, -50)])]);
        let mesh = item(ID, "xhn", ItemQuality::Set, 0, &mesh_tail);
        let lines = requirement_lines(&f, &mesh, &[], ME);
        assert_eq!((lines.strength, lines.dexterity), (shown(46, None), Line::Zero));
        assert_eq!(lines.level, Line::Unknown(Unknown::QualityRowUnknown), "this fixture item has no set row");
        // Truncated toward zero: 63 * -20 / 100 = -12.6 -> -12; 25 * -20 / 100 = -5.
        let ease = lists_of(&[(StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, -20)])]);
        let lines = requirement_lines(&f, &item(ID, "zr1", ItemQuality::Magic, 0, &ease), &[], ME);
        assert_eq!((lines.strength, lines.dexterity), (shown(51, None), shown(20, None)));
        // Runeword lists always apply; two lists add up.
        let both = lists_of(&[
            (StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, -20)]),
            (StatListKind::Runeword, &[(STAT_ITEM_REQ_PERCENT, -30)]),
        ]);
        let rw = item(ID, "zr1", ItemQuality::Normal, ItemFlags::RUNEWORD, &both);
        assert_eq!(requirement_lines(&f, &rw, &[], ME).strength, shown(32, None), "63 + 63 * -50 / 100 = 63 - 31");
        // A set bonus list is active only with that bonus: unknown.
        let bonus = lists_of(&[(StatListKind::Base, &[]), (StatListKind::Set(0), &[(STAT_ITEM_REQ_PERCENT, -20)])]);
        let lines = requirement_lines(&f, &item(ID, "zr1", ItemQuality::Set, 0, &bonus), &[], ME);
        assert_eq!(lines.strength, Line::Unknown(Unknown::SetBonusChangesIt));
        // A raise and a value pushed to 0 or below.
        let raise = lists_of(&[(StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, 50)])]);
        assert_eq!(requirement_lines(&f, &item(ID, "zr1", ItemQuality::Rare, 0, &raise), &[], ME).strength, shown(94, None));
        let gone = lists_of(&[(StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, -100)])]);
        assert_eq!(requirement_lines(&f, &item(ID, "zr1", ItemQuality::Unique, 0, &gone), &[], ME).strength, Line::Zero);
        // Apply the ethereal reduction after the percentage. 63 - 12 - 10 = 41 and 25 - 5 - 10 = 10.
        let lines = requirement_lines(&f, &item(ID, "zr1", ItemQuality::Magic, ItemFlags::ETHEREAL, &ease), &[], ME);
        assert_eq!((lines.strength, lines.dexterity), (shown(41, None), shown(10, None)));
    }

    #[test]
    fn strength_and_dexterity_compare_with_the_published_stat_totals() {
        let f = fixture();
        let tail = empty();
        // zr1: levelreq 1, reqstr 63, reqdex 25.
        let ring = item(ID, "zr1", ItemQuality::Normal, 0, &tail);
        let totals = |strength, dexterity| Owner { totals: StatTotals { strength, dexterity, ..Default::default() }, ..ME };
        let lines = requirement_lines(&f, &ring, &[], totals(Some(63), Some(24)));
        assert_eq!((lines.strength, lines.dexterity), (shown(63, Some(true)), shown(25, Some(false))), "equal: met; one short: red");
        let lines = requirement_lines(&f, &ring, &[], totals(Some(-5), None));
        assert_eq!((lines.strength, lines.dexterity), (shown(63, Some(false)), shown(25, None)), "0 or less fails; none: unknown");
        // The base attributes (ME 25 / 10) are not compared, the totals are.
        let lines = requirement_lines(&f, &ring, &[], totals(Some(70), Some(30)));
        assert_eq!((lines.strength, lines.dexterity, lines.level), (shown(63, Some(true)), shown(25, Some(true)), shown(1, Some(true))));
        // The value after the percent and the ethereal -10 is compared: 63 - 12 - 10 = 41, 25 - 5 - 10 = 10.
        let ease = lists_of(&[(StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, -20)])]);
        let eth = item(ID, "zr1", ItemQuality::Magic, ItemFlags::ETHEREAL, &ease);
        let lines = requirement_lines(&f, &eth, &[], totals(Some(41), Some(9)));
        assert_eq!((lines.strength, lines.dexterity), (shown(41, Some(true)), shown(10, Some(false))));
        // Unknown and zero lines stay unknown / hidden whatever the totals.
        let unid = ItemInput { flags: Some(ItemFlags(0)), ..ring };
        let lines = requirement_lines(&f, &unid, &[], totals(Some(99), Some(99)));
        let unidentified = Line::Unknown(Unknown::Unidentified);
        assert_eq!((lines.strength, lines.dexterity), (unidentified, unidentified));
        let sword = item(ID, "zw1", ItemQuality::Normal, 0, &tail);
        assert_eq!(requirement_lines(&f, &sword, &[], totals(Some(5), Some(5))).dexterity, Line::Zero);
        // From the Advanced Stats list: stats 0 and 2 only; an absent stat (unknown or a complete 0) has no total.
        let all = StatTotals::from_totals(&[(0, 41), (1, 5), (2, 30), (7, 99)]);
        assert_eq!(all, StatTotals { strength: Some(41), dexterity: Some(30), ..Default::default() });
        assert_eq!(StatTotals::from_totals(&[(2, 30)]), StatTotals { strength: None, dexterity: Some(30), ..Default::default() });
        assert_eq!(StatTotals::from_totals(&[]), StatTotals::default());
    }

    #[test]
    fn unique_set_runeword_and_upgraded_levels_follow_the_original_required_level() {
        let f = fixture();
        let tail = empty();
        let level = |f: &Fixture, item: ItemInput, player| requirement_lines(f, &item, &[], player).level;
        let rowed = |quality, row| ItemInput { row, ..item(ID, "zw1", quality, 0, &tail) };
        let at = |level| with(PlayerStats { level: Some(level), ..ME_STATS });
        // Unique (expansion character): the record's lvl req, max with the base levelreq 5.
        assert_eq!(level(&f, rowed(ItemQuality::Unique, WireRow::Row(3)), ME), shown(29, Some(false)));
        assert_eq!(level(&f, rowed(ItemQuality::Unique, WireRow::Row(3)), at(29)), shown(29, Some(true)));
        assert_eq!(level(&f, rowed(ItemQuality::Unique, WireRow::Row(4)), ME), shown(5, Some(false)), "lvl req 0: the base");
        // Set: the record's lvl req 9.
        assert_eq!(level(&f, rowed(ItemQuality::Set, WireRow::Row(7)), at(10)), shown(9, Some(true)));
        // No record (4095) or a row outside the table: no quality term, the base.
        for row in [WireRow::NoRow, WireRow::Row(99)] {
            assert_eq!(level(&f, rowed(ItemQuality::Unique, row), ME), shown(5, Some(false)), "{row:?}");
            assert_eq!(level(&f, rowed(ItemQuality::Set, row), ME), shown(5, Some(false)), "{row:?}");
        }
        // Unknown: a non-number cell, a table not read, a classic or unknown game mode for a unique with a level.
        let u = |why| Line::Unknown(why);
        assert_eq!(level(&f, rowed(ItemQuality::Unique, WireRow::Row(5)), ME), u(Unknown::CellNotNumber));
        let classic = Owner { expansion: Some(false), ..ME };
        assert_eq!(level(&f, rowed(ItemQuality::Unique, WireRow::Row(3)), classic), u(Unknown::ClassicUnique));
        assert_eq!(level(&f, rowed(ItemQuality::Unique, WireRow::Row(4)), classic), shown(5, Some(false)), "no level: no format question");
        assert_eq!(level(&f, rowed(ItemQuality::Set, WireRow::Row(7)), classic), shown(9, Some(false)), "sets have no game mode rule");
        let unknown_mode = Owner { expansion: None, ..ME };
        assert_eq!(level(&f, rowed(ItemQuality::Unique, WireRow::Row(3)), unknown_mode), u(Unknown::GameModeUnknown));
        let unread = Fixture { uniques: Err("not read".into()), ..fixture() };
        assert_eq!(level(&unread, rowed(ItemQuality::Unique, WireRow::Row(3)), ME), u(Unknown::QualityTableUnknown));
        // An upgrade recipe's item_levelreq (cubemain `levelreq`) adds: 29 + 7 = 36; in a set bonus list it is unknown.
        let up = lists_of(&[(StatListKind::Base, &[(STAT_ITEM_LEVELREQ, 7)])]);
        let upgraded = ItemInput { row: WireRow::Row(3), ..item(ID, "zw1", ItemQuality::Unique, 0, &up) };
        assert_eq!(level(&f, upgraded, ME), shown(36, Some(false)));
        let bonus = lists_of(&[(StatListKind::Base, &[]), (StatListKind::Set(0), &[(STAT_ITEM_LEVELREQ, 7)])]);
        let set_bonus = ItemInput { row: WireRow::Row(7), ..item(ID, "zw1", ItemQuality::Set, 0, &bonus) };
        assert_eq!(level(&f, set_bonus, ME), u(Unknown::SetBonusChangesIt));
        // Runeword: no runeword term; its runes' levels (zg1 3, zg2 12). A compact child without a quality on the wire
        // counts as normal.
        let rw_tail = decoded(2, StatLists::Empty, ItemStats::default());
        let rw = item(ID, "zw1", ItemQuality::Normal, ItemFlags::RUNEWORD | ItemFlags::SOCKETED, &rw_tail);
        let compact = InstanceTail::Compact;
        let bare = ItemInput { quality: None, ..item(2, "zg2", ItemQuality::Normal, ItemFlags::COMPACT_SAVE, &compact) };
        let runes = [item(1, "zg1", ItemQuality::Normal, 0, &compact), bare];
        assert_eq!(requirement_lines(&f, &rw, &runes, at(12)).level, shown(12, Some(true)));
        // A socketed unique jewel's own level counts; a child carrying item_levelreq stays unknown.
        let facet = ItemInput { row: WireRow::Row(3), ..item(2, "zg2", ItemQuality::Unique, 0, &compact) };
        assert_eq!(requirement_lines(&f, &rw, &[runes[0], facet], ME).level, shown(29, Some(false)));
        let child_up = ItemInput { id: 2, ..upgraded };
        assert_eq!(requirement_lines(&f, &rw, &[runes[0], child_up], ME).level, u(Unknown::SocketedChild(2)));
        // Missing headers leave affix gaps for magic, rare and crafted items. Tempered rules are unknown.
        for q in [ItemQuality::Magic, ItemQuality::Rare, ItemQuality::Crafted] {
            assert_eq!(level(&f, item(ID, "zw1", q, 0, &tail), ME), u(Unknown::Affixes(AffixGap::NoCompleteHeader)));
        }
        assert_eq!(level(&f, item(ID, "zw1", ItemQuality::Tempered, 0, &tail), ME), u(Unknown::Quality(Some(ItemQuality::Tempered))));
        // The unique gate: an expansion character or an item format of at least 1; otherwise no quality term.
        let formatted = |format| ItemInput { format, ..rowed(ItemQuality::Unique, WireRow::Row(3)) };
        assert_eq!(level(&f, formatted(Some(101)), classic), shown(29, Some(false)), "format 101 on a classic character");
        assert_eq!(level(&f, formatted(Some(0)), classic), shown(5, Some(false)), "format 0, classic: the base");
        assert_eq!(level(&f, formatted(None), classic), u(Unknown::ClassicUnique));
        assert_eq!(level(&f, formatted(Some(1)), unknown_mode), shown(29, Some(false)));
        assert_eq!(level(&f, formatted(Some(0)), unknown_mode), u(Unknown::GameModeUnknown));
    }

    #[test]
    fn magic_rare_and_crafted_levels_read_their_affixes() {
        let f = fixture();
        let tail = empty();
        let affixes = |prefixes: &[u16], suffixes: &[u16], automagic| {
            LevelAffixes { prefixes: prefixes.to_vec(), suffixes: suffixes.to_vec(), automagic }
        };
        let level = |f: &Fixture, quality, a: &LevelAffixes, player| {
            let it = ItemInput { affixes: Ok(a), ..item(ID, "zw1", quality, 0, &tail) };
            requirement_lines(f, &it, &[], player).level
        };
        let u = |why| Line::Unknown(why);
        let sorc = with(PlayerStats { class: Some(1), ..ME_STATS });
        // Magic: max of the prefix, the suffix and the automagic affix, max with the base levelreq 5.
        assert_eq!(level(&f, ItemQuality::Magic, &affixes(&[2], &[1], None), ME), shown(12, Some(false)));
        assert_eq!(level(&f, ItemQuality::Magic, &affixes(&[1], &[], Some(1)), ME), shown(8, Some(false)));
        assert_eq!(level(&f, ItemQuality::Magic, &affixes(&[], &[], None), ME), shown(5, Some(false)), "no affix: the base");
        // A class affix: classlevelreq for its class, levelreq for the others; the class must be known.
        assert_eq!(level(&f, ItemQuality::Magic, &affixes(&[], &[2], None), ME), shown(20, Some(false)));
        assert_eq!(level(&f, ItemQuality::Magic, &affixes(&[], &[2], None), sorc), shown(14, Some(false)));
        let nobody = with(PlayerStats { class: None, ..ME_STATS });
        assert_eq!(level(&f, ItemQuality::Magic, &affixes(&[], &[2], None), nobody), u(Unknown::ClassUnknown));
        let classless = affixes(&[2], &[1], None);
        assert_eq!(level(&f, ItemQuality::Magic, &classless, nobody), shown(12, Some(false)), "no class affix: no class needed");
        // Rare: every slot and the automagic affix.
        assert_eq!(level(&f, ItemQuality::Rare, &affixes(&[1, 2], &[3], Some(1)), ME), shown(40, Some(false)));
        let eight = with(PlayerStats { level: Some(8), ..ME_STATS });
        assert_eq!(level(&f, ItemQuality::Rare, &affixes(&[1], &[1], Some(1)), eight), shown(8, Some(true)));
        // Crafted: max(3, 5) + 10 + 3 * 2 = 21; 40 + 10 + 3 = 53; no affix: 10; capped at MaxLvl - 1.
        assert_eq!(level(&f, ItemQuality::Crafted, &affixes(&[1], &[1], None), ME), shown(21, Some(false)));
        assert_eq!(level(&f, ItemQuality::Crafted, &affixes(&[], &[3], None), ME), shown(53, Some(false)));
        assert_eq!(level(&f, ItemQuality::Crafted, &affixes(&[], &[], None), ME), shown(10, Some(false)));
        let low_cap = Fixture { max_level: Ok(20), ..fixture() };
        assert_eq!(level(&low_cap, ItemQuality::Crafted, &affixes(&[1], &[1], None), ME), shown(19, Some(false)));
        // Unknown: an id outside its table, a non-number cell, a table not read, the cap not read (crafted only).
        assert_eq!(level(&f, ItemQuality::Magic, &affixes(&[9], &[], None), ME), u(Unknown::AffixRecordUnknown));
        assert_eq!(level(&f, ItemQuality::Rare, &affixes(&[3], &[], None), ME), u(Unknown::CellNotNumber));
        let unread = Fixture { prefixes: Err("not read".into()), ..fixture() };
        assert_eq!(level(&unread, ItemQuality::Magic, &affixes(&[1], &[], None), ME), u(Unknown::AffixTableUnknown));
        assert_eq!(level(&unread, ItemQuality::Magic, &affixes(&[], &[1], None), ME), shown(5, Some(false)), "only the tables read");
        let no_cap = Fixture { max_level: Err("not read".into()), ..fixture() };
        assert_eq!(level(&no_cap, ItemQuality::Crafted, &affixes(&[1], &[], None), ME), u(Unknown::MaxLevelUnknown));
        assert_eq!(level(&no_cap, ItemQuality::Magic, &affixes(&[1], &[], None), ME), shown(5, Some(false)));
        // Gaps from item_affixes stay unknown, never 0.
        for gap in [AffixGap::NoCompleteHeader, AffixGap::RareSlotsNotSent, AffixGap::MagicNamesNotDecoded] {
            let it = ItemInput { affixes: Err(gap), ..item(ID, "zw1", ItemQuality::Rare, 0, &tail) };
            assert_eq!(requirement_lines(&f, &it, &[], ME).level, u(Unknown::Affixes(gap)), "{gap:?}");
        }
        // A socketed magic jewel's affix level counts for its parent; strength / dexterity are unchanged by affixes.
        let rw_tail = decoded(1, StatLists::Empty, ItemStats::default());
        let parent = item(ID, "zw1", ItemQuality::Normal, ItemFlags::SOCKETED, &rw_tail);
        let magic_jewel = affixes(&[2], &[], None);
        let jewel = ItemInput { affixes: Ok(&magic_jewel), ..item(2, "zg1", ItemQuality::Magic, 0, &tail) };
        assert_eq!(requirement_lines(&f, &parent, &[jewel], ME).level, shown(12, Some(false)));
        let it = ItemInput { affixes: Ok(&magic_jewel), ..item(ID, "zw1", ItemQuality::Magic, 0, &tail) };
        assert_eq!(requirement_lines(&f, &it, &[], ME).strength, shown(20, None));
    }

    #[test]
    fn affix_and_experience_tables_follow_the_record_rules() {
        // AUTHORED rows in the installed column layout.
        let text = "\u{feff}Name\tversion\tlevelreq\tclassspecific\tclass\tclasslevelreq\n\
                    Sturdy\t0\t3\t\t\t\n\
                    Expansion\t\t\t\t\t\n\
                    of the Apprentice\t100\t20\tsor\tsor\t14\n\
                    Empty\t100\t\t\t\t\n\
                    Broken\t100\tx\t\t\t\n";
        let rows = parse_affixes(text).unwrap();
        let expected = vec![
            affix(Some(3), None, Some(0)),
            affix(Some(20), Some("sor"), Some(14)),
            affix(Some(0), None, Some(0)),
            affix(None, None, Some(0)),
        ];
        assert_eq!(rows, expected, "the Expansion row is not a record; empty cells are 0");
        assert_eq!(affix_record(Ok(&rows), 2), Ok(&rows[1]), "wire id 2 = record 1");
        assert_eq!(affix_record(Ok(&rows), 0), Err(Unknown::AffixRecordUnknown));
        assert_eq!(affix_record(Ok(&rows), 5), Err(Unknown::AffixRecordUnknown));
        assert_eq!(affix_record(Err(&"not read".to_owned()), 1), Err(Unknown::AffixTableUnknown));
        assert!(parse_affixes("Name\tlevelreq\tclass\nA\t1\t\n").is_err(), "no classlevelreq column");
        assert_eq!(parse_max_level("Level\tAmazon\tSorceress\nMaxLvl\t99\t99\n0\t0\t0\n"), Ok(99));
        assert!(parse_max_level("Level\tAmazon\n0\t0\n").is_err(), "no MaxLvl row");
        assert!(parse_max_level("Level\tAmazon\nMaxLvl\tx\n").is_err());
    }

    #[test]
    fn quality_level_tables_read_the_record_index_and_the_loader_rules() {
        // AUTHORED rows in the installed column layout (separator and heading rows without `*ID`, an empty cell).
        let text = "\u{feff}index\t*ID\tversion\tlvl\tlvl req\tcode\n\
                    The Gnasher\t0\t0\t7\t5\thax\n\
                    Expansion\t\t\t\t\t\n\
                    Armor\t\t\t\t\t\n\
                    Gore Ripper\t2\t100\t\t\t\n\
                    Broken\t3\t100\t1\tx\thax\n";
        let levels = parse_levels(text).unwrap();
        assert_eq!(levels, HashMap::from([(0, Some(5)), (2, Some(0)), (3, None)]));
        assert_eq!(record_level(Ok(&levels), 0), Ok(5));
        assert_eq!(record_level(Ok(&levels), 1), Ok(0), "no record under this id: no quality term");
        assert_eq!(record_level(Ok(&levels), 3), Err(Unknown::CellNotNumber));
        assert_eq!(record_level(Err(&"not read".to_owned()), 0), Err(Unknown::QualityTableUnknown));
        assert!(parse_levels("index\tlvl req\nA\t1\n").is_err(), "no *ID column");
        assert_eq!(QualityLevels::default().notes().len(), 10);
    }

    #[test]
    fn parse_levels_resolves_blank_id_cells_in_unique_and_set_tables() {
        let uniques = "\u{feff}index\t*ID\tversion\tlvl\tlvl req\tcode\n\
                       The Gnasher\t\t0\t7\t5\thax\n\
                       Expansion\t\t\t\t\t\n\
                       Coldkill\t\t100\t44\t36\t9ha\n\
                       Armor\t\t\t\t\t\n\
                       Peasant Crown\t\t100\t36\t28\txap\n\
                       Zero Req\t\t100\t1\t\thax\n\
                       Bad Req\t\t100\t1\tx\thax\n";
        let u_levels = parse_levels(uniques).unwrap();
        assert_eq!(u_levels, HashMap::from([(0, Some(5)), (1, Some(36)), (3, Some(28)), (4, Some(0)), (5, None)]));
        assert_eq!(record_level(Ok(&u_levels), 0), Ok(5));
        assert_eq!(record_level(Ok(&u_levels), 1), Ok(36));
        assert_eq!(record_level(Ok(&u_levels), 2), Ok(0));
        assert_eq!(record_level(Ok(&u_levels), 3), Ok(28));
        assert_eq!(record_level(Ok(&u_levels), 4), Ok(0));
        assert_eq!(record_level(Ok(&u_levels), 5), Err(Unknown::CellNotNumber));

        let sets = "\u{feff}index\t*ID\tset\titem\tlvl req\n\
                    Civerb's Ward\t\tCiverb's Vestments\tlrg\t9\n\
                    Expansion\t\t\t\t\n\
                    Aldur's Rhythm\t\tAldur's Watchtower\t9mt\t42\n\
                    Section Heading\t\t\t\t\n\
                    Natalya's Mark\t\tNatalya's Odium\t7qr\t79\n";
        let s_levels = parse_levels(sets).unwrap();
        assert_eq!(s_levels, HashMap::from([(0, Some(9)), (1, Some(42)), (3, Some(79))]));
        assert_eq!(record_level(Ok(&s_levels), 0), Ok(9));
        assert_eq!(record_level(Ok(&s_levels), 1), Ok(42));
        assert_eq!(record_level(Ok(&s_levels), 2), Ok(0));
        assert_eq!(record_level(Ok(&s_levels), 3), Ok(79));
    }

    #[test]
    fn skill_table_reads_the_skill_id_reqlevel_and_class() {
        // AUTHORED rows in the installed column layout (`*Id`, `charclass` and, later, `reqlevel`).
        let text = "\u{feff}skill\t*Id\tcharclass\tskilldesc\treqlevel\n\
                    Attack\t0\t\tattack\t1\n\
                    Teleport\t54\tsor\tteleport\t18\n\
                    SwapWeapons\t5\t\t\t\n\
                    Broken\t6\tama\t\tx\n\
                    Quest\t7\t\t\t-10\n\
                    \t\t\t\t\n";
        let skills = parse_skills(text).unwrap();
        let expected = HashMap::from([
            (0, skill(Some(1), None)),
            (54, skill(Some(18), Some("sor"))),
            (5, skill(Some(0), None)),
            (6, skill(None, Some("ama"))),
            (7, skill(Some(-10), None)),
        ]);
        assert_eq!(skills, expected, "empty reqlevel: 0; no *Id: left out");
        assert_eq!(skill_record(Ok(&skills), 54), Ok(Some((18, Some("sor")))));
        assert_eq!(skill_record(Ok(&skills), 1), Ok(None), "no record: skipped");
        assert_eq!(skill_record(Ok(&skills), 70_000), Ok(None), "past u16: no record");
        assert_eq!(skill_record(Ok(&skills), 6), Err(Unknown::CellNotNumber));
        assert_eq!(skill_record(Err(&"not read".to_owned()), 0), Err(Unknown::SkillTableUnknown));
        assert!(parse_skills("skill\t*Id\treqlevel\nA\t0\t1\n").is_err(), "no charclass column");
    }

    #[test]
    fn skill_stats_add_the_skill_reqlevel_and_six_for_another_class() {
        let f = fixture();
        /// Complete lists of `(kind, [(stat id, param)])`, value 1.
        fn skills_of(lists: &[(StatListKind, &[(u16, u32)])]) -> InstanceTail {
            let lists = lists
                .iter()
                .map(|(kind, stats)| StatList {
                    kind: *kind,
                    stats: stats.iter().map(|&(id, param)| ItemStat { id, param, value: 1, val_shift: 0 }).collect(),
                    complete: true,
                })
                .collect();
            decoded(0, StatLists::Present, ItemStats { lists, stop: None, end_bit: Some(64), trailing_bits: Some(3) })
        }
        let level = |f: &Fixture, tail: &InstanceTail, player| {
            requirement_lines(f, &item(ID, "zw1", ItemQuality::Superior, 0, tail), &[], player).level
        };
        let base = |stats: &[(u16, u32)]| skills_of(&[(StatListKind::Base, stats)]);
        let sorc = with(PlayerStats { class: Some(1), ..ME_STATS });
        let (single, other) = (STAT_ITEM_SINGLESKILL, STAT_ITEM_NONCLASSSKILL);
        // 107: the skill's reqlevel whatever the class (Teleport-like 54: sor, 18).
        assert_eq!(level(&f, &base(&[(single, 54)]), ME), shown(18, Some(false)));
        assert_eq!(level(&f, &base(&[(single, 54)]), with(PlayerStats { level: Some(18), ..ME_STATS })), shown(18, Some(true)));
        // 97: + 6 for another class, the reqlevel for the skill's own class; a skill without a class always + 6.
        assert_eq!(level(&f, &base(&[(other, 54)]), ME), shown(24, Some(false)), "class 0 aaa: 18 + 6");
        assert_eq!(level(&f, &base(&[(other, 54)]), sorc), shown(18, Some(false)));
        assert_eq!(level(&f, &base(&[(other, 0)]), sorc), shown(7, Some(false)), "1 + 6");
        // A negative reqlevel (a skill only items give) requires nothing: the base row's 5 stays.
        let mut quest = fixture();
        quest.skills.as_mut().unwrap().insert(63, skill(Some(-10), None));
        assert_eq!(level(&quest, &base(&[(other, 63), (single, 63)]), ME), shown(5, Some(false)));
        // The highest term wins; runeword lists count; item_levelreq adds after the max.
        assert_eq!(level(&f, &base(&[(other, 0), (other, 54)]), sorc), shown(18, Some(false)));
        let rw = skills_of(&[(StatListKind::Base, &[]), (StatListKind::Runeword, &[(other, 54)])]);
        assert_eq!(level(&f, &rw, ME), shown(24, Some(false)));
        assert_eq!(level(&f, &base(&[(other, 54), (STAT_ITEM_LEVELREQ, 0)]), sorc), shown(19, Some(false)), "18 + 1");
        // A skill id without a record adds nothing; a class index past the classic bound (w7) or a code playerclass
        // does not list stays unknown for 97, but 107 has no class check.
        assert_eq!(level(&f, &base(&[(other, 999)]), ME), shown(5, Some(false)));
        let u = |why| Line::Unknown(why);
        assert_eq!(level(&f, &base(&[(other, 60)]), ME), u(Unknown::SkillClassUnresolved));
        assert_eq!(level(&f, &base(&[(other, 62)]), ME), u(Unknown::SkillClassUnresolved));
        assert_eq!(level(&f, &base(&[(single, 60)]), ME), shown(30, Some(false)));
        let mut native = fixture();
        native.classes.swap(2, 7);
        native.skills.as_mut().unwrap().insert(LEVITATE, skill(Some(9), Some("war")));
        let grant = base(&[(other, u32::from(LEVITATE))]);
        let war = with(PlayerStats { class: Some(7), ..ME_STATS });
        assert_eq!(level(&native, &grant, war), u(Unknown::SkillClassUnresolved));
        let totals = StatTotals { levitation: Levitation::Native(Some(0)), ..war.totals };
        assert_eq!(level(&native, &grant, Owner { totals, ..war }), shown(9, Some(false)));
        // Unknown: a class skill with the player's class unknown, a non-number reqlevel, a set bonus list, an unread table.
        assert_eq!(level(&f, &base(&[(other, 54)]), with(PlayerStats { class: None, ..ME_STATS })), u(Unknown::ClassUnknown));
        assert_eq!(level(&f, &base(&[(other, 0)]), with(PlayerStats { class: None, ..ME_STATS })), shown(7, Some(false)), "the known player level is below seven even when the class is unknown");
        assert_eq!(level(&f, &base(&[(single, 61)]), ME), u(Unknown::CellNotNumber));
        let bonus = skills_of(&[(StatListKind::Base, &[]), (StatListKind::Set(0), &[(single, 54)])]);
        assert_eq!(level(&f, &bonus, ME), u(Unknown::SetBonusChangesIt));
        let unread = Fixture { skills: Err("not read".into()), ..fixture() };
        assert_eq!(level(&unread, &base(&[(single, 54)]), ME), u(Unknown::SkillTableUnknown));
        assert_eq!(level(&unread, &base(&[]), ME), shown(5, Some(false)), "no skill stat: the table is not needed");
    }

    #[test]
    fn socketed_items_take_the_highest_child_level_and_their_requirement_mods() {
        let f = fixture();
        let parent_tail = decoded(2, StatLists::Empty, ItemStats::default());
        let parent = item(ID, "zw1", ItemQuality::Normal, ItemFlags::SOCKETED, &parent_tail);
        let compact = InstanceTail::Compact;
        let kids = [item(1, "zg1", ItemQuality::Normal, 0, &compact), item(2, "zg2", ItemQuality::Normal, 0, &compact)];
        let lines = requirement_lines(&f, &parent, &kids, ME);
        assert_eq!(lines.level, shown(12, Some(false)));
        assert_eq!(lines.strength, shown(16, None), "weapon set: ease -20 on 20");
        let missing = requirement_lines(&f, &parent, &kids[..1], ME);
        assert_eq!(missing.level, Line::Unknown(Unknown::SocketsUnknown));
        assert_eq!(missing.strength, Line::Unknown(Unknown::SocketsUnknown));
        let jewel = [kids[0], item(3, "zg2", ItemQuality::Magic, 0, &compact)];
        assert_eq!(requirement_lines(&f, &parent, &jewel, ME).level, Line::Unknown(Unknown::SocketedChild(3)));
        let open_tail = decoded(0, StatLists::Empty, ItemStats::default());
        let open = item(ID, "zw1", ItemQuality::Normal, ItemFlags::SOCKETED, &open_tail);
        let lines = requirement_lines(&f, &open, &[], ME);
        assert_eq!((lines.level, lines.strength), (shown(5, Some(false)), shown(20, None)), "empty sockets change nothing");
    }

    #[test]
    fn socket_fillers_add_their_gem_set_or_own_lists_to_strength_and_dexterity() {
        let f = fixture();
        let compact = InstanceTail::Compact;
        let one = decoded(1, StatLists::Empty, ItemStats::default());
        let two = decoded(2, StatLists::Empty, ItemStats::default());
        let socketed = |code, tail| item(ID, code, ItemQuality::Normal, ItemFlags::SOCKETED, tail);
        let gem = |id, code| item(id, code, ItemQuality::Normal, 0, &compact);
        let attrs = |f: &Fixture, parent: &ItemInput, kids: &[ItemInput], player| {
            let l = requirement_lines(f, parent, kids, player);
            (l.strength, l.dexterity)
        };
        let u = |why| Line::Unknown(why);
        let strong = Owner { totals: StatTotals { strength: Some(30), dexterity: Some(10), ..Default::default() }, ..ME };
        // The set by the parent's gemapplytype: weapon ease -20, helm str 6 (no requirement change), shield ease -15.
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[gem(1, "zg2")], ME), (shown(16, None), Line::Zero));
        assert_eq!(attrs(&f, &socketed("xhn", &one), &[gem(1, "zg2")], ME), (shown(92, None), Line::Zero), "helm: str 6 only");
        let shield = attrs(&f, &socketed("zs1", &one), &[gem(1, "zg2")], strong);
        assert_eq!(shield, (shown(26, Some(true)), shown(9, Some(true))), "30 - 4, 10 - 1");
        // Two fillers add: ease -20 twice on 20 = 12; the parent's own ease adds as well (-20 - 20 - 20 = -60 -> 8).
        assert_eq!(attrs(&f, &socketed("zw1", &two), &[gem(1, "zg2"), gem(2, "zg2")], ME).0, shown(12, None));
        let eased = match lists_of(&[(StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, -20)])]) {
            InstanceTail::Decoded { item_level, tail, stats, .. } => InstanceTail::Decoded { item_level, sockets_filled: 2, tail, stats },
            other => other,
        };
        assert_eq!(attrs(&f, &socketed("zw1", &eased), &[gem(1, "zg2"), gem(2, "zg2")], ME).0, shown(8, None));
        // A gem without a read stat changes nothing; func 3 follows func 1 (all-stats: strength and dexterity).
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[gem(1, "zg1")], ME).0, shown(20, None));
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[gem(1, "zg5")], ME).0, shown(20, None), "strength 4 is no requirement");
        // A jewel (no gems.txt row): its own complete lists.
        let jewel_tail = lists_of(&[(StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, -50), (STAT_STRENGTH, 5)])]);
        let jewel = item(3, "zj1", ItemQuality::Magic, 0, &jewel_tail);
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[jewel], ME).0, shown(10, None));
        // Unknown: a rolled gem mod, a code without a property, an apply type outside 0..=2, no row, a non-number cell.
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[gem(1, "zg3")], ME).0, u(Unknown::GemModUnknown));
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[gem(1, "zg4")], ME).0, u(Unknown::GemModUnknown));
        assert_eq!(attrs(&f, &socketed("zo1", &one), &[gem(1, "zg2")], ME).0, u(Unknown::GemApplyUnknown));
        assert_eq!(attrs(&f, &socketed("zr1", &one), &[gem(1, "zg2")], ME).0, u(Unknown::GemApplyUnknown));
        assert_eq!(attrs(&f, &socketed("zx1", &one), &[gem(1, "zg2")], ME).0, u(Unknown::CellNotNumber));
        // A non-gem filler that is compact, unidentified or not completely decoded.
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[gem(4, "zj1")], ME).0, u(Unknown::SocketFiller(4)));
        let hidden = ItemInput { flags: Some(ItemFlags(0)), ..jewel };
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[hidden], ME).0, u(Unknown::SocketFiller(3)));
        let cut = with_stats(&[STAT_ITEM_REQ_PERCENT], false);
        let cut_jewel = item(5, "zj1", ItemQuality::Magic, 0, &cut);
        assert_eq!(attrs(&f, &socketed("zw1", &one), &[cut_jewel], ME).0, u(Unknown::SocketFiller(5)));
        // Tables not read: only when a socket is filled.
        let unread = Fixture { gems: Err("not read".into()), ..fixture() };
        assert_eq!(attrs(&unread, &socketed("zw1", &one), &[gem(1, "zg2")], ME).0, u(Unknown::SocketTableUnknown));
        let open = decoded(0, StatLists::Empty, ItemStats::default());
        assert_eq!(attrs(&unread, &socketed("zw1", &open), &[], ME).0, shown(20, None));
        let unread = Fixture { gem_apply: Err("not read".into()), ..fixture() };
        assert_eq!(attrs(&unread, &socketed("zw1", &one), &[gem(1, "zg2")], ME).0, u(Unknown::SocketTableUnknown));
        assert_eq!(attrs(&unread, &socketed("zw1", &one), &[jewel], ME).0, shown(10, None), "a jewel needs no gem table");
        // Met: a worn parent has no met state when its own fillers decide it; a stored one compares as usual.
        let str_jewel_tail = lists_of(&[(StatListKind::Base, &[(STAT_STRENGTH, 5)])]);
        let str_jewel = item(6, "zj1", ItemQuality::Magic, 0, &str_jewel_tail);
        let stored = socketed("zw1", &one);
        assert_eq!(attrs(&f, &stored, &[str_jewel], strong).0, shown(20, Some(true)));
        let worn = ItemInput { equipped: true, ..stored };
        let with = |strength| Owner { totals: StatTotals { strength: Some(strength), ..strong.totals }, ..ME };
        for (total, met) in [(30, Some(true)), (25, Some(true)), (24, None), (20, None), (19, Some(false))] {
            assert_eq!(attrs(&f, &worn, &[str_jewel], with(total)), (shown(20, met), Line::Zero), "strength {total}");
        }
        assert_eq!(attrs(&f, &worn, &[gem(1, "zg2")], strong).0, shown(16, Some(true)), "no socket strength: compared");
    }

    #[test]
    fn gem_property_and_apply_tables_follow_the_installed_columns() {
        // AUTHORED rows in the installed column layout.
        let mut header = vec!["name".to_owned(), "code".to_owned()];
        for set in GEM_SETS {
            for n in 1..=3 {
                for field in ["Code", "Param", "Min", "Max"] {
                    header.push(format!("{set}Mod{n}{field}"));
                }
            }
        }
        let row = |cells: &[&str]| {
            let mut all = vec![""; header.len()];
            all[..cells.len()].copy_from_slice(cells);
            all.join("\t")
        };
        let mut hel = vec!["Hel Rune", "r15", "ease", "", "-20", "-20"];
        hel.extend(vec![""; 8]);
        hel.extend(["ease", "", "-15", "-15"]);
        let text = format!("\u{feff}{}\n{}\n{}\n", header.join("\t"), row(&hel), row(&["Expansion"]));
        let gems = parse_gems(&text).unwrap();
        assert_eq!(gems.len(), 1, "a row without a code is no gem");
        let ease = |v| vec![gem_mod("ease", Some(v), Some(v))];
        assert_eq!(gems["r15"], [ease(-20), ease(-15), vec![]]);
        assert!(parse_gems("name\tcode\n").is_err(), "no mod columns");
        let props = "code\t*Id\tfunc1\tstat1\tset1\tval1\tfunc2\tstat2\tfunc3\tstat3\tfunc4\tstat4\tfunc5\tstat5\tfunc6\tstat6\tfunc7\tstat7\n\
                     ease\t75\t1\titem_req_percent\n\
                     all-stats\t251\t1\tstrength\t\t\t3\tenergy\t3\tdexterity\n\
                     dmg%\t17\t7\n";
        let props = parse_properties(props).unwrap();
        assert_eq!(props["ease"], vec![(Some(1), "item_req_percent".to_owned())]);
        assert_eq!(props["all-stats"].len(), 3);
        assert!(props["dmg%"].is_empty(), "a func without a stat names no stat");
        let apply = parse_gem_apply("name\tcode\tgemapplytype\nCap\tcap\t1\nBuckler\tbuc\t2\nX\txx\t\nY\tyy\tq\n\t\t\n").unwrap();
        assert_eq!(apply, HashMap::from([
            ("cap".to_owned(), Some(1)),
            ("buc".to_owned(), Some(2)),
            ("xx".to_owned(), Some(0)),
            ("yy".to_owned(), None),
        ]));
        assert!(parse_gem_apply("name\tcode\nCap\tcap\n").is_err());
    }

    #[test]
    fn levitation_combines_weapon_percentages_before_rounding() {
        let mut f = fixture();
        f.classes.swap(2, 7);
        f.bases.insert("zw1", [Some(5), Some(55), Some(39)]);
        let owner = Owner {
            stats: PlayerStats { class: Some(7), level: Some(40), ..ME_STATS },
            totals: StatTotals { strength: Some(50), dexterity: Some(36), levitation: Levitation::Native(Some(-10)) },
            ..ME
        };
        let plain = empty();
        let helm = item(ID, "xhn", ItemQuality::Normal, 0, &plain);
        assert_eq!(requirement_lines(&f, &helm, &[], owner).strength, shown(92, Some(false)));
        let mut eased = lists_of(&[(StatListKind::Base, &[(STAT_ITEM_REQ_PERCENT, -3)])]);
        let InstanceTail::Decoded { sockets_filled, .. } = &mut eased else { unreachable!() };
        *sockets_filled = 1;
        let sword = item(ID, "zw1", ItemQuality::Normal, ItemFlags::SOCKETED | ItemFlags::ETHEREAL, &eased);
        let compact = InstanceTail::Compact;
        let gem = item(1, "zg2", ItemQuality::Normal, 0, &compact);
        let lines = requirement_lines(&f, &sword, &[gem], owner);
        // Combine -3, -20 and -10 before truncating, then subtract ten for ethereal.
        assert_eq!((lines.strength, lines.dexterity), (shown(27, Some(true)), shown(17, Some(true))));
        assert_eq!(admit_equip_requirements(lines, owner), Ok(()));
        let bad = Owner { totals: StatTotals { dexterity: Some(0), ..owner.totals }, ..owner };
        assert_eq!(admit_equip_requirements(lines, bad), Err(EquipRefusal::StatsUnknown));
        let unknown = Owner { totals: StatTotals { levitation: Levitation::Native(None), ..owner.totals }, ..owner };
        assert_eq!(requirement_lines(&f, &helm, &[], unknown).strength, shown(92, Some(false)));
        assert_eq!(requirement_lines(&f, &sword, &[gem], unknown).strength, Line::Unknown(Unknown::RequirementMastery));
        assert!(matches!(requirement_lines(&f, &sword, &[], owner).strength, Line::Unknown(_)));
    }

    #[test]
    fn ethereal_lowers_attributes_by_ten_and_class_dependent_attributes_stay_unknown() {
        let f = fixture();
        let tail = empty();
        let eth = item(ID, "zw1", ItemQuality::Normal, ItemFlags::ETHEREAL, &tail);
        let lines = requirement_lines(&f, &eth, &[], ME);
        assert_eq!((lines.level, lines.strength), (shown(5, Some(false)), shown(10, None)), "20 - 10");
        assert_eq!(lines.dexterity, Line::Zero, "0 - 10: no line");
        let sword = item(ID, "zw1", ItemQuality::Normal, 0, &tail);
        let mastery = with(PlayerStats { class: Some(2), ..ME_STATS });
        assert_eq!(requirement_lines(&f, &sword, &[], mastery).class, ClassLine::EveryClass, "not a class item");
        assert_eq!(requirement_lines(&f, &sword, &[], mastery).strength, Line::Unknown(Unknown::RequirementMastery));
        let unknown = with(PlayerStats { class: None, ..ME_STATS });
        let lines = requirement_lines(&f, &sword, &[], unknown);
        assert_eq!((lines.level, lines.dexterity), (shown(5, Some(false)), Line::Unknown(Unknown::ClassUnknown)));
    }

    #[test]
    fn class_line_follows_the_base_row_for_every_quality_and_keeps_unknown_classes_out() {
        let f = fixture();
        let tail = empty();
        let sorc_only = |met| ClassLine::Shown(ClassOnly { key: "SorOnly", met });
        let orb = item(ID, "zo1", ItemQuality::Normal, 0, &tail);
        assert_eq!(requirement_lines(&f, &orb, &[], ME).class, sorc_only(Some(false)), "class 0 is aaa: red");
        let sorc = with(PlayerStats { class: Some(1), ..ME_STATS });
        assert_eq!(requirement_lines(&f, &orb, &[], sorc).class, sorc_only(Some(true)));
        let nobody = with(PlayerStats { class: Some(9), ..ME_STATS });
        assert_eq!(requirement_lines(&f, &orb, &[], nobody).class, sorc_only(None), "class code not known");
        // Quality, identification and runewords do not change the class of the base row.
        let unique = item(ID, "zo1", ItemQuality::Unique, 0, &tail);
        let lines = requirement_lines(&f, &unique, &[], sorc);
        assert_eq!((lines.class, lines.level), (sorc_only(Some(true)), Line::Unknown(Unknown::QualityRowUnknown)));
        let unid = ItemInput { flags: Some(ItemFlags(0)), ..item(ID, "zo1", ItemQuality::Magic, 0, &tail) };
        assert_eq!(requirement_lines(&f, &unid, &[], ME).class, sorc_only(Some(false)));
        // Unknown: a class code without a key, a row without a known class, no row, no code.
        assert_eq!(requirement_lines(&f, &item(ID, "zx1", ItemQuality::Normal, 0, &tail), &[], ME).class,
            ClassLine::Unknown(Unknown::ClassLineUnknown));
        assert_eq!(requirement_lines(&f, &item(ID, "zbad", ItemQuality::Normal, 0, &tail), &[], ME).class,
            ClassLine::Unknown(Unknown::ItemClassUnknown));
        assert_eq!(requirement_lines(&f, &item(ID, "zzz", ItemQuality::Normal, 0, &tail), &[], ME).class,
            ClassLine::Unknown(Unknown::NoBaseRow));
        let no_code = ItemInput { code: None, ..orb };
        assert_eq!(requirement_lines(&f, &no_code, &[], ME).class, ClassLine::Unknown(Unknown::NoCode));
        // Every installed itemtypes `Class` code has its installed key.
        for class in ["ama", "sor", "nec", "pal", "bar", "dru", "ass", "war"] {
            assert!(CLASS_ONLY_KEYS.iter().any(|(c, k)| *c == class && k.ends_with("Only")), "{class}");
        }
    }

    #[test]
    fn fill_sets_only_shown_lines_on_the_tooltip() {
        let lines = Lines {
            level: shown(5, Some(true)),
            strength: Line::Zero,
            dexterity: Line::Unknown(Unknown::SetBonusChangesIt),
            class: ClassLine::Shown(ClassOnly { key: "PalOnly", met: Some(false) }),
        };
        let mut facts = ItemFacts { required_strength: Some(Requirement { value: 1, met: None }), ..Default::default() };
        lines.fill(&mut facts);
        assert_eq!(facts.required_level, Some(Requirement { value: 5, met: Some(true) }));
        assert_eq!((facts.required_strength, facts.required_dexterity), (None, None));
        assert_eq!(facts.class_only, Some(ClassOnly { key: "PalOnly", met: Some(false) }));
        let mut every = ItemFacts { class_only: Some(ClassOnly { key: "SorOnly", met: None }), ..Default::default() };
        Lines { class: ClassLine::EveryClass, ..lines }.fill(&mut every);
        assert_eq!(every.class_only, None, "not a class item: the field is cleared");
        let view = RequirementsView { lines: HashMap::from([(ID, lines)]) };
        let mut other = ItemFacts::default();
        view.fill(ID + 1, &mut other);
        assert_eq!(other.required_level, None, "no entry: nothing set");
    }

    #[test]
    fn a_required_level_of_one_has_no_line() {
        let level = |value| {
            let mut facts = ItemFacts::default();
            Lines { level: shown(value, Some(true)), ..Lines::unknown(Unknown::NoCode) }.fill(&mut facts);
            facts.required_level.map(|r| r.value)
        };
        assert_eq!([1, 2].map(level), [None, Some(2)]);
    }

    #[test]
    fn equip_check_allows_magic_rare_unique_set_and_runeword_weapons_when_met() {
        let f = fixture();
        let tail = empty();
        let high = PlayerStats {
            class: Some(1), // sor
            level: Some(80),
            strength: Some(150),
            dexterity: Some(150),
        };
        let low = PlayerStats {
            class: Some(1),
            level: Some(1),
            strength: Some(10),
            dexterity: Some(10),
        };
        let high_in = with(high);
        let low_in = with(low);
        let no_affix = LevelAffixes { prefixes: vec![], suffixes: vec![], automagic: None };

        // Identified Magic weapon with known affix rows: passes when met, refuses cleanly when unmet.
        let magic = ItemInput { affixes: Ok(&no_affix), ..item(ID, "zw1", ItemQuality::Magic, 0, &tail) };
        assert_eq!(admit_equip_requirements(requirement_lines(&f, &magic, &[], high_in), high_in), Ok(()));
        assert!(matches!(
            admit_equip_requirements(requirement_lines(&f, &magic, &[], low_in), low_in),
            Err(EquipRefusal::LevelTooLow { .. } | EquipRefusal::StrengthTooLow { .. })
        ));

        // Identified Rare & Crafted weapons: pass when met.
        let rare = ItemInput { affixes: Ok(&no_affix), ..item(ID, "zw1", ItemQuality::Rare, 0, &tail) };
        assert_eq!(admit_equip_requirements(requirement_lines(&f, &rare, &[], high_in), high_in), Ok(()));
        let crafted = ItemInput { affixes: Ok(&no_affix), ..item(ID, "zw1", ItemQuality::Crafted, 0, &tail) };
        assert_eq!(admit_equip_requirements(requirement_lines(&f, &crafted, &[], high_in), high_in), Ok(()));

        // Identified Unique & Set weapons with valid rows: pass when met, fail level when too low.
        let unique = ItemInput { row: WireRow::Row(3), ..item(ID, "zw1", ItemQuality::Unique, 0, &tail) };
        assert_eq!(admit_equip_requirements(requirement_lines(&f, &unique, &[], high_in), high_in), Ok(()));
        assert!(matches!(
            admit_equip_requirements(requirement_lines(&f, &unique, &[], low_in), low_in),
            Err(EquipRefusal::LevelTooLow { .. })
        ));
        let set_item = ItemInput { row: WireRow::Row(7), ..item(ID, "zw1", ItemQuality::Set, 0, &tail) };
        assert_eq!(admit_equip_requirements(requirement_lines(&f, &set_item, &[], high_in), high_in), Ok(()));

        // Runeword weapon with socketed runes: passes when met, fails level when too low.
        let rw_tail = decoded(2, StatLists::Empty, ItemStats::default());
        let rw = item(ID, "zw1", ItemQuality::Normal, ItemFlags::RUNEWORD | ItemFlags::SOCKETED, &rw_tail);
        let compact = InstanceTail::Compact;
        let runes = [
            item(1, "zg1", ItemQuality::Normal, 0, &compact),
            item(2, "zg2", ItemQuality::Normal, ItemFlags::COMPACT_SAVE, &compact),
        ];
        assert_eq!(admit_equip_requirements(requirement_lines(&f, &rw, &runes, high_in), high_in), Ok(()));
        assert!(matches!(
            admit_equip_requirements(requirement_lines(&f, &rw, &runes, low_in), low_in),
            Err(EquipRefusal::LevelTooLow { .. })
        ));

        // Class-only magic orb: passes for Sorceress, refuses WrongClass for Amazon.
        let orb = ItemInput { affixes: Ok(&no_affix), ..item(ID, "zo1", ItemQuality::Magic, 0, &tail) };
        assert_eq!(admit_equip_requirements(requirement_lines(&f, &orb, &[], high_in), high_in), Ok(()));
        let ama_in = with(PlayerStats { class: Some(0), ..high });
        assert_eq!(
            admit_equip_requirements(requirement_lines(&f, &orb, &[], ama_in), ama_in),
            Err(EquipRefusal::WrongClass)
        );
    }

    #[test]
    fn warlock_sacred_unique_grimoire_admits_without_levitation_and_enforces_requirements() {
        let mut f = fixture();
        f.classes.swap(2, 7);
        f.bases.insert("@v5", [Some(30), Some(0), Some(445)]);
        f.item_classes.insert("@v5", Some("war"));
        f.uniques.as_mut().unwrap().insert(500, Some(100));

        let tail = empty();
        let ars = ItemInput {
            row: WireRow::Row(500),
            ..item(10, "@v5", ItemQuality::Unique, ItemFlags::SOCKETED, &tail)
        };
        let warlock_met = Owner {
            is_mercenary: false,
            stats: PlayerStats { class: Some(7), level: Some(120), strength: Some(200), dexterity: Some(500) },
            totals: StatTotals { strength: Some(200), dexterity: Some(500), levitation: Levitation::Unavailable },
            expansion: Some(true),
        };
        let lines = requirement_lines(&f, &ars, &[], warlock_met);
        assert_eq!(lines.level, shown(100, Some(true)));
        assert_eq!(lines.strength, Line::Zero);
        assert_eq!(lines.dexterity, shown(445, Some(true)));
        assert_eq!(lines.class, ClassLine::Shown(ClassOnly { key: "WarOnly", met: Some(true) }));
        assert_eq!(admit_equip_requirements(lines, warlock_met), Ok(()));

        let low_lvl = Owner { stats: PlayerStats { level: Some(99), ..warlock_met.stats }, ..warlock_met };
        assert_eq!(
            admit_equip_requirements(requirement_lines(&f, &ars, &[], low_lvl), low_lvl),
            Err(EquipRefusal::LevelTooLow { need: 100, have: 99 })
        );
        let low_dex = Owner {
            stats: PlayerStats { dexterity: Some(444), ..warlock_met.stats },
            totals: StatTotals { dexterity: Some(444), ..warlock_met.totals },
            ..warlock_met
        };
        assert_eq!(
            admit_equip_requirements(requirement_lines(&f, &ars, &[], low_dex), low_dex),
            Err(EquipRefusal::DexterityTooLow { need: 445, have: 444 })
        );
        let wrong_class = Owner { stats: PlayerStats { class: Some(1), ..warlock_met.stats }, ..warlock_met };
        assert_eq!(
            admit_equip_requirements(requirement_lines(&f, &ars, &[], wrong_class), wrong_class),
            Err(EquipRefusal::WrongClass)
        );
        // Weapons on a Warlock still require Levitation to be resolved.
        let weapon = item(11, "zw1", ItemQuality::Normal, 0, &tail);
        let wlines = requirement_lines(&f, &weapon, &[], warlock_met);
        assert_eq!(wlines.strength, Line::Unknown(Unknown::RequirementMastery));
        assert_eq!(admit_equip_requirements(wlines, warlock_met), Err(EquipRefusal::RequirementUnknown));
    }
}
