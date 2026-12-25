//! The local player's hireling for the presenter ([`crate::presentation::HirelingView`]), built from what the server
//! published this session and from the installed tables. Owned by player-companions; `presentation::hireling_of`
//! calls [`view`].
//!
//! Legacy inputs, with D2R parity unverified:
//! - `ClientWorld::pets` (`d2_gs::hirelings::PetSession`) tracks assignment, stats and removal.
//!   The hireling is the hireable pet that 0x81 or 0x7A assigns to the local player.
//! - If the pet list has no conflicting assignment or removal, accept a single live hireable monster
//!   with the player's owner GUID in 0xAC. Equipment can be confirmed separately by 0x9D with that monster GUID.
//! - Name: the 0x81 name string id. It is looked up in the installed `data/local/lng/strings/mercenaries.json` by its
//!   numeric `id`, as for runeword names. The installed file has 149
//!   entries with unique ids across installed string files (`merc01` 3411, `merca201` 1019). Text in the client
//!   language (enUS), with the enUS text when a language is missing (the item catalog's rule). Reading the 0x81 id
//!   as this `id` is a HYPOTHESIS.
//! - Equipment: live items whose 0x9D owner is the hireling unit (unit type 1, the hireling GUID) at an equipped
//!   body location 1..=10, except those last marked Unequip. A 0x61 transfer can change item ids
//!   on both sides. The owner's 0x9D Equip and Unequip updates name the hireling as the item owner.
//!   Treat Unequip as removal even if the item still carries its equipped mode.
//!   The items resolve with the inventory's own rules (`LiveItems::resolve_view`). Its notes are not logged here,
//!   because this runs every network loop turn. The character's view (`LiveItems::view`) takes only the local
//!   player's items, so the two sets are disjoint and the window's tooltip chain (character, stash, hireling) reaches
//!   each item once.
//!
//! - Skills ([`HirelingTables::skills`]): the server gives a hireling the `Skill1..6` of its installed `hireling.txt`
//!   row. Packet 0x81 carries the monstats class, name seed and name id. It omits the row id and
//!   hire difficulty. The hireling keeps its row across difficulties, so the seed alone cannot select it.
//!   The row candidates use the hireling's `Class` and the game's `Version` (0 Classic, 100 Expansion). All hire
//!   difficulties remain candidates because the hireling can move to a game at a different difficulty.
//!   For class 271, every installed row has Inner Sight in `Skill1` (skills.txt id 8, required level 1,
//!   skilldesc.txt `HireableIconCel` 0 in 3.3.93847). Publish that first slot once the server confirms the
//!   hireling meets `reqlevel` (legacy skill-initialization rule). For the arrow slots, recover the exact `Exp/Lvl`
//!   from reported level and next-level experience (stat 30). In 3.3.93847 the Fire factors are 100/110/120 and the
//!   Ice factors 105/115/125. Match candidate rows by factor and show the agreed slots whose requirements are met.
//!   Unknown or unmatched factors fall back to the common first slot. Current game difficulty never selects a row.
//!   For other classes the entire ordered skill list must agree across eligible rows. Class 560 (Barbarian 1hs,
//!   Expansion only) gives Frenzy 147, Iron Skin 145, Taunt 137. Class 561 gives Bash 126, Stun 139, Battle Cry 146
//!   in Expansion and Bash, Stun in Classic. Classes 338 and 359 stay empty because their subtypes share a class.
//!   Mapping the table order to the panel's `Skill0..2` order remains a hypothesis.
//! - Party icon ([`HirelingTables::class_icon`]): the installed `pettype.txt` `hireable` row (pet type 7): `micon#`
//!   of the `mclass#` that equals the class, else `baseicon` (data guide `pettype.js`: the DC6 file of the pet's
//!   icon in its party frame). STATIC: 271 rogueicon (base), 338 act2hireableicon, 359 act3hireableicon, 560 and 561
//!   barbhirable_icon. The HD sprites `data/hd/global/ui/hireables/<name>.sprite` are installed for all four names.
//!   Widget: the `HireablesPanel` party frame portrait (installed `hireablespanelhd.json`: an `AbstractImageWidget`
//!   `Template` with `Name`, `Counter` and `Health` and no fixed file, `mercenaryIconTooltipMouseoverDelay`,
//!   commented `testPartyIcons`; tooltip strings `hireiconinfo1` "Drop Potion on Portrait to Heal" and
//!   `hireiconinfo2` "Right Click to Open Inventory (%s)"), not the hireling inventory panel, whose layouts name no
//!   class icon. Use `act2hireableicon` for the Act 2 portrait even though `hireable` has `icontype` 0.
//!   This flag appears to govern only the pet icon rows.
//! - Party frame (`d2r_ui::hireables_panel`): `life_percent` is the last 0x7F life percentage of the tracked
//!   hireling (`100 * life / max life`, sent to the owner for a living
//!   `partysend` pet when it changes), and `party_draw_hp` the installed `pettype.txt` `hireable` `drawhp` (data
//!   guide: "display the Pet's Life bar under the party frame"; STATIC 1). The 0xAC owner rule has no 0x7F
//!   percentage (the session keeps it for tracked pets only).
//!
//! Values (`hirelings::HirelingState`):
//! - level, experience, life (current and maximum), strength, dexterity, damage (one range) and defense as sent;
//! - level bounds from stat 30 and the level calculation.
//!
//! UNRESOLVED (left empty):
//! - resistances: the server sends base values, kept in
//!   `HirelingState::resistances_sent`. The sheet needs complete, per-hireling equipment and state
//!   contributions or an authoritative total for the current live hireling. The monster's 0xAA snapshot
//!   covers sent states. The hireling's separate 0x9D command queue provides no inventory closure marker.
//! - Rogue arrow slots with ambiguous inputs, the skills of classes 338 and 359, and effective ranks. The ordinary
//!   panel receives skill IDs for its icons. The experience-factor and requirement rules still need retail verification.
//! - whether the original panel shows the base values the server sends or totals with items.

use std::collections::HashMap;
use std::sync::OnceLock;

use crate::live_items::{Holder, LiveItems, Place, PANEL_BODY_LOCS};
use crate::presentation::{DeadHirelingStatus, HirelingView, ItemView, Location};
use crate::world::ClientWorld;
use d2_items::items::ItemAction;

/// Installed string file with the hireling names.
pub const MERCENARIES_JSON: &str = "data/local/lng/strings/mercenaries.json";
/// Client language of the names (the item and monster catalogs use the same).
const LANGUAGE: &str = "enUS";
const FALLBACK_LANGUAGE: &str = "enUS";
/// Unit type of a monster (0x9D owner of a hireling item).
const UNIT_MONSTER: u8 = 1;

/// Numeric string `id` -> text in `language` (enUS when that language is missing) of an installed string file.
pub fn names_of(json: &str, language: &str) -> Result<HashMap<u32, String>, String> {
    let value: serde_json::Value = serde_json::from_str(json.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let entries = value.as_array().ok_or("not a string array")?;
    let mut names = HashMap::new();
    for entry in entries {
        let Some(id) = entry.get("id").and_then(|v| v.as_u64()).and_then(|v| u32::try_from(v).ok()) else { continue };
        let Some(text) = entry.get(language).or_else(|| entry.get(FALLBACK_LANGUAGE)).and_then(|v| v.as_str()) else { continue };
        names.entry(id).or_insert_with(|| text.to_owned());
    }
    Ok(names)
}

/// The installed hireling names, read once the game files are open; None before that.
fn installed_names() -> Option<&'static HashMap<u32, String>> {
    static NAMES: OnceLock<Option<HashMap<u32, String>>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    NAMES
        .get_or_init(|| {
            let read = files.read(MERCENARIES_JSON).map_err(|e| e.to_string());
            match read.and_then(|bytes| names_of(&String::from_utf8_lossy(&bytes), LANGUAGE)) {
                Ok(names) => Some(names),
                Err(e) => {
                    eprintln!("d2r-client: hireling names not read ({MERCENARIES_JSON}: {e}); the name stays empty");
                    None
                }
            }
        })
        .as_ref()
}

/// Installed hireling table (the skills of each row).
pub const HIRELING_TXT: &str = "data/global/excel/hireling.txt";
/// Installed skill table (`skill` name -> `*Id`).
pub const SKILLS_TXT: &str = "data/global/excel/skills.txt";
/// Installed pet type table (party frame icons).
pub const PETTYPE_TXT: &str = "data/global/excel/pettype.txt";
/// `pet type` of the hireling's row (row 7, the pet type 0x81 sends).
const HIREABLE: &str = "hireable";
/// hireling.txt `Version` of the Expansion rows (installed data guide: 0 Classic, 100 Expansion).
const VERSION_EXPANSION: u32 = 100;
const ROGUE_SCOUT: u32 = 271;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LevelledSkill {
    id: u16,
    required_level: u32,
}

#[derive(Debug)]
struct SkillRow {
    class: u32,
    version: u32,
    experience_factor: Option<u32>,
    display: [Option<LevelledSkill>; 3],
    skills: Option<Vec<u16>>,
}

