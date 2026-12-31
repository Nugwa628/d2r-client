//! In-memory creation of initialized level-one Warlocks for builds 93847 and 95032.
//! Supports Normal, softcore, non-ladder characters only. Supply original bytes
//! and content keys from the same installed catalogue as the bound profile.
//! The caller owns mode selection, name reservation and exclusive publication.

use d2_gs::{
    d2r::{self, Profile},
    open_game::D2R_UPLOAD_LIMIT,
};
use d2_items::d2r_item_codec::{D2rItemData, d2r_from_item, item_from_d2r};
use d2_items::item_codec::{
    Extended, F_COMPACT, F_IDENTIFIED, F_JUSTSAVED, F_NEW, F_STARTER, Item, MODE_BELT, MODE_EQUIP, MODE_STORED,
    NormalData, Quality, Stat,
};
use d2_save::d2r::{D2rSave, game_version};
use d2_save::layout::{
    char_stats::CharStat,
    d2r_head::{HeaderLadder, LadderV104, QuestRecord, SkillKey, SkillSelection, WaypointRecord},
    d2r_item_lists::{DemonSection, Record},
};
use d2_save::save_header::MAGIC;
use d2_tables::{SaveTables, TxtSaveTables, table::Table};
use d2r_assets::pool::md5;

const CLASS: u8 = 7;
const START_SKILL: u16 = 395;
const SINGLE_SKILL: u16 = 107;
const CSV: [u32; 16] = [10, 10, 10, 10, 10, 8, 21, 21, 21, 21, 21, 21, 7, 32, 25, 25];
const STATS: [&str; 16] = [
    "strength",
    "energy",
    "dexterity",
    "vitality",
    "statpts",
    "newskills",
    "hitpoints",
    "maxhp",
    "mana",
    "maxmana",
    "stamina",
    "maxstamina",
    "level",
    "experience",
    "gold",
    "goldbank",
];

/// Original bytes (including any BOM) and their independently supplied catalogue key.
#[derive(Clone, Copy)]
pub struct Input<'a> {
    pub name: &'a str,
    pub bytes: &'a [u8],
    pub key: [u8; 16],
}

/// Logical input names. The first is the build marker. The remainder are native Excel tables.
pub const INPUTS: [&str; 13] = [
    "dataversionbuild",
    "charstats",
    "playerclass",
    "skills",
    "experience",
    "itemstatcost",
    "itemtypes",
    "weapons",
    "armor",
    "misc",
    "bodylocs",
    "inventory",
    "belts",
];

/// Logical input names from `data/global/excel/base/` for Classic (edition 1) and Expansion (edition 2) starters.
pub const BASE_INPUTS: [&str; 8] = [
    "charstats",
    "skills",
    "itemstatcost",
    "itemtypes",
    "weapons",
    "armor",
    "misc",
    "bodylocs",
];

/// Fresh, caller-supplied identity and item seed. Never use a character name as a path.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub name: &'a [u8],
    pub created: u32,
    pub item_seed: u32,
}

type Result<T> = std::result::Result<T, String>;

fn require(ok: bool, why: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(why.to_owned()) }
}

fn input<'a>(files: &[Input<'a>], name: &str) -> Result<&'a [u8]> {
    let mut matched = files.iter().filter(|f| f.name == name);
    let entry = matched.next().ok_or_else(|| format!("missing {name}"))?;
    require(matched.next().is_none(), "duplicate native input")?;
    require(
        !entry.bytes.is_empty() && entry.key != [0; 16] && md5(entry.bytes) == entry.key,
        &format!("content key mismatch for {name}"),
    )?;
    Ok(entry.bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(entry.bytes))
}

fn entry<'a>(table: &'a Table, key: &str, text: &str) -> Result<&'a [String]> {
    let mut rows = table.records().into_iter().filter(|r| table.get(r, key) == text);
    let result = rows.next().ok_or_else(|| format!("missing {key} in {}", table.name))?;
    require(rows.next().is_none(), "ambiguous native row")?;
    Ok(result)
}

fn ordinal<'a>(table: &'a Table, index: usize, column: &str, expected: &str) -> Result<&'a [String]> {
    table
        .records()
        .get(index)
        .copied()
        .filter(|r| table.get(r, column) == expected)
        .map(Vec::as_slice)
        .ok_or_else(|| format!("unexpected {} row {index}", table.name))
}

/// Mirror the publisher's device stems for new drafts, including the broader
/// UTF-8 preview. Only the comparison key changes. The publisher separately
/// checks the entire component and the destination before writing.
pub(crate) fn reserved_device_stem(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    matches!(stem.as_str(), "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
        || stem
            .strip_prefix("COM")
            .or_else(|| stem.strip_prefix("LPT"))
            .is_some_and(|tail| {
                matches!(
                    tail,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "\u{b9}" | "\u{b2}" | "\u{b3}"
                )
            })
}

/// New creation follows the existing form's ASCII subset. Existing native logon
/// names have their own broader UTF-8 contract and never go through this writer.
pub fn check_new_name<'a>(bytes: &'a [u8], occupied: &[&str]) -> Result<&'a str> {
    require(
        (2..=15).contains(&bytes.len()),
        "new character name must be 2 to 15 bytes",
    )?;
    let name = std::str::from_utf8(bytes).map_err(|_| "invalid UTF-8 name")?;
    require(!reserved_device_stem(name), "reserved device name")?;
    let mut separator = false;
    for (i, &byte) in bytes.iter().enumerate() {
        if byte.is_ascii_alphabetic() {
            continue;
        }
        require(
            matches!(byte, b'-' | b'_' | b'.') && !separator && i != 0 && i + 1 < bytes.len(),
            "use letters and at most one interior separator",
        )?;
        separator = true;
    }
    let folded = name.to_lowercase();
    require(
        !occupied.iter().any(|other| other.to_lowercase() == folded),
        "character name already listed",
    )?;
    Ok(name)
}

pub(crate) fn check_edition_class(edition: u8, class: u8) -> Result<()> {
    let ok = match edition {
        game_version::CLASSIC => class <= 4,
        game_version::EXPANSION => class <= 6,
        game_version::WARLOCK => class <= 7,
        _ => false,
    };
    require(ok, "unsupported class for selected edition")
}

