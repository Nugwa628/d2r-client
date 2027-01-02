//! Snapshot -> shared widget inputs (pure CPU).
//!
//! - Lower HUD: the shared `playtest_hud::draw_lower` (installed `hudpanelhd.json`, placed by its own anchor). Life,
//!   mana and stamina are the converted `PlayerHud` values; the skill buttons show the packet skill ids' installed
//!   icons ([`super::tables`]); primary = left button = `left_skill` (packet hand 1), secondary = right button =
//!   `right_skill` (hand 0).
//! - Character panel: the shared `character_panel` with the server's raw attributes (`PlayerHud::attributes`,
//!   `itemstatcost.txt` ids, ValShift 0 for the ids read here: strength 0, energy 1, dexterity 2, vitality 3,
//!   statpts 4, newskills 5, level 12, experience 13; public table). Values the client does not compute (damage) stay
//!   blank, never estimated. Attack rating: the snapshot's complete values ([`Snapshot::attack_ratings`],
//!   vigor-shock `character_attack`). Damage: the snapshot's complete ranges ([`Snapshot::attack_damages`],
//!   vigor-shock `character_damage`). Defense: the snapshot's complete total
//!   ([`Snapshot::defense_total`], vigor-shock `character_defense`); unknown stays blank. Resistances: `character_panel::resistance` applied to the
//!   snapshot's explicit totals and confirmed game flags ([`Snapshot::resistance_totals`]); a missing total or flag
//!   stays blank.
//! - Inventory: the shared panel places itself from the installed Classic / Expansion layout; this module only
//!   lends it the snapshot's items with their pictures, and the ten body locations of both layouts.
//! - Belt: the bottom row (slots 0..3) is drawn by the lower HUD (`LowerHud::belt`), the rows above by the shared
//!   `belt_panel` while it is open; the box count comes from the installed tables ([`Tables::belt_boxes`]). The
//!   hotkey labels are the names of the keys bound to Belt 1-4 in the game's own key bindings ([`belt_labels`],
//!   ui `bindings::game_keys`: original defaults, then the player's key file), named through the installed
//!   `keybinds` strings; an unbound belt key shows no label.
//! - Stash: the published stash ([`StashParts`]) as the shared stash panel's `Inventory`: the server grid, the items
//!   at their stash cells by the bag's picture rule, no equipment slots.
//! - Monster title: the snapshot's target as the shared `monster_target::MonsterTarget`, only with a name; its
//!   descriptor (`TargetView::descriptor`) is the widget's `Unique` line (installed layout node "Unique", the
//!   modifier-names line). Whether the original keeps that line on a corpse title is UNRESOLVED; it is kept.
//! - Advanced Stats: the complete totals of the snapshot (`Snapshot::stat_totals`, vigor-shock `character_stats`:
//!   base attributes + item lists + states + op rows, a stat with any unknown source has no total) that the installed
//!   itemstatcost wording can state exactly ([`advanced_stats`]). The character panel's own values (ids 0..=15),
//!   fixed-point stats (`ValShift`), defense (31) and the resistances (39..=46) are left out.

use std::num::NonZeroU32;

use d2r_ui::assets::UiMode;
use d2r_ui::belt_panel::{BeltItem, BeltState, COLUMNS};
use d2r_ui::bindings::game_keys::{GameCommand, GameKeys};
use d2r_ui::character_panel::{Attribute, CharacterSheet, Measured, SkillStats};
use d2r_ui::monster_target::MonsterTarget;
use d2r_ui::inventory::cursor_item::CursorItem;
use d2r_ui::inventory::gold_drop::GoldDropFrame;
use d2r_ui::inventory::{BODY_SLOTS, Inventory, Item, icon_sheet, icon_sheet_for};
use d2r_ui::playtest_hud::{skill_category, Choice, Icon, LowerHud, Resource, Side, SkillSlot};
use d2r_ui::skill_tree_panel::SkillTreeState;
use d2r_ui::stash_panel::GoldTransfer;

use super::skill_hover_damage::SkillHoverDamageRow;
use super::tables::Tables;
use crate::skill_requirements::SkillSession;
use super::{Action, BeltView, CursorItemView, InventoryView, ItemView, Snapshot, StashView, TargetView};

/// Bag size when the snapshot carries no inventory (the original 10 x 4).
pub const DEFAULT_BAG: [u8; 2] = [10, 4];

/// The HUD's belt hotkey labels, left to right: the name of the first key bound to Belt 1..4 (`strings` = the
/// installed `keybinds` strings), None when that belt key is unbound.
pub fn belt_labels(keys: &GameKeys, strings: &dyn Fn(&str) -> Option<String>) -> [Option<String>; 4] {
    std::array::from_fn(|i| keys.label(GameCommand::Belt(i as u8 + 1), strings))
}

/// ui: the key names bound to each mini menu button's command [Key 1, Key 2], by `MiniMenu::index`
/// (`MiniMenu::command_id`; the Party row is the client's Party command, key file id 2).
pub fn menu_key_labels(keys: &GameKeys, strings: &dyn Fn(&str) -> Option<String>) -> [[Option<String>; 2]; 7] {
    d2r_ui::playtest_hud::MiniMenu::ALL
        .map(|m| m.command_id().map(|id| keys.labels_by_id(id, strings)).unwrap_or_default())
}

/// The names of the keys bound to Skill 1..16, by server hotkey slot (`GameCommand::from_hotkey_slot`, slot i =
/// Skill i + 1, HYPOTHESIS in `game_keys`); None when that Skill command is unbound.
pub fn skill_key_labels(keys: &GameKeys, strings: &dyn Fn(&str) -> Option<String>) -> [Option<String>; 16] {
    std::array::from_fn(|i| GameCommand::from_hotkey_slot(i as u8).and_then(|c| keys.label(c, strings)))
}

/// `itemstatcost.txt` ids read from `PlayerHud::attributes` (besides [`Attribute::stat_id`]).
pub mod stat {
    pub const STAT_POINTS: u8 = 4;
    pub const SKILL_POINTS: u8 = 5;
    pub const LEVEL: u8 = 12;
    pub const EXPERIENCE: u8 = 13;
}

/// Which side panels are open (the HUD frames them).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenPanels {
    /// character panel (left)
    pub left: bool,
    /// inventory or skill tree (right)
    pub right: bool,
}

/// A stash revision can change while the latest-only inbox skips the closed snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PanelContextChange {
    Unchanged,
    Stash,
    Character,
}

pub fn panel_context_change(previous: &Snapshot, next: &Snapshot) -> PanelContextChange {
    if previous.hud.skill_owner != next.hud.skill_owner
        || !previous.hud.character_name.eq_ignore_ascii_case(&next.hud.character_name)
        || previous.hud.class != next.hud.class
    {
        PanelContextChange::Character
    } else if previous.stash.as_ref().map(|s| s.opened) != next.stash.as_ref().map(|s| s.opened) {
        PanelContextChange::Stash
    } else {
        PanelContextChange::Unchanged
    }
}

/// The limit of the active gold dialog, from the frame's confirmed state.
pub fn gold_frame(snapshot: &Snapshot, transfer: Option<GoldTransfer>) -> GoldDropFrame {
    GoldDropFrame {
        max: match transfer {
            None => snapshot.max_gold_drop,
            Some(GoldTransfer::Withdraw) => snapshot.stash.as_ref().and_then(|s| s.max_withdraw),
            Some(GoldTransfer::Deposit) => snapshot.stash.as_ref().and_then(|s| s.max_deposit),
        },
    }
}

/// When the server's skill list has arrived (`snapshot.skills.is_some()`) and
/// stat 5 (`STAT_NEWSKILLS`) was omitted because the character has 0 unspent skill points, default `remaining`
/// to `Some(0)` so unskilled (`0`) nodes dim and localized `"0 Skill Choices Remaining"` renders in gray.
/// `D2R_SKILL_TREE_REMAINING=0` off.
fn skill_tree_remaining_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SKILL_TREE_REMAINING").map_or(true, |v| v.trim() != "0"))
}

fn unspent_skill_points(snapshot: &Snapshot) -> Option<u32> {
    snapshot
        .skills
        .as_ref()
        .and_then(|s| s.remaining)
        .or_else(|| attribute(snapshot, stat::SKILL_POINTS))
        .or_else(|| (skill_tree_remaining_on() && snapshot.skills.is_some()).then_some(0))
}

/// The skill tree's state: the snapshot's class (its `Code` and row), the published hard ranks and unspent points
/// (the skills view, else the raw stat 5). None without a known class. Requests only while the owner publishes
/// an eligible node.
pub fn skill_tree_state<'a>(snapshot: &'a Snapshot, tables: &'a Tables) -> Option<SkillTreeState<'a>> {
    skill_tree_state_for(snapshot, tables, SkillSession::current())
}

fn skill_tree_state_for<'a>(snapshot: &'a Snapshot, tables: &'a Tables, session: SkillSession) -> Option<SkillTreeState<'a>> {
    let class = snapshot.hud.class?;
    if !session.allows_class(Some(class)) {
        return None;
    }
    let class_code = tables.class_code(class)?;
    let skills = snapshot.skills.as_deref();
    Some(SkillTreeState {
        class_code,
        class_index: usize::from(class),
        ranks: skills.map_or(&[][..], |s| s.ranks.as_slice()),
        effective: skills.map_or(&[][..], |s| s.effective_ranks.as_slice()), // Granted counter ranks
        remaining: unspent_skill_points(snapshot),
        requests: skills.is_some_and(|s| s.requests && !s.learnable.is_empty()),
        // The classic "cannot take a point" dim (ui `SkillTreeState::unavailable`); the view
        // exists only after the server's skill list, so an unlisted skill has hard rank 0.
        level: attribute(snapshot, stat::LEVEL),
        ranks_complete: skills.is_some(),
    })
}

/// Numeric arguments and localization key for the hovered hero skill.
pub fn skill_hover_damage<'a>(
    snapshot: &Snapshot, tables: &'a Tables, skill: u16, item_owner: Option<u32>,
) -> Option<SkillHoverDamageRow<'a>> {
    if item_owner.is_some() || tables.class_code(snapshot.hud.class?)? != "sor" {
        return None;
    }
    let inputs = snapshot.skills.as_deref()?.skill_hover_inputs.as_ref()?;
    tables.skill_hover_damage().row(skill, inputs)
}

/// Forward a tree click only for a node the game state owner currently allows.
pub fn skill_point_action(snapshot: &Snapshot, skill_id: u16) -> Option<Action> {
    skill_point_action_for(snapshot, skill_id, SkillSession::current())
}

fn skill_point_action_for(snapshot: &Snapshot, skill_id: u16, session: SkillSession) -> Option<Action> {
    let skills = snapshot.skills.as_deref()?;
    (session.allows_class(snapshot.hud.class) && skills.requests && skills.learnable.contains(&skill_id))
        .then_some(Action::AddSkillPoint(skill_id))
}

/// The skills one hand may select: the snapshot's selectable skills (the server-safe list, see
/// [`super::SkillsView::selectable`]) without passives, respecting `leftskill` and, in native sessions, `rightskill`.
/// A skill without an installed rule or icon is omitted. Categories: an item-owned entry `charged`, a skill
/// with a quantity `scroll`, else the shared `skill_category` of the hero's and the skill's `charclass` and page.
/// A skill id may have one own tile and a tile for each confirmed item owner.
/// Hotkey label: the key name (`skill_keys`, [`skill_key_labels`]) of the lowest server hotkey slot
/// ([`super::SkillsView::hotkeys`]) that holds this skill for this hand with this tile's owner; none for an
/// unassigned slot or an unbound Skill key. Nothing is assigned here.
pub fn skill_choices<'a>(snapshot: &Snapshot, tables: &'a Tables, side: Side, skill_keys: &'a [Option<String>; 16]) -> Vec<Choice<'a>> {
    skill_choices_for(snapshot, tables, side, skill_keys, SkillSession::current())
}

fn skill_choices_for<'a>(
    snapshot: &Snapshot, tables: &'a Tables, side: Side, skill_keys: &'a [Option<String>; 16], session: SkillSession,
) -> Vec<Choice<'a>> {
    let mut out = Vec::new();
    if !session.allows_class(snapshot.hud.class) {
        return out;
    }
    let Some(view) = snapshot.skills.as_deref() else { return out };
    let hero = snapshot.hud.class.and_then(|c| tables.class_code(c));
    for s in &view.selectable {
        let Some(rule) = tables.skill_rule(s.id) else { continue };
        if !session.offers(rule, side) {
            continue;
        }
        let Some(icon) = tables.skill(s.id).and_then(|a| a.icon.as_ref()) else { continue };
        let category = match (s.source, s.quantity) {
            (Some(_), _) => "charged",
            (None, Some(_)) => "scroll",
            (None, None) => skill_category(hero, &rule.charclass, tables.skill_page(s.id).map_or(0, u32::from)),
        };
        let hotkey = view
            .hotkeys
            .iter()
            .zip(skill_keys)
            .find_map(|(slot, key)| slot.filter(|h| h.skill == s.id && h.side == side && h.source == s.source).and(key.as_deref()));
        out.push(Choice { id: s.id, source: s.source, icon: Icon { sheet: &icon.sheet, frame: icon.frame }, category, hotkey, quantity: s.quantity.map(u32::from), unusable: false });
    }
    out
}

