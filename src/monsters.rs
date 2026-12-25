//! Client monster registry: live monster units keyed by their server instance id, fed by
//! `d2_gs::monsters::MonsterPacket`, each resolved once per class through the installed
//! `d2r_assets::monster_catalog::MonsterCatalog` to a localized class name and the drawable HD entity path.
//!
//! Root connects it to `ClientWorld` / play (decoder routing, `WorldEvent::ActLoaded`, UI and rendering).
//! It does not print or log per packet: callers read [`MonsterRegistry::revision`] to see whether anything
//! changed, [`MonsterRegistry::rows`] for the sorted unit rows, and [`MonsterRegistry::take_notes`] for the
//! deduplicated resolution problems (one note per unresolved class, not per packet or per frame).
//!
//! Rules:
//! - `0xAC` creates the unit. A second `0xAC` for a live id replaces it (the server reuses an id only after
//!   removing the unit, so this means a missed `0x0A`); its `spawn` counter grows, so a renderer keyed by
//!   (id, spawn) drops the old instance.
//! - `0x0A` removes the unit only when it names a monster (unit ids are per unit type).
//! - Mode packets update the mode, position and life of a known unit; for an unknown id they are ignored
//!   and counted ([`MonsterRegistry::ignored`]). A unit is never created without its `0xAC`.
//! - `WorldEvent::ActLoaded` -> [`MonsterRegistry::reset_act`]: every unit is dropped, the class cache stays
//!   (it belongs to the installed tables, not to the act).
//!
//! HYPOTHESIS / UNRESOLVED, kept explicit:
//! - The packet layouts assumed by `d2_gs::monsters` remain subject to verification.
//! - The mode of an action byte is the first candidate of `MonsterPacket::modes` (S1 before SQ, as the
//!   protocol module advises).
//! - `0x67` carries the path destination, not the current position: it is kept as `destination`; the last
//!   current position stays in `position`.
//! - The 128-scale life of a `0x67` / `0x68` knockback is taken from `max_distance_or_life` only for the
//!   KNOCKBACK mode (protocol module notes).
//! - The scale of the `0xAB` life value is UNRESOLVED: it is stored raw in `life_message`, never mixed into
//!   `life`.
//!
//! Instance rank and title (bestiaryreuse; see d2r-assets `monster_catalog` "Instance titles"):
//! - `0xAC` carries the unique section (`d2_gs::monsters::UniqueInfo`) after the optional component
//!   section, then the stored owner and the sent stats. It is decoded with [`CatalogAssignTables`]: the
//!   installed monstats2 component counts and ItemStatCost send bits are assumed to match the server.
//!   Each unit keeps its component indices, stats and the point where decoding stopped
//!   ([`MonsterUnit::assign_stop`]).
//! - A layout that is genuinely unknown stays UNRESOLVED: without a catalog, for a class the catalog does not
//!   know, or one whose `MonStatsEx` names no monstats2 row, a unit sent with components stops at
//!   `AssignStop::NeedCompInfo` before the unique section; its [`MonsterInstance`] is `Undecoded`, rank and title
//!   unknown. A stat the writer never sends stops at `NeedStatBits` after the unique section: rank and title stay
//!   known, later stats are not read.
//! - [`MonsterRank`] prioritizes superunique, champion, unique and then minion. Champions and
//!   superuniques can also carry the unique bit. Precedence for other combinations such as
//!   superunique plus minion remains unverified.
//! - `monster_catalog::titles` builds [`MonsterUnit::title`] and [`MonsterUnit::descriptor`].
//!   A unique flag and nonempty modifiers enable special names. A superunique uses its exact
//!   superuniques.txt `Name` and a champion uses `<title> <class>`. Uniques use a fixed name for
//!   Blood Raven or a boss class, otherwise a name generated from `name_seed`. Other units,
//!   including minions, keep their class name. The
//!   descriptor is the "[Demon|Undead] <modifier words>" line of a unique / champion / superunique, or
//!   "[Demon |Undead ]Minion". Both are computed once per spawn ([`MonsterInstance::Special`] `text`), so a reused
//!   id, which is a new spawn, never keeps the old unit's text. HYPOTHESIS: D2R builds them like the 1.14d client.
//!   UNRESOLVED (no title, no line, noted once): a missing table or string, and other languages' grammar markup.
//!   `ghostly` and `hireling_owner` are kept raw.
//! - A `0x57` update replaces the spawn's shared text and bumps the revision. Modifier visuals
//!   remain unresolved.
//!
//! [`MonsterUnit::parts`] maps component indices through the class's monstats2 lists. The
//! `skeleton1` and `sk_archer1` bases use their Act II tables in Act II, as set by
//! [`MonsterRegistry::reset_act`]. [`ModelParts::NotSent`] means the `0xAC` component flag was clear.
//! Retail appearance in that case remains unresolved. [`ModelParts::Unknown`] means the client
//! could not decode the selection. The renderer intersects a [`ModelParts::Chosen`] selection
//! with the unit's installed entity
//! (`parts::declared_part_variants`, `PartSelection::drawable`).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

use d2r_assets::monster_catalog::parts::PartSelection;
use d2r_assets::monster_catalog::titles::{InstanceName, InstanceText, TitleFlags};
use d2r_assets::monster_catalog::{EntityFolder, MonsterCatalog, MonsterClassId as CatalogClass};
use d2_gs::d2gs::Position;
use d2_gs::monsters::{
    Aim, AssignStop, AssignTables, Life128, MonsterClassId, MonsterPacket, SentStat, ServerUnitId, SuperUniqueId, UniqueInfo, mode,
};

/// Installed resolution of one monster class, shared by every unit of that class.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonsterClassView {
    pub class: MonsterClassId,
    /// monstats `Id`, when the class exists.
    pub id: Option<String>,
    /// Localized class name; `None` when unresolved.
    pub name: Option<String>,
    /// What to show: the localized name, else the raw name key, else the row id, else `monster #<class>`.
    pub label: String,
    /// HD token from monsters.json (shared by variant rows).
    pub hd_token: Option<String>,
    /// Drawable HD entity: `data/hd/character/<enemy|npc>/<token>.json`.
    pub entity_path: Option<String>,
    pub entity_folder: Option<EntityFolder>,
    pub npc: bool,
    /// Monstats `interact` (`MonsterEntry::interact`); false when unresolved.
    pub interact: bool,
    /// Monstats `killable` (`MonsterEntry::killable`); true when unresolved.
    pub killable: bool,
    /// Monstats2 `isSel` without `noSel` (`MonsterEntry::selectable`); true when unresolved or `monstats2.txt` is missing.
    pub selectable: bool,
    /// Why the name or the entity is missing (the catalog's UNRESOLVED text); `None` when both resolved.
    pub unresolved: Option<String>,
    /// Installed monstats `Velocity` (`monster_motion`); `None` when unresolved.
    pub velocity: Option<i32>,
    /// Installed monstats2 `SizeX` (`monster_motion` chase range); `None` when unresolved.
    pub size_x: Option<i32>,
    /// Installed monstats2 `mWL` (the class walks) and the class of monstats `BaseId`, for the classic
    /// initial heading (`world_feed::initial_heading`). False / None when unresolved.
    pub walk_mode: bool,
    pub base_class: Option<u16>,
    /// The class has the pet collision pattern (`MonsterEntry::pet_pattern`): a player's path
    /// passes it. False when unresolved.
    pub pet_pattern: bool,
    /// Installed pet presence of the class (`MonsterEntry::pet_presence`); false when unresolved.
    pub pet_presence: bool,
    /// Installed monstats2 `SpawnUniqueMod == "hidedead"`.
    pub hidedead: bool,
    /// Localized classification subtitle (`Demon` / `Undead`), when the class is a demon or undead.
    pub type_word: Option<String>,
    /// True for Act Bosses, Prime Evils, Ubers, Diablo/Baal Clones, and Colossal Ancients.
    pub is_boss: bool,
    /// Installed `monstats.txt` base resistances per difficulty (`[Normal, Nightmare, Hell]`)
    /// in `[Fire, Cold, Lightning, Poison, Physical, Magic]` order.
    pub resists: [[i16; 6]; 3],
}

/// Hide dead corpses of `monstats2.SpawnUniqueMod == "hidedead"` units
/// (`dopplezon`, `valkyrie`, etc.) once they reach `mode::DEAD` (12), matching D2 umod 37 (`hidedead`) even when
/// the server omits `STATE_CORPSE_NODRAW` (104). `D2R_HIDEDEAD=0` disables this fallback.
pub fn hidedead_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_HIDEDEAD").map_or(true, |v| v.trim() != "0"))
}

impl MonsterClassView {
    fn resolve(catalog: Option<&MonsterCatalog>, class: MonsterClassId) -> Self {
        let fallback = format!("monster #{}", class.0);
        let Some(catalog) = catalog else {
            return Self {
                class,
                id: None,
                name: None,
                label: fallback,
                hd_token: None,
                entity_path: None,
                entity_folder: None,
                npc: false,
                interact: false,
                killable: true,
                selectable: true,
                unresolved: Some("UNRESOLVED: no installed monster catalog".into()),
                velocity: None,
                size_x: None,
                pet_presence: false,
                walk_mode: false,
                base_class: None,
                pet_pattern: false,
                hidedead: false,
                type_word: None,
                is_boss: false,
                resists: [[0; 6]; 3],
            };
        };
        let key = CatalogClass(u32::from(class.0));
        let entry = match catalog.resolve(key) {
            Ok(e) => e,
            Err(e) => {
                return Self {
                    class,
                    id: None,
                    name: None,
                    label: fallback,
                    hd_token: None,
                    entity_path: None,
                    entity_folder: None,
                    npc: false,
                    interact: false,
                    killable: true,
                    selectable: true,
                    unresolved: Some(e.to_string()),
                    velocity: None,
                    size_x: None,
                    pet_presence: false,
                    walk_mode: false,
                    base_class: None,
                    pet_pattern: false,
                    hidedead: false,
                    type_word: None,
                    is_boss: false,
                    resists: [[0; 6]; 3],
                };
            }
        };
        let entity = catalog.entity(key);
        let mut problems = Vec::new();
        if entry.name.is_none() {
            problems.push(format!("UNRESOLVED: monster class {} ({}) name key {:?} is in no string file", class.0, entry.id, entry.name_key));
        }
        if let Err(e) = &entity {
            problems.push(e.to_string());
        }
        let (entity_path, entity_folder) = match entity {
            Ok(e) => (Some(e.path), Some(e.folder)),
            Err(_) => (None, None),
        };
        let monstats2_missing = catalog.missing().iter().any(|(path, _)| path == d2r_assets::monster_catalog::MONSTATS2);
        Self {
            class,
            id: Some(entry.id.clone()),
            name: entry.name.clone(),
            label: entry.label().to_string(),
            hd_token: entry.hd_token.clone(),
            entity_path,
            entity_folder,
            npc: entry.npc,
            interact: entry.interact,
            killable: entry.killable,
            selectable: entry.selectable || monstats2_missing,
            unresolved: (!problems.is_empty()).then(|| problems.join("; ")),
            velocity: entry.velocity,
            size_x: entry.size_x,
            pet_presence: entry.pet_presence,
            walk_mode: entry.walk_mode,
            base_class: catalog.by_id(&entry.base_id).and_then(|base| u16::try_from(base.class.0).ok()),
            pet_pattern: entry.pet_pattern,
            hidedead: entry.hidedead,
            type_word: catalog.titles().type_descriptor(key).ok().flatten().map(str::to_owned),
            is_boss: entry.prime_evil || catalog.titles().is_boss(key),
            resists: entry.resists,
        }
    }
}

/// `0xAC` bit widths from the installed catalog (module notes). A newtype because neither the trait nor the
/// catalog belongs to this crate; another decoder of `0xAC` can use it too.
#[derive(Clone, Copy)]
pub struct CatalogAssignTables<'a>(pub &'a MonsterCatalog);

impl AssignTables for CatalogAssignTables<'_> {
    fn comp_info(&self, class: MonsterClassId, component: usize) -> Option<u32> {
        let counts = self.0.resolve(CatalogClass(u32::from(class.0))).ok()?.component_choices?;
        counts.get(component).map(|&n| u32::from(n))
    }
    fn stat_send_bits(&self, stat: u16) -> Option<(u8, u8)> {
        self.0.assign_stat_bits(stat)
    }
}

/// Unit rank from the `0xAC` unique flags (module notes: superunique, champion, unique, minion).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MonsterRank {
    #[default]
    Normal,
    Champion,
    Unique,
    SuperUnique,
    Minion,
}

impl MonsterRank {
    pub fn of(info: &UniqueInfo) -> Self {
        if info.superunique {
            Self::SuperUnique
        } else if info.champion {
            Self::Champion
        } else if info.unique {
            Self::Unique
        } else if info.minion {
            Self::Minion
        } else {
            Self::Normal
        }
    }
}

/// Installed resolution of one superunique id, shared by every unit that carries it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SuperUniqueView {
    pub id: SuperUniqueId,
    /// superuniques.txt `Superunique` cell, when the row exists.
    pub key: Option<String>,
    /// Localized `Name` of the row; `None` when unresolved.
    pub name: Option<String>,
    /// superuniques.txt `Class` (monstats `Id`), when the row exists.
    pub class_id: Option<String>,
    /// Why the name is missing (UNRESOLVED text); `None` when resolved.
    pub unresolved: Option<String>,
}

impl SuperUniqueView {
    fn resolve(catalog: Option<&MonsterCatalog>, id: SuperUniqueId) -> Self {
        let missing = |why: String| Self { id, key: None, name: None, class_id: None, unresolved: Some(why) };
        let Some(catalog) = catalog else { return missing("UNRESOLVED: no installed monster catalog".into()) };
        let Some(row) = catalog.superunique(id.0) else {
            return missing(format!("UNRESOLVED: superunique id {} is in no superuniques.txt row", id.0));
        };
        let name = row.name.clone().filter(|n| !n.is_empty());
        Self {
            id,
            key: Some(row.key.clone()),
            unresolved: name
                .is_none()
                .then(|| format!("UNRESOLVED: superunique {} ({}) name key {:?} is in no string file", id.0, row.key, row.name_key)),
            name,
            class_id: Some(row.class_id.clone()),
        }
    }
}

/// The `0xAC` unique section of one unit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum MonsterInstance {
    /// The unique flag was read and clear: a plain unit of its class.
    #[default]
    Plain,
    /// The unique section as sent, its rank, the resolved superunique row when `info.superunique_id` is set, and
    /// the name / descriptor text built from them once for this spawn (module notes).
    Special { rank: MonsterRank, info: UniqueInfo, superunique: Option<Arc<SuperUniqueView>>, text: Arc<InstanceText> },
    /// Decoding stopped before the unique flag was known (components without tables, truncated or malformed
    /// stream): rank and title UNRESOLVED.
    Undecoded(AssignStop),
}

/// What the `0xAC` components say about a unit's model parts (module notes).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ModelParts {
    /// The component flag was read and clear: no server choice. What the original draws then is UNRESOLVED.
    #[default]
    NotSent,
    /// Components were sent but not read (no widths: no catalog, unknown class, no monstats2 lists), or decoding
    /// stopped before the component flag.
    Unknown,
    /// The selected code for each component, shared by copies of the unit.
    Chosen(Arc<PartSelection>),
}

impl ModelParts {
    pub fn selection(&self) -> Option<&PartSelection> {
        match self {
            Self::Chosen(s) => Some(s),
            _ => None,
        }
    }

    /// The shared selection, for the renderer's external unit (`ExternalUnit::parts`; d2r-render
    /// `map_cows::appearance` caches its lookup per shared `Arc`, so pass this clone, not a copy).
    pub fn shared(&self) -> Option<Arc<PartSelection>> {
        match self {
            Self::Chosen(s) => Some(s.clone()),
            _ => None,
        }
    }
}

