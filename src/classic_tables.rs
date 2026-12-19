//! The item catalog and price feed use the same session tables. Classic is the default and applies the
//! 1.14d cells below. D2R uses installed cells and the compiled record numbers from the session's ItemStatCost.
//! The installed stat fields remain intact. Missing native columns stay unavailable to every reader.
//!
//! Source: d2-compat (the pinned d2-proto revision, consumed only), `LATER_BUILD`, the rules the legacy server uses to
//! fit the later build's tables to 1.14d:
//! - `cells`: the keyed cells whose meaning the later build changed (`meanings::CELLS`: misc `pSpell` / `useable`,
//!   npc.txt quest price multipliers; `CellGroup` order, before the balance rows, as the rules apply them);
//! - `balance.gameplay`: the keyed row cells of the 1.14d balance (weapons / misc `minstack` / `maxstack` /
//!   `spawnstack` of the 30 throwing weapons and both quivers, misc `quest` / `spelldesc*` / `spellicon` / `version`
//!   / `TMog*` / `InvTrans` cells; armor `absorbs`, a column the installed table lacks: kept and noted).
//!
//! Rules (AUTHORED):
//! - Tables: [`TABLES`] (weapons, armor, misc, npc). Other paths pass through unchanged.
//! - Only keyed cells change: whole-column changes (`Change`), restored columns, inserted, removed and reordered rows
//!   are not applied (every reader here finds rows by code or name, and the row order and columns of the installed
//!   build stay what the other installed tables and the HD assets reference).
//! - A row is named by the rule's key columns (`code`, `npc`), the n-th row of that key (1 = the first). A rule row
//!   or column the installed table lacks keeps the installed value and is noted.
//! - Not applied, by decision: itemtypes `Equiv1` (`references::CELLS`: swor / knif / spea / pole -> mele; the
//!   installed skills.txt still names the later `blde` / `sppl` types, so only both together would be classic),
//!   the display, asset and string balance tables (presentation stays the installed build's).
//!
//! Readers of [`ClassicFiles`]:
//! - `crate::world`: the live items' catalog (`ItemEntry::max_stack` -> the "Quantity: x of y" tooltip line,
//!   `useable` -> right-click use, `quest` -> the service menus);
//! - `presentation::vendor_prices::load_feed`: store, sell, gamble, repair and refill prices (`minstack` /
//!   `maxstack`, npc.txt quest multipliers).

use std::borrow::Cow;
use std::cell::RefCell;

use d2r_assets::item_catalog::{CatalogFiles, ItemCatalog, ITEMSTATCOST};

use crate::server_stats::ServerColumns;

/// The installed paths this view changes, with their d2-compat table names.
pub const TABLES: [(&str, &str); 4] = [
    (d2r_assets::item_catalog::WEAPONS, "weapons"),
    (d2r_assets::item_catalog::ARMOR, "armor"),
    (d2r_assets::item_catalog::MISC, "misc"),
    (d2r_ui::merchant_prices::NPC, "npc"),
];

/// One keyed row rule: the key columns, the row's key (`|`-joined over the key columns), which row of that key and
/// its cells by column.
struct RowRule {
    key: &'static [&'static str],
    row: &'static str,
    nth: u16,
    cells: &'static [(&'static str, &'static str)],
}

/// The keyed row rules of table `name`: the meaning cells first, then the gameplay balance rows (module note).
fn rules_for(name: &str) -> Vec<RowRule> {
    let groups: &'static [d2_compat::CellGroup] = d2_compat::LATER_BUILD.cells;
    let gameplay: &'static [d2_compat::BalanceTable] = d2_compat::LATER_BUILD.balance.gameplay;
    let cells = groups.iter().flat_map(|g| g.cells.iter()).filter(|(table, ..)| *table == name).map(|entry| RowRule {
        key: std::slice::from_ref(&entry.1),
        row: entry.2,
        nth: 1,
        cells: entry.3,
    });
    let balance = gameplay
        .iter()
        .filter(|t| t.table == name)
        .flat_map(|t| t.rows.iter().map(move |(row, nth, cells)| RowRule { key: t.key, row, nth: *nth, cells }));
    cells.chain(balance).collect()
}