/// The character sheet's hand captions: (left / primary, right / secondary). The installed caption
/// ([`Tables::attack_caption`]: `str alt`, else `str name`), else the skill name.
pub fn skill_labels(snapshot: &Snapshot, tables: &Tables) -> (Option<String>, Option<String>) {
    // An unassigned hand (0xFFFF) uses the panel's localized blank. Unknown skill IDs still get a numeric caption.
    let name = |id: Option<u16>| match id {
        None | Some(u16::MAX) => None,
        Some(id) => Some(tables.attack_caption(id).map_or_else(|| tables.skill_name(id), str::to_owned)),
    };
    (name(snapshot.hud.left_skill), name(snapshot.hud.right_skill))
}

/// One known attack rating as the sheet's single value; unknown stays the blank value.
fn rating(value: Option<u32>) -> Measured<u32> {
    value.map_or(Measured::Missing, Measured::One)
}

/// One complete damage range (no dual wield yet), else blank.
fn damage(value: Option<[u32; 2]>) -> Measured<[u32; 2]> {
    value.map_or(Measured::Missing, Measured::One)
}

/// The confirmed unspent stat (stat 4) and skill points for the New Stats / New Skill buttons
/// (`super::level_up`).
pub fn level_up_points(snapshot: &Snapshot) -> (Option<u32>, Option<u32>) {
    (attribute(snapshot, stat::STAT_POINTS), unspent_skill_points(snapshot))
}

fn attribute(snapshot: &Snapshot, id: u8) -> Option<u32> {
    snapshot.hud.attributes.get(&u16::from(id)).copied()
}

/// Confirmed character experience (stat 13), defaulting to `0` for a Level 1 character whose zero-valued stat 13
/// was omitted by the 1.14d server on join (`D2R_EXP_TRACKING=0` off).
fn experience(snapshot: &Snapshot) -> Option<u32> {
    attribute(snapshot, stat::EXPERIENCE).or_else(|| {
        (crate::world::exp_tracking_on() && attribute(snapshot, stat::LEVEL) == Some(1)).then_some(0)
    })
}

fn resource(current: Option<u32>, maximum: Option<u32>) -> Resource {
    Resource { current, maximum: maximum.and_then(NonZeroU32::new) }
}

fn level_bounds(snapshot: &Snapshot, tables: &Tables) -> Option<[u32; 2]> {
    tables.level_bounds(snapshot.hud.class?, attribute(snapshot, stat::LEVEL)?)
}

/// The hero is at the class maximum level. The HUD shows "/ 0" and the panel shows "of 0".
fn at_max_level(snapshot: &Snapshot, tables: &Tables) -> bool {
    snapshot.hud.class.zip(attribute(snapshot, stat::LEVEL)).is_some_and(|(class, level)| tables.at_max_level(class, level))
}

/// The HUD experience bar shows progress within the current level. At the class maximum (`MaxLvl` in
/// experience.txt) the HUD bar is empty and reads "Experience: <total> / 0". The Character screen
/// shows a full bar there ([`CharacterSheet::level_progress`]).
fn hud_experience_fill(sheet: &CharacterSheet) -> Option<f32> {
    if sheet.max_level { Some(0.) } else { sheet.level_progress() }
}

fn skill_slot<'a>(id: Option<u16>, owner: Option<u32>, snapshot: &Snapshot, tables: &'a Tables) -> SkillSlot<'a> {
    let icon = id.and_then(|id| tables.skill(id)).and_then(|s| s.icon.as_ref()).map(|i| Icon { sheet: &i.sheet, frame: i.frame });
    let quantity = owner.zip(id).and_then(|(guid, id)| {
        snapshot.skills.as_deref()?.selectable.iter()
            .find(|s| s.id == id && s.source == Some(guid))?.quantity.map(u32::from)
    });
    SkillSlot { icon, quantity, ..Default::default() }
}

/// states.txt row 2: server-confirmed poison state switches the lower HUD life globe to poison green
/// (`UI.orb-play-path.poison-input`).
pub const STATE_POISON: u16 = 2;

/// Tint the Life Orb green when the confirmed
/// server unit state table reports `STATE_POISON` (`2`) on the local player (`unit_type = 0`).
/// Pure presentation from confirmed server state packets; `D2R_PLAYER_POISON_ORB=0` disables.
pub fn player_poison_orb_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PLAYER_POISON_ORB").map_or(true, |v| v.trim() != "0"))
}

/// True when confirmed server state packets (`0xA7`/`0xA8`/`0xA9`) mark the local player with
/// `STATE_POISON` (`2`).
pub fn player_poisoned(snapshot: &Snapshot) -> bool {
    const UNIT_PLAYER: u8 = 0;
    if !player_poison_orb_on() {
        return false;
    }
    let Some(wire) = snapshot.wire.as_deref() else {
        return false;
    };
    let Some(player_id) = snapshot
        .world_hero
        .map(|h| h.player)
        .or_else(|| snapshot.party.as_deref().map(|p| p.local))
        .or_else(|| snapshot.hud.skill_owner.map(|o| o.unit_id()))
    else {
        return false;
    };
    wire.unit_states
        .iter()
        .any(|(unit, states)| *unit == (UNIT_PLAYER, player_id) && states.contains(&STATE_POISON))
}

/// Whether the server has confirmed `STATE_POISON` (2) on the local player (`unit_type == 0`).
pub fn local_player_poisoned(snapshot: &Snapshot) -> bool {
    player_poisoned(snapshot)
}

/// Pending target fill fraction (`0..=1`) for an orb while a healing or mana potion is active.
/// Uses the provisional consumption target until the server's next `0x18` (`potion_life`/`potion_mana`)
/// reconciles it, and hides once current fill catches up (or on death for life).
fn pending_orb_fill(pct: Option<u8>, target_pts: Option<u32>, res: Resource, require_alive: bool) -> Option<f32> {
    let cur = res.current?;
    let max = res.maximum?.get();
    if require_alive && cur == 0 {
        return None;
    }
    let cur_frac = (cur as f32 / max as f32).clamp(0., 1.);
    let target_frac = if let Some(pts) = target_pts {
        (pts as f32 / max as f32).clamp(0., 1.)
    } else if let Some(p) = pct.filter(|&p| p > 0) {
        (f32::from(p.min(100)) / 100.).clamp(0., 1.)
    } else {
        return None;
    };
    (target_frac > cur_frac + 1e-4).then_some(target_frac)
}

pub fn lower_hud<'a>(snapshot: &Snapshot, tables: &'a Tables, belt: &BeltParts<'a>, belt_keys: &'a [Option<String>; 4], panels: OpenPanels) -> LowerHud<'a> {
    let hud = &snapshot.hud;
    let sheet = CharacterSheet { experience: experience(snapshot), level_bounds: level_bounds(snapshot, tables), max_level: at_max_level(snapshot, tables), ..Default::default() };
    let life = resource(hud.life, snapshot.vital_maxima[0].or(hud.max_life));
    let mana = resource(hud.mana, snapshot.vital_maxima[1].or(hud.max_mana));
    LowerHud {
        life,
        poisoned: player_poisoned(snapshot),
        mana,
        life_preview: pending_orb_fill(hud.potion_life_pct, hud.potion_life_target, life, true),
        mana_preview: pending_orb_fill(hud.potion_mana_pct, hud.potion_mana_target, mana, false),
        stamina: resource(hud.stamina, snapshot.vital_maxima[2].or(hud.max_stamina)),
        stamina_fill: resource(hud.stamina_q8[0], snapshot.vital_max_stamina_q8.or(hud.stamina_q8[1])).fraction(),
        stamina_potion: hud.stamina_potion, // items
        experience: hud_experience_fill(&sheet),
        // At maximum level the tooltip reads "Experience: <total> / 0".
        experience_points: sheet.experience.zip(sheet.level_bounds).map(|(current, [_, next])| [current, next]).or_else(|| {
            (at_max_level(snapshot, tables) && d2r_ui::character_panel::max_level_exp_on()).then_some(sheet.experience?).map(|e| [e, 0])
        }),
        left_skill: skill_slot(hud.left_skill, hud.left_skill_source, snapshot, tables),
        right_skill: skill_slot(hud.right_skill, hud.right_skill_source, snapshot, tables),
        // The level-up buttons show while points are unspent (the classic "New Stats" / "New Skills" buttons).
        stat_points: attribute(snapshot, stat::STAT_POINTS).is_some_and(|p| p > 0),
        skill_points: unspent_skill_points(snapshot).is_some_and(|p| p > 0),
        belt: belt.bottom_icons(),
        belt_hotkeys: std::array::from_fn(|column| {
            belt.state().item(column as u8).and(belt_keys[column].as_deref())
        }),
        belt_counts: belt.column_counts(false),
        left_panel_open: panels.left,
        right_panel_open: panels.right,
        ..Default::default()
    }
}

/// The shared belt widgets' borrowed view of a snapshot's belt.
pub struct BeltParts<'a> {
    boxes: Option<u8>,
    items: Vec<BeltItem<'a>>,
}

impl<'a> BeltParts<'a> {
    pub fn new(view: Option<&'a BeltView>, tables: &Tables) -> Self {
        Self::new_for(view, tables, UiMode::Hd)
    }

    pub fn new_for(view: Option<&'a BeltView>, tables: &Tables, mode: UiMode) -> Self {
        let Some(v) = view else { return Self { boxes: None, items: Vec::new() } };
        let items = v
            .items
            .iter()
            .map(|i| BeltItem {
                id: i.id,
                slot: i.slot,
                icon: item_icon_for(mode, i.art.as_deref(), i.classic_art.as_deref()),
                label: &i.label,
            })
            .collect();
        Self { boxes: tables.belt_boxes(v.equipped.as_deref()), items }
    }

    pub fn state(&self) -> BeltState<'_> {
        BeltState { boxes: self.boxes, items: &self.items }
    }

    /// The bottom row's pictures for the lower HUD (frame 0 of the item sprite).
    pub fn bottom_icons(&self) -> [Option<Icon<'a>>; 4] {
        std::array::from_fn(|column| {
            let slot = column as u8;
            debug_assert!(slot < COLUMNS);
            self.items.iter().find(|i| i.slot == slot).and_then(|i| i.icon).map(|sheet| Icon { sheet, frame: 0 })
        })
    }

    /// Number of potions stacked in each belt column when the belt is closed and the column holds > 1 potion.
    pub fn column_counts(&self, belt_open: bool) -> [Option<u8>; 4] {
        if belt_open {
            return [None; 4];
        }
        let state = self.state();
        let rows = state.rows();
        std::array::from_fn(|column| {
            let count = (0..rows)
                .filter(|&row| state.item(column as u8 + row * COLUMNS).is_some())
                .count() as u8;
            (count > 1).then_some(count)
        })
    }
}

/// The title target, only with a resolved name.
/// Corpses never carry `"Minion"` / rank / enchantment lines.
pub fn monster_target(target: Option<&TargetView>) -> Option<MonsterTarget<'_>> {
    monster_target_with_additional(target, None)
}

/// Build a [`MonsterTarget`] with an optional `Additional` immunity badge line (cleared on corpses).
pub fn monster_target_with_additional<'a>(
    target: Option<&'a TargetView>,
    additional: Option<&'a str>,
) -> Option<MonsterTarget<'a>> {
    let t = target?;
    let life = if t.life.is_finite() { t.life.clamp(0., 1.) } else { 0. };
    let strip_corpse_meta = t.corpse && crate::world_pointer::corpse_hover_gate_on();
    let unique_line = if strip_corpse_meta {
        None
    } else {
        t.descriptor.as_deref().filter(|d| !d.trim().is_empty())
    };
    let additional = if strip_corpse_meta {
        None
    } else {
        additional.filter(|a| !a.trim().is_empty())
    };
    let rank = if strip_corpse_meta {
        super::TargetRank::Normal
    } else {
        t.rank
    };
    MonsterTarget::resolved(Some(t.name.as_str()), life, t.corpse).map(|m| MonsterTarget { rank, unique_line, additional, ..m })
}

/// The character panel's own attribute ids (strength .. goldbank, itemstatcost rows 0..=15; public table). Installed,
/// strength, energy, dexterity, vitality, maxhp, maxmana and maxstamina are `descfunc` 19, so the item wording would
/// state the character's own value as a bonus ("+10 to Strength"); they stay on the character panel.
pub const CHARACTER_STATS: std::ops::RangeInclusive<u16> = 0..=15;

/// Advanced Stats omits defense (31) and resistances (39..=46), which have their own character panel
/// fields. This may vary by character.
pub const NOT_LISTED: [u16; 9] = [31, 39, 40, 41, 42, 43, 44, 45, 46];

/// The Advanced Stats rows: the snapshot's complete, nonzero totals (`Snapshot::stat_totals`, ascending by stat id)
/// that the installed wording states exactly (`descfunc` 19 with an installed string;
/// `advanced_stats_panel::StatDescriptions::line`). Left out: the [`CHARACTER_STATS`], stats with a `ValShift` (the
/// total is fixed point; installed 7, 9, 11, 216, 217) and [`NOT_LISTED`]. A stat whose total is unknown has no row.
pub fn advanced_stats(snapshot: &Snapshot, tables: &Tables) -> Vec<(u16, i32)> {
    let Some(descs) = tables.stat_descriptions() else { return Vec::new() };
    snapshot
        .stat_totals
        .iter()
        .copied()
        .filter(|(id, _)| !CHARACTER_STATS.contains(id) && !tables.stat_is_shifted(*id) && !NOT_LISTED.contains(id))
        .filter(|&(id, value)| descs.line(id, value).is_some())
        .collect()
}

