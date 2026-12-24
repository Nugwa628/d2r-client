//! The weapon class and attack speed row, the Assassin's kick damage row and the charm and socket filler kinds of
//! the item description.
//!
//! - Weapon class: the first of [`CLASS_WORDS`] in the weapon's itemtypes.txt chain (`type`, `type2`, `Equiv1`,
//!   `Equiv2`). Its string is a template that takes the speed word (`%s`); a class string without one (a throwing
//!   potion) drops the word.
//! - Attack speed: the viewer's `{class}A1{wclass}` animdata.d2 record, `(frames << 8) / ((100 + ias - speed) *
//!   animspeed / 100)` (weapons.txt `speed`, the item's own faster attack rate stat 93; 45 without a record), the
//!   same law the server uses for the weapon's attack cycle. The value picks a word through [`SPEED_BUCKETS`] and the
//!   class / ranged offset of [`CLASS_OFFSETS`]. The speed word is blue when the item adds attack rate.
//! - The row is left out while the viewer's class, the base row or the item's attack rate total is not known (an
//!   unidentified or partly decoded item, unconfirmed socket fillers, a set list that adds attack rate).
//! - Kick damage: armor.txt `mindam` / `maxdam` of an item of type `boot`, for an Assassin viewer.
//! - Fillers: misc.txt rows of type `char` (the charm line) and `sock` (gem, rune, or any other filler: a jewel).
//! - Use description (item-tooltips 1212): misc.txt `spelldesc` 2 (`spelldescstr` filled with `spelldesccalc`, the
//!   potions' `ItemStats1q` "Points: %d") and 4 (the same with a percent template, the rejuvenation potions'
//!   `ItemStatsrejuv1`). For `spelldesc` 2 a `stat1` of hitpoints / hpregen scales the value by the viewer's
//!   charstats.txt `HealthPotionPercent`, mana / manarecovery by `ManaPotionPercent` (public documentation: the
//!   community-corrected D2R Data Guide, locbones.github.io/D2R_DataGuide, misc.txt `spelldesc`). A Minor Healing
//!   Potion (`spelldesccalc` 30) reads "Points: 60" for the Barbarian (200 %). The integer rounding is a
//!   HYPOTHESIS (every installed potion value times every class percent is a whole number); `spelldesc` 1 (plain
//!   string) and 3 (string, space, value) are left out here (UNRESOLVED for these cards).
//! - The mapping from attack speed to tooltip wording remains unconfirmed in D2R.
use std::collections::{HashMap, HashSet};

use d2r_ui::advanced_stats_panel::strings_en;
use d2r_ui::assets::Files;
use d2r_ui::item_tooltip::{Line, Tint};

use super::{ARMOR, ITEMTYPES, MISC, Tsv, WEAPONS};
use crate::cast_sounds::{ANIMDATA_D2, AnimData, PLRTYPE_TXT};
use crate::presentation::{HoverField, HoverSockets, HoverStat, ItemHover};

/// itemstatcost `item_fasterattackrate`.
const FASTER_ATTACK_RATE: u16 = 93;
const ASSASSIN: u8 = 6;
/// The speed of a weapon class without an animdata record.
const MISSING_RECORD_SPEED: i64 = 45;

/// itemtypes code -> weapon class word key, first match wins.
pub const CLASS_WORDS: [(&str, &str); 15] = [
    ("staf", "WeaponDescStaff"),
    ("axe", "WeaponDescAxe"),
    ("swor", "WeaponDescSword - %s"),
    ("knif", "WeaponDescDagger"),
    ("tpot", "WeaponDescThrownPotion"),
    ("jave", "WeaponDescJavelin"),
    ("spea", "WeaponDescSpear"),
    ("bow", "WeaponDescBow"),
    ("pole", "WeaponDescPoleArm"),
    ("xbow", "WeaponDescCrossBow"),
    ("h2h", "WeaponDescH2H"),
    ("h2h2", "WeaponDescH2H"),
    ("orb", "WeaponDescStaff"),
    ("wand", "WeaponDescStaff"),
    ("blun", "WeaponDescMace"),
];

/// Speed bucket 0..=5 -> word key.
pub const SPEED_WORDS: [&str; 6] = [
    "WeaponAttackFastest",
    "WeaponAttackVeryFast",
    "WeaponAttackFast",
    "WeaponAttackNormal",
    "WeaponAttackSlow",
    "WeaponAttackVerySlow",
];