/// Keep this allowlist independent of future protocol additions. A valid
/// session subset alone cannot authorize an offline starter.
pub(crate) fn supports_profile(profile: Profile) -> bool {
    // The wide-stat bit follows the active data profile; no other capability may differ.
    matches!(profile.build, 93847 | 95032)
        && profile == Profile::new(profile.build, d2r::ALL_CAPABILITIES).with_data_profile(profile.data_profile())
}

#[derive(Clone, Debug)]
struct StarterItemSpec {
    code: [u8; 4],
    mode: u32,
    body_loc: u32,
    x: u32,
    page: u32,
    compact: bool,
    item_version: i64,
    defense: Option<i64>,
    max_dur: Option<i64>,
    cur_dur: Option<i64>,
    quantity: Option<u32>,
    grant_skill: Option<u16>,
}

#[derive(Clone, Debug)]
struct ClassSpec {
    stats: [u64; 16],
    start_skill: u16,
    items: Vec<StarterItemSpec>,
}

/// One base stat list for a complete starter item. `grant_skill` adds the
/// single-skill grant; `None` still emits the empty base list.
fn starter_lists(grant_skill: Option<u16>) -> Vec<Vec<Stat>> {
    vec![grant_skill.map_or_else(Vec::new, |skill| {
        vec![Stat {
            id: u32::from(SINGLE_SKILL),
            param: u32::from(skill),
            value: 1,
        }]
    })]
}

fn parse_class_specs(
    classes: &Table,
    skills: &Table,
    types: &Table,
    weapons: &Table,
    armor: &Table,
    misc: &Table,
    bodylocs: &Table,
    tables: &TxtSaveTables,
    count: usize,
) -> Result<Vec<ClassSpec>> {
    require(classes.records().len() >= count, "incomplete charstats table")?;
    let mut class_specs = Vec::with_capacity(count);
    for class_idx in 0..count {
        let crow = classes.records()[class_idx];
        let cval = |k: &str| {
            classes
                .get(crow, k)
                .trim()
                .parse::<u8>()
                .map(u64::from)
                .map_err(|_| format!("invalid {k} for class {class_idx}"))
        };
        let [cs, ce, cd, cv, chp, cst] = [
            cval("str")?,
            cval("int")?,
            cval("dex")?,
            cval("vit")?,
            cval("hpadd")?,
            cval("stamina")?,
        ];
        let ch = (cv + chp) << 8;
        let cm = ce << 8;
        let csp = cst << 8;
        let cstats = [cs, ce, cd, cv, 0, 0, ch, ch, cm, cm, csp, csp, 1, 0, 0, 0];
        let start_name = classes.get(crow, "StartSkill").trim();
        let cskill = if start_name.is_empty() || start_name == "0" {
            0
        } else {
            skills
                .records()
                .into_iter()
                .position(|r| skills.get(r, "skill").eq_ignore_ascii_case(start_name))
                .map(|i| i as u16)
                .ok_or_else(|| format!("unknown StartSkill {start_name:?} for class {class_idx}"))?
        };
        let mut citems = Vec::new();
        let mut belt_slot = 0u32;
        let mut inv_x = 0u32;
        for item_i in 1..=10usize {
            let code_str = classes.get(crow, &format!("item{item_i}")).trim();
            if code_str.is_empty() || code_str == "0" || code_str.len() > 4 {
                continue;
            }
            let item_count: usize = classes
                .get(crow, &format!("item{item_i}count"))
                .trim()
                .parse()
                .unwrap_or(0);
            if item_count == 0 {
                continue;
            }
            let loc_str = classes.get(crow, &format!("item{item_i}loc")).trim();
            let mut code = *b"    ";
            code[..code_str.len()].copy_from_slice(code_str.as_bytes());
            let Some(base) = tables.base(code) else { continue };
            let (tbl, irow) = if let Some(r) = weapons.records().into_iter().find(|r| weapons.get(r, "code") == code_str) {
                (weapons, r)
            } else if let Some(r) = armor.records().into_iter().find(|r| armor.get(r, "code") == code_str) {
                (armor, r)
            } else if let Some(r) = misc.records().into_iter().find(|r| misc.get(r, "code") == code_str) {
                (misc, r)
            } else {
                continue;
            };
            let compact = tbl.int(irow, "compactsave") != 0;
            let autobelt = tbl.int(irow, "autobelt") != 0;
            let item_version = tbl.int(irow, "version");
            let ikind = tbl.get(irow, "type");
            let beltable = types
                .records()
                .into_iter()
                .find(|r| types.get(r, "Code") == ikind)
                .is_some_and(|r| types.int(r, "Beltable") != 0);
            let body_loc = if loc_str.is_empty() {
                None
            } else {
                bodylocs
                    .records()
                    .into_iter()
                    .position(|r| bodylocs.get(r, "Code").eq_ignore_ascii_case(loc_str))
                    .map(|i| i as u32)
            };
            let dur = tbl.int(irow, "durability").clamp(0, 255);
            let nodur = tbl.int(irow, "nodurability") != 0;
            let defense = (!compact && base.armor).then(|| tbl.int(irow, "minac").max(0));
            let (max_dur, cur_dur) = if !compact && (base.armor || base.weapon) {
                if nodur || dur == 0 {
                    (Some(0), None)
                } else {
                    (Some(dur), Some(dur))
                }
            } else {
                (None, None)
            };
            let quantity = (!compact && base.stackable).then(|| {
                let spawn = tbl.int(irow, "spawnstack");
                let min_s = tbl.int(irow, "minstack");
                let max_s = tbl.int(irow, "maxstack");
                let q = if spawn > 0 { spawn } else if min_s > 0 { min_s } else { max_s.max(1) };
                q.clamp(1, i64::from(u32::MAX)) as u32
            });
            let grant_skill = (!compact && item_i == 1 && cskill != 0).then_some(cskill);
            for _ in 0..item_count {
                let (mode, bl, x, page) = if let Some(bl) = body_loc {
                    (MODE_EQUIP, bl, bl, 0)
                } else if beltable && autobelt && belt_slot < 4 {
                    let s = belt_slot;
                    belt_slot += 1;
                    (MODE_BELT, 0, s, 0)
                } else {
                    let x = inv_x;
                    inv_x += 1;
                    (MODE_STORED, 0, x, 1)
                };
                citems.push(StarterItemSpec {
                    code,
                    mode,
                    body_loc: bl,
                    x,
                    page,
                    compact,
                    item_version,
                    defense,
                    max_dur,
                    cur_dur,
                    quantity,
                    grant_skill,
                });
            }
        }
        class_specs.push(ClassSpec {
            stats: cstats,
            start_skill: cskill,
            items: citems,
        });
    }
    Ok(class_specs)
}

