//! Socket children supply separate presentation inputs. The packet carries individual base and
//! runeword lists. Track socket custody independently of the merged stat total.

use super::{LiveItem, LiveItems, OwnStats, weapon_tooltip};
use crate::presentation::{HoverField, HoverSocketProperties, HoverSocketPropertySource, HoverSocketSlot, HoverStat, ItemHover};
use d2r_assets::item_catalog::{CatalogFiles, ItemEntry, ItemTable};
use d2r_game::skills::Tsv;
use d2_items::item_stats::{ItemStats, StatListKind};
use std::collections::HashMap;
use std::sync::OnceLock;

const POISON: [u16; 3] = [57, 58, 59];

struct Tables {
    apply_types: HashMap<(ItemTable, String), usize>,
    fillers: HashMap<String, [Option<Vec<Effect>>; 3]>,
}

#[derive(Clone, Copy)]
enum Effect {
    Stat { id: u16, param: u32, value: i64 },
    Flat { maximum: bool, value: i64 },
    Percent(i64),
}

pub(super) fn project(items: &LiveItems, item: &LiveItem, entry: &ItemEntry, hover: &ItemHover) -> HoverField<Vec<HoverSocketProperties>> {
    let (HoverField::Value(sockets), HoverField::Value(slots)) = (&hover.sockets, &hover.socket_items) else {
        return if matches!(hover.sockets, HoverField::Absent) { HoverField::Absent } else { HoverField::Unknown };
    };
    if slots.len() != usize::from(sockets.total) || sockets.filled > sockets.total {
        return HoverField::Unknown;
    }
    if !items.socket_children_current(item.id) {
        return HoverField::Unknown;
    }
    let filled = usize::from(sockets.filled);
    if !slots[..filled].iter().all(|slot| matches!(slot, HoverSocketSlot::Filled(_)))
        || !slots[filled..].iter().all(|slot| *slot == HoverSocketSlot::Empty)
    {
        return HoverField::Unknown;
    }
    if filled == 0 {
        return HoverField::Absent;
    }
    // A known server writer sends the parent's own lists and each filler as its own item, never combined values.
    if !items.stat_tables.as_ref().is_some_and(|tables| tables.writer_widths)
        || hover.identified != Some(true)
        || !matches!(&hover.stats, HoverField::Value(lists) if lists.complete)
    {
        return HoverField::Unknown;
    }
    let projection = || {
        let tables = active()?;
        let totals = items.absolute_item_stats.get(&item.id);
        let poison_total = totals.is_some_and(|keys| POISON.iter().any(|&id| keys.contains(&(id, 0))));
        slots[..filled].iter().map(|slot| {
            let HoverSocketSlot::Filled(filler) = slot else { return None };
            let child = items.get(filler.id)?;
            let child_entry = items.entry(child)?;
            if child.flags.is_none_or(|flags| flags.socketed()) { return None; }
            let (source, mut stats) = if child_entry.is_type("rune") || child_entry.is_type("gem") {
                if !matches!(child.own_stats(), OwnStats::Nothing) {
                    return None;
                }
                (HoverSocketPropertySource::FixedTable, tables.fixed(weapon_tooltip::active(), entry, child_entry.code.as_str())?)
            } else if child_entry.is_type("jewl") && child.flags.is_some_and(|flags| flags.identified()) {
                if items.absolute_item_stats.contains_key(&child.id) {
                    return None;
                }
                let stats = match child.own_stats() {
                    OwnStats::Lists(lists) => jewel_base(lists)?,
                    OwnStats::Nothing => Vec::new(),
                    _ => return None,
                };
                (HoverSocketPropertySource::JewelBase, stats)
            } else {
                return None;
            };
            if let Some(keys) = totals {
                // Absolute host receipts already cover those stat keys. Keep the poison triplet atomic.
                stats.retain(|stat| !keys.contains(&(stat.id, stat.param)) && !(poison_total && POISON.contains(&stat.id)));
            }
            Some(HoverSocketProperties { id: child.id, source, stats })
        }).collect::<Option<Vec<_>>>()
    };
    projection().map_or(HoverField::Unknown, HoverField::Value)
}

/// A loose filler's mods without a parent: flat weapon damage is the item's own minimum / maximum damage and the
/// weapon percent its enhanced damage pair.
pub(super) fn loose(code: &str) -> Option<[Vec<HoverStat>; 3]> {
    active()?.loose(code)
}

fn active() -> Option<&'static Tables> {
    static TABLES: OnceLock<Option<Tables>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES.get_or_init(|| crate::classic_tables::TableView::current().load_tooltip_tables(files, Tables::load)).as_ref()
}

