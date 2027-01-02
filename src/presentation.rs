//! Gameplay presentation: a window that draws the lower HUD with the belt, the monster title, the character panel
//! and the inventory from the installed game files with the shared ui widgets and its wgpu sprite renderer.
//!
//! The network side never waits for the window:
//! - [`Publisher::publish`] stores the latest [`Snapshot`] and wakes the window;
//! - the window turns clicks into [`Action`]s on a channel ([`Actions`]) that any thread can drain.
//!
//! Ending, from either side:
//! - the user closes the window: [`Publisher::is_closed`] turns true at once and [`Action::Closed`] is sent;
//! - the network ends: [`Publisher::disconnect`], or dropping the last [`Publisher`] clone, wakes the window and
//!   closes it ([`Presenter::run`] then returns `Ok`; the network side reports its own error).
//!
//! [`run_offline`] opens the same window without a server, with an AUTHORED sample snapshot, for human visual checks.
//!
//! [`Presenter::run`] owns the window and its event loop. It blocks, and on macOS it has to run on
//! the main thread. [`Presenter::spawn`] runs it on its own thread where the platform allows that.

pub mod belt_input;
pub mod bestiary_live; // The unattended live-window Bestiary run (D2R_CLIENT_BESTIARY_SCRIPT)
pub mod bestiary_input; // Mouse orbit, drag and wheel zoom of the Bestiary render view
pub mod cube;
pub mod hireling;
pub mod party; // The Party screen (partypanelhd.json) with the session roster
pub mod message_log; // The game message lines (hudmessagepanelhd.json)
pub mod chat_box; // The chat input box (chatpanelhd.json)
pub mod chat_window;
pub mod trade; // The player trade panel (tradelayouthd.json)
pub mod hire; // The hire list (hiremenupanelhd.json)
mod party_relations; // The Party screen's squelch / hostile requests
pub mod trade_request; // The trade request dialogs of states 1 / 2 (npcdialogpanelhd.json)
pub mod scroll; // The quest scroll window (scrollofinifusshd.json, 0x3E)
pub mod imbue; // The item slot window (imbueitemspanelhd.json, the orifice 0x58 / 0x44)
pub mod legacy_hud; // Classic 2D legacy HUD, globes, skill speedbar, belt, mini-panel and DC6 cursor bridge
pub mod legacy_overlay; // Classic 2D legacy overlays, menus, NPC dialogs, tooltips, modals and coordinator
pub mod legacy_panels; // Classic 2D legacy side panels bridge
mod hud_dump; // The GPU dump test of the lane HUD pieces (WIRE_GPU_DUMP)
pub mod terror_entry;
#[cfg(feature = "world")]
pub mod terror_shake;
pub mod level_banner; // the level entry title (hudlevelnameshd.json)
pub mod level_up;
pub mod model;
#[cfg(feature = "world")]
pub mod npc_body_frame;
pub mod fury_observer;
pub mod npc_menu;
pub mod npc_quest_text; // clientitems (NET.client-wiring.c2s.31.shown-text-hook)
pub mod object_scroll;
pub mod quest;
pub mod panels; // The Quest Log dialogue replay (questlogspeechpanelhd.json) and the panel dump test
mod side_panel_input;
pub mod skill_hover_damage;
pub mod skill_desc; // Skilldesc.txt tooltips (tree, skill bar) from installed tables
pub mod sheet_tips; // Character sheet hover tooltips
pub mod skill_ui; // Draws the skill tooltips, the tree's granted ranks and the weapon swap hover
pub mod tables;
pub mod vendor;
mod vendor_buy_verify; // The classic Buy verify dialog of a left click on a store item
mod vendor_repair;
pub mod vendor_prices; // classes: computed (classic formula) store prices, not server quotes
pub mod waypoint;
/// crates/client-split: the window parts the library uses; the window itself (presentation/window.rs) is in the
/// bin, which re-exports these under the same paths.
pub mod window {
    pub mod window_core;
    pub mod move_input; // Walk / run input (`move_input` module note)
    pub use window_core::*;
    pub use move_input::{GroundLeg, GroundPress, GroundRouteOffer, GroundWriteResult, world_audio_ready};
}

/// The wgpu backend the world host opens its device on: DX12 on Windows, Metal on macOS, Vulkan elsewhere (Linux).
pub const WORLD_BACKEND: &str = if cfg!(windows) { "dx12" } else if cfg!(target_os = "macos") { "metal" } else { "vulkan" };

/// Standalone UI windows and headless captures use only DX12 on Windows. Set the mask
/// before instance creation so wgpu never initializes another backend for these paths.
pub fn ui_instance_descriptor() -> wgpu::InstanceDescriptor {
    let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
    if cfg!(windows) {
        desc.backends = wgpu::Backends::DX12;
    } else if cfg!(target_os = "macos") {
        desc.backends = wgpu::Backends::METAL;
    }
    desc
}

/// Prewarm the UI `wgpu::Instance` off `[main]` (`D2R_UI_GFX_OVERLAP=0` off).
pub(crate) fn prewarm_ui_instance() {
    window::prewarm_ui_instance();
}

pub use window::{GroundLeg, GroundPress, GroundRouteOffer, GroundWriteResult, world_audio_ready};
pub use crate::play::ground_route::{GroundLive, GroundQueued};
pub mod world_view;

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};

pub use d2r_ui::inventory::{Location, MoveRequest, WeaponSet};
pub use d2r_ui::monster_target::Rank as TargetRank;
pub use d2r_ui::playtest_hud::Side as SkillSide;
pub use d2r_ui::character_panel::resistance::ResistanceTotal;
pub use d2r_ui::vendor_panel::VendorMode;
pub use d2r_ui::merchant_prices::{ComputedPrice, RepairTip}; // classes: a computed store price, never a server quote

use crate::world::{PlayerHud, SkillOwner};

/// Confirmed collection and reward state, independent of the Bank window.
#[derive(Clone, Debug)]
pub struct ChronicleView {
    pub generation: u64,
    pub pending: bool,
    pub progress: d2r_ui::chronicle::model::Progress,
}

/// What the window shows. The game state owner builds it from the server's packets.
#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub fury_form: Option<fury_observer::Activation>,
    pub hud: PlayerHud,
    /// Connected one-point offers in server stat order. Read-only frames have no offers.
    pub stat_point_offers: [Option<d2_gs::ui_commands::StatPointOffer>; 4],
    /// None: the panel shows the bag and the equipment slots without items.
    pub inventory: Option<Arc<InventoryView>>,
    /// The weapon set that is not in use, at the body locations 11 and 12. No panel draws it.
    pub other_weapons: Arc<Vec<ItemView>>,
    /// Item ID and arrival in each occupied hand, retained across coalesced window updates.
    pub hand_arrivals: [Option<(u32, u64)>; 2],
    /// Item ID and arrival in each occupied body location (1..=10), retained across coalesced window updates.
    pub equip_arrivals: [Option<(u32, u64)>; 10],
    /// Latest rejected stash unequip, even when both panels are unchanged.
    pub stash_unequip_refusal: Option<(u64, u32, d2r_ui::stash_panel::StashMove)>,
    /// Births of the locally owned bag items in this connected frame.
    pub bag_belt_cursor_empty: bool,
    pub bag_move_births: Option<Arc<[crate::inventory_actions::BagBirth]>>,
    /// Gold carried; None: the panel draws no amount.
    pub gold: Option<u32>,
    /// Active weapon set (Expansion swap tabs); None: no tab is drawn active.
    pub weapon_set: Option<WeaponSet>,
    /// The character's belt; None: not known (the HUD's bottom row stays empty and the belt does not open).
    pub belt: Option<Arc<BeltView>>,
    /// The server's cursor item of the local player; None: the server cursor is empty or not known. The window draws
    /// it at the pointer above every panel (`d2r_ui::inventory::cursor_item`), and its panels keep no local carry
    /// while it is some (one cursor item per player).
    pub cursor_item: Option<CursorItemView>,
    pub equipment_frame: Option<Arc<crate::inventory_actions::EquipmentFrame>>,
    pub bag_drop_birth: Option<crate::inventory_actions::CursorBirth>,
    /// The stored or belt item the server put into targeting mode (0x3F
    /// with a spell icon after a use, e.g. an identify scroll or tome). A left press on another inventory item uses
    /// it on that item (0x27).
    pub item_targeting: Option<u32>,
    /// The 0x3F SpellIcon cursor byte alongside `item_targeting`.
    pub item_targeting_cursor: Option<u8>,
    /// The monster title; None draws nothing. Only a target the game state owner actually knows (module note of
    /// [`TargetView`]); never a guess.
    pub target: Option<TargetView>,
    /// The server accepts at most the lesser of carried gold and 10,000 times level per drop.
    /// When `UiCommandGuard::max_gold_drop` is unknown, the dialog disables OK.
    pub max_gold_drop: Option<u32>,
    /// The character's skill ranks for the skill tree; None: not known (the tree draws no counters).
    pub skills: Option<Arc<SkillsView>>,
    /// The personal stash, Some only while the game state owner has confirmed that the server keeps it open (the stash
    /// data owner's open / closed state); None: closed or not confirmed, the stash panel stays closed. The window opens
    /// the panel from this alone: there is no stash key.
    pub stash: Option<Arc<StashView>>,
    /// Negotiated independently of whether a complete Bank image can be drawn.
    pub shared_negotiated: bool,
    /// The server takes stash requests for bag rows past the fourth.
    pub stash_bag_rows: bool,
    /// True when the active native edition supports advanced stackable material tabs (Reign of the Warlock).
    pub stash_advanced: bool,
    pub shared_bank: Option<Arc<SharedBank>>,
    /// The local player's items on the `player-pages` extra pages, by page id, at bag cells; None: none known.
    pub extra_pages: Option<Arc<[(u8, Vec<ItemView>)]>>,
    pub chronicle: Option<Arc<ChronicleView>>,
    pub stash_clicks: Option<Arc<[crate::inventory_actions::StashClick]>>,
    /// ui: the Horadric Cube, Some only while the game state owner holds the server's cube open (0x77 21,
    /// `d2_gs::cube_commands::CubeSession`; `crate::cube_view`); None: closed or not confirmed, the cube
    /// panel stays closed. No key opens it.
    pub cube: Option<Arc<CubeView>>,
    /// Horadric Cube page contents while Stash is open and the local player owns a Horadric Cube.
    pub stash_cube: Option<Arc<CubeView>>,
    /// The game's difficulty (0 Normal, 1 Nightmare, 2 Hell) and Expansion flag as the server confirmed them at join
    /// (game flags message, `d2_gs::d2gs::Session::flags`); None: not confirmed, the resistance boxes stay
    /// blank.
    pub difficulty: Option<usize>,
    /// Active monster difficulty scaling requested for this session (`Auto` or `Custom(1..=8)`).
    pub difficulty_scaling: Option<crate::wire::chat_input::PlayersScaling>,
    pub expansion: Option<bool>,
    /// Explicit stat TOTALS per resistance box, fire, cold, lightning, poison (`character_panel::resistance`: the
    /// resistance and its maximum-resistance stat, base + items + skills + states). Default: all unknown. Never filled
    /// from `PlayerHud::attributes`: those are base values (0x1D..0x1F).
    pub resistance_totals: [ResistanceTotal; 4],
    /// Complete, nonzero stat TOTALS of the local player, `(itemstatcost id, value in stat units)` ascending, for the
    /// Advanced Stats rows (vigor-shock `character_stats`: base attributes + items + states + op rows). A stat with
    /// any unknown source is absent. Default: none.
    pub stat_totals: Vec<(u16, i32)>,
    /// Character sheet defense includes base attributes, items and states. Leave it blank if any input is
    /// unknown or a rule is unsupported (Holy Shield or armor operations 5, 6 and 7).
    pub defense_total: Option<i32>,
    /// Boosted presentation Max Life / Max Mana / Max Stamina denominators (and 8.8 Max Stamina)
    /// computed from installed tables and confirmed base/item/state sources; None falls back to raw base `hud.max_*`.
    pub vital_maxima: [Option<u32>; 3],
    pub vital_max_stamina_q8: Option<u32>,
    /// The left and right skills' attack ratings include skill and item percentages. The skill's `descatt`
    /// controls visibility. Leave the rating blank if inputs are missing or a rule is unsupported, including
    /// dual wielding, weapon masteries, skill formulas and uncertain skill levels.
    pub attack_ratings: [Option<u32>; 2],
    /// Character sheet damage ranges include elemental bonuses for Attack and `descdam` 7 skills with a
    /// plain level formula in `ddam calc` (Jab, Impale and Fend). The skill's `descdam` controls visibility.
    /// Leave the range blank for unknown inputs, other skills, dual wielding, masteries, poison or
    /// runeword enhanced damage.
    pub attack_damages: [Option<[u32; 2]>; 2],
    /// The local player's hireling as the game state owner confirmed it ([`hireling_of`]); None: no hireling or not
    /// confirmed (the hireling panel stays closed and the Mercenary Screen key does nothing).
    pub hireling: Option<Arc<HirelingView>>,
    /// When the local player has no living hireling and the server reported a hireling death (`0x9B`)
    /// awaiting town NPC resurrection, carries the localized name (when resolved) and revive cost.
    pub hireling_dead: Option<DeadHirelingStatus>,
    /// The game's player roster for the Party screen (`crate::party_feed`, player-companions HOOK); None before the
    /// local player is known (the screen then lists nobody).
    pub party: Option<Arc<crate::party_feed::PartyView>>,
    /// Same-level remote party coordinates with explicit area and current roster custody.
    pub party_automap: Option<crate::wire::automap_party::ConfirmedView>,
    /// The server's quest values of this game (character and difficulty), raw: 0x28 record, 0x52 status list, last
    /// 0x5D and 0x50 per quest (`crate::quest_view::QuestLogState`, game state owner). None: nothing sent yet. No
    /// status-to-icon or text rule is confirmed, so the Quest Log does not read it yet.
    pub quests: Option<Arc<crate::quest_view::QuestLogState>>,
    /// altar-display 1211: the display-only Altar of the Heavens text of another player's operation (the confirmed
    /// altar mode 0 -> 1; `object_scroll::AltarPartyDisplay`). The window shows it when no object offer is
    /// open; its close writes nothing. Off by default (`D2R_ALTAR_PARTY_DISPLAY=1` turns it on).
    pub altar_display: Option<object_scroll::ObjectScrollLine>,
    /// The identified town NPCs (game state owner, `crate::npc_pick`): exact live instance keys of the monster
    /// registry, in town, of a class with an original NPC menu; GUID, class, title and menu entries. The window looks
    /// up its `WorldPick::Monster` key here (`TownNpcList::get`); empty outside town or before the town is known.
    pub town_npcs: Arc<crate::npc_pick::TownNpcList>,
    /// The waypoint menu, Some only while the game state owner has a confirmed server open (0x63); None: closed or
    /// not confirmed. No key opens it.
    pub waypoint: Option<Arc<WaypointView>>,
    /// Confirmed requirement lines of the local character's and the open store's items for the hover
    /// description (`crate::item_requirements`); None: no installed item rules, no requirement line is drawn.
    pub item_requirements: Option<Arc<crate::item_requirements::RequirementsView>>,
    /// The NPC shop, Some only while the game state owner holds a server-confirmed trade or gamble interaction
    /// ([`VendorView`]); None: closed or not confirmed, the shop panel stays closed. No key opens it.
    pub vendor: Option<Arc<VendorView>>,
    /// The town NPC menu, Some only while the game state owner holds the server's NPC interaction (0x27,
    /// `d2_gs::npc_menu::NpcMenuSession`; `crate::npc_menu_view`): the original rows of the NPC's class with
    /// the store rows available. None: no menu is drawn. No key opens it.
    pub npc_menu: Option<Arc<crate::npc_menu_view::NpcMenuView>>,
    /// The accepted actor behind the published ordinary menu (`NpcBinding::confirmed_key`).
    pub npc_quest_actor: Option<crate::monster_view::ActorKey>,
    /// The world units the host drew this frame, for the world click path ([`WorldPicks`]); None: no world view
    /// draws bounds, so nothing in the world is picked (no fallback box). Only the offline `=pick` fixture fills it:
    /// with a world host the window builds the candidates of each frame itself (`world_view::frame_picks`).
    pub world_picks: Option<Arc<WorldPicks>>,
    /// The game-state inputs of the world pointer (`crate::world_pointer::PointerSnapshot`: live actors with
    /// monstats2 selection and the identified-NPC flag, the eligible stash, the player position). The window turns it
    /// into `WorldPicks` only with the drawn bounds of the frame it just presented (`world_view::frame_picks`), and the
    /// world host's camera focus is its player position. None without a server.
    pub world_pointer: Option<Arc<crate::world_pointer::PointerSnapshot>>,
    /// automap: the items on the ground in the confirmed item state (`crate::ground_pick::ground_items`: id and
    /// spawn, server subtile, original name and picture). The window makes them pickable only with the boxes the world
    /// renderer drew this frame (`world_view::FrameBounds::items`). None without a server.
    pub ground_items: Option<Arc<Vec<crate::ground_pick::GroundItemView>>>,
    #[cfg(d2r_world_host)]
    pub loot_facts: Option<Arc<std::collections::BTreeMap<crate::ground_pick::GroundKey, crate::loot::Facts>>>,
    /// The server's act, town and seed from `0x03` (`world_feed::WorldIdentity`).
    pub world_identity: Option<crate::world_feed::WorldIdentity>,
    #[cfg(feature = "world")]
    pub unit_overlay_world: Option<crate::world_feed::UnitOverlayWorld>,
    #[cfg(feature = "world")]
    pub warcry_recipients: crate::wire::warcry_recipients::Snapshot,
    #[cfg(feature = "world")]
    pub overhead_rows: Arc<[(crate::wire::unit_overlay_visual::OverlayRecipient, crate::wire::chat_view::Overhead)]>,
    pub object_input: crate::world_pointer::ObjectInput,
    /// The player's current level when every confirmed room belongs to that level.
    pub world_level: Option<u16>,
    /// The level of the confirmed room under the local hero (`casts::hero_level`); the HUD AREA field.
    pub hero_level: Option<u16>,
    /// The Den of Evil quest is available: byte 1 of the server's 0x5E quest picks (None: none received this game).
    pub den_of_evil_available: Option<bool>,
    /// The room under the local hero determines whether the hero is in town. The skill bar uses the same
    /// `casts::hero_in_town` result as the cast gate to mark unusable skills red.
    pub hero_town: bool,
    /// Global skill delay cooldown (`STATE_SKILLDELAY` 121 or active local delay timer) is running;
    /// `ui::skill_use` tints every delayed skill red on the HUD and active skill bar.
    pub skill_delay_active: bool,
    /// The connected cast guard's equipment result, published with the confirmed hand skills.
    pub weapon_skills: Option<crate::casts::WeaponSkillAvailability>,
    /// The local hero placed by the server in this act.
    pub world_hero: Option<crate::connected_movement::ConfirmedHero>,
    /// Active room reveals used to disambiguate a mixed-level neighbourhood in the world host.
    pub world_rooms: Vec<d2_gs::area_state::RoomMessage>,
    /// The local player's predicted focus, run state and life (`crate::play::movement`,
    /// presentation only); None: the camera follows `world_pointer.player`.
    pub movement: Option<crate::play::movement::MovementView>,
    /// The other player units (`crate::play::movement::others`, presentation only; one Arc per
    /// change); None: no connected session.
    pub others: Option<Arc<crate::play::movement::others::OthersView>>,
    /// The local player's worn items (items.txt code, body location; `play::movement::others::worn_of`,
    /// presentation only); None: no connected player.
    pub local_worn: Option<Vec<(String, String)>>,
    /// LiveItems revision sampled together with local_worn.
    pub local_worn_revision: u64,
    /// The drawn players' worn colour inputs (`crate::worn_colour`, presentation only);
    /// None: no connected session.
    pub worn_colours: Option<Arc<crate::worn_colour::WornColours>>,
    /// The game message log, overhead texts, town portals, player trade and NPC services of the
    /// typed server messages (`crate::wire::WireView`); None: no connected session.
    pub wire: Option<Arc<crate::wire::WireView>>,
    /// The local player's summon portraits in draw order (`crate::ui::pets`).
    pub pets: Arc<Vec<crate::ui::pets::PetPortrait>>,
    /// The party's other players in the party frame (`crate::ui::allies`).
    pub allies: Arc<Vec<crate::ui::allies::AllyEntry>>,
    /// The latest server heartbeat round-trip time in milliseconds (`None` before the first pong).
    pub ping_ms: Option<u32>,
}

