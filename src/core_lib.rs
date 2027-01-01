//! d2r_client_core: the d2r-client modules under the hot edit loop (crates/client-split, 2026-12-10).
//!
//! The bin target (src/main.rs) keeps play.rs and its submodules that drive the session, presentation::window,
//! realm_ui, the release gate drivers (gate_*.rs, move_script) and the join bench, and reaches these modules
//! through `use d2r_client_core::*`, so their `crate::` paths are the same in both targets. The play submodules
//! and the window parts the library modules use live in `play` and `presentation::window` here; play.rs and
//! window.rs re-export them under their old paths.

pub mod diag;
pub mod ruleset;
pub mod realm_proof;
pub mod mods;
pub mod mods_ui;
pub mod worker_stack;
pub mod native_profile;
pub mod hireling_feed; // The presenter's hireling from the pet session
pub mod party_feed; // The Party screen roster from the session's player roster
pub mod inventory_actions;
pub mod belt_receipt; // NET.client-wiring.c2s.63: the decoded server slot settles an owned 0x63
pub mod item_requirements; // Confirmed tooltip requirement lines
pub mod item_sounds;
pub mod hero_speech; // ui: the full-bag speech (voice, [Game] chat line, 2 s cooldown)
pub mod automap_marks; // automap NPC crosses, names and the stash label
pub mod classic_tables; // The 1.14d cells of the installed item and vendor tables
pub mod live_items;
pub mod set_membership;
pub mod monster_view;
pub mod monster_motion; // The drawn path of server monsters
pub mod server_stats; // A classic server's itemstatcost save columns
pub mod connected_movement;
pub mod world_feed;
pub mod warlock_minions;
pub mod monsters;
pub mod monster_skill_modes; // The monster mode of a 0x4C / 0x4D cast from the installed tables
#[cfg(test)]
mod monster_casts_tests; // imp-live-client 1212: two-act regression of monster 0x4C / 0x4D / 0x15
pub mod character_attack;
pub mod weapon_mastery;
pub mod character_damage;
pub mod character_defense;
pub mod character_stats;
pub mod resistance_feed;
pub mod resistance_items;
pub mod skill_requirements;
pub mod quest_view;
pub mod stash_view;
pub mod cube_view; // ui: Horadric Cube published view
pub mod cube_actions; // ui: Horadric Cube item moves on page 3, the shared planner's shape
pub mod trade_actions; // Item moves into, out of and inside our trade grid (page 2)
pub mod object_labels;
pub mod classic_select; // Classic object selection box from the installed COF / DCC headers
pub mod stash_pick; // Class-267 stash object eligibility, live keys and the shared world pick
pub mod door_pick; // Door objects under the pointer (client 0x3D)
pub mod portal_pick; // Level warps, portals and shrines (pick, press, label, sound)
pub mod door_state; // doors' client mode, collision, label and sounds
pub mod portal_script; // The unattended live portal run (test driver, off unless set)
pub mod duo_script; // party-trade: the two-client party, chat and player trade run (test driver, off unless set)
pub mod world_pointer; // Hover and left click on drawn server NPCs and the stash (world pointer path)
#[cfg(d2r_world_host)]
pub mod loot;
pub mod ground_pick; // automap: drawn ground items in the world pick, pick-up through the inventory path
pub mod merchant_view;
pub mod npc_menu_view;
pub mod merchant_trade;
pub mod merchant_price_view; // stash-panel: item packet header facts for the computed vendor prices
pub mod worn_colour; // worn items' colour inputs for the world (presentation only)
pub mod item_affixes; // sormastery61: required-level affix ids from those header facts and the live item's names
pub mod npc_pick; // Identified town NPCs (live registry instance, town, menu class) for the pointer path
pub mod ui_sounds;
pub mod server_caps; // D2R panel features gated by a server capability (HOST POLICY)
pub mod waypoint_view;
pub mod world;
pub mod realm_link; // The realm window <-> game process link (in-game chat and friends)
pub mod cinema; // cinema: the Cinematics menu and the Credits (`d2r-client cinema`)
#[cfg(feature = "world")]
pub mod bestiary_check; // cinema: headless check of the client Bestiary render view
pub mod surface; // Surface reconfiguration beside loader threads that submit
pub mod display; // Display modes, DPI sizing, present-mode selection, FPS pacing, legacy toggle guards
#[cfg(all(d2r_world_host, any(windows, target_os = "linux")))]
pub mod allocator; // The process allocator (rusty_alloc; D2R_ALLOC=system: the system heap)
#[cfg(all(d2r_world_host, any(windows, target_os = "linux")))]
pub mod allocator_trim; // Optional periodic collection of abandoned segments (D2R_ALLOC_TRIM in ms, off by default).
#[cfg(all(windows, feature = "world"))]
pub mod heapcensus; // mem-footprint 1212: live heap by size class and sampled call stack (D2R_HEAPCENSUS, off)
#[cfg(all(windows, feature = "world"))]
pub mod readledger; // Per-file read ledger of the join bench (`--ledger`)
pub mod wire; // Consumers of the typed 1.14d server messages (HOOK)
pub mod attack_miss;
pub mod casts; // Local player skill casts (guard, skills.txt costs, presentation feed)
pub mod server_delay; // cast-guard 1212: the 1.14d skills.txt `delay` the server refuses by (state 121)
pub mod cast_sounds; // Cast start sounds of the local hero, every class
pub mod cast_script; // Unattended live cast run (D2R_CLIENT_CAST_SCRIPT)
pub mod room_route; // Room-graph Teleport hops for the BossNav descent (test drivers)
pub mod hero_events; // Classic quest hero events (0x2C player) -> D2R stinger + hero line
pub mod area_voice; // the hero line on entering an area
pub mod gold_script; // Unattended gold drop run (D2R_CLIENT_GOLD_SCRIPT)
pub mod move_circle; // Unattended held-LMB circle run (D2R_CLIENT_MOVE_CIRCLE)
pub mod state_fx; // The local player's skill states end their state overlays
#[cfg(feature = "map-record")]
pub use ui::recorder::win32; // The window type the viewer's recorder asks for (`crate::win32`)
#[cfg(feature = "world")]
pub mod sentry_observer;
pub mod hydra; // The server's hydra units (Hydra 62 pets) for the host's Hydra heads
pub mod chain_targets; // sorc-skills2: the confirmed hostile monsters as the host's Chain Lightning targets
pub mod trap; // The server trap monsters' 0x4C / 0x4D for the host's trap missiles
pub mod exit; // Timed exit stages
#[cfg(feature = "world")]
pub mod loadscreen; // The game's HD loading panel while the play window loads
#[cfg(feature = "world")]
pub mod prepare; // `d2r-client prepare-casts`, the skill effect entry converted headless on the CPU
#[cfg(d2r_world_host)]
pub mod stop; // D2R_STOP_FILE (gpu_run --stop-env) closes the windows; unset = nothing
#[cfg(unix)]
pub mod unix_fs_compat; // the Windows file-safety vocabulary (access / share / reparse flags) of the loot, chronicle and open-game stores on Unix
pub mod ui; // The text HUD, the Esc pause menu, every viewer option, the Bestiary module
pub mod skill_ui_feed; // The confirmed skill tooltip inputs for the presentation snapshot
pub mod skill_ui_live; // Skill point and weapon swap verbs of the headless live console
pub mod save_path;
#[cfg(windows)]
pub mod stablepath; // The client runs through one junction path (driver pipeline cache)
pub mod gpu_loss;
pub mod skill_ui_bonus; // Presentation-only skill levels at join (skill stats of the confirmed items)
/// The presentation snapshot, its tables and panels; presentation.rs declares the library part of the window.
pub mod presentation;