pub struct Writer {
    profile: Profile,
    tables: TxtSaveTables,
    stats: [u64; 16],
    durability: i64,
    classes: Vec<ClassSpec>,
    base_tables: Option<TxtSaveTables>,
    base_classes: Option<Vec<ClassSpec>>,
}

impl Writer {
    pub(crate) fn profile(&self) -> Profile {
        self.profile
    }

    /// Compare the bound offer to the marker and all required data before deriving any save.
    pub fn from_installed(profile: Profile, files: &[Input<'_>]) -> Result<Self> {
        profile.validate().map_err(|e| e.to_string())?;
        require(supports_profile(profile), "unsupported Warlock starter profile")?;
        require(!profile.data_profile().is_extended(), "unsupported Warlock starter profile")?;
        require(files.len() == INPUTS.len(), "incomplete native table set")?;
        require(
            input(files, INPUTS[0])?.trim_ascii() == profile.build.to_string().as_bytes(),
            "wrong native build marker",
        )?;
        let excel = |name: &str| -> Result<Table> {
            let raw = input(files, name)?;
            let t = Table::parse(name, raw);
            let mut columns = std::collections::HashSet::new();
            require(
                t.header.iter().all(|k| columns.insert(k.to_ascii_lowercase()))
                    && t.records().iter().all(|r| r.len() == t.header.len()),
                "duplicate column or incomplete row",
            )?;
            Ok(t)
        };
        let classes = excel("charstats")?;
        let player = excel("playerclass")?;
        require(
            classes.records().len() == 8 && player.records().len() == 8,
            "expected all eight native classes",
        )?;
        let class = ordinal(&player, CLASS as usize, "Player Class", "Warlock")?;
        require(player.get(class, "Code") == "war", "wrong class code")?;
        let war = ordinal(&classes, CLASS as usize, "class", "Warlock")?;
        let field = |k: &str| classes.get(war, k);
        // Parse bounded integers before addition or conversion to fixed point.
        let value = |k: &str| {
            field(k)
                .parse::<u8>()
                .map(u64::from)
                .map_err(|_| format!("invalid {k}"))
        };
        let [strength, energy, dexterity, vitality, hp_add, stamina] = [
            value("str")?,
            value("int")?,
            value("dex")?,
            value("vit")?,
            value("hpadd")?,
            value("stamina")?,
        ];
        require(
            [strength, energy, dexterity, vitality, hp_add, stamina] == [15, 20, 20, 25, 30, 86],
            "unexpected Warlock base stats",
        )?;
        let xp = excel("experience")?;
        require(
            xp.get(entry(&xp, "Level", "0")?, "Warlock") == "0",
            "wrong starting experience",
        )?;
        let hp = (vitality + hp_add) << 8;
        let mp = energy << 8;
        let sp = stamina << 8;
        let stats = [
            strength, energy, dexterity, vitality, 0, 0, hp, hp, mp, mp, sp, sp, 1, 0, 0, 0,
        ];

        let skills = excel("skills")?;
        ordinal(&skills, 0, "skill", "Attack")?;
        require(
            skills
                .records()
                .into_iter()
                .enumerate()
                .filter(|(_, r)| skills.get(r, "charclass") == "war")
                .map(|(i, _)| i)
                .eq(373..=402),
            "wrong class skill mapping",
        )?;
        let spell = ordinal(&skills, START_SKILL as usize, "skill", "Miasma Bolt")?;
        require(
            field("StartSkill") == skills.get(spell, "skill")
                && skills.get(spell, "charclass") == "war"
                && skills.get(spell, "reqlevel") == "1",
            "unknown starting skill",
        )?;
        let costs = excel("itemstatcost")?;
        let types = excel("itemtypes")?;
        let weapons = excel("weapons")?;
        let armor = excel("armor")?;
        let misc = excel("misc")?;
        let tables = TxtSaveTables::from_d2r(&costs, &types, [&weapons, &armor, &misc])?;
        require(
            costs.records().len() == 368
                && weapons.records().len() + armor.records().len() + misc.records().len() == 692,
            "wrong native stat or base item count",
        )?;
        // Native stat identifiers are compiled ordinals. The *ID comment is not an identifier.
        for (i, key) in STATS.iter().enumerate() {
            ordinal(&costs, i, "Stat", key)?;
            let info = tables.stat(i as u16).ok_or("missing stat widths")?;
            require(
                info.csv_param == 0 && info.csv_bits == CSV[i] && stats[i] < (1u64 << info.csv_bits),
                "character stat outside installed widths",
            )?;
        }
        for (i, bits) in [(72, 9), (73, 8)] {
            require(
                tables
                    .stat(i)
                    .is_some_and(|s| s.save_bits == bits && s.save_add == 0 && s.save_param_bits == 0),
                "unexpected durability encoding",
            )?;
        }
        ordinal(&costs, SINGLE_SKILL as usize, "Stat", "item_singleskill")?;
        require(
            tables
                .stat(SINGLE_SKILL)
                .is_some_and(|s| s.save_param_bits == 9 && s.save_bits == 3 && s.save_add == 0),
            "unexpected single skill encoding",
        )?;
        for (i, (code, loc, count)) in [
            ("dgr", "rarm", "1"),
            ("hp1", "", "4"),
            ("tsc", "", "1"),
            ("isc", "", "1"),
        ]
        .into_iter()
        .enumerate()
        {
            let key = format!("item{}", i + 1);
            require(
                (
                    field(&key),
                    field(&format!("{key}loc")),
                    field(&format!("{key}count")),
                    field(&format!("{key}quality")),
                ) == (code, loc, count, "2"),
                "unknown starting kit",
            )?;
        }
        require(
            (5..=10).all(|i| field(&format!("item{i}")) == "0"),
            "extra starter entries",
        )?;
        let bodylocs = excel("bodylocs")?;
        ordinal(&bodylocs, 4, "Code", "rarm")?;
        let first = entry(&weapons, "code", "dgr")?;
        let kind = entry(&types, "Code", weapons.get(first, "type"))?;
        let durability = weapons
            .get(first, "durability")
            .parse::<i64>()
            .map_err(|_| "invalid starter durability")?;
        require(
            durability == 16
                && types.get(kind, "BodyLoc1") == "rarm"
                && matches!(weapons.get(first, "compactsave"), "" | "0")
                && tables.base(*b"dgr ").is_some_and(|b| b.weapon && !b.stackable),
            "unexpected equipped base",
        )?;
        let belts = excel("belts")?;
        let grids = excel("inventory")?;
        let backpack = entry(&grids, "class", "Warlock")?;
        require(
            belts.int(entry(&belts, "name", "default")?, "numboxes") == 4
                && grids.int(backpack, "gridX") == 10
                && grids.int(backpack, "gridY") == 4,
            "wrong starting grids",
        )?;
        for code in ["hp1", "tsc", "isc"] {
            let item = entry(&misc, "code", code)?;
            let kind = entry(&types, "Code", misc.get(item, "type"))?;
            require(
                misc.int(item, "compactsave") == 1
                    && misc.int(item, "invwidth") == 1
                    && misc.int(item, "invheight") == 1
                    && if code == "hp1" {
                        types.int(kind, "Beltable") == 1 && misc.int(item, "autobelt") == 1
                    } else {
                        misc.get(item, "type") == "scro" && misc.get(item, "autobelt") == "0"
                    },
                "invalid starting consumable",
            )?;
        }
        let class_specs = parse_class_specs(
            &classes, &skills, &types, &weapons, &armor, &misc, &bodylocs, &tables, 8,
        )?;
        Ok(Self {
            profile,
            tables,
            stats,
            durability,
            classes: class_specs,
            base_tables: None,
            base_classes: None,
        })
    }

    /// Build a writer with both the RotW (`excel/`) bank and the Classic/Expansion (`excel/base/`) bank.
    pub fn from_installed_with_base(
        profile: Profile,
        files: &[Input<'_>],
        base_files: &[Input<'_>],
    ) -> Result<Self> {
        let mut writer = Self::from_installed(profile, files)?;
        require(base_files.len() == BASE_INPUTS.len(), "incomplete base native table set")?;
        let excel = |name: &str| -> Result<Table> {
            let raw = input(base_files, name)?;
            let t = Table::parse(name, raw);
            let mut columns = std::collections::HashSet::new();
            require(
                t.header.iter().all(|k| columns.insert(k.to_ascii_lowercase()))
                    && t.records().iter().all(|r| r.len() == t.header.len()),
                "duplicate column or incomplete base row",
            )?;
            Ok(t)
        };
        let classes = excel("charstats")?;
        let skills = excel("skills")?;
        let costs = excel("itemstatcost")?;
        let types = excel("itemtypes")?;
        let weapons = excel("weapons")?;
        let armor = excel("armor")?;
        let misc = excel("misc")?;
        let bodylocs = excel("bodylocs")?;
        let base_tables = TxtSaveTables::from_d2r_base(&costs, &types, [&weapons, &armor, &misc])?;
        let base_classes = parse_class_specs(
            &classes, &skills, &types, &weapons, &armor, &misc, &bodylocs, &base_tables, 7,
        )?;
        writer.base_tables = Some(base_tables);
        writer.base_classes = Some(base_classes);
        Ok(writer)
    }

    fn edition_bank(&self, edition: u8) -> Result<(&TxtSaveTables, &[ClassSpec])> {
        match edition {
            game_version::WARLOCK => Ok((&self.tables, &self.classes)),
            game_version::CLASSIC | game_version::EXPANSION => Ok((
                self.base_tables.as_ref().unwrap_or(&self.tables),
                self.base_classes.as_deref().unwrap_or(&self.classes),
            )),
            _ => Err(format!("unsupported native edition {edition}")),
        }
    }

    /// Encode any of the 8 native classes (0 Amazon .. 7 Warlock) as an initialized level-1
    /// Reign of the Warlock (edition 3) save from installed `charstats.txt` tables.
    #[allow(dead_code)]
    pub fn encode_class(&self, class: u8, request: Request<'_>, occupied: &[&str]) -> Result<Vec<u8>> {
        self.encode_for_edition(class, game_version::WARLOCK, request, occupied)
    }

    /// Encode an initialized level-1 native v105 save for edition 1 (Classic, classes 0..=4),
    /// edition 2 (Expansion, classes 0..=6), or edition 3 (Reign of the Warlock, classes 0..=7).
    pub fn encode_for_edition(
        &self,
        class: u8,
        edition: u8,
        request: Request<'_>,
        occupied: &[&str],
    ) -> Result<Vec<u8>> {
        if edition == game_version::WARLOCK && class == CLASS {
            return self.encode(request, occupied);
        }
        check_edition_class(edition, class)?;
        check_new_name(request.name, occupied)?;
        require(
            request.created != 0 && request.item_seed != 0,
            "supply a creation timestamp and fresh item seed",
        )?;
        let (tables, _) = self.edition_bank(edition)?;
        let model = self.model_for_edition(class, edition, request)?;
        let bytes = model.encode_native(tables).map_err(|e| e.to_string())?;
        self.verify_for_edition(class, edition, request, &bytes)?;
        Ok(bytes)
    }

    fn model_for_edition(&self, class: u8, edition: u8, request: Request<'_>) -> Result<D2rSave> {
        check_edition_class(edition, class)?;
        let (tables, classes) = self.edition_bank(edition)?;
        let spec = classes
            .get(usize::from(class))
            .ok_or("unsupported native class")?;
        let mut save = D2rSave::default();
        let head = &mut save.head;
        let h = &mut head.header;
        h.version = d2r::SAVE_VERSION;
        h.class = class;
        h.level = 1;
        h.stats = 16;
        h.skills = 30;
        h.create_time = request.created;
        h.last_time = h.create_time;
        h.skill_keys = vec![
            SkillKey {
                skill: u16::MAX,
                key: 0,
            };
            16
        ];
        h.selected_skills = [0, spec.start_skill, 0, 0]
            .map(|skill| SkillSelection { skill, item_index: 0 })
            .to_vec();
        h.component = vec![0xff; 16];
        h.comp_color = vec![0xff; 16];
        h.town = vec![0x80, 0, 0];
        h.preview_name = vec![0; 96];
        h.preview_name[..request.name.len()].copy_from_slice(request.name);
        h.preview_items.resize(4, Default::default());
        h.ladder = HeaderLadder::LadderV104(LadderV104 {
            game_version: edition,
            save_times: vec![0; 6],
            experiences: vec![0; 6],
            ..Default::default()
        });
        head.quests.version = 6;
        head.quests.size = 298;
        head.quests.records = vec![QuestRecord { words: vec![0; 48] }; 3];
        head.waypoints.unk_02 = 1;
        head.waypoints.size = 80;
        head.waypoints.records = vec![
            WaypointRecord {
                history: vec![0x102, 1, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            3
        ];
        head.intro.size = 52;
        head.intro.quest_intro = vec![vec![0; 8]; 3];
        head.intro.npc_intro = vec![vec![0; 8]; 3];

        save.stats.stats = spec
            .stats
            .iter()
            .enumerate()
            .map(|(i, &v)| CharStat {
                id: i as u16,
                param: Some(0),
                value: Some(v),
            })
            .collect();
        save.stats.stats.push(CharStat {
            id: 511,
            ..Default::default()
        });
        save.skills.ranks = vec![0; 30];
        match edition {
            game_version::CLASSIC => save.items.tail = None,
            game_version::EXPANSION => save.items.tail = Some(Default::default()),
            game_version::WARLOCK => {
                save.items.tail.get_or_insert_default().demon = Some(DemonSection {
                    section_version: 1,
                    ..Default::default()
                });
            }
            _ => return Err(format!("unsupported native edition {edition}")),
        }
        let mut seed = request.item_seed;
        for s in &spec.items {
            if edition == game_version::CLASSIC && s.item_version >= 100 {
                continue;
            }
            let ext = if s.compact {
                None
            } else {
                let item_seed = seed;
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223).max(1);
                // A complete item always carries its base stat list. An empty
                // list is the 0x1FF terminator; omitting the list is rejected.
                let lists = starter_lists(s.grant_skill);
                Some(Extended {
                    n_socketed: 0,
                    seed: item_seed,
                    ilvl: 1,
                    quality: Quality::Normal(NormalData::default()),
                    gfx: None,
                    auto_affix: None,
                    runeword: None,
                    defense: s.defense,
                    max_dur: s.max_dur,
                    cur_dur: s.cur_dur,
                    gold: None,
                    quantity: s.quantity,
                    sockets: None,
                    set_mask: None,
                    lists,
                })
            };
            let model = Item {
                flags: F_IDENTIFIED | F_STARTER | F_NEW | F_JUSTSAVED | if ext.is_none() { F_COMPACT } else { 0 },
                format: 101,
                mode: s.mode,
                ground: None,
                body_loc: s.body_loc,
                x: s.x,
                y: 0,
                page: s.page,
                code: s.code,
                ear: None,
                gold: None,
                quest_diff: None,
                name: None,
                realm: None,
                socketed: Vec::new(),
                ext,
            };
            let item = d2r_from_item(&model, &D2rItemData::default(), 0, 105, tables)?;
            save.items.player.items.push(Record {
                item,
                socketed: Vec::new(),
            });
        }
        save.items.player.count = save.items.player.items.len() as u16;
        Ok(save)
    }

    #[allow(dead_code)]
    pub fn verify_class(&self, class: u8, request: Request<'_>, bytes: &[u8]) -> Result<()> {
        self.verify_for_edition(class, game_version::WARLOCK, request, bytes)
    }

    pub fn verify_for_edition(&self, class: u8, edition: u8, request: Request<'_>, bytes: &[u8]) -> Result<()> {
        if edition == game_version::WARLOCK && class == CLASS {
            return self.verify(request, bytes);
        }
        check_edition_class(edition, class)?;
        let name = check_new_name(request.name, &[])?;
        require(
            request.created != 0 && request.item_seed != 0,
            "invalid starter identity",
        )?;
        require(
            (403..D2R_UPLOAD_LIMIT as usize).contains(&bytes.len()),
            "invalid native length",
        )?;
        let (tables, _) = self.edition_bank(edition)?;
        let save = D2rSave::parse_native(bytes, tables).map_err(|e| e.to_string())?;
        let h = &save.head.header;
        require(
            save.name() == name
                && save.class() == class
                && save.expansion() == (edition != game_version::CLASSIC)
                && save.game_version() == edition
                && h.level == 1
                && h.create_time == request.created,
            "unexpected native starter identity",
        )?;
        let mut expected = self.model_for_edition(class, edition, request)?;
        expected.head.header.size = h.size;
        expected.head.header.checksum = h.checksum;
        require(
            save == expected && save.encode_native(tables).map_err(|e| e.to_string())? == bytes,
            "noncanonical native starter",
        )
    }

    /// The caller still owns exclusive name reservation and fresh-file creation.
    pub fn encode(&self, request: Request<'_>, occupied: &[&str]) -> Result<Vec<u8>> {
        check_new_name(request.name, occupied)?;
        require(
            request.created != 0 && request.item_seed != 0,
            "supply a creation timestamp and fresh item seed",
        )?;
        let model = self.model(request)?;
        let bytes = model.encode_native(&self.tables).map_err(|e| e.to_string())?;
        self.verify(request, &bytes)?;
        Ok(bytes)
    }

    fn model(&self, request: Request<'_>) -> Result<D2rSave> {
        let mut save = D2rSave::default();
        let head = &mut save.head;
        let h = &mut head.header;
        h.version = d2r::SAVE_VERSION;
        h.class = CLASS;
        h.level = 1;
        h.stats = 16;
        h.skills = 30;
        h.create_time = request.created;
        h.last_time = h.create_time;
        h.skill_keys = vec![
            SkillKey {
                skill: u16::MAX,
                key: 0
            };
            16
        ];
        h.selected_skills = [0, START_SKILL, 0, 0]
            .map(|skill| SkillSelection { skill, item_index: 0 })
            .to_vec();
        h.component = vec![0xff; 16];
        h.comp_color = vec![0xff; 16];
        h.town = vec![0x80, 0, 0];
        h.preview_name = vec![0; 96];
        h.preview_name[..request.name.len()].copy_from_slice(request.name);
        h.preview_items.resize(4, Default::default());
        h.ladder = HeaderLadder::LadderV104(LadderV104 {
            game_version: game_version::WARLOCK,
            save_times: vec![0; 6],
            experiences: vec![0; 6],
            ..Default::default()
        });
        head.quests.version = 6;
        head.quests.size = 298;
        head.quests.records = vec![QuestRecord { words: vec![0; 48] }; 3];
        head.waypoints.unk_02 = 1;
        head.waypoints.size = 80;
        head.waypoints.records = vec![
            WaypointRecord {
                history: vec![0x102, 1, 0, 0, 0, 0, 0, 0],
                ..Default::default()
            };
            3
        ];
        head.intro.size = 52;
        head.intro.quest_intro = vec![vec![0; 8]; 3];
        head.intro.npc_intro = vec![vec![0; 8]; 3];

        save.stats.stats = self
            .stats
            .iter()
            .enumerate()
            .map(|(i, &v)| CharStat {
                id: i as u16,
                param: Some(0),
                value: Some(v),
            })
            .collect();
        save.stats.stats.push(CharStat {
            id: 511,
            ..Default::default()
        });
        save.skills.ranks = vec![0; 30];
        save.items.tail.get_or_insert_default().demon = Some(DemonSection {
            section_version: 1,
            ..Default::default()
        });
        for model in self.loadout(request.item_seed) {
            let item = d2r_from_item(&model, &D2rItemData::default(), 0, 105, &self.tables)?;
            save.items.player.items.push(Record {
                item,
                socketed: Vec::new(),
            });
        }
        save.items.player.count = 7;
        Ok(save)
    }

    fn loadout(&self, seed: u32) -> Vec<Item> {
        // Candidate first-item grant from the starter fixture. No permanent skill ranks.
        let bonus = Extended {
            n_socketed: 0,
            seed,
            ilvl: 1,
            quality: Quality::Normal(NormalData::default()),
            gfx: None,
            auto_affix: None,
            runeword: None,
            defense: None,
            max_dur: Some(self.durability),
            cur_dur: Some(self.durability),
            gold: None,
            quantity: None,
            sockets: None,
            set_mask: None,
            lists: vec![vec![Stat {
                id: u32::from(SINGLE_SKILL),
                param: u32::from(START_SKILL),
                value: 1,
            }]],
        };
        let item = |code, mode, body_loc, x, page, ext: Option<Extended>| Item {
            flags: F_IDENTIFIED | F_STARTER | F_NEW | F_JUSTSAVED | if ext.is_none() { F_COMPACT } else { 0 },
            format: 101,
            mode,
            ground: None,
            body_loc,
            x,
            y: 0,
            page,
            code,
            ear: None,
            gold: None,
            quest_diff: None,
            name: None,
            realm: None,
            socketed: Vec::new(),
            ext,
        };
        let mut kit = vec![item(*b"dgr ", MODE_EQUIP, 4, 4, 0, Some(bonus))];
        for slot in 0..4 {
            kit.push(item(*b"hp1 ", MODE_BELT, 0, slot, 0, None));
        }
        kit.push(item(*b"tsc ", MODE_STORED, 0, 0, 1, None));
        kit.push(item(*b"isc ", MODE_STORED, 0, 1, 1, None));
        kit
    }

    // Independent check of the fixed head boundary, packed stats, ranks, root count
    // and empty remaining sections. Only valid for this exact starter schema.
    fn check_body(&self, bytes: &[u8]) -> Result<()> {
        require(
            bytes.get(833..835) == Some(b"gf") && bytes.ends_with(b"JM\0\0jfkf\0\x01\0lf\0\0"),
            "wrong starter sections",
        )?;
        let mut bit = 835usize * 8;
        let mut take = |width: u32| -> Result<u64> {
            let mut word = 0u64;
            for shift in 0..width {
                let b = *bytes.get(bit / 8).ok_or("short stat field")?;
                word |= u64::from((b >> (bit % 8)) & 1) << shift;
                bit += 1;
            }
            Ok(word)
        };
        for (i, width) in CSV.into_iter().enumerate() {
            require(
                take(9)? == i as u64 && take(width)? == self.stats[i],
                "packed starter stat mismatch",
            )?;
        }
        require(take(9)? == 511, "missing stat terminator")?;
        let at = bit.div_ceil(8);
        require(
            bytes.get(at..at + 2) == Some(b"if")
                && bytes.get(at + 2..at + 32) == Some(&[0; 30])
                && bytes.get(at + 32..at + 36) == Some(b"JM\x07\0"),
            "wrong skill section or inventory count",
        )
    }

    /// Check only a freshly generated image. Never use these invariants on a played save.
    pub fn verify(&self, request: Request<'_>, bytes: &[u8]) -> Result<()> {
        let name = check_new_name(request.name, &[])?;
        require(
            request.created != 0 && request.item_seed != 0,
            "invalid starter identity",
        )?;
        // Cross-check the fixed v105 envelope independently of the generated layout reader.
        require(
            (403..D2R_UPLOAD_LIMIT as usize).contains(&bytes.len()),
            "invalid native length",
        )?;
        let sum = bytes.iter().enumerate().fold(0u32, |acc, (i, &b)| {
            acc.rotate_left(1)
                .wrapping_add(if (12..16).contains(&i) { 0 } else { u32::from(b) })
        });
        let word = |offset: usize| &bytes[offset..offset + 4];
        require(
            word(0) == MAGIC
                && word(4) == 105u32.to_le_bytes()
                && word(8) == (bytes.len() as u32).to_le_bytes()
                && word(12) == sum.to_le_bytes()
                && word(0x14) == [0; 4]
                && word(0x18) == [7, 16, 30, 1]
                && word(0x1c) == request.created.to_le_bytes()
                && word(0x20) == request.created.to_le_bytes()
                && bytes[0xf8] == 3,
            "wrong native identity, edition or checksum",
        )?;
        let preview = &bytes[0x12b..0x12b + 96];
        let end = preview.iter().position(|&b| b == 0).ok_or("missing name terminator")?;
        require(
            &preview[..end] == request.name && preview[end..].iter().all(|&b| b == 0),
            "name bytes or padding changed",
        )?;

        self.check_body(bytes)?;
        let save = D2rSave::parse_native(bytes, &self.tables).map_err(|e| e.to_string())?;
        let h = &save.head.header;
        require(
            save.name() == name
                && save.class() == 7
                && save.expansion()
                && save.game_version() == game_version::WARLOCK
                && h.town == [0x80, 0, 0]
                && save.head.quests.records.iter().all(|r| r.words == [0; 48])
                && save
                    .head
                    .waypoints
                    .records
                    .iter()
                    .all(|r| r.history == [0x102, 1, 0, 0, 0, 0, 0, 0])
                && !save.has_mercenary()
                && save.items.corpses.count == 0
                && save.items.trailing.is_empty()
                && save.items.tail.as_ref().is_some_and(|t| {
                    t.golem.present == 0
                        && t.demon
                            .as_ref()
                            .is_some_and(|d| d.section_version == 1 && d.present == 0)
                }),
            "unexpected starting progress or companion",
        )?;
        let stats = &save.stats.stats;
        require(
            stats.len() == 17
                && stats[16].id == 511
                && stats[..16]
                    .iter()
                    .enumerate()
                    .all(|(i, s)| s.id as usize == i && s.param == Some(0) && s.value == Some(self.stats[i]))
                && save.skills.ranks == [0; 30]
                && h.selected_skills
                    .iter()
                    .map(|s| (s.skill, s.item_index))
                    .eq([(0, 0), (395, 0), (0, 0), (0, 0)]),
            "unexpected stats, ranks or hand bindings",
        )?;
        require(
            save.records().len() == 7 && save.items.player.items.len() == 7,
            "wrong native item count",
        )?;
        for (i, record) in save.items.player.items.iter().enumerate() {
            let (item, extra) = item_from_d2r(&record.item, &self.tables)?;
            let expected = match i {
                0 => (*b"dgr ", MODE_EQUIP, 4, 4, 0),
                1..=4 => (*b"hp1 ", MODE_BELT, 0, i as u32 - 1, 0),
                5 => (*b"tsc ", MODE_STORED, 0, 0, 1),
                _ => (*b"isc ", MODE_STORED, 0, 1, 1),
            };
            require(
                (item.code, item.mode, item.body_loc, item.x, item.page) == expected
                    && item.y == 0
                    && record.socketed.is_empty()
                    && extra == D2rItemData::default()
                    && d2r_from_item(&item, &extra, record.item.pad_bits, 105, &self.tables)? == record.item,
                "unexpected item position or lossy item conversion",
            )?;
            if i == 0 {
                let ext = item.ext.as_ref().ok_or("missing starting item details")?;
                require(
                    ext.seed == request.item_seed
                        && ext.ilvl == 1
                        && ext.lists
                            == [vec![Stat {
                                id: 107,
                                param: 395,
                                value: 1,
                            }]],
                    "wrong starting item grant",
                )?;
            }
        }
        let mut expected = self.model(request)?;
        expected.head.header.size = h.size;
        expected.head.header.checksum = h.checksum;
        require(
            save == expected && save.encode_native(&self.tables).map_err(|e| e.to_string())? == bytes,
            "noncanonical native starter",
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BASE_INPUTS, INPUTS, Input, Profile, Stat, Writer, check_new_name, d2r, game_version, md5,
        reserved_device_stem, starter_lists, supports_profile,
    };

    #[test]
    fn complete_starter_items_always_emit_one_base_stat_list() {
        assert_eq!(starter_lists(None), [Vec::<Stat>::new()]);
        assert_eq!(
            starter_lists(Some(395)),
            [vec![Stat {
                id: 107,
                param: 395,
                value: 1,
            }]]
        );
    }

    fn load_inputs(
        files: &d2r_assets::gamefiles::GameFiles,
        names: &[&'static str],
        base: bool,
    ) -> Vec<(&'static str, Vec<u8>, [u8; 16])> {
        names
            .iter()
            .map(|name| {
                let path = if *name == "dataversionbuild" {
                    "data/global/dataversionbuild.txt".to_owned()
                } else if base {
                    format!("data/global/excel/base/{name}.txt")
                } else {
                    format!("data/global/excel/{name}.txt")
                };
                let key = files
                    .content_key_bytes(&path)
                    .unwrap_or_else(|| panic!("missing content key for {path}"));
                let bytes = files.read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
                (*name, bytes, key)
            })
            .collect()
    }

    #[test]
    #[ignore = "requires installed 93847 or 95032 through D2R_GAME_FILES"]
    fn encode_for_edition_accepts_every_class_and_edition() {
        let files = d2r_assets::gamefiles::require();
        let profile = crate::native_profile::installed_profile().expect("installed profile");
        let raw = load_inputs(files, &INPUTS, false);
        let inputs: Vec<_> = raw
            .iter()
            .map(|(name, bytes, key)| Input { name, bytes, key: *key })
            .collect();
        let base_raw = load_inputs(files, &BASE_INPUTS, true);
        let base_inputs: Vec<_> = base_raw
            .iter()
            .map(|(name, bytes, key)| Input { name, bytes, key: *key })
            .collect();
        let writer =
            Writer::from_installed_with_base(profile, &inputs, &base_inputs).expect("starter writer");
        let request = super::Request {
            name: b"QaHero",
            created: 1_700_000_000,
            item_seed: 123,
        };
        for (edition, last_class) in [
            (game_version::CLASSIC, 4u8),
            (game_version::EXPANSION, 6),
            (game_version::WARLOCK, 7),
        ] {
            for class in 0..=last_class {
                let bytes = writer
                    .encode_for_edition(class, edition, request, &[])
                    .unwrap_or_else(|e| panic!("class {class} edition {edition}: {e}"));
                writer
                    .verify_for_edition(class, edition, request, &bytes)
                    .unwrap_or_else(|e| panic!("round trip class {class} edition {edition}: {e}"));
            }
        }
    }

    #[test]
    fn only_current_layout_reaches_starter_table_checks() {
        let failure = |profile| Writer::from_installed(profile, &[]).err().unwrap();
        for build in [93847, 95032] {
            let current = Profile::new(build, d2r::ALL_CAPABILITIES);
            assert!(supports_profile(current));
            assert_eq!(failure(current), "incomplete native table set");
            for bad in [
                Profile { layout: 1, ..current },
                Profile { save_version: 104, ..current },
                Profile::new(build, d2r::ALL_CAPABILITIES | 0x8000_0000),
                Profile::new(95033, d2r::ALL_CAPABILITIES),
            ] {
                assert!(!supports_profile(bad));
                assert_eq!(failure(bad), bad.validate().unwrap_err().to_string());
            }
            // The wide-stat bit is the extended data profile: supported as an offer, never written by this writer.
            let wide = current.with_data_profile(d2_tables::DataProfile::D2r34Extended);
            assert!(supports_profile(wide));
            assert_eq!(failure(wide), "unsupported Warlock starter profile");
            assert!(!supports_profile(Profile::new(build, d2r::ALL_CAPABILITIES & !d2r::CAP_WARLOCK | d2r::CAP_WIDE_STATS)));
            for bit in [d2r::CAP_WARLOCK, d2r::CAP_TERROR_ZONES, d2r::CAP_MONSTER_STATUS] {
                let subset = Profile::new(build, current.capabilities & !bit);
                subset.validate().unwrap();
                assert!(!supports_profile(subset));
                assert_eq!(failure(subset), "unsupported Warlock starter profile");
            }
        }
    }

    #[test]
    fn starter_requires_the_exact_authenticated_marker_before_excel() {
        let old = b"93847".as_slice();
        let new = b"\xef\xbb\xbf95032\r\n".as_slice();
        for (build, good, other) in [(93847, old, new), (95032, new, old)] {
            let profile = Profile::new(build, d2r::ALL_CAPABILITIES);
            // Deliberately omit the first table so success here cannot construct a writer.
            let failure = |bytes: &[u8], key| {
                let mut files = [Input { name: "unused", bytes, key }; INPUTS.len()];
                files[0].name = INPUTS[0];
                Writer::from_installed(profile, &files).err().unwrap()
            };
            assert_eq!(failure(good, md5(good)), "missing charstats");
            for bad in [other, b"95033", b"095032", b"93847\0", b"93847 95032", b"\xef\xbb\xbf\xef\xbb\xbf95032"] {
                assert_eq!(failure(bad, md5(bad)), "wrong native build marker");
            }
            for stale in [[0; 16], md5(other)] {
                assert_eq!(failure(good, stale), "content key mismatch for dataversionbuild");
            }
        }
    }

    #[test]
    fn device_stems_match_publication_without_changing_original_names() {
        for stem in ["CoN", "NuL", "PrN", "aUx", "ConIn$", "conOUT$"] {
            for suffix in ["", ".Hero", " .Hero", ".\u{e9}"] {
                let name = format!("{stem}{suffix}");
                assert!(reserved_device_stem(&name), "{name}");
                assert!(check_new_name(name.as_bytes(), &[]).is_err(), "{name}");
            }
        }
        for prefix in ["cOm", "LpT"] {
            for digit in "123456789\u{b9}\u{b2}\u{b3}".chars() {
                for suffix in ["", ".Hero"] {
                    let name = format!("{prefix}{digit}{suffix}");
                    assert!(reserved_device_stem(&name), "{name}");
                    assert!(check_new_name(name.as_bytes(), &[]).is_err(), "{name}");
                }
            }
        }
        for name in [
            "Co",
            "Conan",
            "NulL",
            "PrN-A",
            "AUX_B",
            "Com",
            "LPT",
            "ConIn",
            "ConOut",
            "Hero.CON",
            "Co.N",
            "CONabcdefghijkL",
        ] {
            assert_eq!(
                check_new_name(name.as_bytes(), &[]).unwrap().as_bytes(),
                name.as_bytes()
            );
        }
        // Outside the device list, still outside the new-name alphabet.
        for name in ["COM0", "LPT10", "COM\u{2074}", "C\u{f3}N", "Con\u{e9}.A"] {
            assert!(!reserved_device_stem(name), "{name}");
            assert!(check_new_name(name.as_bytes(), &[]).is_err());
        }
        assert!(check_new_name(b"CoN\xff", &[]).is_err());
        assert!(check_new_name(b"Kel", &["\u{212a}EL"]).is_err());
    }

    #[test]
    fn exact_creation_name_and_roster_collision() {
        for name in ["Ab", "A.b", "Alpha_beta", "A-b", "Abcdefghijklmno"] {
            assert_eq!(check_new_name(name.as_bytes(), &[]).unwrap(), name);
        }
        for name in [
            "",
            "A",
            "Abcdefghijklmnop",
            "A\0B",
            "A\nB",
            "A.B_C",
            "two words",
            "A1",
            "-Hero",
            "Hero.",
            "../Hero",
            "A/B",
            "A\\B",
            "RúnE",
        ] {
            assert!(check_new_name(name.as_bytes(), &[]).is_err());
        }
        assert!(check_new_name(&[0xff, 0xff], &[]).is_err());
        assert!(check_new_name(b"Hero", &["Other", "hErO"]).is_err());
    }
}