/// Status of a dead mercenary awaiting resurrection at a town mercenary NPC (`0x9B` quote).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeadHirelingStatus {
    /// Localized mercenary name from `mercenaries.json`, when resolved.
    pub name: Option<String>,
    /// Gold cost quoted by the server to resurrect this mercenary.
    pub revive_cost: u32,
}

/// The local player's hireling, only server-confirmed facts; every None leaves its box empty (the shared
/// `hireling_panel` never estimates). The values come from the pet session (`crate::hireling_feed`, module note of
/// [`hireling_of`]). Not `PartialEq` (`ItemView` is not): the publisher keys on [`HirelingView::key`].
#[derive(Clone, Debug, Default)]
pub struct HirelingView {
    /// Server unit id of the hireling monster (0xAC with `hireling_owner` = the local player).
    pub unit: u32,
    /// The unit's monstats row = installed hireling.txt `Class` (271, 338, 359, 560, 561; STATIC).
    pub monster_class: Option<u32>,
    /// Localized name (hireling.txt `NameFirst..NameLast` string), only when a name id is confirmed.
    pub name: Option<String>,
    pub level: Option<u32>,
    pub experience: Option<u32>,
    /// Experience at the start of `level` and of the next level (installed hireling.txt rule, the owner's).
    pub level_bounds: Option<[u32; 2]>,
    /// current, maximum (absolute; the 0xAC life fraction alone is not shown)
    pub life: [Option<u32>; 2],
    pub strength: Option<u32>,
    pub dexterity: Option<u32>,
    /// 0, 1 or 2 ranges (min, max): missing, one weapon, two.
    pub damage: Vec<[u32; 2]>,
    pub defense: Option<i32>,
    /// fire, cold, lightning, poison as shown (penalty and caps applied by the owner).
    pub resistances: [Option<i32>; 4],
    /// skills.txt ids of the hireling's skills in the installed hireling.txt `Skill1..6` order, only when every
    /// installed row of its class (and the game's Version) lists the same skills; otherwise empty
    /// (`crate::hireling_feed::HirelingTables::skills`).
    pub skills: Vec<u16>,
    /// The installed pettype.txt `hireable` party icon name of its class (`micon#` / `baseicon`, for example
    /// `act2hireableicon`; HD sprite `data/hd/global/ui/hireables/<name>.sprite`). Its widget is the `HireablesPanel`
    /// party frame portrait (`hireablespanelhd.json` `Template`), not the hireling inventory panel, which does not
    /// draw it. The portrait shows it although the `hireable` row has `icontype` 0 (retail capture, ui
    /// `hireables_panel` note).
    pub class_icon: Option<String>,
    /// Last life percentage reported for this hireling.
    pub life_percent: Option<u16>,
    /// Whether the installed pet type enables the party health bar.
    pub party_draw_hp: Option<bool>,
    /// Whether confirmed server state packets mark the hireling with `STATE_POISON` (row 2).
    pub poisoned: bool,
    /// Equipped items at `Location::Equipment(bodylocs row)`, by the bag view's rules.
    pub equipment: Vec<ItemView>,
}

impl HirelingView {
    /// The publisher's change key: every field but `equipment`, whose changes the item revision in the same key
    /// covers (player-companions HOOK).
    #[allow(clippy::type_complexity)]
    pub fn key(
        &self,
    ) -> (
        u32,
        Option<u32>,
        Option<String>,
        [Option<u32>; 4],
        Option<[u32; 2]>,
        [Option<u32>; 2],
        Vec<[u32; 2]>,
        Option<i32>,
        [Option<i32>; 4],
        Vec<u16>,
        (Option<String>, Option<u16>, Option<bool>, bool),
    ) {
        (
            self.unit,
            self.monster_class,
            self.name.clone(),
            [self.level, self.experience, self.strength, self.dexterity],
            self.level_bounds,
            self.life,
            self.damage.clone(),
            self.defense,
            self.resistances,
            self.skills.clone(),
            (self.class_icon.clone(), self.life_percent, self.party_draw_hp, self.poisoned),
        )
    }
}

/// The local player's hireling: the one hireable pet that 0x81 / 0x7A assign to the local player, with the stats,
/// name and equipment the session confirms (`crate::hireling_feed`, player-companions HOOK). Before any 0x81 / 0x7A
/// the former 0xAC `hireling_owner` rule gives the unit and its class only. None: no hireling known.
/// `expansion`: the game's Expansion flag as the server confirmed it at join (the skills of some classes differ by
/// Version).
pub(crate) fn hireling_of(world: &crate::world::ClientWorld, expansion: Option<bool>) -> Option<HirelingView> {
    crate::hireling_feed::view(world, expansion)
}

pub fn hireling_of_difficulty(
    world: &crate::world::ClientWorld,
    expansion: Option<bool>,
    difficulty: Option<usize>,
) -> Option<HirelingView> {
    crate::hireling_feed::view_with_difficulty(world, expansion, difficulty)
}

/// The open store as the vendor panel's view: `crate::merchant_view` (stash-panel) already joins the confirmed stock
/// (`d2_gs::merchant::MerchantStock`) with the live vendor items, resolved by the bag view's rules
/// (`LiveItems::resolve_view`: installed name, HD inventory art, size, hover facts), so a store item reuses the same
/// per-item hover and art as in the bag. Its store page is the tab. Store prices and sell values are the computed
/// prices of `facts.prices` (classes `vendor_prices`: the classic formula, labelled [`ComputedPrice`], never a
/// server quote; an item without one draws no line); the Repair All button's cost is its computed `repair_all` over the
/// local player's worn items (None while one of them lacks a fact). Tab availability stays None: no source is ported,
/// and nothing is estimated. `repair`: the NPC menu row
/// the owner chose was Trade/Repair (`npc_menu::StoreChoice::repair`, kept by `MerchantStock::repair`), so a trade
/// store shows the smith art (`VendorMode::Repair`, ui HYPOTHESIS for the art); the wire action is trade either
/// way. `title`: the NPC's localized class name from the monster registry (`npc_menu_view::title_of`; ui note:
/// probably the NPC's name, HYPOTHESIS). `notice`: the transaction owner's notice of this store open, as published.
/// The store grid is the server's 10 x 10 on both sides (`vendor_panel::SERVER_GRID`).
pub(crate) fn vendor_of(m: &crate::merchant_view::MerchantView, facts: VendorFacts) -> VendorView {
    use d2_gs::merchant::StoreMode;
    let mode = match m.mode {
        StoreMode::Trade if facts.repair => VendorMode::Repair,
        StoreMode::Trade => VendorMode::Trade,
        StoreMode::Gamble => VendorMode::Gamble,
    };
    VendorView {
        npc: m.npc,
        title: facts.title,
        items: m.items.iter().map(|i| StoreItemView { tab: i.page, item: i.item.clone(), price: facts.prices.store_price(i.item.id) }).collect(),
        sell_prices: facts.prices.sell.clone(),
        trade_offer: facts.trade_offer,
        repair_all_cost: facts.prices.repair_all,
        repair_tips: facts.prices.repair.clone(),
        gold_bank: facts.gold_bank,
        opened: m.opened,
        notice: facts.notice,
        ..VendorView::empty(mode)
    }
}

/// The facts a store view joins besides the stock, each from its owner ([`vendor_of`]); `Default`: none known.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VendorFacts {
    /// STAT_GOLDBANK (itemstatcost 15)
    pub gold_bank: Option<u32>,
    /// the chosen NPC menu row was Trade/Repair (`MerchantStock::repair`)
    pub repair: bool,
    pub title: Option<String>,
    /// `crate::merchant_trade::TradeDesk::notice` of the current store open
    pub notice: Option<crate::merchant_trade::TradeNotice>,
    /// The computed store prices and sell values of this store open (`vendor_prices`); empty:
    /// none known, no price line.
    pub prices: Arc<vendor_prices::VendorPrices>,
    pub trade_offer: Option<VendorTradeOffer>,
}

/// One [`VendorView`] Arc per published store Arc (`MerchantViews` keeps one per stock and item revision) and facts,
/// so the snapshot key and the window see a change only when one happens.
#[derive(Default)]
pub struct VendorViews {
    cache: Option<(Arc<crate::merchant_view::MerchantView>, VendorFacts, Arc<VendorView>)>,
}

impl VendorViews {
    pub fn publish(&mut self, store: Option<&Arc<crate::merchant_view::MerchantView>>, facts: VendorFacts) -> Option<Arc<VendorView>> {
        let Some(store) = store else {
            self.cache = None;
            return None;
        };
        if let Some((from, known, view)) = &self.cache
            && Arc::ptr_eq(from, store)
            && *known == facts
        {
            return Some(view.clone());
        }
        let view = Arc::new(vendor_of(store, facts.clone()));
        self.cache = Some((store.clone(), facts, view.clone()));
        Some(view)
    }
}

/// The world units the host drew this frame, for the window's world click path (`npc_menu::talk_target`, through
/// the shared `crate::stash_pick::pick_world`). The host fills it from its drawn bounds only: the monster candidates
/// of `monster_view` (filtered hover candidates) and the object candidates of `stash_pick::object_candidates`, in
/// output pixels. A left press on a monster whose key [`Snapshot::town_npcs`] lists asks for [`Action::InteractNpc`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WorldPicks {
    pub monsters: Vec<d2r_ui::monster_target::PickCandidate<crate::monster_view::ActorKey>>,
    pub objects: Vec<d2r_ui::monster_target::PickCandidate<crate::stash_pick::ObjectKey>>,
}

/// The waypoint menu as the server opened it: the fields of 0x63 (`waypoints_panel::WaypointMenuMessage`, D2R parity
/// a HYPOTHESIS) and the level the world confirms for the player. The window turns them into states with its
/// installed `levels.txt` (`waypoints_panel::states_from_menu`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WaypointView {
    /// Server unit id of the waypoint object (a later travel request names it).
    pub object: u32,
    /// Latest confirmed 0x63 history (word 0 is the marker).
    pub history: [u16; 8],
    /// The player's level as the world confirms it (`ClientWorld::current_level`: the single level of the room set,
    /// which holds the menu's object; SOURCE reasoning there). None: no Current entry.
    pub current_level: Option<u16>,
    /// Server open count (like [`StashView::opened`]): a new open after a local close shows the menu again.
    pub opened: u32,
    /// Revision of the history and confirmed level used to draw the choices.
    pub revision: u32,
    /// Clean local deferrals of a close, tracked separately from choices and world updates.
    pub close_deferrals: u32,
}

impl WaypointView {
    pub fn travel_action(self, level: u16) -> Action {
        Action::WaypointTravel { object: self.object, opened: self.opened, revision: self.revision, level }
    }

    pub(crate) fn close_action(self) -> Action {
        Action::WaypointClose { object: self.object, opened: self.opened }
    }
}

/// The accepted vendor and the bag item spawns available for sale in this store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VendorTradeOffer {
    pub actor: crate::monster_view::ActorKey,
    pub items: Vec<(u32, u32)>,
    /// The character's confirmed server cursor item `(id, spawn)`, for the drop sale.
    pub cursor: Option<(u32, u32)>,
}

