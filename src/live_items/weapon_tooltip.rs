//! Item-card physical damage. The installed base, confirmed flags and item-local lists supply the inputs.
//! Account for inferior and ethereal quality, stat ops 1 and 13, the per-level ops 4 and 5 for a known level
//! and property functions 5 and 6.
//! D2R rendering parity needs separate verification.

use crate::presentation::{HoverField, HoverQuality, HoverSocketPropertySource, ItemHover, WeaponDamage};
use d2r_assets::item_catalog::{CatalogFiles, WEAPONS};
use d2r_game::skills::Tsv;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

const MODES: [(&str, &str, u16, u16); 3] = [
    ("mindam", "maxdam", 21, 22),
    ("2handmindam", "2handmaxdam", 23, 24),
    ("minmisdam", "maxmisdam", 159, 160),
];
const MAXIMUMS: [&str; 3] = ["maxdamage", "secondary_maxdamage", "item_throw_maxdamage"];
const ENHANCED: [u16; 2] = [18, 17];
const STAT_COST: &str = "data/global/excel/itemstatcost.txt";

#[derive(Clone, Copy)]
struct Weapon {
    base: [Option<(i64, i64)>; 3],
}

/// A maximum damage bonus per wearer level: ops 4 (flat) and 5 (percent of the base).
#[derive(Clone, Copy)]
struct PerLevel {
    percent: bool,
    shift: u32,
    modes: [bool; 3],
}

pub(super) struct Tables {
    weapons: HashMap<String, Weapon>,
    per_level: HashMap<u16, PerLevel>,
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
        let (mut unsupported, mut per_level) = (HashSet::new(), HashMap::new());
        for row in &stats.rows {
            let name = stats.get(row, "Stat");
            if !ids.contains(&name) && !ops.iter().any(|key| ids.contains(&stats.get(row, key))) {
                continue;
            }
            let id: u16 = stats.get(row, "*ID").parse().ok()?;
            let targets: Vec<_> = ops.iter().map(|key| stats.get(row, key)).filter(|target| !target.is_empty()).collect();
            if matches!(stats.get(row, "op"), "4" | "5") && stats.get(row, "op base") == "level" && matches!(stats.get(row, "ValShift"), "" | "0")
                && targets.iter().all(|target| MAXIMUMS.contains(target))
                && let Some(shift @ 0..=31) = number(stats.get(row, "op param"))
            {
                let modes = MAXIMUMS.map(|name| targets.contains(&name));
                per_level.insert(id, PerLevel { percent: stats.get(row, "op") == "5", shift: shift as u32, modes });
                continue;
            }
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
        Some(Self { weapons: rows.collect(), per_level, unsupported })
    }

    /// `None` without a `level` for an item with a bonus per level.
    pub(super) fn for_item(&self, code: &str, hover: &ItemHover, level: Option<u32>) -> Option<(WeaponDamage, [bool; 2])> {
        let weapon = self.weapons.get(code)?;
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
        let mut by_level = [LevelBonus::default(); 3];
        for (id, value) in mods.per_level {
            let rule = self.per_level.get(&id)?;
            let part = value.checked_mul(i64::from(level?))? >> rule.shift;
            for bonus in by_level.iter_mut().zip(rule.modes).filter_map(|(bonus, applies)| applies.then_some(bonus)) {
                *(if rule.percent { &mut bonus.percent } else { &mut bonus.flat }) += part;
            }
        }
        let mode = |i: usize| damage(weapon.base[i], quality, ethereal, mods.percent, mods.flat[i], by_level[i]);
        let ranges = WeaponDamage { one_hand: mode(0), two_hand: mode(1), throw: mode(2) };
        // Use the same validated totals as the physical range. Quality, ethereal scaling
        // and bonuses to other damage modes do not establish an enhanced one-hand value.
        let level_bonus = by_level[0].percent > 0 || by_level[0].flat > 0;
        let one_hand_enhanced = [0, 1].map(|i| ranges.one_hand.is_some() && (mods.percent[i] > 0 || mods.flat[0][i] > 0 || (i == 1 && level_bonus)));
        Some((ranges, one_hand_enhanced))
    }

