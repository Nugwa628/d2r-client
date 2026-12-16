//! Item packets use Save Bits / Save Add / Save Param Bits. Unit state packets use Send Bits,
//! Send Param Bits and Signed. Both layouts must come from the selected writer.
//!
//! Explicit D2R sessions read the top-level installed Excel tables and use compiled record numbers.
//! Classic sessions always use 1.14d, including 8-bit mastery parameters instead of D2R's 16.
//! - [`ServerColumns::from_env`] takes the classic table from, in order:
//!   1. `D2R_CLASSIC_ITEMSTATCOST=<path>` (game data from the classic archives, read on the host, never committed or
//!      packaged);
//!   2. the path `d2r-client realm` derived at start ([`ServerColumns::set_realm_default`]);
//!   3. a derivation from the host's classic Diablo II archives (`d2_tables::classic114::prepare`: `D2R_CLASSIC_DIR`,
//!      the registry `InstallPath`, the default install folders), so a run without either still reads 1.14d widths.
//! - None of them, or an unreadable table: [`ServerColumns::Missing`] with one loud error line. Item stats are
//!   refused and state payloads stay unknown; nothing is guessed with the installed columns.
//! - [`ServerColumns::Installed`] is never a session outcome; it stays for table comparisons in tests.
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use d2_items::item_stats::{StatDef, StatDefs, parse_itemstatcost};
use d2_gs::unit_states::SendWidth;
use d2_tables::classic114::{self, Outcome};
use d2_tables::table::Table;
use d2_tables::{DataProfile, SaveTables, TxtSaveTables};
use std::ops::RangeInclusive;
use d2r_assets::item_catalog::{self, CatalogFiles};

pub const CLASSIC_ITEMSTATCOST_ENV: &str = "D2R_CLASSIC_ITEMSTATCOST";

/// Fallback classic 1.14d `itemstatcost.txt` path discovered by `d2r-client realm` when
/// `D2R_CLASSIC_ITEMSTATCOST` is not explicitly set in the process environment.
static REALM_DEFAULT: OnceLock<PathBuf> = OnceLock::new();

/// Base item rows of the native D2R tables, numbered 0..=691 independently of stat ids.
pub const NATIVE_BASE_ITEMS: usize = 692;
/// Stat rows of the native D2R itemstatcost.txt.
pub const NATIVE_STAT_ROWS: usize = 368;

/// Row counts a profile's native tables may hold: exact for vanilla, native rows first plus appended rows when extended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TableLimits {
    pub items: RangeInclusive<usize>,
    pub stats: RangeInclusive<usize>,
}

impl TableLimits {
    pub fn for_profile(profile: DataProfile) -> Self {
        if profile.is_extended() {
            Self { items: NATIVE_BASE_ITEMS..=usize::from(u16::MAX), stats: NATIVE_STAT_ROWS..=profile.max_stat_count() }
        } else {
            Self { items: NATIVE_BASE_ITEMS..=NATIVE_BASE_ITEMS, stats: NATIVE_STAT_ROWS..=NATIVE_STAT_ROWS }
        }
    }

    fn describe(range: &RangeInclusive<usize>) -> String {
        if range.start() == range.end() { range.start().to_string() } else { format!("{} to {}", range.start(), range.end()) }
    }
}

/// Which stat columns the session's server writes.
#[derive(Clone, Debug, PartialEq)]
pub enum ServerColumns {
    /// Unvalidated catalog rows for comparison tests only. Never selected by a session.
    Installed,
    /// The native writer. The presentation view carries the same compiled row ids as both decoders.
    D2r {
        items: Arc<StatDefs>,
        durability_percent_op13: bool,
        state_widths: BTreeMap<u16, SendWidth>,
        itemstatcost: Arc<str>,
    },
    /// A classic server: its own table.
    Classic {
        items: StatDefs,
        durability_percent_op13: bool,
        state_widths: Result<BTreeMap<u16, SendWidth>, String>,
    },
    /// The selected table could not be found or read: item stats are refused and state payloads stay unknown.
    Missing(String),
}

