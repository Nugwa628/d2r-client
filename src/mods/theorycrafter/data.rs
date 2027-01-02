//! The installed game tables and strings as one searchable model.
//!
//! Everything here is read from the player's own installation at run time. The mod ships no game data: item names,
//! skills, monsters and the experience table come from the same files the client and the local server read.
//! Editions 1 and 2 use `data/global/excel/base/`, edition 3 uses `data/global/excel/`. [`LEGACY`] is the 1.14d save
//! format: its tables come from the player's classic archives, because its fields are narrower (a resistance has 8
//! bits with an offset of 50 there, and 9 bits with an offset of 200 in 3.4). Every limit the mod applies is
//! derived from the field widths of the loaded edition.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use d2_tables::TxtSaveTables;
use d2_mpq::ArchiveSet;
use d2_tables::table::Table;
use d2r_ui::item_stat_lines::{SkillNames, StatText};
use serde_json::Value;

use crate::mods::clanker::names::norm;

/// The tables [`Data`] keeps for raw row lookups.
pub const TABLES: [&str; 35] = [
    "itemstatcost", "itemtypes", "weapons", "armor", "misc", "properties", "propertygroups", "uniqueitems", "setitems", "sets", "runes",
    "magicprefix", "magicsuffix", "automagic", "rareprefix", "raresuffix", "gems", "cubemain", "skills", "skilldesc",
    "charstats", "experience", "monstats", "monstats2", "monlvl", "superuniques", "levels", "hireling",
    "difficultylevels", "treasureclassex", "states", "missiles", "monprop", "montype", "shrines",
];

const STRINGS: [&str; 10] = [
    "item-names", "item-runes", "item-nameaffixes", "item-modifiers", "item-gems", "skills", "monsters", "levels", "npcs", "ui",
];

/// The edition number the mod uses for 1.14d saves, Classic and Lord of Destruction alike.
pub const LEGACY: u8 = 0;

pub type Reader<'a> = &'a dyn Fn(&str) -> Result<Vec<u8>, String>;

#[derive(Clone, Debug, Default)]
pub struct StatInfo {
    pub id: u32,
    pub name: String,
    pub save_bits: u32,
    pub save_add: i64,
    pub save_param_bits: u32,
    /// Width of the character's own value in a save, 0 when it has none.
    pub csv_bits: u32,
    pub encode: i64,
    pub val_shift: u32,
}

impl StatInfo {
    pub fn item_range(&self) -> (i64, i64) {
        (-self.save_add, (1i64 << self.save_bits.min(32)) - 1 - self.save_add)
    }
}

