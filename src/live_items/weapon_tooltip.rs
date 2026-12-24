//! Item-card physical damage. The installed base, confirmed flags and item-local lists supply the inputs.
//! Account for inferior and ethereal quality, stat ops 1 and 13 and property functions 5 and 6.
//! D2R rendering parity needs separate verification.

use crate::presentation::{HoverField, HoverQuality, HoverSocketPropertySource, ItemHover, WeaponDamage};
use d2r_assets::item_catalog::{CatalogFiles, ItemEntry, WEAPONS};
use d2r_game::skills::Tsv;
use std::collections::{HashMap, HashSet};
use std::sync::OnceLock;

const MODES: [(&str, &str, u16, u16); 3] = [
    ("mindam", "maxdam", 21, 22),
    ("2handmindam", "2handmaxdam", 23, 24),
    ("minmisdam", "maxmisdam", 159, 160),
];
const ENHANCED: [u16; 2] = [18, 17];
const STAT_COST: &str = "data/global/excel/itemstatcost.txt";

#[derive(Clone, Copy)]
struct Weapon {
    base: [Option<(i64, i64)>; 3],
}

pub(super) struct Tables {
    weapons: HashMap<String, Weapon>,
    unsupported: HashSet<u16>,
}

pub(super) fn active() -> Option<&'static Tables> {
    static TABLES: OnceLock<Option<Tables>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES.get_or_init(|| crate::classic_tables::TableView::current().load_tooltip_tables(files, Tables::load)).as_ref()
}

impl Tables {
    pub(super) fn load(files: &dyn CatalogFiles) -> Option<Self> {
        let weapons = Tsv::parse(&files.read(WEAPONS).ok()?);
        let stats = Tsv::parse(&files.read(STAT_COST).ok()?);
        let ops = ["op stat1", "op stat2", "op stat3"];
        if !["code", "2handed", "1or2handed"].into_iter().chain(MODES.iter().flat_map(|&(min, max, _, _)| [min, max])).all(|key| weapons.has(key))
            || !["*ID", "Stat", "ValShift", "op"].into_iter().chain(ops).all(|key| stats.has(key))
        {
            return None;
        }
        let ids = ["mindamage", "maxdamage", "secondary_mindamage", "secondary_maxdamage", "item_throw_mindamage", "item_throw_maxdamage"];
        let mut unsupported = HashSet::new();
        for row in &stats.rows {
            let name = stats.get(row, "Stat");
            if !ids.contains(&name) && !ops.iter().any(|key| ids.contains(&stats.get(row, key))) {
                continue;
            }
            let id: u16 = stats.get(row, "*ID").parse().ok()?;
            if !matches!(stats.get(row, "ValShift"), "" | "0")
                || (!ids.contains(&name) && !(ENHANCED.contains(&id) && matches!(stats.get(row, "op"), "1" | "13")))
            {
                unsupported.insert(id);
            }
        }
        let rows = weapons.rows.iter().filter_map(|row| {
            let code = weapons.get(row, "code");
            let mut base = [None; 3];
            for (slot, (min, max, _, _)) in base.iter_mut().zip(MODES) {
                let min = number(weapons.get(row, min))?;
                let max = number(weapons.get(row, max))?;
                if min > 0 && max >= min {
                    *slot = Some((min, max));
                } else if (min, max) != (0, 0) {
                    return None;
                }
            }
            if weapons.get(row, "2handed") == "1" && weapons.get(row, "1or2handed") != "1" {
                base[0] = None;
            }
            (!code.is_empty() && base.iter().any(Option::is_some)).then(|| {
                (code.to_ascii_lowercase(), Weapon { base })
            })
        });
        Some(Self { weapons: rows.collect(), unsupported })
    }

