//! Ground filter inputs. Keep the resolved label and lists separate from any filter output.
use super::Facts;
use crate::ground_pick::{GroundAmount, GroundItemView};
use crate::live_items::{Holder, LiveItems, Place};
use crate::presentation::{HoverField, HoverQuality, ItemHover};
use d2r_assets::item_catalog::{CatalogFiles, ITEMSTATCOST, ITEMTYPES, ItemTable};
use d2r_game::skills::Tsv;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::OnceLock;

pub fn resolve(items: &LiveItems, item: &GroundItemView) -> Facts {
    let Some(live) = items.get(item.key.id).filter(|live| {
        live.spawn == item.key.spawn
            && live.holder == Holder::World
            && live.code.as_ref().map(|c| c.as_str().trim_end()) == item.code.as_deref()
            && item
                .hover
                .identified
                .is_none_or(|id| live.flags.map(|f| f.identified()) == Some(id))
            && matches!(live.place, Place::Ground { x, y } if [x, y] == item.subtile)
            && items.ground_arrival(live.id) == Some(item.arrival)
    }) else {
        return Facts::default();
    };
    let hover = &item.hover;
    let entry = items.entry(live);
    let mut facts = Facts {
        code: item.code.clone().unwrap_or_default(),
        name: crate::wire::chat_view::strip_colors(item.label.as_deref().unwrap_or_default()),
        rarity: hover.quality.and_then(rarity).map(str::to_owned),
        identified: hover.identified.or_else(|| live.flags.map(|f| f.identified())),
        ethereal: hover.ethereal.or_else(|| live.flags.map(|f| f.ethereal())),
        sockets: sockets(hover, live.flags.map(|f| f.socketed())),
        gold: gold(item.amount),
        defense: visible_defense(hover, item.table),
        types: entry.map(|e| e.type_chain.clone()).unwrap_or_default(),
        ..aliases(hover, item.table, entry.and_then(|e| e.display_name.as_deref()))
    };
    if let Some(tables) = active() {
        tables.append_type_names(&mut facts.types);
        if let Some(entry) = entry {
            if let Some(category) = tables.bases.get(&entry.table).and_then(|b| b.get(&facts.code)) {
                tables.classify(category, &entry.tier_codes, &mut facts);
            }
        }
        if live.flags.is_some_and(|f| f.identified()) {
            facts.stats = visible_stats(hover, &tables.scalar_stats);
        }
    }
    facts
}

// The hover only needs a separate base line for some qualities. For the others
// use the localized catalog name, never a possibly affixed ground label.
fn aliases(hover: &ItemHover, table: Option<ItemTable>, catalog_name: Option<&str>) -> Facts {
    Facts {
        base_name: hover
            .base_name
            .as_deref()
            .or(catalog_name)
            .map(crate::wire::chat_view::strip_colors),
        armor: table.map(|t| t == ItemTable::Armor),
        weapon: table.map(|t| t == ItemTable::Weapons),
        runeword: hover.runeword,
        level: hover.item_level.map(u32::from),
        ..Facts::default()
    }
}

fn rarity(quality: HoverQuality) -> Option<&'static str> {
    Some(match quality {
        HoverQuality::Inferior => "lowQuality",
        HoverQuality::Normal => "normal",
        HoverQuality::Superior => "hiQuality",
        HoverQuality::Magic => "magic",
        HoverQuality::Rare => "rare",
        HoverQuality::Set => "set",
        HoverQuality::Unique => "unique",
        HoverQuality::Crafted | HoverQuality::Tempered | HoverQuality::Other(_) => return None,
    })
}

fn gold(amount: GroundAmount) -> Option<u32> {
    match amount {
        GroundAmount::Gold(n) => Some(n),
        _ => None,
    }
}