/// The table at `path` with the 1.14d cells (module note); other paths pass through. Returns the table and one note
/// for a table changed or missed: `"<name> <n> cells"`, plus `(installed values kept: ...)` for every rule row or
/// column the installed table lacks.
pub fn classic_table(path: &str, bytes: Vec<u8>) -> (Vec<u8>, Option<String>) {
    let Some(&(_, name)) = TABLES.iter().find(|(p, _)| *p == path) else { return (bytes, None) };
    let rules = rules_for(name);
    if rules.is_empty() {
        return (bytes, None);
    }
    let Ok(text) = String::from_utf8(bytes.clone()) else {
        return (bytes, Some(format!("{name}: not UTF-8, installed values kept")));
    };
    // Lines with their endings, cells split by tabs (a final '\r' stays outside the cells).
    let mut lines: Vec<(Vec<String>, &str)> = text
        .split_inclusive('\n')
        .map(|line| {
            let (body, end) = match line.strip_suffix("\r\n") {
                Some(b) => (b, "\r\n"),
                None => line.strip_suffix('\n').map_or((line, ""), |b| (b, "\n")),
            };
            (body.split('\t').map(str::to_owned).collect(), end)
        })
        .collect();
    let Some(((header, _), data)) = lines.split_first_mut() else { return (bytes, None) };
    let column = |n: &str| header.iter().position(|h| h.trim().eq_ignore_ascii_case(n));
    let (mut changed, mut missed) = (0usize, Vec::new());
    for rule in rules {
        let Some(keys) = rule.key.iter().map(|k| column(k)).collect::<Option<Vec<_>>>() else {
            missed.push(format!("key {:?}", rule.key));
            continue;
        };
        let key_of = |cells: &[String]| {
            keys.iter().map(|&k| cells.get(k).map_or("", |c| c.trim()).to_ascii_lowercase()).collect::<Vec<_>>().join("|")
        };
        let wanted = rule.row.split('|').map(|p| p.trim().to_ascii_lowercase()).collect::<Vec<_>>().join("|");
        let Some((row, _)) = data.iter_mut().filter(|(c, _)| key_of(c) == wanted).nth(usize::from(rule.nth).saturating_sub(1)) else {
            missed.push(format!("row {} #{}", rule.row, rule.nth));
            continue;
        };
        for &(col, value) in rule.cells {
            let Some(at) = column(col) else {
                missed.push(format!("{} column {col}", rule.row));
                continue;
            };
            if row.len() <= at {
                row.resize(at + 1, String::new());
            }
            if row[at].trim() != value {
                row[at] = value.to_owned();
                changed += 1;
            }
        }
    }
    let out: String = lines.iter().map(|(cells, end)| cells.join("\t") + end).collect();
    let mut note = format!("{name} {changed} cells");
    if !missed.is_empty() {
        note.push_str(&format!(" (installed values kept: {})", missed.join(", ")));
    }
    (out.into_bytes(), Some(note))
}

/// The native projection changes only the `*ID` comment. Borrow the session copy and keep the error
/// distinct from classic mode so missing columns cannot select the original comment IDs or classic rules.
#[derive(Clone, Copy)]
pub(crate) enum TableView<'a> {
    Classic,
    D2r(Result<&'a str, &'a str>),
}

impl<'a> TableView<'a> {
    pub(crate) fn current() -> TableView<'static> {
        if !crate::ruleset::d2r() {
            return TableView::Classic;
        }
        // The columns initializer must read raw GameFiles, never this adapter (OnceLock reentry).
        TableView::native(ServerColumns::from_env())
    }

    fn native(columns: &'a ServerColumns) -> Self {
        Self::D2r(match columns {
            ServerColumns::D2r { itemstatcost, .. } => Ok(itemstatcost.as_ref()),
            ServerColumns::Missing(why) => Err(why.as_str()),
            _ => Err("expected native D2R stat columns"),
        })
    }

    pub(crate) fn itemstatcost(self, installed: impl FnOnce() -> Result<Vec<u8>, String>) -> Result<Cow<'a, [u8]>, String> {
        match self {
            Self::Classic => installed().map(Cow::Owned),
            Self::D2r(table) => table.map(|s| Cow::Borrowed(s.as_bytes())).map_err(str::to_owned),
        }
    }

    /// Tooltip tables historically read installed cells in classic sessions too. Only native sessions
    /// need an adapter here, to give the tooltip loaders the same IDs as the item decoder.
    pub(crate) fn load_tooltip_tables<T>(self, files: &dyn CatalogFiles, load: impl FnOnce(&dyn CatalogFiles) -> T) -> T {
        match self {
            Self::Classic => load(files),
            native => load(&ClassicFiles::with_view(files, native)),
        }
    }
}