/// The NPC shop as the game state owner confirms it: the store the client opened and the stock the server confirmed
/// (0x9C `AddToShop`, removed by `RemoveFromShop`), joined in play from `crate::merchant_view` by [`vendor_of`].
/// Only confirmed facts: every None leaves its box or line out (the shared `vendor_panel` computes no price).
#[derive(Clone, Debug)]
pub struct VendorView {
    pub trade_offer: Option<VendorTradeOffer>,
    /// Server unit id of the NPC (every request names it; the owner refuses a stale one).
    pub npc: u32,
    /// From the NPC menu entry the owner chose (trade, trade at a smith, gamble; ui HYPOTHESIS for the art).
    pub mode: VendorMode,
    /// Localized title: the NPC's class name when the registry knows it ([`vendor_of`], HYPOTHESIS that the panel
    /// title is the NPC's name); None draws no title.
    pub title: Option<String>,
    /// Store items with a confirmed store page only (an item without one is left out, never guessed).
    pub items: Vec<StoreItemView>,
    /// STAT_GOLDBANK (itemstatcost 15, the shop's gold box); None: no amount is drawn.
    pub gold_bank: Option<u32>,
    /// The owner's tab availability; None: a tab is available when its page holds an item (ui HYPOTHESIS).
    pub available: Option<[bool; d2r_ui::vendor_panel::TAB_COUNT]>,
    /// The repair all cost for its button tooltip (the installed text), computed by the classic formula over the
    /// worn items, not the server's charge (the server takes the gold); None: no tooltip.
    pub repair_all_cost: Option<ComputedPrice>,
    /// Sell values of the local player's bag items by item id, only those computed (classic formula, not a server
    /// quote); others show no line.
    pub sell_prices: Vec<(u32, ComputedPrice)>,
    /// The smith's repair cursor line of the local player's bag and worn items by item id (classes
    /// `vendor_prices::repair_appenders`; its cost is computed, not the server's charge), only those known. Drawn only
    /// while the merchant transaction owner reports the repair cursor (not decoded yet: nothing draws them).
    pub repair_tips: Vec<(u32, RepairTip)>,
    /// Server open count (like [`StashView::opened`]): a new open after a local close shows the shop again, and
    /// [`Action::CloseVendor`] is sent once per open.
    pub opened: u32,
    /// The transaction notice of this store open from the merchant transaction owner (`crate::merchant_trade`
    /// `TradeDesk::notice`): the waiting request (its item is the panel's pending item, [`Self::pending`]) or the
    /// server's refusal (0x2A) with its installed `ui` string key and serial. None: idle.
    pub notice: Option<crate::merchant_trade::TradeNotice>,
}

impl VendorView {
    /// A shop with no published facts besides its mode.
    pub fn empty(mode: VendorMode) -> Self {
        Self {
            npc: 0,
            mode,
            title: None,
            items: Vec::new(),
            gold_bank: None,
            available: None,
            repair_all_cost: None,
            sell_prices: Vec::new(),
            trade_offer: None,
            repair_tips: Vec::new(),
            opened: 0,
            notice: None,
        }
    }

    /// The item of this store open's waiting buy or sell (ui `VendorPanel::set_pending`); None while idle, for a
    /// waiting Repair All, or while a refusal is shown.
    pub fn pending(&self) -> Option<u32> {
        match self.notice {
            Some(crate::merchant_trade::TradeNotice::Waiting { item }) => item,
            _ => None,
        }
    }

    pub fn sell_price(&self, item_id: u32) -> Option<ComputedPrice> {
        self.sell_prices.iter().find(|(id, _)| *id == item_id).map(|(_, p)| *p)
    }

    pub fn repair_tip(&self, item_id: u32) -> Option<RepairTip> {
        self.repair_tips.iter().find(|(id, _)| *id == item_id).map(|(_, t)| *t)
    }
}

/// One store item: its store page (0..3 = tab: Armor, Weapons, Weapons overflow, Misc; ui SOURCE) and its cell on
/// that page as `Location::Bag` (`Place::Shop { x, y }`), by the bag view's rules.
#[derive(Clone, Debug)]
pub struct StoreItemView {
    pub tab: u8,
    pub item: ItemView,
    /// The buy (or gamble) cost computed from npc.txt and the item tables (classic formula, labelled computed: not
    /// what the server will charge); None: no cost line.
    pub price: Option<ComputedPrice>,
}

/// Confirmed bank extension for the current stash open. Pages are zero-based.
#[derive(Clone, Debug)]
pub struct SharedBank {
    pub generation: u64,
    pub pending: bool,
    pub pages: Vec<StashView>,
    /// Installed item code, canonical material index, confirmed quantity.
    pub materials: Vec<(String, u16, u32)>,
    pub cube: bool,
    /// True only when the active edition supports advanced material tabs (edition 3).
    pub advanced_enabled: bool,
}

impl Default for SharedBank {
    fn default() -> Self {
        Self {
            generation: 0,
            pending: false,
            pages: Vec::new(),
            materials: Vec::new(),
            cube: false,
            advanced_enabled: true,
        }
    }
}

/// The personal stash as the game state owner publishes it (stash page 4 items of the local player).
#[derive(Clone, Debug, Default)]
pub struct StashView {
    /// The server's stash grid (1.14d: `d2r_ui::stash_panel::server_grid`, 6 x 4 Classic / 6 x 8 Expansion); the
    /// installed art grid is the panel's own.
    pub size: [u8; 2],
    /// Items at `Location::Bag` cells = stash cells (top-left), by the bag view's rules.
    pub items: Vec<ItemView>,
    /// An own stash footprint is unknown or partly outside the published grid.
    pub incomplete_footprints: bool,
    /// Shared tab permission, independent of carried gold and available gold space.
    pub withdraw_only: bool,
    /// STAT_GOLDBANK (itemstatcost 15); None: not published, no amount is drawn.
    pub gold_bank: Option<u32>,
    /// `stash_panel::max_withdraw` / `max_deposit` of the published gold, gold bank and level; None: unknown.
    pub max_withdraw: Option<u32>,
    pub max_deposit: Option<u32>,
    /// The count of server opens (0x77 16) this session: a new open after the user closed the panel locally opens it
    /// again.
    pub opened: u32,
    /// Clean local close deferrals for recovering the published open.
    pub close_deferrals: u32,
    /// True while a personal stash gold deposit or withdraw is awaiting confirmed server updates for both balances.
    pub gold_transfer_pending: bool,
}

/// ui: the Horadric Cube page as the game state owner publishes it (`crate::cube_view`: the local player's own
/// cube page 3 items).
#[derive(Clone, Debug, Default)]
pub struct CubeView {
    /// `d2r_ui::horadric_cube_panel::SERVER_GRID` (installed inventory.txt "Transmogrify Box Page 1", 3 x 4).
    pub size: [u8; 2],
    /// Items at `Location::Bag` cells = cube cells (top-left), by the bag view's rules.
    pub items: Vec<ItemView>,
    /// The count of server opens (0x77 21) this session: a new open after the user closed the panel locally opens it
    /// again.
    pub opened: u32,
    /// Clean local close deferrals for recovering the published open.
    pub close_deferrals: u32,
    /// Whether cube cells may ask for item moves (`CubePanel::set_requests`). True from the product while the cube is
    /// published: moves go to the shared planner (`crate::cube_actions`), which checks them again.
    pub requests: bool,
    /// One transmute may be requested: the game state owner's `crate::cube_actions::CubeButtons::transmute_ready` of
    /// the confirmed state (open, no trade, no waiting item or belt request, own page 3 items, no transmute waiting).
    pub transmute_ready: bool,
}

/// Skill ranks as the server published them (d2-gs `skill_packets::LocalSkills`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SkillsView {
    /// Confirmed rank and mastery inputs for connected skill description ranges.
    pub skill_hover_inputs: Option<skill_hover_damage::SkillHoverInputs>,
    /// Hard (spent-point) ranks by skill id, only where the server named them (`HardRank::Known`); an ambiguous or
    /// unpublished rank is left out, so the tree shows it as unknown.
    pub ranks: Vec<(u16, u8)>,
    /// Unspent skill points (base stat 5); None: not published.
    pub remaining: Option<u32>,
    /// True only while the game state owner can check and send an add-skill request (it has the installed skill
    /// requirements); false: the tree is display only and sends nothing.
    pub requests: bool,
    /// Class skill ids the owner can request from its current confirmed state. Independent of hand selections.
    pub learnable: Vec<u16>,
    /// The skills the hand pickers may offer, own skills first. The game state owner lists only entries the server
    /// accepts in a skill select (an instance of this id with this owner whose total level is above 0; the server
    /// refuses any other select and ignores the command): a known hard rank above 0, or a current (not stale)
    /// reported bonus above 0 for an own skill, or an active equipped item with confirmed charges and a
    /// positive rank for the exact owner. The window adds the installed side and passive rules.
    pub selectable: Vec<SelectableSkill>,
    /// The 16 skill hotkey slots exactly as the server confirmed them this session (0x7B); index = server slot, key
    /// command Skill `slot + 1` (ui `GameCommand::from_hotkey_slot`, HYPOTHESIS). None = unassigned. The window
    /// labels the picker tile with the same skill, side and source, and turns a Skill n press into
    /// `Action::SelectSkill` with the slot's side, skill and source. A hovered tile can request a bind. Saved slots and selected hands
    /// change on their respective server updates.
    pub hotkeys: [Option<SkillHotkey>; 16],
    /// Known effective (total) ranks by skill id, for the tree's granted counters.
    pub effective_ranks: Vec<(u16, u16)>,
    /// The confirmed inputs of the skilldesc tooltips (`skill_desc`); None: no complete list.
    pub desc_inputs: Option<skill_desc::SkillDescInputs>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SelectableSkill {
    /// skills.txt `*Id`
    pub id: u16,
    /// Book or scroll uses left (0x22), or item charges left (stat 204).
    pub quantity: Option<u8>,
    /// Owner item GUID of an item-owned (charged) skill; None for the character's own skill.
    pub source: Option<u32>,
    /// Item-owned skill rank from stat 204, independent of the learned rank.
    pub charge_rank: Option<u8>,
}

/// One server-confirmed skill hotkey slot (`d2_gs::skill_hotkeys::Hotkey`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkillHotkey {
    /// skills.txt `*Id`
    pub skill: u16,
    /// The hand the server bound the slot to.
    pub side: SkillSide,
    /// Owner item GUID of an item-owned (charged) skill; None: the character's own skill.
    pub source: Option<u32>,
}

/// The item on the local player's server cursor (live items `Place::Cursor`), resolved like [`ItemView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CursorItemView {
    /// Server unit id of the item.
    pub id: u32,
    pub label: String,
    /// Width and height in bag cells; None: no catalog row or size, nothing is drawn at the pointer.
    pub size: Option<[u8; 2]>,
    /// Resolved HD inventory picture, as [`ItemView::art`]; None: UNRESOLVED, the label is drawn in the box.
    pub art: Option<String>,
    pub classic_art: Option<String>,
    /// True when the carried item has the Ethereal flag (drawn translucent on the cursor).
    pub ethereal: bool,
    /// Confirmed stack / tome / key quantity of the carried item, if stackable.
    pub quantity: Option<u32>,
}

/// The character's belt as the server reported it.
#[derive(Clone, Debug, Default)]
pub struct BeltView {
    /// Base code of the equipped belt (armor.txt `code`, e.g. `lbl`); None: no belt equipped (the default 4 boxes).
    /// The window reads the box count from the installed `armor.txt` `belt` column and `belts.txt`.
    pub equipped: Option<String>,
    pub items: Vec<BeltItemView>,
    /// The belt items' descriptions, the inventory's item view of each belt item by id
    /// (`ui::belt_tip`); an item without a resolved view has none.
    pub tips: Vec<ItemView>,
}

#[derive(Clone, Debug)]
pub struct BeltItemView {
    /// Server unit id of the item.
    pub id: u32,
    /// Belt slot: column + 4 x row, row 0 = the HUD's bottom row (the item packet's grid x for a belt item).
    pub slot: u8,
    pub label: String,
    /// Resolved HD inventory picture, as [`ItemView::art`].
    pub art: Option<String>,
    pub classic_art: Option<String>,
}

/// The monster whose title is shown.
///
/// The original title is the hover title: the unit under the pointer (shared `monster_target` module notes, shipped
/// v0.0.124 port). The game state owner sets it only from a world view's pick (`monster_target::pick` over the
/// rectangles the renderer actually drew, eligibility from `load_selection_table`: `isSel` alive, `corpseSel` for a
/// corpse) of a unit present in the monster registry. The 1.14d protocol as read so far has no server message that
/// names a selected or hovered unit, so without a world view this stays None. Life is the unit's `Life128 / 128`.
#[derive(Clone, Debug, PartialEq)]
pub struct TargetView {
    /// Localized class (or superunique) name from the installed tables; never a placeholder.
    pub name: String,
    /// 0..=1
    pub life: f32,
    pub rank: TargetRank,
    /// A settled corpse (DEAD mode): the corpse title with an empty bar.
    pub corpse: bool,
    /// The line under the name, drawn as the layout's `Unique` line: "[Demon|Undead] <modifier words>" for a
    /// unique / champion / superunique, or "[Demon |Undead ]Minion" (`monster_view::target_descriptor`, d2r-assets
    /// `monster_catalog::titles`). None for plain units and when unresolved; never a placeholder.
    pub descriptor: Option<String>,
    /// Precomputed 6-bit immunity masks per difficulty (`[Normal, Nightmare, Hell]`) from
    /// installed `monstats.txt` resistances + unique modifiers (`umods`).
    pub immunity_masks: [u8; 3],
}

impl TargetView {
    pub fn immunity_mask(&self, difficulty: Option<usize>) -> u8 {
        if self.corpse {
            0
        } else {
            self.immunity_masks[difficulty.unwrap_or(0).min(2)]
        }
    }
}

/// The character's items as the game state owner knows them.
#[derive(Clone, Debug, Default)]
pub struct InventoryView {
    /// Bag columns and rows (the original inventory is 10 x 4).
    pub size: [u8; 2],
    pub items: Vec<ItemView>,
}

impl InventoryView {
    pub fn hand_arrivals(&self, items: &crate::live_items::LiveItems) -> [Option<(u32, u64)>; 2] {
        use d2r_ui::inventory::body_loc;
        let mut hands = self.items.iter()
            .filter(|i| matches!(i.location, Location::Equipment(body_loc::RIGHT_ARM | body_loc::LEFT_ARM)))
            .filter_map(|i| items.hand_arrival(i.id).map(|arrival| (i.id, arrival)));
        [hands.next(), hands.next()]
    }

    pub fn equip_arrivals(&self, items: &crate::live_items::LiveItems) -> [Option<(u32, u64)>; 10] {
        let mut slots = [None; 10];
        for item in &self.items {
            if let Location::Equipment(loc @ 1..=10) = item.location
                && let Some(arrival) = items.equip_arrival(item.id)
            {
                slots[(loc - 1) as usize] = Some((item.id, arrival));
            }
        }
        slots
    }
}

#[derive(Clone, Debug)]
pub struct ItemView {
    /// Server unit id of the item.
    pub id: u32,
    pub label: String,
    /// Width and height in bag cells.
    pub size: [u8; 2],
    /// Bag cell, or an equipment slot by its `bodylocs.txt` row (`d2r_ui::inventory::body_loc`).
    pub location: Location,
    /// Resolved HD inventory picture: the installed storage path
    /// (`data/hd/global/ui/items/<weapon|armor|misc>/<asset>.sprite`) or its layout sprite name (`items/...`).
    /// None or an unresolvable path: the panel draws the label in the footprint instead (a visible gap).
    pub art: Option<String>,
    pub classic_art: Option<String>,
    /// The item table row's `useable` column: a right-click on it in the bag sends [`Action::UseItem`].
    pub usable: bool,
    /// Decoded facts for the hover description beyond [`ItemView::label`].
    pub hover: ItemHover,
}

