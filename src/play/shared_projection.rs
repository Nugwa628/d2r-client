//! Read-only projection of a confirmed native shared stash. Keep the original
//! bytes for persistence, including the chronicle and instance data.
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::OnceLock;

use crate::live_items::{LiveItems, Place};
use crate::presentation::{SharedBank, StashView};
use d2_save::stash::Stash;
use d2_tables::{DataProfile, TxtSaveTables, table::Table};
use d2r_assets::item_catalog::{ARMOR, ITEMSTATCOST, ITEMTYPES, ItemCode, MISC, WEAPONS};

const SIDE: u8 = 10;
const TAB_GOLD_LIMIT: u32 = 2_500_000;

fn invalid(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

struct Tables {
    save: TxtSaveTables,
    classes: HashMap<ItemCode, u16>,
}

fn classes(bases: [&Table; 3]) -> io::Result<HashMap<ItemCode, u16>> {
    let mut result = HashMap::new();
    let mut index = 0usize;
    for table in bases {
        for row in table.records() {
            let code = ItemCode::new(table.get(row, "code").trim()).ok_or_else(|| invalid("invalid item class code"))?;
            let class = u16::try_from(index).map_err(|_| invalid("item class overflow"))?;
            if result.insert(code, class).is_some() {
                return Err(invalid("ambiguous item class code"));
            }
            index += 1;
        }
    }
    Ok(result)
}

fn installed() -> io::Result<&'static Tables> {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    if let Some(tables) = TABLES.get() {
        return Ok(tables);
    }
    let files = d2r_assets::gamefiles::active().ok_or_else(|| io::Error::other("no active D2R game files"))?;
    let tables = build(
        |path: &str| {
            let bytes = files.read(path).map_err(|e| io::Error::other(format!("{path}: {e}")))?;
            Ok(Table::parse(path, bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)))
        },
        crate::native_profile::data_profile(),
    )?;
    Ok(TABLES.get_or_init(|| tables))
}

/// The save tables and item class ids from the item tables `read` returns, decoded at `profile`'s stat id width.
fn build(read: impl Fn(&str) -> io::Result<Table>, profile: DataProfile) -> io::Result<Tables> {
    let bases = [read(WEAPONS)?, read(ARMOR)?, read(MISC)?];
    let save = TxtSaveTables::from_d2r_with_profile(&read(ITEMSTATCOST)?, &read(ITEMTYPES)?, bases.each_ref(), profile).map_err(invalid)?;
    let classes = classes(bases.each_ref())?;
    Ok(Tables { save, classes })
}

fn page(limits: &StashView, gold: u32, withdraw_only: bool) -> StashView {
    // StashViews supplies carried gold and free carry room before per-tab clipping.
    StashView {
        size: [SIDE; 2],
        gold_bank: Some(gold),
        max_withdraw: limits.max_withdraw.map(|room| room.min(gold)),
        withdraw_only,
        max_deposit: if withdraw_only {
            Some(0)
        } else {
            limits.max_deposit.map(|held| held.min(TAB_GOLD_LIMIT.saturating_sub(gold)))
        },
        opened: limits.opened,
        close_deferrals: limits.close_deferrals,
        ..Default::default()
    }
}

fn occupy(grid: &mut [[bool; 10]; 10], x: u8, y: u8, [w, h]: [u8; 2]) -> io::Result<()> {
    if w == 0 || h == 0 || x > SIDE || y > SIDE || w > SIDE - x || h > SIDE - y {
        return Err(invalid("invalid shared stash footprint"));
    }
    for row in y..y + h {
        for col in x..x + w {
            if std::mem::replace(&mut grid[row as usize][col as usize], true) {
                return Err(invalid("overlapping shared stash footprints"));
            }
        }
    }
    Ok(())
}

fn material(classes: &HashMap<ItemCode, u16>, seen: &mut HashSet<u16>, raw: [u8; 4], count: u32) -> io::Result<(String, u16, u32)> {
    let code = ItemCode::from_wire(&raw).ok_or_else(|| invalid("invalid material code"))?;
    let class = *classes.get(&code).ok_or_else(|| invalid("unknown material class"))?;
    if !seen.insert(class) {
        return Err(invalid("duplicate material class"));
    }
    Ok((code.as_str().to_owned(), class, count))
}

pub(super) fn chronicle_entries(bytes: &[u8]) -> io::Result<Vec<d2_save::stash::ChronicleEntry>> {
    Stash::parse_native(bytes, &installed()?.save)?.chronicle_entries()
}