/// The potion scaling of a use description (module note).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PotionScale {
    None,
    Health,
    Mana,
}

/// A misc.txt use description (module note): `spelldescstr` and its value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpellDesc {
    pub key: String,
    pub calc: i64,
    pub scale: PotionScale,
}

/// The charm line.
pub const CHARM_LINE: &str = "Charmdes";
/// The closing line of every socket filler's description.
pub const FILLER_LINE: &str = "ExInsertSocketsX";
/// A gem or rune's effect blocks, top down: label key, gems.txt apply type (0 weapon, 1 helm, 2 shield).
pub const FILLER_BLOCKS: [(&str, usize); 4] =
    [("GemXp3", 0), ("GemXp4", 1), ("GemXp1", 1), ("GemXp2", 2)];
/// The strings of these rows outside item-modifiers.json: the gem labels (item-gems.json) and the throwing
/// potion's class line (ui.json).
const OWN_STRINGS: [(&str, &str); 5] = [
    (ITEM_GEMS, "GemXp1"),
    (ITEM_GEMS, "GemXp2"),
    (ITEM_GEMS, "GemXp3"),
    (ITEM_GEMS, "GemXp4"),
    (UI_STRINGS, "WeaponDescThrownPotion"),
];
const ITEM_GEMS: &str = "data/local/lng/strings/item-gems.json";
const CHARSTATS: &str = "data/global/excel/charstats.txt";
const UI_STRINGS: &str = "data/local/lng/strings/ui.json";

/// A socket filler or charm kind of a misc.txt row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FillerKind {
    Charm,
    Gem,
    Rune,
    /// Any other socket filler (a jewel): only the closing line.
    Other,
}

const SPEED_BUCKETS: [u8; 90] = [
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 2, 1, 1, 2, 1, 2, 2, 1, 2, 1, 2, 2, 2, 2, 2, 3, 2, 2, 3, 2, 3, 3, 2,
    3, 2, 3, 3, 3, 3, 2, 4, 3, 3, 4, 3, 4, 4, 3, 4, 3, 4, 4, 4, 4, 3, 5, 4, 4, 5, 4, 5, 5, 4, 5, 4, 5, 5, 5, 5, 4, 5, 5, 5,
    5, 5, 5, 5, 5, 5, 5, 5, 5, 5,
];

/// `class * 2 + ranged` -> bucket offset (classes 0..=7).
const CLASS_OFFSETS: [usize; 16] = [0, 2, 1, 4, 1, 4, 0, 3, 0, 3, 1, 4, 0, 3, 0, 3];

#[derive(Clone, Debug, PartialEq, Eq)]
struct Weapon {
    wclass: String,
    speed: i64,
    class_word: Option<&'static str>,
    ranged: bool,
}

#[derive(Debug, Default)]
pub struct WeaponRows {
    weapons: HashMap<String, Weapon>,
    kicks: HashMap<String, (i64, i64)>,
    fillers: HashMap<String, FillerKind>,
    /// misc.txt code -> use description
    spell_descs: HashMap<String, SpellDesc>,
    /// lower-case charstats class -> (HealthPotionPercent, ManaPotionPercent)
    potion_percent: HashMap<String, (i64, i64)>,
    strings: HashMap<String, String>,
    anim: Option<AnimData>,
}

/// itemtypes code -> every code it is (itself, `Equiv1`, `Equiv2`, recursively).
fn type_chains(types: &Tsv) -> Option<HashMap<String, HashSet<String>>> {
    let (code, e1, e2) = (types.col("Code")?, types.col("Equiv1")?, types.col("Equiv2")?);
    let parents: HashMap<String, Vec<String>> = types
        .rows
        .iter()
        .filter_map(|row| {
            let c = row.get(code)?.trim();
            (!c.is_empty()).then(|| {
                let up = [e1, e2].iter().filter_map(|&i| row.get(i)).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).collect();
                (c.to_owned(), up)
            })
        })
        .collect();
    let chain = |start: &str| {
        let mut seen = HashSet::new();
        let mut todo = vec![start.to_owned()];
        while let Some(c) = todo.pop() {
            if seen.insert(c.clone()) {
                todo.extend(parents.get(&c).into_iter().flatten().cloned());
            }
        }
        seen
    };
    Some(parents.keys().map(|c| (c.clone(), chain(c))).collect())
}