/// Item quality as the item packet's complete header carries it (classic numbering 1..=9).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HoverQuality {
    Inferior,
    Normal,
    Superior,
    Magic,
    Set,
    Rare,
    Unique,
    Crafted,
    Tempered,
    /// A value outside 1..=9 (the reader rejects such an item).
    Other(u8),
}

/// Whether [`ItemView::label`] is the item's final name.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum NameStatus {
    /// A field that decides the name was not decoded yet: the label is the base name, maybe not the final one.
    #[default]
    NotDecoded,
    /// The label is the final name: the base name, a unique / set record's name, a magic / rare / crafted /
    /// runeword / superior / low-quality name composed from installed tables, or an ear's owner name (`Rival's Ear`).
    Final,
    /// Not identified: the server sent no name; the label is the base name (drawn with "Unidentified").
    Unidentified,
    /// Identified, but a part of the name did not resolve from the installed tables (a gender agreement that does
    /// not resolve; an ear or personalized owner name that is not text or whose format was not read: an ear then
    /// shows its owner in brackets). The label is the base name, NOT the final name.
    Unresolved,
    /// The label is a name composed from installed tables by a rule without stock or public evidence (a runeword
    /// added after 1.14d, gender agreement in deDE / frFR / ..., a personalized item's owner line, the `%s'` owner
    /// form for a name ending in s): likely the name, but unconfirmed. Not the base name.
    Provisional,
}

/// What the packets decoded about one item for its hover description; `None` / [`HoverField::Unknown`] = not decoded
/// (left out, never guessed). Defense and requirements are not decoded yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemHover {
    /// Level carried by the item instance, independent of equip requirements.
    pub item_level: Option<u8>,
    /// Whether the label is the final name.
    pub name: NameStatus,
    /// The complete header's quality; `None` for compact items.
    pub quality: Option<HoverQuality>,
    /// The localized base name drawn under [`ItemView::label`] when that is a unique / set / rare / crafted /
    /// runeword name.
    pub base_name: Option<String>,
    /// Base table code of the item across weapons, armor and misc (e.g. `"aqv"`, `"cqv"`, `"cap"`, `"hax"`).
    pub base_code: Option<String>,
    /// Armor table code for the installed shield display lookup.
    pub armor_base_code: Option<String>,
    /// The decoded item armor class after Save Add removal, before modifiers.
    pub armor_base_defense: Option<i64>,
    pub weapon_damage: WeaponDamage,
    /// Confirmed local bonuses to the one-hand minimum and maximum on the item card.
    pub one_hand_enhanced: [bool; 2],
    pub identified: Option<bool>,
    pub ethereal: Option<bool>,
    /// Confirmed broken item flag from the live item packet.
    pub broken: Option<bool>,
    /// Installed quest or usage condition for the title in hover.
    pub title_rule: d2r_assets::item_catalog::ItemTitleRule,
    /// Explicit saved difficulty from a compact quest item.
    pub quest_difficulty: Option<i64>,
    /// The item has sockets (`IFLAG_SOCKETED`).
    pub socketed: Option<bool>,
    /// The item is a runeword (flag `RUNEWORD`): the title colours (`d2r_ui::item_title`).
    pub runeword: Option<bool>,
    /// Itemtypes `rune` is in the base row's type chain; `None` when itemtypes.txt was not read.
    pub rune: Option<bool>,
    /// The resolved base row's installed `EventItem` flag.
    pub event_item: Option<bool>,
    /// Socket total (the count the item keeps) and filled count; `Absent` without the socketed flag.
    pub sockets: HoverField<HoverSockets>,
    /// Current and maximum durability; `Absent` for an item without durability (or with a maximum of 0).
    pub durability: HoverField<HoverCount>,
    /// Current quantity and maximum stack; `Absent` for an item that does not stack.
    pub quantity: HoverField<HoverCount>,
    /// The item's own decoded stat lists, for the property lines (`d2r_ui::item_stat_lines`, classes):
    /// `Value` once the lists were read (empty and complete = no modifiers; `complete` false = decoding stopped);
    /// `Absent` for a compact or unidentified item (no list is sent); `Unknown` when nothing was decoded or the
    /// stream was read out of step.
    pub stats: HoverField<HoverStatLists>,
    /// The items in the sockets, one slot per socket of the decoded total by socket number, for the socket pictures
    /// (`gemSocketFilename` of the installed inventory grid and of the head / torso / right arm / left arm slot
    /// widgets; the tooltips panel layout has no socket field). `Absent` without the socketed flag; `Unknown` while
    /// the total is unknown or a filler's socket is not known (a note says which).
    pub socket_items: HoverField<Vec<HoverSocketSlot>>,
    pub socket_properties: HoverField<Vec<HoverSocketProperties>>,
    /// The server sent an absolute poison value for the item; it can hold the fillers' poison too.
    pub poison_receipt: bool,
    /// Localized rune letters, in confirmed socket order and enclosed in the installed quote.
    pub rune_letters: Option<String>,
    /// An ear's decoded owner class and level (flag `EAR`); `None` for other items and for an
    /// ear whose packet did not carry them. The owner's name is in [`ItemView::label`].
    pub ear_owner: Option<HoverEarOwner>,
    /// Installed set roster for this identified item and confirmed local inventory.
    pub set_membership: Option<crate::set_membership::SetMembership>,
    /// The affixes of an identified magic, rare or crafted item, as the server sent them.
    pub affixes: Option<HoverAffixes>,
}

/// Affix slots with one-based rows of the installed magicprefix and magicsuffix tables; 0 is an empty slot. A magic
/// item uses the first slot of each.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HoverAffixes {
    pub prefixes: [u16; 3],
    pub suffixes: [u16; 3],
}

/// Item-card bounds from installed bases and confirmed facts, including static potion explosions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WeaponDamage {
    pub one_hand: Option<(i64, i64)>,
    pub two_hand: Option<(i64, i64)>,
    pub throw: Option<(i64, i64)>,
}

/// The contributor of one socket's display properties. Jewel values are the received rolls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverSocketPropertySource { FixedTable, JewelBase }

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverSocketProperties {
    pub id: u32,
    pub source: HoverSocketPropertySource,
    pub stats: Vec<HoverStat>,
}

pub struct SocketTooltipStats<'a> {
    pub stats: Vec<&'a HoverStat>,
    pub poison_sources: Option<usize>,
}

impl ItemHover {
    pub fn socket_tooltip_stats(&self) -> Option<SocketTooltipStats<'_>> {
        let (HoverField::Value(lists), HoverField::Value(children)) = (&self.stats, &self.socket_properties) else { return None };
        if !lists.complete { return None; }
        let poison_sources = poison_sources(lists, children, self.poison_receipt);
        let secondary = lists.prefers_secondary_damage()
            || children.iter().any(|child| has_only_secondary_damage(&child.stats));
        let mut stats = lists.worded_stats_preferring(secondary);
        stats.extend(children.iter().flat_map(|child| without_mirror(&child.stats, secondary)));
        Some(SocketTooltipStats { stats, poison_sources })
    }
}

// The classic decoder restores one poison count per packed wire triplet. Fixed socket rows use
// one qualified poison triplet. Count before flattening the lists for the formatter.
fn poison_stat(stat: &HoverStat) -> bool {
    matches!(stat.id, 57..=59 | 101 | 229 | 283 | 326)
}

/// The poison sources of one list: 0 without poison, 1 for one complete packed triplet, `None` otherwise.
fn poison_triplets(list: &[HoverStat]) -> Option<usize> {
    let mut triplet = [None; 3];
    for stat in list.iter().filter(|stat| poison_stat(stat)) {
        if !matches!(stat.id, 57..=59) || stat.param != 0 || stat.value <= 0 {
            return None;
        }
        if triplet[usize::from(stat.id - 57)].replace(stat.value).is_some() {
            return None;
        }
    }
    match triplet {
        [None, None, None] => Some(0),
        [Some(min), Some(max), Some(_)] if min <= max => Some(1),
        _ => None,
    }
}

fn has_only_secondary_damage(list: &[HoverStat]) -> bool {
    let has = |ids: [u16; 2]| list.iter().any(|s| s.param == 0 && ids.contains(&s.id) && s.value != 0);
    has([23, 24]) && !has([21, 22])
}

/// A modifier can write the same damage for one-hand and two-hand use. The tooltip needs one label; the damage
/// header still reads every mode's stat.
fn without_mirror(list: &[HoverStat], prefer_secondary: bool) -> impl Iterator<Item = &HoverStat> {
    let total = |id: u16| list.iter().filter(|stat| stat.id == id && stat.param == 0).map(|stat| stat.value).sum::<i64>();
    let mirrored = [total(21), total(22)] == [total(23), total(24)];
    let drop = if prefer_secondary { [21, 22] } else { [23, 24] };
    list.iter().filter(move |stat| !(mirrored && drop.contains(&stat.id)))
}

impl HoverStatLists {
    fn prefers_secondary_damage(&self) -> bool {
        has_only_secondary_damage(&self.base) || has_only_secondary_damage(&self.runeword)
    }

    fn worded_stats_preferring(&self, secondary: bool) -> Vec<&HoverStat> {
        without_mirror(&self.base, secondary).chain(without_mirror(&self.runeword, secondary)).collect()
    }

    /// The always active stats as the property lines word them.
    pub fn worded_stats(&self) -> Vec<&HoverStat> {
        self.worded_stats_preferring(self.prefers_secondary_damage())
    }

    /// Poison source count for the item's own complete lists, excluding socket children. Use the same rule as
    /// [`ItemHover::socket_tooltip_stats`] (one count per packed wire triplet). `None` when the lists hold no poison,
    /// are incomplete, or a set list carries poison.
    pub fn own_poison_sources(&self) -> Option<usize> {
        if !self.complete || self.sets.iter().any(|(_, list)| list.iter().any(poison_stat)) {
            return None;
        }
        Some(poison_triplets(&self.base)? + poison_triplets(&self.runeword)?).filter(|&n| n > 0)
    }
}

fn poison_sources(lists: &HoverStatLists, children: &[HoverSocketProperties], receipt: bool) -> Option<usize> {
    if lists.sets.iter().any(|(_, list)| list.iter().any(poison_stat)) {
        return None;
    }
    let source = poison_triplets;
    let mut child_count = 0;
    for child in children {
        child_count += source(&child.stats)?;
    }
    // If an absolute host receipt covered poison, the socket projection has already suppressed every child triplet.
    if child_count == 0 && receipt {
        return None;
    }
    Some(child_count + source(&lists.base)? + source(&lists.runeword)?).filter(|&n| n > 0)
}


/// Ear owner fields from `ItemBase::Ear` and `CompleteEar` carry the raw 3-bit class ID and 7-bit character level.
/// The tooltip resolves the class name separately.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoverEarOwner {
    pub class: u8,
    pub level: u8,
}

/// One socket of an item ([`ItemHover::socket_items`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoverSocketSlot {
    /// No filler: the socket at or above the header's filled count and no live filler in it.
    Empty,
    /// A live socket filler (`live_items::LiveItems::socketed`).
    Filled(HoverSocketItem),
    /// Below the header's filled count, but no filler packet for it arrived: draw nothing, never an empty socket.
    Unknown,
}

/// A socket filler: its unit id, name and HD inventory picture, resolved like a bag item ([`ItemView::art`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HoverSocketItem {
    pub id: u32,
    /// The localized name (empty when the base row is unknown). No installed tooltip layout has a field for filler
    /// names; it labels a missing picture only.
    pub label: String,
    /// `None`: picture UNRESOLVED (a note says why).
    pub art: Option<String>,
    pub classic_art: Option<String>,
}

/// One item's own stat lists (`live_items::OwnStats`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HoverStatLists {
    /// The base list: always on the item.
    pub base: Vec<HoverStat>,
    /// The runeword list (flag `RUNEWORD`): always on the item.
    pub runeword: Vec<HoverStat>,
    /// Set lists by set mask bit (0..5): they apply only with that set bonus active, which is not known here.
    pub sets: Vec<(u8, Vec<HoverStat>)>,
    /// Every list ended with its terminator and only byte padding followed. `false`: decoding stopped inside the
    /// last list present, which holds only the stats read before the stop; no later list was read.
    pub complete: bool,
}

/// One stat: itemstatcost.txt `*ID`, the raw `Save Param Bits` param and the value in save units
/// (`d2_items::item_stats::ItemStat::value`: the wire value minus `Save Add`, before `ValShift`), as
/// `d2r_ui::item_stat_lines::StatValue` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoverStat {
    pub id: u16,
    pub param: u32,
    pub value: i64,
}

/// One decoded hover fact.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverField<T> {
    /// Not decoded, or a table fact needed to decode it is missing (a note says which): draw nothing, no default.
    Unknown,
    /// The item has no such field.
    Absent,
    Value(T),
}

impl<T> Default for HoverField<T> {
    fn default() -> Self {
        HoverField::Unknown
    }
}

/// The sockets of one item: `total` sockets, `filled` of them hold an item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoverSockets {
    pub total: u8,
    pub filled: u8,
}

/// A current value and its maximum (durability, quantity).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HoverCount {
    pub current: i64,
    pub max: i64,
    /// `true`: no stat list follows, so `max` is the item's maximum. `false`: stats follow that can raise it
    /// (maximum durability, stack size); `max` is the base value only.
    pub max_final: bool,
}

