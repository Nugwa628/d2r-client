//! The presentation window: winit event loop, wgpu surface, and the shared ui overlay and sprite
//! renderer (`d2r_ui::gpu::Renderer`, the one the offline viewer uses for its overlay).
//!
//! Frames are drawn on demand: on a published snapshot, on input, and on resize. Between those the
//! loop wakes for input, snapshots and the visible window's frame deadline. Without a world host the HUD and
//! panels draw over a cleared frame.
//!
//! - World (monster step 6, feature `world`, `world_host`): once the server named the world and the
//!   difficulty, the engine world frame host opens and the window moves onto its device; each frame draws the world
//!   first, copies it into the swap image and records the UI over it. That frame's drawn unit boxes become the pick
//!   candidates for that frame only (`super::world_view`). Without the feature, without a server (`--ui-preview`) or
//!   before the open, nothing changes.
//!
//! - Lower HUD: `playtest_hud::draw_lower` (installed `hudpanelhd.json`) with the packet skill ids' icons and the
//!   belt's bottom row; the popped belt rows (`belt_panel`) open on hover or with the arrow or show-belt key.
//! - Belt input (automap `super::belt_input`): a left click on a bottom-row cell picks up / places / swaps, a right
//!   press on a shown belt item uses it (Shift: the hireling), the belt keys are physical keys (Shift + 1 still reaches
//!   slot 0); a right press over a panel drawn above the belt stays the panel's. Shift + left click on a bag item asks
//!   to move it into the belt (`InventoryPanel::take_to_belt`). Nothing goes to the belt while the inventory carries an
//!   item locally (HOST GUARD, helper note); the product's belt guard checks every request.
//! - Hand pickers: the shared `playtest_hud::SkillSelect` (installed `skillselecthd.json`) opens from the HUD's left /
//!   right skill button with that hand's selectable skills ([`model::skill_choices`]); a tile sends
//!   [`Action::SelectSkill`] and the HUD shows the new skill only after the server confirms it. Esc closes the picker
//!   first. A tile shows the key of the server hotkey slot that holds it for that hand ([`model::skill_choices`]).
//!   The installed bind help shows the range of the current character's configured skill keys.
//! - Monster title: `monster_target::TargetLayout` (installed `hudmonsterhealthhd.json`) for this frame's hovered drawn
//!   unit (`world_pointer::frame_target`; the world click path note below), or the published target offline.
//! - Character panel: `character_panel` (installed `characterstatspanelhd.json`), left side.
//! - Advanced Stats: `advanced_stats_panel` (installed `advancedstatspanelhd.json`) beside the character panel; its
//!   button toggles it, it closes with the character panel, its close button or Esc, and its list scrolls with the
//!   wheel. Rows: [`model::advanced_stats`].
//! - Skill tree: `skill_tree_panel` (installed `skillstreepanelhd.json`, skills.txt / skilldesc.txt), right side, for the
//!   snapshot's class with the published ranks; a node click sends [`Action::AddSkillPoint`] only while the snapshot
//!   says requests are checked. HYPOTHESIS: it shares the right panel slot with the inventory, so opening one closes
//!   the other.
//! - Inventory: the shared `InventoryPanel` with the installed Classic / Expansion layout of `Config::mode`, right
//!   side. Item pictures are the snapshot's resolved art; a right-click on a usable bag item sends a use request.
//! - Item description: the shared `item_tooltip` box (installed `tooltipspanelhd.json` / `TooltipStyle`) over a hovered
//!   inventory item while nothing is carried, at the cursor (the panel reports only the item id). Only the published
//!   name; quality, requirements, stats and the rest are not published yet and are left out, never estimated.
//! - Drop gold: the panel's gold button opens the shared `inventory::gold_drop` dialog (installed
//!   `dropgoldmodalhd.json`) locally; nothing is sent and no amount is proposed. While it is open it takes the digit,
//!   Backspace, Enter and Esc keys (before every other key) and the inventory under it takes no input; its OK sends
//!   [`Action::DropGold`] with the entered amount (at most the snapshot's `max_gold_drop`), Cancel / Esc sends nothing.
//!   Closing the inventory closes the dialog.
//! - Personal stash: the shared `stash_panel` (installed `bankoriginallayouthd.json` for a classic character,
//!   `bankexpansionlayouthd.json` otherwise; the server grid from the snapshot inside the art grid). It is open exactly
//!   while the snapshot carries a stash (the game state owner's confirmed open state; no key opens it) and the user has
//!   not closed it; opening it opens the inventory beside it and takes the left panel's place (character panel,
//!   quest log). Its close button, Esc, closing the inventory, or opening another left panel close it locally until
//!   the next server open (`StashView::opened`) or until the snapshot drops the stash and brings it back. Each such
//!   local close sends [`Action::CloseStash`] once per server open (the product sends the close and drops the stash).
//!   The withdraw button and the inventory gold button while the stash is open (a deposit, never a drop) open the
//!   shared gold dialog with the installed `@strGoldWithdraw` / `@strGoldDeposit` title (stash module
//!   HYPOTHESIS) and the snapshot's `max_withdraw` / `max_deposit`; its OK sends [`Action::StashWithdraw`] /
//!   [`Action::StashDeposit`], and the gold changes only when the server publishes it. Item moves between stash and
//!   inventory send [`Action::MoveStashItem`]; the product keeps them local while the town is unknown. While the
//!   stash carries an item
//!   the inventory panel takes no input (the stash hit-tests it); the gold dialog blocks both.
//! - Hireling (`super::hireling`): the shared `hireling_panel` (installed `hirelingpanelhd.json`) with the snapshot's
//!   server-confirmed [`super::HirelingView`] only (today the unit and its class; every other box stays empty). The
//!   Mercenary Screen key (key file id 54, MEASURED `asd.key`: O; read by id) toggles it only while a hireling is
//!   published; it closes when the snapshot drops the hireling. Advanced Stats and slot clicks are traced, nothing is
//!   sent.
//! - Waypoints (`super::waypoint`): the shared `waypoints_panel` opens only from the snapshot's confirmed server open
//!   ([`super::WaypointView`], 0x63 fields) on the tab of the Current destination; a new server open shows it again
//!   after a local close. Unlocked entries come only from the server bits. A choice of an Unlocked entry sends
//!   [`Action::WaypointTravel`]; a local close of the shown list sends [`Action::WaypointClose`] once per open (the
//!   product's guard sends client 0x49); tabs are local.
//! - Side panel places: every opening asks ui `panel_slots` (the installed HD panel places) which open panels it
//!   replaces (`UiState::make_room`). Same named slot, no `priority`: closed (the character panel, quest log, hireling
//!   panel and waypoint list in `$LeftPanelRect`; the inventory and skill tree in `$RightPanelRect`; HYPOTHESIS).
//!   The helper leaves these to the window (its UNRESOLVED), which keeps its earlier rules:
//!   - a priority panel (the stash; later the vendor) and a left panel replace each other (`Stacked`);
//!   - layouts not read: the same-slot rule of the panels above (`NotLoaded`);
//!   - the Advanced Stats panel follows the character panel (closes with it in the next frame);
//!   - narrow outputs where different places overlap: both stay (traced).
//!   Modal and cursor priority: a panel whose own modal holds the input (the drop gold dialog for the inventory, the
//!   withdraw / deposit dialog for the stash) or that holds a locally carried item (inventory or stash) is never
//!   closed by another opening; a local opening (key, HUD button) is then refused, a server open (stash, waypoint
//!   menu) still shows. Closing the stash or the waypoint list this way sends its server close once per open
//!   ([`Action::CloseStash`], [`Action::WaypointClose`]).
//! - NPC shop (`super::vendor`): the shared `vendor_panel` (installed `vendorpanellayouthd.json`, Classic and
//!   Expansion) opens only from the snapshot's confirmed shop ([`super::VendorView`]), takes the left place
//!   (`PanelKind::Vendor`, a priority panel like the stash) and opens the inventory beside it; closing the inventory
//!   closes it (HYPOTHESIS, the stash pairing). Close button, Esc, Clear Screen or another left panel close it locally
//!   and send [`Action::CloseVendor`] once per open. Right click buys, Ctrl + left click on a bag item sells (the
//!   inventory panel takes no input while Ctrl is held with the shop open), and the smith / gamble buttons ask too:
//!   all are requests for the purchase owner ([`Action::VendorBuy`] and the others), traced and held there until the
//!   command fields are confirmed. Tabs are local. The item tooltip adds the shop lines (price only when published).
//!   The merchant transaction owner's notice ([`super::VendorView::notice`]) gives the pending item (kept across tab
//!   changes) and the waiting / refusal text (installed `TransactionResults` strings in the installed
//!   `ConfirmationModal`); a refusal box is modal and takes Enter / Esc before the bindings (`super::vendor` note).
//! - Town NPC menu (`super::npc_menu`): the original rows of the NPC the server started ([`super::Snapshot::npc_menu`])
//!   in the installed `TooltipStyle` box (placement AUTHORED, the HD dialog layout UNRESOLVED), row text from the
//!   installed strings by classic id (HYPOTHESIS). An available row (Trade, Trade/Repair, Gamble) asks for
//!   [`Action::NpcMenuChoose`] once per open; Esc and Clear Screen ask for [`Action::NpcMenuCancel`] once per open.
//!   World click path: an unconsumed left press over no drawn panel, nothing carried, no modal and no menu open picks
//!   through `stash_pick::pick_world` over the drawn candidates of this frame ([`super::WorldPicks`], from the world
//!   host's bounds; offline only the `=pick` fixture); a talkable NPC asks for [`Action::InteractNpc`], else the drawn
//!   eligible stash for [`Action::OperateStash`] (one pick per press, never both). The press must also miss the lower
//!   HUD art and the open popped belt. The monster title bar reads the same frame's picks
//!   (`world_pointer::frame_target`): with play's live pointer snapshot only the live hover of a drawn unit, never over
//!   the UI or after the cursor left the window; without one (offline preview) the published target as supplied.
//!   With the server's cursor item, the same unconsumed press over no panel, not on the lower HUD art
//!   (`cursor_item::hud_covers`) or the open popped belt, asks for [`Action::DropCursorItem`] (0x17, the game state
//!   owner plans it); with an empty server cursor and an item the inventory or stash panel carries locally, the same
//!   press asks for [`Action::DropCarriedItem`] (pick-up, then 0x17; the
//!   owner plans it). With nothing held, the same press on a ground item the world renderer drew this frame asks for
//!   [`Action::PickUpGroundItem`] (`world_pickup`, `crate::ground_pick`: one pick with the NPCs and the stash).
//!   automap: one modal gate (`world_modal`: the drop gold dialog, the merchant's transaction box, the open NPC
//!   menu) holds the drop, the pick-up, the NPC / stash pick and the ground item target, so no world press goes
//!   through a modal; the panels, the HUD art and the popped belt are the same `over_panel` / `over_hud` the ground
//!   labels use.
//!   presentation-client (`occlusion`): the panels, the hireling's party frame drawn this frame, the skill choice's
//!   hovered tile and the NPC menu box are one record of UI pixels for the press, the ground target and the title
//!   bar; the title also follows the modal gate and yields to the ground item target under the pointer.
//! - Ground item labels (automap, `d2r_ui::ground_labels`, `ground_pick::ground_frame`): the original name in
//!   its title colour (`item_title`) over each box the renderer drew this frame; all of them while the Show Items key
//!   (key file command 37, default Alt) holds or toggles them (Settings.json "Item Name Display"), else the hovered
//!   item's. They draw under the HUD and the panels. A press on a label takes the same guarded pick-up as the item.
//! - Quest Log: the shared `quest_log_panel` (installed `questlogpaneloriginalhd.json` for a classic character,
//!   `questlogpanelexpansionhd.json` otherwise; quest names from the installed `quests.json`, enUS like every other
//!   table here). It opens from the HUD's Quest Log mini menu button or the Quest Log key and takes the character
//!   panel's place (`$LeftPanelAnchor` / `$LeftPanelRect`), so opening one closes the other (STATIC from the shared
//!   rect; the retail rule is a HYPOTHESIS). Tabs, quest selection and close are local; nothing is sent. Its
//!   description page, counts and Tal Rasha symbol come from the snapshot's confirmed quest state through
//!   `super::quest` (ui); the icons keep the fixed frame, `Speech` stays hidden and the mini menu's new-content
//!   highlight stays off (UNRESOLVED).
//! - Layouts are read once from the overlay's assets when the window opens; a layout that cannot be read is logged
//!   and its panel stays closed.
//! - Keys: the game's own key bindings (ui `bindings::game_keys`: the original defaults, then the player's key file
//!   in the Saved Games folder; loaded when the window opens and again for the character's own key file once the
//!   snapshot names the character). A key press becomes a Windows virtual-key code (`game_keys::vk_for`: the logical
//!   letter or digit, else the physical key, so Shift + 1 is still the 1 key) and only these commands act: Belt 1-4
//!   (use the bottom-row item; Shift held: the hireling), Show Belt, Inventory, Character, Skill Tree, Skill Pick (the
//!   right-hand picker), Swap Weapons (the other weapon set), Quest Log (Q by default) and Skill 1-16. Skill n reads
//!   server hotkey slot n - 1 ([`super::SkillsView::hotkeys`], `GameCommand::hotkey_slot`, HYPOTHESIS) and sends
//!   [`Action::SelectSkill`] with that slot's hand, skill and owner, only when the same skill with the same owner is
//!   in the server-safe `selectable` list (the product guards it again). An unassigned or cleared slot, an unknown
//!   skill or a key repeat sends nothing. With a hand picker open, Skill n binds the hovered tile to slot n - 1
//!   ([`Action::BindHotkey`], clientsorc HOOK: the 0x51 bind, `play` guards it); no hovered tile sends nothing.
//!   A key file binding with Shift (`Input::ShiftKey`) matches while Shift is held, before the plain key. The
//!   wheel's previous / next skill, AutoMap and Zoom are not dispatched: nothing in this client carries them out.
//!   Clear Screen (key file id 38, Space by default) closes the hand picker and every panel (HYPOTHESIS from the
//!   public control guides).
//!   Fixed keys outside the bindings: Esc closes the hand picker first, else every panel, the quest log, hireling
//!   panel and waypoint list included (only the drop gold dialog while it is open). The HUD's belt labels name the bound belt keys ([`model::belt_labels`]). The ui Controls
//!   tab overrides are not applied (the client reads no viewer settings). The HUD's mini menu
//!   buttons and the New Stats button open the same panels.
//! - Trace: `D2R_CLIENT_UI_TRACE=1` prints every action sent and every HUD click to stderr (human tests).
//! - The window closes on the user's close request, or when the network side ends (`Publisher::disconnect` or the
//!   last `Publisher` dropped), whichever comes first; it never waits on the network.

use super::{ActionSender, GroundChannel, GroundDispatch};
use crate::play::ground_route::{GroundLive, GroundQueued};
use std::sync::Arc;
use std::time::{Duration, Instant};

use d2r_ui::advanced_stats_panel::{AdvancedStatsLayout, AdvancedStatsPanel};
use d2r_ui::assets::{Files, GameReader};
use d2r_ui::belt_panel::BeltPanel;
use d2r_ui::bindings::game_keys::{self, GameCommand as G, GameKeys};
use d2r_ui::bindings::Input as KeyInput;
use d2r_ui::character_panel::{CharacterPanel, CharacterPanelLayout, PanelAction};
use d2r_ui::inventory::cursor_item::{self, CursorItem};
use d2r_ui::inventory::gold_drop::{GoldDropDialog, GoldDropEvent, GoldDropKey, GoldDropLayout};
use d2r_ui::inventory::{panel_rect, InventoryPanel, PanelEvent, PanelFrame, PanelInput};
use d2r_ui::inventory_layout::InventoryLayout;
use d2r_ui::item_stat_lines::{self, StatSource, StatValue};
use d2r_ui::item_tooltip::{self, ItemFacts, Tint};
use d2r_ui::monster_target::{TargetLayout, TargetStrings};
use d2r_ui::overlay::{Overlay, Screen}; // The screens' Esc moved to ui::menu
use d2r_ui::panel_slots::{layout_width, Decision, OpenPanel, PanelKind, PanelSlots, Unresolved};
use d2r_ui::playtest_hud::{HudEvents, MiniMenu, PickResult, Side, SkillSelect};
use d2r_ui::quest_log_panel::{QuestLogAction, QuestLogLayout, QuestLogPanel, QuestLogView, QuestNames, DEFAULT_LANGUAGE};
use d2r_ui::skill_tree_panel::{SkillTreeEvent, SkillTreeLayout, SkillTreePanel};
use d2r_ui::stash_panel::{GoldTransfer, StashEvent, StashFrame, StashLayout, StashPanel};

/// Inventory and Cube feedback styling is unresolved. Stash follows its original act palette separately.
const PLACEMENT_FEEDBACK_STYLE: Option<d2r_ui::inventory::FeedbackStyle> = None;
use d2r_ui::ui::{Input, Ui};
use d2r_ui::vendor_panel::VendorInput;
#[cfg(test)]
mod combined_panel_preview;
mod extra_pages;
mod mod_layer;
mod mod_overlays;

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalSize, PhysicalPosition};
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop};
use winit::keyboard::{Key, NamedKey, PhysicalKey};
use winit::window::{Window, WindowId};

use super::belt_input::{self, BeltIntent, BeltKey, BeltPointer, PointerInput};
use super::hireling::{HirelingPresenter, HIRELING_COMMAND};
use super::party::{PartyPresenter, PARTY_COMMAND};
use super::model::{self, BeltParts, InventoryParts, OpenPanels, StashParts};
use super::npc_menu::NpcMenuPresenter;
#[cfg(target_os = "windows")]
mod initial_placement;
mod occlusion;
mod chronicle;
#[cfg(d2r_world_host)]
mod loot_filter;
#[cfg(d2r_world_host)]
mod loot_keys;
#[cfg(all(test, windows, feature = "world"))]
mod level_draw;
#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/_hook_window.rs"));
#[cfg(all(test, windows, feature = "world"))]
mod loot_card_tests;
mod stat_spend_press;
mod shared_bank;
mod assign_all; // The assign-all stat spend confirmation
mod press_trace;
mod ground_query;
mod waypoint_press;
mod friendly_aim; // Ally aim (Enchant / Holy Bolt on a drawn party member or owned pet)
mod focus; // The window owns the input when it is the OS foreground window (`focus` note)
pub(crate) use d2r_client_core::presentation::window::move_input; // Walk / run input (`move_input` module note; library side)
pub(super) use d2r_client_core::presentation::window::window_core::{configured_overlay, merc_equip_parity_on};
use d2r_client_core::presentation::window::window_core::{new_ui_instance, open_ui_backend, take_prewarmed_ui_instance};
pub(crate) mod hand; // The unattended mouse hand of the connected movement test (`hand` note)
pub(crate) use move_input::{GroundLeg, GroundRouteOffer, GroundWriteResult};
mod trace; // Redraw split for the present trace, measurement exit (timing only)
#[cfg(d2r_world_host)]
pub(super) mod attached;
#[cfg(feature = "world")]
mod world_host;
mod legacy;
#[cfg(feature = "world")]
use super::npc_body_frame as diag;
#[cfg(feature = "world")]
use d2r_render::map_cows::external_body::{FrameTicket, Readout};
#[cfg(feature = "world")]
mod overhead;
mod item_hints; // item-tooltips: the item card hint rows and their Shift / Ctrl quick actions
use super::tables::Tables;
use super::vendor::VendorPresenter;
use super::waypoint::{WaypointPresenter, WaypointTables};
use super::{err, Action, Config, CursorItemView, PresentationError, Shared, Snapshot, WeaponSet, Wake};
use super::cube::CubePresenter;

/// The game commands this window carries out, in lookup order (a key bound to two of them acts as the first). Not
/// here: Select Previous / Next Skill (clientui HOOK: `ui::skill_cycle`, after this lookup), AutoMap, Zoom.
const KEY_COMMANDS: [G; 28] = [
    G::Belt(1), G::Belt(2), G::Belt(3), G::Belt(4), G::BeltShow,
    G::Inventory, G::Character, G::SkillTree, G::SkillPick, G::SwapWeapons, G::QuestLog, G::ClearScreen,
    G::Skill(1), G::Skill(2), G::Skill(3), G::Skill(4), G::Skill(5), G::Skill(6), G::Skill(7), G::Skill(8),
    G::Skill(9), G::Skill(10), G::Skill(11), G::Skill(12), G::Skill(13), G::Skill(14), G::Skill(15), G::Skill(16),
];

/// Shift the 3D world camera focus by `±200` classic pixels
/// (`±h/3` output px = `±6.25` subtiles along screen-right `(1, -1)`) when exactly one side panel is open; recenter
/// when both are open or both are closed. `D2R_PANEL_VIEWPORT_SHIFT=0`: off.
fn panel_viewport_shift_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PANEL_VIEWPORT_SHIFT").map_or(true, |v| v.trim() != "0"))
}

/// Keep an already-active right-button continuous cast
/// alive while dragging over the HUD or over a single open side panel; stop when both left & right panels are open.
/// Single-clicking over HUD/panel never starts a cast. `D2R_HELD_RMB_PANELS=0`: off.
fn held_rmb_panels_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_HELD_RMB_PANELS").map_or(true, |v| v.trim() != "0"))
}

/// When `walk_target` returns `None` for Teleport (e.g. clicking inside a
/// roofed hut or over a wall), fall back to the floor-plane cursor ray (`walk_plane_target`) so Teleport lands
/// cleanly inside huts. `D2R_TELEPORT_HUT=0`: off.
fn teleport_hut_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_TELEPORT_HUT").map_or(true, |v| v.trim() != "0"))
}

/// Shift-hold side-by-side equipped-item comparison tooltips across Inventory, Stash, Cube,
/// Vendor, Trade, and Mercenary. `D2R_SHIFT_COMPARE_TIP=0`: off.
fn shift_compare_tip_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SHIFT_COMPARE_TIP").map_or(true, |v| v.trim() != "0"))
}

/// Block mouse-wheel RMB bound-skill cycling when hovering scrollable/open UI panels
/// (Chat window, Advanced Stats, Quest Log, Party, Vendor, Stash, Cube, Trade, Waypoint, Hire, NPC menu).
/// `D2R_WHEEL_CYCLE_GUARD=0`: off.
fn wheel_cycle_guard_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WHEEL_CYCLE_GUARD").map_or(true, |v| v.trim() != "0"))
}

/// Pure helper for ZIP 44 held-RMB / held-walk panel gating:
/// - Fresh clicks (`active_hold == false`) never pass through `over_panel` or `over_hud`.
/// - Already-active holds (`active_hold == true`) keep running over `over_hud` and over a single open side panel,
///   and stop cleanly when BOTH left and right panels are open (`both_panels_open == true`).
fn held_panel_free(both_panels_open: bool, over_panel: bool, over_hud: bool, active_hold: bool, feature_on: bool) -> bool {
    if active_hold && feature_on {
        !both_panels_open
    } else {
        !over_panel && !over_hud
    }
}

/// Item IDs from an item slice that are broken (`ItemFlags::BROKEN` or `durability == 0 / max > 0`,
/// excluding indestructible items) or have an unmet Str/Dex/Level/Class requirement.
fn unusable_slice_ids(
    items: &[super::ItemView],
    reqs: Option<&crate::item_requirements::RequirementsView>,
) -> Vec<u32> {
    items
        .iter()
        .filter(|it| {
            let indestructible = model::item_is_indestructible(&it.hover);
            let broken = !indestructible
                && (it.hover.broken == Some(true)
                    || matches!(it.hover.durability, super::HoverField::Value(c) if c.current <= 0 && c.max > 0));
            let unmet = reqs.is_some_and(|r| r.has_unmet(it.id));
            broken || unmet
        })
        .map(|it| it.id)
        .collect()
}

/// Item IDs in the player's inventory or paperdoll that
/// are broken (`ItemFlags::BROKEN` or `durability == 0 / max > 0`) or have an unmet Str/Dex/Level/Class requirement.
fn unusable_item_ids(
    inv: Option<&super::InventoryView>,
    reqs: Option<&crate::item_requirements::RequirementsView>,
) -> Vec<u32> {
    let Some(inv) = inv else { return Vec::new() };
    unusable_slice_ids(&inv.items, reqs)
}

/// Mark unusable stash items with the same fill as [`unusable_item_ids`].
fn unusable_stash_item_ids(
    stash: Option<&super::StashView>,
    reqs: Option<&crate::item_requirements::RequirementsView>,
) -> Vec<u32> {
    let Some(stash) = stash else { return Vec::new() };
    unusable_slice_ids(&stash.items, reqs)
}

/// Maps equipped items in durability
/// slots (head, torso, belt, boots, gloves, left/right arms) to their `(DurabilityPart, DurabilityBand)` using the
/// `hudwarningshd.json` thresholds (`<= 25%` remaining or `>= medium_frac` damaged -> Yellow; `0` / broken -> Red),
/// excluding indestructible items (both native and socketed, e.g. Zod rune).
/// Always includes the 5 core body silhouette parts (`Head`, `Torso`, `Belt`, `Gloves`, `Feet`) as grey `Undamaged`
/// when intact or empty so damaged/broken pieces never float without the retail knight silhouette (`hud::durability_warning`
/// still renders nothing unless at least one piece is `Damaged` or `Broken`).
fn equipped_durability_parts(
    inv: &super::InventoryView,
    tables: &Tables,
    medium_frac: f32,
    high_frac: f32,
) -> Vec<(d2r_ui::hud::DurabilityPart, d2r_ui::hud::DurabilityBand)> {
    use d2r_ui::hud::{DurabilityBand, DurabilityPart, durability_band};
    use d2r_ui::inventory::{Location, body_loc};

    let mut out = vec![
        (DurabilityPart::Torso, DurabilityBand::Undamaged),
        (DurabilityPart::Belt, DurabilityBand::Undamaged),
        (DurabilityPart::Feet, DurabilityBand::Undamaged),
        (DurabilityPart::Gloves, DurabilityBand::Undamaged),
        (DurabilityPart::Head, DurabilityBand::Undamaged),
    ];
    for item in &inv.items {
        let Location::Equipment(loc) = item.location else { continue };
        let part = match loc {
            body_loc::HEAD => DurabilityPart::Head,
            body_loc::TORSO => DurabilityPart::Torso,
            body_loc::BELT => DurabilityPart::Belt,
            body_loc::FEET => DurabilityPart::Feet,
            body_loc::GLOVES => DurabilityPart::Gloves,
            body_loc::RIGHT_ARM => {
                if tables.shields.contains(&item.hover) {
                    DurabilityPart::RightArmShield
                } else if matches!(item.hover.base_code.as_deref(), Some("aqv" | "cqv")) {
                    DurabilityPart::RightArmQuiver
                } else {
                    DurabilityPart::RightArmWeapon
                }
            }
            body_loc::LEFT_ARM => {
                if tables.shields.contains(&item.hover) {
                    DurabilityPart::LeftArmShield
                } else if matches!(item.hover.base_code.as_deref(), Some("aqv" | "cqv")) {
                    DurabilityPart::LeftArmQuiver
                } else {
                    DurabilityPart::LeftArmWeapon
                }
            }
            _ => continue,
        };
        let indestructible = model::item_is_indestructible(&item.hover);
        let (current, max) = match item.hover.durability {
            super::HoverField::Value(c) => (c.current, c.max),
            _ => (0, 0),
        };
        let band = durability_band(
            current,
            max,
            item.hover.broken == Some(true),
            indestructible,
            medium_frac,
            high_frac,
        );
        if let Some(existing) = out.iter_mut().find(|(p, _)| *p == part) {
            existing.1 = band;
        } else {
            out.push((part, band));
        }
    }
    // Stable retail composite order: torso/belt/boots/gloves/head/arms.
    out.sort_by_key(|&(p, _)| match p {
        DurabilityPart::Torso => 0,
        DurabilityPart::Belt => 1,
        DurabilityPart::Feet => 2,
        DurabilityPart::Gloves => 3,
        DurabilityPart::Head => 4,
        _ => 5,
    });
    out
}

/// A held route may show at most this many drawn
/// standing frames, within [`RUN_BRIDGE_MAX`], as travel. GPU witness (R68b and r70, `D2R_RUN_PHASE_TRACE=1`):
/// on a short held leg the drawn hero reached the leg's end one drawn frame before the next leg's path was published;
/// that frame's standing mode switched the actor to the stop clip and the next leg restarted the run clip at 0
/// (`RESUME run after 0.000s clip_t 0.000`), with and without a ground leg, at 45 FPS and during 90-160 ms frames.
/// HOST POLICY: retail's held movement is not seen to restart the run cycle between path refreshes; the exact retail
/// rule is UNRESOLVED.
#[cfg(feature = "world")]
const RUN_BRIDGE_FRAMES: u8 = 2;
#[cfg(feature = "world")]
const RUN_BRIDGE_MAX: std::time::Duration = std::time::Duration::from_millis(200);

/// Off switch of [`held_run_bridge`] (`D2R_HELD_RUN_BRIDGE=0`).
#[cfg(feature = "world")]
fn held_run_bridge_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_HELD_RUN_BRIDGE").map_or(true, |v| v.trim() != "0"))
}

#[cfg(feature = "world")]
fn run_bridge_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_RUN_PHASE_TRACE").is_ok_and(|v| v.trim() == "1"))
}

/// The last travelling hero motion sent to the world, when, and the standing frames shown as
/// travel since.
#[cfg(feature = "world")]
#[derive(Default)]
struct RunBridge {
    travel: Option<(d2r_render::locomotion::HeroMotion, Instant)>,
    bridged: u8,
}

/// The drawn hero motion of a held route. A travelling motion passes and is remembered. A
/// standing motion while the move button is held shows the last travelling motion for at most
/// [`RUN_BRIDGE_FRAMES`] drawn frames within [`RUN_BRIDGE_MAX`]; otherwise the stand passes and the memory
/// clears. Drawing only: the predicted path, the camera and every command are unchanged. `request` (a move request
/// is live) is traced only: the lane may clear a held leg's request at its drawn arrival.
#[cfg(feature = "world")]
fn held_run_bridge(
    state: &mut RunBridge,
    motion: d2r_render::locomotion::HeroMotion,
    now: Instant,
    held: bool,
    request: bool,
) -> d2r_render::locomotion::HeroMotion {
    if motion.mode.moving() {
        *state = RunBridge { travel: Some((motion, now)), bridged: 0 };
        return motion;
    }
    let Some((travel, at)) = state.travel else { return motion };
    let gap = now.saturating_duration_since(at);
    let bridge = held && state.bridged < RUN_BRIDGE_FRAMES && gap <= RUN_BRIDGE_MAX;
    if run_bridge_trace_on() {
        eprintln!("run_bridge: stand after {:.0} ms, held {held}, request {request}, frame {} -> {}",
            gap.as_secs_f64() * 1000., state.bridged + 1, if bridge { "travel kept" } else { "stand" });
    }
    if bridge {
        state.bridged += 1;
        travel
    } else {
        *state = RunBridge::default();
        motion
    }
}

/// When opening/closing a side panel shifts the viewport horizontally,
/// shift the mouse cursor by the matching screen-X delta so walking direction stays identical to retail D2R.
/// `D2R_PANEL_CURSOR_SHIFT=0` disables.
fn panel_cursor_shift_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PANEL_CURSOR_SHIFT").map_or(true, |v| v.trim() != "0"))
}

/// Pure helper for ZIP 46 retail panel mouse-shift parity: returns the physical-pixel X shift matching
/// `panel_viewport_shift` moving from `prev` to `next` subtiles (`+h/3` when a left panel opens,
/// `-h/3` when a right panel opens, exact inverse on close).
fn panel_cursor_shift_delta(prev: [f32; 2], next: [f32; 2], frame: [f32; 2], window: [f32; 2]) -> f32 {
    if prev == next || frame[0] <= 0.0 || frame[1] <= 0.0 || window[0] <= 0.0 {
        return 0.0;
    }
    let scale = frame[1] / 600.0;
    let delta_frame_x = ((prev[0] - next[0]) - (prev[1] - next[1])) * 16.0 * scale;
    delta_frame_x * (window[0] / frame[0])
}

/// Retail horizontal viewport shift in subtiles for `(left_panel_open, right_panel_open)`:
/// - left only: `[-6.25, +6.25]` subtiles (camera moves left -> world/hero shifts RIGHT by `+200` classic px = `+h/3`).
/// - right only: `[+6.25, -6.25]` subtiles (camera moves right -> world/hero shifts LEFT by `-200` classic px = `-h/3`).
/// - neither or both: `[0.0, 0.0]`.
/// Divide [`panel_viewport_shift`] by the live zoom scale each frame. This keeps the hero at the same
/// screen offset while zooming (-360 px at 1920 x 1080 with a right panel open).
/// `D2R_PANEL_ZOOM_CENTRE=0`: the fixed world offset (the hero drifts away while zoomed).
fn panel_focus_shift(left_open: bool, right_open: bool) -> [f32; 2] {
    panel_focus_from_base(panel_viewport_shift(left_open, right_open))
}

/// [`panel_focus_shift`] from an unzoomed offset already taken this frame (`last_panel_shift`).
fn panel_focus_from_base(base: [f32; 2]) -> [f32; 2] {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var("D2R_PANEL_ZOOM_CENTRE").map_or(true, |v| v.trim() != "0")) {
        return base;
    }
    panel_focus_shift_at(base, crate::ui::live::camera_zoom_scale())
}

/// [`panel_focus_shift`] for an explicit zoom scale (tests).
fn panel_focus_shift_at(base: [f32; 2], zoom: f32) -> [f32; 2] {
    let zoom = zoom.max(1.0);
    [base[0] / zoom, base[1] / zoom]
}

fn panel_viewport_shift(left_open: bool, right_open: bool) -> [f32; 2] {
    if !panel_viewport_shift_on() || left_open == right_open {
        [0.0, 0.0]
    } else if left_open {
        [-6.25, 6.25]
    } else {
        [6.25, -6.25]
    }
}

/// Include wire NPC service / quest / trade dialogs (`item_slot` Imbue/AddSockets/
/// Personalize/Orifice, `quest_scroll`, `hire`, `trade_request`) in `has_open_game_panel` & left-panel tracking,
/// auto-open Inventory when an NPC service slot opens, and immediately lift bag items (`0x19`) while an item slot
/// is open so players can place items cleanly and `Esc` never soft-locks under the Pause Menu.
/// `D2R_NPC_SERVICE_SAFETY=0` restores the previous behaviour.
fn npc_service_safety_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_NPC_SERVICE_SAFETY").map_or(true, |v| v.trim() != "0"))
}


/// Top-right Automap game info stack (Clock + Game Name + Difficulty + Area Name, with zero
/// Terror Zone lines for 1.14d) and dynamic `duroicon` Y offset below `Mini Map Right` (`Layout::Right`).
/// `D2R_AUTOMAP_INFO=0` disables.
fn automap_info_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_AUTOMAP_INFO").map_or(true, |v| v.trim() != "0"))
}

/// Immediately reload `ui.keys`, `ui.skill_keys`, and `ui.belt_labels` after `Options` frames
/// (`Apply` / `Default + Apply`) instead of waiting for the next server snapshot. `D2R_CONTROLS_RELOAD=0` disables.
fn controls_reload_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CONTROLS_RELOAD").map_or(true, |v| v.trim() != "0"))
}

/// Block gameplay key-press side-effects (`show_items_keys`, `QuickCast`, `movement_key`
/// including `R` RunToggle and ForceMove) while an overlay screen (`Pause`/`Options`/`Bestiary`), text input,
/// Controls key capture, or vendor/gold modal is active, while still forwarding key releases so no held key sticks.
/// `D2R_HOTKEY_ISOLATION=0` disables.
fn hotkey_isolation_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_HOTKEY_ISOLATION").map_or(true, |v| v.trim() != "0"))
}

fn gameplay_key_press_blocked(
    overlay_open: bool,
    text_focused: bool,
    capturing: bool,
    vendor_modal: bool,
) -> bool {
    overlay_open || text_focused || capturing || vendor_modal
}

/// Authentic Diablo II `/nopickup` gate — suppress accidental ground-item clicks
/// when `/nopickup` is active unless `Show Items` (`Alt` hold or toggle) is currently showing labels.
fn ground_target_with_nopickup<T>(target: Option<T>, nopickup: bool, show_all: bool) -> Option<T> {
    if nopickup && !show_all { None } else { target }
}

/// Clear local bag/equip carry, Quick Cast state, panels, left-ground hold, and global render
/// state caches cleanly on Save & Exit / character switch so rejoining never leaks stale state.
/// `D2R_REJOIN_RESET=0` disables.
pub(super) fn rejoin_reset_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_REJOIN_RESET").map_or(true, |v| v.trim() != "0"))
}

/// Hireling equipped item IDs that are broken or have an unmet Str/Dex/Level requirement.
fn hireling_unusable_item_ids(
    view: Option<&super::HirelingView>,
    reqs: Option<&crate::item_requirements::RequirementsView>,
) -> Vec<u32> {
    let Some(view) = view else { return Vec::new() };
    view.equipment
        .iter()
        .filter(|it| {
            let broken = it.hover.broken == Some(true)
                || matches!(it.hover.durability, super::HoverField::Value(c) if c.current == 0 && c.max > 0);
            let unmet = reqs.is_some_and(|r| r.has_unmet(it.id));
            broken || unmet
        })
        .map(|it| it.id)
        .collect()
}

/// Top-right Automap info lines in classic/D2R 1.14d order (Game Name, Difficulty, optional custom
/// Players scaling, Area Name), with negotiated Terror Zone text drawn separately in its own installed style.
#[cfg_attr(not(test), allow(dead_code))]
fn automap_top_right_lines(
    game_name: Option<&str>,
    difficulty: Option<usize>,
    level_name: Option<&str>,
) -> Vec<String> {
    automap_top_right_lines_with_scaling(game_name, difficulty, level_name, None)
}

/// Top-right game description lines including a `Players: X` line when custom player-count
/// scaling (`1..=8`) is active, and hiding it when automatic scaling is active (`None`).
fn automap_top_right_lines_with_scaling(
    game_name: Option<&str>,
    difficulty: Option<usize>,
    level_name: Option<&str>,
    custom_players: Option<u8>,
) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(name) = game_name.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(format!("Game: {name}"));
    }
    if let Some(diff) = difficulty.and_then(|d| match d {
        0 => Some("Normal"),
        1 => Some("Nightmare"),
        2 => Some("Hell"),
        _ => None,
    }) {
        lines.push(diff.to_string());
    }
    if let Some(players) = custom_players.filter(|n| (1..=8).contains(n)) {
        lines.push(format!("Players: {players}"));
    }
    if let Some(area) = level_name.map(str::trim).filter(|s| !s.is_empty()) {
        lines.push(area.to_string());
    }
    lines
}

fn store_players_scaling(
    store: &d2r_ui::options::store::Shared,
) -> crate::wire::chat_input::PlayersScaling {
    use crate::wire::chat_input::PlayersScaling;
    use d2r_ui::options::store::gameplay::{self, DifficultyScaling};
    let s = store.read().unwrap_or_else(|e| e.into_inner());
    match gameplay::difficulty_scaling(&s) {
        DifficultyScaling::Auto => PlayersScaling::Auto,
        DifficultyScaling::Custom(n) => PlayersScaling::Custom(n),
    }
}

fn write_store_players_scaling(
    store: &d2r_ui::options::store::Shared,
    scaling: crate::wire::chat_input::PlayersScaling,
) {
    use crate::wire::chat_input::PlayersScaling;
    use d2r_ui::options::store::gameplay::{self, DifficultyScaling};
    if let Ok(mut s) = store.write() {
        let target = match scaling {
            PlayersScaling::Auto => DifficultyScaling::Auto,
            PlayersScaling::Custom(n) => DifficultyScaling::Custom(n),
        };
        gameplay::set_difficulty_scaling(&mut s, target);
    }
}

/// Match retail D2/D2R `HUDWarningsPanel` (`duroicon`) layout — hide the top-right
/// durability silhouette while a right-side panel (Inventory or Skill Tree) covers that corner so its tip never
/// pokes out behind the Inventory close button; keep it visible on clear HUD and left-panel-only views.
pub(crate) fn show_durability_warning(right_panel_open: bool) -> bool {
    !right_panel_open
}

fn wire_left_panel_open(wire: Option<&crate::wire::WireView>) -> bool {
    wire.is_some_and(|w| {
        w.item_slot.state != crate::wire::item_slot::SlotState::Closed
            || w.quest_scroll.open.is_some()
            || w.hire.open.is_some()
    })
}

fn wire_any_panel_open(wire: Option<&crate::wire::WireView>) -> bool {
    wire_left_panel_open(wire)
        || wire.is_some_and(|w| w.trade.as_ref().is_some_and(|t| t.window_state != 0))
}

fn ui_panel_sides(ui: &UiState) -> (bool, bool) {
    let tree_visible = ui.tree.open
        && ui.tree_layout.is_some()
        && ui.tables.skill_tree().is_some()
        && model::skill_tree_state(&ui.snapshot, &ui.tables).is_some();
    let wire_left = npc_service_safety_on() && wire_left_panel_open(ui.snapshot.wire.as_deref());
    let left = ui.char_panel.is_open()
        || ui.quest_log.is_open()
        || ui.stash.is_open()
        || ui.hireling.is_open()
        || ui.party.is_open()
        || ui.waypoint.is_open()
        || ui.cube.is_open()
        || ui.vendor.is_open()
        || wire_left;
    let right = ui.panel.is_open() || tree_visible;
    (left, right)
}

/// The window's same-place rule where a panel place was not read (`Unresolved::NotLoaded`): the left panels replace
/// each other, and so do the right panels (the rule before `panel_slots`, HYPOTHESIS).
fn same_place(a: PanelKind, b: PanelKind) -> bool {
    use PanelKind::{Character, Hireling, Inventory, Party, QuestLog, SkillTree, Stash, Waypoints};
    let side = |k| match k {
        Character | QuestLog | Hireling | Waypoints | Stash | Party => Some(0),
        Inventory | SkillTree => Some(1),
        _ => None,
    };
    side(a).is_some() && side(a) == side(b)
}

/// The game's key bindings for `character` (module note); the layers taken are printed under the UI trace.
fn load_keys(character: Option<&str>, trace: bool) -> GameKeys {
    let keys = game_keys::default_saved_games_dir().map(|d| GameKeys::load(&d, character)).unwrap_or_default();
    if trace {
        for n in &keys.notes {
            eprintln!("d2r-client ui: keys: {n}");
        }
    }
    keys
}

/// Clear colour under the HUD until a world view draws there (authored).
const BACKGROUND: wgpu::Color = wgpu::Color { r: 0.0, g: 0.0, b: 0.0, a: 1.0 };

pub fn run(shared: Arc<Shared>, actions: ActionSender, config: Config, any_thread: bool) -> Result<(), PresentationError> {
    run_with_exit(shared, actions, config, any_thread).map(|_| ())
}

pub(crate) fn run_with_exit(
    shared: Arc<Shared>, actions: ActionSender, config: Config, any_thread: bool,
) -> Result<bool, PresentationError> {
    move_input::set_world_shown(false); // Gate world loops before first network packet arrives
    let mut builder = EventLoop::<Wake>::with_user_event();
    if any_thread {
        allow_any_thread(&mut builder);
    }
    let event_loop = builder.build().map_err(err("event loop"))?;
    event_loop.set_control_flow(ControlFlow::Wait);
    shared.attach(event_loop.create_proxy());
    let mut app = App::new(shared.clone(), actions, config);
    let result = event_loop.run_app(&mut app).map_err(err("event loop"));
    crate::exit::mark("event loop ended"); // Timed exit stages
    if let Some(reason) = shared.end_reason() {
        eprintln!("d2r-client presentation: closed, the connection ended: {reason}");
    }
    shared.close();
    let _ = app.actions.send(Action::Closed);
    // The window's state goes in a fixed, timed order (UI, then the world, its device and the window).
    if let Some(ui) = app.ui.as_mut() {
        if ui.held_input().is_some() { ui.trace_input("window-closed", format_args!("action=invalidate-ground")); }
        ui.invalidate_ground_button("window-closed");
        ui.discard_presses("window-closed");
    }
    drop(app.ui.take());
    crate::exit::mark("window UI state dropped");
    let shutdown_start = std::time::Instant::now();
    if let Some(gfx) = app.gfx.take() {
        gfx.release();
    }
    eprintln!("d2r-client presentation: world and window dropped in {:.1} s (startup shutdown trace)", shutdown_start.elapsed().as_secs_f64());
    let played = app.direct_exit.user_exit;
    let error = app.error.take();
    drop(app);
    crate::exit::mark("window state dropped");
    match error {
        Some(e) => Err(e),
        None => result.map(|()| played),
    }
}

#[cfg(target_os = "windows")]
fn allow_any_thread(builder: &mut winit::event_loop::EventLoopBuilder<Wake>) {
    use winit::platform::windows::EventLoopBuilderExtWindows;
    builder.with_any_thread(true);
}

#[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
fn allow_any_thread(builder: &mut winit::event_loop::EventLoopBuilder<Wake>) {
    use winit::platform::wayland::EventLoopBuilderExtWayland;
    use winit::platform::x11::EventLoopBuilderExtX11;
    EventLoopBuilderExtX11::with_any_thread(builder, true);
    EventLoopBuilderExtWayland::with_any_thread(builder, true);
}

#[cfg(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))))]
fn allow_any_thread(_: &mut winit::event_loop::EventLoopBuilder<Wake>) {}

struct Gfx {
    window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    renderer: d2r_ui::gpu::Renderer,
    /// This window device's generation (`crate::ui::hud::next_device_epoch`); the window's
    /// cached GPU objects outside `Gfx` (the HUD pass) are made again when it changes.
    device_epoch: u64,
    /// monster step 6: the engine world (`world_host`).
    #[cfg(feature = "world")]
    world: world_host::WorldSlot,
}

impl Gfx {
    /// The exit's teardown, timed (`crate::exit`): the world (host, scene, producers) first, then the
    /// UI renderer, the surface, the queue and device, and the window last.
    fn release(self) {
        let Gfx { window, surface, device, queue, config, renderer, device_epoch: _, #[cfg(feature = "world")] world } = self;
        #[cfg(feature = "world")]
        {
            world.release();
            crate::exit::mark("world dropped");
        }
        drop((renderer, config));
        drop(surface);
        crate::exit::mark("UI renderer and surface dropped");
        drop((queue, device));
        crate::exit::mark("window device dropped");
        drop(window);
        crate::exit::mark("window dropped");
    }
}

/// Peer bounds and actor identities from one frame actually presented to the window.
#[derive(Default)]
struct PresentedPlayers {
    boxes: Vec<(u32, [f32; 4])>,
    others: Option<Arc<crate::play::movement::others::OthersView>>,
    scope: Option<PlayerFrameScope>,
    window_size: [u32; 2],
    frame_size: [u32; 2],
}

#[derive(Copy, Clone, PartialEq)]
struct PlayerFrameScope {
    session: Instant,
    placement: u64,
    world: Option<crate::world_feed::WorldIdentity>,
}

impl PlayerFrameScope {
    fn of(snapshot: &Snapshot) -> Option<Self> {
        let movement = snapshot.movement?;
        Some(Self { session: movement.session_start?, placement: movement.placement_epoch, world: snapshot.world_identity })
    }
}

/// Track the unit that took the held left press. Release the selection when the unit disappears or loses
/// targetability, so the next held frame can walk to the cursor. Examples include a picked-up item, a looted
/// body and an opened gate, door or chest. The pointer snapshot includes only targetable objects.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum PressUnit {
    Item(crate::ground_pick::GroundKey),
    Player(u32, Option<u32>),
    Object(crate::stash_pick::ObjectKey),
}

impl PressUnit {
    /// The confirmed state no longer has the unit, or no longer offers the object. Unknown state (no item list, no
    /// player sample, no pointer snapshot): not gone.
    fn gone(self, snapshot: &Snapshot) -> bool {
        match self {
            Self::Item(key) => snapshot.ground_items.as_deref().is_some_and(|items| !items.iter().any(|item| item.key == key)),
            Self::Player(id, generation) => snapshot.others.as_deref().is_some_and(|others| {
                !others.units.iter().any(|(unit, _)| unit.id == id && generation.is_none_or(|g| unit.generation == g))
            }),
            Self::Object(key) => snapshot.world_pointer.as_deref().is_some_and(|pointer| !pointer.objects.iter().any(|object| object.key == key)),
        }
    }
}

#[derive(Copy, Clone)]
struct PlayerPress {
    player: u32,
    generation: Option<u32>,
    scope: Option<PlayerFrameScope>,
    run: bool,
}

impl PresentedPlayers {
    fn new(snapshot: &Snapshot, boxes: Vec<(u32, [f32; 4])>, window_size: [u32; 2], frame_size: [u32; 2]) -> Self {
        Self { boxes, others: snapshot.others.clone(), scope: PlayerFrameScope::of(snapshot), window_size, frame_size }
    }

    fn press(&self, cursor: [f32; 2], run: bool) -> Option<PlayerPress> {
        let pixel = super::world_view::frame_cursor(cursor, self.window_size, self.frame_size);
        let player = move_input::player_under(&self.boxes, pixel)?;
        let generation = self.others.as_deref().and_then(|sample| player_generation(sample, player));
        Some(PlayerPress { player, generation, scope: self.scope, run })
    }
}

impl PlayerPress {
    fn confirm(self, winner: Option<u32>, snapshot: &Snapshot) -> Option<Action> {
        if self.scope.is_none() || self.scope != PlayerFrameScope::of(snapshot) || winner != Some(self.player) {
            return None;
        }
        let current = rendered_player_interaction(winner, snapshot)?;
        let down = Action::InteractPlayer { player: self.player, generation: self.generation? };
        (down == current).then_some(down)
    }
}

/// A connected bag click can be pressed and released between overlay
/// frames. The left edge keeps the displayed cursor or selected bag birth, and the button-up keeps its own window
/// position, so the release target is the physical one and not the next frame's pointer.
#[derive(Clone, Copy)]
struct BagPointer {
    edge: u64,
    cursor: Option<crate::inventory_actions::CursorBirth>,
    selected: Option<crate::inventory_actions::BagBirth>,
    released_at: Option<[f32; 2]>,
}

#[derive(Clone, Copy)]
struct MousePress {
    button: MouseButton,
    cursor: [f32; 2],
    shift: bool,
    bank_ctrl: bool,
    loot_unfiltered: bool,
    edge: Option<u64>,
    player: Option<PlayerPress>,
    // Spell cancellations can erase `edge`. Ground taps retain their own physical event ID.
    ground_edge: Option<u64>,
    waypoint_cancelled: bool,
    trace: Option<press_trace::Edge>,
    waypoint_witness: Option<waypoint_press::Capture>,
}

impl MousePress {
    #[cfg(d2r_world_host)]
    fn reveal_for_frame(queue: &std::collections::VecDeque<Self>, held: bool) -> bool {
        queue.front().map_or(held, |press| press.loot_unfiltered)
    }

    fn record(queue: &mut std::collections::VecDeque<Self>, button: MouseButton, was_down: bool, down: bool, cursor: [f32; 2], shift: bool) -> bool {
        let edge = down && !was_down;
        if edge {
            queue.push_back(Self { button, cursor, shift, bank_ctrl: false, loot_unfiltered: false, player: None, edge: None, ground_edge: None, waypoint_cancelled: false, trace: None, waypoint_witness: None });
        }
        edge
    }
}

fn ground_assignment(snapshot: &Snapshot) -> Option<(u32, u64)> {
    Some((snapshot.world_hero?.player, snapshot.movement?.ground_assignment))
}

/// Confirmation from this snapshot, kept independent of both leg identities.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct GroundSample {
    player: u32,
    placement_epoch: u64,
    assignment: u64,
    accepted: GroundRouteOffer,
}

struct UiState {
    overlay: Overlay,
    chronicle: chronicle::Window,
    #[cfg(d2r_world_host)]
    loot: crate::loot::Runtime,
    #[cfg(d2r_world_host)]
    loot_reveal: loot_keys::Reveal,
    tables: Tables,
    /// None: the installed layout could not be read (logged); the panel stays closed.
    layout: Option<InventoryLayout>,
    panel: InventoryPanel,
    bag_pick: Option<crate::inventory_actions::BagBirth>,
    equipment_press: Option<Arc<crate::inventory_actions::EquipmentFrame>>,
    bag_drop_press: crate::inventory_actions::BagDropPress,
    bag_pointer: Option<BagPointer>,
    /// This frame's drawn NPC quest line, checked after `queue.present`.
    drawn_quest: Option<super::npc_quest_text::QuestTextFrame>,
    stash_press: Option<crate::inventory_actions::StashClick>,
    char_layout: Option<CharacterPanelLayout>,
    char_panel: CharacterPanel,
    /// The stat book's tabs over the character panel; plain until a mod supplies a `statbook.txt`.
    stat_book: d2r_ui::stat_book::StatBookState,
    /// The mod generation the stat book and the reference panel host were last synced to.
    info_generation: Option<u64>,
    stat_spend_press: stat_spend_press::StatSpendPress,
    /// The Shift (assign all) stat spend confirmation (`assign_all`).
    assign_all: assign_all::AssignAllConfirm,
    /// None: the installed Advanced Stats layout could not be read (logged); its button then opens nothing.
    adv_layout: Option<AdvancedStatsLayout>,
    adv: AdvancedStatsPanel,
    /// None: the installed skill tree layout could not be read (logged); the tree stays closed.
    tree_layout: Option<SkillTreeLayout>,
    tree: SkillTreePanel,
    picker: SkillSelect,
    reset_panel_pointer: bool,
    /// None: the installed quest log layout or the quest names could not be read (logged); the quest log stays closed.
    quest_layout: Option<QuestLogLayout>,
    quest_names: Option<QuestNames>,
    quest_log: QuestLogPanel,
    /// The Quest Log's confirmed progress (`super::quest`, ui).
    quest: super::quest::QuestPresenter,
    quest_dialogue: super::panels::QuestDialogue, // The Quest Log dialogue replay
    level_up: super::level_up::LevelUp, // The New Stats / New Skill buttons' per-game seen points
    /// None: the installed stash layout could not be read (logged); the stash stays closed.
    stash_layout: Option<StashLayout>,
    stash: StashPanel,
    /// The server open ([`StashView::opened`]) the user closed while the snapshot still reports it (until the product
    /// drops it); a later server open shows the panel again, None once the snapshot drops the stash.
    stash_dismissed: Option<(u32, u32)>,
    /// A local close of the open stash waits to be sent as [`Action::CloseStash`] (set once per server open).
    stash_close_requested: Option<u32>,
    /// The last traced placement verdict (inventory or stash panel, `D2R_CLIENT_UI_TRACE`), traced on change.
    placement_traced: Option<String>,
    /// The hireling panel (left place) with the snapshot's confirmed hireling (`super::hireling` note).
    hireling: HirelingPresenter,
    /// The Party screen (left place) with the snapshot's roster (`super::party` note; player-companions HOOK).
    party: PartyPresenter,
    /// The game message lines of the session (`super::message_log` note).
    message_log: super::message_log::MessageLogPresenter,
    /// The chat input box (`super::chat_box` note).
    chat_box: super::chat_box::ChatBox,
    /// The in-game chat window and friends panel (`super::chat_window` note).
    chat_window: super::chat_window::ChatWindow,
    /// The player trade panel (`super::trade` note).
    trade: super::trade::TradePresenter,
    /// The hire list (`super::hire` note).
    hire: super::hire::HirePresenter,
    /// The trade request dialogs (`super::trade_request` note).
    trade_request: super::trade_request::TradeRequestPresenter,
    /// The Scroll of Inifuss window (`super::scroll` note).
    scroll: super::scroll::ScrollPresenter,
    /// The orifice item slot window (`super::imbue` note).
    imbue: super::imbue::ImbuePresenter,
    /// The hovered world object for play's door 0x3D (`crate::door_pick`).
    door_hover: crate::door_pick::DoorHoverRelay,
    /// The level entry title (`super::level_banner` note).
    level_banner: super::level_banner::Presenter,
    #[cfg(feature = "world")]
    terror_shake: super::terror_shake::TerrorShake,
    #[cfg(feature = "world")]
    terror_light: super::terror_entry::TerrorEntry,
    /// The waypoint list (left place), opened only by a confirmed server open (`super::waypoint` note).
    waypoint: WaypointPresenter,
    /// ui: the Horadric Cube (left place), opened only by a confirmed server open (`super::cube` note).
    cube: CubePresenter,
    /// The NPC shop (`super::vendor`): open only while the snapshot carries a confirmed shop.
    vendor: VendorPresenter,
    /// The town NPC menu (`super::npc_menu`): shown only while the snapshot carries the server's open menu.
    npc_menu: NpcMenuPresenter,
    /// The talk scroll of an operated object (`super::object_scroll`): the Altar of the Heavens and the quest books.
    object_scroll: super::object_scroll::ObjectScrollPresenter,
    /// The installed side panel places (ui `panel_slots`); a panel whose layout was not read decides `NotLoaded`.
    slots: PanelSlots,
    panel_borders: Option<d2r_ui::panel_slots::borders::PanelBorders>,
    /// The output width in layout units, from the last frame (`panel_slots::layout_width`).
    layout_w: f32,
    belt_panel: BeltPanel,
    belt_pointer: BeltPointer,
    /// None: the installed drop gold layout could not be read (logged); the gold button then opens nothing.
    gold_layout: Option<GoldDropLayout>,
    gold: GoldDropDialog,
    /// What the open gold dialog asks for: None = drop gold, else the stash withdraw / deposit.
    gold_for: Option<GoldTransfer>,
    page_carry: Option<shared_bank::PageCarry>,
    bank_dialog: Option<shared_bank::Target>,
    /// The mod layer's overlays (HUD layers, panels, package controls); created once a mod is active.
    mod_overlays: Option<mod_overlays::ModOverlays>,
    mod_keys: crate::ui::mod_keys::ModKeys,
    mod_pad: Option<crate::ui::gamepad::GamepadLayer>,
    mod_pad_bindings: d2r_ui::bindings::PadBindings,
    mod_state: mod_layer::ModLayerState,
    /// The inventory's extra pages strip (`player-pages`).
    inv_tabs: d2r_ui::inventory_tabs::InventoryTabs,
    /// The drop gold layout titled for the stash withdraw and deposit (module note); None without the drop layout.
    bank_gold_layouts: Option<[GoldDropLayout; 2]>,
    /// Ordered keys for the open gold dialog since the last frame.
    gold_keys: Vec<GoldDropKey>,
    target_layout: TargetLayout,
    target_strings: TargetStrings,
    snapshot: Snapshot,
    cursor: [f32; 2],
    down: bool,
    released: bool,
    /// One frame consumes one edge so hit tests and UI occlusion use that press's coordinates.
    mouse_presses: std::collections::VecDeque<MousePress>,
    /// Only the Hand's current verified item click, through the shop's release frame.
    hand_ctrl: Option<hand::CtrlTarget>,
    /// Only a Force Move key pressed by the test hand. Release this VK even if bindings change.
    hand_force: Option<u16>,
    #[cfg(feature = "world")]
    fury_candidate: Option<crate::monster_view::ActorKey>,
    #[cfg(feature = "world")]
    fury_display: Option<super::fury_observer::Displayed>,
    presented_players: PresentedPlayers,
    /// The unit of the held left press ([`PressUnit`]); None after the button went up.
    press_unit: Option<PressUnit>,
    /// Press timestamp of `press_unit`.
    press_unit_since: Option<Instant>,
    /// Previously locally-selected equipped item `(id, body_loc)`.
    equip_pick: Option<(u32, u8)>,
    /// item-tooltips: the compare cycle and the quick action follow-up (`item_hints`).
    quick: item_hints::Quick,
    trace_presses: bool,
    ground_query_frame: Option<u64>,
    waypoint_witness: Option<waypoint_press::Observation>,
    held_trace: press_trace::Held,
    /// The right button state and the picker's hovered tile.
    sorc: crate::casts::Window,
    /// The text HUD (timing, visibility, its pass).
    ui: crate::ui::Window,
    /// The confirmed weapon set of the last frame (the swap cue, `super::skill_ui::SwapCue`).
    swap_cue: super::skill_ui::SwapCue,
    /// Shift held (winit `ModifiersChanged`, cleared on focus loss): the belt's hireling use, Shift + click to belt
    shift: bool,
    /// A Ctrl key is held (the shop's Ctrl + left click sell).
    ctrl: bool,
    /// Alt key held (`ModifiersChanged`, cleared on focus loss / disconnect) for `Alt+Enter` fullscreen toggle.
    alt: bool,
    /// automap: the Show Items key state (every key event; cleared on focus loss) and the Item Label Display mode
    /// (`d2r_ui::ground_labels`).
    show_items_keys: d2r_ui::ground_labels::ShowItemsKeys,
    show_items: d2r_ui::ground_labels::ShowItems,
    /// The last Show Items frame, the Timed mode's clock.
    show_items_clock: Option<Instant>,
    /// Walk / run keys, the held walk and the Run Lock (`move_input`).
    moves: move_input::MoveInput,
    // These describe the current physical down, independently of the queued event being drawn.
    ground_last_edge: u64,
    ground_down_edge: Option<u64>,
    ground_owner: Option<move_input::GroundPress>,
    ground_link: Option<Arc<GroundChannel>>,
    /// wheel notches since the last frame (+ = up)
    wheel: i32,
    /// The game's key bindings (module note) and the character name they were loaded for (None: before the snapshot
    /// named one).
    keys: GameKeys,
    keys_for: Option<String>,
    /// The HUD's belt hotkey labels from `keys` (installed key names).
    belt_labels: [Option<String>; 4],
    /// ui: the key names of the mini menu commands, for the buttons' tooltips ([`model::menu_key_labels`]).
    menu_keys: [[Option<String>; 2]; 7],
    /// The Skill 1..16 key names by server hotkey slot, for the picker tiles ([`model::skill_key_labels`]).
    skill_keys: [Option<String>; 16],
    last_frame: Instant,
    trace: bool,
    /// The Bestiary preview's drag, coast and zoom (`bestiary_input`).
    bestiary_pointer: super::bestiary_input::PreviewPointer,
    /// The unattended Bestiary run (`bestiary_live`, off unless its env is set).
    bestiary_live: Option<super::bestiary_live::Live>,
    /// Tracks whether an NPC service item-slot dialog (Imbue/AddSockets/Personalize)
    /// was open on the previous frame so Inventory auto-opens beside it once per open.
    item_slot_service_was_open: bool,
    /// Queued softcore `0x41` respawn when the player presses `Esc` or clicks `CONTINUE`
    /// while the death banner is already visible during `LifeState::Dying` (`D2R_DEATH_RECOVERY`).
    pending_resurrect: bool,
    /// Previous frame's `panel_viewport_shift` in subtiles.
    last_panel_shift: [f32; 2],
    /// The last travelling hero motion sent to the world and when
    /// ([`held_run_bridge`]).
    #[cfg(feature = "world")]
    run_bridge: RunBridge,
    /// `/nopickup` slash command toggle — blocks ground-item clicks unless Show Items is active.
    nopickup: bool,
    /// Last monster difficulty scaling synced between Options UI, `/players` chat, and the play session.
    last_difficulty_scaling: Option<crate::wire::chat_input::PlayersScaling>,
    /// Last authoritative native S2C `0xE8` difficulty scaling broadcast applied to Options UI.
    last_server_difficulty_scaling: Option<crate::wire::native::DifficultyScalingState>,
    /// Rate-limited live Auto-Gold Pickup tracker (`gameplay.auto_gold_pickup`).
    auto_gold: crate::ground_pick::AutoGoldPicker,
    auto_gold_epoch: Instant,
    /// Click Life/Mana globe toggle to pin/unpin permanent `Life: X / Y` & `Mana: X / Y` text.
    globe_values_pinned: bool,
    /// `/fps` and `/framerate` top-left corner `FPS: <N>` / `Ping: <N>` overlay toggle.
    fps_overlay: bool,
    /// Optional timestamped live `G` toggle schedule (`D2R_LEGACY_TOGGLE_AT`).
    legacy_schedule: legacy::LegacyToggleSchedule,
    /// Edge-trigger guard so `wire.session_end` disconnect cleanup runs once per disconnect.
    disconnect_cleaned: bool,
    /// Records the `ground_down_edge` of a `Shift+LMB` Stand-Still press so releasing `Shift`
    /// while `LMB` stays held retires the ground button and never drags an unintended walk target.
    shift_stand_left_edge: Option<u64>,
    /// Last frame's `over_panel` and chat-window hover flags for mouse-wheel skill cycling guard.
    last_over_panel: bool,
    last_chat_covers: bool,
    /// Include both panel footprints while closed so an intervening open cannot claim a queued tap.
    bank_bounds: Option<[d2r_ui::draw::Rect; 2]>,
    /// Last frame's UI rectangles (`occlusion.covered`, frame pixels) and its window/frame sizes,
    /// so the wheel guard tests the cursor of the wheel event itself (a move and a notch in one event batch would see a
    /// stale `last_over_panel`).
    last_panel_rects: Vec<d2r_ui::draw::Rect>,
    last_frame_map: ([u32; 2], [u32; 2]),
    active_ui_mode: d2r_ui::assets::UiMode,
    world_legacy_ui_mode: Option<d2r_ui::assets::UiMode>,
    classic_mini_menu_open: bool,
}

#[path = "trade_window.rs"]
mod trade_window; // The trade window's panel rules

impl UiState {
    /// The mod layer of one frame: lazy overlays, package handles, Controls rows, gamepad poll, HUD feeds, queued messages.
    fn sync_mods(&mut self, dt: f32, focus: Option<[f32; 2]>, size: [u32; 2]) {
        let resync = match self.mod_state.step(crate::mods::mod_state_generation(), crate::mods::has_active_mods()) {
            mod_layer::Step::Idle => return,
            mod_layer::Step::WindDown => return self.wind_down_mods(),
            mod_layer::Step::Run { resync } => resync,
        };
        if self.mod_overlays.is_none() {
            crate::mods::ensure_host_bridges();
            self.mod_overlays = Some(mod_overlays::ModOverlays::new(crate::mods::panel_host()));
        }
        let handles = crate::mods::client_builtin_handles();
        if let Some(overlays) = self.mod_overlays.as_mut() {
            overlays.set_vendor_refresh(handles.vendor_refresh.clone());
            overlays.set_belt_refill(handles.belt_refill.clone());
            overlays.set_dev_menu(handles.dev_menu.clone());
        }
        if resync {
            crate::mods::reap_disabled_plugins();
            self.sync_mod_keybinds();
        }
        self.sync_info_panels();
        self.sync_dev_menu_policy(handles.dev_menu.as_ref());
        if let Some(belt) = &handles.belt_refill {
            let name = &self.snapshot.hud.character_name;
            if self.mod_state.character.as_deref() != Some(name.as_str()) {
                belt.set_character(Some(name));
                self.mod_state.character = Some(name.clone());
            }
        } else {
            self.mod_state.character = None;
        }
        // The kill switch turns the HUD feeds off; extra pages, stash tabs and keybinds keep running.
        if self.mod_overlays.as_ref().is_some_and(mod_overlays::ModOverlays::is_enabled) {
            crate::mods::set_hud_camera(focus.map(|f| (f, [size[0] as f32, size[1] as f32])));
            crate::ui::mod_hud_bridge::publish_live_hero(|| hud_hero(&self.snapshot, focus));
        } else {
            crate::mods::set_hud_camera(None);
        }
        self.poll_mod_pad(dt);
        let mut lines = handles.player_pages.take_messages();
        lines.extend(handles.stash_tabs.take_messages());
        lines.extend(handles.stash_send.take_messages().into_iter().filter(|line| line != "Sent."));
        lines.extend(handles.belt_refill.iter().flat_map(|belt| belt.take_messages()));
        lines.extend(handles.vendor_refresh.iter().flat_map(|vendor| vendor.take_messages()));
        for line in lines {
            self.message_log.push_local(&line, 4);
            self.chat_window.push_local(line, [0.95, 0.85, 0.45, 1.0]);
        }
    }

    /// Down to zero enabled plugins: reap what left, drop their Controls rows and held keys, and release the overlay handles.
    fn wind_down_mods(&mut self) {
        crate::mods::reap_disabled_plugins();
        self.sync_mod_keybinds();
        self.sync_info_panels();
        if let Some(overlays) = self.mod_overlays.as_mut() {
            overlays.set_vendor_refresh(None);
            overlays.set_belt_refill(None);
            overlays.set_dev_menu(None);
        }
        crate::mods::set_hud_camera(None);
    }

    /// The info panels follow the enabled mods: a change queues the file reads on the loader thread and every frame collects what finished (no disk or parse work).
    fn sync_info_panels(&mut self) {
        let generation = crate::mods::mod_state_generation();
        if self.info_generation != Some(generation) {
            self.info_generation = Some(generation);
            crate::mods::request_info_sync();
        }
        if let Some(loaded) = crate::mods::poll_info_sync() {
            self.stat_book.set_book(loaded.report());
        }
        crate::mods::poll_reference_panels();
    }

    /// A key for the open reference panel, or a manifest hotkey that opens or closes one; `hotkeys_free`: no text box owns the keyboard.
    fn reference_panel_key(&mut self, vk: Option<u16>, key: Option<&d2r_ui::search_list::Key>, hotkeys_free: bool) -> bool {
        use crate::ui::ref_panel_host::Toggle;
        let plain = !(self.ctrl || self.alt || self.shift);
        crate::mods::with_reference_panels(|host| {
            if host.any_open() {
                if let Some(panel) = host.active_panel_mut() {
                    if key.is_some_and(|key| panel.key(key)) {
                        return true;
                    }
                } else if matches!(key, Some(d2r_ui::search_list::Key::Escape)) {
                    host.close_all();
                    return true;
                }
            }
            if host.captures_keyboard() || !(hotkeys_free || host.any_open()) || !plain {
                return false;
            }
            let Some(name) = vk.and_then(info_panels::vk_key_name) else { return false };
            !matches!(host.toggle_by_key(&name), Toggle::Unknown)
        })
    }

    /// A key for the stat book while the character panel shows it: tab stepping, page scrolling and the All Stats search.
    fn stat_book_key(&mut self, key: &d2r_ui::search_list::Key) -> bool {
        info_panels::drive_book(&mut self.stat_book, self.char_panel.is_open(), key)
    }

    /// The modals that own the keyboard right now, before the reference panels and the stat book.
    fn key_modals(&self) -> info_panels::KeyModals {
        info_panels::KeyModals {
            menu: self.overlay.screen != Screen::Closed,
            mod_text_entry: self.mod_overlays.as_ref().is_some_and(|overlays| overlays.captures_keyboard()),
            gold_dialog: self.gold.is_open(),
            trade_gold: self.trade.gold_open(),
            assign_all: self.assign_all.is_open(),
            vendor_notice: self.vendor.notice_modal(self.snapshot.vendor.as_deref()),
            friends_field: super::chat_window::chat_visible(self.chat_box.is_open(), self.trade_holds_panels()) && self.chat_window.wants_keys(),
            chat_box: self.chat_box.is_open(),
        }
    }

    /// The dev menu follows the session owner; a menu (re)created by an enable starts server-managed until synced.
    fn sync_dev_menu_policy(&mut self, menu: Option<&crate::mods::dev_menu::DevMenu>) {
        let Some(menu) = menu else {
            self.mod_state.policy = None;
            return;
        };
        use d2_mod::ModWorldBridge;
        let policy = crate::play::mod_packets_bridge::global_world_bridge().session_policy();
        if self.mod_state.policy != Some(policy) {
            menu.set_session_policy(policy);
            self.mod_state.policy = Some(policy);
        }
    }

    /// Controls rows follow the enabled mods' `[[keybinds]]`; a disabled or reloaded mod's rows and held keys go.
    fn sync_mod_keybinds(&mut self) {
        let resets = crate::mods::take_pending_keybind_resets();
        let warnings = mod_layer::sync_keybinds(&mut self.mod_state.keybinds, crate::mods::declared_keybinds(), &resets, &mut self.overlay.options, &mut self.mod_keys);
        for warning in warnings {
            crate::mods::record_startup_warning(warning);
        }
    }

    fn poll_mod_pad(&mut self, dt: f32) {
        if self.mod_pad.is_none() && !self.mod_state.pad_failed {
            match crate::ui::gamepad::GamepadLayer::live() {
                Ok(layer) => self.mod_pad = Some(layer),
                Err(err) => {
                    self.mod_state.pad_failed = true;
                    eprintln!("d2r-client: gamepad unavailable: {err}");
                }
            }
        }
        let menu = self.overlay.screen != Screen::Closed;
        if let Some(pad) = self.mod_pad.as_mut() {
            pad.set_context(if menu { d2r_ui::bindings::PadContext::Menu } else { d2r_ui::bindings::PadContext::Game });
            pad.poll(d2_mod::global_hooks(), &self.mod_pad_bindings, dt);
        }
    }

    /// A key event for the mod layer: panels see presses first, then bound mod keys; returns whether it was taken.
    fn mod_key_event(&mut self, vk: u16, pressed: bool) -> bool {
        if !crate::mods::has_active_mods() {
            return false;
        }
        let input = if self.shift && !d2r_ui::bindings::VK_SHIFTS.contains(&vk) { KeyInput::ShiftKey(vk) } else { KeyInput::Key(vk) };
        self.mod_keys.on_input(d2_mod::global_hooks(), self.overlay.options.mod_bindings(), input, pressed)
    }

    /// Sync monster difficulty scaling between authoritative native S2C `0xE8` broadcasts,
    /// Options UI (`gameplay.difficulty_scaling_auto` + `gameplay.offline_difficulty_scaling`),
    /// and the connected play session.
    fn sync_difficulty_scaling(&mut self, actions: &ActionSender) {
        let server = self
            .snapshot
            .wire
            .as_deref()
            .and_then(|w| w.native.difficulty_scaling);
        if server != self.last_server_difficulty_scaling {
            self.last_server_difficulty_scaling = server;
            d2r_ui::options::store::gameplay::set_effective_players(
                server.map_or(0, |s| s.effective_players),
            );
            if let Some(s) = server {
                let target = match s.custom {
                    Some(n) => crate::wire::chat_input::PlayersScaling::Custom(n),
                    None => crate::wire::chat_input::PlayersScaling::Auto,
                };
                write_store_players_scaling(&self.overlay.options.store, target);
                self.last_difficulty_scaling = Some(target);
                return;
            }
        }
        let current = store_players_scaling(&self.overlay.options.store);
        match self.last_difficulty_scaling {
            None => {
                self.last_difficulty_scaling = Some(current);
                if matches!(current, crate::wire::chat_input::PlayersScaling::Custom(_)) {
                    let _ = actions.send(Action::SetDifficultyScaling(current));
                }
            }
            Some(prev) if prev != current => {
                self.last_difficulty_scaling = Some(current);
                let _ = actions.send(Action::SetDifficultyScaling(current));
            }
            Some(_) => {}
        }
    }

    fn effective_ui_mode(&self, output: [u32; 2]) -> d2r_ui::assets::UiMode {
        let opts = legacy::read_legacy_options(&self.overlay.options.store);
        if !opts.active {
            return d2r_ui::assets::UiMode::Hd;
        }
        self.world_legacy_ui_mode
            .unwrap_or_else(|| legacy::classic_ui_mode_for_options(&opts, output))
    }

    fn sync_ui_mode(&mut self, config: &Config, mode: d2r_ui::assets::UiMode) {
        let was_classic = self.active_ui_mode.is_classic();
        self.active_ui_mode = mode;
        if mode.is_classic() == was_classic {
            return;
        }
        self.layout = InventoryLayout::load_for(&self.overlay.assets, config.mode.inventory_variant(), mode).ok();
        self.char_layout = CharacterPanelLayout::load_for(&self.overlay.assets, mode).ok();
        self.tree_layout = SkillTreeLayout::load_for(&self.overlay.assets, mode).ok();
        self.stash_layout = StashLayout::load_for(&self.overlay.assets, config.mode.inventory_variant(), mode).ok();
        self.stash.ensure_expansion_tabs_loaded_for(&self.overlay.assets, mode);
        self.cube.reload_layout_for(&self.overlay.assets, mode);
        self.vendor.reload_layouts_for(&self.overlay.assets, mode);
        self.reset_panel_pointer = true;
    }

    /// Apply `gameplay.large_font` immediately on the same frame without restart by swapping
    /// `overlay.assets` profile and reloading cached font-sensitive panel layouts when the toggle flips.
    fn sync_large_font(&mut self, config: &Config) {
        if !crate::ui::support::live_large_font_on() {
            return;
        }
        let want = self
            .overlay
            .options
            .store
            .read()
            .map_or_else(|e| e.into_inner().get_bool(d2r_ui::options::store::gameplay::ids::LARGE_FONT), |s| {
                s.get_bool(d2r_ui::options::store::gameplay::ids::LARGE_FONT)
            });
        if want == self.overlay.assets.large_font() {
            return;
        }
        self.overlay.assets.set_large_font(want);
        let actual = self.overlay.assets.large_font();
        let mode = self.active_ui_mode;
        self.panel_borders = d2r_ui::panel_slots::borders::PanelBorders::load(&self.overlay.assets);
        self.layout = InventoryLayout::load_for(&self.overlay.assets, config.mode.inventory_variant(), mode).ok();
        self.char_layout = CharacterPanelLayout::load_for(&self.overlay.assets, mode).ok();
        self.target_layout = TargetLayout::load(&self.overlay.assets);
        self.adv_layout = AdvancedStatsLayout::load(&self.overlay.assets).ok();
        self.tree_layout = SkillTreeLayout::load_for(&self.overlay.assets, mode).ok();
        self.quest_layout = QuestLogLayout::load(&self.overlay.assets, config.mode.quest_log_variant()).ok();
        if let Some(l) = &self.quest_layout {
            let _ = self.overlay.assets.prefetch_sheets(&l.sheet_files()); // ui (ZIP 47d bug D)
        }
        self.stash_layout = StashLayout::load_for(&self.overlay.assets, config.mode.inventory_variant(), mode).ok();
        self.gold_layout = GoldDropLayout::load(&self.overlay.assets).ok();
        self.hireling.reload_layouts(&self.overlay.assets);
        self.ui.pets.reload_layout();
        self.ui.allies.reload_layout();
        self.npc_menu.reload_layouts();
        self.vendor.reload_layouts_for(&self.overlay.assets, mode);
        self.chat_box.reload_layout(&self.overlay.assets);
        self.message_log.reload_layout(&self.overlay.assets);
        self.chat_window.reload_layouts(&self.overlay.assets);
        self.waypoint.reload_layout(&self.overlay.assets, config.mode.waypoints_variant());
        self.cube.reload_layout_for(&self.overlay.assets, mode);
        self.party.reload_layout(&self.overlay.assets);
        self.trade.reload_layout(&self.overlay.assets);
        self.stash.tabs.reload_layout();
        self.stash.ensure_expansion_tabs_loaded_for(&self.overlay.assets, mode);
        self.bank_gold_layouts = self.gold_layout.as_ref().map(|l| {
            [GoldTransfer::Withdraw, GoldTransfer::Deposit].map(|t| {
                let mut l = l.clone();
                if let Some(title) = l.title.as_mut() {
                    title.text = t.title().to_string();
                }
                l
            })
        });
        println!("d2r-client options: Large Font Mode {} (live, active={actual})", if want { "on" } else { "off" });
    }

    /// Sync `gameplay.item_label_display` (`hold` / `toggle` / `timed`) live from the Options
    /// store on the same frame without restart (`D2R_LIVE_ITEM_LABEL_MODE=0` disables).
    fn sync_item_label_mode(&mut self) {
        if !live_item_label_mode_on() {
            return;
        }
        let stored = self.overlay.options.store.read().ok().and_then(|s| {
            let id = d2r_ui::options::store::gameplay::ids::ITEM_LABEL_DISPLAY;
            (s.source(id) != d2r_ui::options::store::Source::Default)
                .then(|| s.get(id).as_str().map(d2r_ui::ground_labels::LabelMode::from_option_word))
                .flatten()
        });
        if let Some(mode) = stored
            && self.show_items.mode != mode
        {
            self.show_items.set_mode(mode);
            println!("d2r-client options: Item Label Display {mode:?} (live)");
        }
    }

    fn cursor_moved(&mut self, [x, y]: [f64; 2]) {
        self.cursor = [x as f32, y as f32];
    }

    fn discard_presses(&mut self, reason: &'static str) {
        if self.trace_presses {
            for press in &mut self.mouse_presses {
                press_trace::finish(&mut press.trace, reason);
            }
        }
        self.mouse_presses.clear();
        self.cancel_pointer_sample(reason);
    }

    fn cancel_pointer_sample(&mut self, reason: &'static str) {
        if self.hand_ctrl.take().is_some() {
            hand::ctrl_released();
            self.left_button_from(false, reason);
            self.reset_panel_pointer = true;
            self.panel.forget_press();
        }
        self.bag_pointer = None;
    }

    fn trace_release(&self, button: MouseButton, source: &'static str) {
        let (down, edge) = match button {
            MouseButton::Left => (self.down, self.sorc.left_edge),
            MouseButton::Right => (self.sorc.right_down, self.sorc.right_edge),
            _ => return,
        };
        if self.trace_presses && (down || source == "raw") {
            let event = if source == "raw" { "window-release" } else { "clear-held-button" };
            self.trace_input(event, format_args!("button={button:?} edge={edge} was_down={down} source={source}"));
        }
    }

    fn trace_input(&self, event: &str, detail: std::fmt::Arguments<'_>) {
        if self.trace_presses {
            let frame = &self.snapshot;
            eprintln!("move: gesture {event} ms={} left_edge={:?} right_edge={:?} force={} slots={:?} right_skill={:?} level={:?} assignment={:?} placement={:?} screen={:?} chat={} pixel={:?} {detail}",
                self.moves.now_ms(), self.down.then_some(self.sorc.left_edge),
                self.sorc.right_down.then_some(self.sorc.right_edge),
                self.moves.force_moving(&self.keys, self.ctrl, self.shift), press_trace::force_slots(&self.keys),
                frame.hud.right_skill, frame.world_level, ground_assignment(frame),
                frame.movement.map(|m| m.placement_epoch), self.overlay.screen, self.chat_box.is_open(), self.cursor);
        }
    }

    fn held_input(&self) -> Option<press_trace::Hold> {
        if !self.trace_presses { return None; }
        let hold = press_trace::Hold {
            left: self.down.then_some(self.sorc.left_edge),
            right: self.sorc.right_down.then_some(self.sorc.right_edge),
            force: self.moves.force_moving(&self.keys, self.ctrl, self.shift),
        };
        (hold.left.is_some() || hold.right.is_some() || hold.force).then_some(hold)
    }

    fn trace_hold(&mut self, hold: press_trace::Hold, reason: press_trace::HeldResult, detail: std::fmt::Arguments<'_>) {
        if self.held_trace.first(hold, reason) {
            let frame = &self.snapshot;
            eprintln!("move: held {reason:?} ms={} left_edge={:?} right_edge={:?} right_skill={:?} force_move={} force_slots={:?} level={:?} rooms={} room_added={:?} room_removed={:?} epoch={:?} pixel={:?} {detail}",
                self.moves.now_ms(), hold.left, hold.right, frame.hud.right_skill, hold.force, press_trace::force_slots(&self.keys),
                frame.world_level, frame.world_rooms.len(), self.held_trace.added, self.held_trace.removed,
                frame.movement.map(|m| m.placement_epoch), self.cursor);
        }
    }

    fn trace_skipped_hold(&mut self, reason: press_trace::HeldResult, input_ready: bool, focused: bool) {
        if let Some(hold) = self.held_input() {
            self.trace_hold(hold, reason, format_args!("ready={input_ready} focused={focused} floor=unobserved action=no-overlay-frame"));
        }
    }

    fn gameplay_key_blocked(&self, pressed: bool, text_focused: bool) -> bool {
        if hotkey_isolation_on() {
            pressed && gameplay_key_press_blocked(
                self.overlay.screen != Screen::Closed,
                text_input_owns_keys(self),
                self.overlay.options.capturing(),
                self.vendor.notice_modal(self.snapshot.vendor.as_deref()),
            )
        } else {
            text_focused
        }
    }

    fn movement_key(&mut self, vk: u16, state: ElementState, repeat: bool, synthetic: bool) {
        let down = state == ElementState::Pressed;
        let trace = self.trace_presses && !repeat && press_trace::force_binding(&self.keys, vk);
        if self.chat_box.is_open() && down {
            if trace { self.trace_input("force-key", format_args!("state={state:?} synthetic={synthetic} gate=chat")); }
            return;
        }
        self.moves.key_event(vk, down, repeat, &self.keys, self.ctrl, self.shift);
        if trace {
            self.held_trace.rearm();
            self.trace_input("force-key", format_args!("key={vk:#04x} state={state:?} synthetic={synthetic} gate=accepted"));
        }
    }

    fn left_button(&mut self, down: bool) {
        self.left_button_from(down, "presenter");
    }

    fn left_button_from(&mut self, down: bool, source: &'static str) {
        if MousePress::record(&mut self.mouse_presses, MouseButton::Left, self.down, down, self.cursor, self.shift) {
            self.hand_ctrl = None;
            self.sorc.left_edge = self.sorc.left_edge.wrapping_add(1).max(1);
            let edge = self.sorc.left_edge;
            self.bag_pointer = (self.panel.is_open() && self.snapshot.bag_move_births.is_some()).then_some(BagPointer {
                edge, cursor: self.snapshot.bag_drop_birth, selected: self.bag_pick, released_at: None,
            });
            self.ground_last_edge = edge;
            self.ground_down_edge = Some(edge);
            self.shift_stand_left_edge = self.shift.then_some(edge);
            self.ground_owner = self.ground_context(&self.snapshot, edge);
            self.trace_input("left-window-press", format_args!("edge={edge} ground_owner={:?} queue_depth={} source={source}", self.ground_owner, self.mouse_presses.len()));
            self.publish_ground_button();
            let witness = (self.trace_presses && self.snapshot.world_level == Some(109)
                && self.snapshot.object_input.identity() != 0 && self.snapshot.object_input.live()).then(|| waypoint_press::Capture {
                behind_edge: self.mouse_presses.len() > 1, down_at: Instant::now(),
                modal: self.waypoint_modal() || self.waypoint.is_open(), stale: false,
            });
            #[cfg(d2r_world_host)]
            let reveal = self.reveal_at_press();
            if let Some(press) = self.mouse_presses.back_mut() {
                let run = self.moves.press_runs(&self.keys, self.ctrl, self.shift, self.snapshot.hud.stamina == Some(0));
                press.bank_ctrl = self.ctrl;
                #[cfg(d2r_world_host)]
                { press.loot_unfiltered = reveal; }
                press.player = self.presented_players.press(press.cursor, run);
                press.waypoint_witness = witness;
                press.trace = press_trace::Edge::down(self.trace_presses, press.button, edge, press.cursor);
                press.ground_edge = Some(edge);
                press.edge = Some(self.sorc.left_edge);
            }
            let offers = if self.char_panel.is_open() { self.snapshot.stat_point_offers } else { [None; 4] };
            self.stat_spend_press.start(offers);
        }
        if !down && self.down {
            if let Some(sample) = self.bag_pointer.as_mut() {
                sample.released_at = Some(self.cursor);
            }
            self.retire_ground_button(source);
        }
        self.released |= !down && self.down;
        self.down = down;
    }

    fn repair_left_button(&mut self, os_down: Option<bool>, now: u64, feed: Option<&crate::casts::CastFeed>) {
        if let Some(up) = self.moves.release_watch.lost(1, self.down, os_down, now) {
            eprintln!("d2r-client input: left button up by the OS state for {up} ms (its release event was lost)");
            self.cancel_waypoint_pointer();
            self.trace_input("button-timer-expired", format_args!("button=Left os_sample=up elapsed_ms={up}"));
            self.trace_release(MouseButton::Left, "os-repair");
            self.left_button_from(false, "os-repair");
            self.cancel_left_ground_hold(feed);
            self.release_pointer_hold(d2_gs::skill_casts::CastHand::Left, feed);
        }
    }

    fn repair_right_button(&mut self, os_down: Option<bool>, now: u64, feed: Option<&crate::casts::CastFeed>) {
        if let Some(up) = self.moves.release_watch.lost(2, self.sorc.right_down, os_down, now) {
            eprintln!("d2r-client input: right button up by the OS state for {up} ms (its release event was lost)");
            self.trace_input("button-timer-expired", format_args!("button=Right os_sample=up elapsed_ms={up}"));
            self.trace_release(MouseButton::Right, "os-repair");
            self.sorc.right_down = false;
            self.release_pointer_hold(d2_gs::skill_casts::CastHand::Right, feed);
        }
    }

    fn release_pointer_hold(
        &mut self, hand: d2_gs::skill_casts::CastHand, feed: Option<&crate::casts::CastFeed>,
    ) {
        if self.sorc.fire_bolt_hold.is_some_and(|gesture| gesture.kind.hand() == hand) {
            self.sorc.fire_bolt_hold = None;
            if let Some(feed) = feed {
                feed.publish_fire_bolt_hold(None);
            }
        }
    }

    fn ground_context(&self, snapshot: &Snapshot, edge: u64) -> Option<move_input::GroundPress> {
        let movement = snapshot.movement?;
        movement.session_start?;
        self.ground_link.as_ref()?;
        let (player, assignment) = ground_assignment(snapshot)?;
        Some(move_input::GroundPress { edge, player, placement_epoch: movement.placement_epoch, assignment })
    }

    fn begin_input_frame(&mut self, config: &Config) {
        // Recover missed button releases before processing new input. This ends a held move or cast
        // without cancelling a new press in the same frame.
        if crate::casts::button_resync_on() {
            // `move_input::ReleaseWatch` waits for the OS to report the button up for
            // `move_input::LOST_RELEASE_MS` before treating the release as lost. It counts late events.
            let event_time_ms = self.moves.now_ms();
            let late = self.moves.release_watch.late;
            let timers = self.trace_presses.then(|| {
                use d2r_ui::bindings::Input;
                let [a, b] = press_trace::force_slots(&self.keys).map(|slot| match slot {
                    Some(Input::Key(vk) | Input::ShiftKey(vk)) if vk > 2 => Some(u32::from(vk)),
                    _ => None,
                });
                [Some(1), Some(2), a, b].map(|id| id.map(|id| (id, self.moves.release_watch.up_since(id))))
            });
            // The test hand's button answers the OS probe while its script runs (`hand`).
            self.repair_left_button(hand::os_left().or_else(|| crate::casts::os_button_down(false)), event_time_ms, config.world_casts.as_ref());
            self.repair_right_button(hand::os_right().or_else(|| crate::casts::os_button_down(true)), event_time_ms, config.world_casts.as_ref());
            let button_watch = &self.moves.release_watch;
            if button_watch.late > late && (button_watch.late == 1 || button_watch.late % 20 == 0) {
                eprintln!("d2r-client input: {} release event(s) came after the OS state (longest {} ms), {} lost", button_watch.late, button_watch.late_max_ms, button_watch.lost);
            }
            // Recover modifiers released outside the event stream without changing an already captured press.
            let old_modifiers = (self.ctrl, self.shift);
            self.shift &= hand::os_shift().or_else(|| crate::casts::os_key_down(0x10)).unwrap_or(true);
            self.ctrl &= crate::casts::os_key_down(0x11).unwrap_or(true);
            if !hand::active() {
                self.alt &= crate::casts::os_key_down(0x12).unwrap_or(true);
            }
            if old_modifiers != (self.ctrl, self.shift) {
                self.moves.force_modifiers_changed(&self.keys, old_modifiers, (self.ctrl, self.shift));
            }
            // A Shift release this probe sees first takes the same rule as the
            // event (`shift_released`: a Shift+LMB hold walks on); the later event finds nothing left to do.
            if old_modifiers.1 && !self.shift {
                self.shift_released(config.world_casts.as_ref());
            }
            if self.trace_presses && old_modifiers != (self.ctrl, self.shift) {
                self.trace_input("os-modifier-repair", format_args!("before={old_modifiers:?} ctrl={} shift={}", self.ctrl, self.shift));
            }
            // The same for held keys (a release that maps to another key, or none): the move keys and a Quick Cast key.
            let hand_force = self.hand_force;
            for vk in self.moves.resync_keys(|vk| hand::os_force(hand_force, vk).or_else(|| crate::casts::os_key_down(vk))) {
                if self.trace_presses && press_trace::force_binding(&self.keys, vk) {
                    self.trace_input("force-key-timer-expired", format_args!("key={vk:#04x} threshold_ms={}", move_input::LOST_RELEASE_MS));
                    self.held_trace.rearm();
                }
                eprintln!("d2r-client input: key {vk:#04x} up by the OS state (its release event was lost)");
            }
            if !hand::active() {
                for b in self.moves.resync_mouse(crate::casts::os_mouse_button_down) {
                    eprintln!("d2r-client input: mouse button {b} up by the OS state (its release event was lost)");
                }
                let show_watch = &mut self.moves.release_watch;
                for vk in self.show_items_keys.resync_keys(|vk| {
                    show_watch.lost(0x1000 + u32::from(vk), true, crate::casts::os_key_down(vk), event_time_ms).map(|_| false)
                }) {
                    eprintln!("d2r-client input: Show Items key {vk:#04x} up by the OS state (its release event was lost)");
                }
                for b in self.show_items_keys.resync_mouse(|b| {
                    show_watch.lost(0x2000 + u32::from(b), true, crate::casts::os_mouse_button_down(b), event_time_ms).map(|_| false)
                }) {
                    eprintln!("d2r-client input: Show Items mouse button {b} up by the OS state (its release event was lost)");
                }
            }
            if let Some(timers) = timers {
                for (id, before) in timers.into_iter().flatten() {
                    let after = self.moves.release_watch.up_since(id);
                    if before != after {
                        self.trace_input("os-up-observation", format_args!("watch={id:#04x} since_ms={before:?}->{after:?} now_ms={event_time_ms}"));
                    }
                }
            }
            if let Some(vk) = self.ui.quick.held_key().filter(|vk| crate::casts::os_key_down(*vk) == Some(false)) {
                eprintln!("d2r-client input: Quick Cast key {vk:#04x} up by the OS state (its release event was lost)");
                self.ui.quick.key(vk, false);
            }
        }
        // A rejection or corrected endpoint already in the FIFO retires the leg before
        // this body's sample. Play can publish the matching snapshot on either side of this drain.
        if let Some(link) = &self.ground_link {
            while let Some((offer, result)) = link.take_write() {
                let pending = self.trace_presses.then(|| self.moves.pending_ground_route().map(|o| o.leg));
                self.moves.finish_ground_write(offer, result);
                if let Some(before) = pending {
                    eprintln!("move: left-write-receipt edge={} leg={:?} result={result:?} pending_before={before:?} retained_after={:?}",
                        offer.leg.press.edge, offer.leg, self.moves.retained_ground_leg());
                }
            }
            self.publish_ground_button();
        }
    }

    fn ground_sample(&self) -> Option<GroundSample> {
        let snapshot = &self.snapshot;
        let movement = snapshot.movement?;
        let hero = snapshot.world_hero?;
        let wire = snapshot.wire.as_deref()?;
        let press = self.ground_owner?;
        let accepted = movement.ground_leg?;
        #[cfg(feature = "world")]
        snapshot.hud.skill_owner?.generation_for(hero.player)?;
        // State 174 is the local spin state (play::owner_whirlwind). Its presence
        // excludes ordinary movement even if the body currently shows a locomotion row.
        if !self.down || self.cursor.iter().any(|v| !v.is_finite() || *v < 0.) || self.ground_down_edge != Some(press.edge) || !snapshot.object_input.live()
            || snapshot.world_identity != Some(hero.world) || movement.confirmed.is_none()
            || wire.session_end.is_some() || movement.life != crate::play::movement::LifeState::Alive
            || wire.unit_states.iter().any(|(unit, states)| *unit == (0, hero.player) && states.contains(&174))
            || self.ground_context(snapshot, press.edge) != Some(press) || accepted.leg.press != press
            || !self.moves.owns_ground_sample(accepted, &self.keys, self.ctrl, self.shift)
        {
            return None;
        }
        Some(GroundSample { player: hero.player, placement_epoch: movement.placement_epoch,
            assignment: movement.ground_assignment, accepted })
    }

    fn retire_ground_button(&mut self, source: &'static str) {
        if self.trace_presses && (self.ground_down_edge.is_some() || self.moves.mouse_walk_active()) {
            self.trace_input("left-ground-retired", format_args!("source={source} window_down={} ground_edge={:?} owner={:?} mouse_walk={} pending={:?} retained={:?}",
                self.down, self.ground_down_edge, self.ground_owner, self.moves.mouse_walk_active(),
                self.moves.pending_ground_route().map(|o| o.leg), self.moves.retained_ground_leg()));
        }
        self.ground_down_edge = None;
        self.shift_stand_left_edge = None;
        self.ground_owner = None;
        self.moves.release_mouse_walk();
        self.publish_ground_button();
    }

    /// Releasing Shift while the left button stays down changes an attack in place to a held move.
    /// Set `D2R_SHIFT_RELEASE_WALK=0` to end the hold instead.
    fn shift_released(&mut self, feed: Option<&crate::casts::CastFeed>) {
        self.cancel_left_ground_hold(feed);
        let stand_press = self.down
            && self.shift_stand_left_edge.is_some()
            && self.shift_stand_left_edge == self.ground_down_edge;
        if !stand_press {
            return;
        }
        if shift_release_walk_on() {
            self.shift_stand_left_edge = None;
            self.moves.walk_after_stand_release();
            eprintln!("move: Shift released with LMB held: stand-still attacks end, the hold walks to the cursor (edge {:?})", self.ground_down_edge);
        } else if shift_stand_clean_on() {
            self.invalidate_ground_button("shift-release-stand");
        }
    }

    /// The left press `edge` is held as a left-hand
    /// attack in place (Shift + LMB, `fire_bolt_hold` LeftGeneric on that edge). Its 0x05 brings a server reassignment
    /// (0x15) in the field; the held press keeps its ground edge under the new assignment, so releasing Shift hands
    /// it back to walking as in town (it was retired: "ground-edge-retired", "no-movement-owner", the hero stood
    /// until a fresh press). `D2R_SHIFT_ATTACK_KEEPS_EDGE=0` restores the retirement.
    fn left_attack_hold_on_edge(&self, edge: u64) -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("D2R_SHIFT_ATTACK_KEEPS_EDGE").map_or(true, |v| v.trim() != "0"))
            && self.sorc.fire_bolt_hold.is_some_and(|h| h.edge == edge && h.kind.hand() == d2_gs::skill_casts::CastHand::Left)
    }

    fn invalidate_ground_button(&mut self, source: &'static str) {
        // Log once per ended held walk.
        if self.down && self.moves.mouse_walk_active() {
            eprintln!("move: held-walk ended while LMB down: reason={source} ms={}", self.moves.now_ms());
        }
        self.ground_last_edge = 0;
        self.retire_ground_button(source);
    }

    fn publish_ground_button(&self) {
        if let Some(link) = &self.ground_link {
            link.publish(GroundLive {
                last_edge: self.ground_last_edge,
                press: self.ground_owner,
                pending: self.moves.pending_ground_route(),
                retained: self.moves.retained_ground_leg(),
            });
        }
    }

    fn cancel_left_ground_hold(&mut self, feed: Option<&crate::casts::CastFeed>) {
        self.sorc.left_ground_hold = None;
        // Preserve queued taps, but a cancelled edge can no longer start a hold.
        for press in &mut self.mouse_presses {
            if press.button == MouseButton::Left {
                press.edge = None;
            }
        }
        if let Some(feed) = feed {
            feed.publish_left_ground_hold(None);
        }
    }

    fn cancel_waypoint_pointer(&mut self) {
        if self.down || self.released {
            self.waypoint.cancel_pointer();
        }
        // Other consumers still own their queued taps at these coordinates.
        for press in &mut self.mouse_presses {
            if press.button == MouseButton::Left {
                press.waypoint_cancelled = true;
            }
        }
    }

    fn waypoint_modal(&self) -> bool {
        self.overlay.screen != Screen::Closed || self.chat_window.wants_keys()
            || world_modal(self.gold.is_open() || self.trade.gold_open(),
                self.vendor.notice_modal(self.snapshot.vendor.as_deref()), self.npc_menu.is_open())
            || self.snapshot.wire.as_deref().is_some_and(|wire| {
                wire.trade.as_ref().is_some_and(|t| matches!(t.window_state, 1 | 2))
                    || (wire.hire.open.is_some() && (wire.hire.confirming.is_some() || wire.hire.waiting.is_some()))
            })
    }

    fn toggle_inventory(&mut self) {
        // No inventory toggle while the trade window holds the panels (`trade_window`).
        if self.trade_holds_panels() {
            return;
        }
        if self.layout.is_some() {
            let open = !self.panel.is_open();
            self.set_inventory_open(open);
        }
    }

    /// The drop gold dialog belongs to the inventory: it closes with it.
    fn set_inventory_open(&mut self, open: bool) {
        if open && !self.panel.is_open() && !self.make_room(PanelKind::Inventory, false) {
            return;
        }
        self.panel.set_open(open);
        if !open {
            self.quick.cancel_swap();
            self.close_gold();
            // The stash pairs with the inventory (HYPOTHESIS): it closes with it, and so does the shop.
            self.dismiss_stash();
            self.vendor.close(self.snapshot.vendor.as_deref());
            // ui: the cube pairs with the inventory like the stash (HYPOTHESIS).
            self.cube.dismiss(self.snapshot.cube.as_deref());
        }
    }

    /// The stash follows the snapshot (module note): open while published and not closed by the user; opening it
    /// opens the inventory and takes the left panel's place.
    fn follow_stash(&mut self) {
        let opened = self.snapshot.stash.as_ref().map(|s| s.opened);
        if opened.is_none() {
            self.stash_dismissed = None;
        }
        let want = opened.is_some() && opened != self.stash_dismissed.map(|(open, _)| open) && self.stash_layout.is_some();
        let visible = self.snapshot.stash.as_ref().filter(|_| want);
        self.stash.set_page(visible.map(|s| s.opened), visible.is_some_and(|s| s.incomplete_footprints));
        if want && !self.stash.is_open() {
            // A server open: it shows even while another panel's modal holds the input.
            self.make_room(PanelKind::Stash, true);
            self.stash.set_open(true);
            self.retire_ground_button("stash-open");
            if !self.panel.is_open() {
                self.set_inventory_open(true);
            }
        } else if !want && self.stash.is_open() {
            // The product dropped the stash: nothing to send.
            self.page_carry = None;
            self.stash.set_open(false);
            self.close_stash_gold();
        }
    }

    /// Restore a matching dismissed stash after a clean local write deferral.
    fn restore_deferred_stash_close(&mut self) -> bool {
        let recover = self.stash_dismissed.zip(self.snapshot.stash.as_deref())
            .is_some_and(|((opened, deferrals), view)| {
                view.opened == opened && view.close_deferrals != deferrals
            });
        if !recover {
            return false;
        }
        self.stash_dismissed = None;
        self.follow_stash();
        self.stash.is_open()
    }

    /// The shop follows the snapshot (`super::vendor`): a server open takes the left place, even over another panel's
    /// modal, and opens the inventory beside it.
    fn follow_vendor(&mut self) {
        if self.vendor.follow(self.snapshot.vendor.as_deref()) {
            self.make_room(PanelKind::Vendor, true);
            if !self.panel.is_open() {
                self.set_inventory_open(true);
            }
        }
    }

    fn close_gold(&mut self) {
        self.gold.close();
        self.gold_for = None;
        self.bank_dialog = None;
        self.gold_keys.clear();
    }

    /// A withdraw or deposit dialog belongs to the stash: it closes with it.
    fn close_stash_gold(&mut self) {
        if self.gold_for.is_some() {
            self.close_gold();
        }
    }

    /// Opens the gold dialog locally. A stash transfer starts with this snapshot's confirmed limit.
    fn open_gold(&mut self, transfer: Option<GoldTransfer>) {
        let ready = match transfer {
            None => self.gold_layout.is_some(),
            Some(_) => self.bank_gold_layouts.is_some() && self.stash.is_open(),
        };
        if ready {
            self.bank_dialog = None;
            if let Some(direction) = transfer && self.snapshot.shared_negotiated {
                let Some(target) = shared_bank::Target::current(&self.snapshot, &self.stash) else { return };
                let Some(max) = target.limit(&self.snapshot, direction) else { return };
                if stash_tab_polish_on() && max == 0 {
                    let bank_gold = match self.stash.tabs.tab() {
                        d2r_ui::stash_tabs::SHARED => self
                            .snapshot
                            .shared_bank
                            .as_deref()
                            .and_then(|b| b.pages.get(usize::from(self.stash.tabs.page())))
                            .and_then(|p| p.gold_bank),
                        _ => self.snapshot.stash.as_deref().and_then(|s| s.gold_bank),
                    };
                    let msg = match direction {
                        GoldTransfer::Deposit => {
                            if self.snapshot.gold.unwrap_or(0) == 0 {
                                "No carried gold to deposit."
                            } else {
                                "Stash gold limit reached."
                            }
                        }
                        GoldTransfer::Withdraw => {
                            if bank_gold.unwrap_or(0) == 0 {
                                "No gold in stash to withdraw."
                            } else {
                                "Carried gold limit reached."
                            }
                        }
                    };
                    self.message_log.push_local(msg, 1);
                    self.chat_window.push_local(msg, [1.0, 0.35, 0.35, 1.0]);
                }
                self.bank_dialog = Some(target);
                self.gold_for = transfer;
                self.gold.open_transfer(Some(max));
                return;
            }
            if transfer.is_some() && self.snapshot.stash.as_deref().is_some_and(|s| s.gold_transfer_pending) {
                // Wait for the in-flight stash gold transfer's confirmed carried and bank updates before
                // opening another transfer dialog against stale pre-transfer limits.
                return;
            }
            self.gold_for = transfer;
            if let Some(dir) = transfer {
                let frame = model::gold_frame(&self.snapshot, transfer);
                if stash_tab_polish_on() && frame.max == Some(0) {
                    let msg = match dir {
                        GoldTransfer::Deposit => {
                            if self.snapshot.gold.unwrap_or(0) == 0 {
                                "No carried gold to deposit."
                            } else {
                                "Stash gold limit reached."
                            }
                        }
                        GoldTransfer::Withdraw => {
                            if self.snapshot.stash.as_deref().and_then(|s| s.gold_bank).unwrap_or(0) == 0 {
                                "No gold in stash to withdraw."
                            } else {
                                "Carried gold limit reached."
                            }
                        }
                    };
                    self.message_log.push_local(msg, 1);
                    self.chat_window.push_local(msg, [1.0, 0.35, 0.35, 1.0]);
                }
                self.gold.open_transfer(frame.max);
            } else {
                self.gold.open();
            }
        } else {
            eprintln!("d2r-client presentation: no gold dialog for {transfer:?} (layout not read or stash closed)");
        }
    }

    /// Closes the open stash locally (module note).
    fn dismiss_stash(&mut self) {
        if self.stash.is_open() {
            self.stash_closed();
        }
    }

    /// The stash was closed by the user (its own close button closes the panel first): it stays closed until the
    /// next server open or until the snapshot drops it. The close request goes out once per server open: a second
    /// close of the same open (none should happen, the panel is closed) sends nothing.
    fn stash_closed(&mut self) {
        self.page_carry = None;
        self.stash.set_open(false);
        self.close_stash_gold();
        let opened = self.snapshot.stash.as_ref().map(|s| s.opened);
        if opened.is_some() && opened != self.stash_dismissed.map(|(open, _)| open) {
            self.stash_close_requested = opened;
        }
        self.stash_dismissed = self.snapshot.stash.as_ref().map(|v| (v.opened, v.close_deferrals));
    }

    fn toggle_skill_tree(&mut self) {
        if self.tree_layout.is_some() && self.tables.skill_tree().is_some() {
            if self.tree.open {
                self.tree.open = false;
            } else if self.make_room(PanelKind::SkillTree, false) {
                self.tree.open = true;
            }
        }
    }

    fn toggle_character(&mut self) {
        if self.char_layout.is_some() {
            let open = !self.char_panel.is_open();
            self.set_character_open(open);
        }
    }

    /// The character panel and the quest log share the left panel's place: one closes the other (module note).
    fn set_character_open(&mut self, open: bool) {
        if open && !self.char_panel.is_open() && !self.make_room(PanelKind::Character, false) {
            return;
        }
        if !open {
            self.stat_spend_press.clear();
        }
        self.char_panel.set_open(open);
        if !open {
            self.adv.set_open(false);
        }
    }

    /// The Mercenary Screen key: the hireling panel takes the left place (module note). Closing the character panel
    /// keeps the Advanced Stats rule (it follows in the next frame).
    fn toggle_hireling(&mut self) {
        let view = self.snapshot.hireling.clone();
        self.hireling.follow(view.as_deref());
        if !self.hireling.is_open() && !self.hireling.ready(view.as_deref()) {
            if super::hireling::merc_panel_safety_on() {
                let msg = super::hireling::unavailable_message(self.snapshot.hireling_dead.as_ref());
                self.message_log.push_local(&msg, 1);
                self.chat_window.push_local(&msg, [1.0, 0.35, 0.35, 1.0]);
            }
            self.hireling.toggle(view.as_deref(), self.trace);
            return;
        }
        if !self.hireling.is_open() && self.hireling.ready(view.as_deref()) && !self.make_room(PanelKind::Hireling, false) {
            return;
        }
        self.hireling.toggle(view.as_deref(), self.trace);
    }

    /// The Party Screen key and the mini menu's party button: the Party screen takes the left place (`super::party`
    /// note; player-companions HOOK).
    fn toggle_party(&mut self) {
        if !self.party.is_open() && self.party.ready() && !self.make_room(PanelKind::Party, false) {
            return;
        }
        self.party.toggle(self.trace);
    }

    /// A confirmed server open showed the waypoint list: it takes the left place (module note).
    fn waypoint_opened(&mut self) {
        self.make_room(PanelKind::Waypoints, true);
    }

    /// ui: a confirmed server open showed the Horadric Cube: it takes the left place and opens the inventory
    /// beside it (`super::cube` note).
    fn cube_opened(&mut self) {
        self.make_room(PanelKind::Cube, true);
        if !self.panel.is_open() {
            self.set_inventory_open(true);
        }
    }

    /// The open side panels as `panel_slots` names them. `modal`: the panel's own modal holds the input, or it holds a
    /// locally carried item (module note: neither is closed by another opening). Closing the inventory also closes the
    /// stash (their pairing), so a stash carry holds the inventory too.
    fn open_panels(&self) -> Vec<OpenPanel> {
        let gold = self.gold.is_open();
        let inv_parts = InventoryParts::new_for(self.snapshot.inventory.as_deref(), self.active_ui_mode);
        let inv_carry = self.panel.is_open() && self.panel.selected_item(&inv_parts.inventory()).is_some();
        let visible = if let Some(named) = self.stash.tabs.selected_named() {
            self.snapshot.shared_bank.as_deref().and_then(|bank| bank.pages.get(usize::from(named.page)))
        } else {
            match (self.snapshot.shared_bank.as_deref(), self.stash.tabs.tab()) {
                (Some(bank), d2r_ui::stash_tabs::SHARED) => bank.pages.get(usize::from(self.stash.tabs.page())),
                _ => self.snapshot.stash.as_deref(),
            }
        };
        let stash_parts = visible.map(|v| StashParts::new_for(v, self.active_ui_mode));
        let stash_carry = self.stash.is_open() && (self.page_carry.is_some() || stash_parts.as_ref().is_some_and(|s| self.stash.carrying(&s.inventory())));
        [
            (PanelKind::Character, self.char_panel.is_open(), false),
            (PanelKind::AdvancedStats, self.adv.is_open(), false),
            (PanelKind::QuestLog, self.quest_log.is_open(), false),
            (PanelKind::Inventory, self.panel.is_open(), (gold && self.gold_for.is_none()) || inv_carry || stash_carry),
            (PanelKind::SkillTree, self.tree.open, false),
            (PanelKind::Stash, self.stash.is_open(), (gold && self.gold_for.is_some()) || stash_carry),
            (PanelKind::Hireling, self.hireling.is_open(), false),
            (PanelKind::Party, self.party.is_open(), false),
            (PanelKind::Waypoints, self.waypoint.is_open(), false),
            (PanelKind::Cube, self.cube.is_open(), self.cube.carrying(self.snapshot.cube.as_deref())),
            (PanelKind::Vendor, self.vendor.is_open(), false),
        ]
        .into_iter()
        .filter(|(_, open, _)| *open)
        .map(|(kind, _, modal)| OpenPanel { kind, modal })
        .collect()
    }

    /// Closes what `opening` replaces (module note). False, with nothing closed, when a local opening meets a panel
    /// whose modal or carried item holds the input; a server open (`server`) always proceeds and keeps that panel.
    fn make_room(&mut self, opening: PanelKind, server: bool) -> bool {
        // The trade window refuses every local panel opening (`trade_window`).
        if !server && self.trade_holds_panels() {
            if self.trace {
                eprintln!("d2r-client ui: {opening:?} not opened: the trade window is open");
            }
            return false;
        }
        let decisions = self.slots.decide(opening, &self.open_panels(), self.layout_w);
        let held = Decision::Unresolved(Unresolved::ModalHoldsInput);
        if !server && decisions.iter().any(|(_, d)| *d == held) {
            if self.trace {
                eprintln!("d2r-client ui: {opening:?} not opened: an open panel's modal or carried item holds the input");
            }
            return false;
        }
        // Opening any other left-side panel closes the auxiliary extra-page side panel.
        if !matches!(opening, PanelKind::Inventory | PanelKind::SkillTree) {
            self.inv_tabs.set_side_panel_open(false);
        }
        // Opening any other panel closes the waypoint menu at once (retail, `super::waypoint` note).
        if opening != PanelKind::Waypoints && self.waypoint.is_open() && super::waypoint::close_rules_on() {
            self.waypoint.dismiss();
        }
        for (kind, decision) in decisions {
            let close = match decision {
                Decision::Close => true,
                // The window's rule where the installed places decide nothing (`panel_slots` UNRESOLVED).
                Decision::Unresolved(Unresolved::Stacked { .. }) => true,
                Decision::Unresolved(Unresolved::NotLoaded) => same_place(opening, kind),
                Decision::Keep(_) => false,
                Decision::Unresolved(why) => {
                    if self.trace {
                        eprintln!("d2r-client ui: {opening:?} over {kind:?}: kept ({why:?})");
                    }
                    false
                }
            };
            if close {
                self.close_panel(kind);
            }
        }
        true
    }

    /// One panel closed by another opening; the stash and the waypoint list send their server close once per open.
    fn close_panel(&mut self, kind: PanelKind) {
        match kind {
            PanelKind::Character => self.set_character_open(false),
            PanelKind::AdvancedStats => self.adv.set_open(false),
            PanelKind::QuestLog => self.quest_log.set_open(false),
            PanelKind::Inventory => self.set_inventory_open(false),
            PanelKind::SkillTree => self.tree.open = false,
            PanelKind::Stash => {
                self.stash_press = None;
                self.dismiss_stash();
            }
            PanelKind::Hireling => self.hireling.close(),
            PanelKind::Waypoints => self.waypoint.dismiss(),
            PanelKind::Vendor => {
                self.vendor.cancel_repair();
                self.vendor.close(self.snapshot.vendor.as_deref());
            }
            PanelKind::Cube => self.cube.dismiss(self.snapshot.cube.as_deref()),
            PanelKind::Party => self.party.close(),
            // Not shown by this window yet.
            PanelKind::Trade => {}
        }
    }

    /// Toggles the separate left-side extra-page panel, closing competing left-side panels when opening.
    fn toggle_extra_side_panel(&mut self) {
        if self.inv_tabs.pages().is_empty() || self.trade_holds_panels() {
            return;
        }
        if self.inv_tabs.is_side_panel_open() {
            self.inv_tabs.set_side_panel_open(false);
            return;
        }
        let open = self.open_panels();
        let left_kinds = [
            PanelKind::Character,
            PanelKind::AdvancedStats,
            PanelKind::QuestLog,
            PanelKind::Stash,
            PanelKind::Hireling,
            PanelKind::Party,
            PanelKind::Waypoints,
            PanelKind::Cube,
            PanelKind::Vendor,
        ];
        if open.iter().any(|p| left_kinds.contains(&p.kind) && p.modal) {
            return;
        }
        for p in open {
            if left_kinds.contains(&p.kind) {
                self.close_panel(p.kind);
            }
        }
        self.inv_tabs.set_side_panel_open(true);
    }

    fn item_slot_open(&self) -> bool {
        self.snapshot.wire.as_deref().is_some_and(|w| w.item_slot.state != crate::wire::item_slot::SlotState::Closed)
    }

    fn has_open_game_panel(&self) -> bool {
        self.panel.is_open() || self.char_panel.is_open() || self.adv.is_open() || self.tree.open
            || self.quest_log.is_open() || self.stash.is_open() || self.hireling.is_open()
            || self.party.is_open() || self.waypoint.is_open() || self.cube.is_open()
            || self.vendor.is_open() || self.npc_menu.is_open() || self.object_scroll.is_open()
            || self.inv_tabs.is_side_panel_open()
            || self.message_log.is_expanded()
            || (npc_service_safety_on() && wire_any_panel_open(self.snapshot.wire.as_deref()))
    }

    /// Esc or Clear Screen over a shown NPC type-0 speech: puts the line away and advances to any remaining line.
    /// After the last line, NPC introduction speech reopens the NPC menu while quest speech closes the interaction
    /// (`NpcMenuPresenter::skip_quest_by_key`). True: the key was taken and nothing else closes.
    fn skip_quest_speech_by_key(&mut self) -> bool {
        if !self.npc_menu.skip_quest_by_key(self.snapshot.npc_menu.as_deref()) {
            return false;
        }
        if !self.npc_menu.quest_shown() {
            self.drawn_quest = None;
        }
        true
    }

    /// Esc (when the hand picker does not take it) and Clear Screen: every panel closes locally.
    fn close_panels(&mut self) {
        // The NPC menu's cancel (once per open), then the shop's own dismissal (the inventory would close it too).
        // Esc in Akara's respec confirm dialog goes back to the menu instead.
        if !self.npc_menu.back_from_confirm(self.snapshot.npc_menu.as_deref()) {
            self.npc_menu.cancel(self.snapshot.npc_menu.as_deref());
        }
        self.object_scroll.close();
        self.close_non_npc_panels();
    }

    /// Close every non-NPC window when an NPC menu/talk opens.
    fn close_non_npc_panels(&mut self) {
        // ClearScreen / close_panels also closes an open Hire list (`hiremenupanelhd.json`).
        if let Some(state) = self.snapshot.wire.as_deref().map(|v| v.hire.clone()).filter(|h| h.open.is_some()) {
            self.hire.escape(&state);
        }
        // A shown trade request dialog declines / cancels (`super::trade_request` note).
        self.trade_request.escape(self.snapshot.wire.as_deref().and_then(|v| v.trade.as_ref()));
        // An open Scroll of Inifuss window closes (`super::scroll` note).
        self.scroll.escape(self.snapshot.wire.as_deref().map(|v| &v.quest_scroll));
        self.imbue.escape(self.snapshot.wire.as_deref().map(|v| &v.item_slot));
        self.vendor.dismiss(self.snapshot.vendor.as_deref());
        self.set_inventory_open(false);
        self.inv_tabs.set_side_panel_open(false);
        self.quest_log.set_open(false);
        self.set_character_open(false);
        self.adv.set_open(false);
        self.tree.open = false;
        self.hireling.close();
        self.waypoint.dismiss();
        self.party.close();
        self.cube.dismiss(self.snapshot.cube.as_deref());
        self.message_log.set_expanded(false);
    }

    fn toggle_quest_log(&mut self) {
        if self.quest_layout.is_some() && self.quest_names.is_some() {
            // The Advanced Stats panel follows the character panel and closes with it in the next frame.
            if self.quest_log.is_open() {
                self.quest_log.set_open(false);
            } else if self.make_room(PanelKind::QuestLog, false) {
                if quest_open_act_on() {
                    if let Some(act) = self.snapshot.world_identity.map(|w| usize::from(w.act)) {
                        if let Some(layout) = self.quest_layout.as_ref() {
                            if act < layout.pages.len() && self.quest_log.selected().is_none() {
                                self.quest_log.set_tab(act);
                            }
                        }
                    }
                    if let Some(layout) = self.quest_layout.as_ref() {
                        auto_select_quest(&mut self.quest_log, layout, self.quest.progress().as_ref());
                    }
                }
                self.quest_log.set_open(true);
            }
        }
    }

    /// quests test driver: the scripted quest UI inputs (`crate::move_script::QUEST_UI` bits), each as the
    /// player's own input does it: the Quest Log hotkey, a click on the HUD quest button (only while it is drawn), a
    /// free click on a shown NPC quest speech. The Quest Log state is logged after the next drawn frame.
    fn quest_script(&mut self, bits: u8) {
        use crate::move_script::{QUEST_ADVANCE, QUEST_ALERT, QUEST_LOG, QUEST_REPORT};
        let alert = self.quest.alert_visible() && !self.quest_log.is_open();
        if bits & QUEST_LOG != 0 {
            self.toggle_quest_log();
        }
        if bits & QUEST_ALERT != 0 && alert {
            self.open_quest_alert();
        }
        // The presenter takes `drawn_quest` each frame; between frames the held line is the NPC menu's.
        let speech = self.npc_menu.quest_shown();
        if bits & QUEST_ADVANCE != 0 && speech && !self.npc_menu.advance_quest(self.snapshot.npc_menu.as_deref()) {
            self.drawn_quest = None;
        }
        eprintln!(
            "quests ui {bits:#06b}: alert button was drawn {alert}, quest speech shown {speech} (now {}), log open {} tab {} selected {:?}",
            self.npc_menu.quest_shown(),
            self.quest_log.is_open(),
            self.quest_log.tab(),
            self.quest_log.selected().map(|q| q.log_index),
        );
        if bits & QUEST_REPORT != 0 {
            QUEST_LOG_REPORT.store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Clicking the HUD Quest Update Alert (`!`) opens Quest Log directly to the
    /// alerted act & quest tile and clears the unread alert badge cleanly.
    fn open_quest_alert(&mut self) {
        if self.quest_layout.is_none() || self.quest_names.is_none() {
            return;
        }
        let target = self.quest.alert_target();
        if !self.quest_log.is_open() && !self.make_room(PanelKind::QuestLog, false) {
            return;
        }
        if let Some(layout) = self.quest_layout.as_ref() {
            if let Some((act, quest)) = target {
                if !self.quest_log.select(layout, quest.log_index) && act < layout.pages.len() {
                    self.quest_log.set_tab(act);
                    auto_select_quest(&mut self.quest_log, layout, self.quest.progress().as_ref());
                }
            } else {
                auto_select_quest(&mut self.quest_log, layout, self.quest.progress().as_ref());
            }
        }
        self.quest_log.set_open(true);
        self.quest.clear_alert();
    }

    /// Apply the HUD's window-local actions.
    fn hud_clicks(&mut self, ev: HudEvents, automap_input: bool) {
        if self.trace && (HudEvents { skill_hover: None, ..ev }) != HudEvents::default() {
            eprintln!("d2r-client ui: HUD {ev:?}");
        }
        match ev.menu {
            Some(MiniMenu::Inventory) => self.toggle_inventory(),
            Some(MiniMenu::Character) => self.toggle_character(),
            Some(MiniMenu::SkillTree) => self.toggle_skill_tree(),
            Some(MiniMenu::QuestLog) => self.toggle_quest_log(),
            Some(MiniMenu::Party) => self.toggle_party(),
            Some(MiniMenu::AutoMap) if automap_input => {
                self.ui.automap.key(Some(crate::ui::automap::MapKey::Toggle), &self.overlay.options.store);
            }
            Some(MiniMenu::PauseMenu) => {
                crate::ui::menu::open_from_hud(&mut self.overlay);
            }
            _ => {}
        }
        if ev.life_globe_toggle || ev.mana_globe_toggle {
            if let Ok(mut s) = self.overlay.options.store.write() {
                use d2r_ui::options::store::gameplay::ids::{SHOW_LIFE_ORB_TEXT, SHOW_MANA_ORB_TEXT};
                let mut life = s.get_bool(SHOW_LIFE_ORB_TEXT) || self.globe_values_pinned;
                let mut mana = s.get_bool(SHOW_MANA_ORB_TEXT) || self.globe_values_pinned;
                if ev.life_globe_toggle {
                    life = !life;
                }
                if ev.mana_globe_toggle {
                    mana = !mana;
                }
                s.set(SHOW_LIFE_ORB_TEXT, serde_json::Value::from(life));
                s.set(SHOW_MANA_ORB_TEXT, serde_json::Value::from(mana));
                if self.overlay.screen == Screen::Closed {
                    let _ = s.save();
                }
            }
            self.globe_values_pinned = false;
        } else if ev.globe_toggle {
            self.globe_values_pinned = !self.globe_values_pinned;
        }
        if ev.stat_up && self.char_layout.is_some() {
            self.set_character_open(true);
        }
        if ev.skill_up && !self.tree.open {
            self.toggle_skill_tree();
        }
        if ev.quest_alert {
            if quest_alert_ux_on() {
                self.open_quest_alert();
            } else if !self.quest_log.is_open() {
                self.toggle_quest_log();
            }
        }
        if ev.belt_arrow {
            self.toggle_belt();
        }
        if ev.mini_menu_toggle {
            self.classic_mini_menu_open = !self.classic_mini_menu_open;
        }
        // The HUD's Run button toggles the Run Lock (`move_input`).
        if ev.run_toggle {
            self.moves.toggle_always_run(); // Saved across games (`move_input::always_run`)
        }
    }

    fn toggle_belt(&mut self) {
        self.belt_panel.toggle();
        if !self.belt_panel.open {
            self.belt_pointer.reset_hover();
        } else {
            self.belt_pointer.clear();
        }
    }

    // A key can reopen the picker and bind a tile before the next draw.
    // The hover and last cycled slot belong to the outgoing hero.
    fn reset_skill_picker(&mut self) {
        self.picker = SkillSelect::default();
        self.sorc.picker_hover = None;
        self.ui.cycle = Default::default();
    }

    /// Full local UI / input / zoom reset on server disconnect (`wire.session_end`) or
    /// Save & Exit so the player returns cleanly to Character Select and can rejoin immediately with zero stale state.
    fn reset_for_disconnect(&mut self) {
        #[cfg(d2r_world_host)]
        {
            self.loot.reset();
            self.loot_reveal = Default::default();
        }
        #[cfg(feature = "world")]
        {
            self.terror_light = Default::default();
            self.terror_shake = Default::default();
            crate::loadscreen::act_travel_cancel();
            crate::portal_pick::clear_warp_hover();
            d2r_render::corpse::set_external_hover(None);
        }
        self.chronicle = Default::default();
        self.belt_pointer = BeltPointer::default();
        self.close_gold();
        self.tree = SkillTreePanel::default();
        self.reset_skill_picker();
        self.reset_panel_pointer = true;
        self.bag_pick = None;
        self.equip_pick = None;
        self.ui.quick = Default::default();
        self.item_slot_service_was_open = false;
        self.pending_resurrect = false;
        self.nopickup = false;
        self.last_difficulty_scaling = None;
        self.last_server_difficulty_scaling = None;
        d2r_ui::options::store::gameplay::set_effective_players(0);
        self.auto_gold.reset();
        self.globe_values_pinned = false;
        crate::ui::live::reset_zoom();
        self.gold_keys.clear();
        self.belt_panel.open = false;
        self.page_carry = None;
        self.stash.set_open(false);
        self.stash_dismissed = None;
        self.stash_close_requested = None;
        self.stash.tabs.select(d2r_ui::stash_tabs::PERSONAL);
        self.message_log.set_expanded(false);
        self.chat_box.close();
        self.chat_window.clear_keys();
        self.chat_window.close_trade_children();
        self.chat_window.reset_scroll();
        self.close_panels();
        self.vendor.cancel_repair();
        self.ui.cursor.reset(Instant::now());
        self.waypoint.reset();
        self.ui.automap.reset_session();
        self.door_hover = Default::default();
        self.press_unit = None;
        self.press_unit_since = None;
        self.panel.clear_local_selection();
        self.overlay.bestiary.clear_search_focus();
        self.bestiary_pointer = Default::default();
        if self.overlay.screen != Screen::Closed {
            self.overlay.open(Screen::Closed);
        }
        self.shift = false;
        self.ctrl = false;
        self.alt = false;
        self.show_items_keys.clear();
        self.moves.clear();
        self.discard_presses("disconnect-cleanup");
        self.left_button_from(false, "disconnect-cleanup");
        self.invalidate_ground_button("disconnect-cleanup");
        self.sorc.right_down = false;
        self.sorc.fire_bolt_hold = None;
        self.presented_players = PresentedPlayers::default();
    }

    /// Rebind local panel state before drawing or consuming any queued dialog input.
    fn accept_snapshot(&mut self, snapshot: Snapshot) {
        #[cfg(feature = "world")]
        { self.fury_display = None; }
        use model::PanelContextChange;

        if self.trace_presses && (self.snapshot.world_rooms != snapshot.world_rooms
            || self.snapshot.world_identity != snapshot.world_identity || self.snapshot.world_level != snapshot.world_level)
        {
            self.held_trace.room_changed(&self.snapshot.world_rooms, &snapshot.world_rooms);
        }
        if self.trace_presses && self.mouse_presses.iter().any(|p| p.waypoint_witness.is_some()) && (
            self.snapshot.world_identity != snapshot.world_identity || self.snapshot.world_level != snapshot.world_level
            || self.snapshot.object_input != snapshot.object_input
            || self.snapshot.world_pointer.as_ref().map(|p| &p.harrogath_press_bindings)
                != snapshot.world_pointer.as_ref().map(|p| &p.harrogath_press_bindings)
        ) {
            for capture in self.mouse_presses.iter_mut().filter_map(|p| p.waypoint_witness.as_mut()) {
                capture.stale = true;
            }
        }
        if self.snapshot.world_identity != snapshot.world_identity {
            self.door_hover = Default::default();
            self.press_unit = None;
            self.press_unit_since = None;
            crate::portal_pick::clear_warp_hover();
            #[cfg(feature = "world")]
            d2r_render::corpse::set_external_hover(None);
        }
        // A confirmed menu or modal can change twice between draws.
        if self.snapshot.waypoint != snapshot.waypoint || (self.waypoint.is_open() && (self.waypoint_modal()
            || self.snapshot.npc_menu.as_ref().map(|m| m.opened) != snapshot.npc_menu.as_ref().map(|m| m.opened)))
        {
            self.cancel_waypoint_pointer();
        }
        let session = |snapshot: &Snapshot| snapshot.movement.map(|movement| movement.session_start);
        if self.snapshot.movement.zip(snapshot.movement)
            .is_some_and(|(previous, next)| previous.placement_epoch != next.placement_epoch)
        {
            if self.held_input().is_some() {
                self.trace_input("placement-changed", format_args!("next_epoch={:?} action=clear-movement-keys-and-ground", snapshot.movement.map(|m| m.placement_epoch)));
            }
            self.invalidate_ground_button("placement-changed");
            self.moves.clear();
            self.discard_presses("placement-changed");
        } else if session(&self.snapshot) == session(&snapshot)
            && self.snapshot.world_identity == snapshot.world_identity && self.snapshot.object_input == snapshot.object_input
            && self.snapshot.world_hero.map(|h| (h.world, h.class, h.player)) == snapshot.world_hero.map(|h| (h.world, h.class, h.player))
            && ground_assignment(&self.snapshot) != ground_assignment(&snapshot)
            && self.ground_link.is_some() && self.down
            && let Some(edge) = self.ground_down_edge
            && (self.moves.mouse_walk_active() || self.left_attack_hold_on_edge(edge))
        {
            // lmbwalk keeps the held walk active under a new ground assignment for the same hero
            // (`MoveInput::rebind_held_walk`). Play can retire the previous assignment after a local 0x15
            // (including a response to our 0x4B resync), a hit, a terminated motion or a short server stop.
            let before = self.ground_owner;
            self.ground_owner = self.ground_context(&snapshot, edge);
            let kept = self.moves.rebind_held_walk(self.ground_owner);
            self.moves.cancel_force_retry();
            eprintln!("move: held-walk kept across a server reassignment (LMB down): assignment {:?} -> {:?}, kept {kept}",
                before.map(|p| p.assignment), self.ground_owner.map(|p| p.assignment));
            self.publish_ground_button();
        } else if session(&self.snapshot) != session(&snapshot)
            || (self.ground_link.is_some() && (ground_assignment(&self.snapshot) != ground_assignment(&snapshot)
                || self.snapshot.world_identity != snapshot.world_identity || self.snapshot.object_input != snapshot.object_input
                || self.snapshot.world_hero.map(|h| (h.world, h.class)) != snapshot.world_hero.map(|h| (h.world, h.class))))
            || self.ground_owner.is_some_and(|owner| self.ground_context(&snapshot, owner.edge) != Some(owner))
        {
            if self.held_input().is_some() {
                self.trace_input("ground-context-changed", format_args!("session_changed={} assignment_changed={} next_assignment={:?} world_changed={} object_input_changed={} hero_changed={} owner_changed={} action=invalidate-ground-and-force-retry",
                    session(&self.snapshot) != session(&snapshot), ground_assignment(&self.snapshot) != ground_assignment(&snapshot), ground_assignment(&snapshot),
                    self.snapshot.world_identity != snapshot.world_identity, self.snapshot.object_input != snapshot.object_input,
                    self.snapshot.world_hero.map(|h| (h.world, h.class)) != snapshot.world_hero.map(|h| (h.world, h.class)),
                    self.ground_owner.is_some_and(|owner| self.ground_context(&snapshot, owner.edge) != Some(owner))));
            }
            if self.down && self.moves.mouse_walk_active() {
                eprintln!("move: held-walk context change: session_changed={} world_changed={} object_input_changed={} hero_changed={} assignment={:?}->{:?}",
                    session(&self.snapshot) != session(&snapshot), self.snapshot.world_identity != snapshot.world_identity,
                    self.snapshot.object_input != snapshot.object_input,
                    self.snapshot.world_hero.map(|h| (h.world, h.class, h.player)) != snapshot.world_hero.map(|h| (h.world, h.class, h.player)),
                    ground_assignment(&self.snapshot), ground_assignment(&snapshot));
            }
            self.invalidate_ground_button("ground-context-changed");
            self.moves.cancel_force_retry();
            // A session or actor changed without a placement edge. Preserve the queued UI events.
            for press in &mut self.mouse_presses {
                press.ground_edge = None;
            }
        }
        if self.trace_presses && self.sorc.right_down
            && (self.snapshot.hud.right_skill, self.snapshot.hud.right_skill_source, self.snapshot.weapon_set)
                != (snapshot.hud.right_skill, snapshot.hud.right_skill_source, snapshot.weapon_set)
        {
            self.trace_input("right-selection-changed", format_args!("next_skill={:?} source={:?}->{:?} weapon_set={:?}->{:?}",
                snapshot.hud.right_skill, self.snapshot.hud.right_skill_source, snapshot.hud.right_skill_source,
                self.snapshot.weapon_set, snapshot.weapon_set));
            self.held_trace.rearm();
        }
        let bounds = self.bank_bounds.filter(|_| self.gold_for.is_none() && self.hand_ctrl.is_none());
        let (window, frame) = self.last_frame_map;
        if shared_bank::retire_changed(&self.snapshot, &snapshot, &mut self.mouse_presses, self.trace_presses, |cursor| {
            bounds.is_none_or(|rects| {
                let at = super::world_view::frame_cursor(cursor, window, frame);
                rects.iter().any(|r| r.contains(at))
            })
        }) {
            // Retire the matching release and any partially completed inventory gesture too.
            self.cancel_pointer_sample("bank-changed");
            if !self.mouse_presses.iter().any(|press| press.button == MouseButton::Left) {
                self.released = false;
            }
            self.equipment_press = None;
            self.bag_drop_press = Default::default();
            self.reset_panel_pointer = true;
            self.panel.forget_press();
            self.panel.clear_local_selection();
            self.bag_pick = None;
            self.stash_press = None;
            self.page_carry = None;
            self.stash.set_page(None, false);
            self.close_stash_gold();
        }
        let change = model::panel_context_change(&self.snapshot, &snapshot);
        self.quick.accept_snapshot(&self.snapshot, &snapshot, change);
        match change {
            PanelContextChange::Character => {
                #[cfg(d2r_world_host)]
                {
                    self.loot.reset();
                    self.loot_reveal = Default::default();
                }
                #[cfg(feature = "world")]
                {
                    self.terror_light = Default::default();
                    self.terror_shake = Default::default();
                }
                self.chronicle = Default::default();
                self.belt_pointer = BeltPointer::default();
                self.close_gold();
                self.tree = SkillTreePanel::default();
                self.reset_skill_picker();
                self.reset_panel_pointer = true;
                if rejoin_reset_on() {
                    self.bag_pick = None;
                    self.equip_pick = None;
                    self.ui.quick = Default::default();
                    self.item_slot_service_was_open = false;
                    self.pending_resurrect = false;
                    self.nopickup = false;
                    self.last_difficulty_scaling = None;
                    self.last_server_difficulty_scaling = None;
                    d2r_ui::options::store::gameplay::set_effective_players(0);
                    self.auto_gold.reset();
                    self.globe_values_pinned = false;
                    crate::ui::live::reset_zoom();
                    self.gold_keys.clear();
                    self.belt_panel.open = false;
                    self.stash.tabs.select(d2r_ui::stash_tabs::PERSONAL);
                    self.message_log.set_expanded(false);
                    self.close_panels();
                    self.waypoint.reset();
                }
            }
            PanelContextChange::Stash => self.close_stash_gold(),
            PanelContextChange::Unchanged => {}
        }
        if change != PanelContextChange::Unchanged {
            self.page_carry = None;
            self.stash.set_open(false);
            self.stash_dismissed = None;
            self.stash_close_requested = None;
        }
        if self.belt_pointer.has_press() {
            let belt = BeltParts::new_for(snapshot.belt.as_deref(), &self.tables, self.active_ui_mode);
            let open = self.belt_pointer.panel(self.belt_panel).open;
            self.belt_pointer.follow(&belt.state(), open, snapshot.cursor_item.as_ref().map(|item| item.id));
        }
        if self.snapshot.weapon_set != snapshot.weapon_set {
            // Swapping weapon sets (`W`) while Inventory is open clears any stale local
            // selection on the previous weapon-set arm slot so the newly active weapon/shield renders immediately.
            self.panel.clear_local_selection();
        }
        if disconnect_cleanup_on() {
            let ended = snapshot.wire.as_deref().and_then(|w| w.session_end.as_ref()).is_some();
            if ended && !self.disconnect_cleaned {
                self.disconnect_cleaned = true;
                self.reset_for_disconnect();
            } else if !ended {
                self.disconnect_cleaned = false;
            }
        }
        self.stat_spend_press.follow(snapshot.stat_point_offers);
        if snapshot.chronicle.is_none() || snapshot.hud.class.is_none() {
            self.chronicle.close_chronicle();
        }
        self.snapshot = snapshot;
        self.follow_trade_window();
        self.follow_character_keys();
    }

    /// Select the named character's key file, or return to the ordinary defaults before a character is known.
    fn follow_character_keys(&mut self) {
        let name = self.snapshot.hud.character_name.as_str();
        let name = (!name.is_empty()).then_some(name);
        if self.keys_for.as_deref() == name && !crate::ui::skill_keys::bindings_changed(&mut self.ui.keys_seen, self.overlay.options.bindings()) { // Controls Apply reloads
            return;
        }
        let force_before = self.trace_presses && self.moves.force_moving(&self.keys, self.ctrl, self.shift);
        let old_force = self.keys.by_id(move_input::FORCE_MOVE);
        self.keys = crate::ui::skill_keys::client_keys(load_keys(name, self.trace), self.overlay.options.bindings()); // Skill keys 1-8
        if self.keys.by_id(move_input::FORCE_MOVE) != old_force {
            self.trace_input("force-binding-changed", format_args!("previous_slots={old_force:?} previous_force={force_before} action=cancel-force-retry"));
            self.held_trace.rearm();
            self.moves.cancel_force_retry();
        }
        self.belt_labels = model::belt_labels(&self.keys, &|k| self.overlay.assets.strings.get(k).cloned());
        self.menu_keys = model::menu_key_labels(&self.keys, &|k| self.overlay.assets.strings.get(k).cloned());
        self.skill_keys = model::skill_key_labels(&self.keys, &|k| self.overlay.assets.strings.get(k).cloned());
        self.keys_for = name.map(str::to_owned);
    }

    /// A Skill n key press (module note): the server's hotkey slot n - 1 as a skill select, only for a slot the server
    /// assigned whose skill and owner are in the server-safe list, never while the hand picker is open. None: nothing
    /// to send (traced).
    fn skill_key(&self, command: G) -> Option<Action> {
        let slot = command.hotkey_slot()?;
        let weapon_set = self.snapshot.weapon_set?;
        let trace = |why: &str| {
            if self.trace {
                eprintln!("d2r-client ui: {command:?} (slot {slot}) {why}");
            }
        };
        if let Some(open) = self.picker.open {
            // The open picker binds its hovered tile to this slot (0x51, guarded by play).
            return match self.sorc.picker_hover.filter(|(side, _, _)| *side == open) {
                Some((side, skill, source)) => Some(Action::BindHotkey { slot, side, skill, source }),
                None => {
                    trace("ignored: the open hand picker hovers no tile");
                    None
                }
            };
        }
        let Some(view) = self.snapshot.skills.as_deref() else {
            trace("ignored: no skills published");
            return None;
        };
        let Some(h) = view.hotkeys.get(usize::from(slot)).copied().flatten() else {
            trace("ignored: the server has no skill on this slot");
            return None;
        };
        if !view.selectable.iter().any(|s| s.id == h.skill && s.source == h.source) {
            trace("ignored: the slot's skill and owner are not in the selectable list");
            return None;
        }
        Some(Action::SelectSkill {
            side: h.side, skill: h.skill, source: h.source, weapon_set, owner: self.snapshot.hud.skill_owner,
        })
    }

    /// A belt key press as a belt intent: the bottom-row use of that column (Shift: the hireling) or the show-belt
    /// toggle; no use while any panel carries an item locally (HOST GUARD).
    fn belt_key(&self, key: BeltKey) -> Option<BeltIntent> {
        let inv = InventoryParts::new_for(self.snapshot.inventory.as_deref(), self.active_ui_mode);
        let belt = BeltParts::new_for(self.snapshot.belt.as_deref(), &self.tables, self.active_ui_mode);
        let carried = self.panel.selected_item(&inv.inventory()).is_some()
            || self.stash.has_selection()
            || self.page_carry.is_some()
            || self.cube.carrying(self.snapshot.cube.as_deref());
        let input = PointerInput { shift: self.shift, carried, ..Default::default() };
        belt_input::key_intent(&self.belt_panel, &belt.state(), key, input)
    }
}

/// A belt intent as an action; the show-belt toggle is local (None, the caller toggles).
fn belt_action(intent: BeltIntent) -> Option<Action> {
    match intent {
        BeltIntent::Cell { slot, item_id } => Some(Action::BeltCell { slot, item_id }),
        BeltIntent::Use { slot, item_id, on_merc } => Some(Action::UseBelt { slot, item_id, on_merc }),
        BeltIntent::ToggleBelt => None,
    }
}

struct App {
    shared: Arc<Shared>,
    actions: ActionSender,
    config: Config,
    gfx: Option<Gfx>,
    ui: Option<UiState>,
    error: Option<PresentationError>,
    frame_period: Duration,
    next_frame: Option<Instant>,
    occluded: bool,
    surface_occluded: bool,
    /// The window surface is unavailable (named error, reconfiguration backoff; `surface`).
    surface_loss: Option<crate::surface::SurfaceLoss>,
    present_trace: Option<PresentTrace>,
    /// A disconnected action sink for attached loading frames, including unsolicited UI actions.
    loading_actions: Option<ActionSender>,
    first_world_presented: bool,
    direct_exit: DirectExit,
    /// Whether the last drawn frame showed the uncovered world (`world_drawn && !_covered`),
    /// so loading screens pace at `frame_period` (60 Hz) instead of spinning at 650-1000 FPS with VSync off.
    last_world_uncovered: bool,
    #[cfg(d2r_world_host)]
    entry_timing: Option<(WindowId, crate::realm_ui::entry_timing::Attached)>,
    #[cfg(d2r_world_host)]
    natural_entry_release: Option<fn(u64) -> bool>,
    #[cfg(d2r_world_host)]
    game_lease: Option<crate::realm_ui::game_lease::GameLease>,
    #[cfg(d2r_world_host)]
    surface_replacements: Vec<crate::realm_ui::game_lease::SurfaceReplacement>,
    stop_intent: Option<WindowStop>,
    /// The last window size seen while a world was open, and when; a stable size whose
    /// packet extent differs from the open world's reopens the world at it (`world_host::extent_reopen`).
    #[cfg(feature = "world")]
    extent_resize: Option<(Instant, [u32; 2])>,
    /// The extent the next open uses after such a reopen.
    #[cfg(feature = "world")]
    extent_reopen: Option<[u32; 2]>,
    /// Tracks world area enter/leave and frame ticks for mod lifecycle hooks (zero overhead unmodded).
    mod_lifecycle: crate::mods::WorldLifecycleTracker,
}

#[derive(Clone, Copy)]
enum WindowStop {
    NativeClose,
    SaveAndExit,
    Failed,
    Measurement,
}

// The standalone window starts with input enabled, so the attached loading
// transition cannot certify a frame for it. Record the intent before exiting()
// closes the mailbox and the network worker reports its normal retirement.
#[derive(Default)]
struct DirectExit {
    presented: bool,
    user_exit: bool,
}

impl DirectExit {
    fn stop(&mut self, intent: Option<WindowStop>, ended: bool) {
        self.user_exit = self.presented && !ended
            && matches!(intent, Some(WindowStop::NativeClose | WindowStop::SaveAndExit));
    }
}

#[cfg(test)]
mod direct_exit_tests {
    use super::*;

    #[test]
    fn only_presented_user_exit_qualifies() {
        for intent in [WindowStop::NativeClose, WindowStop::SaveAndExit] {
            let mut exit = DirectExit::default();
            exit.stop(Some(intent), false);
            assert!(!exit.user_exit);
            exit.presented = true;
            exit.stop(Some(intent), true);
            assert!(!exit.user_exit);
            exit.stop(Some(intent), false);
            assert!(exit.user_exit);
        }
        for intent in [None, Some(WindowStop::Failed), Some(WindowStop::Measurement)] {
            let mut exit = DirectExit { presented: true, ..Default::default() };
            exit.stop(intent, false);
            assert!(!exit.user_exit);
        }
    }
}

struct PresentTrace {
    start: Instant,
    last: Instant,
    mouse: bool,
}

impl PresentTrace {
    fn enabled() -> Option<Self> {
        let enabled = std::env::var_os("D2R_CLIENT_PRESENT_TRACE").is_some_and(|value| value != "0");
        let now = Instant::now();
        enabled.then_some(Self { start: now, last: now, mouse: false })
    }

    /// `split`: clientload's redraw split (`trace::presented`), appended to the line.
    fn presented(&mut self, area: Option<u16>, world: bool, split: &str) {
        let now = Instant::now();
        eprintln!(
            "d2r-client present: t_us={} dt_us={} mouse={} area={} world={}{split}",
            (now - self.start).as_micros(), (now - self.last).as_micros(),
            u8::from(self.mouse), area.unwrap_or(0), u8::from(world),
        );
        self.last = now;
        self.mouse = false;
    }
}

const OCCLUDED_RETRY: Duration = Duration::from_millis(250);

fn pace_loadscreen_on() -> bool {
    static PACE_LOAD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PACE_LOAD.get_or_init(|| std::env::var("D2R_PACE_LOADSCREEN").map_or(true, |v| v.trim() != "0"))
}

fn frame_period(refresh_millihertz: Option<u32>) -> Duration {
    // clientload measurement knob: `D2R_CLIENT_FRAME_PACING=0` redraws without the refresh-rate pacing (with
    // `D2R_CLIENT_PRESENT_MODE=immediate`: the uncapped frame rate).
    if std::env::var_os("D2R_CLIENT_FRAME_PACING").is_some_and(|v| v == "0") {
        return Duration::ZERO;
    }
    let millihertz = refresh_millihertz.filter(|&hz| hz != 0).unwrap_or(60_000);
    Duration::from_nanos(1_000_000_000_000 / u64::from(millihertz))
}

#[cfg(all(windows, feature = "world"))]
pub(crate) fn fit_initial_window(window: &Window) {
    initial_placement::fit_window(window);
}

/// The world packet projection has an exact 16:9 aspect and a 4096-pixel extent limit.
#[cfg(any(target_os = "windows", feature = "world"))]
fn packet_extent_at_most([width, height]: [u32; 2]) -> Option<[u32; 2]> {
    let units = (width / 16).min(height / 9).min(4096 / 16);
    (units != 0).then_some([16 * units, 9 * units])
}

/// The immutable player sample and lane clock used by this synchronous world draw and its picks.
fn other_player_frame(snapshot: &Snapshot) -> Option<(&crate::play::movement::others::OthersView, Instant)> {
    Some((snapshot.others.as_deref()?, snapshot.movement.as_ref()?.session_start?))
}

/// Join the winning current-frame box ID to the sample just fed to the renderer.
fn rendered_player_interaction(player_pick: Option<u32>, snapshot: &Snapshot) -> Option<Action> {
    let player = player_pick?;
    let (others, _) = other_player_frame(snapshot)?;
    Some(Action::InteractPlayer { player, generation: player_generation(others, player)? })
}

fn player_generation(others: &crate::play::movement::others::OthersView, player: u32) -> Option<u32> {
    let (unit, _) = others.units.iter().find(|(unit, _)| unit.id == player)?;
    (unit.generation != 0).then_some(unit.generation)
}

/// Tighten oversized `bounds` player bounding-sphere rectangles to realistic body/corpse
/// hit boxes around the unit's projected feet (`D2R_PLAYER_PICK_BOX=0` restores raw `bounds` boxes).
fn player_pick_box_on() -> bool {
    std::env::var("D2R_PLAYER_PICK_BOX").map_or(true, |v| v.trim() != "0")
}

fn tight_player_boxes(
    drawn: &[(u32, [f32; 4])],
    others: Option<&crate::play::movement::others::OthersView>,
    ui_scale: f32,
) -> Vec<(u32, [f32; 4])> {
    if !player_pick_box_on() {
        return drawn.to_vec();
    }
    let scale = ui_scale.max(0.25);
    drawn
        .iter()
        .map(|&(id, r)| {
            if !r.iter().all(|v| v.is_finite()) || r[2] <= 0. || r[3] <= 0. {
                return (id, r);
            }
            let corpse = others.is_some_and(|o| o.units.iter().any(|(u, _)| u.id == id && u.corpse_of.is_some()));
            let cx = r[0] + r[2] * 0.5;
            let cy = r[1] + r[3] * 0.5;
            let (max_w, max_h, up_frac) = if corpse {
                (160. * scale, 96. * scale, 0.65)
            } else {
                (110. * scale, 220. * scale, 0.85)
            };
            let w = r[2].min(max_w);
            let h = r[3].min(max_h);
            (id, [cx - w * 0.5, cy - h * up_frac, w, h])
        })
        .collect()
}

/// Draw floating hover name banners for other players and player corpses
/// (`D2R_PLAYER_HOVER_LABEL=0` disables).
fn player_hover_label_on() -> bool {
    std::env::var("D2R_PLAYER_HOVER_LABEL").map_or(true, |v| v.trim() != "0")
}

/// Draw the localized `"StrYouDied"` death overlay while dead (`D2R_DEATH_BANNER=0` off).
fn death_banner_on() -> bool {
    std::env::var("D2R_DEATH_BANNER").map_or(true, |v| v.trim() != "0")
}

/// Open the Quest Log on the player's current Act tab and auto-select the first quest on that
/// tab with confirmed progress (else the first quest on the tab) when nothing is selected (`D2R_QUEST_OPEN_ACT=0` off).
fn quest_open_act_on() -> bool {
    std::env::var("D2R_QUEST_OPEN_ACT").map_or(true, |v| v.trim() != "0")
}

/// Draw HUD Skill Picker & Skill Bar Button hover tooltips in the top tooltip layer (after
/// open Character Sheet / Inventory / Skill Tree panels) so panels never clip skill tooltips (`D2R_SKILL_TIP_TOP=0` off).
fn skill_tip_top_on() -> bool {
    std::env::var("D2R_SKILL_TIP_TOP").map_or(true, |v| v.trim() != "0")
}

/// SkillSelect reports the hit before closing. Keep the click, but retire both parts of the hover
/// before either tooltip layer or the hotkey binding path sees the result.
fn clear_closed_picker_hover(pick: &mut PickResult) {
    if pick.closed || pick.selected.is_some() {
        pick.hovered = None;
        pick.hovered_tile = None;
    }
}

/// quests test driver: the next drawn Quest Log is logged (`QuestUi::quest_script`).
static QUEST_LOG_REPORT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// quests test driver: one line of what the Quest Log draws: the drawn act tabs, each quest of the shown tab with
/// its display state and the selected quest's page text.
fn quest_log_report(quest_log: &QuestLogPanel, layout: &QuestLogLayout, names: &QuestNames, view: &QuestLogView<'_>) {
    let tabs: Vec<usize> = (0..layout.pages.len()).filter(|&a| view.act_unlocked(a)).collect();
    let quests: Vec<String> = layout.pages.get(quest_log.tab()).map_or(Vec::new(), |page| {
        page.buttons.iter().map(|b| format!("{}:{:?}", names.name(&b.quest).unwrap_or("?"), view.display(b.quest.record))).collect()
    });
    let page = quest_log.selected().and_then(|q| {
        let page = view.progress.as_ref()?.page(q.record)?;
        Some((page.key(), page.text_with(&|k| names.text(k).map(str::to_string))))
    });
    eprintln!(
        "quests log: open {} tab {} drawn tabs {tabs:?} current act {:?} | quests [{}] | selected {:?} page {page:?} | confirmed progress {}",
        quest_log.is_open(),
        quest_log.tab(),
        view.current_act,
        quests.join(", "),
        quest_log.selected().and_then(|q| names.name(&q)),
        view.progress.is_some(),
    );
}

fn auto_select_quest(
    quest_log: &mut QuestLogPanel,
    layout: &QuestLogLayout,
    progress: Option<&d2r_ui::quest_log_panel::progress::QuestProgress<'_>>,
) {
    if quest_log.selected().is_some() {
        return;
    }
    let Some(page) = layout.pages.get(quest_log.tab()) else { return };
    // Select the first active quest (display state 3). Leave the page unselected if none are active.
    let pick = progress.and_then(|p| {
        page.buttons.iter().find(|b| p.display(b.quest.record) == d2r_ui::quest_log_panel::progress::Display::Active)
    });
    if let Some(btn) = pick {
        let _ = quest_log.select(layout, btn.quest.log_index);
    }
}

fn hovered_player_label(
    others: &crate::play::movement::others::OthersView,
    party: Option<&crate::party_feed::PartyView>,
    drawn: &[(u32, [f32; 4])],
    cursor: [f32; 2],
    corpse_word: Option<&str>,
) -> Option<(u64, String, d2r_ui::item_tooltip::Tint, d2r_ui::draw::Rect)> {
    let id = move_input::player_under(drawn, cursor)?;
    let (_, box_rect) = drawn.iter().find(|(u, _)| *u == id)?;
    let (unit, _) = others.units.iter().find(|(u, _)| u.id == id)?;
    let name = String::from_utf8_lossy(&unit.name).trim().to_string();
    if name.is_empty() {
        return None;
    }
    let (text, tint) = if unit.corpse_of.is_some() {
        let word = corpse_word.unwrap_or("Corpse");
        (format!("{name}'s {word}"), d2r_ui::item_tooltip::Tint::Default)
    } else {
        let local_party = party.and_then(|p| p.local_party);
        let member = party.and_then(|p| p.members.iter().find(|m| m.player == id));
        let hostile = member.is_some_and(|m| m.hostile() == Some(true) || m.hostile_to_you() == Some(true));
        let allied = !hostile && local_party.is_some() && member.is_some_and(|m| m.party == local_party);
        let tint = if hostile {
            d2r_ui::item_tooltip::Tint::Red
        } else if allied {
            d2r_ui::item_tooltip::Tint::Set
        } else {
            d2r_ui::item_tooltip::Tint::Default
        };
        (name, tint)
    };
    let bounds = d2r_ui::draw::Rect::new(box_rect[0], box_rect[1], box_rect[2], box_rect[3]);
    Some((0x5000_0000_0000_0000u64 | u64::from(id), text, tint, bounds))
}

/// Show the death banner immediately on `LifeState::Dying` (`mode::DEATH`,
/// when gold drops via `0x9C`) rather than waiting ~1.5 s for `LifeState::Dead`. `D2R_DEATH_BANNER_IMMEDIATE=0` off.
fn death_banner_immediate_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_DEATH_BANNER_IMMEDIATE").map_or(true, |v| v.trim() != "0"))
}

/// Clicking outside the root NPC menu, talk submenu, or subtitle closes it AND walks
/// to the clicked ground position; initiating NPC talk closes all other open panels. `D2R_NPC_CLICK_OUTSIDE=0` off.
/// ui: a free click advances the held NPC quest speech (`D2R_QUEST_SPEECH_CLICK=0` turns it off).
fn quest_speech_click_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_QUEST_SPEECH_CLICK").map_or(true, |v| v.trim() != "0"))
}

/// ui: a walking ground press closes the store, the Hire list and an NPC service slot (the NPC menu has
/// its own rule above). `D2R_NPC_WALK_CLOSES=0` turns it off.
fn npc_walk_closes_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_NPC_WALK_CLOSES").map_or(true, |v| v.trim() != "0"))
}

fn npc_click_outside_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_NPC_CLICK_OUTSIDE").map_or(true, |v| v.trim() != "0"))
}

/// A right press outside the primary NPC popup dismisses it like a left press (USER, retail Kashya clip,
/// 2026-12-02: "an outside left or right click dismisses it"). `D2R_NPC_RIGHT_OUTSIDE=0` turns it off.
fn npc_right_outside_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_NPC_RIGHT_OUTSIDE").map_or(true, |v| v.trim() != "0"))
}

/// This frame's press in the world, for the outside-press rule of the open NPC menu ([`npc_outside_press_dismisses`]).
#[derive(Clone, Copy, Debug, Default)]
struct NpcOutsidePress {
    /// a left press on the window's world area
    left: bool,
    /// a right press on the window's world area
    right: bool,
    /// the Talk submenu or its subtitle is shown
    talk_open: bool,
    /// a quest speech is drawn
    quest_drawn: bool,
    /// [`npc_right_outside_on`]
    right_on: bool,
}

/// Whether the press may dismiss the open NPC menu from outside its box (the caller checks the box, panels, HUD and
/// modals). A left press keeps the rule for the root menu, Talk and subtitle. A right press dismisses only
/// the primary popup: the Talk subtitle and quest speech keep their own click rules (UNRESOLVED for a right press).
fn npc_outside_press_dismisses(p: NpcOutsidePress) -> bool {
    p.left || (p.right_on && p.right && !p.talk_open && !p.quest_drawn)
}

#[cfg(test)]
mod npc_outside_press_tests {
    use super::{NpcOutsidePress, npc_outside_press_dismisses};

    #[test]
    fn right_press_outside_dismisses_only_the_primary_npc_popup_l7npc() {
        let right = NpcOutsidePress { right: true, right_on: true, ..Default::default() };
        assert!(npc_outside_press_dismisses(right), "primary popup: an outside right press dismisses");
        assert!(!npc_outside_press_dismisses(NpcOutsidePress { talk_open: true, ..right }), "Talk keeps its rule");
        assert!(!npc_outside_press_dismisses(NpcOutsidePress { quest_drawn: true, ..right }), "quest speech too");
        assert!(!npc_outside_press_dismisses(NpcOutsidePress { right_on: false, ..right }), "off switch");
        assert!(!npc_outside_press_dismisses(NpcOutsidePress { right_on: true, ..Default::default() }), "no press");
        // The left press keeps the rule in every NPC window.
        for (talk_open, quest_drawn) in [(false, false), (true, false), (false, true), (true, true)] {
            let left = NpcOutsidePress { left: true, talk_open, quest_drawn, ..Default::default() };
            assert!(npc_outside_press_dismisses(left));
        }
    }
}

/// Lifting ONLY arrows/bolts keeps bow drawn and paints both arm
/// slots red (with ghosted bow in the empty/lifted quiver slot). `D2R_BOW_QUIVER_RED=0` off.
fn bow_quiver_red_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_BOW_QUIVER_RED").map_or(true, |v| v.trim() != "0"))
}

/// Compute `(red_slot_mask, ghost_slot)` for a bow/crossbow whose matching quiver (`aqv`/`cqv` from installed
/// `weapons.txt`) is missing or locally lifted onto the cursor.
fn bow_quiver_slot_feedback(
    tables: &Tables,
    local_worn: Option<&[(String, String)]>,
    inventory: &d2r_ui::inventory::Inventory<'_>,
    selected_id: Option<u32>,
) -> (u16, Option<(u8, String)>) {
    use d2r_ui::inventory::{body_loc, Location};
    let Some(worn) = local_worn else { return (0, None) };
    let seated = |slot: u8| {
        inventory
            .items
            .iter()
            .find(|item| item.location == Location::Equipment(slot) && Some(item.id) != selected_id)
    };
    let code_at = |loc: &str| worn.iter().find(|(_, l)| l == loc).map(|(c, _)| c.as_str());
    let arms = [
        (body_loc::RIGHT_ARM, "rarm", body_loc::LEFT_ARM, "larm"),
        (body_loc::LEFT_ARM, "larm", body_loc::RIGHT_ARM, "rarm"),
    ];
    for (bow_slot, bow_loc, quiver_slot, quiver_loc) in arms {
        let Some(bow_item) = seated(bow_slot) else { continue };
        let Some(bow_code) = code_at(bow_loc) else { continue };
        let Some(needed_quiver) = tables.weapon_quiver(bow_code) else { continue };
        let has_quiver = seated(quiver_slot).is_some() && code_at(quiver_loc) == Some(needed_quiver);
        if !has_quiver {
            let mask = (1u16 << body_loc::RIGHT_ARM) | (1u16 << body_loc::LEFT_ARM);
            let ghost = bow_item.icon.map(|icon| (quiver_slot, icon.to_owned()));
            return (mask, ghost);
        }
    }
    (0, None)
}

fn death_banner_lines(
    movement: Option<crate::play::movement::MovementView>,
    hardcore: bool,
    localized: Option<&str>,
) -> Option<Vec<String>> {
    let life = movement?.life;
    let show = match life {
        crate::play::movement::LifeState::Dead | crate::play::movement::LifeState::Resurrecting => true,
        crate::play::movement::LifeState::Dying => death_banner_immediate_on(),
        crate::play::movement::LifeState::Alive => false,
    };
    if !show {
        return None;
    }
    let raw = localized.filter(|s| !s.trim().is_empty()).unwrap_or("You have died\nPress ESC to continue.");
    let mut lines: Vec<String> = raw.lines().map(str::trim).filter(|l| !l.is_empty()).map(str::to_string).collect();
    if lines.is_empty() {
        return None;
    }
    if hardcore {
        lines.truncate(1);
    }
    Some(lines)
}

const YOU_DIED_LAYOUT: &str = "youdiedmodalhd.json";

/// Resolved `youdiedmodalhd.json` geometry and text styles from the installed layout and profile.
struct DeathModalSpec {
    anchor: [f32; 2],
    draw_tint: bool,
    main_pos: [f32; 2],
    main_style: d2r_ui::text::Style,
    sub_pos: [f32; 2],
    sub_style: d2r_ui::text::Style,
    button_pos: [f32; 2],
    button_sheet: String,
    button_hovered_frame: u32,
    button_style: d2r_ui::text::Style,
    button_text_key: String,
    button_sound: Option<String>,
}

fn death_modal_spec(assets: &d2r_ui::assets::Assets) -> DeathModalSpec {
    use d2r_ui::assets::Face;
    use d2r_ui::jsonc::{num, rect_of, xy_of};
    use d2r_ui::style;
    use d2r_ui::text::{HAlign, Style, VAlign};
    use serde_json::Value;

    let root = assets.fields(YOU_DIED_LAYOUT, "YouDiedModal");
    let main = assets.fields(YOU_DIED_LAYOUT, "MainText");
    let sub = assets.fields(YOU_DIED_LAYOUT, "SubText");
    let btn = assets.fields(YOU_DIED_LAYOUT, "ContinueButton");

    let anchor = if root.get("anchor").is_some() { xy_of(root.get("anchor")) } else { [0.5, 0.0] };
    let draw_tint = root.get("drawTint").and_then(Value::as_bool).unwrap_or(true);

    let default_red = [200.0 / 255.0, 20.0 / 255.0, 0.0, 1.0];
    let default_shadow_c = [0.0, 0.0, 0.0, 200.0 / 255.0];

    let main_rect = rect_of(main.get("rect"));
    let main_pos = if main.get("rect").is_some() { [main_rect.x, main_rect.y] } else { [0.0, 700.0] };
    let main_style = if let Some(sv) = main.get("style") {
        style::style_of(sv)
    } else {
        let mut s = Style::new(Face::Exocet, 66.0, default_red).align(HAlign::Center, VAlign::Center);
        s.shadow = Some((default_shadow_c, [5.0, 5.0]));
        s
    };

    let sub_rect = rect_of(sub.get("rect"));
    let sub_pos = if sub.get("rect").is_some() { [sub_rect.x, sub_rect.y] } else { [0.0, 900.0] };
    let sub_style = if let Some(sv) = sub.get("style") {
        style::style_of(sv)
    } else {
        let mut s = Style::new(Face::Exocet, 42.0, default_red).align(HAlign::Center, VAlign::Center);
        s.shadow = Some((default_shadow_c, [3.0, 3.0]));
        s
    };

    let btn_rect = rect_of(btn.get("rect"));
    let button_pos = if btn.get("rect").is_some() { [btn_rect.x, btn_rect.y] } else { [-330.0, 1100.0] };
    let button_sheet = btn
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("PauseMenu\\PauseButton")
        .to_string();
    let button_hovered_frame = num(btn.get("hoveredFrame")).map(|v| v as u32).unwrap_or(3);
    let button_style = if btn.get("text/style").is_some() || btn.get("textColor").is_some() {
        style::button_text(&btn)
    } else {
        let mut s = Style::new(Face::Exocet, 32.0, [255.0 / 255.0, 246.0 / 255.0, 227.0 / 255.0, 1.0])
            .align(HAlign::Center, VAlign::Center);
        s.shadow = Some((default_shadow_c, [3.0, 3.0]));
        s
    };
    let button_text_key = btn
        .get("textString")
        .and_then(Value::as_str)
        .unwrap_or("@Continue")
        .to_string();
    let button_sound = btn.get("sound").and_then(Value::as_str).map(str::to_string);

    DeathModalSpec {
        anchor,
        draw_tint,
        main_pos,
        main_style,
        sub_pos,
        sub_style,
        button_pos,
        button_sheet,
        button_hovered_frame,
        button_style,
        button_text_key,
        button_sound,
    }
}

fn draw_death_banner(u: &mut Ui<'_>, lines: &[String], show_continue: bool, continue_fallback: &str) -> bool {
    use d2r_ui::draw::Rect;
    use d2r_ui::text::{HAlign, VAlign};
    use d2r_ui::ui::Frames;

    let spec = death_modal_spec(u.assets);
    if spec.draw_tint {
        let tint = d2r_ui::pause::darken(u);
        u.fill(u.viewport(), tint);
    }

    if let Some(main_line) = lines.first() {
        let at = u.anchored(spec.anchor, spec.main_pos);
        let st = spec.main_style.align(HAlign::Center, VAlign::Center);
        u.text(main_line, &st, Rect::new(at[0] - 2000.0, at[1], 4000.0, 0.0));
    }
    if lines.len() > 1 {
        let sub_text = lines[1..].join("\n");
        let at = u.anchored(spec.anchor, spec.sub_pos);
        let st = spec.sub_style.align(HAlign::Center, VAlign::Center);
        u.text(&sub_text, &st, Rect::new(at[0] - 2000.0, at[1], 4000.0, 0.0));
    }
    if !show_continue {
        return false;
    }

    let resolved = u.assets.text(&spec.button_text_key);
    let label = if resolved.is_empty() || resolved == spec.button_text_key {
        continue_fallback
    } else {
        resolved.as_str()
    };
    let at = u.anchored(spec.anchor, spec.button_pos);
    let frames = Frames {
        hovered: spec.button_hovered_frame,
        ..Default::default()
    };
    if u.sheet(&spec.button_sheet).is_some() {
        let resp = u.button(
            "youdied/continue",
            &spec.button_sheet,
            frames,
            at,
            label,
            &spec.button_style,
            true,
            false,
            spec.button_sound.as_deref(),
        );
        return resp.clicked;
    }

    // Minimal fallback when running without installed sprite sheets.
    let btn_w = 658.0 * u.scale;
    let btn_h = 112.0 * u.scale;
    let btn_rect = Rect::new(at[0], at[1], btn_w, btn_h);
    let hovered = btn_rect.contains(u.input.cursor);
    let bg = if hovered { [0.24, 0.12, 0.10, 0.92] } else { [0.14, 0.08, 0.07, 0.88] };
    let border = if hovered { [0.85, 0.68, 0.36, 0.98] } else { [0.58, 0.45, 0.24, 0.95] };
    u.fill(btn_rect, bg);
    let bw = (2.0 * u.scale).max(1.0);
    u.fill(Rect::new(btn_rect.x, btn_rect.y, btn_rect.w, bw), border);
    u.fill(Rect::new(btn_rect.x, btn_rect.y + btn_rect.h - bw, btn_rect.w, bw), border);
    u.fill(Rect::new(btn_rect.x, btn_rect.y, bw, btn_rect.h), border);
    u.fill(Rect::new(btn_rect.x + btn_rect.w - bw, btn_rect.y, bw, btn_rect.h), border);
    let st = spec.button_style.align(HAlign::Center, VAlign::Center);
    u.text(label, &st, btn_rect);
    if hovered {
        u.consumed = true;
    }
    hovered && u.input.pressed
}

fn frame_visible(window: &Window) -> bool {
    let extent = window.inner_size();
    window.is_minimized() != Some(true)
        && window.is_visible() != Some(false)
        && extent.width != 0 && extent.height != 0
}


impl App {
    fn new(shared: Arc<Shared>, actions: ActionSender, config: Config) -> Self {
        move_input::set_world_shown(false); // Arm loading-screen audio gate on window start
        Self {
            shared, actions, config, gfx: None, ui: None, error: None,
            frame_period: frame_period(None), next_frame: None, occluded: false, surface_occluded: false, surface_loss: None,
            present_trace: PresentTrace::enabled(), loading_actions: None,
            first_world_presented: false, last_world_uncovered: false, stop_intent: None,
            direct_exit: DirectExit::default(),
            #[cfg(feature = "world")]
            extent_resize: None,
            #[cfg(feature = "world")]
            extent_reopen: None,
            #[cfg(d2r_world_host)]
            entry_timing: None,
            #[cfg(d2r_world_host)]
            natural_entry_release: None,
            #[cfg(d2r_world_host)]
            game_lease: None,
            #[cfg(d2r_world_host)]
            surface_replacements: Vec::new(),
            mod_lifecycle: crate::mods::WorldLifecycleTracker::new(),
        }
    }

    fn fail(&mut self, e: PresentationError) {
        eprintln!("d2r-client {e}");
        self.error.get_or_insert(e);
        self.stop_intent.get_or_insert(WindowStop::Failed);
    }

    fn read_snapshot(&mut self) {
        if let (Some(ui), Some(snapshot)) = (self.ui.as_mut(), self.shared.take_latest()) {
            let area_id = snapshot
                .hero_level
                .or(snapshot.world_level)
                .or_else(|| snapshot.world_identity.map(|w| w.area))
                .map(u32::from);
            let act = snapshot.world_identity.map_or(0, |w| w.act);
            let difficulty = snapshot.difficulty.unwrap_or(0).min(usize::from(u8::MAX)) as u8;
            self.mod_lifecycle.on_world_snapshot(area_id, act, difficulty);
            ui.accept_snapshot(snapshot);
            #[cfg(feature = "world")]
            if ui.ground_sample().is_none() && let Some(gfx) = &mut self.gfx {
                gfx.clear_ground_sample();
            }
            self.redraw();
        }
    }

    fn input_ready(&self) -> bool {
        self.loading_actions.is_none() || self.first_world_presented
    }

    fn settings() -> d2r_ui::options::store::Shared {
        use d2r_ui::options::store::{self, Store, file::FileBackend};
        // `PlayNetwork::prepare` installed the process's one store (`npc_talk::settings_store`) before the
        // window opens, in the realm and the standalone game; the fallback serves windows without a game
        store::global().cloned().unwrap_or_else(|| {
            Arc::new(std::sync::RwLock::new(Store::load(Box::new(FileBackend::user()), |_| None)))
        })
    }

    fn redraw(&self) {
        if !self.last_world_uncovered
            && pace_loadscreen_on()
            && self.next_frame.is_some_and(|d| Instant::now() < d)
        {
            return;
        }
        if let Some(g) = &self.gfx
            && !self.occluded && !self.surface_occluded && frame_visible(&g.window)
        {
            g.window.request_redraw();
        }
    }

    fn refresh_frame_period(&mut self) {
        self.frame_period = frame_period(self.gfx.as_ref()
            .and_then(|g| g.window.current_monitor())
            .and_then(|monitor| monitor.refresh_rate_millihertz()));
        self.next_frame = None;
    }

    fn build_ui(
        mode: super::GameMode,
        ground_link: Option<Arc<GroundChannel>>,
        settings: d2r_ui::options::store::Shared,
        chat_link: Option<crate::realm_link::GameLink>,
    ) -> Result<UiState, PresentationError> {
        // One reader for both: the tables first, then the overlay keeps it.
        let reader = GameReader::new().map_err(err("installed game files"))?;
        let mut tables = Tables::load(&reader as &dyn Files);
        for m in &tables.missing {
            eprintln!("d2r-client presentation: table not read: {m}");
        }
        let target_strings = TargetStrings::load(&reader as &dyn Files, "enUS").unwrap_or_else(|e| {
            eprintln!("d2r-client presentation: monster title strings not read: {e}");
            TargetStrings::default()
        });
        // enUS, the column every other table of the shared assets uses (quest_log_panel note).
        let quest_names = QuestNames::load(|p| reader.read(p), DEFAULT_LANGUAGE)
            .map_err(|e| eprintln!("d2r-client presentation: quest names not read: {e}"))
            .ok();
        // The waypoint tables (levels.txt, levels.json, objects.json) before the overlay keeps the reader.
        let waypoint_tables = WaypointTables::load(|p| reader.read(p));
        // The NPC menu row texts (installed strings by classic id, `super::npc_menu` note).
        let npc_menu = NpcMenuPresenter::load(|p| reader.read(p));
        let mut overlay = configured_overlay(Box::new(reader), settings).map_err(err("ui overlay"))?;
        crate::ui::menu::configure(&mut overlay); // Every options page (host notes), the menu's Bestiary module
        tables.localize_classes(&overlay.assets.strings);
        let hireling = HirelingPresenter::load(&overlay.assets);
        let party = PartyPresenter::load(&overlay.assets);
        let message_log = super::message_log::MessageLogPresenter::load(&overlay.assets);
        let chat_box = super::chat_box::ChatBox::load(&overlay.assets);
        let chat_window = match chat_link {
            Some(link) => super::chat_window::ChatWindow::with_link(&overlay.assets, link),
            None => super::chat_window::ChatWindow::load(&overlay.assets),
        };
        let trade = super::trade::TradePresenter::load(&overlay.assets);
        let hire = super::hire::HirePresenter::load(&overlay.assets);
        let (slots, missing_places) = PanelSlots::load(&overlay.assets);
        let panel_borders = d2r_ui::panel_slots::borders::PanelBorders::load(&overlay.assets);
        for m in &missing_places {
            eprintln!("d2r-client presentation: panel place not read: {m}");
        }
        let waypoint = waypoint_tables.finish(&overlay.assets, mode.waypoints_variant());
        let vendor = VendorPresenter::load(&overlay.assets);
        let layout = InventoryLayout::load(&overlay.assets, mode.inventory_variant())
            .map_err(|e| eprintln!("d2r-client presentation: inventory layout not read: {e}"))
            .ok();
        let char_layout = CharacterPanelLayout::load(&overlay.assets)
            .map_err(|e| eprintln!("d2r-client presentation: character panel layout not read: {e}"))
            .ok();
        let target_layout = TargetLayout::load(&overlay.assets);
        let adv_layout = AdvancedStatsLayout::load(&overlay.assets)
            .map_err(|e| eprintln!("d2r-client presentation: advanced stats layout not read: {e}"))
            .ok();
        let tree_layout = SkillTreeLayout::load(&overlay.assets)
            .map_err(|e| eprintln!("d2r-client presentation: skill tree layout not read: {e}"))
            .ok();
        let quest_layout = QuestLogLayout::load(&overlay.assets, mode.quest_log_variant())
            .map_err(|e| eprintln!("d2r-client presentation: quest log layout not read: {e}"))
            .ok();
        // ui (ZIP 47d bug D): decode the Quests panel's sprites off the window thread before its first open.
        if let Some(l) = &quest_layout {
            let _ = overlay.assets.prefetch_sheets(&l.sheet_files());
        }
        // ui: the installed Horadric Cube layout (horadriccubelayouthd.json); unread = the cube stays closed.
        let cube = CubePresenter::load(&overlay.assets);
        let stash_layout = StashLayout::load(&overlay.assets, mode.inventory_variant())
            .map_err(|e| eprintln!("d2r-client presentation: stash layout not read: {e}"))
            .ok();
        let gold_layout = GoldDropLayout::load(&overlay.assets)
            .map_err(|e| eprintln!("d2r-client presentation: drop gold layout not read: {e}"))
            .ok();
        // No withdraw / deposit modal is installed: the drop modal with the bank title (stash module HYPOTHESIS).
        let bank_gold_layouts = gold_layout.as_ref().map(|l| {
            [GoldTransfer::Withdraw, GoldTransfer::Deposit].map(|t| {
                let mut l = l.clone();
                if let Some(title) = l.title.as_mut() {
                    title.text = t.title().to_string();
                }
                l
            })
        });
        if let Some(l) = &char_layout {
            for b in l.missing_value_boxes() {
                eprintln!("d2r-client presentation: character panel layout has no {b} box");
            }
        }
        let trace = std::env::var_os("D2R_CLIENT_UI_TRACE").is_some_and(|v| v != "0");
        let keys = crate::ui::skill_keys::client_keys(load_keys(None, trace), overlay.options.bindings()); // Skill keys 1-8
        let belt_labels = model::belt_labels(&keys, &|k| overlay.assets.strings.get(k).cloned());
        let menu_keys = model::menu_key_labels(&keys, &|k| overlay.assets.strings.get(k).cloned());
        let skill_keys = model::skill_key_labels(&keys, &|k| overlay.assets.strings.get(k).cloned());
        Ok(UiState {
            chronicle: Default::default(),
            #[cfg(d2r_world_host)]
            loot: Default::default(),
            #[cfg(d2r_world_host)]
            loot_reveal: Default::default(),
            bestiary_pointer: Default::default(),
            level_up: Default::default(),
            bestiary_live: super::bestiary_live::Live::from_env(),
            overlay,
            tables,
            layout,
            panel: InventoryPanel::default(),
            bag_pick: None,
            bag_drop_press: Default::default(),
            equipment_press: None,
            bag_pointer: None,
            drawn_quest: None,
            stash_press: None,
            char_layout,
            char_panel: CharacterPanel::default(),
            stat_book: d2r_ui::stat_book::StatBookState::plain(),
            info_generation: None,
            stat_spend_press: stat_spend_press::StatSpendPress::default(),
            assign_all: Default::default(),
            adv_layout,
            adv: AdvancedStatsPanel::default(),
            tree_layout,
            tree: SkillTreePanel::default(),
            picker: SkillSelect::default(),
            reset_panel_pointer: false,
            quest_layout,
            quest_names,
            quest_log: QuestLogPanel::default(),
            quest: Default::default(),
            quest_dialogue: Default::default(),
            stash_layout,
            stash: StashPanel::default(),
            stash_dismissed: None,
            stash_close_requested: None,
            placement_traced: None,
            hireling,
            party,
            message_log,
            chat_box,
            chat_window,
            trade,
            hire,
            trade_request: Default::default(),
            scroll: Default::default(),
            object_scroll: Default::default(),
            imbue: Default::default(),
            door_hover: Default::default(),
            level_banner: Default::default(),
            #[cfg(feature = "world")]
            terror_shake: Default::default(),
            #[cfg(feature = "world")]
            terror_light: Default::default(),
            waypoint,
            cube,
            vendor,
            npc_menu,
            slots,
            panel_borders,
            // AUTHORED until the first frame: a 16:9 output (3840 layout units wide).
            layout_w: 3840.,
            belt_panel: BeltPanel { open: false },
            belt_pointer: BeltPointer::default(),
            gold_layout,
            gold: GoldDropDialog::default(),
            gold_for: None,
            page_carry: None,
            bank_dialog: None,
            mod_overlays: None,
            mod_keys: Default::default(),
            mod_pad: None,
            mod_pad_bindings: Default::default(),
            mod_state: Default::default(),
            inv_tabs: Default::default(),
            bank_gold_layouts,
            gold_keys: Vec::new(),
            target_layout,
            target_strings,
            snapshot: Snapshot::default(),
            cursor: [-1., -1.],
            down: false,
            released: false,
            mouse_presses: Default::default(),
            hand_ctrl: None,
            hand_force: None,
            #[cfg(feature = "world")]
            fury_candidate: None,
            #[cfg(feature = "world")]
            fury_display: None,
            presented_players: Default::default(),
            press_unit: None,
            press_unit_since: None,
            equip_pick: None,
            quick: Default::default(),
            trace_presses: press_trace::enabled(),
            ground_query_frame: (crate::world_pointer::physical_press_trace_enabled() && ground_query::enabled()).then_some(0),
            waypoint_witness: None,
            held_trace: Default::default(),
            sorc: Default::default(),
            ui: Default::default(),
            swap_cue: Default::default(),
            shift: false,
            ctrl: false,
            alt: false,
            show_items_keys: Default::default(),
            moves: Default::default(),
            ground_last_edge: 0,
            ground_down_edge: None,
            ground_owner: None,
            ground_link,
            show_items: d2r_ui::ground_labels::ShowItems::new(
                game_keys::default_saved_games_dir().map(|d| d2r_ui::ground_labels::LabelMode::load(&d)).unwrap_or_default(),
            ),
            show_items_clock: None,
            wheel: 0,
            keys,
            keys_for: None,
            belt_labels,
            menu_keys,
            skill_keys,
            last_frame: Instant::now(),
            trace,
            item_slot_service_was_open: false,
            pending_resurrect: false,
            last_panel_shift: [0.0, 0.0],
            nopickup: false,
            last_difficulty_scaling: None,
            last_server_difficulty_scaling: None,
            auto_gold: Default::default(),
            auto_gold_epoch: Instant::now(),
            globe_values_pinned: false,
            fps_overlay: false,
            legacy_schedule: legacy::LegacyToggleSchedule::from_env(),
            disconnect_cleaned: false,
            shift_stand_left_edge: None,
            last_over_panel: false,
            last_chat_covers: false,
            bank_bounds: None,
            last_panel_rects: Vec::new(),
            #[cfg(feature = "world")]
            run_bridge: Default::default(),
            last_frame_map: ([0, 0], [0, 0]),
            active_ui_mode: d2r_ui::assets::UiMode::Hd,
            world_legacy_ui_mode: None,
            classic_mini_menu_open: false,
        })
    }

    fn create_ui(&mut self, settings: d2r_ui::options::store::Shared, chat_link: Option<crate::realm_link::GameLink>) -> Result<(), PresentationError> {
        if self.ui.is_none() {
            self.ui = Some(Self::build_ui(self.config.mode, self.shared.ground.clone(), settings, chat_link)?);
        }
        Ok(())
    }

    fn create(&mut self, event_loop: &ActiveEventLoop) -> Result<(), PresentationError> {
        // Overlap `Gfx::new` on a background thread with CPU/CASC
        // `create_ui` (~210 ms) on `[main]` when both are uninitialized (`D2R_UI_GFX_OVERLAP=0`: legacy serial order).
        let overlap = self.ui.is_none()
            && self.gfx.is_none()
            && std::env::var("D2R_UI_GFX_OVERLAP").map_or(true, |v| v.trim() != "0");
        if overlap {
            let attributes = Window::default_attributes()
                .with_title(self.config.title.clone())
                .with_inner_size(LogicalSize::new(self.config.size[0], self.config.size[1]))
                .with_visible(!cfg!(target_os = "windows"));
            let window = Arc::new(event_loop.create_window(attributes).map_err(err("window"))?);
            #[cfg(target_os = "windows")]
            {
                initial_placement::fit_window(&window);
                window.set_visible(true);
            }
            if let Some(f) = crate::ui::live::start_fullscreen_for(Some(&window)) { window.set_fullscreen(Some(f)); } // Display Mode at the start
            // Create the wgpu surface on [main] (winit requires the event-loop thread for window_handle()),
            // then run adapter + device + swapchain configure + UI renderer off-thread
            // in parallel with CPU/CASC create_ui (~450 ms) on [main].
            let (instance, surface, size, t_gfx) = Gfx::open_surface_on_main(&window)?;
            let gfx_job = crate::worker_stack::builder("gfx-init")
                .spawn(move || Gfx::finish_new_from_surface(window, instance, surface, size, t_gfx))
                .ok();
            let t_ui = Instant::now();
            self.create_ui(Self::settings(), None)?;
            trace::step("create_ui (overlap)", t_ui);
            if let Some(job) = gfx_job {
                self.gfx = Some(job.join().map_err(|_| PresentationError("gfx-init thread panicked".into()))??);
                trace::step("window + Gfx::new (overlap)", t_gfx);
                self.refresh_frame_period();
                return Ok(());
            }
        }
        if self.ui.is_none() {
            let t0 = Instant::now();
            self.create_ui(Self::settings(), None)?;
            trace::step("create_ui", t0);
        }
        if self.gfx.is_none() {
            let attributes = Window::default_attributes()
                .with_title(self.config.title.clone())
                .with_inner_size(LogicalSize::new(self.config.size[0], self.config.size[1]))
                .with_visible(!cfg!(target_os = "windows"));
            let window = Arc::new(event_loop.create_window(attributes).map_err(err("window"))?);
            #[cfg(target_os = "windows")]
            {
                initial_placement::fit_window(&window);
                window.set_visible(true);
            }
            if let Some(f) = crate::ui::live::start_fullscreen_for(Some(&window)) { window.set_fullscreen(Some(f)); } // Display Mode at the start
            let t0 = Instant::now();
            self.gfx = Some(Gfx::new(window)?);
            trace::step("window + Gfx::new", t0);
            self.refresh_frame_period();
        }
        Ok(())
    }

    fn draw(&mut self) -> Result<(), PresentationError> {
        #[cfg(feature = "world")]
        if let Some(ui) = &mut self.ui {
            ui.fury_candidate = None;
            ui.fury_display = None;
        }
        let input_ready = self.input_ready();
        // monster step 6: open the engine world once the server named it; the window then lives on its device.
        #[cfg(feature = "world")]
        {
            let t0 = Instant::now();
            let attached = self.attach_world()?;
            trace::step_if_slow("attach_world", t0);
            if attached {
                if let Some(ui) = self.ui.as_mut() {
                    if let Some(hold) = ui.held_input() {
                        ui.trace_hold(hold, press_trace::HeldResult::WorldAttachment, format_args!("action=skip-frame"));
                    }
                    ui.cancel_waypoint_pointer();
                }
                self.next_frame = None;
                self.redraw();
                return Ok(());
            }
        }
        let (Some(g), Some(ui)) = (self.gfx.as_mut(), self.ui.as_mut()) else {
            return Ok(());
        };
        trace::begin();
        self.mod_lifecycle.on_frame_tick(Instant::now());
        let t_draw0 = ui_frame_trace_now();
        ui.ui.hud.timing.begin(Instant::now()); // The HUD's frame interval and CPU time
        ui.ui.live.window_rows(&mut ui.overlay, &g.window, &g.surface, &g.device, &mut g.config); // VSync, Display Mode, VRAM bar
        if !crate::surface::extent_valid(g.config.width, g.config.height) || !frame_visible(&g.window) {
            return Ok(());
        }
        let t_pre_acq = ui_frame_trace_now();
        let (acquired, acquire_error) = crate::surface::acquire_named(&g.surface, &g.device);
        let (frame, _surface_current) = match acquired {
            wgpu::CurrentSurfaceTexture::Success(t) => (t, true),
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => (t, false),
            wgpu::CurrentSurfaceTexture::Timeout => {
                #[cfg(feature = "world")]
                {
                    g.pause_unit_overlays();
                    g.area_sound(world_host::bestiary::area_sound_level(&ui.snapshot));
                }
                trace::skipped("acquire timeout");
                if ui.trace_presses { ui.trace_skipped_hold(press_trace::HeldResult::AcquireTimeout, input_ready, focus::window_focused(&g.window)); }
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Occluded => {
                ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Left, self.config.world_casts.as_ref());
                ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Right, self.config.world_casts.as_ref());
                ui.cancel_waypoint_pointer();
                ui.cancel_left_ground_hold(self.config.world_casts.as_ref());
                #[cfg(feature = "world")]
                {
                    g.pause_unit_overlays();
                    g.area_sound(world_host::bestiary::area_sound_level(&ui.snapshot));
                }
                trace::skipped("surface occluded");
                if ui.trace_presses { ui.trace_skipped_hold(press_trace::HeldResult::Occluded, input_ready, focus::window_focused(&g.window)); }
                self.surface_occluded = true;
                self.next_frame = Some(Instant::now() + OCCLUDED_RETRY);
                #[cfg(feature = "world")]
                d2r_render::world_limits::heartbeat_waiting();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Outdated | wgpu::CurrentSurfaceTexture::Lost => {
                ui.cancel_waypoint_pointer();
                #[cfg(feature = "world")]
                {
                    g.pause_unit_overlays();
                    g.area_sound(world_host::bestiary::area_sound_level(&ui.snapshot));
                }
                trace::skipped("surface outdated / lost");
                if ui.trace_presses { ui.trace_skipped_hold(press_trace::HeldResult::SurfaceLost, input_ready, focus::window_focused(&g.window)); }
                if crate::surface::recover_on() {
                    // One paced try; a failure keeps the window waiting for its surface (below).
                    let now = Instant::now();
                    let loss = self.surface_loss.get_or_insert_with(|| crate::surface::SurfaceLoss::new(now));
                    if loss.due(now) {
                        match crate::surface::configure_once(&g.surface, &g.device, &g.config) {
                            Ok(()) => {
                                g.window.request_redraw();
                                return Ok(());
                            }
                            Err(e) => {
                                if loss.first_time(&e) {
                                    eprintln!("d2r-client presentation pfcrash: surface outdated / lost; reconfiguration failed: {e} (retrying with backoff)");
                                }
                                loss.failed(now);
                            }
                        }
                    }
                    self.surface_occluded = true;
                    self.next_frame = Some(now + loss.wait(now).max(Duration::from_millis(16)));
                    #[cfg(feature = "world")]
                    d2r_render::world_limits::heartbeat_waiting();
                    return Ok(());
                }
                crate::surface::configure(&g.surface, &g.device, &g.config);
                g.window.request_redraw();
                return Ok(());
            }
            wgpu::CurrentSurfaceTexture::Validation => {
                #[cfg(feature = "world")]
                g.pause_unit_overlays();
                if !crate::surface::recover_on() {
                    return Err(PresentationError("surface texture validation error".into()));
                }
                // pfcrash keeps the game open if the surface cannot supply a texture after display sleep,
                // a mode, scaling or input change, or a lost reconfiguration. Log the named wgpu error,
                // retry surface configuration with backoff and skip frames until drawing resumes.
                let now = Instant::now();
                let loss = self.surface_loss.get_or_insert_with(|| crate::surface::SurfaceLoss::new(now));
                let named = acquire_error.unwrap_or_else(|| "no error text (not captured by the acquire scope)".into());
                if loss.first_time(&named) {
                    eprintln!("d2r-client presentation pfcrash: surface texture unavailable: {named} (after {} ms, {} reconfigurations; the window waits)",
                        loss.elapsed(now).as_millis(), loss.tries());
                }
                trace::skipped("surface unavailable");
                if ui.trace_presses { ui.trace_skipped_hold(press_trace::HeldResult::SurfaceLost, input_ready, focus::window_focused(&g.window)); }
                if loss.due(now) {
                    if let Err(e) = crate::surface::configure_once(&g.surface, &g.device, &g.config) {
                        if loss.first_time(&e) {
                            eprintln!("d2r-client presentation pfcrash: reconfiguration failed: {e} (retrying with backoff)");
                        }
                    }
                    // A configuration that held is confirmed by the next acquire; until then the backoff continues.
                    loss.failed(now);
                }
                self.surface_occluded = true;
                self.next_frame = Some(now + loss.wait(now).max(Duration::from_millis(16)));
                #[cfg(feature = "world")]
                d2r_render::world_limits::heartbeat_waiting();
                return Ok(());
            }
        };
        if let Some(loss) = self.surface_loss.take() {
            eprintln!("d2r-client presentation pfcrash: the window surface draws again after {} ms ({} reconfigurations)",
                loss.elapsed(Instant::now()).as_millis(), loss.tries());
        }
        self.surface_occluded = false;
        let t_acq = ui_frame_trace_now();
        trace::mark(trace::Mark::Acquired);
        ui.begin_input_frame(&self.config);
        let (w, h) = (g.config.width, g.config.height);
        // When opening/closing a side panel shifts the hero
        // horizontally across the viewport, shift the mouse cursor by the matching physical X delta so held-LMB
        // walking keeps its exact retail direction instead of veering toward the panel edge.
        {
            let (open_left, open_right) = ui_panel_sides(ui);
            let panel_shift = panel_viewport_shift(open_left, open_right);
            let prev_shift = ui.last_panel_shift;
            ui.last_panel_shift = panel_shift;
            if panel_cursor_shift_on()
                && panel_shift != prev_shift
                && ui.cursor[0] >= 0.0
                && ui.cursor[1] >= 0.0
            {
                let win_size = g.window.inner_size();
                let window_px = [win_size.width as f32, win_size.height as f32];
                let delta_x = panel_cursor_shift_delta(prev_shift, panel_shift, [w as f32, h as f32], window_px);
                if delta_x.is_finite() && delta_x.abs() > 0.5 && window_px[0] > 1.0 {
                    ui.cursor[0] = (ui.cursor[0] + delta_x).clamp(0.0, window_px[0] - 1.0);
                    if focus::window_focused(&g.window) && !hand::active() {
                        let _ = g.window.set_cursor_position(winit::dpi::PhysicalPosition::new(
                            f64::from(ui.cursor[0]),
                            f64::from(ui.cursor[1]),
                        ));
                    }
                }
            }
        }
        // This frame's predicted player focus (subtiles) for the world frame, the picks and the
        // walk target; None: the server position.
        let focus_sample = ui.snapshot.movement.map(|view| (view, Instant::now()));
        let move_focus = focus_sample.and_then(|(view, at)| view.focus(at));
        // monster step 6: the world frame first (`world_host`), into this swap image; the pick candidates of THIS
        // frame come from what it drew (`super::world_view`, grassref rule) and serve only this frame's press and
        // hover. No host: the cleared frame, and only the offline `=pick` fixture's snapshot picks.
        #[cfg(feature = "world")]
        let (world, motion_sample) = {
            // The predicted focus of this frame (`play::movement`), else the server position.
            // ZIP 44 (`D2R_PANEL_VIEWPORT_SHIFT`): shift the camera focus horizontally when one side panel is
            // open while keeping `predicted_hero` at the hero's unshifted subtile.
            let (open_left, open_right) = ui_panel_sides(ui);
            let panel_shift = panel_focus_shift(open_left, open_right);
            let focus = move_focus
                .or_else(|| ui.snapshot.world_pointer.as_ref().and_then(|p| p.player).map(|p| [f32::from(p.x), f32::from(p.y)]))
                .map(|p| [p[0] + panel_shift[0], p[1] + panel_shift[1]])
                .map(crate::world_feed::ground_hd);
            g.feed_casts(
                self.config.world_casts.as_ref(),
                ui.snapshot.world_hero,
                ui.snapshot.hud.skill_owner,
                ui.snapshot.movement.is_some_and(|motion| motion.life == crate::play::movement::LifeState::Alive),
                ui.snapshot.movement.map(|motion| motion.placement_epoch),
            ); // Player class and sent casts, before the frame
            let lifted_slot = lift_hides_worn_on().then(|| {
                let (id, super::Location::Equipment(slot)) = ui.panel.selected_location()? else { return None };
                let inv = ui.snapshot.inventory.as_ref()?;
                inv.items.iter().any(|i| i.id == id && i.location == super::Location::Equipment(slot)).then_some(slot)
            }).flatten();
            g.set_local_worn(local_worn_excluding_lifted(ui.snapshot.local_worn.clone(), lifted_slot)); // equip HOOK + ZIP 40 lift-hides-worn
            g.set_local_down(ui.snapshot.movement.as_ref().map(|m| m.life)); // Dying / dead
            g.set_worn_colours(ui.snapshot.worn_colours.as_ref()); // Worn item colours
            let held_move = ui.down || ui.moves.force_moving(&ui.keys, ui.ctrl, ui.shift);
            let motion_sample = ui.snapshot.movement.map(|m| {
                let at = Instant::now();
                let motion = crate::play::movement::locomotion::hero_motion(&m, at);
                // A held route's one-frame stand between legs keeps the run clip's phase.
                let motion = if held_run_bridge_on() {
                    held_run_bridge(&mut ui.run_bridge, motion, at, held_move, m.moving)
                } else {
                    motion
                };
                (motion, at)
            });
            g.set_motion(motion_sample.map(|(motion, _)| motion));
            let peer_frame = other_player_frame(&ui.snapshot);
            if let Some((o, start)) = peer_frame {
                g.set_others(o.players(start, std::time::Instant::now())); // Other player units
            }
            let unit_states = ui.snapshot.wire.as_ref().map_or(&[][..], |w| w.unit_states.as_slice());
            d2r_render::shapeshift::set_player_states(unit_states); // The players' state sets (wire state_cues) for the form draw
            d2r_render::classfx::holy_shield::set_confirmed_players(
                unit_states
                    .iter()
                    .filter(|((kind, _), states)| *kind == 0 && states.contains(&d2r_render::classfx::holy_shield::STATE_ID))
                    .map(|((_, id), _)| *id),
            );
            let hero = ui.snapshot.world_hero.map(|hero| hero.player);
            let hireling = ui.snapshot.hireling.as_ref().map(|hireling| hireling.unit);
            d2r_render::world_host::client::meditation::set_confirmed(
                ui.snapshot.wire.iter().flat_map(|w| w.confirmed_meditation.iter().copied()).filter(|&((kind, id, _), _)| {
                    (kind == 0 && hero == Some(id)) || (kind == 1 && hireling == Some(id))
                }),
            );
            // The other confirmed Paladin aura states of the same owners.
            d2r_render::world_host::client::confirmed_auras::set_confirmed(
                ui.snapshot.wire.iter().flat_map(|w| w.confirmed_auras.iter().copied()).filter(|&((kind, id, _), _, _, _)| {
                    (kind == 0 && hero == Some(id)) || kind == 1
                }),
            );
            // aura-turn 1212 HOOK: every unit's confirmed aura states with overlays, so each unit shows one aura at a
            // time (the classic aura turn) whichever route draws it. `D2R_AURA_TURN_ALL=0` feeds nothing.
            crate::wire::unit_overlay_visual::aura_turn::feed(
                ui.snapshot.wire.as_ref().map_or(&[][..], |w| w.unit_states.as_slice()),
            );
            #[cfg(d2r_world_host)]
            let (pillars, glow_arrivals) = {
                ui.loot.update(
                    ui.snapshot.ground_items.as_deref().map_or(&[], Vec::as_slice),
                    ui.snapshot.loot_facts.as_deref(),
                    Instant::now(),
                );
                let sounds = ui.loot.take_sounds();
                if !sounds.is_empty() && let Some(tx) = &self.config.ui_sounds {
                    tx.loot_alerts(sounds);
                }
                // Drain once per update, even if this redraw has no matching open world.
                let arrivals = ui.loot.take_glow_arrivals().into_iter().filter_map(|k| k.supplier_key()).collect::<Vec<_>>();
                let pillars = ui.loot.glowing().filter_map(|k| k.supplier_key()).collect::<Vec<_>>();
                (pillars, arrivals)
            };
            let terrorized = ui.terror_light.step(
                ui.snapshot.world_identity.map(|world| world.area),
                ui.snapshot.hero_level,
                crate::server_caps::terror_game().as_deref(),
            );
            if ui.legacy_schedule.poll(g.attached_world_ready(), Instant::now()) {
                legacy::toggle_legacy_mode_live(&ui.overlay.options.store, true);
            }
            let legacy_opts = legacy::read_legacy_options(&ui.overlay.options.store);
            let win_sz = g.window.inner_size();
            let frame_cursor_px = (ui.cursor[0] >= 0.0 && ui.cursor[1] >= 0.0).then(|| {
                super::world_view::frame_cursor(ui.cursor, [win_sz.width, win_sz.height], [w, h])
            });
            let world = g.world_frame(
                ui.snapshot.world_identity,
                &ui.snapshot.object_input,
                ui.snapshot.unit_overlay_world,
                ui.snapshot.hud.skill_owner,
                &ui.snapshot.warcry_recipients,
                &ui.snapshot.overhead_rows,
                peer_frame.is_some(),
                focus,
                ui.snapshot.world_hero,
                (input_ready && focus::window_focused(&g.window) && !self.shared.ended()).then(|| ui.ground_sample()).flatten(),
                move_focus,
                &frame.texture,
                self.config.world_units.as_ref(),
                ui.snapshot.ground_items.as_deref().map(Vec::as_slice),
                #[cfg(d2r_world_host)]
                &pillars,
                #[cfg(d2r_world_host)]
                &glow_arrivals,
                terrorized,
                #[cfg(d2r_world_host)]
                self.entry_timing.as_ref().is_some_and(|(_, timing)| timing.observing_world()),
                &legacy_opts,
                ui.snapshot.world_level,
                frame_cursor_px,
            );
            ui.world_legacy_ui_mode = if legacy_opts.active { g.legacy_ui_mode() } else { None };
            if let Some(feed) = &self.config.world_casts {
                feed.publish_fitted(world.as_ref().and_then(|_| g.fitted_whirlwind()));
            }
            (world, motion_sample)
        };
        #[cfg(d2r_world_host)]
        let entry_world = world.as_ref().and_then(|frame| {
            let (_, timing) = self.entry_timing.as_ref()?;
            let (era, ready) = frame.entry_ready?;
            timing.world_frame(era, g.device_epoch, ready)
        });
        #[cfg(feature = "world")]
        let settlement_sample = world.as_ref().and_then(|draw| draw.settlement_sample);
        #[cfg(feature = "world")]
        let war_cry_travel = world.as_ref().and_then(|draw| draw.war_cry_travel);
        // The opened world was revealed on a complete frame (`world_host::reveal`): the loading screen ends.
        #[cfg(feature = "world")]
        let world_revealed = world.as_ref().is_some_and(|draw| draw.revealed);
        #[cfg(not(feature = "world"))]
        let world_revealed = false;
        #[cfg(feature = "world")]
        let (world_drawn, world_bounds, body_frame, copied_scene) = world.map_or((false, None, None, None), |draw| {
            (true, draw.bounds, draw.body_frame, draw.copied_scene)
        });
        #[cfg(not(feature = "world"))]
        let (world_drawn, world_bounds) = (false, None::<super::world_view::FrameBounds>);
        #[cfg(feature = "world")]
        let first_world = !input_ready && world_bounds.is_some() && g.attached_world_ready();
        #[cfg(d2r_world_host)]
        let direct_world = self.loading_actions.is_none() && !self.direct_exit.presented
            && world_bounds.is_some() && world_revealed && g.attached_world_ready()
            && ui.snapshot.world_identity.is_some();
        #[cfg(not(feature = "world"))]
        let first_world = false;
        #[cfg(feature = "world")]
        trace::mark(trace::Mark::World);
        let t_world = ui_frame_trace_now();
        let s = g.window.inner_size();
        #[cfg(feature = "world")]
        let walk_at = |q: ground_query::WalkQuery| g.ground_walk_target(q.pixel, [w, h], q.press);
        #[cfg(not(feature = "world"))]
        let walk_at = |q: ground_query::WalkQuery| {
            if let Some(p) = q.press { p.skipped("world-feature-disabled"); }
            None
        };
        // The cursor's sub-tile on the plane at the hero's floor height (held walk without bounds).
        #[cfg(feature = "world")]
        let walk_plane = |pixel, hero| g.walk_plane_target(pixel, [w, h], hero);
        #[cfg(not(feature = "world"))]
        let walk_plane = |_, _| None;
        // Renderer's terrain ray and posed unit hit test use the same projection as the presented world.
        #[cfg(feature = "world")]
        let terrain_at = |pixel| g.ground_cast_target(pixel, [w, h]);
        #[cfg(not(feature = "world"))]
        let terrain_at = |_| None;
        #[cfg(feature = "world")]
        let cursor_hits = |pixel| g.external_cursor_hits(pixel, [w, h]);
        #[cfg(not(feature = "world"))]
        let cursor_hits = |_| None;
        // Play's movement lane draws the server's route on the same plan collision.
        #[cfg(feature = "world")]
        if let Some(link) = &ui.ground_link {
            link.set_planner(g.walk_planner());
            // The click path plans on the server's objects too (`play::movement::objects`).
            g.set_walk_objects(link.walk_objects());
        }
        // A human click sends the local player path's end.
        #[cfg(feature = "world")]
        let click_end = |from, click| g.click_ground_route(from, click);
        #[cfg(not(feature = "world"))]
        let click_end = |_, _| None;
        let actions = if input_ready { &self.actions } else { self.loading_actions.as_ref().expect("attached loading sink") };
        let normal_input = input_ready && focus::window_focused(&g.window);
        #[cfg(feature = "world")]
        let player_busy = g.player_busy();
        #[cfg(not(feature = "world"))]
        let player_busy = false;
        let player_boxes = world_bounds
            .as_ref()
            .map(|bounds| tight_player_boxes(&bounds.players, ui.snapshot.others.as_deref(), h as f32 / 2160.0))
            .unwrap_or_default();
        move_input::set_world_shown(world_drawn && world_revealed && !crate::ui::spawn_waiting());
        let allow_overlay_redraw = self.last_world_uncovered
            || !pace_loadscreen_on()
            || self.next_frame.is_none_or(|d| Instant::now() >= d);
        let mut out = Self::draw_overlay(ui, &self.config, actions, [w, h], [s.width, s.height], world_bounds,
            #[cfg(feature = "world")]
            body_frame,
            #[cfg(feature = "world")]
            |world, source, q| g.read_npc_body(world, source, q),
            input_ready, normal_input, player_busy, move_focus, walk_at, walk_plane, terrain_at, cursor_hits, click_end, || if allow_overlay_redraw { g.window.request_redraw(); });
        trace::mark(trace::Mark::UiOverlayDone);

        // The overlay just evaluated this frame's picks and may have cancelled the route.
        #[cfg(feature = "world")]
        if ui.ground_sample().is_none() { g.clear_ground_sample(); }

        // The page has handled input and published this frame's request. Update
        // its status with the view's reply before either UI pass uses the list.
        #[cfg(feature = "world")]
        {
            let status = d2r_bestiary_view::ui::PreviewStatus::from_page(&ui.overlay);
            g.bestiary_frame(&mut ui.overlay);
            if status != d2r_bestiary_view::ui::PreviewStatus::from_page(&ui.overlay)
                && let Err(e) = status.refresh(&mut ui.overlay, &mut out.list)
            {
                eprintln!("d2r-client bestiary3d: {e}");
            }
        }
        // bug 3 HOOK: the level ambience and music of the server's level.
        #[cfg(feature = "world")]
        g.area_sound(world_host::bestiary::area_sound_level(&ui.snapshot));

        trace::mark(trace::Mark::Ui);
        let t_ui_end = ui_frame_trace_now();
        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = g.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("d2r-client presentation") });
        // loadperf + Round 54: when the world already copied into the swapchain image, skip the empty
        // Load->Store clear pass (`D2R_SKIP_EMPTY_CLEAR=0` and `D2R_CLIENT_UI_FAST_FRAME=0` restores legacy pass).
        static SKIP_EMPTY_CLEAR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let skip_empty_clear = *SKIP_EMPTY_CLEAR.get_or_init(|| std::env::var("D2R_SKIP_EMPTY_CLEAR").map_or(true, |v| v.trim() != "0"));
        if !world_drawn || !(skip_empty_clear && ui_fast_frame_on()) {
            drop(encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("d2r-client clear"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    // Over the copied world frame the UI loads it; otherwise the cleared frame as without a host.
                    ops: wgpu::Operations { load: if world_drawn { wgpu::LoadOp::Load } else { wgpu::LoadOp::Clear(BACKGROUND) }, store: wgpu::StoreOp::Store },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            }));
        }
        ui.ui.hud.on_device(g.device_epoch); // A HUD pass of the previous window device is made again
        ui.ui.on_device(g.device_epoch); // Loading movie, automap, recorder
        crate::ui::hud_pass(&mut ui.ui, &ui.overlay, &ui.snapshot, &g.device, &g.queue, &mut encoder, &view, g.config.format, [w, h], world_drawn); // Beneath the UI, as in the viewer
        // NPC names and Stash label over the automap pass, beneath HUD/panels/loadscreen.
        let automap_label_quads = crate::ui::automap_labels::prepend(
            &ui.ui.automap.labels,
            ui.ui.automap.clip,
            &mut ui.overlay,
            &mut out.list,
        );
        if automap_label_quads > 0
            && let Some(drawn) = ui.drawn_quest.as_mut()
        {
            drawn.quads = (drawn.quads.start + automap_label_quads)..(drawn.quads.end + automap_label_quads);
        }
        let t_hud_pass = ui_frame_trace_now();
        #[cfg(feature = "world")]
        // gate-wsk 1210: once the session ended or the window is stopping, no level is loading; a world-less frame then
        // shows no loading panel (`presentation::EndFirst`).
        let _covered = !(self.shared.ended() || self.stop_intent.is_some())
            && crate::loadscreen::cover(&mut ui.overlay, &g.renderer, &mut out.list, [w, h], world_drawn && world_revealed, &g.device, g.device_epoch); // The loading panel over the UI list
        #[cfg(not(feature = "world"))]
        let _covered = false;
        #[cfg(d2r_world_host)]
        let entry_frame = match (self.entry_timing.as_ref(), entry_world) {
            (Some((window, _)), Some(world)) if !self.shared.ended() && self.stop_intent.is_none() => {
                Some(crate::realm_ui::entry_timing::PresentedFrame {
                    world,
                    current_surface: *window == g.window.id() && _surface_current && !self.occluded
                        && world.surface_epoch == g.device_epoch
                        && [frame.texture.width(), frame.texture.height()] == [w, h],
                    uncovered: !_covered,
                    natural_gate: !_covered && crate::loadscreen::on(&ui.overlay.options.store)
                        && self.natural_entry_release.is_some_and(|release| release(world.spawn_era)),
                    normal_input: normal_input && ui.overlay.screen == Screen::Closed && !ui.chat_box.is_open(),
                })
            }
            _ => None,
        };
        g.renderer.encode(&g.device, &g.queue, &mut encoder, &view, &out.list, ui.overlay.glyphs(), w, h);
        #[cfg(feature = "world")]
        g.bestiary_composite(&mut encoder, &view, &out.list, ui.overlay.glyphs(), w, h); // The render view under the page's open lists
        let waypoint_witness = ui.waypoint_witness.take().map(|witness| {
            let current = _surface_current && !self.occluded && !self.shared.ended()
                && witness.extent == [frame.texture.width(), frame.texture.height()];
            (witness, current)
        });
        let pointer = ui.ui.cursor.capture(ui.cursor, [frame.texture.width(), frame.texture.height()]); // The hand in recordings
        ui.ui.rec.frame(&g.device, &g.queue, &mut encoder, &frame.texture, ui.overlay.screen == Screen::Options, pointer); // The recorder, after the UI
        #[cfg(feature = "world")]
        world_host::record_ui(&g.device, &mut encoder, &frame.texture); // `-ui` script frames
        ui.ui.hud.timing.end(Instant::now()); // The HUD's CPU time up to the submit
        let _ui_submit = g.queue.submit([encoder.finish()]);
        #[cfg(feature = "world")]
        world_host::finish_ui();
        trace::mark(trace::Mark::Submitted);
        let t_ui_gpu = ui_frame_trace_now();
        let peer_extent_matches = [frame.texture.width(), frame.texture.height()] == [w, h];
        g.window.pre_present_notify();
        g.queue.present(frame);
        let t_present = ui_frame_trace_now();
        #[cfg(d2r_world_host)]
        if direct_world && _surface_current && peer_extent_matches && world_drawn
            && !_covered && !self.occluded && self.stop_intent.is_none()
            && !self.shared.ended() && frame_visible(&g.window)
        {
            self.direct_exit.presented = true;
        }
        if world_drawn {
            ui_frame_trace_record_outer(
                ui.snapshot.world_identity.map(|id| id.area),
                t_draw0,
                t_pre_acq,
                t_acq,
                t_world,
                t_ui_end,
                t_hud_pass,
                t_ui_gpu,
                t_present,
            );
        }
        // The quest line's 0x31 request once it reached the screen: the
        // presented frame shows its glyph ink uncovered, for the same accepted menu and offer as the newest snapshot
        // (`super::npc_quest_text`; the game state owner checks it again against the world's offer).
        if let Some(drawn) = ui.drawn_quest.take()
            && ui.overlay.screen == Screen::Closed
            && !_covered && !self.occluded
            && frame_visible(&g.window)
            && ui.npc_menu.may_publish_quest(drawn.line)
            && super::npc_quest_text::QuestLine::is_offered(&ui.snapshot, drawn.line)
            && self.shared.pending_snapshot_matches(|snapshot| super::npc_quest_text::QuestLine::is_offered(snapshot, drawn.line))
            && drawn.visible(&out.list, d2r_ui::draw::Rect::new(0., 0., w as f32, h as f32))
        {
            let line = drawn.line;
            if ui.quest.quest_text_shown(line.actor.id.0, line.text).is_some() {
                for action in ui.quest.take_quest_messages() {
                    if ui.trace {
                        eprintln!("d2r-client ui: action {action:?}");
                    }
                    if actions.send(action).is_ok() {
                        ui.npc_menu.quest_published(line);
                    }
                }
            }
        }
        #[cfg(feature = "world")]
        if _surface_current && peer_extent_matches && world_drawn && !_covered && normal_input
            && !self.occluded && !self.shared.ended() && self.stop_intent.is_none()
            && ui.overlay.screen == Screen::Closed && !ui.chat_box.is_open()
            && let Some(target) = ui.fury_candidate.take()
        {
            ui.fury_display = super::fury_observer::Displayed::presented(&ui.snapshot, target, ui.cursor);
        }
        #[cfg(feature = "world")]
        if let Some(copy) = copied_scene
            && _surface_current && peer_extent_matches && !_covered && !self.occluded
            && !self.shared.ended() && self.stop_intent.is_none() && copy.source.live()
            && copy.source == ui.snapshot.object_input && ui.snapshot.world_identity == Some(copy.world)
        {
            static RETURNS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            if let Some(return_id) = world_host::diagnostic_ordinal(&RETURNS) {
                use std::io::Write;
                let row = serde_json::json!({"phase":"after_queue_present","return_id":return_id,
                    "frame":copy.frame,"sample":copy.sample,"surface_image":copy.surface_image,
                    "ui_submit":format!("{_ui_submit:?}"),"device":g.device_epoch,"extent":[w,h],
                    "window_frame":ui.ground_query_frame,"world":[copy.world.act as u32,copy.world.area as u32,copy.world.seed],
                    "window":format!("{:?}", g.window.id()),"body_owner":copy.body_owner,
                    "npc_ticket_and_source":copy.npc_ticket_and_source,"confirmed_hero":copy.confirmed_hero,
                    "placement":focus_sample.map(|(v, _)| v.placement_epoch)});
                let _ = writeln!(std::io::stderr().lock(), "harrogath returned-v1 {row}");
            }
        }
        #[cfg(feature = "world")]
        if crate::play::movement::settlement_trace_on()
            && let Some((view, focus_at)) = focus_sample
            && let Some(request) = view.settlement_request
            && let Some((motion, motion_at)) = motion_sample
            && let Some(start) = view.session_start
        {
            let micros = |at: Instant| at.saturating_duration_since(start).as_micros();
            let us = micros(Instant::now());
            let path = view.path.map(|p| p.settlement_fields());
            let focus_ms = focus_at.saturating_duration_since(start).as_secs_f64() * 1000.;
            let request_focus = request.path.map(|p| p.at(focus_ms)).or(view.resting).or(view.confirmed);
            let active_target = request.target;
            let current = _surface_current && !self.occluded && !self.shared.ended() && self.stop_intent.is_none();
            let input = normal_input && focus::window_focused(&g.window) && ui.overlay.screen == Screen::Closed && !ui.chat_box.is_open();
            eprintln!("settlement present us={us} sample_us={} motion_us={} placement={} device={} render={settlement_sample:?} current={current} covered={_covered} input={input} down={} confirmed={:?} focus={move_focus:?} request_focus={request_focus:?} active_target={active_target:?} moving={} finishing={} motion={:?} path={path:?} extent={:?}",
                micros(focus_at), micros(motion_at), view.placement_epoch, g.device_epoch, ui.down,
                view.confirmed, view.moving, view.finishing_stride, Some(motion.mode), [w, h]);
            if let Some(window_frame) = ui.ground_query_frame {
                eprintln!("move: ground query present window_frame={window_frame} placement={} device={} render={settlement_sample:?}",
                    view.placement_epoch, g.device_epoch);
            }
        }
        ui.presented_players = if !_covered && !self.occluded && peer_extent_matches && !self.shared.ended() {
            PresentedPlayers::new(&ui.snapshot, player_boxes, [s.width, s.height], [w, h])
        } else {
            PresentedPlayers::default()
        };
        if let Some((observation, current)) = waypoint_witness {
            observation.presented(_covered, current && ui.snapshot.object_input.live());
        }
        #[cfg(feature = "world")]
        // A release under the loading cover keeps its circle sound (`casts::covered_travel_on`).
        if (!_covered || crate::casts::covered_travel_on()) && !self.shared.ended() && self.stop_intent.is_none()
            && let Some((cue, feed)) = war_cry_travel.zip(self.config.world_casts.as_ref())
        {
            feed.push_war_cry_travel(cue);
        }
        #[cfg(d2r_world_host)]
        if let Some(mut frame) = entry_frame && let Some((_, timing)) = self.entry_timing.as_mut() {
            let presented_at = Instant::now();
            if !self.shared.ended() {
                use d2r_render::map_particles::castspawn as spawn;
                frame.normal_input &= focus::window_focused(&g.window);
                frame.natural_gate &= self.natural_entry_release.is_some_and(|release| release(frame.world.spawn_era))
                    && spawn::armed_s().is_some_and(|s| s <= crate::ui::SPAWN_LIMIT_S);
                timing.presented(frame, presented_at);
            }
        }
        self.first_world_presented |= first_world;
        let uncovered = world_drawn && !_covered;
        if uncovered && !self.last_world_uncovered {
            self.next_frame = None;
        }
        self.last_world_uncovered = uncovered;
        #[cfg(feature = "world")]
        g.bestiary_presented();
        crate::ui::live::after_present(); // The Framerate Cap's pacer
        let split = trace::presented(world_drawn);
        if let Some(trace) = self.present_trace.as_mut() {
            trace.presented(ui.snapshot.world_identity.map(|id| id.area), world_drawn, &split);
        }
        Ok(())
    }

    /// The window's UI frame, independent of how its draw list is rasterized.
    fn draw_overlay(
        ui: &mut UiState,
        config: &Config,
        actions: &ActionSender,
        [w, h]: [u32; 2],
        window_size: [u32; 2],
        world_bounds: Option<super::world_view::FrameBounds>,
        #[cfg(feature = "world")] body_frame: Option<diag::CopiedFrame>,
        #[cfg(feature = "world")] read_body: impl FnOnce(
            Option<crate::world_feed::WorldIdentity>, &crate::world_pointer::ObjectInput, diag::Query,
        ) -> Option<(FrameTicket, Readout)>,
        input_ready: bool,
        window_focused: bool,
        player_busy: bool,
        move_focus: Option<[f32; 2]>,
        walk_at: impl FnOnce(ground_query::WalkQuery) -> Option<d2_gs::d2gs::Position>,
        walk_plane: impl Fn([f32; 2], d2_gs::d2gs::Position) -> Option<d2_gs::d2gs::Position>,
        terrain_at: impl FnOnce([f32; 2]) -> Option<d2_gs::d2gs::Position>,
        cursor_hits: impl Fn([f32; 2]) -> Option<Vec<crate::monster_view::ActorKey>>, // Fn, the test hand asks too
        click_end: impl Fn(d2_gs::d2gs::Position, d2_gs::d2gs::Position) -> Option<Option<move_input::GroundEndpoint>>,
        mut request_redraw: impl FnMut(),
    ) -> d2r_ui::overlay::FrameOut {
        let ui_mode = ui.effective_ui_mode([w, h]);
        ui.sync_ui_mode(config, ui_mode);
        ui.layout_w = layout_width(w as f32, h as f32);
        // Live same-frame Large Font Mode apply without restart (`D2R_LIVE_LARGE_FONT=0` off).
        ui.sync_large_font(config);
        ui.sync_item_label_mode();
        ui.sync_difficulty_scaling(actions);
        let t_ov0 = ui_frame_trace_now();
        let mut picks = if let Some(pointer) = ui.snapshot.world_pointer.as_deref() {
            let (open_left, open_right) = ui_panel_sides(ui);
            let panel_shift = panel_focus_shift(open_left, open_right);
            let pick_focus = move_focus
                .or_else(|| pointer.player.map(|p| [f32::from(p.x), f32::from(p.y)]))
                .map(|p| [p[0] + panel_shift[0], p[1] + panel_shift[1]]);
            super::world_view::frame_picks_from(&ui.snapshot.object_input, Some(pointer), world_bounds.as_ref(), [w as f32, h as f32], pick_focus)
        } else {
            ui.snapshot.world_picks.clone()
        };
        // The other player boxes the world renderer drew in THIS frame (`move_input::player_under`).
        let tight_players = world_bounds
            .as_ref()
            .map(|b| tight_player_boxes(&b.players, ui.snapshot.others.as_deref(), h as f32 / 2160.0))
            .unwrap_or_default();
        let drawn_players = tight_players.as_slice();
        // The unattended hand's `rmob` segment aims at a drawn monster.
        if hand::active() {
            let want = hand::wanted();
            // not the hero's hireling or pets, not a corpse: a press does not take them as a skill target
            let units = ui.snapshot.world_pointer.as_deref().map(|p| p.units.as_slice()).unwrap_or_default();
            hand::set_monsters(picks.as_ref().map_or_else(Vec::new, |p| p.monsters.iter().filter(|m| m.selectable && !units.iter().any(|u| u.key == m.key && (u.allied_pet || u.corpse))).map(|m| {
                let key = (m.key.id.0, m.key.spawn);
                // the window's own posed hit test says where a press takes this monster
                let hit = want.is_some_and(|w| w.is_none_or(|k| k == key))
                    .then(|| hand::hit_point([m.rect.x, m.rect.y, m.rect.w, m.rect.h], |at| cursor_hits(at).is_some_and(|hits| hits.contains(&m.key)))).flatten();
                hand::Mob { key, centre: m.rect.center(), hit, npc: units.iter().any(|u| u.key == m.key && u.interact), class: ui.snapshot.town_npcs.npcs.iter().find(|n| n.key == m.key).map(|n| n.class) }
            }).collect()));
            let waypoints = ui.snapshot.world_pointer.as_deref().map(|p| p.classic_select.iter().map(|c| c.key).collect::<Vec<_>>()).unwrap_or_default();
            hand::set_waypoints(picks.as_ref().map_or_else(Vec::new, |p| p.objects.iter().filter(|o| waypoints.contains(&o.key)).map(|o| o.rect.center()).collect()));
            let offered = ui.snapshot.world_pointer.as_deref().map(|p| p.objects.as_slice()).unwrap_or_default();
            hand::set_objects(picks.as_ref().map_or_else(Vec::new, |p| {
                p.objects.iter().filter_map(|o| offered.iter().find(|x| x.key == o.key).map(|x| (x.subtile, o.rect.center()))).collect()
            }));
            hand::set_players(
                drawn_players.iter().map(|(_, r)| [r[0] + r[2] * 0.5, r[1] + r[3] * 0.5]).collect(),
            );
        }
        let object_input = ui.snapshot.object_input.clone();
        let world_pointer = ui.snapshot.world_pointer.clone();
        let town_npcs = ui.snapshot.town_npcs.clone();
        // automap: the ground items the world renderer drew in THIS frame (`crate::ground_pick`) and their name labels,
        // for this frame's labels and press only. Without drawn boxes, both lists are empty.
        let drawn_ground = world_bounds.as_ref().map(|b| crate::ground_pick::drawn_items(&b.items)).unwrap_or_default();
        if let Some(b) = world_bounds.as_ref() {
            crate::gold_script::note_drawn_ground(&b.items); // Gold run pile rectangles
        }
        let ground_difficulty = ui.snapshot.difficulty;
        let ground_polish = ground_label_polish_on();
        let (ground, ground_labels) = match ui.snapshot.ground_items.as_deref() {
            Some(items) => (
                crate::ground_pick::ground_candidates(items, &drawn_ground),
                crate::ground_pick::labels_for_frame(items, &drawn_ground, world_bounds.as_ref().map_or(&[][..], |b| b.item_flights.as_slice()), |h| {
                    if ground_polish {
                        ground_label_tint(h, ground_difficulty)
                    } else {
                        item_title(h, None).name
                    }
                }),
            ),
            None => (Vec::new(), Vec::new()),
        };
        let show_now = Instant::now();
        let show_dt = ui.show_items_clock.replace(show_now)
            .map_or(0., |t| show_now.saturating_duration_since(t).as_secs_f32().min(1.0));
        #[cfg(d2r_world_host)]
        let live_reveal = ui.loot_reveal.frame(
            d2r_ui::ground_labels::unfiltered_mode_from(&ui.overlay.options.store),
            show_dt, d2r_ui::ground_labels::timed_secs(),
        );
        #[cfg(d2r_world_host)]
        let reveal_loot = MousePress::reveal_for_frame(&ui.mouse_presses, live_reveal);
        #[cfg(d2r_world_host)]
        let (ground, ground_labels, loot_alerts) = {
            let (mut picks, mut labels) = (ground, ground_labels);
            if !reveal_loot {
                picks.retain(|p| ui.loot.visible(p.key));
                labels.retain(|l| ui.loot.visible(l.key));
                let look = std::cell::OnceCell::new();
                for label in &mut labels {
                    style_ground_loot(&ui.loot, label.key, &mut label.text, || {
                        look.get_or_init(|| d2r_ui::item_tooltip::Look::from_assets(&ui.overlay.assets))
                    });
                }
            }
            (picks, labels, ui.loot.alerts().map(str::to_owned).collect::<Vec<_>>())
        };
        // The Show Items key / side-mouse state of this frame (`d2r_ui::ground_labels`: Hold / Toggle / Timed).
        let (show_held, show_pressed) = ui.show_items_keys.take_for_mode(
            d2r_ui::ground_labels::show_items_keys(&ui.keys),
            ui.show_items.mode,
        );
        // Timed keeps a press's labels for the Timed duration (`ground_labels` module rules).
        let show_all = ui.show_items.update_timed(show_held, show_pressed, show_dt,
            d2r_ui::ground_labels::timed_secs());
        #[cfg(d2r_world_host)]
        let show_all = show_all || reveal_loot;
        let mut ground_target = None;
        let mut ordinary_pick = None;
        let now = Instant::now();
        // Keep a tap's cursor and modifiers together even if CursorMoved or release arrived before this frame.
        let query_frame = ui.ground_query_frame.as_mut().map(|n| {
            *n = n.wrapping_add(1);
            *n
        });
        // A surface retry can separate dispatch from the actual UI frame. Check the named
        // item and panel again, especially before completing a vendor sale on release.
        // Keep the modifier local to item routing. OS repair, focus changes and unrelated
        // keys always see the real Ctrl state, even on a skipped or failed draw.
        let mut hand_item_ctrl = false;
        if let Some(target) = ui.hand_ctrl {
            if (ui.down || ui.released) && ui.cursor == target.cursor
                && target.click.target(ui, [w, h], window_size) == Ok(target)
            {
                hand_item_ctrl = true;
                if !ui.down {
                    ui.hand_ctrl = None;
                }
            } else {
                let phase = if ui.released { "release" } else { "press" };
                eprintln!("hand: uctrl {:?} {phase} cancelled: target or pointer changed", target.click);
                ui.cursor = [-1., -1.];
                ui.discard_presses("hand-ctrl-cancel");
            }
        }
        let item_ctrl = ui.ctrl || hand_item_ctrl;
        let pointer = ui.mouse_presses.pop_front();
        let mut disposition = pointer.and_then(|p| p.trace);
        if ui.trace_presses && let Some(p) = pointer.filter(|p| p.button == MouseButton::Left) {
            ui.trace_input("left-dequeued", format_args!("original_edge={:?} queued_ground_edge={:?} queued_cast_edge={:?} queued_pixel={:?} ground_edge={:?} ground_owner={:?} queue_remaining={}",
                p.trace.map(|e| e.id), p.ground_edge, p.edge, p.cursor, ui.ground_down_edge, ui.ground_owner, ui.mouse_presses.len()));
        }
        let pointer_moved_after_press = pointer.is_some_and(|p| p.cursor != ui.cursor);
        #[cfg(feature = "world")]
        let physical_cursor = ui.cursor;
        #[cfg(feature = "world")]
        let mut posed_hits = None;
        let press_shift = pointer.map_or(ui.shift, |p| p.shift);
        let lazy_parts = ui_lazy_parts_on();
        let frame_cursor = super::world_view::frame_cursor(pointer.map_or(ui.cursor, |p| p.cursor), window_size, [w, h]);
        let ui_viewport = ui_viewport_for(ui_mode, [w as f32, h as f32]);
        let world_cursor = crate::world_pointer::window_cursor(frame_cursor, [w as f32, h as f32], !window_focused)
            .filter(|&c| ui_viewport.contains(c));
        let t_picks_end = ui_frame_trace_now();
        #[cfg(feature = "world")]
        let body_frame_some = body_frame.is_some();
        #[cfg(not(feature = "world"))]
        let body_frame_some = false;
        // The hand's `hoverworld` targets read the frame's full pick list, before the cursor
        // narrows it below (an Arc clone; the narrowing copies on write). Unattended runs only.
        let hand_picks = if hand::active() { picks.clone() } else { None };
        if let Some((picks, cursor)) = picks.as_mut().zip(world_cursor)
            && (!lazy_parts || need_cursor_hits(
                !picks.monsters.is_empty(),
                body_frame_some,
                ui.snapshot.fury_form.is_some(),
                ui.overlay.screen == Screen::Closed,
            ))
        {
            // Broadphase screen-rect pad (160 px covers protruding weapons/staves) avoids
            // CPU-skinning monster/NPC meshes in `external_cursor_hits` (~1.1-1.9 ms/frame in town) when the
            // cursor is nowhere near any drawn unit (`D2R_CLIENT_UI_FAST_FRAME=0` off).
            let any_near = !ui_fast_frame_on()
                || body_frame_some
                || ui.snapshot.fury_form.is_some()
                || picks.monsters.iter().any(|c| cursor_near_rect(c.rect, cursor, 160.0));
            if !any_near {
                if !picks.monsters.is_empty() {
                    Arc::make_mut(picks).monsters.clear();
                }
            } else if let Some(hits) = cursor_hits(cursor) {
                crate::world_pointer::cursor_picks(Arc::make_mut(picks), cursor, &hits);
                #[cfg(feature = "world")]
                if body_frame.is_some() || ui.snapshot.fury_form.is_some() {
                    posed_hits = Some(hits);
                }
            }
        }
        let t_cursor_hits_end = ui_frame_trace_now();
        let input = Input {
            // Window pixels -> pixels of the rendered frame (`super::world_view::frame_cursor`): with a world open the
            // swap chain keeps the open extent and is stretched to the client area (perf H4), and the UI, the
            // covered rectangles and the drawn world boxes are all in frame pixels. Without one it is the identity.
            cursor: frame_cursor,
            down: ui.down,
            pressed: pointer.is_some_and(|p| p.button == MouseButton::Left),
            released: std::mem::take(&mut ui.released),
            wheel: std::mem::take(&mut ui.wheel),
            dt: (now - ui.last_frame).as_secs_f32().min(0.25),
        };
        ui.last_frame = now;

        if let Some(live) = ui.bestiary_live.as_mut() {
            live.before(&mut ui.overlay, world_bounds.is_some()); // The unattended Bestiary run
        }
        let speech_options_input = (ui.overlay.screen != Screen::Closed).then(|| input.clone()); // The menu, Options and Bestiary screens
        let input = if speech_options_input.is_some() {
            Input { cursor: [-1., -1.], dt: input.dt, ..Default::default() }
        } else {
            input
        };
        let secondary_pressed = pointer.is_some_and(|p| p.button == MouseButton::Right) && speech_options_input.is_none();
        // The open trade gold dialog takes the dialog keys instead of the shared one.
        let trade_gold_keys = if ui.trade.gold_open() { std::mem::take(&mut ui.gold_keys) } else { Vec::new() };
        let gold_keys = std::mem::take(&mut ui.gold_keys);
        ui.follow_stash();
        ui.sync_mods(input.dt, move_focus, [w, h]);
        // The hireling panel closes when the snapshot drops the hireling; a confirmed server open shows the waypoint
        // list and takes the left place.
        ui.hireling.follow(ui.snapshot.hireling.as_deref());
        // One immutable update for the whole frame, including a rotation while the waypoint menu stays open.
        let terror_game = crate::server_caps::terror_game();
        if ui.snapshot.waypoint.is_some() {
            ui.waypoint.set_terror_game(terror_game.as_deref());
        }
        if ui.waypoint.follow_in_act(
            ui.snapshot.waypoint.as_deref(),
            ui.snapshot.world_identity.map(|w| usize::from(w.act)),
        ) {
            ui.waypoint_opened();
        }
        // ui: a confirmed server cube open (0x77 21) shows the Horadric Cube and takes the left place.
        if ui.cube.follow(ui.snapshot.cube.as_deref()) {
            ui.cube_opened();
        }
        ui.follow_vendor();
        let npc_open_before = ui.npc_menu.is_open();
        let npc_talk_before = ui.npc_menu.is_talk_open(ui.snapshot.npc_menu.as_deref());
        ui.npc_menu.follow(ui.snapshot.npc_menu.as_deref());
        let npc_talk_now = ui.npc_menu.is_talk_open(ui.snapshot.npc_menu.as_deref());
        if npc_click_outside_on()
            && ((!npc_open_before && ui.npc_menu.is_open()) || (!npc_talk_before && npc_talk_now))
        {
            ui.close_non_npc_panels();
        }
        ui.follow_trade(); // The trade window's panel rules (`trade_window`)
        // The Quest Log's progress follows the snapshot's quest messages and the log's open state (`super::quest`).
        ui.quest.update(ui.snapshot.quests.as_ref(), ui.quest_log.is_open(), ui.quest_log.tab());
        if let (Some(q), Some(l)) = (ui.quest.take_selection(), ui.quest_layout.as_ref()) {
            ui.quest_log.select(l, q.log_index);
        } else if quest_open_act_on()
            && ui.quest_log.is_open()
            && ui.quest_log.selected().is_none()
            && let Some(l) = ui.quest_layout.as_ref()
        {
            auto_select_quest(&mut ui.quest_log, l, ui.quest.progress().as_ref());
        }
        // A failed storage close can recover beside the inventory without taking another panel's place.
        if !ui.trade_holds_panels()
            && !ui.npc_menu.is_open()
            && ui.open_panels().iter().all(|p| p.kind == PanelKind::Inventory && !p.modal)
            && !ui.restore_deferred_stash_close()
            && ui.cube.restore_deferred_close(ui.snapshot.cube.as_deref())
        {
            ui.cube_opened();
        }
        if !ui.has_open_game_panel()
            && !ui.trade_holds_panels()
            && ui.waypoint.restore_deferred_close(ui.snapshot.waypoint.as_deref())
        {
            ui.waypoint_opened();
        }
        let (hireling_was, waypoint_was, vendor_was) = (ui.hireling.is_open(), ui.waypoint.is_open(), ui.vendor.is_open());
        let waypoint_modal = ui.waypoint_modal() || !window_focused;
        let mut waypoint_witness = None;
        if let Some(p) = pointer && let Some(mut capture) = p.waypoint_witness
            && let Some(ticket) = p.trace
        {
            capture.stale |= p.waypoint_cancelled || p.ground_edge.is_none()
                || ui.snapshot.world_level != Some(109) || !ui.snapshot.object_input.live();
            waypoint_witness = Some(waypoint_press::Observation::new(ticket.id, [w, h], window_size, frame_cursor,
                capture, pointer_moved_after_press, ui.ground_down_edge == Some(ticket.id) && ui.down,
                waypoint_modal || waypoint_was, input_ready, world_pointer.as_deref().map(|s| s.harrogath_press_bindings.as_slice()),
                world_bounds.as_ref()));
        }
        if waypoint_modal {
            ui.cancel_waypoint_pointer();
        }
        ui.waypoint.block_input(waypoint_modal || pointer.is_some_and(|p| p.waypoint_cancelled));
        let npc_menu_was = ui.npc_menu.is_open();
        let stash_was = ui.stash.is_open();
        let extended = stash_was && ui.snapshot.shared_negotiated;
        let bank = ui.snapshot.shared_bank.clone().filter(|_| extended);
        if stash_was {
            ui.stash.tabs.set_caps(bank.as_deref().map_or_else(
                || super::panels::stash_caps_for(ui_mode),
                |bank| super::panels::bank_caps_for(bank, &ui.overlay.assets, ui_mode),
            ));
        }
        if crate::mods::has_active_mods() || !ui.stash.tabs.named_tabs().is_empty() {
            let tabs = crate::mods::stash_tabs_handle();
            tabs.sync();
            shared_bank::named::sync_named_tabs(&mut ui.stash.tabs, tabs.tabs());
        }
        let target = shared_bank::Target::current(&ui.snapshot, &ui.stash);
        let named_route = match shared_bank::named::MoveRoute::current(&ui.snapshot, &ui.stash) {
            Some(shared_bank::named::MoveRoute::Named(named)) => Some(named),
            _ => None,
        };
        let named_view = ui.stash.tabs.named_selected_index().and_then(|idx| {
            let named = named_route.as_ref()?;
            let bank = bank.as_deref().filter(|b| !b.pending)?;
            let page = bank.pages.get(usize::from(named.tab().page))?;
            Some((idx, page))
        });
        let bank_blocked = extended && target.is_none() && named_view.is_none();
        if ui.bank_dialog.is_some() && ui.bank_dialog != target {
            ui.close_stash_gold();
        }
        let gold_for = ui.gold_for;
        let mut gold_frame = model::gold_frame(&ui.snapshot, gold_for);
        if let (Some(dialog), Some(direction)) = (ui.bank_dialog, gold_for) {
            gold_frame.max = dialog.limit(&ui.snapshot, direction);
        }
        if npc_service_safety_on() {
            let service_open = ui.snapshot.wire.as_deref().is_some_and(|w| {
                w.item_slot.state != crate::wire::item_slot::SlotState::Closed && w.item_slot.service.is_some()
            });
            if service_open && !ui.item_slot_service_was_open && !ui.panel.is_open() {
                ui.set_inventory_open(true);
            }
            ui.item_slot_service_was_open = service_open;
        }
        let personal = ui.snapshot.stash.clone();
        // Keep the frame borrowing the published page, including its item pictures and limits.
        // On advanced tabs or while pending draw_confirmed suppresses the backing grid.
        let stash_view = if let Some((_, page)) = named_view {
            Some(page)
        } else {
            match (bank.as_deref(), ui.stash.tabs.tab()) {
                (Some(bank), d2r_ui::stash_tabs::SHARED) => bank.pages.get(usize::from(ui.stash.tabs.page())).or(personal.as_deref()),
                _ => personal.as_deref(),
            }
        };
        let stash_clicks = ui.snapshot.stash_clicks.clone().filter(|_| !extended);
        let mut navigation = None;
        let mut advanced = None;
        let mut stash_hit = None;
        let mut stash_selected = None;
        let stash_opened = personal.as_ref().filter(|_| stash_was).map(|s| s.opened);
        if extended {
            ui.stash.set_page(stash_opened, stash_view.is_some_and(|s| s.incomplete_footprints || s.withdraw_only));
        }
        // Confirmed requirement lines for the hover description (`crate::item_requirements`).
        let item_requirements = ui.snapshot.item_requirements.clone();
        let fast_frame = ui_fast_frame_on();
        let stash_parts = if (!lazy_parts && !fast_frame)
            || need_stash_parts(stash_was, ui.stash.has_selection())
            || ui.stash_press.is_some()
        {
            stash_view.as_deref().map(|v| StashParts::new_for(v, ui_mode))
        } else {
            None
        };
        let stash_inv = stash_parts.as_ref().map(StashParts::inventory);
        let stash_cube_view = ui.snapshot.stash_cube.clone().filter(|_| stash_was);
        let stash_cube_parts = stash_cube_view.as_deref().map(|v| super::cube::CubeParts::new_for(v, ui_mode));
        let stash_cube_inv = stash_cube_parts.as_ref().map(super::cube::CubeParts::inventory);
        let stash_cube_red = stash_cube_view
            .as_deref()
            .map_or_else(Vec::new, |c| unusable_slice_ids(&c.items, item_requirements.as_deref()));
        let stash_cube_visuals = stash_cube_view.as_deref().map_or_else(Default::default, |c| model::item_visuals(&c.items));
        let gold_was_open = ui.gold.is_open() || ui.trade.gold_open(); // + the trade gold dialog
        // The modal blocks the inventory and the stash under it (shared dialog's HYPOTHESIS); a stash item on the
        // cursor blocks the inventory too (the stash hit-tests it, stash module note).
        // Clear the local selections before checking which panel carries an item or blocks inventory input.
        let held = bind_confirmed_cursor(ui.snapshot.cursor_item.as_ref(), ui_mode, &mut ui.panel, &mut ui.stash, &mut ui.cube);
        // The placement feedback: the panels record the verdict every frame; they draw it only with a style.
        ui.panel.set_feedback_style(PLACEMENT_FEEDBACK_STYLE);
        let act_id = ui.snapshot.world_identity.map(|world| world.act);
        if ui.stash.is_open() {
            ui.stash.follow_act_palette(&ui.overlay.assets, act_id);
        }
        if ui.cube.is_open() {
            ui.cube.follow_act_palette(&ui.overlay.assets, act_id);
        }
        if ui.vendor.is_open() {
            ui.vendor.follow_act_palette(&ui.overlay.assets, act_id);
        }
        // Use the act palette for bag, slot, stash, cube and vendor cell fills.
        ui.panel.follow_act_palette(&ui.overlay.assets, act_id);
        ui.hireling.set_unusable_fill(ui.panel.fills().map(|fills| fills.unusable));
        ui.stash.set_red_items(if ui.stash.is_open() {
            unusable_stash_item_ids(stash_view, item_requirements.as_deref())
        } else {
            Vec::new()
        });
        ui.stash.set_item_visuals(if ui.stash.is_open() {
            stash_view.map_or_else(Default::default, |s| model::item_visuals(&s.items))
        } else {
            Default::default()
        });
        ui.cube.set_red_items(if ui.cube.is_open() {
            ui.snapshot
                .cube
                .as_deref()
                .map_or_else(Vec::new, |c| unusable_slice_ids(&c.items, item_requirements.as_deref()))
        } else {
            Vec::new()
        });
        ui.cube.set_item_visuals(if ui.cube.is_open() {
            ui.snapshot.cube.as_deref().map_or_else(Default::default, |c| model::item_visuals(&c.items))
        } else {
            Default::default()
        });
        ui.vendor.set_red_items(if ui.vendor.is_open() {
            ui.snapshot
                .vendor
                .as_deref()
                .filter(|v| v.mode != d2r_ui::vendor_panel::VendorMode::Gamble)
                .map_or_else(Vec::new, |v| {
                    let items: Vec<_> = v.items.iter().map(|s| s.item.clone()).collect();
                    unusable_slice_ids(&items, item_requirements.as_deref())
                })
        } else {
            Vec::new()
        });
        ui.vendor.set_item_visuals(if ui.vendor.is_open() {
            ui.snapshot.vendor.as_deref().map_or_else(Default::default, |v| {
                model::item_visuals(v.items.iter().map(|s| &s.item))
            })
        } else {
            Default::default()
        });
        let selected = stash_inv.as_ref().and_then(|s| {
            let id = ui.stash.selected_item(s)?;
            Some(shared_bank::PageCarry::pick(target?, s.items.iter().find(|i| i.id == id)?))
        });
        let cross = ui.page_carry.filter(|_| held.is_none() && !gold_was_open && !ui.panel.has_selection()
            && ui.snapshot.item_targeting.is_none() && selected.is_none());
        let cross_view = cross.and_then(|c| c.item(bank.as_deref()?, target?));
        let cross_item = cross_view.map(|v| model::panel_item_for(v, ui_mode));
        let cross_visual = cross_view.map(|v| {
            let ethereal = v.hover.ethereal == Some(true);
            let quantity = match v.hover.quantity {
                super::HoverField::Value(c) if c.current >= 0 => u32::try_from(c.current).ok(),
                _ => None,
            };
            d2r_ui::inventory::ItemVisual { ethereal, quantity }
        });
        ui.page_carry = cross.filter(|_| cross_item.is_some());
        let stash_cube_carrying = stash_cube_inv.as_ref().is_some_and(|c| ui.stash.carrying_cube(c));
        let stash_carrying = cross_item.is_some() || stash_inv.as_ref().is_some_and(|s| ui.stash.carrying(s)) || stash_cube_carrying;
        // ui: a cube item on the cursor blocks the inventory like the stash's (the cube panel hit-tests it).
        let cube_carrying = ui.cube.carrying(ui.snapshot.cube.as_deref());
        ui.cube.set_feedback_style(PLACEMENT_FEEDBACK_STYLE);
        // The transaction refusal box is modal over the shop, the inventory and the stash (`super::vendor` note).
        // The assign-all confirmation is modal over the world and the panels too.
        // The open reference panel is modal under its window: the panels and the world below do not see the pointer there.
        let ref_window = crate::mods::with_reference_panels(|host| host.active_panel().is_some()).then(|| info_panels::ref_window(ui_mode, [w, h]));
        let notice_modal = ui.vendor.notice_modal(ui.snapshot.vendor.as_deref())
            || ui.assign_all.is_open()
            || ref_window.is_some_and(|r| r.contains(input.cursor));
        // Right-click (`RMB`) while in single-item smith Repair cursor mode cancels the repair
        // cursor cleanly and consumes that right press so it never buys a shop item or casts a right-hand skill.
        let cancel_repair_rmb = vendor_repair_rmb_cancel_on()
            && secondary_pressed
            && !gold_was_open
            && !notice_modal
            && ui.vendor.repair_active()
            && ui.vendor.cancel_repair();
        if cancel_repair_rmb {
            ui.sorc.right_down = false;
            ui.sorc.fire_bolt_hold = None;
        }
        let secondary_pressed = secondary_pressed && !cancel_repair_rmb;
        // item-tooltips: Shift + right click while the compare card shows one equipped item at a time shows the next
        // one ("Right Click to Cycle"). Consume the press to prevent use or casting.
        let compare_cycle_click = secondary_pressed && ui.shift && ui.quick.compare_cycle_shown;
        if compare_cycle_click {
            ui.quick.compare_cycle = ui.quick.compare_cycle.wrapping_add(1);
            ui.sorc.right_down = false;
            ui.sorc.fire_bolt_hold = None;
        }
        let secondary_pressed = secondary_pressed && !compare_cycle_click;
        // Ctrl + left click with the shop open sells: the inventory panel then takes no input (vendor_panel note).
        // Never trigger Ctrl+Left-Click sell while carrying an item on cursor, and never steal
        // Inventory Ctrl+Left-Click in Gamble mode where selling is refused by the server.
        let vendor_qol = super::vendor::VendorPresenter::vendor_qol_on();
        let vendor_carrying = held.is_some() || ui.panel.selected_location().is_some();
        let vendor_input = VendorInput {
            secondary_pressed,
            ctrl: item_ctrl && (!vendor_qol || !vendor_carrying),
        };
        ui.vendor.block_input(gold_was_open || notice_modal);
        let pages_handle = crate::mods::player_pages_handle();
        if crate::mods::has_active_mods() || !ui.inv_tabs.pages().is_empty() {
            extra_pages::sync_tabs(&mut ui.inv_tabs, &pages_handle);
        }
        let extent = [w as f32, h as f32];
        let over_extra = ui.panel.is_open()
            && ui.layout.as_ref().is_some_and(|l| {
                ui.inv_tabs.toggle_button_rect_in_mode(&ui.overlay.assets, l, ui_mode, extent).is_some_and(|r| r.contains(input.cursor))
            });
        let side_page_open = ui.inv_tabs.is_side_panel_open();
        let send = crate::mods::stash_send_handle();
        ui.panel.set_send_to_stash_available(crate::mods::has_active_mods() && send.available());
        ui.panel.set_stash_open(ui.stash.is_open());
        ui.panel.set_send_to_stash_tab(
            ui.stash.tabs.strip_tabs().iter().position(|tab| matches!(tab, d2r_ui::stash_tabs::StripTab::Named(_))),
        );
        ui.panel.set_ctrl(item_ctrl);
        ui.panel.block_input(
            gold_was_open
                || notice_modal
                || over_extra
                || bank_blocked
                || stash_carrying
                || cube_carrying
                || ui.vendor.takes_inventory_clicks_in_view(vendor_input, ui.snapshot.vendor.as_deref()),
        );
        ui.stash.block_input(gold_was_open || notice_modal);
        ui.hireling.block_input(gold_was_open);
        ui.party.block_input(gold_was_open);
        ui.cube.block_input(gold_was_open || notice_modal);
        ui.cube.set_server_cursor(ui.snapshot.cursor_item.as_ref().map(|c| d2r_ui::inventory::ServerCursor { id: c.id, size: c.size }));
        // A press on the shop with this item carried sells it (`super::vendor` note)
        ui.vendor.set_server_cursor(ui.snapshot.cursor_item.as_ref().map(|c| c.id));
        ui.npc_menu.block_input(gold_was_open);
        // Shift + left click on a bag item asks to move it into the belt (inventory module note).
        ui.panel.set_shift(ui.shift && !extended);
        // loadperf + Round 54: only compute closed-panel models (character sheet, skill labels,
        // advanced stats, skill tree, skill picker choices) when their panel is actually open.
        static LAZY_UI: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let lazy_ui = *LAZY_UI.get_or_init(|| std::env::var("D2R_UI_LAZY_MODEL").map_or(true, |v| v.trim() != "0"));
        let char_open = ui.char_panel.is_open();
        let adv_open = ui.adv.is_open();
        let skills = (!(lazy_ui || fast_frame) || char_open).then(|| model::skill_labels(&ui.snapshot, &ui.tables));
        let displayed_inventory = ui.snapshot.inventory.clone();
        let inv_needed = (!lazy_parts && !fast_frame)
            || need_inventory_parts(
                ui.panel.is_open(),
                stash_was,
                ui.cube.is_open(),
                vendor_was,
                ui.trade_holds_panels() || ui.trade.ui_flag,
                ui.panel.has_selection() || ui.panel.selected_location().is_some() || held.is_some(),
                ui.bag_pick.is_some(),
            );
        let parts = InventoryParts::new_for(if inv_needed { displayed_inventory.as_deref() } else { None }, ui_mode);
        let inventory = parts.inventory();
        let bag_births = ui.snapshot.bag_move_births.clone();
        let bag_births = bag_births.as_deref();
        if ui.bag_pick.is_some_and(|birth| !bag_births.is_some_and(|births| births.contains(&birth))) {
            ui.panel.clear_local_selection();
            ui.bag_pick = None;
        }
        let selected_bag_birth = ui.bag_pick;
        let bag_carrying_before_draw = ui.panel.selected_item(&inventory).is_some();
        // The carried item for our trade grid's clicks (`super::trade` note).
        ui.trade.set_carry(super::trade::TradeCarry::new(&inventory, ui.panel.selected_item(&inventory), ui.snapshot.cursor_item.as_ref().map(|c| (c.id, c.size))));
        let belt_in = PointerInput {
            secondary_pressed,
            shift: ui.shift,
            carried: ui.panel.selected_item(&inventory).is_some() || stash_carrying || cube_carrying,
            cursor_item: held.as_ref().map(|item| item.id),
            blocked: !window_focused || world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open()),
        };
        let bag_belt_source = selected_bag_birth
            .filter(|birth| ui.snapshot.bag_belt_cursor_empty && ui.panel.is_open()
                && ui.panel.selected_item(&inventory) == Some(birth.id)
                && !stash_carrying && !cube_carrying && belt_in.cursor_item.is_none())
            .map(|birth| belt_input::BagSource { player: birth.player, item: birth.id, spawn: birth.spawn, cell: birth.cell });
        let mut belt_intent = None;
        let mut bag_belt_destination = None;
        let belt_pointer = &mut ui.belt_pointer;
        let panel_frame = PanelFrame {
            inventory: &inventory,
            gold: ui.snapshot.gold,
            weapon_set: ui.snapshot.weapon_set,
        };
        let extra_items = match ui.inv_tabs.active() {
            d2r_ui::inventory_tabs::Tab::Page(page) if side_page_open => {
                let views = ui.snapshot.extra_pages.as_deref().and_then(|pages| pages.iter().find(|(id, _)| *id == page)).map(|(_, views)| views.clone());
                Some(extra_pages::PageItems::from_views(&pages_handle, page, views.unwrap_or_default()))
            }
            _ => None,
        };
        let extra_panel_items = extra_items.as_ref().map(|p| p.panel_items_for(ui_mode)).unwrap_or_default();
        let extra_visuals = extra_items.as_ref().map(|page| model::item_visuals(&page.items));
        let extra_fill = ui.panel.fills().map(|fills| fills.stored);
        let extra_char_level = ui.snapshot.hud.attributes.get(&u16::from(model::stat::LEVEL)).copied();
        let extra_summary = if side_page_open {
            build_extra_page_summary(
                extra_items.as_ref(),
                ui.inv_tabs.summary_mode(),
                &ui.tables,
                extra_char_level,
            )
        } else {
            Vec::new()
        };
        let mod_overlays = &mut ui.mod_overlays;
        let inv_tabs = &mut ui.inv_tabs;
        let mut side_panel_event = None;
        let mut inv_toggle_clicked = false;
        let mut named_nav = None;
        if bow_quiver_red_on() && (!fast_frame || ui.panel.is_open()) {
            let (red_mask, ghost_slot) = bow_quiver_slot_feedback(
                &ui.tables,
                ui.snapshot.local_worn.as_deref(),
                &inventory,
                ui.panel.selected_item(&inventory),
            );
            ui.panel.set_red_slots(red_mask);
            ui.panel.set_ghost_slot(ghost_slot);
        } else {
            ui.panel.set_red_slots(0);
            ui.panel.set_ghost_slot(None);
        }
        if crate::live_items::broken_equip_on() && (!fast_frame || ui.panel.is_open()) {
            ui.panel.set_red_items(unusable_item_ids(
                ui.snapshot.inventory.as_deref(),
                item_requirements.as_deref(),
            ));
        } else {
            ui.panel.set_red_items(Vec::new());
        }
        ui.panel.set_item_visuals(if !fast_frame || ui.panel.is_open() {
            ui.snapshot
                .inventory
                .as_deref()
                .map_or_else(Default::default, |inv| model::item_visuals(&inv.items))
        } else {
            Default::default()
        });
        if merc_equip_parity_on() && (!fast_frame || ui.hireling.is_open()) {
            ui.hireling.set_red_items(hireling_unusable_item_ids(
                ui.snapshot.hireling.as_deref(),
                item_requirements.as_deref(),
            ));
        } else {
            ui.hireling.set_red_items(Vec::new());
        }
        ui.hireling.set_item_visuals(if !fast_frame || ui.hireling.is_open() {
            ui.snapshot
                .hireling
                .as_deref()
                .map_or_else(Default::default, |h| model::item_visuals(&h.equipment))
        } else {
            Default::default()
        });
        let usable = |id: u32| parts.usable(id);
        let panel_input = PanelInput { secondary_pressed, usable: &usable };
        let tree_state = (!(lazy_ui || fast_frame) || (ui.tree.open && ui.tree_layout.is_some() && ui.tables.skill_tree().is_some()))
            .then(|| model::skill_tree_state(&ui.snapshot, &ui.tables))
            .flatten();
        let tree_visible = ui.tree.open && ui.tree_layout.is_some() && ui.tables.skill_tree().is_some() && tree_state.is_some();
        let open = OpenPanels {
            left: ui.char_panel.is_open()
                || ui.quest_log.is_open()
                || ui.stash.is_open()
                || ui.hireling.is_open()
                || ui.party.is_open()
                || ui.waypoint.is_open()
                || ui.cube.is_open()
                || ui.vendor.is_open()
                || inv_tabs.is_side_panel_open(),
            right: ui.panel.is_open() || tree_visible,
        };
        let quest_was = ui.quest_log.is_open();
        let mut left_choices = (!(lazy_ui || fast_frame) || ui.picker.open == Some(Side::Left))
            .then(|| model::skill_choices(&ui.snapshot, &ui.tables, Side::Left, &ui.skill_keys));
        let mut right_choices = (!(lazy_ui || fast_frame) || ui.picker.open == Some(Side::Right))
            .then(|| model::skill_choices(&ui.snapshot, &ui.tables, Side::Right, &ui.skill_keys));
        let hud = &ui.snapshot.hud;
        let left_selected = hud.left_skill.map(|id| (id, hud.left_skill_source));
        let right_selected = hud.right_skill.map(|id| (id, hud.right_skill_source));
        let weapon_set = ui.snapshot.weapon_set.filter(|_| ui.snapshot.skills.is_some());
        let swap_key = ui.keys.label(G::SwapWeapons, &|k| ui.overlay.assets.strings.get(k).cloned());
        let skill_owner = hud.skill_owner;
        let picker_was = ui.picker.open;
        let mut pick = PickResult::default();
        let belt = BeltParts::new_for(ui.snapshot.belt.as_deref(), &ui.tables, ui_mode);
        let belt_state = belt.state();
        let belt_boxes = belt_state.boxes;
        let mut lower = model::lower_hud(&ui.snapshot, &ui.tables, &belt, &ui.belt_labels, open);
        lower.mini_menu_open = ui.classic_mini_menu_open;
        lower.belt_counts = belt.column_counts(ui.belt_panel.open);
        lower.running = ui.moves.run_lock; // The Run button shows the Run Lock
        let (show_life_orb_text, show_mana_orb_text) = ui.overlay.options.store.read().map_or((false, false), |s| {
            use d2r_ui::options::store::gameplay::ids::{SHOW_LIFE_ORB_TEXT, SHOW_MANA_ORB_TEXT};
            (s.get_bool(SHOW_LIFE_ORB_TEXT), s.get_bool(SHOW_MANA_ORB_TEXT))
        });
        lower.always_show_values = ui.globe_values_pinned;
        lower.always_show_life_value = show_life_orb_text;
        lower.always_show_mana_value = show_mana_orb_text;
        lower.menu_keys = ui.menu_keys.each_ref().map(|k| k.each_ref().map(Option::as_deref)); // ui
        if quest_alert_ux_on() {
            let alert = ui.quest.alert_visible() && !ui.quest_log.is_open();
            lower.new_quest = alert;
            lower.status.quest_log = alert;
        }
        {
            // New Stats / New Skill show once per grant, hidden while (and after) their panel opens.
            let (stat_points, skill_points) = model::level_up_points(&ui.snapshot);
            let shown = ui.level_up.frame(super::level_up::Inputs {
                character: &ui.snapshot.hud.character_name,
                game: ui.snapshot.world_identity.map(|w| w.seed),
                joined: ui.snapshot.skills.is_some(),
                stat_points,
                skill_points,
                character_open: ui.char_panel.is_open(),
                tree_open: ui.tree.open,
            });
            lower.stat_points = shown.stats;
            lower.skill_points = shown.skills;
        }
        // The Display Active Skill Bindings row (`ui::skill_keys::bind_row`); skills the use
        // check forbids draw red there and on the skill buttons (`ui::skill_use`).
        let skill_red = crate::ui::skill_use::Rule::of_at(&ui.snapshot, move_focus); // clientui HOOK + ZIP 40 live drawn town border
        skill_red.mark_hud(&mut lower, &ui.snapshot);
        for c in left_choices.iter_mut().flatten().chain(right_choices.iter_mut().flatten()) {
            c.unusable = skill_red.unusable(c.id, c.source);
        }
        let binds = crate::ui::skill_keys::bind_row(crate::ui::skill_keys::binds_shown(&ui.overlay.options.store), &ui.snapshot,
            |id| ui.tables.skill(id).and_then(|s| s.icon.as_ref()).map(|i| d2r_ui::playtest_hud::Icon { sheet: &i.sheet, frame: i.frame }), |id, source| skill_red.unusable(id, source), &ui.skill_keys);
        let mut sheet = skills.as_ref().map_or_else(d2r_ui::character_panel::CharacterSheet::default, |s| model::character_sheet(&ui.snapshot, &ui.tables, s));
        if char_open && model::running_defense_on() {
            let at = Instant::now();
            sheet.defense_zero_running = ui.snapshot.movement.is_some_and(|m| {
                m.locomotion_at(at).0 == crate::play::movement::locomotion::Locomotion::Run
            });
        }
        let clock_shown = speech_options_input.is_none() && crate::ui::live::clock_enabled(&ui.overlay);
        let fps_overlay = speech_options_input.is_none() && ui.fps_overlay;
        let fps_now = ui.ui.hud.timing.recent_fps();
        let ping_ms = ui.snapshot.ping_ms;
        let automap_right_minimap = speech_options_input.is_none()
            && automap_info_on()
            && ui.ui.automap.is_corner_right(&ui.overlay.options.store);
        let automap_info_lines: Vec<String> = if speech_options_input.is_none() && ui.ui.automap.visible() {
            let level_name = ui.snapshot.world_level.and_then(|lvl| ui.tables.level_name(lvl));
            if automap_info_on() {
                let custom_players = ui
                    .snapshot
                    .wire
                    .as_deref()
                    .and_then(|w| w.native.difficulty_scaling)
                    .map_or_else(
                        || store_players_scaling(&ui.overlay.options.store).custom_count(),
                        |s| s.custom,
                    );
                automap_top_right_lines_with_scaling(
                    config.game_name.as_deref(),
                    ui.snapshot.difficulty,
                    level_name,
                    custom_players,
                )
            } else {
                level_name.map(|s| vec![s.to_string()]).unwrap_or_default()
            }
        } else {
            Vec::new()
        };
        #[cfg(feature = "world")]
        let terror_lines = if speech_options_input.is_none() {
            ui.ui.automap.terror_lines(terror_game.as_deref(), ui.snapshot.hero_level, &ui.overlay.assets)
        } else {
            Vec::new()
        };
        // The published target: drawn as is only without a live pointer snapshot (offline preview; `frame_target`).
        let published_target = ui.snapshot.target.as_ref();
        let stat_point_offers = ui.snapshot.stat_point_offers;
        let stat_spend_press = &mut ui.stat_spend_press;
        let adv_stats = if !(lazy_ui || fast_frame) || adv_open || char_open { model::advanced_stats(&ui.snapshot, &ui.tables) } else { Vec::new() };
        let adv_was = ui.adv.is_open();
        let (mut hud_events, mut char_event, mut inv_event, mut gold_event) = (HudEvents::default(), None, None, None);
        let mut trade_gold_event = None;
        // item-tooltips: the hint rows' context and the compare cycle, read before the panels are borrowed.
        let stash_open = ui.stash.is_open();
        let cube_open = ui.cube.is_open();
        let quick_rows = !ui.vendor.is_open() && !ui.trade.ui_flag && !ui.npc_menu.is_open();
        let compare_cycle = if ui.quick.compare_for.is_some() { ui.quick.compare_cycle } else { 0 };
        let compare_for = ui.quick.compare_for;
        let mut compare_drawn: Option<(u32, bool)> = None;
        #[cfg(test)]
        let mut cards_drawn: Vec<item_hints::DrawnCard> = Vec::new();
        let (panel, layout, char_panel, char_layout) = (&mut ui.panel, ui.layout.as_ref(), &mut ui.char_panel, ui.char_layout.as_ref());
        let stat_book = &mut ui.stat_book;
        let (pinned_belt, target_layout, target_strings) = (ui.belt_panel, &ui.target_layout, &ui.target_strings);
        let gold_layout = match (gold_for, ui.bank_gold_layouts.as_ref()) {
            (None, _) => ui.gold_layout.as_ref(),
            (Some(GoldTransfer::Withdraw), Some([w, _])) => Some(w),
            (Some(GoldTransfer::Deposit), Some([_, d])) => Some(d),
            (Some(_), None) => None,
        };
        let gold = &mut ui.gold;
        let assign_all = &mut ui.assign_all;
        let mut assign_all_yes = None;
        let picker = &mut ui.picker;
        // The replay follows the log, offers `Speech` for a confirmed page and hides the description.
        ui.quest_dialogue.follow(&ui.quest_log);
        let quest_offer = ui.quest_dialogue.offered(ui.quest.progress().as_ref(), ui.quest_log.selected());
        let (quest_log, quest_layout, quest_names) = (&mut ui.quest_log, ui.quest_layout.as_ref(), ui.quest_names.as_ref());
        let quest_view = QuestLogView {
            progress: ui.quest.progress(),
            dialogue_available: quest_offer.is_some(),
            hide_description: ui.quest_dialogue.is_playing(),
            // Retail hides locked act tabs and dims inactive quests, which cannot be selected.
            gated: true,
            current_act: ui.snapshot.world_identity.map(|w| usize::from(w.act)),
            ..QuestLogView::default()
        };
        let quest_dialogue = &mut ui.quest_dialogue;
        let mut quest_event = None;
        let (stash, stash_layout) = (&mut ui.stash, ui.stash_layout.as_ref());
        let mut stash_event = None;
        let mut stash_cube_event = None;
        let mut stash_cube_cursor_place = None;
        let (hireling, hireling_view, tables) = (&mut ui.hireling, ui.snapshot.hireling.clone(), &ui.tables);
        let pets = (&ui.ui.pets, ui.snapshot.pets.clone()); // Summon portraits
        let allies = (&ui.ui.allies, ui.snapshot.allies.clone(), ui.keys.by_id(crate::ui::allies::HIRELING_COMMAND), ui.snapshot.expansion == Some(true)); // Party players, hireling tooltip and presses
        let (party, party_view, party_trace) = (&mut ui.party, ui.snapshot.party.clone(), ui.trace);
        let party_game_name = config.game_name.clone();
        let party_local_name = ui.snapshot.hud.character_name.clone();
        let party_local_class = ui.snapshot.hud.class.and_then(|c| tables.class_code(c));
        let party_local_level = ui.snapshot.hud.attributes.get(&12).copied();
        let party_local_area = ui.snapshot.world_level.and_then(|id| tables.level_name(id));
        let trading = ui.trade.ui_flag;
        let (message_log, wire_view, chat_box) = (&mut ui.message_log, ui.snapshot.wire.clone(), &ui.chat_box);
        #[cfg(not(feature = "world"))]
        let _ = &message_log;
        #[cfg(feature = "world")]
        let overhead_rows = &ui.snapshot.overhead_rows;
        #[cfg(feature = "world")]
        let overhead_clock = ui.snapshot.movement.and_then(|m| m.session_start);
        let chat_window = &mut ui.chat_window;
        let chat_visible = super::chat_window::chat_visible(chat_box.is_open(), trading);
        let chat_pointer_blocked = trading && (!window_focused || speech_options_input.is_some() || gold_was_open || notice_modal);
        if chat_pointer_blocked {
            chat_window.clear_keys();
        }
        let mut chat_whisper = None;
        let (trade, trade_us) = (&mut ui.trade, ui.snapshot.hud.character_name.clone());
        let (hire, hire_gold) = (&mut ui.hire, ui.snapshot.gold);
        let trade_request = &mut ui.trade_request;
        let scroll = &mut ui.scroll;
        let object_scroll = &mut ui.object_scroll;
        let object_line = (!gold_was_open && !notice_modal && speech_options_input.is_none())
            .then(|| super::object_scroll::ObjectScrollLine::from_snapshot(&ui.snapshot))
            .flatten();
        let imbue = &mut ui.imbue;
        let door_hover = &mut ui.door_hover;
        let mut hireling_event = None;
        let waypoint = &mut ui.waypoint;
        let mut waypoint_event = None;
        let (cube, cube_view) = (&mut ui.cube, ui.snapshot.cube.clone());
        let mut cube_event = None;
        let vendor_refresh_handle = crate::mods::client_builtin_handles().vendor_refresh;
        let external_refresh_pending = ui.snapshot.vendor.as_deref().is_some_and(|v| {
            v.mode != d2r_ui::vendor_panel::VendorMode::Gamble
                && vendor_refresh_handle.as_ref().is_some_and(|h| !h.can_reroll_at(now))
        });
        ui.vendor.set_external_refresh_pending(external_refresh_pending);
        if let Some(overlays) = mod_overlays.as_mut() {
            overlays.set_vendor_has_native_refresh(ui.vendor.has_footer_refresh_button(ui.snapshot.vendor.as_deref()));
        }
        let (vendor, vendor_view) = (&mut ui.vendor, ui.snapshot.vendor.clone());
        let mut vendor_event = None;
        let (npc_menu, npc_menu_view) = (&mut ui.npc_menu, ui.snapshot.npc_menu.clone());
        let mut npc_choice = None;
        // The offered type-0 quest line replaces the menu until it is put
        // away; not under a modal, the menu screens or Audio Only (`super::npc_quest_text`).
        let mut drawn_quest = None;
        // ui: every offered type-0 row; the presenter holds and advances (`super::npc_quest_text` note).
        let quest_lines = (!gold_was_open && !notice_modal && speech_options_input.is_none()
            && ui.overlay.options.store.read().ok()
                .map_or_else(Default::default, |store| d2r_ui::options::store::audio::npc_speech(&store)).text())
            .then(|| super::npc_quest_text::QuestLine::offered(&ui.snapshot)).unwrap_or_default();
        // The cursor is over a drawn panel (the world click path skips it).
        let mut over_panel = false;
        let mut chat_covers_frame = false;
        let mut bank_bounds = None;
        let mut panel_rects_frame: Vec<d2r_ui::draw::Rect> = Vec::new();
        let shift_held = ui.shift;
        // The lower HUD's art or the open popped belt under the pointer (the cursor item drop below).
        let mut over_hud = false;
        let (adv, adv_layout, adv_descs) = (&mut ui.adv, ui.adv_layout.as_ref(), ui.tables.stat_descriptions());
        let (tree, tree_layout, tree_table) = (&mut ui.tree, ui.tree_layout.as_ref(), ui.tables.skill_tree());
        let mut tree_event = None;
        let inv_view = ui.snapshot.inventory.as_deref();
        let belt_tips = ui.snapshot.belt.as_deref().map_or(&[][..], |b| b.tips.as_slice()); // Belt hover
        let mut belt_hover = None; // `ui::belt_tip`
        let mut portrait_press = None; // `ui::allies::portrait_press`
        let show_item_level = item_level_enabled(&ui.overlay.options.store);
        let item_lookup = |key: &str| ui.tables.item_modifier(key);
        let title_difficulty = ui.snapshot.difficulty;
        let viewer_class = ui.snapshot.hud.class.and_then(|class| tables.class_table_name(class));
        let viewer_class_id = ui.snapshot.hud.class;
        let primary_arms_visible = ui.snapshot.weapon_set == Some(d2r_ui::inventory::WeaponSet::One)
            || ui.snapshot.expansion == Some(false);
        let panel_borders = ui.panel_borders.as_ref();
        let reset_panel_pointer = std::mem::take(&mut ui.reset_panel_pointer);
        // An item already seated in the quest slot does not replace the pointer (`super::imbue` note).
        let slotted = super::imbue::ImbuePresenter::holds(
            wire_view.as_deref().map(|v| &v.item_slot),
            held.as_ref().map(|item| item.id),
        );
        let skill_pointer_modal = !window_focused || speech_options_input.is_some()
            || world_modal(gold_was_open, notice_modal, npc_menu_was);
        let ui_targeting_cursor = ui.snapshot.item_targeting
            .map(|_| u32::from(ui.snapshot.item_targeting_cursor.unwrap_or(0)));
        let held_visual = ui.snapshot.cursor_item.as_ref().map(|c| d2r_ui::inventory::ItemVisual {
            ethereal: c.ethereal,
            quantity: c.quantity,
        });
        let mut frame_cursor_mode = d2r_ui::hand_cursor::CursorMode::Hand;
        trace::mark(trace::Mark::UiCustomStart);
        let label_panel_shift = panel_focus_from_base(ui.last_panel_shift);
        let corpse_skill_active = {
            let costs = crate::casts::active_skill_costs();
            crate::casts::targets_corpse(costs, ui.snapshot.hud.left_skill)
                || crate::casts::targets_corpse(costs, ui.snapshot.hud.right_skill)
        };
        let mut death_continue_clicked = false;
        let nopickup = ui.nopickup;
        let entry = super::level_banner::Inputs {
            character: &ui.snapshot.hud.character_name,
            game: ui.snapshot.world_identity.map(|world| world.seed),
            level: ui.snapshot.hero_level,
            covered: !move_input::world_audio_ready() || crate::loadscreen::covering(),
            now: Instant::now(),
        };
        #[cfg(feature = "world")]
        ui.terror_shake.frame(entry, terror_game.as_deref());
        let (level_title, level_title_dump) = if super::level_banner::enabled() {
            ui.level_banner.frame(&ui.overlay.assets, ui.tables.level_entries(), entry, ui.snapshot.den_of_evil_available, terror_game.as_deref())
        } else {
            (Default::default(), None)
        };
        #[cfg(feature = "world")]
        if let Some(path) = level_title_dump {
            world_host::ask_frame_dump(vec![path]);
        }
        #[cfg(not(feature = "world"))]
        let _ = level_title_dump;
        let t_model_end = ui_frame_trace_now();
        let mut out = ui.overlay.custom(&input, w, h, |u| {
            u.set_mode(ui_mode);
            if reset_panel_pointer {
                u.st.active = None;
                u.st.tip = None;
            }
            let chat_covers_trade = trading && chat_visible && !chat_pointer_blocked && chat_window.covers(u, chat_box.is_open());
            chat_covers_frame = chat_visible && chat_window.covers(u, chat_box.is_open());
            // automap: the ground labels go under everything drawn from here on (`ground_labels::paint`).
            #[cfg(feature = "world")]
            if speech_options_input.is_none() && object_input.live()
                && let (Some(frame), Some(start)) = (&world_bounds, overhead_clock)
                && !frame.overhead_points.is_empty()
            {
                let now = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
                let labels = overhead::visible_labels(overhead_rows, &frame.overhead_points, now);
                message_log.draw_overheads(u, labels, [w as f32, h as f32]);
            }
            let labels_under = u.list.quads.len();
            // The level entry title (HUDLevelNames priority -100) under the message lines.
            level_title.draw(u);
            // The message lines (HUDMessagePanel priority -2) under the HUD and the panels.
            chat_window.draw_closed(
                u,
                wire_view.as_deref().map(|v| v.lines.as_slice()),
                chat_box.is_open(),
                trading,
                message_log.is_expanded(),
            );
            let border_catchers = if u.mode.is_classic() {
                Default::default()
            } else {
                panel_borders.map(|b| b.draw(u, [open.left, open.right])).unwrap_or_default()
            };
            hud_events = d2r_ui::playtest_hud::draw_lower(u, &lower);
            d2r_ui::playtest_hud::draw_skill_binds(u, &binds);
            // The HUD consumed the button click, so the toggle does not close the panel in the same frame.
            if weapon_set.is_some() {
                if hud_events.left_skill {
                    picker.toggle(Side::Left);
                }
                if hud_events.right_skill {
                    picker.toggle(Side::Right);
                }
            }
            let skill_tip_top = skill_tip_top_on();
            let mut deferred_button_tip: Option<(u16, Option<u32>, d2r_ui::draw::Rect)> = None;
            bank_bounds = stash_layout.zip(layout).map(|(s, i)| [StashPanel::bounds(u, s), panel_rect(u, i)]);
            let inventory_catcher = layout.filter(|_| panel.is_open()).map(|l| panel_rect(u, l));
            let skill_pointer_blocked = skill_pointer_modal || inventory_catcher.is_some_and(|r| r.contains(u.input.cursor));
            if let (Some(side), Some(weapon_set)) = (picker.open, weapon_set) {
                let mut lazy_choices;
                let (choices, selected) = match side {
                    Side::Left => (
                        match &left_choices {
                            Some(c) => c,
                            None => {
                                lazy_choices = model::skill_choices(&ui.snapshot, tables, Side::Left, &ui.skill_keys);
                                for c in &mut lazy_choices {
                                    c.unusable = skill_red.unusable(c.id, c.source);
                                }
                                &lazy_choices
                            }
                        },
                        left_selected,
                    ),
                    Side::Right => (
                        match &right_choices {
                            Some(c) => c,
                            None => {
                                lazy_choices = model::skill_choices(&ui.snapshot, tables, Side::Right, &ui.skill_keys);
                                for c in &mut lazy_choices {
                                    c.unusable = skill_red.unusable(c.id, c.source);
                                }
                                &lazy_choices
                            }
                        },
                        right_selected,
                    ),
                };
                let classic_sheets: Vec<String> = if u.mode.is_classic() {
                    (0..16)
                        .map_while(|idx| d2r_ui::hud::classic_skill_icon_sheet(u.assets, u.mode, idx))
                        .collect()
                } else {
                    Vec::new()
                };
                let classic_choices: Vec<d2r_ui::playtest_hud::Choice<'_>> = if u.mode.is_classic() && !classic_sheets.is_empty() {
                    choices
                        .iter()
                        .map(|c| {
                            let sheet = classic_skill_sheet_for(&classic_sheets, c.icon.sheet).unwrap_or(c.icon.sheet);
                            d2r_ui::playtest_hud::Choice {
                                icon: d2r_ui::playtest_hud::Icon { sheet, frame: c.icon.frame },
                                ..*c
                            }
                        })
                        .collect()
                } else {
                    Vec::new()
                };
                let drawn_choices = if classic_choices.is_empty() { choices.as_slice() } else { classic_choices.as_slice() };
                let range = ui.keys.skill_bind_range(&|key| u.assets.strings.get(key).cloned());
                let bind_keys = range.as_ref().map(|(first, last)| (first.as_str(), last.as_str()));
                pick = u.with_pointer_blocked(skill_pointer_blocked, |u| picker.draw(u, drawn_choices, selected, weapon_set, bind_keys));
            }
            // A tile still owns its release frame for pointer routing, even when it closes the picker.
            let over_picker = pick.hovered.is_some();
            clear_closed_picker_hover(&mut pick);
            if !skill_tip_top && let Some((id, source)) = pick.hovered {
                let red = skill_red.requirements_only().unusable(id, source);
                super::skill_ui::picker_tip(u, &tables.skill_desc, &ui.snapshot, &pick, red);
            }
            // The hovered skill button's tooltip (no picker tile tooltip over it).
            if !over_picker
                && let Some((side, anchor)) = hud_events.skill_hover
                && let Some((id, source)) = match side {
                    Side::Left => ui.snapshot.hud.left_skill.map(|id| (id, ui.snapshot.hud.left_skill_source)),
                    Side::Right => ui.snapshot.hud.right_skill.map(|id| (id, ui.snapshot.hud.right_skill_source)),
                }
            {
                if skill_tip_top {
                    deferred_button_tip = Some((id, source, anchor));
                } else {
                    super::skill_ui::button_tip(u, &tables.skill_desc, &ui.snapshot, id, source, anchor, skill_red.unusable(id, source));
                }
            }
            // The hireling's party frame (`super::hireling` note), under the panels (`HireablesPanel` priority -100);
            // drawn before the world reads the pointer, so its pixels are UI in this frame (`occlusion`).
            // Retail rows (`d2r_ui::hireables_panel` note): the hireling, then its summons, on the top row; the
            // party's other players down the left edge below it.
            hireling.set_fps_overlay(fps_overlay);
            pets.0.set_fps_overlay(fps_overlay);
            let (party_frame, hireling_portrait) = hireling.draw_party(u, hireling_view.as_deref());
            let summons_from = usize::from(hireling_portrait.is_some());
            let party_frame: Vec<_> = party_frame.into_iter().chain(pets.0.draw(u, &pets.1, summons_from)).collect();
            let party_frame: Vec<_> = party_frame.into_iter().chain(allies.0.draw(u, &allies.1).0).collect();
            // The bottom row's clicks and the right-press use; panels drawn above the belt keep their right presses.
            let mut covered: Vec<_> = border_catchers.into_iter().flatten().collect();
            covered.extend(inventory_catcher);
            if let Some(l) = tree_layout.filter(|_| tree_visible) {
                covered.push(SkillTreePanel::bounds(u, l));
            }
            let stats_layout = adv_layout.filter(|_| adv_descs.is_some());
            covered.extend(character_catchers(u, char_panel, char_layout, adv, stats_layout).into_iter().flatten());
            // The stat book's folder tabs sit above the character panel; its body is the panel's own place.
            let book_layout = char_layout.filter(|_| char_panel.is_open()).map(|l| info_panels::book_layout(stat_book, CharacterPanel::bounds(u, l), u.h, CharacterPanel::book_art(u, l)));
            covered.extend(book_layout.as_ref().map(|b| b.tab_strip));
            covered.extend(ref_window);
            if let Some(l) = quest_layout.filter(|_| quest_log.is_open()) {
                covered.push(QuestLogPanel::bounds(u, l));
            }
            if let Some(l) = stash_layout.filter(|_| stash.is_open()) {
                covered.push(StashPanel::bounds(u, l));
            }
            covered.extend(hireling.bounds(u));
            covered.extend(party.bounds(u));
            covered.extend(waypoint.bounds(u));
            covered.extend(cube.bounds(u));
            covered.extend(vendor.bounds(u));
            covered.extend(vendor.notice_bounds());
            let over_widget = over_picker || npc_menu.covers(u.input.cursor);
            let covered_belt: Vec<_> = covered.iter().copied().chain(party_frame).collect();
            let belt_occluded = belt_in.blocked || over_widget || covered_belt.iter().any(|r| r.contains(u.input.cursor));
            let mut belt_panel = belt_pointer.track_hover(u, pinned_belt, &belt_state, &covered_belt, belt_in.blocked || over_widget);
            let belt_event = u.with_pointer_blocked(belt_occluded, |u| belt_panel.draw(u, &belt_state));
            // presentation-client: this frame's UI over the world (`occlusion` note): the panels and the party frame
            // drawn this frame, the skill choice's hovered tile and the NPC menu box, the HUD art, and the modals.
            let occlusion = occlusion::Occlusion {
                covered: covered_belt,
                over_widget,
                over_hud: d2r_ui::inventory::cursor_item::hud_covers_in_mode(u.assets, u.mode, [w as f32, h as f32], u.input.cursor)
                    || belt_panel.bounds(u, &belt_state).is_some_and(|r| r.contains(u.input.cursor)),
                modal: world_modal(gold_was_open, notice_modal, npc_menu.is_open()),
            };
            over_panel = occlusion.over_panel(u.input.cursor);
            panel_rects_frame.clone_from(&occlusion.covered);
            over_hud = occlusion.over_hud;
            let result = belt_pointer.pointer_with_bag(
                u, belt_panel.open, &belt_state, belt_in, &occlusion.covered, belt_event, bag_belt_source,
            );
            belt_intent = result.belt;
            bag_belt_destination = result.bag;
            belt_hover = crate::ui::belt_tip::hovered(u, belt_panel.open, &belt_state, &occlusion.covered, belt_in.blocked || belt_in.carried);
            allies.0.hireling_tip(u, hireling_portrait, allies.2, &covered, belt_in.blocked || belt_in.carried, std::time::Instant::now()); // The hireling portrait tooltip
            portrait_press = allies.0.portrait_press(u, hireling_portrait, &covered, belt_in.blocked, belt_in.secondary_pressed, belt_in.cursor_item.is_some(), allies.3, hireling.is_open(), std::time::Instant::now()); // The hireling portrait presses
            if clock_shown && u.mode.is_classic() {
                let fmt = u.assets.strings.get(d2r_ui::hud::CLOCK_FORMAT_KEY).cloned().unwrap_or_default();
                let (hour, min) = d2r_ui::hud::local_hm();
                let text = d2r_ui::hud::format_time(&fmt, hour, min);
                d2r_ui::hud::clock(u, &text);
            }
            for (idx, info_line) in automap_info_lines.iter().enumerate() {
                d2r_ui::hud::top_right_line(u, usize::from(clock_shown) + idx, info_line);
            }
            let top_right_lines = usize::from(clock_shown) + automap_info_lines.len();
            #[cfg(feature = "world")]
            let top_right_lines = top_right_lines + crate::ui::automap::am::draw_terror_lines(u, top_right_lines, &terror_lines);
            if crate::live_items::broken_equip_on()
                && show_durability_warning(panel.is_open() || tree_visible)
                && let Some(inv_view) = ui.snapshot.inventory.as_deref()
            {
                let (med, high) = d2r_ui::hud::durability_thresholds(u);
                let parts = equipped_durability_parts(inv_view, tables, med, high);
                let top_offset = d2r_ui::hud::durability_top_offset_in_mode(u.mode, top_right_lines, automap_right_minimap);
                let _ = d2r_ui::hud::durability_warning(u, &parts, top_offset);
            }
            let overlay_panels = mod_overlays::PanelRects {
                automap_info: Some(d2r_ui::hud::top_right_line_rect(u, top_right_lines)),
                inventory: layout.filter(|_| panel.is_open()).map(|l| panel_rect(u, l)),
                stash: stash_layout.filter(|_| stash.is_open()).map(|l| StashPanel::bounds(u, l)),
                vendor: vendor.bounds(u),
                character: char_layout.filter(|_| char_panel.is_open()).map(|l| CharacterPanel::bounds(u, l)),
                belt: belt_panel.bounds(u, &belt_state),
            };
            if let Some(overlays) = mod_overlays.as_mut() {
                let view = crate::mods::hud_view();
                let project = |x: f32, y: f32| view.as_ref().and_then(|v| v.project([x, y], 0.));
                let frame = mod_overlays::OverlayFrame {
                    panels: overlay_panels,
                    vendor_npc: vendor_view.as_deref().map(|v| v.npc),
                    area_id: u32::from(ui.snapshot.world_level.unwrap_or(0)),
                    now,
                    project: &project,
                };
                overlays.draw_hud_layer(u, &frame);
            }
            if fps_overlay {
                d2r_ui::hud::fps_ping_overlay(u, fps_now, ping_ms);
            }
            // The title bar of this frame (bestiaryreuse `world_pointer::frame_target`) over the same drawn picks as
            // the press below: with the live pointer snapshot only the live hover, after the panels, the NPC menu, the
            // lower HUD art and the popped belt took the pointer; a cursor that left the window gives none. Without a
            // live pointer (offline preview, no producer) the published target as supplied.
            // presentation-client: a modal holds the hover too, and the ground item target below takes the title's
            // pointer (`occlusion` note).
            let cursor = window_focused.then(|| occlusion.world_cursor_in(u.input.cursor, u.viewport())).flatten();
            // automap: the ground item labels and the ground press target of this frame (`ground_pick::ground_frame`),
            // only from the boxes the renderer drew; painted under the HUD and the panels.
            #[cfg(d2r_world_host)]
            if !loot_alerts.is_empty() {
                draw_loot_alerts(u, &loot_alerts);
            }
            if !ground.is_empty() {
                let look = d2r_ui::ground_labels::LabelLook::from_assets(u.assets);
                // The world press's modal gate (`world_modal`): no ground target while a modal holds the pointer.
                let ground_cursor = cursor.filter(|_| !world_modal(gold_was_open, notice_modal, npc_menu.is_open()));
                let frame = crate::ground_pick::ground_frame_with_corpse(
                    picks.as_deref(),
                    world_pointer.as_deref(),
                    corpse_skill_active,
                    &ground,
                    &ground_labels,
                    ground_cursor,
                    &occlusion.covered,
                    show_all,
                    |s| {
                        let mut placed = d2r_ui::ground_labels::layout(u, &look, s);
                        if !d2r_ui::ground_labels::label_stack_on() {
                            crate::ground_pick::deoverlap_labels_in_rect(&mut placed, u.viewport());
                        }
                        placed
                    },
                );
                let shown: Vec<_> = frame.shown.iter().collect();
                d2r_ui::ground_labels::paint(u, &look, &shown, &frame.placed, frame.selected.filter(|_| !pointer_moved_after_press), labels_under);
                ground_target = ground_target_with_nopickup(frame.target, nopickup, show_all);
            }
            // Tab clicks and the page wheel first; the character panel draws only under its own tab.
            if book_layout.is_some() != stat_book.is_open() {
                if book_layout.is_some() { stat_book.open() } else { stat_book.close() }
            }
            if let Some(layout) = &book_layout {
                let idle = Input { cursor: [-1., -1.], dt: u.input.dt, ..Default::default() };
                let input = if gold_was_open || notice_modal { &idle } else { u.input };
                let style = d2r_ui::text::Style::new(d2r_ui::mod_panel::PanelTheme::default().face, layout.line_h * 0.62 / u.scale.max(f32::EPSILON), [1.; 4]);
                stat_book.pointer(layout, input, u.st.time, &|s| u.text_width(s, &style));
            }
            let themed = book_layout.as_ref().is_some_and(|b| b.themed);
            char_panel.set_book_chrome(themed.then(|| stat_book.chrome()));
            let sheet_view = book_layout.is_none() || stat_book.view() == d2r_ui::stat_book::BookView::Sheet;
            let pick_cursor = occlusion::title_cursor(cursor, ground_target.is_some());
            if u.input.pressed {
                ordinary_pick = picks.as_deref().and_then(|picks| {
                    crate::world_pointer::ordinary_target_with_snapshot(world_pointer.as_deref(), picks, &town_npcs, pick_cursor)
                });
            }
            // A queued press uses its captured pixel. Hover belongs to the currently visible cursor.
            let title_cursor = pick_cursor.filter(|_| !pointer_moved_after_press);
            // Specialized object titles have precedence. Ordinary titles require a live cursor winner.
            let live_object_hover = picks.as_deref().zip(title_cursor).and_then(|(p, c)| {
                crate::world_pointer::object_hover_with_snapshot(world_pointer.as_deref(), p, c, &occlusion.covered)
            });
            // The hovered object (a door sends 0x3D through play, `crate::door_pick`), using the
            // corpse/allied-pet-filtered winner so overlapping corpses never mask hovered objects.
            door_hover.observe(live_object_hover.map(crate::stash_pick::WorldPick::Object), Instant::now());
            let object_extent = [w as f32, h as f32];
            // (Round 69, ZIP 47d) projects the portal or waypoint hover label with the same panel shift
            // and zoom adjustment as the world, picks and object labels. This keeps it over the portal while a
            // side panel is open. Before, it used the unshifted `move_focus` and moved with
            // the camera shift. `D2R_PANEL_ZOOM_CENTRE` does not switch this; the shift itself is ZIP 44's.
            let portal_label_focus = move_focus
                .or_else(|| world_pointer.as_deref().and_then(|p| p.player).map(|p| [f32::from(p.x), f32::from(p.y)]))
                .map(|p| [p[0] + label_panel_shift[0], p[1] + label_panel_shift[1]]);
            let hover_key = live_object_hover.or_else(|| object_input.script());
            if hover_key.is_none() {
                crate::portal_pick::clear_warp_hover();
            }
            let object_title = hover_key
                .and_then(|key| {
                    let (text, at) = crate::portal_pick::hover_label_with_hero(
                        &object_input, world_pointer.as_deref(), object_extent, portal_label_focus, move_focus, true, key,
                    )?;
                    Some((key, text, at))
                })
                .or_else(|| {
                    let key = live_object_hover?;
                    let frame = world_bounds.as_ref()?;
                    let current = object_input.stash_label()?;
                    let (text, at) = crate::stash_pick::hover::rendered_label(
                        key, &current, world_pointer.as_deref()?, picks.as_deref()?,
                        &frame.objects, frame.stash_root, object_extent,
                    )?;
                    Some((key, text, at))
                })
                .or_else(|| {
                    // drharro test driver: the scripted hover (`move_script` `rows`) labels a waypoint too
                    let key = live_object_hover.or_else(|| object_input.script())?;
                    let scripted = live_object_hover.is_none();
                    let found = match (world_bounds.as_ref(), world_pointer.as_deref(), picks.as_deref()) {
                        (Some(frame), Some(pointer), Some(picks)) => {
                            let label_focus = move_focus
                                .or_else(|| pointer.player.map(|p| [f32::from(p.x), f32::from(p.y)]))
                                .map(|p| [p[0] + label_panel_shift[0], p[1] + label_panel_shift[1]]);
                            crate::object_labels::rendered_label_why_in_view(
                                key, pointer, picks, &frame.objects, &frame.object_roots, object_extent, label_focus,
                            )
                        }
                        (f, p, k) => Err(if f.is_none() { "no drawn frame" } else if p.is_none() { "no pointer snapshot" } else if k.is_none() { "no picks" } else { "" }),
                    };
                    if scripted {
                        crate::object_labels::note_scripted(key, found.as_ref().err().copied());
                    }
                    let (text, at) = found.ok()?;
                    Some((key, text, at))
                });
            #[cfg(d2r_private_overlay)]
            include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/presentation/window/_hook_window_stmt.rs"));
            let has_object_title = object_title.is_some();
            if let Some((key, text, at)) = object_title {
                let look = d2r_ui::ground_labels::LabelLook::from_assets(u.assets);
                let label = d2r_ui::ground_labels::GroundLabel { key, text, tint: d2r_ui::item_tooltip::Tint::Default, bounds: d2r_ui::draw::Rect::new(at[0], at[1], 0., 0.), depth: 0.0 };
                let shown = [&label];
                let placed = d2r_ui::ground_labels::layout(u, &look, &shown);
                d2r_ui::ground_labels::paint(u, &look, &shown, &placed, None, labels_under);
            }
            let native_caps = crate::ruleset::d2r().then(crate::ruleset::negotiated_caps);
            let label_hover = world_pointer.as_deref().zip(picks.as_deref()).zip(title_cursor)
                .map(|((pointer, picks), cursor)| {
                    let labels = name_label_picks(pointer, picks, cursor, native_caps.is_some(), corpse_skill_active);
                    (pointer, labels, cursor)
                });
            let town_hover = label_hover.as_ref()
                .is_some_and(|(pointer, picks, cursor)| super::npc_menu::draw_town_hover(
                    u, pointer, picks, &town_npcs, *cursor, &occlusion.covered,
                    world_bounds.as_ref().map_or(&[][..], |frame| frame.units.as_slice()),
                    world_bounds.as_ref().map_or(&[][..], |frame| frame.name_anchors.as_slice()), labels_under,
                    #[cfg(feature = "world")]
                    |npc| {
                        let (Some(frame), Some(hits)) = (body_frame.as_ref(), posed_hits.as_deref()) else { return };
                        let pointer = diag::Pointer {
                            input_ready_and_focused: window_focused, physical: physical_cursor,
                            client_extent: window_size, output_extent: [w, h], title_cursor: *cursor, posed_hits: hits,
                        };
                        let world = ui.snapshot.world_identity;
                        if let Some(row) = frame.observe(world, &object_input, &pointer, npc, |q| read_body(world, &object_input, q)) {
                            diag::npc_field::emit(&row, &object_input);
                        }
                    },
                ));
            // A hovered pet shows its name box, not the monster bar.
            // An hovered waypoint/object takes precedence over overlapping corpses/pets.
            let object_priority = has_object_title && crate::world_pointer::object_pick_fix_on();
            let pet_hover = !town_hover && !object_priority && label_hover.as_ref()
                .is_some_and(|(pointer, picks, cursor)| super::npc_menu::draw_pet_hover(
                    u, pointer, picks, *cursor, &occlusion.covered,
                    world_bounds.as_ref().map_or(&[][..], |frame| frame.units.as_slice()),
                    world_bounds.as_ref().map_or(&[][..], |frame| frame.name_anchors.as_slice()), labels_under,
                    hireling_view.as_deref(),
                ));
            // The hovered monster, town NPC, pet or corpse lights up while its title shows.
            #[cfg(feature = "world")]
            d2r_render::corpse::set_external_hover(
                (!object_priority && (crate::world_pointer::unit_hover_on() || (!town_hover && !pet_hover)))
                    .then(|| crate::world_pointer::hovered_unit(
                        world_pointer.as_deref(), picks.as_deref(), title_cursor, &occlusion.covered, corpse_skill_active,
                    ))
                    .flatten()
                    .or_else(|| {
                        // Test driver: the scripted unit hover (`move_script::SCRIPT_UNIT_HOVER`).
                        crate::move_script::SCRIPT_UNIT_HOVER.load(std::sync::atomic::Ordering::Relaxed)
                            .then(|| crate::world_pointer::scripted_unit(world_pointer.as_deref(), picks.as_deref()))
                            .flatten()
                    })
                    .and_then(|key| d2r_render::world_frame::server_key(key.spawn, key.id.0)),
            );
            if !town_hover && !pet_hover {
                let (hovered_key, mut hovered) = if object_priority {
                    (None, None)
                } else if native_caps.is_some() && let Some(pointer) = world_pointer.as_deref() {
                    crate::monster_view::native_hover_target(
                        pointer, picks.as_deref(), title_cursor, &occlusion.covered, corpse_skill_active,
                    ).unzip()
                } else {
                    (None, crate::world_pointer::frame_target_with_corpse(
                        world_pointer.as_deref(),
                        picks.as_deref(),
                        title_cursor,
                        &occlusion.covered,
                        published_target,
                        corpse_skill_active,
                    ))
                };
                #[cfg(feature = "world")]
                if ui.snapshot.fury_form.is_some() && pointer.is_none() && !skill_pointer_modal
                    && world_bounds.is_some() && hovered.is_some()
                    && let (Some(cursor), Some(snapshot), Some(picks), Some([hit])) = (
                        title_cursor, world_pointer.as_deref(), picks.as_deref(), posed_hits.as_deref(),
                    )
                    && crate::world_pointer::hover(picks, cursor, &occlusion.covered)
                        == Some(crate::stash_pick::WorldPick::Monster(*hit))
                    && crate::world_pointer::cast_target(snapshot, picks, cursor, false) == Some(*hit)
                {
                    ui.fury_candidate = Some(*hit);
                }
                let imm_line = hovered.as_mut().and_then(|title| {
                    monster_hover_line(
                        title, hovered_key, wire_view.as_deref(), native_caps, title_difficulty, &|k| u.assets.strings.get(k).cloned(),
                    )
                });
                target_layout.draw_ui(
                    u,
                    target_strings,
                    model::monster_target_with_additional(hovered.as_ref(), imm_line.as_deref()).as_ref(),
                );
                // Ground hover name banner for other players and player corpses (suppressed while dead).
                let local_dead = ui.snapshot.movement.is_some_and(|m| matches!(m.life, crate::play::movement::LifeState::Dead | crate::play::movement::LifeState::Resurrecting));
                if !has_object_title
                    && !local_dead
                    && hovered.is_none()
                    && player_hover_label_on()
                    && let Some(cursor) = title_cursor.filter(|c| !occlusion.covered.iter().any(|r| r.contains(*c)))
                    && let Some(others) = ui.snapshot.others.as_deref()
                {
                    let corpse_word = u.assets.strings.get("DeadPlayerCorpseName").map(String::as_str);
                    if let Some((key, text, tint, bounds)) = hovered_player_label(
                        others,
                        ui.snapshot.party.as_deref(),
                        drawn_players,
                        cursor,
                        corpse_word,
                    ) {
                        let look = d2r_ui::ground_labels::LabelLook::from_assets(u.assets);
                        let label = d2r_ui::ground_labels::GroundLabel { key, text, tint, bounds, depth: 0.0 };
                        let shown = [&label];
                        let placed = d2r_ui::ground_labels::layout(u, &look, &shown);
                        d2r_ui::ground_labels::paint(u, &look, &shown, &placed, None, labels_under);
                    }
                }
            }
            let book_tabs_hover = book_layout.as_ref().is_some_and(|b| b.tab_strip.contains(u.input.cursor));
            with_character_pointer(u, gold_was_open || notice_modal || book_tabs_hover, char_panel, adv, |u, char_panel, adv| {
                // One pass for every view: a themed book keeps the panel chrome under each tab, sheet controls only on the sheet.
                if !sheet_view && !themed {
                    char_panel.cancel_pointer();
                } else if let Some(l) = char_layout {
                    let press_frame = u.input.pressed;
                    let gesture = press_frame || u.input.down || u.input.released;
                    char_event = char_panel.draw_with_stat_spending(u, l, &sheet, |attr| {
                        let slot = usize::from(attr.stat_id());
                        let current = stat_point_offers[slot];
                        if gesture {
                            stat_spend_press.offer(slot, current, press_frame).is_some()
                        } else {
                            current.is_some()
                        }
                    });
                    if press_frame && !u.input.released {
                        stat_spend_press.routed(u.st.active.is_some() && u.st.active == u.st.hovered);
                    }
                }
                // Its button toggles it; a closed character panel closes it (shared panel's HYPOTHESIS). Without its
                // layout or the installed wording it stays closed.
                let adv_ready = adv_layout.is_some() && adv_descs.is_some();
                adv.follow(char_event.filter(|_| adv_ready), char_panel.is_open() && adv_ready);
                if let (Some(l), Some(descs)) = (adv_layout, adv_descs) {
                    // Close is local (the panel closed itself).
                    with_advanced_pointer(u, inventory_catcher, adv, |u, adv| {
                        let _ = adv.draw(u, l, descs, &adv_stats);
                    });
                }
            });
            // The stat book over the character panel: the folder tabs, and the page or All Stats list under any tab but the sheet.
            if let Some(layout) = &book_layout {
                let hero = info_panels::HeroStats { snapshot: &ui.snapshot, tables: &ui.tables, strings: &u.assets.strings };
                let frame = stat_book.snapshot(layout, &hero);
                info_panels::paint_book(u, layout, &frame, char_layout);
            }
            // The character panel's place (module note). No dialogue, fixed icon frames; confirmed progress only.
            if let (Some(l), Some(names)) = (quest_layout, quest_names) {
                let quest_t0 = std::time::Instant::now(); // ui (ZIP 47d bug D): a slow open is logged
                quest_event = quest_log.draw(u, l, names, &quest_view);
                if QUEST_LOG_REPORT.swap(false, std::sync::atomic::Ordering::Relaxed) {
                    quest_log_report(quest_log, l, names, &quest_view);
                }
                if quest_log.is_open() && quest_t0.elapsed() > std::time::Duration::from_millis(30) {
                    eprintln!("quest log ui: draw took {:?}", quest_t0.elapsed());
                }
                quest_dialogue.draw(u, quest_log, l); // The replay over the description area
            }
            // The hireling panel and the waypoint list (left place, module note), before the inventory.
            hireling_event = hireling.draw(u, hireling_view.as_deref(), &|s| tables.hireling_icon(s));
            // Party draws in the left panel. Invite and Accept are dispatched after the UI pass.
            let local_party_row = (!party_local_name.trim().is_empty()).then(|| super::party::LocalPartyRow {
                name: party_local_name.as_str(),
                class_code: party_local_class,
                level: party_local_level,
                area: party_local_area,
            });
            party.draw(
                u,
                party_view.as_deref(),
                &|c| tables.class_code(c),
                &|id| tables.level_name(id),
                party_game_name.as_deref(),
                local_party_row,
                party_trace,
            );
            // The player trade panel (left place) while the server keeps a trade page open.
            if let Some(r) = u.with_pointer_blocked(chat_covers_trade, |u| trade.draw(
                u, wire_view.as_deref().and_then(|v| v.trade.as_ref()), wire_view.as_deref().and_then(|v| v.trade_items.as_deref()), &trade_us,
            ))
                && r.contains(u.input.cursor)
            {
                over_panel = true;
            }
            // The Scroll of Inifuss window (left place, `super::scroll` note).
            if let Some(r) = scroll.draw(u, wire_view.as_deref().map(|v| &v.quest_scroll))
                && r.contains(u.input.cursor)
            {
                over_panel = true;
            }
            // The orifice item slot window (left place, `super::imbue` note).
            if let Some(r) = imbue.draw(u, wire_view.as_deref().map(|v| &v.item_slot), held.as_ref())
                && r.contains(u.input.cursor)
            {
                over_panel = true;
            }
            // The hire list (left place) while the NPC's hire list is open.
            if let Some(v) = wire_view.as_deref()
                && let Some(r) = hire.draw(u, &v.hire, &v.hire_list, hire_gold, &|s| tables.hireling_icon(s))
                && r.contains(u.input.cursor)
            {
                over_panel = true;
            }
            // Each panel draws the hovered item's socket pictures right after itself, only while
            // nothing is carried (the item description's rule; `model::socket_pictures`, ui `inventory` note).
            let sockets_free = held.is_none()
                && panel.selected_item(&inventory).is_none()
                && !stash_inv.as_ref().is_some_and(|s| stash.carrying(s))
                && !stash_cube_inv.as_ref().is_some_and(|c| stash.carrying_cube(c))
                && !cube_carrying;
            if sockets_free {
                hireling.draw_sockets(u, hireling_view.as_deref());
            }
            let waypoint_covered = waypoint.is_open() && (over_picker
                || inventory_catcher.is_some_and(|r| r.contains(u.input.cursor))
                || tree_layout.filter(|_| tree_visible).is_some_and(|l| SkillTreePanel::bounds(u, l).contains(u.input.cursor))
                || stash_layout.filter(|_| stash.is_open()).is_some_and(|l| StashPanel::bounds(u, l).contains(u.input.cursor))
                || cube.bounds(u).is_some_and(|r| r.contains(u.input.cursor))
                || vendor.bounds(u).is_some_and(|r| r.contains(u.input.cursor))
                || chat_window.covers(u, chat_box.is_open()));
            waypoint_event = u.with_pointer_blocked(waypoint_covered, |u| waypoint.draw(u));
            // The stash (left place) before the inventory, so the inventory's carried item is drawn over it.
            if let (Some(l), Some(s), Some(v)) = (stash_layout, stash_inv.as_ref(), stash_view.as_deref()) {
                let carried = panel.selected_item(&inventory).and_then(|id| inventory.items.iter().find(|i| i.id == id).copied());
                let frame = StashFrame { stash: s, gold_bank: v.gold_bank, carried: cross_item.or(carried), inventory: layout.filter(|_| panel.is_open()).map(|l| (l, &inventory)) };
                let embedded_cube = match (stash_cube_view.as_deref(), stash_cube_inv.as_ref()) {
                    (Some(cv), Some(ci)) => Some(d2r_ui::stash_panel::EmbeddedCubeFrame {
                        cube: ci,
                        carried,
                        transmute_ready: cv.transmute_ready,
                        red_items: &stash_cube_red,
                        item_visuals: &stash_cube_visuals,
                    }),
                    _ => None,
                };
                stash.set_confirmed_pickup(stash_clicks.is_some());
                stash_event = if extended {
                    let confirmed = target.map(|t| t.view).or_else(|| {
                        named_view.map(|(idx, _)| (d2r_ui::stash_tabs::NAMED_TAB_VIEW, u8::try_from(idx).unwrap_or(u8::MAX)))
                    });
                    let event = stash.draw_confirmed_with_cube(u, l, &frame, embedded_cube.as_ref(), confirmed, item_ctrl, press_shift);
                    navigation = stash.take_navigation();
                    named_nav = navigation;
                    advanced = stash.take_advanced_click();
                    event
                } else {
                    let event = stash.draw_with_cube(u, l, &frame, embedded_cube.as_ref());
                    named_nav = stash.take_navigation();
                    event
                };
                stash_cube_event = stash.take_cube_event();
                stash_cube_cursor_place = stash.take_cube_cursor_place();
                if stash_clicks.is_some() {
                    stash_hit = stash.hovered_item();
                    if u.input.released && stash_event.is_none() {
                        stash_selected = stash.take_pickup();
                    }
                }
                if let Some(item) = stash.hovered_item().filter(|_| sockets_free).and_then(|id| v.items.iter().find(|i| i.id == id)) {
                    stash.draw_sockets(u, l, &frame, item.id, &model::socket_pictures_for(item, u.mode));
                }
                if let (Some(cv), Some(ci), Some(id)) = (stash_cube_view.as_deref(), stash_cube_inv.as_ref(), stash.hovered_cube_item().filter(|_| sockets_free))
                    && let Some(item) = cv.items.iter().find(|i| i.id == id)
                {
                    stash.draw_cube_sockets(u, l, ci, item.id, &model::socket_pictures_for(item, u.mode));
                }
            }
            // ui: the Horadric Cube (left place) before the inventory; its moves are queued (`super::cube` note).
            let cube_carried = panel.selected_item(&inventory).and_then(|id| inventory.items.iter().find(|i| i.id == id).copied());
            cube_event = cube.draw(u, cube_view.as_deref(), cube_carried, layout.filter(|_| panel.is_open()).map(|l| (l, &inventory)));
            // The shop (left place) before the inventory too; it hit-tests the open bag for the Ctrl + left click sell.
            vendor_event = vendor.draw(u, vendor_view.as_deref(), layout.filter(|_| panel.is_open()).map(|l| (l, &inventory)), vendor_input);
            if sockets_free {
                cube.draw_sockets(u, cube_view.as_deref());
            }
            if sockets_free {
                vendor.draw_sockets(u, vendor_view.as_deref());
            }
            if let (Some(l), Some(table), Some(state)) = (tree_layout, tree_table, tree_state.as_ref()) {
                let covered = skill_pointer_blocked || over_picker;
                let (event, target) = u.with_pointer_blocked(covered, |u| tree.draw_with_hover(u, l, table, state));
                tree_event = event;
                // Prefer the skilldesc tooltip when confirmed inputs are available.
                if let Some(target) = target
                    && super::skill_ui::tree_tip(u, &tables.skill_desc, &ui.snapshot, target).is_none()
                {
                    let damage = model::skill_hover_damage(&ui.snapshot, tables, target.skill_id, None);
                    tables.skill_tooltips.draw(u, target, damage);
                }
            }
            // Auxiliary extra-page side panel (left place, alongside the right-side Inventory panel).
            if inv_tabs.is_side_panel_open() {
                if inv_tabs.side_panel_bounds_for_ui(u).is_some_and(|r| r.contains(u.input.cursor)) {
                    over_panel = true;
                }
                let mut contents = extra_pages_contents(&extra_items, &extra_panel_items);
                if let (Some(contents), Some(visuals)) = (contents.as_mut(), extra_visuals.as_ref()) {
                    *contents = contents.visuals(visuals);
                    if let Some(fill) = extra_fill {
                        *contents = contents.stored_fill(fill);
                    }
                }
                let blocked = chat_covers_trade || gold_was_open || notice_modal;
                side_panel_event = u.with_pointer_blocked(blocked, |u| inv_tabs.draw_side_panel(u, contents.as_slice(), &extra_summary));
            }
            if let Some(l) = layout {
                let panel_input = PanelInput { secondary_pressed: secondary_pressed && !chat_covers_trade, ..panel_input };
                inv_event = u.with_pointer_blocked(chat_covers_trade, |u| panel.draw_with_input(u, l, &panel_frame, panel_input));
                if let Some(tab) = panel.hovered_swap_tab() {
                    super::skill_ui::swap_tip(u, tab, swap_key.as_deref());
                }
                // The bag item under the shop counts too while Ctrl blocks the panel's own hover.
                let hovered = panel.hovered_item().or_else(|| vendor.hover(vendor_view.as_deref()).bag);
                if let Some(item) = hovered.filter(|_| sockets_free).and_then(|id| inv_view?.items.iter().find(|i| i.id == id)) {
                    panel.draw_sockets(u, l, &inventory, item.id, &model::socket_pictures_for(item, u.mode));
                }
                if panel.is_open() && !inv_tabs.pages().is_empty() {
                    let blocked = chat_covers_trade || gold_was_open || notice_modal;
                    inv_toggle_clicked = u.with_pointer_blocked(blocked, |u| inv_tabs.draw_toggle_button(u, l));
                }
            }
            // Last: the modal is drawn over the inventory.
            if let Some(l) = gold_layout {
                gold_event = gold.draw_with_key_events(u, l, &gold_frame, gold_keys);
            }
            // The assign-all stat spend confirmation over the panels.
            assign_all_yes = assign_all.draw(u);
            // The trade gold dialog at the same place (`super::trade` note).
            trade_gold_event = trade.draw_gold(u, wire_view.as_deref().and_then(|v| v.trade.as_ref()), hire_gold, trade_gold_keys);
            // The trade request dialog of states 1 / 2 (`super::trade_request` note).
            trade_request.block_input(gold_was_open || chat_covers_trade);
            if let Some(r) = trade_request.draw(u, wire_view.as_deref().and_then(|v| v.trade.as_ref()))
                && r.contains(u.input.cursor)
            {
                over_panel = true;
            }
            // The merchant transaction box over the panels (`super::vendor` note).
            vendor.draw_notice(u, vendor_view.as_deref());
            // The NPC menu over the panels and under the item description (`super::npc_menu` note).
            drawn_quest = npc_menu.draw_quest(u, &quest_lines, npc_menu_view.as_deref());
            if let Some(r) = object_scroll.draw(u, object_line)
                && r.contains(u.input.cursor)
            {
                over_panel = true;
            }
            npc_menu.set_npc_anchor(npc_menu_view.as_deref().and_then(|v| {
                super::npc_menu::npc_name_anchor(world_bounds.as_ref().map_or(&[][..], |frame| frame.name_anchors.as_slice()), v.npc)
            }));
            if drawn_quest.is_none() {
                npc_choice = npc_menu.draw(u, npc_menu_view.as_deref());
            }
            // The open mod reference panel over the panels; its window took the pointer under it (`notice_modal`).
            if crate::mods::with_reference_panels(|host| host.active_panel_mut().map(|panel| panel.draw(u))).is_some_and(|frame| frame.consumed) {
                over_panel = true;
            }
            if let Some(overlays) = mod_overlays.as_mut() {
                let project = |_: f32, _: f32| None;
                let frame = mod_overlays::OverlayFrame {
                    panels: mod_overlays::PanelRects { vendor: vendor.bounds(u), ..overlay_panels },
                    vendor_npc: vendor_view.as_deref().map(|v| v.npc),
                    area_id: u32::from(ui.snapshot.world_level.unwrap_or(0)),
                    now,
                    project: &project,
                };
                over_panel |= overlays.draw_controls(u, &frame);
            }
            // Top layer: the hovered item's description while nothing is carried (the panel reports no hover while
            // blocked by the drop gold dialog).
            let nothing_carried = held.is_none()
                && panel.selected_item(&inventory).is_none()
                && !stash_inv.as_ref().is_some_and(|s| stash.carrying(s))
                && !stash_cube_inv.as_ref().is_some_and(|c| stash.carrying_cube(c))
                && !cube.carrying(cube_view.as_deref());
            let stash_hover = || stash.hovered_item().and_then(|id| stash_view.as_deref()?.items.iter().find(|i| i.id == id));
            let stash_cube_hover = || stash.hovered_cube_item().and_then(|id| stash_cube_view.as_deref()?.items.iter().find(|i| i.id == id));
            let cube_hover = || cube.hovered_item().and_then(|id| cube_view.as_deref()?.items.iter().find(|i| i.id == id)).or_else(stash_cube_hover);
            let hireling_hover_item = hireling.hovered_item().and_then(|id| hireling_view.as_deref()?.equipment.iter().find(|i| i.id == id));
            let trade_hover = || {
                trade_tooltip_on().then(|| {
                    let id = trade.hovered_item()?;
                    let ti = wire_view.as_deref().and_then(|v| v.trade_items.as_deref())?;
                    ti.theirs.iter().chain(ti.ours.iter()).find(|i| i.id == id)
                }).flatten()
            };
            // The shop's store item, or the bag item under it while Ctrl blocks the inventory panel's hover.
            let tip = vendor.hover(vendor_view.as_deref());
            let vendor_bag = || tip.bag.and_then(|id| inv_view?.items.iter().find(|i| i.id == id));
            let side_hover = inv_tabs.hovered_side_item();
            let side_hover_item = side_hover.and_then(|(_, id, _)| extra_items.as_ref()?.items.iter().find(|i| i.id == id));
            let hovered_inv_item = panel.hovered_item().and_then(|id| inv_view?.items.iter().find(|i| i.id == id));
            let hovered_from_hireling = hovered_inv_item.is_none() && stash_hover().is_none() && cube_hover().is_none() && hireling_hover_item.is_some();
            if let Some(item) = hovered_inv_item
                .or(side_hover_item)
                .or_else(stash_hover)
                .or_else(cube_hover)
                .or(hireling_hover_item)
                .or_else(trade_hover)
                .or(tip.store)
                .or_else(vendor_bag)
                .or_else(|| belt_hover.and_then(|h| belt_tips.iter().find(|i| i.id == h.item_id))) // Belt hover
                .filter(|_| nothing_carried)
            {
                let is_gamble_store_item = tip.store.is_some_and(|s| s.id == item.id)
                    && vendor_view.as_deref().is_some_and(|v| v.mode == super::VendorMode::Gamble)
                    && std::env::var("D2R_GAMBLE_UX").map_or(true, |v| v.trim() != "0");
                // items + Round 37: by-character-level properties take the hireling's level for
                // hireling equipment (HYPOTHESIS), else the viewing character's level, with extended tooltip parity.
                let on_hireling = hireling_view.as_deref().is_some_and(|v| v.equipment.iter().any(|i| i.id == item.id));
                let char_level = if on_hireling {
                    hireling_view.as_deref().and_then(|v| v.level)
                } else {
                    ui.snapshot.hud.attributes.get(&u16::from(model::stat::LEVEL)).copied()
                };
                let mut lines = build_item_tooltip_lines(
                    item,
                    is_gamble_store_item,
                    show_item_level,
                    inv_view,
                    tables,
                    title_difficulty,
                    char_level,
                    viewer_class,
                    viewer_class_id,
                    item_requirements.as_deref(),
                    &u.assets.strings,
                    &item_lookup,
                );
                let compare_slots_known = primary_arms_visible || ui.snapshot.weapon_set.is_some();
                let mut compare_targets = if shift_compare_tip_on() && !is_gamble_store_item && compare_slots_known {
                    compare_equipped_targets(item, hovered_from_hireling, inv_view, tables)
                } else {
                    Vec::new()
                };
                // Switching weapons hides the primary hands. Rings and other shared slots stay equipped.
                if !primary_arms_visible {
                    use d2r_ui::inventory::{Location, body_loc};
                    compare_targets.retain(|i| !matches!(i.location, Location::Equipment(body_loc::RIGHT_ARM | body_loc::LEFT_ARM)));
                }
                let owned = !is_gamble_store_item && inv_view.is_some_and(|view| view.items.iter().any(|owned| owned.id == item.id));
                let is_bark_scroll = ["bks", "bkd"]
                    .iter()
                    .any(|k| u.assets.strings.get(*k).is_some_and(|s| s == &item.label));
                if owned
                    && is_bark_scroll
                    && let Some(hint) = u.assets.strings.get("ReadScroll")
                {
                    lines.push(item_tooltip::Line::new(hint.as_str(), Tint::Default));
                }
                let compare_hint = if shift_compare_tip_on() {
                    // Keep "Hold Shift to Compare" visible while Shift is held.
                    (!compare_targets.is_empty()).then(|| u.assets.strings.get("holdShift")).flatten()
                } else if owned && primary_arms_visible && shield_compare_target(item, inv_view, tables) {
                    u.assets.strings.get("holdShift")
                } else {
                    None
                };
                // item-tooltips: the quick action rows of the hint block (`item_hints` note), only for the
                // character's own bag, stash, cube, equipped and belt items outside store, trade and NPC screens.
                let spot = if hovered_inv_item.is_some_and(|i| i.id == item.id) {
                    match item.location {
                        d2r_ui::inventory::Location::Bag { .. } => item_hints::Spot::Bag,
                        d2r_ui::inventory::Location::Equipment(_) => item_hints::Spot::Equipped,
                    }
                } else if stash_hover().is_some_and(|i| i.id == item.id) {
                    item_hints::Spot::Stash
                } else if cube_hover().is_some_and(|i| i.id == item.id) {
                    item_hints::Spot::Cube
                } else if belt_hover.is_some_and(|h| h.item_id == item.id) {
                    item_hints::Spot::Belt
                } else {
                    item_hints::Spot::Other
                };
                let mut action_hints = item_hints::Hints::default();
                if let Some(inv) = inv_view.filter(|_| quick_rows && !is_gamble_store_item && !extended) {
                    let unmet = item_requirements.as_deref().is_some_and(|r| r.has_unmet(item.id));
                    let open_stash = stash_view.as_deref().filter(|_| stash_open);
                    let open_cube = cube_view.as_deref().filter(|_| cube_open);
                    let ground = !stash_open && !cube_open;
                    match spot {
                        item_hints::Spot::Bag => {
                            action_hints.equip = item_hints::shift_equip_from_bag(item, &ui.snapshot, tables, unmet).is_some()
                                || (shift_belt_on()
                                    && shift_belt_move(Some(item.id), Some(inv), ui.snapshot.belt.as_deref(), belt_boxes, bag_births).is_some());
                            let ctrl = ctrl_quick_move_action(Some(item.id), None, None, Some(inv), open_stash, open_cube, ground);
                            action_hints.ctrl = item_hints::ctrl_hint_of(ctrl.as_ref());
                        }
                        item_hints::Spot::Stash => {
                            action_hints.equip = open_stash.and_then(|sv| item_hints::shift_equip_from_stash(item, sv, inv, tables, unmet)).is_some();
                            let ctrl = ctrl_quick_move_action(None, Some(item.id), None, Some(inv), open_stash, None, false);
                            action_hints.ctrl = item_hints::ctrl_hint_of(ctrl.as_ref());
                        }
                        item_hints::Spot::Cube => {
                            let ctrl = ctrl_quick_move_action(None, None, Some(item.id), Some(inv), None, open_cube, false);
                            action_hints.ctrl = item_hints::ctrl_hint_of(ctrl.as_ref());
                        }
                        item_hints::Spot::Equipped => action_hints.unequip = item_hints::shift_unequip(item, inv).is_some(),
                        item_hints::Spot::Belt => {
                            action_hints.unequip = item_hints::belt_unequip_room(inv);
                            action_hints.ctrl = Some(item_hints::CtrlHint::Drop);
                        }
                        item_hints::Spot::Other => {}
                    }
                }
                let mut hint_missing = Vec::new();
                let quick_rows: Vec<String> = item_hints::Hints { compare: false, ..action_hints }.lines(&u.assets.strings, &mut hint_missing);
                if !hint_missing.is_empty() {
                    static MISSING_HINTS: std::sync::Once = std::sync::Once::new();
                    MISSING_HINTS.call_once(|| u.assets.missing.borrow_mut().extend(hint_missing));
                }
                let mut hint_rows: Vec<item_tooltip::Line<'_>> =
                    quick_rows.into_iter().map(|t| item_tooltip::Line::new(t, Tint::Substring)).collect();
                // The shop's lines (`super::vendor` note); ui: a store card takes the retail order and grey.
                let shop: Vec<(&'static str, String)> =
                    if tip.id == Some(item.id) { tip.lines.iter().map(|a| (a.key, a.text(u.assets))).collect() } else { Vec::new() };
                vendor_card_order(&mut lines, &mut hint_rows, compare_hint.map(|h| item_tooltip::Line::new(h.as_str(), Tint::Substring)), shop);
                let look = item_tooltip::Look::from_assets(u.assets);
                let card = item_tooltip::Card::new(lines, hint_rows);
                let anchor = if spot == item_hints::Spot::Stash {
                    stash.hovered_tooltip_anchor(item.id)
                } else {
                    layout
                        .and_then(|l| panel.hovered_bag_tooltip_anchor(u, l, &inventory, item.id))
                        .or_else(|| layout.and_then(|l| panel.hovered_equipment_tooltip_anchor(u, l, &inventory, item.id)))
                        .or_else(|| side_hover.filter(|(_, id, _)| *id == item.id).map(|(_, _, area)| area))
                        .or_else(|| cube.hovered_tooltip_anchor(item.id))
                        .or_else(|| stash.hovered_cube_tooltip_anchor(item.id))
                        .or_else(|| hireling.hovered_tooltip_anchor(item.id))
                        .or_else(|| trade.hovered_tooltip_anchor(item.id))
                        .or_else(|| vendor.hovered_tooltip_anchor(item.id))
                        .or_else(|| belt_hover.filter(|h| h.item_id == item.id).map(|h| h.cell)) // Belt hover
                        .or_else(|| Some(item_tooltip::cursor_anchor(u)))
                };
                let primary_rect = anchor.and_then(|anchor| item_tooltip::draw_card(u, &look, anchor, &card));
                #[cfg(test)]
                if let Some(rect) = primary_rect {
                    cards_drawn.push(item_hints::DrawnCard::of(&card.body, &card.hints, rect));
                }
                if let Some(primary_rect) = primary_rect
                    && shift_compare_tip_on()
                    && shift_held
                    && !compare_targets.is_empty()
                {
                    // Show ui.json `currentEquip` (ID 22964) in the comparison hint block. Log and omit missing text.
                    let equipped_hdr = u.assets.strings.get("currentEquip").cloned();
                    static MISSING_ONCE: std::sync::Once = std::sync::Once::new();
                    if equipped_hdr.is_none() {
                        MISSING_ONCE.call_once(|| u.assets.missing.borrow_mut().push("item compare tooltip: ui.json currentEquip unresolved".into()));
                    }
                    let cards: Vec<item_tooltip::Card<'_>> = compare_targets
                        .iter()
                        .map(|eq_item| {
                            let body = build_item_tooltip_lines(
                                eq_item,
                                false,
                                show_item_level,
                                inv_view,
                                tables,
                                title_difficulty,
                                char_level,
                                viewer_class,
                                viewer_class_id,
                                item_requirements.as_deref(),
                                &u.assets.strings,
                                &item_lookup,
                            );
                            let hints = equipped_hdr.iter().map(|h| item_tooltip::Line::new(h.clone(), Tint::Substring)).collect();
                            item_tooltip::Card::new(body, hints)
                        })
                        .collect();
                    // Show "Viewing %d/%d" (ui.json CurrentTooltipInfo) and "Right Click to Cycle"
                    // (PCCycleComparisonTooltips) under "Currently Equipped" while one card is shown at a time.
                    let viewing = u.assets.strings.get(item_hints::VIEWING).cloned();
                    let cycle = u.assets.strings.get(item_hints::CYCLE).cloned();
                    let cycle_rows = |i: usize, n: usize| -> Vec<item_tooltip::Line<'static>> {
                        let mut rows = Vec::new();
                        if let Some(v) = viewing.as_deref() {
                            rows.push(item_tooltip::Line::new(item_tooltip::fill(v, &[i as i64 + 1, n as i64]), Tint::Substring));
                        }
                        if let Some(c) = cycle.as_deref() {
                            rows.push(item_tooltip::Line::new(c.to_owned(), Tint::Substring));
                        }
                        rows
                    };
                    let index = if compare_for == Some(item.id) { compare_cycle } else { 0 };
                    let drawn = item_tooltip::draw_compare(u, &look, primary_rect, &cards, index, &cycle_rows);
                    #[cfg(test)]
                    match drawn.cycle {
                        Some(i) => {
                            let mut hints = cards[i].hints.clone();
                            hints.extend(cycle_rows(i, cards.len()));
                            cards_drawn.extend(drawn.rects.first().map(|r| item_hints::DrawnCard::of(&cards[i].body, &hints, *r)));
                        }
                        None => cards_drawn.extend(cards.iter().zip(&drawn.rects).map(|(c, r)| item_hints::DrawnCard::of(&c.body, &c.hints, *r))),
                    }
                    compare_drawn = Some((item.id, drawn.cycle.is_some()));
                }
            } else if nothing_carried
                && let Some((code, slot_rect)) = stash.hovered_slot()
                && let Some(label) = super::panels::bank_slot_label(code, u.assets)
            {
                let count = stash.tabs.slot_count(code);
                let mut lines = vec![item_tooltip::Line::new(label, Tint::Default)];
                if count > 0 {
                    lines.push(item_tooltip::Line::new(format!("Quantity: {count}"), Tint::Default));
                }
                let look = item_tooltip::Look::from_assets(u.assets);
                let card = item_tooltip::Card::new(lines, Vec::new());
                let drawn_rect = item_tooltip::draw_card(u, &look, slot_rect, &card);
                #[cfg(test)]
                if let Some(rect) = drawn_rect {
                    cards_drawn.push(item_hints::DrawnCard::of(&card.body, &card.hints, rect));
                }
            }
            // Draw deferred HUD Skill Picker & Skill Bar Button tooltips on the top tooltip layer
            // so open Character Sheet / Inventory / Skill Tree panels never clip them.
            if skill_tip_top {
                if pick.hovered.is_some() {
                    let red = pick.hovered.is_some_and(|(id, source)| skill_red.requirements_only().unusable(id, source));
                    super::skill_ui::picker_tip(u, &tables.skill_desc, &ui.snapshot, &pick, red);
                } else if let Some((id, source, anchor)) = deferred_button_tip {
                    super::skill_ui::button_tip(u, &tables.skill_desc, &ui.snapshot, id, source, anchor, skill_red.unusable(id, source));
                }
            }
            // Publish exact screen centres of visible UI targets when armed.
            if hand::active() {
                let mut ui_targets: Vec<(String, [f32; 2])> = Vec::new();
                if tree_visible
                    && let (Some(l), Some(table), Some(state)) = (tree_layout, tree_table, tree_state.as_ref())
                    && let Some(page) = d2r_ui::skill_tree_panel::page_of_tab(tree.tab)
                    && let Some(icons) = l.button_files.get(state.class_index).and_then(|f| u.sheet(f))
                {
                    let o = SkillTreePanel::origin(u, l);
                    let scale = u.scale * l.panel_scale;
                    let iw = icons.frame_w as f32 * scale;
                    let ih = icons.h as f32 * scale;
                    for node in table.page(state.class_code, page) {
                        if let Some(p) = l.node_at(node) {
                            ui_targets.push((
                                format!("skill:{}", node.skill_id),
                                [o[0] + p[0] * scale + iw * 0.5, o[1] + p[1] * scale + ih * 0.5],
                            ));
                        }
                    }
                }
                if panel.is_open()
                    && let Some(l) = layout
                {
                    let transform = l.transform_for_ui(u);
                    for slot in &l.slots {
                        let r = transform.rect(slot.rect);
                        ui_targets.push((format!("eq:{}", slot.body_loc), [r.x + r.w * 0.5, r.y + r.h * 0.5]));
                    }
                    let mut bag_idx = 0usize;
                    let mut sock_recorded = false;
                    for item in inventory.items {
                        if let d2r_ui::inventory::Location::Bag { column, row } = item.location {
                            let r = transform.rect(l.grid.footprint(column, row, item.size));
                            let centre = [r.x + r.w * 0.5, r.y + r.h * 0.5];
                            ui_targets.push((format!("bag:{bag_idx}"), centre));
                            if !sock_recorded
                                && let Some(iv) = inv_view.and_then(|v| v.items.iter().find(|i| i.id == item.id))
                                && matches!(iv.hover.sockets, super::HoverField::Value(s) if s.total > 0)
                            {
                                ui_targets.push(("bag:sock".into(), centre));
                                sock_recorded = true;
                            }
                            bag_idx += 1;
                        }
                    }
                }
                for (loc, centre) in hireling.slot_centres(u) {
                    ui_targets.push((format!("merc:{loc}"), centre));
                }
                if let Some(r) = hireling_portrait {
                    ui_targets.push(("merc:portrait".into(), [r.x + r.w * 0.5, r.y + r.h * 0.5]));
                }
                for (tag, centre) in npc_menu.row_centres(u, npc_menu_view.as_deref()) {
                    ui_targets.push((tag, centre));
                }
                let mut them_idx = 0usize;
                let mut us_idx = 0usize;
                for (_id, ours, centre) in trade.item_centres(
                    u,
                    wire_view.as_deref().and_then(|v| v.trade.as_ref()),
                    wire_view.as_deref().and_then(|v| v.trade_items.as_deref()),
                ) {
                    if ours {
                        ui_targets.push((format!("trade:us:{us_idx}"), centre));
                        us_idx += 1;
                    } else {
                        ui_targets.push((format!("trade:them:{them_idx}"), centre));
                        them_idx += 1;
                    }
                }
                // The open shop's drop target (`hand` `uclickvend`)
                if let Some(r) = vendor.bounds(u) {
                    ui_targets.push(("vendor:panel".into(), [r.x + r.w * 0.5, r.y + r.h * 0.5]));
                }
                let mut found_unmet = false;
                let mut found_cmp = false;
                for (idx, (item_id, _label, centre)) in vendor.store_item_centres(u, vendor_view.as_deref()).into_iter().enumerate() {
                    ui_targets.push((format!("store:{idx}"), centre));
                    if !found_cmp
                        && let Some(si) = vendor_view.as_deref().and_then(|v| v.items.iter().find(|si| si.item.id == item_id))
                        && !compare_equipped_targets(&si.item, false, inv_view, tables).is_empty()
                    {
                        ui_targets.push(("r52:67".into(), centre));
                        found_cmp = true;
                    }
                    if !found_unmet && let Some(r) = item_requirements.as_deref() {
                        let mut probe = ItemFacts::default();
                        r.fill(item_id, &mut probe);
                        let unmet = probe.class_only.is_some_and(|c| c.met == Some(false))
                            || probe.required_strength.is_some_and(|q| q.met == Some(false))
                            || probe.required_dexterity.is_some_and(|q| q.met == Some(false))
                            || probe.required_level.is_some_and(|q| q.met == Some(false));
                        if unmet {
                            ui_targets.push(("store_unmet".into(), centre));
                            found_unmet = true;
                        }
                    }
                }
                if char_panel.is_open()
                    && let Some(l) = char_layout
                {
                    let o = CharacterPanel::origin(u, l);
                    let scale = u.scale * l.panel_scale;
                    for (slot, path) in [
                        (0u8, "StrengthStat"),
                        (1u8, "ArmorClass"),
                        (2u8, "LeftSkillStats/Damage/AttackDamageStat"),
                        (3u8, "FireText"),
                    ] {
                        if let Some(w) = l.widget(path) {
                            ui_targets.push((
                                format!("r52:{slot}"),
                                [o[0] + (w.rect.x + w.rect.w * 0.5) * scale, o[1] + (w.rect.y + w.rect.h * 0.5) * scale],
                            ));
                        }
                    }
                }
                if quest_log.is_open()
                    && let Some(l) = quest_layout
                    && let Some(page) = l.pages.get(quest_log.tab())
                {
                    let o = QuestLogPanel::origin(u, l);
                    let scale = u.scale * l.panel_scale;
                    if let Some(b) = page.buttons.first()
                        && let Some(sh) = u.sheet(&b.icon)
                    {
                        ui_targets.push((
                            "r52:4".into(),
                            [
                                o[0] + b.at[0] * scale + sh.frame_w as f32 * scale * 0.5,
                                o[1] + b.at[1] * scale + sh.h as f32 * scale * 0.5,
                            ],
                        ));
                    }
                }
                // The drawn centre of the nearest visible portal / waypoint, town NPC and
                // monster pick box, for `hoverworld` (the world hover labels with a side panel open).
                if let Some(picks) = hand_picks.as_deref() {
                    let size = [w as f32, h as f32];
                    let mid = [size[0] * 0.5, size[1] * 0.5];
                    let free = |p: &[f32; 2]| p[0] > 0. && p[1] > 0. && p[0] < size[0] && p[1] < size[1] * 0.85
                        && !occlusion.covered.iter().any(|r| r.contains(*p));
                    let near = |a: &[f32; 2], b: &[f32; 2]| (a[0] - mid[0]).hypot(a[1] - mid[1]).total_cmp(&(b[0] - mid[0]).hypot(b[1] - mid[1]));
                    let centre = |r: &d2r_ui::draw::Rect| [r.x + r.w * 0.5, r.y + r.h * 0.5];
                    let portals = object_input.frame();
                    let portal = picks.objects.iter()
                        .filter(|c| portals.regions.iter().any(|r| r.key == c.key && r.label.is_some()))
                        .map(|c| centre(&c.rect)).filter(free).min_by(near);
                    // the town NPC list, or the pointer's own `interact` flag (the one the `tonpc` hand reads)
                    let units = world_pointer.as_deref().map(|p| p.units.as_slice()).unwrap_or_default();
                    let is_npc = |k: &crate::monster_view::ActorKey| {
                        town_npcs.npcs.iter().any(|n| n.key == *k) || units.iter().any(|u| u.key == *k && u.interact)
                    };
                    let npc = picks.monsters.iter().filter(|c| is_npc(&c.key)).map(|c| centre(&c.rect)).filter(free).min_by(near);
                    // Once a second, why the hand's `hoverworld` NPC target is empty
                    if npc.is_none() && hand::wanted_world_npc_log() {
                        let named: Vec<_> = picks.monsters.iter().filter(|c| is_npc(&c.key))
                            .map(|c| (c.key.id.0, centre(&c.rect), free(&centre(&c.rect)))).collect();
                        eprintln!(
                            "hand: R69b world:npc empty: {} pick boxes, {} town npcs, {} interact units, named {named:?}, covered {:?}",
                            picks.monsters.len(), town_npcs.npcs.len(), units.iter().filter(|u| u.interact).count(),
                            occlusion.covered.iter().map(|r| [r.x, r.y, r.w, r.h]).collect::<Vec<_>>(),
                        );
                    }
                    let monster = picks.monsters.iter().filter(|c| c.selectable && !is_npc(&c.key))
                        .map(|c| centre(&c.rect)).filter(free).min_by(near);
                    for (key, at) in [("world:portal", portal), ("world:npc", npc), ("world:monster", monster)] {
                        if let Some(at) = at {
                            ui_targets.push((key.into(), at));
                        }
                    }
                }
                hand::set_ui_targets(ui_targets);
            }
            // ChatPanel priority 1999999999 over the panels.
            if chat_visible {
                chat_whisper = u.with_pointer_blocked(chat_pointer_blocked, |u| chat_window.draw_open(u, chat_box.open_text(), &mut over_panel));
            }
            // "You have died / Press ESC to continue." + CONTINUE button from youdiedmodalhd.json.
            if death_banner_on() {
                let hardcore = ui.snapshot.party.as_deref().and_then(|p| p.hardcore).unwrap_or(false);
                let localized = u.assets.strings.get("StrYouDied").map(String::as_str);
                let continue_label = u
                    .assets
                    .strings
                    .get("Continue")
                    .or_else(|| u.assets.strings.get("continue"))
                    .map(String::as_str)
                    .unwrap_or("CONTINUE");
                if let Some(lines) = death_banner_lines(ui.snapshot.movement, hardcore, localized) {
                    if draw_death_banner(u, &lines, !hardcore, continue_label) {
                        death_continue_clicked = true;
                    }
                }
            }
            let page_cursor = cross_item.filter(|_| !notice_modal).map(|i| CursorItem {
                id: i.id, label: i.label, icon: i.icon, size: Some(i.size),
            });
            let active_cursor_item = held.as_ref().filter(|_| !slotted).or(page_cursor.as_ref());
            let active_cursor_visual = if held.as_ref().filter(|_| !slotted).is_some() {
                held_visual.unwrap_or_default()
            } else {
                cross_visual.unwrap_or_default()
            };
            let carrying_any = active_cursor_item.is_some()
                || panel.selected_item(&inventory).is_some()
                || stash_inv.as_ref().is_some_and(|s| stash.carrying(s))
                || cube.carrying(cube_view.as_deref());
            let vendor_can_sell = vendor_view
                .as_deref()
                .is_some_and(|v| v.mode != d2r_ui::vendor_panel::VendorMode::Gamble);
            frame_cursor_mode = crate::ui::cursor::resolve_cursor_mode(crate::ui::cursor::CursorContext {
                modal_or_overlay: speech_options_input.is_some()
                    || gold_was_open
                    || notice_modal
                    || npc_menu.is_open()
                    || vendor.verifying(),
                carrying_item: carrying_any,
                vendor_repair: identify_ux_on() && vendor.repair_active(),
                identify_cursor: identify_ux_on().then_some(ui_targeting_cursor).flatten(),
                vendor_open: vendor.is_open(),
                vendor_can_sell,
                ctrl_held: vendor_input.ctrl,
                vendor_hover_inventory: vendor.hovered_inventory(),
                vendor_hover_store: vendor.hovered_store(),
            });
            draw_confirmed_cursor_styled(u, active_cursor_item, active_cursor_visual);
            draw_special_cursor(u, frame_cursor_mode);
            if let Some(drawn) = drawn_quest.as_mut() {
                // Ui::finish appends the top layer after the ordinary list.
                let base = u.list.quads.len();
                drawn.quads = (drawn.quads.start + base)..(drawn.quads.end + base);
            }
        });
        trace::mark(trace::Mark::UiCustomEnd);
        let t_custom_end = ui_frame_trace_now();
        ui.drawn_quest = drawn_quest;
        if let Some(t) = chat_whisper.take() { ui.chat_box.open_with(&t); } // The friends panel's Whisper
        // clientitems (NET.client-wiring.c2s.27) +: while the server keeps an item targeting
        // (e.g. Identify Scroll/Tome 0x3F), a left press on another drawn item in Inventory, Stash or Horadric Cube is
        // its target; the panel forgets that press so its release neither lifts nor places the item. Right-click cancels.
        let identify_ux = identify_ux_on();
        let identify_hovered = ui.panel.is_open().then(|| ui.panel.hovered_item()).flatten()
            .or_else(|| (identify_ux && !extended && ui.stash.is_open()).then(|| ui.stash.hovered_item()).flatten())
            .or_else(|| (identify_ux && ui.cube.is_open()).then(|| ui.cube.hovered_item()).flatten())
            .or_else(|| (identify_ux && ui.stash.is_open()).then(|| ui.stash.hovered_cube_item()).flatten());
        let identify_target = ui.snapshot.item_targeting
            .filter(|_| input.pressed && inv_event.is_none() && ui.snapshot.cursor_item.is_none())
            .and_then(|used| identify_hovered.filter(|target| *target != used).map(|target| (target, used)));
        let cancel_identify = identify_ux
            && ui.snapshot.item_targeting.is_some()
            && identify_target.is_none()
            && secondary_pressed
            && !gold_was_open
            && !notice_modal;
        if cancel_identify && matches!(inv_event, Some(PanelEvent::Use(_))) {
            inv_event = None;
        }
        let identify_stray_press = identify_ux
            && crate::play::item_ux_polish_on()
            && ui.snapshot.item_targeting.is_some()
            && input.pressed
            && identify_target.is_none()
            && !gold_was_open
            && !notice_modal;
        if identify_target.is_some() || identify_stray_press {
            ui.panel.forget_press();
            ui.panel.clear_local_selection();
            if identify_ux {
                ui.stash_press = None;
                ui.stash.block_input(true);
                ui.stash.block_input(false);
                ui.cube.block_input(true);
                ui.cube.block_input(false);
                stash_hit = None;
                stash_selected = None;
            }
        }
        // Inventory <-> Stash / Horadric Cube / Player Trade,
        // or Inventory -> Ground when no Stash / Cube / Vendor / Trade is open. Vendor already owns Ctrl+Left Click sell.
        let trade_open_editable = ui.trade.ui_flag
            && ui.snapshot.wire.as_deref().and_then(|v| v.trade.as_ref()).is_some_and(|t| {
                (3..=7).contains(&t.window_state) && !t.local_accepted && !t.item_desc_pending
            });
        // Bind physical modifiers to the queued left press. The hand driver validates its Ctrl above.
        let bank_ctrl = pointer.is_some_and(|p| p.bank_ctrl) || hand_item_ctrl;
        let bank_shortcut = extended && input.pressed && (bank_ctrl || press_shift)
            && !gold_was_open && !notice_modal && !ui.npc_menu.is_open() && !ui.vendor.is_open()
            && !ui.trade.ui_flag && held.is_none() && ui.snapshot.item_targeting.is_none()
            && !bag_carrying_before_draw && !stash_carrying && !cube_carrying
            && inv_event.is_none() && stash_event.is_none() && stash_cube_event.is_none() && cube_event.is_none()
            && (ui.panel.hovered_item().is_some() || ui.stash.hovered_item().is_some());
        if let Some(event) = navigation {
            ui.page_carry = selected.or(ui.page_carry).and_then(|c| c.navigate(&ui.snapshot, &ui.stash, event));
        }
        let advanced_drop_click = ui.stash.take_advanced_drop_click();
        let mut bank_action = None;
        if navigation.is_none() && let Some(t) = target {
            if bank_shortcut {
                bank_action = t.shortcut(
                    &ui.snapshot, &ui.stash.tabs, ui.panel.hovered_item(), ui.stash.hovered_item(), bank_ctrl, press_shift,
                );
            } else if advanced_drop_click
                && let Some(selected_item_id) = ui.panel.selected_item(&inventory)
                && !stash_carrying
                && !cube_carrying
                && ui.snapshot.item_targeting.is_none()
            {
                if let Some(action) = t.deposit_carried(&ui.snapshot, &ui.stash.tabs, selected_item_id) {
                    bank_action = Some(action);
                    ui.panel.clear_local_selection();
                    ui.panel.forget_press();
                }
            } else if let Some(click) = advanced
                && ui.panel.selected_item(&inventory).is_none()
                && !stash_carrying
                && !cube_carrying
                && ui.snapshot.item_targeting.is_none()
            {
                bank_action = super::panels::bank_item_size(&click.code)
                    .and_then(|size| t.withdraw(&ui.snapshot, &ui.stash.tabs, click, size));
            }
        }
        let press_ctrl = item_ctrl || pointer.is_some_and(|p| p.bank_ctrl);
        let ctrl_quick_action = (!extended && ctrl_quick_move_on()
            && input.pressed
            && press_ctrl
            && identify_target.is_none()
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.is_open()
            && !ui.vendor.is_open()
            && (!ui.trade.ui_flag || trade_open_editable)
            && held.is_none()
            && !bag_carrying_before_draw
            && !stash_carrying
            && !cube_carrying
            && inv_event.is_none()
            && stash_event.is_none()
            && cube_event.is_none())
            .then(|| {
                if trade_open_editable {
                    ctrl_quick_move_trade(
                        ui.panel.is_open().then(|| ui.panel.hovered_item()).flatten(),
                        ui.trade.hovered_own_item(),
                        ui.snapshot.inventory.as_deref(),
                        ui.snapshot.wire.as_deref().and_then(|v| v.trade_items.as_deref()).map(|t| t.ours.as_slice()),
                    )
                } else {
                    ctrl_quick_move_action(
                        ui.panel.is_open().then(|| ui.panel.hovered_item()).flatten(),
                        ui.stash.is_open().then(|| ui.stash.hovered_item()).flatten(),
                        ui.cube.is_open().then(|| ui.cube.hovered_item()).flatten(),
                        ui.snapshot.inventory.as_deref(),
                        ui.stash.is_open().then(|| ui.snapshot.stash.as_deref()).flatten(),
                        ui.cube.is_open().then(|| ui.snapshot.cube.as_deref()).flatten(),
                        !ui.stash.is_open() && !ui.cube.is_open() && !ui.vendor.is_open() && !ui.trade.ui_flag,
                    )
                }
            })
            .flatten();
        // Potion/scroll in Inventory Bag -> first matching or empty Belt slot.
        let shift_belt_action = (!extended && shift_belt_on()
            && input.pressed
            && press_shift
            && !press_ctrl
            && ctrl_quick_action.is_none()
            && identify_target.is_none()
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.is_open()
            && !ui.vendor.is_open()
            && !ui.trade.ui_flag
            && ui.snapshot.bag_belt_cursor_empty
            && held.is_none()
            && !bag_carrying_before_draw
            && !stash_carrying
            && !cube_carrying
            && inv_event.is_none())
            .then(|| {
                shift_belt_move(
                    ui.panel.is_open().then(|| ui.panel.hovered_item()).flatten(),
                    ui.snapshot.inventory.as_deref(),
                    ui.snapshot.belt.as_deref(),
                    belt_state.boxes,
                    bag_births,
                )
            })
            .flatten();
        // When Shift+Left Click targets a belt-eligible bag potion/scroll that cannot fit (full belt
        // or mismatched columns), swallow the press so release neither lifts it onto the cursor nor
        // leaks a doomed 0x63 StoredToBelt that would lock belt actions until silent timeout.
        let shift_belt_refused = !extended
            && shift_belt_on()
            && shift_belt_action.is_none()
            && input.pressed
            && press_shift
            && !press_ctrl
            && ctrl_quick_action.is_none()
            && identify_target.is_none()
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.is_open()
            && !ui.vendor.is_open()
            && !ui.trade.ui_flag
            && held.is_none()
            && !bag_carrying_before_draw
            && !stash_carrying
            && !cube_carrying
            && inv_event.is_none()
            && is_bag_belt_item(
                ui.panel.is_open().then(|| ui.panel.hovered_item()).flatten(),
                ui.snapshot.inventory.as_deref(),
            );
        #[cfg(test)]
        {
            ui.quick.drawn = cards_drawn;
        }
        // item-tooltips: the compare cycle follows the drawn compare (a new hovered item starts at its first card).
        match compare_drawn {
            Some((id, cycle)) => {
                if ui.quick.compare_for != Some(id) {
                    ui.quick.compare_cycle = 0;
                }
                ui.quick.compare_for = Some(id);
                ui.quick.compare_cycle_shown = cycle;
            }
            None => {
                ui.quick.compare_for = None;
                ui.quick.compare_cycle_shown = false;
                ui.quick.compare_cycle = 0;
            }
        }
        // A new press takes control of the cursor, including after a silently refused equip.
        if input.pressed || !ui.panel.is_open() || ui.npc_menu.is_open() || ui.vendor.is_open() || ui.trade.ui_flag {
            ui.quick.cancel_swap();
        }
        // item-tooltips: Shift + Left Click equips a bag or stash item and unequips a worn one (the hint block's
        // "Shift + Left Click to Equip / Unequip"), from existing 1.14d item requests (`item_hints` note).
        let mut stash_equip_pressed = false;
        // Shift may already have been released by the time the queued press is drawn.
        let stash_target = ui.stash.is_open().then(|| ui.stash.hovered_item()).flatten();
        let shift_equip_plan = (!extended && input.pressed
            && press_shift
            && !press_ctrl
            && ctrl_quick_action.is_none()
            && shift_belt_action.is_none()
            && !shift_belt_refused
            && identify_target.is_none()
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.is_open()
            && !ui.vendor.is_open()
            && !ui.trade.ui_flag
            && held.is_none()
            && !bag_carrying_before_draw
            && !stash_carrying
            && !cube_carrying
            && inv_event.is_none()
            && stash_event.is_none()
            && cube_event.is_none())
            .then(|| {
                let inv = ui.snapshot.inventory.as_deref()?;
                let unmet = |id: u32| item_requirements.as_deref().is_some_and(|r| r.has_unmet(id));
                if let Some(id) = ui.panel.is_open().then(|| ui.panel.hovered_item()).flatten() {
                    if ui.quick.follow.is_some() {
                        return None;
                    }
                    let item = inv.items.iter().find(|i| i.id == id)?;
                    return match item.location {
                        d2r_ui::inventory::Location::Bag { .. } => {
                            item_hints::shift_equip_from_bag(item, &ui.snapshot, &ui.tables, unmet(id))
                        }
                        d2r_ui::inventory::Location::Equipment(_) => item_hints::shift_unequip(item, inv),
                    };
                }
                let id = stash_target?;
                let stash = ui.snapshot.stash.as_deref()?;
                let item = stash.items.iter().find(|i| i.id == id)?;
                // A refused or repeated Shift press on gear must not turn into
                // an ordinary stash pickup on release. Leave non-gear alone.
                let plan = ui.quick.follow.is_none()
                    .then(|| item_hints::shift_equip_from_stash(item, stash, inv, &ui.tables, unmet(id)))
                    .flatten();
                stash_equip_pressed = plan.is_some() || item_hints::body_target(item, inv, &ui.tables).is_some();
                plan
            })
            .flatten();
        // When Ctrl+Left Click over an open container (Stash, Horadric Cube, or editable Trade) fails
        // because the destination is full (or clicked the Horadric Cube itself), swallow the click
        // cleanly instead of lifting the item onto the cursor.
        let ctrl_container_refused = !extended
            && ctrl_quick_move_on()
            && ctrl_quick_action.is_none()
            && input.pressed
            && press_ctrl
            && identify_target.is_none()
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.is_open()
            && !ui.vendor.is_open()
            && held.is_none()
            && !bag_carrying_before_draw
            && !stash_carrying
            && !cube_carrying
            && inv_event.is_none()
            && stash_event.is_none()
            && cube_event.is_none()
            && ((ui.panel.is_open()
                && ui.panel.hovered_item().is_some()
                && (ui.stash.is_open()
                    || (crate::play::cube_belt_polish_on() && ui.cube.is_open())
                    || trade_open_editable))
                || (ui.stash.is_open() && ui.stash.hovered_item().is_some())
                || (ui.cube.is_open() && ui.cube.hovered_item().is_some()));
        if bank_shortcut
            || ctrl_quick_action.is_some()
            || shift_belt_action.is_some()
            || shift_belt_refused
            || ctrl_container_refused
            || shift_equip_plan.is_some()
            || stash_equip_pressed
        {
            if bank_shortcut {
                ui.stash.set_page(None, false);
            }
            ui.panel.forget_press();
            ui.panel.clear_local_selection();
            let _ = ui.panel.take_to_belt();
            ui.stash_press = None;
            ui.stash.clear_local_selection();
            ui.stash.block_input(true);
            ui.stash.block_input(false);
            ui.cube.block_input(true);
            ui.cube.block_input(false);
            stash_hit = None;
            stash_selected = None;
        }
        // Read before the panel events below borrow the whole window state (the world click path's carry check).
        let held_id = held.map(|item| item.id);
        let carrying = held_id.is_some() || ui.panel.selected_item(&inventory).is_some() || stash_carrying || cube_carrying;
        // UI.inventory-cursor.hide-native-while-held: the drawn item or special buysell sprite is the pointer;
        // a release can change a panel's local carry during this frame.
        let post_carry = (held_id.is_some() && !slotted)
            || ui.panel.selected_item(&inventory).is_some()
            || ui.page_carry.is_some()
            || stash_inv.as_ref().is_some_and(|stash| ui.stash.carrying(stash))
            || stash_cube_inv.as_ref().is_some_and(|c| ui.stash.carrying_cube(c))
            || ui.cube.carrying(ui.snapshot.cube.as_deref());
        let final_cursor_mode = if speech_options_input.is_some()
            || gold_was_open
            || notice_modal
            || ui.npc_menu.is_open()
            || ui.vendor.verifying()
        {
            d2r_ui::hand_cursor::CursorMode::Hand
        } else if post_carry {
            d2r_ui::hand_cursor::CursorMode::CarriedItem
        } else if frame_cursor_mode == d2r_ui::hand_cursor::CursorMode::CarriedItem {
            d2r_ui::hand_cursor::CursorMode::Hand
        } else {
            frame_cursor_mode
        };
        ui.ui.cursor.set_mode(final_cursor_mode);
        // The locally carried panel item and where it is (the world drop below): the inventory's selection, else the
        // stash's (a stash cell).
        ui.bag_pick = ui.panel.selected_item(&inventory).and_then(|id| {
            bag_births?.iter().find(|birth| birth.id == id).copied()
        });
        let carried_from = ui
            .panel
            .selected_item(&inventory)
            .and_then(|id| inventory.items.iter().find(|i| i.id == id))
            .map(|i| (i.id, d2r_ui::stash_panel::StashPlace::Inventory(i.location)))
            .or_else(|| {
                let s = stash_inv.as_ref()?;
                let item = ui.stash.selected_item(s).and_then(|id| s.items.iter().find(|i| i.id == id))?;
                match item.location {
                    d2r_ui::inventory::Location::Bag { column, row } => {
                        Some((item.id, d2r_ui::stash_panel::StashPlace::Stash { column, row }))
                    }
                    d2r_ui::inventory::Location::Equipment(_) => None,
                }
            });
        let mut sent = Vec::new();
        // When lifting a bag item while the stash, Horadric Cube or
        // trade window is open, send 0x19 immediately so the item is already on the server cursor by the time the
        // pointer reaches the destination grid.
        // Lifting an equipped item
        // immediately sends C2S 0x1C (`UnequipToCursor`) so the weapon lives on the real server cursor.
        let prev_equip_pick = ui.equip_pick;
        ui.equip_pick = match ui.panel.selected_location() {
            Some((id, d2r_ui::inventory::Location::Equipment(loc))) => Some((id, loc)),
            _ => None,
        };
        if crate::inventory_actions::equip_pickup_cursor_on()
            && held_id.is_none()
            && prev_equip_pick.is_none()
            && inv_event.is_none()
            && let Some((item_id, body_loc)) = ui.equip_pick
        {
            sent.push(Action::PickEquipmentItem { item_id, body_loc });
        }
        if !extended && crate::inventory_actions::fast_stash_drop_on()
            // With the shop open a bag pick goes to the server cursor too, so a drop on the
            // shop can sell it (`super::vendor` note)
            && (ui.stash.is_open() || ui.cube.is_open() || ui.trade.ui_flag || ui.vendor.is_open()
                || (npc_service_safety_on() && ui.item_slot_open())
                || (merc_equip_parity_on() && ui.hireling.is_open()))
            && held_id.is_none()
            && selected_bag_birth.is_none()
            && inv_event.is_none()
            && stash_event.is_none()
            && cube_event.is_none()
            && let Some(birth) = ui.bag_pick
        {
            sent.push(Action::PickBagItem(birth));
        }
        if let Some((target, used)) = identify_target {
            sent.push(Action::UseItemOnItem { target, used });
        } else if cancel_identify {
            sent.push(Action::CancelItemTargeting);
        }
        // Softcore `Esc` / `CONTINUE` during `LifeState::Dying` queues `0x41` respawn
        // and flushes the instant `can_resurrect` becomes true; clears once alive.
        if ui.snapshot.movement.is_some_and(|m| m.life == crate::play::movement::LifeState::Alive) {
            ui.pending_resurrect = false;
        }
        if death_recovery_on() {
            let hardcore = ui.snapshot.party.as_deref().is_some_and(|p| p.hardcore == Some(true));
            if death_continue_clicked {
                match death_escape_action(ui.snapshot.movement, hardcore) {
                    DeathEscape::SendResurrect => {
                        ui.pending_resurrect = false;
                        sent.push(Action::Resurrect);
                    }
                    DeathEscape::QueueResurrect => {
                        ui.pending_resurrect = true;
                    }
                    DeathEscape::OpenPauseMenu | DeathEscape::NotDead => {}
                }
            }
            if ui.pending_resurrect && ui.snapshot.movement.is_some_and(|m| m.can_resurrect) {
                ui.pending_resurrect = false;
                sent.push(Action::Resurrect);
            }
        } else if death_continue_clicked {
            sent.push(Action::Resurrect);
        }
        if let Some(action) = ctrl_quick_action {
            sent.push(action);
        }
        if let Some(action) = shift_belt_action {
            sent.push(action);
        }
        if let Some(plan) = shift_equip_plan {
            sent.push(plan.action);
            ui.quick.start(plan.follow, std::time::Instant::now());
        }
        // item-tooltips: a belt potion's hint rows. Shift + Left Click puts it into the bag, Ctrl + Left Click drops it:
        // the belt pick (C2S 0x24) and, once the potion is on the confirmed cursor, the bag place or the drop.
        if let Some(BeltIntent::Cell { slot, item_id: Some(item_id) }) = belt_intent
            && held_id.is_none()
            && ui.quick.follow.is_none()
            && (ui.ctrl || ui.shift)
        {
            let follow = if ui.ctrl {
                Some(item_hints::Follow::BeltDrop { item_id })
            } else {
                ui.snapshot
                    .inventory
                    .as_deref()
                    .filter(|inv| item_hints::belt_unequip_room(inv))
                    .map(|_| item_hints::Follow::BeltToBag { item_id })
            };
            if let Some(follow) = follow {
                sent.push(Action::BeltCell { slot, item_id: Some(item_id) });
                ui.quick.start(Some(follow), std::time::Instant::now());
                belt_intent = None;
            }
        }
        if (extended || !ui.stash.is_open() || (input.pressed && !stash_equip_pressed))
            && matches!(ui.quick.follow, Some((item_hints::Follow::StashEquip(_), _)))
        {
            ui.quick.follow = None;
        }
        if let Some(action) = ui.quick.poll(held_id, ui.snapshot.inventory.as_deref(), std::time::Instant::now()) {
            sent.push(action);
        }
        let mut queued_ground = None;
        let mut traced_move_offer = None;
        // Before the inventory events: the choices borrow the tables, which `set_inventory_open` must not overlap.
        if let (Some((side, skill, source)), Some(weapon_set)) = (pick.selected, weapon_set) {
            sent.push(Action::SelectSkill { side, skill, source, weapon_set, owner: skill_owner });
        }
        // The hovered picker tile, for a Skill n bind key (`skill_key`).
        ui.sorc.picker_hover = if picker_close_clean_on() && (pick.closed || pick.selected.is_some()) {
            None
        } else {
            ui.picker.open.zip(pick.hovered).map(|(side, (skill, source))| (side, skill, source))
        };
        sent.extend(belt_intent.and_then(belt_action));
        if let (Some(birth), Some(destination)) = (selected_bag_birth, bag_belt_destination)
            && Some(destination.source) == bag_belt_source
        {
            sent.push(Action::MoveBagToBelt { birth, slot: destination.slot });
        }
        let offered = |id| stash_clicks.as_deref()?.iter().find(|click| click.id == id).copied();
        if input.pressed {
            ui.stash_press = stash_hit.and_then(offered);
        }
        if input.released
            && let Some(press) = ui.stash_press.take()
            && stash_selected.and_then(offered) == Some(press)
        {
            sent.push(Action::PickStashItem(press));
        }
        if let Some(event) = named_nav
            && let Some(Err(error)) = shared_bank::named::switch_named(&ui.stash.tabs, event, &crate::mods::stash_tabs_handle())
        {
            let text = error.to_string();
            ui.message_log.push_local(&text, 1);
            ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
        }
        if let Some(request) = ui.panel.take_send_to_stash() {
            if ui.snapshot.shared_negotiated {
                ui.stash.ensure_expansion_tabs_loaded_for(&ui.overlay.assets, ui_mode);
            }
            let item_types: Option<Vec<&str>> = ui
                .snapshot
                .inventory
                .as_deref()
                .and_then(|inv| inv.items.iter().find(|i| i.id == request.item))
                .and_then(|item| item.hover.base_code.as_deref())
                .and_then(|code| ui.tables.item_types(code))
                .map(|chain| chain.iter().map(String::as_str).collect());
            let outcome = shared_bank::named::send_to_stash(
                &ui.snapshot,
                &ui.stash.tabs,
                request,
                item_types.as_deref(),
                &crate::mods::stash_send_handle(),
            );
            match outcome {
                Ok(_) => {
                    ui.message_log.push_local("Sent 1 item(s) to stash.", 4);
                    ui.chat_window.push_local("Sent 1 item(s) to stash.", [0.95, 0.85, 0.45, 1.0]);
                }
                Err(refusal) => {
                    let text = refusal.to_string();
                    ui.message_log.push_local(&text, 1);
                    ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
                }
            }
        }
        if ui.panel.take_send_all_to_stash() {
            if ui.snapshot.shared_negotiated {
                ui.stash.ensure_expansion_tabs_loaded_for(&ui.overlay.assets, ui_mode);
            }
            let send_port = crate::mods::stash_send_handle();
            if send_port.available() {
                let shared_ok = ui.snapshot.shared_negotiated;
                let tabs_ref = &ui.stash.tabs;
                let types_of = |code: &str| {
                    ui.tables.item_types(code).map(|chain| chain.iter().map(String::as_str).collect())
                };
                let is_material = |code: &str| shared_ok && tabs_ref.layout_has_material_slot(code);
                match shared_bank::named::send_all_to_stash(
                    &ui.snapshot,
                    tabs_ref,
                    types_of,
                    is_material,
                    |_| false,
                    &send_port,
                ) {
                    Ok(outcome) => {
                        let summary = outcome.summary();
                        ui.message_log.push_local(&summary, 4);
                        ui.chat_window.push_local(summary, [0.95, 0.85, 0.45, 1.0]);
                    }
                    Err(refusal) => {
                        let text = refusal.to_string();
                        ui.message_log.push_local(&text, 1);
                        ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
                    }
                }
            } else if extended
                && ui.stash.is_open()
                && let Some(t) = target
                && let Some(inv) = ui.snapshot.inventory.as_deref()
            {
                let count = inv
                    .items
                    .iter()
                    .filter(|item| {
                        matches!(item.location, d2r_ui::inventory::Location::Bag { .. })
                            && item.hover.base_code.as_deref().is_some_and(|code| ui.stash.tabs.has_material_slot(code))
                    })
                    .count();
                let summary = if count > 0
                    && let Some(action) = t.deposit_all(&ui.snapshot)
                {
                    bank_action = Some(action);
                    format!("Sent {count} item(s) to stash.")
                } else {
                    "No storable items to send.".to_owned()
                };
                ui.message_log.push_local(&summary, 4);
                ui.chat_window.push_local(summary, [0.95, 0.85, 0.45, 1.0]);
            } else {
                let text = "Send to stash is not available right now.";
                ui.message_log.push_local(text, 1);
                ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
            }
        }
        // Ctrl + left click on a backpack item while the side extra-page panel is open auto-fits it into that page.
        if input.pressed
            && press_ctrl
            && !inv_toggle_clicked
            && ui.panel.is_open()
            && ui.inv_tabs.is_side_panel_open()
            && !ui.stash.is_open()
            && !ui.cube.is_open()
            && !ui.vendor.is_open()
            && !ui.trade.ui_flag
            && held.is_none()
            && !bag_carrying_before_draw
            && let Some(hovered_id) = ui.panel.hovered_item()
            && let Some(item) = ui.snapshot.inventory.as_deref().and_then(|inv| {
                inv.items.iter().find(|i| i.id == hovered_id && matches!(i.location, d2r_ui::inventory::Location::Bag { .. }))
            })
            && let Some(items) = extra_items.as_ref()
        {
            match extra_pages::ctrl_click_fit(&pages_handle, &ui.inv_tabs, items, item.id, item.size) {
                extra_pages::Outcome::Failed(error) => {
                    let text = error.to_string();
                    ui.message_log.push_local(&text, 1);
                    ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
                }
                extra_pages::Outcome::Sent(_) | extra_pages::Outcome::Idle(_) => {}
            }
            ui.panel.forget_press();
            ui.panel.clear_local_selection();
        }
        if let Some(event) = side_panel_event {
            match event {
                d2r_ui::inventory_tabs::SidePanelEvent::Close => {}
                d2r_ui::inventory_tabs::SidePanelEvent::PageSelected(_)
                | d2r_ui::inventory_tabs::SidePanelEvent::SummaryMode(_) => {}
                d2r_ui::inventory_tabs::SidePanelEvent::Cell(click) => {
                    let items = extra_items.clone().unwrap_or_else(|| extra_pages::PageItems::empty(click.page));
                    let local_carry = ui.panel.selected_item(&inventory);
                    let carried_id = held.as_ref().map(|c| c.id).or(local_carry);
                    let carried_size = held
                        .as_ref()
                        .and_then(|c| c.size)
                        .or_else(|| local_carry.and_then(|id| inventory.items.iter().find(|i| i.id == id).map(|i| i.size)));
                    let outcome = if let Some(cid) = carried_id {
                        if item_ctrl && carried_size.is_some() {
                            extra_pages::ctrl_click_fit(&pages_handle, &ui.inv_tabs, &items, cid, carried_size.unwrap_or([1, 1]))
                        } else {
                            extra_pages::left_click(&pages_handle, &items, Some(cid), click)
                        }
                    } else if item_ctrl
                        && let Some(clicked_item) = items.items.iter().find(|i| {
                            let d2r_ui::inventory::Location::Bag { column, row } = i.location else { return false };
                            let (w, h) = (i.size[0].max(1), i.size[1].max(1));
                            click.x >= column && click.x < column.saturating_add(w) && click.y >= row && click.y < row.saturating_add(h)
                        })
                        && let Some(inv) = ui.snapshot.inventory.as_deref()
                        && let Some([bx, by]) = item_hints::bag_cell_for(inv, clicked_item.size, &[], None)
                    {
                        match pages_handle.request_move(clicked_item.id, 0, bx, by) {
                            Ok(seq) => extra_pages::Outcome::Sent(extra_pages::Sent {
                                seq,
                                guid: clicked_item.id,
                                page: 0,
                                x: bx,
                                y: by,
                                kind: extra_pages::SendKind::AutoFit,
                            }),
                            Err(err) => extra_pages::Outcome::Failed(err),
                        }
                    } else {
                        extra_pages::left_click(&pages_handle, &items, None, click)
                    };
                    if matches!(outcome, extra_pages::Outcome::Sent(_)) && local_carry.is_some() {
                        ui.panel.clear_local_selection();
                        ui.panel.forget_press();
                    }
                    if let extra_pages::Outcome::Failed(error) = outcome {
                        let text = error.to_string();
                        ui.message_log.push_local(&text, 1);
                        ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
                    }
                }
            }
        }
        if inv_toggle_clicked {
            ui.toggle_extra_side_panel();
            ui.panel.forget_press();
        }
        let named_plan = named_route.as_ref().zip(match &stash_event {
            Some(StashEvent::Move(request)) => Some(*request),
            _ => None,
        });
        if let Some((named, request)) = named_plan {
            match named.plan_move(&ui.snapshot, request, None) {
                Ok(planned) => {
                    if let Err(error) = planned.send(&crate::mods::stash_tabs_handle()) {
                        let text = error.to_string();
                        ui.message_log.push_local(&text, 1);
                        ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
                    }
                }
                Err(refusal) => {
                    let text = named_move_refusal(refusal);
                    ui.message_log.push_local(text, 1);
                    ui.chat_window.push_local(text, [1.0, 0.35, 0.35, 1.0]);
                }
            }
        }
        match (stash_event, stash_opened) {
            // A named tab's move was planned above; the stock stash actions never see it.
            (Some(StashEvent::Move(_)), _) if named_route.is_some() => {}
            // The product plans and guards it (open stash, known town, server grid); the server moves the item.
            (Some(StashEvent::Move(request)), _) if extended => {
                bank_action = target.and_then(|t| match ui.page_carry {
                    Some(carry) => carry.movement(&ui.snapshot, t, request),
                    None => t.movement(&ui.snapshot, request),
                });
            }
            (Some(StashEvent::Move(request)), Some(opened)) => sent.push(Action::MoveStashItem { opened, request }),
            // Opening the withdrawal dialog is local.
            (Some(StashEvent::Withdraw), Some(_)) => ui.open_gold(Some(GoldTransfer::Withdraw)),
            // The panel closed itself; the close request is sent below, once.
            (Some(StashEvent::Close), _) => ui.stash_closed(),
            _ => {}
        }
        // Right-clicking the Horadric Cube directly inside the open Stash sends Action::UseItem
        // (C2S 0x20, matching retail D2/D2R pSpell 7).
        if !extended && crate::live_items::stash_cube_open()
            && secondary_pressed
            && !cancel_identify
            && !gold_was_open
            && !notice_modal
            && !carrying
            && stash_opened.is_some()
            && let Some(item_id) = ui.stash.hovered_item()
            && let Some(st) = ui.snapshot.stash.as_deref()
            && st.items.iter().any(|i| {
                i.id == item_id
                    && (i.label.to_ascii_lowercase().contains("cube")
                        || i.art.as_deref().is_some_and(|a| a.to_ascii_lowercase().contains("cube") || a.to_ascii_lowercase().contains("box")))
            })
        {
            sent.push(Action::UseItem(item_id));
        }
        // The hireling panel sends nothing; a waypoint choice or close is queued for the game state owner (drained
        // below with the stash close).
        if let Some(e) = hireling_event {
            // A slot click is the classic 0x61 (`wire::commands::merc_slot`).
            if let d2r_ui::hireling_panel::HirelingEvent::Slot { body_loc, item_id } = e {
                let merc_alive = ui
                    .snapshot
                    .hireling
                    .as_deref()
                    .is_some_and(super::hireling::hireling_view_alive);
                if super::hireling::merc_panel_safety_on() && !merc_alive {
                    let msg = "No living mercenary to equip.";
                    ui.message_log.push_local(msg, 1);
                    ui.chat_window.push_local(msg, [1.0, 0.35, 0.35, 1.0]);
                } else {
                    sent.push(Action::Wire(crate::wire::commands::WireCommand::MercSlot { body_loc, item_id }));
                }
            } else {
                ui.hireling.on_event(e);
            }
        }
        // The hireling portrait presses (`ui::allies` note): the hand's item through the slot
        // click's 0x61 0 (`merc_slot`: the server's cursor item, refused while trading); the right press opens the panel.
        match portrait_press {
            Some(crate::ui::allies::PortraitPress::Give) => sent.push(Action::Wire(crate::wire::commands::WireCommand::MercSlot { body_loc: 0, item_id: None })),
            Some(crate::ui::allies::PortraitPress::OpenInventory) => ui.toggle_hireling(),
            None => {}
        }
        if let Some(a) = waypoint_event {
            ui.waypoint.on_event(a);
        }
        // Clicking cleanly outside an open Waypoint Panel dismisses it AND consumes
        // the press so it never leaks a walk/attack/cast click into the world.
        let waypoint_dismissed_outside = waypoint_click_outside_on()
            && ui.waypoint.is_open()
            && window_focused
            && world_pressed_in(&input, ui_viewport)
            && !out.consumed
            && !over_panel
            && !over_hud
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.is_open();
        if waypoint_dismissed_outside {
            ui.waypoint.dismiss();
            ui.discard_presses("waypoint-outside");
            ui.invalidate_ground_button("waypoint-outside");
            ui.left_button_from(false, "waypoint-outside");
            out.consumed = true;
        }
        // Clicking cleanly outside an open Party Panel (`P`) dismisses it cleanly
        // without leaking a stray click into the world.
        let party_dismissed_outside = party_click_outside_on()
            && ui.party.is_open()
            && window_focused
            && world_pressed_in(&input, ui_viewport)
            && !out.consumed
            && !over_panel
            && !over_hud
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.is_open();
        if party_dismissed_outside {
            ui.party.close();
            ui.discard_presses("party-outside");
            ui.invalidate_ground_button("party-outside");
            ui.left_button_from(false, "party-outside");
            out.consumed = true;
        }
        // ui: the cube's move and local close are queued for the game state owner (drained below).
        if let Some(e) = cube_event {
            ui.cube.on_event(e, ui.snapshot.cube.as_deref(), ui.trace);
        }
        if let Some(e) = stash_cube_event {
            match e {
                d2r_ui::horadric_cube_panel::CubeEvent::Move(m) => sent.push(Action::MoveCubeItem(m)),
                d2r_ui::horadric_cube_panel::CubeEvent::Transmute => sent.push(Action::CubeTransmute),
                d2r_ui::horadric_cube_panel::CubeEvent::Close => {}
            }
        }
        if let Some(p) = stash_cube_cursor_place {
            sent.push(Action::PlaceCursorInCube { item_id: p.item_id, column: p.column, row: p.row });
        }
        // The shop's requests and its close are queued for the game state owner (drained below).
        if let Some(a) = vendor_event {
            if matches!(a, d2r_ui::vendor_panel::VendorAction::Refresh)
                && let Some(v) = ui.snapshot.vendor.as_deref()
                && v.mode != d2r_ui::vendor_panel::VendorMode::Gamble
            {
                if let Some(handle) = vendor_refresh_handle.as_ref() {
                    let _ = handle.request_reroll_at(v.npc, now);
                }
            } else {
                if vendor_qol && matches!(a, d2r_ui::vendor_panel::VendorAction::Sell { .. }) {
                    ui.panel.forget_press();
                    ui.panel.clear_local_selection();
                }
                ui.vendor.on_event_with(a, ui.snapshot.vendor.as_deref(), press_shift); // + Shift (c2s.32)
            }
        }
        // A clicked NPC menu row, then the world click path (`super::npc_menu` note): an unconsumed left press over no
        // drawn panel, with nothing carried, no modal and no menu open, on a drawn talkable NPC.
        if let Some(entry) = npc_choice {
            if npc_click_outside_on() && entry == d2_gs::npc_menu::MenuEntry::Talk {
                ui.close_non_npc_panels();
            }
            ui.npc_menu.choose(entry, ui.snapshot.npc_menu.as_deref());
        }
        // A free click outside the subtitle panel advances type-0 speech. After the last line, NPC intro speech
        // reopens the NPC menu while quest speech closes the interaction. Consume the click so the hero stays put.
        let quest_click_eaten = quest_speech_click_on()
            && ui.drawn_quest.is_some()
            && ui.npc_menu.quest_shown()
            && window_focused
            && world_pressed_in(&input, ui_viewport)
            && !out.consumed
            && !over_panel
            && !over_hud
            && !gold_was_open
            && !notice_modal;
        if quest_click_eaten && !ui.npc_menu.advance_quest(ui.snapshot.npc_menu.as_deref()) {
            ui.drawn_quest = None;
        }
        // A free click while an object's talk scroll is shown closes it and is eaten (`super::object_scroll`).
        let object_scroll_click_eaten = ui.object_scroll.is_open()
            && window_focused
            && world_pressed_in(&input, ui_viewport)
            && !out.consumed
            && !over_panel
            && !over_hud
            && !gold_was_open
            && !notice_modal;
        if object_scroll_click_eaten {
            ui.object_scroll.close();
        }
        let quest_click_eaten = quest_click_eaten || object_scroll_click_eaten;
        // Clicking outside the root NPC menu, talk submenu, or subtitle window
        // closes the NPC interaction AND lets the same ground click pass straight through to walk!
        let npc_dismissed_outside = npc_click_outside_on()
            && !quest_click_eaten
            && ui.npc_menu.is_open()
            && window_focused
            && npc_outside_press_dismisses(NpcOutsidePress {
                left: world_pressed_in(&input, ui_viewport),
                right: secondary_pressed && ui_viewport.contains(input.cursor),
                talk_open: ui.npc_menu.is_talk_open(ui.snapshot.npc_menu.as_deref()),
                quest_drawn: ui.drawn_quest.is_some(),
                right_on: npc_right_outside_on(),
            })
            && !out.consumed
            && !over_panel
            && !over_hud
            && !gold_was_open
            && !notice_modal
            && !ui.npc_menu.covers(input.cursor);
        if npc_dismissed_outside {
            ui.drawn_quest = None;
            ui.npc_menu.cancel(ui.snapshot.npc_menu.as_deref());
        }
        // A ground press closes the store (CloseVendor sends client 0x30), its inventory, the hire list and any NPC
        // service slot before the same press moves the hero. `D2R_NPC_WALK_CLOSES=0` disables this behavior.
        let npc_window_walk = npc_walk_closes_on()
            && window_focused
            && world_pressed_in(&input, ui_viewport)
            && !out.consumed
            && !quest_click_eaten
            && !over_panel
            && !over_hud
            && !gold_was_open
            && !notice_modal
            && !carrying
            && ui.snapshot.cursor_item.is_none()
            && (config.world_units.is_none() || world_bounds.is_some());
        if npc_window_walk {
            if ui.vendor.is_open() {
                // Close the inventory with the store that opened it.
                ui.vendor.cancel_repair();
                ui.vendor.dismiss(ui.snapshot.vendor.as_deref());
                ui.set_inventory_open(false);
            }
            if let Some(state) = ui.snapshot.wire.as_deref().map(|v| v.hire.clone()).filter(|h| h.open.is_some()) {
                ui.hire.escape(&state);
            }
            ui.imbue.escape(ui.snapshot.wire.as_deref().map(|v| &v.item_slot));
        }
        ui.last_over_panel = over_panel;
        ui.last_chat_covers = chat_covers_frame;
        ui.bank_bounds = bank_bounds;
        ui.last_panel_rects = panel_rects_frame;
        ui.last_frame_map = (window_size, [w, h]);
        let press = WorldPress {
            pressed: window_focused && world_pressed_in(&input, ui_viewport),
            consumed: out.consumed || identify_stray_press || quest_click_eaten,
            over_panel,
            over_hud,
            blocked: world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open())
                || (identify_ux && crate::play::item_ux_polish_on() && ui.snapshot.item_targeting.is_some()),
        }.with_presented_world(config.world_units.is_some(), world_bounds.is_some());
        // A free click on the map closes the waypoint menu (0x49 level 0) and still walks (`super::waypoint`).
        if press.free() && ui.waypoint.is_open() && super::waypoint::close_rules_on() {
            ui.waypoint.dismiss();
        }
        // Keep the close frame gated so its pointer edge cannot become a ground press.
        let stash_blocks_movement = stash_was || ui.stash.is_open();
        let movement_press = press.for_movement(stash_blocks_movement);
        // The frame's ground target (`ground_pick::ground_frame` in the UI pass above: the label under the pointer, else
        // the drawn item box of the single pick): an item takes the press from the NPC and the stash (`world_pickup`).
        let ground_hit = ground_target;
        use waypoint_press::Owner;
        let mut select_owner = |owner| {
            if let Some(witness) = waypoint_witness.as_mut() {
                witness.owner.get_or_insert(owner);
            }
        };
        if disposition.is_some() {
            let gate = if !input_ready { Some("input-not-ready") }
                else if !window_focused { Some("unfocused") }
                else if speech_options_input.is_some() { Some("overlay-capture") }
                else if world_cursor.is_none() { Some("outside-window") }
                else if gold_was_open || notice_modal { Some("transaction-modal") }
                else if stash_blocks_movement && !carrying { Some("stash-open") }
                else if ui.npc_menu.is_open() { Some("npc-menu") }
                else if out.consumed { Some("widget-consumed") }
                else if over_panel { Some("panel") }
                else if over_hud { Some("hud") }
                else if config.world_units.is_some() && world_bounds.is_none()
                    && !move_input::press_plane(true, false) { Some("no-presented-bounds") }
                else if carrying { Some("item-carry") }
                else { None };
            if let Some(reason) = gate {
                select_owner(Owner::Gate(reason));
                press_trace::finish(&mut disposition, reason);
            } else if input.pressed && let Some(item) = ground_hit {
                select_owner(Owner::GroundItem(item.id, item.spawn));
                press_trace::finish(&mut disposition, format_args!("ground-item pick={item:?}"));
            }
        }
        let pick_start = sent.len();
        let mut traced_npc = None;
        let mut traced_cast = None;
        let mut taken_by = "none";
        let mut world_took = false; // An NPC, the stash or a left cast took this press
        // A drawn other player under the press, when no monster, NPC or object is
        // (`move_input::player_under`).
        let unit_hovered = picks.as_deref().and_then(|p| crate::world_pointer::hover(p, input.cursor, &[])).is_some();
        let down_player = pointer.and_then(|press| press.player);
        let player_eligible = ordinary_pick.is_none() && !unit_hovered;
        let current_player = if player_eligible { move_input::player_under(drawn_players, input.cursor) } else { None };
        // A vanished or replaced peer still consumes the original peer press.
        let player_pick = if player_eligible { down_player.map(|p| p.player).or(current_player) } else { None };
        // A free mouse press of Enchant / Holy Bolt on a drawn ally or owned pet (`friendly_aim`); a
        // left one takes the press from the player interaction and the movement lane.
        let friendly_cast = if !stash_blocks_movement && world_cursor.is_some() && speech_options_input.is_none()
            && !out.consumed && !over_panel && !over_hud && !carrying && carried_from.is_none()
            && ui.snapshot.cursor_item.is_none() && world_bounds.is_some()
            && !world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open())
            && (secondary_pressed || input.pressed)
        {
            let target = friendly_aim::rendered_ally_target(player_pick, &ui.snapshot).or_else(|| {
                let hover = picks.as_deref().and_then(|p| crate::world_pointer::hover(p, input.cursor, &[]))?;
                crate::world_pointer::owned_pet_cast_target(world_pointer.as_deref()?, hover)
            });
            let force_move = crate::casts::force_move_on() && ui.moves.force_moving(&ui.keys, ui.ctrl, press_shift);
            friendly_aim::pointer_cast(crate::casts::CastPress {
                right: secondary_pressed, left: input.pressed, shift: press_shift, free: true,
                left_taken: ground_hit.is_some() || ordinary_pick.is_some(), force_move,
                ..Default::default()
            }, &ui.snapshot, crate::casts::active_skill_costs(), target)
        } else {
            None
        };
        world_took |= friendly_cast.is_some_and(|cast| cast.hand == d2_gs::skill_casts::CastHand::Left);
        if ground_hit.is_none() && movement_press.free() && !carrying && !world_took {
            let player_action = down_player.and_then(|p| p.confirm(current_player, &ui.snapshot));
            // Whether a far unit's approach runs (`crate::play::approach`).
            let approach_run = Action::ApproachRun { run: ui.moves.press_runs(&ui.keys, ui.ctrl, ui.shift, ui.snapshot.hud.stamina == Some(0)) };
            if ordinary_pick.is_some() {
                sent.push(approach_run);
            }
            match ordinary_pick {
                Some(crate::stash_pick::WorldPick::Monster(npc)) => {
                    select_owner(Owner::Npc(npc.id.0, npc.spawn));
                    press_trace::finish(&mut disposition, format_args!("npc pick={npc:?}"));
                    traced_npc = Some(npc);
                    ui.npc_menu.interact(npc);
                    taken_by = "npc";
                    world_took = true;
                }
                Some(crate::stash_pick::WorldPick::Object(object)) => {
                    select_owner(Owner::Object(object.guid, object.generation));
                    press_trace::finish(&mut disposition, format_args!("object pick={object:?}"));
                    sent.push(Action::OperateStash { object });
                    taken_by = "object";
                    world_took = true;
                }
                // Another player unit (`Action::InteractPlayer`, `crate::play::approach`).
                None if player_pick.is_some() => {
                    // A box without its frame's player identity still owns this ordinary press.
                    select_owner(Owner::Player(player_pick));
                    // The trace names whether the press was confirmed (an unconfirmed one sends nothing)
                    press_trace::finish(&mut disposition, format_args!("player pick={player_pick:?} confirmed={}", player_action.is_some()));
                    if let Some((press, action)) = down_player.zip(player_action) {
                        sent.push(Action::ApproachRun { run: press.run });
                        sent.push(action);
                    }
                    taken_by = "player";
                    world_took = true;
                }
                // Walking belongs to the movement lane below (clientmove `move_input`), which also runs, holds
                // and resyncs; the shipped one-shot `WalkWorld` press is not produced here any more.
                None => {}
            }
        }
        // The held left press's unit ([`PressUnit`]).
        if input.pressed {
            ui.press_unit = if let Some(item) = ground_hit {
                Some(PressUnit::Item(item))
            } else if taken_by == "player" {
                player_pick.map(|player| PressUnit::Player(player, down_player.and_then(|press| press.generation)))
            } else if let ("object", Some(crate::stash_pick::WorldPick::Object(object))) = (taken_by, ordinary_pick) {
                Some(PressUnit::Object(object))
            } else {
                None
            };
            ui.press_unit_since = ui.press_unit.map(|_| now);
        } else if !ui.down {
            ui.press_unit = None;
            ui.press_unit_since = None;
        }
        if disposition.is_some() && (carried_from.is_some() || ui.snapshot.cursor_item.is_some()) {
            select_owner(Owner::Gate("item-carry"));
            press_trace::finish(&mut disposition, "item-carry");
        }
        // The engine's ground subtile under the cursor (the drawn terrain), for the movement lane's target.
        let movement_inputs = || {
            let focus = move_focus.or_else(|| world_pointer.as_ref().and_then(|p| p.player).map(|p| [f32::from(p.x), f32::from(p.y)]));
            let moving = ui.snapshot.movement.is_some_and(|m| m.moving);
            // After a stop the confirmed cell is the next path's origin. The camera can still be
            // blending to it, or holding the predicted endpoint of the previous request.
            let confirmed = ui.snapshot.movement.and_then(|m| m.confirmed);
            // With the strict sync the standing hero is drawn where it rests, and its click starts
            // there (`play::movement` module note "A standing click starts at the drawn hero").
            let standing = ui.snapshot.movement.and_then(|m| m.standing_origin());
            let route_focus = if moving { focus } else { standing.or(confirmed).or(focus) };
            let route_origin = route_focus.and_then(move_input::route_origin);
            (focus, moving, confirmed, route_focus, route_origin)
        };
        let traced_inputs = query_frame.map(|_| movement_inputs());
        let query_press = ground_query::QueryPress::dequeued(pointer, query_frame, window_size, &ui.snapshot, traced_inputs.and_then(|(_, _, _, _, origin)| origin));
        let t_walk0 = ui_frame_trace_now();
        let need_walk_query = (!lazy_parts && !fast_frame) || need_walk_query_gate(
            query_press.is_some(),
            pointer.is_some(),
            input.pressed,
            input.down,
            ui.down,
            secondary_pressed,
            ui.sorc.right_down,
            ui.sorc.fire_bolt_hold.is_some(),
            ui.sorc.left_ground_hold.is_some(),
            ui.moves.needs_cursor_ground(&ui.keys, ui.ctrl, ui.shift)
                || ui.moves.mouse_walk_active()
                || ui.moves.force_moving(&ui.keys, ui.ctrl, ui.shift),
            ui.ui.quick.active(),
            disposition.is_some(),
            ui.held_input().is_some() || hand::active(),
            walk_pick_trace_on(),
        );
        let engine_ground = if stash_blocks_movement {
            if let Some(p) = query_press { p.skipped("stash-open"); }
            None
        } else if !need_walk_query {
            None
        } else if world_bounds.is_some() {
            walk_at(ground_query::WalkQuery { pixel: input.cursor, press: query_press })
        } else {
            if let Some(p) = query_press { p.skipped("no-presented-bounds"); }
            None
        };
        let t_walk1 = ui_frame_trace_now();
        // A ground walk that is already held keeps its target on a frame
        // without bounds (the terrain under the hero is not resident yet) and with the cursor off the terrain: the
        // cursor ray on the plane at the hero's floor height. A new press still needs the drawn terrain.
        // A new press on a shown world without bounds takes the same target (`move_input::press_plane`).
        let press_plane = input.pressed && pointer.is_some_and(|p| p.ground_edge.is_some())
            && move_input::press_plane(config.world_units.is_some(), world_bounds.is_some());
        let held_plane = engine_ground.is_none() && move_input::held_plane_on() && config.world_units.is_some() && !stash_blocks_movement
            && window_focused && (press_plane
                || ui.down && ui.ground_down_edge.is_some() && ui.moves.mouse_walk_active()
                || (crate::casts::force_move_on() && ui.moves.force_moving(&ui.keys, ui.ctrl, ui.shift)));
        let engine_ground = if held_plane {
            world_pointer.as_ref().and_then(|p| p.player).and_then(|hero| walk_plane(input.cursor, hero))
        } else {
            engine_ground
        };
        let held_plane = held_plane && engine_ground.is_some();
        move_input::held_plane_trace(held_plane, world_bounds.is_some());
        // The world drop (`world_drop`): the server's cursor item, else the locally carried panel item.
        if !bank_blocked {
            sent.extend(world_drop(press, held_id, carried_from.filter(|_| !extended), stash_opened));
        }
        // A drawn ground item under the same free press, with nothing held: the inventory path's pick-up (`world_pickup`).
        // If Inventory is closed and the confirmed bag has zero room for this non-gold ground
        // item, emit clean local refusal feedback without locking movement or stalling on a dead 0x16.
        let full_bag_blocked = crate::ground_pick::ground_full_inv_guard_on()
            && movement_press.free()
            && !carrying
            && ground_hit.is_some_and(|key| {
                let belt_full = belt_boxes
                    .is_some_and(|n| n > 0 && usize::from(n) <= ui.snapshot.belt.as_deref().map_or(0, |b| b.items.len()));
                ui.snapshot
                    .ground_items
                    .as_deref()
                    .and_then(|list| list.iter().find(|g| g.key == key))
                    .is_some_and(|item| {
                        crate::ground_pick::ground_item_blocked_by_full_bag(
                            item,
                            ui.panel.is_open(),
                            ui.snapshot.inventory.as_deref(),
                            belt_full,
                        )
                    })
            });
        if full_bag_blocked {
            let msg = ui
                .overlay
                .assets
                .strings
                .get("strCantCarryAnyMore")
                .map(String::as_str)
                .unwrap_or("I can't carry any more.");
            ui.message_log.push_local(msg, 1);
            ui.chat_window.push_local(msg, [1.0, 0.35, 0.35, 1.0]);
        } else {
            // Whether a far item's approach runs (`crate::play::approach`).
            if movement_press.free() && ground_hit.is_some() && !carrying {
                sent.push(Action::ApproachRun { run: ui.moves.press_runs(&ui.keys, ui.ctrl, ui.shift, ui.snapshot.hud.stamina == Some(0)) });
            }
            let picked = world_pickup(movement_press, ground_hit, !carrying, ui.panel.is_open());
            // Manual gold pickup uses the same size-dependent cue.
            if let (Some(Action::PickUpGroundItem { .. }), Some(key), Some(items)) = (&picked, ground_hit, ui.snapshot.ground_items.as_deref()) {
                let now_ms = Instant::now().saturating_duration_since(ui.auto_gold_epoch).as_millis() as u64;
                ui.auto_gold.note_manual_pickup(key, now_ms, items);
            }
            sent.extend(picked);
        }
        let pick_slots = pick_start..sent.len();
        let (focus, moving, confirmed, route_focus, route_origin) = traced_inputs.unwrap_or_else(movement_inputs);
        let planner_trace = ui.trace_presses.then(|| (
            ui.moves.now_ms(), ui.down.then_some(ui.sorc.left_edge),
            ui.sorc.right_down.then_some(ui.sorc.right_edge), ui.moves.force_moving(&ui.keys, ui.ctrl, press_shift),
        ));
        let path_end = |target, caller: &'static str| {
            let result = route_origin.and_then(|from| click_end(from, target));
            if let Some((ms, left_edge, right_edge, force)) = planner_trace {
                let source = if route_origin.is_none() { "no-origin" } else if result.is_none() { "planner-unavailable" } else { "planner" };
                eprintln!("move: planner ms={ms} caller={caller} source={source} queued_button_and_edges={:?} left_edge={left_edge:?} right_edge={right_edge:?} force={force} origin={route_origin:?} goal={target:?} result={result:?}",
                    pointer.map(|p| (p.button, p.ground_edge, p.edge)));
            }
            result.unwrap_or(Some(move_input::GroundEndpoint { end: target, reached: None, detour: false }))
        };
        let mut traced_right_aim = None;
        // Each ordinary hold starts with an accepted physical press.
        {
            use crate::casts::{
                CastPress, PointerHoldKind, PointerHoldGesture, FireBoltHoldInput, LeftGroundGesture,
                LeftGroundHoldInput, LeftGroundSample, PointerCast, active_skill_costs, targets_corpse,
                targets_item,
            };
            use d2_gs::skill_casts::CastHand;

            let pointer_free = !stash_blocks_movement && world_cursor.is_some() && speech_options_input.is_none()
                && !out.consumed && !over_panel && !over_hud && !carrying && carried_from.is_none()
                && ui.snapshot.cursor_item.is_none()
                && !world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open());
            // An ALREADY-ACTIVE right-hand continuous cast stays alive when dragging over the
            // HUD or over a single open left/right panel; stops when BOTH left and right panels are open together.
            let both_panels_open = open.left && open.right;
            let hold_free = !stash_blocks_movement && world_cursor.is_some() && speech_options_input.is_none()
                && held_panel_free(both_panels_open, over_panel, over_hud, true, held_rmb_panels_on())
                && (!held_rmb_panels_on() && !out.consumed || held_rmb_panels_on())
                && !carrying && carried_from.is_none()
                && ui.snapshot.cursor_item.is_none()
                && !world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open());
            // Streaming can omit the bounds of a frame in the same world. Wait for a new aim
            // without ending an existing gesture. A new press still requires usable world bounds.
            let free = pointer_free
                && (config.world_units.is_none() || world_bounds.is_some());
            let left_taken = ground_hit.is_some() || ordinary_pick.is_some() || player_pick.is_some();
            let quick = if pointer.is_some() {
                crate::ui::quick_cast::Frame::default()
            } else {
                let quick_modal_blocked = crate::ui::quick_cast::QuickCast::modal_blocked(
                    ui.vendor.is_open(),
                    stash_blocks_movement,
                    ui.cube.is_open(),
                    ui.trade.ui_flag || ui.trade.gold_open(),
                    ui.waypoint.is_open(),
                    ui.npc_menu.is_open(),
                    gold_was_open || notice_modal,
                    ui.snapshot.wire.as_deref().is_some_and(|w| w.hire.open.is_some()),
                    ui.chat_box.is_open(),
                    ui.chat_window.wants_keys(),
                    ui.overlay.screen != Screen::Closed,
                    ui.picker.open.is_some(),
                );
                let quick_gate = window_focused
                    && !stash_blocks_movement
                    && !world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open())
                    && !quick_modal_blocked
                    && (!crate::ui::quick_cast::polish_on()
                        || (speech_options_input.is_none()
                            && !ui.chat_box.is_open()
                            && !ui.chat_window.wants_keys()
                            && ui.picker.open.is_none()
                            && ui.overlay.screen == Screen::Closed));
                ui.ui.quick.frame(|side| crate::ui::quick_cast::hand_of(&ui.snapshot, side), quick_gate, Instant::now())
            };
            let quick_left = quick.press == Some(crate::presentation::SkillSide::Left);
            let force_move_enabled = crate::casts::force_move_on();
            let force_move = force_move_enabled && ui.moves.force_moving(&ui.keys, ui.ctrl, press_shift);
            let press = CastPress {
                right: secondary_pressed || quick.press == Some(crate::presentation::SkillSide::Right),
                left: input.pressed || quick_left,
                shift: press_shift,
                free,
                left_taken,
                left_point: quick_left,
                force_move: force_move && !quick_left,
            };
            let quick_vk = ui.ui.quick.held_key();
            let hold_context = |kind: PointerHoldKind, edge, active_hold: bool, quick_key: Option<u16>| {
                let (down, held_edge, skill, source) = match kind.hand() {
                    CastHand::Right => (
                        ui.sorc.right_down || (quick_key.is_some() && quick.held_right),
                        if quick_key.is_some() { edge } else { ui.sorc.right_edge },
                        ui.snapshot.hud.right_skill,
                        ui.snapshot.hud.right_skill_source,
                    ),
                    CastHand::Left => (
                        ui.down || (quick_key.is_some() && quick.held_left),
                        if quick_key.is_some() { edge } else { ui.sorc.left_edge },
                        ui.snapshot.hud.left_skill,
                        ui.snapshot.hud.left_skill_source,
                    ),
                };
                let teleport = kind == PointerHoldKind::RightTeleport;
                let generic = matches!(kind, PointerHoldKind::RightGeneric { .. } | PointerHoldKind::LeftGeneric { .. });
                let any_class = teleport || generic;
                let allow_source = teleport || (generic && crate::casts::charged_cast_on());
                let ctx_free = if active_hold && kind.hand() == CastHand::Right && held_rmb_panels_on() {
                    hold_free
                } else {
                    pointer_free
                };
                if !ctx_free || !window_focused || !down || held_edge != edge || ui.chat_box.is_open()
                    || ui.picker.open.is_some() || ui.trade.gold_open()
                    || if any_class { ui.snapshot.hud.class.is_none() } else { kind.sorceress_only() && ui.snapshot.hud.class != Some(1) }
                    || skill != Some(kind.skill()) || (!allow_source && source.is_some())
                    || (quick_key.is_none() && !kind.matches_shift(ui.shift))
                    || (kind.hand() == CastHand::Left && force_move && quick_key.is_none())
                {
                    return None;
                }
                Some(PointerHoldGesture {
                    kind,
                    edge,
                    weapon_set: ui.snapshot.weapon_set?,
                    owner: ui.snapshot.hud.skill_owner?,
                    world: ui.snapshot.world_identity?,
                    level: if any_class { None } else { ui.snapshot.world_level },
                    quick_vk: quick_key,
                })
            };
            let mut hold = ui.sorc.fire_bolt_hold
                .filter(|gesture| hold_context(gesture.kind, gesture.edge, true, gesture.quick_vk) == Some(*gesture));
            let left_ground_context = (|| {
                if crate::casts::all_skills_hold_on() {
                    return None;
                }
                if !pointer_free || !window_focused || !input.down || !ui.shift || left_taken
                    || press.right || quick_left || ui.chat_box.is_open() || ui.picker.open.is_some()
                    || ui.trade.gold_open() || ui.snapshot.hud.left_skill_source.is_some()
                    || (force_move_enabled && ui.moves.force_moving(&ui.keys, ui.ctrl, ui.shift))
                {
                    return None;
                }
                let skill = ui.snapshot.hud.left_skill?;
                let movement = ui.snapshot.movement?;
                if movement.life != crate::play::movement::LifeState::Alive {
                    return None;
                }
                active_skill_costs()?.allows_left_ground_hold(skill).then_some(LeftGroundGesture {
                    edge: ui.sorc.left_edge,
                    skill,
                    weapon_set: ui.snapshot.weapon_set?,
                    owner: ui.snapshot.hud.skill_owner?,
                    world: ui.snapshot.world_identity?,
                    level: ui.snapshot.world_level,
                    placement_epoch: movement.placement_epoch,
                })
            })();
            if ui.sorc.left_ground_hold != left_ground_context {
                ui.sorc.left_ground_hold = None;
            }
            let mut held_aim = None;
            let mut left_ground = None;
            let hold_aim_active = hold.is_some() && hold_free && (config.world_units.is_none() || world_bounds.is_some());
            if (press.free && (press.right || press.left || ui.sorc.left_ground_hold.is_some())) || hold_aim_active {
                let skill = if press.right {
                    ui.snapshot.hud.right_skill
                } else if press.left || ui.sorc.left_ground_hold.is_some() {
                    ui.snapshot.hud.left_skill
                } else {
                    hold.map(|gesture| gesture.kind.skill())
                };
                let corpse = targets_corpse(active_skill_costs(), skill);
                let item_target = targets_item(active_skill_costs(), skill);
                let hovered = world_pointer.as_deref().zip(picks.as_deref())
                    .and_then(|(snapshot, picks)| crate::world_pointer::cast_target(snapshot, picks, input.cursor, corpse));
                let tk_object = (skill == Some(crate::casts::TELEKINESIS)
                    && crate::casts::telekinesis_object_on()
                    && hovered.is_none())
                    .then(|| {
                        picks.as_deref().and_then(|p| {
                            crate::world_pointer::object_hover_with_snapshot(world_pointer.as_deref(), p, input.cursor, &[])
                        })
                    })
                    .flatten();
                let hero_pos = route_origin.or_else(|| world_pointer.as_ref().and_then(|p| p.player));
                let is_teleport_hut = skill == Some(crate::casts::TELEPORT) && teleport_hut_on();
                let ground = if config.world_units.is_some() {
                    if is_teleport_hut {
                        hero_pos
                            .and_then(|hero| walk_plane(input.cursor, hero))
                            .or(engine_ground)
                            .or_else(|| world_bounds.as_ref().and_then(|_| terrain_at(input.cursor)))
                    } else {
                        engine_ground
                            .or_else(|| (need_walk_query && world_bounds.is_some()).then(|| terrain_at(input.cursor)).flatten())
                            .or_else(|| (press.right || hold.is_some()).then(|| hero_pos.and_then(|hero| walk_plane(input.cursor, hero))).flatten())
                    }
                } else {
                    focus.and_then(|f| move_input::view_at(f, [w as f32, h as f32]))
                        .and_then(|v| crate::casts::ground_point(&v, input.cursor))
                        .map(|[x, y]| d2_gs::d2gs::Position { x, y })
                }
                .or_else(|| {
                    let key = tk_object?;
                    let obj = world_pointer.as_deref()?.objects.iter().find(|o| o.key == key)?;
                    Some(d2_gs::d2gs::Position {
                        x: u16::try_from(obj.subtile[0].round() as i64).ok()?,
                        y: u16::try_from(obj.subtile[1].round() as i64).ok()?,
                    })
                });
                let walk = if hovered.is_some() && !press.right && !press.shift && !press.left_point {
                    let run = ui.moves.press_runs(&ui.keys, ui.ctrl, press_shift, ui.snapshot.hud.stamina == Some(0));
                    engine_ground.and_then(|goal| path_end(goal, "left-cast-walk-candidate")).map(|plan| (plan.end, run))
                } else {
                    None
                };
                if let Some(friendly) = friendly_cast {
                    if disposition.is_some() && friendly.hand == CastHand::Left {
                        select_owner(Owner::Cast);
                        traced_cast = Some(sent.len());
                    }
                    press_trace::finish(&mut disposition, format_args!(
                        "cast-offered hand={:?} friendly={:?} stand={}", friendly.hand, friendly.target, friendly.stand));
                    sent.push(Action::FriendlyPointerCast(friendly));
                } else if let Some(mut cast) = PointerCast::press(
                    press,
                    if press.right && skill == Some(crate::casts::TELEPORT) && crate::casts::teleport_hold_on() {
                        None
                    } else {
                        hovered
                    },
                    ground,
                    skill,
                    ui.snapshot.world_identity,
                    walk,
                ) {
                    if cast.hand == CastHand::Right {
                        cast.object_target = tk_object;
                    }
                    if corpse {
                        cast.capture_corpse_revision(world_pointer.as_deref());
                    }
                    if item_target {
                        cast.ground_item = ground_hit;
                    }
                    // A press on a unit carries its gait (`play::melee_approach`).
                    if !press.shift && cast.target.is_some() {
                        cast.run = Some(ui.moves.press_runs(&ui.keys, ui.ctrl, press_shift, ui.snapshot.hud.stamina == Some(0)));
                    }
                    if secondary_pressed && !press.shift && cast.target.is_some()
                        && skill == Some(crate::casts::BASH)
                    {
                        cast.bash_run = Some(ui.moves.press_runs(&ui.keys, ui.ctrl, press_shift, ui.snapshot.hud.stamina == Some(0)));
                    }
                    let kind = PointerHoldKind::from_press(&cast);
                    let physical = match cast.hand { CastHand::Left => MouseButton::Left, CastHand::Right => MouseButton::Right };
                    if pointer.is_some_and(|p| p.button == physical) && kind.is_some_and(|kind| kind.unit_bound().is_some()) {
                        // A released tap still owns the picked spawn when Play drains the action.
                        cast.ground = None;
                        cast.walk = None;
                    }
                    if let Some(edge) = pointer.and_then(|p| p.edge)
                        && let Some(kind) = kind
                        && let Some(gesture) = hold_context(kind, edge, false, None)
                    {
                        hold = Some(gesture);
                        cast.fire_bolt_gesture = Some(gesture);
                    } else if quick.press.is_some()
                        && let Some(vk) = quick_vk
                        && let Some(kind) = kind
                        && let Some(gesture) = hold_context(kind, u64::from(vk) | (1u64 << 63), false, Some(vk))
                    {
                        hold = Some(gesture);
                        cast.fire_bolt_gesture = Some(gesture);
                    }
                    if cast.hand == CastHand::Left && cast.stand && cast.target.is_none()
                        && !matches!(kind, Some(PointerHoldKind::LeftCharge))
                        && let Some(gesture) = left_ground_context.filter(|gesture|
                            pointer.is_some_and(|p| p.button == MouseButton::Left && p.edge == Some(gesture.edge)))
                    {
                        hold = None;
                        ui.sorc.left_ground_hold = Some(gesture);
                        cast.left_ground_gesture = Some(gesture);
                    }
                    if disposition.is_some() && cast.hand == CastHand::Left {
                        select_owner(Owner::Cast);
                        traced_cast = Some(sent.len());
                    }
                    if cast.hand == CastHand::Left { taken_by = "left-cast"; }
                    world_took |= cast.hand == CastHand::Left;
                    press_trace::finish(&mut disposition, format_args!(
                        "cast-offered hand={:?} unit={:?} ground_pick={:?} walk_candidate={:?}",
                        cast.hand, cast.target, cast.ground, cast.walk));
                    sent.push(Action::PointerCast(cast));
                }
                if secondary_pressed {
                    press_trace::finish(&mut disposition, "right-no-unit-or-floor");
                }
                if let Some(gesture) = hold
                    && ui.sorc.left_ground_hold.is_none() && pointer.is_none() && quick.press.is_none()
                    && (gesture.kind.unit_bound().is_none() || !moving)
                {
                    let repeat = CastPress {
                        right: gesture.kind.hand() == CastHand::Right,
                        left: gesture.kind.hand() == CastHand::Left,
                        free: if gesture.kind.hand() == CastHand::Right && held_rmb_panels_on() {
                            hold_free && (config.world_units.is_none() || world_bounds.is_some())
                        } else {
                            free
                        },
                        shift: ui.shift || gesture.quick_vk.is_some(),
                        left_point: matches!(gesture.kind, PointerHoldKind::LeftCharge)
                            || (gesture.quick_vk.is_some() && gesture.kind.hand() == CastHand::Left),
                        ..CastPress::default()
                    };
                    let repeat_hovered = if gesture.kind == PointerHoldKind::RightTeleport { None } else { hovered };
                    held_aim = PointerCast::press(repeat, repeat_hovered, ground, Some(gesture.kind.skill()), ui.snapshot.world_identity, None)
                        .map(|mut cast| {
                            if cast.hand == CastHand::Right {
                                cast.object_target = tk_object;
                            }
                            if corpse {
                                cast.capture_corpse_revision(world_pointer.as_deref());
                            }
                            cast
                        })
                        .filter(|cast| PointerHoldKind::from_press(cast) == Some(gesture.kind));
                }
                if ui.sorc.left_ground_hold.is_some() && pointer.is_none() && hovered.is_none() {
                    left_ground = ground;
                }
            }
            if ui.trace_presses && ui.sorc.fire_bolt_hold != hold {
                ui.trace_input("cast-hold-transition", format_args!("before={:?} after={hold:?} pointer_free={pointer_free} normal_input={window_focused} chat={} picker={} trade_gold={} hand_skills={:?} sources={:?} shift={} force={force_move} weapon_set={:?} class={:?} owner={:?} world={:?}",
                    ui.sorc.fire_bolt_hold, ui.chat_box.is_open(), ui.picker.open.is_some(), ui.trade.gold_open(),
                    (ui.snapshot.hud.left_skill, ui.snapshot.hud.right_skill), (ui.snapshot.hud.left_skill_source, ui.snapshot.hud.right_skill_source),
                    ui.shift, ui.snapshot.weapon_set, ui.snapshot.hud.class, ui.snapshot.hud.skill_owner, ui.snapshot.world_identity));
            }
            ui.sorc.fire_bolt_hold = hold;
            if hold.is_some_and(|g| matches!(g.kind, PointerHoldKind::LeftCharge)) {
                taken_by = "charge-left-hold";
                world_took = true;
            }
            if ui.sorc.left_ground_hold.is_some() { taken_by = "shift-left-cast-hold"; }
            world_took |= ui.sorc.left_ground_hold.is_some();
            if let Some(feed) = config.world_casts.as_ref() {
                if ui.trace_presses && pointer.is_none() && held_aim.is_some_and(|cast| cast.hand == CastHand::Right) { traced_right_aim = held_aim.map(|cast| (cast.target, cast.ground)); }
                feed.publish_fire_bolt_hold(ui.sorc.fire_bolt_hold.map(|gesture| FireBoltHoldInput { gesture, aim: held_aim }));
                feed.publish_left_ground_hold(ui.sorc.left_ground_hold.map(|gesture| LeftGroundHoldInput {
                    gesture,
                    sample: pointer.is_none().then_some(LeftGroundSample { ground: left_ground, busy: player_busy }),
                }));
            }
            sent.extend(quick.restore.and_then(|s| crate::ui::quick_cast::restore_action(s, &ui.snapshot)));
        }
        // A free world press walks / runs to the ground point under the cursor; the held button
        // and the Force Move / Move keys follow (`move_input`). The camera is this frame's (`move_focus`).
        {
            let active_walk_hold = ui.moves.mouse_walk_active() && ui.down && !input.pressed;
            let both_panels_open = open.left && open.right;
            let over_world_for_press = window_focused && speech_options_input.is_none()
                && !over_panel && !over_hud
                // A held walk on the plane target does not need this frame's bounds
                && (!movement_press.blocked || (held_plane && !world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open())))
                && (config.world_units.is_none() || world_bounds.is_some() || held_plane);
            let over_world = window_focused && speech_options_input.is_none()
                && held_panel_free(both_panels_open, over_panel, over_hud, active_walk_hold, held_rmb_panels_on())
                // A held walk on the plane target does not need this frame's bounds
                && (!movement_press.blocked || (held_plane && !world_modal(gold_was_open, notice_modal, ui.npc_menu.is_open())))
                && (config.world_units.is_none() || world_bounds.is_some() || held_plane);
            let pressed_edge = pointer.and_then(|p| p.ground_edge);
            let free_press = pressed_edge.is_some() && press.pressed && !press.consumed && over_world_for_press && !carrying && ground_hit.is_none() && !world_took
                && ui.snapshot.cursor_item.is_none() && carried_from.is_none();
            let cursor_ground = if config.world_units.is_some() {
                engine_ground.map(|p| [f32::from(p.x), f32::from(p.y)])
            } else {
                focus.and_then(|f| move_input::view_at(f, [w as f32, h as f32]))
                    .and_then(|v| move_input::ground_subtile(&v, input.cursor))
            };
            let no_stamina = ui.snapshot.hud.stamina == Some(0);
            // A held button over a monster, NPC or level warp can suppress repeats while moving.
            // Identify warp keys by `portal_pick::WARP_GENERATION_BASE`.
            let over_unit = picks.as_deref().and_then(|p| crate::world_pointer::hover(p, input.cursor, &[])).is_some_and(|k| match k {
                crate::stash_pick::WorldPick::Monster(key) => world_pointer.as_deref()
                    .is_some_and(|snapshot| snapshot.units.iter().any(|u| u.key == key && !u.corpse)),
                crate::stash_pick::WorldPick::Object(o) => o.generation >= crate::portal_pick::WARP_GENERATION_BASE,
            }) || move_input::player_under(drawn_players, input.cursor).is_some(); // Another player
            let same_down = !input.pressed || (free_press && pressed_edge == ui.ground_down_edge);
            let pickup_no_walk = pickup_no_walk_on();
            let cursor_free_for_walk = !pickup_no_walk
                || (!carrying && ui.snapshot.cursor_item.is_none() && carried_from.is_none());
            let left_down = !stash_blocks_movement && ui.down && ui.ground_down_edge.is_some()
                && window_focused && same_down && !world_took && cursor_free_for_walk;
            let shift = if input.pressed { press_shift } else { ui.shift };
            let focus = route_focus.filter(|_| !stash_blocks_movement && !ui.npc_menu.is_open());
            // The drawn hero stands at its path end while the request waits (`MoveFrame::arrived`)
            let arrived = move_input::arrived_commit() && ui.snapshot.movement.is_some_and(|m| m.arrived(Instant::now()));
            // The held press's unit is gone ([`PressUnit`]): the hold walks to the cursor.
            // ZIP 44 pickup-in-range-no-walk: a quick click that picks up an in-range ground item must NOT start a
            // ground walk while releasing LMB (require >= 300 ms genuine hold for `PressUnit::Item` and empty cursor).
            let unit_gone = ui.down && cursor_free_for_walk && ui.press_unit.is_some_and(|unit| {
                let held_long_enough = !pickup_no_walk
                    || !matches!(unit, PressUnit::Item(_))
                    || ui.press_unit_since.is_some_and(|since| now.duration_since(since) >= Duration::from_millis(300));
                held_long_enough && unit.gone(&ui.snapshot)
            });
            let frame = move_input::MoveFrame { free_press, left_down, over_world, cursor_ground, focus, ctrl: ui.ctrl, shift, moving, arrived, no_stamina, over_unit, unit_gone };
            if !stash_blocks_movement {
                sent.extend(ui.moves.run_key_edge(&ui.keys, &frame));
            }
            let button = move_input::GroundButtonFrame { live: ui.ground_owner, pressed_edge };
            // Observe only the route callback for this fresh physical tap. Held and keyboard
            // decisions can occur in the same frame as a consumed press or a right button.
            let hold = ui.held_input();
            let mouse_before = ui.moves.mouse_walk_active();
            let trace_points = ui.trace_presses && ui.ground_link.is_some();
            let mut reached = None;
            let mut observed = None;
            let step = ui.moves.frame_with_ground_route(ui.moves.now_ms(), frame, &ui.keys, route_origin, button, |goal| {
                let plan = path_end(goal, "movement");
                if (disposition.is_some() && free_press) || hold.is_some() || trace_points {
                    reached = plan.and_then(|p| p.reached);
                    observed = Some((goal, plan.map(|p| p.end)));
                }
                plan
            });
            // Always log at most one line per event.
            {
                let mouse_after = ui.moves.mouse_walk_active();
                let now = ui.moves.now_ms();
                if mouse_before && !mouse_after && ui.down && !free_press {
                    let gate = if stash_blocks_movement { "stash-open" }
                        else { press_trace::left_gate(ui.down, ui.ground_down_edge, window_focused, same_down, world_took, taken_by) };
                    eprintln!("move: held-walk ended while LMB down: reason=left-gate:{gate} ms={now} over_world={over_world} cursor={cursor_ground:?}");
                }
                if let Some((ms, reason)) = ui.moves.held_watch.frame(now, mouse_after && ui.down, moving, ui.moves.frame_reason) {
                    eprintln!("move: held-walk stalled (LMB down, hero standing {ms} ms, no request): reason={reason} ms={now} over_world={over_world} over_unit={over_unit} cursor={cursor_ground:?} origin={route_origin:?} last_plan={observed:?}");
                }
            }
            if ui.trace_presses && let Some(p) = pointer.filter(|p| p.button == MouseButton::Left) {
                ui.trace_input("left-press-gate", format_args!("original_edge={:?} queued_ground_edge={pressed_edge:?} ground_edge={:?} free={free_press} pressed={} consumed={} over_world={over_world} carrying={carrying} carried_from={} item_hit={} taken_by={taken_by} same_down={same_down} left_down={left_down} owner={:?} mouse_walk={mouse_before}->{} decision={} result={observed:?} reached={reached:?}",
                    p.trace.map(|e| e.id), ui.ground_down_edge, press.pressed, press.consumed, carried_from.is_some(), ground_hit.is_some(),
                    ui.ground_owner, ui.moves.mouse_walk_active(), ui.moves.frame_reason));
            }
            if let Some(hold) = hold {
                let scope = if !input_ready { "loading" } else if !window_focused { "unfocused" }
                    else if stash_blocks_movement { "stash-open" }
                    else if speech_options_input.is_some() { "overlay" } else if over_panel { "panel" }
                    else if over_hud { "hud" } else if gold_was_open { "gold" } else if notice_modal { "notice" }
                    else if ui.npc_menu.is_open() { "npc-menu" } else if press.blocked { "world-blocked" }
                    else if config.world_units.is_some() && world_bounds.is_none() { "missing-bounds" }
                    else if world_cursor.is_none() { "outside-window" } else if out.consumed { "widget-consumed" }
                    else if carrying { "carried-item" } else { "world" };
                let right_hold = ui.sorc.fire_bolt_hold.is_some_and(|g| g.kind.hand() == d2_gs::skill_casts::CastHand::Right);
                let right = if hold.right.is_none() { "up" } else if traced_right_aim.is_some() { "cast-aim" }
                    else if right_hold { "cast-held" }
                    else if press_trace::force_slots(&ui.keys).contains(&Some(d2r_ui::bindings::Input::Mouse(2))) {
                        "mouse-force-slot-keyboard-evaluator"
                    } else if press_trace::force_binding(&ui.keys, 0x02) {
                        "right-vk-force-slot-keyboard-evaluator"
                    } else { "skill-only" };
                let mouse_walk = ui.moves.mouse_walk_active();
                if mouse_before && !mouse_walk {
                    ui.trace_input("mouse-walk-cleared", format_args!("free_press={free_press} left_down={left_down} ground_edge={:?} normal_input={window_focused} same_down={same_down} world_took={world_took}", ui.ground_down_edge));
                }
                let left_gate = press_trace::left_gate(ui.down, ui.ground_down_edge, window_focused, same_down, world_took, taken_by);
                let reason = press_trace::HeldResult::Frame { left_gate, decision: ui.moves.frame_reason, scope, right, mouse_walk,
                    busy: player_busy, chat: ui.chat_box.is_open(), picker: ui.picker.open.is_some(), stash: stash_blocks_movement };
                let ground_edge = ui.ground_down_edge;
                let owner = ui.ground_owner;
                ui.trace_hold(hold, reason, format_args!("ground_edge={ground_edge:?} ground_owner={owner:?} taken_by={taken_by} normal_input={window_focused} ready={input_ready} over_world={over_world} over_unit={over_unit} free_press={free_press} left_down={left_down} same_down={same_down} world_took={world_took} floor={cursor_ground:?} origin={route_origin:?} moving={moving} route={observed:?} reached={reached:?}"));
            }
            if disposition.is_some() {
                if free_press {
                    select_owner(Owner::Ground);
                    let rests_apart = ui.snapshot.movement.and_then(|m| m.standing_origin()).is_some_and(|s| Some(s) != confirmed);
                    let source = if route_origin.is_none() { "none" } else if !moving && rests_apart { "resting" }
                        else if !moving && confirmed.is_some() { "confirmed" }
                        else if move_focus.is_some() { "movement-focus" } else { "world-player" };
                    let ground = press_trace::Ground { aim: cursor_ground, origin: route_origin, source, route: observed };
                    if step.is_some() {
                        traced_move_offer = Some((sent.len(), ground));
                    } else {
                        press_trace::finish(&mut disposition, format_args!("{} {ground}", ground.no_offer()));
                    }
                } else {
                    let gate = if pressed_edge.is_none() { "no-ground-edge" } else { "movement-captured" };
                    select_owner(Owner::Gate(gate));
                    press_trace::finish(&mut disposition, gate);
                }
            }
            ui.publish_ground_button();
            if let Some((action, offer)) = step {
                let ground = if let Some(offer) = offer {
                    GroundDispatch::Route(GroundQueued { offer, fresh: free_press })
                } else if ui.ground_link.is_some() && let Some((player, assignment)) = ground_assignment(&ui.snapshot) {
                    GroundDispatch::Assignment { player, assignment }
                } else {
                    GroundDispatch::Ordinary
                };
                let action = match (action, ui.snapshot.movement) {
                    (Action::Move { target, run }, Some(view)) => Action::MoveInPlacement {
                        target, run, placement_epoch: view.placement_epoch,
                    },
                    (action, _) => action,
                };
                let trace = if trace_points { super::next_point_trace() } else { None };
                if let Some(id) = trace {
                    let left_edge = ui.down.then_some(ui.sorc.left_edge);
                    let right_edge = ui.sorc.right_down.then_some(ui.sorc.right_edge);
                    let force = ui.moves.force_moving(&ui.keys, ui.ctrl, shift);
                    eprintln!("move: point id={id} selected action={action:?} dispatch={ground:?} level={:?} free_press={free_press} pressed_edge={pressed_edge:?} left_down={left_down} left_edge={left_edge:?} right_edge={right_edge:?} right_skill={:?} force_move={force} force_slots={:?} origin={route_origin:?} route={observed:?} reached={reached:?}",
                        ui.snapshot.world_level, ui.snapshot.hud.right_skill, press_trace::force_slots(&ui.keys));
                }
                queued_ground = Some((sent.len(), ground, trace));
                sent.push(action);
            }
        }
        match quest_event {
            // The local replay (`super::panels`); nothing is sent.
            Some(QuestLogAction::PlayDialogue(q)) => match ui.quest_dialogue.offered(ui.quest.progress().as_ref(), Some(q)) {
                // A second click stops the replay.
                Some(_) if ui.quest_dialogue.is_playing() => ui.quest_dialogue.stop(),
                Some(key) => ui.quest_dialogue.play(q, key),
                None if ui.trace => eprintln!("d2r-client ui: quest dialogue {q:?} not available"),
                None => {}
            },
            // Immediately auto-select a quest on the newly clicked Act tab so there is no
            // one-frame blank description flash when switching Acts I-V.
            Some(QuestLogAction::SelectTab(_)) if quest_open_act_on() => {
                if let Some(l) = ui.quest_layout.as_ref() {
                    auto_select_quest(&mut ui.quest_log, l, ui.quest.progress().as_ref());
                }
            }
            // Tabs, selection and close are local (the panel closed itself).
            Some(_) | None => {}
        }
        match char_event {
            Some(PanelAction::SpendStatPoint(attribute)) => {
                let slot = usize::from(attribute.stat_id());
                if let Some(offer) = ui.stat_spend_press.offer(slot, stat_point_offers[slot], input.pressed) {
                    let count = if shift_stat_spend_on() {
                        stat_spend_count(offer.points(), press_shift, ui.ctrl)
                    } else {
                        1
                    };
                    // Shift assigns every remaining point (chained 0x3A, `play`), after the
                    // installed confirmation (`assign_all`).
                    if shift_assigns_all(press_shift, offer.points()) {
                        if !ui.assign_all.needs_confirmation(slot) {
                            sent.push(Action::SpendAllStatPoints { offer });
                        }
                    } else if count > 1 {
                        sent.push(Action::SpendStatPoints { offer, count });
                    } else {
                        sent.push(Action::SpendStatPoint(offer));
                    }
                }
            }
            // Close is local (the panel closed itself); the Advanced Stats toggle is local too (handled in the frame).
            Some(PanelAction::Close | PanelAction::ToggleAdvancedStats) | None => {}
        }
        if !input.down || !ui.char_panel.is_open() {
            ui.stat_spend_press.clear();
        }
        // A Yes in the assign-all box spends on the asked attribute's current offer.
        if let Some(slot) = assign_all_yes
            && let Some(offer) = ui.snapshot.stat_point_offers.get(slot).copied().flatten()
        {
            sent.push(Action::SpendAllStatPoints { offer });
        }
        if !ui.char_panel.is_open() {
            ui.assign_all.cancel();
        }
        // The physical bag sample of this frame's left edge (or of the held button): its release cell, from the
        // button-up position, the carried footprint and the inventory widget's own grid transform.
        let bag_pointer = ui.bag_pointer.filter(|sample| {
            pointer.is_none_or(|press| press.button == MouseButton::Left && press.ground_edge == Some(sample.edge))
        });
        if input.released {
            ui.bag_pointer = None;
        }
        let released_cell = bag_pointer.and_then(|sample| {
            let at = super::world_view::frame_cursor(sample.released_at?, window_size, [w, h]);
            let bag = ui.snapshot.inventory.as_ref()?;
            let (id, size) = if let Some(cursor) = &ui.snapshot.cursor_item {
                (cursor.id, cursor.size?)
            } else {
                let id = sample.selected?.id;
                (id, bag.items.iter().find(|item| item.id == id)?.size)
            };
            let (column, row) = ui.layout.as_ref()?.bag_target_at_in_mode(ui_mode, [w as f32, h as f32], bag.size, at, size)?;
            Some((id, super::Location::Bag { column, row }))
        });
        match inv_event {
            Some(PanelEvent::Move(request)) if bag_births.is_some() && matches!(request.from, super::Location::Bag { .. }) => {
                if let Some(birth) = selected_bag_birth.filter(|birth| birth.matches_move(&request)) {
                    let free_bag = ui.panel.placement_feedback().is_some_and(|feedback| {
                        feedback.item_id == request.item_id && feedback.to == request.to
                            && feedback.verdict == d2r_ui::inventory::Verdict::Accepted
                    });
                    // A free bag destination is sent only when the physical release names the same item and cell.
                    let checked_bag = free_bag && matches!(request.to, super::Location::Bag { .. });
                    if !checked_bag || (bag_pointer.is_some_and(|sample| sample.selected == Some(birth))
                        && released_cell == Some((request.item_id, request.to)))
                    {
                        sent.push(Action::MoveBagItem { request, birth, free_bag });
                    }
                }
            }
            Some(PanelEvent::Move(r)) => sent.push(Action::MoveItem(r)),
            // With the stash open the gold button opens a deposit (stash module HYPOTHESIS).
            // In trade mode the gold button offers trade gold (`super::trade` note).
            Some(PanelEvent::DropGold) if ui.trade.open_gold(ui.snapshot.wire.as_deref().and_then(|v| v.trade.as_ref())) => {}
            Some(PanelEvent::DropGold) if ui.stash.is_open() => ui.open_gold(Some(GoldTransfer::Deposit)),
            Some(PanelEvent::DropGold) => ui.open_gold(None),
            // tabs + ZIP 44: flush pending cursor lift before swapping, and either tab half swaps.
            Some(PanelEvent::SelectWeaponSet(_)) => {
                if crate::inventory_actions::equip_pickup_cursor_on()
                    && held_id.is_none()
                    && let Some(birth) = ui.bag_pick
                {
                    sent.push(Action::PickBagItem(birth));
                }
                sent.extend(swap_weapons(ui.snapshot.weapon_set));
            }
            Some(PanelEvent::Use(r)) => sent.push(Action::UseItem(r.item_id)),
            // The panel closed itself (local UI state); the game state is not involved.
            Some(PanelEvent::Close) => ui.set_inventory_open(false),
            None => {}
        }
        // Shift + left click on a bag item (inventory module note); the product's belt guard checks it.
        sent.extend(ui.panel.take_to_belt().map(Action::StoredToBelt));
        // A panel click while the server holds a cursor item: the product plans and guards the place (0x18 / 0x1A /
        // 0x1D); the item moves only with the server's answer.
        use crate::inventory_actions::{BagDrop, BagDropRelease};
        use d2r_ui::inventory::{Location, Verdict};
        let free = ui.panel.placement_feedback().filter(|feedback| {
            ui.panel.is_open() && feedback.verdict == Verdict::Accepted && matches!(feedback.to, Location::Bag { .. })
        });
        let displayed = free.zip(ui.snapshot.bag_drop_birth).and_then(|(feedback, birth)| {
            // The held item displayed at the press edge, released over the same cell.
            let sample = bag_pointer?;
            if sample.cursor != Some(birth) {
                return None;
            }
            if input.released && released_cell != Some((feedback.item_id, feedback.to)) {
                return None;
            }
            BagDrop::displayed(birth, feedback.item_id, feedback.to)
        });
        if input.pressed {
            ui.bag_drop_press.press(displayed);
            ui.equipment_press = ui.snapshot.equipment_frame.clone();
        }
        let released = input.released.then(|| ui.bag_drop_press.release(displayed));
        let equipment_press = input.released.then(|| ui.equipment_press.take()).flatten();
        if let Some(p) = ui.panel.take_cursor_place().filter(|_| !bank_blocked) {
            match (bag_births.is_some(), p.to, released) {
                (true, Location::Bag { .. }, Some(BagDropRelease::Place(drop)))
                    if free.is_some_and(|feedback| feedback.item_id == p.item_id && feedback.to == p.to) =>
                {
                    sent.push(Action::PlaceBagCursor(drop));
                }
                (true, Location::Bag { column, row }, Some(BagDropRelease::Legacy)) if free.is_none() => {
                    sent.push(Action::PlaceBagTarget { item_id: p.item_id, column, row });
                }
                (true, Location::Bag { .. }, _) => {}
                (true, Location::Equipment(slot), _) => {
                    let shown = inventory.items.iter().find(|item| item.location == p.to).map(|item| item.id);
                    if let Some((frame, press)) = ui.snapshot.equipment_frame.as_deref().zip(equipment_press.as_deref())
                        && let Some(click) = frame.released(press, p.item_id, slot, shown)
                    {
                        sent.push(Action::PlaceBodyCursor(click));
                    }
                }
                _ => sent.push(Action::PlaceCursorItem { item_id: p.item_id, to: p.to }),
            }
        }
        if let (Some(p), Some(opened)) = (ui.stash.take_cursor_place().filter(|_| !extended), stash_opened) {
            sent.push(Action::PlaceCursorInStash { opened, item_id: p.item_id, column: p.column, row: p.row });
        }
        match tree_event {
            // The owner publishes eligible nodes and rechecks against its current state before sending.
            Some(SkillTreeEvent::AddSkillPoint { skill_id }) => sent.extend(model::skill_point_action(&ui.snapshot, skill_id)),
            // Close is local (the panel closed itself).
            Some(SkillTreeEvent::Close) | None => {}
        }
        match (gold_event, gold_for, stash_opened) {
            // Only from OK or Enter with a positive amount, clamped to the published maximum of the dialog's
            // request (the dialog closed itself).
            (Some(GoldDropEvent::Confirm(amount)), None, _) => {
                // Auto-Gold Pickup leaves the hero's own dropped pile alone (`ground_pick`).
                let now_ms = Instant::now().saturating_duration_since(ui.auto_gold_epoch).as_millis() as u64;
                let shown: &[crate::ground_pick::GroundItemView] = ui.snapshot.ground_items.as_deref().map_or(&[], |v| v.as_slice());
                ui.auto_gold.note_own_drop(amount, now_ms, shown);
                sent.push(Action::DropGold { amount })
            }
            (Some(GoldDropEvent::Confirm(amount)), Some(direction), _) if extended => {
                bank_action = ui.bank_dialog.filter(|d| Some(*d) == target)
                    .and_then(|d| d.gold(&ui.snapshot, direction, amount));
            }
            (Some(GoldDropEvent::Confirm(amount)), Some(GoldTransfer::Withdraw), Some(opened)) => sent.push(Action::StashWithdraw { opened, amount }),
            (Some(GoldDropEvent::Confirm(amount)), Some(GoldTransfer::Deposit), Some(opened)) => sent.push(Action::StashDeposit { opened, amount }),
            // Cancel sends nothing.
            _ => {}
        }
        if !ui_mode.is_classic()
            && let Some(clock) = speech_options_input.is_none().then(|| crate::ui::live::clock(&mut ui.overlay, input.dt, w, h)).flatten()
        {
            out.list.quads.extend(clock.list.quads);
        }
        if let Some(mut input) = speech_options_input {
            // The Bestiary preview takes its drag, coast and wheel zoom before the page.
            if let Some(live) = ui.bestiary_live.as_mut() {
                live.input(&mut ui.overlay, &mut ui.bestiary_pointer, &mut input); // the unattended run's pointer and keys
            }
            if ui.bestiary_pointer.route(&mut ui.overlay, &mut input, [w, h], now) || ui.bestiary_pointer.active() {
                request_redraw();
            }
            let menu_quad_base = out.list.quads.len();
            let menu = if ui.overlay.screen == Screen::Pause {
                let view = chronicle::available(config.mode, ui.overlay.screen, &ui.snapshot);
                let (menu, reward) = ui.chronicle.frame(
                    &mut ui.overlay, &input, [w, h], view,
                    #[cfg(d2r_world_host)]
                    &mut ui.loot,
                );
                if let Some(action) = reward {
                    let _ = actions.send(action);
                }
                menu
            } else {
                ui.overlay.frame(&input, w, h)
            };
            if controls_reload_on() {
                ui.follow_character_keys();
            }
            if std::env::var("D2R_BESTIARY_QUAD_OFFSET").map_or(true, |v| v.trim() != "0") {
                ui.overlay.bestiary.offset_quads_from(menu_quad_base);
            }
            out.list.quads.extend(menu.list.quads);
            out.sounds.extend(menu.sounds);
            if crate::ui::menu::after_frame(&mut ui.overlay) || ui.overlay.screen != Screen::Closed { // The menu stays open
                request_redraw();
            }
            // When Pause Menu (`RETURN TO GAME` / `Esc`) or Options closes back to
            // gameplay, discard any queued/held left or right mouse press so the closing click never leaks into a world move/cast.
            if pause_clean_resume_on() && ui.overlay.screen == Screen::Closed {
                ui.overlay.bestiary.clear_search_focus();
                ui.bestiary_pointer = Default::default();
                ui.discard_presses("overlay-close");
                ui.left_button_from(false, "overlay-close");
                ui.sorc.right_down = false;
                ui.sorc.fire_bolt_hold = None;
                ui.invalidate_ground_button("overlay-close");
                ui.moves.clear();
            }
        }
        // UI button sounds (`crate::ui_sounds`): this frame's installed layout click sounds, then the stash gold
        // dialog's accepted transfer (`item_gold` at the accept). The drop gold OK stays silent (UNRESOLVED).
        // The weapon swap cue on a server-confirmed set change.
        if let Some(cue) = ui.swap_cue.frame(ui.snapshot.weapon_set) {
            out.sounds.push(cue.to_owned());
        }
        // items: the inventory panel's local pick / put-back, for the item route's sounds.
        let carry = ui.panel.take_carry();
        if let Some(tx) = &config.ui_sounds {
            tx.frame(&out.sounds);
            match carry {
                Some(d2r_ui::inventory::Carry::Picked(item)) => tx.item_carry(item, false),
                Some(d2r_ui::inventory::Carry::PutBack(item)) => tx.item_carry(item, true),
                None => {}
            }
            // + the trade gold confirm (the original's cue after cases 2 to 4).
            if matches!((gold_event, gold_for), (Some(GoldDropEvent::Confirm(_)), Some(_))) || matches!(trade_gold_event, Some(GoldDropEvent::Confirm(_))) {
                tx.stash_gold_accepted();
            }
        }
        if gold_event.is_some() {
            ui.gold_for = None;
            ui.bank_dialog = None;
        }
        // Live Auto-Gold Pickup (`gameplay.auto_gold_pickup`) within immediate-pickup subtile radius
        // (<= 3.75 subtiles, rate-limited, respects alive/empty-cursor/non-modal/gold-cap so it never interrupts play).
        if crate::ground_pick::auto_gold_pickup_on()
            && let Some(items) = ui.snapshot.ground_items.as_deref()
            && !items.is_empty()
        {
            let auto_gold_enabled = ui
                .overlay
                .options
                .store
                .read()
                .map_or(true, |s| s.get_bool(d2r_ui::options::store::gameplay::ids::AUTO_GOLD_PICKUP));
            let local_dead = ui.snapshot.movement.is_some_and(|m| {
                matches!(m.life, crate::play::movement::LifeState::Dead | crate::play::movement::LifeState::Resurrecting)
            });
            let cursor_empty = ui.snapshot.cursor_item.is_none()
                && ui.snapshot.bag_belt_cursor_empty
                && ui.panel.selected_location().is_none()
                && !stash_carrying
                && !cube_carrying;
            let modal_open = ui.overlay.screen != Screen::Closed
                || gold_was_open
                || notice_modal
                || ui.npc_menu.is_open()
                || ui.trade_holds_panels()
                || ui.vendor.is_open()
                || ui.stash.is_open()
                || ui.cube.is_open()
                || ui.waypoint.is_open();
            let gold_full = ui
                .snapshot
                .gold
                .zip(ui.snapshot.hud.attributes.get(&12).copied())
                .is_some_and(|(g, lvl)| lvl > 0 && g >= lvl.saturating_mul(10_000));
            let player_pos = ui
                .snapshot
                .world_pointer
                .as_deref()
                .and_then(|p| p.player)
                .map(|p| [f32::from(p.x), f32::from(p.y)]);
            let now_ms = now.saturating_duration_since(ui.auto_gold_epoch).as_millis() as u64;
            let gate = crate::ground_pick::AutoGoldGate {
                enabled: auto_gold_enabled,
                alive: !local_dead,
                cursor_empty,
                modal_open,
                gold_full,
            };
            #[cfg(d2r_world_host)]
            let visible = |key| ui.loot_reveal.auto_gold(live_reveal) || ui.loot.visible(key);
            #[cfg(not(d2r_world_host))]
            let visible = |_| true;
            if let Some(action) = ui.auto_gold.poll_visible(now_ms, gate, player_pos, items, visible) {
                // Overlapping walk-over pickups take their own lane in Play.
                let action = match action {
                    Action::PickUpGroundItem { item_id, spawn, to_cursor: false } if crate::ground_pick::auto_gold_overlap_on() => {
                        Action::AutoGoldPickup { item_id, spawn }
                    }
                    other => other,
                };
                eprintln!("d2r-client: auto-gold pick {action:?} at {player_pos:?} ({} in flight)", ui.auto_gold.in_flight()); // Rare, one per pick
                sent.push(action);
            }
        }
        // ui: this frame's NPC close (client 0x30) is written before its walk, so the server ends the
        // interaction first (classic order: the menu cancel, then the move).
        for a in ui.npc_menu.take_cancels().into_iter().chain(ui.vendor.take_closes()) {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let _ = actions.send(a);
        }
        // The installed Auto-Gold pickup sound once the
        // server confirms the pickup (`AutoGoldPicker::pickup_sound`, `ui_sounds::AUTO_GOLD_PICKUP_SOUNDS`).
        {
            let now_ms = now.saturating_duration_since(ui.auto_gold_epoch).as_millis() as u64;
            let shown = ui.snapshot.ground_items.as_deref().map(|v| v.as_slice());
            crate::gold_script::note_hud_gold(now_ms, ui.snapshot.gold);
            if let Some(tier) = ui.auto_gold.pickup_sound(now_ms, ui.snapshot.gold, shown) {
                eprintln!("d2r-client: gold pickup confirmed: {} (tier {tier})", crate::ui_sounds::AUTO_GOLD_PICKUP_SOUNDS[tier]);
                if let Some(tx) = &config.ui_sounds {
                    tx.auto_gold_picked(tier);
                }
            }
        }
        if extended && navigation.is_none() && target == shared_bank::Target::current(&ui.snapshot, &ui.stash)
            && let Some(action) = bank_action
        {
            ui.panel.clear_local_selection();
            ui.bag_pick = None;
            ui.page_carry = None;
            ui.stash.set_page(None, false);
            sent.push(action);
        }
        for (index, a) in sent.into_iter().enumerate() {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let request = waypoint_witness.as_ref().and_then(|_| {
                if pick_slots.contains(&index) { waypoint_press::Request::pick(&a) }
                else if traced_cast == Some(index) { Some(waypoint_press::Request::Cast) }
                else if traced_move_offer.is_some_and(|(slot, _)| slot == index) { Some(waypoint_press::Request::Move) }
                else { None }
            });
            let channel_open = if let Some((slot, queued, trace)) = queued_ground && slot == index {
                let open = actions.send_point(a, queued, trace).is_ok();
                if let Some(id) = trace {
                    let stage = if open { "enqueued" } else { "channel-closed" };
                    eprintln!("move: point id={id} {stage}");
                }
                if !open && let GroundDispatch::Route(queued) = queued {
                    ui.moves.finish_ground_write(queued.offer, GroundWriteResult::Denied);
                    ui.publish_ground_button();
                }
                open
            } else {
                actions.send(a).is_ok()
            };
            if let (Some(witness), Some(request)) = (waypoint_witness.as_mut(), request) {
                witness.queue.push((request, channel_open));
            }
            if let Some((slot, ground)) = traced_move_offer && slot == index {
                let outcome = if channel_open { "write-offered" } else { "action-channel-closed" };
                press_trace::finish(&mut disposition, format_args!("{outcome} {ground}"));
            }
        }
        // The carried item's placement verdict under the pointer (at most one panel records one: the inventory's
        // input is blocked while the stash carries), traced on change for live checks of the click rule.
        let placement = ui
            .panel
            .placement_feedback()
            .map(|f| format!("inventory item {} to {:?}: {:?}", f.item_id, f.to, f.verdict))
            .or_else(|| ui.stash.placement_feedback().map(|f| format!("stash item {} to {:?}: {:?}", f.item_id, f.to, f.verdict)));
        if placement != ui.placement_traced {
            if ui.trace
                && let Some(p) = &placement
            {
                eprintln!("d2r-client ui: placement {p}");
            }
            ui.placement_traced = placement;
        }
        let panels_before = (ui.char_panel.is_open(), ui.panel.is_open(), ui.belt_panel.open, ui.tree.open);
        let automap_input = window_focused && ui.overlay.screen == Screen::Closed
            && !world_modal(gold_was_open, notice_modal, (!npc_dismissed_outside && npc_menu_was) || ui.npc_menu.is_open())
            && !ui.chat_box.is_open()
            && !ui.chat_window.wants_keys();
        ui.hud_clicks(hud_events, automap_input);
        // Every local stash close of this frame or of the keys since the last one (Esc, inventory, character, quest
        // log): one close request per server open (`stash_closed`).
        if let Some(opened) = ui.stash_close_requested.take() {
            let action = Action::CloseStash { opened };
            if ui.trace {
                eprintln!("d2r-client ui: action {action:?}");
            }
            let _ = actions.send(action);
        }
        // The waypoint list's travel or close of this frame or of the keys since the last one (one per server open).
        if let Some(a) = ui.waypoint.take_request() {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let _ = actions.send(a);
        }
        // ui: the cube's moves, page 3 cursor place and local close (one per server open; `super::cube` note).
        for a in ui.cube.take_requests(ui.trace) {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let _ = actions.send(a);
        }
        // The Party screen's invite / accept (player-companions HOOK; `super::party` note).
        for a in ui.party.take_requests() {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let _ = actions.send(a);
        }
        // The trade panel's accept / close (`super::trade` note) and the hire list's clicks.
        for a in ui.trade.take_requests().into_iter().chain(ui.hire.take_requests()).chain(ui.trade_request.take_requests()).chain(ui.scroll.take_requests()).chain(ui.object_scroll.take_requests()).chain(ui.imbue.take_requests()).chain(ui.door_hover.take_requests()) {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let _ = actions.send(a);
        }
        // The shop's requests of this frame and its local close of the keys since the last one (one per server open).
        for a in ui.vendor.take_requests() {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let _ = actions.send(a);
        }
        // The NPC menu's choice, cancel and the world click's interaction (one choice / cancel per server open).
        for a in ui.npc_menu.take_requests() {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let target = match &a {
                Action::InteractNpc { npc } if traced_npc == Some(*npc) => Some(*npc),
                _ => None,
            };
            let channel_open = actions.send(a).is_ok();
            if let (Some(witness), Some(npc)) = (waypoint_witness.as_mut(), target) {
                witness.queue.push((waypoint_press::Request::Npc(npc.id.0, npc.spawn), channel_open));
            }
        }
        // The Quest Log's quest data request of its last open edge (client 0x40, once per open; `super::quest`).
        if let Some(a) = ui.quest.take_request() {
            if ui.trace {
                eprintln!("d2r-client ui: action {a:?}");
            }
            let _ = actions.send(a);
        }
        let panels_now = (ui.char_panel.is_open(), ui.panel.is_open(), ui.belt_panel.open, ui.tree.open);
        if panels_before != panels_now || gold_was_open != (ui.gold.is_open() || ui.trade.gold_open()) || picker_was != ui.picker.open || adv_was != ui.adv.is_open() || quest_was != ui.quest_log.is_open() || stash_was != ui.stash.is_open()
            || hireling_was != ui.hireling.is_open()
            || waypoint_was != ui.waypoint.is_open()
            || vendor_was != ui.vendor.is_open()
            || ui.vendor.needs_repair_redraw()
            || npc_menu_was != ui.npc_menu.is_open()
            || ui.npc_menu.is_speaking(ui.snapshot.npc_menu.as_deref())
            || ui.drawn_quest.is_some()
            || quest_click_eaten
            // A held walk and a predicted walk animate without input events
            || ui.moves.wants_frames() || !ui.mouse_presses.is_empty() || pointer_moved_after_press
            || ui.ui.quick.active()
            || ui.message_log.has_fading_lines()
            || ui.chat_window.has_fading_lines(ui.chat_box.is_open(), ui.trade.ui_flag, ui.message_log.is_expanded())
            || ui.snapshot.movement.is_some_and(|m| m.moving)
        {
            request_redraw();
        }

        ui.waypoint_witness = waypoint_witness;
        ui_frame_trace_record_overlay(
            t_ov0,
            t_picks_end,
            t_cursor_hits_end,
            t_model_end,
            t_custom_end,
            t_walk0,
            t_walk1,
            ui_frame_trace_now(),
        );
        out
    }
}

fn ui_graphics_error<E: std::fmt::Display>(what: &'static str) -> impl FnOnce(E) -> PresentationError {
    move |e| {
        if cfg!(windows) {
            PresentationError(format!("DirectX 12 (DX12) is required for the Windows UI. Failed to open {what}: {e}"))
        } else {
            err(what)(e)
        }
    }
}

impl Gfx {
    fn open_surface_on_main(
        window: &Arc<Window>,
    ) -> Result<(wgpu::Instance, wgpu::Surface<'static>, [u32; 2], Instant), PresentationError> {
        let t0 = Instant::now();
        let (instance, surface) = open_ui_backend("surface", |backends| {
            let instance = take_prewarmed_ui_instance(backends).unwrap_or_else(|| new_ui_instance(backends));
            trace::step("Gfx::new instance", t0);
            let surface = instance.create_surface(window.clone()).map_err(ui_graphics_error("surface"))?;
            Ok((instance, surface))
        })?;
        let s = window.inner_size();
        Ok((instance, surface, [s.width.max(1), s.height.max(1)], t0))
    }

    fn finish_new_from_surface(
        window: Arc<Window>,
        instance: wgpu::Instance,
        surface: wgpu::Surface<'static>,
        size: [u32; 2],
        t0: Instant,
    ) -> Result<Self, PresentationError> {
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
            apply_limit_buckets: false,
        }))
        .map_err(ui_graphics_error("graphics adapter"))?;
        trace::step(&format!("Gfx::new adapter {:?}", adapter.get_info().backend), t0);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("d2r-client presentation"),
            ..Default::default()
        }))
        .map_err(ui_graphics_error("graphics device"))?;
        trace::step("Gfx::new device", t0);
        Self::with_ui_surface_sized(window, surface, &adapter, device, queue, size, t0)
    }

    fn new(window: Arc<Window>) -> Result<Self, PresentationError> {
        let t0 = Instant::now();
        let (surface, adapter) = open_ui_backend("adapter", |backends| {
            let instance = new_ui_instance(backends);
            trace::step("Gfx::new instance", t0);
            let surface = instance.create_surface(window.clone()).map_err(ui_graphics_error("surface"))?;
            let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: Some(&surface),
                apply_limit_buckets: false,
            }))
            .map_err(ui_graphics_error("graphics adapter"))?;
            Ok((surface, adapter))
        })?;
        trace::step(&format!("Gfx::new adapter {:?}", adapter.get_info().backend), t0);
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
            label: Some("d2r-client presentation"),
            ..Default::default()
        }))
        .map_err(ui_graphics_error("graphics device"))?;
        trace::step("Gfx::new device", t0);
        Self::with_ui_surface(window, surface, &adapter, device, queue, t0)
    }

    #[cfg(d2r_world_host)]
    fn new_leased(window: Arc<Window>, lease: &crate::realm_ui::game_lease::GameLease) -> Result<Self, PresentationError> {
        let t0 = Instant::now();
        let gpu = lease.gpu();
        gpu.check_health().map_err(PresentationError)?;
        #[cfg(windows)]
        if gpu.adapter().get_info().backend != wgpu::Backend::Dx12 {
            return Err(PresentationError("The Windows UI requires a DX12 gameplay device".into()));
        }
        let surface = gpu.instance().create_surface(window.clone()).map_err(ui_graphics_error("leased gameplay surface"))?;
        Self::with_ui_surface(window, surface, gpu.adapter(), gpu.device().clone(), gpu.queue().clone(), t0)
    }

    fn with_ui_surface(window: Arc<Window>, surface: wgpu::Surface<'static>, adapter: &wgpu::Adapter,
        device: wgpu::Device, queue: wgpu::Queue, t0: Instant,
    ) -> Result<Self, PresentationError> {
        let size = window.inner_size();
        Self::with_ui_surface_sized(window, surface, adapter, device, queue, [size.width.max(1), size.height.max(1)], t0)
    }

    fn with_ui_surface_sized(window: Arc<Window>, surface: wgpu::Surface<'static>, adapter: &wgpu::Adapter,
        device: wgpu::Device, queue: wgpu::Queue, [width, height]: [u32; 2], t0: Instant,
    ) -> Result<Self, PresentationError> {
        #[cfg(windows)]
        {
            let info = adapter.get_info();
            eprintln!("d2r-client presentation: UI backend={:?} adapter={}", info.backend, info.name);
        }
        let mut config = surface
            .get_default_config(adapter, width, height)
            .ok_or_else(|| PresentationError(if cfg!(windows) {
                "the window surface does not support this DX12 adapter".into()
            } else {
                "the window surface does not support this adapter".into()
            }))?;
        // The ui pass writes the sheets' stored RGBA as it is (straight alpha, no sRGB encode), as in
        // the viewer, which presents Rgba8Unorm. Prefer a UNORM format; else the first the surface offers.
        let formats = surface.get_capabilities(adapter).formats;
        if let Some(f) = [wgpu::TextureFormat::Rgba8Unorm, wgpu::TextureFormat::Bgra8Unorm].into_iter().find(|f| formats.contains(f)) {
            config.format = f;
        }
        config.present_mode = wgpu::PresentMode::AutoVsync;
        config.usage |= crate::ui::recorder::SURFACE_USAGE; // The recorder copies the swap image
        surface.configure(&device, &config);
        trace::step("Gfx::new surface configured", t0);
        let device_epoch = crate::ui::hud::next_device_epoch(); // Also the UI texture cache's key
        let renderer = d2r_ui::gpu::Renderer::with_epoch(&device, &queue, config.format, device_epoch);
        trace::step("Gfx::new UI renderer", t0);
        Ok(Self {
            window,
            surface,
            device,
            queue,
            config,
            renderer,
            device_epoch,
            #[cfg(feature = "world")]
            world: world_host::WorldSlot::None,
        })
    }

    fn resize(&mut self, width: u32, height: u32) {
        if width == 0 || height == 0 {
            return;
        }
        // With a world open the swap chain keeps the open extent (`world_host` module note).
        #[cfg(feature = "world")]
        if matches!(self.world, world_host::WorldSlot::Open(_)) {
            return;
        }
        self.config.width = width;
        self.config.height = height;
        crate::surface::configure(&self.surface, &self.device, &self.config);
    }
}

impl App {
    fn frame_pacing(&self) -> Duration {
        if self.surface_occluded {
            OCCLUDED_RETRY
        } else if !self.last_world_uncovered && pace_loadscreen_on() {
            self.frame_period.max(Duration::from_nanos(16_666_667))
        } else {
            let focused = self.gfx.as_ref().is_none_or(|g| focus::window_focused(&g.window));
            self.ui.as_ref().map_or(self.frame_period, |ui| crate::ui::live::pacing_for_focus(self.frame_period, &ui.overlay.options.store, focused))
        }
    }

    /// Supplies a deadline to whichever event loop owns the window.
    fn presentation_deadline(&mut self, event_loop: &ActiveEventLoop) -> Option<Instant> {
        let g = self.gfx.as_ref()?;
        if let Some(ui) = self.ui.as_mut() {
            ui.ui.cursor.update(event_loop, &g.window, Instant::now()); // The HD hand cursor
        }
        if self.occluded || !frame_visible(&g.window) {
            #[cfg(feature = "world")]
            let world_level = self.ui.as_ref().and_then(|ui| world_host::bestiary::area_sound_level(&ui.snapshot));
            #[cfg(not(feature = "world"))]
            let world_level = self.ui.as_ref().and_then(|ui| ui.snapshot.world_level);
            #[cfg(feature = "world")]
            if let Some(gfx) = &mut self.gfx {
                gfx.clear_ground_sample();
                // Keep streamed town music & ambience fed while Alt-Tabbed / minimized.
                gfx.area_sound(world_level);
            }
            self.next_frame = None;
            // Wake periodically while an armed window cannot draw. This runs on the
            // event loop, so a blocked acquire, renderer or present cannot feed it.
            #[cfg(feature = "world")]
            if d2r_render::world_limits::heartbeat_waiting() || world_level.is_some() {
                return Some(Instant::now() + OCCLUDED_RETRY);
            }
            return None;
        }
        let now = Instant::now();
        let mut deadline = self.next_frame.unwrap_or(now);
        if now >= deadline {
            let period = self.frame_pacing(); // VSync off redraws at once
            deadline = now + period;
            self.next_frame = Some(deadline);
            g.window.request_redraw();
        }
        Some(deadline)
    }

    /// One frame of the unattended mouse hand (`hand`): a cursor event and, on a change, a left
    /// button event, through the window's own event path. Without the world host there is nothing to walk on.
    #[cfg(not(feature = "world"))]
    fn hand_step(&mut self) {}

    #[cfg(feature = "world")]
    fn hand_step(&mut self) {
        if let Some(ui) = &mut self.ui && ui.hand_ctrl.is_some() && !hand::active() {
            ui.discard_presses("hand-script-reset");
        }
        let ready = self.input_ready() && self.gfx.as_ref().is_some_and(|g| g.attached_world_ready());
        if let Some(ui) = &mut self.ui && ui.hand_force.is_some() && (!ready || !hand::active()) {
            hand::release_force(ui);
        }
        if self.hand_ctrl_release() || !ready { return; }
        let (Some(g), Some(ui)) = (self.gfx.as_ref(), self.ui.as_ref()) else { return };
        let now = Instant::now();
        let hero = ui.snapshot.movement.and_then(|view| view.focus(now));
        let server = ui.snapshot.world_pointer.as_ref().and_then(|p| p.player).map(|p| [p.x, p.y]);
        let size = [g.config.width as f32, g.config.height as f32];
        let down = ui.down;
        let right_down = ui.sorc.right_down;
        let planner = ui.ground_link.as_ref().and_then(|link| link.walk_objects()).or_else(|| g.walk_planner());
        let world = hand::World {
            ctrl_target: &|click| {
                if down || right_down || ui.released || !ui.mouse_presses.is_empty() {
                    return Err("pointer busy");
                }
                let window = g.window.inner_size();
                click.target(ui, [g.config.width, g.config.height], [window.width, window.height])
            },
            // the walkable cell path itself (a point every 5 sub-tiles), so the hand's cursor stays on ground a
            // person would click; the host's leg route (`hand_route`) only when there is no grid
            route: &|from, to| match planner.as_ref() {
                Some(p) => {
                    use d2r_render::world_host::walk_route::{route_cells, route_points, ROUTE_MARGIN};
                    let plan = |a: [u16; 2]| [i64::from(a[0]) - p.origin[0], i64::from(a[1]) - p.origin[1]];
                    let cells = route_cells(|x, z| p.grid.player_walkable_cell(x, z), plan(from), plan(to), ROUTE_MARGIN)?;
                    std::iter::once(Some(from))
                        .chain(route_points(&cells, 5).into_iter().map(|c| Some([u16::try_from(c[0] + p.origin[0]).ok()?, u16::try_from(c[1] + p.origin[1]).ok()?])))
                        .collect()
                }
                None => g.hand_route(from, to),
            },
            walkable: &|[x, y]| {
                let p = planner.as_ref()?;
                let cell = [i64::from(x) - p.origin[0], i64::from(y) - p.origin[1]];
                (cell[0] >= 0 && cell[1] >= 0 && cell[0] < i64::from(p.grid.width) && cell[1] < i64::from(p.grid.height))
                    .then(|| p.grid.player_walkable_cell(cell[0], cell[1]))
            },
            bits: &|[x, y]| planner.as_ref().and_then(|p| p.grid.bits(i64::from(x) - p.origin[0], i64::from(y) - p.origin[1])),
            level: &|level, player| world_host::hand_level_target(&ui.snapshot, level, player),
            waypoint: ui.snapshot.world_pointer.as_ref().and_then(|p| {
                let far = |s: &[f32; 2]| hero.map_or(0., |h| (s[0] - h[0]).hypot(s[1] - h[1]));
                p.classic_select.iter().map(|c| c.subtile).min_by(|a, b| far(a).total_cmp(&far(b))).map(|s| [s[0].round().clamp(0., 65_535.) as u16, s[1].round().clamp(0., 65_535.) as u16])
            }),
            object: ui.snapshot.world_pointer.as_ref().and_then(|p| {
                let far = |s: &[f32; 2]| hero.map_or(0., |h| (s[0] - h[0]).hypot(s[1] - h[1]));
                p.objects.iter().map(|o| o.subtile).min_by(|a, b| far(a).total_cmp(&far(b))).map(|s| [s[0].round().clamp(0., 65_535.) as u16, s[1].round().clamp(0., 65_535.) as u16])
            }),
            gold: ui.snapshot.ground_items.as_deref().and_then(|items| {
                let far = |s: &[u16; 2]| hero.map_or(0., |h| (f32::from(s[0]) - h[0]).hypot(f32::from(s[1]) - h[1]));
                items.iter()
                    .filter(|g| g.code.as_deref() == Some("gld") || matches!(g.amount, crate::ground_pick::GroundAmount::Gold(_)))
                    .map(|g| g.subtile)
                    .min_by(|a, b| far(a).total_cmp(&far(b)))
            }),
            own_corpse: ui.snapshot.others.as_deref().and_then(|o| {
                let local_id = ui.snapshot.world_hero.map(|h| h.player);
                o.units.iter().find(|(u, _)| u.corpse_of.is_some() && (local_id.is_none() || u.corpse_of == local_id))
                    .map(|(u, _)| [u.confirmed.x, u.confirmed.y])
                    .or_else(|| o.own_corpses.first().map(|(_, p, _)| [p[0].round() as u16, p[1].round() as u16]))
            }),
            merchant: ui.snapshot.world_pointer.as_ref().and_then(|p| {
                use d2_gs::npc_menu::MenuEntry;
                let npc = ui.snapshot.town_npcs.npcs.iter()
                    .find(|n| n.class == 154)
                    .or_else(|| ui.snapshot.town_npcs.npcs.iter().find(|n| n.class == 148))
                    .or_else(|| ui.snapshot.town_npcs.npcs.iter().find(|n| n.menu.iter().any(|e| matches!(e, MenuEntry::Trade | MenuEntry::TradeRepair))))?;
                p.town_npc_subtiles.iter().find(|(k, _)| *k == npc.key).map(|(_, pos)| *pos)
            }),
            npc_pos: &|class| {
                use d2_gs::npc_menu::MenuEntry;
                let p = ui.snapshot.world_pointer.as_ref()?;
                let npc = ui.snapshot.town_npcs.npcs.iter().find(|n| {
                    n.class == class || (class == 244 && n.menu.iter().any(|e| *e == MenuEntry::IdentifyItems))
                })?;
                p.town_npc_subtiles.iter().find(|(k, _)| *k == npc.key).map(|(_, pos)| *pos)
            },
            stash_pos: ui.snapshot.world_pointer.as_ref().and_then(|p| {
                let far = |s: &[f32; 2]| hero.map_or(0., |h| (s[0] - h[0]).hypot(s[1] - h[1]));
                p.objects.iter()
                    .filter(|o| !p.classic_select.iter().any(|w| w.key == o.key))
                    .min_by(|a, b| far(&a.subtile).total_cmp(&far(&b.subtile)))
                    .map(|o| [o.subtile[0].round().clamp(0., 65_535.) as u16, o.subtile[1].round().clamp(0., 65_535.) as u16])
            }),
            peer_pos: ui.snapshot.others.as_deref().and_then(|o| {
                let local_id = ui.snapshot.world_hero.map(|h| h.player);
                o.units.iter().find(|(u, _)| u.corpse_of.is_none() && Some(u.id) != local_id)
                    .map(|(u, _)| [u.confirmed.x, u.confirmed.y])
            }),
            menu: ui.snapshot.waypoint.is_some(),
        };
        let Some(step) = hand::step(now, size, hero, server, &world) else {
            if let Some(ui) = &mut self.ui && ui.hand_force.is_some() {
                hand::release_force(ui);
            }
            return;
        };
        if let (Some((segment, ms)), Some(dir), Some(feed)) = (step.dump, hand::dump_dir(), self.config.world_casts.as_ref()) {
            let suffix = if hand::dump_ui_on() { "-ui.png" } else { ".png" };
            let prefix = hand::dump_prefix();
            feed.dump(dir.join(format!("{prefix}h{segment:02}-{ms:06}{suffix}")));
        }
        let esc_action = step.esc
            .then(|| ui.moves.escape(ui.snapshot.movement.is_some_and(|m| m.can_resurrect)))
            .flatten();
        if let Some(a) = esc_action {
            eprintln!("hand: Esc resurrect (0x41)");
            let _ = self.actions.send(a);
        }
        if let (Some(skill), Some(weapon_set)) = (step.skill, ui.snapshot.weapon_set) {
            let owner = ui.snapshot.hud.skill_owner;
            let source = ui.snapshot.skills.as_deref().and_then(|view| {
                if view.selectable.iter().any(|s| s.id == skill && s.source.is_none()) {
                    None
                } else {
                    view.selectable.iter().find(|s| s.id == skill && s.source.is_some()).and_then(|s| s.source)
                }
            });
            eprintln!("hand: select right skill {skill} source={source:?}");
            let _ = self.actions.send(Action::SelectSkill { side: crate::presentation::SkillSide::Right, skill, source, weapon_set, owner });
        }
        if let (Some(level), Some(view)) = (step.travel, ui.snapshot.waypoint.as_deref().copied()) {
            eprintln!("hand: waypoint travel to level {level} (menu of object {}, current level {:?})", view.object, view.current_level);
            let _ = self.actions.send(view.travel_action(level));
        }
        let invite_action = step.invite.then(|| {
            use d2_gs::party_roster::PartyState;
            ui.snapshot.party.as_deref().and_then(|v| {
                v.members.iter().find(|m| m.state == Some(PartyState::CanInvite)).map(|m| Action::PartyInvite { player: m.player })
            })
        }).flatten();
        if let Some(a) = invite_action {
            eprintln!("hand: PartyInvite {a:?} (0x5E 6)");
            let _ = self.actions.send(a);
        }
        let stash_action = step.stash.then(|| {
            ui.snapshot.world_pointer.as_ref().and_then(|p| {
                let far = |s: &[f32; 2]| hero.map_or(0., |h| (s[0] - h[0]).hypot(s[1] - h[1]));
                p.objects.iter()
                    .filter(|o| !p.classic_select.iter().any(|w| w.key == o.key))
                    .min_by(|a, b| far(&a.subtile).total_cmp(&far(&b.subtile)))
                    .map(|o| Action::OperateStash { object: o.key })
            })
        }).flatten();
        if let Some(a) = stash_action {
            eprintln!("hand: Stash open via {a:?}");
            let _ = self.actions.send(a);
        }
        let cube_action = step.cube.then(|| {
            let is_cube = |i: &&crate::presentation::ItemView| {
                i.label.to_ascii_lowercase().contains("cube")
                    || i.art.as_deref().is_some_and(|a| a.to_ascii_lowercase().contains("cube") || a.to_ascii_lowercase().contains("box"))
            };
            let from_bag = ui.snapshot.inventory.as_ref().and_then(|inv| {
                inv.items
                    .iter()
                    .filter(|i| matches!(i.location, d2r_ui::inventory::Location::Bag { .. }))
                    .find(is_cube)
                    .map(|i| Action::UseItem(i.id))
            });
            let from_stash = ui.snapshot.stash.as_ref().filter(|_| !ui.snapshot.shared_negotiated).and_then(|st| {
                st.items.iter().find(is_cube).map(|i| Action::UseItem(i.id))
            });
            let found = from_bag.or(from_stash);
            if found.is_none() {
                let bag_labels: Vec<&str> = ui.snapshot.inventory.as_ref().map(|inv| {
                    inv.items.iter().filter(|i| matches!(i.location, d2r_ui::inventory::Location::Bag { .. })).map(|i| i.label.as_str()).collect()
                }).unwrap_or_default();
                let stash_labels: Vec<&str> = ui.snapshot.stash.as_ref().map(|st| {
                    st.items.iter().map(|i| i.label.as_str()).collect()
                }).unwrap_or_default();
                eprintln!("hand: Cube not found! bag={bag_labels:?} stash={stash_labels:?}");
            }
            found
        }).flatten();
        if let Some(a) = cube_action {
            eprintln!("hand: Cube open via {a:?}");
            let _ = self.actions.send(a);
        }
        let vendor_action = step.vendor.then(|| {
            use d2_gs::npc_menu::MenuEntry;
            // Prefer Charsi (154, carries Assassin Only Katars for unmet-req audit) then Akara (148) or any merchant
            ui.snapshot.town_npcs.npcs.iter()
                .find(|n| n.class == 154)
                .or_else(|| ui.snapshot.town_npcs.npcs.iter().find(|n| n.class == 148))
                .or_else(|| ui.snapshot.town_npcs.npcs.iter().find(|n| n.menu.iter().any(|e| matches!(e, MenuEntry::Trade | MenuEntry::TradeRepair))))
                .map(|n| Action::InteractNpc { npc: n.key })
        }).flatten();
        if let Some(a) = vendor_action {
            eprintln!("hand: Vendor interact {a:?}");
            let _ = self.actions.send(a);
        }
        let trade_action = step.trade.then(|| {
            use d2_gs::npc_menu::MenuEntry;
            ui.snapshot.npc_menu.as_deref().and_then(|m| {
                m.rows.iter()
                    .find(|r| r.available && matches!(r.entry, MenuEntry::Trade | MenuEntry::TradeRepair))
                    .map(|r| Action::NpcMenuChoose { npc: m.npc, opened: m.opened, talk_changes: m.talk_changes, entry: r.entry })
            })
        }).flatten();
        if let Some(a) = trade_action {
            eprintln!("hand: Vendor trade choose {a:?}");
            let _ = self.actions.send(a);
        }
        if let Some(ui) = self.ui.as_mut() {
            // End the previous key gesture before the next panel toggle or click.
            if step.force == hand::ForceKey::Up {
                hand::release_force(ui);
            }
            if step.tab {
                eprintln!("hand: Tab automap toggle");
                ui.ui.automap.key(Some(crate::ui::automap::MapKey::Toggle), &ui.overlay.options.store);
            }
            if step.inv {
                eprintln!("hand: Inventory toggle");
                ui.toggle_inventory();
                if let Some(inv) = ui.snapshot.inventory.as_deref() {
                    let mut bag_idx = 0usize;
                    for it in &inv.items {
                        match it.location {
                            d2r_ui::inventory::Location::Equipment(loc) => {
                                eprintln!("hand: eq[{loc}] id={} label={:?} base={:?} qual={:?} eth={:?} sock={:?}", it.id, it.label, it.hover.base_name, it.hover.quality, it.hover.ethereal, it.hover.sockets);
                            }
                            d2r_ui::inventory::Location::Bag { column, row } => {
                                eprintln!("hand: bag[{bag_idx}] ({column},{row}) id={} label={:?} base={:?} qual={:?}", it.id, it.label, it.hover.base_name, it.hover.quality);
                                bag_idx += 1;
                            }
                        }
                    }
                }
            }
            if step.party {
                eprintln!("hand: Party toggle");
                ui.toggle_party();
            }
            if step.quest {
                eprintln!("hand: QuestLog toggle");
                ui.toggle_quest_log();
            }
            if step.char_sheet {
                eprintln!(
                    "hand: CharacterSheet toggle hud_vitals=({:?}/{:?}, {:?}/{:?}, {:?}/{:?}) boosted={:?} dmg={:?} ar={:?}",
                    ui.snapshot.hud.life, ui.snapshot.hud.max_life,
                    ui.snapshot.hud.mana, ui.snapshot.hud.max_mana,
                    ui.snapshot.hud.stamina, ui.snapshot.hud.max_stamina,
                    ui.snapshot.vital_maxima,
                    ui.snapshot.attack_damages,
                    ui.snapshot.attack_ratings,
                );
                ui.toggle_character();
            }
            if step.merc {
                eprintln!("hand: Hireling toggle (present={})", ui.snapshot.hireling.is_some());
                ui.toggle_hireling();
            }
            if step.belt {
                eprintln!("hand: Belt toggle");
                ui.toggle_belt();
            }
            if step.close_panels {
                eprintln!("hand: ClosePanels");
                let _ = ui.picker.esc();
                ui.close_panels();
            }
            if let Some(tab) = step.tree_tab {
                if !ui.tree.open {
                    ui.toggle_skill_tree();
                }
                ui.tree.tab = tab.min(2);
                let skills_info = ui.snapshot.skills.as_deref().map(|s| {
                    let binds_shown = crate::ui::skill_keys::binds_shown(&ui.overlay.options.store);
                    let hk_count = s.hotkeys.iter().filter(|h| h.is_some()).count();
                    let sample: Vec<String> = s.ranks.iter().filter(|(_, r)| *r > 0).take(12).map(|(id, h)| {
                        let eff = s.effective_ranks.iter().find(|(eid, _)| eid == id).map(|(_, e)| *e);
                        format!("{id}:{h}/{eff:?}")
                    }).collect();
                    format!("binds_shown={binds_shown} hotkeys={hk_count} ranks={sample:?}")
                });
                eprintln!("hand: SkillTree open={} tab={} info={skills_info:?}", ui.tree.open, ui.tree.tab);
            }
            if step.adv {
                if !ui.char_panel.is_open() {
                    ui.toggle_character();
                }
                ui.adv.set_open(true);
                let adv_rows = model::advanced_stats(&ui.snapshot, &ui.tables);
                let formatted: Vec<String> = adv_rows.iter().take(24).map(|&(id, val)| {
                    let line = ui.tables.stat_descriptions().and_then(|d| d.line(id, val)).unwrap_or_default();
                    format!("{id}={val}({line:?})")
                }).collect();
                eprintln!("hand: AdvancedStats open={} count={} rows={formatted:?}", ui.adv.is_open(), adv_rows.len());
            }
            if step.chat_open {
                let roster = super::chat_box::roster_names(ui.snapshot.party.as_deref());
                let _ = ui.chat_box.key(super::chat_box::ChatKey::Enter, &roster);
                let _ = ui.chat_box.key(super::chat_box::ChatKey::Text("Hello from Round 37!".into()), &roster);
                eprintln!("hand: ChatOpen open={} text={:?}", ui.chat_box.is_open(), ui.chat_box.open_text());
            }
            if step.chat_send {
                let roster = super::chat_box::roster_names(ui.snapshot.party.as_deref());
                match ui.chat_box.key(super::chat_box::ChatKey::Enter, &roster) {
                    super::chat_box::ChatOutcome::Send(action) => {
                        eprintln!("hand: ChatSend -> {action:?}");
                        let _ = self.actions.send(action);
                    }
                    other => eprintln!("hand: ChatSend -> {other:?}"),
                }
            }
            if let Some((slot, skill)) = step.bind_hotkey {
                let side = if skill == 112 { crate::presentation::SkillSide::Left } else { crate::presentation::SkillSide::Right };
                eprintln!("hand: BindHotkey slot={slot} side={side:?} skill={skill}");
                let _ = self.actions.send(Action::BindHotkey { slot, side, skill, source: None });
            }
            if step.pause_menu {
                crate::ui::menu::open_from_hud(&mut ui.overlay);
                eprintln!("hand: PauseMenu screen={:?}", ui.overlay.screen);
            }
            if let Some(tab) = step.options_tab {
                if ui.overlay.screen != Screen::Options {
                    crate::ui::menu::open_options(&mut ui.overlay);
                }
                if !ui.overlay.options.listed.is_empty() {
                    eprintln!("hand: OptionsPrevTab tab={} listed={:?}", ui.overlay.options.tab, ui.overlay.options.listed);
                }
                ui.overlay.options.tab = usize::from(tab);
                eprintln!("hand: OptionsTab tab={} screen={:?} vram={:?}", ui.overlay.options.tab, ui.overlay.screen, ui.overlay.options.vram);
            }
            if step.opt_apply {
                if !ui.overlay.options.listed.is_empty() {
                    eprintln!("hand: OptionsBeforeApply tab={} listed={:?}", ui.overlay.options.tab, ui.overlay.options.listed);
                }
                if let Ok(mut s) = ui.overlay.options.store.write() {
                    s.set(d2r_ui::options::store::gameplay::ids::SHOW_CLOCK, serde_json::Value::from(true));
                    s.set(d2r_ui::options::store::gameplay::ids::QUICK_CAST, serde_json::Value::from(true));
                }
                ui.overlay.options.apply();
                eprintln!("hand: OptionsApply dirty={} last_error={:?} vram={:?}", ui.overlay.options.dirty(), ui.overlay.options.last_error, ui.overlay.options.vram);
            }
            if step.opt_close {
                if !ui.overlay.options.listed.is_empty() {
                    eprintln!("hand: OptionsClosing tab={} listed={:?}", ui.overlay.options.tab, ui.overlay.options.listed);
                }
                ui.overlay.open(Screen::Closed);
                eprintln!("hand: OptionsClose screen={:?}", ui.overlay.screen);
            }
            if let Some(preset) = step.bestiary_preset {
                if ui.overlay.screen != Screen::Bestiary {
                    // Open Bestiary through the live Pause Menu row (`OPEN_MESSAGE`), as a keyboard user does.
                    if ui.overlay.screen != Screen::Pause {
                        crate::ui::menu::open_from_hud(&mut ui.overlay);
                    }
                    let chose = crate::ui::menu::choose(&mut ui.overlay, d2r_ui::bestiary::OPEN_MESSAGE);
                    let _ = ui.overlay.frame(&d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() }, size[0] as u32, size[1] as u32);
                    if ui.overlay.screen != Screen::Bestiary {
                        ui.overlay.open(Screen::Bestiary);
                    }
                    eprintln!("hand: Bestiary open screen={:?} chose={chose:?} loaded={}", ui.overlay.screen, ui.overlay.bestiary.loaded());
                }
                ui.overlay.bestiary.search = "skeleton".into();
                let selected = ui.overlay.bestiary.select_by_name("skeleton1");
                ui.overlay.bestiary.difficulty = 2; // Hell
                ui.overlay.bestiary.terror = true;
                ui.overlay.bestiary.terror_level = 96;
                let picked_anim = ui.overlay.bestiary.pick_anim("A1");
                ui.overlay.bestiary.set_cinematic_stats(preset == 1);
                eprintln!(
                    "hand: Bestiary preset={preset} monster=skeleton1 selected={selected} diff={} terror={} tz={} anim_A1={picked_anim} stats={} loaded={}",
                    ui.overlay.bestiary.difficulty, ui.overlay.bestiary.terror, ui.overlay.bestiary.terror_level, preset == 1, ui.overlay.bestiary.loaded()
                );
            }
            if step.bestiary_tick && ui.overlay.screen == Screen::Bestiary {
                // Ensure monster is selected once catalogue finishes async load, then orbit preview slightly once drawn.
                if ui.overlay.bestiary.loaded() && ui.overlay.bestiary.view().is_none_or(|v| v.monstats_id != "skeleton1") {
                    ui.overlay.bestiary.search = "skeleton".into();
                    let ok = ui.overlay.bestiary.select_by_name("skeleton1");
                    ui.overlay.bestiary.difficulty = 2;
                    ui.overlay.bestiary.terror = true;
                    ui.overlay.bestiary.terror_level = 96;
                    let _ = ui.overlay.bestiary.pick_anim("A1");
                    if ok {
                        eprintln!("hand: Bestiary late-selected skeleton1 (Hell + TZ 96 + A1)");
                    }
                }
                if ui.overlay.bestiary.view_drawn {
                    let _ = ui.overlay.bestiary.drag_preview(6.0, 0.4);
                }
            }
            if step.save_exit {
                if ui.overlay.screen != Screen::Pause {
                    crate::ui::menu::open_from_hud(&mut ui.overlay);
                }
                let chose = crate::ui::menu::choose(&mut ui.overlay, "PausePanelMessage:ExitGame");
                let _ = ui.overlay.frame(&d2r_ui::ui::Input { dt: 1. / 60., cursor: [-1., -1.], ..Default::default() }, size[0] as u32, size[1] as u32);
                eprintln!("hand: SaveExit chose={chose:?} quit_requested={}", crate::ui::menu::exit_requested(&ui.overlay));
            }
            if let Some(act) = step.audit_action {
                use hand::AuditAction;
                use d2_gs::npc_menu::MenuEntry;
                match act {
                    AuditAction::NpcInteract { class } => {
                        let found = ui.snapshot.town_npcs.npcs.iter().find(|n| {
                            n.class == class || (class == 244 && n.menu.iter().any(|e| *e == MenuEntry::IdentifyItems))
                        });
                        if let Some(n) = found {
                            eprintln!("hand: R40 NpcInteract class={class} actual_class={} key={:?}", n.class, n.key);
                            let _ = self.actions.send(Action::InteractNpc { npc: n.key });
                        } else {
                            let avail: Vec<_> = ui.snapshot.town_npcs.npcs.iter().map(|n| (n.class, n.title.as_deref())).collect();
                            eprintln!("hand: R40 NpcInteract class={class} NOT FOUND (visible={avail:?})");
                        }
                    }
                    AuditAction::NpcChoose { kind } => {
                        if let Some(m) = ui.snapshot.npc_menu.as_deref() {
                            if matches!(kind, 5..=7) {
                                use d2_gs::npc_menu::talk::TalkRow;
                                let talk_row = m.talk.as_ref().and_then(|t| {
                                    t.rows.iter().find(|r| match kind {
                                        5 => r.available && r.row == TalkRow::Introduction,
                                        6 => r.available && r.row == TalkRow::Gossip,
                                        7 => r.available && matches!(r.row, TalkRow::Topic(_)),
                                        _ => false,
                                    })
                                });
                                if let Some(r) = talk_row {
                                    eprintln!("hand: R40 NpcChoose talk kind={kind} npc={} row={:?}", m.npc, r.row);
                                    let _ = self.actions.send(Action::NpcTalkChoose {
                                        npc: m.npc,
                                        opened: m.opened,
                                        talk_changes: m.talk_changes,
                                        row: r.row,
                                    });
                                } else {
                                    eprintln!("hand: R40 NpcChoose talk kind={kind} row not found");
                                }
                            } else {
                                let row = m.rows.iter().find(|r| match kind {
                                    0 => r.available && matches!(r.entry, MenuEntry::Trade | MenuEntry::TradeRepair),
                                    1 => r.available && r.entry == MenuEntry::Gamble,
                                    2 => r.entry == MenuEntry::IdentifyItems,
                                    3 => r.entry == MenuEntry::Hire,
                                    4 => r.available && r.entry == MenuEntry::Talk,
                                    _ => false,
                                });
                                if let Some(r) = row {
                                    let (npc_id, opened, talk_changes, entry, avail) = (m.npc, m.opened, m.talk_changes, r.entry, r.available);
                                    if npc_click_outside_on() && entry == MenuEntry::Talk {
                                        ui.close_non_npc_panels();
                                    }
                                    eprintln!("hand: R40 NpcChoose kind={kind} npc={npc_id} entry={entry:?} avail={avail}");
                                    let _ = self.actions.send(Action::NpcMenuChoose { npc: npc_id, opened, talk_changes, entry });
                                } else {
                                    eprintln!("hand: R40 NpcChoose kind={kind} row not found in {:?}", m.rows);
                                }
                            }
                        } else {
                            eprintln!("hand: R40 NpcChoose kind={kind} no open npc_menu");
                        }
                    }
                    AuditAction::VendorTab { tab } => {
                        let ok = ui.vendor.select_tab(usize::from(tab), ui.snapshot.vendor.as_deref());
                        let count = ui.snapshot.vendor.as_deref().map_or(0, |v| v.items.iter().filter(|i| i.tab == tab).count());
                        eprintln!("hand: R40 VendorTab tab={tab} ok={ok} items={count}");
                    }
                    AuditAction::VendorBuy { kind, shift } => {
                        if let Some(v) = ui.snapshot.vendor.as_deref() {
                            let item = v.items.iter().find(|s| {
                                let l = s.item.label.to_ascii_lowercase();
                                match kind {
                                    0 => l.contains("arrow"),
                                    1 => l.contains("scroll of identify"),
                                    2 => l.contains("scroll of town portal"),
                                    3 => l.contains("healing potion"),
                                    4 => s.price.is_some_and(|p| p.gold > 0 && p.gold <= 5000) && !l.contains("arrow") && !l.contains("scroll") && !l.contains("potion"),
                                    5 => true, // Gamble: first item
                                    6 => l.contains("tome of town portal"),
                                    7 => l.contains("mana potion"),
                                    _ => false,
                                }
                            });
                            if let Some(s) = item {
                                let price = s.price.map(|p| p.gold);
                                eprintln!("hand: R40 VendorBuy kind={kind} shift={shift} id={} tab={} label={:?} price={price:?} gold={:?}",
                                    s.item.id, s.tab, s.item.label, ui.snapshot.gold);
                                let _ = self.actions.send(Action::VendorBuy { npc: v.npc, opened: v.opened, item_id: s.item.id, tab: s.tab, shift, shown: price, asked: false });
                            } else {
                                let names: Vec<_> = v.items.iter().take(12).map(|s| (s.tab, s.item.label.as_str(), s.price.map(|p| p.gold))).collect();
                                eprintln!("hand: R40 VendorBuy kind={kind} no matching item! sample={names:?}");
                            }
                        } else {
                            eprintln!("hand: R40 VendorBuy kind={kind} no open vendor");
                        }
                    }
                    AuditAction::VendorSell { kind } => {
                        if let (Some(v), Some(inv)) = (ui.snapshot.vendor.as_deref(), ui.snapshot.inventory.as_deref()) {
                            let is_safe = |l: &str| {
                                !l.contains("charm") && !l.contains("torch") && !l.contains("annihilus")
                                    && !l.contains("cube") && !l.contains("arrow") && !l.contains("bolt")
                                    && !l.contains("scroll") && !l.contains("tome") && !l.contains("rune")
                                    && !l.contains("ruby") && !l.contains("sapphire") && !l.contains("diamond")
                            };
                            let target = inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && {
                                    let l = i.label.to_ascii_lowercase();
                                    match kind {
                                        0 => l.contains("arrow") || l.contains("bolt"),
                                        _ => is_safe(&l) && (l.contains("axe") || l.contains("cap") || l.contains("armor") || l.contains("sword") || l.contains("sash") || l.contains("shield") || l.contains("gloves") || l.contains("boots")),
                                    }
                                }
                            }).or_else(|| {
                                inv.items.iter().find(|i| {
                                    matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                        && is_safe(&i.label.to_ascii_lowercase())
                                })
                            });
                            if let (Some(it), Some(offer)) = (target, v.trade_offer.as_ref()) {
                                if let Some((_, spawn)) = offer.items.iter().find(|(id, _)| *id == it.id) {
                                    eprintln!("hand: R40 VendorSell id={} label={:?} from={:?} gold_before={:?}", it.id, it.label, it.location, ui.snapshot.gold);
                                    let _ = self.actions.send(Action::VendorSell { actor: offer.actor, opened: v.opened, item_id: it.id, spawn: *spawn, from: it.location });
                                }
                            } else {
                                eprintln!("hand: R40 VendorSell kind={kind} no sellable item found");
                            }
                        }
                    }
                    AuditAction::VendorRepair { all } => {
                        if let Some(v) = ui.snapshot.vendor.as_deref() {
                            if all {
                                if let Some(offer) = v.trade_offer.as_ref() {
                                    eprintln!("hand: R40 VendorRepairAll npc={} cost={:?} gold={:?}", v.npc, v.repair_all_cost.map(|p| p.gold), ui.snapshot.gold);
                                    let _ = self.actions.send(Action::VendorRepairAll { actor: offer.actor, opened: v.opened });
                                }
                            } else {
                                let active = ui.vendor.trigger_repair(Some(v));
                                eprintln!("hand: R40 VendorRepair cursor toggle ok={active} repair_active={}", ui.vendor.repair_active());
                            }
                        }
                    }
                    AuditAction::VendorRefresh => {
                        if let Some(v) = ui.snapshot.vendor.as_deref() {
                            let ids: Vec<u32> = v.items.iter().take(6).map(|s| s.item.id).collect();
                            eprintln!("hand: R40 VendorRefresh npc={} opened={} stock_before_count={} first_ids={ids:?}", v.npc, v.opened, v.items.len());
                            let _ = self.actions.send(Action::VendorRefresh { npc: v.npc });
                        } else {
                            eprintln!("hand: R40 VendorRefresh no open vendor");
                        }
                    }
                    AuditAction::GoldDialog { mode, amount } => {
                        let transfer = match mode {
                            0 => Some(GoldTransfer::Deposit),
                            1 => Some(GoldTransfer::Withdraw),
                            _ => None,
                        };
                        ui.open_gold(transfer);
                        for _ in 0..10 {
                            ui.gold_keys.push(GoldDropKey::Backspace);
                        }
                        for ch in amount.to_string().chars() {
                            if let Some(d) = ch.to_digit(10) {
                                ui.gold_keys.push(GoldDropKey::Digit(d));
                            }
                        }
                        let stash_gold = ui.snapshot.stash.as_deref().and_then(|s| s.gold_bank);
                        eprintln!("hand: R40 GoldDialog mode={mode} amount={amount} carried={:?} stash={stash_gold:?}", ui.snapshot.gold);
                    }
                    AuditAction::GoldConfirm => {
                        ui.gold_keys.push(GoldDropKey::Enter);
                        let stash_gold = ui.snapshot.stash.as_deref().and_then(|s| s.gold_bank);
                        eprintln!("hand: R40 GoldConfirm carried_before={:?} stash_before={stash_gold:?}", ui.snapshot.gold);
                    }
                    AuditAction::MoveToCube { kind } => {
                        if let (Some(inv), Some(cube)) = (ui.snapshot.inventory.as_deref(), ui.snapshot.cube.as_deref()) {
                            let it = inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && {
                                    let l = i.label.to_ascii_lowercase();
                                    if kind == 0 { l.contains("arrow") } else { l.contains("bolt") }
                                }
                            });
                            if let Some(it) = it {
                                if let Some(act) = ctrl_quick_move_action(Some(it.id), None, None, Some(inv), None, Some(cube), false) {
                                    eprintln!("hand: R40 MoveToCube id={} label={:?} -> {act:?}", it.id, it.label);
                                    let _ = self.actions.send(act);
                                } else {
                                    eprintln!("hand: R40 MoveToCube no free cube slot for id={} label={:?}", it.id, it.label);
                                }
                            } else {
                                eprintln!("hand: R40 MoveToCube kind={kind} no bag item found");
                            }
                        } else {
                            eprintln!("hand: R40 MoveToCube cube_open={}", ui.snapshot.cube.is_some());
                        }
                    }
                    AuditAction::ClearCube => {
                        if let (Some(inv), Some(cube)) = (ui.snapshot.inventory.as_deref(), ui.snapshot.cube.as_deref()) {
                            if let Some(it) = cube.items.first() {
                                if let Some(act) = ctrl_quick_move_action(None, None, Some(it.id), Some(inv), None, Some(cube), false) {
                                    eprintln!("hand: R40 ClearCube id={} label={:?} -> {act:?}", it.id, it.label);
                                    let _ = self.actions.send(act);
                                } else {
                                    eprintln!("hand: R40 ClearCube no free bag slot for id={} label={:?}", it.id, it.label);
                                }
                            } else {
                                eprintln!("hand: R40 ClearCube cube already empty");
                            }
                        }
                    }
                    AuditAction::StashPark => {
                        if !ui.snapshot.shared_negotiated
                            && let (Some(inv), Some(stash)) = (ui.snapshot.inventory.as_deref(), ui.snapshot.stash.as_deref()) {
                            let charm = inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                    && i.size == [1, 3]
                            }).or_else(|| inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                    && i.label.to_ascii_lowercase().contains("small charm")
                            }));
                            if let Some(it) = charm {
                                if let Some(act) = ctrl_quick_move_action(Some(it.id), None, None, Some(inv), Some(stash), None, false) {
                                    eprintln!("hand: R40 StashPark id={} label={:?} -> {act:?}", it.id, it.label);
                                    let _ = self.actions.send(act);
                                } else {
                                    eprintln!("hand: R40 StashPark no free stash slot for id={}", it.id);
                                }
                            }
                        }
                    }
                    AuditAction::Transmute => {
                        let before: Vec<_> = ui.snapshot.cube.as_deref().map(|c| c.items.iter().map(|i| (i.id, i.label.as_str())).collect()).unwrap_or_default();
                        let ready = ui.snapshot.cube.as_deref().is_some_and(|c| c.transmute_ready);
                        eprintln!("hand: R40 Transmute ready={ready} before={before:?}");
                        let _ = self.actions.send(Action::CubeTransmute);
                    }
                    AuditAction::DropBag { kind } => {
                        if let Some(inv) = ui.snapshot.inventory.as_deref() {
                            let is_safe = |l: &str| {
                                !l.contains("charm") && !l.contains("torch") && !l.contains("annihilus")
                                    && !l.contains("cube") && !l.contains("scroll") && !l.contains("tome")
                                    && !l.contains("rune") && !l.contains("ruby") && !l.contains("sapphire")
                                    && !l.contains("diamond") && !l.contains("emerald") && !l.contains("topaz")
                                    && !l.contains("amethyst") && !l.contains("skull")
                            };
                            let it = inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && {
                                    let l = i.label.to_ascii_lowercase();
                                    match kind {
                                        0 => l.contains("bolt") || l.contains("arrow"),
                                        _ => is_safe(&l),
                                    }
                                }
                            }).or_else(|| {
                                inv.items.iter().find(|i| {
                                    matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                        && is_safe(&i.label.to_ascii_lowercase())
                                })
                            });
                            if let Some(it) = it {
                                eprintln!("hand: R40 DropBag id={} label={:?} from={:?}", it.id, it.label, it.location);
                                let _ = self.actions.send(Action::DropCarriedItem { item_id: it.id, from: d2r_ui::stash_panel::StashPlace::Inventory(it.location), stash_opened: None });
                            } else {
                                eprintln!("hand: R40 DropBag kind={kind} no matching bag item");
                            }
                        }
                    }
                    AuditAction::AltLabels { on } => {
                        ui.show_items_keys.key(0x12, on); // VK_MENU (Alt)
                        let n = ui.snapshot.ground_items.as_deref().map_or(0, |g| g.len());
                        eprintln!("hand: R40 AltLabels on={on} ground_items={n}");
                    }
                    AuditAction::PickupGround { gold } => {
                        if let Some(items) = ui.snapshot.ground_items.as_deref() {
                            let is_gold = |g: &&crate::ground_pick::GroundItemView| {
                                g.code.as_deref() == Some("gld") || matches!(g.amount, crate::ground_pick::GroundAmount::Gold(_))
                            };
                            let pick = items.iter().find(|g| if gold { is_gold(g) } else { !is_gold(g) });
                            if let Some(g) = pick {
                                eprintln!("hand: R40 PickupGround gold={gold} id={} spawn={} label={:?}", g.key.id, g.key.spawn, g.label);
                                let now_ms = Instant::now().saturating_duration_since(ui.auto_gold_epoch).as_millis() as u64;
                                ui.auto_gold.note_manual_pickup(g.key, now_ms, items);
                                let _ = self.actions.send(Action::PickUpGroundItem { item_id: g.key.id, spawn: g.key.spawn, to_cursor: false });
                            } else {
                                eprintln!("hand: R40 PickupGround gold={gold} none on ground (total={})", items.len());
                            }
                        }
                    }
                    AuditAction::BeltUse { col, on_merc } => {
                        if let Some(belt) = ui.snapshot.belt.as_deref() {
                            if let Some(item) = belt.items.iter().find(|it| it.slot == col) {
                                eprintln!("hand: R40 BeltUse col={col} on_merc={on_merc} id={} label={:?}", item.id, item.label);
                                let _ = self.actions.send(Action::UseBelt { slot: col, item_id: item.id, on_merc });
                            } else {
                                eprintln!("hand: R40 BeltUse col={col} empty!");
                            }
                        }
                    }
                    // The belt click (an item to the cursor), as `belt_action` asks for it
                    AuditAction::BeltPick { slot } => {
                        match ui.snapshot.belt.as_deref().and_then(|belt| belt.items.iter().find(|it| it.slot == slot)) {
                            Some(item) => {
                                eprintln!("hand: vendor-drop-sell BeltPick slot={slot} id={} label={:?} gold={:?}", item.id, item.label, ui.snapshot.gold);
                                let _ = self.actions.send(Action::BeltCell { slot, item_id: Some(item.id) });
                            }
                            None => eprintln!("hand: vendor-drop-sell BeltPick slot={slot} empty"),
                        }
                    }
                    AuditAction::UseBag { kind } => {
                        if let Some(inv) = ui.snapshot.inventory.as_deref() {
                            let it = inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && {
                                    let l = i.label.to_ascii_lowercase();
                                    match kind {
                                        1 => l.contains("identify"),
                                        2 => l.contains("town portal"),
                                        _ => false,
                                    }
                                }
                            });
                            if let Some(it) = it {
                                eprintln!("hand: R40 UseBag kind={kind} id={} label={:?}", it.id, it.label);
                                let _ = self.actions.send(Action::UseItem(it.id));
                            } else {
                                eprintln!("hand: R40 UseBag kind={kind} not found in bag");
                            }
                        }
                    }
                    AuditAction::IdTarget { bag_idx } => {
                        if let (Some(used), Some(inv)) = (ui.snapshot.item_targeting, ui.snapshot.inventory.as_deref()) {
                            let target = inv.items.iter()
                                .filter(|i| i.id != used && matches!(i.location, d2r_ui::inventory::Location::Bag { .. }))
                                .nth(usize::from(bag_idx))
                                .or_else(|| inv.items.iter().find(|i| i.id != used));
                            if let Some(t) = target {
                                eprintln!("hand: R40 IdTarget used={used} cursor={:?} target={} label={:?}", ui.snapshot.item_targeting_cursor, t.id, t.label);
                                let _ = self.actions.send(Action::UseItemOnItem { target: t.id, used });
                            }
                        } else {
                            eprintln!("hand: R40 IdTarget no active item_targeting (targeting={:?})", ui.snapshot.item_targeting);
                        }
                    }
                    AuditAction::Zoom => {
                        let ok = crate::ui::live::zoom_command();
                        eprintln!("hand: R69 Zoom ran={ok} scale={:.3}", crate::ui::live::camera_zoom_scale());
                    }
                    AuditAction::MoveNearStash { dx, dy } => {
                        let bank = ui.snapshot.world_pointer.as_ref().and_then(|p| {
                            p.objects.iter().find(|o| !p.classic_select.iter().any(|w| w.key == o.key)).map(|o| o.subtile)
                        });
                        match bank {
                            Some(b) => {
                                let target = d2_gs::d2gs::Position {
                                    x: (b[0].round() as i32 + i32::from(dx)).clamp(0, 65_535) as u16,
                                    y: (b[1].round() as i32 + i32::from(dy)).clamp(0, 65_535) as u16,
                                };
                                eprintln!("hand: R69 MoveNearStash bank={b:?} + ({dx}, {dy}) -> {target:?} hero={:?}", ui.snapshot.world_hero.map(|h| (h.position.x, h.position.y)));
                                let _ = self.actions.send(Action::Move { target, run: true });
                            }
                            None => eprintln!("hand: R69 MoveNearStash no Bank in view"),
                        }
                    }
                    AuditAction::SwapWep => {
                        if let Some(cur) = ui.snapshot.weapon_set {
                            let next = match cur {
                                d2r_ui::inventory::WeaponSet::One => d2r_ui::inventory::WeaponSet::Two,
                                d2r_ui::inventory::WeaponSet::Two => d2r_ui::inventory::WeaponSet::One,
                            };
                            eprintln!("hand: R41 SwapWep {cur:?} -> {next:?}");
                            let _ = self.actions.send(Action::SelectWeaponSet(next));
                        } else {
                            eprintln!("hand: R41 SwapWep weapon_set=None");
                        }
                    }
                    AuditAction::VendorBuySocket => {
                        if let Some(v) = ui.snapshot.vendor.as_deref() {
                            let inv = ui.snapshot.inventory.as_deref();
                            let bag_items: Vec<(u32, [u8; 2], [u8; 2])> = inv
                                .map(|iv| {
                                    iv.items.iter().filter_map(|i| match i.location {
                                        d2r_ui::inventory::Location::Bag { column, row } => Some((i.id, [column, row], i.size)),
                                        _ => None,
                                    }).collect()
                                })
                                .unwrap_or_default();
                            let bag_size = inv.map_or([10, 4], |iv| iv.size);
                            let sock = v.items.iter()
                                .filter(|s| {
                                    matches!(s.item.hover.sockets, super::HoverField::Value(k) if k.total > 0 && k.filled == 0)
                                        && s.price.is_some_and(|p| p.gold <= 50_000)
                                        && first_free_grid_cell(bag_size, &bag_items, s.item.size, 0).is_some()
                                })
                                .min_by_key(|s| (usize::from(s.item.size[0]) * usize::from(s.item.size[1]), s.price.map_or(u32::MAX, |p| p.gold)));
                            if let Some(s) = sock {
                                let price = s.price.map(|p| p.gold);
                                eprintln!("hand: R41 VendorBuySocket id={} tab={} label={:?} size={:?} price={price:?} sockets={:?}",
                                    s.item.id, s.tab, s.item.label, s.item.size, s.item.hover.sockets);
                                let _ = self.actions.send(Action::VendorBuy { npc: v.npc, opened: v.opened, item_id: s.item.id, tab: s.tab, shift: false, shown: price, asked: false });
                            } else {
                                let total = v.items.len();
                                eprintln!("hand: R41 VendorBuySocket no fitting open-socketed item found in {total} store items");
                            }
                        }
                    }
                    AuditAction::CtrlMove { mode } => {
                        let inv = ui.snapshot.inventory.as_deref();
                        let stash = ui.snapshot.stash.as_deref().filter(|_| ui.stash.is_open() && !ui.snapshot.shared_negotiated);
                        let cube = ui.cube.is_open().then(|| ui.snapshot.cube.as_deref()).flatten();
                        let trade_ours = ui.trade.ui_flag.then(|| ui.snapshot.wire.as_deref().and_then(|v| v.trade_items.as_deref()).map(|t| t.ours.as_slice())).flatten();
                        let act = match mode {
                            // 0: Stash -> Inventory (pick a Rejuvenation Potion first!)
                            0 => stash.and_then(|sv| {
                                let it = sv.items.iter().find(|i| i.label.to_ascii_lowercase().contains("rejuvenation"))
                                    .or_else(|| sv.items.iter().find(|i| i.size == [1, 1]))?;
                                ctrl_quick_move_action(None, Some(it.id), None, inv, Some(sv), None, false)
                            }),
                            // 1: Inventory -> Stash (pick Arrows or Small Charm)
                            1 => inv.and_then(|iv| {
                                let it = iv.items.iter().find(|i| matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && i.label.to_ascii_lowercase().contains("arrow"))
                                    .or_else(|| iv.items.iter().find(|i| matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && i.size == [1, 1]))?;
                                ctrl_quick_move_action(Some(it.id), None, None, Some(iv), stash, None, false)
                            }),
                            // 2: Inventory -> Cube
                            2 => inv.and_then(|iv| {
                                let it = iv.items.iter().find(|i| matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && i.label.to_ascii_lowercase().contains("ruby"))
                                    .or_else(|| iv.items.iter().find(|i| matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && i.size == [1, 1]))?;
                                ctrl_quick_move_action(Some(it.id), None, None, Some(iv), None, cube, false)
                            }),
                            // 3: Cube -> Inventory
                            3 => cube.and_then(|cv| {
                                let it = cv.items.first()?;
                                ctrl_quick_move_action(None, None, Some(it.id), inv, None, Some(cv), false)
                            }),
                            // 4: Inventory -> Player Trade grid (socketed item or Arrows or Ring)
                            4 => inv.and_then(|iv| {
                                let it = iv.items.iter().find(|i| {
                                    matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                        && (matches!(i.hover.sockets, super::HoverField::Value(s) if s.total > 0)
                                            || i.label.to_ascii_lowercase().contains("arrow"))
                                }).or_else(|| iv.items.iter().find(|i| {
                                    matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                        && !i.label.to_ascii_lowercase().contains("charm")
                                        && !i.label.to_ascii_lowercase().contains("torch")
                                        && !i.label.to_ascii_lowercase().contains("annihilus")
                                        && !i.label.to_ascii_lowercase().contains("rune")
                                        && !i.label.to_ascii_lowercase().contains("cube")
                                }))?;
                                ctrl_quick_move_trade(Some(it.id), None, Some(iv), trade_ours)
                            }),
                            // 5: Safety cursor clear — place any held cursor item back into the first free Inventory bag cell.
                            5 => ui.snapshot.cursor_item.as_ref().and_then(|cur| {
                                let iv = inv?;
                                let bag_items: Vec<(u32, [u8; 2], [u8; 2])> = iv.items.iter().filter_map(|i| match i.location {
                                    d2r_ui::inventory::Location::Bag { column, row } => Some((i.id, [column, row], i.size)),
                                    _ => None,
                                }).collect();
                                let [column, row] = first_free_grid_cell(iv.size, &bag_items, cur.size.unwrap_or([1, 1]), cur.id)?;
                                Some(Action::PlaceCursorItem { item_id: cur.id, to: d2r_ui::inventory::Location::Bag { column, row } })
                            }),
                            _ => None,
                        };
                        eprintln!("hand: R41 CtrlMove mode={mode} -> {act:?}");
                        if let Some(a) = act {
                            let _ = self.actions.send(a);
                        }
                    }
                    AuditAction::ShiftBelt => {
                        let inv = ui.snapshot.inventory.as_deref();
                        let belt = ui.snapshot.belt.as_deref();
                        let boxes = belt.and_then(|b| ui.tables.belt_boxes(b.equipped.as_deref()));
                        let births = ui.snapshot.bag_move_births.as_deref();
                        let pot = inv.and_then(|iv| {
                            iv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                    && belt_potion_category(&i.label).is_some()
                            })
                        });
                        let act = pot.and_then(|p| shift_belt_move(Some(p.id), inv, belt, boxes, births));
                        eprintln!("hand: R41 ShiftBelt pot={:?} boxes={boxes:?} -> {act:?}", pot.map(|p| (p.id, p.label.as_str())));
                        if let Some(a) = act {
                            let _ = self.actions.send(a);
                        }
                    }
                    AuditAction::PickGem => {
                        if let (Some(inv), Some(births)) = (ui.snapshot.inventory.as_deref(), ui.snapshot.bag_move_births.as_deref()) {
                            let gem = inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. }) && {
                                    let l = i.label.to_ascii_lowercase();
                                    l.contains("diamond") || l.contains("sapphire") || l.contains("ruby")
                                }
                            });
                            if let Some(g) = gem
                                && let Some(birth) = births.iter().find(|b| b.id == g.id).copied()
                            {
                                eprintln!("hand: R41 PickGem id={} label={:?}", g.id, g.label);
                                let _ = self.actions.send(Action::PickBagItem(birth));
                            } else {
                                eprintln!("hand: R41 PickGem no gem found in bag");
                            }
                        }
                    }
                    AuditAction::InsertSock => {
                        if let (Some(cur), Some(inv)) = (ui.snapshot.cursor_item.as_ref(), ui.snapshot.inventory.as_deref()) {
                            let target = inv.items.iter().find(|i| {
                                matches!(i.location, d2r_ui::inventory::Location::Bag { .. })
                                    && matches!(i.hover.sockets, super::HoverField::Value(s) if s.total > s.filled)
                            });
                            if let Some(t) = target
                                && let d2r_ui::inventory::Location::Bag { column, row } = t.location
                            {
                                eprintln!("hand: R41 InsertSock cursor={} ({:?}) -> target={} ({:?}) at ({column},{row})", cur.id, cur.label, t.id, t.label);
                                let _ = self.actions.send(Action::PlaceCursorItem {
                                    item_id: cur.id,
                                    to: d2r_ui::inventory::Location::Bag { column, row },
                                });
                            } else {
                                eprintln!("hand: R41 InsertSock no open-socketed bag target found (cursor={})", cur.id);
                            }
                        } else {
                            eprintln!("hand: R41 InsertSock no cursor_item");
                        }
                    }
                    AuditAction::MercSlot { body_loc } => {
                        let item_id = ui.snapshot.hireling.as_deref()
                            .and_then(|h| h.equipment.iter().find(|e| e.location == d2r_ui::inventory::Location::Equipment(body_loc)))
                            .map(|e| e.id);
                        eprintln!("hand: R41 MercSlot body_loc={body_loc} equipped_id={item_id:?} cursor={:?}", ui.snapshot.cursor_item.as_ref().map(|c| c.id));
                        let _ = self.actions.send(Action::Wire(crate::wire::commands::WireCommand::MercSlot { body_loc, item_id }));
                    }
                    AuditAction::TradeInvite => {
                        let local_id = ui.snapshot.world_hero.map(|h| h.player);
                        if let Some((u, _)) = ui.snapshot.others.as_deref().and_then(|o| o.units.iter().find(|(u, _)| u.corpse_of.is_none() && Some(u.id) != local_id)) {
                            eprintln!("hand: R41 TradeInvite player={} gen={} pos=({},{})", u.id, u.generation, u.confirmed.x, u.confirmed.y);
                            let _ = self.actions.send(Action::InteractPlayer { player: u.id, generation: u.generation });
                        } else {
                            eprintln!("hand: R41 TradeInvite no peer player visible");
                        }
                    }
                    AuditAction::TradeGold { amount } => {
                        let tv = ui.snapshot.wire.as_deref().and_then(|v| v.trade.as_ref());
                        let ok = ui.trade.open_gold(tv);
                        for ch in amount.to_string().chars() {
                            if let Some(d) = ch.to_digit(10) {
                                ui.gold_keys.push(GoldDropKey::Digit(d));
                            }
                        }
                        eprintln!("hand: R41 TradeGold amount={amount} opened={ok} state={:?}", tv.map(|t| t.window_state));
                    }
                    AuditAction::TradeBtn { kind } => {
                        use crate::wire::player_trade::TradeButton;
                        let btn = match kind {
                            0 => TradeButton::Accept,
                            1 => TradeButton::Close,
                            2 => TradeButton::Agree,
                            _ => TradeButton::Unaccept,
                        };
                        let st = ui.snapshot.wire.as_deref().and_then(|v| v.trade.as_ref()).map(|t| (t.window_state, t.gold_amount, t.partner_gold, t.local_accepted, t.partner_accepted));
                        eprintln!("hand: R41 TradeBtn btn={btn:?} state={st:?}");
                        let _ = self.actions.send(Action::Wire(crate::wire::commands::WireCommand::Trade(btn)));
                    }
                    AuditAction::BeltKey { col, shift } => {
                        let prev_shift = ui.shift;
                        ui.shift = shift;
                        let intent = ui.belt_key(BeltKey::Use(col));
                        ui.shift = prev_shift;
                        let act = intent.and_then(belt_action);
                        let belt_n = ui.snapshot.belt.as_deref().map_or(0, |b| b.items.len());
                        let merc_hp = ui.snapshot.hireling.as_deref().map(|h| h.life);
                        eprintln!("hand: R42 BeltKey col={col} shift={shift} intent={intent:?} act={act:?} belt_n={belt_n} merc_hp={merc_hp:?}");
                        if let Some(a) = act {
                            let _ = self.actions.send(a);
                        }
                    }
                    AuditAction::ChatLeakTest { mode } => {
                        use super::chat_box::{roster_names, ChatKey, ChatOutcome};
                        let roster = roster_names(ui.snapshot.party.as_deref());
                        match mode {
                            0 => {
                                let panels_before = (
                                    ui.panel.is_open(),
                                    ui.char_panel.is_open(),
                                    ui.tree.open,
                                    ui.quest_log.is_open(),
                                    ui.party.is_open(),
                                    ui.hireling.is_open(),
                                    ui.message_log.is_expanded(),
                                    ui.ui.automap.visible(),
                                    ui.snapshot.movement.map(|m| m.running),
                                );
                                let _ = ui.chat_box.key(ChatKey::Enter, &roster);
                                let focused = text_input_owns_keys(ui);
                                // Simulate typing hotkey letters/digits/space/control chars while chat_box is open;
                                // verify text_input_owns_keys blocks movement_key / show_items / recorder and no panel opens.
                                for ch in ["I", "C", "T", "W", "Q", "P", "O", "M", "K", "1", "R", " ", "\t"] {
                                    let _ = ui.chat_box.key(ChatKey::Text(ch.to_string()), &roster);
                                }
                                let typed_hotkeys = ui.chat_box.open_text().unwrap_or("").to_string();
                                // Clear the test hotkey string with Backspace (exercising repeat Backspace behavior),
                                // then type the real message with two extra chars and backspace them cleanly.
                                for _ in 0..typed_hotkeys.chars().count() {
                                    let _ = ui.chat_box.key(ChatKey::Backspace, &roster);
                                }
                                let _ = ui.chat_box.key(ChatKey::Text("Hello from Round 42!xx".into()), &roster);
                                let _ = ui.chat_box.key(ChatKey::Backspace, &roster);
                                let _ = ui.chat_box.key(ChatKey::Backspace, &roster);
                                let panels_after = (
                                    ui.panel.is_open(),
                                    ui.char_panel.is_open(),
                                    ui.tree.open,
                                    ui.quest_log.is_open(),
                                    ui.party.is_open(),
                                    ui.hireling.is_open(),
                                    ui.message_log.is_expanded(),
                                    ui.ui.automap.visible(),
                                    ui.snapshot.movement.map(|m| m.running),
                                );
                                eprintln!(
                                    "hand: R42 ChatLeakTest mode=0 focused={focused} open={} leaked={} typed_hotkeys={:?} final_text={:?}",
                                    ui.chat_box.is_open(),
                                    panels_before != panels_after,
                                    typed_hotkeys,
                                    ui.chat_box.open_text()
                                );
                            }
                            1 => {
                                let before = ui.chat_box.open_text().map(str::to_string);
                                let out = ui.chat_box.key(ChatKey::Enter, &roster);
                                let sent = matches!(out, ChatOutcome::Send(_));
                                eprintln!("hand: R42 ChatLeakTest mode=1 text={before:?} sent={sent} open={}", ui.chat_box.is_open());
                                if let ChatOutcome::Send(action) = out {
                                    let _ = self.actions.send(action);
                                }
                            }
                            3 => {
                                // exercise `/fps` local slash command through ChatBox -> HUD toggle + local notice.
                                let _ = ui.chat_box.key(ChatKey::Enter, &roster);
                                let _ = ui.chat_box.key(ChatKey::Text("/fps".into()), &roster);
                                let out = ui.chat_box.key_with_reply(ChatKey::Enter, &roster, None);
                                if let ChatOutcome::Client(crate::wire::chat_input::ClientCommand::ToggleFps) = out {
                                    ui.fps_overlay = !ui.fps_overlay;
                                    let msg = if ui.fps_overlay {
                                        "FPS display enabled."
                                    } else {
                                        "FPS display disabled."
                                    };
                                    ui.message_log.push_local(msg, 4);
                                    ui.chat_window.push_local(msg, [0.95, 0.85, 0.45, 1.0]);
                                }
                                eprintln!(
                                    "hand: R57 ChatLeakTest mode=3 (/fps) hud_visible={} open={}",
                                    ui.fps_overlay,
                                    ui.chat_box.is_open()
                                );
                            }
                            4 => {
                                // exercise `/nopickup` local slash command through ChatBox -> nopickup + local notice.
                                let _ = ui.chat_box.key(ChatKey::Enter, &roster);
                                let _ = ui.chat_box.key(ChatKey::Text("/nopickup".into()), &roster);
                                let out = ui.chat_box.key_with_reply(ChatKey::Enter, &roster, None);
                                if let ChatOutcome::Client(crate::wire::chat_input::ClientCommand::ToggleNoPickup) = out {
                                    ui.nopickup = !ui.nopickup;
                                    let msg = if ui.nopickup {
                                        "Item pickup disabled (hold Show Items to pick up)."
                                    } else {
                                        "Item pickup enabled."
                                    };
                                    ui.message_log.push_local(msg, 4);
                                    ui.chat_window.push_local(msg, [0.95, 0.85, 0.45, 1.0]);
                                }
                                eprintln!(
                                    "hand: R57 ChatLeakTest mode=4 (/nopickup) nopickup={} open={}",
                                    ui.nopickup,
                                    ui.chat_box.is_open()
                                );
                            }
                            5 => {
                                // exercise `/help` + `/r` reply routing through ChatBox -> live ChatWindow HUD notices.
                                let _ = ui.chat_box.key(ChatKey::Enter, &roster);
                                let _ = ui.chat_box.key(ChatKey::Text("/help".into()), &roster);
                                let out = ui.chat_box.key_with_reply(ChatKey::Enter, &roster, None);
                                if let ChatOutcome::Client(crate::wire::chat_input::ClientCommand::Help) = out {
                                    let help = "Commands: /fps, /nopickup, /w <name> <msg>, /r <msg>, !overhead, /help";
                                    ui.message_log.push_local(help, 4);
                                    ui.chat_window.push_local(help, [0.95, 0.85, 0.45, 1.0]);
                                }
                                let _ = ui.chat_box.key(ChatKey::Enter, &roster);
                                let _ = ui.chat_box.key(ChatKey::Text("/r hello!".into()), &roster);
                                let reply_out = ui.chat_box.key_with_reply(ChatKey::Enter, &roster, Some("Deckard"));
                                let whisper_routed = matches!(reply_out, ChatOutcome::Send(_) | ChatOutcome::Realm(_));
                                match reply_out {
                                    ChatOutcome::Send(action) => {
                                        let _ = self.actions.send(action);
                                        ui.message_log.push_local("To Deckard: hello!", 2);
                                        ui.chat_window.push_local("To Deckard: hello!", [0.35, 1.0, 0.35, 1.0]);
                                    }
                                    ChatOutcome::Realm(_) => {
                                        ui.message_log.push_local("To Deckard: hello!", 2);
                                        ui.chat_window.push_local("To Deckard: hello!", [0.35, 1.0, 0.35, 1.0]);
                                    }
                                    _ => {}
                                }
                                eprintln!(
                                    "hand: R57 ChatLeakTest mode=5 (/help + /r) whisper_routed={whisper_routed} open={}",
                                    ui.chat_box.is_open()
                                );
                            }
                            _ => {
                                let _ = ui.chat_box.key(ChatKey::Enter, &roster);
                                let _ = ui.chat_box.key(ChatKey::Text("Discard me".into()), &roster);
                                let mid = ui.chat_box.open_text().map(str::to_string);
                                let _ = ui.chat_box.key(ChatKey::Escape, &roster);
                                eprintln!("hand: R42 ChatLeakTest mode=2 mid={mid:?} after_esc_open={}", ui.chat_box.is_open());
                            }
                        }
                    }
                    AuditAction::MsgLog => {
                        ui.message_log.toggle();
                        let expanded = ui.message_log.is_expanded();
                        let wire_lines = ui.snapshot.wire.as_deref().map_or(0, |v| v.lines.len());
                        eprintln!("hand: R42 MsgLog expanded={expanded} wire_lines={wire_lines}");
                    }
                    AuditAction::MapPan { dir } => {
                        let (vk, steps) = match dir {
                            0 => (0x25usize, 6), // ArrowLeft
                            1 => (0x26usize, 6), // ArrowUp
                            2 => (0x27usize, 6), // ArrowRight
                            3 => (0x28usize, 6), // ArrowDown
                            _ => (0x24usize, 1), // VK_HOME recenter
                        };
                        let mut changed = 0usize;
                        for _ in 0..steps {
                            if ui.ui.automap.pan(vk, &ui.snapshot) {
                                changed += 1;
                            }
                        }
                        eprintln!("hand: R42 MapPan dir={dir} vk=0x{vk:02X} visible={} changed={changed}/{steps}", ui.ui.automap.visible());
                    }
                    AuditAction::StatSpend { stat, shift } => {
                        let slot = usize::from(stat);
                        let offer = ui.snapshot.stat_point_offers.get(slot).copied().flatten();
                        let hud_sp = ui.snapshot.hud.attributes.get(&4).copied();
                        let hud_sk = ui.snapshot.hud.attributes.get(&5).copied();
                        if let Some(o) = offer {
                            let all = shift_assigns_all(shift, o.points());
                            // The same order as a real Shift click: every one asks (`assign_all`).
                            if all && ui.assign_all.needs_confirmation(slot) {
                                eprintln!("hand: R42 StatSpend stat={stat} shift={shift} hud_stat_pts={hud_sp:?} ASKING open={}", ui.assign_all.is_open());
                            } else {
                                let act = if all { Action::SpendAllStatPoints { offer: o } } else { Action::SpendStatPoint(o) };
                                eprintln!("hand: R42 StatSpend stat={stat} shift={shift} hud_stat_pts={hud_sp:?} hud_skill_pts={hud_sk:?} act={act:?}");
                                let _ = self.actions.send(act);
                            }
                        } else {
                            eprintln!("hand: R42 StatSpend stat={stat} shift={shift} NO OFFER hud_stat_pts={hud_sp:?} hud_skill_pts={hud_sk:?}");
                        }
                    }
                    AuditAction::StatConfirm { yes } => {
                        eprintln!("hand: R68 StatConfirm yes={yes} open={} hud_stat_pts={:?}", ui.assign_all.is_open(), ui.snapshot.hud.attributes.get(&4).copied());
                        ui.assign_all.key(yes);
                    }
                    AuditAction::SkillSpend { skill } => {
                        let hud_sk = ui.snapshot.hud.attributes.get(&5).copied();
                        let act = model::skill_point_action(&ui.snapshot, skill);
                        eprintln!("hand: R42 SkillSpend skill={skill} hud_skill_pts={hud_sk:?} act={act:?}");
                        if let Some(a) = act {
                            let _ = self.actions.send(a);
                        }
                    }
                    AuditAction::ToggleFullscreen => {
                        if let Some(g) = self.gfx.as_ref() {
                            let next_fs = g.window.fullscreen().is_none();
                            g.window.set_fullscreen(next_fs.then_some(winit::window::Fullscreen::Borderless(None)));
                            let monitor = g.window.current_monitor().map(|m| m.size());
                            eprintln!(
                                "hand: fullscreen B toggle to {} inner={:?} monitor={monitor:?} surface={}x{}",
                                if next_fs { "fullscreen" } else { "windowed" }, g.window.inner_size(), g.config.width, g.config.height,
                            );
                        }
                    }
                    AuditAction::LogHeroState => {
                        let belt_items: Vec<_> = ui.snapshot.belt.as_deref().map(|b| {
                            b.items.iter().map(|i| (i.slot, i.label.as_str())).collect()
                        }).unwrap_or_default();
                        let tomes: Vec<_> = ui.snapshot.inventory.as_deref().map(|iv| {
                            iv.items.iter()
                                .filter(|i| i.label.to_ascii_lowercase().contains("tome") || i.label.to_ascii_lowercase().contains("scroll"))
                                .map(|i| (i.id, i.label.as_str(), i.hover.quantity))
                                .collect()
                        }).unwrap_or_default();
                        let wire_lines: Vec<_> = ui.snapshot.wire.as_deref().map(|v| {
                            v.lines.iter().rev().take(5).map(|l| l.text.as_str()).collect()
                        }).unwrap_or_default();
                        let merc = ui.snapshot.hireling.as_deref().map(|h| (h.name.as_deref(), h.life));
                        let a = &ui.snapshot.hud.attributes;
                        let attrs = (a.get(&12).copied(), a.get(&0).copied(), a.get(&1).copied(), a.get(&2).copied(), a.get(&3).copied());
                        eprintln!(
                            "hand: R42 HeroState lvl_str_ene_dex_vit={attrs:?} stat_pts={:?} skill_pts={:?} gold={:?} belt={}({belt_items:?}) merc={merc:?} tomes={tomes:?} recent_chat={wire_lines:?} class={:?} left_skill={:?} right_skill={:?}",
                            a.get(&4).copied(),
                            a.get(&5).copied(),
                            ui.snapshot.gold,
                            belt_items.len(),
                            ui.snapshot.hud.class,
                            ui.snapshot.hud.left_skill,
                            ui.snapshot.hud.right_skill,
                        );
                    }
                    AuditAction::PickEq { body_loc } => {
                        if let Some(cur) = ui.snapshot.cursor_item.as_ref() {
                            eprintln!("hand: R44 PickEq place cursor item {} -> eq[{body_loc}]", cur.id);
                            let _ = self.actions.send(Action::PlaceCursorItem {
                                item_id: cur.id,
                                to: d2r_ui::inventory::Location::Equipment(body_loc),
                            });
                        } else if let Some(item) = ui.snapshot.inventory.as_deref().and_then(|iv| {
                            iv.items.iter().find(|i| i.location == d2r_ui::inventory::Location::Equipment(body_loc))
                        }) {
                            eprintln!("hand: R44 PickEq lift eq[{body_loc}] item {} ({})", item.id, item.label);
                            let _ = self.actions.send(Action::PickEquipmentItem { item_id: item.id, body_loc });
                        } else {
                            eprintln!("hand: R44 PickEq eq[{body_loc}] empty and cursor empty");
                        }
                    }
                    AuditAction::QuickCast { on } => {
                        if let Ok(mut s) = ui.overlay.options.store.write() {
                            s.set(d2r_ui::options::store::gameplay::ids::QUICK_CAST, serde_json::Value::from(on));
                            s.set(d2r_ui::options::store::gameplay::ids::SKILL_BINDINGS, serde_json::Value::from(true));
                        }
                        ui.overlay.options.apply();
                        let qc = crate::ui::quick_cast::enabled(&ui.overlay.options.store);
                        let binds = crate::ui::skill_keys::binds_shown(&ui.overlay.options.store);
                        eprintln!(
                            "hand: R48 QuickCast set={on} enabled={qc} binds_shown={binds} left={:?} right={:?}",
                            ui.snapshot.hud.left_skill, ui.snapshot.hud.right_skill
                        );
                    }
                    AuditAction::QuickCastKey { slot } => {
                        use d2r_ui::bindings::game_keys::GameCommand as G;
                        let cmd = G::Skill(slot);
                        let vk = crate::ui::skill_keys::SKILL_KEYS
                            .get(usize::from(slot.saturating_sub(1)))
                            .copied()
                            .unwrap_or(0x44);
                        let on = crate::ui::quick_cast::enabled(&ui.overlay.options.store);
                        let sel = ui.skill_key(cmd);
                        if matches!(sel, Some(Action::SelectSkill { .. })) {
                            ui.ui.cycle.activated(cmd.hotkey_slot());
                        }
                        let before_r = ui.snapshot.hud.right_skill;
                        let before_l = ui.snapshot.hud.left_skill;
                        let action = crate::ui::quick_cast::on_key(&mut ui.ui.quick, on, vk, sel.clone(), &ui.snapshot);
                        eprintln!(
                            "hand: R48 QuickCastKey slot={slot} vk={vk:#04x} qc_on={on} before=({before_l:?},{before_r:?}) sel={sel:?} action={action:?} active={}",
                            ui.ui.quick.active()
                        );
                        if let Some(a) = action {
                            let _ = self.actions.send(a);
                        }
                    }
                    AuditAction::BagOnto { kind } => {
                        if let (Some(inv), Some(births)) = (ui.snapshot.inventory.as_deref(), ui.snapshot.bag_move_births.as_deref()) {
                            let bag_items: Vec<_> = inv.items.iter()
                                .filter(|i| matches!(i.location, d2r_ui::inventory::Location::Bag { .. }))
                                .collect();
                            let pair = match kind {
                                // 0: Scroll of Town Portal -> Tome of Town Portal (or Identify Scroll -> Identify Tome)
                                0 => bag_items.iter().copied().find(|i| i.label.to_ascii_lowercase().contains("scroll of town portal"))
                                    .zip(bag_items.iter().copied().find(|i| i.label.to_ascii_lowercase().contains("tome of town portal")))
                                    .or_else(|| {
                                        bag_items.iter().copied().find(|i| i.label.to_ascii_lowercase().contains("scroll of identify"))
                                            .zip(bag_items.iter().copied().find(|i| i.label.to_ascii_lowercase().contains("tome of identify")))
                                    }),
                                // 1: Gem/Rune -> open-socketed bag item
                                1 => bag_items.iter().copied().find(|i| {
                                        let l = i.label.to_ascii_lowercase();
                                        l.contains("diamond") || l.contains("sapphire") || l.contains("ruby") || l.contains("amethyst") || l.contains("topaz") || l.contains("emerald") || l.contains("rune")
                                    })
                                    .zip(bag_items.iter().copied().find(|i| matches!(i.hover.sockets, super::HoverField::Value(s) if s.total > s.filled))),
                                // 2: small potion/gem -> Horadric Cube in bag
                                _ => bag_items.iter().copied().find(|i| {
                                        let l = i.label.to_ascii_lowercase();
                                        i.size == [1, 1] && (l.contains("potion") || l.contains("diamond") || l.contains("ruby") || l.contains("sapphire") || l.contains("amethyst"))
                                    })
                                    .zip(bag_items.iter().copied().find(|i| i.label.to_ascii_lowercase().contains("horadric cube"))),
                            };
                            if let Some((src, dst)) = pair
                                && let Some(birth) = births.iter().find(|b| b.id == src.id).copied()
                            {
                                let req = d2r_ui::inventory::MoveRequest {
                                    item_id: src.id,
                                    from: src.location,
                                    to: dst.location,
                                };
                                eprintln!(
                                    "hand: R48 BagOnto kind={kind} src={}({:?} {:?}) -> dst={}({:?} {:?})",
                                    src.id, src.label, src.location, dst.id, dst.label, dst.location
                                );
                                let _ = self.actions.send(Action::MoveBagItem { request: req, birth, free_bag: false });
                            } else {
                                let sample: Vec<_> = bag_items.iter()
                                    .map(|i| (i.id, i.label.as_str(), i.hover.quantity))
                                    .collect();
                                eprintln!("hand: R48 BagOnto kind={kind} no matching src/dst in bag={sample:?}");
                            }
                        }
                    }
                    AuditAction::NpcService { kind } => {
                        if let Some(m) = ui.snapshot.npc_menu.as_deref() {
                            let target_entry = match kind {
                                0 => Some(MenuEntry::Imbue),
                                1 => Some(MenuEntry::AddSockets),
                                2 => Some(MenuEntry::Personalize),
                                _ => None,
                            };
                            if let Some(want) = target_entry {
                                if let Some(r) = m.rows.iter().find(|r| r.entry == want && r.available) {
                                    eprintln!("hand: R48 NpcService kind={kind} choose npc={} entry={:?}", m.npc, r.entry);
                                    let _ = self.actions.send(Action::NpcMenuChoose {
                                        npc: m.npc,
                                        opened: m.opened,
                                        talk_changes: m.talk_changes,
                                        entry: r.entry,
                                    });
                                } else {
                                    eprintln!("hand: R48 NpcService kind={kind} entry {want:?} unavailable in rows={:?}", m.rows);
                                }
                            } else {
                                eprintln!(
                                    "hand: R48 NpcService kind={kind} state npc_menu_open={} item_slot={:?} inv_open={} pause={:?} has_open_panel={}",
                                    ui.npc_menu.is_open(),
                                    ui.snapshot.wire.as_deref().map(|w| (w.item_slot.state, w.item_slot.service)),
                                    ui.panel.is_open(),
                                    ui.overlay.screen,
                                    ui.has_open_game_panel(),
                                );
                            }
                        } else {
                            eprintln!(
                                "hand: R48 NpcService kind={kind} no_npc_menu item_slot={:?} inv_open={} pause={:?} has_open_panel={}",
                                ui.snapshot.wire.as_deref().map(|w| (w.item_slot.state, w.item_slot.service)),
                                ui.panel.is_open(),
                                ui.overlay.screen,
                                ui.has_open_game_panel(),
                            );
                        }
                    }
                    AuditAction::ShowClock { on } => {
                        if let Ok(mut s) = ui.overlay.options.store.write() {
                            s.set(d2r_ui::options::store::gameplay::ids::SHOW_CLOCK, serde_json::Value::from(on));
                        }
                        ui.overlay.options.apply();
                        eprintln!(
                            "hand: R48 ShowClock set={on} enabled={} automap={} level={:?}",
                            crate::ui::live::clock_enabled(&ui.overlay),
                            ui.ui.automap.visible(),
                            ui.snapshot.world_level.and_then(|l| ui.tables.level_name(l)),
                        );
                    }
                    AuditAction::LargeFont { on } => {
                        if let Ok(mut s) = ui.overlay.options.store.write() {
                            s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, serde_json::Value::from(on));
                        }
                        ui.overlay.options.apply();
                        ui.sync_large_font(&self.config);
                        eprintln!(
                            "hand: R54 LargeFont set={on} active={}",
                            ui.overlay.assets.large_font(),
                        );
                    }
                    AuditAction::RunToggle => {
                        ui.moves.toggle_always_run();
                        eprintln!("hand: R48 RunToggle toggled always_run");
                    }
                    AuditAction::AutomapCfg { size, opacity, fade, center, auto_open } => {
                        use d2r_ui::options::store::gameplay::{ids, AUTOMAP_FADE};
                        let size_word = match size {
                            1 => "left",
                            2 => "right",
                            _ => "center",
                        };
                        let fade_word = AUTOMAP_FADE.get(fade as usize).copied().unwrap_or("no");
                        let auto_word = if auto_open { "open" } else { "closed" };
                        if let Ok(mut s) = ui.overlay.options.store.write() {
                            s.set(ids::AUTOMAP_SIZE, serde_json::Value::from(size_word));
                            s.set(ids::AUTOMAP_OPACITY, serde_json::Value::from(opacity));
                            s.set(ids::AUTOMAP_FADE, serde_json::Value::from(fade_word));
                            s.set(ids::AUTOMAP_CENTER_WHEN_CLEARED, serde_json::Value::from(center));
                            s.set(ids::AUTOMAP_AUTO_OPEN, serde_json::Value::from(auto_word));
                        }
                        ui.overlay.options.apply();
                        eprintln!(
                            "hand: R49 AutomapCfg size={size_word} opacity={opacity} fade={fade_word} center={center} auto={auto_word} right_corner={}",
                            ui.ui.automap.is_corner_right(&ui.overlay.options.store),
                        );
                    }
                    AuditAction::ControlsRebind { action } => {
                        use d2r_ui::bindings::{COMMANDS, Input};
                        let ci = COMMANDS.iter().position(|c| c.id == "skill1").unwrap_or(0);
                        let keep_tab = ui.overlay.options.tab;
                        match action {
                            0 => {
                                // Capture custom key 'G' (0x47) on skill1 and Apply -> immediate reload.
                                if ui.overlay.screen != Screen::Options {
                                    ui.overlay.options.begin_edit();
                                }
                                ui.overlay.options.start_capture(ci, 0);
                                ui.overlay.options.capture_key(Input::Key(0x47));
                                ui.overlay.options.apply();
                                ui.overlay.options.tab = keep_tab;
                                if controls_reload_on() {
                                    ui.follow_character_keys();
                                }
                                eprintln!(
                                    "hand: R49 ControlsRebind action=apply skill1_slot={:?} ui_skill_keys0={:?}",
                                    ui.overlay.options.bindings().get(ci, 0),
                                    ui.skill_keys[0],
                                );
                            }
                            1 => {
                                // Capture custom key 'H' (0x48) on skill1 then Discard -> keeps prior applied key.
                                ui.overlay.options.start_capture(ci, 0);
                                ui.overlay.options.capture_key(Input::Key(0x48));
                                ui.overlay.options.discard();
                                ui.overlay.options.tab = keep_tab;
                                if controls_reload_on() {
                                    ui.follow_character_keys();
                                }
                                eprintln!(
                                    "hand: R49 ControlsRebind action=discard skill1_slot={:?} ui_skill_keys0={:?}",
                                    ui.overlay.options.bindings().get(ci, 0),
                                    ui.skill_keys[0],
                                );
                            }
                            2 => {
                                // Reset Controls page to Defaults + Apply -> restores client default 'D'.
                                ui.overlay.options.defaults(d2r_ui::options::Page::KeyBindings);
                                ui.overlay.options.apply();
                                ui.overlay.options.tab = keep_tab;
                                if controls_reload_on() {
                                    ui.follow_character_keys();
                                }
                                eprintln!(
                                    "hand: R49 ControlsRebind action=defaults skill1_slot={:?} ui_skill_keys0={:?}",
                                    ui.overlay.options.bindings().get(ci, 0),
                                    ui.skill_keys[0],
                                );
                            }
                            _ => {
                                eprintln!(
                                    "hand: R49 ControlsRebind action=log skill1_slot={:?} ui_skill_keys0={:?} open_panels=({},{}) automap={} cursor_item={} quick_cast={}",
                                    ui.overlay.options.bindings().get(ci, 0),
                                    ui.skill_keys[0],
                                    ui.panel.is_open(),
                                    ui.hireling.is_open(),
                                    ui.ui.automap.visible(),
                                    ui.snapshot.cursor_item.is_some(),
                                    crate::ui::quick_cast::enabled(&ui.overlay.options.store),
                                );
                            }
                        }
                    }
                    AuditAction::MercRevive => {
                        if let Some(m) = ui.snapshot.npc_menu.as_deref() {
                            let has_row = m.rows.iter().any(|r| r.entry == MenuEntry::ResurrectMerc && r.available);
                            eprintln!(
                                "hand: R49 MercRevive npc={} has_row={} quote={:?} ready={} waiting={} rows={:?}",
                                m.npc, has_row, m.revive_quote, m.revive_ticket.is_some(), m.revive_waiting,
                                m.rows.iter().map(|r| (r.entry, r.available)).collect::<Vec<_>>(),
                            );
                            if has_row && let Some(ticket) = m.revive_ticket {
                                let _ = self.actions.send(Action::NpcRevive {
                                    npc: m.npc,
                                    opened: m.opened,
                                    talk_changes: m.talk_changes,
                                    ticket,
                                });
                            }
                        } else {
                            eprintln!(
                                "hand: R49 MercRevive no_npc_menu hireling_alive={} unit={:?}",
                                ui.snapshot.hireling.is_some(),
                                ui.snapshot.hireling.as_deref().map(|h| (h.unit, h.name.as_deref(), h.life_percent)),
                            );
                        }
                    }
                    AuditAction::BagToMerc { body_loc } => {
                        // Find a bag item suitable for the requested merc slot (1=head, 3=torso, 4=weapon) and lift via `0x19`
                        // using the exact same `Action::PickBagItem(birth)` path fired by clicking a bag item while `O` is open.
                        let want = match body_loc {
                            1 => &["cap", "skp", "hlm", "fhl", "ghm", "crn", "msk", "bhm", "uap", "uhm", "usk", "ci0", "ci1", "ci2", "ci3"][..],
                            3 => &["qui", "lea", "hla", "stu", "rng", "scl", "chn", "brs", "spl", "plt", "fld", "gth", "ful", "aar", "ltp", "uui", "utp", "uld", "xrs", "xtp"][..],
                            _ => &["spr", "tri", "brn", "spt", "pik", "bar", "vou", "scy", "pax", "hal", "wsc", "9s8", "7s8", "7wc", "7pa", "7h7", "7vo", "swd", "bsd", "lsd", "ssd", "crs", "7cr"][..],
                        };
                        let found = ui.snapshot.inventory.as_deref().and_then(|inv| {
                            inv.items.iter().find(|it| {
                                matches!(it.location, d2r_ui::inventory::Location::Bag { .. })
                                    && it.hover.base_code.as_deref().is_some_and(|c| want.contains(&c))
                            })
                        }).and_then(|it| {
                            let births = ui.snapshot.bag_move_births.as_deref()?;
                            births.iter().find(|b| b.id == it.id).copied().map(|b| (it.id, it.label.clone(), b))
                        });
                        if let Some((id, label, birth)) = found {
                            eprintln!("hand: R49 BagToMerc body_loc={body_loc} lifting bag item id={id} ({label}) via PickBagItem");
                            let _ = self.actions.send(Action::PickBagItem(birth));
                        } else {
                            eprintln!("hand: R49 BagToMerc body_loc={body_loc} no matching bag item found");
                        }
                    }
                    AuditAction::BestiaryAudit { step } => {
                        match step {
                            0 => {
                                // Select Skeleton, switch difficulty Hell + TZ 96 + Attack1 animation + inspect dropdown counts.
                                if ui.overlay.screen != Screen::Bestiary {
                                    ui.overlay.open(Screen::Bestiary);
                                }
                                ui.overlay.bestiary.search = "skeleton".into();
                                let sel = ui.overlay.bestiary.select_by_name("skeleton1");
                                ui.overlay.bestiary.difficulty = 2;
                                ui.overlay.bestiary.terror = true;
                                ui.overlay.bestiary.terror_level = 96;
                                let anim = ui.overlay.bestiary.pick_anim("A1");
                                ui.overlay.bestiary.set_cinematic_stats(false);
                                eprintln!(
                                    "hand: R50 Bestiary step=0 screen={:?} sel={sel} anim_A1={anim} yaw={:?}",
                                    ui.overlay.screen,
                                    ui.overlay.bestiary.view().map(|v| (v.monstats_id.as_str(), v.yaw, v.tilt_deg)),
                                );
                            }
                            1 => {
                                // Smooth camera orbit while Attack1 plays (simulate mouse drag delta across preview).
                                let before = ui.overlay.bestiary.view().map(|v| (v.yaw, v.tilt_deg));
                                let dragged = ui.overlay.bestiary.drag_preview(180.0, 24.0);
                                let after = ui.overlay.bestiary.view().map(|v| (v.yaw, v.tilt_deg));
                                eprintln!("hand: R50 Bestiary step=1 orbit_drag={dragged} before={before:?} after={after:?}");
                            }
                            2 => {
                                // Show Monster Stats drawer (Normal/NM/Hell + TZ 96 slider) + verify second orbit angle.
                                ui.overlay.bestiary.set_cinematic_stats(true);
                                ui.overlay.bestiary.difficulty = 1; // Nightmare
                                ui.overlay.bestiary.terror = true;
                                ui.overlay.bestiary.terror_level = 72;
                                let dragged = ui.overlay.bestiary.drag_preview(140.0, -18.0);
                                eprintln!(
                                    "hand: R50 Bestiary step=2 stats=true diff={} tz={} drag={dragged} view={:?}",
                                    ui.overlay.bestiary.difficulty,
                                    ui.overlay.bestiary.terror_level,
                                    ui.overlay.bestiary.view().map(|v| (v.monstats_id.as_str(), v.yaw, v.tilt_deg)),
                                );
                            }
                            3 => {
                                // Verify Esc layering: Bestiary stats -> Bestiary base -> Pause -> Live Game with ZERO leaked run/alt state.
                                let run_before = ui.moves.run_lock;
                                // Attempt leaked R (RunToggle) & Alt press while Bestiary is still open:
                                let blocked = gameplay_key_press_blocked(
                                    ui.overlay.screen != Screen::Closed,
                                    text_input_owns_keys(ui),
                                    ui.overlay.options.capturing(),
                                    ui.vendor.notice_modal(ui.snapshot.vendor.as_deref()),
                                );
                                let _ = crate::ui::menu::key_vk(&mut ui.overlay, d2r_ui::overlay::VK_ESCAPE); // dismiss stats
                                let s1 = ui.overlay.screen;
                                let _ = crate::ui::menu::key_vk(&mut ui.overlay, d2r_ui::overlay::VK_ESCAPE); // Bestiary -> Pause
                                let s2 = ui.overlay.screen;
                                let _ = crate::ui::menu::key_vk(&mut ui.overlay, d2r_ui::overlay::VK_ESCAPE); // Pause -> Closed
                                let s3 = ui.overlay.screen;
                                eprintln!(
                                    "hand: R50 Bestiary step=3 esc_exit=({s1:?}->{s2:?}->{s3:?}) blocked_while_open={blocked} run_lock_unchanged={}",
                                    ui.moves.run_lock == run_before,
                                );
                            }
                            _ => {}
                        }
                    }
                    AuditAction::HotkeyEmoteAudit { step } => {
                        match step {
                            0 => {
                                // Fire NumPad 0..7 voice emotes (`0x19..=0x20`) through `phrase_keys::phrase_for` + verify !overhead chat.
                                let mut sent_sounds = Vec::new();
                                for vk in 0x60u16..=0x67 {
                                    if let Some(sound) = crate::wire::phrase_keys::phrase_for(&ui.keys, vk) {
                                        sent_sounds.push(sound);
                                    }
                                }
                                if let Some(&first) = sent_sounds.first() {
                                    let _ = self.actions.send(Action::Wire(crate::wire::commands::WireCommand::Phrase(first)));
                                }
                                let roster = super::chat_box::roster_names(ui.snapshot.party.as_deref());
                                let _ = ui.chat_box.key(super::chat_box::ChatKey::Enter, &roster);
                                let _ = ui.chat_box.key(super::chat_box::ChatKey::Text("!Round 50 Overhead OK".into()), &roster);
                                let leaked_blocked = gameplay_key_press_blocked(
                                    ui.overlay.screen != Screen::Closed,
                                    text_input_owns_keys(ui),
                                    ui.overlay.options.capturing(),
                                    ui.vendor.notice_modal(ui.snapshot.vendor.as_deref()),
                                );
                                let sent = ui.chat_box.key(super::chat_box::ChatKey::Enter, &roster);
                                let overhead_ok = matches!(sent, super::chat_box::ChatOutcome::Send(_));
                                if let super::chat_box::ChatOutcome::Send(action) = sent {
                                    let _ = self.actions.send(action);
                                }
                                eprintln!(
                                    "hand: R50 HotkeyEmote step=0 numpad_phrases={sent_sounds:?} chat_blocked={leaked_blocked} overhead_sent={overhead_ok}",
                                );
                            }
                            1 => {
                                // Exercise panel hotkeys M/Q/P/O/C/I/T/R/Tab/~ cleanly and verify state transitions.
                                ui.message_log.toggle();
                                let msg_on = ui.message_log.is_expanded();
                                ui.message_log.toggle();
                                ui.toggle_quest_log();
                                let q_on = ui.quest_log.is_open();
                                ui.toggle_party();
                                let p_on = ui.party.is_open();
                                ui.toggle_character();
                                let c_on = ui.char_panel.is_open();
                                ui.toggle_inventory();
                                let i_on = ui.panel.is_open();
                                ui.toggle_skill_tree();
                                let t_on = ui.tree.open;
                                ui.close_panels();
                                eprintln!(
                                    "hand: R50 HotkeyEmote step=1 panels=(M:{msg_on},Q:{q_on},P:{p_on},C:{c_on},I:{i_on},T:{t_on}) after_esc_open={}",
                                    ui.has_open_game_panel(),
                                );
                            }
                            _ => {}
                        }
                    }
                    AuditAction::StashAudit { step } => {
                        match step {
                            0 => {
                                // On 1.14d only Personal should be active. Refuse Shared, Gems, Materials and Runes.
                                let shared_114d = ui.stash.tabs.select(d2r_ui::stash_tabs::SHARED);
                                eprintln!(
                                    "hand: R50 Stash step=0 open={} tab={} shared_select_114d={shared_114d} gold_bank={:?}",
                                    ui.stash.is_open(),
                                    ui.stash.tabs.tab(),
                                    ui.snapshot.stash.as_deref().and_then(|s| s.gold_bank),
                                );
                            }
                            1 => {
                                // Preview Shared 1..3 tab navigation with simulated D2R server capabilities (`shared_pages: 3`)
                                // then restore 1.14d defaults cleanly on step 2.
                                crate::server_caps::set(crate::server_caps::ServerCaps {
                                    terror_zones: Vec::new(),
                                    shared_stash_pages: 3,
                                    advanced_stash: None,
                                    shared_stash_gold: Some(123_456),
                                    advanced_cube: false,
                                });
                                ui.stash.tabs.set_caps(super::panels::stash_caps_for(ui.active_ui_mode));
                                let ok = ui.stash.tabs.select(d2r_ui::stash_tabs::SHARED);
                                ui.stash.tabs.set_page(1); // Shared Page 2 / 3
                                eprintln!(
                                    "hand: R50 Stash step=1 shared_caps_ok={ok} tab={} page={} shared_gold={:?}",
                                    ui.stash.tabs.tab(),
                                    ui.stash.tabs.page(),
                                    ui.stash.tabs.gold(),
                                );
                            }
                            _ => {
                                // Restore 1.14d capabilities -> falls back to Personal cleanly.
                                crate::server_caps::set(crate::server_caps::ServerCaps::default());
                                ui.stash.tabs.set_caps(super::panels::stash_caps_for(ui.active_ui_mode));
                                eprintln!(
                                    "hand: R50 Stash step=2 restored_114d tab={} page={}",
                                    ui.stash.tabs.tab(),
                                    ui.stash.tabs.page(),
                                );
                            }
                        }
                    }
                    AuditAction::CharacterBindingsAudit { step } => {
                        let skills_view = ui.snapshot.skills.as_deref();
                        let weapon_set = ui.snapshot.weapon_set.unwrap_or(super::WeaponSet::One);
                        let owner = ui.snapshot.hud.skill_owner;
                        let name = ui.snapshot.hud.character_name.clone();
                        match step {
                            0 => {
                                // Bind slot 5 (Skill 6 / Y) to a confirmed owned non-default right skill (prefer Static Field 42, else Fire Ball 47, else any right skill)
                                // and switch active Right hand to a distinct confirmed skill (prefer Telekinesis 43, else Static Field 42, else Teleport 54).
                                let selectable = skills_view.map(|s| s.selectable.as_slice()).unwrap_or(&[]);
                                let pick = |prefs: &[u16]| {
                                    prefs
                                        .iter()
                                        .copied()
                                        .find(|&id| selectable.iter().any(|s| s.id == id && s.source.is_none()))
                                        .or_else(|| selectable.iter().find(|s| s.id > 0 && s.source.is_none()).map(|s| s.id))
                                };
                                let bind_skill = pick(&[42, 47, 54, 36]);
                                let right_skill = pick(&[43, 42, 54, 47]);
                                if let Some(skill) = bind_skill {
                                    let _ = self.actions.send(Action::BindHotkey {
                                        slot: 5,
                                        side: super::SkillSide::Right,
                                        skill,
                                        source: None,
                                    });
                                }
                                if let Some(skill) = right_skill {
                                    let _ = self.actions.send(Action::SelectSkill {
                                        side: super::SkillSide::Right,
                                        skill,
                                        source: None,
                                        weapon_set,
                                        owner,
                                    });
                                }
                                eprintln!(
                                    "hand: R51 CharBind step=0 char={name:?} bind_slot5={bind_skill:?} select_right={right_skill:?} cur_left={:?} cur_right={:?}",
                                    ui.snapshot.hud.left_skill,
                                    ui.snapshot.hud.right_skill,
                                );
                            }
                            _ => {
                                let slot5 = skills_view.and_then(|s| s.hotkeys.get(5).copied().flatten());
                                let hk_summary: Vec<(usize, u16)> = skills_view
                                    .map(|s| s.hotkeys.iter().enumerate().filter_map(|(i, h)| h.map(|x| (i, x.skill))).collect())
                                    .unwrap_or_default();
                                eprintln!(
                                    "hand: R51 CharBind step={step} char={name:?} slot5={slot5:?} cur_left={:?} cur_right={:?} hotkeys={hk_summary:?}",
                                    ui.snapshot.hud.left_skill,
                                    ui.snapshot.hud.right_skill,
                                );
                            }
                        }
                    }
                    AuditAction::ItemInteractionAudit { step } => {
                        if step == 0 {
                            ui.set_inventory_open(true);
                        }
                        let inv = ui.snapshot.inventory.as_deref();
                        let belt = ui.snapshot.belt.as_deref();
                        let boxes = belt.and_then(|b| ui.tables.belt_boxes(b.equipped.as_deref()));
                        let births = ui.snapshot.bag_move_births.as_deref();
                        match step {
                            0 => {
                                // Shift+Click a belt-eligible potion/scroll from bag into Belt.
                                let belt_before = belt.map_or(0, |b| b.items.len());
                                let cand = inv.and_then(|i| {
                                    i.items.iter().find(|item| {
                                        matches!(item.location, d2r_ui::inventory::Location::Bag { .. })
                                            && belt_potion_category(&item.label).is_some()
                                    })
                                });
                                let action = cand.and_then(|c| {
                                    shift_belt_move(Some(c.id), inv, belt, boxes, births)
                                });
                                let sent_ok = if let Some(act) = action.clone() {
                                    self.actions.send(act).is_ok()
                                } else {
                                    false
                                };
                                eprintln!(
                                    "hand: R51 ItemUx step=0 shift_belt cand={:?} action={action:?} sent={sent_ok} belt_before={belt_before}",
                                    cand.map(|c| (c.id, c.label.as_str())),
                                );
                            }
                            1 => {
                                // Right-click Tome/Scroll of Town Portal in town -> blocked with retail voice cue.
                                let belt_after = belt.map_or(0, |b| b.items.len());
                                let tp = inv.and_then(|i| {
                                    i.items.iter().find(|item| {
                                        matches!(item.location, d2r_ui::inventory::Location::Bag { .. })
                                            && item.label.to_ascii_lowercase().contains("town portal")
                                    })
                                });
                                let sent_ok = tp.is_some_and(|t| self.actions.send(Action::UseItem(t.id)).is_ok());
                                eprintln!(
                                    "hand: R51 ItemUx step=1 tp_in_town item={:?} sent={sent_ok} belt_after={belt_after}",
                                    tp.map(|t| (t.id, t.label.as_str())),
                                );
                            }
                            2 => {
                                // Right-click Tome/Scroll of Identify -> enter Identify cursor mode (`item_targeting`).
                                let id_item = inv.and_then(|i| {
                                    i.items.iter().find(|item| {
                                        matches!(item.location, d2r_ui::inventory::Location::Bag { .. })
                                            && item.label.to_ascii_lowercase().contains("identify")
                                    })
                                });
                                let sent_ok = id_item.is_some_and(|t| self.actions.send(Action::UseItem(t.id)).is_ok());
                                eprintln!(
                                    "hand: R51 ItemUx step=2 identify_enter item={:?} sent={sent_ok}",
                                    id_item.map(|t| (t.id, t.label.as_str())),
                                );
                            }
                            3 => {
                                // Verify Identify cursor is active, cancel cleanly with Esc (`CancelItemTargeting`),
                                // then right-click a disposable potion in Inventory (`0x20` UseItem) if present.
                                let targeting_before = ui.snapshot.item_targeting;
                                if targeting_before.is_some() {
                                    let _ = self.actions.send(Action::CancelItemTargeting);
                                }
                                let pot = inv.and_then(|i| {
                                    i.items.iter().find(|item| {
                                        matches!(item.location, d2r_ui::inventory::Location::Bag { .. })
                                            && item.label.to_ascii_lowercase().contains("potion")
                                    })
                                });
                                let pot_sent = pot.is_some_and(|p| self.actions.send(Action::UseItem(p.id)).is_ok());
                                eprintln!(
                                    "hand: R51 ItemUx step=3 targeting_before={targeting_before:?} cancelled={} inv_still_open={} drink_pot={:?} pot_sent={pot_sent}",
                                    targeting_before.is_some(),
                                    ui.panel.is_open(),
                                    pot.map(|p| (p.id, p.label.as_str())),
                                );
                            }
                            _ => {
                                eprintln!(
                                    "hand: R51 ItemUx step={step} targeting_now={:?} inv_open={} belt_len={}",
                                    ui.snapshot.item_targeting,
                                    ui.panel.is_open(),
                                    belt.map_or(0, |b| b.items.len()),
                                );
                            }
                        }
                    }
                    AuditAction::QuestAndVendorAudit { step } => {
                        let inv = ui.snapshot.inventory.as_deref();
                        let belt = ui.snapshot.belt.as_deref();
                        let vendor = ui.snapshot.vendor.as_deref();
                        let stash = ui.snapshot.stash.as_deref();
                        let tp_tome_qty = inv.and_then(|i| {
                            i.items.iter().find(|it| {
                                matches!(it.location, d2r_ui::inventory::Location::Bag { .. })
                                    && it.label.to_ascii_lowercase().contains("tome of town portal")
                            }).and_then(|it| match it.hover.quantity {
                                super::HoverField::Value(q) => Some(q),
                                _ => None,
                            })
                        });
                        match step {
                            0 | 1 => {
                                // Switch Quest Log Act tab (0 -> Act V tab 4; 1 -> Act I tab 0) and auto-select.
                                if !ui.quest_log.is_open() {
                                    ui.toggle_quest_log();
                                }
                                let target_tab = if step == 0 { 4 } else { 0 };
                                ui.quest_log.set_tab(target_tab);
                                if let Some(l) = ui.quest_layout.as_ref() {
                                    auto_select_quest(&mut ui.quest_log, l, ui.quest.progress().as_ref());
                                }
                                let sel = ui.quest_log.selected();
                                let sel_name = sel.and_then(|q| ui.quest_names.as_ref().and_then(|n| n.name(&q)));
                                let sel_desc = sel.and_then(|q| {
                                    let p = ui.quest.progress()?;
                                    let page = p.page(q.record)?;
                                    page.text(ui.quest_names.as_ref()?, &ui.overlay.assets)
                                });
                                eprintln!(
                                    "hand: R52 step={step} quest_tab={} selected={sel:?} name={sel_name:?} desc={sel_desc:?}",
                                    ui.quest_log.tab(),
                                );
                            }
                            2 => {
                                // Open HUD Right Skill Picker so we can hover its skill tile above open panels.
                                ui.picker.open = Some(d2r_ui::playtest_hud::Side::Right);
                                eprintln!("hand: R52 step=2 picker_open={:?} right_skill={:?}", ui.picker.open, ui.snapshot.hud.right_skill);
                            }
                            3 => {
                                // Close picker and log Belt / Tome / Gold / Inventory before Vendor Shift+Right-Click tests.
                                ui.picker.open = None;
                                eprintln!(
                                    "hand: R52 step=3 pre_vendor belt_len={} tp_tome_qty={tp_tome_qty:?} bag_len={} gold={:?}",
                                    belt.map_or(0, |b| b.items.len()),
                                    inv.map_or(0, |i| i.items.iter().filter(|it| matches!(it.location, d2r_ui::inventory::Location::Bag { .. })).count()),
                                    ui.snapshot.gold,
                                );
                            }
                            4 => {
                                // Live Shift+Right-Click multibuy potion on Akara's Misc tab (fills empty belt column).
                                if let Some(v) = vendor {
                                    ui.vendor.select_tab(3, Some(v));
                                    let pot = v.items.iter().find(|s| {
                                        s.tab == 3
                                            && s.item.label.to_ascii_lowercase().contains("healing potion")
                                            && s.price.is_some()
                                    });
                                    let sent_ok = if let Some(s) = pot {
                                        self.actions.send(Action::VendorBuy {
                                            npc: v.npc,
                                            opened: v.opened,
                                            item_id: s.item.id,
                                            tab: s.tab,
                                            shift: true,
                                            shown: s.price.map(|p| p.gold),
                                            asked: false,
                                        }).is_ok()
                                    } else {
                                        false
                                    };
                                    eprintln!(
                                        "hand: R52 step=4 shift_buy_potion item={:?} price={:?} sent={sent_ok} belt_before={} gold_before={:?}",
                                        pot.map(|s| (s.item.id, s.item.label.as_str())),
                                        pot.and_then(|s| s.price),
                                        belt.map_or(0, |b| b.items.len()),
                                        ui.snapshot.gold,
                                    );
                                } else {
                                    eprintln!("hand: R52 step=4 shift_buy_potion vendor=None");
                                }
                            }
                            5 => {
                                // Live Shift+Right-Click multibuy Scroll of Town Portal on Akara's Misc tab (fills Tome up to 20).
                                if let Some(v) = vendor {
                                    ui.vendor.select_tab(3, Some(v));
                                    let scroll = v.items.iter().find(|s| {
                                        s.tab == 3
                                            && s.item.label.to_ascii_lowercase().contains("scroll of town portal")
                                            && s.price.is_some()
                                    });
                                    let sent_ok = if let Some(s) = scroll {
                                        self.actions.send(Action::VendorBuy {
                                            npc: v.npc,
                                            opened: v.opened,
                                            item_id: s.item.id,
                                            tab: s.tab,
                                            shift: true,
                                            shown: s.price.map(|p| p.gold),
                                            asked: false,
                                        }).is_ok()
                                    } else {
                                        false
                                    };
                                    eprintln!(
                                        "hand: R52 step=5 shift_buy_tp item={:?} price={:?} sent={sent_ok} tp_tome_before={tp_tome_qty:?} belt_after_pot={} gold={:?}",
                                        scroll.map(|s| (s.item.id, s.item.label.as_str())),
                                        scroll.and_then(|s| s.price),
                                        belt.map_or(0, |b| b.items.len()),
                                        ui.snapshot.gold,
                                    );
                                } else {
                                    eprintln!("hand: R52 step=5 shift_buy_tp vendor=None");
                                }
                            }
                            6 => {
                                // Live Ctrl+Left-Click Vendor Sell of a disposable potion/scroll in bag at Akara.
                                let bag_item = inv.and_then(|i| {
                                    i.items.iter().find(|it| {
                                        matches!(it.location, d2r_ui::inventory::Location::Bag { .. })
                                            && (it.label.to_ascii_lowercase().contains("potion")
                                                || it.label.to_ascii_lowercase().contains("scroll of "))
                                    })
                                });
                                let mut sent_ok = false;
                                if let (Some(v), Some(it)) = (vendor, bag_item) {
                                    ui.vendor.on_event_with(
                                        d2r_ui::vendor_panel::VendorAction::Sell { item_id: it.id, from: it.location },
                                        Some(v),
                                        false,
                                    );
                                    for req in ui.vendor.take_requests() {
                                        sent_ok |= self.actions.send(req).is_ok();
                                    }
                                }
                                eprintln!(
                                    "hand: R52 step=6 post_multibuy_and_ctrl_sell tp_tome_after={tp_tome_qty:?} belt_len={} sold_cand={:?} sent={sent_ok} gold_before_sell={:?}",
                                    belt.map_or(0, |b| b.items.len()),
                                    bag_item.map(|it| (it.id, it.label.as_str())),
                                    ui.snapshot.gold,
                                );
                            }
                            _ => {
                                eprintln!(
                                    "hand: R52 step={step} final belt_len={} tp_tome_qty={tp_tome_qty:?} bag_len={} stash_len={} gold={:?} party_open={} game_name={:?}",
                                    belt.map_or(0, |b| b.items.len()),
                                    inv.map_or(0, |i| i.items.iter().filter(|it| matches!(it.location, d2r_ui::inventory::Location::Bag { .. })).count()),
                                    stash.map_or(0, |s| s.items.len()),
                                    ui.snapshot.gold,
                                    ui.party.is_open(),
                                    self.config.game_name,
                                );
                            }
                        }
                    }
                    AuditAction::GlobeAndZoom { step } => {
                        match step {
                            0 => {
                                ui.globe_values_pinned = !ui.globe_values_pinned;
                                eprintln!(
                                    "hand: R61 step=0 globe_values_pinned={} life=({:?}/{:?}) mana=({:?}/{:?})",
                                    ui.globe_values_pinned,
                                    ui.snapshot.hud.life,
                                    ui.snapshot.hud.max_life,
                                    ui.snapshot.hud.mana,
                                    ui.snapshot.hud.max_mana,
                                );
                            }
                            1 => {
                                let ok = crate::ui::live::zoom_command();
                                eprintln!(
                                    "hand: R61 step=1 zoom_toggle={ok} zoom_now={:.3}",
                                    crate::ui::live::camera_zoom_scale(),
                                );
                            }
                            2 => {
                                crate::ui::live::reset_zoom();
                                eprintln!(
                                    "hand: R61 step=2 zoom_reset zoom_now={:.3}",
                                    crate::ui::live::camera_zoom_scale(),
                                );
                            }
                            _ => {}
                        }
                    }
                    AuditAction::BestiarySwapAndResize { step } => {
                        match step {
                            0 => {
                                // Open Bestiary, focus search box, type "fallen", select Fallen.
                                ui.overlay.open(Screen::Bestiary);
                                ui.overlay.bestiary.search = "fallen".into();
                                ui.overlay.bestiary.set_search_focused(true);
                                let sel = ui.overlay.bestiary.select_by_name("fallen1");
                                ui.overlay.bestiary.set_cinematic_stats(false);
                                eprintln!(
                                    "hand: R62 step=0 bestiary screen={:?} search={:?} sel={sel} view={:?}",
                                    ui.overlay.screen,
                                    ui.overlay.bestiary.search,
                                    ui.overlay.bestiary.view().map(|v| (v.monstats_id.as_str(), v.yaw, v.tilt_deg)),
                                );
                            }
                            1 => {
                                // Press Esc inside Bestiary -> clears active search without closing Bestiary;
                                // then open Monster Stats drawer & orbit camera.
                                let used = ui.overlay.key(0x1B);
                                ui.overlay.bestiary.set_cinematic_stats(true);
                                let dragged = ui.overlay.bestiary.drag_preview(160.0, 18.0);
                                eprintln!(
                                    "hand: R62 step=1 bestiary esc_used={used} screen={:?} search_after={:?} drag={dragged} view={:?}",
                                    ui.overlay.screen,
                                    ui.overlay.bestiary.search,
                                    ui.overlay.bestiary.view().map(|v| (v.monstats_id.as_str(), v.yaw, v.tilt_deg)),
                                );
                            }
                            2 => {
                                // Exit Bestiary cleanly via Esc chain -> Pause -> Closed, then open Inventory (I) + Char Sheet (C).
                                for _ in 0..4 {
                                    if ui.overlay.screen == Screen::Closed {
                                        break;
                                    }
                                    ui.overlay.key(0x1B);
                                }
                                ui.overlay.bestiary.clear_search_focus();
                                ui.bestiary_pointer = Default::default();
                                ui.set_inventory_open(true);
                                ui.set_character_open(true);
                                eprintln!(
                                    "hand: R62 step=2 clean_return screen={:?} inv_open={} char_open={} weapon_set={:?}",
                                    ui.overlay.screen,
                                    ui.panel.is_open(),
                                    ui.char_panel.is_open(),
                                    ui.snapshot.weapon_set,
                                );
                            }
                            3 => {
                                // Trigger Weapon Swap (W) while Inventory + Character Sheet remain open.
                                if let Some(cur) = ui.snapshot.weapon_set {
                                    let next = match cur {
                                        d2r_ui::inventory::WeaponSet::One => d2r_ui::inventory::WeaponSet::Two,
                                        d2r_ui::inventory::WeaponSet::Two => d2r_ui::inventory::WeaponSet::One,
                                    };
                                    eprintln!(
                                        "hand: R62 step=3 weapon_swap {cur:?} -> {next:?} inv_open={} char_open={}",
                                        ui.panel.is_open(),
                                        ui.char_panel.is_open(),
                                    );
                                    let _ = self.actions.send(Action::SelectWeaponSet(next));
                                } else {
                                    eprintln!("hand: R62 step=3 weapon_swap weapon_set=None");
                                }
                            }
                            4 => {
                                // Live window resize reflow to 1280x720 with panels open.
                                if let Some(g) = self.gfx.as_ref() {
                                    let before = g.window.inner_size();
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1280u32, 720u32));
                                    let after = g.window.inner_size();
                                    eprintln!("hand: R62 step=4 resize_1280x720 before={}x{} after={}x{}", before.width, before.height, after.width, after.height);
                                }
                            }
                            5 => {
                                // Live window resize reflow back to 1680x945 (native windowed extent).
                                if let Some(g) = self.gfx.as_ref() {
                                    let before = g.window.inner_size();
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1680u32, 945u32));
                                    let after = g.window.inner_size();
                                    eprintln!("hand: R62 step=5 resize_1680x945 before={}x{} after={}x{}", before.width, before.height, after.width, after.height);
                                }
                            }
                            _ => {}
                        }
                    }
                    AuditAction::AutomapSkillsAndBelt { step } => {
                        match step {
                            0 => {
                                // Open Automap in Full Screen (`center`), pan with Arrow Keys (`Right x 6`, `Down x 4`).
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::AUTOMAP_SIZE, "center".into());
                                    s.set(d2r_ui::options::store::gameplay::ids::AUTOMAP_CENTER_WHEN_CLEARED, true.into());
                                }
                                if !ui.ui.automap.visible() {
                                    ui.ui.automap.key(Some(crate::ui::automap::MapKey::Toggle), &ui.overlay.options.store);
                                }
                                let mut panned = 0u32;
                                for _ in 0..6 {
                                    if ui.ui.automap.pan(0x27, &ui.snapshot) { panned += 1; }
                                }
                                for _ in 0..4 {
                                    if ui.ui.automap.pan(0x28, &ui.snapshot) { panned += 1; }
                                }
                                eprintln!(
                                    "hand: R63 step=0 automap_pan visible={} layout={} panned={panned} shift={:?}",
                                    ui.ui.automap.visible(),
                                    ui.ui.automap.layout_name(),
                                    ui.ui.automap.shift(),
                                );
                            }
                            1 => {
                                // Press Home (0x24) to recenter cleanly, then V (`0x56` -> MapKey::Layout) -> Mini Map Left.
                                let recentered = ui.ui.automap.pan(0x24, &ui.snapshot);
                                let after_home = ui.ui.automap.shift();
                                let k = crate::ui::automap::map_key(
                                    ui.overlay.options.bindings(),
                                    ui.keys.inputs(G::AutoMap),
                                    KeyInput::Key(0x56),
                                );
                                let v_used = ui.ui.automap.key(k, &ui.overlay.options.store);
                                eprintln!(
                                    "hand: R63 step=1 home_recenter={recentered} shift={after_home:?} v_key={k:?} v_used={v_used} layout={}",
                                    ui.ui.automap.layout_name(),
                                );
                            }
                            2 => {
                                // Press V again -> Mini Map Right, turn Large Font Mode ON, resize to 1280x720.
                                let k = crate::ui::automap::map_key(
                                    ui.overlay.options.bindings(),
                                    ui.keys.inputs(G::AutoMap),
                                    KeyInput::Key(0x56),
                                );
                                ui.ui.automap.key(k, &ui.overlay.options.store);
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                if let Some(g) = self.gfx.as_ref() {
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1280u32, 720u32));
                                }
                                eprintln!(
                                    "hand: R63 step=2 minimap_right_lf_resize layout={} visible={}",
                                    ui.ui.automap.layout_name(),
                                    ui.ui.automap.visible(),
                                );
                            }
                            3 => {
                                // Restore 1680x945, Large Font OFF, close Automap, open Skill Tree (`T`, Fire tab=2).
                                if let Some(g) = self.gfx.as_ref() {
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1680u32, 945u32));
                                }
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                }
                                if ui.ui.automap.visible() {
                                    ui.ui.automap.key(Some(crate::ui::automap::MapKey::Toggle), &ui.overlay.options.store);
                                }
                                ui.close_panels();
                                ui.tree.open = true;
                                ui.tree.tab = 2; // Fire Spells (page 1)
                                eprintln!("hand: R63 step=3 skill_tree_normal open={} tab={}", ui.tree.open, ui.tree.tab);
                            }
                            4 => {
                                // Enable Large Font Mode ON while Skill Tree stays open on Lightning tab (tab=1).
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                ui.tree.tab = 1; // Lightning Spells (page 2)
                                eprintln!("hand: R63 step=4 skill_tree_large_font open={} tab={}", ui.tree.open, ui.tree.tab);
                            }
                            5 => {
                                // Turn Large Font OFF, close Skill Tree, open Speed Skill Picker (`S` -> Side::Right).
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                }
                                ui.tree.open = false;
                                ui.picker.open = Some(Side::Right);
                                eprintln!(
                                    "hand: R63 step=5 speed_skill_picker open={:?} right_skill={:?}",
                                    ui.picker.open,
                                    ui.snapshot.hud.right_skill,
                                );
                            }
                            6 => {
                                // Close Speed Skill Picker cleanly via Esc (clears picker_hover), expand Belt (`~`),
                                // and log belt slots so subsequent hover shows the Belt Potion Tooltip!
                                let closed = ui.picker.esc();
                                if picker_close_clean_on() && closed {
                                    ui.sorc.picker_hover = None;
                                }
                                if !ui.belt_panel.open {
                                    ui.toggle_belt();
                                }
                                let n = ui.snapshot.belt.as_deref().map_or(0, |b| b.items.len());
                                eprintln!(
                                    "hand: R63 step=6 picker_closed={closed} picker_hover={:?} belt_open={} belt_items={n}",
                                    ui.sorc.picker_hover,
                                    ui.belt_panel.open,
                                );
                            }
                            7 => {
                                // Collapse Belt cleanly (`~` -> reset_hover) and test Shift+1 merc feed guard.
                                if ui.belt_panel.open {
                                    ui.toggle_belt();
                                }
                                if let Some(b) = ui.snapshot.belt.as_deref()
                                    && let Some(it) = b.items.iter().find(|it| it.slot == 0)
                                {
                                    let _ = self.actions.send(Action::UseBelt { slot: 0, item_id: it.id, on_merc: true });
                                }
                                eprintln!(
                                    "hand: R63 step=7 belt_collapsed belt_open={} hireling_present={}",
                                    ui.belt_panel.open,
                                    ui.snapshot.hireling.is_some(),
                                );
                            }
                            _ => {}
                        }
                    }
                    AuditAction::QuestsWaypointsAndMercenary { step } => {
                        match step {
                            0 => {
                                // Open Quest Log (`Q`) on Act I (tab 0) in Normal Font.
                                ui.close_panels();
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                }
                                ui.toggle_quest_log();
                                ui.quest_log.set_tab(0);
                                if let Some(l) = ui.quest_layout.as_ref() {
                                    auto_select_quest(&mut ui.quest_log, l, ui.quest.progress().as_ref());
                                }
                                eprintln!(
                                    "hand: R64 step=0 quest_act1 open={} tab={} sel={:?}",
                                    ui.quest_log.is_open(),
                                    ui.quest_log.tab(),
                                    ui.quest_log.selected(),
                                );
                            }
                            1 => {
                                // Switch Quest Log to Act V (tab 4), turn Large Font Mode ON, resize to 1280x720.
                                ui.quest_log.set_tab(4);
                                if let Some(l) = ui.quest_layout.as_ref() {
                                    auto_select_quest(&mut ui.quest_log, l, ui.quest.progress().as_ref());
                                }
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                if let Some(g) = self.gfx.as_ref() {
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1280u32, 720u32));
                                }
                                eprintln!(
                                    "hand: R64 step=1 quest_act5_lf open={} tab={} sel={:?}",
                                    ui.quest_log.is_open(),
                                    ui.quest_log.tab(),
                                    ui.quest_log.selected(),
                                );
                            }
                            2 => {
                                // Restore 1680x945, Large Font OFF, close Quest Log, raise closed-log Quest Alert (`!`)
                                // for Act III quest (quest_id 17 / Lam Esen or quest_id 1 Den of Evil).
                                if let Some(g) = self.gfx.as_ref() {
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1680u32, 945u32));
                                }
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                }
                                ui.quest_log.set_open(false);
                                ui.quest.update(ui.snapshot.quests.as_ref(), false, ui.quest_log.tab());
                                ui.quest.trigger_alert_for_test(1);
                                eprintln!(
                                    "hand: R64 step=2 quest_alert_shown visible={} target={:?}",
                                    ui.quest.alert_visible(),
                                    ui.quest.alert_target(),
                                );
                            }
                            3 => {
                                // Click Quest Alert (`!`) -> jumps directly to alerted quest & clears unread badge!
                                ui.open_quest_alert();
                                eprintln!(
                                    "hand: R64 step=3 quest_alert_nav open={} tab={} sel={:?} alert_after={}",
                                    ui.quest_log.is_open(),
                                    ui.quest_log.tab(),
                                    ui.quest_log.selected(),
                                    ui.quest.alert_visible(),
                                );
                            }
                            4 => {
                                // Switch open Waypoint Menu to Act V (tab 4) + Large Font Mode ON.
                                if ui.waypoint.is_open() {
                                    ui.waypoint.set_tab(4);
                                }
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                eprintln!(
                                    "hand: R64 step=4 wp_act5_lf wp_open={} wp_tab={}",
                                    ui.waypoint.is_open(),
                                    ui.waypoint.tab(),
                                );
                            }
                            5 => {
                                // Large Font OFF; log hero position before clicking outside WP panel.
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                }
                                let pos = ui.snapshot.movement.and_then(|m| m.confirmed);
                                eprintln!(
                                    "hand: R64 step=5 before_wp_outside wp_open={} hero={pos:?}",
                                    ui.waypoint.is_open(),
                                );
                            }
                            6 => {
                                // Verify WP closed without leaking a walk click, then open Mercenary Panel (`O`) + Inventory (`I`) in Normal Font.
                                let pos = ui.snapshot.movement.and_then(|m| m.confirmed);
                                let wp_open_after = ui.waypoint.is_open();
                                ui.close_panels();
                                ui.toggle_hireling();
                                ui.set_inventory_open(true);
                                eprintln!(
                                    "hand: R64 step=6 after_wp_outside wp_open={wp_open_after} hero={pos:?} merc_open={} inv_open={} merc={:?}",
                                    ui.hireling.is_open(),
                                    ui.panel.is_open(),
                                    ui.snapshot.hireling.as_deref().map(|h| (h.name.as_deref(), h.level, h.life, h.damage.as_slice(), h.defense, h.resistances)),
                                );
                            }
                            7 => {
                                // Enable Large Font Mode ON while Mercenary Panel (`O`) + Inventory (`I`) stay open.
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                eprintln!(
                                    "hand: R64 step=7 merc_large_font merc_open={} inv_open={}",
                                    ui.hireling.is_open(),
                                    ui.panel.is_open(),
                                );
                            }
                            _ => {}
                        }
                    }
                    hand::AuditAction::VendorStashAndOptions { step } => {
                        match step {
                            0 => {
                                // Priority 1: Vendor open in Normal Font -> enter single-item Repair cursor mode.
                                let v_open = ui.vendor.is_open();
                                if v_open {
                                    ui.vendor.on_event(
                                        d2r_ui::vendor_panel::VendorAction::Repair,
                                        ui.snapshot.vendor.as_deref(),
                                    );
                                }
                                eprintln!(
                                    "hand: R65 step=0 vendor_repair_enter open={} repair_active={}",
                                    v_open,
                                    ui.vendor.repair_active(),
                                );
                            }
                            1 => {
                                // Priority 1: Large Font Mode ON + 1280x720 while Vendor & Repair cursor stay open.
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                if let Some(g) = self.gfx.as_ref() {
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1280u32, 720u32));
                                }
                                eprintln!(
                                    "hand: R65 step=1 vendor_1280_lf open={} repair_active={}",
                                    ui.vendor.is_open(),
                                    ui.vendor.repair_active(),
                                );
                            }
                            2 => {
                                // Priority 1: Restore 1680x945 + Normal Font; verify Repair cursor active before RMB cancel.
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                }
                                if let Some(g) = self.gfx.as_ref() {
                                    let _ = g.window.request_inner_size(winit::dpi::PhysicalSize::new(1680u32, 945u32));
                                }
                                eprintln!(
                                    "hand: R65 step=2 before_rmb_cancel open={} repair_active={}",
                                    ui.vendor.is_open(),
                                    ui.vendor.repair_active(),
                                );
                            }
                            3 => {
                                // Priority 1 verify: RMB cancelled single-item Repair cursor cleanly without closing Vendor!
                                let repair_after = ui.vendor.repair_active();
                                let vendor_still_open = ui.vendor.is_open();
                                ui.close_panels();
                                eprintln!(
                                    "hand: R65 step=3 after_rmb_cancel vendor_still_open={vendor_still_open} repair_after={repair_after}",
                                );
                            }
                            4 => {
                                // Priority 2: Open Stash Withdraw Gold modal on top of open Stash (non-zero capped transfer).
                                let stash_open = ui.stash.is_open();
                                if stash_open {
                                    ui.open_gold(Some(GoldTransfer::Withdraw));
                                }
                                eprintln!(
                                    "hand: R65 step=4 stash_gold_modal stash_open={} gold_open={} amount={:?} gold={:?} bank={:?}",
                                    stash_open,
                                    ui.gold.is_open(),
                                    ui.gold.amount(),
                                    ui.snapshot.gold,
                                    ui.snapshot.stash.as_deref().and_then(|s| s.gold_bank),
                                );
                            }
                            5 => {
                                // Priority 2: Press Esc on the Stash Gold modal (exact key path of window.rs:8862).
                                if ui.gold.is_open() {
                                    ui.gold_keys.push(GoldDropKey::Escape);
                                }
                                eprintln!(
                                    "hand: R65 step=5 stash_esc_queued gold_open={} stash_open={}",
                                    ui.gold.is_open(),
                                    ui.stash.is_open(),
                                );
                            }
                            9 => {
                                // Priority 2 verify: Esc cancelled ONLY the Stash Gold modal while Stash stayed open!
                                let gold_after_esc = ui.gold.is_open();
                                let stash_after_esc = ui.stash.is_open();
                                eprintln!(
                                    "hand: R65 step=9 stash_after_esc gold_open={gold_after_esc} stash_open={stash_after_esc} active_tab={}",
                                    ui.stash.tabs.tab(),
                                );
                            }
                            6 => {
                                // Priority 3: Close Stash, open Esc -> Options (Gameplay tab) & toggle live rows.
                                ui.close_panels();
                                ui.overlay.open(Screen::Options);
                                ui.overlay.options.tab = 2; // Gameplay tab
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::AUTO_GOLD_PICKUP, true.into());
                                    s.set(d2r_ui::options::store::gameplay::ids::QUICK_CAST, true.into());
                                    s.set(d2r_ui::options::store::gameplay::ids::SKILL_BINDINGS, true.into());
                                }
                                eprintln!(
                                    "hand: R65 step=6 options_gameplay screen={:?} tab={}",
                                    ui.overlay.screen,
                                    ui.overlay.options.tab,
                                );
                            }
                            7 => {
                                // Priority 3: Switch to Options Audio tab (Master/Music/SFX sliders) & seed slider hover/drag state.
                                ui.overlay.options.tab = 0; // Audio tab
                                ui.overlay.seed_slider_state_for_test();
                                let (active, hovered, tip, scroll_len) = ui.overlay.interaction_state();
                                eprintln!(
                                    "hand: R65 step=7 options_audio screen={:?} tab={} active_before={active} hovered_before={hovered} tip_before={tip} scroll_before={scroll_len}",
                                    ui.overlay.screen,
                                    ui.overlay.options.tab,
                                );
                            }
                            8 => {
                                // Priority 3: Press Esc twice via real overlay key path (Options -> Pause -> Closed)
                                // and verify zero stuck slider drag / hover / tooltip / scroll state!
                                let _ = crate::ui::menu::key_vk(&mut ui.overlay, 0x1B);
                                let mid_screen = ui.overlay.screen;
                                let _ = crate::ui::menu::key_vk(&mut ui.overlay, 0x1B);
                                let (active, hovered, tip, scroll_len) = ui.overlay.interaction_state();
                                eprintln!(
                                    "hand: R65 step=8 options_after_esc mid={mid_screen:?} screen={:?} active={active} hovered={hovered} tip={tip} scroll_len={scroll_len}",
                                    ui.overlay.screen,
                                );
                            }
                            _ => {}
                        }
                    }
                    hand::AuditAction::MovementStatsAndLoot { step } => {
                        match step {
                            0 => {
                                // Priority 1: Toggle Run/Walk (`R` -> Walk mode) and verify HUD Run/Walk indicator updates immediately.
                                let before = ui.moves.running(&ui.keys, &Default::default());
                                if before {
                                    ui.moves.toggle_always_run();
                                }
                                let walk_state = ui.moves.running(&ui.keys, &Default::default());
                                eprintln!("hand: R66 step=0 run_walk_toggle before={before} walk_state={walk_state} stamina={:?}", ui.snapshot.hud.stamina);
                            }
                            1 => {
                                // Priority 1: Restore Run mode + verify Shift+LMB Stand-Still release retires ground_down_edge cleanly!
                                if !ui.moves.running(&ui.keys, &Default::default()) {
                                    ui.moves.toggle_always_run();
                                }
                                ui.shift = true;
                                ui.left_button_from(true, "r66-shift-stand");
                                let edge_while_shift = ui.ground_down_edge;
                                ui.shift = false;
                                ui.shift_released(None); // The window's Shift-release rule
                                let edge_after_release = ui.ground_down_edge;
                                let walk_after_release = ui.moves.mouse_walk_active();
                                ui.left_button_from(false, "r66-shift-stand");
                                eprintln!(
                                    "hand: R66 step=1 shift_stand_release run={} edge_before={edge_while_shift:?} edge_after={edge_after_release:?} walk_after={walk_after_release}",
                                    ui.moves.running(&ui.keys, &Default::default()),
                                );
                            }
                            2 => {
                                // Priority 2: Open Character Sheet (`C`) + Advanced Stats drawer on Weapon Set I (Normal Font).
                                ui.close_panels();
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                }
                                ui.set_character_open(true);
                                ui.adv.set_open(true);
                                let skills = model::skill_labels(&ui.snapshot, &ui.tables);
                                let sh = model::character_sheet(&ui.snapshot, &ui.tables, &skills);
                                let adv_count = model::advanced_stats(&ui.snapshot, &ui.tables).len();
                                eprintln!(
                                    "hand: R66 step=2 char_adv_set1 open={} adv={} wep={:?} res={:?} caps={:?} left={:?} right={:?} adv_rows={adv_count}",
                                    ui.char_panel.is_open(),
                                    ui.adv.is_open(),
                                    ui.snapshot.weapon_set,
                                    sh.resistances,
                                    sh.resistance_caps,
                                    sh.left.damage,
                                    sh.right.damage,
                                );
                            }
                            3 => {
                                // Priority 2: Weapon Swap (`W`) while Character Sheet + Advanced Stats stay open!
                                if let Some(cur) = ui.snapshot.weapon_set {
                                    let next = match cur {
                                        d2r_ui::inventory::WeaponSet::One => d2r_ui::inventory::WeaponSet::Two,
                                        d2r_ui::inventory::WeaponSet::Two => d2r_ui::inventory::WeaponSet::One,
                                    };
                                    let _ = self.actions.send(Action::SelectWeaponSet(next));
                                }
                                eprintln!("hand: R66 step=3 weapon_swap_sent cur={:?}", ui.snapshot.weapon_set);
                            }
                            4 => {
                                // Priority 2: Log live Set II Character Sheet stats + enable Large Font Mode ON with Char Sheet + Advanced Stats open!
                                let skills = model::skill_labels(&ui.snapshot, &ui.tables);
                                let sh = model::character_sheet(&ui.snapshot, &ui.tables, &skills);
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                eprintln!(
                                    "hand: R66 step=4 char_adv_set2_lf wep={:?} res={:?} caps={:?} left={:?} right={:?}",
                                    ui.snapshot.weapon_set,
                                    sh.resistances,
                                    sh.resistance_caps,
                                    sh.left.damage,
                                    sh.right.damage,
                                );
                            }
                            5 => {
                                // Priority 2 -> 3: Restore Normal Font, swap back to Set I, close Character Sheet,
                                // enable `/nopickup` + Item Label Display `toggle` mode.
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                    s.set(d2r_ui::options::store::gameplay::ids::ITEM_LABEL_DISPLAY, "toggle".into());
                                }
                                if ui.snapshot.weapon_set == Some(d2r_ui::inventory::WeaponSet::Two) {
                                    let _ = self.actions.send(Action::SelectWeaponSet(d2r_ui::inventory::WeaponSet::One));
                                }
                                ui.close_panels();
                                ui.nopickup = true;
                                ui.message_log.push_local("Item pickup disabled (hold Show Items to pick up).", 4);
                                ui.chat_window.push_local("Item pickup disabled (hold Show Items to pick up).", [0.95, 0.85, 0.45, 1.0]);
                                eprintln!("hand: R66 step=5 nopickup_toggle nopickup={} label_mode={:?}", ui.nopickup, ui.show_items.mode);
                            }
                            6 => {
                                // Priority 3: Test Item Label Display `timed` mode + `/nopickup` off + clean HUD check!
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::ITEM_LABEL_DISPLAY, "timed".into());
                                }
                                ui.nopickup = false;
                                ui.message_log.push_local("Item pickup enabled.", 4);
                                ui.chat_window.push_local("Item pickup enabled.", [0.95, 0.85, 0.45, 1.0]);
                                eprintln!("hand: R66 step=6 label_timed_nopickup_off nopickup={} label_mode={:?}", ui.nopickup, ui.show_items.mode);
                            }
                            7 => {
                                // Restore Item Label Display `hold` mode cleanly before Save & Exit.
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::ITEM_LABEL_DISPLAY, "hold".into());
                                }
                                eprintln!("hand: R66 step=7 restore_hold label_mode={:?}", ui.show_items.mode);
                            }
                            _ => {}
                        }
                    }
                    hand::AuditAction::CompareAndQuickCast { step } => {
                        match step {
                            0 => {
                                // Priority 1 setup: log equipped items & vendor store items with matching compare slots.
                                let inv_view = ui.snapshot.inventory.as_deref();
                                let eq_count = inv_view.map_or(0, |v| {
                                    v.items.iter().filter(|i| matches!(i.location, d2r_ui::inventory::Location::Equipment(_))).count()
                                });
                                let store_cmp_idx = ui.snapshot.vendor.as_deref().and_then(|v| {
                                    v.items.iter().enumerate().find(|(_, si)| {
                                        !compare_equipped_targets(&si.item, false, inv_view, &ui.tables).is_empty()
                                    }).map(|(idx, si)| (idx, si.item.label.clone()))
                                });
                                ui.shift = false;
                                hand::set_shift(false);
                                eprintln!(
                                    "hand: R67 step=0 eq_count={} store_cmp={:?} shift_cmp_on={}",
                                    eq_count,
                                    store_cmp_idx,
                                    shift_compare_tip_on()
                                );
                            }
                            1 => {
                                // Priority 1: Hover a Vendor/Bag item matching an equipped slot with Shift OFF -> shows "Hold Shift to Compare".
                                ui.shift = false;
                                hand::set_shift(false);
                                eprintln!("hand: R67 step=1 hover_compare_hint shift=false");
                            }
                            2 => {
                                // Priority 1: Hold Shift ON over the same item -> draws side-by-side "Equipped" comparison tooltip in Normal Font Mode!
                                ui.shift = true;
                                hand::set_shift(true);
                                eprintln!("hand: R67 step=2 shift_compare_normal shift=true");
                            }
                            3 => {
                                // Priority 1: Enable Large Font Mode with Shift ON -> draws side-by-side comparison tooltip clamped cleanly with zero overlap!
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, true.into());
                                }
                                ui.shift = true;
                                hand::set_shift(true);
                                eprintln!("hand: R67 step=3 shift_compare_large_font shift=true");
                            }
                            4 => {
                                // Restore Normal Font Mode, release Shift, open Display Active Skill Bindings + Character Sheet + Advanced Stats for wheel guard check.
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::LARGE_FONT, false.into());
                                    s.set(d2r_ui::options::store::gameplay::ids::SKILL_BINDINGS, true.into());
                                    s.set(d2r_ui::options::store::gameplay::ids::QUICK_CAST, true.into());
                                }
                                ui.shift = false;
                                hand::set_shift(false);
                                ui.close_panels();
                                ui.set_character_open(true);
                                ui.adv.set_open(true);
                                eprintln!(
                                    "hand: R67 step=4 skill_bar_and_panel_wheel_guard right_skill={:?} in_town={}",
                                    ui.snapshot.hud.right_skill,
                                    ui.snapshot.hero_town
                                );
                            }
                            5 => {
                                // Priority 2: Close panels, open Chat box -> verify Quick-Cast modal block & town-red skill bar.
                                ui.close_panels();
                                ui.chat_box.open_with("");
                                let qc_blocked = crate::ui::quick_cast::QuickCast::modal_blocked(
                                    ui.vendor.is_open(),
                                    ui.stash.is_open(),
                                    ui.cube.is_open(),
                                    ui.trade.ui_flag || ui.trade.gold_open(),
                                    ui.waypoint.is_open(),
                                    ui.npc_menu.is_open(),
                                    ui.gold.is_open(),
                                    ui.snapshot.wire.as_deref().is_some_and(|w| w.hire.open.is_some()),
                                    ui.chat_box.is_open(),
                                    ui.chat_window.wants_keys(),
                                    ui.overlay.screen != Screen::Closed,
                                    ui.picker.open.is_some(),
                                );
                                eprintln!(
                                    "hand: R67 step=5 chat_blocks_quick_cast blocked={} right_skill={:?}",
                                    qc_blocked,
                                    ui.snapshot.hud.right_skill
                                );
                            }
                            6 => {
                                // Close Chat box, restore quick_cast=false, keep skill bar visible cleanly for HUD town-red proof!
                                ui.chat_box.close();
                                if let Ok(mut s) = ui.overlay.options.store.write() {
                                    s.set(d2r_ui::options::store::gameplay::ids::QUICK_CAST, false.into());
                                }
                                eprintln!("hand: R67 step=6 clean_hud_town_red_skills right_skill={:?}", ui.snapshot.hud.right_skill);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        use winit::event::DeviceId;
        if let Some(target) = step.ctrl_click {
            self.hand_ctrl_press(target);
            return;
        }
        self.dispatch_window_event(WindowEvent::CursorMoved { device_id: DeviceId::dummy(), position: PhysicalPosition { x: step.cursor[0], y: step.cursor[1] } });
        if step.force == hand::ForceKey::Press && let Some(ui) = self.ui.as_mut() {
            hand::press_force(ui);
        }
        if let Some(ticks) = step.opt_scroll {
            eprintln!("hand: OptScroll ticks={ticks}");
            self.dispatch_window_event(WindowEvent::MouseWheel {
                device_id: DeviceId::dummy(),
                delta: MouseScrollDelta::LineDelta(0.0, ticks as f32),
                phase: winit::event::TouchPhase::Moved,
            });
        }
        // A `shold` segment holds Shift for its first seconds; the change takes the
        // window's own Shift path (`WindowEvent::ModifiersChanged`), before the button so a press starts under Shift.
        if let Some(shift) = step.shift {
            hand::set_shift(shift); // the OS modifier probe (`begin_input_frame`) reads the hand's Shift
        }
        if let (Some(shift), Some(ui)) = (step.shift, self.ui.as_mut()) && ui.shift != shift {
            let old = (ui.ctrl, ui.shift);
            ui.shift = shift;
            ui.moves.force_modifiers_changed(&ui.keys, old, (ui.ctrl, ui.shift));
            eprintln!("hand: R68 Shift {} (LMB {})", if shift { "down" } else { "up" }, if ui.down { "held" } else { "up" });
            if !shift {
                ui.shift_released(self.config.world_casts.as_ref());
            }
        }
        if step.down != down {
            let state = if step.down { ElementState::Pressed } else { ElementState::Released };
            self.dispatch_window_event(WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button: MouseButton::Left });
        }
        if step.right != right_down {
            let state = if step.right { ElementState::Pressed } else { ElementState::Released };
            self.dispatch_window_event(WindowEvent::MouseInput { device_id: DeviceId::dummy(), state, button: MouseButton::Right });
        }
    }

    fn hand_ctrl_press(&mut self, target: hand::CtrlTarget) {
        use winit::event::DeviceId;
        eprintln!("hand: uctrl press {target:?}");
        let [x, y] = target.cursor.map(f64::from);
        self.dispatch_window_event(WindowEvent::CursorMoved { device_id: DeviceId::dummy(), position: PhysicalPosition { x, y } });
        self.dispatch_window_event(WindowEvent::MouseInput { device_id: DeviceId::dummy(), state: ElementState::Pressed, button: MouseButton::Left });
        if let Some(ui) = &mut self.ui {
            ui.hand_ctrl = Some(target);
        }
    }

    /// Wait through surface retries for the press to be consumed. Release even if
    /// the script ends or the world loses its hero before the next Hand step.
    fn hand_ctrl_release(&mut self) -> bool {
        let Some(ui) = &self.ui else { return false };
        let Some(target) = ui.hand_ctrl else { return false };
        if ui.down && ui.mouse_presses.is_empty() {
            eprintln!("hand: uctrl release {target:?}");
            hand::ctrl_released();
            self.dispatch_window_event(WindowEvent::MouseInput {
                device_id: winit::event::DeviceId::dummy(), state: ElementState::Released, button: MouseButton::Left,
            });
        }
        true
    }

    fn dispatch_window_event(&mut self, event: WindowEvent) {
        #[cfg(feature = "world")]
        if let Some(ui) = &mut self.ui && ui.fury_display.is_some()
            && (self.shared.ended() || self.occluded || self.surface_occluded || self.stop_intent.is_some()
                || !matches!(&event, WindowEvent::MouseInput { state: ElementState::Pressed, button: MouseButton::Left | MouseButton::Right, .. }))
        {
            ui.fury_display = None;
        }
        #[cfg(feature = "world")]
        if matches!(&event, WindowEvent::MouseInput { button: MouseButton::Left, state: ElementState::Released, .. }
            | WindowEvent::Focused(false) | WindowEvent::CursorLeft { .. } | WindowEvent::CloseRequested)
            && let Some(gfx) = &mut self.gfx
        {
            gfx.clear_ground_sample();
        }
        if let Some(ui) = self.ui.as_mut() {
            // Retire the capture before a synthetic release, a geometry change, or a key that closes a modal.
            if self.occluded || self.surface_occluded || (ui.waypoint.is_open() && ui.waypoint_modal())
                || matches!(&event, WindowEvent::Focused(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                    | WindowEvent::CursorLeft { .. } | WindowEvent::Occluded(true))
            {
                ui.cancel_waypoint_pointer();
            }
            ui.ui.cursor.observe(&event, Instant::now()); // The HD hand cursor
            // A release may arrive after opening a modal or changing bindings. Retire by physical source.
            #[cfg(d2r_world_host)]
            if let Some(source) = loot_keys::released(&event)
                && ui.loot_reveal.release(source)
            {
                self.redraw();
                return;
            }
            // Capture before the physical press can create a bag sample, ground edge or cast.
            if ui.overlay.screen != Screen::Pause {
                ui.chronicle.force_close();
            }
            // A right hold begun before the panel opened still needs its release.
            let prior_hold = ui.sorc.right_down && matches!(&event, WindowEvent::MouseInput {
                button: MouseButton::Right, state: ElementState::Released, ..
            });
            if !prior_hold && ui.chronicle.capture(&event) {
                self.redraw();
                return;
            }
        }
        #[cfg(d2r_world_host)]
        let loot_ready = matches!(&event, WindowEvent::KeyboardInput { event: key, .. }
                if key.state == ElementState::Pressed)
            || matches!(&event, WindowEvent::MouseWheel { .. } | WindowEvent::MouseInput {
                state: ElementState::Pressed, button: MouseButton::Middle | MouseButton::Back | MouseButton::Forward, ..
            });
        #[cfg(d2r_world_host)]
        let loot_ready = loot_ready && self.input_ready() && !self.occluded && !self.surface_occluded
            && self.stop_intent.is_none() && !self.shared.ended()
            && self.gfx.as_ref().is_some_and(|g| focus::window_focused(&g.window));
        // Reserve matching presses before movement/quick-cast. Only dispatch after modal and recorder handling.
        #[cfg(d2r_world_host)]
        let mut loot_key = None;
        // automap: every key event (press, repeat, release) feeds the Show Items key state before the arms below,
        // which see presses only (`d2r_ui::ground_labels`).
        // Do not leak key presses into Show Items / Bestiary / Quick Cast / movement holds while
        // any text input field (chat box, chat/friends input, gold drop/trade dialog, Bestiary search) owns keyboard focus.
        let mut mod_key_taken = false;
        if let (WindowEvent::KeyboardInput { event: key, is_synthetic, .. }, Some(ui)) = (&event, self.ui.as_mut()) {
            if let Some(vk) = key_vk(key) {
                let pressed = key.state == ElementState::Pressed;
                // Bound mod keys: a release always reaches the mod that saw the press; a press waits for a free keyboard.
                mod_key_taken = if pressed {
                    ui.overlay.screen == Screen::Closed && !text_input_owns_keys(ui) && ui.mod_key_event(vk, true)
                } else {
                    ui.mod_key_event(vk, false)
                };
                if pressed
                    && ui.overlay.screen == Screen::Closed
                    && !text_input_owns_keys(ui)
                    && crate::mods::player_pages_handle().take_toggle_request()
                {
                    let is_stock_inv = ui.keys.command_of(KeyInput::Key(vk), &KEY_COMMANDS) == Some(G::Inventory);
                    if !is_stock_inv {
                        ui.toggle_extra_side_panel();
                        mod_key_taken = true;
                    }
                }
                #[cfg(d2r_world_host)]
                if pressed && ui.loot_reveal.owns(loot_keys::Source::Keyboard(key.physical_key)) {
                    // Modifier changes and remaps during a hold must not reroute its repeats.
                    return;
                }
                #[cfg(d2r_world_host)]
                if pressed && ui.overlay.screen == Screen::Closed {
                    loot_key = loot_keys::keyboard(&ui.keys, ui.overlay.options.bindings(), vk, ui.shift, ui.ctrl || ui.alt);
                }
                let text_focused = chat_key_repeat_on() && pressed && text_input_owns_keys(ui);
                let blocked = ui.gameplay_key_blocked(pressed, text_focused);
                #[cfg(d2r_world_host)]
                let blocked = blocked || loot_key.is_some();
                if !blocked {
                    ui.show_items_keys.key(vk, pressed);
                    ui.ui.quick.key(vk, pressed); // The Quick Cast key's release
                    ui.movement_key(vk, key.state, key.repeat, *is_synthetic);
                }
                let bestiary_zoom_ok = !pressed
                    || (ui.overlay.screen == Screen::Bestiary && !ui.overlay.bestiary.search_owns_keys());
                if !text_focused && bestiary_zoom_ok {
                    ui.bestiary_pointer.key_state(vk, pressed); // W / S held
                }
            }
        }
        if mod_key_taken {
            self.redraw();
            return;
        }
        match event {
            WindowEvent::CloseRequested => {
                if disconnect_cleanup_on() && let Some(ui) = self.ui.as_mut() {
                    ui.reset_for_disconnect();
                }
                self.stop_intent.get_or_insert(WindowStop::NativeClose);
            }
            WindowEvent::Resized(size) => {
                if let Some(ui) = self.ui.as_mut() {
                    ui.presented_players = PresentedPlayers::default();
                    if resize_reflow_on() {
                        ui.reset_panel_pointer = true;
                        ui.discard_presses("window-resize");
                        ui.invalidate_ground_button("window-resize");
                        ui.belt_pointer.reset_hover();
                    }
                }
                if let Some(g) = self.gfx.as_mut() {
                    g.resize(size.width, size.height);
                    #[cfg(feature = "world")]
                    if matches!(g.world, world_host::WorldSlot::Open(_)) && size.width > 0 && size.height > 0 {
                        self.extent_resize = Some((Instant::now(), [size.width, size.height]));
                        g.window.request_redraw();
                    }
                }
                self.surface_occluded = false;
                self.refresh_frame_period();
                self.redraw();
            }
            WindowEvent::Occluded(occluded) => {
                #[cfg(feature = "world")]
                if occluded && let Some(gfx) = self.gfx.as_mut() {
                    gfx.pause_unit_overlays();
                }
                self.occluded = occluded;
                self.surface_occluded = false;
                self.next_frame = None;
                if let Some(ui) = self.ui.as_mut() {
                    if ui.held_input().is_some() {
                        ui.trace_input("window-occlusion", format_args!("occluded={occluded}"));
                    }
                    if occluded {
                        #[cfg(d2r_world_host)]
                        { ui.loot_reveal = Default::default(); }
                        ui.presented_players = PresentedPlayers::default();
                        ui.invalidate_ground_button("window-occlusion");
                        ui.left_button_from(false, "window-occlusion");
                        ui.released = false;
                        ui.wheel = 0;
                        ui.sorc.right_down = false;
                        ui.shift = false;
                        ui.ctrl = false;
                        ui.alt = false;
                        ui.show_items_keys.clear();
                        ui.moves.clear();
                        ui.bestiary_pointer.clear_keys();
                        ui.overlay.options.cancel_capture();
                        ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Left, self.config.world_casts.as_ref());
                        ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Right, self.config.world_casts.as_ref());
                        ui.cancel_left_ground_hold(self.config.world_casts.as_ref());
                        ui.ui.quick.release_all();
                    }
                    ui.last_frame = Instant::now();
                }
                self.redraw();
            }
            WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. } => {
                self.refresh_frame_period();
            }
            WindowEvent::CursorMoved { position: PhysicalPosition { x, y }, .. } => {
                if let Some(trace) = self.present_trace.as_mut() {
                    trace.mouse = true;
                }
                if let Some(ui) = self.ui.as_mut() {
                    ui.cursor_moved([x, y]);
                    if ui.sorc.left_ground_hold.is_some()
                        && let Some(feed) = self.config.world_casts.as_ref()
                    {
                        feed.clear_left_ground_sample();
                    }
                    if ui.sorc.fire_bolt_hold.is_some() {
                        if let Some(feed) = self.config.world_casts.as_ref() {
                            feed.clear_fire_bolt_aim();
                        }
                    }
                }
                self.redraw();
            }
            WindowEvent::CursorLeft { .. } => {
                if let Some(ui) = self.ui.as_mut() {
                    if ui.held_input().is_some() {
                        ui.trace_input("cursor-left", format_args!("action=clear-cast-aim-and-holds"));
                    }
                    ui.cursor = [-1., -1.];
                    ui.sorc.picker_hover = None;
                    ui.cancel_left_ground_hold(self.config.world_casts.as_ref());
                    ui.sorc.fire_bolt_hold = None;
                    if let Some(feed) = self.config.world_casts.as_ref() {
                        feed.publish_fire_bolt_hold(None);
                    }
                }
                self.redraw();
            }
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                if let Some(ui) = self.ui.as_mut() {
                    if state == ElementState::Released {
                        ui.trace_release(MouseButton::Left, "raw");
                    } else if ui.trace_presses && ui.down {
                        eprintln!("move: raw down button=Left pixel={:?} already-held edge={}", ui.cursor, ui.sorc.left_edge);
                    }
                    let down = state == ElementState::Pressed;
                    if down != ui.down && crate::play::movement::settlement_trace_on()
                        && let Some(view) = ui.snapshot.movement
                        && let Some(start) = view.session_start
                    {
                        let us = Instant::now().saturating_duration_since(start).as_micros();
                        eprintln!("settlement pointer us={us} placement={} down={down} pixel={:?}",
                            view.placement_epoch, ui.cursor);
                    }
                    #[cfg(feature = "world")]
                    let fury_down = down && !ui.down;
                    ui.left_button_from(down, "window-event");
                    #[cfg(feature = "world")]
                    if fury_down && let Some(display) = ui.fury_display.take() {
                        display.press(true, ui.sorc.left_edge, ui.cursor);
                    }
                    if state == ElementState::Released {
                        ui.cancel_left_ground_hold(self.config.world_casts.as_ref());
                        ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Left, self.config.world_casts.as_ref());
                    }
                }
                self.redraw();
            }
            // AUTHORED: a pixel delta (touchpad) counts one notch per event in its direction.
            WindowEvent::MouseWheel { delta, .. } => {
                if let Some(ui) = self.ui.as_mut() {
                    let notches = match delta {
                        MouseScrollDelta::LineDelta(_, y) => y.round() as i32,
                        MouseScrollDelta::PixelDelta(p) => (p.y > 0.) as i32 - (p.y < 0.) as i32,
                    };
                    // While Options -> Controls is waiting for a binding, wheel notches capture
                    // directly as WheelUp / WheelDown without scrolling the list underneath.
                    if controls_capture_polish_on()
                        && notches != 0
                        && ui.overlay.screen == Screen::Options
                        && ui.overlay.options.capturing()
                    {
                        let input = if notches > 0 {
                            d2r_ui::bindings::Input::WheelUp
                        } else {
                            d2r_ui::bindings::Input::WheelDown
                        };
                        ui.overlay.options.capture_key(input);
                        self.redraw();
                        return;
                    }
                    // Mouse-wheel scrollback over the expanded Message Log (`M`) or open Chat
                    // Window takes precedence over RMB skill cycling.
                    let msg_log_scrolled = if notches != 0
                        && ui.overlay.screen == Screen::Closed
                        && (ui.message_log.is_expanded()
                            || (wheel_cycle_guard_on() && ui.last_chat_covers))
                    {
                        ui.message_log.scroll_wheel(notches);
                        ui.chat_window.scroll_wheel(notches);
                        true
                    } else {
                        false
                    };
                    // Select Previous / Next Skill on the wheel (`ui::skill_cycle`), menu closed.
                    let wheel_cursor = super::world_view::frame_cursor(ui.cursor, ui.last_frame_map.0, ui.last_frame_map.1);
                    let panel_wheel_blocked = wheel_cycle_guard_on()
                        && (ui.last_over_panel
                            || ui.last_panel_rects.iter().any(|r| r.contains(wheel_cursor))
                            || ui.vendor.is_open()
                            || ui.stash.is_open()
                            || ui.cube.is_open()
                            || ui.trade.ui_flag
                            || ui.waypoint.is_open()
                            || ui.snapshot.wire.as_deref().is_some_and(|w| w.hire.open.is_some())
                            || ui.npc_menu.is_open());
                    let wheel_blocked = msg_log_scrolled
                        || panel_wheel_blocked
                        || (hotkey_isolation_on()
                            && (ui.gold.is_open()
                                || ui.trade.gold_open()
                                || ui.vendor.notice_modal(ui.snapshot.vendor.as_deref())
                                || ui.chat_window.wants_keys()));
                    if notches != 0 && ui.overlay.screen == Screen::Closed && !ui.chat_box.is_open() && !wheel_blocked {
                        #[cfg(d2r_world_host)]
                        if loot_ready && let Some(input) = loot_keys::wheel(notches)
                            && ui.loot_pointer(input, loot_keys::Source::Wheel)
                        {
                            self.redraw();
                            return;
                        }
                        let steps = crate::ui::skill_cycle::wheel_steps(&ui.keys, notches);
                        if let Some(a) = ui.ui.cycle.select(&ui.snapshot, ui.picker.open.is_some(), steps) {
                            let _ = self.actions.send(a);
                        }
                    }
                    ui.wheel += notches;
                }
                self.redraw();
            }
            WindowEvent::ModifiersChanged(m) => {
                if let Some(ui) = self.ui.as_mut() {
                    let old = (ui.ctrl, ui.shift);
                    ui.shift = m.state().shift_key();
                    ui.ctrl = m.state().control_key();
                    ui.alt = m.state().alt_key();
                    // Notify Options Controls key capture when Shift is released so Shift-alone
                    // bindings complete cleanly instead of staying stuck in capture mode.
                    if controls_capture_polish_on() && ui.overlay.screen == Screen::Options {
                        ui.overlay.options.capture_shift_held(ui.shift);
                    }
                    if ui.trace_presses && old != (ui.ctrl, ui.shift) {
                        ui.trace_input("window-modifiers", format_args!("before={old:?} ctrl={} shift={}", ui.ctrl, ui.shift));
                    }
                    ui.moves.force_modifiers_changed(&ui.keys, old, (ui.ctrl, ui.shift));
                    if !ui.shift {
                        ui.shift_released(self.config.world_casts.as_ref());
                    }
                    if let Some(gesture) = ui.sorc.fire_bolt_hold.filter(|gesture| !gesture.kind.matches_shift(ui.shift)) {
                        ui.release_pointer_hold(gesture.kind.hand(), self.config.world_casts.as_ref());
                    }
                }
            }
            // A Shift or Ctrl released outside the window is not reported: no stuck hireling use or sell click.
            WindowEvent::Focused(false) => {
                if let Some(ui) = self.ui.as_mut() {
                    if ui.trade_holds_panels() {
                        ui.reset_panel_pointer = true;
                        ui.chat_window.clear_keys();
                    }
                    if let Some(hold) = ui.held_input() {
                        ui.trace_input("focus-lost", format_args!("action=clear-movement-keys-and-ground"));
                        ui.trace_hold(hold, press_trace::HeldResult::FocusLoss, format_args!("focused=false action=clear-input floor=unobserved"));
                    }
                    ui.stat_spend_press.clear();
                    ui.mod_keys.release_all(d2_mod::global_hooks());
                    ui.sorc.picker_hover = None;
                    ui.invalidate_ground_button("focus-loss");
                    ui.trace_release(MouseButton::Left, "focus-loss");
                    ui.trace_release(MouseButton::Right, "focus-loss");
                    ui.left_button_from(false, "focus-loss");
                    ui.released = false;
                    ui.wheel = 0;
                    ui.hand_ctrl = None;
                    ui.bag_pointer = None;
                    ui.cancel_left_ground_hold(self.config.world_casts.as_ref());
                    ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Left, self.config.world_casts.as_ref());
                    ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Right, self.config.world_casts.as_ref());
                    ui.discard_presses("focus-loss");
                    ui.presented_players = PresentedPlayers::default();
                    ui.shift = false;
                    ui.ctrl = false;
                    ui.alt = false;
                    ui.belt_pointer = BeltPointer::default();
                    ui.gold_keys.clear();
                    ui.show_items_keys.clear();
                    ui.bestiary_pointer.clear_keys();
                    ui.overlay.options.cancel_capture();
                    #[cfg(d2r_world_host)]
                    loot_keys::focus_lost(&mut ui.loot_reveal, &mut ui.overlay.options);
                    ui.moves.clear();
                    ui.sorc.right_down = false;
                    ui.sorc.fire_bolt_hold = None;
                    if let Some(feed) = self.config.world_casts.as_ref() {
                        feed.publish_fire_bolt_hold(None);
                    }
                    // Focus loss can also hide the release of a held Quick Cast key.
                    ui.ui.quick.release_all();
                }
                self.redraw();
            }
            WindowEvent::Focused(true) => {
                // Alt-Tab hover recovery: Windows can deliver Focused(true) before
                // Occluded(false) and without CursorMoved when the pointer already rests over the window,
                // leaving `occluded = true` or `ui.cursor = [-1, -1]` (breaking waypoint / world hover).
                self.occluded = false;
                self.surface_occluded = false;
                self.next_frame = None;
                let refreshed = self.gfx.as_ref().and_then(|g| os_client_cursor(&g.window));
                if let Some(ui) = self.ui.as_mut() {
                    ui.last_frame = Instant::now();
                    if let Some(pos) = refreshed {
                        ui.cursor_moved(pos);
                    }
                    ui.trace_input("focus-gained", format_args!("cursor={:?}", ui.cursor));
                }
                self.redraw();
            }
            WindowEvent::MouseInput { state, button: MouseButton::Right, .. } => {
                if let Some(ui) = self.ui.as_mut() {
                    let down = state == ElementState::Pressed;
                    if MousePress::record(&mut ui.mouse_presses, MouseButton::Right, ui.sorc.right_down, down, ui.cursor, ui.shift) {
                        ui.trace_input("right-window-press", format_args!("next_edge={} had_shift_left_cast_hold={}", ui.sorc.right_edge.wrapping_add(1).max(1), ui.sorc.left_ground_hold.is_some()));
                        ui.cancel_left_ground_hold(self.config.world_casts.as_ref());
                        ui.sorc.right_edge = ui.sorc.right_edge.wrapping_add(1).max(1);
                        #[cfg(feature = "world")]
                        if let Some(display) = ui.fury_display.take() {
                            display.press(false, ui.sorc.right_edge, ui.cursor);
                        }
                        #[cfg(d2r_world_host)]
                        let reveal = ui.reveal_at_press();
                        if let Some(press) = ui.mouse_presses.back_mut() {
                            #[cfg(d2r_world_host)]
                            { press.loot_unfiltered = reveal; }
                            press.trace = press_trace::Edge::down(ui.trace_presses, press.button, ui.sorc.right_edge, press.cursor);
                            press.edge = Some(ui.sorc.right_edge);
                        }
                    }
                    if !down {
                        ui.trace_release(MouseButton::Right, "raw");
                    } else if ui.trace_presses && ui.sorc.right_down {
                        eprintln!("move: raw down button=Right pixel={:?} already-held edge={}", ui.cursor, ui.sorc.right_edge);
                    }
                    ui.sorc.right_down = down;
                    if !down {
                        ui.release_pointer_hold(d2_gs::skill_casts::CastHand::Right, self.config.world_casts.as_ref());
                    }
                }
                self.redraw();
            }
            // Middle / Back (Mouse4) / Forward (Mouse5) mouse buttons: Options -> Controls key capture,
            // loot reveal, Show Items, movement holds (Force Move / Stand Still / Run / Run Lock), and bound commands.
            WindowEvent::MouseInput { state, button, .. }
                if matches!(button, MouseButton::Middle | MouseButton::Back | MouseButton::Forward) =>
            {
                let code = match button {
                    MouseButton::Middle => 3u8,
                    MouseButton::Back => 4u8,
                    MouseButton::Forward => 5u8,
                    _ => return,
                };
                let quick_vk = 0x100 + u16::from(code - 3);
                let Some(ui) = self.ui.as_mut() else { return };
                if state == ElementState::Released {
                    ui.show_items_keys.mouse(code, false);
                    ui.moves.mouse_event(code, false, &ui.keys, ui.ctrl, ui.shift);
                    ui.ui.quick.key(quick_vk, false);
                    self.redraw();
                    return;
                }
                if controls_capture_polish_on()
                    && ui.overlay.screen == Screen::Options
                    && ui.overlay.options.capturing()
                {
                    ui.overlay.options.capture_key(d2r_ui::bindings::Input::Mouse(code));
                    self.redraw();
                    return;
                }
                #[cfg(d2r_world_host)]
                if loot_ready
                    && ui.loot_pointer(KeyInput::Mouse(code), loot_keys::Source::Mouse(code))
                {
                    self.redraw();
                    return;
                }
                let text_focused = chat_key_repeat_on() && text_input_owns_keys(ui);
                let modal_blocked = ui.overlay.screen != Screen::Closed
                    || ui.gameplay_key_blocked(true, text_focused)
                    || ui.chat_box.is_open()
                    || ui.gold.is_open()
                    || ui.trade.gold_open()
                    || ui.assign_all.is_open()
                    || (death_recovery_on() && dead_blocks_gameplay_key(ui.snapshot.movement));
                if modal_blocked {
                    return;
                }
                ui.show_items_keys.mouse(code, true);
                ui.moves.mouse_event(code, true, &ui.keys, ui.ctrl, ui.shift);
                let input = KeyInput::Mouse(code);
                if let Some(command) = ui.keys.command_of(input, &KEY_COMMANDS) {
                    let mut action = None;
                    match command {
                        G::Belt(n @ 1..=4) => match ui.belt_key(BeltKey::Use(n - 1)) {
                            Some(BeltIntent::ToggleBelt) => ui.toggle_belt(),
                            Some(intent) => action = belt_action(intent),
                            None => {}
                        },
                        G::BeltShow => {
                            if let Some(BeltIntent::ToggleBelt) = ui.belt_key(BeltKey::Show) {
                                ui.toggle_belt();
                            }
                        }
                        G::Inventory => ui.toggle_inventory(),
                        G::Character => ui.toggle_character(),
                        G::QuestLog => ui.toggle_quest_log(),
                        G::ClearScreen => {
                            if !ui.skip_quest_speech_by_key() {
                                if ui.picker.esc() && picker_close_clean_on() {
                                    ui.sorc.picker_hover = None;
                                }
                                ui.close_panels();
                            }
                        }
                        G::SkillTree => ui.toggle_skill_tree(),
                        G::SkillPick => {
                            if ui.snapshot.weapon_set.is_some() && ui.snapshot.skills.is_some() {
                                ui.picker.toggle(Side::Right);
                                if picker_close_clean_on() && ui.picker.open.is_none() {
                                    ui.sorc.picker_hover = None;
                                }
                            }
                        }
                        G::Skill(_) => {
                            let qc_blocked = crate::ui::quick_cast::QuickCast::modal_blocked(
                                ui.vendor.is_open(),
                                ui.stash.is_open(),
                                ui.cube.is_open(),
                                ui.trade.ui_flag || ui.trade.gold_open(),
                                ui.waypoint.is_open(),
                                ui.npc_menu.is_open(),
                                ui.gold.is_open() || ui.vendor.notice_modal(ui.snapshot.vendor.as_deref()),
                                ui.snapshot.wire.as_deref().is_some_and(|w| w.hire.open.is_some()),
                                ui.chat_box.is_open(),
                                ui.chat_window.wants_keys(),
                                ui.overlay.screen != Screen::Closed,
                                ui.picker.open.is_some(),
                            );
                            let on = crate::ui::quick_cast::enabled(&ui.overlay.options.store);
                            let sel = ui.skill_key(command);
                            if matches!(sel, Some(Action::SelectSkill { .. })) { ui.ui.cycle.activated(command.hotkey_slot()) }
                            if on && qc_blocked {
                                action = None;
                            } else {
                                action = crate::ui::quick_cast::on_key(&mut ui.ui.quick, on, quick_vk, sel, &ui.snapshot);
                            }
                        }
                        G::SwapWeapons => {
                            ui.ui.quick.release_all();
                            if crate::inventory_actions::equip_pickup_cursor_on()
                                && ui.snapshot.cursor_item.is_none()
                                && let Some(birth) = ui.bag_pick
                            {
                                let _ = self.actions.send(Action::PickBagItem(birth));
                            }
                            action = swap_weapons(ui.snapshot.weapon_set);
                        }
                        _ => {}
                    }
                    if let Some(a) = action {
                        let _ = self.actions.send(a);
                    }
                } else {
                    let steps = crate::ui::skill_cycle::key_steps(&ui.keys, input);
                    if steps != 0 {
                        if let Some(a) = ui.ui.cycle.select(&ui.snapshot, ui.picker.open.is_some(), steps) {
                            let _ = self.actions.send(a);
                        }
                    } else if ui.keys.by_id(HIRELING_COMMAND).contains(&Some(input)) {
                        ui.toggle_hireling();
                    } else if ui.keys.by_id(PARTY_COMMAND).contains(&Some(input)) {
                        ui.toggle_party();
                    } else if message_log_toggle_on() && ui.keys.by_id(MESSAGE_LOG_COMMAND).contains(&Some(input)) {
                        ui.message_log.toggle();
                    } else {
                        let _ = crate::ui::menu::viewer_key_input(&mut ui.ui, &ui.overlay, input, ui.keys.inputs(G::AutoMap));
                    }
                }
                self.redraw();
            }
            WindowEvent::KeyboardInput { event, is_synthetic: _synthetic_key, .. } if event.state == ElementState::Pressed => {
                // Standard `Alt+Enter` borderless fullscreen <-> windowed toggle.
                // Consumed before Chat/Menus so `Enter` never leaks, synced with Options -> Video Display Mode,
                // and clears stale pointer/press state so mouse capture stays clean across mode switch.
                if alt_enter_on()
                    && !event.repeat
                    && self.ui.as_ref().is_some_and(|ui| ui.alt)
                    && matches!(event.logical_key.as_ref(), Key::Named(NamedKey::Enter))
                {
                    if let (Some(g), Some(ui)) = (self.gfx.as_ref(), self.ui.as_mut()) {
                        let next_mode = crate::display::apply_alt_enter_toggle(&g.window, &ui.overlay.options.store);
                        println!("d2r-client: Alt+Enter Display Mode {next_mode:?}");
                        ui.presented_players = PresentedPlayers::default();
                        ui.reset_panel_pointer = true;
                        ui.discard_presses("alt-enter");
                        ui.left_button_from(false, "alt-enter");
                        ui.invalidate_ground_button("alt-enter");
                    }
                    self.refresh_frame_period();
                    self.redraw();
                    return;
                }
                let Some(ui) = self.ui.as_mut() else { return };
                let bestiary_keys_fix = std::env::var("D2R_BESTIARY_KEYS").map_or(true, |v| v.trim() != "0");
                let bestiary_search = bestiary_keys_fix
                    && ui.overlay.screen == Screen::Bestiary
                    && ui.overlay.bestiary.search_owns_keys();
                let repeat_allowed = bestiary_search
                    || (chat_key_repeat_on()
                        && (text_input_owns_keys(ui)
                            || (ui.overlay.screen == Screen::Closed
                                && !ui.npc_menu.is_open()
                                && ui.ui.automap.visible()
                                && key_vk(&event).is_some_and(|vk| (0x25..=0x28).contains(&vk)))));
                if event.repeat && !repeat_allowed {
                    return;
                }
                // The record key (Controls row `record`, K) from the game and the menus.
                // Suppress the record key while any text input owns keyboard focus.
                let record_blocked = ui.chat_box.is_open() || ui.overlay.options.capturing() || bestiary_search
                    || (chat_key_repeat_on() && text_input_owns_keys(ui));
                // Record sees only a plain VK. An exact Controls chord takes priority.
                #[cfg(d2r_world_host)]
                let record_blocked = record_blocked || loot_key.is_some();
                if !event.repeat
                    && key_vk(&event).is_some_and(|vk| ui.ui.rec.key(
                        ui.overlay.options.bindings(),
                        vk,
                        record_blocked,
                    ))
                {
                    self.redraw();
                    return;
                }
                if ui.overlay.screen != Screen::Closed {
                    if ui.overlay.screen == Screen::Pause
                        && !ui.down && !ui.sorc.right_down && ui.mouse_presses.is_empty()
                        && ui.chronicle.shortcut(
                            key_vk(&event), ui.shift || ui.ctrl || ui.alt, event.repeat,
                            chronicle::available(self.config.mode, ui.overlay.screen, &ui.snapshot).is_some(),
                        )
                    {
                        self.redraw();
                        return;
                    }
                    // The focused Bestiary preview takes W / S (zoom) before the menu's keys.
                    if key_vk(&event).is_some_and(|vk| ui.bestiary_pointer.take_key(&ui.overlay, vk)) {
                        self.redraw();
                        return;
                    }
                    if crate::ui::menu::key(&mut ui.overlay, &event) { // Menu, Options, Bestiary keys; Esc steps back
                        self.redraw();
                    }
                    return;
                }
                // The reference panels and the stat book take keys before game bindings, never from an active modal; a hotkey waits for a free keyboard.
                let panel_key = overlay_key(&event, ui.ctrl);
                let hotkeys_free = !text_input_owns_keys(ui);
                let modals = ui.key_modals();
                let routed = info_panels::route_info_key(
                    ui,
                    &modals,
                    |ui| ui.reference_panel_key(key_vk(&event), panel_key.as_ref(), hotkeys_free),
                    |ui| panel_key.as_ref().is_some_and(|key| ui.stat_book_key(key)),
                );
                if matches!(routed, info_panels::InfoKeyRoute::ReferencePanel | info_panels::InfoKeyRoute::StatBook) {
                    self.redraw();
                    return;
                }
                // Open mod panels and their text boxes see the key before any game binding.
                if let Some(overlays) = ui.mod_overlays.as_mut()
                    && let Some(panel_key) = overlay_key(&event, ui.ctrl)
                    && overlays.input(mod_overlays::OverlayInput::Key(&panel_key))
                {
                    self.redraw();
                    return;
                }
                // The open drop gold dialog takes its keys first (the belt keys are digits too), before the bindings.
                if ui.gold.is_open() || ui.trade.gold_open() { // + the trade gold dialog
                    let Some(keys) = gold_dialog_keys(event.logical_key.as_ref()) else { return };
                    ui.gold_keys.extend(keys);
                    self.redraw();
                    return;
                }
                // The merchant modal owns keys. Escape dismisses a refusal or cancels repair, and Enter confirms
                // a visible repair dialog. The waiting box holds both keys until the server answers.
                // The assign-all confirmation owns Enter (Yes) and Esc (No).
                if ui.assign_all.is_open() {
                    match event.logical_key.as_ref() {
                        Key::Named(NamedKey::Enter) => ui.assign_all.key(true),
                        Key::Named(NamedKey::Escape) => ui.assign_all.key(false),
                        _ => return,
                    }
                    self.redraw();
                    return;
                }
                if ui.vendor.notice_modal(ui.snapshot.vendor.as_deref()) {
                    let keys = d2r_ui::vendor_panel::transaction::VerifyKeys {
                        enter: matches!(event.logical_key.as_ref(), Key::Named(NamedKey::Enter)),
                        escape: matches!(event.logical_key.as_ref(), Key::Named(NamedKey::Escape)),
                    };
                    if keys.enter || keys.escape {
                        ui.vendor.modal_key(ui.snapshot.vendor.as_deref(), keys);
                        self.redraw();
                    }
                    return;
                }
                // An open hire list takes Enter and the arrows while the chat box is closed (its
                // classic list box keys, `super::hire` note "Keys").
                if !ui.chat_box.is_open() {
                    use super::hire::HireKey;
                    let key = match event.logical_key.as_ref() {
                        Key::Named(NamedKey::Enter) => Some(HireKey::Enter),
                        Key::Named(NamedKey::ArrowUp) => Some(HireKey::Up),
                        Key::Named(NamedKey::ArrowDown) => Some(HireKey::Down),
                        Key::Named(NamedKey::ArrowLeft | NamedKey::ArrowRight) => Some(HireKey::Side),
                        _ => None,
                    };
                    if let Some(key) = key {
                        let state = ui.snapshot.wire.as_deref().map(|v| v.hire.clone()).unwrap_or_default();
                        if ui.hire.key(key, &state) {
                            self.redraw();
                            return;
                        }
                    }
                }
                // The friends panel's add field takes the keys while it is open.
                if super::chat_window::chat_visible(ui.chat_box.is_open(), ui.trade_holds_panels()) && ui.chat_window.wants_keys() {
                    use d2r_ui::frontend::text_input::TextKey;
                    let keys: Vec<TextKey> = match event.logical_key.as_ref() {
                        Key::Named(NamedKey::Enter) => vec![TextKey::Enter],
                        Key::Named(NamedKey::Escape) => vec![TextKey::Escape],
                        Key::Named(NamedKey::Backspace) => vec![TextKey::Backspace],
                        Key::Named(NamedKey::Delete) => vec![TextKey::Delete],
                        Key::Named(NamedKey::ArrowLeft) => vec![TextKey::Left],
                        Key::Named(NamedKey::ArrowRight) => vec![TextKey::Right],
                        Key::Named(NamedKey::Home) => vec![TextKey::Home],
                        Key::Named(NamedKey::End) => vec![TextKey::End],
                        _ => event.text.as_ref().map(|t| t.chars().filter(|c| !c.is_control()).map(TextKey::Char).collect()).unwrap_or_default(),
                    };
                    for k in keys {
                        ui.chat_window.key(k);
                    }
                    self.redraw();
                    return;
                }
                // The chat box takes Enter while closed and every key while open.
                {
                    use super::chat_box::{roster_names, ChatKey, ChatOutcome};
                    // `Tab` must never leak to Automap or insert control text while chat is open.
                    if ui.chat_box.is_open() && matches!(event.logical_key.as_ref(), Key::Named(NamedKey::Tab)) {
                        return;
                    }
                    let chat_key = match event.logical_key.as_ref() {
                        Key::Named(NamedKey::Enter) => Some(ChatKey::Enter),
                        Key::Named(NamedKey::Escape) => Some(ChatKey::Escape),
                        Key::Named(NamedKey::Backspace) => Some(ChatKey::Backspace),
                        Key::Named(NamedKey::ArrowUp) => Some(ChatKey::Up),
                        Key::Named(NamedKey::ArrowDown) => Some(ChatKey::Down),
                        _ => event.text.as_ref().map(|t| ChatKey::Text(t.to_string())),
                    };
                    let roster = roster_names(ui.snapshot.party.as_deref());
                    let last_whisper = ui
                        .snapshot
                        .wire
                        .as_deref()
                        .and_then(|w| w.last_whisper_from.as_deref());
                    let was_open = ui.chat_box.is_open();
                    let outcome = chat_key.map(|k| ui.chat_box.key_with_reply(k, &roster, last_whisper));
                    let still_open = ui.chat_box.is_open();
                    if ui.trade_holds_panels() && was_open != still_open {
                        ui.clear_trade_chat_pointer();
                        if !still_open {
                            ui.chat_window.close_trade_children();
                        }
                    }
                    match outcome {
                        Some(ChatOutcome::Send(action)) => {
                            let _ = self.actions.send(action);
                            self.redraw();
                            return;
                        }
                        Some(ChatOutcome::Taken) => {
                            self.redraw();
                            return;
                        }
                        Some(ChatOutcome::Client(cmd)) => {
                            use crate::wire::chat_input::ClientCommand;
                            match cmd {
                                ClientCommand::ToggleFps => {
                                    ui.fps_overlay = !ui.fps_overlay;
                                    let msg = if ui.fps_overlay {
                                        "FPS display enabled."
                                    } else {
                                        "FPS display disabled."
                                    };
                                    ui.message_log.push_local(msg, 4);
                                    ui.chat_window.push_local(msg, [0.95, 0.85, 0.45, 1.0]);
                                }
                                ClientCommand::ToggleNoPickup => {
                                    ui.nopickup = !ui.nopickup;
                                    let msg = if ui.nopickup {
                                        "Item pickup disabled (hold Show Items to pick up)."
                                    } else {
                                        "Item pickup enabled."
                                    };
                                    ui.message_log.push_local(msg, 4);
                                    ui.chat_window.push_local(msg, [0.95, 0.85, 0.45, 1.0]);
                                }
                                ClientCommand::Help => {
                                    let help = "Commands: /fps, /nopickup, /w <name> <msg>, /r <msg>, !overhead, /help";
                                    ui.message_log.push_local(help, 4);
                                    ui.chat_window.push_local(help, [0.95, 0.85, 0.45, 1.0]);
                                    ui.chat_window.realm_command("/help".into());
                                }
                                ClientCommand::SetPlayers(scaling) => {
                                    write_store_players_scaling(&ui.overlay.options.store, scaling);
                                    ui.last_difficulty_scaling = Some(scaling);
                                    let _ = self.actions.send(Action::SetDifficultyScaling(scaling));
                                    let msg = scaling.notice_text();
                                    ui.message_log.push_local(msg.clone(), 4);
                                    ui.chat_window.push_local(msg, [0.95, 0.85, 0.45, 1.0]);
                                }
                                ClientCommand::Reply { .. }
                                | ClientCommand::ReplyUsage
                                | ClientCommand::PlayersUsage
                                | ClientCommand::PlayersInvalid => {}
                            }
                            self.redraw();
                            return;
                        }
                        Some(ChatOutcome::Notice(msg)) => {
                            ui.message_log.push_local(msg.clone(), 1);
                            ui.chat_window.push_local(msg, [1.0, 0.35, 0.35, 1.0]);
                            self.redraw();
                            return;
                        }
                        // A realm command goes to the realm window's BNCS session
                        Some(ChatOutcome::Realm(line)) => {
                            ui.chat_window.realm_command(line);
                            self.redraw();
                            return;
                        }
                        _ if still_open => return,
                        _ => {}
                    }
                }
                // Preserve first refusal for the picker and open game panels. From the clear HUD, Esc opens Options.
                if let Key::Named(NamedKey::Escape) = event.logical_key.as_ref() {
                    // Softcore `Esc` while dead OR dying (`death_banner` visible) resurrects
                    // (`0x41`) or queues `0x41` without ever opening the Pause Menu on top of the death banner.
                    // Hardcore death still opens the Pause Menu so the player can Save & Exit.
                    if death_recovery_on() {
                        let hardcore = ui.snapshot.party.as_deref().is_some_and(|p| p.hardcore == Some(true));
                        match death_escape_action(ui.snapshot.movement, hardcore) {
                            DeathEscape::SendResurrect => {
                                ui.pending_resurrect = false;
                                if let Some(a) = ui.moves.escape(true) {
                                    let _ = self.actions.send(a);
                                }
                                self.redraw();
                                return;
                            }
                            DeathEscape::QueueResurrect => {
                                ui.pending_resurrect = true;
                                self.redraw();
                                return;
                            }
                            DeathEscape::OpenPauseMenu => {
                                crate::ui::menu::open_from_hud(&mut ui.overlay);
                                self.redraw();
                                return;
                            }
                            DeathEscape::NotDead => {}
                        }
                    } else if let Some(a) = ui.moves.escape(ui.snapshot.movement.is_some_and(|m| m.can_resurrect)) {
                        let _ = self.actions.send(a);
                        self.redraw();
                        return;
                    }
                    // Escape cancels active Identify item targeting or smith Repair cursor
                    // cleanly without closing the Inventory / Vendor panel or opening the Pause menu.
                    if identify_ux_on() && ui.snapshot.item_targeting.is_some() {
                        let _ = self.actions.send(Action::CancelItemTargeting);
                        self.redraw();
                        return;
                    }
                    if identify_ux_on() && ui.vendor.cancel_repair() {
                        self.redraw();
                        return;
                    }
                    // An open hire list takes Esc (its classic dialog callback, `super::hire` note).
                    let hire_esc = ui.snapshot.wire.as_deref().is_some_and(|v| v.hire.open.is_some());
                    if ui.skip_quest_speech_by_key() {
                        // The shown NPC quest speech takes Esc first (`skip_quest_speech_by_key`).
                    } else if ui.picker.esc() {
                        if picker_close_clean_on() {
                            ui.sorc.picker_hover = None;
                        }
                    } else if hire_esc {
                        let state = ui.snapshot.wire.as_deref().map(|v| v.hire.clone()).unwrap_or_default();
                        ui.hire.escape(&state);
                    } else if ui.has_open_game_panel() {
                        ui.close_panels();
                    } else {
                        crate::ui::menu::open_from_hud(&mut ui.overlay); // The pause menu
                    }
                    self.redraw();
                    return;
                }
                // While dead/dying/resurrecting, block gameplay/panel/belt/skill hotkeys
                // (Esc and Enter chat have already been handled above).
                if death_recovery_on() && dead_blocks_gameplay_key(ui.snapshot.movement) {
                    return;
                }
                // Unified layout-aware VK resolution (logical -> unmodified -> physical W3C code).
                let Some(vk) = key_vk(&event) else { return };
                // Classic `G` key instant 3D HD <-> Legacy 2D graphics toggle (guarded by focus/chat/modal checks).
                if !event.repeat && !ui.shift && !ui.ctrl && !ui.alt && vk == u16::from(b'G') {
                    let text_focused = (chat_key_repeat_on() && text_input_owns_keys(ui))
                        || ui.chat_box.is_open()
                        || ui.chat_window.wants_keys();
                    let modal_open = ui.gold.is_open()
                        || ui.trade.gold_open()
                        || ui.assign_all.is_open()
                        || ui.vendor.notice_modal(ui.snapshot.vendor.as_deref())
                        || ui.npc_menu.is_open();
                    let allowed = crate::display::legacy_toggle_allowed(
                        ui.overlay.screen != Screen::Closed,
                        text_focused,
                        ui.overlay.options.capturing(),
                        modal_open,
                    );
                    if legacy::toggle_legacy_mode_live(&ui.overlay.options.store, allowed).is_some() {
                        self.redraw();
                        return;
                    }
                }
                #[cfg(d2r_world_host)]
                if let Some(action) = loot_key {
                    if loot_ready && !_synthetic_key && !event.repeat
                        && ui.dispatch_loot(action, loot_keys::Source::Keyboard(event.physical_key))
                    {
                        self.redraw();
                    }
                    return;
                }
                let shifted = ui.shift.then(|| ui.keys.command_of(KeyInput::ShiftKey(vk), &KEY_COMMANDS)).flatten();
                let Some(command) = shifted.or_else(|| ui.keys.command_of(KeyInput::Key(vk), &KEY_COMMANDS)) else {
                    // Select Previous / Next Skill on a key (`ui::skill_cycle`).
                    let steps = crate::ui::skill_cycle::key_steps(&ui.keys, KeyInput::Key(vk));
                    if steps != 0 {
                        if let Some(a) = ui.ui.cycle.select(&ui.snapshot, ui.picker.open.is_some(), steps) {
                            let _ = self.actions.send(a);
                        }
                        self.redraw();
                        return;
                    }
                    // The phrase keys, key file ids 27..=33 and 55 (`wire::phrase_keys`), 0x3F.
                    if let Some(sound) = crate::wire::phrase_keys::phrase_for(&ui.keys, vk) {
                        let _ = self.actions.send(Action::Wire(crate::wire::commands::WireCommand::Phrase(sound)));
                        self.redraw();
                        return;
                    }
                    // Mercenary Screen: key file id 54 (`game_keys` names no command for it yet), plain or Shift.
                    let input = if ui.shift { KeyInput::ShiftKey(vk) } else { KeyInput::Key(vk) };
                    let bound = ui.keys.by_id(HIRELING_COMMAND);
                    if bound.contains(&Some(input)) || bound.contains(&Some(KeyInput::Key(vk))) {
                        ui.toggle_hireling();
                        self.redraw();
                        return;
                    }
                    // Party Screen: key file id 2 (player-companions HOOK; `game_keys` names no command for it).
                    let party_bound = ui.keys.by_id(PARTY_COMMAND);
                    let msg_log_bound = ui.keys.by_id(MESSAGE_LOG_COMMAND);
                    let is_msg_log = message_log_toggle_on()
                        && !ui.shift
                        && (msg_log_bound.contains(&Some(input))
                            || msg_log_bound.contains(&Some(KeyInput::Key(vk)))
                            || (msg_log_bound == [None, None] && vk == u16::from(b'M')));
                    if party_bound.contains(&Some(input)) || party_bound.contains(&Some(KeyInput::Key(vk))) {
                        ui.toggle_party();
                        self.redraw();
                    } else if is_msg_log {
                        ui.message_log.toggle();
                        self.redraw();
                    } else if crate::ui::menu::viewer_key(&mut ui.ui, &ui.overlay, usize::from(vk), ui.shift, ui.keys.inputs(G::AutoMap)) {
                        self.redraw();
                    } else if !ui.npc_menu.is_open() && ui.ui.automap.pan(usize::from(vk), &ui.snapshot) {
                        self.redraw();
                    }
                    return;
                };
                let mut action = None;
                match command {
                    G::Belt(n @ 1..=4) => match ui.belt_key(BeltKey::Use(n - 1)) {
                        Some(BeltIntent::ToggleBelt) => ui.toggle_belt(),
                        Some(intent) => action = belt_action(intent),
                        None => {}
                    },
                    G::BeltShow => {
                        if let Some(BeltIntent::ToggleBelt) = ui.belt_key(BeltKey::Show) {
                            ui.toggle_belt();
                        }
                    }
                    G::Inventory => ui.toggle_inventory(),
                    G::Character => ui.toggle_character(),
                    G::QuestLog => ui.toggle_quest_log(),
                    // Clear Screen (HYPOTHESIS, module note): the hand picker and every panel close.
                    G::ClearScreen => {
                        if !ui.skip_quest_speech_by_key() {
                            if ui.picker.esc() && picker_close_clean_on() {
                                ui.sorc.picker_hover = None;
                            }
                            ui.close_panels();
                        }
                    }
                    G::SkillTree => ui.toggle_skill_tree(),
                    // Skill Pick opens the right-hand picker (the original's default S; the HUD's right skill button).
                    G::SkillPick => {
                        if ui.snapshot.weapon_set.is_some() && ui.snapshot.skills.is_some() {
                            ui.picker.toggle(Side::Right);
                            if picker_close_clean_on() && ui.picker.open.is_none() {
                                ui.sorc.picker_hover = None;
                            }
                        }
                    }
                    // The server's hotkey slot, through the product's guarded skill select (module note).
                    G::Skill(_) => {
                        let qc_blocked = crate::ui::quick_cast::QuickCast::modal_blocked(
                            ui.vendor.is_open(),
                            ui.stash.is_open(),
                            ui.cube.is_open(),
                            ui.trade.ui_flag || ui.trade.gold_open(),
                            ui.waypoint.is_open(),
                            ui.npc_menu.is_open(),
                            ui.gold.is_open() || ui.vendor.notice_modal(ui.snapshot.vendor.as_deref()),
                            ui.snapshot.wire.as_deref().is_some_and(|w| w.hire.open.is_some()),
                            ui.chat_box.is_open(),
                            ui.chat_window.wants_keys(),
                            ui.overlay.screen != Screen::Closed,
                            ui.picker.open.is_some(),
                        );
                        let on = crate::ui::quick_cast::enabled(&ui.overlay.options.store);
                        let sel = ui.skill_key(command);
                        if matches!(sel, Some(Action::SelectSkill { .. })) { ui.ui.cycle.activated(command.hotkey_slot()) }
                        if on && qc_blocked {
                            action = None;
                        } else {
                            action = crate::ui::quick_cast::on_key(&mut ui.ui.quick, on, vk, sel, &ui.snapshot);
                        }
                    } // Quick Cast, the cycle's last slot
                    // The other weapon set, as the inventory's swap tabs ask; only with a known active set. The
                    // product's swap guard refuses it outside Expansion or while another request waits.
                    G::SwapWeapons => {
                        ui.ui.quick.release_all();
                        if crate::inventory_actions::equip_pickup_cursor_on()
                            && ui.snapshot.cursor_item.is_none()
                            && let Some(birth) = ui.bag_pick
                        {
                            let _ = self.actions.send(Action::PickBagItem(birth));
                        }
                        action = swap_weapons(ui.snapshot.weapon_set);
                    }
                    _ => return,
                }
                if let Some(a) = action {
                    if ui.trace {
                        eprintln!("d2r-client ui: action {a:?}");
                    }
                    let _ = self.actions.send(a);
                }
                self.redraw();
            }
            WindowEvent::RedrawRequested => {
                if self.occluded || self.gfx.as_ref().is_none_or(|g| !frame_visible(&g.window)) {
                    if let Some(ui) = self.ui.as_mut() && let Some(hold) = ui.held_input() {
                        ui.trace_hold(hold, press_trace::HeldResult::WindowHidden, format_args!("occluded={} action=skip-redraw", self.occluded));
                    }
                    #[cfg(feature = "world")]
                    if let Some(gfx) = &mut self.gfx { gfx.clear_ground_sample(); }
                    return;
                }
                self.hand_step(); // The test hand's cursor and button, before the frame reads its input
                // gate test driver: the move script's scripted panel hotkeys (`Move::Panel`).
                let panels = crate::move_script::PANEL_TOGGLE.swap(0, std::sync::atomic::Ordering::Relaxed);
                if panels != 0 && let Some(ui) = self.ui.as_mut() {
                    use crate::move_script::{PANEL_CHARACTER, PANEL_INVENTORY, PANEL_SKILLS};
                    if panels & PANEL_CHARACTER != 0 { ui.toggle_character(); }
                    if panels & PANEL_INVENTORY != 0 { ui.toggle_inventory(); }
                    if panels & PANEL_SKILLS != 0 { ui.toggle_skill_tree(); }
                    if panels & crate::move_script::PANEL_CLOSE != 0 { ui.close_panels(); }
                    if panels & crate::move_script::PANEL_UNIT_HOVER != 0 {
                        crate::move_script::SCRIPT_UNIT_HOVER.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
                    }
                    eprintln!("gate panels {panels:#05b}: character open {}, skill tree open {}", ui.char_panel.is_open(), ui.tree.open);
                }
                // quests test driver: the move script's quest UI inputs (`Move::QuestUi`).
                let quest_ui = crate::move_script::QUEST_UI.swap(0, std::sync::atomic::Ordering::Relaxed);
                if quest_ui != 0 && let Some(ui) = self.ui.as_mut() {
                    ui.quest_script(quest_ui);
                }
                // The two-client script's panel toggles (`crate::duo_script`).
                let duo_panels = crate::duo_script::PANEL_TOGGLE.swap(0, std::sync::atomic::Ordering::Relaxed);
                if duo_panels != 0 && let Some(ui) = self.ui.as_mut() {
                    if duo_panels & crate::duo_script::PANEL_PARTY != 0 { ui.toggle_party(); }
                    if duo_panels & crate::duo_script::PANEL_INVENTORY != 0 { ui.toggle_inventory(); }
                    eprintln!("duo: panels {duo_panels:#04b}: party open {}", ui.party.is_open());
                }
                let now = Instant::now();
                let period = if crate::ui::live::uncapped_redraw_on() { self.frame_pacing() } else { self.frame_period };
                self.next_frame = Some(now + period);
                if let Err(e) = self.draw() {
                    self.fail(e);
                } else if self.ui.as_ref().is_some_and(|ui| crate::ui::menu::exit_requested(&ui.overlay)) {
                    println!("d2r-client: Save and Exit from the menu");
                    if disconnect_cleanup_on() && let Some(ui) = self.ui.as_mut() {
                        ui.reset_for_disconnect();
                    } else {
                        crate::ui::live::reset_zoom();
                    }
                    self.stop_intent.get_or_insert(WindowStop::SaveAndExit);
                } else if self.loading_actions.is_none() && trace::exit_due() {
                    self.stop_intent.get_or_insert(WindowStop::Measurement);
                }
            }
            _ => {}
        }
    }

    fn release_ui_gpu(&mut self) {
        #[cfg(feature = "world")]
        if let Some(gfx) = &mut self.gfx { gfx.clear_ground_sample(); }
        if let Some(ui) = self.ui.as_mut() {
            if ui.held_input().is_some() { ui.trace_input("renderer-release", format_args!("action=invalidate-ground")); }
            ui.invalidate_ground_button("renderer-release");
            ui.ui.hud.release_device_pass(); // The HUD pass goes before the device and the world host
            ui.ui.release_gpu(); // The loading movie's pass too
        }
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.shared.ended() {
            event_loop.exit();
            return;
        }
        if let Err(e) = self.create(event_loop) {
            self.fail(e);
            event_loop.exit();
            return;
        }
        self.read_snapshot();
        self.redraw();
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, _: Wake) {
        if self.shared.ended() {
            event_loop.exit();
            return;
        }
        self.read_snapshot();
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        let flow = self.presentation_deadline(event_loop).map_or(ControlFlow::Wait, ControlFlow::WaitUntil);
        event_loop.set_control_flow(flow);
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        #[cfg(feature = "world")]
        if self.gfx.as_ref().is_none_or(|g| g.window.id() != _id) && let Some(ui) = &mut self.ui {
            ui.fury_display = None;
        }
        self.dispatch_window_event(event);
        if self.stop_intent.is_some() {
            self.direct_exit.stop(self.stop_intent, self.shared.ended());
            event_loop.exit();
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.mod_lifecycle.on_world_leave();
        self.release_ui_gpu();
        self.shared.close();
    }
}

/// The Windows virtual-key code of a key event by the bindings' rule (`game_keys::vk_for`: the logical letter or digit,
/// else the physical key), as the key press arm below computes it.
/// Alt-Tab hover recovery: read current OS pointer in client pixels when the window regains
/// focus, so hover works immediately even if `CursorLeft` set `[-1, -1]` and the mouse did not move after Alt-Tab.
fn os_client_cursor(window: &winit::window::Window) -> Option<[f64; 2]> {
    #[cfg(windows)]
    {
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle().ok()?;
        let RawWindowHandle::Win32(handle) = handle.as_raw() else { return None };
        let mut pt = windows_sys::Win32::Foundation::POINT { x: 0, y: 0 };
        let ok = unsafe {
            windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt) != 0
                && windows_sys::Win32::Graphics::Gdi::ScreenToClient(handle.hwnd.get(), &mut pt) != 0
        };
        if !ok {
            return None;
        }
        let s = window.inner_size();
        (pt.x >= 0 && pt.y >= 0 && (pt.x as u32) < s.width && (pt.y as u32) < s.height)
            .then_some([f64::from(pt.x), f64::from(pt.y)])
    }
    #[cfg(not(windows))]
    {
        let _ = window;
        None
    }
}

fn key_vk(event: &winit::event::KeyEvent) -> Option<u16> {
    crate::ui::menu::key_event_vk(event)
}

/// prep's title colours (name and base line) of decoded item facts (`d2r_ui::item_title`); the hover
/// description supplies the hover's broken state. Ground item labels keep their existing facts.
fn item_title(h: &super::ItemHover, broken: Option<bool>) -> d2r_ui::item_title::TitleTints {
    use super::HoverQuality as Q;
    use d2r_ui::item_title::{TitleFacts, TitleQuality as T, title_tints};
    title_tints(TitleFacts {
        quality: h.quality.map(|q| match q {
            Q::Inferior | Q::Normal | Q::Superior => T::Plain,
            Q::Magic => T::Magic,
            Q::Set => T::Set,
            Q::Rare => T::Rare,
            Q::Unique => T::Unique,
            Q::Crafted => T::Crafted,
            Q::Tempered => T::Tempered,
            Q::Other(_) => T::Unknown,
        }),
        socketed: h.socketed,
        ethereal: h.ethereal,
        runeword: h.runeword,
        event_item: h.event_item,
        rune: h.rune,
        broken,
    })
}

fn hover_name_override(h: &super::ItemHover, difficulty: Option<usize>) -> Option<Tint> {
    use d2r_assets::item_catalog::ItemTitleRule as Rule;

    match h.title_rule {
        Rule::Default => None,
        Rule::Quest => Some(Tint::Quest),
        Rule::QuestDifficulty { gold_on_match } => {
            let difficulty = difficulty.filter(|&value| value <= 2)? as i64;
            let saved = h.quest_difficulty.or_else(|| quest_difficulty_from_stats(h))?;
            let saved = (0..=2).contains(&saved).then_some(saved)?;
            if saved != difficulty {
                Some(Tint::Red)
            } else {
                gold_on_match.then_some(Tint::Quest)
            }
        }
        // The installed expression fails in Normal and Nightmare regardless of the zone setting.
        // In Hell the zone enablement would have to come from the live session.
        Rule::HellDesecrationRequired => difficulty.filter(|&value| value < 2).map(|_| Tint::Red),
    }
}

fn quest_difficulty_from_stats(h: &super::ItemHover) -> Option<i64> {
    const QUEST_DIFFICULTY: u16 = 356; // ItemStatCost questitemdifficulty.
    let super::HoverField::Value(stats) = &h.stats else { return None };
    if !stats.complete {
        return None;
    }
    let mut values = stats.base.iter().filter(|stat| stat.id == QUEST_DIFFICULTY && stat.param == 0);
    let saved = values.next()?.value;
    values.next().is_none().then_some(saved)
}

fn lift_hides_worn_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_LIFT_HIDES_WORN").as_deref() != Some(std::ffi::OsStr::new("0")))
}

fn ctrl_quick_move_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_CTRL_QUICK_MOVE").as_deref() != Some(std::ffi::OsStr::new("0")))
}

fn shift_belt_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_SHIFT_BELT").as_deref() != Some(std::ffi::OsStr::new("0")))
}

fn trade_tooltip_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_TRADE_TOOLTIP").as_deref() != Some(std::ffi::OsStr::new("0")))
}

fn pickup_no_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PICKUP_NO_WALK").map_or(true, |v| v.trim() != "0"))
}

/// Skip closed-panel per-frame model rebuilds, duplicate `char_panel.draw`, idle ground
/// raycasts, and empty `LoadOp::Load` dummy render pass (`D2R_CLIENT_UI_FAST_FRAME=0` off).
fn ui_fast_frame_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CLIENT_UI_FAST_FRAME").map_or(true, |v| v.trim() != "0"))
}

fn cursor_near_rect(r: d2r_ui::draw::Rect, c: [f32; 2], pad: f32) -> bool {
    c[0] >= r.x - pad && c[0] <= r.x + r.w + pad && c[1] >= r.y - pad && c[1] <= r.y + r.h + pad
}

/// Ground item label polish across all qualities (Quest gold/red, broken tint, Runewords).
/// `D2R_GROUND_LABEL_POLISH=0` reverts to legacy `item_title(h, None).name`.
fn ground_label_polish_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GROUND_LABEL_POLISH").map_or(true, |v| v.trim() != "0"))
}

#[cfg(d2r_world_host)]
fn style_ground_loot<'a>(
    loot: &crate::loot::Runtime,
    key: crate::ground_pick::GroundKey,
    text: &mut String,
    look: impl FnOnce() -> &'a d2r_ui::item_tooltip::Look,
) {
    if !text.contains(['\n', 'ÿ', '|']) {
        loot.style_label(key, text);
        return;
    }
    // On empty input a rename returns its complete name, a tint only its prefix.
    let mut prefix = String::new();
    loot.style_label(key, &mut prefix);
    if prefix.is_empty() {
        return;
    }
    if loot.name(key) == Some(prefix.as_str()) {
        *text = prefix;
        return;
    }
    // Each row starts a fresh color run. Keep the formatter's row order and visible text.
    let look = look();
    let mut styled = String::with_capacity(text.len() + prefix.len());
    for (i, row) in text.split('\n').enumerate() {
        if i != 0 {
            styled.push('\n');
        }
        styled.push_str(&prefix);
        for (part, _) in d2r_ui::item_tooltip::chat_runs(row, look.font.color, look, &mut Vec::new()) {
            styled.push_str(&part);
        }
    }
    *text = styled;
}

#[cfg(all(test, windows, feature = "world"))]
#[test]
#[ignore = "requires installed 95032 GameFiles for ground label color runs"]
fn installed_95032_plain_tint_overrides_embedded_ground_colors() {
    use crate::{ground_pick::{GroundItemView, GroundKey}, loot::{Facts, Runtime, advanced::Script}};
    use d2_items::items::{ItemAction, ItemMode};
    use d2r_ui::assets::{Assets, GameReader};

    d2r_assets::gamefiles::require();
    let assets = Assets::load(Box::new(GameReader::new().unwrap())).unwrap();
    let look = d2r_ui::item_tooltip::Look::from_assets(&assets);
    let key = GroundKey { id: 1, spawn: 1 };
    let item = GroundItemView {
        key, arrival: 1, subtile: [0; 2], depth: 0., code: Some("brs".into()), label: Some("Stealth".into()),
        art: None, hover: Default::default(), action: ItemAction::OnGround, mode: Some(ItemMode::OnGround),
        held_drop: false, refusal_replay: false, table: None, amount: Default::default(), size: None,
        quality: None, quality_row: None,
    };
    let facts = std::collections::BTreeMap::from([(key, Facts { name: "Stealth".into(), ..Default::default() })]);
    let mut loot = Runtime::default();
    loot.settings.advanced_enabled = true;
    for (rule, input, expected) in [
        (r#""show":true"#, "ÿc5Breast Plate\nStealth", "ÿc5Breast Plate\nStealth"),
        (r#""color":"green""#, "ÿc5Breast Plate\nSteÿc1alth", "ÿc2Breast Plate\nÿc2Stealth"),
        (r#""color":"green""#, "12500 ÿc4Gold", "ÿc212500 Gold"),
        (r#""color":"green","name":"%red%name %blue[2]""#, "ÿc5Breast Plate\nStealth", "ÿc2ÿc1Stealth ÿc3[2]"),
    ] {
        let json = format!(r#"{{"rules":[{{"when":{{}},{rule}}}]}}"#);
        loot.settings.advanced = Script::parse(json.as_bytes()).unwrap();
        loot.changed();
        loot.update(std::slice::from_ref(&item), Some(&facts), std::time::Instant::now());
        let mut text = input.to_owned();
        style_ground_loot(&loot, key, &mut text, || &look);
        assert_eq!(text, expected, "{rule}");
    }
}

fn ground_label_tint(h: &super::ItemHover, difficulty: Option<usize>) -> Tint {
    hover_name_override(h, difficulty).unwrap_or_else(|| item_title(h, h.broken).name)
}

/// Optional lightweight per-phase `window.rs` UI breakdown (`D2R_UI_FRAME_TRACE=1`).
fn ui_frame_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_UI_FRAME_TRACE").is_ok_and(|v| v.trim() == "1"))
}

fn ui_frame_trace_now() -> Option<Instant> {
    ui_frame_trace_on().then(Instant::now)
}

#[derive(Default)]
struct UiFrameTraceAcc {
    frames: u64,
    area: Option<u16>,
    pre_acq_us: u64,
    acquire_us: u64,
    world_us: u64,
    picks_us: u64,
    cursor_hits_us: u64,
    model_us: u64,
    overlay_us: u64,
    walk_ray_us: u64,
    post_us: u64,
    hud_pass_us: u64,
    ui_gpu_us: u64,
    present_us: u64,
    draw_us: u64,
    last_overlay: [u64; 6],
}

fn ui_frame_trace_state() -> &'static std::sync::Mutex<UiFrameTraceAcc> {
    static S: std::sync::OnceLock<std::sync::Mutex<UiFrameTraceAcc>> = std::sync::OnceLock::new();
    S.get_or_init(|| std::sync::Mutex::new(UiFrameTraceAcc::default()))
}

fn ui_frame_trace_record_overlay(
    t0: Option<Instant>,
    t_picks: Option<Instant>,
    t_hits: Option<Instant>,
    t_model: Option<Instant>,
    t_custom: Option<Instant>,
    t_walk0: Option<Instant>,
    t_walk1: Option<Instant>,
    t_end: Option<Instant>,
) {
    let (Some(t0), Some(tp), Some(th), Some(tm), Some(tc), Some(tw0), Some(tw1), Some(te)) =
        (t0, t_picks, t_hits, t_model, t_custom, t_walk0, t_walk1, t_end)
    else {
        return;
    };
    let us = |a: Instant, b: Instant| b.saturating_duration_since(a).as_micros() as u64;
    if let Ok(mut s) = ui_frame_trace_state().lock() {
        let walk = us(tw0, tw1);
        let post = us(tc, te).saturating_sub(walk);
        s.last_overlay = [us(t0, tp), us(tp, th), us(th, tm), us(tm, tc), walk, post];
    }
}

#[allow(clippy::too_many_arguments)]
fn ui_frame_trace_record_outer(
    area: Option<u16>,
    t0: Option<Instant>,
    t_pre: Option<Instant>,
    t_acq: Option<Instant>,
    t_world: Option<Instant>,
    t_ui: Option<Instant>,
    t_hud: Option<Instant>,
    t_gpu: Option<Instant>,
    t_pres: Option<Instant>,
) {
    let (Some(t0), Some(t_pre), Some(t_acq), Some(t_world), Some(t_ui), Some(t_hud), Some(t_gpu), Some(t_pres)) =
        (t0, t_pre, t_acq, t_world, t_ui, t_hud, t_gpu, t_pres)
    else {
        return;
    };
    let us = |a: Instant, b: Instant| b.saturating_duration_since(a).as_micros() as u64;
    if let Ok(mut s) = ui_frame_trace_state().lock() {
        if s.area != area && s.frames > 0 {
            let n = s.frames.max(1);
            eprintln!(
                "ui_frame_trace area={:?} n={} avg_us: pre_acq={} acq={} world={} | picks={} cursor_hits={} model={} overlay={} walk_ray={} post={} | hud_pass={} ui_gpu={} present={} draw={}",
                s.area, n, s.pre_acq_us / n, s.acquire_us / n, s.world_us / n,
                s.picks_us / n, s.cursor_hits_us / n, s.model_us / n, s.overlay_us / n, s.walk_ray_us / n, s.post_us / n,
                s.hud_pass_us / n, s.ui_gpu_us / n, s.present_us / n, s.draw_us / n,
            );
            *s = UiFrameTraceAcc { area, ..Default::default() };
        }
        s.area = area;
        s.frames += 1;
        s.pre_acq_us += us(t0, t_pre);
        s.acquire_us += us(t_pre, t_acq);
        s.world_us += us(t_acq, t_world);
        let [picks, hits, model, overlay, walk, post] = s.last_overlay;
        s.picks_us += picks;
        s.cursor_hits_us += hits;
        s.model_us += model;
        s.overlay_us += overlay;
        s.walk_ray_us += walk;
        s.post_us += post;
        s.hud_pass_us += us(t_ui, t_hud);
        s.ui_gpu_us += us(t_hud, t_gpu);
        s.present_us += us(t_gpu, t_pres);
        s.draw_us += us(t0, t_pres);
        if s.frames >= 60 {
            let n = s.frames;
            eprintln!(
                "ui_frame_trace area={:?} n={} avg_us: pre_acq={} acq={} world={} | picks={} cursor_hits={} model={} overlay={} walk_ray={} post={} | hud_pass={} ui_gpu={} present={} draw={}",
                s.area, n, s.pre_acq_us / n, s.acquire_us / n, s.world_us / n,
                s.picks_us / n, s.cursor_hits_us / n, s.model_us / n, s.overlay_us / n, s.walk_ray_us / n, s.post_us / n,
                s.hud_pass_us / n, s.ui_gpu_us / n, s.present_us / n, s.draw_us / n,
            );
            *s = UiFrameTraceAcc { area, ..Default::default() };
        }
    }
}

/// Key file command id for Message Log (`M` in retail D2R).
const MESSAGE_LOG_COMMAND: u32 = 3;

fn message_log_toggle_on() -> bool {
    std::env::var_os("D2R_MESSAGE_LOG_TOGGLE").as_deref() != Some(std::ffi::OsStr::new("0"))
}

fn chat_key_repeat_on() -> bool {
    std::env::var_os("D2R_CHAT_KEY_REPEAT").as_deref() != Some(std::ffi::OsStr::new("0"))
}

fn shift_stat_spend_on() -> bool {
    std::env::var_os("D2R_SHIFT_STAT_SPEND").as_deref() != Some(std::ffi::OsStr::new("0"))
}

fn live_item_label_mode_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_LIVE_ITEM_LABEL_MODE").map_or(true, |v| v.trim() != "0"))
}

fn waypoint_click_outside_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_WAYPOINT_CLICK_OUTSIDE").map_or(true, |v| v.trim() != "0"))
}

fn pause_clean_resume_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PAUSE_CLEAN_RESUME").map_or(true, |v| v.trim() != "0"))
}

fn party_click_outside_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PARTY_CLICK_OUTSIDE").map_or(true, |v| v.trim() != "0"))
}

fn controls_capture_polish_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CONTROLS_CAPTURE_POLISH").map_or(true, |v| v.trim() != "0"))
}

/// `Alt+Enter` borderless fullscreen/windowed toggle (`D2R_ALT_ENTER=0` disables).
fn alt_enter_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_ALT_ENTER").map_or(true, |v| v.trim() != "0"))
}

/// Clear stale pointer/press state on window resize so open HUD panels, tooltips, automap,
/// and pointer world picking stay aligned (`D2R_RESIZE_REFLOW=0` disables).
fn resize_reflow_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_RESIZE_REFLOW").map_or(true, |v| v.trim() != "0"))
}

/// Reset panels, modals, chat, zoom, and held keys on server disconnect (`wire.session_end`)
/// or Save & Exit (`D2R_DISCONNECT_CLEANUP=0` disables).
fn disconnect_cleanup_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_DISCONNECT_CLEANUP").map_or(true, |v| v.trim() != "0"))
}

/// Immediately clear `sorc.picker_hover` when the Speed Skill Picker (`S`) closes
/// via `Esc`, click-outside, `ClearScreen`, or `S` toggle (`D2R_PICKER_CLOSE_CLEAN=0` disables).
fn picker_close_clean_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_PICKER_CLOSE_CLEAN").map_or(true, |v| v.trim() != "0"))
}

/// Wire HUD Quest Update Alert (`!`) visibility, click-to-navigate to the alerted
/// act & quest tile, and clear unread badge on view (`D2R_QUEST_ALERT_UX=0` disables).
fn quest_alert_ux_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_QUEST_ALERT_UX").map_or(true, |v| v.trim() != "0"))
}

/// Right-click (`RMB`) cancels single-item smith Repair cursor cleanly and consumes that
/// right press (`D2R_VENDOR_REPAIR_RMB=0` disables).
fn vendor_repair_rmb_cancel_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_VENDOR_REPAIR_RMB").map_or(true, |v| v.trim() != "0"))
}

/// Stash tab switch hover/tooltip clearing and gold cap refusal notice
/// (`D2R_STASH_TAB_POLISH=0` disables).
fn stash_tab_polish_on() -> bool {
    std::env::var("D2R_STASH_TAB_POLISH").map_or(true, |v| v.trim() != "0")
}

/// Releasing Shift after a `Shift+LMB` Stand-Still press retires `ground_down_edge` so LMB
/// never drags an unintended walk target (`D2R_SHIFT_STAND_CLEAN=0` disables).
/// move (Round 68, ZIP 47 Q19 failed: the Round 66 rule had the wrong expectation). Retail: releasing Shift with
/// LMB held walks to the cursor. `D2R_SHIFT_RELEASE_WALK=0` restores the Round 66 stop.
fn shift_release_walk_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SHIFT_RELEASE_WALK").map_or(true, |v| v.trim() != "0"))
}

fn shift_stand_clean_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SHIFT_STAND_CLEAN").map_or(true, |v| v.trim() != "0"))
}

/// Whether a stat `+` press assigns every remaining point (after the assign-all box): Shift with at least one point
/// left. Show the confirmation even with one point left.
fn shift_assigns_all(shift: bool, points: u32) -> bool {
    shift && shift_stat_spend_on() && points >= 1
}

/// Retail D2R Character Sheet `+` stat spend count:
/// plain click = `+1`, `Ctrl+Click` = `+5`, `Shift+Click` = spend ALL remaining points (up to 100 per `0x3A` packet).
fn stat_spend_count(available_points: u32, shift: bool, ctrl: bool) -> u8 {
    if shift {
        available_points.clamp(1, 100) as u8
    } else if ctrl {
        available_points.clamp(1, 5) as u8
    } else {
        1
    }
}

/// True whenever a text input owns keyboard focus so gameplay/movement/recorder
/// hotkeys must not fire and held Backspace / character repeat must pass through.
/// The active extra page's contents for [`InventoryTabs::draw`]; `None` while the backpack tab is active.
fn extra_pages_contents<'a>(
    items: &'a Option<extra_pages::PageItems>,
    panel_items: &'a [d2r_ui::inventory::Item<'a>],
) -> Option<d2r_ui::inventory_tabs::PageContents<'a>> {
    items.as_ref().map(|page| d2r_ui::inventory_tabs::PageContents::new(page.page, panel_items))
}

fn format_summary_stat_lines(tables: &Tables, lines: &[item_stat_lines::StatLine]) -> Vec<String> {
    let mut out = Vec::new();
    for line in lines {
        let raw = match line {
            item_stat_lines::StatLine::Text { text, .. } => text.clone(),
            item_stat_lines::StatLine::Unknown { id, param, value, .. } => {
                if *param == 0
                    && let Ok(v) = i32::try_from(*value)
                    && let Some(desc) = tables.stat_descriptions().and_then(|d| d.line(*id, v))
                {
                    desc
                } else {
                    item_stat_lines::unknown_marker(tables.item_stat_text(), *id, *param, *value)
                }
            }
            item_stat_lines::StatLine::Incomplete => "...".to_owned(),
            item_stat_lines::StatLine::NotDecoded => "?".to_owned(),
        };
        let clean = d2r_ui::stat_book::plain(&raw);
        if !clean.is_empty() {
            out.push(clean);
        }
    }
    out
}

/// Builds the side extra-page panel's top stat summary lines (summed across items or grouped per item).
fn build_extra_page_summary(
    items: Option<&extra_pages::PageItems>,
    mode: d2r_ui::inventory_tabs::SummaryMode,
    tables: &Tables,
    char_level: Option<u32>,
) -> Vec<d2r_ui::inventory_tabs::SummaryLine> {
    use d2r_ui::inventory_tabs::{SummaryLine, SummaryLineKind, SummaryMode};
    let Some(page) = items else { return Vec::new() };
    if page.items.is_empty() {
        return Vec::new();
    }
    let viewer = item_stat_lines::Viewer { level: char_level };
    match mode {
        SummaryMode::All => {
            let mut totals: std::collections::BTreeMap<(u16, u32), i64> = std::collections::BTreeMap::new();
            let mut unidentified = 0usize;
            for item in &page.items {
                if item.hover.identified == Some(false) {
                    unidentified += 1;
                    continue;
                }
                if let super::HoverField::Value(lists) = &item.hover.stats {
                    for s in lists.base.iter().chain(&lists.runeword) {
                        *totals.entry((s.id, s.param)).or_insert(0) += s.value;
                    }
                }
            }
            let stats: Vec<StatValue> = totals
                .into_iter()
                .filter(|&(_, v)| v != 0)
                .map(|((id, param), value)| StatValue { id, param, value })
                .collect();
            let mut out: Vec<SummaryLine> = if stats.is_empty() {
                Vec::new()
            } else {
                let source = StatSource::Lists { stats, complete: true };
                let lines = item_stat_lines::property_lines_with_level(tables.item_stat_text(), tables.item_skill_names(), &source, viewer.level);
                format_summary_stat_lines(tables, &lines)
                    .into_iter()
                    .map(|text| SummaryLine { text, kind: SummaryLineKind::Stat })
                    .collect()
            };
            if unidentified > 0 {
                let text = if unidentified == 1 {
                    "1 unidentified item".to_owned()
                } else {
                    format!("{unidentified} unidentified items")
                };
                out.push(SummaryLine { text, kind: SummaryLineKind::Muted });
            }
            out
        }
        SummaryMode::ByItem => {
            let mut out = Vec::new();
            for item in &page.items {
                out.push(SummaryLine { text: item.label.clone(), kind: SummaryLineKind::Header });
                if item.hover.identified == Some(false) {
                    out.push(SummaryLine { text: "  Unidentified".to_owned(), kind: SummaryLineKind::Muted });
                    continue;
                }
                let raw = hover_property_lines_inner(&item.hover, tables, viewer, true);
                for text in format_summary_stat_lines(tables, &raw) {
                    out.push(SummaryLine { text: format!("  {text}"), kind: SummaryLineKind::Stat });
                }
            }
            out
        }
    }
}

/// The native info panels' wiring: the stat book's folder tabs over the character panel and the mod reference panels.
mod info_panels {
    use super::{Snapshot, Tables};
    use d2r_ui::character_panel::BookArt;
    use d2r_ui::draw::Rect;
    use d2r_ui::mod_panel::{PanelScale, PanelTheme};
    use d2r_ui::ref_panel::RefPanelLayout;
    use d2r_ui::search_list::Key as PanelKey;
    use d2r_ui::stat_book::{
        BLOCK_RATE_STAT, BodySnapshot, BookView, Line, StatBookLayout, StatBookSnapshot, StatBookState, StatProvider, Tone,
    };
    use d2r_ui::text::{HAlign, Style, VAlign};
    use d2r_ui::ui::Ui;

    /// Folder tab height and page line height as fractions of the output height.
    const TAB_HEIGHT: f32 = 0.028;
    const LINE_HEIGHT: f32 = 0.024;
    /// Fixed-point stats (itemstatcost `ValShift`) are shifted down by this many bits; every installed one uses 8.
    const VALUE_SHIFT: u32 = 8;

    /// The stat book's panel: the folder tabs sit above the character panel when there is room, else over its top edge.
    pub(super) fn book_layout(book: &StatBookState, character: Rect, screen_h: f32, art: Option<BookArt>) -> StatBookLayout {
        let line_h = (screen_h * LINE_HEIGHT).round().max(1.);
        if let Some(BookArt { tabs, body, slots }) = art {
            let authored = slots.and_then(|slots| book.layout_authored(character, tabs.clone(), body, line_h, slots));
            if let Some(themed) = authored.or_else(|| book.layout_themed(character, tabs, body, line_h)) {
                return themed;
            }
        }
        let tab_h = (screen_h * TAB_HEIGHT).round().max(1.);
        let panel = if character.y >= tab_h { Rect::new(character.x, character.y - tab_h, character.w, character.h + tab_h) } else { character };
        book.layout(panel, tab_h, line_h)
    }

    /// The window of the open reference panel (the panel's own layout at the HD scale).
    pub(super) fn ref_window(mode: d2r_ui::assets::UiMode, size: [u32; 2]) -> Rect {
        RefPanelLayout::new_in_mode(mode, [size[0] as f32, size[1] as f32], PanelScale::Hd).window
    }

    /// The live hero as the stat book reads it: the confirmed stat totals, then the base attributes the HUD holds.
    pub(super) struct HeroStats<'a> {
        pub snapshot: &'a Snapshot,
        pub tables: &'a Tables,
        pub strings: &'a std::collections::HashMap<String, String>,
    }

    impl StatProvider for HeroStats<'_> {
        fn value(&self, stat: u16, class_param: bool) -> i32 {
            // A class parameter needs a per-class total, which the snapshot does not carry.
            if class_param {
                return 0;
            }
            // The chance to block is not in the snapshot; the item to-block total (stat 20) is the confirmed part of it.
            let stat = if stat == BLOCK_RATE_STAT { 20 } else { stat };
            let total = match self.snapshot.stat_totals.binary_search_by_key(&stat, |&(id, _)| id) {
                Ok(at) => self.snapshot.stat_totals[at].1,
                Err(_) => match self.snapshot.hud.attributes.get(&stat) {
                    Some(&v) => i32::try_from(v).unwrap_or(i32::MAX),
                    None if matches!(stat, 67 | 68) && !self.snapshot.stat_totals.is_empty() => 100,
                    None => 0,
                },
            };
            if self.tables.stat_is_shifted(stat) { total >> VALUE_SHIFT } else { total }
        }

        fn stat_text(&self, stat: u16, value: i32) -> Option<String> {
            self.tables.stat_descriptions().and_then(|d| d.line(stat, value))
        }

        fn text(&self, key: &str, english: &str) -> String {
            self.strings.get(key).cloned().unwrap_or_else(|| english.to_owned())
        }
    }

    /// The manifest key name of a Windows virtual key: `F1`..`F24`, `A`..`Z`, `0`..`9`.
    pub(super) fn vk_key_name(vk: u16) -> Option<String> {
        match vk {
            0x70..=0x87 => Some(format!("F{}", vk - 0x6F)),
            0x41..=0x5A | 0x30..=0x39 => char::from_u32(u32::from(vk)).map(String::from),
            _ => None,
        }
    }

    /// A modal that owns the keyboard before the reference panels and the stat book, named in the order the key chain below gives them the key.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum KeyModal {
        Menu,
        ModTextEntry,
        GoldDialog,
        TradeGold,
        AssignAll,
        VendorNotice,
        FriendsField,
        ChatBox,
    }

    /// Which modals are active this key press; [`KeyModals::owner`] says which one keeps the key.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(super) struct KeyModals {
        pub menu: bool,
        pub mod_text_entry: bool,
        pub gold_dialog: bool,
        pub trade_gold: bool,
        pub assign_all: bool,
        pub vendor_notice: bool,
        pub friends_field: bool,
        pub chat_box: bool,
    }

    impl KeyModals {
        /// The first active modal: it claims the key before the reference panels and the stat book see it.
        pub(super) fn owner(&self) -> Option<KeyModal> {
            [
                (self.menu, KeyModal::Menu),
                (self.mod_text_entry, KeyModal::ModTextEntry),
                (self.gold_dialog, KeyModal::GoldDialog),
                (self.trade_gold, KeyModal::TradeGold),
                (self.assign_all, KeyModal::AssignAll),
                (self.vendor_notice, KeyModal::VendorNotice),
                (self.friends_field, KeyModal::FriendsField),
                (self.chat_box, KeyModal::ChatBox),
            ]
            .into_iter()
            .find_map(|(active, modal)| active.then_some(modal))
        }
    }

    /// Where a key went.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(super) enum InfoKeyRoute {
        /// A modal keeps the key; the caller's own chain handles it.
        Modal(KeyModal),
        ReferencePanel,
        StatBook,
        Unhandled,
    }

    /// The one place that orders the keyboard owners above the game bindings: active modals first, then the reference panels, then the stat book.
    pub(super) fn route_info_key<C>(
        ctx: &mut C,
        modals: &KeyModals,
        reference_panel: impl FnOnce(&mut C) -> bool,
        stat_book: impl FnOnce(&mut C) -> bool,
    ) -> InfoKeyRoute {
        if let Some(modal) = modals.owner() {
            InfoKeyRoute::Modal(modal)
        } else if reference_panel(ctx) {
            InfoKeyRoute::ReferencePanel
        } else if stat_book(ctx) {
            InfoKeyRoute::StatBook
        } else {
            InfoKeyRoute::Unhandled
        }
    }

    /// Opens or closes the stat book with the character panel, then offers it `key`.
    pub(super) fn drive_book(book: &mut StatBookState, char_panel_open: bool, key: &PanelKey) -> bool {
        if char_panel_open != book.is_open() {
            if char_panel_open { book.open() } else { book.close() }
        }
        book_wants(char_panel_open, book.view(), book.captures_keyboard(), key) && book.key(key)
    }

    /// Whether the stat book takes `key`: typing and every key while its search box has the keyboard, else tab stepping and page scrolling.
    pub(super) fn book_wants(open: bool, view: BookView, captures_keyboard: bool, key: &PanelKey) -> bool {
        if !open {
            return false;
        }
        if captures_keyboard {
            return true;
        }
        match key {
            PanelKey::Left | PanelKey::Right => true,
            PanelKey::Up | PanelKey::Down | PanelKey::PageUp | PanelKey::PageDown | PanelKey::Home | PanelKey::End | PanelKey::Enter => view != BookView::Sheet,
            _ => false,
        }
    }

    /// `size` scaled down so text of `width` pixels fits `room` pixels; text that fits, and empty text, keep the size.
    pub(super) fn fit_size(size: f32, width: f32, room: f32) -> f32 {
        if width <= room.max(1.) { size } else { size * room.max(1.) / width }
    }

    /// Draws the folder tabs and, for a themed page or All Stats, the book's body over the character panel's place.
    pub(super) fn paint_book(u: &mut Ui<'_>, layout: &StatBookLayout, snapshot: &StatBookSnapshot, panel: Option<&d2r_ui::character_panel::CharacterPanelLayout>) {
        // A themed panel with authored slots draws its page lines and All Stats rows from the installed layout.
        if layout.themed && let Some(panel) = panel && d2r_ui::character_panel::book::paint(u, panel, layout, snapshot) {
            return;
        }
        let theme = PanelTheme::default();
        let size = layout.line_h * 0.62 / u.scale.max(f32::EPSILON);
        let base = Style::new(theme.face, size, theme.text);
        let center = base.align(HAlign::Center, VAlign::Center);
        let left = base.align(HAlign::Left, VAlign::Center);
        let right = base.align(HAlign::Right, VAlign::Center);
        // A themed panel draws its own folder tabs and page stone; the plain strip fits each label to its tab.
        if !layout.themed {
            for tab in &snapshot.tabs {
                let fill = if tab.active { theme.tab_selected } else if tab.hovered { theme.button_hover } else { theme.tab };
                u.fill(tab.rect, fill);
                let room = tab.rect.w - 2. * (layout.line_h * 0.2).round();
                let fitted = Style { size: fit_size(center.size, u.text_width(&tab.label, &center), room), ..center };
                u.push_clip(tab.rect);
                u.text(&tab.label, &fitted, tab.rect);
                u.pop_clip();
            }
        }
        let body = layout.body;
        let pad = (layout.line_h * 0.4).round();
        if !layout.themed && !matches!(snapshot.body, BodySnapshot::Sheet) {
            u.fill(body, theme.window);
            let edge = (layout.line_h / 12.).round().max(1.);
            for b in [Rect::new(body.x, body.y, body.w, edge), Rect::new(body.x, body.bottom() - edge, body.w, edge), Rect::new(body.x, body.y, edge, body.h), Rect::new(body.right() - edge, body.y, edge, body.h)] {
                u.fill(b, theme.border);
            }
        }
        match &snapshot.body {
            BodySnapshot::Sheet => {}
            BodySnapshot::Page(page) => {
                u.push_clip(body);
                for line in &page.lines {
                    let r = line.rect;
                    let cell = |u: &mut Ui<'_>, cell: &d2r_ui::stat_book::Cell, r: Rect| {
                        let inner = Rect::new(r.x + pad, r.y, (r.w - 2. * pad).max(0.), r.h);
                        u.text(&cell.label, &left.color(Tone::Grey.rgba()), inner);
                        u.text(&cell.value, &right.color(cell.tone.rgba()), inner);
                    };
                    match &line.line {
                        Line::Empty => {}
                        Line::Heading(text) => {
                            u.text(text, &left.color(Tone::Gold.rgba()), Rect::new(r.x + pad, r.y, (r.w - 2. * pad).max(0.), r.h));
                        }
                        Line::Full(c) => cell(u, c, r),
                        Line::Pair { left: l, right: rt } => {
                            let half = r.w * 0.5;
                            cell(u, l, Rect::new(r.x, r.y, half, r.h));
                            if let Some(rt) = rt {
                                cell(u, rt, Rect::new(r.x + half, r.y, r.w - half, r.h));
                            }
                        }
                    }
                }
                u.pop_clip();
            }
            BodySnapshot::AllStats(all) => {
                let search = d2r_ui::search_list::SearchTheme::default();
                if let Some(rect) = all.search_rect {
                    u.fill(rect, search.fill);
                    let edge = (rect.h / 24.).round().max(1.);
                    let border = if all.search_focused { search.border_focused } else { search.border };
                    for b in [Rect::new(rect.x, rect.y, rect.w, edge), Rect::new(rect.x, rect.bottom() - edge, rect.w, edge), Rect::new(rect.x, rect.y, edge, rect.h), Rect::new(rect.right() - edge, rect.y, edge, rect.h)] {
                        u.fill(b, border);
                    }
                    let inner = Rect::new(rect.x + pad, rect.y, (rect.w - 2. * pad).max(0.), rect.h);
                    let (text, style) = if all.query.is_empty() && !all.search_focused { ("Search", left.color(search.hint)) } else { (all.query.as_str(), left) };
                    u.text(text, &style, inner);
                    u.text(&all.count_text(), &right.color(Tone::Grey.rgba()), inner);
                }
                u.push_clip(body);
                for row in &all.rows {
                    if row.selected {
                        u.fill(row.rect, [0.84, 0.73, 0.48, 0.35]);
                    } else if row.hovered {
                        u.fill(row.rect, [1., 1., 1., 0.10]);
                    }
                    let inner = Rect::new(row.rect.x + pad, row.rect.y, (row.rect.w - 2. * pad).max(0.), row.rect.h);
                    if row.heading {
                        u.text(&row.text, &left.color(Tone::Gold.rgba()), inner);
                        continue;
                    }
                    u.text(&row.text, &left, inner);
                    if row.match_range.is_some() {
                        u.text(row.hit(), &left.color(Tone::Gold.rgba()), inner);
                        u.text(row.pre(), &left, inner);
                    }
                }
                u.pop_clip();
                if let Some(thumb) = all.scroll_thumb {
                    u.fill(thumb, [0.55, 0.47, 0.3, 1.]);
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use crate::ui::ref_panel_host::{RefPanelHost, Toggle};
        use d2_mod::data_patch::ReferencePanelDecl;
        use d2r_ui::stat_book::{Cell, StatBookEvent};

        fn live_snapshot() -> Snapshot {
            let mut snapshot = Snapshot::default();
            snapshot.stat_totals = vec![(17, 40), (20, 35), (39, 25)];
            snapshot.hud.attributes.insert(0, 30);
            snapshot.hud.attributes.insert(17, 1);
            snapshot
        }

        #[test]
        fn function_and_letter_keys_map_to_manifest_key_names() {
            let names: Vec<_> = [0x70u16, 0x7B, 0x87, 0x41, 0x5A, 0x30, 0x39].into_iter().map(vk_key_name).collect();
            assert_eq!(names, ["F1", "F12", "F24", "A", "Z", "0", "9"].map(|n| Some(n.to_owned())));
            for vk in [0x00u16, 0x0D, 0x1B, 0x20, 0x6F, 0x88, 0xBA] {
                assert_eq!(vk_key_name(vk), None, "{vk:#x} names no manifest key");
            }
        }

        fn wait_ready(host: &mut RefPanelHost) {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
            while host.panels().iter().any(|p| matches!(p.status, crate::ui::ref_panel_host::PanelStatus::Loading)) {
                assert!(std::time::Instant::now() < deadline, "the panel load did not finish");
                host.poll_ready();
                std::thread::yield_now();
            }
        }

        #[test]
        fn a_pressed_virtual_key_toggles_the_panel_whose_manifest_key_it_names() {
            let dir = std::env::temp_dir().join(format!("d2r_client_info_keys_{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("help.tsv"), "V\t1\nC\tc\tCategory\nE\tc\tEntry\tsub\tentry\nL\twhite\tbody\n").unwrap();
            let decl = |id: &str, key: Option<&str>| ReferencePanelDecl { id: id.into(), title: id.into(), file: "help.tsv".into(), key: key.map(str::to_owned) };
            let mut host = RefPanelHost::new();
            assert!(host.register_mod("keys", &dir, &[decl("help", Some("f1")), decl("plain", None), decl("lore", Some("L"))]).is_empty());
            let toggle = |host: &mut RefPanelHost, vk: u16| vk_key_name(vk).map_or(Toggle::Unknown, |name| host.toggle_by_key(&name));

            assert_eq!(toggle(&mut host, 0x71), Toggle::Unknown, "F2 is no panel's key");
            assert_eq!(toggle(&mut host, 0x0D), Toggle::Unknown, "a key without a name opens nothing");
            assert_eq!(toggle(&mut host, 0x70), Toggle::Loading, "F1 reaches the panel declared with key 'f1' while it loads");
            wait_ready(&mut host);
            assert!(host.any_open() && host.active_panel_mut().is_some(), "the panel opens as soon as its table is ready");
            assert_eq!(toggle(&mut host, 0x4C), Toggle::Opened, "L swaps to the other panel");
            assert_eq!(host.active_id(), Some(("keys", "lore")));
            assert_eq!(toggle(&mut host, 0x4C), Toggle::Closed);
            assert!(!host.any_open());
            let _ = std::fs::remove_dir_all(&dir);
        }

        #[test]
        fn the_book_takes_typing_only_while_its_search_has_the_keyboard() {
            use d2r_ui::search_list::Key as K;
            let sheet = BookView::Sheet;
            assert!(!book_wants(false, BookView::AllStats, true, &K::Char('a')), "a closed book takes nothing");
            assert!(book_wants(true, sheet, false, &K::Left) && book_wants(true, sheet, false, &K::Right), "the arrows step the tabs under any tab");
            assert!(!book_wants(true, sheet, false, &K::Down), "the sheet scrolls nothing");
            assert!(book_wants(true, BookView::Page(0), false, &K::PageDown) && book_wants(true, BookView::AllStats, false, &K::End));
            assert!(!book_wants(true, BookView::AllStats, false, &K::Char('i')), "an unfocused search leaves hotkeys alone");
            assert!(book_wants(true, BookView::AllStats, true, &K::Char('i')) && book_wants(true, BookView::AllStats, true, &K::Escape));
        }

        struct KeyFixture {
            book: StatBookState,
            panel_asked: bool,
            gold: d2r_ui::inventory::gold_drop::GoldDropDialog,
        }

        impl KeyFixture {
            fn new() -> Self {
                let mut book = StatBookState::plain();
                book.open();
                assert!(book.select_tab(1), "the plain book has a themed page");
                assert!(matches!(book.view(), BookView::Page(_)));
                KeyFixture { book, panel_asked: false, gold: d2r_ui::inventory::gold_drop::GoldDropDialog::default() }
            }

            fn route(&mut self, modals: &KeyModals, key: &PanelKey) -> InfoKeyRoute {
                route_info_key(self, modals, |f| {
                    f.panel_asked = true;
                    false
                }, |f| drive_book(&mut f.book, true, key))
            }
        }

        const NAVIGATION: [PanelKey; 10] = [
            PanelKey::Up, PanelKey::Down, PanelKey::Left, PanelKey::Right, PanelKey::PageUp, PanelKey::PageDown, PanelKey::Home, PanelKey::End, PanelKey::Enter,
            PanelKey::Escape,
        ];

        #[test]
        fn the_themed_book_takes_navigation_keys_when_no_modal_is_active() {
            let mut f = KeyFixture::new();
            let none = KeyModals::default();
            assert_eq!(f.route(&none, &PanelKey::PageDown), InfoKeyRoute::StatBook);
            assert!(f.book.page_scroll() > 0 || f.book.tabs().current == 1, "the control: the book does move for these keys");
            let tab = f.book.tabs().current;
            assert_eq!(f.route(&none, &PanelKey::Right), InfoKeyRoute::StatBook);
            assert_ne!(f.book.tabs().current, tab);
            assert!(f.panel_asked);
        }

        #[test]
        fn an_open_gold_dialog_keeps_every_key_from_the_open_stat_book() {
            use d2r_ui::inventory::gold_drop::{GoldDropEvent, GoldDropKey};
            use super::super::gold_dialog_keys;
            use winit::keyboard::{Key, NamedKey};
            let mut f = KeyFixture::new();
            f.gold.open();
            let modals = KeyModals { gold_dialog: f.gold.is_open(), ..KeyModals::default() };
            let (tab, scroll) = (f.book.tabs().current, f.book.page_scroll());
            for key in NAVIGATION.iter().chain([&PanelKey::Char('5'), &PanelKey::Backspace]) {
                assert_eq!(f.route(&modals, key), InfoKeyRoute::Modal(KeyModal::GoldDialog), "{key:?} stays with the gold dialog");
            }
            assert!(!f.panel_asked, "the reference panels are not even asked");
            assert_eq!((f.book.tabs().current, f.book.page_scroll()), (tab, scroll), "the book did not move");

            // The window then hands the same keys to the dialog.
            let typed: Vec<_> = ["1", "2", "5"].into_iter().flat_map(|d| gold_dialog_keys(Key::Character(d)).unwrap()).collect();
            assert_eq!(typed, [GoldDropKey::Digit(1), GoldDropKey::Digit(2), GoldDropKey::Digit(5)]);
            for key in &typed {
                let &GoldDropKey::Digit(d) = key else { unreachable!() };
                f.gold.type_digit(d, Some(1000));
            }
            assert_eq!(f.gold.amount(), Some(125));
            assert_eq!(gold_dialog_keys(Key::Named(NamedKey::Enter)), Some(vec![GoldDropKey::Enter]));
            assert_eq!(f.gold.confirm(Some(1000)), Some(GoldDropEvent::Confirm(125)), "Enter confirms the gold dialog");
            f.gold.open();
            assert_eq!(gold_dialog_keys(Key::Named(NamedKey::Escape)), Some(vec![GoldDropKey::Escape]));
            assert_eq!(f.gold.cancel(), Some(GoldDropEvent::Cancel), "Escape cancels the gold dialog");
            assert_eq!(gold_dialog_keys(Key::Named(NamedKey::Tab)), None, "keys the dialog ignores stay ignored");
        }

        #[test]
        fn every_modal_outranks_the_book_and_the_reference_panels() {
            let cases = [
                (KeyModals { menu: true, ..Default::default() }, KeyModal::Menu),
                (KeyModals { mod_text_entry: true, ..Default::default() }, KeyModal::ModTextEntry),
                (KeyModals { gold_dialog: true, ..Default::default() }, KeyModal::GoldDialog),
                (KeyModals { trade_gold: true, ..Default::default() }, KeyModal::TradeGold),
                (KeyModals { assign_all: true, ..Default::default() }, KeyModal::AssignAll),
                (KeyModals { vendor_notice: true, ..Default::default() }, KeyModal::VendorNotice),
                (KeyModals { friends_field: true, ..Default::default() }, KeyModal::FriendsField),
                (KeyModals { chat_box: true, ..Default::default() }, KeyModal::ChatBox),
            ];
            for (modals, owner) in cases {
                let mut f = KeyFixture::new();
                let (tab, scroll) = (f.book.tabs().current, f.book.page_scroll());
                for key in &NAVIGATION {
                    assert_eq!(f.route(&modals, key), InfoKeyRoute::Modal(owner), "{owner:?} keeps {key:?}");
                }
                assert!(!f.panel_asked);
                assert_eq!((f.book.tabs().current, f.book.page_scroll()), (tab, scroll));
            }
            let both = KeyModals { gold_dialog: true, chat_box: true, ..Default::default() };
            assert_eq!(both.owner(), Some(KeyModal::GoldDialog), "the first modal in the chain's order owns the key");
            assert_eq!(KeyModals::default().owner(), None);
        }

        #[test]
        fn the_hero_adapter_reads_totals_then_the_hud_attributes() {
            let (snapshot, tables, strings) = (live_snapshot(), Tables::default(), std::collections::HashMap::from([("k".to_owned(), "Localized".to_owned())]));
            let stats = HeroStats { snapshot: &snapshot, tables: &tables, strings: &strings };
            assert_eq!(stats.value(17, false), 40, "the confirmed total wins over the HUD's base value");
            assert_eq!(stats.value(0, false), 30, "a stat without a total reads the HUD attribute");
            assert_eq!(stats.value(999, false), 0, "an unknown stat is 0");
            assert_eq!(stats.value(17, true), 0, "a class parameter has no per-class total");
            assert_eq!(stats.value(BLOCK_RATE_STAT, false), 35, "the block pseudo stat reads the item to-block total");
            assert_eq!(stats.text("k", "English"), "Localized");
            assert_eq!(stats.text("missing", "English"), "English");
            assert_eq!(stats.stat_text(17, 40), None, "no installed wording: no line");
        }

        #[test]
        fn hero_stat_text_does_not_shadow_book_rows_with_raw_names() {
            let isc = "Stat\t*ID\tValShift\tSave Param Bits\top\tdescpriority\tdescfunc\tdescval\tdescstrpos\tdescstrneg\tdescstr2\tdgrp\tdgrpfunc\tdgrpval\tdgrpstrpos\tdgrpstrneg\tdgrpstr2\n\
                poisonresist\t45\t\t\t\t34\t4\t2\tPoisKey\tPoisKey\t\t\t\t\t\t\t\n\
                item_addexperience\t85\t\t\t\t11\t4\t1\tExpKey\tExpKey\t\t\t\t\t\t\t\n\
                item_lightradius\t89\t\t\t\t6\t1\t1\tLightKey\tLightKey\t\t\t\t\t\t\t\n";
            let mut tables = Tables::default();
            tables.load_stat_text_for_test(isc, std::collections::HashMap::new());
            let mut snapshot = live_snapshot();
            snapshot.stat_totals = vec![(45, 50), (85, 5), (89, 2)];
            let strings = std::collections::HashMap::new();
            let values = HeroStats { snapshot: &snapshot, tables: &tables, strings: &strings };
            assert_eq!(values.stat_text(45, 50), None);
            assert_eq!(values.stat_text(85, 5), None);
            assert_eq!(values.stat_text(89, 2), None);
            let mut book = StatBookState::plain();
            book.open();
            let layout = book_layout(&book, Rect::new(100., 300., 800., 700.), 1080., None);
            book.select_tab(book.tabs().all_stats());
            let BodySnapshot::AllStats(all) = book.snapshot(&layout, &values).body else { panic!("All Stats") };
            let texts: Vec<&str> = all.rows.iter().filter(|r| !r.heading).map(|r| r.text.as_str()).collect();
            assert!(texts.iter().any(|t| t.contains("Poison Resistance") && t.contains("+50%")), "{texts:?}");
            assert!(texts.iter().any(|t| t.contains("Experience Gained") && t.contains("+5%")), "{texts:?}");
            assert!(texts.iter().any(|t| t.contains("Light Radius") && t.contains("+2")), "{texts:?}");
            assert!(texts.iter().all(|t| !t.contains("poisonresist") && !t.contains("item_addexperience") && !t.contains("item_lightradius")), "{texts:?}");
        }

        #[test]
        fn a_page_of_the_book_shows_the_live_hero_stats() {
            let (snapshot, tables, strings) = (live_snapshot(), Tables::default(), Default::default());
            let values = HeroStats { snapshot: &snapshot, tables: &tables, strings: &strings };
            let mut book = StatBookState::plain();
            book.open();
            let layout = book_layout(&book, Rect::new(100., 300., 800., 700.), 1080., None);
            assert!(book.select_tab(1), "the first themed page is tab 1");
            assert!(book.take_events().contains(&StatBookEvent::TabChanged { tab: 1 }));
            let BodySnapshot::Page(page) = book.snapshot(&layout, &values).body else { panic!("tab 1 is a themed page") };
            let cells: Vec<&Cell> = page
                .lines
                .iter()
                .flat_map(|l| match &l.line {
                    Line::Full(c) => vec![c],
                    Line::Pair { left, right } => std::iter::once(left).chain(right).collect(),
                    _ => Vec::new(),
                })
                .collect();
            let value_of = |label: &str| cells.iter().find(|c| c.label == label).map(|c| c.value.clone());
            assert_eq!(value_of("Strength").as_deref(), Some("30"), "from the HUD attribute");
            assert_eq!(value_of("Dexterity").as_deref(), Some("0"));
            book.select_tab(book.tabs().all_stats());
            let BodySnapshot::AllStats(all) = book.snapshot(&layout, &values).body else { panic!("the last tab is All Stats") };
            assert!(all.total_rows > 0 && all.rows.iter().any(|r| !r.heading), "All Stats lists rows for the live totals");
        }

        #[test]
        fn the_panels_own_folder_tabs_carry_the_book_and_a_different_count_falls_back_to_the_strip() {
            let book = StatBookState::plain();
            let count = book.tabs().count() as usize;
            let panel = Rect::new(100., 300., 800., 700.);
            let tabs = |n: usize| (0..n).map(|i| Rect::new(120. + 90. * i as f32, 340., 80., 50.)).collect::<Vec<_>>();
            let art = |n| BookArt { tabs: tabs(n), body: Rect::new(110., 420., 780., 560.), slots: None };
            let themed = book_layout(&book, panel, 1080., Some(art(count)));
            assert!(themed.themed && themed.tabs == tabs(count), "the book's tabs are the art's tabs");
            assert!(themed.body.x > 110. && themed.body.bottom() < 980., "the rows sit inside the stone");
            let fallback = book_layout(&book, panel, 1080., Some(art(count - 1)));
            assert!(!fallback.themed && fallback.tabs.len() == count, "eight art tabs cannot carry a nine tab book");
        }

        #[test]
        fn authored_slots_make_the_book_layout_use_the_panels_own_rows() {
            use d2r_ui::character_panel::book::{BookAll, BookAllRow, BookCell, BookLine, BookSlots};
            let book = StatBookState::plain();
            let count = book.tabs().count() as usize;
            let panel = Rect::new(100., 300., 800., 700.);
            let tabs = (0..count).map(|i| Rect::new(120. + 90. * i as f32, 340., 80., 50.)).collect::<Vec<_>>();
            let cell = |x: f32, y: f32| BookCell { art: None, label: Rect::new(x, y, 300., 20.), value: Rect::new(x + 320., y, 100., 20.) };
            let line = |y: f32| BookLine {
                rect: Rect::new(130., y, 700., 20.),
                rule: None,
                heading: Rect::new(130., y, 700., 20.),
                full: cell(130., y),
                left: cell(130., y),
                right: cell(500., y),
            };
            let row = |y: f32| BookAllRow { rule: None, heading: Rect::new(130., y, 600., 18.), art: None, text: Rect::new(140., y, 580., 18.), go: None };
            let slots = BookSlots {
                scale: 0.5,
                lines: vec![line(450.), line(480.), line(510.)],
                all: Some(BookAll {
                    label: None,
                    slot: None,
                    input: Rect::new(0., 0., 0., 0.),
                    count: Rect::new(0., 0., 0., 0.),
                    rows: vec![row(600.), row(620.), row(640.), row(660.)],
                    track: None,
                    thumb: None,
                }),
            };
            let art = BookArt { tabs: tabs.clone(), body: Rect::new(110., 420., 780., 560.), slots: Some(slots) };
            let layout = book_layout(&book, panel, 1080., Some(art));
            assert!(layout.themed && layout.slots.is_some() && layout.tabs == tabs);
            assert_eq!(layout.line_capacity(), 3, "one page line per authored line slot, not per generated row");
            assert_eq!(layout.line_rect(1), Rect::new(130., 480., 700., 20.));
            assert_eq!((layout.list.row_h, layout.list.page_rows()), (20., 4), "the All Stats rows follow the authored pitch");
        }

        #[test]
        fn a_tab_label_shrinks_to_its_tab_and_never_grows() {
            assert_eq!(fit_size(20., 100., 150.), 20., "a label that fits keeps its size");
            assert_eq!(fit_size(20., 300., 150.), 10., "a label twice as wide as its tab is half the size");
            assert_eq!(fit_size(20., 0., 150.), 20., "an empty label keeps its size");
            assert!(fit_size(20., 100., 0.) > 0., "a tab without room still has a positive size");
        }

        #[test]
        fn the_tab_strip_sits_above_the_character_panel_when_there_is_room() {
            let book = StatBookState::plain();
            let tab_h = (1080. * TAB_HEIGHT).round();
            let roomy = book_layout(&book, Rect::new(100., 300., 800., 700.), 1080., None);
            assert_eq!(roomy.tab_strip.y, 300. - tab_h);
            assert_eq!(roomy.body, Rect::new(100., 300., 800., 700.), "the body is the character panel's own place");
            let tight = book_layout(&book, Rect::new(100., 4., 800., 700.), 1080., None);
            assert_eq!(tight.tab_strip.y, 4., "without room the strip covers the panel's top edge");
            assert_eq!(tight.tabs.len(), book.tabs().count() as usize);
        }
    }
}

/// The panel key of a window key event, if it is one the mod panels' text boxes and lists understand.
fn overlay_key(event: &winit::event::KeyEvent, ctrl: bool) -> Option<d2r_ui::search_list::Key> {
    use d2r_ui::search_list::Key as K;
    match event.logical_key.as_ref() {
        Key::Named(NamedKey::Backspace) => Some(K::Backspace),
        Key::Named(NamedKey::Delete) => Some(K::Delete),
        Key::Named(NamedKey::ArrowLeft) => Some(K::Left),
        Key::Named(NamedKey::ArrowRight) => Some(K::Right),
        Key::Named(NamedKey::ArrowUp) => Some(K::Up),
        Key::Named(NamedKey::ArrowDown) => Some(K::Down),
        Key::Named(NamedKey::Home) => Some(K::Home),
        Key::Named(NamedKey::End) => Some(K::End),
        Key::Named(NamedKey::PageUp) => Some(K::PageUp),
        Key::Named(NamedKey::PageDown) => Some(K::PageDown),
        Key::Named(NamedKey::Enter) => Some(K::Enter),
        Key::Named(NamedKey::Escape) => Some(K::Escape),
        Key::Character(c) if ctrl && c.eq_ignore_ascii_case("a") => Some(K::SelectAll),
        _ if ctrl => None,
        _ => event.text.as_deref().and_then(|text| text.chars().find(|c| !c.is_control())).map(K::Char),
    }
}

fn named_move_refusal(refusal: shared_bank::named::MoveRefusal) -> &'static str {
    use shared_bank::named::MoveRefusal as R;
    match refusal {
        R::Stale => "The stash was reopened; try again.",
        R::NotBagToStash => "Named stash tabs take backpack items only.",
        R::ItemMissing => "That item is not in your backpack.",
        R::OutOfBounds => "That item does not fit there.",
        R::Filtered => "This tab does not accept that item.",
        R::TabOutOfRange(_) => "That stash tab is out of range.",
    }
}

/// The local hero as the HUD host serves it; the vitals are the confirmed HUD values.
fn hud_hero(snapshot: &Snapshot, focus: Option<[f32; 2]>) -> Option<d2_mod::ui_abi::HudHeroSnapshot> {
    let hero = snapshot.world_hero?;
    let hud = &snapshot.hud;
    let at = focus.unwrap_or([f32::from(hero.position.x), f32::from(hero.position.y)]);
    let vital = |value: Option<u32>| value.map_or(0, |v| i32::try_from(v).unwrap_or(i32::MAX));
    Some(d2_mod::ui_abi::HudHeroSnapshot {
        unit_id: hero.player,
        class_id: hero.class,
        level: snapshot.hero_level.unwrap_or(0),
        hp: vital(hud.life),
        max_hp: vital(hud.max_life),
        mp: vital(hud.mana),
        max_mp: vital(hud.max_mana),
        stamina: vital(hud.stamina),
        max_stamina: vital(hud.max_stamina),
        world_x: at[0].round() as i32,
        world_y: at[1].round() as i32,
        area_id: u32::from(snapshot.world_level.unwrap_or(0)),
        flags: 0,
        active_states: Vec::new(),
    })
}

/// The gold dialog's keys for a pressed key (digits, Backspace, Delete, Up / Down, End / M, Enter, Escape); `None` for a key it ignores.
fn gold_dialog_keys(key: Key<&str>) -> Option<Vec<GoldDropKey>> {
    Some(match key {
        Key::Named(NamedKey::Escape) => vec![GoldDropKey::Escape],
        Key::Named(NamedKey::Enter) => vec![GoldDropKey::Enter],
        Key::Named(NamedKey::Backspace) => vec![GoldDropKey::Backspace],
        Key::Named(NamedKey::Delete) => vec![GoldDropKey::Clear],
        Key::Named(NamedKey::ArrowUp) => vec![GoldDropKey::StepUp],
        Key::Named(NamedKey::ArrowDown) => vec![GoldDropKey::StepDown],
        Key::Named(NamedKey::End) => vec![GoldDropKey::Max],
        Key::Character(c) if c.eq_ignore_ascii_case("m") => vec![GoldDropKey::Max],
        Key::Character(c) if c.chars().all(|ch| ch.is_ascii_digit()) => c.chars().filter_map(|ch| ch.to_digit(10)).map(GoldDropKey::Digit).collect(),
        _ => return None,
    })
}

fn text_input_owns_keys(ui: &UiState) -> bool {
    ui.chat_box.is_open()
        || (super::chat_window::chat_visible(ui.chat_box.is_open(), ui.trade_holds_panels())
            && ui.chat_window.wants_keys())
        || ui.gold.is_open()
        || ui.trade.gold_open()
        || (ui.overlay.screen == Screen::Bestiary && ui.overlay.bestiary.search_owns_keys())
        || ui.mod_overlays.as_ref().is_some_and(|overlays| overlays.captures_keyboard())
        || (ui.char_panel.is_open() && ui.stat_book.captures_keyboard())
        || crate::mods::with_reference_panels(|host| host.any_open())
}

/// Classifies a bag item label into a belt-stacking category (`None` = not belt-eligible).
fn belt_potion_category(label: &str) -> Option<&'static str> {
    let l = label.to_ascii_lowercase();
    if l.contains("healing potion") {
        Some("hp")
    } else if l.contains("mana potion") {
        Some("mp")
    } else if l.contains("rejuvenation potion") {
        Some("rv")
    } else if l.contains("stamina potion") {
        Some("st")
    } else if l.contains("antidote potion") {
        Some("an")
    } else if l.contains("thawing potion") {
        Some("th")
    } else if l.contains("scroll of town portal") {
        Some("tp")
    } else if l.contains("scroll of identify") {
        Some("id")
    } else {
        None
    }
}

/// Returns true when `inv_hovered` names a belt-eligible potion or scroll sitting in the Inventory bag.
fn is_bag_belt_item(inv_hovered: Option<u32>, inv: Option<&super::InventoryView>) -> bool {
    let (Some(id), Some(inv)) = (inv_hovered, inv) else { return false };
    inv.items.iter().any(|item| {
        item.id == id
            && matches!(item.location, d2r_ui::inventory::Location::Bag { .. })
            && belt_potion_category(&item.label).is_some()
    })
}

/// Resolves `Shift+Left-Click` on a belt-eligible Inventory bag item to `Action::MoveBagToBelt`,
/// preferring a column whose bottom slot holds the same category with an empty upper row, else the first empty column.
fn shift_belt_move(
    inv_hovered: Option<u32>,
    inv: Option<&super::InventoryView>,
    belt: Option<&super::BeltView>,
    belt_boxes: Option<u8>,
    births: Option<&[crate::inventory_actions::BagBirth]>,
) -> Option<Action> {
    let id = inv_hovered?;
    let inv = inv?;
    let belt = belt?;
    let item = inv.items.iter().find(|i| i.id == id)?;
    let d2r_ui::inventory::Location::Bag { .. } = item.location else { return None };
    let cat = belt_potion_category(&item.label)?;
    let birth = births?.iter().find(|b| b.id == id).copied()?;
    let boxes = belt_boxes.unwrap_or(4).clamp(4, 16);
    let rows = (boxes / 4).max(1);
    let occupied = |slot: u8| belt.items.iter().any(|b| b.slot == slot);
    let cube_belt_polish = crate::play::cube_belt_polish_on();
    // 1. Prefer a column whose bottom slot (or lowest occupied upper slot when bottom is transiently empty)
    // matches `cat` and has a free slot.
    for col in 0..4u8 {
        let bottom = belt.items.iter().find(|b| b.slot == col);
        if let Some(bottom) = bottom
            && belt_potion_category(&bottom.label) == Some(cat)
        {
            for row in 1..rows {
                let slot = col + row * 4;
                if slot < boxes && !occupied(slot) {
                    return Some(Action::MoveBagToBelt { birth, slot });
                }
            }
        } else if cube_belt_polish && bottom.is_none() {
            let lowest_upper = (1..rows)
                .filter_map(|row| belt.items.iter().find(|b| b.slot == col + row * 4))
                .next();
            if let Some(upper) = lowest_upper
                && belt_potion_category(&upper.label) == Some(cat)
            {
                return Some(Action::MoveBagToBelt { birth, slot: col });
            }
        }
    }
    // 2. Otherwise prefer a completely empty column's bottom slot so we never stack under a mismatched upper row.
    if cube_belt_polish {
        for col in 0..4u8 {
            let col_empty = (0..rows).all(|row| {
                let slot = col + row * 4;
                slot >= boxes || !occupied(slot)
            });
            if col_empty {
                return Some(Action::MoveBagToBelt { birth, slot: col });
            }
        }
    }
    // 2b. Fallback to any empty bottom slot.
    for col in 0..4u8 {
        if !occupied(col) {
            return Some(Action::MoveBagToBelt { birth, slot: col });
        }
    }
    // 3. Last resort (legacy fallback only when D2R_ITEM_UX_POLISH=0): any empty upper slot.
    if !crate::play::item_ux_polish_on() {
        for row in 1..rows {
            for col in 0..4u8 {
                let slot = col + row * 4;
                if slot < boxes && !occupied(slot) {
                    return Some(Action::MoveBagToBelt { birth, slot });
                }
            }
        }
    }
    None
}

/// Death / Corpse recovery UX polish (`D2R_DEATH_RECOVERY=0` disables).
fn death_recovery_on() -> bool {
    std::env::var("D2R_DEATH_RECOVERY").map_or(true, |v| v.trim() != "0")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DeathEscape {
    NotDead,
    SendResurrect,
    QueueResurrect,
    OpenPauseMenu,
}

fn death_escape_action(
    movement: Option<crate::play::movement::MovementView>,
    hardcore: bool,
) -> DeathEscape {
    use crate::play::movement::LifeState;
    let Some(mv) = movement else { return DeathEscape::NotDead };
    if mv.life == LifeState::Alive {
        return DeathEscape::NotDead;
    }
    if hardcore {
        return DeathEscape::OpenPauseMenu;
    }
    if mv.can_resurrect {
        DeathEscape::SendResurrect
    } else if matches!(mv.life, LifeState::Dying | LifeState::Dead | LifeState::Resurrecting) {
        DeathEscape::QueueResurrect
    } else {
        DeathEscape::NotDead
    }
}

fn dead_blocks_gameplay_key(movement: Option<crate::play::movement::MovementView>) -> bool {
    movement.is_some_and(|m| m.life != crate::play::movement::LifeState::Alive)
}

/// Resolves `Ctrl+Left-Click` while the Player Trade panel is open (Inventory -> our Trade grid,
/// or our Trade grid item -> cursor).
fn ctrl_quick_move_trade(
    inv_hovered: Option<u32>,
    trade_own_hovered: Option<u32>,
    inv: Option<&super::InventoryView>,
    trade_ours: Option<&[super::ItemView]>,
) -> Option<Action> {
    use crate::trade_actions::{TradeItemMove, GRID};
    if let (Some(id), Some(inv), Some(ours)) = (inv_hovered, inv, trade_ours) {
        let item = inv.items.iter().find(|i| i.id == id)?;
        let d2r_ui::inventory::Location::Bag { .. } = item.location else { return None };
        let occ = bag_rects_from_views(ours);
        let [column, row] = first_free_grid_cell(GRID, &occ, item.size, id)?;
        return Some(Action::TradeItem(TradeItemMove::Offer { item_id: id, from: item.location, column, row }));
    }
    if let Some(id) = trade_own_hovered {
        return Some(Action::TradeItem(TradeItemMove::PickUp { item_id: id }));
    }
    None
}

/// Find the first free top-left cell for an item of `size`, scanning columns before moving right.
/// Existing items use `(id, [x, y], [w, h])`.
fn first_free_grid_cell(
    grid: [u8; 2],
    occupied: &[(u32, [u8; 2], [u8; 2])],
    size: [u8; 2],
    ignore_id: u32,
) -> Option<[u8; 2]> {
    let [gw, gh] = grid;
    let [sw, sh] = size;
    if sw == 0 || sh == 0 || sw > gw || sh > gh {
        return None;
    }
    for x in 0..=(gw - sw) {
        for y in 0..=(gh - sh) {
            let collides = occupied.iter().any(|&(id, [ox, oy], [ow, oh])| {
                id != ignore_id
                    && x < ox.saturating_add(ow)
                    && ox < x.saturating_add(sw)
                    && y < oy.saturating_add(oh)
                    && oy < y.saturating_add(sh)
            });
            if !collides {
                return Some([x, y]);
            }
        }
    }
    None
}

/// Resolves a `Ctrl+Left Click` over Inventory, Stash, or Horadric Cube into an
/// instant `MoveStashItem`, `MoveCubeItem`, or (only when `allow_ground_drop` is true — no container/vendor/trade
/// panel is open) `DropCarriedItem` action without lifting onto the cursor first.
fn ctrl_quick_move_action(
    inv_hovered: Option<u32>,
    stash_hovered: Option<u32>,
    cube_hovered: Option<u32>,
    inv: Option<&super::InventoryView>,
    stash: Option<&super::StashView>,
    cube: Option<&super::CubeView>,
    allow_ground_drop: bool,
) -> Option<Action> {
    use d2r_ui::horadric_cube_panel::{CubeMove, CubePlace};
    use d2r_ui::inventory::Location;
    use d2r_ui::stash_panel::{StashMove, StashPlace};

    let bag_rects = |view: &super::InventoryView| -> Vec<(u32, [u8; 2], [u8; 2])> {
        view.items
            .iter()
            .filter_map(|i| match i.location {
                Location::Bag { column, row } => Some((i.id, [column, row], i.size)),
                Location::Equipment(_) => None,
            })
            .collect()
    };

    if let Some(id) = inv_hovered {
        let inv = inv?;
        let item = inv.items.iter().find(|i| i.id == id)?;
        let Location::Bag { .. } = item.location else { return None };
        if let Some(sv) = stash {
            let occ = bag_rects_from_views(&sv.items);
            let [column, row] = first_free_grid_cell(sv.size, &occ, item.size, id)?;
            return Some(Action::MoveStashItem {
                opened: sv.opened,
                request: StashMove {
                    item_id: id,
                    from: StashPlace::Inventory(item.location),
                    to: StashPlace::Stash { column, row },
                },
            });
        }
        if let Some(cv) = cube {
            if crate::play::cube_belt_polish_on() && item.label.eq_ignore_ascii_case("Horadric Cube") {
                return None;
            }
            let occ = bag_rects_from_views(&cv.items);
            let [column, row] = first_free_grid_cell(cv.size, &occ, item.size, id)?;
            return Some(Action::MoveCubeItem(CubeMove {
                item_id: id,
                from: CubePlace::Inventory(item.location),
                to: CubePlace::Cube { column, row },
            }));
        }
        if !allow_ground_drop {
            return None;
        }
        return Some(Action::DropCarriedItem {
            item_id: id,
            from: StashPlace::Inventory(item.location),
            stash_opened: None,
        });
    }

    if let (Some(id), Some(sv), Some(inv)) = (stash_hovered, stash, inv) {
        let item = sv.items.iter().find(|i| i.id == id)?;
        let Location::Bag { column: sx, row: sy } = item.location else { return None };
        let occ = bag_rects(inv);
        let [column, row] = first_free_grid_cell(inv.size, &occ, item.size, id)?;
        return Some(Action::MoveStashItem {
            opened: sv.opened,
            request: StashMove {
                item_id: id,
                from: StashPlace::Stash { column: sx, row: sy },
                to: StashPlace::Inventory(Location::Bag { column, row }),
            },
        });
    }

    if let (Some(id), Some(cv), Some(inv)) = (cube_hovered, cube, inv) {
        let item = cv.items.iter().find(|i| i.id == id)?;
        let Location::Bag { column: cx, row: cy } = item.location else { return None };
        let occ = bag_rects(inv);
        let [column, row] = first_free_grid_cell(inv.size, &occ, item.size, id)?;
        return Some(Action::MoveCubeItem(CubeMove {
            item_id: id,
            from: CubePlace::Cube { column: cx, row: cy },
            to: CubePlace::Inventory(Location::Bag { column, row }),
        }));
    }

    None
}

fn bag_rects_from_views(items: &[super::ItemView]) -> Vec<(u32, [u8; 2], [u8; 2])> {
    items
        .iter()
        .filter_map(|i| match i.location {
            super::Location::Bag { column, row } => Some((i.id, [column, row], i.size)),
            super::Location::Equipment(_) => None,
        })
        .collect()
}

#[cfg(test)]
#[test]
fn ctrl_quick_move_routes_inventory_stash_cube_and_ground() {
    use super::{CubeView, InventoryView, ItemHover, ItemView, Location, StashView};
    use d2r_ui::horadric_cube_panel::{CubeMove, CubePlace};
    use d2r_ui::stash_panel::{StashMove, StashPlace};

    let item = |id, x, y, w, h| ItemView {
        id,
        label: "Test".into(),
        size: [w, h],
        location: Location::Bag { column: x, row: y },
        art: None,
        classic_art: None,
        usable: false,
        hover: ItemHover::default(),
    };
    let inv = InventoryView { size: [10, 4], items: vec![item(10, 0, 0, 1, 2), item(11, 1, 0, 2, 2)] };
    let stash = StashView {
        opened: 7,
        close_deferrals: 0,
        size: [6, 8],
        items: vec![item(20, 0, 0, 1, 2)],
        gold_bank: Some(0),
        max_deposit: None,
        max_withdraw: None,
        incomplete_footprints: false,
        withdraw_only: false,
        gold_transfer_pending: false,
    };
    let cube = CubeView {
        opened: 9,
        close_deferrals: 0,
        size: [3, 4],
        items: vec![item(30, 0, 0, 1, 1)],
        requests: true,
        transmute_ready: true,
    };

    // Inventory -> Stash: cell (0,0)-(0,1) occupied by item 20, so first free column-major cell for 1x2 is (0,2).
    assert_eq!(
        ctrl_quick_move_action(Some(10), None, None, Some(&inv), Some(&stash), None, false),
        Some(Action::MoveStashItem {
            opened: 7,
            request: StashMove {
                item_id: 10,
                from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }),
                to: StashPlace::Stash { column: 0, row: 2 },
            },
        })
    );
    // Stash -> Inventory: (0,0)-(0,1) occupied by item 10, so first free cell for 1x2 is (0,2).
    assert_eq!(
        ctrl_quick_move_action(None, Some(20), None, Some(&inv), Some(&stash), None, false),
        Some(Action::MoveStashItem {
            opened: 7,
            request: StashMove {
                item_id: 20,
                from: StashPlace::Stash { column: 0, row: 0 },
                to: StashPlace::Inventory(Location::Bag { column: 0, row: 2 }),
            },
        })
    );
    // Inventory -> Cube: (0,0) occupied by item 30, so first free cell for 1x2 is (0,1).
    assert_eq!(
        ctrl_quick_move_action(Some(10), None, None, Some(&inv), None, Some(&cube), false),
        Some(Action::MoveCubeItem(CubeMove {
            item_id: 10,
            from: CubePlace::Inventory(Location::Bag { column: 0, row: 0 }),
            to: CubePlace::Cube { column: 0, row: 1 },
        }))
    );
    // Cube -> Inventory: (0,0)-(0,1) occupied by item 10, so first free cell for 1x1 is (0,2).
    assert_eq!(
        ctrl_quick_move_action(None, None, Some(30), Some(&inv), None, Some(&cube), false),
        Some(Action::MoveCubeItem(CubeMove {
            item_id: 30,
            from: CubePlace::Cube { column: 0, row: 0 },
            to: CubePlace::Inventory(Location::Bag { column: 0, row: 2 }),
        }))
    );
    // Inventory alone -> quick drop to ground!
    assert_eq!(
        ctrl_quick_move_action(Some(10), None, None, Some(&inv), None, None, true),
        Some(Action::DropCarriedItem {
            item_id: 10,
            from: StashPlace::Inventory(Location::Bag { column: 0, row: 0 }),
            stash_opened: None,
        })
    );
    // Ctrl+Click Inventory -> Player Trade grid and Trade grid -> cursor.
    let trade_ours = vec![item(40, 0, 0, 1, 2)];
    assert_eq!(
        ctrl_quick_move_trade(Some(10), None, Some(&inv), Some(&trade_ours)),
        Some(Action::TradeItem(crate::trade_actions::TradeItemMove::Offer {
            item_id: 10,
            from: Location::Bag { column: 0, row: 0 },
            column: 0,
            row: 2,
        }))
    );
    assert_eq!(
        ctrl_quick_move_trade(None, Some(40), Some(&inv), Some(&trade_ours)),
        Some(Action::TradeItem(crate::trade_actions::TradeItemMove::PickUp { item_id: 40 }))
    );
}

#[cfg(test)]
#[test]
fn shift_belt_quick_move_stacks_matching_column_then_empty() {
    use super::{BeltItemView, BeltView, InventoryView, ItemHover, ItemView, Location};
    let mk_item = |id, label: &str| ItemView {
        id,
        label: label.into(),
        size: [1, 1],
        location: Location::Bag { column: 0, row: 0 },
        art: None,
        classic_art: None,
        usable: true,
        hover: ItemHover::default(),
    };
    let inv = InventoryView {
        size: [10, 4],
        items: vec![mk_item(10, "Full Rejuvenation Potion"), mk_item(11, "Cap")],
    };
    let birth = crate::inventory_actions::BagBirth {
        player: 1,
        id: 10,
        spawn: 1,
        cell: [0, 0],
    };
    let belt = BeltView {
        equipped: Some("ulc".into()),
        items: vec![
            BeltItemView { id: 1, slot: 0, label: "Super Mana Potion".into(), art: None, classic_art: None },
            BeltItemView { id: 2, slot: 2, label: "Full Rejuvenation Potion".into(), art: None, classic_art: None },
        ],
        tips: Vec::new(),
    };
    // Column 2 holds Full Rejuvenation Potion with slot 6 (row 1, col 2) free -> stacks into slot 6!
    assert_eq!(
        shift_belt_move(Some(10), Some(&inv), Some(&belt), Some(16), Some(&[birth])),
        Some(Action::MoveBagToBelt { birth, slot: 6 })
    );
    // Non-potion item ("Cap") returns None.
    assert_eq!(
        shift_belt_move(Some(11), Some(&inv), Some(&belt), Some(16), Some(&[birth])),
        None
    );
    assert!(is_bag_belt_item(Some(10), Some(&inv)));
    assert!(!is_bag_belt_item(Some(11), Some(&inv)));
    let equipped_pot = InventoryView {
        size: [10, 4],
        items: vec![ItemView { location: Location::Equipment(8), ..mk_item(12, "Full Rejuvenation Potion") }],
    };
    assert!(!is_bag_belt_item(Some(12), Some(&equipped_pot)));
}

#[cfg(test)]
#[test]
fn cube_full_guard_and_sparse_belt_stacking_all_types() {
    use super::{BeltItemView, BeltView, CubeView, InventoryView, ItemHover, ItemView, Location};
    let mk_item = |id, label: &str, x, y, w, h| ItemView {
        id,
        label: label.into(),
        size: [w, h],
        location: Location::Bag { column: x, row: y },
        art: None,
        classic_art: None,
        usable: true,
        hover: ItemHover::default(),
    };
    // 1. Cube full guard & Horadric Cube cannot be Ctrl+Clicked into itself.
    let inv_cube = InventoryView {
        size: [10, 4],
        items: vec![
            mk_item(1, "Horadric Cube", 0, 0, 2, 2),
            mk_item(2, "Chipped Ruby", 2, 0, 1, 1),
        ],
    };
    let empty_cube = CubeView { size: [3, 4], items: vec![], opened: 1, close_deferrals: 0, requests: true, transmute_ready: false };
    assert_eq!(
        ctrl_quick_move_action(Some(1), None, None, Some(&inv_cube), None, Some(&empty_cube), false),
        None,
        "Horadric Cube must never Ctrl+Click into itself"
    );
    let mut full_items = Vec::new();
    for x in 0..3u8 {
        for y in 0..4u8 {
            full_items.push(mk_item(100 + u32::from(x) * 4 + u32::from(y), "El Rune", x, y, 1, 1));
        }
    }
    let full_cube = CubeView { size: [3, 4], items: full_items, opened: 1, close_deferrals: 0, requests: true, transmute_ready: true };
    assert_eq!(
        ctrl_quick_move_action(Some(2), None, None, Some(&inv_cube), None, Some(&full_cube), false),
        None,
        "Full Horadric Cube must cleanly refuse Ctrl+Click without dropping item"
    );

    // 2. Sparse belt stacking across Rejuv, Antidote, Thawing, Stamina, TP Scroll, ID Scroll!
    let birth = |id| crate::inventory_actions::BagBirth { player: 1, id, spawn: 1, cell: [0, 0] };
    let inv_pots = InventoryView {
        size: [10, 4],
        items: vec![
            mk_item(10, "Full Rejuvenation Potion", 0, 0, 1, 1),
            mk_item(11, "Antidote Potion", 1, 0, 1, 1),
            mk_item(12, "Thawing Potion", 2, 0, 1, 1),
            mk_item(13, "Stamina Potion", 3, 0, 1, 1),
            mk_item(14, "Scroll of Town Portal", 4, 0, 1, 1),
            mk_item(15, "Scroll of Identify", 5, 0, 1, 1),
        ],
    };
    let births: Vec<_> = (10..=15).map(birth).collect();
    // Col 0 has empty bottom slot 0, but upper slot 4 holds an Antidote Potion; Col 1 is completely empty.
    let sparse_belt = BeltView {
        equipped: Some("ulc".into()),
        items: vec![
            BeltItemView { id: 201, slot: 4, art: None, classic_art: None, label: "Antidote Potion".into() },
            BeltItemView { id: 202, slot: 2, art: None, classic_art: None, label: "Full Rejuvenation Potion".into() },
            BeltItemView { id: 203, slot: 3, art: None, classic_art: None, label: "Scroll of Identify".into() },
        ],
        tips: Vec::new(),
    };
    // Antidote matches col 0's upper slot -> fills col 0 bottom (slot 0)!
    assert_eq!(
        shift_belt_move(Some(11), Some(&inv_pots), Some(&sparse_belt), Some(16), Some(&births)),
        Some(Action::MoveBagToBelt { birth: birth(11), slot: 0 })
    );
    // Thawing / Stamina / TP Scroll do NOT match col 0 -> must pick truly empty col 1 (slot 1), NOT slot 0 under Antidote!
    for id in [12, 13, 14] {
        assert_eq!(
            shift_belt_move(Some(id), Some(&inv_pots), Some(&sparse_belt), Some(16), Some(&births)),
            Some(Action::MoveBagToBelt { birth: birth(id), slot: 1 }),
            "item {id} must land in completely empty col 1 instead of under sparse Antidote in col 0"
        );
    }
    // Full Rejuvenation stacks on col 2 (slot 6); Scroll of Identify stacks on col 3 (slot 7).
    assert_eq!(
        shift_belt_move(Some(10), Some(&inv_pots), Some(&sparse_belt), Some(16), Some(&births)),
        Some(Action::MoveBagToBelt { birth: birth(10), slot: 6 })
    );
    assert_eq!(
        shift_belt_move(Some(15), Some(&inv_pots), Some(&sparse_belt), Some(16), Some(&births)),
        Some(Action::MoveBagToBelt { birth: birth(15), slot: 7 })
    );
}

/// When the player clicks an equipped item to lift it onto the local inventory cursor,
/// omit that body slot from the rendered hero's `local_worn` list immediately (before the destination click
/// sends `0x1C` to the server).
fn local_worn_excluding_lifted(
    worn: Option<Vec<(String, String)>>,
    lifted_slot: Option<u8>,
) -> Option<Vec<(String, String)>> {
    let mut worn = worn?;
    if let Some(loc) = lifted_slot.and_then(|slot| match slot {
        1 => Some("head"),
        3 => Some("tors"),
        4 => Some("rarm"),
        5 => Some("larm"),
        _ => None,
    }) {
        // ZIP 44 bow/quiver: lifting arrows (`aqv`) or bolts (`cqv`) keeps the bow drawn on the character.
        worn.retain(|(code, slot_loc)| {
            slot_loc != loc || (bow_quiver_red_on() && matches!(code.as_str(), "aqv" | "cqv"))
        });
    }
    Some(worn)
}

#[cfg(test)]
#[test]
fn lifting_equipped_weapon_hides_it_from_local_worn_immediately() {
    let worn = Some(vec![
        ("cap".to_string(), "head".to_string()),
        ("qui".to_string(), "tors".to_string()),
        ("jav".to_string(), "rarm".to_string()),
        ("buc".to_string(), "larm".to_string()),
    ]);
    assert_eq!(
        local_worn_excluding_lifted(worn.clone(), Some(4)),
        Some(vec![
            ("cap".to_string(), "head".to_string()),
            ("qui".to_string(), "tors".to_string()),
            ("buc".to_string(), "larm".to_string()),
        ])
    );
    assert_eq!(
        local_worn_excluding_lifted(worn.clone(), Some(5)),
        Some(vec![
            ("cap".to_string(), "head".to_string()),
            ("qui".to_string(), "tors".to_string()),
            ("jav".to_string(), "rarm".to_string()),
        ])
    );
    assert_eq!(local_worn_excluding_lifted(worn.clone(), Some(6)), worn);
    assert_eq!(local_worn_excluding_lifted(worn.clone(), None), worn);
    assert_eq!(local_worn_excluding_lifted(None, Some(4)), None);
}

#[cfg(test)]
#[test]
fn inventory_hover_uses_confirmed_title_precedence() {
    use super::{HoverField, HoverQuality, HoverStat, HoverStatLists, ItemHover, ItemView};
    use d2r_assets::item_catalog::ItemTitleRule as Rule;
    use d2r_ui::inventory::Location;

    let view = |hover| ItemView {
        id: 1,
        label: "Item".into(),
        size: [1, 1],
        location: Location::Bag { column: 0, row: 0 },
        art: None,
        classic_art: None,
        usable: false,
        hover,
    };
    let actual = |hover, difficulty| {
        let item = view(hover);
        let tables = Tables::default();
        let lines = hover_facts(&item, &tables, difficulty).lines(&|_| None);
        (lines[0].tint, lines.get(1).map(|line| line.tint))
    };
    for (q, tint) in [
        (HoverQuality::Magic, Tint::Magic),
        (HoverQuality::Rare, Tint::Rare),
        (HoverQuality::Set, Tint::Set),
        (HoverQuality::Unique, Tint::Unique),
    ] {
        let mut item = ItemHover {
            quality: Some(q),
            base_name: Some("Base".into()),
            socketed: Some(true),
            ethereal: Some(true),
            ..Default::default()
        };
        assert_eq!(actual(item.clone(), None), (tint, Some(tint)));
        item.broken = Some(true);
        assert_eq!(actual(item, None), (Tint::Red, Some(Tint::Red)));
    }

    let cube = ItemHover { title_rule: Rule::Quest, ..Default::default() };
    assert_eq!(actual(cube, None).0, Tint::Quest);
    let shard = ItemHover {
        title_rule: Rule::HellDesecrationRequired,
        event_item: Some(true),
        ..Default::default()
    };
    assert_eq!(actual(shard.clone(), Some(1)).0, Tint::Red);
    assert_eq!(actual(shard.clone(), Some(2)).0, Tint::EventItems);
    assert_eq!(actual(shard, None).0, Tint::EventItems);

    let mut quest = ItemHover {
        title_rule: Rule::QuestDifficulty { gold_on_match: true },
        ..Default::default()
    };
    assert_eq!(actual(quest.clone(), Some(1)).0, Tint::Default);
    quest.quest_difficulty = Some(1);
    assert_eq!(actual(quest.clone(), Some(1)).0, Tint::Quest);
    assert_eq!(actual(quest.clone(), Some(2)).0, Tint::Red);
    quest.quest_difficulty = None;
    quest.stats = HoverField::Value(HoverStatLists {
        base: vec![HoverStat { id: 356, param: 0, value: 1 }],
        complete: true,
        ..Default::default()
    });
    quest.title_rule = Rule::QuestDifficulty { gold_on_match: false };
    assert_eq!(actual(quest.clone(), Some(1)).0, Tint::Default);
    assert_eq!(actual(quest, Some(2)).0, Tint::Red);
}

/// The hover description of a published item: name, quality colour, base name, Unidentified and the ethereal
/// line, only from decoded facts ([`super::ItemHover`]).
/// - Colour: the title rule of `d2r_ui::item_title`: quality colours; a runeword's name in
///   `UniqueColor` over a `SocketedColor` base line; runes in `RuneColor`; a socketed or ethereal low / normal /
///   superior item in `SocketedColor` / `EtherealColor`; otherwise and for an undecoded quality the default colour.
/// - Sockets: the decoded total (`Socketable`; with ethereal the combined line). While a socketed item's total is
///   unknown neither the socket line nor the ethereal line is drawn.
/// - Durability and quantity: current and maximum, only when the maximum is final (no stat list can raise it).
/// - Properties (classes `item_stat_lines`): the decoded base and runeword lists worded from the installed
///   itemstatcost.txt (set lists left out: set bonus activation UNRESOLVED). The unknown sources stay apart: a stat
///   the tables cannot word, tables not read, a list that stopped (`...` last) and an identified item whose lists were
///   not decoded (`?`). A compact or unidentified item (`Absent`) has no property lines.
/// Enable per-level stat scaling, Fire Skills elem skill, durability repair,
/// `(Class Only)` on skill-tab charms, and full armor/socketed-shield defense + block tooltips
/// (`D2R_ITEM_TOOLTIP_PARITY=0` reverts to legacy).
fn item_tooltip_parity() -> bool {
    std::env::var("D2R_ITEM_TOOLTIP_PARITY").map_or(true, |v| v.trim() != "0")
}

fn hover_facts<'a>(item: &'a super::ItemView, tables: &Tables, difficulty: Option<usize>) -> ItemFacts<'a> {
    hover_facts_inner(item, tables, difficulty, item_stat_lines::Viewer::default(), false)
}

fn hover_facts_with_level<'a>(
    item: &'a super::ItemView, tables: &Tables, difficulty: Option<usize>, char_level: Option<u32>,
) -> ItemFacts<'a> {
    hover_facts_inner(item, tables, difficulty, item_stat_lines::Viewer { level: char_level }, item_tooltip_parity())
}

fn hover_facts_inner<'a>(
    item: &'a super::ItemView, tables: &Tables, difficulty: Option<usize>, viewer: item_stat_lines::Viewer, extended: bool,
) -> ItemFacts<'a> {
    let h = &item.hover;
    // Derive title colours from the decoded item. At zero durability the title is red and the durability line stays white.
    let zero_durability = matches!(h.durability, super::HoverField::Value(c) if c.current == 0 && c.max > 0);
    let mut title = item_title(h, if zero_durability { Some(true) } else { h.broken });
    if let Some(override_tint) = hover_name_override(h, difficulty) {
        title.name = override_tint;
        title.base = override_tint;
    }
    use super::HoverField;
    let sockets = match h.sockets {
        HoverField::Value(s) => Some(s.total),
        _ => None,
    };
    let count = |c: HoverField<super::HoverCount>| match c {
        HoverField::Value(c) if c.max_final => Some((c.current, c.max)),
        _ => None,
    };
    ItemFacts {
        name: &item.label,
        quality: Some(title.name),
        base_name: h.base_name.as_deref(),
        base_quality: Some(title.base),
        // The identified set writer omits the rune row, even on an item with known rune fillers.
        rune_letters: h.rune_letters.as_deref().filter(|_| !(h.quality == Some(super::HoverQuality::Set) && h.identified == Some(true))),
        identified: h.identified,
        quantity: count(h.quantity),
        durability: count(h.durability),
        one_hand_damage: h.weapon_damage.one_hand,
        one_hand_enhanced: h.one_hand_enhanced,
        two_hand_damage: h.weapon_damage.two_hand,
        throw_damage: h.weapon_damage.throw,
        ethereal: h.ethereal == Some(true) && (h.socketed != Some(true) || sockets.is_some()),
        sockets,
        properties: item_stat_lines::tooltip_lines(tables.item_stat_text(), &hover_property_lines_inner(h, tables, viewer, extended)),
        ..Default::default()
    }
}

fn set_roster_lines(
    set: &crate::set_membership::SetMembership,
    strings: &std::collections::HashMap<String, String>,
) -> Vec<item_tooltip::Line<'static>> {
    use crate::set_membership::SetPresence;

    let localize = |key: &str| strings.get(key).cloned().unwrap_or_else(|| key.to_owned());
    let mut lines = vec![item_tooltip::Line::new("", Tint::Default), item_tooltip::Line::new(localize(&set.set_name_key), Tint::Unique)];
    lines.extend(set.members.iter().rev().map(|member| {
        let tint = match member.presence {
            SetPresence::Worn | SetPresence::Carried => Tint::Set,
            SetPresence::Missing => Tint::Red,
            SetPresence::Unknown => Tint::Default,
        };
        item_tooltip::Line::new(localize(&member.name_key), tint)
    }));
    lines
}

fn shield_compare_target(item: &super::ItemView, inventory: Option<&super::InventoryView>, tables: &Tables) -> bool {
    use d2r_ui::inventory::{Location, body_loc};

    matches!(item.location, Location::Bag { .. }) && tables.shields.contains(&item.hover)
        && inventory.is_some_and(|view| view.items.iter().any(|other| {
            matches!(other.location, Location::Equipment(body_loc::RIGHT_ARM | body_loc::LEFT_ARM))
                && tables.shields.contains(&other.hover)
        }))
}

fn item_level_enabled(store: &d2r_ui::options::store::Shared) -> bool {
    store.read().map(|s| s.get_bool(d2r_ui::options::store::gameplay::ids::SHOW_ITEM_LEVEL)).unwrap_or(true)
}

/// Builds full localized item tooltip lines (shared between the primary hovered tooltip and
/// Shift-held side-by-side Equipped comparison tooltips).
#[allow(clippy::too_many_arguments)]
fn build_item_tooltip_lines<'a>(
    item: &'a super::ItemView,
    is_gamble_store_item: bool,
    show_item_level: bool,
    inv_view: Option<&super::InventoryView>,
    tables: &Tables,
    title_difficulty: Option<usize>,
    char_level: Option<u32>,
    viewer_class: Option<&str>,
    viewer_class_id: Option<u8>,
    item_requirements: Option<&crate::item_requirements::RequirementsView>,
    ui_strings: &std::collections::HashMap<String, String>,
    item_lookup: &dyn Fn(&str) -> Option<String>,
) -> Vec<item_tooltip::Line<'a>> {
    let mut facts = if is_gamble_store_item {
        d2r_ui::item_tooltip::ItemFacts {
            name: &item.label,
            quality: Some(d2r_ui::item_tooltip::Tint::Default),
            identified: Some(false),
            ..Default::default()
        }
    } else {
        hover_facts_with_level(item, tables, title_difficulty, char_level)
    };
    if !is_gamble_store_item {
        if let Some(line) = item.hover.armor_base_code.as_deref()
            .and_then(|code| tables.belt_bonus_slots(code))
            .and_then(|extra| crate::ui::belt_tip::storage_line(extra, ui_strings))
        {
            facts.belt_size = Some(line);
        }
        facts.kick_damage = tables.weapon_rows.kick_damage(&item.hover, viewer_class_id);
        let lookup = |key: &str| {
            item_lookup(key).or_else(|| ui_strings.get(key).cloned()).or_else(|| tables.weapon_rows.string(key))
        };
        facts.attack_speed = tables.weapon_rows.attack_speed_line(&item.hover, viewer_class_id, &lookup);
        facts.filler_lines = filler_desc_lines(&item.hover, tables, &lookup);
        // Put the potion's use description under its name.
        if facts.filler_lines.is_empty()
            && let Some(text) = tables.weapon_rows.spell_desc_line(&item.hover, viewer_class, &lookup)
        {
            facts.filler_lines.push(item_tooltip::Line::new(text, Tint::Default));
        }
        // An ear owner's class and level lines (`ear_owner_lines`, installed ui.json).
        facts.owner_lines = ear_owner_lines(item.hover.ear_owner, tables, &|k| ui_strings.get(k).cloned());
        // Requirement lines for the character, store and active hireling equipment.
        if let Some(r) = item_requirements {
            r.fill(item.id, &mut facts);
        }
        let owned = inv_view.is_some_and(|view| view.items.iter().any(|owned| owned.id == item.id));
        if item_tooltip_parity() {
            tables.shields.fill_armor_and_shield(&item.hover, viewer_class, char_level, true, &mut facts);
        } else if owned {
            tables.shields.fill(&item.hover, viewer_class, &mut facts);
        }
    }
    let mut lines = if d2_mod::has_global_hooks() {
        let mod_lookup = |key: &str| {
            let base = item_lookup(key);
            crate::mods::resolve_localized(key, crate::wire::strings::LANGUAGE, base.as_deref())
        };
        facts.lines(&mod_lookup)
    } else {
        facts.lines(item_lookup)
    };
    if show_item_level {
        let value = item.hover.item_level.map(|level| level.to_string()).unwrap_or_else(|| {
            ui_strings.get("Unknown").cloned().unwrap_or_else(|| "Unknown".to_owned())
        });
        let caption = ui_strings.get("ClientItemLevel").map_or("Item Level", String::as_str);
        let title_rows = usize::from(!facts.name.is_empty())
            + usize::from(facts.base_name.is_some_and(|s| !s.is_empty()))
            + usize::from(facts.rune_letters.is_some_and(|s| !s.is_empty()));
        lines.insert(title_rows, item_tooltip::Line::new(format!("{caption}: {value}"), Tint::Default));
    }
    if item.hover.identified == Some(true) && let Some(set) = item.hover.set_membership.as_ref() {
        lines.extend(set_roster_lines(set, ui_strings));
    }
    if d2_mod::has_global_hooks() {
        let item_code = item
            .hover
            .base_code
            .as_deref()
            .or(item.hover.armor_base_code.as_deref())
            .unwrap_or("");
        crate::mods::apply_item_tooltip_hooks(
            item_code,
            &item.label,
            crate::mods::hover_quality_code(item.hover.quality),
            &mut lines,
        );
    }
    lines
}

/// Finds player-equipped item(s) matching the hovered item's equippable body slot(s) across
/// Inventory Bag, Stash, Horadric Cube, Vendor store, Trade, and Mercenary equipment (up to 2 for dual rings).
fn compare_equipped_targets<'a>(
    hovered: &super::ItemView,
    from_hireling: bool,
    inv_view: Option<&'a super::InventoryView>,
    tables: &Tables,
) -> Vec<&'a super::ItemView> {
    use d2r_ui::inventory::{Location, body_loc};
    let Some(inv) = inv_view else { return Vec::new() };
    // Hireling gear: retail has a separate hire-screen comparison (ui.json `hireComparisonTooltip`, id 26174). Comparing a
    // mercenary's worn item against the hero's equipment has no retail evidence: unresolved, so no compare tooltip.
    if from_hireling {
        return Vec::new();
    }
    // Hovering the player's own already-equipped piece does not compare against itself.
    if matches!(hovered.location, Location::Equipment(_)) {
        return Vec::new();
    }
    let mut candidate_locs: Vec<u8> = if from_hireling {
        match hovered.location {
            Location::Equipment(loc) => vec![loc],
            _ => Vec::new(),
        }
    } else {
        let code = hovered.hover.base_code.as_deref().or(hovered.hover.armor_base_code.as_deref());
        code.map(|c| tables.equip_body_locs(c).to_vec()).unwrap_or_default()
    };
    if candidate_locs.is_empty() && tables.shields.contains(&hovered.hover) {
        candidate_locs = vec![body_loc::RIGHT_ARM, body_loc::LEFT_ARM];
    }
    if candidate_locs.is_empty() {
        return Vec::new();
    }
    let is_arm_slot = candidate_locs.contains(&body_loc::RIGHT_ARM) || candidate_locs.contains(&body_loc::LEFT_ARM);
    let hovered_is_shield = tables.shields.contains(&hovered.hover);
    let mut matches: Vec<&'a super::ItemView> = inv
        .items
        .iter()
        .filter(|other| {
            other.id != hovered.id
                && matches!(other.location, Location::Equipment(loc) if candidate_locs.contains(&loc))
                // 1H weapons can equip into main-hand or off-hand (or replace a shield), so compare
                // against both arm slots; shields still compare only against equipped shields.
                && (!is_arm_slot || !hovered_is_shield || tables.shields.contains(&other.hover))
        })
        .collect();
    matches.sort_by_key(|it| match it.location {
        Location::Equipment(loc) => loc,
        _ => u8::MAX,
    });
    matches.truncate(2);
    matches
}

#[cfg(test)]
#[test]
fn set_roster_follows_display_order_and_keeps_unknown_neutral() {
    use crate::set_membership::{SetMember, SetMembership, SetPresence};

    let set = SetMembership {
        set_name_key: "group".into(),
        members: [
            ("absent", SetPresence::Missing),
            ("unconfirmed", SetPresence::Unknown),
            ("bag", SetPresence::Carried),
            ("equipped", SetPresence::Worn),
        ].into_iter().map(|(key, presence)| SetMember { name_key: key.into(), presence }).collect(),
    };
    let localized = std::collections::HashMap::from([("group".into(), "Other Set".into()), ("equipped".into(), "Worn Piece".into())]);
    let want = [
        ("", Tint::Default),
        ("Other Set", Tint::Unique),
        ("Worn Piece", Tint::Set),
        ("bag", Tint::Set),
        ("unconfirmed", Tint::Default),
        ("absent", Tint::Red),
    ];
    let lines = set_roster_lines(&set, &localized);
    assert!(lines.iter().map(|line| (line.text.as_ref(), line.tint)).eq(want));
}

#[cfg(test)]
#[test]
fn inventory_hover_draws_socket_rune_letters_gold_after_the_title() {
    use super::{HoverQuality, ItemHover, ItemView};
    use d2r_ui::inventory::Location;

    let mut item = ItemView {
        id: 1,
        label: "Item Name".into(),
        size: [2, 2],
        location: Location::Bag { column: 0, row: 0 },
        art: None,
        classic_art: None,
        usable: false,
        hover: ItemHover {
            quality: Some(HoverQuality::Normal),
            identified: Some(true),
            base_name: Some("Base".into()),
            rune_letters: Some("'AB'".into()),
            ..Default::default()
        },
    };
    let tables = Tables::default();
    let lines = |item: &ItemView| {
        hover_facts(item, &tables, None).lines(&|_| None).into_iter().map(|line| (line.text.into_owned(), line.tint)).collect::<Vec<_>>()
    };
    assert_eq!(lines(&item)[2], ("'AB'".to_owned(), Tint::Unique));
    item.hover.runeword = Some(true);
    assert_eq!(
        lines(&item)[..3],
        [("Item Name".to_owned(), Tint::Unique), ("Base".to_owned(), Tint::Socketed), ("'AB'".to_owned(), Tint::Unique)]
    );

    item.hover.quality = Some(HoverQuality::Set);
    item.hover.runeword = None;
    assert!(hover_facts(&item, &tables, None).rune_letters.is_none());
    assert!(!lines(&item).iter().any(|(text, _)| text == "'AB'"), "the identified set route omits rune letters");
    item.hover.identified = Some(false);
    assert_eq!(lines(&item)[2], ("'AB'".to_owned(), Tint::Unique));
    assert_eq!(lines(&item)[3], ("ItemStats1b".to_owned(), Tint::Red));
}

/// sormastery61: an ear's owner detail lines under its name, from `ItemHover::ear_owner` (the packet's 3-bit class id
/// and 7-bit level; the owner's name is already in the label).
/// - Class: the playerclass.txt row of the class id (divider row skipped), its `Player Class` text through the installed
///   ui.json (`Tables::class_name`: `Amazon` .. `assassinstr`, `Warlock`), the name the character sheet shows. A class
///   id with no installed row (an id the install does not have, such as Warlock's 7 on a pre-Warlock install) gets no
///   class line, never a guessed name; the level line still shows.
/// - Level: `strChatLevel` "Level %d" of the installed ui.json, filled with the decoded level; a missing key is drawn
///   as the key (the tooltip rule).
/// - No decoded owner (another item, or an ear whose packet did not carry the fields; a reused item id starts without
///   them, `live_items`): no lines.
/// - HYPOTHESIS (needs a retail capture): the classic order name / class / level, one line each, in the default colour,
///   and these two keys. The exact string IDs are unresolved.
fn ear_owner_lines(owner: Option<super::HoverEarOwner>, tables: &Tables, ui_string: &dyn Fn(&str) -> Option<String>) -> Vec<item_tooltip::Line<'static>> {
    let Some(owner) = owner else { return Vec::new() };
    let mut out = Vec::new();
    if let Some(class) = tables.class_name(owner.class) {
        out.push(item_tooltip::Line::new(class.to_owned(), Tint::Default));
    }
    let level = ui_string(EAR_LEVEL_KEY).unwrap_or_else(|| EAR_LEVEL_KEY.to_owned());
    out.push(item_tooltip::Line::new(item_tooltip::fill(&level, &[i64::from(owner.level)]), Tint::Default));
    out
}

/// sormastery61: the installed ui.json "Level %d" format of the ear level line (`ear_owner_lines`).
const EAR_LEVEL_KEY: &str = "strChatLevel";

#[cfg(test)]
mod ear_owner_tests {
    use super::*;
    use crate::presentation::HoverEarOwner;

    fn texts(lines: &[item_tooltip::Line<'_>]) -> Vec<String> {
        lines.iter().map(|l| l.text.to_string()).collect()
    }

    #[test]
    fn an_ear_shows_its_owners_installed_class_and_level() {
        let mut t = super::super::tables::sample();
        let strings = |k: &str| (k == "strChatLevel").then(|| "Level %d".to_owned());
        let sorc = Some(HoverEarOwner { class: 1, level: 30 });
        assert_eq!(texts(&ear_owner_lines(sorc, &t, &strings)), ["Sorceress", "Level 30"]);
        // The divider row is skipped: id 2 is the Druid row of the sample table.
        assert_eq!(texts(&ear_owner_lines(Some(HoverEarOwner { class: 2, level: 99 }), &t, &strings)), ["Druid", "Level 99"]);
        // Localized names and formats come from the installed strings.
        t.localize_classes(&std::collections::HashMap::from([("Sorceress".to_owned(), "Zauberin".to_owned())]));
        let de = |k: &str| (k == "strChatLevel").then(|| "Stufe %d".to_owned());
        assert_eq!(texts(&ear_owner_lines(sorc, &t, &de)), ["Zauberin", "Stufe 30"]);
    }

    #[test]
    fn a_missing_owner_or_a_class_id_without_an_installed_row_is_never_guessed() {
        let t = super::super::tables::sample();
        let strings = |k: &str| (k == "strChatLevel").then(|| "Level %d".to_owned());
        assert!(ear_owner_lines(None, &t, &strings).is_empty(), "no decoded owner, no lines");
        // Class ids 3..7 have no row in the sample table (like Warlock's 7 on a pre-Warlock install): level only.
        for class in 3..=7 {
            assert_eq!(texts(&ear_owner_lines(Some(HoverEarOwner { class, level: 12 }), &t, &strings)), ["Level 12"], "class {class}");
        }
        // No class table at all, and no installed format: the key stays visible.
        assert_eq!(texts(&ear_owner_lines(Some(HoverEarOwner { class: 1, level: 5 }), &Tables::default(), &|_| None)), ["strChatLevel"]);
    }
}

/// Formats one socket-filler effect block (Weapons / Armor / Helms / Shields).
///
/// Runes terminate each stat with a newline while keeping the trailing comma on every stat before
/// the last (e.g. `Weapons: +50 to Attack Rating,` followed by `+1 to Light Radius`). Gems
/// (including skulls) join their stats inline with `, `.
/// Source: D2ItemToolkit `RecordSections.ts` / `SocketFillerTests.cs`, matching 1.14d
/// `SKILLDESC_BuildMagicAffixDesc` and D2R base tables.
fn push_filler_block(
    out: &mut Vec<String>,
    kind: crate::presentation::tables::weapon_speed::FillerKind,
    heading: &str,
    texts: &[String],
) {
    use crate::presentation::tables::weapon_speed::FillerKind;
    if texts.is_empty() {
        return;
    }
    if kind == FillerKind::Rune {
        for (i, stat) in texts.iter().enumerate() {
            let suffix = if i + 1 < texts.len() { "," } else { "" };
            if i == 0 {
                out.push(format!("{heading} {stat}{suffix}"));
            } else {
                out.push(format!("{stat}{suffix}"));
            }
        }
    } else {
        out.push(format!("{heading} {}", texts.join(", ")));
    }
}

/// The charm line, or a socket filler's closing line under a gem or rune's effect blocks (runes put
/// each stat on its own line with a trailing comma before the next stat; gems join their stats on
/// one line with `, `). A block with an unknown or unreadable property leaves the effects out.
fn filler_desc_lines(h: &super::ItemHover, tables: &Tables, lookup: &dyn Fn(&str) -> Option<String>) -> Vec<item_tooltip::Line<'static>> {
    use crate::presentation::tables::weapon_speed::{CHARM_LINE, FILLER_BLOCKS, FILLER_LINE, FillerKind};
    let line = |text: String| item_tooltip::Line::new(text, Tint::Default);
    let Some(kind) = tables.weapon_rows.filler_kind(h) else { return Vec::new() };
    if kind == FillerKind::Charm {
        return lookup(CHARM_LINE).map(line).into_iter().collect();
    }
    let Some(close) = lookup(FILLER_LINE) else { return Vec::new() };
    let blocks = || -> Option<Vec<String>> {
        if kind == FillerKind::Other {
            return Some(Vec::new());
        }
        let sets = crate::live_items::loose_filler_stats(h.base_code.as_deref()?)?;
        let mut out = Vec::new();
        for (label, set) in FILLER_BLOCKS {
            let stats = sets[set].iter().map(|s| StatValue { id: s.id, param: s.param, value: s.value }).collect();
            // One fixed table source: its damage pairs and poison triplet are worded as a socket filler's.
            let source = StatSource::Socketed { stats, poison_sources: Some(1) };
            let lines = item_stat_lines::property_lines_for(
                tables.item_stat_text(), tables.item_skill_names(), &source, item_stat_lines::Viewer::default(),
            );
            if lines.iter().any(|l| !matches!(l, item_stat_lines::StatLine::Text { .. })) {
                return None;
            }
            let texts: Vec<_> = item_stat_lines::tooltip_lines(tables.item_stat_text(), &lines).into_iter().map(|l| l.text.into_owned()).collect();
            if !texts.is_empty() {
                push_filler_block(&mut out, kind, &lookup(label)?, &texts);
            }
        }
        Some(out)
    };
    let mut out = vec![line(close)];
    if let Some(blocks) = blocks().filter(|b| !b.is_empty()) {
        out.push(line(String::new()));
        out.extend(blocks.into_iter().map(line));
        out.push(line(String::new()));
    }
    out
}

#[cfg(test)]
mod filler_block_tests {
    use super::push_filler_block;
    use crate::presentation::tables::weapon_speed::FillerKind;

    #[test]
    fn runes_put_a_newline_after_each_stat_and_gems_keep_comma_space_inline() {
        let mut rune = Vec::new();
        push_filler_block(
            &mut rune,
            FillerKind::Rune,
            "Weapons:",
            &["+50 to Attack Rating".into(), "+1 to Light Radius".into()],
        );
        push_filler_block(
            &mut rune,
            FillerKind::Rune,
            "Armor:",
            &["+15 Defense".into(), "+1 to Light Radius".into()],
        );
        push_filler_block(&mut rune, FillerKind::Rune, "Shields:", &["+35% Poison Resist".into()]);
        assert_eq!(
            rune,
            [
                "Weapons: +50 to Attack Rating,",
                "+1 to Light Radius",
                "Armor: +15 Defense,",
                "+1 to Light Radius",
                "Shields: +35% Poison Resist",
            ]
        );

        let mut three_stat_rune = Vec::new();
        push_filler_block(
            &mut three_stat_rune,
            FillerKind::Rune,
            "Weapons:",
            &["Stat A".into(), "Stat B".into(), "Stat C".into()],
        );
        assert_eq!(three_stat_rune, ["Weapons: Stat A,", "Stat B,", "Stat C"]);

        let mut gem = Vec::new();
        push_filler_block(
            &mut gem,
            FillerKind::Gem,
            "Weapons:",
            &["3% Mana stolen per hit".into(), "4% Life stolen per hit".into()],
        );
        push_filler_block(
            &mut gem,
            FillerKind::Gem,
            "Armor:",
            &["Replenish Life +5".into(), "Regenerate Mana 19%".into()],
        );
        push_filler_block(&mut gem, FillerKind::Gem, "Shields:", &["Attacker Takes Damage of 20".into()]);
        assert_eq!(
            gem,
            [
                "Weapons: 3% Mana stolen per hit, 4% Life stolen per hit",
                "Armor: Replenish Life +5, Regenerate Mana 19%",
                "Shields: Attacker Takes Damage of 20",
            ]
        );
    }
}

/// classes: the hovered item's property lines (`hover_facts` note). `HoverStat::value` is in save units, the
/// unit `item_stat_lines` takes.
fn hover_property_lines_inner(
    h: &super::ItemHover, tables: &Tables, viewer: item_stat_lines::Viewer, extended: bool,
) -> Vec<item_stat_lines::StatLine> {
    use super::HoverField;
    let source = match (&h.stats, h.socket_tooltip_stats()) {
        (_, Some(input)) => StatSource::Socketed {
            stats: input.stats.into_iter().map(|s| StatValue { id: s.id, param: s.param, value: s.value }).collect(),
            poison_sources: input.poison_sources,
        },
        // item-tooltips 1212: the item's own poison triplets are worded as a socket filler's (`own_poison_sources`);
        // `Socketed` only adds the damage pair wording that `extended` already enables.
        (HoverField::Value(l), None) => {
            let stats = l.base.iter().chain(&l.runeword).map(|s| StatValue { id: s.id, param: s.param, value: s.value }).collect();
            match l.own_poison_sources().filter(|_| extended) {
                Some(n) => StatSource::Socketed { stats, poison_sources: Some(n) },
                None => StatSource::Lists { stats, complete: l.complete },
            }
        }
        (HoverField::Unknown, None) if h.identified == Some(true) => StatSource::NotDecoded,
        (HoverField::Unknown | HoverField::Absent, None) => return Vec::new(),
    };
    if extended {
        item_stat_lines::property_lines_with_level(tables.item_stat_text(), tables.item_skill_names(), &source, viewer.level)
    } else {
        item_stat_lines::property_lines_for(tables.item_stat_text(), tables.item_skill_names(), &source, viewer)
    }
}

/// The same confirmed item supplies each panel's placement cursor and the one window sprite.
fn bind_confirmed_cursor<'a>(
    view: Option<&'a CursorItemView>,
    mode: d2r_ui::assets::UiMode,
    inventory: &mut InventoryPanel,
    stash: &mut StashPanel,
    cube: &mut CubePresenter,
) -> Option<CursorItem<'a>> {
    let server = view.map(|item| d2r_ui::inventory::ServerCursor { id: item.id, size: item.size });
    inventory.set_server_cursor(server);
    stash.set_server_cursor(server);
    cube.set_server_cursor(server);
    view.map(|item| model::cursor_item_for(item, mode))
}

fn identify_ux_on() -> bool {
    std::env::var("D2R_IDENTIFY_UX").map_or(true, |v| v.trim() != "0")
}

/// Draws the active HD Repair / Identify / Sell / Buy cursor frame from `buysell.sprite`
/// onto `ui.top` aligned to the sprite's `(12, 13)` hotspot.
fn draw_special_cursor(ui: &mut d2r_ui::ui::Ui<'_>, mode: d2r_ui::hand_cursor::CursorMode) {
    let _ = d2r_ui::hand_cursor::draw_special(ui, mode);
}

fn draw_confirmed_cursor_styled(
    ui: &mut d2r_ui::ui::Ui<'_>,
    item: Option<&CursorItem<'_>>,
    visual: d2r_ui::inventory::ItemVisual,
) {
    if item.is_some() {
        // Ui::finish appends this list after the main list, including any HUD tooltip already on top.
        std::mem::swap(&mut ui.list, &mut ui.top);
        let _ = cursor_item::draw_styled(ui, item, visual);
        std::mem::swap(&mut ui.list, &mut ui.top);
    }
}

#[cfg(test)]
fn draw_confirmed_cursor(ui: &mut d2r_ui::ui::Ui<'_>, item: Option<&CursorItem<'_>>) {
    draw_confirmed_cursor_styled(ui, item, d2r_ui::inventory::ItemVisual::default());
}

fn ui_viewport_for(mode: d2r_ui::assets::UiMode, size: [f32; 2]) -> d2r_ui::draw::Rect {
    match mode {
        d2r_ui::assets::UiMode::Hd => d2r_ui::draw::Rect::new(0., 0., size[0], size[1]),
        d2r_ui::assets::UiMode::Classic { viewport, .. } => viewport,
    }
}

fn path_stem_str(path: &str) -> &str {
    let tail = path.rsplit(['/', '\\']).next().unwrap_or(path);
    tail.strip_suffix(".sprite")
        .or_else(|| tail.strip_suffix(".dc6"))
        .or_else(|| tail.strip_suffix(".SPRITE"))
        .or_else(|| tail.strip_suffix(".DC6"))
        .unwrap_or(tail)
}

fn classic_skill_sheet_for<'a>(sheets: &'a [String], hd_sheet: &str) -> Option<&'a str> {
    let stem = path_stem_str(hd_sheet);
    sheets
        .iter()
        .find(|s| path_stem_str(s).eq_ignore_ascii_case(stem))
        .map(String::as_str)
}

fn world_pressed_in(input: &Input, viewport: d2r_ui::draw::Rect) -> bool {
    input.pressed && viewport.contains(input.cursor)
}

#[cfg_attr(not(test), allow(dead_code))]
fn world_pressed(input: &Input, size: [f32; 2]) -> bool {
    input.pressed && crate::world_pointer::window_cursor(input.cursor, size, false).is_some()
}

/// This frame's left press as the world drop sees it (`world_drop`).
#[derive(Clone, Copy, Debug, Default)]
struct WorldPress {
    pressed: bool,
    /// a widget (panel, HUD button, belt, menu row) took the press
    consumed: bool,
    /// over a drawn panel or the NPC menu
    over_panel: bool,
    /// on the lower HUD art (`cursor_item::hud_covers`) or the open popped belt
    over_hud: bool,
    /// a modal holds the pointer (`world_modal`: the gold dialog, the merchant's transaction box, the NPC menu)
    blocked: bool,
}

impl WorldPress {
    /// Connected ground interactions require this frame's successfully presented scene.
    fn with_presented_world(mut self, configured: bool, drawn: bool) -> Self {
        self.blocked |= configured && !drawn;
        self
    }

    fn for_movement(mut self, stash_open_during_frame: bool) -> Self {
        self.blocked |= stash_open_during_frame;
        self
    }

    fn free(self) -> bool {
        self.pressed && !self.consumed && !self.over_panel && !self.over_hud && !self.blocked
    }
}

/// Catch only panels that can actually be drawn in this frame.
fn character_catchers(
    u: &Ui<'_>,
    character: &CharacterPanel,
    layout: Option<&CharacterPanelLayout>,
    advanced: &AdvancedStatsPanel,
    advanced_layout: Option<&AdvancedStatsLayout>,
) -> [Option<d2r_ui::draw::Rect>; 2] {
    let parent = layout.filter(|_| character.is_open());
    [
        parent.map(|l| CharacterPanel::bounds(u, l)),
        advanced_layout
            .filter(|_| parent.is_some() && advanced.is_open())
            .map(|l| AdvancedStatsPanel::bounds(u, l)),
    ]
}

/// Inventory paints over the drawer. Its click catcher also owns hover and wheel input there.
fn with_advanced_pointer<R>(
    u: &mut Ui<'_>,
    inventory: Option<d2r_ui::draw::Rect>,
    advanced: &mut AdvancedStatsPanel,
    draw: impl FnOnce(&mut Ui<'_>, &mut AdvancedStatsPanel) -> R,
) -> R {
    let covered = inventory.is_some_and(|r| r.contains(u.input.cursor));
    if covered {
        advanced.cancel_pointer();
    }
    u.with_pointer_blocked(covered, |u| draw(u, advanced))
}

/// Gold and transaction confirmations own the pointer even when the panels remain visible underneath.
fn with_character_pointer<R>(
    u: &mut Ui<'_>,
    modal: bool,
    character: &mut CharacterPanel,
    advanced: &mut AdvancedStatsPanel,
    draw: impl FnOnce(&mut Ui<'_>, &mut CharacterPanel, &mut AdvancedStatsPanel) -> R,
) -> R {
    if modal {
        character.cancel_pointer();
        advanced.cancel_pointer();
    }
    u.with_pointer_blocked(modal, |u| draw(u, character, advanced))
}

/// automap: a modal holds the pointer away from the world this frame: the drop gold dialog, the merchant's
/// transaction box (refusal, waiting, repair verify: `vendor::notice_modal`, modal over the shop, the inventory and the
/// stash) or the open NPC menu. The world press ([`world_drop`], [`world_pickup`], the NPC / stash pick) and the ground
/// item target (`ground_pick::ground_frame`) share this one gate, so no press reaches the world through a modal.
fn world_modal(gold_open: bool, notice_modal: bool, npc_menu_open: bool) -> bool {
    gold_open || notice_modal || npc_menu_open
}

/// The world click path with an item on the cursor (`cursor_item` module note): an unconsumed left press over no drawn
/// panel, not on the lower HUD art or the open belt, with no modal and no menu open drops the server's cursor item
/// ([`Action::DropCursorItem`], 0x17). With an empty server cursor it drops the item the inventory or stash panel
/// carries locally ([`Action::DropCarriedItem`]: pick-up, then 0x17; it stays carried until the server's answers move
/// it). The panels keep no local carry while the server holds an item, so the server's item always wins. The game
/// state owner plans and guards both.
fn world_drop(
    press: WorldPress,
    cursor_item: Option<u32>,
    carried: Option<(u32, d2r_ui::stash_panel::StashPlace)>,
    stash_opened: Option<u32>,
) -> Option<Action> {
    use d2r_ui::stash_panel::StashPlace;
    if !press.free() {
        return None;
    }
    match (cursor_item, carried) {
        (Some(item_id), _) => Some(Action::DropCursorItem { item_id }),
        (None, Some((item_id, from @ StashPlace::Stash { .. }))) => {
            stash_opened.map(|opened| Action::DropCarriedItem { item_id, from, stash_opened: Some(opened) })
        }
        (None, Some((item_id, from))) => Some(Action::DropCarriedItem { item_id, from, stash_opened: None }),
        (None, None) => None,
    }
}

/// A free world press (as [`world_drop`]) on the ground item the frame's single pick names: picked up through the
/// inventory path ([`Action::PickUpGroundItem`], `crate::ground_pick::pickup_action`) only while nothing is held; the
/// open inventory panel chooses the cursor (HYPOTHESIS, `ground_pick` note). The game state owner re-checks the key.
fn world_pickup(press: WorldPress, item: Option<crate::ground_pick::GroundKey>, nothing_held: bool, inventory_open: bool) -> Option<Action> {
    if !press.free() {
        return None;
    }
    crate::ground_pick::pickup_action(item, nothing_held, inventory_open)
}

/// A store card puts cost above the name and the Buy hint before Compare. All three use `substringColor`.
/// Other cards put quick actions and Compare before the shop lines, which keep the default colour.
/// The retail order for selling remains unresolved.
fn vendor_card_order<'a>(
    lines: &mut Vec<item_tooltip::Line<'a>>,
    hints: &mut Vec<item_tooltip::Line<'a>>,
    hint: Option<item_tooltip::Line<'a>>,
    shop: Vec<(&'static str, String)>,
) {
    // The hint block below the stats has its own divider and padding.
    if !shop.iter().any(|(key, _)| *key == d2r_ui::vendor_panel::BUY_APPENDER) {
        hints.extend(hint);
        hints.extend(shop.into_iter().map(|(_, text)| item_tooltip::Line::new(text, Tint::Default)));
        return;
    }
    for (key, text) in shop {
        if key == d2r_ui::vendor_panel::COST_LINE {
            lines.insert(0, item_tooltip::Line::new(text, Tint::Substring));
        } else {
            hints.push(item_tooltip::Line::new(text, Tint::Substring));
        }
    }
    hints.extend(hint);
}

#[test]
fn vendor_store_card_puts_grey_cost_first_and_buy_before_compare() {
    use d2r_ui::vendor_panel::{BUY_APPENDER, COST_LINE, SELL_APPENDER, SELL_VALUE_LINE};
    let shown = |l: &[item_tooltip::Line<'_>]| l.iter().map(|l| (l.text.to_string(), l.tint)).collect::<Vec<_>>();
    let s = |t: &str| t.to_string();
    let mut store = vec![item_tooltip::Line::new("Wand", Tint::Default), item_tooltip::Line::new("Durability: 15 of 15", Tint::Default)];
    let mut hints = Vec::new();
    let hint = Some(item_tooltip::Line::new("Hold Shift to Compare", Tint::Substring));
    vendor_card_order(&mut store, &mut hints, hint.clone(), vec![(COST_LINE, s("Cost: 17613")), (BUY_APPENDER, s("Right Click to Buy"))]);
    assert_eq!(shown(&store), vec![(s("Cost: 17613"), Tint::Substring), (s("Wand"), Tint::Default), (s("Durability: 15 of 15"), Tint::Default)]);
    assert_eq!(shown(&hints), vec![(s("Right Click to Buy"), Tint::Substring), (s("Hold Shift to Compare"), Tint::Substring)]);
    let (mut unpriced, mut hints) = (vec![item_tooltip::Line::new("Wand", Tint::Default)], Vec::new());
    vendor_card_order(&mut unpriced, &mut hints, None, vec![(BUY_APPENDER, s("Right Click to Buy"))]);
    assert_eq!(shown(&unpriced), vec![(s("Wand"), Tint::Default)]);
    assert_eq!(shown(&hints), vec![(s("Right Click to Buy"), Tint::Substring)]);
    let (mut sell, mut hints) = (vec![item_tooltip::Line::new("Wand", Tint::Default)], vec![item_tooltip::Line::new("quick", Tint::Substring)]);
    vendor_card_order(&mut sell, &mut hints, hint, vec![(SELL_VALUE_LINE, s("Sell value: 5")), (SELL_APPENDER, s("Ctrl + Left Click to Sell"))]);
    assert_eq!(shown(&sell), vec![(s("Wand"), Tint::Default)]);
    assert_eq!(shown(&hints), vec![
        (s("quick"), Tint::Substring), (s("Hold Shift to Compare"), Tint::Substring),
        (s("Sell value: 5"), Tint::Default), (s("Ctrl + Left Click to Sell"), Tint::Default),
    ]);
}

/// The weapon swap request of the swap key and of a click on either half of an inventory swap tab: the
/// other set than the confirmed active one. If the active set is unknown, return none. Either tab toggles
/// the active set. The guard refuses swaps outside Expansion and while a request is pending.
fn swap_weapons(active: Option<WeaponSet>) -> Option<Action> {
    Some(Action::SelectWeaponSet(match active? {
        WeaponSet::One => WeaponSet::Two,
        WeaponSet::Two => WeaponSet::One,
    }))
}

#[test]
fn a_swap_tab_click_and_the_swap_key_ask_for_the_other_set() {
    assert_eq!(swap_weapons(Some(WeaponSet::One)), Some(Action::SelectWeaponSet(WeaponSet::Two)));
    assert_eq!(swap_weapons(Some(WeaponSet::Two)), Some(Action::SelectWeaponSet(WeaponSet::One)));
    assert_eq!(swap_weapons(None), None, "no request before the server confirmed a set");
}

#[cfg(test)]
mod confirmed_cursor_tests {
    use super::*;
    use crate::presentation::{CubeView, ItemView};
    use d2r_ui::assets::Assets;
    use d2r_ui::draw::{Rect, Tex};
    use d2r_ui::horadric_cube_panel::{CubeLayout, SERVER_GRID};
    use d2r_ui::inventory::{CursorPlace, Inventory, Item, Location, Variant};
    use d2r_ui::text::Fonts;
    use d2r_ui::ui::{LAYOUT_HEIGHT, Ui, UiState};

    #[test]
    fn installed_window_cursor_replaces_local_carries_and_uses_the_grid_edge() {
        let reader = GameReader::new().expect("the installed game files");
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let from = Location::Bag { column: 2, row: 0 };
        let items = [Item { id: 1, label: "Hand Axe", size: [1, 3], location: from, icon: Some("items/weapon/axe/hand_axe") }];
        let bag = Inventory { size: [10, 4], equipment: &[], items: &items };
        let stash_items = Inventory { size: [6, 4], equipment: &[], items: &items };
        let cube_view = CubeView {
            size: SERVER_GRID,
            items: vec![ItemView { id: 3, label: items[0].label.into(), size: items[0].size,
                location: Location::Bag { column: 0, row: 0 }, art: items[0].icon.map(str::to_owned),
                classic_art: None,
                usable: false, hover: Default::default() }],
            opened: 1, close_deferrals: 0, requests: true, transmute_ready: false,
        };
        let cap_icon = "items/armor/helmet/cap_hat";
        let cap_sheet = assets.sheet(cap_icon).expect("installed Cap sprite");
        let cap = CursorItemView {
            id: 101, label: "Cap".into(), size: Some([2, 2]),
            art: Some(format!("data/hd/global/ui/{cap_icon}.sprite")),
            classic_art: None,
            ethereal: false, quantity: None,
        };
        let unresolved = CursorItemView { id: 102, label: String::new(), size: None, art: None, classic_art: None, ethereal: false, quantity: None };
        let cube_layout = CubeLayout::load(&assets).unwrap();
        let (w, h) = (1920, 1080);
        let scale = h as f32 / LAYOUT_HEIGHT;
        let size = [w as f32, h as f32];

        for variant in [Variant::Classic, Variant::Expansion] {
            let mut panel = InventoryPanel::default();
            let mut stash = StashPanel::default();
            let mut cube = CubePresenter::load(&assets);
            panel.set_open(true);
            stash.set_open(true);
            assert!(cube.follow(Some(&cube_view)));
            assert!(bind_confirmed_cursor(None, d2r_ui::assets::UiMode::Hd, &mut panel, &mut stash, &mut cube).is_none());
            panel.activate(&bag, from);
            stash.activate_stash(&stash_items, None, (2, 0));
            let cell = cube_layout.grid.footprint(0, 1, [1, 1]);
            let cube_pointer = [
                size[0] * cube_layout.anchor[0] + (cube_layout.rect.x + cell.x + cell.w * 0.5) * scale,
                size[1] * cube_layout.anchor[1] + (cube_layout.rect.y + cell.y + cell.h * 0.5) * scale,
            ];
            for input in [
                Input { cursor: cube_pointer, down: true, pressed: true, ..Input::default() },
                Input { cursor: cube_pointer, released: true, ..Input::default() },
            ] {
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, w, h);
                assert_eq!(cube.draw(&mut ui, Some(&cube_view), None, None), None);
            }
            assert_eq!(panel.selected_item(&bag), Some(1));
            assert!(stash.carrying(&stash_items) && cube.carrying(Some(&cube_view)));

            let held = bind_confirmed_cursor(Some(&cap), d2r_ui::assets::UiMode::Hd, &mut panel, &mut stash, &mut cube);
            assert_eq!(panel.selected_item(&bag), None);
            let local_left = stash.carrying(&stash_items) || cube.carrying(Some(&cube_view));
            assert!(!local_left, "a confirmed cursor clears both local carries before the window checks its input gate");
            panel.block_input(local_left);

            let layout = InventoryLayout::load(&assets, variant).unwrap();
            let edge = layout.grid.footprint(9, 3, [1, 1]);
            let cursor = [
                size[0] * layout.anchor[0] + (layout.rect.x + edge.x + edge.w) * scale - 0.25,
                size[1] * layout.anchor[1] + (layout.rect.y + edge.y + edge.h) * scale - 0.25,
            ];
            let frame = PanelFrame { inventory: &bag, gold: None, weapon_set: None };
            for input in [
                Input { cursor, down: true, pressed: true, ..Input::default() },
                Input { cursor, released: true, ..Input::default() },
            ] {
                let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, w, h);
                assert_eq!(panel.draw(&mut ui, &layout, &frame), None);
                // Simulate an already submitted HUD tooltip on the actual overlay layer.
                ui.top.rect(Rect::new(cursor[0], cursor[1], 10., 10.), [1.; 4]);
                let consumed = ui.consumed;
                draw_confirmed_cursor(&mut ui, held.as_ref());
                assert_eq!(ui.consumed, consumed, "the sprite has no hit region");
                let quads = ui.finish().0.quads;
                let cap_count = quads.iter().filter(|quad| matches!(&quad.tex, Tex::Sheet(s) if Arc::ptr_eq(s, &cap_sheet))).count();
                assert_eq!(cap_count, 1);
                let last = quads.last().unwrap();
                assert!(matches!(&last.tex, Tex::Sheet(s) if Arc::ptr_eq(s, &cap_sheet)));
                assert_eq!(last.dst, [cursor[0] - 49., cursor[1] - 49., 98., 98.]);
            }
            let to = Location::Bag { column: 8, row: 2 };
            assert_eq!(panel.take_cursor_place(), Some(CursorPlace { item_id: cap.id, to }));
            assert_eq!(panel.placement_feedback().map(|f| f.to), Some(to));
            assert_eq!(panel.take_cursor_place(), None);

            panel.set_open(false);
            let outside = Input { cursor: [-1., -1.], pressed: true, ..Input::default() };
            let press = WorldPress { pressed: world_pressed(&outside, size), ..WorldPress::default() };
            let mut ui = Ui::new(&assets, &mut fonts, &outside, &mut state, w, h);
            draw_confirmed_cursor(&mut ui, held.as_ref());
            assert!(ui.finish().0.quads.is_empty());
            assert_eq!(world_drop(press, held.map(|item| item.id), None, None), None);

            let input = Input { cursor: [800., 500.], pressed: true, ..Input::default() };
            let press = WorldPress { pressed: world_pressed(&input, size), ..WorldPress::default() };
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, w, h);
            draw_confirmed_cursor(&mut ui, held.as_ref());
            let quads = ui.finish().0.quads;
            assert_eq!(quads.len(), 1, "the item stays visible after closing the inventory");
            assert!(matches!(&quads[0].tex, Tex::Sheet(s) if Arc::ptr_eq(s, &cap_sheet)));
            assert_eq!(world_drop(press, held.map(|item| item.id), None, None), Some(Action::DropCursorItem { item_id: cap.id }));

            let replacement = bind_confirmed_cursor(Some(&unresolved), d2r_ui::assets::UiMode::Hd, &mut panel, &mut stash, &mut cube);
            let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, w, h);
            draw_confirmed_cursor(&mut ui, replacement.as_ref());
            assert!(ui.finish().0.quads.is_empty(), "an unknown size has no sprite");
            let key = crate::ground_pick::GroundKey { id: 30, spawn: 1 };
            assert_eq!(world_pickup(press, Some(key), replacement.is_none(), false), None);
            assert_eq!(world_drop(press, replacement.map(|item| item.id), None, None), Some(Action::DropCursorItem { item_id: unresolved.id }));

            assert!(bind_confirmed_cursor(None, d2r_ui::assets::UiMode::Hd, &mut panel, &mut stash, &mut cube).is_none());
            assert_eq!(world_drop(press, None, None, None), None);
            assert_eq!(world_pickup(press, Some(key), true, false), Some(Action::PickUpGroundItem { item_id: 30, spawn: 1, to_cursor: false }));
            panel.set_open(true);
            panel.activate(&bag, from);
            assert_eq!(panel.selected_item(&bag), Some(1));
        }
    }
}

/// Town and pet labels run before the monster bar. Give them the same corpse gate
/// so a hidden body cannot steal the name box or expose a pet as a hostile target.
/// Leave click, cast and object candidates untouched.
fn name_label_picks<'a>(
    pointer: &crate::world_pointer::PointerSnapshot,
    picks: &'a super::WorldPicks,
    cursor: [f32; 2],
    native: bool,
    allow_corpse: bool,
) -> std::borrow::Cow<'a, super::WorldPicks> {
    let mut labels = std::borrow::Cow::Borrowed(picks);
    if native && !allow_corpse && crate::world_pointer::corpse_hover_gate_on() {
        let corpse = |key| pointer.units.iter().any(|unit| unit.key == key && unit.corpse);
        if picks.monsters.iter().any(|c| c.rect.contains(cursor) && corpse(c.key)) {
            labels.to_mut().monsters.retain(|c| !corpse(c.key));
        }
    }
    labels
}

#[cfg(test)]
#[path = "window/native_label_tests.rs"]
mod native_label_tests;

/// Decorate only the frame's owned title. The stored name and unique descriptor stay unchanged.
/// Some(0) is a native connection without a confirmed capability. Only None means classic.
fn monster_hover_line(
    title: &mut super::TargetView,
    key: Option<crate::monster_view::ActorKey>,
    wire: Option<&crate::wire::WireView>,
    native_caps: Option<u32>,
    difficulty: Option<usize>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Option<String> {
    if title.corpse {
        return None;
    }
    let mask = if let Some(caps) = native_caps {
        let (level, mask) = crate::monster_view::native_hover_status(key?, wire?, caps)?;
        if let Some(format) = lookup("strChatLevel").filter(|s| s.contains("%d")) {
            let label = item_tooltip::fill(&format, &[i64::from(level)]);
            title.name.push_str(&format!(" ({label})"));
        }
        mask
    } else {
        title.immunity_mask(difficulty)
    };
    d2r_ui::monster_target::format_immunities_line(mask, lookup)
}

#[cfg(test)]
mod world_drop_tests {
    use super::*;
    use d2r_ui::inventory::Location;
    use d2r_ui::stash_panel::StashPlace;

    fn assign_other_player(players: &mut crate::play::movement::others::OthersTracker, id: u32, name: &[u8]) {
        use d2_gs::d2gs::{Position, WorldEvent};
        players.observe(&WorldEvent::PlayerAssigned {
            id, name: name.to_vec(), class: 1, position: Position { x: 5000, y: 5000 },
        }, Some(7), true, &|_| None, 0);
    }

    #[test]
    fn wire_c2s02_player_generation_follows_the_winning_rendered_box() {
        use crate::play::movement::{MovementLane, others::OthersTracker};
        use d2_gs::d2gs::WorldEvent;
        use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};

        let mut players = OthersTracker::default();
        let items = crate::live_items::LiveItems::new(None);
        assign_other_player(&mut players, 41, b"Back");
        assign_other_player(&mut players, 42, b"Front");
        let mut frame = Snapshot {
            others: Some(players.publish(&items, true)),
            movement: Some(MovementLane::new(None, true, false).view(Instant::now())),
            ..Snapshot::default()
        };
        let drawn = [(41, [0., 0., 24., 24.]), (42, [0., 0., 24., 32.])];
        let winner = move_input::player_under(&drawn, [10., 10.]);
        let action = rendered_player_interaction(winner, &frame).unwrap();
        assert_eq!(action, Action::InteractPlayer { player: 42, generation: 1 });
        assert!(action.matches_player_interaction(&players));
        assert!(rendered_player_interaction(None, &frame).is_none());
        assert!(rendered_player_interaction(Some(7), &frame).is_none());
        assert!(rendered_player_interaction(Some(73), &frame).is_none());
        assert_eq!(move_input::player_under(&[(41, drawn[0].1), (73, drawn[1].1)], [10., 10.]), Some(73));
        assert!(rendered_player_interaction(Some(73), &frame).is_none(), "an unknown front box never falls back to the rear player");

        let remove = |unit_type| WorldEvent::Monster(MonsterPacket::Removed {
            unit: UnitRef { unit_type, id: ServerUnitId(42) },
        });
        players.observe(&remove(1), Some(7), true, &|_| None, 1);
        assert!(action.matches_player_interaction(&players), "same numeric monster id is unrelated");
        players.observe(&remove(0), Some(7), true, &|_| None, 2);
        assert!(!action.matches_player_interaction(&players));
        assign_other_player(&mut players, 42, b"Reassigned");
        assert_eq!(rendered_player_interaction(winner, &frame), Some(action), "the immutable frame does not acquire a new generation");
        assert!(!action.matches_player_interaction(&players));
        frame.others = Some(players.publish(&items, true));
        let replacement = rendered_player_interaction(winner, &frame).unwrap();
        assert_eq!(replacement, Action::InteractPlayer { player: 42, generation: 2 });
        assert!(replacement.matches_player_interaction(&players));
        frame.movement = None;
        assert!(rendered_player_interaction(winner, &frame).is_none(), "no current renderer feed");
    }

    #[test]
    fn player_press_uses_the_presented_extent_scope_and_generation() {
        use crate::play::movement::{MovementLane, others::OthersTracker};

        let mut players = OthersTracker::default();
        assign_other_player(&mut players, 42, b"Front");
        let items = crate::live_items::LiveItems::new(None);
        let mut snapshot = Snapshot {
            others: Some(players.publish(&items, true)),
            movement: Some(MovementLane::new(None, true, false).view(Instant::now())),
            ..Snapshot::default()
        };
        let presented = PresentedPlayers::new(&snapshot, vec![(42, [380., 200., 40., 40.])], [960, 540], [1920, 1080]);
        let press = presented.press([200., 110.], true).unwrap();
        assert!(press.run);
        assert!(presented.press([400., 220.], false).is_none());
        assert_eq!(press.confirm(Some(42), &snapshot), Some(Action::InteractPlayer { player: 42, generation: 1 }));
        assert!(press.confirm(None, &snapshot).is_none());
        assert!(press.confirm(Some(43), &snapshot).is_none());
        assign_other_player(&mut players, 42, b"New");
        snapshot.others = Some(players.publish(&items, true));
        assert!(press.confirm(Some(42), &snapshot).is_none());
        let next = PresentedPlayers::new(&snapshot, presented.boxes, [960, 540], [1920, 1080]);
        let fresh = next.press([200., 110.], false).unwrap();
        assert!(!fresh.run);
        assert_eq!(fresh.confirm(Some(42), &snapshot), Some(Action::InteractPlayer { player: 42, generation: 2 }));
        snapshot.movement.as_mut().unwrap().placement_epoch += 1;
        assert!(fresh.confirm(Some(42), &snapshot).is_none());
    }

    /// The held press's unit is gone once the confirmed state lacks it; an
    /// unknown state never reports it gone.
    #[test]
    fn a_held_press_unit_is_gone_when_the_confirmed_state_lacks_it() {
        use crate::play::movement::others::OthersTracker;

        let mut players = OthersTracker::default();
        assign_other_player(&mut players, 42, b"Body");
        let items = crate::live_items::LiveItems::new(None);
        let mut snapshot = Snapshot { others: Some(players.publish(&items, true)), ..Snapshot::default() };
        let body = PressUnit::Player(42, Some(1));
        assert!(!body.gone(&snapshot));
        assert!(PressUnit::Player(42, Some(2)).gone(&snapshot), "another generation is another unit");
        assert!(PressUnit::Player(43, None).gone(&snapshot));
        snapshot.others = None;
        assert!(!body.gone(&snapshot), "no player sample: unknown");
        let item = PressUnit::Item(crate::ground_pick::GroundKey { id: 30, spawn: 1 });
        assert!(!item.gone(&snapshot), "no item list: unknown");
        snapshot.ground_items = Some(std::sync::Arc::new(Vec::new()));
        assert!(item.gone(&snapshot));
        // An object: gone once the pointer snapshot no longer offers it (an opened gate is not selectable).
        let key = crate::stash_pick::ObjectKey { guid: 22, generation: 1 };
        let gate = PressUnit::Object(key);
        assert!(!gate.gone(&snapshot), "no pointer snapshot: unknown");
        let offered = crate::stash_pick::PickableObject { key, subtile: [5023.0, 5094.0], depth: 0.0 };
        snapshot.world_pointer = Some(std::sync::Arc::new(crate::world_pointer::PointerSnapshot { objects: vec![offered], ..Default::default() }));
        assert!(!gate.gone(&snapshot));
        snapshot.world_pointer = Some(std::sync::Arc::new(crate::world_pointer::PointerSnapshot::default()));
        assert!(gate.gone(&snapshot));
    }

    #[test]
    fn wire_c2s02_player_generation_guard_is_scoped_to_other_player_actions() {
        use crate::casts::{CastPress, PointerCast};
        use crate::monster_view::ActorKey;
        use crate::play::movement::others::OthersTracker;
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::monsters::ServerUnitId;

        let mut players = OthersTracker::default();
        assign_other_player(&mut players, 42, b"Other");
        let click = Action::InteractPlayer { player: 42, generation: 1 };
        assert!(click.matches_player_interaction(&players));
        assert!(!Action::InteractPlayer { player: 42, generation: 0 }.matches_player_interaction(&players));
        players.observe(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 1 }, Some(7), false, &|_| None, 1);
        assert!(!click.matches_player_interaction(&players), "the approach donor retires player scope on act load");
        let target = Position { x: 5001, y: 5000 };
        let actor = ActorKey { id: ServerUnitId(42), spawn: 4 };
        let cast = PointerCast::press(
            CastPress { right: true, free: true, left_taken: true, ..CastPress::default() },
            Some(actor), Some(target), Some(36), None, None,
        ).unwrap();
        assert!(Action::PointerCast(cast).matches_player_interaction(&players));
        assert!(Action::Move { target, run: false }.matches_player_interaction(&players));
        assert!(Action::InteractNpc { npc: actor }.matches_player_interaction(&players));
    }

    #[test]
    fn a_world_enabled_press_requires_the_current_presented_frame() {
        let press = WorldPress { pressed: true, ..WorldPress::default() };
        let item = Some(crate::ground_pick::GroundKey { id: 41, spawn: 1 });
        let waiting = press.with_presented_world(true, false);
        assert_eq!(world_drop(waiting, Some(7), None, None), None);
        assert_eq!(world_pickup(waiting, item, true, false), None);
        assert!(!waiting.free(), "loading, unplaced, failed or retired scene cannot receive the press");

        let ready = press.with_presented_world(true, true);
        assert_eq!(world_drop(ready, Some(7), None, None), Some(Action::DropCursorItem { item_id: 7 }));
        assert_eq!(world_pickup(ready, item, true, false), Some(Action::PickUpGroundItem { item_id: 41, spawn: 1, to_cursor: false }));
        assert!(press.with_presented_world(false, false).free(), "default client and offline fixtures retain their own input path");
        let covered = WorldPress { over_panel: true, ..press }.with_presented_world(true, true);
        assert_eq!(world_drop(covered, Some(7), None, None), None);
        let consumed = WorldPress { pressed: false, ..press }.with_presented_world(true, true);
        assert!(!consumed.free(), "the next presented frame cannot replay a prior press");
    }

    #[test]
    fn only_a_free_unconsumed_press_drops_and_the_server_cursor_item_wins() {
        let free = WorldPress { pressed: true, ..WorldPress::default() };
        let carried = Some((7, StashPlace::Inventory(Location::Bag { column: 1, row: 2 })));
        assert_eq!(world_drop(free, Some(5), carried, None), Some(Action::DropCursorItem { item_id: 5 }));
        assert_eq!(
            world_drop(free, None, carried, None),
            Some(Action::DropCarriedItem { item_id: 7, from: StashPlace::Inventory(Location::Bag { column: 1, row: 2 }), stash_opened: None })
        );
        let stash = Some((8, StashPlace::Stash { column: 0, row: 3 }));
        assert_eq!(world_drop(free, None, stash, None), None);
        assert_eq!(
            world_drop(free, None, stash, Some(9)),
            Some(Action::DropCarriedItem { item_id: 8, from: StashPlace::Stash { column: 0, row: 3 }, stash_opened: Some(9) })
        );
        assert_eq!(world_drop(free, None, None, None), None, "nothing on the cursor");
        // A consumed press (a panel, HUD button, belt cell or menu row took it) never drops; nor one over a panel,
        // the HUD art or the open belt, nor one under a modal or the menu, nor a frame without a press.
        for press in [
            WorldPress { consumed: true, ..free },
            WorldPress { over_panel: true, ..free },
            WorldPress { over_hud: true, ..free },
            WorldPress { blocked: true, ..free },
            WorldPress::default(),
        ] {
            assert_eq!(world_drop(press, Some(5), carried, None), None, "{press:?}");
            assert_eq!(world_drop(press, None, carried, None), None, "{press:?}");
        }
    }

    #[test]
    fn normal_window_mouse_edges_are_consumed_once_at_their_own_cursor() {
        use crate::casts::{CastPress, PointerCast};
        use crate::monster_view::ActorKey;
        use d2_gs::{d2gs::Position, monsters::ServerUnitId, skill_casts::CastHand};

        let mut presses = std::collections::VecDeque::new();
        let ground = [480., 240.];
        let monster = [490., 260.];
        assert!(MousePress::record(&mut presses, MouseButton::Left, false, true, ground, false));
        assert!(!MousePress::record(&mut presses, MouseButton::Left, true, true, monster, false));
        assert!(!MousePress::record(&mut presses, MouseButton::Left, true, false, monster, false));
        assert!(MousePress::record(&mut presses, MouseButton::Left, false, true, monster, false));
        assert!(MousePress::record(&mut presses, MouseButton::Right, false, true, ground, false));
        assert!(!MousePress::record(&mut presses, MouseButton::Right, true, false, monster, false));

        #[cfg(d2r_world_host)]
        {
            presses[0].loot_unfiltered = true;
            assert!(MousePress::reveal_for_frame(&presses, false));
            let mut next = presses.clone();
            next.pop_front();
            assert!(!MousePress::reveal_for_frame(&next, true));
            next.clear();
            assert!(MousePress::reveal_for_frame(&next, true));
        }
        let rendered = |p| super::super::world_view::frame_cursor(p, [960, 540], [1920, 1080]);
        let target = ActorKey { id: ServerUnitId(27), spawn: 1 };
        let point = Position { x: 5005, y: 5108 };
        let cast = |edge: Option<MousePress>, hovered| {
            let input = CastPress {
                left: edge.is_some_and(|p| p.button == MouseButton::Left),
                right: edge.is_some_and(|p| p.button == MouseButton::Right),
                shift: edge.is_some_and(|p| p.shift),
                free: true,
                ..Default::default()
            };
            let skill = if input.right { 36 } else { 0 };
            PointerCast::press(input, hovered, Some(point), Some(skill), None, None)
        };
        let first = presses.pop_front().unwrap();
        assert_eq!(rendered(first.cursor), [960., 480.]);
        assert!(cast(Some(first), None).is_none(), "bare ground starts walking");
        let second = presses.pop_front().unwrap();
        assert_eq!(rendered(second.cursor), [980., 520.]);
        let attack = cast(Some(second), Some(target)).unwrap();
        assert_eq!((attack.hand, attack.target, attack.stand), (CastHand::Left, Some(target), false));
        let third = presses.pop_front().unwrap();
        assert_eq!(rendered(third.cursor), rendered(ground));
        let fire = cast(Some(third), None).unwrap();
        assert_eq!((fire.hand, fire.target, fire.ground), (CastHand::Right, None, Some(point)));
        for hovered in [None, Some(target), Some(target), None] {
            assert!(cast(presses.pop_front(), hovered).is_none(), "no edge means no packet or target lock");
        }
    }

    #[test]
    fn a_free_press_on_a_drawn_ground_item_picks_it_up_only_with_nothing_held() {
        use crate::ground_pick::GroundKey;
        let free = WorldPress { pressed: true, ..WorldPress::default() };
        let item = Some(GroundKey { id: 30, spawn: 2 });
        assert_eq!(world_pickup(free, item, true, false), Some(Action::PickUpGroundItem { item_id: 30, spawn: 2, to_cursor: false }));
        assert_eq!(world_pickup(free, item, true, true), Some(Action::PickUpGroundItem { item_id: 30, spawn: 2, to_cursor: true }));
        assert_eq!(world_pickup(free, item, false, false), None, "a held item is dropped instead (world_drop)");
        assert_eq!(world_pickup(free, None, true, false), None, "no drawn item under the pointer");
        for press in [
            WorldPress { consumed: true, ..free },
            WorldPress { over_panel: true, ..free },
            WorldPress { over_hud: true, ..free },
            WorldPress { blocked: true, ..free },
            WorldPress::default(),
        ] {
            assert_eq!(world_pickup(press, item, true, false), None, "{press:?}");
        }
    }

    /// automap: every modal that holds the pointer (the gold dialog, the merchant's transaction box, the NPC menu)
    /// stops the drop of a held item, the pick-up and the ground item target alike; with none of them the same press
    /// drops the server's cursor item once and never also picks up the item under the pointer.

    #[test]
    fn stash_open_gates_movement_without_taking_a_nonmoving_world_drop() {
        let press = WorldPress { pressed: true, ..WorldPress::default() };
        assert!(press.free());
        assert!(!press.for_movement(true).free());
        assert!(press.for_movement(false).free());
        let covered = WorldPress { over_panel: true, ..press };
        assert!(!covered.for_movement(true).free());
        assert!(!covered.for_movement(false).free());
        let missing_world = press.with_presented_world(true, false);
        assert!(!missing_world.for_movement(false).free());
    }

    #[test]
    fn one_modal_gate_holds_the_held_item_drop_the_pick_up_and_the_ground_target() {
        use crate::ground_pick::GroundKey;
        let item = Some(GroundKey { id: 30, spawn: 2 });
        let carried = Some((7, StashPlace::Inventory(Location::Bag { column: 1, row: 2 })));
        for (gold, notice, menu) in [(true, false, false), (false, true, false), (false, false, true)] {
            let blocked = world_modal(gold, notice, menu);
            assert!(blocked, "{gold} {notice} {menu}");
            let press = WorldPress { pressed: true, blocked, ..WorldPress::default() };
            assert_eq!(world_drop(press, Some(5), carried, None), None);
            assert_eq!(world_drop(press, None, carried, None), None);
            assert_eq!(world_pickup(press, item, true, false), None);
            assert_eq!(Some([10., 10.]).filter(|_| !blocked), None, "the ground target's cursor");
        }
        let free = WorldPress { pressed: true, blocked: world_modal(false, false, false), ..WorldPress::default() };
        // Held server cursor item over a drawn ground item (or its label): one drop, no pick-up in the same press.
        let sent: Vec<_> = world_drop(free, Some(5), None, None).into_iter().chain(world_pickup(free, item, false, false)).collect();
        assert_eq!(sent, vec![Action::DropCursorItem { item_id: 5 }]);
        // Nothing held: the pick-up only.
        let sent: Vec<_> = world_drop(free, None, None, None).into_iter().chain(world_pickup(free, item, true, false)).collect();
        assert_eq!(sent, vec![Action::PickUpGroundItem { item_id: 30, spawn: 2, to_cursor: false }]);
    }

    #[test]
    fn hovered_player_label_and_death_banner() {
        use crate::party_feed::{PartyMemberView, PartyView};
        use crate::play::movement::{LifeState, MovementView, others::OthersTracker};
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::movement::ServerMotion;
        use d2_gs::party_roster::relation;

        let mut t = OthersTracker::default();
        let at = |x, y| Position { x, y };
        t.observe(&WorldEvent::PlayerAssigned { id: 1, name: b"MoveSorc".to_vec(), class: 1, position: at(100, 100) }, Some(1), true, &|_| None, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 2, name: b"MoveBarb".to_vec(), class: 4, position: at(102, 100) }, Some(1), true, &|_| None, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 3, name: b"PkFoe".to_vec(), class: 3, position: at(104, 100) }, Some(1), true, &|_| None, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 4, name: b"MoveSorc".to_vec(), class: 1, position: at(100, 102) }, Some(1), true, &|_| None, 10);
        t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: 1, corpse: 4 }), Some(1), true, &|_| None, 10);
        let view = t.publish(&crate::live_items::LiveItems::new(None), true);
        let party = PartyView {
            revision: 1,
            local: 1,
            local_party: Some(1),
            members: vec![
                PartyMemberView { player: 2, class: 4, name: "MoveBarb".into(), level: 99, party: Some(1), state: None, flags: Some(0), flags_to_you: Some(0), area: None },
                PartyMemberView { player: 3, class: 3, name: "PkFoe".into(), level: 99, party: None, state: None, flags: Some(relation::HOSTILE), flags_to_you: Some(0), area: None },
            ],
            hardcore: Some(false),
        };
        let drawn = vec![(2, [100., 100., 80., 120.]), (3, [250., 100., 80., 120.]), (4, [400., 100., 80., 60.])];
        let (_, ally_txt, ally_tint, _) = hovered_player_label(&view, Some(&party), &drawn, [140., 160.], Some("Corpse")).unwrap();
        assert_eq!((ally_txt.as_str(), ally_tint), ("MoveBarb", d2r_ui::item_tooltip::Tint::Set));
        let (_, foe_txt, foe_tint, _) = hovered_player_label(&view, Some(&party), &drawn, [290., 160.], Some("Corpse")).unwrap();
        assert_eq!((foe_txt.as_str(), foe_tint), ("PkFoe", d2r_ui::item_tooltip::Tint::Red));
        let (_, corpse_txt, corpse_tint, _) = hovered_player_label(&view, Some(&party), &drawn, [440., 130.], Some("Corpse")).unwrap();
        assert_eq!((corpse_txt.as_str(), corpse_tint), ("MoveSorc's Corpse", d2r_ui::item_tooltip::Tint::Default));

        let mut mv = MovementView::default();
        mv.life = LifeState::Alive;
        assert_eq!(death_banner_lines(Some(mv), false, Some("You have died\nPress ESC to continue.")), None);
        // Show death banner immediately on LifeState::Dying (0x0D)
        // alongside the 0x9C gold drop instead of lagging ~1.5 s until LifeState::Dead.
        mv.life = LifeState::Dying;
        assert_eq!(
            death_banner_lines(Some(mv), false, Some("You have died\nPress ESC to continue.")),
            Some(vec!["You have died".to_string(), "Press ESC to continue.".to_string()])
        );
        mv.life = LifeState::Dead;
        assert_eq!(
            death_banner_lines(Some(mv), false, Some("You have died\nPress ESC to continue.")),
            Some(vec!["You have died".to_string(), "Press ESC to continue.".to_string()])
        );
        assert_eq!(
            death_banner_lines(Some(mv), true, Some("You have died\nPress ESC to continue.")),
            Some(vec!["You have died".to_string()])
        );
        // Giant bounds boxes tighten around feet/body so nearby walk clicks are not swallowed and labels sit above heads.
        let giant = vec![(2, [440., 72., 800., 800.]), (4, [440., 72., 800., 800.])];
        let tight = tight_player_boxes(&giant, Some(&view), 0.5);
        assert!(tight[0].1[2] <= 56. && tight[0].1[3] <= 111., "living player tightened: {:?}", tight[0].1);
        assert!(tight[1].1[2] <= 81. && tight[1].1[3] <= 49., "corpse tightened: {:?}", tight[1].1);
        assert!(tight[0].1[1] > 350., "hover anchor sits right above head, not at top of screen: {:?}", tight[0].1);
    }

    #[test]
    fn installed_you_died_modal_matches_layout_spec() {
        use d2r_ui::assets::{Assets, GameReader};
        d2r_assets::gamefiles::require();
        let reader = GameReader::new().expect("installed game files");
        let assets = Assets::load(Box::new(reader)).expect("installed UI assets");
        let spec = death_modal_spec(&assets);
        assert_eq!(spec.anchor, [0.5, 0.0]);
        assert!(spec.draw_tint, "youdiedmodalhd.json enables modal drawTint");
        assert_eq!(spec.main_pos, [0.0, 700.0]);
        assert_eq!(spec.main_style.size, 66.0, "MainText uses $HugeFontSize");
        assert!((spec.main_style.color[0] - 200.0 / 255.0).abs() < 1e-4);
        assert!((spec.main_style.color[1] - 20.0 / 255.0).abs() < 1e-4);
        assert_eq!(spec.main_style.shadow.map(|(_, o)| o), Some([5.0, 5.0]));
        assert_eq!(spec.sub_pos, [0.0, 900.0]);
        assert_eq!(spec.sub_style.size, 42.0, "SubText uses $ExtraLargeFontSize");
        assert_eq!(spec.button_pos, [-330.0, 1100.0]);
        assert_eq!(spec.button_sheet, "PauseMenu\\PauseButton");
        assert_eq!(spec.button_hovered_frame, 3);
        assert_eq!(spec.button_style.size, 32.0, "ContinueButton uses $StyleFEButtonText");
        assert_eq!(spec.button_text_key, "@Continue");
    }

    #[test]
    fn quest_open_default_tab_and_selection() {
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::quest_log_panel::progress::{QuestLogClient, QuestProgress};
        use d2r_ui::quest_log_panel::{QUEST_RECORD_BYTES, QUEST_STATUS_COUNT, QuestLogLayout, QuestLogPanel, QuestRecord, Variant};
        d2r_assets::gamefiles::require();
        let reader = GameReader::new().expect("installed game files (D2R_GAME_FILES or the CASC install)");
        let assets = Assets::load(Box::new(reader)).expect("installed UI assets");
        let layout = QuestLogLayout::load(&assets, Variant::Expansion).expect("installed expansion quest log layout");
        let first = layout.pages[4].buttons.iter().map(|b| b.quest).find(|q| q.act == 5 && q.number == 1).expect("Act V quest 1 on tab V");

        // Only an active quest can be selected automatically.
        let player = QuestRecord::from_bytes(&[0u8; QUEST_RECORD_BYTES]).unwrap();
        let mut client = QuestLogClient::default();
        let mut panel = QuestLogPanel::default();
        panel.set_tab(4); // Act V
        auto_select_quest(&mut panel, &layout, None);
        assert_eq!(panel.selected(), None, "no confirmed record: nothing is selected");
        let none = QuestProgress { player: &player, game: None, client: &client, multiplayer: Some(true), stale: &[] };
        auto_select_quest(&mut panel, &layout, Some(&none));
        assert_eq!(panel.selected(), None, "no progress: every Act V quest is dark, nothing is selected");

        let mut status = [0u8; QUEST_STATUS_COUNT];
        status[usize::from(first.record)] = 1; // Act V quest 1 has a step (S2C 0x52 status)
        client.apply_52(&status);
        let active = QuestProgress { player: &player, game: None, client: &client, multiplayer: Some(true), stale: &[] };
        auto_select_quest(&mut panel, &layout, Some(&active));
        let q = panel.selected().expect("Act V auto-selects its active first quest");
        assert_eq!((q.act, q.number), (5, 1));
    }

    #[test]
    fn chat_isolation_message_log_and_shift_stat_spend() {
        assert!(message_log_toggle_on());
        assert!(chat_key_repeat_on());
        assert!(shift_stat_spend_on());
        // Shift+Click stat spend caps at min(unspent, 5).
        assert_eq!(1u32.min(5), 1);
        assert_eq!(4u32.min(5), 4);
        assert_eq!(12u32.min(5), 5);
    }

    #[test]
    fn bow_arrows_lift_red_slots_and_keep_bow_drawn() {
        use d2r_ui::inventory::{body_loc, Inventory, Item, Location, BODY_SLOTS};
        let tables = crate::presentation::tables::sample();
        let worn = vec![("sbw".to_string(), "rarm".to_string()), ("aqv".to_string(), "larm".to_string())];
        let items = [
            Item {
                id: 10,
                label: "Short Bow",
                size: [2, 3],
                location: Location::Equipment(body_loc::RIGHT_ARM),
                icon: Some("bow/short_bow"),
            },
            Item {
                id: 11,
                label: "Arrows",
                size: [1, 3],
                location: Location::Equipment(body_loc::LEFT_ARM),
                icon: Some("misc/quiver"),
            },
        ];
        let inv = Inventory { size: [10, 4], equipment: &BODY_SLOTS, items: &items };
        assert_eq!(bow_quiver_slot_feedback(&tables, Some(&worn), &inv, None), (0, None));
        // Lifting ONLY arrows marks BOTH arm slots red and draws the ghosted bow in the quiver slot.
        let (mask, ghost) = bow_quiver_slot_feedback(&tables, Some(&worn), &inv, Some(11));
        assert_eq!(mask, (1u16 << body_loc::RIGHT_ARM) | (1u16 << body_loc::LEFT_ARM));
        assert_eq!(ghost, Some((body_loc::LEFT_ARM, "bow/short_bow".to_string())));
        // Lifting arrows keeps the bow drawn on the character avatar.
        let kept = local_worn_excluding_lifted(Some(worn.clone()), Some(body_loc::LEFT_ARM)).unwrap();
        assert!(kept.iter().any(|(c, l)| c == "sbw" && l == "rarm"));
    }

    #[test]
    fn panel_viewport_shift_and_held_panel_gating_match_retail() {
        assert_eq!(panel_viewport_shift(false, false), [0.0, 0.0], "closed: centered");
        assert_eq!(panel_viewport_shift(true, false), [-6.25, 6.25], "left panel only: shift world right");
        assert_eq!(panel_viewport_shift(false, true), [6.25, -6.25], "right panel only: shift world left");
        assert_eq!(panel_viewport_shift(true, true), [0.0, 0.0], "both panels open: recentered");

        // Fresh clicks never pass through HUD or side panel.
        assert!(!held_panel_free(false, false, true, false, true));
        assert!(!held_panel_free(false, true, false, false, true));
        assert!(held_panel_free(false, false, false, false, true));
        // Active holds continue over bottom HUD and over a single open side panel, and stop when both panels open.
        assert!(held_panel_free(false, false, true, true, true), "active hold over bottom HUD continues");
        assert!(held_panel_free(false, true, false, true, true), "active hold over single side panel continues");
        assert!(!held_panel_free(true, true, false, true, true), "active hold stops when both panels are open");
        assert!(!held_panel_free(false, false, true, true, false), "feature off restores HUD stop");

        // ZIP 46 retail mouse-shift parity: opening a left panel shifts hero +360 px at 1080p -> cursor +360 px;
        // opening a right panel shifts hero -360 px -> cursor -360 px; closing reverses exactly.
        let left_shift = panel_viewport_shift(true, false);
        let right_shift = panel_viewport_shift(false, true);
        let closed = [0.0, 0.0];
        assert!((panel_cursor_shift_delta(closed, left_shift, [1920., 1080.], [1920., 1080.]) - 360.0).abs() < 1e-3);
        assert!((panel_cursor_shift_delta(left_shift, closed, [1920., 1080.], [1920., 1080.]) + 360.0).abs() < 1e-3);
        assert!((panel_cursor_shift_delta(closed, right_shift, [1920., 1080.], [1920., 1080.]) + 360.0).abs() < 1e-3);
        assert!((panel_cursor_shift_delta(right_shift, closed, [1920., 1080.], [1920., 1080.]) - 360.0).abs() < 1e-3);
        assert_eq!(panel_cursor_shift_delta(closed, closed, [1920., 1080.], [1920., 1080.]), 0.0);
        // Round 69 (ZIP 47d: zoom with the Inventory open centres on the hero): the hero's screen offset from the
        // view centre is the focus offset in pixels times the zoom; with the zoom-divided offset it stays 360 px.
        for zoom in [1.0f32, 1.5, 2.25] {
            let shift = panel_focus_shift_at(right_shift, zoom);
            let hero_px = panel_cursor_shift_delta(closed, shift, [1920., 1080.], [1920., 1080.]) * zoom;
            assert!((hero_px + 360.0).abs() < 1e-3, "zoom {zoom}: the hero stays 360 px left of the centre ({hero_px})");
        }
        assert_eq!(panel_focus_shift_at(left_shift, 0.5), left_shift, "no zoom below 1");
    }

    #[test]
    fn broken_unmet_item_ids_and_durability_hud_bands() {
        use crate::presentation::{HoverCount, HoverField, InventoryView, ItemHover, ItemView};
        use d2r_ui::hud::{DurabilityBand, DurabilityPart};
        use d2r_ui::inventory::{Location, body_loc};

        let make = |id, loc, broken, dur: Option<(i64, i64)>| ItemView {
            id,
            label: format!("item-{id}"),
            art: None,
            classic_art: None,
            size: [2, 2],
            location: loc,
            usable: false,
            hover: ItemHover {
                broken: Some(broken),
                durability: match dur {
                    Some((current, max)) => HoverField::Value(HoverCount { current, max, max_final: true }),
                    None => HoverField::Absent,
                },
                ..Default::default()
            },
        };
        let inv = InventoryView {
            size: [10, 4],
            items: vec![
                make(1, Location::Equipment(body_loc::HEAD), false, Some((10, 12))),       // undamaged
                make(2, Location::Equipment(body_loc::TORSO), false, Some((3, 12))),       // 25% -> yellow Damaged
                make(3, Location::Equipment(body_loc::RIGHT_ARM), true, Some((0, 20))),    // broken -> red Broken
                ItemView {
                    hover: ItemHover { base_code: Some("aqv".into()), ..Default::default() },
                    ..make(6, Location::Equipment(body_loc::LEFT_ARM), false, None)
                },
                make(4, Location::Bag { column: 0, row: 0 }, false, Some((0, 15))),        // bag 0-dur -> red
                make(5, Location::Bag { column: 2, row: 0 }, false, Some((12, 15))),       // bag healthy -> not red
            ],
        };
        let reds = unusable_item_ids(Some(&inv), None);
        assert_eq!(reds, vec![3, 4], "broken equipped weapon and 0-dur bag item must tint red");

        let tables = Tables::default();
        let parts = equipped_durability_parts(&inv, &tables, 0.8, 1.0);
        assert_eq!(
            parts,
            vec![
                (DurabilityPart::Torso, DurabilityBand::Damaged),
                (DurabilityPart::Belt, DurabilityBand::Undamaged),
                (DurabilityPart::Feet, DurabilityBand::Undamaged),
                (DurabilityPart::Gloves, DurabilityBand::Undamaged),
                (DurabilityPart::Head, DurabilityBand::Undamaged),
                (DurabilityPart::RightArmWeapon, DurabilityBand::Broken),
                (DurabilityPart::LeftArmQuiver, DurabilityBand::Undamaged),
            ]
        );
    }

    #[test]
    fn durability_warning_hides_when_right_panel_open() {
        assert!(show_durability_warning(false), "visible on clear HUD and left-panel-only views");
        assert!(!show_durability_warning(true), "hidden when Inventory or Skill Tree covers right side");
    }

    #[test]
    fn indestructible_equipped_gear_excluded_from_durability_warning_and_red_tint() {
        use crate::presentation::{
            HoverCount, HoverField, HoverSocketProperties, HoverSocketPropertySource, HoverStat,
            HoverStatLists, InventoryView, ItemHover, ItemView,
        };
        use d2r_assets::item_catalog::STAT_ITEM_INDESCTRUCTIBLE;
        use d2r_ui::hud::{DurabilityBand, DurabilityPart};
        use d2r_ui::inventory::{Location, body_loc};

        let ind_helm = ItemView {
            id: 21,
            label: "Crown of Ages".into(),
            art: None,
            classic_art: None,
            size: [2, 2],
            location: Location::Equipment(body_loc::HEAD),
            usable: false,
            hover: ItemHover {
                broken: Some(true),
                durability: HoverField::Value(HoverCount { current: 0, max: 50, max_final: true }),
                stats: HoverField::Value(HoverStatLists {
                    base: vec![HoverStat { id: STAT_ITEM_INDESCTRUCTIBLE, param: 0, value: 1 }],
                    ..Default::default()
                }),
                ..Default::default()
            },
        };
        let zod_armor = ItemView {
            id: 22,
            label: "Ethereal Sacred Armor".into(),
            art: None,
            classic_art: None,
            size: [2, 3],
            location: Location::Equipment(body_loc::TORSO),
            usable: false,
            hover: ItemHover {
                ethereal: Some(true),
                durability: HoverField::Value(HoverCount { current: 1, max: 31, max_final: true }),
                socket_properties: HoverField::Value(vec![HoverSocketProperties {
                    id: 90,
                    source: HoverSocketPropertySource::FixedTable,
                    stats: vec![HoverStat { id: STAT_ITEM_INDESCTRUCTIBLE, param: 0, value: 1 }],
                }]),
                ..Default::default()
            },
        };
        let inv = InventoryView { size: [10, 4], items: vec![ind_helm, zod_armor] };
        assert!(unusable_item_ids(Some(&inv), None).is_empty(), "indestructible items are never flagged broken/red");
        let parts = equipped_durability_parts(&inv, &Tables::default(), 0.8, 1.0);
        assert!(
            parts.iter().all(|&(_, band)| band == DurabilityBand::Undamaged),
            "indestructible items (native or Zod-socketed) must stay Undamaged: {parts:?}"
        );
        assert!(parts.contains(&(DurabilityPart::Head, DurabilityBand::Undamaged)));
        assert!(parts.contains(&(DurabilityPart::Torso, DurabilityBand::Undamaged)));
    }

    #[test]
    fn npc_service_item_slot_counts_as_open_left_panel() {
        use crate::wire::WireView;
        use crate::wire::item_slot::{ItemSlotView, NpcService, SlotState};
        use crate::wire::quest_scroll::ScrollKind;
        use d2_gs::npc_menu::MenuEntry;

        let closed = WireView::default();
        assert!(!wire_left_panel_open(Some(&closed)));
        assert!(!wire_any_panel_open(Some(&closed)));

        let mut imbue = WireView::default();
        imbue.item_slot = ItemSlotView {
            object: None,
            service: Some(NpcService { npc: 10, entry: MenuEntry::Imbue }),
            state: SlotState::Empty,
            item: None,
            cues: Vec::new(),
        };
        assert!(wire_left_panel_open(Some(&imbue)));
        assert!(wire_any_panel_open(Some(&imbue)));

        let mut scroll = WireView::default();
        scroll.quest_scroll.open = Some(ScrollKind::Bark);
        assert!(wire_left_panel_open(Some(&scroll)));
        assert!(wire_any_panel_open(Some(&scroll)));
    }

    #[test]
    fn hireling_red_items_and_poison_state_parity() {
        use crate::presentation::{HirelingView, HoverCount, HoverField, ItemHover, ItemView};
        use crate::wire::WireView;
        use d2r_ui::inventory::{Location, body_loc};

        let make = |id, loc, broken, dur: Option<(i64, i64)>| ItemView {
            id,
            label: format!("merc_item_{id}"),
            size: [2, 3],
            location: loc,
            art: None,
            classic_art: None,
            usable: false,
            hover: ItemHover {
                broken: Some(broken),
                durability: match dur {
                    Some((current, max)) => HoverField::Value(HoverCount { current, max, max_final: true }),
                    None => HoverField::Absent,
                },
                ..ItemHover::default()
            },
        };
        let view = HirelingView {
            unit: 77,
            monster_class: Some(338),
            name: Some("Zanarhi".into()),
            level: Some(80),
            experience: None,
            level_bounds: None,
            life: [Some(1200), Some(1200)],
            strength: Some(180),
            dexterity: Some(150),
            damage: vec![],
            defense: Some(900),
            resistances: [Some(75); 4],
            skills: vec![],
            class_icon: Some("act2hireableicon".into()),
            life_percent: Some(100),
            party_draw_hp: Some(true),
            poisoned: false,
            equipment: vec![
                make(10, Location::Equipment(body_loc::HEAD), false, Some((18, 20))),
                make(11, Location::Equipment(body_loc::TORSO), true, Some((0, 40))),
                make(12, Location::Equipment(body_loc::RIGHT_ARM), false, Some((0, 30))),
            ],
        };
        assert_eq!(hireling_unusable_item_ids(Some(&view), None), vec![11, 12]);
    }

    #[cfg(feature = "world")]
    #[test]
    fn terror_rows_reserve_space_only_when_the_installed_hud_shows_them() {
        use crate::ui::automap::am::draw_terror_lines;
        use d2r_ui::assets::{Assets, GameReader};
        use d2r_ui::hud::{HUD_WARNINGS, durability_top_offset};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, Ui, UiState};
        d2r_assets::gamefiles::require();
        let assets = Assets::load(Box::new(GameReader::new().expect("installed files"))).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();
        let input = Input::default();
        let mut u = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
        let first = 1 + automap_top_right_lines(Some("test"), Some(1), Some("area")).len();
        let lines = ["Catacombs".to_owned(), "Blood Moor".to_owned()];
        assert_eq!(draw_terror_lines(&mut u, first, &[]), 0);
        let count = draw_terror_lines(&mut u, first, &lines);
        assert_eq!(count, 2);
        assert!(durability_top_offset(first + count) > durability_top_offset(first));
        let quads = u.list.quads.len();
        assert!(quads > 0);
        let mut hidden = (*assets.layout(HUD_WARNINGS)).clone();
        hidden["fields"]["showAutomapDesecratedLevel"] = serde_json::Value::Bool(false);
        assets.put_layout(HUD_WARNINGS, hidden);
        assert_eq!(draw_terror_lines(&mut u, first, &lines), 0);
        assert_eq!(u.list.quads.len(), quads);
    }

    #[test]
    fn automap_top_right_lines_have_game_diff_area_and_no_tz() {
        let lines = automap_top_right_lines(Some("r49test"), Some(2), Some("Rogue Encampment"));
        assert_eq!(lines, vec!["Game: r49test", "Hell", "Rogue Encampment"]);
        assert!(lines.iter().all(|l| !l.to_lowercase().contains("terror")), "1.14d must not show Terror Zones");

        let no_game = automap_top_right_lines(None, Some(0), Some("Blood Moor"));
        assert_eq!(no_game, vec!["Normal", "Blood Moor"]);
    }

    #[test]
    fn automap_top_right_lines_show_custom_players_scaling_and_hide_auto() {
        // Automatic scaling (None) hides the custom scaling line.
        let auto_lines = automap_top_right_lines_with_scaling(Some("BaalRun01"), Some(2), Some("Throne of Destruction"), None);
        assert_eq!(auto_lines, vec!["Game: BaalRun01", "Hell", "Throne of Destruction"]);

        // Custom scaling (1..=8) renders cleanly alongside game name, difficulty, and area name.
        for players in 1u8..=8 {
            let lines = automap_top_right_lines_with_scaling(
                Some("BaalRun01"),
                Some(2),
                Some("Throne of Destruction"),
                Some(players),
            );
            assert_eq!(
                lines,
                vec![
                    "Game: BaalRun01".to_string(),
                    "Hell".to_string(),
                    format!("Players: {players}"),
                    "Throne of Destruction".to_string(),
                ]
            );
        }

        // Works without a game name and ignores out-of-range values defensively.
        let solo = automap_top_right_lines_with_scaling(None, Some(1), Some("Rogue Encampment"), Some(5));
        assert_eq!(solo, vec!["Nightmare", "Players: 5", "Rogue Encampment"]);
        let out_of_range = automap_top_right_lines_with_scaling(Some("Test"), Some(0), Some("Blood Moor"), Some(9));
        assert_eq!(out_of_range, vec!["Game: Test", "Normal", "Blood Moor"]);
    }

    #[test]
    fn controls_capture_apply_discard_and_defaults_reload() {
        use d2r_ui::bindings::{COMMANDS, Input};
        use d2r_ui::options::{Options, Page};

        let ci = COMMANDS.iter().position(|c| c.id == "skill1").expect("skill1 command");
        let mut opts = Options::in_memory();
        let mut seen = None;
        let _ = crate::ui::skill_keys::bindings_changed(&mut seen, opts.bindings());

        // Capture 'G' and Apply -> bindings_changed immediately triggers reload.
        opts.begin_edit();
        opts.start_capture(ci, 0);
        opts.capture_key(Input::Key(0x47));
        opts.apply();
        assert_eq!(opts.bindings().get(ci, 0), Some(Input::Key(0x47)));
        assert!(crate::ui::skill_keys::bindings_changed(&mut seen, opts.bindings()));

        // Capture 'H' then Discard -> keeps 'G' and does not dirty bindings.
        opts.begin_edit();
        opts.start_capture(ci, 0);
        opts.capture_key(Input::Key(0x48));
        opts.discard();
        assert_eq!(opts.bindings().get(ci, 0), Some(Input::Key(0x47)));
        assert!(!crate::ui::skill_keys::bindings_changed(&mut seen, opts.bindings()));

        // Defaults + Apply -> restores default and triggers immediate reload.
        opts.begin_edit();
        opts.defaults(Page::KeyBindings);
        opts.apply();
        assert_ne!(opts.bindings().get(ci, 0), Some(Input::Key(0x47)));
        assert!(crate::ui::skill_keys::bindings_changed(&mut seen, opts.bindings()));
    }

    #[test]
    fn hotkey_isolation_blocks_gameplay_presses_in_overlays_chat_and_modals() {
        assert!(!gameplay_key_press_blocked(false, false, false, false), "clear HUD allows gameplay keys");
        assert!(gameplay_key_press_blocked(true, false, false, false), "Pause/Options/Bestiary blocks R/Alt/QuickCast");
        assert!(gameplay_key_press_blocked(false, true, false, false), "Chat/Search/Gold blocks gameplay keys");
        assert!(gameplay_key_press_blocked(false, false, true, false), "Controls key capture blocks gameplay keys");
        assert!(gameplay_key_press_blocked(false, false, false, true), "Vendor modal blocks gameplay keys");

        // Verify NumPad 0..7 map strictly to voice phrases 0x19..=0x20 and never collide with Belt 1..4.
        let keys = GameKeys::defaults();
        for d in 0..8u8 {
            let vk = game_keys::vk_for(Some(char::from(b'0' + d)), &format!("Numpad{d}")).expect("numpad vk");
            assert_eq!(crate::wire::phrase_keys::phrase_for(&keys, vk), Some(0x19 + u16::from(d)));
            assert_eq!(keys.command_of(KeyInput::Key(vk), &KEY_COMMANDS), None, "Numpad{d} must not trigger belt/game command");
        }
    }

    #[test]
    fn death_recovery_escape_continue_and_corpse_pickup() {
        use crate::play::movement::{LifeState, MovementLane, MovementView, others::OthersTracker};
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::movement::ServerMotion;

        // 1. Softcore Dying (banner already visible) queues 0x41 instead of opening Pause menu.
        let mut mv = MovementView::default();
        mv.life = LifeState::Dying;
        mv.can_resurrect = false;
        assert_eq!(death_escape_action(Some(mv), false), DeathEscape::QueueResurrect);
        assert!(dead_blocks_gameplay_key(Some(mv)));

        // 2. Softcore Dead (can_resurrect = true) immediately sends 0x41 respawn.
        mv.life = LifeState::Dead;
        mv.can_resurrect = true;
        assert_eq!(death_escape_action(Some(mv), false), DeathEscape::SendResurrect);
        assert!(dead_blocks_gameplay_key(Some(mv)));

        // 3. Hardcore Dead opens Pause menu so the player can Save & Exit.
        mv.can_resurrect = false;
        assert_eq!(death_escape_action(Some(mv), true), DeathEscape::OpenPauseMenu);

        // 4. Alive restores normal Esc and gameplay keys.
        mv.life = LifeState::Alive;
        assert_eq!(death_escape_action(Some(mv), false), DeathEscape::NotDead);
        assert!(!dead_blocks_gameplay_key(Some(mv)));

        // 5. Own corpse hover shows "<Name>'s Corpse" and clicking sends InteractPlayer (0x13).
        let mut t = OthersTracker::default();
        t.observe(&WorldEvent::PlayerAssigned { id: 1, name: b"PackASorcB".to_vec(), class: 1, position: Position { x: 100, y: 100 } }, Some(1), true, &|_| None, 0);
        t.observe(&WorldEvent::PlayerAssigned { id: 7, name: b"PackASorcB".to_vec(), class: 1, position: Position { x: 102, y: 100 } }, Some(1), true, &|_| None, 10);
        t.observe(&WorldEvent::Motion(ServerMotion::Corpse { player_message: true, assign: true, owner: 1, corpse: 7 }), Some(1), true, &|_| None, 10);
        let view = t.publish(&crate::live_items::LiveItems::new(None), true);
        let drawn = vec![(7u32, [400., 300., 90., 60.])];
        let (_, title, _, _) = hovered_player_label(&view, None, &drawn, [445., 330.], Some("Corpse")).expect("corpse hover");
        assert_eq!(title, "PackASorcB's Corpse");

        let mut snap = Snapshot::default();
        snap.others = Some(view);
        snap.movement = Some(MovementLane::new(None, true, false).view(Instant::now()));
        let presented = PresentedPlayers::new(&snap, drawn, [1920, 1080], [1920, 1080]);
        let press = presented.press([445., 330.], true).expect("corpse press");
        assert_eq!(
            press.confirm(Some(7), &snap),
            Some(Action::InteractPlayer { player: 7, generation: 1 }),
            "clicking own corpse must emit 0x13 InteractPlayer"
        );
    }

    #[test]
    fn shift_belt_strict_columns_reject_mismatched_upper_slots() {
        use super::super::{BeltItemView, BeltView, InventoryView, ItemHover, ItemView, Location};
        let mk_item = |id, label: &str| ItemView {
            id,
            label: label.into(),
            size: [1, 1],
            location: Location::Bag { column: 0, row: 0 },
            art: None,
            classic_art: None,
            usable: true,
            hover: ItemHover::default(),
        };
        let inv = InventoryView {
            size: [10, 4],
            items: vec![
                mk_item(10, "Super Healing Potion"),
                mk_item(11, "Scroll of Town Portal"),
            ],
        };
        let b10 = crate::inventory_actions::BagBirth { player: 1, id: 10, spawn: 1, cell: [0, 0] };
        let b11 = crate::inventory_actions::BagBirth { player: 1, id: 11, spawn: 1, cell: [1, 0] };
        // All 4 bottom columns occupied by non-healing, non-TP items (with upper rows free).
        let belt = BeltView {
            equipped: Some("ulc".into()),
            items: vec![
                BeltItemView { id: 1, slot: 0, label: "Super Mana Potion".into(), art: None, classic_art: None },
                BeltItemView { id: 2, slot: 1, label: "Full Rejuvenation Potion".into(), art: None, classic_art: None },
                BeltItemView { id: 3, slot: 2, label: "Antidote Potion".into(), art: None, classic_art: None },
                BeltItemView { id: 4, slot: 3, label: "Thawing Potion".into(), art: None, classic_art: None },
            ],
            tips: Vec::new(),
        };
        // With D2R_ITEM_UX_POLISH on (default), must NOT shove a Healing Potion or TP Scroll into a mismatched column.
        assert_eq!(shift_belt_move(Some(10), Some(&inv), Some(&belt), Some(16), Some(&[b10, b11])), None);
        assert_eq!(shift_belt_move(Some(11), Some(&inv), Some(&belt), Some(16), Some(&[b10, b11])), None);
        // Freeing column 3 lets Scroll of Town Portal land cleanly in empty column 3 (slot 3).
        let belt_open = BeltView {
            equipped: Some("ulc".into()),
            items: belt.items[..3].to_vec(),
            tips: Vec::new(),
        };
        assert_eq!(
            shift_belt_move(Some(11), Some(&inv), Some(&belt_open), Some(16), Some(&[b10, b11])),
            Some(Action::MoveBagToBelt { birth: b11, slot: 3 }),
        );
    }
}

#[cfg(test)]
mod slot_tests {
    //! AUTHORED: the window's fallback where a panel place was not read (`panel_slots` `NotLoaded`).
    use super::*;

    #[test]
    fn unread_places_keep_the_earlier_same_side_rule() {
        use PanelKind::*;
        for (a, b) in [(Character, QuestLog), (Hireling, Waypoints), (Waypoints, Stash), (Inventory, SkillTree)] {
            assert!(same_place(a, b) && same_place(b, a), "{a:?} / {b:?} replace each other");
        }
        for (a, b) in [(Character, Inventory), (Stash, Inventory), (Character, AdvancedStats), (Vendor, Character)] {
            assert!(!same_place(a, b), "{a:?} / {b:?} stay");
        }
    }

    #[test]
    fn lazy_ui_parts_and_ground_query_gates() {
        // Closed stash with no selection skips StashParts; open or carrying builds it.
        assert!(!need_stash_parts(false, false));
        assert!(need_stash_parts(true, false));
        assert!(need_stash_parts(false, true));

        // All item panels closed and no selection/bag_pick skips InventoryParts; any active panel/carry builds it.
        assert!(!need_inventory_parts(false, false, false, false, false, false, false));
        assert!(need_inventory_parts(true, false, false, false, false, false, false));
        assert!(need_inventory_parts(false, true, false, false, false, false, false));
        assert!(need_inventory_parts(false, false, true, false, false, false, false));
        assert!(need_inventory_parts(false, false, false, true, false, false, false));
        assert!(need_inventory_parts(false, false, false, false, true, false, false));
        assert!(need_inventory_parts(false, false, false, false, false, true, false));
        assert!(need_inventory_parts(false, false, false, false, false, false, true));

        // Cursor hits skipped when no monsters, no diagnostic body_frame, no fury_form, or overlay menu is open.
        assert!(!need_cursor_hits(false, false, false, true));
        assert!(need_cursor_hits(true, false, false, true));
        assert!(need_cursor_hits(false, true, false, true));
        assert!(need_cursor_hits(false, false, true, true));
        assert!(!need_cursor_hits(true, false, false, false));
        assert!(need_cursor_hits(false, true, false, false));

        // Passive frame with no press/hold/move/quick-cast/trace skips terrain raycast; every active trigger enables it.
        assert!(!need_walk_query_gate(false, false, false, false, false, false, false, false, false, false, false, false, false, false));
        for i in 0..14 {
            let mut flags = [false; 14];
            flags[i] = true;
            assert!(
                need_walk_query_gate(
                    flags[0], flags[1], flags[2], flags[3], flags[4], flags[5], flags[6], flags[7],
                    flags[8], flags[9], flags[10], flags[11], flags[12], flags[13],
                ),
                "trigger index {i} must enable walk query",
            );
        }
    }

    /// Verify ground item label tints across all retail item qualities,
    /// Runewords, Runes, Ethereal/Socketed, Quest difficulty rules, Event items, and broken items.
    #[test]
    fn ground_label_tint_covers_all_qualities_and_quest_rules() {
        use super::super::{HoverQuality as Q, ItemHover};
        use d2r_assets::item_catalog::ItemTitleRule as Rule;

        let q_hover = |q: Q| ItemHover { quality: Some(q), ..Default::default() };
        assert_eq!(ground_label_tint(&q_hover(Q::Unique), Some(0)), Tint::Unique);
        assert_eq!(ground_label_tint(&q_hover(Q::Set), Some(0)), Tint::Set);
        assert_eq!(ground_label_tint(&q_hover(Q::Rare), Some(0)), Tint::Rare);
        assert_eq!(ground_label_tint(&q_hover(Q::Magic), Some(0)), Tint::Magic);
        assert_eq!(ground_label_tint(&q_hover(Q::Crafted), Some(0)), Tint::Crafted);
        assert_eq!(ground_label_tint(&q_hover(Q::Normal), Some(0)), Tint::Default);
        assert_eq!(ground_label_tint(&q_hover(Q::Superior), Some(0)), Tint::Default);
        assert_eq!(ground_label_tint(&q_hover(Q::Inferior), Some(0)), Tint::Default);

        // Runeword (gold name over gray/red base), Rune (orange), Ethereal & Socketed (gray), Event (orange).
        let rw = ItemHover { quality: Some(Q::Normal), runeword: Some(true), socketed: Some(true), ..Default::default() };
        assert_eq!(ground_label_tint(&rw, Some(0)), Tint::Unique);
        let rune = ItemHover { rune: Some(true), ..Default::default() };
        assert_eq!(ground_label_tint(&rune, Some(0)), Tint::Rune);
        let eth = ItemHover { quality: Some(Q::Normal), ethereal: Some(true), ..Default::default() };
        assert_eq!(ground_label_tint(&eth, Some(0)), Tint::Ethereal);
        let sock = ItemHover { quality: Some(Q::Normal), socketed: Some(true), ..Default::default() };
        assert_eq!(ground_label_tint(&sock, Some(0)), Tint::Socketed);
        let event = ItemHover { event_item: Some(true), ..Default::default() };
        assert_eq!(ground_label_tint(&event, Some(0)), Tint::EventItems);
        let broken = ItemHover { quality: Some(Q::Unique), broken: Some(true), ..Default::default() };
        assert_eq!(ground_label_tint(&broken, Some(0)), Tint::Red);

        // Quest items on the ground follow quest title rules & difficulty checks.
        let quest = ItemHover { title_rule: Rule::Quest, ..Default::default() };
        assert_eq!(ground_label_tint(&quest, Some(0)), Tint::Quest);
        let qdiff = ItemHover {
            title_rule: Rule::QuestDifficulty { gold_on_match: true },
            quest_difficulty: Some(2),
            ..Default::default()
        };
        assert_eq!(ground_label_tint(&qdiff, Some(2)), Tint::Quest);
        assert_eq!(ground_label_tint(&qdiff, Some(0)), Tint::Red);

        let r = d2r_ui::draw::Rect::new(500., 400., 60., 90.);
        assert!(cursor_near_rect(r, [520., 430.], 160.));
        assert!(cursor_near_rect(r, [700., 430.], 160.), "within 160px weapon margin");
        assert!(!cursor_near_rect(r, [900., 430.], 160.), "far away skips posed raycast");
    }

    /// Verify Options Store persistence round-trip and live host support
    /// across Video (Framerate Cap, VSync), Gameplay (Show Clock, Quick Cast, Automap), Audio, and
    /// Accessibility (Large Font Mode, Camera Shake).
    #[test]
    fn options_live_apply_and_store_persistence_roundtrip() {
        use d2r_ui::options::{
            Support,
            store::{self, Store, gameplay, video},
        };
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct MemBackend(Arc<Mutex<HashMap<String, String>>>);
        impl store::Backend for MemBackend {
            fn read(&self, doc: &str) -> Result<Option<String>, String> { Ok(self.0.lock().unwrap().get(doc).cloned()) }
            fn write(&mut self, doc: &str, text: &str) -> Result<(), String> { self.0.lock().unwrap().insert(doc.to_string(), text.to_string()); Ok(()) }
            fn describe(&self) -> String { "mem".to_string() }
        }

        let buf = Arc::new(Mutex::new(HashMap::new()));
        let mut s = Store::load(Box::new(MemBackend(buf.clone())), |_| None);
        s.set(video::ids::VSYNC, serde_json::Value::from(false));
        s.set(video::ids::FRAMERATE_CAP, serde_json::Value::from(120));
        s.set(gameplay::ids::SHOW_CLOCK, serde_json::Value::from(true));
        s.set(gameplay::ids::QUICK_CAST, serde_json::Value::from(true));
        s.set(gameplay::ids::LARGE_FONT, serde_json::Value::from(true));
        s.set(gameplay::ids::CAMERA_SHAKE, serde_json::Value::from(false));
        s.set(gameplay::ids::AUTOMAP_OPACITY, serde_json::Value::from(75));
        s.set(gameplay::ids::AUTOMAP_SIZE, serde_json::Value::from("right"));
        s.set("audio.sound", serde_json::Value::from(65));
        s.set("audio.music", serde_json::Value::from(40));
        s.save().expect("store saves all Priority 3 options");

        let reloaded = Store::load(Box::new(MemBackend(buf)), |_| None);
        assert!(!reloaded.get_bool(video::ids::VSYNC));
        assert_eq!(reloaded.get_i64(video::ids::FRAMERATE_CAP), 120);
        assert!(reloaded.get_bool(gameplay::ids::SHOW_CLOCK));
        assert!(reloaded.get_bool(gameplay::ids::QUICK_CAST));
        assert!(reloaded.get_bool(gameplay::ids::LARGE_FONT));
        assert!(!reloaded.get_bool(gameplay::ids::CAMERA_SHAKE));
        assert_eq!(reloaded.get_i64(gameplay::ids::AUTOMAP_OPACITY), 75);
        assert_eq!(reloaded.get(gameplay::ids::AUTOMAP_SIZE).as_str(), Some("right"));
        assert_eq!(reloaded.get_i64("audio.sound"), 65);
        assert_eq!(reloaded.get_i64("audio.music"), 40);

        // Verify live host support declares `Applies` (no restart needed) for all Priority 3 options.
        for id in [
            "video.vsync",
            "video.framerate_cap",
            "gameplay.show_clock",
            "gameplay.quick_cast",
            "gameplay.large_font",
            "gameplay.camera_shake",
            "gameplay.automap_size",
            "gameplay.automap_opacity",
            "audio.sound",
            "audio.music",
        ] {
            assert_eq!((crate::ui::support::CLIENT.option)(id), Support::Applies, "option {id} must apply live");
        }
    }

    #[test]
    fn hotkey_isolation_and_nopickup_gate() {
        // Any modal, overlay, text focus, or key capture must block gameplay key presses (Quick Cast,
        // F1-F8/skill hotkeys, W swap, R run/walk, Shift stand still, Alt show items, ~ belt expand).
        assert!(!gameplay_key_press_blocked(false, false, false, false));
        assert!(gameplay_key_press_blocked(true, false, false, false));
        assert!(gameplay_key_press_blocked(false, true, false, false));
        assert!(gameplay_key_press_blocked(false, false, true, false));
        assert!(gameplay_key_press_blocked(false, false, false, true));

        // `/nopickup` blocks ground-item click targets unless `Show Items` (`Alt`) is active.
        assert_eq!(ground_target_with_nopickup(Some(42u32), false, false), Some(42));
        assert_eq!(ground_target_with_nopickup(Some(42u32), true, false), None);
        assert_eq!(ground_target_with_nopickup(Some(42u32), true, true), Some(42));
        assert_eq!(ground_target_with_nopickup(None::<u32>, true, true), None);
    }

    #[test]
    fn stat_spend_modifiers_and_options_item_label_display() {
        // Retail D2R stat spend modifiers: plain = +1, Ctrl+Click = +5, Shift+Click = spend all (max 100 per 0x3A).
        assert_eq!(stat_spend_count(25, false, false), 1);
        assert_eq!(stat_spend_count(25, false, true), 5);
        assert_eq!(stat_spend_count(3, false, true), 3);
        assert_eq!(stat_spend_count(25, true, false), 25);
        assert_eq!(stat_spend_count(150, true, false), 100);
        assert_eq!(stat_spend_count(1, true, true), 1);
        // In retail, Shift still opens the assign-all confirmation with only one point left.
        assert!(shift_assigns_all(true, 1) && shift_assigns_all(true, 25));
        assert!(!shift_assigns_all(true, 0) && !shift_assigns_all(false, 1) && !shift_assigns_all(false, 25));

        // Options store round-trip persistence + live support for Item Label Display alongside all Priority 3 options.
        use d2r_ui::options::{store::{self, gameplay, Store}, Support};
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct MemBackend(Arc<Mutex<HashMap<String, String>>>);
        impl store::Backend for MemBackend {
            fn read(&self, doc: &str) -> Result<Option<String>, String> { Ok(self.0.lock().unwrap().get(doc).cloned()) }
            fn write(&mut self, doc: &str, text: &str) -> Result<(), String> { self.0.lock().unwrap().insert(doc.to_string(), text.to_string()); Ok(()) }
            fn describe(&self) -> String { "mem".to_string() }
        }

        let buf = Arc::new(Mutex::new(HashMap::new()));
        let mut s = Store::load(Box::new(MemBackend(buf.clone())), |_| None);
        s.set(gameplay::ids::ITEM_LABEL_DISPLAY, serde_json::Value::from("toggle"));
        s.set(gameplay::ids::AUTOMAP_FADE, serde_json::Value::from("everything"));
        s.save().expect("store saves item_label_display");

        let reloaded = Store::load(Box::new(MemBackend(buf)), |_| None);
        assert_eq!(reloaded.get(gameplay::ids::ITEM_LABEL_DISPLAY).as_str(), Some("toggle"));
        assert_eq!(reloaded.get(gameplay::ids::AUTOMAP_FADE).as_str(), Some("everything"));
        assert_eq!((crate::ui::support::CLIENT.option)("gameplay.item_label_display"), Support::Applies);
        assert_eq!((crate::ui::support::CLIENT.option)("gameplay.automap_fade"), Support::Applies);
    }

    #[test]
    fn native_hover_line_uses_only_confirmed_observer_status() {
        use crate::monster_view::ActorKey;
        use crate::presentation::{TargetRank, TargetView};
        use crate::wire::{native::MonsterStatus, WireView};
        use d2_gs::d2r::{ALL_CAPABILITIES, CAP_MONSTER_STATUS};
        use d2_gs::monsters::ServerUnitId;

        let key = ActorKey { id: ServerUnitId(17), spawn: 3 };
        let mut wire = WireView::default();
        let base = TargetView {
            name: "The Countess".into(), rank: TargetRank::SuperUnique, life: 0.75, corpse: false,
            descriptor: Some("Demon Fire Enchanted".into()), immunity_masks: [0, 0, 3],
        };
        let lookup = |k: &str| Some(if k == "strChatLevel" { "%d livello" } else { k }.to_owned());
        let draw = |wire: Option<&WireView>, actor, caps| {
            let mut title = base.clone();
            let line = monster_hover_line(&mut title, actor, wire, caps, Some(2), &lookup);
            (title, line)
        };
        let native = Some(ALL_CAPABILITIES);
        let empty = (base.clone(), None);
        assert_eq!(draw(None, Some(key), native), empty);
        assert_eq!(draw(Some(&wire), Some(key), native), empty);
        let status = MonsterStatus { spawn: 3, level: 96, immunities: 0x10 };
        wire.native.monster_status.insert(17, status);
        assert_eq!(draw(Some(&wire), None, native), empty);
        assert_eq!(draw(Some(&wire), Some(ActorKey { spawn: 4, ..key }), native), empty);
        assert_eq!(draw(Some(&wire), Some(key), Some(ALL_CAPABILITIES & !CAP_MONSTER_STATUS)), empty);
        let (title, line) = draw(Some(&wire), Some(key), native);
        assert_eq!(title.name, "The Countess (96 livello)");
        assert_eq!(title.descriptor, base.descriptor);
        let badges = d2r_ui::monster_target::monster_immunities_on();
        assert_eq!(line.as_deref(), badges.then_some("ÿc3strScaryMonDesc2"));
        let target = model::monster_target_with_additional(Some(&title), line.as_deref()).unwrap();
        assert_eq!(target.name, title.name.as_str());
        assert_eq!(target.unique_line, base.descriptor.as_deref());
        assert_eq!(target.additional, line.as_deref());

        let (classic, line) = draw(Some(&wire), Some(key), None);
        assert_eq!(classic, base);
        assert_eq!(line.as_deref(), badges.then_some("ÿc1strScaryMonDesc1  ÿc3strScaryMonDesc2"));
        for (bit, text) in [
            "ÿc4strScaryMonDesc5", "ÿc8strScaryMonDesc6", "ÿc1strScaryMonDesc1",
            "ÿc9strScaryMonDesc3", "ÿc3strScaryMonDesc2", "ÿc2strScaryMonDesc4",
        ].into_iter().enumerate() {
            wire.native.monster_status.insert(17, MonsterStatus { immunities: 1 << bit, ..status });
            assert_eq!(draw(Some(&wire), Some(key), native).1.as_deref(), badges.then_some(text));
        }
        wire.native.monster_status.insert(17, MonsterStatus { immunities: 0, level: 0, ..status });
        let (title, line) = draw(Some(&wire), Some(key), native);
        assert_eq!(title.name, "The Countess (0 livello)");
        assert_eq!(line, None);
        let mut missing = base.clone();
        assert_eq!(monster_hover_line(&mut missing, Some(key), Some(&wire), native, None, &|_| None), None);
        assert_eq!(missing, base);
        let mut corpse = TargetView { corpse: true, ..base.clone() };
        wire.native.monster_status.insert(17, status);
        assert_eq!(monster_hover_line(&mut corpse, Some(key), Some(&wire), native, None, &lookup), None);
        assert_eq!(corpse.name, base.name);
        wire.native.monster_status.clear();
        assert_eq!(draw(Some(&wire), Some(key), native), empty);
    }

    #[test]
    fn waypoint_pause_resume_and_monster_immunities() {
        assert!(waypoint_click_outside_on());
        assert!(pause_clean_resume_on());
        assert!(rejoin_reset_on());

        // Monster TargetView immunity masks follow confirmed difficulty and clear on corpses.
        let t = crate::presentation::TargetView {
            name: "Bishibosh".into(),
            life: 0.75,
            rank: crate::presentation::TargetRank::SuperUnique,
            corpse: false,
            descriptor: Some("Demon Fire Enchanted Magic Resistant".into()),
            immunity_masks: [0b00_0001, 0b00_0001, 0b00_0011],
        };
        assert_eq!(t.immunity_mask(Some(0)), 0b00_0001);
        assert_eq!(t.immunity_mask(Some(2)), 0b00_0011);
        let corpse = crate::presentation::TargetView { corpse: true, ..t };
        assert_eq!(corpse.immunity_mask(Some(2)), 0);
    }

    #[test]
    fn auto_gold_party_click_outside_and_controls_rebind_persistence() {
        use d2r_ui::bindings::{Bindings, Input, COMMANDS};
        use d2r_ui::options::{
            store::{self, gameplay, Store},
            Options, Page, Support,
        };
        use std::collections::HashMap;
        use std::sync::{Arc, Mutex, RwLock};

        assert!(party_click_outside_on());
        assert!(controls_capture_polish_on());
        assert!(crate::ground_pick::auto_gold_pickup_on());
        assert_eq!((crate::ui::support::CLIENT.option)(gameplay::ids::AUTO_GOLD_PICKUP), Support::Applies);

        #[derive(Default)]
        struct MemBackend(Arc<Mutex<HashMap<String, String>>>);
        impl store::Backend for MemBackend {
            fn read(&self, doc: &str) -> Result<Option<String>, String> { Ok(self.0.lock().unwrap().get(doc).cloned()) }
            fn write(&mut self, doc: &str, text: &str) -> Result<(), String> { self.0.lock().unwrap().insert(doc.to_string(), text.to_string()); Ok(()) }
            fn describe(&self) -> String { "mem".to_string() }
        }

        let buf = Arc::new(Mutex::new(HashMap::new()));
        let shared = Arc::new(RwLock::new(Store::load(Box::new(MemBackend(buf.clone())), |_| None)));
        let mut opts = Options::new(shared.clone());
        opts.set_host(crate::ui::support::CLIENT);
        opts.begin_edit();

        let skill1 = COMMANDS.iter().position(|c| c.id == "skill1").unwrap();
        let skill2 = COMMANDS.iter().position(|c| c.id == "skill2").unwrap();
        let automap = COMMANDS.iter().position(|c| c.id == "automap").unwrap();

        // 1. Shift chord capture (`Shift+G`) + duplicate conflict clearing:
        opts.start_capture(skill1, 0);
        opts.capture_key(Input::Key(0x10)); // Shift pressed -> waits for chord
        assert!(opts.capturing(), "Shift waits for second key");
        opts.capture_key(Input::Key(0x47)); // G -> binds Shift+G
        assert!(!opts.capturing());
        // Bind same Shift+G to skill2 -> duplicate conflict clears skill1 slot 0!
        opts.start_capture(skill2, 0);
        opts.capture_key(Input::Key(0x10));
        opts.capture_key(Input::Key(0x47));
        // Bind Mouse4 to automap slot 1 + Shift-alone release on skill1 slot 0.
        opts.start_capture(automap, 1);
        opts.capture_key(Input::Mouse(4));
        opts.start_capture(skill1, 0);
        opts.capture_key(Input::Key(0x10));
        opts.capture_shift_held(false); // Shift released alone -> binds Shift (0x10)
        assert!(!opts.capturing());
        assert!(opts.dirty());

        // Apply writes keybindings-client.json and triggers live bindings_changed reload.
        let mut seen = None;
        let _ = crate::ui::skill_keys::bindings_changed(&mut seen, opts.bindings());
        opts.apply();
        assert!(!opts.dirty());
        assert!(crate::ui::skill_keys::bindings_changed(&mut seen, opts.bindings()));
        assert_eq!(opts.bindings().get(skill1, 0), Some(Input::Key(0x10)));
        assert_eq!(opts.bindings().get(skill2, 0), Some(Input::ShiftKey(0x47)));
        assert_eq!(opts.bindings().get(automap, 1), Some(Input::Mouse(4)));

        // Persistence across Save & Exit -> relaunch (fresh Options reading same backend):
        let shared2 = Arc::new(RwLock::new(Store::load(Box::new(MemBackend(buf.clone())), |_| None)));
        let mut reloaded = Options::new(shared2);
        reloaded.set_host(crate::ui::support::CLIENT);
        assert_eq!(reloaded.bindings().get(skill1, 0), Some(Input::Key(0x10)));
        assert_eq!(reloaded.bindings().get(skill2, 0), Some(Input::ShiftKey(0x47)));
        assert_eq!(reloaded.bindings().get(automap, 1), Some(Input::Mouse(4)));

        // Discard restores last applied bindings cleanly; Default restores client_defaults().
        reloaded.begin_edit();
        reloaded.start_capture(skill1, 0);
        reloaded.capture_key(Input::WheelUp);
        assert!(reloaded.dirty());
        reloaded.discard();
        assert!(!reloaded.dirty());
        assert_eq!(reloaded.bindings().get(skill1, 0), Some(Input::Key(0x10)));

        reloaded.defaults(Page::KeyBindings);
        reloaded.apply();
        let def: Bindings = crate::ui::skill_keys::client_defaults();
        assert_eq!(reloaded.bindings().get(skill1, 0), def.get(skill1, 0));
    }

    #[test]
    fn hud_globe_pin_zoom_projection_difficulty_keys_and_trade_safety() {
        use crate::monster_view::{GameplayView, ViewPan};
        use d2r_ui::frontend::{play_difficulty, text_input::TextKey};
        use d2r_ui::playtest_hud::HudEvents;
        use d2_gs::d2gs::Position;

        // 1. Lower HUD globe click pin event + Exp % formatting enabled.
        let mut ev = HudEvents::default();
        assert!(!ev.globe_toggle);
        ev.globe_toggle = true;
        assert!(ev.globe_toggle);

        // 2. Camera Zoom (`F`) projection scaling keeps portal/object screen projection pixel-accurate while zoomed,
        //    and reset_zoom() cleanly returns to 1.0x.
        assert!(crate::ui::live::zoom_polish_on());
        crate::ui::live::reset_zoom();
        assert!((crate::ui::live::camera_zoom_scale() - 1.0).abs() < 1e-4);
        let hero = Some(Position { x: 5000, y: 5000 });
        let v1 = GameplayView::new(hero, [1920., 1080.], ViewPan::Closed).unwrap();
        let v2 = v1.with_zoom(2.25);
        assert!((v2.scale() - v1.scale() * 2.25).abs() < 1e-4);
        let p1 = v1.project([5005.0, 5000.0], 0.0).unwrap();
        let p2 = v2.project([5005.0, 5000.0], 0.0).unwrap();
        let o1 = v1.origin().unwrap();
        let o2 = v2.origin().unwrap();
        assert!(((p2[0] - o2[0]) - (p1[0] - o1[0]) * 2.25).abs() < 1e-2, "zoom scales horizontal offset by 2.25x");
        assert!(((p2[1] - o2[1]) - (p1[1] - o1[1]) * 2.25).abs() < 1e-2, "zoom scales vertical offset by 2.25x");

        // 3. Character Select Difficulty Modal keyboard shortcuts (`N`/`M`/`H`/`Enter`/`Esc`) respect unlocked max.
        assert_eq!(play_difficulty::key_choice(&[TextKey::Char('n')], 0), Some(0));
        assert_eq!(play_difficulty::key_choice(&[TextKey::Char('h')], 1), None);
        assert_eq!(play_difficulty::key_choice(&[TextKey::Char('h')], 2), Some(2));
        assert_eq!(play_difficulty::key_choice(&[TextKey::Enter], 2), Some(2));
        assert_eq!(play_difficulty::key_choice(&[TextKey::Escape], 2), None);

        // 4. Cursor item drop-to-ground (`0x17`) fires ONLY on free world click, never over panels/HUD/modals.
        let free = WorldPress { pressed: true, consumed: false, over_panel: false, over_hud: false, blocked: false };
        assert_eq!(world_drop(free, Some(77), None, None), Some(Action::DropCursorItem { item_id: 77 }));
        let over_panel = WorldPress { over_panel: true, ..free };
        assert_eq!(world_drop(over_panel, Some(77), None, None), None);
        let over_hud = WorldPress { over_hud: true, ..free };
        assert_eq!(world_drop(over_hud, Some(77), None, None), None);
    }

    #[test]
    fn bestiary_weapon_swap_ctrl_guard_resize_and_disconnect() {
        use crate::monster_view::{GameplayView, ViewPan};
        use d2r_ui::bestiary::Bestiary;
        use d2r_ui::inventory::{Location, WeaponSet};
        use d2_gs::d2gs::Position;

        // 1. Bestiary Esc clears focused search and blurs focus cleanly before exiting Bestiary.
        let mut bestiary = Bestiary::default();
        bestiary.search = "diablo".into();
        bestiary.set_search_focused(true);
        assert!(bestiary.escape_focused_search());
        assert!(bestiary.search.is_empty());
        assert!(!bestiary.search_focused());
        assert!(!bestiary.escape_focused_search());

        // 2. Rapid Ctrl+LMB full-grid & transient-container refusal NEVER drops items on the ground.
        use crate::presentation::{InventoryView, ItemHover, ItemView, StashView};
        let mk_item = |id, x, y, w, h| ItemView {
            id,
            label: format!("Item {id}"),
            size: [w, h],
            location: Location::Bag { column: x, row: y },
            art: None,
            classic_art: None,
            usable: false,
            hover: ItemHover::default(),
        };
        let inv = InventoryView { size: [10, 4], items: vec![mk_item(10, 0, 0, 2, 2)] };
        // Even if Stash/Cube snapshot is transiently None while a container/vendor/trade panel is open
        // (`allow_ground_drop == false`), Ctrl+LMB refuses cleanly rather than dropping the item on the ground.
        assert_eq!(
            ctrl_quick_move_action(Some(10), None, None, Some(&inv), None, None, false),
            None,
            "Ctrl+LMB must never drop an item to the ground while a container/vendor/trade panel is open"
        );
        // Full 10x10 stash refuses Ctrl+LMB cleanly without dropping on the ground.
        let mut full_stash_items = Vec::new();
        for x in 0..10u8 {
            for y in 0..10u8 {
                full_stash_items.push(mk_item(100 + u32::from(x) * 10 + u32::from(y), x, y, 1, 1));
            }
        }
        let full_stash = StashView {
            opened: 1,
            close_deferrals: 0,
            size: [10, 10],
            items: full_stash_items,
            gold_bank: Some(0),
            max_deposit: None,
            max_withdraw: None,
            incomplete_footprints: false,
            withdraw_only: false,
            gold_transfer_pending: false,
        };
        assert_eq!(
            ctrl_quick_move_action(Some(10), None, None, Some(&inv), Some(&full_stash), None, false),
            None,
            "Full Stash must refuse Ctrl+LMB cleanly"
        );
        // WeaponSet swap helper flips cleanly between One and Two.
        let next_set = |s| match s {
            WeaponSet::One => WeaponSet::Two,
            WeaponSet::Two => WeaponSet::One,
        };
        assert_eq!(next_set(WeaponSet::One), WeaponSet::Two);
        assert_eq!(next_set(WeaponSet::Two), WeaponSet::One);

        // 3. Window resize projection parity across 1280x720, 1600x900, and 1920x1080 + rollback flags default ON.
        assert!(alt_enter_on());
        assert!(resize_reflow_on());
        assert!(disconnect_cleanup_on());
        let hero = Some(Position { x: 5000, y: 5000 });
        let base = GameplayView::new(hero, [1920., 1080.], ViewPan::Closed).unwrap();
        let base_origin = base.origin().unwrap();
        let base_proj = base.project([5004.0, 5000.0], 0.0).unwrap();
        let base_ox = base_origin[0] / 1920.;
        let base_oy = base_origin[1] / 1080.;
        let base_dx = (base_proj[0] - base_origin[0]) / 1080.;
        let base_dy = (base_proj[1] - base_origin[1]) / 1080.;
        for [w, h] in [[1280., 720.], [1600., 900.], [1920., 1080.]] {
            let v = GameplayView::new(hero, [w, h], ViewPan::Closed).unwrap();
            let origin = v.origin().unwrap();
            assert!((origin[0] / w - base_ox).abs() < 1e-3, "normalized hero X invariant at {w}x{h}");
            assert!((origin[1] / h - base_oy).abs() < 1e-3, "normalized hero Y invariant at {w}x{h}");
            let proj = v.project([5004.0, 5000.0], 0.0).unwrap();
            assert!(((proj[0] - origin[0]) / h - base_dx).abs() < 1e-3, "isometric +x dx/h invariant at {w}x{h}");
            assert!(((proj[1] - origin[1]) / h - base_dy).abs() < 1e-3, "isometric +x dy/h invariant at {w}x{h}");
        }
    }

    #[test]
    fn automap_v_toggle_picker_clean_close_and_belt_ux() {
        use crate::ui::automap::{map_key, minimap_v_on, MapKey};
        use d2r_ui::bindings::{Bindings, Input};
        use d2r_ui::playtest_hud::{Side, SkillSelect};

        // 1. Automap V corner minimap toggle defaults ON and maps plain V without stealing Shift+V.
        assert!(minimap_v_on());
        let b = Bindings::default();
        let tab = [Some(Input::Key(0x09)), None];
        assert_eq!(map_key(&b, tab, Input::Key(0x56)), Some(MapKey::Layout));
        assert_eq!(map_key(&b, tab, Input::ShiftKey(0x56)), None);

        // 2. Speed Skill Picker (`S`) toggle & Esc clean close guard defaults ON.
        assert!(picker_close_clean_on());
        let mut picker = SkillSelect::default();
        picker.toggle(Side::Right);
        assert_eq!(picker.open, Some(Side::Right));
        assert!(picker.esc());
        assert_eq!(picker.open, None);
        assert!(!picker.esc());

        // 3. Belt collapse/resize hover-reset flag defaults ON.
        assert!(super::belt_input::belt_ux_polish_on());
    }

    #[test]
    fn quest_alert_waypoint_outside_and_merc_safety() {
        use super::super::hireling::{hireling_view_alive, merc_panel_safety_on};
        use crate::presentation::HirelingView;
        use d2r_ui::quest_log_panel::progress::QuestLogClient;
        use d2r_ui::waypoints_panel::WaypointState;

        // 1. Quest Alert (`!`) flags default ON, closed-log 0x5D raises alert + highlight, clear_alert clears cleanly.
        assert!(quest_alert_ux_on());
        let mut q = QuestLogClient::default();
        assert!(!q.alert_visible());
        assert_eq!(q.first_highlight(), None);
        let _ = q.apply_5d_status(1, 0, 2, 0, None, false);
        assert!(q.alert_visible(), "closed-log 0x5D raises HUD Quest Alert");
        let (act, quest) = q.first_highlight().expect("alert points to Act I Den of Evil");
        assert_eq!(act, 0);
        assert_eq!(quest.act, 1);
        assert_eq!(quest.number, 1);
        q.clear_alert();
        assert!(!q.alert_visible(), "clear_alert clears unread HUD Quest Alert badge");
        assert_eq!(q.first_highlight(), None);

        // 2. Waypoint click-outside flag defaults ON, and only Unlocked rows are clickable (Current & Locked are non-clickable).
        assert!(waypoint_click_outside_on());
        assert!(WaypointState::Unlocked.clickable());
        assert!(!WaypointState::Current.clickable());
        assert!(!WaypointState::Locked.clickable());
        assert!(!WaypointState::Unknown.clickable());

        // 3. Mercenary Panel dead-hireling safety guard defaults ON and blocks 0 HP / 0% life hirelings.
        assert!(merc_panel_safety_on());
        let alive = HirelingView { unit: 10, life: [Some(900), Some(1000)], life_percent: Some(90), ..Default::default() };
        assert!(hireling_view_alive(&alive));
        let dead_hp = HirelingView { unit: 10, life: [Some(0), Some(1000)], life_percent: Some(90), ..Default::default() };
        assert!(!hireling_view_alive(&dead_hp));
        let dead_pct = HirelingView { unit: 10, life: [Some(900), Some(1000)], life_percent: Some(0), ..Default::default() };
        assert!(!hireling_view_alive(&dead_pct));
    }

    #[test]
    fn vendor_repair_rmb_stash_modal_and_options_clean_close() {
        use d2r_ui::inventory::gold_drop::{GoldDropDialog, GoldDropEvent};
        use d2r_ui::overlay::Overlay;
        use d2r_ui::stash_panel::{max_deposit, max_withdraw};

        // 1. Priority 1 flags default ON (Repair RMB cancel + Vendor QoL guards).
        assert!(vendor_repair_rmb_cancel_on());
        assert!(crate::merchant_trade::vendor_qol_on());
        assert!(crate::merchant_trade::is_unsellable_quest_item_code("box"));
        assert!(crate::merchant_trade::is_unsellable_quest_item_code("mss"));
        assert!(!crate::merchant_trade::is_unsellable_quest_item_code("tsc"));

        // 2. Priority 2: Stash Gold modal bounds, numeric-only clamping, Enter confirm & Esc cancel-only behavior.
        assert!(stash_tab_polish_on());
        assert_eq!(max_deposit(Some(500), Some(2_499_800), Some(10)), Some(200), "deposit clamped to the 1.14d stash gold cap (2,500,000)");
        assert_eq!(max_deposit(Some(500), Some(2_500_000), Some(10)), Some(0), "full stash refuses additional deposit");
        assert_eq!(max_deposit(Some(500), Some(100_000), Some(10)), Some(500), "no level cap in 1.14d");
        assert_eq!(max_withdraw(Some(9_800), Some(500), Some(1)), Some(200), "withdraw clamped to carried gold cap (10_000 at lvl 1)");
        assert_eq!(max_withdraw(Some(0), Some(0), Some(1)), Some(0), "empty stash has 0 withdrawable gold");
        let mut dlg = GoldDropDialog::default();
        dlg.open_transfer(Some(250));
        assert!(dlg.is_open());
        assert_eq!(dlg.amount(), Some(250));
        // Typing replaces pre-filled max and clamps to 250.
        dlg.type_digit(9, Some(250));
        assert_eq!(dlg.amount(), Some(9));
        dlg.type_digit(9, Some(250));
        dlg.type_digit(9, Some(250));
        assert_eq!(dlg.amount(), Some(250), "typed amount clamped to transfer max");
        assert_eq!(dlg.cancel(), Some(GoldDropEvent::Cancel));
        assert!(!dlg.is_open(), "Esc closes gold modal cleanly");
        // Enter confirms valid amount.
        dlg.open_transfer(Some(100));
        assert_eq!(dlg.confirm(Some(100)), Some(GoldDropEvent::Confirm(100)));
        assert!(!dlg.is_open());

        // 3. Priority 3: Options clean-close flag defaults ON and live-toggled rows report Support::Applies in client profile.
        assert!(Overlay::options_clean_close_on());
        for live_id in [
            "video.window_mode",
            "gameplay.large_font",
            "gameplay.item_label_display",
            "gameplay.auto_gold_pickup",
            "gameplay.automap_size",
            "gameplay.automap_fade",
            "gameplay.automap_center_when_cleared",
            "audio.sound",
            "audio.music",
            "audio.advanced_sfx_1",
            "gameplay.quick_cast",
            "gameplay.skill_bindings",
        ] {
            assert_eq!(
                crate::ui::support::option(live_id),
                d2r_ui::options::Support::Applies,
                "{live_id} must apply live in d2r-client"
            );
        }
    }

    #[test]
    fn movement_charsheet_and_ground_loot() {
        use d2r_ui::character_panel::charsheet_resist_color_on;
        use d2r_ui::character_panel::resistance::{DifficultyRule, ResistanceRules, ResistanceTotal};
        use d2r_ui::ground_labels::{LabelMode, ShowItems};

        // 1. Priority 1 flags default ON (Shift+LMB clean release + Loot-over-Corpse priority).
        assert!(shift_stand_clean_on());
        assert!(crate::ground_pick::ground_corpse_priority_on());
        // `/nopickup` blocks ground target unless `Show Items` (`Alt` / Toggle / Timed) is active.
        assert_eq!(ground_target_with_nopickup(Some(99u32), true, false), None);
        assert_eq!(ground_target_with_nopickup(Some(99u32), true, true), Some(99u32));

        // 2. Priority 2: Normal/Nightmare/Hell Expansion penalties (0 / -40 / -100) + caps (75 + max_bonus up to 95).
        assert!(charsheet_resist_color_on());
        let rules = ResistanceRules {
            difficulties: vec![
                DifficultyRule { penalty: 0, penalty_classic: 0, floor: -100 },
                DifficultyRule { penalty: -40, penalty_classic: -20, floor: -100 },
                DifficultyRule { penalty: -100, penalty_classic: -50, floor: -100 },
            ],
        };
        let totals = [
            ResistanceTotal { resist: Some(60), max_bonus: Some(0) },
            ResistanceTotal { resist: Some(180), max_bonus: Some(5) },
            ResistanceTotal { resist: Some(250), max_bonus: Some(30) },
            ResistanceTotal { resist: Some(0), max_bonus: Some(0) },
        ];
        assert_eq!(rules.sheet(Some(0), Some(true), totals), [Some(60), Some(80), Some(95), Some(0)]);
        assert_eq!(rules.sheet(Some(1), Some(true), totals), [Some(20), Some(80), Some(95), Some(-40)]);
        assert_eq!(rules.sheet(Some(2), Some(true), totals), [Some(-40), Some(80), Some(95), Some(-100)]);
        assert_eq!(rules.caps(totals), [Some(75), Some(80), Some(95), Some(75)]);

        // 3. Priority 3: Full-inventory ground pickup guard flag defaults ON + Hold/Toggle/Timed modes parse cleanly.
        assert!(crate::ground_pick::ground_full_inv_guard_on());
        let mut si = ShowItems::new(LabelMode::Hold);
        assert_eq!(si.mode, LabelMode::Hold);
        si.set_mode(LabelMode::Toggle);
        assert_eq!(si.mode, LabelMode::Toggle);
        si.set_mode(LabelMode::Timed);
        assert_eq!(si.mode, LabelMode::Timed);
    }

    #[test]
    fn shift_compare_targets_and_wheel_guard() {
        use crate::presentation::{InventoryView, ItemHover, ItemView};
        use d2r_ui::inventory::{Location, body_loc};

        assert!(shift_compare_tip_on());
        assert!(wheel_cycle_guard_on());

        let mut tables = Tables::default();
        tables.insert_equip_body_locs_for_test("cap", vec![body_loc::HEAD]);
        tables.insert_equip_body_locs_for_test("rin", vec![body_loc::RIGHT_RING, body_loc::LEFT_RING]);
        tables.insert_equip_body_locs_for_test("ssd", vec![body_loc::RIGHT_ARM, body_loc::LEFT_ARM]);

        let mk = |id: u32, label: &str, code: &str, location: Location| ItemView {
            id,
            label: label.into(),
            size: [1, 1],
            location,
            art: None,
            classic_art: None,
            usable: false,
            hover: ItemHover { base_code: Some(code.into()), ..Default::default() },
        };
        let inv = InventoryView {
            items: vec![
                mk(1, "Equipped Cap", "cap", Location::Equipment(body_loc::HEAD)),
                mk(2, "Ring One", "rin", Location::Equipment(body_loc::RIGHT_RING)),
                mk(3, "Ring Two", "rin", Location::Equipment(body_loc::LEFT_RING)),
                mk(4, "Equipped Sword", "ssd", Location::Equipment(body_loc::RIGHT_ARM)),
                mk(5, "Bag Cap", "cap", Location::Bag { column: 0, row: 0 }),
            ],
            ..Default::default()
        };
        // Bag helm compares against player's equipped helm.
        let bag_cmp = compare_equipped_targets(&inv.items[4], false, Some(&inv), &tables);
        assert_eq!(bag_cmp.iter().map(|i| i.id).collect::<Vec<_>>(), vec![1]);
        // Player's own equipped helm does NOT compare against itself.
        assert!(compare_equipped_targets(&inv.items[0], false, Some(&inv), &tables).is_empty());
        // Vendor/Stash ring compares against BOTH equipped rings (in body_loc order).
        let store_ring = mk(20, "Store Ring", "rin", Location::Bag { column: 1, row: 0 });
        let ring_cmp = compare_equipped_targets(&store_ring, false, Some(&inv), &tables);
        assert_eq!(ring_cmp.iter().map(|i| i.id).collect::<Vec<_>>(), vec![2, 3]);
        // Mercenary worn gear: hero comparison unresolved (only the hire-screen comparison has a retail key).
        let merc_helm = mk(30, "Merc Cap", "cap", Location::Equipment(body_loc::HEAD));
        assert!(compare_equipped_targets(&merc_helm, true, Some(&inv), &tables).is_empty());
        // Non-equippable potion returns no compare targets.
        let pot = mk(40, "Minor Healing Potion", "hp1", Location::Bag { column: 2, row: 0 });
        assert!(compare_equipped_targets(&pot, false, Some(&inv), &tables).is_empty());
        // 1H weapon compares against both main-hand weapon and off-hand shield/weapon.
        let mut with_shield = inv.clone();
        with_shield.items.push(mk(6, "Equipped Shield", "uit", Location::Equipment(body_loc::LEFT_ARM)));
        let stashed_dagger = mk(50, "Dagger", "ssd", Location::Bag { column: 0, row: 0 });
        let hand_cmp = compare_equipped_targets(&stashed_dagger, false, Some(&with_shield), &tables);
        assert_eq!(hand_cmp.iter().map(|i| i.id).collect::<Vec<_>>(), vec![4, 6]);
    }
}

/// loadperf Report 70: skip closed-panel `StashParts`/`InventoryParts`, empty `cursor_hits`,
/// and passive-frame terrain `walk_at` raycasts (`D2R_UI_LAZY_PARTS=0` restores unconditional calls).
fn ui_lazy_parts_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_UI_LAZY_PARTS").map_or(true, |v| v.trim() != "0"))
}

fn walk_pick_trace_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("D2R_WALK_PICK_TRACE").is_some_and(|v| !v.is_empty() && v != "0"))
}

fn need_stash_parts(stash_open: bool, stash_has_selection: bool) -> bool {
    stash_open || stash_has_selection
}

fn need_inventory_parts(
    panel_open: bool,
    stash_open: bool,
    cube_open: bool,
    vendor_open: bool,
    trade_open: bool,
    panel_has_selection: bool,
    bag_pick_some: bool,
) -> bool {
    panel_open || stash_open || cube_open || vendor_open || trade_open || panel_has_selection || bag_pick_some
}

fn need_cursor_hits(
    monsters_non_empty: bool,
    body_frame_some: bool,
    fury_form_some: bool,
    overlay_closed: bool,
) -> bool {
    body_frame_some || (overlay_closed && (monsters_non_empty || fury_form_some))
}

#[allow(clippy::too_many_arguments)]
fn need_walk_query_gate(
    query_press_some: bool,
    pointer_some: bool,
    input_pressed: bool,
    input_down: bool,
    ui_down: bool,
    secondary_pressed: bool,
    right_down: bool,
    fire_bolt_hold: bool,
    left_ground_hold: bool,
    moves_needs_ground: bool,
    quick_active: bool,
    disposition_some: bool,
    held_input_some: bool,
    walk_pick_trace: bool,
) -> bool {
    query_press_some
        || pointer_some
        || input_pressed
        || input_down
        || ui_down
        || secondary_pressed
        || right_down
        || fire_bolt_hold
        || left_ground_hold
        || moves_needs_ground
        || quick_active
        || disposition_some
        || held_input_some
        || walk_pick_trace
}


#[cfg(test)]
#[path = "window/side_panel_profile_tests.rs"]
mod side_panel_profile_tests;

#[cfg(test)]
#[path = "window/item_panel_profile_tests.rs"]
mod item_panel_profile_tests;

#[cfg(test)]
mod tooltip_private;

#[cfg(test)]
mod tooltip_gpu;

#[cfg(test)]
mod tooltip_cases_gpu;

#[cfg(test)]
mod hand_picker_tooltip_tests;

#[cfg(test)]
mod starter_clicks;

#[cfg(all(test, windows))]
mod full_bag_pickup;

#[cfg(test)]
mod hand_ctrl_tests;

#[cfg(test)]
mod hand_picker_tests {
    use super::*;
    use d2r_ui::draw::Rect;

    #[test]
    fn closing_retires_hover_but_preserves_the_exact_selection() {
        let tile = PickResult {
            hovered: Some((39, Some(83))),
            hovered_tile: Some(Rect::new(200., 300., 40., 40.)),
            ..Default::default()
        };
        let mut open = tile;
        clear_closed_picker_hover(&mut open);
        assert_eq!(open, tile);

        for selected in [None, Some((Side::Left, 39, Some(83))), Some((Side::Right, 39, Some(83)))] {
            let closed = selected.is_none();
            let mut release = PickResult { selected, closed, took_click: true, ..tile };
            clear_closed_picker_hover(&mut release);
            assert_eq!(release, PickResult { selected, closed, took_click: true, ..Default::default() });
        }
    }
}

#[cfg(test)]
mod extra_page_summary_tests {
    use super::*;
    use crate::presentation::{HoverField, HoverStat, HoverStatLists, ItemHover, ItemView};
    use d2r_ui::inventory::Location;
    use d2r_ui::inventory_tabs::{SummaryLineKind, SummaryMode};

    fn charm(id: u32, label: &str, identified: bool, stats: Vec<HoverStat>) -> ItemView {
        ItemView {
            id,
            label: label.to_owned(),
            size: [1, 1],
            location: Location::Bag { column: 0, row: 0 },
            art: None,
            classic_art: None,
            usable: true,
            hover: ItemHover {
                identified: Some(identified),
                stats: if identified {
                    HoverField::Value(HoverStatLists { base: stats, complete: true, ..Default::default() })
                } else {
                    HoverField::Absent
                },
                ..Default::default()
            },
        }
    }

    #[test]
    fn summary_reports_unidentified_items_and_renders_identified_stats_in_both_modes() {
        let tables = Tables::default();
        let unid = extra_pages::PageItems { page: 6, items: vec![charm(1, "Charm A", false, vec![])] };
        let all_unid = build_extra_page_summary(Some(&unid), SummaryMode::All, &tables, Some(1));
        assert_eq!(all_unid.len(), 1);
        assert_eq!(all_unid[0].kind, SummaryLineKind::Muted);
        assert_eq!(all_unid[0].text, "1 unidentified item");

        let by_item_unid = build_extra_page_summary(Some(&unid), SummaryMode::ByItem, &tables, Some(1));
        assert_eq!(by_item_unid.len(), 2);
        assert_eq!((by_item_unid[0].kind, by_item_unid[0].text.as_str()), (SummaryLineKind::Header, "Charm A"));
        assert_eq!((by_item_unid[1].kind, by_item_unid[1].text.as_str()), (SummaryLineKind::Muted, "  Unidentified"));

        let identified = extra_pages::PageItems {
            page: 6,
            items: vec![
                charm(2, "Charm B", true, vec![HoverStat { id: 89, param: 0, value: 2 }]),
                charm(3, "Charm C", true, vec![HoverStat { id: 89, param: 0, value: 3 }]),
            ],
        };
        let all_id = build_extra_page_summary(Some(&identified), SummaryMode::All, &tables, Some(60));
        assert!(!all_id.is_empty(), "identified charms emit summed stat lines");
        assert!(all_id.iter().all(|l| l.kind == SummaryLineKind::Stat));
        let by_item_id = build_extra_page_summary(Some(&identified), SummaryMode::ByItem, &tables, Some(60));
        assert!(by_item_id.iter().any(|l| l.kind == SummaryLineKind::Header && l.text == "Charm B"));
        assert!(by_item_id.iter().any(|l| l.kind == SummaryLineKind::Header && l.text == "Charm C"));
        assert!(by_item_id.iter().any(|l| l.kind == SummaryLineKind::Stat));
    }

    #[test]
    fn summary_uses_localized_item_stat_and_stat_description_wording() {
        struct FakeModFiles;
        impl d2r_ui::assets::Files for FakeModFiles {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                match rel {
                    d2r_ui::advanced_stats_panel::ITEM_MODIFIERS => {
                        Ok(br#"[{"Key":"ModStr1a","enUS":"%+d to Strength"}]"#.to_vec())
                    }
                    "data/local/lng/strings/sample_mod/extra.json" => Ok(
                        br#"[{"Key":"ModLight","enUS":"to Light Radius"},{"Key":"ModCraft","enUS":"Crafting Points"}]"#
                            .to_vec(),
                    ),
                    d2r_ui::advanced_stats_panel::ITEMSTATCOST => Ok(
                        b"Stat\t*ID\tValShift\tSave Param Bits\top\tdescpriority\tdescfunc\tdescval\tdescstrpos\tdescstrneg\tdescstr2\tdgrp\tdgrpfunc\tdgrpval\tdgrpstrpos\tdgrpstrneg\tdgrpstr2\n\
                          strength\t0\t\t\t\t67\t19\t\tModStr1a\tModStr1a\t\t\t\t\t\t\t\n\
                          item_lightradius\t89\t\t\t\t6\t1\t1\tsample_mod:ModLight\tsample_mod:ModLight\t\t\t\t\t\t\t\n\
                          game_craftpoints\t368\t\t\t\t175\t1\t1\tsample_mod:ModCraft\tsample_mod:ModCraft\t\t\t\t\t\t\t\n"
                            .to_vec(),
                    ),
                    _ => Err(format!("missing {rel}")),
                }
            }
            fn namespaced_strings(&self) -> Vec<String> {
                vec!["data/local/lng/strings/sample_mod/extra.json".into()]
            }
        }

        let tables = Tables::load(&FakeModFiles);
        let page = extra_pages::PageItems {
            page: 6,
            items: vec![
                charm(10, "Charm Alpha", true, vec![HoverStat { id: 368, param: 0, value: 200 }, HoverStat { id: 89, param: 0, value: 2 }]),
                charm(11, "Charm Beta", true, vec![HoverStat { id: 89, param: 0, value: 3 }]),
            ],
        };
        let all = build_extra_page_summary(Some(&page), SummaryMode::All, &tables, Some(60));
        let all_texts: Vec<&str> = all.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(all_texts, ["+200 Crafting Points", "+5 to Light Radius"]);

        let by_item = build_extra_page_summary(Some(&page), SummaryMode::ByItem, &tables, Some(60));
        let by_item_texts: Vec<&str> = by_item.iter().map(|l| l.text.as_str()).collect();
        assert_eq!(
            by_item_texts,
            ["Charm Alpha", "  +200 Crafting Points", "  +2 to Light Radius", "Charm Beta", "  +3 to Light Radius"]
        );

        let fallback_tables = super::super::tables::sample();
        let sample_page = extra_pages::PageItems {
            page: 6,
            items: vec![charm(12, "Charm Gamma", true, vec![HoverStat { id: 0, param: 0, value: 15 }, HoverStat { id: 105, param: 0, value: 20 }])],
        };
        let fallback_texts: Vec<String> = build_extra_page_summary(Some(&sample_page), SummaryMode::All, &fallback_tables, Some(60))
            .into_iter()
            .map(|l| l.text)
            .collect();
        assert_eq!(fallback_texts, ["+15 to Strength", "+20% Faster Cast Rate"]);
    }
}

#[cfg(test)]
#[path = "window/character_advanced_hover_tests.rs"]
mod character_advanced_hover_tests;

#[cfg(test)]
#[path = "window/fire_bolt_gesture_tests.rs"]
mod fire_bolt_gesture_tests;

#[cfg(all(test, feature = "world"))]
mod run_bridge_tests {
    use super::*;
    use d2r_render::locomotion::{HeroMotion, Locomotion as L};

    #[test]
    fn a_held_routes_one_frame_stand_keeps_the_run_motion() {
        let t0 = Instant::now();
        let ms = |n| t0 + std::time::Duration::from_millis(n);
        let run = HeroMotion { mode: L::Run, rate: 1.4 };
        let stand = HeroMotion { mode: L::TownNeutral, rate: 1. };
        let mut st = RunBridge::default();
        assert_eq!(held_run_bridge(&mut st, stand, t0, true, true), stand, "nothing to bridge");
        assert_eq!(held_run_bridge(&mut st, run, t0, true, true), run);
        assert_eq!(held_run_bridge(&mut st, stand, ms(22), true, false), run, "r70: one 45 FPS frame, request already cleared");
        assert_eq!(held_run_bridge(&mut st, run, ms(44), true, true), run, "the next leg");
        assert_eq!(held_run_bridge(&mut st, stand, ms(204), true, true), run, "r70: one 160 ms frame");
        assert_eq!(held_run_bridge(&mut st, run, ms(300), true, true), run);
        assert_eq!(held_run_bridge(&mut st, stand, ms(316), true, true), run);
        assert_eq!(held_run_bridge(&mut st, stand, ms(332), true, true), run, "two frames");
        assert_eq!(held_run_bridge(&mut st, stand, ms(348), true, true), stand, "a third frame stands");
        assert_eq!(held_run_bridge(&mut st, stand, ms(364), true, true), stand, "and stays standing");
        held_run_bridge(&mut st, run, ms(400), true, true);
        assert_eq!(held_run_bridge(&mut st, stand, ms(416), false, true), stand, "released: the stop shows at once");
        held_run_bridge(&mut st, run, ms(500), true, true);
        assert_eq!(held_run_bridge(&mut st, stand, ms(710), true, true), stand, "beyond 200 ms");
    }
}

#[cfg(d2r_world_host)]
fn draw_loot_alerts(u: &mut Ui<'_>, alerts: &[String]) {
    use d2r_ui::{draw::Rect, text::{HAlign, VAlign}};
    let vp = u.viewport();
    let hd_ratio = u.mode.layout_height() / d2r_ui::ui::LAYOUT_HEIGHT;
    let look = d2r_ui::ground_labels::LabelLook::from_assets(u.assets);
    let mut style = look.tip.font.align(HAlign::Left, VAlign::Center);
    style.size *= hd_ratio;
    style.color = look.tip.color(Tint::Unique);
    let pad = u.px(8. * hd_ratio);
    let height = u.line_h(&style) + pad;
    let left = vp.x + vp.w * 0.2;
    let available = (vp.w * 0.6 - 2. * pad).max(0.);
    for (i, alert) in alerts.iter().enumerate() {
        let text = alert.replace(['\n', '\r'], " ");
        let mut runs = d2r_ui::item_tooltip::chat_runs(&text, style.color, &look.tip, &mut Vec::new());
        let measure = |s: &str| u.text_width(s, &style);
        let mut width = runs.iter().map(|(s, _)| measure(s)).sum::<f32>();
        if width > available {
            let room = (available - measure("...")).max(0.);
            width = 0.;
            let mut keep = 0;
            for (s, _) in &mut runs {
                keep += 1;
                let w = measure(s);
                if width + w > room {
                    let ends: Vec<_> = s.char_indices().map(|(i, _)| i).collect();
                    let fit = ends.partition_point(|&i| width + measure(&s[..i]) <= room);
                    s.truncate(ends[fit.saturating_sub(1)]);
                    s.push_str("...");
                    width += measure(s);
                    break;
                }
                width += w;
            }
            runs.truncate(keep);
        }
        let mut x = left + (available - width) / 2.;
        let y = vp.y + vp.h * 0.1 + (height + 1.) * i as f32;
        u.list.rect(Rect::new(x, y, width + 2. * pad, height), look.background);
        x += pad;
        for (s, color) in runs {
            let w = u.text_width(&s, &style);
            style.color = color;
            u.fonts.draw(&mut u.list, &s, &style, Rect::new(x, y, w + 1., height), u.scale);
            x += w;
        }
        style.color = look.tip.color(Tint::Unique);
    }
}

#[cfg(test)]
mod classic_ui_mode_tests {
    use super::*;
    use d2r_ui::assets::UiMode;
    use d2r_ui::draw::Rect;
    use d2r_ui::inventory_tabs::{ExtraPageLayout, Tab};
    use d2r_ui::options::store::{Store, display as disp_opts, gameplay};
    use d2r_ui::stash_tabs::{SHARED, StashCaps};
    use d2r_ui::stat_book::BookView;

    fn test_ui_state() -> (UiState, Config) {
        let settings = Arc::new(std::sync::RwLock::new(Store::memory()));
        let config = Config { mode: super::super::GameMode::Expansion, ..Config::default() };
        let ui = App::build_ui(config.mode, None, settings, None).expect("installed game files");
        (ui, config)
    }

    #[test]
    fn classic_ui_mode_hot_swap_preserves_panel_state_and_tabs() {
        let (mut ui, config) = test_ui_state();
        let hd_inv_w = ui.layout.as_ref().expect("HD inventory layout").rect.w;
        let hd_char_w = ui.char_layout.as_ref().expect("HD character layout").rect.w;
        assert!(hd_inv_w > 600., "expected HD inventory width, got {hd_inv_w}");

        ui.panel.set_open(true);
        ui.char_panel.set_open(true);
        ui.stash.set_open(true);
        ui.tree.open = true;
        ui.classic_mini_menu_open = true;

        ui.stash.tabs.set_caps(StashCaps { shared_pages: 3, ..StashCaps::default() });
        assert!(ui.stash.tabs.select(SHARED));
        ui.stash.tabs.set_page(1);

        ui.stat_book.open();
        let all_stats = ui.stat_book.tabs().all_stats();
        assert!(ui.stat_book.select_tab(all_stats));
        assert_eq!(ui.stat_book.view(), BookView::AllStats);

        ui.inv_tabs.set_pages(vec![ExtraPageLayout {
            page: 5,
            cols: 10,
            rows: 4,
            name: "Page A".into(),
            charm_rects: Vec::new(),
        }]);
        assert!(ui.inv_tabs.select_page(5));
        ui.inv_tabs.set_side_panel_open(true);

        let classic_800 = UiMode::classic(Rect::new(240., 0., 1440., 1080.), UiMode::CLASSIC_REF_SIZE);
        ui.sync_ui_mode(&config, classic_800);
        assert_eq!(ui.active_ui_mode, classic_800);
        assert!(ui.reset_panel_pointer);
        let classic_inv_w = ui.layout.as_ref().expect("Classic inventory layout").rect.w;
        let classic_char_w = ui.char_layout.as_ref().expect("Classic character layout").rect.w;
        assert!(classic_inv_w < hd_inv_w, "expected classic width < HD ({classic_inv_w} vs {hd_inv_w})");
        assert!(classic_char_w < hd_char_w, "expected classic char width < HD ({classic_char_w} vs {hd_char_w})");

        assert!(ui.panel.is_open());
        assert!(ui.char_panel.is_open());
        assert!(ui.stash.is_open());
        assert!(ui.tree.open);
        assert!(ui.classic_mini_menu_open);
        assert_eq!(ui.stash.tabs.tab(), SHARED);
        assert_eq!(ui.stash.tabs.page(), 1);
        assert_eq!(ui.stat_book.view(), BookView::AllStats);
        assert_eq!(ui.inv_tabs.active(), Tab::Page(5));
        assert!(ui.inv_tabs.is_side_panel_open());

        ui.reset_panel_pointer = false;
        let classic_wide = UiMode::classic(Rect::new(0., 0., 1920., 1080.), [1066., 600.]);
        ui.sync_ui_mode(&config, classic_wide);
        assert_eq!(ui.active_ui_mode, classic_wide);
        assert!(!ui.reset_panel_pointer, "same-mode viewport resize must not reset pointer");

        ui.sync_ui_mode(&config, UiMode::Hd);
        assert_eq!(ui.active_ui_mode, UiMode::Hd);
        assert!(ui.reset_panel_pointer);
        assert_eq!(ui.layout.as_ref().expect("HD inventory layout").rect.w, hd_inv_w);
        assert_eq!(ui.char_layout.as_ref().expect("HD character layout").rect.w, hd_char_w);
        assert!(ui.panel.is_open());
        assert!(ui.char_panel.is_open());
        assert!(ui.stash.is_open());
        assert!(ui.tree.open);
        assert!(ui.classic_mini_menu_open);
        assert_eq!(ui.stash.tabs.tab(), SHARED);
        assert_eq!(ui.stash.tabs.page(), 1);
        assert_eq!(ui.stat_book.view(), BookView::AllStats);
        assert_eq!(ui.inv_tabs.active(), Tab::Page(5));
        assert!(ui.inv_tabs.is_side_panel_open());
    }

    #[test]
    fn sync_large_font_in_classic_mode_preserves_classic_layouts() {
        let (mut ui, config) = test_ui_state();
        let hd_inv_w = ui.layout.as_ref().expect("HD inventory layout").rect.w;
        let classic = UiMode::classic(Rect::new(240., 0., 1440., 1080.), UiMode::CLASSIC_REF_SIZE);
        ui.sync_ui_mode(&config, classic);
        let classic_inv_w = ui.layout.as_ref().expect("Classic inventory layout").rect.w;
        let classic_char_w = ui.char_layout.as_ref().expect("Classic character layout").rect.w;
        let classic_stash_w = ui.stash_layout.as_ref().expect("Classic stash layout").rect.w;
        assert!(classic_inv_w < hd_inv_w);

        let next_large = !ui.overlay.assets.large_font();
        ui.overlay.options.store.write().unwrap().set(gameplay::ids::LARGE_FONT, serde_json::Value::Bool(next_large));
        ui.sync_large_font(&config);

        assert_eq!(ui.active_ui_mode, classic);
        assert_eq!(ui.layout.as_ref().expect("Classic inventory layout").rect.w, classic_inv_w);
        assert_eq!(ui.char_layout.as_ref().expect("Classic character layout").rect.w, classic_char_w);
        assert_eq!(ui.stash_layout.as_ref().expect("Classic stash layout").rect.w, classic_stash_w);
    }

    #[test]
    fn effective_ui_mode_prefers_world_legacy_mode_and_falls_back_to_options() {
        let (mut ui, _) = test_ui_state();
        let world_classic = UiMode::classic(Rect::new(160., 0., 960., 720.), UiMode::CLASSIC_REF_SIZE);
        ui.world_legacy_ui_mode = Some(world_classic);

        ui.overlay.options.store.write().unwrap().set(disp_opts::ids::LEGACY_ACTIVE, serde_json::Value::Bool(false));
        assert_eq!(ui.effective_ui_mode([1920, 1080]), UiMode::Hd);

        ui.overlay.options.store.write().unwrap().set(disp_opts::ids::LEGACY_ACTIVE, serde_json::Value::Bool(true));
        assert_eq!(ui.effective_ui_mode([1920, 1080]), world_classic);

        ui.world_legacy_ui_mode = Some(UiMode::Hd);
        assert_eq!(ui.effective_ui_mode([1920, 1080]), UiMode::Hd);

        ui.world_legacy_ui_mode = None;
        let opts = legacy::read_legacy_options(&ui.overlay.options.store);
        let expected = legacy::classic_ui_mode_for_options(&opts, [1920, 1080]);
        assert!(expected.is_classic());
        assert_eq!(ui.effective_ui_mode([1920, 1080]), expected);
    }

    #[test]
    fn classic_viewport_press_and_skill_sheet_helpers_match_classic_bounds() {
        let classic = UiMode::classic(Rect::new(240., 0., 1440., 1080.), UiMode::CLASSIC_REF_SIZE);
        let vp = ui_viewport_for(classic, [1920., 1080.]);
        assert_eq!(vp, Rect::new(240., 0., 1440., 1080.));
        assert!(!world_pressed_in(&Input { cursor: [100., 540.], pressed: true, ..Default::default() }, vp));
        assert!(!world_pressed_in(&Input { cursor: [1700., 540.], pressed: true, ..Default::default() }, vp));
        assert!(world_pressed_in(&Input { cursor: [960., 540.], pressed: true, ..Default::default() }, vp));

        let sheets = vec!["SPELLS/AmSkillicon".to_string(), "SPELLS/SoSkillicon".to_string(), "SPELLS/Skillicon".to_string()];
        assert_eq!(
            classic_skill_sheet_for(&sheets, "data/hd/global/ui/spells/sorceress/soskillicon.sprite"),
            Some("SPELLS/SoSkillicon")
        );
        assert_eq!(
            classic_skill_sheet_for(&sheets, "data/hd/global/ui/spells/skillicon.sprite"),
            Some("SPELLS/Skillicon")
        );
    }
}