impl ServerColumns {
    /// Registers a host-derived classic 1.14d `itemstatcost.txt` path for integrated
    /// `d2r-client realm` sessions (consulted only when `D2R_CLASSIC_ITEMSTATCOST` is unset).
    /// Must be called before the first [`Self::from_env`] call.
    pub fn set_realm_default(path: PathBuf) {
        let _ = REALM_DEFAULT.set(path);
    }

    /// Select once, before consulting any classic override, default or archive.
    pub fn from_env() -> &'static Self {
        static ONCE: OnceLock<ServerColumns> = OnceLock::new();
        ONCE.get_or_init(|| {
            if crate::ruleset::d2r() {
                let read = || {
                    use d2r_assets::gamefiles;
                    let files = match gamefiles::active() {
                        Some(files) => files,
                        None => gamefiles::init_from_env().map_err(|e| e.to_string())?.ok_or("no active D2R game files")?,
                    };
                    Self::read_d2r_with_profile(files, crate::native_profile::data_profile())
                };
                return read().unwrap_or_else(|why| Self::missing_d2r(crate::ruleset::d2r_profile().build, &why));
            }
            let env = std::env::var_os(CLASSIC_ITEMSTATCOST_ENV);
            let columns = Self::resolve_from(env.as_deref(), REALM_DEFAULT.get().map(PathBuf::as_path), classic114::prepare);
            match &columns {
                Self::Missing(why) => eprintln!(
                    "ERROR server columns: {why}. Item stats are refused and state lists stay unknown; the installed D2R widths are never used against the 1.14d server."
                ),
                Self::Classic { state_widths: Err(why), .. } => {
                    eprintln!("ERROR server columns: state widths: {why}; state lists stay unknown.")
                }
                _ => {}
            }
            columns
        })
    }

    /// [`Self::from_env`]'s resolution with the derivation step given (`classic114::prepare` in a session).
    pub(crate) fn resolve_from(env: Option<&OsStr>, realm_default: Option<&Path>, derive: impl FnOnce() -> Outcome) -> Self {
        if let Some(p) = env.filter(|p| !p.is_empty()) {
            return Self::read(Path::new(p));
        }
        if let Some(p) = realm_default {
            return Self::read(p);
        }
        match derive() {
            Outcome::Set { path, .. } => Self::read(&path),
            Outcome::Kept(path) => Self::read(Path::new(&path)),
            Outcome::NoInstall => Self::Missing(format!(
                "the 1.14d itemstatcost.txt is unavailable: {CLASSIC_ITEMSTATCOST_ENV} is unset and no classic Diablo II install was found (set {CLASSIC_ITEMSTATCOST_ENV} to the table or {} to the install folder)",
                classic114::DIR_ENV
            )),
            Outcome::Failed(why) => Self::Missing(format!(
                "the 1.14d itemstatcost.txt could not be derived from the classic archives: {why} (set {CLASSIC_ITEMSTATCOST_ENV} to the table)"
            )),
        }
    }

    fn missing_d2r(build: u32, reason: &str) -> Self {
        let why = format!("D2R build {build} v{}: {reason}", crate::ruleset::D2R_SAVE_VERSION);
        eprintln!("ERROR server columns: {why}. Item stats are refused and state lists stay unknown.");
        Self::Missing(why)
    }

    /// The vanilla D2R tables ([`DataProfile::D2r34Vanilla`]).
    pub(crate) fn read_d2r(files: &impl CatalogFiles) -> Result<Self, String> {
        Self::read_d2r_with_profile(files, DataProfile::D2r34Vanilla)
    }

    /// GameFiles can serve CASC bytes without ever populating its disk mirror.
    pub(crate) fn read_d2r_with_profile(files: &impl CatalogFiles, profile: DataProfile) -> Result<Self, String> {
        use item_catalog::{ARMOR, ITEMSTATCOST, ITEMTYPES, MISC, WEAPONS};

        if !profile.is_d2r_schema() {
            return Err(format!("the {profile} data profile has no native D2R tables"));
        }
        let limits = TableLimits::for_profile(profile);

        let read = |path| {
            let bytes = files.read(path).map_err(|why| format!("{path}: {why}"))?;
            Ok::<_, String>(Table::parse(path, bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)))
        };
        let isc = read(ITEMSTATCOST)?;
        let types = read(ITEMTYPES)?;
        let bases = [read(WEAPONS)?, read(ARMOR)?, read(MISC)?];
        let tables = TxtSaveTables::from_d2r_with_profile(&isc, &types, bases.each_ref(), profile)?;
        // Native tables number base items 0..=691 independently of stat ids.
        let count: usize = bases.iter().map(|t| t.records().len()).sum();
        if !limits.items.contains(&count) {
            return Err(format!("expected {} D2R base items, found {count}", TableLimits::describe(&limits.items)));
        }
        Self::d2r_columns(&isc, &tables, profile, &limits)
    }

    fn d2r_columns(isc: &Table, tables: &TxtSaveTables, profile: DataProfile, limits: &TableLimits) -> Result<Self, String> {
        let column = |name: &str| {
            let mut indices = isc.header.iter().enumerate().filter(|(_, h)| h.eq_ignore_ascii_case(name));
            match (indices.next(), indices.next()) {
                (Some((index, _)), None) => Ok(index),
                _ => Err(format!("itemstatcost.txt: missing or duplicate {name}")),
            }
        };
        let comment = column("*ID")?;
        let bits = column("Send Bits")?;
        let param = column("Send Param Bits")?;
        let signed = column("Signed")?;
        let records = isc.records();
        if !limits.stats.contains(&records.len()) {
            return Err(format!(
                "itemstatcost.txt: expected {} native stat records, found {}",
                TableLimits::describe(&limits.stats),
                records.len()
            ));
        }
        let mut defs = Vec::with_capacity(records.len());
        let mut state_widths = BTreeMap::new();
        let mut text = isc.header.join("\t");
        text.push('\n');
        // from_d2r checked row lengths, unique names, record count and the save column ranges.
        // *ID is a comment (even repeated values are legal). Existing presentation parsers
        // expect an id in that column, so give them the compiled number, preserving all data cells.
        for (index, row) in records.into_iter().enumerate() {
            let id = index as u16;
            let save = tables.stat(id).ok_or_else(|| format!("itemstatcost.txt: no save columns for stat {id}"))?;
            let number = |col: usize, max: u8| match row[col].trim() {
                "" => Ok(0),
                v => v.parse::<u8>().ok().filter(|&n| n <= max)
                    .ok_or_else(|| format!("itemstatcost.txt stat {id}: invalid {} {v:?}", isc.header[col])),
            };
            let width = SendWidth { bits: number(bits, 32)?, param_bits: number(param, 32)?, signed: number(signed, 1)? == 1 };
            // Only the retail tables have fixed layouts; an extended table sets its own offsets and parameter widths.
            if !profile.is_extended() {
                if matches!(id, 36 | 37 | 39 | 41 | 43 | 45)
                    && (save.save_bits, save.save_add, save.save_param_bits, width.bits, width.param_bits, width.signed) != (9, 200, 0, 9, 0, true)
                {
                    return Err(format!("itemstatcost.txt stat {id}: unexpected D2R resistance layout"));
                }
                if matches!(id, 166 | 342..=348) && width.param_bits != 16 {
                    return Err(format!("itemstatcost.txt stat {id}: expected D2R Send Param Bits 16"));
                }
            } else if matches!(id, 36 | 37 | 39 | 41 | 43 | 45) && !width.signed {
                return Err(format!("itemstatcost.txt stat {id}: resistances are signed"));
            }
            defs.push((id, StatDef {
                name: isc.get(row, "Stat").trim().to_owned(),
                save_bits: save.save_bits as u8,
                save_add: save.save_add,
                param_bits: save.save_param_bits as u8,
                val_shift: save.val_shift as u8,
            }));
            state_widths.insert(id, width);
            for (col, cell) in row.iter().enumerate() {
                if col != 0 {
                    text.push('\t');
                }
                if col == comment {
                    text.push_str(&id.to_string());
                } else {
                    text.push_str(cell);
                }
            }
            text.push('\n');
        }
        let items = Arc::new(StatDefs::new(defs).with_profile(profile));
        for id in [31, 72, 73, 194, 356] {
            if items.save_width(id).is_none() {
                return Err(format!("itemstatcost.txt stat {id}: invalid item field offset"));
            }
        }
        Ok(Self::D2r {
            items,
            durability_percent_op13: item_catalog::has_durability_percent_rule(text.as_bytes()),
            state_widths,
            itemstatcost: text.into(),
        })
    }

    /// The server's state list widths. The installed rows are not the server's, so [`Self::Installed`] has none.
    pub fn state_widths(&self) -> Result<&BTreeMap<u16, SendWidth>, &str> {
        match self {
            Self::Installed => Err("the installed D2R itemstatcost.txt is not the 1.14d server's table"),
            Self::D2r { state_widths, .. } => Ok(state_widths),
            Self::Classic { state_widths, .. } => state_widths.as_ref().map_err(String::as_str),
            Self::Missing(why) => Err(why),
        }
    }

    /// A classic server's table at `path`.
    pub fn read(path: &std::path::Path) -> Self {
        let read = std::fs::read(path).map_err(|e| e.to_string()).and_then(|bytes| {
            let text = String::from_utf8_lossy(&bytes);
            let items = parse_itemstatcost(&text)?;
            let state_widths = parse_send_widths(&text).map_err(|why| format!("{}: {why}", path.display()));
            let durability_percent_op13 = d2r_assets::item_catalog::has_durability_percent_rule(&bytes);
            Ok(Self::Classic { items, state_widths, durability_percent_op13 })
        });
        read.unwrap_or_else(|why| Self::Missing(format!("{CLASSIC_ITEMSTATCOST_ENV} {}: {why}", path.display())))
    }
}

