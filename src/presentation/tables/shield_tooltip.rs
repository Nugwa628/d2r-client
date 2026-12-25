use std::collections::HashMap;

use d2r_ui::assets::Files;
use d2r_ui::item_tooltip::ItemFacts;

use super::{ARMOR, ITEMSTATCOST, Tsv};
use crate::presentation::{HoverField, ItemHover};

const CHARSTATS: &str = "data/global/excel/charstats.txt";
// ItemStatCost *ID, in the save units provided by HoverStat.
const ARMOR_PERCENT: u16 = 16;
const TOBLOCK: u16 = 20;
const ARMORCLASS: u16 = 31;
const ARMOR_PER_LEVEL: u16 = 214;
const ARMOR_PERCENT_PER_LEVEL: u16 = 215;
const ARMOR_BY_TIME: u16 = 268;
const ARMOR_PERCENT_BY_TIME: u16 = 269;

#[derive(Debug, Default)]
pub struct Shields {
    shields: HashMap<String, Shield>,
    class_block: HashMap<String, i64>,
    /// `op param` of the two per-level defense stats.
    level_shift: [u32; 2],
}

#[derive(Debug)]
struct Shield {
    block: i64,
    smite: Option<(i64, i64)>,
}

impl Shields {
    pub(super) fn load(files: &dyn Files) -> Result<Self, String> {
        let armor = files.read(ARMOR)?;
        let classes = files.read(CHARSTATS)?;
        let mut shields = Self::parse(&armor, &classes).ok_or("missing columns in armor.txt or charstats.txt")?;
        if let Ok(stats) = files.read(ITEMSTATCOST) {
            shields.set_level_shift(&stats);
        }
        Ok(shields)
    }

    fn set_level_shift(&mut self, stats: &[u8]) {
        let stats = Tsv::parse(stats);
        let (Some(id), Some(param)) = (stats.col("*ID"), stats.col("op param")) else { return };
        for (shift, stat) in self.level_shift.iter_mut().zip([ARMOR_PER_LEVEL, ARMOR_PERCENT_PER_LEVEL]) {
            let row = stats.rows.iter().find(|row| row.get(id).is_some_and(|cell| cell.parse() == Ok(stat)));
            if let Some(n @ 0..=31) = row.and_then(|row| row.get(param)?.parse().ok()) {
                *shift = n;
            }
        }
    }

    fn parse(armor: &[u8], classes: &[u8]) -> Option<Self> {
        let armor = Tsv::parse(armor);
        let (code, apply, block, min, max) = (
            armor.col("code")?, armor.col("gemapplytype")?, armor.col("block")?, armor.col("mindam")?, armor.col("maxdam")?,
        );
        let shields = armor
            .rows
            .iter()
            .filter_map(|row| {
                let code = row.get(code)?.trim();
                let block = row.get(block)?.parse().ok()?;
                // Table apply type 2 denotes shields, including shields with a zero base block.
                if code.is_empty() || row.get(apply)?.trim() != "2" {
                    return None;
                }
                let smite = row.get(min).and_then(|s| s.parse::<i64>().ok()).zip(row.get(max).and_then(|s| s.parse::<i64>().ok()))
                    .filter(|&(min, max)| min > 0 && max >= min);
                Some((code.to_ascii_lowercase(), Shield { block, smite }))
            })
            .collect();
        let classes = Tsv::parse(classes);
        let (class, factor) = (classes.col("class")?, classes.col("BlockFactor")?);
        let class_block = classes
            .rows
            .iter()
            .filter_map(|row| Some((row.get(class)?.to_ascii_lowercase(), row.get(factor)?.parse().ok()?)))
            .collect();
        Some(Self { shields, class_block, level_shift: [3; 2] })
    }

    pub fn contains(&self, hover: &ItemHover) -> bool {
        self.lookup(hover).is_some()
    }

    fn lookup(&self, hover: &ItemHover) -> Option<&Shield> {
        self.shields.get(hover.armor_base_code.as_deref()?)
    }