    pub(super) fn for_item(&self, entry: &ItemEntry, hover: &ItemHover) -> Option<(WeaponDamage, [bool; 2])> {
        let weapon = self.weapons.get(entry.code.as_str())?;
        let ethereal = hover.ethereal?;
        let lists = match &hover.stats {
            HoverField::Value(lists) if lists.complete && lists.sets.iter().all(|(_, list)| !list.iter().any(|s| self.relevant(s.id))) => Some(lists),
            HoverField::Absent if hover.identified == Some(false) => None,
            _ => return None,
        };
        let quality = hover.quality?;
        if matches!(quality, HoverQuality::Other(_)) {
            return None;
        }
        let children = match &hover.socket_properties {
            HoverField::Absent => &[][..],
            HoverField::Value(children) => children.as_slice(),
            HoverField::Unknown => return None,
        };
        let mut mods = Modifiers::default();
        if let Some(lists) = lists {
            for stat in lists.base.iter().chain(&lists.runeword) {
                mods.add(self, stat.id, stat.param, stat.value)?;
            }
        }
        for child in children {
            let mut own = Modifiers::default();
            for stat in &child.stats { own.add(self, stat.id, stat.param, stat.value)?; }
            // A jewel rolls the same flat damage for every way to strike; a table may not send all of it.
            if child.source == HoverSocketPropertySource::JewelBase && own.flat.iter().any(|flat| *flat != own.flat[0]) {
                return None;
            }
            for stat in &child.stats { mods.add(self, stat.id, stat.param, stat.value)?; }
        }
        let ranges = WeaponDamage {
            one_hand: damage(weapon.base[0], quality, ethereal, mods.percent, mods.flat[0]),
            two_hand: damage(weapon.base[1], quality, ethereal, mods.percent, mods.flat[1]),
            throw: damage(weapon.base[2], quality, ethereal, mods.percent, mods.flat[2]),
        };
        // Use the same validated totals as the physical range. Quality, ethereal scaling
        // and bonuses to other damage modes do not establish an enhanced one-hand value.
        let one_hand_enhanced = [0, 1].map(|i| ranges.one_hand.is_some() && (mods.percent[i] > 0 || mods.flat[0][i] > 0));
        Some((ranges, one_hand_enhanced))
    }

    fn relevant(&self, id: u16) -> bool {
        ENHANCED.contains(&id) || MODES.iter().any(|&(_, _, min, max)| id == min || id == max) || self.unsupported.contains(&id)
    }

    pub(super) fn flat_stat_ids(&self, code: &str, maximum: bool) -> Option<impl Iterator<Item = u16> + '_> {
        let weapon = self.weapons.get(code)?;
        Some(weapon.base.iter().zip(MODES).filter_map(move |(base, (_, _, min, max))| {
            base.map(|_| if maximum { max } else { min })
        }))
    }
}

#[derive(Default)]
struct Modifiers {
    percent: [i64; 2],
    flat: [[i64; 2]; 3],
}

impl Modifiers {
    fn add(&mut self, rules: &Tables, id: u16, param: u32, value: i64) -> Option<()> {
        if rules.unsupported.contains(&id) || (rules.relevant(id) && param != 0) {
            return None;
        }
        if let Some(bound) = ENHANCED.iter().position(|&stat| stat == id) {
            self.percent[bound] = self.percent[bound].checked_add(value)?;
        }
        for (flat, (_, _, min, max)) in self.flat.iter_mut().zip(MODES) {
            if let Some(bound) = [min, max].iter().position(|&stat| stat == id) {
                flat[bound] = flat[bound].checked_add(value)?;
            }
        }
        Some(())
    }

}

fn number(cell: &str) -> Option<i64> {
    if cell.is_empty() { Some(0) } else { cell.parse().ok() }
}