#[derive(Clone, Debug, Default)]
pub struct TypeInfo {
    pub name: String,
    pub equiv: [String; 2],
    pub var_inv_gfx: i64,
    /// Socket limits for item levels up to the first threshold, up to the second and above it.
    pub max_sockets: [i64; 3],
    pub socket_levels: [i64; 2],
    pub throwable: bool,
    pub body_locs: [String; 2],
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Family {
    #[default]
    Misc,
    Weapon,
    Armor,
}

#[derive(Clone, Debug, Default)]
pub struct Base {
    pub code: String,
    pub name: String,
    pub family: Family,
    pub types: [String; 2],
    pub compact: bool,
    pub quest: bool,
    pub quest_diff_check: bool,
    pub stackable: bool,
    pub max_stack: i64,
    pub size: [u32; 2],
    pub gem_sockets: i64,
    /// Every item of this type gets a bonus that is no affix of its name.
    pub auto_prefix: bool,
    pub ac: [i64; 2],
    pub damage: [i64; 2],
    pub damage_two_hand: [i64; 2],
    pub damage_throw: [i64; 2],
    pub durability: i64,
    pub no_durability: bool,
    pub level: i64,
    pub level_req: i64,
    pub str_req: i64,
    pub dex_req: i64,
    pub speed: i64,
    /// Normal, exceptional and elite codes of the same base.
    pub tiers: [String; 3],
    pub spawnable: bool,
    /// Only in games with the expansion.
    pub expansion: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PropRoll {
    pub code: String,
    pub par: String,
    pub min: String,
    pub max: String,
}

#[derive(Clone, Debug, Default)]
pub struct PropFunc {
    pub func: i64,
    pub stat: String,
    pub set: bool,
    pub val: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Property {
    pub funcs: Vec<PropFunc>,
    pub tooltip: String,
    pub param_help: String,
    pub min_help: String,
    pub max_help: String,
}

/// A row of `propertygroups.txt`, which an item row names like a property.
#[derive(Clone, Debug, Default)]
pub struct PropertyGroup {
    /// 0 applies every choice. 1 draws as many choices as the item row's range says, 2 does so without repetition.
    pub mode: i64,
    pub choices: Vec<GroupChoice>,
}

#[derive(Clone, Debug, Default)]
pub struct GroupChoice {
    pub code: String,
    pub param: [String; 2],
    pub value: [i64; 2],
    pub weight: i64,
}

/// A unique or set item row.
#[derive(Clone, Debug, Default)]
pub struct Named {
    pub id: u32,
    pub key: String,
    pub name: String,
    pub code: String,
    pub set: String,
    pub level: i64,
    pub level_req: i64,
    pub props: Vec<PropRoll>,
    /// Partial set bonuses of a set item, one list per worn-piece step.
    pub bonuses: Vec<Vec<PropRoll>>,
    pub enabled: bool,
    /// Only in games with the expansion.
    pub expansion: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SetInfo {
    pub key: String,
    pub name: String,
    pub partial: Vec<(u32, PropRoll)>,
    pub full: Vec<PropRoll>,
}

#[derive(Clone, Debug, Default)]
pub struct Runeword {
    pub key: String,
    pub name: String,
    /// The 16-bit value a save stores: the string id of the runeword's name.
    pub string_id: Option<u32>,
    pub runes: Vec<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub props: Vec<PropRoll>,
}

#[derive(Clone, Debug, Default)]
pub struct Affix {
    /// One-based record index, the id a save stores.
    pub id: u32,
    pub name: String,
    pub level: i64,
    pub level_req: i64,
    pub rare: bool,
    pub spawnable: bool,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub mods: Vec<PropRoll>,
}

#[derive(Clone, Debug, Default)]
pub struct Skill {
    pub id: u32,
    pub key: String,
    pub name: String,
    pub description: String,
    pub class: Option<u8>,
    pub page: i64,
    pub req_level: i64,
    pub max_level: i64,
}

#[derive(Clone, Debug, Default)]
pub struct Monster {
    pub id: u32,
    pub key: String,
    pub name: String,
    pub enabled: bool,
    pub killable: bool,
    pub level: [i64; 3],
    /// Physical, magic, fire, lightning, cold and poison resistance by difficulty.
    pub resist: [[i64; 6]; 3],
    pub life: [[i64; 2]; 3],
    pub experience: [i64; 3],
    pub undead: bool,
    pub demon: bool,
    pub boss: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Level {
    pub id: u32,
    pub name: String,
    pub act: i64,
    pub monster_level: [i64; 3],
    pub waypoint: bool,
}

#[derive(Clone, Debug, Default)]
pub struct Class {
    pub id: u8,
    pub name: String,
    pub code: String,
    pub stats: [i64; 4],
    pub life_per_level: i64,
    pub mana_per_level: i64,
    pub life_per_vitality: i64,
    pub mana_per_energy: i64,
    pub stamina_per_level: i64,
    pub stamina_per_vitality: i64,
    pub stats_per_level: i64,
    pub skills_per_level: i64,
}

pub struct Data {
    pub edition: u8,
    pub tables: HashMap<&'static str, Table>,
    strings: HashMap<String, String>,
    pub stats: BTreeMap<u32, StatInfo>,
    stat_ids: HashMap<String, u32>,
    pub types: HashMap<String, TypeInfo>,
    pub bases: BTreeMap<String, Base>,
    pub properties: BTreeMap<String, Property>,
    pub property_groups: BTreeMap<String, PropertyGroup>,
    pub uniques: Vec<Named>,
    pub set_items: Vec<Named>,
    pub sets: Vec<SetInfo>,
    pub runewords: Vec<Runeword>,
    pub prefixes: Vec<Affix>,
    pub suffixes: Vec<Affix>,
    /// Rare names by stored id; 0 is empty, then the suffixes, then the prefixes.
    pub rare_names: Vec<String>,
    pub rare_suffixes: usize,
    pub skills: BTreeMap<u32, Skill>,
    skill_ids: HashMap<String, u32>,
    pub monsters: Vec<Monster>,
    pub levels: Vec<Level>,
    pub classes: Vec<Class>,
    /// Total experience at the start of each level from 1, per class.
    pub experience: Vec<Vec<u64>>,
    pub stat_text: StatText,
    pub skill_names: SkillNames,
    pub save: TxtSaveTables,
}

/// Removes the gender markers and colour codes of installed names.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '[' && rest.len() >= 4 && rest.as_bytes()[3] == b']' && rest.as_bytes()[1..3].iter().all(u8::is_ascii_lowercase) {
            rest = &rest[4..];
            continue;
        }
        if c == 'ÿ' {
            // ÿc and one colour letter
            let mut chars = rest.chars();
            chars.next();
            if chars.next() == Some('c') {
                chars.next();
                rest = chars.as_str();
                continue;
            }
        }
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out.trim().to_string()
}

fn codes(table: &Table, row: &[String], prefix: &str, count: usize) -> Vec<String> {
    (1..=count)
        .map(|n| table.get(row, &format!("{prefix}{n}")).trim().to_string())
        .filter(|c| !c.is_empty())
        .collect()
}

fn roll(table: &Table, row: &[String], [code, par, min, max]: [String; 4]) -> Option<PropRoll> {
    let code = table.get(row, &code).trim().to_string();
    // A leading star disables a cell.
    if code.is_empty() || code.starts_with('*') {
        return None;
    }
    let text = |name: &str| table.get(row, name).trim().to_string();
    Some(PropRoll { code, par: text(&par), min: text(&min), max: text(&max) })
}

fn star_id(table: &Table, row: &[String], column: &str, index: usize) -> u32 {
    table.get(row, column).trim().parse().unwrap_or(index as u32)
}

/// Reads a table of the bank shared by editions 1 and 2, past the classic archives.
fn base_bank(read: Reader<'_>, path: &str) -> Result<Vec<u8>, String> {
    let name = path.strip_prefix("data/global/excel/").map_or(path.to_string(), |n| format!("data/global/excel/base/{n}"));
    let bytes = read(&name).or_else(|_| read(path))?;
    Ok(bytes.strip_prefix(b"\xef\xbb\xbf").map(<[u8]>::to_vec).unwrap_or(bytes))
}

/// The archives of the classic installation: `D2R_CLASSIC_DIR`, the registry's install path, the default folders.
fn classic_archives() -> Result<ArchiveSet, String> {
    let mut dirs: Vec<std::path::PathBuf> = std::env::var_os(d2_tables::classic114::DIR_ENV).filter(|v| !v.is_empty()).map(Into::into).into_iter().collect();
    #[cfg(windows)]
    for key in [r"HKCU\Software\Blizzard Entertainment\Diablo II", r"HKLM\Software\WOW6432Node\Blizzard Entertainment\Diablo II"] {
        let output = std::process::Command::new("reg").args(["query", key, "/v", "InstallPath"]).output();
        let text = output.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
        dirs.extend(text.lines().filter_map(|l| Some(l.trim().strip_prefix("InstallPath")?.trim().strip_prefix("REG_SZ")?.trim().into())));
    }
    dirs.extend([r"C:\Program Files (x86)\Diablo II", r"C:\Program Files\Diablo II"].map(Into::into));
    dirs.iter()
        .find(|d| ["Patch_D2.mpq", "patch_d2.mpq", "Diablo II Patch"].iter().any(|n| d.join(n).is_file()))
        .ok_or_else(|| format!("editing a 1.14d character needs the classic game's own tables; set {} to its folder", d2_tables::classic114::DIR_ENV))
        .and_then(|d| ArchiveSet::open_dir(d))
}

/// A classic table under the column names of 3.4. `None` for files that are no tables.
fn classic_table(archives: &ArchiveSet, path: &str) -> Option<Result<Vec<u8>, String>> {
    if path.starts_with("data/global/excel/base/") {
        return None;
    }
    let name = path.strip_prefix("data/global/excel/")?;
    let found = archives.read(&format!("data\\global\\excel\\{name}"));
    Some(found.and_then(|f| f.ok_or_else(|| format!("{name} is not in the classic archives"))).map(|(_, bytes)| classic_columns(name, &bytes)))
}

fn classic_columns(name: &str, bytes: &[u8]) -> Vec<u8> {
    let renamed: &[(&str, &str)] = match name {
        "itemstatcost.txt" => &[("ID", "*ID")],
        "itemtypes.txt" => &[("MaxSock1", "MaxSockets1"), ("MaxSock25", "MaxSockets2"), ("MaxSock40", "MaxSockets3")],
        "properties.txt" => &[("*desc", "*Tooltip"), ("*param", "*Parameter")],
        "runes.txt" => &[("Rune Name", "*Rune Name")],
        "skills.txt" => &[("Id", "*Id")],
        "monstats.txt" => &[("hcIdx", "*hcIdx")],
        "levels.txt" => &[("MonLvl1Ex", "MonLvlEx"), ("MonLvl2Ex", "MonLvlEx(N)"), ("MonLvl3Ex", "MonLvlEx(H)")],
        _ => return bytes.to_vec(),
    };
    let end = bytes.iter().position(|b| matches!(b, b'\r' | b'\n')).unwrap_or(bytes.len());
    let header = String::from_utf8_lossy(&bytes[..end]);
    let header: Vec<&str> = header.split('\t').map(|c| renamed.iter().find(|r| r.0.eq_ignore_ascii_case(c.trim())).map_or(c, |r| r.1)).collect();
    [header.join("\t").as_bytes(), &bytes[end..]].concat()
}

impl Data {
    /// The tables of a native save edition, loaded once per table bank.
    pub fn for_edition(edition: u8) -> Result<Arc<Self>, String> {
        static BANKS: Mutex<[Option<Arc<Data>>; 3]> = Mutex::new([None, None, None]);
        let bank = match edition {
            LEGACY => 0,
            3 => 2,
            _ => 1,
        };
        let mut banks = BANKS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(data) = &banks[bank] {
            return Ok(data.clone());
        }
        use d2r_assets::gamefiles;
        let files = match gamefiles::active() {
            Some(files) => files,
            None => gamefiles::init_from_env().map_err(|e| e.to_string())?.ok_or("no active D2R game files")?,
        };
        let installed = |path: &str| files.read(path).map_err(|e| e.to_string());
        let data = if edition == LEGACY {
            let archives = classic_archives()?;
            Self::load(edition, &|path| classic_table(&archives, path).unwrap_or_else(|| installed(path)))?
        } else {
            Self::load(edition, &installed)?
        };
        let data = Arc::new(data);
        banks[bank] = Some(data.clone());
        Ok(data)
    }