    fn relevant(&self, id: u16) -> bool {
        ENHANCED.contains(&id) || MODES.iter().any(|&(_, _, min, max)| id == min || id == max) || self.unsupported.contains(&id) || self.per_level.contains_key(&id)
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
    per_level: BTreeMap<u16, i64>,
}

#[derive(Clone, Copy, Default)]
struct LevelBonus {
    percent: i64,
    flat: i64,
}

impl Modifiers {
    fn add(&mut self, rules: &Tables, id: u16, param: u32, value: i64) -> Option<()> {
        if rules.unsupported.contains(&id) || (rules.relevant(id) && param != 0) {
            return None;
        }
        if rules.per_level.contains_key(&id) {
            let total = self.per_level.entry(id).or_default();
            *total = total.checked_add(value)?;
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

fn damage(base: Option<(i64, i64)>, quality: HoverQuality, ethereal: bool, percent: [i64; 2], flat: [i64; 2], level: LevelBonus) -> Option<(i64, i64)> {
    let (min, max) = base?;
    let bound = |mut base: i64, percent: i64, flat: i64, floor: i64, level: LevelBonus| {
        if quality == HoverQuality::Inferior {
            base = (base.checked_mul(3)? / 4).max(floor);
        }
        if ethereal {
            base = base.checked_mul(3)? / 2;
        }
        let by_level = (base.checked_mul(level.percent)? / 100).checked_add(level.flat)?;
        base.checked_add(base.checked_mul(percent)? / 100)?.checked_add(flat)?.checked_add(by_level)
    };
    let min = bound(min, percent[0], flat[0], 1, LevelBonus::default())?;
    let max = bound(max, percent[1], flat[1], 2, level)?;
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
            Ok(format!("Stat\t*ID\tValShift\top\top stat1\top stat2\top stat3\top base\top param\n\
                maxpct\t17\t\t{op}\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\n\
                minpct\t18\t\t{op}\tmindamage\tsecondary_mindamage\titem_throw_mindamage\n\
                mindamage\t21\t\t\t\t\t\nmaxdamage\t22\t\t\t\t\t\nsecondary_mindamage\t23\t\t\t\t\t\nsecondary_maxdamage\t24\t\t\t\t\t\n\
                item_throw_mindamage\t159\t\t\t\t\t\nitem_throw_maxdamage\t160\t\t\t\t\t\nperlevel\t218\t\t4\tmaxdamage\tsecondary_maxdamage\t\tlevel\t5\n\
                pctperlevel\t219\t\t5\tmaxdamage\tsecondary_maxdamage\t\tlevel\t3\n").into_bytes())
        }
        fn contains(&self, _: &str) -> bool { false }
    }

    fn stats(list: &[(u16, i64)]) -> Vec<HoverStat> {
        list.iter().map(|&(id, value)| HoverStat { id, param: 0, value }).collect()
    }

    #[test]
    fn enhanced_damage_sums_every_source_as_the_server_does() {
        use HoverSocketPropertySource::{FixedTable, JewelBase};
        let shown_at = |level: Option<u32>, op: &'static str, code: &str, own: &[(u16, i64)], fillers: &[(HoverSocketPropertySource, &[(u16, i64)])]| {
            let files = Files(op);
            let catalog = ItemCatalog::load(&files, "enUS");
            let children = fillers.iter().enumerate().map(|(i, &(source, list))| HoverSocketProperties { id: i as u32, source, stats: stats(list) }).collect::<Vec<_>>();
            let hover = ItemHover {
                ethereal: Some(false), identified: Some(true), quality: Some(HoverQuality::Magic),
                stats: HoverField::Value(HoverStatLists { base: stats(own), complete: true, ..Default::default() }),
                socket_properties: if children.is_empty() { HoverField::Absent } else { HoverField::Value(children) },
                ..Default::default()
            };
            let entry = catalog.resolve(&ItemCode::new(code).unwrap()).unwrap();
            Tables::load(&files).unwrap().for_item(entry.code.as_str(), &hover, level).map(|(d, _)| (d.one_hand, d.two_hand))
        };
        let shown = |op, code: &str, own: &[_], fillers: &[_]| shown_at(None, op, code, own, fillers);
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
        assert_eq!(shown_at(Some(99), "1", "7@A", &[(218, 8)], &[]), Some((Some((24, 53)), None)), "8 * 99 / 32");
        assert_eq!(shown_at(Some(99), "1", "7@A", &[(218, 4), (17, 80), (21, 40)], &[(JewelBase, &[(218, 4)])]), Some((Some((64, 76)), None)), "the sum is scaled");
        assert_eq!(shown_at(Some(99), "1", "pol", &[(219, 8), (17, 50)], &[]), Some((None, Some((10, 49)))), "99% of the base");
        assert_eq!(shown("4", "7@A", &[], &[rune]), None, "another formula");
    }
}