fn sockets(hover: &ItemHover, flag: Option<bool>) -> Option<u32> {
    match (hover.socketed.or(flag), hover.sockets) {
        (Some(false), HoverField::Absent | HoverField::Unknown) => Some(0),
        (Some(true), HoverField::Value(s)) if s.total > 0 && s.filled <= s.total => Some(s.total.into()),
        _ => None,
    }
}

// resolve already checked the live identification flag against this hover.
// Reuse the armor card's total. The scalar map only contains individual bonuses.
fn visible_defense(hover: &ItemHover, table: Option<ItemTable>) -> Option<i64> {
    use crate::presentation::tables::shield_tooltip::Shields;
    use d2r_ui::item_tooltip::ItemFacts;

    if table != Some(ItemTable::Armor) || hover.identified != Some(true) {
        return None;
    }
    hover.armor_base_defense?;
    let HoverField::Value(lists) = &hover.stats else { return None };
    if !lists.complete || lists.sets.iter().flat_map(|(_, group)| group)
        .any(|s| matches!(s.id, 16 | 31 | 214 | 215 | 268 | 269))
    {
        return None;
    }
    match (hover.socketed, hover.sockets) {
        (Some(false), HoverField::Absent) => {}
        (Some(true), HoverField::Value(s)) if s.total > 0 && s.filled <= s.total => {
            if s.filled > 0 && !matches!(&hover.socket_properties,
                HoverField::Value(children) if children.len() == usize::from(s.filled))
            {
                return None;
            }
        }
        _ => return None,
    }
    // No class or block lookup. Level-dependent defense stays unknown at this stage.
    let mut card = ItemFacts::default();
    Shields::default().fill_armor_and_shield(hover, None, None, false, &mut card);
    card.defense.filter(|&n| n >= 0)
}

fn visible_stats(hover: &ItemHover, scalar: &HashSet<u16>) -> BTreeMap<u16, i64> {
    let mut result = BTreeMap::new();
    if hover.identified != Some(true) {
        return result;
    }
    let HoverField::Value(lists) = &hover.stats else {
        return result;
    };
    if !lists.complete {
        return result;
    }
    // Use the tooltip's socket projection so absolute updates aren't counted twice.
    // Unknown filled sockets cannot provide a confirmed aggregate.
    let projected = hover.socket_tooltip_stats();
    if projected.is_none()
        && (matches!(hover.sockets, HoverField::Value(s) if s.filled > 0)
            || (hover.socketed == Some(true) && !matches!(hover.sockets, HoverField::Value(_))))
    {
        return result;
    }
    let stats = projected
        .map(|p| p.stats)
        .unwrap_or_else(|| lists.base.iter().chain(&lists.runeword).collect());
    for stat in stats {
        if stat.param == 0 && scalar.contains(&stat.id) {
            *result.entry(stat.id).or_insert(0) += stat.value;
        }
    }
    result
}

struct Category {
    parent: String,
    equipment: Option<bool>,
    quality: bool,
}

#[derive(Default)]
struct Tables {
    type_names: HashMap<String, String>,
    categories: HashMap<String, Category>,
    bases: HashMap<ItemTable, HashMap<String, String>>,
    scalar_stats: HashSet<u16>,
}

fn active() -> Option<&'static Tables> {
    static TABLES: OnceLock<Tables> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    Some(TABLES.get_or_init(|| crate::classic_tables::TableView::current().load_tooltip_tables(files, Tables::load)))
}

/// Pre-warms the loot-filter fact tables once game files are active.
pub(crate) fn prewarm() {
    let _ = active();
}

impl Tables {
    fn load(files: &dyn CatalogFiles) -> Self {
        Self::read(|path| files.read(path).ok().map(|bytes| Tsv::parse(&bytes)))
    }