    pub fn load(edition: u8, read: Reader<'_>) -> Result<Self, String> {
        let base = matches!(edition, 1 | 2);
        let installed = read;
        let read = |path: &str| -> Result<Vec<u8>, String> {
            let bytes = match path.strip_prefix("data/global/excel/").filter(|_| base) {
                Some(name) => read(&format!("data/global/excel/base/{name}")).or_else(|_| read(path)),
                None => read(path),
            };
            bytes.map(|b| b.strip_prefix(b"\xef\xbb\xbf").map(<[u8]>::to_vec).unwrap_or(b))
        };
        let mut tables = HashMap::new();
        for name in TABLES {
            match read(&format!("data/global/excel/{name}.txt")) {
                Ok(bytes) => {
                    tables.insert(name, Table::parse(name, &bytes));
                }
                Err(e) if matches!(name, "monlvl" | "states" | "missiles" | "monprop" | "montype" | "shrines" | "treasureclassex" | "propertygroups") => {
                    eprintln!("theorycrafter: {name}.txt is not available: {e}");
                }
                Err(e) => return Err(format!("{name}.txt: {e}")),
            }
        }
        let mut strings = HashMap::new();
        let mut runeword_ids = HashMap::new();
        for file in STRINGS {
            let Ok(bytes) = read(&format!("data/local/lng/strings/{file}.json")) else { continue };
            let Ok(Value::Array(rows)) = serde_json::from_slice::<Value>(&bytes) else { continue };
            for row in rows {
                let Some(key) = row.get("Key").and_then(Value::as_str) else { continue };
                if let Some(text) = row.get("enUS").and_then(Value::as_str) {
                    strings.entry(key.to_string()).or_insert_with(|| plain(text));
                }
                if file == "item-runes" && let Some(id) = row.get("id").and_then(Value::as_u64) {
                    runeword_ids.entry(key.to_string()).or_insert(id as u32);
                }
            }
        }
        let text = |key: &str| strings.get(key).cloned().unwrap_or_else(|| key.to_string());

        let t = &tables["itemstatcost"];
        let mut stats = BTreeMap::new();
        let mut stat_ids = HashMap::new();
        for (i, row) in t.records().into_iter().enumerate() {
            let id = star_id(t, row, "*ID", i);
            let name = t.get(row, "Stat").trim().to_string();
            stat_ids.entry(name.to_ascii_lowercase()).or_insert(id);
            stats.insert(id, StatInfo {
                id,
                name,
                save_bits: t.int(row, "Save Bits") as u32,
                save_add: t.int(row, "Save Add"),
                save_param_bits: t.int(row, "Save Param Bits") as u32,
                csv_bits: t.int(row, "CSvBits") as u32,
                encode: t.int(row, "Encode"),
                val_shift: t.int(row, "ValShift") as u32,
            });
        }

        let t = &tables["itemtypes"];
        let mut types = HashMap::new();
        for row in t.records() {
            let cell = |name: &str| t.get(row, name).trim().to_string();
            let code = cell("Code");
            if code.is_empty() {
                continue;
            }
            types.entry(code).or_insert(TypeInfo {
                name: cell("ItemType"),
                equiv: [cell("Equiv1"), cell("Equiv2")],
                var_inv_gfx: t.int(row, "VarInvGfx"),
                max_sockets: [t.int(row, "MaxSockets1"), t.int(row, "MaxSockets2"), t.int(row, "MaxSockets3")],
                socket_levels: if t.col("MaxSocketsLevelThreshold1").is_some() {
                    [t.int(row, "MaxSocketsLevelThreshold1"), t.int(row, "MaxSocketsLevelThreshold2")]
                } else {
                    [25, 40]
                },
                throwable: t.int(row, "Throwable") != 0,
                body_locs: [cell("BodyLoc1"), cell("BodyLoc2")],
            });
        }

        let mut bases = BTreeMap::new();
        for (name, family) in [("weapons", Family::Weapon), ("armor", Family::Armor), ("misc", Family::Misc)] {
            let t = &tables[name];
            for row in t.records() {
                let cell = |name: &str| t.get(row, name).trim().to_string();
                let code = cell("code");
                // Gold is a character value, and the 3.4 bank for the older editions keeps untyped rows of items
                // those editions do not have.
                if code.is_empty() || code == "gld" || (cell("type").is_empty() && cell("type2").is_empty()) {
                    continue;
                }
                let pair = |a: &str, b: &str| [t.int(row, a), t.int(row, b)];
                let key = cell("namestr");
                let base = Base {
                    name: strings.get(&key).or_else(|| strings.get(&code)).cloned().unwrap_or_else(|| cell("name")),
                    family,
                    types: [cell("type"), cell("type2")],
                    compact: t.int(row, "compactsave") != 0,
                    quest: t.int(row, "quest") != 0,
                    quest_diff_check: t.int(row, "questdiffcheck") != 0,
                    stackable: t.int(row, "stackable") != 0,
                    max_stack: t.int(row, "maxstack"),
                    size: [t.int(row, "invwidth").max(1) as u32, t.int(row, "invheight").max(1) as u32],
                    auto_prefix: t.int(row, "auto prefix") > 0,
                    gem_sockets: if t.int(row, "hasinv") != 0 { t.int(row, "gemsockets") } else { 0 },
                    ac: pair("minac", "maxac"),
                    damage: pair("mindam", "maxdam"),
                    damage_two_hand: pair("2handmindam", "2handmaxdam"),
                    damage_throw: pair("minmisdam", "maxmisdam"),
                    durability: t.int(row, "durability"),
                    no_durability: t.int(row, "nodurability") != 0,
                    level: t.int(row, "level"),
                    level_req: t.int(row, "levelreq"),
                    str_req: t.int(row, "reqstr"),
                    dex_req: t.int(row, "reqdex"),
                    speed: t.int(row, "speed"),
                    tiers: [cell("normcode"), cell("ubercode"), cell("ultracode")],
                    spawnable: t.int(row, "spawnable") != 0,
                    expansion: t.int(row, "version") >= 100,
                    code: code.clone(),
                };
                bases.entry(code).or_insert(base);
            }
        }

        let t = &tables["properties"];
        let mut properties = BTreeMap::new();
        for row in t.records() {
            let code = t.get(row, "code").trim().to_ascii_lowercase();
            if code.is_empty() {
                continue;
            }
            let funcs = (1..=7)
                .map(|n| PropFunc {
                    func: t.int(row, &format!("func{n}")),
                    stat: t.get(row, &format!("stat{n}")).trim().to_string(),
                    set: t.int(row, &format!("set{n}")) != 0,
                    val: t.int(row, &format!("val{n}")),
                })
                .filter(|f| f.func != 0)
                .collect();
            let cell = |name: &str| t.get(row, name).trim().to_string();
            properties.entry(code).or_insert(Property {
                funcs,
                tooltip: cell("*Tooltip"),
                param_help: cell("*Parameter"),
                min_help: cell("*Min"),
                max_help: cell("*Max"),
            });
        }

        let mut property_groups = BTreeMap::new();
        for row in tables.get("propertygroups").into_iter().flat_map(|t| t.records().into_iter().map(move |row| (t, row))) {
            let (t, row) = row;
            let code = t.get(row, "code").trim().to_ascii_lowercase();
            if code.is_empty() || properties.contains_key(&code) {
                continue;
            }
            let choices = (1..=8)
                .map(|n| GroupChoice {
                    code: t.get(row, &format!("Prop{n}")).trim().to_ascii_lowercase(),
                    param: [format!("ParMin{n}"), format!("ParMax{n}")].map(|c| t.get(row, &c).trim().to_string()),
                    value: [t.int(row, &format!("ModMin{n}")), t.int(row, &format!("ModMax{n}"))],
                    weight: t.int(row, &format!("Chance{n}")).max(0),
                })
                // Only ordinary properties may be chosen, so a group never holds another.
                .filter(|c| properties.contains_key(&c.code))
                .collect();
            property_groups.entry(code).or_insert(PropertyGroup { mode: t.int(row, "PickMode"), choices });
        }

        let plain_rolls = |t: &Table, row: &[String], count: usize| -> Vec<PropRoll> {
            (1..=count)
                .filter_map(|n| roll(t, row, [format!("prop{n}"), format!("par{n}"), format!("min{n}"), format!("max{n}")]))
                .collect()
        };
        let t = &tables["uniqueitems"];
        let uniques: Vec<_> = t
            .records()
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let key = t.get(row, "index").trim().to_string();
                Named {
                    id: star_id(t, row, "*ID", i),
                    name: text(&key),
                    key,
                    code: t.get(row, "code").trim().to_string(),
                    level: t.int(row, "lvl"),
                    level_req: t.int(row, "lvl req"),
                    props: plain_rolls(t, row, 12),
                    enabled: if t.col("enabled").is_some() { t.int(row, "enabled") != 0 } else { t.int(row, "disabled") == 0 && t.int(row, "spawnable") != 0 },
                    expansion: t.int(row, "version") >= 100,
                    ..Named::default()
                }
            })
            .filter(|u| !u.code.is_empty())
            .collect();
        let t = &tables["setitems"];
        let set_items: Vec<_> = t
            .records()
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let key = t.get(row, "index").trim().to_string();
                let bonuses = (1..=5)
                    .map(|n| {
                        ["a", "b"]
                            .into_iter()
                            .filter_map(|s| roll(t, row, [format!("aprop{n}{s}"), format!("apar{n}{s}"), format!("amin{n}{s}"), format!("amax{n}{s}")]))
                            .collect()
                    })
                    .collect();
                Named {
                    id: star_id(t, row, "*ID", i),
                    name: text(&key),
                    key,
                    code: t.get(row, "item").trim().to_string(),
                    set: t.get(row, "set").trim().to_string(),
                    level: t.int(row, "lvl"),
                    level_req: t.int(row, "lvl req"),
                    props: plain_rolls(t, row, 9),
                    bonuses,
                    enabled: t.int(row, "disabled") == 0,
                    expansion: false,
                }
            })
            .filter(|s| !s.code.is_empty())
            .collect();
        let t = &tables["sets"];
        let sets = t
            .records()
            .into_iter()
            .map(|row| {
                let key = t.get(row, "index").trim().to_string();
                let partial = (2..=5)
                    .flat_map(|n| ["a", "b"].map(|s| (n, s)))
                    .filter_map(|(n, s)| {
                        roll(t, row, [format!("PCode{n}{s}"), format!("PParam{n}{s}"), format!("PMin{n}{s}"), format!("PMax{n}{s}")]).map(|p| (n, p))
                    })
                    .collect();
                let full = (1..=8)
                    .filter_map(|n| roll(t, row, [format!("FCode{n}"), format!("FParam{n}"), format!("FMin{n}"), format!("FMax{n}")]))
                    .collect();
                SetInfo { name: text(&key), key, partial, full }
            })
            .filter(|s| !s.key.is_empty())
            .collect();
        let t = &tables["runes"];
        let runewords = t
            .records()
            .into_iter()
            .filter(|row| t.int(row, "complete") != 0)
            .map(|row| {
                let key = t.get(row, "Name").trim().to_string();
                Runeword {
                    name: strings.get(&key).cloned().unwrap_or_else(|| t.get(row, "*Rune Name").trim().to_string()),
                    string_id: runeword_ids.get(&key).copied(),
                    key,
                    runes: codes(t, row, "Rune", 6),
                    include: codes(t, row, "itype", 6),
                    exclude: codes(t, row, "etype", 3),
                    props: (1..=7)
                        .filter_map(|n| roll(t, row, [format!("T1Code{n}"), format!("T1Param{n}"), format!("T1Min{n}"), format!("T1Max{n}")]))
                        .collect(),
                }
            })
            .collect();
        let affixes = |name: &str| -> Vec<Affix> {
            let t = &tables[name];
            t.records()
                .into_iter()
                .enumerate()
                .map(|(i, row)| Affix {
                    id: i as u32 + 1,
                    name: text(t.get(row, "Name").trim()),
                    level: t.int(row, "level"),
                    level_req: t.int(row, "levelreq"),
                    rare: t.int(row, "rare") != 0,
                    spawnable: t.int(row, "spawnable") != 0,
                    include: codes(t, row, "itype", 7),
                    exclude: codes(t, row, "etype", 5),
                    mods: (1..=3)
                        .filter_map(|n| roll(t, row, [format!("mod{n}code"), format!("mod{n}param"), format!("mod{n}min"), format!("mod{n}max")]))
                        .collect(),
                })
                .collect()
        };
        let (prefixes, suffixes) = (affixes("magicprefix"), affixes("magicsuffix"));
        let mut rare_names = vec![String::new()];
        let names = |name: &str| -> Vec<String> {
            let t = &tables[name];
            t.records().into_iter().map(|row| text(t.get(row, "name").trim())).collect()
        };
        let suffix_names = names("raresuffix");
        let rare_suffixes = suffix_names.len();
        rare_names.extend(suffix_names);
        rare_names.extend(names("rareprefix"));