    pub fn fill(&self, hover: &ItemHover, class: Option<&str>, facts: &mut ItemFacts<'_>) {
        let Some(shield) = self.lookup(hover) else { return };
        let class_key = class.map(str::to_ascii_lowercase);
        if class_key.as_deref() == Some("paladin") {
            facts.smite_damage = shield.smite;
        }
        // Filled sockets and conditional set lists can change these totals. Wait for their resolved stats.
        let lists = match &hover.stats {
            HoverField::Value(lists) if lists.complete => Some(lists),
            HoverField::Absent if hover.identified == Some(false) => None,
            _ => return,
        };
        if !matches!(hover.sockets, HoverField::Absent | HoverField::Value(crate::presentation::HoverSockets { filled: 0, .. })) {
            return;
        }
        let stat = |id| {
            let relevant = |s: &&crate::presentation::HoverStat| s.id == id && s.param == 0;
            if lists.into_iter().flat_map(|l| &l.sets).flat_map(|(_, group)| group).any(|s| relevant(&s)) {
                return None;
            }
            lists.into_iter().flat_map(|l| l.base.iter().chain(&l.runeword)).filter(relevant)
                .try_fold(0i64, |total, s| total.checked_add(s.value))
        };
        if let Some((class_block, added)) = class_key.as_ref().and_then(|key| self.class_block.get(key)).zip(stat(TOBLOCK)) {
            facts.block_percent = shield.block.checked_add(*class_block).and_then(|base| base.checked_add(added));
            facts.block_enhanced = added > 0;
        }
        if let (Some(base), Some(flat), Some(percent)) = (hover.armor_base_defense, stat(ARMORCLASS), stat(ARMOR_PERCENT))
            && [ARMOR_PER_LEVEL, ARMOR_PERCENT_PER_LEVEL, ARMOR_BY_TIME, ARMOR_PERCENT_BY_TIME]
                .into_iter()
                .all(|id| stat(id) == Some(0))
        {
            facts.defense = base.checked_mul(percent).and_then(|bonus| base.checked_add(bonus / 100)).and_then(|value| value.checked_add(flat));
        }
    }