/// What the installed tables resolve from a hireling's published identifiers (module note).
#[derive(Debug, Default)]
pub struct HirelingTables {
    /// hireling.txt rows: `Class`, `Version` and the skills.txt ids of `Skill1..6` in column order (None: a name
    /// that is not in skills.txt).
    rows: Vec<SkillRow>,
    /// pettype.txt `hireable` `baseicon`.
    base_icon: Option<String>,
    /// pettype.txt `hireable` (`mclass#`, `micon#`).
    class_icons: Vec<(u32, String)>,
    /// pettype.txt `hireable` `drawhp` (None: no row or no column).
    draw_hp: Option<bool>,
}

impl HirelingTables {
    pub fn parse(hireling: &str, skills: &str, pettype: &str) -> Result<Self, String> {
        let skills = Tsv::parse(skills);
        let (Some(name), Some(id)) = (skills.col("skill"), skills.col("*Id")) else {
            return Err(format!("{SKILLS_TXT}: no `skill` / `*Id` column"));
        };
        let required = skills.col("reqlevel");
        let ids: HashMap<&str, (u16, Option<u32>)> = skills
            .rows
            .iter()
            .filter_map(|r| {
                let level = required.and_then(|col| cell(r, col).parse().ok());
                Some((cell(r, name), (cell(r, id).parse().ok()?, level)))
            })
            .filter(|(n, _)| !n.is_empty())
            .collect();

        let hireling = Tsv::parse(hireling);
        let (Some(class), Some(version)) = (hireling.col("Class"), hireling.col("Version")) else {
            return Err(format!("{HIRELING_TXT}: no `Class` / `Version` column"));
        };
        let skill_cols: Vec<usize> = (1..=6).filter_map(|i| hireling.col(&format!("Skill{i}"))).collect();
        if skill_cols.is_empty() {
            return Err(format!("{HIRELING_TXT}: no `Skill#` column"));
        }
        let experience = hireling.col("Exp/Lvl");
        let display_cols: [Option<usize>; 3] = std::array::from_fn(|i| hireling.col(&format!("Skill{}", i + 1)));
        let rows: Vec<SkillRow> = hireling
            .rows
            .iter()
            .filter_map(|r| {
                let (class, version) = (cell(r, class).parse().ok()?, cell(r, version).parse().ok()?);
                let names = skill_cols.iter().map(|&c| cell(r, c)).filter(|n| !n.is_empty());
                let skills = names.map(|n| ids.get(n).map(|(id, _)| *id)).collect();
                let display = display_cols.map(|col| {
                    let &(id, required_level) = ids.get(cell(r, col?))?;
                    Some(LevelledSkill { id, required_level: required_level? })
                });
                let experience_factor = experience.and_then(|col| cell(r, col).parse().ok()).filter(|&n| n > 0);
                Some(SkillRow { class, version, experience_factor, display, skills })
            })
            .collect();

        let pets = Tsv::parse(pettype);
        let Some(kind) = pets.col("pet type") else { return Err(format!("{PETTYPE_TXT}: no `pet type` column")) };
        let row = pets.rows.iter().find(|r| cell(r, kind) == HIREABLE);
        let text = |r: &[&str], col: Option<usize>| col.map(|c| cell(r, c)).filter(|v| !v.is_empty()).map(str::to_owned);
        let base_icon = row.and_then(|r| text(r, pets.col("baseicon")));
        let class_icons: Vec<(u32, String)> = row
            .map(|r| {
                (1..=4)
                    .filter_map(|i| {
                        let class = text(r, pets.col(&format!("mclass{i}")))?.parse().ok()?;
                        Some((class, text(r, pets.col(&format!("micon{i}")))?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        // A boolean column (data guide): 1 shows the bar, 0 or empty hides it.
        let draw_hp = row.zip(pets.col("drawhp")).map(|(r, c)| cell(r, c) == "1");
        Ok(Self { rows, base_icon, class_icons, draw_hp })
    }

    /// The skills.txt ids every installed row of `class` gives (only rows of the game's `Version` when `expansion` is
    /// known); None: no row, rows that differ, or a skill name that does not resolve.
    pub fn skills(&self, class: u32, expansion: Option<bool>) -> Option<&[u16]> {
        let mut found: Option<&[u16]> = None;
        for row in self.skill_rows(class, expansion) {
            let skills = row.skills.as_deref()?;
            match found {
                Some(f) if f != skills => return None,
                _ => found = Some(skills),
            }
        }
        found
    }

    fn skill_rows(&self, class: u32, expansion: Option<bool>) -> impl Iterator<Item = &SkillRow> + Clone {
        self.rows.iter().filter(move |row| {
            row.class == class && expansion.is_none_or(|e| (row.version == VERSION_EXPANSION) == e)
        })
    }

    /// Skills whose icon slots can be assigned from the published state.
    pub fn display_skills(
        &self,
        class: u32,
        expansion: Option<bool>,
        level: Option<u32>,
        experience_factor: Option<u32>,
    ) -> Vec<u16> {
        if class != ROGUE_SCOUT {
            return self.skills(class, expansion).unwrap_or_default().to_vec();
        }

        let Some(level) = level else { return Vec::new() };
        let rows = self.skill_rows(class, expansion);
        let factor = experience_factor.filter(|&factor| {
            rows.clone().all(|row| row.experience_factor.is_some())
                && rows.clone().any(|row| row.experience_factor == Some(factor))
        });
        let mut rows = rows.filter(|row| factor.is_none_or(|factor| row.experience_factor == Some(factor)));
        let Some(first) = rows.next() else { return Vec::new() };
        let mut slots = first.display;
        for row in rows {
            for (slot, candidate) in slots.iter_mut().zip(row.display) {
                if *slot != candidate {
                    *slot = None;
                }
            }
        }
        // The presenter consumes consecutive icons. An empty slot cannot shift the next skill left.
        slots.into_iter()
            .take_while(|slot| slot.is_some_and(|skill| level >= skill.required_level))
            .flatten()
            .map(|skill| skill.id)
            .collect()
    }

    /// The party icon name of a hireling of `class`: the `hireable` row's `micon#` for its `mclass#`, else `baseicon`.
    pub fn class_icon(&self, class: u32) -> Option<&str> {
        self.class_icons.iter().find(|(c, _)| *c == class).map(|(_, icon)| icon.as_str()).or(self.base_icon.as_deref())
    }

    /// pettype.txt `hireable` `drawhp`: the hireling's party frame shows a life bar (None: not read).
    pub fn draw_hp(&self) -> Option<bool> {
        self.draw_hp
    }

    /// The published skills and icon of `class` (empty / None where nothing is resolved).
    fn of_class(
        tables: Option<&Self>,
        class: u32,
        expansion: Option<bool>,
        level: Option<u32>,
        experience_factor: Option<u32>,
    ) -> (Vec<u16>, Option<String>) {
        let Some(t) = tables else { return (Vec::new(), None) };
        let skills = t.display_skills(class, expansion, level, experience_factor);
        (skills, t.class_icon(class).map(str::to_owned))
    }
}

/// Header-named columns of an installed tab-separated table (BOM and CRLF tolerated).
struct Tsv<'a> {
    header: Vec<&'a str>,
    rows: Vec<Vec<&'a str>>,
}

impl<'a> Tsv<'a> {
    fn parse(text: &'a str) -> Self {
        let mut lines = text.trim_start_matches('\u{feff}').lines();
        let header = lines.next().unwrap_or("").split('\t').map(str::trim).collect();
        let rows = lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').collect()).collect();
        Self { header, rows }
    }

    fn col(&self, name: &str) -> Option<usize> {
        self.header.iter().position(|h| *h == name)
    }
}

fn cell<'a>(row: &[&'a str], col: usize) -> &'a str {
    row.get(col).copied().unwrap_or("").trim()
}

/// The installed hireling tables, read once the game files are open; None before that.
fn installed_tables() -> Option<&'static HirelingTables> {
    static TABLES: OnceLock<Option<HirelingTables>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    TABLES
        .get_or_init(|| {
            let text = |rel: &str| {
                files.read(rel).map(|b| String::from_utf8_lossy(&b).into_owned()).map_err(|e| format!("{rel}: {e}"))
            };
            let read = match (text(HIRELING_TXT), text(SKILLS_TXT), text(PETTYPE_TXT)) {
                (Ok(h), Ok(s), Ok(p)) => HirelingTables::parse(&h, &s, &p),
                (Err(e), ..) | (_, Err(e), _) | (.., Err(e)) => Err(e),
            };
            read.map_err(|e| eprintln!("d2r-client: hireling tables not read ({e}); skills and icon stay empty")).ok()
        })
        .as_ref()
}

/// Pre-warms the hireling name and skill tables once game files are active.
pub(crate) fn prewarm() {
    let _ = installed_names();
    let _ = installed_tables();
}

/// The local player's hireling with every value the session confirms (module note); None: no hireling known.
/// `expansion`: the game's Expansion flag as the server confirmed it at join (None: not confirmed).
pub fn view(world: &ClientWorld, expansion: Option<bool>) -> Option<HirelingView> {
    view_with_difficulty(world, expansion, None)
}

/// [`view`] with confirmed game difficulty so equipped hireling items contribute
/// boosted Max Life, Strength, Dexterity, and the 4 Resistances (with difficulty penalty & caps).
pub(crate) fn view_with_difficulty(world: &ClientWorld, expansion: Option<bool>, difficulty: Option<usize>) -> Option<HirelingView> {
    let hireling = view_with_opts(world, installed_names(), installed_tables(), expansion, difficulty);
    static TRACE: OnceLock<bool> = OnceLock::new();
    if *TRACE.get_or_init(|| std::env::var_os("D2R_CLIENT_HIRELING_PLACEMENT").is_some_and(|v| v == "1")) {
        trace_placement(world, hireling.as_ref());
    }
    hireling
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct PlacementSample {
    player: u32,
    pet: u32,
    class: u32,
    source: &'static str,
    placement: Option<(u32, d2_gs::d2gs::Position)>,
}

impl PlacementSample {
    fn read(world: &ClientWorld, hireling: &HirelingView) -> Option<Self> {
        use d2_gs::monsters::ServerUnitId;

        let player = world.player_id?;
        let pet = hireling.unit;
        let class = hireling.monster_class?;
        let source = if world.pets.local_hireling(player).is_some() { "pet_list" } else { "monster_owner" };
        // The pet list has no generation. A fresh same-ID, same-class monster can replace
        // the listed pet. Join only when this generation itself names the local owner.
        let placement = world.monsters.get(ServerUnitId(pet))
            .filter(|unit| unit.alive() && u32::from(unit.class.class.0) == class)
            .filter(|unit| unit.unique_info().and_then(|info| info.hireling_owner) == Some(ServerUnitId(player)))
            .map(|unit| (unit.spawn, unit.position));
        Some(Self { player, pet, class, source, placement })
    }
}

fn trace_placement(world: &ClientWorld, hireling: Option<&HirelingView>) {
    // The connected session owns its network thread. Keep only the last sampled tuple.
    thread_local! {
        static LAST: std::cell::Cell<Option<PlacementSample>> = const { std::cell::Cell::new(None) };
    }
    let sample = hireling.and_then(|h| PlacementSample::read(world, h));
    if LAST.replace(sample) == sample {
        return;
    }
    let Some(PlacementSample { player, pet, class, source, placement }) = sample else {
        eprintln!("hireling placement state=no_selected_hireling");
        return;
    };
    match placement {
        Some((generation, pos)) => eprintln!(
            "hireling placement source={source} owner={player} type=1 id={pet} class={class} generation={generation} pos={},{}",
            pos.x, pos.y,
        ),
        None => eprintln!("hireling placement source={source} owner={player} type=1 id={pet} class={class} placement=unconfirmed"),
    }
}

pub fn view_with(
    world: &ClientWorld,
    names: Option<&HashMap<u32, String>>,
    tables: Option<&HirelingTables>,
    expansion: Option<bool>,
) -> Option<HirelingView> {
    view_with_opts(world, names, tables, expansion, None)
}

fn view_with_opts(
    world: &ClientWorld,
    names: Option<&HashMap<u32, String>>,
    tables: Option<&HirelingTables>,
    expansion: Option<bool>,
    difficulty: Option<usize>,
) -> Option<HirelingView> {
    let player = world.player_id?;
    let Some(h) = world.pets.local_hireling(player) else { return owner_rule(world, player, tables, expansion) };
    let unit = h.entry.pet;
    let class = u32::from(h.entry.monster_class);
    let level = h.level();
    let (skills, class_icon) = HirelingTables::of_class(tables, class, expansion, level, h.experience_factor());
    let base_life = h.life();
    let base_str = h.strength();
    let base_dex = h.dexterity();
    let (boosted_max_life, boosted_str, boosted_dex, resistances) = if difficulty.is_some() {
        world.resistance.hireling_stats(
            &world.items,
            unit,
            level,
            h.stat(7),
            base_str,
            base_dex,
            h.resistances_sent(),
            difficulty,
            expansion,
        )
    } else {
        (None, None, None, [None; 4])
    };
    let max_life = boosted_max_life.or(base_life[1]);
    // Keep current life synchronized with server 0x7F life percentage updates (combat damage and Shift+1..4 healing)
    // once both maximum life and a percentage are confirmed; otherwise keep the server-sent stat 6 value.
    let current_life = match (max_life, h.life_percent) {
        (Some(_), Some(0)) => Some(0),
        (Some(max), Some(pct)) if max > 0 => Some(((u64::from(max) * u64::from(pct.min(100))) / 100).max(1) as u32),
        _ => base_life[0],
    };
    Some(HirelingView {
        unit,
        monster_class: Some(class),
        name: h.entry.name.and_then(|(_, id)| names?.get(&id).cloned()),
        level,
        experience: h.experience(),
        level_bounds: h.level_bounds(),
        life: [current_life, max_life],
        strength: boosted_str.or(base_str),
        dexterity: boosted_dex.or(base_dex),
        damage: h.damage().into_iter().collect(),
        defense: h.defense(),
        resistances,
        skills,
        class_icon,
        life_percent: h.life_percent,
        party_draw_hp: tables.and_then(HirelingTables::draw_hp),
        poisoned: false,
        equipment: equipment_of(&world.items, unit),
    })
}

/// Applies confirmed server `STATE_POISON` (row 2) on the hireling monster unit (`unit_type = 1`).
pub fn apply_poison(view: &mut Option<HirelingView>, unit_states: &[((u8, u32), Vec<u16>)]) {
    if let Some(v) = view.as_mut() {
        v.poisoned = crate::ui::pets::unit_poisoned(unit_states, UNIT_MONSTER, v.unit);
    }
}

/// Returns the dead-mercenary status when the server has reported a `0x9B` death quote (`name_string != 0xFFFF`)
/// and no living local hireling is present (awaiting resurrection at a town mercenary NPC).
pub fn dead_status(world: &ClientWorld) -> Option<DeadHirelingStatus> {
    dead_status_with(world, installed_names())
}

pub fn dead_status_with(world: &ClientWorld, names: Option<&HashMap<u32, String>>) -> Option<DeadHirelingStatus> {
    if let Some(player) = world.player_id
        && world.pets.local_hireling(player).is_some()
    {
        return None;
    }
    let death = world.pets.last_death().filter(|d| d.name_string != 0xFFFF)?;
    Some(DeadHirelingStatus {
        name: names.and_then(|map| map.get(&u32::from(death.name_string)).cloned()),
        revive_cost: death.revive_cost,
    })
}

/// The 0xAC owner rule (module note): the one eligible live unit naming `player` as hireling owner, with
/// table-backed class facts and items independently confirmed for that unit.
fn owner_rule(world: &ClientWorld, player: u32, tables: Option<&HirelingTables>, expansion: Option<bool>) -> Option<HirelingView> {
    use crate::monsters::MonsterInstance;
    use d2_gs::monsters::ServerUnitId;
    let owner = Some(ServerUnitId(player));
    let mut mine = world
        .monsters
        .units()
        .filter(|u| u.alive())
        .filter(|u| matches!(&u.instance, MonsterInstance::Special { info, .. } if info.hireling_owner == owner))
        .filter(|u| world.pets.allows_hireling_owner_fallback(player, u.id.0));
    let unit = mine.next()?;
    if mine.next().is_some() {
        return None;
    }
    let class = u32::from(unit.class.class.0);
    let (skills, class_icon) = HirelingTables::of_class(tables, class, expansion, None, None);
    let party_draw_hp = tables.and_then(HirelingTables::draw_hp);
    Some(HirelingView {
        unit: unit.id.0,
        monster_class: Some(class),
        skills,
        class_icon,
        party_draw_hp,
        equipment: equipment_of(&world.items, unit.id.0),
        ..HirelingView::default()
    })
}

/// The hireling unit's equipped items (0x9D owner = the unit), id order, resolved like the inventory's.
fn equipment_of(items: &LiveItems, unit: u32) -> Vec<ItemView> {
    let holder = Holder::Unit { unit_type: UNIT_MONSTER, unit_id: unit };
    let mut equipped: Vec<(u32, u8)> = items
        .items()
        .filter(|i| i.holder == holder)
        // Unequip from the hireling removes the item from its inventory (see the module doc).
        .filter(|i| i.last_action != ItemAction::Unequip)
        .filter_map(|i| match i.place {
            Place::Equipped(b) if PANEL_BODY_LOCS.contains(&b) => Some((i.id, b)),
            _ => None,
        })
        .collect();
    equipped.sort_unstable();
    let mut notes = Vec::new();
    equipped
        .into_iter()
        .filter_map(|(id, b)| items.resolve_view(items.get(id)?, Location::Equipment(b), &mut notes))
        .collect()
}

/// item 6: the right- and left-arm item codes (wire body locations 4 and 5) each monster unit wears,
/// by unit id. Only hirelings receive 0x9D items with a monster owner. The renderer draws the item's HD unit in the
/// hand (`d2r_render::map_cows::held_item`). HYPOTHESIS: D2R draws a hireling's equipped item models.
pub fn held_codes(items: &LiveItems) -> std::collections::BTreeMap<u32, [Option<String>; 2]> {
    let mut out: std::collections::BTreeMap<u32, [Option<String>; 2]> = std::collections::BTreeMap::new();
    for i in items.items() {
        let Holder::Unit { unit_type: UNIT_MONSTER, unit_id } = i.holder else { continue };
        if i.last_action == ItemAction::Unequip {
            continue;
        }
        let hand = match i.place {
            Place::Equipped(4) => 0,
            Place::Equipped(5) => 1,
            _ => continue,
        };
        if let Some(code) = i.code.as_ref().map(|c| c.as_str().trim().to_owned()).filter(|c| !c.is_empty()) {
            out.entry(unit_id).or_default()[hand] = Some(code);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    //! Synthetic 1.14d frames and a string file in the installed format (BOM, `id`,
    //! `Key`, language columns). No game data.
    use super::*;
    use d2_gs::d2gs::{Position, WorldEvent};
    use d2_gs::hirelings::PetPacket;

    const NAMES: &str = "\u{feff}[{\"id\": 1019, \"Key\": \"merca201\", \"enUS\": \"Authored A\", \"deDE\": \"Autor A\"},\
        {\"id\": 3411, \"Key\": \"merc01\", \"enUS\": \"Authored B\"}, {\"Key\": \"no id\", \"enUS\": \"x\"}]";

    fn joined(player: u32) -> ClientWorld {
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned { id: player, class: 1, name: b"Sage".to_vec(), position: Position { x: 10, y: 10 } });
        world
    }

    fn pet(frame: &[u8]) -> WorldEvent {
        WorldEvent::Pet(PetPacket::parse(frame).expect("authored frame"))
    }

    fn assign(owner: u32, pet: u32, class: u16, name: u32) -> Vec<u8> {
        let mut f = vec![0x81, 7];
        f.extend(class.to_le_bytes());
        f.extend(owner.to_le_bytes());
        f.extend(pet.to_le_bytes());
        f.extend(9u32.to_le_bytes());
        f.extend(name.to_le_bytes());
        f
    }

    fn set(unit: u32, stat: u8, value: u16) -> Vec<u8> {
        let mut f = vec![0x9F, stat];
        f.extend(unit.to_le_bytes());
        f.extend(value.to_le_bytes());
        f
    }

    #[test]
    fn names_read_by_numeric_id_in_the_client_language() {
        let en = names_of(NAMES, "enUS").unwrap();
        assert_eq!(en.get(&1019).map(String::as_str), Some("Authored A"));
        assert_eq!(en.len(), 2, "an entry without id is skipped");
        let de = names_of(NAMES, "deDE").unwrap();
        assert_eq!((de[&1019].as_str(), de[&3411].as_str()), ("Autor A", "Authored B"), "enUS when the language is missing");
        assert!(names_of("{}", "enUS").is_err());
    }

    #[test]
    fn the_view_carries_published_values_and_leaves_the_rest_empty() {
        let names = names_of(NAMES, "enUS").unwrap();
        let mut world = joined(0x102);
        assert!(view_with(&world, Some(&names), None, None).is_none(), "no hireling published");
        world.apply(&pet(&assign(0x203, 0x50, 271, 3411))); // another player's
        assert!(view_with(&world, Some(&names), None, None).is_none());
        world.apply(&pet(&assign(0x102, 0x1A2B, 338, 1019)));
        for (stat, value) in [(12u8, 3u16), (13, 3600), (30, 8000), (0, 35), (2, 45), (21, 4), (22, 9), (31, 300), (39, 20)] {
            world.apply(&pet(&set(0x1A2B, stat, value)));
        }
        world.apply(&pet(&set(0x1A2B, 7, 160 << 8)));
        let v = view_with(&world, Some(&names), None, None).expect("hireling");
        assert_eq!((v.unit, v.monster_class, v.name.as_deref()), (0x1A2B, Some(338), Some("Authored A")));
        assert_eq!((v.level, v.experience, v.level_bounds), (Some(3), Some(3600), Some([3600, 8000])));
        assert_eq!(v.life, [None, Some(160)], "current life not sent: unknown");
        assert_eq!((v.strength, v.dexterity, v.damage.clone(), v.defense), (Some(35), Some(45), vec![[4, 9]], Some(300)));
        assert_eq!(v.resistances, [None; 4], "display rule UNRESOLVED");
        assert!(v.skills.is_empty() && v.equipment.is_empty());
        assert!(view_with(&world, None, None, None).unwrap().name.is_none(), "no installed names: no name");
    }

    #[test]
    fn removal_and_a_new_session_drop_the_hireling() {
        let mut world = joined(0x102);
        world.apply(&pet(&assign(0x102, 0x1A2B, 359, 1019)));
        assert!(view_with(&world, None, None, None).is_some());
        let mut removal = vec![0x7A, 0, 0, 0, 0, 0, 0, 0, 0];
        removal.extend(0x1A2Bu32.to_le_bytes());
        world.apply(&pet(&removal));
        assert!(view_with(&world, None, None, None).is_none(), "0x7A add 0 removes it");
        world.apply(&pet(&assign(0x102, 0x1A2B, 359, 1019)));
        assert!(view_with(&world, None, None, None).is_some(), "resurrection assigns it again");
        // One ClientWorld per game session: the next game starts without a hireling.
        let world = joined(0x102);
        assert!(view_with(&world, None, None, None).is_none());
    }

    // Skills and party icon: AUTHORED tables in the installed column names (a column subset, CRLF and a BOM like the
    // installed files). The rows copy the installed facts the module note lists (Class, Version, skill names and ids,
    // the `hireable` icon columns); no game data is read.
    mod tables {
        use super::{assign, joined, pet, set};
        use crate::hireling_feed::{view_with, HirelingTables};

        const HIRELING: &str = "\u{feff}Hireling\t*SubType\tVersion\tId\tClass\tAct\tDifficulty\tLevel\tExp/Lvl\tSkill1\tSkill2\tSkill3\r\n\
            Rogue Scout\tFire - Normal\t0\t0\t271\t1\t1\t3\t100\tInner Sight\tFire Arrow\t\r\n\
            Rogue Scout\tIce - Normal\t0\t1\t271\t1\t1\t3\t105\tInner Sight\tCold Arrow\t\r\n\
            Rogue Scout\tIce - Nightmare\t0\t3\t271\t1\t2\t25\t115\tInner Sight\tCold Arrow\t\r\n\
            Rogue Scout\tFire - Hell\t0\t4\t271\t1\t3\t49\t120\tInner Sight\tFire Arrow\t\r\n\
            Rogue Scout\tFire\t100\t0\t271\t1\t1\t3\t100\tInner Sight\tFire Arrow\tExploding Arrow\r\n\
            Rogue Scout\tIce - Nightmare\t100\t3\t271\t1\t2\t36\t115\tInner Sight\tCold Arrow\tFreezing Arrow\r\n\
            Rogue Scout\tFire - Hell\t100\t4\t271\t1\t3\t67\t120\tInner Sight\tFire Arrow\tExploding Arrow\r\n\
            Rogue Scout\tIce\t100\t1\t271\t1\t1\t3\t105\tInner Sight\tCold Arrow\tFreezing Arrow\r\n\
            Barbarian\t2hs-Normal\t0\t24\t561\t5\t1\t28\t\tBash\tStun\t\r\n\
            Barbarian\t2hs-Normal\t100\t24\t561\t5\t1\t28\t\tBash\tStun\tBattle Cry\r\n\
            Barbarian\t2hs-Hell\t100\t29\t561\t5\t3\t80\t\tBash\tStun\tBattle Cry\r\n\
            Barbarian\t1hs-Normal\t100\t36\t560\t5\t1\t28\t\tFrenzy\tIron Skin\tTaunt\r\n\
            Barbarian\t1hs-Hell\t100\t38\t560\t5\t3\t80\t\tFrenzy\tIron Skin\tTaunt\r\n\
            Authored\tunknown skill\t100\t90\t900\t1\t1\t1\t\tNo Such Skill\t\t\r\n";
        const SKILLS: &str = "skill\t*Id\treqlevel\r\nInner Sight\t8\t1\r\nFire Arrow\t7\t1\r\nCold Arrow\t11\t6\r\nExploding Arrow\t16\t12\r\n\
            Freezing Arrow\t31\t30\r\nBash\t126\r\nTaunt\t137\r\nStun\t139\r\nIron Skin\t145\r\nBattle Cry\t146\r\nFrenzy\t147\r\n";
        const PETTYPE: &str = "pet type\tdrawhp\ticontype\tbaseicon\tmclass1\tmicon1\tmclass2\tmicon2\tmclass3\tmicon3\tmclass4\tmicon4\r\n\
            golem\t1\t1\tearthgolumicon\t290\tbloodgolumicon\t291\tmetalgolumicon\t292\tfiregolumicon\t\t\r\n\
            hireable\t1\t\trogueicon\t338\tact2hireableicon\t359\tact3hireableicon\t561\tbarbhirable_icon\t560\tbarbhirable_icon\r\n";

        fn tables() -> HirelingTables {
            HirelingTables::parse(HIRELING, SKILLS, PETTYPE).expect("authored tables")
        }

        #[test]
        fn skills_resolve_only_where_every_row_of_the_class_agrees() {
            let t = tables();
            let one_hand: &[u16] = &[147, 145, 137];
            for expansion in [Some(true), None] {
                assert_eq!(t.skills(560, expansion), Some(one_hand), "1hs: one skill list in every row");
            }
            assert_eq!(t.skills(560, Some(false)), None, "no Classic row");
            assert_eq!(t.skills(561, Some(true)), Some(&[126u16, 139, 146][..]));
            assert_eq!(t.skills(561, Some(false)), Some(&[126u16, 139][..]));
            assert_eq!(t.skills(561, None), None, "the Versions differ and the game's is not confirmed");
            assert_eq!(t.skills(271, Some(true)), None, "the subtypes share the class: the row is not sent");
            assert_eq!(t.skills(900, Some(true)), None, "a skill name that is not in skills.txt");
            assert_eq!(t.skills(338, Some(true)), None, "no row");
        }

        #[test]
        fn the_rogue_view_waits_for_level_then_shows_only_the_agreed_first_skill() {
            let t = tables();
            let mut world = joined(0x102);
            world.apply(&pet(&assign(0x102, 0x1A2B, 271, 3411)));
            for expansion in [Some(false), Some(true), None] {
                assert!(view_with(&world, None, Some(&t), expansion).unwrap().skills.is_empty());
            }

            for level in [0, 3, 25, 49, 67] {
                world.apply(&pet(&set(0x1A2B, 12, level)));
                for expansion in [Some(false), Some(true), None] {
                    let view = view_with(&world, None, Some(&t), expansion).unwrap();
                    assert_eq!(view.level, Some(u32::from(level)));
                    let expected: &[u16] = if level == 0 { &[] } else { &[8] };
                    assert_eq!(view.skills.as_slice(), expected);
                    assert_eq!(view.class_icon.as_deref(), Some("rogueicon"));
                }
            }

            // A later skill must never be shifted into the first display slot.
            let missing_first = HIRELING.replacen("\t3\t49\t120\tInner Sight\tFire Arrow", "\t3\t49\t120\t\tFire Arrow", 1);
            let t = HirelingTables::parse(&missing_first, SKILLS, PETTYPE).unwrap();
            assert!(t.display_skills(271, Some(false), Some(30), None).is_empty());
            assert_eq!(t.display_skills(271, Some(true), Some(30), None), [8]);
        }

        #[test]
        fn the_rogue_arrows_use_exact_server_experience_and_level_requirements() {
            let t = tables();
            let mut world = joined(0x102);
            let unit = 0x1A2B_u32;
            world.apply(&pet(&assign(0x102, unit, 271, 3411)));
            let next_experience = |value: u32| {
                let mut frame = vec![0xA0, 30];
                frame.extend_from_slice(&unit.to_le_bytes());
                frame.extend_from_slice(&value.to_le_bytes());
                pet(&frame)
            };
            let current = |world: &crate::world::ClientWorld, expansion| {
                view_with(world, None, Some(&t), expansion).unwrap().skills
            };
            let update = |world: &mut crate::world::ClientWorld, level: u16, factor: u32| {
                world.apply(&pet(&set(unit, 12, level)));
                let level = u32::from(level);
                world.apply(&next_experience(factor * (level + 1).pow(2) * (level + 2)));
            };

            world.apply(&pet(&set(unit, 12, 3)));
            assert_eq!(current(&world, Some(true)), [8]);
            world.apply(&next_experience(8_000));
            assert_eq!(current(&world, Some(true)), [8, 7]);
            world.apply(&pet(&set(unit, 12, 4))); // stat 30 is still for level 3
            assert_eq!(current(&world, Some(true)), [8]);

            for (level, factor, expected) in [
                (11, 100, &[8, 7][..]), (12, 100, &[8, 7, 16][..]),
                (5, 105, &[8][..]), (6, 105, &[8, 11][..]),
                (29, 105, &[8, 11][..]), (30, 105, &[8, 11, 31][..]),
                (30, 127, &[8][..]), // exact arithmetic but no installed factor
            ] {
                update(&mut world, level, factor);
                assert_eq!(current(&world, Some(true)).as_slice(), expected);
            }
            update(&mut world, 30, 105);
            assert_eq!(current(&world, Some(false)), [8, 11]);
            assert_eq!(current(&world, None), [8, 11]);
            world.apply(&next_experience(0));
            assert_eq!(current(&world, Some(true)), [8]);
        }

        #[test]
        fn installed_rogue_rows_agree_across_modes_and_hire_difficulties() {
            let _ = d2r_assets::gamefiles::require();
            let t = crate::hireling_feed::installed_tables().expect("installed Rogue tables");
            for expansion in [Some(false), Some(true), None] {
                assert_eq!(t.display_skills(271, expansion, Some(1), None), [8]);
                assert_eq!(t.display_skills(271, expansion, Some(67), None), [8]);
                for (factor, arrow, later) in [(100, 7, 16), (105, 11, 31), (110, 7, 16),
                                               (115, 11, 31), (120, 7, 16), (125, 11, 31)] {
                    let mut expected = vec![8, arrow];
                    if expansion == Some(true) {
                        expected.push(later);
                    }
                    assert_eq!(t.display_skills(271, expansion, Some(67), Some(factor)), expected);
                }
            }
        }

        #[test]
        fn the_party_icon_is_the_hireable_rows_class_icon_or_its_base_icon() {
            let t = tables();
            let icons: Vec<_> = [271, 338, 359, 560, 561].into_iter().map(|c| t.class_icon(c)).collect();
            assert_eq!(
                icons,
                [Some("rogueicon"), Some("act2hireableicon"), Some("act3hireableicon"), Some("barbhirable_icon"), Some("barbhirable_icon")]
            );
            assert_eq!(t.class_icon(290), Some("rogueicon"), "another pet type's class icons are not the hireling's");
            let no_row = HirelingTables::parse(HIRELING, SKILLS, "pet type\tbaseicon\r\ngolem\tearthgolumicon\r\n").unwrap();
            assert_eq!(no_row.class_icon(271), None);
        }

        #[test]
        fn missing_columns_are_errors() {
            assert!(HirelingTables::parse(HIRELING, "name\tid\r\n", PETTYPE).is_err());
            assert!(HirelingTables::parse("Hireling\tClass\r\n", SKILLS, PETTYPE).is_err());
            assert!(HirelingTables::parse("Class\tVersion\r\n", SKILLS, PETTYPE).is_err());
            assert!(HirelingTables::parse(HIRELING, SKILLS, "type\r\n").is_err());
        }

        #[test]
        fn the_party_bar_flag_is_the_hireable_rows_drawhp() {
            assert_eq!(tables().draw_hp(), Some(true));
            let hidden = HirelingTables::parse(HIRELING, SKILLS, "pet type\tdrawhp\r\nhireable\t\r\n").unwrap();
            assert_eq!(hidden.draw_hp(), Some(false), "an empty boolean is 0");
            let no_column = HirelingTables::parse(HIRELING, SKILLS, "pet type\tbaseicon\r\nhireable\trogueicon\r\n").unwrap();
            assert_eq!(no_column.draw_hp(), None);
            let no_row = HirelingTables::parse(HIRELING, SKILLS, "pet type\tdrawhp\r\ngolem\t1\r\n").unwrap();
            assert_eq!(no_row.draw_hp(), None, "another pet type's flag is not the hireling's");
        }

        #[test]
        fn the_view_carries_the_unit_life_percentage_for_the_party_bar() {
            let t = tables();
            let mut world = joined(0x102);
            world.apply(&pet(&assign(0x102, 0x1A2B, 338, 1019)));
            let v = view_with(&world, None, Some(&t), Some(true)).expect("hireling");
            assert_eq!((v.life_percent, v.party_draw_hp), (None, Some(true)), "no 0x7F yet");
            // 0x7F for a non-player unit, 64 percent life, hireling GUID and level 40.
            let mut life = vec![0x7F, 0, 64, 0];
            life.extend(0x1A2Bu32.to_le_bytes());
            life.extend(40u16.to_le_bytes());
            world.apply(&pet(&life));
            let v = view_with(&world, None, Some(&t), Some(true)).expect("hireling");
            assert_eq!(v.life_percent, Some(64));
            // Another unit's percentage does not move it; no tables: no bar flag.
            let mut other = vec![0x7F, 0, 10, 0];
            other.extend(0x9999u32.to_le_bytes());
            other.extend(40u16.to_le_bytes());
            world.apply(&pet(&other));
            let v = view_with(&world, None, None, Some(true)).expect("hireling");
            assert_eq!((v.life_percent, v.party_draw_hp), (Some(64), None));
        }

        /// Life changes send 0x7F. Death sends the owner 0x9B and 0x7A add 0. Resurrection or
        /// rehiring sends 0x81 again. Each change updates the party entry's publish key.
        #[test]
        fn the_party_entry_follows_life_death_resurrection_and_rehire() {
            use crate::world::ClientWorld;
            let t = tables();
            let life = |unit: u32, percent: u16| {
                let mut f = vec![0x7F, 0];
                f.extend(percent.to_le_bytes());
                f.extend(unit.to_le_bytes());
                f.extend(40u16.to_le_bytes());
                pet(&f)
            };
            let removal = |unit: u32| {
                let mut f = vec![0x7A, 0, 0, 0, 0, 0, 0, 0, 0];
                f.extend(unit.to_le_bytes());
                pet(&f)
            };
            let entry = |w: &ClientWorld| view_with(w, None, Some(&t), Some(true)).map(|v| (v.unit, v.life_percent, v.party_draw_hp));
            let key = |w: &ClientWorld| view_with(w, None, Some(&t), Some(true)).map(|v| v.key());
            let (a, b) = (0x1A2Bu32, 0x1A3Cu32);
            let mut world = joined(0x102);
            world.apply(&pet(&assign(0x102, a, 338, 1019)));
            world.apply(&life(a, 90));
            let full = key(&world);
            world.apply(&life(a, 30));
            assert_eq!(entry(&world), Some((a, Some(30), Some(true))));
            assert_ne!(key(&world), full, "a life change republishes the entry");
            // Death: 0x9B (name id, revive cost) then 0x7A add 0: no entry, the death stays known.
            world.apply(&pet(&[0x9B, 0xFB, 0x03, 0x10, 0x27, 0, 0]));
            world.apply(&removal(a));
            assert_eq!(entry(&world), None);
            assert!(world.pets.last_death().is_some());
            // Resurrection: the same unit again, without the old percentage until the next 0x7F.
            world.apply(&pet(&assign(0x102, a, 338, 1019)));
            assert_eq!(entry(&world), Some((a, None, Some(true))));
            world.apply(&life(a, 100));
            assert_eq!(entry(&world), Some((a, Some(100), Some(true))));
            // Dismissed and another hired: the new unit only; a late 0x7F of the old one changes nothing.
            world.apply(&removal(a));
            world.apply(&pet(&assign(0x102, b, 359, 3411)));
            world.apply(&life(a, 12));
            assert_eq!(entry(&world), Some((b, None, Some(true))));
            world.apply(&life(b, 55));
            assert_eq!(entry(&world), Some((b, Some(55), Some(true))));
        }

        #[test]
        fn the_view_publishes_resolved_skills_and_the_icon_only() {
            let t = tables();
            let mut world = joined(0x102);
            world.apply(&pet(&assign(0x102, 0x1A2B, 560, 1019)));
            let v = view_with(&world, None, Some(&t), Some(true)).expect("hireling");
            assert_eq!((v.skills, v.class_icon.as_deref()), (vec![147, 145, 137], Some("barbhirable_icon")));
            let v = view_with(&world, None, None, Some(true)).expect("hireling");
            assert!(v.skills.is_empty() && v.class_icon.is_none(), "no tables: nothing resolved");
            // An act 1 scout in another game: its subtype is not known, its icon is.
            let mut world = joined(0x102);
            world.apply(&pet(&assign(0x102, 0x1A2C, 271, 3411)));
            let v = view_with(&world, None, Some(&t), Some(true)).expect("hireling");
            assert_eq!((v.skills.is_empty(), v.class_icon.as_deref()), (true, Some("rogueicon")));
        }
    }

    // Equipment: the live item fixtures (`crate::live_items::tests`, synthetic catalog with Cap 2x2 and Hand Axe 1x3,
    // the local player `ME`) with 0x9D owners. Unit type 0 is a player and 1 a monster (the hireling).
    mod equipment {
        use super::{assign, joined, pet};
        use crate::hireling_feed::view_with;
        use crate::live_items::tests::{bag_item, bits, code, equip, live, owned, stored, F, ME};
        use crate::presentation::Location;
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{WorldEvent, decode_world};
        use d2_items::items::{BodyLoc, ItemAction, ItemMode};
        use d2_gs::monsters::{ASSIGN_HEADER_LEN, mode};

        const MERC: u32 = 0x1A2B;
        const OTHER_MERC: u32 = 0x2000;
        const OTHER_PLAYER: u32 = 0x203;

        /// The local player `ME` joined, with the fixture catalog's live items.
        fn world() -> ClientWorld {
            let mut world = joined(ME);
            world.items = live();
            world
        }

        fn equip_on(world: &mut ClientWorld, id: u32, owner: (u8, u32), at: BodyLoc, c: &[u8; 4]) {
            world.apply(&WorldEvent::Item(owned(ItemAction::Equip, id, owner, bits(F, ItemMode::Equip, equip(at), code(c)))));
        }

        /// An authored 0xAC with the hireling-owner bit, using the normal world decoder.
        fn see_hireling(world: &mut ClientWorld, unit: u32, owner: u32, mode: u8) {
            let mut bits = 0u128;
            let mut offset = 0;
            for (value, width) in [
                (u32::from(mode), 4),
                (0, 1), // no component section
                (1, 1), // unique section
                (0, 5), // rank flags
                (0, 8), // modifier terminator
                (0, 16), // name seed
                (1, 1), // hireling owner present
                (owner, 32),
                (0, 1), // no stored owner
                (0, 1), // no stats
            ] {
                bits |= u128::from(value) << offset;
                offset += width;
            }
            let len = ASSIGN_HEADER_LEN + 9;
            let mut packet = vec![0xAC];
            packet.extend(unit.to_le_bytes());
            packet.extend(338u16.to_le_bytes());
            packet.extend(10u16.to_le_bytes());
            packet.extend(10u16.to_le_bytes());
            packet.extend([if mode == mode::NEUTRAL { 128 } else { 0 }, len as u8]);
            packet.extend(&bits.to_le_bytes()[..9]);
            let (event, consumed) = decode_world(&packet).unwrap().unwrap();
            assert_eq!(consumed, len);
            world.apply(&event);
        }

        /// A removal uses 0x7A add 0 with only the unit GUID.
        fn remove_pet(world: &mut ClientWorld, unit: u32) {
            let mut f = vec![0x7A, 0, 0, 0, 0, 0, 0, 0, 0];
            f.extend(unit.to_le_bytes());
            world.apply(&pet(&f));
        }

        /// (id, label, location) of the published hireling's equipment.
        fn equipment(world: &ClientWorld) -> Vec<(u32, String, Location)> {
            let v = view_with(world, None, None, None).expect("hireling");
            v.equipment.iter().map(|i| (i.id, i.label.clone(), i.location)).collect()
        }

        fn cap(id: u32, at: Location) -> (u32, String, Location) {
            (id, "Cap".to_owned(), at)
        }

        fn axe(id: u32, at: Location) -> (u32, String, Location) {
            (id, "Hand Axe".to_owned(), at)
        }

        fn inventory_ids(world: &mut ClientWorld) -> Vec<u32> {
            world.items.view().items.iter().map(|i| i.id).collect()
        }

        #[test]
        fn placement_requires_current_owner_on_act_change_and_return() {
            use crate::hireling_feed::PlacementSample;
            use crate::monster_view::{ActorKey, ActorSync};
            use d2_gs::d2gs::Position;
            use d2_gs::monsters::ServerUnitId;

            let sample = |world: &ClientWorld| {
                let view = view_with(world, None, None, None).unwrap();
                PlacementSample::read(world, &view).unwrap()
            };
            let mut w = world();
            let mut actors = ActorSync::new();
            w.apply(&WorldEvent::ActLoaded { act: 0, area: 1, seed: 7 });
            see_hireling(&mut w, MERC, ME, mode::NEUTRAL);
            w.apply(&WorldEvent::LoadComplete);
            let first = sample(&w);
            assert_eq!(first.source, "monster_owner");
            let (spawn, start) = first.placement.unwrap();
            assert_eq!(start, Position { x: 10, y: 10 });
            let mut key = ActorKey { id: ServerUnitId(MERC), spawn };
            actors.sync(&w.monsters, 0);
            assert!(actors.get(key).is_some());

            for (now, act, area, x) in [(100, 1, 40, 35), (200, 0, 1, 12)] {
                w.apply(&WorldEvent::UnloadComplete);
                w.apply(&WorldEvent::ActLoaded { act, area, seed: 7 });
                w.apply(&pet(&assign(ME, MERC, 338, 1019)));
                actors.sync(&w.monsters, now);
                assert!(actors.get(key).is_none());
                assert_eq!(sample(&w).source, "pet_list");
                assert_eq!(sample(&w).placement, None);

                // Neither a position alone nor a matching class on another owner's
                // spawn confirms where the listed local hireling is.
                let position = Position { x, y: 15 };
                w.apply(&WorldEvent::Position { unit_type: 1, id: MERC, position });
                assert_eq!(sample(&w).placement, None);
                see_hireling(&mut w, MERC, OTHER_PLAYER, mode::NEUTRAL);
                actors.sync(&w.monsters, now + 1);
                let foreign = w.monsters.get(key.id).unwrap().spawn;
                assert!(foreign > key.spawn);
                assert_eq!(sample(&w).placement, None);

                see_hireling(&mut w, MERC, ME, mode::NEUTRAL);
                w.apply(&WorldEvent::Position { unit_type: 1, id: MERC, position });
                w.apply(&WorldEvent::LoadComplete);
                let (spawn, confirmed) = sample(&w).placement.unwrap();
                assert!(spawn > foreign);
                assert_eq!(confirmed, position);
                actors.sync(&w.monsters, now + 2);
                assert!(actors.get(ActorKey { id: key.id, spawn: foreign }).is_none());
                key = ActorKey { id: key.id, spawn };
                assert_eq!(actors.get(key).unwrap().drawn(now + 2), [f32::from(x), 15.0]);
            }
        }

        #[test]
        fn monster_owner_fallback_joins_confirmed_equipment_before_pet_assignment() {
            let mut w = world();
            equip_on(&mut w, 12, (0, ME), BodyLoc::Head, b"cap ");
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap ");
            equip_on(&mut w, 21, (1, OTHER_MERC), BodyLoc::Head, b"cap ");
            assert!(view_with(&w, None, None, None).is_none());

            see_hireling(&mut w, OTHER_MERC, OTHER_PLAYER, mode::NEUTRAL);
            assert!(view_with(&w, None, None, None).is_none());
            see_hireling(&mut w, MERC, ME, mode::NEUTRAL);
            let v = view_with(&w, None, None, None).unwrap();
            assert_eq!((v.unit, v.monster_class), (MERC, Some(338)));
            assert_eq!(equipment(&w), [cap(20, Location::Equipment(1))]);
            assert_eq!(inventory_ids(&mut w), [12]);
            assert_eq!((v.name, v.level, v.life, v.resistances), (None, None, [None; 2], [None; 4]));

            let bits = bits(F, ItemMode::Equip, equip(BodyLoc::Head), code(b"cap "));
            w.apply(&WorldEvent::Item(owned(ItemAction::Unequip, 20, (1, MERC), bits)));
            assert!(equipment(&w).is_empty());
            equip_on(&mut w, 31, (1, MERC), BodyLoc::Head, b"cap ");
            assert_eq!(equipment(&w), [cap(31, Location::Equipment(1))]);
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            assert_eq!(equipment(&w), [cap(31, Location::Equipment(1))]);
        }

        #[test]
        fn monster_owner_fallback_rejects_dead_removed_and_conflicting_hirelings() {
            let mut w = world();
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap ");
            see_hireling(&mut w, MERC, ME, mode::NEUTRAL);
            see_hireling(&mut w, OTHER_MERC, ME, mode::NEUTRAL);
            assert!(view_with(&w, None, None, None).is_none(), "two live matches");
            see_hireling(&mut w, OTHER_MERC, ME, mode::DEAD);
            assert_eq!(equipment(&w), [cap(20, Location::Equipment(1))]);
            remove_pet(&mut w, MERC);
            see_hireling(&mut w, MERC, ME, mode::NEUTRAL);
            assert!(view_with(&w, None, None, None).is_none(), "removal wins over a lingering 0xAC");
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            assert_eq!(equipment(&w), [cap(20, Location::Equipment(1))]);

            let mut w = world();
            see_hireling(&mut w, MERC, ME, mode::NEUTRAL);
            w.apply(&pet(&assign(OTHER_PLAYER, MERC, 338, 1019)));
            assert!(view_with(&w, None, None, None).is_none(), "the GUID now has a different owner");
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            w.apply(&pet(&assign(ME, OTHER_MERC, 338, 1019)));
            assert!(view_with(&w, None, None, None).is_none(), "ambiguous pet list");
        }

        #[test]
        fn hireling_resistance_requires_more_than_base_difficulty_and_partial_modifiers() {
            use d2_gs::hirelings::stat;
            use d2_gs::unit_states::{SendWidth, StateMessage, StateStat, decode_state_message};

            let mut w = world();
            w.set_difficulty(2);
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap ");
            // The legacy equip event confirms this item and slot. It does not certify all slots.
            w.apply(&pet(&assign(ME, MERC, 271, 3411)));
            w.apply(&pet(&super::set(MERC, stat::LEVEL, 36)));
            for id in [stat::FIRE_RESIST, stat::COLD_RESIST, stat::LIGHTNING_RESIST, stat::POISON_RESIST] {
                w.apply(&pet(&super::set(MERC, id, 66)));
            }
            assert_eq!(w.quest_difficulty(), Some(2));
            assert_eq!(w.pets.local_hireling(ME).unwrap().resistances_sent(), [Some(66); 4]);
            assert_eq!(equipment(&w), [cap(20, Location::Equipment(1))]);

            // Authored monster 0xAA for installed resistfire state 3. This is a state list,
            // with one signed 9-bit value and both terminators.
            let bits = 3u64 | (1 << 8) | (u64::from(stat::FIRE_RESIST) << 9)
                | (40 << 18) | (0x1ff << 27) | (0xff << 36);
            let mut all = vec![0xAA, 1];
            all.extend(MERC.to_le_bytes());
            all.push(13);
            all.extend(&bits.to_le_bytes()[..6]);
            let (state, len) = decode_state_message(&all, |id| {
                (id == u16::from(stat::FIRE_RESIST)).then_some(SendWidth {
                    bits: 9, param_bits: 0, signed: true,
                })
            }).unwrap();
            assert_eq!(len, all.len());
            assert_eq!(state, StateMessage::All {
                unit_type: 1,
                unit_id: MERC,
                states: vec![(3, Some(vec![StateStat { stat: 39, param: 0, value: 40 }]))],
            });
            let (event, _) = decode_world(&all).unwrap().unwrap();
            w.apply(&event);
            let published = |w: &ClientWorld| view_with(w, None, None, Some(true)).unwrap().resistances;
            assert_eq!(published(&w), [None; 4]);

            let mut death = vec![0x9B];
            death.extend(3411u16.to_le_bytes());
            death.extend(1000u32.to_le_bytes());
            w.apply(&pet(&death));
            remove_pet(&mut w, MERC);
            assert!(view_with(&w, None, None, Some(true)).is_none());
            assert!(w.pets.last_death().is_some());

            w.apply(&pet(&assign(ME, MERC, 271, 3411)));
            assert_eq!(w.pets.local_hireling(ME).unwrap().resistances_sent(), [None; 4]);
            assert_eq!(published(&w), [None; 4]);

            remove_pet(&mut w, MERC);
            w.apply(&pet(&assign(ME, OTHER_MERC, 338, 1019)));
            w.apply(&pet(&super::set(OTHER_MERC, stat::COLD_RESIST, 55)));
            assert_eq!(w.pets.local_hireling(ME).unwrap().resistances_sent(), [None, Some(55), None, None]);
            assert_eq!(published(&w), [None; 4]);
        }

        /// item 6: the hand items each monster unit wears, for the renderer.
        #[test]
        fn held_codes_are_the_hand_items_of_each_monster_unit() {
            let mut w = world();
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            equip_on(&mut w, 12, (0, ME), BodyLoc::RightArm, b"hax "); // the character's own weapon
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap ");
            equip_on(&mut w, 21, (1, MERC), BodyLoc::RightArm, b"7s8 ");
            equip_on(&mut w, 22, (1, OTHER_MERC), BodyLoc::LeftArm, b"buc ");
            let held = crate::hireling_feed::held_codes(&w.items);
            assert_eq!(held.get(&MERC), Some(&[Some("7s8".to_string()), None]));
            assert_eq!(held.get(&OTHER_MERC), Some(&[None, Some("buc".to_string())]));
            assert_eq!(held.len(), 2, "{held:?}");
        }

        #[test]
        fn only_items_the_hireling_unit_wears_are_its_equipment() {
            let mut w = world();
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            w.apply(&pet(&assign(OTHER_PLAYER, OTHER_MERC, 271, 3411)));
            bag_item(&mut w.items, 10, b"hax ", 0, 0); // the character's bag (0x9C)
            equip_on(&mut w, 12, (0, ME), BodyLoc::Head, b"cap "); // the character's helm
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap ");
            equip_on(&mut w, 21, (1, MERC), BodyLoc::RightArm, b"hax ");
            equip_on(&mut w, 22, (1, OTHER_MERC), BodyLoc::Head, b"cap "); // another player's hireling
            equip_on(&mut w, 24, (0, OTHER_PLAYER), BodyLoc::Head, b"cap "); // another player
            // A hireling-owned item that is not worn (a stored mode) is not equipment.
            let kept = bits(F, ItemMode::Stored, stored(0, 0, None), code(b"cap "));
            w.apply(&WorldEvent::Item(owned(ItemAction::PutInContainer, 23, (1, MERC), kept)));
            assert_eq!(equipment(&w), [cap(20, Location::Equipment(1)), axe(21, Location::Equipment(4))]);
            assert_eq!(inventory_ids(&mut w), [10, 12], "no hireling or foreign item in the character's view");
        }

        #[test]
        fn removal_rehire_and_reused_item_ids() {
            let mut w = world();
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap ");
            equip_on(&mut w, 21, (1, MERC), BodyLoc::RightArm, b"hax ");
            remove_pet(&mut w, MERC);
            assert!(view_with(&w, None, None, None).is_none(), "removed: no hireling, so no equipment");
            // A new hireling (new unit GUID): the old unit's items keep their old owner and are not shown.
            const NEW_MERC: u32 = 0x1A2C;
            w.apply(&pet(&assign(ME, NEW_MERC, 359, 1100)));
            assert!(equipment(&w).is_empty());
            // The server names the new owner of item 20: it moves to the new hireling.
            equip_on(&mut w, 20, (1, NEW_MERC), BodyLoc::Head, b"cap ");
            assert_eq!(equipment(&w), [cap(20, Location::Equipment(1))]);
            // Id 20 reused for another base item in the character's bag: a new item (spawn 2), not the hireling's.
            bag_item(&mut w.items, 20, b"hax ", 0, 0);
            assert_eq!(w.items.get(20).map(|i| i.spawn), Some(2));
            assert!(equipment(&w).is_empty());
            assert_eq!(inventory_ids(&mut w), [20]);
            // Resurrection of the first hireling with its GUID: the items it still holds show again.
            remove_pet(&mut w, NEW_MERC);
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            assert_eq!(equipment(&w), [axe(21, Location::Equipment(4))]);
        }

        /// Client 0x61 swaps the worn cap 20 off the hireling (0x9D Unequip,
        /// hireling owner, mode still Equip), a duplicate 31 of the character's cursor cap 30 is equipped on it, and the
        /// character's cursor gets a duplicate 32 of cap 20. Then the hireling's axe is taken off the same way.
        #[test]
        fn swap_and_take_off_follow_the_source_duplicates() {
            let mut w = world();
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap ");
            equip_on(&mut w, 21, (1, MERC), BodyLoc::RightArm, b"hax ");
            let unequip = |w: &mut ClientWorld, id: u32, at: BodyLoc, c: &[u8; 4]| {
                let worn = bits(F, ItemMode::Equip, equip(at), code(c));
                w.apply(&WorldEvent::Item(owned(ItemAction::Unequip, id, (1, MERC), worn)));
            };
            unequip(&mut w, 20, BodyLoc::Head, b"cap ");
            equip_on(&mut w, 31, (1, MERC), BodyLoc::Head, b"cap ");
            assert_eq!(equipment(&w), [axe(21, Location::Equipment(4)), cap(31, Location::Equipment(1))]);
            bag_item(&mut w.items, 32, b"cap ", 0, 0); // the duplicate of 20, put down by the character
            assert_eq!(inventory_ids(&mut w), [32]);
            unequip(&mut w, 21, BodyLoc::RightArm, b"hax ");
            assert_eq!(equipment(&w), [cap(31, Location::Equipment(1))]);
            // A later Equip of the same id on the hireling shows it again.
            equip_on(&mut w, 21, (1, MERC), BodyLoc::RightArm, b"hax ");
            assert_eq!(equipment(&w), [axe(21, Location::Equipment(4)), cap(31, Location::Equipment(1))]);
        }

        /// The window's item tooltip looks the hovered id up in the character's view first, then the stash, then the
        /// hireling's equipment (`presentation/window.rs` hover chain). With the two sets disjoint, each id reaches its
        /// own item.
        #[test]
        fn character_and_hireling_tooltips_route_to_their_own_items() {
            let mut w = world();
            w.apply(&pet(&assign(ME, MERC, 338, 1019)));
            equip_on(&mut w, 12, (0, ME), BodyLoc::Head, b"cap ");
            equip_on(&mut w, 20, (1, MERC), BodyLoc::Head, b"cap "); // same base item, same body location
            let route = |w: &mut ClientWorld, id: u32| {
                let inventory = w.items.view();
                let hireling = view_with(w, None, None, None);
                inventory
                    .items
                    .iter()
                    .find(|i| i.id == id)
                    .map(|i| ("character", i.location))
                    .or_else(|| hireling?.equipment.iter().find(|i| i.id == id).map(|i| ("hireling", i.location)))
            };
            assert_eq!(route(&mut w, 12), Some(("character", Location::Equipment(1))));
            assert_eq!(route(&mut w, 20), Some(("hireling", Location::Equipment(1))));
            // The hireling's helm taken into the character's bag (0x9C stored): the character's tooltip, not the
            // hireling's.
            bag_item(&mut w.items, 20, b"cap ", 2, 0);
            assert_eq!(route(&mut w, 20), Some(("character", Location::Bag { column: 2, row: 0 })));
            assert!(equipment(&w).is_empty());
            // The character's helm given to the hireling: the hireling's tooltip.
            equip_on(&mut w, 12, (1, MERC), BodyLoc::Head, b"cap ");
            assert_eq!(route(&mut w, 12), Some(("hireling", Location::Equipment(1))));
            assert!(!inventory_ids(&mut w).contains(&12));
        }
    }

    #[test]
    fn live_life_syncs_with_0x7f_poison_clears_and_dead_status_tracks_town_revival() {
        let names = names_of(NAMES, "enUS").unwrap();
        let mut world = joined(0x102);
        assert_eq!(dead_status_with(&world, Some(&names)), None, "unhired: not dead");

        world.apply(&pet(&assign(0x102, 0x1A2B, 338, 1019)));
        world.apply(&pet(&set(0x1A2B, 6, 160 << 8)));
        world.apply(&pet(&set(0x1A2B, 7, 160 << 8)));
        let v = view_with(&world, Some(&names), None, Some(true)).unwrap();
        assert_eq!(v.life, [Some(160), Some(160)]);

        // Combat damage arrives via 0x7F -> current life updates live on the O panel.
        let life_pkt = |pct: u16| {
            let mut f = vec![0x7F, 0];
            f.extend(pct.to_le_bytes());
            f.extend(0x1A2Bu32.to_le_bytes());
            f.extend(40u16.to_le_bytes());
            pet(&f)
        };
        world.apply(&life_pkt(40));
        let mut view = view_with(&world, Some(&names), None, Some(true));
        assert_eq!(view.as_ref().unwrap().life, [Some(64), Some(160)]);
        // 1% life never rounds down to 0/max on a living mercenary.
        world.apply(&life_pkt(1));
        assert_eq!(view_with(&world, Some(&names), None, Some(true)).unwrap().life, [Some(1), Some(160)]);

        // Poison applied on monster unit 0x1A2B -> key changes and poisoned turns true.
        let clean_key = view.as_ref().unwrap().key();
        apply_poison(&mut view, &[((1, 0x1A2B), vec![crate::ui::pets::STATE_POISON])]);
        assert!(view.as_ref().unwrap().poisoned);
        assert_ne!(view.as_ref().unwrap().key(), clean_key);

        // Shift + 1..4 Antidote / Healing potion: server clears poison (0xA9) and restores 0x7F to 100%.
        world.apply(&life_pkt(100));
        let mut healed = view_with(&world, Some(&names), None, Some(true));
        apply_poison(&mut healed, &[]);
        assert!(!healed.as_ref().unwrap().poisoned);
        assert_eq!(healed.as_ref().unwrap().life, [Some(160), Some(160)]);

        // Mercenary dies: 0x9B death quote + 0x7A removal -> view is None, dead_status names the merc & revive cost.
        world.apply(&pet(&[0x9B, 0xFB, 0x03, 0x10, 0x27, 0, 0])); // id 1019 ("Authored A"), 10000 gold
        let mut removal = vec![0x7A, 0, 0, 0, 0, 0, 0, 0, 0];
        removal.extend(0x1A2Bu32.to_le_bytes());
        world.apply(&pet(&removal));
        assert!(view_with(&world, Some(&names), None, Some(true)).is_none());
        assert_eq!(
            dead_status_with(&world, Some(&names)),
            Some(DeadHirelingStatus { name: Some("Authored A".to_string()), revive_cost: 10_000 })
        );

        // Revived at town NPC: 0x81 + 0x9B clear (0xFFFF) restores living view and clears dead status.
        world.apply(&pet(&assign(0x102, 0x1A2B, 338, 1019)));
        world.apply(&pet(&[0x9B, 0xFF, 0xFF, 0, 0, 0, 0]));
        assert!(view_with(&world, Some(&names), None, Some(true)).is_some());
        assert_eq!(dead_status_with(&world, Some(&names)), None);
    }
}