        let t = &tables["charstats"];
        let mut classes: Vec<Class> = Vec::new();
        for row in t.records() {
            let name = t.get(row, "class").trim().to_string();
            if name.is_empty() {
                continue;
            }
            classes.push(Class {
                id: classes.len() as u8,
                code: ["ama", "sor", "nec", "pal", "bar", "dru", "ass", "war"].get(classes.len()).copied().unwrap_or("").into(),
                name,
                stats: ["str", "dex", "vit", "int"].map(|c| t.int(row, c)),
                life_per_level: t.int(row, "LifePerLevel"),
                mana_per_level: t.int(row, "ManaPerLevel"),
                life_per_vitality: t.int(row, "LifePerVitality"),
                mana_per_energy: t.int(row, "ManaPerMagic"),
                stamina_per_level: t.int(row, "StaminaPerLevel"),
                stamina_per_vitality: t.int(row, "StaminaPerVitality"),
                stats_per_level: t.int(row, "StatPerLevel"),
                skills_per_level: if t.col("SkillsPerLevel").is_some() { t.int(row, "SkillsPerLevel") } else { 1 },
            });
        }

        let t = &tables["skilldesc"];
        let desc: HashMap<String, (String, String, i64)> = t
            .records()
            .into_iter()
            .map(|row| {
                let cell = |name: &str| t.get(row, name).trim().to_string();
                (cell("skilldesc").to_ascii_lowercase(), (cell("str name"), cell("str long"), t.int(row, "SkillPage")))
            })
            .collect();
        let t = &tables["skills"];
        let mut skills = BTreeMap::new();
        let mut skill_ids = HashMap::new();
        for (i, row) in t.records().into_iter().enumerate() {
            let id = star_id(t, row, "*Id", i);
            let key = t.get(row, "skill").trim().to_string();
            let info = desc.get(&t.get(row, "skilldesc").trim().to_ascii_lowercase());
            let class = t.get(row, "charclass").trim();
            let skill = Skill {
                id,
                name: info.and_then(|d| strings.get(&d.0)).cloned().unwrap_or_else(|| key.clone()),
                description: info.and_then(|d| strings.get(&d.1)).cloned().unwrap_or_default(),
                class: classes.iter().find(|c| !class.is_empty() && c.code == class).map(|c| c.id),
                page: info.map_or(0, |d| d.2),
                req_level: t.int(row, "reqlevel"),
                max_level: t.int(row, "maxlvl"),
                key,
            };
            skill_ids.entry(norm(&skill.key)).or_insert(id);
            skills.insert(id, skill);
        }
        for skill in skills.values().filter(|s| s.class.is_some()).chain(skills.values()) {
            skill_ids.entry(norm(&skill.name)).or_insert(skill.id);
        }