/// A request from the window. The game state owner validates it and answers with a new snapshot.
/// Panel open / close, the HUD menu buttons and the level-up buttons are local window state and send nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Ordinary left press on the connected world's walkable ground.
    WalkWorld(crate::connected_movement::WorldWalk),
    MoveItem(MoveRequest),
    MoveBagItem { request: MoveRequest, birth: crate::inventory_actions::BagBirth, free_bag: bool },
    PlaceBodyCursor(crate::inventory_actions::EquipmentClick),
    PlaceBagCursor(crate::inventory_actions::BagDrop),
    PlaceBagTarget { item_id: u32, column: u8, row: u8 },
    /// A bag cell or body location was clicked while the server holds a cursor item ([`Snapshot::cursor_item`]):
    /// place it there. `item_id` is the cursor item the window recorded from the published snapshot. The game state
    /// owner checks it against the confirmed cursor (id, local player, catalog footprint, bag overlap, body location,
    /// equip requirements, one request at a time) and sends 0x18 / 0x1A / 0x1D; the item moves only when the server's
    /// item packets say so.
    PlaceCursorItem { item_id: u32, to: Location },
    /// The drop gold dialog's OK (or Enter) with the amount the user entered: above 0 and at most
    /// [`Snapshot::max_gold_drop`]. Opening the dialog is local and sends nothing; the game state owner sends the
    /// drop through its guard, the server validates it.
    DropGold { amount: u32 },
    /// The weapon set to make active (Expansion): the swap key and a click on either swap tab half ask for the
    /// other set than the confirmed active one; the product swaps only when the set differs.
    SelectWeaponSet(WeaponSet),
    /// Right-click use of a stored bag item: its server unit id (the item is usable per [`ItemView::usable`]).
    UseItem(u32),
    /// Use the targeting item `used` on the inventory item `target` (0x27).
    UseItemOnItem { target: u32, used: u32 },
    /// cancel local item targeting mode (e.g. Right-Click or Esc on Identify cursor).
    CancelItemTargeting,
    /// A character panel stat button with its connected, server-derived offer.
    SpendStatPoint(d2_gs::ui_commands::StatPointOffer),
    /// `Shift+Click` spends up to 5 stat points in one `C2S 0x3A` request.
    SpendStatPoints { offer: d2_gs::ui_commands::StatPointOffer, count: u8 },
    /// `Shift+Click` assigns every remaining stat point to the offer's attribute: chained 0x3A
    /// requests of at most `PointCount::MAX` (100, the 1.14d handler's range) each, one after each confirmation.
    SpendAllStatPoints { offer: d2_gs::ui_commands::StatPointOffer },
    /// A belt cell was clicked (the HUD's bottom row or a popped row): pick the item up, place the cursor item there
    /// or swap. The product checks beltable, 1 x 1 and the box count.
    BeltCell { slot: u8, item_id: Option<u32> },
    MoveBagToBelt { birth: crate::inventory_actions::BagBirth, slot: u8 },
    /// A bottom-row belt key or right click requests use of the item (0x26). Holding Shift sets
    /// the hireling flag. The server decides who receives it.
    UseBelt { slot: u8, item_id: u32, on_merc: bool },
    /// Shift + left click on a bag item: move it into the belt (0x63, the server picks the slot). The product's belt
    /// guard checks the local player's inventory page, beltable, 1 x 1 and an empty cursor.
    StoredToBelt(u32),
    /// A hand picker tile was clicked: select this skill for that hand (`source` as [`SelectableSkill::source`]). The
    /// HUD's hand changes only when the server confirms it (skill selected event).
    SelectSkill {
        side: SkillSide,
        skill: u16,
        source: Option<u32>,
        weapon_set: WeaponSet,
        owner: Option<SkillOwner>,
    },
    /// A cast press on the free world (`crate::casts::press_cast`): the hand's confirmed skill
    /// at `aim`; `stand` = Shift (the stand-still unit variant). The game state owner checks it
    /// (`casts::CastGuard`), writes 0x05..=0x11 and hands the presentation to the world host.
    Cast { hand: d2_gs::skill_casts::CastHand, aim: crate::casts::CastAim, stand: bool },
    /// A mouse or Quick Cast press in the normal connected window.
    PointerCast(crate::casts::PointerCast),
    /// An ordinary pointer press on a rendered party member or the local player's owned pet.
    FriendlyPointerCast(crate::casts::FriendlyPointerCast),
    /// A catalogue client message no older action sends (chat, phrase keys, trade window
    /// buttons, hire, merc and NPC services, item moves; `crate::wire::commands::WireCommand`). The game state
    /// owner checks it against the confirmed state (`Wire::command`) before it is sent.
    Wire(crate::wire::commands::WireCommand),
    /// Change monster difficulty scaling (`/players <1..8>` or automatic player-count scaling).
    /// Routed through the session's dedicated scaling hook (`0x15` chat on 1.14d, ready for native D2R opcodes).
    SetDifficultyScaling(crate::wire::chat_input::PlayersScaling),
    SetContinuousMeleeAttack(bool),
    /// Explicit test driver: one frame of a held cast after its press, or release of that cast. The held
    /// command (0x08..=0x11) through `casts::CastGuard::plan_held`, or the end of the held cast.
    CastHeld(crate::casts::HeldStep),
    /// Skill n pressed while the hand picker hovers a tile: bind that skill, hand and owner to
    /// server hotkey slot `slot` (0x51). The game state owner checks it is selectable (the server refuses any other
    /// bind and ignores the command).
    BindHotkey { slot: u8, side: SkillSide, skill: u16, source: Option<u32> },
    /// A skill tree node was clicked: spend one skill point on this skills.txt id. Sent only while
    /// [`SkillsView::requests`] is true; the game state owner checks the requirements, the server validates.
    AddSkillPoint(u16),
    /// Reward changes share the session generation but do not require an open stash.
    ChronicleReward { generation: u64, kind: d2r_ui::chronicle::model::Kind, enabled: bool },
    /// The game loop must recheck the open, generation and pending state before sending.
    SharedBank { opened: u32, generation: u64, action: d2_gs::stash::Action },
    /// A stash panel move (stash panel `StashEvent::Move`): to, from or within stash page 4. The game state owner
    /// plans it (`inventory_actions::plan_stash_move`: open stash, known town, server grid, ownership, cursor, one
    /// request at a time); the item moves only when the server's item packets say so.
    PickStashItem(crate::inventory_actions::StashClick),
    /// Immediate 0x19 pickup when lifting a bag item while the stash is open,
    /// so dropping into the stash is a single 0x18 round trip instead of sequential 0x19 + 0x18 on drop.
    PickBagItem(crate::inventory_actions::BagBirth),
    /// Immediate 0x1C pickup when
    /// lifting an equipped item onto the cursor so server cursor, weapon swaps (`W` / tabs I-II) and Character Sheet
    /// Attack Damage immediately reflect the lifted weapon.
    PickEquipmentItem { item_id: u32, body_loc: u8 },
    MoveStashItem { opened: u32, request: d2r_ui::stash_panel::StashMove },
    /// A stash cell click while the server holds a cursor item (stash panel `take_cursor_place`): place that item on
    /// page 4 at the footprint's top-left cell. The game state owner plans it (`inventory_actions::
    /// plan_stash_cursor_place`: open stash, known town, server grid, own stash items, the local cursor item, one
    /// request at a time); the item moves only when the server's item packets say so.
    PlaceCursorInStash { opened: u32, item_id: u32, column: u8, row: u8 },
    /// A left press on the world while the server holds a cursor item (window world click path: over no drawn panel,
    /// not on the lower HUD art or the open belt, no local carry, modal or menu): drop it on the ground. The game
    /// state owner plans it (`inventory_actions::plan_drop_cursor`: the local player's cursor item, one request at a
    /// time); the item leaves the cursor only when the server's ground packet says so.
    DropCursorItem { item_id: u32 },
    /// Pick up a ground item, onto the cursor (`to_cursor`) or into storage: a free left press on a ground item the
    /// world renderer drew this frame, with an empty server cursor and no local carry (`crate::ground_pick`).
    /// `spawn` is the item's `LiveItems` spawn the window picked; the owner
    /// re-checks it (`inventory_actions::plan_ground_pickup`: the same spawn, on the ground, an empty server cursor,
    /// one request at a time).
    PickUpGroundItem { item_id: u32, spawn: u32, to_cursor: bool },
    /// An Auto-Gold walk-over pickup of the gold pile `item_id` / `spawn` into storage
    /// (`ground_pick::AutoGoldPicker`, `ground_pick::auto_gold_overlap_on`). Not a press: the game state owner
    /// writes its 0x16 at once beside the one-request item sequencer (several piles can wait for their answer), only
    /// within the 1.14d immediate pickup reach of the confirmed hero, and never walks or cancels a queued approach.
    AutoGoldPickup { item_id: u32, spawn: u32 },
    /// A left press on the world while the inventory or stash panel carries an item locally (its selection; window
    /// world click path, as for [`Action::DropCursorItem`], with an empty server cursor): drop it on the ground. The
    /// game state owner plans it (`inventory_actions::plan_drop_item`: the character's item, still at `from`, the stash
    /// window state for a stash cell, one request at a time) and sends the pick-up, then 0x17.
    DropCarriedItem { item_id: u32, from: d2r_ui::stash_panel::StashPlace, stash_opened: Option<u32> },
    /// The user closed the open stash (its close button, Esc, closing the inventory, or another left panel): sent once
    /// per server open ([`StashView::opened`]). The game state owner sends the close (0x4F button 18, no server answer)
    /// and drops [`Snapshot::stash`].
    CloseStash { opened: u32 },
    /// ui: a cube panel move (`CubeEvent::Move`): to, from or within cube page 3. The game state owner plans it
    /// (`crate::cube_actions::plan_cube_move` through `InventoryActions::on_cube_move`: the cube the open page, the
    /// server grid, ownership, the empty cursor, never the cube itself, one request at a time); the item moves only
    /// when the server's item packets say so.
    MoveCubeItem(d2r_ui::horadric_cube_panel::CubeMove),
    /// ui: a cube cell click while the server holds a cursor item (cube panel `take_cursor_place`): place it on
    /// page 3 at the footprint's top-left cell (`crate::cube_actions::plan_cube_cursor_place`; the local cursor item,
    /// own cube items, one request at a time).
    PlaceCursorInCube { item_id: u32, column: u8, row: u8 },
    /// A click on our trade grid (`crate::trade_actions::TradeItemMove`): the game state owner
    /// plans it with the trade planner while the trade screen is open.
    TradeItem(crate::trade_actions::TradeItemMove),
    /// The user closed the displayed cube. Its accepted open must still match when 0x4F button 23 is written.
    CloseCube { opened: u32 },
    /// ui: an armed Transmute click (cube panel `activate_transmute`, [`CubeView::transmute_ready`]). The game
    /// state owner checks it again (`crate::cube_actions::CubeButtons::transmute`) and sends client 0x4F button 24;
    /// the server answers with item updates or, for an invalid recipe, nothing.
    CubeTransmute,
    /// A destination of the open waypoint menu (`WaypointsAction::Choose`, Unlocked only). The game state owner checks
    /// it against its open menu (`d2_gs::waypoints::WaypointGuard`) and sends client 0x49. The menu closes
    /// when it is sent, and the snapshot then drops it.
    WaypointTravel { object: u32, opened: u32, revision: u32, level: u16 },
    /// The user closed the open waypoint menu locally (close button, Esc, Clear Screen, another left panel). Sent once
    /// per server open; the owner sends client 0x49 with level 0.
    WaypointClose { object: u32, opened: u32 },
    /// A right click on a store item of the open shop (`vendor_panel` `VendorAction::Buy`; `tab` = its store page). A
    /// request for the purchase owner. The store open and stock must still match the click, and the request
    /// needs a confirmed price. Items and gold change only on their server updates.
    /// `shown` = the price the Buy verify dialog displayed (a left click, then Yes; `VendorAction::BuyAsk`),
    /// which the classic client sends as computed when the item was picked; None = a right click (no dialog: the owner
    /// computes the price at the click).
    /// `asked`: the request came from the Buy verify dialog (no quick-click gate, module `crate::merchant_trade`).
    VendorBuy { npc: u32, opened: u32, item_id: u32, tab: u8, shift: bool, shown: Option<u32>, asked: bool },
    /// Ctrl + left click on the exact bag item published for this vendor and store open (client 0x33).
    VendorSell { actor: crate::monster_view::ActorKey, opened: u32, item_id: u32, spawn: u32, from: Location },
    /// The confirmed server cursor item dropped on the store or gamble panel (client 0x33,
    /// item mode 4; `crate::merchant_trade` module note, cursor sale).
    VendorSellCursor { actor: crate::monster_view::ActorKey, opened: u32, item_id: u32, spawn: u32 },
    /// The smith's Repair / Repair All buttons and the gamble Refresh button: requests for the purchase owner (client
    /// 0x35; the refresh command is UNRESOLVED). The Repair button falls back to the owner's no-request
    /// response when the cursor cannot start.
    VendorRepair { npc: u32 },
    /// Yes in the smith's displayed single-item repair confirmation. The owner rechecks the item and its location.
    /// The price shown in the dialog is an estimate; the owner sends the current durability in the 0x35 request.
    VendorRepairItem { npc: u32, opened: u32, item_id: u32, from: Location },
    VendorRepairAll { actor: crate::monster_view::ActorKey, opened: u32 },
    VendorRefresh { npc: u32 },
    /// The user closed the open shop locally (close button, Esc, Clear Screen, the inventory, another left panel):
    /// sent once per server open ([`VendorView::opened`]). The owner ends the NPC interaction (client 0x30) and drops
    /// [`Snapshot::vendor`].
    CloseVendor { npc: u32, opened: u32 },
    /// The refusal box's button, Enter or Esc ([`VendorView::notice`] `Refused`): sent once per refusal `serial`. The
    /// owner drops the notice (`TradeDesk::dismiss`) only while that refusal is still the open store's; the shop
    /// stays open.
    DismissTradeNotice { npc: u32, opened: u32, serial: u32 },
    /// A left press on a drawn identified town NPC (the world click path: [`WorldPicks`] and [`Snapshot::town_npcs`]),
    /// named by the renderer's exact instance key (collide: a GUID alone cannot tell a reused id or a unit of the
    /// next act from the hovered one). The owner re-checks it (`crate::npc_pick::interact_target`) and starts the
    /// interaction (`NpcMenuSession::interact`, client 0x13) only if it still passes. The menu opens only with 0x27.
    InteractNpc { npc: crate::monster_view::ActorKey },
    /// A left press on the drawn eligible stash (`world_pointer::operate_target` over the frame's
    /// [`WorldPicks`]), named by its exact key (GUID plus binding generation). The owner re-checks it
    /// (`world_pointer::object_target`: live binding key, no held interaction), then `StashGuard::open` writes client
    /// 0x13 (unit type 2). The panel opens only with the server's 0x77 16.
    OperateStash { object: crate::stash_pick::ObjectKey },
    /// A click on an available row of the open NPC menu (Trade, Trade/Repair, Gamble). Sent once per open; the owner
    /// checks it against its open menu (`NpcMenuSession::choose`), ends any open store and sends the store open
    /// (client 0x38, `d2_gs::merchant`). The shop opens from the store it confirms.
    NpcMenuChoose { npc: u32, opened: u32, talk_changes: u32, entry: d2_gs::npc_menu::MenuEntry },
    /// OK of Akara's respec confirm dialog (`npc_menu` presenter), once per open. The owner re-checks the row's rule,
    /// ends the interaction (client 0x30) and then asks for the respec (client 0x38 action 0, item 0).
    NpcRespec { npc: u32, opened: u32, talk_changes: u32 },
    /// The revive row carries the accepted NPC and witnessed death that the menu displayed.
    NpcRevive { npc: u32, opened: u32, talk_changes: u32, ticket: crate::wire::npc_rows::revive_request::ReviveTicket },
    /// The user cancelled the open NPC menu locally (Esc, Clear Screen): sent once per open; the owner sends client
    /// 0x30 and drops [`Snapshot::npc_menu`].
    NpcMenuCancel { npc: u32, opened: u32 },
    /// A click on an available row of the open Talk submenu (`npc_menu_view::talk::TalkView`: Introduction, Gossip,
    /// Back), once per Talk state. The owner checks it (`NpcMenuSession::talk_choose`): Introduction / Gossip make the
    /// NPC say a line (nothing is sent; classic), Back shows the menu again. The Talk row itself is `NpcMenuChoose`.
    NpcTalkChoose { npc: u32, opened: u32, talk_changes: u32, row: d2_gs::npc_menu::talk::TalkRow },
    /// The subtitle box ended the said line (a click; once per line): the owner shows the Talk submenu again
    /// (`NpcMenuSession::speech_done`; classic).
    NpcTalkDone { npc: u32, opened: u32, talk_changes: u32 },
    /// The stash withdraw dialog's OK with the amount the user entered: above 0, at most [`StashView::max_withdraw`].
    /// The gold changes only when the server publishes it.
    StashWithdraw { opened: u32, amount: u32 },
    /// The deposit dialog's OK (the inventory gold button while the stash is open): above 0, at most
    /// [`StashView::max_deposit`]. The server moves only what fits under the stash limit.
    StashDeposit { opened: u32, amount: u32 },
    /// The Party screen's INVITE on a player with party state 0 (player-companions HOOK, `presentation::party`):
    /// the game state owner sends client 0x5E 6 on its GUID while the published roster still allows it, one
    /// request at a time (`d2_gs::party_roster::PartyRequests`). D2R parity is unconfirmed.
    PartyInvite { player: u32 },
    /// Set the party row's corpse-loot permission if still valid in the joined game.
    PartyLoot { player: u32, allow: bool },
    /// Accept an invitation in party state 2 with client 0x5E 8, subject to the same roster checks.
    PartyAccept { player: u32 },
    /// The INVITE button in party state 4 (we invited): cancel the invitation (client 0x5E 7).
    PartyCancel { player: u32 },
    /// The Party screen's Leave button. The game state owner resolves the local GUID and checks the current party.
    PartyLeave,
    /// The Quest Log opened (its closed -> open edge, `presentation::quest`, ui): ask for the quest state, once per
    /// open. The game state owner sends client 0x40 (1 byte). The server answers with the player's 0x28 record, the
    /// 0x50 values and the 0x52 list. The log shows confirmed data. D2R request timing is unconfirmed.
    RequestQuestData,
    /// An NPC quest text of the NPC's last 0x27 has been shown (`presentation::quest::quest_text_shown`, ui; the
    /// texts are collide `QuestLogState::npc_texts`). The game state owner checks it against that offer, once per
    /// text (`QuestViews::quest_message`), writes client 0x31 (NPC GUID, string id) and then a quest data request
    /// (0x40) unless one is still unanswered. The server handles quest events such as Akara's message 64
    /// starting the Den of Evil. The original timing of 0x31 is unresolved.
    NpcQuestMessage { npc: u32, offer: u32, message: u16 },
    /// The talk scroll of an operated object (`object_scroll`) has been closed. The game state owner checks it
    /// against the object's last 0x27, once per offer, and writes client 0x31 with the sentinel GUID and the string id.
    ObjectScrollClosed { object: u32, offer: u32, message: u16 },
    /// Walk or run to a ground subtile (client
    /// 0x01 / 0x03); the game state owner writes it only for a known, living local player.
    Move { target: d2_gs::d2gs::Position, run: bool },
    /// A walk/run generated from a window frame's placement.
    MoveInPlacement { target: d2_gs::d2gs::Position, run: bool, placement_epoch: u64 },
    /// Walk or run to a unit (client 0x02 / 0x04). The window's unit presses approach through
    /// `crate::play::approach` instead.
    MoveToUnit { unit_type: u32, unit_id: u32, run: bool },
    /// The next unit press (NPC, warp, object) walks or runs to its
    /// unit; sent by the window before that press. Nothing is written.
    ApproachRun { run: bool },
    /// A left press on another player unit (or its corpse): client
    /// 0x13 unit type 0, after 0x02 / 0x04 to it when it is far. The server trades within 8 (or recovers the corpse)
    /// and runs the player there between 8 and 50. The generation belongs to the rendered actor.
    InteractPlayer { player: u32, generation: u32 },
    /// Client 0x41, only while the server published the local player dead, never in hardcore.
    Resurrect,
    /// The Run key went down or up; the game state
    /// owner writes 0x53 / 0x54 for the current move when the classic client does (`always_run`: the Run Lock).
    RunKey { down: bool, always_run: bool },
    /// The window was closed. No further actions follow.
    Closed,
}