    fn read(read: impl Fn(&str) -> Option<Tsv>) -> Self {
        let mut out = Self::default();
        // Scalar predicates use save units. A stat with a layer cannot be represented
        // by just its ID, even when a particular record has parameter zero.
        if let Some(t) = read(ITEMSTATCOST).filter(|t| t.has("Save Param Bits")) {
            for row in &t.rows {
                if matches!(t.get(row, "Save Param Bits"), "" | "0")
                    && t.get(row, "descfunc").parse::<u16>().is_ok_and(|n| n > 0)
                    && let Ok(id) = t.get(row, "*ID").parse::<u16>()
                {
                    out.scalar_stats.insert(id);
                }
            }
        }
        let Some(types) = read(ITEMTYPES) else { return out };
        for row in &types.rows {
            let code = types.get(row, "Code");
            let name = types.get(row, "ItemType");
            if !code.is_empty() && !name.is_empty() {
                out.type_names.insert(code.into(), name.into());
            }
        }
        let Some(t) = read("data/global/excel/itemuicategories.txt") else {
            return out;
        };
        for row in &t.rows {
            let category = Category {
                parent: t.get(row, "ParentCategory").into(),
                equipment: match t.get(row, "isEquipment") {
                    "0" => Some(false),
                    "1" => Some(true),
                    _ => None,
                },
                quality: t.get(row, "QualityFilter") == "1",
            };
            out.categories.insert(t.get(row, "Name").into(), category);
        }
        let type_meta: HashMap<&str, (&str, &str, &str)> = types
            .rows
            .iter()
            .map(|r| {
                (
                    types.get(r, "Code"),
                    (
                        types.get(r, "UICategory"),
                        types.get(r, "Equiv1"),
                        types.get(r, "Equiv2"),
                    ),
                )
            })
            .collect();
        // Subtypes such as Crafted Sunder Charm (`csch`, Equiv1 `char`) can leave their own
        // `UICategory` blank and inherit it from their ancestor type row.
        let resolve_type_cat = |start: &str| -> &str {
            let mut stack = vec![start];
            let mut seen = HashSet::new();
            while let Some(code) = stack.pop() {
                if code.is_empty() || !seen.insert(code) {
                    continue;
                }
                let Some(&(cat, eq1, eq2)) = type_meta.get(code) else {
                    continue;
                };
                if !matches!(cat, "" | "Null") {
                    return cat;
                }
                if !eq2.is_empty() {
                    stack.push(eq2);
                }
                if !eq1.is_empty() {
                    stack.push(eq1);
                }
            }
            ""
        };
        for kind in [ItemTable::Armor, ItemTable::Weapons, ItemTable::Misc] {
            let Some(t) = read(kind.path()).filter(|t| t.has("UICatOverride")) else {
                continue;
            };
            let bases = out.bases.entry(kind).or_default();
            for row in &t.rows {
                let key = match t.get(row, "UICatOverride") {
                    "" => resolve_type_cat(t.get(row, "type")),
                    value => value,
                };
                let code = t.get(row, "code");
                if !code.is_empty() && !matches!(key, "" | "Null") {
                    bases.insert(code.into(), key.into());
                }
            }
        }
        out
    }

    fn append_type_names(&self, types: &mut Vec<String>) {
        // Only look up the original chain. A display name can itself be another code.
        for i in 0..types.len() {
            if let Some(name) = self.type_names.get(&types[i])
                && !types.contains(name)
            {
                types.push(name.clone());
            }
        }
    }

