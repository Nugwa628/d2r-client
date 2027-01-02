//! Character sheet hover tooltips: the last hovered monster and the figures `d2r_ui::character_tooltips` formats.

use std::collections::HashMap;

use d2r_ui::character_panel::{CharacterSheet, CharacterSheetTooltips, Measured, SkillStats};
use d2r_ui::character_tooltips::{
    self as tips, BestiaryTables, BlockStats, CombatTemplates, Monster, ResistanceTemplates,
};
use d2r_ui::inventory::{Location, body_loc};

use super::tables::Tables;
use super::{HoverField, ItemView, Snapshot};
use crate::monster_view::ActorKey;
use crate::world_pointer::PointerSnapshot;

/// The monster the sheet measures against before any was hovered (the original client's default).
const DEFAULT_CLASS: usize = 19;

const DEXTERITY: u16 = 2;
const TOBLOCK: u16 = 20;
const ARMORCLASS_VS_HTH: u16 = 33;
const PASSIVE_WEAPONBLOCK: u16 = 348;

/// monstats / monlvl and the localized monster names.
#[derive(Debug)]
pub struct CombatMonsters {
    tables: BestiaryTables,
    rows_by_class: Option<HashMap<usize, usize>>,
    names: HashMap<String, String>,
}

impl CombatMonsters {
    pub fn new(monstats: &[u8], monlvl: &[u8], names: HashMap<String, String>) -> Self {
        let tables = tips::monster_tables(monstats, monlvl);
        let stats = &tables.monstats;
        // The Expansion separator is a physical row, but has no monster class.
        // Match the monster catalog's first entry for each declared class.
        let rows_by_class = ["*hcIdx", "hcIdx"].into_iter().find(|&col| stats.has(col)).map(|col| {
            let mut rows = HashMap::new();
            for row in 0..stats.len() {
                if let Ok(id) = stats.get(row, col).trim().parse::<u16>() {
                    rows.entry(usize::from(id)).or_insert(row);
                }
            }
            rows
        });
        Self { tables, rows_by_class, names }
    }

    fn row(&self, class: usize) -> Option<usize> {
        match &self.rows_by_class {
            Some(rows) => rows.get(&class).copied(),
            None => (class < self.tables.monstats.len()).then_some(class),
        }
    }

    fn name(&self, row: usize) -> Option<&str> {
        self.names.get(self.tables.monstats.get(row, "NameStr")).map(String::as_str)
    }

    fn defense_and_attack_rating(&self, row: usize, difficulty: u8, level: i32, expansion: bool) -> (i32, i32) {
        // Offline and ladder games read the monlvl `L-` columns (`d2r_bestiary::stats` module note).
        tips::monster_defense_and_attack_rating(&self.tables, row, difficulty, level, true, expansion)
    }

    fn level(&self, seen: Option<SeenMonster>, row: usize, difficulty: u8) -> i32 {
        seen.and_then(|s| s.level).unwrap_or_else(|| self.tables.base_level(row, usize::from(difficulty)))
    }