fn item_chain(chains: &HashMap<String, HashSet<String>>, types: [&str; 2]) -> HashSet<String> {
    types.iter().filter(|t| !t.is_empty()).flat_map(|t| chains.get(*t).cloned().unwrap_or_else(|| HashSet::from([t.to_string()]))).collect()
}

impl WeaponRows {
    pub(super) fn load(files: &dyn Files) -> Result<Self, String> {
        let weapons = files.read(WEAPONS)?;
        let armor = files.read(ARMOR)?;
        let types = files.read(ITEMTYPES)?;
        let misc = files.read(MISC)?;
        let charstats = files.read(CHARSTATS)?;
        let anim = files.read(ANIMDATA_D2)?;
        let plrtype = files.read(PLRTYPE_TXT).ok();
        let mut rows = Self::parse(&weapons, &armor, &misc, &types).ok_or("missing columns in weapons.txt, armor.txt, misc.txt or itemtypes.txt")?;
        rows.anim = Some(AnimData::parse(&anim, plrtype.as_deref())?);
        rows.potion_percent = Self::parse_potion_percent(&charstats).ok_or("missing columns in charstats.txt")?;
        for file in [ITEM_GEMS, UI_STRINGS] {
            let strings = strings_en(&String::from_utf8_lossy(&files.read(file)?))?;
            for (_, key) in OWN_STRINGS.iter().filter(|(f, _)| *f == file) {
                let text = strings.get(*key).ok_or_else(|| format!("{file}: no {key}"))?;
                rows.strings.insert((*key).to_owned(), text.clone());
            }
        }
        Ok(rows)
    }

    fn parse(weapons: &[u8], armor: &[u8], misc: &[u8], types: &[u8]) -> Option<Self> {
        let chains = type_chains(&Tsv::parse(types))?;
        let w = Tsv::parse(weapons);
        let (code, t1, t2, wclass, speed) = (w.col("code")?, w.col("type")?, w.col("type2")?, w.col("wclass")?, w.col("speed")?);
        let cell = |row: &Vec<String>, i: usize| row.get(i).map_or("", |s| s.trim()).to_owned();
        let weapons = w
            .rows
            .iter()
            .filter_map(|row| {
                let c = cell(row, code).to_ascii_lowercase();
                let wc = cell(row, wclass);
                if c.is_empty() || wc.is_empty() {
                    return None;
                }
                let chain = item_chain(&chains, [&cell(row, t1), &cell(row, t2)]);
                let class_word = CLASS_WORDS.iter().find(|(t, _)| chain.contains(*t)).map(|(_, key)| *key);
                let speed = match cell(row, speed).as_str() {
                    "" => 0,
                    s => s.parse().ok()?,
                };
                let ranged = chain.contains("bow") || chain.contains("xbow");
                Some((c, Weapon { wclass: wc, speed, class_word, ranged }))
            })
            .collect();
        let a = Tsv::parse(armor);
        let (code, t1, t2, min, max) = (a.col("code")?, a.col("type")?, a.col("type2")?, a.col("mindam")?, a.col("maxdam")?);
        let kicks = a
            .rows
            .iter()
            .filter_map(|row| {
                let chain = item_chain(&chains, [&cell(row, t1), &cell(row, t2)]);
                if !chain.contains("boot") {
                    return None;
                }
                let (lo, hi): (i64, i64) = (cell(row, min).parse().ok()?, cell(row, max).parse().ok()?);
                (lo > 0 && hi >= lo).then(|| (cell(row, code).to_ascii_lowercase(), (lo, hi)))
            })
            .collect();
        let m = Tsv::parse(misc);
        let (code, t1, t2) = (m.col("code")?, m.col("type")?, m.col("type2")?);
        let fillers = m
            .rows
            .iter()
            .filter_map(|row| {
                let chain = item_chain(&chains, [&cell(row, t1), &cell(row, t2)]);
                let kind = if chain.contains("char") {
                    FillerKind::Charm
                } else if chain.contains("gem") {
                    FillerKind::Gem
                } else if chain.contains("rune") {
                    FillerKind::Rune
                } else if chain.contains("sock") {
                    FillerKind::Other
                } else {
                    return None;
                };
                let c = cell(row, code).to_ascii_lowercase();
                (!c.is_empty()).then_some((c, kind))
            })
            .collect();
        let spell_descs = Self::parse_spell_descs(&m).unwrap_or_default();
        Some(Self { weapons, kicks, fillers, spell_descs, potion_percent: HashMap::new(), strings: HashMap::new(), anim: None })
    }

