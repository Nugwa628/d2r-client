//! Live resistance sources of the local player for the character sheet (vigor-shock): builds
//! `character_panel::resistance_sources::Sources` from what the client holds, and reduces them to the snapshot's
//! `resistance_totals`. It never publishes a partial total (module note of `resistance_sources`).
//!
//! Join completion requires both the act load (0x03) and the confirmed local player's full state list
//! (0xAA, even when empty). In act-first order the two attribute bursts (0x1D..0x1F), items and
//! Expansion resistance reward precede 0x03. Player assignment (0x59), item sync and 0xAA follow.
//! The server can also send 0x03 last. Until both messages arrive all sources remain unknown.
//! Afterwards each source is known only where verified.
//! - **Base**: the resistance attributes, an absent one = 0. charstats.txt has no resistance column.
//! - **States**: the `d2_gs::unit_states` tracker.
//! - **Items**: `resistance_items` (own module note): the decoded stat lists of every own item that merges
//!   (equipped outside the weapon switch, usable charms in the grid, socket fillers through their parent), with the
//!   set, requirement and durability rules; only genuinely unknown contributions make the layer unknown.
//!
//! Installed itemstatcost.txt gives the op rows, and the item tables give the item rules.
//! State send widths and mastery numbering come from the same writer (classic by default, installed with --d2r).
//! The same sources feed the Advanced Stats totals ([`ResistanceFeed::stat_totals`], `character_stats`) and the
//! defense ([`ResistanceFeed::defense`], `character_defense`) and the attack rating of the two mouse skills
//! ([`ResistanceFeed::attack_ratings`], `character_attack`) and their damage ranges ([`ResistanceFeed::attack_damages`],
//! `character_damage`), computed together under one memo.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Mutex;

use d2r_ui::character_panel::resistance::{Element, ResistanceTotal};
use d2r_ui::character_panel::resistance_sources::{Layer, OpRules, Sources, StatValue, VitalRates, LEVEL};
use d2r_ui::inventory_tabs::ExtraPageLayout;
use d2_gs::skill_packets::{Bonus, Effective, HardRank, LocalSkills};
use crate::presentation::skill_hover_damage::HoverElement;
use d2_gs::unit_states::{SendWidth, StateMessage, UnitStates};

use crate::character_attack::{self, AttackRules, SkillLevel};
use crate::character_damage::{self, DamageRules};
use crate::character_defense::{self, DefenseRules};
use crate::character_stats::{self, HiddenPassives, Instance, VitalsRules};
use crate::live_items::{Holder, LiveItem, LiveItems, Place};
use crate::resistance_items::{Held, ItemRules, Types, item_layer};
use crate::server_stats::ServerColumns;
use crate::weapon_mastery::{self, ClawContext, Inputs as MasteryInputs};

use character_damage::{BLESSED_HAMMER, ConcentrationDamage, DAMAGEPERCENT, HammerFacts, MAGIC_SKILL_DAMAGE};
use d2_gs::skill_packets::SkillPacket;
use d2_gs::unit_states::StateStat;

const BLESSED_AIM: u16 = 108;
const VIGOR: u16 = 115;
const BATTLE_COMMAND: u16 = 51;
const SKILL_SHRINE: u16 = 134;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HammerSelection {
    hard: [u8; 2],
    expansion: Option<bool>,
}

fn concentration_state(states: &str) -> Option<u16> {
    sent_state(states, "concentration")
}

/// items: the states.txt `*ID` of the one row named `name`, when the server sends it (`nosend` blank).
fn sent_state(states: &str, name: &str) -> Option<u16> {
    let mut lines = states.lines();
    let headers: Vec<_> = lines.next()?.split('\t').map(str::trim).collect();
    let column = |name| headers.iter().position(|key| *key == name);
    let (state, id, nosend) = (column("state")?, column("*ID")?, column("nosend")?);
    let mut rows = lines.map(|line| line.split('\t').map(str::trim).collect::<Vec<_>>())
        .filter(|row| row.get(state).copied() == Some(name));
    let row = rows.next()?;
    if rows.next().is_some() || row.get(nosend).copied() != Some("") {
        return None;
    }
    row.get(id)?.parse().ok()
}

fn confirmed_hard(skills: &LocalSkills, skill: u16) -> Option<u8> {
    match skills.skill(skill) {
        None => Some(0), // Caller requires the complete local skill list.
        Some(entry) if matches!(entry.bonus, Bonus::Reported { .. }) => match entry.hard {
            HardRank::Known(rank @ 0..=20) => Some(rank),
            _ => None,
        },
        _ => None,
    }
}

impl ResistanceFeed {
    /// Retain whether the current local Hammer level was refreshed by the server.
    pub(crate) fn observe_hammer_rank(&mut self, packet: &SkillPacket) {
        match packet {
            SkillPacket::Update { unit_type: PLAYER, unit_id, skill: BLESSED_HAMMER, hard, remove, .. }
                if self.states.as_ref().and_then(UnitStates::unit) == Some((PLAYER, *unit_id)) => {
                    self.hammer_rank_current = !*remove && *hard > 0;
                }
            _ => {}
        }
    }

    fn rank_state(states: &UnitStates) -> Option<(bool, bool, Vec<StateStat>)> {
        let stats = states.stats()?.into_iter()
            .filter(|stat| matches!(stat.stat, 83 | 97 | 107 | 127 | 188))
            .collect();
        Some((states.has(BATTLE_COMMAND), states.has(SKILL_SHRINE), stats))
    }

    fn hammer_selection(&self, skills: &LocalSkills, expansion: Option<bool>) -> Option<HammerSelection> {
        let (PLAYER, player) = self.states.as_ref()?.unit()? else { return None };
        if !self.hammer_rank_current || skills.player_id() != Some(player) || !skills.list_received() {
            return None;
        }
        Some(HammerSelection {
            hard: [confirmed_hard(skills, VIGOR)?, confirmed_hard(skills, BLESSED_AIM)?],
            expansion,
        })
    }

    fn hammer_concentration(&self, expansion: Option<bool>) -> ConcentrationDamage {
        let observed = self.states.as_ref().and_then(|states| states.observe_state(self.concentration_state?));
        match observed {
            Some(None) => ConcentrationDamage::Inactive,
            Some(Some(stats)) if expansion == Some(true) => {
                let mut damage = stats.iter().filter(|stat| stat.stat == DAMAGEPERCENT);
                let (Some(stat), None) = (damage.next(), damage.next()) else { return ConcentrationDamage::Unknown };
                // The packet writer saturates to its signed wire range. An endpoint is ambiguous.
                let Some(width) = self.widths.get(&DAMAGEPERCENT).filter(|width| {
                    width.signed && width.param_bits == 0 && (2..=32).contains(&width.bits)
                }) else { return ConcentrationDamage::Unknown };
                let max = (1i64 << (width.bits - 1)) - 1;
                if stat.param == 0 && stat.value > 0 && i64::from(stat.value) < max {
                    ConcentrationDamage::ExpansionActive(stat.value)
                } else {
                    ConcentrationDamage::Unknown
                }
            }
            _ => ConcentrationDamage::Unknown,
        }
    }

    fn hammer_damage(
        &self, rules: &DamageRules, class: Option<u8>, level: SkillLevel, selection: HammerSelection,
        joined: &Joined<'_, '_>,
    ) -> Option<[u32; 2]> {
        let stat = MAGIC_SKILL_DAMAGE;
        if self.items.stat_id("passive_mag_mastery") != Some(stat) || !self.widths.contains_key(&stat)
            || joined.hidden.contains(&stat)
            || joined.ops.stats.iter().any(|(id, op)| op.targets.contains(&stat) && joined.hidden.contains(id))
            || (self.player_replaced && joined.unstamped_worn)
        {
            return None;
        }
        let magic = character_attack::total(
            &joined.base, &joined.states, &joined.held, &self.items, joined.ops, joined.level, stat,
        ).ok();
        character_damage::blessed_hammer_range(rules, level, class, HammerFacts {
            vigor_hard: Some(selection.hard[0]),
            blessed_aim_hard: Some(selection.hard[1]),
            concentration: self.hammer_concentration(selection.expansion),
            magic_skill_damage_percent: magic,
        }).ok()
    }
}

pub const ITEMSTATCOST: &str = "data/global/excel/itemstatcost.txt";

/// Unit type of players in the unit state messages.
const PLAYER: u8 = 0;

/// Local assignment and reload identity. A reader may hold this ticket across frames.
#[derive(Clone, Debug)]
pub(crate) struct TigerAssignment {
    owner: std::sync::Arc<(u32, u64)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TigerCharge {
    Unknown,
    Absent,
    PresentWithoutTier,
    Tier(u8),
}

#[derive(Default)]
pub struct ResistanceFeed {
    ops: Option<OpRules>,
    /// Every op row, for the Advanced Stats totals.
    all_ops: Option<OpRules>,
    /// `character_stats::HiddenPassives`; None when its tables could not be read (no Advanced Stats total).
    hidden: Option<HiddenPassives>,
    /// `character_defense::DefenseRules` (itemstatcost.txt and states.txt).
    defense_rules: DefenseRules,
    /// `charstats.txt` vital per-point rates for boosted Max Life / Mana / Stamina.
    vitals_rules: Option<VitalsRules>,
    /// `character_attack::AttackRules` (charstats.txt and skills.txt); None when not read (no attack rating).
    attack_rules: Option<AttackRules>,
    /// `character_damage::DamageRules` (itemstatcost.txt and weapons.txt, plus skills.txt and skilldesc.txt for the
    /// skills other than Attack); None when not read (no damage range).
    damage_rules: Option<DamageRules>,
    weapon_mastery: Option<weapon_mastery::Rules>,
    widths: BTreeMap<u16, SendWidth>,
    items: ItemRules,
    charm_pages: Vec<ExtraPageLayout>,
    /// The confirmed local player's states; None before 0x59 named the local player.
    states: Option<UnitStates>,
    tiger_assignment: Option<TigerAssignment>,
    tiger_snapshot_current: bool,
    tiger_unloaded: bool,
    concentration_state: Option<u16>,
    /// items: states.txt `staminapot` (the misc.txt `state` of the stamina potion `vps`); None: not read.
    stamina_potion_state: Option<u16>,
    hammer_rank_current: bool,
    player_replaced: bool,
    /// The join's 0x03 arrived (step 2 of the module note).
    act_loaded: bool,
    /// The local player's 0xAA arrived after it (step 3): the join sources are complete.
    joined: bool,
    /// Counts every change of the states, the join gate or the player (the memo key of [`Self::stat_totals`] and
    /// [`Self::defense`]).
    revision: u64,
    /// The last [`Self::stat_totals`] and [`Self::defense`] and their inputs: feed revision, item revision,
    /// attributes, class.
    memo: Mutex<Option<(StatInputs, Derived)>>,
    /// The last [`Self::attack_ratings`] / [`Self::attack_damages`] and their inputs: the stat inputs and both skills
    /// with their levels and confirmed Guided Arrow, Hammer and descdam 5 synergy inputs.
    attack_memo: Mutex<Option<((StatInputs, Sides, Option<u8>, Option<HammerSelection>, ClawContext, [Option<Vec<(u16, Option<u8>)>>; 2]), Hands)>>,
    /// The last local passive rows ([`Self::advanced_totals`]) and their inputs: the stat inputs and the server's
    /// view of each local passive skill.
    passive_memo: Mutex<Option<((StatInputs, Vec<(u16, Instance)>), Vec<(u16, i32)>)>>,
    skill_desc_memo: Mutex<Option<(SkillDescKey, crate::presentation::skill_desc::SkillDescStats)>>,
    #[cfg(test)]
    derived_computes: std::sync::atomic::AtomicUsize,
    #[cfg(test)]
    skill_desc_builds: std::sync::atomic::AtomicUsize,
    /// The states (with their stat lists) of the other player units, by unit id
    /// ([`Self::unit_state_totals`]).
    others_states: BTreeMap<u32, UnitStates>,
    /// Counts every change of [`Self::others_states`].
    others_revision: u64,
}

/// The two mouse skills (left, right) and what the client knows of their levels.
type Sides = [Option<(u16, SkillLevel)>; 2];

type StatInputs = (u64, u64, BTreeMap<u16, u32>, Option<u8>);
type SkillDescKey = (StatInputs, Vec<(u16, Instance)>, [Option<u32>; 3]);

/// Both mouse skills' sheet values from one set of inputs: attack ratings and damage ranges (left, right).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Hands {
    pub ratings: [Option<u32>; 2],
    pub damages: [Option<[u32; 2]>; 2],
}

/// Everything derived from one set of inputs: the Advanced Stats totals and the defense.
#[derive(Clone, Debug, Default, PartialEq)]
struct Derived {
    elemental_skill_damage_percent: [Option<i32>; HoverElement::ALL.len()],
    poison_skill_damage_percent: Option<i32>,
    stat_totals: Vec<(u16, i32)>,
    requirement_totals: [Option<i32>; 2],
    vendor_discount: Option<i32>,
    defense: Option<i32>,
    vital_maxima: [Option<u32>; 3],
    vital_max_stamina_q8: Option<u32>,
    skill_desc_joined: bool,
    skill_desc_accr: BTreeMap<u16, i32>,
    skill_desc_hidden: BTreeSet<u16>,
}

fn whole_to_q8(whole: u32) -> i32 {
    i32::try_from(whole).unwrap_or(i32::MAX).saturating_mul(256)
}

/// states.txt ids of `itemset1..6`.
const SET_STATES: std::ops::RangeInclusive<u16> = 165..=170;

/// The player's stats from states. [`item_layer`] counts the worn sets, so a bonus sent with a set state is left out.
fn state_stats(states: &UnitStates) -> Option<Vec<StatValue>> {
    let mut all = states.stats()?;
    for state in SET_STATES {
        if let Some(Some(set_stats)) = states.observe_state(state) {
            for s in set_stats {
                if let Some(pos) = all.iter().position(|x| x == s) {
                    all.swap_remove(pos);
                }
            }
        }
    }
    Some(all.into_iter().map(|s| StatValue { stat: s.stat, param: s.param, value: s.value }).collect())
}

/// Whether an item stored on an extra page lies inside one of its charm areas.
fn in_charm_area(items: &LiveItems, item: &LiveItem, pages: &[ExtraPageLayout]) -> bool {
    let Place::Extra { page, x, y } = item.place else { return false };
    let Some((w, h)) = items.entry(item).and_then(|entry| entry.inv_size) else { return false };
    let last = (x.saturating_add(w.max(1) - 1), y.saturating_add(h.max(1) - 1));
    let areas = pages.iter().filter(|layout| layout.page == page).flat_map(|layout| &layout.charm_rects);
    areas.into_iter().any(|area| area.contains(x, y) && area.contains(last.0, last.1))
}

/// Own items equipped, in the inventory grid or in an extra page's charm area, and the socket fillers of those (`Held` for `item_layer`).
fn held_items<'i>(items: &'i LiveItems, player: u32, charm_pages: &[ExtraPageLayout]) -> Vec<Held<'i>> {
    let own = |h: &Holder| matches!(h, Holder::Own) || *h == Holder::Unit { unit_type: PLAYER, unit_id: player };
    let merging: Vec<u32> = items
        .items()
        .filter(|i| own(&i.holder) && (matches!(i.place, Place::Equipped(_) | Place::Bag { .. }) || in_charm_area(items, i, charm_pages)))
        .map(|i| i.id)
        .collect();
    let arms: Vec<(u32, Option<u8>, Option<u64>)> = items
        .items()
        .filter(|i| {
            own(&i.holder)
                && matches!(i.place, Place::Equipped(4 | 5))
                && items.entry(i).is_some_and(|e| e.is_type("weap"))
                && i.flags.is_some_and(|f| {
                    use d2_items::items::ItemFlags;
                    f.has(ItemFlags::IDENTIFIED) && !f.has(ItemFlags::BROKEN) && !f.has(ItemFlags::NO_EQUIP)
                })
        })
        .map(|i| (i.id, items.hand_component(i.id), items.hand_arrival(i.id)))
        .collect();
    let secondary_id = if arms.len() == 2 {
        const COMPONENT_DUAL_WIELD: u8 = 6;
        match (arms[0].1 == Some(COMPONENT_DUAL_WIELD), arms[1].1 == Some(COMPONENT_DUAL_WIELD)) {
            (true, false) => Some(arms[0].0),
            (false, true) => Some(arms[1].0),
            _ => match (arms[0].2, arms[1].2) {
                (Some(a), Some(b)) if a != b => Some(if a > b { arms[0].0 } else { arms[1].0 }),
                _ => None,
            },
        }
    } else {
        None
    };
    items
        .items()
        .filter(|i| merging.contains(&i.id) || matches!(i.place, Place::Socket { parent } if merging.contains(&parent)))
        .map(|i| Held {
            id: i.id,
            code: i.code.as_ref().map(|c| c.as_str()),
            place: i.place,
            flags: i.flags,
            quality: i.quality,
            row: i.quality_row,
            names: i.names,
            tail: &i.tail,
            types: items.entry(i).map(|e| Types { charm: e.is_type("char"), gem: e.is_type("gem"), rune: e.is_type("rune"), weapon: e.is_type("weap") }),
            secondary_weapon: secondary_id == Some(i.id),
        })
        .collect()
}

impl ResistanceFeed {
    /// Reads the installed itemstatcost.txt; failures are logged and leave every box blank.
    pub fn load() -> Self {
        let Some(files) = d2r_assets::gamefiles::active() else {
            eprintln!("resistances: no active game files, the boxes stay blank");
            return Self::default();
        };
        Self::load_with_columns(files, ServerColumns::from_env())
    }

    pub(crate) fn load_with_columns(files: &d2r_assets::gamefiles::GameFiles, columns: &ServerColumns) -> Self {
        use d2r_assets::item_catalog::CatalogFiles;

        let text: Result<std::sync::Arc<str>, String> = match columns {
            ServerColumns::D2r { itemstatcost, .. } => Ok(std::sync::Arc::clone(itemstatcost)),
            ServerColumns::Missing(why) if crate::ruleset::d2r() => Err(why.clone()),
            _ => CatalogFiles::read(files, ITEMSTATCOST).map(|b| String::from_utf8_lossy(&b).into_owned().into()),
        };
        match text.and_then(|t| Self::parse(&t).map(|feed| (feed, t))) {
            Ok((mut feed, text)) => {
                let read = |p: &str| CatalogFiles::read(files, p).ok().map(|b| String::from_utf8_lossy(&b).into_owned());
                let numbering = feed.select_state_columns(columns);
                feed.items = ItemRules::parse(&text, &read);
                use crate::skill_requirements::{PLAYERCLASS, SKILLS};
                let tables = (read(character_stats::STATES), read(SKILLS), read(PLAYERCLASS));
                let charstats_txt = read(character_attack::CHARSTATS);
                feed.vitals_rules = charstats_txt.as_deref().and_then(|cs| {
                    VitalsRules::parse(cs)
                        .map_err(|e| eprintln!("vitals maxima: {e}; boosted vital denominators stay off"))
                        .ok()
                });
                feed.attack_rules = match (&charstats_txt, &tables.1) {
                    (Some(charstats), Some(skills)) => {
                        AttackRules::parse(charstats, skills).map_err(|e| eprintln!("attack rating: {e}; the values stay blank")).ok()
                    }
                    _ => {
                        eprintln!("attack rating: charstats.txt or skills.txt not read; the values stay blank");
                        None
                    }
                };
                feed.damage_rules = match read(character_damage::WEAPONS) {
                    Some(weapons) => DamageRules::parse(&text, &weapons).map_err(|e| eprintln!("damage range: {e}; the values stay blank")).ok().map(|mut rules| {
                        match (&tables.1, read(character_damage::SKILLDESC)) {
                            (Some(skills), Some(skilldesc)) => {
                                if let Err(e) = rules.add_skills(skills, &skilldesc) {
                                    eprintln!("damage range: {e}; skills other than Attack stay blank");
                                }
                            }
                            _ => eprintln!("damage range: skills.txt or skilldesc.txt not read; skills other than Attack stay blank"),
                        }
                        rules
                    }),
                    None => {
                        eprintln!("damage range: weapons.txt not read; the values stay blank");
                        None
                    }
                };
                let layout = |numbering| weapon_mastery::wire_layout(numbering, |name| feed.items.stat_id(name), |stat| feed.widths.get(&stat).copied());
                if let Some(numbering) = numbering.filter(|&numbering| layout(numbering)) {
                    if let (Some(types), Ok(compiled), Some(skills), Some(states)) = (
                        read(d2r_assets::item_catalog::ITEMTYPES),
                        CatalogFiles::read(files, weapon_mastery::ITEM_TYPES_BIN),
                        &tables.1, &tables.0,
                    ) {
                        feed.weapon_mastery = weapon_mastery::Rules::parse(&types, &compiled, skills, states, numbering);
                    }
                }
                match &tables.0 {
                    Some(states) => {
                        feed.defense_rules = DefenseRules::parse(&text, states);
                        feed.concentration_state = concentration_state(states);
                        feed.stamina_potion_state = sent_state(states, "staminapot");
                    }
                    None => eprintln!("defense: states.txt not read; the box stays blank"),
                }
                feed.hidden = match tables {
                    (Some(states), Some(skills), Some(classes)) => {
                        let items = &feed.items;
                        HiddenPassives::parse(&states, &skills, &classes, |n| items.stat_id(n))
                            .map_err(|e| eprintln!("advanced stats: {e}; the rows stay empty"))
                            .ok()
                            .map(|mut hidden| {
                                // The local passives (Warmth's Regenerate Mana); without their tables they stay hidden.
                                let local = (read(character_damage::SKILLDESC), read(character_stats::ELEMTYPES), read(character_stats::EXPERIENCE));
                                match local {
                                    (Some(skilldesc), Some(elemtypes), Some(experience)) => {
                                        if let Err(e) = hidden.add_local(&states, &skills, &skilldesc, &elemtypes, &experience, &classes, |n| items.stat_id(n)) {
                                            eprintln!("advanced stats: local passives: {e}; their stats stay empty");
                                        }
                                    }
                                    _ => eprintln!("advanced stats: skilldesc.txt, elemtypes.txt or experience.txt not read; Warmth's stat stays empty"),
                                }
                                hidden
                            })
                    }
                    _ => {
                        eprintln!("advanced stats: states.txt, skills.txt or playerclass.txt not read; the rows stay empty");
                        None
                    }
                };
                feed
            }
            Err(e) => {
                eprintln!("resistances: {ITEMSTATCOST}: {e}; the boxes stay blank");
                Self::default()
            }
        }
    }