fn damage(base: Option<(i64, i64)>, quality: HoverQuality, ethereal: bool, percent: [i64; 2], flat: [i64; 2]) -> Option<(i64, i64)> {
    let (min, max) = base?;
    let bound = |mut base: i64, percent: i64, flat: i64, floor: i64| {
        if quality == HoverQuality::Inferior {
            base = (base.checked_mul(3)? / 4).max(floor);
        }
        if ethereal {
            base = base.checked_mul(3)? / 2;
        }
        base.checked_add(base.checked_mul(percent)? / 100)?.checked_add(flat)
    };
    let min = bound(min, percent[0], flat[0], 1)?;
    let max = bound(max, percent[1], flat[1], 2)?;
    // The server never rolls a maximum at or below the minimum.
    (min > 0).then_some((min, max.max(min + 1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::{HoverSocketProperties, HoverStat, HoverStatLists};
    use d2r_assets::item_catalog::{ItemCatalog, ItemCode, ItemTable};

    struct Files(&'static str);

    impl CatalogFiles for Files {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            const BASE: &str = "name\ttype\tcode\t2handed\t1or2handed\tmindam\tmaxdam\t2handmindam\t2handmaxdam\tminmisdam\tmaxmisdam\n";
            if rel == WEAPONS {
                return Ok(format!("{BASE}Sword\tswor\t7@A\t\t\t24\t29\t\t\t\t\nPole\tpole\tpol\t1\t\t\t\t10\t20\t\t\n").into_bytes());
            }
            if rel == ItemTable::Armor.path() || rel == ItemTable::Misc.path() { return Ok(BASE.into()); }
            if rel != STAT_COST { return Err(format!("{rel}: not found")); }
            let op = self.0;
            Ok(format!("Stat\t*ID\tValShift\top\top stat1\top stat2\top stat3\n\
                maxpct\t17\t\t{op}\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\n\
                minpct\t18\t\t{op}\tmindamage\tsecondary_mindamage\titem_throw_mindamage\n\
                mindamage\t21\t\t\t\t\t\nmaxdamage\t22\t\t\t\t\t\nsecondary_mindamage\t23\t\t\t\t\t\nsecondary_maxdamage\t24\t\t\t\t\t\n\
                item_throw_mindamage\t159\t\t\t\t\t\nitem_throw_maxdamage\t160\t\t\t\t\t\nperlevel\t218\t\t4\tmaxdamage\t\t\n").into_bytes())
        }
        fn contains(&self, _: &str) -> bool { false }
    }

    fn stats(list: &[(u16, i64)]) -> Vec<HoverStat> {
        list.iter().map(|&(id, value)| HoverStat { id, param: 0, value }).collect()
    }

    #[test]
    fn enhanced_damage_sums_every_source_as_the_server_does() {
        use HoverSocketPropertySource::{FixedTable, JewelBase};
        let shown = |op: &'static str, code: &str, own: &[(u16, i64)], fillers: &[(HoverSocketPropertySource, &[(u16, i64)])]| {
            let files = Files(op);
            let catalog = ItemCatalog::load(&files, "enUS");
            let children = fillers.iter().enumerate().map(|(i, &(source, list))| HoverSocketProperties { id: i as u32, source, stats: stats(list) }).collect::<Vec<_>>();
            let hover = ItemHover {
                ethereal: Some(false), identified: Some(true), quality: Some(HoverQuality::Magic),
                stats: HoverField::Value(HoverStatLists { base: stats(own), complete: true, ..Default::default() }),
                socket_properties: if children.is_empty() { HoverField::Absent } else { HoverField::Value(children) },
                ..Default::default()
            };
            Tables::load(&files).unwrap().for_item(catalog.resolve(&ItemCode::new(code).unwrap()).unwrap(), &hover).map(|(d, _)| (d.one_hand, d.two_hand))
        };
        let rune: (_, &[_]) = (FixedTable, &[(17, 15), (18, 15)]);
        for op in ["1", "13"] {
            assert_eq!(shown(op, "7@A", &[], &[rune]), Some((Some((27, 33)), None)));
            assert_eq!(shown(op, "7@A", &[(17, 80), (18, 80), (22, 4)], &[rune, rune]), Some((Some((50, 64)), None)));
            assert_eq!(shown(op, "pol", &[], &[rune]), Some((None, Some((11, 23)))));
        }
        let jewel = [(21, 3), (22, 5), (23, 3), (24, 5), (159, 3), (160, 5)];
        assert_eq!(shown("1", "pol", &[], &[(JewelBase, &jewel)]), Some((None, Some((13, 25)))));
        assert_eq!(shown("1", "pol", &[], &[(JewelBase, &jewel[..2])]), None, "the two-hand part was not sent");
        assert_eq!(shown("1", "7@A", &[(21, 40)], &[]), Some((Some((64, 65)), None)), "the maximum stays above the minimum");
        assert_eq!(shown("1", "7@A", &[(218, 8)], &[]), None, "depends on the wearer's level");
        assert_eq!(shown("4", "7@A", &[], &[rune]), None, "another formula");
    }
}