/// The hover title resolved for this spawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonsterTitle<'a> {
    /// The localized class name: plain units, minions, and units whose name builder does not run.
    Class(&'a str),
    /// The localized `Name` of the unit's exact superuniques.txt row.
    SuperUnique(&'a str),
    /// A champion: "<champion title> <class name>".
    Champion(&'a str),
    /// A unique: Blood Raven's or a boss class's fixed name, or the name generated from its seed.
    Unique(&'a str),
    /// No localized title: unresolved class or superunique name, a name the installed tables cannot build, or an
    /// undecoded unique section. `class` is the class name for a caller that chooses a labelled host fallback; it is
    /// not the original title.
    Unresolved { class: Option<&'a str> },
}

impl<'a> MonsterTitle<'a> {
    /// The original title text, when it is known.
    pub fn known(self) -> Option<&'a str> {
        match self {
            Self::Class(t) | Self::SuperUnique(t) | Self::Champion(t) | Self::Unique(t) => Some(t),
            Self::Unresolved { .. } => None,
        }
    }
}

/// Presentation of the current monster death from confirmed states 104 and 118.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CorpsePresentation {
    pub hidden: bool,
    pub no_select: bool,
}

impl CorpsePresentation {
    pub fn allows_selection(self) -> bool {
        !self.hidden && !self.no_select
    }

    pub(crate) fn set(&mut self, state: u16, active: bool) {
        match state {
            99 | 172 => {
                // redeemed (99) / restinpeace (172): corpse consumed, cannot be selected or reused.
                if active {
                    self.no_select = true;
                }
            }
            104 => self.hidden = active, // corpse_nodraw
            107 | 173 => {
                // shatter (107: monstaydeath 1, hide 1) / corpseexp (173: monstaydeath 1)
                self.hidden = active;
                self.no_select = active;
            }
            118 => self.no_select = active, // corpse_noselect
            _ => {}
        }
    }
}

/// Base + equipped gear animation speeds from native `Event::HirelingSpeeds` (`0xE7`),
/// excluding temporary buffs/debuffs carried by unit state messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HirelingBaseSpeeds {
    /// Base attack animation speed percent (`100 - WSM + diminished(gear IAS)`), clamped to `u8`.
    pub attack_speed: u8,
    /// Base cast animation speed percent (`100 + diminished(gear FCR)`, `100..=175`) for Act III
    /// Iron Wolf hirelings; `0` for all other hireling types (default 100% cast base).
    pub cast_speed: u8,
}

/// Effective hireling attack and cast animation rate percentages (clamped 15..=175).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HirelingAnimRates {
    pub attack_rate_pct: u32,
    pub cast_rate_pct: u32,
}

/// Combine base+gear hireling animation speeds with active state `attackrate` (stat 68) deltas.
/// Non-Act III hirelings send `cast_speed == 0`, which maps to the default 100% cast rate.
pub fn compute_hireling_anim_rates(
    base: HirelingBaseSpeeds,
    state_attack_rate: i32,
) -> HirelingAnimRates {
    let attack_rate_pct = i32::from(base.attack_speed)
        .saturating_add(state_attack_rate)
        .clamp(15, 175) as u32;
    let cast_rate_pct = if base.cast_speed == 0 {
        100
    } else {
        u32::from(base.cast_speed).clamp(15, 175)
    };
    HirelingAnimRates {
        attack_rate_pct,
        cast_rate_pct,
    }
}

/// One live monster unit: the row UI and rendering read.
#[derive(Clone, Debug, PartialEq)]
pub struct MonsterUnit {
    pub id: ServerUnitId,
    /// 1 for the first `0xAC` of this id in the registry's life, +1 on every reuse.
    pub spawn: u32,
    pub class: Arc<MonsterClassView>,
    /// Last current position the server sent.
    pub position: Position,
    /// Path destination of the last `0x67` walk, cleared by any later packet that carries a current position.
    pub destination: Option<Position>,
    /// Last direction reported for this spawn by a monster mode packet.
    pub direction: Option<u8>,
    /// Target of the current mode (`MonsterPacket::aim`): the point or unit of the last mode packet, None after a
    /// mode packet without one (`0x67`, `0x69`, `0x6D`). `0xAB` keeps it.
    pub aim: Option<d2_gs::monsters::Aim>,
    /// Monster mode (monmode row, see `d2_gs::monsters::mode`).
    pub mode: u8,
    // Seeded on assignment for a spawn revealed mid-action. Independent of retargets and cast receipts.
    mode_entry_revision: u64,
    // Seeded on assignment so a spawn first observed in DEATH or DEAD has an identity too.
    death_revision: u64,
    pub corpse_presentation: CorpsePresentation,
    /// Server-confirmed body colour shift (states.txt `colorshift`, 1-based: 108 freeze/cold/holywindcold,
    /// 104 poison, 73 revive `ColorTransform_072`).
    pub color_shift: Option<u32>,
    /// Server-confirmed `freeze` (state 1) pauses animation solid.
    pub frozen: bool,
    /// Server-confirmed `shatter` (state 107) triggers frozen death ice shatter and hides the corpse.
    pub shattered: bool,
    /// Server-confirmed monster visual state flags (bit 0 = freeze 1, bit 1 = cold 11, bit 2 = poison 2).
    /// `None` until this spawn has observed any freeze/cold/poison state update.
    pub state_flags: Option<u8>,
    /// Confirmed `fade` (state 159) makes a living hireling or monster translucent via weighted OIT.
    pub faded: bool,
    /// Last action byte of a mode packet (`None` until one arrives).
    pub action: Option<u8>,
    pub life: Life128,
    /// Raw `0xAB` value (scale UNRESOLVED).
    pub life_message: Option<u8>,
    /// The last hit class the server sent: the byte of a GET_HIT / KNOCKBACK / DEATH mode packet,
    /// or a `0x0C` refresh ([`MonsterRegistry::apply_unit_hit`]). None until one arrives.
    pub hit_class: Option<u8>,
    /// Registry revision of the last `0x0C` refresh of this spawn (the hit overlay of a refresh).
    pub hit_refresh: Option<u64>,
    /// The `0xAC` unique section (rank, superunique row, modifiers, name seed).
    pub instance: MonsterInstance,
    /// `0xAC` component choice indices (monstats2 HD..S8 order), when sent and decoded.
    pub components: Option<[u8; 16]>,
    /// Those choices as HD part variants (module notes).
    pub parts: ModelParts,
    /// `0xAC` stats (ItemStatCost `send other`), as far as decoded.
    pub sent_stats: Vec<SentStat>,
    /// Where `0xAC` decoding stopped; `Complete` when every field was read.
    pub assign_stop: AssignStop,
    /// 31-bit `0xAC` stored owner (`owner_guid & 0x7FFF_FFFF`), when sent.
    pub stored_owner: Option<u32>,
    /// Stat 67 (`velocitypercent`) from the last `0x67` or `0x68`, if received. Used by `monster_motion`.
    pub velocity_percent: Option<i16>,
    /// Step count from `0x68` for the chase stopping range. Cleared by `0x67`.
    pub steps: Option<u8>,
    /// Revision and [`PointRule`] of the last update that carried a current position.
    pub point: (u64, PointRule),
    /// Revision at which this unit last changed.
    pub changed_at: u64,
    /// Monotonic revision of the last explicit `0x15` reassign placement;
    /// never overwritten by subsequent `0x68`/`0x69` packets in the same server batch.
    pub(crate) place_rev: u64,
    /// Skill and receipt revision of the latest `0x4C` or `0x4D` cast. Any other mode message clears the skill.
    pub cast: Option<(u16, u64)>,
    /// The mount this unit rides ([`MonsterRegistry::apply_mount_state`]): (unit id, spawn) of a known monster.
    pub mount: Option<(ServerUnitId, u32)>,
    /// The unit has ridden a mount in this spawn (its mount link is then sent with every update).
    pub rode: bool,
    /// Mount inputs: the `attached` state (143) is on; the `sourceunit` state (98) stats 353 / 354 (unit type, id);
    /// the monster target of the last Imp Teleport (330) cast.
    attached: bool,
    source: Option<(u8, u32)>,
    teleport_target: Option<u32>,
    /// Native `Event::HirelingSpeeds` base + gear animation speeds (`None` in classic 1.14d and for non-hirelings).
    pub hireling_base_speeds: Option<HirelingBaseSpeeds>,
    /// Temporary `attackrate` (stat 68) deltas per active state from `0xA7`..=`0xAA`.
    speed_state_deltas: BTreeMap<u16, i32>,
    /// Combined attack/cast animation rates (`None` when `hireling_base_speeds` is `None`).
    pub hireling_anim_rates: Option<HirelingAnimRates>,
    /// True once this spawn has received native hireling speeds, so clearing them also notifies the renderer.
    pub had_hireling_anim_rates: bool,
}

/// `D2R_MOUNT_TRACE=1`: log every mount resolution (inputs, wanted owner, old and new link) to stderr.
fn mount_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MOUNT_TRACE").is_ok_and(|v| v.trim() == "1"))
}

/// states.txt `attached`: a rider follows its mount.
pub const STATE_ATTACHED: u16 = 143;
/// states.txt `sourceunit`: the stored owner, as itemstatcost stats 353 (unit type) and 354 (unit id).
pub const STATE_SOURCEUNIT: u16 = 98;
const STAT_SOURCE_TYPE: u16 = 353;
const STAT_SOURCE_ID: u16 = 354;
/// skills.txt Imp Teleport: cast on a Siege Beast or Barricade Tower, it mounts the imp.
pub const IMP_TELEPORT: u16 = 330;

pub(crate) const ACT2_HIRELING: u16 = 338;
pub(crate) const HIRELING_JAB: u16 = 10;

/// How an incoming monster position affects the drawn position.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PointRule {
    /// Place the unit at the `0xAC` assignment or `0x15` warp point.
    #[default]
    Place,
    /// For `0x68`, `0x6B`, `0x6C` and `0x6D`, keep the drawn point within the previous
    /// mode's arrival threshold (`monster_motion::keeps`).
    Tolerate,
    /// A `0x69` mode update leaves the drawn position unchanged.
    Keep,
}

impl MonsterUnit {
    /// Only the Guard's validated Jab feed can start a hireling Jab. Ignore dead casters, queued
    /// casts and out-of-range point skills (mapped to u16::MAX) for both pose and aim.
    pub(crate) fn ignores_hireling_cast(&self, queued: bool, skill: u32) -> bool {
        if self.class.class == MonsterClassId(ACT2_HIRELING) || self.class.id.as_deref() == Some("act2hire") {
            return true;
        }
        crate::monster_skill_modes::is_hireling_class(self.class.class)
            && (!self.alive() || queued || skill == u32::from(HIRELING_JAB) || skill >= u32::from(u16::MAX))
    }

    /// A hireling can leave and re-enter an action between actor syncs, even in one millisecond.
    pub(crate) fn hireling_action_revision(&self) -> Option<u64> {
        (matches!(self.mode, mode::ATTACK1 | mode::ATTACK2 | mode::CAST | mode::SKILL1..=mode::SKILL4 | mode::SEQUENCE)
            && crate::monster_skill_modes::is_hireling_class(self.class.class))
            .then_some(self.mode_entry_revision)
    }

    /// False in the DEATH and DEAD modes.
    pub fn alive(&self) -> bool {
        self.mode != mode::DEATH && self.mode != mode::DEAD
    }

    /// Registry revision at the start of the current confirmed death. Pair with the
    /// world and actor spawn. Selection also requires DEAD and the current presentation.
    pub fn death_revision(&self) -> Option<u64> {
        (!self.alive()).then_some(self.death_revision)
    }

    pub fn label(&self) -> &str {
        &self.class.label
    }
    /// Rank from the `0xAC` flags (promoting plain Act Boss / Uber / Clone classes to gold);
    /// `None` while the unique section is undecoded.
    pub fn rank(&self) -> Option<MonsterRank> {
        self.instance.rank_for(&self.class)
    }
    /// The unique section as sent, when the unit has one.
    pub fn unique_info(&self) -> Option<&UniqueInfo> {
        match &self.instance {
            MonsterInstance::Special { info, .. } => Some(info),
            _ => None,
        }
    }
    /// The hover title (module notes).
    pub fn title(&self) -> MonsterTitle<'_> {
        self.instance.title(&self.class)
    }
    /// The descriptor line under the title (module notes); `None` when there is none or it is unresolved.
    pub fn descriptor(&self) -> Option<&str> {
        self.instance.descriptor()
    }
    /// The HUD subtitle line under the health bar: unique/minion descriptor when present,
    /// else the localized `Demon` / `Undead` classification for plain monsters and bosses.
    pub fn subtitle(&self) -> Option<&str> {
        self.instance.subtitle(&self.class)
    }
    pub fn entity_path(&self) -> Option<&str> {
        self.class.entity_path.as_deref()
    }
}

impl MonsterInstance {
    /// The distinct Ghostly flag of the server's monster assignment (`0xAC` ghostly bit or `monumod.txt` 36 `ghostly`).
    pub fn ghostly(&self) -> bool {
        matches!(self, Self::Special { info, .. } if info.ghostly || info.umods.contains(&36))
    }

    /// Rank from the `0xAC` flags; `None` while the unique section is undecoded. Shared by [`MonsterUnit`] and
    /// copies of the instance (`monster_view::ActorInput`).
    pub fn rank(&self) -> Option<MonsterRank> {
        match self {
            Self::Plain => Some(MonsterRank::Normal),
            Self::Special { rank, .. } => Some(*rank),
            Self::Undecoded(_) => None,
        }
    }

    /// Rank resolved with class boss metadata so plain Act Bosses / Ubers / Clones always take gold rank.
    pub fn rank_for(&self, class: &MonsterClassView) -> Option<MonsterRank> {
        match self {
            Self::Plain if class.is_boss => Some(MonsterRank::SuperUnique),
            _ => self.rank(),
        }
    }

    /// HUD subtitle line: unique/minion descriptor when available, else the class's `Demon`/`Undead`
    /// classification (never emitted while `Undecoded`).
    pub fn subtitle<'a>(&'a self, class: &'a MonsterClassView) -> Option<&'a str> {
        match self {
            Self::Special { text, .. } => text.descriptor.as_deref().or(class.type_word.as_deref()),
            Self::Plain => class.type_word.as_deref(),
            Self::Undecoded(_) => None,
        }
    }

    /// The hover title of a unit of `class` with this unique section (module notes).
    pub fn title<'a>(&'a self, class: &'a MonsterClassView) -> MonsterTitle<'a> {
        let class = class.name.as_deref().filter(|n| !n.is_empty());
        let by_class = class.map_or(MonsterTitle::Unresolved { class: None }, MonsterTitle::Class);
        match self {
            MonsterInstance::Plain => by_class,
            MonsterInstance::Undecoded(_) => MonsterTitle::Unresolved { class },
            MonsterInstance::Special { superunique, text, .. } => match &text.name {
                InstanceName::Class => by_class,
                InstanceName::SuperUnique => superunique
                    .as_ref()
                    .and_then(|s| s.name.as_deref())
                    .map_or(MonsterTitle::Unresolved { class }, MonsterTitle::SuperUnique),
                InstanceName::Champion(t) => MonsterTitle::Champion(t),
                InstanceName::Unique(t) => MonsterTitle::Unique(t),
                InstanceName::Unresolved(_) => MonsterTitle::Unresolved { class },
            },
        }
    }

    /// The descriptor line of this unique section (module notes).
    pub fn descriptor(&self) -> Option<&str> {
        match self {
            MonsterInstance::Special { text, .. } => text.descriptor.as_deref(),
            _ => None,
        }
    }

    /// Unique modifiers (`umods`) carried by this monster instance.
    pub fn umods(&self) -> &[u8] {
        match self {
            MonsterInstance::Special { info, .. } => &info.umods,
            _ => &[],
        }
    }
}

/// The name and descriptor of one spawn's unique section (module notes). Without a catalog only the builder's
/// branch is known: the class name, the superunique row, or UNRESOLVED.
fn instance_text(catalog: Option<&MonsterCatalog>, class: MonsterClassId, info: &UniqueInfo) -> InstanceText {
    let flags = TitleFlags { champion: info.champion, unique: info.unique, superunique: info.superunique, minion: info.minion };
    match catalog {
        Some(c) => c.instance_text(CatalogClass(u32::from(class.0)), flags, &info.umods, info.name_seed),
        None => {
            let name = if !flags.unique || info.umods.is_empty() {
                InstanceName::Class
            } else if flags.superunique {
                InstanceName::SuperUnique
            } else {
                InstanceName::Unresolved("UNRESOLVED: no installed monster catalog".into())
            };
            InstanceText { name, descriptor: None, unresolved: Vec::new() }
        }
    }
}

/// What one packet did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MonsterChange {
    Spawned { id: ServerUnitId, reused: bool },
    Updated(ServerUnitId),
    Removed(ServerUnitId),
    /// A `0x0A` / `0xAB` for another unit type.
    NotMonster,
    /// A packet for an id without a live `0xAC`, or a removal of an unknown id.
    UnknownUnit(ServerUnitId),
}