    /// Fills displayed Defense (with blue highlight when enhanced) for ANY armor item
    /// (helms, body armor, shields, gloves, belts, boots, including socketed runewords such as Enigma & Spirit),
    /// plus Shield Chance to Block and Paladin Smite Damage (even with filled sockets when `socket_tooltip_stats()`
    /// resolves the socket fillers).
    pub fn fill_armor_and_shield(
        &self, hover: &ItemHover, class: Option<&str>, char_level: Option<u32>, owned_shield: bool, facts: &mut ItemFacts<'_>,
    ) {
        let class_key = class.map(str::to_ascii_lowercase);
        let shield = owned_shield.then(|| self.lookup(hover)).flatten();
        if let Some(sh) = shield
            && class_key.as_deref() == Some("paladin")
        {
            facts.smite_damage = sh.smite;
        }
        let resolved_stats: Option<Vec<crate::presentation::HoverStat>> = match (hover.socket_tooltip_stats(), &hover.stats) {
            (Some(sock), _) => Some(sock.stats.into_iter().copied().collect()),
            (None, HoverField::Value(lists)) if lists.complete => {
                if !matches!(hover.sockets, HoverField::Absent | HoverField::Value(crate::presentation::HoverSockets { filled: 0, .. })) {
                    return;
                }
                if lists.sets.iter().flat_map(|(_, g)| g).any(|s| matches!(s.id, ARMOR_PERCENT | TOBLOCK | ARMORCLASS | ARMOR_PER_LEVEL | ARMOR_PERCENT_PER_LEVEL)) {
                    return;
                }
                Some(lists.base.iter().chain(&lists.runeword).copied().collect())
            }
            (None, HoverField::Absent) if hover.identified == Some(false) => Some(Vec::new()),
            _ => return,
        };
        let Some(stats) = resolved_stats else { return };
        let stat = |id: u16| -> Option<i64> {
            stats
                .iter()
                .filter(|s| s.id == id && s.param == 0)
                .try_fold(0i64, |acc, s| acc.checked_add(s.value))
        };
        if let Some(sh) = shield
            && let Some((class_block, added)) = class_key.as_ref().and_then(|key| self.class_block.get(key)).zip(stat(TOBLOCK))
        {
            facts.block_percent = sh.block.checked_add(*class_block).and_then(|base| base.checked_add(added)).map(|v| v.min(75));
            facts.block_enhanced = added > 0;
        }
        if let (Some(base), Some(flat), Some(percent), Some(ac_pl), Some(ed_pl)) = (
            hover.armor_base_defense,
            stat(ARMORCLASS),
            stat(ARMOR_PERCENT),
            stat(ARMOR_PER_LEVEL),
            stat(ARMOR_PERCENT_PER_LEVEL),
        ) && [ARMOR_BY_TIME, ARMOR_PERCENT_BY_TIME].into_iter().all(|id| stat(id) == Some(0))
        {
            if (ac_pl != 0 || ed_pl != 0) && char_level.is_none() {
                return;
            }
            let lvl = i64::from(char_level.unwrap_or(0));
            let flat_pl = if ac_pl != 0 { (ac_pl.saturating_mul(lvl)) >> self.level_shift[0] } else { 0 };
            let pct_pl = if ed_pl != 0 { (ed_pl.saturating_mul(lvl)) >> self.level_shift[1] } else { 0 };
            let total_pct = percent.saturating_add(pct_pl);
            let total_flat = flat.saturating_add(flat_pl);
            facts.defense = base
                .checked_mul(percent)
                .zip(base.checked_mul(pct_pl))
                .and_then(|(own, level)| base.checked_add(own / 100 + level / 100))
                .and_then(|value| value.checked_add(total_flat));
            facts.defense_enhanced = total_pct > 0 || total_flat > 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::{HoverStat, HoverStatLists};

    #[test]
    fn installed_shapes_select_viewer_and_item_stats_independently() {
        let shields = Shields::parse(
            b"code\tgemapplytype\tblock\tmindam\tmaxdam\ntow\t2\t24\t1\t5\nlrg\t2\t12\t2\t4\nbuc\t2\t0\t1\t3\ncap\t1\t0\t0\t0\n",
            b"class\tBlockFactor\nPaladin\t30\nSorceress\t20\n",
        )
        .unwrap();
        let mut hover = ItemHover {
            armor_base_code: Some("tow".into()),
            armor_base_defense: Some(23),
            sockets: HoverField::Absent,
            stats: HoverField::Value(HoverStatLists {
                base: vec![HoverStat { id: TOBLOCK, param: 0, value: 20 }],
                complete: true,
                ..Default::default()
            }),
            ..Default::default()
        };
        let render = |hover: &ItemHover, class: Option<&str>| {
            let mut facts = ItemFacts::default();
            shields.fill(hover, class, &mut facts);
            (facts.defense, facts.block_percent, facts.block_enhanced, facts.smite_damage)
        };
        assert_eq!(render(&hover, Some("Paladin")), (Some(23), Some(74), true, Some((1, 5))));
        assert_eq!(render(&hover, None), (Some(23), None, false, None));
        hover.armor_base_code = Some("lrg".into());
        hover.armor_base_defense = Some(13);
        hover.stats = HoverField::Value(HoverStatLists {
            base: vec![HoverStat { id: TOBLOCK, param: 0, value: 15 }, HoverStat { id: ARMORCLASS, param: 0, value: 15 }],
            complete: true,
            ..Default::default()
        });
        assert_eq!(render(&hover, Some("Sorceress")), (Some(28), Some(47), true, None));
        hover.stats = HoverField::Value(HoverStatLists { complete: true, ..Default::default() });
        assert_eq!(render(&hover, Some("Sorceress")), (Some(13), Some(32), false, None));
        hover.stats = HoverField::Unknown;
        assert_eq!(render(&hover, Some("Paladin")), (None, None, false, Some((2, 4))));
        hover.armor_base_code = Some("buc".into());
        hover.armor_base_defense = Some(5);
        hover.stats = HoverField::Value(HoverStatLists { complete: true, ..Default::default() });
        assert_eq!(render(&hover, Some("Paladin")), (Some(5), Some(30), false, Some((1, 3))));
        hover.armor_base_code = Some("cap".into());
        assert_eq!(render(&hover, Some("Paladin")), (None, None, false, None));
    }

    #[test]
    fn defense_per_level_uses_the_installed_scale() {
        let mut shields = Shields::parse(
            b"code\tgemapplytype\tblock\tmindam\tmaxdam\nuap\t1\t0\t0\t0\n",
            b"class\tBlockFactor\nPaladin\t30\n",
        )
        .unwrap();
        let hover = ItemHover {
            armor_base_code: Some("uap".into()),
            armor_base_defense: Some(141),
            stats: HoverField::Value(HoverStatLists {
                base: [(ARMOR_PER_LEVEL, 16), (ARMOR_PERCENT_PER_LEVEL, 8), (ARMOR_PERCENT, 50)].map(|(id, value)| HoverStat { id, param: 0, value }).into(),
                complete: true,
                ..Default::default()
            }),
            sockets: HoverField::Absent,
            ..Default::default()
        };
        let defense = |shields: &Shields| {
            let mut f = ItemFacts::default();
            shields.fill_armor_and_shield(&hover, None, Some(99), true, &mut f);
            f.defense
        };
        assert_eq!(defense(&shields), Some(141 + 70 + 139 + 198), "eighths without the table");
        shields.set_level_shift(b"Stat\t*ID\top param\nac\t214\t5\nacpct\t215\t5\n");
        assert_eq!(defense(&shields), Some(141 + 70 + 33 + 49), "24% and 49 at level 99");
    }

    #[test]
    fn armor_and_socketed_runeword_defense_and_block() {
        let shields = Shields::parse(
            b"code\tgemapplytype\tblock\tmindam\tmaxdam\nuit\t2\t42\t12\t34\nuap\t1\t0\t0\t0\nxtp\t1\t0\t0\t0\n",
            b"class\tBlockFactor\nPaladin\t30\n",
        )
        .unwrap();
        // Shako (helm, non-shield, base defense 141, no defense mods)
        let shako = ItemHover {
            armor_base_code: Some("uap".into()),
            armor_base_defense: Some(141),
            sockets: HoverField::Absent,
            stats: HoverField::Value(HoverStatLists { complete: true, ..Default::default() }),
            ..Default::default()
        };
        let mut f = ItemFacts::default();
        shields.fill_armor_and_shield(&shako, Some("Paladin"), Some(99), true, &mut f);
        assert_eq!((f.defense, f.defense_enhanced, f.block_percent), (Some(141), false, None));

        // Enigma Mage Plate (socketed 3/3, base 261 + 775 flat AC = 1036 enhanced!)
        let enigma = ItemHover {
            armor_base_code: Some("xtp".into()),
            armor_base_defense: Some(261),
            sockets: HoverField::Value(crate::presentation::HoverSockets { total: 3, filled: 3 }),
            stats: HoverField::Value(HoverStatLists {
                runeword: vec![HoverStat { id: ARMORCLASS, param: 0, value: 775 }],
                complete: true,
                ..Default::default()
            }),
            socket_properties: HoverField::Value(vec![]),
            ..Default::default()
        };
        let mut f = ItemFacts::default();
        shields.fill_armor_and_shield(&enigma, Some("Paladin"), Some(99), true, &mut f);
        assert_eq!((f.defense, f.defense_enhanced), (Some(1036), true));

        // Spirit Monarch (socketed 4/4, base 148, Paladin block = 42 + 30 = 72%, Smite 12-34)
        let spirit = ItemHover {
            armor_base_code: Some("uit".into()),
            armor_base_defense: Some(148),
            sockets: HoverField::Value(crate::presentation::HoverSockets { total: 4, filled: 4 }),
            stats: HoverField::Value(HoverStatLists { complete: true, ..Default::default() }),
            socket_properties: HoverField::Value(vec![]),
            ..Default::default()
        };
        let mut f = ItemFacts::default();
        shields.fill_armor_and_shield(&spirit, Some("Paladin"), Some(99), true, &mut f);
        assert_eq!((f.defense, f.defense_enhanced, f.block_percent, f.smite_damage), (Some(148), false, Some(72), Some((12, 34))));
    }
}