        let t = &tables["monstats"];
        const BY_DIFFICULTY: [&str; 3] = ["", "(N)", "(H)"];
        let monsters = t
            .records()
            .into_iter()
            .enumerate()
            .map(|(i, row)| {
                let by = |name: &str| BY_DIFFICULTY.map(|d| t.int(row, &format!("{name}{d}")));
                let key = t.get(row, "Id").trim().to_string();
                let life = [["minHP", "maxHP"], ["MinHP(N)", "MaxHP(N)"], ["MinHP(H)", "MaxHP(H)"]].map(|p| p.map(|c| t.int(row, c)));
                Monster {
                    id: star_id(t, row, "*hcIdx", i),
                    name: strings.get(t.get(row, "NameStr").trim()).cloned().unwrap_or_else(|| key.clone()),
                    key,
                    enabled: t.int(row, "enabled") != 0,
                    killable: t.int(row, "killable") != 0,
                    level: by("Level"),
                    resist: BY_DIFFICULTY.map(|d| ["ResDm", "ResMa", "ResFi", "ResLi", "ResCo", "ResPo"].map(|r| t.int(row, &format!("{r}{d}")))),
                    life,
                    experience: by("Exp"),
                    undead: t.int(row, "lUndead") != 0 || t.int(row, "hUndead") != 0,
                    demon: t.int(row, "demon") != 0,
                    boss: t.int(row, "boss") != 0,
                }
            })
            .collect();
        let t = &tables["levels"];
        let levels = t
            .records()
            .into_iter()
            .enumerate()
            .map(|(i, row)| Level {
                id: t.get(row, "Id").trim().parse().unwrap_or(i as u32),
                name: text(t.get(row, "LevelName").trim()),
                act: t.int(row, "Act") + 1,
                monster_level: ["MonLvlEx", "MonLvlEx(N)", "MonLvlEx(H)"].map(|c| t.int(row, c)),
                waypoint: t.get(row, "Waypoint").trim().parse::<u32>().is_ok_and(|w| w != 255),
            })
            .filter(|l| l.id != 0)
            .collect();
        let t = &tables["experience"];
        let mut experience = vec![Vec::new(); classes.len()];
        for row in t.records().into_iter().filter(|row| t.get(row, "Level").trim().parse::<u32>().is_ok()) {
            for (class, out) in classes.iter().zip(&mut experience) {
                out.push(t.get(row, &class.name).trim().parse().unwrap_or(0));
            }
        }