    /// Never infer item-type numbering from one width, or keep parsed widths on failure.
    fn select_state_columns(&mut self, columns: &ServerColumns) -> Option<weapon_mastery::Numbering> {
        match columns.state_widths() {
            Ok(widths) => {
                self.widths.clone_from(widths);
                Some(if matches!(columns, ServerColumns::D2r { .. }) {
                    weapon_mastery::Numbering::Installed
                } else {
                    weapon_mastery::Numbering::Classic
                })
            }
            Err(why) => {
                self.widths.clear();
                eprintln!("resistances: server state widths unavailable ({why}); numeric state payloads stay unknown");
                None
            }
        }
    }

    /// The op rows and the send widths (`*ID`, `Send Bits`, `Send Param Bits`, `Signed`) by column name.
    pub fn parse(itemstatcost: &str) -> Result<Self, String> {
        let ops = OpRules::parse(itemstatcost)?;
        let widths = crate::server_stats::parse_send_widths(itemstatcost)?;
        let all_ops = OpRules::parse_for(itemstatcost, |_| true)?;
        Ok(ResistanceFeed { ops: Some(ops), all_ops: Some(all_ops), widths, ..Self::default() })
    }

    /// The server's extra inventory pages; charms in their charm areas count like those in the inventory.
    pub fn set_charm_pages(&mut self, pages: Vec<ExtraPageLayout>) {
        if self.charm_pages != pages {
            self.charm_pages = pages;
            self.revision += 1;
        }
    }

    /// 0x03: the join's act load (a later act load changes nothing already complete).
    pub fn act_loaded(&mut self) {
        self.revision += 1;
        // The other units are added again (with their 0xAA) after an act load.
        self.others_states.clear();
        self.others_revision += 1;
        if self.act_loaded || self.tiger_unloaded {
            let owner = self.tiger_assignment.as_ref().map(|ticket| *ticket.owner);
            self.bind_tiger_assignment(owner);
        }
        self.tiger_unloaded = false;
        self.act_loaded = true;
        // Some joins send 0x59, 0xAA, 0x94, both attribute bursts and items before 0x03.
        // Complete the join here only if the local player's full state is still valid.
        if !self.joined && self.states.as_ref().is_some_and(|s| s.stats().is_some()) {
            self.joined = true;
        }
    }

    pub(crate) fn bind_tiger_assignment(&mut self, owner: Option<(u32, u64)>) {
        self.tiger_assignment = owner.map(|key| TigerAssignment { owner: std::sync::Arc::new(key) });
        self.tiger_snapshot_current = false;
    }

    pub(crate) fn tiger_unload(&mut self) {
        self.tiger_unloaded = true;
        self.tiger_snapshot_current = false;
    }

    pub(crate) fn tiger_assignment(&self) -> Option<TigerAssignment> {
        if self.tiger_unloaded { return None }
        self.tiger_assignment.clone()
    }

    /// Read at presentation time. A retired ticket can never address a later
    /// assignment, including the same player and generation in another session.
    pub(crate) fn tiger_charge(&self, ticket: &TigerAssignment) -> TigerCharge {
        let current = self.tiger_assignment.as_ref();
        if self.tiger_unloaded || !self.tiger_snapshot_current
            || !current.is_some_and(|current| std::sync::Arc::ptr_eq(&current.owner, &ticket.owner))
        {
            return TigerCharge::Unknown;
        }
        let Some(states) = self.states.as_ref().filter(|s| s.unit() == Some((PLAYER, ticket.owner.0))) else {
            return TigerCharge::Unknown;
        };
        match states.observe_state(122) {
            None => TigerCharge::Unknown,
            Some(None) => TigerCharge::Absent,
            Some(Some(list)) => {
                let mut values = list.iter().filter(|stat| stat.stat == 318);
                match (values.next(), values.next()) {
                    (Some(stat), None) if stat.param == 0 && (1..=3).contains(&stat.value) => TigerCharge::Tier(stat.value as u8),
                    _ => TigerCharge::PresentWithoutTier,
                }
            }
        }
    }

    pub(crate) fn retire_local_states(&mut self) {
        self.player_replaced |= self.states.take().is_some();
    }

    /// 0x59 named the local player (the world's confirmed identity). Its states start unknown until its 0xAA.
    pub fn player_assigned(&mut self, unit_id: u32) {
        self.revision += 1;
        if self.states.as_ref().and_then(UnitStates::unit) != Some((PLAYER, unit_id)) {
            self.player_replaced |= self.states.is_some();
            self.hammer_rank_current = false;
            self.states = Some(UnitStates::new(PLAYER, unit_id));
            self.joined = false;
        }
    }

    /// Whether the confirmed local player holds `state`; None before its
    /// 0xAA or after a lost message.
    pub fn player_state(&self, state: u16) -> Option<bool> {
        self.states.as_ref().and_then(|s| s.observe_state(state)).map(|o| o.is_some())
    }

    /// items: whether the confirmed local player holds the stamina potion's state (installed states.txt
    /// `staminapot`): the HUD's blue stamina bar. False without the table, before the state store's first 0xAA or
    /// after a lost message. Presentation only; the server owns the state and the stamina.
    pub fn stamina_potion(&self) -> bool {
        self.stamina_potion_state.is_some_and(|state| self.player_state(state) == Some(true))
    }

    // Another player's item stat totals (the movement speed of other player units).
    /// The stat totals of the items another player unit (0, `unit_id`) wears (equipped, with their socket fillers),
    /// without base attributes, states, level or hidden passive stats: presentation only, for the drawn speed of
    /// other players (`play::movement::others`). Empty without the tables.
    pub fn unit_item_totals(&self, items: &LiveItems, unit_id: u32) -> Vec<(u16, i32)> {
        let Some(ops) = self.all_ops.as_ref() else { return Vec::new() };
        let worn = |h: &Holder| *h == Holder::Unit { unit_type: PLAYER, unit_id };
        let merging: Vec<u32> = items.items().filter(|i| worn(&i.holder) && matches!(i.place, Place::Equipped(_))).map(|i| i.id).collect();
        let held: Vec<Held<'_>> = items
            .items()
            .filter(|i| merging.contains(&i.id) || matches!(i.place, Place::Socket { parent } if merging.contains(&parent)))
            .map(|i| Held {
                id: i.id,
                code: i.code.as_ref().map(|c| c.as_str()),
                place: i.place,
                flags: i.flags,
                quality: i.quality,
                row: i.quality_row,
                names: i.names,
                tail: &i.tail,
                types: items.entry(i).map(|e| Types { charm: e.is_type("char"), gem: e.is_type("gem"), rune: e.is_type("rune"), weapon: e.is_type("weap") }),
                secondary_weapon: false,
            })
            .collect();
        if held.is_empty() {
            return Vec::new();
        }
        let mut totals = character_stats::totals(&[], &[], &held, &self.items, ops, None, &Default::default(), None);
        totals.retain(|&(_, value)| value != 0);
        totals
    }

    // The states of the other player units.
    /// Keep other players' states (unit type 0) for animation and movement rates. The initial 0xAA
    /// and updates 0xA7 / 0xA8 / 0xA9 include auras, curses and passive skills except states marked
    /// `nosend` in states.txt. A decode error leaves that unit's states unknown until its next 0xAA.
    fn on_other_state_message(&mut self, data: &[u8]) {
        let Some(header) = crate::wire::state_header::state_header(data).filter(|h| h.unit_type == PLAYER) else { return };
        if self.states.as_ref().and_then(UnitStates::unit) == Some((PLAYER, header.unit_id)) {
            return;
        }
        let widths = &self.widths;
        let states = self.others_states.entry(header.unit_id).or_insert_with(|| UnitStates::new(PLAYER, header.unit_id));
        match crate::native_profile::decode_state_message(data, |s| widths.get(&s).copied()) {
            Ok((message, _)) => states.apply(&message),
            Err(e) => {
                eprintln!("others-rate: player {} state message lost ({e}); its states are unknown until its next 0xAA", header.unit_id);
                states.lost();
            }
        }
        self.others_revision += 1;
    }

    pub(crate) fn forget_peer(&mut self, id: u32) {
        if self.others_states.remove(&id).is_some() {
            self.others_revision += 1;
        }
    }

    /// The summed state stats (`(stat, value)`, param 0 and every param) of another player unit; empty while its
    /// states are unknown (before its 0xAA, or after a lost message).
    pub fn unit_state_totals(&self, unit_id: u32) -> Vec<(u16, i32)> {
        let mut totals: BTreeMap<u16, i32> = BTreeMap::new();
        for s in self.others_states.get(&unit_id).and_then(UnitStates::stats).unwrap_or_default() {
            *totals.entry(s.stat).or_default() += s.value;
        }
        totals.into_iter().filter(|&(_, v)| v != 0).collect()
    }

    /// Whether the states of another player unit are known (its 0xAA arrived and no later message was lost).
    pub fn unit_states_known(&self, unit_id: u32) -> bool {
        self.others_states.get(&unit_id).is_some_and(|s| s.stats().is_some())
    }

    /// tcpip-mp 1212 (the duo script's `AwaitPartnerState`): the state ids another player unit holds now; None while its
    /// states are unknown (before its 0xAA, or after a lost message).
    pub fn unit_states(&self, unit_id: u32) -> Option<Vec<u16>> {
        let states = self.others_states.get(&unit_id).filter(|s| s.stats().is_some())?;
        Some((0..d2_gs::unit_states::STATE_LIMIT).filter(|&s| states.has(s)).collect())
    }

    /// Counts every change of the other player units' states.
    pub fn others_revision(&self) -> u64 {
        self.others_revision
    }

    /// Presentation-only boosted hireling Max Life, Strength, Dexterity, and 4 Resistances
    /// (`[Fire, Cold, Lightning, Poison]`) from server base values + equipped hireling items
    /// (`Holder::Unit { unit_type: 1, unit_id }`, body slots `1..=10` + socket fillers) + difficulty penalty and caps.
    /// Kill-switch: `D2R_HIRELING_STATS=0` disables and leaves raw base values / blank resistances.
    #[allow(clippy::too_many_arguments)]
    pub fn hireling_stats(
        &self,
        items: &LiveItems,
        unit: u32,
        level: Option<u32>,
        base_max_life_q8: Option<u32>,
        base_str: Option<u32>,
        base_dex: Option<u32>,
        base_resists: [Option<i32>; 4],
        difficulty: Option<usize>,
        expansion: Option<bool>,
    ) -> (Option<u32>, Option<u32>, Option<u32>, [Option<i32>; 4]) {
        if matches!(
            std::env::var("D2R_HIRELING_STATS").ok().as_deref().map(str::trim),
            Some("0" | "false" | "FALSE" | "off" | "OFF")
        ) {
            return (None, None, None, [None; 4]);
        }
        let Some(ops) = self.all_ops.as_ref() else {
            return (None, None, None, [None; 4]);
        };
        const UNIT_MONSTER: u8 = 1;
        let worn = |h: &Holder| *h == Holder::Unit { unit_type: UNIT_MONSTER, unit_id: unit };
        let merging: Vec<u32> = items
            .items()
            .filter(|i| {
                worn(&i.holder)
                    && i.last_action != d2_items::items::ItemAction::Unequip
                    && matches!(i.place, Place::Equipped(1..=10))
            })
            .map(|i| i.id)
            .collect();
        let held: Vec<Held<'_>> = items
            .items()
            .filter(|i| merging.contains(&i.id) || matches!(i.place, Place::Socket { parent } if merging.contains(&parent)))
            .map(|i| Held {
                id: i.id,
                code: i.code.as_ref().map(|c| c.as_str()),
                place: i.place,
                flags: i.flags,
                quality: i.quality,
                row: i.quality_row,
                names: i.names,
                tail: &i.tail,
                types: items.entry(i).map(|e| Types {
                    charm: e.is_type("char"),
                    gem: e.is_type("gem"),
                    rune: e.is_type("rune"),
                    weapon: e.is_type("weap"),
                }),
                secondary_weapon: false,
            })
            .collect();
        let lvl = level.and_then(|l| i32::try_from(l).ok());

        // 1. Boosted Max Life (stat 7, ValShift 8): base_maxhp + item maxhp + op 11 %maxhp + op 2 hp/lvl (no op 9 for monsters)
        let max_life = base_max_life_q8.and_then(|base_q8| {
            const MAXHP: u16 = 7;
            let inputs = ops.inputs(MAXHP);
            let src = Sources {
                base: Layer::Known(vec![StatValue { stat: MAXHP, param: 0, value: i32::try_from(base_q8).ok()? }]),
                items: item_layer(&held, &self.items, lvl, &|id| inputs.contains(&id)),
                states: Layer::Known(Vec::new()),
                level: lvl,
            };
            // Vitality increases maximum life only for player units.
            let life = src.vital_total(ops, VitalRates::default(), MAXHP)?;
            u32::try_from((life >> 8).max(0)).ok()
        });

        // 2. Boosted Strength (0) and Dexterity (2)
        let boosted_attr = |stat_id: u16, base_val: Option<u32>| -> Option<u32> {
            let b = i32::try_from(base_val?).ok()?;
            let inputs = ops.inputs(stat_id);
            let relevant = |id: u16| inputs.contains(&id);
            let src = Sources {
                base: Layer::Known(vec![StatValue { stat: stat_id, param: 0, value: b }]),
                items: item_layer(&held, &self.items, lvl, &relevant),
                states: Layer::Known(Vec::new()),
                level: lvl,
            };
            let v = src.reduce_stats(Some(ops), &[stat_id]).get(&stat_id).copied().flatten()?;
            u32::try_from(v.max(0)).ok()
        };
        let strength = boosted_attr(0, base_str);
        let dexterity = boosted_attr(2, base_dex);

        // 3. Four Resistances in HirelingView order: [Fire (39/40), Cold (43/44), Lightning (41/42), Poison (45/46)]
        const ELEMENTS: [(u16, u16); 4] = [(39, 40), (43, 44), (41, 42), (45, 46)];
        let penalty = difficulty.zip(expansion).and_then(|(d, exp)| {
            let row = if exp { [0, -40, -100] } else { [0, -20, -50] };
            row.get(d).copied()
        });
        let resists = std::array::from_fn(|i| {
            let (base_r, pen) = (base_resists[i]?, penalty?);
            let (res_id, max_id) = ELEMENTS[i];
            let (res_inputs, max_inputs) = (ops.inputs(res_id), ops.inputs(max_id));
            let relevant = |id: u16| res_inputs.contains(&id) || max_inputs.contains(&id);
            let src = Sources {
                base: Layer::Known(vec![StatValue { stat: res_id, param: 0, value: base_r }]),
                items: item_layer(&held, &self.items, lvl, &relevant),
                states: Layer::Known(Vec::new()),
                level: lvl,
            };
            let reduced = src.reduce_stats(Some(ops), &[res_id, max_id]);
            let total_r = reduced.get(&res_id).copied().flatten()?;
            let max_bonus = reduced.get(&max_id).copied().flatten()?;
            let cap = (75 + max_bonus).min(95);
            Some((total_r + pen).clamp(-100, cap))
        });

        (max_life, strength, dexterity, resists)
    }

    /// One raw message 0xA7 / 0xA8 / 0xA9 / 0xAA (`WorldEvent::UnitState`). A message for the player that does not
    /// decode makes its states unknown until its next 0xAA.
    /// The installed send width of one stat, for `crate::wire::state_cues` (the state
    /// messages of every unit).
    pub fn send_width(&self, stat: u16) -> Option<SendWidth> {
        self.widths.get(&stat).copied()
    }

    pub fn send_widths(&self) -> &BTreeMap<u16, SendWidth> {
        &self.widths
    }

    pub fn on_state_message(&mut self, data: &[u8]) {
        self.on_other_state_message(data);
        let Some(states) = self.states.as_mut() else { return };
        self.revision += 1;
        let rank_before = self.hammer_rank_current.then(|| Self::rank_state(states)).flatten();
        let widths = &self.widths;
        match crate::native_profile::decode_state_message(data, |s| widths.get(&s).copied()) {
            Ok((message, length)) => {
                let local = Some(message.unit()) == states.unit();
                if local && length != data.len() {
                    self.tiger_snapshot_current = false;
                } else if local && !self.tiger_unloaded && let StateMessage::All { states: lists, .. } = &message {
                    self.tiger_snapshot_current = self.tiger_assignment.as_ref()
                        .is_some_and(|ticket| message.unit() == (PLAYER, ticket.owner.0))
                        && lists.iter().filter(|(state, _)| *state == 122).take(2).count() <= 1;
                }
                states.apply(&message);
                if matches!(message, StateMessage::All { .. }) && Some(message.unit()) == states.unit() && self.act_loaded {
                    self.joined = true;
                }
            }
            Err(e) => {
                let unit = crate::wire::state_header::state_header(data).map(|h| h.unit());
                if unit.is_none() || unit == states.unit() {
                    eprintln!("resistances: player state message lost ({e})");
                    self.tiger_snapshot_current = false;
                    states.lost();
                    self.hammer_rank_current = false;
                }
            }
        }
        if self.hammer_rank_current {
            let rank_after = Self::rank_state(states);
            if rank_after != rank_before
                && (rank_before.is_some() || rank_after.is_some_and(|(command, shrine, stats)| command || shrine || !stats.is_empty()))
            {
                self.hammer_rank_current = false;
            }
        }
    }

    pub fn sources(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems) -> Sources {
        let player = self.states.as_ref().and_then(UnitStates::unit).map(|(_, id)| id);
        let (Some(player), true) = (player, self.joined) else {
            let why = "join not complete (local player's 0xAA after the join's 0x03)";
            return Sources { base: Layer::unknown(why), items: Layer::unknown(why), states: Layer::unknown(why), level: None };
        };
        let base = Element::ALL
            .iter()
            .flat_map(|e| {
                let (r, m) = e.stat_ids();
                [r, m]
            })
            .filter_map(|stat| attributes.get(&stat).map(|&raw| StatValue { stat, param: 0, value: raw as i32 }))
            .collect();
        Sources {
            base: Layer::Known(base),
            items: {
                let ops = self.ops.as_ref();
                let relevant = |id: u16| {
                    Element::ALL.iter().any(|e| [e.stat_ids().0, e.stat_ids().1].contains(&id)) || ops.is_some_and(|o| o.stats.contains_key(&id))
                };
                item_layer(&held_items(items, player, &self.charm_pages), &self.items, attributes.get(&u16::from(LEVEL)).map(|&v| v as i32), &relevant)
            },
            states: match self.states.as_ref().and_then(state_stats) {
                Some(stats) => Layer::Known(stats),
                None => Layer::unknown("a player state message was lost"),
            },
            level: attributes.get(&u16::from(LEVEL)).map(|&v| v as i32),
        }
    }

    /// The snapshot's totals: all unknown until every source is known.
    pub fn totals(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems) -> [ResistanceTotal; 4] {
        self.sources(attributes, items).reduce(self.ops.as_ref()).totals
    }