/// Live monsters of the current act.
pub struct MonsterRegistry {
    catalog: Option<Arc<MonsterCatalog>>,
    classes: HashMap<MonsterClassId, Arc<MonsterClassView>>,
    units: HashMap<ServerUnitId, MonsterUnit>,
    spawns: HashMap<ServerUnitId, u32>,
    act: Option<u8>,
    revision: u64,
    ignored: u64,
    notes: Vec<String>,
    noted: HashSet<MonsterClassId>,
    superuniques: HashMap<SuperUniqueId, Arc<SuperUniqueView>>,
    /// Instance text problems already noted (one note per distinct reason, not per spawn).
    noted_text: HashSet<String>,
    /// Remembers the last confirmed `MonsterInstance::Special`
    /// per `(ServerUnitId, MonsterClassId)` in the current act so a `mode::DEAD` `0xAC` corpse assignment
    /// that omits the unique section preserves its Champion/Unique/SuperUnique name & rank color.
    special_by_unit: HashMap<(ServerUnitId, MonsterClassId), MonsterInstance>,
}

impl MonsterRegistry {
    /// `catalog`: `MonsterCatalog::from_active(lang).map(Arc::new)`; `None` keeps working with unresolved
    /// labels (`monster #<class>`).
    pub fn new(catalog: Option<Arc<MonsterCatalog>>) -> Self {
        let mut registry = Self {
            catalog,
            classes: HashMap::new(),
            units: HashMap::new(),
            spawns: HashMap::new(),
            act: None,
            revision: 0,
            ignored: 0,
            notes: Vec::new(),
            noted: HashSet::new(),
            superuniques: HashMap::new(),
            noted_text: HashSet::new(),
            special_by_unit: HashMap::new(),
        };
        if let Some(c) = &registry.catalog {
            for (path, error) in c.missing() {
                registry.notes.push(format!("monster catalog: {path} unreadable: {error}"));
            }
        } else {
            registry.notes.push("monster catalog: no installed game files; monster names and models are UNRESOLVED".into());
        }
        registry
    }

    /// Refresh life and hit class from `0x0C` without changing mode, position or aim.
    /// Bit 0x80 marks a lightning-enchanted unique ([`d2_gs::monsters::split_get_hit_life`]).
    /// Keep the remaining life value as sent on the 128-point scale. Values above one may have been
    /// decremented, so a packed 1 can represent 1 or 2. The exact interpretation is unresolved.
    pub fn apply_unit_hit(&mut self, id: ServerUnitId, life: u8, hit_class: u8) -> MonsterChange {
        let Some(unit) = self.units.get_mut(&id) else {
            self.ignored += 1;
            return MonsterChange::UnknownUnit(id);
        };
        unit.life = Life128(d2_gs::monsters::split_get_hit_life(life).0.min(128));
        unit.hit_class = Some(hit_class);
        self.revision += 1;
        unit.changed_at = self.revision;
        unit.hit_refresh = Some(self.revision);
        MonsterChange::Updated(id)
    }

    /// S2C `0x4C` (`CastPacket::OnUnit`) / `0x4D` (`CastPacket::AtPoint`) cast by a
    /// living monster (`UNIT_MONSTER`, e.g. Fallen Shaman Resurrect / Fireball). Updates `unit.aim` toward the
    /// cast target so the caster turns to face it. Skips `act2hire` so confirmed `hireling_jab` ownership stays
    /// untouched.
    /// Records the confirmed skill and its pose for the draw's state selection.
    pub fn apply_cast(&mut self, id: ServerUnitId, aim: Aim, skill: u16) -> MonsterChange {
        self.apply_cast_update(id, aim, skill, false)
    }

    pub(crate) fn apply_cast_update(&mut self, id: ServerUnitId, aim: Aim, skill: u16, queued: bool) -> MonsterChange {
        let Some(unit) = self.units.get_mut(&id) else {
            self.ignored += 1;
            return MonsterChange::UnknownUnit(id);
        };
        if !unit.alive() || unit.ignores_hireling_cast(queued, u32::from(skill)) {
            return MonsterChange::Updated(id);
        }
        if skill == IMP_TELEPORT {
            unit.teleport_target = match aim {
                Aim::Unit(t) if t.unit_type == d2_gs::monsters::UNIT_MONSTER => Some(t.id.0),
                _ => None,
            };
        }
        if !matches!(aim, Aim::Point(Position { x: 0, y: 0 })) {
            unit.aim = Some(aim);
        }
        unit.destination = None;
        let next_mode = crate::monster_skill_modes::hireling_cast_pose(unit.class.class, skill)
            .unwrap_or_else(|| crate::monster_skill_modes::cast_mode(unit.class.id.as_deref(), skill));
        self.revision += 1;
        // Each sequence starts through its opening component, including consecutive identical casts.
        if next_mode != unit.mode || next_mode == mode::SEQUENCE {
            unit.mode_entry_revision = self.revision;
        }
        unit.mode = next_mode;
        unit.cast = Some((skill, self.revision));
        unit.changed_at = self.revision;
        if skill == IMP_TELEPORT {
            self.resolve_mount(id.0, "imp teleport");
        }
        MonsterChange::Updated(id)
    }

    /// Apply 0x57 (`crate::wire::unit_facts`) to a known monster. Replace its name seed and
    /// first three modifiers, mark it unique and add the champion flag if present. Rebuild the text
    /// for the new modifiers. Their visual effects remain unresolved.
    pub fn apply_kind(&mut self, id: ServerUnitId, name_seed: u16, umods: [u8; 3], champion: bool) -> MonsterChange {
        let Some(unit) = self.units.get_mut(&id) else {
            self.ignored += 1;
            return MonsterChange::UnknownUnit(id);
        };
        let (mut info, superunique) = match &unit.instance {
            MonsterInstance::Special { info, superunique, .. } => (info.clone(), superunique.clone()),
            _ => (UniqueInfo::default(), None),
        };
        let mut mods = info.umods.clone();
        if mods.len() < umods.len() {
            mods.resize(umods.len(), 0);
        }
        mods[..umods.len()].copy_from_slice(&umods);
        info.umods = mods.into_iter().take_while(|&m| m != 0).collect();
        info.name_seed = name_seed;
        info.champion |= champion;
        info.unique = true;
        let text = instance_text(self.catalog.as_deref(), unit.class.class, &info);
        let special = MonsterInstance::Special { rank: MonsterRank::of(&info), info, superunique, text: Arc::new(text) };
        let class = unit.class.class;
        unit.instance = special.clone();
        if std::env::var("D2R_CORPSE_ELITE_COLOR").map_or(true, |v| v.trim() != "0") {
            self.special_by_unit.insert((id, class), special);
        }
        self.revision += 1;
        unit.changed_at = self.revision;
        MonsterChange::Updated(id)
    }

    /// Fire Bolt contact capture. Only decoded geometry, collision state and spawn identity are logged.
    pub fn trace_firebolt_contact(
        &self,
        event: &d2_gs::d2gs::WorldEvent,
        stat_width: impl Fn(u16) -> Option<d2_gs::unit_states::SendWidth>,
        now_ms: u64,
    ) {
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::hirelings::PetPacket;
        use d2_gs::monsters::UNIT_MONSTER;
        use d2_gs::skill_casts::CastPacket;
        use d2_gs::unit_states::StateMessage;
        use crate::native_profile::decode_state_message;
        // Classic state 105 carries itemstatcost stat 172 (alignment).
        const ALIGNMENT_STATE: u16 = 105;
        const ALIGNMENT_STAT: u16 = 172;
        static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ENABLED.get_or_init(|| std::env::var("D2R_CLIENT_FIRE_BOLT_CONTACT_TRACE").is_ok_and(|v| v == "1")) {
            return;
        }
        let spawn = |id| self.spawns.get(&ServerUnitId(id)).copied();
        let clock = || std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_millis();
        match event {
            WorldEvent::Monster(packet) if packet.is_monster() => {
                let id = packet.unit_id();
                if matches!(packet, MonsterPacket::Removed { .. }) {
                    eprintln!("firebolt-contact net t={} play={now_ms} remove id={} spawn={:?}", clock(), id.0, spawn(id.0));
                } else if let Some(unit) = self.get(id) {
                    let assignment = matches!(packet, MonsterPacket::Assign(_));
                    let align = unit.sent_stats.iter().find(|s| s.stat == ALIGNMENT_STAT).map(|s| s.value);
                    eprintln!(
                        "firebolt-contact net t={} play={now_ms} monster id={} spawn={} assign={} class={} size={:?} pos={},{} dest={:?} mode={} life={} hit={:?} assign_align={align:?} assign_stop={:?}",
                        clock(), id.0, unit.spawn, assignment, unit.class.class.0, unit.class.size_x,
                        unit.position.x, unit.position.y, unit.destination.map(|p| (p.x, p.y)),
                        unit.mode, unit.life.0, unit.hit_class, unit.assign_stop,
                    );
                }
            }
            WorldEvent::UnitState(bytes) if crate::wire::state_header::state_header(bytes).is_some_and(|h| h.unit_type == UNIT_MONSTER) => {
                let Ok((message, _)) = decode_state_message(bytes, stat_width) else {
                    eprintln!("firebolt-contact net t={} play={now_ms} monster-state undecodable", clock());
                    return;
                };
                let (_, id) = message.unit();
                let align = |stats: &[d2_gs::unit_states::StateStat]| {
                    stats.iter().find(|s| s.stat == ALIGNMENT_STAT).map(|s| s.value)
                };
                let observation = match message {
                    StateMessage::All { states, .. } => Some(("list", states.iter().find(|(state, _)| *state == ALIGNMENT_STATE)
                        .map(|(_, stats)| stats.as_deref().and_then(align)))),
                    StateMessage::Set { state: ALIGNMENT_STATE, stats, .. } => Some(("set", Some(align(&stats)))),
                    StateMessage::On { state: ALIGNMENT_STATE, .. } => Some(("on", Some(None))),
                    StateMessage::Off { state: ALIGNMENT_STATE, .. } => Some(("off", None)),
                    _ => None,
                };
                if let Some((kind, align)) = observation {
                    eprintln!("firebolt-contact net t={} play={now_ms} alignment {kind} id={id} spawn={:?} stat={align:?}", clock(), spawn(id));
                }
            }
            WorldEvent::Cast(CastPacket::ObjectState { unit_type, unit_id, message, targetable, anim_mode }) => {
                eprintln!("firebolt-contact net t={} play={now_ms} state0e type={unit_type} id={unit_id} message={message} targetable={targetable} mode={anim_mode}", clock());
            }
            WorldEvent::Cast(CastPacket::UnitHit { unit_type: UNIT_MONSTER, unit_id, life, hit_class, .. }) => {
                eprintln!("firebolt-contact net t={} play={now_ms} victim id={unit_id} spawn={:?} life={life} hit={hit_class:#x}", clock(), spawn(*unit_id));
            }
            WorldEvent::Pet(PetPacket::Update { added, owner, pet, .. }) => {
                eprintln!("firebolt-contact net t={} play={now_ms} pet added={added} id={pet} spawn={:?} owner={owner}", clock(), spawn(*pet));
            }
            _ => {}
        }
    }

