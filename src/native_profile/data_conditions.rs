//! Structural controls use authored records. Installed controls require the named
//! build before checking the packet fixture's row-to-stat assignments.

use super::{
    ALL_CAPABILITIES, CatalogFiles, CheckedTables, Profile, RawGameFiles, ServerColumns, check_tables, gamefiles,
    installed_profile, md5, mod_hooks,
};
use crate::server_stats::tests::native_files;
use d2_tables::{DataProfile, table::Table};
use d2r_assets::item_catalog::{ITEMSTATCOST, UNIQUEITEMS};

struct StatOverride<'a> {
    base: &'a dyn CatalogFiles,
    data: Vec<u8>,
}

impl CatalogFiles for StatOverride<'_> {
    fn read(&self, path: &str) -> Result<Vec<u8>, String> {
        if path == ITEMSTATCOST {
            Ok(self.data.clone())
        } else {
            self.base.read(path)
        }
    }

    fn contains(&self, path: &str) -> bool {
        self.base.contains(path)
    }
}

#[test]
fn matching_keys_and_counts_do_not_mask_wrong_compiled_rows() {
    let base = native_files();
    let raw = base.read(ITEMSTATCOST).unwrap();
    let original = Table::parse(ITEMSTATCOST, &raw);
    let records = original.records();
    assert_eq!(records.len(), 368);
    let mut rows: Vec<_> = records.iter().map(|row| row.join("\t")).collect();
    let check = |rows: &[String], reason: Option<&str>| {
        // Keep the separator, repeated comment IDs and record counts. The keys
        // match the supplied bytes even for the three damaged tables.
        let text = format!(
            "\u{feff}{}\r\n{}\r\nExpansion\r\n{}\r\n",
            original.header.join("\t"),
            rows[..39].join("\r\n"),
            rows[39..].join("\r\n")
        );
        let files = StatOverride {
            base: &base,
            data: text.into_bytes(),
        };
        for build in [93847, 95032] {
            let result = check_tables(Profile::new(build, ALL_CAPABILITIES), &files, &|path| {
                files.read(path).ok().map(|b| md5(&b))
            });
            if let Some(reason) = reason {
                let err = result.unwrap_err();
                assert!(
                    err.starts_with(&format!("D2R build {build} v105: ")) && err.contains(reason),
                    "{err}"
                );
            } else {
                result.unwrap();
            }
        }
    };
    check(&rows, None);
    // The two resistances have identical widths and offsets.
    rows.swap(39, 41);
    check(&rows, Some("expected fireresist at stat 39"));
    rows.swap(39, 41);
    for (id, column, value, reason) in [
        (45usize, "Signed", "0", "stat 45: unexpected D2R resistance layout"),
        (348, "Send Param Bits", "8", "stat 348: expected D2R Send Param Bits 16"),
    ] {
        let mut cells = records[id].to_vec();
        cells[original.col(column).unwrap()] = value.into();
        let old = std::mem::replace(&mut rows[id], cells.join("\t"));
        check(&rows, Some(reason));
        rows[id] = old;
    }
}

fn installed_sunder_rows(build: u32) {
    let files = gamefiles::require();
    assert_eq!(installed_profile().unwrap(), Profile::new(build, ALL_CAPABILITIES));
    let raw = RawGameFiles(files);
    let checked = CheckedTables {
        data: DataProfile::D2r34Vanilla,
        base: &raw,
        key: &|path| files.content_key_bytes(path),
        holds_overlay: &|_, _| false,
        apply_hooks: &|path, bytes| mod_hooks::apply_global_asset_hooks(path, bytes).0,
    };
    let table = |path| {
        let bytes = checked.read(path).unwrap_or_else(|why| panic!("{path}: {why}"));
        Table::parse(path, bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes))
    };
    let unique = table(UNIQUEITEMS);
    let props = table("data/global/excel/properties.txt");
    let rows = unique.records();
    let properties = props.records();
    let ServerColumns::D2r { items, .. } = ServerColumns::read_d2r(&checked).unwrap() else {
        panic!("missing native columns");
    };
    // A permutation of two complete property pairs would preserve the set of
    // Sunder rows and widths but change the meaning of the received unique ID.
    for (ids, immunity, penalty) in [
        ([401usize, 426, 427], 187, 43),
        ([402, 428, 433], 189, 39),
        ([403, 429, 434], 190, 41),
        ([404, 430, 435], 191, 45),
        ([405, 431, 436], 192, 36),
        ([406, 432, 437], 193, 37),
    ] {
        for (id, code) in ids.into_iter().zip(["cm3", "cm3", "cs2"]) {
            let row = rows[id];
            assert_eq!(unique.get(row, "code"), code, "unique {id}");
            for (slot, stat) in [("prop1", immunity), ("prop2", penalty)] {
                let key = unique.get(row, slot);
                assert!(!key.is_empty(), "unique {id} {slot}");
                let property = properties
                    .iter()
                    .find(|r| props.get(r, "code") == key)
                    .unwrap_or_else(|| panic!("unique {id} missing property {key}"));
                assert_eq!(
                    props.get(property, "stat1"),
                    items.get(stat).unwrap().name.as_str(),
                    "unique {id} {slot}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires installed build 93847 data through D2R_GAME_FILES; cannot run against installed 95032"]
fn installed_sunder_rows_93847() {
    installed_sunder_rows(93847);
}

#[test]
#[ignore = "requires installed 95032 data through D2R_GAME_FILES"]
fn installed_sunder_rows_95032() {
    installed_sunder_rows(95032);
}