    /// The Advanced Stats totals (`character_stats::totals`): `(stat, value in itemstatcost units)` for every stat
    /// whose total is complete and nonzero, ascending; empty before the join completes, after a lost state message,
    /// or without the tables. `class` is the player's playerclass.txt id (`PlayerHud::class`).
    pub fn stat_totals(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Vec<(u16, i32)> {
        self.derived(attributes, items, class).stat_totals
    }

    /// Confirmed Strength and Dexterity totals (including a confirmed zero) for requirement checks.
    pub fn requirement_totals(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> [Option<i32>; 2] {
        self.derived(attributes, items, class).requirement_totals
    }

    /// [`Self::stat_totals`] plus the hidden stats the local passives complete (`character_stats::local_passive_totals`:
    /// Warmth's Regenerate Mana from the server's hard rank and the bonus stats), ascending; the Advanced Stats rows.
    /// A hidden stat whose skill level or sources are not all known keeps no row.
    pub fn advanced_totals(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, skills: &LocalSkills) -> Vec<(u16, i32)> {
        let mut rows = self.stat_totals(attributes, items, class);
        let passive = self.passive_rows(attributes, items, class, skills);
        // The local passive stats are hidden ones, so `stat_totals` never carries them; keep one row per stat anyway.
        rows.retain(|(s, _)| !passive.iter().any(|(p, _)| p == s));
        rows.extend(passive);
        rows.sort_by_key(|&(s, _)| s);
        rows
    }

    fn passive_instances(&self, skills: &LocalSkills) -> Vec<(u16, Instance)> {
        let Some(hidden) = self.hidden.as_ref() else { return Vec::new() };
        hidden.local_skills().into_iter().map(|id| (id, instance(skills, id))).collect()
    }

    fn passive_rows(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, skills: &LocalSkills) -> Vec<(u16, i32)> {
        let Some(hidden) = self.hidden.as_ref() else { return Vec::new() };
        let instances = self.passive_instances(skills);
        if instances.is_empty() {
            return Vec::new();
        }
        let key = ((self.revision, items.revision(), attributes.clone(), class), instances);
        let mut memo = self.passive_memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, rows)) = memo.as_ref().filter(|(k, _)| *k == key) {
            return rows.clone();
        }
        let rows = match self.joined_sources(attributes, items, class) {
            Some(j) => {
                let known = |id: u16| key.1.iter().find(|(s, _)| *s == id).map_or(Instance::Unknown, |&(_, i)| i);
                let has_state = |state: u16| self.states.as_ref().map(|t| t.has(state));
                character_stats::local_passive_totals(hidden, class, &known, &j.base, &j.states, &j.held, &self.items, j.ops, j.level, &has_state)
            }
            None => Vec::new(),
        };
        *memo = Some((key, rows.clone()));
        rows
    }

    /// The confirmed sources of the +skill stats
    /// `stats` (base, states and the item layer) behind the join gate of [`Self::stat_totals`], and whether the
    /// player has `state` (None: not known). An unknown item, an op row whose source stat is carried and that
    /// targets one of `stats`, or a replaced player with unstamped worn items: Err (as `local_passive_totals`).
    /// The last result is the number of item entries at the end of the returned values.
    pub(crate) fn skill_bonus_sources(
        &self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, stats: &[u16], state: Option<u16>,
    ) -> Result<(Vec<StatValue>, Option<bool>, usize), String> {
        let j = self.joined_sources(attributes, items, class).ok_or("join not complete or stat tables not read")?;
        if self.player_replaced && j.unstamped_worn {
            return Err("worn items not restamped after the player was replaced".into());
        }
        let feeds = |id: u16| stats.contains(&id) || j.ops.stats.get(&id).is_some_and(|o| o.targets.iter().any(|t| stats.contains(t)));
        let carried = match item_layer(&j.held, &self.items, j.level, &feeds) {
            Layer::Known(v) => v,
            Layer::Unknown(why) => return Err(format!("items: {why}")),
        };
        // Only the item layer can establish ownership of an unlearned skill.
        let item_count = carried.len();
        let values: Vec<StatValue> = j.base.iter().chain(&j.states).filter(|s| feeds(s.stat)).copied().chain(carried).collect();
        if let Some(v) = values.iter().find(|v| !stats.contains(&v.stat)) {
            return Err(format!("stat {} feeds a +skill stat through an op row (not ported)", v.stat));
        }
        Ok((values, state.and_then(|s| self.states.as_ref().map(|t| t.has(s))), item_count))
    }