/// Session reader for the catalog and vendor prices. Only the classic view collects substitution notes.
pub struct ClassicFiles<'a> {
    files: &'a dyn CatalogFiles,
    view: TableView<'a>,
    notes: RefCell<Vec<String>>,
}

impl<'a> ClassicFiles<'a> {
    pub fn new(files: &'a dyn CatalogFiles) -> Self {
        Self::with_view(files, TableView::current())
    }

    pub(crate) fn with_view(files: &'a dyn CatalogFiles, view: TableView<'a>) -> Self {
        Self { files, view, notes: RefCell::new(Vec::new()) }
    }

    /// One note per table changed or missed, in read order.
    pub fn notes(&self) -> Vec<String> {
        self.notes.borrow().clone()
    }
}

impl CatalogFiles for ClassicFiles<'_> {
    fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
        if rel == ITEMSTATCOST {
            return self.view.itemstatcost(|| self.files.read(rel)).map(Cow::into_owned);
        }
        let bytes = self.files.read(rel)?;
        if matches!(self.view, TableView::D2r(_)) {
            return Ok(bytes);
        }
        let (bytes, note) = classic_table(rel, bytes);
        self.notes.borrow_mut().extend(note);
        Ok(bytes)
    }
    fn contains(&self, rel: &str) -> bool {
        self.files.contains(rel)
    }
    fn namespaced_strings(&self) -> Vec<String> {
        self.files.namespaced_strings()
    }
}

/// The active session's item catalog, or `None` when no storage is open.
pub fn item_catalog(language: &str) -> Option<ItemCatalog> {
    let files = d2r_assets::gamefiles::active()?;
    let view = ClassicFiles::new(files);
    let catalog = ItemCatalog::load(&view, language);
    let notes = view.notes();
    if !notes.is_empty() {
        eprintln!("items: 1.14d table values: {}", notes.join("; "));
    }
    Some(catalog)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod namespaced_tests {
    use std::collections::HashMap;

    use d2r_assets::item_catalog::{CatalogFiles, GEMS, ItemCatalog, ItemCode, MISC, STRING_FILES, WEAPONS};

    use super::{ClassicFiles, TableView};

    struct MemFiles {
        files: HashMap<&'static str, &'static str>,
        namespaced: Vec<String>,
    }

    impl CatalogFiles for MemFiles {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.files.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
        }

        fn contains(&self, rel: &str) -> bool {
            self.files.contains_key(rel)
        }

        fn namespaced_strings(&self) -> Vec<String> {
            self.namespaced.clone()
        }
    }

    #[test]
    fn classic_files_forwards_namespaced_strings_for_pack_names_and_gem_letters() {
        let pack_path = "data/local/lng/strings/samplepack/items.json";
        let letters_path = "data/local/lng/strings/samplepack/letters.json";
        let files = MemFiles {
            files: HashMap::from([
                (WEAPONS, "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\nDirk\tknif\tdgr\tsamplepack:101\t1\t2\tinvdgr\n"),
                (MISC, "code\tname\tnamestr\thasinv\nr01\tEl Rune\tr01\t0\nrin\tRing\trin\t0\n"),
                (GEMS, "code\tletter\nr01\tEl\n"),
                (STRING_FILES[0], r#"[{"Key":"rin","enUS":"Ring"}]"#),
                (pack_path, r#"[{"Key":"101","enUS":"Custom Dirk"},{"Key":"d2r:rin","enUS":"Overridden Ring"}]"#),
                (letters_path, r#"[{"Key":"El","enUS":"El"}]"#),
            ]),
            namespaced: vec![pack_path.to_owned(), letters_path.to_owned()],
        };
        let view = ClassicFiles::with_view(&files, TableView::Classic);
        assert_eq!(view.namespaced_strings(), files.namespaced_strings());

        let catalog = ItemCatalog::load(&view, "enUS");
        let code = |s| ItemCode::new(s).unwrap();
        assert_eq!(catalog.resolve(&code("dgr")).and_then(|e| e.display_name.as_deref()), Some("Custom Dirk"));
        assert_eq!(catalog.resolve(&code("rin")).and_then(|e| e.display_name.as_deref()), Some("Overridden Ring"));
        assert_eq!(catalog.resolve(&code("r01")).and_then(|e| e.rune_letter.as_deref()), Some("El"));
    }
}