    /// Log monster packets with the previous mode. `D2R_MONSTER_MODE_TRACE` selects a label
    /// substring, `*` includes all units and `0` disables tracing.
    fn mode_trace(&mut self, id: ServerUnitId, packet: &MonsterPacket) {
        static FILTER: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
        let filter = FILTER.get_or_init(|| std::env::var("D2R_MONSTER_MODE_TRACE").ok().filter(|v| !v.trim().is_empty()));
        if filter.as_deref() == Some("0") {
            return;
        }
        let (label, before, npc) = match packet {
            MonsterPacket::Assign(a) => {
                let class = self.class(a.class);
                (class.label.clone(), None, class.npc)
            }
            _ => match self.units.get(&id) {
                Some(u) => (u.class.label.clone(), Some(u.mode), u.class.npc),
                None => ("?".into(), None, true),
            },
        };
        match filter {
            Some(filter) if filter != "*" && !label.contains(filter.as_str()) => return,
            Some(_) => {}
            // By default, trace only the first few non-NPC monsters. Bound the log by
            // `TRACE_UNITS` units and `TRACE_LINES` lines.
            None => {
                const TRACE_UNITS: usize = 4;
                const TRACE_LINES: usize = 400;
                static TRACED: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());
                static LINES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
                let mut traced = TRACED.lock().unwrap_or_else(|p| p.into_inner());
                if !traced.contains(&id.0) {
                    if npc || traced.len() >= TRACE_UNITS || !matches!(packet, MonsterPacket::Assign(_)) {
                        return;
                    }
                    traced.push(id.0);
                }
                if LINES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) >= TRACE_LINES {
                    return;
                }
            }
        }
        let body = match packet {
            MonsterPacket::Assign(a) => format!("Assign class {:?} at {:?} mode {}", a.class, a.position, a.mode()),
            other => format!("{other:?}"),
        };
        eprintln!("mtrace rev {} unit {} {label} mode {before:?}: {body}", self.revision, id.0);
    }

    pub fn apply(&mut self, packet: &MonsterPacket) -> MonsterChange {
        if !packet.is_monster() {
            return MonsterChange::NotMonster;
        }
        let id = packet.unit_id();
        self.mode_trace(id, packet);
        if let MonsterPacket::Assign(assign) = packet {
            let class = self.class(assign.class);
            let bits = match self.catalog.as_deref() {
                Some(catalog) => assign.decode_bits(Some(&CatalogAssignTables(catalog))),
                None => assign.decode_bits(None),
            };
            let (components, sent_stats, assign_stop, stored_owner) = (bits.components, bits.stats, bits.stop, bits.stored_owner);
            let parts = match (&components, self.catalog.as_deref()) {
                (Some(choices), Some(catalog)) => catalog
                    .part_selection(CatalogClass(u32::from(assign.class.0)), choices, self.act)
                    .map_or(ModelParts::Unknown, |s| ModelParts::Chosen(Arc::new(s))),
                (Some(_), None) => ModelParts::Unknown,
                // The unique flag follows the component section: read means the component flag was read clear.
                (None, _) if bits.unique.is_some() || matches!(assign_stop, AssignStop::Complete | AssignStop::NeedStatBits { .. }) => {
                    ModelParts::NotSent
                }
                (None, _) => ModelParts::Unknown,
            };
            let mode = assign.mode();
            let preserve_corpse_elite = std::env::var("D2R_CORPSE_ELITE_COLOR").map_or(true, |v| v.trim() != "0");
            let instance = match bits.unique {
                Some(info) => {
                    let text = instance_text(self.catalog.as_deref(), assign.class, &info);
                    for why in &text.unresolved {
                        if self.catalog.is_some() && self.noted_text.insert(why.clone()) {
                            self.notes.push(why.clone());
                        }
                    }
                    let special = MonsterInstance::Special {
                        rank: MonsterRank::of(&info),
                        superunique: info.superunique_id.map(|su| self.superunique(su)),
                        text: Arc::new(text),
                        info,
                    };
                    if preserve_corpse_elite {
                        self.special_by_unit.insert((id, assign.class), special.clone());
                    }
                    special
                }
                // Stats follow the unique section: a stop there means the unique flag was read clear.
                None if matches!(assign_stop, AssignStop::Complete | AssignStop::NeedStatBits { .. }) => {
                    if preserve_corpse_elite && mode == mode::DEAD {
                        self.units
                            .get(&id)
                            .filter(|prev| prev.class.class == assign.class && matches!(prev.instance, MonsterInstance::Special { .. }))
                            .map(|prev| prev.instance.clone())
                            .or_else(|| self.special_by_unit.get(&(id, assign.class)).cloned())
                            .unwrap_or(MonsterInstance::Plain)
                    } else {
                        self.special_by_unit.remove(&(id, assign.class));
                        MonsterInstance::Plain
                    }
                }
                None => MonsterInstance::Undecoded(assign_stop),
            };
            let spawn = self.spawns.entry(id).or_insert(0);
            *spawn += 1;
            self.revision += 1;
            let corpse_presentation = if mode == mode::DEAD && class.hidedead && hidedead_on() {
                CorpsePresentation { hidden: true, no_select: true }
            } else {
                CorpsePresentation::default()
            };
            let unit = MonsterUnit {
                id,
                spawn: *spawn,
                class,
                position: assign.position,
                destination: None,
                direction: None,
                aim: None,
                mode,
                mode_entry_revision: self.revision,
                death_revision: self.revision,
                corpse_presentation,
                color_shift: None,
                frozen: false,
                shattered: false,
                state_flags: None,
                faded: false,
                action: None,
                life: assign.life,
                life_message: None,
                hit_class: None,
                instance,
                components,
                parts,
                sent_stats,
                assign_stop,
                stored_owner,
                velocity_percent: None,
                steps: None,
                point: (self.revision, PointRule::Place),
                changed_at: self.revision,
                place_rev: self.revision,
                cast: None,
                mount: None,
                rode: false,
                attached: false,
                source: None,
                teleport_target: None,
                hit_refresh: None,
                hireling_base_speeds: None,
                speed_state_deltas: BTreeMap::new(),
                hireling_anim_rates: None,
                had_hireling_anim_rates: false,
            };
            let reused = self.units.insert(id, unit).is_some();
            self.resolve_riders_of(id);
            return MonsterChange::Spawned { id, reused };
        }
        if let MonsterPacket::Removed { .. } = packet {
            return if self.units.remove(&id).is_some() {
                self.revision += 1;
                MonsterChange::Removed(id)
            } else {
                self.ignored += 1;
                MonsterChange::UnknownUnit(id)
            };
        }
        let Some(unit) = self.units.get_mut(&id) else {
            self.ignored += 1;
            return MonsterChange::UnknownUnit(id);
        };
        let was_alive = unit.alive();
        let previous_mode = unit.mode;
        if let Some(&m) = packet.modes().first() {
            unit.mode = m;
            unit.cast = None; // Another mode message clears the current skill
        }
        if let Some(direction) = packet.direction() {
            unit.direction = Some(direction);
        }
        if !matches!(packet, MonsterPacket::UnitLife { .. }) {
            // A 0x6B with no point still confirms its separate actor origin, but supplies no heading.
            unit.aim = packet.aim().filter(|aim| !matches!(aim, Aim::Point(Position { x: 0, y: 0 })));
        }
        // GET_HIT, KNOCKBACK and DEATH supply the hit class. Other modes keep the last value.
        if matches!(unit.mode, mode::GET_HIT | mode::KNOCKBACK | mode::DEATH) {
            if let MonsterPacket::Move { hit_class, .. }
            | MonsterPacket::MoveToTarget { hit_class, .. }
            | MonsterPacket::Action { hit_class, .. }
            | MonsterPacket::ActionAt { hit_class, .. } = *packet
            {
                unit.hit_class = Some(hit_class);
            }
        }
        match *packet {
            MonsterPacket::Move { action, position, max_distance_or_life, velocity_percent, .. } => {
                unit.action = Some(action);
                unit.velocity_percent = Some(velocity_percent);
                unit.steps = None;
                if unit.mode == mode::KNOCKBACK {
                    unit.life = Life128(max_distance_or_life);
                }
                unit.destination = Some(position);
            }
            MonsterPacket::MoveToTarget { action, position, max_distance_or_life, velocity_percent, steps_or_distance, .. } => {
                unit.action = Some(action);
                unit.velocity_percent = Some(velocity_percent);
                unit.steps = Some(steps_or_distance);
                if unit.mode == mode::KNOCKBACK {
                    unit.life = Life128(max_distance_or_life);
                }
                unit.position = position;
                unit.destination = None;
            }
            // The 0x69 no-path GET_HIT and Block dispatches keep the actor in place.
            // Untargeted Block uses (0, 0xffff). A targeted Block names its unit in 0x6A.
            MonsterPacket::Action { action: action @ (6 | 0x12), mode_data, .. } => {
                unit.action = Some(action);
                unit.destination = None;
                if action == 6 {
                    // Keep life on zero. Undo the one-point reduction for packed values above one.
                    let (life, _) = d2_gs::monsters::split_get_hit_life(mode_data);
                    if life != 0 {
                        unit.life = Life128(life + u8::from(life > 1));
                    }
                }
            }
            MonsterPacket::Action { action, position, .. } | MonsterPacket::ActionAt { action, position, .. } => {
                unit.action = Some(action);
                // DEATH can carry an empty (0, 0) position outside all act rooms.
                // Keep the last point unless D2R_CLIENT_MODE_ZERO_POS=0.
                if position != (Position { x: 0, y: 0 }) || std::env::var("D2R_CLIENT_MODE_ZERO_POS").is_ok_and(|v| v.trim() == "0") {
                    unit.position = position;
                }
                unit.destination = None;
            }
            MonsterPacket::TargetActionAt { action, position, .. } => {
                unit.action = Some(action);
                unit.position = position;
                unit.destination = None;
            }
            MonsterPacket::TargetAction { action, .. } => unit.action = Some(action),
            MonsterPacket::Stop { position, life, .. } => {
                unit.mode = mode::NEUTRAL;
                unit.cast = None;
                unit.position = position;
                unit.destination = None;
                unit.life = life;
            }
            MonsterPacket::UnitLife { life, .. } => unit.life_message = Some(life),
            MonsterPacket::Assign(_) | MonsterPacket::Removed { .. } => unreachable!("handled above"),
        }
        self.revision += 1;
        if unit.mode != previous_mode {
            unit.mode_entry_revision = self.revision;
        }
        // The messages that carry a current point (`PointRule`); 0x67, 0x6A and 0xAB carry none.
        let rule = match *packet {
            MonsterPacket::MoveToTarget { .. } | MonsterPacket::ActionAt { .. } | MonsterPacket::TargetActionAt { .. } | MonsterPacket::Stop { .. } => {
                Some(PointRule::Tolerate)
            }
            MonsterPacket::Action { .. } => Some(PointRule::Keep),
            _ => None,
        };
        if let Some(rule) = rule {
            unit.point = (self.revision, rule);
        }
        if unit.alive() {
            unit.corpse_presentation = CorpsePresentation::default();
        } else {
            if was_alive || (previous_mode == mode::DEAD && unit.mode == mode::DEATH) {
                unit.death_revision = self.revision;
                // melee test log (`D2R_DEATH_LOG=1`): the confirmed server death, to time the death clip against it.
                if std::env::var("D2R_DEATH_LOG").is_ok_and(|v| v.trim() == "1") {
                    eprintln!("death server death of unit {} ({}) mode {} at revision {}", id.0, unit.class.label, unit.mode, self.revision);
                }
            }
            if unit.mode == mode::DEAD && unit.class.hidedead && hidedead_on() {
                unit.corpse_presentation = CorpsePresentation { hidden: true, no_select: true };
            }
        }
        unit.changed_at = self.revision;
        MonsterChange::Updated(id)
    }

    /// Apply a state presentation update to the receiving generation while it is still dead or dying.
    pub(crate) fn apply_corpse_presentation(&mut self, id: ServerUnitId, spawn: u32, mut presentation: CorpsePresentation) {
        if let Some(unit) = self.units.get_mut(&id)
            && unit.spawn == spawn && !unit.alive()
        {
            if unit.mode == mode::DEAD && unit.class.hidedead && hidedead_on() {
                presentation.hidden = true;
                presentation.no_select = true;
            }
            if unit.corpse_presentation != presentation {
                unit.corpse_presentation = presentation;
                self.revision += 1;
                unit.changed_at = self.revision;
            }
        }
    }

    /// Apply the confirmed body color shift (`states.txt` `colorshift` by `colorpri`),
    /// freeze pause (`state 1`), shatter flag (`state 107`), and `Fade` translucency (`state 159`).
    pub(crate) fn apply_color_shift(
        &mut self,
        id: ServerUnitId,
        spawn: u32,
        shift: Option<u32>,
        frozen: bool,
        shattered: bool,
        faded: bool,
    ) {
        if let Some(unit) = self.units.get_mut(&id)
            && unit.spawn == spawn
            && (unit.color_shift != shift
                || unit.frozen != frozen
                || unit.shattered != shattered
                || unit.faded != faded)
        {
            unit.color_shift = shift;
            unit.frozen = frozen;
            unit.shattered = shattered;
            unit.faded = faded;
            self.revision += 1;
            unit.changed_at = self.revision;
        }
    }

    /// A monster's `attached` / `sourceunit` state message: while `attached` is on, the unit rides its stored owner
    /// (the `sourceunit` stats, else the target of its last Imp Teleport) when that monster is known.
    pub(crate) fn apply_mount_state(&mut self, msg: &d2_gs::unit_states::StateMessage) {
        use d2_gs::unit_states::{StateMessage as M, StateStat};
        let (kind, id) = msg.unit();
        if kind != d2_gs::monsters::UNIT_MONSTER {
            return;
        }
        let source = |stats: &[StateStat]| {
            let t = stats.iter().find(|s| s.stat == STAT_SOURCE_TYPE)?.value;
            let i = stats.iter().find(|s| s.stat == STAT_SOURCE_ID)?.value;
            Some((u8::try_from(t).ok()?, i as u32))
        };
        let Some(unit) = self.units.get_mut(&ServerUnitId(id)) else { return };
        match msg {
            M::All { states, .. } => {
                unit.attached = states.iter().any(|(s, _)| *s == STATE_ATTACHED);
                unit.source = states.iter().find(|(s, _)| *s == STATE_SOURCEUNIT).and_then(|(_, st)| st.as_deref().and_then(source));
            }
            M::On { state: STATE_ATTACHED, .. } | M::Set { state: STATE_ATTACHED, .. } => unit.attached = true,
            M::Off { state: STATE_ATTACHED, .. } => unit.attached = false,
            M::Set { state: STATE_SOURCEUNIT, stats, .. } => unit.source = source(stats.as_slice()),
            M::Off { state: STATE_SOURCEUNIT, .. } => unit.source = None,
            _ => return,
        }
        self.resolve_mount(id, "state");
    }

    /// The monster id a unit wants to ride: with `attached` on, its stored monster owner, else its Imp Teleport target.
    fn wanted_mount(unit: &MonsterUnit) -> Option<u32> {
        unit.attached.then(|| match unit.source {
            Some((t, i)) if t == d2_gs::monsters::UNIT_MONSTER => Some(i),
            Some(_) => None,
            None => unit.teleport_target,
        }).flatten().filter(|m| *m != unit.id.0)
    }

    /// Links a unit to the current spawn of the mount it wants, when that monster is known.
    fn resolve_mount(&mut self, id: u32, why: &str) {
        let Some(unit) = self.units.get(&ServerUnitId(id)) else { return };
        let want = Self::wanted_mount(unit);
        let mount = want.and_then(|m| self.units.get(&ServerUnitId(m)).map(|u| (u.id, u.spawn)));
        let unit = self.units.get_mut(&ServerUnitId(id)).expect("present");
        if mount_trace() {
            eprintln!(
                "mount rev {} unit {id} ({}) {why}: attached {} source {:?} teleport {:?} want {want:?} mount {:?} -> {:?}",
                self.revision,
                unit.class.label,
                unit.attached,
                unit.source,
                unit.teleport_target,
                unit.mount.map(|(m, s)| (m.0, s)),
                mount.map(|(m, s)| (m.0, s)),
            );
        }
        if unit.mount != mount {
            unit.mount = mount;
            unit.rode |= mount.is_some();
            self.revision += 1;
            unit.changed_at = self.revision;
        }
    }

    /// A monster spawned: riders that want it (a mount that entered the view after its rider's states, or a new spawn
    /// of a known mount) link to this spawn.
    fn resolve_riders_of(&mut self, mount: ServerUnitId) {
        let riders: Vec<u32> = self
            .units
            .values()
            .filter(|u| Self::wanted_mount(u) == Some(mount.0))
            .map(|u| u.id.0)
            .collect();
        for rider in riders {
            self.resolve_mount(rider, "mount spawned");
        }
    }

    /// Update server-confirmed visual state flags (freeze/cold/poison) on a monster spawn.
    pub(crate) fn apply_state_flags(&mut self, id: ServerUnitId, spawn: u32, flags: u8) {
        if let Some(unit) = self.units.get_mut(&id)
            && unit.spawn == spawn
            && unit.state_flags != Some(flags)
        {
            unit.state_flags = Some(flags);
            self.revision += 1;
            unit.changed_at = self.revision;
        }
    }

    fn recompute_hireling_anim_rates(unit: &mut MonsterUnit) -> bool {
        let next = unit.hireling_base_speeds.map(|base| {
            let d_ar = unit
                .speed_state_deltas
                .values()
                .copied()
                .fold(0i32, i32::saturating_add);
            compute_hireling_anim_rates(base, d_ar)
        });
        if unit.hireling_anim_rates != next {
            unit.hireling_anim_rates = next;
            unit.had_hireling_anim_rates |= next.is_some();
            true
        } else {
            false
        }
    }

    /// Apply native `Event::HirelingSpeeds` base+gear values to the matching spawn and recompute effective rates.
    pub fn apply_hireling_base_speeds(&mut self, id: ServerUnitId, spawn: u32, speeds: Option<HirelingBaseSpeeds>) {
        if let Some(unit) = self.units.get_mut(&id)
            && unit.spawn == spawn
            && unit.hireling_base_speeds != speeds
        {
            unit.hireling_base_speeds = speeds;
            if Self::recompute_hireling_anim_rates(unit) {
                self.revision += 1;
                unit.changed_at = self.revision;
            }
        }
    }

    /// Clear all native hireling speed overrides (e.g. capability revoked, act unload, or session end).
    pub fn clear_hireling_speeds(&mut self) {
        let mut any = false;
        for unit in self.units.values_mut() {
            if unit.hireling_base_speeds.take().is_some() && Self::recompute_hireling_anim_rates(unit) {
                any = true;
            }
        }
        if any {
            self.revision += 1;
            for unit in self.units.values_mut() {
                if unit.had_hireling_anim_rates && unit.hireling_anim_rates.is_none() {
                    unit.changed_at = self.revision;
                }
            }
        }
    }

    /// Whether a live monster currently tracks temporary speed stat deltas under `state`.
    pub(crate) fn has_speed_state(&self, id: ServerUnitId, state: u16) -> bool {
        self.units.get(&id).is_some_and(|u| u.speed_state_deltas.contains_key(&state))
    }

    /// Update a monster's temporary `attackrate` (stat 68) state deltas from a decoded `0xA7`..=`0xAA` state message.
    /// Never sets `hireling_anim_rates` when `hireling_base_speeds` is absent (classic 1.14d stays untouched).
    pub fn apply_speed_state(&mut self, msg: &d2_gs::unit_states::StateMessage) {
        use d2_gs::unit_states::{StateMessage as M, StateStat};
        const STAT_ATTACKRATE: u16 = 68;

        let (kind, id) = msg.unit();
        if kind != d2_gs::monsters::UNIT_MONSTER {
            return;
        }
        let Some(unit) = self.units.get_mut(&ServerUnitId(id)) else { return };
        let delta_of = |stats: &[StateStat]| -> i32 {
            let mut ar = 0i32;
            for s in stats {
                if s.stat == STAT_ATTACKRATE {
                    ar = ar.saturating_add(s.value);
                }
            }
            ar
        };
        let mut map_changed = false;
        match msg {
            M::All { states, .. } => {
                let mut next = BTreeMap::new();
                for (state, stats) in states {
                    if let Some(stats) = stats {
                        let d = delta_of(stats);
                        if d != 0 {
                            next.insert(*state, d);
                        }
                    }
                }
                if unit.speed_state_deltas != next {
                    unit.speed_state_deltas = next;
                    map_changed = true;
                }
            }
            M::Set { state, stats, .. } => {
                let d = delta_of(stats);
                if d == 0 {
                    map_changed = unit.speed_state_deltas.remove(state).is_some();
                } else {
                    map_changed = unit.speed_state_deltas.insert(*state, d) != Some(d);
                }
            }
            M::On { state, .. } | M::Off { state, .. } => {
                map_changed = unit.speed_state_deltas.remove(state).is_some();
            }
        }
        if map_changed && Self::recompute_hireling_anim_rates(unit) {
            self.revision += 1;
            unit.changed_at = self.revision;
        }
    }

    /// A `0x15` reassignment for a monster (unit type 1) ends travel at the confirmed point.
    /// Retain mode, life and sampled facing.
    pub fn apply_position(&mut self, id: ServerUnitId, position: Position) -> MonsterChange {
        let Some(unit) = self.units.get_mut(&id) else {
            return MonsterChange::UnknownUnit(id);
        };
        unit.position = position;
        unit.destination = None;
        unit.velocity_percent = None;
        unit.steps = None;
        self.revision += 1;
        unit.point = (self.revision, PointRule::Place); // A warp places the unit
        unit.place_rev = self.revision; // Survive same-batch 0x68/0x69 overwrites
        unit.changed_at = self.revision;
        MonsterChange::Updated(id)
    }

    /// `WorldEvent::ActLoaded`: drops every unit of the previous act. The class cache and the spawn counters
    /// stay, so an id reused in the new act still gets a new `spawn`.
    pub fn reset_act(&mut self, act: u8) {
        self.act = Some(act);
        self.units.clear();
        self.special_by_unit.clear();
        self.revision += 1;
    }

    /// Leaving the game: drops units, the act and the spawn counters (the class cache stays).
    pub fn clear(&mut self) {
        self.units.clear();
        self.spawns.clear();
        self.special_by_unit.clear();
        self.act = None;
        self.revision += 1;
    }

    /// The installed resolution of a class (cached; one note per unresolved class).
    pub fn class(&mut self, class: MonsterClassId) -> Arc<MonsterClassView> {
        if let Some(v) = self.classes.get(&class) {
            return v.clone();
        }
        let view = Arc::new(MonsterClassView::resolve(self.catalog.as_deref(), class));
        if let Some(problem) = &view.unresolved
            && self.catalog.is_some()
            && self.noted.insert(class)
        {
            self.notes.push(problem.clone());
        }
        self.classes.insert(class, view.clone());
        view
    }

    /// The installed resolution of a superunique id (cached; one note per unresolved id).
    pub fn superunique(&mut self, id: SuperUniqueId) -> Arc<SuperUniqueView> {
        if let Some(v) = self.superuniques.get(&id) {
            return v.clone();
        }
        let view = Arc::new(SuperUniqueView::resolve(self.catalog.as_deref(), id));
        if let Some(problem) = &view.unresolved
            && self.catalog.is_some()
        {
            self.notes.push(problem.clone());
        }
        self.superuniques.insert(id, view.clone());
        view
    }

    pub fn get(&self, id: ServerUnitId) -> Option<&MonsterUnit> {
        self.units.get(&id)
    }
    /// Live units sorted by server id (stable order for UI lists).
    pub fn rows(&self) -> Vec<&MonsterUnit> {
        let mut rows: Vec<_> = self.units.values().collect();
        rows.sort_by_key(|u| u.id);
        rows
    }
    /// Live units without ordering (render loops).
    pub fn units(&self) -> impl Iterator<Item = &MonsterUnit> {
        self.units.values()
    }
    pub fn len(&self) -> usize {
        self.units.len()
    }
    pub fn is_empty(&self) -> bool {
        self.units.is_empty()
    }
    /// Grows on every change; equal values mean nothing to rebuild.
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn act(&self) -> Option<u8> {
        self.act
    }
    /// Packets for unknown units so far.
    pub fn ignored(&self) -> u64 {
        self.ignored
    }
    /// Resolution notes since the last call (catalog files, unresolved classes), each at most once.
    pub fn take_notes(&mut self) -> Vec<String> {
        std::mem::take(&mut self.notes)
    }
    pub fn catalog(&self) -> Option<&MonsterCatalog> {
        self.catalog.as_deref()
    }
    pub fn catalog_arc(&self) -> Option<Arc<MonsterCatalog>> {
        self.catalog.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use d2r_assets::monster_catalog::{self as cat, MonsterFiles};
    use d2_gs::monsters::{MonsterAssign, UNIT_MONSTER, UnitRef};

    struct Fake(HashMap<&'static str, Vec<u8>>, HashSet<String>);
    impl MonsterFiles for Fake {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).cloned().ok_or_else(|| format!("{rel} missing"))
        }
        fn contains(&self, rel: &str) -> bool {
            self.1.contains(rel)
        }
    }

    fn catalog() -> Arc<MonsterCatalog> {
        let monstats = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tdemon\tlUndead\n\
            skeleton1\t0\tskeleton1\tSkeleton\tskeleton1\tSK\t1\t\t1\n\
            cain1\t1\t\tDeckardCain\t\tDC\t1\t\t\n\
            Expansion\t\t\t\t\t\t\t\t\n\
            trap-firebolt\t2\t\ta trap\t\t9A\t1\t\t\n\
            fallen5\t3\tfallen1\tWarpedFallen\t\tFA\t1\t1\t\n";
        // Class and superunique names by key; the title strings by their installed classic id (d2r-assets
        // `monster_catalog::titles`); test rows for the affix tables (3 prefixes, 4 suffixes, 3 appellations).
        let strings = br#"[{"Key":"Skeleton","enUS":"Skeleton"},{"Key":"WarpedFallen","enUS":"Warped One"},{"Key":"Bonebreak","enUS":"Bonebreaker"},
            {"id":3221,"Key":"minion","enUS":"Minion"},{"id":10077,"Key":"UndeadDescriptX","enUS":"Undead"},{"id":10078,"Key":"DemonID","enUS":"Demon"},
            {"id":3205,"Key":"uniquextrastrong","enUS":"Extra Strong"},{"id":3206,"Key":"uniqueextrafast","enUS":"Extra Fast"},
            {"id":3208,"Key":"uniquemagicresistance","enUS":"Magic Resistant"},{"id":3211,"Key":"monsteruniqueprop2","enUS":"Lightning Enchanted"}]"#;
        let ui = br#"[{"id":1721,"Key":"Monster1Format","enUS":"%0 %1"},{"id":1722,"Key":"Monster2Format","enUS":"%0 %1 %2"},{"id":11072,"Key":"strChampionFormatXp","enUS":"%0 %1"}]"#;
        let affixes = br#"[{"Key":"GloomUM","enUS":"Gloom"},{"Key":"Gray","enUS":"Gray"},{"Key":"DireUM","enUS":"Dire"},{"Key":"touchUM","enUS":"Touch"},
            {"Key":"spellUM","enUS":"Spell"},{"Key":"feast","enUS":"Feast"},{"Key":"wound","enUS":"Wound"},{"Key":"the Hammer","enUS":"the Hammer"},
            {"Key":"the Axe","enUS":"the Axe"},{"Key":"the Sharp","enUS":"the Sharp"},{"id":3220,"Key":"Champion","enUS":"Champion"}]"#;
        let keybinds = br#"[{"id":3995,"Key":"space","enUS":" "}]"#;
        let npcs = br#"[{"Key":"DeckardCain","enUS":"Deckard Cain"}]"#;
        let hd = br#"{"skeleton1":"skeleton1","cain1":"cain1","fallen5":"fallen1"}"#;
        let superuniques = "Superunique\tName\tClass\thcIdx\n\
            Bonebreak\tBonebreak\tskeleton1\t0\n\
            Expansion\t\t\t\n\
            Ghost Boss\tNo Such Key\tskeleton1\t1\n";
        // skeleton1 widths: HDv 3 choices -> 2 bits, TRv 5 -> 3 bits, every other component 1 bit (0, 1 or 2
        // choices); fallen5 has no MonStatsEx, so its widths are unknown.
        let monstats2 = "Id\tHDv\tTRv\tLGv\tRav\tLav\tRHv\tLHv\tSHv\tS1v\tS2v\tS3v\tS4v\tS5v\tS6v\tS7v\tS8v\n\
            skeleton1\t\"cap,skp,hlm\"\t\"lit,med,hvy,lit,med\"\t\t\t\taxe\t\t\t\"lit,nil,\"\t\t\t\t\t\t\t\n\
            fallen5\tlit\t\t\t\t\t\t\t\t\t\t\t\t\t\t\t\n";
        // Data lines are the stat ids: strength, energy (not sent), state (8-bit param, 1-bit value), alignment.
        let stats = "Stat\t*ID\tSend Other\tSend Bits\tSend Param Bits\n\
            strength\t0\t1\t11\t\n\
            energy\t1\t\t\t\n\
            state\t2\t1\t1\t8\n\
            alignment\t3\t1\t2\t\n";
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, monstats.as_bytes().to_vec());
        files.insert(cat::MONSTATS2, monstats2.as_bytes().to_vec());
        files.insert(cat::ITEM_STAT_COST, stats.as_bytes().to_vec());
        files.insert(cat::SUPERUNIQUES, superuniques.as_bytes().to_vec());
        files.insert(cat::HD_MONSTERS, hd.to_vec());
        files.insert(cat::STRING_FILES[0], strings.to_vec());
        files.insert(cat::STRING_FILES[1], npcs.to_vec());
        files.insert(cat::STRING_FILES[4], ui.to_vec());
        files.insert(cat::titles::TITLE_STRING_FILES[0], affixes.to_vec());
        files.insert(cat::titles::TITLE_STRING_FILES[1], keybinds.to_vec());
        files.insert(cat::titles::UNIQUE_PREFIX, b"Name\nGloomUM\nGray\nDireUM\n".to_vec());
        files.insert(cat::titles::UNIQUE_SUFFIX, b"Name\ntouchUM\nspellUM\nfeast\nwound\n".to_vec());
        files.insert(cat::titles::UNIQUE_APPELLATION, b"Name\nthe Hammer\nthe Axe\nthe Sharp\n".to_vec());
        let exists = [
            cat::entity_path(EntityFolder::Enemy, "skeleton1"),
            cat::entity_path(EntityFolder::Npc, "cain1"),
            cat::entity_path(EntityFolder::Enemy, "fallen1"),
        ]
        .into_iter()
        .collect();
        Arc::new(MonsterCatalog::load(&Fake(files, exists), cat::DEFAULT_LANGUAGE))
    }

    fn assign(id: u32, class: u16, x: u16, mode_bits: u8) -> MonsterPacket {
        MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(id),
            class: MonsterClassId(class),
            position: Position { x, y: 100 },
            life: Life128(128),
            bits: vec![mode_bits],
        })
    }

    /// Write the `0xAC` bitstream from (value, bits) fields, low bit first.
    fn assign_bits(id: u32, class: u16, fields: &[(u32, u32)]) -> MonsterPacket {
        let mut bytes = Vec::new();
        let mut pos = 0usize;
        for &(value, bits) in fields {
            for k in 0..bits as usize {
                if pos / 8 == bytes.len() {
                    bytes.push(0u8);
                }
                if value >> k & 1 != 0 {
                    bytes[pos / 8] |= 1 << (pos % 8);
                }
                pos += 1;
            }
        }
        MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(id),
            class: MonsterClassId(class),
            position: Position { x: 0, y: 100 },
            life: Life128(128),
            bits: bytes,
        })
    }

    /// Mode NEUTRAL, no components, the unique section with (champion, unique, superunique, minion), the
    /// superunique id, umods, name seed, no owner, no stats.
    fn special(id: u32, class: u16, flags: [u32; 4], superunique: Option<u32>, umods: &[u32], seed: u32) -> MonsterPacket {
        let mut f = vec![(u32::from(mode::NEUTRAL), 4), (0, 1), (1, 1), (flags[0], 1), (flags[1], 1), (flags[2], 1), (flags[3], 1), (0, 1)];
        if let Some(su) = superunique {
            f.push((su, 16));
        }
        f.extend(umods.iter().map(|&m| (m, 8)));
        f.extend([(0, 8), (seed, 16), (0, 1), (0, 1), (0, 1)]);
        assign_bits(id, class, &f)
    }

    fn removed(unit_type: u8, id: u32) -> MonsterPacket {
        MonsterPacket::Removed { unit: UnitRef { unit_type, id: ServerUnitId(id) } }
    }

    #[test]
    fn spawn_resolves_name_and_entity_once_per_class() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        assert!(r.take_notes().iter().any(|n| n.contains("skills.json")), "missing optional string files are noted");
        assert_eq!(r.apply(&assign(7, 0, 10, mode::NEUTRAL)), MonsterChange::Spawned { id: ServerUnitId(7), reused: false });
        assert_eq!(r.apply(&assign(8, 0, 11, mode::WALK)), MonsterChange::Spawned { id: ServerUnitId(8), reused: false });
        let (a, b) = (r.get(ServerUnitId(7)).unwrap(), r.get(ServerUnitId(8)).unwrap());
        assert!(Arc::ptr_eq(&a.class, &b.class), "one resolution per class");
        assert_eq!(a.label(), "Skeleton");
        assert_eq!(a.entity_path(), Some("data/hd/character/enemy/skeleton1.json"));
        assert_eq!(b.mode, mode::WALK);

        r.apply(&assign(9, 1, 12, mode::NEUTRAL));
        let cain = r.get(ServerUnitId(9)).unwrap();
        assert_eq!((cain.label(), cain.class.entity_folder), ("Deckard Cain", Some(EntityFolder::Npc)));
        r.apply(&assign(10, 3, 13, mode::NEUTRAL));
        let fallen = r.get(ServerUnitId(10)).unwrap();
        assert_eq!((fallen.label(), fallen.class.hd_token.as_deref()), ("Warped One", Some("fallen1")));
        assert_eq!(fallen.entity_path(), Some("data/hd/character/enemy/fallen1.json"), "shared token");
        assert!(r.take_notes().is_empty());
    }

    #[test]
    fn unresolved_classes_note_once_and_keep_a_label() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.take_notes();
        r.apply(&assign(1, 2, 0, mode::NEUTRAL));
        r.apply(&assign(2, 2, 0, mode::NEUTRAL));
        r.apply(&assign(3, 999, 0, mode::NEUTRAL));
        let trap = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((trap.label(), trap.class.name.as_deref(), trap.entity_path()), ("a trap", None, None));
        assert_eq!(r.get(ServerUnitId(3)).unwrap().label(), "monster #999");
        let notes = r.take_notes();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("a trap") && notes[0].contains("no data/hd/character/monsters.json key"), "{notes:?}");
        assert!(notes[1].contains("999"));

        let mut none = MonsterRegistry::new(None);
        assert_eq!(none.take_notes().len(), 1);
        none.apply(&assign(5, 0, 0, mode::NEUTRAL));
        assert_eq!(none.get(ServerUnitId(5)).unwrap().label(), "monster #0");
        assert!(none.take_notes().is_empty(), "no per-class spam without a catalog");
    }

    #[test]
    fn removal_reuse_and_unit_type_filter() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&assign(4, 0, 10, mode::NEUTRAL));
        assert_eq!(r.apply(&removed(0, 4)), MonsterChange::NotMonster, "a player with the same id");
        assert_eq!(r.len(), 1);
        assert_eq!(r.apply(&removed(UNIT_MONSTER, 4)), MonsterChange::Removed(ServerUnitId(4)));
        assert!(r.is_empty());
        assert_eq!(r.apply(&removed(UNIT_MONSTER, 4)), MonsterChange::UnknownUnit(ServerUnitId(4)));
        r.apply(&assign(4, 1, 20, mode::NEUTRAL));
        let again = r.get(ServerUnitId(4)).unwrap();
        assert_eq!((again.spawn, again.label()), (2, "Deckard Cain"));
        assert_eq!(r.apply(&assign(4, 0, 30, mode::NEUTRAL)), MonsterChange::Spawned { id: ServerUnitId(4), reused: true });
        assert_eq!(r.get(ServerUnitId(4)).unwrap().spawn, 3);
        assert_eq!(r.ignored(), 1);
    }

    fn apply_npc_frame(registry: &mut MonsterRegistry, bytes: &[u8]) -> MonsterChange {
        use d2_gs::d2gs::{WorldEvent, decode_world_typed};
        let (WorldEvent::Monster(packet), width) = decode_world_typed(bytes).unwrap().unwrap() else {
            panic!("expected a typed monster frame")
        };
        assert_eq!(width, bytes.len());
        registry.apply(&packet)
    }

    #[test]
    fn retained_block_keeps_the_confirmed_origin_and_stops() {
        let mut r = MonsterRegistry::new(None);
        let id = ServerUnitId(0x26);
        // Assignment and stop establish the position that an untargeted Block must preserve.
        let assign = [0xac, 0x26, 0, 0, 0, 0x14, 0, 0x04, 0x3d, 0xee, 0x16, 0x80, 0x11, 0x11, 0x40, 0, 0];
        let stop = [0x6d, 0x26, 0, 0, 0, 0xfb, 0x3c, 0xeb, 0x16, 0x10];
        let block = [0x69, 0x26, 0, 0, 0, 0x12, 0, 0, 0xff, 0xff, 0, 0];
        assert_eq!(apply_npc_frame(&mut r, &block), MonsterChange::UnknownUnit(id));
        apply_npc_frame(&mut r, &assign);
        apply_npc_frame(&mut r, &stop);
        let origin = Position { x: 0x3cfb, y: 0x16eb };
        // Authored in-progress 0x67 exposes a path that the Block receipt must end.
        let walk = [0x67, 0x26, 0, 0, 0, 1, 0x05, 0x3d, 0xf0, 0x16, 1, 0, 7, 75, 0, 5];
        apply_npc_frame(&mut r, &walk);
        assert!(r.get(id).unwrap().destination.is_some());
        apply_npc_frame(&mut r, &block);
        let unit = r.get(id).unwrap();
        assert_eq!((unit.spawn, unit.mode, unit.action, unit.position), (1, mode::BLOCK, Some(0x12), origin));
        assert_eq!((unit.aim, unit.destination, unit.direction, unit.life), (None, None, None, Life128(16)));
        apply_npc_frame(&mut r, &stop);
        assert_eq!(r.get(id).unwrap().mode, mode::NEUTRAL);

        let remove = [0x0a, UNIT_MONSTER, 0x26, 0, 0, 0];
        apply_npc_frame(&mut r, &remove);
        apply_npc_frame(&mut r, &assign);
        apply_npc_frame(&mut r, &block);
        let unit = r.get(id).unwrap();
        assert_eq!((unit.spawn, unit.position, unit.aim, unit.direction),
            (2, Position { x: 0x3d04, y: 0x16ee }, None, None));
    }

    #[test]
    fn npc_actions_keep_distinct_point_and_unit_targets() {
        let mut r = MonsterRegistry::new(None);
        let id = ServerUnitId(0x13);
        r.apply(&assign(id.0, 20, 5000, mode::NEUTRAL));
        // The 0x6B aim differs from the confirmed origin.
        let point = [0x6b, 0x13, 0, 0, 0, 0x0c, 0x77, 0x14, 0x51, 0x16, 0, 0, 0x70, 0x14, 0x5e, 0x16];
        apply_npc_frame(&mut r, &point);
        let origin = Position { x: 0x1470, y: 0x165e };
        assert_eq!(r.get(id).unwrap().position, origin);
        assert_eq!(r.get(id).unwrap().aim, Some(Aim::Point(Position { x: 0x1477, y: 0x1651 })));

        // Targeted Block (0x6A) keeps the confirmed placement and aims at player 1.
        let targeted_block = [0x6a, 0x13, 0, 0, 0, 0x12, 0, 1, 0, 0, 0, 0];
        apply_npc_frame(&mut r, &targeted_block);
        assert_eq!(r.get(id).unwrap().position, origin);
        assert_eq!(r.get(id).unwrap().aim, Some(Aim::Unit(UnitRef { unit_type: 0, id: ServerUnitId(1) })));

        // Assign the actor before applying its 0x6C unit target.
        let unit = [0x6c, 1, 0, 0, 0, 0x0a, UNIT_MONSTER, 0x11, 0, 0, 0, 0, 0x70, 0x14, 0x5c, 0x16];
        r.apply(&assign(1, 20, 4999, mode::NEUTRAL));
        apply_npc_frame(&mut r, &unit);
        let actor = r.get(ServerUnitId(1)).unwrap();
        assert_eq!(actor.position, Position { x: 0x1470, y: 0x165c });
        assert_eq!(actor.aim, Some(Aim::Unit(UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(0x11) })));

        // An empty 0x6B target can still have a valid actor origin.
        let no_aim = [0x6b, 0x40, 0, 0, 0, 0x0e, 0, 0, 0, 0, 0, 0, 0x71, 0x14, 0x5b, 0x16];
        r.apply(&assign(0x40, 20, 5002, mode::NEUTRAL));
        apply_npc_frame(&mut r, &no_aim);
        let actor = r.get(ServerUnitId(0x40)).unwrap();
        assert_eq!((actor.position, actor.aim, actor.direction), (Position { x: 0x1471, y: 0x165b }, None, None));
    }

    #[test]
    fn retained_get_hit_decodes_life_and_preserves_death_direction() {
        let mut r = MonsterRegistry::new(None);
        let id = ServerUnitId(0x26);
        r.apply(&assign(id.0, 20, 5000, mode::NEUTRAL));
        let origin = r.get(id).unwrap().position;
        // A packed GET_HIT value of 15 corresponds to a subsequent 0x6D life of 16.
        let mut hit = [0x69, 0x26, 0, 0, 0, 6, 0xfb, 0x3c, 0xeb, 0x16, 15, 3];
        apply_npc_frame(&mut r, &hit);
        let actor = r.get(id).unwrap();
        assert_eq!((actor.position, actor.life, actor.hit_class), (origin, Life128(16), Some(3)));
        for (packed, life) in [(0x80, 16), (0x81, 1), (0xff, 128), (0, 128)] {
            hit[10] = packed;
            apply_npc_frame(&mut r, &hit);
            assert_eq!(r.get(id).unwrap().life, Life128(life));
        }

        // In DEAD, byte 10 of 0x69 holds the direction.
        r.apply(&assign(0x13, 20, 5000, mode::NEUTRAL));
        let dead = [0x69, 0x13, 0, 0, 0, 9, 0x70, 0x14, 0x5e, 0x16, 40, 0];
        apply_npc_frame(&mut r, &dead);
        let actor = r.get(ServerUnitId(0x13)).unwrap();
        assert_eq!((actor.mode, actor.direction, actor.aim, actor.destination), (mode::DEAD, Some(40), None, None));
    }


    /// A GET_HIT mode packet stores its hit class; a `0x0C` refresh stores the life (0x80 bit split off)
    /// and the hit class and keeps the mode; a walk keeps the last hit class; an unknown id is ignored.
    #[test]
    fn hit_classes_from_get_hit_modes_and_0x0c_refreshes() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&assign(1, 0, 10, mode::NEUTRAL));
        assert_eq!(r.get(ServerUnitId(1)).unwrap().hit_class, None);
        let get_hit = MonsterPacket::Action { id: ServerUnitId(1), action: 6, position: Position { x: 11, y: 12 }, mode_data: 0, hit_class: 0x23 };
        r.apply(&get_hit);
        let u = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((u.mode, u.hit_class), (mode::GET_HIT, Some(0x23)));
        let walk = MonsterPacket::Move {
            id: ServerUnitId(1), action: 1, position: Position { x: 50, y: 60 }, steps_or_distance: 3, hit_class: 0x41,
            path_type: 0, velocity_percent: 0, max_distance_or_life: 9,
        };
        r.apply(&walk);
        assert_eq!(r.get(ServerUnitId(1)).unwrap().hit_class, Some(0x23), "a walk keeps the last hit class");
        let rev = r.revision();
        assert_eq!(r.apply_unit_hit(ServerUnitId(1), 0x80 | 63, 0x2d), MonsterChange::Updated(ServerUnitId(1)));
        let u = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((u.mode, u.life, u.hit_class), (mode::WALK, Life128(63), Some(0x2d)));
        assert!(r.revision() > rev && u.changed_at == r.revision());
        assert_eq!(u.hit_refresh, Some(r.revision()));
        assert_eq!(r.apply_unit_hit(ServerUnitId(9), 10, 0x23), MonsterChange::UnknownUnit(ServerUnitId(9)));
    }

    /// A monster `0x4C` / `0x4D` cast records its skill with a cast revision, enters the skill's mode and
    /// every other mode message clears it (the classic current skill).
    #[test]
    fn sq_casts_carry_the_skill_until_the_next_mode_message() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&assign(1, 0, 10, mode::NEUTRAL));
        let target = Aim::Point(Position { x: 12, y: 100 });
        assert_eq!(r.apply_cast(ServerUnitId(1), target, 181), MonsterChange::Updated(ServerUnitId(1)));
        let u = r.get(ServerUnitId(1)).unwrap().clone();
        let class = u.class.id.clone();
        assert_eq!(u.mode, crate::monster_skill_modes::cast_mode(class.as_deref(), 181));
        let (skill, first) = u.cast.unwrap();
        assert_eq!((skill, first), (181, r.revision()));
        assert_eq!(u.aim, Some(target));
        // The same skill again: a new cast revision (the draw restarts).
        r.apply_cast(ServerUnitId(1), target, 181);
        let (_, second) = r.get(ServerUnitId(1)).unwrap().cast.unwrap();
        assert!(second > first);
        // A plain mode message clears the skill.
        let walk = MonsterPacket::Move {
            id: ServerUnitId(1),
            action: 1,
            position: Position { x: 50, y: 60 },
            steps_or_distance: 3,
            hit_class: 0,
            path_type: 0,
            velocity_percent: 0,
            max_distance_or_life: 9,
        };
        r.apply(&walk);
        assert_eq!(r.get(ServerUnitId(1)).unwrap().cast, None);
        // A dead unit ignores a cast.
        r.apply(&MonsterPacket::Action { id: ServerUnitId(1), action: 8, position: Position { x: 51, y: 61 }, mode_data: 2, hit_class: 0 });
        r.apply_cast(ServerUnitId(1), target, 181);
        assert_eq!(r.get(ServerUnitId(1)).unwrap().cast, None);
    }

    #[test]
    fn mode_packets_update_known_units_only() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&assign(1, 0, 10, mode::NEUTRAL));
        let rev = r.revision();
        let walk = MonsterPacket::Move {
            id: ServerUnitId(1),
            action: 1,
            position: Position { x: 50, y: 60 },
            steps_or_distance: 3,
            hit_class: 0,
            path_type: 0,
            velocity_percent: 0,
            max_distance_or_life: 9,
        };
        assert_eq!(r.apply(&walk), MonsterChange::Updated(ServerUnitId(1)));
        let u = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((u.mode, u.action, u.destination, u.position.x, u.life), (mode::WALK, Some(1), Some(Position { x: 50, y: 60 }), 10, Life128(128)));
        assert!(r.revision() > rev && u.changed_at == r.revision());

        let knock = MonsterPacket::Move {
            id: ServerUnitId(1),
            action: 20,
            position: Position { x: 50, y: 60 },
            steps_or_distance: 2,
            hit_class: 0,
            path_type: 0,
            velocity_percent: 0,
            max_distance_or_life: 64,
        };
        r.apply(&knock);
        let u = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((u.mode, u.life), (mode::KNOCKBACK, Life128(64)));

        let die = MonsterPacket::Action { id: ServerUnitId(1), action: 8, position: Position { x: 51, y: 61 }, mode_data: 2, hit_class: 0 };
        r.apply(&die);
        let u = r.get(ServerUnitId(1)).unwrap();
        assert!(!u.alive());
        assert_eq!((u.position, u.destination), (Position { x: 51, y: 61 }, None));
        // A mode action at (0, 0) keeps the position.
        r.apply(&MonsterPacket::Action { id: ServerUnitId(1), action: 8, position: Position { x: 0, y: 0 }, mode_data: 2, hit_class: 0x23 });
        assert_eq!(r.get(ServerUnitId(1)).unwrap().position, Position { x: 51, y: 61 }, "no jump to the act origin 1300");

        r.apply(&MonsterPacket::Stop { id: ServerUnitId(1), position: Position { x: 52, y: 62 }, life: Life128(100) });
        let u = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((u.mode, u.life, u.alive()), (mode::NEUTRAL, Life128(100), true));

        r.apply(&MonsterPacket::UnitLife { unit: UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(1) }, life: 77 });
        let u = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((u.life_message, u.life), (Some(77), Life128(100)), "0xAB scale is unresolved: kept raw");

        let rev = r.revision();
        assert_eq!(r.apply(&MonsterPacket::Stop { id: ServerUnitId(2), position: Position { x: 0, y: 0 }, life: Life128(1) }), MonsterChange::UnknownUnit(ServerUnitId(2)));
        assert_eq!((r.revision(), r.len()), (rev, 1), "no unit is created without 0xAC");
    }

    #[test]
    fn unique_section_sets_rank_and_title() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.take_notes();
        r.apply(&assign(1, 0, 0, mode::NEUTRAL));
        let plain = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((plain.rank(), plain.title(), plain.unique_info(), plain.descriptor()), (Some(MonsterRank::Normal), MonsterTitle::Class("Skeleton"), None, None));

        // Superunique (+ unique, + minion as in the protocol fixture) with modifiers: the exact row's Name, and the
        // type word plus the modifier words.
        r.apply(&special(2, 0, [0, 1, 1, 1], Some(0), &[5, 17], 0x1234));
        r.apply(&special(3, 0, [0, 1, 1, 0], Some(0), &[5], 0));
        let bone = r.get(ServerUnitId(2)).unwrap();
        assert_eq!((bone.rank(), bone.title(), bone.title().known()), (Some(MonsterRank::SuperUnique), MonsterTitle::SuperUnique("Bonebreaker"), Some("Bonebreaker")));
        assert_eq!(bone.descriptor(), Some("Undead Minion"), "the minion bit takes the minion line");
        assert_eq!(r.get(ServerUnitId(3)).unwrap().descriptor(), Some("Undead Extra Strong"));
        let info = bone.unique_info().unwrap();
        assert_eq!((info.superunique_id, info.umods.as_slice(), info.name_seed), (Some(SuperUniqueId(0)), &[5u8, 17][..], 0x1234));
        let (MonsterInstance::Special { superunique: Some(a), .. }, MonsterInstance::Special { superunique: Some(b), .. }) =
            (&bone.instance, &r.get(ServerUnitId(3)).unwrap().instance)
        else {
            panic!("superunique views")
        };
        assert!(Arc::ptr_eq(a, b), "one resolution per superunique id");

        // Random unique: the name generated from the seed (fixture rows; d2r-assets titles tests hold the reference).
        r.apply(&special(4, 3, [0, 1, 0, 0], None, &[1, 8], 0xBEEF));
        let unique = r.get(ServerUnitId(4)).unwrap();
        assert_eq!((unique.rank(), unique.title(), unique.descriptor()), (Some(MonsterRank::Unique), MonsterTitle::Unique("Gloom Touch the Sharp"), Some("Demon Magic Resistant")));
        assert_eq!(unique.label(), "Warped One", "the debug label is unchanged");

        // A champion carries the unique bit too: rank Champion, "<title> <class>". Without the unique bit or
        // without modifiers the name builder does not run.
        r.apply(&special(10, 0, [1, 1, 0, 0], None, &[16, 6], 0));
        let champ = r.get(ServerUnitId(10)).unwrap();
        assert_eq!((champ.rank(), champ.title(), champ.descriptor()), (Some(MonsterRank::Champion), MonsterTitle::Champion("Champion Skeleton"), Some("Undead Extra Fast")));
        r.apply(&special(5, 0, [1, 0, 0, 0], None, &[16], 0));
        r.apply(&special(6, 3, [0, 0, 0, 1], None, &[], 0));
        let (five, six) = (r.get(ServerUnitId(5)).unwrap(), r.get(ServerUnitId(6)).unwrap());
        assert_eq!((five.rank(), five.title(), five.descriptor()), (Some(MonsterRank::Champion), MonsterTitle::Class("Skeleton"), None));
        assert_eq!((six.rank(), six.title(), six.descriptor()), (Some(MonsterRank::Minion), MonsterTitle::Class("Warped One"), Some("Demon Minion")));
        assert!(r.take_notes().is_empty());

        // Unnamed and unknown superunique rows: unresolved, noted once per id.
        r.apply(&special(7, 0, [0, 1, 1, 0], Some(1), &[5], 0));
        r.apply(&special(8, 0, [0, 1, 1, 0], Some(9), &[5], 0));
        r.apply(&special(9, 0, [0, 1, 1, 0], Some(9), &[5], 0));
        assert_eq!(r.get(ServerUnitId(7)).unwrap().title(), MonsterTitle::Unresolved { class: Some("Skeleton") });
        assert_eq!(r.get(ServerUnitId(8)).unwrap().title(), MonsterTitle::Unresolved { class: Some("Skeleton") });
        let notes = r.take_notes();
        assert_eq!(notes.len(), 2, "{notes:?}");
        assert!(notes[0].contains("No Such Key") && notes[1].contains("superunique id 9"), "{notes:?}");
    }

    #[test]
    fn reused_ids_never_keep_the_old_text() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&special(4, 3, [0, 1, 0, 0], None, &[1, 8], 0xBEEF));
        let first = r.get(ServerUnitId(4)).unwrap();
        assert_eq!((first.spawn, first.title().known(), first.descriptor()), (1, Some("Gloom Touch the Sharp"), Some("Demon Magic Resistant")));
        // A second 0xAC for the live id (missed 0x0A): a new spawn with its own seed and modifiers.
        r.apply(&special(4, 3, [0, 1, 0, 0], None, &[1, 5], 0xFFFF));
        let second = r.get(ServerUnitId(4)).unwrap();
        assert_eq!((second.spawn, second.title().known(), second.descriptor()), (2, Some("Dire Spell"), Some("Demon Extra Strong")));
        // Removed, then reassigned as a plain unit: no unique text at all.
        r.apply(&removed(UNIT_MONSTER, 4));
        r.apply(&assign(4, 3, 0, mode::NEUTRAL));
        let third = r.get(ServerUnitId(4)).unwrap();
        assert_eq!((third.spawn, third.title(), third.descriptor()), (3, MonsterTitle::Class("Warped One"), None));
        // Without a catalog the builder's branch is known, its text is not.
        let mut none = MonsterRegistry::new(None);
        none.apply(&special(1, 3, [0, 1, 0, 0], None, &[1], 1));
        none.apply(&special(2, 3, [0, 0, 0, 1], None, &[], 1));
        assert_eq!(none.get(ServerUnitId(1)).unwrap().title(), MonsterTitle::Unresolved { class: None });
        assert_eq!((none.get(ServerUnitId(2)).unwrap().title(), none.get(ServerUnitId(2)).unwrap().descriptor()), (MonsterTitle::Unresolved { class: None }, None));
    }

    /// On a live unit, 0x57 replaces the seed and first three modifiers, sets the unique flag
    /// and adds the champion flag when present.
    #[test]
    fn monster_kind_0x57_rewrites_the_unique_section() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&assign(4, 3, 0, mode::NEUTRAL));
        r.apply(&assign(10, 0, 0, mode::NEUTRAL));
        let rev = r.revision();
        assert_eq!(r.apply_kind(ServerUnitId(4), 0xBEEF, [1, 8, 0], false), MonsterChange::Updated(ServerUnitId(4)));
        let unique = r.get(ServerUnitId(4)).unwrap();
        assert_eq!((unique.rank(), unique.title(), unique.descriptor()), (Some(MonsterRank::Unique), MonsterTitle::Unique("Gloom Touch the Sharp"), Some("Demon Magic Resistant")));
        assert_eq!(unique.unique_info().map(|i| (i.umods.clone(), i.name_seed)), Some((vec![1, 8], 0xBEEF)));
        assert!(r.revision() > rev && unique.changed_at == r.revision());
        r.apply_kind(ServerUnitId(10), 0, [16, 6, 0], true);
        let champ = r.get(ServerUnitId(10)).unwrap();
        assert_eq!((champ.rank(), champ.title(), champ.descriptor()), (Some(MonsterRank::Champion), MonsterTitle::Champion("Champion Skeleton"), Some("Undead Extra Fast")));
        // A special unit keeps its superunique row and its later modifiers past the three written ones.
        r.apply(&special(2, 0, [0, 1, 1, 0], Some(0), &[5, 17, 6, 8], 0x1234));
        r.apply_kind(ServerUnitId(2), 0x1234, [5, 16, 6], false);
        let bone = r.get(ServerUnitId(2)).unwrap();
        assert_eq!((bone.rank(), bone.title()), (Some(MonsterRank::SuperUnique), MonsterTitle::SuperUnique("Bonebreaker")));
        assert_eq!(bone.unique_info().unwrap().umods, vec![5, 16, 6, 8]);
        // An unknown id is ignored.
        let ignored = r.ignored();
        assert_eq!(r.apply_kind(ServerUnitId(99), 1, [1, 0, 0], false), MonsterChange::UnknownUnit(ServerUnitId(99)));
        assert_eq!(r.ignored(), ignored + 1);
    }

    /// skeleton1 component widths of the fixture catalog.
    const SKELETON_WIDTHS: [u32; 16] = [2, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1];

    /// Mode NEUTRAL and the component section with skeleton1 widths.
    fn with_components(choices: [u32; 16]) -> Vec<(u32, u32)> {
        let mut f = vec![(u32::from(mode::NEUTRAL), 4), (1, 1)];
        f.extend(choices.into_iter().zip(SKELETON_WIDTHS));
        f
    }

    #[test]
    fn installed_widths_decode_ordinary_and_superunique_models() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.take_notes();
        // Ordinary skeleton: components, no unique section, no owner, stats state (param 0x5A, value 1) and
        // alignment 2, then the 511 terminator.
        let choices = [2, 4, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
        let mut f = with_components(choices);
        f.extend([(0, 1), (0, 1), (1, 1), (2, 9), (0x5A, 8), (1, 1), (3, 9), (2, 2), (511, 9)]);
        r.apply(&assign_bits(1, 0, &f));
        let u = r.get(ServerUnitId(1)).unwrap();
        assert_eq!((u.assign_stop, &u.instance, u.components), (AssignStop::Complete, &MonsterInstance::Plain, Some(choices.map(|c| c as u8))));
        assert_eq!(u.sent_stats, [SentStat { stat: 2, param: 0x5A, value: 1 }, SentStat { stat: 3, param: 0, value: 2 }]);
        assert_eq!((u.rank(), u.title()), (Some(MonsterRank::Normal), MonsterTitle::Class("Skeleton")));

        // Bonebreak on the same model: components, then the unique section (unique + superunique, row 0,
        // umod 5, seed 0x1234), no owner, no stats.
        let choices = [1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let mut f = with_components(choices);
        f.extend([(1, 1), (0, 1), (1, 1), (1, 1), (0, 1), (0, 1), (0, 16), (5, 8), (0, 8), (0x1234, 16), (0, 1), (0, 1), (0, 1)]);
        r.apply(&assign_bits(2, 0, &f));
        let bone = r.get(ServerUnitId(2)).unwrap();
        assert_eq!((bone.assign_stop, bone.components), (AssignStop::Complete, Some(choices.map(|c| c as u8))));
        assert_eq!((bone.rank(), bone.title()), (Some(MonsterRank::SuperUnique), MonsterTitle::SuperUnique("Bonebreaker")));
        let info = bone.unique_info().unwrap();
        assert_eq!((info.umods.as_slice(), info.name_seed, bone.sent_stats.len()), (&[5u8][..], 0x1234, 0));
        assert!(r.take_notes().is_empty());
    }

    #[test]
    fn installed_send_other_stats_follow_the_monster_spawn_only() {
        use crate::{wire::Wire, world::ClientWorld};
        use d2_gs::d2gs::decode_world_typed;
        use d2_gs::d2gs_messages::{ServerMessage as M, s2c};

        fn step(world: &mut ClientWorld, wire: &mut Wire, message: M) {
            let frame = message.encode();
            let (event, used) = decode_world_typed(&frame).unwrap().unwrap();
            assert_eq!(used, frame.len());
            world.apply(&event);
            assert_eq!(wire.session_step(world, &event, &frame, 1), None);
        }

        d2r_assets::gamefiles::require();
        let mut world = ClientWorld::new("Local");
        let mut wire = Wire::default();
        let id = ServerUnitId(17);
        let catalog = world.monsters.catalog().expect("installed monster catalog");
        for stat in [93, 105] {
            assert_eq!(catalog.assign_stat_bits(stat), Some((0, 9)), "stat {stat}");
        }
        let reveal = |class, stats: &[(u32, u32)]| {
            // Neutral, no components, unique section or owner. Only the optional stat list varies.
            let mut fields = vec![(u32::from(mode::NEUTRAL), 4), (0, 1), (0, 1), (0, 1), (u32::from(!stats.is_empty()), 1)];
            fields.extend_from_slice(stats);
            let MonsterPacket::Assign(a) = assign_bits(id.0, class, &fields) else { unreachable!() };
            M::AssignNpc(s2c::AssignNpc { unit_id: id.0, class_id: class, life: 128, bits: a.bits, ..Default::default() })
        };
        let rates = || reveal(704, &[(93, 9), (30, 9), (105, 9), (30, 9), (511, 9)]);
        let check = |world: &ClientWorld, spawn, class, stats: &[SentStat]| {
            let unit = world.monsters.get(id).unwrap();
            assert_eq!((unit.spawn, unit.class.class, unit.assign_stop), (spawn, MonsterClassId(class), AssignStop::Complete));
            assert_eq!(unit.sent_stats.as_slice(), stats);
        };
        let expected = [SentStat { stat: 93, param: 0, value: 30 }, SentStat { stat: 105, param: 0, value: 30 }];
        step(&mut world, &mut wire, rates());
        check(&world, 1, 704, &expected);

        step(&mut world, &mut wire, M::CreatePlayer(s2c::CreatePlayer { unit_id: id.0, name: b"Peer".to_vec(), ..Default::default() }));
        step(&mut world, &mut wire, M::UnitStat(s2c::UnitStat { unit_id: id.0, stat: 68, value: 100 }));
        assert_eq!(wire.units.remote_players[&id.0].attack_rate, Some(100));
        check(&world, 1, 704, &expected);
        step(&mut world, &mut wire, reveal(338, &[]));
        check(&world, 2, 338, &[]);
        step(&mut world, &mut wire, M::UnitStat(s2c::UnitStat { unit_id: id.0, stat: 68, value: 120 }));
        check(&world, 2, 338, &[]);

        step(&mut world, &mut wire, rates());
        check(&world, 3, 704, &expected);
        step(&mut world, &mut wire, M::RemoveUnit(s2c::RemoveUnit { unit_type: UNIT_MONSTER, unit_id: id.0 }));
        assert!(world.monsters.get(id).is_none());
        assert_eq!(wire.units.remote_players[&id.0].attack_rate, Some(120));
        step(&mut world, &mut wire, reveal(338, &[]));
        check(&world, 4, 338, &[]);
        step(&mut world, &mut wire, M::RemoveUnit(s2c::RemoveUnit { unit_type: 0, unit_id: id.0 }));
        assert!(!wire.units.remote_players.contains_key(&id.0));
        check(&world, 4, 338, &[]);
    }

    /// A private or TCP/IP host spawns the Diablo Clone (monstats 333) after a Hell Stone of Jordan sale.
    /// The installed class resolves without a note and draws Diablo's (243) HD entity under the same name.
    #[test]
    fn installed_diablo_clone_draws_as_diablo() {
        let files = d2r_assets::gamefiles::require();
        let mut r = MonsterRegistry::new(Some(Arc::new(MonsterCatalog::load(files, cat::DEFAULT_LANGUAGE))));
        r.take_notes();
        let diablo = r.class(MonsterClassId(243));
        let clone = r.class(MonsterClassId(333));
        assert_eq!((diablo.id.as_deref(), clone.id.as_deref()), (Some("diablo"), Some("diabloclone")));
        assert!(clone.unresolved.is_none(), "{:?}", clone.unresolved);
        assert!(clone.entity_path.is_some() && !clone.npc);
        assert_eq!((&clone.hd_token, &clone.entity_path, &clone.name), (&diablo.hd_token, &diablo.entity_path, &diablo.name));
        assert!(r.take_notes().is_empty());
    }

    #[test]
    fn installed_send_other_preserves_signed_attack_rate_bits() {
        let files = d2r_assets::gamefiles::require();
        let table = files.read(cat::ITEM_STAT_COST).unwrap();
        let widths = crate::server_stats::parse_send_widths(&String::from_utf8_lossy(&table)).unwrap();
        assert!(widths[&68].signed);
        let catalog = MonsterCatalog::load(files, cat::DEFAULT_LANGUAGE);
        assert_eq!(catalog.assign_stat_bits(68), Some((0, 10)));
        let mut r = MonsterRegistry::new(Some(Arc::new(catalog)));
        // SentStat exposes the raw ten bits of -30, without sign extension.
        let fields = [(u32::from(mode::NEUTRAL), 4), (0, 1), (0, 1), (0, 1), (1, 1), (68, 9), ((-30i32) as u32, 10), (511, 9)];
        r.apply(&assign_bits(19, 704, &fields));
        let unit = r.get(ServerUnitId(19)).unwrap();
        assert_eq!(unit.assign_stop, AssignStop::Complete);
        assert_eq!(unit.sent_stats, [SentStat { stat: 68, param: 0, value: 1024 - 30 }]);
    }

    #[test]
    fn unknown_layouts_stay_undecoded() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        let components_sent = [(u32::from(mode::NEUTRAL), 4), (1, 1), (0, 4)];
        // fallen5: no MonStatsEx, so no component widths; class 999: not in the catalog.
        for (id, class) in [(1, 3), (2, 999)] {
            r.apply(&assign_bits(id, class, &components_sent));
            let u = r.get(ServerUnitId(id)).unwrap();
            assert_eq!(u.instance, MonsterInstance::Undecoded(AssignStop::NeedCompInfo { component: 0 }));
            assert_eq!((u.rank(), u.components, u.assign_stop), (None, None, AssignStop::NeedCompInfo { component: 0 }));
        }
        assert_eq!(r.get(ServerUnitId(1)).unwrap().title(), MonsterTitle::Unresolved { class: Some("Warped One") });
        // A stat the writer never sends (energy) stops after the unique flag: the unit is plain, the earlier
        // stat is kept.
        r.apply(&assign_bits(3, 0, &[(u32::from(mode::NEUTRAL), 4), (0, 1), (0, 1), (0, 1), (1, 1), (0, 9), (100, 11), (1, 9)]));
        let u = r.get(ServerUnitId(3)).unwrap();
        assert_eq!((&u.instance, u.assign_stop), (&MonsterInstance::Plain, AssignStop::NeedStatBits { stat: 1 }));
        assert_eq!(u.sent_stats, [SentStat { stat: 0, param: 0, value: 100 }]);
        // Without a catalog nothing past the first flags is known.
        let mut none = MonsterRegistry::new(None);
        none.apply(&assign_bits(4, 0, &components_sent));
        assert_eq!(none.get(ServerUnitId(4)).unwrap().rank(), None);
    }

    #[test]
    fn sent_components_select_model_parts() {
        use d2r_assets::monster_catalog::parts::{ACT_II, PartChoice};
        let mut r = MonsterRegistry::new(Some(catalog()));
        // skeleton1 lists of the fixture: head cap/skp/hlm, torso lit/med/hvy/lit/med, rhand axe, special1 lit/nil.
        let choices = [2, 4, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0];
        let mut f = with_components(choices);
        f.extend([(0, 1), (0, 1), (0, 1)]);
        // No act yet: the skeleton1 base takes the Act II tables in Act II only, so those components wait.
        r.apply(&assign_bits(1, 0, &f));
        let s = r.get(ServerUnitId(1)).unwrap().parts.selection().unwrap().clone();
        assert_eq!((&s.parts[0], &s.parts[5], &s.parts[2]), (&PartChoice::ActUnknown { choice: 2 }, &PartChoice::ActUnknown { choice: 0 }, &PartChoice::Unlisted));
        r.reset_act(0);
        r.apply(&assign_bits(1, 0, &f));
        let s = r.get(ServerUnitId(1)).unwrap().parts.selection().unwrap().clone();
        assert_eq!((s.code("head"), s.code("torso"), s.code("rhand"), s.code("special1")), (Some("hlm"), Some("med"), Some("axe"), Some("nil")));
        let shared = r.get(ServerUnitId(1)).unwrap().parts.shared().unwrap();
        assert!(Arc::ptr_eq(&shared, &r.get(ServerUnitId(1)).unwrap().parts.shared().unwrap()), "one Arc per unit");
        assert_eq!(s.parts[2], PartChoice::Unlisted, "legs: no list");
        r.reset_act(ACT_II);
        r.apply(&assign_bits(1, 0, &f));
        let s = r.get(ServerUnitId(1)).unwrap().parts.selection().unwrap().clone();
        assert_eq!((s.code("head"), &s.parts[1]), (Some("des"), &PartChoice::OutOfRange { choice: 4, count: 3 }), "torso 4 is past the table");
        assert_eq!(s.parts[8], PartChoice::Blank, "special1 table entry 1 is no code");
        // rhand choice 1 of a one-code list: no code.
        let mut past = choices;
        past[5] = 1;
        let mut f = with_components(past);
        f.extend([(0, 1), (0, 1), (0, 1)]);
        r.apply(&assign_bits(2, 0, &f));
        assert_eq!(r.get(ServerUnitId(2)).unwrap().parts.selection().unwrap().parts[5], PartChoice::OutOfRange { choice: 1, count: 1 });
        // Component flag clear: nothing sent. Components without widths, or no catalog: unknown.
        r.apply(&assign(3, 0, 0, mode::NEUTRAL));
        assert_eq!(r.get(ServerUnitId(3)).unwrap().parts, ModelParts::NotSent);
        let components_sent = [(u32::from(mode::NEUTRAL), 4), (1, 1), (0, 4)];
        r.apply(&assign_bits(4, 3, &components_sent));
        assert_eq!(r.get(ServerUnitId(4)).unwrap().parts, ModelParts::Unknown);
        let mut none = MonsterRegistry::new(None);
        none.apply(&assign_bits(5, 0, &components_sent));
        assert_eq!(none.get(ServerUnitId(5)).unwrap().parts, ModelParts::Unknown);
        none.apply(&assign(6, 0, 0, mode::NEUTRAL));
        assert_eq!(none.get(ServerUnitId(6)).unwrap().parts, ModelParts::NotSent);
    }

    /// Two simultaneous skeletons with different received parts, then the first id removed and reassigned: each unit
    /// keeps its own shared selection (the renderer's per-`Arc` lookup key), and the reused id never shows the old
    /// unit's parts (authored fixture catalog only).
    #[test]
    fn simultaneous_units_and_a_reused_id_keep_their_own_parts() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.reset_act(0);
        let unit = |r: &mut MonsterRegistry, id: u32, choices: [u32; 16]| {
            let mut f = with_components(choices);
            f.extend([(0, 1), (0, 1), (0, 1)]);
            r.apply(&assign_bits(id, 0, &f));
        };
        let codes = |r: &MonsterRegistry, id: u32| {
            let s = r.get(ServerUnitId(id)).unwrap().parts.selection().unwrap().clone();
            [s.code("head"), s.code("torso"), s.code("rhand"), s.code("special1")].map(|c| c.map(str::to_owned))
        };
        let own = |c: [Option<&str>; 4]| c.map(|c| c.map(str::to_owned));
        // Unit 1: hlm head, med torso, axe, special1 lit. Unit 2: cap head, lit torso, axe, special1 nil.
        unit(&mut r, 1, [2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        unit(&mut r, 2, [0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(codes(&r, 1), own([Some("hlm"), Some("med"), Some("axe"), Some("lit")]));
        assert_eq!(codes(&r, 2), own([Some("cap"), Some("lit"), Some("axe"), Some("nil")]));
        let first = r.get(ServerUnitId(1)).unwrap().parts.shared().unwrap();
        let other = r.get(ServerUnitId(2)).unwrap().parts.shared().unwrap();
        assert!(!Arc::ptr_eq(&first, &other), "same class, own selection");
        // Unit 1 removed, its id reassigned with skp head and hvy torso: a new spawn with a new selection.
        r.apply(&removed(UNIT_MONSTER, 1));
        unit(&mut r, 1, [1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        let reused = r.get(ServerUnitId(1)).unwrap();
        assert_eq!(reused.spawn, 2);
        assert_eq!(codes(&r, 1), own([Some("skp"), Some("hvy"), Some("axe"), Some("lit")]));
        let renewed = r.get(ServerUnitId(1)).unwrap().parts.shared().unwrap();
        assert!(!Arc::ptr_eq(&renewed, &first), "no stale selection on the reused id");
        assert!(Arc::ptr_eq(&other, &r.get(ServerUnitId(2)).unwrap().parts.shared().unwrap()), "the other unit keeps its Arc");
        assert_eq!(codes(&r, 2), own([Some("cap"), Some("lit"), Some("axe"), Some("nil")]));
    }

    #[test]
    fn act_reset_drops_units_and_keeps_spawn_counters() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        r.reset_act(0);
        for id in [3, 1, 2] {
            r.apply(&assign(id, 0, 0, mode::NEUTRAL));
        }
        assert_eq!(r.rows().iter().map(|u| u.id.0).collect::<Vec<_>>(), vec![1, 2, 3]);
        r.reset_act(1);
        assert_eq!((r.len(), r.act()), (0, Some(1)));
        r.apply(&assign(1, 1, 0, mode::NEUTRAL));
        assert_eq!(r.get(ServerUnitId(1)).unwrap().spawn, 2);
        r.clear();
        assert_eq!((r.len(), r.act()), (0, None));
        r.apply(&assign(1, 0, 0, mode::NEUTRAL));
        assert_eq!(r.get(ServerUnitId(1)).unwrap().spawn, 1);
    }

    #[test]
    fn hidedead_summon_hides_corpse_on_dead_mode() {
        let monstats = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\n\
            skeleton1\t0\tskeleton1\tSkeleton\tskeleton1\tSK\t1\n\
            dopplezon\t356\tdopplezon\tDecoy\tdopplezon\tAM\t1\n";
        let monstats2 = "Id\tSpawnUniqueMod\n\
            skeleton1\t\n\
            dopplezon\thidedead\n";
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, monstats.as_bytes().to_vec());
        files.insert(cat::MONSTATS2, monstats2.as_bytes().to_vec());
        let cat = Arc::new(MonsterCatalog::load(&Fake(files, HashSet::new()), cat::DEFAULT_LANGUAGE));
        let mut r = MonsterRegistry::new(Some(cat));

        r.apply(&assign(1, 356, 10, mode::NEUTRAL));
        r.apply(&assign(2, 0, 12, mode::NEUTRAL));
        assert!(r.get(ServerUnitId(1)).unwrap().class.hidedead);
        assert!(!r.get(ServerUnitId(2)).unwrap().class.hidedead);
        assert_eq!(r.get(ServerUnitId(1)).unwrap().corpse_presentation, CorpsePresentation::default());

        // Death animation (mode::DEATH = 0, 0x69 action 8) stays visible so death visuals play.
        r.apply(&MonsterPacket::Action {
            id: ServerUnitId(1),
            action: 8,
            position: Position { x: 10, y: 100 },
            mode_data: 0,
            hit_class: 0,
        });
        assert_eq!(r.get(ServerUnitId(1)).unwrap().mode, mode::DEATH);
        assert_eq!(r.get(ServerUnitId(1)).unwrap().corpse_presentation, CorpsePresentation::default());

        // Settled corpse (mode::DEAD = 12, 0x69 action 9) hides the hidedead summon, while a normal monster stays visible.
        for id in [1u32, 2u32] {
            r.apply(&MonsterPacket::Action {
                id: ServerUnitId(id),
                action: 9,
                position: Position { x: 10, y: 100 },
                mode_data: 0,
                hit_class: 0,
            });
            assert_eq!(r.get(ServerUnitId(id)).unwrap().mode, mode::DEAD);
        }
        assert_eq!(
            r.get(ServerUnitId(1)).unwrap().corpse_presentation,
            CorpsePresentation { hidden: true, no_select: true }
        );
        assert_eq!(r.get(ServerUnitId(2)).unwrap().corpse_presentation, CorpsePresentation::default());

        // Spawning directly into mode::DEAD also hides a hidedead summon.
        r.apply(&assign(3, 356, 14, mode::DEAD));
        assert_eq!(
            r.get(ServerUnitId(3)).unwrap().corpse_presentation,
            CorpsePresentation { hidden: true, no_select: true }
        );
    }

    #[test]
    fn corpse_assign_preserves_elite_special_rank_and_title() {
        let mut r = MonsterRegistry::new(Some(catalog()));
        // Spawn SuperUnique Bonebreaker (unit 2, class 0, unique + superunique row 0, umod 5, seed 0x1234).
        let choices = [1, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1];
        let mut f = with_components(choices);
        f.extend([(1, 1), (0, 1), (1, 1), (1, 1), (0, 1), (0, 1), (0, 16), (5, 8), (0, 8), (0x1234, 16), (0, 1), (0, 1), (0, 1)]);
        r.apply(&assign_bits(2, 0, &f));
        assert_eq!(
            (r.get(ServerUnitId(2)).unwrap().rank(), r.get(ServerUnitId(2)).unwrap().title()),
            (Some(MonsterRank::SuperUnique), MonsterTitle::SuperUnique("Bonebreaker"))
        );
        // Simulate server removing and re-assigning the dead corpse (0xAC mode::DEAD) without the unique bit.
        r.apply(&MonsterPacket::Removed {
            unit: d2_gs::monsters::UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(2) },
        });
        r.apply(&assign(2, 0, 10, mode::DEAD));
        let corpse = r.get(ServerUnitId(2)).unwrap();
        assert_eq!(corpse.mode, mode::DEAD);
        assert_eq!(corpse.rank(), Some(MonsterRank::SuperUnique));
        assert_eq!(corpse.title(), MonsterTitle::SuperUnique("Bonebreaker"));
    }

    /// Imp Teleport stores the owner on both units: the imp (state 143 `attached`) and the Siege Beast each carry
    /// state 98 with stats 353 / 354 naming the other. Only the attached unit rides; clearing 143 drops the seat.
    #[test]
    fn mutual_owner_states_mount_only_the_attached_unit() {
        use d2_gs::unit_states::{StateMessage as M, StateStat};
        const BEAST: u32 = 20;
        const IMP: u32 = 21;
        let owner = |unit_id: u32, of: u32| M::Set {
            unit_type: UNIT_MONSTER,
            unit_id,
            state: STATE_SOURCEUNIT,
            stats: vec![
                StateStat { stat: STAT_SOURCE_TYPE, param: 0, value: i32::from(UNIT_MONSTER) },
                StateStat { stat: STAT_SOURCE_ID, param: 0, value: of as i32 },
            ],
        };
        let on = |unit_id: u32, state: u16| M::On { unit_type: UNIT_MONSTER, unit_id, state };
        let off = |unit_id: u32, state: u16| M::Off { unit_type: UNIT_MONSTER, unit_id, state };
        let mount = |r: &MonsterRegistry, id: u32| r.get(ServerUnitId(id)).unwrap().mount.map(|(m, _)| m.0);

        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&assign(BEAST, 0, 10, mode::NEUTRAL));
        r.apply(&assign(IMP, 0, 11, mode::NEUTRAL));
        // Both owners first, then the imp's attached state.
        r.apply_mount_state(&owner(BEAST, IMP));
        r.apply_mount_state(&owner(IMP, BEAST));
        assert_eq!((mount(&r, IMP), mount(&r, BEAST)), (None, None), "no seat before 143");
        r.apply_mount_state(&on(IMP, STATE_ATTACHED));
        assert_eq!(mount(&r, IMP), Some(BEAST), "the imp rides its stored owner");
        assert_eq!(mount(&r, BEAST), None, "the beast's own sourceunit never mounts it on the imp");
        assert!(r.get(ServerUnitId(IMP)).unwrap().rode && !r.get(ServerUnitId(BEAST)).unwrap().rode);
        // Jump-off: 143 clears first, the owner states after it.
        r.apply_mount_state(&off(IMP, STATE_ATTACHED));
        assert_eq!(mount(&r, IMP), None, "the seat drops with 143");
        assert!(r.get(ServerUnitId(IMP)).unwrap().rode, "the cleared link is still sent");
        r.apply_mount_state(&off(IMP, STATE_SOURCEUNIT));
        r.apply_mount_state(&off(BEAST, STATE_SOURCEUNIT));
        assert_eq!((mount(&r, IMP), mount(&r, BEAST)), (None, None));

        // Remount, then the host dies: the owner states clear before 143.
        r.apply_mount_state(&owner(BEAST, IMP));
        r.apply_mount_state(&on(IMP, STATE_ATTACHED));
        assert_eq!(mount(&r, IMP), None, "143 without the imp's own owner and no Imp Teleport target");
        r.apply_mount_state(&owner(IMP, BEAST));
        assert_eq!(mount(&r, IMP), Some(BEAST), "the owner stat that arrives after 143 seats the imp");
        r.apply_mount_state(&off(BEAST, STATE_SOURCEUNIT));
        assert_eq!(mount(&r, IMP), Some(BEAST), "the beast's owner state does not move the imp");
        r.apply_mount_state(&off(IMP, STATE_SOURCEUNIT));
        assert_eq!(mount(&r, IMP), None, "no stored owner, no seat");
        r.apply_mount_state(&off(IMP, STATE_ATTACHED));
        assert_eq!(mount(&r, IMP), None);

        // The full state list (0xAA) of both units in the mutual case.
        let all = |unit_id: u32, of: u32, attached: bool| {
            let M::Set { stats, .. } = owner(unit_id, of) else { unreachable!() };
            let mut states = vec![(STATE_SOURCEUNIT, Some(stats))];
            if attached {
                states.push((STATE_ATTACHED, None));
            }
            M::All { unit_type: UNIT_MONSTER, unit_id, states }
        };
        r.apply_mount_state(&all(BEAST, IMP, false));
        r.apply_mount_state(&all(IMP, BEAST, true));
        assert_eq!((mount(&r, IMP), mount(&r, BEAST)), (Some(BEAST), None));
        r.apply_mount_state(&M::All { unit_type: UNIT_MONSTER, unit_id: IMP, states: vec![] });
        assert_eq!(mount(&r, IMP), None, "an empty state list clears the seat");
    }

    /// A rider whose states arrive before its mount enters the view links when the mount spawns, and follows a new
    /// spawn of the same mount id. An Imp Teleport cast seats an attached imp that has no stored owner.
    #[test]
    fn rider_links_to_a_mount_that_spawns_after_its_states() {
        use d2_gs::unit_states::{StateMessage as M, StateStat};
        const BEAST: u32 = 30;
        const IMP: u32 = 31;
        const TOWER: u32 = 32;
        let all = |unit_id: u32, of: u32| M::All {
            unit_type: UNIT_MONSTER,
            unit_id,
            states: vec![
                (
                    STATE_SOURCEUNIT,
                    Some(vec![
                        StateStat { stat: STAT_SOURCE_TYPE, param: 0, value: i32::from(UNIT_MONSTER) },
                        StateStat { stat: STAT_SOURCE_ID, param: 0, value: of as i32 },
                    ]),
                ),
                (STATE_ATTACHED, None),
            ],
        };
        let link = |r: &MonsterRegistry, id: u32| r.get(ServerUnitId(id)).unwrap().mount.map(|(m, s)| (m.0, s));

        let mut r = MonsterRegistry::new(Some(catalog()));
        r.apply(&assign(IMP, 0, 11, mode::NEUTRAL));
        r.apply_mount_state(&all(IMP, BEAST));
        assert_eq!(link(&r, IMP), None, "the mount is not known yet");
        r.apply(&assign(BEAST, 0, 10, mode::NEUTRAL));
        let first = r.get(ServerUnitId(BEAST)).unwrap().spawn;
        assert_eq!(link(&r, IMP), Some((BEAST, first)), "the mount's spawn seats the waiting rider");
        assert!(r.get(ServerUnitId(IMP)).unwrap().rode);
        r.apply(&assign(BEAST, 0, 10, mode::NEUTRAL));
        let second = r.get(ServerUnitId(BEAST)).unwrap().spawn;
        assert_ne!(first, second);
        assert_eq!(link(&r, IMP), Some((BEAST, second)), "a new spawn of the mount id carries the rider");
        r.apply(&assign(TOWER, 0, 12, mode::NEUTRAL));
        assert_eq!(link(&r, IMP), Some((BEAST, second)), "an unrelated spawn leaves the seat alone");

        // 143 alone waits for a mount; the Imp Teleport target supplies it.
        r.apply_mount_state(&M::All { unit_type: UNIT_MONSTER, unit_id: IMP, states: vec![(STATE_ATTACHED, None)] });
        assert_eq!(link(&r, IMP), None);
        let target = Aim::Unit(UnitRef { unit_type: UNIT_MONSTER, id: ServerUnitId(TOWER) });
        r.apply_cast(ServerUnitId(IMP), target, IMP_TELEPORT);
        let tower = r.get(ServerUnitId(TOWER)).unwrap().spawn;
        assert_eq!(link(&r, IMP), Some((TOWER, tower)), "the cast target seats the attached imp");
    }

    #[test]
    fn killable_and_selectable_fail_open_when_catalog_class_or_monstats2_is_missing() {
        use d2r_assets::monster_catalog::{DEFAULT_LANGUAGE, MONSTATS, MONSTATS2, MonsterCatalog, MonsterFiles};

        struct MemFiles(HashMap<&'static str, Vec<u8>>);
        impl MonsterFiles for MemFiles {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.get(rel).cloned().ok_or_else(|| format!("{rel} missing"))
            }
            fn contains(&self, _rel: &str) -> bool {
                false
            }
        }

        let mut no_catalog = MonsterRegistry::new(None);
        let unresolved = no_catalog.class(MonsterClassId(19));
        assert_eq!((unresolved.killable, unresolved.selectable), (true, true));

        let monstats = concat!(
            "Id\t*hcIdx\tMonStatsEx\tenabled\tkillable\n",
            "combat1\t0\tcombat1\t1\t1\n",
            "dummy1\t1\tdummy1\t1\t0\n",
        );
        let monstats2 = "Id\tisSel\tnoSel\ncombat1\t1\t\ndummy1\t\t\n";

        let without_ms2 = Arc::new(MonsterCatalog::load(
            &MemFiles(HashMap::from([(MONSTATS, monstats.as_bytes().to_vec())])),
            DEFAULT_LANGUAGE,
        ));
        let mut reg_no_ms2 = MonsterRegistry::new(Some(without_ms2));
        let combat_no_ms2 = reg_no_ms2.class(MonsterClassId(0));
        let dummy_no_ms2 = reg_no_ms2.class(MonsterClassId(1));
        let unknown_class = reg_no_ms2.class(MonsterClassId(99));
        assert_eq!((combat_no_ms2.killable, combat_no_ms2.selectable), (true, true));
        assert_eq!((dummy_no_ms2.killable, dummy_no_ms2.selectable), (false, true));
        assert_eq!((unknown_class.killable, unknown_class.selectable), (true, true));

        let with_ms2 = Arc::new(MonsterCatalog::load(
            &MemFiles(HashMap::from([
                (MONSTATS, monstats.as_bytes().to_vec()),
                (MONSTATS2, monstats2.as_bytes().to_vec()),
            ])),
            DEFAULT_LANGUAGE,
        ));
        let mut reg_with_ms2 = MonsterRegistry::new(Some(with_ms2));
        let combat = reg_with_ms2.class(MonsterClassId(0));
        let dummy = reg_with_ms2.class(MonsterClassId(1));
        assert_eq!((combat.killable, combat.selectable), (true, true));
        assert_eq!((dummy.killable, dummy.selectable), (false, false));
    }
}