/// Show `- -` in red in the Character Sheet `Defense` field while actively
/// running (`Run` mode and moving). `D2R_RUNNING_DEFENSE=0` disables and always shows the numeric total.
pub fn running_defense_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_RUNNING_DEFENSE").map_or(true, |v| v.trim() != "0"))
}

pub fn character_sheet<'a>(snapshot: &'a Snapshot, tables: &'a Tables, skills: &'a (Option<String>, Option<String>)) -> CharacterSheet<'a> {
    let hud = &snapshot.hud;
    CharacterSheet {
        name: Some(hud.character_name.as_str()).filter(|n| !n.is_empty()),
        class_name: hud.class.and_then(|k| tables.class_name(k)),
        level: attribute(snapshot, stat::LEVEL),
        experience: experience(snapshot),
        level_bounds: level_bounds(snapshot, tables),
        max_level: at_max_level(snapshot, tables),
        attributes: Attribute::ALL.map(|a| u8::try_from(a.stat_id()).ok().and_then(|id| attribute(snapshot, id))),
        attribute_totals: Attribute::ALL.map(|a| {
            let id = a.stat_id();
            let index = snapshot.stat_totals.binary_search_by_key(&id, |&(stat, _)| stat).ok()?;
            u32::try_from(snapshot.stat_totals[index].1).ok()
        }),
        stat_points: attribute(snapshot, stat::STAT_POINTS).or_else(|| (!snapshot.stat_totals.is_empty()).then_some(0)),
        life: [hud.life, snapshot.vital_maxima[0].or(hud.max_life)],
        mana: [hud.mana, snapshot.vital_maxima[1].or(hud.max_mana)],
        stamina: [hud.stamina, snapshot.vital_maxima[2].or(hud.max_stamina)],
        // Leave defense blank until the snapshot includes every input.
        defense: snapshot.defense_total,
        defense_zero_running: running_defense_on()
            && snapshot.movement.is_some_and(|m| m.running && m.moving),
        resistances: tables.resistance_rules().map_or([None; 4], |r| r.sheet(snapshot.difficulty, snapshot.expansion, snapshot.resistance_totals)),
        resistance_caps: tables.resistance_rules().map_or([None; 4], |r| r.caps(snapshot.resistance_totals)),
        damage_resists: damage_resists(&snapshot.stat_totals),
        // The complete attack ratings and damage ranges (`Snapshot::attack_ratings` / `attack_damages`, one value: no
        // dual wield); a blank value otherwise.
        // The row gates: ui `SkillStats::gated` with the skill's skilldesc.txt `descdam` / `descatt` (a spell
        // hides the rating value); no row leaves them unknown.
        left: SkillStats { skill: skills.0.as_deref(), damage: damage(snapshot.attack_damages[0]), rating: rating(snapshot.attack_ratings[0]), ..Default::default() }
            .gated(hud.left_skill.and_then(|id| tables.attack(id))),
        right: SkillStats { skill: skills.1.as_deref(), damage: damage(snapshot.attack_damages[1]), rating: rating(snapshot.attack_ratings[1]), ..Default::default() }
            .gated(hud.right_skill.and_then(|id| tables.attack(id))),
        // Filled by the window from `sheet_tips`.
        tooltips: Default::default(),
    }
}

/// Totals of stats 36, 37 and 38; an empty `stat_totals` means unknown, a stat missing from a non-empty list is zero.
fn damage_resists(stat_totals: &[(u16, i32)]) -> [Option<i32>; 3] {
    [36u16, 37, 38].map(|id| (!stat_totals.is_empty()).then(|| stat_totals.binary_search_by_key(&id, |&(stat, _)| stat).map_or(0, |at| stat_totals[at].1)))
}

/// Layout sprite name of an item picture: an installed storage path (`data/hd/global/ui/items/x/y.sprite`) or an
/// already converted sprite name (`items/x/y`). Anything else is not a picture the panel can draw.
pub fn item_icon(art: &str) -> Option<&str> {
    icon_sheet(art).or_else(|| Some(art).filter(|a| a.starts_with("items/") && !a.ends_with(".sprite")))
}

pub fn item_icon_for<'a>(mode: UiMode, hd: Option<&'a str>, classic: Option<&'a str>) -> Option<&'a str> {
    match mode {
        UiMode::Hd => hd.and_then(item_icon),
        UiMode::Classic { .. } => match classic.filter(|p| !p.is_empty()) {
            Some(p) => icon_sheet_for(mode, p).or(Some(p)),
            None => hd.and_then(item_icon),
        },
    }
}

pub fn cursor_item_for(item: &CursorItemView, mode: UiMode) -> CursorItem<'_> {
    CursorItem {
        id: item.id,
        label: &item.label,
        size: item.size,
        icon: item_icon_for(mode, item.art.as_deref(), item.classic_art.as_deref()),
    }
}

/// The shared panel's borrowed view of a snapshot's inventory.
pub struct InventoryParts<'a> {
    size: [u8; 2],
    items: Vec<Item<'a>>,
    view: Option<&'a InventoryView>,
}

impl<'a> InventoryParts<'a> {
    pub fn new(view: Option<&'a InventoryView>) -> Self {
        Self::new_for(view, UiMode::Hd)
    }

    pub fn new_for(view: Option<&'a InventoryView>, mode: UiMode) -> Self {
        match view {
            Some(v) => Self {
                size: v.size,
                items: v.items.iter().map(|i| panel_item_for(i, mode)).collect(),
                view,
            },
            None => Self { size: DEFAULT_BAG, items: Vec::new(), view },
        }
    }

    pub fn inventory(&self) -> Inventory<'_> {
        Inventory { size: self.size, equipment: &BODY_SLOTS, items: &self.items }
    }

    /// The item table's `useable` of a published item, as the game state owner resolved it.
    pub fn usable(&self, id: u32) -> bool {
        self.view.is_some_and(|v| v.items.iter().any(|i| i.id == id && i.usable))
    }
}

/// A published item as a shared panel item (the bag's picture rule).
pub fn panel_item(i: &ItemView) -> Item<'_> {
    panel_item_for(i, UiMode::Hd)
}

pub fn panel_item_for(i: &ItemView, mode: UiMode) -> Item<'_> {
    Item {
        id: i.id,
        label: &i.label,
        size: i.size,
        location: i.location,
        icon: item_icon_for(mode, i.art.as_deref(), i.classic_art.as_deref()),
    }
}

/// Builds per-item visual state (ethereal translucency and stack/tome/key quantity badge) for a panel's items.
pub fn item_visuals<'a>(items: impl IntoIterator<Item = &'a ItemView>) -> d2r_ui::inventory::ItemVisuals {
    let mut out = d2r_ui::inventory::ItemVisuals::new();
    for item in items {
        let ethereal = item.hover.ethereal == Some(true);
        let quantity = match item.hover.quantity {
            super::HoverField::Value(c) if c.current >= 0 => u32::try_from(c.current).ok(),
            _ => None,
        };
        if ethereal || quantity.is_some() {
            out.insert(item.id, d2r_ui::inventory::ItemVisual { ethereal, quantity });
        }
    }
    out
}

/// True when an item carries `STAT_ITEM_INDESCTRUCTIBLE` (152) > 0 on its own stat lists or socketed fillers
/// (e.g. a Zod rune), so it must never trigger low-durability or broken-equipment warnings.
pub fn item_is_indestructible(hover: &super::ItemHover) -> bool {
    const STAT_INDESTRUCTIBLE: u16 = d2r_assets::item_catalog::STAT_ITEM_INDESCTRUCTIBLE;
    let own = match &hover.stats {
        super::HoverField::Value(lists) => lists
            .base
            .iter()
            .chain(&lists.runeword)
            .any(|s| s.id == STAT_INDESTRUCTIBLE && s.value > 0),
        _ => false,
    };
    if own {
        return true;
    }
    match &hover.socket_properties {
        super::HoverField::Value(sockets) => sockets
            .iter()
            .flat_map(|s| &s.stats)
            .any(|s| s.id == STAT_INDESTRUCTIBLE && s.value > 0),
        _ => false,
    }
}

/// The one per-item resolver of the socket pictures, for every panel whose original widget has a
/// socket picture (inventory, stash, shop, hireling). `ItemHover::socket_items` by socket number: a filler's picture
/// follows the bag's rule ([`item_icon`]; unknown art stays `Filled(None)`, drawn as nothing); a socket whose filler
/// has not arrived stays `Unknown` (never drawn as empty); an unknown or absent socket list gives none.
pub fn socket_pictures(i: &ItemView) -> Vec<d2r_ui::inventory::SocketPicture<'_>> {
    socket_pictures_for(i, UiMode::Hd)
}

pub fn socket_pictures_for(i: &ItemView, mode: UiMode) -> Vec<d2r_ui::inventory::SocketPicture<'_>> {
    use super::{HoverField, HoverSocketSlot as S};
    use d2r_ui::inventory::SocketPicture as P;
    match &i.hover.socket_items {
        HoverField::Value(slots) => slots
            .iter()
            .map(|s| match s {
                S::Empty => P::Empty,
                S::Filled(f) => P::Filled(item_icon_for(mode, f.art.as_deref(), f.classic_art.as_deref())),
                S::Unknown => P::Unknown,
            })
            .collect(),
        HoverField::Unknown | HoverField::Absent => Vec::new(),
    }
}

/// The stash panel's borrowed view of a published stash: the server grid, the items at their stash cells
/// (`Location::Bag`), no equipment slots.
pub struct StashParts<'a> {
    size: [u8; 2],
    items: Vec<Item<'a>>,
}

impl<'a> StashParts<'a> {
    pub fn new(view: &'a StashView) -> Self {
        Self::new_for(view, UiMode::Hd)
    }

    pub fn new_for(view: &'a StashView, mode: UiMode) -> Self {
        Self { size: view.size, items: view.items.iter().map(|i| panel_item_for(i, mode)).collect() }
    }

    pub fn inventory(&self) -> Inventory<'_> {
        Inventory { size: self.size, equipment: &[], items: &self.items }
    }
}