impl Action {
    /// Inventory actions that must wait for a weapon swap, belt request or
    /// cursor operation. Check captured clicks before resolving their target.
    pub fn requires_inventory_idle(self) -> bool {
        matches!(self,
            Self::MoveItem(_) | Self::MoveBagItem { .. } | Self::PlaceBagCursor(_)
            | Self::PlaceBagTarget { .. } | Self::UseItem(_) | Self::UseItemOnItem { .. }
            | Self::PlaceBodyCursor(_) | Self::PlaceCursorItem { .. } | Self::PickStashItem(_)
            | Self::PickBagItem(_) | Self::PickEquipmentItem { .. } | Self::MoveStashItem { .. }
            | Self::PlaceCursorInStash { .. } | Self::MoveCubeItem(_) | Self::PlaceCursorInCube { .. }
            | Self::DropCursorItem { .. } | Self::PickUpGroundItem { .. } | Self::DropCarriedItem { .. }
            | Self::TradeItem(_)
        )
    }

    /// A queued player press belongs to the same tracked player incarnation at game-loop ingress.
    pub fn matches_player_interaction(self, players: &crate::play::movement::others::OthersTracker) -> bool {
        match self {
            Self::InteractPlayer { player, generation } => {
                generation != 0 && players.units.get(&player).is_some_and(|unit| unit.generation == generation)
            }
            _ => true,
        }
    }

    /// Negotiated Personal moves and transfers use SharedBank too. A legacy
    /// request has no generation and cannot become valid on projection recovery.
    pub fn matches_bank_mode(self, shared_negotiated: bool) -> bool {
        use d2r_ui::stash_panel::StashPlace;
        match self {
            Self::SharedBank { action: d2_gs::stash::Action::Reward { .. }, .. } => false,
            Self::SharedBank { .. } | Self::ChronicleReward { .. } => shared_negotiated,
            Self::PickStashItem(_) | Self::MoveStashItem { .. } | Self::PlaceCursorInStash { .. }
            | Self::StashWithdraw { .. } | Self::StashDeposit { .. }
            | Self::DropCarriedItem { from: StashPlace::Stash { .. }, .. } => !shared_negotiated,
            _ => true,
        }
    }

    /// The draw and game loop run independently. Every Bank mutation belongs
    /// to the confirmed open that produced it. A close can also dismiss an
    /// open Bank while the town classification is uncertain.
    pub fn matches_stash(self, current: Option<u32>, in_town: Option<bool>) -> bool {
        use d2r_ui::stash_panel::StashPlace;

        let opened = match self {
            Self::CloseStash { opened } => return current == Some(opened),
            Self::PickStashItem(click) => Some(click.opened),
            Self::SharedBank { opened, .. }
            | Self::MoveStashItem { opened, .. }
            | Self::PlaceCursorInStash { opened, .. }
            | Self::StashWithdraw { opened, .. }
            | Self::StashDeposit { opened, .. } => Some(opened),
            Self::DropCarriedItem { from: StashPlace::Stash { .. }, stash_opened, .. } => stash_opened,
            _ => return true,
        };
        opened.is_some() && current == opened && in_town == Some(true)
    }

    /// Both actions belong to the drawn open. A destination also belongs to
    /// the history and level from which the player chose it.
    pub fn matches_waypoint(self, session: &d2_gs::waypoints::WaypointSession) -> bool {
        let (object, opened) = match self {
            Self::WaypointTravel { object, opened, revision, .. } if revision == session.view_revision() => (object, opened),
            Self::WaypointTravel { .. } => return false,
            Self::WaypointClose { object, opened } => (object, opened),
            _ => return true,
        };
        session.opens() == opened && session.open().is_some_and(|menu| menu.object == object)
    }

    /// A queued NPC menu action applies to the interaction that produced it.
    /// Selections and line completion also require the Talk state from the same snapshot.
    pub fn matches_npc_interaction(self, session: &d2_gs::npc_menu::NpcMenuSession) -> bool {
        let (npc, opened, changes) = match self {
            Self::NpcMenuChoose { npc, opened, talk_changes, .. }
            | Self::NpcRevive { npc, opened, talk_changes, .. }
            | Self::NpcRespec { npc, opened, talk_changes }
            | Self::NpcTalkChoose { npc, opened, talk_changes, .. }
            | Self::NpcTalkDone { npc, opened, talk_changes } => (npc, opened, Some(talk_changes)),
            Self::NpcMenuCancel { npc, opened } => (npc, opened, None),
            _ => return true,
        };
        session.opens() == opened
            && session.open().is_some_and(|menu| menu.npc == npc)
            && changes.is_none_or(|changes| session.talk_changes() == changes)
    }
}

/// Which installed layouts the window uses (the character's Expansion flag).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GameMode {
    Classic,
    #[default]
    Expansion,
}

impl GameMode {
    pub fn of_character(expansion: bool) -> Self {
        if expansion { Self::Expansion } else { Self::Classic }
    }

    pub fn inventory_variant(self) -> d2r_ui::inventory::Variant {
        match self {
            Self::Classic => d2r_ui::inventory::Variant::Classic,
            Self::Expansion => d2r_ui::inventory::Variant::Expansion,
        }
    }

    /// The installed quest log layout: the original (acts I..IV) for a classic character, the expansion log (I..V)
    /// otherwise (HYPOTHESIS, `quest_log_panel` module note).
    pub fn quest_log_variant(self) -> d2r_ui::quest_log_panel::Variant {
        match self {
            Self::Classic => d2r_ui::quest_log_panel::Variant::Original,
            Self::Expansion => d2r_ui::quest_log_panel::Variant::Expansion,
        }
    }

    /// The installed waypoint list: the original (acts I..IV) for a classic character, the expansion list otherwise
    /// (ui `waypoints_panel` note).
    pub fn waypoints_variant(self) -> d2r_ui::waypoints_panel::Variant {
        self.inventory_variant().into()
    }
}

#[derive(Clone, Debug)]
pub struct Config {
    pub title: String,
    /// Initial inner size in logical pixels.
    pub size: [u32; 2],
    pub mode: GameMode,
    /// UI button sounds to the network thread's item sound player (`crate::ui_sounds`); None: silent.
    pub ui_sounds: Option<crate::ui_sounds::UiSoundSender>,
    /// monster step 6: the window's handle of the session's one command inbox (the other handle is play's
    /// `world_pointer::PointerProducer`, the session's single actor feed and stash binding). It carries the unit
    /// commands and, in the same order, the server objects (`world_feed::UnitCommand::Object`, grassref). The world
    /// host drains it per frame (`window::world_host`). None: no world renderer in this build or no server
    /// (`--ui-preview`).
    pub world_units: Option<crate::world_feed::CommandInbox>,
    /// The local player's class and presented casts from play to the world host
    /// (`crate::casts::CastFeed`). None: no world renderer in this build or no server.
    pub world_casts: Option<crate::casts::CastFeed>,
    /// Confirmed game name for the top-right Automap info stack (`D2R_GAME_NAME` or `GameTicket::game_name`).
    pub game_name: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self { title: "d2r-client".into(), size: [1280, 720], mode: GameMode::default(), ui_sounds: None, world_units: None, world_casts: None, game_name: None }
    }
}

#[derive(Debug)]
pub struct PresentationError(pub String);

impl fmt::Display for PresentationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "presentation: {}", self.0)
    }
}

impl std::error::Error for PresentationError {}

/// `map_err(err("what"))`: an error with its context.
pub fn err<E: fmt::Display>(what: &'static str) -> impl FnOnce(E) -> PresentationError {
    move |e| PresentationError(format!("{what}: {e}"))
}

/// The window's wake-up signal (the snapshot itself waits in [`Shared`]).
#[derive(Clone, Copy, Debug)]
pub struct Wake;

/// State shared by the publishing threads and the window.
pub struct Shared {
    latest: Mutex<Option<Snapshot>>,
    pub ground: Option<Arc<GroundChannel>>,
    proxy: Mutex<Option<winit::event_loop::EventLoopProxy<Wake>>>,
    /// The window is gone (set by the window side).
    closed: AtomicBool,
    /// The network side ended (set by the publisher side); the window closes.
    ended: AtomicBool,
    end_reason: Mutex<Option<String>>,
}

impl Shared {
    /// A frame may have been superseded by a game-state publication while it was encoded.
    pub fn pending_snapshot_matches(&self, matches: impl FnOnce(&Snapshot) -> bool) -> bool {
        lock(&self.latest).as_ref().is_none_or(matches)
    }

    pub fn take_latest(&self) -> Option<Snapshot> {
        lock(&self.latest).take()
    }

    /// The window's event loop is up: later publishes wake it, and a waiting snapshot is shown now.
    pub fn attach(&self, proxy: winit::event_loop::EventLoopProxy<Wake>) {
        // Held across the check so a publish or an end in between either sees the proxy or is seen here.
        let mut slot = lock(&self.proxy);
        if lock(&self.latest).is_some() || self.ended() {
            let _ = proxy.send_event(Wake);
        }
        *slot = Some(proxy);
    }

    fn wake(&self) {
        if let Some(proxy) = lock(&self.proxy).as_ref() {
            let _ = proxy.send_event(Wake);
        }
    }

    /// The network side ended: the window closes on its next wake.
    fn end(&self, reason: Option<String>) {
        if let Some(r) = reason {
            lock(&self.end_reason).get_or_insert(r);
        }
        self.ended.store(true, Ordering::Release);
        self.wake();
    }

    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Acquire)
    }

    pub fn end_reason(&self) -> Option<String> {
        lock(&self.end_reason).clone()
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
        lock(&self.proxy).take();
    }
}

static SESSION: Mutex<std::sync::Weak<Shared>> = Mutex::new(std::sync::Weak::new());

pub fn leave_game(limit: std::time::Duration) -> Option<bool> {
    let shared = lock(&SESSION).upgrade().filter(|s| !s.ended())?;
    Some(leave_shared(&shared, limit))
}

fn leave_shared(shared: &Shared, limit: std::time::Duration) -> bool {
    // Avoids locking the window proxy, which the window thread may still hold.
    shared.closed.store(true, Ordering::Release);
    let end = std::time::Instant::now() + limit;
    while !shared.ended() && std::time::Instant::now() < end {
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    shared.ended()
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The game side's handle: publishes snapshots, never blocks. Dropping the last clone closes the window.
#[derive(Clone)]
pub struct Publisher {
    link: Arc<Link>,
}

/// Shared by every [`Publisher`] clone; its drop is the last publisher going away.
struct Link {
    shared: Arc<Shared>,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.shared.end(None);
    }
}

/// See [`Publisher::end_first`].
pub struct EndFirst(Option<Arc<Shared>>);

impl Drop for EndFirst {
    fn drop(&mut self) {
        if let Some(shared) = self.0.take() {
            shared.end(None);
        }
    }
}

impl Publisher {
    /// Replace what the window shows. Snapshots that arrive faster than the window draws are coalesced.
    pub fn publish(&self, snapshot: Snapshot) {
        let shared = &self.link.shared;
        if self.is_closed() || shared.ended() {
            return;
        }
        *lock(&shared.latest) = Some(snapshot);
        shared.wake();
    }

    /// gate-wsk 1210: a guard whose drop ends the session for the window (as the last publisher's drop does). The
    /// network thread declares it after its state, so the window stops drawing the world before that state (the
    /// pointer's object input among it) is dropped. `D2R_END_FIRST=0` off (then only the last publisher ends it).
    pub fn end_first(&self) -> EndFirst {
        let on = !matches!(std::env::var("D2R_END_FIRST").map(|v| v.trim().to_ascii_lowercase()).as_deref(), Ok("0" | "off"));
        EndFirst(on.then(|| self.link.shared.clone()))
    }

    /// The connection ended (error or server close): wake the window and close it. Later publishes are ignored.
    pub fn disconnect(&self, reason: impl Into<String>) {
        self.link.shared.end(Some(reason.into()));
    }

    /// The user closed the window (or it failed). Poll it from the network loop; [`Action::Closed`] follows too.
    pub fn is_closed(&self) -> bool {
        self.link.shared.closed.load(Ordering::Acquire)
    }
}

/// The route offer or assignment travels with the exact point, including across receive prefetch.
pub struct ActionEnvelope {
    action: Action,
    ground: GroundDispatch,
    pub point_trace: PointTrace,
}

// Process-local identity for a selected Window point. It never enters a protocol command.
pub type PointTrace = Option<std::num::NonZeroU64>;

pub fn next_point_trace() -> PointTrace {
    use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.try_update(Relaxed, Relaxed, |id| id.checked_add(1)).ok()
        .and_then(std::num::NonZeroU64::new)
}

#[derive(Clone, Copy, Debug)]
pub enum GroundDispatch {
    Ordinary,
    Assignment { player: u32, assignment: u64 },
    Route(GroundQueued),
}

impl ActionEnvelope {
    /// Called after Play has drained buffered world events. Routed points keep their
    /// existing admission and write receipt, including a denial for an obsolete offer.
    pub fn for_assignment(self, player: Option<u32>, assignment: u64) -> Option<(Action, Option<GroundQueued>)> {
        let route = match self.ground {
            GroundDispatch::Assignment { player: owner, assignment: source }
                if player != Some(owner) || assignment != source => return None,
            GroundDispatch::Route(queued) => Some(queued),
            _ => None,
        };
        Some((self.action, route))
    }
}

pub struct ActionSender(pub Sender<ActionEnvelope>);

impl ActionSender {
    pub fn send(&self, action: Action) -> Result<(), mpsc::SendError<ActionEnvelope>> {
        self.0.send(ActionEnvelope { action, ground: GroundDispatch::Ordinary, point_trace: None })
    }

    pub fn send_point(&self, action: Action, ground: GroundDispatch, point_trace: PointTrace) -> Result<(), mpsc::SendError<ActionEnvelope>> {
        self.0.send(ActionEnvelope { action, ground, point_trace })
    }
}

#[derive(Default)]
pub struct GroundChannel {
    input: Mutex<GroundLive>,
    writes: Mutex<std::collections::VecDeque<(GroundRouteOffer, GroundWriteResult)>>,
    /// The world host's plan collision (one shared copy) for Play's movement lane.
    planner: Mutex<Option<d2r_game::click_path::WalkPlanner>>,
    /// Play's copy of it with the server's objects stamped, for the window's click path.
    objects: Mutex<Option<d2r_game::click_path::WalkPlanner>>,
}

impl GroundChannel {
    pub fn take_write(&self) -> Option<(GroundRouteOffer, GroundWriteResult)> {
        lock(&self.writes).pop_front()
    }

    /// Play's stamped plan collision (None: no server objects, the plan grid).
    pub fn walk_objects(&self) -> Option<d2r_game::click_path::WalkPlanner> {
        lock(&self.objects).clone()
    }

    /// The window publishes the host's planner every frame; only a change takes the lock for writing.
    pub fn set_planner(&self, planner: Option<d2r_game::click_path::WalkPlanner>) {
        let mut slot = lock(&self.planner);
        let same = match (&*slot, &planner) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            *slot = planner;
        }
    }

    pub fn publish(&self, live: GroundLive) {
        *lock(&self.input) = live;
    }
}

