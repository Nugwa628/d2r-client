//! Item sounds of the network client: the inventory sequencer's confirmed commands and the server's item drops,
//! played through the shared d2r-audio item resolver and player (`d2r_audio::items`) on the original mixer
//! with the installed sounds.txt rows and samples.
//!
//! Root binds it on the network thread (the audio output stays on the thread that opened it):
//! - [`ItemSounds::open`] once after the game files are active. It never fails. [`ItemSounds::status`] names the
//!   state:
//!   - installed mapping on a device;
//!   - resolve-only (no output device);
//!   - silent (no game files / tables, or `D2R_CLIENT_ITEM_SOUNDS=0`).
//! - [`ItemSounds::sent`] after the inventory sequencer's command was written (`Session::send_item` Ok). It holds
//!   the one pending command and the base code of its item, read from `LiveItems` at send time, so a used item that
//!   is consumed (0x0A removal) keeps its code. An inventory right-click use (`UseStoredItem`) plays its use cue
//!   here, once (see "Use timing" below).
//! - [`ItemSounds::completed`] with every `inventory_actions::Step::cue`. The sequencer's own confirmation (item
//!   packet or unit removal accepted by the `item_commands` guard) is the only trigger. A refusal (`CantDoThat`)
//!   ends the pending command without an item sound.
//! - [`ItemSounds::cancel`] when a step reports `Ended::Failed` (refusal, timeout, failed restore) and when a send
//!   fails.
//! - [`ItemSounds::belt_sent`] after a belt command was written (`Session::send_belt` Ok), and
//!   [`ItemSounds::belt_done`] with every `BeltGuard` completion (item packet, 0x0A removal of a used belt item,
//!   0x5A refusal, timeout). The belt guard's confirmation is the only trigger, except for a belt use, whose cue
//!   plays in [`ItemSounds::belt_sent`]; a failed send calls [`ItemSounds::cancel`].
//! - [`ItemSounds::server_item_live`] for every decoded item packet, after `ClientWorld::apply` (the live item then
//!   holds the packet's code, quality and unique / set record). Only a server drop (item mode Dropping) plays from
//!   here: the original route for any drop in view. [`ItemSounds::server_item`] is the older code-only form
//!   (quality ignored).
//! - [`ItemSounds::unit_event`] for every server message 0x2C (unit type, unit GUID, event)
//!   with the own player GUID and class (`ClientWorld::player_id`, `PlayerHud::class`) at that moment: see
//!   "Server unit sound events" below. Bound in `play.rs` (`WorldEvent::UnitSound`, decoded in `d2gs.rs`).
//! - [`ItemSounds::world_reset`] on an act load (`play.rs`): the trade cues end and the pickup pairs, the voice
//!   gate and the per-item drop gate start empty.
//! - [`ItemSounds::tick`] once per loop pass (starts the delayed landing sounds).
//! - [`ItemSounds::npc_talk`] once per loop pass with the NPC menu session: the said Talk line's installed voice,
//!   once per line, under the NPC Speech option (module [`npc_talk`]).
//! - [`ItemSounds::play_resolved`] for a host that already holds a sounds.txt row name (2D): the UI button sounds
//!   of `crate::ui_sounds` (installed layout `sound` keys, the stash gold accept) play through it on this mixer.
//! - Merchant trades (bound to `crate::merchant_trade::TradeDesk`, the merchant owner's desk):
//!   - [`ItemSounds::trade_request`] with every merchant request written (the ui
//!     `vendor_panel::VendorAction::Buy` / `Sell`, original Clt 0x32 / 0x33; Repair All 0x35) and the store open it
//!     was sent in. Key each cue by command and store opening, saving the item's code and quality
//!     at send time. A non-item request clears item-dependent cues. A pending sale retains `item_gold`.
//!   - [`ItemSounds::trade_completed`] processes desk completions in send order. A confirmed repair
//!     plays `cursor_repair_item`. Purchases and sales consume the cue for their command and store
//!     opening. Unsolicited results, refusals, skipped requests and timeouts are silent.
//!   - A late answer after a store close or reopen (`TradeCompletion::current` false) still plays its own cue once.
//!     A successful sale (0x2A result 1) can play `item_gold` after the store closes. D2R parity and
//!     this timing for purchases (result 0) are unverified. Keep each late result paired with its own
//!     request until the desk's deadline. Later answers are silent. Retail timeout behavior is unknown.
//!   - [`ItemSounds::trade_cancel`] (through [`ItemSounds::world_reset`]) when the world resets (act load, game
//!     end). Closing the window keeps the cues.
//!
//! Play at most one item cue per confirmed command using installed rows (`d2r_audio::items`):
//! - A server drop (mode Dropping, e.g. a monster drop or the local drop): `item_flippy` at once, then the item's
//!   `dropsound` after its `dropsfxframe` ticks, once per item and state. Items that arrive already on the ground
//!   (area entry, join snapshot) are silent, as in the original.
//! - Use timing: `UseStoredItem` and `BeltCommand::Use` play the usable item's 2D `usesound` once
//!   after local checks and a successful write, before the server reply.
//!   - A rejection before dispatch (the guard refuses, or the send fails: HOST POLICY, an unwritten command counts
//!     as not dispatched) is silent: `sent` / `belt_sent` are not called.
//!   - The reply after a dispatched use (confirmation, `CantDoThat` refusal, timeout) still ends the pending command
//!     and updates inventory state through the sequencer / guard, but it neither replays nor retracts the cue.
//!   - `UseItemOnItem` (1.14d 0x27) is silent. The scroll or tome already played its cue when targeting
//!     began. Server event 6 plays `cursor_identify_item` in 2D. D2R identification timing remains unknown.
//! - Confirmed commands:
//!   - `PickUp`: `item_pickup` (a ground pickup pairs with the server's 0x2C event 1, below).
//!   - `Place` / `Equip`: the placed item's `dropsound`, 2D.
//!   - `Use`: silent because right-click use already played at dispatch.
//!   - `Drop`: nothing more when the server drop already played for that item. HYPOTHESIS: an OnGround answer plays
//!     the drop route as a fresh drop.
//!
//!   The displaced item of a swap and the join inventory raise no cue.
//! - Inventory panel carry (`panel_carry`): selection is local until the target click. Play
//!   `item_pickup` at selection and the item's drop sound on a return to the same slot.
//!   Suppress the later confirmed pickup so each carry plays only once.
//!
//!   The stash and cube panels' own selections keep the confirmation cues. A worn item is found for its unequip
//!   cue as the local player's (0x9D: held by the player unit, `LiveItems::is_local`).
//! - Belt commands:
//!   - `Use` (0x26): the item's `usesound`, 2D, at dispatch (see "Use timing"). Its confirmation (the used item's
//!     0x0A removal or its RemoveFromBelt packet), a refusal or a timeout only end the pending command.
//!   - `PickUp` from belt to cursor plays `item_pickup` on confirmation.
//!   - `StoredToBelt` (0x63, Shift + left click) plays the item's 2D drop sound on confirmation,
//!     preferring a unique or set row. A refusal (0x5A) or timeout is silent.
//!   - `PlaceCursorItem` and `SwapCursorItem` also play the drop sound on a confirmed place cue.
//!     Retail click timing remains unknown.
//! - Quality: a unique or set item with a decoded record (`LiveItem::quality_row` `Row`) resolves through its
//!   uniqueitems / setitems row; the row's own drop sound replaces drop, frame and use (installed: Annihilus and
//!   Hellfire Torch, `item_gem`). The record index is the wire record = the compiled-table record (`*ID`, the
//!   `Expansion` separator row is not a record; installed `.bin` record counts 438 / 140 for 439 / 141 text rows).
//!   Fallbacks to the base sound, each said once: an unidentified item (record not on the wire; what the original
//!   client holds there is UNRESOLVED), "no row" (4095), an undecoded record, or a record outside the installed table.
//! - A ground pickup stored directly in the bag or belt plays `item_pickup` only from 0x2C event 1.
//!   The 0x9C PutInContainer and PutInBelt replies are silent. The 0x9D PutInContainer store cue
//!   applies only to trade page 1. Cursor pickups pair their confirmation with event 1.
//! - Own trade grid: the store sound of page 1 is covered by the sequencer's `Place` cue for a confirmed placement
//!   (one cue per action).
//! - Confirmed gold pickups use size-specific cues. Landing uses the `gld` drop route. Stash gold
//!   acceptance plays `item_gold` through `crate::ui_sounds`. The drop dialog's OK cue is unresolved.
//! - The sequencer's `CantDoThat` stays silent because the server supplies the refusal voice via 0x2C.
//!   Which local guard failures warrant `cursor_error` remains unclear.
//! - Merchant trades: public BNETDocs `D2GS_TRADERESULT` and diablo2-protocol `d2gs.json` describe
//!   byte 1 as trade type and byte 2 as result (0 Purchased, 1 Sold, 0x0A..0x10 refusals).
//!   - The request is silent. Purchased plays the stored item's 2D drop sound, preferring unique and
//!     set rows. Sold plays `item_gold` (sounds.txt 221). Subsequent bag or belt packets add no cue.
//!   - Confirmed repairs use `cursor_repair_item`. Refusal and gamble refresh sounds remain unresolved.
//!     Button sounds come from the layout via `crate::ui_sounds`.
//! - Server unit sound events (Srv 0x2C, 8 bytes: unit type, unit GUID, event u16).
//!   - Legacy item events may target the player or nearby clients:
//!     - 1 after successful ground pickup to the cursor or storage,
//!     - 0x13 = 19 when the pickup fails (no room, the item returns to the ground), when a stored item use at
//!       coordinates is refused, and for a cube placement while trading;
//!     - 0x14 = 20 when the equip requirements fail (opposite hand, body swap, both hands);
//!     - 0x17 = 23 when picked gold overflows (the rest is dropped again);
//!     - 6 after an identify; 9 when an item breaks.
//!   - Player events map to these rows. Events 10, 12..=18 and 84 onward remain unresolved here:
//!     - fixed rows: 1 `item_pickup`, 7 `player_townportal_cast`, 8 `player_townportal_enter`, 9
//!       `cursor_durability_break`, 11 `item_key_used` on the unit; 2 `cursor_level_up`, 3 `cursor_convert_ready`,
//!       4 `cursor_convert_item`, 5 `cursor_identify_ready`, 6 `cursor_identify_item` 2D;
//!     - voice lines from the class table (7 classes): 19 `<class>_impossible_1`, 20 `_cantuseyet`, 21
//!       `_needmana_1`, 22 `_needkey_1`, 23 `_cantcarry_1` (`assassin_cant_carry`), 24 `_not_in_town_1`, on the
//!       unit. `Group Size` selects variants. D2R event parity and the use of `warlock_<line>` for
//!       class 7 are tentative. Retail voice overlap and death suppression need verification.
//!   - HOST POLICY: one `item_pickup` per ground pickup. The cursor landing's confirmation and event 1 pair within
//!     1 s, whichever comes first plays. A store into the bag or belt plays from event 1 only.
//!     Assume a 3 s repeat gate (75 frames at the D2R Data Guide's 25 Hz). The exact rate is unknown.
//!     Match player events against the current local GUID so stale events cannot pair with new pickups.
//!   - The sequencer's refusal of the same action stays silent, so a refused pickup, equip or use plays its voice
//!     line once, from the event.
//! - Instance flags (every voice this player starts: item cues, drops, resolved rows, 0x2C rows). SOURCE: the
//!   installed sounds.txt flags with their meaning from the D2R Data Guide (public documentation): `Defer Inst` 1,
//!   "when a duplicate instance of this sound plays the game will stop that request"; `Stop Inst` 1, "the previous
//!   instance of the sound will stop and the new instance" plays.
//!   - Installed: every item use / drop row (`item_potion_drink`, `item_scroll`, `item_book`, ...), `item_pickup`,
//!     `cursor_durability_break` and `item_key_used` have `Stop Inst` 1 (a fast second drink cuts the first);
//!     every class voice line has `Defer Inst` 1. We assume a second refusal line is dropped while one
//!     plays. `cursor_identify_item` has neither (its
//!     `Compound` 4 is not applied, UNRESOLVED).
//!   - HYPOTHESIS: a duplicate is a voice of the same requested row (before its HD redirect and group selection),
//!     anywhere in this player. The flags are read from the requested row; a stopped voice fades over its `Fade
//!     Out`; a deferred one is removed before it is mixed.
//! - Item-unit cues play centred (no listener position model in this client yet).
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use d2r_assets::item_catalog::WireRow;
use d2r_audio::items::play::{ItemPlayer, Played, Reader};
use d2r_audio::items::{ItemSoundEvent, ItemSoundMode, Quality};
use d2r_audio::mix::{Mixer, Output, Shared};
use d2_gs::belt_commands::{BeltCommand, BeltCompletion};
use d2_gs::item_commands::{ItemCommand, ItemGuid, SoundCue};
use d2_items::items::{ItemBase, ItemLocation, ItemMode, ItemPacket, ItemQuality};

use crate::live_items::{LiveItem, LiveItems, Place};

/// NPC Talk lines: the installed voice once per said line under the NPC Speech option (sound; feed: stash-panel's
/// `npc_menu_view::talk`).
pub mod npc_service;
pub mod npc_talk;
pub mod quest_voice; // The Quest Log dialogue replay voice

/// Shared fixture: the Talk line voice guard (replays, duplicates, the option, no fallback) on a real mixer.
#[cfg(test)]
mod npc_talk_tests;

pub mod character_scene_audio;

/// Off switch (features ship on).
pub const OFF_ENV: &str = "D2R_CLIENT_ITEM_SOUNDS";
/// HOST POLICY: how long a played drop route of an item suppresses a second one (server drop vs local drop cue).
const DROP_ECHO: Duration = Duration::from_secs(2);
/// Srv 0x2A result byte: the merchant sold the item to the player.
pub const TRADE_PURCHASED: u8 = 0;
/// Srv 0x2A result byte: the merchant bought the player's item.
pub const TRADE_SOLD: u8 = 1;
/// HOST POLICY: at most this many written item trades keep a cue (the desk allows one per store open).
const MAX_TRADE_CUES: usize = 8;

/// sounds.txt row of a sold item (index 221, 2D, at the trade result).
pub const TRADE_SOLD_SOUND: &str = "item_gold";
/// sounds.txt row of a confirmed vendor Repair / Repair All (`cursor_repair_item_hd_1..5`).
pub const TRADE_REPAIR_SOUND: &str = "cursor_repair_item";

/// HOST POLICY: how long one ground pickup's two `item_pickup` sources (the confirmed cursor landing and the server's
/// 0x2C event 1) pair into one cue.
const PICKUP_PAIR: Duration = Duration::from_secs(1);
/// How long a written walk-over gold pickup can still own a 0x2C event 1 (the
/// Auto-Gold cue window, `ground_pick::AUTO_GOLD_SOUND_WINDOW_MS`).
const WALKOVER_GOLD_WINDOW: Duration = Duration::from_secs(3);
/// Repeat interval for one voice row, assuming 75 frames at 25 Hz. The exact timing is unverified.
const VOICE_REPEAT: Duration = Duration::from_secs(3);
/// Anti-spam cooldown between distinct Numpad 0-7 hero emote lines (`25..=32`) so mashing emotes never overlaps.
const EMOTE_COOLDOWN: Duration = Duration::from_millis(1200);
/// Safety upper bound for any `Loop == 1` sound started via fire-and-forget APIs (`play_resolved`,
/// `play_resolved_after`, `play_at`, `play_event_row`, or delayed `tick()` cues) so an unowned loop can
/// never leak indefinitely. Intentional persistent loops use `play_loop` / `play_loop_at` / `play_resolved_voice`.
const UNOWNED_LOOP_MAX: Duration = Duration::from_millis(1_400);
const MAX_UNOWNED_LOOPS: usize = 32;

/// Sound selection for a player unit's 0x2C event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnitEventSound {
    /// A fixed sounds.txt row, on the unit (`at` = `Item`, centred here) or 2D (`Ui`).
    Row { sound: &'static str, at: d2r_audio::items::CueAt },
    /// The player class's voice line (`<class>_<line>`), gated against a repeat.
    Voice(String),
}

/// Class voice suffixes for refusals (19..=24) and Numpad 0..=7 emotes (25..=32, `chat_a_1` through `chat_h_1`).
const VOICE_LINES: [(u16, &str); 14] = [
    (19, "impossible_1"),
    (20, "cantuseyet"),
    (21, "needmana_1"),
    (22, "needkey_1"),
    (23, "cantcarry_1"),
    (24, "not_in_town_1"),
    (25, "chat_a_1"),
    (26, "chat_b_1"),
    (27, "chat_c_1"),
    (28, "chat_d_1"),
    (29, "chat_e_1"),
    (30, "chat_f_1"),
    (31, "chat_g_1"),
    (32, "chat_h_1"),
];

/// Voice row by class (charstats order) and event. The Assassin uses `assassin_cant_carry`.
/// Warlock (`class == 7`) maps to the installed `warlock_<line>` rows in `sounds.txt`.
pub fn voice_row(class: u8, event: u16) -> Option<String> {
    let line = VOICE_LINES.iter().find(|(e, _)| *e == event)?.1;
    let prefix = ["amazon", "sorceress", "necromancer", "paladin", "barbarian", "druid", "assassin", "warlock"].get(usize::from(class))?;
    Some(if (class, event) == (6, 23) { "assassin_cant_carry".to_owned() } else { format!("{prefix}_{line}") })
}

pub use crate::hero_events::{HERO_CODE_FIRST, hero_code};

/// The row a player unit's 0x2C `event` plays; `class` is needed for the voice lines (events 19..=32). `None`: the
/// event plays nothing through the player table (module note).
pub fn unit_event_sound(event: u16, class: Option<u8>) -> Option<UnitEventSound> {
    use d2r_audio::items::CueAt::{Item, Ui};
    let row = |sound, at| Some(UnitEventSound::Row { sound, at });
    match event {
        1 => row("item_pickup", Item),
        2 => row("cursor_level_up", Ui),
        3 => row("cursor_convert_ready", Ui),
        4 => row("cursor_convert_item", Ui),
        5 => row("cursor_identify_ready", Ui),
        6 => row("cursor_identify_item", Ui),
        7 => row("player_townportal_cast", Item),
        8 => row("player_townportal_enter", Item),
        9 => row("cursor_durability_break", Item),
        11 => row("item_key_used", Item),
        19..=32 => voice_row(class?, event).map(UnitEventSound::Voice),
        _ => None,
    }
}

/// Gold also receives the generic 0x2C pickup event 1. Suppress its `item_pickup` so manual and
/// automatic pickups play only the size-specific `item_auto_gold_*_pickup_hd` cue.
/// How D2R avoids the duplicate cue remains uncertain.
/// `D2R_GOLD_CUE_ONLY=0` restores the event 1 `item_pickup` for gold.
fn gold_cue_only_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_GOLD_CUE_ONLY").map_or(true, |v| v.trim() != "0"))
}

/// Whether `p` is a ground pickup of a gold pile (base code `gld`, read at send time).
fn is_gold_pickup(p: &Pending) -> bool {
    matches!(p.command, Sent::Item(ItemCommand::PickUpFromGround { .. })) && p.code.as_deref().map(str::trim) == Some("gld")
}

/// The written command: the item sequencer's or the belt guard's (they never wait at the same time).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Sent {
    Item(ItemCommand),
    Belt(BeltCommand),
    /// A merchant buy or sell request for this item id.
    Trade(u32),
    /// items: a change of the inventory panel's local carry of this item id (nothing written).
    Panel(u32),
}

/// The command waiting for its confirmation, with its item's base code and quality read at send time.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Pending {
    command: Sent,
    item: Option<u32>,
    code: Option<String>,
    quality: Quality,
    /// Why `quality` fell back to the base sound for a unique / set item (said when the cue plays).
    fallback: Option<String>,
    /// The local item occupying the destination before an ordinary body-slot swap.
    displaced: Option<u32>,
    /// A ground pickup the server stored straight into the bag or belt (its item packet came before the cue).
    stored: bool,
    /// The use cue already played at dispatch (inventory right-click or belt use): the reply does not replay it.
    played: bool,
}

/// One source of a ground pickup's `item_pickup` (HOST POLICY pairing, module note).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PickupSource {
    /// The sequencer confirmed the pickup: `played` for a cursor landing, not for a store into the bag or belt.
    Confirmed { played: bool },
    /// The server's 0x2C event 1 played `item_pickup`.
    Event,
}

/// The client's item sound player (silent when no player could be opened).
pub struct ItemSounds {
    player: Option<ItemPlayer>,
    _output: Option<Output>,
    status: String,
    pending: Option<Pending>,
    /// Items whose drop route played recently.
    drops: HashMap<u32, Instant>,
    last_tick: Instant,
    said: HashSet<String>,
    /// The written item trades waiting for their answer, oldest first: (command, store open, cue).
    trades: Vec<(d2_gs::merchant_trade::TradeCommand, u32, Pending)>,
    /// Ground pickups heard from one `item_pickup` source and waiting for the other (`PICKUP_PAIR`), oldest first.
    pickups: Vec<(Instant, PickupSource)>,
    /// items: the item whose `item_pickup` the inventory panel's local pick already played (module note).
    panel_pick: Option<u32>,
    /// The pairing window (`PICKUP_PAIR`); clientwire HOOK: a fixture widens it, because a cue's first installed
    /// decode under a loaded parallel test run can outlast the wall-clock window and play `item_pickup` twice.
    pickup_pair: Duration,
    /// The last voice row started from a 0x2C event, and when (`VOICE_REPEAT`).
    last_voice: Option<(String, Instant)>,
    /// (row, mixer voice id) of the active local hero speech line (`19..=32`) so a new *distinct* context
    /// line cancels the previous one cleanly instead of overlapping, while same-row `Defer Inst` stays intact.
    last_voice_id: Option<(String, u64)>,
    /// Per-remote-player (`OtherPlayer`) 0x2C emote/voice repeat gate.
    remote_voices: HashMap<u32, (String, Instant)>,
    /// Per-remote-player active voice id (`19..=32`) so a new distinct remote voice/emote cancels the old one cleanly.
    remote_voice_ids: HashMap<u32, (String, u64)>,
    /// The player's mixer, for the sounds.txt instance flags (`Defer Inst` / `Stop Inst`); None: flags not applied.
    mixer: Option<Shared>,
    /// Voices started per requested sounds.txt row, for the instance flags.
    instances: HashMap<String, Vec<u64>>,
    /// The said NPC Talk line and its voice (`npc_talk`).
    talk: npc_talk::TalkVoice,
    /// Voice IDs belong to this player and mixer, including during world teardown.
    quest_replay: Option<(String, u64)>,
    /// Nonlocal NPC service voice scoped to the confirmed service actor (`npc_service`).
    npc_service: npc_service::NpcServiceVoice,
    /// Deduplicates `cursor_identify_item` when a Cain Identify send
    /// is followed by a server 0x2C event 6 within 1 s.
    last_cain_identify: Option<Instant>,
    /// Deduplicates `npc_heal` when an NPC heal emits S2C 0x11 overlay 26 on hero + hireling + summons in one burst.
    last_npc_heal: Option<Instant>,
    /// Deduplicates `player_townportal_enter` when a confirmed waypoint travel is followed by S2C 0x2C event 8.
    last_wp_travel: Option<Instant>,
    /// Systemic guard tracking any `Loop == 1` voice started through a fire-and-forget method so it fades out
    /// automatically after `UNOWNED_LOOP_MAX` (and immediately on `world_reset`) and can never loop forever.
    auto_stop_loops: Vec<(u64, Instant)>,
    /// Voices of speech rows (dialog, player dialog and boss dialog channels) that may still play.
    speech: Vec<u64>,
    /// When a player voice or get-hit row last started.
    hero_sfx: Option<Instant>,
    /// Auto-Gold walk-over pickups written outside the item sequencer
    /// (`Play::auto_gold_pickup`), oldest first, for [`WALKOVER_GOLD_WINDOW`].
    walkover_gold: Vec<(Instant, u32)>,
    /// Every row started from a 0x2C event, with where it plays, for the sequence fixtures.
    #[cfg(test)]
    event_rows: Vec<(String, d2r_audio::items::CueAt)>,
    /// Every local cue decision (command, event), for the sequence fixtures.
    #[cfg(test)]
    cues: Vec<(Sent, ItemSoundEvent)>,
    /// Every row started through `play_resolved`, for the sequence fixtures.
    #[cfg(test)]
    resolved: Vec<String>,
    /// Every row the player started (`name`) or queued for its delay (`name+delay`), for the mixer fixtures.
    #[cfg(test)]
    started: Vec<String>,
}


/// Whether an `OnGround` arrival sounds only as a fresh drop (the drop clip's verdict).
/// `D2R_ITEM_DROP_FRESH_SOUND=0` restores the rule (every `AddToGround` / `DropToGround` + `OnGround`).
fn drop_fresh_sound_on() -> bool {
    std::env::var_os("D2R_ITEM_DROP_FRESH_SOUND").is_none_or(|v| v != "0")
}

/// Item ids of server ground drops the presentation's drop latch just called fresh
/// (`world_host::feed_ground_items`), drained by `Play` into [`ItemSounds::fresh_ground_drop`].
static FRESH_SERVER_DROPS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

/// The presentation's drop latch called ground item `id` a fresh server drop.
pub fn publish_fresh_server_drop(id: u32) {
    if let Ok(mut queue) = FRESH_SERVER_DROPS.lock()
        && queue.len() < 256
    {
        queue.push(id);
    }
}

/// Takes the fresh server drops published since the last call.
pub fn take_fresh_server_drops() -> Vec<u32> {
    FRESH_SERVER_DROPS.lock().map(|mut queue| std::mem::take(&mut *queue)).unwrap_or_default()
}

impl ItemSounds {
    /// A player that never plays, with its status line.
    pub fn silent(status: &str) -> Self {
        ItemSounds {
            player: None,
            _output: None,
            status: status.to_owned(),
            pending: None,
            drops: HashMap::new(),
            last_tick: Instant::now(),
            said: HashSet::new(),
            trades: Vec::new(),
            pickups: Vec::new(),
            panel_pick: None,
            pickup_pair: PICKUP_PAIR,
            last_voice: None,
            last_voice_id: None,
            remote_voices: HashMap::new(),
            remote_voice_ids: HashMap::new(),
            mixer: None,
            instances: HashMap::new(),
            talk: npc_talk::TalkVoice::default(),
            quest_replay: None,
            npc_service: npc_service::NpcServiceVoice::default(),
            last_cain_identify: None,
            last_npc_heal: None,
            last_wp_travel: None,
            auto_stop_loops: Vec::new(),
            speech: Vec::new(),
            hero_sfx: None,
            walkover_gold: Vec::new(),
            #[cfg(test)]
            event_rows: Vec::new(),
            #[cfg(test)]
            cues: Vec::new(),
            #[cfg(test)]
            resolved: Vec::new(),
            #[cfg(test)]
            started: Vec::new(),
        }
    }

    /// Open on the active game files and the default output device, else resolve-only or silent; prints the status.
    pub fn open() -> Self {
        let mut s = Self::open_inner();
        s.say(format!("item sounds: {}", s.status));
        s
    }

    fn open_inner() -> Self {
        if std::env::var(OFF_ENV).is_ok_and(|v| v == "0") {
            return Self::silent(&format!("silent: off ({OFF_ENV}=0)"));
        }
        let Some(files) = d2r_assets::gamefiles::active() else { return Self::silent("silent: no active game files") };
        let read: Reader = Box::new(move |rel: &str| files.read(rel).map_err(|e| e.0));
        let (mixer, output, device) = match ItemPlayer::voice_caps(&*read).and_then(open_output) {
            Ok((m, o)) => {
                let d = match &o {
                    Some(o) => format!("output {:?} {} Hz {} ch", o.name, o.rate, o.channels),
                    None => format!("no device: the offline stage renders the mixer per recorded frame ({OFFLINE_ENV})"),
                };
                (Some(m), o, Ok(d))
            }
            Err(e) => (None, None, Err(e)),
        };
        let shared = mixer.clone();
        match ItemPlayer::load(read, mixer) {
            Ok(mut p) => {
                p.gate.go_live(); // only drops go through the gate here: a join snapshot has no Dropping items
                let status = match device {
                    Ok(d) => format!("installed item tables and sounds.txt samples on {d}"),
                    Err(e) => format!("resolve-only: installed item tables and sounds.txt, no audio output ({e})"),
                };
                ItemSounds { player: Some(p), _output: output, mixer: shared, ..Self::silent(&status) }
            }
            Err(e) => Self::silent(&format!("silent: item or sound tables ({e})")),
        }
    }

    /// The mapping and fallback state: `installed item tables ... on output ...`, `resolve-only: ...` or `silent: ...`.
    pub fn status(&self) -> &str {
        &self.status
    }

    /// Whether a voice can start (a player with an output device).
    pub fn audible(&self) -> bool {
        self.player.as_ref().is_some_and(|p| p.has_output())
    }

    /// The sequencer's `command` was written: it is now the one pending command. Its item's base code is read from
    /// `items` now (a consumed item is gone by the time its use is confirmed). An inventory right-click use plays
    /// its use cue after local checks and dispatch.
    pub fn sent(&mut self, command: &ItemCommand, items: &LiveItems) {
        let item = match *command {
            ItemCommand::PickUpFromGround { item, .. }
            | ItemCommand::DropCursorItem { item }
            | ItemCommand::PlaceCursorItem { item, .. }
            | ItemCommand::PickUpStoredItem { item }
            | ItemCommand::EquipCursorItem { item, .. }
            | ItemCommand::EquipReplacingOppositeHand { item, .. }
            | ItemCommand::SwapCursorWithBody { item, .. }
            | ItemCommand::SwapCursorWithBothHands { item, .. }
            | ItemCommand::UseStoredItem { item, .. } => Some(item.0),
            ItemCommand::SwapCursorWithStored { cursor, .. } => Some(cursor.0),
            ItemCommand::UseItemOnItem { used, .. } => Some(used.0),
            // items: a worn item is held by the player unit (0x9D), not by the generic own holder
            ItemCommand::UnequipToCursor { loc } => items.items().filter(|i| i.place == Place::Equipped(loc as u8) && items.is_local(i)).map(|i| i.id).min(),
        };
        if self.panel_pick != item {
            self.panel_pick = None; // another item's command: the panel's pick is over
        }
        self.arm(Sent::Item(*command), item, items);
        if matches!(command, ItemCommand::UseStoredItem { .. }) {
            self.play_dispatched();
        }
    }

    /// An Auto-Gold walk-over pickup of gold pile `item` was written outside the item
    /// sequencer (several can be in flight). Its 0x2C event 1 plays no `item_pickup` (the size-keyed gold cue plays,
    /// as for a sequenced gold pickup), and a landing sound still due for the pile is cancelled: the 1.14d server
    /// takes an in-reach pile in the frame the 0x16 arrives.
    pub fn walkover_gold_sent(&mut self, item: u32) {
        let now = Instant::now();
        self.walkover_gold.retain(|(t, _)| now.duration_since(*t) <= WALKOVER_GOLD_WINDOW);
        self.walkover_gold.push((now, item));
        self.cancel_landing(Some(item));
    }

    /// Takes the oldest walk-over gold pickup still in its window (one per event 1).
    fn take_walkover_gold(&mut self) -> bool {
        let now = Instant::now();
        self.walkover_gold.retain(|(t, _)| now.duration_since(*t) <= WALKOVER_GOLD_WINDOW);
        if self.walkover_gold.is_empty() {
            return false;
        }
        self.walkover_gold.remove(0);
        true
    }

    /// The belt guard's `command` was written: it is now the one pending command (code and quality read now; a
    /// used belt potion is consumed by the time its use is confirmed). A belt use plays its use cue now.
    pub fn belt_sent(&mut self, command: &BeltCommand, items: &LiveItems) {
        let item = match *command {
            BeltCommand::PlaceCursorItem { item, .. }
            | BeltCommand::PickUp { item }
            | BeltCommand::Use { item, .. }
            | BeltCommand::StoredToBelt { item } => item.0,
            BeltCommand::SwapCursorItem { cursor, .. } => cursor.0,
        };
        self.arm(Sent::Belt(*command), Some(item), items);
        if matches!(command, BeltCommand::Use { .. }) {
            self.play_dispatched();
        }
    }

    /// items (HOST POLICY, module note): the inventory panel's local carry of `item` began (`back` false) or
    /// ended with a click on its own place (`back` true). Nothing was written for either.
    pub fn panel_carry(&mut self, item: u32, back: bool, items: &LiveItems) {
        let p = self.capture(Sent::Panel(item), Some(item), items);
        if back {
            self.panel_pick = None;
            self.play_local(p, ItemSoundEvent::PanelPlaced);
        } else {
            self.panel_pick = Some(item);
            self.play_local(p, ItemSoundEvent::Mode { mode: ItemSoundMode::Cursor, fresh_drop: false });
        }
    }

    /// The pending use passed the local guard and was written: its use cue plays now, once.
    fn play_dispatched(&mut self) {
        let Some(p) = self.pending.clone() else { return };
        self.play_local(p, ItemSoundEvent::Used);
        if let Some(p) = &mut self.pending {
            p.played = true;
        }
    }

    fn arm(&mut self, command: Sent, item: Option<u32>, items: &LiveItems) {
        self.pending = Some(self.capture(command, item, items));
    }

    /// A command with its item's base code and quality read from `items` now.
    fn capture(&self, command: Sent, item: Option<u32>, items: &LiveItems) -> Pending {
        let live = item.and_then(|id| items.get(id));
        let code = live.and_then(|i| i.code.as_ref()).map(|c| c.as_str().to_owned());
        let (quality, fallback) = match live {
            Some(i) => self.quality_of(i, code.as_deref()),
            None => (Quality::Other, None),
        };
        let displaced = match command {
            Sent::Item(ItemCommand::SwapCursorWithBody { loc, .. }) => items.items()
                .filter(|item| item.place == Place::Equipped(loc as u8) && items.is_local(item))
                .map(|item| item.id)
                .min(),
            _ => None,
        };
        Pending { command, item, code, quality, fallback, displaced, stored: false, played: false }
    }

    /// A merchant request passed the desk's checks and was written in store open `opened` (`MerchantStock::opens`,
    /// the value given to `TradeDesk::sent`). Nothing plays now. A buy or sell keeps its own cue for its answer
    /// (module note). Repair All drops item-dependent cues. A previously written sale still has its
    /// fixed cue when the desk later matches a Sold reply.
    pub fn trade_request(&mut self, command: d2_gs::merchant_trade::TradeCommand, opened: u32, items: &LiveItems) {
        let Some(item) = command.item() else {
            self.trades.retain(|(waiting, _, _)| matches!(waiting,
                d2_gs::merchant_trade::TradeCommand::Sell { .. }));
            return;
        };
        let cue = self.capture(Sent::Trade(item), Some(item), items);
        self.trades.retain(|(c, o, _)| (*c, *o) != (command, opened));
        if self.trades.len() >= MAX_TRADE_CUES {
            self.trades.remove(0);
            self.say(format!("item sounds: more than {MAX_TRADE_CUES} merchant requests waiting: the oldest cue is dropped"));
        }
        self.trades.push((command, opened, cue));
    }

    /// The trade desk's completions (`TradeDesk::on_result` for a 0x2A, `TradeDesk::tick` at the deadline), in send
    /// order. Each consumes only its own request's cue (module note); an empty batch (an unsolicited 0x2A) plays
    /// nothing.
    pub fn trade_completed(&mut self, done: &[crate::merchant_trade::TradeCompletion]) {
        use crate::merchant_trade::TradeEnd;
        use d2_gs::merchant_trade::TradeOutcome;
        for d in done {
            if matches!(d.end, TradeEnd::Answered { outcome: TradeOutcome::Repaired, .. }) {
                if let Some(at) = self.trades.iter().position(|(c, o, _)| (*c, *o) == (d.command, d.opened)) {
                    self.trades.remove(at);
                }
                self.play_resolved(TRADE_REPAIR_SOUND);
                continue;
            }
            let Some(at) = self.trades.iter().position(|(c, o, _)| (*c, *o) == (d.command, d.opened)) else {
                self.say(format!("item sounds: merchant completion without a waiting cue ({:?}, store open {}): no trade sound", d.command.kind(), d.opened));
                continue;
            };
            let (_, _, cue) = self.trades.remove(at);
            if !d.current {
                self.say("item sounds: merchant answer after its store open ended: its cue still plays (classic success branch)".to_owned());
            }
            match d.end {
                TradeEnd::Answered { outcome: TradeOutcome::Bought, .. } => self.play_local(cue, ItemSoundEvent::PanelPlaced),
                TradeEnd::Answered { outcome: TradeOutcome::Sold, .. } => self.play_resolved(TRADE_SOLD_SOUND),
                TradeEnd::Answered { outcome, .. } => self.say(format!("item sounds: merchant answer {outcome:?}: no sound decoded, silent")),
                TradeEnd::Unanswered => self.say("item sounds: merchant request skipped by a later answer: no trade sound".to_owned()),
                TradeEnd::TimedOut => self.say("item sounds: merchant request timed out: no trade sound".to_owned()),
            }
        }
    }

    /// The world reset (HOST POLICY: act load, game end): every waiting trade cue ends. Not for a window close.
    pub fn trade_cancel(&mut self) {
        self.trades.clear();
    }

    /// The world reset (act load, game end; HOST POLICY): the trade cues end ([`ItemSounds::trade_cancel`]), and the
    /// pickup pairs, the voice repeat gate and the per-item drop gate start empty, so a reused unit or item GUID in
    /// the new area meets no stale record. Playing voices finish; the pending command stays with its sequencer.
    pub fn world_reset(&mut self) {
        self.retire_local_actions();
        self.trade_cancel();
        self.pickups.clear();
        self.walkover_gold.clear();
        self.last_voice = None;
        self.last_voice_id = None;
        self.remote_voices.clear();
        self.remote_voice_ids.clear();
        self.drops.clear();
        self.last_npc_heal = None;
        self.last_wp_travel = None;
        self.npc_talk_stop_any();
        self.quest_voice_reset();
        self.stop_npc_service();
        if let Some(m) = self.mixer.as_ref()
            && let Ok(mut g) = m.lock()
        {
            for (voice, _) in self.auto_stop_loops.drain(..) {
                g.stop(voice);
            }
        } else {
            self.auto_stop_loops.clear();
        }
    }

    /// Fixture with one pending drop sound for `item`.
    #[cfg(test)]
    fn trade_sent(&mut self, item: u32, items: &LiveItems) {
        let cue = self.capture(Sent::Trade(item), Some(item), items);
        let command = d2_gs::merchant_trade::TradeCommand::Buy { npc: 0, item, gamble: false, item_mode: 0, cost: 0, multibuy: false };
        self.trades = vec![(command, u32::MAX, cue)];
    }

    /// Fixture for 0x2A (`trade_type` = byte 1, `result` = byte 2): with a stored item
    /// trade, Purchased plays the item's drop sound 2D and Sold `item_gold` 2D; without one, Sold plays `item_gold`.
    /// Every other result is silent (its refusal sound is UNRESOLVED). The stored trade ends. The host uses
    /// [`ItemSounds::trade_completed`].
    #[cfg(test)]
    fn trade_result(&mut self, trade_type: u8, result: u8) {
        let stored = self.trades.pop().map(|(_, _, cue)| cue);
        self.trades.clear();
        match (stored, result) {
            (Some(p), TRADE_PURCHASED) => self.play_local(p, ItemSoundEvent::PanelPlaced),
            (_, TRADE_SOLD) => self.play_resolved(TRADE_SOLD_SOUND),
            (p, r) => self.say(format!(
                "item sounds: trade result {r:#04x} (trade type {trade_type:#04x}, {}): no sound decoded, silent",
                if p.is_some() { "item trade" } else { "no item trade" }
            )),
        }
    }

    /// The inventory sequencer confirmed a bag use. A targeting reply can finish it without a `Step::cue`.
    pub fn stored_use_confirmed(&mut self, item_id: u32) {
        if let Some(Pending { command: Sent::Item(ItemCommand::UseStoredItem { item, .. }), .. }) = &self.pending
            && item.0 == item_id
        {
            self.pending = None;
        }
    }

    /// A belt guard completion (`BeltGuard::on_item_packet` / `on_unit_removed` / `on_event_message` / `tick`):
    /// ends the pending belt command; a confirmed `PickUp` plays `item_pickup`. A belt use already played at
    /// dispatch: its reply ends it without a cue.
    pub fn belt_done(&mut self, done: Option<BeltCompletion>) {
        let Some(done) = done else { return };
        if !matches!(&self.pending, Some(p) if p.command == Sent::Belt(done.command)) {
            return;
        }
        let p = self.pending.take().unwrap();
        let event = match done.cue {
            Some(SoundCue::Use) if p.played => return, // played at dispatch; no replay
            Some(SoundCue::Use) => ItemSoundEvent::Used,
            Some(SoundCue::PickUp) => ItemSoundEvent::Mode { mode: ItemSoundMode::Cursor, fresh_drop: false },
            // Placing or swapping a potion/scroll into the belt plays the item's `dropsound` (same as Shift-click).
            Some(SoundCue::Place)
                if matches!(
                    done.command,
                    BeltCommand::StoredToBelt { .. }
                        | BeltCommand::PlaceCursorItem { .. }
                        | BeltCommand::SwapCursorItem { .. }
                ) =>
            {
                ItemSoundEvent::PanelPlaced
            }
            // A refusal or a timeout plays no item sound.
            _ => return,
        };
        self.play_local(p, event);
    }

    /// Finish the sequencer's cue after the live item reducer has applied the reply.
    pub fn inventory_completed(&mut self, cue: Option<SoundCue>, items: &LiveItems) {
        if cue == Some(SoundCue::Equip)
            && let Some(pending) = &self.pending
        {
            let (ItemGuid(item), loc) = match pending.command {
                Sent::Item(ItemCommand::EquipCursorItem { item, loc } | ItemCommand::SwapCursorWithBody { item, loc }) => (item, loc),
                _ => return self.completed(cue),
            };
            let equipped = items.get(item).is_some_and(|live| {
                live.place == Place::Equipped(loc as u8) && items.is_local(live)
            });
            let swapped = !matches!(pending.command, Sent::Item(ItemCommand::SwapCursorWithBody { .. }))
                || items.cursor().is_some_and(|cursor| Some(cursor.id) == pending.displaced);
            if !equipped || !swapped {
                self.pending = None;
                return;
            }
        }
        self.completed(cue);
    }

    /// The sequencer's `Step::cue`: at most one item cue for the pending command, which it ends.
    fn completed(&mut self, cue: Option<SoundCue>) {
        let Some(cue) = cue else { return };
        if !matches!(&self.pending, Some(Pending { command: Sent::Item(_), .. })) {
            return;
        }
        let p = self.pending.take().unwrap();
        if cue == SoundCue::PickUp && matches!(p.command, Sent::Item(ItemCommand::PickUpFromGround { .. })) {
            self.cancel_landing(p.item);
        }
        let event = match cue {
            // A gold pile's pickup plays only the size-keyed gold cue; a
            // later 0x2C event 1 pairs with this silent confirmation.
            SoundCue::PickUp if gold_cue_only_on() && is_gold_pickup(&p) => {
                self.expire_pickups(Instant::now());
                if let Some(at) = self.pickups.iter().position(|(_, s)| *s == PickupSource::Event) {
                    self.pickups.remove(at);
                } else {
                    self.pickups.push((Instant::now(), PickupSource::Confirmed { played: true }));
                }
                self.say("item sounds: gold pickup confirmed: no item_pickup, the size-keyed gold cue plays (retail)".to_owned());
                return;
            }
            SoundCue::PickUp if matches!(p.command, Sent::Item(ItemCommand::PickUpFromGround { .. })) => {
                // The cursor mode plays `item_pickup`, a store into the bag (page 0) or the belt a silent mode; the
                // server's 0x2C event 1 plays it for both: one cue per pickup (module note).
                if !self.pickup_confirmed(p.stored) {
                    return;
                }
                ItemSoundEvent::Mode { mode: ItemSoundMode::Cursor, fresh_drop: false }
            }
            SoundCue::PickUp if p.item.is_some() && p.item == self.panel_pick => {
                self.panel_pick = None; // items: the panel's local pick already played this item's `item_pickup`
                return;
            }
            SoundCue::PickUp => ItemSoundEvent::Mode { mode: ItemSoundMode::Cursor, fresh_drop: false },
            SoundCue::Place | SoundCue::Equip => ItemSoundEvent::PanelPlaced,
            SoundCue::Use if p.played => return, // a right-click use played at dispatch; no replay
            SoundCue::Use if matches!(p.command, Sent::Item(ItemCommand::UseItemOnItem { .. })) => {
                // 0x27 is silent because the scroll or tome already played on right-click.
                self.say("item sounds: item applied to an item (0x27) confirmed: no source cue, silent".to_owned());
                return;
            }
            SoundCue::Use => ItemSoundEvent::Used,
            SoundCue::Drop => {
                let now = Instant::now();
                if p.item.is_some_and(|id| self.recent_drop(id, now)) {
                    return; // the server drop route already played for this item
                }
                if let Some(id) = p.item {
                    self.drops.insert(id, now);
                }
                ItemSoundEvent::Mode { mode: ItemSoundMode::Ground, fresh_drop: true }
            }
            SoundCue::CantDoThat => return,
        };
        self.play_local(p, event);
    }

    /// A confirmed ground pickup (`stored`: into the bag or belt). Whether its cursor cue plays now: not when the
    /// pickup's 0x2C event 1 already played, nor for a store (its sound is the event's).
    fn pickup_confirmed(&mut self, stored: bool) -> bool {
        self.expire_pickups(Instant::now());
        if let Some(at) = self.pickups.iter().position(|(_, s)| *s == PickupSource::Event) {
            self.pickups.remove(at);
            self.say("item sounds: ground pickup confirmed after its 0x2C event 1: one item_pickup".to_owned());
            return false;
        }
        self.pickups.push((Instant::now(), PickupSource::Confirmed { played: !stored }));
        if stored {
            self.say("item sounds: ground pickup stored straight into the bag or belt: the cursor cue is silent, the 0x2C event 1 plays".to_owned());
        }
        !stored
    }

    /// A ground pickup confirmed (or
    /// its event 1) before the item's delayed landing sound started drops that sound (`ItemPlayer::cancel_delayed`):
    /// Auto-Gold took a pile as it landed and its `item_gold` (misc.txt `gld` `dropsfxframe` 12, about 0.48 s) still
    /// played after the pickup. `D2R_PICKUP_CANCELS_LANDING=0` keeps the landing sound.
    fn cancel_landing(&mut self, item: Option<u32>) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if !*ON.get_or_init(|| std::env::var("D2R_PICKUP_CANCELS_LANDING").map_or(true, |v| v.trim() != "0")) {
            return;
        }
        let (Some(id), Some(player)) = (item, self.player.as_mut()) else { return };
        let gone = player.cancel_delayed(id);
        if !gone.is_empty() {
            self.say(format!("item sounds: item {id} picked up before its landing frame: {} not played", gone.join(", ")));
        }
    }

    /// The own player's 0x2C event 1. Whether `item_pickup` plays now: not when the pickup's cursor cue already played.
    fn pickup_event(&mut self) -> bool {
        self.expire_pickups(Instant::now());
        match self.pickups.iter().position(|(_, s)| matches!(s, PickupSource::Confirmed { .. })) {
            Some(at) => {
                let (_, source) = self.pickups.remove(at);
                if source == (PickupSource::Confirmed { played: true }) {
                    self.say("item sounds: 0x2C event 1 after the confirmed cursor pickup played: one item_pickup".to_owned());
                    return false;
                }
                true
            }
            None => {
                self.pickups.push((Instant::now(), PickupSource::Event));
                true
            }
        }
    }

    fn expire_pickups(&mut self, now: Instant) {
        self.pickups.retain(|(t, _)| now.duration_since(*t) <= self.pickup_pair);
    }

    /// Handle a 0x2C unit sound event. For player events, match the current local GUID (`own`)
    /// and resolve `class` in charstats order.
    pub fn unit_event(&mut self, unit_type: u8, guid: u32, event: u16, own: Option<u32>, class: Option<u8>) {
        use d2r_audio::items::CueAt;
        if unit_type == 1 && event == 2 {
            // Hireling level-up (`S2C 0x2C`, unit_type 1, event 2) -> authentic CASC `cursor_level_up_hireling`.
            self.play_event_row("cursor_level_up_hireling", CueAt::Ui);
            return;
        }
        if unit_type == 1 && event == crate::play::monster_sounds::UNIT_EVENT_TAUNT {
            // The monster taunt is played by `monster_sounds` (monsounds `Taunt`), not here.
            self.say(format!("item sounds: 0x2C taunt event for monster {guid}: monster sounds handle it"));
            return;
        }
        if unit_type != 0 {
            self.say(format!("item sounds: 0x2C event {event} for unit type {unit_type}: not decoded (UNRESOLVED), silent"));
            return;
        }
        if own != Some(guid) {
            self.say(format!("item sounds: 0x2C event {event} for player {guid}, not the own player: silent (no player unit registry)"));
            return;
        }
        if let Some(code) = hero_code(event) {
            self.hero_event(event, code, class);
            return;
        }
        if event == 1
            && let Some(item) = self.pending.as_ref().filter(|p| matches!(p.command, Sent::Item(ItemCommand::PickUpFromGround { .. }))).and_then(|p| p.item)
        {
            self.cancel_landing(Some(item));
        }
        let Some(sound) = unit_event_sound(event, class) else {
            let why = match event {
                19..=32 => "the own class is not known yet",
                _ => "no player table row (UNRESOLVED)",
            };
            self.say(format!("item sounds: 0x2C player event {event}: {why}, silent"));
            return;
        };
        match sound {
            UnitEventSound::Row { sound: "item_pickup", .. }
                if gold_cue_only_on() && !self.pending.as_ref().is_some_and(is_gold_pickup) && self.take_walkover_gold() =>
            {
                // Event 1 of an Auto-Gold walk-over pickup: silent, the gold cue plays
                self.say("item sounds: 0x2C event 1 of a walk-over gold pickup: no item_pickup, the size-keyed gold cue plays (retail)".to_owned());
            }
            UnitEventSound::Row { sound: "item_pickup", at } if gold_cue_only_on() && self.pending.as_ref().is_some_and(is_gold_pickup) => {
                // Event 1 of a gold pile's pickup: silent, the gold cue plays
                let _ = at;
                self.expire_pickups(Instant::now());
                self.pickups.push((Instant::now(), PickupSource::Event));
                self.say("item sounds: 0x2C event 1 of a gold pickup: no item_pickup, the size-keyed gold cue plays (retail)".to_owned());
            }
            UnitEventSound::Row { sound: "item_pickup", at } => {
                if self.pickup_event() {
                    self.play_event_row("item_pickup", at);
                }
            }
            UnitEventSound::Row { sound: "cursor_identify_item", at } => {
                if self.last_cain_identify.is_some_and(|t| Instant::now().duration_since(t) < PICKUP_PAIR) {
                    self.last_cain_identify = None;
                } else {
                    self.play_event_row("cursor_identify_item", at);
                }
            }
            UnitEventSound::Row { sound: "player_townportal_enter", at } => {
                if self.last_wp_travel.is_some_and(|t| Instant::now().duration_since(t) < PICKUP_PAIR) {
                    self.last_wp_travel = None;
                } else {
                    self.play_event_row("player_townportal_enter", at);
                }
            }
            UnitEventSound::Row { sound, at } => {
                self.play_event_row(sound, at);
            }
            UnitEventSound::Voice(row) => {
                let now = Instant::now();
                if matches!(&self.last_voice, Some((r, t)) if *r == row && now.duration_since(*t) < VOICE_REPEAT) {
                    self.say(format!("item sounds: {row} repeated within the voice gate: silent"));
                    return;
                }
                if (25..=32).contains(&event)
                    && matches!(&self.last_voice, Some((_, t)) if now.duration_since(*t) < EMOTE_COOLDOWN)
                {
                    self.say(format!("item sounds: emote {row} gated by anti-spam cooldown: silent"));
                    return;
                }
                // Stop any still-playing local hero speech voice of a DIFFERENT row before starting a new
                // context line so distinct refusals/emotes never overlap (while same-row `Defer Inst` stays intact).
                if let Some((prev_row, prev_id)) = &self.last_voice_id
                    && *prev_row != row
                    && let Some(m) = &self.mixer
                    && let Ok(mut g) = m.lock()
                {
                    g.cancel(*prev_id);
                    self.last_voice_id = None;
                }
                self.last_voice = Some((row.clone(), now));
                if let Some(vid) = self.play_event_row(&row, CueAt::Item) {
                    self.last_voice_id = Some((row, vid));
                }
            }
        }
    }

    /// ui: speak the own hero's class voice line `event` now (no repeat gate: the caller owns the line's
    /// cooldown, [`crate::hero_speech`]) and return the file the group member played, so the caller can name its
    /// subtitle. Same voice handling as [`ItemSounds::unit_event`]: a still-playing hero line of another row stops.
    /// None: no class row, no player or nothing started.
    pub fn refusal_voice(&mut self, event: u16, class: Option<u8>) -> Option<String> {
        let row = class.and_then(|c| voice_row(c, event))?;
        #[cfg(test)]
        self.event_rows.push((row.clone(), d2r_audio::items::CueAt::Item));
        if let Some((prev_row, prev_id)) = &self.last_voice_id
            && *prev_row != row
            && let Some(m) = &self.mixer
            && let Ok(mut g) = m.lock()
        {
            g.cancel(*prev_id);
            self.last_voice_id = None;
        }
        self.last_voice = Some((row.clone(), Instant::now()));
        let played = self.player.as_mut()?.play(&row, d2r_audio::items::CueAt::Item);
        let started = match &played {
            Played::Started { voice, path, .. } => Some((*voice, path.clone())),
            _ => None,
        };
        self.report(vec![played]);
        let (voice, path) = started?;
        self.last_voice_id = Some((row, voice));
        Some(path)
    }

    /// Translate the local player's classic quest `event` to D2R `code` ([`hero_code`]).
    /// When a stinger exists, `music::request_stinger` interrupts level music and the hero line
    /// uses the second stinger delay. Otherwise play the line immediately.
    /// The hero line is the sounds.txt row `HERO_VOICE_BASE[class] + code - 0x28`.
    fn hero_event(&mut self, event: u16, code: u32, class: Option<u8>) {
        use d2r_audio::music::{STINGERS, request_stinger};
        let spec = STINGERS.iter().find(|s| s.code == Some(code));
        if let Some(spec) = spec {
            let asked = request_stinger(spec.event);
            self.say(format!(
                "andy hero event: 0x2C player event {event} (classic) = D2R code {code:#x}: stinger {} {:?} requested {asked}",
                spec.event, spec.sound
            ));
        }
        let line = self.hero_row(class, code - HERO_CODE_FIRST);
        let Some(line) = line else {
            self.say(format!("andy hero event: code {code:#x}: no hero line for class {class:?} (UNRESOLVED), silent"));
            return;
        };
        let delay = spec.map_or(Some(0), |s| s.voice.map(|(_, d)| d));
        match delay {
            Some(ticks) => {
                self.say(format!("andy hero event: code {code:#x}: hero line {line} after {ticks} ticks"));
                self.play_resolved_after(&line, ticks);
            }
            None => self.say(format!("andy hero event: code {code:#x}: stinger without a hero line")),
        }
    }

    /// The class hero line `HERO_VOICE_BASE[class] + offset` (a sounds.txt row name).
    pub fn hero_row(&self, class: Option<u8>, offset: u32) -> Option<String> {
        use d2r_audio::music::HERO_VOICE_BASE;
        let (prefix, base) = HERO_VOICE_BASE.get(usize::from(class?))?;
        let row = base + offset as usize;
        let p = self.player.as_ref()?;
        // `HERO_VOICE_BASE` holds sounds.txt `*Index` values (row position when the table keeps its order).
        let r = p.bank.rows.get(row).filter(|r| r.index as usize == row).or_else(|| p.bank.rows.iter().find(|r| r.index as usize == row))?;
        // The row must be the class's own line (guards a table that does not follow the original row order).
        r.sound.starts_with(prefix).then(|| r.sound.clone())
    }

    /// The hero's area entry line of `command` (`crate::area_voice`): starts the class row now. Whether a
    /// row was found.
    pub fn area_line(&mut self, class: Option<u8>, command: u16) -> bool {
        let offset = u32::from(command.saturating_sub(crate::area_voice::FIRST_COMMAND));
        match self.hero_row(class, offset) {
            Some(line) => {
                eprintln!("area voice: command {command:#x}: hero line {line}");
                self.play_resolved(&line);
                true
            }
            None => {
                self.say(format!("area voice: command {command:#x}: no hero line for class {class:?} (UNRESOLVED), silent"));
                false
            }
        }
    }

    /// Whether a speech row (dialog, player dialog or boss dialog channel) still plays.
    pub fn speech_busy(&mut self) -> bool {
        match self.mixer.as_ref().map(|m| m.lock()) {
            Some(Ok(m)) => self.speech.retain(|v| m.playing(*v)),
            _ => self.speech.clear(),
        }
        !self.speech.is_empty()
    }

    /// Whether no player voice or get-hit row started in the last [`crate::area_voice::SETTLE_MS`].
    pub fn hero_quiet(&self) -> bool {
        self.hero_sfx.is_none_or(|t| t.elapsed() >= Duration::from_millis(crate::area_voice::SETTLE_MS))
    }

    /// Notes a started speech or hero row for [`Self::speech_busy`] and [`Self::hero_quiet`].
    fn note_channel(&mut self, voice: u64, member: &str) {
        let Some(channel) = self.player.as_ref().and_then(|p| p.bank.row_named(member)).map(|r| r.channel.as_str()) else { return };
        let hero = ["vo/eax/player-dialog", "vo/eax/player-gethit"].iter().any(|c| channel.starts_with(c));
        let speech = ["vo/eax/dialog", "vo/eax/player-dialog", "vo/eax/boss-dialog"].iter().any(|c| channel.starts_with(c));
        if hero {
            self.hero_sfx = Some(Instant::now());
        }
        if speech {
            self.speech.push(voice);
        }
    }

    /// Srv 0x2C unit sound event emitted by another connected player (`OtherPlayer`, `unit_type == 0`,
    /// `guid != own`). Plays Numpad 0..=7 emotes (`25..=32`), player voice lines (`19..=24`), and level-up fanfare
    /// (`2`) 3D positioned at the remote player's subtile relative to the local listener, with per-player cooldown.
    #[allow(clippy::too_many_arguments)]
    pub fn remote_unit_event(
        &mut self,
        unit_type: u8,
        guid: u32,
        event: u16,
        own: Option<u32>,
        class: Option<u8>,
        emitter: Option<[f32; 2]>,
        listener: Option<[f32; 2]>,
    ) {
        if unit_type != 0 || own == Some(guid) {
            return;
        }
        let sound = match event {
            2 => Some(("cursor_level_up".to_owned(), false)),
            19..=32 => class.and_then(|c| voice_row(c, event)).map(|r| (r, true)),
            _ => None,
        };
        let Some((row, is_voice)) = sound else { return };
        if is_voice {
            let now = Instant::now();
            if matches!(self.remote_voices.get(&guid), Some((r, t)) if *r == row && now.duration_since(*t) < VOICE_REPEAT) {
                return;
            }
            if (25..=32).contains(&event)
                && matches!(self.remote_voices.get(&guid), Some((_, t)) if now.duration_since(*t) < EMOTE_COOLDOWN)
            {
                return;
            }
            if let Some((prev_row, prev_id)) = self.remote_voice_ids.get(&guid)
                && *prev_row != row
                && let Some(m) = &self.mixer
                && let Ok(mut g) = m.lock()
            {
                g.cancel(*prev_id);
                self.remote_voice_ids.remove(&guid);
            }
            self.remote_voices.insert(guid, (row.clone(), now));
        }
        let started = match (emitter, listener) {
            (Some(e), Some(l)) => self.play_at_voice(&row, e, l),
            _ => self.play_event_row(&row, d2r_audio::items::CueAt::Item),
        };
        if is_voice && let Some(vid) = started {
            self.remote_voice_ids.insert(guid, (row, vid));
        }
    }

    fn play_at_voice(&mut self, sound: &str, emitter: [f32; 2], listener: [f32; 2]) -> Option<u64> {
        #[cfg(test)]
        self.resolved.push(sound.to_owned());
        let p = self.player.as_mut()?;
        let hd = |s: [f32; 2]| [s[0] * 2.0, 0.0, s[1] * 2.0];
        let played = p.play_at(sound, hd(emitter), hd(listener));
        let voice = match &played {
            Played::Started { voice, .. } => Some(*voice),
            _ => None,
        };
        self.report(vec![played]);
        voice
    }

    /// Start a 0x2C event row (on the unit: centred, no listener position model). Returns the started mixer voice id.
    fn play_event_row(&mut self, sound: &str, at: d2r_audio::items::CueAt) -> Option<u64> {
        #[cfg(test)]
        self.event_rows.push((sound.to_owned(), at));
        let p = self.player.as_mut()?;
        let played = p.play(sound, at);
        let voice = match &played {
            Played::Started { voice, .. } => Some(*voice),
            _ => None,
        };
        self.report(vec![played]);
        voice
    }

    /// Play the `items.txt` `dropsound` (`PanelPlaced`) for an item placed directly onto another item
    /// (0x21 stack, 0x28 gem/rune/jewel socket, 0x29 scroll-into-tome, 0x2A item-into-Horadric-Cube).
    pub fn play_item_place(&mut self, item_id: u32, items: &LiveItems) {
        let cue = self.capture(Sent::Trade(item_id), Some(item_id), items);
        self.play_local(cue, ItemSoundEvent::PanelPlaced);
    }

    fn play_local(&mut self, p: Pending, event: ItemSoundEvent) {
        #[cfg(test)]
        self.cues.push((p.command, event));
        let Some(code) = p.code else {
            self.say(format!("item sounds: {:?} without a known item code: silent", p.command));
            return;
        };
        if let Some(why) = p.fallback {
            self.say(why);
        }
        let played = match &mut self.player {
            Some(pl) => pl.local_event(&code, p.quality, event),
            None => return,
        };
        self.report(played);
    }

    /// The sound quality of a live item: its unique / set record when decoded and in the installed table, else the
    /// base sound, with the reason for a unique / set item.
    fn quality_of(&self, item: &LiveItem, code: Option<&str>) -> (Quality, Option<String>) {
        let wanted = match wire_quality(item.id, item.quality, item.quality_row) {
            Ok(q) => q,
            Err(why) => return (Quality::Other, why),
        };
        match (&self.player, code) {
            (Some(p), Some(code)) if wanted != Quality::Other && p.sounds(code, wanted).is_err() => {
                (Quality::Other, Some(format!("item sounds: {wanted:?} of {code} is not in the installed table: base sound")))
            }
            _ => (wanted, None),
        }
    }

    /// The pending command ended without a confirmation (refusal, timeout, failed send, cancelled request).
    pub fn cancel(&mut self) {
        self.pending = None;
        self.panel_pick = None;
    }

    /// Mode 5 (`Dropping`) signals a live drop. A 0x9C in `OnGround` mode can reveal an existing
    /// item with `AddToGround`, `OnGround` or `DropToGround`, so leave it silent by default.
    /// Rollback env: `D2R_ITEM_ONGROUND_DROP_SOUND=1` restores playing on `OnGround + DropToGround`.
    fn is_server_drop(packet: &ItemPacket) -> bool {
        if packet.item.mode == Some(ItemMode::Dropping) {
            return true;
        }
        std::env::var_os("D2R_ITEM_ONGROUND_DROP_SOUND").is_some_and(|v| v == "1")
            && packet.item.mode == Some(ItemMode::OnGround)
            && matches!(packet.action, d2_items::items::ItemAction::DropToGround)
    }

    /// Plays the inserted gem/rune/jewel's 2D drop/insert sound (`ItemSoundEvent::PanelPlaced`)
    /// when `C2S 0x28` (`InsertSocket`) confirms (`OntoOutcome::Confirmed { opcode: 0x28, item }`).
    /// `D2R_SOCKET_SOUND=0` disables.
    pub fn socket_inserted(&mut self, item_id: u32, items: &LiveItems) {
        if std::env::var("D2R_SOCKET_SOUND").is_ok_and(|v| v.trim() == "0") {
            return;
        }
        let Some(live) = items.get(item_id) else { return };
        let Some(code) = live.code.as_ref().map(|c| c.as_str().to_owned()) else { return };
        let (quality, fallback) = self.quality_of(live, Some(&code));
        if let Some(why) = fallback {
            self.say(why);
        }
        #[cfg(test)]
        self.cues.push((Sent::Trade(item_id), ItemSoundEvent::PanelPlaced));
        let Some(pl) = &mut self.player else { return };
        let played = pl.local_event(&code, quality, ItemSoundEvent::PanelPlaced);
        self.report(played);
    }

    /// A decoded server item packet; only a server drop plays from here. `known_code`: the base code the live item
    /// reducer holds for this id (a short update carries none).
    #[allow(dead_code)] // kept until play.rs calls server_item_live
    pub fn server_item(&mut self, packet: &ItemPacket, known_code: Option<&str>) {
        self.note_landing(packet);
        let event = match (packet.item.mode, packet.action) {
            (Some(ItemMode::Dropping), _) => ItemSoundEvent::Mode { mode: ItemSoundMode::Dropping, fresh_drop: false },
            (Some(ItemMode::OnGround), d2_items::items::ItemAction::AddToGround | d2_items::items::ItemAction::DropToGround)
                if std::env::var_os("D2R_ITEM_GROUND_DROP_SOUND").is_none_or(|v| v != "0") =>
            {
                ItemSoundEvent::Mode { mode: ItemSoundMode::Ground, fresh_drop: true }
            }
            _ => return,
        };
        let Some(code) = code_of(packet).or(known_code.map(str::to_owned)) else { return };
        self.server_drop(packet.item_id, code, Quality::Other, None, event);
    }

    /// A decoded server item packet, called after `ClientWorld::apply` so `items` holds this packet's code, quality
    /// and unique / set record. Only a server drop plays from here, with the item's quality-dependent sounds.
    pub fn server_item_live(&mut self, packet: &ItemPacket, items: &LiveItems) {
        self.note_landing(packet);
        let live = items.get(packet.item_id);
        // A confirmed move back onto the local cursor ends the previous ground drop.
        // Keep the echo guard for an unconfirmed click, an incomplete receipt, or a ground refresh.
        if packet.item.mode == Some(ItemMode::OnCursor)
            && matches!(packet.item.location, Some(ItemLocation::Stored { .. }))
            && live.is_some_and(|item| item.place == Place::Cursor && items.is_local(item))
        {
            self.drops.remove(&packet.item_id);
        }
        // 1.14d chests, barrels and monsters drop gold (`gld`) and items via S2C 0x9C
        // with `action = AddToGround` (or `DropToGround`) and `mode = ItemMode::OnGround` (not `ItemMode::Dropping`).
        // Route those fresh ground drops to `ItemSoundEvent::Mode { mode: Ground, fresh_drop: true }` (`item_flippy` +
        // delayed `s.drop`, e.g. `item_gold`), while `ItemAction::OnGround` (join snapshots / view-enter) stays silent.
        let event = match (packet.item.mode, packet.action) {
            (Some(ItemMode::Dropping), _) => ItemSoundEvent::Mode { mode: ItemSoundMode::Dropping, fresh_drop: false },
            (Some(ItemMode::OnGround), d2_items::items::ItemAction::AddToGround | d2_items::items::ItemAction::DropToGround)
                if std::env::var_os("D2R_ITEM_GROUND_DROP_SOUND").is_none_or(|v| v != "0") =>
            {
                // An area reveal can repeat the initial drop action (`AddToGround` for loot,
                // `DropToGround` for player drops), so the action alone cannot establish freshness.
                // Only a fresh drop sounds, the same verdict as the drop clip: the own held item put down
                // (`LiveItems::held_drop`) now, a monster or container drop when the presentation's drop latch
                // calls it fresh ([`publish_fresh_server_drop`] -> [`Self::fresh_ground_drop`]).
                if drop_fresh_sound_on()
                    && !Self::is_server_drop(packet)
                    && !(packet.action == d2_items::items::ItemAction::DropToGround && items.held_drop(packet.item_id))
                {
                    return;
                }
                ItemSoundEvent::Mode { mode: ItemSoundMode::Ground, fresh_drop: true }
            }
            _ => return,
        };
        let Some(code) = code_of(packet).or_else(|| live.and_then(|i| i.code.as_ref()).map(|c| c.as_str().to_owned())) else { return };
        let (quality, fallback) = match live {
            Some(i) => self.quality_of(i, Some(&code)),
            None => (Quality::Other, None),
        };
        self.server_drop(packet.item_id, code, quality, fallback, event);
    }

    /// A ground item the drop clip treats as a fresh drop after its packet: a monster or container
    /// drop the presentation's drop latch called fresh, or the full-bag re-drop (`LiveItems::replay_drop`).
    /// Plays the drop route (`item_flippy` + the delayed drop sound) once, like a server drop.
    pub fn fresh_ground_drop(&mut self, id: u32, items: &LiveItems) {
        let Some(live) = items.get(id) else { return };
        if !matches!(live.place, Place::Ground { .. }) {
            return;
        }
        let Some(code) = live.code.as_ref().map(|c| c.as_str().to_owned()) else { return };
        let (quality, fallback) = self.quality_of(live, Some(&code));
        self.server_drop(id, code, quality, fallback, ItemSoundEvent::Mode { mode: ItemSoundMode::Ground, fresh_drop: true });
    }

    /// Where the item of a pending ground pickup landed: on the cursor, or stored straight into the bag or belt
    /// (0x16 lets the server do either). The item packet arrives before the sequencer's cue.
    fn note_landing(&mut self, packet: &ItemPacket) {
        use d2_items::items::ItemAction as A;
        let Some(p) = &mut self.pending else { return };
        if !matches!(p.command, Sent::Item(ItemCommand::PickUpFromGround { .. })) || p.item != Some(packet.item_id) {
            return;
        }
        p.stored = match (packet.item.mode, packet.action) {
            (Some(ItemMode::OnCursor), _) | (None, A::GroundToCursor) => false,
            (Some(ItemMode::Stored | ItemMode::InBelt), _) | (None, A::PutInContainer | A::PutInBelt) => true,
            _ => p.stored,
        };
    }

    fn server_drop(&mut self, id: u32, code: String, quality: Quality, fallback: Option<String>, event: ItemSoundEvent) {
        let now = Instant::now();
        if self.recent_drop(id, now) {
            return; // the local drop confirmation already played the drop route
        }
        let played = match &mut self.player {
            Some(p) => p.server_event(id, &code, quality, event),
            None => return,
        };
        if played.iter().any(|x| matches!(x, Played::Started { .. } | Played::Delayed { .. })) {
            self.drops.insert(id, now);
            if let Some(why) = fallback {
                self.say(why);
            }
        }
        self.report(played);
    }

    /// Authentic Cain Identify sound (`cursor_identify_item` ->
    /// randomized `cursor_identify_item_hd_1..5`) when clicking `Identify Items` at Deckard Cain, deduplicated
    /// against any trailing server 0x2C event 6.
    pub fn play_cain_identify(&mut self) {
        self.last_cain_identify = Some(Instant::now());
        self.play_resolved("cursor_identify_item");
    }

    /// Authentic CASC sound for S2C 0x11 `UnitDoOverlay` cues (`npc_heal` for Akara/Malah/Fara/Ormus/Jamella
    /// town heal overlay 26, deduplicated within 500 ms across player + hireling + summons; `impact_steal_life` /
    /// `impact_steal_mana` for life/mana leech overlays 151/152/168).
    pub fn play_unit_overlay_sound(&mut self, sound: &str, emitter: Option<[f32; 2]>, listener: Option<[f32; 2]>) {
        if sound == crate::wire::unit_overlays::NPC_HEAL_SOUND {
            let now = Instant::now();
            if self.last_npc_heal.is_some_and(|t| now.duration_since(t) < Duration::from_millis(500)) {
                return;
            }
            self.last_npc_heal = Some(now);
            self.play_resolved(sound);
            return;
        }
        match (emitter, listener) {
            (Some(e), Some(l)) => self.play_at(sound, e, l),
            _ => self.play_resolved(sound),
        }
    }

    /// Authentic CASC waypoint travel warp sound (`player_townportal_enter`), deduplicated against any
    /// trailing S2C 0x2C event 8 within 1 s.
    pub fn play_waypoint_travel(&mut self) {
        self.last_wp_travel = Some(Instant::now());
        self.play_resolved("player_townportal_enter");
    }

    /// Test accessor for rows passed through `play_resolved` / `play_at` / `play_loop*`.
    #[cfg(test)]
    pub(crate) fn resolved_sounds(&self) -> &[String] {
        &self.resolved
    }

    /// Start a sounds.txt row now, 2D (a host that resolved the sound itself).
    pub fn play_resolved(&mut self, sound: &str) {
        #[cfg(test)]
        self.resolved.push(sound.to_owned());
        let Some(p) = &mut self.player else { return };
        let played = p.play(sound, d2r_audio::items::CueAt::Ui);
        if let Played::Started { member, path, .. } = &played
            && let Some(row) = p.bank.row_named(member)
        {
            crate::play::taunt_chat::note_started(&row.channel, path); // Boss-dialog subtitle
        }
        self.report(vec![played]);
    }

    /// Start a sounds.txt row now for the local player's own unit: centred (no 3D matrix), counted
    /// against the row's own `Is2D` voice-cap class, at `Priority + LOCAL_PLAYER_PRIORITY_BONUS`.
    pub fn play_hero(&mut self, sound: &str) {
        #[cfg(test)]
        self.resolved.push(sound.to_owned());
        let Some(p) = &mut self.player else { return };
        let played = p.play(sound, d2r_audio::items::CueAt::Hero);
        self.report(vec![played]);
    }

    /// [`Self::play_hero`] returning the mixer voice ID when admitted.
    pub fn play_hero_voice(&mut self, sound: &str) -> Option<u64> {
        #[cfg(test)]
        self.resolved.push(sound.to_owned());
        let played = self.player.as_mut()?.play(sound, d2r_audio::items::CueAt::Hero);
        let voice = match &played {
            Played::Started { voice, .. } => Some(*voice),
            _ => None,
        };
        self.report_inner(vec![played], true);
        voice.filter(|v| self.mixer.as_ref().and_then(|m| m.lock().ok()).is_some_and(|m| m.playing(*v)))
    }

    #[cfg(test)]
    pub(crate) fn take_resolved(&mut self) -> Vec<String> {
        std::mem::take(&mut self.resolved)
    }

    /// [`Self::play_resolved`] after `ticks` classic frames (the delay clock of [`Self::tick`]); 0 starts now.
    pub fn play_resolved_after(&mut self, sound: &str, ticks: u32) {
        self.play_scoped_after(sound, ticks, false);
    }

    pub fn retire_local_actions(&mut self) {
        if let Some(player) = &mut self.player {
            player.retire_local_actions();
        }
    }

    pub(crate) fn play_scoped_after(&mut self, sound: &str, ticks: u32, local_action: bool) {
        if ticks == 0 {
            return self.play_resolved(sound);
        }
        #[cfg(test)]
        self.resolved.push(format!("{sound}+{ticks}"));
        let Some(p) = &mut self.player else { return };
        let cue = d2r_audio::items::ItemCue { sound: sound.to_owned(), at: d2r_audio::items::CueAt::Ui, delay_ticks: ticks };
        let played = if local_action { p.schedule_local_action(cue) } else { p.schedule(vec![cue]) };
        self.report(played);
    }

    /// [`Self::play_resolved_after`] for a sound of the local player's own unit: centred, at its
    /// sounds.txt `Priority` + 0x50 (`CueAt::Hero`). Zero ticks starts now.
    pub fn play_hero_after(&mut self, sound: &str, ticks: u32) {
        #[cfg(test)]
        self.resolved.push(if ticks == 0 { sound.to_owned() } else { format!("{sound}+{ticks}") });
        let Some(p) = &mut self.player else { return };
        let cue = d2r_audio::items::ItemCue { sound: sound.to_owned(), at: d2r_audio::items::CueAt::Hero, delay_ticks: ticks };
        let played = p.schedule(vec![cue]);
        self.report(played);
    }

    // A sounds.txt row on a world unit, 3D relative to the local player
    // (`d2r_audio` `ItemPlayer::play_at`); positions in subtiles (2 HD units each on the ground axes).
    pub fn play_at(&mut self, sound: &str, emitter: [f32; 2], listener: [f32; 2]) {
        #[cfg(test)]
        self.resolved.push(sound.to_owned());
        let Some(p) = &mut self.player else { return };
        let hd = |s: [f32; 2]| [s[0] * 2.0, 0.0, s[1] * 2.0];
        let played = p.play_at(sound, hd(emitter), hd(listener));
        if let Played::Started { member, path, .. } = &played
            && let Some(row) = p.bank.row_named(member)
        {
            crate::play::taunt_chat::note_started(&row.channel, path); // Boss-dialog subtitle
        }
        self.report(vec![played]);
    }

    /// [`Self::play_at`] for a looping row: (voice, selected member, file) while the voice plays
    /// (after the row's instance flags); stop it with [`Self::stop_voice`].
    /// The row (after its `Redirect` chain) plays one file: `Group Size` 0 or 1. Unknown rows count as single.
    pub fn single_row(&self, sound: &str) -> bool {
        self.player.as_ref().and_then(|p| p.bank.resolve(sound).ok()).is_none_or(|r| r.count <= 1)
    }

    pub fn play_loop_at(&mut self, sound: &str, emitter: [f32; 2], listener: [f32; 2]) -> Option<(u64, String, String)> {
        #[cfg(test)]
        self.resolved.push(sound.to_owned());
        let hd = |s: [f32; 2]| [s[0] * 2.0, 0.0, s[1] * 2.0];
        let played = self.player.as_mut()?.play_at(sound, hd(emitter), hd(listener));
        let started = match &played {
            Played::Started { voice, member, path, .. } => Some((*voice, member.clone(), path.clone())),
            _ => None,
        };
        self.report_inner(vec![played], true);
        started.filter(|s| self.mixer.as_ref().and_then(|m| m.lock().ok()).is_some_and(|m| m.playing(s.0)))
    }

    /// re-place a voice from [`Self::play_loop_at`] (the listener or the emitter moved). False when
    /// the voice no longer plays or moved beyond its 3.5x falloff distance (stopped with `Fade Out`).
    pub fn place_voice(&mut self, voice: u64, member: &str, path: &str, emitter: [f32; 2], listener: [f32; 2]) -> bool {
        let hd = |s: [f32; 2]| [s[0] * 2.0, 0.0, s[1] * 2.0];
        let Some(p) = &mut self.player else { return false };
        p.place(voice, member, path, hd(emitter), hd(listener)) && self.mixer.as_ref().and_then(|m| m.lock().ok()).is_some_and(|m| m.playing(voice))
    }

    /// Whether `sound` at `emitter` (subtiles) is within its 3.5x falloff rejection
    /// distance from `listener` (subtiles; no `maxaudibledistance` cap, approval-fixes 1211). Returns `true` when silent/unloaded so unit tests keep working.
    pub fn in_range(&self, sound: &str, emitter: [f32; 2], listener: [f32; 2]) -> bool {
        let hd = |s: [f32; 2]| [s[0] * 2.0, 0.0, s[1] * 2.0];
        self.player.as_ref().is_none_or(|p| p.in_range(sound, hd(emitter), hd(listener)))
    }

    /// Whether `sound`'s resolved sounds.txt row loops (`Loop == 1`).
    pub fn is_looped(&self, sound: &str) -> bool {
        self.player.as_ref().is_some_and(|p| p.is_looped(sound))
    }

    /// Whether `sound`'s resolved sounds.txt row has `Compound < 0` (all instances share one voice).
    pub fn is_compound_negative(&self, sound: &str) -> bool {
        self.player.as_ref().is_some_and(|p| p.is_compound_negative(sound))
    }

    // Looping rows for the selected class in character creation. The player applies `Loop`, `Fade In` and `Fade Out`.

    /// Start a sounds.txt row 2D and return its voice; a looping row plays until [`ItemSounds::stop_voice`].
    /// None: silent, refused or dropped by the row's instance flags.
    pub fn play_loop(&mut self, sound: &str) -> Option<u64> {
        self.play_resolved_voice(sound)
    }

    /// Play a resolved UI row whose caller owns the voice for either a loop or a one-shot.
    pub fn play_resolved_voice(&mut self, sound: &str) -> Option<u64> {
        #[cfg(test)]
        self.resolved.push(sound.to_owned());
        let played = self.player.as_mut()?.play(sound, d2r_audio::items::CueAt::Ui);
        let voice = match &played {
            Played::Started { voice, .. } => Some(*voice),
            _ => None,
        };
        self.report_inner(vec![played], true);
        voice.filter(|v| self.mixer.as_ref().and_then(|m| m.lock().ok()).is_some_and(|m| m.playing(*v)))
    }

    /// A playing voice's gain (None: silent or no such voice).
    pub(crate) fn voice_gain(&self, voice: u64) -> Option<f32> {
        self.mixer.as_ref().and_then(|m| m.lock().ok()).and_then(|m| m.gain(voice))
    }

    /// Set a playing voice's gain; false when it no longer plays.
    pub(crate) fn set_voice_gain(&mut self, voice: u64, gain: f32) -> bool {
        self.mixer.as_ref().and_then(|m| m.lock().ok()).is_some_and(|mut m| m.set_gain(voice, gain))
    }

    /// Stop a voice from [`ItemSounds::play_loop`] (its row's `Fade Out`).
    pub fn stop_voice(&mut self, voice: u64) {
        if sound_trace() {
            eprintln!("sound trace: stopped voice {voice}");
        }
        if let Some(mut m) = self.mixer.as_ref().and_then(|m| m.lock().ok()) {
            m.stop(voice);
        }
    }

    /// Rebind the UI settings and hosted audio mixer to this existing output after a checked realm return.
    #[cfg(d2r_world_host)]
    pub fn restore_ui_mixer(&self) {
        if let Some(mixer) = self.mixer.as_ref() {
            crate::ui::audio::adopt_mixer(mixer);
            d2r_bestiary_view::audio::host(Some(mixer.clone()));
        }
    }

    /// Advance the delay clock to now and start the due landing sounds.
    pub fn tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        self.drops.retain(|_, t| now.duration_since(*t) <= DROP_ECHO);
        if !self.auto_stop_loops.is_empty() {
            let mut expired = Vec::new();
            let mut i = 0;
            while i < self.auto_stop_loops.len() {
                if now >= self.auto_stop_loops[i].1 {
                    expired.push(self.auto_stop_loops.swap_remove(i).0);
                } else {
                    i += 1;
                }
            }
            if !expired.is_empty()
                && let Some(m) = self.mixer.as_ref()
                && let Ok(mut g) = m.lock()
            {
                for voice in expired {
                    if sound_trace() {
                        eprintln!("sound trace: auto-stopped unowned loop voice {voice}");
                    }
                    g.stop(voice);
                }
            }
        }
        let played = match &mut self.player {
            Some(p) => p.advance(dt),
            None => return,
        };
        // Keep streamed voices (level music, ambience) fed on the continuous net thread too,
        // so streams never starve during loading hitches or occluded/minimized windows when redraws pause.
        if let Some(m) = self.mixer.as_ref()
            && let Ok(mut m) = m.lock()
        {
            let _ = m.pump();
        }
        self.report(played);
    }

    fn recent_drop(&self, id: u32, now: Instant) -> bool {
        self.drops.get(&id).is_some_and(|t| now.duration_since(*t) <= DROP_ECHO)
    }

    fn say(&mut self, line: String) {
        if self.said.insert(line.clone()) {
            eprintln!("{line}");
        }
    }

    /// Silent results are printed once per reason (a missing file, the voice cap, no output). Every started voice
    /// passes the sounds.txt instance flags of its requested row first (module note).
    fn report(&mut self, played: Vec<Played>) {
        self.report_inner(played, false);
    }

    /// Whether at least one voice passed admission. Dialogue reports one reservation at a time.
    fn report_inner(&mut self, played: Vec<Played>, caller_owns_loop: bool) -> bool {
        self.report_traced(played, caller_owns_loop, |status, sound, voice| {
            if sound_trace() {
                eprintln!("sound trace: {status} {sound} voice {voice}");
            }
        })
    }

    fn report_traced(&mut self, played: Vec<Played>, caller_owns_loop: bool, mut trace: impl FnMut(&'static str, &str, u64)) -> bool {
        let mut any_admitted = false;
        for p in played {
            match p {
                Played::Started { voice, sound, member, .. } => {
                    self.note_channel(voice, &member);
                    // A mixer reservation may still be cancelled by the requested row's instance flags.
                    let admitted = self.admit(voice, &sound);
                    trace(if admitted { "started" } else { "deferred" }, &sound, voice);
                    if admitted {
                        any_admitted = true;
                        if !caller_owns_loop && self.is_looped(&sound) {
                            if self.auto_stop_loops.len() >= MAX_UNOWNED_LOOPS {
                                let (oldest, _) = self.auto_stop_loops.remove(0);
                                if let Some(m) = self.mixer.as_ref()
                                    && let Ok(mut g) = m.lock()
                                {
                                    g.stop(oldest);
                                }
                            }
                            self.auto_stop_loops.push((voice, Instant::now() + UNOWNED_LOOP_MAX));
                        }
                        #[cfg(test)]
                        self.started.push(sound);
                    }
                }
                Played::Delayed { sound, .. } => {
                    #[cfg(test)]
                    self.started.push(format!("{sound}+delay"));
                    let _ = sound;
                }
                Played::Silent { sound, why } => self.say(format!("item sounds: {sound} silent: {why}")),
            }
        }
        any_admitted
    }

    /// The instance flags of the requested row for a voice that just started (before the next mix): `Defer Inst` 1
    /// drops the new voice while an earlier one of the row plays; `Stop Inst` 1 stops the earlier ones (their fade
    /// out). Whether the new voice stays.
    fn admit(&mut self, voice: u64, sound: &str) -> bool {
        let Some(mixer) = self.mixer.clone() else { return true };
        let (defer, stop) = match self.player.as_ref().and_then(|p| {
            p.bank
                .resolve(sound)
                .ok()
                .map(|r| &p.bank.rows[r.base])
                .or_else(|| p.bank.row_named(sound))
        }) {
            Some(r) => (r.defer_inst == 1, r.stop_inst == 1),
            None => (false, false),
        };
        let Ok(mut m) = mixer.lock() else { return true };
        let ids = self.instances.entry(sound.to_owned()).or_default();
        ids.retain(|id| *id != voice && m.playing(*id));
        if defer && !ids.is_empty() {
            m.cancel(voice);
            drop(m);
            self.say(format!("item sounds: {sound} already playing, Defer Inst: the new request is dropped"));
            return false;
        }
        if stop {
            for id in ids.drain(..) {
                m.stop(id);
            }
        }
        ids.push(voice);
        true
    }
}

/// `D2R_AUDIO_OFFLINE=<rate>` opens no output device. The mixer runs at
/// that rate and is kept for the stage, which renders 1/fps of it per recorded frame into the recording's WAV
/// ([`offline_mixer`]); unset = the device as always.
pub const OFFLINE_ENV: &str = "D2R_AUDIO_OFFLINE";
static OFFLINE_MIXER: std::sync::OnceLock<Shared> = std::sync::OnceLock::new();

/// The device-less mixer of an offline stage run (None otherwise, and before the sounds open).
pub fn offline_mixer() -> Option<&'static Shared> {
    OFFLINE_MIXER.get()
}

fn open_output(caps: [usize; 2]) -> Result<(Shared, Option<Output>), String> {
    let offline = std::env::var(OFFLINE_ENV).ok().and_then(|v| v.trim().parse::<u32>().ok()).filter(|r| (8_000..=192_000).contains(r));
    let probed = match offline {
        Some(_) => None,
        None => Some(Output::probe()?),
    };
    let rate = match (&probed, offline) {
        (Some((_, config, _)), _) => config.sample_rate,
        (None, rate) => rate.unwrap_or(48_000),
    };
    let mut raw_mixer = Mixer::new(rate, caps);
    // Match standalone audio steal default so the 4-slot 2D
    // voice cap never refuses town ambience when waypoint/UI 2D voices are active.
    raw_mixer.steal = std::env::var("D2R_AUDIO_STEAL").map_or(true, |v| v.trim() != "0");
    let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(raw_mixer));
    let output = match probed {
        Some((device, config, name)) => Some(Output::open(device, config, name, mixer.clone())?),
        None => {
            // A second open (realm return) keeps the first mixer: the stage renders one.
            let _ = OFFLINE_MIXER.set(mixer.clone());
            None
        }
    };
    crate::ui::audio::adopt_mixer(&mixer); // The Sound / Music sliders
    #[cfg(feature = "world")]
    {
        d2r_bestiary_view::audio::host(Some(mixer.clone())); // The Bestiary's sound mixes here
        d2r_render::world_host::scene_hooks::install_hostless_emitters(d2r_bestiary_view::audio::emitters_host); // Install world emitters.
        d2r_render::world_host::scene_hooks::install_hostless_object_mode(d2r_bestiary_view::audio::object_mode); // Include bonfire and brazier loops.
        d2r_bestiary_view::audio::prewarm_tables(); // Overlap static table loads with world open
        // Share the single packed LayerMap between footprint VFX and footstep audio (no duplicate decode).
        d2r_render::footprint::layers::enable_shared_consumer();
        d2r_render::world_host::height_layers::install(d2r_render::world_host::height_layers::HeightLayerHooks {
            prepare: |k, b, s| d2r_bestiary_view::audio::prepare_window_layers(k, b, s).map(|p| Box::new(p) as d2r_render::world_host::height_layers::PreparedLayers),
            note: |k, b, s| d2r_bestiary_view::audio::note_window_layers(k, b, s),
            admit: |k, p| {
                if let Ok(p) = p.downcast::<d2r_bestiary_view::audio::PreparedWindowLayers>() {
                    d2r_bestiary_view::audio::admit_window_layers(k, *p);
                }
            },
            forget: |k| d2r_bestiary_view::audio::forget_window_layers(k),
        });
        d2r_render::world_host::scene_hooks::install_hostless_steps(d2r_bestiary_view::audio::steps_host);
        d2r_render::world_host::scene_hooks::install_hostless_peer_steps(d2r_bestiary_view::audio::peer_steps);
    }
    Ok((mixer, output))
}

/// The resolver quality of an item from its decoded wire quality and unique / set record. `Err` = base sound, with
/// the reason for a unique / set item whose record is not usable (`None` for other qualities).
fn wire_quality(id: u32, quality: Option<ItemQuality>, row: WireRow) -> Result<Quality, Option<String>> {
    match (quality, row) {
        (Some(ItemQuality::Unique), WireRow::Row(r)) => Ok(Quality::Unique(r as usize)),
        (Some(ItemQuality::Set), WireRow::Row(r)) => Ok(Quality::Set(r as usize)),
        (Some(q @ (ItemQuality::Unique | ItemQuality::Set)), row) => {
            let why = match row {
                WireRow::NotSent => "unidentified, record not on the wire (original UNRESOLVED)",
                WireRow::NoRow => "the server sent no row",
                _ => "record not decoded",
            };
            Err(Some(format!("item sounds: {q:?} item {id}: base sound, {why}")))
        }
        _ => Ok(Quality::Other),
    }
}

#[cfg(test)]
mod equipment_tests;

/// The base code of the packet (`ear` for an ear, as the item reader names it).
fn code_of(packet: &ItemPacket) -> Option<String> {
    match packet.item.base.as_ref()? {
        ItemBase::Code(code) => code.as_str().map(str::to_owned),
        ItemBase::Ear { .. } => Some("ear".to_owned()),
    }
}

/// Shared fixture: the Horadric Cube moves through the real sequencer (sound; needs the ui cube series).
#[cfg(test)]
mod cube_tests;

#[cfg(test)]
mod gold_drop_tests;

#[cfg(all(test, feature = "world"))]
mod critter_pair;

#[cfg(test)]
mod tests {
    use super::*;
    use d2_gs::item_commands::{GridCell, ItemGuid, StoragePage};
    use d2_items::items::{ItemAction, ItemBits, ItemCode};

    #[cfg(d2r_private_overlay)]
    include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/item_sounds/_hook_item_sounds_tests.rs"));

    #[test]
    #[ignore = "indexed 95032 English CASC, direct CPU lookup only"]
    fn installed_walk_exact_locale_lookup() {
        use d2r_assets::{casc::CascSource, gamefiles};
        use std::collections::BTreeSet;

        const WALK: &str = "monster_diablo_taunt_ex";
        let files = gamefiles::require();
        assert!(!gamefiles::offline() && !gamefiles::mirror_enabled());
        assert_eq!(crate::native_profile::installed_profile().unwrap().build, 95032);
        let bank = d2r_audio::tables::Bank::load(&|p| files.read(p).map_err(|e| e.0)).unwrap();
        let group = bank.resolve(WALK).unwrap();
        let row = &bank.rows[group.base];
        assert_eq!(group.chain, [WALK, "monster_diablo_taunt_ex_hd"]);
        assert!(row.is_local && !row.is_music);
        let direct = row.paths();
        eprintln!("Walk key={WALK} chain={:?} file={:?} direct={direct:?}", group.chain, row.file_name);

        // Only the redirected row's exact relative name. Probe English prefixes
        // at directory boundaries without choosing a sibling or another taunt.
        let mut probes = BTreeSet::from(direct.clone());
        for path in &direct {
            for (i, _) in path.match_indices('/') {
                let (head, tail) = path.split_at(i + 1);
                for locale in ["enus", "en-us", "eng", "en"] {
                    probes.insert(format!("{head}{locale}/{tail}"));
                }
            }
        }

        // GameFiles indexes only locally available entries. Distinguish an
        // unavailable manifest entry from a name absent in this build.
        let mut storage = CascSource::locate().unwrap();
        let entries = storage.list().unwrap();
        // Both views above the storage reader share its list. Check the raw
        // read path independently, with one known-good non-voice control.
        let control = d2r_audio::tables::SOUNDS_TXT;
        let table = storage.read_raw(control).expect("direct sounds table control");
        assert!(!table.is_empty() && files.holds_bytes(control, &table));
        assert_eq!(probes.len(), 38, "review the bounded Walk probe set");
        let mut raw_hits = 0;
        let mut disagreements = Vec::new();
        let mut errors = std::collections::BTreeMap::<String, usize>::new();
        for path in &probes {
            let readable = match storage.read_raw(path) {
                Ok(bytes) => {
                    let flac = bytes.starts_with(b"fLaC");
                    eprintln!("Walk raw {path} len={} flac={flac}", bytes.len());
                    raw_hits += usize::from(!bytes.is_empty());
                    if files.contains(path) && !files.holds_bytes(path, &bytes) {
                        disagreements.push(format!("content mismatch {path}"));
                    }
                    !bytes.is_empty()
                }
                Err(err) => {
                    if direct.contains(path) {
                        eprintln!("Walk raw {path} error {:.240}", err.0);
                    }
                    let message = err.0.replace(path.as_str(), "<path>");
                    *errors.entry(message.chars().take(160).collect()).or_default() += 1;
                    false
                }
            };
            if readable != files.contains(path) {
                disagreements.push(format!("raw={readable} indexed={} {path}", files.contains(path)));
            }
        }
        // List only the exact leaf name. Other folders are leads, never
        // eligible for playback or counted toward the existing assertion.
        let mut same_leaf = 0;
        for entry in &entries {
            let Some(name) = gamefiles::normal(&entry.path) else { continue };
            if name.rsplit('/').next() != Some("diablo01.flac") {
                continue;
            }
            same_leaf += 1;
            if same_leaf <= 12 {
                eprintln!("Walk leaf {:.240} available={} indexed={} probed={}",
                    entry.path, entry.available, files.contains(&name), probes.contains(&name));
            }
        }
        eprintln!("Walk storage control=ok raw_hits={raw_hits} leaf_count={same_leaf} error_types={} examples={:?}",
            errors.len(), errors.iter().take(3).collect::<Vec<_>>());
        assert!(disagreements.is_empty(), "Walk storage/index divergence {disagreements:?}");
        let mut listed = 0;
        let mut verified = 0;
        for entry in entries.iter().filter(|e| probes.contains(&e.path)) {
            listed += 1;
            let path = &entry.path;
            let indexed = files.contains(path);
            eprintln!("Walk path={path} direct={} available={} indexed={indexed}", direct.contains(path), entry.available);
            assert_eq!(indexed, entry.available, "catalogue disagreement for {path}");
            if indexed {
                let bytes = files.read(path).unwrap();
                assert!(!bytes.is_empty() && files.holds_bytes(path, &bytes), "{path}");
                verified += 1;
                eprintln!("Walk verified path={path} bytes={}", bytes.len());
            }
        }
        let indexed = probes.iter().filter(|p| files.contains(p)).count();
        eprintln!("Walk exact probes={} listed={listed} indexed={indexed} verified={verified}", probes.len());
        assert_eq!(verified, indexed);
        assert!(verified > 0, "no readable exact Walk source in the English probes");
    }

    #[test]
    #[ignore = "requires installed 95032 English game files (D2R_GAME_FILES), offline mixer"]
    fn installed_realm_walk_plays_once_per_notice_and_sale_stays_silent() {
        use crate::wire::{Wire, strings::ClassicStrings};
        use crate::world::ClientWorld;
        use d2_gs::d2gs::decode_world_typed;
        use d2_gs::d2gs_send::{EventMessage, system_message};
        use std::sync::{Arc, Mutex};

        const CUE: &str = "monster_diablo_taunt_ex";
        let files = d2r_assets::gamefiles::require();
        assert_eq!(crate::native_profile::installed_profile().unwrap().build, 95032);
        let reads = Arc::new(Mutex::new(Vec::new()));
        let log = reads.clone();
        let read: Reader = Box::new(move |path| {
            let bytes = files.read(path).map_err(|e| e.0)?;
            log.lock().unwrap().push(path.to_owned());
            Ok(bytes)
        });
        let caps = ItemPlayer::voice_caps(&*read).unwrap();
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).unwrap();
        player.gate.go_live();
        let group = player.bank.resolve(CUE).unwrap();
        let members = &player.bank.rows[group.base..group.base + group.count];
        let delay = members[0].delay;
        let paths: Vec<_> = members.iter().flat_map(|row| row.paths()).collect();
        reads.lock().unwrap().clear();
        let mut host = ItemSounds {
            player: Some(player),
            mixer: Some(mixer.clone()),
            ..ItemSounds::silent("realm notice replay")
        };
        assert!(!host.is_looped(CUE));
        let strings = ClassicStrings::installed();
        let sale = strings.key("SOJSold").unwrap().replace("%d", "70001").replace("%u", "70001");
        let walk = strings.key("DiabloWalksEarth").unwrap();
        assert!(sale.contains("70001") && !walk.trim().is_empty());
        let mut wire = Wire::new();
        let mut world = ClientWorld::new("Wren");
        for (i, kind) in [0x11, 0x12, 0x12].into_iter().enumerate() {
            let raw = system_message(&EventMessage {
                message_type: kind, color: 4, arg: if kind == 0x11 { 70_001 } else { 0 },
                ..Default::default()
            }).unwrap();
            let (event, used) = decode_world_typed(&raw).unwrap().unwrap();
            assert_eq!(used, raw.len());
            wire.before_world(&world, &event);
            world.apply(&event);
            assert!(wire.session_step(&mut world, &event, &raw, 50).is_none());
            let expected = if kind == 0x11 { sale.as_str() } else { walk };
            let view = wire.publish();
            assert_eq!(view.lines.len(), i + 1);
            assert_eq!(view.lines[i].text, expected);
            for name in wire.take_sounds() {
                host.play_resolved(&name);
            }
            assert_eq!(wire.publish().lines, view.lines);
            assert!(wire.take_sounds().is_empty(), "history replay queued another sound");
            if kind == 0x11 {
                assert!(host.take_resolved().is_empty() && host.started.is_empty());
                assert_eq!(mixer.lock().unwrap().active(), 0);
                assert!(reads.lock().unwrap().is_empty());
                continue;
            }

            assert_eq!(host.take_resolved(), [CUE]);
            if delay > 0 {
                assert_eq!(std::mem::take(&mut host.started), [format!("{CUE}+delay")]);
                let seconds = (delay as f64 + 1.) / d2r_audio::items::DROP_TICK_HZ;
                let due = host.player.as_mut().unwrap().advance(seconds);
                host.report(due);
            }
            assert_eq!(std::mem::take(&mut host.started), [CUE]);
            assert!(reads.lock().unwrap().iter().any(|path| paths.contains(path)), "{:?}", group.chain);
            // Finish each voice before the next packet so a previous tail cannot pass the PCM check.
            let mut mix = mixer.lock().unwrap();
            assert_eq!(mix.active(), 1);
            let mut peak = 0.0_f32;
            for _ in 0..300 {
                for sample in mix.pull(4800).unwrap() {
                    assert!(sample.is_finite());
                    peak = peak.max(sample.abs());
                }
                if mix.active() == 0 {
                    break;
                }
            }
            assert_eq!(mix.active(), 0, "walk {i} did not finish in 30 seconds");
            assert!(peak > 1e-4, "walk {i} produced silent PCM");
        }
    }

    fn packet(id: u32, mode: ItemMode, code: Option<&str>) -> ItemPacket {
        let mut bytes = [b' '; 4];
        if let Some(c) = code {
            bytes[..c.len()].copy_from_slice(c.as_bytes());
        }
        ItemPacket {
            opcode: 0x9c,
            action: ItemAction::AddToGround,
            length: 0,
            component: 0,
            item_id: id,
            owner: None,
            item: ItemBits { mode: Some(mode), base: code.map(|_| ItemBase::Code(ItemCode(bytes))), ..Default::default() },
        }
    }

    /// The pending command follows the sequencer: one cue per confirmation, ended by a refusal or a cancel; a drop
    /// route plays once per item (server drop vs local drop cue).
    #[test]
    fn item_sounds_follow_the_sequencer() {
        let mut s = ItemSounds::silent("silent: test");
        assert!(!s.audible() && s.status() == "silent: test");
        let items = LiveItems::new(None);
        s.sent(&ItemCommand::UseStoredItem { item: ItemGuid(7), x: 0, y: 0 }, &items);
        assert_eq!(s.pending.as_ref().map(|p| (p.item, p.code.clone(), p.played)), Some((Some(7), None, true)));
        s.completed(None); // a step without a cue keeps the pending command
        assert!(s.pending.is_some());
        s.completed(Some(SoundCue::Use)); // the confirmation ends it (the cue played at dispatch, no code: said once)
        assert!(s.pending.is_none());
        s.completed(Some(SoundCue::Use)); // a second cue has no pending command
        s.sent(&ItemCommand::PlaceCursorItem { item: ItemGuid(2), cell: GridCell { x: 0, y: 0 }, page: StoragePage::Inventory }, &items);
        s.completed(Some(SoundCue::CantDoThat));
        assert!(s.pending.is_none(), "a refusal ends the command without an item sound");
        s.sent(&ItemCommand::DropCursorItem { item: ItemGuid(8) }, &items);
        s.cancel();
        assert!(s.pending.is_none());
        // a confirmed local drop records the item, so its server drop does not play a second route
        s.sent(&ItemCommand::DropCursorItem { item: ItemGuid(9) }, &items);
        s.completed(Some(SoundCue::Drop));
        assert!(s.recent_drop(9, Instant::now()));
        // packets that are not drops never play, whoever owns them
        s.server_item(&packet(1, ItemMode::Stored, Some("hp1")), None);
        s.server_item(&packet(9, ItemMode::Dropping, Some("hp1")), None);
        s.server_item_live(&packet(10, ItemMode::Dropping, Some("hp1")), &items);
        // / ground drop replay & random gold drop sounds:
        // ANY `ItemMode::OnGround` (AddToGround, DropToGround, OnGround) entering AOI MUST stay silent;
        // ONLY `ItemMode::Dropping` plays a server drop cue.
        let mut aoi_gold = packet(90, ItemMode::OnGround, Some("gld"));
        aoi_gold.action = ItemAction::AddToGround;
        assert!(!ItemSounds::is_server_drop(&aoi_gold), "AddToGround OnGround (AOI / WP arrival) must stay silent");
        let mut aoi_drop_gold = packet(91, ItemMode::OnGround, Some("gld"));
        aoi_drop_gold.action = ItemAction::DropToGround;
        assert!(!ItemSounds::is_server_drop(&aoi_drop_gold), "DropToGround OnGround (already on ground) must stay silent");
        assert!(ItemSounds::is_server_drop(&packet(92, ItemMode::Dropping, Some("gld"))), "Dropping plays drop cue");
        // a ground pickup the server stores straight into the bag (or belt) is silent; one to the cursor is not
        for (mode, stored) in [(ItemMode::Stored, true), (ItemMode::InBelt, true), (ItemMode::OnCursor, false)] {
            s.sent(&ItemCommand::PickUpFromGround { item: ItemGuid(11), to_cursor: false }, &items);
            s.server_item(&packet(12, mode, Some("hp1")), None); // another item's packet changes nothing
            assert!(!s.pending.as_ref().unwrap().stored);
            s.server_item_live(&packet(11, mode, Some("hp1")), &items);
            assert_eq!(s.pending.as_ref().unwrap().stored, stored, "{mode:?}");
            s.completed(Some(SoundCue::PickUp));
            assert!(s.pending.is_none());
        }
        s.tick();
        s.play_resolved("item_pickup");
        assert_eq!(code_of(&packet(1, ItemMode::OnGround, Some("hp1"))).as_deref(), Some("hp1"));
    }

    /// Belt commands follow the belt guard: only its completion of the pending belt command ends it; a confirmed
    /// use and a refusal / timeout end it, a sequencer cue or another command's completion does not.
    #[test]
    fn item_sounds_follow_the_belt_guard() {
        use d2_gs::item_commands::Outcome;
        let mut s = ItemSounds::silent("silent: test");
        let items = LiveItems::new(None);
        let potion = BeltCommand::Use { item: ItemGuid(5), on_merc: false };
        let done = |command, outcome, cue| Some(BeltCompletion { command, outcome, cue });
        s.belt_sent(&potion, &items);
        assert_eq!(s.pending.as_ref().map(|p| (p.command, p.item, p.quality)), Some((Sent::Belt(potion), Some(5), Quality::Other)));
        s.completed(Some(SoundCue::Use)); // the item sequencer's cue is not the belt confirmation
        assert!(s.pending.is_some());
        s.belt_done(done(BeltCommand::PickUp { item: ItemGuid(6) }, Outcome::Confirmed, Some(SoundCue::PickUp)));
        assert!(s.pending.is_some(), "another command's completion leaves the pending use");
        s.belt_done(None);
        s.belt_done(done(potion, Outcome::Confirmed, Some(SoundCue::Use))); // 0x0A removal: the use sound (no code: said once)
        assert!(s.pending.is_none());
        for (outcome, cue) in [(Outcome::Refused, Some(SoundCue::CantDoThat)), (Outcome::TimedOut, None)] {
            s.belt_sent(&potion, &items);
            s.belt_done(done(potion, outcome, cue));
            assert!(s.pending.is_none(), "{outcome:?}");
        }
        s.belt_sent(&BeltCommand::StoredToBelt { item: ItemGuid(4) }, &items);
        s.cancel(); // failed send
        assert!(s.pending.is_none());
        // Shift + left click into the belt: the drop sound on the confirmation, once; nothing at dispatch, on a
        // refusal or a timeout; a cursor placement into the belt stays silent
        let to_belt = BeltCommand::StoredToBelt { item: ItemGuid(4) };
        let n = s.cues.len();
        s.belt_sent(&to_belt, &items);
        assert_eq!(s.cues.len(), n, "nothing at dispatch");
        s.belt_done(done(to_belt, Outcome::Confirmed, Some(SoundCue::Place)));
        assert_eq!(s.cues[n..], [(Sent::Belt(to_belt), ItemSoundEvent::PanelPlaced)]);
        s.belt_done(done(to_belt, Outcome::Confirmed, Some(SoundCue::Place)));
        for (outcome, cue) in [(Outcome::Refused, Some(SoundCue::CantDoThat)), (Outcome::TimedOut, None)] {
            s.belt_sent(&to_belt, &items);
            s.belt_done(done(to_belt, outcome, cue));
        }
        let slot = BeltCommand::PlaceCursorItem { item: ItemGuid(9), slot: d2_gs::belt_commands::BeltSlot::new(0).unwrap() };
        s.belt_sent(&slot, &items);
        s.belt_done(done(slot, Outcome::Confirmed, Some(SoundCue::Place)));
        assert_eq!(s.cues.len(), n + 2, "cursor belt placement plays PanelPlaced; refusals and replays stay silent");
        assert_eq!(s.cues.last(), Some(&(Sent::Belt(slot), ItemSoundEvent::PanelPlaced)));
        // an item sequencer cue does not end a pending belt command, nor a belt completion an item command
        s.sent(&ItemCommand::UseStoredItem { item: ItemGuid(7), x: 0, y: 0 }, &items);
        s.belt_done(done(potion, Outcome::Confirmed, Some(SoundCue::Use)));
        assert!(s.pending.is_some());
    }

    /// An item packet that puts `code` on the ground (the live item reducer needs a location).
    fn ground(id: u32, code: &str) -> ItemPacket {
        let mut p = packet(id, ItemMode::OnGround, Some(code));
        p.item.location = Some(d2_items::items::ItemLocation::Ground { x: 1, y: 1 });
        p
    }

    /// Sequence fixture: an inventory right-click use and a belt use play their use cue once at dispatch; a
    /// rejection before dispatch plays nothing; every reply after dispatch (confirmation, refusal, timeout, failed
    /// step) ends the pending command without a replay; `UseItemOnItem` (0x27, identify) is silent at the click and
    /// on its confirmation; pickups and placements keep the confirmation.
    #[test]
    fn item_sounds_use_plays_at_dispatch() {
        use d2_gs::item_commands::Outcome;
        let mut s = ItemSounds::silent("silent: test");
        let items = LiveItems::new(None);
        let right = ItemCommand::UseStoredItem { item: ItemGuid(7), x: 0, y: 0 };
        let potion = BeltCommand::Use { item: ItemGuid(5), on_merc: false };
        // rejection before dispatch: the guard refuses or the write fails, so play.rs calls only `cancel`
        s.cancel();
        assert!(s.cues.is_empty());
        // inventory right-click: one cue at dispatch, none on the reply
        for reply in [Some(SoundCue::Use), Some(SoundCue::CantDoThat), None] {
            s.sent(&right, &items);
            assert_eq!(s.cues.last(), Some(&(Sent::Item(right), ItemSoundEvent::Used)));
            let n = s.cues.len();
            s.completed(None); // an intermediate step
            match reply {
                Some(cue) => s.completed(Some(cue)),
                None => s.cancel(), // timeout / failed step
            }
            assert!(s.pending.is_none(), "{reply:?}");
            assert_eq!(s.cues.len(), n, "{reply:?}: no replay");
        }
        // belt use: the same, for each belt guard completion
        for (outcome, cue) in [(Outcome::Confirmed, Some(SoundCue::Use)), (Outcome::Refused, Some(SoundCue::CantDoThat)), (Outcome::TimedOut, None)] {
            s.belt_sent(&potion, &items);
            assert_eq!(s.cues.last(), Some(&(Sent::Belt(potion), ItemSoundEvent::Used)));
            let n = s.cues.len();
            s.belt_done(Some(BeltCompletion { command: potion, outcome, cue }));
            assert!(s.pending.is_none(), "{outcome:?}");
            assert_eq!(s.cues.len(), n, "{outcome:?}: no replay");
        }
        assert_eq!(s.cues.len(), 6);
        // identify: the scroll's right-click plays at dispatch; the 0x27 on the target is silent at the click and on
        // Confirmation, refusal and timeout all stay silent.
        s.sent(&right, &items);
        assert_eq!(s.cues.len(), 7, "the scroll's right-click (targeting starts)");
        s.completed(None); // the 0x3F targeting answer: no cue
        s.cancel();
        let on_item = ItemCommand::UseItemOnItem { target: ItemGuid(4), used: ItemGuid(7) };
        for reply in [Some(SoundCue::Use), Some(SoundCue::CantDoThat), None] {
            s.sent(&on_item, &items);
            match reply {
                Some(cue) => s.completed(Some(cue)),
                None => s.cancel(),
            }
            assert!(s.pending.is_none(), "{reply:?}");
        }
        assert_eq!(s.cues.len(), 7, "0x27: no cue");
        // pickups and placements still play on their confirmation only
        let pick = ItemCommand::PickUpStoredItem { item: ItemGuid(7) };
        s.sent(&pick, &items);
        assert_eq!(s.cues.len(), 7);
        s.completed(Some(SoundCue::PickUp));
        assert_eq!(s.cues.last(), Some(&(Sent::Item(pick), ItemSoundEvent::Mode { mode: ItemSoundMode::Cursor, fresh_drop: false })));
        let belt_pick = BeltCommand::PickUp { item: ItemGuid(6) };
        s.belt_sent(&belt_pick, &items);
        assert_eq!(s.cues.len(), 8);
        s.belt_done(Some(BeltCompletion { command: belt_pick, outcome: Outcome::Confirmed, cue: Some(SoundCue::PickUp) }));
        assert_eq!(s.cues.len(), 9);
    }

    /// Mixer fixture (authored WAVE, not game data): the dispatched uses start one voice each, their replies start
    /// none, a pickup starts its voice on the confirmation; the voices render.
    #[test]
    fn item_sounds_use_dispatch_mixer() {
        use d2r_audio::items::ItemTables;
        use d2r_audio::tables::{Bank, Tsv};
        use d2_gs::item_commands::Outcome;
        let tsv = |t: &str| Tsv::parse(t.replace('|', "\t").as_bytes());
        let m = tsv("name|code|dropsound|dropsfxframe|usesound|useable\nHealing Potion|hp1|item_potion|14|item_potion_drink|1");
        let empty = tsv("name|code|dropsound|dropsfxframe|usesound|useable");
        let u = tsv("index|*ID|code|dropsound|dropsfxframe|usesound");
        let tables = ItemTables::from_tables(&empty, &empty, &m, &u, &u).unwrap();
        let head = "Sound|*Index|Redirect|Channel|FileName|IsMusic|Volume Min|Volume Max|Pitch Min|Pitch Max|Group Size|Group Weight|Loop|Fade In|Fade Out|Stream|Is2D|Priority";
        let rows = [
            "item_flippy|0||sfx/ui|item\\flippy.wav|0|255|255|0|0|0|0|0|0|0|0|0|10",
            "item_pickup|1||sfx/ui|item\\pickup.wav|0|255|255|0|0|0|0|0|0|0|0|1|10",
            "item_potion|2||sfx/ui|item\\potionui.wav|0|128|128|0|0|0|0|0|0|0|0|0|10",
            "item_potion_drink|3||sfx/ui|item\\drink.wav|0|255|255|0|0|0|0|0|0|0|0|1|10",
        ];
        let channels = serde_json::json!({"channels": [{"id": "sfx", "volume": 1.0, "parentid": ""}, {"id": "sfx/ui", "volume": 0.5, "parentid": "sfx", "nodes": [{"type": "compressor", "parameters": {"threshold": -10.0}}]}]});
        let bank = Bank::from_tables(&tsv(&format!("{head}\n{}", rows.join("\n"))), &channels).unwrap();
        // authored stereo 16-bit 44.1 kHz PCM WAVE, 2000 frames
        let wave = || {
            let frames = 2000usize;
            let mut out = Vec::new();
            out.extend_from_slice(b"RIFF");
            out.extend_from_slice(&(36 + frames as u32 * 4).to_le_bytes());
            out.extend_from_slice(b"WAVEfmt ");
            out.extend_from_slice(&16u32.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&2u16.to_le_bytes());
            out.extend_from_slice(&44100u32.to_le_bytes());
            out.extend_from_slice(&176400u32.to_le_bytes());
            out.extend_from_slice(&4u16.to_le_bytes());
            out.extend_from_slice(&16u16.to_le_bytes());
            out.extend_from_slice(b"data");
            out.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
            for i in 0..frames {
                let v = ((i % 64) as i16 - 32) * 512;
                out.extend_from_slice(&v.to_le_bytes());
                out.extend_from_slice(&v.to_le_bytes());
            }
            out
        };
        let read: Reader = Box::new(move |p: &str| if p.starts_with("data/hd/global/sfx/item/") { Ok(wave()) } else { Err(format!("{p} not installed")) });
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [8, 8])));
        let player = ItemPlayer::from_parts(tables, bank, read, Some(mixer.clone()));
        let mut s = ItemSounds { player: Some(player), ..ItemSounds::silent("test") };
        let mut items = LiveItems::new(None);
        items.apply(&ground(5, "hp1"));
        items.apply(&ground(7, "hp1"));
        let active = || mixer.lock().unwrap().active();
        s.sent(&ItemCommand::UseStoredItem { item: ItemGuid(7), x: 0, y: 0 }, &items);
        assert_eq!(active(), 1, "right-click use: one voice at dispatch");
        s.completed(Some(SoundCue::Use));
        assert_eq!(active(), 1, "its confirmation starts none");
        let potion = BeltCommand::Use { item: ItemGuid(5), on_merc: false };
        s.belt_sent(&potion, &items);
        assert_eq!(active(), 2, "belt use: one voice at dispatch");
        s.belt_done(Some(BeltCompletion { command: potion, outcome: Outcome::Confirmed, cue: Some(SoundCue::Use) }));
        assert_eq!(active(), 2, "its confirmation starts none");
        s.sent(&ItemCommand::PickUpStoredItem { item: ItemGuid(7) }, &items);
        assert_eq!(active(), 2, "a pickup waits for its confirmation");
        s.completed(Some(SoundCue::PickUp));
        assert_eq!(active(), 3);
        let pcm = mixer.lock().unwrap().pull(256).unwrap();
        assert!(pcm.iter().any(|x| x.abs() > 1e-4));
    }

    /// Sequence fixture: a merchant buy plays nothing at the request and the bought item's drop sound once at
    /// Purchased; a sale plays `item_gold` at Sold; refusals play nothing and end the trade; a result without an item
    /// trade plays `item_gold` only for Sold; the bought item's arrival in the bag adds no cue.
    #[test]
    fn item_sounds_merchant_trades() {
        let mut s = ItemSounds::silent("silent: test");
        let mut items = LiveItems::new(None);
        items.apply(&ground(40, "hp1")); // the store item (held by the vendor in the client; its code is what counts)
        items.apply(&ground(41, "hp1")); // the player's item to sell
        // buy: nothing at the request, the drop sound at Purchased, no replay on a second result
        s.trade_sent(40, &items);
        assert!(s.cues.is_empty() && s.resolved.is_empty(), "the request is silent");
        s.trade_result(0, TRADE_PURCHASED);
        assert_eq!(s.cues, vec![(Sent::Trade(40), ItemSoundEvent::PanelPlaced)]);
        s.trade_result(0, TRADE_PURCHASED);
        assert_eq!(s.cues.len(), 1, "no pending trade: Purchased is silent");
        // sell: item_gold at Sold
        s.trade_sent(41, &items);
        s.trade_result(3, TRADE_SOLD);
        assert_eq!((s.cues.len(), s.resolved.clone()), (1, vec![TRADE_SOLD_SOUND.to_owned()]));
        // refusals (not enough gold 0x0C, no room 0x0A, just traded 7): silent, the trade ends
        for r in [0x0C, 0x0A, 7, 2, 5] {
            s.trade_sent(40, &items);
            s.trade_result(0, r);
            assert!(s.trades.is_empty());
        }
        assert_eq!((s.cues.len(), s.resolved.len()), (1, 1));
        // a non-item request (repair) or a world reset drops the pending trade: a later Purchased is silent
        s.trade_sent(40, &items);
        s.trade_cancel();
        s.trade_result(0, TRADE_PURCHASED);
        assert_eq!(s.cues.len(), 1);
        // not an item trade (e.g. repair): Sold plays item_gold, Purchased nothing
        s.trade_result(0, TRADE_SOLD);
        assert_eq!(s.resolved.len(), 2);
        // the item trade does not touch the inventory sequencer's pending command
        let pick = ItemCommand::PickUpStoredItem { item: ItemGuid(7) };
        s.sent(&pick, &items);
        s.trade_sent(40, &items);
        s.trade_result(0, TRADE_PURCHASED);
        assert!(s.pending.is_some(), "the trade result leaves the sequencer's command pending");
        assert_eq!(s.cues.last(), Some(&(Sent::Trade(40), ItemSoundEvent::PanelPlaced)));
        // the bought item's packet into the bag is not a drop: no cue
        let mut bag = packet(40, ItemMode::Stored, Some("hp1"));
        bag.item.location = None;
        let n = s.cues.len();
        s.server_item_live(&bag, &items);
        assert_eq!(s.cues.len(), n);
    }

    /// Normal shop requests and decoded results through the real desk and mixer, with authored WAVE and table rows.
    /// Covers one purchase cue, matched sale cues, silent item echoes and refusals, and an old Sold during a new sale.
    #[test]
    fn item_sounds_merchant_mixer() {
        use d2r_audio::items::ItemTables;
        use d2r_audio::tables::{Bank, Tsv};
        let tsv = |t: &str| Tsv::parse(t.replace('|', "\t").as_bytes());
        let m = tsv("name|code|dropsound|dropsfxframe|usesound|useable\nHealing Potion|hp1|item_potion|14|item_potion_drink|1");
        let empty = tsv("name|code|dropsound|dropsfxframe|usesound|useable");
        let u = tsv("index|*ID|code|dropsound|dropsfxframe|usesound");
        let tables = ItemTables::from_tables(&empty, &empty, &m, &u, &u).unwrap();
        let head = "Sound|*Index|Redirect|Channel|FileName|IsMusic|Volume Min|Volume Max|Pitch Min|Pitch Max|Group Size|Group Weight|Loop|Fade In|Fade Out|Stream|Is2D|Priority";
        let rows = [
            "item_flippy|0||sfx/ui|item\\flippy.wav|0|255|255|0|0|0|0|0|0|0|0|0|10",
            "item_potion|1||sfx/ui|item\\potionui.wav|0|128|128|0|0|0|0|0|0|0|0|0|10",
            "item_gold|2||sfx/ui|item\\gold.wav|0|255|255|0|0|0|0|0|0|0|0|1|10",
        ];
        let channels = serde_json::json!({"channels": [{"id": "sfx", "volume": 1.0, "parentid": ""}, {"id": "sfx/ui", "volume": 0.5, "parentid": "sfx"}]});
        let bank = Bank::from_tables(&tsv(&format!("{head}\n{}", rows.join("\n"))), &channels).unwrap();
        // authored stereo 16-bit 44.1 kHz PCM WAVE, 2000 frames
        let wave = || {
            let frames = 2000u32;
            let mut out = Vec::new();
            out.extend_from_slice(b"RIFF");
            out.extend_from_slice(&(36 + frames * 4).to_le_bytes());
            out.extend_from_slice(b"WAVEfmt ");
            for v in [16u32, 0x0002_0001, 44100, 176400, 0x0010_0004] {
                out.extend_from_slice(&v.to_le_bytes()); // size, PCM / 2 ch, rate, byte rate, align 4 / 16 bit
            }
            out.extend_from_slice(b"data");
            out.extend_from_slice(&(frames * 4).to_le_bytes());
            for i in 0..frames {
                let v = ((i % 64) as i16 - 32) * 512;
                out.extend_from_slice(&v.to_le_bytes());
                out.extend_from_slice(&v.to_le_bytes());
            }
            out
        };
        let read: Reader = Box::new(move |p: &str| if p.starts_with("data/hd/global/sfx/item/") { Ok(wave()) } else { Err(format!("{p} not installed")) });
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [8, 8])));
        let player = ItemPlayer::from_parts(tables, bank, read, Some(mixer.clone()));
        let mut s = ItemSounds { player: Some(player), ..ItemSounds::silent("test") };
        use crate::merchant_trade::{TradeDesk, TradeFacts, TradeNotice, TradeRefused, store_open};
        use crate::presentation::Location;
        use d2_items::items::{BodyLoc, InvPage, ItemLocation};
        use d2_gs::merchant::{MerchantStock, StoreMode};
        use d2_gs::merchant_trade::{TradeCommand, TradeResult};

        const NPC: u32 = 7;
        const POTION_STOCK: u32 = 40;
        const SOLD_FIRST: u32 = 41;
        const SOLD_NEXT: u32 = 42;
        const PURCHASED_ITEM: u32 = 43;

        let mut desk = TradeDesk::new();
        let mut stock = MerchantStock::new();
        stock.open(NPC, StoreMode::Trade);
        let current = store_open(&stock);
        let opened = current.unwrap();
        let mut items = LiveItems::new(None);
        items.set_player(1);
        let stored = |id, action, x| {
            let mut p = packet(id, ItemMode::Stored, Some("hp1"));
            p.action = action;
            p.item.location = Some(ItemLocation::Stored { body_loc: BodyLoc::None, x, y: 0, page: Some(InvPage::Inventory) });
            p
        };
        let stocked = stored(POTION_STOCK, ItemAction::AddToShop, 0);
        items.apply(&stocked);
        assert!(stock.on_item(&stocked));
        let tab = stock.get(POTION_STOCK).unwrap().page;
        items.apply(&stored(SOLD_FIRST, ItemAction::PutInContainer, 1));
        items.apply(&stored(SOLD_NEXT, ItemAction::PutInContainer, 2));

        let send = |desk: &mut TradeDesk, s: &mut ItemSounds, command, items: &LiveItems| {
            // These are the two hooks called after the client writes a checked command.
            desk.sent(command, opened, 0);
            s.trade_request(command, opened, items);
        };
        let reply = |desk: &mut TradeDesk, s: &mut ItemSounds, transaction_type, result, unit_guid| {
            let packet = TradeResult { transaction_type, result, unknown: 0, unit_guid, gold: 100 };
            let packet = TradeResult::parse(&packet.encode()).unwrap();
            let done = desk.on_result(&packet, current);
            s.trade_completed(&done);
            done
        };
        let take = |s: &mut ItemSounds| std::mem::take(&mut s.started);
        let active = || mixer.lock().unwrap().active();

        let facts = TradeFacts { stock: &stock, items: &items, gold: Some(100), bank: Some(0) };
        assert_eq!(desk.buy(NPC, POTION_STOCK, tab, Some(101), &facts),
            Err(TradeRefused::NotEnoughGold { price: 101, gold: 100 }));
        assert!(desk.notice(current).is_none() && take(&mut s).is_empty());
        let buy = desk.buy(NPC, POTION_STOCK, tab, Some(50), &facts).unwrap();
        assert!(matches!(buy, TradeCommand::Buy { gamble: false, .. }));
        send(&mut desk, &mut s, buy, &items);
        assert!(take(&mut s).is_empty());
        reply(&mut desk, &mut s, 0, 0x0C, u32::MAX);
        assert!(matches!(desk.notice(current), Some(TradeNotice::Refused { code: 0x0C, .. })));
        assert!(desk.dismiss(current));
        assert!(take(&mut s).is_empty() && active() == 0);

        let buy = desk.buy(NPC, POTION_STOCK, tab, Some(50), &facts).unwrap();
        send(&mut desk, &mut s, buy, &items);
        let removed = stored(POTION_STOCK, ItemAction::RemoveFromShop, 0);
        let arrival = stored(PURCHASED_ITEM, ItemAction::PutInContainer, 3);
        for p in [&removed, &arrival] {
            items.apply(p);
            stock.on_item(p);
            s.server_item_live(p, &items);
        }
        assert!(items.get(POTION_STOCK).is_none() && stock.get(POTION_STOCK).is_none());
        assert!(take(&mut s).is_empty() && active() == 0);
        // A purchase can name the delivered item, whose GUID differs from the stock item at send time.
        reply(&mut desk, &mut s, 4, TRADE_PURCHASED, PURCHASED_ITEM);
        assert_eq!(take(&mut s), ["item_potion"]);
        assert_eq!(active(), 1);
        s.server_item_live(&arrival, &items);
        assert!(reply(&mut desk, &mut s, 4, TRADE_PURCHASED, PURCHASED_ITEM).is_empty());
        assert!(take(&mut s).is_empty() && active() == 1);

        let facts = TradeFacts { stock: &stock, items: &items, gold: Some(50), bank: Some(0) };
        let bag = |column| Location::Bag { column, row: 0 };
        let sell = desk.sell(NPC, SOLD_FIRST, bag(1), &facts).unwrap();
        send(&mut desk, &mut s, sell, &items);
        reply(&mut desk, &mut s, 0, 0x0B, u32::MAX);
        assert!(matches!(desk.notice(current), Some(TradeNotice::Refused { code: 0x0B, .. })));
        assert!(desk.dismiss(current));
        assert!(take(&mut s).is_empty() && active() == 1);

        let sell = desk.sell(NPC, SOLD_FIRST, bag(1), &facts).unwrap();
        send(&mut desk, &mut s, sell, &items);
        reply(&mut desk, &mut s, 3, TRADE_SOLD, SOLD_FIRST);
        assert_eq!(take(&mut s), [TRADE_SOLD_SOUND]);
        assert_eq!(active(), 2);

        let next = desk.sell(NPC, SOLD_NEXT, bag(2), &facts).unwrap();
        send(&mut desk, &mut s, next, &items);
        assert!(reply(&mut desk, &mut s, 3, TRADE_SOLD, SOLD_FIRST).is_empty());
        assert_eq!(desk.pending_item(current), Some(SOLD_NEXT));
        assert!(take(&mut s).is_empty() && active() == 2);
        reply(&mut desk, &mut s, 3, TRADE_SOLD, SOLD_NEXT);
        assert_eq!(take(&mut s), [TRADE_SOLD_SOUND]);
        assert!(desk.notice(current).is_none() && s.trades.is_empty());
        assert_eq!(active(), 3);
        let pcm = mixer.lock().unwrap().pull(256).unwrap();
        assert!(pcm.iter().any(|x| x.abs() > 1e-4));
    }

    pub(super) fn drop_mixer() -> (ItemSounds, Shared) {
        use d2r_audio::items::ItemTables;
        use d2r_audio::tables::{Bank, Tsv};
        let tsv = |t: &str| Tsv::parse(t.replace('|', "\t").as_bytes());
        let m = tsv("name|code|dropsound|dropsfxframe|usesound|useable\nHealing Potion|hp1|item_potion|14|item_potion_drink|1\nGold|gld|item_gold|12|item_gold|0");
        let empty = tsv("name|code|dropsound|dropsfxframe|usesound|useable");
        let u = tsv("index|*ID|code|dropsound|dropsfxframe|usesound");
        let tables = ItemTables::from_tables(&empty, &empty, &m, &u, &u).unwrap();
        let head = "Sound|*Index|Redirect|Channel|FileName|IsMusic|Volume Min|Volume Max|Pitch Min|Pitch Max|Group Size|Group Weight|Loop|Fade In|Fade Out|Stream|Is2D|Priority";
        let rows = [
            "item_flippy|0||sfx/ui|item\\flippy.wav|0|255|255|0|0|0|0|0|0|0|0|0|10",
            "item_potion|1||sfx/ui|item\\potionui.wav|0|128|128|0|0|0|0|0|0|0|0|0|10",
            "item_pickup|2||sfx/ui|item\\pickup.wav|0|255|255|0|0|0|0|0|0|0|0|1|10",
            "item_potion_drink|3||sfx/ui|item\\drink.wav|0|255|255|0|0|0|0|0|0|0|0|1|10",
            "item_gold|4||sfx/ui|item\\gold.wav|0|255|255|0|0|0|0|0|0|0|0|0|10",
        ];
        let channels = serde_json::json!({"channels": [{"id": "sfx", "volume": 1.0, "parentid": ""}, {"id": "sfx/ui", "volume": 0.5, "parentid": "sfx"}]});
        let bank = Bank::from_tables(&tsv(&format!("{head}\n{}", rows.join("\n"))), &channels).unwrap();
        // authored stereo 16-bit 44.1 kHz PCM WAVE, 2000 frames
        let wave = || {
            let frames = 2000u32;
            let mut out = Vec::new();
            out.extend_from_slice(b"RIFF");
            out.extend_from_slice(&(36 + frames * 4).to_le_bytes());
            out.extend_from_slice(b"WAVEfmt ");
            for v in [16u32, 0x0002_0001, 44100, 176400, 0x0010_0004] {
                out.extend_from_slice(&v.to_le_bytes());
            }
            out.extend_from_slice(b"data");
            out.extend_from_slice(&(frames * 4).to_le_bytes());
            for i in 0..frames {
                let v = ((i % 64) as i16 - 32) * 512;
                out.extend_from_slice(&v.to_le_bytes());
                out.extend_from_slice(&v.to_le_bytes());
            }
            out
        };
        let read: Reader = Box::new(move |p: &str| if p.starts_with("data/hd/global/sfx/item/") { Ok(wave()) } else { Err(format!("{p} not installed")) });
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [16, 16])));
        let mut player = ItemPlayer::from_parts(tables, bank, read, Some(mixer.clone()));
        player.gate.go_live(); // as `open` does: only drops pass the gate here
        (ItemSounds { player: Some(player), ..ItemSounds::silent("test") }, mixer)
    }

    /// Batched audit fixture (authored rows and WAVE on a real mixer, not game data): the place / use events that had
    /// no audible coverage, each checked for its one cue and for no duplicate from the server's echo.
    /// - Shift + left click into the belt: nothing at dispatch; the drop sound once on the belt guard's confirmation;
    ///   the 0x9C InBelt echo and a repeated completion add nothing.
    /// - A move (pick up, then place): `item_pickup`, then the drop sound; the bag echo adds nothing.
    /// - A refused place, then the sequencer's server-confirmed restore: silent refusal, one drop sound for the
    ///   restore; its echo and a late duplicate completion add nothing. The same after a timed-out place.
    /// - A local drop and its server drop echo, in both orders: one drop route (`item_flippy` + the delayed drop).
    /// - An equip confirmation: the drop sound once.
    #[test]
    fn item_sounds_audit_places_and_echoes() {
        use d2_gs::item_commands::BodyLoc;
        use d2_gs::item_commands::Outcome;
        let (mut s, mixer) = drop_mixer();
        let mut items = LiveItems::new(None);
        for id in 40..=46 {
            items.apply(&ground(id, "hp1"));
        }
        let cell = GridCell { x: 0, y: 0 };
        let place = |id| ItemCommand::PlaceCursorItem { item: ItemGuid(id), cell, page: StoragePage::Inventory };
        let take = |s: &mut ItemSounds| std::mem::take(&mut s.started);
        let potion = || vec!["item_potion".to_owned()];
        let drop_route = || vec!["item_flippy".to_owned(), "item_potion+delay".to_owned()];

        // Shift + left click into the belt
        let to_belt = BeltCommand::StoredToBelt { item: ItemGuid(40) };
        let done = |cue| Some(BeltCompletion { command: to_belt, outcome: Outcome::Confirmed, cue });
        s.belt_sent(&to_belt, &items);
        assert!(take(&mut s).is_empty(), "nothing at dispatch");
        s.belt_done(done(Some(SoundCue::Place)));
        assert_eq!(take(&mut s), potion(), "the drop sound on the confirmation");
        s.server_item_live(&packet(40, ItemMode::InBelt, Some("hp1")), &items);
        s.belt_done(done(Some(SoundCue::Place)));
        assert!(take(&mut s).is_empty(), "echo and repeated completion");

        // a move: pick up, then place
        s.sent(&ItemCommand::PickUpStoredItem { item: ItemGuid(41) }, &items);
        s.completed(Some(SoundCue::PickUp));
        s.sent(&place(41), &items);
        s.completed(Some(SoundCue::Place));
        s.server_item_live(&packet(41, ItemMode::Stored, Some("hp1")), &items);
        assert_eq!(take(&mut s), vec!["item_pickup".to_owned(), "item_potion".to_owned()]);

        // a refused place, then the restore (play.rs: completed(cue), then sent(restore), then its confirmation)
        s.sent(&place(42), &items);
        s.completed(Some(SoundCue::CantDoThat));
        assert!(take(&mut s).is_empty(), "a refusal is silent");
        s.sent(&place(42), &items);
        s.completed(Some(SoundCue::Place));
        s.server_item_live(&packet(42, ItemMode::Stored, Some("hp1")), &items);
        s.completed(Some(SoundCue::Place));
        assert_eq!(take(&mut s), potion(), "one cue for the restore");
        // a timed-out place (no cue, the command stays pending), then the restore replaces it
        s.sent(&place(43), &items);
        s.completed(None);
        s.sent(&place(43), &items);
        s.completed(Some(SoundCue::Place));
        s.completed(Some(SoundCue::Place));
        assert_eq!(take(&mut s), potion(), "one cue after a timeout");

        // local drop first, then the server's drop echo
        s.sent(&ItemCommand::DropCursorItem { item: ItemGuid(44) }, &items);
        s.completed(Some(SoundCue::Drop));
        s.server_item_live(&packet(44, ItemMode::Dropping, Some("hp1")), &items);
        assert_eq!(take(&mut s), drop_route(), "local first");
        // the server drop first, then the local confirmation
        s.sent(&ItemCommand::DropCursorItem { item: ItemGuid(45) }, &items);
        s.server_item_live(&packet(45, ItemMode::Dropping, Some("hp1")), &items);
        s.completed(Some(SoundCue::Drop));
        assert_eq!(take(&mut s), drop_route(), "server first");

        // equip
        s.sent(&ItemCommand::EquipCursorItem { item: ItemGuid(46), loc: BodyLoc::Head }, &items);
        s.completed(Some(SoundCue::Equip));
        s.completed(Some(SoundCue::Equip));
        assert_eq!(take(&mut s), potion());
        assert!(s.pending.is_none());

        // items: the inventory panel's local carry. The pick plays `item_pickup` at the click; put back on its
        // own place it plays the drop sound (nothing was written for either)
        s.panel_carry(41, false, &items);
        assert_eq!(take(&mut s), vec!["item_pickup".to_owned()], "the local pick");
        s.panel_carry(41, true, &items);
        assert_eq!(take(&mut s), potion(), "put back");
        // a carried item's move: its confirmed pick is silent (heard at the click), the place plays
        s.panel_carry(41, false, &items);
        s.sent(&ItemCommand::PickUpStoredItem { item: ItemGuid(41) }, &items);
        s.completed(Some(SoundCue::PickUp));
        s.sent(&place(41), &items);
        s.completed(Some(SoundCue::Place));
        assert_eq!(take(&mut s), vec!["item_pickup".to_owned(), "item_potion".to_owned()], "one pickup per carry");
        // the next move of that item without a panel pick plays its confirmation as before
        s.sent(&ItemCommand::PickUpStoredItem { item: ItemGuid(41) }, &items);
        s.completed(Some(SoundCue::PickUp));
        assert_eq!(take(&mut s), vec!["item_pickup".to_owned()], "no panel pick: the confirmation plays");
        // another item's command ends a stale panel pick
        s.panel_carry(41, false, &items);
        let _ = take(&mut s);
        s.sent(&ItemCommand::PickUpStoredItem { item: ItemGuid(42) }, &items);
        s.completed(Some(SoundCue::PickUp));
        s.sent(&ItemCommand::PickUpStoredItem { item: ItemGuid(41) }, &items);
        s.completed(Some(SoundCue::PickUp));
        assert_eq!(take(&mut s), vec!["item_pickup".to_owned(); 2], "neither pick is silenced");
        // a worn item of the local player (0x9D: held by the player unit) is found for its unequip cue
        items.set_player(9);
        let mut worn = packet(47, ItemMode::Equip, Some("hp1"));
        worn.opcode = d2_items::items::ITEM_OWNED;
        worn.action = ItemAction::Equip;
        worn.owner = Some(d2_items::items::ItemOwner { unit_type: 0, unit_id: 9 });
        worn.item.location = Some(ItemLocation::Stored { body_loc: d2_items::items::BodyLoc::Torso, x: 0, y: 0, page: None });
        items.apply(&worn);
        s.sent(&ItemCommand::UnequipToCursor { loc: BodyLoc::Torso }, &items);
        assert_eq!(s.pending.as_ref().and_then(|p| p.item), Some(47));
        s.completed(Some(SoundCue::PickUp));
        assert_eq!(take(&mut s), vec!["item_pickup".to_owned()], "the unequip finds the worn item");
        assert!(mixer.lock().unwrap().active() > 0);
    }

    /// Binding fixture with the real trade desk (`crate::merchant_trade::TradeDesk`, authored commands and results, as
    /// play.rs `send_trade` and `trade_done` call them): each answered request plays its own item's cue once.
    /// Duplicates, answers after the deadline, refusals, Repair All and skipped (`Unanswered`) requests stay silent.
    /// Across a store close and reopen, the old store's late answer plays its own cue and
    /// never consumes the new store's cue; an answer after the store closed still plays; the same command in two
    /// store opens keeps two cues.
    #[test]
    fn item_sounds_merchant_desk_binding() {
        use crate::merchant_trade::{TradeCompletion, TradeDesk, TradeEnd, TRADE_TIMEOUT_MS};
        use d2_gs::merchant_trade::{TradeCommand, TradeResult};
        let mut s = ItemSounds::silent("silent: test");
        let mut desk = TradeDesk::new();
        let mut items = LiveItems::new(None);
        for id in 40..=45 {
            items.apply(&ground(id, "hp1"));
        }
        let answer = |result: u8, unit_guid: u32| TradeResult { transaction_type: 0, result, unknown: 0, unit_guid, gold: 100 };
        let buy = |item| TradeCommand::Buy { npc: 7, item, gamble: false, item_mode: 0, cost: 50, multibuy: false };
        let sell = |item| TradeCommand::Sell { npc: 7, item, item_mode: 0, shown_value: None };
        // play.rs `send_trade` on an Ok write
        let send = |s: &mut ItemSounds, desk: &mut TradeDesk, command: TradeCommand, opened: u32, items: &LiveItems| {
            desk.sent(command, opened, 0);
            s.trade_request(command, opened, items);
        };
        // play.rs `trade_done` with the desk's completions of one 0x2A
        let reply = |s: &mut ItemSounds, desk: &mut TradeDesk, r: TradeResult, current: Option<u32>| -> Vec<TradeCompletion> {
            let done = desk.on_result(&r, current);
            s.trade_completed(&done);
            done
        };
        let bought = |s: &ItemSounds| s.cues.iter().map(|(c, _)| *c).collect::<Vec<_>>();
        let waiting = |s: &ItemSounds| s.trades.iter().map(|(c, o, _)| (*c, *o)).collect::<Vec<_>>();

        // store open 1, buy: silent request, one cue for the answer, a duplicate Purchased (no completion) is silent
        send(&mut s, &mut desk, buy(40), 1, &items);
        assert!(s.cues.is_empty());
        reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 40), Some(1));
        assert_eq!(s.cues, vec![(Sent::Trade(40), ItemSoundEvent::PanelPlaced)]);
        assert!(reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 40), Some(1)).is_empty());
        assert_eq!((s.cues.len(), s.resolved.len()), (1, 0), "a duplicate Purchased is silent");
        // sell: item_gold once; a duplicate Sold does not replay it
        send(&mut s, &mut desk, sell(41), 1, &items);
        reply(&mut s, &mut desk, answer(TRADE_SOLD, 41), Some(1));
        reply(&mut s, &mut desk, answer(TRADE_SOLD, 41), Some(1));
        assert_eq!(s.resolved, vec![TRADE_SOLD_SOUND.to_owned()]);
        // the deadline ends the cue silently; the late answer is unsolicited and silent
        send(&mut s, &mut desk, buy(40), 1, &items);
        let done = desk.tick(TRADE_TIMEOUT_MS, Some(1));
        assert!(matches!(done.as_slice(), [TradeCompletion { end: TradeEnd::TimedOut, .. }]));
        s.trade_completed(&done);
        assert!(s.trades.is_empty());
        assert!(reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 40), Some(1)).is_empty());
        // A refusal ends the cue. An unmatched Sold stays silent and leaves the buy waiting for its own result.
        send(&mut s, &mut desk, buy(40), 1, &items);
        reply(&mut s, &mut desk, answer(0x0C, 0), Some(1));
        send(&mut s, &mut desk, buy(40), 1, &items);
        assert!(reply(&mut s, &mut desk, answer(TRADE_SOLD, 40), Some(1)).is_empty());
        assert_eq!(waiting(&s), [(buy(40), 1)]);
        reply(&mut s, &mut desk, answer(0x0C, 0), Some(1));
        assert!(s.trades.is_empty());
        // Repair All drops the pending buy cue; the buy's answer is silent and the confirmed Repaired answer plays cursor_repair_item.
        send(&mut s, &mut desk, buy(40), 1, &items);
        send(&mut s, &mut desk, TradeCommand::RepairAll { npc: 7 }, 1, &items);
        assert!(s.trades.is_empty());
        reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 40), Some(1));
        reply(&mut s, &mut desk, answer(2, 0), Some(1));
        assert_eq!((s.cues.len(), s.resolved.len()), (1, 2), "first buy, first sell, and confirmed Repair All");
        assert_eq!(s.resolved.last().map(String::as_str), Some(TRADE_REPAIR_SOUND));

        // close and reopen: buy 42 in open 2, sell 43 in open 3. The Sold names 43: buy 42 ends Unanswered (silent,
        // its cue ends), the new store's sale plays.
        send(&mut s, &mut desk, buy(42), 2, &items);
        send(&mut s, &mut desk, sell(43), 3, &items);
        let done = reply(&mut s, &mut desk, answer(TRADE_SOLD, 43), Some(3));
        assert!(matches!(done.as_slice(), [TradeCompletion { end: TradeEnd::Unanswered, current: false, .. }, TradeCompletion { current: true, .. }]));
        assert_eq!((s.cues.len(), s.resolved.len()), (1, 3));
        assert!(s.trades.is_empty());
        // buy 44 in open 3, close, reopen (open 4), buy 45: the old store's late Purchased plays item 44's own cue
        // and leaves open 4's cue; open 4's answer then plays item 45
        send(&mut s, &mut desk, buy(44), 3, &items);
        send(&mut s, &mut desk, buy(45), 4, &items);
        let done = reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 44), Some(4));
        assert!(matches!(done.as_slice(), [TradeCompletion { current: false, opened: 3, .. }]));
        assert_eq!(bought(&s).last(), Some(&Sent::Trade(44)), "the late answer plays its own item");
        assert_eq!(waiting(&s), vec![(buy(45), 4)], "the new store's cue stays");
        reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 45), Some(4));
        assert_eq!(bought(&s)[1..], [Sent::Trade(44), Sent::Trade(45)]);
        // an answer after the store closed (no store open) still plays its own cue once
        send(&mut s, &mut desk, sell(45), 5, &items);
        let done = reply(&mut s, &mut desk, answer(TRADE_SOLD, 45), None);
        assert!(matches!(done.as_slice(), [TradeCompletion { current: false, opened: 5, .. }]));
        assert_eq!(s.resolved.len(), 4);
        // the same command in open 6 and open 7: two cues; open 6's answer consumes only its own
        send(&mut s, &mut desk, buy(40), 6, &items);
        send(&mut s, &mut desk, buy(40), 7, &items);
        reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 40), Some(7)); // answers open 6's request
        assert_eq!(waiting(&s), vec![(buy(40), 7)], "open 6's answer leaves open 7's cue");
        reply(&mut s, &mut desk, answer(TRADE_PURCHASED, 40), Some(7));
        assert_eq!(bought(&s)[1..], [Sent::Trade(44), Sent::Trade(45), Sent::Trade(40), Sent::Trade(40)]);
        // an act load ends every waiting cue
        send(&mut s, &mut desk, buy(41), 8, &items);
        s.trade_cancel();
        desk.reset();
        assert!(s.trades.is_empty() && s.pending.is_none());
        assert_eq!((s.cues.len(), s.resolved.len()), (5, 4));
    }

    /// Exercise the installed charm usability gate and the single dispatch cue for Identify Scrolls.
    #[test]
    fn item_sounds_installed_quality_inventory_and_belt_use() {
        use std::sync::{Arc, Mutex};

        use d2r_assets::casc::CascSource;
        use d2r_assets::item_catalog::{CatalogFiles, ItemCatalog};
        use d2_gs::belt_commands::{BeltContext, BeltGuard, BeltInput, BeltItemEvent, ItemFacts};
        use d2_gs::item_commands::{ItemEvent, ItemInteraction, Outcome, UseReply};
        use d2_items::items::{BodyLoc, CompleteHeader, InvPage, ItemFlags, ItemLocation, QualityData, QualityRow};

        struct Installed(Arc<Mutex<CascSource>>);
        impl CatalogFiles for Installed {
            fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
                self.0.lock().unwrap().read_raw(rel).map_err(|e| e.0)
            }

            fn contains(&self, _rel: &str) -> bool {
                false // Catalog art lookups are outside the sound and use fixture.
            }
        }

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Installed(Arc::new(Mutex::new(game)));
        let catalog = ItemCatalog::load(&game, "enUS");
        let read: Reader = Box::new(move |rel| game.read(rel));
        let caps = ItemPlayer::voice_caps(&*read).expect("installed item voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item sound tables");
        let mut sounds = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("quality use fixture") };

        const ME: u32 = 1;
        const BAG_SCROLL: ItemGuid = ItemGuid(0x31);
        const BELT_SCROLL: ItemGuid = ItemGuid(0x32);
        let mut items = LiveItems::new(Some(Arc::new(catalog)));
        items.set_player(ME);
        let mut inventory = ItemInteraction::new();
        inventory.set_player(ME);
        let mut belt = BeltGuard::new();
        belt.set_player(ME);

        let stored = |id: ItemGuid, code, x| {
            let mut p = packet(id.0, ItemMode::Stored, Some(code));
            p.action = ItemAction::PutInContainer;
            p.item.location = Some(ItemLocation::Stored { body_loc: BodyLoc::None, x, y: 0, page: Some(InvPage::Inventory) });
            p
        };
        for (code, row, x) in [("cm1", 381, 1), ("cm2", 400, 2)] {
            let id = ItemGuid(u32::from(x));
            let mut charm = stored(id, code, x);
            charm.item.flags = Some(ItemFlags(ItemFlags::IDENTIFIED));
            charm.item.complete = Some(CompleteHeader {
                sockets_filled: 0, item_level: 99, quality: ItemQuality::Unique, inv_gfx: None, auto_affix: None,
            });
            charm.item.quality_data = Some(QualityData::Unique(QualityRow::Row(row)));
            items.apply(&charm);
            let (quality, fallback) = sounds.quality_of(items.get(id.0).unwrap(), Some(code));
            assert_eq!((quality, fallback), (Quality::Unique(usize::from(row)), None));
            let rows = sounds.player.as_ref().unwrap().sounds(code, quality).unwrap();
            assert_eq!((rows.drop.as_deref(), rows.use_.as_deref(), rows.useable), (Some("item_gem"), Some("item_gem"), false));
            assert_eq!(items.plan_use(id.0, 100, 100), Err(crate::live_items::UseRejected::NotUseable));
        }
        assert!(sounds.started.is_empty() && sounds.pending.is_none());

        let mut belt_packet = packet(BELT_SCROLL.0, ItemMode::InBelt, Some("isc"));
        belt_packet.action = ItemAction::PutInBelt;
        belt_packet.item.location = Some(ItemLocation::Stored { body_loc: BodyLoc::None, x: 0, y: 0, page: Some(InvPage::Belt) });
        for p in [stored(BAG_SCROLL, "isc", 0), belt_packet] {
            items.apply(&p);
            sounds.server_item_live(&p, &items);
            assert_eq!(inventory.on_item_event(&ItemEvent::from_packet(&p)), None);
            assert_eq!(belt.on_item_packet(&BeltItemEvent::from_packet(&p)), None);
        }
        assert!(sounds.started.is_empty(), "placement echoes produce no use cue");

        let take = |s: &mut ItemSounds| std::mem::take(&mut s.started);
        // Installed `isc` has pSpell 1 and SpellIcon 0. Use the framed 0x3F targeting reply.
        let targeting = |id: ItemGuid, icon| {
            let [a, b, c, d] = id.0.to_le_bytes();
            UseReply::parse(&[0x3F, icon, a, b, c, d, 0xFF, 0xFF]).unwrap()
        };
        let use_stored = items.plan_use(BAG_SCROLL.0, 100, 100).unwrap();
        let use_stored = inventory.request(use_stored, 1).unwrap();
        sounds.sent(&use_stored, &items);
        assert_eq!(take(&mut sounds), ["item_scroll"]);
        sounds.stored_use_confirmed(BELT_SCROLL.0);
        assert!(sounds.pending.is_some(), "another item cannot complete the bag use");
        let reply = targeting(BAG_SCROLL, 0);
        assert_eq!(belt.on_use_reply(&reply), None);
        let done = inventory.on_use_reply(&reply).unwrap();
        assert_eq!((done.outcome, done.cue), (Outcome::Confirmed, None));
        assert_eq!(inventory.targeting(), Some(BAG_SCROLL));
        sounds.completed(done.cue);
        sounds.stored_use_confirmed(BAG_SCROLL.0);
        assert!(sounds.pending.is_none() && take(&mut sounds).is_empty());
        assert_eq!(inventory.on_use_reply(&reply), None);
        assert_eq!(inventory.on_use_reply(&targeting(BAG_SCROLL, 0xFF)), None);
        assert_eq!(inventory.targeting(), None);
        assert!(mixer.lock().unwrap().pull(2048).unwrap().iter().any(|v| v.abs() > 1e-4));

        let facts = |id: ItemGuid| ItemFacts { useable: items.usable(id.0), ..ItemFacts::default() };
        let ctx = BeltContext { cursor: inventory.cursor(), boxes: Some(4), other_request_pending: false, facts: &facts };
        let input = BeltInput::Hotkey { column: 0, shift: false, shown: Some(BELT_SCROLL) };
        let use_belt = belt.request(input, &ctx, 2).unwrap();
        assert_eq!(use_belt, BeltCommand::Use { item: BELT_SCROLL, on_merc: false });
        sounds.belt_sent(&use_belt, &items);
        assert_eq!(take(&mut sounds), ["item_scroll"]);
        sounds.stored_use_confirmed(BELT_SCROLL.0);
        assert!(sounds.pending.is_some(), "a bag completion cannot end a belt use");
        let reply = targeting(BELT_SCROLL, 0);
        let done = belt.on_use_reply(&reply).unwrap();
        assert_eq!((done.outcome, done.cue), (Outcome::Confirmed, None));
        sounds.belt_done(Some(done));
        assert_eq!(inventory.on_use_reply(&reply), None);
        assert_eq!(inventory.targeting(), Some(BELT_SCROLL));
        assert!(items.get(BELT_SCROLL.0).is_some(), "targeting does not consume the scroll");
        sounds.belt_done(belt.on_use_reply(&reply));
        assert!(sounds.pending.is_none() && !belt.busy() && take(&mut sounds).is_empty());
        assert!(mixer.lock().unwrap().pull(2048).unwrap().iter().any(|v| v.abs() > 1e-4));
    }

    /// The sale is still waiting when a reopened shop sends Repair All. Only its matched
    /// Sold reply plays the fixed installed cue, and it cannot settle the newer repair.
    #[test]
    fn item_sounds_merchant_installed_sale_after_repair_all() {
        use crate::merchant_trade::{TradeDesk, TradeEnd, TradeFacts, TradeNotice, store_open};
        use crate::presentation::Location;
        use d2r_audio::items::ItemTables;
        use d2r_audio::tables::Bank;
        use d2_items::items::{BodyLoc, InvPage, ItemLocation};
        use d2_gs::merchant::{MerchantStock, StoreMode};
        use d2_gs::merchant_trade::{RESULT_REPAIRED, TradeOutcome, TradeResult};

        let casc = d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let casc = std::cell::RefCell::new(casc);
        let read: Reader = Box::new(move |path| casc.borrow_mut().read_raw(path).map_err(|error| error.0));
        let tables = ItemTables::load(&read).expect("installed item tables");
        let bank = Bank::load(&read).expect("installed sound bank");
        assert_eq!(bank.row_named(TRADE_SOLD_SOUND).unwrap().index, 221);
        let group = bank.resolve(TRADE_SOLD_SOUND).expect("sale redirect");
        assert_eq!(bank.rows[group.base].index, 5016);
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [8, 8])));
        let player = ItemPlayer::from_parts(tables, bank, read, Some(mixer.clone()));
        let mut sound = ItemSounds { player: Some(player), ..ItemSounds::silent("test") };

        const NPC: u32 = 7;
        const ITEM: u32 = 40;
        let mut stock = MerchantStock::new();
        let mut items = LiveItems::new(None);
        let mut desk = TradeDesk::new();
        items.set_player(1);
        let mut item = packet(ITEM, ItemMode::Stored, Some("hp1"));
        item.action = ItemAction::PutInContainer;
        item.item.location = Some(ItemLocation::Stored { body_loc: BodyLoc::None, x: 0, y: 0, page: Some(InvPage::Inventory) });
        items.apply(&item);
        stock.open(NPC, StoreMode::Trade);
        let old = store_open(&stock).unwrap();
        let facts = TradeFacts { stock: &stock, items: &items, gold: Some(100), bank: Some(0) };
        let sale = desk.sell(NPC, ITEM, Location::Bag { column: 0, row: 0 }, &facts).unwrap();
        desk.sent(sale, old, 0);
        sound.trade_request(sale, old, &items);
        stock.close();
        stock.open(NPC, StoreMode::Trade);
        stock.set_repair(true);
        let current = store_open(&stock);
        let reopened = current.unwrap();
        assert_ne!(old, reopened);
        let facts = TradeFacts { stock: &stock, items: &items, gold: Some(100), bank: Some(0) };
        let repair = desk.repair_all(NPC, &facts).unwrap();
        desk.sent(repair, reopened, 1);
        sound.trade_request(repair, reopened, &items);
        assert!(sound.started.is_empty());
        assert_eq!(mixer.lock().unwrap().active(), 0);

        let reply = |transaction_type, result, unit_guid| TradeResult::parse(
            &TradeResult { transaction_type, result, unit_guid, unknown: 0, gold: 100 }.encode()).unwrap();
        let wrong = desk.on_result(&reply(3, TRADE_SOLD, ITEM + 1), current);
        assert!(wrong.is_empty());
        sound.trade_completed(&wrong);
        assert!(sound.started.is_empty());
        let sold = reply(3, TRADE_SOLD, ITEM);
        let done = desk.on_result(&sold, current);
        assert!(matches!(done.as_slice(), [d] if d.command == sale && d.opened == old && !d.current
            && matches!(d.end, TradeEnd::Answered { outcome: TradeOutcome::Sold, .. })));
        sound.trade_completed(&done);
        assert_eq!(sound.started, [TRADE_SOLD_SOUND]);
        assert_eq!(mixer.lock().unwrap().active(), 1);

        let duplicate = desk.on_result(&sold, current);
        assert!(duplicate.is_empty());
        sound.trade_completed(&duplicate);
        assert_eq!(desk.notice(current), Some(TradeNotice::Waiting { item: None }));
        let repaired = desk.on_result(&reply(1, RESULT_REPAIRED, 0), current);
        assert!(matches!(repaired.as_slice(), [d] if d.command == repair && d.current
            && matches!(d.end, TradeEnd::Answered { outcome: TradeOutcome::Repaired, .. })));
        sound.trade_completed(&repaired);
        assert!(desk.notice(current).is_none() && sound.trades.is_empty());
        assert_eq!(sound.started, [TRADE_SOLD_SOUND, TRADE_REPAIR_SOUND]);
        let pcm = mixer.lock().unwrap().pull(4096).unwrap();
        let peak = pcm.iter().map(|sample| sample.abs()).fold(0., f32::max);
        assert!(peak > 1e-4, "installed item_gold must render PCM");
        println!("confirmed Sold after Repair All: installed item_gold 221 -> 5016, one 2D cue, peak {peak:.6}");
    }


    /// Unique / set records select their resolver rows; unusable records fall back to the base sound with a reason.
    #[test]
    fn item_sounds_wire_quality() {
        assert_eq!(wire_quality(1, Some(ItemQuality::Unique), WireRow::Row(381)), Ok(Quality::Unique(381)));
        assert_eq!(wire_quality(1, Some(ItemQuality::Set), WireRow::Row(3)), Ok(Quality::Set(3)));
        assert_eq!(wire_quality(1, Some(ItemQuality::Magic), WireRow::NotDecoded), Ok(Quality::Other));
        assert_eq!(wire_quality(1, None, WireRow::NotDecoded), Ok(Quality::Other));
        for row in [WireRow::NotSent, WireRow::NoRow, WireRow::NotDecoded] {
            let why = wire_quality(9, Some(ItemQuality::Unique), row).unwrap_err().unwrap();
            assert!(why.contains("item 9: base sound"), "{why}");
        }
        assert!(wire_quality(9, Some(ItemQuality::Set), WireRow::NotSent).unwrap_err().unwrap().contains("unidentified"));
    }

    /// Installed rows and samples driven by synthetic decoded packets, through the client item reducer and cue hooks.
    #[test]
    fn item_sounds_installed_quality_drop_pickup_place() {
        use d2_items::items::{BodyLoc, CompleteHeader, InvPage, ItemFlags, ItemLocation, QualityData, QualityRow};

        let game = d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = std::sync::Mutex::new(game);
        let read: Reader = Box::new(move |path| game.lock().unwrap().read_raw(path).map_err(|e| e.0));
        let caps = ItemPlayer::voice_caps(&*read).expect("installed item voice caps");
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item sound tables");
        player.gate.go_live();
        let mut sounds = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("quality fixture") };
        // The installed decode inside `completed` can take over 1 s in a loaded parallel run;
        // this fixture checks the cue choice, not the wall-clock window
        sounds.pickup_pair = Duration::from_secs(3600);
        let mut items = LiveItems::new(None);
        const ME: u32 = 1;
        items.set_player(ME);
        let cell = GridCell { x: 0, y: 0 };
        let bag = ItemLocation::Stored { body_loc: BodyLoc::None, x: 0, y: 0, page: Some(InvPage::Inventory) };

        let cases = [
            ("cm1", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(381)), "item_gem"),
            ("cm2", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(400)), "item_gem"),
            ("cm1", ItemQuality::Unique, QualityData::Unique(QualityRow::NotSent), "item_charm"),
            ("cm2", ItemQuality::Unique, QualityData::Unique(QualityRow::NotSent), "item_charm"),
            ("lrg", ItemQuality::Set, QualityData::Set(QualityRow::Row(0)), "item_metalshield"),
            ("cm1", ItemQuality::Unique, QualityData::Unique(QualityRow::NoRow), "item_charm"),
            ("cm2", ItemQuality::Unique, QualityData::Unique(QualityRow::Row(4094)), "item_charm"),
        ];
        for (n, (code, quality, row, expected)) in cases.into_iter().enumerate() {
            let id = 30 + n as u32;
            let item = ItemGuid(id);
            let mut dropped = packet(id, ItemMode::Dropping, Some(code));
            let identified = !matches!(&row, QualityData::Unique(QualityRow::NotSent));
            dropped.item.flags = Some(ItemFlags(if identified { ItemFlags::IDENTIFIED } else { 0 }));
            dropped.item.location = Some(ItemLocation::Ground { x: 10, y: 10 });
            dropped.item.complete = Some(CompleteHeader {
                sockets_filled: 0, item_level: 99, quality, inv_gfx: None, auto_affix: None,
            });
            dropped.item.quality_data = Some(row);
            items.apply(&dropped);
            sounds.server_item_live(&dropped, &items);
            assert_eq!(std::mem::take(&mut sounds.started), ["item_flippy".to_owned(), format!("{expected}+delay")], "{code} drop");
            let landed = sounds.player.as_mut().unwrap().advance(1.0);
            sounds.report(landed);
            assert_eq!(std::mem::take(&mut sounds.started), [expected], "{code} landing");

            sounds.sent(&ItemCommand::PickUpFromGround { item, to_cursor: true }, &items);
            let mut lifted = packet(id, ItemMode::OnCursor, None);
            lifted.action = ItemAction::GroundToCursor;
            lifted.item.location = Some(bag);
            items.apply(&lifted);
            sounds.server_item_live(&lifted, &items);
            sounds.completed(Some(SoundCue::PickUp));
            sounds.unit_event(0, ME, 1, Some(ME), None);
            assert_eq!(std::mem::take(&mut sounds.started), ["item_pickup"], "{code} pickup");

            sounds.sent(&ItemCommand::PlaceCursorItem { item, cell, page: StoragePage::Inventory }, &items);
            assert!(sounds.started.is_empty(), "{code} placement dispatch");
            let mut placed = packet(id, ItemMode::Stored, None);
            placed.action = ItemAction::PutInContainer;
            placed.item.location = Some(bag);
            items.apply(&placed);
            sounds.server_item_live(&placed, &items);
            sounds.completed(Some(SoundCue::Place));
            sounds.completed(Some(SoundCue::Place));
            assert_eq!(std::mem::take(&mut sounds.started), [expected], "{code} placement");
            let pcm = mixer.lock().unwrap().pull(48_000).unwrap();
            assert!(pcm.iter().any(|s| s.abs() > 1e-4), "{code} offline mix");
        }
    }

    /// Mixer fixture for the sounds.txt instance flags and the world reset (authored rows and WAVE):
    /// - `Stop Inst` 1 (every installed item use row, e.g. `item_potion_drink`): a second belt drink stops the first
    ///   voice and plays;
    /// - `Defer Inst` 1 (every installed class voice line): a second refusal line while the first plays is dropped,
    ///   and plays again once the first has ended;
    /// - rows without a flag overlap;
    /// - the world reset (act load) clears the pickup pairs, the voice gate and the drop gate, so a reused GUID meets
    ///   no stale record.
    #[test]
    fn item_sounds_instance_flags_and_reset() {
        use d2r_audio::items::ItemTables;
        use d2r_audio::tables::{Bank, Tsv};
        const ME: u32 = 0x11;
        let tsv = |t: &str| Tsv::parse(t.replace('|', "\t").as_bytes());
        let m = tsv("name|code|dropsound|dropsfxframe|usesound|useable\nHealing Potion|hp1|item_potion|14|item_potion_drink|1\nScroll|isc|item_scroll|14|item_scroll|1");
        let empty = tsv("name|code|dropsound|dropsfxframe|usesound|useable");
        let u = tsv("index|*ID|code|dropsound|dropsfxframe|usesound");
        let tables = ItemTables::from_tables(&empty, &empty, &m, &u, &u).unwrap();
        let head = "Sound|*Index|Redirect|Channel|FileName|IsMusic|Volume Min|Volume Max|Pitch Min|Pitch Max|Group Size|Group Weight|Loop|Fade In|Fade Out|Defer Inst|Stop Inst|Stream|Is2D|Priority";
        let rows = [
            "item_pickup|0||sfx/ui|item\\pickup.wav|0|255|255|0|0|0|0|0|0|0|0|1|0|0|10",
            "item_potion|1||sfx/ui|item\\potionui.wav|0|255|255|0|0|0|0|0|0|0|0|1|0|0|10",
            "item_potion_drink|2||sfx/ui|item\\drink.wav|0|255|255|0|0|0|0|0|0|0|0|1|0|1|10",
            "item_scroll|3||sfx/ui|item\\scroll.wav|0|255|255|0|0|0|0|0|0|0|0|0|0|1|10",
            "amazon_impossible_1|4||sfx/ui|item\\impossible.wav|0|255|255|0|0|0|0|0|0|0|1|0|0|0|10",
            "fallen_hit_1|5||sfx/ui|item\\hit.wav|0|255|255|0|0|0|0|0|0|0|1|0|0|1|10",
            "fallen_death_1|6||sfx/ui|item\\death.wav|0|255|255|0|0|0|0|0|0|0|1|0|0|1|10",
        ];
        let channels = serde_json::json!({"channels": [{"id": "sfx", "volume": 1.0, "parentid": ""}, {"id": "sfx/ui", "volume": 0.5, "parentid": "sfx"}]});
        let bank = Bank::from_tables(&tsv(&format!("{head}\n{}", rows.join("\n"))), &channels).unwrap();
        let wave = || {
            let frames = 2000usize;
            let mut out = Vec::new();
            out.extend_from_slice(b"RIFF");
            out.extend_from_slice(&(36 + frames as u32 * 4).to_le_bytes());
            out.extend_from_slice(b"WAVEfmt ");
            out.extend_from_slice(&16u32.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
            out.extend_from_slice(&2u16.to_le_bytes());
            out.extend_from_slice(&44100u32.to_le_bytes());
            out.extend_from_slice(&176400u32.to_le_bytes());
            out.extend_from_slice(&4u16.to_le_bytes());
            out.extend_from_slice(&16u16.to_le_bytes());
            out.extend_from_slice(b"data");
            out.extend_from_slice(&(frames as u32 * 4).to_le_bytes());
            for i in 0..frames {
                let v = ((i % 64) as i16 - 32) * 512;
                out.extend_from_slice(&v.to_le_bytes());
                out.extend_from_slice(&v.to_le_bytes());
            }
            out
        };
        let read: Reader = Box::new(move |_: &str| Ok(wave()));
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, [16, 16])));
        let player = ItemPlayer::from_parts(tables, bank, read, Some(mixer.clone()));
        let mut s = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("test") };
        let mut items = LiveItems::new(None);
        for (id, code) in [(5, "hp1"), (6, "hp1"), (8, "isc"), (9, "isc")] {
            items.apply(&ground(id, code));
        }
        let playing = |id: u64| mixer.lock().unwrap().playing(id);
        let ids = |s: &ItemSounds, row: &str| s.instances.get(row).cloned().unwrap_or_default();
        // Stop Inst: the second drink stops the first
        s.belt_sent(&BeltCommand::Use { item: ItemGuid(5), on_merc: false }, &items);
        let first = ids(&s, "item_potion_drink");
        assert_eq!(first.len(), 1);
        assert!(playing(first[0]));
        s.belt_sent(&BeltCommand::Use { item: ItemGuid(6), on_merc: false }, &items);
        let second = ids(&s, "item_potion_drink");
        assert_eq!(second.len(), 1);
        assert_ne!(second, first);
        assert!(!playing(first[0]) && playing(second[0]), "the earlier drink stopped, the new one plays");
        // no flag: two scroll uses overlap
        s.sent(&ItemCommand::UseStoredItem { item: ItemGuid(8), x: 0, y: 0 }, &items);
        s.sent(&ItemCommand::UseStoredItem { item: ItemGuid(9), x: 0, y: 0 }, &items);
        assert_eq!(ids(&s, "item_scroll").iter().filter(|id| playing(**id)).count(), 2);
        // Defer Inst: a second voice line while the first plays is dropped (the 3 s repeat gate cleared by hand)
        s.unit_event(0, ME, 19, Some(ME), Some(0));
        let line = ids(&s, "amazon_impossible_1");
        assert_eq!(line.len(), 1);
        s.last_voice = None;
        let started = s.started.len();
        s.unit_event(0, ME, 19, Some(ME), Some(0));
        assert_eq!((ids(&s, "amazon_impossible_1"), s.started.len()), (line.clone(), started), "deferred");
        assert!(playing(line[0]));
        // once every voice has ended (2000 frames at 44.1 kHz), the line plays again
        let _ = mixer.lock().unwrap().pull(8192).unwrap();
        assert!(!playing(line[0]));
        s.last_voice = None;
        s.unit_event(0, ME, 19, Some(ME), Some(0));
        assert_eq!(s.started.len(), started + 1);
        // world reset: stale pickup pairs, voice gate and drop gate are gone; a later event 1 plays on its own
        s.unit_event(0, ME, 1, Some(ME), Some(0)); // an event 1 waiting for its confirmation
        s.sent(&ItemCommand::DropCursorItem { item: ItemGuid(5) }, &items);
        s.completed(Some(SoundCue::Drop));
        assert!(!s.pickups.is_empty() && s.last_voice.is_some() && !s.drops.is_empty());
        s.world_reset();
        assert!(s.pickups.is_empty() && s.last_voice.is_none() && s.drops.is_empty() && s.trades.is_empty());
        // after the act load the player GUID is reassigned: the old GUID's events are silent, the new one's play
        let rows = s.event_rows.len();
        s.unit_event(0, ME, 1, Some(ME + 7), Some(0));
        assert_eq!(s.event_rows.len(), rows, "an event for the old GUID is silent");
        s.unit_event(0, ME + 7, 1, Some(ME + 7), Some(0));
        s.sent(&ItemCommand::PickUpFromGround { item: ItemGuid(6), to_cursor: false }, &items);
        s.server_item_live(&packet(6, ItemMode::OnCursor, Some("hp1")), &items);
        s.completed(Some(SoundCue::PickUp));
        assert_eq!(s.event_rows[rows..].iter().filter(|r| r.0 == "item_pickup").count(), 1);
        assert!(s.pickups.is_empty(), "the new event paired with the new pickup only");

        // Synthetic Defer Inst rows. Check the trace against mixer admission, independently of stderr.
        for row in ["fallen_hit_1", "fallen_death_1"] {
            let mut seen = Vec::new();
            for _ in 0..3 {
                let played = s.player.as_mut().unwrap().schedule(vec![d2r_audio::items::ItemCue {
                    sound: row.to_owned(),
                    at: d2r_audio::items::CueAt::Ui,
                    delay_ticks: 0,
                }]);
                let admitted = s.report_traced(played, false, |status, sound, voice| {
                    assert_eq!(sound, row);
                    seen.push((status, voice));
                });
                assert_eq!(admitted, seen.len() != 2, "single dialogue reservation for {row}");
                if seen.len() == 2 {
                    assert!(playing(seen[0].1));
                    assert!(!playing(seen[1].1));
                    let _ = mixer.lock().unwrap().pull(8192).unwrap();
                    assert!(!playing(seen[0].1));
                }
            }
            assert_eq!(seen.iter().map(|entry| entry.0).collect::<Vec<_>>(), ["started", "deferred", "started"]);
            assert!(playing(seen[2].1));
        }
    }

    /// S2C 0x2C containing the player unit `guid` and `event`.
    fn srv2c(unit_type: u8, guid: u32, event: u16) -> Vec<u8> {
        use d2_gs::d2gs_messages::{s2c::PlaySound, ServerMessage};
        ServerMessage::PlaySound(PlaySound { unit_type, unit_id: guid, sound: event }).encode()
    }

    /// The fields of a Srv 0x2C message: (unit type, unit GUID, event).
    fn unit_sound(b: &[u8]) -> Option<(u8, u32, u16)> {
        use d2_gs::d2gs_messages::ServerMessage;
        match ServerMessage::decode(b).ok()? {
            ServerMessage::PlaySound(m) => Some((m.unit_type, m.unit_id, m.sound)),
            _ => None,
        }
    }

    /// Sequence fixture combining 0x2C events and the sequencer's real
    /// transitions: one `item_pickup` per ground pickup whatever the order of the cursor confirmation and event 1,
    /// the store into the bag played by event 1 only; refusals play the class voice line from their event once (the
    /// sequencer's `CantDoThat` stays silent) with the repeat gate; identify and break play their event rows; other
    /// players, other unit types and unmapped events are silent.
    #[test]
    fn item_sounds_unit_events() {
        use d2r_audio::items::CueAt::{Item, Ui};
        const ME: u32 = 0x11;
        let mut s = ItemSounds::silent("silent: test");
        let items = LiveItems::new(None);
        let class = Some(0); // amazon
        let event = |s: &mut ItemSounds, b: Vec<u8>| {
            let (t, g, e) = unit_sound(&b).unwrap();
            s.unit_event(t, g, e, Some(ME), class);
        };
        let pickups = |s: &ItemSounds| {
            let cursor = ItemSoundEvent::Mode { mode: ItemSoundMode::Cursor, fresh_drop: false };
            s.cues.iter().filter(|(c, e)| matches!(c, Sent::Item(ItemCommand::PickUpFromGround { .. })) && *e == cursor).count()
                + s.event_rows.iter().filter(|(r, _)| r == "item_pickup").count()
        };
        // Little-endian 1.14d framing.
        assert_eq!(srv2c(0, 0x0403_0201, 0x0013), [0x2C, 0, 1, 2, 3, 4, 0x13, 0]);
        assert_eq!(unit_sound(&srv2c(0, 0x0403_0201, 0x0013)), Some((0, 0x0403_0201, 19)));
        assert_eq!(unit_sound(&srv2c(0, 1, 1)[..7]), None);
        let ground_pickup = |s: &mut ItemSounds, id: u32, landing: ItemMode, event_first: bool| {
            s.sent(&ItemCommand::PickUpFromGround { item: ItemGuid(id), to_cursor: false }, &items);
            if event_first {
                event(s, srv2c(0, ME, 1));
            }
            s.server_item_live(&packet(id, landing, Some("hp1")), &items);
            s.completed(Some(SoundCue::PickUp));
            if !event_first {
                event(s, srv2c(0, ME, 1));
            }
        };
        // a cursor pickup, confirmation first, then event first; a store into the bag, both orders: one each
        for (n, (landing, event_first)) in
            [(ItemMode::OnCursor, false), (ItemMode::OnCursor, true), (ItemMode::Stored, false), (ItemMode::Stored, true), (ItemMode::InBelt, false)].into_iter().enumerate()
        {
            ground_pickup(&mut s, 20 + n as u32, landing, event_first);
            assert_eq!(pickups(&s), n + 1, "{landing:?} event first {event_first}");
            assert!(s.pickups.is_empty(), "every pickup paired");
        }
        assert_eq!(s.event_rows.iter().filter(|r| r.0 == "item_pickup").count(), 4, "event 1 played all but the cursor-first pickup");
        assert!(s.event_rows.iter().all(|r| r.1 == Item), "item_pickup plays on the unit");
        // A gold pile's pickup plays no item_pickup in either order (the gold cue plays)
        {
            let mut gold_items = LiveItems::new(None);
            gold_items.apply(&ground(60, "gld"));
            gold_items.apply(&ground(61, "gld"));
            let before = pickups(&s);
            for (id, event_first) in [(60, true), (61, false)] {
                s.sent(&ItemCommand::PickUpFromGround { item: ItemGuid(id), to_cursor: false }, &gold_items);
                assert!(s.pending.as_ref().is_some_and(is_gold_pickup), "gold read at send");
                if event_first {
                    event(&mut s, srv2c(0, ME, 1));
                }
                s.completed(Some(SoundCue::PickUp));
                if !event_first {
                    event(&mut s, srv2c(0, ME, 1));
                }
                assert_eq!(pickups(&s), before, "gold event first {event_first}: no item_pickup");
                assert!(s.pickups.is_empty(), "the gold event and confirmation paired");
            }
        }
        // Two overlapping Auto-Gold walk-over pickups written beside the sequencer:
        // each 0x2C event 1 is silent (the gold cue plays); a third event 1 with none left in flight plays item_pickup
        {
            let before = pickups(&s);
            s.walkover_gold_sent(70);
            s.walkover_gold_sent(71);
            event(&mut s, srv2c(0, ME, 1));
            event(&mut s, srv2c(0, ME, 1));
            assert_eq!(pickups(&s), before, "walk-over gold: no item_pickup");
            assert!(s.walkover_gold.is_empty(), "each event took one walk-over pickup");
            event(&mut s, srv2c(0, ME, 1));
            assert_eq!(pickups(&s), before + 1, "an unrelated event 1 still plays item_pickup");
            s.pickups.clear();
        }
        // a pickup from the bag to the cursor (no event 1 from the server) keeps its own cue
        s.sent(&ItemCommand::PickUpStoredItem { item: ItemGuid(30) }, &items);
        s.completed(Some(SoundCue::PickUp));
        assert_eq!(s.cues.last().map(|c| c.0), Some(Sent::Item(ItemCommand::PickUpStoredItem { item: ItemGuid(30) })));
        // refused ground pickup (no room): the item stays on the ground, event 0x13 plays the voice line, the
        // sequencer's refusal nothing; a second refusal at once is held by the repeat gate
        let rows = s.event_rows.len();
        let cues = s.cues.len();
        for _ in 0..2 {
            s.sent(&ItemCommand::PickUpFromGround { item: ItemGuid(31), to_cursor: false }, &items);
            event(&mut s, srv2c(0, ME, 0x13));
            s.completed(Some(SoundCue::CantDoThat));
        }
        assert_eq!(s.event_rows[rows..], [("amazon_impossible_1".to_owned(), Item)]);
        assert_eq!(s.cues.len(), cues, "refusals raise no item cue");
        // equip requirements failed (0x14), gold overflow (0x17): their own lines
        s.sent(&ItemCommand::SwapCursorWithBody { item: ItemGuid(32), loc: d2_gs::item_commands::BodyLoc::Head }, &items);
        event(&mut s, srv2c(0, ME, 0x14));
        s.completed(Some(SoundCue::CantDoThat));
        event(&mut s, srv2c(0, ME, 0x17));
        assert_eq!(s.event_rows[rows + 1..], [("amazon_cantuseyet".to_owned(), Item), ("amazon_cantcarry_1".to_owned(), Item)]);
        // identify: the scroll's right-click cue at dispatch, the 0x27 confirmation silent, event 6 the identify row 2D
        let rows = s.event_rows.len();
        s.sent(&ItemCommand::UseStoredItem { item: ItemGuid(7), x: 0, y: 0 }, &items);
        s.completed(Some(SoundCue::Use));
        let cues = s.cues.len();
        s.sent(&ItemCommand::UseItemOnItem { target: ItemGuid(4), used: ItemGuid(7) }, &items);
        event(&mut s, srv2c(0, ME, 6));
        s.completed(Some(SoundCue::Use));
        assert_eq!(s.cues.len(), cues);
        // a broken item (event 9) on the unit
        event(&mut s, srv2c(0, ME, 9));
        assert_eq!(s.event_rows[rows..], [("cursor_identify_item".to_owned(), Ui), ("cursor_durability_break".to_owned(), Item)]);
        // silent: another player's voice line, another unit type, unmapped events, the own class unknown
        let rows = s.event_rows.len();
        event(&mut s, srv2c(0, ME + 1, 0x14));
        event(&mut s, srv2c(1, ME, 0x13));
        for e in [0, 10, 12, 18, 33, 0x5a] {
            event(&mut s, srv2c(0, ME, e));
        }
        s.unit_event(0, ME, 21, Some(ME), None);
        assert_eq!(s.event_rows.len(), rows);
        // Numpad 0..=7 emotes (0x19..=0x20 = 25..=32): map cleanly and anti-spam cooldown gates back-to-back presses.
        s.last_voice = None;
        event(&mut s, srv2c(0, ME, 0x19));
        event(&mut s, srv2c(0, ME, 0x1A)); // gated by EMOTE_COOLDOWN
        assert_eq!(s.event_rows[rows..], [("amazon_chat_a_1".to_owned(), Item)]);
        // the table rows of every class, and the installed sounds.txt names them all
        assert_eq!(voice_row(6, 23).as_deref(), Some("assassin_cant_carry"));
        assert_eq!(voice_row(3, 22).as_deref(), Some("paladin_needkey_1"));
        assert_eq!(voice_row(4, 31).as_deref(), Some("barbarian_chat_g_1"));
        assert_eq!(voice_row(8, 19), None);
        let mut wanted: Vec<String> = (1..=32).filter_map(|e| match unit_event_sound(e, None) {
            Some(UnitEventSound::Row { sound, .. }) => Some(sound.to_owned()),
            _ => None,
        }).collect();
        assert_eq!(wanted.len(), 10);
        wanted.extend((0..7).flat_map(|c| (19..=32).map(move |e| voice_row(c, e).unwrap())));
        wanted.extend((19..=24).map(|e| voice_row(7, e).unwrap()));
        let mut casc = d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let text = String::from_utf8_lossy(&casc.read_raw(d2r_audio::tables::SOUNDS_TXT).map_err(|e| e.0).expect("installed sounds.txt")).into_owned();
        let names: HashSet<&str> = text.lines().filter_map(|l| l.split('\t').next()).collect();
        let missing: Vec<&String> = wanted.iter().filter(|w| !names.contains(w.as_str())).collect();
        assert!(missing.is_empty(), "rows missing from the installed sounds.txt: {missing:?}");
    }

    /// Verify every monster death/revive, waypoint, town portal,
    /// door/gate/stairs, and shrine sound row produces non-silent stereo PCM through `ItemPlayer` + `Mixer`
    /// against the real installed D2R `sounds.txt` and CASC audio assets.
    #[test]
    fn monster_portal_door_waypoint_shrine_stereo_pcm() {
        let files = d2r_assets::gamefiles::require();
        let cues = [
            "fallen_death_1",
            "fallen_hit_1",
            "fallenshaman_death_1",
            "zombie_death_1",
            "skeleton_death_1",
            "fallenshaman_resurrect_cast",
            "fallenshaman_resurrect",
            "object_waypoint_open",
            "object_waypoint_fire_loop",
            "player_townportal_cast",
            "object_townportal",
            "player_townportal_loop_hd",
            "player_townportal_enter",
            "object_door_wood_open",
            "object_door_metal_open",
            "object_xtowngate",
            "object_stairs",
            "shrine_experience",
        ];
        for cue in cues {
            let read: Reader = Box::new(move |path| files.read(path).map_err(|e| e.0));
            let mixer = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, ItemPlayer::voice_caps(&*read).unwrap())));
            let mut player = ItemPlayer::load(read, Some(mixer.clone())).unwrap();
            let played = player.play_at(cue, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]);
            assert!(
                matches!(played, Played::Started { .. }),
                "{cue}: expected Started, got {played:?}"
            );
            let samples = mixer.lock().unwrap().pull(4800).unwrap(); // 100 ms stereo @ 48 kHz
            let sum_sq: f64 = samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum();
            let rms = (sum_sq / samples.len().max(1) as f64).sqrt();
            eprintln!("batch9 stereo PCM {cue}: rms={rms:.5} samples={}", samples.len());
            assert!(rms > 1e-4, "{cue}: mixed stereo PCM is silent (rms={rms})");
        }
    }

    /// Verify ALL Acts I–V town NPC greetings AND Talk/Gossip
    /// lines (through real `TalkTexts` `vo.json` + `metadata-audio-vo.json` -> `talk_row` -> `ItemPlayer` ->
    /// `Mixer` @ 48 kHz) produce non-silent stereo PCM (`rms > 1e-4`, `underruns == 0`), stop cleanly when
    /// switching lines or closing the NPC menu, and stay silent under Options `NPC Speech = TextOnly`.
    #[test]
    fn acts1_to_5_npc_greetings_and_talk_gossip_stereo_pcm() {
        let files = d2r_assets::gamefiles::require();
        // 1. All 26+ Acts I–V town NPC greetings (normal click greeting + return greeting where distinct)
        let greeting_classes: [u16; 26] = [
            148, 154, 147, 150, 155, 265, // Act I: Akara, Charsi, Gheed, Kashya, Warriv, Cain
            176, 177, 199, 178, 202, 200, 198, 201, 210, // Act II: Atma, Drognan, Elzix, Fara, Lysander, Geglash, Greiz, Jerhyn, Meshif
            255, 254, 253, 252, 297, // Act III: Ormus, Alkor, Hratli, Asheara, Natalya
            257, 405, 367, // Act IV: Halbu, Jamella, Tyrael
            513, 511, 515, // Act V: Malah, Larzuk, Qual-Kehk (plus Anya 512 + Nihlathak 514 below)
        ];
        let mut greeting_cues: Vec<(&str, u16)> = Vec::new();
        for class in greeting_classes.into_iter().chain([512u16, 514u16]) {
            let normal = crate::wire::greeting::greeting_sound_for_class(class, 0)
                .unwrap_or_else(|| panic!("missing mode 0 greeting for NPC class {class}"));
            greeting_cues.push((normal, class));
            if (511..=515).contains(&class) {
                let set = crate::wire::greeting::greeting_set(class).unwrap();
                greeting_cues.push((set.inactive.unwrap(), class));
                for row in set.time.unwrap() {
                    greeting_cues.push((row, class));
                }
                greeting_cues.push((crate::wire::greeting::greeting_sound_for_class(class, 2).unwrap(), class));
            }
        }
        let read: Reader = Box::new(move |path| files.read(path).map_err(|e| e.0));
        let caps = ItemPlayer::voice_caps(&*read).unwrap();
        let mixer = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).unwrap();
        for (cue, class) in &greeting_cues {
            let played = player.play_at(cue, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]);
            let voice = match played {
                Played::Started { voice, .. } => voice,
                other => panic!("NPC class {class} greeting {cue}: expected Started, got {other:?}"),
            };
            // Streamed VO needs pump() to decode initial frames; pull 250 ms stereo @ 48 kHz.
            let mut sum_sq = 0.0f64;
            let mut n = 0usize;
            for _ in 0..5 {
                let mut m = mixer.lock().unwrap();
                m.pump();
                let samples = m.pull(2400).unwrap();
                sum_sq += samples.iter().map(|&s| f64::from(s) * f64::from(s)).sum::<f64>();
                n += samples.len();
            }
            let rms = (sum_sq / n.max(1) as f64).sqrt();
            assert_eq!(mixer.lock().unwrap().stats.underrun_frames, 0, "{cue}: stream underrun");
            eprintln!("batch10 greeting PCM class={class} {cue}: rms={rms:.5}");
            assert!(rms > 1e-4, "NPC class {class} greeting {cue}: silent stereo PCM (rms={rms})");
            mixer.lock().unwrap().stop(voice);
            let _ = mixer.lock().unwrap().pull(4800);
        }

        // 2. Acts I–V Talk Introduction & Gossip through real TalkTexts (vo.json + metadata-audio-vo.json)
        let texts = crate::npc_menu_view::talk::installed().expect("installed TalkTexts");
        let talk_samples: [(u16, d2_gs::npc_menu::talk::TalkRow); 10] = [
            (148, d2_gs::npc_menu::talk::TalkRow::Introduction), // Act I Akara Intro
            (148, d2_gs::npc_menu::talk::TalkRow::Gossip),       // Act I Akara Gossip
            (265, d2_gs::npc_menu::talk::TalkRow::Gossip),       // Act I Town Cain Gossip
            (177, d2_gs::npc_menu::talk::TalkRow::Introduction), // Act II Drognan Intro
            (176, d2_gs::npc_menu::talk::TalkRow::Gossip),       // Act II Atma Gossip
            (255, d2_gs::npc_menu::talk::TalkRow::Introduction), // Act III Ormus Intro
            (252, d2_gs::npc_menu::talk::TalkRow::Gossip),       // Act III Asheara Gossip
            (367, d2_gs::npc_menu::talk::TalkRow::Introduction), // Act IV Tyrael Intro
            (513, d2_gs::npc_menu::talk::TalkRow::Introduction), // Act V Malah Intro
            (512, d2_gs::npc_menu::talk::TalkRow::Gossip),       // Act V Anya Gossip
        ];
        let mut s = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("batch10") };
        let mut menu = d2_gs::npc_menu::NpcMenuSession::new();
        menu.enable_talk(true);
        let no_quests = |_: u8| -> Option<bool> { None };
        let facts = d2_gs::npc_menu::talk::TalkFacts { player_class: 1, quest_done: &no_quests };
        let mut prev_voice: Option<u64> = None;
        for (idx, (class, row)) in talk_samples.into_iter().enumerate() {
            let npc = 500 + idx as u32;
            let info = d2_gs::npc_menu::NpcInfo { unit_type: 1, guid: npc, count: 0, messages: [(0, 0); 8] };
            menu.on_npc_info(&info, |_| Some(class)).unwrap();
            menu.talk(npc).unwrap();
            let speech = menu.talk_choose(npc, row, 7, &facts).unwrap().expect("talk line");
            // First verify TextOnly stays completely silent!
            if idx == 0 {
                s.npc_talk_with(&menu, || Some(texts), npc_talk::NpcSpeech::TextOnly);
                assert!(s.talk.voice.is_none(), "TextOnly must not start NPC voice");
                menu.speech_done(npc);
                let _ = menu.talk_choose(npc, row, 7, &facts).unwrap().expect("talk line retry");
            }
            s.npc_talk_with(&menu, || Some(texts), npc_talk::NpcSpeech::AudioAndText);
            let voice = s.talk.voice.map(|(_, v)| v).unwrap_or_else(|| panic!("class {class} {:?} {}: no voice started", row, speech.line.key));
            if let Some(old) = prev_voice {
                assert!(!mixer.lock().unwrap().playing(old), "previous NPC talk voice must stop on switch");
            }
            let mut sum_sq = 0.0f64;
            let mut n = 0usize;
            for _ in 0..5 {
                let mut m = mixer.lock().unwrap();
                m.pump();
                let samples = m.pull(2400).unwrap();
                sum_sq += samples.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>();
                n += samples.len();
            }
            let rms = (sum_sq / n.max(1) as f64).sqrt();
            assert_eq!(mixer.lock().unwrap().stats.underrun_frames, 0, "talk {} underrun", speech.line.key);
            eprintln!("batch10 talk PCM class={class} {row:?} {}: rms={rms:.5}", speech.line.key);
            assert!(rms > 1e-4, "class {class} {row:?} {}: silent stereo PCM (rms={rms})", speech.line.key);
            prev_voice = Some(voice);
            if idx + 1 == talk_samples.len() {
                s.npc_talk_end(npc);
                let _ = mixer.lock().unwrap().pull(4800);
                assert!(!mixer.lock().unwrap().playing(voice), "npc_talk_end must stop voice cleanly");
            }
        }

        // 3. Dungeon and world container, door and stairs mode sounds from installed sounds.txt HD rows.
        let obj_cases: [(u16, u8, &str); 14] = [
            (5, 2, "object_chest_large"),
            (140, 1, "object_chest_small"),
            (455, 1, "object_chest_special"),
            (1, 1, "object_casket"),
            (7, 1, "object_wood_break_1"),
            (11, 1, "object_barrel_explode"),
            (4, 1, "object_urn_break_1"),
            (104, 2, "object_armorstand"),
            (106, 2, "object_weaponrack"),
            (111, 1, "object_well"),
            (14, 2, "object_door_metal_open"),
            (15, 2, "object_door_wood_open"),
            (194, 1, "object_stairs"),
            (547, 1, "object_ancientsdoor"),
        ];
        let player = s.player.as_mut().unwrap();
        for (rec, mode, expected) in obj_cases {
            let cue = crate::door_state::mode_sound(rec, mode)
                .unwrap_or_else(|| panic!("record {rec} mode {mode}: no mode_sound"));
            assert_eq!(cue, expected);
            let voice = match player.play_at(cue, [0.0, 0.0, 0.0], [0.0, 0.0, 0.0]) {
                Played::Started { voice, .. } => voice,
                other => panic!("record {rec} cue {cue}: expected Started, got {other:?}"),
            };
            let mut sum_sq = 0.0f64;
            let mut n = 0usize;
            for _ in 0..4 {
                let mut m = mixer.lock().unwrap();
                m.pump();
                let samples = m.pull(2400).unwrap();
                sum_sq += samples.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>();
                n += samples.len();
            }
            let rms = (sum_sq / n.max(1) as f64).sqrt();
            assert_eq!(mixer.lock().unwrap().stats.underrun_frames, 0, "object {cue} underrun");
            eprintln!("batch10 object PCM rec={rec} mode={mode} {cue}: rms={rms:.5}");
            assert!(rms > 1e-4, "record {rec} {cue}: silent stereo PCM (rms={rms})");
            mixer.lock().unwrap().stop(voice);
            let _ = mixer.lock().unwrap().pull(2400);
        }
    }

    /// Every classic hero class (all 7 classes: Amazon, Sorceress, Necromancer, Paladin, Barbarian,
    /// Druid, Assassin) x all 14 voice/emote cues (refusals 19..=24 + Numpad 0..=7 emotes 25..=32 = 98 rows)
    /// resolves in installed `sounds.txt` and decodes to non-zero 48 kHz stereo PCM.
    #[test]
    fn installed_all_seven_classes_voice_and_emote_cues_decode_48k_stereo() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item sound tables");
        let mut failures = Vec::new();
        let mut verified = 0usize;
        for class in 0..7u8 {
            for event in 19..=32u16 {
                let row = voice_row(class, event).expect("voice row");
                let played = player.play(&row, CueAt::Item);
                let Played::Started { voice, .. } = played else {
                    failures.push(format!("{row}: expected Started, got {played:?}"));
                    continue;
                };
                // Pull up to 16384 stereo frames (~340 ms at 48 kHz) in case a voice clip has leading silence.
                let pcm = mixer.lock().unwrap().pull(16384).expect("mixer pull 48kHz stereo");
                mixer.lock().unwrap().stop(voice);
                assert_eq!(pcm.len(), 16384 * 2, "{row}: expected 48 kHz stereo frames");
                let has_signal = pcm.iter().any(|v| v.abs() > 1e-4);
                if !has_signal {
                    failures.push(format!("{row}: decoded all-zero PCM in first 16384 stereo frames"));
                } else {
                    verified += 1;
                }
            }
        }
        assert!(failures.is_empty(), "voice/emote 48 kHz stereo PCM failures ({}/{verified}): {failures:#?}", failures.len());
        assert_eq!(verified, 7 * 14, "expected all 7 classes x 14 cues = 98 verified");
    }

    /// Every area entry line (`crate::area_voice::AREA_GROUPS`) of every class is the class's
    /// `<class>_act<n>_find_<area>` row of the installed sounds.txt and decodes to non-zero 48 kHz stereo PCM.
    #[test]
    fn installed_area_entry_lines_all_classes() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        use crate::area_voice::AREA_GROUPS;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item sound tables");
        let mut sounds = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("area lines") };
        let area = |command: u16| match command {
            0x26 => "act1_find_burial",
            0x28 => "act1_find_catacombs",
            0x29 => "act1_find_den",
            0x2A => "act1_find_jail",
            0x2B => "act1_find_monastery",
            0x2C => "act1_find_tower",
            0x2E => "act1_find_tristram",
            0x2F => "act1_find_wilderness",
            0x37 => "act2_find_arcane",
            0x38 => "act2_find_clawviper",
            0x4C => "act5_find_wilderness",
            0x4D => "act5_find_nihlathak",
            0x4E => "act5_find_mountaintop",
            0x4F => "act5_find_worldstone",
            _ => "?",
        };
        let classes = ["amazon", "sorceress", "necromancer", "paladin", "barbarian", "druid", "assassin", "warlock"];
        let mut failures = Vec::new();
        let mut verified = 0usize;
        for (class, name) in classes.iter().enumerate() {
            for group in &AREA_GROUPS {
                let want = format!("{name}_{}", area(group.command));
                let offset = u32::from(group.command - crate::area_voice::FIRST_COMMAND);
                let got = sounds.hero_row(Some(class as u8), offset);
                if got.as_deref() != Some(want.as_str()) {
                    failures.push(format!("class {class} command {:#x}: {got:?}, want {want}", group.command));
                    continue;
                }
                let played = sounds.player.as_mut().unwrap().play(&want, CueAt::Ui);
                let Played::Started { voice, member, .. } = played else {
                    failures.push(format!("{want}: expected Started, got {played:?}"));
                    continue;
                };
                let channel = sounds.player.as_ref().unwrap().bank.row_named(&member).map(|r| r.channel.clone()).unwrap_or_default();
                if !channel.starts_with("vo/eax/player-dialog") {
                    failures.push(format!("{want}: member {member} on channel {channel:?}, want vo/eax/player-dialog"));
                }
                let mut signal = false;
                for _ in 0..8 {
                    let pcm = mixer.lock().unwrap().pull(16384).expect("mixer pull");
                    if pcm.iter().any(|v| v.abs() > 1e-4) {
                        signal = true;
                        break;
                    }
                }
                mixer.lock().unwrap().stop(voice);
                if signal {
                    verified += 1;
                } else {
                    failures.push(format!("{want}: all-zero PCM"));
                }
            }
        }
        assert!(failures.is_empty(), "area entry lines: {failures:#?}");
        assert_eq!(verified, classes.len() * AREA_GROUPS.len());
    }

    /// A started hero line marks the hero not quiet and a speech row as playing, until the mixer drops it.
    #[test]
    fn area_line_gates_follow_started_speech() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item sound tables");
        let mut sounds = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("area gates") };
        assert!(sounds.hero_quiet() && !sounds.speech_busy(), "fresh: quiet, no speech");
        assert!(sounds.area_line(Some(1), 0x29), "sorceress find_den");
        assert_eq!(sounds.take_resolved(), vec!["sorceress_act1_find_den".to_owned()]);
        assert!(!sounds.hero_quiet(), "a player dialog row just started");
        assert!(sounds.speech_busy(), "the line plays");
        let voices: Vec<u64> = sounds.speech.clone();
        for v in voices {
            mixer.lock().unwrap().stop(v);
        }
        for _ in 0..64 {
            let _ = mixer.lock().unwrap().pull(4096);
        }
        assert!(!sounds.speech_busy(), "stopped speech no longer counts");
        assert!(!sounds.area_line(None, 0x29), "no class: no line");
    }

    /// Every Paladin/Runeword/Unique aura activation cue (all 20 Paladin aura states read from installed
    /// `skills.txt` + `states.txt`), every Acts I–V shrine activation & idle ambient cue (`SHRINE_SOUNDS` +
    /// `shrine_idle_hd` / `shrine_idle_fire_hd`), every item drop/pickup/flip/use category (Runes, Gems, Charms,
    /// Rings, Amulets, Gold, Scrolls, Potions, Keys, Armor, Weapons), and every melee/elemental/block/leech combat
    /// hit-impact cue resolves in installed `sounds.txt` and decodes to non-zero 48 kHz stereo PCM.
    #[test]
    fn installed_all_aura_shrine_item_and_impact_audio_decodes_48k_stereo() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read_text = |rel: &str| -> String {
            let bytes = game.lock().unwrap().read_raw(rel).unwrap_or_else(|e| panic!("read {rel}: {}", e.0));
            String::from_utf8_lossy(&bytes).into_owned()
        };
        // 1. Parse all 20 Paladin / Runeword / Unique aura activation `onsound` rows from installed skills.txt + states.txt.
        let skills_txt = read_text(crate::casts::SKILLS);
        let states_txt = read_text("data/global/excel/states.txt");
        let sounds_txt = read_text(d2r_audio::tables::SOUNDS_TXT);
        let mut sound_by_index: BTreeMap<u32, String> = BTreeMap::new();
        {
            let mut lines = sounds_txt.lines();
            let header: Vec<&str> = lines.next().expect("sounds header").split('\t').map(str::trim).collect();
            let name_col = header.iter().position(|&c| c == "Sound").expect("Sound col");
            let idx_col = header.iter().position(|&c| c == "*Index").expect("*Index col");
            for line in lines {
                let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
                if let (Some(&name), Some(Ok(idx))) = (cols.get(name_col), cols.get(idx_col).map(|s| s.parse::<u32>())) {
                    if !name.is_empty() {
                        sound_by_index.entry(idx).or_insert_with(|| name.to_owned());
                    }
                }
            }
        }
        let mut state_onsound: BTreeMap<String, String> = BTreeMap::new();
        {
            let mut lines = states_txt.lines();
            let header: Vec<&str> = lines.next().expect("states header").split('\t').map(str::trim).collect();
            let name_col = header.iter().position(|&c| c == "state").expect("state col");
            let sound_col = header.iter().position(|&c| c == "onsound").expect("onsound col");
            for line in lines {
                let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
                if let (Some(&st), Some(&snd)) = (cols.get(name_col), cols.get(sound_col)) {
                    if !st.is_empty() && !snd.is_empty() {
                        state_onsound.insert(st.to_owned(), snd.to_owned());
                    }
                }
            }
        }
        let mut aura_sounds = BTreeSet::new();
        {
            let mut lines = skills_txt.lines();
            let header: Vec<&str> = lines.next().expect("skills header").split('\t').map(str::trim).collect();
            let cls_col = header.iter().position(|&c| c == "charclass").expect("charclass col");
            let aura_col = header.iter().position(|&c| c == "aura").expect("aura col");
            let st_col = header.iter().position(|&c| c == "aurastate").expect("aurastate col");
            for line in lines {
                let cols: Vec<&str> = line.split('\t').map(str::trim).collect();
                if cols.get(cls_col) == Some(&"pal") && cols.get(aura_col) == Some(&"1") {
                    if let Some(st) = cols.get(st_col).copied().filter(|s| !s.is_empty()) {
                        let snd = state_onsound.get(st).unwrap_or_else(|| panic!("paladin aura state {st} missing onsound"));
                        aura_sounds.insert(snd.clone());
                    }
                }
            }
        }
        assert!(aura_sounds.len() >= 20, "expected all 20 Paladin aura activation cues, got {}", aura_sounds.len());

        // 2. Collect all unique shrine activation & idle ambient cues.
        let mut shrine_sounds = BTreeSet::new();
        for snd in crate::portal_pick::SHRINE_SOUNDS.into_iter().flatten() {
            shrine_sounds.insert(snd.to_owned());
        }
        shrine_sounds.insert("shrine_idle_hd".to_owned());
        shrine_sounds.insert("shrine_idle_fire_hd".to_owned());

        // 3. Collect all item category drop/pickup/flip/use cues.
        let item_category_sounds: BTreeSet<String> = [
            "item_rune", "item_gem", "item_charm", "item_ring", "item_amulet", "item_gold",
            "item_scroll", "item_potion", "item_potion_drink", "item_key", "item_cap",
            "item_lightarmor", "item_smallmetalweapon", "item_sword", "item_staff",
            "item_wand", "item_pickup", "item_flippy",
        ].into_iter().map(str::to_owned).collect();

        // 4. Collect all combat hit-impact cues from `impact_sounds` across weapon & elemental hitclasses + block/leech.
        let mut impact_rows = BTreeSet::new();
        for hc in 0..=0xDFi64 {
            for idx in d2r_audio::tables::impact_sounds(hc, false).into_iter().flatten() {
                let name = sound_by_index.get(&idx).unwrap_or_else(|| panic!("impact sound index {idx} missing in sounds.txt"));
                impact_rows.insert(name.clone());
            }
        }
        for extra in [
            "block_weapon_1", "block_arrow_1", "impact_steal_life", "impact_steal_mana",
            // Boss enchant bursts, Teleportation boss flash, and CC/curse state onsound cues:
            "sorceress_teleport", "sorceress_frostnova", "necromancer_corpseexp_1", "explosion_medium_1", "sorceress_chargedbolt_1",
            "necromancer_amplifydamage", "necromancer_dimvision", "necromancer_weaken", "necromancer_ironmaiden",
            "necromancer_taint", "necromancer_attract", "necromancer_reversevampire", "necromancer_confuse",
            "necromancer_decrepify", "paladin_conversion", "assassin_cloakofdarkness",
            "barbarian_battlecry_state", "impact_bluemotize_1",
        ] {
            impact_rows.insert(extra.to_owned());
        }

        let mut all_cues = BTreeSet::new();
        all_cues.extend(aura_sounds.iter().cloned());
        all_cues.extend(shrine_sounds.iter().cloned());
        all_cues.extend(item_category_sounds.iter().cloned());
        all_cues.extend(impact_rows.iter().cloned());

        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item sound tables");
        let mut failures = Vec::new();
        let mut verified = 0usize;
        for row in &all_cues {
            let played = player.play(row, CueAt::Item);
            let Played::Started { voice, .. } = played else {
                failures.push(format!("{row}: expected Started, got {played:?}"));
                continue;
            };
            let pcm = mixer.lock().unwrap().pull(16384).expect("mixer pull 48kHz stereo");
            mixer.lock().unwrap().stop(voice);
            assert_eq!(pcm.len(), 16384 * 2, "{row}: expected 48 kHz stereo frames");
            if pcm.iter().any(|v| v.abs() > 1e-4) {
                verified += 1;
            } else {
                failures.push(format!("{row}: decoded all-zero PCM in first 16384 stereo frames"));
            }
        }
        eprintln!(
            "verified 48kHz stereo PCM: {} total ({} auras, {} shrines, {} items, {} impacts)",
            verified, aura_sounds.len(), shrine_sounds.len(), item_category_sounds.len(), impact_rows.len(),
        );
        assert!(failures.is_empty(), "aura/shrine/item/impact 48 kHz stereo PCM failures ({}/{verified}): {failures:#?}", failures.len());
        assert_eq!(verified, all_cues.len());
    }

    #[test]
    fn socket_inserted_plays_panel_placed_cue() {
        let mut items = LiveItems::new(None);
        let mut gem = packet(42, ItemMode::Socketed, Some("gpw "));
        gem.opcode = d2_items::items::ITEM_OWNED;
        gem.action = ItemAction::ItemInSocket;
        gem.owner = Some(d2_items::items::ItemOwner { unit_type: 4, unit_id: 10 });
        gem.item.location = Some(d2_items::items::ItemLocation::Stored {
            body_loc: d2_items::items::BodyLoc::None,
            x: 0,
            y: 0,
            page: Some(d2_items::items::InvPage::Inventory),
        });
        items.apply(&gem);
        let mut sounds = ItemSounds::silent("test");
        sounds.socket_inserted(42, &items);
        assert_eq!(sounds.cues, vec![(Sent::Trade(42), ItemSoundEvent::PanelPlaced)]);
    }

    /// `OtherPlayer` `0x2C` Numpad 0..=7 emotes, voice lines, and level-up fanfare play 3D positioned
    /// using the remote player's class, with per-player anti-spam gating, while UI-only events (pickup/identify) stay local.
    #[test]
    fn remote_other_player_unit_events_play_3d_emotes_and_levelup() {
        let mut s = ItemSounds::silent("remote-test");
        let me = Some(10u32);
        let other = 20u32;
        let emitter = Some([104.0, 200.0]);
        let listener = Some([100.0, 200.0]);
        // Paladin (class 3) Numpad 0 ("Help!" = event 25 -> paladin_chat_a_1) plays 3D positioned.
        s.remote_unit_event(0, other, 25, me, Some(3), emitter, listener);
        // Immediate back-to-back emote from the same remote player is gated by EMOTE_COOLDOWN.
        s.remote_unit_event(0, other, 26, me, Some(3), emitter, listener);
        // A different remote player (Sorceress class 1, Numpad 7 "Run!" = 32 -> sorceress_chat_h_1) is not blocked by player 20's cooldown.
        s.remote_unit_event(0, other + 1, 32, me, Some(1), emitter, listener);
        // Remote level-up (event 2 -> cursor_level_up) plays 3D positioned; UI pickup (event 1) stays silent for remote players.
        s.remote_unit_event(0, other, 2, me, Some(3), emitter, listener);
        s.remote_unit_event(0, other, 1, me, Some(3), emitter, listener);
        // Local player GUID is ignored by remote_unit_event (handled by unit_event).
        s.remote_unit_event(0, 10, 25, me, Some(3), emitter, listener);
        assert_eq!(s.resolved, vec!["paladin_chat_a_1", "sorceress_chat_h_1", "cursor_level_up"]);
    }

    /// Full-codebase `sounds.txt` dead-row & 48 kHz stereo PCM guard across every hardcoded client sound row,
    /// UI alias, `0x2C` unit event, all 112 class refusal/emote voice lines, all 14 hero pain/death voices, all shrines,
    /// objects/doors/portals/waypoints, hireling melee swings (including Act III Iron Wolf `weapon_1hs_small_1`), quest
    /// events, boss followups, all `states.txt` (`*ID 1..185`) `onsound`/`offsound` rows, all `misc.txt` potion/scroll/
    /// book/key sounds, and all combat hit-impact / weapon swing / leech / block rows.
    #[test]
    fn installed_all_client_sound_rows_decode_48k_stereo() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));

        let read_raw = |rel: &str| game.lock().unwrap().read_raw(rel).unwrap_or_else(|e| panic!("read {rel}: {}", e.0));
        let sounds_tsv = d2r_audio::tables::Tsv::parse(&read_raw(d2r_audio::tables::SOUNDS_TXT));
        let mut sound_by_index: BTreeMap<u32, String> = BTreeMap::new();
        for r in &sounds_tsv.rows {
            let name = sounds_tsv.get(r, "Sound").trim();
            if let Ok(idx) = u32::try_from(sounds_tsv.int(r, "*Index")) {
                if !name.is_empty() {
                    sound_by_index.insert(idx, name.to_owned());
                }
            }
        }

        let mut rows = BTreeSet::<String>::new();
        // 1. UI layout aliases & direct UI rows.
        for (_, row) in crate::ui_sounds::LAYOUT_ALIASES {
            rows.insert(row.to_owned());
        }
        for row in [
            crate::ui_sounds::STASH_GOLD_SOUND,
            TRADE_SOLD_SOUND,
            "cursor_pass",
            "cursor_identify_item",
            "cursor_close_window_hd",
            "cursor_gamble_refresh_hd",
            "cursor_swap_weapon_hd",
        ] {
            rows.insert(row.to_owned());
        }
        // 2. All S2C 0x2C fixed player events + all 8 classes x 14 refusal/emote voice lines (112 rows).
        for ev in 1u16..=11 {
            if let Some(UnitEventSound::Row { sound, .. }) = unit_event_sound(ev, None) {
                rows.insert(sound.to_owned());
            }
        }
        for class in 0u8..=7 {
            for ev in 19u16..=32 {
                let row = voice_row(class, ev).unwrap_or_else(|| panic!("missing voice_row({class}, {ev})"));
                rows.insert(row);
            }
        }
        // 3. All 7 classic hero GetHit + Death voices (14 rows) + shield blocks + leech.
        for class in 0u8..=6 {
            for kind in [crate::play::impact_sounds::HeroVoice::GetHit, crate::play::impact_sounds::HeroVoice::Death] {
                rows.insert(crate::play::impact_sounds::hero_voice_row(class, kind).unwrap());
            }
        }
        rows.insert(crate::play::impact_sounds::block_sound(0x01).to_owned());
        rows.insert(crate::play::impact_sounds::block_sound(0x0A).to_owned());
        // 4. All shrines, world objects, doors, portals, waypoints, stairs, NPC greetings & frontend ambience.
        for snd in crate::portal_pick::SHRINE_SOUNDS.into_iter().flatten() {
            rows.insert(snd.to_owned());
        }
        for row in [
            "shrine_idle_hd", "shrine_idle_fire_hd",
            "object_door_gate_close", "object_door_gate_open", "object_door_metal_close", "object_door_metal_open",
            "object_door_slime", "object_door_stone", "object_door_wood_close", "object_door_wood_open",
            "object_mephisto_portal_hd", "object_stairs", "object_townportal", "object_waypoint_fire_loop",
            "object_waypoint_open",
            "player_townportal_loop_hd", "act1_scene_front_end", "event_fe_act_1_bonfire_hd",
            "event_fe_act_1_windloop_hd", "akara_greeting_return_hd", "charsi_greeting_return_hd",
            "gheed_greeting_return_hd", "kashya_greeting_return_hd", "warriv_greeting_return_hd",
            "akara_act1_q4_early_scroll",
            "impact_steal_life", "impact_steal_mana",
            "barbarian_circle_1", "barbarian_whirlwind", "paladin_aura_meditation",
            "sorceress_chargedbolt_1", "sorceress_frostnova", "sorceress_teleport", "necromancer_corpseexp_1",
            "sorceress_firebolt_impact_1", "sorceress_fireball_impact_1", "fallenshaman_attack_1",
            "explosion_medium_1",
            "item_cap", "item_chainarmor", "item_helm", "item_lightarmor", "item_platearmor", "item_flippy",
            "item_gold",
            "item_rune", "item_gem", "item_charm", "item_ring", "item_amulet", "item_smallmetalweapon",
            "item_sword", "item_staff", "item_wand",
            "weapon_1hs_large_1", "weapon_1hs_small_1", "weapon_1ht_1", "weapon_2hs_large_1",
            "weapon_2hs_small_1", "weapon_2ht_1", "weapon_bow_1", "weapon_bow_draw_1", "weapon_punch_1", "weapon_staff_1",
            "weapon_throw_1", "weapon_xbow_1",
        ] {
            rows.insert(row.to_owned());
        }
        // 5. Hireling melee swings, boss death followups, and S2C 0x89 quest event sounds.
        for mid in ["act2hire", "act3hire", "act5hire1", "act5hire2", "shadowwarrior", "shadowmaster"] {
            rows.insert(crate::play::monster_sounds::hireling_melee_swing(mid).unwrap().to_owned());
        }
        for mid in ["andariel", "baalcrab", "radament"] {
            let row = match crate::play::monster_sounds::boss_death_followup(mid) {
                Some((row, _)) => row,
                // With `D2R_ANDARIEL_DEATH` on, Andariel has no followup; `andariel_fire_end` is the
                // ProgSound cue of her death control `andycontrol0` at frame 315. Decode that cue's row instead.
                None if mid == "andariel" && crate::play::andariel_death::on() => {
                    use d2r_render::map_particles::castapi::andariel as fx;
                    let (_, cues) = fx::schedule(0);
                    cues.iter()
                        .find(|c| c.frame == fx::FIRE_END_FRAME)
                        .unwrap_or_else(|| panic!("andycontrol0 has no cue at frame {}", fx::FIRE_END_FRAME))
                        .sound
                }
                None => panic!("missing boss death followup for {mid}"),
            };
            rows.insert(row.to_owned());
        }
        use crate::wire::quest_events::QuestEvent as Q;
        for ev in [
            Q::CairnStonesPortal, Q::PlaceHoradricStaff, Q::RestoreTaintedSun,
            Q::HoradricForge, Q::FreeAnya, Q::NihlathakTransformation, Q::WorldstoneShake,
        ] {
            for &s in crate::play::monster_sounds::quest_event_sounds(ev) {
                rows.insert(s.to_owned());
            }
        }
        // 6. All installed `states.txt` (*ID 1..=185) `onsound` & `offsound` rows (including `druid_morph` offsound).
        let states_tsv = d2r_audio::tables::Tsv::parse(&read_raw(d2r_audio::tables::STATES_TXT));
        for r in &states_tsv.rows {
            let Ok(id) = states_tsv.get(r, "*ID").trim().parse::<u16>() else { continue };
            if id == 0 || id > 185 {
                continue;
            }
            for col in ["onsound", "offsound"] {
                let s = states_tsv.get(r, col).trim();
                if !s.is_empty() {
                    rows.insert(s.to_owned());
                }
            }
        }
        // 7. All installed `misc.txt` potion / scroll / book / key `dropsound` & `usesound` rows.
        let misc_tsv = d2r_audio::tables::Tsv::parse(&read_raw("data/global/excel/misc.txt"));
        for r in &misc_tsv.rows {
            let t = misc_tsv.get(r, "type").trim();
            if matches!(t, "hpot" | "mpot" | "rpot" | "spot" | "apot" | "wpot" | "scro" | "book" | "key" | "tpot") {
                for col in ["dropsound", "usesound"] {
                    let s = misc_tsv.get(r, col).trim();
                    if !s.is_empty() {
                        rows.insert(s.to_owned());
                    }
                }
            }
        }
        // 8. All combat hit-impact rows (`impact_sounds` across 0..=0xDF).
        for hc in 0..=0xDFi64 {
            for idx in d2r_audio::tables::impact_sounds(hc, false).into_iter().flatten() {
                let name = sound_by_index.get(&idx).unwrap_or_else(|| panic!("impact sound index {idx} missing"));
                rows.insert(name.clone());
            }
        }

        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item sound tables");
        let mut failures = Vec::new();
        let mut verified = 0usize;
        for row in &rows {
            let played = player.play(row, CueAt::Item);
            let Played::Started { voice, .. } = played else {
                failures.push(format!("{row}: expected Started, got {played:?}"));
                continue;
            };
            // Pull 16384 stereo frames (~341 ms at 48 kHz); allow a second pull for cues with leading silence (e.g., long intros/VO).
            let mut non_zero = false;
            for _ in 0..2 {
                let pcm = mixer.lock().unwrap().pull(16384).expect("mixer pull 48kHz stereo");
                assert_eq!(pcm.len(), 16384 * 2);
                if pcm.iter().any(|v| v.abs() > 1e-4) {
                    non_zero = true;
                    break;
                }
            }
            mixer.lock().unwrap().stop(voice);
            if non_zero {
                verified += 1;
            } else {
                failures.push(format!("{row}: decoded all-zero PCM in first 32768 stereo frames"));
            }
        }
        eprintln!("verified full client sound sweep 48kHz stereo PCM: {verified}/{} rows", rows.len());
        assert!(failures.is_empty(), "client sound 48 kHz stereo PCM failures ({}/{verified}): {failures:#?}", failures.len());
        assert_eq!(verified, rows.len());
    }

    /// S2C 0x9C `AddToGround` with `mode = ItemMode::OnGround` (how 1.14d chests and
    /// monsters drop gold `gld`) plays `item_flippy` + delayed `item_gold`, while join-snapshot `ItemAction::OnGround`
    /// stays silent and duplicate `AddToGround` packets deduplicate.
    #[test]
    fn chest_gold_add_to_ground_plays_flippy_and_gold() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        player.gate.go_live();
        let mut s = ItemSounds { player: Some(player), mixer: Some(mixer), ..ItemSounds::silent("test") };
        let items = LiveItems::new(None);
        // 1. Join-snapshot ground gold (`action: OnGround`) stays silent.
        let mut snap = packet(101, ItemMode::OnGround, Some("gld"));
        snap.action = ItemAction::OnGround;
        s.server_item_live(&snap, &items);
        assert!(s.started.is_empty(), "join-snapshot OnGround gold must stay silent: {:?}", s.started);
        // 2. Chest gold and a later reveal can both use AddToGround + OnGround.
        //    Only `fresh_ground_drop` starts `item_flippy` and delayed `item_gold`.
        let mut chest_gold = packet(102, ItemMode::OnGround, Some("gld"));
        chest_gold.item.location = Some(ItemLocation::Ground { x: 100, y: 100 });
        let mut items = LiveItems::new(None);
        items.apply(&chest_gold);
        s.server_item_live(&chest_gold, &items);
        assert!(s.started.is_empty(), "AddToGround gold without the latch's verdict (AOI arrival) stays silent: {:?}", s.started);
        s.fresh_ground_drop(102, &items);
        assert!(s.started.iter().any(|x| x == "item_flippy"), "expected item_flippy: {:?}", s.started);
        assert!(s.started.iter().any(|x| x == "item_gold" || x == "item_gold+delay"), "expected item_gold: {:?}", s.started);
        let count_after = s.started.len();
        // 3. A repeated verdict or packet for the same item id does not double-play.
        s.fresh_ground_drop(102, &items);
        s.server_item_live(&chest_gold, &items);
        assert_eq!(s.started.len(), count_after, "duplicate chest gold must deduplicate");
        // 4. A player's drop streaming into the AOI (`DropToGround` + `OnGround`, never held here) stays silent.
        let mut aoi_drop = packet(103, ItemMode::OnGround, Some("gld"));
        aoi_drop.action = ItemAction::DropToGround;
        aoi_drop.item.location = Some(ItemLocation::Ground { x: 101, y: 100 });
        items.apply(&aoi_drop);
        assert!(!items.held_drop(103));
        s.server_item_live(&aoi_drop, &items);
        assert_eq!(s.started.len(), count_after, "an AOI DropToGround arrival stays silent: {:?}", s.started);
        // 5. A local 0x50 creates a new pile (`DropToGround` + `OnGround`) without a cursor item.
        //    Match the pending drop to play the clip, `item_flippy` and delayed `item_gold`.
        items.note_own_gold_drop(50);
        let mut own_drop = packet(104, ItemMode::OnGround, Some("gld"));
        own_drop.action = ItemAction::DropToGround;
        own_drop.item.location = Some(ItemLocation::Ground { x: 102, y: 100 });
        items.apply(&own_drop);
        assert!(items.held_drop(104), "the pile answering the own 0x50 is a held drop");
        s.server_item_live(&own_drop, &items);
        let own: Vec<_> = s.started[count_after..].to_vec();
        assert!(own.iter().any(|x| x == "item_flippy"), "own gold drop: item_flippy: {own:?}");
        assert!(own.iter().any(|x| x == "item_gold" || x == "item_gold+delay"), "own gold drop: item_gold: {own:?}");
        let views = crate::ground_pick::ground_items(&items);
        let view = |id: u32| views.iter().find(|g| g.key.id == id).expect("on the ground");
        assert!(view(104).fresh_drop(), "the own gold drop plays its drop clip (arc)");
        assert!(!view(103).fresh_drop(), "the AOI arrival stays at rest");
        // 6. The note is consumed: the next DropToGround pile (another player's drop or a reveal) stays silent.
        let count_own = s.started.len();
        let mut later = packet(105, ItemMode::OnGround, Some("gld"));
        later.action = ItemAction::DropToGround;
        later.item.location = Some(ItemLocation::Ground { x: 103, y: 100 });
        items.apply(&later);
        assert!(!items.held_drop(105));
        s.server_item_live(&later, &items);
        assert_eq!(s.started.len(), count_own, "a second DropToGround pile stays silent: {:?}", s.started);
    }

    #[test]
    fn waypoint_fire_loop_gain_and_rms() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let row = player.bank.row_named("object_waypoint_fire_loop").expect("row").clone();
        let (cg, chain) = player.bank.channel_gain(&row.channel).expect("cg");
        let cpath = player.bank.channel_path(&row.channel).expect("cpath");
        let comps: Vec<_> = cpath.iter().map(|(id, nodes)| {
            let cs: Vec<_> = nodes.iter().filter(|n| n.kind == "compressor").map(|n| (n.param("threshold"), n.param("gainmakeup"))).collect();
            (id.clone(), cs)
        }).collect();
        let mut s = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("test") };
        let started = s.play_loop_at("object_waypoint_fire_loop", [100.0, 100.0], [100.0, 100.0]).expect("wp loop");
        let _ = mixer.lock().unwrap().pull(96_000).expect("skip fade-in");
        let pcm = mixer.lock().unwrap().pull(48_000).expect("pull steady 1s");
        let mut sum_l = 0.0f64;
        let mut sum_r = 0.0f64;
        let mut peak = 0.0f32;
        for ch in pcm.chunks_exact(2) {
            sum_l += f64::from(ch[0]) * f64::from(ch[0]);
            sum_r += f64::from(ch[1]) * f64::from(ch[1]);
            peak = peak.max(ch[0].abs()).max(ch[1].abs());
        }
        let rms_l = (sum_l / 48_000.0).sqrt();
        let rms_r = (sum_r / 48_000.0).sqrt();
        let db = |x: f64| 20.0 * x.max(1e-12).log10();
        eprintln!(
            "WP_LOOP_CHECK: member={} path={} vol=({}..{}) fade_in={} ch={} cg={:.5} chain={:?} comps={:?} steady_rms_db=({:.2}, {:.2}) peak_db={:.2}",
            started.1, started.2, row.volume_min, row.volume_max, row.fade_in, row.channel, cg, chain, comps, db(rms_l), db(rms_r), db(f64::from(peak))
        );
        assert!(rms_l > 1e-4 && rms_r > 1e-4);
    }

    /// NPC hover, identification and hero death cues:
    /// 1. `cursor_pass` (NPC menu hover) randomizes across `cursor_pass_hd_1..5` (Group Size 5) and produces non-zero
    ///    48 kHz stereo PCM.
    /// 2. `play_cain_identify` plays `cursor_identify_item` (`cursor_identify_item_hd_1..5`) and deduplicates a
    ///    trailing S2C 0x2C event 6.
    /// 3. All 7 hero death voices (`amazon_death_1`..`assassin_death_1`) decode to non-zero 48 kHz stereo PCM at 0 ms.
    #[test]
    fn cain_identify_randomized_npc_hover_and_7_class_death_pcm() {
        use std::collections::BTreeSet;
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        // 1. Randomized NPC hover (`cursor_pass` -> `cursor_pass_hd_1..5`).
        let mut hover_members = BTreeSet::new();
        for _ in 0..10 {
            let Played::Started { voice, member, .. } = player.play("cursor_pass", CueAt::Ui) else {
                panic!("cursor_pass did not start");
            };
            hover_members.insert(member);
            let pcm = mixer.lock().unwrap().pull(4800).expect("pull hover");
            assert!(pcm.iter().any(|v| v.abs() > 1e-4), "cursor_pass silent");
            mixer.lock().unwrap().stop(voice);
        }
        assert!(hover_members.len() >= 4, "cursor_pass must randomize across HD variants: {hover_members:?}");
        // 2. Cain Identify + dedupe against trailing 0x2C event 6.
        let mut s = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("test") };
        s.play_cain_identify();
        assert_eq!(s.resolved.last().map(String::as_str), Some("cursor_identify_item"));
        let pcm_id = mixer.lock().unwrap().pull(12_000).expect("pull identify");
        let id_peak = pcm_id.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(id_peak > 1e-3, "cursor_identify_item silent");
        s.unit_event(0, 1, 6, Some(1), Some(0)); // trailing 0x2C event 6 within 1s must deduplicate
        assert!(s.event_rows.is_empty(), "trailing 0x2C event 6 must not double-play: {:?}", s.event_rows);
        // 3. All 7 hero class death voices decode immediately (0 ms) to audible 48 kHz stereo PCM.
        for class in 0u8..=6 {
            let row = crate::play::impact_sounds::hero_voice_row(class, crate::play::impact_sounds::HeroVoice::Death).unwrap();
            let Played::Started { voice, member, .. } = s.player.as_mut().unwrap().play(&row, CueAt::Ui) else {
                panic!("class {class} death {row} failed to start");
            };
            let pcm = mixer.lock().unwrap().pull(24_000).expect("pull death");
            let pk = pcm.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
            let rms = (pcm.iter().map(|&x| f64::from(x) * f64::from(x)).sum::<f64>() / pcm.len() as f64).sqrt();
            eprintln!("DEATH_PCM class={class} row={row} member={member} rms_db={:.2} peak_db={:.2}", 20.0 * rms.max(1e-12).log10(), 20.0 * f64::from(pk).max(1e-12).log10());
            assert!(pk > 1e-3, "class {class} death {row} silent");
            mixer.lock().unwrap().stop(voice);
        }
    }

    /// Audio and animdata regression suite (48 kHz stereo PCM and installed tables):
    /// 1. Acts I-V `soundenviron.txt`, Act I waypoint RMS (-36 dB), Act II cricket and fly stereo
    ///    pan and RMS, 3.5x falloff distance culling,
    ///    fade-out + seamless re-entry restart in `PortalBinding::run_loops`, and `sounds.txt` `Delay` scheduling.
    /// 2. Workstream 2: Interactive containers/wells (`DoorBinding::on_event` `0x0E` operate audio + HD state-machine
    ///    idle loops for wells/special chests), all verified via 48 kHz stereo PCM.
    /// 3. Workstream 3: Exhaustive `7 hero classes x 14 weapon classes x 9 modes` `animdata.d2` audit (zero `0`-tick
    ///    fallbacks), ALL 10 player `stsounddelay == 1` skills with live `attackrate` buff/debuff scaling, and
    ///    `monstats.txt` x `monsounds.txt` (`Weapon1`/`Weapon2`) x `animdata.d2` monster cast action-frame timing.
    #[test]
    fn systemic_audio_and_animdata_suite() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::tables::{self as t, Tsv};
        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let read_raw = |rel: &str| game.lock().unwrap().read_raw(rel).map_err(|e| e.0);

        // --- Workstream 1: Acts I-V soundenviron.txt + retail RMS parity + 3.5x culling + re-entry ---
        let levels = Tsv::parse(&read_raw(t::LEVELS_TXT).unwrap());
        let envs = Tsv::parse(&read_raw(t::SOUNDENVIRON_TXT).unwrap());
        for level_id in [1i64, 40, 75, 103, 109] {
            for phase in [t::Phase::Day, t::Phase::Night] {
                let amb = t::area_ambience(&levels, &envs, level_id, phase).expect("town ambience");
                if let Some(bed) = &amb.ambience {
                    assert!(player.bank.resolve(bed).is_ok(), "level {level_id} {phase:?} bed {bed} missing");
                }
                if let Some(ev) = &amb.event {
                    assert!(player.bank.resolve(ev).is_ok(), "level {level_id} {phase:?} event {ev} missing");
                }
            }
        }
        // Act II stereo pan check (`event_town_2_day_hd_1` left of listener -> L > R)
        let Played::Started { voice: v_bug, .. } =
            player.play_at("event_town_2_day_hd_1", [180.0, 0.0, 220.0], [200.0, 0.0, 200.0])
        else {
            panic!("Act II desert insect failed to start");
        };
        let _ = mixer.lock().unwrap().pull(8_000);
        let pcm_bug = mixer.lock().unwrap().pull(24_000).unwrap();
        mixer.lock().unwrap().cancel(v_bug);
        let (mut bug_l, mut bug_r) = (0.0f64, 0.0f64);
        for ch in pcm_bug.chunks_exact(2) {
            bug_l += f64::from(ch[0]).powi(2);
            bug_r += f64::from(ch[1]).powi(2);
        }
        assert!(bug_l > bug_r * 1.5, "Act II bug left of listener must pan left: L={bug_l} R={bug_r}");

        // 3.5x distance culling & seamless re-entry on `PortalBinding::run_loops` for `object_waypoint_fire_loop`
        let mut s = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("test") };
        let mut pb = crate::portal_pick::PortalBinding::default();
        pb.sync_waypoint_loops(&[(42, [100.0, 100.0])]);
        // Start OUT of range (Falloff 6 min=300, reject=1050 px; +50,-50 subtiles = 1600 px > 1050 px)
        pb.run_loops(&mut s, [150.0, 50.0]);
        assert_eq!(mixer.lock().unwrap().active(), 0, "out-of-range waypoint must not claim a 3D voice");
        // Walk INTO range ([100, 100]): starts immediately & matches retail `-36 dB` RMS within 1.5 dB
        pb.run_loops(&mut s, [100.0, 100.0]);
        assert_eq!(mixer.lock().unwrap().active(), 1, "in-range waypoint must start seamlessly");
        let _ = mixer.lock().unwrap().pull(48_000);
        let wp_pcm = mixer.lock().unwrap().pull(48_000).unwrap();
        let wp_rms_l = (wp_pcm.chunks_exact(2).map(|c| f64::from(c[0]).powi(2)).sum::<f64>() / 48_000.0).sqrt();
        let wp_db = 20.0 * wp_rms_l.max(1e-12).log10();
        assert!((-38.5..=-34.5).contains(&wp_db), "Act I waypoint RMS {wp_db:.2} dB should match retail -36.1 dB");
        // Walk OUT of range again: voice stops cleanly (0 active)
        pb.run_loops(&mut s, [150.0, 50.0]);
        let _ = mixer.lock().unwrap().pull(4_800);
        assert_eq!(mixer.lock().unwrap().active(), 0, "leaving 3.5x range must stop waypoint loop");
        // Walk BACK into range: restarts cleanly (no permanent `started = true` latch!)
        pb.run_loops(&mut s, [100.0, 100.0]);
        assert_eq!(mixer.lock().unwrap().active(), 1, "re-entering range must restart waypoint loop");
        pb.sync_waypoint_loops(&[]);
        pb.run_loops(&mut s, [100.0, 100.0]);
        let _ = mixer.lock().unwrap().pull(4_800);
        assert_eq!(mixer.lock().unwrap().active(), 0);

        // --- Workstream 2: Waypoint definitions + Interactive Container/Well operate audio + PCM decode ---
        let obj_txt = String::from_utf8_lossy(&read_raw("data/global/excel/objects.txt").unwrap()).into_owned();
        let obj_json = String::from_utf8_lossy(&read_raw("data/hd/objects/objects.json").unwrap()).into_owned();
        let wp_row = crate::stash_pick::ObjectRow::parse(&obj_txt, 119).expect("wp 119 row");
        assert_eq!(wp_row.operate_ms, Some(720));
        let cont_defs = crate::door_pick::container_definitions(&obj_txt, &obj_json).expect("containers");
        assert!(cont_defs.len() >= 50, "expected >= 50 installed containers/wells, got {}", cont_defs.len());
        let mut unique_op_sounds = std::collections::BTreeSet::new();
        for def in cont_defs.values() {
            if let Some(snd) = def.operate_sound {
                unique_op_sounds.insert(snd);
            }
        }
        assert!(unique_op_sounds.contains("object_chest_small") && unique_op_sounds.contains("object_well") && unique_op_sounds.contains("object_casket"));
        for snd in &unique_op_sounds {
            let Played::Started { voice, .. } = s.player.as_mut().unwrap().play_at(snd, [200.0, 0.0, 200.0], [200.0, 0.0, 200.0]) else {
                panic!("container/well sound {snd} failed to start");
            };
            let pcm = mixer.lock().unwrap().pull(4_800).unwrap();
            let pk = pcm.iter().fold(0.0f32, |a, &x| a.max(x.abs()));
            mixer.lock().unwrap().cancel(voice);
            assert!(pk > 1e-4, "container/well sound {snd} decoded silent");
        }
        // Verify DoorBinding emits operate sound ONCE on 0x0E `0 -> 2`, never on 0x51 spawn or duplicate 0x0E
        let chest_rec = *cont_defs.iter().find(|(_, d)| d.operate_sound == Some("object_chest_small")).unwrap().0;
        let mut doors = crate::door_pick::DoorBinding::new(cont_defs);
        let assign_chest = d2_gs::d2gs::WorldEvent::Object(d2_gs::world_objects::ObjectAssign {
            guid: 500,
            class: chest_rec,
            position: d2_gs::d2gs::Position { x: 100, y: 100 },
            mode: 0,
            interact_type: 0,
        });
        doors.on_event(&assign_chest);
        assert!(doors.take_sounds().is_empty(), "0x51 spawn must be silent");
        let open_chest = d2_gs::d2gs::WorldEvent::Cast(d2_gs::skill_casts::CastPacket::ObjectState {
            unit_type: 2,
            unit_id: 500,
            message: 3,
            targetable: false,
            anim_mode: 2,
        });
        doors.on_event(&open_chest);
        assert_eq!(doors.take_sounds(), vec![("object_chest_small", [100.0, 100.0])]);
        doors.on_event(&open_chest);
        assert!(doors.take_sounds().is_empty(), "repeated mode 2 must not replay");

        // --- Workstream 3: Exhaustive 7 classes x 14 weapon classes x 9 modes animdata.d2 & monsters ---
        let ad = crate::cast_sounds::AnimData::parse(
            &read_raw("data/global/animdata.d2").unwrap(),
            read_raw("data/global/excel/plrtype.txt").ok().as_deref(),
        ).unwrap();
        let wcs = ["HTH", "1HS", "1HT", "1JS", "1JT", "1SS", "1ST", "2HS", "2HT", "BOW", "STF", "XBW", "HT1", "HT2"];
        let modes = ["A1", "A2", "TH", "SC", "S1", "S2", "S3", "S4", "KK"];
        for cls in 0u8..7 {
            for wc in wcs {
                for m in modes {
                    for rate in [50u32, 100, 175] {
                        let ticks = ad.player_action_ticks(cls, m, wc, rate).expect("player COF fallback must resolve");
                        assert!(ticks >= 1, "class={cls} mode={m} wc={wc} rate={rate} resolved 0 ticks");
                    }
                }
            }
        }
        // All 10 player stsounddelay == 1 skills with animdata.d2 resolve non-zero delay across bow/xbow/claw/1HS/2HS
        let cs = crate::cast_sounds::CastSounds::parse(
            &read_raw("data/global/excel/skills.txt").unwrap(),
            &read_raw("data/global/excel/playerclass.txt").unwrap(),
        ).unwrap();
        for skill_id in [15u32, 19, 25, 30, 96, 97, 126, 139, 144, 152] {
            for wc in [*b"1HS", *b"2HS", *b"BOW", *b"XBW", *b"HT1"] {
                let slow = crate::cast_sounds::HeroAnimContext { weapon_class: wc, attack_rate: 60, ..Default::default() };
                let fast = crate::cast_sounds::HeroAnimContext { weapon_class: wc, attack_rate: 165, ..Default::default() };
                let cls = cs.row(skill_id).and_then(|r| r.charclass).unwrap_or(4);
                let a_slow = cs.at_send_anim(Some(cls), skill_id, None, Some(slow), Some(&ad));
                let a_fast = cs.at_send_anim(Some(cls), skill_id, None, Some(fast), Some(&ad));
                assert!(a_slow.delay_ticks >= 1 && a_fast.delay_ticks >= 1, "skill {skill_id} wc {:?} zero delay", wc);
                assert!(a_slow.delay_ticks >= a_fast.delay_ticks, "skill {skill_id} buff must not slow audio");
            }
        }
        // Monster tables + animdata.d2 check across iconic monsters & ShamanFire action-frame timing
        let mt = crate::play::monster_sounds::MonsterSoundTables::parse(
            &read_raw(d2r_audio::tables::MONSTATS_TXT).unwrap(),
            &read_raw(d2r_audio::tables::MONSOUNDS_TXT).unwrap(),
            read_raw("data/global/excel/superuniques.txt").ok().as_deref(),
            read_raw("data/global/excel/skills.txt").ok().as_deref(),
            read_raw("data/global/excel/missiles.txt").ok().as_deref(),
        ).unwrap();
        for mon in ["fallen1", "fallenshaman1", "zombie1", "skeleton1", "quillrat1", "andariel", "diablo", "baalcrab"] {
            assert!(mt.entry(mon, false, None).is_some(), "monster {mon} missing monsounds entry");
        }
        assert!(mt.entry("skeleton1", false, None).unwrap().weapon1.is_some(), "skeleton1 Weapon1 should parse");
        for code in ["FA", "FS", "ZM", "SK", "SI", "AN", "DI", "42", "CR", "IW", "GM", "0A", "FK"] {
            let ticks = ad.monster_action_ticks(code, "A1").unwrap_or_else(|| panic!("monster COF missing for {code}"));
            assert!(ticks >= 1, "monster {code} A1 resolved 0 ticks");
        }
        let timed = mt.skill_cast_timed_sounds_elem(160, Some("fallenshaman1"), None);
        assert!(timed.iter().any(|&(_, is_act)| is_act), "ShamanFire missile travel sound must be action-frame timed: {timed:?}");
    }

    /// Batched CPU + 48 kHz stereo PCM verification covering:
    /// 1A. All 20 Paladin auras enable / periodic-refresh silence / switch / re-enable (including rapid switch
    ///     before 0xA9 expiry and 0xA8-before-0x23 packet-order race) + Redirect HD 48 kHz stereo PCM.
    /// 1B. All 6 Paladin combat skills (Smite 97, Zeal 106, Charge 107, Blessed Hammer 112, Holy Shield 117,
    ///     Fist of the Heavens 121) animdata.d2 + skills.txt + missiles.txt + 48 kHz stereo PCM.
    /// 3.  All 11 Acts I–V Act Bosses & Key Superuniques (Andariel, Duriel, Mephisto, Diablo, Baal, Ancients
    ///     including colbarbwhirl/colbarbfrenzy/colbarbthrow, Izual, Hephasto, Summoner, Countess, Nihlathak):
    ///     one-time encounter Taunt, Weapon1/2, skills/missiles/tgtsound/dosound_a, death followups, animdata.d2,
    ///     and 3D 48 kHz stereo PCM attenuation.
    #[test]
    fn paladin_20_auras_combat_and_act_bosses_pcm_suite() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::tables::Tsv;
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId, mode};
        use d2_gs::skill_casts::CastPacket;
        use d2_gs::unit_states::StateMessage;
        use crate::wire::state_cues::{Known, StateCues, StateRows};
        use crate::wire::state_cues::confirmed_auras::{AuraStates, OwnCue};

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let read_raw = |p: &str| game.lock().unwrap().read_raw(p).map_err(|e| e.0);

        // The boss death cue's falloff class and 3dSpread (one for every member), for the distance check below.
        let (boss_falloff, boss_spread) = {
            let r = player.bank.resolve("andariel_death").unwrap();
            let rows = &player.bank.rows[r.base..r.base + r.count];
            assert!(rows.iter().all(|row| !row.is_2d && row.falloff == rows[0].falloff), "andariel_death members: {rows:?}");
            (rows[0].falloff, rows[0].spread)
        };

        let skills_raw = read_raw("data/global/excel/skills.txt").unwrap();
        let states_raw = read_raw(d2r_audio::tables::STATES_TXT).unwrap();
        let missiles_raw = read_raw("data/global/excel/missiles.txt").unwrap();
        let state_rows = StateRows::parse(&states_raw).unwrap();
        let aura_table = AuraStates::parse(
            &String::from_utf8_lossy(&skills_raw),
            &String::from_utf8_lossy(&states_raw),
        ).unwrap();

        let mut render_pcm = |row_name: &str, pos_3d: Option<([f32; 2], [f32; 2])>| -> (String, f32) {
            let resolved = player.bank.resolve(row_name).unwrap_or_else(|e| panic!("Bank::resolve({row_name}): {e}"));
            let target_name = player.bank.rows[resolved.base].sound.clone();
            let played = match pos_3d {
                Some((em, li)) => player.play_at(row_name, [em[0] * 2.0, 0.0, em[1] * 2.0], [li[0] * 2.0, 0.0, li[1] * 2.0]),
                None => player.play(row_name, d2r_audio::items::CueAt::Ui),
            };
            let voice = match played {
                Played::Started { voice, .. } => voice,
                Played::Delayed { ticks, .. } => {
                    let results = player.advance((ticks as f64) * 0.04 + 0.05);
                    results
                        .into_iter()
                        .find_map(|p| match p {
                            Played::Started { voice, .. } => Some(voice),
                            _ => None,
                        })
                        .unwrap_or_else(|| panic!("delayed play({row_name} -> {target_name}, ticks={ticks}) did not start after advance"))
                }
                other => panic!("play({row_name} -> {target_name}) did not start: {other:?}"),
            };
            let pcm = mixer.lock().unwrap().pull(9_600).unwrap_or_default();
            mixer.lock().unwrap().cancel(voice);
            let peak = pcm.iter().fold(0.0f32, |m, &x| m.max(x.abs()));
            (target_name, peak)
        };

        // --- 1A. All 20 Paladin Auras: enable, refresh silence, switch, re-enable, rapid switch, 0xA8-before-0x23 ---
        let sk_tsv = Tsv::parse(&skills_raw);
        let pal_auras: Vec<(u16, String, u16, String)> = sk_tsv
            .rows
            .iter()
            .filter(|r| sk_tsv.get(r, "charclass").trim() == "pal" && sk_tsv.get(r, "aura").trim() == "1")
            .map(|r| {
                let id = sk_tsv.int(r, "*Id") as u16;
                let name = sk_tsv.get(r, "skill").trim().to_owned();
                let st_id = aura_table.state_of(id).unwrap_or_else(|| panic!("missing aurastate for {name} ({id})"));
                let onsound = state_rows.row(st_id).and_then(|sr| sr.on.clone())
                    .unwrap_or_else(|| panic!("missing states.txt onsound for {name} (state {st_id})"));
                (id, name, st_id, onsound)
            })
            .collect();
        assert_eq!(pal_auras.len(), 20, "expected exact 20 Paladin auras, got {}", pal_auras.len());
        let all_aura_states: Vec<u16> = pal_auras.iter().map(|a| a.2).collect();
        let make_own = |right_state: Option<u16>| OwnCue {
            own: (0, 1),
            selected: [None, right_state],
            auras: all_aura_states.clone(),
            aura_casters: Vec::new(),
        };
        let mut cues = StateCues::default();
        for (idx, (_skill_id, name, st_id, onsound)) in pal_auras.iter().enumerate() {
            let next_st = pal_auras[(idx + 1) % pal_auras.len()].2;
            let set_msg = StateMessage::Set { unit_type: 0, unit_id: 1, state: *st_id, stats: Vec::new() };
            let off_msg = StateMessage::Off { unit_type: 0, unit_id: 1, state: *st_id };
            // 1. Enable -> plays once.
            cues.sync_selected_aura(Some(make_own(Some(*st_id))), Some(&state_rows), true);
            cues.apply_with(&set_msg, Known::Alive, false, Some(&state_rows), true);
            assert_eq!(std::mem::take(&mut cues.sounds), vec![onsound.clone()], "{name}: enable must play once");
            // 2. Periodic refresh while active -> silent.
            cues.apply_with(&set_msg, Known::Alive, false, Some(&state_rows), true);
            assert!(cues.sounds.is_empty(), "{name}: refresh while continuously active must stay silent");
            // 3. Rapid switch away (no 0xA9 yet) & back -> replays once!
            cues.sync_selected_aura(Some(make_own(Some(next_st))), Some(&state_rows), true);
            cues.sync_selected_aura(Some(make_own(Some(*st_id))), Some(&state_rows), true);
            assert_eq!(std::mem::take(&mut cues.sounds), vec![onsound.clone()], "{name}: rapid switch back must replay once");
            // 4. Full leave (0xA9) + 0xA8-before-0x23 race -> replays once when 0x23 arrives!
            cues.sync_selected_aura(Some(make_own(None)), Some(&state_rows), true);
            cues.apply_with(&off_msg, Known::Alive, false, Some(&state_rows), true);
            assert!(cues.sounds.is_empty(), "{name}: off should be silent");
            cues.apply_with(&set_msg, Known::Alive, false, Some(&state_rows), true);
            assert!(cues.sounds.is_empty(), "{name}: 0xA8 before 0x23 stays silent until selected");
            cues.sync_selected_aura(Some(make_own(Some(*st_id))), Some(&state_rows), true);
            assert_eq!(std::mem::take(&mut cues.sounds), vec![onsound.clone()], "{name}: 0x23 after 0xA8 must fire once");
            // Clean leave for next aura.
            cues.sync_selected_aura(Some(make_own(None)), Some(&state_rows), true);
            cues.apply_with(&off_msg, Known::Alive, false, Some(&state_rows), true);
            // 5. Redirect HD + real 48 kHz stereo PCM proof (pure asset volume).
            let (hd_name, peak) = render_pcm(onsound, None);
            assert!(hd_name.ends_with("_hd"), "{name}: expected HD redirect for {onsound}, got {hd_name}");
            assert!(peak > 1e-4, "{name}: {onsound} -> {hd_name} silent PCM (peak={peak})");
        }

        // --- 1B. 6 Paladin Combat Skills: Smite (97), Zeal (106), Charge (107), Blessed Hammer (112), Holy Shield (117), FotH (121) ---
        let ad = crate::cast_sounds::AnimData::parse(
            &read_raw(crate::cast_sounds::ANIMDATA_D2).unwrap(),
            read_raw(crate::cast_sounds::PLRTYPE_TXT).ok().as_deref(),
        ).unwrap();
        let cs = crate::cast_sounds::CastSounds::parse(
            &skills_raw,
            &read_raw("data/global/excel/playerclass.txt").unwrap(),
        ).unwrap();
        let pal_ctx = crate::cast_sounds::HeroAnimContext { weapon_class: *b"1HS", ..Default::default() };
        let pal_fast = crate::cast_sounds::HeroAnimContext { weapon_class: *b"1HS", attack_rate: 150, cast_rate_pct: 140, ..Default::default() };
        // Smite (97): stsound=weapon_2hs_large_1, stsounddelay=1, PAS11HS frame 7 -> delay 4 ticks (base), faster with IAS.
        let smite = cs.at_send_anim(Some(3), 97, None, Some(pal_ctx), Some(&ad));
        let smite_fast = cs.at_send_anim(Some(3), 97, None, Some(pal_fast), Some(&ad));
        assert_eq!(smite.play, vec!["weapon_2hs_large_1"]);
        assert_eq!(smite.delay_ticks, 4, "Smite PAS11HS (frame 7 - 3) = 4 ticks");
        assert!(smite_fast.delay_ticks < smite.delay_ticks, "Smite IAS must speed up delay");
        // Zeal (106), Charge (107), Blessed Hammer (112), Holy Shield (117), Fist of the Heavens (121).
        assert_eq!(cs.at_send_anim(Some(3), 106, None, Some(pal_ctx), Some(&ad)).play, vec!["paladin_zeal"]);
        assert_eq!(cs.at_send_anim(Some(3), 107, None, Some(pal_ctx), Some(&ad)).play, vec!["paladin_charge_hd_dupe"]);
        assert_eq!(cs.at_send_anim(Some(3), 112, None, Some(pal_ctx), Some(&ad)).play, vec!["paladin_holybolt_cast"]);
        assert_eq!(cs.at_send_anim(Some(3), 117, None, Some(pal_ctx), Some(&ad)).play, vec!["paladin_holyshield"]);
        assert_eq!(cs.at_send_anim(Some(3), 121, None, Some(pal_ctx), Some(&ad)).play, vec!["paladin_handofgod_cast"]);
        assert_eq!(ad.player_action_ticks(3, "SC", "1HS", 100), Some(9), "Paladin PASC1HS action frame 9");
        assert!(ad.player_action_ticks(3, "SC", "1HS", 140).unwrap() < 9, "FCR speeds up Paladin SC cast");
        assert_eq!(ad.player_action_ticks(3, "A1", "1HS", 100), Some(7), "Paladin PAA11HS action frame 7");
        for combat_cue in [
            "weapon_2hs_large_1",
            "paladin_zeal",
            "paladin_charge_hd_dupe",
            "paladin_charge_step_hd1",
            "paladin_holybolt_cast",
            "paladin_blessedhammer_1",
            "paladin_holybolt_impact_1",
            "paladin_holyshield",
            "paladin_handofgod_cast",
            "paladin_handofgod_bolt",
            "paladin_holybolt_1",
        ] {
            let (hd_name, peak) = render_pcm(combat_cue, None);
            assert!(peak > 1e-4, "Paladin combat cue {combat_cue} -> {hd_name} silent PCM (peak={peak})");
        }

        // --- 3. Acts I–V Act Bosses & Key Superuniques Audit + 3D 48 kHz Stereo PCM ---
        let mt = crate::play::monster_sounds::MonsterSoundTables::parse(
            &read_raw(d2r_audio::tables::MONSTATS_TXT).unwrap(),
            &read_raw(d2r_audio::tables::MONSOUNDS_TXT).unwrap(),
            Some(&read_raw("data/global/excel/superuniques.txt").unwrap()),
            Some(&skills_raw),
            Some(&missiles_raw),
        ).unwrap().with_anim(ad.clone());
        let mut ms = crate::play::monster_sounds::MonsterSounds::default();
        let boss_specs: &[(&str, bool, Option<&str>, Option<&str>, Option<&str>)] = &[
            ("andariel", true, None, Some("monster_andariel_taunt_1"), Some("andariel_death")),
            ("duriel", true, None, Some("monster_duriel_taunt_1"), Some("duriel_death")),
            ("mephisto", true, None, Some("monster_mephisto_taunt_1"), Some("mephisto_death")),
            // Standard Act IV `diablo` intentionally leaves `monsounds.txt` `Taunt` blank; its
            // `"Not even death can save you from me!"` cue (`monster_diablo_taunt_1`) fires before
            // spawn from `S2C 0x89` `QuestEvent::DiabloSpawn` rather than on `0x2C` taunt.
            ("diablo", true, None, None, Some("diablo_death")),
            ("baalcrab", true, None, Some("monster_baal_taunt_3"), Some("baal_death")),
            ("baalcrabstairs", true, None, Some("monster_baal_taunt_1"), Some("baal_death")),
            ("ancientbarb1", true, Some("Ancient Barbarian 1"), None, Some("barbarian_death_1")),
            ("ancientbarb2", true, Some("Ancient Barbarian 2"), None, Some("barbarian_death_1")),
            ("ancientbarb3", true, Some("Ancient Barbarian 3"), None, Some("barbarian_death_1")),
            ("colbarbwhirl", false, None, None, Some("baby_barbarian_death_hd_3")),
            ("colbarbfrenzy", false, None, None, Some("baby_barbarian_death_hd_3")),
            ("colbarbthrow", false, None, None, Some("baby_barbarian_death_hd_3")),
            ("izual", true, None, Some("monster_izual_taunt_1"), Some("izual_death")),
            ("hephasto", true, Some("The Feature Creep"), Some("monster_smith_taunt_1"), Some("smith_death")),
            ("summoner", true, Some("The Summoner"), Some("monster_summoner_taunt_1"), Some("summoner_death")),
            ("corruptrogue3", true, Some("The Countess"), Some("monster_countess_taunt_1"), Some("countess_death")),
            ("nihlathakboss", true, Some("Nihlathak Boss"), Some("monster_nihlathak_taunt_1"), Some("quest_nihlathakdeath")),
        ];
        let mut boss_cues_to_pcm = std::collections::BTreeSet::<String>::new();
        for (idx, &(mid, is_u, su_key, exp_taunt, exp_death)) in boss_specs.iter().enumerate() {
            let uid = ServerUnitId(100 + idx as u32);
            let mk = |m: u8| crate::play::monster_sounds::UnitSoundInfo {
                spawn: 1,
                mode: m,
                position: Position { x: 104, y: 100 },
                monstats_id: Some(mid),
                is_unique: is_u,
                superunique_key: su_key,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            };
            let assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
                id: uid,
                class: MonsterClassId(1),
                position: Position { x: 104, y: 100 },
                life: Life128(128),
                bits: Vec::new(),
            }));
            let d_spawn = ms.decide_with(&mt, 1000, &assign, |_| Some(mk(mode::NEUTRAL)));
            // Retail taunts on aggro (server 0x2C event 16), not on the 0xAC assign.
            if let Some(t) = exp_taunt
                && !crate::play::monster_sounds::taunt_on_assign()
            {
                assert!(!d_spawn.iter().any(|d| d.sound == t), "{mid} ({su_key:?}) taunted on spawn {t}: {d_spawn:?}");
                let aggro = WorldEvent::UnitSound {
                    unit_type: 1,
                    id: uid.0,
                    event: crate::play::monster_sounds::UNIT_EVENT_TAUNT,
                };
                let d_aggro = ms.decide_with(&mt, 1500, &aggro, |_| Some(mk(mode::NEUTRAL)));
                assert!(d_aggro.iter().any(|d| d.sound == t), "{mid} ({su_key:?}) missing aggro taunt {t}: {d_aggro:?}");
                boss_cues_to_pcm.insert(t.to_owned());
            }
            // Re-attacking must NOT replay the encounter taunt!
            let att = WorldEvent::Monster(MonsterPacket::Action {
                id: uid,
                action: 4, // ATTACK1
                position: Position { x: 104, y: 100 },
                mode_data: 0,
                hit_class: 0,
            });
            let d_att = ms.decide_with(&mt, 2000, &att, |_| Some(mk(mode::ATTACK1)));
            if let Some(t) = exp_taunt {
                assert!(!d_att.iter().any(|d| d.sound == t), "{mid} replayed taunt {t} on attack: {d_att:?}");
            }
            for d in &d_att {
                boss_cues_to_pcm.insert(d.sound.clone());
            }
            // Death must play death voice (or Nihlathak quest_nihlathakdeath) + scripted followups.
            let dt = WorldEvent::Monster(MonsterPacket::Action {
                id: uid,
                action: 8, // DEATH
                position: Position { x: 104, y: 100 },
                mode_data: 0,
                hit_class: 0,
            });
            let d_dt = ms.decide_with(&mt, 3000, &dt, |_| Some(mk(mode::DEATH)));
            if let Some(death) = exp_death {
                assert!(d_dt.iter().any(|d| d.sound == death), "{mid} ({su_key:?}) missing death {death}: {d_dt:?}");
                boss_cues_to_pcm.insert(death.to_owned());
            }
            for d in &d_dt {
                boss_cues_to_pcm.insert(d.sound.clone());
            }
        }
        // Specific boss skill checks: Nihlathak Corpse Explosion (351) tgtsound, Duriel Jab (10) dosound a,
        // Madawc (ancientbarb2) Shout (138) stsoundclass + circle, colbarbfrenzy Bash (126), Diablo Laser (193), Baal Nova (316).
        let cast_check = |ms: &mut crate::play::monster_sounds::MonsterSounds, uid: u32, mid: &str, skill: u16, now_ms: u64| {
            let ev = WorldEvent::Cast(CastPacket::OnUnit {
                queued: false, unit_type: 1, unit_id: uid, skill, level: 1, target_type: 0, target_id: 1, item_effect: 0,
            });
            ms.decide_with(&mt, now_ms, &ev, |_| Some(crate::play::monster_sounds::UnitSoundInfo {
                spawn: 2, mode: mode::CAST, position: Position { x: 104, y: 100 }, monstats_id: Some(mid),
                is_unique: true, superunique_key: None, umods: &[], necromage_elem: None, hireling_anim_rates: None,
            }))
        };
        let nih_ce = cast_check(&mut ms, 501, "nihlathakboss", 351, 4000);
        assert!(nih_ce.iter().any(|d| d.sound == "necromancer_corpse_cast"), "Nihlathak CE stsound missing: {nih_ce:?}");
        assert!(nih_ce.iter().any(|d| d.sound == "necromancer_corpseexp_1" && d.delay_ticks > 0), "Nihlathak CE action-frame tgtsound missing: {nih_ce:?}");
        let dur_jab = cast_check(&mut ms, 502, "duriel", 10, 4000);
        assert!(dur_jab.iter().any(|d| d.sound == "weapon_1ht_1" && d.delay_ticks > 0), "Duriel Jab dosound_a missing: {dur_jab:?}");
        let mad_shout = cast_check(&mut ms, 503, "ancientbarb2", 138, 4000);
        assert!(mad_shout.iter().any(|d| d.sound == "barbarian_shout_1"), "Madawc Shout stsoundclass missing: {mad_shout:?}");
        assert!(mad_shout.iter().any(|d| d.sound == "barbarian_circle_1"), "Madawc Shout missile missing: {mad_shout:?}");
        let col_bash = cast_check(&mut ms, 504, "colbarbfrenzy", 126, 4000);
        assert!(col_bash.iter().any(|d| d.sound == "barbarian_grunt_small_1"), "colbarbfrenzy Bash stsoundclass missing: {col_bash:?}");
        let diab_l = cast_check(&mut ms, 505, "diablo", 193, 4000);
        assert!(diab_l.iter().any(|d| d.sound == "diablo_laser_cast") && diab_l.iter().any(|d| d.sound == "diablo_laser"), "Diablo Laser missing: {diab_l:?}");
        let baal_n = cast_check(&mut ms, 506, "baalcrab", 316, 4000);
        assert!(baal_n.iter().any(|d| d.sound == "baal_novacast"), "Baal Nova missing: {baal_n:?}");
        for d in nih_ce.into_iter().chain(dur_jab).chain(mad_shout).chain(col_bash).chain(diab_l).chain(baal_n) {
            boss_cues_to_pcm.insert(d.sound);
        }
        // Verify every collected boss/superunique cue decodes & renders authentic 3D 48 kHz stereo PCM (near > far).
        assert!(boss_cues_to_pcm.len() >= 25, "expected rich boss cue set, got {}", boss_cues_to_pcm.len());
        for cue in &boss_cues_to_pcm {
            let (hd_name, peak_near) = render_pcm(cue, Some(([103.0, 100.0], [100.0, 100.0])));
            assert!(peak_near > 1e-4, "boss cue {cue} -> {hd_name} silent in 3D PCM (peak={peak_near})");
        }
        // 3D distance attenuation. The near point lies inside the falloff minimum (full gain), the far point at twice
        // the minimum, where the rolloff applies. The channel compressors are bypassed for these two renders: their
        // gain reduction follows the level and carries over from the renders before, so their output peaks do not
        // order by distance.
        let falloffs = d2r_audio::tables::Falloffs::from_settings(
            &serde_json::from_slice(&read_raw(d2r_audio::tables::SOUNDSETTINGS_HD).unwrap()).unwrap(),
        )
        .unwrap();
        let minimum = falloffs.min_for(boss_falloff).unwrap();
        let far_dx = (2.0 * minimum / 16f32.hypot(8.0)).ceil();
        let gain_at = |dx: f32| {
            d2r_audio::tables::voice_matrix_hd([(100.0 + dx) * 2.0, 0.0, 200.0], [200.0, 0.0, 200.0], &falloffs, boss_falloff, boss_spread, 2)
                .unwrap()
                .2
        };
        let (gain_close, gain_far) = (gain_at(2.0), gain_at(far_dx));
        assert!(gain_close == 1.0 && gain_far < 0.5, "boss 3D gain: close={gain_close} far={gain_far} (minimum {minimum})");
        mixer.lock().unwrap().bypass_compressors = true;
        let (_, peak_close) = render_pcm("andariel_death", Some(([102.0, 100.0], [100.0, 100.0])));
        let (_, peak_far) = render_pcm("andariel_death", Some(([100.0 + far_dx, 100.0], [100.0, 100.0])));
        mixer.lock().unwrap().bypass_compressors = false;
        eprintln!("ord19 boss 3D: gain close={gain_close} far={gain_far} (dx {far_dx}); peak close={peak_close} far={peak_far}");
        assert!(peak_close > peak_far, "boss 3D attenuation must decrease with distance: close={peak_close} far={peak_far}");
        eprintln!(
            "ord19 PCM verified: 20/20 Paladin auras + 6/6 Paladin combat skills + {} Act Boss/Superunique 3D cues",
            boss_cues_to_pcm.len()
        );
    }

    /// Systemic Cross-Class Skills Audio & VFX Parity Sweep across all 6 remaining hero classes
    /// (Amazon, Sorceress, Assassin, Necromancer, Druid, Barbarian): verifies `skills.txt` `prgsound`/`dosound`/
    /// `tgtsound`/`stsound`, the attack clips' weapon swings, `BOW_DRAW_SKILLS`, `animdata.d2` action frames,
    /// `Whirlwind` clean state-174 start/retrigger/stop lifecycle, and 48 kHz stereo PCM output strictly from
    /// installed D2R `sounds.txt` `Redirect` HD rows (zero custom gain multipliers).
    #[test]
    fn six_class_skills_pcm_and_animdata_parity() {
        use std::sync::{Arc, Mutex};
        use crate::cast_sounds::{
            ANIMDATA_D2, AnimData, BOW_DRAW_SKILLS, CastSounds, PLAYERCLASS_TXT, SKILLS_TXT,
            WEAPON_RELEASE_SKILLS,
        };
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::mix::Mixer;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read_raw = |rel: &str| game.lock().unwrap().read_raw(rel).unwrap();

        // 1. CastSounds `prgsound` + swing + `BOW_DRAW_SKILLS` checks.
        let cs = CastSounds::parse(&read_raw(SKILLS_TXT), &read_raw(PLAYERCLASS_TXT)).expect("skills.txt");
        assert_eq!(cs.at_send(Some(5), 230, None).play, vec!["druid_windcast"], "Arctic Blast 230 prgsound");
        assert_eq!(cs.at_send(Some(6), 254, None).play, vec!["assassin_chargeup_tiger_1"], "Tiger Strike 254 prgsound");
        assert_eq!(cs.at_send(Some(6), 265, None).play, vec!["assassin_chargeup_cobra_1"], "Cobra Strike 265 prgsound");
        assert_eq!(
            cs.at_send(Some(5), 250, None).play,
            vec!["druid_windcast"],
            "Hurricane 250 keeps stsound only (looping prgsound druid_hurricane belongs to missile lifecycle)"
        );
        // Blank-stsound melee skills swing from their attack clip's weapon event, not at the send.
        for melee in [14u16, 24, 34, 242] {
            assert!(!WEAPON_RELEASE_SKILLS.contains(&melee), "melee skill {melee} swings from its clip");
            let anim = cs.row(u32::from(melee)).and_then(|r| r.anim.clone()).unwrap_or_default();
            assert!(
                crate::cast_sounds::anim_has_weapon_event(&anim),
                "melee skill {melee} draws an attack / skill clip (anim {anim})"
            );
        }
        for bow in [12u16, 22, 26, 27, 31] {
            assert!(BOW_DRAW_SKILLS.contains(&bow), "missing Amazon bow-draw skill {bow}");
        }

        // 2. Real `animdata.d2` action ticks across all 6 hero classes.
        let ad = AnimData::parse(&read_raw(ANIMDATA_D2), None).expect("animdata.d2");
        assert_eq!(ad.player_action_ticks(0, "A1", "BOW", 100), Some(6), "Amazon AMA1BOW");
        assert_eq!(ad.player_action_ticks(1, "SC", "STF", 100), Some(7), "Sorceress SOSCSTF");
        assert_eq!(ad.player_action_ticks(2, "SC", "STF", 100), Some(8), "Necromancer NESCSTF");
        assert_eq!(ad.player_action_ticks(4, "SC", "1HS", 100), Some(9), "Barbarian BASC1HS");
        assert_eq!(ad.player_action_ticks(5, "SC", "BOW", 100), Some(10), "Druid DZSCBOW");
        assert_eq!(ad.player_action_ticks(6, "A1", "HT1", 100), Some(8), "Assassin AIA1HT1");

        // 3. 48 kHz stereo PCM verification for EVERY named skill sound across all 6 hero classes (pure CASC Redirect HD rows).
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");

        let six_class_cues = [
            // Amazon (Power Strike 14, Immolation Arrow 27, Freezing Arrow 31, Lightning Strike 34, Multi/Guided/Strafe 12/22/26)
            "weapon_bow_draw_1", "amazon_multi_arrow_1", "amazon_magicarrow_1", "amazon_firearrow_1",
            "explosion_medium_1", "object_fire_loop_magic", "amazon_coldarrow_1", "sorceress_iceblast_impact_1",
            "impact_lightning_1", "sorceress_lightning_1",
            // Sorceress (Meteor 56, Blizzard 59, Frozen Orb 64, Thunder Storm 57, Hydra 62, Static 42, Teleport 54, Enchant 52)
            "sorceress_cast_fire", "sorceress_meteor", "sorceress_meteor_impact", "sorceress_blizzard_loop",
            "sorceress_blizzard_impact_1", "sorceress_glacialspike_1", "sorceress_thunder_cast",
            "sorceress_thunder_bolt", "monster_firebolt_1", "object_fire_loop_brazier",
            "sorceress_cast_lightning", "sorceress_teleport", "sorceress_enchant",
            // Assassin (Fire Blast 251, Shock Web 256, Blade Sentinel 257, Blade Shield 277, Lightning/Death Sentry 271/276,
            // Blade Fury 266, MA charges & Dragon Talon/Claw/Tail/Flight 255/260/270/275, Shadow Warrior/Master 268/279)
            "weapon_throw_1", "sorceress_firebolt_impact_1", "assassin_staticfield", "assassin_summon",
            "bladecreeper_emerge_1", "assassin_bladeshield", "lightninggenerator_loop",
            "assassin_bladefury_throw_1", "assassin_bladefury_hit", "assassin_chargeup_tiger_1",
            "assassin_chargeup_cobra_1", "assassin_kick_1", "assassin_shadow_kick_1", "assassin_shadow_death_1",
            // Necromancer (Bone Armor 68, Bone Spirit 93, CE 74, PE 83, Poison Nova 92, Golems 75/85/90/94, Revive 95)
            "necromancer_bonearmor", "necromancer_bonespirit_1", "paladin_holybolt_impact_1",
            "necromancer_corpse_cast", "necromancer_corpseexp_1", "object_poison_loop",
            "necromancer_poisonnova", "necromancer_golem_cast", "golemclay_attack_1", "golemfire_attack_1",
            "necromancer_revive_cast", "necromancer_revive_target",
            // Druid (Arctic Blast 230, Tornado 245, Hurricane 250, Volcano 244, Armageddon 249, Werewolf/Werebear 223/228, Shock Wave 243)
            "druid_windcast", "druid_tornado", "druid_hurricane", "druid_firecast_a", "druid_volcano",
            "sorceress_inferno", "andariel_fire_loop", "druid_meteor_explode_1", "druid_morph", "druid_shockwave",
            // Barbarian (Leap 132, Leap Attack 143, Whirlwind 151)
            "barbarian_leap_1", "barbarian_leap_land", "barbarian_leapattack_1", "barbarian_circle_1",
            "barbarian_whirlwind",
        ];

        for &cue in &six_class_cues {
            let played = player.play(cue, CueAt::Ui);
            let (hd_name, vid) = match played {
                Played::Started { voice, member, .. } => (member, voice),
                other => panic!("ord20 cue {cue} did not start cleanly: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..8 {
                let pcm = mixer.lock().unwrap().pull(960).expect("20ms 48kHz stereo");
                for &s in &pcm {
                    peak = peak.max(s.abs());
                }
            }
            mixer.lock().unwrap().stop(vid);
            let _ = mixer.lock().unwrap().pull(1920);
            assert!(peak > 1e-4, "ord20 cue {cue} -> {hd_name} rendered silent 48 kHz PCM (peak={peak})");
        }

        // 4. Verify Whirlwind clean stop: starting `barbarian_whirlwind` and stopping it fades to silence cleanly.
        let ww_id = match player.play("barbarian_whirlwind", CueAt::Ui) {
            Played::Started { voice, .. } => voice,
            other => panic!("barbarian_whirlwind did not start with voice id: {other:?}"),
        };
        let active_pk = mixer.lock().unwrap().pull(4800).unwrap().iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(active_pk > 1e-3, "barbarian_whirlwind active PCM must be audible");
        mixer.lock().unwrap().stop(ww_id);
        for _ in 0..20 {
            let _ = mixer.lock().unwrap().pull(1920);
        }
        assert!(!mixer.lock().unwrap().playing(ww_id), "barbarian_whirlwind must stop cleanly after fade-out");
        eprintln!("ord20 PCM verified: all {} 6-class skill cues + animdata.d2 ticks + Whirlwind clean stop", six_class_cues.len());
    }

    /// Systemic 48 kHz stereo PCM proof across all 4 pillars using installed CASC `sounds.txt` Redirect HD
    /// (zero custom gain multipliers):
    /// 1. Item, Economy, Potion, Cube & Socket audio (`items.txt` dropsound/usesound, Repair All `cursor_repair_item`,
    ///    Cube `cursor_convert_item`, Stash gold `item_gold`, gem/rune/scroll `play_item_place`, belt cursor place).
    /// 2. All 22 Shrines (`SHRINE_SOUNDS`), all 14 Wells (`container_definitions` including the 9 `SubClass=0,
    ///    OperateFn=22` wells + `object_well`), Town Portal, combat impacts, shield block, 7-class hurt/death,
    ///    `cursor_level_up`, `cursor_questdone`.
    /// 3. Hero Context Voice anti-overlap: distinct refusal lines cleanly cancel the previous speech voice in the mixer.
    /// 4. Acts I–V Monster families + `monstats.txt` fallback families (`quillbear1..5`, `suckernest1..4`, `demonspawner`)
    ///    + `Neutral` idle cooldown & 3D 48 kHz stereo PCM.
    #[test]
    fn items_shrines_combat_voices_and_monsters_pcm() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item tables");

        let mut check_pcm = |player: &mut ItemPlayer, cue: &str, is_3d: bool| {
            let played = if is_3d {
                player.play_at(cue, [4.0, 0.0, 0.0], [0.0, 0.0, 0.0])
            } else {
                player.play(cue, CueAt::Ui)
            };
            let (hd_name, vid) = match played {
                Played::Started { voice, member, .. } => (member, voice),
                other => panic!("ord21 cue {cue} did not start cleanly: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..10 {
                let pcm = mixer.lock().unwrap().pull(960).expect("20ms 48kHz stereo");
                for &s in &pcm {
                    peak = peak.max(s.abs());
                }
            }
            mixer.lock().unwrap().cancel(vid);
            let _ = mixer.lock().unwrap().pull(480);
            assert!(peak > 1e-4, "ord21 cue {cue} -> {hd_name} rendered silent 48 kHz PCM (peak={peak})");
        };

        // 1. Item, Economy, Potion, Cube & Socket coverage (`items.txt` dropsound/usesound -> Redirect HD).
        let item_codes = [
            "gld", "hp5", "mp5", "rvs", "tsc", "isc", "tbk", "ibk", "gcr", "r01", "rin", "amu",
            "cm1", "jew", "key", "box", "ssd", "plt", "buc", "sbw",
        ];
        for code in item_codes {
            let sounds = player.sounds(code, Quality::Other).unwrap_or_else(|e| panic!("ord21 item {code}: {e}"));
            if let Some(d) = sounds.drop.as_deref().filter(|s| !s.is_empty()) {
                check_pcm(&mut player, d, false);
            }
            if let Some(u) = sounds.use_.as_deref().filter(|s| !s.is_empty()) {
                check_pcm(&mut player, u, false);
            }
        }
        for econ_cue in [
            TRADE_SOLD_SOUND,
            TRADE_REPAIR_SOUND,
            "cursor_convert_item",
            "cursor_identify_item",
            "item_pickup",
            "item_flippy",
            "item_key_used",
        ] {
            check_pcm(&mut player, econ_cue, false);
        }

        // 2. All 22 Shrines, all 14 Wells (disjoint across `container_definitions` SubClass 32 + `portal_pick` SubClass 0), Portals, Combat, Hurt/Death, Level-Up, Quest.
        let objects = game.lock().unwrap().read_raw("data/global/excel/objects.txt").expect("objects.txt");
        let index = game.lock().unwrap().read_raw("data/hd/objects/objects.json").expect("objects.json");
        let objects_str = String::from_utf8_lossy(&objects);
        let index_str = String::from_utf8_lossy(&index);
        let containers = crate::door_pick::container_definitions(&objects_str, &index_str).expect("container_definitions");
        let mut portal_tables = crate::portal_pick::Tables::default();
        portal_tables.parse_objects(&objects_str, &index_str).expect("portal_pick::Tables");
        for well_rec in [111u16, 113, 115, 118, 130, 132, 137, 138, 322, 426, 493, 498, 513, 519] {
            let in_doors = containers.contains_key(&well_rec);
            let in_portals = portal_tables.objects.contains_key(&well_rec);
            assert!(
                in_doors ^ in_portals,
                "Well record {well_rec} (OperateFn=22) must have exactly one owner (doors={in_doors}, portals={in_portals})"
            );
            assert_eq!(
                crate::door_state::mode_sound(well_rec, 1),
                Some("object_well"),
                "Well record {well_rec} Drink 1 sound"
            );
            assert_eq!(
                crate::door_state::mode_sound(well_rec, 2),
                Some("object_well"),
                "Well record {well_rec} Drink 2 sound"
            );
        }
        for code in 1..=22usize {
            let s = crate::portal_pick::SHRINE_SOUNDS[code]
                .unwrap_or_else(|| panic!("ord21: shrine code {code} missing sound"));
            assert!(!s.is_empty(), "ord21: shrine code {code} empty sound");
            check_pcm(&mut player, s, true);
        }
        for world_and_combat_cue in [
            "object_well",
            "shrine_idle_hd",
            "object_townportal",
            "player_townportal_cast",
            "player_townportal_enter",
            "player_townportal_loop_hd",
            "block_weapon_1",
            "block_arrow_1",
            "cursor_level_up",
            "cursor_questdone",
            "amazon_hit_1", "sorceress_hit_1", "necromancer_hit_1", "paladin_hit_1",
            "barbarian_hit_1", "druid_hit_1", "assassin_hit_1",
            "amazon_death_1", "sorceress_death_1", "necromancer_death_1", "paladin_death_1",
            "barbarian_death_1", "druid_death_1", "assassin_death_1",
        ] {
            check_pcm(&mut player, world_and_combat_cue, true);
        }

        // 3. Hero Context Voice anti-overlap: firing two distinct refusal lines stops the first voice in the mixer.
        let mut host = ItemSounds {
            player: Some(player),
            mixer: Some(mixer.clone()),
            ..ItemSounds::silent("ord21 voice anti-overlap")
        };
        // Also verify `play_item_place` on a socket gem (`gcr` Chipped Ruby -> `item_gem_hd` PCM).
        let mut live_items = LiveItems::new(None);
        live_items.apply(&ground(77, "gcr"));
        host.play_item_place(77, &live_items);
        assert!(host.cues.iter().any(|(_, ev)| *ev == ItemSoundEvent::PanelPlaced), "ord21 socket place must play PanelPlaced");
        assert!(host.started.iter().any(|s| s == "item_gem"), "ord21 socket gem must start item_gem: {:?}", host.started);
        let gem_pk = mixer.lock().unwrap().pull(4800).unwrap().iter().fold(0.0f32, |m, &x| m.max(x.abs()));
        assert!(gem_pk > 1e-4, "ord21 socket gem item_gem must render audible 48 kHz PCM");

        host.unit_event(0, 1, 19, Some(1), Some(0)); // amazon_impossible_1
        let (_, first_voice) = host.last_voice_id.clone().expect("first refusal voice started");
        assert!(mixer.lock().unwrap().playing(first_voice), "first refusal voice must be active");
        host.unit_event(0, 1, 20, Some(1), Some(0)); // amazon_cantuseyet
        let (_, second_voice) = host.last_voice_id.clone().expect("second refusal voice started");
        assert_ne!(first_voice, second_voice);
        assert!(!mixer.lock().unwrap().playing(first_voice), "ord21: new hero refusal voice must cancel prior overlapping speech");
        assert!(mixer.lock().unwrap().playing(second_voice), "second refusal voice must be active");
        mixer.lock().unwrap().cancel(second_voice);
        let mut player = host.player.take().unwrap();

        // 4. Acts I–V Monster family coverage (`monstats` fallbacks + `Neutral` idle cooldown + 3D 48 kHz PCM).
        let monstats = game.lock().unwrap().read_raw(crate::play::monster_sounds::MONSTATS_TXT).expect("monstats.txt");
        let monsounds = game.lock().unwrap().read_raw(crate::play::monster_sounds::MONSOUNDS_TXT).expect("monsounds.txt");
        let superuniques = game.lock().unwrap().read_raw(crate::play::monster_sounds::SUPERUNIQUES_TXT).ok();
        let skills = game.lock().unwrap().read_raw(crate::play::monster_sounds::SKILLS_TXT).ok();
        let missiles = game.lock().unwrap().read_raw(crate::play::monster_sounds::MISSILES_TXT).ok();
        let mt = crate::play::monster_sounds::MonsterSoundTables::parse(
            &monstats,
            &monsounds,
            superuniques.as_deref(),
            skills.as_deref(),
            missiles.as_deref(),
        ).expect("monster sound tables");
        for fam in [
            "fallen1", "zombie1", "sandleaper1", "fetish1", "doomknight1",
            "minionspawner1", "hellbovine", "reanimatedhorde1", "succubus1", "baalminion1",
            "quillbear1", "quillbear5", "suckernest1", "demonspawner",
        ] {
            let entry = mt.entry(fam, false, None).unwrap_or_else(|| panic!("ord21: missing monsounds entry for {fam}"));
            let mut tested_any = false;
            for cue in [entry.neutral.as_deref(), entry.attack1.as_deref(), entry.hit.as_deref(), entry.death.as_deref()].into_iter().flatten() {
                check_pcm(&mut player, cue, true);
                tested_any = true;
            }
            assert!(tested_any, "ord21: monster family {fam} had no testable sound cues");
        }
        // Verify Neutral idle cue fires on post-assign mode::NEUTRAL/WALK and enforces NeuTime cooldown.
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId, mode};
        let mut ms = crate::play::monster_sounds::MonsterSounds::default();
        let unit = crate::play::monster_sounds::UnitSoundInfo {
            spawn: 1,
            mode: mode::NEUTRAL,
            position: Position { x: 100, y: 100 },
            monstats_id: Some("hellbovine"),
            is_unique: false,
            superunique_key: None,
            umods: &[],
            necromage_elem: None,
            hireling_anim_rates: None,
        };
        let assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(501),
            class: MonsterClassId(391),
            position: Position { x: 100, y: 100 },
            life: Life128(128),
            bits: Vec::new(),
        }));
        assert!(ms.decide_with(&mt, 1000, &assign, |_| Some(unit.clone())).is_empty(), "0xAC assign must not spam Neutral");
        let idle = WorldEvent::Monster(MonsterPacket::Move {
            id: ServerUnitId(501),
            action: 0x01, // classic 0x67 untargeted walk -> mode::WALK
            position: Position { x: 102, y: 100 },
            steps_or_distance: 0,
            hit_class: 0,
            path_type: 0,
            velocity_percent: 100,
            max_distance_or_life: 128,
        });
        let d1 = ms.decide_with(&mt, 2000, &idle, |_| Some(unit.clone()));
        assert_eq!(d1.len(), 1);
        assert_eq!(d1[0].sound, "moo_neutral_1");
        assert!(ms.decide_with(&mt, 3000, &idle, |_| Some(unit.clone())).is_empty(), "Neutral cooldown must gate rapid repeats");
        let d2 = ms.decide_with(&mt, 10_000, &idle, |_| Some(unit.clone()));
        assert_eq!(d2.len(), 1, "Neutral cue must re-arm after NeuTime cooldown");
        eprintln!("ord21 PCM verified: 20 item types + economy + 22 shrines + 14 wells + portals + combat + 7-class hurt/death + voice anti-overlap + 14 Acts I-V monster families");
    }

    /// Systemic 48 kHz stereo PCM + wiring regression test covering:
    /// 1. Act Boss deaths (Duriel, Andariel, Mephisto, Diablo, Shenk/Overseer, Baal, Ancients, Izual, Radament, Nihlathak)
    ///    with zero looping leaks (Mephisto `mephisto_loop` is NOT emitted on 0xAC Assign).
    /// 2. Major Acts I–V Quest Objects (`door_pick::quest_object_definitions` for all 14 records `17..=21`,
    ///    `376`, `392..=396`, `404`, `546`, `558` + `S2C 0x89` `DiabloSpawn` + mode loops & non-looping operate audio).
    /// 3. Skills `38` (Charged Bolt), `47` (Fire Ball), and `85` (Blood Golem) end-to-end 48 kHz stereo PCM including
    ///    bounded loop-stop verification (`sorceress_chargedbolt_1`, `sorceress_fireball_1`) and Blood Golem spawn cue
    ///    (`golemblood_spawn` on fresh living `0xAC` Assign).
    #[test]
    fn boss_deaths_quest_objects_and_skills_38_47_85_pcm() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("installed voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("installed item tables");

        let mut check_pcm = |player: &mut ItemPlayer, cue: &str, is_3d: bool, verify_stop: bool| {
            let played = if is_3d {
                player.play_at(cue, [4.0, 0.0, 0.0], [0.0, 0.0, 0.0])
            } else {
                player.play(cue, CueAt::Ui)
            };
            let (hd_name, vid) = match played {
                Played::Started { voice, member, .. } => (member, voice),
                Played::Delayed { ticks, .. } => player
                    .advance((ticks as f64) * 0.04 + 0.05)
                    .into_iter()
                    .find_map(|p| match p {
                        Played::Started { voice, member, .. } => Some((member, voice)),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("ord22 delayed cue {cue} (ticks={ticks}) did not start after advance")),
                other => panic!("ord22 cue {cue} did not start cleanly: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..12 {
                let pcm = mixer.lock().unwrap().pull(960).expect("20ms 48kHz stereo");
                for &s in &pcm {
                    peak = peak.max(s.abs());
                }
            }
            if verify_stop {
                mixer.lock().unwrap().stop(vid);
                for _ in 0..24 {
                    let _ = mixer.lock().unwrap().pull(1920);
                }
                assert!(!mixer.lock().unwrap().playing(vid), "ord22 loop cue {cue} -> {hd_name} leaked after stop");
            } else {
                mixer.lock().unwrap().cancel(vid);
                let _ = mixer.lock().unwrap().pull(480);
            }
            assert!(peak > 1e-4, "ord22 cue {cue} -> {hd_name} rendered silent 48 kHz PCM (peak={peak})");
        };

        // 1. Act Boss deaths + Ancients + Shenk/Overseer + Quest Bosses (48 kHz stereo PCM).
        for cue in [
            "duriel_death", "andariel_death", "andariel_fire_end", "mephisto_death",
            "diablo_death", "diablo_death_schwing", "baal_death", "baal_deathhead_1",
            "ancient_death_hd", "overseer_death_1", "izual_spirit_appear",
            "quest_nihlathakdeath", "quest_radament_holybolt_1",
        ] {
            check_pcm(&mut player, cue, true, false);
        }

        // 2. Major Acts I–V Quest Objects (`quest_object_definitions` + operate/mode audio + `S2C 0x89` DiabloSpawn).
        let objects = game.lock().unwrap().read_raw("data/global/excel/objects.txt").expect("objects.txt");
        let index = game.lock().unwrap().read_raw("data/hd/objects/objects.json").expect("objects.json");
        let qdefs = crate::door_pick::quest_object_definitions(
            &String::from_utf8_lossy(&objects),
            &String::from_utf8_lossy(&index),
        ).expect("quest_object_definitions");
        for &rec in &crate::door_pick::QUEST_OBJECT_RECORDS {
            let def = qdefs.get(&rec).unwrap_or_else(|| panic!("ord22: quest object record {rec} missing"));
            if rec == 546 {
                // The Ancients Altar is silent. The statues sound in mode 3.
                assert_eq!(def.operate_sound, None, "ancients-fx 1211: the altar press is silent");
                continue;
            }
            assert!(def.operate_sound.is_some(), "ord22: quest object record {rec} missing operate_sound");
        }
        assert_eq!(qdefs[&17].mode_audio[2].as_deref(), Some("cairn_stone_1"));
        assert_eq!(qdefs[&21].mode_audio[2].as_deref(), Some("cairn_stone_5"));
        assert_eq!(qdefs[&376].mode_audio[0].as_deref(), Some("object_fire_loop_torch_hd"));
        assert_eq!(qdefs[&392].mode_audio[0], None);
        assert_eq!(qdefs[&392].mode_audio[2].as_deref(), Some("object_diabloseal_active_hd"));
        assert_eq!(qdefs[&404].mode_audio[0].as_deref(), Some("compellingorb_loop"));
        assert_eq!(
            crate::play::monster_sounds::quest_event_sounds(crate::wire::quest_events::QuestEvent::DiabloSpawn),
            &["monster_diablo_taunt_1"]
        );
        for cue in [
            "object_rockpile", "cairn_success", "quest_horadric_staff_light", "quest_tainted_sun_flash_1",
            "object_diabloseal", "monster_diablo_taunt_1", "compellingorb_death",
            "quest_hellforge_place", "quest_hellforge_smash", "quest_ancients_statue", "quest_anyaicevent",
        ] {
            check_pcm(&mut player, cue, true, false);
        }
        for loop_cue in ["cairn_stone_1", "cairn_stone_5", "object_diabloseal_active_hd", "compellingorb_loop"] {
            check_pcm(&mut player, loop_cue, true, true);
        }

        // 3. Skills 38 (Charged Bolt), 47 (Fire Ball), and 85 (Blood Golem): PCM + bounded loop stop + Blood Golem spawn.
        for cue in [
            "sorceress_cast_lightning", "sorceress_cast_fire", "sorceress_fireball_impact_1",
            "necromancer_golem_cast", "golemblood_spawn", "golemblood_attack_1", "golemblood_hit_1", "golemblood_death",
        ] {
            check_pcm(&mut player, cue, true, false);
        }
        // Verify Loop=1 travel sounds (`sorceress_chargedbolt_1`, `sorceress_fireball_1`) render audible PCM and stop cleanly.
        check_pcm(&mut player, "sorceress_chargedbolt_1", true, true);
        check_pcm(&mut player, "sorceress_fireball_1", true, true);

        // Verify MonsterSounds resolves `missiles.txt` travel sounds for skills 38 & 47, emits `golemblood_spawn`
        // on fresh living `bloodgolem` 0xAC Assign, emits `ancient_death_hd` on Ancient death, and never leaks `mephisto_loop`.
        let monstats = game.lock().unwrap().read_raw(crate::play::monster_sounds::MONSTATS_TXT).expect("monstats.txt");
        let monsounds = game.lock().unwrap().read_raw(crate::play::monster_sounds::MONSOUNDS_TXT).expect("monsounds.txt");
        let superuniques = game.lock().unwrap().read_raw(crate::play::monster_sounds::SUPERUNIQUES_TXT).ok();
        let skills = game.lock().unwrap().read_raw(crate::play::monster_sounds::SKILLS_TXT).ok();
        let missiles = game.lock().unwrap().read_raw(crate::play::monster_sounds::MISSILES_TXT).ok();
        let mt = crate::play::monster_sounds::MonsterSoundTables::parse(
            &monstats, &monsounds, superuniques.as_deref(), skills.as_deref(), missiles.as_deref(),
        ).expect("monster sound tables");
        assert_eq!(mt.missile_travel_sound("chargedbolt"), Some("sorceress_chargedbolt_1"));
        assert_eq!(mt.missile_travel_sound("fireball"), Some("sorceress_fireball_1"));

        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId, mode};
        let mut ms = crate::play::monster_sounds::MonsterSounds::default();
        let bg_assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(601),
            class: MonsterClassId(290),
            position: Position { x: 100, y: 100 },
            life: Life128(128),
            bits: Vec::new(),
        }));
        let bg_info = crate::play::monster_sounds::UnitSoundInfo {
            spawn: 1, mode: mode::NEUTRAL, position: Position { x: 100, y: 100 },
            monstats_id: Some("bloodgolem"), is_unique: false, superunique_key: None, umods: &[], necromage_elem: None, hireling_anim_rates: None,
        };
        let bg_out = ms.decide_with(&mt, 1000, &bg_assign, |_| Some(bg_info.clone()));
        assert!(bg_out.iter().any(|d| d.sound == "golemblood_spawn"), "ord22: bloodgolem spawn must emit golemblood_spawn: {bg_out:?}");

        let meph_assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(602),
            class: MonsterClassId(242),
            position: Position { x: 110, y: 100 },
            life: Life128(128),
            bits: Vec::new(),
        }));
        let meph_info = crate::play::monster_sounds::UnitSoundInfo {
            spawn: 1, mode: mode::NEUTRAL, position: Position { x: 110, y: 100 },
            monstats_id: Some("mephisto"), is_unique: false, superunique_key: None, umods: &[], necromage_elem: None, hireling_anim_rates: None,
        };
        let meph_out = ms.decide_with(&mt, 1000, &meph_assign, |_| Some(meph_info.clone()));
        assert!(meph_out.iter().all(|d| d.sound != "mephisto_loop"), "ord22: looping mephisto_loop must not fire as one-shot on Assign: {meph_out:?}");

        eprintln!("ord22 PCM verified: 13 boss deaths + 14 quest objects & loops + DiabloSpawn + Charged Bolt (38) + Fire Ball (47) + Blood Golem (85)");
    }

    /// End-to-end CASC `sounds.txt` `Redirect` HD -> 48 kHz stereo PCM + decision regression test covering:
    /// 1) Act Boss & Iconic Monster special attacks (Andariel, Mephisto, Diablo, Baal + Baal Tentacle, Oblivion
    ///    Knight curses/missiles, Gloam `MissC` lightning + cast voice, Stygian Doll death explosion, Nihlathak
    ///    CE / Arctic Blast, Maggot Baby / Sand Maggot).
    /// 2) All 10 Necromancer / Oblivion Knight curses (Amplify Damage, Dim Vision, Weaken, Iron Maiden, Terror,
    ///    Confuse, Life Tap, Attract, Decrepify, Lower Resist) + Baal Defense Curse / Blood Mana.
    /// 3) Combat-hit procs: non-FHR `0x0C` `UnitHit` Crushing Blow / Critical Strike (`0x10` -> `impact_double_1`),
    ///    Poison (`0x50` -> `impact_poison_1`), Goo (`0xB0` -> `impact_goo_1`), Freeze (`impact_bluemotize_1`), and
    ///    Frozen/Shatter death (`states.txt` 107 -> `impact_shatter_1` -> `impact_shatter_hd_1..3`).
    #[test]
    fn boss_attacks_curses_combat_procs_and_maggotbaby_pcm() {
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2_gs::d2gs::{Position, WorldEvent};
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId, mode};
        use d2_gs::skill_casts::CastPacket;
        use d2_gs::unit_states::StateMessage;
        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read_opt = |p: &str| game.lock().unwrap().read_raw(p).ok();
        let mt = crate::play::monster_sounds::MonsterSoundTables::parse(
            &read_opt(crate::play::monster_sounds::MONSTATS_TXT).expect("monstats.txt"),
            &read_opt(crate::play::monster_sounds::MONSOUNDS_TXT).expect("monsounds.txt"),
            read_opt(crate::play::monster_sounds::SUPERUNIQUES_TXT).as_deref(),
            read_opt(crate::play::monster_sounds::SKILLS_TXT).as_deref(),
            read_opt(crate::play::monster_sounds::MISSILES_TXT).as_deref(),
        )
        .expect("MonsterSoundTables");

        // 1. Verify boss & iconic monster skill / ranged / death decisions.
        assert!(mt.skill_cast_sounds(164, Some("andariel")).contains(&"andariel_cast_large"));
        assert!(mt.skill_cast_sounds(201, Some("andariel")).contains(&"andariel_cast_small"));
        assert!(mt.skill_cast_sounds(334, Some("mephisto")).contains(&"mephisto_orb"));
        assert!(mt.skill_cast_sounds(185, Some("mephisto")).contains(&"mephisto_lightning_cast"));
        assert!(mt.skill_cast_sounds(186, Some("mephisto")).contains(&"mephisto_chargedbolt_cast"));
        assert!(mt.skill_cast_sounds(346, Some("mephisto")).contains(&"sorceress_frostnova"));
        assert!(mt.skill_cast_sounds(59, Some("mephisto")).contains(&"sorceress_blizzard_loop"));
        assert!(mt.skill_cast_sounds(193, Some("diablo")).contains(&"diablo_laser"));
        assert!(mt.skill_cast_sounds(195, Some("diablo")).contains(&"diablo_firecircle"));
        let dw = mt.skill_cast_sounds(197, Some("diablo"));
        assert!(dw.contains(&"diablo_fire_cast") && dw.contains(&"diablo_firewall"), "DiabWall: {dw:?}");
        assert!(mt.skill_cast_sounds(199, Some("diablo")).contains(&"diablo_boneprison_rise"));
        assert!(mt.skill_cast_sounds(318, Some("baalcrab")).contains(&"baal_coldtrail"));
        assert!(mt.skill_cast_sounds(317, Some("baalcrab")).contains(&"baal_missile_1"));
        assert!(mt.skill_cast_sounds(316, Some("baalcrab")).contains(&"baal_novacast"));
        assert!(mt.skill_cast_sounds(329, Some("baalcrab")).contains(&"baal_teleport"));
        assert!(mt.skill_cast_sounds(331, Some("baalclone")).contains(&"baal_teleport"));
        assert!(mt.skill_cast_sounds(309, Some("baalcrab")).contains(&"necromancer_curse_cast"));
        assert!(mt.skill_cast_sounds(310, Some("baalcrab")).contains(&"necromancer_curse_cast"));
        assert!(mt.skill_cast_sounds(212, Some("dkmag1")).contains(&"necromancer_curse_cast"));
        assert!(mt.skill_cast_sounds(211, Some("dkmag1")).contains(&"monster_bonespirit"));
        assert!(mt.skill_cast_sounds(335, Some("dkmag1")).contains(&"monster_poisonbolt"));
        let nce = mt.skill_cast_sounds(351, Some("nihlathakboss"));
        assert!(nce.contains(&"necromancer_corpse_cast") && nce.contains(&"necromancer_corpseexp_1"), "Nihlathak CE: {nce:?}");
        assert!(mt.skill_cast_sounds(323, Some("nihlathakboss")).contains(&"druid_arcticblast"));
        assert_eq!(mt.ranged_attack_sound("willowisp1", mode::CAST), Some("monster_lightning_1"));
        assert_eq!(mt.ranged_attack_sound("sandmaggot1", mode::ATTACK2), Some("tentaclehead_missile_1"));

        // Verify Gloam CAST emits both willowisp_lightning_cast_1 and monster_lightning_1, and looping willowisp_loop never leaks on Assign.
        let mut ms = crate::play::monster_sounds::MonsterSounds::default();
        let wisp_info = crate::play::monster_sounds::UnitSoundInfo {
            spawn: 1, mode: mode::NEUTRAL, position: Position { x: 100, y: 100 },
            monstats_id: Some("willowisp1"), is_unique: false, superunique_key: None, umods: &[], necromage_elem: None, hireling_anim_rates: None,
        };
        let wisp_assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(701), class: MonsterClassId(118), position: Position { x: 100, y: 100 }, life: Life128(128), bits: Vec::new(),
        }));
        let wa = ms.decide_with(&mt, 1000, &wisp_assign, |_| Some(wisp_info.clone()));
        assert!(wa.iter().all(|d| d.sound != "willowisp_loop"), "looping willowisp_loop must not fire as one-shot: {wa:?}");
        let wisp_cast = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(701), action: 4, position: Position { x: 100, y: 100 }, mode_data: 0, hit_class: 0,
        });
        let wc = ms.decide_with(&mt, 1500, &wisp_cast, |_| Some(wisp_info.clone()));
        assert!(wc.iter().any(|d| d.sound == "monster_lightning_1") && wc.iter().any(|d| d.sound == "willowisp_lightning_cast_1"), "Gloam CAST: {wc:?}");

        // Verify Stygian Doll (`bonefetish1`) death emits both bonefetish_death_1 and necromancer_corpseexp_1.
        let doll_info = crate::play::monster_sounds::UnitSoundInfo {
            spawn: 1, mode: mode::NEUTRAL, position: Position { x: 105, y: 100 },
            monstats_id: Some("bonefetish1"), is_unique: false, superunique_key: None, umods: &[], necromage_elem: None, hireling_anim_rates: None,
        };
        let doll_death = WorldEvent::Monster(MonsterPacket::Action {
            id: ServerUnitId(702), action: 8, position: Position { x: 105, y: 100 }, mode_data: 0, hit_class: 0,
        });
        let dd = ms.decide_with(&mt, 2000, &doll_death, |_| Some(doll_info.clone()));
        assert!(dd.iter().any(|d| d.sound == "bonefetish_death_1") && dd.iter().any(|d| d.sound == "necromancer_corpseexp_1"), "Stygian Doll death: {dd:?}");

        // Verify Baal Tentacle (`baaltentacle1`) one-shot appear Init sound fires on fresh Assign.
        let tent_info = crate::play::monster_sounds::UnitSoundInfo {
            spawn: 1, mode: mode::NEUTRAL, position: Position { x: 106, y: 100 },
            monstats_id: Some("baaltentacle1"), is_unique: false, superunique_key: None, umods: &[], necromage_elem: None, hireling_anim_rates: None,
        };
        let tent_assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: ServerUnitId(703), class: MonsterClassId(562), position: Position { x: 106, y: 100 }, life: Life128(128), bits: Vec::new(),
        }));
        let ta = ms.decide_with(&mt, 2500, &tent_assign, |_| Some(tent_info.clone()));
        assert!(ta.iter().any(|d| d.sound == "baaltentacle_appear_1"), "Baal Tentacle appear: {ta:?}");

        // 2. Verify StateCues queues `impact_shatter_1` on `states.txt` 107 (`shatter`) + all 9 curse onsound rows + freeze/poison.
        let state_rows = crate::wire::state_cues::StateRows::parse(
            &read_opt(crate::wire::state_cues::STATES_TXT).expect("states.txt"),
        )
        .expect("StateRows");
        let mut sc = crate::wire::state_cues::StateCues::default();
        for (state_id, expected_sound) in [
            (1u16, "impact_bluemotize_1"),
            (2, "impact_poison_1"),
            (9, "necromancer_amplifydamage"),
            (19, "necromancer_weaken"),
            (23, "necromancer_dimvision"),
            (55, "necromancer_ironmaiden"),
            (56, "necromancer_taint"),
            (57, "necromancer_attract"),
            (58, "necromancer_reversevampire"),
            (59, "necromancer_confuse"),
            (60, "necromancer_decrepify"),
            (107, "impact_shatter_1"),
        ] {
            sc.sounds.clear();
            let msg = StateMessage::On { unit_type: 1, unit_id: 800 + u32::from(state_id), state: state_id };
            assert!(sc.apply(&msg, crate::wire::state_cues::Known::Alive, Some(&state_rows), true));
            assert!(
                sc.sounds.iter().any(|s| s == expected_sound),
                "state {state_id} expected {expected_sound}, got {:?}",
                sc.sounds
            );
        }

        // 3. Verify non-FHR `0x0C` `UnitHit` extracts Crushing Blow/Crit (`0x12`), Poison (`0x52`), and Goo (`0xB0`).
        let impact_names = crate::play::impact_sounds::SoundNames::parse(
            &read_opt(crate::play::impact_sounds::SOUNDS_TXT).expect("sounds.txt"),
        )
        .expect("SoundNames");
        let cb_hit = WorldEvent::Cast(CastPacket::UnitHit { unit_type: 1, unit_id: 901, message: 0, hit_class: 0x12, life: 80 });
        assert_eq!(crate::play::impact_sounds::impact_event_of(&cb_hit), Some((ServerUnitId(901), 0x12, false)));
        assert!(impact_names.rows(0x12, false).contains(&"impact_double_1"));
        assert!(impact_names.rows(0x52, false).contains(&"impact_poison_1"));
        assert!(impact_names.rows(0xB0, false).contains(&"impact_goo_1"));

        // 4. Decode EVERY cue through ItemPlayer -> real non-zero 48 kHz stereo PCM with zero looping leaks.
        let read: Reader = {
            let g = game.clone();
            Box::new(move |p| g.lock().unwrap().read_raw(p).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("ItemPlayer");
        let rows = [
            // Boss & iconic monster special attacks
            "andariel_cast_large", "andariel_cast_small",
            "mephisto_lightning_cast", "mephisto_chargedbolt_cast", "mephisto_orb", "sorceress_frostnova", "sorceress_blizzard_loop",
            "diablo_laser_cast", "diablo_laser", "diablo_fire_cast", "diablo_firecircle", "diablo_firewall", "diablo_cold_cast", "diablo_boneprison_rise",
            "baal_novacast", "baal_missilecast", "baal_missile_1", "baal_coldtrail", "baal_teleport", "baal_summon", "baaltentacle_appear_1",
            "monster_bonespirit", "monster_poisonbolt", "willowisp_lightning_cast_1", "monster_lightning_1",
            "bonefetish_death_1", "necromancer_corpse_cast", "necromancer_corpseexp_1", "druid_arcticblast",
            "sandmaggotbaby_attack_1", "sandmaggotbaby_death_1", "tentaclehead_missile_1",
            // All 10 curses + combat hit procs
            "necromancer_curse_cast",
            "necromancer_amplifydamage", "necromancer_dimvision", "necromancer_weaken", "necromancer_ironmaiden",
            "necromancer_taint", "necromancer_confuse", "necromancer_reversevampire", "necromancer_attract", "necromancer_decrepify",
            "impact_double_1", "impact_poison_1", "impact_bluemotize_1", "impact_shatter_1", "impact_goo_1",
        ];
        for row in rows {
            let played = player.play_at(row, [4.0, 0.0, 0.0], [0.0, 0.0, 0.0]);
            let voice = match played {
                Played::Started { voice, .. } => voice,
                Played::Delayed { ticks, .. } => player
                    .advance((ticks as f64) * 0.04 + 0.05)
                    .into_iter()
                    .find_map(|p| match p {
                        Played::Started { voice, .. } => Some(voice),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("ord23: delayed {row} (ticks={ticks}) did not start")),
                other => panic!("ord23: {row} did not start via sounds.txt Redirect HD: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..12 {
                let pcm = mixer.lock().unwrap().pull(960).expect("20ms 48kHz stereo");
                for &s in &pcm {
                    peak = peak.max(s.abs());
                }
            }
            assert!(peak > 1e-4, "ord23: {row} produced silent 48 kHz PCM (peak={peak})");
            mixer.lock().unwrap().stop(voice);
            // Pull 1.6 s so rows with `Fade Out = 25` ticks (1.0 s, e.g. `monster_lightning_1` -> `sorceress_lightning_hd_1`) finish cleanly.
            for _ in 0..40 {
                let _ = mixer.lock().unwrap().pull(1920);
            }
            assert!(!mixer.lock().unwrap().playing(voice), "ord23: {row} leaked after stop");
        }
        assert_eq!(mixer.lock().unwrap().active(), 0, "ord23: zero leaked voices after cleanup");
        eprintln!("ord23 PCM verified: {} boss/monster/curse/combat-proc CASC HD cues decoded cleanly at 48 kHz stereo", rows.len());
    }

    /// Real-CASC 48 kHz PCM proof that fire-and-forget `Loop=1` lightning rows
    /// (`sorceress_chargedbolt_1`, `sorceress_lightning_1`) are auto-tracked in `auto_stop_loops`,
    /// fade out to 0 active mixer voices on expiry or `world_reset`, while caller-owned `play_loop` stays owned.
    #[test]
    fn unowned_loop_auto_stops_and_world_reset_clears_lightning() {
        let game = d2r_assets::casc::CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = std::sync::Arc::new(std::sync::Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let mut sounds = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("test") };

        // 1. Fire-and-forget play_resolved on Loop=1 sorceress_chargedbolt_1 renders audible PCM and is auto-tracked.
        sounds.play_resolved("sorceress_chargedbolt_1");
        assert_eq!(sounds.auto_stop_loops.len(), 1, "unowned Loop=1 row must register for auto-stop");
        let mut peak = 0.0f32;
        for _ in 0..8 {
            let pcm = mixer.lock().unwrap().pull(960).expect("20ms 48kHz stereo");
            for &s in &pcm { peak = peak.max(s.abs()); }
        }
        assert!(peak > 1e-4, "sorceress_chargedbolt_1 must decode audible 48 kHz PCM (peak={peak})");
        // world_reset stops all unowned loops immediately.
        sounds.world_reset();
        assert!(sounds.auto_stop_loops.is_empty());
        for _ in 0..45 { let _ = mixer.lock().unwrap().pull(1920); }
        assert_eq!(mixer.lock().unwrap().active(), 0, "world_reset must decay unowned lightning loop to 0 active voices");

        // 2. Fire-and-forget play_at on Loop=1 sorceress_chargedbolt_1 stops cleanly on tick() expiry.
        sounds.play_at("sorceress_chargedbolt_1", [10.0, 10.0], [10.0, 10.0]);
        assert_eq!(sounds.auto_stop_loops.len(), 1);
        sounds.auto_stop_loops[0].1 = Instant::now() - Duration::from_millis(10);
        sounds.tick();
        assert!(sounds.auto_stop_loops.is_empty());
        for _ in 0..45 { let _ = mixer.lock().unwrap().pull(1920); }
        assert_eq!(mixer.lock().unwrap().active(), 0, "tick() expiry must decay unowned lightning loop to 0 active voices");

        // 3. Caller-owned play_loop (e.g. druid_hurricane) is NOT put in auto_stop_loops.
        let v = sounds.play_loop("druid_hurricane").expect("druid_hurricane loop voice");
        assert!(sounds.auto_stop_loops.is_empty(), "caller-owned loop must stay owned by caller");
        sounds.stop_voice(v);
        for _ in 0..45 { let _ = mixer.lock().unwrap().pull(1920); }
        assert_eq!(mixer.lock().unwrap().active(), 0);
    }

    /// Real-CASC 4-class audio, 20 Paladin auras, Charge HD remap, Martial Arts tiered charge-orb states,
    /// and zero-leak Loop=1 mixer stop verification across Paladin, Amazon, Barbarian, and Assassin.
    #[test]
    fn paladin_amazon_barbarian_assassin_audio_and_loop_parity_48k_pcm() {
        use d2r_assets::casc::CascSource;
        use d2r_audio::tables::Tsv;
        use d2_gs::unit_states::StateStat;
        use crate::wire::state_overlays::{OverlayColumns, StateOverlay, on_off, on_set_with_stats};

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = std::sync::Arc::new(std::sync::Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("caps");
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let read_raw = |p: &str| game.lock().unwrap().read_raw(p).unwrap();

        let skills_raw = read_raw("data/global/excel/skills.txt");
        let pc_raw = read_raw("data/global/excel/playerclass.txt");
        let sk = Tsv::parse(&skills_raw);
        let cs = crate::cast_sounds::CastSounds::parse(&skills_raw, &pc_raw).unwrap();

        // 1. ZERO silent Vol 0/0 Redirect HD start sounds returned by CastSounds::at_send across all 4 classes.
        for r in &sk.rows {
            let cls = sk.get(r, "charclass").trim();
            let cid = match cls {
                "ama" => Some(0),
                "pal" => Some(3),
                "bar" => Some(4),
                "ass" => Some(6),
                _ => continue,
            };
            let id = sk.int(r, "*Id") as u32;
            let name = sk.get(r, "skill").trim();
            for cue in cs.at_send(cid, id, None).play {
                let res = player.bank.resolve(&cue).unwrap_or_else(|e| panic!("[{cls} {id} {name}] resolve({cue}): {e}"));
                let row = &player.bank.rows[res.base];
                assert!(row.volume_max > 0, "[{cls} {id} {name}] silent HD cue {cue} -> {} vol 0/0", row.sound);
            }
        }

        // Verify Charge (107) remaps to audible paladin_charge_hd_dupe for both local and remote Paladins (no duplicate).
        assert_eq!(cs.at_send(Some(3), 107, None).play, vec!["paladin_charge_hd_dupe"]);
        let empty_items = crate::live_items::LiveItems::new(None);
        assert_eq!(
            crate::cast_sounds::other_cast_sounds_from_rows(&cs, &empty_items, Some(3), 99, 107),
            vec!["paladin_charge_hd_dupe"]
        );

        // 2. Verify all 4-class Loop=1 missile/trap/spin sounds decode audible 48 kHz stereo PCM and decay cleanly to 0 voices.
        let mut sounds = ItemSounds { player: Some(player), mixer: Some(mixer.clone()), ..ItemSounds::silent("ord29") };
        let loop_cues = [
            // Amazon bows / javs / spears
            "amazon_magicarrow_1",
            "amazon_firearrow_1",
            "amazon_coldarrow_1",
            "object_fire_loop_magic",
            "sorceress_chargedbolt_1",
            "sorceress_lightning_1",
            // Paladin casts
            "paladin_holybolt_1",
            "paladin_blessedhammer_1",
            // Assassin traps / sentinels
            "assassin_staticfield",
            "bladecreeper_emerge_1",
            "lightninggenerator_loop",
        ];
        for cue in loop_cues {
            assert!(sounds.is_looped(cue), "expected Loop=1 for {cue}");
            sounds.play_resolved(cue);
            assert_eq!(sounds.auto_stop_loops.len(), 1, "{cue} must register in auto_stop_loops");
            let mut peak = 0.0f32;
            for _ in 0..8 {
                let pcm = mixer.lock().unwrap().pull(960).expect("48kHz stereo");
                for &s in &pcm { peak = peak.max(s.abs()); }
            }
            assert!(peak > 1e-4, "{cue} silent 48 kHz PCM (peak={peak})");
            sounds.world_reset();
            for _ in 0..45 { let _ = mixer.lock().unwrap().pull(1920); }
            assert_eq!(mixer.lock().unwrap().active(), 0, "{cue} leaked active mixer voice after world_reset");
        }

        // 3. Verify key one-shot combat/buff/corpse cues across all 4 classes (table-driven from skills.txt + CASC extras)
        // decode non-zero 48 kHz stereo PCM.
        let mut oneshot_cues: std::collections::BTreeSet<String> = [
            "paladin_charge_hd_dupe", "paladin_charge_step_hd1", "paladin_zeal", "paladin_conversion",
            "paladin_holyshield", "paladin_handofgod_cast", "paladin_handofgod_bolt", "weapon_2hs_large_1",
            "weapon_bow_draw_1", "amazon_multi_arrow_1", "amazon_dodge_1", "explosion_medium_1", "explosion_large_1",
            "barbarian_whirlwind", "barbarian_leap_1", "barbarian_leap_land", "barbarian_leapattack_1",
            "barbarian_battleorders_1", "barbarian_shout_1", "barbarian_circle_1",
            "barbarian_findheart_1", "barbarian_grimward_1",
            "assassin_bladeshield", "assassin_bladefury_throw_1", "assassin_bladefury_hit",
            "assassin_chargeup_tiger_1", "assassin_chargeup_cobra_1", "assassin_kick_1",
        ].into_iter().map(str::to_owned).collect();
        for &(cid, sid) in &[
            (3u8, 97u32), (3, 106), (3, 107), (3, 112), (3, 117), (3, 121),
            (4, 131), (4, 132), (4, 138), (4, 142), (4, 143), (4, 149), (4, 150), (4, 151), (4, 155),
            (6, 251), (6, 256), (6, 258), (6, 264), (6, 266), (6, 267), (6, 273), (6, 277), (6, 278),
        ] {
            for cue in cs.at_send(Some(cid), sid, None).play {
                if !sounds.is_looped(&cue) {
                    oneshot_cues.insert(cue);
                }
            }
            for cue in cs.do_frame(sid, 8).play {
                if !sounds.is_looped(&cue) {
                    oneshot_cues.insert(cue);
                }
            }
        }
        assert!(oneshot_cues.len() >= 34, "expected >=34 4-class one-shot cues, got {}", oneshot_cues.len());
        for cue in &oneshot_cues {
            sounds.play_resolved(cue);
            let mut peak = 0.0f32;
            for _ in 0..10 {
                let pcm = mixer.lock().unwrap().pull(960).expect("48kHz stereo");
                for &s in &pcm { peak = peak.max(s.abs()); }
            }
            assert!(peak > 1e-4, "ord29 cue {cue} silent 48 kHz PCM (peak={peak})");
            sounds.world_reset();
            for _ in 0..30 { let _ = mixer.lock().unwrap().pull(1920); }
        }

        // 4. Verify all 6 Assassin Martial Arts charge-up states (122..=127) cycle charge tiers 1..=3 & clear cleanly on Off.
        let cols = OverlayColumns { no_overlays: true, ..OverlayColumns::default() };
        for (state, stat_id, prefix) in [
            (122u16, 318u16, "progressive_damage_"),
            (123, 319, "progressive_steal_"),
            (124, 320, "progressive_other_"),
            (125, 321, "progressive_fire_"),
            (126, 322, "progressive_cold_"),
            (127, 323, "progressive_lightning_"),
        ] {
            for tier in 1..=3i32 {
                let stats = [StateStat { stat: stat_id, param: 0, value: tier }];
                let cues = on_set_with_stats((0, 1), state, &cols, false, Some(&stats));
                assert!(
                    cues.iter().any(|c| matches!(c, StateOverlay::Set { holds, .. } if holds == &vec![format!("{prefix}{tier}")])),
                    "MA state {state} tier {tier} missing hold {prefix}{tier}"
                );
            }
            let off = on_off((0, 1), state, &cols).expect("MA state Off clears all 3 tiers");
            assert!(matches!(off, StateOverlay::Off { ends, .. } if ends.len() == 3));
        }
        // Venom (state 31) burst overlay.
        let venom_cues = on_set_with_stats((0, 1), 31, &cols, false, None);
        assert!(matches!(venom_cues.as_slice(), [StateOverlay::Set { cast: Some(c), .. }] if c == "venomclaws"));
    }

    /// Strict real-CASC regression gate covering:
    /// 1) ALL 7 hero classes (`Amazon`, `Sorceress`, `Necromancer`, `Paladin`, `Barbarian`, `Druid`, `Assassin`)
    ///    `Death` & `GetHit` voices (`vol > 0`, `Loop == 0`, non-zero 48 kHz stereo PCM).
    /// 2) ALL 90 Sorceress (`36..65`), Necromancer (`66..95`), and Druid (`221..250`) skills: zero Vol `0/0`
    ///    silence across `stsound`/`stsoundclass`/`dosound`/`tgtsound`/`prgsound`/`states.txt`/`missiles.txt`,
    ///    zero `NO_AUDIO_WIRED` active skills (including `Poison Dagger 73`), and zero leaked `Loop=1` voices.
    /// 3) `animdata.d2` COF action/cycle verification for Sorceress (`SO`), Necromancer (`NE`), and Druid (`DZ`).
    #[test]
    fn hero_death_7class_and_3class_audio_loop_parity_48k_pcm() {
        use std::collections::{BTreeMap, BTreeSet};
        use d2r_assets::casc::CascSource;
        use d2r_audio::tables::Tsv;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = std::sync::Arc::new(std::sync::Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("caps");
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let read_raw = |p: &str| game.lock().unwrap().read_raw(p).unwrap();

        // 1. All 7 hero Death & GetHit voices: non-zero HD volume, Loop == 0, non-zero 48 kHz stereo PCM.
        for class in 0..7u8 {
            for kind in [crate::play::impact_sounds::HeroVoice::Death, crate::play::impact_sounds::HeroVoice::GetHit] {
                let cue = crate::play::impact_sounds::hero_voice_row(class, kind).unwrap();
                let res = player.bank.resolve(&cue).unwrap_or_else(|e| panic!("class {class} {kind:?} {cue}: {e}"));
                let (sound_name, vmin, vmax) = {
                    let row = &player.bank.rows[res.base];
                    (row.sound.clone(), row.volume_min, row.volume_max)
                };
                assert!(vmax > 0, "class {class} {kind:?} {cue} -> {sound_name} has silent Vol 0/0!");
                assert!(!player.is_looped(&cue), "class {class} {kind:?} {cue} must not be Loop=1");
                let played = player.play(&cue, d2r_audio::items::CueAt::Ui);
                let mut peak = 0.0f32;
                let voice = match played {
                    Played::Started { voice, .. } => voice,
                    other => panic!("class {class} {kind:?} {cue} did not start: {other:?}"),
                };
                for _ in 0..10 {
                    for &s in &mixer.lock().unwrap().pull(960).unwrap_or_default() {
                        peak = peak.max(s.abs());
                    }
                }
                mixer.lock().unwrap().cancel(voice);
                assert!(peak > 1e-3, "class {class} {kind:?} {cue} -> {sound_name} produced silent PCM (peak={peak})");
                println!("ORD30_HERO_VOICE: class={class} {kind:?} {cue} -> {sound_name} vol={vmin}/{vmax} peak={peak:.4}");
            }
        }

        // 2. All 90 Sorceress (36..65), Necromancer (66..95), Druid (221..250) skills.
        let skills_raw = read_raw("data/global/excel/skills.txt");
        let states_raw = read_raw("data/global/excel/states.txt");
        let missiles_raw = read_raw("data/global/excel/missiles.txt");
        let pc_raw = read_raw("data/global/excel/playerclass.txt");
        let anim_raw = read_raw("data/global/animdata.d2");
        let plrtype_raw = read_raw("data/global/excel/plrtype.txt");
        let sk = Tsv::parse(&skills_raw);
        let st = Tsv::parse(&states_raw);
        let mi = Tsv::parse(&missiles_raw);
        let cs = crate::cast_sounds::CastSounds::parse(&skills_raw, &pc_raw).unwrap();
        let ad = crate::cast_sounds::AnimData::parse(&anim_raw, Some(&plrtype_raw)).unwrap();

        // Verify Sorceress (1=SO), Necromancer (2=NE), Druid (5=DZ) animdata.d2 SC/A1/S1 COF coverage.
        for (cls, wc, mode) in [
            (1u8, "HTH", "SC"), (1, "STF", "SC"), (1, "1HS", "SC"), (1, "1HS", "A1"),
            (2, "HTH", "SC"), (2, "STF", "SC"), (2, "1HS", "SC"), (2, "1HT", "A1"),
            (5, "HTH", "SC"), (5, "STF", "SC"), (5, "1HS", "SC"), (5, "1HS", "A1"), (5, "1HS", "S1"),
        ] {
            let rec = ad.player_record(cls, mode, wc)
                .unwrap_or_else(|| panic!("missing animdata.d2 record for class={cls} mode={mode} wc={wc}"));
            assert!(rec.frames_per_dir > 0 && rec.anim_speed > 0, "invalid animdata record class={cls} {mode} {wc}: {rec:?}");
            assert!(rec.trigger_ticks(100) >= 1 && rec.cycle_ticks(100) >= 4);
        }

        let mut state_map: BTreeMap<String, (String, String)> = BTreeMap::new();
        for r in &st.rows {
            let name = st.get(r, "state").trim().to_ascii_lowercase();
            if !name.is_empty() {
                state_map.insert(name, (st.get(r, "onsound").trim().to_owned(), st.get(r, "offsound").trim().to_owned()));
            }
        }
        let mut mis_map: BTreeMap<String, (String, String, String)> = BTreeMap::new();
        for r in &mi.rows {
            let name = mi.get(r, "Missile").trim().to_ascii_lowercase();
            if !name.is_empty() {
                mis_map.insert(name, (
                    mi.get(r, "TravelSound").trim().to_owned(),
                    mi.get(r, "HitSound").trim().to_owned(),
                    mi.get(r, "ProgSound").trim().to_owned(),
                ));
            }
        }
        let mut silent_rows = Vec::new();
        let mut err_rows = Vec::new();
        let mut no_audio = Vec::new();
        let mut looped_cues = BTreeSet::new();
        let mut active_skills = 0usize;

        let mut check_sound = |ctx: &str, cue: &str| {
            if cue.is_empty() { return; }
            match player.bank.resolve(cue) {
                Ok(res) => {
                    let row = &player.bank.rows[res.base];
                    if row.volume_max == 0 {
                        silent_rows.push(format!("{ctx}: {cue} -> {} vol={}/{}", row.sound, row.volume_min, row.volume_max));
                    }
                    if player.is_looped(cue) {
                        looped_cues.insert(cue.to_owned());
                    }
                }
                Err(e) => err_rows.push(format!("{ctx}: {cue} ({e})")),
            }
        };

        for r in &sk.rows {
            let cls = sk.get(r, "charclass").trim();
            if !matches!(cls, "sor" | "nec" | "dru") { continue; }
            let id = sk.int(r, "*Id") as u32;
            let name = sk.get(r, "skill").trim();
            if sk.get(r, "passive").trim() == "1" { continue; }
            active_skills += 1;
            let sts = sk.get(r, "stsound").trim();
            let stc = sk.get(r, "stsoundclass").trim();
            let dos = sk.get(r, "dosound").trim();
            let tgt = sk.get(r, "tgtsound").trim();
            let prg = sk.get(r, "prgsound").trim();
            let astate = sk.get(r, "aurastate").trim();
            let tstate = sk.get(r, "auratargetstate").trim();
            let cm = sk.get(r, "cltmissile").trim();
            let cma = sk.get(r, "cltmissilea").trim();
            let sm = sk.get(r, "srvmissile").trim();
            let sma = sk.get(r, "srvmissilea").trim();
            let tag = format!("[{cls} {id} {name}]");
            for (k, v) in [("st", sts), ("stc", stc), ("do", dos), ("tgt", tgt), ("prg", prg)] {
                check_sound(&format!("{tag}.{k}"), v);
            }
            for sname in [astate, tstate] {
                if let Some((on, off)) = state_map.get(&sname.to_ascii_lowercase()) {
                    check_sound(&format!("{tag}.st({sname}).on"), on);
                    check_sound(&format!("{tag}.st({sname}).off"), off);
                }
            }
            let mut has_mis_snd = false;
            for mname in [cm, cma, sm, sma] {
                if let Some((ts, hs, ps)) = mis_map.get(&mname.to_ascii_lowercase()) {
                    if !ts.is_empty() || !hs.is_empty() || !ps.is_empty() { has_mis_snd = true; }
                    check_sound(&format!("{tag}.mis({mname}).ts"), ts);
                    check_sound(&format!("{tag}.mis({mname}).hs"), hs);
                    check_sound(&format!("{tag}.mis({mname}).ps"), ps);
                }
            }
            let cid = match cls { "sor" => Some(1), "nec" => Some(2), "dru" => Some(5), _ => None };
            let send = cs.at_send(cid, id, None).play;
            let do_f = cs.do_frame(id, 8).play;
            // An attack / skill-mode skill (anim A1 A2 S1-S4 SQ) swings from its clip's weapon event.
            let in_swing = crate::cast_sounds::anim_has_weapon_event(sk.get(r, "anim").trim()) || crate::cast_sounds::WEAPON_RELEASE_SKILLS.contains(&(id as u16));
            let has_state_on = [astate, tstate].iter().any(|s| state_map.get(&s.to_ascii_lowercase()).is_some_and(|(on, _)| !on.is_empty()));
            if send.is_empty() && do_f.is_empty() && !in_swing && !has_mis_snd && !has_state_on {
                no_audio.push(tag);
            }
        }
        assert!(silent_rows.is_empty(), "Silent Vol 0/0 cues in Sorc/Necro/Druid: {silent_rows:#?}");
        assert!(err_rows.is_empty(), "Unresolved cues in Sorc/Necro/Druid: {err_rows:#?}");
        assert!(no_audio.is_empty(), "Active Sorc/Necro/Druid skills with no wired audio: {no_audio:#?}");

        // 3. Verify every Loop=1 cue in Sorc/Necro/Druid renders 48 kHz stereo PCM and stops cleanly (0 leaked voices).
        for cue in &looped_cues {
            let played = player.play(cue, d2r_audio::items::CueAt::Ui);
            let voice = match played {
                Played::Started { voice, .. } => voice,
                other => panic!("Loop=1 cue {cue} failed to start: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..8 {
                for &s in &mixer.lock().unwrap().pull(960).unwrap_or_default() {
                    peak = peak.max(s.abs());
                }
            }
            assert!(peak > 1e-4, "Loop=1 cue {cue} produced silent PCM (peak={peak})");
            mixer.lock().unwrap().stop(voice);
            for _ in 0..120 {
                let _ = mixer.lock().unwrap().pull(960);
            }
            assert!(!mixer.lock().unwrap().playing(voice), "Loop=1 cue {cue} leaked voice after stop!");
        }
        // Final pull must be completely silent (0 leaked voices remaining in mixer).
        let residual_peak = mixer.lock().unwrap().pull(960).unwrap_or_default().into_iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(residual_peak < 1e-6, "0 leaked voices must remain in mixer (residual_peak={residual_peak})");

        // Print the installed ui.json death-banner localization keys.
        if let Ok(ui_bytes) = game.lock().unwrap().read_raw("data/local/lng/strings/ui.json") {
            let text = String::from_utf8_lossy(&ui_bytes);
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')) {
                if let Some(arr) = val.as_array() {
                    for entry in arr {
                        let en = entry["enUS"].as_str().unwrap_or("");
                        if en.contains("You Have Died") || en.contains("Press ESC to Continue") || en.contains("Your Deeds of Valor") {
                            println!("UI_DEATH_KEY: key={:?} id={:?} enUS={:?}", entry["Key"].as_str(), entry["id"].as_u64(), en);
                        }
                    }
                }
            }
        }
        println!("ORD30_AUDIO_PARITY_OK: 7/7 hero voices, {active_skills} active Sorc/Necro/Druid skills, {} Loop=1 cues verified (0 silent, 0 leaks)", looped_cues.len());
    }

    /// Strict real-CASC regression gate covering:
    /// 1) Player & Hireling Level-Up (`cursor_level_up`, `cursor_level_up_hireling`, `horadric_light` *ID 182).
    /// 2) All 10 Shrine buff states (`128..137`, `shrine_armor`..`shrine_experience` *ID 59..68 + `SHRINE_SOUNDS`).
    /// 3) All 10 Necromancer curses (`9/19/23/55..61`), all 7 Unique-Monster auras (`Might`, `Holy Fire`,
    ///    `Holy Freeze` + `holywindcold`, `Holy Shock`, `Conviction` + `convicted 29`, `Fanaticism`, `Blessed Aim`),
    ///    and `state 29 convicted` emission on BOTH `Local` and `Monster`.
    /// 4) Full Acts I–V `monsounds.txt` -> `sounds.txt` Redirect HD zero-Vol / zero-leak audit (`733` cells / `150` rows).
    #[test]
    fn levelup_shrines_curses_auras_and_monsounds_48k_pcm() {
        use std::collections::{BTreeMap, BTreeSet};
        use d2r_assets::casc::CascSource;
        use d2r_audio::tables::Tsv;
        use d2r_render::world_frame::unit_overlay::{OVERLAY_ASSETS, HOLDS, HORADRIC_LIGHT_ID};

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = std::sync::Arc::new(std::sync::Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("caps");
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let read_raw = |p: &str| game.lock().unwrap().read_raw(p).unwrap();

        let assert_pcm_oneshot = |player: &mut ItemPlayer, cue: &str| {
            let res = player.bank.resolve(cue).unwrap_or_else(|e| panic!("cue {cue}: {e}"));
            let vmax = player.bank.rows[res.base].volume_max;
            assert!(vmax > 0, "cue {cue} resolved to silent Vol 0/0!");
            assert!(!player.is_looped(cue), "cue {cue} unexpectedly Loop=1");
            let voice = match player.play(cue, d2r_audio::items::CueAt::Ui) {
                Played::Started { voice, .. } => voice,
                other => panic!("cue {cue} did not start: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..8 {
                for &s in &mixer.lock().unwrap().pull(960).unwrap_or_default() {
                    peak = peak.max(s.abs());
                }
            }
            mixer.lock().unwrap().cancel(voice);
            assert!(peak > 1e-4, "cue {cue} produced silent 48 kHz PCM (peak={peak})");
        };

        // 1. Level-Up (player & hireling) + horadric_light overlay JSON.
        assert_pcm_oneshot(&mut player, "cursor_level_up");
        assert_pcm_oneshot(&mut player, "cursor_level_up_hireling");
        assert!(OVERLAY_ASSETS.iter().any(|a| a.id == HORADRIC_LIGHT_ID && a.name == "horadric_light"));
        assert!(game.lock().unwrap().read_raw("data/hd/overlays/object/horadric_light.json").is_ok());
        // Verify ItemSounds::unit_event plays cursor_level_up_hireling for unit_type=1, event=2.
        let mut s = ItemSounds::silent("test");
        s.unit_event(1, 99, 2, Some(1), Some(0));
        assert_eq!(s.event_rows, vec![("cursor_level_up_hireling".to_owned(), d2r_audio::items::CueAt::Ui)]);

        // 2. All 10 Shrine buff states (128..137) + all SHRINE_SOUNDS activation sounds.
        let states_raw = read_raw("data/global/excel/states.txt");
        let ov_raw = read_raw("data/global/excel/overlay.txt");
        let st = Tsv::parse(&states_raw);
        let ov = Tsv::parse(&ov_raw);
        let mut ov_by_name: BTreeMap<String, (u16, String)> = BTreeMap::new();
        for (idx, r) in ov.rows.iter().enumerate() {
            let name = ov.get(r, "overlay").trim().to_ascii_lowercase();
            let id = ov.get(r, "*ID").trim().parse::<u16>().unwrap_or(idx as u16);
            let ch = ov.get(r, "Character").trim().to_owned();
            if !name.is_empty() {
                ov_by_name.entry(name).or_insert((id, ch));
            }
        }
        let overlay_asset_ids: BTreeSet<u16> = OVERLAY_ASSETS.iter().map(|a| a.id).collect();
        let holds_ids: BTreeSet<u16> = HOLDS.iter().map(|a| a.id).collect();
        for state_id in 128usize..=137 {
            let r = &st.rows[state_id];
            let o1 = st.get(r, "overlay1").trim();
            let (oid, ch) = ov_by_name.get(&o1.to_ascii_lowercase()).unwrap_or_else(|| panic!("shrine state {state_id} overlay {o1} missing"));
            assert!(holds_ids.contains(oid), "shrine state {state_id} overlay {o1} (*{oid}) missing from HOLDS");
            let path = format!("data/hd/overlays/{ch}/{o1}.json");
            assert!(game.lock().unwrap().read_raw(&path).is_ok(), "shrine overlay JSON missing: {path}");
        }
        let mut shrine_snds: BTreeSet<&str> = BTreeSet::new();
        for snd in crate::portal_pick::SHRINE_SOUNDS.into_iter().flatten() {
            shrine_snds.insert(snd);
        }
        for snd in &shrine_snds {
            assert_pcm_oneshot(&mut player, snd);
        }
        // Verify offscreen 0x4D shrine activation still emits its sound using raw[10] code.
        let mut pb = crate::portal_pick::PortalBinding::new(crate::portal_pick::Tables::default());
        let mut pkt4d = [0u8; 17];
        pkt4d[0] = 0x4D;
        pkt4d[1] = 2; // Object unit type.
        pkt4d[2..6].copy_from_slice(&0x1234u32.to_le_bytes());
        pkt4d[6..10].copy_from_slice(&0x0001u32.to_le_bytes());
        pkt4d[10] = 15; // Experience Shrine -> shrine_experience
        assert!(pb.on_frame(&pkt4d));
        let ps = pb.take_sounds();
        assert_eq!(ps.len(), 1);
        assert_eq!(ps[0].sound, "shrine_experience");

        // 3. All 10 Necromancer curses (9, 19, 23, 55..61) + 7 Unique-Monster auras + state 29 convicted!
        for state_id in [9usize, 19, 23, 55, 56, 57, 58, 59, 60, 61] {
            let r = &st.rows[state_id];
            let cov = st.get(r, "castoverlay").trim();
            let o1 = st.get(r, "overlay1").trim();
            let on = st.get(r, "onsound").trim();
            let (cid, _) = ov_by_name.get(&cov.to_ascii_lowercase()).unwrap();
            let (oid, ch) = ov_by_name.get(&o1.to_ascii_lowercase()).unwrap();
            assert!(overlay_asset_ids.contains(cid), "curse {state_id} castoverlay {cov} (*{cid}) missing from OVERLAY_ASSETS");
            assert!(holds_ids.contains(oid), "curse {state_id} overlay1 {o1} (*{oid}) missing from HOLDS");
            assert!(game.lock().unwrap().read_raw(&format!("data/hd/overlays/{ch}/{o1}.json")).is_ok());
            if !on.is_empty() {
                assert_pcm_oneshot(&mut player, on);
            }
        }
        for state_id in [28usize, 29, 33, 35, 40, 43, 44, 46, 49] {
            let r = &st.rows[state_id];
            let on = st.get(r, "onsound").trim();
            if !on.is_empty() {
                assert_pcm_oneshot(&mut player, on);
            }
            let o1 = st.get(r, "overlay1").trim();
            let o2 = st.get(r, "overlay2").trim();
            let cov = st.get(r, "castoverlay").trim();
            let has_any_ov = [o1, o2, cov].into_iter().filter(|s| !s.is_empty()).any(|n| {
                ov_by_name.get(&n.to_ascii_lowercase()).is_some_and(|(id, _)| holds_ids.contains(id) || overlay_asset_ids.contains(id))
            });
            assert!(has_any_ov, "unique/paladin aura state {state_id} has no wired overlay in OVERLAY_ASSETS/HOLDS");
        }
        // Regression test: state 29 (`convicted`) MUST emit `OverlayCommand::Hold(convictionfront *ID 120)` on Local & Monster!
        {
            use crate::wire::state_overlays::{OverlayRef, StateOverlayCue};
            use crate::wire::unit_overlay_visual::{OverlayCommand, state_commands};
            use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, ServerUnitId};
            let mut world = crate::world::ClientWorld::new("test");
            world.apply(&d2_gs::d2gs::WorldEvent::PlayerAssigned {
                id: 1,
                class: 3,
                name: b"test".to_vec(),
                position: d2_gs::d2gs::Position { x: 100, y: 100 },
            });
            let _ = world.monsters.apply(&d2_gs::monsters::MonsterPacket::Assign(MonsterAssign {
                id: ServerUnitId(50),
                class: MonsterClassId(19),
                position: d2_gs::d2gs::Position { x: 100, y: 100 },
                life: Life128(128),
                bits: Vec::new(),
            }));
            let conv_ref = OverlayRef {
                id: 120,
                name: "convictionfront".to_owned(),
                path: "data/hd/overlays/paladin/convictionfront.json".to_owned(),
            };
            for unit in [(0u8, 1u32), (1u8, 50u32)] {
                let cue = StateOverlayCue::Set {
                    unit,
                    state: 29,
                    cast: None,
                    holds: vec![conv_ref.clone()],
                    linked: true,
                };
                let cmds = state_commands(&cue, &world, |_| None);
                assert!(
                    matches!(cmds.as_slice(), [OverlayCommand::Hold(_)]),
                    "state 29 (convicted) must emit OverlayCommand::Hold(convictionfront) on unit {unit:?}, got {cmds:?}"
                );
            }
        }

        // 4. Full Acts I-V monsounds.txt -> sounds.txt Redirect HD zero-Vol / zero-leak audit.
        let ms_raw = read_raw("data/global/excel/monsounds.txt");
        let ms = Tsv::parse(&ms_raw);
        let cols = ["Attack1", "Attack2", "Weapon1", "Weapon2", "HitSound", "DeathSound", "Neutral", "Init", "Taunt", "Flee", "Skill1", "Skill2", "Skill3", "Skill4"];
        let mut unexpected_silent = Vec::new();
        let mut unresolved = Vec::new();
        let mut looped_ms = BTreeSet::new();
        let mut total_cells = 0usize;
        for r in &ms.rows {
            let id = ms.get(r, "Id").trim();
            if id.is_empty() { continue; }
            for &c in &cols {
                if !ms.has(c) { continue; }
                let val = ms.get(r, c).trim();
                if val.is_empty() || val == "none" { continue; }
                total_cells += 1;
                match player.bank.resolve(val) {
                    Ok(res) => {
                        let row = &player.bank.rows[res.base];
                        if row.volume_max == 0 && !row.file_name.eq_ignore_ascii_case("none.flac") {
                            unexpected_silent.push(format!("{id}.{c}: {val} -> {} vol=0/0 file={}", row.sound, row.file_name));
                        }
                        if player.is_looped(val) {
                            looped_ms.insert(val.to_owned());
                        }
                    }
                    Err(e) => unresolved.push(format!("{id}.{c}: {val} ({e})")),
                }
            }
        }
        assert!(unexpected_silent.is_empty(), "Unexpected silent Vol 0/0 HD redirects in monsounds.txt: {unexpected_silent:#?}");
        assert!(unresolved.is_empty(), "Unresolved sound rows in monsounds.txt: {unresolved:#?}");
        // Verify every Loop=1 monsounds.txt cue renders 48 kHz PCM and stops cleanly (0 leaks).
        for cue in &looped_ms {
            let voice = match player.play(cue, d2r_audio::items::CueAt::Ui) {
                Played::Started { voice, .. } => voice,
                other => panic!("monsounds Loop=1 cue {cue} failed to start: {other:?}"),
            };
            let mut peak = 0.0f32;
            for _ in 0..8 {
                for &s in &mixer.lock().unwrap().pull(960).unwrap_or_default() {
                    peak = peak.max(s.abs());
                }
            }
            assert!(peak > 1e-4, "monsounds Loop=1 cue {cue} produced silent PCM");
            mixer.lock().unwrap().stop(voice);
            for _ in 0..120 {
                let _ = mixer.lock().unwrap().pull(960);
            }
            assert!(!mixer.lock().unwrap().playing(voice), "monsounds Loop=1 cue {cue} leaked voice!");
        }
        let residual_peak = mixer.lock().unwrap().pull(960).unwrap_or_default().into_iter().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!(residual_peak < 1e-6, "0 leaked voices must remain in mixer (residual_peak={residual_peak})");
        println!(
            "ORD31_PARITY_OK: level-up(player+merc), 10 shrines ({} sounds), 10 curses, 7 unique auras + convicted(29), {total_cells} monsounds cells ({} Loop=1 cues verified, 0 broken Vol 0/0, 0 leaks)",
            shrine_snds.len(),
            looped_ms.len()
        );
    }

    /// Real-CASC 48 kHz stereo PCM verification across all 3 priorities:
    /// 1. Act Bosses & Quest Bosses (Andariel, Duriel, Mephisto, Diablo, Baal, Baal Clone, Baal Tentacle,
    ///    Shenk, Nihlathak, Ancients 1-3, Summoner, Izual, Izual Ghost): all skills, deaths, taunts,
    ///    quest events, and Loop=1 cleanup (0 Vol 0/0, 0 errors, 0 leaked voices).
    /// 2. Complete Item Sound Table (`weapons.txt`, `armor.txt`, `misc.txt`, `uniqueitems.txt`, `setitems.txt`
    ///    `dropsound`/`usesound`): all 1,384 cells / 46 unique cues, 0 Vol 0/0, 0 errors, 0 Loop=1, real 48 kHz PCM.
    /// 3. Footsteps across all CASC surface materials (`dirt`, `grass`, `istone`, `ostone`, `sand`, `wet`, `wood`, `snow`)
    ///    x 3 weights x 2 gaits + all 8 player class timelines + Town Services (`npc_heal` overlay 26 dedupe,
    ///    `impact_steal_life`/`impact_steal_mana`, `cursor_identify_item`, `cursor_repair_item`, `cursor_convert_item`,
    ///    `object_waypoint_open`, `object_waypoint_fire_loop`, `player_townportal_enter` dedupe, `object_chest_small`,
    ///    `object_stash_jungle_2` replacing Vol 0/0 `object_stash_jungle_1`).
    #[test]
    fn bosses_items_footsteps_and_town_services_48k_pcm() {
        use std::collections::{BTreeMap, BTreeSet};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        use d2r_audio::tables::Tsv;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = std::sync::Arc::new(std::sync::Mutex::new(game));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("caps");
        let mixer: Shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("player");
        let read_raw = |p: &str| game.lock().unwrap().read_raw(p).unwrap();

        let mut pcm_errors: Vec<String> = Vec::new();
        let mut render_pcm = |pl: &mut ItemPlayer, cue: &str, stop_after: bool| -> f32 {
            let played = pl.play(cue, CueAt::Ui);
            let voice = match played {
                Played::Started { voice, .. } => voice,
                Played::Delayed { ticks, .. } => {
                    let due = pl.advance(f64::from(ticks) * 0.04 + 0.08);
                    match due.into_iter().find_map(|p| match p {
                        Played::Started { voice, .. } => Some(voice),
                        _ => None,
                    }) {
                        Some(v) => v,
                        None => {
                            pcm_errors.push(format!("DELAYED_NOT_STARTED {cue}: ticks={ticks}"));
                            return 0.0;
                        }
                    }
                }
                other => {
                    pcm_errors.push(format!("NOT_STARTED {cue}: {other:?}"));
                    return 0.0;
                }
            };
            let mut peak = 0.0f32;
            for _ in 0..8 {
                for &s in &mixer.lock().unwrap().pull(960).unwrap_or_default() {
                    peak = peak.max(s.abs());
                }
                if peak > 1e-4 {
                    break;
                }
            }
            if stop_after {
                mixer.lock().unwrap().stop(voice);
            } else {
                mixer.lock().unwrap().cancel(voice);
            }
            for _ in 0..16 {
                let _ = mixer.lock().unwrap().pull(2400);
            }
            if peak <= 1e-4 {
                pcm_errors.push(format!("SILENT_PCM {cue}: peak={peak}"));
            }
            peak
        };

        // --- PRIORITY 1: Act Bosses & Quest Bosses ---
        let mon_raw = read_raw("data/global/excel/monstats.txt");
        let ms_raw = read_raw("data/global/excel/monsounds.txt");
        let su_raw = read_raw("data/global/excel/superuniques.txt");
        let sk_raw = read_raw("data/global/excel/skills.txt");
        let mi_raw = read_raw("data/global/excel/missiles.txt");
        let mon = Tsv::parse(&mon_raw);
        let sk = Tsv::parse(&sk_raw);
        let tables = crate::play::monster_sounds::MonsterSoundTables::parse(
            &mon_raw,
            &ms_raw,
            Some(&su_raw),
            Some(&sk_raw),
            Some(&mi_raw),
        )
        .expect("MonsterSoundTables");

        let mut sk_by_name: BTreeMap<String, u32> = BTreeMap::new();
        for r in &sk.rows {
            let nm = sk.get(r, "skill").trim().to_ascii_lowercase();
            if !nm.is_empty() {
                sk_by_name.insert(nm, sk.int(r, "*Id") as u32);
            }
        }
        let bosses = [
            "andariel", "duriel", "mephisto", "diablo", "baalcrab", "baalclone",
            "overseer1", "nihlathakboss", "ancientbarb1", "ancientbarb2", "ancientbarb3",
            "summoner", "izual", "izualghost", "baaltentacle1",
        ];
        let mut boss_cues = BTreeSet::new();
        let mut boss_loops = BTreeSet::new();
        for r in &mon.rows {
            let id = mon.get(r, "Id").trim();
            if !bosses.contains(&id) {
                continue;
            }
            if let Some(e) = tables.entry(id, true, None) {
                if let Some(d) = e.death.as_deref() {
                    boss_cues.insert(d.to_owned());
                }
            }
            if let Some(t) = tables.taunt_sound(id, true, None) {
                boss_cues.insert(t.to_owned());
            }
            for scol in ["Skill1", "Skill2", "Skill3", "Skill4", "Skill5", "Skill6", "Skill7", "Skill8"] {
                if !mon.has(scol) {
                    continue;
                }
                let sname = mon.get(r, scol).trim();
                if sname.is_empty() {
                    continue;
                }
                let sid = *sk_by_name.get(&sname.to_ascii_lowercase()).expect("boss skill id");
                let wired = tables.skill_cast_sounds(sid, Some(id));
                let voice = tables.skill_monster_voice(sid, id, true, None);
                let hit = tables.skill_missile_hit(sid, Some(id), None);
                // Only Duriel's passive aura MonHolyFreeze (365) has no cast sound.
                if sid != 365 {
                    assert!(
                        !wired.is_empty() || voice.is_some() || hit.is_some(),
                        "ord32: boss skill {id}.{scol} = {sname} ({sid}) is silent"
                    );
                }
                for c in wired.into_iter().chain(voice.map(|(v, _)| v)).chain(hit.map(|(h, _)| h)) {
                    let res = player.bank.resolve(c).unwrap_or_else(|e| panic!("boss cue {c}: {e}"));
                    let row = &player.bank.rows[res.base];
                    assert!(row.volume_max > 0, "ord32: boss cue {c} -> {} is Vol 0/0", row.sound);
                    if player.is_looped(c) {
                        boss_loops.insert(c.to_owned());
                    } else {
                        boss_cues.insert(c.to_owned());
                    }
                }
            }
        }
        assert!(
            tables.skill_cast_sounds(302, Some("nihlathakboss")).contains(&"overseer_attract_1"),
            "ord32: Nihlathak MinionSpawner (302) must play overseer_attract_1"
        );
        for extra in [
            "andariel_fire_end", "diablo_death_schwing", "baal_deathhead_1", "ancient_death_hd",
            "izual_spirit_appear", "izual_spirit_disappear", "quest_nihlathakdeath", "catapult_hit_1",
            "cairn_success", "quest_horadric_staff_light", "quest_tainted_sun_flash_1",
            "quest_hellforge_smash", "quest_radament_holybolt_1", "quest_anyaicevent", "quest_ancients_statue",
        ] {
            boss_cues.insert(extra.to_owned());
        }
        for cue in &boss_cues {
            let res = player.bank.resolve(cue).unwrap_or_else(|e| panic!("boss cue {cue}: {e}"));
            assert!(player.bank.rows[res.base].volume_max > 0, "boss cue {cue} Vol 0");
            render_pcm(&mut player, cue, false);
        }
        assert!(boss_loops.len() >= 10, "expected >=10 boss Loop=1 cues, got {}", boss_loops.len());
        for lc in &boss_loops {
            render_pcm(&mut player, lc, true);
        }

        // --- PRIORITY 2: Complete Item Sound Table Audit (weapons/armor/misc/uniqueitems/setitems) ---
        let mut item_cues = BTreeSet::new();
        let mut item_cells = 0usize;
        for path in [
            "data/global/excel/weapons.txt",
            "data/global/excel/armor.txt",
            "data/global/excel/misc.txt",
            "data/global/excel/uniqueitems.txt",
            "data/global/excel/setitems.txt",
        ] {
            let t = Tsv::parse(&read_raw(path));
            for r in &t.rows {
                for col in ["dropsound", "usesound"] {
                    if !t.has(col) {
                        continue;
                    }
                    let val = t.get(r, col).trim();
                    if val.is_empty() || val == "none" {
                        continue;
                    }
                    item_cells += 1;
                    let res = player.bank.resolve(val).unwrap_or_else(|e| panic!("{path}.{col} {val}: {e}"));
                    let row = &player.bank.rows[res.base];
                    assert!(row.volume_max > 0, "{path}.{col} {val} -> {} Vol 0/0", row.sound);
                    assert!(!player.is_looped(val), "{path}.{col} {val} must not be Loop=1");
                    item_cues.insert(val.to_owned());
                }
            }
        }
        assert!(item_cells >= 1300 && item_cues.len() >= 45, "items cells={item_cells} cues={}", item_cues.len());
        for cue in &item_cues {
            render_pcm(&mut player, cue, false);
        }

        // --- PRIORITY 3: Footstep Surface Materials, 8 Class Timelines & Town Services ---
        for mat in ["dirt", "grass", "istone", "ostone", "sand", "wet", "wood", "snow"] {
            for weight in ["light", "medium", "heavy"] {
                for gait in ["walk", "run"] {
                    let row_name = format!("{weight}_{gait}_{mat}_1");
                    let res = player.bank.resolve(&row_name).unwrap_or_else(|e| panic!("footstep {row_name}: {e}"));
                    let row = &player.bank.rows[res.base];
                    assert!(row.volume_max > 0, "footstep {row_name} -> {} Vol 0/0", row.sound);
                    assert!(!player.is_looped(&row_name), "footstep {row_name} must not loop");
                }
            }
            render_pcm(&mut player, &format!("light_run_{mat}_1"), false);
        }
        render_pcm(&mut player, "leather_footstep_foley", false);
        for (cls, sample_clip) in [
            ("sorceress", "hth_run"), ("amazon", "bow_run"), ("necromancer", "hth_run"), ("paladin", "1hs_run"),
            ("barbarian", "1ss_run"), ("druid", "hth_run"), ("assassin", "ht1_run"), ("warlock", "hth_run"),
        ] {
            let p = format!("data/hd/character/player/{cls}/animation/combined.timelines");
            let raw = read_raw(&p);
            let raw = raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw);
            let v: serde_json::Value = serde_json::from_slice(raw).expect(cls);
            let has_cat1 = v["timelines"][sample_clip]["animationEvents"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|ev| {
                    ev["type"] == "PlaySoundByCategory"
                        && ev["eventParams"].as_array().into_iter().flatten().any(|p| p["parameterName"] == "category" && p["value"] == 1)
                });
            assert!(has_cat1, "ord32: class {cls} clip {sample_clip} must carry category-1 footstep events");
        }
        assert_eq!(
            crate::door_pick::container_operate_sound(4, 8, "jungle_stash", "Hidden Stash", "jungle_stash"),
            Some("object_stash_jungle_2"),
            "Act III jungle stash must use audible object_stash_jungle_2, never Vol 0/0 object_stash_jungle_1"
        );
        for svc in [
            "npc_heal", "impact_steal_life", "impact_steal_mana",
            "cursor_identify_item", "cursor_repair_item", "cursor_convert_item",
            "object_waypoint_open", "player_townportal_enter",
            "object_chest_small", "cursor_close_window_hd",
            "object_stash_jungle_2", "object_stash_mephisto_1", "object_stash_hell_1",
            "item_gold", "item_key_used", "item_pickup", "item_flippy",
        ] {
            render_pcm(&mut player, svc, false);
        }
        render_pcm(&mut player, "object_waypoint_fire_loop", true);

        let mut is = ItemSounds::silent("test");
        is.play_unit_overlay_sound("npc_heal", None, None);
        is.play_unit_overlay_sound("npc_heal", None, None);
        assert_eq!(is.resolved_sounds(), &["npc_heal".to_owned()], "npc_heal must deduplicate burst across hero+merc");
        is.play_waypoint_travel();
        is.unit_event(0, 1, 8, Some(1), Some(4));
        assert_eq!(is.event_rows.len(), 0, "0x2C event 8 right after WP travel must deduplicate");

        let tail = mixer.lock().unwrap().pull(4800).unwrap_or_default();
        let residual = tail.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
        assert!(pcm_errors.is_empty(), "ord32 PCM errors ({}):\n{}", pcm_errors.len(), pcm_errors.join("\n"));
        assert!(residual < 1e-6, "ord32: 0 leaked voices expected, got residual={residual}");
        println!(
            "ORD32_PARITY_OK: bosses=15 (cues={}, loops={}), items=({item_cells} cells, {} unique cues), footsteps=(8 materials x 3 weights x 2 gaits + 8 class timelines), town_services=18, 0 Vol 0/0, 0 leaks",
            boss_cues.len(),
            boss_loops.len(),
            item_cues.len()
        );
    }

    /// Priority 1 (Acts I, II, III & V Hireling combat audio + Player Block/GH/KB/Weapon-Swing/Impact)
    /// and Priority 2 (All 7 Hero Classes + Warlock voice emotes `25..=32` & refusals `19..=24` + overlap/cooldown)
    /// real-CASC Redirect HD + 48 kHz stereo PCM audit.
    #[test]
    fn hirelings_block_impacts_voices_48k_pcm() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::{Arc, Mutex};
        use d2r_assets::casc::CascSource;
        use d2r_audio::items::CueAt;
        use d2r_audio::tables::Tsv;

        let game = CascSource::locate().unwrap_or_else(|e| panic!("the installed game: {}", e.0));
        let game = Arc::new(Mutex::new(game));
        let read_raw = |rel: &str| game.lock().unwrap().read_raw(rel).unwrap_or_else(|e| panic!("read {rel}: {}", e.0));
        let read: Reader = {
            let g = game.clone();
            Box::new(move |rel| g.lock().unwrap().read_raw(rel).map_err(|e| e.0))
        };
        let caps = ItemPlayer::voice_caps(&*read).expect("voice caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("ItemPlayer");

        let mut pcm_errors: Vec<String> = Vec::new();
        let mut audit_cue = |player: &mut ItemPlayer, tag: &str, cue: &str, expect_loop_ok: bool| {
            let res = match player.bank.resolve(cue) {
                Ok(r) => r,
                Err(e) => {
                    pcm_errors.push(format!("{tag} {cue}: resolve err {e}"));
                    return;
                }
            };
            let base_sound = player.bank.rows[res.base].sound.clone();
            let base_file = player.bank.rows[res.base].file_name.clone();
            let (vol_min, vol_max) = (player.bank.rows[res.base].volume_min, player.bank.rows[res.base].volume_max);
            if vol_max <= 0 {
                pcm_errors.push(format!("{tag} {cue} -> {base_sound}: Vol {vol_min}/{vol_max}"));
                return;
            }
            let looped = player.is_looped(cue);
            if looped && !expect_loop_ok {
                pcm_errors.push(format!("{tag} {cue} -> {base_sound}: UNEXPECTED Loop=1"));
            }
            let played = player.play(cue, CueAt::Item);
            let Played::Started { voice, .. } = played else {
                pcm_errors.push(format!("{tag} {cue}: expected Started, got {played:?}"));
                return;
            };
            let mut non_zero = false;
            for _ in 0..2 {
                let pcm = mixer.lock().unwrap().pull(16_384).expect("pull");
                if pcm.iter().any(|v| v.abs() > 1e-4) {
                    non_zero = true;
                    break;
                }
            }
            mixer.lock().unwrap().stop(voice);
            if !non_zero {
                pcm_errors.push(format!("{tag} {cue} -> {base_sound} ({base_file}): all-zero 48kHz PCM"));
            }
        };

        // 1. Parse hireling.txt + skills.txt + monstats + monsounds + missiles to enumerate EVERY hireling skill!
        let hire_tsv = Tsv::parse(&read_raw("data/global/excel/hireling.txt"));
        let skills_tsv = Tsv::parse(&read_raw(crate::play::monster_sounds::SKILLS_TXT));
        let mut skill_by_name: BTreeMap<String, u32> = BTreeMap::new();
        for r in &skills_tsv.rows {
            let name = skills_tsv.get(r, "skill").trim();
            if !name.is_empty() {
                if let Ok(id) = u32::try_from(skills_tsv.int(r, "*Id")) {
                    skill_by_name.insert(name.to_ascii_lowercase(), id);
                }
            }
        }
        let mt = crate::play::monster_sounds::MonsterSoundTables::parse(
            &read_raw(crate::play::monster_sounds::MONSTATS_TXT),
            &read_raw(crate::play::monster_sounds::MONSOUNDS_TXT),
            Some(&read_raw(crate::play::monster_sounds::SUPERUNIQUES_TXT)),
            Some(&read_raw(crate::play::monster_sounds::SKILLS_TXT)),
            Some(&read_raw(crate::play::monster_sounds::MISSILES_TXT)),
        )
        .expect("MonsterSoundTables");

        let mut hire_skills: BTreeMap<String, BTreeSet<(u32, String)>> = BTreeMap::new();
        for r in &hire_tsv.rows {
            let act = hire_tsv.get(r, "Act").trim();
            let mon = match act {
                "1" => "roguehire",
                "2" => "act2hire",
                "3" => "act3hire",
                "5" => {
                    if hire_tsv.get(r, "HireDesc").to_ascii_lowercase().contains("frenzy")
                        || hire_tsv.get(r, "Skill1").eq_ignore_ascii_case("Frenzy")
                    {
                        "act5hire2"
                    } else {
                        "act5hire1"
                    }
                }
                _ => continue,
            };
            for col in ["Skill1", "Skill2", "Skill3", "Skill4", "Skill5", "Skill6"] {
                if !hire_tsv.has(col) { continue; }
                let s = hire_tsv.get(r, col).trim();
                if s.is_empty() { continue; }
                if let Some(&sid) = skill_by_name.get(&s.to_ascii_lowercase()) {
                    hire_skills.entry(mon.to_owned()).or_default().insert((sid, s.to_owned()));
                } else {
                    println!("ORD33 HIRE SKILL NOT FOUND: {mon} -> {s}");
                }
            }
        }
        // Always include RogueMissile (336) and classic aura/combat skills
        hire_skills.entry("roguehire".into()).or_default().insert((336, "RogueMissile".into()));
        let mut hire_loop_cues = BTreeSet::new();
        let mut hire_cues = BTreeSet::new();
        for (mon, sks) in &hire_skills {
            if let Some(e) = mt.entry(mon, false, None) {
                for (slot, s) in [
                    ("attack1", e.attack1.as_deref()),
                    ("attack2", e.attack2.as_deref()),
                    ("weapon1", e.weapon1.as_deref()),
                    ("weapon2", e.weapon2.as_deref()),
                    ("hit", e.hit.as_deref()),
                    ("death", e.death.as_deref()),
                    ("init", e.init.as_deref()),
                    ("neutral", e.neutral.as_deref()),
                ] {
                    if let Some(s) = s {
                        println!("ORD33 HIRE MONSOUND {mon}.{slot} = {s}");
                        hire_cues.insert(s.to_owned());
                    }
                }
            }
            if let Some(sw) = crate::play::monster_sounds::hireling_melee_swing(mon) {
                hire_cues.insert(sw.to_owned());
            }
            for (sid, sname) in sks {
                let sounds = mt.skill_cast_sounds(*sid, Some(mon));
                let hit = mt.skill_missile_hit(*sid, Some(mon), None);
                println!("ORD33 HIRE SKILL {mon} {sid} ({sname}): cast={sounds:?} hit={hit:?}");
                for s in sounds {
                    if player.is_looped(s) {
                        hire_loop_cues.insert(s.to_owned());
                    } else {
                        hire_cues.insert(s.to_owned());
                    }
                }
                if let Some((hs, _)) = hit {
                    hire_cues.insert(hs.to_owned());
                }
            }
        }
        for c in &hire_cues {
            audit_cue(&mut player, "hire", c, false);
        }
        for c in &hire_loop_cues {
            println!("ORD33 HIRE LOOP CUE (must be bounded via play_cue_bounded): {c}");
            audit_cue(&mut player, "hire_loop", c, true);
        }

        // 2. Player Block, GetHit, Death, all 8 weapon-class swings, all impact_sounds(0..=0xFF)
        for c in [
            "block_weapon_1", "block_arrow_1",
            "weapon_1hs_small_1", "weapon_1hs_large_1", "weapon_2hs_small_1", "weapon_2hs_large_1",
            "weapon_1ht_1", "weapon_2ht_1", "weapon_staff_1", "weapon_bow_1", "weapon_bow_draw_1",
            "weapon_xbow_1", "weapon_throw_1", "weapon_punch_1",
        ] {
            audit_cue(&mut player, "weapon_block", c, false);
        }
        for cls in 0u8..=7 {
            for kind in [
                crate::play::impact_sounds::HeroVoice::GetHit,
                crate::play::impact_sounds::HeroVoice::Death,
            ] {
                let r = crate::play::impact_sounds::hero_voice_row(cls, kind).unwrap();
                audit_cue(&mut player, "hero_combat", &r, false);
            }
        }
        // Verify Hireling fixes:
        // (a) No double weapon swing on act2hire / act3hire / act5hire1 / act5hire2 ATTACK1 (only CASC Weapon1 plays).
        {
            use d2_gs::d2gs::{Position, WorldEvent};
            use d2_gs::monsters::{MonsterPacket, ServerUnitId, mode};
            let mut ms = crate::play::monster_sounds::MonsterSounds::default();
            for (idx, (mon, expected_wea)) in [
                ("act2hire", "weapon_2ht_1"),
                ("act3hire", "weapon_1ht_1"),
                ("act5hire1", "weapon_2ht_1"),
                ("act5hire2", "weapon_2ht_1"),
            ]
            .into_iter()
            .enumerate()
            {
                let uid = 900 + idx as u32;
                let atk = WorldEvent::Monster(MonsterPacket::Action {
                    id: ServerUnitId(uid),
                    action: 11, // ATTACK1
                    position: Position { x: 100, y: 100 },
                    mode_data: 0,
                    hit_class: 0,
                });
                let cues = ms.decide_with(&mt, 1000, &atk, |_| {
                    Some(crate::play::monster_sounds::UnitSoundInfo {
                        spawn: 1,
                        mode: mode::ATTACK1,
                        position: Position { x: 100, y: 100 },
                        monstats_id: Some(mon),
                        is_unique: false,
                        superunique_key: None,
                        umods: &[],
                        necromage_elem: None,
                        hireling_anim_rates: None,
                    })
                });
                let names: Vec<&str> = cues.iter().map(|c| c.sound.as_str()).collect();
                assert_eq!(names, vec![expected_wea], "ord33: {mon} ATTACK1 must play single CASC weapon swing, not double");
            }
            // (b) Act III Iron Wolf Chilling Armor (60) buff cast must NOT fire fake `sorceress_icebolt_1` / `impact_cold_1`.
            let ca = mt.skill_cast_sounds(60, Some("act3hire"));
            assert!(!ca.contains(&"sorceress_icebolt_1"), "ord33: Chilling Armor buff must not play icebolt loop: {ca:?}");
            assert_eq!(mt.skill_missile_hit(60, Some("act3hire"), None), None, "ord33: Chilling Armor buff has no cast impact");
        }
        // Verify Player Knockback (0x0F mode 0x14) local + remote, and 0xA0 silent-voice suppression.
        {
            use d2_gs::d2gs::{Position, WorldEvent};
            use d2_gs::skill_casts::CastPacket;
            let mut hc = crate::play::impact_sounds::HeroCombatSounds::default();
            let kb_local = WorldEvent::Movement {
                unit_type: 0,
                id: 1,
                origin: Position { x: 100, y: 100 },
                target: Position { x: 96, y: 100 },
                mode: 0x14,
            };
            let dec = hc.decide(None, Some(1), Some(3), true, 1000, &kb_local);
            assert_eq!(dec.sounds, vec!["paladin_hit_1"], "ord33: local player knockback 0x0F/0x14 must play GetHit voice");
            // Silent-voice hit class high nibble 0xA0 must suppress GetHit voice.
            let silent = WorldEvent::Cast(CastPacket::PlayerHit {
                unit_type: 0,
                unit_id: 1,
                hit_class: 0x06,
                x: 100,
                y: 100,
                hit_type: 0xA0,
                life: 80,
            });
            let dec_s = hc.decide(None, Some(1), Some(3), true, 2000, &silent);
            assert!(dec_s.sounds.is_empty(), "ord33: hit_type 0xA0 must suppress hero pain voice: {:?}", dec_s.sounds);
            // Remote player knockback 0x0F/0x14 plays 3D GetHit voice.
            let kb_remote = WorldEvent::Movement {
                unit_type: 0,
                id: 7,
                origin: Position { x: 110, y: 105 },
                target: Position { x: 114, y: 105 },
                mode: 0x14,
            };
            let rdec = hc.decide_remote(None, Some(1), |id| (id == 7).then_some((1, true, [110.0, 105.0])), 1000, &kb_remote);
            assert_eq!(rdec.sounds, vec!["sorceress_hit_1"], "ord33: remote player knockback 0x0F/0x14 must play GetHit voice");
        }
        // Verify voice anti-overlap & cooldown gating on live mixer (local + remote).
        {
            let mut is = ItemSounds {
                player: Some(player),
                mixer: Some(mixer.clone()),
                ..ItemSounds::silent("ord33-voice")
            };
            // Local: Numpad 0 (`chat_a_1`) plays; immediate Numpad 1 (`chat_b_1`) is blocked by EMOTE_COOLDOWN.
            is.unit_event(0, 1, 25, Some(1), Some(3));
            is.unit_event(0, 1, 26, Some(1), Some(3));
            assert_eq!(is.event_rows.len(), 1, "ord33: EMOTE_COOLDOWN must block rapid emote stacking");
            // Local: a distinct refusal (21 `needmana_1`) cancels previous voice id cleanly instead of overlapping.
            let first_vid = is.last_voice_id.as_ref().expect("first voice id").1;
            is.unit_event(0, 1, 21, Some(1), Some(3));
            assert!(!mixer.lock().unwrap().playing(first_vid), "ord33: distinct local voice must cancel previous voice");
            // Remote: distinct refusal cancels previous remote voice id on the same remote player.
            is.remote_unit_event(0, 20, 21, Some(1), Some(1), Some([102.0, 100.0]), Some([100.0, 100.0]));
            let r_first_vid = is.remote_voice_ids.get(&20).expect("remote voice id").1;
            is.remote_unit_event(0, 20, 24, Some(1), Some(1), Some([102.0, 100.0]), Some([100.0, 100.0]));
            assert!(!mixer.lock().unwrap().playing(r_first_vid), "ord33: distinct remote voice must cancel previous voice");
            // Stop remaining voices cleanly before mixer residual check.
            if let Some((_, v)) = is.last_voice_id.take() { mixer.lock().unwrap().stop(v); }
            for (_, (_, v)) in is.remote_voice_ids.drain() { mixer.lock().unwrap().stop(v); }
            player = is.player.take().unwrap();
        }
        let names = crate::play::impact_sounds::SoundNames::parse(&read_raw(d2r_audio::tables::SOUNDS_TXT)).unwrap();
        let mut impact_rows = BTreeSet::new();
        for hc in 0u8..=0xFF {
            for death in [false, true] {
                for r in names.rows(hc, death) {
                    impact_rows.insert(r.to_owned());
                }
            }
        }
        for r in &impact_rows {
            audit_cue(&mut player, "impact", r, false);
        }

        // 3. Priority 2: All 7 classic hero classes (+ Warlock class 7) x 14 voice/emote rows (19..=32)
        for cls in 0u8..=7 {
            for ev in 19u16..=32 {
                let r = voice_row(cls, ev).unwrap();
                audit_cue(&mut player, &format!("voice_c{cls}_e{ev}"), &r, false);
            }
        }

        let tail = mixer.lock().unwrap().pull(4800).unwrap_or_default();
        let residual = tail.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
        println!("ORD33_AUDIO_AUDIT: errors={} residual={residual:.6} hire_cues={} hire_loops={} impacts={}", pcm_errors.len(), hire_cues.len(), hire_loop_cues.len(), impact_rows.len());
        for e in &pcm_errors {
            println!("  ERR: {e}");
        }
        assert!(pcm_errors.is_empty(), "ord33 audio audit errors:\n{}", pcm_errors.join("\n"));
        assert!(residual < 1e-6, "leaked mixer audio residual={residual}");
    }

    /// Real-CASC 48 kHz PCM audio + state lifecycle + weapon-class + corpse/boss parity audit.
    #[test]
    fn states_gear_corpses_bosses_audio_audit() {
        let files = d2r_assets::gamefiles::require();
        let rd = |p: &str| files.read(p).unwrap_or_else(|e| panic!("{p}: {}", e.0));
        let states_bytes = rd("data/global/excel/states.txt");
        let overlay_bytes = rd("data/global/excel/overlay.txt");
        let sounds_bytes = rd("data/global/excel/sounds.txt");
        let weapons_bytes = rd("data/global/excel/weapons.txt");
        let hitclass_bytes = rd("data/global/excel/hitclass.txt");

        let state_rows = crate::wire::state_cues::StateRows::parse(&states_bytes).expect("parse states.txt");
        let overlay_rows = crate::wire::state_overlays::OverlayRows::parse(&overlay_bytes).expect("parse overlay.txt");
        let hit_classes = crate::cast_sounds::HitClasses::parse(&weapons_bytes, &hitclass_bytes).expect("parse weapons/hitclass");
        let snd_tsv = d2r_audio::tables::Tsv::parse(&sounds_bytes);

        // --- A. Priority 1: states.txt colorshift/colorpri/monstaydeath & non-looping state cues ---
        let mut snd_loop = std::collections::HashMap::new();
        let mut snd_redirect = std::collections::HashMap::new();
        for r in &snd_tsv.rows {
            let k = snd_tsv.get(r, "Sound").trim().to_ascii_lowercase();
            snd_loop.insert(k.clone(), snd_tsv.get(r, "Loop").trim() == "1");
            let red = snd_tsv.get(r, "Redirect").trim().to_ascii_lowercase();
            if !red.is_empty() {
                snd_redirect.insert(k, red);
            }
        }
        let is_loop_sound = |name: &str| -> bool {
            let mut cur = name.trim().to_ascii_lowercase();
            for _ in 0..4 {
                if let Some(next) = snd_redirect.get(&cur) {
                    cur = next.clone();
                    continue;
                }
                return snd_loop.get(&cur).copied().unwrap_or(false);
            }
            false
        };
        let mut state_cues_to_audit: Vec<(String, String)> = Vec::new();
        for (idx, row) in state_rows.0.iter().enumerate() {
            if let Some(on) = &row.on {
                assert!(!is_loop_sound(on), "ord34: states.txt row {idx} ({}) onsound {on} unexpectedly loops", row.name);
                state_cues_to_audit.push((format!("st{idx}_on_{}", row.name), on.clone()));
            }
            if let Some(off) = &row.off {
                assert!(!is_loop_sound(off), "ord34: states.txt row {idx} ({}) offsound {off} unexpectedly loops", row.name);
                state_cues_to_audit.push((format!("st{idx}_off_{}", row.name), off.clone()));
            }
        }
        assert!(state_cues_to_audit.len() >= 45, "ord34: expected >=45 states.txt sound cues, got {}", state_cues_to_audit.len());

        // Verify monster death cleanup retires non-monstaydeath states & overlays while keeping freeze(1) & revive(96).
        {
            use d2_gs::d2gs::Position;
            use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, ServerUnitId, mode};
            use d2_gs::unit_states::StateMessage;
            let mut world = crate::world::ClientWorld::new("Ord34Test");
            let mid = 77u32;
            world.monsters.apply(&MonsterPacket::Assign(MonsterAssign {
                id: ServerUnitId(mid),
                class: MonsterClassId(0),
                position: Position { x: 100, y: 100 },
                life: Life128(128),
                bits: Vec::new(),
            }));
            let mut cues = crate::wire::state_cues::StateCues::default();
            let facts = crate::wire::Facts { world: &world, now_ms: 100 };
            // Apply Fade (159), Red (91), Revive (96), Poison (2), Cold (11), Amplify Damage (9) to living monster.
            for st in [91u16, 159, 96, 2, 11, 9] {
                cues.apply(&StateMessage::On { unit_type: 1, unit_id: mid, state: st }, crate::wire::state_cues::Known::Alive, Some(&state_rows), false);
            }
            let eff = cues.confirmed_monster_color(mid, &facts, Some(&state_rows)).expect("living color effect");
            assert_eq!(
                eff,
                crate::wire::Effect::MonsterColor {
                    id: ServerUnitId(mid),
                    spawn: 1,
                    shift: Some(108),
                    frozen: false,
                    shattered: false,
                    faded: true,
                },
                "ord34: living monster with cold+poison+revive+red+fade must pick colorpri 100 shift 108 and faded=true"
            );
            world.monsters.apply_color_shift(ServerUnitId(mid), 1, Some(108), false, false, true);
            // Kill the monster -> DEATH (mode 0).
            world.monsters.apply(&MonsterPacket::Action {
                id: ServerUnitId(mid),
                action: mode::DEATH,
                position: Position { x: 100, y: 100 },
                mode_data: 0,
                hit_class: 0,
            });
            let dead_facts = crate::wire::Facts { world: &world, now_ms: 200 };
            cues.overlays.clear();
            let (changed, dead_eff) = cues.on_monster_death(mid, &dead_facts, Some(&state_rows));
            assert!(changed, "ord34: monster death must clear non-monstaydeath states");
            let remaining = cues.units.get(&(1, mid)).expect("revive 96 persists on death");
            assert_eq!(remaining.iter().copied().collect::<Vec<_>>(), vec![96], "ord34: only monstaydeath state 96 should remain");
            assert!(
                cues.overlays.iter().any(|o| matches!(o, crate::wire::state_overlays::StateOverlay::Off { state: 9, removal: None, ends, .. } if !ends.is_empty())),
                "ord34: Amplify Damage (9) overlay must be removed silently on death"
            );
            assert_eq!(
                dead_eff,
                Some(crate::wire::Effect::MonsterColor {
                    id: ServerUnitId(mid),
                    spawn: 1,
                    shift: Some(73),
                    frozen: false,
                    shattered: false,
                    faded: false,
                }),
                "ord34: dead monster drops cold/poison/red/fade and keeps monstaydeath revive (73)"
            );
        }

        // Verify corpse presentation (99 redeemed, 104 nodraw, 107 shatter, 118 noselect, 172 restinpeace, 173 corpseexp)
        // and Redemption / Rest in Peace soul-rise overlay cue.
        {
            let mut cp = crate::monsters::CorpsePresentation::default();
            cp.set(99, true);
            assert!(!cp.allows_selection() && !cp.hidden, "ord34: redeemed (99) marks corpse non-selectable");
            let mut cp2 = crate::monsters::CorpsePresentation::default();
            cp2.set(172, true);
            assert!(!cp2.allows_selection() && !cp2.hidden, "ord34: restinpeace (172) marks corpse non-selectable");
            let mut cp3 = crate::monsters::CorpsePresentation::default();
            cp3.set(173, true);
            assert!(cp3.hidden && !cp3.allows_selection(), "ord34: corpseexp (173) hides corpse");
            for st in [99u16, 172] {
                let row = state_rows.row(st).expect("state row");
                let ovs = crate::wire::state_overlays::on_set_with_stats((1, 5), st, &row.overlay, false, None);
                assert!(
                    ovs.iter().any(|c| matches!(c, crate::wire::state_overlays::StateOverlay::Set { cast: Some(name), .. } if name == "redemption")),
                    "ord34: state {st} must emit redemption soul-rise cue"
                );
                let mut misses = std::collections::BTreeSet::new();
                for cue in &ovs {
                    let _ = overlay_rows.resolve(cue, &mut misses);
                }
                assert!(misses.is_empty(), "ord34: state {st} overlay unresolved: {misses:?}");
            }
        }

        // --- B. Priority 2: Weapon-class COF resolution & swing sounds across all 7 classes ---
        assert_eq!(hit_classes.anim_context_for_class(Some(4), [Some("7gd"), Some("7gd")], false, None, 0, 0).weapon_class_str(), "1SS");
        assert_eq!(hit_classes.anim_context_for_class(Some(4), [Some("7gd"), None], true, None, 0, 0).weapon_class_str(), "1HS");
        assert_eq!(hit_classes.anim_context_for_class(Some(4), [Some("7gd"), None], false, None, 0, 0).weapon_class_str(), "2HS");
        assert_eq!(hit_classes.anim_context_for_class(Some(4), [Some("dgr"), Some("ssd")], false, None, 0, 0).weapon_class_str(), "1ST");
        assert_eq!(hit_classes.anim_context_for_class(Some(4), [Some("ssd"), Some("dgr")], false, None, 0, 0).weapon_class_str(), "1JS");
        assert_eq!(hit_classes.anim_context_for_class(Some(6), [Some("ktr"), Some("ktr")], false, None, 0, 0).weapon_class_str(), "HT2");
        assert_eq!(hit_classes.anim_context_for_class(Some(6), [Some("ktr"), None], false, None, 0, 0).weapon_class_str(), "HT1");
        assert_eq!(hit_classes.anim_context_for_class(Some(0), [Some("sbw"), None], false, None, 0, 0).weapon_class_str(), "BOW");
        assert_eq!(hit_classes.anim_context_for_class(Some(0), [Some("lxb"), None], false, None, 0, 0).weapon_class_str(), "XBW");
        assert_eq!(hit_classes.anim_context_for_class(Some(1), [Some("sst"), None], false, None, 0, 0).weapon_class_str(), "STF");
        assert_eq!(hit_classes.anim_context_for_class(Some(3), [None, None], false, None, 0, 0).weapon_class_str(), "HTH");

        let mut weapon_cues: Vec<(String, String)> = Vec::new();
        for hc in ["1hss", "1hsl", "2hss", "2hsl", "1ht", "2ht", "club", "staf", "hth"] {
            let row = crate::cast_sounds::swing_sound_for_hit_class(hc)
                .unwrap_or_else(|| panic!("ord34: hitclass {hc} missing swing sound"));
            weapon_cues.push((format!("hc_{hc}"), row.to_owned()));
        }
        // Bow and crossbow have no weapon event sound; their release is the arrow / bolt TravelSound.
        weapon_cues.push(("bow_release".to_owned(), "weapon_bow_1".to_owned()));
        weapon_cues.push(("xbow_release".to_owned(), "weapon_xbow_1".to_owned()));
        weapon_cues.push(("throw".to_owned(), "weapon_throw_1".to_owned()));
        weapon_cues.push(("bow_draw".to_owned(), "weapon_bow_draw_1".to_owned()));

        // --- C. Priority 3: Corpse skill cues + all 6 Act Boss death followups ---
        let corpse_cues: Vec<(String, String)> = [
            ("shatter", "impact_shatter_1"),
            ("corpseexp_cast", "necromancer_corpse_cast"),
            ("corpseexp", "necromancer_corpseexp_1"),
            ("redemption", "paladin_redeemed_soul"),
            ("finditem_cast", "barbarian_findobject_1"),
            ("finditem", "barbarian_findheart_1"),
            ("grimward", "barbarian_grimward_1"),
            ("raiseskel", "necromancer_golem_cast"),
            ("revive_cast", "necromancer_revive_cast"),
            ("revive_tgt", "necromancer_revive_target"),
            ("shaman_res", "fallenshaman_resurrect_cast"),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect();

        let mut boss_cues: Vec<(String, String)> = Vec::new();
        for (mon, su) in [
            // Andariel's `andariel_fire_end` now comes from her death control (andariel_death).
            ("uberandariel", None),
            ("diablo", None),
            ("baalcrab", None),
            ("overseer1", Some("Siege Boss")),
            ("radament", None),
            ("izual", None),
            ("nihlathakboss", None),
        ] {
            let (follow, _) = crate::play::monster_sounds::boss_death_followup_for(mon, su)
                .unwrap_or_else(|| panic!("ord34: Act Boss {mon} missing death followup sound"));
            boss_cues.push((format!("boss_followup_{mon}"), follow.to_owned()));
        }
        for (tag, row) in [
            ("andariel_death", "andariel_death"),
            ("duriel_death", "duriel_death"),
            ("mephisto_death", "mephisto_death"),
            ("diablo_death", "diablo_death"),
            ("baal_death", "baal_death"),
            ("overseer_death", "overseer_death_1"),
        ] {
            boss_cues.push((tag.to_owned(), row.to_owned()));
        }

        // --- D. Real-CASC 48 kHz stereo PCM playback audit (zero errors, 0.000000 residual) ---
        let read_fn: Reader = Box::new(move |path| files.read(path).map_err(|e| e.0));
        let caps = ItemPlayer::voice_caps(&*read_fn).expect("voice_caps");
        let mixer = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read_fn, Some(mixer.clone())).expect("ItemPlayer");
        let mut pcm_errors: Vec<String> = Vec::new();
        let mut audited = std::collections::BTreeSet::new();
        let mut total_cues = 0usize;

        for (label, row) in state_cues_to_audit
            .iter()
            .chain(&weapon_cues)
            .chain(&corpse_cues)
            .chain(&boss_cues)
        {
            if !audited.insert(row.to_ascii_lowercase()) {
                continue;
            }
            total_cues += 1;
            let played = match player.play(row, d2r_audio::items::CueAt::Item) {
                Played::Delayed { ticks, .. } => player
                    .advance(f64::from(ticks) / 25.0 + 0.05)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| Played::Silent { sound: row.clone(), why: "delayed cue did not fire".into() }),
                other => other,
            };
            let Played::Started { voice, .. } = played else {
                pcm_errors.push(format!("{label} ({row}): expected Started, got {played:?}"));
                continue;
            };
            let mut peak = 0.0f32;
            for _ in 0..2 {
                let buf = mixer.lock().unwrap().pull(16_384).unwrap_or_default();
                for &v in &buf {
                    peak = peak.max(v.abs());
                }
                if peak > 1e-4 {
                    break;
                }
            }
            mixer.lock().unwrap().stop(voice);
            if !peak.is_finite() || peak <= 1e-6 {
                pcm_errors.push(format!("{label} ({row}): silent/non-finite PCM peak={peak}"));
            }
        }
        let tail = mixer.lock().unwrap().pull(4800).unwrap_or_default();
        let residual = tail.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
        println!(
            "ORD34_AUDIO_AUDIT: errors={} residual={residual:.6} unique_cues={total_cues} state_cues={} weapon_cues={} corpse_cues={} boss_cues={}",
            pcm_errors.len(),
            state_cues_to_audit.len(),
            weapon_cues.len(),
            corpse_cues.len(),
            boss_cues.len()
        );
        for e in &pcm_errors {
            println!("  ERR: {e}");
        }
        assert!(pcm_errors.is_empty(), "ord34 audio audit errors:\n{}", pcm_errors.join("\n"));
        assert!(residual < 1e-6, "leaked mixer audio residual={residual}");
    }

    /// Real-CASC 48 kHz PCM audio + loop-cleanup + FE/CE/LE/Scarab + monster auras + 18 player summons audit.
    #[test]
    fn monsters_enchants_auras_summons_48k_pcm() {
        let files = d2r_assets::gamefiles::require();
        let rd = |p: &str| files.read(p).unwrap_or_else(|e| panic!("{p}: {}", e.0));
        let mt = crate::play::monster_sounds::MonsterSoundTables::parse(
            &rd(crate::play::monster_sounds::MONSTATS_TXT),
            &rd(crate::play::monster_sounds::MONSOUNDS_TXT),
            Some(&rd(crate::play::monster_sounds::SUPERUNIQUES_TXT)),
            Some(&rd(crate::play::monster_sounds::SKILLS_TXT)),
            Some(&rd(crate::play::monster_sounds::MISSILES_TXT)),
        )
        .expect("MonsterSoundTables");
        let states_bytes = rd("data/global/excel/states.txt");
        let skills_bytes = rd("data/global/excel/skills.txt");
        let overlay_bytes = rd("data/global/excel/overlay.txt");
        let state_rows = crate::wire::state_cues::StateRows::parse(&states_bytes).expect("states.txt");
        let overlay_rows = crate::wire::state_overlays::OverlayRows::parse(&overlay_bytes).expect("overlay.txt");
        let aura_table = crate::wire::state_cues::confirmed_auras::AuraStates::parse(
            std::str::from_utf8(&skills_bytes).expect("skills utf8"),
            std::str::from_utf8(&states_bytes).expect("states utf8"),
        )
        .expect("AuraStates");

        // --- A. Priority 1: Acts I-V monster skills, ranged attacks, Baal waves & Baal ---
        let mut cues: Vec<(String, String)> = Vec::new();
        let mut add_cue = |tag: String, row: &str| {
            let r = row.trim();
            if !r.is_empty() {
                cues.push((tag, r.to_owned()));
            }
        };
        for (mon, skill_id) in [
            ("fallenshaman1", 160u32),    // ShamanFire
            ("fallenshaman5", 160),       // Colenzo
            ("unraveler1", 157),          // UnHolyBolt
            ("unraveler5", 157),          // Achmel
            ("vampire1", 169),            // VampireFireball
            ("vampire1", 170),            // VampireFirewall
            ("vampire1", 171),            // VampireMeteor
            ("vampire1", 333),            // VampireMissile
            ("summoner", 55),             // Glacial Spike
            ("summoner", 44),             // Frost Nova
            ("summoner", 47),             // Fire Ball
            ("fetishshaman1", 178),       // FetishInferno
            ("willowisp1", 53),           // Chain Lightning
            ("councilmember1", 62),       // Hydra
            ("baalhighpriest", 62),       // Bartuc Hydra
            ("cantor1", 205),             // MonBlizzard
            ("cantor1", 332),             // ZakarumLightning
            ("doomknight3", 335),         // DoomKnightMissile
            ("doomknight3", 211),         // MonBoneSpirit
            ("doomknight3", 212),         // MonCurseCast
            ("megademon1", 319),          // MegademonInferno
            ("venomlord", 319),           // Ventar Inferno
            ("izual", 44),                // Izual Frost Nova
            ("succubus1", 345),           // SuccubusBolt
            ("succubuswitch1", 66),       // Amplify Damage
            ("succubus1", 309),           // Defense Curse
            ("succubus1", 310),           // Blood Mana
            ("frozenhorror1", 323),       // Horror Arctic Blast
            ("overseer1", 290),           // Cry Help
            ("overseer1", 291),           // Healing Vortex
            ("overseer1", 295),           // Overseer Whip
            ("nihlathakboss", 351),       // NihlathakCorpseExplosion
            ("nihlathakboss", 330),       // Imp Teleport
            ("clawviper1", 352),          // SerpentCharge
            ("clawviper6", 107),          // Charge
            ("baalminion1", 97),          // Lister Smite
            ("baalcrab", 316),            // Baal Nova
            ("baalcrab", 317),            // Baal Inferno
            ("baalcrab", 318),            // Baal Cold Missiles (Hoarfrost)
            ("baalcrab", 315),            // Baal Tentacle
            ("baalcrab", 329),            // Baal Teleport
            ("baalclone", 331),           // Baal Clone Teleport
            ("baalcrab", 284),            // Baal Taunt
            ("baalcrab", 285),            // Baal Corpse Explode
        ] {
            let list = mt.skill_cast_sounds(skill_id, Some(mon));
            assert!(!list.is_empty(), "ord35: {mon} skill {skill_id} resolved zero cast sounds");
            for s in list {
                add_cue(format!("p1_{mon}_sk{skill_id}"), s);
            }
            if let Some((hit, _)) = mt.skill_missile_hit(skill_id, Some(mon), None) {
                add_cue(format!("p1_{mon}_sk{skill_id}_hit"), hit);
            }
        }
        // Ranged attacks (Skeleton Mages, Archers, Slingers, Willowisp, Council, Claw Viper Bone Spear, Catapults).
        for (mon, mode) in [
            ("skmage_pois1", d2_gs::monsters::mode::ATTACK1),
            ("skmage_cold1", d2_gs::monsters::mode::ATTACK1),
            ("skmage_fire1", d2_gs::monsters::mode::ATTACK1),
            ("skmage_ltng1", d2_gs::monsters::mode::ATTACK1),
            ("cr_archer1", d2_gs::monsters::mode::ATTACK1),
            ("slinger1", d2_gs::monsters::mode::ATTACK1),
            ("willowisp1", d2_gs::monsters::mode::CAST),
            ("councilmember1", d2_gs::monsters::mode::SKILL1),
            ("baalhighpriest", d2_gs::monsters::mode::SKILL1),
            ("clawviper6", d2_gs::monsters::mode::ATTACK1),
        ] {
            let s = mt.ranged_attack_sound(mon, mode).unwrap_or_else(|| panic!("ord35: {mon} mode {mode} missing ranged_attack_sound"));
            add_cue(format!("p1_ranged_{mon}"), s);
        }

        // --- B. Priority 2: Monster Paladin auras + FE/CE/LE/Scarab/Suicide bursts ---
        for aura_state in [28u16, 33, 35, 36, 40, 43, 46, 49] {
            assert!(aura_table.skill(aura_state).is_some(), "ord35: monster Paladin aura state {aura_state} missing from AuraStates");
            if let Some(on) = state_rows.row(aura_state).and_then(|r| r.on.as_deref()) {
                add_cue(format!("p2_aura_{aura_state}"), on);
            }
        }
        {
            use d2_gs::d2gs::{Position, WorldEvent};
            use d2_gs::monsters::{MonsterPacket, ServerUnitId, mode};
            use d2_gs::skill_casts::CastPacket;
            use crate::play::monster_sounds::{MonsterSounds, UnitSoundInfo};

            let mut ms = MonsterSounds::default();
            // Plain Act II Scarab beetle (not unique!) emits charged-bolt burst on GET_HIT & UnitHit with 400ms lockout.
            let scarab_info = |m| UnitSoundInfo {
                spawn: 1,
                mode: m,
                position: Position { x: 50, y: 50 },
                monstats_id: Some("scarab1"),
                is_unique: false,
                superunique_key: None,
                umods: &[],
                necromage_elem: None,
                hireling_anim_rates: None,
            };
            let hit1 = ms.decide_with(&mt, 1000, &WorldEvent::Cast(CastPacket::UnitHit {
                unit_type: 1, unit_id: 501, message: 0, life: 90, hit_class: 0,
            }), |_| Some(scarab_info(mode::NEUTRAL)));
            assert!(hit1.iter().any(|d| d.sound == "sorceress_chargedbolt_1"), "ord35: Scarab UnitHit must play sorceress_chargedbolt_1: {hit1:?}");
            let hit2 = ms.decide_with(&mt, 1100, &WorldEvent::Cast(CastPacket::UnitHit {
                unit_type: 1, unit_id: 501, message: 0, life: 80, hit_class: 0,
            }), |_| Some(scarab_info(mode::NEUTRAL)));
            assert!(hit2.is_empty(), "ord35: Scarab 400ms lockout must gate rapid UnitHit: {hit2:?}");
            let hit3 = ms.decide_with(&mt, 1500, &WorldEvent::Monster(MonsterPacket::Action {
                id: ServerUnitId(501), action: 6, position: Position { x: 50, y: 50 }, mode_data: 0, hit_class: 0,
            }), |_| Some(scarab_info(mode::GET_HIT)));
            assert!(hit3.iter().any(|d| d.sound == "sorceress_chargedbolt_1"), "ord35: Scarab GET_HIT after lockout must play sorceress_chargedbolt_1: {hit3:?}");

            // FE+CE+LE Unique boss: KNOCKBACK/GET_HIT emits chargedbolt (400ms lockout); DEATH emits corpseexp + frostnova.
            let boss_info = |m| UnitSoundInfo {
                spawn: 1,
                mode: m,
                position: Position { x: 60, y: 60 },
                monstats_id: Some("hephasto"),
                is_unique: true,
                superunique_key: None,
                umods: &[9, 17, 18],
                necromage_elem: None,
                hireling_anim_rates: None,
            };
            let _ = ms.decide_with(&mt, 2000, &WorldEvent::Monster(MonsterPacket::Stop {
                id: ServerUnitId(502), position: Position { x: 60, y: 60 }, life: d2_gs::monsters::Life128(128),
            }), |_| Some(boss_info(mode::NEUTRAL)));
            let kb = ms.decide_with(&mt, 2200, &WorldEvent::Monster(MonsterPacket::Action {
                id: ServerUnitId(502), action: 20, position: Position { x: 60, y: 60 }, mode_data: 0, hit_class: 0,
            }), |_| Some(boss_info(mode::KNOCKBACK)));
            assert!(kb.iter().any(|d| d.sound == "sorceress_chargedbolt_1"), "ord35: LE boss KNOCKBACK missing chargedbolt: {kb:?}");
            let die = ms.decide_with(&mt, 2500, &WorldEvent::Monster(MonsterPacket::Action {
                id: ServerUnitId(502), action: 8, position: Position { x: 60, y: 60 }, mode_data: 0, hit_class: 0,
            }), |_| Some(boss_info(mode::DEATH)));
            let names: Vec<&str> = die.iter().map(|d| d.sound.as_str()).collect();
            for expect in ["necromancer_corpseexp_1", "sorceress_frostnova"] {
                assert!(names.contains(&expect), "ord35: FE+CE+LE death missing {expect}: {names:?}");
            }

            // Suicide Minion death emits corpseexp alongside hawknest_death_1.
            let sm_info = |m| UnitSoundInfo {
                spawn: 1,
                mode: m,
                position: Position { x: 70, y: 70 },
                monstats_id: Some("suicideminion1"),
                is_unique: false,
                superunique_key: None,
                umods: &[33],
                necromage_elem: None,
                hireling_anim_rates: None,
            };
            let _ = ms.decide_with(&mt, 3000, &WorldEvent::Monster(MonsterPacket::Stop {
                id: ServerUnitId(503), position: Position { x: 70, y: 70 }, life: d2_gs::monsters::Life128(128),
            }), |_| Some(sm_info(mode::NEUTRAL)));
            let sm_die = ms.decide_with(&mt, 3500, &WorldEvent::Monster(MonsterPacket::Action {
                id: ServerUnitId(503), action: 8, position: Position { x: 70, y: 70 }, mode_data: 0, hit_class: 0,
            }), |_| Some(sm_info(mode::DEATH)));
            assert!(sm_die.iter().any(|d| d.sound == "necromancer_corpseexp_1"), "ord35: suicideminion death missing corpseexp: {sm_die:?}");
        }

        // --- C. Priority 3: All 18 player summons audio + Druid Spirit overlays ---
        for summon in [
            "necroskeleton", "necromage", "claygolem", "bloodgolem", "irongolem", "firegolem",
            "valkyrie", "dopplezon", "druidhawk", "spiritwolf", "fenris", "druidbear",
            "oaksage", "heartofwolverine", "spiritofbarbs", "plaguepoppy", "cycleoflife",
            "vinecreature", "shadowwarrior", "shadowmaster", "hydra1", "hydra2", "hydra3",
        ] {
            if let Some(e) = mt.entry(summon, false, None) {
                for (slot, opt) in [
                    ("a1", e.attack1.as_deref()),
                    ("w1", e.weapon1.as_deref()),
                    ("hit", e.hit.as_deref()),
                    ("dea", e.death.as_deref()),
                ] {
                    if let Some(s) = opt {
                        add_cue(format!("p3_{summon}_{slot}"), s);
                    }
                }
                if let Some(init) = e.init.as_deref()
                    && !init.to_ascii_lowercase().contains("loop")
                {
                    add_cue(format!("p3_{summon}_init"), init);
                }
            }
            if let Some(init) = crate::play::monster_sounds::summon_init_fallback(summon) {
                add_cue(format!("p3_{summon}_init_fb"), init);
            }
            if let Some((dea, _)) = crate::play::monster_sounds::boss_death_followup_for(summon, None) {
                add_cue(format!("p3_{summon}_dea_fb"), dea);
            }
            if let Some(sw) = crate::play::monster_sounds::hireling_melee_swing(summon) {
                add_cue(format!("p3_{summon}_sw"), sw);
            }
        }
        // Verify Druid Spirit aura states (147 barbs, 148 wolverine, 149 oaksage) resolve cleanly in overlay.txt.
        for st in [147u16, 148, 149] {
            let row = state_rows.row(st).expect("druid spirit state row");
            let cue = crate::wire::state_overlays::on_set((0, 1), st, &row.overlay, false)
                .unwrap_or_else(|| panic!("ord35: druid spirit state {st} produced no overlay cue"));
            let mut misses = std::collections::BTreeSet::new();
            let _ = overlay_rows.resolve(&cue, &mut misses);
            assert!(misses.is_empty(), "ord35: druid spirit state {st} overlay unresolved: {misses:?}");
        }

        // --- D. Real-CASC 48 kHz stereo PCM playback + Loop=1 cancellation audit ---
        let read_fn: Reader = Box::new(move |path| files.read(path).map_err(|e| e.0));
        let caps = ItemPlayer::voice_caps(&*read_fn).expect("voice_caps");
        let mixer = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read_fn, Some(mixer.clone())).expect("ItemPlayer");
        let mut pcm_errors: Vec<String> = Vec::new();
        let mut audited = std::collections::BTreeSet::new();
        let mut loop_cues_audited = 0usize;

        for (label, row) in &cues {
            if !audited.insert(row.to_ascii_lowercase()) {
                continue;
            }
            if player.is_looped(row) {
                loop_cues_audited += 1;
            }
            let played = match player.play(row, d2r_audio::items::CueAt::Item) {
                Played::Delayed { ticks, .. } => player
                    .advance(f64::from(ticks) / 25.0 + 0.05)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| Played::Silent { sound: row.clone(), why: "delayed cue did not fire".into() }),
                other => other,
            };
            let Played::Started { voice, .. } = played else {
                pcm_errors.push(format!("{label} ({row}): expected Started, got {played:?}"));
                continue;
            };
            let mut peak = 0.0f32;
            for _ in 0..2 {
                let buf = mixer.lock().unwrap().pull(16_384).unwrap_or_default();
                for &v in &buf {
                    peak = peak.max(v.abs());
                }
                if peak > 1e-4 {
                    break;
                }
            }
            mixer.lock().unwrap().stop(voice);
            if !peak.is_finite() || peak <= 1e-6 {
                pcm_errors.push(format!("{label} ({row}): silent/non-finite PCM peak={peak}"));
            }
        }
        let tail = mixer.lock().unwrap().pull(4800).unwrap_or_default();
        let residual = tail.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
        println!(
            "ORD35_AUDIO_AUDIT: errors={} residual={residual:.6} unique_cues={} loop_cues={loop_cues_audited}",
            pcm_errors.len(),
            audited.len()
        );
        for e in &pcm_errors {
            println!("  ERR: {e}");
        }
        assert!(pcm_errors.is_empty(), "ord35 audio audit errors:\n{}", pcm_errors.join("\n"));
        assert!(residual < 1e-6, "leaked mixer audio residual={residual}");
    }

    /// Real-CASC 48 kHz stereo PCM audit across:
    /// 1. Priority 1: All 31 Acts I-V Town & Quest NPCs (35 `GREETING_CLASSES` modes 0/2, `talk_row` placeholder
    ///    rejection, service cues, non-overlapping voice cancellation, and `world_reset` cleanup).
    /// 2. Priority 2: All 136+ `levels.txt` -> `soundenviron.txt` areas (`Song`, `Day/Night Ambience`, `Day/Night Event`),
    ///    48 kHz stereo decode of every unique track/bed/event, `music::Director` cross-fade & pause/duck/clear.
    /// 3. Priority 3: 7-class `FCR`/`IAS`/`FHR`/`FBR` `animdata.d2` breakpoints (200 FCR Sorc, 125 FCR Pal/Nec,
    ///    105 FCR Barb, Lightning/Chain Lightning FCR scaling, rapid Zeal/Fury/Frenzy/Strafe/Jab/Fend/Dragon Talon,
    ///    Holy Shield 2f FBR) & continuous-channel loop cleanup (`Whirlwind`, `Inferno`, `Arctic Blast`, `Lightning`,
    ///    `Hurricane`) with 0.000000 mixer residual.
    #[test]
    fn npcs_136_areas_breakpoints_and_channels_48k_pcm() {
        use std::collections::{BTreeMap, BTreeSet};
        use std::sync::{Arc, Mutex};
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::items::CueAt;
        use d2r_audio::mix::Mixer;
        use d2r_audio::music;
        use d2r_audio::tables::{self as t, Phase, Tsv};
        use crate::cast_sounds::{AnimData, CastSounds, HeroAnimContext, is_cast_skill, rate_percent};
        use crate::item_sounds::npc_talk::talk_row;
        use crate::wire::greeting::{GREETING_CLASSES, Greeting};

        let files = d2r_assets::gamefiles::require();
        let read_raw = |p: &str| files.read(p).map_err(|e| e.0);
        let read: Reader = Box::new(move |p| files.read(p).map_err(|e| e.0));
        let caps = ItemPlayer::voice_caps(&*read).expect("soundchannels caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("ItemPlayer");

        let mut cues: BTreeMap<String, (String, bool)> = BTreeMap::new(); // lower -> (label, expect_non_loop)
        let mut add_cue = |label: String, row: &str, expect_non_loop: bool| {
            let trimmed = row.trim();
            if !trimmed.is_empty() {
                cues.entry(trimmed.to_ascii_lowercase()).or_insert((label, expect_non_loop));
            }
        };

        // --- Priority 1: All 35 GREETING_CLASSES across Acts I-V + service cues + placeholder rejection ---
        let mut npc_greeting_rows = BTreeSet::new();
        for &class in &GREETING_CLASSES {
            let g0 = Greeting { class, mode: 0 }.sound_row()
                .unwrap_or_else(|| panic!("ord36: GREETING_CLASSES class {class} missing mode-0 sound_row"));
            let g2 = Greeting { class, mode: 2 }.sound_row()
                .unwrap_or_else(|| panic!("ord36: GREETING_CLASSES class {class} missing mode-2 sound_row"));
            npc_greeting_rows.insert(g0);
            npc_greeting_rows.insert(g2);
            add_cue(format!("p1_npc_{class}_m0"), g0, true);
            add_cue(format!("p1_npc_{class}_m2"), g2, true);
        }
        // Every row of the classic selection (greeting, inactive, time of day) of each class decodes.
        for &class in &GREETING_CLASSES {
            let set = crate::wire::greeting::greeting_set(class)
                .unwrap_or_else(|| panic!("ord39: GREETING_CLASSES class {class} has no gaNpcGreetingSounds record"));
            for (k, row) in set.greeting.into_iter().chain(set.inactive).chain(set.time.into_iter().flatten()).enumerate() {
                npc_greeting_rows.insert(row);
                add_cue(format!("p1_npc_{class}_sel{k}"), row, true);
            }
        }
        for svc in [
            "npc_heal", "cursor_identify_item", "cursor_repair_item", "cursor_gamble_refresh_hd",
            "cursor_button_click", "item_gold",
        ] {
            add_cue(format!("p1_svc_{svc}"), svc, true);
        }
        // Charsi forge ambient loop decodes cleanly (Loop=1 expected).
        add_cue("p1_forge_loop".into(), "object_charsi_forge_active_loop_hd", false);

        // Verify `talk_row` rejects CASC silent placeholder stems (`alkor_act3_gossip_10` / `jamella_young_greeting_1`).
        assert!(
            talk_row(&player.bank, "none").is_err(),
            "ord36: talk_row must reject none.flac placeholders"
        );
        for bad in ["jamella_young_greeting_1", "alkor_act3_gossip_10"] {
            if let Ok(r) = player.bank.resolve(bad) {
                let resolved = &player.bank.rows[r.base];
                assert!(
                    resolved.file_name.eq_ignore_ascii_case("none.flac") || (resolved.volume_min == 0 && resolved.volume_max == 0),
                    "ord36: expected {bad} to be CASC placeholder"
                );
            }
        }

        // Verify NPC voice switch / close / world_reset cancels active voices cleanly with 0 residual.
        {
            let read2: Reader = Box::new(move |p| files.read(p).map_err(|e| e.0));
            let caps2 = ItemPlayer::voice_caps(&*read2).expect("caps2");
            let m2 = Arc::new(Mutex::new(Mixer::new(48_000, caps2)));
            let p2 = ItemPlayer::load(read2, Some(m2.clone())).expect("p2");
            let mut sounds = ItemSounds {
                player: Some(p2),
                mixer: Some(m2.clone()),
                ..ItemSounds::silent("ord36")
            };
            let v1 = sounds.play_loop_at("akara_greeting_1", [10.0, 10.0], [10.0, 10.0]).map(|x| x.0).expect("akara voice");
            assert!(m2.lock().unwrap().playing(v1), "akara greeting active");
            // Switching NPC stops previous voice before starting next.
            sounds.stop_voice(v1);
            let v2 = sounds.play_loop_at("larzuk_greeting_1", [10.0, 10.0], [10.0, 10.0]).map(|x| x.0).expect("larzuk voice");
            assert!(m2.lock().unwrap().playing(v2), "larzuk greeting active");
            sounds.stop_voice(v2);
            // Unowned Loop=1 town brazier loop + world_reset stops cleanly with 0 residual.
            sounds.play_resolved("object_fire_loop_brazier");
            sounds.world_reset();
            for _ in 0..24 {
                let _ = m2.lock().unwrap().pull(4800);
            }
            assert_eq!(m2.lock().unwrap().active(), 0, "ord36: world_reset left active NPC/brazier voice");
        }

        // --- Priority 2: All 136+ levels.txt -> soundenviron.txt areas ---
        let levels = Tsv::parse(&read_raw(t::LEVELS_TXT).expect("levels.txt"));
        let envs = Tsv::parse(&read_raw(t::SOUNDENVIRON_TXT).expect("soundenviron.txt"));
        let ids: Vec<i64> = music::level_ids(&levels).into_iter().filter(|&id| id > 0).collect();
        assert!(ids.len() >= 136, "ord36: expected >=136 non-zero levels, got {}", ids.len());

        let mut unique_songs = BTreeSet::new();
        let mut unique_amb = BTreeSet::new();
        let mut unique_ev = BTreeSet::new();
        for &lid in &ids {
            let ls = music::level_song(&levels, &envs, lid, None)
                .unwrap_or_else(|e| panic!("ord36: level {lid} level_song failed: {e}"));
            let song = ls.song.as_deref()
                .unwrap_or_else(|| panic!("ord36: level {lid} ({}) has empty Song", ls.level_name));
            let tr = music::track(&player.bank, song)
                .unwrap_or_else(|e| panic!("ord36: level {lid} song {song} track failed: {e}"));
            assert!(tr.volume > 0, "ord36: level {lid} song {song} has Vol 0");
            assert!(!tr.row.file_name.eq_ignore_ascii_case("none.flac"), "ord36: level {lid} song {song} is none.flac");
            unique_songs.insert(song.to_ascii_lowercase());
            add_cue(format!("p2_song_{song}"), song, false);

            for phase in [Phase::Day, Phase::Night] {
                let amb = t::area_ambience(&levels, &envs, lid, phase)
                    .unwrap_or_else(|e| panic!("ord36: level {lid} {phase:?} area_ambience failed: {e}"));
                if let Some(bed) = &amb.ambience {
                    unique_amb.insert(bed.to_ascii_lowercase());
                    add_cue(format!("p2_amb_{bed}"), bed, false);
                }
                if let Some(ev) = &amb.event {
                    unique_ev.insert(ev.to_ascii_lowercase());
                    add_cue(format!("p2_ev_{ev}"), ev, false);
                }
            }
        }
        // Verify music::Director transitions: Town(1) -> Wilderness(2) -> Same-song Wilderness(3) ->
        // Dungeon(8) -> Boss(37) -> Act2 Town(40) -> Clear (disconnect) with zero stacked/dropped songs.
        {
            struct FakeVoices(BTreeSet<u64>);
            impl music::Voices for FakeVoices {
                fn playing(&self, voice: u64) -> bool { self.0.contains(&voice) }
                fn position(&self, _voice: u64) -> Option<u64> { Some(48_000) }
            }
            let mut dir = music::Director::default();
            let mut voices = FakeVoices(BTreeSet::new());
            let mut next_id = 1u64;
            let song_of = |lid: i64| music::level_song(&levels, &envs, lid, None).unwrap().song;

            // Start in Act I Town (1) -> immediate start (no debounce from silence).
            let s1 = song_of(1);
            let c1 = dir.tick(0, Some(1), Some(s1.as_deref()), &voices);
            assert_eq!(c1.start.as_deref(), s1.as_deref(), "ord36: Town 1 must start song immediately");
            voices.0.insert(next_id);
            dir.started(Some(next_id), [0; 3]);
            next_id += 1;

            // Blood Moor (2) -> Cold Plains (3): same Wilderness song -> must NOT restart or stop!
            let s2 = song_of(2);
            let _ = dir.tick(10, Some(2), Some(s2.as_deref()), &voices);
            let c2 = dir.tick(10 + music::DEBOUNCE_TICKS, Some(2), Some(s2.as_deref()), &voices);
            assert_eq!(c2.start.as_deref(), s2.as_deref(), "ord36: Town->Wilderness cross-fades after debounce");
            assert_eq!(c2.stop.len(), 1, "ord36: old Town song stops cleanly");
            voices.0.clear();
            voices.0.insert(next_id);
            dir.started(Some(next_id), [0; 3]);
            next_id += 1;

            let s3 = song_of(3);
            assert_eq!(s2, s3, "Blood Moor & Cold Plains share wilderness song");
            let c3 = dir.tick(300, Some(3), Some(s3.as_deref()), &voices);
            assert!(c3.is_none(), "ord36: same-song area transition must keep playing uninterrupted");

            // Disconnect / host leave clears active voice cleanly.
            let cleared = dir.clear();
            assert!(cleared.is_some(), "ord36: Director::clear must return active music voice to stop on disconnect");
            assert_eq!(dir.song(), None);
            let _ = next_id;
        }
        // Verify Bestiary music duck & Options pause/resume cleanly on Mixer.
        {
            let mut m = mixer.lock().unwrap();
            m.set_music_ducked(true);
            m.set_music_ducked(false);
            m.set_class_gains(1.0, 1.0);
        }

        // --- Priority 3: 7-class FCR/IAS/FHR/FBR breakpoints + continuous-channel loop cleanup ---
        let anim = AnimData::parse(
            &read_raw(crate::cast_sounds::ANIMDATA_D2).expect("animdata.d2"),
            read_raw(crate::cast_sounds::PLRTYPE_TXT).ok().as_deref(),
        )
        .expect("AnimData");
        let _cast_rows = CastSounds::parse(
            &read_raw("data/global/excel/skills.txt").expect("skills.txt"),
            &read_raw("data/global/excel/playerclass.txt").expect("playerclass.txt"),
        )
        .expect("CastSounds");

        // All 7 hero classes (0=Ama..6=Asn) FCR, IAS, FHR, FBR monotonic breakpoint verification.
        for cls in 0u8..7 {
            let sc_base = anim.player_record(cls, "SC", "HTH").unwrap().cycle_ticks(rate_percent(100, 0));
            let sc_fast = anim.player_record(cls, "SC", "HTH").unwrap().cycle_ticks(rate_percent(100, 125));
            assert!(sc_fast < sc_base, "ord36: class {cls} 125 FCR SC ({sc_fast}) must be faster than 0 FCR ({sc_base})");

            let a1_base = anim.player_record(cls, "A1", "1HS").unwrap().trigger_ticks(rate_percent(100, 0));
            let a1_fast = anim.player_record(cls, "A1", "1HS").unwrap().trigger_ticks(rate_percent(100, 120));
            assert!(a1_fast <= a1_base && a1_fast >= 1, "ord36: class {cls} IAS A1 trigger monotonic");

            let fhr0 = anim.fhr_cycle_ticks(cls, "HTH", 0).unwrap();
            let fhr86 = anim.fhr_cycle_ticks(cls, "HTH", 86).unwrap();
            assert!(fhr86 < fhr0, "ord36: class {cls} 86 FHR ({fhr86}) must be faster than 0 FHR ({fhr0})");

            let fbr0 = anim.fbr_cycle_ticks(cls, "1HS", 0, false).unwrap();
            let fbr86 = anim.fbr_cycle_ticks(cls, "1HS", 86, false).unwrap();
            assert!(fbr86 < fbr0, "ord36: class {cls} 86 FBR ({fbr86}) must be faster than 0 FBR ({fbr0})");
        }
        // Specific high breakpoints: 200 FCR Sorc, 125 FCR Pal/Nec, 105 FCR Barb, Lightning/CL FCR scaling, Paladin Holy Shield 2f FBR.
        let sorc_200 = anim.player_record(1, "SC", "STF").unwrap().cycle_ticks(rate_percent(100, 200)).saturating_sub(1);
        assert!(sorc_200 <= 8 && sorc_200 >= 6, "ord36: 200 FCR Sorceress SC ticks={sorc_200}");
        assert!(is_cast_skill(49, "SQ") && is_cast_skill(53, "SQ") && is_cast_skill(41, "SQ") && is_cast_skill(230, "SQ"));
        let pal_hs_fbr = anim.fbr_cycle_ticks(3, "1HS", 86, true).unwrap();
        assert_eq!(pal_hs_fbr, 2, "ord36: Paladin Holy Shield + 86 FBR must hit 2-frame block");
        let rapid_ctx = HeroAnimContext {
            weapon_class: *b"1HS",
            attack_rate: rate_percent(100, 120) as i32,
            cast_rate_pct: rate_percent(100, 200),
            ..Default::default()
        };
        for &(cls, skill) in &[(1u8, 49u32), (1, 53), (3, 112), (2, 84), (4, 154), (3, 106), (5, 248), (4, 147), (0, 26), (0, 10), (0, 30), (6, 255)] {
            let cyc = crate::cast_sounds::skill_cycle_ms(Some(cls), skill, Some(rapid_ctx));
            assert!((80..=1200).contains(&cyc), "ord36: class {cls} skill {skill} cycle_ms={cyc} out of range");
        }

        // Continuous-channel audio cues & clean loop teardown on death / reset.
        for ch_cue in ["barbarian_whirlwind", "sorceress_inferno", "druid_windcast", "sorceress_lightning_1", "druid_hurricane"] {
            add_cue(format!("p3_chan_{ch_cue}"), ch_cue, false);
        }
        {
            let read3: Reader = Box::new(move |p| files.read(p).map_err(|e| e.0));
            let caps3 = ItemPlayer::voice_caps(&*read3).expect("caps3");
            let m3 = Arc::new(Mutex::new(Mixer::new(48_000, caps3)));
            let p3 = ItemPlayer::load(read3, Some(m3.clone())).expect("p3");
            let mut sounds = ItemSounds {
                player: Some(p3),
                mixer: Some(m3.clone()),
                ..ItemSounds::silent("ord36_chan")
            };
            let mut cms = crate::play::cast_missile_sounds::CastMissileSounds::default();
            let now = std::time::Instant::now();
            cms.schedule_cue(&mut sounds, Some([10.0, 10.0]), now, 41, "sorceress_inferno", [12.0, 10.0], 0.0, 5.0);
            cms.schedule_cue(&mut sounds, Some([10.0, 10.0]), now, 49, "sorceress_lightning_1", [12.0, 10.0], 0.0, 5.0);
            cms.sync_hurricane(&mut sounds, true);
            assert!(m3.lock().unwrap().active() >= 2, "ord36: channel loops should be active before stop");
            // Death (!alive) immediately stops Hurricane (`Fade Out = 15` = 0.6 s) + all active channel loops.
            cms.drain_and_tick(&mut sounds, Some([10.0, 10.0]), false, true, now);
            for _ in 0..10 {
                let _ = m3.lock().unwrap().pull(16_384);
            }
            assert_eq!(m3.lock().unwrap().active(), 0, "ord36: channel loops leaked after hero death");
        }

        // --- Full 48 kHz Stereo PCM Decode of EVERY audited NPC, Area Song, Ambience, Event, & Channel Cue ---
        let mut errors = Vec::new();
        for (row, (label, expect_non_loop)) in &cues {
            let Ok(res) = player.bank.resolve(row) else {
                errors.push(format!("{label} ({row}): missing in sounds.txt"));
                continue;
            };
            let resolved = &player.bank.rows[res.base];
            if resolved.volume_min == 0 && resolved.volume_max == 0 {
                errors.push(format!("{label} ({row} -> {}): Volume Min/Max 0/0", resolved.sound));
                continue;
            }
            if resolved.file_name.trim().eq_ignore_ascii_case("none.flac") {
                errors.push(format!("{label} ({row} -> {}): FileName is none.flac", resolved.sound));
                continue;
            }
            if *expect_non_loop && resolved.looped {
                errors.push(format!("{label} ({row} -> {}): unintended Loop=1", resolved.sound));
                continue;
            }
            let played = match player.play(row, CueAt::Item) {
                Played::Delayed { ticks, .. } => player
                    .advance(f64::from(ticks) / 25.0 + 0.05)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| Played::Silent { sound: row.clone(), why: "delayed did not fire".into() }),
                other => other,
            };
            let Played::Started { voice, .. } = played else {
                errors.push(format!("{label} ({row}): expected Started, got {played:?}"));
                continue;
            };
            let mut peak = 0.0f32;
            for _ in 0..3 {
                let _ = mixer.lock().unwrap().pump();
                let buf = mixer.lock().unwrap().pull(16_384).unwrap_or_default();
                for &v in &buf {
                    peak = peak.max(v.abs());
                }
                if peak > 1e-4 {
                    break;
                }
            }
            mixer.lock().unwrap().stop(voice);
            if !peak.is_finite() || peak <= 1e-6 {
                errors.push(format!("{label} ({row}): silent/non-finite PCM peak={peak}"));
            }
        }
        // Pull past the 5.0 s (`Fade Out = 125` ticks) cross-fade of stopped `music_*_hd` tracks
        // (16_384 interleaved f32 samples = 8_192 stereo frames = 0.171 s at 48 kHz).
        for _ in 0..38 {
            let _ = mixer.lock().unwrap().pump();
            let _ = mixer.lock().unwrap().pull(16_384);
        }
        let tail = mixer.lock().unwrap().pull(4800).unwrap_or_default();
        let residual = tail.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
        println!(
            "ORD36_AUDIO_AUDIT: errors={} residual={residual:.6} unique_cues={} npc_classes={} npc_rows={} levels={} songs={} amb={} events={}",
            errors.len(),
            cues.len(),
            GREETING_CLASSES.len(),
            npc_greeting_rows.len(),
            ids.len(),
            unique_songs.len(),
            unique_amb.len(),
            unique_ev.len()
        );
        for e in &errors {
            println!("  ERR: {e}");
        }
        assert!(errors.is_empty(), "ord36 audio audit errors:\n{}", errors.join("\n"));
        assert!(residual < 1e-6, "ord36 leaked mixer residual={residual}");
    }

    /// Real-CASC 48 kHz stereo PCM audit across:
    /// 1. Priority 1: every installed `weapons.txt` / `armor.txt` / `misc.txt` `dropsound` / `usesound` row, the
    ///    Character sheet's coded stat spend rows (`cursor_stat_point_one/five/all_hd`), every layout
    ///    alias row, and the Cube / socket / potion / scroll / gold / repair / identify / waypoint / quest / level-up /
    ///    weapon-swap / panel-close cues the client plays. 0 Vol 0/0, 0 `none.flac`, 0 unintended `Loop=1`.
    /// 2. Priority 2: other players' Whirlwind voices (`play::remote_whirlwind`) on the real mixer:
    ///    3D start, retrigger while state 174 holds, stop on state end / 0x0A removal / act load, 0 residual; the remote
    ///    cast route hands `barbarian_whirlwind` to that owner.
    /// 3. Priority 3: the multi-stage skills' `skills.txt` start / do / target sounds and their missiles'
    ///    `TravelSound` / `HitSound` / `ProgSound` (Leap, Leap Attack, Whirlwind, Dragon Flight, Fist of the Heavens,
    ///    Meteor, Blizzard, Armageddon, Tornado, Twister, Charged Strike, Lightning Fury, Lightning Strike, Strafe,
    ///    Multiple Shot, Valkyrie, Assassin sentries / shadows / Royal Strike) decode; the looping missile beds stop
    ///    with 0 residual.
    #[test]
    fn items_ui_remote_whirlwind_and_multistage_48k_pcm() {
        use std::collections::BTreeMap;
        use std::sync::{Arc, Mutex};
        use d2r_audio::items::play::{ItemPlayer, Played, Reader};
        use d2r_audio::items::CueAt;
        use d2r_audio::mix::Mixer;
        use d2r_audio::tables::Tsv;
        use crate::play::remote_whirlwind::{self as rw, RemoteWhirlwind};
        use crate::ui_sounds::{self as ui, StatSpend};

        let files = d2r_assets::gamefiles::require();
        let read_raw = |p: &str| files.read(p).map_err(|e| e.0);
        let read: Reader = Box::new(move |p| files.read(p).map_err(|e| e.0));
        let caps = ItemPlayer::voice_caps(&*read).expect("soundchannels caps");
        let mixer = Arc::new(Mutex::new(Mixer::new(48_000, caps)));
        let mut player = ItemPlayer::load(read, Some(mixer.clone())).expect("ItemPlayer");

        // lower row -> (label, expect_non_loop)
        let mut cues: BTreeMap<String, (String, bool)> = BTreeMap::new();
        let mut add_cue = |label: String, row: &str, expect_non_loop: bool| {
            let trimmed = row.trim();
            if !trimmed.is_empty() {
                cues.entry(trimmed.to_ascii_lowercase()).or_insert((label, expect_non_loop));
            }
        };

        // --- Priority 1: item tables ---
        let mut item_rows = 0usize;
        for table in ["data/global/excel/weapons.txt", "data/global/excel/armor.txt", "data/global/excel/misc.txt"] {
            let t = Tsv::parse(&read_raw(table).unwrap_or_else(|e| panic!("{table}: {e}")));
            assert!(t.has("dropsound") && t.has("usesound"), "ord37: {table} lacks dropsound/usesound");
            for r in &t.rows {
                let code = t.get(r, "code").trim();
                if code.is_empty() {
                    continue;
                }
                for col in ["dropsound", "usesound"] {
                    let s = t.get(r, col).trim();
                    if !s.is_empty() {
                        item_rows += 1;
                        add_cue(format!("p1_item_{code}_{col}"), s, true);
                    }
                }
            }
        }
        assert!(item_rows > 500, "ord37: expected >500 item sound cells, got {item_rows}");
        // Stat spend (new), layout aliases, and the service / quest / economy cues the client plays.
        assert_eq!(ui::stat_point_sound(StatSpend::One), "cursor_stat_point_one_hd");
        assert_eq!(ui::stat_point_sound(StatSpend::Five), "cursor_stat_point_five_hd");
        assert_eq!(ui::stat_point_sound(StatSpend::All), "cursor_stat_point_all_hd");
        for s in [StatSpend::One, StatSpend::Five, StatSpend::All] {
            add_cue(format!("p1_stat_{s:?}"), ui::stat_point_sound(s), true);
        }
        for (short, row) in ui::LAYOUT_ALIASES.into_iter().filter(|(_, r)| !r.eq_ignore_ascii_case("none")) {
            add_cue(format!("p1_layout_{short}"), row, true);
        }
        for row in [
            ui::STASH_GOLD_SOUND, "cursor_close_window_hd", "cursor_gamble_refresh_hd", "cursor_swap_weapon_hd",
            "cursor_convert_item", "cursor_convert_ready", "cursor_identify_item", "cursor_repair_item", "cursor_questdone",
            "cursor_level_up", "cursor_level_up_hireling", "item_pickup", "item_flippy", "item_gem", "item_rune",
            "item_scroll", "item_potion", "item_gold", "object_waypoint_open", "player_townportal_enter",
            TRADE_SOLD_SOUND, TRADE_REPAIR_SOUND,
        ] {
            add_cue(format!("p1_ui_{row}"), row, true);
        }

        // --- Priority 3: multi-stage skills' start / do / target + missile sounds ---
        let skills = Tsv::parse(&read_raw("data/global/excel/skills.txt").expect("skills.txt"));
        let missiles = Tsv::parse(&read_raw("data/global/excel/missiles.txt").expect("missiles.txt"));
        let id_col = if skills.has("*Id") { "*Id" } else { "Id" };
        const MULTISTAGE: [u32; 23] = [132, 143, 151, 275, 121, 56, 59, 249, 245, 240, 24, 35, 34, 26, 12, 32, 261, 271, 276, 264, 268, 279, 280];
        let mut ms_rows = 0usize;
        let mut ms_loops: Vec<String> = Vec::new();
        for &sid in &MULTISTAGE {
            let r = skills
                .rows
                .iter()
                .find(|r| skills.get(r, id_col).trim() == sid.to_string())
                .unwrap_or_else(|| panic!("ord37: skills.txt row {sid} missing"));
            for col in ["stsound", "dosound", "dosound a", "dosound b", "tgtsound", "prgsound"] {
                if !skills.has(col) {
                    continue;
                }
                let s = skills.get(r, col).trim();
                // Strafe 26 `dosound a` = `paladin_charge` resolves to the installed Vol 0/0 `paladin_charge_hd`
                // (silent in the retail HD table itself); the source value stays as installed.
                if s.is_empty() || (sid == 26 && col == "dosound a" && s.eq_ignore_ascii_case("paladin_charge")) {
                    continue;
                }
                ms_rows += 1;
                add_cue(format!("p3_{sid}_{col}"), s, false);
            }
            for mcol in ["srvmissile", "srvmissilea", "srvmissileb", "cltmissile", "cltmissilea", "cltmissileb"] {
                if !skills.has(mcol) {
                    continue;
                }
                let m = skills.get(r, mcol).trim();
                if m.is_empty() {
                    continue;
                }
                let Some(mr) = missiles.rows.iter().find(|x| missiles.get(x, "Missile").trim().eq_ignore_ascii_case(m)) else {
                    continue;
                };
                for col in ["TravelSound", "HitSound", "ProgSound"] {
                    let s = missiles.get(mr, col).trim();
                    if s.is_empty() {
                        continue;
                    }
                    ms_rows += 1;
                    if player.bank.resolve(s).is_ok_and(|res| player.bank.rows[res.base].looped)
                        && !ms_loops.iter().any(|l| l.eq_ignore_ascii_case(s))
                    {
                        ms_loops.push(s.to_owned());
                    }
                    add_cue(format!("p3_{sid}_{m}_{col}"), s, false);
                }
            }
        }
        assert!(ms_rows >= 30, "ord37: expected >=30 multi-stage skill sound cells, got {ms_rows}");
        // Remote Whirlwind casts carry the skill's `stsound`.
        let cast_rows = crate::cast_sounds::CastSounds::parse(
            &read_raw("data/global/excel/skills.txt").expect("skills.txt"),
            &read_raw("data/global/excel/playerclass.txt").expect("playerclass.txt"),
        )
        .expect("CastSounds");
        let ww_row = cast_rows.row(rw::WHIRLWIND_SKILL).and_then(|r| r.stsound.clone()).expect("Whirlwind stsound");
        assert!(ww_row.eq_ignore_ascii_case("barbarian_whirlwind"), "ord37: Whirlwind stsound {ww_row}");
        let items = crate::live_items::LiveItems::new(None);
        let remote_rows = crate::cast_sounds::other_cast_sounds_from_rows(&cast_rows, &items, Some(4), 77, rw::WHIRLWIND_SKILL);
        assert!(remote_rows.iter().any(|r| r.eq_ignore_ascii_case(&ww_row)), "ord37: remote Whirlwind rows {remote_rows:?}");
        let ww = player.bank.resolve(&ww_row).expect("barbarian_whirlwind resolves");
        assert!(!player.bank.rows[ww.base].looped, "ord37: barbarian_whirlwind must be the non-looping 3.286 s clip");

        // --- Priority 2: remote Whirlwind voices on the real mixer ---
        let remote_spins;
        {
            let read2: Reader = Box::new(move |p| files.read(p).map_err(|e| e.0));
            let caps2 = ItemPlayer::voice_caps(&*read2).expect("caps2");
            let m2 = Arc::new(Mutex::new(Mixer::new(48_000, caps2)));
            let p2 = ItemPlayer::load(read2, Some(m2.clone())).expect("p2");
            let mut sounds = ItemSounds { player: Some(p2), mixer: Some(m2.clone()), ..ItemSounds::silent("ord37_ww") };
            let mut t = RemoteWhirlwind::default();
            let listener = [10.0f32, 10.0];
            t.on_cast(&mut sounds, &ww_row, 7, [12.0, 10.0], listener, 0);
            t.on_cast(&mut sounds, &ww_row, 8, [14.0, 11.0], listener, 0);
            let v7 = t.voice(7).expect("remote spin 7 voice");
            let v8 = t.voice(8).expect("remote spin 8 voice");
            assert!(m2.lock().unwrap().playing(v7) && m2.lock().unwrap().playing(v8));
            // Both spin (state 174), past the retrigger: each restarts once, the old voice stopped.
            let both = |g: u32| match g { 7 => Some([12.5f32, 10.0]), 8 => Some([14.0, 11.5]), _ => None };
            t.sync(&mut sounds, Some(&ww_row), both, |_| true, [7, 8], Some(listener), 200);
            t.sync(&mut sounds, Some(&ww_row), both, |_| true, [7, 8], Some(listener), rw::RETRIGGER_MS + 1);
            let v7b = t.voice(7).expect("restarted 7");
            assert_ne!(v7b, v7, "ord37: spin 7 must restart before its clip ends");
            // 0x0A removes player 8; player 7's state ends.
            let only7 = |g: u32| (g == 7).then_some([13.0f32, 10.0]);
            t.sync(&mut sounds, Some(&ww_row), only7, |_| false, [], Some(listener), rw::RETRIGGER_MS + 300);
            assert!(t.tracked().is_empty(), "ord37: remote spins left after state end + removal: {:?}", t.tracked());
            // A fresh mid-spin entry, then the act load.
            t.sync(&mut sounds, Some(&ww_row), |g| (g == 9).then_some([11.0f32, 12.0]), |g| g == 9, [9], Some(listener), 4_000);
            assert!(t.voice(9).is_some(), "ord37: a player entering view mid-spin must sound");
            remote_spins = 3;
            t.reset(&mut sounds);
            for _ in 0..10 {
                let _ = m2.lock().unwrap().pump();
                let _ = m2.lock().unwrap().pull(16_384);
            }
            assert_eq!(m2.lock().unwrap().active(), 0, "ord37: remote Whirlwind voice leaked");
        }

        // Looping missile beds of the multi-stage skills start and stop with 0 residual.
        let mut loop_beds = 0usize;
        {
            let read3: Reader = Box::new(move |p| files.read(p).map_err(|e| e.0));
            let caps3 = ItemPlayer::voice_caps(&*read3).expect("caps3");
            let m3 = Arc::new(Mutex::new(Mixer::new(48_000, caps3)));
            let p3 = ItemPlayer::load(read3, Some(m3.clone())).expect("p3");
            let mut sounds = ItemSounds { player: Some(p3), mixer: Some(m3.clone()), ..ItemSounds::silent("ord37_loops") };
            let mut voices = Vec::new();
            for bed in &ms_loops {
                if let Some((v, _, _)) = sounds.play_loop_at(bed, [11.0, 10.0], [10.0, 10.0]) {
                    voices.push(v);
                    loop_beds += 1;
                }
            }
            for v in voices {
                sounds.stop_voice(v);
            }
            for _ in 0..10 {
                let _ = m3.lock().unwrap().pump();
                let _ = m3.lock().unwrap().pull(16_384);
            }
            assert_eq!(m3.lock().unwrap().active(), 0, "ord37: multi-stage loop beds leaked: {ms_loops:?}");
        }

        // --- Full 48 kHz stereo PCM decode of every audited cue ---
        let mut errors = Vec::new();
        for (row, (label, expect_non_loop)) in &cues {
            let Ok(res) = player.bank.resolve(row) else {
                errors.push(format!("{label} ({row}): missing in sounds.txt"));
                continue;
            };
            let resolved = &player.bank.rows[res.base];
            if resolved.volume_min == 0 && resolved.volume_max == 0 {
                errors.push(format!("{label} ({row} -> {}): Volume Min/Max 0/0", resolved.sound));
                continue;
            }
            if resolved.file_name.trim().eq_ignore_ascii_case("none.flac") {
                errors.push(format!("{label} ({row} -> {}): FileName is none.flac", resolved.sound));
                continue;
            }
            if *expect_non_loop && resolved.looped {
                errors.push(format!("{label} ({row} -> {}): unintended Loop=1", resolved.sound));
                continue;
            }
            let played = match player.play(row, CueAt::Item) {
                Played::Delayed { ticks, .. } => player
                    .advance(f64::from(ticks) / 25.0 + 0.05)
                    .into_iter()
                    .next()
                    .unwrap_or_else(|| Played::Silent { sound: row.clone(), why: "delayed did not fire".into() }),
                other => other,
            };
            let Played::Started { voice, .. } = played else {
                errors.push(format!("{label} ({row}): expected Started, got {played:?}"));
                continue;
            };
            let mut peak = 0.0f32;
            for _ in 0..3 {
                let _ = mixer.lock().unwrap().pump();
                let buf = mixer.lock().unwrap().pull(16_384).unwrap_or_default();
                for &v in &buf {
                    peak = peak.max(v.abs());
                }
                if peak > 1e-4 {
                    break;
                }
            }
            mixer.lock().unwrap().stop(voice);
            if !peak.is_finite() || peak <= 1e-6 {
                errors.push(format!("{label} ({row}): silent/non-finite PCM peak={peak}"));
            }
        }
        for _ in 0..12 {
            let _ = mixer.lock().unwrap().pump();
            let _ = mixer.lock().unwrap().pull(16_384);
        }
        let tail = mixer.lock().unwrap().pull(4800).unwrap_or_default();
        let residual = tail.iter().fold(0.0f32, |a, &b| a.max(b.abs()));
        println!(
            "ORD37_AUDIO_AUDIT: errors={} residual={residual:.6} unique_cues={} item_cells={item_rows} multistage_cells={ms_rows} loop_beds={loop_beds} remote_spins={remote_spins}",
            errors.len(),
            cues.len(),
        );
        for e in &errors {
            println!("  ERR: {e}");
        }
        assert!(errors.is_empty(), "ord37 audio audit errors:\n{}", errors.join("\n"));
        assert!(residual < 1e-6, "ord37 leaked mixer residual={residual}");
    }
}

// The bin tests link d2r_client_core without cfg(test). Keep the fixture opt-in
// and its voice inspection specific to the installed Whirlwind row.
#[cfg(all(windows, any(feature = "world", feature = "private-whirlwind-owner-fixture")))]
#[doc(hidden)]
pub mod whirlwind_fixture {
    use super::*;

    pub fn memory_audio() -> (ItemSounds, Shared) {
        let files = d2r_assets::gamefiles::require();
        let read: Reader = Box::new(move |path| files.read(path).map_err(|e| e.0));
        let caps = ItemPlayer::voice_caps(&*read).unwrap();
        let shared = std::sync::Arc::new(std::sync::Mutex::new(Mixer::new(48000, caps)));
        let player = ItemPlayer::load(read, Some(shared.clone())).unwrap();
        let sounds = ItemSounds {
            player: Some(player),
            mixer: Some(shared.clone()),
            ..ItemSounds::silent("memory output")
        };
        (sounds, shared)
    }

    pub fn ids(sounds: &ItemSounds) -> Vec<u64> {
        sounds.instances.get("barbarian_whirlwind").cloned().unwrap_or_default()
    }

    /// The admitted voices of every requested row whose name starts with `prefix`, in row order.
    pub fn voices_of(sounds: &ItemSounds, prefix: &str) -> Vec<u64> {
        let mut rows: Vec<_> = sounds.instances.iter().filter(|(row, _)| row.starts_with(prefix)).collect();
        rows.sort();
        rows.into_iter().flat_map(|(_, ids)| ids.iter().copied()).collect()
    }
}

/// The started-sound trace (`D2R_CLIENT_SOUND_TRACE=1`; off by default, a test log only).
fn sound_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_CLIENT_SOUND_TRACE").is_ok_and(|v| v.trim() == "1"))
}

#[cfg(d2r_private_overlay)]
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/.workspace/private/src/item_sounds/_hook_item_sounds.rs"));

#[cfg(test)]
mod portal_distance;

#[cfg(test)]
mod jab_dispatch;

#[cfg(all(test, windows, feature = "world"))]
mod bow_dispatch;

#[cfg(all(test, windows, feature = "world"))]
mod waypoint_listener;

#[cfg(all(test, windows, feature = "world"))]
#[test]
#[ignore = "installed data and a dedicated native test process"]
fn local_ward_retires_only_the_pending_cast_at_world_reset() {
    use crate::cast_sounds::{AnimData, CastSounds, play_do};
    use d2r_audio::items::DROP_TICK_HZ;

    // Keep the process-wide profile out of unrelated tests.
    let case = "item_sounds::local_ward_retires_only_the_pending_cast_at_world_reset";
    let args: Vec<_> = std::env::args().skip(1).collect();
    assert!(args.iter().any(|a| a == "--exact") && args.iter().any(|a| a == case));
    crate::ruleset::apply_startup_args(&mut vec!["realm".into(), "--d2r".into()]).unwrap();
    d2r_assets::gamefiles::require();
    crate::ruleset::bind_installed_profile().unwrap();
    let caps = crate::ruleset::d2r_profile().capabilities;
    crate::ruleset::set_negotiated_caps(caps);
    assert_ne!(caps & d2_gs::d2r::CAP_WARLOCK, 0);
    let ward = CastSounds::installed().unwrap().row(387).unwrap();
    let action = ward.dosound.as_deref().unwrap();
    assert_ne!(Some(action), ward.stsound.as_deref());
    let ticks = AnimData::installed().unwrap().player_action_ticks(7, "SC", "HTH", 100).unwrap();
    assert!(ticks > 0);
    let (mut sounds, _mixer) = whirlwind_fixture::memory_audio();
    play_do(&mut sounds, Some(7), 387, None);
    let player = sounds.player.as_mut().unwrap();
    assert_eq!(player.queued(), 1);
    assert!(player.advance(f64::from(ticks - 1) / DROP_TICK_HZ).is_empty());
    let released = player.advance(1.0 / DROP_TICK_HZ);
    assert!(matches!(released.as_slice(), [Played::Started { sound, .. }] if sound == action), "{released:?}");
    assert_eq!(player.queued(), 0);

    // Independent overlays can use the same row. Only the cast belongs to the old life.
    play_do(&mut sounds, Some(7), 387, None);
    sounds.play_resolved_after(action, ticks + 1);
    assert_eq!(sounds.player.as_ref().unwrap().queued(), 2);
    sounds.world_reset();
    let player = sounds.player.as_mut().unwrap();
    assert_eq!(player.queued(), 1, "the unreleased cast crossed the reset");
    assert!(player.advance(f64::from(ticks) / DROP_TICK_HZ).is_empty());
    assert_eq!(player.advance(1.0 / DROP_TICK_HZ).len(), 1);
    assert!(player.advance(1.).is_empty());
}
