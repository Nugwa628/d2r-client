//! Item-card physical and explosion damage. The installed base, confirmed flags and item-local lists supply the inputs.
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
    explosions: HashMap<String, (i64, i64)>,
    unsupported: HashSet<u16>,
}

pub(super) fn active() -> Option<&'static Tables> {
    static TABLES: OnceLock<Option<Tables>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES.get_or_init(|| crate::classic_tables::TableView::current().load_tooltip_tables(files, Tables::load)).as_ref()
}

impl ItemHover {
    /// Static ranges are already resolved. Only a card with a positive context level
    /// can resolve a deferred maximum. Never cache that level on the item.
    pub fn weapon_damage_at(&self, level: Option<u32>) -> (WeaponDamage, [bool; 2]) {
        if self.weapon_damage == WeaponDamage::default()
            && let Some(level) = level.filter(|&n| n > 0)
            && let Some(code) = self.base_code.as_deref()
            && let HoverField::Value(lists) = &self.stats
            && lists.complete
            && let Some(result) = active().and_then(|tables| tables.project(code, self, Some(level)))
        {
            return result;
        }
        (self.weapon_damage, self.one_hand_enhanced)
    }
}

impl Tables {
    pub(super) fn load(files: &dyn CatalogFiles) -> Option<Self> {
        let bytes = files.read(WEAPONS).ok()?;
        let weapons = Tsv::parse(&bytes);
        let stats = Tsv::parse(&files.read(STAT_COST).ok()?);
        let ops = ["op stat1", "op stat2", "op stat3"];
        if !["code", "2handed", "1or2handed"].into_iter().chain(MODES.iter().flat_map(|&(min, max, _, _)| [min, max])).all(|key| weapons.has(key))
            || !["*ID", "Stat", "ValShift", "op"].into_iter().chain(ops).all(|key| stats.has(key))
        {
            return None;
        }
        let ids = ["mindamage", "maxdamage", "secondary_mindamage", "secondary_maxdamage", "item_throw_mindamage", "item_throw_maxdamage"];
        let (mut unsupported, mut per_level, mut seen_ids) = (HashSet::new(), HashMap::new(), HashSet::new());
        for row in &stats.rows {
            let name = stats.get(row, "Stat");
            if !ids.contains(&name) && !ops.iter().any(|key| ids.contains(&stats.get(row, key))) {
                continue;
            }
            let id: u16 = stats.get(row, "*ID").parse().ok()?;
            if !seen_ids.insert(id) {
                per_level.remove(&id);
                unsupported.insert(id);
                continue;
            }
            let targets: Vec<_> = ops.iter().map(|key| stats.get(row, key)).filter(|target| !target.is_empty()).collect();
            if matches!(stats.get(row, "op"), "4" | "5") && stats.get(row, "op base") == "level" && matches!(stats.get(row, "ValShift"), "" | "0")
                && !targets.is_empty() && targets.iter().all(|target| MAXIMUMS.contains(target))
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
        Some(Self { weapons: rows.collect(), per_level, explosions: explosion_ranges(files, &weapons, &bytes), unsupported })
    }

    /// `None` without a `level` for an item with a bonus per level.
    pub(super) fn for_item(&self, code: &str, hover: &ItemHover, level: Option<u32>) -> Option<(WeaponDamage, [bool; 2])> {
        self.project(code, hover, level)
    }

    pub(super) fn for_entry(&self, entry: &d2r_assets::item_catalog::ItemEntry, hover: &ItemHover, level: Option<u32>) -> Option<(WeaponDamage, [bool; 2])> {
        if entry.type_code == "tpot" && !self.weapons.contains_key(entry.code.as_str()) {
            let bounds = *self.explosions.get(entry.code.as_str())?;
            return Some((WeaponDamage { throw: Some(bounds), ..Default::default() }, [false; 2]));
        }
        self.project(entry.code.as_str(), hover, level)
    }

    fn project(&self, code: &str, hover: &ItemHover, level: Option<u32>) -> Option<(WeaponDamage, [bool; 2])> {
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
        if mods.per_level.is_empty() {
            // A second pass must never supply unrelated missing ranges.
            if level.is_some() { return None; }
        } else {
            let level = i64::from(level?);
            for (id, value) in mods.per_level {
                let rule = self.per_level.get(&id)?;
                let part = value.checked_mul(level)? >> rule.shift;
                for bonus in by_level.iter_mut().zip(rule.modes).filter_map(|(bonus, applies)| applies.then_some(bonus)) {
                    let slot = if rule.percent { &mut bonus.percent } else { &mut bonus.flat };
                    *slot = slot.checked_add(part)?;
                }
            }
        }
        let range = |mode: usize| damage(weapon.base[mode], quality, ethereal, mods.percent, mods.flat[mode], by_level[mode]);
        let ranges = WeaponDamage { one_hand: range(0), two_hand: range(1), throw: range(2) };
        // Use the same validated totals as the physical range. Quality, ethereal scaling
        // and bonuses to other damage modes do not establish an enhanced one-hand value.
        let mut raised = [0, 1].map(|i| ranges.one_hand.is_some() && (mods.percent[i] > 0 || mods.flat[0][i] > 0));
        if by_level[0].percent != 0 && let (Some(_), Some((_, base))) = (ranges.one_hand, weapon.base[0]) {
            raised[1] |= adjusted(base, quality, ethereal, 2)?.checked_mul(by_level[0].percent)? / 100 > 0;
        }
        raised[1] |= ranges.one_hand.is_some() && by_level[0].flat > 0;
        Some((ranges, raised))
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

// Static explosion bounds only. Poison clouds use separate missiles and a duration.
fn unique_width(bytes: &[u8]) -> Option<usize> {
    let mut keys = HashSet::new();
    let mut width = 0;
    for raw in bytes.split(|&b| b == b'\n').next()?.split(|&b| b == b'\t') {
        // Match Tsv's Latin-1 decoding and Unicode trim before checking for
        // aliases that an ASCII case-insensitive field lookup could bind.
        let decoded: String = raw.iter().copied().map(char::from).collect();
        let key = decoded.trim();
        if !key.is_empty() && !keys.insert(key.to_ascii_lowercase()) { return None; }
        width += 1;
    }
    Some(width)
}

fn explosion_ranges(files: &dyn CatalogFiles, weapons: &Tsv, source: &[u8]) -> HashMap<String, (i64, i64)> {
    let mut ranges = HashMap::new();
    let Some(columns) = unique_width(source) else { return ranges };
    let mut potions = weapons.rows.iter().filter(|row| {
        row.len() == columns && weapons.get(row, "type") == "tpot"
            && weapons.get(row, "mindam") == "0" && weapons.get(row, "maxdam") == "1"
            && ["2handmindam", "2handmaxdam", "minmisdam", "maxmisdam"]
                .into_iter().all(|key| weapons.get(row, key).is_empty())
    }).peekable();
    if potions.peek().is_none() { return ranges; }
    let Ok(bytes) = files.read("data/global/excel/missiles.txt") else { return ranges };
    let Some(width) = unique_width(&bytes) else { return ranges };
    let missiles = Tsv::parse(&bytes);
    for row in potions {
        let code = weapons.get(row, "code");
        if code.is_empty() || weapons.rows.iter().filter(|r| weapons.get(r, "code").eq_ignore_ascii_case(code)).count() != 1 {
            continue;
        }
        let Ok(id) = weapons.get(row, "missiletype").parse::<u16>() else { continue };
        if let Some(bounds) = explosion_bounds(&missiles, id, width) {
            ranges.insert(code.to_ascii_lowercase(), bounds);
        }
    }
    ranges
}

fn explosion_bounds(table: &Tsv, id: u16, width: usize) -> Option<(i64, i64)> {
    // Require both the flight ID and the compiled row index to identify the same record.
    let mut matches = table.rows.iter().enumerate().filter(|(_, row)| table.get(row, "*ID").parse::<u16>() == Ok(id));
    let (index, row) = matches.next()?;
    if row.len() != width || index != usize::from(id) || matches.next().is_some() { return None; }
    let cell = |key: &str| table.get(row, key);
    if (cell("pSrvHitFunc"), cell("HitShift"), cell("EType")) != ("3", "8", "fire") {
        return None;
    }
    let absent = |key: &str| table.has(key) && cell(key).is_empty();
    if !["pSrvDmgFunc", "Skill", "SrcDamage", "SrcMissDmg", "ApplyMastery", "ELen", "DmgCalc1", "DmgSymPerCalc", "EDmgSymPerCalc"]
        .into_iter().all(absent)
    {
        return None;
    }
    for prefix in ["MinLevDam", "MaxLevDam", "MinELev", "MaxELev"] {
        if !(1..=5).all(|n| absent(&format!("{prefix}{n}"))) { return None; }
    }
    // With HitShift 8 each cell already counts whole points. Require each
    // component and the combined bound to fit signed fixed-point damage.
    let pair = |lo, hi| {
        let min = cell(lo).parse::<u32>().ok()?;
        let max = cell(hi).parse::<u32>().ok()?;
        (min > 0 && min <= max).then_some((min, max))
    };
    let physical = pair("MinDamage", "MaxDamage")?;
    let fire = pair("EMin", "EMax")?;
    let max = physical.1.checked_add(fire.1)?;
    (max <= (i32::MAX as u32 >> 8)).then(|| (i64::from(physical.0 + fire.0), i64::from(max)))
}

fn number(cell: &str) -> Option<i64> {
    if cell.is_empty() { Some(0) } else { cell.parse().ok() }
}

fn adjusted(mut base: i64, quality: HoverQuality, ethereal: bool, floor: i64) -> Option<i64> {
    if quality == HoverQuality::Inferior {
        base = (base.checked_mul(3)? / 4).max(floor);
    }
    if ethereal {
        base = base.checked_mul(3)? / 2;
    }
    Some(base)
}

fn damage(
    base: Option<(i64, i64)>, quality: HoverQuality, ethereal: bool, percent: [i64; 2], flat: [i64; 2], level: LevelBonus,
) -> Option<(i64, i64)> {
    let (min, max) = base?;
    let bound = |base: i64, percent: i64, flat: i64| {
        base.checked_add(base.checked_mul(percent)? / 100)?.checked_add(flat)
    };
    let min = bound(adjusted(min, quality, ethereal, 1)?, percent[0], flat[0])?;
    let base = adjusted(max, quality, ethereal, 2)?;
    let flat_max = flat[1].checked_add(level.flat)?;
    // Op 5 uses the same item base as enhanced damage, with its own truncation.
    let max = bound(base, percent[1], flat_max)?.checked_add(base.checked_mul(level.percent)? / 100)?;
    (min > 0).then_some((min, max.max(min.checked_add(1)?)))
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

    #[test]
    fn weapon_card_level_requires_unambiguous_stock_operations() {
        struct Rates(String);
        impl CatalogFiles for Rates {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                if rel != STAT_COST { return Files("1").read(rel); }
                let base = String::from_utf8(Files("1").read(rel)?).unwrap();
                Ok(format!("{}{}", base.split("perlevel\t").next().unwrap()
                    .replacen("op stat3\top base\top param\n", "op stat3\top param\top base\n", 1), self.0).into_bytes())
            }
            fn contains(&self, _: &str) -> bool { false }
        }
        let row = "item_maxdamage_perlevel\t218\t\t4\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\t3\tlevel\n";
        let project = |raw: String, list: &[(u16, i64)], level| {
            let hover = ItemHover {
                ethereal: Some(false), identified: Some(true), quality: Some(HoverQuality::Magic),
                socket_properties: HoverField::Absent,
                stats: HoverField::Value(HoverStatLists { base: stats(list), complete: true, ..Default::default() }),
                ..Default::default()
            };
            Tables::load(&Rates(raw)).unwrap().project(ItemCode::new("7@A").unwrap().as_str(), &hover, level).and_then(|(d, _)| d.one_hand)
        };
        assert_eq!(project(row.into(), &[(218, 8)], Some(10)), Some((24, 39)));
        assert_eq!(project(row.replace("\t3\t", "\t2\t"), &[(218, 8)], Some(10)), Some((24, 49)));
        // Modded tables may vary op param within 0..=31; reject out-of-range shifts and mismatched ops.
        for bad in [String::new(), row.repeat(2), row.replace("\tlevel", "\tenergy"),
            row.replace("\t3\t", "\t32\t"), row.replace("item_throw_maxdamage", "item_throw_mindamage")] {
            assert_eq!(project(bad.clone(), &[(218, 8)], Some(10)), None);
            assert_eq!(project(bad, &[], None), Some((24, 29)));
        }
    }

    const FLIGHT: &str = "*ID\tpSrvHitFunc\tHitShift\tEType\tMinDamage\tMaxDamage\tEMin\tEMax\tELen\tSkill\tSrcDamage\tSrcMissDmg\tApplyMastery\tDmgCalc1\tDmgSymPerCalc\tEDmgSymPerCalc\tMinLevDam1\tMinLevDam2\tMinLevDam3\tMinLevDam4\tMinLevDam5\tMaxLevDam1\tMaxLevDam2\tMaxLevDam3\tMaxLevDam4\tMaxLevDam5\tMinELev1\tMinELev2\tMinELev3\tMinELev4\tMinELev5\tMaxELev1\tMaxELev2\tMaxELev3\tMaxELev4\tMaxELev5\tpSrvDmgFunc\n";

    struct ThrowFiles(Option<String>);

    impl CatalogFiles for ThrowFiles {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            match rel {
                WEAPONS => Ok(b"name\ttype\tcode\t2handed\t1or2handed\tmindam\tmaxdam\t2handmindam\t2handmaxdam\tminmisdam\tmaxmisdam\tmissiletype\n\
                    Flask\ttpot\tflk\t\t\t0\t1\t\t\t\t\t1\n\
                    Knife\tknif\tknf\t\t\t2\t4\t\t\t6\t9\t1\n".to_vec()),
                "data/global/excel/missiles.txt" => self.0.as_ref().map(|s| s.as_bytes().to_vec()).ok_or_else(|| rel.into()),
                _ => Files("1").read(rel),
            }
        }
        fn contains(&self, _: &str) -> bool { false }
    }


    #[test]
    fn potion_card_preserves_physical_modes_and_rejects_modified_flights() {
        struct TablesWithOverrides {
            weapons: String,
            flight: String,
        }
        impl CatalogFiles for TablesWithOverrides {
            fn read(&self, path: &str) -> Result<Vec<u8>, String> {
                match path {
                    WEAPONS => Ok(self.weapons.as_bytes().to_vec()),
                    "data/global/excel/missiles.txt" => Ok(self.flight.as_bytes().to_vec()),
                    _ => Files("1").read(path),
                }
            }
            fn contains(&self, _: &str) -> bool { false }
        }
        let weapons = String::from_utf8(ThrowFiles(None).read(WEAPONS).unwrap()).unwrap();
        let base = format!("{FLIGHT}0\n1\t3\t8\tfire\t4\t9\t6\t8{}\n", "\t".repeat(29));
        let check = |weapons: &str, flight: &str| card(&TablesWithOverrides {
            weapons: weapons.to_owned(), flight: flight.to_owned(),
        }, "flk");
        let extra = |text: &str, key: &str, data: &str| {
            let mut rows = text.lines();
            let header = rows.next().unwrap();
            let mut result = format!("{header}\t{key}\n");
            for row in rows { result.push_str(&format!("{row}\t{data}\n")); }
            result
        };
        let physical = weapons.replace("\t0\t1\t\t\t\t\t1", "\t2\t4\t\t\t6\t9\t1");
        assert_ne!(physical, weapons);
        for bytes in ["", base.as_str()] {
            let before = check(&physical, bytes);
            assert_eq!(before.one_hand, Some((2, 4)));
            assert_eq!(before.throw, Some((6, 9)));
        }
        assert_eq!(check(&weapons, &base).throw, Some((10, 17)));
        for key in [" EMax ", "*ID"] {
            assert_eq!(check(&weapons, &extra(&base, key, if key=="*ID" {"1"} else {"99"})).throw, None);
        }
        assert_eq!(check(&extra(&weapons, "missiletype", "1"), &base).throw, None);
        assert_eq!(check(&weapons, &format!("{}13\n",base.trim_end_matches('\n'))).throw, None);
        assert_eq!(check(&weapons, &format!("{}\t13\n",base.trim_end_matches('\n'))).throw, None);
    }

    fn card(files: &dyn CatalogFiles, code: &str) -> WeaponDamage {
        let catalog = ItemCatalog::load(files, "enUS");
        let entry = catalog.resolve(&ItemCode::new(code).unwrap()).unwrap();
        let mut hover = ItemHover {
            quality: Some(HoverQuality::Normal), ethereal: Some(false), identified: Some(true),
            stats: HoverField::Value(HoverStatLists { complete: true, ..Default::default() }),
            socket_properties: HoverField::Absent, ..Default::default()
        };
        let result = Tables::load(files).unwrap().for_entry(entry, &hover, None).unwrap_or_default();
        hover.weapon_damage = result.0;
        for level in [None, Some(0), Some(1), Some(99)] {
            assert_eq!(hover.weapon_damage_at(level), result);
        }
        result.0
    }

    #[test]
    fn potion_card_isolates_static_fire_from_weapon_damage() {
        let row = "1\t3\t8\tfire\t4\t9\t6\t8";
        let table = |r: &str| Some(format!("{FLIGHT}0\n{r}{}\n", "\t".repeat(29)));
        let good = ThrowFiles(table(row));
        assert_eq!(card(&good, "flk"), WeaponDamage { throw: Some((10, 17)), ..Default::default() });
        assert_eq!(card(&good, "knf").throw, Some((6, 9)));
        let equal = ThrowFiles(table("1\t3\t8\tfire\t4\t4\t6\t6"));
        let bounds = card(&equal, "flk").throw;
        assert_eq!(bounds, Some((10, 10)));
        let facts = d2r_ui::item_tooltip::ItemFacts { throw_damage: bounds, ..Default::default() };
        let lines = facts.lines(&|key| (key == "strItemStatThrowDamageRange").then(|| "[%d / %d]".into()));
        assert_eq!(lines.iter().map(|line| line.text.as_ref()).collect::<Vec<_>>(), ["[10 / 10]"]);
        assert!(facts.lines(&|_| None).is_empty());
    }

    #[test]
    fn potion_card_rejects_ambiguous_missiles_locally() {
        let row = "1\t3\t8\tfire\t4\t9\t6\t8";
        let table = |r: &str| Some(format!("{FLIGHT}0\n{r}{}\n", "\t".repeat(29)));
        for data in [
            None, Some("*ID\n0\n1\n".into()), table("2\t3\t8\tfire\t4\t9\t6\t8"),
            Some(format!("{FLIGHT}0\n{row}\n")), table(&format!("{row}{}\n{row}", "\t".repeat(29))), table("1\t3\t8\tfire\t4\t9\t\t8"),
            table("1\t3\t8\tfire\t9\t4\t6\t8"), table("1\t3\t8\tfire\t4\t9\t6\tbad"),
            table("1\t3\t8\tfire\t4\t9\t6\t2147483647"), table("1\t3\t0\tfire\t4\t9\t6\t8"),
            Some(format!("{FLIGHT}0\n1\t2\t8\tpois\t\t\t6\t6\t50{}\n", "\t".repeat(28))),
        ] {
            let files = ThrowFiles(data);
            assert_eq!(card(&files, "flk"), WeaponDamage::default());
            assert_eq!(card(&files, "knf").throw, Some((6, 9)));
        }
    }

    struct PotionFiles {
        weapons: Vec<u8>,
        missiles: Vec<u8>,
    }

    impl CatalogFiles for PotionFiles {
        fn read(&self, path: &str) -> Result<Vec<u8>, String> {
            match path {
                WEAPONS => Ok(self.weapons.clone()),
                "data/global/excel/missiles.txt" => Ok(self.missiles.clone()),
                STAT_COST => {
                    let base = String::from_utf8(Files("1").read(path)?).unwrap();
                    let header = base.split("perlevel\t").next().unwrap()
                        .replacen("op stat3\top base\top param\n", "op stat3\top param\top base\n", 1);
                    Ok(format!("{header}item_maxdamage_perlevel\t218\t\t4\tmaxdamage\tsecondary_maxdamage\titem_throw_maxdamage\t3\tlevel\n").into_bytes())
                }
                _ => Files("1").read(path),
            }
        }
        fn contains(&self, _: &str) -> bool { false }
    }

    fn potion_files() -> PotionFiles {
        let mut weapons = ThrowFiles(None).read(WEAPONS).unwrap();
        weapons.extend_from_slice(b"Other\ttpot\toth\t\t\t0\t1\t\t\t\t\t2\n");
        let pad = "\t".repeat(29);
        let missiles = format!("{FLIGHT}0\t3\t8\tfire\t1\t2\t3\t4{pad}\n\
            1\t3\t8\tfire\t4\t9\t6\t8{pad}\n2\t3\t8\tfire\t2\t7\t3\t8{pad}\n").into_bytes();
        PotionFiles { weapons, missiles }
    }

    fn check_potions(files: &PotionFiles, flask: Option<(i64, i64)>, other: Option<(i64, i64)>) {
        let tables = Tables::load(files).unwrap();
        assert_eq!(tables.explosions.get("flk").copied(), flask);
        assert_eq!(tables.explosions.get("oth").copied(), other);
        let knife = card(files, "knf");
        assert_eq!((knife.one_hand, knife.throw), (Some((2, 4)), Some((6, 9))));
    }

    fn insert_column(source: &[u8], key: &[u8], value: &[u8], first: bool) -> Vec<u8> {
        let mut result = Vec::new();
        for (i, row) in source.split(|&b| b == b'\n').filter(|r| !r.is_empty()).enumerate() {
            let cell = if i == 0 { key } else { value };
            let (left, right) = if first { (cell, row) } else { (row, cell) };
            result.extend_from_slice(left);
            result.push(b'\t');
            result.extend_from_slice(right);
            result.push(b'\n');
        }
        result
    }

    #[test]
    fn potion_card_rejects_missile_header_aliases() {
        for (key, value, first) in [
            (&b"psrvdmgfunc"[..], &b"13"[..], true),
            (b"emax", b"99", true),
            (b" EMaX\xa0", b"99", false),
            (b"\x85EMax", b"99", false),
        ] {
            let mut files = potion_files();
            files.missiles = insert_column(&files.missiles, key, value, first);
            check_potions(&files, None, None);
        }
    }

    #[test]
    fn potion_card_rejects_latin1_shadowed_maximum() {
        let mut files = potion_files();
        files.missiles = insert_column(&files.missiles, b"\xa0EMax", b"99", false);
        let parsed = Tsv::parse(&files.missiles);
        assert_eq!(parsed.get(&parsed.rows[1], "EMax"), "99");
        check_potions(&files, None, None);
    }

    #[test]
    fn potion_card_rejects_weapon_header_aliases() {
        for (key, first) in [(&b"MissileType"[..], true), (b"missiletype\xa0", false)] {
            let mut files = potion_files();
            files.weapons = insert_column(&files.weapons, key, b"2", first);
            check_potions(&files, None, None);
        }
    }

    #[test]
    fn potion_card_checks_individual_flight_fields() {
        let good = Some((5, 15));
        check_potions(&potion_files(), Some((10, 17)), good);
        let mut cases = vec![("pSrvHitFunc", "2"), ("EType", "pois"), ("HitShift", "7"),
            ("MinDamage", "0"), ("EMin", "0"), ("EMax", "5")];
        // Exercise every required blank independently without changing row width.
        cases.extend(FLIGHT.trim_end().split('\t').skip(8).map(|key| (key, "1")));
        for (key, value) in cases {
            let mut files = potion_files();
            let text = std::str::from_utf8(&files.missiles).unwrap();
            let mut rows: Vec<_> = text.lines().map(|line| line.split('\t').collect::<Vec<_>>()).collect();
            let index = rows[0].iter().position(|&name| name == key).unwrap();
            rows[2][index] = value;
            assert!(rows.iter().all(|row| row.len() == rows[0].len()));
            files.missiles = rows.iter().map(|row| row.join("\t")).collect::<Vec<_>>().join("\n").into_bytes();
            check_potions(&files, None, good);
        }
    }

    #[test]
    fn potion_card_checks_identity_width_and_fixed_point_limits() {
        let good = Some((5, 15));
        let mut files = potion_files();
        let text = std::str::from_utf8(&files.missiles).unwrap();
        let mut rows: Vec<_> = text.lines().collect();
        rows.swap(1, 2);
        files.missiles = rows.join("\n").into_bytes();
        check_potions(&files, None, good);

        let mut files = potion_files();
        let text = std::str::from_utf8(&files.missiles).unwrap();
        files.missiles = text.lines().map(|line| line.rsplit_once('\t').unwrap().0).collect::<Vec<_>>().join("\n").into_bytes();
        check_potions(&files, None, None);

        for tail in ["", "\t1\t2"] {
            let mut files = potion_files();
            let padded = insert_column(&files.weapons, b"unused", b"1", false);
            let text = std::str::from_utf8(&padded).unwrap();
            files.weapons = text.replace("\t1\nKnife", &format!("{tail}\nKnife")).into_bytes();
            check_potions(&files, None, good);
        }
        let mut files = potion_files();
        files.weapons.extend_from_slice(b"Duplicate\ttpot\tFLK\t\t\t0\t1\t\t\t\t\t2\n");
        check_potions(&files, None, good);

        for (bounds, shown) in [
            ("4\t9\t6\t8388598", Some((10, 8_388_607))),
            ("4\t9\t6\t8388599", None),
            ("1\t1\t6\t4294967295", None),
        ] {
            let mut files = potion_files();
            let text = std::str::from_utf8(&files.missiles).unwrap();
            files.missiles = text.replace("4\t9\t6\t8", bounds).into_bytes();
            check_potions(&files, shown, good);
        }
    }

    #[test]
    fn potion_card_physical_level_projection_survives_ambiguous_missiles() {
        let mut files = potion_files();
        files.weapons = std::str::from_utf8(&files.weapons).unwrap()
            .replacen("\t0\t1\t\t\t\t\t1", "\t2\t4\t\t\t6\t9\t1", 1).into_bytes();
        files.missiles = insert_column(&files.missiles, b"emax", b"99", true);
        let tables = Tables::load(&files).unwrap();
        let catalog = ItemCatalog::load(&files, "enUS");
        let entry = catalog.resolve(&ItemCode::new("flk").unwrap()).unwrap();
        let hover = ItemHover {
            base_code: Some("flk".into()), quality: Some(HoverQuality::Normal),
            ethereal: Some(false), identified: Some(true), socket_properties: HoverField::Absent,
            stats: HoverField::Value(HoverStatLists { base: stats(&[(218, 8)]), complete: true, ..Default::default() }),
            ..Default::default()
        };
        assert!(tables.for_entry(entry, &hover, None).is_none());
        let (damage, enhanced) = tables.project(hover.base_code.as_deref().unwrap(), &hover, Some(10)).unwrap();
        assert_eq!((damage.one_hand, damage.throw, enhanced), (Some((2, 14)), Some((6, 19)), [false, true]));
    }

    #[test]
    #[ignore = "requires installed game tables via D2R_GAME_FILES"]
    fn potion_card_installed_missile_coverage() {
        let files = d2r_assets::gamefiles::init_from_env().unwrap().expect("set D2R_GAME_FILES");
        let weapons = Tsv::parse(&files.read(WEAPONS).unwrap());
        let missiles = Tsv::parse(&files.read("data/global/excel/missiles.txt").unwrap());
        let mut fire = HashMap::from([
            ("opl", (44, (5, 15))), ("opm", (45, (16, 30))), ("ops", (46, (26, 64))),
        ]);
        let mut counts = [0; 3];
        for row in weapons.rows.iter().filter(|r| weapons.get(r, "type") == "tpot") {
            let code = weapons.get(row, "code");
            let id = weapons.get(row, "missiletype").parse::<usize>().unwrap();
            let cell = |key| missiles.get(&missiles.rows[id], key);
            assert_eq!(cell("*ID").parse::<usize>(), Ok(id));
            let shown = card(files, code).throw;
            eprintln!("{code} missile {id} {}..{} + {}..{} {} length {} shown {shown:?}",
                cell("MinDamage"), cell("MaxDamage"), cell("EMin"), cell("EMax"), cell("EType"), cell("ELen"));
            match cell("EType") {
                "fire" => {
                    let value = |key| cell(key).parse::<i64>().unwrap();
                    let expected = (value("MinDamage") + value("EMin"), value("MaxDamage") + value("EMax"));
                    assert_eq!(fire.remove(code), Some((id, expected)), "{code}");
                    assert_eq!(shown, Some(expected), "{code}");
                    counts[0] += 1;
                    counts[1] += usize::from(shown == Some(expected));
                }
                "pois" => {
                    assert_eq!(cell("EMin"), cell("EMax"));
                    assert_eq!(shown, None);
                    counts[2] += 1;
                }
                other => panic!("unreviewed potion element {other}"),
            }
        }
        assert!(fire.is_empty());
        assert_eq!(counts, [3, 3, 3], "fire rows, matching ranges, deferred poison rows");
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