impl Tables {
    fn load(files: &dyn CatalogFiles) -> Option<Self> {
        let read = |path| files.read(path).ok().map(|bytes| Tsv::parse(&bytes));
        let mut apply_types = HashMap::new();
        for kind in [ItemTable::Weapons, ItemTable::Armor, ItemTable::Misc] {
            let table = read(kind.path())?;
            if !table.has("code") || !table.has("gemapplytype") { return None; }
            for row in &table.rows {
                let code = table.get(row, "code");
                if !code.is_empty() && let Some(n @ 0..=2) = number(table.get(row, "gemapplytype")) {
                    apply_types.insert((kind, code.to_ascii_lowercase()), n as usize);
                }
            }
        }
        let stats = read("data/global/excel/itemstatcost.txt")?;
        let props = read("data/global/excel/properties.txt")?;
        let gems = read("data/global/excel/gems.txt")?;
        if !["Stat", "*ID"].iter().all(|key| stats.has(key)) || !props.has("code") || !gems.has("code") { return None; }
        let stat_ids: HashMap<_, _> = stats.rows.iter().filter_map(|row| {
            Some((stats.get(row, "Stat"), stats.get(row, "*ID").parse::<u16>().ok()?))
        }).collect();
        let prop_rows: HashMap<_, _> = props.rows.iter().map(|row| (props.get(row, "code"), row)).collect();
        let prop_cols: Vec<_> = (1..=7).map(|i| [format!("func{i}"), format!("stat{i}"), format!("set{i}"), format!("val{i}")]).collect();
        let apply_cols = ["weapon", "helm", "shield"].map(|kind| (1..=3).map(|i| {
            ["Code", "Param", "Min", "Max"].map(|field| format!("{kind}Mod{i}{field}"))
        }).collect::<Vec<_>>());
        if !prop_cols.iter().flatten().all(|key| props.has(key)) || !apply_cols.iter().flatten().flatten().all(|key| gems.has(key)) {
            return None;
        }
        let read_effects = |row: &[String], cols: &[[String; 4]]| {
            let mut effects = Vec::new();
            for [code, param, min, max] in cols {
                let code = gems.get(row, code);
                if code.is_empty() { continue; }
                let args = PropertyArgs {
                    param: number(gems.get(row, param))?, min: number(gems.get(row, min))?, max: number(gems.get(row, max))?,
                };
                let prop = prop_rows.get(code)?;
                // One Tal property supplies all three stats. An Emerald supplies three
                // fixed function-1 rows, with exactly one poison max write on the child.
                let expected_poison: &[(u16, i64)] = match code {
                    "dmg-pois" => &[(57, 15), (58, 16), (59, 17)],
                    "pois-min" => &[(57, 1)],
                    "pois-max" => &[(58, 1)],
                    "pois-len" => &[(59, 1)],
                    _ => &[],
                };
                let mut previous = None;
                let start = effects.len();
                for [func, stat, set, val] in &prop_cols {
                    let func = number(props.get(prop, func))?;
                    let stat = props.get(prop, stat);
                    if func == 0 && stat.is_empty() { continue; }
                    if number(props.get(prop, set))? != 0 || number(props.get(prop, val))? != 0 { return None; }
                    let id = stat_ids.get(stat).copied();
                    let effect = args.effect(func, id, stat.is_empty(), previous)?;
                    if let Some(&(id, function)) = expected_poison.get(effects.len() - start) {
                        if func != function || !matches!(effect, Effect::Stat { id: actual, value, .. } if actual == id && value > 0) {
                            return None;
                        }
                    } else if !expected_poison.is_empty() || matches!(effect, Effect::Stat { id: 57..=59, .. }) {
                        return None;
                    }
                    previous = match effect { Effect::Stat { value, .. } => Some(value), _ => None };
                    effects.push(effect);
                }
                let count = effects.len() - start;
                if count == 0 || (!expected_poison.is_empty() && count != expected_poison.len()) {
                    return None;
                }
            }
            Some(effects)
        };
        let fillers = gems.rows.iter().filter_map(|row| {
            let code = gems.get(row, "code");
            (!code.is_empty()).then(|| (code.to_ascii_lowercase(), std::array::from_fn(|i| read_effects(row, &apply_cols[i]))))
        }).collect();
        Some(Self { apply_types, fillers })
    }