        // The wording of the shared stats and skills is the same, and the classic tables lack its newer columns.
        let read_text = |path: &str| if edition == LEGACY { base_bank(installed, path) } else { read(path) };
        let stat_text = StatText::load(read_text)?;
        let skill_names = SkillNames::load(read_text)?;
        let item_bases = [&tables["weapons"], &tables["armor"], &tables["misc"]];
        let save = if edition == LEGACY {
            TxtSaveTables::from_tables(&tables["itemstatcost"], &tables["itemtypes"], item_bases)
        } else if base {
            TxtSaveTables::from_d2r_base(&tables["itemstatcost"], &tables["itemtypes"], item_bases)?
        } else {
            TxtSaveTables::from_d2r(&tables["itemstatcost"], &tables["itemtypes"], item_bases)?
        };
        Ok(Self {
            edition, tables, strings, stats, stat_ids, types, bases, properties, property_groups, uniques, set_items, sets, runewords,
            prefixes, suffixes, rare_names, rare_suffixes, skills, skill_ids, monsters, levels, classes, experience,
            stat_text, skill_names, save,
        })
    }

    /// The largest value the save's field for a character stat holds.
    pub fn hero_limit(&self, id: u16) -> i64 {
        self.stats.get(&u32::from(id)).map_or(0, |s| (1i64 << s.csv_bits.min(32)) - 1)
    }

    /// The smallest and the largest value the save's field for an item stat holds.
    pub fn item_range(&self, name: &str) -> Option<(i64, i64)> {
        self.stat_id(name).and_then(|id| self.stats.get(&id)).filter(|s| s.save_bits != 0).map(StatInfo::item_range)
    }

    pub fn text(&self, key: &str) -> String {
        self.strings.get(key).cloned().unwrap_or_else(|| key.to_string())
    }

    /// A stat by table name or number.
    pub fn stat_id(&self, name: &str) -> Option<u32> {
        let name = name.trim();
        match name.parse::<u32>() {
            Ok(id) => self.stats.contains_key(&id).then_some(id),
            Err(_) => self.stat_ids.get(&name.to_ascii_lowercase()).copied(),
        }
    }

    /// A skill by number, table name or displayed name.
    pub fn skill_id(&self, name: &str) -> Option<u32> {
        match name.trim().parse::<u32>() {
            Ok(id) => self.skills.contains_key(&id).then_some(id),
            Err(_) => self.skill_ids.get(&norm(name)).copied(),
        }
    }

    /// A class by number, name or three-letter code.
    pub fn class(&self, name: &str) -> Option<&Class> {
        let wanted = norm(name);
        self.classes.iter().find(|c| c.id.to_string() == wanted || norm(&c.name) == wanted || c.code == wanted)
    }

    /// The item type `code` or one of its parents is `target`.
    pub fn type_is(&self, code: &str, target: &str) -> bool {
        let mut open = vec![code];
        let mut seen = HashSet::new();
        while let Some(code) = open.pop() {
            if code.is_empty() || !seen.insert(code) {
                continue;
            }
            if code == target {
                return true;
            }
            if let Some(t) = self.types.get(code) {
                open.extend(t.equiv.iter().map(String::as_str));
            }
        }
        false
    }

    pub fn item_is(&self, code: &str, target: &str) -> bool {
        code == target || self.bases.get(code).is_some_and(|b| b.types.iter().any(|t| self.type_is(t, target)))
    }

    pub fn fits(&self, code: &str, include: &[String], exclude: &[String]) -> bool {
        include.iter().any(|t| self.item_is(code, t)) && !exclude.iter().any(|t| self.item_is(code, t))
    }

    /// The most sockets this base takes at an item level.
    pub fn max_sockets(&self, base: &Base, ilvl: i64) -> i64 {
        let by_type = self.types.get(&base.types[0]).map_or(0, |t| {
            if ilvl > t.socket_levels[1] {
                t.max_sockets[2]
            } else if ilvl > t.socket_levels[0] {
                t.max_sockets[1]
            } else {
                t.max_sockets[0]
            }
        });
        by_type.min(base.gem_sockets).min(i64::from(base.size[0] * base.size[1])).clamp(0, 6)
    }

    /// An item base by code or displayed name.
    pub fn base(&self, name: &str) -> Option<&Base> {
        let name = name.trim();
        self.bases.get(name).or_else(|| {
            let wanted = norm(name);
            self.bases.values().filter(|b| norm(&b.name) == wanted).max_by_key(|b| b.spawnable)
        })
    }

    /// A unique item by name. A base name such as "Shako" works when exactly one enabled unique uses that base.
    pub fn unique(&self, name: &str) -> Option<&Named> {
        find_named(&self.uniques, name).or_else(|| {
            let mut of_base = self.uniques_of(&self.base(name)?.code);
            of_base.next().filter(|_| of_base.next().is_none())
        })
    }

    pub fn uniques_of<'a>(&'a self, code: &'a str) -> impl Iterator<Item = &'a Named> + 'a {
        self.uniques.iter().filter(move |u| u.enabled && u.code == code)
    }

    pub fn set_item(&self, name: &str) -> Option<&Named> {
        find_named(&self.set_items, name)
    }

    pub fn runeword(&self, name: &str) -> Option<&Runeword> {
        let wanted = norm(name);
        self.runewords.iter().find(|r| norm(&r.name) == wanted || norm(&r.key) == wanted)
    }

    pub fn monster(&self, name: &str) -> Option<&Monster> {
        if let Ok(id) = name.trim().parse::<u32>() {
            return self.monsters.iter().find(|m| m.id == id);
        }
        let wanted = norm(name);
        self.monsters.iter().find(|m| norm(&m.key) == wanted).or_else(|| {
            let named = |m: &&Monster| m.enabled && norm(&m.name) == wanted;
            // Several rows can share a name: the first one that can be killed is the one of the normal game.
            let first = |killable: bool| self.monsters.iter().filter(named).find(|m| !killable || m.killable);
            first(true).or_else(|| first(false)).or_else(|| {
                // English plurals: "zombies", "fallen shamans".
                let single = wanted.strip_suffix('s')?;
                self.monsters.iter().find(|m| m.enabled && norm(&m.name) == single)
            })
        })
    }

    pub fn level(&self, name: &str) -> Option<&Level> {
        if let Ok(id) = name.trim().parse::<u32>() {
            return self.levels.iter().find(|l| l.id == id);
        }
        let wanted = norm(name);
        self.levels.iter().find(|l| norm(&l.name) == wanted).or_else(|| {
            let wanted = wanted.strip_prefix("the").unwrap_or(&wanted);
            self.levels.iter().find(|l| norm(&l.name).strip_prefix("the").unwrap_or(&norm(&l.name)) == wanted)
        })
    }
}

/// By name, table key or `#` and the row's id, which also tells rows of one name apart.
fn find_named<'a>(list: &'a [Named], name: &str) -> Option<&'a Named> {
    if let Some(id) = name.trim().strip_prefix('#') {
        return list.iter().find(|n| n.id.to_string() == id);
    }
    let wanted = norm(name);
    list.iter().filter(|n| norm(&n.name) == wanted || norm(&n.key) == wanted).max_by_key(|n| n.enabled)
}