    pub fn vendor_discount(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Option<i32> {
        self.derived(attributes, items, class).vendor_discount
    }

    /// The character sheet defense (`character_defense::defense`) behind the same join gate and sources as
    /// [`Self::stat_totals`]; `None` (a blank box) until every input is known and every rule it needs is ported.
    pub fn defense(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Option<i32> {
        self.derived(attributes, items, class).defense
    }

    /// Boosted Max Life / Max Mana / Max Stamina (and 8.8 Max Stamina) from installed tables
    /// and confirmed base/item/state sources; `None` for any vital whose sources are incomplete.
    pub fn vital_maxima(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> ([Option<u32>; 3], Option<u32>) {
        let d = self.derived(attributes, items, class);
        (d.vital_maxima, d.vital_max_stamina_q8)
    }

    /// Confirmed fire, lightning and cold skill damage stats, including a known zero.
    pub fn elemental_skill_damage_percent(
        &self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>,
    ) -> [Option<i32>; HoverElement::ALL.len()] {
        self.derived(attributes, items, class).elemental_skill_damage_percent
    }

    pub fn poison_skill_damage_percent(
        &self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>,
    ) -> Option<i32> {
        self.derived(attributes, items, class).poison_skill_damage_percent
    }

    pub fn skill_desc_stats(
        &self,
        attributes: &BTreeMap<u16, u32>,
        items: &LiveItems,
        class: Option<u8>,
        skills: &LocalSkills,
        live_vitals: [Option<u32>; 3],
    ) -> crate::presentation::skill_desc::SkillDescStats {
        let instances = self.passive_instances(skills);
        let items_rev = items.revision();
        {
            let memo = self.skill_desc_memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some((k, cached)) = memo.as_ref()
                && k.0.0 == self.revision
                && k.0.1 == items_rev
                && k.0.3 == class
                && k.2 == live_vitals
                && k.1 == instances
                && k.0.2 == *attributes
            {
                return cached.clone();
            }
        }
        #[cfg(test)]
        self.skill_desc_builds.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let stat_ids = self.items.stat_ids_lower();
        let base: BTreeMap<u16, i32> = attributes.iter().map(|(&id, &raw)| (id, raw as i32)).collect();
        let derived = self.derived(attributes, items, class);
        let stats = if !derived.skill_desc_joined {
            crate::presentation::skill_desc::SkillDescStats {
                joined: false,
                stat_ids,
                base,
                accr: BTreeMap::new(),
                hidden: BTreeSet::new(),
            }
        } else {
            let mut accr = derived.skill_desc_accr;
            let mut hidden = derived.skill_desc_hidden;
            for (id, value) in self.passive_rows(attributes, items, class, skills) {
                if !matches!(id, 7 | 9 | 11) {
                    accr.insert(id, value);
                    hidden.remove(&id);
                }
            }
            if !hidden.is_empty()
                && let Some(ops) = self.all_ops.as_ref()
            {
                loop {
                    let mut added = Vec::new();
                    for (&src, op) in &ops.stats {
                        if hidden.contains(&src) {
                            for &target in &op.targets {
                                if !hidden.contains(&target) {
                                    added.push(target);
                                }
                            }
                        }
                    }
                    if added.is_empty() {
                        break;
                    }
                    for target in added {
                        accr.remove(&target);
                        hidden.insert(target);
                    }
                }
            }
            for (id, live) in [6u16, 8, 10].into_iter().zip(live_vitals) {
                if let Some(v) = live {
                    accr.insert(id, whole_to_q8(v));
                    hidden.remove(&id);
                } else if !accr.contains_key(&id) {
                    hidden.insert(id);
                }
            }
            crate::presentation::skill_desc::SkillDescStats { joined: true, stat_ids, base, accr, hidden }
        };
        let key = ((self.revision, items_rev, attributes.clone(), class), instances, live_vitals);
        let mut memo = self.skill_desc_memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        *memo = Some((key, stats.clone()));
        stats
    }

    /// FCR for the local hero's cast presentation, including a known zero.
    pub fn faster_cast_rate(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Option<u32> {
        let j = self.joined_sources(attributes, items, class)?;
        let stat = self.items.stat_id("item_fastercastrate")?;
        if j.unstamped_worn || j.hidden.contains(&stat) {
            return None;
        }
        let rate = character_attack::total(&j.base, &j.states, &j.held, &self.items, j.ops, j.level, stat).ok()?;
        u32::try_from(rate).ok()
    }

    /// The local hero's known chance to pierce, in percent: [every missile, more for thrown weapons only].
    pub fn pierce(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> [i32; 2] {
        let Some(j) = self.joined_sources(attributes, items, class) else { return [0; 2] };
        let ids = self.pierce_stats();
        let plain: Vec<StatValue> = j.states.iter().filter(|s| s.param == 0).copied().collect();
        let total = |stat: u16| character_attack::total(&j.base, &plain, &j.held, &self.items, j.ops, j.level, stat).unwrap_or(0);
        [ids.iter().map(|&id| total(id)).sum(), j.states.iter().filter(|s| s.param != 0 && ids.contains(&s.stat)).map(|s| s.value).sum()]
    }

    /// [`Self::pierce`] of another player, from its worn items and states.
    pub fn unit_pierce(&self, items: &LiveItems, unit_id: u32) -> [i32; 2] {
        let ids = self.pierce_stats();
        let mut out = [self.unit_item_totals(items, unit_id).iter().filter(|(id, _)| ids.contains(id)).map(|&(_, v)| v).sum(), 0];
        for s in self.others_states.get(&unit_id).and_then(UnitStates::stats).unwrap_or_default() {
            if ids.contains(&s.stat) {
                out[usize::from(s.param != 0)] += s.value;
            }
        }
        out
    }

    fn pierce_stats(&self) -> Vec<u16> {
        ["item_pierce", "skill_pierce"].iter().filter_map(|name| self.items.stat_id(name)).collect()
    }

    /// Confirmed `attackrate` (stat 68, Burst of Speed, Fanaticism, Decrepify, Chilled, ...), for attack timing.
    pub fn attack_rate(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Option<i32> {
        self.animation_rate(attributes, items, class, "attackrate", 68)
    }

    /// Confirmed `other_animrate` (stat 69), for sequences without `UseAttackRate`.
    pub fn other_anim_rate(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Option<i32> {
        self.animation_rate(attributes, items, class, "other_animrate", 69)
    }

    /// A rate stat over base (100 when `0x1D..0x1F` omits it), skill states and worn items.
    fn animation_rate(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, name: &str, id: u16) -> Option<i32> {
        let j = self.joined_sources(attributes, items, class)?;
        let stat = self.items.stat_id(name).unwrap_or(id);
        if j.unstamped_worn || j.hidden.contains(&stat) {
            return None;
        }
        let base_present = attributes.contains_key(&stat);
        let total = character_attack::total(&j.base, &j.states, &j.held, &self.items, j.ops, j.level, stat).ok()?;
        Some(if base_present { total } else { 100 + total })
    }

    fn derived(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Derived {
        let same = |k: &StatInputs| k.0 == self.revision && k.1 == items.revision() && k.2 == *attributes && k.3 == class;
        let mut memo = self.memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, derived)) = memo.as_ref().filter(|(k, _)| same(k)) {
            return derived.clone();
        }
        let derived = self.compute(attributes, items, class);
        *memo = Some(((self.revision, items.revision(), attributes.clone(), class), derived.clone()));
        derived
    }

    /// The sheet attack rating of the left and right mouse skill (`character_attack::attack_rating`) behind the same
    /// join gate and sources as [`Self::stat_totals`]; `None` (a blank value) for a side without a skill, before the
    /// join completes, or while any input is unknown or a rule it needs is not ported. Whether the row draws at all
    /// is the skill's `descatt` gate (`character_panel::attack`).
    #[cfg(test)]
    pub fn attack_ratings(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, skills: &LocalSkills, sides: [Option<u16>; 2]) -> [Option<u32>; 2] {
        self.character_hands(attributes, items, class, skills, sides, None).ratings
    }

    /// The sheet damage range (min, max) of the left and right mouse skill (`character_damage::damage_range`), with
    /// the same gate, sources and memo as [`Self::attack_ratings`]; `None` (a blank value) likewise. Whether the row
    /// draws is the skill's `descdam` gate (`character_panel::attack`).
    #[cfg(test)]
    pub fn attack_damages(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, skills: &LocalSkills, sides: [Option<u16>; 2]) -> [Option<[u32; 2]>; 2] {
        self.character_hands(attributes, items, class, skills, sides, None).damages
    }

    pub(crate) fn character_hands(
        &self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, skills: &LocalSkills,
        sides: [Option<u16>; 2], expansion: Option<bool>,
    ) -> Hands {
        self.character_hands_with_ranks(attributes, items, class, skills, sides, expansion, None)
    }

    /// When the server sent only `0x94`
    /// hard ranks (no `0x21` yet) or equipment changed after `0x21`, resolve the exact effective level from
    /// `skill_ui_bonus` (`D2R_SKILL_LEVEL_BONUS=0` disables).
    pub fn character_hands_with_ranks(
        &self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>, skills: &LocalSkills,
        sides: [Option<u16>; 2], expansion: Option<bool>, effective_ranks: Option<&[(u16, u16)]>,
    ) -> Hands {
        let bonus_on = std::env::var("D2R_SKILL_LEVEL_BONUS").as_deref() != Ok("0");
        let level = |id: u16| match skills.skill(id).map(|s| s.effective()) {
            Some(Effective::Exact(l)) => SkillLevel::Exact(i32::from(l)),
            other => {
                if bonus_on
                    && let Some(&(_, r)) = effective_ranks.and_then(|ranks| ranks.iter().find(|&&(k, _)| k == id))
                    && r > 0
                {
                    return SkillLevel::Exact(i32::from(r));
                }
                match other {
                    Some(Effective::HardOnly(h)) if h > 0 => SkillLevel::AtLeastOne,
                    // Innate Attack (0) and Throw (2) are universal skills absent from 0x94 on newbie
                    // joins and when omitted by 1.14d class skill lists; once the skill list is confirmed
                    // they evaluate at innate rank 1 (neither has skill-level scaling).
                    None if skills.list_received()
                        && matches!(id, character_damage::ATTACK | crate::weapon_mastery::THROW) =>
                    {
                        SkillLevel::Exact(1)
                    }
                    _ => SkillLevel::Unknown,
                }
            }
        };
        let sides: Sides = sides.map(|s| s.map(|id| (id, level(id))));
        let multiple_shot = if sides.iter().flatten().any(|(id, _)| *id == character_damage::GUIDED_ARROW) {
            guided_arrow_synergy(skills)
        } else {
            None
        };
        let hammer = sides.iter().flatten().any(|(id, _)| *id == BLESSED_HAMMER)
            .then(|| self.hammer_selection(skills, expansion)).flatten();
        let claw = if class != Some(6) || expansion != Some(true) {
            ClawContext::Outside
        } else {
            let owner = self.states.as_ref().and_then(UnitStates::unit).map(|(_, id)| id);
            if owner.is_some() && skills.player_id() == owner && skills.list_received()
                && skills.skill(252).is_none_or(|s| s.effective() == Effective::Exact(0))
            {
                ClawContext::KnownZero
            } else {
                ClawContext::NeedsState
            }
        };
        let descdam5_synergies: [Option<Vec<(u16, Option<u8>)>>; 2] = sides.map(|side| {
            let (rules, (skill, _)) = (self.damage_rules.as_ref()?, side?);
            let ids = character_damage::descdam5_synergy_ids(rules, skill)?;
            if !skills.list_received() {
                return Some(ids.into_iter().map(|id| (id, None)).collect());
            }
            Some(ids.into_iter().map(|id| {
                let hard = match skills.skill(id) {
                    None => Some(0),
                    Some(s) => match s.hard {
                        HardRank::Known(r) => Some(r),
                        _ => None,
                    },
                };
                (id, hard)
            }).collect())
        });
        let key = ((self.revision, items.revision(), attributes.clone(), class), sides, multiple_shot, hammer, claw, descdam5_synergies.clone());
        let mut memo = self.attack_memo.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some((_, hands)) = memo.as_ref().filter(|(k, _)| *k == key) {
            return *hands;
        }
        let hands = self.compute_attack(attributes, items, class, sides, multiple_shot, hammer, claw, &descdam5_synergies);
        *memo = Some((key, hands));
        hands
    }

    /// Whether the local player's merging items grant `skill` an unlearned instance
    /// ([`character_stats::item_grants_skill`]); None before the player is known.
    pub fn item_grants_skill(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, skill: u16, own_class_skill: bool) -> Option<bool> {
        let player = self.states.as_ref().and_then(UnitStates::unit).map(|(_, id)| id)?;
        let level = attributes.get(&u16::from(LEVEL)).map(|&v| v as i32);
        let held = held_items(items, player, &self.charm_pages);
        character_stats::item_grants_skill(&held, &self.items, level, skill, own_class_skill)
    }

    /// Every skill granted by merging equipped items (stat 97 o-skills and
    /// own-class stat 107 single-skill bonuses) with positive total; None before the player or item layer is known.
    pub fn granted_oskills(
        &self,
        attributes: &BTreeMap<u16, u32>,
        items: &LiveItems,
        is_own_class: impl Fn(u16) -> bool,
    ) -> Option<std::collections::BTreeSet<u16>> {
        let player = self.states.as_ref().and_then(UnitStates::unit).map(|(_, id)| id)?;
        let level = attributes.get(&u16::from(LEVEL)).map(|&v| v as i32);
        let held = held_items(items, player, &self.charm_pages);
        character_stats::granted_oskills(&held, &self.items, level, is_own_class)
    }

    /// The joined sources: base attributes, state stats, held items, level, hidden passive stats and every op row;
    /// `None` before the join completes, after a lost state message, or without the tables.
    fn joined_sources<'i>(&self, attributes: &BTreeMap<u16, u32>, items: &'i LiveItems, class: Option<u8>) -> Option<Joined<'i, '_>> {
        let player = self.states.as_ref().and_then(UnitStates::unit).map(|(_, id)| id);
        let (Some(player), true, Some(ops), Some(hidden)) = (player, self.joined, self.all_ops.as_ref(), self.hidden.as_ref()) else {
            return None;
        };
        let states = self.states.as_ref().and_then(state_stats)?;
        // Every attribute is a base value (`resistance_feed` module note); an absent one is 0.
        let base: Vec<StatValue> = attributes.iter().map(|(&stat, &raw)| StatValue { stat: u16::from(stat), param: 0, value: raw as i32 }).collect();
        let level = attributes.get(&u16::from(LEVEL)).map(|&v| v as i32);
        let held = held_items(items, player, &self.charm_pages);
        let hidden = character_stats::hidden_for(hidden, class, &held, &self.items, level);
        let unstamped_worn = self.player_replaced && items.items().any(|item| {
            item.holder == Holder::Own && matches!(item.place, Place::Equipped(_) | Place::Bag { .. })
        });
        Some(Joined { base, states, held, level, hidden, ops, unstamped_worn })
    }

    fn compute_skill_desc_base(
        &self,
        attributes: &BTreeMap<u16, u32>,
        j: &Joined<'_, '_>,
        stat_totals: &[(u16, i32)],
        vital_maxima: [Option<u32>; 3],
        vital_max_stamina_q8: Option<u32>,
    ) -> (BTreeMap<u16, i32>, BTreeSet<u16>) {
        let mut accr: BTreeMap<u16, i32> = stat_totals.iter().copied().collect();
        let mut hidden: BTreeSet<u16> = j.hidden.clone();
        match item_layer(&j.held, &self.items, j.level, &|_| true) {
            Layer::Known(all_items) => {
                let mut candidates: BTreeSet<u16> = attributes.keys().copied().collect();
                candidates.extend(j.states.iter().map(|s| s.stat));
                candidates.extend(all_items.iter().map(|s| s.stat));
                let carried: Vec<u16> = candidates.iter().copied().collect();
                for s in carried {
                    if let Some(op) = j.ops.stats.get(&s) {
                        candidates.extend(op.targets.iter().copied());
                    }
                }
                let to_check: Vec<u16> = candidates
                    .into_iter()
                    .filter(|id| !matches!(id, 7 | 9 | 11) && !accr.contains_key(id) && !hidden.contains(id))
                    .collect();
                if !to_check.is_empty() {
                    let sources = Sources {
                        base: Layer::Known(j.base.clone()),
                        items: Layer::Known(all_items),
                        states: Layer::Known(j.states.clone()),
                        level: j.level,
                    };
                    for (id, total) in sources.reduce_stats(Some(j.ops), &to_check) {
                        match total {
                            Some(v) => {
                                accr.insert(id, v);
                            }
                            None => {
                                hidden.insert(id);
                            }
                        }
                    }
                }
            }
            Layer::Unknown(_) => {
                if matches!(item_layer(&j.held, &self.items, j.level, &|_| false), Layer::Unknown(_)) {
                    accr.clear();
                    hidden.extend(self.items.stat_ids_lower().values().copied());
                    hidden.extend(attributes.keys().copied());
                    hidden.extend([6u16, 7, 8, 9, 10, 11]);
                } else {
                    let mut candidates: BTreeSet<u16> = attributes.keys().copied().collect();
                    candidates.extend(j.states.iter().map(|s| s.stat));
                    candidates.extend(crate::resistance_items::listed_stats(&j.held));
                    candidates.extend(self.items.base_stat_ids(&j.held));
                    candidates.extend(self.items.gem_stat_ids().iter().copied());
                    candidates.extend(self.items.set_stat_ids(&j.held));
                    let equipped_sets = j.held.iter().filter(|h| {
                        matches!(h.place, Place::Equipped(1..=12))
                            && h.quality == Some(d2_items::items::ItemQuality::Set)
                    }).count();
                    if equipped_sets >= 2 {
                        for &id in self.items.stat_ids_lower().values() {
                            if !matches!(id, 6 | 7 | 8 | 9 | 10 | 11) {
                                candidates.insert(id);
                            }
                        }
                    }
                    let carried: Vec<u16> = candidates.iter().copied().collect();
                    for s in carried {
                        if let Some(op) = j.ops.stats.get(&s) {
                            candidates.extend(op.targets.iter().copied());
                        }
                    }
                    for id in candidates {
                        if matches!(id, 7 | 9 | 11) || accr.contains_key(&id) || hidden.contains(&id) {
                            continue;
                        }
                        match character_attack::total(&j.base, &j.states, &j.held, &self.items, j.ops, j.level, id) {
                            Ok(total) => {
                                if total != 0 || attributes.contains_key(&id) {
                                    accr.insert(id, total);
                                }
                            }
                            Err(_) => {
                                hidden.insert(id);
                            }
                        }
                    }
                }
            }
        }
        let max_vitals = [
            (7u16, vital_maxima[0].map(whole_to_q8)),
            (9u16, vital_maxima[1].map(whole_to_q8)),
            (
                11u16,
                vital_max_stamina_q8
                    .map(|q8| i32::try_from(q8).unwrap_or(i32::MAX))
                    .or_else(|| vital_maxima[2].map(whole_to_q8)),
            ),
        ];
        for (id, value) in max_vitals {
            match value {
                Some(v) => {
                    accr.insert(id, v);
                    hidden.remove(&id);
                }
                None => {
                    accr.remove(&id);
                    hidden.insert(id);
                }
            }
        }
        (accr, hidden)
    }

    fn compute(&self, attributes: &BTreeMap<u16, u32>, items: &LiveItems, class: Option<u8>) -> Derived {
        #[cfg(test)]
        self.derived_computes.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let Some(j) = self.joined_sources(attributes, items, class) else { return Derived::default() };
        const ITEM_REDUCED_PRICES: u16 = 87;
        let requested = self.widths.contains_key(&ITEM_REDUCED_PRICES).then_some(ITEM_REDUCED_PRICES);
        let mut stat_totals = character_stats::totals(&j.base, &j.states, &j.held, &self.items, j.ops, j.level, &j.hidden, requested);
        let vendor_discount = requested.and_then(|id| stat_totals.iter().find(|(s, _)| *s == id).map(|&(_, value)| value));
        stat_totals.retain(|&(_, value)| value != 0);
        let requirement_totals = [0u16, 2].map(|stat| {
            (!j.hidden.contains(&stat) && !j.ops.inputs(stat).iter().any(|s| j.hidden.contains(s)))
                .then(|| character_attack::total(&j.base, &j.states, &j.held, &self.items, j.ops, j.level, stat).ok())
                .flatten()
        });
        let has = |state: u16| self.states.as_ref().is_some_and(|s| s.has(state));
        let defense = character_defense::defense(&self.defense_rules, &j.base, &j.states, &j.held, &self.items, j.ops, j.level, &j.hidden, has);
        let elemental_skill_damage_percent = HoverElement::ALL.map(|element| {
            self.items.stat_id(element.mastery_stat())
                .filter(|stat| !j.hidden.contains(stat))
                .and_then(|stat| character_attack::total(&j.base, &j.states, &j.held, &self.items, j.ops, j.level, stat).ok())
        });
        let poison_skill_damage_percent = self.items.stat_id("passive_pois_mastery")
            .filter(|stat| !j.hidden.contains(stat))
            .and_then(|stat| character_attack::total(&j.base, &j.states, &j.held, &self.items, j.ops, j.level, stat).ok());
        let (vital_maxima, vital_max_stamina_q8) = self.vitals_rules.as_ref().map_or(([None; 3], None), |vr| {
            character_stats::vital_maxima(vr, class, &j.base, &j.states, &j.held, &self.items, j.ops, j.level, &j.hidden)
        });
        let (skill_desc_accr, skill_desc_hidden) =
            self.compute_skill_desc_base(attributes, &j, &stat_totals, vital_maxima, vital_max_stamina_q8);
        Derived {
            stat_totals,
            requirement_totals,
            vendor_discount,
            defense: defense.ok(),
            elemental_skill_damage_percent,
            poison_skill_damage_percent,
            vital_maxima,
            vital_max_stamina_q8,
            skill_desc_joined: true,
            skill_desc_accr,
            skill_desc_hidden,
        }
    }

    fn compute_attack(
        &self,
        attributes: &BTreeMap<u16, u32>,
        items: &LiveItems,
        class: Option<u8>,
        sides: Sides,
        multiple_shot: Option<u8>,
        hammer: Option<HammerSelection>,
        claw: ClawContext,
        descdam5_synergies: &[Option<Vec<(u16, Option<u8>)>>; 2],
    ) -> Hands {
        if self.attack_rules.is_none() && self.damage_rules.is_none() {
            return Hands::default();
        }
        let Some(j) = self.joined_sources(attributes, items, class) else { return Hands::default() };
        // Resolve the actual equipped item's installed type chain, including both Equiv links.
        let entry = |id| items.items().find(|item| item.id == id).and_then(|item| items.entry(item));
        let is_type = |id, code: &str| entry(id).filter(|entry| !entry.type_chain.is_empty()).map(|entry| entry.is_type(code));
        let primary_type = |id| entry(id).map(|entry| entry.type_code.as_str());
        let mastery = MasteryInputs {
            claw,
            rules: self.weapon_mastery.as_ref(),
            states: self.states.as_ref(),
            primary_type: &primary_type,
            is_type: &is_type,
            current_weapon: !j.unstamped_worn,
        };
        let ratings = sides.map(|side| {
            let (rules, (skill, level)) = (self.attack_rules.as_ref()?, side?);
            character_attack::attack_rating(Some(&mastery), rules, skill, level, class, &j.base, &j.states, &j.held, &self.items, j.ops, j.level, &j.hidden, self.defense_rules.dex_min)
                .ok()
        });
        let skill_is_type = |id, code: &str| entry(id).map(|entry| entry.is_type(code));
        let damages = [0usize, 1].map(|idx| {
            let (rules, (skill, level)) = (self.damage_rules.as_ref()?, sides[idx]?);
            if skill == BLESSED_HAMMER {
                return self.hammer_damage(rules, class, level, hammer?, &j);
            }
            if let Some(res) = character_damage::descdam5_spell_range(
                rules,
                skill,
                level,
                |syn_id| {
                    descdam5_synergies[idx]
                        .as_ref()?
                        .iter()
                        .find(|&&(id, _)| id == syn_id)
                        .and_then(|&(_, rank)| rank)
                },
                &j.base,
                &j.states,
                &j.held,
                &self.items,
                j.ops,
                j.level,
                &j.hidden,
            ) {
                if let Err(ref why) = res && std::env::var_os("D2R_HAND").is_some() {
                    eprintln!("damage-err: skill={skill} level={level:?} why={why}");
                }
                return res.ok();
            }
            let res = character_damage::damage_range(Some(&mastery), rules, skill, level, multiple_shot, class, &j.base, &j.states, &j.held, &self.items, j.ops, j.level, &j.hidden, &skill_is_type);
            if let Err(ref why) = res && std::env::var_os("D2R_HAND").is_some() {
                eprintln!("damage-err: skill={skill} level={level:?} why={why}");
            }
            res.ok()
        });
        Hands { ratings, damages }
    }
}

/// Guided Arrow uses the local learned instance and Multiple Shot's unmodified hard rank. The
/// installed tables contain Multiple Shot charges. A 0x94 row has no owner, even when a
/// skill appears there only once, so a present Multiple Shot needs a local 0x21 confirmation.
fn guided_arrow_synergy(skills: &LocalSkills) -> Option<u8> {
    use character_damage::{GUIDED_ARROW, MULTIPLE_SHOT};
    if !skills.list_received()
        || !skills.skill(GUIDED_ARROW).is_some_and(|s| {
            matches!(s.hard, HardRank::Known(rank) if rank > 0)
                && matches!(s.bonus, Bonus::Reported { .. })
        })
    {
        return None;
    }
    match skills.skill(MULTIPLE_SHOT) {
        None => Some(0),
        Some(s) if matches!(s.bonus, Bonus::Reported { .. }) => match s.hard {
            HardRank::Known(rank) => Some(rank),
            _ => None,
        },
        Some(_) => None,
    }
}

/// The server's view of the local player's instance of `skill` (`character_stats::Instance`): the 0x94 list must
/// have arrived; a current 0x21 bonus is kept for the cross-check.
fn instance(skills: &LocalSkills, skill: u16) -> Instance {
    if !skills.list_received() {
        return Instance::Unknown;
    }
    match skills.skill(skill) {
        None => Instance::Absent,
        Some(s) => match (&s.hard, s.bonus) {
            (HardRank::Known(rank), Bonus::Reported { value, may_be_stale: false }) => Instance::Hard { rank: *rank, bonus: Some(value) },
            (HardRank::Known(rank), _) => Instance::Hard { rank: *rank, bonus: None },
            _ => Instance::Unknown,
        },
    }
}

/// [`ResistanceFeed::joined_sources`]'s sources.
struct Joined<'i, 'f> {
    base: Vec<StatValue>,
    states: Vec<StatValue>,
    held: Vec<Held<'i>>,
    level: Option<i32>,
    hidden: std::collections::BTreeSet<u16>,
    ops: &'f OpRules,
    unstamped_worn: bool,
}

#[cfg(test)]
mod statecols_tests;
#[cfg(test)]
mod native_resists_tests;
#[cfg(all(test, feature = "world"))]
#[path = "resistance_feed/ward_receipts.rs"]
mod ward96;

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::skill_packets::{SkillEntry, SkillPacket};

    /// Authored rows in the installed column layout (widths match the installed resistance rows: 9 bits, signed).
    const ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                       level\t12\t0\t7\t\t0\t\t\t\t\t\t\n\
                       fireresist\t39\t1\t9\t\t0\t\t\t\t\t\t\n\
                       maxfireresist\t40\t1\t9\t\t0\t\t\t\t\t\t\n";

    /// 0xAA for unit (0, `id`): state 83 with the given stats, or no state.
    fn all_states(id: u32, stats: &[(u16, i32)]) -> Vec<u8> {
        let mut bits: Vec<bool> = Vec::new();
        let mut put = |v: u32, n: usize| bits.extend((0..n).map(|i| v >> i & 1 == 1));
        if !stats.is_empty() {
            put(83, 8);
            put(1, 1);
            for &(s, v) in stats {
                put(u32::from(s), 9);
                put(v as u32 & 0x1FF, 9);
            }
            put(0x1FF, 9);
        }
        put(0xFF, 8);
        let mut stream = vec![0u8; bits.len().div_ceil(8)];
        for (i, b) in bits.iter().enumerate() {
            stream[i / 8] |= u8::from(*b) << (i % 8);
        }
        let mut m = vec![0xAA, PLAYER];
        m.extend(id.to_le_bytes());
        m.push((7 + stream.len()) as u8);
        m.extend(stream);
        m
    }

    /// Packs `(value, bit count)` fields LSB first, as the state messages do.
    fn pack(fields: &[(u32, usize)]) -> Vec<u8> {
        let bits: Vec<bool> = fields.iter().flat_map(|&(v, n)| (0..n).map(move |i| v >> i & 1 == 1)).collect();
        let mut stream = vec![0u8; bits.len().div_ceil(8)];
        for (i, b) in bits.iter().enumerate() {
            stream[i / 8] |= u8::from(*b) << (i % 8);
        }
        stream
    }

    /// A stat list (9-bit ids and values, the installed resistance widths) with its 0x1FF end.
    fn stat_list(stats: &[(u16, i32)]) -> Vec<(u32, usize)> {
        stats.iter().flat_map(|&(s, v)| [(u32::from(s), 9), (v as u32 & 0x1FF, 9)]).chain([(0x1FF, 9)]).collect()
    }

    /// 0xAA for unit (0, `id`) with one state and its list.
    fn all_with(id: u32, state: u8, stats: &[(u16, i32)]) -> Vec<u8> {
        let mut fields = vec![(u32::from(state), 8), (1, 1)];
        fields.extend(stat_list(stats));
        fields.push((0xFF, 8));
        let stream = pack(&fields);
        let mut m = vec![0xAA, PLAYER];
        m.extend(id.to_le_bytes());
        m.push((7 + stream.len()) as u8);
        m.extend(stream);
        m
    }

    /// 0xA8 (state with its list) for unit (0, `id`).
    fn set_state(id: u32, state: u8, stats: &[(u16, i32)]) -> Vec<u8> {
        let stream = pack(&stat_list(stats));
        let mut m = vec![0xA8, PLAYER];
        m.extend(id.to_le_bytes());
        m.push((8 + stream.len()) as u8);
        m.push(state);
        m.extend(stream);
        m
    }

    /// 0xA7 (state on, no list) or 0xA9 (state off) for unit (0, `id`).
    fn state_flag(op: u8, id: u32, state: u8) -> Vec<u8> {
        let mut m = vec![op, PLAYER];
        m.extend(id.to_le_bytes());
        m.push(state);
        m
    }

    #[test]
    fn a_bonus_sent_with_a_set_state_is_not_counted_twice() {
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.act_loaded();
        feed.player_assigned(5);
        feed.on_state_message(&all_with(5, 165, &[(39, 25)]));
        feed.on_state_message(&set_state(5, 181, &[(39, 7)]));
        let stats = state_stats(feed.states.as_ref().unwrap()).unwrap();
        assert_eq!(stats, [StatValue { stat: 39, param: 0, value: 7 }]);
    }

    #[test]
    #[ignore = "requires installed D2R build 95032 (D2R_GAME_FILES)"]
    fn installed_d2r_95032_feed_uses_compiled_ids_and_native_masteries() {
        let files = d2r_assets::gamefiles::require();
        assert_eq!(crate::native_profile::installed_profile().unwrap().build, 95032);
        let columns = ServerColumns::read_d2r(files).unwrap();
        let feed = ResistanceFeed::load_with_columns(files, &columns);
        assert_eq!(feed.items.stat_id("passive_mastery_gethit_rate"), Some(212));
        assert_eq!(feed.items.stat_id("passive_mastery_attack_speed"), Some(213));
        assert_eq!(feed.items.stat_id("item_extra_stack"), Some(254));
        assert_eq!(feed.send_width(212), Some(SendWidth { bits: 11, param_bits: 16, signed: true }));
        assert!(feed.weapon_mastery.is_some(), "installed numbering and compiled item types");
    }

    #[test]
    fn d2r_state_widths_and_mastery_numbering_follow_the_writer() {
        use crate::server_stats::tests::native_files;
        use weapon_mastery::Numbering;

        let native = ServerColumns::read_d2r(&native_files()).unwrap();
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        assert_eq!(feed.select_state_columns(&native), Some(Numbering::Installed));
        let layout = |feed: &ResistanceFeed, numbering| weapon_mastery::wire_layout(
            numbering,
            |name| weapon_mastery::STATS.into_iter().find(|&(key, _)| key == name).map(|(_, id)| id),
            |id| feed.send_width(id),
        );
        assert!(layout(&feed, Numbering::Installed));
        assert!(!layout(&feed, Numbering::Classic));
        feed.player_assigned(5);
        feed.on_state_message(&all_states(5, &[(39, -137), (41, 77)]));
        assert_eq!(feed.states.as_ref().unwrap().stats().unwrap(), vec![
            StateStat { stat: 39, param: 0, value: -137 },
            StateStat { stat: 41, param: 0, value: 77 },
        ]);
        // A 16-bit param and a signed 11-bit value, followed by another signed stat.
        let stream = pack(&[(342, 9), (0x1234, 16), (0x7ff, 11), (39, 9), (0x1ff, 9), (511, 9)]);
        let mut packet = vec![0xA8, PLAYER, 5, 0, 0, 0, (8 + stream.len()) as u8, 83];
        packet.extend(stream);
        feed.on_state_message(&packet);
        assert_eq!(feed.states.as_ref().unwrap().stats().unwrap(), vec![
            StateStat { stat: 342, param: 0x1234, value: -1 },
            StateStat { stat: 39, param: 0, value: -1 },
        ]);

        let mut widths = feed.widths.clone();
        for id in 342..=348 {
            widths.get_mut(&id).unwrap().param_bits = 8;
        }
        let classic = ServerColumns::Classic {
            items: Default::default(), durability_percent: false, state_widths: Ok(widths),
        };
        assert_eq!(feed.select_state_columns(&classic), Some(Numbering::Classic));
        assert!(layout(&feed, Numbering::Classic));
        assert!(!layout(&feed, Numbering::Installed));
        assert_eq!(feed.select_state_columns(&ServerColumns::Missing("test".into())), None);
        assert!(feed.widths.is_empty());
    }

    /// The other players' state stat lists (speed stats 67 / 68 / 105 at the installed widths: 10, 10
    /// and 9 bits, signed), per unit, from their 0xAA and the later 0xA7 / 0xA8 / 0xA9. Table-driven: each step is one
    /// message and the expected totals and known flag of unit 7 afterwards.
    #[test]
    fn other_player_state_totals_follow_their_state_messages() {
        const RATE_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                level\t12\t0\t7\t\t0\t\t\t\t\t\t\n\
                                velocitypercent\t67\t1\t10\t\t0\t\t\t\t\t\t\n\
                                attackrate\t68\t1\t10\t\t0\t\t\t\t\t\t\n\
                                item_fastercastrate\t105\t1\t9\t\t0\t\t\t\t\t\t\n";
        let width = |s: u16| if s == 105 || s == 12 { 9 } else { 10 };
        let list = |stats: &[(u16, i32)]| -> Vec<(u32, usize)> {
            stats.iter().flat_map(|&(s, v)| [(u32::from(s), 9), (v as u32 & ((1 << width(s)) - 1), width(s))]).chain([(0x1FF, 9)]).collect()
        };
        let all = |unit_type: u8, id: u32, states: &[(u8, Option<&[(u16, i32)]>)]| {
            let mut fields = Vec::new();
            for &(state, stats) in states {
                fields.push((u32::from(state), 8));
                fields.push((u32::from(stats.is_some()), 1));
                fields.extend(stats.map(list).unwrap_or_default());
            }
            fields.push((0xFF, 8));
            let stream = pack(&fields);
            let mut m = vec![0xAA, unit_type];
            m.extend(id.to_le_bytes());
            m.push((7 + stream.len()) as u8);
            m.extend(stream);
            m
        };
        let set = |unit_type: u8, id: u32, state: u8, stats: &[(u16, i32)]| {
            let stream = pack(&list(stats));
            let mut m = vec![0xA8, unit_type];
            m.extend(id.to_le_bytes());
            m.push((8 + stream.len()) as u8);
            m.push(state);
            m.extend(stream);
            m
        };
        // A stat without a send width (fire resist 39 is not in RATE_ISC): the message does not decode.
        let undecodable = {
            let stream = pack(&[(39, 9), (5, 9), (0x1FF, 9)]);
            let mut m = vec![0xA8, PLAYER];
            m.extend(7u32.to_le_bytes());
            m.push((8 + stream.len()) as u8);
            m.push(49);
            m.extend(stream);
            m
        };
        let quick: &[(u16, i32)] = &[(67, 30), (68, 20)];
        let passive: &[(u16, i32)] = &[(67, 20)];
        let joined = all(PLAYER, 7, &[(157, Some(quick)), (82, Some(passive)), (120, None)]);
        // (step, message, expected totals of unit 7, expected known)
        let steps: Vec<(&str, Vec<u8>, Vec<(u16, i32)>, bool)> = vec![
            ("a 0xA8 before the unit's 0xAA: unknown", set(PLAYER, 7, 122, &[(68, 40)]), vec![], false),
            ("the 0xAA: Burst of Speed, the Increased Speed passive and a list-less state", joined.clone(), vec![(67, 50), (68, 20)], true),
            ("0xA8 Fanaticism", set(PLAYER, 7, 49, &[(68, 40)]), vec![(67, 50), (68, 60)], true),
            ("0xA8 Holy Freeze (negative; the zero velocity drops out)", set(PLAYER, 7, 44, &[(67, -50), (68, -50)]), vec![(68, 10)], true),
            ("0xA9 Holy Freeze ends", state_flag(0xA9, 7, 44), vec![(67, 50), (68, 60)], true),
            ("0xA7 a list-less state", state_flag(0xA7, 7, 11), vec![(67, 50), (68, 60)], true),
            ("0xA8 FCR (signed 9 bits)", set(PLAYER, 7, 3, &[(105, -10)]), vec![(67, 50), (68, 60), (105, -10)], true),
            ("the local player's messages stay out of the other units", set(PLAYER, 5, 49, &[(68, 40)]), vec![(67, 50), (68, 60), (105, -10)], true),
            ("a monster with the same id stays out", set(1, 7, 49, &[(68, 99)]), vec![(67, 50), (68, 60), (105, -10)], true),
            ("another player's 0xAA", all(PLAYER, 8, &[(49, Some(&[(68, 40)]))]), vec![(67, 50), (68, 60), (105, -10)], true),
            ("a message that does not decode: unknown", undecodable, vec![], false),
            ("a 0xA8 after the loss: still unknown", set(PLAYER, 7, 49, &[(68, 40)]), vec![], false),
            ("the next 0xAA: known again", joined, vec![(67, 50), (68, 20)], true),
        ];
        let mut feed = ResistanceFeed::parse(RATE_ISC).unwrap();
        feed.act_loaded();
        feed.player_assigned(5);
        for (step, message, totals, known) in steps {
            let revision = feed.others_revision();
            feed.on_state_message(&message);
            assert_eq!((feed.unit_state_totals(7), feed.unit_states_known(7)), (totals, known), "{step}");
            let ours = message[1] == PLAYER && message[2..6] != 5u32.to_le_bytes();
            assert_eq!(feed.others_revision() > revision, ours, "{step}: the revision moves only for other players");
        }
        assert_eq!(feed.unit_state_totals(8), vec![(68, 40)]);
        assert!(!feed.unit_states_known(5) && feed.unit_state_totals(5).is_empty(), "the local player is not an other unit");
        let revision = feed.others_revision();
        feed.act_loaded();
        assert!(feed.others_revision() > revision);
        assert!(!feed.unit_states_known(7) && !feed.unit_states_known(8), "an act load forgets the other units");
    }

    #[test]
    fn states_above_254_set_count_and_clear_like_the_others() {
        use d2_tables::DataProfile;
        use d2_gs::unit_states::{SendWidth, StateMessage, StateStat};
        let frame = |message: StateMessage| message.encode_for_profile(DataProfile::D2r34Vanilla, |_| Some(SendWidth { bits: 9, param_bits: 0, signed: true })).unwrap();
        let set = |unit_id, state| {
            frame(StateMessage::Set { unit_type: PLAYER, unit_id, state, stats: vec![StateStat { stat: 39, param: 0, value: 30 }] })
        };
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.player_assigned(5);
        feed.act_loaded();
        for unit in [5, 7] {
            feed.on_state_message(&all_states(unit, &[]));
            feed.on_state_message(&set(unit, 300));
        }
        assert_eq!((feed.player_state(300), feed.player_state(44)), (Some(true), Some(false)), "300 is not 44");
        assert_eq!(feed.unit_state_totals(7), vec![(39, 30)]);
        feed.on_state_message(&frame(StateMessage::Off { unit_type: PLAYER, unit_id: 7, state: 300 }));
        assert!(feed.unit_state_totals(7).is_empty() && feed.unit_states_known(7));
        feed.on_state_message(&all_states(5, &[]));
        assert_eq!(feed.player_state(300), Some(false), "a full list replaces wide states too");
    }

    #[test]
    fn equipped_armor_durability_updates_both_hover_and_sheet() {
        use crate::presentation::{HoverCount, HoverField};
        use crate::world::ClientWorld;
        use d2r_assets::item_catalog::{ARMOR, CatalogFiles, ITEMSTATCOST, ITEMTYPES, ItemCatalog};
        use d2_gs::d2gs::decode_world;
        use d2_items::{items::{ItemAction, ItemFlags}};
        use std::sync::Arc;

        // Synthetic frames using installed Cap, itemtypes and itemstatcost columns.
        struct ArmorTables;
        impl CatalogFiles for ArmorTables {
            fn read(&self, path: &str) -> Result<Vec<u8>, String> {
                let data = match path {
                    ARMOR => "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tnodurability\tdurability\nCap\thelm\tcap\tcap\t2\t2\tinvcap\t0\t0\t12\n",
                    ITEMTYPES => "Code\tEquiv1\tEquiv2\nhelm\tarmo\t\narmo\t\t\n",
                    ITEMSTATCOST => "Stat\t*ID\tSave Bits\tSave Add\tSave Param Bits\tValShift\top\top stat1\top stat2\top stat3\n\
                        armorclass\t31\t11\t10\t\t0\t\t\t\t\n\
                        fireresist\t39\t9\t200\t\t0\t\t\t\t\n\
                        durability\t72\t9\t0\t\t0\t\t\t\t\n\
                        maxdurability\t73\t8\t0\t\t0\t\t\t\t\n\
                        item_indesctructible\t152\t1\t0\t\t0\t\t\t\t\n\
                        item_numsockets\t194\t4\t0\t\t0\t\t\t\t\n",
                    _ => return Err(path.to_owned()),
                };
                Ok(data.as_bytes().to_vec())
            }
            fn contains(&self, _: &str) -> bool { false }
        }

        const ITEM: u32 = 45;
        let flags = ItemFlags::IDENTIFIED | ItemFlags::ITEM | ItemFlags::JUST_SAVED;
        let equip = |current, flags| {
            let bits = pack(&[
                (flags, 32), (101, 10), (1, 3), (1, 4), (0, 4), (0, 4), (0, 3),
                (u32::from_le_bytes(*b"cap "), 32), (0, 3), (25, 7), (4, 4), (0, 1), (0, 1),
                (0, 22), (13, 11), (12, 8), (current, 9), (39, 9), (220, 9), (511, 9),
            ]);
            let mut frame = vec![0x9d, ItemAction::Equip.raw(), (13 + bits.len()) as u8, 0];
            frame.extend(ITEM.to_le_bytes());
            frame.push(PLAYER);
            frame.extend(5u32.to_le_bytes());
            frame.extend(bits);
            frame
        };
        let delta = |value, layer| {
            let bits = pack(&[(0, 1), (ITEM, 8), (0, 1), (72, 9), (0, 1), (value, 8), (0, 1), (layer, 8)]);
            let mut frame = vec![0x3e, (2 + bits.len()) as u8];
            frame.extend(bits);
            frame
        };
        let apply = |world: &mut ClientWorld, frame: Vec<u8>| {
            let (event, consumed) = decode_world(&frame).unwrap().unwrap();
            assert_eq!(consumed, frame.len());
            world.apply(&event);
        };
        let mut world = ClientWorld::new("fixture");
        // The synthetic frame is written with the authored columns; the session's 1.14d overlay
        // (`ServerColumns::from_env`, derived from the host's classic archives) does not apply to it.
        world.items = LiveItems::with_server_columns(Some(Arc::new(ItemCatalog::load(&ArmorTables, "enUS"))), &crate::server_stats::ServerColumns::Installed);
        world.items.set_player(5);
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.hidden = Some(HiddenPassives::default());
        feed.player_assigned(5);
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));
        let attributes = BTreeMap::from([(12, 30)]);
        let check = |world: &mut ClientWorld, current, resist, broken| {
            let view = world.items.view();
            let item = view.items.iter().find(|i| i.id == ITEM).unwrap();
            assert_eq!(item.hover.durability, HoverField::Value(HoverCount { current, max: 12, max_final: true }),
                "live record {:?}", world.items.get(ITEM));
            assert_eq!(world.items.get(ITEM).unwrap().flags.unwrap().has(ItemFlags::BROKEN), broken);
            assert_eq!(feed.totals(&attributes, &world.items)[0].resist, Some(resist));
            assert_eq!(feed.stat_totals(&attributes, &world.items, Some(3)).iter().find(|&&(id, _)| id == 39).map(|&(_, value)| value),
                (resist != 0).then_some(resist));
        };

        apply(&mut world, equip(1, flags));
        check(&mut world, 1, 20, false);
        let spawn = world.items.get(ITEM).unwrap().spawn;
        let revision = world.items.revision();
        apply(&mut world, delta(0, 1));
        assert_eq!(world.items.revision(), revision);
        check(&mut world, 1, 20, false);

        apply(&mut world, delta(0, 0));
        assert_eq!(world.items.revision(), revision + 1);
        check(&mut world, 0, 0, true);
        apply(&mut world, delta(0, 0));
        assert_eq!(world.items.revision(), revision + 1);

        // A positive count below the confirmed maximum does not prove a full repair.
        apply(&mut world, delta(1, 0));
        check(&mut world, 1, 0, true);
        apply(&mut world, delta(12, 0));
        check(&mut world, 12, 20, false);

        // A later full item packet still owns the flag, while another positive count alone does not clear it.
        apply(&mut world, equip(2, flags | ItemFlags::BROKEN));
        check(&mut world, 2, 0, true);
        assert_eq!(world.items.get(ITEM).unwrap().spawn, spawn);
    }

    #[test]
    fn resist_aura_maximum_arrives_in_the_states_and_counts_once() {
        // Resist Fire, installed (host 3.3.93847): passive state `passive_resistfire` 181 (sent) holds maxfireresist
        // = blvl / 2. Aura state `resistfire` 3 holds fireresist (dm34) and maxfireresist = blvl. The aura
        // frees the passive list (0xA7 181) and its end rebuilds it (0xA8 181). Values authored for hard rank 5.
        let items = LiveItems::new(None);
        let attributes = BTreeMap::from([(12, 30)]);
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.act_loaded();
        feed.player_assigned(5);
        let t = |resist, max| ResistanceTotal { resist: Some(resist), max_bonus: Some(max) };
        let zero = t(0, 0);
        // Aura off at join: the passive list is in the 0xAA (5 / 2 = 2).
        feed.on_state_message(&all_with(5, 181, &[(40, 2)]));
        assert_eq!(feed.totals(&attributes, &items), [t(0, 2), zero, zero, zero]);
        // Aura on: its own list, and the passive state without a list: the maximum is 5, never 5 + 2.
        feed.on_state_message(&set_state(5, 3, &[(39, 70), (40, 5)]));
        feed.on_state_message(&state_flag(0xA7, 5, 181));
        assert_eq!(feed.totals(&attributes, &items), [t(70, 5), zero, zero, zero]);
        // Aura off again: the aura state leaves and the passive list returns.
        feed.on_state_message(&state_flag(0xA9, 5, 3));
        feed.on_state_message(&set_state(5, 181, &[(40, 2)]));
        assert_eq!(feed.totals(&attributes, &items), [t(0, 2), zero, zero, zero]);
        // No Resist Fire instance: no passive state, nothing from the skill.
        feed.on_state_message(&state_flag(0xA9, 5, 181));
        assert_eq!(feed.totals(&attributes, &items), [zero; 4]);
    }

    #[test]
    fn totals_only_after_the_original_join_completion() {
        let none = [ResistanceTotal::default(); 4];
        let items = LiveItems::new(None);
        let attributes = BTreeMap::from([(39, 20), (12, 30)]);
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        assert_eq!(feed.widths[&39], SendWidth { bits: 9, param_bits: 0, signed: true });
        // 0x59 and 0xAA without the join's 0x03 yet: not complete
        feed.player_assigned(5);
        feed.on_state_message(&all_states(5, &[]));
        assert_eq!(feed.totals(&attributes, &items), none);
        // Act-first order on a fresh feed with 0x03, 0x59, another unit's 0xAA, then the player's 0xAA with Natural
        // Resistance-like fire 40 / max -3
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.player_assigned(5);
        feed.act_loaded();
        feed.on_state_message(&all_states(6, &[]));
        assert_eq!(feed.totals(&attributes, &items), none, "another unit's 0xAA");
        feed.on_state_message(&all_states(5, &[(39, 40), (40, -3)]));
        let t = |resist, max| ResistanceTotal { resist: Some(resist), max_bonus: Some(max) };
        // no own items: base (Anya 20) + states; an absent attribute is 0
        assert_eq!(feed.totals(&attributes, &items), [t(60, -3), t(0, 0), t(0, 0), t(0, 0)]);
        // a lost player message: unknown again, never partial
        feed.on_state_message(&[0xA8, PLAYER, 5, 0, 0, 0, 9, 83, 0xFF]);
        assert_eq!(feed.totals(&attributes, &items), none);
        assert_eq!(feed.sources(&attributes, &items).states, Layer::unknown("a player state message was lost"));
        // a new local player identity restarts the gate
        feed.on_state_message(&all_states(5, &[]));
        feed.player_assigned(9);
        assert_eq!(feed.totals(&attributes, &items), none);
    }

    #[test]
    fn server_order_completes_the_join_at_the_act_load() {
        // Act-last order with 0x59, 0xAA, attributes, items, then 0x03.
        let none = [ResistanceTotal::default(); 4];
        let items = LiveItems::new(None);
        let attributes = BTreeMap::from([(39, 20), (12, 30)]);
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.player_assigned(5);
        feed.on_state_message(&all_states(6, &[]));
        feed.act_loaded();
        assert_eq!(feed.totals(&attributes, &items), none, "only another unit's 0xAA before the 0x03");
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.player_assigned(5);
        feed.on_state_message(&all_states(5, &[(39, 40)]));
        feed.on_state_message(&[0xA8, PLAYER, 5, 0, 0, 0, 9, 83, 0xFF]);
        feed.act_loaded();
        assert_eq!(feed.totals(&attributes, &items), none, "the player's 0xAA was lost before the 0x03");
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.player_assigned(5);
        feed.on_state_message(&all_states(5, &[(39, 40)]));
        assert_eq!(feed.totals(&attributes, &items), none, "before the 0x03");
        feed.act_loaded();
        let t = |resist, max| ResistanceTotal { resist: Some(resist), max_bonus: Some(max) };
        assert_eq!(feed.totals(&attributes, &items), [t(60, 0), t(0, 0), t(0, 0), t(0, 0)]);
    }

    #[test]
    fn vendor_discount_distinguishes_unknown_zero_and_a_discount() {
        let table = format!("{ISC}item_reducedprices\t87\t0\t9\t\t0\t\t\t\t\t\t\n");
        let mut feed = ResistanceFeed::parse(&table).unwrap();
        feed.hidden = Some(HiddenPassives::default());
        let items = LiveItems::new(None);
        let attributes = BTreeMap::from([(12, 30)]);
        feed.player_assigned(5);
        assert_eq!(feed.vendor_discount(&attributes, &items, Some(1)), None);
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));
        assert_eq!(feed.vendor_discount(&attributes, &items, Some(1)), Some(0));
        assert!(!feed.stat_totals(&attributes, &items, Some(1)).iter().any(|&(id, _)| id == 87));
        feed.on_state_message(&all_states(5, &[(87, 15)]));
        assert_eq!(feed.vendor_discount(&attributes, &items, Some(1)), Some(15));
    }