    fn loose(&self, code: &str) -> Option<[Vec<HoverStat>; 3]> {
        let sets = self.fillers.get(code)?;
        let mut out: [Vec<HoverStat>; 3] = Default::default();
        for (stats, effects) in out.iter_mut().zip(sets) {
            let mut push = |id, param, value| if value != 0 { stats.push(HoverStat { id, param, value }); };
            for &effect in effects.as_ref()? {
                match effect {
                    Effect::Stat { id, param, value } => push(id, param, value),
                    Effect::Flat { maximum, value } => push(if maximum { 22 } else { 21 }, 0, value),
                    Effect::Percent(value) => {
                        push(17, 0, value);
                        push(18, 0, value);
                    }
                }
            }
        }
        Some(out)
    }

    fn fixed(&self, weapons: Option<&weapon_tooltip::Tables>, parent: &ItemEntry, child: &str) -> Option<Vec<HoverStat>> {
        let apply = *self.apply_types.get(&(parent.table, parent.code.as_str().to_owned()))?;
        let effects = self.fillers.get(child)?[apply].as_ref()?;
        let mut stats = Vec::new();
        let mut push = |id, param, value| if value != 0 { stats.push(HoverStat { id, param, value }); };
        for &effect in effects {
            match effect {
                Effect::Stat { id, param, value } => push(id, param, value),
                Effect::Flat { maximum, value } if parent.table == ItemTable::Weapons => {
                    for id in weapons?.flat_stat_ids(parent.code.as_str(), maximum)? { push(id, 0, value); }
                }
                // Outside a weapon the damage counts for every way to strike. The one-hand stats word it once.
                Effect::Flat { maximum, value } => push(if maximum { 22 } else { 21 }, 0, value),
                // The filler itself is no weapon, so the server never falls back to +1 maximum damage.
                Effect::Percent(value) => {
                    for id in [17, 18] { push(id, 0, value); }
                }
            }
        }
        Some(stats)
    }
}

#[derive(Clone, Copy)]
struct PropertyArgs { param: i64, min: i64, max: i64 }

impl PropertyArgs {
    fn fixed(self) -> Option<i64> { (self.min == self.max).then_some(self.min) }

    fn effect(self, func: i64, id: Option<u16>, implicit: bool, previous: Option<i64>) -> Option<Effect> {
        // Property functions 1-3, 5-8, 15-17, 20 and 24. Use fixed values and explicit damage endpoints only.
        let stat = |value: i64| Some(Effect::Stat { id: id?, param: 0, value });
        let repeated = || previous.filter(|&v| v != 0).or_else(|| self.fixed());
        match (func, self.param, implicit) {
            (5 | 6, 0, true) => self.fixed().filter(|&value| value > 0).map(|value| Effect::Flat { maximum: func == 6, value }),
            (7, 0, true) => self.fixed().filter(|&value| value > 0).map(Effect::Percent),
            (20, 0, true) => Some(Effect::Stat { id: 152, param: 0, value: 1 }),
            (1 | 2, 0, false) => stat(self.fixed()?),
            (3 | 8, 0, false) => stat(repeated()?),
            (15, _, false) if matches!(id, Some(48 | 50 | 54 | 57)) => stat(self.min),
            (16, _, false) if matches!(id, Some(49 | 51 | 55 | 58)) => stat(self.max),
            (17, 0, false) => stat(self.fixed()?),
            (17, value, false) => stat(value),
            (24, param, false) => Some(Effect::Stat { id: id?, param: u32::try_from(param).ok()?, value: repeated()? }),
            _ => None,
        }
    }
}

fn number(cell: &str) -> Option<i64> {
    if cell.is_empty() { Some(0) } else { cell.parse().ok() }
}