pub(super) fn project(generation: u64, bytes: &[u8], pending: bool, limits: &StashView, items: &mut LiveItems) -> io::Result<SharedBank> {
    project_with(installed()?, generation, bytes, pending, limits, items)
}

fn project_with(
    tables: &Tables,
    generation: u64,
    bytes: &[u8],
    pending: bool,
    limits: &StashView,
    items: &LiveItems,
) -> io::Result<SharedBank> {
    let stash = Stash::parse_native(bytes, &tables.save)?;
    let mut pages = Vec::with_capacity(stash.pages.len());
    // Local draw handles only. Never insert into LiveItems or send as unit
    // ids. Shared actions address the confirmed tab and top-left cell.
    let mut project_item = items.shared_projector(&tables.save);
    for tab in &stash.pages {
        let mut view = page(limits, tab.gold, tab.withdraw_only());
        let mut grid = [[false; SIDE as usize]; SIDE as usize];
        let entries = tab.projection()?;
        if entries.len() != tab.items.len() {
            return Err(invalid("incomplete shared grid projection"));
        }
        for (entry, record) in entries.into_iter().zip(&tab.items) {
            let item = project_item(record)?;
            occupy(&mut grid, entry.x, entry.y, item.size)?;
            view.items.push(item);
        }
        pages.push(view);
    }
    // Material x/y encode file positions. Only the installed class addresses
    // a material, regardless of its position or localized name.
    let mut seen = HashSet::new();
    let mut materials = Vec::new();
    for entry in stash.materials.projection()? {
        materials.push(material(&tables.classes, &mut seen, entry.code, entry.count)?);
    }
    let cube = items.items().any(|item| {
        matches!(item.place, Place::Bag { .. } | Place::Stash { .. })
            && items.is_local(item)
            && item.code.as_ref().is_some_and(|code| code.as_str() == "box")
    });
    Ok(SharedBank {
        generation,
        pending,
        advanced_enabled: true,
        pages,
        materials,
        cube,
    })
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/play/shared_projection/_hook_shared_projection.rs"));

#[cfg(test)]
mod tests {
    use super::*;
    use d2_tables::SaveTables as _;

    #[test]
    fn native_empty_bank_preserves_session_and_independent_balances() {
        let tables = Tables {
            save: TxtSaveTables::default(),
            classes: HashMap::new(),
        };
        let mut stash = Stash::empty();
        stash.pages[1].gold = 123;
        let bytes = stash.encode_native(&tables.save).unwrap();
        let limits = StashView {
            opened: 4,
            close_deferrals: 2,
            max_withdraw: Some(200),
            ..Default::default()
        };
        let items = LiveItems::new(None);
        let bank = project_with(&tables, 31, &bytes, true, &limits, &items).unwrap();
        assert_eq!((bank.generation, bank.pending, bank.cube), (31, true, false));
        assert!(bank.materials.is_empty());
        assert_eq!(bank.pages.len(), 5);
        assert_eq!(bank.pages[0].gold_bank, Some(0));
        let tab = &bank.pages[1];
        assert_eq!(
            (tab.opened, tab.close_deferrals, tab.gold_bank, tab.max_withdraw),
            (4, 2, Some(123), Some(123))
        );
        assert!(project_with(&tables, 31, &[], false, &limits, &items).is_err());
    }

    /// The installed item tables with `itemstatcost` widened past the vanilla stat list (extra rows cloned from the last one).
    fn extended_tables(rows: usize) -> impl Fn(&str) -> io::Result<Table> {
        d2r_assets::gamefiles::require();
        move |path: &str| {
            let files = d2r_assets::gamefiles::active().ok_or_else(|| io::Error::other("no active D2R game files"))?;
            let bytes = files.read(path).map_err(|e| io::Error::other(format!("{path}: {e}")))?;
            let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes).to_vec();
            if path != ITEMSTATCOST {
                return Ok(Table::parse(path, &bytes));
            }
            let text = String::from_utf8_lossy(&bytes).into_owned();
            let mut lines: Vec<String> = text.lines().filter(|l| !l.trim().is_empty()).map(str::to_owned).collect();
            let name = lines[0].split('\t').position(|c| c.trim() == "Stat").unwrap();
            let template: Vec<String> = lines.last().unwrap().split('\t').map(str::to_owned).collect();
            while lines.len() - 1 < rows {
                let mut row = template.clone();
                row[name] = format!("extended_stat_{}", lines.len());
                lines.push(row.join("\t"));
            }
            Ok(Table::parse(path, lines.join("\r\n").as_bytes()))
        }
    }

    #[test]
    fn an_extended_itemstatcost_decodes_only_under_the_extended_profile() {
        let read = extended_tables(538);
        let tables = build(&read, DataProfile::D2r34Extended).expect("538 stat rows decode under the extended profile");
        assert_eq!(tables.save.data_profile(), DataProfile::D2r34Extended);
        assert_eq!((tables.save.stat_id_bits(), tables.save.stat_id_terminator()), (10, 0x3FF));
        let err = build(&read, DataProfile::D2r34Vanilla).err().expect("the vanilla profile refuses them");
        assert!(err.to_string().contains("is the end of a stat list"), "{err}");
    }

    #[test]
    fn gold_bounds_and_unknowns() {
        let mut limits = StashView::default();
        let unknown = page(&limits, 10, false);
        assert_eq!((unknown.max_deposit, unknown.max_withdraw), (None, None));
        limits.max_deposit = Some(50);
        let missing_level = page(&limits, 10, false);
        assert_eq!((missing_level.max_deposit, missing_level.max_withdraw), (Some(50), None));
        limits.max_withdraw = Some(40);
        let tab = page(&limits, TAB_GOLD_LIMIT - 9, false);
        assert_eq!((tab.max_deposit, tab.max_withdraw), (Some(9), Some(40)));
        let full = page(&limits, TAB_GOLD_LIMIT, false);
        assert_eq!((full.max_deposit, full.withdraw_only), (Some(0), false));
        limits.max_deposit = Some(0);
        let empty_purse = page(&limits, 10, false);
        assert_eq!((empty_purse.max_deposit, empty_purse.withdraw_only), (Some(0), false));
        limits.max_deposit = Some(50);
        let locked = page(&limits, 10, true);
        assert!(locked.withdraw_only);
        assert_eq!((locked.max_deposit, locked.max_withdraw), (Some(0), Some(10)));
    }

    #[test]
    fn rejects_overlap_and_bounds_including_overflow() {
        let mut grid = [[false; 10]; 10];
        occupy(&mut grid, 8, 7, [2, 3]).unwrap();
        for (x, y, size) in [
            (9, 9, [1, 1]),
            (7, 6, [2, 2]),
            (9, 0, [2, 1]),
            (0, 0, [0, 1]),
            (255, 0, [1, 1]),
            (0, 9, [1, 255]),
        ] {
            assert!(occupy(&mut grid, x, y, size).is_err());
        }
    }

    #[test]
    #[ignore = "requires installed 95032 game data"]
    fn installed_material_classes_and_empty_bank() {
        d2r_assets::gamefiles::require();
        let tables = installed().unwrap();
        let mut seen = HashSet::new();
        for code in [*b"r01 ", *b"r33 ", *b"gcv "] {
            let (name, class, count) = material(&tables.classes, &mut seen, code, 1).unwrap();
            assert_eq!(name.as_bytes(), &code[..3]);
            assert_eq!(d2_gs::stash::Slot::material(class).material_class(), Some(class));
            assert_eq!(count, 1);
        }
        let bytes = Stash::empty_bytes();
        let bank = project_with(tables, 1, &bytes, false, &StashView::default(), &LiveItems::new(None)).unwrap();
        assert_eq!(bank.pages.len(), 5);
        assert!(bank.pages.iter().all(|page| page.size == [10, 10] && page.items.is_empty()));
    }

    #[test]
    fn material_class_order_padding_and_duplicates() {
        let w = Table::parse("weapons", b"name\tcode\nA\taxe\nB\tdgr\n");
        let a = Table::parse("armor", b"name\tcode\nC\tcap\n");
        let m = Table::parse("misc", b"name\tcode\nD\tr01\n");
        let map = classes([&w, &a, &m]).unwrap();
        let mut seen = HashSet::new();
        assert_eq!(material(&map, &mut seen, *b"r01 ", 70000).unwrap(), ("r01".to_owned(), 3, 70000));
        assert!(material(&map, &mut seen, *b"R01\0", 1).is_err());
        assert!(material(&map, &mut seen, *b"??? ", 1).is_err());
        assert!(classes([&w, &a, &w]).is_err());
    }
}

#[cfg(test)]
mod advanced_flags;