/// Reads state packet widths from either Classic `ID` or installed `*ID` rows.
pub fn parse_send_widths(itemstatcost: &str) -> Result<BTreeMap<u16, SendWidth>, String> {
    let mut lines = itemstatcost.trim_start_matches('\u{feff}').lines();
    let header: Vec<&str> = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
    let col = |name: &str| header.iter().position(|h| *h == name).ok_or_else(|| format!("no `{name}` column"));
    let (id, bits, param, signed) = (col("*ID").or_else(|_| col("ID"))?, col("Send Bits")?, col("Send Param Bits")?, col("Signed")?);
    let mut widths = BTreeMap::new();
    for line in lines {
        let r: Vec<&str> = line.split('\t').map(str::trim).collect();
        let num = |c: usize| r.get(c).and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
        if let Some(stat) = r.get(id).and_then(|v| v.parse::<u16>().ok()) {
            widths.insert(stat, SendWidth { bits: num(bits), param_bits: num(param), signed: num(signed) == 1 });
        }
    }
    Ok(widths)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use item_catalog::{ARMOR, ITEMSTATCOST, ITEMTYPES, MISC, WEAPONS};
    use std::fmt::Write;

    pub(crate) struct NativeFiles(BTreeMap<&'static str, String>);

    impl CatalogFiles for NativeFiles {
        fn read(&self, path: &str) -> Result<Vec<u8>, String> {
            self.0.get(path).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("missing {path}"))
        }

        fn contains(&self, path: &str) -> bool {
            self.0.contains_key(path)
        }
    }

    pub(crate) fn native_files() -> NativeFiles {
        sized_files(NATIVE_STAT_ROWS, NATIVE_BASE_ITEMS, false)
    }

    /// Native-shaped tables with `stats` stat rows and `items` base rows; `extended` swaps in the wider layouts.
    pub(crate) fn sized_files(stats: usize, items: usize, extended: bool) -> NativeFiles {
        let header = "code\ttype\ttype2\tstackable\tquest\tquestdiffcheck\tAdvancedStashStackable";
        let mut misc = format!("{header}\nExpansion\n");
        for i in 0..items - 2 {
            writeln!(misc, "p{i:03x}\tmisc\t\t0\t0\t0\t0").unwrap();
        }
        let mut isc = String::from(
            "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tCSvBits\tCSvParam\tValShift\tSend Bits\tSend Param Bits\tSigned\n",
        );
        let (resist_bits, resist_add) = if extended { (10, 100) } else { (9, 200) };
        for id in 0..stats {
            if id == 39 {
                isc.push_str("Expansion\n");
            }
            let other = format!("stat{id}");
            let (name, bits, add) = match id {
                31 => ("armorclass", 11, 10),
                36 => ("damageresist", resist_bits, resist_add),
                37 => ("magicresist", 9, resist_add),
                39 => ("fireresist", 9, resist_add),
                41 => ("lightresist", 9, resist_add),
                43 => ("coldresist", 9, resist_add),
                45 => ("poisonresist", 9, resist_add),
                72 => ("durability", 9, 0),
                73 => ("maxdurability", 8, 0),
                112 => ("negative_offset", 7, -1),
                194 => ("item_numsockets", 4, 0),
                356 => ("questitemdifficulty", 2, 0),
                _ if extended && id >= NATIVE_STAT_ROWS => (other.as_str(), 6, 0),
                _ => (other.as_str(), 0, 0),
            };
            let (send, param) = match id {
                166 | 342..=348 => (11, if extended { 8 } else { 16 }),
                361 | 362 | 367 => (32, 0),
                _ => (9, 0),
            };
            // Deliberately repeated comments, with CSvBits distinct from Save Bits and Send Bits.
            writeln!(isc, "{name}\t213\t{bits}\t{add}\t\t10\t\t0\t{send}\t{param}\t1").unwrap();
        }
        NativeFiles(BTreeMap::from([
            (ITEMSTATCOST, isc),
            (ITEMTYPES, "Code\tEquiv1\tEquiv2\nweap\t\t\narmo\t\t\nhelm\tarmo\t\nmisc\t\t\n".into()),
            (WEAPONS, format!("{header}\nhax\tweap\t\t0\t0\t0\t0\n")),
            (ARMOR, format!("{header}\ncap\thelm\t\t0\t0\t0\t0\n")),
            (MISC, misc),
        ]))
    }

    #[test]
    fn d2r_errors_identify_the_selected_profile_and_preserve_the_table_error() {
        use d2_gs::d2r::{ALL_CAPABILITIES, Profile};

        let mut files = native_files();
        files.0.remove(ITEMSTATCOST);
        let reason = ServerColumns::read_d2r(&files).unwrap_err();
        for build in [93847, 95032] {
            let profile = Profile::new(build, ALL_CAPABILITIES);
            profile.validate().unwrap();
            let missing = ServerColumns::missing_d2r(profile.build, &reason);
            let expected = format!("D2R build {build} v{}: {reason}", profile.save_version);
            assert_eq!(missing.state_widths().unwrap_err(), expected);
            assert_eq!(missing, ServerColumns::Missing(expected));
        }
    }

    #[test]
    #[ignore = "requires installed native tables and their build marker through D2R_GAME_FILES"]
    fn installed_d2r_columns_match_native_stat_and_state_ids() {
        let files = d2r_assets::gamefiles::require();
        let profile = crate::native_profile::installed_profile().unwrap();
        eprintln!("Checking installed server columns for D2R build {}", profile.build);
        let columns = ServerColumns::read_d2r(files).unwrap_or_else(|why| panic!("build {}: {why}", profile.build));
        let ServerColumns::D2r { items, state_widths, .. } = &columns else { panic!("native writer") };
        assert_eq!(items.len(), state_widths.len());
        assert!(state_widths.keys().copied().eq(0u16..368));
        for (id, name, bits, param_bits) in [
            (212, "passive_mastery_gethit_rate", 11, 16),
            (213, "passive_mastery_attack_speed", 11, 16),
            (361, "psychicward", 32, 0),
            (362, "psychicwardmax", 32, 0),
            (367, "heraldtier", 32, 0),
        ] {
            assert_eq!(items.get(id).unwrap().name, name);
            assert_eq!(state_widths[&id], SendWidth { bits, param_bits, signed: true });
        }

        // State ids index states.txt. Their stat lists independently use the 9-bit stat ids above.
        let bytes = files.read("data/global/excel/states.txt").unwrap();
        let states = Table::parse("states.txt", bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes));
        let records = states.records();
        for (id, name) in [
            (206, "psychicward"),
            (207, "bind_demon"),
            (208, "consume"),
            (221, "eldritchblastperiodic"),
            (228, "herald"),
        ] {
            assert_eq!(states.get(records[id], "state"), name, "build {} state {id}", profile.build);
        }
        check_native_state_packet(state_widths);
    }

    #[test]
    fn d2r_state_packet_keeps_large_stat_ids_and_values() {
        let columns = ServerColumns::read_d2r(&native_files()).unwrap();
        check_native_state_packet(columns.state_widths().unwrap());
    }

    fn check_native_state_packet(state_widths: &BTreeMap<u16, SendWidth>) {
        use d2_gs::unit_states::{StateMessage, StateStat, decode_state_message};

        let message = StateMessage::All {
            unit_type: 0,
            unit_id: 1,
            states: vec![
                (206, Some(vec![
                    StateStat { stat: 361, param: 0, value: 70_000 },
                    StateStat { stat: 362, param: 0, value: 100_000 },
                ])),
                (221, None),
                (228, Some(vec![StateStat { stat: 367, param: 0, value: 3 }])),
            ],
        };
        let width = |id| state_widths.get(&id).copied();
        let bytes = message.to_server_message(width).unwrap().encode();
        assert_eq!(decode_state_message(&bytes, width).unwrap(), (message, bytes.len()));
    }

    #[test]
    fn d2r_columns_count_records_and_separate_save_and_send() {
        let columns = ServerColumns::read_d2r(&native_files()).unwrap();
        let ServerColumns::D2r { items, itemstatcost, .. } = &columns else { panic!("native writer") };
        assert_eq!(items.len(), 368);
        assert_eq!(items.get(39).unwrap().name, "fireresist");
        assert_eq!(items.get(112).unwrap().save_add, -1);
        assert_eq!(&parse_itemstatcost(itemstatcost).unwrap(), items.as_ref());
        assert_eq!(&parse_send_widths(itemstatcost).unwrap(), columns.state_widths().unwrap());
        for id in [36, 37, 39, 41, 43, 45] {
            let stat = items.get(id).unwrap();
            assert_eq!((stat.save_bits, stat.save_add), (9, 200));
            assert_eq!(columns.state_widths().unwrap()[&id], SendWidth { bits: 9, param_bits: 0, signed: true });
        }
        assert_eq!(items.get(342).unwrap().param_bits, 0);
        assert_eq!(columns.state_widths().unwrap()[&342].param_bits, 16);
    }

    #[test]
    fn d2r_columns_refuse_incomplete_or_classic_data() {
        let mut files = native_files();
        let original = files.0[ITEMSTATCOST].clone();
        for (old, new, why) in [
            ("*ID", "ID", "implicit"),
            ("Send Param Bits", "Send Bits", "duplicate"),
            ("fireresist\t213\t9\t200", "fireresist\t213\t8\t50", "resistance"),
            ("\t11\t16\t1\n", "\t11\t8\t1\n", "Send Param Bits"),
            ("\t9\t0\t1\n", "\t33\t0\t1\n", "Send Bits"),
            ("\t9\t0\t1\n", "\t9\t0\tx\n", "Signed"),
        ] {
            files.0.insert(ITEMSTATCOST, original.replacen(old, new, 1));
            let err = ServerColumns::read_d2r(&files).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        let last = original.find("stat367").unwrap();
        files.0.insert(ITEMSTATCOST, original[..last].into());
        assert!(ServerColumns::read_d2r(&files).unwrap_err().contains("368"));
        files.0.insert(ITEMSTATCOST, original);
        let last = files.0[MISC].find("p2b1").unwrap();
        files.0.get_mut(MISC).unwrap().truncate(last);
        assert!(ServerColumns::read_d2r(&files).unwrap_err().contains("692"));
        files.0.remove(ITEMSTATCOST);
        assert!(ServerColumns::read_d2r(&files).unwrap_err().contains(ITEMSTATCOST));
    }

    #[test]
    fn limits_follow_the_data_profile() {
        let vanilla = TableLimits::for_profile(DataProfile::D2r34Vanilla);
        assert_eq!((vanilla.items.clone(), vanilla.stats.clone()), (692..=692, 368..=368));
        let extended = TableLimits::for_profile(DataProfile::D2r34Extended);
        assert_eq!((extended.items, extended.stats), (692..=65_535, 368..=1023));
        assert_eq!(TableLimits::for_profile(DataProfile::Legacy114d), vanilla);
        assert!(ServerColumns::read_d2r_with_profile(&native_files(), DataProfile::Legacy114d).unwrap_err().contains("legacy-114d"));
    }

    #[test]
    fn extended_columns_read_539_stats_and_2431_items_with_their_own_layouts() {
        let files = sized_files(539, 2431, true);
        let columns = ServerColumns::read_d2r_with_profile(&files, DataProfile::D2r34Extended).unwrap();
        let ServerColumns::D2r { items, itemstatcost, .. } = &columns else { panic!("native writer") };
        assert_eq!((items.len(), items.profile(), items.stat_id_bits(), items.stat_id_terminator()), (539, DataProfile::D2r34Extended, 10, 0x3FF));
        assert_eq!(items.get(538).unwrap().name, "stat538");
        assert_eq!(items.get(36).map(|d| (d.save_bits, d.save_add)), Some((10, 100)), "the extended resistance layout is kept");
        assert_eq!(items.get(39).map(|d| (d.save_bits, d.save_add)), Some((9, 100)));
        let widths = columns.state_widths().unwrap();
        assert!(widths.keys().copied().eq(0u16..539));
        assert_eq!(widths[&342].param_bits, 8, "the extended mastery parameter width is not forced to 16");
        let reparsed = d2_items::item_stats::parse_itemstatcost_for_profile(itemstatcost, DataProfile::D2r34Extended).unwrap();
        assert_eq!(&reparsed, items.as_ref());
        // Ids 0..368 keep the native compiled numbers: the same rows of the vanilla fixture.
        let native = ServerColumns::read_d2r(&native_files()).unwrap();
        let ServerColumns::D2r { items: native_items, .. } = &native else { panic!("native writer") };
        assert_eq!(items.get(31), native_items.get(31));
        assert_eq!(items.get(194), native_items.get(194));
    }

    /// Packs `(value, width)` fields least significant bit first, like the item bitstreams.
    fn pack(fields: &[(u32, u32)]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut at = 0usize;
        for &(value, width) in fields {
            for bit in 0..width {
                if at % 8 == 0 {
                    out.push(0);
                }
                out[at / 8] |= (((value >> bit) & 1) as u8) << (at % 8);
                at += 1;
            }
        }
        out
    }

    #[test]
    fn extended_columns_decode_wide_item_stat_ids_and_the_10_bit_terminator() {
        use d2_items::item_stats::{StatListKind, decode_stat_lists};
        let extended = ServerColumns::read_d2r_with_profile(&sized_files(539, 2431, true), DataProfile::D2r34Extended).unwrap();
        let ServerColumns::D2r { items, .. } = &extended else { panic!("native writer") };
        // armorclass (11 bits, Save Add 10), then the wide stat 538 (6 bits), then the 10-bit end 0x3FF.
        let stream = pack(&[(31, 10), (10 + 150, 11), (538, 10), (37, 6), (0x3FF, 10)]);
        let stats = decode_stat_lists(&stream, 0, 0, false, items);
        assert!(stats.complete(), "{:?}", stats.stop);
        assert_eq!((stats.sum(StatListKind::Base, 31, 0), stats.sum(StatListKind::Base, 538, 0)), (Some(150), Some(37)));
        assert_eq!((stats.end_bit, stats.padding_only()), (Some(47), Some(true)));
        // The same bits under the vanilla columns are a different layout: never the same stats.
        let vanilla = ServerColumns::read_d2r(&native_files()).unwrap();
        let ServerColumns::D2r { items: narrow, .. } = &vanilla else { panic!("native writer") };
        let misread = decode_stat_lists(&stream, 0, 0, false, narrow);
        assert!(!misread.complete() || misread.sum(StatListKind::Base, 538, 0) != Some(37));
    }

    #[test]
    fn vanilla_refuses_the_extended_tables_and_extended_refuses_a_short_or_overfull_table() {
        let wide = sized_files(539, 2431, true);
        let err = ServerColumns::read_d2r(&wide).unwrap_err();
        assert!(err.contains("stat list") || err.contains("692") || err.contains("368"), "{err}");
        assert!(ServerColumns::read_d2r(&sized_files(539, 692, true)).unwrap_err().contains("stat list"), "stat 511 ends a 9-bit stat list");
        assert!(ServerColumns::read_d2r(&sized_files(368, 2431, false)).unwrap_err().contains("692"), "vanilla takes exactly 692 items");
        // Extended: native rows stay first, at least.
        let short_stats = ServerColumns::read_d2r_with_profile(&sized_files(367, 700, true), DataProfile::D2r34Extended).unwrap_err();
        assert!(short_stats.contains("368 to 1023"), "{short_stats}");
        let short_items = ServerColumns::read_d2r_with_profile(&sized_files(539, 691, true), DataProfile::D2r34Extended).unwrap_err();
        assert!(short_items.contains("692 to 65535"), "{short_items}");
        let full = ServerColumns::read_d2r_with_profile(&sized_files(1023, 692, true), DataProfile::D2r34Extended).unwrap();
        assert_eq!(full.state_widths().unwrap().len(), 1023);
        let over = ServerColumns::read_d2r_with_profile(&sized_files(1024, 692, true), DataProfile::D2r34Extended).unwrap_err();
        assert!(over.contains("end of a stat list"), "{over}");
    }

    #[test]
    fn extended_columns_keep_the_structural_checks_that_are_not_vanilla_layouts() {
        let mut files = sized_files(539, 2431, true);
        let original = files.0[ITEMSTATCOST].clone();
        for (old, new, why) in [
            ("*ID", "ID", "implicit"),
            ("\t9\t0\t1\n", "\t33\t0\t1\n", "Send Bits"),
            ("magicresist\t213\t9\t100\t\t10\t\t0\t9\t0\t1", "magicresist\t213\t9\t100\t\t10\t\t0\t9\t0\t0", "signed"),
        ] {
            files.0.insert(ITEMSTATCOST, original.replacen(old, new, 1));
            let err = ServerColumns::read_d2r_with_profile(&files, DataProfile::D2r34Extended).unwrap_err();
            assert!(err.contains(why), "{err}");
        }
        // The same layouts a vanilla table must not have are accepted only under the extended profile.
        files.0.insert(ITEMSTATCOST, original);
        assert!(ServerColumns::read_d2r_with_profile(&files, DataProfile::D2r34Extended).is_ok());
    }

    #[test]
    fn wire_classic_columns_read_or_refuse() {
        let dir = std::env::temp_dir().join(format!("wire-isc-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("itemstatcost.txt");
        std::fs::write(&path, "Stat\tID\tSave Bits\tSave Add\tSave Param Bits\tValShift\r\nfireresist\t39\t8\t50\t\t\r\n").unwrap();
        match ServerColumns::read(&path) {
            ServerColumns::Classic { items, state_widths, .. } => {
                assert_eq!(items.get(39).map(|d| (d.save_bits, d.save_add)), Some((8, 50)));
                assert!(state_widths.is_err(), "save columns do not supply state widths");
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(ServerColumns::read(&dir.join("absent.txt")), ServerColumns::Missing(w) if w.contains(CLASSIC_ITEMSTATCOST_ENV)));
        // Resolution order and refusal (`resistance_feed::statecols_tests`).
        let unused = || -> Outcome { panic!("derivation not expected") };
        assert!(matches!(ServerColumns::resolve_from(None, Some(&path), unused), ServerColumns::Classic { .. }));
        assert!(matches!(
            ServerColumns::resolve_from(Some(OsStr::new("")), Some(&path), unused),
            ServerColumns::Classic { .. }
        ));
        assert!(matches!(
            ServerColumns::resolve_from(Some(dir.join("absent.txt").as_os_str()), Some(&path), unused),
            ServerColumns::Missing(_)
        ));
        assert!(matches!(ServerColumns::resolve_from(None, None, || Outcome::NoInstall), ServerColumns::Missing(_)));
        std::fs::remove_dir_all(&dir).ok();
    }
}