/// Requests from the window, in order.
pub struct Actions {
    rx: Receiver<ActionEnvelope>,
    ground: Arc<GroundChannel>,
}

impl Actions {
    /// Wait for the next request. None once the window is gone and every request was taken.
    pub fn recv(&self) -> Option<Action> {
        self.rx.recv().ok().map(|envelope| envelope.action)
    }

    pub fn try_recv(&self) -> Option<Action> {
        self.try_recv_with_ground().map(|envelope| envelope.action)
    }

    pub fn try_recv_with_ground(&self) -> Option<ActionEnvelope> {
        self.rx.try_recv().ok()
    }

    pub fn ground_input(&self) -> &Mutex<GroundLive> {
        &self.ground.input
    }

    pub fn finish_ground_write(&self, offer: GroundRouteOffer, result: GroundWriteResult) {
        lock(&self.ground.writes).push_back((offer, result));
    }

    /// The window's plan collision for the movement lane (None before a world is open).
    pub fn walk_planner(&self) -> Option<d2r_game::click_path::WalkPlanner> {
        lock(&self.ground.planner).clone()
    }

    /// The movement lane's plan collision with the server's objects, every pass (a change takes the lock
    /// for writing).
    pub fn set_walk_objects(&self, stamped: Option<d2r_game::click_path::WalkPlanner>) {
        let mut slot = lock(&self.ground.objects);
        let same = match (&*slot, &stamped) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            *slot = stamped;
        }
    }
}

/// The window side. Created by [`channel`], consumed by [`Presenter::run`] or [`Presenter::spawn`].
pub struct Presenter {
    pub shared: Arc<Shared>,
    pub actions: ActionSender,
}

pub fn channel() -> (Publisher, Presenter, Actions) {
    channel_with_ground_input(false)
}

pub fn connected_channel() -> (Publisher, Presenter, Actions) {
    channel_with_ground_input(true)
}

fn channel_with_ground_input(connected: bool) -> (Publisher, Presenter, Actions) {
    let ground = Arc::new(GroundChannel::default());
    let shared = Arc::new(Shared {
        ground: connected.then(|| Arc::clone(&ground)),
        latest: Mutex::new(None),
        proxy: Mutex::new(None),
        closed: AtomicBool::new(false),
        ended: AtomicBool::new(false),
        end_reason: Mutex::new(None),
    });
    *lock(&SESSION) = Arc::downgrade(&shared);
    let (tx, rx) = mpsc::channel();
    (Publisher { link: Arc::new(Link { shared: shared.clone() }) }, Presenter { shared, actions: ActionSender(tx) }, Actions { rx, ground })
}



/// AUTHORED sample values (not game data) for [`run_offline`]: a level 2 Sorceress with Attack and Fire Bolt, a
/// few stats, two bag items and two belt potions whose pictures are installed HD item sprites (the Eye is marked
/// usable only to exercise right-click use). `D2R_CLIENT_OFFLINE_BELT=<armor code>` (e.g. `vbl` / `mbl`) equips a
/// belt so the popped rows can be checked, with a third potion in row 1; `D2R_CLIENT_OFFLINE_TARGET=1` shows a
/// sample monster title; `D2R_CLIENT_OFFLINE_STASH=1` opens a sample personal stash (AUTHORED items and gold bank on
/// the 1.14d grid of the default game mode) so the stash panel's input can be checked; `D2R_CLIENT_OFFLINE_CUBE=1`
/// opens a sample Horadric Cube (AUTHORED items on the installed 3 x 4 grid, moves and Transmute logged).
/// The AUTHORED offline world pick unit (GUID 200, the offline store's NPC; spawn 1).
const OFFLINE_NPC: crate::monster_view::ActorKey = crate::monster_view::ActorKey { id: d2_gs::monsters::ServerUnitId(200), spawn: 1 };