#[cfg(test)]
mod stat_spend_replay;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::presentation::tables::sample;
    use crate::presentation::{ItemView, Location};

    #[test]
    fn stash_parts_keep_the_server_grid_and_the_stash_cells() {
        let view = StashView {
            size: [6, 8],
            items: vec![ItemView {
                id: 7,
                label: "Potion".into(),
                size: [1, 1],
                location: Location::Bag { column: 5, row: 7 },
                art: Some("data/hd/global/ui/items/misc/potion/healing_potion.sprite".into()),
                classic_art: None,
                usable: false,
                hover: Default::default(),
            }],
            ..Default::default()
        };
        let parts = StashParts::new(&view);
        let stash = parts.inventory();
        assert_eq!(stash.size, [6, 8]);
        assert!(stash.equipment.is_empty(), "the stash has no body locations");
        assert_eq!(stash.items.len(), 1);
        assert_eq!(stash.items[0].location, Location::Bag { column: 5, row: 7 });
        assert_eq!(stash.items[0].icon, Some("items/misc/potion/healing_potion"));
    }

    fn sorceress() -> Snapshot {
        let mut s = Snapshot::default();
        s.hud.life = Some(30);
        s.hud.max_life = Some(120);
        s.hud.mana = Some(5);
        s.hud.max_mana = Some(0);
        s.hud.left_skill = Some(0);
        s.hud.right_skill = Some(36);
        s.hud.class = Some(1);
        s.hud.character_name = "Sage".into();
        s.hud.attributes.extend([(0, 10), (1, 35), (2, 25), (3, 10), (stat::STAT_POINTS.into(), 5), (stat::LEVEL.into(), 2), (stat::EXPERIENCE.into(), 1000)]);
        s
    }

    #[test]
    fn hud_bar_progress_tracks_local_updates_with_panels_open() {
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{Position, WorldEvent, decode_world};

        let mut world = ClientWorld::new("Sage");
        let position = Position { x: 5646, y: 5524 };
        world.apply(&WorldEvent::PlayerAssigned { id: 9, class: 1, name: b"Sage".to_vec(), position });
        let tables = sample();
        let belt = BeltParts::new(None, &tables);
        let labels = Default::default();
        let bars = |world: &ClientWorld, panels| {
            let snapshot = Snapshot { hud: world.hud.clone(), ..Default::default() };
            let hud = lower_hud(&snapshot, &tables, &belt, &labels, panels);
            assert_eq!((hud.left_panel_open, hud.right_panel_open), (panels.left, panels.right));
            (hud.experience, hud.stamina_fill, hud.stamina.current, hud.experience_points)
        };
        let closed = OpenPanels { left: false, right: false };
        let open = OpenPanels { left: true, right: true };
        let packet = |world: &mut ClientWorld, bytes: &[u8]| {
            for n in 0..bytes.len() {
                assert_eq!(decode_world(&bytes[..n]).unwrap(), None);
            }
            let mut stream = bytes.to_vec();
            stream.push(0x04);
            let (update, size) = decode_world(&stream).unwrap().unwrap();
            assert_eq!(size, bytes.len());
            assert_eq!(decode_world(&stream[size..]).unwrap(), Some((WorldEvent::LoadComplete, 1)));
            world.apply(&update);
        };
        let xp = |world: &mut ClientWorld, total: u32| {
            let mut bytes = vec![0x1c];
            bytes.extend(total.to_le_bytes());
            packet(world, &bytes);
        };
        let stamina = |world: &mut ClientWorld, stamina| {
            world.apply(&WorldEvent::Vitals { life: 10, mana: 10, stamina, position });
        };
        world.apply(&WorldEvent::Attribute { id: stat::LEVEL, raw: 2 });
        packet(&mut world, &[0x1a, 25]);
        assert_eq!(bars(&world, closed), (None, None, None, None), "no absolute XP anchor or stamina values");
        world.apply(&WorldEvent::LoadComplete);
        world.apply(&WorldEvent::Attribute { id: 11, raw: 100 << 8 });
        for (total, current, fraction) in [(500, 0, 0.), (750, 25, 0.25), (1000, 50, 0.5), (1250, 75, 0.75), (1500, 100, 1.)] {
            xp(&mut world, total);
            stamina(&mut world, current);
            let expected = (Some(fraction), Some(fraction), Some(u32::from(current)), Some([total, 1500]));
            assert_eq!(bars(&world, closed), expected);
            assert_eq!(bars(&world, open), expected);
        }
        xp(&mut world, 710);
        packet(&mut world, &[0x1a, 40]);
        stamina(&mut world, 75);
        assert_eq!(bars(&world, open), (Some(0.25), Some(0.75), Some(75), Some([750, 1500])));
        packet(&mut world, &[0x1b, 0xee, 0x02]); // +750 XP, reaching the old level's cap
        world.apply(&WorldEvent::Attribute { id: 10, raw: (20 << 8) + 128 });
        assert_eq!(bars(&world, open), (Some(1.), Some(0.205), Some(20), Some([1500, 1500])));
        world.apply(&WorldEvent::Attribute { id: stat::LEVEL, raw: 3 });
        stamina(&mut world, 70); // newest 0x95 wins over the earlier fixed-point stat
        assert_eq!(bars(&world, open), (Some(0.), Some(0.7), Some(70), Some([1500, 3750])));
        xp(&mut world, 1499);
        assert_eq!(bars(&world, open).0, Some(0.), "below the level start clamps empty");
        xp(&mut world, 4000);
        assert_eq!(bars(&world, open).0, Some(1.), "XP arriving before the level clamps full");
        world.apply(&WorldEvent::Attribute { id: stat::LEVEL, raw: 4 });
        world.apply(&WorldEvent::Attribute { id: 11, raw: 0 });
        // At the fixture's level cap (4), the HUD shows an empty bar and "<total> / 0". Zero maximum stamina has no fill.
        assert_eq!(bars(&world, open), (Some(0.), None, Some(70), Some([4000, 0])), "class cap and zero maximum");
        world.hud.class = Some(2);
        world.apply(&WorldEvent::Attribute { id: stat::LEVEL, raw: 2 });
        assert_eq!(bars(&world, open).0, None, "no experience column for that class in the fixture");
        let zero_span = CharacterSheet { experience: Some(1500), level_bounds: Some([1500, 1500]), ..Default::default() };
        assert_eq!(zero_span.level_progress(), None, "equal thresholds do not give a denominator");
        xp(&mut world, u32::MAX);
        packet(&mut world, &[0x1a, 1]);
        assert_eq!(world.hud.attributes.get(&u16::from(stat::EXPERIENCE)), Some(&u32::MAX), "overflow saturates without dropping stat 13");
    }

    #[test]
    fn lower_hud_takes_the_reported_values_and_the_packet_skill_icons() {
        let (s, t) = (sorceress(), sample());
        let belt = BeltView {
            equipped: Some("lbl".into()),
            items: vec![
                crate::presentation::BeltItemView { id: 3, slot: 1, label: "Potion".into(), art: Some("data/hd/global/ui/items/misc/potion/healing_potion.sprite".into()), classic_art: None },
                crate::presentation::BeltItemView { id: 4, slot: 5, label: "Potion".into(), art: None, classic_art: None },
                crate::presentation::BeltItemView { id: 5, slot: 3, label: "Potion".into(), art: None, classic_art: None },
            ],
            tips: Vec::new(),
        };
        let parts = BeltParts::new(Some(&belt), &t);
        assert_eq!(parts.state().rows(), 2, "sash: 8 boxes");
        assert_eq!(parts.state().item(5).map(|i| i.id), Some(4));
        // The original default belt keys 1-4 (digits are named by themselves, no string needed).
        let labels = belt_labels(&GameKeys::defaults(), &|_| None);
        let hud = lower_hud(&s, &t, &parts, &labels, OpenPanels { left: true, right: false });
        assert_eq!(hud.belt, [None, Some(Icon { sheet: "items/misc/potion/healing_potion", frame: 0 }), None, None]);
        assert_eq!(hud.belt_hotkeys, [None, Some("2"), None, Some("4")]);
        assert_eq!(hud.life.fraction(), Some(0.25));
        assert_eq!(hud.mana.fraction(), None, "a zero maximum is unknown");
        assert_eq!(hud.experience, Some(0.5));
        assert!(hud.left_skill.icon.is_none(), "Attack has no icon in the sample");
        assert_eq!(hud.right_skill.icon, Some(Icon { sheet: "data/hd/global/ui/spells/sorceress/soskillicon.sprite", frame: 2 }));
        assert!(hud.stat_points && !hud.skill_points && hud.left_panel_open && !hud.right_panel_open);
    }

    #[test]
    fn the_skill_tree_takes_the_class_code_and_the_published_ranks() {
        use crate::presentation::SkillsView;
        use std::sync::Arc;
        let t = sample();
        let mut s = Snapshot::default();
        assert!(skill_tree_state(&s, &t).is_none(), "no class: no tree");
        s.hud.class = Some(1);
        s.hud.attributes.insert(stat::SKILL_POINTS.into(), 3);
        let st = skill_tree_state(&s, &t).unwrap();
        assert_eq!((st.class_code, st.class_index, st.remaining, st.requests, st.ranks.len()), ("sor", 1, Some(3), false, 0));
        s.skills = Some(Arc::new(SkillsView { ranks: vec![(36, 1)], remaining: Some(2), requests: true, learnable: vec![36], ..Default::default() }));
        let st = skill_tree_state(&s, &t).unwrap();
        assert_eq!((st.rank(36), st.rank(37), st.remaining, st.requests), (Some(1), None, Some(2), true));
    }

    #[test]
    fn gold_panel_lifecycle_follows_caps_and_stash_reopens() {
        use std::sync::Arc;

        let mut first = sorceress();
        first.max_gold_drop = Some(75);
        first.stash = Some(Arc::new(StashView {
            gold_bank: Some(60), max_withdraw: Some(60), max_deposit: Some(20), opened: 1, ..Default::default()
        }));
        let limits = |s: &Snapshot| [None, Some(GoldTransfer::Withdraw), Some(GoldTransfer::Deposit)].map(|direction| gold_frame(s, direction).max);
        assert_eq!(limits(&first), [Some(75), Some(60), Some(20)]);

        let mut next = first.clone();
        next.max_gold_drop = Some(55);
        if let Some(stash) = &mut next.stash {
            let stash = Arc::make_mut(stash);
            (stash.gold_bank, stash.max_withdraw, stash.max_deposit) = (Some(80), Some(80), Some(0));
        }
        assert_eq!(panel_context_change(&first, &next), PanelContextChange::Unchanged);
        assert_eq!(limits(&next), [Some(55), Some(80), Some(0)]);

        // The window can receive the newer server open directly, with no intermediate closed snapshot.
        Arc::make_mut(next.stash.as_mut().unwrap()).opened = 2;
        assert_eq!(panel_context_change(&first, &next), PanelContextChange::Stash);
        next.stash = None;
        assert_eq!(panel_context_change(&first, &next), PanelContextChange::Stash);
        assert_eq!(limits(&next), [Some(55), None, None]);

        next.hud.character_name = "Other".into();
        assert_eq!(panel_context_change(&first, &next), PanelContextChange::Character);
        assert_eq!(limits(&Snapshot::default()), [None, None, None]);
    }

    #[test]
    fn learned_skill_lifecycle_uses_current_ranks_points_and_requestable_nodes() {
        use crate::presentation::SkillsView;
        use std::sync::Arc;

        let (mut s, tables) = (sorceress(), sample());
        let belt = BeltParts::new(None, &tables);
        let keys = Default::default();
        let has_points = |snapshot: &Snapshot| lower_hud(snapshot, &tables, &belt, &keys, OpenPanels::default()).skill_points;
        s.hud.attributes.insert(stat::SKILL_POINTS.into(), 1);
        assert!(has_points(&s));
        assert!(skill_point_action(&s, 36).is_none());

        s.skills = Some(Arc::new(SkillsView {
            ranks: vec![(36, 1)], remaining: Some(1), requests: true, learnable: vec![36], ..Default::default()
        }));
        assert_eq!(skill_tree_state(&s, &tables).unwrap().rank(36), Some(1));
        assert!(matches!(skill_point_action(&s, 36), Some(Action::AddSkillPoint(36))));
        assert!(skill_point_action(&s, 37).is_none());

        // A request awaiting confirmation disables input without inventing a rank or consuming a point locally.
        Arc::make_mut(s.skills.as_mut().unwrap()).learnable.clear();
        let tree = skill_tree_state(&s, &tables).unwrap();
        assert_eq!((tree.rank(36), tree.remaining, tree.requests), (Some(1), Some(1), false));
        assert!(has_points(&s));
        assert!(skill_point_action(&s, 36).is_none());

        // The current snapshot supplies the reopened panel even if the old HUD stat has not caught up.
        let confirmed = Arc::make_mut(s.skills.as_mut().unwrap());
        confirmed.ranks = vec![(36, 2)];
        confirmed.remaining = Some(0);
        let tree = skill_tree_state(&s, &tables).unwrap();
        assert_eq!((tree.rank(36), tree.remaining, tree.requests), (Some(2), Some(0), false));
        assert!(!has_points(&s));

        let mut next = Snapshot::default();
        assert_eq!(panel_context_change(&s, &next), PanelContextChange::Character);
        assert!(skill_tree_state(&next, &tables).is_none());
        assert!(skill_point_action(&next, 36).is_none());
        next.hud.character_name = "sAgE".into();
        next.hud.class = s.hud.class;
        assert_eq!(panel_context_change(&s, &next), PanelContextChange::Unchanged);
        next.hud.class = None;
        assert_eq!(panel_context_change(&s, &next), PanelContextChange::Character);
    }

    #[test]
    fn connected_picker_rebinds_to_a_new_owner_with_the_same_name_and_class() {
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{Position, WorldEvent};

        let mut world = ClientWorld::new("Sage");
        let event = |id| WorldEvent::PlayerAssigned {
            id, class: 1, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 },
        };
        let snapshot = |world: &ClientWorld| Snapshot { hud: world.hud.clone(), ..Default::default() };
        world.apply(&event(3));
        let first = snapshot(&world);
        world.apply(&event(3));
        assert_eq!(panel_context_change(&first, &snapshot(&world)), PanelContextChange::Unchanged);
        // A new id with the local name is the local corpse.
        world.apply(&event(8));
        assert_eq!(panel_context_change(&first, &snapshot(&world)), PanelContextChange::Unchanged);
        let class_change = WorldEvent::PlayerAssigned { id: 3, class: 2, name: b"Sage".to_vec(), position: Position { x: 180, y: 200 } };
        world.apply(&class_change);
        assert_eq!(panel_context_change(&first, &snapshot(&world)), PanelContextChange::Character);
    }

    #[test]
    fn advanced_stats_keep_only_the_complete_totals_the_installed_wording_states() {
        let t = sample();
        let mut s = Snapshot::default();
        assert!(advanced_stats(&s, &t).is_empty(), "no totals: no rows");
        // the raw attributes alone are not totals (items and states are missing)
        s.hud.attributes.extend([(105, 20)]);
        assert!(advanced_stats(&s, &t).is_empty(), "attributes are not totals");
        // 0 strength and 7 maxhp: character panel values; 31 defense and 39 fire resist: not listed; 99: no installed
        // string; 216: fixed point; 50: no wording.
        s.stat_totals = vec![(0, 10), (7, 30 << 8), (31, 811), (39, 60), (50, 3), (99, 10), (105, 20), (216, 5 << 8)];
        assert_eq!(advanced_stats(&s, &t), [(105, 20)]);
        assert!(advanced_stats(&s, &Tables::default()).is_empty(), "no installed wording: no rows");
    }

    #[test]
    fn installed_native_warlock_tree_and_picker_clicks_preserve_skill_ids() {
        use crate::presentation::{SelectableSkill, SkillHotkey, SkillsView, WeaponSet};
        use crate::skill_requirements::SkillRequirementsTable;
        use d2r_ui::assets::{Assets, Files, GameReader};
        use d2r_ui::playtest_hud::SkillSelect;
        use d2r_ui::skill_tree_panel::{SkillTreeEvent, SkillTreeLayout, SkillTreePanel, page_of_tab};
        use d2r_ui::ui::{Input, Ui, UiState};
        use std::sync::Arc;

        d2r_assets::gamefiles::require();
        let reader = GameReader::new().unwrap();
        let tables = Tables::load(&reader);
        let rules = SkillRequirementsTable::load(|path| reader.read(path)).unwrap();
        let assets = Assets::load(Box::new(reader)).unwrap();
        let layout = SkillTreeLayout::load(&assets).unwrap();
        let mut fonts = d2r_ui::text::Fonts::new(&assets).unwrap();
        let mut ui_state = UiState::default();
        let table = tables.skill_tree().unwrap();
        let native = SkillSession::new(true, d2_gs::d2r::ALL_CAPABILITIES);
        let classic = SkillSession::new(false, 0);
        let mut snapshot = Snapshot::default();
        snapshot.hud.class = Some(7);
        snapshot.hud.attributes.insert(stat::LEVEL.into(), 99);
        let ids: Vec<_> = table.nodes.iter().filter(|n| n.class == "war").map(|n| n.skill_id).collect();
        assert_eq!(ids, (373..=402).collect::<Vec<u16>>());
        let mut view = SkillsView {
            ranks: ids.iter().map(|&id| (id, 1)).collect(),
            effective_ranks: vec![(402, 3)],
            remaining: Some(1),
            requests: true,
            learnable: ids.clone(),
            selectable: ids.iter().map(|&id| SelectableSkill { id, quantity: None, source: None, charge_rank: None }).collect(),
            ..Default::default()
        };
        view.hotkeys[15] = Some(SkillHotkey { skill: 402, source: None, side: Side::Left });
        snapshot.skills = Some(Arc::new(view));
        let mut keys: [Option<String>; 16] = Default::default();
        keys[15] = Some("F8".to_owned());
        assert!(skill_tree_state_for(&snapshot, &tables, classic).is_none());
        assert!(skill_point_action_for(&snapshot, 402, classic).is_none());
        assert!(skill_choices_for(&snapshot, &tables, Side::Right, &keys, classic).is_empty());
        let state = skill_tree_state_for(&snapshot, &tables, native).unwrap();
        assert_eq!((state.class_code, state.class_index), ("war", 7));
        assert_eq!(state.counter(402), Some((3, std::cmp::Ordering::Greater)));
        assert_eq!(state.rank(146), None);
        let icons = assets.sheet(&layout.button_files[state.class_index]).unwrap();
        let input = Input::default();
        let ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
        let origin = SkillTreePanel::origin(&ui, &layout);
        let scale = ui.scale * layout.panel_scale;
        drop(ui);
        let mut tree = SkillTreePanel::default();
        tree.toggle();
        for tab in 0..3 {
            tree.tab = tab;
            let page = page_of_tab(tab).unwrap();
            let key = format!("@SkillCategoryWa{page}");
            assert_eq!(layout.tab_label(state.class_index, tab), Some(key.as_str()));
            assert_eq!(table.page(state.class_code, page).count(), 10);
            for node in table.page(state.class_code, page) {
                let id = node.skill_id;
                let req = rules.get(id).unwrap();
                assert_eq!((req.class, req.in_game, req.points), (Some(7), true, Some(1)));
                assert_eq!((req.req_level, req.max_level), (u16::from(node.req_level), i32::from(node.max_level)));
                assert_eq!(req.req_skills.into_iter().flatten().collect::<Vec<_>>(), node.req_skills);
                let icon = tables.skill(id).unwrap().icon.as_ref().unwrap();
                assert_eq!(icon.frame, node.icon_cel);
                assert!(icon.frame < icons.frames && icon.sheet.ends_with("/waskillicon.sprite"));
                let [x, y] = layout.node_at(node).unwrap();
                let cursor = [origin[0] + (x + icons.frame_w as f32 * 0.5) * scale, origin[1] + (y + icons.h as f32 * 0.5) * scale];
                for down in [true, false] {
                    let input = Input { cursor, down, pressed: down, released: !down, ..Default::default() };
                    let mut ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
                    let event = tree.draw(&mut ui, &layout, table, &state);
                    assert_eq!(tree.hovered(), Some(id));
                    assert_eq!(event, (!down).then_some(SkillTreeEvent::AddSkillPoint { skill_id: id }));
                }
                assert!(matches!(skill_point_action_for(&snapshot, id, native), Some(Action::AddSkillPoint(s)) if s == id));
            }
        }
        for (side, count) in [(Side::Left, 17), (Side::Right, 26)] {
            let choices = skill_choices_for(&snapshot, &tables, side, &keys, native);
            assert_eq!(choices.len(), count);
            for &id in &ids {
                let rule = tables.skill_rule(id).unwrap();
                let offered = choices.iter().find(|c| c.id == id);
                assert_eq!(offered.is_some(), !rule.passive && if side == Side::Left { rule.left } else { rule.right });
                assert_eq!(offered.is_some(), native.allows_hand(Some(&rules), id, side));
                if let Some(choice) = offered {
                    let tab = 3 - tables.skill_page(id).unwrap();
                    assert_eq!(choice.category, ["class1", "class2", "class3"][usize::from(tab)]);
                    assert_eq!(choice.hotkey, (side == Side::Left && id == 402).then_some("F8"));
                }
            }
            let mut picker = SkillSelect { open: Some(side) };
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
            let tiles = picker.tile_rects(&mut ui, &choices);
            drop(ui);
            assert_eq!(tiles.len(), count);
            for ((id, owner), rect) in tiles {
                picker.open = Some(side);
                let cursor = [rect.x + rect.w * 0.5, rect.y + rect.h * 0.5];
                for down in [true, false] {
                    let input = Input { cursor, down, pressed: down, released: !down, ..Default::default() };
                    let mut ui = Ui::new(&assets, &mut fonts, &input, &mut ui_state, 1920, 1080);
                    let result = picker.draw(&mut ui, &choices, None, WeaponSet::One, None);
                    assert_eq!(result.hovered, Some((id, owner)));
                    assert_eq!(result.selected, (!down).then_some((side, id, owner)));
                }
            }
        }
    }

    #[test]
    fn hand_pickers_follow_the_installed_side_and_passive_rules() {
        use crate::presentation::{SelectableSkill, SkillHotkey, SkillsView};
        use std::sync::Arc;
        let t = sample();
        let mut s = Snapshot::default();
        let mut keys: [Option<String>; 16] = Default::default();
        assert!(skill_choices(&s, &t, Side::Right, &keys).is_empty(), "no skills published: nothing offered");
        s.hud.class = Some(1);
        let own = |id| SelectableSkill { id, quantity: None, source: None, charge_rank: None };
        s.skills = Some(Arc::new(SkillsView {
            selectable: vec![
                own(0),  // no installed icon in the sample: not offered
                own(36), // left and right
                own(37), // passive: never
                own(54), // right only
                SelectableSkill { id: 217, quantity: Some(5), source: None, charge_rank: None },
                SelectableSkill { id: 36, quantity: Some(9), source: Some(0x1234), charge_rank: Some(3) },
                SelectableSkill { id: 36, quantity: Some(6), source: Some(0x1235), charge_rank: Some(2) },
                own(99), // not in the tables
            ],
            ..Default::default()
        }));
        fn ids<'a>(choices: &[Choice<'a>]) -> Vec<(u16, Option<u32>, &'a str, Option<u32>)> {
            choices.iter().map(|c| (c.id, c.source, c.category, c.quantity)).collect()
        }
        let left = skill_choices(&s, &t, Side::Left, &keys);
        assert_eq!(ids(&left), [(36, None, "class3", None), (36, Some(0x1234), "charged", Some(9)), (36, Some(0x1235), "charged", Some(6))]);
        let right = skill_choices(&s, &t, Side::Right, &keys);
        assert_eq!(ids(&right), [
            (36, None, "class3", None), (54, None, "class2", None), (217, None, "scroll", Some(5)),
            (36, Some(0x1234), "charged", Some(9)), (36, Some(0x1235), "charged", Some(6)),
        ]);
        assert!(right.iter().all(|c| c.hotkey.is_none()), "no slot assigned: no label");
        let belt = BeltParts::new(None, &t);
        s.hud.right_skill = Some(36);
        s.hud.right_skill_source = Some(0x1235);
        let belt_labels = Default::default();
        assert_eq!(lower_hud(&s, &t, &belt, &belt_labels, OpenPanels::default()).right_skill.quantity, Some(6));

        // Authored hotkey slots include both hands, a charged owner and a slot without a corresponding tile.
        let slot = |skill, side, source| Some(SkillHotkey { skill, side, source });
        let view = Arc::make_mut(s.skills.as_mut().unwrap());
        view.hotkeys[0] = slot(36, Side::Right, None);
        view.hotkeys[1] = slot(36, Side::Left, None);
        view.hotkeys[2] = slot(54, Side::Right, Some(0x1234));
        view.hotkeys[3] = slot(54, Side::Right, None);
        view.hotkeys[4] = slot(217, Side::Right, None);
        for (i, k) in ["F1", "F2", "F3"].into_iter().enumerate() {
            keys[i] = Some(k.into());
        }
        keys[4] = Some("F5".into());
        keys[5] = Some("F6".into());
        view.hotkeys[5] = slot(36, Side::Right, Some(0x1235));
        let left = skill_choices(&s, &t, Side::Left, &keys);
        let right = skill_choices(&s, &t, Side::Right, &keys);
        assert_eq!(left.iter().map(|c| c.hotkey).collect::<Vec<_>>(), [Some("F2"), None, None]);
        assert_eq!(right.iter().map(|c| c.hotkey).collect::<Vec<_>>(), [Some("F1"), None, Some("F5"), None, Some("F6")]);
        let defaults = skill_key_labels(&GameKeys::defaults(), &|_| None);
        assert!(defaults[..8].iter().all(Option::is_some) && defaults[8..].iter().all(Option::is_none), "F1-F8 bound, Skill 9-16 unbound");
    }

    #[test]
    fn the_monster_title_needs_a_name_and_keeps_the_rank() {
        use crate::presentation::TargetRank;
        let mut t = TargetView { name: "Fallen".into(), life: 1.5, rank: TargetRank::Champion, corpse: false, descriptor: None, immunity_masks: [0, 0, 1] };
        let m = monster_target(Some(&t)).unwrap();
        assert_eq!((m.name, m.life, m.rank, m.unique_line), ("Fallen", 1.0, TargetRank::Champion, None));
        let m_imm = monster_target_with_additional(Some(&t), Some("ÿc1Immune to Fire")).unwrap();
        assert_eq!(m_imm.additional, Some("ÿc1Immune to Fire"));
        // The descriptor is the widget's Unique line; a blank one draws nothing.
        t.descriptor = Some("Demon Extra Fast".into());
        assert_eq!(monster_target(Some(&t)).unwrap().unique_line, Some("Demon Extra Fast"));
        t.descriptor = Some(" ".into());
        assert_eq!(monster_target(Some(&t)).unwrap().unique_line, None);
        t.name = "  ".into();
        assert!(monster_target(Some(&t)).is_none() && monster_target(None).is_none());
        // ZIP 46 (#66): corpses never carry "Minion" / rank / modifier descriptor / immunity lines.
        let corpse = TargetView { name: "Fallen".into(), life: 0.0, rank: TargetRank::Minion, corpse: true, descriptor: Some("Minion".into()), immunity_masks: [0, 0, 1] };
        let cm = monster_target_with_additional(Some(&corpse), Some("ÿc1Immune to Fire")).unwrap();
        assert_eq!((cm.name, cm.rank, cm.unique_line, cm.additional, cm.corpse), ("Fallen", TargetRank::Normal, None, None, true));
    }

    #[test]
    fn character_sheet_maps_the_raw_attributes_and_leaves_the_rest_blank() {
        let (s, t) = (sorceress(), sample());
        let skills = skill_labels(&s, &t);
        let c = character_sheet(&s, &t, &skills);
        assert_eq!((c.name, c.class_name, c.level, c.stat_points), (Some("Sage"), Some("Sorceress"), Some(2), Some(5)));
        assert_eq!(c.attributes, [Some(10), Some(25), Some(10), Some(35)], "str, dex, vit, energy");
        assert_eq!(c.attribute_totals, [None; 4]);
        let mut with_totals = s.clone();
        with_totals.stat_totals = vec![(0, 10), (2, 61), (3, -1), (31, 268)];
        let paired = character_sheet(&with_totals, &t, &skills);
        assert_eq!(paired.attributes, c.attributes);
        assert_eq!(paired.attribute_totals, [Some(10), Some(61), None, None]);
        assert_eq!((c.level_bounds, c.life, c.defense), (Some([500, 1500]), [Some(30), Some(120)], None), "no defense total: blank");
        let mut d = sorceress();
        d.defense_total = Some(268);
        let d_skills = skill_labels(&d, &t);
        assert_eq!(character_sheet(&d, &t, &d_skills).defense, Some(268), "the complete defense total as sent");
        assert_eq!((c.left.rating, c.right.rating), (Measured::Missing, Measured::Missing), "no attack ratings: blank");
        d.attack_ratings = [Some(289), None];
        let r = character_sheet(&d, &t, &d_skills);
        assert_eq!((r.left.rating, r.right.rating), (Measured::One(289), Measured::Missing), "known left, unknown right");
        assert_eq!((c.left.damage, c.right.damage), (Measured::Missing, Measured::Missing), "no damage ranges: blank");
        d.attack_damages = [Some([10, 63]), None];
        let r = character_sheet(&d, &t, &d_skills);
        assert_eq!((r.left.damage, r.right.damage), (Measured::One([10, 63]), Measured::Missing), "complete left range only");
        assert_eq!((c.left.skill, c.right.skill), (Some("Attack"), Some("Fire Bolt")));
        let (blank, no_skills) = (Snapshot::default(), (None, None));
        assert_eq!(character_sheet(&blank, &t, &no_skills), CharacterSheet::default());
        let mut zero_pts = with_totals.clone();
        zero_pts.hud.attributes.remove(&u16::from(stat::STAT_POINTS));
        assert_eq!(character_sheet(&zero_pts, &t, &skills).stat_points, Some(0));
    }

    #[test]
    fn character_sheet_unassigned_hands_use_blank_captions_without_hiding_unknown_skills() {
        let t = sample();
        let mut s = Snapshot::default();
        let unassigned = Some(u16::MAX);
        for (left, right, expected) in [
            (unassigned, unassigned, (None, None)),
            (Some(0), unassigned, (Some("Attack"), None)),
            (unassigned, Some(36), (None, Some("Fire Bolt"))),
            (Some(u16::MAX - 1), None, (Some("Skill 65534"), None)),
        ] {
            (s.hud.left_skill, s.hud.right_skill) = (left, right);
            let labels = skill_labels(&s, &t);
            let sheet = character_sheet(&s, &t, &labels);
            assert_eq!((sheet.left.skill, sheet.right.skill), expected, "left {left:?}, right {right:?}");
        }
    }

    #[test]
    fn character_sheet_hands_use_the_installed_caption_and_the_descatt_gate() {
        // Installed skills.txt / skilldesc.txt rows (host 3.3.93847); the skills.json texts are authored.
        let skills_txt = "skill\t*Id\tskilldesc\nAttack\t0\tattack\nFire Bolt\t36\tfire bolt\n";
        let skilldesc_txt = "skilldesc\tdescdam\tdescatt\tstr name\tstr alt\nattack\t1\t2\tskillname0\tskillan0\nfire bolt\t5\t\tskillname36\tskillan36\n";
        let strings = std::collections::HashMap::from([("skillan0".to_owned(), "Alt Attack".to_owned()), ("skillan36".to_owned(), "Alt Fire Bolt".to_owned())]);
        let t = sample().with_attack(skills_txt, skilldesc_txt, &strings);
        let mut s = sorceress();
        s.attack_ratings = [Some(120), Some(99)];
        let skills = skill_labels(&s, &t);
        assert_eq!(skills, (Some("Alt Attack".to_owned()), Some("Alt Fire Bolt".to_owned())), "str alt captions");
        let c = character_sheet(&s, &t, &skills);
        assert_eq!((c.left.skill, c.left.damage_row, c.left.rating_row, c.left.rating), (Some("Alt Attack"), Some(true), Some(true), Measured::One(120)));
        // Fire Bolt: descdam 5 draws a damage row, descatt 0 hides the rating value (the panel hides the box).
        assert_eq!((c.right.damage_row, c.right.rating_row), (Some(true), Some(false)), "spell: no rating row");
        // Without the strings the caption falls back to the skill name; without a skilldesc row the gates stay unknown.
        let bare = sample().with_attack(skills_txt, skilldesc_txt, &std::collections::HashMap::new());
        assert_eq!(skill_labels(&s, &bare), (Some("Attack".to_owned()), Some("Fire Bolt".to_owned())));
        let bare_tables = sample();
        let plain = character_sheet(&s, &bare_tables, &skills);
        assert_eq!((plain.left.rating_row, plain.right.damage_row), (None, None));
    }

    #[test]
    fn character_sheet_resistances_come_only_from_explicit_totals() {
        use d2r_ui::character_panel::resistance::ResistanceTotal;
        let (mut s, t) = (sorceress(), sample());
        let skills = skill_labels(&s, &t);
        // Base attributes 39..46 (0x1D..0x1F) are not totals: no box is filled from them.
        s.hud.attributes.extend([(39, 30), (40, 5), (41, 30), (43, 30), (45, 30)]);
        (s.difficulty, s.expansion) = (Some(2), Some(true));
        assert_eq!(character_sheet(&s, &t, &skills).resistances, [None; 4], "missing totals stay blank");
        let total = |resist, max_bonus| ResistanceTotal { resist: Some(resist), max_bonus: Some(max_bonus) };
        // fire, cold, lightning, poison
        s.resistance_totals = [total(130, 5), total(200, 5), total(0, 0), ResistanceTotal { resist: Some(60), max_bonus: None }];
        assert_eq!(character_sheet(&s, &t, &skills).resistances, [Some(30), Some(80), Some(-100), Some(-40)], "Hell, Expansion");
        s.expansion = Some(false);
        assert_eq!(character_sheet(&s, &t, &skills).resistances, [Some(80), Some(80), Some(-50), None], "Hell, Classic: 10 > 0 needs the cap");
        s.difficulty = Some(0);
        assert_eq!(character_sheet(&s, &t, &skills).resistances, [Some(80), Some(80), Some(0), None], "Normal, Classic");
        // unconfirmed flags or unread rules: blank
        s.difficulty = None;
        assert_eq!(character_sheet(&s, &t, &skills).resistances, [None; 4]);
        (s.difficulty, s.expansion) = (Some(2), None);
        assert_eq!(character_sheet(&s, &t, &skills).resistances, [None; 4]);
        s.expansion = Some(true);
        assert_eq!(character_sheet(&s, &Tables::default(), &skills).resistances, [None; 4]);
    }

    #[test]
    fn character_sheet_physical_and_magic_resistance_need_complete_stat_totals() {
        let (mut s, t) = (sorceress(), sample());
        let skills = skill_labels(&s, &t);
        assert_eq!(character_sheet(&s, &t, &skills).damage_resists, [None; 3], "no totals yet: the rows stay blank");
        // stat 36 / 37 / 38; a complete list leaves a missing stat at zero
        s.stat_totals = vec![(0, 30), (36, 20), (37, 60)];
        assert_eq!(character_sheet(&s, &t, &skills).damage_resists, [Some(20), Some(60), Some(0)]);
        s.stat_totals = vec![(0, 30), (38, 10)];
        assert_eq!(character_sheet(&s, &t, &skills).damage_resists, [Some(0), Some(0), Some(10)]);
        s.stat_totals.clear();
        assert_eq!(character_sheet(&s, &t, &skills).damage_resists, [None; 3], "an emptied list is unknown again");
    }

    #[test]
    fn items_carry_their_picture_and_use_flag_and_the_body_slots_are_the_layouts() {
        let parts = InventoryParts::new(None);
        let inv = parts.inventory();
        assert_eq!((inv.size, inv.equipment.len(), inv.items.len()), (DEFAULT_BAG, 10, 0));
        let item = |id, art: Option<&str>| ItemView {
            id,
            label: "Cap".into(),
            size: [2, 2],
            location: Location::Equipment(1),
            art: art.map(Into::into),
            classic_art: None,
            usable: id == 10,
            hover: Default::default(),
        };
        let view = InventoryView {
            size: [10, 4],
            items: vec![
                item(7, Some("data/hd/global/ui/items/armor/helmet/cap.sprite")),
                item(8, Some("items/armor/helmet/cap")),
                item(9, Some("data/global/items/invcap.dc6")),
                item(10, None),
            ],
        };
        let parts = InventoryParts::new(Some(&view));
        let icons: Vec<_> = parts.inventory().items.iter().map(|i| i.icon).collect();
        assert_eq!(icons, [Some("items/armor/helmet/cap"), Some("items/armor/helmet/cap"), None, None]);
        assert!(parts.usable(10) && !parts.usable(7) && !parts.usable(99));
    }

    #[test]
    fn socket_pictures_keep_unknown_fillers_and_take_the_bag_picture_rule() {
        use crate::presentation::{HoverField, HoverSocketItem, HoverSocketSlot};
        use d2r_ui::inventory::SocketPicture as P;
        let filled = |art: Option<&str>| HoverSocketSlot::Filled(HoverSocketItem { id: 3, label: "Chipped Ruby".into(), art: art.map(Into::into), classic_art: None });
        let mut item = ItemView {
            id: 7,
            label: "Cap".into(),
            size: [2, 2],
            location: Location::Bag { column: 0, row: 0 },
            art: None,
            classic_art: None,
            usable: false,
            hover: Default::default(),
        };
        item.hover.socket_items = HoverField::Value(vec![
            filled(Some("data/hd/global/ui/items/misc/gem/chipped_ruby.sprite")),
            filled(None),
            HoverSocketSlot::Unknown,
            HoverSocketSlot::Empty,
        ]);
        assert_eq!(socket_pictures(&item), [P::Filled(Some("items/misc/gem/chipped_ruby")), P::Filled(None), P::Unknown, P::Empty]);
        item.hover.socket_items = HoverField::Unknown;
        assert!(socket_pictures(&item).is_empty(), "unknown socket list: no pictures");
        item.hover.socket_items = HoverField::Absent;
        assert!(socket_pictures(&item).is_empty());
    }

    #[test]
    fn lower_hud_reflects_confirmed_local_player_poison_state() {
        let mut s = sorceress();
        let t = sample();
        let belt = BeltParts::new(None, &t);
        let keys = [None, None, None, None];
        // No wire / no hero id -> not poisoned.
        assert!(!lower_hud(&s, &t, &belt, &keys, OpenPanels::default()).poisoned);
        s.world_hero = Some(crate::connected_movement::ConfirmedHero {
            local_reassign: 0,
            player: 42,
            class: 1,
            world: crate::world_feed::WorldIdentity { act: 0, area: 3, seed: 1 },
            position: d2_gs::d2gs::Position { x: 100, y: 100 },
        });
        let mut wire = crate::wire::WireView::default();
        // Poison on a monster or another player does not tint the local player's life globe.
        wire.unit_states.push(((1, 42), vec![STATE_POISON]));
        wire.unit_states.push(((0, 99), vec![STATE_POISON]));
        wire.unit_states.push(((0, 42), vec![11])); // cold only
        s.wire = Some(std::sync::Arc::new(wire.clone()));
        assert!(!lower_hud(&s, &t, &belt, &keys, OpenPanels::default()).poisoned);
        // Confirmed state 2 on the local player switches the life globe to poison green.
        wire.unit_states.push(((0, 42), vec![STATE_POISON]));
        s.wire = Some(std::sync::Arc::new(wire.clone()));
        assert!(lower_hud(&s, &t, &belt, &keys, OpenPanels::default()).poisoned);
        // Clearing state 2 returns the life globe to red immediately.
        wire.unit_states.retain(|((k, id), st)| !(*k == 0 && *id == 42 && st.contains(&STATE_POISON)));
        s.wire = Some(std::sync::Arc::new(wire));
        assert!(!lower_hud(&s, &t, &belt, &keys, OpenPanels::default()).poisoned);
    }

    #[test]
    fn exp_bar_and_sheet_track_level1_and_live_kill_packets() {
        use crate::world::ClientWorld;
        use d2_gs::d2gs::decode_world;

        let tables = super::super::tables::sample();
        let belt = BeltParts::new(None, &tables);
        let keys = [None, None, None, None];

        // Level 1 Sorceress joins with stat 12 = 1 and omitted stat 13 (0 XP on 1.14d).
        let mut world = ClientWorld::new("NewSorc".into());
        world.player_id = Some(7);
        world.hud.class = Some(1);
        world.apply(&d2_gs::d2gs::WorldEvent::Attribute { id: stat::LEVEL, raw: 1 });

        let snap = |w: &ClientWorld| Snapshot { hud: w.hud.clone(), ..Default::default() };
        let s0 = snap(&world);
        let hud0 = lower_hud(&s0, &tables, &belt, &keys, OpenPanels::default());
        let sh0 = character_sheet(&s0, &tables, &(None, None));
        assert_eq!(sh0.experience, Some(0));
        assert_eq!(sh0.level_bounds, Some([0, 500]));
        assert_eq!(hud0.experience, Some(0.0));
        assert_eq!(hud0.experience_points, Some([0, 500]));

        // S2C 0x1A AddExperienceByte (+50 XP from Fallen kill).
        let (ev1a, len1a) = decode_world(&[0x1A, 50]).unwrap().unwrap();
        assert_eq!(len1a, 2);
        world.apply(&ev1a);
        let s1 = snap(&world);
        let hud1 = lower_hud(&s1, &tables, &belt, &keys, OpenPanels::default());
        let sh1 = character_sheet(&s1, &tables, &(None, None));
        assert_eq!(sh1.experience, Some(50));
        assert_eq!(hud1.experience, Some(0.1));
        assert_eq!(hud1.experience_points, Some([50, 500]));

        // S2C 0x1B AddExperienceWord (+450 XP -> 500) + Level 2 stat update.
        let (ev1b, len1b) = decode_world(&[0x1B, 0xC2, 0x01]).unwrap().unwrap();
        assert_eq!(len1b, 3);
        world.apply(&ev1b);
        world.apply(&d2_gs::d2gs::WorldEvent::Attribute { id: stat::LEVEL, raw: 2 });
        let s2 = snap(&world);
        let hud2 = lower_hud(&s2, &tables, &belt, &keys, OpenPanels::default());
        let sh2 = character_sheet(&s2, &tables, &(None, None));
        assert_eq!(sh2.experience, Some(500));
        assert_eq!(sh2.level_bounds, Some([500, 1500]));
        assert_eq!(hud2.experience, Some(0.0));
        assert_eq!(hud2.experience_points, Some([500, 1500]));

        // S2C 0x1C SetExperienceDword (1000 XP -> 50% through Level 2).
        let (ev1c, len1c) = decode_world(&[0x1C, 0xE8, 0x03, 0x00, 0x00]).unwrap().unwrap();
        assert_eq!(len1c, 5);
        world.apply(&ev1c);
        let s3 = snap(&world);
        let hud3 = lower_hud(&s3, &tables, &belt, &keys, OpenPanels::default());
        let sh3 = character_sheet(&s3, &tables, &(None, None));
        assert_eq!(sh3.experience, Some(1000));
        assert_eq!(hud3.experience, Some(0.5));
        assert_eq!(hud3.experience_points, Some([1000, 1500]));

        // At the sample's level cap (4), the HUD bar is empty and the character panel bar is full.
        world.apply(&d2_gs::d2gs::WorldEvent::Attribute { id: stat::LEVEL, raw: 4 });
        let (ev_max, _) = decode_world(&[0x1C, 0xA6, 0x0E, 0x00, 0x00]).unwrap().unwrap();
        world.apply(&ev_max);
        let s4 = snap(&world);
        let hud4 = lower_hud(&s4, &tables, &belt, &keys, OpenPanels::default());
        let sh4 = character_sheet(&s4, &tables, &(None, None));
        assert_eq!((sh4.experience, sh4.level_bounds, sh4.max_level), (Some(3750), None, true));
        assert_eq!((hud4.experience, hud4.experience_points), (Some(0.), Some([3750, 0])));
        assert_eq!(sh4.level_progress(), Some(1.));
    }

    #[test]
    fn skill_tree_defaults_omitted_remaining_to_zero_and_dims_unskilled() {
        use std::sync::Arc;
        use crate::presentation::SkillsView;
        use d2r_ui::skill_tree_panel::{TreeNode, Unavailable};

        let tables = super::super::tables::sample();
        let mut s = Snapshot::default();
        s.hud.class = Some(1);
        s.hud.attributes.insert(stat::LEVEL.into(), 5);
        // Skill list arrived, stat 5 omitted (0 unspent skill points).
        s.skills = Some(Arc::new(SkillsView {
            ranks: vec![(36, 1)],
            effective_ranks: vec![(36, 1)],
            remaining: None,
            requests: true,
            learnable: vec![],
            ..Default::default()
        }));
        let st = skill_tree_state(&s, &tables).unwrap();
        assert_eq!(st.remaining, Some(0));
        let owned = TreeNode { skill_id: 36, name: "Fire Bolt".into(), class: "sor".into(), page: 1, row: 1, column: 2, icon_cel: 2, req_level: 1, max_level: 20, req_skills: vec![] };
        let unskilled = TreeNode { skill_id: 37, name: "Warmth".into(), class: "sor".into(), page: 1, row: 1, column: 3, icon_cel: 3, req_level: 1, max_level: 20, req_skills: vec![] };
        assert_eq!(st.unavailable(&owned), None);
        assert_eq!(st.unavailable(&unskilled), Some(Unavailable::NotOwned));
    }

    #[test]
    fn confirmed_server_poison_state_tints_lower_hud_life_orb() {
        use std::sync::Arc;
        let tables = super::super::tables::sample();
        let belt = BeltParts::new(None, &tables);
        let keys = [None, None, None, None];
        let mut s = Snapshot::default();
        s.party = Some(Arc::new(crate::party_feed::PartyView {
            revision: 1,
            local: 42,
            local_party: None,
            members: Vec::new(),
            hardcore: None,
        }));

        // No wire states -> not poisoned
        assert!(!lower_hud(&s, &tables, &belt, &keys, OpenPanels::default()).poisoned);

        // Monster or another player poisoned -> local player NOT poisoned
        let mut wire = crate::wire::WireView::default();
        wire.unit_states.push(((1, 42), vec![2]));
        wire.unit_states.push(((0, 99), vec![2]));
        s.wire = Some(Arc::new(wire));
        assert!(!lower_hud(&s, &tables, &belt, &keys, OpenPanels::default()).poisoned);

        // Local player (unit_type=0, guid=42) has confirmed server State 2 (Poison) -> poisoned = true
        let mut wire2 = crate::wire::WireView::default();
        wire2.unit_states.push(((0, 42), vec![2]));
        s.wire = Some(Arc::new(wire2));
        assert!(lower_hud(&s, &tables, &belt, &keys, OpenPanels::default()).poisoned);

        // State 2 cleared -> poisoned = false
        let mut wire3 = crate::wire::WireView::default();
        wire3.unit_states.push(((0, 42), vec![10]));
        s.wire = Some(Arc::new(wire3));
        assert!(!lower_hud(&s, &tables, &belt, &keys, OpenPanels::default()).poisoned);
    }

    #[test]
    fn potion_pending_fill_stacks_reconciles_with_vitals18_and_clears_on_expiry_or_death() {
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::d2gs_messages::{s2c, ServerMessage};
        use d2_items::items::{BodyLoc, ItemAction, ItemBase, ItemBits, ItemCode, ItemFlags, ItemLocation, ItemMode, ItemOwner, ItemPacket};

        let tables = sample();
        let belt = BeltParts::new(None, &tables);
        let keys = Default::default();
        let pos = Position { x: 5100, y: 5100 };

        // Sorceress (class 1): HealthPotionPercent = 100%, ManaPotionPercent = 200%.
        let mut world = ClientWorld::new("Aria");
        world.apply(&WorldEvent::PlayerAssigned { id: 7, class: 1, name: b"Aria".to_vec(), position: pos });
        world.apply(&WorldEvent::Attribute { id: 7, raw: 1000 << 8 }); // max_life = 1000
        world.apply(&WorldEvent::Attribute { id: 9, raw: 500 << 8 });  // max_mana = 500
        world.apply(&WorldEvent::Vitals { life: 200, mana: 0, stamina: 100, position: pos });

        let hud_of = |w: &ClientWorld| {
            let s = Snapshot { hud: w.hud.clone(), ..Default::default() };
            lower_hud(&s, &tables, &belt, &keys, OpenPanels::default())
        };
        assert_eq!((hud_of(&world).life_preview, hud_of(&world).mana_preview), (None, None));

        let belt_drink = |id: u32, code: [u8; 4]| {
            WorldEvent::Item(ItemPacket {
                opcode: d2_items::items::ITEM_OWNED,
                action: ItemAction::RemoveFromBelt,
                length: 0,
                component: 0,
                item_id: id,
                owner: Some(ItemOwner { unit_type: 0, unit_id: 7 }),
                item: ItemBits {
                    flags: Some(ItemFlags(ItemFlags::REMOVED_FROM_CONTAINER)),
                    mode: Some(ItemMode::InBelt),
                    location: Some(ItemLocation::Stored { body_loc: BodyLoc::None, x: 0, y: 0, page: None }),
                    base: Some(ItemBase::Code(ItemCode(code))),
                    ..Default::default()
                },
            })
        };

        // 1st Super Healing Potion (hp5 = 320 * 100% = 320): 200 -> 520 / 1000 = 0.52.
        world.apply(&belt_drink(101, *b"hp5 "));
        let h1 = hud_of(&world);
        assert!(h1.life_preview.is_some_and(|p| (p - 0.52).abs() < 1e-4), "{:?}", h1.life_preview);

        // 2nd Super Healing Potion stacks: 520 -> 840 / 1000 = 0.84.
        world.apply(&belt_drink(102, *b"hp5 "));
        let h2 = hud_of(&world);
        assert!(h2.life_preview.is_some_and(|p| (p - 0.84).abs() < 1e-4), "{:?}", h2.life_preview);

        // Mana potion at 0 mana (mp4 = 150 * 200% = 300): 0 -> 300 / 500 = 0.60.
        world.apply(&belt_drink(103, *b"mp4 "));
        let h3 = hud_of(&world);
        assert!(h3.mana_preview.is_some_and(|p| (p - 0.60).abs() < 1e-4), "{:?}", h3.mana_preview);

        // Authoritative 0x18 reconciles provisional estimates (e.g. Vitality crit raised life cap to 90%).
        let v18 = |life, mana, potion_life, potion_mana| {
            WorldEvent::Message(ServerMessage::VitalsPrediction(s2c::VitalsPrediction {
                life,
                mana,
                stamina: 100,
                potion_life,
                potion_mana,
                x: pos.x,
                y: pos.y,
                offset_x: 0,
                offset_y: 0,
                padding: 0,
            }))
        };
        world.apply(&v18(250, 50, 90, 70));
        let h4 = hud_of(&world);
        assert!(h4.life_preview.is_some_and(|p| (p - 0.90).abs() < 1e-4));
        assert!(h4.mana_preview.is_some_and(|p| (p - 0.70).abs() < 1e-4));

        // 0x95 ticks life/mana up while preserving the 0x18 target band; once solid catches up, preview hides.
        world.apply(&WorldEvent::Vitals { life: 600, mana: 350, stamina: 100, position: pos });
        let h5 = hud_of(&world);
        assert!(h5.life_preview.is_some_and(|p| (p - 0.90).abs() < 1e-4));
        assert_eq!(h5.mana_preview, None, "mana caught up to 70%");

        // 0xA9 StateClear for healthpot (100) clears life preview immediately.
        let mut clear_hp = vec![0xA9, 0];
        clear_hp.extend_from_slice(&7u32.to_le_bytes());
        clear_hp.push(100);
        world.apply(&WorldEvent::UnitState(clear_hp));
        assert_eq!(hud_of(&world).life_preview, None);

        // Death (life == 0) clears active life preview.
        world.apply(&v18(300, 100, 80, 50));
        assert!(hud_of(&world).life_preview.is_some());
        world.apply(&WorldEvent::Vitals { life: 0, mana: 100, stamina: 100, position: pos });
        assert_eq!(hud_of(&world).life_preview, None);
    }

    /// The two HUD bars from the 1.14d server's own message writers (`d2gs_send`) through the client decoder, with
    /// the installed experience.txt thresholds: kill gains, the level-up boundary, the absolute 0x1C total, level 98
    /// to the maximum level, and the stamina drain (0x96) and recovery (0x95) between them. Each bar moves only with
    /// its own messages.
    #[test]
    fn installed_hud_bars_follow_the_servers_experience_and_stamina_messages() {
        use crate::world::ClientWorld;
        use d2_gs::d2gs::{Position, WorldEvent, decode_world};
        use d2_gs::d2gs_send;

        let reader = d2r_ui::assets::GameReader::new().expect("installed game files (D2R_GAME_FILES)");
        let tables = Tables::load(&reader);
        assert_eq!(tables.level_bounds(1, 1), Some([0, 500]), "installed experience.txt, Sorceress column");
        assert_eq!(tables.level_bounds(1, 2), Some([500, 1500]));
        let [start98, next98] = tables.level_bounds(1, 98).expect("installed level 98 row");
        assert_eq!(next98, 3_520_485_254);
        assert!(tables.at_max_level(1, 99) && !tables.at_max_level(1, 98));
        let belt = BeltParts::new(None, &tables);
        let keys = [None, None, None, None];
        let position = Position { x: 5646, y: 5524 };
        let mut world = ClientWorld::new("Sage");
        world.apply(&WorldEvent::PlayerAssigned { id: 7, class: 1, name: b"Sage".to_vec(), position });
        let wire = |world: &mut ClientWorld, bytes: Vec<u8>| {
            let (event, len) = decode_world(&bytes).unwrap().expect("one whole frame");
            assert_eq!(len, bytes.len(), "{bytes:02x?}");
            world.apply(&event);
        };
        let stat = |world: &mut ClientWorld, id: u16, value: u32| wire(world, d2gs_send::set_attribute(id, value).unwrap());
        let bars = |world: &ClientWorld| {
            let snapshot = Snapshot { hud: world.hud.clone(), ..Default::default() };
            let hud = lower_hud(&snapshot, &tables, &belt, &keys, OpenPanels::default());
            (hud.experience, hud.experience_points, hud.stamina_fill, hud.stamina.current)
        };
        let close = |got: Option<f32>, want: f32| got.is_some_and(|g| (g - want).abs() < 1e-6);

        // Join: level 1, stat 13 omitted at 0, stamina 84 of 84 (8.8 fixed point).
        stat(&mut world, stat::LEVEL as u16, 1);
        stat(&mut world, 11, 84 << 8);
        stat(&mut world, 10, 84 << 8);
        assert_eq!(bars(&world), (Some(0.), Some([0, 500]), Some(1.), Some(84)));

        // A kill (0x1A) moves only the experience bar; running (0x96) moves only the stamina bar.
        wire(&mut world, d2gs_send::experience(250, 0));
        assert_eq!(bars(&world), (Some(0.5), Some([250, 500]), Some(1.), Some(84)));
        wire(&mut world, d2gs_send::vitals_small(21, position.x, position.y, 0, 0));
        assert_eq!(bars(&world), (Some(0.5), Some([250, 500]), Some(0.25), Some(21)));
        wire(&mut world, d2gs_send::vitals_small(0, position.x, position.y, 0, 0));
        assert_eq!(bars(&world), (Some(0.5), Some([250, 500]), Some(0.), Some(0)));

        // The level-up boundary: the gain that reaches 500 fills the bar until the level stat arrives, then level 2
        // starts empty over [500, 1500]. Recovery (0x95) refills stamina without touching experience.
        wire(&mut world, d2gs_send::experience(500, 250));
        assert_eq!(bars(&world).0, Some(1.));
        stat(&mut world, stat::LEVEL as u16, 2);
        assert_eq!(bars(&world), (Some(0.), Some([500, 1500]), Some(0.), Some(0)));
        wire(&mut world, d2gs_send::vitals_medium(50, 20, 63, position.x, position.y, 0, 0));
        assert_eq!(bars(&world), (Some(0.), Some([500, 1500]), Some(0.75), Some(63)));
        wire(&mut world, d2gs_send::experience(1000, 500)); // 0x1B word gain
        assert_eq!(bars(&world), (Some(0.5), Some([1000, 1500]), Some(0.75), Some(63)));

        // A gain above a word: 0x1C with the absolute total; the level stat follows.
        let total = start98 + (next98 - start98) / 4;
        wire(&mut world, d2gs_send::experience(total, 1000));
        stat(&mut world, stat::LEVEL as u16, 98);
        let (xp, points, stamina, _) = bars(&world);
        assert!(close(xp, ((total - start98) as f64 / (next98 - start98) as f64) as f32), "{xp:?}");
        assert_eq!((points, stamina), (Some([total, next98]), Some(0.75)));

        // Level 99, the class maximum: an empty HUD bar over "<total> / 0"; stamina still moves on its own.
        wire(&mut world, d2gs_send::experience(next98, total));
        stat(&mut world, stat::LEVEL as u16, 99);
        assert_eq!(bars(&world), (Some(0.), Some([next98, 0]), Some(0.75), Some(63)));
        wire(&mut world, d2gs_send::vitals_small(84, position.x, position.y, 0, 0));
        assert_eq!(bars(&world), (Some(0.), Some([next98, 0]), Some(1.), Some(84)));
    }

    /// The bottom HUD experience bar and the Character screen bar with the installed experience.txt: a fresh level 1
    /// character starts both empty, level 98 fills both by its progress, and at level 99 (MaxLvl) the HUD bar is
    /// empty under "<total> / 0" while the Character screen bar is full. The
    /// HUD fill then goes through the installed lower-HUD draw, which leaves the empty track without a fill quad.
    #[test]
    fn installed_level_99_empties_the_hud_experience_bar_and_fills_the_character_bar() {
        use d2r_ui::draw::Tex;

        let reader = d2r_ui::assets::GameReader::new().expect("installed game files (D2R_GAME_FILES)");
        let tables = Tables::load(&reader);
        let belt = BeltParts::new(None, &tables);
        let keys = [None, None, None, None];
        let [start98, next98] = tables.level_bounds(1, 98).expect("installed level 98 row");
        let snapshot = |level: u32, experience: Option<u32>| {
            let mut s = Snapshot::default();
            s.hud.class = Some(1);
            s.hud.character_name = "Sage".into();
            s.hud.attributes.insert(stat::LEVEL.into(), level);
            if let Some(e) = experience {
                s.hud.attributes.insert(stat::EXPERIENCE.into(), e);
            }
            s
        };
        let bars = |s: &Snapshot| {
            let hud = lower_hud(s, &tables, &belt, &keys, OpenPanels::default());
            let skills = (None, None);
            let sheet = character_sheet(s, &tables, &skills);
            (hud.experience, hud.experience_points, sheet.level_progress())
        };

        // A fresh level 1 character: stat 13 omitted at 0 on join.
        if crate::world::exp_tracking_on() {
            assert_eq!(bars(&snapshot(1, None)), (Some(0.), Some([0, 500]), Some(0.)));
        }
        assert_eq!(bars(&snapshot(1, Some(0))), (Some(0.), Some([0, 500]), Some(0.)));

        // Level 98, three quarters of the way: both bars by the same progress.
        let total = start98 + (next98 - start98) / 4 * 3;
        let (hud, points, sheet) = bars(&snapshot(98, Some(total)));
        let want = ((total - start98) as f64 / (next98 - start98) as f64) as f32;
        assert!(hud.is_some_and(|f| (f - want).abs() < 1e-6) && hud == sheet, "{hud:?} {sheet:?}");
        assert_eq!(points, Some([total, next98]));

        // Level 99: no next level. HUD empty, Character screen full.
        let s99 = snapshot(99, Some(next98));
        assert_eq!(bars(&s99), (Some(0.), Some([next98, 0]), Some(1.)));
        let skills = (None, None);
        let sheet = character_sheet(&s99, &tables, &skills);
        assert!(sheet.max_level && sheet.level_bounds.is_none());

        // The draw of the installed lower HUD: no experience fill quad at level 99, a fill at level 98.
        let assets = d2r_ui::assets::Assets::load(Box::new(reader)).expect("installed UI assets");
        let mut fonts = d2r_ui::text::Fonts::new(&assets).expect("installed fonts");
        let mut state = d2r_ui::ui::UiState::default();
        let input = d2r_ui::ui::Input { cursor: [-1., -1.], ..Default::default() };
        let mut exp_fill = |s: &Snapshot| {
            let hud = lower_hud(s, &tables, &belt, &keys, OpenPanels::default());
            let mut ui = d2r_ui::ui::Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
            let _ = d2r_ui::playtest_hud::draw_lower(&mut ui, &hud);
            let (list, _, _) = ui.finish();
            list.quads.iter().find_map(|q| match &q.tex {
                Tex::Sheet(sheet) if sheet.name.ends_with("/experience_bar.sprite") => Some(q.dst[2]),
                _ => None,
            })
        };
        assert_eq!(exp_fill(&s99), None, "level 99: the empty track only");
        assert!(exp_fill(&snapshot(98, Some(total))).is_some_and(|w| w > 0.), "level 98: a fill");
        assert_eq!(exp_fill(&snapshot(1, Some(0))), None, "fresh level 1: the empty track only");
    }

    #[test]
    fn item_visuals_extract_ethereal_and_quantity_and_indestructible_detects_own_and_zod_socket() {
        use crate::presentation::{HoverCount, HoverField, HoverSocketProperties, HoverSocketPropertySource, HoverStat, HoverStatLists, ItemHover};
        use d2r_assets::item_catalog::STAT_ITEM_INDESCTRUCTIBLE;
        use d2r_ui::inventory::ItemVisual;

        let eth_tome = ItemView {
            id: 1,
            label: "Tome of Town Portal".into(),
            size: [1, 2],
            location: Location::Bag { column: 0, row: 0 },
            art: None,
            classic_art: None,
            usable: true,
            hover: ItemHover {
                ethereal: Some(true),
                quantity: HoverField::Value(HoverCount { current: 20, max: 20, max_final: true }),
                ..Default::default()
            },
        };
        let empty_tome = ItemView {
            id: 2,
            label: "Tome of Identify".into(),
            size: [1, 2],
            location: Location::Bag { column: 1, row: 0 },
            art: None,
            classic_art: None,
            usable: true,
            hover: ItemHover {
                quantity: HoverField::Value(HoverCount { current: 0, max: 20, max_final: true }),
                ..Default::default()
            },
        };
        let plain = ItemView {
            id: 3,
            label: "Cap".into(),
            size: [2, 2],
            location: Location::Bag { column: 2, row: 0 },
            art: None,
            classic_art: None,
            usable: false,
            hover: Default::default(),
        };
        let visuals = item_visuals([&eth_tome, &empty_tome, &plain]);
        assert_eq!(visuals.get(&1), Some(&ItemVisual { ethereal: true, quantity: Some(20) }));
        assert_eq!(visuals.get(&2), Some(&ItemVisual { ethereal: false, quantity: Some(0) }));
        assert_eq!(visuals.get(&3), None);

        // Indestructible via native affix.
        let own_ind = ItemHover {
            stats: HoverField::Value(HoverStatLists {
                base: vec![HoverStat { id: STAT_ITEM_INDESCTRUCTIBLE, param: 0, value: 1 }],
                ..Default::default()
            }),
            ..Default::default()
        };
        assert!(item_is_indestructible(&own_ind));
        // Indestructible via socketed Zod rune.
        let zod_ind = ItemHover {
            socket_properties: HoverField::Value(vec![HoverSocketProperties {
                id: 99,
                source: HoverSocketPropertySource::FixedTable,
                stats: vec![HoverStat { id: STAT_ITEM_INDESCTRUCTIBLE, param: 0, value: 1 }],
            }]),
            ..Default::default()
        };
        assert!(item_is_indestructible(&zod_ind));
        assert!(!item_is_indestructible(&ItemHover::default()));
    }

    #[test]
    fn belt_column_counts_report_stacked_columns_only_when_closed() {
        let t = sample();
        let belt = BeltView {
            equipped: Some("lbl".into()), // 8 boxes = 2 rows
            items: vec![
                crate::presentation::BeltItemView { id: 1, slot: 0, label: "P".into(), art: None, classic_art: None },
                crate::presentation::BeltItemView { id: 2, slot: 4, label: "P".into(), art: None, classic_art: None },
                crate::presentation::BeltItemView { id: 3, slot: 1, label: "P".into(), art: None, classic_art: None },
            ],
            tips: Vec::new(),
        };
        let parts = BeltParts::new(Some(&belt), &t);
        assert_eq!(parts.column_counts(false), [Some(2), None, None, None]);
        assert_eq!(parts.column_counts(true), [None, None, None, None]);
    }

    #[test]
    fn item_icon_for_switches_between_hd_and_classic_with_hd_fallback() {
        use d2r_ui::draw::Rect;

        let classic = UiMode::classic(Rect::new(0., 0., 800., 600.), UiMode::CLASSIC_REF_SIZE);
        let hd_path = Some("data/hd/global/ui/items/weapon/sword/short_sword.sprite");
        let dc6_path = Some("data/global/items/invssd.dc6");

        assert_eq!(item_icon_for(UiMode::Hd, hd_path, dc6_path), Some("items/weapon/sword/short_sword"));
        assert_eq!(item_icon_for(UiMode::Hd, None, dc6_path), None);
        assert_eq!(item_icon_for(classic, hd_path, dc6_path), Some("data/global/items/invssd"));
        assert_eq!(item_icon_for(classic, hd_path, Some("invssd")), Some("invssd"));
        assert_eq!(item_icon_for(classic, hd_path, None), Some("items/weapon/sword/short_sword"));
        assert_eq!(item_icon_for(classic, None, None), None);
    }

    #[test]
    fn mode_aware_panel_projections_select_classic_dc6_or_hd_fallback() {
        use crate::presentation::{BeltItemView, HoverField, HoverSocketItem, HoverSocketSlot};
        use d2r_ui::draw::Rect;
        use d2r_ui::inventory::SocketPicture as P;

        let classic = UiMode::classic(Rect::new(0., 0., 800., 600.), UiMode::CLASSIC_REF_SIZE);
        let mut sword = ItemView {
            id: 11,
            label: "Short Sword".into(),
            size: [1, 3],
            location: Location::Bag { column: 0, row: 0 },
            art: Some("data/hd/global/ui/items/weapon/sword/short_sword.sprite".into()),
            classic_art: Some("data/global/items/invssd.dc6".into()),
            usable: false,
            hover: Default::default(),
        };
        sword.hover.socket_items = HoverField::Value(vec![
            HoverSocketSlot::Filled(HoverSocketItem {
                id: 12,
                label: "Chipped Ruby".into(),
                art: Some("data/hd/global/ui/items/misc/gem/chipped_ruby.sprite".into()),
                classic_art: Some("data/global/items/invgsrc.dc6".into()),
            }),
            HoverSocketSlot::Filled(HoverSocketItem {
                id: 13,
                label: "Fallback Gem".into(),
                art: Some("data/hd/global/ui/items/misc/gem/chipped_ruby.sprite".into()),
                classic_art: None,
            }),
            HoverSocketSlot::Empty,
        ]);
        let hd_only = ItemView {
            id: 14,
            label: "Cap".into(),
            size: [2, 2],
            location: Location::Bag { column: 2, row: 0 },
            art: Some("data/hd/global/ui/items/armor/helmet/cap.sprite".into()),
            classic_art: None,
            usable: false,
            hover: Default::default(),
        };

        assert_eq!(panel_item_for(&sword, UiMode::Hd).icon, Some("items/weapon/sword/short_sword"));
        assert_eq!(panel_item_for(&sword, classic).icon, Some("data/global/items/invssd"));
        assert_eq!(panel_item_for(&hd_only, classic).icon, Some("items/armor/helmet/cap"));

        assert_eq!(
            socket_pictures_for(&sword, UiMode::Hd),
            [P::Filled(Some("items/misc/gem/chipped_ruby")), P::Filled(Some("items/misc/gem/chipped_ruby")), P::Empty]
        );
        assert_eq!(
            socket_pictures_for(&sword, classic),
            [P::Filled(Some("data/global/items/invgsrc")), P::Filled(Some("items/misc/gem/chipped_ruby")), P::Empty]
        );

        let inv_view = InventoryView { size: [10, 4], items: vec![sword.clone(), hd_only.clone()] };
        let inv = InventoryParts::new_for(Some(&inv_view), classic);
        assert_eq!(
            inv.inventory().items.iter().map(|i| i.icon).collect::<Vec<_>>(),
            [Some("data/global/items/invssd"), Some("items/armor/helmet/cap")]
        );

        let stash_view = StashView { size: [10, 10], items: vec![sword], ..Default::default() };
        let stash = StashParts::new_for(&stash_view, classic);
        assert_eq!(stash.inventory().items[0].icon, Some("data/global/items/invssd"));

        let tables = sample();
        let belt_view = BeltView {
            equipped: None,
            items: vec![BeltItemView {
                id: 21,
                slot: 0,
                label: "Healing Potion".into(),
                art: Some("data/hd/global/ui/items/misc/potion/healing_potion.sprite".into()),
                classic_art: Some("data/global/items/invhp1.dc6".into()),
            }],
            tips: Vec::new(),
        };
        let belt = BeltParts::new_for(Some(&belt_view), &tables, classic);
        assert_eq!(belt.state().item(0).and_then(|i| i.icon), Some("data/global/items/invhp1"));

        let cursor = CursorItemView {
            id: 31,
            label: "Short Sword".into(),
            size: Some([1, 3]),
            art: Some("data/hd/global/ui/items/weapon/sword/short_sword.sprite".into()),
            classic_art: Some("data/global/items/invssd.dc6".into()),
            ethereal: false,
            quantity: None,
        };
        assert_eq!(cursor_item_for(&cursor, UiMode::Hd).icon, Some("items/weapon/sword/short_sword"));
        assert_eq!(cursor_item_for(&cursor, classic).icon, Some("data/global/items/invssd"));
    }
}