    fn monster(&self, seen: Option<SeenMonster>, difficulty: u8, expansion: bool) -> Option<Monster<'_>> {
        let class = seen.map_or(DEFAULT_CLASS, |s| usize::from(s.class));
        let row = self.row(class)?;
        let level = self.level(seen, row, difficulty);
        let (defense, attack_rating) = self.defense_and_attack_rating(row, difficulty, level, expansion);
        Some(Monster { name: self.name(row)?, level, defense, attack_rating })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SeenMonster {
    class: u16,
    /// Server level or the observed area's table level. None uses the monstats level.
    level: Option<i32>,
}

/// The last hovered hostile monster of this game: for the attack rating, and for the defense one that attacks.
#[derive(Debug, Default)]
pub struct SheetMonsters {
    game: Option<u32>,
    target: Option<SeenMonster>,
    attacker: Option<SeenMonster>,
}

fn game(snapshot: &Snapshot) -> Option<u32> {
    snapshot.world_identity.map(|w| w.seed)
}

impl SheetMonsters {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    /// Remember `key` when it is a living hostile monster; NPCs, pets and corpses keep the last one.
    pub fn observe(
        &mut self,
        snapshot: &Snapshot,
        tables: &Tables,
        pointer: Option<&PointerSnapshot>,
        key: Option<ActorKey>,
        native_caps: Option<u32>,
    ) {
        // An ended session's last frames still hover; a same-seed reentry must not inherit them.
        if snapshot.wire.as_deref().is_some_and(|w| w.session_end.is_some()) {
            self.clear();
            return;
        }
        if self.game != game(snapshot) {
            *self = Self { game: game(snapshot), ..Self::default() };
        }
        let (Some(pointer), Some(key), Some(monsters)) = (pointer, key, tables.combat_monsters()) else { return };
        let hostile = pointer.units.iter().any(|u| u.key == key && !u.corpse && !u.pet && !u.interact && !u.allied_pet);
        let Some(&class) = pointer.monster_classes.get(&key).filter(|_| hostile) else { return };
        let Some(row) = monsters.row(usize::from(class)) else { return };
        let stats = &monsters.tables.monstats;
        if stats.int(row, "Align") == 1 || (stats.has("killable") && !stats.flag(row, "killable")) {
            return;
        }
        let level = native_caps
            .and_then(|caps| crate::monster_view::native_hover_status(key, snapshot.wire.as_deref()?, caps))
            .map(|(level, _)| i32::from(level))
            .filter(|&level| level > 0)
            .or_else(|| {
                // Capture the area at hover time. A later area change must not rescale this estimate.
                let d = snapshot.difficulty?;
                if snapshot.expansion != Some(true) || !monsters.tables.uses_area_level(row, d) {
                    return None;
                }
                tables.monster_levels.get(d.checked_sub(1)?)?.get(&snapshot.world_identity?.area).copied()
            });
        let seen = SeenMonster { class, level };
        self.target = Some(seen);
        let difficulty = snapshot.difficulty.unwrap_or(0).min(2) as u8;
        let level = monsters.level(Some(seen), row, difficulty);
        if monsters.defense_and_attack_rating(row, difficulty, level, snapshot.expansion != Some(false)).1 > 0 {
            self.attacker = Some(seen);
        }
    }
}

fn total(snapshot: &Snapshot, stat: u16) -> i32 {
    snapshot.stat_totals.binary_search_by_key(&stat, |&(id, _)| id).map_or(0, |at| snapshot.stat_totals[at].1)
}

fn works(snapshot: &Snapshot, item: &ItemView) -> bool {
    item.hover.broken != Some(true)
        && !matches!(item.hover.durability, HoverField::Value(c) if c.current <= 0 && c.max > 0)
        && !snapshot.item_requirements.as_ref().is_some_and(|r| r.has_unmet(item.id))
}

/// Percent chance to block with the active weapon set: the shield, else two claws with passive weapon block.
fn block_chance(snapshot: &Snapshot, tables: &Tables, level: i32) -> i32 {
    // An empty total list means unknown.
    if snapshot.stat_totals.is_empty() {
        return 0;
    }
    let arms: Vec<&ItemView> = snapshot
        .inventory
        .iter()
        .flat_map(|v| &v.items)
        .filter(|i| matches!(i.location, Location::Equipment(body_loc::RIGHT_ARM | body_loc::LEFT_ARM)) && works(snapshot, i))
        .collect();
    let claw = |item: &&ItemView| {
        let types = item.hover.base_code.as_deref().and_then(|code| tables.item_types(code));
        types.is_some_and(|t| t.iter().any(|t| t == "h2h" || t == "h2h2"))
    };
    let shield = arms.iter().find_map(|i| tables.shields.base_block(&i.hover));
    let block_factor = snapshot.hud.class.and_then(|c| tables.shields.class_block(tables.class_key(c)?));
    let stats = BlockStats {
        has_shield: shield.is_some(),
        // Stat 20 holds the bonuses only: the shield's own block is its armor.txt column.
        to_block: total(snapshot, TOBLOCK).saturating_add(shield.unwrap_or(0)),
        block_factor: block_factor.unwrap_or(0),
        dexterity: total(snapshot, DEXTERITY),
        level,
        expansion: snapshot.expansion != Some(false),
        weapon_block_pct: if arms.len() == 2 && arms.iter().all(claw) { total(snapshot, PASSIVE_WEAPONBLOCK) } else { 0 },
    };
    if stats.has_shield && block_factor.is_none() {
        return 0;
    }
    tips::chance_to_block(stats)
}

/// The owned tooltip texts of one frame.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SheetTips {
    attack_rating: [Option<String>; 2],
    defense: Option<String>,
    resist: [Option<String>; 4],
    base_vitals: [Option<u32>; 3],
}

