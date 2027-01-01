//! The `play` network loop: the window's actions go to the server, the server's events go to the world, and the
//! world goes back to the window as snapshots.
//!
//! Item requests (classes): `MoveItem` and `UseItem` go through the one sequencer
//! ([`crate::inventory_actions::InventoryActions`]): `LiveItems` plans and checks them, `item_commands` encodes them,
//! and the next command of a request is written only after the server confirmed the previous one (item packet, item
//! unit removal), refused it (0x5A `CANTDOTHAT`) or the step timed out. A failed write ends the request. Item
//! sounds (`crate::item_sounds`) are armed only for commands this loop wrote, so only confirmed user actions sound;
//! the join inventory and other players' items stay silent.
//!
//! Equip gate: a move that equips (0x1A) or swaps into a body location (0x1D) starts only when
//! [`ItemRules::equip_check`] knows every equipped item's requirements from the installed tables and the published
//! stats meet them (a failed 0x1A requirement check makes the 1.14d server abort the client). Anything unknown keeps
//! the move local; known eligible plain gear goes out.
//!
//! Belt (`d2_gs::belt_commands`): `BeltCell`, `UseBelt` (with Shift = the hireling, 0x26 `bUseOnMerc`) and
//! `StoredToBelt` (0x63, Shift + left click in the inventory) go through one `BeltGuard` with the facts the
//! installed tables give (beltable, 1 x 1, `useable`, the equipped belt's box count) and the sequencer's confirmed
//! cursor. The belt guard, the item sequencer and a weapon swap never wait at the same time, and nothing goes to the
//! belt while a trade is open (0x26 aborts the client in a trade). A confirmed belt use or pickup plays its item sound
//! (`item_sounds::ItemSounds::belt_sent` / `belt_done`).
//!
//! UI commands (`d2_gs::ui_commands`): `SpendStatPoint` (0x3A), `SelectWeaponSet` (0x60) and
//! `DropGold { amount }` (0x50, the window's drop dialog) go through one `UiCommandGuard`, fed from the local
//! player's attributes, 0x19 / 0x97 / 0x77 and load complete. A weapon swap is not sent while an item or belt request
//! runs, and an item request is not started while a swap waits (the server aborts a swap whose hand item is moving).
//!
//! Personal stash (`crate::stash_view`, stash data owner holybolt-spiral): the server's 0x77 16 for a sent press on
//! the live Bank opens `StashSession` and the item guard's stash page (`set_open_page(Stash)`; page 4 also needs the in-town state,
//! `ClientWorld::in_town`, below); 0x77 17, an act change (`ActLoaded`) and the end of the game
//! (the network side ends) close it. While open, `StashViews` publishes the stash page 4 items and gold from the
//! decoded state into `Snapshot::stash`. Stash commands (`d2_gs::stash_commands`, stash data owner):
//! `CloseStash` (0x4F button 18), `StashWithdraw` (19) and `StashDeposit` (20) go through one `StashGuard`, checked
//! against the session's open state, the trade state and the published level, gold and gold bank. Transfers need
//! confirmed town and the current Bank generation. A close can dismiss the matching Bank while town is unknown.
//! The close has no server
//! answer: the session closes when it is written, so the snapshot drops the stash, and a repeated close is refused
//! (`Closed`). A withdraw or deposit waits for the gold bank to move (0x1D..0x1F) or times out; the gold itself
//! changes only when the server publishes it. A gold drop and a stash transfer are never pending together: both move
//! the carried gold, and an over-gold drop aborts the client. Opening needs a clicked stash object (0x51 decode and
//! world selection of objects); `MoveStashItem` goes through the item sequencer's stash planner
//! (`InventoryActions::on_stash_move`, the 1.14d server grid of the game mode), which keeps every page-4 move local
//! until the host knows the player is in town and the stash is open. Town: `ClientWorld::in_town` (rooms 0x07 / 0x08,
//! act load 0x03, installed actinfo.txt / levels.txt towns; `d2_gs::area_state`). The item guard gets true
//! only when it is `Some(true)` and the stash guard gets the `Option`, after every world event.
//!
//! Skill points: `AddSkillPoint(skill)` goes through `ClientWorld::skills` (`skill_packets::LocalSkills`) with that
//! skill's installed skills.txt requirements (`crate::skill_requirements::SkillRequirementsTable`, vigor-shock);
//! `SkillsView::requests` is true only while the table loaded, and a skill the table marks unavailable stays local.
//! `LocalSkills::tick` runs every pass, so a request the server never answers times out.
//!
//! Hand skills: the window's hand pickers (ui `playtest_hud::SkillSelect`) send `SelectSkill` (0x3C) only for
//! entries in `SkillsView::selectable`: own skills at a confirmed positive level and charged skills on active local
//! equipment (stat 204). The server checks the exact skill and owner. The network revalidates that pair
//! after receiving a click or hotkey. The HUD hand and owner change together on the server's `SkillSelected`.
//!
//! Skill hotkeys: `SkillsView::hotkeys` is `ClientWorld::hotkeys`, the 16 slots the server published (0x7B,
//! `d2_gs::skill_hotkeys`), excluding unavailable hand bindings. A Skill n press arrives as the same `SelectSkill` and passes the same
//! guard. Binding submits a request and the snapshot follows the next published slot.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use d2_gs::belt_commands::{BeltCompletion, BeltContext, BeltGuard, BeltInput, BeltItemEvent, BeltSlot};
use d2_gs::d2gs::{Command, Session, SkillHand, WorldEvent};
use d2_gs::item_commands::{ItemGuid, Outcome};
use d2_gs::monsters::MonsterPacket;
use d2_gs::skill_packets::{Bonus, Effective, HardRank, SkillOutcome, SkillState};
use d2_gs::stash_commands::{StashCompletion, StashFacts, StashGuard, StashOutcome};
use d2_gs::merchant::{MerchantCommand, MerchantStock};
use d2_gs::merchant_trade::{TradeCommand, TradeResult, RESULT_BOUGHT};
use d2_gs::npc_menu::NpcMenuSession;
use d2_gs::waypoints::{TravelCompletion, TravelOutcome, WaypointGuard, WaypointLevels};
use d2_gs::ui_commands::{ActiveWeaponSet, ServerUiPacket, UiCommand, UiCommandGuard, UiCompletion, UiOutcome};

use crate::wire::npc_rows::NpcAfterClose;
use crate::inventory_actions::{EquipRefusal, Ended, InventoryActions, ItemRules, PlayerStats, Rejected, Step};
use crate::item_sounds::ItemSounds;
use crate::live_items::{BELT_BODY_LOC, Holder, LiveItem, LiveItems, Place};
use crate::presentation::{self, Action, Config, SkillSide, Snapshot, WeaponSet};
use crate::skill_requirements::{SkillRequirementsTable, SkillSession};
use crate::stash_view::{StashSession, StashViews};
use crate::cube_view::CubeViews; // ui: the Horadric Cube view (it moves items)
use crate::cube_actions::{CubeButtons, TransmuteEnd};
use d2_gs::cube_commands::CubeSession;
use crate::merchant_view::MerchantViews;
use crate::npc_menu_view::NpcMenuViews;
use crate::merchant_trade::{store_open, TradeDesk, TradeEnd, TradeFacts};
use crate::npc_pick::TownNpcViews;
use crate::waypoint_view::WaypointViews;
use crate::quest_view::QuestViews;
use crate::world::ClientWorld;

mod charged_skills;
pub(crate) use d2r_client_core::play::ground_route;
/// The unattended item-move run for the C2S capture (`D2R_CLIENT_ITEM_SCRIPT=moves`).
mod item_script;
/// The `Item` steps of the gate route driver (`crate::item_parity`).
mod item_parity;
/// Walk / run, position sync and resync, keepalive, the end of the game and the local death.
pub(crate) use d2r_client_core::play::movement;
pub(crate) use d2r_client_core::play::taunt_chat; // Monster taunt chat line ("Andariel says: Die, maggot!")
pub(crate) use d2r_client_core::play::owner_whirlwind;
mod whirlwind_intake;
mod whirlwind_sound;
#[cfg(all(test, windows, any(feature = "world", feature = "private-whirlwind-owner-fixture")))]
mod whirlwind_grouped;
pub(crate) use d2r_client_core::play::impact_sounds;
pub(crate) use d2r_client_core::play::monster_sounds;
/// Andariel's death control (camera shake of `andycontrol0`) on her confirmed death mode.
pub(crate) use d2r_client_core::play::andariel_death;
/// Act boss and signature quest boss death controls (Blood Raven, Duriel, Mephisto, Baal, Shenk, Izual).
pub(crate) use d2r_client_core::play::boss_deaths;
/// Act I-V scripted quest setpiece orchestration (VFX bursts, shakes, music stingers, vis events, audio).
pub(crate) use d2r_client_core::play::quest_setpieces;
pub(crate) use d2r_client_core::play::cast_missile_sounds;
pub(crate) use d2r_client_core::play::remote_whirlwind; // Other players' Whirlwind audio lifecycle
/// A far unit press walks / runs there first (0x02 / 0x04), then its owner interacts.
pub(crate) mod approach;
/// npc-first-click: the queued 0x13 of a far town NPC press waits for the server's hero (P0 1212).
mod npc_approach;
pub(crate) use d2r_client_core::play::approach_core;
pub(crate) use d2r_client_core::play::mod_net;
pub(crate) use d2r_client_core::play::mod_packets_bridge;
use crate::movement_gate::MovementGate as _; // crates/client-split: gate-roof 1210 probes (bin side)
mod bash_approach;
mod area_voice;
mod melee_approach; // A melee skill at a monster out of reach walks to it first
mod remote_move_targets;
#[cfg(d2r_world_host)]
mod attached_network;
#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/_hook_play.rs"));
#[cfg(d2r_world_host)]
pub(crate) mod shared_session;
#[cfg(d2r_world_host)]
mod shared_projection;

#[cfg(d2r_world_host)]
fn shared_enabled(profile: Option<d2_gs::d2r::Profile>) -> bool {
    profile.is_some_and(d2_gs::d2r::Profile::shared_stash)
}

/// NET.client-parity.stash-cube.world-movement-64bee457: the world actions a confirmed open stash holds back. They
/// start movement or an interaction (a walk, a unit or object, a ground pickup, a pointer cast); a close action and
/// item drops pass. An Auto-Gold walk-over pickup waits too, like the bag pickup it replaces.
fn stash_open_holds(action: &Action) -> bool {
    matches!(action,
        Action::WalkWorld(_) | Action::Move { .. } | Action::MoveInPlacement { .. }
        | Action::MoveToUnit { .. } | Action::RunKey { .. } | Action::ApproachRun { .. }
        | Action::InteractPlayer { .. } | Action::InteractNpc { .. }
        | Action::OperateStash { .. } | Action::PickUpGroundItem { .. } | Action::AutoGoldPickup { .. }
        | Action::PointerCast(_)
    )
}

#[cfg(test)]
mod stash_open_hold_tests {
    use super::*;

    #[test]
    fn an_open_stash_holds_movement_pickups_and_auto_gold_but_not_its_own_controls() {
        for held in [
            Action::RunKey { down: true, always_run: false },
            Action::PickUpGroundItem { item_id: 7, spawn: 1, to_cursor: false },
            Action::AutoGoldPickup { item_id: 7, spawn: 1 },
        ] {
            assert!(stash_open_holds(&held), "{held:?}");
        }
        for passes in [
            Action::CloseStash { opened: 1 },
            Action::StashDeposit { opened: 1, amount: 5 },
            Action::StashWithdraw { opened: 1, amount: 5 },
            Action::DropCursorItem { item_id: 5 },
        ] {
            assert!(!stash_open_holds(&passes), "{passes:?}");
        }
    }
}

#[cfg(d2r_world_host)]
fn competes_with_shared(action: Action) -> bool {
    use crate::wire::commands::WireCommand as Wire;
    matches!(action,
        Action::MoveItem(_) | Action::MoveBagItem { .. } | Action::PlaceBodyCursor(_)
        | Action::PlaceBagCursor(_) | Action::PlaceBagTarget { .. } | Action::PlaceCursorItem { .. }
        | Action::PickBagItem(_) | Action::PickEquipmentItem { .. } | Action::PickStashItem(_)
        | Action::MoveStashItem { .. } | Action::PlaceCursorInStash { .. }
        | Action::DropCursorItem { .. } | Action::PickUpGroundItem { .. } | Action::DropCarriedItem { .. }
        | Action::AutoGoldPickup { .. }
        | Action::UseItem(_) | Action::UseItemOnItem { .. } | Action::SelectWeaponSet(_)
        | Action::BeltCell { .. } | Action::MoveBagToBelt { .. } | Action::StoredToBelt(_) | Action::UseBelt { .. }
        | Action::MoveCubeItem(_) | Action::PlaceCursorInCube { .. } | Action::CubeTransmute
        | Action::TradeItem(_) | Action::VendorSellCursor { .. } | Action::VendorSell { .. } | Action::VendorBuy { .. }
        | Action::StashWithdraw { .. } | Action::StashDeposit { .. } | Action::DropGold { .. }
        | Action::Wire(Wire::MercItem { .. } | Wire::MercSlot { .. } | Wire::StackItem { .. }
            | Wire::UnstackItem { .. } | Wire::InsertSocket { .. } | Wire::ScrollToTome { .. }
            | Wire::ItemToCube { .. } | Wire::Transmogrify { .. } | Wire::ItemService { .. }
            | Wire::Orifice { .. } | Wire::SlotClick | Wire::SlotAccept)
    )
}

#[cfg(d2r_world_host)]
fn shared_matches(
    opened: u32, generation: u64, current_open: Option<u32>, town: Option<bool>,
    current: Option<(u64, bool)>, busy: bool,
) -> bool {
    !busy && current_open == Some(opened) && town == Some(true) && current == Some((generation, false))
}

// Reward broadcasts can change the enabled mask without a new stash generation.
fn chronicle_publication_key(view: Option<&presentation::ChronicleView>) -> Option<(u64, bool, [bool; 3])> {
    view.map(|view| (view.generation, view.pending, view.progress.enabled))
}

// A shared update can leave the personal page and inventory revision untouched.
fn stash_publication_key(
    stash: Option<&Arc<presentation::StashView>>,
    negotiated: bool,
    bank: Option<&presentation::SharedBank>,
) -> (Option<*const presentation::StashView>, bool, Option<(u64, bool)>) {
    (stash.map(Arc::as_ptr), negotiated, bank.map(|view| (view.generation, view.pending)))
}

#[cfg(all(test, windows, feature = "world"))]
mod shared_bank_tests {
    use super::*;
    use d2_gs::d2r::{CAP_SHARED_STASH, Profile, REQUIRED_CAPABILITIES};

    #[test]
    fn shared_publication_tracks_pending_and_generation_on_the_same_personal_page() {
        let page = Arc::new(presentation::StashView::default());
        let key = |generation, pending| {
            let bank = presentation::SharedBank { generation, pending, ..Default::default() };
            stash_publication_key(Some(&page), true, Some(&bank))
        };
        let idle = key(7, false);
        let pending = key(7, true);
        assert_ne!(idle, pending);
        assert_eq!(idle, key(7, false)); // rejection restores the original key
        assert_ne!(idle, key(8, false));
        assert_ne!(pending, key(8, true));
        assert_eq!(pending, key(7, true)); // no frame or allocation identity
    }

    #[test]
    fn shared_publication_distinguishes_classic_unavailable_and_visible() {
        let page = Arc::new(presentation::StashView::default());
        let classic = stash_publication_key(Some(&page), false, None);
        let unavailable = stash_publication_key(Some(&page), true, None);
        let bank = presentation::SharedBank { generation: 1, ..Default::default() };
        assert_eq!(classic, stash_publication_key(Some(&page), false, None));
        assert_ne!(classic, stash_publication_key(None, false, None));
        assert_ne!(classic, unavailable);
        assert_ne!(unavailable, stash_publication_key(Some(&page), true, Some(&bank)));
    }

    #[test]
    fn chronicle_publication_tracks_rewards_and_pending_without_a_bank() {
        let mut view = presentation::ChronicleView { generation: 7, pending: false, progress: Default::default() };
        let initial = chronicle_publication_key(Some(&view));
        assert_ne!(initial, chronicle_publication_key(None));
        view.pending = true;
        assert_ne!(initial, chronicle_publication_key(Some(&view)));
        view.pending = false;
        for index in 0..3 {
            view.progress.enabled[index] = true;
            assert_ne!(initial, chronicle_publication_key(Some(&view)));
            view.progress.enabled[index] = false;
        }
        view.generation += 1;
        assert_ne!(initial, chronicle_publication_key(Some(&view)));
    }

    #[test]
    fn chronicle_reward_requires_negotiation_but_no_bank_or_town() {
        let action = Action::ChronicleReward {
            generation: 7, kind: d2r_ui::chronicle::model::Kind::Runeword, enabled: true,
        };
        assert!(!action.matches_bank_mode(false));
        assert!(action.matches_bank_mode(true));
        assert!(action.matches_stash(None, Some(false)));
        let bank = Action::SharedBank {
            opened: 2, generation: 7,
            action: d2_gs::stash::Action::Reward { state: 220, enabled: true },
        };
        assert!(!bank.matches_bank_mode(true));
        assert!(!bank.matches_bank_mode(false));
    }

    #[test]
    fn only_a_negotiated_95032_bank_extends_the_grid() {
        let caps = REQUIRED_CAPABILITIES | CAP_SHARED_STASH;
        assert_eq!(CAP_SHARED_STASH, 0x40);
        assert!(!shared_enabled(None));
        assert!(!shared_enabled(Some(Profile::new(93847, caps))));
        assert!(!shared_enabled(Some(Profile::new(95032, caps & !CAP_SHARED_STASH))));
        assert!(!shared_enabled(Some(Profile::new(95032, caps))));
        assert!(shared_enabled(Some(Profile::new(95032, d2_gs::d2r::STASH_CAPABILITIES))));
    }

    #[test]
    fn negotiated_bank_never_replays_classic_actions_after_recovery() {
        use d2r_ui::inventory::Location;
        use d2r_ui::stash_panel::{StashMove, StashPlace};
        let opened = 2;
        let bag = StashPlace::Inventory(Location::Bag { column: 1, row: 1 });
        let cell = StashPlace::Stash { column: 0, row: 0 };
        let request = StashMove { item_id: 7, from: bag, to: cell };
        for action in [
            Action::MoveStashItem { opened, request },
            Action::PlaceCursorInStash { opened, item_id: 7, column: 0, row: 0 },
            Action::DropCarriedItem { item_id: 7, from: cell, stash_opened: Some(opened) },
            Action::StashWithdraw { opened, amount: 1 },
            Action::StashDeposit { opened, amount: 1 },
        ] {
            assert!(action.matches_stash(Some(opened), Some(true)));
            assert!(action.matches_bank_mode(false));
            assert!(!action.matches_bank_mode(true), "{action:?}");
        }
        for action in [
            Action::CloseStash { opened },
            Action::DropCarriedItem { item_id: 7, from: bag, stash_opened: None },
            Action::DropGold { amount: 1 },
        ] {
            assert!(action.matches_bank_mode(false) && action.matches_bank_mode(true));
        }
    }

    #[test]
    fn negotiated_personal_transfer_still_requires_an_idle_generation() {
        let action = Action::SharedBank {
            opened: 2, generation: 9,
            action: d2_gs::stash::Action::Gold { tab: d2_gs::stash::Tab::Personal, amount: 1 },
        };
        assert!(!action.matches_bank_mode(false));
        assert!(action.matches_bank_mode(true));
        assert!(action.matches_stash(Some(2), Some(true)));
        let allowed = |state| shared_matches(2, 9, Some(2), Some(true), state, false);
        assert!(!allowed(None));
        assert!(!allowed(Some((9, true))));
        assert!(!allowed(Some((10, false))));
        assert!(allowed(Some((9, false))));
    }

    #[test]
    fn shared_click_needs_the_same_idle_open_generation_and_town() {
        let ready = Some((9, false));
        let allow = |open, town, state, busy| shared_matches(2, 9, open, town, state, busy);
        assert!(allow(Some(2), Some(true), ready, false));
        for open in [None, Some(3)] {
            assert!(!allow(open, Some(true), ready, false));
        }
        for town in [None, Some(false)] {
            assert!(!allow(Some(2), town, ready, false));
        }
        for state in [None, Some((10, false)), Some((9, true))] {
            assert!(!allow(Some(2), Some(true), state, false));
        }
        assert!(!allow(Some(2), Some(true), ready, true));
        assert!(competes_with_shared(Action::DropCursorItem { item_id: 1 }));
        assert!(competes_with_shared(Action::StashDeposit { opened: 2, amount: 1 }));
        assert!(!competes_with_shared(Action::CloseStash { opened: 2 }));
        assert!(!competes_with_shared(Action::Closed));
    }
}

/// Ally aim (Enchant / Holy Bolt on a rendered party member or owned pet).
mod friendly_aim;
mod warlock_guidance;
mod grim_ward_spot; // Grim Ward totem point (D2R_GRIM_WARD_SPOT=0 off)
#[cfg(all(test, d2r_world_host))]
pub(crate) use attached_network::headless;
#[cfg(d2r_world_host)]
pub(crate) use attached_network::{
    CheckedNetworkEvent, CheckedNetworkStartError, NetworkReceipt,
    AttachedNetwork, AttachedNetworkEvent, AttachedNetworkOutcome, AttachedNetworkPhase,
};

/// D2GS omits stat 14 (`STAT_GOLD`) and stat 15 (`STAT_GOLDBANK`) when 0.
/// Once confirmed character attributes have arrived (`STAT_LEVEL` = 12 present), treat absent gold stats as `Some(0)`
/// so Inventory and Stash show `"0"` instead of blank. `D2R_ZERO_GOLD_DISPLAY=0` restores blank when omitted.
pub(crate) fn zero_gold_display_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_ZERO_GOLD_DISPLAY").map_or(true, |v| v.trim() != "0"))
}

/// Do not drop `LeftGeneric` / `RightGeneric` unit-bound clicks when
/// `hold.level` is `None` (generic holds are level-agnostic) or when a charged skill is active.
/// `D2R_LEFT_UNIT_CLICK_FIX=0` restores the previous check.
pub(crate) fn left_unit_click_fix_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_LEFT_UNIT_CLICK_FIX").map_or(true, |v| v.trim() != "0"))
}

pub(crate) fn confirmed_gold(attributes: &std::collections::BTreeMap<u16, u32>, stat: u16) -> Option<u32> {
    attributes.get(&stat).copied().or_else(|| {
        (zero_gold_display_on() && attributes.contains_key(&12)).then_some(0)
    })
}

/// Retry window (ms) for an unanswered `0x60` weapon swap request. The 1.14d server silently drops
/// `0x60` while the player is casting, attacking, or in hit recovery; `UiCommandGuard` keeps a
/// pending swap for 2000 ms, so retrying a queued or repeated request after this window avoids a
/// 2-second input lockout without double-toggling under normal RTT.
const WEAPON_SWAP_RETRY_MS: u64 = 350;

/// Queued weapon-set swap and in-flight timestamp for avoiding silent drops and 2-second lockouts.
#[derive(Clone, Copy, Debug, Default)]
struct WeaponSwapState {
    pending: Option<WeaponSet>,
    sent_at_ms: Option<u64>,
}

impl WeaponSwapState {
    fn is_queued(&self) -> bool {
        self.pending.is_some()
    }

    fn clear(&mut self) {
        self.pending = None;
        self.sent_at_ms = None;
    }

    fn sync_pending(&mut self, ui: &UiCommandGuard) {
        if ui.pending() != Some(UiCommand::SwapWeaponSets) {
            self.sent_at_ms = None;
        }
    }

    fn note_sent(&mut self, ui: &UiCommandGuard, now: u64) {
        self.sent_at_ms = (ui.pending() == Some(UiCommand::SwapWeaponSets)).then_some(now);
    }

    fn target(set: WeaponSet) -> ActiveWeaponSet {
        match set {
            WeaponSet::One => ActiveWeaponSet::First,
            WeaponSet::Two => ActiveWeaponSet::Second,
        }
    }

    fn request(
        &mut self,
        ui: &mut UiCommandGuard,
        set: WeaponSet,
        item_or_belt_busy: bool,
        now: u64,
    ) -> Result<Option<UiCommand>, d2_gs::ui_commands::Refusal> {
        self.sync_pending(ui);
        if item_or_belt_busy {
            self.pending = Some(set);
            return Ok(None);
        }
        if ui.pending() == Some(UiCommand::SwapWeaponSets) {
            if self.sent_at_ms.is_some_and(|sent| now.saturating_sub(sent) >= WEAPON_SWAP_RETRY_MS) {
                ui.cancel();
                self.sent_at_ms = None;
            } else {
                self.pending = Some(set);
                return Ok(None);
            }
        } else if ui.pending().is_some() {
            self.pending = Some(set);
            return Ok(None);
        }
        self.pending = None;
        ui.set_item_transfer_pending(false);
        ui.swap_to(Self::target(set), now)
    }

    fn flush(
        &mut self,
        ui: &mut UiCommandGuard,
        item_or_belt_busy: bool,
        now: u64,
    ) -> Result<Option<UiCommand>, d2_gs::ui_commands::Refusal> {
        self.sync_pending(ui);
        if item_or_belt_busy {
            return Ok(None);
        }
        let Some(set) = self.pending else {
            return Ok(None);
        };
        if ui.pending() == Some(UiCommand::SwapWeaponSets) {
            if !self.sent_at_ms.is_some_and(|sent| now.saturating_sub(sent) >= WEAPON_SWAP_RETRY_MS) {
                return Ok(None);
            }
            ui.cancel();
            self.sent_at_ms = None;
        } else if ui.pending().is_some() {
            return Ok(None);
        }
        self.pending = None;
        ui.set_item_transfer_pending(false);
        ui.swap_to(Self::target(set), now)
    }
}

/// Safety bound (ms) for waiting on the paired `STAT_GOLD` (14) update after `STAT_GOLDBANK` (15)
/// confirms a personal stash gold transfer, so repeated deposits never open against half-updated balances.
const STASH_GOLD_PAIR_WAIT_MS: u64 = 250;

#[derive(Clone, Copy, Debug, Default)]
struct StashGoldPairState {
    carried_baseline: Option<u32>,
    awaiting_carried_until_ms: Option<u64>,
}

impl StashGoldPairState {
    fn on_started(&mut self, carried: Option<u32>) {
        self.carried_baseline = carried;
        self.awaiting_carried_until_ms = None;
    }

    fn on_carried_updated(&mut self, carried: u32) {
        if self.carried_baseline.is_some_and(|before| before != carried) {
            self.carried_baseline = None;
            self.awaiting_carried_until_ms = None;
        }
    }

    fn on_bank_confirmed(&mut self, now: u64) {
        if self.carried_baseline.is_some() {
            self.awaiting_carried_until_ms = Some(now.saturating_add(STASH_GOLD_PAIR_WAIT_MS));
        }
    }

    fn clear(&mut self) {
        self.carried_baseline = None;
        self.awaiting_carried_until_ms = None;
    }

    fn tick(&mut self, now: u64) {
        if self.awaiting_carried_until_ms.is_some_and(|until| now >= until) {
            self.clear();
        }
    }

    fn awaiting(&self, now: u64) -> bool {
        self.awaiting_carried_until_ms.is_some_and(|until| now < until)
    }
}

fn confirmed_gold_attributes(attributes: &std::collections::BTreeMap<u16, u32>) -> std::borrow::Cow<'_, std::collections::BTreeMap<u16, u32>> {
    if !zero_gold_display_on()
        || !attributes.contains_key(&12)
        || (attributes.contains_key(&14) && attributes.contains_key(&15))
    {
        return std::borrow::Cow::Borrowed(attributes);
    }
    let mut out = attributes.clone();
    out.entry(14).or_insert(0);
    out.entry(15).or_insert(0);
    std::borrow::Cow::Owned(out)
}

pub use d2r_client_core::play::open_assets; // crates/client-split: library side (play/startup.rs)

/// The installed item rules for the belt guard and the equip gate; None without game files (both stay local).
/// The installed generator's Act I Camp/Moor rooms for an act seed (the walk-out plan of the cast and move scripts).
#[cfg(d2r_world_host)]
/// stall (release gate `Roof` step): the approach tolerance of a roof box centre, and the reach a box's centre
/// must have on the client's route to be chosen (`crate::gate_approach::reachable_spot`).
const ROOF_TOL: u32 = 3;
/// stall (release gate `RoofWalk` step): how far from the asked depth spot (box centre + offset) the spot the
/// client's route reaches may lie.
const DEPTH_SPOT_TOL: u32 = 4;

/// stall (release gate logs): the route left of an approach line, when known.
fn route_note(route_left: Option<u32>) -> String {
    route_left.map_or(String::new(), |r| format!(", route left {r}"))
}

/// QuestReport and Shot describe the hero's area. At a town edge the nearby rooms can
/// span two levels, so use the confirmed hero position as AwaitLevel does by default.
fn script_area(world: &ClientWorld) -> (Option<u16>, Option<u8>) {
    let level = crate::casts::hero_level(world);
    (level, level.map(|l| crate::wire::automap_party::act_of_level(u32::from(l))))
}

/// A reassign message (0x15) of the own hero with flag bit 0: the level-change warp.
#[cfg_attr(not(feature = "world"), allow(dead_code))]
fn hero_level_warp(raw: &[u8], player: Option<u32>) -> bool {
    if raw.first() != Some(&0x15) {
        return false;
    }
    matches!(
        d2_gs::d2gs_messages::ServerMessage::decode(raw),
        Ok(d2_gs::d2gs_messages::ServerMessage::Reassign(r)) if r.unit_type == 0 && Some(r.unit_id) == player && r.reassign & 1 != 0
    )
}

fn act1_walk_plan(seed: u32, difficulty: usize) -> Vec<crate::cast_script::PlanRoom> {
    let root = std::env::var_os("D2R_CLIENT_WORLD_ROOT").map_or_else(|| std::path::PathBuf::from("."), std::path::PathBuf::from);
    d2r_render::world_host::client::connected_act1_room_rects(&root, seed, difficulty).unwrap_or_else(|e| {
        eprintln!("walk-out plan unavailable: {e}");
        Vec::new()
    })
}

fn load_item_rules() -> Option<ItemRules> {
    let files = d2r_assets::gamefiles::active()?;
    let rules = ItemRules::load(files);
    for note in rules.notes() {
        eprintln!("items: {note}");
    }
    Some(rules)
}

/// The installed skills.txt requirements (vigor-shock `crate::skill_requirements`); None: skill points stay local
/// and the skill tree is display only.
fn load_skill_requirements() -> Option<SkillRequirementsTable> {
    use d2r_assets::item_catalog::CatalogFiles;
    let Some(files) = d2r_assets::gamefiles::active() else {
        eprintln!("skills: no active game files, the skill tree stays display only");
        return None;
    };
    match SkillRequirementsTable::load(|rel| CatalogFiles::read(files, rel)) {
        Ok(table) => Some(table),
        Err(e) => {
            eprintln!("skills: no skill requirements ({e}); the skill tree stays display only");
            None
        }
    }
}

/// The server's backpack and cube grids (`inventory.txt`); an extended profile has no vanilla fallback.
fn load_inventory_grids(native: bool, data: d2_tables::DataProfile) -> io::Result<crate::live_items::InventoryGrids> {
    use crate::live_items::InventoryGrids;
    use d2r_assets::item_catalog::CatalogFiles;
    if !native {
        return Ok(InventoryGrids::VANILLA);
    }
    let loaded = d2r_assets::gamefiles::active()
        .ok_or_else(|| "no active game files".to_owned())
        .and_then(|files| InventoryGrids::load(|rel| CatalogFiles::read(files, rel)));
    match loaded {
        Ok(grids) => Ok(grids),
        Err(why) if data.is_extended() => Err(io::Error::new(io::ErrorKind::InvalidData, format!("inventory grids ({data}): {why}"))),
        Err(why) => {
            eprintln!("inventory: no inventory.txt grids ({why}); the vanilla 10 x 4 bag and 3 x 4 cube stay");
            Ok(InventoryGrids::VANILLA)
        }
    }
}

fn trace_combat_input(event: &WorldEvent, player: Option<u32>, now: u64) {
    use d2_gs::monsters::{MonsterPacket, modes_for_action};
    use d2_gs::skill_casts::CastPacket;
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if !*ON.get_or_init(|| std::env::var_os("D2R_INPUT_TRACE").is_some_and(|v| v == "1")) {
        return;
    }
    match event {
        WorldEvent::Cast(CastPacket::UnitHit { unit_type: 1, unit_id, life, hit_class, .. }) => {
            eprintln!("input: server {now} ms monster hit {unit_id} wire life {life} hit class {hit_class:#04x}");
        }
        WorldEvent::Monster(MonsterPacket::Action { id, action, .. })
            if modes_for_action(*action, false).any(|mode| matches!(mode, 0 | 12)) => {
            eprintln!("input: server {now} ms monster {} death mode action {action}", id.0);
        }
        WorldEvent::Cast(CastPacket::PlayerHit { unit_type: 0, unit_id, hit_class, .. }
            | CastPacket::ToTarget { unit_type: 0, unit_id, flags: hit_class, .. }) if Some(*unit_id) == player => {
            eprintln!("input: server {now} ms local player mode {hit_class:#04x}");
        }
        _ => {}
    }
}

/// Skills.txt `aurastate` -> states.txt rows for `crate::state_fx`; None, logged: the state
/// overlays run their own life. Off: `D2R_CLIENT_STATE_FX=0`.
fn load_state_skills() -> Option<crate::state_fx::StateSkills> {
    use d2r_assets::item_catalog::CatalogFiles;
    if !crate::state_fx::on() {
        eprintln!("states: off ({}=0)", crate::state_fx::ENV);
        return None;
    }
    let files = d2r_assets::gamefiles::active()?;
    crate::state_fx::StateSkills::load(|rel| CatalogFiles::read(files, rel))
        .inspect_err(|e| eprintln!("states: no state skills ({e}); the state overlays run their own life"))
        .ok()
}

/// Map installed levels.txt `Id` to `Waypoint`. If loading fails, log it and disable travel.
fn load_waypoint_levels() -> Option<WaypointLevels> {
    use d2_gs::area_state::LEVELS_TXT;
    let files = d2r_assets::gamefiles::active()?;
    match files.read(LEVELS_TXT).map_err(|e| e.to_string()).and_then(|bytes| WaypointLevels::parse(&bytes)) {
        Ok(levels) => Some(levels),
        Err(e) => {
            eprintln!("waypoints: no destination table ({e}); no travel is sent");
            None
        }
    }
}

fn panel_set(set: ActiveWeaponSet) -> WeaponSet {
    match set {
        ActiveWeaponSet::First => WeaponSet::One,
        ActiveWeaponSet::Second => WeaponSet::Two,
    }
}

/// Ensure newly created characters without a `0x94` skill list
/// always expose universal Attack (`0`), Throw (`2` when holding a throwable weapon), and item-granted skills
/// (e.g. starting Short Staff `+1 Fire Bolt`), and select default Left/Right hand skills via `0x3C` on
/// `LoadComplete` when the server left hands unselected. `D2R_NEW_CHAR_FIX=0` off.
pub(crate) fn new_char_fix_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_NEW_CHAR_FIX").map_or(true, |v| v.trim() != "0"))
}

fn has_throwable_equipped(world: &ClientWorld) -> bool {
    use crate::live_items::InstanceTail;
    use d2_items::items::ItemFlags;
    use d2r_assets::item_catalog::ItemTable;
    let Some(player) = world.player_id else { return false };
    // The catalog joins weapons.txt type to itemtypes.txt Throwable. Only slots 4/5 are active,
    // even after a switch (the outgoing weapons move to 11/12), and throwing stacks require qty > 0.
    movement::others::worn_items(&world.items, player).any(|(slot, item)| {
        if !matches!(slot, 4 | 5) || item.flags.is_some_and(|f| f.0 & ItemFlags::BROKEN != 0) {
            return false;
        }
        let InstanceTail::Decoded { tail, .. } = &item.tail else {
            return false;
        };
        if tail.durability.value().is_some_and(|d| d.current == Some(0))
            || !tail.quantity.value().is_some_and(|q| q > 0)
        {
            return false;
        }
        world.items.entry(item).is_some_and(|row| {
            row.table == ItemTable::Weapons
                && (row.services.throwable == Some(true) || row.is_type("thro"))
        })
    })
}

/// Each class's selectable `charstats.txt` `Skill 1..10` innates, keyed by the class's data-row index.
fn parse_charstats_innates(charstats_txt: &str, skills_txt: &str) -> std::collections::HashMap<u8, Vec<u16>> {
    fn table(text: &str) -> (Vec<String>, impl Iterator<Item = Vec<&str>>) {
        let mut lines = text.trim_start_matches('\u{feff}').lines();
        let header = lines.next().unwrap_or("").split('\t').map(|h| h.trim().to_ascii_lowercase()).collect();
        (header, lines.filter(|l| !l.trim().is_empty()).map(|l| l.split('\t').map(str::trim).collect()))
    }
    fn cell<'a>(header: &[String], row: &[&'a str], name: &str) -> &'a str {
        header.iter().position(|h| h == name).and_then(|i| row.get(i)).copied().unwrap_or("")
    }

    let (header, rows) = table(skills_txt);
    let mut by_name = std::collections::HashMap::new();
    for row in rows {
        let name = cell(&header, &row, "skill").to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let flag = |column| cell(&header, &row, column) == "1";
        let selectable = flag("ingame") && !flag("scroll") && (flag("leftskill") || flag("rightskill"));
        let id = cell(&header, &row, "*id").parse::<u16>().ok().filter(|_| selectable);
        by_name.entry(name).or_insert(id);
    }

    let (header, rows) = table(charstats_txt);
    rows.filter(|row| !cell(&header, row, "class").eq_ignore_ascii_case("Expansion"))
        .zip(0u8..)
        .map(|(row, class)| {
            let mut skills = Vec::new();
            for slot in 1..=10 {
                let name = cell(&header, &row, &format!("skill {slot}")).to_ascii_lowercase();
                if let Some(&Some(id)) = by_name.get(&name)
                    && !skills.contains(&id)
                {
                    skills.push(id);
                }
            }
            (class, skills)
        })
        .collect()
}

/// [`parse_charstats_innates`] of the installed tables, read once the game files are open.
fn installed_charstats_innates() -> Option<&'static std::collections::HashMap<u8, Vec<u16>>> {
    use d2r_assets::item_catalog::CatalogFiles;
    static INNATES: std::sync::OnceLock<Option<std::collections::HashMap<u8, Vec<u16>>>> = std::sync::OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    INNATES
        .get_or_init(|| {
            let read = |rel: &str| CatalogFiles::read(files, rel).map_err(|e| format!("{rel}: {e}"));
            read("data/global/excel/charstats.txt")
                .and_then(|charstats| Ok((charstats, read(crate::casts::SKILLS)?)))
                .map(|(charstats, skills)| {
                    parse_charstats_innates(&String::from_utf8_lossy(&charstats), &String::from_utf8_lossy(&skills))
                })
                .inspect_err(|e| eprintln!("skills: class innate skills unavailable: {e}"))
                .ok()
        })
        .as_ref()
}

/// Skills universally, class-innate or item-granted selectable even on a newbie join (`world.skills.new_character()` with no `0x94`).
fn base_and_item_skills(world: &ClientWorld) -> Vec<u16> {
    base_and_item_skills_with(world, installed_charstats_innates(), d2r_assets::skill_identity::retail)
}

fn base_and_item_skills_with(
    world: &ClientWorld, innates: Option<&std::collections::HashMap<u8, Vec<u16>>>, retail: impl Fn(u32) -> bool,
) -> Vec<u16> {
    if !new_char_fix_on() || !world.skills.list_received() {
        return Vec::new();
    }
    let mut out = vec![0u16]; // Universal Attack (0)
    if has_throwable_equipped(world) {
        out.push(2); // Universal Throw (2) when holding a throwing weapon
    }
    let owns_pet = || world.pets.entries().iter().any(|pet| Some(pet.owner) == world.player_id);
    for &id in world.hud.class.and_then(|class| innates?.get(&class)).into_iter().flatten() {
        let gated = match id {
            0 | 2 => true,
            3 => retail(3) && !owns_pet(), // Unsummon needs a pet.
            4 => retail(4),                // Left Hand Throw is an engine utility.
            _ => false,
        };
        if !gated && !out.contains(&id) {
            out.push(id);
        }
    }
    for (id, _) in crate::skill_ui_bonus::item_granted_skills(world) {
        if !out.contains(&id) {
            out.push(id);
        }
    }
    out
}

/// Follow the installed skill class even when another class has the oskill or charges.
fn warlock_skill(session: SkillSession, rules: Option<&SkillRequirementsTable>, skill: u16) -> bool {
    session.allows_class(Some(7)) && rules.and_then(|r| r.get(skill).ok()).is_some_and(|r| r.class == Some(7))
}

#[cfg(feature = "world")]
fn local_cast_skill_level(
    guard: &crate::casts::CastGuard,
    world: &ClientWorld,
    session: SkillSession,
    hand: d2_gs::skill_casts::CastHand,
    skill: u16,
) -> Option<u8> {
    if matches!(skill, 392 | 401) && !session.allows_class(Some(7)) {
        return None;
    }
    let (selected_skill, selected_source) = match hand {
        d2_gs::skill_casts::CastHand::Left => (world.hud.left_skill, world.hud.left_skill_source),
        d2_gs::skill_casts::CastHand::Right => (world.hud.right_skill, world.hud.right_skill_source),
    };
    if selected_skill == Some(skill)
        && let Some(owner) = selected_source
    {
        return world.player_id.and_then(|player| {
            charged_skills::active_charge_rank(&world.items, player, skill, owner)
        });
    }
    if matches!(skill, 392 | 401) {
        warlock_effect_level(guard, world, session, skill)
    } else {
        crate::casts::exact_level(&world.skills, skill)
    }
}

#[cfg(feature = "world")]
fn warlock_effect_level(guard: &crate::casts::CastGuard, world: &ClientWorld, session: SkillSession, skill: u16) -> Option<u8> {
    if !session.allows_class(Some(7)) {
        return None;
    }
    match world.skills.skill(skill) {
        None => guard.planned_level(skill),
        Some(state) if matches!(&state.bonus, Bonus::Unreported) => {
            guard.planned_level(skill).or_else(|| crate::casts::exact_level(&world.skills, skill))
        }
        Some(_) => crate::casts::exact_level(&world.skills, skill),
    }
}

/// Only a current 0x21 can veto an equipped grant. A zero hard rank in 0x94 or a stale
/// bonus still allows the item fallback. Stat 204 has its own source and rank.
fn own_grant_allowed(world: &ClientWorld, rules: Option<&SkillRequirementsTable>, session: SkillSession, skill: u16) -> bool {
    !world.skills.skill(skill).is_some_and(|s| s.effective() == Effective::Exact(0)) || !warlock_skill(session, rules, skill)
}

fn own_skill_selectable(
    world: &ClientWorld, rules: Option<&SkillRequirementsTable>, session: SkillSession, skill: u16, item_granted: impl FnOnce() -> bool,
) -> bool {
    world.skills.list_received()
        && (world.skills.skill(skill).is_some_and(selectable_now)
            || (own_grant_allowed(world, rules, session, skill)
                && (item_granted() || base_and_item_skills(world).contains(&skill))))
}

/// Whether a hand the saved-bindings restore already requested for the current owner keeps the
/// LoadComplete fallback off that hand (`D2R_RESTORE_SKIPS_FALLBACK=0`: the fallback also fires, as before).
pub(crate) fn restore_skips_fallback() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_RESTORE_SKIPS_FALLBACK").map_or(true, |v| v.trim() != "0"))
}

/// Run after the world has reduced LoadComplete. Only a local SkillSelected can confirm a requested hand.
/// `restoring` (left, right): the saved-bindings restore already requested that hand and its confirmation is
/// pending, so the default would overwrite the player's saved choice (items: an early skill list restored a
/// saved right Attack, then the fallback sent Fire Bolt and the hero joined with Fire Bolt).
fn request_missing_hands(
    world: &ClientWorld, casts: &crate::casts::CastGuard, rules: Option<&SkillRequirementsTable>, restoring: [bool; 2],
    mut send: impl FnMut(Command),
) {
    let session = SkillSession::current();
    if !session.allows_class(world.hud.class) {
        return;
    }
    if !new_char_fix_on() || world.player_id.is_none() || !world.skills.list_received() {
        return;
    }
    if world.hud.left_skill.is_none() && !restoring[0] && session.allows_hand(rules, 0, SkillSide::Left) {
        send(Command::SelectSkill { id: 0, hand: SkillHand::Left, source: u32::MAX });
    }
    if world.hud.right_skill.is_none() && !restoring[1] && session.allows_hand(rules, 0, SkillSide::Right) {
        // Prefer the first non-passive item grant, then Throw, then Attack.
        let allowed = |id| session.allows_hand(rules, id, SkillSide::Right) && own_grant_allowed(world, rules, session, id);
        // Class innates stay selectable but never replace the default hand.
        let right = crate::skill_ui_bonus::item_granted_skills(world)
            .into_iter()
            .map(|(id, _)| id)
            .find(|&id| id != 0 && id != 2 && !casts.is_passive(id) && allowed(id))
            .or_else(|| (base_and_item_skills(world).contains(&2) && allowed(2)).then_some(2))
            .unwrap_or(0);
        send(Command::SelectSkill { id: right, hand: SkillHand::Right, source: u32::MAX });
    }
}

/// The skill tree's view of the local skills: only the hard ranks the server named (an ambiguous or unpublished
/// rank stays unknown), unspent points and the nodes whose current requirements the local guard can verify.
///
/// Own ranks come from the skill list. Equipped charges are published separately under their item's GUID.
fn skills_view(world: &ClientWorld, rules: Option<&SkillRequirementsTable>) -> Option<presentation::SkillsView> {
    skills_view_for(world, rules, SkillSession::current())
}

fn skills_view_for(
    world: &ClientWorld, rules: Option<&SkillRequirementsTable>, session: SkillSession,
) -> Option<presentation::SkillsView> {
    let skills = &world.skills;
    if !skills.list_received() || !session.allows_class(world.hud.class) {
        return None;
    }
    let ranks = skills
        .skills()
        .filter_map(|(id, s)| match s.hard {
            HardRank::Known(rank) => Some((id, rank)),
            _ => None,
        })
        .collect();
    let mut selectable: Vec<_> = skills
        .skills()
        .filter(|(_, s)| selectable_now(s))
        .map(|(id, s)| presentation::SelectableSkill { id, quantity: s.quantity, source: None, charge_rank: None })
        .collect();
    if new_char_fix_on() {
        for id in base_and_item_skills(world) {
            if !selectable.iter().any(|s| s.id == id && s.source.is_none()) {
                selectable.push(presentation::SelectableSkill { id, quantity: None, source: None, charge_rank: None });
            }
        }
    }
    if let Some(player) = world.player_id {
        selectable.extend(charged_skills::available(&world.items, player).into_iter().map(|s| presentation::SelectableSkill {
            id: s.id,
            quantity: Some(s.remaining),
            source: Some(s.owner),
            charge_rank: Some(s.rank),
        }));
    }
    // Publish ALL item-granted o-skills (stat 97 `item_nonclassskill` for any
    // class, e.g. Enigma Teleport on Paladin, plus own-class stat 107 `item_singleskill`) even when absent from 0x94
    // or when their 0x21 bonus is stale/unreported.
    if std::env::var("D2R_ITEM_SKILL_SELECT").map_or(true, |v| v.trim() != "0") {
        let is_own = |skill: u16| {
            rules.and_then(|r| r.get(skill).ok()).is_some_and(|r| r.class.is_some() && r.class == world.hud.class)
        };
        if let Some(granted) = world.resistance.granted_oskills(&world.hud.attributes, &world.items, is_own) {
            for id in granted {
                if !selectable.iter().any(|s| s.id == id && s.source.is_none()) {
                    selectable.push(presentation::SelectableSkill { id, quantity: None, source: None, charge_rank: None });
                }
            }
        }
    }
    // Keep passive ranks in the tree. Only entries usable on some hand can reach selection.
    selectable.retain(|s| {
        (s.source.is_some() || own_grant_allowed(world, rules, session, s.id))
            && (session.allows_hand(rules, s.id, SkillSide::Right) || session.allows_hand(rules, s.id, SkillSide::Left))
    });
    // Filter the presentation only. The original slot stays in the world so it can
    // return after a new rank, recharge or weapon swap without another 0x7B.
    let hotkeys = world.hotkeys.slots().map(|slot| {
        slot.map(|h| presentation::SkillHotkey {
            skill: h.skill,
            side: match h.hand {
                SkillHand::Left => SkillSide::Left,
                SkillHand::Right => SkillSide::Right,
            },
            source: h.owner,
        }).filter(|h| {
            session.allows_hand(rules, h.skill, h.side) && match h.source {
                None => own_grant_allowed(world, rules, session, h.skill),
                Some(_) => !warlock_skill(session, rules, h.skill)
                    || selectable.iter().any(|s| s.id == h.skill && s.source == h.source),
            }
        })
    });
    let mut learnable = Vec::new();
    let cost_state = crate::skill_requirements::LiveCostState { skills, attributes: &world.hud.attributes };
    if let Some(rules) = rules {
        learnable.extend((0..rules.len()).map_while(|index| u16::try_from(index).ok()).filter(|&id| {
            rules.requirements(id, &cost_state).is_ok_and(|req| skills.can_request_skill_point(id, &req))
        }));
    }
    // The tooltip inputs (ranks, fire / lightning / cold mastery, level) and the granted ranks.
    let (desc_inputs, mut effective_ranks) = crate::skill_ui_feed::skills_view_inputs(world);
    if new_char_fix_on() {
        for (id, level) in crate::skill_ui_bonus::item_granted_skills(world) {
            if !effective_ranks.iter().any(|(existing, _)| *existing == id) {
                effective_ranks.push((id, level));
            }
        }
    }
    let skill_hover_inputs = presentation::skill_hover_damage::SkillHoverInputs::confirmed_with_ranks(
        skills,
        &effective_ranks,
        || world.resistance.elemental_skill_damage_percent(&world.hud.attributes, &world.items, world.hud.class),
    );
    Some(presentation::SkillsView {
        ranks, remaining: skills.skill_points(), requests: rules.is_some(), learnable, selectable, hotkeys, skill_hover_inputs,
        effective_ranks, desc_inputs,
    })
}

#[cfg(d2r_world_host)]
fn connected_loot_facts(
    world: &ClientWorld,
    ground_items: &[crate::ground_pick::GroundItemView],
    difficulty: usize,
) -> std::collections::BTreeMap<crate::ground_pick::GroundKey, crate::loot::Facts> {
    ground_items.iter().map(|g| {
        let mut facts = crate::loot::facts::resolve(&world.items, g);
        facts.size = g.size;
        facts.character_level = world.hud.attributes.get(&12).copied();
        facts.difficulty = Some(difficulty);
        (g.key, facts)
    }).collect()
}

/// Project both hand selections and picker rows from the same connected-world update.
fn connected_skills_snapshot(
    world: &ClientWorld,
    rules: Option<&SkillRequirementsTable>,
) -> (crate::world::PlayerHud, Option<presentation::SkillsView>) {
    (charged_skills::joined_hud(world), skills_view(world, rules))
}

#[cfg(test)]
pub(crate) fn starter_snapshot(world: &ClientWorld) -> (crate::world::PlayerHud, Option<presentation::SkillsView>) {
    connected_skills_snapshot(world, None)
}

#[cfg(feature = "world")]
fn retire_overlays_before_event(
    event: &WorldEvent,
    world: &ClientWorld,
    players: &movement::others::OthersTracker,
    mut queue: impl FnMut(crate::wire::unit_overlay_visual::OverlayCommand),
) {
    use crate::wire::unit_overlay_visual::{OverlayCommand, overlay_recipient};
    // Movement drops the old generation before the state store emits Clear.
    // Capture it now so a held overlay cannot be offered to the next scene.
    let mut retire = |unit| {
        if let Some(owner) = overlay_recipient(unit, world, |id| players.units.get(&id).map(|p| p.generation)) {
            queue(OverlayCommand::Retire(owner));
        }
    };
    match event {
        WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }) => retire((unit.unit_type, unit.id.0)),
        WorldEvent::Roster(d2_gs::party_roster::RosterPacket::Left { player }) if Some(*player) != world.player_id => {
            retire((0, *player));
        }
        WorldEvent::UnloadComplete | WorldEvent::ActLoaded { .. } => {
            for &id in players.units.keys() {
                retire((0, id));
            }
        }
        _ => {}
    }
}

#[cfg(all(test, feature = "world"))]
#[test]
fn peer_overlay_holds_retire_before_departure_and_act_reduction() {
    use crate::wire::unit_overlay_visual::{HeldSet, OverlayCommand, OverlayRecipient, StateHolds, state_commands};
    use d2_gs::d2gs::decode_world_typed;
    use d2_gs::d2gs_messages::{ServerMessage, s2c};

    d2r_assets::gamefiles::require();
    let assign = |unit_id, name: &[u8]| ServerMessage::CreatePlayer(s2c::CreatePlayer {
        unit_id, name: name.to_vec(), class_id: 1, x: 180, y: 200,
    }).encode();
    let act = [0x03, 1, 1, 0, 0, 0, 40, 0, 0, 0, 0, 0];
    let mut remaining = Vec::new();
    for boundary in [&[0x0a, 0, 2, 0, 0, 0][..], &[0x5c, 2, 0, 0, 0], &[0x05], &act] {
        let mut world = ClientWorld::new("Sage");
        let mut lane = movement::MovementLane::new(None, false, false);
        let mut wire = crate::wire::Wire::new();
        let mut order = StateHolds::default();
        let mut held = HeldSet::default();
        let mut receive = |bytes: &[u8]| {
            let (event, used) = decode_world_typed(bytes).unwrap().unwrap();
            assert_eq!(used, bytes.len());
            wire.before_world(&world, &event);
            let mut retired = Vec::new();
            retire_overlays_before_event(&event, &world, &lane.players, |command| {
                held.apply(&command);
                retired.push(command);
            });
            world.apply(&event);
            lane.observe(&event, world.position, world.player_id, 10);
            let _ = wire.play_step(&mut world, &event, bytes, 10, &lane);
            let cues = wire.take_state_overlays_with_chronicle(&world, lane.players.units.iter().map(|(&id, p)| (id, p.generation)), |_| 0);
            for cue in cues {
                let commands = state_commands(&cue, &world, |id| lane.players.units.get(&id).map(|u| u.generation));
                for command in order.admit(10, &cue, commands, None) {
                    held.apply(&command);
                }
            }
            (held.commands(), retired)
        };
        receive(&assign(1, b"Sage"));
        let peer = |id| assign(id, if id == 2 { b"West" } else { b"East" });
        let mut before = Vec::new();
        for id in [2, 3] {
            receive(&peer(id));
            assert!(receive(&peer(id)).1.is_empty(), "a duplicate assignment is not a removal");
            receive(&ServerMessage::UnitStat(s2c::UnitStat { unit_id: id, stat: 68, value: 100 }).encode());
            before = receive(&[0xa7, 0, id as u8, 0, 0, 0, 21]).0;
        }
        assert_eq!(before.len(), 2, "each peer received the installed stun hold");
        assert_eq!(receive(&[0x0a, 1, 2, 0, 0, 0]).0, before);
        assert_eq!(receive(&[0x1b, 0xff, 0]).0, before);
        let (after, retired) = receive(boundary);
        let target = |id| OverlayCommand::Retire(OverlayRecipient::OtherPlayer { id, generation: 2 });
        let correct = if matches!(boundary[0], 0x0a | 0x5c) {
            after == [before[1]] && retired == [target(2)]
        } else {
            after.is_empty() && retired == [target(2), target(3)]
        };
        if !correct {
            remaining.push((boundary[0], after.len(), retired));
        }
        if boundary[0] == 0x05 {
            let (after_load, _) = receive(&act);
            if !after_load.is_empty() {
                remaining.push((0x03, after_load.len(), Vec::new()));
            }
        }
    }
    assert!(remaining.is_empty(), "stale held overlays or wrong retirements: {remaining:?}");
}

/// Check after each reduction so a revive in the same batch cannot mask a death.
/// A repeated 0x59 or a saved corpse keeps the same skill owner. Removal and
/// roster departure also keep that owner in the HUD, but end the actor's actions.
fn retires_local_actions(
    event: &WorldEvent,
    world: &ClientWorld,
    previous_owner: Option<crate::world::SkillOwner>,
    before: movement::LifeState,
    after: movement::LifeState,
) -> bool {
    if previous_owner != world.hud.skill_owner || (before == movement::LifeState::Alive && after != before) {
        return true;
    }
    match event {
        WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }) => {
            unit.unit_type == 0 && Some(unit.id.0) == world.player_id
        }
        WorldEvent::Roster(d2_gs::party_roster::RosterPacket::Left { player }) => Some(*player) == world.player_id,
        WorldEvent::UnloadComplete | WorldEvent::Motion(d2_gs::movement::ServerMotion::Terminated) => true,
        _ => false,
    }
}

fn selection_owner_is_current(world: &ClientWorld, owner: Option<crate::world::SkillOwner>) -> bool {
    owner.is_some() && owner == world.hud.skill_owner
}

#[cfg(test)]
#[path = "play/connected_skill_picker_tests.rs"]
mod connected_skill_picker_tests;
#[cfg(test)]
#[path = "play/warlock_level_tests.rs"]
mod warlock_level_tests;
#[cfg(test)]
pub(crate) use connected_skill_picker_tests::StarterNetwork;
#[cfg(all(test, feature = "world"))]
mod sequence_cadence_tests {
    /// A held claw sequence (seqnum 16, no `SQ` record: 256) resends only after the server's last strike.
    #[test]
    fn claw_sequence_hold_repeats_after_the_server_strikes() {
        use d2r_render::attack::{AttackRates, ModeTables, note_local_attack_rate};
        let mut animdata = 2u32.to_le_bytes().to_vec();
        for name in ["AIA1HT1", "AIA1HT2"] {
            let mut rec = [0u8; 160];
            rec[..name.len()].copy_from_slice(name.as_bytes());
            rec[8..12].copy_from_slice(&13u32.to_le_bytes());
            rec[12..16].copy_from_slice(&384u32.to_le_bytes());
            animdata.extend(rec);
        }
        animdata.extend([0u8; 255 * 4]);
        let plrtype = "Name\tToken\nAmazon\tAM\nSorceress\tSO\nNecromancer\tNE\nPaladin\tPA\nBarbarian\tBA\nDruid\tDZ\nAssassin\tAI\n";
        let skills = "skill\t*Id\tanim\tseqtrans\tseqnum\tUseAttackRate\nClaws\t500\tSQ\tA1\t16\t1\nPlain\t501\tSQ\tA1\t16\t\n";
        let modes = ModeTables::parse(animdata, plrtype.as_bytes(), skills.as_bytes());
        note_local_attack_rate(Some(AttackRates::default()));
        let got = [("ht1", 9), ("ht2", 15)].map(|(family, last_strike)| {
            (super::mode_cycle_ms(&modes, 500, 6, family, None, None, false), last_strike * crate::casts::HELD_FRAME_MS)
        });
        assert_eq!(got.map(|g| g.0), [Some(17 * crate::casts::HELD_FRAME_MS), Some(22 * crate::casts::HELD_FRAME_MS)]);
        for (cycle, strike) in got {
            assert!(cycle.unwrap() > strike, "{cycle:?} <= {strike}");
        }
        // Raw 200 runs the sequence at 170, not 145; a slowed stat 69 lengthens one without UseAttackRate.
        let cycle = |skill, attack, other_anim| {
            note_local_attack_rate(Some(AttackRates { attack, other_anim }));
            super::mode_cycle_ms(&modes, skill, 6, "ht1", None, None, false).unwrap() / crate::casts::HELD_FRAME_MS
        };
        assert_eq!(cycle(500, 200, 100), 7);
        assert_eq!((cycle(501, 100, 100), cycle(501, 100, 50)), (11, 23));
        note_local_attack_rate(None);
    }
}

impl Network {
    /// Whether a held item grants `skill` (any stat 97 `item_nonclassskill`
    /// o-skill such as Enigma's Teleport on Paladin, or own-class stat 107 `item_singleskill`), regardless of whether
    /// `skill` was included in the initial `0x94` class skill list. `D2R_ITEM_SKILL_SELECT=0` off.
    fn item_granted_any(&self, skill: u16) -> bool {
        if std::env::var("D2R_ITEM_SKILL_SELECT").is_ok_and(|v| v.trim() == "0") {
            return false;
        }
        let own = self.skill_rules.as_ref().and_then(|r| r.get(skill).ok()).is_some_and(|r| r.class.is_some() && r.class == self.world.hud.class);
        self.world.resistance.item_grants_skill(&self.world.hud.attributes, &self.world.items, skill, own) == Some(true)
    }

    fn item_granted(&self, skill: u16, s: &SkillState) -> bool {
        s.hard == HardRank::Known(0) && self.item_granted_any(skill)
    }
}

/// Own grants available to both the initial and repeated cast guards.
fn hand_grants(
    world: &ClientWorld, rules: Option<&SkillRequirementsTable>, session: SkillSession,
    hands: [Option<u16>; 2], item_granted: impl Fn(u16) -> bool,
) -> Vec<u16> {
    let extra = base_and_item_skills(world);
    hands.into_iter().flatten()
        .filter(|&id| own_grant_allowed(world, rules, session, id) && (item_granted(id) || extra.contains(&id)))
        .collect()
}

impl Network {
    fn granted_hand_skills(&self) -> Vec<u16> {
        let hands = [self.world.hud.left_skill, self.world.hud.right_skill];
        hand_grants(&self.world, self.skill_rules.as_ref(), SkillSession::current(), hands, |id| self.item_granted_any(id))
    }

    /// `[left, right]` true when that hand currently selects an active
    /// equipped item's charged skill with remaining charges > 0.
    fn charged_hand_skills(&self) -> [bool; 2] {
        let Some(player) = self.world.player_id else { return [false; 2] };
        let check = |skill: Option<u16>, source: Option<u32>| -> bool {
            let (Some(id), Some(owner)) = (skill, source) else { return false };
            charged_skills::has_active_charge(&self.world.items, player, id, owner)
        };
        [
            check(self.world.hud.left_skill, self.world.hud.left_skill_source),
            check(self.world.hud.right_skill, self.world.hud.right_skill_source),
        ]
    }

    /// Live drawn hero position for `CastFacts::position` (falling back to the
    /// last confirmed server position when unavailable or when `D2R_CAST_LIVE_POS=0`).
    fn cast_position(&self, now: u64) -> Option<d2_gs::d2gs::Position> {
        if crate::casts::cast_live_pos_on()
            && let Some([x, y]) = self.movement.request_focus(now)
            && x.is_finite() && y.is_finite() && x >= 0.0 && y >= 0.0
        {
            return Some(d2_gs::d2gs::Position {
                x: x.round().clamp(0.0, f32::from(u16::MAX)) as u16,
                y: y.round().clamp(0.0, f32::from(u16::MAX)) as u16,
            });
        }
        self.world.position
    }

    /// True while either server `STATE_SKILLDELAY` (121) or the local
    /// `skills.txt` `delay`/`localdelay` timer is running.
    fn skill_delay_active(&self, now: u64) -> bool {
        let server = self.world.resistance.player_state(crate::casts::STATE_SKILLDELAY) == Some(true);
        // cast-guard 1212: before the server's 121 the local timer holds only within the confirm window.
        server
            || (crate::casts::skill_delay_on()
                && crate::server_delay::local_delay_holds(
                    now,
                    self.skill_delay_until,
                    self.skill_delay_confirm_by,
                    self.server_skill_delay_seen,
                    crate::server_delay::confirm_on(),
                ))
    }

    /// local delay timer of a written delayed cast; cast-guard 1212: from the 1.14d `delay`
    /// (`server_delay`), with the confirm window for the server's 121, on the press and the held paths alike.
    fn start_skill_delay(&mut self, skill: u16, sent_at: u64, fcr: Option<u32>) {
        if !crate::casts::skill_delay_on() {
            return;
        }
        let delay_ticks = self.casts.delay_ticks(skill);
        if delay_ticks == 0 {
            return;
        }
        let delay_ms = u64::from(delay_ticks) * crate::casts::HELD_FRAME_MS;
        self.skill_delay_until = sent_at.saturating_add(delay_ms);
        self.server_skill_delay_seen = false;
        // cast-guard 1212: the server's 121 must come within the cast's mode and the answer window.
        let family = active_weapon_family(&self.world.items, self.world.hud.class);
        let cycle = cast_cycle_ms(skill, self.world.hud.class, family, fcr, self.player_ias(), true);
        self.skill_delay_confirm_by = sent_at.saturating_add(crate::server_delay::confirm_window_ms(cycle));
    }

    /// Sync the local delay timer against server `STATE_SKILLDELAY` (121): when the server clears the state after we
    /// observed it active, clear the local timer immediately so server authority wins.
    fn sync_skill_delay_state(&mut self) {
        let server = self.world.resistance.player_state(crate::casts::STATE_SKILLDELAY) == Some(true);
        if server {
            self.server_skill_delay_seen = true;
        } else if self.server_skill_delay_seen {
            self.server_skill_delay_seen = false;
            self.skill_delay_until = 0;
        }
    }
}

/// An own skill the server accepts in a 0x3C select now (total level above 0): a known hard rank above 0, or a
/// current (not stale) reported bonus above 0.
fn selectable_now(s: &SkillState) -> bool {
    matches!(s.hard, HardRank::Known(rank) if rank > 0) || matches!(s.bonus, Bonus::Reported { value, may_be_stale: false } if value > 0)
}

/// An item of the local character (own 0x9C item or a 0x9D item of the local player unit).
fn is_local(item: &LiveItem, player: Option<u32>) -> bool {
    match item.holder {
        Holder::Own => true,
        Holder::Unit { unit_type: 0, unit_id } => player == Some(unit_id),
        _ => false,
    }
}

/// The equip gate for one item a plan puts on (see [`ItemRules::equip_check`]).
fn equip_check(rules: Option<&ItemRules>, items: &LiveItems, sockets_filled: &HashMap<u32, u8>, item_id: u32, stats: PlayerStats) -> Result<(), EquipRefusal> {
    let rules = rules.ok_or(EquipRefusal::NoTables)?;
    let item = items.get(item_id).ok_or(EquipRefusal::UnknownItem)?;
    let socketed: Vec<&LiveItem> = items.items().filter(|c| c.place == Place::Socket { parent: item_id }).collect();
    rules.equip_check(item, &socketed, sockets_filled.get(&item_id).copied(), stats)
}

/// What the equip gate needs for an item [`ItemRules::equip_check`] refuses for its
/// quality (magic, rare, crafted, set, unique): the tooltip's requirement rule
/// (`RequirementViews::check_quality_item`).
struct QualityGate<'a> {
    views: &'a crate::item_requirements::RequirementViews,
    prices: &'a crate::merchant_price_view::PriceWire,
    totals: crate::item_requirements::StatTotals,
    expansion: bool,
}

/// [`equip_check`], then the quality route for an item it refuses as `QualityRequirements`.
fn equip_gate(
    rules: Option<&ItemRules>, items: &LiveItems, sockets_filled: &HashMap<u32, u8>, item_id: u32, stats: PlayerStats,
    quality: &QualityGate<'_>,
) -> Result<(), EquipRefusal> {
    match equip_check(rules, items, sockets_filled, item_id, stats) {
        Err(EquipRefusal::QualityRequirements(_)) => {
            let (rules, item) = (rules.ok_or(EquipRefusal::NoTables)?, items.get(item_id).ok_or(EquipRefusal::UnknownItem)?);
            quality.views.check_quality_item(rules, items, item, stats, quality.totals, Some(quality.expansion), &|l| quality.prices.header(l))
        }
        other => other,
    }
}

/// Full-belt local pre-check for `0x63`, tighter silent-refusal timeout
/// (`1.2 s`), and allowing emergency belt potion drinking (`0x26`) while non-cursor inventory actions run.
/// `D2R_BELT_POLISH=0` restores the previous strict belt gate.
fn belt_polish_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_BELT_POLISH").map_or(true, |v| v.trim() != "0"))
}

/// Rollback switch for Horadric Cube & Belt edge-case polish
/// (`D2R_CUBE_BELT_POLISH=0` disables).
pub(crate) fn cube_belt_polish_on() -> bool {
    std::env::var("D2R_CUBE_BELT_POLISH").map_or(true, |v| v.trim() != "0")
}

/// Everyday connected Inventory/Belt/Scroll/Socket UX polish:
/// in-town TP scroll/tome refusal voice, already-identified target cancel, and strict Shift+Click belt column rules.
/// `D2R_ITEM_UX_POLISH=0` disables.
pub(crate) fn item_ux_polish_on() -> bool {
    std::env::var("D2R_ITEM_UX_POLISH").map_or(true, |v| v.trim() != "0")
}

fn holds_whirlwind(casts: &crate::casts::CastGuard, own_hand_skill: Option<u16>) -> bool {
    own_hand_skill.is_some_and(|s| casts.is_whirlwind(s))
}

fn charge_param1(casts: &crate::casts::CastGuard, skill: u16) -> i64 {
    casts.row(skill).or_else(|| crate::casts::active_skill_costs().and_then(|c| c.row(skill))).map_or(0, |r| r.param1)
}

fn is_retail_teleport(skill: u16) -> bool {
    is_retail_teleport_with(skill, d2r_assets::skill_identity::retail(u32::from(skill)))
}

fn is_retail_teleport_with(skill: u16, is_retail: bool) -> bool {
    skill == crate::casts::TELEPORT && is_retail
}

/// melee: an attack-rate skill's swing sound is gated for one classic frame only (`allow_cast_sound`).
/// Off (the whole-cycle gate): `D2R_SWING_SOUND_GATE=0`.
fn swing_sound_gate_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_SWING_SOUND_GATE").map_or(true, |v| v.trim() != "0"))
}

#[cfg(feature = "world")]
fn installed_mode_tables() -> Option<&'static d2r_render::attack::ModeTables> {
    use d2r_assets::item_catalog::CatalogFiles;
    use d2r_render::attack::ModeTables;
    static MODES: std::sync::OnceLock<ModeTables> = std::sync::OnceLock::new();
    if let Some(modes) = MODES.get() {
        return Some(modes);
    }
    let files = d2r_assets::gamefiles::active()?;
    let tables = ModeTables::read(|rel| CatalogFiles::read(files, rel)).ok()?;
    Some(MODES.get_or_init(|| tables))
}

/// Pre-warms binary-only gameplay tables (`ModeTables`, melee/bash approach, travel) once
/// game files are active. Safe and idempotent when called without active game files.
pub(crate) fn prewarm_bin_tables() {
    if d2r_assets::gamefiles::active().is_none()
        || !std::env::var("D2R_TABLE_PREWARM").map_or(true, |v| v.trim() != "0")
    {
        return;
    }
    #[cfg(feature = "world")]
    {
        let _ = installed_mode_tables();
    }
    bash_approach::prewarm();
    melee_approach::prewarm();
    crate::travel::prewarm();
}

/// Spawns a one-shot background thread to warm binary-only gameplay tables during join.
pub(crate) fn spawn_bin_table_prewarm() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    if d2r_assets::gamefiles::active().is_none()
        || !std::env::var("D2R_TABLE_PREWARM").map_or(true, |v| v.trim() != "0")
    {
        return;
    }
    STARTED.call_once(|| {
        let _ = crate::worker_stack::builder("bin-table-prewarm").spawn(prewarm_bin_tables);
    });
}

/// The network side of one game session (runs on the network thread).
#[cfg(feature = "world")]
fn cast_cycle_ms(skill: u16, class: Option<u8>, family: &str, fcr: Option<u32>, ias: Option<i32>, exact_end_tick: bool) -> Option<u64> {
    mode_cycle_ms(installed_mode_tables()?, skill, class?, family, fcr, ias, exact_end_tick)
}

#[cfg(feature = "world")]
fn mode_cycle_ms(modes: &d2r_render::attack::ModeTables, skill: u16, class: u8, family: &str, fcr: Option<u32>, ias: Option<i32>, exact_end_tick: bool) -> Option<u64> {
    let eff_family = if family.is_empty() {
        if class == 1 { d2r_render::weaponcast::weapon_class().token() } else { "hth" }
    } else {
        family
    };
    // melee (Root: A1 / IAS scaling): Attack resends on the classic attack cycle at the noted attack rate
    // (attackrate + diminished IAS - weapon speed, `cast_sounds::hero_anim_context_for_class`), the cycle the
    // presented A1 clip spans (`ModeTables::attack_timing`). Off: `D2R_ATTACK_SCALE=0`.
    // Root item 2: every skill whose `anim` uses the attack rate (A1, A2, TH, KK) resends on its own classic mode cycle
    // (`ModeTables::skill_attack_timing`; `D2R_ATTACK_SKILLS=0`: Attack only). SQ sequences run their rows at the
    // `SQ` record speed (else 256), `UseAttackRate` at the attack rate - 30, as the server does (`sequence_timing`;
    // `D2R_SEQ_SKILLS=0` off). SC casts keep the law below.
    if let Some(t) = modes.skill_attack_timing(class, u32::from(skill), eff_family) {
        return Some(u64::from(if exact_end_tick { t.cycle_ticks + 1 } else { t.cycle_ticks }) * crate::casts::HELD_FRAME_MS);
    }
    if let Some(ticks) = modes.action_cycle_ticks(class, u32::from(skill), eff_family, fcr, ias, exact_end_tick) {
        return Some(u64::from(ticks) * crate::casts::HELD_FRAME_MS);
    }
    None
}

#[cfg(feature = "world")]
fn pointer_hold_cycle_ms(kind: crate::casts::PointerHoldKind, class: Option<u8>, family: &str, fcr: Option<u32>, ias: Option<i32>) -> Option<u64> {
    use crate::casts::PointerHoldKind;
    if matches!(kind, PointerHoldKind::RightCharge | PointerHoldKind::LeftCharge) {
        return Some(160);
    }
    if matches!(
        kind,
        PointerHoldKind::RightFireBall { .. }
            | PointerHoldKind::RightFireBallGround
            | PointerHoldKind::LeftFireBall { .. }
    ) && fcr.is_none()
    {
        return None;
    }
    let exact = match kind {
        PointerHoldKind::RightTeleport => crate::casts::teleport_fcr_exact_on(),
        PointerHoldKind::RightGeneric { .. } | PointerHoldKind::LeftGeneric { .. } => {
            !crate::casts::all_caster_fcr_cadence_on()
        }
        _ => false,
    };
    cast_cycle_ms(kind.skill(), class, family, fcr, ias, exact).or_else(|| {
        // Non-spell attack/bow/throw skills whose anim row isn't found still hold cleanly at a safe cycle.
        matches!(kind, PointerHoldKind::RightGeneric { .. } | PointerHoldKind::LeftGeneric { .. })
            .then_some(crate::casts::HELD_FALLBACK_MS)
    })
}

#[cfg(not(feature = "world"))]
fn cast_cycle_ms(_skill: u16, _class: Option<u8>, _family: &str, _fcr: Option<u32>, _ias: Option<i32>, _exact_end_tick: bool) -> Option<u64> {
    None
}

#[cfg(not(feature = "world"))]
fn pointer_hold_cycle_ms(_kind: crate::casts::PointerHoldKind, _class: Option<u8>, _family: &str, _fcr: Option<u32>, _ias: Option<i32>) -> Option<u64> {
    None
}

/// Infer the equipped weapon's AnimData family token (`bow`, `xbw`,
/// `stf`, `1hs`, `2hs`, `1ht`, `2ht`, `hth`) from the local player's active equipped arm items.
/// melee (Root item 2): the send lock reads the COF weapon class the classic game animates (weapons.txt `wclass` /
/// `2handedwclass`, `1or2handed` with a shield, dual wield 1SS/1JS/1JT/1ST, Assassin HT1/HT2:
/// `cast_sounds::hero_anim_context_for_class`, the class the swing-sound gate already uses), not the coarse
/// item-type families below (every sword, axe and mace as 1hs). Off: `D2R_COF_FAMILY=0`.
fn cof_family_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_COF_FAMILY").map_or(true, |v| v.trim() != "0"))
}

/// The COF weapon classes the send lock and the timing tables know (lower case).
const COF_FAMILIES: [&str; 14] = ["hth", "1hs", "1ht", "2hs", "2ht", "stf", "bow", "xbw", "1ss", "1js", "1jt", "1st", "ht1", "ht2"];

fn active_weapon_family(items: &crate::live_items::LiveItems, class: Option<u8>) -> &'static str {
    use crate::live_items::Place;
    if cof_family_on() && crate::cast_sounds::HitClasses::installed().is_some() {
        let ctx = crate::cast_sounds::hero_anim_context_for_class(items, class, None, 0, 0);
        let wc = ctx.weapon_class_str().to_ascii_lowercase();
        // HTH (no weapon in either arm) falls through: the Sorceress avatar's drawn class stays the fallback below.
        if wc != "hth" && let Some(f) = COF_FAMILIES.iter().find(|f| **f == wc) {
            return *f;
        }
    }
    let mut best: Option<&'static str> = None;
    for item in items.items() {
        if !items.is_local(item) {
            continue;
        }
        if !matches!(item.place, Place::Equipped(4) | Place::Equipped(5)) {
            continue;
        }
        let Some(entry) = items.entry(item) else { continue };
        if !entry.is_type("weap") {
            continue;
        }
        let fam = if entry.is_type("bow") || entry.is_type("abow") {
            "bow"
        } else if entry.is_type("xbow") {
            "xbw"
        } else if entry.is_type("staf") || entry.is_type("pole") {
            "stf"
        } else if entry.is_type("spea") || entry.is_type("aspe") {
            "2ht"
        } else if entry.is_type("jave") || entry.is_type("ajav") || entry.is_type("knif") || entry.is_type("tkni") {
            "1ht"
        } else if entry.is_type("h2h") || entry.is_type("h2h2") {
            "ht1"
        } else {
            "1hs"
        };
        best = Some(fam);
        if matches!(item.place, Place::Equipped(4)) {
            break;
        }
    }
    if let Some(fam) = best {
        return fam;
    }
    #[cfg(feature = "world")]
    if class == Some(1) {
        return d2r_render::weaponcast::weapon_class().token();
    }
    let _ = class;
    "hth"
}

/// Whether a quest status update (0x5D) plays `cursor_questdone`: only with `D2R_CLIENT_QUEST_CHIME5D=1`
/// (`env`), after the join finished, at most once per 1.5 s.
fn quest_chime5d(env: Option<&str>, load_complete: bool, last_ms: Option<u64>, now: u64) -> bool {
    env == Some("1") && load_complete && last_ms.is_none_or(|prev| now.saturating_sub(prev) >= 1500)
}

#[cfg(test)]
#[test]
fn quest_status_update_is_silent_by_default() {
    // A new quest (Akara's Den speech) or the Den counter on entering the Den arrive as 0x5D after the join.
    assert!(!quest_chime5d(None, true, None, 10_000));
    assert!(!quest_chime5d(Some("0"), true, None, 10_000));
    assert!(quest_chime5d(Some("1"), true, None, 10_000));
    assert!(!quest_chime5d(Some("1"), false, None, 10_000));
    assert!(!quest_chime5d(Some("1"), true, Some(9_000), 10_000));
}

/// A confirmed quantity on a local bag tome. A reused GUID must not inherit the previous tome's count.
#[derive(Clone, Copy)]
struct TomeQuantity {
    id: u32,
    spawn: u32,
    scroll: &'static str,
    quantity: u16,
}

impl TomeQuantity {
    fn read(items: &LiveItems, item: &LiveItem) -> Option<Self> {
        let scroll = match item.code.as_ref()?.as_str() {
            "tbk" => "tsc",
            "ibk" => "isc",
            _ => return None,
        };
        if !matches!(item.place, Place::Bag { .. }) || !items.is_local(item) {
            return None;
        }
        let crate::live_items::InstanceTail::Decoded { tail, .. } = &item.tail else { return None };
        Some(Self { id: item.id, spawn: item.spawn, scroll, quantity: tail.quantity.value()? })
    }
}

struct MerchantGold {
    command: TradeCommand,
    code: Option<d2r_assets::item_catalog::ItemCode>,
    shown: Option<u32>,
    before: Option<u32>,
    bank: Option<u32>,
    tomes: Vec<TomeQuantity>,
}

impl MerchantGold {
    /// A scroll refill sends the absolute quantity (0x3E) before the type-5 Bought reply names the
    /// tome (0x2A). ClientWorld has applied the update by then. Never infer units from the debit:
    /// belt buys can have multiple replies, and a store stack's shown price need not be per unit.
    fn refill_units(&self, result: &TradeResult, after: Option<TomeQuantity>) -> Option<u16> {
        let after = after?;
        if result.transaction_type != 5 || result.result != RESULT_BOUGHT || result.unit_guid != after.id
            || self.code.as_ref()?.as_str() != after.scroll
        {
            return None;
        }
        let before = self.tomes.iter().find(|t| t.id == after.id && t.spawn == after.spawn && t.scroll == after.scroll)?;
        after.quantity.checked_sub(before.quantity).filter(|&n| n > 0)
    }

    fn movement(&self, result: &TradeResult, tome: Option<TomeQuantity>) -> (Option<i64>, &'static str) {
        let Some(before) = self.before.map(i64::from) else { return (None, "gold unknown") };
        let sale = matches!(self.command, TradeCommand::Sell { .. });
        let debit = before - i64::from(result.gold);
        let moved = if sale { -debit } else { debit };
        let Some(shown) = self.shown else { return (Some(moved), "shown unknown") };
        let units = match self.command {
            TradeCommand::Buy { gamble: false, multibuy: true, .. } => {
                let Some(n) = self.refill_units(result, tome) else { return (Some(moved), "bulk cost unclassified") };
                n
            }
            _ => 1,
        };
        let expected = i64::from(shown) * i64::from(units);
        let verdict = if moved == expected {
            "match"
        } else if !sale && before < expected {
            "bank paid part"
        } else {
            "MISMATCH"
        };
        (Some(moved), verdict)
    }
}

#[cfg(test)]
mod merchant_charge_tests;

struct Network {
    fury_observer: Option<presentation::fury_observer::ConfirmedForm>,
    whirlwind: whirlwind_intake::Intake,
    session: Session,
    world: ClientWorld,
    inventory: InventoryActions,
    belt: BeltGuard,
    sounds: ItemSounds,
    monster_sounds: monster_sounds::MonsterSounds,
    andariel_death: andariel_death::AndarielDeath,
    boss_deaths: boss_deaths::BossDeaths,
    quest_setpieces: quest_setpieces::QuestSetpieces,
    cast_missile_sounds: cast_missile_sounds::CastMissileSounds,
    remote_whirlwind: remote_whirlwind::RemoteWhirlwind,
    hero_combat: impact_sounds::HeroCombatSounds,
    ui: UiCommandGuard,
    /// Installed item tables (belt facts, equip requirements); None: belt commands and equips stay local.
    rules: Option<ItemRules>,
    /// skills.txt requirements; None: skill points stay local.
    skill_rules: Option<SkillRequirementsTable>,
    /// Filled socket count of each item from its last complete item packet (the equip gate's socket check).
    sockets_filled: HashMap<u32, u8>,
    /// The hover requirement lines (`crate::item_requirements`), rebuilt per item revision and
    /// player values from `rules` (no second table read).
    requirement_views: crate::item_requirements::RequirementViews,
    started: Instant,
    /// The local player id the guards were given (only the confirmed local id, never another player's).
    player: Option<u32>,
    /// The stash as the server opened it (0x77 16) and its published views (module note).
    stash: StashSession,
    stash_views: StashViews,
    stash_open: crate::stash_pick::StashOpenConfirmation,
    /// ui: the Horadric Cube as the server opened it (0x77 21) and its published views (`crate::cube_view`).
    cube: CubeSession,
    cube_views: CubeViews,
    /// ui: the cube's close and Transmute buttons (client 0x4F 23 / 24; `crate::cube_actions::CubeButtons`).
    cube_buttons: CubeButtons,
    /// The pending stash withdraw or deposit (the close waits for nothing; module note).
    stash_guard: StashGuard,
    /// The server's stash grid (`stash_panel::server_grid` of the game mode) for the stash move planner.
    stash_grid: [u8; 2],
    /// The quest log state for `Snapshot::quests` (`crate::quest_view`, from `ClientWorld::quests` and the 0x28 record).
    quest_views: QuestViews,
    object_scroll_owner: crate::presentation::object_scroll::ObjectScrollOwner,
    /// ancients-party 1211: the Ancients' confirmed awakening ends a shown altar offer (`object_scroll` module note).
    altar_awakening: crate::presentation::object_scroll::AltarAwakening,
    /// altar-display 1211: the display-only altar text of another player's operation (`object_scroll` module note).
    altar_display: crate::presentation::object_scroll::AltarPartyDisplay,
    /// Set once `WorldEvent::LoadComplete` finishes initial join so live `0x5D` quest updates play `cursor_questdone`.
    load_complete: bool,
    /// Dedupe timestamp (ms) for `cursor_questdone` on multi-packet `0x5D` quest update bursts.
    last_quest_chime_ms: Option<u64>,
    /// The hero's area entry line of this game (`crate::area_voice`).
    area_voice: crate::area_voice::AreaVoice,
    /// Monotonic gate (ms) preventing cast-start/ranged/do sounds from firing again while the previous
    /// non-repeat cast animation cycle is still playing (prevents rapid hold/click sound loops on Ice Blast 45 etc.).
    cast_sound_gate_until_ms: u64,
    /// The player roster for `Snapshot::party` (`crate::party_feed`, from `ClientWorld::party`; player-companions HOOK).
    party_views: crate::party_feed::PartyViews,
    /// The consumers of the typed messages no older module reads (`crate::wire`), and the
    /// bytes of the current frame (`Session::next_world_frame`).
    wire: crate::wire::Wire,
    wire_frame: Vec<u8>,
    /// Last monster difficulty scaling requested for this session (`Auto` or `Custom(1..=8)`).
    difficulty_scaling: Option<crate::wire::chat_input::PlayersScaling>,
    /// The Party screen's 0x5E requests: roster gate, one at a time (`d2_gs::party_roster::PartyRequests`;
    /// player-companions HOOK).
    party_requests: d2_gs::party_roster::PartyRequests,
    party_loot_requests: d2_gs::party_roster::PartyLootRequests,
    /// The cached waypoint menu view for `Snapshot::waypoint` (`crate::waypoint_view`, from `ClientWorld::waypoints`).
    waypoint_views: WaypointViews,
    /// The pending waypoint travel; checks every 0x49 against `world.waypoints` (`d2_gs::waypoints`).
    waypoint_guard: WaypointGuard,
    waypoint_press: crate::stash_pick::WaypointPress,
    /// The original destination table (`load_waypoint_levels`).
    waypoint_levels: Option<WaypointLevels>,
    /// The open merchant store and its confirmed stock (`d2_gs::merchant`); read-only, no prices.
    merchant: MerchantStock,
    vendor_trade_owner: Option<(crate::monster_view::ActorKey, u32)>,
    merchant_views: MerchantViews,
    /// The town NPC menu (`d2_gs::npc_menu`): the original menu of the NPC the server started; its store
    /// rows open `merchant`.
    npc_menu: NpcMenuSession,
    npc_press: crate::world_pointer::NpcPress,
    npc_binding: crate::npc_pick::TownNpcMenu,
    npc_greeting: Option<crate::wire::greeting::WindowCue>,
    cain_identify_sent: Option<(crate::monster_view::ActorKey, u32)>,
    /// active 1.14d Gamble Refresh (`0x30 -> 0x13 -> 0x27 -> 0x2F + 0x38 Gamble`).
    gamble_refresh: Option<crate::monster_view::ActorKey>,
    npc_revive: crate::wire::npc_rows::revive_service::ReviveService,
    revive_requests: crate::wire::npc_rows::revive_request::ReviveRequests,
    npc_menu_views: NpcMenuViews,
    /// Incremented when a `C->S 0x30` close write
    /// defers or errors so the presenter restores the still-open server menu.
    npc_close_deferrals: u32,
    /// The town row message that follows the written close of its NPC (client 0x30): act travel and Akara's respec
    /// send client 0x38 action 0 only after it (`close_then_npc_action`).
    npc_after_close: Option<NpcAfterClose>,
    /// Merchant buy / sell / repair-all (`crate::merchant_trade`): eligibility before a send, the one waiting
    /// request, its 0x2A result.
    trade: TradeDesk,
    /// The identified town NPCs for `Snapshot::town_npcs` (`crate::npc_pick`: exact live registry instance, in town,
    /// a class of the client's NPC menu table).
    town_npcs: TownNpcViews,
    #[cfg(feature = "world")]
    sentries: crate::sentry_observer::SentryObserver,
    pointer: crate::world_pointer::PointerProducer,
    /// The open store as the vendor panel's view (`presentation::vendor_of`), one Arc per store Arc and gold bank.
    vendor_views: presentation::VendorViews,
    /// The installed tables of the classic price formula and the computed prices of the open store
    /// (`presentation::vendor_prices`: labelled computed, never a server quote, never written into a request).
    price_feed: d2r_ui::merchant_prices::PriceFeed,
    vendor_prices: presentation::vendor_prices::VendorPriceCache,
    /// Each sent buy with the confirmed carried gold and bank at its send, for the shown versus
    /// charged log of its answer (`trade_done`); the server owns the charge. classic-stacks: sales and Repair All
    /// too, with the shown value (buy cost, sell value, Repair All cost; None: not known).
    buy_gold_sent: Vec<MerchantGold>,
    /// The complete-header facts `LiveItem` does not keep (format, automatic affix, rare affix slots, monster row,
    /// scroll type), from every item packet (`crate::merchant_price_view`), for `vendor_prices`.
    price_wire: crate::merchant_price_view::PriceWire,
    /// The cast guard (skills.txt costs) and the presentation feed (`crate::casts`).
    casts: crate::casts::CastGuard,
    cast_feed: Option<crate::casts::CastFeed>,
    fire_bolt_hold: Option<crate::casts::ActiveFireBoltHold>,
    /// state-overlays 1211: the state cues' loops in classic order (`unit_overlay_visual::state_holds`).
    #[cfg(feature = "world")]
    state_holds: crate::wire::unit_overlay_visual::StateHolds,
    /// Cast-cycle lock in play milliseconds for the last Teleport (54) write,
    /// enforcing the exact FCR breakpoint on discrete clicks as well as continuous RMB hold (`D2R_TELEPORT_HOLD=0` off).
    teleport_lock_until: u64,
    /// Cast/attack animation breakpoint lock (play ms) for ALL non-repeat skills
    /// so rapid clicks cannot overlap cast animations/sounds before the server finishes the active cast.
    /// Queued weapon-set swap and in-flight retry tracking for `0x60` responsiveness.
    weapon_swap: WeaponSwapState,
    /// Tracks paired `STAT_GOLD` / `STAT_GOLDBANK` confirmation during personal stash gold transfers.
    stash_gold_pair: StashGoldPairState,
    /// An assign-all stat spend in progress: (attribute, unspent points before the last
    /// request, requests sent). The next 0x3A goes out once the previous one is confirmed (`tick_spend_all`).
    spend_all: Option<(d2_gs::ui_commands::SpendableStat, u32, u8)>,
    /// Queued bag-onto-item (`0x21`/`0x28`/`0x29`/`0x2A`) target cell waiting for its `0x19`
    /// pickup from normal Inventory to confirm onto the server cursor (`D2R_BAG_ONTO_ITEM`).
    pending_onto_item: Option<(u32, u8, u8)>,
    /// The last ground pickup the server refused for a full bag (`ground_pick::full_bag_server_on`).
    full_bag_refusal: crate::ground_pick::FullBagRefusal,
    cast_lock_until: u64,
    /// Local end time (play ms) of the active `skills.txt` `delay`/`localdelay`
    /// cooldown (cleared early if server clears `STATE_SKILLDELAY` 121 after asserting it).
    skill_delay_until: u64,
    server_skill_delay_seen: bool,
    /// cast-guard 1212: play ms by which the server's state 121 must confirm the last delayed cast
    /// (`server_delay::local_delay_holds`).
    skill_delay_confirm_by: u64,
    left_ground_hold: Option<crate::casts::LeftGroundGesture>,
    /// A held right button keeps a repeat skill of a mod going.
    pointer_channel: bool,
    /// The server's hydra units for the host's Hydra heads (`crate::hydra`).
    hydra: crate::hydra::HydraWatch,
    /// The unattended live cast run (`D2R_CLIENT_CAST_SCRIPT`), off unless set.
    script: Option<crate::cast_script::CastScript>,
    /// The unattended gold drop run (`D2R_CLIENT_GOLD_SCRIPT`), off unless set.
    gold: Option<crate::gold_script::GoldScript>,
    /// The unattended run-key run (`D2R_CLIENT_MOVE_SCRIPT=run`), off unless set.
    movement_script: Option<crate::move_script::MoveScript>,
    /// The held-LMB circle run (`crate::move_circle`), off unless set.
    circle: Option<crate::move_circle::CircleScript>,
    /// The unattended item-move run (`D2R_CLIENT_ITEM_SCRIPT=moves`), off unless set.
    item_script: Option<item_script::ItemScript>,
    /// Typed message kinds a cast script run has seen (one log line each).
    seen_messages: std::collections::HashSet<&'static str>,
    /// The unattended live portal run (`D2R_CLIENT_PORTAL_SCRIPT`), off unless set, and the
    /// Den warp target of the act seed it walks to (`crate::portal_script`).
    portal_script: Option<crate::portal_script::PortalScript>,
    portal_den: Option<(u32, Option<(u16, u16)>)>,
    /// party-trade: the two-client party, chat and player trade run (`D2R_DUO_SCRIPT`), off unless set.
    duo_script: Option<crate::duo_script::DuoScript>,
    /// Walk / run requests, position confirmations, keepalive, 0xB0 and the local death
    /// (`movement`).
    movement: movement::MovementLane,
    /// The queued interaction of a far unit press (`approach`).
    approach: approach::Approach,
    bash_approach: Option<bash_approach::Pending>,
    /// The queued melee skill at a unit (`melee_approach`).
    melee: melee_approach::MeleeApproach,
    /// The local player's skill states end their state overlays (`crate::state_fx`).
    states: Option<crate::state_fx::StateWatch>,
    /// `(realm, account)` scope and the `SkillOwner` for which
    /// per-character persisted hotkeys and active hand skills have already been restored.
    char_bindings_scope: (String, String),
    char_bindings_loaded_owner: Option<crate::world::SkillOwner>,
    /// The owner and the hands (left, right) the bindings restore requested ([`request_missing_hands`]).
    char_bindings_restore_hands: Option<(crate::world::SkillOwner, [bool; 2])>,
}

impl Network {
    /// Writes the lane's commands; a failed write is reported (the next read ends a dead
    /// socket with its error).
    fn send_moves(&mut self, commands: Vec<d2_gs::movement::MoveCommand>) {
        for command in commands {
            self.write_move(&command);
        }
    }

    fn write_move(&mut self, command: &d2_gs::movement::MoveCommand) -> bool {
        if let Some(m) = self.movement_script.as_mut() {
            m.sent(command); // The run-key run logs what the lane wrote
        }
        let result = match mod_packets_bridge::send_move_hooked(
            &mut self.session,
            self.world.player_id.unwrap_or(0),
            command,
        ) {
            Ok(true) => Ok(()),
            Ok(false) => return false,
            Err(e) => Err(e),
        };
        // c2s.6d.send-accounting: a ping counts only after its complete write.
        if matches!(command, d2_gs::movement::MoveCommand::Ping { .. }) {
            if result.is_ok() { self.movement.ping_written() } else { self.movement.ping_unwritten() }
        }
        if let Some(m) = self.movement_script.as_mut() {
            m.waypoint_write(command, result.is_ok());
        }
        if movement::settlement_trace_on() {
            use d2_gs::movement::MoveCommand;
            let target = match command {
                MoveCommand::Walk(p) | MoveCommand::Run(p) => Some([p.x, p.y]),
                _ => None,
            };
            eprintln!("settlement wire ms={} placement={} opcode={:#04x} ok={} target={target:?}",
                self.now_ms(), self.movement.placement_epoch, command.opcode(), result.is_ok());
        }
        match &result {
            Ok(()) if matches!(command, d2_gs::movement::MoveCommand::UpdatePlayerPos(_)
                | d2_gs::movement::MoveCommand::RequestReassign { .. }) => {
                eprintln!("move: wire {} ms C2S host sync {:#04x} {command:?}", self.now_ms(), command.opcode());
            }
            Ok(()) if movement::move_trace_on() => {
                eprintln!("move: wire {} ms C2S {:#04x} {command:?}", self.now_ms(), command.opcode());
            }
            Ok(()) => {}
            Err(e) => eprintln!("movement: could not send {command:?}: {e}"),
        }
        result.is_ok()
    }

    /// The lane's class, town, stamina and movement stats of this pass (`movement::locomotion`).
    fn movement_context(&mut self) {
        let w = &self.world;
        // Resolve Town vs Wilderness from the room directly under the hero
        // (`hero_in_town`) instead of `w.in_town() == Some(true)` which returned `false` inside Town
        // whenever revealed rooms spanned both Town and the adjacent Wilderness (e.g. Rogue Encampment exit).
        let in_town = crate::casts::hero_in_town(w);
        self.movement.set_context(w.hud.class, in_town);
        let totals = w.resistance.stat_totals(&w.hud.attributes, &w.items, w.hud.class);
        let stats = movement::locomotion::SpeedStats::of(&totals, &w.hud.attributes);
        self.movement.set_body(w.hud.stamina == Some(0), stats);
        // the other player units' worn item speeds (when the items or the units change)
        let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
        // With their state stat lists and weapon speed (their drawn speed and cast / attack rates)
        self.movement.set_other_item_speeds((w.items.revision(), w.resistance.others_revision()), &|id, class| {
            #[cfg(feature = "world")]
            {
                let [any, thrown] = w.resistance.unit_pierce(&w.items, id);
                d2r_render::classfx::double_throw::set_pierce(Some(id), any, thrown);
            }
            movement::others::unit_speed(&w.resistance, &w.items, id, class)
        }, now);
    }

    /// Where the server has the players, for the monsters' missiles in the air.
    #[cfg(feature = "world")]
    fn place_missile_targets(&self, now: u64) {
        if !d2r_render::map_particles::defenders::missiles_flying() {
            return;
        }
        self.sync_defender_players(now);
    }

    #[cfg(feature = "world")]
    fn sync_defender_players(&self, now: u64) {
        use d2r_render::map_particles::defenders::{self, PlayerAt};
        let Some(tiles) = d2r_render::world_host::generated::with_plan(|plan| plan.origin_tiles) else { return };
        let place = |id, at, alive| PlayerAt { id, ground_hd: d2r_render::object_pick::actors::act_to_plan_hd(crate::world_feed::ground_hd(at), tiles), alive };
        let hero = self.world.player_id.zip(self.movement.server_point(now)).map(|(id, at)| place(id, at, self.movement.life == movement::LifeState::Alive));
        let others = self.movement.players.units.values().filter(|u| u.corpse_of.is_none()).map(|u| place(u.id, u.path.unblended(now), u.life == movement::others::OtherLife::Alive));
        defenders::set_players(hero.into_iter().chain(others).collect());
    }

    /// state-overlays 1211: hand the state loops whose cast has ended to the draw slots.
    #[cfg(feature = "world")]
    fn queue_due_state_holds(&mut self, now_ms: u64) {
        for command in self.state_holds.due(now_ms) {
            eprintln!("clientwire: state loop after its cast at {now_ms} ms -> {command:?}");
            self.pointer.queue_unit_overlay(command);
        }
    }

    fn now_ms(&self) -> u64 {
        u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Writes the step's command, arms its sound, and reports how a request ended.
    fn handle(&mut self, mut step: Step) {
        loop {
            // The cue belongs to the command that just finished; it is played before the next one is armed.
            self.sounds.inventory_completed(step.cue, &self.world.items);
            if let Some(report) = step.report {
                if let Some(input) = crate::inventory_actions::belt_after_pickup(
                    report, self.world.player_id, self.inventory.cursor(), &self.world.items,
                ) {
                    self.belt_input(input, self.now_ms());
                }
                if let Some((item_id, column, row)) = self.pending_onto_item.take()
                    && matches!(report.ended, Ended::Done)
                    && self.world.items.cursor().is_some_and(|c| c.id == item_id)
                {
                    let now = self.now_ms();
                    match self.wire.cursor_onto_item(&self.world, item_id, column, row, now) {
                        Some(Ok(message)) => {
                            if let Err(e) = self.session.send_message(&message) {
                                eprintln!("clientwire: could not send {message:?} after bag pickup: {e}");
                            } else if let Some(s) = self.item_script.as_mut() {
                                s.sent_opcode(message.opcode());
                            }
                        }
                        Some(Err(why)) => {
                            eprintln!("clientwire: bag-onto-item {item_id} -> ({column},{row}) refused after pickup: {why:?}");
                        }
                        None => {}
                    }
                }
                // The item-move script judges its step from this report.
                if let Some(s) = self.item_script.as_mut() {
                    s.report(&report, self.world.items.cursor().map(|c| c.id));
                }
                if let (Ended::Done, crate::inventory_actions::Request::Use { item_id }) = (report.ended, report.request) {
                    self.sounds.stored_use_confirmed(item_id);
                }
                if let (Ended::Done, crate::inventory_actions::Request::PickUpGround { .. }) = (report.ended, report.request) {
                    self.full_bag_refusal.ended(); // Stored or equipped, no can't-carry line
                }
                if let Ended::Failed { stage, command, failure, cursor } = report.ended {
                    self.sounds.cancel();
                    eprintln!("inventory: {:?} failed at {stage:?} ({command:?}): {failure:?}; cursor {cursor:?}", report.request);
                    self.full_bag_refused(command, failure);
                }
            }
            let Some(command) = step.send else { return };
            match self.session.send_item(&command) {
                Ok(()) => {
                    self.inventory.bag_pickup_written(command);
                    if let d2_gs::item_commands::ItemCommand::PickUpFromGround { item, to_cursor: false } = command {
                        self.full_bag_refusal.sent(item.0); // Its event 23 may precede the refusal
                    }
                    self.inventory.bag_drop_written(command);
                    self.inventory.stash_click_written(command);
                    self.sounds.sent(&command, &self.world.items);
                    if let Some(s) = self.item_script.as_mut() {
                        s.sent(&command); // The item-move script's log of the commands sent
                    }
                    return;
                }
                Err(e) => {
                    eprintln!("inventory: could not send {command:?}: {e}");
                    self.sounds.cancel();
                    step = self.inventory.send_failed();
                }
            }
        }
    }

    fn send_ui(&mut self, command: UiCommand) {
        if let Err(e) = self.session.send_ui(&command) {
            eprintln!("ui: could not send {command:?}: {e}");
            self.ui.cancel();
        }
    }

    /// Continue an assign-all stat spend. After each confirmed 0x3A the next one spends the
    /// remaining points (at most 100 each); it stops when none remain, the offer is gone (another owner, panel
    /// state) or a request did not lower the unspent count (a silent refusal or a timeout).
    fn tick_spend_all(&mut self, now: u64) {
        let Some((stat, before, sent)) = self.spend_all else { return };
        if self.ui.pending().is_some() {
            return;
        }
        let offer = self.ui.stat_point_offers()[usize::from(stat.stat_id())];
        match offer {
            Some(o) if o.points() > 0 && o.points() < before && sent < 64 => {
                let n = d2_gs::ui_commands::PointCount::new(o.points().min(u32::from(d2_gs::ui_commands::PointCount::MAX)))
                    .unwrap_or(d2_gs::ui_commands::PointCount::ONE);
                match self.ui.spend_offered_stat_points(o, n, now) {
                    Ok(command) => {
                        self.send_ui(command);
                        self.spend_all = Some((stat, o.points(), sent + 1));
                    }
                    Err(why) => {
                        eprintln!("ui: assign all stopped: {why:?}");
                        self.spend_all = None;
                    }
                }
            }
            _ => {
                eprintln!("ui: assign all to {stat:?} done after {sent} request(s), {} point(s) left", offer.map_or(0, |o| o.points()));
                self.spend_all = None;
            }
        }
    }

    fn ui_done(done: Option<UiCompletion>) {
        if let Some(done) = done.filter(|d| d.outcome != UiOutcome::Confirmed) {
            eprintln!("ui: {:?} missing matching server confirmation ({:?})", done.command, done.outcome);
        }
    }

    fn stash_facts(&self) -> StashFacts {
        let mut facts = self.world.stash_facts(self.stash.is_open(), self.ui.trading());
        facts.gold = confirmed_gold(&self.world.hud.attributes, crate::stash_view::STAT_GOLD);
        facts.gold_bank = confirmed_gold(&self.world.hud.attributes, crate::stash_view::STAT_GOLDBANK);
        facts
    }

    fn stash_gold_transfer_pending(&self, now: u64) -> bool {
        matches!(
            self.stash_guard.pending(),
            Some(d2_gs::stash_commands::StashCommand::Withdraw { .. } | d2_gs::stash_commands::StashCommand::Deposit { .. })
        ) || self.stash_gold_pair.awaiting(now)
    }

    fn flush_pending_weapon_swap(&mut self, now: u64) {
        let busy = self.inventory.busy() || self.belt.busy();
        match self.weapon_swap.flush(&mut self.ui, busy, now) {
            Ok(Some(command)) => {
                self.send_ui(command);
                self.weapon_swap.note_sent(&self.ui, now);
            }
            Ok(None) => {}
            Err(why) => eprintln!("ui: deferred weapon swap not sent: {why:?}"),
        }
    }

    /// The interactions the client holds now (no NPC or stash click is written while one is held).
    fn held(&self) -> crate::world_pointer::HeldInteraction {
        let mut held = self.held_without_pending_init();
        held.menu |= self.npc_binding.init_pending();
        held
    }

    fn held_without_pending_init(&self) -> crate::world_pointer::HeldInteraction {
        crate::world_pointer::HeldInteraction { stash_open: self.stash.is_open(), store_open: self.merchant.npc().is_some(), menu: self.npc_menu.open().is_some() || self.npc_binding.close_pending(), trading: self.ui.trading() }
    }

    fn waypoint_done(done: Option<TravelCompletion>) {
        if let Some(done) = done.filter(|d| d.outcome != TravelOutcome::Arrived) {
            #[cfg(feature = "world")]
            crate::loadscreen::act_travel_cancel();
            eprintln!("waypoints: travel to level {} ended without arriving ({:?})", done.level, done.outcome);
        }
    }

    fn stash_done(&mut self, done: Option<StashCompletion>, now: u64) {
        if let Some(done) = done {
            if done.outcome == StashOutcome::Confirmed {
                // Stash gold deposit / withdraw plays authentic `item_gold` (`item_gold_hd`).
                // The guard also confirms the Bank's `Open` at 0x77 16; retail opens the
                // stash with no gold cue (the open plays `object_chest_small` only). `D2R_STASH_OPEN_NO_GOLD=0`
                // restores the gold cue on every confirmation.
                use d2_gs::stash_commands::StashCommand;
                let gold = matches!(done.command, StashCommand::Withdraw { .. } | StashCommand::Deposit { .. });
                if gold {
                    self.stash_gold_pair.on_bank_confirmed(now);
                }
                if gold || std::env::var_os("D2R_STASH_OPEN_NO_GOLD").is_some_and(|v| v == "0") {
                    self.sounds.play_resolved(crate::item_sounds::TRADE_SOLD_SOUND);
                }
            } else {
                self.stash_gold_pair.clear();
                eprintln!("stash: {:?} not answered by the server ({:?})", done.command, done.outcome);
            }
        }
    }

    /// Speak the hero's authentic class-specific refusal line when a local inventory/equip/stash/cube/ground
    /// action is rejected before sending (stopping any prior hero speech voice inside `ItemSounds::unit_event`).
    /// For a full bag, replay the drop with the label hidden until landing and play event 23
    /// (`<class>_cantcarry_1`) without screen text. The server may refuse silently. Check the
    /// confirmed bag and belt first to avoid holding a 0x16 until `CONFIRM_TIMEOUT_MS`.
    /// `D2R_FULL_BAG_RETAIL=0` disables the local refusal.
    fn refuse_full_bag_pickup(&mut self, action: &Action) -> bool {
        let Action::PickUpGroundItem { item_id, spawn, to_cursor: false } = *action else { return false };
        if !crate::ground_pick::full_bag_retail_on() || self.inventory.busy() {
            return false;
        }
        let key = crate::ground_pick::GroundKey { id: item_id, spawn };
        let Some(ground) = crate::ground_pick::ground_items(&self.world.items).into_iter().find(|g| g.key == key) else { return false };
        let belt_full = self.rules.as_ref().is_some_and(|rules| {
            let items = &self.world.items;
            let belt_item = items.items().find(|i| i.place == Place::Equipped(BELT_BODY_LOC) && is_local(i, self.player));
            rules.belt_boxes(belt_item).is_some_and(|n| n > 0 && usize::from(n) <= items.belt().len())
        });
        let bag = self.world.items.view();
        if !crate::ground_pick::bag_has_no_room(&ground, false, Some(&bag), belt_full) {
            return false;
        }
        if crate::ground_pick::full_bag_server_on() {
            // The server walks the hero there and refuses; `full_bag_refused` presents its answer.
            eprintln!("inventory: ground item {item_id} does not fit the bag: 0x16 sent, the server walks and judges");
            return false;
        }
        if self.world.items.replay_drop(item_id) {
            // The re-drop sounds like any drop with its clip (`item_flippy` + the landing sound).
            self.sounds.fresh_ground_drop(item_id, &self.world.items);
        }
        self.full_bag_speech();
        true
    }

    /// Write an Auto-Gold walk-over pickup (`Action::AutoGoldPickup`) beside the item
    /// sequencer. The 1.14d server takes a pile within distance 4 on a free line in the frame the 0x16 arrives (0x0A
    /// at once) and credits the gold only at the next status flush (up to 20 frames), and it keeps no per-player
    /// pickup lock; the sequencer's one-request wait for that flush left piles behind on a run. Gold never touches
    /// the cursor or a storage cell, so nothing here can collide with a sequenced request. The pile must still be
    /// the same gold spawn on the ground and in reach of the confirmed hero (a farther 0x16 makes the server walk
    /// the hero back to it). The cue comes from the window's picker (pile gone, gold risen).
    fn auto_gold_pickup(&mut self, item_id: u32, spawn: u32, now: u64) {
        let gold = self.world.items.get(item_id).and_then(|item| item.code.as_ref()).is_some_and(|code| code.as_str() == "gld");
        let command = match crate::inventory_actions::plan_ground_pickup(&self.world.items, item_id, spawn, false) {
            Ok(command) if gold => command,
            Ok(_) => return eprintln!("auto-gold: item {item_id} is not gold; nothing sent"),
            Err(why) => return eprintln!("auto-gold: pile {item_id} not sent: {why:?}"),
        };
        if !self.auto_gold_reach(item_id, now) {
            return eprintln!("auto-gold: pile {item_id} out of the confirmed hero's reach; nothing sent");
        }
        match self.session.send_item(&command) {
            Ok(()) => {
                self.sounds.walkover_gold_sent(item_id);
                eprintln!("auto-gold: wrote 0x16 for pile {item_id} beside the item sequencer");
            }
            Err(e) => eprintln!("auto-gold: could not send {command:?}: {e}"),
        }
    }

    /// The server refused a ground pickup (removal, then the item
    /// on the ground again: `Outcome::Refused`). Retail shows the item dropping again with its label hidden until it
    /// lands; the server's OnGround refresh is no fresh-drop action, so the drop is replayed here (clip, flippy and
    /// landing sound). The server's event 23 that follows is spoken as the full-bag line (`UnitSound`).
    fn full_bag_refused(&mut self, command: d2_gs::item_commands::ItemCommand, failure: crate::inventory_actions::Failure) {
        let d2_gs::item_commands::ItemCommand::PickUpFromGround { item, to_cursor: false } = command else { return };
        if failure != crate::inventory_actions::Failure::CantDoThat || !crate::ground_pick::full_bag_server_on() {
            self.full_bag_refusal.ended();
            return;
        }
        let now = self.now_ms();
        self.full_bag_refusal.refused(item.0, now);
        if self.world.items.replay_drop(item.0) {
            self.sounds.fresh_ground_drop(item.0, &self.world.items);
        }
        eprintln!("inventory: the server refused ground item {} (full bag): it drops again", item.0);
    }

    /// 0x77 09 (no room for us) speaks like the server's other event 23 (`full_bag_speech`); 0x0A plays the
    /// partner's can't-carry voice at its unit, only while the client knows that unit (the original's lookup).
    fn trade_no_room_voice(&mut self, cue: crate::wire::player_trade::NoRoomCue) {
        use crate::wire::player_trade::NoRoomCue;
        match cue {
            NoRoomCue::Local => self.full_bag_speech(),
            NoRoomCue::Partner(id) => {
                let Some(remote) = self.movement.players.units.get(&id) else { return };
                let (class, at) = (remote.class, [f32::from(remote.confirmed.x), f32::from(remote.confirmed.y)]);
                let listener = self.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]);
                self.sounds.remote_unit_event(0, id, 23, self.world.player_id, Some(class), Some(at), listener);
            }
        }
    }

    fn inventory_refusal_voice(&mut self, why: &crate::inventory_actions::Rejected) {
        let Some(me) = self.world.player_id else { return };
        let event = match why {
            Rejected::Equip { .. } => 20, // <class>_cantuseyet
            Rejected::NoFreeCell => 23,   // <class>_cantcarry_1 / assassin_cant_carry
            Rejected::Plan(_) | Rejected::Use(_) | Rejected::Stash(_) | Rejected::Ground(_) | Rejected::Cube(_) => 19, // <class>_impossible_1
            Rejected::Busy | Rejected::NoPosition | Rejected::Refused(_) | Rejected::Trade(_) => return,
        };
        self.sounds.unit_event(0, me, event, Some(me), self.world.hud.class);
    }

    /// ui (agreed with harro, who owns `refuse_full_bag_pickup`): the full-bag speech. The class voice
    /// picks "I am overburdened." or "I can't carry anymore." (sounds.txt group), the same line goes to the [Game]
    /// chat as "<name> says: <line>", and both wait 2 s after the last line ([`crate::hero_speech`]).
    fn full_bag_speech(&mut self) {
        use crate::hero_speech as speech;
        if !speech::on() {
            self.inventory_refusal_voice(&Rejected::NoFreeCell);
            return;
        }
        if !speech::full_bag_cooldown().lock().is_ok_and(|mut c| c.try_speak(std::time::Instant::now())) {
            eprintln!("hero speech: full bag line within {:?} of the last one: drop only", speech::SPEECH_COOLDOWN);
            return;
        }
        let Some(path) = self.sounds.refusal_voice(23, self.world.hud.class) else {
            eprintln!("hero speech: no carry voice started (class {:?}): no chat line", self.world.hud.class);
            return;
        };
        let key = speech::subtitle_key(&path);
        let format = crate::wire::strings::ClassicStrings::installed().key("DialogSpeakerFormatString");
        let line = key.and_then(|k| speech::vo_strings().key(k));
        match full_bag_chat_line(d2_mod::global_hooks(), format, &self.world.hud.character_name, key, line) {
            Some(text) => {
                eprintln!("hero speech: {path} -> {text:?}");
                let now = self.now_ms();
                self.wire.log.push_local_speech(text, speech::SPEECH_COLOR, now);
                self.wire.bump_for_notice();
            }
            None => eprintln!("hero speech: {path}: subtitle {key:?} or the speaker format is not installed, or a ui.subtitle hook dropped it: no chat line"),
        }
    }

    fn belt_done(&mut self, done: Option<BeltCompletion>) {
        // The item-move script judges its belt steps from the belt guard's completion.
        if let (Some(s), Some(d)) = (self.item_script.as_mut(), done.as_ref()) {
            s.belt_done(d, self.world.items.cursor().map(|c| c.id));
        }
        self.sounds.belt_done(done);
        if let Some(done) = done.filter(|d| d.outcome != Outcome::Confirmed) {
            eprintln!("belt: {:?} ended {:?}", done.command, done.outcome);
        }
    }

    fn player_stats(&self) -> PlayerStats {
        let attr = |id: u8| self.world.hud.attributes.get(&u16::from(id)).copied();
        PlayerStats { class: self.world.hud.class, level: attr(12), strength: attr(0), dexterity: attr(2) }
    }

    /// The strength / dexterity totals of the quality equip gate ([`QualityGate`]), the totals
    /// the runeword torso route reads.
    fn quality_totals(&self) -> crate::item_requirements::StatTotals {
        let world = &self.world;
        let totals = world.resistance.stat_totals(&world.hud.attributes, &world.items, world.hud.class);
        crate::item_requirements::StatTotals::for_player(&totals, world, SkillSession::current(), self.session.flags.expansion)
    }

    fn torso_runeword_requirements(&self, id: u32) -> Result<(), EquipRefusal> {
        let world = &self.world;
        let rules = self.rules.as_ref().ok_or(EquipRefusal::NoTables)?;
        let item = world.items.get(id).ok_or(EquipRefusal::UnknownItem)?;
        self.requirement_views.check_torso_runeword(rules, &world.items, item, self.player_stats(), self.quality_totals())
    }

    fn bag_to_belt(&mut self, birth: crate::inventory_actions::BagBirth, slot: u8, now: u64) {
        if self.ui.trading() || self.world.player_id != Some(birth.player) {
            return;
        }
        let Some(rules) = self.rules.as_ref() else { return };
        let items = &self.world.items;
        let belt_item = items.items().find(|i| i.place == Place::Equipped(BELT_BODY_LOC) && is_local(i, self.player));
        let facts = |g: ItemGuid| rules.belt_facts_of(items, g.0);
        let ctx = BeltContext {
            cursor: self.inventory.cursor(),
            boxes: rules.belt_boxes(belt_item),
            other_request_pending: self.inventory.busy() || self.ui.pending() == Some(UiCommand::SwapWeaponSets),
            facts: &facts,
        };
        if let Err(why) = self.belt.check_bag_destination(ItemGuid(birth.id), slot, &ctx) {
            eprintln!("belt: bag pickup for slot {slot} not sent: {why:?}");
            return;
        }
        match self.inventory.on_bag_to_belt(birth, slot, items, now) {
            Ok(step) => self.handle(step),
            Err(why) => eprintln!("belt: bag pickup for slot {slot} not sent: {why:?}"),
        }
    }

    fn belt_input(&mut self, input: BeltInput, now: u64) {
        if self.ui.trading() {
            eprintln!("belt: {input:?} not sent while a trade is open");
            return;
        }
        if matches!(input, BeltInput::Hotkey { shift: true, .. } | BeltInput::RightClick { shift: true, .. })
            && std::env::var("D2R_MERC_POTION_GUARD").map_or(true, |v| v.trim() != "0")
        {
            let hireling = crate::hireling_feed::view(&self.world, None);
            let monster_alive = hireling.as_ref().and_then(|h| {
                self.world
                    .monsters
                    .get(d2_gs::monsters::ServerUnitId(h.unit))
                    .map(|u| u.alive())
            });
            if !hireling_alive_for_potion(hireling.as_ref(), monster_alive) {
                eprintln!("belt: {input:?} ignored (no living hireling for Shift+belt feed)");
                return;
            }
        }
        let Some(rules) = self.rules.as_ref() else {
            eprintln!("belt: {input:?} not sent, no installed item tables");
            return;
        };
        let items: &LiveItems = &self.world.items;
        let player = self.player;
        let belt_item = items.items().find(|i| i.place == Place::Equipped(BELT_BODY_LOC) && is_local(i, player));
        // a stored item of the local player: 0x9C, or 0x9D with the local player as owner (`ItemRules::belt_facts_of`)
        let facts = |g: ItemGuid| rules.belt_facts_of(items, g.0);
        let fast_belt = belt_polish_on();
        let inventory_blocks = if fast_belt && matches!(input, BeltInput::Hotkey { .. } | BeltInput::RightClick { .. }) {
            self.inventory.busy_with_cursor()
        } else {
            self.inventory.busy()
        };
        let ctx = BeltContext {
            cursor: self.inventory.cursor(),
            boxes: rules.belt_boxes(belt_item),
            other_request_pending: inventory_blocks || self.ui.pending() == Some(UiCommand::SwapWeaponSets),
            facts: &facts,
        };
        match self.belt.request_polished(input, &ctx, now, fast_belt) {
            Ok(command) => {
                match self.session.send_belt(&command) {
                    Ok(()) => self.sounds.belt_sent(&command, &self.world.items), // code / quality read now
                    Err(e) => {
                        eprintln!("belt: could not send {command:?}: {e}");
                        self.belt.cancel();
                        self.sounds.cancel();
                    }
                }
            }
            Err(why) => eprintln!("belt: {input:?} not sent: {why:?}"),
        }
    }

    /// Finished merchant requests: the item sounds' transaction cue (each completion consumes only its own request's
    /// cue, item_sounds note), then logged. The item and gold changes arrive through their own packets and owners. A
    /// refusal of the current store open becomes the desk's notice (`TradeDesk::notice`, original wording); a reply
    /// whose store open has ended (`current: false`) changes no UI.
    fn trade_done(&mut self, done: Vec<crate::merchant_trade::TradeCompletion>) {
        self.sounds.trade_completed(&done);
        for done in done {
            let stale = if done.current { "" } else { " (store open ended; no notice)" };
            self.log_buy_charge(&done);
            match done.end {
                TradeEnd::Answered { outcome, .. } => eprintln!("merchant: {:?} -> {outcome:?}{stale}", done.command),
                TradeEnd::Unanswered => eprintln!("merchant: {:?} skipped by a later answer{stale}", done.command),
                // The classic client leaves the game at this deadline (0x69). This client ends the request.
                TradeEnd::TimedOut => eprintln!("merchant: {:?} got no answer{stale}", done.command),
            }
        }
    }

    /// A finished buy's shown price (the cost it wrote) against the carried gold the server took
    /// (gold at send time minus the 0x2A balance). This gives the full price only if carried gold
    /// covered the purchase, since the bank pays any shortfall.
    /// The same for Repair All (the shown computed cost against the gold taken) and sales (the
    /// shown sell value against the gold received).
    fn log_buy_charge(&mut self, done: &crate::merchant_trade::TradeCompletion) {
        let Some(at) = self.buy_gold_sent.iter().position(|sent| sent.command == done.command) else { return };
        let sent = self.buy_gold_sent.remove(at);
        let TradeEnd::Answered { outcome, result } = done.end else { return };
        let MerchantGold { shown, before, bank, .. } = sent;
        let code = sent.code.as_ref().map_or_else(|| "?".to_owned(), |c| format!("{c:?}"));
        let tome = if sent.tomes.is_empty() {
            None
        } else {
            self.world.items.get(result.unit_guid).and_then(|i| TomeQuantity::read(&self.world.items, i))
        };
        let (moved, verdict) = sent.movement(&result, tome);
        match done.command {
            TradeCommand::Buy { item, gamble, cost, .. } => {
                eprintln!(
                    "merchant gold: buy item {item} {code} gamble {gamble} shown {cost} -> {outcome:?}: carried {before:?} -> {} (bank {bank:?}), charged {moved:?} [{verdict}]",
                    result.gold
                );
            }
            TradeCommand::RepairAll { npc } => {
                eprintln!(
                    "merchant gold: repair all at {npc} shown {shown:?} -> {outcome:?}: carried {before:?} -> {} (bank {bank:?}), charged {moved:?} [{verdict}]",
                    result.gold
                );
            }
            TradeCommand::Sell { item, .. } => {
                eprintln!(
                    "merchant gold: sell item {item} {code} shown {shown:?} -> {outcome:?}: carried {before:?} -> {}, received {moved:?} [{verdict}]",
                    result.gold
                );
            }
            TradeCommand::Repair { .. } => {}
        }
    }

    /// The evidence lines of a Repair All step: every local stack's "Quantity: x of y" as the
    /// tooltip draws it (`ItemHover::quantity`) and the computed repair cursor line of each local item that has one.
    fn log_stacks_and_repairs(&mut self) {
        let view = self.world.items.view();
        let stacks: Vec<String> = view
            .items
            .iter()
            .filter_map(|v| match &v.hover.quantity {
                presentation::HoverField::Value(q) => {
                    let code = self.world.items.get(v.id).and_then(|i| i.code.clone()).map_or_else(|| "?".to_owned(), |c| format!("{c:?}"));
                    Some(format!("item {} {code} at {:?}: quantity {} of {} (final {})", v.id, v.location, q.current, q.max, q.max_final))
                }
                _ => None,
            })
            .collect();
        eprintln!("stacks: {}", if stacks.is_empty() { "none".to_owned() } else { stacks.join("; ") });
        let Some(merchant) = self.merchant_views.publish(&self.merchant, &mut self.world.items) else { return };
        let facts = self.vendor_price_facts(Some(&merchant), usize::from(self.session.flags.difficulty));
        let prices = self.vendor_prices.publish(&self.price_feed, Some(&merchant), &self.world.items, facts, &self.price_wire);
        let sells: Vec<(u32, Option<u32>)> = view.items.iter().map(|v| (v.id, prices.sell_price(v.id).map(|p| p.gold))).collect();
        eprintln!("repair prices: repair all {:?}; items {:?}; sale offers {sells:?}", prices.repair_all_price().map(|p| p.gold), prices.repair_tips());
    }

    /// Writes a checked merchant request and marks it waiting; the item sounds keep the traded item's code.
    /// The classic price inputs of the open store (`presentation::vendor_prices::StoreFacts`), each from its owner: the
    /// store NPC's monstats class, the difficulty, the player's level, the complete item_reducedprices total (including
    /// zero) and the quest record. The panel's price lines and the buy request read the same facts.
    fn vendor_price_facts(&self, merchant: Option<&crate::merchant_view::MerchantView>, difficulty: usize) -> presentation::vendor_prices::StoreFacts {
        presentation::vendor_prices::StoreFacts {
            player: self.world.player_id,
            npc_class: merchant
                .and_then(|m| self.world.monsters.get(d2_gs::monsters::ServerUnitId(m.npc)))
                .map(|u| u32::from(u.class.class.0)),
            difficulty,
            player_level: self.world.hud.attributes.get(&12).map(|&v| i64::from(v)),
            reduced_prices: self
                .world
                .resistance
                .vendor_discount(&self.world.hud.attributes, &self.world.items, self.world.hud.class)
                .map(i64::from),
            quest_record: self.world.quest_record.clone(),
        }
    }

    /// Compute the buy or gamble price for `item` in store session `opened` from installed tables and
    /// confirmed inputs. Use the displayed price for 0x32. The server checks gold and charges its own
    /// price. Missing inputs lead to `PriceUnknown`.
    /// The shown (computed) Repair All cost of the open store; None: not known.
    fn vendor_repair_all_price(&mut self) -> Option<u32> {
        let merchant = self.merchant_views.publish(&self.merchant, &mut self.world.items)?;
        let facts = self.vendor_price_facts(Some(&merchant), usize::from(self.session.flags.difficulty));
        let prices = self.vendor_prices.publish(&self.price_feed, Some(&merchant), &self.world.items, facts, &self.price_wire);
        prices.repair_all_price().map(|p| p.gold)
    }

    /// The sale offer of a local item as its bag tooltip shows it (the sale gold log).
    fn vendor_sell_price(&mut self, item: u32) -> Option<u32> {
        let merchant = self.merchant_views.publish(&self.merchant, &mut self.world.items)?;
        let facts = self.vendor_price_facts(Some(&merchant), usize::from(self.session.flags.difficulty));
        let prices = self.vendor_prices.publish(&self.price_feed, Some(&merchant), &self.world.items, facts, &self.price_wire);
        prices.sell_price(item).map(|p| p.gold)
    }

    fn vendor_store_price(&mut self, opened: u32, item: u32) -> Option<u32> {
        let merchant = self.merchant_views.publish(&self.merchant, &mut self.world.items)?;
        if merchant.opened != opened {
            return None;
        }
        let facts = self.vendor_price_facts(Some(&merchant), usize::from(self.session.flags.difficulty));
        let prices = self.vendor_prices.publish(&self.price_feed, Some(&merchant), &self.world.items, facts, &self.price_wire);
        prices.store_price(item).map(|p| p.gold)
    }

    fn send_trade(&mut self, command: d2_gs::merchant_trade::TradeCommand, now: u64) {
        match self.session.send_trade(&command) {
            Ok(()) => {
                if let TradeCommand::Buy { item, cost, gamble, multibuy, .. } = command {
                    let items = &self.world.items;
                    let code = items.get(item).and_then(|i| i.code.clone());
                    let tomes = if multibuy && !gamble && matches!(code.as_ref().map(|c| c.as_str()), Some("tsc" | "isc")) {
                        items.items().filter_map(|i| TomeQuantity::read(items, i)).collect()
                    } else {
                        Vec::new()
                    };
                    let attributes = &self.world.hud.attributes;
                    self.buy_gold_sent.push(MerchantGold {
                        command, code, shown: Some(cost),
                        before: confirmed_gold(attributes, 14), bank: confirmed_gold(attributes, 15), tomes,
                    });
                    if self.buy_gold_sent.len() > 16 {
                        self.buy_gold_sent.remove(0);
                    }
                }
                self.trade.sent_with(command, self.merchant.opens(), now, crate::merchant_trade::vendor_fast_confirm_on());
                self.sounds.trade_request(command, self.merchant.opens(), &self.world.items);
            }
            Err(e) => {
                self.trade.note_uncertain_merchant_write(command);
                eprintln!("merchant: could not send {command:?}: {e}");
            }
        }
    }

    fn send_recoverable_trade(&mut self, command: d2_gs::merchant_trade::TradeCommand, now: u64) -> io::Result<()> {
        let opened = self.merchant.opens();
        // The shown value of a sale or Repair All for the gold log of its answer.
        let shown = match command {
            TradeCommand::Sell { item, .. } => Some(self.vendor_sell_price(item)), // the offer the bag tooltip shows (the wire's shown_value stays None)
            TradeCommand::RepairAll { .. } => Some(self.vendor_repair_all_price()),
            _ => None,
        };
        let code = match command {
            TradeCommand::Sell { item, .. } => self.world.items.get(item).and_then(|i| i.code.clone()),
            _ => None,
        };
        let gold = (confirmed_gold(&self.world.hud.attributes, 14), confirmed_gold(&self.world.hud.attributes, 15));
        if self.session.send_recoverable_trade(&command)? {
            if let Some(shown) = shown {
                self.buy_gold_sent.push(MerchantGold { command, code, shown, before: gold.0, bank: gold.1, tomes: Vec::new() });
                if self.buy_gold_sent.len() > 16 {
                    self.buy_gold_sent.remove(0);
                }
            }
            self.trade.sent_with(command, opened, now, crate::merchant_trade::vendor_fast_confirm_on());
            self.sounds.trade_request(command, opened, &self.world.items);
        } else {
            eprintln!("merchant: wrote no bytes: {command:?}");
        }
        Ok(())
    }

    fn send_wire_command_message(&mut self, message: &d2_gs::d2gs_messages::ClientMessage) -> io::Result<()> {
        let sent = mod_packets_bridge::send_c2s_message_hooked(
            &mut self.session,
            self.world.player_id.unwrap_or(0),
            message,
        )?;
        if sent {
            self.trade.note_npc_service_write(message);
            self.wire.on_hire_message_written(message);
        }
        Ok(())
    }

    fn current_vendor_trade_actor(&self) -> Option<crate::monster_view::ActorKey> {
        let (actor, opened) = self.vendor_trade_owner?;
        // The gamble store accepts sales too (`crate::merchant_trade` note, cursor sale)
        (self.merchant.npc() == Some(actor.id.0)
            && matches!(self.merchant.mode(), Some(d2_gs::merchant::StoreMode::Trade | d2_gs::merchant::StoreMode::Gamble))
            && self.merchant.opens() == opened
            && self.npc_binding.confirmed_interaction(&self.world) == Some(actor)).then_some(actor)
    }

    fn require_vendor_trade_offer(&self, actor: crate::monster_view::ActorKey, opened: u32) -> Result<(), crate::merchant_trade::TradeRefused> {
        use crate::merchant_trade::{TradeRefused, require_store_open};

        require_store_open(&self.merchant, opened)?;
        if self.current_vendor_trade_actor() != Some(actor) {
            return Err(TradeRefused::StaleStoreOpen);
        }
        Ok(())
    }

    fn prepare_vendor_sale(
        &mut self,
        actor: crate::monster_view::ActorKey,
        opened: u32,
        item: u32,
        spawn: u32,
        from: presentation::Location,
    ) -> Result<d2_gs::merchant_trade::TradeCommand, crate::merchant_trade::TradeRefused> {
        use crate::merchant_trade::TradeRefused;

        self.require_vendor_trade_offer(actor, opened)?;
        if !self.world.items.get(item).is_some_and(|item| item.spawn == spawn) {
            return Err(TradeRefused::NotOwnAt);
        }
        let facts = TradeFacts {
            stock: &self.merchant,
            items: &self.world.items,
            gold: confirmed_gold(&self.world.hud.attributes, 14),
            bank: confirmed_gold(&self.world.hud.attributes, 15),
        };
        self.trade.request_sell(actor.id.0, opened, item, from, &facts)
    }

    /// The sale of the confirmed server cursor item dropped on the store or gamble panel.
    fn prepare_vendor_cursor_sale(
        &mut self,
        actor: crate::monster_view::ActorKey,
        opened: u32,
        item: u32,
        spawn: u32,
    ) -> Result<d2_gs::merchant_trade::TradeCommand, crate::merchant_trade::TradeRefused> {
        use crate::merchant_trade::TradeRefused;

        self.require_vendor_trade_offer(actor, opened)?;
        if !self.world.items.cursor().is_some_and(|live| live.id == item && live.spawn == spawn) {
            return Err(TradeRefused::NotOnCursor);
        }
        let facts = TradeFacts {
            stock: &self.merchant,
            items: &self.world.items,
            gold: confirmed_gold(&self.world.hud.attributes, 14),
            bank: confirmed_gold(&self.world.hud.attributes, 15),
        };
        let request = self.trade.request_sell_cursor(actor.id.0, opened, item, &facts);
        eprintln!("merchant: drop sale of cursor item {item} at {} ({:?}, gold {:?}): {request:?}",
            actor.id.0, self.merchant.mode(), facts.gold);
        request
    }

    fn identify_all_at_cain(&mut self, npc: u32, opened: u32) -> io::Result<()> {
        use d2_gs::d2gs_messages::{ClientMessage, c2s};
        use d2_gs::npc_menu::MenuEntry;

        let Some(actor) = self.npc_binding.confirmed_key(&self.world, &self.npc_menu).filter(|actor| actor.id.0 == npc) else {
            return Ok(());
        };
        let owner = (actor, opened);
        if self.npc_menu.opens() != opened || self.cain_identify_sent == Some(owner)
            || self.wire.npc_rows.hide || self.npc_menu.talk_open().is_some() || self.merchant.is_open()
            || (crate::wire::npc_rows::cain_identify_visibility_on()
                && !crate::wire::npc_rows::has_unidentified_for_cain(&self.world.items))
            || !self.npc_menu.open().is_some_and(|menu| {
                crate::wire::npc_rows::offers_identify(menu.class) && menu.entries.contains(&MenuEntry::IdentifyItems)
            })
        {
            return Ok(());
        }

        let request = c2s::CainIdentify { npc_id: actor.id.0 };
        if self.session.send_cain_identify(request.clone())? {
            self.cain_identify_sent = Some(owner);
            self.trade.note_npc_service_write(&ClientMessage::CainIdentify(request));
            self.sounds.play_cain_identify();
        } else {
            eprintln!("npc menu: Identify Items at {npc} wrote no bytes");
        }
        Ok(())
    }

    fn flush_npc_init(&mut self) -> io::Result<bool> {
        let held = self.held_without_pending_init();
        let session = &mut self.session;
        let Some(npc) = self.npc_binding.flush_init(&mut self.world, &mut self.npc_menu, held, |npc| session.send_npc_init(npc))? else {
            return Ok(false);
        };
        self.wire.accept_window_npc(&self.world, npc);
        self.wire.request_hire_offers(&self.world, &self.npc_menu);
        self.stop_npc_greeting();
        self.sounds.npc_talk_stop_any();
        self.npc_greeting = self.npc_binding.confirmed_key(&self.world, &self.npc_menu)
            .map(|actor| crate::wire::greeting::WindowCue::new(actor, self.npc_menu.opens()));
        Ok(true)
    }

    fn send_wire_outgoing(&mut self) {
        for message in self.wire.take_outgoing() {
            match mod_packets_bridge::send_c2s_message_hooked(
                &mut self.session,
                self.world.player_id.unwrap_or(0),
                &message,
            ) {
                Ok(true) => self.wire.on_hire_message_written(&message),
                Ok(false) => {}
                Err(e) => eprintln!("clientwire: could not send {message:?}: {e}"),
            }
        }
    }

    fn flush_npc_close(&mut self) -> io::Result<()> {
        let session = &mut self.session;
        let was_pending = self.npc_binding.close_pending();
        match self.npc_binding.flush_close_commit(&mut self.world, &mut self.npc_menu, |npc| session.send_npc_close(npc)) {
            Ok(Some(npc)) => {
                if crate::npc_pick::npc_close_after_write_on() {
                    self.retire_npc_services(npc);
                }
                self.send_after_close(npc);
                Ok(())
            }
            Ok(None) => {
                if was_pending && self.npc_binding.close_pending() {
                    self.npc_close_deferrals = self.npc_close_deferrals.wrapping_add(1);
                }
                if !self.npc_binding.close_pending() {
                    self.npc_after_close = None;
                }
                Ok(())
            }
            Err(e) => {
                self.npc_close_deferrals = self.npc_close_deferrals.wrapping_add(1);
                self.npc_after_close = None;
                Err(e)
            }
        }
    }

    /// The runtime town rows of the open menu (`wire::npc_rows::town_rows`).
    fn town_rows(&self) -> crate::wire::npc_rows::TownRows {
        let Some(menu) = self.npc_menu.open() else { return Default::default() };
        crate::wire::npc_rows::town_rows(
            menu.class,
            self.world.npc_menu_record.as_ref(),
            self.session.flags.expansion,
            self.session.flags.difficulty,
            crate::wire::npc_rows::unidentified_for_cain(&self.world.items),
        )
    }

    /// The classic travel and respec callbacks: end the interaction (client 0x30), then client 0x38 action 0 with the
    /// destination level (travel) or 0 (respec). A deferred close keeps the 0x38 until the 0x30 is written.
    fn close_then_npc_action(&mut self, npc: u32, after: NpcAfterClose) -> io::Result<()> {
        if self.npc_binding.confirmed_key(&self.world, &self.npc_menu).is_none_or(|actor| actor.id.0 != npc) {
            eprintln!("npc menu: {after:?} of {npc} not sent, the interaction is not current");
            return Ok(());
        }
        self.gamble_refresh = None;
        self.npc_after_close = Some(after);
        self.close_npc(npc)?;
        if !self.npc_binding.close_pending() && self.npc_after_close.is_some_and(|a| a.npc == npc) {
            // The close did not start (no accepted binding): nothing follows it.
            self.npc_after_close = None;
        }
        Ok(())
    }

    fn send_after_close(&mut self, npc: u32) {
        let Some(after) = self.npc_after_close.take().filter(|a| a.npc == npc) else { return };
        let message = after.message();
        match self.session.send_message(&message) {
            Ok(()) => {
                eprintln!("npc menu: {after:?} sent after the close");
                #[cfg(feature = "world")]
                if let Some(level) = after.travel {
                    crate::loadscreen::act_travel_sent(self.world.current_level(), u16::from(level));
                }
            }
            Err(e) => eprintln!("npc menu: could not send {message:?}: {e}"),
        }
    }

    fn close_npc(&mut self, npc: u32) -> io::Result<()> {
        if self.npc_binding.begin_close(&mut self.world, &mut self.npc_menu, npc) {
            if !crate::npc_pick::npc_close_after_write_on() {
                self.retire_npc_services(npc);
            }
            self.flush_npc_close()?;
        }
        Ok(())
    }

    /// 1.14d Gamble Refresh (`0x30` terminate -> `0x13` interact -> `0x27` -> `0x2F` + `0x38` Gamble).
    fn request_gamble_refresh(&mut self, npc: u32) -> io::Result<()> {
        use d2_gs::merchant::StoreMode;
        use d2_gs::monsters::ServerUnitId;
        if self.merchant.mode() != Some(StoreMode::Gamble) || self.merchant.npc() != Some(npc) || self.trade.pending().is_some() {
            eprintln!("merchant: Gamble Refresh ignored for npc {npc} (mode={:?}, open_npc={:?}, busy={})",
                self.merchant.mode(), self.merchant.npc(), self.trade.pending().is_some());
            return Ok(());
        }
        let key = self.npc_binding.confirmed_interaction(&self.world)
            .filter(|k| k.id.0 == npc)
            .or_else(|| self.world.monsters.get(ServerUnitId(npc)).map(|u| crate::monster_view::ActorKey { id: u.id, spawn: u.spawn }));
        let Some(key) = key else {
            eprintln!("merchant: Gamble Refresh skipped (npc {npc} not confirmed)");
            return Ok(());
        };
        eprintln!("merchant: Gamble Refresh starting for npc {npc} (0x30 -> 0x13 -> 0x2F -> 0x38 Gamble)");
        self.close_npc(npc)?;
        self.gamble_refresh = Some(key);
        let held = self.held();
        let (wire, world, session) = (&mut self.wire, &self.world, &mut self.session);
        if let Err(e) = self.npc_press.send(world, key, held, Instant::now(), |command| {
            if let d2_gs::npc_menu::NpcCommand::Interact { npc } = command {
                if let Some(stop) = wire.npc_stop(world, npc) {
                    session.send_message(&stop)?;
                }
            }
            session.send_npc(&command)
        }) {
            self.gamble_refresh = None;
            eprintln!("merchant: Gamble Refresh interact failed for {key:?}: {e}");
        }
        Ok(())
    }

    /// Completes an in-flight 1.14d Gamble Refresh as soon as `S2C 0x27` + `0x2F` open the NPC menu.
    fn complete_gamble_refresh(&mut self, npc: u32) {
        use d2_gs::merchant::MerchantCommand;
        use d2_gs::npc_menu::MenuEntry;
        if !self.gamble_refresh.is_some_and(|k| k.id.0 == npc) {
            return;
        }
        let refreshed = self.gamble_refresh.take();
        // The reopened gamble store keeps its confirmed NPC for the drop sale
        let actor = self.npc_binding.confirmed_key(&self.world, &self.npc_menu).filter(|actor| Some(*actor) == refreshed);
        match self.npc_menu.choose(npc, MenuEntry::Gamble) {
            Ok((npc, store)) => {
                self.merchant.close();
                self.vendor_trade_owner = None;
                let command = MerchantCommand::Open { npc, mode: store.mode };
                match self.session.send_merchant(&command) {
                    Ok(()) => {
                        self.merchant.open(npc, store.mode);
                        self.vendor_trade_owner = actor.map(|actor| (actor, self.merchant.opens()));
                        self.merchant.set_repair(store.repair);
                        eprintln!("merchant: Gamble Refresh re-opened npc {npc} (opened={})", self.merchant.opens());
                    }
                    Err(e) => eprintln!("merchant: Gamble Refresh 0x38 failed: {e}"),
                }
            }
            Err(why) => eprintln!("merchant: Gamble Refresh choose Gamble failed for {npc}: {why:?}"),
        }
    }

    fn retire_npc_services(&mut self, npc: u32) {
        if self.merchant.npc() == Some(npc) {
            self.merchant.close();
            self.vendor_trade_owner = None;
        }
        self.wire.retire_window_npc(npc);
        self.wire.observe_hire_menu(&self.world, &self.npc_menu);
        self.stop_npc_greeting();
        self.sounds.npc_talk_end(npc);
    }

    fn send_waypoint_choice(&mut self, choice: d2_gs::waypoints::PreparedWaypointChoice) -> io::Result<()> {
        if self.session.try_send_waypoint_choice(choice)? {
            let completed_ms = self.now_ms();
            self.waypoint_guard.sent(&mut self.world.waypoints, choice, completed_ms);
            if matches!(choice.command(), d2_gs::waypoints::WaypointCommand::Travel { .. }) {
                self.pointer.note_waypoint_travel();
                self.sounds.play_waypoint_travel();
            }
            // A travel to another act shows the loading screen from this write.
            #[cfg(feature = "world")]
            if let d2_gs::waypoints::WaypointCommand::Travel { level, .. } = choice.command() {
                crate::loadscreen::act_travel_sent(crate::casts::waypoint_level(&self.world), level);
            }
        } else {
            self.waypoint_guard.defer_close(&mut self.world.waypoints, choice);
            eprintln!("waypoints: wrote no bytes: {:?}", choice.command());
        }
        Ok(())
    }

    /// Returns false when the session should end.
    fn on_action(&mut self, action: Action) -> io::Result<bool> {
        self.on_queued_action(action, None)
    }

    fn on_queued_action(&mut self, action: Action, trace: presentation::PointTrace) -> io::Result<bool> {
        let mut point = None;
        let running = self.prepare_action(action, &mut point, trace)?;
        if let Some(command) = point {
            self.write_point(&command, trace);
        } else if let Some(id) = trace {
            eprintln!("move: point id={id} no-command");
        }
        Ok(running)
    }

    fn write_point(&mut self, command: &d2_gs::movement::MoveCommand, trace: presentation::PointTrace) -> bool {
        if let Some(id) = trace {
            eprintln!("move: point id={id} admitted command={command:?}");
        }
        let written = self.write_move(command);
        if let Some(id) = trace {
            if written { self.movement.note_point_write(id); }
            let stage = if written { "written" } else { "write-failed" };
            eprintln!("move: point id={id} {stage} command={command:?}");
        }
        written
    }

    fn on_ground_point(
        &mut self, action: Action, queued: ground_route::GroundQueued,
        input: &std::sync::Mutex<ground_route::GroundLive>, trace: presentation::PointTrace,
    ) -> io::Result<(bool, presentation::GroundWriteResult)> {
        use ground_route::Admission;
        use presentation::GroundWriteResult::Denied;

        // Read the physical edge and mutate the request under the same lock as Window's
        // cancellation. Release it before socket I/O, then recheck before publishing success.
        let (admission, running, command) = {
            let live = input.lock().unwrap();
            let point = match &action {
                Action::MoveInPlacement { target, run, placement_epoch } => Some((*target, *run, *placement_epoch)),
                _ => None,
            };
            let admission = self.movement.ground.admit(queued, *live, point, self.world.player_id, self.movement.placement_epoch);
            if matches!(admission, Admission::Denied) {
                if let Some(id) = trace {
                    let at_admission = *live;
                    drop(live);
                    eprintln!("move: point id={id} route-denied queued={queued:?} live={at_admission:?} player={:?} placement={} assignment={}",
                        self.world.player_id, self.movement.placement_epoch, self.movement.ground.assignment);
                }
                return Ok((true, Denied));
            }
            let mut command = None;
            let running = self.prepare_action(action, &mut command, trace)?;
            (admission, running, command)
        };
        if let Some(id) = trace {
            let stage = if matches!(admission, Admission::Tap) { "route-tap" } else { "route-offered" };
            eprintln!("move: point id={id} {stage}");
            if command.is_none() {
                eprintln!("move: point id={id} no-command");
            }
        }
        let outcome = command.map_or(Denied, |command| {
            let written = self.write_point(&command, trace);
            ground_route::point_result(&command, written)
        });
        // Play owns this request exclusively through its synchronous write. A subsequent
        // physical release can retire the held offer while the written move still travels.
        // A request drawing the server's route follows it instead of the confirmed samples.
        // Not with the strict sync (`movement::strict_sync_on`): the confirmed point is seconds old
        if !movement::strict_sync_on() && queued.offer.detour && !self.movement.has_route() && matches!(outcome, presentation::GroundWriteResult::Written { end, run }
            if (end, run) == (queued.offer.end, queued.offer.run))
        {
            self.movement.display_confirmed_ground = true;
        }
        let receipt = match admission {
            Admission::Offered(pending) => self.movement.ground.finish(pending, *input.lock().unwrap(), outcome),
            _ => Denied,
        };
        if let Some(id) = trace {
            eprintln!("move: point id={id} route-finish receipt={receipt:?}");
        }
        Ok((running, receipt))
    }

    fn prepare_action(
        &mut self, action: Action, point: &mut Option<d2_gs::movement::MoveCommand>, trace: presentation::PointTrace,
    ) -> io::Result<bool> {
        if matches!(action, Action::MoveInPlacement { placement_epoch, .. } if !self.movement.is_current_placement(placement_epoch)) {
            if let Some(id) = trace {
                eprintln!("move: point id={id} placement-denied");
            }
            return Ok(true);
        }
        // A walk started any other way than a free map click (a held
        // press, the Run key, a walk to a unit, an NPC or object) closes the open waypoint menu first with the same
        // 0x49 level 0 close (`presentation::waypoint` note; retail: the menu closes when the hero walks).
        // `D2R_WAYPOINT_CLOSE=0` turns it off with the other 1204 close rules.
        if matches!(action,
            Action::WalkWorld(_) | Action::Move { .. } | Action::MoveInPlacement { .. }
            | Action::MoveToUnit { .. } | Action::RunKey { .. }
            | Action::InteractPlayer { .. } | Action::InteractNpc { .. }
            | Action::OperateStash { .. } | Action::PickUpGroundItem { .. }
        ) && crate::presentation::waypoint_close_on_walk() {
            if let Some(object) = self.world.waypoints.open().map(|m| m.object) {
                match self.waypoint_guard.prepare_close(&self.world.waypoints, object) {
                    Ok(choice) => self.send_waypoint_choice(choice)?,
                    Err(why) => eprintln!("waypoints: walk close not sent: {why:?}"),
                }
            }
        }
        // Recheck the confirmed stash before sending a queued world action. A
        // close action and item drops do not start movement.
        if self.stash.is_open() && stash_open_holds(&action) {
            if let Some(id) = trace {
                eprintln!("move: point id={id} stash-open");
            }
            return Ok(true);
        }
        if !action.matches_npc_interaction(&self.npc_menu) {
            eprintln!("npc menu: {action:?} ignored, the interaction state changed");
            return Ok(true);
        }
        if matches!(action, Action::NpcMenuChoose { .. } | Action::NpcTalkChoose { .. })
            && self.revive_owner().is_some_and(|owner| self.npc_revive.waiting(owner))
        {
            return Ok(true);
        }
        #[cfg(d2r_world_host)]
        if !action.matches_bank_mode(shared_enabled(self.session.d2r_profile()))
            || (competes_with_shared(action) && shared_session::current().is_some_and(|(_, _, pending)| pending))
            || shared_session::blocks_drop(action, self.world.player_id, &self.world.items)
        {
            return Ok(true);
        }
        if !action.matches_stash(self.stash.opened(), self.world.in_town()) {
            eprintln!("stash: {action:?} ignored, the Bank open or confirmed town state changed");
            return Ok(true);
        }
        if !action.matches_waypoint(&self.world.waypoints) {
            eprintln!("waypoints: {action:?} ignored, the displayed waypoint context changed");
            return Ok(true);
        }
        // The frame's player identity must still resolve, including rollout-off and owner replay.
        if !action.matches_player_interaction(&self.movement.players) {
            eprintln!("players: {action:?} ignored, the rendered player is no longer current");
            return Ok(true);
        }
        let now = self.now_ms();
        if bash_approach::Pending::cleared_by(&action) {
            self.bash_approach = None;
        }
        if melee_approach::MeleeApproach::cleared_by(&action) {
            self.melee.clear_by(&action, now);
        }
        // A far NPC / warp / object press walks or runs there first (`approach`).
        if let Some(done) = self.approach_intercept(&action, now) {
            return done;
        }
        match action {
            Action::WalkWorld(walk) => {
                let hero = crate::connected_movement::ConfirmedHero::read(&self.world, self.pointer.identity());
                if let Some(command) = walk.command(hero) {
                    self.movement.ground.accepted = None;
                    self.session.send(command)?;
                    eprintln!("world walk: requested {},{}", walk.destination.x, walk.destination.y);
                }
            }
            Action::Closed => {
                self.session.send(Command::Leave)?;
                crate::exit::mark("leave sent");
                return Ok(false);
            }
            // Walk / run / resurrect through the movement lane (`movement` module note).
            Action::Move { target, run } | Action::MoveInPlacement { target, run, .. } => {
                self.movement_context();
                match self.movement.request_move(target, run, self.world.player_id, self.world.position, now) {
                    Ok(command) => *point = Some(command),
                    Err(why) => {
                        if let Some(id) = trace {
                            eprintln!("move: point id={id} request-refused reason={why:?}");
                        }
                        eprintln!("movement: {action:?} not sent: {why:?}");
                    }
                }
            }
            Action::MoveToUnit { unit_type, unit_id, run } => {
                self.movement_context();
                match self.movement.request_move_to_unit(unit_type, unit_id, run, self.world.player_id, self.world.position, now) {
                    Ok(command) => self.send_moves(vec![command]),
                    Err(why) => eprintln!("movement: {action:?} not sent: {why:?}"),
                }
            }
            // The Run key switches the current move (0x53 / 0x54, `movement::MovementLane::run_key`)
            Action::RunKey { down, always_run } => {
                self.movement_context();
                if let Some(command) = self.movement.run_key(down, always_run, now) {
                    self.send_moves(vec![command]);
                }
            }
            Action::ApproachRun { .. } => {} // Taken by `approach_intercept`
            // A press on another player unit in range (or its queued interaction): client 0x13 unit
            // type 0 (`approach`); the server trades, recovers the corpse or runs the player there.
            Action::InteractPlayer { player, .. } => {
                if self.held().busy() {
                    eprintln!("players: press on player {player} not sent: {:?}", crate::world_pointer::PointerRefusal::Busy);
                } else {
                    use d2_gs::d2gs_messages::{c2s, ClientMessage};
                    let message = ClientMessage::Interact(c2s::Interact { unit_type: 0, unit_id: player });
                    match self.session.send_message(&message) {
                        Ok(()) => eprintln!("players: wrote 0x13 unit type 0 id {player}"),
                        Err(e) => eprintln!("players: could not send {message:?}: {e}"),
                    }
                }
            }
            Action::Resurrect => match self.movement.request_resurrect() {
                Ok(command) => self.send_moves(vec![command]),
                Err(why) => eprintln!("movement: resurrect not sent: {why:?}"),
            },
            Action::MoveItem(_) | Action::MoveBagItem { .. } | Action::PlaceBagCursor(_) | Action::PlaceBagTarget { .. } | Action::UseItem(_) | Action::UseItemOnItem { .. } | Action::PlaceBodyCursor(_) | Action::PlaceCursorItem { .. } | Action::PickStashItem(_) | Action::PickBagItem(_) | Action::PickEquipmentItem { .. } | Action::MoveStashItem { .. } | Action::PlaceCursorInStash { .. } | Action::MoveCubeItem(_) | Action::PlaceCursorInCube { .. } | Action::DropCursorItem { .. } | Action::PickUpGroundItem { .. } | Action::DropCarriedItem { .. } | Action::TradeItem(_)
                if self.ui.pending() == Some(UiCommand::SwapWeaponSets) =>
            {
                eprintln!("inventory: {action:?} ignored, the weapon swap is still waiting for the server");
            }
            Action::MoveItem(_) | Action::MoveBagItem { .. } | Action::PlaceBagCursor(_) | Action::PlaceBagTarget { .. } | Action::UseItem(_) | Action::UseItemOnItem { .. } | Action::PlaceBodyCursor(_) | Action::PlaceCursorItem { .. } | Action::PickStashItem(_) | Action::PickBagItem(_) | Action::PickEquipmentItem { .. } | Action::MoveStashItem { .. } | Action::PlaceCursorInStash { .. } | Action::MoveCubeItem(_) | Action::PlaceCursorInCube { .. } | Action::DropCursorItem { .. } | Action::PickUpGroundItem { .. } | Action::DropCarriedItem { .. } | Action::TradeItem(_) if self.belt.busy() => { // TradeItem
                eprintln!("inventory: {action:?} ignored, a belt request is still waiting for the server");
            }
            Action::MoveItem(_) | Action::MoveBagItem { .. } | Action::PlaceBagCursor(_) | Action::PlaceBagTarget { .. } | Action::UseItem(_) | Action::UseItemOnItem { .. } | Action::PlaceCursorItem { .. } | Action::PickStashItem(_) | Action::PickBagItem(_) | Action::PickEquipmentItem { .. } | Action::MoveStashItem { .. } | Action::PlaceCursorInStash { .. } | Action::MoveCubeItem(_) | Action::PlaceCursorInCube { .. } | Action::DropCursorItem { .. } | Action::PickUpGroundItem { .. } | Action::DropCarriedItem { .. } | Action::TradeItem(_)
                if self.wire.item_use.waiting(self.now_ms()) =>
            {
                // The server cursor item is in flight (socket, tome, cube, stack).
                eprintln!("inventory: {action:?} ignored, the cursor item's onto-item command is still waiting for the server");
            }
            // The cursor item's place goes through the same sequencer, equip gate and acknowledgement cues.
            Action::MoveItem(_) | Action::MoveBagItem { .. } | Action::PlaceBagCursor(_) | Action::PlaceBagTarget { .. } | Action::UseItem(_) | Action::UseItemOnItem { .. } | Action::PlaceBodyCursor(_) | Action::PlaceCursorItem { .. } => {
                let action = if let Action::PlaceBodyCursor(click) = action {
                    let Some(current) = click.admit(
                        self.world.player_id, self.inventory.cursor(), &self.world.items, self.ui.weapon_set().map(panel_set),
                    ) else {
                        eprintln!("inventory: equipment click retired because its cursor or slot changed");
                        return Ok(true);
                    };
                    current
                } else {
                    action
                };
                // The right-click on a transmogrify item sends 0x4C before the 0x20 use
                // (`crate::wire::transmogrify`).
                if let Action::UseItem(item_id) = action {
                    if item_ux_polish_on()
                        && self.world.in_town() == Some(true)
                        && self.world.items.get(item_id).and_then(|i| i.code.as_ref()).is_some_and(|c| {
                            c.as_str() == "tsc" || c.as_str() == "tbk"
                        })
                    {
                        self.refusal_voice(&crate::casts::CastRefusal::InTown(220));
                        eprintln!("inventory: town portal item {item_id} blocked in town (retail voice cue)");
                        return Ok(true);
                    }
                    if let Some(command) = self.wire.transmogrify_use(&self.world, item_id) {
                        match self.wire.command(&command, &self.world) {
                            Ok(message) => {
                                if let Err(e) = self.session.send_message(&message) {
                                    eprintln!("clientwire: could not send {message:?}: {e}");
                                }
                            }
                            Err(why) => eprintln!("clientwire: {command:?} not sent: {why:?}"),
                        }
                        return Ok(true);
                    }
                    // The Bark Scrolls open the Scroll of Inifuss window; the deciphered one
                    // sends 0x3E (`crate::wire::quest_scroll`).
                    if let Some(read) = self.wire.quest_scroll_use(&self.world, item_id) {
                        match read {
                            Some(Ok(message)) => {
                                if let Err(e) = self.session.send_message(&message) {
                                    eprintln!("clientwire: could not send {message:?}: {e}");
                                }
                            }
                            Some(Err(why)) => eprintln!("clientwire: 0x3E not sent: {why:?}"),
                            None => {}
                        }
                        return Ok(true);
                    }
                }
                if let Action::UseItemOnItem { target, .. } = action
                    && item_ux_polish_on()
                    && self.world.items.get(target).and_then(|i| i.flags).is_some_and(|f| {
                        f.has(d2_items::items::ItemFlags::IDENTIFIED)
                    })
                {
                    self.inventory.clear_targeting();
                    eprintln!("inventory: identify target {target} is already identified; cleared identify cursor");
                    return Ok(true);
                }
                // The cursor item onto one bag item: stack, socket, tome, cube
                // (`crate::wire::item_use`); `None` keeps the planner below (0x18 / 0x1F).
                if let Action::PlaceCursorItem { item_id, to: presentation::Location::Bag { column, row } }
                    | Action::PlaceBagTarget { item_id, column, row } = action
                {
                    let used = if self.inventory.busy() { None } else { self.wire.cursor_onto_item(&self.world, item_id, column, row, now) };
                    match used {
                        None => {}
                        Some(Ok(message)) => {
                            if let Err(e) = self.session.send_message(&message) {
                                eprintln!("clientwire: could not send {message:?}: {e}");
                            } else {
                                // Play the cursor item's `items.txt` `dropsound` (`PanelPlaced`) on 0x21 stack,
                                // 0x28 gem/rune/jewel socket, 0x29 scroll-into-tome, and 0x2A item-into-cube.
                                self.sounds.play_item_place(item_id, &self.world.items);
                                if let Some(s) = self.item_script.as_mut() {
                                    s.sent_opcode(message.opcode()); // The item-move script's onto-item step
                                }
                            }
                            return Ok(true);
                        }
                        Some(Err(crate::wire::commands::Refusal::Local)) => {
                            if let Some(me) = self.world.player_id {
                                self.sounds.unit_event(0, me, 19, Some(me), self.world.hud.class);
                            }
                            return Ok(true);
                        }
                        Some(Err(why)) => {
                            eprintln!("clientwire: {action:?} not sent: {why:?}");
                            return Ok(true);
                        }
                    }
                }
                // Normal Inventory bag-to-bag clicks (local carry) onto a tome, socketed item,
                // Horadric Cube, or matching stack lift via 0x19 and then dispatch 0x21/0x28/0x29/0x2A on confirmation.
                if crate::wire::item_use::bag_onto_item_on()
                    && !self.inventory.busy()
                    && self.world.items.cursor().is_none()
                {
                    let bag_onto = match action {
                        Action::MoveBagItem { request, birth, .. }
                            if matches!(request.from, presentation::Location::Bag { .. }) =>
                        {
                            match request.to {
                                presentation::Location::Bag { column, row } => Some((request.item_id, column, row, Some(birth))),
                                _ => None,
                            }
                        }
                        Action::MoveItem(request) if matches!(request.from, presentation::Location::Bag { .. }) => {
                            match request.to {
                                presentation::Location::Bag { column, row } => Some((request.item_id, column, row, None)),
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    if let Some((item_id, column, row, birth_opt)) = bag_onto {
                        use crate::wire::item_use::{BookRows, Decision};
                        match crate::wire::item_use::decide_bag_move(&self.world.items, BookRows::installed(), item_id, column, row) {
                            Decision::Swap => {}
                            Decision::CubeFull => {
                                eprintln!("clientwire: bag item {item_id} not put into the cube: no room");
                                return Ok(true);
                            }
                            Decision::Send(_) => {
                                let birth = birth_opt.or_else(|| {
                                    let player = self.world.player_id?;
                                    let item = self.world.items.get(item_id)?;
                                    crate::inventory_actions::BagBirth::read(player, item)
                                });
                                if let Some(birth) = birth {
                                    match self.inventory.on_bag_click(birth, &self.world.items, now) {
                                        Ok(step) => {
                                            self.pending_onto_item = Some((item_id, column, row));
                                            self.handle(step);
                                            return Ok(true);
                                        }
                                        Err(why) => {
                                            eprintln!("inventory: bag-onto-item pickup for {item_id} refused: {why:?}");
                                            return Ok(true);
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                let stats = self.player_stats();
                let quality_totals = self.quality_totals();
                let (rules, items, sockets) = (self.rules.as_ref(), &self.world.items, &self.sockets_filled);
                let reqs = &self.requirement_views;
                let price_wire = &self.price_wire;
                let expansion = Some(self.session.flags.expansion);
                let totals = quality_totals;
                let torso_id = match action {
                    Action::MoveBagItem { request, .. } if request.to == presentation::Location::Equipment(3) => Some(request.item_id),
                    Action::PlaceCursorItem { item_id, to: presentation::Location::Equipment(3) } => Some(item_id),
                    _ => None,
                };
                // The torso runeword route admits an empty torso slot only
                // (`check_torso_runeword` answers `TorsoOccupied`), so a runeword armour on the cursor placed onto a
                // worn torso item (the 0x1D swap) was refused locally. With the torso occupied the runeword falls
                // through to the equip rule, the rule the bag-move swap route already passes with.
                // D2R_TORSO_SWAP_PLACE=0 restores the refusal.
                let torso_worn = items.items().any(|other| items.is_local(other) && other.place == Place::Equipped(3));
                let torso = torso_id.filter(|id| crate::item_requirements::torso_runeword_route(
                    items.get(*id).and_then(|i| i.flags).is_some_and(|f| f.has(d2_items::items::ItemFlags::RUNEWORD)),
                    torso_worn,
                    crate::item_requirements::torso_swap_place(),
                ))
                    .map(|id| (id, self.torso_runeword_requirements(id)));
                let quality = QualityGate { views: &self.requirement_views, prices: &self.price_wire, totals: quality_totals, expansion: self.session.flags.expansion };
                let gate = |id: u32| {
                    if crate::item_requirements::equip_all_qualities_on() {
                        match equip_check(rules, items, sockets, id, stats) {
                            Err(EquipRefusal::Runeword) if torso.is_some_and(|(item, _)| item == id) => {
                                torso.unwrap().1
                            }
                            Err(
                                EquipRefusal::QualityRequirements(_)
                                | EquipRefusal::Runeword
                                | EquipRefusal::SocketedRequirementUnknown(_)
                                | EquipRefusal::StrengthTooLow { .. }
                                | EquipRefusal::DexterityTooLow { .. },
                            ) => {
                                let r = rules.ok_or(EquipRefusal::NoTables)?;
                                let item = items.get(id).ok_or(EquipRefusal::UnknownItem)?;
                                reqs.check_equip(r, items, sockets.get(&id).copied(), item, stats, totals, expansion, &|l| price_wire.header(l))
                            }
                            other => other,
                        }
                    } else {
                        match equip_gate(rules, items, sockets, id, stats, &quality) {
                            Err(EquipRefusal::Runeword) => torso.filter(|(item, _)| *item == id)
                                .map_or(Err(EquipRefusal::Runeword), |(_, checked)| checked),
                            other => other,
                        }
                    }
                };
                // The installed hand rule picks 0x1B for an empty hand beside a refused item.
                let hands = |cursor: u32, held: u32| {
                    rules?.hands_compatible(items.get(cursor)?, items.get(held)?, stats.class)
                };
                match self.inventory.on_action_with_hands(&action, &self.world.items, self.world.position, now, &gate, &hands) {
                    Ok(step) => self.handle(step),
                    Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                    Err(why) => {
                        self.inventory_refusal_voice(&why);
                        eprintln!("inventory: {action:?} not sent: {why:?}");
                    }
                }
            }
            Action::PickStashItem(click) => {
                match self.inventory.on_stash_click(click, &self.world.items, now) {
                    Ok(step) => self.handle(step),
                    Err(why) => {
                        eprintln!("inventory: {action:?} not sent: {why:?}");
                    }
                }
            }
            Action::PickBagItem(birth) => {
                match self.inventory.on_bag_click(birth, &self.world.items, now) {
                    Ok(step) => self.handle(step),
                    Err(why) => {
                        eprintln!("inventory: {action:?} not sent: {why:?}");
                    }
                }
            }
            Action::PickEquipmentItem { item_id, body_loc } => {
                match self.inventory.on_equip_click(item_id, body_loc, &self.world.items, now) {
                    Ok(step) => self.handle(step),
                    Err(why) => {
                        eprintln!("inventory: {action:?} not sent: {why:?}");
                    }
                }
            }
            Action::MoveStashItem { request, .. } => {
                let stats = self.player_stats();
                let quality = QualityGate { views: &self.requirement_views, prices: &self.price_wire, totals: self.quality_totals(), expansion: self.session.flags.expansion };
                let (rules, items, sockets) = (self.rules.as_ref(), &self.world.items, &self.sockets_filled);
                let reqs = &self.requirement_views;
                let price_wire = &self.price_wire;
                let expansion = Some(self.session.flags.expansion);
                let totals = quality.totals;
                let gate = |id: u32| {
                    if crate::item_requirements::equip_all_qualities_on() {
                        match equip_check(rules, items, sockets, id, stats) {
                            Err(
                                EquipRefusal::QualityRequirements(_)
                                | EquipRefusal::Runeword
                                | EquipRefusal::SocketedRequirementUnknown(_)
                                | EquipRefusal::StrengthTooLow { .. }
                                | EquipRefusal::DexterityTooLow { .. },
                            ) => {
                                let r = rules.ok_or(EquipRefusal::NoTables)?;
                                let item = items.get(id).ok_or(EquipRefusal::UnknownItem)?;
                                reqs.check_equip(r, items, sockets.get(&id).copied(), item, stats, totals, expansion, &|l| price_wire.header(l))
                            }
                            other => other,
                        }
                    } else {
                        equip_gate(rules, items, sockets, id, stats, &quality)
                    }
                };
                match self.inventory.on_stash_move(request, &self.world.items, self.stash_grid, now, &gate) {
                    Ok(step) => self.handle(step),
                    Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                    Err(why) => {
                        self.inventory_refusal_voice(&why);
                        eprintln!("inventory: {action:?} not sent: {why:?}");
                    }
                }
            }
            // The server cursor item onto the ground, and a ground item picked up: one request, acknowledgement cues.
            Action::DropCursorItem { item_id } => match self.inventory.on_drop_cursor(item_id, &self.world.items, now) {
                Ok(step) => self.handle(step),
                Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                Err(why) => {
                    self.inventory_refusal_voice(&why);
                    eprintln!("inventory: {action:?} not sent: {why:?}");
                }
            },
            Action::AutoGoldPickup { item_id, spawn } => self.auto_gold_pickup(item_id, spawn, now),
            Action::PickUpGroundItem { item_id, .. } if self.refuse_full_bag_pickup(&action) => {
                eprintln!("inventory: ground item {item_id} does not fit the bag: it drops again and the hero says the can't-carry line");
            }
            Action::PickUpGroundItem { item_id, spawn, to_cursor } => match self.inventory.on_ground_pickup_in_range(item_id, spawn, to_cursor, &self.world.items, now) {
                Ok(step) => self.handle(step),
                Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                Err(why) => {
                    self.inventory_refusal_voice(&why);
                    eprintln!("inventory: {action:?} not sent: {why:?}");
                }
            },
            // A locally carried panel item onto the ground: pick-up, then drop, with the one restore on a failed drop.
            Action::DropCarriedItem { item_id, from, .. } => match self.inventory.on_drop_item(item_id, from, &self.world.items, now) {
                Ok(step) => self.handle(step),
                Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                Err(why) => {
                    self.inventory_refusal_voice(&why);
                    eprintln!("inventory: {action:?} not sent: {why:?}");
                }
            },
            // The server cursor item into a stash cell: the stash window gate, one request, acknowledgement cues.
            Action::PlaceCursorInStash { item_id, column, row, .. } => {
                match self.inventory.on_stash_cursor_place(item_id, column, row, &self.world.items, self.stash_grid, now) {
                    Ok(step) => self.handle(step),
                    Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                    Err(why) => {
                        self.inventory_refusal_voice(&why);
                        eprintln!("inventory: {action:?} not sent: {why:?}");
                    }
                }
            }
            // ui: a waiting transmute reads its answer from the cube page, so no cube move starts meanwhile.
            Action::MoveCubeItem(_) | Action::PlaceCursorInCube { .. } if self.cube_buttons.pending() => {
                eprintln!("inventory: {action:?} ignored, a transmute is still waiting for the server");
            }
            // ui: a cube panel move and the server cursor item into a cube cell (`crate::cube_actions`): the cube
            // the open page, the server's cube grid, the equip gate, one request at a time, acknowledgement cues.
            Action::MoveCubeItem(request) => {
                let stats = self.player_stats();
                let quality = QualityGate { views: &self.requirement_views, prices: &self.price_wire, totals: self.quality_totals(), expansion: self.session.flags.expansion };
                let (rules, items, sockets) = (self.rules.as_ref(), &self.world.items, &self.sockets_filled);
                let reqs = &self.requirement_views;
                let price_wire = &self.price_wire;
                let expansion = Some(self.session.flags.expansion);
                let totals = quality.totals;
                let gate = |id: u32| {
                    if crate::item_requirements::equip_all_qualities_on() {
                        match equip_check(rules, items, sockets, id, stats) {
                            Err(
                                EquipRefusal::QualityRequirements(_)
                                | EquipRefusal::Runeword
                                | EquipRefusal::SocketedRequirementUnknown(_)
                                | EquipRefusal::StrengthTooLow { .. }
                                | EquipRefusal::DexterityTooLow { .. },
                            ) => {
                                let r = rules.ok_or(EquipRefusal::NoTables)?;
                                let item = items.get(id).ok_or(EquipRefusal::UnknownItem)?;
                                reqs.check_equip(r, items, sockets.get(&id).copied(), item, stats, totals, expansion, &|l| price_wire.header(l))
                            }
                            other => other,
                        }
                    } else {
                        equip_gate(rules, items, sockets, id, stats, &quality)
                    }
                };
                self.inventory.set_stash_cube_open(self.embedded_stash_cube_open());
                let cube_grid = self.world.items.cube_grid();
                match self.inventory.on_cube_move(request, &self.world.items, cube_grid, now, &gate) {
                    Ok(step) => self.handle(step),
                    Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                    Err(Rejected::Cube(why)) if cube_belt_polish_on() => {
                        eprintln!("inventory: {action:?} not sent: Cube({why:?})");
                        self.cube_refusal_feedback(why, now);
                    }
                    Err(why) => {
                        self.inventory_refusal_voice(&why);
                        eprintln!("inventory: {action:?} not sent: {why:?}");
                    }
                }
            }
            // Our trade grid (`crate::trade_actions`), one request at a time.
            Action::TradeItem(request) => {
                let open = self.wire.trade_page_open();
                match crate::trade_actions::start(&mut self.inventory, request, open, &self.world.items, now) {
                    Ok(step) => self.handle(step),
                    Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                    Err(why) => eprintln!("inventory: {action:?} not sent: {why:?}"),
                }
            }
            Action::PlaceCursorInCube { item_id, column, row } => {
                self.inventory.set_stash_cube_open(self.embedded_stash_cube_open());
                let cube_grid = self.world.items.cube_grid();
                match self.inventory.on_cube_cursor_place(item_id, column, row, &self.world.items, cube_grid, now) {
                    Ok(step) => self.handle(step),
                    Err(Rejected::Busy) => eprintln!("inventory: {action:?} ignored, an item request is still waiting for the server"),
                    Err(Rejected::Cube(why)) if cube_belt_polish_on() => {
                        eprintln!("inventory: {action:?} not sent: Cube({why:?})");
                        self.cube_refusal_feedback(why, now);
                    }
                    Err(why) => eprintln!("inventory: {action:?} not sent: {why:?}"),
                }
            }
            Action::SpendStatPoint(offer) => match self.ui.spend_offered_stat_point(offer, now) {
                // The accepted request plays the stat button's coded spend sound once (`ui_sounds` note).
                Ok(command) => match self.session.send_ui(&command) {
                    Ok(_) => {
                        if crate::ui_sounds::ui_sounds_on() {
                            self.sounds.play_resolved(crate::ui_sounds::stat_point_sound(crate::ui_sounds::StatSpend::One));
                        }
                    }
                    Err(e) => {
                        eprintln!("ui: could not send {command:?}: {e}");
                        self.ui.cancel();
                    }
                },
                Err(why) => eprintln!("ui: stat point not sent: {why:?}"),
            },
            Action::SpendAllStatPoints { offer } => {
                self.spend_all = None;
                let n = d2_gs::ui_commands::PointCount::new(offer.points().min(u32::from(d2_gs::ui_commands::PointCount::MAX)))
                    .unwrap_or(d2_gs::ui_commands::PointCount::ONE);
                match self.ui.spend_offered_stat_points(offer, n, now) {
                    Ok(command) => {
                        self.send_ui(command);
                        self.spend_all = Some((offer.stat(), offer.points(), 1));
                        eprintln!("ui: assign all {} stat points to {:?} (first request {})", offer.points(), offer.stat(), n.get());
                    }
                    Err(why) => eprintln!("ui: assign all stat points not sent: {why:?}"),
                }
            }
            Action::SpendStatPoints { offer, count } => {
                let n = d2_gs::ui_commands::PointCount::new(u32::from(count)).unwrap_or(d2_gs::ui_commands::PointCount::ONE);
                match self.ui.spend_offered_stat_points(offer, n, now) {
                    Ok(command) => self.send_ui(command),
                    Err(why) => eprintln!("ui: stat points ({count}) not sent: {why:?}"),
                }
            }
            Action::SelectWeaponSet(set) => {
                self.fire_bolt_hold = None;
                self.melee.clear_rmb_ground_walk();
                let busy = self.inventory.busy() || self.belt.busy();
                match self.weapon_swap.request(&mut self.ui, set, busy, now) {
                    Ok(Some(command)) => {
                        self.send_ui(command);
                        self.weapon_swap.note_sent(&self.ui, now);
                    }
                    Ok(None) => {}
                    Err(why) => eprintln!("ui: weapon swap not sent: {why:?}"),
                }
            }
            Action::MoveBagToBelt { birth, slot } => self.bag_to_belt(birth, slot, now),
            Action::BeltCell { slot, item_id } => self.belt_input(BeltInput::LeftClick { slot, shown: item_id.map(ItemGuid) }, now),
            // A bottom-row use (key or right click) is the guard's `Hotkey`, the same use path as `RightClick` with the
            // bottom-row slot check. `on_merc` = Shift; the server gives the potion to the hireling or the player
            // (guard module note).
            Action::UseBelt { slot, item_id, on_merc } => {
                let shown = Some(ItemGuid(item_id));
                let input = match BeltSlot::new(slot) {
                    Some(s) if s.row() == 0 => BeltInput::Hotkey { column: s.column(), shift: on_merc, shown },
                    _ => BeltInput::RightClick { slot, shift: on_merc, shown },
                };
                self.belt_input(input, now);
            }
            // Shift + left click in the inventory: the guard takes only a confirmed bag item of the local player
            // (`ItemRules::belt_facts_of` page 0 = a bag item of `LiveItems::is_local`: a 0x9C item, or a 0x9D item
            // owned by the local player), beltable and 1 x 1, with an empty cursor and
            // no other item, belt or swap request waiting; no trade (`belt_input`).
            Action::StoredToBelt(item) => self.belt_input(BeltInput::ShiftLeftClickStored { item: ItemGuid(item) }, now),
            // The window's drop gold dialog (automap `inventory::gold_drop`) sends this only on OK / Enter with an
            // amount the user entered, above 0 and clamped to `max_gold_drop`. The guard keeps the ui-commands checks
            // (gold, 10000 x level, trade) that would otherwise make the server abort the client.
            Action::DropGold { .. } if self.stash_guard.pending().is_some() || self.stash_gold_pair.awaiting(now) => {
                eprintln!("ui: {action:?} ignored, a stash request is still waiting for the server");
            }
            Action::DropGold { amount } => match self.ui.player() {
                Some(player) => match self.ui.request(UiCommand::DropGold { player, amount }, now) {
                    Ok(command) => {
                        // The pile that answers this 0x50 plays the drop clip and sound.
                        self.world.items.note_own_gold_drop(amount);
                        self.send_ui(command)
                    }
                    Err(why) => eprintln!("ui: gold drop of {amount} not sent: {why:?}"),
                },
                None => eprintln!("ui: gold drop not sent: no player yet"),
            },
            Action::WaypointTravel { object, level, .. } => match self.waypoint_levels.as_ref() {
                None => eprintln!("waypoints: {action:?} not sent: no destination table"),
                Some(table) => match self.waypoint_guard.prepare_travel(
                    &self.world.waypoints, table, object, level, crate::casts::waypoint_level(&self.world),
                ) {
                    Ok(choice) => self.send_waypoint_choice(choice)?,
                    Err(why) => eprintln!("waypoints: {action:?} not sent: {why:?}"),
                },
            },
            Action::WaypointClose { object, .. } => match self.waypoint_guard.prepare_close(&self.world.waypoints, object) {
                Ok(choice) => self.send_waypoint_choice(choice)?,
                Err(why) => eprintln!("waypoints: close not sent: {why:?}"),
            },
            // The Quest Log opened (ui `presentation::quest`): client 0x40, once per open. The server answers with
            // 0x28 / 0x50 / 0x52 (`d2_gs::quest_status`), which reach the snapshot's quest state.
            // One request at a time. A 0x40 is pending until a 0x52
            // arrives after it in the ordered quest feed, or until its confirmation timeout; a request made while one
            // is pending is answered by that pending 0x52 and sends nothing. A failed write releases it.
            Action::RequestQuestData => {
                let now = self.now_ms();
                if !self.quest_views.request_quest_data(&self.world, now) {
                    // the earlier 0x40 is still unanswered: its 0x52 answers this request too
                } else if let Err(e) = self.session.send(Command::RequestQuestData) {
                    self.quest_views.request_not_sent();
                    eprintln!("quests: could not send the quest data request: {e}");
                }
            }
            // An NPC quest text was shown (ui `presentation::quest::quest_text_shown`). collide
            // (`QuestViews::quest_message`): only a text of the NPC's last 0x27, once per text; client 0x31, then the
            // quest data request through the same dedup as the Quest Log's.
            Action::NpcQuestMessage { npc, offer, message } => {
                self.confirm_npc_quest_text(npc, offer, message);
            }
            // The closed talk scroll of an operated object: client 0x31 with the sentinel GUID, once per offer of that
            // object's last 0x27 (the altar's 0x4E22 awakens the Ancients), then the quest data request.
            Action::ObjectScrollClosed { object, offer, message } => {
                self.confirm_object_scroll(object, offer, message);
            }
            // The vendor panel's local close (once per open): end the store the client opened (client 0x30). The
            // server sends no item message, so `MerchantStock::close` drops the stock and the view closes.
            // Town NPC menu (d2_gs::npc_menu): interact (0x13), a store row (0x38 through `merchant`), cancel
            // (0x30). Rows other than Trade, Trade/Repair and Gamble are refused by the session and send nothing.
            // The ordinary press binds a menu reply only after the confirmed actor's 0x13 is written.
            Action::InteractNpc { npc } => {
                let held = self.held();
                // The classic 0x59 for the NPC goes out before its 0x13 (`crate::wire::npc_stop`).
                let (wire, world, session) = (&mut self.wire, &self.world, &mut self.session);
                if let Err(e) = self.npc_press.send(world, npc, held, Instant::now(), |command| {
                    if let d2_gs::npc_menu::NpcCommand::Interact { npc } = command {
                        if let Some(stop) = wire.npc_stop(world, npc) {
                            session.send_message(&stop)?;
                        }
                    }
                    session.send_npc(&command)
                }) {
                    eprintln!("npc menu: could not send interaction with {npc:?}: {e}");
                }
            }
            // The same world press on a drawn Act 1 waypoint. The binding re-checks the
            // exact key (live instance of its GUID, selectable spawn mode; a despawned or reused GUID is another key),
            // nothing is written while an interaction is held, and `WaypointGuard::interact` refuses while a travel is
            // pending or a menu is open. It writes client 0x13 (unit type 2); the server's 0x63 opens the menu through
            // the existing `world.waypoints` / waypoint view path. Every other key goes on to the stash arm below.
            // A press on a live door or the orifice operates it (client 0x13, unit type 2; `door_pick`).
            // A press on a live level warp (client 0x13 unit type 5) or a portal / shrine
            // (unit type 2); the server walks the player there when needed and warps or operates
            // (see `crate::portal_pick`).
            Action::OperateStash { object } if self.pointer.portals_mut().press(object).is_some() => {
                if self.held().busy() {
                    eprintln!("portals: click on {object:?} not sent: {:?}", crate::world_pointer::PointerRefusal::Busy);
                } else if let Some((unit_type, unit_id)) = self.pointer.portals_mut().press(object) {
                    use d2_gs::d2gs_messages::{c2s, ClientMessage};
                    let message = ClientMessage::Interact(c2s::Interact { unit_type: u32::from(unit_type), unit_id });
                    match self.session.send_message(&message) {
                        Ok(()) => {
                            if self.approach.immediate_interact_stops_walk() {
                                self.movement.cast_stops_walk(now);
                            }
                            eprintln!("portals: wrote 0x13 unit type {unit_type} id {unit_id}");
                            self.pointer.portals_mut().on_press_sent(object);
                        }
                        Err(e) => eprintln!("portals: could not send {message:?}: {e}"),
                    }
                }
            }
            Action::OperateStash { object } if self.pointer.door_press(object).is_some() => {
                if self.held().busy() {
                    eprintln!("objects: click on {object:?} not sent: {:?}", crate::world_pointer::PointerRefusal::Busy);
                } else if let Some(door) = self.pointer.door_press(object) {
                    use d2_gs::d2gs_messages::{c2s, ClientMessage};
                    let message = ClientMessage::Interact(c2s::Interact { unit_type: 2, unit_id: door });
                    match self.session.send_message(&message) {
                        Ok(()) => {
                            if self.approach.immediate_interact_stops_walk() {
                                self.movement.cast_stops_walk(now);
                            }
                        }
                        Err(e) => eprintln!("objects: could not send {message:?}: {e}"),
                    }
                }
            }
            Action::OperateStash { object } if self.pointer.stash().waypoint_request(object).is_some() => match self.pointer.stash().waypoint_request(object) {
                Some(_) if self.held().busy() => eprintln!("waypoints: click on {object:?} not sent: {:?}", crate::world_pointer::PointerRefusal::Busy),
                Some(_) if !self.waypoint_press.can_send(object, now) => {
                    eprintln!("waypoints: an earlier press still awaits its reply");
                }
                Some(guid) => match self.waypoint_guard.interact(&self.world.waypoints, guid) {
                    Ok(command) => match self.session.send_waypoint(&command) {
                        // The reply to a press from afar comes after the server's run (`approach`)
                        Ok(()) => {
                            if self.approach.immediate_interact_stops_walk() {
                                self.movement.cast_stops_walk(now);
                            }
                            self.waypoint_press.sent(object, self.approach.guard_now(now));
                        }
                        Err(e) => eprintln!("waypoints: could not send {command:?}: {e}"),
                    },
                    Err(why) => eprintln!("waypoints: interact with {guid} not sent: {why:?}"),
                },
                None => {}
            },
            // grassref hook section 3: the window's stash press names the exact key it drew this frame. The
            // producer's binding re-checks it (live key of this act, in town, selectable; a despawned or reused GUID is
            // another key and is refused), then nothing is written while an interaction is held, then `StashGuard::open`
            // writes client 0x13 (unit type 2). The panel opens only with the server's 0x77 16.
            Action::OperateStash { object } => match crate::world_pointer::object_target(object, self.pointer.stash(), crate::stash_pick::WorldFacts::of(&self.world), self.held()) {
                // The reply to a press from afar comes after the server's run (`approach`)
                Ok(target) => match self.stash_guard.open(target, &self.stash_facts(), self.approach.guard_now(now)) {
                    Ok(command) => match self.session.send_stash(&command) {
                        Ok(()) => {
                            if self.approach.immediate_interact_stops_walk() {
                                self.movement.cast_stops_walk(now);
                            }
                            self.stash_open.sent(object);
                        }
                        Err(e) => {
                            eprintln!("stash: could not send {command:?}: {e}");
                            self.stash_guard.cancel();
                        }
                    },
                    Err(why) => eprintln!("stash: open not sent: {why:?}"),
                },
                Err(why) => eprintln!("stash: click on {object:?} not sent: {why:?}"),
            },
            // Talk (d2_gs::npc_menu::talk): the submenu opens over the menu; nothing is sent.
            Action::NpcMenuChoose { npc, entry: d2_gs::npc_menu::MenuEntry::Talk, .. } => {
                if let Err(why) = self.npc_menu.talk(npc) {
                    eprintln!("npc menu: Talk of {npc} not opened: {why:?}");
                }
            }
            // A Talk submenu row: Introduction / Gossip say a line (classic: no message is sent), Back closes the
            // submenu. The gossip cursors read the player class and flag 0 of the player's quest record (0x28).
            // APPROXIMATE, not exact retail: the classic player-unit seed is unknown, so the seed is the player GUID
            // (documented choice); the rules and the RNG are the classic ones, the chosen gossip line can differ.
            Action::NpcTalkChoose { npc, row, .. } => match self.world.hud.class {
                Some(player_class) => {
                    let record = self.world.quest_record.clone();
                    let quest_done = move |quest: u8| record.as_ref().and_then(|r| r.flag(quest, 0));
                    let facts = d2_gs::npc_menu::talk::TalkFacts { player_class, quest_done: &quest_done };
                    let seed = u64::from(self.world.player_id.unwrap_or(0));
                    let chosen = if crate::npc_menu_view::talk::npc_quest_topics_on() {
                        self.npc_menu.talk_choose_with_topics(npc, row, seed, &facts)
                    } else {
                        self.npc_menu.talk_choose(npc, row, seed, &facts)
                    };
                    match chosen {
                        Ok(Some(speech)) => {
                            // Stop any active greeting cleanly when
                            // a Talk Introduction/Gossip/Topic line begins.
                            self.stop_npc_greeting();
                            eprintln!("npc talk: {npc} says {} ({:?})", speech.line.key, speech.kind);
                        }
                        Ok(None) => {}
                        Err(why) => eprintln!("npc talk: {row:?} of {npc} not chosen: {why:?}"),
                    }
                }
                None => eprintln!("npc talk: the player class is unknown; {row:?} of {npc} not said"),
            },
            // The presenter's speech box ended the line: the Talk submenu shows again (classic).
            Action::NpcTalkDone { npc, .. } => {
                if self.npc_menu.speech_done(npc) {
                    self.sounds.npc_talk_end(npc);
                } else {
                    eprintln!("npc talk: end of a line of {npc} ignored (none said)");
                }
            }
            Action::NpcRevive { ticket, .. } => self.request_npc_revive(ticket, now)?,
            Action::NpcMenuChoose { npc, opened, entry: d2_gs::npc_menu::MenuEntry::IdentifyItems, .. } => {
                self.identify_all_at_cain(npc, opened)?;
            }
            // The Hire list keeps its own command.
            Action::NpcMenuChoose { entry, .. } if crate::wire::npc_rows::command_of(entry).is_some() => {
                let Some(command) = crate::wire::npc_rows::command_of(entry) else { return Ok(true) };
                match self.wire.command(&command, &self.world) {
                    Ok(message) => {
                        if let Err(e) = self.send_wire_command_message(&message) {
                            eprintln!("clientwire: could not send {message:?}: {e}");
                        }
                    }
                    Err(crate::wire::commands::Refusal::Local) => {} // The Hire row (local)
                    Err(why) => eprintln!("clientwire: {command:?} not sent: {why:?}"),
                }
            }
            // town: a pending quest reward row (Charsi's Imbue, Larzuk's Add Sockets, Anya's Personalize). The menu
            // closes without the 0x30 and the item slot window opens in its NPC mode; the window's submit is the 0x38
            // action 0, and its cancel or the server's 0x58 result ends the interaction (`wire::item_slot`).
            Action::NpcMenuChoose { npc, entry: entry @ (d2_gs::npc_menu::MenuEntry::Imbue
                | d2_gs::npc_menu::MenuEntry::AddSockets | d2_gs::npc_menu::MenuEntry::Personalize), .. } => {
                let record = self.world.npc_menu_record.clone();
                match self.npc_menu.choose_item_service(npc, entry, record.as_ref()) {
                    Ok(service) => {
                        if !self.wire.open_item_service(npc, service.entry) {
                            eprintln!("npc menu: {entry:?} of {npc}: the item window is busy; the interaction ends");
                            self.close_npc(npc)?;
                        }
                    }
                    Err(why) => eprintln!("npc menu: {entry:?} of {npc} not chosen: {why:?}"),
                }
            }
            // Act travel rows (Go East / Go West, Sail East / Sail West, Travel to Harrogath): the interaction ends
            // (client 0x30), then client 0x38 action 0 names the destination level.
            Action::NpcMenuChoose { npc, entry, .. }
                if self.npc_menu.open().is_some_and(|m| crate::wire::npc_rows::travel_level(m.class, entry).is_some()) =>
            {
                let menu = self.npc_menu.open().map(|m| (m.class, m.entries.contains(&entry)));
                let town = self.town_rows();
                match menu {
                    Some((class, listed)) if listed || town.travel == Some(entry) => {
                        let level = crate::wire::npc_rows::travel_level(class, entry).unwrap_or_default();
                        self.close_then_npc_action(npc, NpcAfterClose::travel(npc, level))?;
                    }
                    _ => eprintln!("npc menu: {entry:?} of {npc} not offered"),
                }
            }
            Action::NpcRespec { npc, .. } => {
                if self.town_rows().respec {
                    self.close_then_npc_action(npc, NpcAfterClose::respec(npc))?;
                } else {
                    eprintln!("npc menu: respec of {npc} not offered");
                }
            }
            Action::NpcMenuChoose { npc, entry, .. } => {
                use d2_gs::npc_menu::MenuEntry;

                let trade_actor = if matches!(entry, MenuEntry::Trade | MenuEntry::TradeRepair | MenuEntry::Gamble) {
                    let Some(actor) = self.npc_binding.confirmed_key(&self.world, &self.npc_menu) else { return Ok(true) };
                    Some(actor)
                } else {
                    None
                };
                match self.npc_menu.choose(npc, entry) {
                    Ok((npc, store)) => {
                        self.merchant.close();
                        self.vendor_trade_owner = None;
                        let command = MerchantCommand::Open { npc, mode: store.mode };
                        match self.session.send_merchant(&command) {
                            Ok(()) => {
                                self.merchant.open(npc, store.mode);
                                self.vendor_trade_owner = trade_actor.map(|actor| (actor, self.merchant.opens()));
                                self.merchant.set_repair(store.repair);
                            }
                            Err(e) => eprintln!("merchant: could not send {command:?}: {e}"),
                        }
                    }
                    Err(why) => eprintln!("npc menu: {entry:?} of {npc} not chosen: {why:?}"),
                }
            }
            Action::CancelItemTargeting => {
                self.inventory.clear_targeting();
            }
            Action::NpcMenuCancel { npc, .. } => {
                self.gamble_refresh = None;
                self.close_npc(npc)?;
            }
            Action::CloseVendor { npc, opened } => {
                self.gamble_refresh = None;
                match self.merchant.npc() {
                    Some(open) if open == npc && crate::merchant_trade::require_store_open(&self.merchant, opened).is_ok() => {
                        self.close_npc(npc)?;
                    }
                    open => eprintln!("merchant: close of {npc}/{opened} not sent (current NPC: {open:?})"),
                }
            }
            // Merchant requests (crate::merchant_trade): checked against the confirmed store, items and gold before
            // anything is written. Use `vendor_store_price` for purchases and gambles. A confirmed Buy dialog
            // sends the price it displayed. The server owns the charge, gold, stock and outcome (0x2A, item and stat updates).
            Action::VendorRefresh { npc } if gamble_refresh_on() => {
                self.request_gamble_refresh(npc)?;
            }
            Action::VendorBuy { .. } | Action::VendorSell { .. } | Action::VendorSellCursor { .. } | Action::VendorRepair { .. } | Action::VendorRepairItem { .. } | Action::VendorRepairAll { .. } | Action::VendorRefresh { .. } => {
                let buy_price = match action {
                    Action::VendorBuy { opened, item_id, shown, .. } => shown.or_else(|| self.vendor_store_price(opened, item_id)),
                    _ => None,
                };
                let request = if let Action::VendorSell { actor, opened, item_id, spawn, from } = action {
                    self.prepare_vendor_sale(actor, opened, item_id, spawn, from)
                } else if let Action::VendorSellCursor { actor, opened, item_id, spawn } = action {
                    self.prepare_vendor_cursor_sale(actor, opened, item_id, spawn)
                } else {
                    let facts = TradeFacts {
                        stock: &self.merchant,
                        items: &self.world.items,
                        gold: confirmed_gold(&self.world.hud.attributes, 14),
                        bank: confirmed_gold(&self.world.hud.attributes, 15),
                    };
                    match action {
                        Action::VendorBuy { npc, opened, item_id, tab, shift, asked, .. } => {
                            let click = crate::merchant_trade::BuyClick { quick: !asked, now };
                            self.trade.request_buy_clicked(npc, opened, item_id, tab, buy_price, shift, click, &facts)
                        }
                        Action::VendorRepairAll { actor, opened } => self.require_vendor_trade_offer(actor, opened)
                            .and_then(|()| self.trade.request_repair_all_clicked(actor.id.0, now, &facts)),
                        Action::VendorRepair { .. } => self.trade.repair_item(),
                        Action::VendorRepairItem { npc, opened, item_id, from } => crate::merchant_trade::require_store_open(facts.stock, opened)
                            .and_then(|()| self.trade.repair(npc, item_id, from, &facts)),
                        _ => self.trade.refresh(),
                    }
                };
                match request {
                    Ok(command @ (d2_gs::merchant_trade::TradeCommand::Sell { .. }
                        | d2_gs::merchant_trade::TradeCommand::RepairAll { .. })) => self.send_recoverable_trade(command, now)?,
                    Ok(command) => self.send_trade(command, now),
                    Err(why) => eprintln!("merchant: {action:?} not sent: {why:?}"),
                }
            }
            // The vendor's refusal box was dismissed (once per refusal): drop the notice only while that refusal is still
            // the open store's (`crate::merchant_trade::TradeDesk::dismiss`); the store stays open.
            Action::DismissTradeNotice { npc, opened, serial } => {
                let current = store_open(&self.merchant);
                match self.trade.notice(current) {
                    Some(notice) if current == Some(opened)
                        && self.merchant.npc() == Some(npc)
                        && notice.refusal_serial() == Some(serial) =>
                    {
                        self.trade.dismiss(current);
                    }
                    shown => eprintln!("merchant: notice dismissal of {npc} (refusal {serial}) ignored (shown: {shown:?})"),
                }
            }
            // Party screen requests (client 0x5E). The roster gate rechecks server state at the point of sending.
            Action::PartyInvite { .. } | Action::PartyAccept { .. } | Action::PartyCancel { .. } | Action::PartyLeave => { // + PartyCancel
                use d2_gs::party_roster::PartyAction;
                let now = self.now_ms();
                if self.party_requests.retire_unanswered(now) {
                    eprintln!("party: the last request had no roster answer (silent refusal); the gate reopens");
                }
                let roster = &self.world.party;
                let request = match action {
                    Action::PartyInvite { player } => self.party_requests.request(roster, PartyAction::Invite, player),
                    Action::PartyAccept { player } => self.party_requests.request(roster, PartyAction::Accept, player),
                    Action::PartyCancel { player } => self.party_requests.request(roster, PartyAction::Cancel, player),
                    Action::PartyLeave => self.party_requests.request_leave(roster),
                    _ => unreachable!(),
                };
                match request {
                    Ok(command) => {
                        if let Err(e) = self.session.send_party(&command) {
                            eprintln!("party: could not send {command:?}: {e}");
                            self.party_requests.cancel();
                        } else {
                            self.party_requests.written(now);
                        }
                    }
                    Err(why) => eprintln!("party: {action:?} not sent: {why:?}"),
                }
            }
            // c2s.5d.pending-refusal: a written request waits for the flags; an unanswered one reopens the gate
            // (`wire::party_answer`).
            Action::PartyLoot { player, allow } => {
                let now = self.now_ms();
                let request = crate::wire::party_answer::party_loot_request(
                    &mut self.party_loot_requests, &mut self.wire.loot_answer, &self.world.party, &self.session.flags,
                    player, allow, now,
                );
                match request {
                    Ok(command) => {
                        if let Err(e) = self.session.send_party_loot(command) {
                            eprintln!("party loot: could not send {command:?}: {e}");
                            self.party_loot_requests.cancel();
                            self.wire.loot_answer.clear();
                        } else {
                            self.wire.loot_answer.written(now);
                        }
                    }
                    Err(why) => eprintln!("party loot: {action:?} not sent: {why:?}"),
                }
            }
            Action::ChronicleReward { generation, kind, enabled } => {
                // matches_bank_mode above has checked the exact negotiated profile.
                #[cfg(d2r_world_host)]
                crate::chronicle::toggle(&mut self.session, generation, kind, enabled)?;
                #[cfg(not(d2r_world_host))]
                let _ = (generation, kind, enabled);
            }
            Action::SharedBank { opened, generation, action } => {
                #[cfg(d2r_world_host)]
                {
                    let current = shared_session::current().map(|(id, _, pending)| (id, pending));
                    let busy = self.inventory.busy() || self.belt.busy() || self.wire.item_use.waiting(now)
                        || self.inventory.cursor() != d2_gs::item_commands::Cursor::Empty
                        || self.world.items.cursor().is_some() || self.inventory.targeting().is_some()
                        || self.pending_onto_item.is_some() || self.weapon_swap.is_queued()
                        || self.ui.trading() || self.ui.pending().is_some() || self.trade.pending().is_some()
                        || self.cube_buttons.pending() || self.stash_guard.pending().is_some();
                    if shared_enabled(self.session.d2r_profile())
                        && self.stash_views.shared_ready(opened, generation)
                        && shared_matches(opened, generation, self.stash.opened(), self.world.in_town(), current, busy)
                    {
                        // False means stale or busy, never a request to stop the play loop.
                        let _ = shared_session::send_bank(generation, action, self.world.player_id, &self.world.items,
                            |request| self.session.send_shared_stash(request))?;
                    }
                }
                #[cfg(not(d2r_world_host))]
                let _ = (opened, generation, action);
            }
            Action::CloseStash { opened } => {
                use d2_gs::d2gs::StorageClose;
                match self.stash_guard.close(&self.stash_facts()) {
                    Ok(_) => {
                        if self.session.try_send_storage_close(StorageClose::Stash)? {
                            self.stash.close();
                            self.sync_stash_page();
                        } else {
                            self.stash.defer_close(opened);
                            eprintln!("stash: close write deferred before accepting any bytes");
                        }
                    }
                    Err(why) => eprintln!("stash: close not sent: {why:?}"),
                }
            }
            Action::CloseCube { opened } => {
                use d2_gs::d2gs::StorageClose;
                if self.cube.opened() != Some(opened) {
                    eprintln!("cube: close ignored, the displayed open changed");
                    return Ok(true);
                }
                match self.cube_buttons.prepare_close(&self.cube_facts()) {
                    Ok(_) => {
                        if self.session.try_send_storage_close(StorageClose::Cube)? {
                            self.cube_buttons.close_written();
                            self.cube.close();
                            self.sync_stash_page();
                        } else {
                            self.cube.defer_close(opened);
                            eprintln!("cube: close write deferred before accepting any bytes");
                        }
                    }
                    Err(why) => eprintln!("cube: close not sent: {why:?}"),
                }
            }
            // Transmute sends 0x4F with action 24. `CubeButtons::tick` checks the cube page for completion.
            // Retail D2R parity remains unverified.
            Action::CubeTransmute => {
                let facts = self.transmute_facts();
                match self.cube_buttons.transmute_polished(&facts, &self.world.items, now, cube_belt_polish_on()) {
                    Ok(command) => {
                        if let Err(e) = self.session.send_cube(&command) {
                            eprintln!("cube: could not send {command:?}: {e}");
                            self.cube_buttons.send_failed();
                        }
                    }
                    Err(why) => eprintln!("cube: transmute not sent: {why:?}"),
                }
            }
            // Both move the carried gold: one gold request at a time (module note).
            Action::StashWithdraw { .. } | Action::StashDeposit { .. } if matches!(self.ui.pending(), Some(UiCommand::DropGold { .. })) => {
                eprintln!("stash: {action:?} ignored, a gold drop is still waiting for the server");
            }
            Action::StashWithdraw { opened, amount } | Action::StashDeposit { opened, amount } => {
                if self.stash.opened() != Some(opened) {
                    eprintln!("[stash-gold] {action:?} ignored, stash open {:?} does not match {opened}", self.stash.opened());
                    return Ok(true);
                }
                if self.stash_gold_pair.awaiting(now) {
                    eprintln!("[stash-gold] {action:?} ignored, previous transfer still awaiting paired carried gold update");
                    return Ok(true);
                }
                let facts = self.stash_facts();
                let request = match action {
                    Action::StashWithdraw { .. } => self.stash_guard.withdraw(amount, &facts, now),
                    _ => self.stash_guard.deposit(amount, &facts, now),
                };
                match request {
                    Ok(command) => {
                        self.stash_gold_pair.on_started(facts.gold);
                        if let Err(e) = self.session.send_stash(&command) {
                            eprintln!("stash: could not send {command:?}: {e}");
                            self.stash_guard.cancel();
                            self.stash_gold_pair.clear();
                        }
                    }
                    Err(why) => eprintln!(
                        "[stash-gold] {action:?} not sent: {why:?} (carried={:?}, bank={:?}, level={:?})",
                        facts.gold, facts.gold_bank, facts.level
                    ),
                }
            }
            Action::AddSkillPoint(skill) => {
                let cost_state = crate::skill_requirements::LiveCostState { skills: &self.world.skills, attributes: &self.world.hud.attributes };
                let req = match self.skill_rules.as_ref().map(|t| t.requirements(skill, &cost_state)) {
                    Some(Ok(req)) if SkillSession::current().allows_class(req.class) => req,
                    Some(Ok(_)) => return Ok(true),
                    Some(Err(why)) => {
                        eprintln!("skills: add point to skill {skill} not sent, its requirements are unavailable: {why:?}");
                        return Ok(true);
                    }
                    None => {
                        eprintln!("skills: add point to skill {skill} not sent, no skill requirements table");
                        return Ok(true);
                    }
                };
                match self.world.skills.request_skill_point(skill, &req, now) {
                    Ok(command) => {
                        if let Err(e) = self.session.send_skill_point(&command) {
                            eprintln!("skills: could not send {command:?}: {e}");
                            self.world.skills.cancel();
                        }
                    }
                    Err(why) => eprintln!("skills: add point to skill {skill} not sent: {why:?}"),
                }
            }
            // The snapshot may predate a charge use, unequip or weapon switch. Recheck the exact source before 0x3C.
            Action::SelectSkill { side, skill, source, weapon_set, owner } => {
                use d2_gs::skill_casts::CastHand;
                let session = SkillSession::current();
                if !session.allows_class(self.world.hud.class) || !session.allows_hand(self.skill_rules.as_ref(), skill, side) {
                    return Ok(true);
                }
                let selected_hand = match side {
                    SkillSide::Left => CastHand::Left,
                    SkillSide::Right => CastHand::Right,
                };
                if self.fire_bolt_hold.as_ref().is_some_and(|hold| hold.gesture.kind.hand() == selected_hand) {
                    self.fire_bolt_hold = None;
                    if selected_hand == CastHand::Right {
                        self.melee.clear_rmb_ground_walk();
                    }
                }
                if selected_hand == CastHand::Left {
                    self.end_left_ground_hold(now);
                }
                if !selection_owner_is_current(&self.world, owner) {
                    eprintln!("skills: select skill {skill} ignored, the local hero assignment changed");
                    return Ok(true);
                }
                if !charged_skills::selection_is_current(&self.world, &self.ui, weapon_set) {
                    eprintln!("skills: select skill {skill} ignored, the selected weapon set changed or is switching");
                    return Ok(true);
                }
                let skills = &self.world.skills;
                let Some(player) = self.player.filter(|_| skills.list_received()) else {
                    eprintln!("skills: select skill {skill} not sent, the skill list has not arrived");
                    return Ok(true);
                };
                let hand = match side {
                    SkillSide::Left => SkillHand::Left,
                    SkillSide::Right => SkillHand::Right,
                };
                let command = match source {
                    Some(owner) if !self.inventory.busy() => {
                        charged_skills::select(&self.world.items, player, hand, skill, owner)
                    }
                    Some(_) => None,
                    None => {
                        let own_ok = own_skill_selectable(&self.world, self.skill_rules.as_ref(), session, skill, || {
                            self.item_granted_any(skill)
                        });
                        own_ok.then_some(Command::SelectSkill {
                            id: skill,
                            hand,
                            source: u32::MAX,
                        })
                    }
                };
                if command.is_none() && source.is_none() {
                    eprintln!("skills: skill {skill} state {:?}", skills.skill(skill));
                }
                if let Some(command) = command {
                    if let Err(e) = self.session.send(command) {
                        eprintln!("skills: could not send {command:?}: {e}");
                    } else {
                        self.save_character_bindings(Some((side, skill, source)));
                    }
                } else {
                    eprintln!("skills: select skill {skill} not sent, source {source:?} is unavailable");
                }
            }
            // A cast press (`crate::casts` flow): checked, written, then presented.
            Action::Cast { hand, aim, stand } => self.cast(hand, aim, stand, now, false),
            Action::FriendlyPointerCast(press) => self.friendly_pointer_cast(press, now),
            Action::PointerCast(press) => {
                use crate::casts::{PointerDispatch, PointerHoldKind, active_skill_costs, targets_corpse};
                use d2_gs::skill_casts::CastRepeat;
                let gesture = press.fire_bolt_gesture.filter(|hold| {
                    hold.kind != PointerHoldKind::RightFireBallGround
                        || (PointerHoldKind::from_press(&press) == Some(hold.kind)
                            && self.pointer_hold_context(*hold))
                });
                if let Some(hold) = gesture
                    && hold.kind.unit_bound().is_some()
                    && {
                        let is_generic = left_unit_click_fix_on()
                            && matches!(
                                hold.kind,
                                PointerHoldKind::LeftGeneric { .. } | PointerHoldKind::RightGeneric { .. }
                            );
                        let level_mismatch = !is_generic && self.world.current_level() != hold.level;
                        let source_mismatch = !(is_generic && crate::casts::charged_cast_on())
                            && match hold.kind.hand() {
                                d2_gs::skill_casts::CastHand::Left => self.world.hud.left_skill_source.is_some(),
                                d2_gs::skill_casts::CastHand::Right => self.world.hud.right_skill_source.is_some(),
                            };
                        !selection_owner_is_current(&self.world, Some(hold.owner))
                            || !charged_skills::selection_is_current(&self.world, &self.ui, hold.weapon_set)
                            || level_mismatch
                            || source_mismatch
                    }
                {
                    return Ok(true);
                }
                use d2_gs::skill_casts::CastHand;
                let current_skill = match press.hand {
                    CastHand::Left => self.world.hud.left_skill,
                    CastHand::Right => self.world.hud.right_skill,
                };
                let corpse = targets_corpse(active_skill_costs(), current_skill);
                let item_target = crate::casts::targets_item(active_skill_costs(), current_skill);
                if self.movement.life == movement::LifeState::Alive {
                    let dispatch = press.route_pointer_with_item(current_skill, &self.pointer, &self.world, corpse, item_target);
                    if movement::move_trace_on() {
                        eprintln!("move: pointer-dispatch ms={now} hand={:?} captured_skill={:?} current_skill={current_skill:?} same_world={} dispatch={dispatch:?} cast_hold_edge={:?}",
                            press.hand, press.skill, press.world == self.pointer.identity(), gesture.map(|g| g.edge));
                    }
                    match dispatch {
                        PointerDispatch::Cast(aim) => {
                            self.fire_bolt_hold = None;
                            self.melee.clear_rmb_ground_walk();
                            self.end_left_ground_hold(now);
                            // Prevent rapid discrete clicks
                            // from emitting overlapping C2S packets / cast animations / sounds during an active cast
                            // cycle for ANY non-repeat skill (Teleport, Inner Sight, Nova, Valkyrie, etc.); if the
                            // player keeps holding RMB, arm the continuous hold to fire right when the lock expires.
                            let skill_is_repeat = current_skill.is_some_and(|s| self.casts.repeat(s));
                            let locked_until = if current_skill.is_some_and(is_retail_teleport)
                                && press.hand == CastHand::Right
                                && crate::casts::teleport_hold_on()
                                && now < self.teleport_lock_until
                            {
                                Some(self.teleport_lock_until)
                            } else if crate::casts::all_skills_hold_on()
                                && !skill_is_repeat
                                && now < self.cast_lock_until
                            {
                                Some(self.cast_lock_until)
                            } else {
                                None
                            };
                            if let Some(until) = locked_until {
                                if movement::move_trace_on() {
                                    eprintln!("input: cast locked skill={current_skill:?} ms={now} until={until} remaining={} ms",
                                        until - now);
                                }
                                if let Some(gesture) = gesture
                                    && matches!(
                                        gesture.kind,
                                        PointerHoldKind::RightTeleport
                                            | PointerHoldKind::RightGeneric { .. }
                                            | PointerHoldKind::LeftGeneric { .. }
                                            | PointerHoldKind::RightFireBolt
                                            | PointerHoldKind::RightFireBallGround
                                    )
                                    && self.pointer_hold_context(gesture)
                                {
                                    let wake = if self.casts.has_delay(gesture.kind.skill()) {
                                        until.max(self.skill_delay_until)
                                    } else {
                                        until
                                    };
                                    self.fire_bolt_hold = Some(crate::casts::ActiveFireBoltHold {
                                        gesture,
                                        weapons: self.fire_bolt_weapons(),
                                        cadence: crate::casts::FireBoltCadence::at(wake),
                                    });
                                }
                                return Ok(true);
                            }
                            let mut aim = aim;
                            if self.melee.continuous_melee_attack()
                                && press.hand == CastHand::Right
                                && !press.stand
                                && let crate::casts::CastAim::Point { x, y } = aim
                                && let Some(skill) = current_skill
                                && self.is_rmb_melee_walk_skill(skill)
                                && !crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now))
                            {
                                let cursor = d2_gs::d2gs::Position { x, y };
                                if let Some(unit_id) = self.acquire_melee_target(cursor, now) {
                                    aim = crate::casts::CastAim::Unit { unit_type: crate::casts::UNIT_MONSTER, unit_id };
                                } else if self.rmb_melee_walk_eligible(skill) {
                                    let run = press.run.unwrap_or(self.approach.run);
                                    self.rmb_melee_ground_walk(cursor, run, now, true);
                                    if let Some(gesture) = gesture
                                        && self.pointer_hold_context(gesture)
                                    {
                                        self.fire_bolt_hold = Some(crate::casts::ActiveFireBoltHold {
                                            gesture,
                                            weapons: self.fire_bolt_weapons(),
                                            cadence: crate::casts::FireBoltCadence::after_send(now, melee_approach::CLIENT_TICK_MS),
                                        });
                                    }
                                    return Ok(true);
                                }
                            }
                            let bash_target = press.target.zip(press.bash_run);
                            self.melee.press_run(press.run);
                            // A Fire Ball unit tap released before this drain is still bounded like the armed press.
                            let hold_press = gesture.map(|hold| hold.kind)
                                .or_else(|| PointerHoldKind::from_press(&press).filter(|kind| kind.unit_bound().is_some()))
                                .map(|kind| (kind, CastRepeat::Press));
                            let cast = self.cast_command(press.hand, aim, press.stand, now, true, hold_press, bash_target);
                            if let (Some(gesture), Some((cast, sent_at))) = (gesture, cast) {
                                self.arm_fire_bolt(gesture, cast, sent_at);
                                if self.melee.continuous_melee_attack()
                                    && self.fire_bolt_hold.as_ref().is_some_and(|h| h.gesture == gesture)
                                {
                                    self.melee.attach_written_hold(gesture, false);
                                }
                            } else if cast.is_none()
                                && self.melee.continuous_melee_attack()
                                && let Some(gesture) = gesture
                                && self.melee.has_pending_for(press.hand, gesture.kind.skill())
                            {
                                self.melee.attach_hold(gesture, false);
                                if self.pointer_hold_context(gesture) {
                                    self.fire_bolt_hold = Some(crate::casts::ActiveFireBoltHold {
                                        gesture,
                                        weapons: self.fire_bolt_weapons(),
                                        cadence: crate::casts::FireBoltCadence::after_send(now, melee_approach::CLIENT_TICK_MS),
                                    });
                                }
                            }
                            if let Some(gesture) = press.left_ground_gesture
                                && press.hand == CastHand::Left
                                && matches!(aim, crate::casts::CastAim::Point { .. })
                                && cast.is_some_and(|(cast, _)| cast.skill == u32::from(gesture.skill))
                                && self.left_ground_context(gesture)
                                && self.cast_feed.as_ref().and_then(|feed| feed.left_ground_gesture()) == Some(gesture)
                            {
                                self.left_ground_hold = Some(gesture);
                            }
                        }
                        PointerDispatch::Move(target, run) => {
                            return self.on_action(Action::Move { target, run });
                        }
                        PointerDispatch::Ignore => {}
                    }
                } else if movement::move_trace_on() {
                    eprintln!("move: pointer-dispatch ms={now} hand={:?} reason=life-gate life={:?}", press.hand, self.movement.life);
                }
            },
            // A catalogue client message (`crate::wire::commands`), checked against the
            // confirmed state, then sent; the server answers.
            // A hovered world object; a live door sends 0x3D at most every 500 ms (`door_pick`).
            Action::Wire(crate::wire::commands::WireCommand::HoverObject { key }) => {
                let now = self.now_ms();
                if let Some(door) = self.pointer.door_hover(key, now) {
                    let command = crate::wire::commands::WireCommand::DoorHover { door };
                    match self.wire.command(&command, &self.world) {
                        Ok(message) => {
                            if let Err(e) = self.session.send_message(&message) {
                                eprintln!("clientwire: could not send {message:?}: {e}");
                            }
                        }
                        Err(why) => eprintln!("clientwire: {command:?} not sent: {why:?}"),
                    }
                }
            }
            Action::Wire(crate::wire::commands::WireCommand::CainIdentify) => {
                eprintln!("npc menu: Identify Items requires a current Cain menu row");
            }
            Action::Wire(crate::wire::commands::WireCommand::ResurrectMerc) => {
                eprintln!("npc menu: Resurrect requires a current revive row");
            }
            // NET.client-wiring.c2s.44: the item slot's accept or cancel is written or the slot stays as it was.
            Action::Wire(command @ (crate::wire::commands::WireCommand::SlotAccept | crate::wire::commands::WireCommand::SlotCancel)) => {
                let before = self.wire.item_slot.clone();
                match self.wire.command(&command, &self.world) {
                    Ok(message) => {
                        if let Err(e) = self.send_wire_command_message(&message) {
                            eprintln!("clientwire: could not send {message:?}: {e}");
                            self.wire.item_slot_unsent(before);
                        }
                    }
                    Err(crate::wire::commands::Refusal::Local) => {}
                    Err(why) => eprintln!("clientwire: {command:?} not sent: {why:?}"),
                }
            }
            // c2s.5d.pending-refusal: a squelch / hostile toggle waits for the flags after its complete write; a failed
            // write or an unanswered toggle reopens the gate (`wire::party_answer`).
            Action::Wire(command @ crate::wire::commands::WireCommand::Relation { .. }) => {
                let now = self.now_ms();
                match self.wire.relation_command(&command, &self.world, now) {
                    Ok(message) => match self.send_wire_command_message(&message) {
                        Ok(()) => self.wire.relation_written(now),
                        Err(e) => {
                            eprintln!("clientwire: could not send {message:?}: {e}");
                            self.wire.relation_unsent();
                        }
                    },
                    Err(why) => eprintln!("clientwire: {command:?} not sent: {why:?}"),
                }
            }
            Action::Wire(command) => match self.wire.command(&command, &self.world) {
                Ok(message) => {
                    if matches!(command, crate::wire::commands::WireCommand::Trade(_)) {
                        self.sync_stash_page();
                    }
                    if let Err(e) = self.send_wire_command_message(&message) {
                        eprintln!("clientwire: could not send {message:?}: {e}");
                    } else if let crate::wire::commands::WireCommand::Phrase(sound) = command {
                        // Local fallback for Numpad 0..=7 emotes (`C2S 0x3F`); deduplicated cleanly by `VOICE_REPEAT`
                        // when the server echoes `S2C 0x2C`.
                        if let Some(own) = self.player {
                            self.sounds.unit_event(0, own, sound, Some(own), self.world.hud.class);
                        }
                    }
                }
                Err(crate::wire::commands::Refusal::Local) => {} // Local hire list commands
                Err(why) => eprintln!("clientwire: {command:?} not sent: {why:?}"),
            },
            Action::SetDifficultyScaling(scaling) => {
                self.send_difficulty_scaling(scaling);
            }
            Action::SetContinuousMeleeAttack(enabled) => {
                self.melee.set_continuous_melee_attack(enabled);
                if !enabled {
                    let was_walking = self.melee.clear_rmb_ground_walk();
                    self.melee.clear_pending_hold();
                    if was_walking {
                        self.fire_bolt_hold = None;
                    }
                }
            }
            Action::CastHeld(step) => self.cast_held(step, now),
            Action::BindHotkey { slot, side, skill, source } => {
                let granted = source.is_none() && self.item_granted_any(skill);
                let bound = Self::bind_hotkey(
                    &mut self.world, self.player, self.skill_rules.as_ref(), SkillSession::current(), slot,
                    presentation::SkillHotkey { side, skill, source }, granted, |message| self.session.send_message(message),
                );
                if bound {
                    self.save_character_bindings(None);
                }
            }
        }
        self.wire.observe_hire_menu(&self.world, &self.npc_menu);
        Ok(true)
    }

    /// Send a monster difficulty scaling change (`/players 1..8` or automatic actual-player-count
    /// scaling) to the game server.
    ///
    /// On native D2R sessions with `CAP_DIFFICULTY_SCALING` (`0xE8`), writes the native packet
    /// directly via [`Session::send_difficulty_scaling`]. On legacy 1.14d servers, falls back to
    /// C2S `0x15` (`/players ...`).
    fn send_difficulty_scaling(&mut self, scaling: crate::wire::chat_input::PlayersScaling) {
        self.difficulty_scaling = Some(scaling);
        match mod_packets_bridge::route_difficulty_scaling(
            self.session.d2r_profile(),
            scaling.custom_count(),
        ) {
            mod_packets_bridge::DifficultyScalingRoute::NativePacket(custom) => {
                if let Err(e) = self.session.send_difficulty_scaling(custom) {
                    eprintln!("clientwire: could not send native difficulty scaling {scaling:?}: {e}");
                }
            }
            mod_packets_bridge::DifficultyScalingRoute::LegacyChat => {
                let command = scaling.wire_chat_command();
                match self.wire.command(&command, &self.world) {
                    Ok(message) => {
                        if let Err(e) = self.send_wire_command_message(&message) {
                            eprintln!("clientwire: could not send difficulty scaling {scaling:?}: {e}");
                        }
                    }
                    Err(why) => eprintln!("clientwire: difficulty scaling {scaling:?} not sent: {why:?}"),
                }
            }
        }
    }

    fn confirm_npc_quest_text(&mut self, npc: u32, offer: u32, message: u16) {
        match self.world.quest_texts.confirm(npc, offer, message) {
            Ok(command) => self.send_quest_message_and_refresh(&command),
            Err(why) => eprintln!("quests: quest message {message} of {npc} not sent: {why:?}"),
        }
    }

    fn confirm_object_scroll(&mut self, object: u32, offer: u32, message: u16) {
        match self.object_scroll_owner.confirm(self.world.quest_texts.offer(), object, offer, message) {
            Ok(command) => self.send_quest_message_and_refresh(&command),
            Err(why) => eprintln!("quests: object scroll {message} of {object} not sent: {why:?}"),
        }
    }

    fn send_quest_message_and_refresh(&mut self, command: &d2_gs::quest_status::QuestMessage) {
        if let Err(e) = self.session.send_quest_message(command) {
            eprintln!("quests: could not send {command:?}: {e}");
            return;
        }
        let now = self.now_ms();
        if self.quest_views.request_quest_data(&self.world, now)
            && let Err(e) = self.session.send(Command::RequestQuestData)
        {
            self.quest_views.request_not_sent();
            eprintln!("quests: could not send the quest data request: {e}");
        }
    }

    /// The classic client's own refusal voice line of a cast it does not send (not in town, need
    /// mana: `casts::CastRefusal::voice`), through the player sound events (the voice is gated against a repeat).
    fn weapon_skill_availability(&self) -> crate::casts::WeaponSkillAvailability {
        let switching = self.ui.pending() == Some(UiCommand::SwapWeaponSets);
        self.casts.weapon_skills(&self.world.items, switching)
    }

    fn check_cast_equipment(&self, cast: crate::casts::PlannedCast) -> Result<crate::casts::PlannedCast, crate::casts::CastRefusal> {
        // Weapon-dependent missile ports (Attack 0, Multiple Shot 12, Strafe 26, Double Throw 140)
        // read confirmed hand weapons; melee: Throw 2 reads the held throwing potion (throw).
        #[cfg(feature = "world")]
        if matches!(cast.skill, 0 | 2 | 12 | 140) || (cast.skill == 26 && d2r_assets::skill_identity::retail(26)) {
            let [right, left] = crate::casts::hand_weapon_codes(&self.world.items);
            d2r_render::classfx::double_throw::set_arms(right.as_deref(), left.as_deref());
        }
        #[cfg(feature = "world")]
        {
            let [any, thrown] = self.world.resistance.pierce(&self.world.hud.attributes, &self.world.items, self.world.hud.class);
            d2r_render::classfx::double_throw::set_pierce(None, any, thrown);
        }
        if self.weapon_skill_availability().blocks(cast.skill) {
            return Err(crate::casts::CastRefusal::WeaponEquipment(cast.skill));
        }
        Ok(cast)
    }

    fn refusal_voice(&mut self, why: &crate::casts::CastRefusal) {
        if let (Some(event), Some(own)) = (why.voice(), self.world.player_id) {
            if self.movement_script.is_some() {
                eprintln!("casts: refusal voice event {event} for {why:?} (test driver log)");
            }
            self.sounds.unit_event(0, own, event, Some(own), self.world.hud.class);
        }
    }

    /// Play class voice + push HUD message log feedback for Horadric Cube refusals.
    fn cube_refusal_feedback(&mut self, why: crate::cube_actions::CubeMoveRejected, now: u64) {
        use crate::cube_actions::CubeMoveRejected as R;
        let (event, msg) = match why {
            R::TheCube => (19u16, Some("You cannot place the Horadric Cube inside itself.")),
            R::OutOfGrid | R::Overlaps(_) => (23u16, Some("Not enough room in the Horadric Cube.")),
            _ => (0u16, None),
        };
        if event != 0 && let Some(own) = self.world.player_id {
            self.sounds.unit_event(0, own, event, Some(own), self.world.hud.class);
        }
        if let Some(text) = msg {
            self.wire.log.push_local_notice(text, 1, now);
            self.wire.bump_for_notice();
        }
    }

    /// The local hero's `stsounddelay` inputs (`cast_sounds` "Start sound delay"): arm weapons,
    /// confirmed `attackrate` (stat 68 including Burst of Speed, Fanaticism, Frenzy, Werewolf, Decrepify, Holy Freeze)
    /// and total faster attack rate (stat 93) of the Advanced Stats totals.
    fn start_delay(&self) -> Option<crate::cast_sounds::StartDelay> {
        let w = &self.world;
        let ias = w.resistance.stat_totals(&w.hud.attributes, &w.items, w.hud.class).iter().find(|(s, _)| *s == 93).map_or(0, |&(_, v)| v);
        let attackrate = w
            .resistance
            .attack_rate(&w.hud.attributes, &w.items, w.hud.class)
            .or_else(|| w.hud.attributes.get(&68).and_then(|&v| i32::try_from(v).ok()));
        crate::cast_sounds::hero_delay(&w.items, attackrate, ias)
    }

    /// Local hero's `HeroAnimContext` (COF weapon class + live
    /// skill-state `attackrate` stat 68, `other_animrate` stat 69, IAS stat 93 and FCR stat 105) for animation timing.
    fn anim_context(&self) -> crate::cast_sounds::HeroAnimContext {
        let w = &self.world;
        let totals = w.resistance.stat_totals(&w.hud.attributes, &w.items, w.hud.class);
        let ias = totals.iter().find(|(s, _)| *s == 93).map_or(0, |&(_, v)| v);
        let fcr = totals.iter().find(|(s, _)| *s == 105).map_or(0, |&(_, v)| v);
        let attackrate = w
            .resistance
            .attack_rate(&w.hud.attributes, &w.items, w.hud.class)
            .or_else(|| w.hud.attributes.get(&68).and_then(|&v| i32::try_from(v).ok()));
        let other_anim_rate = w.resistance.other_anim_rate(&w.hud.attributes, &w.items, w.hud.class).unwrap_or(100);
        let ctx = crate::cast_sounds::hero_anim_context_for_class(&w.items, w.hud.class, attackrate, ias, fcr);
        crate::cast_sounds::HeroAnimContext { other_anim_rate, ..ctx }
    }

    /// melee: the host scales attack clips and held sequences by these rates.
    fn note_attack_rate(&self) {
        #[cfg(feature = "world")]
        {
            let ctx = self.anim_context();
            let rates = d2r_render::attack::AttackRates { attack: ctx.attack_rate, other_anim: ctx.other_anim_rate };
            d2r_render::attack::note_local_attack_rate(Some(rates));
        }
    }

    #[cfg(feature = "world")]
    fn echo_ticket(&self, sent: std::time::Instant) -> Option<crate::casts::EchoTicket> {
        use crate::casts::{EchoSource, EchoTicket};
        let hero = crate::connected_movement::ConfirmedHero::read(&self.world, self.pointer.identity())?;
        if hero.class != 7 || self.movement.life != movement::LifeState::Alive {
            return None;
        }
        let assignment = self.world.hud.skill_owner?.generation_for(hero.player)?;
        let worn = movement::others::worn_of(&self.world.items, hero.player);
        let motion = self.movement.view(self.started);
        Some(EchoTicket {
            source: EchoSource { hero, assignment, placement: motion.placement_epoch, hands: EchoSource::hands(&worn) },
            revision: self.world.items.revision(),
            sent,
            moving: motion.moving || motion.path.is_some(),
        })
    }

    fn presented_cast(&self, planned: &crate::casts::PlannedCast, _from_hold: bool) -> crate::casts::PresentedCast {
        // Every cast notes the rate, because every
        // attack-rate and sequence skill reads it (`skill_attack_timing`); SC casts ignore it.
        self.note_attack_rate();
        let world = &self.world;
        // Supply confirmed FCR to ALL caster skills so every SC skill's cast animation cadence
        // and release point follow its AnimData SC breakpoint (never waiting for unscaled HD clip or cast overlay).
        let faster_cast_rate = world
            .resistance
            .faster_cast_rate(&world.hud.attributes, &world.items, world.hud.class);
        // Every warcry with the installed client ring (Howl, Shout, Battle Cry, Battle Orders, War Cry,
        // Battle Command) carries the local owner; the host releases each ring at the class cast marker.
        let local_war_cry = crate::casts::WARCRY_RINGS.contains(&planned.skill)
            .then(|| self.presented_war_cry(planned.command.hand, planned.skill)).flatten();
        // Record the confirmed level for every local cast. Ring speed (do func 25) and arrow, bolt
        // and blade counts depend on it.
        #[cfg(feature = "world")]
        {
            let level = local_cast_skill_level(
                &self.casts,
                world,
                SkillSession::current(),
                planned.command.hand,
                planned.skill,
            );
            d2r_render::world_frame::note_local_skill_level(u32::from(planned.skill), level);
        }
        // Echoing Strike (388) calc5 scales projectile count from Mirrored Blades (392) hard points.
        #[cfg(feature = "world")]
        if planned.skill == 388 {
            let mb_hard = world.skills.skill(392).and_then(|s| match s.hard {
                d2_gs::skill_packets::HardRank::Known(r) => Some(r),
                _ => None,
            });
            d2r_render::world_frame::note_echo_synergy(mb_hard);
        }
        // Enhanced Entropy is passive. Its effective level sets the cloud
        // duration and never arrives as a separate local cast.
        #[cfg(feature = "world")]
        if planned.skill == 399 {
            d2r_render::world_frame::note_local_skill_level(397, warlock_effect_level(&self.casts, world, SkillSession::current(), 397));
        }
        // Pass the typed target so Enchant swirls appear on the selected mercenary or ally.
        #[cfg(feature = "world")]
        if planned.skill == 52 && d2r_assets::skill_identity::retail(52) {
            let target = match planned.command.target {
                d2_gs::skill_casts::CastTarget::Unit { unit_type, unit_id } => Some((unit_type as u8, unit_id)),
                d2_gs::skill_casts::CastTarget::Point { .. } => None,
            };
            d2r_render::world_frame::note_enchant_target(target);
        }
        crate::casts::PresentedCast {
            skill: u32::from(planned.skill),
            target_subtile: self.grim_ward_spot(planned).unwrap_or(planned.target_subtile),
            faster_cast_rate,
            held_fire_bolt: false,
            local_war_cry,
        }
    }

    /// A written Leap (132) / Leap Attack (143) of the local Barbarian: the drawn flight through the
    /// movement lane (`MovementLane::leap`) and the landing point (subtiles) the presented cast faces and times.
    fn leap_written(&mut self, planned: &crate::casts::PlannedCast, now: u64) -> LeapDraw {
        use crate::casts::{leap_lift_ms, LEAP, LEAP_ATTACK};
        if !matches!(planned.skill, LEAP | LEAP_ATTACK)
            || !d2r_assets::skill_identity::retail(u32::from(planned.skill))
            || self.world.hud.class != Some(4)
            || !leap_on()
        {
            return LeapDraw::Cast;
        }
        let Some(server) = self.world.position else { return LeapDraw::Cast };
        // Start the flight at the drawn hero because the last 0x96 can lag behind a runner.
        // With `D2R_MOVE_STRICT=0`, use the server position.
        let origin = self.movement.predicted(now).filter(|_| movement::strict_sync_on()).map_or(server, |d| {
            let mut own = server;
            own.x = d[0].round().clamp(0., 65_535.) as u16;
            own.y = d[1].round().clamp(0., 65_535.) as u16;
            own
        });
        let level = crate::casts::exact_level(&self.world.skills, planned.skill);
        // Aim Leap Attack at the monster's current position and attack in place within melee reach.
        // Keep the written point for unknown targets. `D2R_LEAP_ATTACK_LANDING=0` always draws a flight to it.
        let mut aim = planned.target_subtile;
        if planned.skill == LEAP_ATTACK
            && crate::casts::leap_attack_landing_on()
            && let d2_gs::skill_casts::CastTarget::Unit { unit_id, .. } = planned.command.target
            && self.world.monsters.get(d2_gs::monsters::ServerUnitId(unit_id)).is_some()
        {
            match self.whirlwind_unit_aim(unit_id, now) {
                Some(unit) => aim = [f32::from(unit.x), f32::from(unit.y)],
                None => {
                    // Show Attack (skill 0, player mode 7) in place. `D2R_LEAP_MELEE_ATTACK=0` keeps the leap clip.
                    eprintln!("casts: leap attack at monster {unit_id} in melee reach: the server attacks in place (Attack, mode 7), no flight drawn");
                    return if leap_melee_attack_on() { LeapDraw::MeleeAttack } else { LeapDraw::Cast };
                }
            }
        }
        let mut landing = crate::casts::leap_landing(crate::casts::active_skill_costs(), planned.skill, origin, aim, level);
        if planned.skill == LEAP_ATTACK && crate::casts::leap_attack_landing_on() && crate::casts::leap_attack_check_on() {
            match self.leap_attack_checked(origin, landing) {
                Some(l) => landing = l,
                None => return LeapDraw::Cast,
            }
        }
        match self.movement.leap(landing, self.world.player_id, Some(server), now, leap_lift_ms()) {
            Ok(()) => {
                eprintln!("casts: leap {} from ({}, {}) to ({}, {}) level {level:?}", planned.skill, origin.x, origin.y, landing.x, landing.y);
                LeapDraw::Flight([f32::from(landing.x), f32::from(landing.y)])
            }
            Err(why) => {
                eprintln!("casts: leap {} flight not drawn: {why:?}", planned.skill);
                LeapDraw::Cast
            }
        }
    }

    /// The Leap Attack landing the server would use (`leap_attack_server_check` on the plan grid with the
    /// unit presence of the other players and the monsters the client knows), or None when the server would refuse
    /// it (the hero then stays until the server's position arrives). Without a plan grid only the town and reach
    /// checks run.
    fn leap_attack_checked(&self, origin: d2_gs::d2gs::Position, landing: d2_gs::d2gs::Position) -> Option<d2_gs::d2gs::Position> {
        use crate::casts::{leap_attack_server_check, LeapRefusal};
        use grim_ward_spot::{Presence, monster_presence};
        let at = |p: d2_gs::d2gs::Position| [i64::from(p.x), i64::from(p.y)];
        let refuse = |why: LeapRefusal| {
            eprintln!("casts: leap attack from ({}, {}) to ({}, {}): {why:?}, the server refuses or lands elsewhere; no flight drawn (SKILL_FindTeleportPosition)", origin.x, origin.y, landing.x, landing.y);
            None
        };
        let in_town = self.movement.in_town();
        let Some(plan) = self.movement.planner.as_ref() else {
            let (h, l) = (at(origin), at(landing));
            if in_town {
                return refuse(LeapRefusal::Town);
            }
            if (l[0] - h[0]).abs() >= 100 || (l[1] - h[1]).abs() >= 100 {
                return refuse(LeapRefusal::TooFar);
            }
            return Some(landing);
        };
        let o = plan.origin;
        let cell = |p: d2_gs::d2gs::Position| [i64::from(p.x) - o[0], i64::from(p.y) - o[1]];
        let players = self.movement.players.units.values()
            .filter(|u| Some(u.id) != self.world.player_id && u.life == movement::others::OtherLife::Alive && u.corpse_of.is_none())
            .map(|u| (u.confirmed, Presence::Small));
        let monsters = self.world.monsters.units().filter(|u| u.alive())
            .map(|u| (u.position, monster_presence(u.class.size_x, u.class.pet_presence, u.class.base_class)));
        let mut occupied = std::collections::HashSet::new();
        for (p, presence) in players.chain(monsters) {
            let [x, y] = cell(p);
            match presence {
                Presence::None => {}
                Presence::Small => {
                    occupied.insert((x, y));
                }
                Presence::Big => occupied.extend([(0, 0), (-1, 0), (1, 0), (0, -1), (0, 1)].map(|(dx, dy)| (x + dx, y + dy))),
            }
        }
        match leap_attack_server_check(&plan.grid, cell(origin), cell(landing), &occupied, in_town) {
            Ok(c) => {
                let moved = d2_gs::d2gs::Position { x: (c[0] + o[0]).clamp(0, 65_535) as u16, y: (c[1] + o[1]).clamp(0, 65_535) as u16 };
                if moved != landing {
                    eprintln!("casts: leap attack landing ({}, {}) blocks a player: free cell ({}, {}) (GetFreeCoordinates, 0x1c09)", landing.x, landing.y, moved.x, moved.y);
                }
                Some(moved)
            }
            Err(why) => refuse(why),
        }
    }

    /// This pass's living units with a unit presence pattern, for the lane's server route
    /// (`movement::units`: monstats2 `SizeX` 1 to 3, not the pet pattern, not dying).
    fn feed_units(&mut self, now: u64) {
        use d2_gs::monsters::mode;
        let actors = self.pointer.actors();
        let units = self.world.monsters.units()
            .filter(|m| m.alive() && !m.class.pet_pattern && m.class.size_x.is_some_and(|s| s > 0))
            .map(|m| movement::units::UnitFact {
                drawn: actors.get(crate::monster_view::ActorKey { id: m.id, spawn: m.spawn }).map(|a| (a.path, a.stand)),
                id: m.id.0,
                at: m.position,
                walk: matches!(m.mode, mode::WALK | mode::RUN).then_some(m.destination),
                speed: m.class.velocity.zip(m.velocity_percent).map(|(v, p)| crate::monster_motion::subtiles_per_second(v, p)),
                big: m.class.size_x == Some(3),
                size: m.class.size_x.unwrap_or(2),
            });
        self.movement.units.set(units, now);
    }

    /// A point Charge or Whirlwind (by its skills.txt functions) is written at the point the server's path from the drawn
    /// hero ends at (`MovementLane::skill_aim`, HOST POLICY, `D2R_SKILL_AIM=0` off). A held repeat during a
    /// drawn travel keeps its aim.
    fn skill_aim(&mut self, mut planned: crate::casts::PlannedCast, now: u64) -> crate::casts::PlannedCast {
        use d2_gs::skill_casts::CastTarget;
        let is_whirlwind = self.casts.is_whirlwind(planned.skill);
        if (is_whirlwind || self.casts.is_charge(planned.skill))
            && let CastTarget::Point { x, y } = planned.command.target
            && (!self.movement.spinning() || self.movement.travel_drawn_out(now))
        {
            let aim = d2_gs::d2gs::Position { x, y };
            let end = self.movement.skill_aim(is_whirlwind, aim, self.world.player_id, self.world.position, now);
            if end != aim {
                eprintln!("casts: skill {} aim ({x}, {y}) written at its path end ({}, {})", planned.skill, end.x, end.y);
                planned.command.target = CastTarget::Point { x: end.x, y: end.y };
            }
        }
        // A skill at a living monster is aimed at the monster's drawn place (`unit_aim`:
        // the drawn cast, Charge travel and Leap landing; `D2R_UNIT_AIM=0` off). The command is not changed.
        if let Some(at) = self.unit_aim(&planned, now) {
            planned.target_subtile = at;
        }
        planned
    }

    /// Gate cast-start/ranged/do sounds by the hero's authentic `animdata.d2` skill cycle duration
    /// (scaled by live FCR/IAS) so rapid clicks or held keys never replay cast sounds while a cast clip is already
    /// running. Continuous repeat channels (`skills.txt` `repeat=1`) are gated by `present` in `cast_held`.
    fn allow_cast_sound(&mut self, skill: u16, anim_ctx: crate::cast_sounds::HeroAnimContext, now: u64) -> bool {
        if self.casts.repeat(skill) {
            return true;
        }
        let log = std::env::var("D2R_ATTACK_LOG").is_ok_and(|v| v.trim() == "1");
        if now < self.cast_sound_gate_until_ms {
            if log {
                // melee test log (`D2R_ATTACK_LOG=1`): a written cast whose start sound the gate withheld.
                eprintln!("melee sound gated skill {skill} at {now} ms ({} ms left)", self.cast_sound_gate_until_ms - now);
            }
            return false;
        }
        let cycle_ms = crate::cast_sounds::skill_cycle_ms(self.world.hud.class, u32::from(skill), Some(anim_ctx));
        // Subtract one classic 25 Hz tick (40 ms) jitter margin so legitimate back-to-back casts and 3-4f rapid
        // attacks (`Zeal`, `Fury`, `Strafe`, `Dragon Talon`) always play cleanly without double-firing.
        let mut gate_ms = cycle_ms.saturating_sub(40).max(80);
        // An attack-rate skill such as Attack or Bash
        // is written only after the previous swing's cast lock or busy clip ended (`casts::plan_held`), and
        // each written swing is a new attack mode on the server with its own swing sound. A gate of a whole cycle
        // from a second rate estimate withheld the sound of a swing the client had already written, so an attack
        // skill only drops a second sound in the same classic frame. Casts keep the cycle gate. Old gate:
        // `D2R_SWING_SOUND_GATE=0`. Cause (SOURCE, installed animdata.d2): the send lock's family
        // (`active_weapon_family`) calls every sword / axe / mace `1hs` (BAA11HS 16 frames, 600 ms at rate
        // 100) and leaves out the weapon speed, while this cycle uses the real family (BAA12HS 18 frames, BAA1STF
        // 19) and the weapon speed: a two-handed sword gated 640 ms against 600 ms sends, silencing every 2nd swing.
        let mode = crate::cast_sounds::CastSounds::installed()
            .and_then(|rows| rows.row(u32::from(skill)))
            .and_then(|r| r.anim.clone())
            .unwrap_or_else(|| "SC".into());
        if swing_sound_gate_on() && !crate::cast_sounds::is_cast_skill(u32::from(skill), &mode) {
            gate_ms = crate::casts::HELD_FRAME_MS;
        }
        self.cast_sound_gate_until_ms = now.saturating_add(gate_ms);
        if log {
            eprintln!("melee sound played skill {skill} at {now} ms (gate {gate_ms} ms, rate {}%, class {})", anim_ctx.attack_rate_pct(), anim_ctx.weapon_class_str());
        }
        true
    }

    /// Play ANY `skills.txt` `dosound`/`tgtsound` skill at its exact
    /// `data/global/animdata.d2` action frame scaled by FCR/IAS (corpse skills still gate on a dead monster target).
    fn do_sounds(&mut self, command: &d2_gs::skill_casts::CastCommand, skill: u16, anim_ctx: crate::cast_sounds::HeroAnimContext) {
        let sid = u32::from(skill);
        let is_corpse_skill = crate::cast_sounds::CORPSE_DO_SKILLS.contains(&sid);
        if is_corpse_skill {
            let dead_target = matches!(command.target, d2_gs::skill_casts::CastTarget::Unit { unit_type: 1, unit_id }
                if self.world.monsters.get(d2_gs::monsters::ServerUnitId(unit_id)).is_some_and(|m| !m.alive()));
            if !dead_target {
                return;
            }
        }
        if crate::cast_sounds::CastSounds::installed().is_some_and(|r| r.has_do_sound(sid)) {
            crate::cast_sounds::play_do(&mut self.sounds, self.world.hud.class, sid, Some(anim_ctx));
        }
    }

    /// A written point Whirlwind (151) the spin owner admitted
    /// (`spin`) draws the hero's travel through the movement lane; a held repeat during a drawn spin keeps it.
    fn whirlwind_travel(&mut self, planned: &crate::casts::PlannedCast, spin: bool, now: u64) {
        use d2_gs::skill_casts::{CastRepeat, CastTarget};
        if !self.casts.is_whirlwind(planned.skill) || !movement::whirlwind_travel_on() {
            return;
        }
        // Share the spin owner's aim. In melee reach, attack in place. Otherwise travel to the monster.
        // `D2R_WHIRLWIND_UNIT_TRAVEL=0` limits prediction to point casts.
        let target = match planned.command.target {
            CastTarget::Point { x, y } => Some(d2_gs::d2gs::Position { x, y }),
            CastTarget::Unit { unit_id, .. } if movement::whirlwind_unit_travel_on() => self.whirlwind_unit_aim(unit_id, now),
            _ => None,
        };
        // Predict travel independently of effect and sound ownership. A cast during a spin can be
        // dropped before the sequence ends. While state 174 or drawn travel is active, keep the target
        // until a new server state confirms the next spin ([`Self::whirlwind_state`]).
        // `D2R_WHIRLWIND_TRAVEL_FREE=0`: the owner's admission as before.
        if movement::whirlwind_travel_free_on() {
            let drawing = self.movement.spinning() && !self.movement.travel_drawn_out(now);
            if !movement::whirlwind_travel_free(self.world.resistance.player_state(174), drawing) {
                eprintln!("casts: whirlwind travel kept for the server's spin state: {target:?}");
                self.movement.whirlwind_undrawn(target);
                return;
            }
        } else if !spin || (planned.command.repeat == CastRepeat::Held && self.movement.spinning()) {
            return;
        }
        let Some(target) = target else { return };
        self.whirlwind_draw(target, now);
    }

    /// Draws the Whirlwind travel to `target` through the movement lane.
    fn whirlwind_draw(&mut self, target: d2_gs::d2gs::Position, now: u64) {
        let Some(class) = self.world.hud.class else { return };
        match self.movement.whirlwind(target, class, self.world.player_id, self.world.position, now) {
            Ok(()) => eprintln!("casts: whirlwind travel from {:?} to ({}, {})", self.world.position, target.x, target.y),
            Err(why) => eprintln!("casts: whirlwind travel not drawn: {why:?}"),
        }
    }

    /// After a state message of the local player. The server's Whirlwind state turned on after a
    /// written Whirlwind whose travel was not drawn: the server ran that cast, so its travel is drawn from now.
    fn whirlwind_state(&mut self) {
        let channel_blocked = self.movement.life != movement::LifeState::Alive
            || self.world.resistance.player_state(21) == Some(true)
            || crate::casts::hero_in_town(&self.world);
        let on = self.world.resistance.player_state(174) == Some(true) && !channel_blocked;
        let now = self.now_ms();
        self.whirlwind.observe_spin_state(on, now, &mut self.sounds);
        if let Some(target) = self.movement.whirlwind_state(on) {
            eprintln!("casts: the server's spin state turned on at {now} ms: the kept whirlwind travel starts");
            self.whirlwind_draw(target, now);
        }
    }

    /// A written Charge (107) draws the Paladin's travel through the
    /// movement lane, toward the cast point or one subtile before the first live monster on the way (the target unit
    /// included). A unit target in melee reach is the classic plain attack: no travel
    /// (`Network::charge_in_reach`; two subtiles when the unit is not a known monster, HOST POLICY).
    fn charge_travel(&mut self, planned: &crate::casts::PlannedCast, now: u64) {
        use d2_gs::skill_casts::CastTarget;
        // A Charge written after the drawn travel ran out is drawn too; the server runs it whether or
        // not its last point of the travel before has arrived (`MovementLane::travel_drawn_out`).
        if !self.casts.is_charge(planned.skill) || !movement::charge_travel_on() || (self.movement.spinning() && !self.movement.travel_drawn_out(now)) {
            return;
        }
        let (Some(class), Some(origin)) = (self.world.hud.class, self.world.position) else { return };
        let from = [f32::from(origin.x), f32::from(origin.y)];
        // A point Charge travels to the written point ([`Self::skill_aim`]).
        let to = match planned.command.target { CastTarget::Point { x, y } => [f32::from(x), f32::from(y)], _ => planned.target_subtile };
        let unit = matches!(planned.command.target, CastTarget::Unit { .. });
        // Check Charge reach and the line to the target.
        if let CastTarget::Unit { unit_id, .. } = planned.command.target
            && self.charge_in_reach(unit_id, now).unwrap_or((to[0] - from[0]).hypot(to[1] - from[1]) <= 2.)
        {
            return;
        }
        // Exclude the player's own hireling when checking the Charge path.
        let hireling = crate::hireling_feed::view(&self.world, None).map(|h| h.unit);
        // With the units in the route's collision (`movement::units`) the route itself turns around
        // a monster or ends in front of it, as the server's path does; only the target unit keeps the contact stop.
        let routed = self.movement.units.enabled();
        let units: Vec<[f32; 2]> = self.world.monsters.units().filter(|m| !routed && m.alive() && Some(m.id.0) != hireling)
            .map(|m| [f32::from(m.position.x), f32::from(m.position.y)]).chain(unit.then_some(to)).collect();
        let stop = movement::charge_stop(from, to, &units);
        let param1 = charge_param1(&self.casts, planned.skill);
        match self.movement.charge(stop, class, param1, 100, self.world.player_id, Some(origin), now) {
            Ok(()) => {
                eprintln!("casts: charge travel from ({}, {}) to ({}, {}) (aim {to:?}, param1 {param1})", origin.x, origin.y, stop.x, stop.y);
                // `cast_sounds::play` already plays `paladin_charge_hd_dupe` once on every Charge cast
                // (both melee and travel); `charge_travel` adds the D2R `paladin/animation/combined.timelines`
                // `<wclass>_skill2` travel footsteps (`paladin_charge_step_hd1` every 4 ticks at 25 Hz: 0, 4, 8, 12).
                let dist = (f32::from(stop.x) - from[0]).hypot(f32::from(stop.y) - from[1]);
                let est_ticks = ((dist / 0.85).ceil() as u32).clamp(2, 16);
                for step_tick in (0..est_ticks).step_by(4).take(4) {
                    self.sounds.play_resolved_after("paladin_charge_step_hd1", step_tick);
                }
            }
            Err(why) => eprintln!("casts: charge travel not drawn: {why:?}"),
        }
    }

    fn presented_war_cry(&self, hand: d2_gs::skill_casts::CastHand, skill: u16) -> Option<crate::casts::LocalWarCry> {
        use d2_gs::skill_casts::CastHand;
        let hud = &self.world.hud;
        // Allow Call to Arms oskills (Battle Orders 149, Battle Command 155, Battle Cry 146) and item-charged
        // warcries across all 7 classes — gate on the active hand selection rather than `hud.class == Some(4)`.
        let selected = match hand {
            CastHand::Left => hud.left_skill,
            CastHand::Right => hud.right_skill,
        };
        if selected != Some(skill) {
            return None;
        }
        Some(crate::casts::LocalWarCry { world: self.pointer.identity()?, owner: hud.skill_owner? })
    }

    fn pointer_hold_context(&self, gesture: crate::casts::PointerHoldGesture) -> bool {
        use crate::casts::{PointerHoldKind, hero_in_town_at, hero_level_at, os_button_down, os_key_down, town_level};
        let hud = &self.world.hud;
        let drawn = self.movement.request_focus(self.now_ms());
        let teleport = gesture.kind == PointerHoldKind::RightTeleport;
        let generic = matches!(gesture.kind, PointerHoldKind::RightGeneric { .. } | PointerHoldKind::LeftGeneric { .. });
        let (right, selected, source) = match gesture.kind {
            PointerHoldKind::RightTeleport if hero_in_town_at(&self.world, drawn) => {
                return false;
            }
            PointerHoldKind::RightTeleport => (true, hud.right_skill, hud.right_skill_source),
            PointerHoldKind::RightGeneric { skill } => {
                let intown = self.casts.row(skill).is_some_and(|r| r.intown);
                if !intown && hero_in_town_at(&self.world, drawn) {
                    return false;
                }
                (true, hud.right_skill, hud.right_skill_source)
            }
            PointerHoldKind::LeftGeneric { skill, target, stand } => {
                let intown = self.casts.row(skill).is_some_and(|r| r.intown);
                if !intown && hero_in_town_at(&self.world, drawn) {
                    return false;
                }
                if stand && gesture.quick_vk.is_none() && os_key_down(0x10) == Some(false) {
                    return false;
                }
                if let Some(key) = target.filter(|_| !stand)
                    && self.pointer.cast_position(&self.world, key, false).is_none()
                {
                    return false;
                }
                (false, hud.left_skill, hud.left_skill_source)
            }
            PointerHoldKind::RightFireBallGround if !hero_level_at(&self.world, drawn).is_some_and(|level| !town_level(level)) => {
                return false;
            }
            PointerHoldKind::RightCharge | PointerHoldKind::LeftCharge => {
                if !hero_level_at(&self.world, drawn).is_some_and(|level| !town_level(level)) {
                    return false;
                }
                match gesture.kind.hand() {
                    d2_gs::skill_casts::CastHand::Left => (false, hud.left_skill, hud.left_skill_source),
                    d2_gs::skill_casts::CastHand::Right => (true, hud.right_skill, hud.right_skill_source),
                }
            }
            PointerHoldKind::RightFireBolt | PointerHoldKind::RightFireBallGround => (true, hud.right_skill, hud.right_skill_source),
            PointerHoldKind::LeftFireBall { target, .. } | PointerHoldKind::RightFireBall { target, .. } => {
                if !self.casts.fire_ball_hold_available(gesture.kind.hand())
                    || !hero_level_at(&self.world, drawn).is_some_and(|level| !town_level(level))
                    || os_key_down(0x10).is_some_and(|shift| !gesture.kind.matches_shift(shift))
                    || self.pointer.cast_position(&self.world, target, false).is_none()
                {
                    return false;
                }
                match gesture.kind.hand() {
                    d2_gs::skill_casts::CastHand::Left => (false, hud.left_skill, hud.left_skill_source),
                    d2_gs::skill_casts::CastHand::Right => (true, hud.right_skill, hud.right_skill_source),
                }
            }
        };
        let os_down = if let Some(vk) = gesture.quick_vk {
            os_key_down(vk)
        } else if right {
            crate::presentation::window::hand::os_right().or_else(|| os_button_down(true))
        } else {
            crate::presentation::window::hand::os_left().or_else(|| os_button_down(false))
        };
        let any_class = teleport || generic;
        let allow_source = teleport || (generic && crate::casts::charged_cast_on());
        self.movement.life == movement::LifeState::Alive
            && os_down != Some(false)
            && self.pointer.identity() == Some(gesture.world)
            && (any_class || self.world.current_level() == gesture.level)
            && if any_class { hud.class.is_some() } else { !gesture.kind.sorceress_only() || hud.class == Some(1) }
            && selected == Some(gesture.kind.skill())
            && (allow_source || source.is_none())
            && selection_owner_is_current(&self.world, Some(gesture.owner))
            && charged_skills::selection_is_current(&self.world, &self.ui, gesture.weapon_set)
            && self.world.items.cursor().is_none()
            && !self.inventory.busy()
    }

    fn fire_bolt_weapons(&self) -> [Option<(u32, u32)>; 4] {
        use crate::live_items::{Holder, Place};
        let mut weapons = [None; 4];
        for item in self.world.items.items() {
            if item.holder != Holder::Own
                && !matches!(item.holder, Holder::Unit { unit_type: 0, unit_id } if Some(unit_id) == self.world.player_id)
            {
                continue;
            }
            let slot = match item.place {
                Place::Equipped(4) => 0,
                Place::Equipped(5) => 1,
                Place::Equipped(11) => 2,
                Place::Equipped(12) => 3,
                _ => continue,
            };
            weapons[slot] = Some((item.id, item.spawn));
        }
        weapons
    }

    fn player_ias(&self) -> Option<i32> {
        let totals = self.world.resistance.stat_totals(&self.world.hud.attributes, &self.world.items, self.world.hud.class);
        totals.iter().find(|&&(stat, _)| stat == 93).map(|&(_, value)| value)
    }

    pub(super) fn hold_still_active(&self, gesture: crate::casts::PointerHoldGesture) -> bool {
        self.cast_feed.as_ref().is_some_and(|feed| feed.fire_bolt_gesture() == Some(gesture))
            && self.pointer_hold_context(gesture)
    }

    fn rmb_melee_walk_eligible(&self, skill: u16) -> bool {
        if self.world.player_id.is_none()
            || self.world.position.is_none()
            || !self.world.skills.list_received()
            || self.casts.is_passive(skill)
            || self.weapon_skill_availability().blocks(skill)
        {
            return false;
        }
        let charged = self.charged_hand_skills()[1] && crate::casts::charged_cast_on();
        let usable = self.world.skills.skill(skill).is_some_and(|s| {
            matches!(s.hard, d2_gs::skill_packets::HardRank::Known(r) if r > 0)
                || matches!(s.bonus, d2_gs::skill_packets::Bonus::Reported { value, may_be_stale: false } if value > 0)
        });
        skill == 0 || charged || usable || self.granted_hand_skills().contains(&skill)
    }

    fn arm_fire_bolt(&mut self, gesture: crate::casts::PointerHoldGesture, cast: crate::casts::PresentedCast, sent_at: u64) {
        if cast.skill != u32::from(gesture.kind.skill()) || !self.pointer_hold_context(gesture) {
            return;
        }
        let family = active_weapon_family(&self.world.items, self.world.hud.class);
        let ias = self.player_ias();
        if let Some(cycle_ms) = pointer_hold_cycle_ms(gesture.kind, self.world.hud.class, family, cast.faster_cast_rate, ias) {
            self.fire_bolt_hold = Some(crate::casts::ActiveFireBoltHold {
                gesture,
                weapons: self.fire_bolt_weapons(),
                cadence: crate::casts::FireBoltCadence::after_send(sent_at, cycle_ms),
            });
        }
    }

    /// The held right button over a repeat skill of a mod: one held step per frame, the release when it ends.
    fn tick_pointer_channel(&mut self, now: u64) -> bool {
        use crate::casts::{HeldStep, PointerDispatch};
        let live = self.fire_bolt_hold.as_ref().map(|h| h.gesture)
            .filter(|g| self.casts.repeat(g.kind.skill()) && self.hold_still_active(*g));
        let Some(gesture) = live else {
            if std::mem::take(&mut self.pointer_channel) {
                self.cast_held(HeldStep::Release { hand: d2_gs::skill_casts::CastHand::Right }, now);
            }
            return false;
        };
        self.pointer_channel = true;
        let pick = self.cast_feed.as_ref().and_then(|feed| feed.take_fire_bolt_aim(gesture));
        let aim = pick.and_then(|p| match p.route_hold_repeat_for_world(gesture, &self.pointer, &self.world, false) {
            PointerDispatch::Cast(aim) => Some(aim),
            _ => None,
        });
        self.cast_held(HeldStep::Hold { hand: gesture.kind.hand(), aim, stand: pick.is_some_and(|p| p.stand), busy: false }, now);
        true
    }

    fn tick_fire_bolt(&mut self, now: u64) {
        use crate::casts::{CastAim, FireBoltCadence, PointerDispatch, PointerHoldKind, UNIT_MONSTER};
        use d2_gs::skill_casts::{CastHand, CastRepeat};
        if self.tick_pointer_channel(now) {
            return;
        }
        let Some(mut hold) = self.fire_bolt_hold.take() else { return };
        let Some(feed) = self.cast_feed.as_ref() else { return };
        if feed.fire_bolt_gesture() != Some(hold.gesture) || !self.pointer_hold_context(hold.gesture)
            || self.fire_bolt_weapons() != hold.weapons
        {
            self.melee.clear_rmb_ground_walk();
            self.melee.cancel_hold_repeat(hold.gesture.kind.hand());
            return;
        }
        let kind = hold.gesture.kind;
        let stand_override = feed.fire_bolt_aim_stand(hold.gesture);
        if stand_override && self.melee.has_pending_hold(hold.gesture) {
            self.melee.clear_pending();
            if now >= self.cast_lock_until {
                hold.cadence = FireBoltCadence::at(now);
            }
        }
        let charge_busy = matches!(kind, PointerHoldKind::RightCharge | PointerHoldKind::LeftCharge)
            && self.movement.spinning()
            && !self.movement.travel_drawn_out(now);
        let unit_approaching = !stand_override && kind.unit_bound().is_some() && self.melee.has_pending_for(kind.hand(), kind.skill());
        if (!stand_override && kind.unit_bound().is_some() && self.movement.moving()) || unit_approaching || charge_busy {
            feed.take_fire_bolt_aim(hold.gesture);
        } else if hold.cadence.due(now) {
            let pick = feed.take_fire_bolt_aim(hold.gesture);
            if matches!(kind, PointerHoldKind::RightFireBolt) {
                static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if *TRACE.get_or_init(|| std::env::var_os("D2R_FIRE_BOLT_DUE_TRACE").is_some_and(|v| v == "1")) {
                    // Report the first empty poll and each consumed pick, on this game's network thread.
                    std::thread_local! {
                        static EMPTY: std::cell::Cell<Option<crate::casts::PointerHoldGesture>> =
                            const { std::cell::Cell::new(None) };
                    }
                    EMPTY.with(|last| {
                        let previous = last.replace(if pick.is_none() { Some(hold.gesture) } else { None });
                        if pick.is_some() || previous != Some(hold.gesture) {
                            eprintln!("input: fire-bolt due ms={now} gesture={:?} cadence={:?} pick={:?}",
                                hold.gesture, hold.cadence, pick.map(|p| (p.target, p.ground)));
                        }
                    });
                }
            }
            if self.casts.has_delay(kind.skill()) && self.skill_delay_active(now) {
                // Cooldown still active: hold quietly until STATE_SKILLDELAY / local delay timer expires.
                self.fire_bolt_hold = Some(hold);
                return;
            }
            if let Some(press) = pick {
                let corpse = crate::casts::targets_corpse(crate::casts::active_skill_costs(), Some(kind.skill()));
                let aim = if crate::casts::is_vanilla(Some(kind.skill()), crate::casts::TELEKINESIS)
                    && crate::casts::telekinesis_object_on()
                    && let Some(object) = press.object_target
                    && self.pointer.object_telekinesis_live(object, &self.world)
                {
                    PointerDispatch::Cast(CastAim::Unit { unit_type: crate::casts::UNIT_OBJECT, unit_id: object.guid })
                } else {
                    press.route_hold_repeat_for_world(hold.gesture, &self.pointer, &self.world, corpse)
                };
                if let PointerDispatch::Cast(aim) = aim {
                    let mut aim = aim;
                    let rmb_melee_ground = self.melee.continuous_melee_attack()
                        && kind.hand() == CastHand::Right
                        && !press.stand
                        && matches!(aim, CastAim::Point { .. })
                        && self.is_rmb_melee_walk_skill(kind.skill())
                        && !crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now));
                    if rmb_melee_ground && let CastAim::Point { x, y } = aim {
                        let cursor = d2_gs::d2gs::Position { x, y };
                        if let Some(unit_id) = self.acquire_melee_target(cursor, now) {
                            self.melee.clear_rmb_ground_walk();
                            self.melee.clear_pending();
                            aim = CastAim::Unit { unit_type: UNIT_MONSTER, unit_id };
                        } else if self.rmb_melee_walk_eligible(kind.skill()) {
                            self.melee.clear_pending();
                            let run = press.run.or_else(|| self.melee.rmb_ground_run()).unwrap_or(self.approach.run);
                            self.rmb_melee_ground_walk(cursor, run, now, false);
                            hold.cadence = FireBoltCadence::after_send(now, melee_approach::CLIENT_TICK_MS);
                            self.fire_bolt_hold = Some(hold);
                            return;
                        }
                    } else {
                        self.melee.clear_rmb_ground_walk();
                        if press.stand {
                            self.melee.clear_pending();
                        }
                    }
                    let rate = self.world.resistance.faster_cast_rate(&self.world.hud.attributes, &self.world.items, self.world.hud.class);
                    let family = active_weapon_family(&self.world.items, self.world.hud.class);
                    let ias = self.player_ias();
                    self.note_attack_rate();
                    let Some(cycle_ms) = pointer_hold_cycle_ms(kind, self.world.hud.class, family, rate, ias) else { return };
                    let attempted = self.cast_command(kind.hand(), aim, press.stand, now, true, Some((kind, CastRepeat::Held)), None);
                    if attempted.is_none()
                        && self.melee.continuous_melee_attack()
                        && self.melee.has_pending_for(kind.hand(), kind.skill())
                    {
                        self.melee.attach_hold(hold.gesture, true);
                        hold.cadence = FireBoltCadence::after_send(now, melee_approach::CLIENT_TICK_MS);
                    } else {
                        if attempted.is_some() && self.melee.continuous_melee_attack() {
                            self.melee.attach_written_hold(hold.gesture, true);
                        }
                        let at = attempted.map_or_else(|| self.now_ms(), |(_, sent_at)| sent_at);
                        hold.cadence = FireBoltCadence::after_send(at, cycle_ms);
                    }
                }
            } else if let Some((last_ground, last_run)) = self.melee.rmb_ground_walk()
                && self.melee.continuous_melee_attack()
                && kind.hand() == CastHand::Right
                && crate::casts::os_key_down(0x10) != Some(true)
                && self.is_rmb_melee_walk_skill(kind.skill())
                && !crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now))
            {
                if let Some(unit_id) = self.acquire_melee_target(last_ground, now) {
                    self.melee.clear_rmb_ground_walk();
                    let rate = self.world.resistance.faster_cast_rate(&self.world.hud.attributes, &self.world.items, self.world.hud.class);
                    let family = active_weapon_family(&self.world.items, self.world.hud.class);
                    let ias = self.player_ias();
                    self.note_attack_rate();
                    let Some(cycle_ms) = pointer_hold_cycle_ms(kind, self.world.hud.class, family, rate, ias) else { return };
                    let attempted = self.cast_command(
                        CastHand::Right,
                        CastAim::Unit { unit_type: UNIT_MONSTER, unit_id },
                        false,
                        now,
                        true,
                        Some((kind, CastRepeat::Held)),
                        None,
                    );
                    if attempted.is_some() && self.melee.continuous_melee_attack() {
                        self.melee.attach_written_hold(hold.gesture, true);
                    }
                    let at = attempted.map_or_else(|| self.now_ms(), |(_, sent_at)| sent_at);
                    hold.cadence = FireBoltCadence::after_send(at, cycle_ms);
                } else if self.rmb_melee_walk_eligible(kind.skill()) {
                    self.rmb_melee_ground_walk(last_ground, last_run, now, false);
                    hold.cadence = FireBoltCadence::after_send(now, melee_approach::CLIENT_TICK_MS);
                }
            }
        }
        self.fire_bolt_hold = Some(hold);
    }

    fn left_ground_context(&self, gesture: crate::casts::LeftGroundGesture) -> bool {
        let hud = &self.world.hud;
        self.movement.life == movement::LifeState::Alive
            && crate::casts::os_button_down(false) != Some(false)
            && crate::casts::os_key_down(0x10) != Some(false)
            && self.pointer.identity() == Some(gesture.world)
            && self.world.current_level() == gesture.level
            && self.movement.is_current_placement(gesture.placement_epoch)
            && hud.left_skill == Some(gesture.skill)
            && hud.left_skill_source.is_none()
            && self.casts.allows_left_ground_hold(gesture.skill)
            && selection_owner_is_current(&self.world, Some(gesture.owner))
            && charged_skills::selection_is_current(&self.world, &self.ui, gesture.weapon_set)
            && self.world.items.cursor().is_none()
            && !self.inventory.busy()
    }

    fn end_left_ground_hold(&mut self, now: u64) {
        if self.left_ground_hold.take().is_some() {
            self.cast_held(crate::casts::HeldStep::Release {
                hand: d2_gs::skill_casts::CastHand::Left,
            }, now);
        }
    }

    fn tick_left_ground_hold(&mut self, now: u64) {
        use crate::casts::{CastAim, HeldStep};
        use d2_gs::skill_casts::CastHand;
        let Some(gesture) = self.left_ground_hold else { return };
        if !self.left_ground_context(gesture) {
            self.end_left_ground_hold(now);
            return;
        }
        match self.cast_feed.as_ref().and_then(|feed| feed.take_left_ground_sample(gesture)) {
            Some(Some(sample)) => self.cast_held(HeldStep::Hold {
                hand: CastHand::Left,
                aim: sample.ground.map(|p| CastAim::Point { x: p.x, y: p.y }),
                stand: true,
                busy: sample.busy,
            }, now),
            Some(None) => {}
            None => self.end_left_ground_hold(now),
        }
    }

    /// One cast press through `casts::CastGuard`; the write error is reported like the other
    /// guarded sends.
    fn cast(&mut self, hand: d2_gs::skill_casts::CastHand, aim: crate::casts::CastAim, stand: bool, now: u64, pointer: bool) {
        self.fire_bolt_hold = None;
        self.melee.clear_rmb_ground_walk();
        self.end_left_ground_hold(now);
        self.cast_command(hand, aim, stand, now, pointer, None, None);
    }

    fn cast_command(
        &mut self,
        hand: d2_gs::skill_casts::CastHand,
        aim: crate::casts::CastAim,
        stand: bool,
        now: u64,
        pointer: bool,
        hold: Option<(crate::casts::PointerHoldKind, d2_gs::skill_casts::CastRepeat)>,
        bash_target: Option<(crate::monster_view::ActorKey, bool)>,
    ) -> Option<(crate::casts::PresentedCast, u64)> {
        use d2_gs::skill_casts::CastRepeat;
        if let Some(skill) = self.warlock_unit_skill(hand)
            && (hold.is_some() || !self.warlock_press_allowed(skill, hand, aim))
        {
            return None;
        }
        self.casts.set_effective_levels(crate::skill_ui_bonus::levels(&self.world).ranks);
        let unit_at = |t: u8, id: u32| self.cast_unit_at(aim, t, id);
        let granted = self.granted_hand_skills();
        let charged_hand = self.charged_hand_skills();
        let facts = crate::casts::CastFacts {
            player: self.world.player_id,
            position: self.cast_position(now),
            left_skill: self.world.hud.left_skill,
            right_skill: self.world.hud.right_skill,
            mana: self.world.hud.mana,
            skills: &self.world.skills,
            unit_at: &unit_at,
            in_town: crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now)), // Use the drawn town boundary.
            granted: &granted,
            skill_delay: self.skill_delay_active(now),
            charged_hand,
        };
        let planned = if let Some((kind, repeat)) = hold {
            self.casts.plan_pointer_hold(&facts, kind, aim, stand, repeat)
        } else {
            self.casts.plan(&facts, hand, aim, stand)
        };
        #[cfg(feature = "world")]
        let fitted = holds_whirlwind(&self.casts, self.world.hud.own_hand_ids()[usize::from(hand == d2_gs::skill_casts::CastHand::Right)])
            .then(|| self.cast_feed.as_ref()?.fitted_at_press()).flatten();
        match planned.and_then(|cast| self.check_cast_equipment(cast)) {
            // With the melee approach on, a right-button Bash takes the gate of the next arm (drawn hero,
            // drawn walk, refusal watch); `D2R_BASH_GATE=0` gives it back to `bash_approach`.
            Ok(planned) if !melee_approach::bash_gate_on() && bash_target.is_some_and(|(key, run)| self.start_bash_approach(&planned, key, run, now)) => {}
            Ok(planned) if self.melee_gate(&planned, now) => {}
            Ok(planned) => match {
                let planned = self.skill_aim(planned, now);
                mod_packets_bridge::send_cast_hooked(
                    &mut self.session,
                    self.world.player_id.unwrap_or(0),
                    &planned.command,
                )
                .map(|sent| sent.then_some(planned))
            } {
                Ok(None) => {}
                Ok(Some(planned)) => {
                    #[cfg(feature = "world")]
                    let echo = (planned.skill == 388).then(|| self.echo_ticket(std::time::Instant::now())).flatten();
                    let sent_at = self.now_ms();
                    if planned.skill == 83
                        && let d2_gs::skill_casts::CastTarget::Unit { unit_type: 1, unit_id } = planned.command.target
                        && let Some(unit) = self.world.monsters.get(d2_gs::monsters::ServerUnitId(unit_id))
                    {
                        self.wire.mark_poison_corpse(unit.id, unit.spawn);
                    }
                    if pointer {
                        eprintln!("input: cast {now} ms opcode {:#04x} hand {hand:?} skill {} target {:?} stand {}",
                            planned.command.opcode(), planned.skill, planned.command.target, planned.command.stand);
                    } else if self.script.is_some() || self.portal_script.is_some() {
                        // The cast commands bypass the d2gs header log (`D2gsSession::send_cast`).
                        eprintln!("cast script: wrote {:?} at {now} ms", planned.command);
                    }
                    self.cast_written(&planned, now);
                    let spin = self.whirlwind_written(planned.skill, planned.command);
                    self.whirlwind_travel(&planned, spin.is_some(), now);
                    self.charge_travel(&planned, now);
                    self.casts.sent(&planned, now);
                    let mut cast = self.presented_cast(&planned, hold.is_some());
                    if let Some(at) = self.unit_face(&planned, now) { cast.target_subtile = at; } // A melee swing faces the monster's drawn place
                    match self.leap_written(&planned, now) {
                        LeapDraw::Flight(landing) => cast.target_subtile = landing,
                        LeapDraw::MeleeAttack => cast.skill = 0,
                        LeapDraw::Cast => {}
                    }
                    cast.held_fire_bolt = hold.is_some_and(|(_, repeat)| repeat == CastRepeat::Held)
                        || (is_retail_teleport(planned.skill) && crate::casts::teleport_hold_on());
                    let family = active_weapon_family(&self.world.items, self.world.hud.class);
                    let ias = self.player_ias();
                    if is_retail_teleport(planned.skill) && crate::casts::teleport_hold_on()
                        && let Some(cycle_ms) = pointer_hold_cycle_ms(crate::casts::PointerHoldKind::RightTeleport, self.world.hud.class, family, cast.faster_cast_rate, ias)
                    {
                        self.teleport_lock_until = sent_at.saturating_add(cycle_ms);
                    }
                    if crate::casts::all_skills_hold_on() && !self.casts.repeat(planned.skill) {
                        let lock_exact = (is_retail_teleport(planned.skill)
                            && crate::casts::teleport_fcr_exact_on())
                            || !crate::casts::all_caster_fcr_cadence_on();
                        if let Some(cycle_ms) = cast_cycle_ms(planned.skill, self.world.hud.class, family, cast.faster_cast_rate, ias, lock_exact) {
                            self.cast_lock_until = sent_at.saturating_add(cycle_ms);
                        }
                    }
                    self.start_skill_delay(planned.skill, sent_at, cast.faster_cast_rate);
                    if let Some(feed) = &self.cast_feed {
                        feed.push_written(cast, spin, #[cfg(feature = "world")] fitted, #[cfg(feature = "world")] echo);
                    }
                    let anim_ctx = self.anim_context();
                    if self.allow_cast_sound(planned.skill, anim_ctx, now) {
                        let delay = self.start_delay();
                        whirlwind_sound::play_sent(&mut self.sounds, self.world.hud.class, planned.skill, delay, Some(anim_ctx));
                        crate::cast_sounds::play_ranged_attack(&mut self.sounds, &self.world.items, self.world.hud.class, planned.skill, delay, Some(anim_ctx));
                        self.do_sounds(&planned.command, planned.skill, anim_ctx);
                    }
                    return Some((cast, sent_at));
                }
                Err(e) => eprintln!("casts: could not send the {hand:?} cast: {e}"),
            },
            Err(why) => {
                eprintln!("casts: {hand:?} cast at {aim:?} not sent: {why:?}");
                self.refusal_voice(&why);
            }
        }
        None
    }

    /// One frame of a held cast button (`casts` step 5): the held command through
    /// `CastGuard::plan_held`; a repeat skill keeps the feed's held channel, any other skill presents a new cast.
    fn cast_held(&mut self, step: crate::casts::HeldStep, now: u64) {
        use crate::casts::{HeldPlan, HeldStep};
        let (hand, aim, stand, busy) = match step {
            HeldStep::Hold { hand, aim, stand, busy } => (hand, aim, stand, busy),
            HeldStep::Release { hand } => {
                if self.fire_bolt_hold.as_ref().is_some_and(|h| h.gesture.kind.hand() == hand) {
                    self.fire_bolt_hold = None;
                    if hand == d2_gs::skill_casts::CastHand::Right {
                        self.melee.clear_rmb_ground_walk();
                    }
                }
                self.melee.cancel_hold_repeat(hand);
                let sent = self.casts.held_end();
                if let Some(feed) = &self.cast_feed {
                    feed.set_held(None);
                }
                if sent > 0 || self.script.is_some() {
                    eprintln!("casts: held {hand:?} cast released at {now} ms after {sent} held command(s)");
                }
                return;
            }
        };
        self.casts.set_effective_levels(crate::skill_ui_bonus::levels(&self.world).ranks);
        let monsters = &self.world.monsters;
        let unit_at = |t: u8, id: u32| (t == crate::casts::UNIT_MONSTER).then(|| monsters.get(d2_gs::monsters::ServerUnitId(id)).map(|u| u.position)).flatten();
        let granted = self.granted_hand_skills();
        let charged_hand = self.charged_hand_skills();
        let facts = crate::casts::CastFacts {
            player: self.world.player_id,
            position: self.cast_position(now),
            left_skill: self.world.hud.left_skill,
            right_skill: self.world.hud.right_skill,
            mana: self.world.hud.mana,
            skills: &self.world.skills,
            unit_at: &unit_at,
            in_town: crate::casts::hero_in_town_at(&self.world, self.movement.request_focus(now)), // Use the drawn town boundary.
            granted: &granted,
            skill_delay: self.skill_delay_active(now),
            charged_hand,
        };
        #[cfg(feature = "world")]
        let fitted = holds_whirlwind(&self.casts, self.world.hud.own_hand_ids()[usize::from(hand == d2_gs::skill_casts::CastHand::Right)])
            .then(|| self.cast_feed.as_ref()?.fitted_at_press()).flatten();
        match self.casts.plan_held(&facts, hand, aim, stand, busy, now) {
            HeldPlan::Wait => {}
            HeldPlan::Refused(why) => {
                // Mana-empty, town-entry, death or invalid target must immediately terminate any active
                // continuous channel (`Inferno 41`, `Arctic Blast 230`) so looping VFX and audio stop cleanly.
                let _ = self.casts.held_end();
                if let Some(feed) = &self.cast_feed {
                    feed.set_held(None);
                }
                eprintln!("casts: held {hand:?} cast at {aim:?} not sent: {why:?}");
                self.refusal_voice(&why);
            }
            HeldPlan::Send { planned, .. } if self.check_cast_equipment(planned).is_err() => {}
            HeldPlan::Send { planned, .. } if self.melee_gate(&planned, now) => {}
            HeldPlan::Send { planned, present } => {
                let planned = self.skill_aim(planned, now);
                match mod_packets_bridge::send_cast_hooked(
                    &mut self.session,
                    self.world.player_id.unwrap_or(0),
                    &planned.command,
                ) {
                    Ok(false) => {}
                    Ok(true) => {
                    #[cfg(feature = "world")]
                    let echo = (planned.skill == 388).then(|| self.echo_ticket(std::time::Instant::now())).flatten();
                    self.cast_written(&planned, now);
                    let spin = self.whirlwind_written(planned.skill, planned.command);
                    self.whirlwind_travel(&planned, spin.is_some(), now);
                    self.charge_travel(&planned, now);
                    self.casts.sent(&planned, now);
                    let mut cast = self.presented_cast(&planned, false);
                    if let Some(at) = self.unit_face(&planned, now) { cast.target_subtile = at; } // A melee swing faces the monster's drawn place
                    if present {
                        match self.leap_written(&planned, now) {
                            LeapDraw::Flight(landing) => cast.target_subtile = landing,
                            LeapDraw::MeleeAttack => cast.skill = 0,
                            LeapDraw::Cast => {}
                        }
                    }
                    if let Some(feed) = &self.cast_feed {
                        if present {
                            feed.push_written(cast, spin, #[cfg(feature = "world")] fitted, #[cfg(feature = "world")] echo);
                        } else {
                            feed.set_held(Some(cast));
                        }
                    }
                    if present && self.script.is_some() {
                        eprintln!("cast script: wrote held {:?} at {now} ms", planned.command);
                    }
                    if present {
                        let fcr = self.world.resistance.faster_cast_rate(&self.world.hud.attributes, &self.world.items, self.world.hud.class);
                        self.start_skill_delay(planned.skill, self.now_ms(), fcr);
                    }
                    if present {
                        let anim_ctx = self.anim_context();
                        if self.allow_cast_sound(planned.skill, anim_ctx, now) {
                            let delay = self.start_delay();
                            whirlwind_sound::play_sent(&mut self.sounds, self.world.hud.class, planned.skill, delay, Some(anim_ctx));
                            crate::cast_sounds::play_ranged_attack(&mut self.sounds, &self.world.items, self.world.hud.class, planned.skill, delay, Some(anim_ctx));
                            self.do_sounds(&planned.command, planned.skill, anim_ctx);
                        }
                    }
                }
                    Err(e) => eprintln!("casts: could not send {:?}: {e}", planned.command),
                }
            }
        }
    }

    /// Bind, move, or toggle-unbind server hotkey `slot` (0x51) and mirror accepted writes locally.
    fn bind_hotkey<E: std::fmt::Display>(
        world: &mut ClientWorld,
        player: Option<u32>,
        rules: Option<&SkillRequirementsTable>,
        session: SkillSession,
        slot: u8,
        binding: presentation::SkillHotkey,
        item_granted: bool,
        mut submit: impl FnMut(&d2_gs::d2gs_messages::ClientMessage) -> Result<(), E>,
    ) -> bool {
        const WIRE_CLEAR_SKILL: u16 = 0x7FFF;

        let presentation::SkillHotkey { side, skill, source } = binding;
        if usize::from(slot) >= d2_gs::skill_hotkeys::HOTKEY_SLOTS
            || !session.allows_class(world.hud.class)
            || !session.allows_hand(rules, skill, side)
        {
            return false;
        }
        let selectable = match source {
            None => own_skill_selectable(world, rules, session, skill, || item_granted),
            Some(owner) => player.is_some_and(|p| charged_skills::available(&world.items, p).iter().any(|s| s.id == skill && s.owner == owner)),
        };
        if !selectable {
            eprintln!("skills: hotkey {slot} for skill {skill} ({side:?}, owner {source:?}) not sent: not selectable");
            return false;
        }
        let left = side == SkillSide::Left;
        let hand = if left { SkillHand::Left } else { SkillHand::Right };
        let target = d2_gs::skill_hotkeys::Hotkey { skill, hand, owner: source };
        let local_apply = std::env::var("D2R_HOTKEY_LOCAL_APPLY").map_or(true, |v| v.trim() != "0");
        let clear_wire = |clear_slot: u8| {
            d2_gs::d2gs_messages::ClientMessage::BindHotkey(d2_gs::d2gs_messages::c2s::BindHotkey {
                skill: WIRE_CLEAR_SKILL,
                left: true,
                hotkey: u16::from(clear_slot),
                item_id: u32::MAX,
            })
        };
        let clear_local = |world: &mut ClientWorld, clear_slot: u8| {
            if local_apply {
                world.hotkeys.apply(&d2_gs::skill_hotkeys::HotkeyPacket {
                    slot: clear_slot,
                    skill: d2_gs::skill_hotkeys::NO_SKILL,
                    hand_bits: 0,
                    item: u32::MAX,
                });
            }
        };

        // Pressing the bound hotkey on the same selectable skill toggles/unbinds it.
        if world.hotkeys.slot(slot) == Some(target) {
            let message = clear_wire(slot);
            return match submit(&message) {
                Ok(()) => {
                    eprintln!("skills: cleared hotkey {slot} for skill {skill} ({side:?}, owner {source:?})");
                    clear_local(world, slot);
                    true
                }
                Err(e) => {
                    eprintln!("skills: could not send the hotkey {slot} clear: {e}");
                    false
                }
            };
        }

        // Clear any prior slot holding the same (skill, hand, owner) before binding the new slot.
        let old_slots: Vec<u8> = (0..d2_gs::skill_hotkeys::HOTKEY_SLOTS as u8)
            .filter(|&old_slot| old_slot != slot && world.hotkeys.slot(old_slot) == Some(target))
            .collect();
        let mut changed = false;
        for old_slot in old_slots {
            let message = clear_wire(old_slot);
            match submit(&message) {
                Ok(()) => {
                    eprintln!("skills: cleared prior hotkey {old_slot} for skill {skill} ({side:?}, owner {source:?})");
                    clear_local(world, old_slot);
                    changed = true;
                }
                Err(e) => {
                    eprintln!("skills: could not send the hotkey {old_slot} clear: {e}");
                    return changed;
                }
            }
        }

        let item = source.unwrap_or(u32::MAX);
        let message = d2_gs::d2gs_messages::ClientMessage::BindHotkey(d2_gs::d2gs_messages::c2s::BindHotkey {
            skill,
            left,
            hotkey: u16::from(slot),
            item_id: item,
        });
        match submit(&message) {
            Ok(()) => {
                eprintln!("skills: submitted hotkey {slot} for skill {skill} ({side:?}, owner {source:?})");
                if local_apply {
                    world.hotkeys.apply(&d2_gs::skill_hotkeys::HotkeyPacket {
                        slot,
                        skill,
                        hand_bits: if left { 0x08 } else { 0x00 },
                        item,
                    });
                }
                true
            }
            Err(e) => {
                eprintln!("skills: could not send the hotkey {slot} bind: {e}");
                changed
            }
        }
    }

    /// Stable per-character persistence key.
    fn character_bindings_key(&self) -> Option<crate::ui::char_bindings::CharacterKey> {
        let name = self.world.hud.character_name.trim();
        if name.is_empty() {
            return None;
        }
        crate::ui::char_bindings::CharacterKey::new(
            self.char_bindings_scope.0.clone(),
            self.char_bindings_scope.1.clone(),
            name.to_string(),
        )
    }

    /// Validate a persisted skill against server-confirmed owned/selectable skills and hand eligibility.
    fn skill_valid_for_bindings(
        &self,
        skill: u16,
        source: Option<u32>,
        side: crate::ui::char_bindings::SavedSide,
    ) -> bool {
        use crate::ui::char_bindings::SavedSide;
        let session = SkillSession::current();
        let hand = if side == SavedSide::Left { SkillSide::Left } else { SkillSide::Right };
        if !session.allows_class(self.world.hud.class) || !session.allows_hand(self.skill_rules.as_ref(), skill, hand) {
            return false;
        }
        let selectable = match source {
            None => own_skill_selectable(&self.world, self.skill_rules.as_ref(), session, skill, || {
                self.world.skills.skill(skill).is_some_and(|s| self.item_granted(skill, s))
            }),
            Some(owner) => self.player.is_some_and(|p| {
                charged_skills::available(&self.world.items, p).iter().any(|s| s.id == skill && s.owner == owner)
            }),
        };
        if !selectable {
            return false;
        }
        if let Some(row) = crate::casts::active_skill_costs().and_then(|c| c.row(skill)) {
            if row.passive {
                return false;
            }
            if side == SavedSide::Left && !row.leftskill {
                return false;
            }
        }
        true
    }

    /// Load and apply persisted per-character hotkeys & active hand skills once per confirmed character assignment.
    fn maybe_restore_character_bindings(&mut self) {
        use crate::ui::char_bindings::{CharacterBindings, SavedSide};
        if !crate::ui::char_bindings::enabled() {
            return;
        }
        let Some(owner) = self.world.hud.skill_owner else { return };
        if self.char_bindings_loaded_owner == Some(owner) {
            return;
        }
        if !self.world.skills.list_received() || self.world.position.is_none() || self.player.is_none() {
            return;
        }
        self.char_bindings_loaded_owner = Some(owner);
        let Some(key) = self.character_bindings_key() else { return };
        let Some(saved) = CharacterBindings::load(&key) else {
            eprintln!(
                "char_bindings: no saved file for realm={} account={} char={} (keeping server state)",
                key.realm, key.account, key.character
            );
            return;
        };
        let validated = saved.validate_restore(|skill, source, side| self.skill_valid_for_bindings(skill, source, side));
        let mut applied_hotkeys = 0usize;
        for (slot, hk) in validated.hotkeys {
            let side = match hk.side {
                SavedSide::Left => SkillSide::Left,
                SavedSide::Right => SkillSide::Right,
            };
            let want_left = side == SkillSide::Left;
            let current = self.world.hotkeys.slots().get(usize::from(slot)).copied().flatten();
            let already = current.is_some_and(|c| {
                c.skill == hk.skill
                    && (c.hand == SkillHand::Left) == want_left
                    && c.owner == hk.source
            });
            if !already {
                let granted = hk.source.is_none() && self.item_granted_any(hk.skill);
                if Self::bind_hotkey(
                    &mut self.world,
                    self.player,
                    self.skill_rules.as_ref(),
                    SkillSession::current(),
                    slot,
                    presentation::SkillHotkey { side, skill: hk.skill, source: hk.source },
                    granted,
                    |message| self.session.send_message(message),
                ) {
                    applied_hotkeys += 1;
                }
            }
        }
        let mut applied_left = None;
        if let Some(left) = validated.left_skill {
            let current = (self.world.hud.left_skill, self.world.hud.left_skill_source);
            if current != (Some(left.skill), left.source) {
                let cmd = Command::SelectSkill {
                    id: left.skill,
                    hand: SkillHand::Left,
                    source: left.source.unwrap_or(u32::MAX),
                };
                if self.session.send(cmd).is_ok() {
                    applied_left = Some(left.skill);
                }
            }
        }
        let mut applied_right = None;
        if let Some(right) = validated.right_skill {
            let current = (self.world.hud.right_skill, self.world.hud.right_skill_source);
            if current != (Some(right.skill), right.source) {
                let cmd = Command::SelectSkill {
                    id: right.skill,
                    hand: SkillHand::Right,
                    source: right.source.unwrap_or(u32::MAX),
                };
                if self.session.send(cmd).is_ok() {
                    applied_right = Some(right.skill);
                }
            }
        }
        self.char_bindings_restore_hands = Some((owner, [applied_left.is_some(), applied_right.is_some()]));
        eprintln!(
            "char_bindings: restored realm={} account={} char={} applied_hotkeys={applied_hotkeys} left={applied_left:?} right={applied_right:?} rejected={}",
            key.realm, key.account, key.character, validated.rejected_slots
        );
    }

    /// The hands the bindings restore requested for the current skill owner (none for another owner).
    fn restoring_hands(&self) -> [bool; 2] {
        match self.char_bindings_restore_hands {
            Some((owner, hands)) if restore_skips_fallback() && Some(owner) == self.world.hud.skill_owner => hands,
            _ => [false; 2],
        }
    }

    fn character_bindings_snapshot(
        world: &ClientWorld,
        key: &crate::ui::char_bindings::CharacterKey,
        override_hand: Option<(SkillSide, u16, Option<u32>)>,
    ) -> crate::ui::char_bindings::CharacterBindings {
        use crate::ui::char_bindings::{CharacterBindings, SavedHandSkill, SavedHotkey, SavedSide};
        let mut doc = CharacterBindings::new(key);
        for (i, slot) in world.hotkeys.slots().iter().enumerate() {
            if let Some(h) = *slot {
                doc.hotkeys[i] = Some(SavedHotkey {
                    skill: h.skill,
                    side: match h.hand {
                        SkillHand::Left => SavedSide::Left,
                        SkillHand::Right => SavedSide::Right,
                    },
                    source: h.owner,
                });
            }
        }
        let mut left = world.hud.left_skill.map(|skill| SavedHandSkill {
            skill,
            source: world.hud.left_skill_source,
        });
        let mut right = world.hud.right_skill.map(|skill| SavedHandSkill {
            skill,
            source: world.hud.right_skill_source,
        });
        if let Some((side, skill, source)) = override_hand {
            let entry = Some(SavedHandSkill { skill, source });
            match side {
                SkillSide::Left => left = entry,
                SkillSide::Right => right = entry,
            }
        }
        doc.left_skill = left;
        doc.right_skill = right;
        doc
    }

    /// Persist this character's current hotkey slots and active Left/Right hand skills atomically.
    fn save_character_bindings(&self, override_hand: Option<(SkillSide, u16, Option<u32>)>) {
        if !crate::ui::char_bindings::enabled() {
            return;
        }
        if self.char_bindings_loaded_owner != self.world.hud.skill_owner || self.world.hud.skill_owner.is_none() {
            return;
        }
        let Some(key) = self.character_bindings_key() else { return };
        let doc = Self::character_bindings_snapshot(&self.world, &key, override_hand);
        match doc.save(&key) {
            Ok(path) => eprintln!("char_bindings: saved {} ({})", key.character, path.display()),
            Err(e) => eprintln!("char_bindings: failed to save {}: {e}", key.character),
        }
    }

    /// One tick of the portal test driver through the window's own actions. False after
    /// it sent Leave (`crate::portal_script`).
    fn portal_script(&mut self) -> io::Result<bool> {
        use crate::portal_script::{Facts, Step};
        if self.portal_script.is_none() {
            return Ok(true);
        }
        let Some(feed) = self.cast_feed.clone() else { return Ok(true) };
        let now = self.now_ms();
        #[cfg(d2r_world_host)]
        if let Some(id) = self.pointer.identity().filter(|id| id.act == 0) {
            if self.portal_den.map(|(seed, _)| seed) != Some(id.seed) {
                let target = crate::portal_script::den_target(id.seed, usize::from(self.session.flags.difficulty)).unwrap_or_else(|e| {
                    eprintln!("portal script: Den warp plan unavailable: {e}");
                    None
                });
                eprintln!("portal script: Den warp plan target {target:?} for seed {}", id.seed);
                self.portal_den = Some((id.seed, target));
            }
        }
        let (belt_scroll, bag_scroll, tome) = crate::portal_script::tp_items(&self.world.items);
        #[cfg(feature = "world")]
        let rooms: Vec<(u8, u16, u16)> = self.world.revealed_world_rooms().iter().map(|r| (r.level, r.tile_x, r.tile_y)).collect();
        #[cfg(not(feature = "world"))]
        let rooms: Vec<(u8, u16, u16)> = Vec::new();
        let position = self.world.position.map(|p| (p.x, p.y));
        let level = self.world.current_level().or_else(|| position.and_then(|p| crate::portal_script::level_at(&rooms, p)));
        let portals = self.pointer.portals_mut();
        let facts = Facts {
            position,
            level,
            warps: portals.script_warps(),
            portals: portals.script_portals(),
            belt_scroll,
            bag_scroll,
            tome,
            den_target: self.portal_den.and_then(|(_, t)| t),
            menu: self.world.waypoints.open().map(|m| m.object),
        };
        let Some(step) = self.portal_script.as_mut().and_then(|s| s.tick(now, &feed, &facts)) else { return Ok(true) };
        match step {
            Step::Walk((x, y)) => {
                // Track scripted runs so a stale standing position cannot trigger a 0x5F during the run.
                // `D2R_SCRIPT_WALK_LANE=0` sends the raw command.
                if std::env::var("D2R_SCRIPT_WALK_LANE").map_or(true, |v| v.trim() != "0") {
                    return self.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true });
                }
                self.session.send(Command::Run(d2_gs::d2gs::Position { x, y }))?;
                Ok(true)
            }
            Step::Hover(unit) => {
                let key = unit.and_then(|(t, id)| self.pointer.portals_mut().script_key(t, id));
                self.pointer.object_input.set_script(key);
                Ok(true)
            }
            Step::Press { unit_type, id } => match self.pointer.portals_mut().script_key(unit_type, id) {
                Some(object) => self.on_action(Action::OperateStash { object }),
                None => {
                    eprintln!("portal script: unit type {unit_type} id {id} has no live pick key");
                    Ok(true)
                }
            },
            Step::StoredToBelt(item) => self.on_action(Action::StoredToBelt(item)),
            Step::UseBelt { slot, item } => self.on_action(Action::UseBelt { slot, item_id: item, on_merc: false }),
            Step::UseItem(item) => self.on_action(Action::UseItem(item)),
            Step::SelectRight(skill) => {
                let weapon_set = self.ui.weapon_set().map(panel_set).unwrap_or(presentation::WeaponSet::One);
                let owner = self.world.hud.skill_owner;
                self.on_action(Action::SelectSkill { side: presentation::SkillSide::Right, skill, source: None, weapon_set, owner })
            }
            Step::CastRight(aim) => self.on_action(Action::Cast { hand: d2_gs::skill_casts::CastHand::Right, aim, stand: false }),
            // the waypoint start, as the cast script's route (window's own press and travel).
            Step::RunToObject(guid) => {
                self.session.send(Command::RunToUnit { unit_type: 2, unit_id: guid })?;
                Ok(true)
            }
            Step::OperateWaypoint(guid) => match self.pointer.stash().waypoint_key(guid) {
                Some(object) => self.on_action(Action::OperateStash { object }),
                None => {
                    eprintln!("portal script: waypoint {guid} is not a live waypoint of the binding");
                    Ok(true)
                }
            },
            Step::Travel { object, level } => {
                let Some(view) = self.waypoint_views.publish(&self.world.waypoints, crate::casts::waypoint_level(&self.world)).filter(|v| v.object == object) else {
                    eprintln!("portal script: no published waypoint menu for object {object}");
                    return Ok(true);
                };
                self.on_action(Action::WaypointTravel { object, opened: view.opened, revision: view.revision, level })
            }
            Step::Leave => {
                self.session.send(Command::Leave)?;
                Ok(false)
            }
        }
    }

    /// One tick of the two-client script through the window's own actions. False after it sent
    /// Leave (`crate::duo_script`).
    fn duo_script(&mut self) -> io::Result<bool> {
        if self.duo_script.is_none() {
            return Ok(true);
        }
        let Some(feed) = self.cast_feed.clone() else { return Ok(true) };
        let now = self.now_ms();
        let after = self.duo_script.as_ref().map_or(0, |s| s.log_seq());
        let mut facts = crate::duo_script::world_facts(&self.world, &self.wire, feed.ready(), after);
        facts.portals = self.pointer.portals().script_portals();
        if let Some(partner) = facts.partner.as_mut()
            && let Some(unit) = self.movement.players.units.get(&partner.id)
        {
            partner.unit = Some(crate::duo_script::PartnerUnit {
                generation: unit.generation,
                drawn: unit.at(now as f64),
                confirmed: (unit.confirmed.x, unit.confirmed.y),
                travel: unit.travel.map(|m| matches!(m.locomotion, movement::locomotion::Locomotion::Run)),
            });
            // tcpip-mp 1212: the partner's derived rates, velocity bonus and last published cast.
            partner.rates = unit.item_speed.rates(unit.attack_rate_base).map(|r| (r.fcr, r.attack_rate_pct()));
            partner.velocity = Some(unit.item_speed.velocity);
            partner.cast = unit.cast.as_ref().map(|c| (c.skill, c.serial));
        }
        if let Some(partner) = facts.partner.as_mut() {
            partner.states = self.world.resistance.unit_states(partner.id); // tcpip-mp 1212
        }
        let Some(step) = self.duo_script.as_mut().and_then(|s| s.tick(now, &feed, &facts)) else { return Ok(true) };
        match step {
            crate::duo_script::Do::Act(action) => self.on_action(action),
            crate::duo_script::Do::OperatePortal(guid) => match self.pointer.portals_mut().script_key(2, guid) {
                Some(object) => self.on_action(Action::OperateStash { object }),
                None => Ok(true),
            },
            crate::duo_script::Do::OperateWaypoint(guid) => match self.pointer.stash().waypoint_key(guid) {
                Some(object) => self.on_action(Action::OperateStash { object }),
                None => {
                    eprintln!("duo: waypoint {guid} is not a live waypoint of the binding");
                    Ok(true)
                }
            },
            crate::duo_script::Do::WaypointTravel { object, level } => {
                let Some(view) = self.waypoint_views.publish(&self.world.waypoints, crate::casts::waypoint_level(&self.world)).filter(|v| v.object == object) else {
                    eprintln!("duo: no published waypoint menu for object {object}");
                    return Ok(true);
                };
                self.on_action(Action::WaypointTravel { object, opened: view.opened, revision: view.revision, level })
            }
            // tcpip-mp 1212: the window's own skill select and cast, as the cast script does.
            crate::duo_script::Do::Select { left, skill } => {
                let side = if left { presentation::SkillSide::Left } else { presentation::SkillSide::Right };
                let weapon_set = self.ui.weapon_set().map(panel_set).unwrap_or(presentation::WeaponSet::One);
                let owner = self.world.hud.skill_owner;
                self.on_action(Action::SelectSkill { side, skill, source: None, weapon_set, owner })
            }
            crate::duo_script::Do::Cast { left, aim } => {
                let hand = if left { d2_gs::skill_casts::CastHand::Left } else { d2_gs::skill_casts::CastHand::Right };
                eprintln!("duo: cast {hand:?} skill {:?} at {aim:?} (mana {:?})", if left { self.world.hud.left_skill } else { self.world.hud.right_skill }, self.world.hud.mana);
                self.on_action(Action::Cast { hand, aim, stand: false })
            }
            crate::duo_script::Do::Leave => {
                self.session.send(Command::Leave)?;
                Ok(false)
            }
        }
    }

    /// Keep the 3D listener at the drawn hero to avoid jumps between server updates. Use the
    /// confirmed position before prediction starts or with `D2R_CLIENT_DRAWN_LISTENER=0`.
    /// The 3D cast sounds of another connected player's 0x4C / 0x4D cast. Whirlwind's `stsound`
    /// goes to [`remote_whirlwind`] (stopped with the spin); the other rows play once at the unit.
    fn remote_cast_sound(&mut self, unit_id: u32, skill: u32) {
        // Native Ward owns both rows together, after the peer tracker consumes this frame.
        if crate::cast_sounds::RemoteWardSounds::owns(skill) {
            return;
        }
        let remote = self.movement.players.units.get(&unit_id);
        let class = remote.map(|u| u.class);
        let confirmed = remote.map(|u| [f32::from(u.confirmed.x), f32::from(u.confirmed.y)]);
        let drawn = remote.map(|u| u.at(self.now_ms() as f64));
        let listener = self.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]);
        let whirlwind = remote_whirlwind::on() && u16::try_from(skill).is_ok_and(|s| self.casts.is_whirlwind(s));
        let start_row = |id| crate::cast_sounds::CastSounds::installed().and_then(|t| t.row(id)).and_then(|r| r.stsound.clone());
        let own_row = whirlwind.then(|| start_row(skill)).flatten();
        // A Whirlwind row without its own `stsound` still loops the retail spin voice.
        let ww_row = own_row.clone().or_else(|| {
            (whirlwind && d2r_assets::skill_identity::retail(remote_whirlwind::WHIRLWIND_SKILL))
                .then(|| start_row(remote_whirlwind::WHIRLWIND_SKILL))
                .flatten()
        });
        crate::cast_sounds::play_other_cast_filtered(
            &mut self.sounds,
            &self.world.items,
            class,
            unit_id,
            skill,
            confirmed,
            listener,
            |row| own_row.as_deref().is_none_or(|ww| !row.eq_ignore_ascii_case(ww)),
        );
        if let (Some(row), Some(at), Some(l)) = (ww_row.as_deref(), drawn, self.sound_listener())
            && crate::cast_sounds::on()
        {
            let now = self.now_ms();
            self.remote_whirlwind.on_cast(&mut self.sounds, row, unit_id, at, l, now);
        }
    }

    /// Once per pass, the other players' Whirlwind voices follow their confirmed state 174 and drawn points.
    fn remote_whirlwind_tick(&mut self) {
        if !remote_whirlwind::on() || !crate::cast_sounds::on() {
            self.remote_whirlwind.reset(&mut self.sounds);
            return;
        }
        // Tracked spins keep their own row; only unseen spinners need the retail one.
        let default_row = d2r_assets::skill_identity::retail(remote_whirlwind::WHIRLWIND_SKILL)
            .then(|| crate::cast_sounds::CastSounds::installed().and_then(|t| t.row(remote_whirlwind::WHIRLWIND_SKILL)).and_then(|r| r.stsound.clone()))
            .flatten();
        let now = self.now_ms();
        let listener = self.sound_listener();
        let own = self.world.player_id;
        let units = &self.movement.players.units;
        let states = &self.wire.states.units;
        let spinning = |g: u32| states.get(&(0, g)).is_some_and(|s| s.contains(&remote_whirlwind::WHIRLWIND_STATE));
        let spinners: Vec<u32> = states
            .iter()
            .filter(|((kind, g), s)| {
                *kind == 0
                    && Some(*g) != own
                    && units.get(g).is_some_and(|u| u.life == movement::others::OtherLife::Alive)
                    && s.contains(&remote_whirlwind::WHIRLWIND_STATE)
            })
            .map(|((_, g), _)| *g)
            .collect();
        let at = |g: u32| {
            units
                .get(&g)
                .filter(|u| Some(g) != own && u.life == movement::others::OtherLife::Alive)
                .map(|u| u.at(now as f64))
        };
        self.remote_whirlwind.sync(&mut self.sounds, default_row.as_deref(), at, spinning, spinners, listener, now);
    }

    fn sound_listener(&self) -> Option<[f32; 2]> {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let confirmed = self.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]);
        if !*ON.get_or_init(|| std::env::var("D2R_CLIENT_DRAWN_LISTENER").map_or(true, |v| v.trim() != "0")) {
            return confirmed;
        }
        self.movement.predicted(self.now_ms()).or(confirmed)
    }

    /// the queued portal, shrine, stairs and door sounds, 3D at their unit with the player as listener
    /// (a shrine sound plays on the activating player, here when that is us), then the portals', shrines', and
    /// opened waypoints' HD state loops (`crate::portal_pick::PortalBinding::run_loops`). Called after each
    /// world frame and each loop tick.
    fn portal_sounds(&mut self) {
        let here = self.sound_listener();
        let solo = self.world.party.others() == 0;
        let world_ready = crate::presentation::world_audio_ready();
        self.pointer.portals_mut().set_solo(solo); // Solo portal label
        #[cfg(d2r_world_host)]
        if shared_enabled(self.session.d2r_profile()) {
            crate::chronicle::set_local_player(self.world.player_id);
            self.pointer.portals_mut().sync_chronicle_portals_by_owner(crate::chronicle::mask);
            self.pointer.portals_mut().sync_chronicle_footsteps(
                crate::chronicle::owners().into_iter().filter_map(|(id, flags)| (flags & 1 != 0).then_some(id)),
            );
        }
        // Never start waypoint/portal/shrine loops during a black loading screen before the 3D
        // world is drawn (and stop stale loops immediately while a loading screen covers an act transition).
        let opened_wps = if world_ready { self.pointer.stash().opened_waypoints() } else { Vec::new() };
        self.pointer.portals_mut().sync_waypoint_loops(&opened_wps);
        let mut extra_loops = if world_ready { self.pointer.doors().active_loops() } else { Vec::new() };
        if world_ready {
            // Sync active 3D positional loops for living summons & traps (`bladecreeper` -> `bladecreeper_emerge_1`,
            // `lightningsentry`/`deathsentry`/`chargeboltsentry` -> `lightninggenerator_loop`, `hydra1..3`/`firegolem` ->
            // `object_fire_loop_brazier`). Pick the nearest living emitter per shared sound so multiple traps/hydras share
            // one clean 3D loop and stop immediately on death, despawn, or act change.
            let mut nearest_by_sound: std::collections::BTreeMap<&'static str, (f32, u32, [f32; 2])> =
                std::collections::BTreeMap::new();
            for unit in self.world.monsters.units().filter(|u| u.alive()) {
                let Some(mid) = unit.class.id.as_deref() else { continue };
                let sound = match mid.trim().to_ascii_lowercase().as_str() {
                    "bladecreeper" => "bladecreeper_emerge_1",
                    "lightningsentry" | "deathsentry" | "chargeboltsentry" => "lightninggenerator_loop",
                    "hydra1" | "hydra2" | "hydra3" | "firegolem" => "object_fire_loop_brazier",
                    // Living Acts I–V `monsounds.txt` `Init` `Loop=1` ambient monster loops (stop cleanly on
                    // death, despawn, or act change via `sync_extra_loops` — zero voice leaks).
                    "mephisto" | "ubermephisto" => "mephisto_loop",
                    "willowisp1" | "willowisp2" | "willowisp3" | "willowisp4" | "willowisp5" | "willowisp6"
                    | "willowisp7" | "willowisp8" => "willowisp_loop",
                    "fingermage1" | "fingermage2" | "fingermage3" => "fingermage_loop",
                    "mosquito1" | "mosquito2" | "mosquito3" | "mosquito4" => "mosquito_loop",
                    "swarm1" | "swarm2" | "swarm3" | "swarm4" => "swarm_loop",
                    "crownest1" | "crownest2" | "crownest3" | "crownest4" | "suckernest1" | "suckernest2"
                    | "suckernest3" | "suckernest4" => "hawknest_loop",
                    "evilhut" | "demonspawner" | "minionspawner1" | "minionspawner2" | "minionspawner3"
                    | "minionspawner4" | "minionspawner5" | "minionspawner6" | "minionspawner7"
                    | "minionspawner8" => "object_fire_loop_house",
                    "flyingscimitar" => "scimitar_appear_1",
                    _ => continue,
                };
                let at = [f32::from(unit.position.x), f32::from(unit.position.y)];
                let dist = here.map_or(0.0, |h| (at[0] - h[0]).hypot(at[1] - h[1]));
                let key = match sound {
                    "bladecreeper_emerge_1" => 0x8000_0001u32,
                    "lightninggenerator_loop" => 0x8000_0002u32,
                    "object_fire_loop_brazier" => 0x8000_0003u32,
                    "mephisto_loop" => 0x8000_0004u32,
                    "willowisp_loop" => 0x8000_0005u32,
                    "fingermage_loop" => 0x8000_0006u32,
                    "mosquito_loop" => 0x8000_0007u32,
                    "swarm_loop" => 0x8000_0008u32,
                    "hawknest_loop" => 0x8000_0009u32,
                    "object_fire_loop_house" => 0x8000_000Au32,
                    _ => 0x8000_000Bu32,
                };
                match nearest_by_sound.get(sound) {
                    Some(&(best_d, _, _)) if dist >= best_d => {}
                    _ => {
                        nearest_by_sound.insert(sound, (dist, key, at));
                    }
                }
            }
            for (sound, (_, key, at)) in nearest_by_sound {
                extra_loops.push((key, sound.to_owned(), at));
            }
        }
        self.pointer.portals_mut().sync_extra_loops(&extra_loops);
        let wp_sounds = self.pointer.stash_mut().take_sounds();
        let door_sounds = self.pointer.doors_mut().take_sounds();
        let portal_sounds = self.pointer.portals_mut().take_sounds();
        if world_ready {
            for (sound, emitter) in wp_sounds.into_iter().chain(door_sounds) {
                match here {
                    Some(here) => self.sounds.play_at(sound, emitter, here),
                    None => self.sounds.play_resolved(sound),
                }
            }
            for s in portal_sounds {
                match here {
                    Some(here) => {
                        let emitter = if s.player.is_some() && s.player == self.world.player_id { here } else { s.emitter };
                        self.sounds.play_at(s.sound, emitter, here);
                    }
                    None => self.sounds.play_resolved(s.sound),
                }
            }
            if let Some(here) = here {
                // `portals` owns both portal loops and the single `object_waypoint_fire_loop`
                // per lit waypoint (synced via `sync_waypoint_loops` above, gated on `world_ready`).
                self.pointer.portals_mut().run_loops(&mut self.sounds, here);
            }
        } else {
            self.pointer.portals_mut().drain_stopped_loops(&mut self.sounds);
        }
        // Always drain ambient critter audio cues so stale cues never accumulate across loading screens,
        // and play them only while the world is visible.
        #[cfg(feature = "world")]
        for (sound, pos_hd, rel_hd) in d2r_render::world_host::ambient_critters::take_sounds_rel() {
            if !world_ready {
                continue;
            }
            // The critter position is plan-local HD, not a world
            // sub-tile, so `pos_hd * 0.5` put every cue far from the listener (silent beyond the falloff). Place the
            // emitter at the hero plus the hero-relative HD offset / 2. `D2R_CRITTER_SOUND_REL=0` restores the old
            // placement.
            static REL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let rel_on = *REL.get_or_init(|| std::env::var("D2R_CRITTER_SOUND_REL").map_or(true, |v| v.trim() != "0"));
            let at = match here {
                Some(h) if rel_on => [h[0] + rel_hd[0] * 0.5, h[1] + rel_hd[1] * 0.5],
                _ => [pos_hd[0] * 0.5, pos_hd[1] * 0.5],
            };
            match here {
                Some(here) => {
                    self.sounds.play_at(&sound, at, here);
                    #[cfg(d2r_private_overlay)]
                    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/play/_hook_play_stmt.rs"));
                }
                None => self.sounds.play_resolved(&sound),
            }
        }
        // On 1.14d, clicking an unlit (mode 0)
        // out-of-town WP unlocks it and sends 0x0E mode=1 without 0x63. Follow up with 0x13 so the menu opens
        // on the user's very first click (matching D2R retail; D2R_WAYPOINT_FIRST_CLICK_MENU=0 off).
        let first_click_menu = std::env::var_os("D2R_WAYPOINT_FIRST_CLICK_MENU").is_none_or(|v| v != "0");
        for wp_key in self.pointer.stash_binding_mut().take_activated_waypoints() {
            if first_click_menu
                && self.waypoint_press.pending_key() == Some(wp_key)
                && !self.world.waypoints.is_open()
                && let Ok(command) = self.waypoint_guard.interact(&self.world.waypoints, wp_key.guid)
            {
                let _ = self.session.send_waypoint(&command);
            }
        }
        // S2C 0x89 scripted quest setpiece events, vis events, camera shakes, stingers, and audio.
        let now_ms = self.now_ms();
        self.quest_setpieces.on_quest_event(self.wire.quests.last_event, &mut self.sounds, now_ms);
        if self.quest_setpieces.take_cairn_stones_silence(now_ms) {
            self.pointer.portals_mut().set_cairn_stones_silenced(true);
        }
        self.quest_setpieces.sync_vis_events(
            crate::casts::hero_level(&self.world),
            self.wire.quests.environment,
            self.area_voice.picks().map(|p| p.as_slice()),
            self.world.quests.game_flags(),
            self.world.quest_record.as_ref(),
        );
    }

    /// harro test driver (ZIP 47 stash chest, `stashbehind`): the stamped plan grid (`movement.planner`, the
    /// server's objects included) in the 9 x 9 sub-tiles around the Bank, rows of increasing y, x left to right:
    /// `B` the Bank's sub-tile, `H` the hero, `#` not open (blocked or unknown), `.` open.
    fn bank_grid(&self, bank: (u16, u16), hero: Option<(u16, u16)>) -> String {
        let Some(p) = self.movement.planner.as_ref() else { return "(no plan grid)".into() };
        let mut rows = Vec::new();
        for dy in -4i64..=4 {
            let mut row = String::new();
            for dx in -4i64..=4 {
                let (x, y) = (i64::from(bank.0) + dx, i64::from(bank.1) + dy);
                let open = p.grid.cell_open(x - p.origin[0], y - p.origin[1]);
                let c = if hero.is_some_and(|h| (i64::from(h.0), i64::from(h.1)) == (x, y)) {
                    'H'
                } else if (dx, dy) == (0, 0) {
                    if open { 'b' } else { 'B' }
                } else if open {
                    '.'
                } else {
                    '#'
                };
                row.push(c);
            }
            rows.push(row);
        }
        format!("x {}..{} y {}..{}: {}", i64::from(bank.0) - 4, i64::from(bank.0) + 4, i64::from(bank.1) - 4, i64::from(bank.1) + 4, rows.join("/"))
    }

    /// drharro test driver: the nearest live, selectable waypoint (key, server subtile) to `at`.
    fn nearest_waypoint(&self, at: (u16, u16)) -> Option<(crate::stash_pick::ObjectKey, [i32; 2])> {
        self.pointer.stash().live_waypoints().into_iter()
            .map(|(key, subtile, _, _)| (key, [subtile[0].floor() as i32, subtile[1].floor() as i32]))
            .min_by_key(|(_, p)| (p[0] - i32::from(at.0)).abs().max((p[1] - i32::from(at.1)).abs()))
    }

    /// quests test driver: one line of the confirmed quest state (`Move::QuestReport`). Words are the
    /// player's record of this difficulty (0x28), `-` before the server sent one; status the 0x52 bytes with the
    /// kept 0x5D applied by the server order (`QuestStatusState::log_status`).
    fn quest_report(&self) -> String {
        let words = |r: Option<&d2_gs::quest_record::QuestRecord>| match r {
            Some(r) => (0..41u8).map(|q| format!("{:04x}", r.word(q).unwrap_or(0))).collect::<Vec<_>>().join(" "),
            None => "-".into(),
        };
        let status = match self.world.quests.log_status() {
            Some(s) => (0..41u8).map(|q| format!("{}", s.get(q).unwrap_or(0))).collect::<Vec<_>>().join(","),
            None => "-".into(),
        };
        let (level, act) = script_area(&self.world);
        format!(
            "quests report: level {level:?} act {act:?} difficulty {:?} skill points {:?} stat points {:?} | player words [{}] | game words [{}] | status [{status}] | last 0x5D {:?} | npc texts {:?}",
            self.world.quest_difficulty(),
            self.world.hud.attributes.get(&5),
            self.world.hud.attributes.get(&4),
            words(self.world.quest_record.as_ref()),
            words(self.world.quests.game_flags()),
            self.world.quests.messages().map(|m| (m.quest_id, m.flags, m.state, m.count)).collect::<Vec<_>>(),
            self.world.quest_texts.offer().map(|o| (o.unit, o.texts.iter().map(|t| (t.menu, t.string_id)).collect::<Vec<_>>(), o.answered.clone())),
        )
    }

    /// travel test driver: the facts of a travel case at its check (`crate::travel`).
    fn travel_facts(&mut self, want: u16, from: u16, kind: u8, position: Option<(u16, u16)>) -> crate::travel::CaseFacts {
        use crate::portal_pick::landing_distance as cheb;
        use crate::travel::{CaseFacts, Landing};
        let landing = position.and_then(|at| match Landing::of(kind) {
            Landing::Waypoint => self.nearest_waypoint(at).map(|(_, p)| ("waypoint".to_string(), cheb(at, [p[0] as f32, p[1] as f32]))),
            Landing::ReturnWarp => self.pointer.portals().script_return_warp_landing(want, from, at),
            // Town portals and the quest portals (the Arcane Sanctuary red portal 298, the Hell gate 342).
            Landing::Portal => self.pointer.portals().script_portals().into_iter().map(|o| (o.1, o.3))
                .chain(self.pointer.portals().script_quest_objects().into_iter()
                    .filter(|o| matches!(o.1, 298 | 342)).map(|o| (o.1, o.3)))
                .map(|o| (format!("portal object {}", o.0), cheb(at, o.1)))
                .min_by_key(|o| o.1),
            Landing::PortalSpot => self.movement_script.as_ref().and_then(|m| m.portal_spot).map(|p| ("town portal spot".to_string(), cheb(at, p))),
            Landing::None => None,
        });
        let (unscripted, travel_ms) = self.movement_script.as_ref().map(|m| (m.stray.clone(), m.travel_ms)).unwrap_or_default();
        CaseFacts {
            want,
            from,
            kind,
            level: crate::casts::arrival_level(&self.world),
            position,
            in_town: self.world.in_town(),
            landing,
            unscripted,
            travel_ms,
            menu_open: self.world.waypoints.is_open(),
        }
    }

    /// travel test driver (`TownPortal`): cast a Town Portal with the tome, else a belt or bag scroll, then wait
    /// (repeating the step) until a selectable portal object (opened, not still opening) stands within 8 subtiles;
    /// gives up 10 s after the cast.
    fn town_portal(&mut self, position: Option<(u16, u16)>) -> (String, io::Result<bool>) {
        const NEAR: i32 = 8;
        const GIVE_UP_MS: u64 = 10_000;
        const RECAST_MS: u64 = 3_000;
        let now = self.now_ms();
        let near = position.and_then(|at| {
            self.pointer.portals().script_quest_objects().into_iter()
                .filter(|o| o.1 == 59 && o.4)
                .map(|o| (o.0.guid, (o.3[0].floor() as i32 - i32::from(at.0)).abs().max((o.3[1].floor() as i32 - i32::from(at.1)).abs()), o.3))
                .filter(|o| o.1 <= NEAR)
                .min_by_key(|o| o.1)
        });
        let cast = self.movement_script.as_ref().and_then(|m| m.portal_cast);
        match (cast, near) {
            (Some(at), Some((id, d, spot))) => {
                if let Some(m) = self.movement_script.as_mut() {
                    m.portal_cast = None;
                    m.portal_spot = Some(spot);
                }
                (format!("town portal {id} stands {d} subtiles away, {} ms after the cast", now.saturating_sub(at)), Ok(true))
            }
            (Some(at), None) if now >= at + GIVE_UP_MS => {
                if let Some(m) = self.movement_script.as_mut() {
                    m.portal_cast = None;
                }
                (format!("no town portal within {NEAR} subtiles {} ms after the cast", now - at), Ok(true))
            }
            // travel: the server drops a use while the hero is in hit recovery (a crowd at a cave mouth, the
            // item use timed out): cast again every RECAST_MS until the give-up.
            (Some(at), None) if now >= self.movement_script.as_ref().and_then(|m| m.portal_recast).unwrap_or(at) + RECAST_MS => {
                let (what, done) = self.use_town_portal();
                if let Some(m) = self.movement_script.as_mut() {
                    m.portal_recast = Some(now);
                }
                self.again_now();
                (format!("town portal cast again: {what}"), done.unwrap_or(Ok(true)))
            }
            (Some(_), None) => {
                self.again_now();
                ("waiting for a selectable town portal".into(), Ok(true))
            }
            (None, _) => {
                let (what, done) = self.use_town_portal();
                let Some(done) = done else { return (what, Ok(true)) };
                if let Some(m) = self.movement_script.as_mut() {
                    m.portal_cast = Some(now);
                    m.portal_recast = None;
                }
                self.again_now();
                (format!("town portal cast: {what}"), done)
            }
        }
    }

    /// travel: use the Town Portal tome, else a belt scroll, else a bag scroll. `None`: nothing to use.
    /// travel: class 0 of `NpcGo` / `NpcTalk` is the scroll seller of the current town
    /// ([`crate::move_script::scroll_vendor`]).
    fn scroll_vendor(&self, class: u16) -> u16 {
        crate::move_script::scroll_vendor(class, crate::casts::arrival_level(&self.world))
    }

    /// travel (`Move::BuyFill`): the Shift buy of the open store's `code` item at its shown price.
    fn buy_fill(&mut self, code: &str) -> (String, io::Result<bool>) {
        let Some(npc) = self.merchant.npc() else { return ("the store is not open".into(), Ok(true)) };
        let tome = match code {
            "tsc" => Some("tbk"),
            "isc" => Some("ibk"),
            _ => None,
        };
        if tome.is_some_and(|t| self.world.items.all_own_bag_tomes_full(t)) {
            return (format!("every carried tome for {code} is full"), Ok(true));
        }
        let opened = self.merchant.opens();
        let gold = self.world.hud.attributes.get(&14).copied().map(|g| g.saturating_add(self.world.hud.attributes.get(&15).copied().unwrap_or(0)));
        let rows: Vec<(u32, u8)> = self.merchant.stock().map(|e| (e.item, e.page))
            .filter(|&(id, _)| self.world.items.get(id).and_then(|i| i.code.as_ref().map(|c| c.as_str() == code)) == Some(true))
            .collect();
        let pick = rows.into_iter().find_map(|(id, page)| self.vendor_store_price(opened, id).map(|p| (id, page, p)));
        match pick {
            Some((item_id, tab, price)) => (format!("Shift VendorBuy {code} item {item_id} tab {tab} at {price} each (gold {gold:?}, tomes {})", self.tome_quantities()),
                self.on_action(Action::VendorBuy { npc, opened, item_id, tab, shift: true, shown: Some(price), asked: true })),
            None => (format!("no priced {code} in the store (gold {gold:?})"), Ok(true)),
        }
    }

    /// travel: the confirmed quantity of every carried Tome of Town Portal (`None`: not decoded), for the logs.
    fn tome_quantities(&self) -> String {
        let q: Vec<(u32, Option<u32>)> = self.world.items.items()
            .filter(|i| self.world.items.is_local(i) && i.code.as_ref().is_some_and(|c| c.as_str() == "tbk"))
            .map(|i| (i.id, match &i.tail {
                crate::live_items::InstanceTail::Decoded { tail, .. } => tail.quantity.value().map(u32::from),
                _ => None,
            }))
            .collect();
        format!("{q:?}")
    }

    fn use_town_portal(&mut self) -> (String, Option<io::Result<bool>>) {
        let (belt, bag, tome) = crate::portal_script::tp_items(&self.world.items);
        match (tome, belt, bag) {
            (Some(tome), _, _) => (format!("UseItem tome {tome} (tome quantities {})", self.tome_quantities()), Some(self.on_action(Action::UseItem(tome)))),
            (None, Some((slot, item)), _) => (format!("UseBelt slot {slot} scroll {item}"), Some(self.on_action(Action::UseBelt { slot, item_id: item, on_merc: false }))),
            (None, None, Some(scroll)) => (format!("UseItem scroll {scroll}"), Some(self.on_action(Action::UseItem(scroll)))),
            (None, None, None) => ("no Town Portal tome or scroll".into(), None),
        }
    }

    /// drharro test driver: the step that just ran runs again (`MoveScript::again`).
    fn again_now(&mut self) {
        let now = self.now_ms();
        if let Some(m) = self.movement_script.as_mut() {
            m.again(now);
        }
    }

    /// gate test driver (`crate::move_script` `WalkTo` / `Roof` / `RoofWalk`): one approach tick toward the act
    /// subtile `dest`. `Ok(d)`: within `tol` (done); `Err(d)`: no closer for `APPROACH_STALL_MS` (done, stopped);
    /// otherwise the run leg sent along the client's route (the step repeats).
    fn approach(&mut self, name: &'static str, here: (u16, u16), dest: (u16, u16), tol: u32, feed: &crate::casts::CastFeed)
        -> Result<Result<u32, u32>, (String, io::Result<bool>)> {
        let d = (i32::from(dest.0) - i32::from(here.0)).unsigned_abs().max((i32::from(dest.1) - i32::from(here.1)).unsigned_abs());
        let now = self.now_ms();
        let Some(m) = self.movement_script.as_mut() else { return Ok(Err(d)) };
        if d <= tol {
            m.approach = None;
            return Ok(Ok(d));
        }
        // stall (gate): progress is the straight distance or the route left shrinking. The route left is that of
        // the window's answer for `dest` planned from this very cell (`route_step` uses no other); a detour
        // around a building runs away from the target while its route gets shorter.
        let (route, pending) = feed.route();
        let route_left = route.as_ref().and_then(|(t, p)| {
            if *t != [dest.0, dest.1] || p.first() != Some(&[here.0, here.1]) {
                return None;
            }
            crate::gate_approach::route_left(p, *t)
        });
        let mut progress = match m.approach.filter(|a| a.0 == name) {
            Some((_, p)) => p.sample(d, route_left, now),
            None => crate::gate_approach::Progress::start(d, route_left, now),
        };
        // Early returns (including pending routes and unit escapes) break the write streak.
        let previous = progress.roof_run.take();
        m.approach = Some((name, progress));
        let best = progress.best_d;
        if progress.stalled(now, crate::move_script::APPROACH_STALL_MS) {
            m.approach = None;
            return Ok(Err(d));
        }
        // When the route step is pending, wait for the next window frame. A direct run toward
        // the distant target can stop at a wall.
        let (x, y) = if d2r_game::client_route::on() {
            match crate::cast_script::route_step(feed, here, dest) {
                Some(p) => p,
                None => {
                    self.again_now();
                    return Err((format!("route pending from {here:?} toward {dest:?} (d {d}, closest {best}{})", route_note(route_left)), Ok(true)));
                }
            }
        } else {
            crate::cast_script::follow_route(feed, here, dest)
        };
        // gate-flakes 1210 (`crate::gate_edge` module note): a far leg that only the confirmed cell reaches (the
        // drawn hero ahead on its A* path is beyond the source path's 18 sub-tiles) flips the lane's sends; the step runs
        // to the farthest cell of the leg's path that the confirmed cell and those starts all reach.
        let edge = self.edge_leg(here, (x, y), now);
        let edge_note = edge.as_ref().map_or(String::new(), |e| match e.run {
            Some(r) => format!("; edge: the leg [{x}, {y}] is beyond the source path from {:?} ahead, run to {r:?} on its path{}", e.from, if crate::gate_edge::edge_on() { "" } else { " (off: the leg is sent)" }),
            None => format!("; edge: the leg [{x}, {y}] is beyond the source path from {:?} ahead, no shorter run on its path (the leg is sent)", e.from),
        });
        let (x, y) = match edge.as_ref().and_then(|e| e.run).filter(|_| crate::gate_edge::edge_on()) {
            Some(r) => (r[0], r[1]),
            None => (x, y),
        };
        // gate-roof 1210 (`crate::gate_block` module note): a pack standing on the leg (or the hero's own hireling
        // beside him in town) ends the server path (and the lane's send) on the hero's own cell. Proven on the plan
        // grid, the step escapes after a few such ticks (a Teleport hop along its route out of town, a sidestep run
        // otherwise) and waits for the landing; the block is logged on every run leg it holds for.
        let block = self.movement.unit_block(d2_gs::d2gs::Position { x: here.0, y: here.1 }, d2_gs::d2gs::Position { x, y }, now);
        let block_note = block.as_ref().map_or(String::new(), |b| format!(
            "; units block: {} unit(s) in the collision, the server path ends on {:?} with them and on {:?} without (nearest {:?})", b.units, b.with, b.without, b.nearest));
        let can = crate::gate_block::escape_on();
        let tick = self.movement_script.as_mut().map(|m| m.escape.note(name, here, block.is_some(), can, now));
        match tick {
            Some(crate::gate_block::Escape::Wait { from, since }) => {
                self.again_now();
                return Err((format!("unit escape: waiting for the escape from {from:?} to land ({} ms; toward {dest:?}, d {d}, closest {best})", now.saturating_sub(since)), Ok(true)));
            }
            Some(crate::gate_block::Escape::Escape { nth }) => {
                let cap = crate::gate_block::ESCAPE_CAP;
                let teleport = self.world.hud.right_skill.is_some_and(is_retail_teleport) && self.world.in_town() == Some(false);
                if teleport {
                    let hop = crate::cast_script::teleport_route_hop(feed, here, dest)
                        .unwrap_or_else(|| crate::gate_block::clip_hop(here, (x, y), crate::cast_script::TP_ROUTE_REACH));
                    let ground = d2_gs::d2gs::Position { x: hop.0, y: hop.1 };
                    let right = crate::casts::CastPress { right: true, free: true, ..Default::default() };
                    if let Some(press) = crate::casts::PointerCast::press(right, None, Some(ground), Some(crate::casts::TELEPORT), self.pointer.identity(), None) {
                        let sent = self.on_action(Action::PointerCast(press));
                        self.again_now();
                        return Err((format!("unit escape {nth}/{cap}: Teleport hop to [{}, {}] past the pack on the run leg [{x}, {y}] toward {dest:?} (d {d}, closest {best}{}){block_note}",
                            hop.0, hop.1, route_note(route_left)), sent));
                    }
                }
                let side = self.movement.sidestep(d2_gs::d2gs::Position { x: here.0, y: here.1 }, d2_gs::d2gs::Position { x, y }, now);
                if let Some([sx, sy]) = side {
                    let sent = self.on_action(Action::Move { target: d2_gs::d2gs::Position { x: sx, y: sy }, run: true });
                    self.again_now();
                    return Err((format!("unit escape {nth}/{cap}: sidestep run to [{sx}, {sy}] around the units on the run leg [{x}, {y}] toward {dest:?} (in town {:?}, teleport {teleport}; d {d}, closest {best}{}){block_note}",
                        self.world.in_town(), route_note(route_left)), sent));
                }
                if let Some(m) = self.movement_script.as_mut() {
                    m.escape.cancel();
                }
                eprintln!("gate-roof unit escape {nth}/{cap}: no escape from {here:?} (in town {:?}, teleport {teleport}, no reachable sidestep sub-tile){block_note}", self.world.in_town());
            }
            _ => {}
        }
        // Only a current Rogue cottage route may collect successful writes.
        // On any other path the sample taken above is discarded.
        use crate::gate_approach::{rogue_roof, RoofAction, RoofRun};
        let placement = self.movement.placement_epoch;
        let roof = if rogue_roof(name) && block.is_none() && edge.is_none()
            && self.movement.planner.is_some() && d2r_game::client_route::on()
            && !pending && route_left.is_some()
            && let Some((_, points)) = route.as_ref()
            && let Some(script) = self.movement_script.as_ref()
            && let Some((step, id, centre)) = script.roof_target.as_ref()
            && *step == name && *centre == dest
            && crate::gate_approach::roof_snapshot(
                feed, id, dest, points, crate::casts::hero_level(&self.world), script.roof_origin.map(|o| o.0),
            )
        {
            RoofRun::current(previous, points, [here.0, here.1], [x, y], [dest.0, dest.1], placement, now)
        } else {
            None
        };
        let mut note = String::new();
        let sent = if let Some(run) = roof {
            let requested = match run.action(now, || {
                self.movement.sidestep(d2_gs::d2gs::Position { x: here.0, y: here.1 }, d2_gs::d2gs::Position { x, y }, now)
            }) {
                RoofAction::Run => [x, y],
                RoofAction::Short(p) => {
                    note = format!("; stationary roof retry via {p:?}");
                    p
                }
                RoofAction::AwaitPosition => {
                    if let Some((_, p)) = self.movement_script.as_mut().and_then(|m| m.approach.as_mut()) {
                        p.roof_run = Some(run);
                    }
                    self.again_now();
                    return Err((format!("waiting for confirmed movement from {here:?} toward {dest:?} after roof retry (d {d}, closest {best})"), Ok(true)));
                }
            };
            let target = d2_gs::d2gs::Position { x: requested[0], y: requested[1] };
            let action = Action::MoveInPlacement { target, run: true, placement_epoch: placement };
            let mut point = None;
            self.prepare_action(action, &mut point, None).map(|running| {
                let next = run.write(requested, point.as_ref(), |cmd| self.write_point(cmd, None));
                if next.is_none() {
                    note.push_str("; requested run not written exactly");
                }
                if let Some((_, p)) = self.movement_script.as_mut().and_then(|m| m.approach.as_mut()) {
                    p.roof_run = next;
                }
                running
            })
        } else {
            self.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true })
        };
        self.again_now();
        Err((format!("run leg -> [{x}, {y}] toward {dest:?} (d {d}, closest {best}{}){block_note}{edge_note}{note}", route_note(route_left)), sent))
    }

    /// gate-flakes 1210 (test driver, `crate::gate_edge::edge_leg`): the edge test of the run leg `leg` from the
    /// confirmed cell `here` and the lane's drawn start cells (the drawn point's rounded and floor/ceil sub-tiles).
    fn edge_leg(&self, here: (u16, u16), leg: (u16, u16), now: u64) -> Option<crate::gate_edge::EdgeLeg> {
        let planner = self.movement.planner.as_ref()?;
        let cell = |x: f32, y: f32| [x.clamp(0., 65_535.) as u16, y.clamp(0., 65_535.) as u16];
        let starts: Vec<[u16; 2]> = self.movement.request_focus(now).map_or_else(Vec::new, |d| {
            vec![cell(d[0].round(), d[1].round()), cell(d[0].floor(), d[1].floor()), cell(d[0].ceil(), d[1].floor()), cell(d[0].floor(), d[1].ceil()), cell(d[0].ceil(), d[1].ceil())]
        });
        crate::gate_edge::edge_leg(planner, [here.0, here.1], &starts, [leg.0, leg.1], crate::gate_edge::WALK_MASK)
    }

    /// gate-kurast 1210 (test driver, `BossNav` action 6 in town): one [`Self::approach`] tick toward the
    /// waypoint `wp`; done within 5 sub-tiles, or stopped when the hero makes no progress for
    /// `APPROACH_STALL_MS`. Waiting for a route avoids alternating between a blocked direct
    /// path and the next planned leg.
    fn town_wp_walk(&mut self, name: &'static str, here: (u16, u16), wp: (u16, u16), tries: u32, feed: &crate::casts::CastFeed) -> (String, io::Result<bool>) {
        let now = self.now_ms();
        if let Some(m) = self.movement_script.as_mut() {
            m.town_waypoint(here, wp, feed, now, self.world.waypoints.is_open());
        }
        match self.approach(name, here, wp, 5, feed) {
            Ok(Ok(d)) => (format!("BossNav reached WP {:?} (d={d}, tries={tries})", [wp.0, wp.1]), Ok(true)),
            Ok(Err(d)) => (format!("BossNav town WP walk stopped at {here:?}, d={d} from {:?} (no progress, tries={tries})", [wp.0, wp.1]), Ok(true)),
            Err((text, sent)) => (format!("BossNav town WP walk: {text} (try {tries})"), sent),
        }
    }

    /// drharro test driver (`vendor`): the bag items (id, location) of the published inventory.
    fn bag_items(&mut self) -> Vec<(u32, presentation::Location)> {
        self.world.items.view().items.iter()
            .filter(|v| matches!(v.location, presentation::Location::Bag { .. }))
            .map(|v| (v.id, v.location.clone()))
            .collect()
    }

    /// drharro test driver: one `shrine` hunt step (`crate::move_script::hunt`).
    fn shrine_hunt(&mut self, position: Option<(u16, u16)>, feed: &crate::casts::CastFeed) -> (String, io::Result<bool>) {
        use crate::move_script::{hunt, Hunt};
        if self.movement_script.as_ref().is_some_and(|m| m.shrine_done()) {
            // drharro test driver (`D2R_MOVE_SHRINE_WALK=1`): a zig-zag walk while the shrine state is held.
            let now = self.now_ms();
            if let (Some((dx, dy)), Some(here)) = (self.movement_script.as_mut().and_then(|m| m.shrine_walk_leg(now)), position) {
                let target = d2_gs::d2gs::Position { x: (i32::from(here.0) + dx) as u16, y: (i32::from(here.1) + dy) as u16 };
                return (format!("walk leg ({dx}, {dy}) to [{}, {}] after the press", target.x, target.y), self.on_action(Action::Move { target, run: false }));
            }
            return ("pressed already".into(), Ok(true));
        }
        let (Some(here), Some(false)) = (position, self.world.in_town()) else {
            return (format!("waiting for the destination (level {:?}, in_town {:?})", self.world.current_level(), self.world.in_town()), Ok(true));
        };
        let level = self.world.current_level();
        let origin = match self.movement_script.as_mut() {
            Some(m) => *m.hunt_origin.get_or_insert(here),
            None => here,
        };
        let mut live = self.pointer.portals().script_shrines();
        if crate::move_script::shrine_buff_only() {
            live.retain(|s| crate::move_script::shrine_buff_type(s.1));
        }
        let shrines: Vec<([i32; 2], bool)> = live.iter().map(|s| ([s.3[0].floor() as i32, s.3[1].floor() as i32], s.2 == 0 && s.4)).collect();
        #[cfg(feature = "world")]
        let rooms: Vec<(u16, u16)> = self.world.revealed_world_rooms().iter()
            .filter(|r| level.is_none_or(|l| u16::from(r.level) == l))
            .map(|r| (r.tile_x.saturating_mul(5).saturating_add(20), r.tile_y.saturating_mul(5).saturating_add(20)))
            .collect();
        #[cfg(not(feature = "world"))]
        let rooms: Vec<(u16, u16)> = Vec::new();
        // drharro test driver: rooms whose route stalled are skipped (`MoveScript::hunt_progress`).
        let skip = self.movement_script.as_ref().map(|m| m.hunt_skip.clone()).unwrap_or_default();
        let rooms: Vec<(u16, u16)> = rooms.into_iter().filter(|r| !skip.contains(r)).collect();
        let listed = live.iter().map(|s| format!("{:?} type {} mode {} at [{:.0}, {:.0}] selectable {}", s.0, s.1, s.2, s.3[0], s.3[1], s.4)).collect::<Vec<_>>().join("; ");
        let facts = format!("level {level:?}, {} shrines [{listed}], {} revealed rooms, origin {origin:?}", live.len(), rooms.len());
        match hunt(here, origin, &shrines, &rooms) {
            Hunt::Press(i) => {
                let object = live[i].0;
                if std::env::var_os("D2R_MOVE_SHRINE_HOVER").is_some_and(|v| v == "1") {
                    self.pointer.object_input.set_script(Some(object));
                    crate::portal_pick::set_script_hover(Some(object));
                }
                let done = self.on_action(Action::OperateStash { object });
                let now = self.now_ms();
                if let Some(m) = self.movement_script.as_mut() {
                    m.shrine_pressed(now);
                }
                (format!("press shrine {object:?} (OperateStash); {facts}"), done)
            }
            Hunt::Approach(i, at) => {
                if std::env::var_os("D2R_MOVE_SHRINE_HOVER").is_some_and(|v| v == "1") {
                    let object = live[i].0;
                    self.pointer.object_input.set_script(Some(object));
                    crate::portal_pick::set_script_hover(Some(object));
                }
                if std::env::var_os("D2R_MOVE_SHRINE_TELEPORT").is_some_and(|v| v == "1") {
                    let dx = i32::from(at.0) - i32::from(here.0);
                    let dy = i32::from(at.1) - i32::from(here.1);
                    let dist = ((dx * dx + dy * dy) as f32).sqrt().max(1.0);
                    let hop = dist.min(20.0);
                    let tx = (i32::from(here.0) + (dx as f32 * hop / dist).round() as i32).clamp(1, 65534) as u16;
                    let ty = (i32::from(here.1) + (dy as f32 * hop / dist).round() as i32).clamp(1, 65534) as u16;
                    let target = d2_gs::d2gs::Position { x: tx, y: ty };
                    let right = crate::casts::CastPress { right: true, free: true, ..Default::default() };
                    if let Some(press) = crate::casts::PointerCast::press(
                        right,
                        None,
                        Some(target),
                        self.world.hud.right_skill,
                        self.pointer.identity(),
                        None,
                    ) {
                        return (
                            format!("Teleport hop to [{tx}, {ty}] toward shrine {at:?}; {facts}"),
                            self.on_action(Action::PointerCast(press)),
                        );
                    }
                }
                let (x, y) = crate::cast_script::follow_route(feed, here, at);
                let target = d2_gs::d2gs::Position { x, y };
                (format!("Move to [{x}, {y}] run true (toward {at:?}); {facts}"), self.on_action(Action::Move { target, run: true }))
            }
            Hunt::Explore(at) => {
                if self.movement_script.as_mut().is_some_and(|m| m.hunt_progress(at, here)) {
                    return (format!("explore target {at:?} skipped: no progress from {here:?}; {facts}"), Ok(true));
                }
                let (x, y) = crate::cast_script::follow_route(feed, here, at);
                let target = d2_gs::d2gs::Position { x, y };
                (format!("Move to [{x}, {y}] run true (toward {at:?}); {facts}"), self.on_action(Action::Move { target, run: true }))
            }
            Hunt::Nothing => (format!("no shrine and no revealed room; {facts}"), Ok(true)),
        }
    }

    /// One step of the run-key run (`crate::move_script`). False after it sent Leave.
    fn move_step(&mut self, name: &'static str, step: crate::move_script::Move, position: Option<(u16, u16)>, feed: &crate::casts::CastFeed) -> io::Result<bool> {
        use crate::move_script::{leg_target, nearest_npc, Move, VENDOR_NEAR, WAYPOINT_LOST_NEAR, WALKOUT_LEVEL};
        let seen = position.and_then(|at| self.nearest_waypoint(at)).map(|(_, p)| p);
        if matches!(step, Move::Roof { .. }) && crate::gate_approach::rogue_roof(name)
            && let Some(m) = self.movement_script.as_mut()
        {
            // An interrupted second attempt must not lend the first cottage to its depth steps.
            m.roof = None;
        }
        // harro Batch 29: a step after a `Shot` runs once the shot frame was written (the copy lags a frame).
        if !matches!(step, Move::Shot) {
            let now = self.now_ms();
            if let Some(m) = self.movement_script.as_mut() {
                if m.shot_pending(now) {
                    m.again(now);
                    return Ok(true);
                }
            }
        }
        if let Some(m) = self.movement_script.as_mut() {
            m.begin(name);
            if seen.is_some() {
                m.waypoint_seen = seen;
            }
        }
        let (detail, done) = match step {
            Move::Leg { dx, run } => match position {
                Some(at) => {
                    let target = leg_target(at, dx);
                    (format!("Move to [{}, {}] run {run}", target.x, target.y), self.on_action(Action::Move { target, run }))
                }
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::Key { down, always_run } => (format!("RunKey down {down} always_run {always_run}"), self.on_action(Action::RunKey { down, always_run })),
            Move::Npc { run } => {
                let npcs: Vec<_> = crate::npc_pick::town_npcs(&self.world).into_iter().filter_map(|n| self.pointer.actors().get(n.key).map(|a| (n.key, [a.subtile[0].floor() as i32, a.subtile[1].floor() as i32]))).collect();
                match position.and_then(|at| nearest_npc(npcs.iter().copied(), at)) {
                    Some(npc) => {
                        let _ = self.on_action(Action::ApproachRun { run });
                        (format!("InteractNpc {npc:?} (walk {})", !run), self.on_action(Action::InteractNpc { npc }))
                    }
                    None => (format!("no town NPC farther than {} subtiles ({} drawn)", crate::move_script::NPC_MIN, npcs.len()), Ok(true)),
                }
            }
            Move::WalkOut => {
                // The cast script's walk-out facts and route leg (`crate::cast_script`), toward the nearest revealed
                // room of the Blood Moor.
                #[cfg(feature = "world")]
                let rooms: Vec<(u8, u16, u16)> = self.world.revealed_world_rooms().iter().map(|r| (r.level, r.tile_x, r.tile_y)).collect();
                #[cfg(not(feature = "world"))]
                let rooms: Vec<(u8, u16, u16)> = Vec::new();
                // Prefer the generated plan when available. Revealed rooms may not yet include the Moor.
                #[cfg(d2r_world_host)]
                let plan = match (position, self.pointer.identity()) {
                    (Some(here), Some(id)) if id.act == 0 => {
                        let difficulty = usize::from(self.session.flags.difficulty);
                        self.movement_script.as_mut().and_then(|m| crate::cast_script::plan_walk_facts(m.plan.rooms(id.seed, difficulty, act1_walk_plan, "move script"), here, WALKOUT_LEVEL))
                    }
                    _ => None,
                };
                #[cfg(not(d2r_world_host))]
                let plan: Option<(Option<(u16, u16)>, bool)> = None;
                let facts = |here| plan.unwrap_or_else(|| crate::cast_script::walk_facts(&rooms, here, WALKOUT_LEVEL)).0;
                match position.and_then(|here| facts(here).map(|e| (here, e))) {
                    Some((here, exit)) => {
                        let (x, y) = crate::cast_script::follow_route(feed, here, exit);
                        let target = d2_gs::d2gs::Position { x, y };
                        (format!("Move to [{x}, {y}] run true (toward the level {WALKOUT_LEVEL} room at {exit:?})"), self.on_action(Action::Move { target, run: true }))
                    }
                    None => (format!("no revealed room of level {WALKOUT_LEVEL} yet ({} rooms)", rooms.len()), Ok(true)),
                }
            }
            Move::Leave => {
                let sent = self.session.send(Command::Leave).map(|_| false);
                ("Leave (0x69)".into(), sent)
            }
            // drharro test driver: the Bank side run (`crate::move_script` `stash`).
            Move::StashGo { dx, dy } => match self.pointer.stash().live_stash() {
                Some((_, (bx, by))) => {
                    let x = (i32::from(bx) + dx).clamp(0, i32::from(u16::MAX)) as u16;
                    let y = (i32::from(by) + dy).clamp(0, i32::from(u16::MAX)) as u16;
                    let target = d2_gs::d2gs::Position { x, y };
                    (format!("Move to [{x}, {y}] run true (Bank at [{bx}, {by}] + ({dx}, {dy}))"), self.on_action(Action::Move { target, run: true }))
                }
                None => ("no live Bank".into(), Ok(true)),
            },
            Move::StashPress => match self.pointer.stash().live_stash() {
                Some((object, bank)) => {
                    let facts = crate::stash_pick::WorldFacts::of(&self.world);
                    let eligible = self.pointer.stash().eligible(object, facts).is_some();
                    let pickables = self.pointer.stash().pickables(facts).iter().filter(|p| p.key == object).count();
                    let target = crate::world_pointer::object_target(object, self.pointer.stash(), facts, self.held()).map(|_| ()).map_err(|e| format!("{e:?}"));
                    let facts_line = format!(
                        "Bank {object:?} at {bank:?}, hero {position:?}: in_town {:?} (near-room set {:?}, level {:?}), eligible {eligible}, pickable {pickables}, object_target {target:?}",
                        self.world.in_town(),
                        self.world.in_town_set(),
                        self.world.current_level(),
                    );
                    let grid = self.bank_grid(bank, position);
                    let done = self.on_action(Action::OperateStash { object });
                    (format!("OperateStash: {facts_line}; stash open {} after the press; stamped plan grid around the Bank {grid}", self.stash.is_open()), done)
                }
                None => ("no live Bank".into(), Ok(true)),
            },
            Move::StashClose => match self.stash.opened() {
                Some(opened) => ("server opened the Bank (0x77 16): CloseStash".into(), self.on_action(Action::CloseStash { opened })),
                None => ("the Bank is not open (no 0x77 16 since the press)".into(), Ok(true)),
            },
            Move::WaypointGo { dx, dy } => match position.and_then(|at| self.nearest_waypoint(at)) {
                Some((_, [wx, wy])) => {
                    let x = (wx + dx).clamp(0, i32::from(u16::MAX)) as u16;
                    let y = (wy + dy).clamp(0, i32::from(u16::MAX)) as u16;
                    let target = d2_gs::d2gs::Position { x, y };
                    (format!("Move to [{x}, {y}] run true (waypoint at [{wx}, {wy}] + ({dx}, {dy}))"), self.on_action(Action::Move { target, run: true }))
                }
                None => {
                    let fallback = self.movement_script.as_ref().and_then(|m| m.waypoint_seen).or_else(|| {
                        std::env::var("D2R_MOVE_WAYPOINT_AT").ok().and_then(|v| {
                            let (x, y) = v.split_once(',')?;
                            Some([x.trim().parse().ok()?, y.trim().parse().ok()?])
                        })
                    });
                    match (position, fallback) {
                        // The server has not sent the waypoint yet (e.g. Kurast Docks south spawn is ~120 subtiles
                        // south of the town waypoint) or removed it out of AOI: route toward the known subtile.
                        (Some(here), Some([wx, wy])) if (i32::from(here.0) - wx).abs().max((i32::from(here.1) - wy).abs()) > WAYPOINT_LOST_NEAR => {
                            let at = (wx.clamp(0, i32::from(u16::MAX)) as u16, wy.clamp(0, i32::from(u16::MAX)) as u16);
                            let (x, y) = crate::cast_script::follow_route(feed, here, at);
                            self.again_now();
                            let target = d2_gs::d2gs::Position { x, y };
                            (format!("no live waypoint: Move to [{x}, {y}] run true (route toward waypoint at [{wx}, {wy}])"), self.on_action(Action::Move { target, run: true }))
                        }
                        _ => (format!("no live selectable waypoint ({} bound)", self.pointer.stash().classic_select_boxes().len()), Ok(true)),
                    }
                }
            },
            Move::GoFrom { dx, dy } => match position {
                Some(here) => {
                    let origin = match self.movement_script.as_mut() {
                        Some(m) => *m.hunt_origin.get_or_insert(here),
                        None => here,
                    };
                    let at = ((i32::from(origin.0) + dx).clamp(0, i32::from(u16::MAX)) as u16, (i32::from(origin.1) + dy).clamp(0, i32::from(u16::MAX)) as u16);
                    let (x, y) = crate::cast_script::follow_route(feed, here, at);
                    let target = d2_gs::d2gs::Position { x, y };
                    (format!("Move to [{x}, {y}] run true (route origin {origin:?} + ({dx}, {dy}) = {at:?}, hero {here:?})"), self.on_action(Action::Move { target, run: true }))
                }
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::CastRight { dx, dy } => match position {
                Some(here) => {
                    let ground = d2_gs::d2gs::Position {
                        x: (i32::from(here.0) + dx).clamp(0, i32::from(u16::MAX)) as u16,
                        y: (i32::from(here.1) + dy).clamp(0, i32::from(u16::MAX)) as u16,
                    };
                    let right = crate::casts::CastPress { right: true, free: true, ..Default::default() };
                    let skill = self.world.hud.right_skill;
                    let town = crate::casts::hero_in_town(&self.world);
                    let level = crate::casts::hero_level(&self.world);
                    match crate::casts::PointerCast::press(right, None, Some(ground), skill, self.pointer.identity(), None) {
                        Some(press) => (format!("right press {skill:?} at [{}, {}] (hero {here:?}, room level {level:?}, hero in town {town})", ground.x, ground.y), self.on_action(Action::PointerCast(press))),
                        None => ("right press made no press".into(), Ok(true)),
                    }
                }
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::WalkOutHero => {
                if let Some(m) = self.movement_script.as_mut() {
                    m.walk_out_hero();
                }
                (format!("walk-out armed (room level {:?})", crate::casts::hero_level(&self.world)), Ok(true))
            }
            Move::SwapSet => match self.ui.weapon_set().map(panel_set) {
                Some(now) => {
                    let to = match now {
                        presentation::WeaponSet::One => presentation::WeaponSet::Two,
                        presentation::WeaponSet::Two => presentation::WeaponSet::One,
                    };
                    (format!("swap {now:?} -> {to:?}"), self.on_action(Action::SelectWeaponSet(to)))
                }
                None => ("no confirmed weapon set".into(), Ok(true)),
            },
            Move::WaypointPress => match position.and_then(|at| self.nearest_waypoint(at)) {
                Some((object, at)) => {
                    if std::env::var("D2R_MOVE_DUNGEON_AUDIT").is_ok_and(|v| matches!(v.trim(), "1" | "2"))
                        && let Some(here) = position
                        && (i32::from(here.0) - i32::from(at[0])).abs().max((i32::from(here.1) - i32::from(at[1])).abs()) > 6
                    {
                        self.again_now();
                        return Ok(true);
                    }
                    let facts = crate::stash_pick::WorldFacts::of(&self.world);
                    let pickable = self.pointer.stash().pickables(facts).iter().any(|p| p.key == object);
                    let label = self.pointer.stash().waypoint_label_row(object).is_some();
                    let request = self.pointer.stash().waypoint_request(object);
                    let live = self.pointer.stash().live_waypoints().into_iter().find(|w| w.0 == object).map(|w| (w.2, w.3));
                    let line = format!("waypoint {object:?} at {at:?} (spawn mode, selectable) {live:?}, hero {position:?}: pickable {pickable}, label row {label}, request {request:?}, in_town {:?}, level {:?}", self.world.in_town(), self.world.current_level());
                    let done = self.on_action(Action::OperateStash { object });
                    (format!("OperateStash: {line}; menu open {} after the press", self.world.waypoints.is_open()), done)
                }
                None => ("no live selectable waypoint".into(), Ok(true)),
            },
            Move::WaypointTravel { level } => match self.world.waypoints.open().map(|m| m.object) {
                Some(object) => match self.waypoint_views.publish(&self.world.waypoints, self.world.current_level()).filter(|v| v.object == object) {
                    Some(view) => (format!("WaypointTravel to level {level}"), self.on_action(Action::WaypointTravel { object, opened: view.opened, revision: view.revision, level })),
                    None => ("no published waypoint menu".into(), Ok(true)),
                },
                None => ("the waypoint menu is not open (no 0x63 since the press)".into(), Ok(true)),
            },
            Move::AutomapToggle => {
                crate::ui::automap::SCRIPT_TOGGLE.store(true, std::sync::atomic::Ordering::Relaxed);
                ("automap toggle requested".into(), Ok(true))
            }
            // gate test driver (`crate::move_script` `steps`, the release gate route).
            Move::Walk { dx, dy } => match position {
                Some(here) => {
                    let at = ((i32::from(here.0) + dx).clamp(0, i32::from(u16::MAX)) as u16, (i32::from(here.1) + dy).clamp(0, i32::from(u16::MAX)) as u16);
                    let (x, y) = crate::cast_script::follow_route(feed, here, at);
                    let target = d2_gs::d2gs::Position { x, y };
                    (format!("gate walk to [{x}, {y}] run false (hero {here:?} + ({dx}, {dy}), level {:?})", self.world.current_level()), self.on_action(Action::Move { target, run: false }))
                }
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::Panel { mask } => {
                crate::move_script::PANEL_TOGGLE.fetch_or(mask, std::sync::atomic::Ordering::Relaxed);
                (format!("gate panel toggle {mask:#04b} requested (hero moving {:?})", self.world.position), Ok(true))
            }
            Move::ItemParity(op) => self.item_parity_step(name, op),
            Move::QuestUi { what } => {
                let bits = what | crate::move_script::QUEST_REPORT;
                crate::move_script::QUEST_UI.fetch_or(bits, std::sync::atomic::Ordering::Relaxed);
                (format!("quests quest ui {bits:#06b} requested (NPC menu open {})", self.npc_menu.open().is_some()), Ok(true))
            }
            Move::QuestReport => (self.quest_report(), Ok(true)),
            Move::NpcChoose { entry } => {
                let want = d2_gs::npc_menu::MenuEntry::ALL[usize::from(entry)];
                // The rows as the window draws them: the static rows plus the reward, hire, revive and town rows
                // (`wire::npc_rows`: act travel from the quest record, Go/Sail West made available).
                let drawn = self.wire.npc_rows.last()
                    .filter(|v| self.npc_menu.open().is_some_and(|m| m.npc == v.npc))
                    .map(|v| v.rows.iter().filter(|r| r.available).map(|r| r.entry).collect::<Vec<_>>());
                match self.npc_menu.open().map(|m| (m.npc, m.class, drawn.unwrap_or_else(|| m.entries.to_vec()))) {
                    Some((npc, class, entries)) if entries.contains(&want) => {
                        let (opened, talk_changes) = (self.npc_menu.opens(), self.npc_menu.talk_changes());
                        (format!("NpcMenuChoose {want:?} npc {npc} class {class} (opened {opened})"),
                            self.on_action(Action::NpcMenuChoose { npc, opened, talk_changes, entry: want }))
                    }
                    Some((npc, class, entries)) => (format!("NPC menu of npc {npc} class {class} has no available {want:?}: {entries:?}"), Ok(true)),
                    None => (format!("the NPC menu is not open for {want:?}"), Ok(true)),
                }
            }
            Move::DropCheck => match self.movement_script.as_ref().and_then(|m| m.drop) {
                Some(item_id) => {
                    let ground = crate::ground_pick::ground_items(&self.world.items).into_iter().find(|g| g.key.id == item_id);
                    match ground {
                        Some(g) => {
                            let line = format!("gate drop: item {item_id} {:?} on the ground at {:?}: action {:?} mode {:?} fresh_drop {}", g.code, g.subtile, g.action, g.mode, g.fresh_drop());
                            (format!("{line}; picking it up again"), self.on_action(Action::PickUpGroundItem { item_id, spawn: g.key.spawn, to_cursor: false }))
                        }
                        None => (format!("gate drop: item {item_id} has no server ground packet (no 0x9C ground item)"), Ok(true)),
                    }
                }
                None => ("gate drop: no item was dropped (no bag item)".into(), Ok(true)),
            },
            Move::ChestCheck => {
                let pressed = self.movement_script.as_mut().and_then(crate::move_script::MoveScript::take_chest_press);
                let live = pressed.and_then(|key| {
                    self.pointer.doors_mut().live().into_iter()
                        .find(|x| x.0 == key)
                        .map(|(_, rec, mode, pt, _)| (rec, mode, pt))
                });
                (chest_check_detail(pressed, live), Ok(true))
            }
            Move::WalkTo { x, y } => match position {
                Some(here) => match self.approach(name, here, (x, y), 2, feed) {
                    Ok(Ok(d)) => (format!("gate at [{x}, {y}] (hero {here:?}, d {d}, level {:?})", self.world.current_level()), Ok(true)),
                    Ok(Err(d)) => (format!("gate walk-to: stopped at {here:?}, d {d} from [{x}, {y}] (no progress)"), Ok(true)),
                    Err((text, sent)) => (format!("gate walk-to [{x}, {y}]: {text}"), sent),
                },
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::ArmImpWatch => {
                let now = self.now_ms();
                if let Some(m) = self.movement_script.as_mut() {
                    m.arm_imp_watch(now, self.movement.life, &self.world.monsters);
                }
                (format!("imp-watch armed at {now} ms"), Ok(true))
            }
            Move::Hunt { kind, dist } => match position {
                Some(here) => {
                    let d_of = |p: (u16, u16)| (i32::from(p.0) - i32::from(here.0)).unsigned_abs().max((i32::from(p.1) - i32::from(here.1)).unsigned_abs());
                    let target = self.world.monsters.units()
                        .filter(|u| u.alive() && u.class.id.as_deref().is_some_and(|id| id.contains(kind)))
                        .map(|u| (u.id.0, (u.position.x, u.position.y)))
                        .min_by_key(|&(_, p)| d_of(p));
                    match target {
                        None => (format!("hunt {kind}: no living monster of that kind is known (hero {here:?})"), Ok(true)),
                        Some((id, p)) if d_of(p) <= u32::from(dist) => {
                            (format!("hunt {kind}: unit {id} at {p:?}, d {} (hero {here:?})", d_of(p)), Ok(true))
                        }
                        Some((id, p)) => {
                            // A coarse goal, so a target that shuffles in place keeps the planned route.
                            let goal = (p.0 / 4 * 4 + 2, p.1 / 4 * 4 + 2);
                            match self.approach(name, here, goal, u32::from(dist), feed) {
                                Ok(Ok(d)) => (format!("hunt {kind}: reached unit {id} at {p:?} (d {d})"), Ok(true)),
                                Ok(Err(d)) => (format!("hunt {kind}: stopped at {here:?}, d {d} from unit {id} at {p:?} (no progress)"), Ok(true)),
                                Err((text, sent)) => (format!("hunt {kind} unit {id} at {p:?}: {text}"), sent),
                            }
                        }
                    }
                }
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::Roof { reach } => match position {
                Some(here) => {
                    // Use the hero's room because `current_level` can be unknown while two levels are visible.
                    let lvl = crate::casts::hero_level(&self.world);
                    let ready = feed.ready_level();
                    let sticky = self.movement_script.as_ref().and_then(|m| m.roof_target.clone()).filter(|t| t.0 == name);
                    let origin = self.movement_script.as_ref().and_then(|m| m.roof_origin);
                    // A tour that walked out of the town (the Act I cottages are in the Blood Moor) keeps the world of
                    // the level it started in.
                    let world_ok = lvl.is_some() && (ready == lvl || origin.is_some_and(|o| ready == Some(o.0)));
                    if !crate::cast_script::roof_tour_on() {
                        (format!("gate roof: no roof boxes: {} is not set (the window publishes them only then)", crate::cast_script::ROOF_TOUR_ENV), Ok(true))
                    } else if sticky.is_none() && !world_ok {
                        // The published boxes can still be the previous level's right after an arrival.
                        self.again_now();
                        (format!("gate roof: waiting for the ready world of level {lvl:?}"), Ok(true))
                    } else {
                        let boxes = feed.roof_boxes();
                        let (known, done) = (boxes.len(), self.movement_script.as_ref().map_or(0, |m| m.roof_done.len()));
                        let reach_of = |a: (u16, u16), b: (u16, u16)| (i32::from(a.0) - i32::from(b.0)).abs().max((i32::from(a.1) - i32::from(b.1)).abs());
                        let planner = self.movement.planner.clone();
                        let mut unreachable = Vec::new();
                        let origin_pos = origin.map(|o| o.1);
                        let target = self.movement_script.as_mut().and_then(|m| {
                            if let Some((_, id, p)) = sticky.clone() {
                                return Some((id, p));
                            }
                            // Only boxes within the step's reach of both the hero and the tour origin:
                            // a wrong box frame or a chained second search must not run the hero out of the scenario.
                            let (id, p) = crate::gate_approach::select_roof_box(
                                &boxes,
                                &m.roof_done,
                                here,
                                origin_pos,
                                reach,
                                |id, p| match planner.as_ref() {
                                    Some(plan) => {
                                        let ok = crate::gate_approach::reachable_spot(plan, here, p, ROOF_TOL).is_some();
                                        if !ok {
                                            unreachable.push((id.to_string(), p));
                                        }
                                        ok
                                    }
                                    None => true,
                                },
                            )?;
                            let id = id.to_string();
                            m.roof_target = Some((name, id.clone(), p));
                            if m.roof_origin.is_none() && let Some(l) = lvl {
                                m.roof_origin = Some((l, here));
                            }
                            Some((id, p))
                        });
                        if !unreachable.is_empty() {
                            eprintln!("move script: {name}: gate roof: skipped boxes no client route reaches within {ROOF_TOL} of their centre from {here:?}: {unreachable:?}");
                        }
                        match target {
                            None => {
                                // Clear any prior entered roof so subsequent RoofWalk steps do not reuse it.
                                if let Some(m) = self.movement_script.as_mut() {
                                    m.roof = None;
                                }
                                let done_ids = self.movement_script.as_ref().map(|m| m.roof_done.as_slice()).unwrap_or(&[]);
                                let nearest = boxes.iter()
                                    .filter(|(id, _, _)| !done_ids.contains(id))
                                    .map(|(_, p, _)| {
                                        let dh = reach_of(here, *p);
                                        let do_ = origin_pos.map_or(0, |o| reach_of(o, *p));
                                        (dh.max(do_), dh, do_, *p)
                                    })
                                    .min_by_key(|k| k.0);
                                match nearest {
                                    Some((d, dh, do_, p)) if d > i32::from(reach) => match origin_pos {
                                        Some(o) if do_ > i32::from(reach) => (format!(
                                            "gate roof: no roof box within {reach} of hero {here:?} and origin {o:?} in level {lvl:?} ({known} published, {done} entered or given up, nearest remaining {p:?} at d {dh}, origin d {do_})"), Ok(true)),
                                        _ => (format!(
                                            "gate roof: box NOT reached: no roof box within {reach} of the hero {here:?} in level {lvl:?} ({known} published, nearest {p:?} at d {dh})"), Ok(true)),
                                    },
                                    _ => (format!("gate roof: no roof box left in level {lvl:?} ({known} published, {done} entered or given up)"), Ok(true)),
                                }
                            }
                            Some((id, p)) => {
                                let finish = |m: &mut crate::move_script::MoveScript, entered: bool| {
                                    m.roof_target = None;
                                    m.roof_done.push(id.clone());
                                    // RoofWalk steps stand around the entered box only.
                                    m.roof = entered.then(|| (id.clone(), p));
                                };
                                // Entered: the environment reports the box INSIDE (what the roof fade hides by).
                                if boxes.iter().any(|(i, _, inside)| *i == id && *inside) {
                                    if let Some(m) = self.movement_script.as_mut() { finish(m, true) }
                                    (format!("gate roof: inside box {id} at {p:?} (INSIDE; hero {here:?}, d {}, level {lvl:?}, {known} boxes)", reach_of(here, p)), Ok(true))
                                } else {
                                    match self.approach(name, here, p, ROOF_TOL, feed) {
                                        Ok(Ok(d)) => {
                                            if let Some(m) = self.movement_script.as_mut() { finish(m, true) }
                                            (format!("gate roof: inside box {id} at {p:?} (at the centre, INSIDE not reported; hero {here:?}, d {d}, level {lvl:?}, {known} boxes)"), Ok(true))
                                        }
                                        Ok(Err(d)) => {
                                            if let Some(m) = self.movement_script.as_mut() { finish(m, false) }
                                            (format!("gate roof: box {id} at {p:?} NOT reached (stopped at {here:?}, d {d}, level {lvl:?})"), Ok(true))
                                        }
                                        Err((text, sent)) => (format!("gate roof: toward box {id}: {text}"), sent),
                                    }
                                }
                            }
                        }
                    }
                }
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::StashWalk { dx, dy } => match (position, self.pointer.stash().live_stash()) {
                (Some(here), Some((_, (bx, by)))) => {
                    let at = ((i32::from(bx) + dx).clamp(0, i32::from(u16::MAX)) as u16, (i32::from(by) + dy).clamp(0, i32::from(u16::MAX)) as u16);
                    match self.approach(name, here, at, 2, feed) {
                        Ok(Ok(d)) => (format!("gate stash walk: at {at:?} (Bank at [{bx}, {by}] + ({dx}, {dy}), hero {here:?}, d {d})"), Ok(true)),
                        Ok(Err(d)) => (format!("gate stash walk: stopped at {here:?}, d {d} from {at:?} (Bank at [{bx}, {by}] + ({dx}, {dy}), no progress)"), Ok(true)),
                        Err((text, sent)) => (format!("gate stash walk {at:?}: {text}"), sent),
                    }
                }
                (None, _) => ("no confirmed position".into(), Ok(true)),
                (_, None) => {
                    self.again_now();
                    ("gate stash walk: waiting for the live Bank".into(), Ok(true))
                }
            },
            Move::Chest => match position {
                Some(here) => {
                    let dist = |pt: [f32; 2]| ((pt[0] - f32::from(here.0)).powi(2) + (pt[1] - f32::from(here.1)).powi(2)).sqrt();
                    let live = self.pointer.doors_mut().live().into_iter()
                        .filter(|&(_, _, mode, _, is_door)| !is_door && mode == 0)
                        .min_by(|a, b| dist(a.3).total_cmp(&dist(b.3)));
                    let lvl = crate::casts::hero_level(&self.world);
                    match live {
                        Some((key, rec, _, pt, _)) => {
                            let d = dist(pt);
                            let dest = (pt[0].round().clamp(0., 65535.) as u16, pt[1].round().clamp(0., 65535.) as u16);
                            // Within 6 subtiles press; else run there first (a stalled walk presses too, and
                            // `ChestCheck` reports whether the server answered).
                            let walking = if d <= 6.0 { None } else { self.approach(name, here, dest, 4, feed).err() };
                            match walking {
                                Some((text, sent)) => (format!("gate container hunt: toward live container rec={rec} guid={} at {dest:?}: {text}", key.guid), sent),
                                None => {
                                    if let Some(m) = self.movement_script.as_mut() {
                                        m.record_chest_press(key); // `ChestCheck` reports the answer
                                    }
                                    (format!("gate container hunt: open container rec={rec} guid={} at {pt:?} (d={d:.1}, level {lvl:?})", key.guid),
                                        self.on_action(Action::OperateStash { object: key }))
                                }
                            }
                        }
                        None => {
                            // No live container in AOI: the nearest chest preset of the level's map plan (act subtiles,
                            // as the waypoint search), until the server sends it.
                            let tried = self.movement_script.as_ref().map(|m| m.chest_tried.clone()).unwrap_or_default();
                            let sticky = self.movement_script.as_ref().and_then(|m| m.chest_plan).filter(|t| t.0 == name).map(|t| t.1);
                            #[cfg(feature = "world")]
                            let plan: Vec<(u16, u16)> = d2r_render::world_host::generated::with_plan(|plan| {
                                let (ox, oy) = (plan.origin_tiles[0] * 5, plan.origin_tiles[1] * 5);
                                plan.preset_units.iter()
                                    .filter(|u| u.unit_type == 2 && u.name.as_deref().is_some_and(|n| n.to_ascii_lowercase().contains("chest")))
                                    .filter_map(|u| Some((u16::try_from(ox + u.subtile[0]).ok()?, u16::try_from(oy + u.subtile[1]).ok()?)))
                                    .collect()
                            }).unwrap_or_default();
                            #[cfg(not(feature = "world"))]
                            let plan: Vec<(u16, u16)> = Vec::new();
                            let reach_of = |p: (u16, u16)| (i32::from(p.0) - i32::from(here.0)).abs().max((i32::from(p.1) - i32::from(here.1)).abs());
                            let goal = sticky.or_else(|| plan.iter().copied().filter(|p| !tried.contains(p)).min_by_key(|p| reach_of(*p)));
                            match goal {
                                Some(p) => {
                                    if let Some(m) = self.movement_script.as_mut() { m.chest_plan = Some((name, p)) }
                                    match self.approach(name, here, p, 3, feed) {
                                        Ok(r) => {
                                            // At the preset (or stopped) without a live container: try the next one.
                                            if let Some(m) = self.movement_script.as_mut() {
                                                m.chest_plan = None;
                                                m.chest_tried.push(p);
                                            }
                                            self.again_now();
                                            (format!("gate container hunt: plan chest at {p:?} reached ({r:?}) with no live container; next ({} presets, level {lvl:?})", plan.len()), Ok(true))
                                        }
                                        Err((text, sent)) => (format!("gate container hunt: toward plan chest {p:?} ({} presets, level {lvl:?}): {text}", plan.len()), sent),
                                    }
                                }
                                None => (format!("gate container hunt: no unopened container in AOI and no chest preset left in the map plan ({} presets, {} tried, level {lvl:?})", plan.len(), tried.len()), Ok(true)),
                            }
                        }
                    }
                }
                None => ("no confirmed position".into(), Ok(true)),
            },
            Move::RoofHome => match (position, self.movement_script.as_ref().and_then(|m| m.roof_origin)) {
                (Some(here), Some((level, o))) => match self.approach(name, here, o, 3, feed) {
                    Ok(r) => {
                        if let Some(m) = self.movement_script.as_mut() { m.roof_origin = None }
                        let lvl = self.world.current_level();
                        match r {
                            Ok(d) => (format!("gate roof home: back at {o:?} (level {lvl:?}, start level {level}, hero {here:?}, d {d})"), Ok(true)),
                            Err(d) => (format!("gate roof home: stopped at {here:?}, d {d} from {o:?} (level {lvl:?}, start level {level}, no progress)"), Ok(true)),
                        }
                    }
                    Err((text, sent)) => (format!("gate roof home {o:?}: {text}"), sent),
                },
                (None, _) => ("no confirmed position".into(), Ok(true)),
                (_, None) => ("gate roof home: no roof step ran since the last home; staying".into(), Ok(true)),
            },
            Move::RoofWalk { dx, dy } => match (position, self.movement_script.as_ref().and_then(|m| m.roof.clone())) {
                (Some(here), Some((id, c))) => {
                    let asked = ((i32::from(c.0) + dx).clamp(0, i32::from(u16::MAX)) as u16, (i32::from(c.1) + dy).clamp(0, i32::from(u16::MAX)) as u16);
                    // stall (gate): the spot the client's route reaches nearest the asked one on the stamped plan
                    // grid, within DEPTH_SPOT_TOL (a spot in a wall failed the step after its stall time); none
                    // that near: the step reports it at once. No grid: the asked spot, as before.
                    // gate-flakes 1210 (`crate::gate_approach::reachable_spot_near`): the spot is chosen on the step's
                    // first tick and kept; a later tick plans from a confirmed cell taken mid-walk.
                    let kept = self.movement_script.as_ref().and_then(|m| m.depth_spot).filter(|k| k.0 == name && k.1 == asked).map(|k| k.2);
                    let spot = match (kept, self.movement.planner.as_ref()) {
                        (Some(at), _) => Some(at),
                        (None, Some(plan)) => crate::gate_approach::reachable_spot_near(plan, here, asked, DEPTH_SPOT_TOL).map(|s| s.0),
                        (None, None) => Some(asked),
                    };
                    if let (None, Some(at), Some(m)) = (kept, spot, self.movement_script.as_mut()) {
                        m.depth_spot = Some((name, asked, at));
                    }
                    let moved = |at: (u16, u16)| if at == asked { String::new() } else { format!(", nearest reachable to {asked:?}") };
                    match spot {
                        None => (format!("gate walk-to: no reachable spot within {DEPTH_SPOT_TOL} of {asked:?} (box {id} + ({dx}, {dy}), hero {here:?})"), Ok(true)),
                        Some(at) => match self.approach(name, here, at, 2, feed) {
                            Ok(Ok(d)) => (format!("gate at {at:?} (box {id} + ({dx}, {dy}){}, hero {here:?}, d {d})", moved(at)), Ok(true)),
                            Ok(Err(d)) => (format!("gate walk-to: stopped at {here:?}, d {d} from {at:?} (box {id} + ({dx}, {dy}){}, no progress)", moved(at)), Ok(true)),
                            Err((text, sent)) => (format!("gate walk-to {at:?}: {text}"), sent),
                        },
                    }
                }
                (None, _) => ("no confirmed position".into(), Ok(true)),
                (_, None) => ("gate walk-to: no roof box entered yet".into(), Ok(true)),
            },
            Move::Report => (format!("level {:?}, in_town {:?}, position {:?}", self.world.current_level(), self.world.in_town(), self.world.position), Ok(true)),
            // imp-live-client 1212 (test driver): the record key's toggle, taken by the next presented frame.
            Move::Rec => {
                crate::ui::recorder::SCRIPT_TOGGLE.store(true, std::sync::atomic::Ordering::Relaxed);
                ("record key toggled".into(), Ok(true))
            }
            // drharro test driver (`crate::move_script` `shrine`): the hunt waits for the destination outside the
            // town, then runs toward the nearest live unused shrine and presses it in reach (window's own press).
            Move::ShrineHunt => self.shrine_hunt(position, feed),
            // drharro test driver (zip 17 overlay reports): the window's own right-skill select.
            Move::SelectRight { skill } => {
                let weapon_set = self.ui.weapon_set().map(panel_set).unwrap_or(presentation::WeaponSet::One);
                let owner = self.world.hud.skill_owner;
                (format!("select right skill {skill}"), self.on_action(Action::SelectSkill { side: presentation::SkillSide::Right, skill, source: None, weapon_set, owner }))
            }
            // drharro test driver (`crate::move_script` `rows`).
            Move::WaypointHover { on } => {
                let key = if on { position.and_then(|at| self.nearest_waypoint(at)).map(|w| w.0) } else { None };
                self.pointer.object_input.set_script(key);
                let label = key.is_some_and(|k| self.pointer.stash().waypoint_label_row(k).is_some());
                (format!("scripted hover {key:?} (label row {label})"), Ok(true))
            }
            Move::Shot => match { let now = self.now_ms(); self.movement_script.as_mut().and_then(|m| m.shot(feed, name, now)) } {
                Some(path) => {
                    let (level, _) = script_area(&self.world);
                    (format!("shot {} (waypoint menu open {}, level {level:?}, NPC menu {}, store open {}, gold {:?})", path.display(), self.world.waypoints.is_open(), self.npc_menu.open().is_some(), self.merchant.is_open(), self.world.hud.attributes.get(&14)), Ok(true))
                }
                None => ("no strip folder: no shot".into(), Ok(true)),
            },
            // A run to a unit (0x04) can stall behind camp obstacles. Follow the planned ground route
            // until the hero is within `VENDOR_NEAR` subtiles of the vendor.
            Move::VendorGo { class } => {
                let class = self.scroll_vendor(class);
                let npc = crate::npc_pick::town_npcs(&self.world).into_iter().find(|n| n.class == class)
                    .and_then(|n| self.world.monsters.units().find(|u| u.id == n.key.id && u.spawn == n.key.spawn).map(|u| (u.position.x, u.position.y)));
                match (position, npc) {
                    (Some(here), Some(at)) => {
                        let gap = (i32::from(here.0) - i32::from(at.0)).abs().max((i32::from(here.1) - i32::from(at.1)).abs());
                        if gap <= VENDOR_NEAR {
                            (format!("near the NPC of class {class} at {at:?}: hero {here:?}, gap {gap}"), Ok(true))
                        } else {
                            let (x, y) = crate::cast_script::follow_route(feed, here, at);
                            self.again_now();
                            let target = d2_gs::d2gs::Position { x, y };
                            (format!("Move to [{x}, {y}] run true (route toward the NPC of class {class} at {at:?}, gap {gap})"), self.on_action(Action::Move { target, run: true }))
                        }
                    }
                    (Some(here), None) => match crate::move_script::npc_preset(class).and_then(|name| npc_plan_spot(name)) {
                        // The NPC is out of view; walk toward its preset spot in the town's map plan.
                        Some(at) => {
                            let (x, y) = crate::cast_script::follow_route(feed, here, at);
                            self.again_now();
                            let target = d2_gs::d2gs::Position { x, y };
                            (format!("Move to [{x}, {y}] run true (route toward the preset spot {at:?} of NPC class {class}, not in view)"), self.on_action(Action::Move { target, run: true }))
                        }
                        None => {
                            self.again_now();
                            (format!("no identified town NPC of class {class} yet and no preset spot"), Ok(true))
                        }
                    },
                    _ => {
                        self.again_now();
                        (format!("no position or no identified town NPC of class {class} yet"), Ok(true))
                    }
                }
            }
            Move::VendorTalk { class } => {
                let class = self.scroll_vendor(class);
                let npcs = crate::npc_pick::town_npcs(&self.world);
                match npcs.iter().find(|n| n.class == class) {
                    Some(n) => {
                        let npc = n.key;
                        let _ = self.on_action(Action::ApproachRun { run: true });
                        (format!("InteractNpc {npc:?} class {class} {:?}", n.title), self.on_action(Action::InteractNpc { npc }))
                    }
                    None => {
                        let classes: Vec<u16> = npcs.iter().map(|n| n.class).collect();
                        self.again_now();
                        (format!("no identified town NPC of class {class} yet (classes {classes:?})"), Ok(true))
                    }
                }
            }
            Move::VendorMenu => match self.npc_menu.open().map(|m| (m.npc, m.class, m.entries)) {
                Some((npc, class, entries)) => (format!("NPC menu open (0x27): npc {npc} class {class} entries {entries:?}, town rows {:?}, opens {}", self.town_rows(), self.npc_menu.opens()), Ok(true)),
                None => {
                    self.again_now();
                    ("waiting for the NPC menu (0x27)".into(), Ok(true))
                }
            },
            Move::VendorChoose => match self.npc_menu.open().map(|m| (m.npc, m.entries)) {
                Some((npc, entries)) => {
                    use d2_gs::npc_menu::MenuEntry;
                    match [MenuEntry::TradeRepair, MenuEntry::Trade].into_iter().find(|e| entries.contains(e)) {
                        Some(entry) => {
                            let (opened, talk_changes) = (self.npc_menu.opens(), self.npc_menu.talk_changes());
                            (format!("NpcMenuChoose {entry:?} (opened {opened})"), self.on_action(Action::NpcMenuChoose { npc, opened, talk_changes, entry }))
                        }
                        None => (format!("no store row in {entries:?}"), Ok(true)),
                    }
                }
                None => ("the NPC menu is not open".into(), Ok(true)),
            },
            Move::VendorGamble => match self.npc_menu.open().map(|m| (m.npc, m.entries)) {
                Some((npc, entries)) if entries.contains(&d2_gs::npc_menu::MenuEntry::Gamble) => {
                    let (opened, talk_changes) = (self.npc_menu.opens(), self.npc_menu.talk_changes());
                    let entry = d2_gs::npc_menu::MenuEntry::Gamble;
                    (format!("NpcMenuChoose {entry:?} (opened {opened})"), self.on_action(Action::NpcMenuChoose { npc, opened, talk_changes, entry }))
                }
                Some((_, entries)) => (format!("no Gamble row in {entries:?}"), Ok(true)),
                None => ("the NPC menu is not open".into(), Ok(true)),
            },
            Move::GambleRefresh => match self.merchant.npc() {
                Some(npc) => (format!("GambleRefresh npc {npc} (opens {})", self.merchant.opens()), self.on_action(Action::VendorRefresh { npc })),
                None => ("the store is not open".into(), Ok(true)),
            },
            Move::NpcTravel => match self.npc_menu.open().map(|m| (m.npc, m.class, m.entries)) {
                Some((npc, class, entries)) => {
                    let town = self.town_rows();
                    let row = crate::wire::npc_rows::TRAVEL_ROWS.iter()
                        .map(|&(_, entry, _, _)| entry)
                        .find(|&e| crate::wire::npc_rows::travel_level(class, e).is_some() && (entries.contains(&e) || town.travel == Some(e)));
                    match row {
                        Some(entry) => {
                            let (opened, talk_changes) = (self.npc_menu.opens(), self.npc_menu.talk_changes());
                            (format!("NpcMenuChoose {entry:?} (opened {opened})"), self.on_action(Action::NpcMenuChoose { npc, opened, talk_changes, entry }))
                        }
                        None => (format!("no travel row at class {class} ({entries:?}, town rows {town:?})"), Ok(true)),
                    }
                }
                None => ("the NPC menu is not open".into(), Ok(true)),
            },
            Move::VendorStore => {
                let stock = self.merchant.stock().count();
                if self.merchant.is_open() && stock > 0 {
                    let bag = self.bag_items();
                    // The stock GUIDs and codes, so a refresh shows whether the items changed
                    let ids: Vec<String> = self.merchant.stock().take(40)
                        .map(|e| format!("{}:{}", e.item, self.world.items.get(e.item).and_then(|i| i.code.as_ref().map(|c| c.as_str().to_owned())).unwrap_or_default()))
                        .collect();
                    let line = format!("store open: npc {:?} mode {:?} repair {} opens {} stock {stock}, trade actor {:?}, gold {:?} bank {:?}, bag {}, items [{}]",
                        self.merchant.npc(), self.merchant.mode(), self.merchant.repair(), self.merchant.opens(), self.current_vendor_trade_actor(),
                        self.world.hud.attributes.get(&14), self.world.hud.attributes.get(&15), bag.len(), ids.join(" "));
                    if let Some(m) = self.movement_script.as_mut() {
                        m.bag = bag.into_iter().map(|b| b.0).collect();
                    }
                    (line, Ok(true))
                } else {
                    self.again_now();
                    (format!("waiting for the store (open {}, stock {stock})", self.merchant.is_open()), Ok(true))
                }
            }
            Move::VendorBuy | Move::VendorBuyQuick => match self.merchant.npc() {
                Some(npc) => {
                    let opened = self.merchant.opens();
                    let gold = self.world.hud.attributes.get(&14).copied().map(|g| g.saturating_add(self.world.hud.attributes.get(&15).copied().unwrap_or(0)));
                    let stock: Vec<(u32, u8)> = self.merchant.stock().map(|e| (e.item, e.page)).collect();
                    let mut priced: Vec<(u32, u8, u32)> = stock.iter().filter_map(|&(id, page)| self.vendor_store_price(opened, id).map(|p| (id, page, p))).collect();
                    priced.sort_by_key(|p| p.2);
                    let want_code = std::env::var("D2R_MOVE_VENDOR_CODE").ok();
                    // Codes (comma list) bought first when the stock has one, else the cheapest.
                    let prefer = std::env::var("D2R_MOVE_VENDOR_PREFER").unwrap_or_default();
                    let code_of = |id: u32| self.world.items.get(id).and_then(|i| i.code.as_ref().map(|c| c.as_str().to_owned()));
                    let affordable = |p: &(u32, u8, u32)| {
                        gold.is_none_or(|g| p.2 <= g) && want_code.as_deref().is_none_or(|w| code_of(p.0).as_deref() == Some(w))
                    };
                    let preferred = priced.iter().copied().find(|p| {
                        affordable(p) && code_of(p.0).is_some_and(|c| prefer.split(',').any(|w| !w.trim().is_empty() && w.trim() == c))
                    });
                    let pick = preferred.or_else(|| priced.iter().copied().find(|p| affordable(p)));
                    match pick {
                        Some((item_id, tab, price)) => {
                            let code = self.world.items.get(item_id).and_then(|i| i.code.clone());
                            let asked = step != Move::VendorBuyQuick;
                            let line = format!("VendorBuy item {item_id} {code:?} tab {tab} at {price} (asked {asked}, mode {:?}, gold {gold:?}; {} of {} stock items priced)",
                                self.merchant.mode(), priced.len(), stock.len());
                            (line, self.on_action(Action::VendorBuy { npc, opened, item_id, tab, shift: false, shown: Some(price), asked }))
                        }
                        None => (format!("nothing affordable (gold {gold:?}; {} of {} stock items priced, cheapest {:?})", priced.len(), stock.len(), priced.first()), Ok(true)),
                    }
                }
                None => ("the store is not open".into(), Ok(true)),
            },
            Move::VendorSell => match self.current_vendor_trade_actor() {
                Some(actor) => {
                    let before = self.movement_script.as_ref().map(|m| m.bag.clone()).unwrap_or_default();
                    let bag = self.bag_items();
                    // Codes (comma list) sold first when the bag has one.
                    let prefer = std::env::var("D2R_MOVE_VENDOR_SELL_PREFER").unwrap_or_default();
                    let preferred = bag.iter().find(|b| {
                        self.world.items.get(b.0).and_then(|i| i.code.as_ref()).is_some_and(|c| {
                            prefer.split(',').any(|w| !w.trim().is_empty() && w.trim() == c.as_str().trim())
                        })
                    });
                    match preferred.or_else(|| bag.iter().find(|b| !before.contains(&b.0))).or(bag.first()).cloned() {
                        Some((item_id, from)) => {
                            let spawn = self.world.items.get(item_id).map_or(0, |i| i.spawn);
                            let code = self.world.items.get(item_id).and_then(|i| i.code.clone());
                            let opened = self.merchant.opens();
                            let added = !before.contains(&item_id);
                            (format!("VendorSell item {item_id} {code:?} from {from:?} (added by the buy {added}; gold {:?})", self.world.hud.attributes.get(&14)),
                                self.on_action(Action::VendorSell { actor, opened, item_id, spawn, from }))
                        }
                        None => ("no bag item to sell".into(), Ok(true)),
                    }
                }
                None => ("no current vendor trade actor".into(), Ok(true)),
            },
            Move::VendorRepairAll => match self.current_vendor_trade_actor() {
                Some(actor) => {
                    self.log_stacks_and_repairs(); // classic-stacks evidence
                    let opened = self.merchant.opens();
                    (format!("VendorRepairAll (gold {:?})", self.world.hud.attributes.get(&14)), self.on_action(Action::VendorRepairAll { actor, opened }))
                }
                None => ("no current vendor trade actor".into(), Ok(true)),
            },
            Move::VendorClose => match self.merchant.npc() {
                Some(npc) => {
                    self.log_stacks_and_repairs(); // classic-stacks evidence: the stacks after the refill
                    let opened = self.merchant.opens();
                    (format!("CloseVendor (gold {:?})", self.world.hud.attributes.get(&14)), self.on_action(Action::CloseVendor { npc, opened }))
                }
                None => ("the store is not open".into(), Ok(true)),
            },
            Move::NpcTalkOpen => match self.npc_menu.open() {
                Some(menu) => {
                    let (npc, opened, talk_changes) = (menu.npc, self.npc_menu.opens(), self.npc_menu.talk_changes());
                    (format!("NpcTalkOpen npc {npc} class {}", menu.class),
                        self.on_action(Action::NpcMenuChoose { npc, opened, talk_changes, entry: d2_gs::npc_menu::MenuEntry::Talk }))
                }
                None => ("no open NPC menu for Talk".into(), Ok(true)),
            },
            Move::NpcTalkRow { gossip } => match self.npc_menu.open() {
                Some(menu) => {
                    let (npc, opened, talk_changes) = (menu.npc, self.npc_menu.opens(), self.npc_menu.talk_changes());
                    let row = if gossip {
                        d2_gs::npc_menu::talk::TalkRow::Gossip
                    } else {
                        d2_gs::npc_menu::talk::TalkRow::Introduction
                    };
                    (format!("NpcTalkRow npc {npc} row {row:?}"),
                        self.on_action(Action::NpcTalkChoose { npc, opened, talk_changes, row }))
                }
                None => ("no open NPC menu for TalkRow".into(), Ok(true)),
            },
            Move::NpcTalkDone => match self.npc_menu.open() {
                Some(menu) => {
                    let (npc, opened, talk_changes) = (menu.npc, self.npc_menu.opens(), self.npc_menu.talk_changes());
                    (format!("NpcTalkDone npc {npc}"), self.on_action(Action::NpcTalkDone { npc, opened, talk_changes }))
                }
                None => ("no open NPC menu for TalkDone".into(), Ok(true)),
            },
            Move::NpcMenuCancel => match self.npc_menu.open() {
                Some(menu) => {
                    let (npc, opened) = (menu.npc, self.npc_menu.opens());
                    (format!("NpcMenuCancel npc {npc}"), self.on_action(Action::NpcMenuCancel { npc, opened }))
                }
                None => ("no open NPC menu to cancel".into(), Ok(true)),
            },
            Move::DungeonInteract { kind } => {
                // kind 0 = nearest closed IsDoor; kind 1 = nearest selectable container (chest/barrel/urn);
                // kind 2 = nearest dungeon warp (UNIT_TILE). Walks up via follow_route then hovers & presses.
                use std::sync::atomic::{AtomicU32, Ordering};
                static LAST_KEY: AtomicU32 = AtomicU32::new(0);
                static RETRIES: AtomicU32 = AtomicU32::new(0);
                let Some(here) = position else { return Ok(true) };
                let lvl = self.world.current_level().unwrap_or(0) as u32;
                let step_key = (lvl << 8) | (kind as u32) | 1 << 24;
                let tries = if LAST_KEY.swap(step_key, Ordering::Relaxed) == step_key {
                    RETRIES.fetch_add(1, Ordering::Relaxed) + 1
                } else {
                    RETRIES.store(0, Ordering::Relaxed);
                    0
                };
                let dist = |pt: [f32; 2]| (pt[0] - f32::from(here.0)).abs().max((pt[1] - f32::from(here.1)).abs());
                if tries == 0 {
                    let all_live = self.pointer.doors_mut().live();
                    let door_n = all_live.iter().filter(|x| x.4).count();
                    let cont_n = all_live.iter().filter(|x| !x.4).count();
                    let warps = self.pointer.portals().script_warps();
                    eprintln!("dungeon audit lvl={lvl} kind={kind} hero={here:?}: doors={door_n} containers={cont_n} warps={warps:?}");
                }
                let target: Option<(String, crate::stash_pick::ObjectKey, [f32; 2], bool)> = match kind {
                    0 => {
                        let live = self.pointer.doors_mut().live();
                        let doors = self.pointer.portals().doors();
                        live.into_iter()
                            .filter(|&(_, _, _, _, is_door)| is_door)
                            .filter(|&(key, _, mode, _, _)| doors.door(key.guid).map_or(mode == 0, |d| d.mode == 0 && d.targetable))
                            .min_by(|a, b| dist(a.3).total_cmp(&dist(b.3)))
                            .map(|(key, rec, mode, pt, _)| (format!("door rec={rec} guid={} mode={mode}", key.guid), key, pt, false))
                    }
                    1 => {
                        self.pointer.doors_mut().live().into_iter()
                            .filter(|&(_, _, mode, _, is_door)| !is_door && mode == 0)
                            .min_by(|a, b| dist(a.3).total_cmp(&dist(b.3)))
                            .map(|(key, rec, mode, pt, _)| (format!("container rec={rec} guid={} mode={mode}", key.guid), key, pt, false))
                    }
                    _ => {
                        self.pointer.portals().script_warps().into_iter()
                            .min_by(|a, b| dist(a.2).total_cmp(&dist(b.2)))
                            .and_then(|(id, dest, pt)| {
                                self.pointer.portals().script_key(5, id).map(|key| (format!("warp id={id} dest={dest:?}"), key, pt, true))
                            })
                    }
                };
                match target {
                    Some((desc, key, pt, is_warp)) => {
                        let d = dist(pt);
                        let hover_only = kind == 3;
                        let max_tries = if is_warp { 24 } else { 22 };
                        if d <= 6.0 || tries >= max_tries {
                            if is_warp {
                                self.pointer.object_input.set_script(Some(key));
                                crate::portal_pick::set_script_hover(Some(key));
                            } else {
                                crate::portal_pick::set_script_hover(None);
                                self.pointer.object_input.set_script(Some(key));
                            }
                            if hover_only {
                                (format!("DungeonInteract hover {desc} at {pt:?} (dist {d:.1}, tries {tries})"), Ok(true))
                            } else {
                                (format!("DungeonInteract press {desc} at {pt:?} (dist {d:.1}, tries {tries})"),
                                    self.on_action(Action::OperateStash { object: key }))
                            }
                        } else {
                            let dest = (pt[0].round().clamp(0., 65535.) as u16, pt[1].round().clamp(0., 65535.) as u16);
                            let (x, y) = crate::cast_script::follow_route(feed, here, dest);
                            self.again_now();
                            (format!("DungeonInteract approach {desc} at {pt:?} (dist {d:.1}, try {tries}) -> [{x}, {y}]"),
                                self.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true }))
                        }
                    }
                    None if lvl == 40 && matches!(kind, 2 | 3) && tries < 16 => {
                        // Walk from Lut Gholein spawn (5153, 5203) toward the Palace Harem stairs (5050, 5142)
                        // until the UNIT_TILE warp enters AOI.
                        let wp_pt = if here.0 > 5100 { (5096u16, 5155u16) } else { (5050u16, 5142u16) };
                        self.again_now();
                        (format!("DungeonInteract walk toward Palace warp -> {wp_pt:?} (try {tries})"),
                            self.on_action(Action::Move { target: d2_gs::d2gs::Position { x: wp_pt.0, y: wp_pt.1 }, run: true }))
                    }
                    None => (format!("DungeonInteract kind={kind}: no live candidate in AOI"), Ok(true)),
                }
            }
            Move::BossNav { target, action } => {
                use std::sync::atomic::{AtomicU32, Ordering};
                static LAST_KEY: AtomicU32 = AtomicU32::new(0);
                static RETRIES: AtomicU32 = AtomicU32::new(0);
                static BEST_DIST: AtomicU32 = AtomicU32::new(u32::MAX);
                static STUCK: AtomicU32 = AtomicU32::new(0);
                // The hero's subtile at the previous try and the tries without a move.
                static LAST_HERE: AtomicU32 = AtomicU32::new(u32::MAX);
                static NO_MOVE: AtomicU32 = AtomicU32::new(0);
                let Some(here) = position else { return Ok(true) };
                let lvl = self.world.current_level().unwrap_or(0);
                let step_key = (u32::from(lvl) << 20) | (u32::from(target) << 4) | u32::from(action);
                let tries = if LAST_KEY.swap(step_key, Ordering::Relaxed) == step_key {
                    RETRIES.fetch_add(1, Ordering::Relaxed) + 1
                } else {
                    RETRIES.store(0, Ordering::Relaxed);
                    BEST_DIST.store(u32::MAX, Ordering::Relaxed);
                    STUCK.store(0, Ordering::Relaxed);
                    LAST_HERE.store(u32::MAX, Ordering::Relaxed);
                    NO_MOVE.store(0, Ordering::Relaxed);
                    0
                };
                let packed_here = (u32::from(here.0) << 16) | u32::from(here.1);
                let last_here = LAST_HERE.swap(packed_here, Ordering::Relaxed);
                let moved = last_here == u32::MAX || {
                    let (lx, ly) = ((last_here >> 16) as i32, (last_here & 0xFFFF) as i32);
                    (lx - i32::from(here.0)).abs().max((ly - i32::from(here.1)).abs()) >= 3
                };
                let no_move = if moved { NO_MOVE.store(0, Ordering::Relaxed); 0 } else { NO_MOVE.fetch_add(1, Ordering::Relaxed) + 1 };
                let dist = |pt: [f32; 2]| (pt[0] - f32::from(here.0)).abs().max((pt[1] - f32::from(here.1)).abs());
                let teleport_or_walk = |this: &mut Self, dest: (u16, u16), try_n: u32| -> (String, std::io::Result<bool>) {
                    let dx = i32::from(dest.0) - i32::from(here.0);
                    let dy = i32::from(dest.1) - i32::from(here.1);
                    let d = dx.abs().max(dy.abs());
                    let du = d as u32;
                    let prev_best = BEST_DIST.load(Ordering::Relaxed);
                    let stuck = if du + 5 < prev_best {
                        BEST_DIST.store(du, Ordering::Relaxed);
                        STUCK.store(0, Ordering::Relaxed);
                        0
                    } else {
                        STUCK.fetch_add(1, Ordering::Relaxed) + 1
                    };
                    // Every 5th stuck attempt, walk via pathfinder around tight corridor corners; otherwise rotate Teleport!
                    let use_tp = this.world.hud.right_skill.is_some_and(is_retail_teleport)
                        && !this.world.in_town().unwrap_or(true)
                        && d > 9
                        && (stuck == 0 || stuck % 5 != 4);
                    // Hop along the window's walk route while it makes progress; the rotation
                    // below stays the fallback once stuck (`D2R_MOVE_TP_ROUTE=0`: straight hops only).
                    // A route can bend away from the destination. Keep hopping while the hero moves at least
                    // three subtiles between tries. After four tries in place, fall back to the rotation.
                    // `D2R_MOVE_TP_ROUTE_MOVED=0`: the straight-gap gate as before.
                    let route_moved = !std::env::var("D2R_MOVE_TP_ROUTE_MOVED").is_ok_and(|v| v.trim() == "0");
                    let route_gate = if route_moved {
                        this.world.hud.right_skill.is_some_and(is_retail_teleport) && !this.world.in_town().unwrap_or(true) && d > 9 && no_move < 4
                    } else {
                        use_tp && stuck < 3
                    };
                    let route_hop = if route_gate { crate::cast_script::teleport_route_hop(feed, here, dest) } else { None };
                    if let Some((gx, gy)) = route_hop {
                        let ground = d2_gs::d2gs::Position { x: gx, y: gy };
                        let right = crate::casts::CastPress { right: true, free: true, ..Default::default() };
                        if let Some(press) = crate::casts::PointerCast::press(right, None, Some(ground), Some(54), this.pointer.identity(), None) {
                            return (format!("teleport route hop -> [{gx}, {gy}] toward {dest:?} (d={d}, try {try_n}, stuck {stuck})"), this.on_action(Action::PointerCast(press)));
                        }
                    }
                    if use_tp {
                        // Rotate around thick walls/voids & vary hop length when not making progress toward dest.
                        let angles: [f32; 8] = [0.0, 0.785, -0.785, 1.571, -1.571, 2.356, -2.356, 3.1416];
                        let ang = angles[(stuck as usize / 2) % angles.len()];
                        let radii: [f32; 3] = [22.0, 15.0, 28.0];
                        let rad = radii[(stuck as usize) % radii.len()];
                        let (co, si) = (ang.cos(), ang.sin());
                        let len = ((dx as f32).hypot(dy as f32)).max(1.0);
                        let step = len.min(rad).max(11.0);
                        let ux = (dx as f32) / len;
                        let uy = (dy as f32) / len;
                        let rx = ux * co - uy * si;
                        let ry = ux * si + uy * co;
                        let gx = (i32::from(here.0) + (rx * step).round() as i32).clamp(0, 65535) as u16;
                        let gy = (i32::from(here.1) + (ry * step).round() as i32).clamp(0, 65535) as u16;
                        let ground = d2_gs::d2gs::Position { x: gx, y: gy };
                        let right = crate::casts::CastPress { right: true, free: true, ..Default::default() };
                        if let Some(press) = crate::casts::PointerCast::press(right, None, Some(ground), Some(54), this.pointer.identity(), None) {
                            return (format!("teleport hop -> [{gx}, {gy}] toward {dest:?} (d={d}, try {try_n}, stuck {stuck})"), this.on_action(Action::PointerCast(press)));
                        }
                    }
                    // Test driver: a far walk leg the hero does not move on (the Blood Moor cliffs before the Den of
                    // Evil entrance) becomes a short step along the same route, 6..10 sub-tiles from the hero.
                    let short = (no_move >= 3).then(|| feed.route().0)
                        .flatten()
                        .filter(|(t, _)| *t == [dest.0, dest.1])
                        .and_then(|(_, points)| crate::cast_script::route_hop(&points, here, 6 + 2 * (no_move as i32 % 3)));
                    if let Some((x, y)) = short {
                        return (format!("short walk step -> [{x}, {y}] toward {dest:?} (d={d}, try {try_n}, stuck {stuck}, still {no_move})"),
                            this.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true }));
                    }
                    let (x, y) = crate::cast_script::follow_route(feed, here, dest);
                    (format!("walk leg -> [{x}, {y}] toward {dest:?} (d={d}, try {try_n}, stuck {stuck})"), this.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true }))
                };
                // Room-graph Teleport hops over the MapPlan rooms (D2R_ROOM_ROUTE=0 = greedy hop only).
                let route_or_greedy = |this: &mut Self, dest: (u16, u16), try_n: u32, _live_warp: bool| -> (String, std::io::Result<bool>) {
                    #[cfg(feature = "world")]
                    if crate::room_route::on() && this.world.hud.right_skill.is_some_and(is_retail_teleport) && !this.world.in_town().unwrap_or(true) {
                        let Some(script) = this.movement_script.as_mut() else { return teleport_or_walk(this, dest, try_n) };
                        let (same, undo, keep) = script.room_attempt(lvl, here, dest, _live_warp, || {
                            no_move < 4 && !std::env::var("D2R_MOVE_TP_ROUTE").is_ok_and(|v| v.trim() == "0")
                                && !std::env::var("D2R_MOVE_TP_ROUTE_MOVED").is_ok_and(|v| v.trim() == "0")
                                && feed.route().0.is_some_and(|(to, points)| to == [dest.0, dest.1]
                                    && crate::cast_script::route_hop(&points, here, crate::cast_script::TP_ROUTE_REACH).is_some())
                        });
                        if undo || keep {
                            let (msg, r) = teleport_or_walk(this, dest, try_n);
                            let reason = if undo { "room hops undo each other" } else { "room warp recovery" };
                            return (format!("{reason}: {msg}"), r);
                        }
                        if let Some(rooms) = crate::room_route::plan_rooms() {
                            let h = (i32::from(here.0), i32::from(here.1));
                            if let Some((hx, hy)) = crate::room_route::next_hop(&rooms, h, (i32::from(dest.0), i32::from(dest.1))) {
                                let hop = (hx.clamp(0, 65535) as u16, hy.clamp(0, 65535) as u16);
                                let d = (hx - h.0).abs().max((hy - h.1).abs());
                                if same < 4 && d > 9 {
                                    let ground = d2_gs::d2gs::Position { x: hop.0, y: hop.1 };
                                    let right = crate::casts::CastPress { right: true, free: true, ..Default::default() };
                                    if let Some(press) = crate::casts::PointerCast::press(right, None, Some(ground), Some(54), this.pointer.identity(), None) {
                                        return (format!("room hop -> {hop:?} toward {dest:?} (d={d}, try {try_n}, same {same}, {} rooms)", rooms.len()),
                                            this.on_action(Action::PointerCast(press)));
                                    }
                                }
                                let (msg, r) = teleport_or_walk(this, hop, try_n);
                                return (format!("room fallback (same {same}): {msg}"), r);
                            }
                        }
                    }
                    teleport_or_walk(this, dest, try_n)
                };
                match action {
                    0 => {
                        let skill = target;
                        let weapon_set = self.ui.weapon_set().map(panel_set).unwrap_or(presentation::WeaponSet::One);
                        let owner = self.world.hud.skill_owner;
                        (format!("BossNav select right skill {skill} (owner {owner:?})"),
                            self.on_action(Action::SelectSkill { side: presentation::SkillSide::Right, skill, source: None, weapon_set, owner }))
                    }
                    1 | 2 => {
                        let live = self.pointer.portals().script_quest_objects();
                        if tries == 0 {
                            eprintln!("boss lvl={lvl} action={action} target={target} hero={here:?}: live quest/portals={live:?}");
                        }
                        let is_pad = |r: u16| matches!(r, 192 | 304 | 305 | 306);
                        // objects.txt portals that a press opens before it carries the hero (Tristram, Arcane, Hell gate).
                        let is_gate = |r: u16| matches!(r, 60 | 298 | 342);
                        let cand = live.into_iter()
                            .filter(|&(_, rec, _, _, sel, _)| sel && (target == 0 || rec == target || (target == 192 && is_pad(rec))))
                            .min_by(|a, b| dist(a.3).total_cmp(&dist(b.3)));
                        match cand {
                            Some((key, rec, mode, pt, _, label)) => {
                                let d = dist(pt);
                                if d <= 6.0 || tries >= 22 {
                                    crate::portal_pick::set_script_hover(Some(key));
                                    self.pointer.object_input.set_script(Some(key));
                                    if action == 1 {
                                        (format!("BossNav hover rec={rec} guid={} mode={mode} label={label:?} at {pt:?} (d={d:.1})", key.guid), Ok(true))
                                    } else {
                                        crate::portal_pick::set_script_hover(None);
                                        self.pointer.object_input.set_script(None);
                                        let sent = self.on_action(Action::OperateStash { object: key });
                                        // travel: a closed portal (mode 0, e.g. the Arcane Sanctuary portal in Palace
                                        // Cellar 3) opens on the first operate; the step repeats until it is open (mode 2)
                                        // and the press takes the hero through.
                                        if mode == 0 && is_gate(rec) && tries < 40 {
                                            self.again_now();
                                        }
                                        (format!("BossNav press rec={rec} guid={} mode={mode} label={label:?} at {pt:?} (d={d:.1})", key.guid), sent)
                                    }
                                } else {
                                    let dest = (pt[0].round().clamp(0., 65535.) as u16, pt[1].round().clamp(0., 65535.) as u16);
                                    let r = teleport_or_walk(self, dest, tries);
                                    self.again_now();
                                    r
                                }
                            }
                            None => {
                                // harro Batch 29: name the target's unselectable live rows with their server mode
                                // (objects.txt SelectableN of that mode is 0, so retail shows no hover either).
                                let unsel: Vec<(u16, u32, u8)> = self.pointer.portals().script_quest_objects().into_iter()
                                    .filter(|&(_, rec, _, _, sel, _)| !sel && target != 0 && rec == target)
                                    .map(|(key, rec, mode, _, _, _)| (rec, key.guid, mode))
                                    .collect();
                                // travel: a portal in its opening mode (1) is not selectable; wait for it to open.
                                if action == 2 && tries < 40 && unsel.iter().any(|&(rec, _, mode)| mode == 1 && is_gate(rec)) {
                                    self.again_now();
                                    (format!("BossNav waiting for opening portal {unsel:?} (try {tries})"), Ok(true))
                                } else {
                                (format!("BossNav action={action} target={target}: no selectable quest/portal in AOI (unselectable rec/guid/mode {unsel:?})"), Ok(true))
                                }
                            }
                        }
                    }
                    3 => {
                        #[cfg(feature = "world")]
                        let plan_pt: Option<(u16, u16)> = d2r_render::world_host::generated::with_plan(|plan| {
                            let ox = plan.origin_tiles[0] * 5;
                            let oy = plan.origin_tiles[1] * 5;
                            let mut pts: Vec<(u16, u16)> = plan.preset_units.iter()
                                .filter(|u| u.objects_record == Some(i32::from(target)))
                                .filter_map(|u| Some((u16::try_from(ox + u.subtile[0]).ok()?, u16::try_from(oy + u.subtile[1]).ok()?)))
                                .collect();
                            pts.sort_by_key(|&(x, y)| (i32::from(x) - i32::from(here.0)).abs().max((i32::from(y) - i32::from(here.1)).abs()));
                            pts.first().copied()
                        }).flatten();
                        #[cfg(not(feature = "world"))]
                        let plan_pt: Option<(u16, u16)> = None;
                        if tries == 0 {
                            eprintln!("boss nav-obj lvl={lvl} target_rec={target} hero={here:?} -> plan_pt={plan_pt:?}");
                        }
                        match plan_pt {
                            Some(dest) => {
                                let d = (i32::from(dest.0) - i32::from(here.0)).abs().max((i32::from(dest.1) - i32::from(here.1)).abs());
                                if d <= 8 || tries >= 120 {
                                    (format!("BossNav arrived at rec={target} dest={dest:?} (d={d}, tries={tries})"), Ok(true))
                                } else {
                                    let r = teleport_or_walk(self, dest, tries);
                                    self.again_now();
                                    r
                                }
                            }
                            None => (format!("BossNav nav-obj rec={target}: not in MapPlan"), Ok(true)),
                        }
                    }
                    4 => {
                        let warps = self.pointer.portals().script_warps();
                        if tries % 25 == 0 {
                            // The live warps and their resolved destinations (the Batch 28
                            // Worldstone Keep 2 descent never matched a live warp to 130).
                            eprintln!("boss warps lvl={lvl} target={target} try={tries} hero={here:?}: {warps:?}");
                        }
                        let matches_dest = |d: u16| d == target || (target == 66 && (66..=72).contains(&d));
                        let live_warp = warps.into_iter()
                            .filter(|w| w.1.is_some_and(matches_dest))
                            .min_by(|a, b| dist(a.2).total_cmp(&dist(b.2)))
                            .and_then(|(id, dest, pt)| self.pointer.portals().script_key(5, id).map(|k| (id, dest, pt, k)));
                        if let Some((id, dest, pt, key)) = live_warp {
                            let d = dist(pt);
                            if d <= 6.0 || tries >= 120 {
                                self.pointer.object_input.set_script(Some(key));
                                crate::portal_pick::set_script_hover(Some(key));
                                (format!("BossNav enter warp id={id} dest={dest:?} at {pt:?} (d={d:.1}, tries={tries})"),
                                    self.on_action(Action::OperateStash { object: key }))
                            } else {
                                let dest_u = (pt[0].round().clamp(0., 65535.) as u16, pt[1].round().clamp(0., 65535.) as u16);
                                let r = route_or_greedy(self, dest_u, tries, true);
                                self.again_now();
                                r
                            }
                        } else if tries < 120 {
                            // travel: beside a warp the near rooms span two levels and `current_level` is None;
                            // the warp search runs on the level of the hero's own room.
                            let hero_lvl = crate::casts::hero_level(&self.world).unwrap_or(lvl);
                            #[cfg(feature = "world")]
                            let level_warp: Option<(u16, u16)> = d2r_render::world_host::generated::with_plan(|plan| {
                                let level = if hero_lvl != 0 { hero_lvl } else { plan.level };
                                let levels = d2r_render::world_host::generated::plan_levels();
                                crate::travel::warps_toward(plan, levels, level, here, target).first().copied()
                            }).flatten();
                            #[cfg(feature = "world")]
                            let warp_room: Option<(u16, u16)> = level_warp.or_else(|| d2r_render::world_host::generated::with_plan(|plan| {
                                let slot = plan.vis.iter().position(|&v| v == i32::from(target) || (target == 66 && (66..=72).contains(&v)));
                                let bit = slot.map(|k| 0x10u32 << k);
                                // travel: a maze keeps no warp bits on its pieces; its stair rooms are the lvlprest
                                // `Next` rooms (deeper) and `Prev` rooms (back).
                                let from_level = if hero_lvl != 0 { hero_lvl } else { plan.level };
                                let deeper = target > from_level;
                                let piece = bit.and_then(|b| plan.pieces.iter().find(|p| p.room_flags & b != 0))
                                    .or_else(|| plan.pieces.iter().find(|p| crate::travel::maze_stair(p.def) == Some(deeper)))
                                    .or_else(|| plan.pieces.iter().find(|p| match target {
                                        120 => matches!(p.def, 1022..=1025),
                                        114 => matches!(p.def, 1026..=1029),
                                        124 => matches!(p.def, 1046..=1048),
                                        66 => matches!(p.def, 383 | 385 | 387 | 388),
                                        20 => matches!(p.def, 163 | 164),
                                        8 => p.def == 52, // LvlPrest "Act 1 - DOE Entrance" in the Blood Moor
                                        62..=64 => matches!(p.def, 501..=504),
                                        _ => matches!(p.def, 291..=294 | 788..=791 | 1078..=1081),
                                    }));
                                let from_piece = piece.and_then(|p| {
                                    let [px, py] = p.tile_origin();
                                    let [sx, sy] = p.size_tiles.unwrap_or([8, 8]);
                                    let ax = (plan.origin_tiles[0] + px + sx / 2) * 5;
                                    let ay = (plan.origin_tiles[1] + py + sy / 2) * 5;
                                    Some((u16::try_from(ax).ok()?, u16::try_from(ay).ok()?))
                                });
                                // travel: an outdoor level keeps the warp bit on the generator's out room (a cave
                                // mouth in the Cold Plains), not on a preset piece.
                                from_piece.or_else(|| {
                                    let b = bit?;
                                    let k = plan.wild.room_flags.iter().position(|f| f & b != 0)?;
                                    let r = plan.wild.rooms.get(k)?;
                                    let ax = (plan.origin_tiles[0] + r.x * 8 + 4) * 5;
                                    let ay = (plan.origin_tiles[1] + r.y * 8 + 4) * 5;
                                    Some((u16::try_from(ax).ok()?, u16::try_from(ay).ok()?))
                                })
                            }).flatten());
                            #[cfg(not(feature = "world"))]
                            let level_warp: Option<(u16, u16)> = None;
                            #[cfg(not(feature = "world"))]
                            let warp_room: Option<(u16, u16)> = None;
                            if tries == 0 {
                                #[cfg(feature = "world")]
                                let vis = d2r_render::world_host::generated::with_plan(|plan| (plan.vis, plan.wild.rooms.len(), plan.wild.room_flags.iter().filter(|f| **f & 0xff0 != 0).count()));
                                #[cfg(not(feature = "world"))]
                                let vis: Option<()> = None;
                                eprintln!("boss descend lvl={lvl} hero_lvl={hero_lvl} -> target={target} hero={here:?} warp_room={warp_room:?} level_warp={level_warp:?} (plan vis, out rooms, out rooms with warp bits: {vis:?})");
                            }
                            // travel: at the plan's warp toward the target, the live warp standing there is
                            // that warp even when its resolved destination disagrees (the joined-plan level row).
                            let near = |p: [f32; 2], q: (u16, u16)| (p[0] - f32::from(q.0)).abs().max((p[1] - f32::from(q.1)).abs()) <= 8.0;
                            let at_warp = level_warp.filter(|&q| near([f32::from(here.0), f32::from(here.1)], q))
                                .and_then(|q| self.pointer.portals().script_warps().into_iter().find(|w| near(w.2, q)))
                                .and_then(|(id, dest, pt)| self.pointer.portals().script_key(5, id).map(|k| (id, dest, pt, k)));
                            match (warp_room, at_warp) {
                                (Some(_), Some((id, dest, pt, key))) => {
                                    self.pointer.object_input.set_script(Some(key));
                                    crate::portal_pick::set_script_hover(Some(key));
                                    (format!("BossNav enter the plan's warp id={id} (resolved dest {dest:?}) at {pt:?} toward {target}"),
                                        self.on_action(Action::OperateStash { object: key }))
                                }
                                (Some(dest), None) => {
                                    let r = route_or_greedy(self, dest, tries, false);
                                    self.again_now();
                                    r
                                }
                                (None, _) => (format!("BossNav descend target={target}: no exit room in MapPlan"), Ok(true)),
                            }
                        } else {
                            (format!("BossNav descend target={target}: timed out after {tries} tries"), Ok(true))
                        }
                    }
                    5 => {
                        // Advance into the boss chamber's heart / throne (Chaos Heart def=862, Catacombs 4 north room,
                        // Throne of Destruction north throne end).
                        #[cfg(feature = "world")]
                        let dest: Option<(u16, u16)> = d2r_render::world_host::generated::with_plan(|plan| {
                            if target == 107 && lvl == 108 {
                                // Back out of Chaos Sanctuary over its south edge into the River of
                                // Flame. Installed levels.txt 108: OffsetY 1000 + SizeY 120 tiles -> edge subtile y 5600; aim 15 past it.
                                return Some(((1500 + 60) * 5, (1000 + 120) * 5 + 15));
                            }
                            if target == 108 {
                                // River of Flame (107) -> Chaos Sanctuary (108): walk/teleport NE (-Y) along the bridge
                                // until inside level 108, then center on Chaos Heart (def 862).
                                if lvl == 107 {
                                    // Use a fixed goal so progress can be measured. Installed levels.txt 108 has OffsetX 1500, OffsetY 1000,
                                    // SizeX/SizeY 120 tiles -> south edge centre subtile (7800, 5600); aim 10 inside.
                                    if std::env::var("D2R_MOVE_CHAOS_GOAL").is_ok_and(|v| v.trim() == "0") {
                                        return Some((here.0, here.1.saturating_sub(40)));
                                    }
                                    return Some(((1500 + 60) * 5, (1000 + 120) * 5 - 10));
                                }
                                if let Some(p) = plan.pieces.iter().find(|p| p.def == 862) {
                                    let [px, py] = p.tile_origin();
                                    let [sx, sy] = p.size_tiles.unwrap_or([16, 16]);
                                    return Some(((plan.origin_tiles[0] + px + sx / 2) as u16 * 5, (plan.origin_tiles[1] + py + sy / 2) as u16 * 5));
                                }
                            }
                            if target == 37 {
                                // Catacombs 4 (Andariel): Andariel stands north-west of entry (-Y).
                                let ax = (plan.origin_tiles[0] + plan.size_cells[0] * 4) * 5;
                                let ay = (plan.origin_tiles[1] + 10) * 5;
                                return Some((ax.clamp(0, 65535) as u16, ay.clamp(0, 65535) as u16));
                            }
                            if target == 131 {
                                // Throne of Destruction (Baal): Baal sits at the north end of the throne room (-Y).
                                if let Some(u) = plan.preset_units.iter().find(|u| u.objects_record == Some(563)) {
                                    let ax = plan.origin_tiles[0] * 5 + u.subtile[0];
                                    let ay = plan.origin_tiles[1] * 5 + u.subtile[1] + 18;
                                    return Some((ax.clamp(0, 65535) as u16, ay.clamp(0, 65535) as u16));
                                }
                                let ax = (plan.origin_tiles[0] + plan.size_cells[0] * 4) * 5;
                                let ay = (plan.origin_tiles[1] + 14) * 5;
                                return Some((ax.clamp(0, 65535) as u16, ay.clamp(0, 65535) as u16));
                            }
                            if target == 105 {
                                // City of the Damned (106) -> Plains of Despair (105): head south (+Y) across border.
                                return Some((here.0, here.1.saturating_add(35)));
                            }
                            if target == 33 {
                                // Inner Cloister (32) -> Cathedral (33): head north-east (-X/-Y) into Cathedral nave.
                                return Some((here.0.saturating_sub(32), here.1.saturating_sub(18)));
                            }
                            if target == 110 {
                                // Frigid Highlands (111) -> Bloody Foothills (110): head east (+X) toward Shenk.
                                return Some((here.0.saturating_add(40), here.1));
                            }
                            if target == 132 {
                                // Worldstone Chamber (132): advance north-west (-Y) across the bridge toward Baal (`baalcrab`).
                                return Some((here.0, here.1.saturating_sub(42)));
                            }
                            if target == 124 {
                                // Halls of Vaught (124): advance toward Nihlathak's platform (`462`).
                                if let Some(u) = plan.preset_units.iter().find(|u| u.objects_record == Some(462)) {
                                    let ax = plan.origin_tiles[0] * 5 + u.subtile[0];
                                    let ay = plan.origin_tiles[1] * 5 + u.subtile[1];
                                    return Some((ax.clamp(0, 65535) as u16, ay.clamp(0, 65535) as u16));
                                }
                            }
                            if target == 83 {
                                // Travincal (83): Compelling Orb (404) at the northern temple (-Y).
                                if let Some(u) = plan.preset_units.iter().find(|u| u.objects_record == Some(404)) {
                                    let ax = plan.origin_tiles[0] * 5 + u.subtile[0];
                                    let ay = plan.origin_tiles[1] * 5 + u.subtile[1] + 6;
                                    return Some((ax.clamp(0, 65535) as u16, ay.clamp(0, 65535) as u16));
                                }
                            }
                            if target == 40 {
                                // Act II Lut Gholein (40): Jerhyn's Palace interior (`visbox_palace_01` center ~ local HD 131, 310 -> subtile 66, 155).
                                let [px, py] = plan.pieces.iter().max_by_key(|p| p.room_seeds.len()).map(|p| p.tile_origin()).unwrap_or([0, 0]);
                                let ax = (plan.origin_tiles[0] + px) * 5 + 66;
                                let ay = (plan.origin_tiles[1] + py) * 5 + 155;
                                return Some((ax.clamp(0, 65535) as u16, ay.clamp(0, 65535) as u16));
                            }
                            if target == 109 {
                                // Act V Harrogath (109): Malah's house interior (`visbox_harrograth_01` center ~ local HD 156, 44 -> subtile 78, 22).
                                let [px, py] = plan.pieces.iter().max_by_key(|p| p.room_seeds.len()).map(|p| p.tile_origin()).unwrap_or([0, 0]);
                                let ax = (plan.origin_tiles[0] + px) * 5 + 78;
                                let ay = (plan.origin_tiles[1] + py) * 5 + 22;
                                return Some((ax.clamp(0, 65535) as u16, ay.clamp(0, 65535) as u16));
                            }
                            None
                        }).flatten();
                        #[cfg(not(feature = "world"))]
                        let dest: Option<(u16, u16)> = None;
                        // The fixed south edge of Chaos (levels.txt 108) works even where the plan is unavailable.
                        let dest = dest.or_else(|| (target == 107 && lvl != 107).then_some(((1500 + 60) * 5, (1000 + 120) * 5 + 15)));
                        match dest {
                            Some(dpt) => {
                                let d = (i32::from(dpt.0) - i32::from(here.0)).abs().max((i32::from(dpt.1) - i32::from(here.1)).abs());
                                let cap = if matches!(target, 40 | 109) { 25 } else { 75 };
                                if (target != 108 || lvl == 108) && (target != 107 || lvl == 107) && (d <= 10 || tries >= cap) {
                                    (format!("BossNav chamber target={target} arrived lvl={lvl} at {here:?} (dest={dpt:?}, d={d})"), Ok(true))
                                } else if tries >= 80 {
                                    (format!("BossNav chamber target={target} stopped at lvl={lvl} {here:?} after {tries} tries"), Ok(true))
                                } else {
                                    let r = if target == 37 { route_or_greedy(self, dpt, tries, false) } else { teleport_or_walk(self, dpt, tries) };
                                    self.again_now();
                                    r
                                }
                            }
                            None => (format!("BossNav chamber target={target}: no destination"), Ok(true)),
                        }
                    }
                    6 => {
                        // Self-recovering Waypoint navigation (walk in town; teleport_or_walk outside town).
                        let in_town = self.world.in_town() == Some(true);
                        // gate-kurast 1210 (`town_wp_walk`): in town the walk is an approach with its own progress
                        // stall and step budget, not 35 ticks.
                        let town_walk = in_town && crate::move_script::town_wp_walk_on();
                        if let Some((_, wp)) = self.nearest_waypoint(here) {
                            let d = (i32::from(wp[0]) - i32::from(here.0)).abs().max((i32::from(wp[1]) - i32::from(here.1)).abs());
                            if town_walk {
                                self.town_wp_walk(name, here, (wp[0].clamp(0, 65535) as u16, wp[1].clamp(0, 65535) as u16), tries, feed)
                            } else if d <= 5 || tries >= 35 {
                                (format!("BossNav reached WP {wp:?} (d={d}, tries={tries})"), Ok(true))
                            } else if !in_town {
                                let dest = (wp[0].clamp(0, 65535) as u16, wp[1].clamp(0, 65535) as u16);
                                let r = teleport_or_walk(self, dest, tries);
                                self.again_now();
                                r
                            } else {
                                let (x, y) = crate::cast_script::follow_route(feed, here, (wp[0].clamp(0, 65535) as u16, wp[1].clamp(0, 65535) as u16));
                                self.again_now();
                                (format!("BossNav town WP walk -> [{x}, {y}] toward {wp:?} (d={d}, try {tries})"),
                                    self.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true }))
                            }
                        } else if tries < 35 || town_walk {
                            #[cfg(feature = "world")]
                            let wp_pt: Option<(u16, u16)> = d2r_render::world_host::generated::with_plan(|plan| {
                                let ox = plan.origin_tiles[0] * 5;
                                let oy = plan.origin_tiles[1] * 5;
                                plan.preset_units.iter()
                                    // Every waypoint row of the installed
                                    // objects.txt (OperateFn 23, `cast_script::town_waypoint`); the fixed list missed
                                    // the River of Flame waypoint after the walk back from Chaos.
                                    // `D2R_MOVE_WP_TABLE=0`: the fixed list only.
                                    .find(|u| matches!(u.objects_record, Some(119 | 156 | 237 | 398 | 429))
                                        || (!std::env::var("D2R_MOVE_WP_TABLE").is_ok_and(|v| v.trim() == "0")
                                            && u.objects_record.and_then(|r| u16::try_from(r).ok()).is_some_and(crate::cast_script::town_waypoint)))
                                    .and_then(|u| Some((u16::try_from(ox + u.subtile[0]).ok()?, u16::try_from(oy + u.subtile[1]).ok()?)))
                            }).flatten();
                            #[cfg(not(feature = "world"))]
                            let wp_pt: Option<(u16, u16)> = None;
                            match wp_pt {
                                Some(wp) if !in_town => {
                                    let r = teleport_or_walk(self, wp, tries);
                                    self.again_now();
                                    r
                                }
                                Some(wp) if town_walk => self.town_wp_walk(name, here, wp, tries, feed),
                                Some(wp) => {
                                    let (x, y) = crate::cast_script::follow_route(feed, here, wp);
                                    self.again_now();
                                    (format!("BossNav plan town WP walk -> [{x}, {y}] toward {wp:?} (try {tries})"),
                                        self.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true }))
                                }
                                None if tries >= 35 => (format!("BossNav WP: timed out after {tries} tries (none in AOI or MapPlan)"), Ok(true)),
                                None => {
                                    // At a level border the plan may be briefly unavailable. Retry the lookup.
                                    self.again_now();
                                    (format!("BossNav WP: none in AOI or MapPlan (lvl={lvl}, try {tries})"), Ok(true))
                                }
                            }
                        } else {
                            (format!("BossNav WP: timed out after {tries} tries"), Ok(true))
                        }
                    }
                    7 => {
                        // Drop gold (`target > 0`) or first carried bag item (`target == 0`)
                        // for live item-drop trajectory verification.
                        if target > 0 {
                            (format!("BossNav drop gold amount={target} at {here:?}"),
                                self.on_action(Action::DropGold { amount: u32::from(target) }))
                        } else {
                            let bag_item = self.world.items.items().find_map(|it| {
                                if !matches!(it.holder, Holder::Own | Holder::Unit { unit_type: 0, .. }) {
                                    return None;
                                }
                                let Place::Bag { x: column, y: row } = it.place else {
                                    return None;
                                };
                                let code = it.code.as_ref().map(|c| c.as_str().trim_end()).unwrap_or("");
                                // Skip tomes (`tbk`/`ibk`) and Horadric Cube (`box`) so we don't drop essential gear.
                                if matches!(code, "tbk" | "ibk" | "box") {
                                    return None;
                                }
                                Some((it.id, column, row, code.to_string()))
                            });
                            if let Some(m) = self.movement_script.as_mut() {
                                m.drop = bag_item.as_ref().map(|b| b.0); // gate: `DropCheck` reports it
                            }
                            match bag_item {
                                Some((item_id, column, row, code)) => (
                                    format!("BossNav drop bag item id={item_id} code={code} from ({column},{row}) at {here:?}"),
                                    self.on_action(Action::DropCarriedItem {
                                        item_id,
                                        from: d2r_ui::stash_panel::StashPlace::Inventory(
                                            d2r_ui::inventory::Location::Bag { column, row },
                                        ),
                                        stash_opened: None,
                                    }),
                                ),
                                None => ("BossNav drop bag item: none found in bag".into(), Ok(true)),
                            }
                        }
                    }
                    8 => {
                        // Find & open the nearest unopened chest/container/barrel in AOI.
                        let cand = self.pointer.doors_mut().live().into_iter()
                            .filter(|&(_, _, mode, _, is_door)| !is_door && mode == 0)
                            .min_by(|a, b| dist(a.3).total_cmp(&dist(b.3)));
                        match cand {
                            Some((key, rec, mode, pt, _)) => {
                                let d = dist(pt);
                                if d <= 6.0 || tries >= 22 {
                                    if let Some(m) = self.movement_script.as_mut() {
                                        m.record_chest_press(key); // gate: `ChestCheck` reports the answer
                                    }
                                    (format!("BossNav open container rec={rec} guid={} mode={mode} at {pt:?} (d={d:.1})", key.guid),
                                        self.on_action(Action::OperateStash { object: key }))
                                } else {
                                    let dest = (pt[0].round().clamp(0., 65535.) as u16, pt[1].round().clamp(0., 65535.) as u16);
                                    let r = teleport_or_walk(self, dest, tries);
                                    self.again_now();
                                    r
                                }
                            }
                            None => (format!("BossNav open container: no unopened container in AOI (lvl={lvl})"), Ok(true)),
                        }
                    }
                    9 => {
                        // Approach and script-hover the nearest live warp (optionally filtered
                        // by destination level `target > 0`) to prove doorway highlight + localized hover tooltip.
                        let warps = self.pointer.portals().script_warps();
                        let cand = warps.iter()
                            .filter(|&&(_, dest, _)| target == 0 || dest == Some(target))
                            .min_by(|a, b| dist(a.2).total_cmp(&dist(b.2)))
                            .copied();
                        match cand {
                            Some((wid, dest, pt)) => {
                                let d = dist(pt);
                                if d <= 14.0 || tries >= 20 {
                                    if let Some(key) = self.pointer.portals().script_key(crate::portal_pick::UNIT_WARP, wid) {
                                        crate::portal_pick::set_script_hover(Some(key));
                                        self.pointer.object_input.set_script(Some(key));
                                    }
                                    (format!("BossNav hover warp id={wid} dest={dest:?} at {pt:?} (d={d:.1})"), Ok(true))
                                } else {
                                    let dest_pt = (pt[0].round().clamp(0., 65535.) as u16, pt[1].round().clamp(0., 65535.) as u16);
                                    let r = teleport_or_walk(self, dest_pt, tries);
                                    self.again_now();
                                    r
                                }
                            }
                            None => {
                                // Explore via MapPlan warp scan if no warp unit is in AOI yet.
                                #[cfg(feature = "world")]
                                let plan_warp: Option<(u16, u16)> = d2r_render::world_host::generated::with_plan(|plan| {
                                    let files = d2r_assets::gamefiles::active()?;
                                    struct S<'a>(&'a d2r_assets::gamefiles::GameFiles);
                                    impl d2r_assets::source::AssetSource for S<'_> {
                                        fn read(&mut self, p: &str) -> d2r_assets::Result<d2r_assets::source::AssetBytes> {
                                            Ok(d2r_assets::source::AssetBytes::new(p, self.0.read(p)?))
                                        }
                                    }
                                    let mut src = S(files);
                                    let tables = d2r_map::generation::outdoor_official::Tables::load(&mut src).ok()?;
                                    let rows = d2r_map::generation::entrance::plan_warp_meta(&mut src, &tables, plan).ok()?;
                                    rows.into_iter()
                                        .filter(|&(_, _, _, dest)| target == 0 || dest == target)
                                        .min_by_key(|(t, _, _, _)| (t[0] * 5 - i32::from(here.0)).abs() + (t[1] * 5 - i32::from(here.1)).abs())
                                        .map(|(t, _, _, _)| ((t[0] * 5).clamp(0, 65535) as u16, (t[1] * 5).clamp(0, 65535) as u16))
                                }).flatten();
                                #[cfg(not(feature = "world"))]
                                let plan_warp: Option<(u16, u16)> = None;
                                if let Some(dest_pt) = plan_warp && tries < 45 {
                                    let r = teleport_or_walk(self, dest_pt, tries);
                                    self.again_now();
                                    r
                                } else {
                                    (format!("BossNav hover warp: none found in lvl={lvl} target={target}"), Ok(true))
                                }
                            }
                        }
                    }
                    10 => {
                        crate::portal_pick::set_script_hover(None);
                        self.pointer.object_input.set_script(None);
                        ("BossNav cleared script hover".into(), Ok(true))
                    }
                    11 | 12 => {
                        // Approach and script-hover the nearest unopened container/breakable
                        // (`target == 0`) or closed door (`target == 1`) in AOI to prove object hover brighten A/B.
                        // `target >= 2` is an objects.txt record of this
                        // binding in any mode the pick offers (the Trap Door 74 closed and opened); action 12 presses it
                        // (0x13) where action 11 only hovers.
                        let want_door = target == 1;
                        let by_record = target >= 2;
                        // A record target is owned by the portal binding (objects.txt OpenWarp / stairs: the Trap Door 74),
                        // so its offered keys and press go through `portals` like a user click; records come from 0x51.
                        use crate::portal_pick::ScriptObjectMode::Known;
                        let door_row = |(key, rec, mode, pt, door)| (key, rec, Known(mode), pt, door);
                        let (offered, live) = if by_record {
                            let portals = self.pointer.portals();
                            let picks = portals.pickables();
                            let mut offered: Vec<_> = picks.iter().map(|p| p.key).collect();
                            let mut rows: Vec<_> = picks.iter().filter_map(|p| {
                                let rec = self.approach.object_record(p.key.guid)?;
                                Some((p.key, rec, portals.script_object_mode(p.key, rec), p.subtile, false))
                            }).collect();
                            // Also include operated objects owned by `door_pick` (e.g. Horadric Orifice rec 152).
                            if !rows.iter().any(|r| r.1 == target) {
                                let door_picks: Vec<_> = self.pointer.doors_mut().pickables().map(|p| p.key).collect();
                                let door_live = self.pointer.doors_mut().live();
                                offered.extend(door_picks);
                                rows.extend(door_live.into_iter().map(door_row));
                            }
                            (offered, rows)
                        } else {
                            (self.pointer.doors_mut().pickables().map(|p| p.key).collect(), self.pointer.doors_mut().live().into_iter().map(door_row).collect())
                        };
                        if tries == 0 && by_record {
                            let rows: Vec<_> = live.iter().filter(|r| r.1 == target).map(|r| (r.0.guid, r.2, r.3, offered.contains(&r.0))).collect();
                            eprintln!("boss lvl={lvl} action={action} rec={target} hero={here:?}: live (guid, mode, at, offered) {rows:?}");
                        }
                        let cand = live.into_iter()
                            .filter(|&(key, rec, mode, _, is_door)| if by_record { rec == target && offered.contains(&key) } else { is_door == want_door && mode == Known(0) })
                            .min_by(|a, b| dist(a.3).total_cmp(&dist(b.3)));
                        match cand {
                            Some((key, rec, mode, pt, _)) => {
                                let d = dist(pt);
                                if d <= 8.0 || tries >= 22 {
                                    crate::portal_pick::set_script_hover(Some(key));
                                    self.pointer.object_input.set_script(Some(key));
                                    if action == 12 {
                                        crate::portal_pick::set_script_hover(None);
                                        self.pointer.object_input.set_script(None);
                                        (format!("BossNav press object rec={rec} guid={} mode={mode:?} at {pt:?} (d={d:.1})", key.guid),
                                            self.on_action(Action::OperateStash { object: key }))
                                    } else {
                                        if by_record {
                                            // a2-trap-door label diagnosis: the binding's own frame vs the published frame
                                            // (`portal_pick::frame()`, what the window's hover label reads).
                                            let own = self.pointer.portals().frame();
                                            let own_r = own.regions.iter().find(|r| r.key == key).map(|r| (r.area, r.label.clone()));
                                            let publ = self.pointer.object_input.frame();
                                            let pub_r = publ.regions.iter().find(|r| r.key == key).map(|r| (r.area, r.label.clone()));
                                            eprintln!("trapdoor hover {key:?}: own frame {} regions, region {own_r:?}; published frame {} regions, region {pub_r:?}",
                                                own.regions.len(), publ.regions.len());
                                        }
                                        (format!("BossNav hover object rec={rec} guid={} mode={mode:?} at {pt:?} (d={d:.1})", key.guid), Ok(true))
                                    }
                                } else {
                                    let dest = (pt[0].round().clamp(0., 65535.) as u16, pt[1].round().clamp(0., 65535.) as u16);
                                    let r = teleport_or_walk(self, dest, tries);
                                    self.again_now();
                                    r
                                }
                            }
                            None => (format!("BossNav action={action} object (door={want_door}, rec={target}): none offered in AOI (lvl={lvl})"), Ok(true)),
                        }
                    }
                    _ => (format!("BossNav unknown action={action}"), Ok(true)),
                }
            }
            Move::AwaitWaypointMenu => {
                if self.world.waypoints.is_open() {
                    (format!("the server opened the waypoint menu (0x63), level {:?}", self.world.current_level()), Ok(true))
                } else {
                    self.again_now();
                    ("waiting for the waypoint menu (0x63)".into(), Ok(true))
                }
            }
            Move::AwaitLevel { level } => {
                let here = crate::casts::arrival_level(&self.world);
                let level_ready = here == Some(level) && feed.ready() && feed.ready_level().is_none_or(|l| l == level) && position.is_some();
                // Also wait for the travel's loading screen to end (`arrive_settled`).
                let settled = !crate::move_script::arrive_after_screen_on() || {
                    let now = self.now_ms();
                    let shown = crate::presentation::world_audio_ready();
                    self.movement_script.as_mut().is_none_or(|m| m.arrive_settled(now, level_ready, shown))
                };
                if level_ready && settled {
                    let now = self.now_ms();
                    let travel = self.movement_script.as_mut().and_then(|m| {
                        m.arrived(now);
                        m.travel_ms
                    });
                    (format!("level {level} ready (in_town {:?}, position {position:?}, travel {travel:?} ms)", self.world.in_town()), Ok(true))
                } else {
                    self.again_now();
                    (format!("waiting for level {level} (level {here:?}, ready {})", feed.ready()), Ok(true))
                }
            }
            Move::TravelCheck { want, from, kind } => {
                let facts = self.travel_facts(want, from, kind, position);
                (crate::travel::case_line(name.split('.').next().unwrap_or(name), &facts), Ok(true))
            }
            Move::WaypointCheck => match self.world.waypoints.open().map(|m| (m.object, m.history)) {
                Some((object, history)) => match crate::travel::destinations() {
                    Some(d) => (crate::travel::wp_check_line(d, object, history, crate::casts::waypoint_level(&self.world)), Ok(true)),
                    None => ("travel wpcheck no installed levels.txt".into(), Ok(true)),
                },
                None => match position.and_then(|at| self.nearest_waypoint(at)) {
                    Some((object, _)) => {
                        self.again_now();
                        ("waypoint menu not open: pressing the nearest waypoint".into(), self.on_action(Action::OperateStash { object }))
                    }
                    None => {
                        self.again_now();
                        ("waypoint menu not open, no live waypoint".into(), Ok(true))
                    }
                },
            },
            Move::TownPortal => self.town_portal(position),
            Move::BuyFill { code } => self.buy_fill(code),
            Move::ChronicleReward { kind, enabled } => {
                #[cfg(d2r_world_host)]
                {
                    use d2r_ui::chronicle::model::Kind;
                    let now = self.now_ms();
                    let reward = match kind {
                        0 => Kind::Unique,
                        1 => Kind::Set,
                        _ => Kind::Runeword,
                    };
                    if let Some(view) = crate::chronicle::view() {
                        let before = self.world.player_id.map(crate::chronicle::mask).unwrap_or(0);
                        let res = self.on_action(Action::ChronicleReward {
                            generation: view.generation,
                            kind: reward,
                            enabled,
                        });
                        let after = self.world.player_id.map(crate::chronicle::mask).unwrap_or(0);
                        (
                            format!(
                                "chronicle reward kind={reward:?} enabled={enabled} gen={} mask_before={before:#x} mask_after={after:#x} t_ms={now}",
                                view.generation
                            ),
                            res,
                        )
                    } else {
                        (format!("chronicle reward skipped (no Chronicle view) kind={reward:?} enabled={enabled} t_ms={now}"), Ok(true))
                    }
                }
                #[cfg(not(d2r_world_host))]
                {
                    let _ = (kind, enabled);
                    ("chronicle reward unavailable in non-world build".into(), Ok(true))
                }
            }
            Move::Hand { script } => {
                #[cfg(d2r_world_host)]
                crate::presentation::arm_realm_hand(script, "travel-");
                (format!("hand script armed: {script}"), Ok(true))
            }
            Move::WaypointClose => match self.world.waypoints.open().map(|m| m.object) {
                Some(object) => {
                    let opened = self.world.waypoints.opens();
                    ("server opened the waypoint menu (0x63): WaypointClose".into(), self.on_action(Action::WaypointClose { object, opened }))
                }
                None => ("the waypoint menu is not open (no 0x63 since the press)".into(), Ok(true)),
            },
        };
        let here = self.world.position.map(|p| (p.x, p.y));
        let mut flip = None;
        if let Some(m) = self.movement_script.as_mut() {
            let (name, sent) = m.step();
            eprintln!("{}", m.end(&detail, here));
            flip = name.and_then(|n| m.flip.note(n, &detail, &sent, here)).map(|leg| (leg, sent));
        }
        if let Some((leg, sent)) = flip {
            self.flip_note(leg, &sent, here);
        }
        done
    }

    /// The lane's state when a gate step's sends of one far leg flip (`crate::gate_approach::FlipWatch`):
    /// the drawn start, the other units' presence, and the lane model's path to the leg with and without them.
    fn flip_note(&mut self, leg: [u16; 2], sent: &str, here: Option<(u16, u16)>) {
        let now = self.now_ms();
        let drawn = self.movement.request_focus(now);
        let units = self.movement.units.presence_without(now, None);
        let paths = self.movement.planner.as_ref().zip(drawn).map(|(plan, d)| {
            let cell = [d[0].round().clamp(0., 65_535.) as u16, d[1].round().clamp(0., 65_535.) as u16];
            let path = |u: &[([u16; 2], bool)]| plan.server_object_walk(cell, leg, 0x1c09, 0x1c09, u, 2304, None, None).map(|(p, s)| (p.route, p.reached, p.points, s.map(|s| s.stand)));
            (cell, path(&units), path(&[]))
        });
        eprintln!(
            "move script: flip: the 0x03 of the far leg {leg:?} returned to an earlier send {} times (last {sent}); confirmed {here:?}, drawn {drawn:?}, {} unit presences {units:?}; lane model from the drawn cell (cell, with the units, without): {paths:?}",
            crate::gate_approach::FLIP_RETURNS,
            units.len()
        );
    }

    /// One tick of the cast script through the window's own select and cast actions. False after
    /// it sent Leave (the session ends, the window closes).
    /// sorc-skills2 (CL1.skill-53): the confirmed living hostile monsters as the host's Chain Lightning targets
    /// (`crate::chain_targets`); presentation only, the server owns the hits.
    #[cfg(feature = "world")]
    fn publish_chain_targets(&self) {
        let pets: std::collections::HashSet<u32> = self.world.pets.entries().iter().map(|p| p.pet).collect();
        let facts = self.world.monsters.units().map(|u| crate::chain_targets::ChainFacts {
            server_id: u.id.0,
            spawn: u.spawn,
            alive: u.alive(),
            size_x: u.class.size_x,
            pet: pets.contains(&u.id.0),
            owned: u.stored_owner.is_some(),
            npc: u.class.entity_folder == Some(d2r_assets::monster_catalog::EntityFolder::Npc),
        });
        d2r_render::map_particles::castapi::units::set_connected_targets(Some(crate::chain_targets::targets(facts)));
    }

    fn script(&mut self) -> io::Result<bool> {
        // A hero step of an offline stage run, as the window's own action.
        if let Some(step) = crate::offline_stage::take_hero_step() {
            return self.stage_hero(step);
        }
        let Some(feed) = self.cast_feed.clone() else { return Ok(true) };
        let now = self.now_ms();
        // Settled state ends go to the world host (`crate::state_fx`).
        for end in self.states.as_mut().map(|w| w.settle(now)).unwrap_or_default() {
            eprintln!("{}", end.line);
            for skill in end.skills {
                feed.push_state_end(u32::from(skill));
            }
        }
        #[cfg(feature = "world")]
        feed.settle_druid(now);
        let position = self.world.position.map(|p| (p.x, p.y));
        // The hunt step's nearest living monster other than the player's hydras and hirelings (monstats `act1hire` ..
        // `act5hire`) and town NPCs (installed HD entities under `character/npc`).
        let hostile = position.and_then(|(x, y)| {
            self.world
                .monsters
                .units()
                .filter(|u| u.alive() && !u.class.id.as_deref().is_some_and(|id| id.starts_with("hydra") || id.ends_with("hire")))
                // Nor the player's Assassin traps, Blade Sentinel, Amazon Decoy / Valkyrie, or Necromancer summons / bone walls / revived pets.
                .filter(|u| !crate::trap::trap(u.class.id.as_deref()) && !u.class.id.as_deref().is_some_and(|id| {
                    id.eq_ignore_ascii_case("bladecreeper")
                        || id.eq_ignore_ascii_case("dopplezon")
                        || id.eq_ignore_ascii_case("valkyrie")
                        || id.eq_ignore_ascii_case("necroskeleton")
                        || id.eq_ignore_ascii_case("necromage")
                        || id.eq_ignore_ascii_case("claygolem")
                        || id.eq_ignore_ascii_case("bloodgolem")
                        || id.eq_ignore_ascii_case("irongolem")
                        || id.eq_ignore_ascii_case("firegolem")
                        || id.eq_ignore_ascii_case("bonewall")
                        || id.eq_ignore_ascii_case("boneprison")
                }) && u.color_shift != Some(73))
                .filter(|u| u.class.entity_folder != Some(d2r_assets::monster_catalog::EntityFolder::Npc))
                .map(|u| ((u.position.x, u.position.y), u.id.0))
                .min_by_key(|&((mx, my), _)| (i32::from(mx) - i32::from(x)).abs().max((i32::from(my) - i32::from(y)).abs()))
        });
        let hostile_id = hostile.map(|h| h.1);
        let hostile = hostile.map(|h| h.0);
        // The nearest real monster corpse (a death the world confirmed; excluding summons whose corpses are
        // hidden/non-corpseable such as golems, skeletons, bone walls, decoy, and valkyrie) for the `c` press entries.
        let corpse_id = position.and_then(|(x, y)| {
            self.world
                .monsters
                .units()
                .filter(|u| !u.alive() && u.death_revision().is_some() && u.corpse_presentation.allows_selection())
                .filter(|u| !crate::trap::trap(u.class.id.as_deref()) && !u.class.id.as_deref().is_some_and(|id| {
                    id.eq_ignore_ascii_case("claygolem")
                        || id.eq_ignore_ascii_case("bloodgolem")
                        || id.eq_ignore_ascii_case("irongolem")
                        || id.eq_ignore_ascii_case("firegolem")
                        || id.eq_ignore_ascii_case("necroskeleton")
                        || id.eq_ignore_ascii_case("necromage")
                        || id.eq_ignore_ascii_case("bonewall")
                        || id.eq_ignore_ascii_case("boneprison")
                        || id.eq_ignore_ascii_case("dopplezon")
                        || id.eq_ignore_ascii_case("valkyrie")
                        || id.eq_ignore_ascii_case("bladecreeper")
                }))
                .min_by_key(|u| (i32::from(u.position.x) - i32::from(x)).abs().max((i32::from(u.position.y) - i32::from(y)).abs()))
                .map(|u| u.id.0)
        });
        // The nearest ground item for `i` entries (Iron Golem 90 `TargetItem = 1`), preferring weapon/armor
        // equipment over misc/gold drops.
        let ground_item_id = position.and_then(|(x, y)| {
            self.world
                .items
                .items()
                .filter_map(|it| match it.place {
                    crate::live_items::Place::Ground { x: ix, y: iy } if it.holder == crate::live_items::Holder::World => {
                        let code = it.code.as_ref().map(|c| c.as_str()).unwrap_or("");
                        let rank = if code == "gld" {
                            2u8
                        } else if self.world.items.entry(it).is_some_and(|e| {
                            matches!(e.table, d2r_assets::item_catalog::ItemTable::Weapons | d2r_assets::item_catalog::ItemTable::Armor)
                        }) {
                            0u8
                        } else {
                            1u8
                        };
                        let dist = (i32::from(ix) - i32::from(x)).abs().max((i32::from(iy) - i32::from(y)).abs());
                        Some((rank, dist, it.id))
                    }
                    _ => None,
                })
                .min_by_key(|&(rank, dist, _)| (rank, dist))
                .map(|(_, _, id)| id)
        });
        // Walk-out mode (`cast_script::WALKOUT_ENV`): no monster before the player is out of the town; the room
        // to walk to until then (clientsorc test driver).
        let walkout = self.script.as_ref().and_then(|s| s.walkout());
        #[cfg(feature = "world")]
        let rooms: Vec<(u8, u16, u16)> = walkout.map_or_else(Vec::new, |_| self.world.revealed_world_rooms().iter().map(|r| (r.level, r.tile_x, r.tile_y)).collect());
        #[cfg(not(feature = "world"))]
        let rooms: Vec<(u8, u16, u16)> = Vec::new();
        // The installed generator's Camp/Moor plan for the act seed (as the world host resolves mixed reveals); the
        // revealed rooms only until it is resolved.
        #[cfg(d2r_world_host)]
        let plan_facts = match (walkout, position, self.pointer.identity()) {
            (Some(level), Some(here), Some(id)) if id.act == 0 => {
                let difficulty = usize::from(self.session.flags.difficulty);
                self.script.as_mut().and_then(|s| crate::cast_script::plan_walk_facts(s.walk_plan(id.seed, difficulty, act1_walk_plan), here, level))
            }
            _ => None,
        };
        #[cfg(not(d2r_world_host))]
        let plan_facts = None;
        let (exit, out) = match (walkout, position) {
            (Some(level), Some(here)) => plan_facts.unwrap_or_else(|| crate::cast_script::walk_facts(&rooms, here, level)),
            _ => (None, true),
        };
        // Use the server level at a boundary even when the map rectangle starts a tile later.
        let out = out || walkout.is_some_and(|level| self.world.current_level() == Some(level));
        // Follow the planned route around camp obstacles. Aim at the room until the route is available.
        let exit = match (walkout, exit, position) {
            (Some(_), Some(e), Some(here)) => Some(crate::cast_script::follow_route(&feed, here, e)),
            _ => exit,
        };
        let hostile = hostile.filter(|_| out);
        let hostile_id = hostile_id.filter(|_| out);
        let facts = crate::cast_script::Facts {
            position,
            menu: self.world.waypoints.open().map(|m| m.object),
            level: self.world.current_level(),
            hostile,
            hostile_id,
            exit,
            corpse_id,
            rooms: crate::cast_script::room_levels(self.world.area.revealed_rooms().map(|r| r.level)), // loadperf (test driver)
            ground_item_id,
            right_skill: self.world.hud.right_skill,
            left_skill: self.world.hud.left_skill, // sorc-skills2: `l` entries
            // The cast script holds its casts while the skill effects are being prepared.
            #[cfg(feature = "world")]
            effects: d2r_render::map_particles::castbg::preparing(),
            #[cfg(not(feature = "world"))]
            effects: None,
        };
        // The held-LMB circle run (`crate::move_circle`), through the window's own Move action.
        if self.circle.is_some() {
            let (focus, moving) = (self.movement.predicted(now), self.movement.moving());
            match self.circle.as_mut().and_then(|c| c.tick(now, &feed, focus, position, moving)) {
                Some(crate::move_circle::Circle::Hold { target, run }) => {
                    eprintln!("move circle: hold [{}, {}] run {run} drawn {focus:?}", target.x, target.y);
                    return self.on_action(Action::Move { target, run });
                }
                Some(crate::move_circle::Circle::Leave) => {
                    self.session.send(Command::Leave)?;
                    return Ok(false);
                }
                None => return Ok(true),
            }
        }
        // The run-key run (`crate::move_script`), through the window's own actions.
        let in_town = if self.movement_script.as_ref().is_some_and(|m| m.hero_out) {
            Some(crate::casts::hero_in_town(&self.world)) // drharro test driver (`camp`)
        } else {
            self.world.in_town()
        };
        if let Some((name, step)) = self.movement_script.as_mut().and_then(|m| {
            m.observe_imp(now, self.movement.life, &self.world.monsters);
            m.tick(now, &feed, position, in_town)
        }) {
            return self.move_step(name, step, position, &feed);
        }
        // The gold drop run (`crate::gold_script`).
        if let Some(step) = self.gold.as_mut().and_then(|g| g.tick(now, &feed, position)) {
            return match step {
                crate::gold_script::Gold::Drop(amount) => {
                    eprintln!("gold script: drop {amount} at {position:?}");
                    self.on_action(Action::DropGold { amount })
                }
                crate::gold_script::Gold::Run(x, y) => {
                    self.session.send(Command::Run(d2_gs::d2gs::Position { x, y }))?;
                    Ok(true)
                }
                crate::gold_script::Gold::Leave => {
                    self.session.send(Command::Leave)?;
                    Ok(false)
                }
                crate::gold_script::Gold::Return(x, y) => {
                    // The run back over the dropped piles; Auto-Gold picks them as the hero walks over.
                    eprintln!("gold script: return over the piles to ({x}, {y}) from {position:?}, auto-gold picks player gold");
                    crate::ground_pick::PICK_PLAYER_GOLD.store(true, std::sync::atomic::Ordering::Relaxed);
                    self.session.send(Command::Run(d2_gs::d2gs::Position { x, y }))?;
                    Ok(true)
                }
            };
        }
        // The monsters near the hero every N ms after the first cast, so a
        // server-driven flee (terror) shows as rising distances in the log. D2R_CLIENT_CAST_SCRIPT_MONSTERS_MS.
        if let (Some(every), Some((x, y))) = (crate::cast_script::monster_trace_ms(), position) {
            static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let last = LAST.load(std::sync::atomic::Ordering::Relaxed);
            if self.script.as_ref().is_some_and(|s| s.cast_seen()) && now >= last + every {
                LAST.store(now, std::sync::atomic::Ordering::Relaxed);
                let mut near: Vec<_> = self
                    .world
                    .monsters
                    .units()
                    .map(|u| {
                        let d = (i32::from(u.position.x) - i32::from(x)).abs().max((i32::from(u.position.y) - i32::from(y)).abs());
                        (d, u.id.0, u.mode, u.position.x, u.position.y)
                    })
                    .filter(|m| m.0 <= 40)
                    .collect();
                near.sort();
                near.truncate(8);
                eprintln!("cast script: monsters at {now} ms from ({x}, {y}) (subtiles, id, mode, x, y): {near:?}");
            }
        }
        // After the first cast, the scripted hover rests on the live waypoint
        // nearest the hero (the arrival waypoint); `object_labels::note_scripted` logs whether its title is drawn.
        // D2R_CLIENT_CAST_SCRIPT_HOVER_WP=1 (test driver, off unless set).
        if let Some((x, y)) = position.filter(|_| crate::cast_script::hover_wp_on() && self.script.as_ref().is_some_and(|s| s.started())) {
            let near = self.pointer.stash().live_waypoints().into_iter()
                .map(|(key, at, _, _)| ((at[0] - f32::from(x)).abs().max((at[1] - f32::from(y)).abs()), key))
                .filter(|(d, _)| *d <= 40.)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, key)| key);
            if self.pointer.object_input.script() != near {
                eprintln!("cast script: hover waypoint {near:?} at {now} ms");
                self.pointer.object_input.set_script(near);
            }
        }
        // The same scripted hover on the nearest live portal.
        if let Some((x, y)) = position.filter(|_| crate::cast_script::hover_tp_on() && self.script.as_ref().is_some_and(|s| s.started())) {
            let near = self.pointer.portals_mut().live_portals().into_iter()
                .map(|(key, at)| ((at[0] - f32::from(x)).abs().max((at[1] - f32::from(y)).abs()), key))
                .filter(|(d, _)| *d <= 40.)
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, key)| key);
            if near.is_some() && self.pointer.object_input.script() != near {
                eprintln!("cast script: hover portal {near:?} at {now} ms");
                self.pointer.object_input.set_script(near);
            }
        }
        let Some(step) = self.script.as_mut().map(|script| script.tick(now, &feed, facts)) else { return Ok(true) };
        match step {
            None => Ok(true),
            Some(crate::cast_script::Script::Select(skill)) => {
                eprintln!("cast script: select right skill {skill}");
                // The window's own select: the current weapon set and hero assignment (the guard rechecks both).
                let weapon_set = self.ui.weapon_set().map(panel_set).unwrap_or(presentation::WeaponSet::One);
                let owner = self.world.hud.skill_owner;
                self.on_action(Action::SelectSkill { side: presentation::SkillSide::Right, skill, source: None, weapon_set, owner })
            }
            Some(crate::cast_script::Script::Cast(aim)) => {
                // Allow unattended verification of Enchant (52) cast on the player's owned merc.
                let aim = if self.world.hud.right_skill == Some(52)
                    && std::env::var("D2R_CAST_SCRIPT_ENCHANT_MERC").is_ok_and(|v| v.trim() == "1")
                {
                    let merc = self.world.monsters.units().find_map(|u| {
                        let assignment = self.world.pets.assignment(u.id.0)?;
                        let actor = crate::monster_view::ActorKey { id: u.id, spawn: u.spawn };
                        self.pointer.owned_pet_cast_position(&self.world, actor, assignment)
                            .map(|_| crate::casts::CastAim::Friendly(crate::casts::FriendlyAim::OwnedPet { actor, assignment }))
                    });
                    if let Some(m) = merc {
                        eprintln!("cast script: Enchant targeting owned merc {m:?}");
                        m
                    } else {
                        aim
                    }
                } else {
                    aim
                };
                eprintln!("cast script: cast right {:?} at {aim:?} (mana {:?})", self.world.hud.right_skill, self.world.hud.mana);
                // sorc-skills2 (CL1.skill-53): the target's chain-target facts and whether the host store has it.
                #[cfg(feature = "world")]
                if let crate::casts::CastAim::Unit { unit_type: 1, unit_id } = aim {
                    if let Some(u) = self.world.monsters.get(d2_gs::monsters::ServerUnitId(unit_id)) {
                        let pet = self.world.pets.entries().iter().any(|p| p.pet == unit_id);
                        let key = crate::chain_targets::key(u.spawn, unit_id);
                        let staged = key.and_then(|k| d2r_render::map_external_units::with_external_units(|s| s.get(k).map(|e| (e.mode, e.pos))));
                        let stored: Vec<u64> = d2r_render::map_external_units::with_external_units(|s| s.iter().map(|(k, _)| k).filter(|k| *k as u32 == unit_id).collect());
                        eprintln!("cast script: chain facts of unit {unit_id}: spawn {} alive {} pet {pet} owned {:?} npc folder {:?} size_x {:?}; key {key:?} staged {staged:?}; host store keys with this id {stored:?}; published {:?}", u.spawn, u.alive(), u.stored_owner, u.class.entity_folder, u.class.size_x, d2r_render::map_particles::castapi::units::published().into_iter().find(|p| key == Some(p.0)));
                    }
                }
                if let Some((x, y)) = position {
                    let mut near: Vec<_> = self
                        .world
                        .monsters
                        .units()
                        .map(|u| {
                            let d = (i32::from(u.position.x) - i32::from(x)).abs().max((i32::from(u.position.y) - i32::from(y)).abs());
                            (d, u.id.0, u.class.id.clone(), u.mode, u.position.x, u.position.y)
                        })
                        .collect();
                    near.sort();
                    near.truncate(4);
                    eprintln!("cast script: nearest monsters (subtiles, id, monstats, mode, x, y): {near:?}");
                }
                self.on_action(Action::Cast { hand: d2_gs::skill_casts::CastHand::Right, aim, stand: false })
            }
            // sorc-skills2 (CL1.skill-45): the left-hand select and cast, the window's own actions.
            Some(crate::cast_script::Script::SelectLeft(skill)) => {
                eprintln!("cast script: select left skill {skill}");
                let weapon_set = self.ui.weapon_set().map(panel_set).unwrap_or(presentation::WeaponSet::One);
                let owner = self.world.hud.skill_owner;
                self.on_action(Action::SelectSkill { side: presentation::SkillSide::Left, skill, source: None, weapon_set, owner })
            }
            Some(crate::cast_script::Script::CastLeft(aim)) => {
                eprintln!("cast script: cast left {:?} at {aim:?} (mana {:?})", self.world.hud.left_skill, self.world.hud.mana);
                self.on_action(Action::Cast { hand: d2_gs::skill_casts::CastHand::Left, aim, stand: false })
            }
            Some(crate::cast_script::Script::Hold(aim)) => {
                // The window's held frame: observe the real host cast-clip busy state (same as mouse hold in window.rs).
                #[cfg(feature = "world")]
                let busy = d2r_render::world_frame::player_busy_hint();
                #[cfg(not(feature = "world"))]
                let busy = false;
                self.on_action(Action::CastHeld(crate::casts::HeldStep::Hold { hand: d2_gs::skill_casts::CastHand::Right, aim: Some(aim), stand: false, busy }))
            }
            Some(crate::cast_script::Script::Press { unit, point }) => {
                // The window's right press (`Action::PointerCast`), with the corpse's current death as the
                // press-time capture, so the guard, the corpse approach and the no-target rule all run.
                let target = unit.and_then(|id| self.world.monsters.units().find(|u| u.id.0 == id)).map(|u| {
                    (crate::monster_view::ActorKey { id: u.id, spawn: u.spawn }, u.death_revision())
                });
                let ground = match point {
                    crate::casts::CastAim::Point { x, y } => Some(d2_gs::d2gs::Position { x, y }),
                    _ => None,
                };
                let right = crate::casts::CastPress { right: true, free: true, ..Default::default() };
                let skill = self.world.hud.right_skill;
                let Some(press) = crate::casts::PointerCast::press(right, target.map(|t| t.0), ground, skill, self.pointer.identity(), None) else {
                    eprintln!("cast script: press made no press (target {target:?}, ground {ground:?})");
                    return Ok(true);
                };
                let press = press.with_death_revision(target.and_then(|t| t.1));
                eprintln!("cast script: press right {skill:?} target {target:?} ground {ground:?}");
                self.on_action(Action::PointerCast(press))
            }
            Some(crate::cast_script::Script::Release) => {
                self.on_action(Action::CastHeld(crate::casts::HeldStep::Release { hand: d2_gs::skill_casts::CastHand::Right }))
            }
            Some(crate::cast_script::Script::Run(x, y)) => {
                eprintln!("cast script: run to [{x}, {y}] (at {:?})", facts.position);
                // Track the scripted run as a click to avoid sending a stale 0x5F on the next verify.
                self.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run: true })
            }
            Some(crate::cast_script::Script::RunToObject(guid)) => {
                eprintln!("cast script: run to object {guid} (at {:?})", facts.position);
                self.on_action(Action::MoveToUnit { unit_type: 2, unit_id: guid, run: true })
            }
            Some(crate::cast_script::Script::Operate(guid)) => {
                // The window's own press (`Action::OperateStash` waypoint arm): the server's 0x63 opens the menu only
                // for a press `WaypointPress` recorded.
                let Some(object) = self.pointer.stash().waypoint_key(guid) else {
                    eprintln!("cast script: waypoint {guid} is not a live waypoint of the binding");
                    return Ok(true);
                };
                eprintln!("cast script: operate waypoint {guid}");
                self.on_action(Action::OperateStash { object })
            }
            Some(crate::cast_script::Script::Travel { object, level }) => {
                eprintln!("cast script: waypoint travel to level {level}");
                // The window's own travel: the published menu's open count and revision (the guard checks them).
                let Some(view) = self.waypoint_views.publish(&self.world.waypoints, crate::casts::waypoint_level(&self.world)).filter(|v| v.object == object) else {
                    eprintln!("cast script: no published waypoint menu for object {object}");
                    return Ok(true);
                };
                self.on_action(Action::WaypointTravel { object, opened: view.opened, revision: view.revision, level })
            }
            Some(crate::cast_script::Script::Leave) => {
                self.session.send(Command::Leave)?;
                Ok(false)
            }
        }
    }

    /// A hero cast is the window's right-hand cast of the confirmed right skill (the
    /// guard, the send and the local presentation, as a mouse press); a walk is the movement lane's request.
    fn stage_hero(&mut self, step: crate::offline_stage::HeroStep) -> io::Result<bool> {
        use crate::offline_stage::{HeroAim, HeroStep};
        match step {
            HeroStep::Cast { skill, aim } => {
                let aim = match aim {
                    HeroAim::Point([x, y]) => crate::casts::CastAim::Point { x, y },
                    HeroAim::Unit { unit_type, id } => crate::casts::CastAim::Unit { unit_type, unit_id: id },
                };
                eprintln!("STAGE hero: cast {skill} at {aim:?} (right hand {:?}, position {:?})", self.world.hud.right_skill, self.world.position);
                if self.world.hud.right_skill != Some(skill) {
                    eprintln!("STAGE hero: the right hand is not confirmed on {skill}; the guard decides");
                }
                self.on_action(Action::Cast { hand: d2_gs::skill_casts::CastHand::Right, aim, stand: false })
            }
            HeroStep::Move { to: [x, y], run } => {
                eprintln!("STAGE hero: {} to [{x}, {y}] (position {:?})", if run { "run" } else { "walk" }, self.world.position);
                self.on_action(Action::Move { target: d2_gs::d2gs::Position { x, y }, run })
            }
            HeroStep::Hover(unit) => {
                // The scripted hovers of the shrine and dungeon drivers: a portal-layer object (portal, shrine, well,
                // Cairn Stone, quest object) sets both hover slots; a door or container is keyed by the door layer
                // and sets only the pointer's slot.
                let portal = unit.and_then(|(t, id)| self.pointer.portals_mut().script_key(t, id));
                let door = match (portal, unit) {
                    (None, Some((2, id))) => self.pointer.doors_mut().key_of(id),
                    _ => None,
                };
                // The pick layer's region for the key (`frame()`): its label text, or why the window can draw none.
                let region = unit.and_then(|(_, id)| {
                    let f = self.pointer.portals_mut().frame();
                    f.regions.iter().find(|r| r.key.guid == id).map(|r| format!("region label {:?}", r.label))
                });
                eprintln!(
                    "STAGE hover {unit:?}: portal key {portal:?}, door key {door:?}, {}",
                    region.as_deref().unwrap_or("no region (not selectable in this mode)")
                );
                crate::portal_pick::set_script_hover(portal);
                self.pointer.object_input.set_script(portal.or(door));
                Ok(true)
            }
        }
    }

    fn revive_owner(&self) -> Option<crate::wire::npc_rows::revive_service::ReviveOwner> {
        Some(crate::wire::npc_rows::revive_service::ReviveOwner {
            actor: self.npc_binding.confirmed_key(&self.world, &self.npc_menu)?,
            opened: self.npc_menu.opens(),
            player: self.world.player_id?,
        })
    }

    fn revive_quote(&self) -> Option<d2_gs::hirelings::HirelingDeath> {
        let owner = self.revive_owner()?;
        let menu = self.npc_menu.open()?;
        self.npc_revive.allows(owner).then_some(())?;
        crate::wire::npc_rows::revive_quote(self.world.pets.last_death(), menu.class, self.session.flags.expansion)
    }

    fn revive_ticket(
        &self,
        owner: crate::wire::npc_rows::revive_service::ReviveOwner,
        quote: d2_gs::hirelings::HirelingDeath,
    ) -> Option<crate::wire::npc_rows::revive_request::ReviveTicket> {
        self.revive_requests.ticket(owner, self.world.player_id.zip(self.world.hud.skill_owner), &self.world.pets, quote)
    }

    fn request_npc_revive(&mut self, ticket: crate::wire::npc_rows::revive_request::ReviveTicket, now: u64) -> io::Result<()> {
        use d2_gs::d2gs_messages::{ClientMessage, c2s};

        let (Some(owner), Some(quote)) = (self.revive_owner(), self.revive_quote()) else { return Ok(()) };
        if self.revive_ticket(owner, quote) != Some(ticket) || self.npc_revive.waiting(owner)
            || self.wire.npc_rows.hide || self.npc_menu.talk_open().is_some()
            || self.merchant.is_open() || self.trade.pending().is_some()
            || self.wire.hire.open.is_some() || self.wire.hire.waiting.is_some() || self.wire.hire.confirming.is_some()
        {
            return Ok(());
        }

        let request = c2s::ResurrectMerc { npc_id: owner.actor.id.0 };
        if self.session.send_resurrect_merc(request.clone())? {
            self.revive_requests.mark_sent(ticket);
            self.npc_revive.sent(owner, quote, now);
            self.trade.note_npc_service_write(&ClientMessage::ResurrectMerc(request));
        } else {
            eprintln!("npc menu: Resurrect at {} wrote no bytes", owner.actor.id.0);
        }
        Ok(())
    }

    fn finish_revive_observe(&mut self, now: u64) {
        if let Some(code) = self.npc_revive.take_refused() {
            eprintln!("npc menu: Resurrect refused with 0x2A result {code}");
            self.revive_requests.rearm();
            let key = crate::wire::npc_rows::revive_service::ReviveService::refusal_message_key(code);
            if let Some(text) = crate::wire::strings::ClassicStrings::installed().key(key) {
                self.wire.log.push_local_notice(text, 1, now);
                self.wire.bump_for_notice();
            }
        }
        if self.npc_revive.take_timed_out() {
            eprintln!("npc menu: Resurrect wait timed out; rearming row");
            self.revive_requests.rearm();
        }
    }

    fn stop_npc_greeting(&mut self) {
        if let Some(voice) = self.npc_greeting.take().and_then(|cue| cue.voice) {
            self.sounds.stop_voice(voice);
        }
    }

    /// S2C 0x2C event 0x12 starts the NPC's mode 1 greeting on the local player. The
    /// server repeats the event while the player stays next to the NPC. Options -> NPC Speech `TextOnly` is silent;
    /// an open NPC window's own greeting is not interrupted (HOST POLICY).
    fn npc_approach_greeting(&mut self, npc: u32) {
        let Some(class) = self.world.monsters.get(d2_gs::monsters::ServerUnitId(npc))
            .filter(|u| u.alive())
            .map(|u| u.class.class.0)
        else {
            eprintln!("clientwire: approach greeting for unknown or dead npc {npc}: silent");
            return;
        };
        let Some(row) = crate::wire::greeting::approach_greeting_row(class) else {
            eprintln!("clientwire: approach greeting npc {npc} class {class}: no greeting row, silent");
            return;
        };
        if !crate::item_sounds::npc_talk::npc_speech_audio() || self.npc_greeting.as_ref().is_some_and(|c| c.voice.is_some()) {
            return;
        }
        let Some(player) = self.world.position else { return };
        let at = [f32::from(player.x), f32::from(player.y)];
        eprintln!("clientwire: approach greeting npc {npc} class {class} row {row}");
        self.sounds.play_at(row, at, at);
    }

    fn follow_npc_greeting(&mut self, event: Option<&WorldEvent>) {
        let Some(cue) = self.npc_greeting.as_mut() else { return };
        let actor = self.npc_binding.confirmed_key(&self.world, &self.npc_menu);
        if !cue.is_current(actor, self.npc_menu.opens())
            || matches!(event, Some(WorldEvent::InteractionStopped { unit_type: d2_gs::npc_menu::UNIT_MONSTER, .. }))
        {
            self.stop_npc_greeting();
            return;
        }
        let Some(WorldEvent::QuestInfo(info)) = event else { return };
        let Some(menu) = self.npc_menu.open().filter(|_| cue.confirm(info)) else { return };
        let cursor_item = self.world.items.cursor().is_some();
        let has_type0 = menu.info.rows().iter().any(|&(k, _)| k == 0);
        let greeting = self.wire.window_greeting(menu, cursor_item);
        // Play installed Acts I–V NPC greetings (normal + return),
        // respect Options -> NPC Speech (`TextOnly` stays silent), and stop any active Talk voice cleanly.
        if !crate::item_sounds::npc_talk::npc_speech_audio() {
            return;
        }
        // The classic choice among the greeting, inactive and time-of-day rows (`Wire::greeting_row`).
        let sounds = &self.sounds;
        let single = |r: &str| sounds.single_row(r);
        let row = match greeting {
            Some(g) => self.wire.greeting_row(g.class, g.mode, single),
            None if !cursor_item && !has_type0 => self.wire.greeting_row(menu.class, 0, single)
                .or_else(|| crate::wire::greeting::click_greeting_row(menu.class)),
            None => None,
        };
        if let (Some(row), Some(player)) = (row, self.world.position) {
            self.sounds.npc_talk_stop_any();
            // Classic starts the voice on the local player. The installed row supplies the audio properties.
            let at = [f32::from(player.x), f32::from(player.y)];
            cue.voice = self.sounds.play_loop_at(row, at, at).map(|(voice, _, _)| voice);
        }
    }

    fn on_event(&mut self, event: &WorldEvent) -> io::Result<()> {
        let previous_position = self.world.position;
        let previous_skill_owner = self.world.hud.skill_owner;
        // Snapshot Teleportation Unique Boss (`uMod 26`) 0x15 warp / `MonTeleport` (185) BEFORE world.apply overwrites position.
        let monster_teleport = monster_sounds::MonsterSounds::detect_monster_teleport(&self.world.monsters, event);
        // ancients-party 1211 HOOK: another party member's close awakened the Ancients (statue mode 3/4, an Ancient's
        // 0xAC): the shown altar offer ends without a 0x31. altar-display 1211 HOOK: another player's altar operation
        // (altar mode 0 -> 1) opens the display-only altar text, which the awakening ends too
        // (`object_scroll::follow_altar_party`).
        crate::presentation::object_scroll::follow_altar_party(
            &mut self.altar_awakening,
            &mut self.altar_display,
            event,
            &mut self.world.quest_texts,
        );
        let waypoint_opened = match event {
            WorldEvent::WaypointMenu(menu) => {
                match self.waypoint_press.on_menu_and_promote(
                    menu, self.pointer.stash_binding_mut(), &mut self.world.waypoints,
                ) {
                    Ok(opened) => {
                        if self.script.is_some() {
                            eprintln!("cast script: 0x63 menu on object {} (opened {opened})", menu.object);
                        }
                        opened
                    }
                    Err(why) => {
                        eprintln!("waypoints: menu on object {} refused: {why:?}", menu.object);
                        false
                    }
                }
            }
            WorldEvent::NpcInfo(info) => {
                // ui (ZIP 47d bug A): the 0x27 rows (menu kind, string id) for the completed-quests check.
                eprintln!("npc info 0x27 ui: unit type {} guid {} rows {:?}", info.unit_type, info.guid, info.rows());
                let held = self.held();
                eprintln!("npc menu: 0x27 for unit type {} id {} ({} messages)", info.unit_type, info.guid, info.count);
                if self.npc_binding.on_info(&mut self.npc_press, &mut self.world, &self.npc_menu, info, held) {
                    if self.flush_npc_init()? {
                        self.complete_gamble_refresh(info.guid);
                    }
                }
                false
            }
            _ => {
                self.world.apply(event);
                false
            }
        };
        #[cfg(feature = "world")]
        if let Some(action) = self.sentries.after_reduce(&self.world, event) {
            self.pointer.offer_sentry(&action);
        }
        // The local 0x16 entry and 0x0D stop also confirm the position; the lane follows every
        // confirmation, the death, the pong and 0xB0 (`movement` module note).
        if let Some(p) = movement::local_position(event, self.world.player_id) {
            self.world.position = Some(p);
        }
        self.revive_requests.observe(self.world.player_id.zip(self.world.hud.skill_owner), &self.world.pets, event);
        let now = self.now_ms();
        if let WorldEvent::PlayerAssigned { id, name, .. } = event
            && Some(*id) == self.world.player_id
            && name.split(|&b| b == 0).next().unwrap_or_default().eq_ignore_ascii_case(self.world.character().as_bytes())
        {
            if movement::move_trace_on() {
                eprintln!("move: server-event ms={now} kind=local-player-assigned player={id} retiring_assignment={} previous_leg={:?}",
                    self.movement.ground.assignment, self.movement.ground.accepted.map(|offer| offer.leg));
            }
            self.movement.ground.retire_assignment();
        }
        let was_alive = self.movement.life == movement::LifeState::Alive;
        let remote_was_alive = match event {
            WorldEvent::Cast(
                d2_gs::skill_casts::CastPacket::PlayerHit { unit_type: 0, unit_id, .. }
                | d2_gs::skill_casts::CastPacket::UnitHit { unit_type: 0, unit_id, .. },
            ) if Some(*unit_id) != self.world.player_id =>
            {
                self.movement.players.units.get(unit_id).is_some_and(|u| u.life == movement::others::OtherLife::Alive)
            }
            _ => true,
        };
        let spin_scope = self.bind_whirlwind_event(event);
        let spin_point = self.whirlwind_point(spin_scope, event);
        if let WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::QueueSkillStop(stop)) = event
            && stop.unit_type == 0
            && Some(stop.unit_id) != self.world.player_id
            && self.casts.is_whirlwind(stop.skill)
        {
            self.remote_whirlwind.on_stop(&mut self.sounds, stop.unit_id);
        }
        let life_before = self.movement.life;
        self.movement.observe_with_spin(event, self.world.position, self.world.player_id, now, spin_point);
        if retires_local_actions(event, &self.world, previous_skill_owner, life_before, self.movement.life) {
            self.sounds.retire_local_actions();
        }
        trace_combat_input(event, self.world.player_id, now);
        self.world.monsters.trace_firebolt_contact(event, |s| self.world.resistance.send_width(s), now);
        impact_sounds::observe(&mut self.sounds, &self.world.monsters, self.world.position, event); // Monster impact sounds
        // The server's monster taunt (0x2C event 16) also prints its boss-dialog subtitle in the game chat.
        let taunt_chat = taunt_chat::on()
            && matches!(event, WorldEvent::UnitSound { unit_type: 1, event: monster_sounds::UNIT_EVENT_TAUNT, .. });
        if taunt_chat {
            let _ = taunt_chat::take_started();
        }
        self.monster_sounds.observe(&mut self.sounds, &self.world.monsters, self.world.position, now, event); // Monster death/hit/skill/ranged/boss voices & enchant bursts
        if taunt_chat
            && let WorldEvent::UnitSound { id, .. } = event
            && let Some(key) = taunt_chat::take_started()
        {
            let unit = self.world.monsters.get(d2_gs::monsters::ServerUnitId(*id));
            let speaker = unit.and_then(|u| match &u.instance {
                crate::monsters::MonsterInstance::Special { superunique: Some(su), .. } => su.name.clone(),
                _ => None,
            }.or_else(|| u.class.name.clone()));
            match speaker.as_deref().and_then(|name| taunt_chat::line(name, &key)) {
                Some(line) => {
                    eprintln!("andy taunt chat unit {id}: {line} ({key}) at {now} ms");
                    self.wire.log.push_local_speech(line, crate::hero_speech::SPEECH_COLOR, now);
                    self.wire.bump_for_notice();
                }
                None => eprintln!("andy taunt chat unit {id}: no line for {key} (speaker {speaker:?})"),
            }
        }
        // Andariel's confirmed death mode launches the client-only andycontrol0 (camera shake at its
        // client frame 90 = 3600 ms, 7 s). The connected client never marked the world shown for camera, so the
        // shake's frame clock starts here too. D2R_ANDARIEL_DEATH=0 off.
        if andariel_death::on()
            && let Some((died_id, died_spawn)) = self.andariel_death.died(&self.world.monsters, event)
        {
            eprintln!("andy andariel death unit {} spawn {died_spawn} at {now} ms: andycontrol0 shake armed", died_id.0);
            self.andariel_death.start(&self.world.monsters, died_id, now);
            #[cfg(feature = "world")]
            {
                d2r_render::camera::shake::viewer::world_shown();
                d2r_render::andariel::death_shake([andariel_death::ANDARIEL]);
            }
        }
        // Act boss and quest boss death controls (Blood Raven, Duriel, Mephisto, Baal, Shenk, Izual).
        if matches!(event, WorldEvent::ActLoaded { .. }) {
            self.boss_deaths.stop_all_loops(&mut self.sounds);
        }
        if boss_deaths::on()
            && let Some((died_id, died_spawn, kind)) = self.boss_deaths.died(&self.world.monsters, event)
        {
            eprintln!("boss death {kind:?} unit {} spawn {died_spawn} at {now} ms", died_id.0);
            self.boss_deaths.start(&self.world.monsters, died_id, kind, now);
        }
        self.quest_setpieces.on_world_event(event, &self.world.monsters, &mut self.sounds, now);
        // A suicide minion's confirmed death starts its explosion (overlay 204 `suicide_death`;
        // with unique modifier 33 the 426 / 427 / 428 missiles at 0.44 s). D2R_SUICIDE_FX=0 off.
        if andariel_death::suicide_on()
            && let Some((died_id, died_spawn, mid, mod33)) = self.andariel_death.suicide_died(&self.world.monsters, event)
        {
            eprintln!("andy suicide death unit {} spawn {died_spawn} ({mid}, modifier 33 {mod33}) at {now} ms", died_id.0);
            #[cfg(feature = "world")]
            d2r_render::map_particles::castapi::suicide::push_death(d2r_render::map_particles::castapi::suicide::Death {
                monster: died_id.0,
                monstats: mid,
                mod33,
                difficulty: usize::from(self.session.flags.difficulty),
            });
        }
        if let Some((mid, spawn, pos)) = monster_teleport
            && self.monster_sounds.allow_teleport((d2_gs::monsters::ServerUnitId(mid), spawn), now)
        {
            match self.world.position {
                Some(listener) => self.sounds.play_at(
                    "sorceress_teleport",
                    [f32::from(pos.x), f32::from(pos.y)],
                    [f32::from(listener.x), f32::from(listener.y)],
                ),
                None => self.sounds.play_resolved("sorceress_teleport"),
            }
            #[cfg(feature = "world")]
            if let Some(attachment) = crate::wire::unit_overlay_visual::asset_attachment(
                crate::wire::unit_overlay_visual::OverlayRecipient::Monster { id: mid, spawn },
                d2r_render::world_frame::unit_overlay::TELEPORT_OVERLAY_ID,
            ) {
                self.pointer.queue_unit_overlay(crate::wire::unit_overlay_visual::OverlayCommand::Once(attachment));
            }
        }
        #[cfg(feature = "world")]
        if let Some((player, id)) = impact_sounds::struck_unit(event) {
            d2r_render::map_particles::defenders::struck(player, id);
        }
        let levelup_vfx = self.hero_combat.observe(&mut self.sounds, self.world.player_id, self.world.hud.class, was_alive, now, event);
        // Fallback for life transitions not already voiced by `hero_combat`
        // (e.g. `0x8E` corpse link without `0x0D`/`0x95`), deduplicated via `death_played` so death audio never plays twice.
        if life_before == movement::LifeState::Alive
            && matches!(self.movement.life, movement::LifeState::Dying | movement::LifeState::Dead)
            && !self.hero_combat.death_played()
            && std::env::var("D2R_DEATH_AUDIO").as_deref() != Ok("0")
        {
            self.hero_combat.mark_death_played();
            if let Some(row) = self.world.hud.class.and_then(|c| impact_sounds::hero_voice_row(c, impact_sounds::HeroVoice::Death)) {
                let _ = self.sounds.play_hero_voice(&row);
            }
        }
        let remote_levelup = self.hero_combat.observe_remote(
            &mut self.sounds,
            self.world.player_id,
            self.world.position,
            |id| {
                self.movement.players.units.get(&id).map(|u| {
                    (u.class, remote_was_alive, [f32::from(u.confirmed.x), f32::from(u.confirmed.y)])
                })
            },
            now,
            event,
        );
        // 3D positional cast, warcry & weapon swing/bow/throw audio for remote connected players (`OtherPlayer`),
        // plus local Amazon passive Dodge (13), Avoid (18), and Evade (29) server-triggered procs.
        match event {
            WorldEvent::Cast(d2_gs::skill_casts::CastPacket::OnUnit { queued: false, unit_type: 0, unit_id, skill, item_effect: 0, .. })
                if Some(*unit_id) != self.world.player_id =>
            {
                self.remote_cast_sound(*unit_id, u32::from(*skill));
            }
            WorldEvent::Cast(d2_gs::skill_casts::CastPacket::AtPoint { queued: false, unit_type: 0, unit_id, skill, item_effect: 0, .. })
                if Some(*unit_id) != self.world.player_id =>
            {
                self.remote_cast_sound(*unit_id, *skill);
            }
            WorldEvent::Cast(d2_gs::skill_casts::CastPacket::OnUnit { queued: false, unit_type: 0, unit_id, skill, item_effect: 0, .. })
                if Some(*unit_id) == self.world.player_id && matches!(*skill, 13 | 18 | 29)
                    && d2r_assets::skill_identity::retail(u32::from(*skill)) =>
            {
                crate::cast_sounds::play(&mut self.sounds, self.world.hud.class, u32::from(*skill), None, None);
            }
            WorldEvent::Cast(d2_gs::skill_casts::CastPacket::AtPoint { queued: false, unit_type: 0, unit_id, skill, item_effect: 0, .. })
                if Some(*unit_id) == self.world.player_id && matches!(*skill, 13 | 18 | 29)
                    && d2r_assets::skill_identity::retail(*skill) =>
            {
                crate::cast_sounds::play(&mut self.sounds, self.world.hud.class, *skill, None, None);
            }
            _ => {}
        }
        #[cfg(feature = "world")]
        if levelup_vfx
            && let Some(pid) = self.world.player_id
            && let Some(owner) = crate::wire::unit_overlay_visual::overlay_recipient((0, pid), &self.world, |_| None)
            && let Some(attachment) = crate::wire::unit_overlay_visual::asset_attachment(
                owner,
                d2r_render::world_frame::unit_overlay::HORADRIC_LIGHT_ID,
            )
        {
            self.pointer.queue_unit_overlay(crate::wire::unit_overlay_visual::OverlayCommand::Once(attachment));
        }
        #[cfg(feature = "world")]
        if let Some(remote_id) = remote_levelup
            && let Some(owner) = crate::wire::unit_overlay_visual::overlay_recipient(
                (0, remote_id),
                &self.world,
                |id| self.movement.players.units.get(&id).map(|p| p.generation),
            )
            && let Some(attachment) = crate::wire::unit_overlay_visual::asset_attachment(
                owner,
                d2r_render::world_frame::unit_overlay::HORADRIC_LIGHT_ID,
            )
        {
            self.pointer.queue_unit_overlay(crate::wire::unit_overlay_visual::OverlayCommand::Once(attachment));
        }
        #[cfg(feature = "world")]
        if let WorldEvent::UnitSound { unit_type: 1, id, event: 2 } = event
            && impact_sounds::levelup_fx_on()
            && let Some(owner) = crate::wire::unit_overlay_visual::overlay_recipient((1, *id), &self.world, |_| None)
            && let Some(attachment) = crate::wire::unit_overlay_visual::asset_attachment(
                owner,
                d2r_render::world_frame::unit_overlay::HORADRIC_LIGHT_ID,
            )
        {
            self.pointer.queue_unit_overlay(crate::wire::unit_overlay_visual::OverlayCommand::Once(attachment));
        }
        #[cfg(feature = "world")]
        if let WorldEvent::Cast(d2_gs::skill_casts::CastPacket::UnitHit { unit_type: 1, unit_id, .. }) = event
            && let Some(unit) = self.world.monsters.get(d2_gs::monsters::ServerUnitId(*unit_id))
            && (matches!(unit.rank(), Some(crate::monsters::MonsterRank::Unique | crate::monsters::MonsterRank::SuperUnique))
                || unit.class.id.as_deref().is_some_and(|id| id.to_ascii_lowercase().starts_with("scarab")))
        {
            d2r_render::world_host::client::enchant::unit_hit(*unit_id, unit.spawn);
        }
        // An other player's cast on a monster faces that monster's point.
        self.casts.set_effective_levels(crate::skill_ui_bonus::levels(&self.world).ranks);
        let monsters = &self.world.monsters;
        self.movement.players.resolve_cast_targets(&|kind, id| match kind {
            1 => monsters.get(d2_gs::monsters::ServerUnitId(id)).map(|m| [f32::from(m.position.x), f32::from(m.position.y)]),
            _ => None,
        });
        remote_move_targets::resolve(&mut self.movement.players, monsters, &self.world.items, now);
        if self.world.position != previous_position
            || matches!(event, WorldEvent::Room(_) | WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete)
        {
            self.npc_press.observe_level(crate::npc_pick::interaction_level(&self.world));
        }
        let retired_npc = self.npc_binding.revalidate(&mut self.world, &mut self.npc_menu);
        if matches!(event, WorldEvent::ActLoaded { .. } | WorldEvent::UnloadComplete) {
            self.teleport_lock_until = 0;
            self.cast_lock_until = 0;
            self.skill_delay_until = 0;
            self.server_skill_delay_seen = false;
            #[cfg(feature = "world")]
            d2r_render::map_environment::set_cloak_of_shadows(false);
            #[cfg(feature = "world")]
            d2r_render::map_particles::outcomes::reset_area();
        }
        self.sync_skill_delay_state();
        if matches!(event, WorldEvent::ActLoaded { .. }) {
            #[cfg(feature = "world")]
            crate::loadscreen::act_travel_answered(); // The server's part of the wait
            self.gamble_refresh = None;
            self.npc_binding = Default::default();
            self.npc_menu.reset_act();
            self.merchant.close();
            self.vendor_trade_owner = None;
            self.sounds.npc_talk_reset_act();
        } else if let Some(npc) = retired_npc {
            self.retire_npc_services(npc);
        }
        self.follow_npc_greeting(Some(event));
        self.sounds.follow_npc_service(&self.world);
        self.wire.observe_hire_menu(&self.world, &self.npc_menu);
        charged_skills::on_item_event(&mut self.world, event);
        // The class for the world host's player avatar; a 0x5A refusal of a sent cast.
        if let Some(feed) = &self.cast_feed {
            if matches!(event, WorldEvent::PlayerAssigned { .. }) {
                feed.set_class(self.world.hud.class);
            }
        }
        // The server's hydra units (0xAC, 0x4C / 0x4D, DEATH, 0x0A) for the host's Hydra heads.
        if let Some(feed) = &self.cast_feed {
            self.casts.set_effective_levels(crate::skill_ui_bonus::levels(&self.world).ranks);
        let monsters = &self.world.monsters;
            let unit = |id| {
                monsters.get(id).map(|u| crate::hydra::UnitFacts { monstats: u.class.id.as_deref(), position: u.position, mode: u.mode })
            };
            let player = (self.world.player_id, self.world.position);
            let script = self.script.is_some();
            for fact in self.hydra.observe(event, &unit, player) {
                if script {
                    eprintln!("cast script: hydra fact {fact:?} at {} ms", self.now_ms());
                }
                feed.push_hydra(fact);
            }
            // Trap and monster projectiles share the current event's confirmed player target.
            #[cfg(feature = "world")]
            {
                let trap_unit = |id| monsters.get(id).map(|u| (u.class.id.as_deref(), u.position));
                let player = crate::trap::projectile_player(event, player, &self.movement.players);
                if let Some(f) = crate::trap::trap_fact(event, trap_unit, player) {
                    // The calc terms of the trap skills read the owner's hard ranks (HOST POLICY: own trap).
                    for skill in crate::trap::BLVL_SKILLS {
                        let hard = self.world.skills.skill(*skill).and_then(|s| match s.hard {
                            d2_gs::skill_packets::HardRank::Known(r) => Some(r),
                            _ => None,
                        });
                        d2r_render::map_particles::castapi::trap::set_local_blvl(u32::from(*skill), hard);
                    }
                    if script {
                        eprintln!("cast script: trap fact {f:?} at {} ms", self.now_ms());
                    }
                    let hd = |d: [f32; 2]| {
                        let o = crate::world_feed::ground_hd([0.0, 0.0]);
                        let p = crate::world_feed::ground_hd(d);
                        [p[0] - o[0], p[1] - o[1]]
                    };
                    d2r_render::map_particles::castapi::trap::push(d2r_render::map_particles::castapi::trap::TrapCast {
                        trap: f.trap,
                        skill: f.skill,
                        level: f.level,
                        target: f.target,
                        aim_delta_xz: f.aim_delta.map(hd),
                    });
                }
                // The skills.txt castoverlay of a server monster's cast (Resurrect healing), drawn on its unit.
                if let Some((monster, skill)) = crate::trap::monster_cast_overlay_fact(event) {
                    d2r_render::map_particles::castapi::castoverlay::push_server_cast(monster, i32::from(skill));
                }
                // Non-trap monster casts, item effects and ranged attacks (including revived monster pets).
                let is_allied = |id: d2_gs::monsters::ServerUnitId| {
                    self.world.pets.assignment(id.0).is_some()
                        || monsters.get(id).is_some_and(|u| u.color_shift == Some(73) || u.stored_owner.is_some())
                };
                if let Some(m) = crate::trap::monster_projectile_fact_with_allied(event, trap_unit, is_allied, player) {
                    if script {
                        eprintln!("cast script: monster projectile {m:?} at {} ms", self.now_ms());
                    }
                    // Opt-in trace of the missiles.txt row each monster cast or ranged
                    // attack fires (the same chain rule as the renderer's choice).
                    if monster_missile_trace() {
                        let tables = crate::play::monster_sounds::MonsterSoundTables::installed();
                        let missile = tables.and_then(|t| match m.kind {
                            crate::trap::MonsterProjectileKind::SkillCast { skill, .. } => t.skill_missile(skill, Some(&m.monstats)),
                            crate::trap::MonsterProjectileKind::RangedAttack { monmode } => t.ranged_missile(&m.monstats, monmode),
                        });
                        let class = self.world.monsters.get(d2_gs::monsters::ServerUnitId(m.monster)).map(|u| u.class.class.0);
                        eprintln!("monster missile: unit {} class {class:?} {} {:?} -> {missile:?} at {} ms", m.monster, m.monstats, m.kind, self.now_ms());
                    }
                    let hd = |d: [f32; 2]| {
                        let o = crate::world_feed::ground_hd([0.0, 0.0]);
                        let p = crate::world_feed::ground_hd(d);
                        [p[0] - o[0], p[1] - o[1]]
                    };
                    let kind = match m.kind {
                        crate::trap::MonsterProjectileKind::SkillCast { skill, level } => {
                            d2r_render::map_particles::castapi::trap::MonsterProjectileKind::SkillCast { skill, level }
                        }
                        crate::trap::MonsterProjectileKind::RangedAttack { monmode } => {
                            d2r_render::map_particles::castapi::trap::MonsterProjectileKind::RangedAttack { monmode }
                        }
                    };
                    let allied = is_allied(d2_gs::monsters::ServerUnitId(m.monster));
                    let foes = crate::trap::monster_projectile_foes(
                        allied,
                        monsters.units().map(|u| (u.id, u.alive())),
                        is_allied,
                    );
                    let origin_xz = monsters.get(d2_gs::monsters::ServerUnitId(m.monster)).and_then(|u| {
                        let tiles = d2r_render::world_host::generated::with_plan(|plan| plan.origin_tiles)?;
                        let act = crate::world_feed::ground_hd([f32::from(u.position.x), f32::from(u.position.y)]);
                        Some(d2r_render::object_pick::actors::act_to_plan_hd(act, tiles))
                    });
                    if !allied {
                        self.sync_defender_players(now);
                    }
                    d2r_render::map_particles::castapi::trap::push_monster_projectile(
                        d2r_render::map_particles::castapi::trap::MonsterProjectile {
                            monster: m.monster,
                            monstats: m.monstats,
                            kind,
                            target: m.target,
                            aim_delta_xz: m.aim_delta.map(hd),
                            foes,
                            origin_xz,
                            allied,
                        },
                    );
                }
            }
            // The players' server skill events (0xA3: Thunder Storm strikes).
            if let WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::QueueSkillEvent(m)) = event {
                let fact = crate::hydra::skill_event(m, &unit, player, |id| self.movement.players.units.get(&id).map(|p| p.confirmed));
                if script {
                    eprintln!("cast script: 0xA3 {m:?} (player {:?}) -> {fact:?} at {} ms", player.0, self.now_ms());
                }
                if let Some(fact) = fact {
                    feed.push_skill_event(fact);
                }
            }
            // A cast script run: each typed message kind once (what the server sent at all).
            if let (true, WorldEvent::Message(m)) = (script, event) {
                if self.seen_messages.insert(m.name()) {
                    eprintln!("cast script: first typed message {} at {} ms", m.name(), self.now_ms());
                }
            }
        }
        // The raw state messages of a cast script run (which skills the server took).
        if let (Some(_), WorldEvent::UnitState(bytes)) = (self.script.as_ref(), event) {
            eprintln!("cast script: state message {:02x?} at {} ms", &bytes[..bytes.len().min(24)], self.now_ms());
        }
        // A kept Whirlwind travel starts with the server's state ([`Self::whirlwind_state`]).
        if matches!(event, WorldEvent::UnitState(_)) && movement::whirlwind_travel_free_on() {
            self.whirlwind_state();
        }
        // The local player's states after a state message (`crate::state_fx`).
        if let Some(watch) = self.states.as_mut() {
            if previous_skill_owner != self.world.hud.skill_owner {
                watch.reset();
                // A settled end may still be waiting for the window to consume it.
                if let Some(feed) = &self.cast_feed {
                    feed.take_state_ends();
                }
            } else if matches!(event, WorldEvent::UnitState(_)) {
                let now = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let resistance = &self.world.resistance;
                for line in watch.observe(now, |s| resistance.player_state(s)) {
                    eprintln!("{line}");
                }
            }
        }
        #[cfg(feature = "world")]
        if let Some(feed) = &self.cast_feed {
            feed.observe_druid(event, &self.world, &self.movement, now);
            feed.observe_item_cast(event, &self.world, &self.movement, self.now_ms());
        }
        if let (Some(script), WorldEvent::Object(a)) = (self.script.as_mut(), event) {
            script.on_object(a.guid, a.class, (a.position.x, a.position.y));
        }
        // The portal script's waypoint start learns the town waypoint.
        if let (Some(script), WorldEvent::Object(a)) = (self.portal_script.as_mut(), event) {
            script.on_object(a.guid, a.class, (a.position.x, a.position.y));
        }
        // The two-client script's `Waypoint` learns the town waypoint.
        if let (Some(script), WorldEvent::Object(a)) = (self.duo_script.as_mut(), event) {
            script.on_object(a.guid, a.class, (a.position.x, a.position.y));
        }
        let event_time_ms = self.now_ms();
        if let (Some(script), WorldEvent::Vitals { mana, .. }) = (self.script.as_mut(), event) {
            let now = event_time_ms;
            if let Some(line) = script.on_vitals(now, *mana) {
                eprintln!("{line}");
            }
        }
        // The cast script logs the server's monster hit refreshes (0x0C) and hit modes for the live run.
        if self.script.is_some() {
            match event {
                WorldEvent::Cast(d2_gs::skill_casts::CastPacket::UnitHit { unit_type, unit_id, message, hit_class, life }) => {
                    eprintln!("cast script: 0x0C unit {unit_type}/{unit_id} message {message} hit class {hit_class:#04x} life {life:#04x} at {event_time_ms} ms");
                }
                WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Action { id, action: 6 | 8, hit_class, .. }) => {
                    eprintln!("cast script: monster {} get-hit/death action, hit class {hit_class:#04x} at {event_time_ms} ms", id.0);
                }
                // Every item packet the server sends while the script runs.
                WorldEvent::Item(p) => {
                    let code = p.item.base.as_ref().map(|b| format!("{b:?}"));
                    eprintln!("cast script: item {:#04x} {:?} item {} mode {:?} at {:?} base {code:?} at {event_time_ms} ms", p.opcode, p.action, p.item_id, p.item.mode, p.item.location);
                }
                _ => {}
            }
            // A duo run: another player's casts as the server publishes them (0x4C / 0x4D to the other clients, 0x73
            // missiles on view entry); the watch script dumps frames after each.
            let me = self.world.player_id;
            let other = match event {
                WorldEvent::Cast(d2_gs::skill_casts::CastPacket::OnUnit { queued, unit_type: 0, unit_id, skill, level, target_type, target_id, .. }) if Some(*unit_id) != me => {
                    Some((format!("0x{:02X} player {unit_id} skill {skill} level {level} on unit {target_type}/{target_id}", if *queued { 0x99 } else { 0x4C }), *skill))
                }
                WorldEvent::Cast(d2_gs::skill_casts::CastPacket::AtPoint { queued, unit_type: 0, unit_id, skill, level, x, y, .. }) if Some(*unit_id) != me => {
                    Some((format!("0x{:02X} player {unit_id} skill {skill} level {level} at ({x}, {y})", if *queued { 0x9A } else { 0x4D }), u16::try_from(*skill).unwrap_or(u16::MAX)))
                }
                WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::Missile(m)) if !(m.unit_type == 0 && u32::try_from(m.unit_id).ok() == me) => {
                    Some((format!("0x73 missile {} of unit {}/{} at ({}, {}) from ({}, {}) frame {} level {} pierce {}", m.missile, m.unit_type, m.unit_id, m.x, m.y, m.first_x, m.first_y, m.current_frame, m.level, m.pierce), m.missile))
                }
                _ => None,
            };
            if let Some((line, skill)) = other {
                eprintln!("cast script: other cast {line} at {event_time_ms} ms");
                if let Some(script) = self.script.as_mut() {
                    script.on_other_cast(event_time_ms, skill);
                }
            }
            // A duo run's planned death: a player's corpse (0x59 of a known name with a new id, or 0x74 / 0x8E).
            if let Some(script) = self.script.as_mut() {
                match event {
                    WorldEvent::PlayerAssigned { id, name, .. } => {
                        if let Some(line) = script.on_player_assigned(event_time_ms, *id, name) {
                            eprintln!("cast script: {line}");
                        }
                    }
                    WorldEvent::Motion(d2_gs::movement::ServerMotion::Corpse { assign: true, owner, corpse, player_message }) => {
                        eprintln!("cast script: corpse {corpse} of player {owner} assigned ({}) at {event_time_ms} ms", if *player_message { "0x74" } else { "0x8E" });
                        script.on_corpse(event_time_ms, *corpse);
                    }
                    _ => {}
                }
            }
        }
        if let WorldEvent::GameMessage(event_type) = *event {
            if let Some(refused) = self.casts.on_game_message(event_type, self.now_ms()) {
                eprintln!("casts: the server refused skill {} sent at {} ms (0x5A CANTDOTHAT)", refused.skill, refused.at_ms);
            }
        }
        self.pointer.on_event_at(event, &self.world, self.now_ms());
        if let Some(observer) = &mut self.fury_observer {
            observer.observe(self.world.hud.skill_owner, &self.pointer.object_input,
                self.world.resistance.player_state(139));
        }
        self.waypoint_press.retire_stale_open(self.pointer.stash(), &mut self.world.waypoints);
        self.revalidate_whirlwind(spin_scope);
        self.observe_approach(event);
        if self.bash_approach.as_mut().is_some_and(|pending| pending.invalidated_by(event)) {
            self.bash_approach = None;
        }
        self.stash_open.revalidate(self.pointer.stash(), crate::stash_pick::WorldFacts::of(&self.world));
        let in_town = self.world.in_town();
        self.inventory.set_in_town(in_town == Some(true));
        let opened = self.stash.opened();
        // The binding issues a fresh key for every Bank assignment, including a repeated GUID.
        let reassigned = matches!(event, WorldEvent::Object(assign)
            if assign.class == d2_gs::world_objects::OBJECT_STASH);
        if reassigned || self.world.stash_object.stash().is_none() {
            self.stash.close();
        } else {
            self.stash.leave_town(in_town);
        }
        if self.stash.opened() != opened {
            self.sync_stash_page();
        }
        // A menu the session accepted ends a pending travel (the server did not travel); the player's single current
        // level confirms an arrival.
        if waypoint_opened {
            Self::waypoint_done(self.waypoint_guard.on_menu());
        }
        let current_level = crate::casts::waypoint_level(&self.world);
        self.world.waypoints.observe_level(current_level);
        // The hero's room level confirms the arrival (`casts::arrival_level`).
        Self::waypoint_done(self.waypoint_guard.on_level(crate::casts::arrival_level(&self.world)));
        // The open store's confirmed stock (d2_gs::merchant): 0x9C AddToShop / RemoveFromShop, any later
        // packet of a stock item, 0x0A removals (item, or the store's NPC) and act loads.
        match event {
            WorldEvent::Item(packet) => {
                self.merchant.on_item(packet);
                // the price inputs the live item does not keep (display only)
                self.price_wire.on_item(packet, &self.world.items);
            }
            WorldEvent::Monster(MonsterPacket::Removed { unit }) => {
                if let Some(why) = self.merchant.on_removed(unit.unit_type, unit.id.0) {
                    eprintln!("merchant: store closed ({why:?})");
                }
            }
            WorldEvent::ActLoaded { .. } => {
                self.merchant.reset_act();
            }
            _ => {}
        }
        // The same 0x2A serves merchant and nonmerchant requests. Only qualified merchant feedback reaches sounds.
        match event {
            WorldEvent::TradeResult(result) => {
                let done = self.trade.on_connected_result(result, store_open(&self.merchant));
                self.trade_done(done);
            }
            WorldEvent::ActLoaded { .. } => {
                self.buy_gold_sent.clear();
                for dropped in self.trade.reset() {
                    eprintln!("merchant: {dropped:?} dropped by the act load");
                }
                let act_now = self.now_ms();
                self.stop_npc_greeting();
                let _ = self.casts.held_end();
                if let Some(feed) = &self.cast_feed {
                    feed.set_held(None);
                }
                self.whirlwind.observe_spin_state(false, act_now, &mut self.sounds);
                self.monster_sounds.stop_all_loops(&mut self.sounds);
                self.cast_missile_sounds.reset_act(&mut self.sounds);
                self.remote_whirlwind.reset(&mut self.sounds); // End remote spin audio.
                self.cast_sound_gate_until_ms = 0;
                // sound: trade cues, pickup pairs, voice and drop gates (a reused GUID meets no stale record)
                self.sounds.world_reset();
            }
            _ => {}
        }
        if previous_skill_owner.is_some() && !selection_owner_is_current(&self.world, previous_skill_owner) {
            self.ui.retire_weapon_set();
            self.weapon_swap.clear();
        }
        if self.world.player_id != self.player {
            if let Some(id) = self.world.player_id {
                self.inventory.set_player(id);
                self.ui.set_player(id);
                self.belt.set_player(id);
            }
            #[cfg(feature = "world")]
            d2r_render::map_particles::outcomes::set_local_player(self.world.player_id);
            self.player = self.world.player_id;
        }
        let now = self.now_ms();
        let step = match event {
            WorldEvent::Item(packet) => {
                if let Some(header) = packet.item.complete {
                    self.sockets_filled.insert(packet.item_id, header.sockets_filled);
                }
                if crate::ground_pick::full_bag_log() {
                    let at = self.world.items.get(packet.item_id).map(|i| (i.place, i.holder));
                    eprintln!("fullbag item 0x{:02X} {:?} id {} -> {at:?}", packet.opcode, packet.action, packet.item_id);
                }
                self.sounds.server_item_live(packet, &self.world.items); // server drops, quality-dependent
                let done = crate::belt_receipt::on_item_packet(&mut self.belt, &BeltItemEvent::from_packet(packet), &self.world.items);
                self.belt_done(done);
                self.inventory.on_world_event(event, &self.world.items, now)
            }
            WorldEvent::Monster(MonsterPacket::Removed { unit }) if unit.unit_type == 4 => {
                self.sockets_filled.remove(&unit.id.0);
                if crate::ground_pick::full_bag_log() {
                    eprintln!("fullbag item removed id {}", unit.id.0);
                }
                let done = crate::belt_receipt::on_unit_removed(&mut self.belt, ItemGuid(unit.id.0));
                self.belt_done(done);
                self.inventory.on_item_removed(unit.id.0, &self.world.items, now)
            }
            // Item use replies 0x3E / 0x3F / 0x7C: the world has applied the stat above. The inventory guard
            // remembers a tome's quantity and completes on its 0x7C. The belt guard and targeting use their own replies.
            WorldEvent::ItemUse(reply) => {
                let done = self.belt.on_use_reply(reply);
                self.belt_done(done);
                self.inventory.on_world_event(event, &self.world.items, now)
            }
            // The same event opens the Cube session below. Settle its pending item use first.
            WorldEvent::Ui(ServerUiPacket::TradeUi(d2_gs::cube_commands::UPDATEUI_OPENCUBE)) => {
                self.inventory.on_world_event(event, &self.world.items, now)
            }
            WorldEvent::Ui(ServerUiPacket::GoldGain(_)) => self.inventory.on_gold_changed(&self.world.items, now),
            WorldEvent::Attribute { id, .. } if u16::from(*id) == crate::stash_view::STAT_GOLD => {
                self.inventory.on_gold_changed(&self.world.items, now)
            }
            WorldEvent::GameMessage(event_type) => {
                let done = self.belt.on_event_message(*event_type);
                self.belt_done(done);
                self.inventory.on_event_message(*event_type, &self.world.items, now)
            }
            // S2C 0x42 ClearCursor clears both LiveItems and ItemInteraction cursor
            // for the local player (prevents ghost cursor item stuck after C2S 0x61 0 hireling equip / 0x29).
            // D2R_CLEAR_CURSOR=0 disables.
            WorldEvent::Message(d2_gs::d2gs_messages::ServerMessage::ClearCursor(m))
                if m.unit_type == 0
                    && Some(m.unit_id) == self.world.player_id
                    && std::env::var("D2R_CLEAR_CURSOR").map_or(true, |v| v.trim() != "0") =>
            {
                eprintln!("clientwire: 0x42 ClearCursor cleared local cursor (unit={})", m.unit_id);
                self.world.items.clear_cursor();
                self.inventory.on_clear_cursor();
                Step::default()
            }
            _ => Step::default(),
        };
        self.handle(step);
        self.flush_pending_weapon_swap(now);
        let done = match *event {
            // 0x2C unit sound events (sound / move): local player events use `unit_event`; another connected
            // player's (`OtherPlayer`) Numpad 0..=7 emotes, voice lines, and level-up fanfare play 3D positioned.
            WorldEvent::UnitSound { unit_type, id, event } => {
                if unit_type == 0 && self.world.player_id.is_some_and(|me| me != id) {
                    let remote = self.movement.players.units.get(&id);
                    self.sounds.remote_unit_event(
                        unit_type,
                        id,
                        event,
                        self.world.player_id,
                        remote.map(|u| u.class),
                        remote.map(|u| [f32::from(u.confirmed.x), f32::from(u.confirmed.y)]),
                        self.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]),
                    );
                } else if unit_type == 1 && event == crate::wire::greeting::NPC_APPROACH_GREETING_EVENT {
                    // ui: the NPC arrived at the quest player (server `_PlayerNpcInteraction`, greeting.rs).
                    self.npc_approach_greeting(id);
                } else if self.sounds.npc_service_event(unit_type, id, event, &self.world) {
                    // The confirmed healer owns the positional service effect.
                } else if self.full_bag_refusal.take_event(unit_type == 0 && self.world.player_id == Some(id), event, self.now_ms()) {
                    // The server's can't-carry event after its full-bag refusal: voice, [Game] line, 2 s.
                    self.full_bag_speech();
                } else {
                    self.sounds.unit_event(unit_type, id, event, self.world.player_id, self.world.hud.class);
                }
                None
            }
            // The 0x1D..0x1F stat updates describe the receiving client's own player.
            WorldEvent::Attribute { .. } | WorldEvent::WideAttribute { .. } => {
                // The stash and UI commands read stats below 256 only.
                let classic = event.attribute().and_then(|(id, raw)| Some((u8::try_from(id).ok()?, raw)));
                classic.and_then(|(id, raw)| {
                    if u16::from(id) == crate::stash_view::STAT_GOLD {
                        self.stash_gold_pair.on_carried_updated(raw);
                    }
                    let stash_res = self.stash_guard.on_attribute(id, raw);
                    self.stash_done(stash_res, now);
                    self.ui.on_attribute(id, raw)
                })
            }
            WorldEvent::Ui(packet) => {
                if let ServerUiPacket::TradeUi(action) = packet {
                    let was_stash_open = self.stash.is_open();
                    let done = self.stash_open.on_trade_ui(
                        action,
                        self.pointer.stash(),
                        crate::stash_pick::WorldFacts::of(&self.world),
                        &mut self.stash_guard,
                        &mut self.stash,
                    );
                    if !was_stash_open && self.stash.is_open() {
                        // Authentic Town Stash open sound (`object_chest_small` -> `object_chest_small_hd1..`).
                        self.sounds.play_resolved("object_chest_small");
                    }
                    if !self.stash.is_open() {
                        self.stash_gold_pair.clear();
                    }
                    // ui: 21 opens the cube, 12 ends the interaction (`d2_gs::cube_commands`).
                    self.cube.on_trade_ui(action);
                    self.stash_done(done, now);
                    self.sync_stash_page();
                }
                let done = self.ui.on_server_packet(packet);
                if matches!(packet, ServerUiPacket::GoldGain(_))
                    && let Some(&gold) = self.world.hud.attributes.get(&crate::stash_view::STAT_GOLD)
                {
                    self.stash_gold_pair.on_carried_updated(gold);
                    if self.ui.gold().is_none() {
                        let _ = self.ui.on_attribute(d2_gs::ui_commands::stat::GOLD, gold);
                    }
                }
                done
            }
            WorldEvent::InteractionStopped { unit_type, .. } if unit_type == d2_gs::cube_commands::UNIT_ITEM => {
                self.cube.on_interaction_stop(unit_type);
                self.sync_stash_page();
                None
            }
            WorldEvent::ActLoaded { .. } => {
                // An act change leaves town and ends the stash interaction (stash_view note).
                self.stash.close();
                self.stash_gold_pair.clear();
                // ui: the host closes the cube with it too (HYPOTHESIS; the next 0x77 21 opens it again).
                self.cube.close();
                self.sync_stash_page();
                None
            }
            WorldEvent::InteractionStopped { unit_type, .. } => {
                if let Some(npc) = self.npc_binding.on_interaction_stop(
                    unit_type, &mut self.world, &mut self.npc_menu, &mut self.merchant,
                ) {
                    self.vendor_trade_owner = None;
                    self.retire_npc_services(npc);
                }
                None
            }
            WorldEvent::QuestStatus(_) => {
                // A quest status update plays nothing (a new quest, the Den counter); the old chime stays behind
                // D2R_CLIENT_QUEST_CHIME5D=1 for A/B comparison.
                let chime = std::env::var("D2R_CLIENT_QUEST_CHIME5D").ok();
                if quest_chime5d(chime.as_deref(), self.load_complete, self.last_quest_chime_ms, now) {
                    self.last_quest_chime_ms = Some(now);
                    self.sounds.play_resolved("cursor_questdone");
                }
                None
            }
            WorldEvent::LoadComplete => {
                self.load_complete = true;
                self.ui.on_load_complete();
                let restoring = self.restoring_hands();
                request_missing_hands(&self.world, &self.casts, self.skill_rules.as_ref(), restoring, |command| {
                    let _ = self.session.send(command);
                });
                None
            }
            _ => None,
        };
        Self::ui_done(done);
        self.flush_pending_weapon_swap(now);
        self.npc_revive.observe(self.revive_owner(), now, Some(event));
        self.finish_revive_observe(now);
        Ok(())
    }

    /// ui: the cube buttons' confirmed state (`CubeButtons::facts`): the open session, a trade, a waiting item or
    /// belt request, the own page 3 items.
    fn cube_facts(&self) -> d2_gs::cube_commands::CubeFacts {
        CubeButtons::facts(self.cube.is_open(), self.ui.trading(), self.inventory.busy() || self.belt.busy(), &self.world.items)
    }

    fn has_cube_item(&self) -> bool {
        self.world.items.items().any(|item| {
            matches!(item.place, crate::live_items::Place::Bag { .. } | crate::live_items::Place::Stash { .. })
                && self.world.items.is_local(item)
                && item.code.as_ref().is_some_and(|code| code.as_str() == crate::cube_actions::CUBE_CODE)
        })
    }

    fn embedded_stash_cube_open(&self) -> bool {
        self.stash.is_open() && self.has_cube_item()
    }

    fn transmute_facts(&self) -> d2_gs::cube_commands::CubeFacts {
        let open = self.cube.is_open() || self.embedded_stash_cube_open();
        CubeButtons::facts(open, self.ui.trading(), self.inventory.busy() || self.belt.busy(), &self.world.items)
    }

    /// The item guard's open page follows the stash session, else the cube session (ui `crate::cube_actions`).
    fn sync_stash_page(&mut self) {
        if !self.stash.is_open() {
            self.stash_gold_pair.clear();
        }
        self.inventory.set_stash_generation(self.stash.opened());
        self.inventory.set_stash_cube_open(self.embedded_stash_cube_open());
        self.inventory.set_open_page(
            crate::cube_actions::open_page(self.stash.is_open(), self.cube.is_open())
                // Our trade grid while the trade screen shows it (`crate::trade_actions`).
                .or(crate::trade_actions::open_page(self.wire.trade_page_open())),
        );
    }

    fn tick(&mut self) {
        let now = self.now_ms();
        self.npc_revive.observe(self.revive_owner(), now, None);
        self.finish_revive_observe(now);
        // Keepalive ping and resync (`movement`).
        self.movement_context();
        #[cfg(feature = "world")]
        self.place_missile_targets(now);
        let moves = self.movement.tick(self.world.player_id, now);
        self.send_moves(moves);
        self.tick_bash_approach(now);
        // The weapon hit classes of the heroes' clip weapon events, when the confirmed items changed
        #[cfg(feature = "world")]
        crate::cast_sounds::publish_hit_classes(&self.world.items);
        self.tick_melee(now);
        self.tick_spend_all(now);
        if let Err(e) = self.approach_tick(now) {
            eprintln!("approach: the queued interaction was not sent: {e}");
        }
        if let Some(birth) = self.inventory.torso_to_check() {
            let checked = self.torso_runeword_requirements(birth.id);
            let step = self.inventory.finish_torso_check(self.world.player_id, &self.world.items, now, checked);
            self.handle(step);
            self.flush_pending_weapon_swap(now);
        }
        let step = self.inventory.tick(&self.world.items, now);
        self.handle(step);
        let done = self.belt.tick(now);
        self.belt_done(done);
        Self::ui_done(self.ui.tick(now));
        self.flush_pending_weapon_swap(now);
        let stash_tick = self.stash_guard.tick(now);
        self.stash_done(stash_tick, now);
        self.stash_gold_pair.tick(now);
        // ui: a waiting transmute ends by the cube page's item updates, a timeout or the cube's close.
        let transmute_open = self.cube.is_open() || self.embedded_stash_cube_open();
        match self.cube_buttons.tick(transmute_open, &self.world.items, now) {
            // The original's feedback is the server's own: the items, and its 0x2C event 4 (`item_sounds`).
            Some(TransmuteEnd::Transmuted) | None => {}
            Some(TransmuteEnd::NoRecipe) if cube_belt_polish_on() => {
                eprintln!("cube: transmute ended without an item update (NoRecipe) -> playing refusal voice & notice");
                if let Some(own) = self.world.player_id {
                    // Event 19: `<class>_impossible_1` ("I can't use this" / "That won't work")
                    self.sounds.unit_event(0, own, 19, Some(own), self.world.hud.class);
                }
                self.wire.log.push_local_notice("Horadric Cube: Nothing happened (no valid recipe).", 1, now);
                self.wire.bump_for_notice();
            }
            // The original shows nothing for a missing recipe (the server sends nothing).
            Some(end) => eprintln!("cube: transmute ended without an item update ({end:?})"),
        }
        Self::waypoint_done(self.waypoint_guard.tick(now));
        let done = self.trade.tick_with(now, store_open(&self.merchant), crate::merchant_trade::vendor_fast_confirm_on());
        self.trade_done(done);
        if let Some(done) = self.world.skills.tick(now).filter(|d| d.outcome != SkillOutcome::Confirmed) {
            eprintln!("skills: {:?} not answered by the server ({:?})", done.command, done.outcome);
        }
        self.tick_fire_bolt(now);
        self.tick_left_ground_hold(now);
        self.follow_npc_greeting(None);
        self.sounds.follow_npc_service(&self.world);
        // Stop continuous channels (`Inferno`/`Arctic Blast`/`Whirlwind`) cleanly on death, stun
        // (`states.txt` 21 `stunned`), or entering town (e.g. Town Portal).
        let channel_blocked = self.movement.life != movement::LifeState::Alive
            || self.world.resistance.player_state(21) == Some(true)
            || crate::casts::hero_in_town(&self.world);
        if channel_blocked {
            let _ = self.casts.held_end();
            if let Some(feed) = &self.cast_feed {
                feed.set_held(None);
            }
        }
        let spinning = self.world.resistance.player_state(174) == Some(true) && !channel_blocked;
        self.whirlwind.observe_spin_state(spinning, now, &mut self.sounds);
        // Monster / container drops the drop latch called fresh sound with their drop clip.
        for id in crate::item_sounds::take_fresh_server_drops() {
            self.sounds.fresh_ground_drop(id, &self.world.items);
        }
        self.sounds.tick();
        self.area_voice_tick(now);
        self.monster_sounds.tick(&mut self.sounds, self.world.position, now);
        self.andariel_death.tick(&mut self.sounds, self.world.position, now); // Andariel death control sounds
        self.boss_deaths.tick(&mut self.sounds, self.world.position, now); // Boss death control sounds
        let setpiece_taunt_chat = taunt_chat::on();
        if setpiece_taunt_chat {
            let _ = taunt_chat::take_started();
        }
        self.quest_setpieces.tick(&mut self.sounds, self.world.position, now); // Quest setpiece cues & bounded loops
        if setpiece_taunt_chat
            && let Some(key) = taunt_chat::take_started()
        {
            match quest_setpieces::diablo_taunt_subtitle(&key) {
                Some(line) => {
                    eprintln!("diablo spawn taunt chat: {line} ({key}) at {now} ms");
                    self.wire.log.push_local_speech(line, crate::hero_speech::SPEECH_COLOR, now);
                    self.wire.bump_for_notice();
                }
                None => eprintln!("diablo spawn taunt chat: no line for {key}"),
            }
        }
        if let Some(vo_key) = self.quest_setpieces.tick_cain_gibbet_cry(
            crate::casts::hero_level(&self.world),
            self.world.position,
            &mut self.sounds,
            crate::item_sounds::npc_talk::npc_speech_audio(),
            now,
        ) && crate::item_sounds::npc_talk::npc_speech_text()
            && let Some(line) = quest_setpieces::cain_gibbet_subtitle(vo_key)
        {
            self.wire.log.push_local_speech(line, crate::hero_speech::SPEECH_COLOR, now);
            self.wire.bump_for_notice();
        }
        // Starting an NPC Talk speech cancels any still-playing greeting voice so they never overlap.
        if matches!(
            self.npc_menu.talk_open().map(|t| t.state),
            Some(d2_gs::npc_menu::talk::TalkState::Speaking(_))
        ) {
            self.stop_npc_greeting();
        }
        // sound: the said NPC Talk line's installed voice, once per line, under the NPC Speech option
        // (`item_sounds::npc_talk`); a line whose subtitle does not show ends with its voice (no box to click).
        if let Some(npc) = self.sounds.npc_talk(&self.npc_menu, crate::npc_menu_view::talk::installed) {
            self.npc_menu.speech_done(npc);
        }
        // Sounds come from item_sounds; the transitions are drained so they do not pile up.
        let _ = self.world.items.take_transitions();
        for note in self.world.items.take_notes() {
            eprintln!("items: {note}");
        }
    }
}

const WORLD_READ_MS: u64 = 50;

/// The window's notice for a server end. A 0xB4 system error shows the classic
/// game text of its code (the refusal reason table of `d2_gs::system_error`); a 0x06 game exit shows none.
pub(crate) fn server_end_reason(end: crate::wire::unit_facts::SessionEnd, expansion: bool) -> Option<String> {
    use crate::wire::unit_facts::SessionEnd;
    match end {
        SessionEnd::SystemError(code) => Some(crate::realm_ui::refusals::system_error(
            code, expansion, &format!("The game server ended the game (0xB4 code {code})."),
        )),
        _ => None,
    }
}

struct PlayNetwork {
    publisher: presentation::Publisher,
    actions: presentation::Actions,
    ui_sound_rx: crate::ui_sounds::UiSoundReceiver,
    world_units: Option<crate::world_feed::CommandInbox>,
    world_casts: Option<crate::casts::CastFeed>,
    /// Publish a server 0xB4 end as the window's notice. Only the realm route
    /// sets it; an open (TCP/IP) game presents the refusal from its save sink (`worker_tcpip::notices`).
    server_end_notice: bool,
}

/// `D2R_MONSTER_MISSILE_TRACE=1` logs the missile of each monster cast or ranged
/// attack (`monster missile:` lines).
fn monster_missile_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_MONSTER_MISSILE_TRACE").is_ok_and(|v| v.trim() == "1"))
}

fn gamble_refresh_on() -> bool {
    std::env::var("D2R_GAMBLE_REFRESH").map_or(true, |v| v.trim() != "0")
}

impl PlayNetwork {
    fn prepare(session: &Session) -> io::Result<(Self, presentation::Presenter, Config)> {
        crate::item_sounds::npc_talk::load_settings();
        let (publisher, presenter, actions) = presentation::connected_channel();
        // UI button sounds: queued by the window, played here on the item sound player.
        let (ui_sound_tx, ui_sound_rx) = crate::ui_sounds::channel();
        // Session-local command inbox and cast feed for the world renderer.
        let world_units = cfg!(feature = "world").then(crate::world_feed::CommandInbox::default);
        let world_casts = cfg!(feature = "world").then(crate::casts::CastFeed::default);
        let config = Config {
            mode: presentation::GameMode::of_character(session.flags.expansion),
            ui_sounds: Some(ui_sound_tx),
            world_units: world_units.clone(),
            world_casts: world_casts.clone(),
            game_name: std::env::var("D2R_GAME_NAME").ok().filter(|s| !s.trim().is_empty()),
            ..Config::default()
        };
        session.set_read_timeout(Duration::from_millis(WORLD_READ_MS))?;
        Ok((Self { publisher, actions, ui_sound_rx, world_units, world_casts, server_end_notice: false }, presenter, config))
    }

    // EOF and server termination also return Ok. Only a locally written Leave
    // can confirm a player-initiated exit rather than a remote disconnect.
    fn task_with_leave(
        self,
        session: Session,
        world: ClientWorld,
        test_drivers: bool,
        stopped_ref: &AtomicBool,
    ) -> impl FnOnce() -> io::Result<bool> + Send + '_ {
        let Self { publisher, actions, mut ui_sound_rx, world_units, world_casts, server_end_notice } = self;
        let refusal_expansion = session.flags.expansion;
        // Load item rules, skill requirements, and waypoint levels on the spawned network
        // thread so `presenter.run(config)` starts immediately in parallel instead of waiting ~150 ms
        // on `[main]` (`D2R_NET_PREP_OFF_MAIN=0`: legacy `[main]` load before thread spawn).
        let prep_off_main = std::env::var("D2R_NET_PREP_OFF_MAIN").map_or(true, |v| v.trim() != "0");
        let preloaded = (!prep_off_main).then(|| (load_item_rules(), load_skill_requirements(), load_waypoint_levels()));
        let stash_variant = presentation::GameMode::of_character(session.flags.expansion).inventory_variant();
        let stash_grid = d2r_ui::stash_panel::server_grid(stash_variant);
        #[cfg(d2r_world_host)]
        let stash_grid = if shared_enabled(session.d2r_profile()) { d2r_ui::stash_panel::edition_server_grid(stash_variant, true) } else { stash_grid };
        let mut ui = UiCommandGuard::new();
        ui.set_expansion(session.flags.expansion);
        // The game's confirmed flags (server game flags message at join); the character sheet's resistance rule reads them.
        let (difficulty, expansion) = (usize::from(session.flags.difficulty), session.flags.expansion);
        // The Party screen's game type: the join's 0x01 game flags (player-companions HOOK, `crate::party_feed`).
        let party_game = session.flags;
        let native_realm = crate::ruleset::native_realm();
        move || -> io::Result<bool> {
            let native = crate::ruleset::d2r();
            let data_profile = crate::native_profile::data_profile();
            if native {
                crate::native_profile::check_session(session.d2r_profile(), data_profile)
                    .map_err(|why| io::Error::new(io::ErrorKind::InvalidData, why))?;
            }
            let mut world = world;
            world.items.set_grids(load_inventory_grids(native, data_profile)?);
            let (rules, skill_rules, waypoint_levels) = preloaded
                .unwrap_or_else(|| (load_item_rules(), load_skill_requirements(), load_waypoint_levels()));
            // Declared before `net`, so it prints after the session state (audio included) is dropped.
            let _ended = crate::exit::Stamp("session thread ended (its state dropped)");
            // The audio output stays on the thread that opened it.
            let mut net = Network {
                fury_observer: presentation::fury_observer::ConfirmedForm::configured(),
                whirlwind: whirlwind_intake::Intake::new(),
                session,
                world,
                inventory: InventoryActions::new(),
                belt: BeltGuard::new(),
                sounds: ItemSounds::open(),
                monster_sounds: Default::default(),
                andariel_death: Default::default(),
                boss_deaths: Default::default(),
                quest_setpieces: Default::default(),
                cast_missile_sounds: Default::default(),
                remote_whirlwind: Default::default(),
                hero_combat: Default::default(),
                ui,
                rules,
                skill_rules,
                sockets_filled: HashMap::new(),
                // The requirement views read uniqueitems / setitems `lvl req` once.
                requirement_views: crate::item_requirements::RequirementViews::load(),
                started: Instant::now(),
                player: None,
                stash: StashSession::default(),
                stash_views: StashViews::default(),
                stash_open: Default::default(),
                cube: CubeSession::default(),
                cube_views: CubeViews::default(),
                cube_buttons: CubeButtons::default(),
                stash_guard: StashGuard::new(),
                stash_grid,
                quest_views: QuestViews::default(),
                object_scroll_owner: Default::default(),
                altar_awakening: Default::default(),
                altar_display: crate::presentation::object_scroll::AltarPartyDisplay::from_env(),
                load_complete: false,
                last_quest_chime_ms: None,
                area_voice: crate::area_voice::AreaVoice::default(),
                cast_sound_gate_until_ms: 0,
                party_views: crate::party_feed::PartyViews::for_game(&party_game),
                // With the join's difficulty and Expansion flag (the hire offer values).
                wire: crate::wire::Wire::for_window(&party_game), // 0x01 arena flags for 0x65
                wire_frame: Vec::new(),
                difficulty_scaling: None,
                party_requests: d2_gs::party_roster::PartyRequests::new(),
                party_loot_requests: d2_gs::party_roster::PartyLootRequests::default(),
                waypoint_views: WaypointViews::default(),
                waypoint_guard: WaypointGuard::new(),
                waypoint_press: Default::default(),
                waypoint_levels,
                merchant: MerchantStock::new(),
                vendor_trade_owner: None,
                merchant_views: MerchantViews::default(),
                // the Talk submenu (d2_gs::npc_menu::talk): drawn by the presenter, nothing is sent
                npc_menu: {
                    let mut menu = NpcMenuSession::new();
                    menu.enable_talk(true);
                    menu.enable_talk_all_acts(d2_gs::npc_menu::talk::talk_all_acts_on());
                    menu
                },
                npc_menu_views: NpcMenuViews::default(),
                npc_close_deferrals: 0,
                npc_after_close: None,
                npc_press: crate::world_pointer::NpcPress::default(),
                npc_binding: crate::npc_pick::TownNpcMenu::default(),
                npc_greeting: None,
                cain_identify_sent: None,
                gamble_refresh: None,
                npc_revive: Default::default(),
                revive_requests: Default::default(),
                trade: TradeDesk::new(),
                town_npcs: TownNpcViews::default(),
                #[cfg(feature = "world")]
                sentries: Default::default(),
                pointer: crate::world_pointer::PointerProducer::from_active(world_units),
                vendor_views: presentation::VendorViews::default(),
                price_feed: presentation::vendor_prices::load_feed(),
                buy_gold_sent: Vec::new(),
                vendor_prices: presentation::vendor_prices::VendorPriceCache::default(),
                price_wire: crate::merchant_price_view::PriceWire::default(),
                casts: crate::casts::CastGuard::new(crate::casts::active_skill_costs().cloned()),
                cast_feed: world_casts,
                fire_bolt_hold: None,
                #[cfg(feature = "world")]
                state_holds: Default::default(),
                teleport_lock_until: 0,
                weapon_swap: Default::default(),
                stash_gold_pair: Default::default(),
                spend_all: None,
                pending_onto_item: None,
                full_bag_refusal: Default::default(),
                cast_lock_until: 0,
                skill_delay_until: 0,
                server_skill_delay_seen: false,
                skill_delay_confirm_by: 0,
                left_ground_hold: None,
                pointer_channel: false,
                hydra: Default::default(),
                script: test_drivers.then(crate::cast_script::CastScript::from_env).flatten(),
                gold: test_drivers.then(crate::gold_script::GoldScript::from_env).flatten(),
                movement_script: test_drivers.then(crate::move_script::MoveScript::from_env).flatten(),
                circle: test_drivers.then(crate::move_circle::CircleScript::from_env).flatten(),
                item_script: test_drivers.then(item_script::ItemScript::from_env).flatten(),
                seen_messages: Default::default(),
                portal_script: test_drivers.then(crate::portal_script::PortalScript::from_env).flatten(),
                portal_den: None,
                duo_script: test_drivers.then(crate::duo_script::DuoScript::from_env).flatten(),
                // Installed charstats velocities, D2R_MOVE_PREDICT, the game's hardcore flag.
                movement: movement::MovementLane::from_env(d2_gs::party_roster::hardcore_game(&party_game)),
                bash_approach: None,
                melee: melee_approach::MeleeApproach::with_continuous_melee_attack(d2r_ui::options::continuous_melee_attack()),
                approach: approach::Approach::default(),
                states: load_state_skills().map(crate::state_fx::StateWatch::new),
                char_bindings_scope: crate::ui::char_bindings::resolve_scope(None),
                char_bindings_loaded_owner: None,
                char_bindings_restore_hands: None,
            };
            // The session body runs in a closure, so an open game can read its leave save after any return
            let mut sent_leave = false;
            let result = (|| -> io::Result<()> {
            crate::mods::sync_packet_masks();
            // gate-wsk 1210 HOOK (`presentation::EndFirst`): declared after `net`, so it drops first. The window learns
            // that the session ended before `net`'s drop ends the world's object input; without it a frame drawn in that gap
            // had no world and showed the level loading screen after the final Leave.
            let _end_first = publisher.end_first();
            let mut warlock_starts = crate::cast_sounds::WarlockStartSounds::default();
            let mut remote_wards = crate::cast_sounds::RemoteWardSounds::default();
            #[cfg(d2r_world_host)]
            let mut custom_loot_sounds = crate::loot::sounds::CustomSoundPlayer::new();
            let mut published = None;
            #[cfg(feature = "world")]
            let mut receipts = crate::wire::chat_view::overhead_receipts::OverheadReceipts::default();
            #[cfg(feature = "world")]
            let mut overhead_rows = Arc::from([]);
            #[cfg(feature = "world")]
            let mut overhead_dirty = false;
            let base_read_ms = if crate::inventory_actions::fast_stash_drop_on() { 10 } else { WORLD_READ_MS };
            let mut read_ms = WORLD_READ_MS;
            #[cfg(d2r_world_host)]
            let mut retirement_timeout = false;
            let mut delivered_drops = 0;
            while !stopped_ref.load(Ordering::Acquire) && !publisher.is_closed() {
                let next_read_ms = net.fire_bolt_hold.as_ref().map_or(base_read_ms, |hold| {
                    hold.cadence.poll_ms(net.now_ms(), base_read_ms)
                });
                if next_read_ms != read_ms {
                    net.session.set_read_timeout(Duration::from_millis(next_read_ms))?;
                    read_ms = next_read_ms;
                }
                for name in ui_sound_rx.drain() {
                    net.sounds.play_resolved(&name);
                }
                #[cfg(d2r_world_host)]
                for filename in ui_sound_rx.take_custom_loot() {
                    if net.sounds.audible() {
                        custom_loot_sounds.play(&filename);
                    }
                }
                for (item, back) in ui_sound_rx.take_carries() {
                    net.sounds.panel_carry(item, back, &net.world.items); // items: the panel's local pick / put-back
                }
                net.sounds.quest_voice(); // The Quest Log dialogue replay voice
                #[cfg(feature = "world")]
                net.queue_due_state_holds(net.now_ms()); // state-overlays 1211: loops whose cast ended
                // Apply the next receive and the complete messages already buffered with it before
                // dispatching pointer edges. The queue still preserves the order of all user actions.
                let first_action = actions.try_recv_with_ground();
                let repeat_due = net.fire_bolt_hold.as_ref().is_some_and(|hold| {
                    hold.cadence.due(net.now_ms())
                        && net.cast_feed.as_ref().is_some_and(|feed| feed.has_fire_bolt_aim(hold.gesture))
                });
                for index in 0..64 {
                    // The frame bytes too (`next_world_frame`), for `crate::wire`.
                    let next = if index == 0 && (first_action.is_some() || repeat_due) {
                        net.session.try_next_world_frame(&mut net.wire_frame)
                    } else {
                        net.session.next_world_frame(&mut net.wire_frame)
                    };
                    match next {
                        Ok(Some(mut event)) => {
                            if let Some(&opcode) = net.wire_frame.first()
                                && mod_packets_bridge::has_s2c_packet_hook(opcode)
                            {
                                mod_packets_bridge::ensure_session_packet_tables_for_opcode(
                                    opcode,
                                    &net.world,
                                );
                                match mod_packets_bridge::intercept_s2c_frame(
                                    net.world.player_id.unwrap_or(0),
                                    &net.wire_frame,
                                ) {
                                    mod_packets_bridge::InterceptedPacket::Allow => {}
                                    mod_packets_bridge::InterceptedPacket::Block => continue,
                                    mod_packets_bridge::InterceptedPacket::Modify(mutated) => {
                                        match d2_gs::d2gs::decode_world_typed(&mutated) {
                                            Ok(Some((new_event, len))) if len == mutated.len() => {
                                                net.wire_frame = mutated;
                                                event = new_event;
                                            }
                                            other => {
                                                eprintln!(
                                                    "d2r-client mod-packets: modified S2C 0x{opcode:02X} failed re-decode ({other:?}); keeping original"
                                                );
                                            }
                                        }
                                    }
                                }
                            }
                            let event = crate::world::narrow_attribute(event);
                            #[cfg(d2r_world_host)]
                            shared_session::receive(&net.wire_frame, net.session.dropped_frames())?;
                            if !native_realm && net.session.dropped_frames() != delivered_drops {
                                delivered_drops = net.session.dropped_frames();
                                crate::open_game::observe_after_drop(&net.wire_frame, delivered_drops);
                            } else {
                                observe_save_frame(native_realm, &net.wire_frame)?;
                            }
                            if let WorldEvent::Position { unit_type, id, position } = &event {
                            eprintln!("move: wire {} ms S2C 0x15 type {unit_type} id {id} local {} point {position:?} flags {:?}",
                                net.now_ms(), *unit_type == 0 && Some(*id) == net.world.player_id,
                                match d2_gs::d2gs_messages::ServerMessage::decode(&net.wire_frame) { Ok(d2_gs::d2gs_messages::ServerMessage::Reassign(r)) => Some(r.reassign), _ => None });
                        }
                        net.wire.before_world(&net.world, &event); // Checks before the apply (0x37)
                            #[cfg(feature = "world")]
                            retire_overlays_before_event(&event, &net.world, &net.movement.players, |command| {
                                net.pointer.queue_unit_overlay(command);
                            });
                            net.on_event(&event)?;
                            mod_packets_bridge::observe_world_event(&event);
                            remote_wards.advance(&net.world, &net.movement.players, Some(&event), net.now_ms(), &mut net.sounds);
                            // Queue skills.txt
                            // `sumoverlay` (`dopllezon_appear` *ID 171, `shadowwarriorappear` *ID 270) on summon spawn;
                            // if the server also sends 0x11, OverlaySlots deduplicates.
                            #[cfg(feature = "world")]
                            if let WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Assign(assign)) = &event
                                && let Some(unit) = net.world.monsters.get(assign.id)
                                && let Some(overlay_id) = if unit.class.class.0 == 356 || unit.class.id.as_deref() == Some("dopplezon") {
                                    Some(171)
                                } else if matches!(unit.class.class.0, 417 | 418)
                                    || matches!(unit.class.id.as_deref(), Some("shadowwarrior" | "shadowmaster"))
                                {
                                    Some(270)
                                } else {
                                    None
                                }
                                && let Some(attachment) = crate::wire::unit_overlay_visual::asset_attachment(
                                    crate::wire::unit_overlay_visual::OverlayRecipient::Monster { id: assign.id.0, spawn: unit.spawn },
                                    overlay_id,
                                )
                            {
                                net.pointer.queue_unit_overlay(crate::wire::unit_overlay_visual::OverlayCommand::Once(attachment));
                            }
                            // Queue `shadowwarriordeath` (*ID 271) on DEATH.
                            #[cfg(feature = "world")]
                            if let WorldEvent::Monster(packet) = &event
                                && packet.modes().first() == Some(&d2_gs::monsters::mode::DEATH)
                                && let Some(unit) = net.world.monsters.get(packet.unit_id())
                                && (matches!(unit.class.class.0, 417 | 418)
                                    || matches!(unit.class.id.as_deref(), Some("shadowwarrior" | "shadowmaster")))
                                && let Some(attachment) = crate::wire::unit_overlay_visual::asset_attachment(
                                    crate::wire::unit_overlay_visual::OverlayRecipient::Monster { id: packet.unit_id().0, spawn: unit.spawn },
                                    271,
                                )
                            {
                                net.pointer.queue_unit_overlay(crate::wire::unit_overlay_visual::OverlayCommand::Once(attachment));
                            }
                            net.maybe_restore_character_bindings();
                            // The same frame's warps, object modes and portal facts, then the
                            // portal open sound, 3D at the portal with the player as listener (`crate::portal_pick`).
                            net.pointer.on_frame(&net.wire_frame);
                            net.approach.on_frame(&net.wire_frame); // Level warps
                            net.area_voice.on_frame(&net.wire_frame);
                            // The hero's level-change warp (0x15 reassign, flag bit 0) runs the weather type selector
                            // forced (Arreat Summit: the full phase at once).
                            #[cfg(feature = "world")]
                            if hero_level_warp(&net.wire_frame, net.world.player_id) {
                                d2r_render::map_particles::rain::hero_level_warp();
                                d2r_render::map_particles::outcomes::reset_area();
                            }
                            net.portal_sounds(); // + door / stairs sounds and the portal loops
                            // The typed messages no older module reads; 0x06 / 0xB4 end the game.
                            let now_ms = net.now_ms();
                            // The onto-item command's outcome on the confirmed items.
                            if let Some(outcome) = net.wire.item_use.observe(&net.world.items, now_ms) {
                                eprintln!("clientwire: onto-item outcome {outcome:?}");
                                if let crate::wire::item_use::OntoOutcome::Confirmed { opcode: 0x28, item } = outcome {
                                    net.sounds.socket_inserted(item, &net.world.items);
                                }
                            }
                            #[cfg(feature = "world")]
                            let end = net.wire.play_step(&mut net.world, &event, &net.wire_frame, now_ms, &net.movement);
                            #[cfg(feature = "world")]
                            {
                                overhead_dirty |= receipts.after_world(&event, &mut net.wire.log, &net.world, now_ms,
                                    |id| net.movement.players.units.get(&id).map(|p| p.generation));
                            }
                            #[cfg(not(feature = "world"))]
                            let end = net.wire.session_step(&mut net.world, &event, &net.wire_frame, now_ms);
                            // Deliver before the next frame can retire or replace the caster or target.
                            if let Some(success) = net.wire.take_warlock_success() {
                                #[cfg(feature = "world")]
                                net.wire.warcry_recipients.observe_success(success, &net.world, &net.movement);
                                if let Some(local_id) = net.world.player_id {
                                    let emitter = net.movement.players.units.get(&success.owner_id)
                                        .map(|u| [f32::from(u.confirmed.x), f32::from(u.confirmed.y)]);
                                    let listener = net.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]);
                                    warlock_starts.confirmed(
                                        &mut net.sounds, success.serial, success.owner_id, success.skill_id,
                                        local_id, emitter, listener,
                                    );
                                }
                            }
                            // Deliver decoded S2C 0xEC ModMessage frames into the active ModManager.
                            for (channel_id, payload) in net.wire.take_mod_messages() {
                                #[cfg(feature = "world")]
                                let tiles = (channel_id == d2_gs::d2r::MISSILE_OUTCOMES_CHANNEL)
                                    .then(|| d2r_render::world_host::generated::with_plan(|plan| plan.origin_tiles))
                                    .flatten();
                                #[cfg(not(feature = "world"))]
                                let tiles = None;
                                if handle_missile_outcomes_mod_message(channel_id, &payload, tiles) {
                                    continue;
                                }
                                if mod_net::global_sender()
                                    .mod_for_channel(channel_id)
                                    .as_deref()
                                    == Some(mod_packets_bridge::RAGDOLL_MOD_ID)
                                {
                                    mod_packets_bridge::handle_ragdoll_s2c_payload(
                                        &mut net.world,
                                        &payload,
                                    );
                                }
                                mod_net::dispatch_s2c_message(channel_id, &payload);
                            }
                            // Recorder script only: preserve short-lived seats and point updates within this batch.
                            if let Some(m) = net.movement_script.as_mut() {
                                m.observe_imp(now_ms, net.movement.life, &net.world.monsters);
                            }
                            if let Some(end) = end {
                                eprintln!("clientwire: the server ended the game ({end:?})");
                                if server_end_notice && let Some(notice) = server_end_reason(end, refusal_expansion) {
                                    publisher.disconnect(notice);
                                }
                                return Ok(());
                            }
                            if net.wire_frame.first() == Some(&crate::wire::unit_overlays::OPCODE) {
                                let listener = net.world.position.map(|p| [f32::from(p.x), f32::from(p.y)]);
                                for cue in net.wire.take_unit_overlays() {
                                    // Play authentic CASC 0x11 overlay audio (`npc_heal` for Akara/Malah/Fara/Ormus/Jamella
                                    // town heal overlay 26; `impact_steal_life` / `impact_steal_mana` for leech overlays 151/152/168).
                                    if let Some(sound) = cue.sound {
                                        let emitter = match cue.unit {
                                            (0, id) if net.world.player_id == Some(id) => None,
                                            (1, id) => net.world.monsters.get(d2_gs::monsters::ServerUnitId(id))
                                                .map(|m| [f32::from(m.position.x), f32::from(m.position.y)]),
                                            _ => None,
                                        };
                                        net.sounds.play_unit_overlay_sound(sound, emitter, listener);
                                    }
                                    #[cfg(feature = "world")]
                                    if let Ok(attachment) = crate::wire::unit_overlay_visual::bind_overlay(
                                        &cue, &net.world, |id| net.movement.players.units.get(&id).map(|p| p.generation),
                                    ) {
                                        net.pointer.queue_unit_overlay(crate::wire::unit_overlay_visual::OverlayCommand::Once(attachment));
                                    }
                                }
                            }
                            // item 8: the state overlay cues of this frame; the shrine states hold
                            // their overlay on the unit until the state ends (`unit_overlay_visual::state_commands`).
                            // Draining also bounds the cue queue, which nothing else reads in the window client.
                            #[cfg(d2r_world_host)]
                            let overlay_cues = net.wire.take_state_overlays_with_chronicle(
                                &net.world,
                                net.movement.players.units.iter().filter(|(_, p)| p.corpse_of.is_none())
                                    .map(|(&id, p)| (id, p.generation)),
                                crate::chronicle::mask,
                            );
                            #[cfg(all(feature = "world", not(d2r_world_host)))]
                            let overlay_cues = net.wire.take_state_overlays();
                            #[cfg(feature = "world")]
                            for cue in overlay_cues {
                                let commands = crate::wire::unit_overlay_visual::state_commands(
                                    &cue, &net.world, |id| net.movement.players.units.get(&id).map(|p| p.generation),
                                );
                                if !commands.is_empty() {
                                    eprintln!("clientwire: shrine state overlay {cue:?} -> {commands:?}");
                                }
                                // state-overlays 1211: loops after the cast's classic length, linked loops kept.
                                let commands = if crate::wire::unit_overlay_visual::state_holds::on() {
                                    let cast_ms = crate::wire::unit_overlay_visual::state_holds::cue_cast_ms(&cue);
                                    net.state_holds.admit(now_ms, &cue, commands, cast_ms)
                                } else {
                                    commands
                                };
                                for command in commands {
                                    net.pointer.queue_unit_overlay(command);
                                }
                            }
                            #[cfg(feature = "world")]
                            net.queue_due_state_holds(now_ms);
                            // 2026-12-08: the NPC quest alert "!" (0x8A) held on its NPC until the interaction.
                            #[cfg(feature = "world")]
                            {
                                let alerts = net.wire.npcs.alerts();
                                for command in crate::wire::unit_overlay_visual::npc_alert_commands(
                                    &mut net.wire.npcs.alert_holds, &alerts, &net.world,
                                ) {
                                    eprintln!("clientwire: npc alert {command:?}");
                                    net.pointer.queue_unit_overlay(command);
                                }
                            }
                            // The holds in force follow the hero into a world opened later.
                            #[cfg(feature = "world")]
                            net.pointer.refresh_holds();
                            // item 6: the hirelings' equipped hand items, drawn by the monster stage
                            // (`d2r_render::map_cows::held_item`, `D2R_HIRELING_ITEM=0` off).
                            #[cfg(feature = "world")]
                            d2r_render::map_cows::held_item::publish(crate::hireling_feed::held_codes(&net.world.items));
                            // The 0x4F replies the original's trade receiver sends.
                            net.send_wire_outgoing();
                            // The 0x77 09 / 0x0A can't-carry voice (player sound 0x17) on us or the trade partner.
                            for cue in net.wire.trade.take_no_room_cues() {
                                net.trade_no_room_voice(cue);
                            }
                            // The states.txt onsound / offsound cues (`wire::state_cues`).
                            #[cfg(feature = "world")]
                            net.wire.sigil_hits.drain(&mut net.sounds);
                            for name in net.wire.take_sounds() {
                                net.sounds.play_resolved(&name);
                            }
                            net.sync_stash_page(); // The trade page follows the 0x77 state
                            // 0xB0, the server ended the game connection: no leave is written.
                            if net.movement.ended {
                                eprintln!("movement: the server ended the game (0xB0)");
                                return Ok(());
                            }
                        }
                        Ok(None) => return Ok(()),
                        Err(e) if matches!(e.kind(), io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock) => {}
                        // A Windows read timeout can return ERROR_IO_PENDING (997). Treat it as TimedOut,
                        // though socket state equivalence is uncertain. `D2R_CLIENT_IO_PENDING=0` disables this.
                        Err(e) if e.raw_os_error() == Some(997) && std::env::var(d2_gs::d2gs::IO_PENDING_OFF_ENV).map_or(true, |v| v.trim() != "0") => {
                            eprintln!("d2r-client: world read returned os error 997 (pending); treated as a read timeout");
                        }
                        Err(e) => return Err(e),
                    }
                    if !net.session.world_event_buffered() {
                        break;
                    }
                }
                // A quiet socket still has to expire an unanswered shared request.
                #[cfg(d2r_world_host)]
                shared_session::check_timeout()?;
                #[cfg(d2r_world_host)]
                if shared_session::retirement_expired(net.world.player_id, &net.world.items, Instant::now()) {
                    retirement_timeout = true;
                    break;
                }
                if stopped_ref.load(Ordering::Acquire) || publisher.is_closed() {
                    break;
                }
                if !net.session.world_event_buffered() {
                    if net.npc_binding.init_pending() && net.flush_npc_init()? {
                        net.send_wire_outgoing();
                    }
                    // town: the item service window ended the NPC interaction (cancel, Esc, 0x58 action 6 / 7).
                    if let Some(npc) = net.wire.item_slot.take_npc_close() {
                        net.close_npc(npc)?;
                    }
                    net.flush_npc_close()?;
                }
                // The window's plan collision draws the server's route (movement module note "Server route").
                // With the server's objects stamped (`movement::objects`), shared with the click path.
                let now_objects = net.now_ms();
                net.movement.set_plan_collision(actions.walk_planner(), now_objects);
                net.movement.unit_parity(now_objects);
                // A walk asked before the plan collision arrived is asked again on it (`movement`
                // module note "Server route", `D2R_PLAN_REPLAN=0` off).
                if let Some((target, run)) = net.movement.take_replan() {
                    eprintln!("move: the walk to ({}, {}) asked before the plan collision arrived is asked again at {now_objects} ms", target.x, target.y);
                    if !net.on_action(Action::Move { target, run })? {
                        return Ok(());
                    }
                }
                // The server's living units a player's path may not touch (`movement::units`).
                net.feed_units(now_objects);
                actions.set_walk_objects(net.movement.planner.clone());
                for envelope in first_action.into_iter().chain(std::iter::from_fn(|| actions.try_recv_with_ground())) {
                    let trace = envelope.point_trace;
                    if let Some(id) = trace {
                        eprintln!("move: point id={id} received player={:?} assignment={} placement={}",
                            net.world.player_id, net.movement.ground.assignment, net.movement.placement_epoch);
                    }
                    let Some((action, ground)) = envelope.for_assignment(net.world.player_id, net.movement.ground.assignment) else {
                        if let Some(id) = trace {
                            eprintln!("move: point id={id} assignment-denied");
                        }
                        continue;
                    };
                    let closing = matches!(&action, Action::Closed);
                    let running = if let Some(queued) = ground {
                        let outcome = net.on_ground_point(action, queued, actions.ground_input(), trace);
                        let receipt = outcome.as_ref().map_or(presentation::GroundWriteResult::Denied, |(_, result)| *result);
                        actions.finish_ground_write(queued.offer, receipt);
                        outcome?.0
                    } else {
                        net.on_queued_action(action, trace)?
                    };
                    if !running {
                        sent_leave = closing;
                        return Ok(());
                    }
                }
                #[cfg(feature = "world")]
                if let Some(feed) = &net.cast_feed {
                    let cues = feed.take_war_cry_travel(net.pointer.unit_overlay_world(), net.world.hud.skill_owner);
                    if net.movement.life == movement::LifeState::Alive && let Some(listener) = net.sound_listener() {
                        for cue in cues {
                            let emitter = cue.ground_hd.map(|axis| axis / d2r_game::units::HD_UNITS_PER_SUBTILE);
                            net.sounds.play_at(cue.sound, emitter, listener);
                        }
                    }
                }
                // The TravelSound of each drawn local Double Throw missile at its start (at the hero).
                #[cfg(feature = "world")]
                for sound in crate::casts::due_throw_travel(std::time::Instant::now()) {
                    if net.movement.life == movement::LifeState::Alive && let Some(at) = net.sound_listener() {
                        eprintln!("double throw: travel sound {sound}");
                        net.sounds.play_at(&sound, at, at);
                    }
                }
                // CastInput missile TravelSound / HitSound, frozen Shatter, and confirmed Hurricane loop.
                let audio_listener = net.sound_listener();
                let alive = net.movement.life == movement::LifeState::Alive;
                let hurricane = net.world.resistance.player_state(144) == Some(true);
                net.remote_whirlwind_tick(); // Other players' Whirlwind voices
                remote_wards.advance(&net.world, &net.movement.players, None, net.now_ms(), &mut net.sounds);
                net.cast_missile_sounds.drain_and_tick(
                    &mut net.sounds,
                    audio_listener,
                    alive,
                    hurricane,
                    std::time::Instant::now(),
                );
                net.tick();
                // Drain queued outbound C2S 0xEC ModMessage frames from the active ModNetSender.
                if net
                    .session
                    .d2r_profile()
                    .is_some_and(|p| p.supports(d2_gs::d2r::CAP_MOD_PROTOCOL))
                {
                    for msg in mod_net::drain_outbound_messages() {
                        match net.session.send_mod_message(msg.channel_id, &msg.payload) {
                            Ok(()) => {}
                            Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
                                eprintln!(
                                    "d2r-client mod-net: rejected invalid C2S 0xEC on channel {}: {err}",
                                    msg.channel_id
                                );
                            }
                            Err(err) => return Err(err),
                        }
                    }
                }
                // Drain queued outbound injected C2S packets via Session::send_c2s_bin.
                for injection in mod_net::drain_outbound_packet_injections() {
                    match net.session.send_c2s_bin(&injection.packet_bin) {
                        Ok(()) => {}
                        Err(err) if err.kind() == io::ErrorKind::InvalidInput => {
                            eprintln!(
                                "d2r-client mod-net: rejected invalid injected C2S 0x{:02X}: {err}",
                                injection.opcode
                            );
                        }
                        Err(err) => return Err(err),
                    }
                }
                // Refresh client-side ModWorldBridge snapshot when mods or airborne corpses are active.
                mod_packets_bridge::sync_world_snapshot(&net.world.monsters);
                #[cfg(feature = "world")]
                net.publish_chain_targets(); // Connected Chain Lightning targets
                net.pointer.advance(); // Operated objects reach mode 2 (town portals)
                net.portal_sounds(); // Door transition sounds, portal loops
                if !net.script()? {
                    return Ok(()); // The cast script sent Leave
                }
                if !net.portal_script()? {
                    return Ok(()); // The portal script sent Leave
                }
                if !net.item_script()? {
                    return Ok(()); // The item-move script sent Leave
                }
                if !net.duo_script()? {
                    return Ok(()); // The two-client script sent Leave
                }
                let weapon_set = net.ui.weapon_set().map(panel_set);
                let weapon_skills = net.weapon_skill_availability();
                let max_gold_drop = net.ui.max_gold_drop();
                let stat_point_offers = net.ui.stat_point_offers();
                let stash_attrs = confirmed_gold_attributes(&net.world.hud.attributes);
                let stash_gold_pending = net.stash_gold_transfer_pending(net.now_ms());
                let stash = net.stash_views.publish_grid_with_pending(
                    &net.stash,
                    &mut net.world.items,
                    stash_attrs.as_ref(),
                    net.stash_grid,
                    stash_gold_pending,
                );
                #[cfg(d2r_world_host)]
                let shared_negotiated = shared_enabled(net.session.d2r_profile());
                #[cfg(not(d2r_world_host))]
                let shared_negotiated = false;
                #[cfg(d2r_world_host)]
                let chronicle = if shared_negotiated {
                    if !net.session.world_event_buffered()
                        && shared_session::current().is_some_and(|(_, _, pending)| !pending)
                    {
                        crate::chronicle::restore(&mut net.session)?;
                    }
                    crate::chronicle::view()
                } else {
                    None
                };
                #[cfg(not(d2r_world_host))]
                let chronicle = None;
                #[cfg(d2r_world_host)]
                let shared_advanced = shared_negotiated && shared_session::advanced_enabled();
                #[cfg(not(d2r_world_host))]
                let shared_advanced = false;
                #[cfg(d2r_world_host)]
                let shared_bank = if stash.is_some() && shared_negotiated {
                    net.stash_views.publish_shared(shared_session::current(), &mut net.world.items, |generation, bytes, pending, limits, items| {
                        let mut bank = shared_projection::project(generation, bytes, pending, limits, items)?;
                        bank.advanced_enabled = shared_advanced;
                        Ok(bank)
                    })
                } else {
                    None
                };
                #[cfg(not(d2r_world_host))]
                let shared_bank = None;
                // Keep the server menu identity while refreshing its current level from confirmed rooms.
                let waypoint = net.waypoint_views.publish(&net.world.waypoints, crate::casts::waypoint_level(&net.world));
                // The open store (`crate::merchant_view`: confirmed stock with the bag view's names, art and hover) as
                // the vendor panel's view, with STAT_GOLDBANK (15) for its gold box; None while closed. No prices.
                let merchant = net.merchant_views.publish(&net.merchant, &mut net.world.items);
                // The open NPC menu (`crate::npc_menu_view`): original rows, store rows available; one Arc per open.
                let npc_menu = net.npc_menu_views.publish_with_deferrals(
                    &net.npc_menu,
                    crate::npc_menu_view::title_of(&net.world.monsters),
                    net.sounds.npc_talk_mode(&net.npc_menu),
                    net.npc_close_deferrals,
                );
                // Cain's Identify Items and the Resurrect row of a dead hireling (S2C 0x9B;
                // `crate::wire::npc_rows`).
                let revive_quote = net.revive_quote();
                let revive_owner = net.revive_owner();
                let revive_ticket = revive_owner.zip(revive_quote).and_then(|(owner, quote)| net.revive_ticket(owner, quote));
                let revive_waiting = revive_owner.is_some_and(|owner| net.npc_revive.waiting(owner));
                // town: the pending quest reward row of Charsi / Larzuk / Anya (`d2_gs::npc_menu::ITEM_SERVICES`).
                let item_service = net.npc_menu.open()
                    .and_then(|menu| d2_gs::npc_menu::item_service_of(menu.class, net.world.npc_menu_record.as_ref()));
                let cain_has_unid = crate::wire::npc_rows::has_unidentified_for_cain(&net.world.items);
                // ui: the classic Hire rule decides at the open; the 0x4E offers only when it cannot.
                let hire_row = net.npc_menu.open()
                    .and_then(|menu| crate::wire::npc_rows::source_hire_row(
                        menu.class, net.world.npc_menu_record.as_ref(), net.world.hud.attributes.get(&12).copied(),
                    ))
                    .unwrap_or_else(|| net.wire.has_hire_offers());
                // The act travel, Akara respec and Cain price rows of this open.
                let town_rows = net.town_rows();
                let npc_menu = net.wire.npc_rows.publish_town(
                    npc_menu, revive_quote, revive_ticket, revive_waiting, item_service, hire_row, cain_has_unid, town_rows,
                );
                // The accepted actor of the published menu.
                let npc_quest_actor = npc_menu.as_ref().and_then(|_| net.npc_binding.confirmed_key(&net.world, &net.npc_menu));
                // The smith art from the chosen Trade/Repair row (`MerchantStock::repair`) and the NPC's localized class
                // name as the shop title (`presentation::vendor_of`).
                let vendor_title = merchant.as_ref().and_then(|m| crate::npc_menu_view::title_of(&net.world.monsters)(m.npc));
                // The transaction notice of the current store open (`crate::merchant_trade`): pending item and the
                // waiting / refusal text for the vendor panel.
                // The computed store prices, sell values and Repair All cost (`presentation::vendor_prices`,
                // the button's installed tooltip text; the repair-all command carries no price and the server's charge and
                // gold balance stay authoritative; no cost while the local player id or a worn item's fact is unknown): the store
                // NPC's monstats class, the difficulty, the player's level, the complete item_reducedprices total
                // (including zero), and the quest record. Header facts: the item packets'
                // complete headers or the code-only format for Gamble previews (`crate::merchant_price_view`).
                let price_facts = net.vendor_price_facts(merchant.as_deref(), difficulty);
                let prices = net.vendor_prices.publish(
                    &net.price_feed, merchant.as_deref(), &net.world.items, price_facts, &net.price_wire,
                );
                let trade_offer = net.current_vendor_trade_actor().map(|actor| {
                    let items = &mut net.world.items;
                    let cursor = items.cursor().map(|item| (item.id, item.spawn));
                    let bag = items.view();
                    let items = bag.items.iter()
                        .filter(|item| matches!(item.location, presentation::Location::Bag { .. }))
                        .filter_map(|view| items.get(view.id).map(|item| (item.id, item.spawn)))
                        .collect();
                    presentation::VendorTradeOffer { actor, items, cursor }
                });
                let vendor_facts = presentation::VendorFacts {
                    trade_offer,
                    gold_bank: confirmed_gold(&net.world.hud.attributes, 15),
                    repair: net.merchant.repair(),
                    title: vendor_title,
                    notice: net.trade.notice(store_open(&net.merchant)),
                    prices,
                };
                let vendor = net.vendor_views.publish(merchant.as_ref(), vendor_facts);
                // The identified town NPCs (`crate::npc_pick`); one Arc per change of the list.
                let town_npcs = net.town_npcs.publish(&net.world);
                let now_ms = net.now_ms();
                // realm-live 1211: monster walks are routed on the movement lane's plan collision (objects stamped).
                net.pointer.set_planner(net.movement.planner.clone());
                net.sync_warlock_targets();
                let world_pointer = net.pointer.publish(&net.world, &town_npcs, now_ms);
                // ui: the open Horadric Cube (`crate::cube_view`: own cube page items, moves on, Transmute armed by
                // `CubeButtons::transmute_ready`); None while closed. One Arc per item revision, server open and arming.
                let transmute_ready = net.cube_buttons.transmute_ready(&net.cube_facts());
                let cube = net.cube_views.publish(&net.cube, &mut net.world.items, transmute_ready);
                let stash_cube_ready = net.cube_buttons.transmute_ready(&net.transmute_facts());
                let stash_cube = net.embedded_stash_cube_open().then(|| {
                    net.cube_views.publish_embedded(net.stash.opened().unwrap_or(0), &mut net.world.items, stash_cube_ready)
                });
                let world_identity = net.pointer.identity();
                #[cfg(feature = "world")]
                let unit_overlay_world = net.pointer.unit_overlay_world();
                #[cfg(feature = "world")]
                let warcry_snapshot = net.wire.warcry_recipients.snapshot(&net.world, &net.movement);
                #[cfg(feature = "world")]
                let world_key = (world_identity, unit_overlay_world, warcry_snapshot.clone());
                #[cfg(not(feature = "world"))]
                let world_key = world_identity;
                let world_level = net.world.current_level();
                let hero_level = crate::casts::hero_level(&net.world);
                let den_of_evil_available = net.area_voice.picks().map(|p| p[crate::presentation::level_banner::DEN_QUEST_PICK] != 0);
                let hero_town = crate::casts::hero_in_town_at(&net.world, net.movement.request_focus(now_ms)); // Use the drawn town boundary.
                let skill_delay_active = net.skill_delay_active(now_ms);
                let world_hero = crate::connected_movement::ConfirmedHero::read(&net.world, world_identity);
                #[cfg(feature = "world")]
                let world_rooms = net.world.revealed_world_rooms();
                #[cfg(not(feature = "world"))]
                let world_rooms = Vec::new();
                let confirmed_cursor = net.inventory.cursor();
                // The predicted focus path, run and life state (changes only with a request, a
                // confirmation or the life state).
                net.movement.ground.reconcile(*actions.ground_input().lock().unwrap());
                let movement_view = net.movement.view(net.started);
                let in_town = net.world.in_town() == Some(true); // Other player units (one Arc per change)
                let others_view = net.movement.players.publish_with_world(&net.world, in_town);
                // The requirement lines' player values and local id (`PlayerHud` class, attributes 12 / 0 / 2).
                let (requirement_stats, requirement_player) = (net.player_stats(), net.player);
                // Message log, portals, trade, NPC services (`crate::wire::WireView`; one Arc per change).
                net.wire.refresh_meditation_owners(&net.world);
                let wire_view = net.wire.publish_with_items(&mut net.world.items); // + trade grids
                #[cfg(feature = "world")]
                if std::mem::take(&mut overhead_dirty) {
                    overhead_rows = wire_view.overhead.iter().filter_map(|row| {
                        let owner = crate::wire::unit_overlay_visual::overhead_recipient( // + objects
                            (row.unit_type, row.unit_id), &net.world,
                            |id| net.movement.players.units.get(&id).map(|p| p.generation),
                        )?;
                        Some((owner, receipts.visible_for(owner, now_ms)?.clone()))
                    }).collect();
                    published = None;
                }
                let world = &mut net.world;
                let (mut hud, skills) = connected_skills_snapshot(world, net.skill_rules.as_ref());
                hud.stamina_potion = world.resistance.stamina_potion(); // items: the blue stamina bar
                // The local player's hireling, confirmed fields only (`presentation::hireling_of`).
                let mut hireling = presentation::hireling_of_difficulty(world, Some(expansion), Some(difficulty));
                crate::hireling_feed::apply_poison(&mut hireling, &wire_view.unit_states);
                let hireling_dead = crate::hireling_feed::dead_status(world);
                let mut pets = if crate::ruleset::d2r() {
                    crate::warlock_minions::inputs_with_states(world, &wire_view.native, &wire_view.unit_states)
                } else {
                    crate::ui::pets::inputs(&world.pets, world.player_id)
                };
                if !crate::ruleset::d2r() {
                    crate::ui::pets::apply_poison_states(&mut pets, &world.pets, world.player_id, &wire_view.unit_states);
                }
                let mut allies = crate::ui::allies::inputs(&world.party, world.player_id, &world.ally_life); // Party players
                crate::ui::allies::apply_poison_states(&mut allies, &wire_view.unit_states);
                // The server's quest values of this game and difficulty (`crate::quest_view`); one Arc per change.
                let quests = net.quest_views.publish(world);
                // The game's player roster for the Party screen (`crate::party_feed`); one Arc per roster change.
                let party_view = net.party_views.publish(world);
                let party_automap = net.wire.confirmed_automap_view(world_identity, hero_level, party_view.as_deref());
                // Character sheet resistances (`crate::resistance_feed`): unknown until the join completes and every
                // source is verified; in the key so a state or attribute change republishes.
                world.resistance.set_charm_pages(crate::mods::player_pages_handle().pages());
                let resistance_totals = world.resistance.totals(&world.hud.attributes, &world.items);
                // Advanced Stats totals from the same sources (`crate::character_stats`; memoised on the feed, item and
                // attribute revisions); in the key with the resistance totals.
                // The Advanced Stats totals with the local passives (Warmth: the server's hard
                // rank + the bonus stats, `character_stats::local_passive_totals`); the skill list is in the change key
                // through these rows.
                let stat_totals = world.resistance.advanced_totals(&world.hud.attributes, &world.items, world.hud.class, &world.skills);
                let requirement_totals = crate::item_requirements::StatTotals::for_player(&stat_totals, world, SkillSession::current(), expansion);
                // Character sheet defense (`crate::character_defense`), same sources and memo; in the key too.
                let defense_total = world.resistance.defense(&world.hud.attributes, &world.items, world.hud.class);
                // Boosted Max Life / Max Mana / Max Stamina denominators from installed tables + confirmed sources.
                let (vital_maxima, vital_max_stamina_q8) = world.resistance.vital_maxima(&world.hud.attributes, &world.items, world.hud.class);
                // These sheet calculations use LocalSkills. A charged hand has a separate item-owned rank.
                let own_hands = hud.own_hand_ids();
                let sheet_hands = world.resistance.character_hands_with_ranks(
                    &world.hud.attributes, &world.items, world.hud.class, &world.skills,
                    world.character_sheet_hands(own_hands), Some(expansion),
                    skills.as_ref().map(|s| s.effective_ranks.as_slice()),
                );
                let (attack_ratings, attack_damages) = (sheet_hands.ratings, sheet_hands.damages);
                // The local player's confirmed states (the worn colours' colour states:
                // enchant, venomclaws, ...); in the key so a state change republishes the worn colours.
                let player_states = crate::worn_colour::active_states(|s| world.resistance.player_state(s));
                let fury_form = net.fury_observer.as_ref().and_then(|observer| observer.snapshot());
                let stash_unequip_refusal = net.inventory.stash_unequip_refusal();
                let ping_ms = net.movement.round_trip_ms();
                let key = (
                    (resistance_totals, stat_totals.clone(), defense_total, vital_maxima, vital_max_stamina_q8, attack_ratings, attack_damages),
                    (hud.clone(), fury_form.as_ref().map(|form| form.ordinal), requirement_totals),
                    (world.items.revision(), confirmed_cursor, net.inventory.targeting(), net.inventory.targeting_cursor(), player_states.clone()), // + states + R51 targeting key
                    (weapon_set, weapon_skills.clone()),
                    (max_gold_drop, stat_point_offers),
                    skills.clone(),
                    (stash_publication_key(stash.as_ref(), shared_negotiated, shared_bank.as_deref()),
                     chronicle_publication_key(chronicle.as_deref()), cube.as_ref().map(Arc::as_ptr), stash_cube.as_ref().map(Arc::as_ptr), stash_unequip_refusal),
                    (hireling.as_ref().map(presentation::HirelingView::key), hireling_dead.clone()),
                    (quests.as_ref().map(Arc::as_ptr), party_view.as_ref().map(Arc::as_ptr), party_automap.clone(), net.altar_display.line()),
                    (waypoint.as_ref().map(Arc::as_ptr), (pets.clone(), allies.clone())), // + summon portraits, party players
                    (vendor.as_ref().map(Arc::as_ptr), Arc::as_ptr(&town_npcs), npc_menu.as_ref().map(Arc::as_ptr),
                     Arc::as_ptr(&world_pointer), (world_key, net.pointer.object_input.clone()), (world_level, hero_level, hero_town, skill_delay_active), world_rooms.clone(), world_hero, movement_view),
                    (Arc::as_ptr(&wire_view), Arc::as_ptr(&others_view), ping_ms, net.difficulty_scaling),
                );
                if published.as_ref() != Some(&key) {
                    let inventory = world.items.view();
                    let bag_move_births = Some(inventory.items.iter().filter_map(|view| {
                        let player = world.player_id?;
                        let item = world.items.get(view.id)?;
                        crate::inventory_actions::BagBirth::read(player, item)
                    }).collect());
                    let belt = world.items.belt_view();
                    let extra_pages = Some(world.items.extra_page_views()).filter(|pages| !pages.is_empty()).map(Arc::from);
                    // The change key covers the hud, item revision, stat totals and active hireling;
                    // the price wire's header facts (affixes, item format) change with the same item packets.
                    let item_requirements = net.requirement_views.publish_with_totals(
                        net.rules.as_ref(),
                        &world.items,
                        requirement_player,
                        requirement_stats,
                        requirement_totals,
                        Some(expansion),
                        hireling.as_ref(),
                        &|l| net.price_wire.header(l),
                    );
                    let ground_items = crate::ground_pick::ground_items(&world.items);
                    #[cfg(d2r_world_host)]
                    let loot_facts = connected_loot_facts(world, &ground_items, difficulty);
                    publisher.publish(Snapshot {
                        fury_form,
                        hud,
                        stat_point_offers,
                        hand_arrivals: inventory.hand_arrivals(&world.items),
                        equip_arrivals: inventory.equip_arrivals(&world.items),
                        stash_unequip_refusal,
                        inventory: Some(inventory),
                        bag_belt_cursor_empty: confirmed_cursor == d2_gs::item_commands::Cursor::Empty,
                        bag_move_births,
                        gold: confirmed_gold(&world.hud.attributes, 14),
                        weapon_set,
                        belt: Some(belt),
                        cursor_item: world.items.confirmed_cursor_view(confirmed_cursor),
                        equipment_frame: crate::inventory_actions::EquipmentFrame::capture(
                            world.player_id, confirmed_cursor, &world.items, weapon_set,
                        ).map(Arc::new),
                        bag_drop_birth: world.player_id.and_then(|player| {
                            crate::inventory_actions::CursorBirth::capture(player, confirmed_cursor, &world.items)
                        }),
                        item_targeting: net.inventory.targeting().map(|item| item.0),
                        item_targeting_cursor: net.inventory.targeting_cursor(),
                        // No unit command or world pick names a target in this loop yet, so no title is drawn.
                        target: None,
                        max_gold_drop,
                        skills: skills.map(Arc::new),
                        // Some only while the server keeps the stash open (module note).
                        stash_clicks: stash.as_ref().filter(|_| !shared_negotiated).map(|view| {
                            view.items.iter().filter_map(|drawn| {
                                let player = world.player_id?;
                                let item = world.items.get(drawn.id)?;
                                crate::inventory_actions::StashClick::displayed(player, view.opened, item, drawn.location)
                            }).collect()
                        }),
                        stash,
                        shared_negotiated,
                        stash_bag_rows: net.session.mod_manifest().is_some_and(d2_gs::d2r::ModManifest::offers_bag_rows),
                        stash_advanced: shared_advanced,
                        shared_bank,
                        extra_pages,
                        chronicle,
                        // ui: Some only while the server keeps the cube open (0x77 21; `crate::cube_view`).
                        cube,
                        stash_cube,
                        difficulty: Some(difficulty),
                        difficulty_scaling: net.difficulty_scaling,
                        expansion: Some(expansion),
                        resistance_totals,
                        stat_totals,
                        defense_total,
                        vital_maxima,
                        vital_max_stamina_q8,
                        attack_ratings,
                        attack_damages,
                        hireling: hireling.map(Arc::new),
                        hireling_dead,
                        // The player roster (0x5B ..); None before the local player is known.
                        party: party_view,
                        party_automap,
                        // Raw server quest values (0x28 / 0x52 / 0x5D / 0x50); None until the first one.
                        quests,
                        // altar-display 1211: another player's altar operation, display only.
                        altar_display: net.altar_display.line(),
                        // Some only while the server keeps a waypoint menu open (0x63; `crate::waypoint_view`).
                        waypoint,
                        // Some only while a store the client asked for is open (`d2_gs::merchant`).
                        vendor,
                        // Some only while the server's NPC interaction menu is open (`d2_gs::npc_menu`).
                        npc_menu,
                        npc_quest_actor,
                        // No world view draws unit bounds in this loop yet, so the world click path has no candidates.
                        world_picks: None,
                        // Publish the pointer snapshot and server world before opening the world host.
                        world_pointer: Some(world_pointer),
                        // automap: the ground items of the same item state (the item revision in the change key
                        // covers them); pickable only with a frame's drawn boxes (`crate::ground_pick`).
                        ground_items: Some(Arc::new(ground_items)),
                        #[cfg(d2r_world_host)]
                        loot_facts: Some(Arc::new(loot_facts)),
                        world_identity,
                        #[cfg(feature = "world")]
                        unit_overlay_world,
                        #[cfg(feature = "world")]
                        warcry_recipients: warcry_snapshot,
                        #[cfg(feature = "world")]
                        overhead_rows: Arc::clone(&overhead_rows),
                        object_input: net.pointer.object_input.clone(),
                        world_level,
                        hero_level,
                        den_of_evil_available,
                        hero_town,
                        skill_delay_active,
                        weapon_skills: Some(weapon_skills),
                        world_hero,
                        world_rooms,
                        // The colour inputs of the local and the other players' worn items (before `others` moves the view).
                        worn_colours: Some(Arc::new({
                            let mut wc = crate::worn_colour::worn_colours(&world.items, &|l| net.price_wire.header(l),
                                &|id| if world.player_id == Some(id) { player_states.clone() } else { crate::worn_colour::unit_states(&wire_view.unit_states, id) }, // round 5 HOOK: states (others: clientwire's unit state store)
                                world.player_id.into_iter().chain(others_view.units.iter().map(|(u, _)| u.id)));
                            #[cfg(feature = "world")]
                            for d in &others_view.decoys {
                                let key = d2r_render::world_frame::unit_overlay::DECOY_OTHER_ID_BIT | d.monster_id;
                                let mut entry = d.owner_id.and_then(|o| wc.get(&o)).cloned().unwrap_or_default();
                                // Carry state 119 (`shadowwarrior`) +
                                // confirmed server monster states (e.g. `159 fade`, `1` freeze, `2` poison) so `equip_tint`
                                // applies the dark ghostly `ColorTransform_072` (73) shadow tint even if the owner is naked.
                                if d.class == 6 {
                                    let mut states: Vec<u32> = wire_view
                                        .unit_states
                                        .iter()
                                        .find(|((t, id), _)| *t == 1 && *id == d.monster_id)
                                        .map(|(_, s)| s.iter().copied().map(u32::from).collect())
                                        .unwrap_or_default();
                                    if !states.contains(&119) {
                                        states.push(119);
                                    }
                                    if entry.is_empty() {
                                        entry.push((String::new(), crate::worn_colour::WornColour { unit_states: states, ..Default::default() }));
                                    } else {
                                        for (_, item) in &mut entry {
                                            item.unit_states = states.clone();
                                        }
                                    }
                                }
                                if !entry.is_empty() {
                                    wc.insert(key, entry);
                                }
                            }
                            wc
                        })),
                        movement: Some(net.movement.with_settlement_observation(movement_view)),
                        others: Some(others_view),
                        local_worn_revision: world.items.revision(),
                        local_worn: world.player_id.map(|id| movement::others::worn_of(&world.items, id)),
                        item_requirements,
                        // Identified town NPCs for the non-combat pointer path (`crate::npc_pick`); empty outside town.
                        town_npcs,
                        wire: {
                            #[cfg(feature = "world")]
                            {
                                let cloak_active = player_states.contains(&153)
                                    || wire_view.unit_states.iter().any(|(_, s)| s.contains(&153));
                                d2r_render::map_environment::set_cloak_of_shadows(cloak_active);
                            }
                            Some(wire_view)
                        },
                        pets: Arc::new(pets),
                        allies: Arc::new(allies),
                        ping_ms,
                    });
                    published = Some(key);
                }
            }
            net.session.send(Command::Leave)?;
            sent_leave = true;
            #[cfg(d2r_world_host)]
            if retirement_timeout {
                return Err(io::Error::new(io::ErrorKind::TimedOut,
                    "Shared stash deposit confirmed but the backpack item did not retire. Rejoin to refresh inventory."));
            }
            Ok(())
            })();
            #[cfg(feature = "world")]
            {
                d2r_render::map_environment::set_cloak_of_shadows(false);
                if let Some(feed) = &net.cast_feed {
                    feed.clear_druid();
                }
            }
            // An open game's save after the leave (`crate::open_game`); a realm game returns at once
            if !native_realm {
                crate::open_game::drain_after_leave(&mut net.session, &mut net.wire_frame);
            }
            if result.is_ok() || sent_leave {
                crate::realm_proof::finish_quic_leave(&mut net.session);
            }
            result.map(|()| sent_leave)
        }
    }
}

/// A native realm owns the character. Never dispatch its frames to a local save sink.
fn observe_save_frame(native_realm: bool, frame: &[u8]) -> io::Result<()> {
    if !native_realm {
        crate::open_game::observe(frame);
    } else if frame.first() == Some(&crate::open_game::SAVE_PART) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "unexpected save transfer on a D2R realm"));
    }
    Ok(())
}

/// tcpip-mp 1212: set by `main` for a `realm ... --test-drivers` launch. The embedded world's network
/// (`attached_network`) then arms the unattended test drivers (`D2R_DUO_SCRIPT` among them) like `play` does;
/// without the flag it arms none.
pub static REALM_TEST_DRIVERS: AtomicBool = AtomicBool::new(false);

/// True only for a presented game closed by the player after both sides succeeded.
pub fn run(session: Session, world: ClientWorld, test_drivers: bool) -> Result<bool, Box<dyn std::error::Error>> {
    #[cfg(d2r_world_host)]
    let _missile_outcomes = attached_network::MissileOutcomesSessionGuard::from_manifest(session.mod_manifest());
    let (network, presenter, config) = PlayNetwork::prepare(&session)?;
    let stopped = AtomicBool::new(false);
    let task = network.task_with_leave(session, world, test_drivers, &stopped);
    std::thread::scope(|scope| {
        let network = scope.spawn(task);
        let shared = presenter.shared;
        let ui = crate::presentation::window::run_with_exit(shared.clone(), presenter.actions, config, false);
        eprintln!("d2r-client: window closed (startup shutdown trace)");
        crate::exit::mark("presentation returned");
        stopped.store(true, Ordering::Release);
        let transport = network.join().map_err(|_| io::Error::other("network thread panicked"))?;
        eprintln!("d2r-client: network thread joined (startup shutdown trace)");
        crate::exit::mark("session thread joined");
        let played = ui?;
        let sent_leave = transport?;
        Ok(direct_exit_confirmed(played, sent_leave, shared.end_reason().is_none()))
    })
}

#[cfg(feature = "world")]
pub(crate) fn convert_missile_outcomes(
    batch: &[d2_gs::missile_outcomes::MissileOutcome],
    tiles: [i32; 2],
) -> Vec<d2r_render::map_particles::outcomes::ClientOutcomeEvent> {
    use d2_gs::missile_outcomes::MissileOutcome;
    use d2r_render::map_particles::outcomes::{ClientOutcomeEvent, OwnerRef};

    let to_plan = |x: f32, y: f32| {
        d2r_render::object_pick::actors::act_to_plan_hd(crate::world_feed::ground_hd([x, y]), tiles)
    };
    let mut converted = Vec::with_capacity(batch.len());
    for &outcome in batch {
        let ev = match outcome {
            MissileOutcome::Launch {
                guid,
                owner_kind,
                owner_guid,
                skill_id,
                missile_id,
                origin: (ox, oy),
                dir_q12: (dx_q12, dy_q12),
                pierce_budget,
            } => {
                let origin_hd = to_plan(f32::from(ox), f32::from(oy));
                let dx = f32::from(dx_q12) / 4096.0;
                let dy = f32::from(dy_q12) / 4096.0;
                let tip_hd = to_plan(f32::from(ox) + dx, f32::from(oy) + dy);
                let raw_dir = [tip_hd[0] - origin_hd[0], tip_hd[1] - origin_hd[1]];
                let len = raw_dir[0].hypot(raw_dir[1]);
                let dir_hd = if len > 1e-6 && len.is_finite() {
                    [raw_dir[0] / len, raw_dir[1] / len]
                } else {
                    [0.0, 0.0]
                };
                ClientOutcomeEvent::Launch {
                    guid,
                    owner: OwnerRef { kind: owner_kind, id: owner_guid },
                    skill_id,
                    missile_id,
                    origin_hd,
                    dir_hd,
                    pierce_budget,
                }
            }
            MissileOutcome::Contact { guid, target_kind, target_guid, cell: (cx, cy), flags } => {
                ClientOutcomeEvent::Contact {
                    guid,
                    target: OwnerRef { kind: target_kind, id: target_guid },
                    cell_hd: to_plan(f32::from(cx), f32::from(cy)),
                    flags,
                }
            }
            MissileOutcome::RetireWall { guid, cell: (cx, cy) } => {
                ClientOutcomeEvent::RetireWall {
                    guid,
                    cell_hd: to_plan(f32::from(cx), f32::from(cy)),
                }
            }
        };
        converted.push(ev);
    }
    converted
}

pub(crate) fn handle_missile_outcomes_mod_message(
    channel_id: u16,
    payload: &[u8],
    tiles: Option<[i32; 2]>,
) -> bool {
    if channel_id != d2_gs::d2r::MISSILE_OUTCOMES_CHANNEL {
        return false;
    }
    let batch = match d2_gs::missile_outcomes::decode_batch(payload) {
        Ok(batch) => batch,
        Err(err) => {
            crate::diag::emit_stderr(
                crate::diag::Category::Net,
                crate::diag::Level::Warn,
                &format!("missile outcomes decode failed on channel 0x{channel_id:04X}: {err}"),
            );
            return true;
        }
    };
    #[cfg(feature = "world")]
    if let Some(tiles) = tiles {
        let converted = convert_missile_outcomes(&batch, tiles);
        d2r_render::map_particles::outcomes::push_events(&converted);
    }
    #[cfg(not(feature = "world"))]
    let _ = (batch, tiles);
    true
}

#[cfg(test)]
pub(crate) fn missile_outcomes_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod missile_outcomes_tests {
    use super::*;
    use d2_gs::d2r::{MISSILE_OUTCOMES_CHANNEL, WIDE_STATES_CHANNEL, decode_mod_message};
    use d2_gs::missile_outcomes::{
        FLAG_LANDED, FLAG_PIERCED, MissileOutcome, OWNER_MONSTER, OWNER_PLAYER, encode_batch_frames,
    };

    #[test]
    fn missile_outcomes_mod_message_consumes_reserved_channel_and_ignores_others() {
        let _lock = missile_outcomes_test_lock();
        let frames = encode_batch_frames(&[MissileOutcome::RetireWall { guid: 42, cell: (5100, 5200) }]);
        let (channel_id, payload) = decode_mod_message(&frames[0]).unwrap();
        assert_eq!(channel_id, MISSILE_OUTCOMES_CHANNEL);
        assert!(handle_missile_outcomes_mod_message(channel_id, &payload, None));
        assert!(handle_missile_outcomes_mod_message(MISSILE_OUTCOMES_CHANNEL, &[], None));
        assert!(handle_missile_outcomes_mod_message(MISSILE_OUTCOMES_CHANNEL, &[99, 1, 2], None));
        assert!(!handle_missile_outcomes_mod_message(1, &payload, None));
        assert!(!handle_missile_outcomes_mod_message(WIDE_STATES_CHANNEL, &payload, None));
    }

    #[cfg(feature = "world")]
    #[test]
    fn missile_outcomes_mod_message_transforms_and_routes_events_into_outcomes() {
        let _lock = missile_outcomes_test_lock();
        use d2r_render::map_particles::outcomes::{self, ClientOutcomeEvent, FlightMeta, OwnerRef};

        let tiles = [120, 85];
        let to_plan = |x: f32, y: f32| {
            d2r_render::object_pick::actors::act_to_plan_hd(crate::world_feed::ground_hd([x, y]), tiles)
        };
        let ox = 5120u16;
        let oy = 6240u16;
        let dx_q12 = 3072i16;
        let dy_q12 = -2700i16;
        let launch = MissileOutcome::Launch {
            guid: 777,
            owner_kind: OWNER_PLAYER,
            owner_guid: 55,
            skill_id: 22,
            missile_id: 77,
            origin: (ox, oy),
            dir_q12: (dx_q12, dy_q12),
            pierce_budget: 2,
        };
        let contact = MissileOutcome::Contact {
            guid: 777,
            target_kind: OWNER_MONSTER,
            target_guid: 901,
            cell: (ox + 6, oy - 5),
            flags: FLAG_LANDED | FLAG_PIERCED,
        };
        let wall = MissileOutcome::RetireWall {
            guid: 777,
            cell: (ox + 12, oy - 10),
        };
        let zero_dir = MissileOutcome::Launch {
            guid: 778,
            owner_kind: OWNER_PLAYER,
            owner_guid: 55,
            skill_id: 22,
            missile_id: 77,
            origin: (ox, oy),
            dir_q12: (0, 0),
            pierce_budget: 0,
        };

        let converted = convert_missile_outcomes(&[launch, contact, wall, zero_dir], tiles);
        assert_eq!(converted.len(), 4);

        let expected_origin = to_plan(f32::from(ox), f32::from(oy));
        let expected_tip = to_plan(
            f32::from(ox) + f32::from(dx_q12) / 4096.0,
            f32::from(oy) + f32::from(dy_q12) / 4096.0,
        );
        let raw = [expected_tip[0] - expected_origin[0], expected_tip[1] - expected_origin[1]];
        let raw_len = raw[0].hypot(raw[1]);
        let expected_dir = [raw[0] / raw_len, raw[1] / raw_len];

        let (origin_hd, dir_hd) = match converted[0] {
            ClientOutcomeEvent::Launch { guid, owner, skill_id, missile_id, origin_hd, dir_hd, pierce_budget } => {
                assert_eq!(guid, 777);
                assert_eq!(owner, OwnerRef { kind: OWNER_PLAYER, id: 55 });
                assert_eq!(skill_id, 22);
                assert_eq!(missile_id, 77);
                assert_eq!(pierce_budget, 2);
                assert_eq!(origin_hd, expected_origin);
                let dot = dir_hd[0] * expected_dir[0] + dir_hd[1] * expected_dir[1];
                assert!(dot > 0.999, "expected aligned normalized dir_hd, got dot={dot}");
                let len = dir_hd[0].hypot(dir_hd[1]);
                assert!((len - 1.0).abs() < 1e-5, "expected unit dir_hd, got len={len}");
                (origin_hd, dir_hd)
            }
            other => panic!("expected Launch, got {other:?}"),
        };
        assert_eq!(
            converted[1],
            ClientOutcomeEvent::Contact {
                guid: 777,
                target: OwnerRef { kind: OWNER_MONSTER, id: 901 },
                cell_hd: to_plan(f32::from(ox + 6), f32::from(oy - 5)),
                flags: FLAG_LANDED | FLAG_PIERCED,
            }
        );
        assert_eq!(
            converted[2],
            ClientOutcomeEvent::RetireWall {
                guid: 777,
                cell_hd: to_plan(f32::from(ox + 12), f32::from(oy - 10)),
            }
        );
        assert!(matches!(converted[3], ClientOutcomeEvent::Launch { dir_hd, .. } if dir_hd == [0.0, 0.0]));

        let frames = encode_batch_frames(&[launch, contact, wall]);
        assert_eq!(frames.len(), 1);
        let (channel_id, payload) = decode_mod_message(&frames[0]).unwrap();
        assert_eq!(channel_id, MISSILE_OUTCOMES_CHANNEL);

        outcomes::set_active(true);
        outcomes::set_local_player(Some(55));
        assert!(handle_missile_outcomes_mod_message(channel_id, &payload, Some(tiles)));
        outcomes::tick(10.0);

        let speed = 25.0f32;
        let handle = outcomes::register_flight(FlightMeta {
            owner: OwnerRef { kind: OWNER_PLAYER, id: 55 },
            skill_id: 22,
            missile_id: 77,
            origin_hd,
            dir_hd,
            speed_hd_per_s: speed,
            born_s: 10.0,
            life_s: 2.0,
        })
        .expect("active outcomes must register flight");
        let pos_at = |age: f32| [origin_hd[0] + dir_hd[0] * speed * age, 1.5, origin_hd[1] + dir_hd[1] * speed * age];
        let due = outcomes::poll(handle, 1.5, &pos_at);
        assert_eq!(due.len(), 2);
        assert!(due[0].landed && due[0].pierced && !due[0].stopped && !due[0].wall);
        assert_eq!(due[0].target, Some(OwnerRef { kind: OWNER_MONSTER, id: 901 }));
        assert!(due[1].wall && due[1].stopped && due[1].target.is_none());

        outcomes::reset_area();
        assert!(outcomes::is_active());
        assert!(outcomes::poll(handle, 1.6, &pos_at).is_empty());
        outcomes::set_active(false);
    }
}

fn direct_exit_confirmed(played: bool, sent_leave: bool, clean: bool) -> bool {
    played && sent_leave && clean
}

#[test]
fn direct_close_racing_a_remote_end_is_not_a_local_leave() {
    // EOF and server termination can return Ok without publishing a reason.
    // The window may have recorded the user's intent just before that.
    assert!(!direct_exit_confirmed(true, false, true));
    assert!(!direct_exit_confirmed(true, false, false));
    assert!(!direct_exit_confirmed(false, true, true));
    assert!(!direct_exit_confirmed(true, true, false));
    assert!(direct_exit_confirmed(true, true, true));
}

/// How a written Leap / Leap Attack is drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
enum LeapDraw {
    /// The skill's own clip without a drawn flight (not a leap, off, refused, or no server point yet).
    Cast,
    /// The flight to this landing (sub-tiles).
    Flight([f32; 2]),
    /// A Leap Attack in melee reach: the server's Attack (0) swing in place.
    MeleeAttack,
}

fn leap_melee_attack_on() -> bool {
    std::env::var("D2R_LEAP_MELEE_ATTACK").map_or(true, |v| v.trim() != "0")
}

/// `D2R_LEAP=0` turns the drawn Leap / Leap Attack flight off (the hero then stays at the server's point).
fn leap_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_LEAP").map_or(true, |v| v.trim() != "0"))
}

impl Network {
    /// The Grim Ward totem point of a corpse cast: the corpse's point moved to the nearest cell whose
    /// cross holds no unit presence (classic client do 41, `grim_ward_spot`). None: not Grim Ward, off, or no
    /// clear cell (the corpse's point is kept).
    fn grim_ward_spot(&self, planned: &crate::casts::PlannedCast) -> Option<[f32; 2]> {
        use grim_ward_spot::{Presence, monster_presence, presence_cells, free_spot};
        if planned.skill != grim_ward_spot::GRIM_WARD || !grim_ward_spot::on()
            || !matches!(planned.command.target, d2_gs::skill_casts::CastTarget::Unit { .. }) {
            return None;
        }
        let cell = |p: d2_gs::d2gs::Position| (i32::from(p.x), i32::from(p.y));
        let hero = self.world.position.map(|p| (cell(p), Presence::Small));
        let players = self.movement.players.units.values()
            .filter(|u| Some(u.id) != self.world.player_id && u.life == movement::others::OtherLife::Alive && u.corpse_of.is_none())
            .map(|u| (cell(u.confirmed), Presence::Small));
        let monsters = self.world.monsters.units().filter(|u| u.alive())
            .map(|u| (cell(u.position), monster_presence(u.class.size_x, u.class.pet_presence, u.class.base_class)));
        let occupied = presence_cells(hero.into_iter().chain(players).chain(monsters));
        let start = (planned.target_subtile[0] as i32, planned.target_subtile[1] as i32);
        let (x, y) = free_spot(start, &occupied)?;
        if (x, y) != start {
            eprintln!("grim ward spot: corpse point {start:?} -> free cell ({x}, {y}) (client do 41 GetFreeCoordinates, size 2, mask 0x1000)");
        }
        Some([x as f32, y as f32])
    }
}

/// Strict living-hireling gate for `Shift+1..4` / `Shift+RMB` belt potion feed
/// (`D2R_MERC_POTION_GUARD=0` disables). Never sends `0x26 bUseOnMerc=1` when no hireling exists,
/// when confirmed life or life% is 0, when the monster unit is dead, or when the monster unit is absent
/// with no positive life confirmed.
pub(crate) fn hireling_alive_for_potion(
    hireling: Option<&crate::presentation::HirelingView>,
    monster_alive: Option<bool>,
) -> bool {
    let Some(h) = hireling else { return false };
    if h.life[0] == Some(0) || h.life_percent == Some(0) {
        return false;
    }
    match monster_alive {
        Some(false) => false,
        Some(true) => true,
        None => h.life[0].is_some_and(|hp| hp > 0) || h.life_percent.is_some_and(|pct| pct > 0),
    }
}

/// The hero's full-bag chat line "<name> says: <line>" for the voice `key`, after the `ui.subtitle` hooks.
fn full_bag_chat_line(
    hooks: &d2_mod::HookRegistry,
    format: Option<&str>,
    name: &str,
    key: Option<&str>,
    vo_text: Option<&str>,
) -> Option<String> {
    crate::hero_speech::subtitle_line(hooks, format, name, key, vo_text)
}

#[cfg(test)]
mod full_bag_subtitle_tests {
    use super::full_bag_chat_line;
    use d2_mod::hooks::UiSubtitle;
    use d2_mod::{HookFlow, HookRegistry, Phase};

    const FORMAT: Option<&str> = Some("%s says: %s");

    #[test]
    fn without_a_hook_the_line_is_the_speaker_format() {
        let hooks = HookRegistry::new();
        assert_eq!(
            full_bag_chat_line(&hooks, FORMAT, "Liz", Some("sor_overburdened"), Some("I am overburdened.")).as_deref(),
            Some("Liz says: I am overburdened.")
        );
        assert_eq!(full_bag_chat_line(&hooks, FORMAT, "Liz", None, Some("x")), None);
    }

    #[test]
    fn a_hook_sees_the_voice_key_and_may_rewrite_or_drop_the_line() {
        let hooks = HookRegistry::new();
        hooks.register::<UiSubtitle, _>("t", Phase::Before, 0, |p| {
            assert_eq!(p.voice_key.as_deref(), Some("sor_overburdened"));
            assert_eq!(p.speaker.as_deref(), Some("Liz"));
            p.text.push_str(" (really)");
            HookFlow::Continue
        });
        assert_eq!(
            full_bag_chat_line(&hooks, FORMAT, "Liz", Some("sor_overburdened"), Some("I am overburdened.")).as_deref(),
            Some("Liz says: I am overburdened. (really)")
        );
        let cancel = HookRegistry::new();
        cancel.register::<UiSubtitle, _>("t", Phase::Before, 0, |_| HookFlow::Cancel);
        assert_eq!(full_bag_chat_line(&cancel, FORMAT, "Liz", Some("sor_overburdened"), Some("I am overburdened.")), None);
    }
}

fn chest_check_detail(pressed: Option<crate::stash_pick::ObjectKey>, live: Option<(u16, u8, [f32; 2])>) -> String {
    match pressed {
        Some(key) => match live {
            Some((rec, mode, pt)) if mode != 0 => format!("gate chest: server operate response: container rec={rec} guid={} at {pt:?} mode {mode}", key.guid),
            Some((rec, mode, pt)) => format!("gate chest: no server operate response: container rec={rec} guid={} at {pt:?} still mode {mode}", key.guid),
            None => format!("gate chest: no server operate response: container guid={} is no longer live", key.guid),
        },
        None => "gate chest: no container was pressed (none in AOI)".into(),
    }
}

#[cfg(test)]
mod player_state_tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn hero_level_warp_is_the_own_reassign_with_flag_bit_0() {
        use d2_gs::d2gs_messages::{ServerMessage, s2c};
        let frame = |unit_type, unit_id, reassign| ServerMessage::Reassign(s2c::Reassign { unit_type, unit_id, x: 5000, y: 5100, reassign }).encode();
        assert!(hero_level_warp(&frame(0, 7, 1), Some(7)));
        assert!(!hero_level_warp(&frame(0, 7, 0), Some(7)), "flag clear");
        assert!(!hero_level_warp(&frame(0, 8, 1), Some(7)), "another player");
        assert!(!hero_level_warp(&frame(1, 7, 1), Some(7)), "a monster");
        assert!(!hero_level_warp(&frame(0, 7, 1), None), "before the assignment");
        assert!(!hero_level_warp(&[0x09, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0], Some(7)));
    }

    #[test]
    fn confirmed_zero_gold_defaults_after_level_stat_arrives() {
        let empty = BTreeMap::new();
        assert_eq!(confirmed_gold(&empty, 14), None, "before stats arrive: unknown");
        assert_eq!(confirmed_gold(&empty, 15), None);

        let mut attrs = BTreeMap::new();
        attrs.insert(12, 1); // STAT_LEVEL confirmed; server omits 0-valued gold stats 14 & 15
        assert_eq!(confirmed_gold(&attrs, 14), Some(0));
        assert_eq!(confirmed_gold(&attrs, 15), Some(0));
        let norm = confirmed_gold_attributes(&attrs);
        assert_eq!((norm.get(&14).copied(), norm.get(&15).copied()), (Some(0), Some(0)));

        attrs.insert(14, 1234);
        assert_eq!(confirmed_gold(&attrs, 14), Some(1234));
        assert_eq!(confirmed_gold(&attrs, 15), Some(0));
    }

    #[test]
    fn weapon_swap_queues_while_busy_and_retries_unanswered_swap() {
        let mut ui = UiCommandGuard::new();
        ui.set_player(7);
        ui.set_expansion(true);
        ui.on_load_complete();
        let mut swap = WeaponSwapState::default();

        // While inventory or belt is busy, queue the swap instead of dropping it, then flush on clear.
        assert_eq!(swap.request(&mut ui, WeaponSet::Two, true, 100), Ok(None));
        assert!(swap.is_queued());
        assert_eq!(swap.flush(&mut ui, true, 120), Ok(None));
        assert_eq!(swap.flush(&mut ui, false, 150), Ok(Some(UiCommand::SwapWeaponSets)));
        swap.note_sent(&ui, 150);
        assert!(!swap.is_queued());

        // Rapid repeat click within RTT queues without cancelling; once 0x97 confirms Set II, flush is a no-op (no double toggle).
        assert_eq!(swap.request(&mut ui, WeaponSet::Two, false, 200), Ok(None));
        assert!(swap.is_queued());
        ui.on_server_packet(ServerUiPacket::WeaponSwitch);
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::Second));
        assert_eq!(swap.flush(&mut ui, false, 220), Ok(None));
        assert!(!swap.is_queued());
        assert_eq!(ui.pending(), None);

        // If the server silently ignores 0x60 during cast/hit recovery, retry after WEAPON_SWAP_RETRY_MS instead of locking out 2s.
        assert_eq!(swap.request(&mut ui, WeaponSet::One, false, 1000), Ok(Some(UiCommand::SwapWeaponSets)));
        swap.note_sent(&ui, 1000);
        assert_eq!(swap.request(&mut ui, WeaponSet::One, false, 1100), Ok(None));
        assert_eq!(swap.flush(&mut ui, false, 1349), Ok(None));
        assert_eq!(swap.flush(&mut ui, false, 1350), Ok(Some(UiCommand::SwapWeaponSets)));
        swap.note_sent(&ui, 1350);

        // A queued swap also survives while another UI command (e.g. stat spend) awaits confirmation.
        ui.on_server_packet(ServerUiPacket::WeaponSwitch);
        assert_eq!(ui.weapon_set(), Some(ActiveWeaponSet::First));
        ui.on_attribute(d2_gs::ui_commands::stat::STAT_POINTS, 5);
        ui.on_attribute(d2_gs::ui_commands::stat::STRENGTH, 10);
        assert!(ui.spend_stat_point(d2_gs::ui_commands::SpendableStat::Strength, 2000).is_ok());
        assert_eq!(swap.request(&mut ui, WeaponSet::Two, false, 2010), Ok(None));
        assert_eq!(swap.flush(&mut ui, false, 2050), Ok(None));
        ui.on_attribute(d2_gs::ui_commands::stat::STAT_POINTS, 4);
        ui.on_attribute(d2_gs::ui_commands::stat::STRENGTH, 11);
        assert_eq!(swap.flush(&mut ui, false, 2060), Ok(Some(UiCommand::SwapWeaponSets)));
    }

    #[test]
    fn stash_gold_pair_waits_for_both_balances_and_expires_safely() {
        let mut pair = StashGoldPairState::default();
        // Order A: STAT_GOLD arrives before STAT_GOLDBANK -> no extra wait after bank confirms.
        pair.on_started(Some(50_000));
        pair.on_carried_updated(40_000);
        pair.on_bank_confirmed(100);
        assert!(!pair.awaiting(100));

        // Order B: STAT_GOLDBANK arrives before STAT_GOLD -> waits until STAT_GOLD arrives.
        pair.on_started(Some(40_000));
        pair.on_bank_confirmed(200);
        assert!(pair.awaiting(200));
        assert!(pair.awaiting(449));
        pair.on_carried_updated(30_000);
        assert!(!pair.awaiting(210));

        // Safety expiry if server omits STAT_GOLD.
        pair.on_started(Some(30_000));
        pair.on_bank_confirmed(500);
        assert!(pair.awaiting(749));
        pair.tick(750);
        assert!(!pair.awaiting(750));
    }

    #[test]
    fn merc_potion_guard_blocks_dead_missing_or_zero_life_hireling() {
        use crate::presentation::HirelingView;

        assert!(!hireling_alive_for_potion(None, None), "no hireling -> refused");
        assert!(!hireling_alive_for_potion(None, Some(true)), "no hireling view -> refused");

        let alive_merc = HirelingView {
            unit: 42,
            life: [Some(800), Some(1000)],
            life_percent: Some(80),
            ..Default::default()
        };
        assert!(hireling_alive_for_potion(Some(&alive_merc), Some(true)));
        assert!(hireling_alive_for_potion(Some(&alive_merc), None), "alive via positive HP even if out of monster view");
        assert!(!hireling_alive_for_potion(Some(&alive_merc), Some(false)), "dead monster unit -> refused");

        let zero_hp = HirelingView { unit: 42, life: [Some(0), Some(1000)], life_percent: Some(80), ..Default::default() };
        assert!(!hireling_alive_for_potion(Some(&zero_hp), Some(true)), "0 HP -> refused");

        let zero_pct = HirelingView { unit: 42, life: [Some(500), Some(1000)], life_percent: Some(0), ..Default::default() };
        assert!(!hireling_alive_for_potion(Some(&zero_pct), Some(true)), "0% life -> refused");

        let unconfirmed_despawned = HirelingView { unit: 42, life: [None, None], life_percent: None, ..Default::default() };
        assert!(!hireling_alive_for_potion(Some(&unconfirmed_despawned), None), "despawned with unknown life -> refused");
        assert!(hireling_alive_for_potion(Some(&unconfirmed_despawned), Some(true)), "alive monster unit -> allowed");
    }

    #[test]
    fn chest_check_detail_reports_actual_presses_and_skips_unpressed_attempts() {
        let key = crate::stash_pick::ObjectKey { guid: 67, generation: 1 };
        assert_eq!(
            chest_check_detail(Some(key), Some((430, 2, [3685.0, 5085.0]))),
            "gate chest: server operate response: container rec=430 guid=67 at [3685.0, 5085.0] mode 2",
        );
        assert_eq!(
            chest_check_detail(Some(key), Some((430, 0, [3685.0, 5085.0]))),
            "gate chest: no server operate response: container rec=430 guid=67 at [3685.0, 5085.0] still mode 0",
        );
        assert_eq!(
            chest_check_detail(Some(key), None),
            "gate chest: no server operate response: container guid=67 is no longer live",
        );
        assert_eq!(
            chest_check_detail(None, None),
            "gate chest: no container was pressed (none in AOI)",
        );
    }
}

#[cfg(test)]
mod bind_hotkey_tests {
    use super::*;
    use crate::ui::char_bindings::{CharacterBindings, CharacterKey, SavedHotkey, SavedSide};
    use d2_gs::d2gs::{Position, decode_world};
    use d2_gs::d2gs_messages::{ClientMessage, c2s};
    use d2_gs::skill_hotkeys::{Hotkey, HotkeyPacket};
    use d2_gs::skill_packets::{SkillEntry, SkillPacket};

    const HERO: u32 = 7;
    const SKILL_ATTACK: u16 = 0;
    const SKILL_FIRE_BOLT: u16 = 36;
    const SKILL_EXTENDED: u16 = 1109;
    const CLEAR_SKILL: u16 = 0x7FFF;

    fn setup_world(skills: &[u16]) -> ClientWorld {
        let mut world = ClientWorld::new("Hero");
        world.apply(&WorldEvent::PlayerAssigned {
            id: HERO,
            class: 1,
            name: b"Hero".to_vec(),
            position: Position { x: 180, y: 200 },
        });
        let packet = SkillPacket::List {
            unit_id: HERO,
            entries: skills.iter().map(|&skill| SkillEntry { skill, hard: 1 }).collect(),
        }
        .encode();
        let (event, consumed) = decode_world(&packet).unwrap().unwrap();
        assert_eq!(consumed, packet.len());
        world.apply(&event);
        world
    }

    fn wire_bind(slot: u8, skill: u16, left: bool) -> c2s::BindHotkey {
        c2s::BindHotkey { skill, left, hotkey: u16::from(slot), item_id: u32::MAX }
    }

    fn wire_clear(slot: u8) -> c2s::BindHotkey {
        c2s::BindHotkey { skill: CLEAR_SKILL, left: true, hotkey: u16::from(slot), item_id: u32::MAX }
    }

    fn submit_bind(world: &mut ClientWorld, slot: u8, side: SkillSide, skill: u16) -> (bool, Vec<c2s::BindHotkey>) {
        let mut sent = Vec::new();
        let ok = Network::bind_hotkey(
            world,
            Some(HERO),
            None,
            SkillSession::new(false, 0),
            slot,
            presentation::SkillHotkey { side, skill, source: None },
            false,
            |message| {
                let ClientMessage::BindHotkey(m) = message else { panic!("expected BindHotkey") };
                sent.push(m.clone());
                Ok::<(), &str>(())
            },
        );
        (ok, sent)
    }

    #[test]
    fn bind_attack_left_and_right_hands_stay_independent() {
        let mut world = setup_world(&[SKILL_ATTACK, SKILL_FIRE_BOLT]);

        let (ok_left, sent_left) = submit_bind(&mut world, 1, SkillSide::Left, SKILL_ATTACK);
        assert!(ok_left);
        assert_eq!(sent_left, vec![wire_bind(1, SKILL_ATTACK, true)]);

        let (ok_right, sent_right) = submit_bind(&mut world, 3, SkillSide::Right, SKILL_ATTACK);
        assert!(ok_right);
        assert_eq!(sent_right, vec![wire_bind(3, SKILL_ATTACK, false)]);

        assert_eq!(world.hotkeys.slot(1), Some(Hotkey { skill: SKILL_ATTACK, hand: SkillHand::Left, owner: None }));
        assert_eq!(world.hotkeys.slot(3), Some(Hotkey { skill: SKILL_ATTACK, hand: SkillHand::Right, owner: None }));

        let view = connected_skills_snapshot(&world, None).1.unwrap();
        assert_eq!(view.hotkeys[1], Some(presentation::SkillHotkey { skill: SKILL_ATTACK, side: SkillSide::Left, source: None }));
        assert_eq!(view.hotkeys[3], Some(presentation::SkillHotkey { skill: SKILL_ATTACK, side: SkillSide::Right, source: None }));
    }

    #[test]
    fn rebind_extended_skill_clears_old_slot_and_repeat_unbinds() {
        let mut world = setup_world(&[SKILL_ATTACK, SKILL_EXTENDED]);

        let (ok_bind, sent_bind) = submit_bind(&mut world, 0, SkillSide::Right, SKILL_EXTENDED);
        assert!(ok_bind);
        assert_eq!(sent_bind, vec![wire_bind(0, SKILL_EXTENDED, false)]);
        assert_eq!(world.hotkeys.slot(0), Some(Hotkey { skill: SKILL_EXTENDED, hand: SkillHand::Right, owner: None }));

        let (ok_move, sent_move) = submit_bind(&mut world, 2, SkillSide::Right, SKILL_EXTENDED);
        assert!(ok_move);
        assert_eq!(sent_move, vec![wire_clear(0), wire_bind(2, SKILL_EXTENDED, false)]);
        assert_eq!(world.hotkeys.slot(0), None);
        assert_eq!(world.hotkeys.slot(2), Some(Hotkey { skill: SKILL_EXTENDED, hand: SkillHand::Right, owner: None }));

        let moved_view = connected_skills_snapshot(&world, None).1.unwrap();
        assert_eq!(moved_view.hotkeys[0], None);
        assert_eq!(moved_view.hotkeys[2], Some(presentation::SkillHotkey { skill: SKILL_EXTENDED, side: SkillSide::Right, source: None }));

        let (ok_unbind, sent_unbind) = submit_bind(&mut world, 2, SkillSide::Right, SKILL_EXTENDED);
        assert!(ok_unbind);
        assert_eq!(sent_unbind, vec![wire_clear(2)]);
        assert_eq!(world.hotkeys.slot(2), None);

        let unbound_view = connected_skills_snapshot(&world, None).1.unwrap();
        assert_eq!(unbound_view.hotkeys[2], None);
    }

    #[test]
    fn overwrite_slot_replaces_cleanly_and_unselectable_is_rejected() {
        let mut world = setup_world(&[SKILL_ATTACK, SKILL_FIRE_BOLT, SKILL_EXTENDED]);

        let (ok_first, sent_first) = submit_bind(&mut world, 0, SkillSide::Right, SKILL_FIRE_BOLT);
        assert!(ok_first);
        assert_eq!(sent_first, vec![wire_bind(0, SKILL_FIRE_BOLT, false)]);

        let (ok_replace, sent_replace) = submit_bind(&mut world, 0, SkillSide::Right, SKILL_EXTENDED);
        assert!(ok_replace);
        assert_eq!(sent_replace, vec![wire_bind(0, SKILL_EXTENDED, false)]);
        assert_eq!(world.hotkeys.slot(0), Some(Hotkey { skill: SKILL_EXTENDED, hand: SkillHand::Right, owner: None }));

        // Out-of-range slot is rejected before any packet is emitted.
        let (ok_oob, sent_oob) = submit_bind(&mut world, 16, SkillSide::Right, SKILL_EXTENDED);
        assert!(!ok_oob);
        assert!(sent_oob.is_empty());

        // A clear write failure during rebind stops before binding the new slot to avoid duplicates.
        let mut failed_clear_packets = Vec::new();
        let ok_fail_clear = Network::bind_hotkey(
            &mut world,
            Some(HERO),
            None,
            SkillSession::new(false, 0),
            2,
            presentation::SkillHotkey { side: SkillSide::Right, skill: SKILL_EXTENDED, source: None },
            false,
            |message| {
                let ClientMessage::BindHotkey(m) = message else { panic!("expected BindHotkey") };
                failed_clear_packets.push(m.clone());
                Err("clear failed")
            },
        );
        assert!(!ok_fail_clear);
        assert_eq!(failed_clear_packets, vec![wire_clear(0)]);
        assert_eq!(world.hotkeys.slot(0), Some(Hotkey { skill: SKILL_EXTENDED, hand: SkillHand::Right, owner: None }));
        assert_eq!(world.hotkeys.slot(2), None);

        // An unselectable skill (for example, a depleted charged skill) is rejected even if previously bound.
        world.hotkeys.apply(&HotkeyPacket { slot: 4, skill: 999, hand_bits: 0x00, item: u32::MAX });
        let (ok_clear_unselectable, sent_clear_unselectable) = submit_bind(&mut world, 4, SkillSide::Right, 999);
        assert!(!ok_clear_unselectable);
        assert!(sent_clear_unselectable.is_empty());
        assert_eq!(world.hotkeys.slot(4), Some(Hotkey { skill: 999, hand: SkillHand::Right, owner: None }));
    }

    #[test]
    fn character_bindings_json_round_trip_reflects_bind_rebind_and_unbind() {
        let mut world = setup_world(&[SKILL_ATTACK, SKILL_EXTENDED]);
        let key = CharacterKey::new("test-realm", "test-account", "Hero").unwrap();
        let dir = std::env::temp_dir().join(format!("d2r-bind-hotkey-roundtrip-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        assert!(submit_bind(&mut world, 0, SkillSide::Right, SKILL_EXTENDED).0);
        assert!(submit_bind(&mut world, 1, SkillSide::Left, SKILL_ATTACK).0);
        let doc_bound = Network::character_bindings_snapshot(&world, &key, None);
        doc_bound.save_to_dir(&dir, &key).unwrap();
        let loaded_bound = CharacterBindings::load_from_dir(&dir, &key).unwrap();
        assert_eq!(loaded_bound.hotkeys[0], Some(SavedHotkey { skill: SKILL_EXTENDED, side: SavedSide::Right, source: None }));
        assert_eq!(loaded_bound.hotkeys[1], Some(SavedHotkey { skill: SKILL_ATTACK, side: SavedSide::Left, source: None }));
        assert_eq!(loaded_bound.hotkeys[2], None);

        assert!(submit_bind(&mut world, 2, SkillSide::Right, SKILL_EXTENDED).0);
        let doc_moved = Network::character_bindings_snapshot(&world, &key, None);
        let moved_path = doc_moved.save_to_dir(&dir, &key).unwrap();
        let moved_json: serde_json::Value = serde_json::from_slice(&std::fs::read(&moved_path).unwrap()).unwrap();
        assert!(moved_json["hotkeys"][0].is_null());
        let loaded_moved = CharacterBindings::load_from_dir(&dir, &key).unwrap();
        assert_eq!(loaded_moved.hotkeys[0], None);
        assert_eq!(loaded_moved.hotkeys[1], Some(SavedHotkey { skill: SKILL_ATTACK, side: SavedSide::Left, source: None }));
        assert_eq!(loaded_moved.hotkeys[2], Some(SavedHotkey { skill: SKILL_EXTENDED, side: SavedSide::Right, source: None }));

        assert!(submit_bind(&mut world, 2, SkillSide::Right, SKILL_EXTENDED).0);
        let doc_unbound = Network::character_bindings_snapshot(&world, &key, None);
        let unbound_path = doc_unbound.save_to_dir(&dir, &key).unwrap();
        let unbound_json: serde_json::Value = serde_json::from_slice(&std::fs::read(&unbound_path).unwrap()).unwrap();
        assert!(unbound_json["hotkeys"][2].is_null());
        let loaded_unbound = CharacterBindings::load_from_dir(&dir, &key).unwrap();
        assert_eq!(loaded_unbound.hotkeys[0], None);
        assert_eq!(loaded_unbound.hotkeys[1], Some(SavedHotkey { skill: SKILL_ATTACK, side: SavedSide::Left, source: None }));
        assert_eq!(loaded_unbound.hotkeys[2], None);

        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
#[test]
fn local_action_lifetime_follows_confirmed_life_and_assignment() {
    use d2_gs::d2gs::Position;
    use d2_gs::monsters::{MonsterPacket, ServerUnitId, UnitRef};
    use d2_gs::movement::ServerMotion;
    use d2_gs::party_roster::RosterPacket;

    let mut world = ClientWorld::new("Sage");
    let mut lane = movement::MovementLane::new(None, false, false);
    let position = Position { x: 120, y: 180 };
    let assign = |id, class| WorldEvent::PlayerAssigned { id, class, name: b"Sage".to_vec(), position };
    let remove = |unit_type, id| WorldEvent::Monster(MonsterPacket::Removed { unit: UnitRef { unit_type, id: ServerUnitId(id) } });
    world.apply(&assign(7, 1));
    let mut reduce = |event: WorldEvent| {
        let owner = world.hud.skill_owner;
        let before = lane.life;
        world.apply(&event);
        lane.observe(&event, world.position, world.player_id, 100);
        retires_local_actions(&event, &world, owner, before, lane.life)
    };
    assert!(!reduce(assign(7, 1)), "assignment replay");
    assert!(!reduce(assign(8, 1)), "saved corpse");
    assert!(!reduce(remove(1, 7)), "monster with the same id");
    assert!(!reduce(remove(0, 8)));
    assert!(!reduce(WorldEvent::Roster(RosterPacket::Left { player: 8 })));
    assert!(reduce(assign(7, 2)), "replacement owner");
    assert!(!reduce(assign(7, 2)));
    let vitals = |life| WorldEvent::Vitals { life, mana: 10, stamina: 10, position };
    assert!(!reduce(vitals(50)));
    assert!(reduce(vitals(0)), "death before the next audio tick");
    assert!(!reduce(WorldEvent::Motion(ServerMotion::Corpse { player_message: false, assign: true, owner: 7, corpse: 9 })));
    assert!(!reduce(vitals(50)), "revival");
    assert!(reduce(vitals(0)), "next life");
    assert!(reduce(WorldEvent::Roster(RosterPacket::Left { player: 7 })));
    assert!(reduce(remove(0, 7)));
    assert!(reduce(WorldEvent::UnloadComplete));
    assert!(reduce(WorldEvent::Motion(ServerMotion::Terminated)));
}

#[cfg(test)]
#[test]
fn quest_and_shot_area_follows_confirmed_rooms() {
    use d2_gs::area_state::RoomMessage;
    use d2_gs::d2gs::Position;

    let mut world = ClientWorld::new("Sage");
    let room = |level, tile_y| WorldEvent::Room(RoomMessage { added: true, tile_x: 864, tile_y, level });
    let at = |tile_y: u16| Position { x: 868 * 5 + 2, y: tile_y * 5 + 2 };
    world.apply(&WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 });
    world.apply(&room(2, 888));
    world.apply(&room(1, 896));
    assert_eq!(script_area(&world), (None, None), "mixed rooms without a position");
    world.apply(&WorldEvent::PlayerAssigned { id: 7, class: 1, name: b"Sage".to_vec(), position: at(897) });
    assert_eq!(world.current_level(), None, "the near-room set still spans two levels");
    assert_eq!(script_area(&world), (Some(1), Some(0)));
    world.apply(&WorldEvent::WalkVerified { position: at(890), stamina: 1, target_offset: [0, 0] });
    assert_eq!(script_area(&world), (Some(2), Some(0)), "crossed into the Moor");
    world.apply(&WorldEvent::ActLoaded { act: 1, area: 40, seed: 2 });
    assert_eq!(script_area(&world), (None, None), "act load alone cannot locate the hero");
    world.apply(&room(40, 896));
    assert_eq!(script_area(&world), (Some(40), Some(1)), "single level still suffices");
    world.apply(&WorldEvent::UnloadComplete);
    assert_eq!(script_area(&world), (None, None));
}

#[cfg(test)]
#[test]
fn travincal_landing_preserves_travel_verdict_checks() {
    use crate::travel::{CaseFacts, case_line, verdict};
    let f = CaseFacts {
        want: 83, from: 100, kind: 1, level: Some(83), position: Some((100, 100)),
        landing: Some(("assigned warp 64 to 100".into(), 14)),
        ..Default::default()
    };
    assert!(verdict(&f).is_empty());
    assert!(case_line("return", &f).contains("landing=assigned warp 64 to 100@14"));
    for bad in [
        CaseFacts { landing: Some(("assigned warp 64 to 100".into(), 15)), ..f.clone() },
        CaseFacts { landing: None, ..f.clone() },
        CaseFacts { level: Some(100), ..f.clone() },
        CaseFacts { level: None, ..f.clone() },
        CaseFacts { position: None, ..f.clone() },
        CaseFacts { unscripted: vec!["run".into()], ..f.clone() },
        CaseFacts { menu_open: true, ..f },
    ] {
        assert_eq!(verdict(&bad).len(), 1, "{bad:?}");
    }
}

/// Test driver: the act subtile of the first monster preset named `name` in the current map plan.
fn npc_plan_spot(name: &str) -> Option<(u16, u16)> {
    #[cfg(feature = "world")]
    {
        d2r_render::world_host::generated::with_plan(|plan| {
            let (ox, oy) = (plan.origin_tiles[0] * 5, plan.origin_tiles[1] * 5);
            plan.preset_units.iter()
                .find(|u| u.unit_type == 1 && u.name.as_deref().is_some_and(|n| n.eq_ignore_ascii_case(name)))
                .and_then(|u| Some((u16::try_from(ox + u.subtile[0]).ok()?, u16::try_from(oy + u.subtile[1]).ok()?)))
        }).flatten()
    }
    #[cfg(not(feature = "world"))]
    {
        let _ = name;
        None
    }
}

#[cfg(all(test, feature = "world"))]
mod melee_hold_tests {
    use super::*;
    use crate::casts::{CastFeed, CastPress, FIRE_BALL, FireBoltHoldInput, PointerCast, PointerHoldGesture, PointerHoldKind, SkillCosts};
    use crate::monster_view::ActorKey;
    use d2_gs::d2gs::{GameLogon, Position, WorldEvent, decode_world};
    use d2_gs::monsters::{OP_ASSIGN, ServerUnitId, mode};
    use d2_gs::skill_casts::CastHand;
    use d2_gs::skill_packets::{SkillEntry, SkillPacket};
    use d2r_assets::monster_catalog::{self as cat, EntityFolder, MonsterCatalog, MonsterFiles};
    use d2r_ui::monster_target::selection_table;
    use std::collections::HashSet;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};

    const HERO: u32 = 7;
    const WORLD_ID: crate::world_feed::WorldIdentity = crate::world_feed::WorldIdentity { act: 0, area: 2, seed: 42 };
    const ZEAL: u16 = 106;
    const CHARGE: u16 = 107;
    const LEAP: u16 = 132;
    const LEAP_ATTACK: u16 = 143;
    const WHIRLWIND: u16 = 151;
    const TELEPORT: u16 = 54;
    const DRAGON_FLIGHT: u16 = 275;
    const BEAM: u16 = 41;
    const TEST_MONSTATS: &str = "Id\t*hcIdx\tBaseId\tNameStr\tMonStatsEx\tCode\tenabled\tnpc\tinteract\tinTown\tkillable\n\
        fallen1\t19\tfallen1\tFallen\tfallen1\tFA\t1\t\t\t\t1\n\
        akara\t148\takara\tAkara\takara\tPS\t1\t1\t1\t1\t\n";
    const TEST_MONSTATS2: &str = "Id\tSizeX\tisSel\talSel\tnoSel\tshiftSel\tcorpseSel\n\
        fallen1\t2\t1\t0\t0\t0\t1\n\
        akara\t2\t1\t0\t0\t0\t0\n";

    struct MemFiles(HashMap<&'static str, Vec<u8>>, HashSet<String>);
    impl MonsterFiles for MemFiles {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.get(rel).cloned().ok_or_else(|| rel.to_string())
        }
        fn contains(&self, rel: &str) -> bool {
            self.1.contains(rel)
        }
    }

    #[test]
    fn whirlwind_and_charge_follow_the_skill_row_not_the_retail_id() {
        let mut tsv = String::from("skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tsrvdofunc\tParam1\n");
        for id in 0..=401u16 {
            let (df, param1) = match id { 107 => (19, 5), WHIRLWIND => (27, 0), 400 => (76, 0), 401 => (67, 33), _ => (0, 0) };
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t0\t0\t{df}\t{param1}\n"));
        }
        let casts = crate::casts::CastGuard::new(Some(SkillCosts::parse(&tsv).unwrap()));
        assert!(casts.is_whirlwind(400) && !casts.is_whirlwind(WHIRLWIND));
        assert!(holds_whirlwind(&casts, Some(400)));
        assert!(!holds_whirlwind(&casts, Some(WHIRLWIND)) && !holds_whirlwind(&casts, None));
        assert!(casts.is_charge(401) && !casts.is_charge(CHARGE));
        assert_eq!(charge_param1(&casts, 401), 33);
    }

    #[test]
    fn teleport_handling_needs_the_retail_skill() {
        assert!(is_retail_teleport_with(TELEPORT, true));
        assert!(!is_retail_teleport_with(TELEPORT, false));
        assert!(!is_retail_teleport_with(CHARGE, true));
    }

    fn skill_costs() -> SkillCosts {
        let mut tsv = String::from(
            "skill\t*Id\tleftskill\tminmana\tmanashift\tmana\tlvlmana\tpassive\trepeat\tInTown\trange\tsrvdofunc\taura\tTargetCorpse\tTargetItem\tTargetAlly\tTargetPet\tscroll\n"
        );
        let rows: HashMap<u16, (&str, &str, u8, u8)> = [
            (0, ("both", "1", 0, 0)),
            (2, ("rng", "3", 0, 0)),
            (47, ("none", "1", 0, 0)),
            (54, ("none", "27", 0, 0)),
            (98, ("none", "19", 1, 1)),
            (106, ("h2h", "13", 0, 0)),
            (107, ("none", "67", 0, 0)),
            (130, ("none", "68", 0, 0)),
            (132, ("none", "77", 0, 0)),
            (143, ("none", "78", 0, 0)),
            (151, ("none", "76", 0, 0)),
            (275, ("rng", "52", 0, 0)),
        ].into_iter().collect();
        for id in 0..=275u16 {
            let (range, df, intown, aura) = rows.get(&id).copied().unwrap_or(("none", "", 0, 0));
            let repeat = u8::from(id == BEAM);
            tsv.push_str(&format!("s{id}\t{id}\t1\t0\t8\t0\t0\t0\t{repeat}\t{intown}\t{range}\t{df}\t{aura}\t0\t0\t0\t0\t0\n"));
        }
        SkillCosts::parse(&tsv).unwrap()
    }

    fn monster_catalog() -> Arc<MonsterCatalog> {
        let strings = br#"[{"Key":"Fallen","enUS":"Fallen"},{"Key":"Akara","enUS":"Akara"}]"#;
        let hd = br#"{"fallen1":"fallen1","akara":"akara"}"#;
        let mut files = HashMap::new();
        files.insert(cat::MONSTATS, TEST_MONSTATS.as_bytes().to_vec());
        files.insert(cat::MONSTATS2, TEST_MONSTATS2.as_bytes().to_vec());
        files.insert(cat::HD_MONSTERS, hd.to_vec());
        files.insert(cat::STRING_FILES[0], strings.to_vec());
        let exists = [cat::entity_path(EntityFolder::Enemy, "fallen1")].into_iter().collect();
        Arc::new(MonsterCatalog::load(&MemFiles(files, exists), cat::DEFAULT_LANGUAGE))
    }

    struct Harness {
        net: Box<Network>,
        peer: TcpStream,
        feed: CastFeed,
    }

    impl Harness {
        fn new(in_town: bool) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let timeout = Duration::from_secs(2);
            let server = std::thread::spawn(move || {
                let (mut sock, _) = listener.accept().unwrap();
                sock.set_read_timeout(Some(timeout)).unwrap();
                sock.set_write_timeout(Some(timeout)).unwrap();
                sock.write_all(&[0xaf, 0, 0x01, 0, 0, 0, 0, 0, 1, 0, 0, 2]).unwrap();
                let mut join = [0; 38];
                sock.read_exact(&mut join).unwrap();
                sock
            });
            let logon = GameLogon { game_hash: 0, game_token: 0, character_class: 3, locale: 0, character_name: "Pal".into() };
            let session = Session::connect(addr, &logon, timeout).unwrap();
            let peer = server.join().unwrap();
            peer.set_nonblocking(true).unwrap();

            let mut world = ClientWorld::new("Pal");
            world.monsters = crate::monsters::MonsterRegistry::new(Some(monster_catalog()));
            let hero_pos = Position { x: 5000, y: 5000 };
            let level: u8 = if in_town { 1 } else { 2 };
            let act_event = WorldEvent::ActLoaded { act: 0, area: 2, seed: 42 };
            world.apply(&act_event);
            world.apply(&WorldEvent::Room(d2_gs::area_state::RoomMessage { added: true, level, tile_x: 996, tile_y: 996 }));
            world.apply(&WorldEvent::Room(d2_gs::area_state::RoomMessage { added: true, level, tile_x: 1000, tile_y: 1000 }));
            world.apply(&WorldEvent::PlayerAssigned { id: HERO, class: 3, name: b"Pal".to_vec(), position: hero_pos });
            world.items.confirm_inventory_loaded();
            world.apply(&WorldEvent::Attribute { id: 12, raw: 10 });
            world.apply(&WorldEvent::Attribute { id: 8, raw: 100 << 8 });
            let list_bytes = SkillPacket::List {
                unit_id: HERO,
                entries: [0, 2, BEAM, FIRE_BALL, TELEPORT, 98, ZEAL, CHARGE, 130, LEAP, LEAP_ATTACK, WHIRLWIND, DRAGON_FLIGHT]
                    .into_iter()
                    .map(|skill| SkillEntry { skill, hard: 1 })
                    .collect(),
            }.encode();
            let (list_evt, _) = decode_world(&list_bytes).unwrap().unwrap();
            world.apply(&list_evt);

            let selection = selection_table(TEST_MONSTATS, TEST_MONSTATS2);
            let mut pointer = crate::world_pointer::PointerProducer::new(selection, crate::stash_pick::StashBinding::new(None), None);
            pointer.on_event(&act_event, &world);

            let feed = CastFeed::default();
            let mut ui = UiCommandGuard::new();
            ui.set_expansion(true);
            ui.set_player(HERO);
            ui.on_load_complete();
            let party_game = session.flags;
            let mut net = Box::new(Network {
                fury_observer: None,
                whirlwind: whirlwind_intake::Intake::new(),
                session,
                world,
                inventory: InventoryActions::new(),
                belt: BeltGuard::new(),
                sounds: ItemSounds::silent("melee hold test"),
                monster_sounds: Default::default(),
                andariel_death: Default::default(),
                boss_deaths: Default::default(),
                quest_setpieces: Default::default(),
                cast_missile_sounds: Default::default(),
                remote_whirlwind: Default::default(),
                hero_combat: Default::default(),
                ui,
                rules: None,
                skill_rules: None,
                sockets_filled: HashMap::new(),
                requirement_views: Default::default(),
                started: Instant::now() - Duration::from_secs(10),
                player: Some(HERO),
                stash: StashSession::default(),
                stash_views: StashViews::default(),
                stash_open: Default::default(),
                cube: CubeSession::default(),
                cube_views: CubeViews::default(),
                cube_buttons: CubeButtons::default(),
                stash_guard: StashGuard::new(),
                stash_grid: [10, 10],
                quest_views: QuestViews::default(),
                object_scroll_owner: Default::default(),
                altar_awakening: Default::default(),
                altar_display: Default::default(),
                load_complete: true,
                last_quest_chime_ms: None,
                area_voice: Default::default(),
                cast_sound_gate_until_ms: 0,
                party_views: crate::party_feed::PartyViews::for_game(&party_game),
                wire: crate::wire::Wire::for_window(&party_game),
                wire_frame: Vec::new(),
                difficulty_scaling: None,
                party_requests: d2_gs::party_roster::PartyRequests::new(),
                party_loot_requests: Default::default(),
                waypoint_views: Default::default(),
                waypoint_guard: WaypointGuard::new(),
                waypoint_press: Default::default(),
                waypoint_levels: None,
                merchant: MerchantStock::new(),
                vendor_trade_owner: None,
                merchant_views: Default::default(),
                npc_menu: NpcMenuSession::new(),
                npc_menu_views: Default::default(),
                npc_close_deferrals: 0,
                npc_after_close: None,
                npc_press: Default::default(),
                npc_binding: Default::default(),
                npc_greeting: None,
                cain_identify_sent: None,
                gamble_refresh: None,
                npc_revive: Default::default(),
                revive_requests: Default::default(),
                trade: TradeDesk::new(),
                town_npcs: Default::default(),
                sentries: Default::default(),
                pointer,
                vendor_views: Default::default(),
                price_feed: Default::default(),
                buy_gold_sent: Vec::new(),
                vendor_prices: Default::default(),
                price_wire: Default::default(),
                casts: crate::casts::CastGuard::new(Some(skill_costs())),
                cast_feed: Some(feed.clone()),
                fire_bolt_hold: None,
                state_holds: Default::default(),
                teleport_lock_until: 0,
                weapon_swap: Default::default(),
                stash_gold_pair: Default::default(),
                spend_all: None,
                pending_onto_item: None,
                full_bag_refusal: Default::default(),
                cast_lock_until: 0,
                skill_delay_until: 0,
                server_skill_delay_seen: false,
                skill_delay_confirm_by: 0,
                left_ground_hold: None,
                pointer_channel: false,
                hydra: Default::default(),
                script: None,
                gold: None,
                movement_script: None,
                circle: None,
                item_script: None,
                seen_messages: Default::default(),
                portal_script: None,
                portal_den: None,
                duo_script: None,
                movement: movement::MovementLane::new(None, false, false),
                bash_approach: None,
                melee: melee_approach::MeleeApproach::with_continuous_melee_attack(d2r_ui::options::continuous_melee_attack()),
                approach: approach::Approach::default(),
                states: None,
                char_bindings_scope: Default::default(),
                char_bindings_loaded_owner: None,
                char_bindings_restore_hands: None,
            });
            net.world.hud.left_skill = Some(0);
            net.world.hud.right_skill = Some(ZEAL);
            net.movement.observe(
                &WorldEvent::PlayerAssigned { id: HERO, class: 3, name: b"Pal".to_vec(), position: hero_pos },
                Some(hero_pos),
                Some(HERO),
                0,
            );
            Self { net, peer, feed }
        }

        fn spawn_monster(&mut self, id: u32, class: u16, x: u16, y: u16, life: u8, monmode: u8) -> ActorKey {
            let mut p = vec![OP_ASSIGN];
            p.extend_from_slice(&id.to_le_bytes());
            p.extend_from_slice(&class.to_le_bytes());
            p.extend_from_slice(&x.to_le_bytes());
            p.extend_from_slice(&y.to_le_bytes());
            p.push(life);
            p.push(14);
            p.push(monmode);
            let (evt, _) = decode_world(&p).unwrap().unwrap();
            self.net.world.apply(&evt);
            self.net.pointer.on_event(&evt, &self.net.world);
            let spawn = self.net.world.monsters.get(ServerUnitId(id)).unwrap().spawn;
            ActorKey { id: ServerUnitId(id), spawn }
        }

        fn kill_monster(&mut self, id: u32, x: u16, y: u16) {
            let mut p = [0u8; 12];
            p[0] = 0x69;
            p[1..5].copy_from_slice(&id.to_le_bytes());
            p[5] = 9; // 0x69 action 9 = DEAD
            p[6..8].copy_from_slice(&x.to_le_bytes());
            p[8..10].copy_from_slice(&y.to_le_bytes());
            let (evt, _) = decode_world(&p).unwrap().unwrap();
            self.net.world.apply(&evt);
            self.net.pointer.on_event(&evt, &self.net.world);
            assert!(!self.net.world.monsters.get(ServerUnitId(id)).unwrap().alive());
        }

        fn move_hero(&mut self, x: u16, y: u16) {
            let pos = Position { x, y };
            let evt = WorldEvent::WalkVerified { position: pos, stamina: 100, target_offset: [0, 0] };
            self.net.world.apply(&evt);
            let now = self.net.now_ms();
            self.net.movement.observe(&evt, Some(pos), Some(HERO), now);
        }

        fn advance_ms(&mut self, ms: u64) {
            self.net.started -= Duration::from_millis(ms);
        }

        fn drain_opcodes(&mut self) -> Vec<u8> {
            let mut buf = [0u8; 512];
            let mut raw = Vec::new();
            while let Ok(n) = self.peer.read(&mut buf) {
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&buf[..n]);
            }
            let mut ops = Vec::new();
            let mut i = 0;
            while i < raw.len() {
                let op = raw[i];
                let len = match op {
                    0x01 | 0x03 | 0x05 | 0x08 | 0x0c | 0x0f => 5,
                    0x02 | 0x04 | 0x06 | 0x07 | 0x09 | 0x0a | 0x0d | 0x0e | 0x10 | 0x11 => 9,
                    _ => break,
                };
                if i + len > raw.len() {
                    break;
                }
                ops.push(op);
                i += len;
            }
            ops
        }

        fn gesture(&self, kind: PointerHoldKind, edge: u64) -> PointerHoldGesture {
            PointerHoldGesture {
                kind,
                edge,
                weapon_set: presentation::WeaponSet::One,
                owner: self.net.world.hud.skill_owner.unwrap(),
                world: WORLD_ID,
                level: None,
                quick_vk: None,
            }
        }

        fn press(&self, hand: CastHand, skill: u16, target: Option<ActorKey>, ground: Option<Position>, stand: bool, gesture: Option<PointerHoldGesture>) -> PointerCast {
            let cp = CastPress {
                right: hand == CastHand::Right,
                left: hand == CastHand::Left,
                shift: stand,
                free: true,
                ..CastPress::default()
            };
            let mut cast = PointerCast::press(cp, target, ground, Some(skill), Some(WORLD_ID), None).unwrap();
            cast.fire_bolt_gesture = gesture;
            cast.run = Some(true);
            cast
        }
    }

    #[test]
    fn a_held_repeat_skill_sends_its_hold_until_the_button_is_up() {
        let mut h = Harness::new(false);
        h.net.world.hud.right_skill = Some(BEAM);
        let g = h.gesture(PointerHoldKind::RightGeneric { skill: BEAM }, 1);
        let p = h.press(CastHand::Right, BEAM, None, Some(Position { x: 5008, y: 5000 }), false, Some(g));
        let hold = Some(FireBoltHoldInput { gesture: g, aim: Some(p) });
        h.feed.publish_fire_bolt_hold(hold);
        assert!(h.net.on_action(Action::PointerCast(p)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x0c]);
        for _ in 0..3 {
            h.advance_ms(60);
            h.feed.publish_fire_bolt_hold(hold);
            let now = h.net.now_ms();
            h.net.tick_fire_bolt(now);
            assert_eq!(h.drain_opcodes(), vec![0x0f]);
            assert_eq!(h.feed.held().map(|c| c.skill), Some(u32::from(BEAM)));
        }
        h.feed.publish_fire_bolt_hold(None);
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert!(h.drain_opcodes().is_empty() && h.feed.held().is_none() && !h.net.pointer_channel);
    }

    #[test]
    fn out_of_range_hold_continues_after_arrival_and_stops_on_release() {
        for hand in [CastHand::Left, CastHand::Right] {
            let mut h = Harness::new(false);
            let skill = if hand == CastHand::Left { 0 } else { ZEAL };
            let m = h.spawn_monster(10, 19, 5012, 5000, 100, mode::NEUTRAL);
            let kind = if hand == CastHand::Left {
                PointerHoldKind::LeftGeneric { skill, target: Some(m), stand: false }
            } else {
                PointerHoldKind::RightGeneric { skill }
            };
            let g = h.gesture(kind, 1);
            let p = h.press(hand, skill, Some(m), Some(Position { x: 5012, y: 5000 }), false, Some(g));
            h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p) }));
            assert!(h.net.on_action(Action::PointerCast(p)).unwrap());
            let initial_ops = h.drain_opcodes();
            assert_eq!(initial_ops, vec![0x04], "out-of-range starts run-to-unit ({hand:?})");
            assert!(h.net.fire_bolt_hold.is_some());

            // Walk into reach; tick_melee swings and keeps hold alive.
            h.move_hero(5010, 5000);
            h.advance_ms(60);
            let now = h.net.now_ms();
            h.net.tick_melee(now);
            let arrival_ops = h.drain_opcodes();
            let expected_press = if hand == CastHand::Left { 0x06 } else { 0x0d };
            assert_eq!(arrival_ops, vec![expected_press], "swings on arrival ({hand:?})");
            assert!(h.net.fire_bolt_hold.is_some(), "hold must remain armed after arrival ({hand:?})");

            // After swing cycle, held repeat fires continuously.
            h.advance_ms(800);
            h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p) }));
            let now = h.net.now_ms();
            h.net.tick_fire_bolt(now);
            let expected_held = if hand == CastHand::Left { 0x09 } else { 0x10 };
            assert_eq!(h.drain_opcodes(), vec![expected_held], "continues attacking after arrival ({hand:?})");

            // Releasing mouse button immediately stops further attacks.
            h.feed.publish_fire_bolt_hold(None);
            h.advance_ms(800);
            let now = h.net.now_ms();
            h.net.tick_fire_bolt(now);
            assert!(h.drain_opcodes().is_empty());
            assert!(h.net.fire_bolt_hold.is_none());
        }

        // Single-click out-of-range approach still finishes its single swing after button release.
        let mut h = Harness::new(false);
        let m = h.spawn_monster(11, 19, 5012, 5000, 100, mode::NEUTRAL);
        let p = h.press(CastHand::Left, 0, Some(m), Some(Position { x: 5012, y: 5000 }), false, None);
        assert!(h.net.on_action(Action::PointerCast(p)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x04]);
        h.move_hero(5010, 5000);
        h.advance_ms(60);
        let now = h.net.now_ms();
        h.net.tick_melee(now);
        assert_eq!(h.drain_opcodes(), vec![0x06]);
        assert!(h.net.fire_bolt_hold.is_none());
    }

    #[test]
    fn rmb_melee_auto_acquires_walks_and_chains_second_out_of_range_monster() {
        let mut h = Harness::new(false);
        let m1 = h.spawn_monster(10, 19, 5002, 5000, 100, mode::NEUTRAL);
        let _m2 = h.spawn_monster(11, 19, 5000, 5002, 100, mode::NEUTRAL);
        let m3 = h.spawn_monster(12, 19, 5015, 5000, 100, mode::NEUTRAL);
        let kind = PointerHoldKind::RightGeneric { skill: ZEAL };
        let g = h.gesture(kind, 1);

        // Press RMB on m1 in melee range -> swings 0x0D and arms hold.
        let p1 = h.press(CastHand::Right, ZEAL, Some(m1), Some(Position { x: 5002, y: 5000 }), false, Some(g));
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p1) }));
        assert!(h.net.on_action(Action::PointerCast(p1)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x0d]);

        // m1 dies; cursor over ground near m2 -> auto-acquires adjacent hostile m2 (0x10).
        h.kill_monster(10, 5002, 5000);
        h.advance_ms(800);
        let p_ground = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5000, y: 5003 }), false, None);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p_ground) }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x10], "auto-acquired adjacent m2");

        // m2 dies too; no monster in reach -> walks toward cursor (0x03) without air-swinging.
        h.kill_monster(11, 5000, 5002);
        h.advance_ms(800);
        let p_walk = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5010, y: 5000 }), false, None);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p_walk) }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x03], "walks toward cursor on empty ground");

        // Hover out-of-range m3 while holding RMB -> approaches m3 and keeps hold alive on arrival.
        h.advance_ms(60);
        let p3 = h.press(CastHand::Right, ZEAL, Some(m3), Some(Position { x: 5015, y: 5000 }), false, None);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p3) }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x04], "approaches hovered out-of-range m3");
        assert!(h.net.fire_bolt_hold.is_some());

        h.move_hero(5013, 5000);
        h.advance_ms(60);
        let now = h.net.now_ms();
        h.net.tick_melee(now);
        assert_eq!(h.drain_opcodes(), vec![0x10], "swings held 0x10 on m3 arrival");
        assert!(h.net.fire_bolt_hold.is_some(), "hold survives chaining to 2nd out-of-range monster");
    }

    #[test]
    fn town_corpse_npc_and_pet_are_never_auto_targeted() {
        // In town: RMB on empty ground neither walks nor auto-attacks.
        let mut town = Harness::new(true);
        let _ = town.spawn_monster(10, 19, 5002, 5000, 100, mode::NEUTRAL);
        assert_eq!(town.net.acquire_melee_target(Position { x: 5002, y: 5000 }, town.net.now_ms()), None);

        // Out of town: dead corpse, town NPC, and pet/minion in reach are all ignored; hero walks instead of attacking them.
        let mut h = Harness::new(false);
        let _corpse = h.spawn_monster(20, 19, 5001, 5000, 0, mode::DEAD);
        let _npc = h.spawn_monster(21, 148, 5002, 5000, 100, mode::NEUTRAL);
        let _pet = h.spawn_monster(22, 19, 5000, 5001, 100, mode::NEUTRAL);
        h.net.world.apply(&WorldEvent::Pet(d2_gs::hirelings::PetPacket::Update {
            added: true, pet_type: 7, monster_class: 19, pet: 22, owner: HERO,
        }));
        assert_eq!(h.net.acquire_melee_target(Position { x: 5001, y: 5000 }, h.net.now_ms()), None);

        let kind = PointerHoldKind::RightGeneric { skill: ZEAL };
        let g = h.gesture(kind, 1);
        let p = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5008, y: 5000 }), false, Some(g));
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p) }));
        assert!(h.net.on_action(Action::PointerCast(p)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x03], "walks instead of attacking corpse/NPC/pet");
    }

    #[test]
    fn shift_rmb_stands_still_and_movement_or_non_melee_skills_are_not_hijacked() {
        let mut h = Harness::new(false);
        let kind = PointerHoldKind::RightGeneric { skill: ZEAL };
        let g = h.gesture(kind, 1);
        let shift_press = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5008, y: 5000 }), true, Some(g));
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(shift_press) }));
        assert!(h.net.on_action(Action::PointerCast(shift_press)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x0c], "Shift+RMB swings in place without walking");

        for skill in [CHARGE, WHIRLWIND, LEAP, LEAP_ATTACK, TELEPORT, DRAGON_FLIGHT, 2, FIRE_BALL, 130, 98] {
            let mut s = Harness::new(false);
            s.net.world.hud.right_skill = Some(skill);
            assert!(!s.net.is_rmb_melee_walk_skill(skill), "skill {skill} must not be hijacked");
            let press = s.press(CastHand::Right, skill, None, Some(Position { x: 5008, y: 5000 }), false, None);
            assert!(s.net.on_action(Action::PointerCast(press)).unwrap());
            let ops = s.drain_opcodes();
            assert!(!ops.contains(&0x01) && !ops.contains(&0x03), "skill {skill} must not emit ground walk: {ops:?}");
        }
    }

    #[test]
    fn toggling_continuous_melee_attack_off_disables_ground_walk_but_keeps_single_click_approach() {
        let mut h = Harness::new(false);
        let kind = PointerHoldKind::RightGeneric { skill: ZEAL };
        let g = h.gesture(kind, 1);

        // Start RMB ground walk while ON, then toggle OFF mid-hold -> stops ground walk and drops hold.
        let p_ground = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5010, y: 5000 }), false, Some(g));
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p_ground) }));
        assert!(h.net.on_action(Action::PointerCast(p_ground)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x03]);
        assert!(h.net.fire_bolt_hold.is_some());

        assert!(h.net.on_action(Action::SetContinuousMeleeAttack(false)).unwrap());
        assert!(h.net.fire_bolt_hold.is_none());
        assert_eq!(h.net.melee.rmb_ground_target(), None);

        // With toggle OFF, RMB press on empty ground casts 0x0C in place (previous behavior).
        h.advance_ms(800);
        let p_ground2 = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5010, y: 5000 }), false, None);
        assert!(h.net.on_action(Action::PointerCast(p_ground2)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x0c]);

        // Single-click melee approach on an out-of-range monster still works when toggle is OFF.
        h.advance_ms(800);
        let m = h.spawn_monster(30, 19, 5012, 5000, 100, mode::NEUTRAL);
        let p_click = h.press(CastHand::Right, ZEAL, Some(m), Some(Position { x: 5012, y: 5000 }), false, Some(g));
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p_click) }));
        assert!(h.net.on_action(Action::PointerCast(p_click)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x04]);
        h.move_hero(5010, 5000);
        h.advance_ms(60);
        let now = h.net.now_ms();
        h.net.tick_melee(now);
        assert_eq!(h.drain_opcodes(), vec![0x0d]);
        assert!(h.net.fire_bolt_hold.is_none(), "toggle OFF does not auto-continue after arrival");
    }

    #[test]
    fn fire_ball47_rmb_hold_continues_casting_after_initial_target_dies() {
        let mut h = Harness::new(false);
        h.net.world.hud.right_skill = Some(FIRE_BALL);
        let m1 = h.spawn_monster(40, 19, 5010, 5000, 100, mode::NEUTRAL);
        let m2 = h.spawn_monster(41, 19, 5012, 5004, 100, mode::NEUTRAL);
        let kind = PointerHoldKind::RightGeneric { skill: FIRE_BALL };
        let g = h.gesture(kind, 1);

        let p1 = h.press(CastHand::Right, FIRE_BALL, Some(m1), Some(Position { x: 5010, y: 5000 }), false, Some(g));
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p1) }));
        assert!(h.net.on_action(Action::PointerCast(p1)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x0d]);
        assert!(h.net.fire_bolt_hold.is_some());

        // Initial target dies; RMB hold keeps firing Fire Ball toward cursor ground (0x0F).
        h.kill_monster(40, 5010, 5000);
        h.advance_ms(800);
        let p_ground = h.press(CastHand::Right, FIRE_BALL, None, Some(Position { x: 5010, y: 5000 }), false, None);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p_ground) }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x0f]);
        assert!(h.net.fire_bolt_hold.is_some());

        // Hovering a 2nd monster switches Fire Ball hold smoothly onto m2 (0x10).
        h.advance_ms(800);
        let p2 = h.press(CastHand::Right, FIRE_BALL, Some(m2), Some(Position { x: 5012, y: 5004 }), false, None);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p2) }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x10]);
        assert!(h.net.fire_bolt_hold.is_some());
    }

    #[test]
    fn melee_refused_on_edge_of_reach_hold_reapproaches_and_keeps_hold_alive() {
        for hand in [CastHand::Left, CastHand::Right] {
            let mut h = Harness::new(false);
            let skill = if hand == CastHand::Left { 0 } else { ZEAL };
            let m = h.spawn_monster(50, 19, 5004, 5000, 100, mode::WALK);
            let kind = if hand == CastHand::Left {
                PointerHoldKind::LeftGeneric { skill, target: Some(m), stand: false }
            } else {
                PointerHoldKind::RightGeneric { skill }
            };
            let g = h.gesture(kind, 1);
            let p = h.press(hand, skill, Some(m), Some(Position { x: 5004, y: 5000 }), false, Some(g));
            h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p) }));
            assert!(h.net.on_action(Action::PointerCast(p)).unwrap());
            let expected_press = if hand == CastHand::Left { 0x06 } else { 0x0d };
            assert_eq!(h.drain_opcodes(), vec![expected_press]);
            assert!(h.net.fire_bolt_hold.is_some());

            h.advance_ms(60);
            h.move_hero(5000, 5005);
            let now = h.net.now_ms();
            h.net.tick_melee(now);
            assert_eq!(h.net.melee.refusals, 1);
            assert_eq!(h.drain_opcodes(), vec![0x04]);
            assert!(h.net.fire_bolt_hold.is_some());

            h.move_hero(5003, 5000);
            h.advance_ms(60);
            let now = h.net.now_ms();
            h.net.tick_melee(now);
            assert_eq!(h.drain_opcodes(), vec![expected_press]);
            assert!(h.net.fire_bolt_hold.is_some());

            h.advance_ms(800);
            h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p) }));
            let now = h.net.now_ms();
            h.net.tick_fire_bolt(now);
            let expected_held = if hand == CastHand::Left { 0x09 } else { 0x10 };
            assert_eq!(h.drain_opcodes(), vec![expected_held]);
        }
    }

    #[test]
    fn shift_pressed_mid_chase_during_lmb_monster_hold_cancels_chase_and_swings_in_place() {
        let mut h = Harness::new(false);
        let m = h.spawn_monster(60, 19, 5012, 5000, 100, mode::NEUTRAL);
        let kind = PointerHoldKind::LeftGeneric { skill: 0, target: Some(m), stand: false };
        let g = h.gesture(kind, 1);
        let p = h.press(CastHand::Left, 0, Some(m), Some(Position { x: 5012, y: 5000 }), false, Some(g));
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p) }));
        assert!(h.net.on_action(Action::PointerCast(p)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x04]);
        assert!(h.net.melee.has_pending_hold(g));

        let shift_ground = h.press(CastHand::Left, 0, None, Some(Position { x: 5008, y: 5000 }), true, None);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(shift_ground) }));
        h.advance_ms(20);
        let now = h.net.now_ms();
        h.net.tick_melee(now);
        assert!(!h.net.melee.has_pending_for(CastHand::Left, 0));
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x08]);
        assert!(h.net.fire_bolt_hold.is_some());

        h.advance_ms(800);
        let shift_unit = h.press(CastHand::Left, 0, Some(m), Some(Position { x: 5012, y: 5000 }), true, None);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(shift_unit) }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x0a]);
        assert!(!h.net.melee.has_pending_for(CastHand::Left, 0));
    }

    #[test]
    fn rmb_ground_walk_preserves_last_run_across_fallback_ticks() {
        let mut h = Harness::new(false);
        h.net.approach.run = true;
        let kind = PointerHoldKind::RightGeneric { skill: ZEAL };
        let g = h.gesture(kind, 1);

        let mut p_walk = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5010, y: 5000 }), false, Some(g));
        p_walk.run = Some(false);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p_walk) }));
        assert!(h.net.on_action(Action::PointerCast(p_walk)).unwrap());
        assert_eq!(h.drain_opcodes(), vec![0x01]);
        assert_eq!(h.net.melee.rmb_ground_walk(), Some((Position { x: 5010, y: 5000 }, false)));

        h.move_hero(5002, 5000);
        h.advance_ms(200);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: None }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x01]);

        let mut p_run = h.press(CastHand::Right, ZEAL, None, Some(Position { x: 5014, y: 5000 }), false, None);
        p_run.run = Some(true);
        h.advance_ms(200);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: Some(p_run) }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x03]);
        assert_eq!(h.net.melee.rmb_ground_walk(), Some((Position { x: 5014, y: 5000 }, true)));

        h.net.approach.run = false;
        h.move_hero(5004, 5000);
        h.advance_ms(200);
        h.feed.publish_fire_bolt_hold(Some(FireBoltHoldInput { gesture: g, aim: None }));
        let now = h.net.now_ms();
        h.net.tick_fire_bolt(now);
        assert_eq!(h.drain_opcodes(), vec![0x03]);
    }
}