    #[test]
    fn advanced_totals_add_warmth_from_the_server_skill_list() {
        // Authored rows in the installed column layout; Warmth's values are the installed ones (host 3.3.93847).
        let states = "state	*ID	nosend
warmth	70	1
shrine_skill	134\t
";
        let skills_txt = "skill	*Id	charclass	skilldesc	passivestate	passivestat1	passivecalc1	passiveitype	aurastate	aurastat1	EType	Param1	Param2
                          Warmth	37	sor	warmth	warmth	manarecoverybonus	ln12				fire	30	12
";
        let classes = "Player Class	Code
Amazon	ama
Sorceress	sor
";
        let stat = |n: &str| (n == "manarecoverybonus").then_some(27);
        let mut hidden = HiddenPassives::parse(states, skills_txt, classes, stat).unwrap();
        let (skilldesc, elemtypes) = ("skilldesc	SkillPage
warmth	1
", "Elemental Type	Code
None\t
Fire	fire
");
        let experience = "Level	Amazon	Sorceress
MaxLvl	99	99
";
        hidden.add_local(states, skills_txt, skilldesc, elemtypes, experience, classes, stat).unwrap();
        let items = LiveItems::new(None);
        let attributes = BTreeMap::from([(12, 30)]);
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.hidden = Some(hidden);
        feed.player_assigned(5);
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));
        // the skill list has not arrived: Warmth's rank is unknown, Regenerate Mana keeps no row
        let mut skills = LocalSkills::new();
        assert_eq!(feed.advanced_totals(&attributes, &items, Some(1), &skills), [(12, 30)]);
        // hard rank 3 from the 0x94 list, no gear, no states: 30 + 2 * 12 = 54
        skills.set_player(5, 1);
        skills.on_packet(&SkillPacket::List { unit_id: 5, entries: vec![SkillEntry { skill: 37, hard: 3 }] });
        assert_eq!(feed.advanced_totals(&attributes, &items, Some(1), &skills), [(12, 30), (27, 54)]);
        // the plain totals (defense, vendor, item requirements) keep the hidden stat out
        assert_eq!(feed.stat_totals(&attributes, &items, Some(1)), [(12, 30)]);
        // no Warmth in the list: no passive list and no other source of 27: no row
        let mut other = LocalSkills::new();
        other.set_player(5, 1);
        other.on_packet(&SkillPacket::List { unit_id: 5, entries: vec![SkillEntry { skill: 36, hard: 1 }] });
        assert_eq!(feed.advanced_totals(&attributes, &items, Some(1), &other), [(12, 30)]);
        // before the join completes nothing is published
        feed.player_assigned(9);
        assert_eq!(feed.advanced_totals(&attributes, &items, Some(1), &skills), Vec::<(u16, i32)>::new());
    }

    #[test]
    fn pierce_chance_is_read_for_the_hero_and_other_players() {
        let items = LiveItems::new(None);
        let isc = format!("{ISC}item_pierce\t156\t1\t9\nskill_pierce\t166\t1\t9\n");
        let mut feed = ResistanceFeed::parse(&isc).unwrap();
        feed.items = ItemRules::parse(&isc, |_| None);
        feed.hidden = Some(HiddenPassives::default());
        feed.player_assigned(5);
        assert_eq!(feed.pierce(&BTreeMap::new(), &items, Some(0)), [0, 0], "before the join completes");
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[(166, 23)]));
        feed.on_state_message(&all_states(8, &[(166, 40), (156, 5)]));
        assert_eq!(feed.pierce(&BTreeMap::new(), &items, Some(0)), [23, 0]);
        assert_eq!(feed.unit_pierce(&items, 8), [45, 0]);
        assert_eq!(feed.unit_pierce(&items, 9), [0, 0]);
    }

    #[test]
    fn advanced_stats_totals_share_the_join_gate_and_the_sources() {
        let items = LiveItems::new(None);
        // level 30, fire resist 20 (Anya), magic find 15 as base attributes
        let attributes = BTreeMap::from([(39, 20), (12, 30), (80, 15)]);
        let mut feed = ResistanceFeed::parse(ISC).unwrap();
        feed.hidden = Some(HiddenPassives::default());
        feed.player_assigned(5);
        assert_eq!(feed.stat_totals(&attributes, &items, Some(1)), Vec::<(u16, i32)>::new(), "before the join completes");
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[(39, 40)]));
        assert_eq!(feed.stat_totals(&attributes, &items, Some(1)), [(12, 30), (39, 60), (80, 15)]);
        // a later state message is a new input (the memo key counts it)
        feed.on_state_message(&all_states(5, &[(39, 10)]));
        assert_eq!(feed.stat_totals(&attributes, &items, Some(1)), [(12, 30), (39, 30), (80, 15)]);
        // without the hidden-passive tables nothing is published
        feed.hidden = None;
        feed.memo = Mutex::default();
        assert_eq!(feed.stat_totals(&attributes, &items, Some(1)), Vec::<(u16, i32)>::new());
    }

    /// Authored rows with the installed ids, op rows and dexterity minimum (itemstatcost.txt, host 3.3.93847); send
    /// widths are the test helper's 9 bits.
    const DEFENSE_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\tfMin\tMinAccr\top\top param\top base\top stat1\top stat2\top stat3\n\
                               dexterity\t2\t0\t9\t\t0\t1\t1\t\t\t\t\t\t\n\
                               level\t12\t0\t7\t\t0\t\t\t\t\t\t\t\t\n\
                               item_armor_percent\t16\t1\t9\t\t0\t\t\t13\t\t\tarmorclass\t\t\n\
                               armorclass\t31\t1\t9\t\t0\t\t\t\t\t\t\t\t\n\
                               skill_armor_percent\t171\t1\t9\t\t0\t\t\t\t\t\t\t\t\n\
                               armor_override_percent\t182\t1\t9\t\t0\t\t\t\t\t\t\t\t\n";

    #[test]
    fn defense_shares_the_join_gate_and_blanks_unported_rules() {
        let items = LiveItems::new(None);
        // level 30, dexterity 40 as base attributes; no gear
        let attributes = BTreeMap::from([(12, 30), (2, 40)]);
        let mut feed = ResistanceFeed::parse(DEFENSE_ISC).unwrap();
        feed.hidden = Some(HiddenPassives::default());
        feed.defense_rules = DefenseRules::parse(DEFENSE_ISC, "state\t*ID\nholyshield\t101\n");
        assert_eq!(feed.defense_rules.dex_min, Some((1, 0)));
        feed.player_assigned(5);
        assert_eq!(feed.defense(&attributes, &items, Some(3)), None, "before the join completes");
        feed.act_loaded();
        // State 83 with skill_armor_percent 20 gives (40 / 4) + 10 * 20 / 100 = 12.
        feed.on_state_message(&all_states(5, &[(171, 20)]));
        assert_eq!(feed.defense(&attributes, &items, Some(3)), Some(12));
        assert_eq!(feed.stat_totals(&attributes, &items, Some(3)), [(2, 40), (12, 30), (171, 20)], "one memo, both results");
        // Holy Shield on (its calc1 is not ported): blank
        feed.defense_rules = DefenseRules::parse(DEFENSE_ISC, "state\t*ID\nholyshield\t83\n");
        feed.memo = Mutex::default();
        assert_eq!(feed.defense(&attributes, &items, Some(3)), None);
        // states.txt not read: blank
        feed.defense_rules = DefenseRules::default();
        feed.memo = Mutex::default();
        assert_eq!(feed.defense(&attributes, &items, Some(3)), None);
        // a lost player message: blank again
        feed.defense_rules = DefenseRules::parse(DEFENSE_ISC, "state\t*ID\nholyshield\t101\n");
        feed.on_state_message(&[0xA8, PLAYER, 5, 0, 0, 0, 9, 83, 0xFF]);
        assert_eq!(feed.defense(&attributes, &items, Some(3)), None);
    }

    #[test]
    fn attack_ratings_share_the_join_gate_and_need_known_skill_levels() {
        let items = LiveItems::new(None);
        let skills = LocalSkills::new();
        // level 30, dexterity 40 as base attributes; no gear; Paladin (playerclass 3, ToHitFactor 20)
        let attributes = BTreeMap::from([(12, 30), (2, 40)]);
        let mut feed = ResistanceFeed::parse(DEFENSE_ISC).unwrap();
        feed.hidden = Some(HiddenPassives::default());
        let charstats = "class\tToHitFactor\nAmazon\t5\nSorceress\t-15\nNecromancer\t-10\nPaladin\t20\n";
        let skills_txt = "skill\t*Id\tToHit\tLevToHit\tToHitCalc\tKick\nAttack\t0\t\t\t\t\nZeal\t106\t10\t10\t\t\n";
        feed.attack_rules = Some(AttackRules::parse(charstats, skills_txt).unwrap());
        let sides = [Some(0), Some(106)];
        feed.player_assigned(5);
        assert_eq!(feed.attack_ratings(&attributes, &items, Some(3), &skills, sides), [None, None], "before the join completes");
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));
        // Attack without ToHit gives 5 * (40 - 7) + 20 = 185. The Zeal level is unknown.
        assert_eq!(feed.attack_ratings(&attributes, &items, Some(3), &skills, sides), [Some(185), None]);
        assert_eq!(feed.attack_ratings(&attributes, &items, Some(3), &skills, [None, Some(0)]), [None, Some(185)]);
        // without the tables: blank
        feed.attack_rules = None;
        feed.attack_memo = Mutex::default();
        assert_eq!(feed.attack_ratings(&attributes, &items, Some(3), &skills, sides), [None, None]);
    }

    #[test]
    fn guided_arrow_memo_uses_only_confirmed_multiple_shot_hard_points() {
        use character_damage::{GUIDED_ARROW, MULTIPLE_SHOT};

        let mut skills = LocalSkills::new();
        skills.set_player(5, 0);
        let update = |skill, hard, bonus| SkillPacket::Update {
            unit_type: 0, unit_id: 5, skill, hard, bonus, remove: false,
        };
        let list = |hard_points: &[u8]| SkillPacket::List {
            unit_id: 5,
            entries: std::iter::once(SkillEntry { skill: GUIDED_ARROW, hard: 2 })
                .chain(hard_points.iter().map(|&hard| SkillEntry { skill: MULTIPLE_SHOT, hard }))
                .collect(),
        };
        assert_eq!(guided_arrow_synergy(&skills), None);
        skills.on_packet(&list(&[]));
        assert_eq!(guided_arrow_synergy(&skills), None, "load entry does not establish learned Guided Arrow");
        skills.on_packet(&update(GUIDED_ARROW, 2, 1));
        assert_eq!(guided_arrow_synergy(&skills), Some(0), "confirmed absent from the local list");

        let feed = ResistanceFeed::parse(DEFENSE_ISC).unwrap();
        let items = LiveItems::new(None);
        let attributes = BTreeMap::new();
        let sides = [None, Some(GUIDED_ARROW)];
        let memo_rank = |skills: &LocalSkills| {
            feed.attack_damages(&attributes, &items, Some(0), skills, sides);
            let memo = feed.attack_memo.lock().unwrap();
            let ((_, _, hard, _, _, _), _) = memo.as_ref().unwrap();
            *hard
        };
        assert_eq!(memo_rank(&skills), Some(0));
        skills.on_packet(&list(&[3]));
        skills.on_packet(&update(GUIDED_ARROW, 2, 1));
        assert_eq!(memo_rank(&skills), None, "single ownerless entry may be an item charge");
        skills.on_packet(&list(&[3, 8]));
        skills.on_packet(&update(GUIDED_ARROW, 2, 1));
        assert_eq!(memo_rank(&skills), None, "duplicate ownerless entries stay unresolved");

        skills.on_packet(&update(MULTIPLE_SHOT, 3, 7));
        assert_eq!(memo_rank(&skills), Some(3));
        skills.on_packet(&update(MULTIPLE_SHOT, 3, 9));
        assert_eq!(memo_rank(&skills), Some(3), "soft ranks do not change this input");
        skills.on_packet(&update(MULTIPLE_SHOT, 4, 9));
        assert_eq!(memo_rank(&skills), Some(4), "only the synergy rank changed");
        skills.mark_bonus_stale();
        assert_eq!(guided_arrow_synergy(&skills), Some(4), "equipment changes do not invalidate hard points");
        skills.on_packet(&update(GUIDED_ARROW, 0, 3));
        assert_eq!(guided_arrow_synergy(&skills), None, "item-granted Guided Arrow stays out of scope");
    }

    #[test]
    fn attack_damages_share_the_memo_and_need_a_known_attack_level() {
        let items = LiveItems::new(None);
        // level 30, strength 30, dexterity 40 as base attributes; no gear; Paladin (playerclass 3)
        let attributes = BTreeMap::from([(12, 30), (0, 30), (2, 40)]);
        let mut feed = ResistanceFeed::parse(DEFENSE_ISC).unwrap();
        feed.hidden = Some(HiddenPassives::default());
        let weapons = "name\tcode\tmindam\tmaxdam\t1or2handed\t2handed\t2handmindam\t2handmaxdam\tStrBonus\tDexBonus\nShort Sword\tssd\t2\t7\t\t\t\t\t100\t\n";
        feed.damage_rules = Some(DamageRules::parse(DEFENSE_ISC, weapons).unwrap());
        let sides = [Some(0), Some(106)];
        let mut skills = LocalSkills::new();
        feed.player_assigned(5);
        assert_eq!(feed.attack_damages(&attributes, &items, Some(3), &skills, sides), [None, None], "before the join completes");
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));
        // the skill list has not arrived: Attack's level is unknown
        assert_eq!(feed.attack_damages(&attributes, &items, Some(3), &skills, sides), [None, None]);
        skills.set_player(5, 3);
        skills.on_packet(&SkillPacket::List { unit_id: 5, entries: vec![SkillEntry { skill: 0, hard: 1 }] });
        // no weapon: max(0, 1) - max(0, 2) at strength 30 %: 332 >> 8 = 1, 665 >> 8 = 2; Zeal is not ported
        assert_eq!(feed.attack_damages(&attributes, &items, Some(3), &skills, sides), [Some([1, 2]), None]);
        // no attack rules: the ratings stay blank, the damage is still known (one memo for both)
        assert_eq!(feed.attack_ratings(&attributes, &items, Some(3), &skills, sides), [None, None]);
        // without weapons.txt: blank
        feed.damage_rules = None;
        feed.attack_memo = Mutex::default();
        assert_eq!(feed.attack_damages(&attributes, &items, Some(3), &skills, sides), [None, None]);
    }

    #[test]
    #[ignore = "requires installed D2R tables"]
    fn connected_hammer_sheet_joins_current_owner_aura_and_hard_ranks() {
        let mut source = d2r_assets::casc::CascSource::locate().unwrap();
        let mut read = |path| String::from_utf8_lossy(&source.read_raw(path).unwrap()).into_owned();
        let isc = read(ITEMSTATCOST);
        let mut feed = ResistanceFeed::parse(&isc).unwrap();
        feed.items = ItemRules::parse(&isc, |_| None);
        feed.hidden = Some(HiddenPassives::default());
        feed.concentration_state = concentration_state(&read(character_stats::STATES));
        assert_eq!(feed.concentration_state, Some(42));
        assert_eq!(sent_state(&read(character_stats::STATES), "staminapot"), Some(180), "items: the stamina potion's state");
        let mut rules = DamageRules::default();
        rules.add_skills(&read(crate::skill_requirements::SKILLS), &read(character_damage::SKILLDESC)).unwrap();
        feed.damage_rules = Some(rules);

        let install = |feed: &mut ResistanceFeed, player: u32, state: u8, stats: &[(u16, i32)]| {
            let mut fields = Vec::new();
            for &(id, value) in stats {
                let width = feed.widths[&id];
                fields.extend([(u32::from(id), 9), (value as u32, usize::from(width.bits))]);
            }
            fields.push((0x1ff, 9));
            let body = pack(&fields);
            let mut msg = vec![0xa8, PLAYER];
            msg.extend_from_slice(&player.to_le_bytes());
            msg.extend([(8 + body.len()) as u8, state]);
            msg.extend(body);
            feed.on_state_message(&msg);
        };
        let refresh = |feed: &mut ResistanceFeed, skills: &mut LocalSkills, player, skill, hard, bonus| {
            let data = SkillPacket::Update { unit_type: PLAYER, unit_id: player, skill, hard, bonus, remove: false };
            feed.observe_hammer_rank(&data);
            skills.on_packet(&data);
        };
        let items = LiveItems::new(None);
        let attrs = BTreeMap::from([(12, 38)]);
        let sides = [Some(BLESSED_HAMMER), Some(113)];
        let shown = |feed: &ResistanceFeed, skills: &LocalSkills, edition| {
            feed.character_hands(&attrs, &items, Some(3), skills, sides, edition).damages
        };
        let left = |feed: &ResistanceFeed, skills: &LocalSkills| shown(feed, skills, Some(true))[0];
        let mut skills = LocalSkills::new();
        skills.set_player(5, 3);
        feed.player_assigned(5);
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));
        assert_eq!(left(&feed, &skills), None);

        let learned = SkillPacket::List {
            unit_id: 5,
            entries: vec![SkillEntry { skill: BLESSED_HAMMER, hard: 18 }, SkillEntry { skill: VIGOR, hard: 2 }],
        };
        skills.on_packet(&learned);
        refresh(&mut feed, &mut skills, 5, BLESSED_HAMMER, 18, 2);
        assert_eq!(left(&feed, &skills), None, "a lone ownerless synergy row has no local 0x21 proof");
        refresh(&mut feed, &mut skills, 5, VIGOR, 2, 7);
        assert_eq!(left(&feed, &skills), Some([250, 256]), "missing Aim in the complete list is a known zero");
        refresh(&mut feed, &mut skills, 5, BLESSED_AIM, 3, 6);
        assert_eq!(left(&feed, &skills), Some([333, 340]), "hard Aim invalidates the memo at the same selected rank");

        feed.on_state_message(&state_flag(0xa7, 5, 42));
        assert_eq!(left(&feed, &skills), None, "an onset without stat 25 is unknown");
        install(&mut feed, 5, 33, &[(DAMAGEPERCENT, 230)]);
        install(&mut feed, 5, 42, &[(DAMAGEPERCENT, 75)]);
        assert_eq!(shown(&feed, &skills, Some(true)), [Some([456, 465]), None], "only state 42 supplies Hammer's modifier");
        assert_eq!(shown(&feed, &skills, Some(false)), [None, None]);
        assert_eq!(shown(&feed, &skills, None), [None, None]);
        assert_eq!(left(&feed, &skills), Some([456, 465]), "edition is part of the memo");
        install(&mut feed, 5, 42, &[(DAMAGEPERCENT, 75), (DAMAGEPERCENT, 75)]);
        assert_eq!(left(&feed, &skills), None);
        install(&mut feed, 5, 42, &[(DAMAGEPERCENT, 2047)]);
        assert_eq!(left(&feed, &skills), None, "wire saturation is not an exact aura value");
        install(&mut feed, 5, 42, &[(DAMAGEPERCENT, 75)]);
        feed.on_state_message(&state_flag(0xa9, 5, 42));
        assert_eq!(left(&feed, &skills), Some([333, 340]));
        install(&mut feed, 5, 16, &[(MAGIC_SKILL_DAMAGE, 10)]);
        assert_eq!(left(&feed, &skills), None);
        feed.on_state_message(&state_flag(0xa9, 5, 16));
        assert_eq!(left(&feed, &skills), Some([333, 340]));

        feed.on_state_message(&state_flag(0xa7, 5, SKILL_SHRINE as u8));
        assert_eq!(left(&feed, &skills), None, "the last bonus can predate the rank state");
        refresh(&mut feed, &mut skills, 5, BLESSED_HAMMER, 18, 4);
        assert_eq!(left(&feed, &skills), Some([374, 380]));
        feed.on_state_message(&state_flag(0xa9, 5, SKILL_SHRINE as u8));
        assert_eq!(left(&feed, &skills), None, "the buffed rank cannot survive shrine expiry");

        feed.player_assigned(6);
        feed.on_state_message(&all_states(6, &[]));
        refresh(&mut feed, &mut skills, 5, BLESSED_HAMMER, 18, 2);
        assert_eq!(left(&feed, &skills), None, "the previous hero's skill owner cannot join");
        skills.set_player(6, 3);
        skills.on_packet(&SkillPacket::List { unit_id: 6, entries: vec![] });
        refresh(&mut feed, &mut skills, 6, BLESSED_HAMMER, 18, 2);
        install(&mut feed, 5, 42, &[(DAMAGEPERCENT, 75)]);
        assert_eq!(left(&feed, &skills), Some([196, 200]), "replacement hero starts with independently confirmed facts");
        feed.on_state_message(&[0xa8, PLAYER, 6, 0, 0, 0, 9, 42, 0xff]);
        assert_eq!(left(&feed, &skills), None, "a lost local state cannot keep the old range");
    }

    #[test]
    fn hireling_boosted_life_and_resistances() {
        use crate::live_items::{InstanceTail, LiveItem};
        use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemAction, ItemFlags, ItemQuality, ItemTail, StatLists};

        const HIRELING_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                    strength\t0\t0\t10\t\t0\t\t\t\t\t\t\n\
                                    dexterity\t2\t0\t10\t\t0\t\t\t\t\t\t\n\
                                    maxhp\t7\t0\t21\t\t8\t\t\t\t\t\t\n\
                                    level\t12\t0\t7\t\t0\t\t\t\t\t\t\n\
                                    fireresist\t39\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    maxfireresist\t40\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    lightresist\t41\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    maxlightresist\t42\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    coldresist\t43\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    maxcoldresist\t44\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    poisonresist\t45\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    maxpoisonresist\t46\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    item_maxhp_percent\t76\t0\t8\t\t0\t11\t\t\tmaxhp\t\t\n\
                                    item_hp_perlevel\t216\t0\t8\t\t8\t2\t3\tlevel\tmaxhp\t\t\n";
        let feed = ResistanceFeed::parse(HIRELING_ISC).unwrap();
        let make_item = |id: u32, slot: u8, stats: Vec<(u16, i64, u8)>| -> LiveItem {
            let list = StatList {
                kind: StatListKind::Base,
                stats: stats.into_iter().map(|(id, value, val_shift)| ItemStat { id, param: 0, value, val_shift }).collect(),
                complete: true,
            };
            LiveItem {
                id,
                spawn: 1,
                code: d2r_assets::item_catalog::ItemCode::from_wire(b"uap "),
                ear_name: None,
                ear_owner: None,
                flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
                quality: Some(ItemQuality::Unique),
                inv_gfx: None,
                quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
                names: d2r_assets::item_catalog::WireNames::Normal,
                runeword: None,
                personal_name: None,
                tail: InstanceTail::Decoded {
                    item_level: 85,
                    sockets_filled: 0,
                    tail: ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() },
                    stats: ItemStats { lists: vec![list], stop: None, end_bit: Some(64), trailing_bits: Some(0) },
                },
                compact_gold: d2_items::items::TailField::Absent,
                compact_quest_difficulty: d2_items::items::TailField::Absent,
                holder: Holder::Unit { unit_type: 1, unit_id: 99 },
                place: Place::Equipped(slot),
                last_action: ItemAction::Equip,
                last_mode: None,
            }
        };
        // Kasim Lv 98: Fortitude (+1.5 life/lvl = 12<<8, +25 all res) + Andy's (+30 str, -30 FR, +70 PR, +10 max PR)
        let mut items = LiveItems::new(None);
        items.insert_for_test(make_item(1, 3, vec![(216, 12, 8), (39, 25, 0), (41, 25, 0), (43, 25, 0), (45, 25, 0)]));
        items.insert_for_test(make_item(2, 1, vec![(0, 30, 0), (39, -30, 0), (45, 70, 0), (46, 10, 0)]));

        // Hell Expansion (-100 penalty): base resists 164 ->
        // Fire: 164 + 25 - 30 - 100 = 59%; Cold/Light: 164 + 25 - 100 = 89 -> capped 75%; Poison: 164 + 25 + 70 - 100 = 159 -> capped 85%
        // Life: base 2287 + (98 * 12 << 8) >> 3 >> 8 = 2287 + 147 = 2434!
        let (max_hp, str_val, dex_val, resists) = feed.hireling_stats(
            &items, 99, Some(98), Some(2287 << 8), Some(209), Some(169),
            [Some(164), Some(164), Some(164), Some(164)], Some(2), Some(true),
        );
        assert_eq!(max_hp, Some(2434));
        assert_eq!(str_val, Some(239));
        assert_eq!(dex_val, Some(169));
        assert_eq!(resists, [Some(59), Some(75), Some(75), Some(85)]);
    }

    /// `0x94`-only learned spells (`HardOnly` without `0x21`) resolve exact `descdam 5`
    /// Character Sheet damage ranges via computed effective ranks.
    #[test]
    fn descdam5_hard_only_uses_computed_effective_rank() {
        let reader = d2r_ui::assets::GameReader::new().expect("the installed game files");
        use d2r_ui::assets::Files;
        let read = |p: &str| String::from_utf8_lossy(&reader.read(p).unwrap()).into_owned();
        let isc = read(ITEMSTATCOST);
        let mut feed = ResistanceFeed::parse(&isc).unwrap();
        feed.items = ItemRules::parse(&isc, |_| None);
        feed.hidden = Some(HiddenPassives::default());
        let mut rules = DamageRules::default();
        rules.add_skills(&read(crate::skill_requirements::SKILLS), &read(character_damage::SKILLDESC)).unwrap();
        feed.damage_rules = Some(rules);
        let items = LiveItems::new(None);
        let attrs = BTreeMap::from([(12, 99)]);
        let mut skills = LocalSkills::new();
        skills.set_player(7, 1);
        feed.player_assigned(7);
        feed.act_loaded();
        feed.on_state_message(&all_states(7, &[]));
        skills.on_packet(&SkillPacket::List {
            unit_id: 7,
            entries: vec![
                SkillEntry { skill: 55, hard: 20 }, // Glacial Spike
                SkillEntry { skill: 64, hard: 20 }, // Frozen Orb
                SkillEntry { skill: 39, hard: 20 }, // Ice Bolt synergy
            ],
        });
        let sides = [Some(55), Some(64)];
        let without = feed.character_hands(&attrs, &items, Some(1), &skills, sides, Some(true)).damages;
        assert_eq!(without, [None, None], "without computed effective ranks, HardOnly yields None");
        let computed = [(55u16, 30u16), (64u16, 30u16)];
        let with = feed
            .character_hands_with_ranks(&attrs, &items, Some(1), &skills, sides, Some(true), Some(&computed))
            .damages;
        assert!(with[0].is_some() && with[1].is_some(), "expected exact Glacial Spike and Frozen Orb ranges, got {with:?}");
        assert!(with[0].unwrap()[0] > 0 && with[1].unwrap()[0] > 0);
    }

    #[test]
    #[ignore = "installed character, item and skill tables"]
    fn installed_warlock_sheet_keeps_unresolved_handlers_distinct_from_spells() {
        use d2r_ui::{assets::{Files, GameReader}, character_panel::attack::AttackTable};
        let reader = GameReader::new().unwrap();
        let read = |p: &str| String::from_utf8_lossy(&reader.read(p).unwrap()).into_owned();
        let isc = read(ITEMSTATCOST);
        let source = read(crate::skill_requirements::SKILLS);
        let descriptions = read(character_damage::SKILLDESC);
        let table = AttackTable::parse(&source, &descriptions).unwrap();
        let mut rules = DamageRules::parse(&isc, &read("data/global/excel/weapons.txt")).unwrap();
        rules.add_skills(&source, &descriptions).unwrap();
        let handlers: Vec<_> = table.skills.iter()
            .filter(|(_, row)| matches!(row.descdam, 27 | 28))
            .map(|(&id, row)| (id, row.descdam)).collect();
        assert_eq!(handlers, [(388, 28), (395, 27), (398, 27), (399, 27), (402, 27)]);
        let mut feed = ResistanceFeed::parse(&isc).unwrap();
        feed.items = ItemRules::parse(&isc, |_| None);
        feed.hidden = Some(HiddenPassives::default());
        let items = LiveItems::new(None);
        let attrs = BTreeMap::from([(0, 100), (2, 100), (12, 99)]);
        let mut skills = LocalSkills::new();
        skills.set_player(7, 7);
        feed.player_assigned(7);
        feed.act_loaded();
        feed.on_state_message(&all_states(7, &[]));
        skills.on_packet(&SkillPacket::List {
            unit_id: 7,
            entries: handlers.iter().map(|&(skill, _)| SkillEntry { skill, hard: 10 }).collect(),
        });
        for &(skill, handler) in &handlers {
            assert_eq!(rules.skills[&skill].descdam, i32::from(handler));
            assert!(character_damage::descdam5_synergy_ids(&rules, skill).is_none());
            let ui = table.get(skill).unwrap();
            assert_eq!(ui.damage_row(), None);
            assert_eq!(ui.rating_row(), Some(skill == 388));
        }
        feed.damage_rules = Some(rules);
        for bonus in [0, 23] {
            for &(skill, handler) in &handlers {
                skills.on_packet(&SkillPacket::Update {
                    unit_type: PLAYER, unit_id: 7, skill, hard: 10, bonus, remove: false,
                });
                let level = 10 + u16::from(bonus);
                assert_eq!(skills.skill(skill).unwrap().effective(), Effective::Exact(level));
                let ranges = |pair| feed.character_hands(&attrs, &items, Some(7), &skills, pair, Some(true)).damages;
                let [left, control] = ranges([Some(skill), Some(0)]);
                let [other, right] = ranges([Some(0), Some(skill)]);
                assert!(control.is_some() && control == other, "ordinary attack control");
                assert_eq!((left, right), (None, None), "skill {skill} handler {handler} level {level}");
            }
        }
    }

    /// Lifting an equipped weapon onto the cursor (`Place::Cursor`) immediately excludes it
    /// from Character Sheet Attack Damage (falling back to unarmed damage).
    #[test]
    fn charsheet_excludes_cursor_weapon() {
        use crate::live_items::{InstanceTail, LiveItem};
        use d2r_assets::item_catalog::CatalogFiles;
        use d2_items::items::{ItemAction, ItemFlags, ItemQuality};
        let files = d2r_assets::gamefiles::require();
        let read = |p: &str| String::from_utf8_lossy(&CatalogFiles::read(files, p).unwrap()).into_owned();
        let isc = read(ITEMSTATCOST);
        let mut feed = ResistanceFeed::parse(&isc).unwrap();
        feed.items = ItemRules::parse(&isc, |p| CatalogFiles::read(files, p).ok().map(|b| String::from_utf8_lossy(&b).into_owned()));
        feed.hidden = Some(HiddenPassives::default());
        let weapons = read("data/global/excel/weapons.txt");
        let mut rules = DamageRules::parse(&isc, &weapons).unwrap();
        rules.add_skills(&read(crate::skill_requirements::SKILLS), &read(character_damage::SKILLDESC)).unwrap();
        feed.damage_rules = Some(rules);
        let attrs = BTreeMap::from([(0, 100), (2, 100), (12, 50)]);
        let mut skills = LocalSkills::new();
        skills.set_player(9, 1);
        feed.player_assigned(9);
        feed.act_loaded();
        feed.on_state_message(&all_states(9, &[]));
        skills.on_packet(&SkillPacket::Update { unit_type: PLAYER, unit_id: 9, skill: 0, hard: 1, bonus: 0, remove: false });

        let catalog = d2r_assets::item_catalog::ItemCatalog::load(files, "enUS");
        let mut items = LiveItems::new(Some(std::sync::Arc::new(catalog)));
        let mut sword = LiveItem {
            id: 42,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::from_wire(b"7cr "),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Normal),
            inv_gfx: None,
            quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
            names: d2r_assets::item_catalog::WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail: InstanceTail::Compact,
            compact_gold: d2_items::items::TailField::Absent,
            compact_quest_difficulty: d2_items::items::TailField::Absent,
            holder: Holder::Own,
            place: Place::Equipped(4),
            last_action: ItemAction::Equip,
            last_mode: None,
        };
        items.insert_for_test(sword.clone());
        let equipped = feed.character_hands(&attrs, &items, Some(1), &skills, [Some(0), None], Some(true)).damages[0];
        sword.place = Place::Cursor;
        items.insert_for_test(sword);
        let on_cursor = feed.character_hands(&attrs, &items, Some(1), &skills, [Some(0), None], Some(true)).damages[0];
        assert!(equipped.is_some() && on_cursor.is_some(), "equipped={equipped:?} on_cursor={on_cursor:?}");
        assert!(
            equipped.unwrap()[1] > on_cursor.unwrap()[1] * 5,
            "lifting Phase Blade to cursor must drop Attack Damage from weapon ({equipped:?}) to unarmed ({on_cursor:?})"
        );
    }

    #[test]
    fn poison_skill_damage_percent_follows_join_sources_and_hidden_guard() {
        use crate::live_items::{InstanceTail, LiveItem};
        use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemAction, ItemFlags, ItemQuality, ItemTail, StatLists};

        const POIS_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                level\t12\t0\t7\t\t0\t\t\t\t\t\t\n\
                                passive_fire_mastery\t329\t1\t9\t\t0\t\t\t\t\t\t\n\
                                passive_ltng_mastery\t330\t1\t9\t\t0\t\t\t\t\t\t\n\
                                passive_cold_mastery\t331\t1\t9\t\t0\t\t\t\t\t\t\n\
                                passive_pois_mastery\t332\t1\t9\t\t0\t\t\t\t\t\t\n";
        let mut feed = ResistanceFeed::parse(POIS_ISC).unwrap();
        feed.items = ItemRules::parse(POIS_ISC, |_| None);
        feed.hidden = Some(HiddenPassives::default());
        let mut items = LiveItems::new(None);
        let attributes = BTreeMap::from([(12, 40)]);

        feed.player_assigned(5);
        assert_eq!(feed.poison_skill_damage_percent(&attributes, &items, Some(2)), None);

        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));
        assert_eq!(feed.poison_skill_damage_percent(&attributes, &items, Some(2)), Some(0));
        assert_eq!(feed.elemental_skill_damage_percent(&attributes, &items, Some(2)), [Some(0); 3]);

        feed.on_state_message(&all_states(5, &[(332, 25)]));
        assert_eq!(feed.poison_skill_damage_percent(&attributes, &items, Some(2)), Some(25));

        let item = LiveItem {
            id: 1,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::from_wire(b"cap "),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Unique),
            inv_gfx: None,
            quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
            names: d2r_assets::item_catalog::WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail: InstanceTail::Decoded {
                item_level: 40,
                sockets_filled: 0,
                tail: ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() },
                stats: ItemStats {
                    lists: vec![StatList {
                        kind: StatListKind::Base,
                        stats: vec![ItemStat { id: 332, param: 0, value: 15, val_shift: 0 }],
                        complete: true,
                    }],
                    stop: None,
                    end_bit: Some(32),
                    trailing_bits: Some(0),
                },
            },
            compact_gold: d2_items::items::TailField::Absent,
            compact_quest_difficulty: d2_items::items::TailField::Absent,
            holder: Holder::Unit { unit_type: PLAYER, unit_id: 5 },
            place: Place::Equipped(1),
            last_action: ItemAction::Equip,
            last_mode: None,
        };
        items.insert_for_test(item);
        assert_eq!(feed.poison_skill_damage_percent(&attributes, &items, Some(2)), Some(40));

        let states = "state\t*ID\tnosend\npois_hidden\t75\t1\n";
        let skills_txt = "skill\t*Id\tcharclass\tpassivestate\tpassivestat1\taurastate\taurastat1\n\
                          PoisonPassive\t90\tnec\tpois_hidden\tpassive_pois_mastery\t\t\n";
        let classes = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\nNecromancer\tnec\n";
        feed.hidden = Some(HiddenPassives::parse(states, skills_txt, classes, |n| feed.items.stat_id(n)).unwrap());
        feed.memo = Mutex::default();
        assert_eq!(feed.poison_skill_damage_percent(&attributes, &items, Some(2)), None);
        assert_eq!(feed.poison_skill_damage_percent(&attributes, &items, Some(1)), Some(40));
    }

    #[test]
    fn skill_desc_stats_exposes_base_accr_mod_vitals_and_hidden_guard() {
        use crate::live_items::{InstanceTail, LiveItem};
        use crate::presentation::skill_desc::{SkillDescInputs, SkillDescTable, Unresolved};
        use d2r_game::skills::Tsv;
        use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemAction, ItemFlags, ItemQuality, ItemTail, StatLists};

        const STATS_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                 strength\t0\t0\t9\t\t0\t\t\t\t\t\t\n\
                                 energy\t1\t0\t9\t\t0\t8\t\t\tmaxmana\t\t\n\
                                 dexterity\t2\t0\t9\t\t0\t\t\t\t\t\t\n\
                                 vitality\t3\t0\t9\t\t0\t9\t\t\tmaxhp\tmaxstamina\t\n\
                                 hitpoints\t6\t0\t21\t\t8\t\t\t\t\t\t\n\
                                 maxhp\t7\t0\t21\t\t8\t\t\t\t\t\t\n\
                                 mana\t8\t0\t21\t\t8\t\t\t\t\t\t\n\
                                 maxmana\t9\t0\t21\t\t8\t\t\t\t\t\t\n\
                                 stamina\t10\t0\t21\t\t8\t\t\t\t\t\t\n\
                                 maxstamina\t11\t0\t21\t\t8\t\t\t\t\t\t\n\
                                 level\t12\t0\t7\t\t0\t\t\t\t\t\t\n\
                                 manarecoverybonus\t27\t1\t9\t\t0\t\t\t\t\t\t\n\
                                 fireresist\t39\t1\t9\t\t0\t\t\t\t\t\t\n\
                                 item_maxhp_percent\t76\t0\t9\t\t0\t11\t\t\tmaxhp\t\t\n\
                                 passive_critical_strike\t336\t0\t9\t\t0\t\t\t\t\t\t\n";
        const CHARSTATS: &str = "class\tLifePerVitality\tStaminaPerVitality\tManaPerMagic\n\
                                 Amazon\t12\t4\t6\n\
                                 Sorceress\t8\t4\t8\n\
                                 Necromancer\t8\t4\t8\n\
                                 Paladin\t12\t4\t6\n";
        let states_txt = "state\t*ID\tnosend\nwarmth\t70\t1\ncriticalstrike\t71\t1\nshrine_skill\t134\t\n";
        let skills_txt = "skill\t*Id\tcharclass\tskilldesc\tpassivestate\tpassivestat1\tpassivecalc1\tpassiveitype\taurastate\taurastat1\tEType\tParam1\tParam2\n\
                          Warmth\t37\tsor\twarmth\twarmth\tmanarecoverybonus\tln12\t\t\t\tfire\t30\t12\n\
                          CritPassive\t9\tsor\tcrit\tcriticalstrike\tpassive_critical_strike\tln12\t\t\t\t\t10\t5\n";
        let classes_txt = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\nNecromancer\tnec\nPaladin\tpal\n";
        let skilldesc_txt = "skilldesc\tSkillPage\nwarmth\t1\ncrit\t1\n";
        let elemtypes_txt = "Elemental Type\tCode\nNone\t\nFire\tfire\n";
        let experience_txt = "Level\tAmazon\tSorceress\tNecromancer\tPaladin\nMaxLvl\t99\t99\t99\t99\n";

        let mut feed = ResistanceFeed::parse(STATS_ISC).unwrap();
        feed.items = ItemRules::parse(STATS_ISC, |_| None);
        feed.vitals_rules = Some(VitalsRules::parse(CHARSTATS).unwrap());
        let mut hidden = HiddenPassives::parse(states_txt, skills_txt, classes_txt, |n| feed.items.stat_id(n)).unwrap();
        hidden.add_local(states_txt, skills_txt, skilldesc_txt, elemtypes_txt, experience_txt, classes_txt, |n| feed.items.stat_id(n)).unwrap();
        feed.hidden = Some(hidden);

        let mut items = LiveItems::new(None);
        items.insert_for_test(LiveItem {
            id: 1,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::from_wire(b"cap "),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Unique),
            inv_gfx: None,
            quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
            names: d2r_assets::item_catalog::WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail: InstanceTail::Decoded {
                item_level: 50,
                sockets_filled: 0,
                tail: ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() },
                stats: ItemStats {
                    lists: vec![StatList {
                        kind: StatListKind::Base,
                        stats: vec![
                            ItemStat { id: 0, param: 0, value: 25, val_shift: 0 },
                            ItemStat { id: 3, param: 0, value: 10, val_shift: 0 },
                            ItemStat { id: 7, param: 0, value: 50, val_shift: 8 },
                        ],
                        complete: true,
                    }],
                    stop: None,
                    end_bit: Some(64),
                    trailing_bits: Some(0),
                },
            },
            compact_gold: d2_items::items::TailField::Absent,
            compact_quest_difficulty: d2_items::items::TailField::Absent,
            holder: Holder::Unit { unit_type: PLAYER, unit_id: 5 },
            place: Place::Equipped(1),
            last_action: ItemAction::Equip,
            last_mode: None,
        });

        let attributes = BTreeMap::from([
            (0, 100),
            (1, 20),
            (3, 100),
            (6, 300 << 8),
            (7, 400 << 8),
            (8, 80 << 8),
            (9, 120 << 8),
            (10, 200 << 8),
            (11, 200 << 8),
            (12, 50),
            (39, 20),
        ]);
        let table = SkillDescTable::parse(
            &Tsv::parse(b"skill\t*Id\tskilldesc\nWarmth\t37\twarmth\n"),
            &Tsv::parse(b"skilldesc\tstr name\nwarmth\twarmth\n"),
            &Tsv::parse(b"Missile\n"),
            std::collections::HashMap::new(),
        );
        let mut skills = LocalSkills::new();
        skills.set_player(5, 1);
        skills.on_packet(&SkillPacket::List { unit_id: 5, entries: vec![SkillEntry { skill: 37, hard: 3 }] });

        feed.player_assigned(5);
        let pre = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(512), Some(95), Some(180)]);
        assert!(!pre.joined);
        assert!(pre.accr.is_empty());
        assert!(pre.hidden.is_empty());
        let pre_inputs = SkillDescInputs::confirmed(&skills, [None; 4], Some(50)).unwrap().with_stats(pre);
        assert_eq!(table.eval_text(&pre_inputs, 37, 3, "stat('dexterity'.accr)"), Err(Unresolved::Stat("dexterity".into())));

        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[(76, 50), (39, -20)]));

        // Class 3 (Paladin): maxhp = (400 + 50) * 1.5 + 10 * 3 = 705; maxstamina = 200 + 10 * 1 = 210.
        let pal_stats = feed.skill_desc_stats(&attributes, &items, Some(3), &skills, [Some(512), Some(95), Some(180)]);
        assert!(pal_stats.joined);
        assert_eq!(pal_stats.accr.get(&7), Some(&(705 << 8)));
        assert_eq!(pal_stats.accr.get(&9), Some(&(120 << 8)));
        assert_eq!(pal_stats.accr.get(&11), Some(&(210 << 8)));
        assert_eq!(pal_stats.accr.get(&6), Some(&(512 << 8)));
        assert_eq!(pal_stats.accr.get(&8), Some(&(95 << 8)));
        assert_eq!(pal_stats.accr.get(&10), Some(&(180 << 8)));
        let pal_inputs = SkillDescInputs::confirmed(&skills, [None; 4], Some(50)).unwrap().with_stats(pal_stats);
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('strength'.base)"), Ok(100));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('strength'.accr)"), Ok(125));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('strength'.mod)"), Ok(25));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('fireresist'.base)"), Ok(20));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('fireresist'.accr)"), Ok(0));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('fireresist'.mod)"), Ok(-20));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('maxhp'.accr)/256"), Ok(705));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('maxhp'.base)/256"), Ok(400));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('maxhp'.mod)/256"), Ok(305));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('hitpoints'.accr)/256"), Ok(512));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('mana'.accr)/256"), Ok(95));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('stamina'.accr)/256"), Ok(180));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('dexterity'.accr)"), Ok(0));
        assert_eq!(table.eval_text(&pal_inputs, 37, 3, "stat('dexterity'.mod)"), Ok(0));

        // Class 1 (Sorceress): local passive Warmth (27) resolves to 54 and leaves hidden; unresolved 336 stays hidden.
        let sor_stats = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(u32::MAX), None, None]);
        assert_eq!(sor_stats.accr.get(&6), Some(&i32::MAX));
        assert_eq!(sor_stats.accr.get(&27), Some(&54));
        assert!(!sor_stats.hidden.contains(&27));
        assert!(sor_stats.hidden.contains(&336));
        let sor_inputs = SkillDescInputs::confirmed(&skills, [None; 4], Some(50)).unwrap().with_stats(sor_stats);
        assert_eq!(table.eval_text(&sor_inputs, 37, 3, "stat('manarecoverybonus'.accr)"), Ok(54));
        assert_eq!(
            table.eval_text(&sor_inputs, 37, 3, "stat('passive_critical_strike'.accr)"),
            Err(Unresolved::Stat("passive_critical_strike".into()))
        );
    }

    #[test]
    fn item_rules_stat_ids_lower_supports_case_insensitive_lookup_and_id_fallback() {
        let classic_isc = "Stat\tID\tValShift\nStrength\t0\t0\nFireResist\t39\t0\nFallbackRow\t\t0\n";
        let rules = ItemRules::parse(classic_isc, |_| None);
        let lower = rules.stat_ids_lower();
        assert_eq!(lower.get("strength"), Some(&0));
        assert_eq!(lower.get("fireresist"), Some(&39));
        assert_eq!(lower.get("fallbackrow"), Some(&2));
        assert_eq!(rules.stat_id("FireResist"), Some(39));

        let no_id_col = "Stat\tValShift\nAlphaStat\t0\nBetaStat\t8\n";
        let rules_no_id = ItemRules::parse(no_id_col, |_| None);
        let lower_no_id = rules_no_id.stat_ids_lower();
        assert_eq!(lower_no_id.get("alphastat"), Some(&0));
        assert_eq!(lower_no_id.get("betastat"), Some(&1));
    }

    #[test]
    fn skill_desc_stats_marks_unproven_vitals_ops_and_unknown_items_hidden() {
        use crate::live_items::{InstanceTail, LiveItem};
        use crate::presentation::skill_desc::{SkillDescInputs, SkillDescTable, Unresolved};
        use d2r_game::skills::Tsv;
        use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemAction, ItemFlags, ItemQuality, ItemTail, StatLists};

        const UNPROVEN_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                    strength\t0\t0\t9\t\t0\t\t\t\t\t\t\n\
                                    energy\t1\t0\t9\t\t0\t8\t\t\tmaxmana\t\t\n\
                                    dexterity\t2\t0\t9\t\t0\t\t\t\t\t\t\n\
                                    vitality\t3\t0\t9\t\t0\t9\t\t\tmaxhp\tmaxstamina\t\n\
                                    hitpoints\t6\t0\t21\t\t8\t\t\t\t\t\t\n\
                                    maxhp\t7\t0\t21\t\t8\t\t\t\t\t\t\n\
                                    mana\t8\t0\t21\t\t8\t\t\t\t\t\t\n\
                                    maxmana\t9\t0\t21\t\t8\t\t\t\t\t\t\n\
                                    stamina\t10\t0\t21\t\t8\t\t\t\t\t\t\n\
                                    maxstamina\t11\t0\t21\t\t8\t\t\t\t\t\t\n\
                                    level\t12\t0\t7\t\t0\t\t\t\t\t\t\n\
                                    armorclass\t31\t0\t9\t\t0\t\t\t\t\t\t\n\
                                    fireresist\t39\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    coldresist\t43\t1\t9\t\t0\t\t\t\t\t\t\n\
                                    item_armor_perlevel\t214\t0\t9\t\t0\t4\t3\tlevel\tarmorclass\t\t\n\
                                    item_resist_cold_bytime\t284\t0\t9\t\t0\t6\t\t\tcoldresist\t\t\n";
        let mut feed = ResistanceFeed::parse(UNPROVEN_ISC).unwrap();
        feed.items = ItemRules::parse(UNPROVEN_ISC, |_| None);
        feed.hidden = Some(HiddenPassives::default());
        feed.player_assigned(5);
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[(214, 8), (284, 5)]));

        let table = SkillDescTable::parse(
            &Tsv::parse(b"skill\t*Id\tskilldesc\nWarmth\t37\twarmth\n"),
            &Tsv::parse(b"skilldesc\tstr name\nwarmth\twarmth\n"),
            &Tsv::parse(b"Missile\n"),
            std::collections::HashMap::new(),
        );
        let mut skills = LocalSkills::new();
        skills.set_player(5, 3);
        skills.on_packet(&SkillPacket::List { unit_id: 5, entries: vec![SkillEntry { skill: 37, hard: 1 }] });

        let mut items = LiveItems::new(None);
        let attributes = BTreeMap::from([
            (0, 50),
            (6, 100 << 8),
            (7, 400 << 8),
            (9, 120 << 8),
            (11, 200 << 8),
            (12, 30),
            (39, 10),
            (43, 15),
        ]);

        // Without vitals_rules, vital maxima are None and must be hidden instead of unboosted base or 0.
        let stats = feed.skill_desc_stats(&attributes, &items, Some(3), &skills, [Some(250), None, None]);
        assert!(stats.joined);
        for id in [7u16, 9, 11] {
            assert!(!stats.accr.contains_key(&id), "unproven vital max {id} must not be in accr");
            assert!(stats.hidden.contains(&id), "unproven vital max {id} must be hidden");
        }
        assert_eq!(stats.accr.get(&6), Some(&(250 << 8)));
        assert!(!stats.hidden.contains(&6));
        assert!(!stats.accr.contains_key(&8) && stats.hidden.contains(&8));
        assert!(!stats.accr.contains_key(&10) && stats.hidden.contains(&10));
        assert!(!stats.accr.contains_key(&31) && stats.hidden.contains(&31));
        assert!(!stats.accr.contains_key(&43) && stats.hidden.contains(&43));
        assert_eq!(stats.accr.get(&0), Some(&50));
        assert_eq!(stats.accr.get(&39), Some(&10));

        let inputs = SkillDescInputs::confirmed(&skills, [None; 4], Some(30)).unwrap().with_stats(stats);
        assert_eq!(table.eval_text(&inputs, 37, 1, "stat('maxhp'.accr)"), Err(Unresolved::Stat("maxhp".into())));
        assert_eq!(table.eval_text(&inputs, 37, 1, "stat('mana'.accr)"), Err(Unresolved::Stat("mana".into())));
        assert_eq!(table.eval_text(&inputs, 37, 1, "stat('armorclass'.accr)"), Err(Unresolved::Stat("armorclass".into())));
        assert_eq!(table.eval_text(&inputs, 37, 1, "stat('coldresist'.accr)"), Err(Unresolved::Stat("coldresist".into())));
        assert_eq!(table.eval_text(&inputs, 37, 1, "stat('hitpoints'.accr)/256"), Ok(250));
        assert_eq!(table.eval_text(&inputs, 37, 1, "stat('fireresist'.accr)"), Ok(10));
        assert_eq!(table.eval_text(&inputs, 37, 1, "stat('dexterity'.accr)"), Ok(0));

        // Providing live_vitals for mana and stamina proves them in ValShift=8 units and clears hidden.
        let live = feed.skill_desc_stats(&attributes, &items, Some(3), &skills, [Some(250), Some(90), Some(150)]);
        assert_eq!(live.accr.get(&8), Some(&(90 << 8)));
        assert_eq!(live.accr.get(&10), Some(&(150 << 8)));
        assert!(!live.hidden.contains(&8) && !live.hidden.contains(&10));

        // A charm with unreadable activation tables hides only the stat it carries, not unrelated stats.
        items.insert_for_test(LiveItem {
            id: 2,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::from_wire(b"cm1 "),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Magic),
            inv_gfx: None,
            quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
            names: d2r_assets::item_catalog::WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail: InstanceTail::Decoded {
                item_level: 30,
                sockets_filled: 0,
                tail: ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() },
                stats: ItemStats {
                    lists: vec![StatList {
                        kind: StatListKind::Base,
                        stats: vec![ItemStat { id: 39, param: 0, value: 11, val_shift: 0 }],
                        complete: true,
                    }],
                    stop: None,
                    end_bit: Some(32),
                    trailing_bits: Some(0),
                },
            },
            compact_gold: d2_items::items::TailField::Absent,
            compact_quest_difficulty: d2_items::items::TailField::Absent,
            holder: Holder::Unit { unit_type: PLAYER, unit_id: 5 },
            place: Place::Bag { x: 0, y: 0 },
            last_action: ItemAction::PutInContainer,
            last_mode: None,
        });
        let partial = feed.skill_desc_stats(&attributes, &items, Some(3), &skills, [Some(250), None, None]);
        assert!(!partial.accr.contains_key(&39) && partial.hidden.contains(&39));
        assert_eq!(partial.accr.get(&0), Some(&50));
        assert!(!partial.hidden.contains(&0));

        // An equipped item with undecoded stat lists makes every item-dependent stat hidden while live_vitals survive.
        items.insert_for_test(LiveItem {
            id: 3,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::from_wire(b"cap "),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Unique),
            inv_gfx: None,
            quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
            names: d2r_assets::item_catalog::WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail: InstanceTail::NotDecoded,
            compact_gold: d2_items::items::TailField::Absent,
            compact_quest_difficulty: d2_items::items::TailField::Absent,
            holder: Holder::Unit { unit_type: PLAYER, unit_id: 5 },
            place: Place::Equipped(1),
            last_action: ItemAction::Equip,
            last_mode: None,
        });
        let unknown_items = feed.skill_desc_stats(&attributes, &items, Some(3), &skills, [Some(123), None, None]);
        for id in [0u16, 2, 7, 8, 9, 10, 11, 31, 39, 43] {
            assert!(!unknown_items.accr.contains_key(&id), "stat {id} must not be proven with unknown item layer");
            assert!(unknown_items.hidden.contains(&id), "stat {id} must be hidden with unknown item layer");
        }
        assert_eq!(unknown_items.accr.get(&6), Some(&(123 << 8)));
        assert!(!unknown_items.hidden.contains(&6));
    }

    #[test]
    fn skill_desc_stats_memo_hits_and_invalidates_across_inputs() {
        use crate::live_items::{InstanceTail, LiveItem};
        use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemAction, ItemFlags, ItemQuality, ItemTail, StatLists};
        use std::sync::atomic::Ordering;

        const MEMO_ISC: &str = "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tValShift\top\top param\top base\top stat1\top stat2\top stat3\n\
                                strength\t0\t0\t9\t\t0\t\t\t\t\t\t\n\
                                energy\t1\t0\t9\t\t0\t8\t\t\tmaxmana\t\t\n\
                                vitality\t3\t0\t9\t\t0\t9\t\t\tmaxhp\tmaxstamina\t\n\
                                hitpoints\t6\t0\t21\t\t8\t\t\t\t\t\t\n\
                                maxhp\t7\t0\t21\t\t8\t\t\t\t\t\t\n\
                                mana\t8\t0\t21\t\t8\t\t\t\t\t\t\n\
                                maxmana\t9\t0\t21\t\t8\t\t\t\t\t\t\n\
                                stamina\t10\t0\t21\t\t8\t\t\t\t\t\t\n\
                                maxstamina\t11\t0\t21\t\t8\t\t\t\t\t\t\n\
                                level\t12\t0\t7\t\t0\t\t\t\t\t\t\n\
                                manarecoverybonus\t27\t1\t9\t\t0\t\t\t\t\t\t\n\
                                fireresist\t39\t1\t9\t\t0\t\t\t\t\t\t\n";
        const CHARSTATS: &str = "class\tLifePerVitality\tStaminaPerVitality\tManaPerMagic\n\
                                 Amazon\t12\t4\t6\n\
                                 Sorceress\t8\t4\t8\n";
        let states_txt = "state\t*ID\tnosend\nwarmth\t70\t1\nshrine_skill\t134\t\n";
        let skills_txt = "skill\t*Id\tcharclass\tskilldesc\tpassivestate\tpassivestat1\tpassivecalc1\tpassiveitype\taurastate\taurastat1\tEType\tParam1\tParam2\n\
                          Warmth\t37\tsor\twarmth\twarmth\tmanarecoverybonus\tln12\t\t\t\tfire\t30\t12\n";
        let classes_txt = "Player Class\tCode\nAmazon\tama\nSorceress\tsor\n";
        let skilldesc_txt = "skilldesc\tSkillPage\nwarmth\t1\n";
        let elemtypes_txt = "Elemental Type\tCode\nNone\t\nFire\tfire\n";
        let experience_txt = "Level\tAmazon\tSorceress\nMaxLvl\t99\t99\n";

        let mut feed = ResistanceFeed::parse(MEMO_ISC).unwrap();
        feed.items = ItemRules::parse(MEMO_ISC, |_| None);
        feed.vitals_rules = Some(VitalsRules::parse(CHARSTATS).unwrap());
        let mut hidden = HiddenPassives::parse(states_txt, skills_txt, classes_txt, |n| feed.items.stat_id(n)).unwrap();
        hidden.add_local(states_txt, skills_txt, skilldesc_txt, elemtypes_txt, experience_txt, classes_txt, |n| feed.items.stat_id(n)).unwrap();
        feed.hidden = Some(hidden);
        feed.player_assigned(5);
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[(39, 10)]));

        let mut items = LiveItems::new(None);
        let mut attributes = BTreeMap::from([
            (0, 100),
            (1, 20),
            (3, 50),
            (7, 200 << 8),
            (9, 100 << 8),
            (11, 150 << 8),
            (12, 30),
        ]);
        let mut skills = LocalSkills::new();
        skills.set_player(5, 1);
        skills.on_packet(&SkillPacket::List { unit_id: 5, entries: vec![SkillEntry { skill: 37, hard: 3 }] });

        let first = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(180), Some(80), Some(140)]);
        assert_eq!(feed.derived_computes.load(Ordering::Relaxed), 1);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 1);
        assert_eq!(first.accr.get(&0), Some(&100));
        assert_eq!(first.accr.get(&27), Some(&54));
        assert_eq!(first.accr.get(&39), Some(&10));
        assert_eq!(first.accr.get(&6), Some(&(180 << 8)));

        let second = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(180), Some(80), Some(140)]);
        assert_eq!(second, first);
        assert_eq!(feed.derived_computes.load(Ordering::Relaxed), 1);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 1);

        // Changing only live_vitals reuses Derived without re-running joined_sources or item scans.
        let vitals_changed = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(150), Some(80), Some(140)]);
        assert_eq!(vitals_changed.accr.get(&6), Some(&(150 << 8)));
        assert_eq!(feed.derived_computes.load(Ordering::Relaxed), 1);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 2);
        let vitals_hit = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(150), Some(80), Some(140)]);
        assert_eq!(vitals_hit, vitals_changed);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 2);

        // Changing a local passive rank invalidates skill_desc_memo while reusing Derived.
        skills.on_packet(&SkillPacket::List { unit_id: 5, entries: vec![SkillEntry { skill: 37, hard: 5 }] });
        let skills_changed = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(150), Some(80), Some(140)]);
        assert_eq!(skills_changed.accr.get(&27), Some(&78));
        assert_eq!(feed.derived_computes.load(Ordering::Relaxed), 1);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 3);

        // Changing attributes, items, or states invalidates both memos.
        attributes.insert(0, 110);
        let attrs_changed = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(150), Some(80), Some(140)]);
        assert_eq!(attrs_changed.accr.get(&0), Some(&110));
        assert_eq!(feed.derived_computes.load(Ordering::Relaxed), 2);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 4);

        items.insert_for_test(LiveItem {
            id: 1,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::from_wire(b"cap "),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Unique),
            inv_gfx: None,
            quality_row: d2r_assets::item_catalog::WireRow::NotDecoded,
            names: d2r_assets::item_catalog::WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail: InstanceTail::Decoded {
                item_level: 30,
                sockets_filled: 0,
                tail: ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() },
                stats: ItemStats {
                    lists: vec![StatList {
                        kind: StatListKind::Base,
                        stats: vec![ItemStat { id: 0, param: 0, value: 25, val_shift: 0 }],
                        complete: true,
                    }],
                    stop: None,
                    end_bit: Some(32),
                    trailing_bits: Some(0),
                },
            },
            compact_gold: d2_items::items::TailField::Absent,
            compact_quest_difficulty: d2_items::items::TailField::Absent,
            holder: Holder::Unit { unit_type: PLAYER, unit_id: 5 },
            place: Place::Equipped(1),
            last_action: ItemAction::Equip,
            last_mode: None,
        });
        let items_changed = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(150), Some(80), Some(140)]);
        assert_eq!(items_changed.accr.get(&0), Some(&135));
        assert_eq!(feed.derived_computes.load(Ordering::Relaxed), 3);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 5);

        feed.on_state_message(&all_states(5, &[(39, 25)]));
        let states_changed = feed.skill_desc_stats(&attributes, &items, Some(1), &skills, [Some(150), Some(80), Some(140)]);
        assert_eq!(states_changed.accr.get(&39), Some(&25));
        assert_eq!(feed.derived_computes.load(Ordering::Relaxed), 4);
        assert_eq!(feed.skill_desc_builds.load(Ordering::Relaxed), 6);
    }

    #[test]
    fn charm_on_cursor_drops_bonus_and_zero_totals_stay_confirmed() {
        use crate::live_items::{InstanceTail, LiveItem};
        use d2_items::item_stats::{ItemStat, ItemStats, StatList, StatListKind};
        use d2_items::items::{ItemAction, ItemFlags, ItemQuality, ItemTail, StatLists};
        use d2r_assets::item_catalog::{CatalogFiles, ITEMSTATCOST, ITEMTYPES, ItemCatalog, MISC};
        use std::sync::Arc;

        struct CharmTables;
        impl CatalogFiles for CharmTables {
            fn read(&self, path: &str) -> Result<Vec<u8>, String> {
                let data = match path {
                    MISC => "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\tlevelreq\nSmall Charm\tscha\tcm1\tcm1\t1\t1\tinvch1\t0\t0\n",
                    ITEMTYPES => "Code\tEquiv1\tEquiv2\nscha\tchar\t\nchar\tmisc\t\nmisc\t\t\n",
                    ITEMSTATCOST => "Stat\t*ID\tSigned\tSend Bits\tSend Param Bits\tSave Bits\tSave Add\tSave Param Bits\tValShift\tfMin\tMinAccr\tKeepZero\top\top param\top base\top stat1\top stat2\top stat3\n\
                        strength\t0\t0\t10\t\t10\t0\t\t0\t1\t1\t0\t\t\t\t\t\t\n\
                        dexterity\t2\t0\t10\t\t10\t0\t\t0\t1\t1\t0\t\t\t\t\t\t\n\
                        level\t12\t0\t7\t\t7\t0\t\t0\t\t\t\t\t\t\t\t\t\n\
                        fireresist\t39\t1\t9\t\t9\t50\t\t0\t\t\t\t\t\t\t\t\t\n",
                    _ => return Err(path.to_owned()),
                };
                Ok(data.as_bytes().to_vec())
            }
            fn contains(&self, _: &str) -> bool { false }
        }

        let isc = CharmTables.read(ITEMSTATCOST).unwrap();
        let isc_str = std::str::from_utf8(&isc).unwrap();
        let mut feed = ResistanceFeed::parse(isc_str).unwrap();
        feed.items = ItemRules::parse(isc_str, |path| {
            match path {
                "data/global/excel/weapons.txt" | "data/global/excel/armor.txt" => {
                    Some("code\tlevelreq\treqstr\treqdex\n".to_owned())
                }
                "data/global/excel/misc.txt" => {
                    Some("code\tlevelreq\treqstr\treqdex\ncm1\t0\t0\t0\n".to_owned())
                }
                "data/global/excel/uniqueitems.txt" => {
                    Some("lvl req\tcarry1\n0\t0\n".to_owned())
                }
                _ => None,
            }
        });
        feed.hidden = Some(
            HiddenPassives::parse(
                "state\t*ID\tnosend\n",
                "skill\t*Id\tcharclass\tskilldesc\tpassivestate\tpassivestat1\tpassivecalc1\tpassiveitype\taurastate\taurastat1\tEType\tParam1\tParam2\n",
                "Player Class\tCode\nBarbarian\tbar\n",
                |n| feed.items.stat_id(n),
            )
            .unwrap(),
        );
        feed.player_assigned(5);
        feed.act_loaded();
        feed.on_state_message(&all_states(5, &[]));

        let catalog = Arc::new(ItemCatalog::load(&CharmTables, "enUS"));
        let mut items = LiveItems::with_server_columns(Some(catalog), &crate::server_stats::ServerColumns::Installed);
        let charm = |place: Place| LiveItem {
            id: 77,
            spawn: 1,
            code: d2r_assets::item_catalog::ItemCode::from_wire(b"cm1 "),
            ear_name: None,
            ear_owner: None,
            flags: Some(ItemFlags(ItemFlags::IDENTIFIED)),
            quality: Some(ItemQuality::Unique),
            inv_gfx: None,
            quality_row: d2r_assets::item_catalog::WireRow::Row(0),
            names: d2r_assets::item_catalog::WireNames::Normal,
            runeword: None,
            personal_name: None,
            tail: InstanceTail::Decoded {
                item_level: 1,
                sockets_filled: 0,
                tail: ItemTail { stat_lists: StatLists::Present, ..ItemTail::default() },
                stats: ItemStats {
                    lists: vec![StatList {
                        kind: StatListKind::Base,
                        stats: vec![
                            ItemStat { id: 0, param: 0, value: -100, val_shift: 0 },
                            ItemStat { id: 2, param: 0, value: -100, val_shift: 0 },
                            ItemStat { id: 39, param: 0, value: 25, val_shift: 0 },
                        ],
                        complete: true,
                    }],
                    stop: None,
                    end_bit: Some(32),
                    trailing_bits: Some(0),
                },
            },
            compact_gold: d2_items::items::TailField::Absent,
            compact_quest_difficulty: d2_items::items::TailField::Absent,
            holder: Holder::Unit { unit_type: PLAYER, unit_id: 5 },
            place,
            last_action: ItemAction::PutInContainer,
            last_mode: None,
        };
        let attributes = BTreeMap::from([(0, 100), (2, 100), (12, 40)]);
        let find_stat = |totals: &[(u16, i32)], id: u16| totals.iter().find(|&&(k, _)| k == id).map(|&(_, v)| v);

        // In the backpack the charm applies -100 Str/Dex (confirmed 0 for requirements) and +25 fire resist.
        items.insert_for_test(charm(Place::Bag { x: 0, y: 0 }));
        let in_bag = feed.stat_totals(&attributes, &items, Some(4));
        assert_eq!(find_stat(&in_bag, 39), Some(25));
        assert_eq!(find_stat(&in_bag, 0), None);
        assert_eq!(feed.requirement_totals(&attributes, &items, Some(4)), [Some(0), Some(0)]);

        // Lifted onto the cursor the charm gives no bonus and Str/Dex return to 100.
        items.insert_for_test(charm(Place::Cursor));
        let on_cursor = feed.stat_totals(&attributes, &items, Some(4));
        assert_eq!(find_stat(&on_cursor, 39), None);
        assert_eq!(find_stat(&on_cursor, 0), Some(100));
        assert_eq!(feed.requirement_totals(&attributes, &items, Some(4)), [Some(100), Some(100)]);
    }

    #[test]
    fn no_equip_0x7d_toggle_updates_primary_and_secondary_hand_components() {
        use d2_items::items::{BodyLoc, ItemAction, ItemBase, ItemBits, ItemCode, ItemFlags, ItemLocation, ItemMode, ItemOwner, ItemPacket, ItemStop, ITEM_OWNED};
        use d2r_assets::item_catalog::{CatalogFiles, ITEMTYPES, ItemCatalog, WEAPONS};
        use std::sync::Arc;

        struct WeaponTables;
        impl CatalogFiles for WeaponTables {
            fn read(&self, path: &str) -> Result<Vec<u8>, String> {
                let data = match path {
                    WEAPONS => "name\ttype\tcode\tnamestr\tinvwidth\tinvheight\tinvfile\tstackable\nHand Axe\taxe\thax\thax\t1\t3\tinvhax\t0\n",
                    ITEMTYPES => "Code\tEquiv1\tEquiv2\naxe\tweap\t\nweap\t\t\n",
                    _ => return Err(path.to_owned()),
                };
                Ok(data.as_bytes().to_vec())
            }
            fn contains(&self, _: &str) -> bool { false }
        }

        let catalog = Arc::new(ItemCatalog::load(&WeaponTables, "enUS"));
        let mut items = LiveItems::with_server_columns(Some(catalog), &crate::server_stats::ServerColumns::Installed);
        items.set_player(5);
        let equip = |id: u32, loc: BodyLoc, component: u8| ItemPacket {
            opcode: ITEM_OWNED,
            action: ItemAction::Equip,
            length: 0,
            component,
            item_id: id,
            owner: Some(ItemOwner { unit_type: PLAYER, unit_id: 5 }),
            item: ItemBits {
                flags: Some(ItemFlags(ItemFlags::IDENTIFIED | ItemFlags::COMPACT_SAVE)),
                format: Some(101),
                mode: Some(ItemMode::Equip),
                location: Some(ItemLocation::Stored { body_loc: loc, x: 0, y: 0, page: None }),
                base: Some(ItemBase::Code(ItemCode(*b"hax "))),
                stop: Some(ItemStop::Tables),
                ..ItemBits::default()
            },
        };
        // Weapon 10 enters right arm as primary (component 4); weapon 20 enters left arm as secondary (component 6).
        items.apply(&equip(10, BodyLoc::RightArm, 4));
        items.apply(&equip(20, BodyLoc::LeftArm, 6));
        let secondary = |items: &LiveItems| {
            held_items(items, 5, &[]).into_iter().find(|h| h.secondary_weapon).map(|h| h.id)
        };
        assert_eq!(secondary(&items), Some(20));

        // 0x7D disables primary weapon 10 -> weapon 20 is promoted to primary; re-enabling 10 makes 10 secondary.
        items.apply_no_equip(10, 5, true);
        assert_eq!(items.hand_component(20), Some(5));
        assert_eq!(secondary(&items), None);

        items.apply_no_equip(10, 5, false);
        assert_eq!(items.hand_component(10), Some(6));
        assert_eq!(items.hand_component(20), Some(5));
        assert_eq!(secondary(&items), Some(10));
    }
}