impl SheetTips {
    pub fn build(
        snapshot: &Snapshot,
        tables: &Tables,
        sheet: &CharacterSheet<'_>,
        seen: &SheetMonsters,
        strings: &HashMap<String, String>,
    ) -> Self {
        let get = |key: &str| strings.get(key).map(String::as_str);
        let templates = CombatTemplates {
            monster_line: get("charmonsterX"),
            average_hit: get("charavghit"),
            to_be_hit: get("charmontohit1X"),
            block_and_to_be_hit: get("charmontohit2X"),
        };
        let mut out = Self {
            base_vitals: [snapshot.hud.max_life, snapshot.hud.max_mana, snapshot.hud.max_stamina],
            ..Self::default()
        };
        let Some(difficulty) = snapshot.difficulty else { return out };
        let expansion = snapshot.expansion != Some(false);
        if let (Some(monsters), Some(level)) = (tables.combat_monsters(), sheet.level.and_then(|l| i32::try_from(l).ok())) {
            let current = seen.game == game(snapshot);
            let d = difficulty.min(2) as u8;
            let target = monsters.monster(seen.target.filter(|_| current), d, expansion);
            let rating = |side: &SkillStats<'_>| match side.rating {
                Measured::One(v) | Measured::Two(v, _) => i32::try_from(v).ok(),
                Measured::Missing => None,
            };
            out.attack_rating = [&sheet.left, &sheet.right]
                .map(|side| tips::attack_rating_tooltip(target, level, rating(side)?, templates));
            // A running sheet hides defense. Keep the standing hit and block figures off it too.
            if let Some(defense) = sheet.defense.filter(|_| !sheet.defense_zero_running) {
                out.defense = tips::defense_tooltip(
                    monsters.monster(seen.attacker.filter(|_| current), d, expansion),
                    level,
                    defense,
                    total(snapshot, ARMORCLASS_VS_HTH),
                    block_chance(snapshot, tables, level),
                    templates,
                );
            }
        }
        if let Some(rule) = tables.resistance_rules().and_then(|r| r.difficulties.get(difficulty)) {
            let penalty = if expansion { rule.penalty } else { rule.penalty_classic };
            let templates = ResistanceTemplates {
                maximum: get("TooltipResistanceMaximum"),
                difficulty_penalty: get("TooltipResistanceDifficultyPenalty"),
                bonus: get("TooltipResistanceBonus"),
            };
            out.resist = snapshot
                .resistance_totals
                .map(|t| tips::resistance_tooltip(t.max_bonus?, penalty, t.resist?, templates));
        }
        out
    }

    pub fn view(&self) -> CharacterSheetTooltips<'_> {
        let [left, right] = &self.attack_rating;
        let [fire, cold, lightning, poison] = &self.resist;
        let [life, mana, stamina] = self.base_vitals;
        CharacterSheetTooltips {
            left_attack_rating: left.as_deref(),
            right_attack_rating: right.as_deref(),
            defense: self.defense.as_deref(),
            fire_resist: fire.as_deref(),
            cold_resist: cold.as_deref(),
            lightning_resist: lightning.as_deref(),
            poison_resist: poison.as_deref(),
            base_max_life: life,
            base_max_mana: mana,
            base_max_stamina: stamina,
        }
    }
}

#[cfg(test)]
#[path = "sheet_tips/tests.rs"]
mod tests;