    /// misc.txt `spelldesc` 2 and 4 rows (module note).
    fn parse_spell_descs(m: &Tsv) -> Option<HashMap<String, SpellDesc>> {
        let (code, desc, key, calc, stat1) = (m.col("code")?, m.col("spelldesc")?, m.col("spelldescstr")?, m.col("spelldesccalc")?, m.col("stat1")?);
        let cell = |row: &Vec<String>, i: usize| row.get(i).map_or("", |s| s.trim()).to_owned();
        Some(
            m.rows
                .iter()
                .filter_map(|row| {
                    let spelldesc_2 = match cell(row, desc).as_str() {
                        "2" => true,
                        "4" => false,
                        _ => return None,
                    };
                    let (c, k) = (cell(row, code).to_ascii_lowercase(), cell(row, key));
                    let calc = cell(row, calc).parse().ok()?;
                    let scale = match cell(row, stat1).as_str() {
                        "hpregen" | "hitpoints" if spelldesc_2 => PotionScale::Health,
                        "manarecovery" | "mana" if spelldesc_2 => PotionScale::Mana,
                        _ => PotionScale::None,
                    };
                    (!c.is_empty() && !k.is_empty()).then_some((c, SpellDesc { key: k, calc, scale }))
                })
                .collect(),
        )
    }

    fn parse_potion_percent(charstats: &[u8]) -> Option<HashMap<String, (i64, i64)>> {
        let t = Tsv::parse(charstats);
        let (class, hp, mp) = (t.col("class")?, t.col("HealthPotionPercent")?, t.col("ManaPotionPercent")?);
        Some(
            t.rows
                .iter()
                .filter_map(|row| Some((row.get(class)?.trim().to_ascii_lowercase(), (row.get(hp)?.trim().parse().ok()?, row.get(mp)?.trim().parse().ok()?))))
                .collect(),
        )
    }

    /// The use description row of a misc item ("Points: 60"), or `None` (no description, an unknown string, or a
    /// potion whose viewer class is not known yet).
    pub fn spell_desc_line(&self, hover: &ItemHover, class: Option<&str>, lookup: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        let desc = self.spell_descs.get(hover.base_code.as_deref()?)?;
        let value = match desc.scale {
            PotionScale::None => desc.calc,
            scale => {
                let (hp, mp) = *self.potion_percent.get(&class?.to_ascii_lowercase())?;
                desc.calc * if scale == PotionScale::Health { hp } else { mp } / 100
            }
        };
        let template = lookup(&desc.key)?;
        Some(template.replacen("%d", &value.to_string(), 1).replace("%%", "%"))
    }

    /// The item's faster attack rate total, when every list that can add it is known.
    fn attack_rate(hover: &ItemHover) -> Option<i64> {
        let sum = |stats: &mut dyn Iterator<Item = &HoverStat>| {
            stats.filter(|s| s.id == FASTER_ATTACK_RATE && s.param == 0).try_fold(0i64, |t, s| t.checked_add(s.value))
        };
        if let HoverField::Value(lists) = &hover.stats
            && lists.sets.iter().flat_map(|(_, list)| list).any(|s| s.id == FASTER_ATTACK_RATE)
        {
            return None;
        }
        if let Some(merged) = hover.socket_tooltip_stats() {
            return sum(&mut merged.stats.into_iter());
        }
        match (&hover.stats, &hover.sockets) {
            (HoverField::Value(lists), HoverField::Absent | HoverField::Value(HoverSockets { filled: 0, .. })) if lists.complete => {
                sum(&mut lists.base.iter().chain(&lists.runeword))
            }
            _ => None,
        }
    }

    /// The speed value of `code` for a viewer of `class` (module note).
    fn speed(&self, weapon: &Weapon, class: u8, ias: i64) -> Option<i64> {
        let anim = self.anim.as_ref()?;
        let token = anim.class_token(class)?;
        let Some(record) = anim.record(&format!("{token}A1{}", weapon.wclass)) else {
            return Some(MISSING_RECORD_SPEED);
        };
        let divisor = (100 + ias - weapon.speed).checked_mul(i64::from(record.anim_speed))? / 100;
        (divisor != 0).then(|| (i64::from(record.frames_per_dir) << 8) / divisor)
    }