/// crates/client-split: the play submodules the library modules use (play.rs re-exports them).
pub mod play {
    pub mod ground_route;
    /// Walk / run, position sync and resync, keepalive, the end of the game and the local death.
    pub mod movement;
    pub mod taunt_chat; // Monster taunt chat line ("Andariel says: Die, maggot!")
    pub mod owner_whirlwind;
    pub mod impact_sounds;
    pub mod monster_sounds;
    /// Andariel's death control (camera shake of `andycontrol0`) on her confirmed death mode.
    pub mod andariel_death;
    /// Act boss and signature quest boss death controls (Blood Raven, Duriel, Mephisto, Baal, Shenk, Izual).
    pub mod boss_deaths;
    /// Act I-V scripted quest setpiece orchestration (VFX bursts, camera shakes, music stingers, vis events, audio).
    pub mod quest_setpieces;
    pub(crate) mod realm_clone;
    pub mod cast_missile_sounds;
    pub mod remote_whirlwind; // other players' Whirlwind audio lifecycle
    pub mod approach_core; // The approach switch and unit type the library modules read
    pub mod mod_net; // Session-scoped bidirectional 0xEC ModMessage channel bridge
    pub mod mod_packets_bridge; // On-demand 256-bit decoded packet hooks, corpse transport, and ModWorldBridge
    mod startup; // the game files and the prewarm threads before a window opens (`open_assets`)
    pub use startup::{open_assets, open_game_files};
}