pub fn offline_snapshot() -> Snapshot {
    let mut hud = PlayerHud {
        life: Some(70),
        max_life: Some(100),
        mana: Some(30),
        max_mana: Some(80),
        stamina: Some(50),
        max_stamina: Some(100),
        left_skill: Some(0),
        right_skill: Some(36),
        ..Default::default()
    };
    hud.character_name = "Offline".into();
    hud.class = Some(1);
    hud.attributes.extend([(0, 10), (1, 35), (2, 25), (3, 10), (4, 5), (5, 1), (12, 2), (13, 900)]);
    // AUTHORED offline values for two installed descfunc 19 rows (Advanced Stats): 105 faster cast rate, 99 faster
    // hit recovery.
    hud.attributes.extend([(105, 20), (99, 10)]);
    let item = |id, label: &str, column, art: &str, usable| ItemView {
        id,
        label: label.into(),
        size: [1, 1],
        location: Location::Bag { column, row: 0 },
        art: Some(art.into()),
        classic_art: None,
        usable,
        hover: ItemHover::default(),
    };
    let items = vec![
        item(1, "Brain", 0, "data/hd/global/ui/items/misc/body_part/brain.sprite", false),
        item(2, "Eye", 1, "data/hd/global/ui/items/misc/body_part/eye.sprite", true),
    ];
    let potion = |id, slot, label: &str, file: &str| BeltItemView {
        id,
        slot,
        label: label.into(),
        art: Some(format!("data/hd/global/ui/items/misc/potion/{file}.sprite")),
        classic_art: None,
    };
    // No belt equipped: the default 4 boxes, so the belt does not open (one row).
    let belt = BeltView {
        equipped: None,
        items: vec![potion(10, 0, "Healing Potion", "healing_potion"), potion(11, 1, "Greater Mana Potion", "greater_mana_potion")],
        // The potions' descriptions (`ui::belt_tip`; AUTHORED, the name line only)
        tips: vec![
            item(10, "Healing Potion", 0, "data/hd/global/ui/items/misc/potion/healing_potion.sprite", true),
            item(11, "Greater Mana Potion", 1, "data/hd/global/ui/items/misc/potion/greater_mana_potion.sprite", true),
        ],
    };
    let mut belt = belt;
    if let Some(code) = std::env::var("D2R_CLIENT_OFFLINE_BELT").ok().filter(|c| !c.trim().is_empty()) {
        belt.equipped = Some(code.trim().to_owned());
        belt.items.push(potion(12, 5, "Full Rejuvenation Potion", "full_rejuv_potion"));
    }
    let target = std::env::var_os("D2R_CLIENT_OFFLINE_TARGET").filter(|v| v != "0").map(|_| TargetView {
        name: "Fallen".into(),
        life: 0.6,
        rank: TargetRank::Normal,
        corpse: false,
        descriptor: None,
        immunity_masks: [0; 3],
    });
    let gold = 1234;
    let level = hud.attributes.get(&12).copied().unwrap_or(1);
    let stash = std::env::var_os("D2R_CLIENT_OFFLINE_STASH").filter(|v| v != "0").map(|_| {
        use d2r_ui::stash_panel::{max_deposit, max_withdraw, server_grid};
        let gold_bank = 5000;
        let stashed = |id, label: &str, column, row, art: &str| ItemView {
            id,
            label: label.into(),
            size: [1, 1],
            location: Location::Bag { column, row },
            art: Some(art.into()),
            classic_art: None,
            usable: false,
            hover: ItemHover::default(),
        };
        Arc::new(StashView {
            size: server_grid(GameMode::default().inventory_variant()),
            items: vec![
                stashed(20, "Healing Potion", 0, 0, "data/hd/global/ui/items/misc/potion/healing_potion.sprite"),
                stashed(21, "Eye", 2, 1, "data/hd/global/ui/items/misc/body_part/eye.sprite"),
            ],
            incomplete_footprints: false,
            withdraw_only: false,
            gold_bank: Some(gold_bank),
            max_withdraw: max_withdraw(Some(gold), Some(gold_bank), Some(level)),
            max_deposit: max_deposit(Some(gold), Some(gold_bank), Some(level)),
            opened: 1,
            close_deferrals: 0,
            gold_transfer_pending: false,
        })
    });
    // ui: AUTHORED offline cube (D2R_CLIENT_OFFLINE_CUBE=1): two items on the installed 3 x 4 grid, opened once,
    // requests on and Transmute armed (both only reach the offline action log).
    let cube = std::env::var_os("D2R_CLIENT_OFFLINE_CUBE").filter(|v| v != "0").map(|_| {
        let cubed = |id, label: &str, column, row, art: &str| ItemView {
            id,
            label: label.into(),
            size: [1, 1],
            location: Location::Bag { column, row },
            art: Some(art.into()),
            classic_art: None,
            usable: false,
            hover: ItemHover::default(),
        };
        Arc::new(CubeView {
            size: d2r_ui::horadric_cube_panel::SERVER_GRID,
            items: vec![
                cubed(40, "Healing Potion", 0, 0, "data/hd/global/ui/items/misc/potion/healing_potion.sprite"),
                cubed(41, "Eye", 2, 3, "data/hd/global/ui/items/misc/body_part/eye.sprite"),
            ],
            opened: 1,
            close_deferrals: 0,
            requests: true,
            transmute_ready: true,
        })
    });
    Snapshot {
        npc_quest_actor: None,
        hud,
        fury_form: None,
        stat_point_offers: [None; 4],
        inventory: Some(Arc::new(InventoryView { size: [10, 4], items })),
        hand_arrivals: [None; 2],
        equip_arrivals: [None; 10],
        stash_unequip_refusal: None,
        bag_belt_cursor_empty: false,
        bag_move_births: None,
        gold: Some(gold),
        weapon_set: Some(WeaponSet::One),
        belt: Some(Arc::new(belt)),
        // The offline preview holds nothing on the cursor.
        cursor_item: None,
        bag_drop_birth: None,
        equipment_frame: None,
        item_targeting: None,
        item_targeting_cursor: None,
        shared_negotiated: false,
        stash_bag_rows: false,
        stash_advanced: false,
        shared_bank: None,
        extra_pages: None,
        chronicle: None,
        stash_clicks: None,
        // The offline preview has no other players.
        others: None,
        local_worn: None, // The offline preview wears nothing
        other_weapons: Arc::default(),
        local_worn_revision: 0,
        worn_colours: None,
        target,
        // The ui-commands rule applied to the sample values.
        max_gold_drop: Some(gold.min(level.saturating_mul(10_000))),
        skills: Some(Arc::new(SkillsView {
            skill_hover_inputs: None,
            ranks: vec![(36, 1)],
            remaining: Some(1),
            requests: false,
            learnable: Vec::new(),
            selectable: [0, 36].map(|id| SelectableSkill { id, quantity: None, source: None, charge_rank: None }).to_vec(),
            // AUTHORED sample slots (offline preview only): Skill 1 = 36 on the right hand, Skill 2 = 0 on the left.
            hotkeys: std::array::from_fn(|slot| match slot {
                0 => Some(SkillHotkey { skill: 36, side: SkillSide::Right, source: None }),
                1 => Some(SkillHotkey { skill: 0, side: SkillSide::Left, source: None }),
                _ => None,
            }),
            ..Default::default() // The offline preview has no confirmed tooltip inputs
        })),
        stash,
        cube,
        stash_cube: None,
        // Offline: no server game flags and no totals producer, so the resistance boxes stay blank.
        difficulty: None,
        difficulty_scaling: None,
        expansion: None,
        resistance_totals: Default::default(),
        stat_totals: Vec::new(),
        defense_total: None,
        vital_maxima: [None; 3],
        vital_max_stamina_q8: None,
        attack_ratings: [None; 2],
        attack_damages: [None; 2],
        // AUTHORED offline hireling (D2R_CLIENT_OFFLINE_HIRELING=1): a Rogue Scout (installed hireling.txt Class 271),
        // level 9, life 120 / 150, no name, skills or items.
        hireling: std::env::var_os("D2R_CLIENT_OFFLINE_HIRELING").filter(|v| v != "0").map(|_| {
            Arc::new(HirelingView { unit: 100, monster_class: Some(271), level: Some(9), life: [Some(120), Some(150)], ..HirelingView::default() })
        }),
        hireling_dead: None,
        // No server, so no quest values.
        quests: None,
        altar_display: None,
        // No server, so no NPC is identified.
        // Offline: no town is known, so no NPC is identified; D2R_CLIENT_OFFLINE_NPC_MENU=pick lists the AUTHORED
        // unit of the world pick fixture (class 147, its original menu) so the world click path can be tried.
        movement: None, // The offline preview has no session
        wire: None, // The offline preview has no session
        town_npcs: Arc::new(crate::npc_pick::TownNpcList {
            npcs: std::env::var("D2R_CLIENT_OFFLINE_NPC_MENU")
                .ok()
                .filter(|v| v == "pick")
                .and_then(|_| d2_gs::npc_menu::menu_of(147))
                .map(|menu| crate::npc_pick::TownNpc { key: OFFLINE_NPC, guid: 200, class: 147, title: None, menu })
                .into_iter()
                .collect(),
        }),
        // AUTHORED offline menu (D2R_CLIENT_OFFLINE_WAYPOINT=1): waypoints 0..=3 activated, the player at level 1
        // (levels.txt Rogue Encampment, waypoint 0), opened once.
        waypoint: std::env::var_os("D2R_CLIENT_OFFLINE_WAYPOINT").filter(|v| v != "0").map(|_| {
            Arc::new(WaypointView { object: 1, history: [0x102, 0x000F, 0, 0, 0, 0, 0, 0], current_level: Some(1), opened: 1, revision: 0, close_deferrals: 0 })
        }),
        // AUTHORED offline store (D2R_CLIENT_OFFLINE_VENDOR=1, or =gamble, or =repair for a Trade/Repair row), through
        // the play conversion (`vendor_of`): two Healing Potions on the Misc page (store page 3), the stash sample's
        // gold bank, no title and no prices (none are known).
        vendor: std::env::var("D2R_CLIENT_OFFLINE_VENDOR").ok().filter(|v| !v.is_empty() && v != "0").map(|v| {
            use crate::merchant_view::{MerchantItem, MerchantView};
            use d2_gs::merchant::StoreMode;
            let potion = |id, column| MerchantItem {
                page: 3,
                item: ItemView {
                    id,
                    label: "Healing Potion".into(),
                    size: [1, 1],
                    location: Location::Bag { column, row: 0 },
                    art: Some("data/hd/global/ui/items/misc/potion/healing_potion.sprite".into()),
                    classic_art: None,
                    usable: false,
                    hover: ItemHover::default(),
                },
            };
            let mode = if v == "gamble" { StoreMode::Gamble } else { StoreMode::Trade };
            let store = MerchantView { npc: 200, mode, opened: 1, grid: d2r_ui::vendor_panel::SERVER_GRID, items: vec![potion(30, 0), potion(31, 1)] };
            // AUTHORED notice (D2R_CLIENT_OFFLINE_VENDOR_NOTICE=waiting / refused): the first potion waiting, or the
            // not-enough-gold refusal (0x2A result 12, its installed key through ui `message_key`).
            let notice = match std::env::var("D2R_CLIENT_OFFLINE_VENDOR_NOTICE").as_deref() {
                Ok("waiting") => Some(crate::merchant_trade::TradeNotice::Waiting { item: Some(30) }),
                Ok("refused") => d2r_ui::vendor_panel::transaction::message_key(12)
                    .map(|text| crate::merchant_trade::TradeNotice::Refused { code: 12, text, serial: 1 }),
                _ => None,
            };
            Arc::new(vendor_of(&store, VendorFacts { gold_bank: Some(5000), repair: v == "repair", title: None, notice, ..VendorFacts::default() }))
        }),
        // AUTHORED offline NPC menu (D2R_CLIENT_OFFLINE_NPC_MENU=1): the server's 0x27 for GUID 200 (the offline
        // store's NPC) of class 147 through the play session and view, so the rows are the original table's (Gheed:
        // Talk, Trade, Gamble), no title. A choice or cancel only reaches the offline action log.
        npc_menu: std::env::var("D2R_CLIENT_OFFLINE_NPC_MENU").ok().filter(|v| v == "1").and_then(|_| {
            use d2_gs::npc_menu::{NpcInfo, NpcMenuSession};
            let mut session = NpcMenuSession::new();
            let info = NpcInfo { unit_type: d2_gs::npc_menu::UNIT_MONSTER, guid: 200, count: 0, messages: [(0, 0); 8] };
            session.on_npc_info(&info, |_| Some(147)).ok()?;
            crate::npc_menu_view::build(&session, |_| None, crate::item_sounds::npc_talk::NpcSpeech::AudioAndText).map(Arc::new)
        }),
        // AUTHORED offline world pick (D2R_CLIENT_OFFLINE_NPC_MENU=pick): one unit (GUID 200, spawn 1) drawn as a fixed
        // output rectangle, standing in for a host's drawn bounds (a fixture, not a fallback), and listed as an
        // identified town NPC of class 147 below; a left press in it asks for `Action::InteractNpc`.
        world_picks: std::env::var("D2R_CLIENT_OFFLINE_NPC_MENU").ok().filter(|v| v == "pick").map(|_| {
            let rect = d2r_ui::draw::Rect::new(200., 200., 160., 320.);
            let unit = d2r_ui::monster_target::PickCandidate { key: OFFLINE_NPC, rect, depth: 0., selectable: true };
            Arc::new(WorldPicks { monsters: vec![unit], objects: Vec::new() })
        }),
        // Offline: no installed item rules are loaded, so no requirement line is drawn.
        item_requirements: None,
        // AUTHORED offline roster (D2R_CLIENT_OFFLINE_PARTY=1): three other players, two in the local player's party
        // (`crate::party_feed::offline_sample`; not game data).
        party: std::env::var_os("D2R_CLIENT_OFFLINE_PARTY").filter(|v| v != "0").map(|_| Arc::new(crate::party_feed::offline_sample())),
        party_automap: None,
        // No server: no pointer state and no world, so `--ui-preview` opens no world host.
        world_pointer: None,
        ground_items: None,
        #[cfg(d2r_world_host)]
        loot_facts: None,
        world_identity: None,
        #[cfg(feature = "world")]
        unit_overlay_world: None,
        #[cfg(feature = "world")]
        warcry_recipients: Default::default(),
        #[cfg(feature = "world")]
        overhead_rows: Default::default(),
        object_input: Default::default(),
        world_level: None,
        hero_level: None,
        den_of_evil_available: None,
        hero_town: false,
        skill_delay_active: false,
        weapon_skills: None,
        world_hero: None,
        world_rooms: Vec::new(),
        pets: Arc::new(crate::ui::pets::offline_sample()), // D2R_CLIENT_OFFLINE_PETS=1
        allies: Arc::new(crate::ui::allies::offline_sample()), // D2R_CLIENT_OFFLINE_PETS=1
        ping_ms: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ui_instance_uses_only_dx12_on_windows_and_platform_defaults_elsewhere() {
        let desc = ui_instance_descriptor();
        #[cfg(windows)]
        assert_eq!(desc.backends, wgpu::Backends::DX12);
        #[cfg(not(windows))]
        assert_eq!(desc.backends, wgpu::InstanceDescriptor::new_without_display_handle().backends);
    }

    /// item-tooltips 1212: one own packed poison triplet is one source; none, a broken triplet, an incomplete list
    /// or a set list with poison give no count.
    #[test]
    fn own_poison_sources_count_complete_triplets_only() {
        let st = |id, value| HoverStat { id, param: 0, value };
        let lists = |base: Vec<HoverStat>, sets: Vec<(u8, Vec<HoverStat>)>, complete| HoverStatLists { base, runeword: Vec::new(), sets, complete };
        let venom = vec![st(57, 54), st(58, 54), st(59, 100), st(254, 59)];
        assert_eq!(lists(venom.clone(), Vec::new(), true).own_poison_sources(), Some(1));
        assert_eq!(lists(venom.clone(), Vec::new(), false).own_poison_sources(), None);
        assert_eq!(lists(vec![st(57, 54), st(59, 100)], Vec::new(), true).own_poison_sources(), None);
        assert_eq!(lists(vec![st(45, 5)], Vec::new(), true).own_poison_sources(), None);
        assert_eq!(lists(venom, vec![(0, vec![st(57, 1)])], true).own_poison_sources(), None);
    }

    #[test]
    fn the_same_damage_for_two_hands_is_worded_once() {
        let lists = |base: &[(u16, i64)]| HoverStatLists { base: base.iter().map(|&(id, value)| HoverStat { id, param: 0, value }).collect(), ..Default::default() };
        let ids = |base: &[(u16, i64)]| lists(base).worded_stats().iter().map(|stat| stat.id).collect::<Vec<_>>();
        assert_eq!(ids(&[(21, 16), (22, 31), (23, 16), (24, 31), (39, 5)]), [21, 22, 39]);
        assert_eq!(ids(&[(22, 9), (24, 9)]), [22]);
        assert_eq!(ids(&[(21, 16), (22, 31), (23, 16), (24, 40)]), [21, 22, 23, 24], "another range keeps its line");
        assert_eq!(ids(&[(23, 16), (24, 40)]), [23, 24]);
    }

    #[test]
    fn own_poison_is_worded_beside_fillers_without_poison() {
        let st = |id, value| HoverStat { id, param: 0, value };
        let child = |stats| HoverSocketProperties { id: 2, source: HoverSocketPropertySource::FixedTable, stats };
        let sources = |fillers: Vec<HoverSocketProperties>, poison_receipt| ItemHover {
            stats: HoverField::Value(HoverStatLists { base: vec![st(57, 54), st(58, 54), st(59, 100)], complete: true, ..Default::default() }),
            socket_properties: HoverField::Value(fillers),
            poison_receipt,
            ..Default::default()
        }.socket_tooltip_stats().unwrap().poison_sources;
        assert_eq!(sources(vec![child(vec![st(39, 5)])], false), Some(1));
        assert_eq!(sources(vec![child(vec![st(39, 5)])], true), None, "the received total can hold a filler's poison");
        assert_eq!(sources(vec![child(vec![st(57, 9), st(58, 9), st(59, 50)])], false), Some(2));
    }

    #[test]
    fn publish_keeps_only_the_latest_snapshot_and_stops_after_close() {
        let (publisher, presenter, _actions) = channel();
        let mut first = Snapshot::default();
        first.hud.life = Some(10);
        let mut second = Snapshot::default();
        second.hud.life = Some(20);
        publisher.publish(first);
        publisher.publish(second);
        assert_eq!(presenter.shared.take_latest().and_then(|s| s.hud.life), Some(20));
        assert!(presenter.shared.take_latest().is_none());
        presenter.shared.close();
        assert!(publisher.is_closed() && !presenter.shared.ended());
        publisher.publish(Snapshot::default());
        assert!(presenter.shared.take_latest().is_none());
    }

    #[test]
    fn the_last_publisher_drop_or_a_disconnect_ends_the_window() {
        let (publisher, presenter, _actions) = channel();
        let second = publisher.clone();
        drop(publisher);
        assert!(!presenter.shared.ended());
        drop(second);
        assert!(presenter.shared.ended());
        assert_eq!(presenter.shared.end_reason(), None);

        let (publisher, presenter, _actions) = channel();
        publisher.disconnect("connection reset");
        publisher.publish(Snapshot::default());
        assert!(presenter.shared.ended() && presenter.shared.take_latest().is_none());
        drop(publisher);
        assert_eq!(presenter.shared.end_reason().as_deref(), Some("connection reset"));
    }

    #[test]
    fn the_end_first_guard_ends_the_window_before_the_session_state_drops() {
        let (publisher, presenter, _actions) = channel();
        {
            let session_state = presenter.shared.clone(); // stands in for `net`, declared before the guard
            let _end_first = publisher.end_first();
            assert!(!presenter.shared.ended());
            drop(session_state);
        }
        assert!(presenter.shared.ended(), "the guard's drop ends the window while a publisher still lives");
        assert_eq!(presenter.shared.end_reason(), None);
        publisher.publish(Snapshot::default());
        assert!(presenter.shared.take_latest().is_none(), "later publishes are ignored");
    }

    #[test]
    fn a_store_joins_the_vendor_view_with_its_items_and_no_price() {
        use crate::merchant_view::{MerchantItem, MerchantView};
        use d2_gs::merchant::StoreMode;
        // AUTHORED store (no game data): one Healing Potion on the Misc page as the bag view resolves it.
        let art = "data/hd/global/ui/items/misc/potion/healing_potion.sprite";
        let potion = ItemView {
            id: 10,
            label: "Healing Potion".into(),
            size: [1, 1],
            location: Location::Bag { column: 4, row: 2 },
            art: Some(art.into()),
            classic_art: None,
            usable: true,
            hover: ItemHover::default(),
        };
        let store = Arc::new(MerchantView { npc: 0x40, mode: StoreMode::Gamble, opened: 2, grid: [10, 10], items: vec![MerchantItem { page: 3, item: potion }] });
        let mut views = VendorViews::default();
        let gold = |g: u32| VendorFacts { gold_bank: Some(g), ..VendorFacts::default() };
        let v = views.publish(Some(&store), gold(700)).expect("open");
        assert_eq!((v.npc, v.mode, v.opened, v.gold_bank), (0x40, VendorMode::Gamble, 2, Some(700)));
        let s = &v.items[..];
        assert_eq!(s.len(), 1);
        assert_eq!((s[0].tab, s[0].item.id, s[0].item.size, s[0].item.location), (3, 10, [1, 1], Location::Bag { column: 4, row: 2 }));
        assert_eq!((s[0].item.art.as_deref(), s[0].item.label.as_str(), s[0].price), (Some(art), "Healing Potion", None));
        assert!(v.title.is_none() && v.available.is_none() && v.repair_all_cost.is_none() && v.sell_prices.is_empty(), "unknown stays unknown");
        assert!(views.publish(Some(&store), gold(700)).is_some_and(|w| Arc::ptr_eq(&w, &v)), "unchanged: the same Arc");
        assert!(views.publish(Some(&store), gold(800)).is_some_and(|w| !Arc::ptr_eq(&w, &v)), "the gold bank changed");
        // The transaction owner's waiting request names the pending item; a refusal has none.
        let waiting = crate::merchant_trade::TradeNotice::Waiting { item: Some(10) };
        let w = views.publish(Some(&store), VendorFacts { notice: Some(waiting), ..gold(800) }).expect("open");
        assert_eq!((w.notice, w.pending()), (Some(waiting), Some(10)));
        let refused = crate::merchant_trade::TradeNotice::Refused { code: 12, text: "@TransactionResults10", serial: 1 };
        assert_eq!(views.publish(Some(&store), VendorFacts { notice: Some(refused), ..gold(800) }).and_then(|r| r.pending()), None);
        assert!(views.publish(None, gold(800)).is_none(), "closed");
        // A Trade/Repair row selects the smith art for a trade store only; the title is passed through (PLACEHOLDER).
        let trade = MerchantView { npc: 0x41, mode: StoreMode::Trade, opened: 1, grid: [10, 10], items: Vec::new() };
        let smith = vendor_of(&trade, VendorFacts { repair: true, title: Some("Smith".into()), ..VendorFacts::default() });
        assert_eq!((smith.mode, smith.title.as_deref()), (VendorMode::Repair, Some("Smith")));
        let repair = VendorFacts { repair: true, ..VendorFacts::default() };
        assert_eq!((vendor_of(&trade, VendorFacts::default()).mode, vendor_of(&store, repair).mode), (VendorMode::Trade, VendorMode::Gamble));
    }

    #[test]
    fn socket_tooltip_stats_merges_mirrored_filler_into_two_hand_only_weapon() {
        let stat = |id: u16, value: i64| HoverStat { id, param: 0, value };
        let hover = ItemHover {
            stats: HoverField::Value(HoverStatLists {
                base: vec![stat(24, 9)],
                complete: true,
                ..Default::default()
            }),
            socket_properties: HoverField::Value(vec![HoverSocketProperties {
                id: 1,
                source: HoverSocketPropertySource::FixedTable,
                stats: vec![stat(22, 9), stat(24, 9)],
            }]),
            ..Default::default()
        };
        let combined: Vec<(u16, i64)> = hover.socket_tooltip_stats().unwrap().stats.iter().map(|s| (s.id, s.value)).collect();
        assert_eq!(combined, [(24, 9), (24, 9)]);

        // A secondary-only filler (e.g. FixedTable on a two-hand-only weapon) also aligns mirrored runeword and jewel lists.
        let gemword = ItemHover {
            stats: HoverField::Value(HoverStatLists {
                runeword: vec![stat(22, 2), stat(24, 2)],
                complete: true,
                ..Default::default()
            }),
            socket_properties: HoverField::Value(vec![
                HoverSocketProperties { id: 1, source: HoverSocketPropertySource::FixedTable, stats: vec![stat(24, 2)] },
                HoverSocketProperties { id: 2, source: HoverSocketPropertySource::JewelBase, stats: vec![stat(22, 9), stat(24, 9)] },
            ]),
            ..Default::default()
        };
        let combined: Vec<(u16, i64)> = gemword.socket_tooltip_stats().unwrap().stats.iter().map(|s| (s.id, s.value)).collect();
        assert_eq!(combined, [(24, 2), (24, 2), (24, 9)]);
    }

    #[test]
    fn leaving_from_another_thread_waits_for_network_loop_bounded() {
        let (publisher, presenter, _actions) = channel();
        let shared = presenter.shared.clone();
        assert!(!leave_shared(&shared, std::time::Duration::from_millis(20)));
        let network = std::thread::spawn(move || {
            let _end = publisher.end_first();
            while !publisher.is_closed() {
                std::thread::yield_now();
            }
        });
        assert!(leave_shared(&shared, std::time::Duration::from_secs(20)));
        network.join().unwrap();
    }

    #[test]
    fn actions_end_when_the_window_side_is_dropped() {
        let (_publisher, presenter, actions) = channel();
        presenter.actions.send(Action::SelectWeaponSet(WeaponSet::Two)).unwrap();
        presenter.actions.send(Action::Closed).unwrap();
        drop(presenter);
        assert_eq!(actions.try_recv(), Some(Action::SelectWeaponSet(WeaponSet::Two)));
        assert_eq!(actions.try_recv(), Some(Action::Closed));
        assert_eq!(actions.recv(), None);
    }
}

/// The game state owner closes the open waypoint menu when a queued action
/// starts a walk (`play.rs`); the same switch as the other 1204 close rules, `D2R_WAYPOINT_CLOSE=0`.
pub fn waypoint_close_on_walk() -> bool {
    waypoint::close_rules_on()
}