    /// The speed word bucket 0..=5 of a speed value (module note).
    pub fn bucket(speed: i64, class: u8, ranged: bool) -> Option<usize> {
        if speed >= 28 {
            return Some(5);
        }
        if speed < 10 {
            return Some(1);
        }
        let offset = *CLASS_OFFSETS.get(usize::from(class) * 2 + usize::from(ranged))?;
        let index = 5 * usize::try_from(speed - 10).ok()? + offset;
        Some(SPEED_BUCKETS.get(index).map_or(0, |&b| usize::from(b)))
    }

    /// The weapon class and attack speed row of `hover` for a viewer of `class`; `lookup` resolves a string key.
    pub fn attack_speed_line(&self, hover: &ItemHover, class: Option<u8>, lookup: &dyn Fn(&str) -> Option<String>) -> Option<Line<'static>> {
        let weapon = self.weapons.get(hover.base_code.as_deref()?)?;
        let class = class?;
        let ias = Self::attack_rate(hover)?;
        let bucket = Self::bucket(self.speed(weapon, class, ias)?, class, weapon.ranged)?;
        let word_key = SPEED_WORDS[bucket];
        let word = lookup(word_key).unwrap_or_else(|| word_key.to_owned());
        let word = if ias != 0 { format!("ÿc3{word}") } else { word };
        let text = match weapon.class_word {
            Some(key) => {
                let template = lookup(key)?;
                if template.contains("%s") { template.replacen("%s", &word, 1) } else { template }
            }
            None => word,
        };
        Some(Line::new(text, Tint::Default))
    }

    /// The boots' kick damage for an Assassin viewer.
    pub fn kick_damage(&self, hover: &ItemHover, class: Option<u8>) -> Option<(i64, i64)> {
        (class == Some(ASSASSIN)).then(|| self.kicks.get(hover.armor_base_code.as_deref().or(hover.base_code.as_deref())?).copied()).flatten()
    }

    /// The charm or socket filler kind of a misc.txt base.
    pub fn filler_kind(&self, hover: &ItemHover) -> Option<FillerKind> {
        self.fillers.get(hover.base_code.as_deref()?).copied()
    }

    /// The text of a string key these rows read outside item-modifiers.json.
    pub fn string(&self, key: &str) -> Option<String> {
        self.strings.get(key).cloned()
    }

    /// The installed weapon rows were read.
    pub fn is_empty(&self) -> bool {
        self.weapons.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn buckets_follow_the_class_offsets() {
        assert_eq!(WeaponRows::bucket(12, 3, false), Some(1));
        assert_eq!(WeaponRows::bucket(15, 3, false), Some(2));
        assert_eq!(WeaponRows::bucket(20, 1, false), Some(3));
        assert_eq!(WeaponRows::bucket(45, 0, false), Some(5));
        assert_eq!(WeaponRows::bucket(9, 0, true), Some(1));
        assert_eq!(WeaponRows::bucket(27, 7, true), Some(5));
        assert_eq!(WeaponRows::bucket(20, 8, false), None, "no offset for an unknown class");
    }

    #[test]
    fn type_chains_pick_the_first_class_word_and_boots() {
        let types = b"ItemType\tCode\tEquiv1\tEquiv2\nSocket Filler\tsock\t\t\nGem\tgem\tsock\t\nAmethyst\tgemv\tgem\t\nRune\trune\tsock\t\nJewel\tjewl\tsock\t\nCharm\tchar\tmisc\t\nSmall Charm\tscha\tchar\t\nMisc\tmisc\t\t\nHealing Potion\thpot\tmisc\t\nWeapon\tweap\t\t\nMelee\tmele\tweap\t\nSword\tswor\tmele\t\nBow\tbow\tmiss\t\nMissile\tmiss\tweap\t\nOrb\torb\tweap\tsorc\nBoots\tboot\tarmo\t\nArmor\tarmo\t\t\n";
        let weapons = b"name\ttype\ttype2\tcode\tspeed\twclass\nPhase Blade\tswor\t\t7cr\t-30\t1hs\nLong Bow\tbow\t\tlbw\t\tbow\nEagle Orb\torb\t\tob1\t-10\t1hs\n";
        let armor = b"code\ttype\ttype2\tmindam\tmaxdam\nlbt\tboot\t\t3\t8\ncap\thelm\t\t0\t0\n";
        let misc = b"code\ttype\ttype2\nr01\trune\t\ngsv\tgemv\t\njew\tjewl\t\ncm1\tscha\t\nhp1\thpot\t\n";
        let rows = WeaponRows::parse(weapons, armor, misc, types).unwrap();
        let blade = &rows.weapons["7cr"];
        assert_eq!((blade.class_word, blade.speed, blade.ranged, blade.wclass.as_str()), (Some("WeaponDescSword - %s"), -30, false, "1hs"));
        assert_eq!((rows.weapons["lbw"].class_word, rows.weapons["lbw"].ranged, rows.weapons["lbw"].speed), (Some("WeaponDescBow"), true, 0));
        assert_eq!(rows.weapons["ob1"].class_word, Some("WeaponDescStaff"));
        assert_eq!(rows.kicks.get("lbt"), Some(&(3, 8)));
        assert!(!rows.kicks.contains_key("cap"));
        let boots = ItemHover { armor_base_code: Some("lbt".into()), ..Default::default() };
        assert_eq!(rows.kick_damage(&boots, Some(ASSASSIN)), Some((3, 8)));
        assert_eq!(rows.kick_damage(&boots, Some(3)), None);
        assert_eq!(rows.kick_damage(&boots, None), None);
        let kind = |code: &str| rows.filler_kind(&ItemHover { base_code: Some(code.into()), ..Default::default() });
        assert_eq!(
            ["r01", "gsv", "jew", "cm1", "hp1"].map(kind),
            [Some(FillerKind::Rune), Some(FillerKind::Gem), Some(FillerKind::Other), Some(FillerKind::Charm), None]
        );
    }

    /// A Barbarian's Minor Healing Potion reads "Points: 60" (misc.txt 30 times HealthPotionPercent 200).
    #[test]
    fn potion_points_scale_by_the_viewer_class() {
        let types = b"ItemType\tCode\tEquiv1\tEquiv2\nMisc\tmisc\t\t\n";
        let misc = b"code\ttype\ttype2\tstat1\tspelldesc\tspelldescstr\tspelldesccalc\nhp1\thpot\t\thpregen\t2\tItemStats1q\t30\nmp1\tmpot\t\tmanarecovery\t2\tItemStats1q\t20\nrvs\trpot\t\thitpoints\t4\tItemStatsrejuv1\t35\nbox\tques\t\t\t1\tOpenHoradricCube\t\n";
        let mut rows = WeaponRows::parse(b"name\ttype\ttype2\tcode\tspeed\twclass\n", b"code\ttype\ttype2\tmindam\tmaxdam\n", misc, types).unwrap();
        rows.potion_percent = WeaponRows::parse_potion_percent(
            b"class\tHealthPotionPercent\tManaPotionPercent\nAmazon\t150\t150\nSorceress\t100\t200\nBarbarian\t200\t100\nExpansion\t\t\n",
        )
        .unwrap();
        let strings: HashMap<&str, &str> = [("ItemStats1q", "Points: %d"), ("ItemStatsrejuv1", "Heals %d%% Life and Mana"), ("OpenHoradricCube", "Right Click to Open")].into();
        let lookup = |k: &str| strings.get(k).map(|s| s.to_string());
        let line = |code: &str, class: Option<&str>| rows.spell_desc_line(&ItemHover { base_code: Some(code.into()), ..Default::default() }, class, &lookup);
        assert_eq!(line("hp1", Some("Barbarian")).as_deref(), Some("Points: 60"));
        assert_eq!(line("hp1", Some("Amazon")).as_deref(), Some("Points: 45"));
        assert_eq!(line("mp1", Some("Sorceress")).as_deref(), Some("Points: 40"));
        assert_eq!(line("hp1", None), None, "no class yet: no guessed value");
        assert_eq!(line("rvs", None).as_deref(), Some("Heals 35% Life and Mana"));
        assert_eq!(line("box", Some("Barbarian")), None, "spelldesc 1 is unresolved");
    }
}