fn jewel_base(lists: &ItemStats) -> Option<Vec<HoverStat>> {
    let [base] = lists.lists.as_slice() else { return None };
    if base.kind != StatListKind::Base { return None; }
    Some(base.stats.iter().map(|stat| HoverStat { id: stat.id, param: stat.param, value: stat.value }).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_assets::item_catalog::{ItemCatalog, ItemCode};

    struct Files(HashMap<&'static str, String>);

    impl CatalogFiles for Files {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).map(|s| s.as_bytes().to_vec()).ok_or_else(|| format!("{rel}: not found"))
        }
        fn contains(&self, _: &str) -> bool { false }
    }

    /// Tables as a mod extends them: capital letters in base codes, own stats, property functions 17 and 24.
    fn extended() -> Files {
        const BASE: &str = "name\ttype\tcode\tgemapplytype\t2handed\t1or2handed\tmindam\tmaxdam\t2handmindam\t2handmaxdam\tminmisdam\tmaxmisdam";
        let mods: Vec<String> = ["weapon", "helm", "shield"].iter().flat_map(|kind| (1..=3).flat_map(move |i| {
            ["Code", "Param", "Min", "Max"].map(|field| format!("{kind}Mod{i}{field}"))
        })).collect();
        let row = |code: &str, sets: [&str; 3]| {
            let cells = sets.map(|set| format!("{set}\tmark\t32\t32\t32\t\t\t\t")).join("\t");
            format!("{code}\t{cells}\n")
        };
        let gems = format!("code\t{}\n", mods.join("\t"))
            + &row("r05", ["dmg-max\t\t10\t10", "dmg-max\t\t5\t5", "dmg-max\t\t5\t5"])
            + &row("r06", ["dmg%\t\t15\t15", "ac%\t\t15\t15", "ac%\t\t15\t15"])
            + &row("r35", ["all%\t\t3\t3", "all%\t\t3\t3", "all%\t\t3\t3"])
            + &row("5$c", ["raise\t765\t3\t3", "haste\t\t12\t12", "haste\t\t3\t3"])
            + &row("bad", ["haste\t\t1\t9", "haste\t\t12\t12", "haste\t\t3\t3"]);
        let slots: String = (1..=7).map(|i| format!("\tfunc{i}\tstat{i}\tset{i}\tval{i}")).collect();
        let prop = |code: &str, used: &[(u8, &str)]| {
            let cells: String = (0..7).map(|i| used.get(i).map_or("\t\t\t\t".into(), |(f, s)| format!("\t{f}\t{s}\t\t"))).collect();
            format!("{code}{cells}\n")
        };
        let props = format!("code{slots}\n")
            + &prop("dmg-max", &[(6, "")]) + &prop("dmg%", &[(7, "")]) + &prop("ac%", &[(2, "armor_pct")])
            + &prop("mark", &[(17, "marker")]) + &prop("raise", &[(24, "raise")]) + &prop("haste", &[(8, "haste")])
            + &prop("all%", &[(1, "str_pct"), (3, "dex_pct")]);
        Files(HashMap::from([
            (ItemTable::Weapons.path(), format!("{BASE}\nBow\tbow\t7@C\t0\t1\t\t\t\t3\t9\t\t\n")),
            (ItemTable::Armor.path(), format!("{BASE}\nPlate\ttors\t2@K\t1\t\t\t\t\t\t\t\t\nShield\tshld\t5@P\t2\t\t\t\t\t\t\t\t\n")),
            (ItemTable::Misc.path(), format!("{BASE}\nEth\trune\tr05\t0\t\t\t\t\t\t\t\t\n")),
            ("data/global/excel/gems.txt", gems),
            ("data/global/excel/properties.txt", props),
            ("data/global/excel/itemstatcost.txt",
                "Stat\t*ID\tValShift\top\top stat1\top stat2\top stat3\narmor_pct\t16\t\t\t\t\t\nhaste\t93\t\t\t\t\t\nraise\t155\t\t\t\t\t\n\
                 str_pct\t390\t\t\t\t\t\ndex_pct\t391\t\t\t\t\t\nmarker\t514\t\t\t\t\t\n".into()),
        ]))
    }

    #[test]
    fn extended_tables_give_every_filler_its_stats_in_every_parent() {
        let files = extended();
        let tables = Tables::load(&files).unwrap();
        let weapons = weapon_tooltip::Tables::load(&files);
        let catalog = ItemCatalog::load(&files, "enUS");
        let stats = |parent: &str, child: &str| {
            let entry = catalog.resolve(&ItemCode::new(parent).unwrap()).unwrap();
            let stats = tables.fixed(weapons.as_ref(), entry, child)?;
            Some(stats.iter().map(|s| (s.id, s.param, s.value)).collect::<Vec<_>>())
        };
        let mark = (514, 0, 32);
        assert_eq!(stats("7@C", "r05"), Some(vec![(24, 0, 10), mark]), "a two-hand bow has the two-hand maximum only");
        assert_eq!(stats("2@K", "r05"), Some(vec![(22, 0, 5), mark]), "flat damage outside a weapon");
        assert_eq!(stats("7@C", "r06"), Some(vec![(17, 0, 15), (18, 0, 15), mark]));
        assert_eq!(stats("5@P", "r06"), Some(vec![(16, 0, 15), mark]));
        assert_eq!(stats("2@K", "r35"), Some(vec![(390, 0, 3), (391, 0, 3), mark]));
        assert_eq!(stats("7@C", "5$c"), Some(vec![(155, 765, 3), mark]));
        assert_eq!(stats("7@C", "bad"), None, "a rolled value stays unknown");
        let loose = tables.loose("r05").unwrap().map(|set| set.iter().map(|s| (s.id, s.value)).collect::<Vec<_>>());
        assert_eq!(loose, [10, 5, 5].map(|value| vec![(22, value), (514, 32)]));
    }

    const STRINGS: &str = "data/local/lng/strings";

    struct Overlay<'a>(&'a dyn CatalogFiles, Option<std::path::PathBuf>);

    impl CatalogFiles for Overlay<'_> {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            let own = self.1.as_ref().and_then(|dir| std::fs::read(dir.join(rel)).ok());
            own.map_or_else(|| self.0.read(rel), Ok)
        }
        fn contains(&self, rel: &str) -> bool { self.0.contains(rel) }
        fn namespaced_strings(&self) -> Vec<String> {
            let mut out = self.0.namespaced_strings();
            for dir in self.1.iter().flat_map(|dir| std::fs::read_dir(dir.join(STRINGS)).unwrap()).map(|e| e.unwrap()).filter(|e| e.path().is_dir()) {
                let space = dir.file_name().into_string().unwrap();
                let files = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap());
                out.extend(files.filter(|name| name.ends_with(".json")).map(|name| format!("{STRINGS}/{space}/{name}")));
            }
            out
        }
    }

    impl d2r_ui::assets::Files for Overlay<'_> {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> { CatalogFiles::read(self, rel) }
        fn namespaced_strings(&self) -> Vec<String> { CatalogFiles::namespaced_strings(self) }
    }

    fn check_every_filler(files: &Overlay<'_>) {
        use d2r_ui::item_stat_lines::{self, StatLine, StatSource, StatValue, Why};

        let read = |rel: &str| CatalogFiles::read(files, rel);
        let texts = crate::presentation::tables::Tables::load(files);
        let gems = Tsv::parse(&read("data/global/excel/gems.txt").unwrap());
        let tables = Tables::load(files).unwrap();
        let weapons = weapon_tooltip::Tables::load(files);
        let catalog = ItemCatalog::load(files, "enUS");
        let codes: Vec<_> = gems.rows.iter().map(|row| gems.get(row, "code").to_ascii_lowercase()).filter(|c| !c.is_empty()).collect();
        let parents: Vec<_> = [ItemTable::Weapons, ItemTable::Armor].into_iter().flat_map(|kind| {
            let table = Tsv::parse(&read(kind.path()).unwrap());
            table.rows.iter().filter(|row| table.get(row, "hasinv") == "1").map(|row| table.get(row, "code").to_owned()).collect::<Vec<_>>()
        }).collect();
        assert!(codes.len() >= 68 && parents.len() > 300, "{} fillers, {} parents", codes.len(), parents.len());
        for code in &codes {
            let sets = tables.loose(code).unwrap_or_else(|| panic!("filler {code}"));
            assert!(sets.iter().all(|set| !set.is_empty()), "filler {code}");
            for set in &sets {
                let stats = set.iter().map(|s| StatValue { id: s.id, param: s.param, value: s.value }).collect();
                let source = StatSource::Socketed { stats, poison_sources: Some(1) };
                let lines = item_stat_lines::property_lines_with_level(texts.item_stat_text(), texts.item_skill_names(), &source, None);
                // Reanimate (23) names a monster, which the stat wording does not know yet.
                let worded = |l: &StatLine| matches!(l, StatLine::Text { .. } | StatLine::Unknown { why: Why::Func(23), .. });
                assert!(!lines.is_empty() && lines.iter().all(worded), "filler {code}: {lines:?}");
            }
            for parent in &parents {
                let entry = catalog.resolve(&ItemCode::new(parent).unwrap()).unwrap();
                assert!(tables.fixed(weapons.as_ref(), entry, code).is_some_and(|s| !s.is_empty()), "{code} in {parent}");
            }
        }
        println!("{} fillers in {} parents", codes.len(), parents.len());
    }

    #[test]
    #[ignore = "requires the installed game (D2R_GAME_FILES); D2R_EXT_MOD_DIR adds the tables of a mod package"]
    fn installed_fillers_resolve_in_every_parent() {
        let files = d2r_assets::gamefiles::require();
        let dir = std::env::var_os("D2R_EXT_MOD_DIR").map(std::path::PathBuf::from);
        for dir in [None, dir] {
            check_every_filler(&Overlay(files, dir));
        }
    }
}