    fn classify(&self, key: &str, tiers: &[String; 3], facts: &mut Facts) {
        let Some(category) = self.categories.get(key) else {
            return;
        };
        facts.equipment = category.equipment;
        if category.quality && category.equipment == Some(true) {
            facts.tier = tiers
                .iter()
                .position(|code| code == &facts.code)
                .map(|i| ["normal", "exceptional", "elite"][i].into());
        }
        let mut current = key;
        while !matches!(current, "" | "Null") {
            let Some(row) = self.categories.get(current) else { break };
            if facts.categories.iter().any(|c| c == current) {
                break;
            }
            facts.categories.push(current.into());
            current = &row.parent;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::{HoverSockets, HoverStat, HoverStatLists};

    #[test]
    fn class_aliases_preserve_codes_and_work_without_ui_categories() {
        let tables = Tables::read(|path| {
            (path == ITEMTYPES)
                .then(|| Tsv::parse(b"ItemType\tCode\nSword\tswor\nPerfect Gem\tgem4\nGem\tgem\n\tblank\n"))
        });
        let mut types = ["swor", "gem4", "gem", "unknown", "blank"].map(String::from).to_vec();
        tables.append_type_names(&mut types);
        assert_eq!(
            types,
            ["swor", "gem4", "gem", "unknown", "blank", "Sword", "Perfect Gem", "Gem"]
        );
    }

    #[test]
    fn aliases_keep_unknowns_and_use_the_localized_base_without_color_codes() {
        let mut h = ItemHover::default();
        assert_eq!(aliases(&h, None, None), Facts::default());
        h.item_level = Some(1);
        h.runeword = Some(false);
        let ring = aliases(&h, Some(ItemTable::Misc), Some("\u{ff}c3Ring"));
        assert_eq!(ring.base_name.as_deref(), Some("Ring"));
        assert_eq!((ring.armor, ring.weapon), (Some(false), Some(false)));
        assert_eq!((ring.level, ring.runeword), (Some(1), Some(false)));
        h.base_name = Some("\u{ff}c5Long Sword".into());
        h.runeword = Some(true);
        h.item_level = Some(0);
        let sword = aliases(&h, Some(ItemTable::Weapons), Some("Sword"));
        assert_eq!(sword.base_name.as_deref(), Some("Long Sword"));
        assert_eq!((sword.armor, sword.weapon), (Some(false), Some(true)));
        assert_eq!((sword.level, sword.runeword), (Some(0), Some(true)));
        let armor = aliases(&ItemHover::default(), Some(ItemTable::Armor), None);
        assert_eq!((armor.armor, armor.weapon), (Some(true), Some(false)));
    }

    #[test]
    fn counts_are_never_inferred_from_presence_or_quantity() {
        let mut h = ItemHover::default();
        assert_eq!(sockets(&h, None), None);
        assert_eq!(sockets(&h, Some(true)), None);
        assert_eq!(sockets(&h, Some(false)), Some(0));
        h.socketed = Some(true);
        h.sockets = HoverField::Value(HoverSockets { total: 1, filled: 0 });
        assert_eq!(sockets(&h, None), Some(1));
        h.sockets = HoverField::Value(HoverSockets { total: 4, filled: 1 });
        assert_eq!(sockets(&h, None), Some(4));
        assert_eq!(gold(GroundAmount::Quantity(1)), None);
        assert_eq!(gold(GroundAmount::UnknownGold), None);
        assert_eq!(gold(GroundAmount::Gold(0)), Some(0));
        assert_eq!(gold(GroundAmount::Gold(1)), Some(1));
    }

    #[test]
    fn defense_requires_identified_complete_armor_and_known_modifiers() {
        let stat = |id, value| HoverStat { id, param: 0, value };
        let mut h = ItemHover {
            armor_base_defense: Some(101),
            identified: Some(true),
            socketed: Some(false),
            sockets: HoverField::Absent,
            stats: HoverField::Value(HoverStatLists {
                complete: true,
                base: vec![stat(16, 50)],
                runeword: vec![stat(31, 7)],
                ..Default::default()
            }),
            ..Default::default()
        };
        let defense = |h: &ItemHover| visible_defense(h, Some(ItemTable::Armor));
        assert_eq!(defense(&h), Some(158));
        assert_eq!(visible_defense(&h, Some(ItemTable::Misc)), None);
        for id in [None, Some(false)] {
            h.identified = id;
            assert_eq!(defense(&h), None);
        }
        h.identified = Some(true);
        h.socketed = Some(true);
        h.sockets = HoverField::Value(HoverSockets { total: 1, filled: 1 });
        assert_eq!(defense(&h), None);
        h.socket_properties = HoverField::Value(vec![crate::presentation::HoverSocketProperties {
            id: 8,
            source: crate::presentation::HoverSocketPropertySource::JewelBase,
            stats: vec![stat(31, 2)],
        }]);
        assert_eq!(defense(&h), Some(160));
        for id in [214, 215, 268, 269] {
            if let HoverField::Value(lists) = &mut h.stats {
                lists.base = vec![stat(id, 8)];
            }
            assert_eq!(defense(&h), None);
        }
        if let HoverField::Value(lists) = &mut h.stats {
            lists.base.clear();
            lists.sets.push((0, vec![stat(31, 9)]));
        }
        assert_eq!(defense(&h), None);
        if let HoverField::Value(lists) = &mut h.stats {
            lists.sets.clear();
            lists.complete = false;
        }
        assert_eq!(defense(&h), None);
    }

    #[test]
    fn only_identified_complete_unconditional_scalar_records() {
        let scalar = HashSet::from([0, 1, 2, 3]);
        let stat = |id, value| HoverStat { id, param: 0, value };
        let mut h = ItemHover {
            stats: HoverField::Value(HoverStatLists {
                base: vec![stat(0, 0), stat(1, 3), HoverStat { param: 1, ..stat(2, 7) }, stat(4, 9)],
                runeword: vec![stat(1, -2)],
                sets: vec![(0, vec![stat(3, 5)])],
                complete: true,
            }),
            ..Default::default()
        };
        for identified in [None, Some(false)] {
            h.identified = identified;
            assert!(visible_stats(&h, &scalar).is_empty());
        }
        h.identified = Some(true);
        assert_eq!(visible_stats(&h, &scalar), BTreeMap::from([(0, 0), (1, 1)]));
        h.sockets = HoverField::Value(HoverSockets { total: 1, filled: 1 });
        assert!(visible_stats(&h, &scalar).is_empty());
        h.sockets = HoverField::Absent;
        if let HoverField::Value(lists) = &mut h.stats {
            lists.complete = false;
        }
        assert!(visible_stats(&h, &scalar).is_empty());
    }

    #[test]
    fn installed_columns_control_category_ancestry_overrides_and_tier() {
        let tables = Tables::read(|path| {
            let bytes: &[u8] = match path {
                ITEMTYPES => b"Code\tUICategory\tEquiv1\tEquiv2\nring\trings\t\t\ntpot\tthrow\t\t\nchar\tcharm\tmisc\t\ncsch\t\tchar\t\n",
                ITEMSTATCOST => b"*ID\tdescfunc\tSave Param Bits\n0\t1\t\n1\t0\t\n2\t1\t3\n",
                "data/global/excel/itemuicategories.txt" =>
                    b"Name\tisEquipment\tParentCategory\tQualityFilter\nrings\t1\tacce\t0\nacce\t1\tNull\t0\nthrow\t1\tweap\t1\nweap\t1\tNull\t1\nrunes\t0\tmisc\t0\ncharm\t0\tmisc\t0\nmisc\t0\tNull\t0\n",
                p if p == ItemTable::Misc.path() =>
                    b"code\ttype\tUICatOverride\nrin\tring\t\nr01\tring\trunes\ncs2\tcsch\t\nxxx\tring\tNull\n",
                p if p == ItemTable::Weapons.path() => b"code\ttype\tUICatOverride\ngps\ttpot\t\n",
                _ => return None,
            };
            Some(Tsv::parse(bytes))
        });
        assert_eq!(tables.scalar_stats, HashSet::from([0]));
        let classify = |kind, code: &str| {
            let mut f = Facts {
                code: code.into(),
                ..Default::default()
            };
            tables.classify(
                &tables.bases[&kind][code],
                &["x".into(), "y".into(), code.into()],
                &mut f,
            );
            f
        };
        let ring = classify(ItemTable::Misc, "rin");
        assert_eq!(ring.categories, ["rings", "acce"]);
        assert_eq!(ring.equipment, Some(true));
        assert_eq!(ring.tier, None);
        let rune = classify(ItemTable::Misc, "r01");
        assert_eq!(rune.categories, ["runes", "misc"]);
        assert_eq!(rune.equipment, Some(false));
        let sunder = classify(ItemTable::Misc, "cs2");
        assert_eq!(sunder.categories, ["charm", "misc"]);
        assert_eq!(sunder.equipment, Some(false));
        assert!(!tables.bases[&ItemTable::Misc].contains_key("xxx"));
        let thrown = classify(ItemTable::Weapons, "gps");
        assert_eq!(thrown.categories, ["throw", "weap"]);
        assert_eq!(thrown.tier.as_deref(), Some("elite"));
        assert_eq!(rarity(HoverQuality::Inferior), Some("lowQuality"));
        assert_eq!(rarity(HoverQuality::Superior), Some("hiQuality"));
        assert_eq!(rarity(HoverQuality::Crafted), None);
    }

    #[test]
    fn installed_tables_expose_all_classic_and_d2r_item_codes_as_three_char_ascii() {
        let c = d2r_assets::casc::CascSource::locate()
            .unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let c = std::cell::RefCell::new(c);
        let read = |rel: &str| c.borrow_mut().read_raw(rel).ok().map(|b| Tsv::parse(&b));
        let tables = Tables::read(&read);

        let codes_of = |path: &str| -> Vec<(String, String, String)> {
            let t = read(path).unwrap_or_else(|| panic!("missing {path}"));
            t.rows
                .iter()
                .filter_map(|r| {
                    let code = t.get(r, "code").trim();
                    if code.is_empty() {
                        return None;
                    }
                    Some((
                        code.to_owned(),
                        t.get(r, "name").trim().to_owned(),
                        t.get(r, "type").trim().to_owned(),
                    ))
                })
                .collect()
        };

        let weapons = codes_of(ItemTable::Weapons.path());
        let armor = codes_of(ItemTable::Armor.path());
        let misc = codes_of(ItemTable::Misc.path());

        assert_eq!(weapons.len(), 306, "weapons.txt code count");
        assert!(armor.len() >= 217, "armor.txt code count: {}", armor.len());
        assert!(misc.len() >= 168, "misc.txt code count: {}", misc.len());

        // Every code across weapons/armor/misc must be 3 lowercase ASCII alphanumerics so BH/PlugY/JSON match uniformly.
        for (table, list) in [("weapons", &weapons), ("armor", &armor), ("misc", &misc)] {
            for (code, name, _) in list {
                assert!(
                    code.len() == 3
                        && code
                            .bytes()
                            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()),
                    "{table} unexpected code {code:?} ({name})"
                );
            }
        }

        // Verify key classic 1.14d and D2R 3.4 additions exist in the installed tables.
        let has = |list: &[(String, String, String)], want: &str| list.iter().any(|(c, _, _)| c == want);
        assert!(has(&weapons, "7cr") && has(&weapons, "amf"));
        assert!(has(&armor, "uit") && has(&armor, "wa1") && has(&armor, "waf"));
        assert!(has(&misc, "gld") && has(&misc, "r33") && has(&misc, "cm3") && has(&misc, "cjw") && has(&misc, "xa1") && has(&misc, "ua1") && has(&misc, "um1"));

        // Verify D2R 3.4 category classification through Tables::read (including Equiv1 fallback for cs2).
        assert!(
            tables.bases[&ItemTable::Armor].contains_key("wa1"),
            "wa1 should resolve a UI category"
        );
        assert_eq!(
            tables.bases[&ItemTable::Misc].get("cs2").map(String::as_str),
            Some("charm"),
            "cs2 should inherit charm UI category via csch -> char"
        );
    }
}
