//! The client consumers of the typed 1.14d server messages (`d2_gs::d2gs_messages`) that
//! no older module consumed, and the view the window presents of them.
//!
//! Plumbing: the session loop hands every server frame's bytes to [`Wire::on_frame`] (play.rs clientwire HOOK,
//! `Session::next_world_frame`). The frame is decoded with the full 1.14d catalogue (`ServerMessage::decode`) and routed
//! by [`route::route`], one arm per message variant with no wildcard, so a new variant cannot compile without a route.
//! The older decoders (`WorldEvent`) still feed their own consumers; this module only reads the messages they did not
//! take, plus the 0x5A event text, whose older decoder keeps the type byte only.
//!
//! Use only server messages here. HUD vitals from 0x18 update the same `PlayerHud` fields as 0x95.
//! Resolve classic string ids through the installed tables (`strings`). D2R parity remains unverified.

pub mod chat_view;
pub mod chat_input;
pub mod commands;
pub mod event_text;
pub mod greeting;
pub mod hire_list;
mod hire_offer_scope;
pub mod item_use;
pub mod item_slot;
pub mod mod_protocol;
pub mod native;
pub mod npc_services;
pub mod party_answer; // c2s.5d.pending-refusal: the 0x5D answer windows
pub mod console;
pub mod npc_rows;
pub mod npc_stop;
pub mod phrase_keys;
pub mod transmogrify;
pub mod player_trade;
pub mod portal_view;
pub mod quest_events;
pub mod quest_scroll;
pub mod route;
pub mod state_cues;
pub mod state_header;
#[cfg(feature = "world")]
pub mod warcry_recipients;
#[cfg(feature = "world")]
pub mod warlock_missile_sounds;
#[cfg(feature = "world")]
mod quickness_peer;
pub mod state_overlays; // clientwire round 25: state overlay cues of every unit
pub mod unit_overlays; // clientwire round 25: S2C 0x11 hit overlays
#[cfg(feature = "world")]
pub mod unit_overlay_visual;
pub mod equip_recheck; // S2C 0x47 / 0x48 equipped item recheck
pub mod automap_party; // S2C 0x90 / 0x7F party members on the automap
pub mod kill_count; // clientwire round 25: S2C 0x65 arena score
pub mod see_through; // See-through units (Fade state, ghostly champions)
pub mod strings;
pub mod trade_items;
pub mod unit_facts;

#[cfg(test)]
mod live_tests;
#[cfg(test)]
mod realm_events;
#[cfg(test)]
mod travel_quest_replays;
#[cfg(test)]
mod remote_stat_replays;

use std::sync::Arc;

use d2_gs::d2gs::WorldEvent;
use d2_gs::d2gs_messages::ServerMessage;
use d2_gs::hirelings::PetPacket;
use d2_gs::monsters::ServerUnitId;
use d2_gs::party_roster::RosterPacket;

use crate::world::ClientWorld;

/// The opcodes the older hand-written decoders take (so they never arrive as `WorldEvent::Message`) whose message this
/// module also reads: 0x03 act load, 0x0A unit removal, 0x27 NPC interaction, 0x5A event text (the older decoder keeps
/// its type byte only), 0x62 interaction end, 0x77 trade window (the older `Ui` decoder feeds play.rs's stash and
/// cube from it), 0x2A NPC transaction result (route diagnostics only; gameplay uses the normal world event), 0x50 quest
/// special (the quest log keeps its values; `quest_scroll` reads the A1Q4 stone order). `live_tests` checks every live
/// frame against this set.
pub const RAW_OPCODES: [u8; 9] = [0x03, 0x0A, 0x27, 0x28, 0x2A, 0x50, 0x5A, 0x62, 0x77];

/// The facts of the session a message is read against (all confirmed by earlier server messages).
pub struct Facts<'a> {
    pub world: &'a ClientWorld,
    pub now_ms: u64,
}

/// What a frame asks the session loop to do (besides updating this state).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    /// The server ended the game (0x06 game exit, or 0xB4 system error with its code).
    SessionEnd(unit_facts::SessionEnd),
    /// 0x57 for a monster: its name seed, first three modifiers and champion flag (`MonsterRegistry::apply_kind`).
    MonsterKind { unit_id: u32, name_seed: u16, umods: [u8; 3], champion: bool },
    /// The local owner's current item received a witnessed 0x7D break or repair.
    ItemTooltipBroken { item_id: u32, owner: u32, broken: bool },
    /// A worn item of the local player stops or starts giving its bonuses.
    ItemNoEquip { item_id: u32, owner: u32, off: bool },
    /// The decoded subject's corpse presentation on its current receiving generation.
    MonsterCorpse { id: ServerUnitId, spawn: u32, presentation: crate::monsters::CorpsePresentation },
    /// The decoded monster's body colour shift (`states.txt` `colorshift` by `colorpri`),
    /// freeze pause (`state 1`), ice shatter (`state 107`), and `Fade` translucency (`state 159`).
    MonsterColor { id: ServerUnitId, spawn: u32, shift: Option<u32>, frozen: bool, shattered: bool, faded: bool },
    /// Server-confirmed monster visual state flags (bit 0 = freeze, bit 1 = cold, bit 2 = poison).
    MonsterStates { id: ServerUnitId, spawn: u32, flags: u8 },
    /// A monster state message that can change its mount (`MonsterRegistry::apply_mount_state`).
    MonsterMountState(d2_gs::unit_states::StateMessage),
    /// A monster state message that can change temporary `attackrate` (stat 68) deltas (`MonsterRegistry::apply_speed_state`).
    MonsterSpeedState(d2_gs::unit_states::StateMessage),
    /// Native `Event::HirelingSpeeds` base+gear animation speeds for one spawn (`MonsterRegistry::apply_hireling_base_speeds`).
    HirelingBaseSpeeds { id: ServerUnitId, spawn: u32, speeds: Option<crate::monsters::HirelingBaseSpeeds> },
    /// Clear all native hireling speed overrides on unload, capability loss, or session end.
    ClearHirelingSpeeds,
    /// 0x92: the unit's inventory is freed before a trade restores it (`LiveItems::clear_unit_inventory`).
    ClearInventory { unit_type: u8, unit_id: u32 },
}

/// The clientwire state of one game session (one per `ClientWorld`).
#[derive(Default)]
pub struct Wire {
    walk: crate::play::realm_clone::Walk,
    native: native::NativeView,
    native_terminated: bool,
    monster_status_unloaded: bool,
    warlock: native::WarlockFeed,
    live_mod_messages: std::collections::VecDeque<(u16, Vec<u8>)>,
    #[cfg(feature = "world")]
    quickness_peer: Option<quickness_peer::Probe>,
    pub log: chat_view::MessageLog,
    pub portals: portal_view::Portals,
    pub trade: player_trade::PlayerTrade,
    pub npcs: npc_services::NpcServices,
    pub(crate) window_npc_writes: bool,
    pub quests: quest_events::QuestEvents,
    pub units: unit_facts::UnitFacts,
    /// The join's 0x01 arena flags (`set_arena_flags`).
    arena_flags: u32,
    /// The NPC menu rows that send at once (Identify Items, Resurrect; `npc_rows`).
    pub npc_rows: npc_rows::NpcRows,
    /// The hire dialog after an activation (replace confirmation, wait for the result; `hire_list`).
    pub hire: hire_list::HireState,
    hire_offers: Option<hire_offer_scope::Scope>,
    /// The cursor item onto one bag item: the throttle and the taken cursor item (`item_use`).
    pub item_use: item_use::CursorUses,
    /// The state set of every known unit and the states.txt sound cues (`state_cues`, W4.4).
    pub states: state_cues::StateCues,
    #[cfg(feature = "world")]
    pub warcry_recipients: warcry_recipients::Recipients,
    #[cfg(feature = "world")]
    pub sigil_hits: warlock_missile_sounds::SigilHits,
    meditation_visible: Vec<((u8, u32, u32), u64)>,
    /// The visible confirmed Paladin aura states (owner, aura skill, activation).
    auras_visible: Vec<((u8, u32, u32), u16, u16, u64)>,
    /// S2C 0x11, the overlays the server plays once on a unit (`unit_overlays`).
    pub unit_overlays: unit_overlays::UnitOverlays,
    /// The Scroll of Inifuss window and the last 0x50 stone order (`quest_scroll`, 0x3E).
    pub quest_scroll: quest_scroll::QuestScroll,
    /// The Horadric Orifice item slot (`item_slot`, 0x58 / 0x44).
    pub item_slot: item_slot::ItemSlot,
    /// Item ids a 0x37 identify request went out for (`before_world`).
    identify_asked: std::collections::BTreeSet<u32>,
    /// The classic NPC greeting flags (`greeting`, W2.2): 0x91 marks, 0x28 greets and may send 0x4D.
    pub greetings: greeting::Greetings,
    /// Greeting selection (`greeting::select_greeting`) and last pick per record.
    pub greeting_picks: greeting::GreetingPicks,
    /// The last 0x27 message list per NPC: (has a type 0 message, has a type 1 message).
    npc_messages: std::collections::BTreeMap<u32, (bool, bool)>,
    /// The NPC whose interaction a 0x28 opened (the classic interacted NPC), until 0x62.
    greeted_npc: Option<u32>,
    /// The last greeting the classic client starts, with a serial (`WireView::greeting`).
    greeting: Option<(u32, greeting::Greeting)>,
    /// The Party screen's squelch / hostile toggles, one at a time (`commands::WireCommand::Relation`).
    pub(crate) relations: d2_gs::party_roster::RelationRequests,
    /// c2s.5d.pending-refusal: when the pending relation toggle was written (`party_answer`).
    pub(crate) relation_answer: party_answer::AnswerClock,
    /// c2s.5d.pending-refusal: when the pending corpse-loot request (0x5D 1, `play`'s `PartyLootRequests`) was written.
    pub loot_answer: party_answer::AnswerClock,
    /// Messages the state asks to send without a command (the hire list request); `take_outgoing`.
    pub(crate) outgoing: Vec<d2_gs::d2gs_messages::ClientMessage>,
    /// The session clock of the last frame (ms).
    pub(crate) now_ms: u64,
    /// Frames decoded and routed, per opcode (diagnostics and tests).
    pub routed: Vec<(u8, route::Route)>,
    /// Frames the full catalogue refused (the older decoder may still have taken them).
    pub refused: u32,
    revision: u64,
    /// overlay.txt names a state names but the table lacks (logged once each).
    overlay_misses: std::collections::BTreeSet<String>,
    #[cfg(feature = "world")]
    backlight: state_overlays::Backlight,
    /// 0x11 overlay ids without an overlay.txt row (logged once each).
    unit_overlay_misses: std::collections::BTreeSet<u16>,
    view: Option<Arc<WireView>>,
    view_revision: u64,
    /// The trade page's item grids (`trade_items`) and the ones the last view carries.
    trade_items: trade_items::TradeItemViews,
    trade_items_shown: Option<Arc<trade_items::TradeItems>>,
    keep_routes: bool,
    /// Local Poison Explosion (skill 83) targets. The server sets corpse_noselect (118) without
    /// corpse_nodraw (104). Hide these targets on confirmation of 118, leaving Find Item and
    /// Find Potion corpses visible.
    poison_corpses: std::collections::BTreeSet<(ServerUnitId, u32)>,
    /// Tests: item ids the command guards treat as confirmed (the live c2s frames name items no live s2c frame of the
    /// fixture carries).
    #[cfg(test)]
    pub test_items: std::collections::BTreeSet<u32>,
}

/// What the window draws of this state; one `Arc` per change (`Wire::publish`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct WireView {
    /// Negotiated session snapshots and live successes. Empty on classic connections.
    pub native: native::NativeView,
    pub revision: u64,
    /// The game message lines, oldest first (0x5A event text and 0x26 chat; `chat_view`).
    pub lines: Vec<chat_view::MessageLine>,
    /// Sender name of the most recent incoming whisper (`0x26` type 2) for `/r`.
    pub last_whisper_from: Option<String>,
    /// Overhead texts by unit (0x26 type 5; cleared by 0x76).
    pub overhead: Vec<chat_view::Overhead>,
    /// Town portals the server described (0x60 / 0x82).
    pub portals: Vec<portal_view::PortalView>,
    /// The player trade the server keeps open (0x77 / 0x78 / 0x79); None: no trade.
    pub trade: Option<player_trade::TradeView>,
    /// NPC alerts (0x8A) not yet answered by an interaction.
    pub npc_alerts: Vec<npc_services::NpcAlert>,
    /// The mercenaries the open hire list offers (0x4F / 0x4E), with their values (`hire_list`).
    pub hire_list: Vec<npc_services::HireOffer>,
    /// The hire dialog after an activation.
    pub hire: hire_list::HireState,
    /// The time of day the server set (0x53), the last cinematic (0x61) and the last unique quest event (0x89).
    pub environment: Option<quest_events::Environment>,
    pub cinematic: Option<u8>,
    /// The last 0x89 quest event with its serial (`quest_events::QuestEvent`).
    pub quest_event: Option<(u64, quest_events::QuestEvent)>,
    /// The session end, once the server sent it.
    pub session_end: Option<unit_facts::SessionEnd>,
    /// The trade page's item grids while a trade page is open (`trade_items`; `Wire::publish_with_items`).
    pub trade_items: Option<Arc<trade_items::TradeItems>>,
    /// Other players' 0x20 stats by unit id (`unit_facts::RemoteStats`).
    pub remote_players: Vec<(u32, unit_facts::RemoteStats)>,
    /// The states of every known unit by (unit type, unit id), read-only (`state_cues`; the overlays belong to
    /// clientsorc).
    pub unit_states: Vec<((u8, u32), Vec<u16>)>,
    /// Strictly decoded state 48 keyed by (unit type, GUID, generation) and activation.
    pub confirmed_meditation: Vec<((u8, u32, u32), u64)>,
    /// The other confirmed Paladin aura states: (unit type, GUID, generation), aura skill, activation.
    pub confirmed_auras: Vec<((u8, u32, u32), u16, u16, u64)>,
    /// Warm-up hints for the asset loader (`unit_facts`): the monstats ids 0xA4 asked to precache this session, and
    /// how many 0x7E act COF loads arrived. Read-only; nothing here loads assets.
    pub precache_monsters: Vec<u16>,
    pub cof_loads: u32,
    /// The last NPC greeting (serial, class, mode) for the NPC sound owner (`greeting`; the sound is not played here).
    pub greeting: Option<(u32, greeting::Greeting)>,
    /// The Scroll of Inifuss window (`quest_scroll`; drawn by `presentation::scroll`).
    pub quest_scroll: quest_scroll::QuestScrollView,
    /// The Horadric Orifice item slot (`item_slot`; drawn by `presentation::imbue`).
    pub item_slot: item_slot::ItemSlotView,
}

impl Wire {
    pub fn new() -> Self {
        Self::default()
    }

    /// Tests keep every routed frame; the session keeps a counter only.
    #[cfg(test)]
    pub fn keeping_routes() -> Self {
        Self { keep_routes: true, ..Self::default() }
    }

    /// One event of the session loop and its frame bytes (`Session::next_world_frame`). A frame the older decoders left
    /// to the catalogue arrives decoded (`WorldEvent::Message`); of the frames they took, only [`RAW_OPCODES`] are
    /// decoded again here.
    pub fn on_world(&mut self, event: &WorldEvent, raw: &[u8], facts: &Facts<'_>) -> Vec<Effect> {
        self.on_world_inner(
            event,
            raw,
            facts,
            crate::ruleset::d2r().then(native::caps),
            #[cfg(feature = "world")]
            None,
        )
    }

    fn on_player_left(&mut self, player: u32, local: Option<u32>) {
        self.units.clear_party_player(player);
        if local != Some(player) {
            self.retire_peer_facts(player);
        }
    }

    fn retire_peer_facts(&mut self, player: u32) {
        let removed = self.units.on_removed(0, player);
        if self.states.on_removed(0, player) || removed {
            self.bump();
        }
    }

    fn retire_visible_player_facts(&mut self, local: Option<u32>) {
        let players: Vec<_> = self.units.remote_players.keys().copied()
            .filter(|&id| Some(id) != local).collect();
        for player in players {
            self.retire_peer_facts(player);
        }
    }

    fn on_world_inner(
        &mut self,
        event: &WorldEvent,
        raw: &[u8],
        facts: &Facts<'_>,
        native_caps: Option<u32>,
        #[cfg(feature = "world")] movement: Option<&crate::play::movement::MovementLane>,
    ) -> Vec<Effect> {
        self.now_ms = facts.now_ms;
        let mut native_effects = Vec::new();
        if let Some(caps) = native_caps {
            native_effects = self.observe_native(event, raw, caps, &facts.world.monsters, native::show_zone);
            if matches!(event, WorldEvent::Other(op) if native::event_capability(*op).is_some()) {
                return native_effects;
            }
        }
        if let WorldEvent::Pet(d2_gs::hirelings::PetPacket::Update { added: false, pet, .. }) = event
            && self.states.retire_meditation_pet(*pet)
        {
            self.bump();
        }
        if let Some(&opcode) = raw.first() {
            self.observe_hire_opcode(opcode);
        }
        if self.hire.expire(facts.now_ms) {
            if let Some(scope) = &mut self.hire_offers {
                scope.expire_hire_refresh();
            }
            self.bump();
        }
        if self.trade.observe_world(event) {
            self.bump();
        }
        // NET.client-wiring.c2s.44: a placed staff the confirmed items no longer show on the local cursor leaves the slot.
        if self.item_slot.sync_custody(&facts.world.items) {
            self.bump();
        }
        // 0x11 reaches the session as an owner cast message; its reader is here (`unit_overlays`).
        if raw.first() == Some(&unit_overlays::OPCODE) {
            let remote = &self.units.remote_players;
            self.unit_overlays.off = !unit_overlays::enabled();
            let rows = state_overlays::OverlayRows::installed().map(|r| r.len());
            self.unit_overlays.on_frame(raw, facts, |id| remote.contains_key(&id), rows);
        }
        let mut effects = match event {
            WorldEvent::Message(message) => self.on_message(message, facts),
            // 0x7F is already decoded by the life path. A pet sharing a roster GUID has no player area.
            WorldEvent::Pet(PetPacket::UnitLife { is_player: true, unit, level, .. }) => {
                self.on_party_area(*unit, *level, facts);
                Vec::new()
            }
            WorldEvent::Roster(RosterPacket::Left { player }) => {
                self.on_player_left(*player, facts.world.player_id);
                Vec::new()
            }
            WorldEvent::UnloadComplete => {
                self.retire_visible_player_facts(facts.world.player_id);
                self.units.reset_party_map();
                Vec::new()
            }
            WorldEvent::SkillSelected { unit_type: 0, id, .. } if facts.world.player_id == Some(*id) => {
                self.states.sync_selected_aura(
                    state_cues::confirmed_auras::own_cue(facts.world),
                    state_cues::StateRows::installed(),
                    state_cues::sounds_enabled(),
                );
                Vec::new()
            }
            WorldEvent::WideUnitStat { unit_id, stat, value } => {
                if self.units.on_unit_stat(*unit_id, *stat, *value, facts) {
                    self.bump();
                }
                Vec::new()
            }
            WorldEvent::UnitState(bytes) => {
                #[cfg(feature = "world")]
                let issued_from = self.quickness_peer.as_ref().map(|_| self.states.overlays.len());
                let (effects, _strict) = self.on_state_frame(bytes, facts);
                #[cfg(feature = "world")]
                if let Some(movement) = movement {
                    if let (Some(probe), Some(start)) = (&mut self.quickness_peer, issued_from) {
                        probe.observe(facts.world.player_id, &movement.players, bytes, _strict.as_ref(),
                            &self.states.overlays[start..], facts.now_ms);
                    }
                    self.warcry_recipients.observe_state(bytes, _strict.as_ref(), facts.world, movement);
                    self.sigil_hits.observe(_strict.as_ref(), facts.world, movement, &mut self.states.sounds);
                }
                effects
            }
            WorldEvent::Monster(packet)
                if packet.is_monster()
                    && !matches!(packet, d2_gs::monsters::MonsterPacket::Removed { .. })
                    && facts.world.monsters.get(packet.unit_id()).is_some_and(|u| !u.alive()) =>
            {
                let (changed, color) = self.states.on_monster_death(
                    packet.unit_id().0,
                    facts,
                    state_cues::StateRows::installed(),
                );
                if changed {
                    self.bump();
                }
                color.into_iter().collect()
            }
            _ if raw.first().is_some_and(|o| RAW_OPCODES.contains(o)) => self.on_frame(raw, facts),
            _ => Vec::new(),
        };
        if !native_effects.is_empty() {
            native_effects.extend(effects);
            effects = native_effects;
        }
        effects
    }

    /// One server frame (its exact bytes). Returns the effects for the session loop.
    pub fn on_frame(&mut self, frame: &[u8], facts: &Facts<'_>) -> Vec<Effect> {
        // The state frames reach the session as `WorldEvent::UnitState` (their stat lists need the installed widths).
        if (0xA7..=0xAA).contains(&frame.first().copied().unwrap_or(0)) {
            return self.on_state_frame(frame, facts).0;
        }
        let message = match ServerMessage::decode(frame) {
            Ok(message) => message,
            Err(_) => {
                self.refused += 1;
                return Vec::new();
            }
        };
        self.on_message(&message, facts)
    }

    /// One decoded server message.
    pub fn on_message(&mut self, message: &ServerMessage, facts: &Facts<'_>) -> Vec<Effect> {
        use route::{Consumer, Route};
        let route = route::route(message);
        if self.keep_routes {
            self.routed.push((message.opcode(), route));
        }
        let mut effects = Vec::new();
        let changed = match route {
            Route::Wire(Consumer::EventText) | Route::Wire(Consumer::Chat) => self.log.on_message(message, facts),
            Route::Wire(Consumer::Portal) => self.portals.on_message(message, facts),
            Route::Wire(Consumer::Trade) => {
                if let ServerMessage::TradeUnit(m) = message {
                    effects.push(Effect::ClearInventory { unit_type: m.unit_type, unit_id: m.unit_id });
                }
                self.trade.on_message(message, facts)
            }
            Route::Wire(Consumer::NpcServices) => {
                match (&mut self.hire_offers, message) {
                    (Some(scope), ServerMessage::MercListStart(_)) => {
                        let changed = self.npcs.on_message(message, facts);
                        if scope.start() {
                            self.hire.confirming = None;
                            true
                        } else {
                            changed
                        }
                    }
                    (Some(scope), ServerMessage::MercForHire(row))
                        if !scope.accepts_row()
                            || self.npcs.hire_list().iter().any(|offer| offer.name_id == row.name_id) => false,
                    _ => self.npcs.on_message(message, facts),
                }
            }
            Route::Wire(Consumer::QuestEvents) => self.quests.on_message(message, facts),
            Route::Wire(Consumer::UnitFacts) => {
                let (changed, effect) = self.units.on_message(message, facts);
                effects.extend(effect);
                changed
            }
            Route::Base(_) | Route::Owner(_) | Route::Ignored(_) => false,
        };
        // The interaction side effects the original client couples to other messages.
        match message {
            // 0x27 names the NPC of the interaction (`npc_services` notes: the alerts end at the 0x28).
            // It also opens the NPC dialog, which requests the hire list from a hire NPC (`hire_list`).
            ServerMessage::NpcInfo(info) => {
                // The NPC's message list for the 0x28 greeting rule (`greeting` notes).
                let listed = &info.entries[..usize::from(info.count).min(info.entries.len())];
                let has = |t: u8| listed.iter().any(|e| e.menu == t);
                self.npc_messages.insert(info.unit_id, (has(0), has(1)));
                // A single show-type-3 message on a monster goes overhead (`chat_view` notes).
                if self.log.on_preset_talk(info, facts) {
                    self.bump();
                }
                if !self.window_npc_writes {
                    self.accept_window_npc(facts.world, info.unit_id);
                }
            }
            // 0x91 marks the speech entries updated (`greeting`); the monstats row check as `npc_services`.
            ServerMessage::ActNpcFlags(m) => {
                let rows = facts.world.monsters.catalog().map(|c| c.len());
                let ids: Vec<u16> = m.flags.iter().take(12).copied().filter(|&id| rows.is_none_or(|n| usize::from(id) < n)).collect();
                self.greetings.mark_updated(&ids);
            }
            // 0x28 opens the interaction of a known NPC: the classic greeting and its 0x4D (`greeting` notes).
            ServerMessage::QuestInfo(q) if q.unit_type == npc_services::UNIT_MONSTER => {
                let class = crate::npc_menu_view::class_of(&facts.world.monsters)(q.unit_id);
                if let Some(class) = class {
                    // The NPC alerts of every NPC end (`npc_services` notes).
                    let npcs = npc_services::NpcClasses::installed();
                    let is_npc = |id: u32| {
                        let row = facts.world.monsters.get(d2_gs::monsters::ServerUnitId(id)).and_then(|m| m.class.id.clone());
                        match (npcs, row) {
                            (Some(t), Some(row)) => t.has(&row),
                            _ => true,
                        }
                    };
                    let alerts_changed = if self.window_npc_writes {
                        self.npcs.clear_npc_alerts(is_npc)
                    } else {
                        self.npcs.on_interaction_open(q.unit_id, is_npc)
                    };
                    if alerts_changed {
                        self.bump();
                    }
                    if !self.window_npc_writes {
                        let (message_type0, message_type1) = self.npc_messages.get(&q.unit_id).copied().unwrap_or_default();
                        let cursor_item = facts.world.items.cursor().is_some();
                        let same_npc = self.greeted_npc == Some(q.unit_id);
                        if !message_type0 && !cursor_item {
                            self.greeted_npc = Some(q.unit_id);
                        }
                        self.record_npc_greeting(greeting::Interaction { class, cursor_item, message_type0, message_type1, same_npc });
                    }
                }
            }
            // Act-end 0x61 sets the player busy until 0x48. This client plays no cutscene,
            // so acknowledge immediately instead of waiting for playback to finish.
            ServerMessage::Cinematic(_) => {
                self.outgoing.push(d2_gs::d2gs_messages::ClientMessage::TurnOffBusyState(
                    d2_gs::d2gs_messages::c2s::TurnOffBusyState {},
                ));
            }
            // 0x58 opens, updates and closes the item slot dialog (`item_slot`).
            ServerMessage::UnitActionResult(m) => {
                let (changed, cancel) = self.item_slot.on_unit_action(m, facts.now_ms);
                if changed {
                    self.bump();
                }
                if let (Some(commands::WireCommand::Orifice { object, .. }), Some(player)) = (cancel, facts.world.player_id) {
                    self.outgoing.push(d2_gs::d2gs_messages::ClientMessage::AnvilSlot(
                        d2_gs::d2gs_messages::c2s::AnvilSlot { player_id: player, anvil_id: object, item_id: 0, state: 2, zero_0f: 0 },
                    ));
                }
            }
            // 0x50 quest 4 is the stone order of the Scroll of Inifuss (`quest_scroll`).
            ServerMessage::QuestSpecial(m) => {
                if self.quest_scroll.on_quest_special(m) {
                    self.bump();
                }
            }
            // 0x2A diagnostics still see this frame. Its bytes cannot bind a hire/replace confirmation to a
            // sent offer, and code 5 is shared by hire and revive. The hire UI retains its owned expiry/close.
            ServerMessage::NpcTransaction(_) => {}
            // Direct typed replay can also carry 0x7F. Use the same roster gate as the session's life event.
            ServerMessage::AllyPartyInfo(m) if m.is_player != 0 => {
                self.on_party_area(m.unit_id as u32, m.area, facts);
            }
            // 0x0A removes a unit: its portal, overhead text and alert go with it.
            ServerMessage::RemoveUnit(unit) => {
                let e = self.units.on_removed(unit.unit_type, unit.unit_id);
                let e = self.native.remove_unit(unit.unit_type, unit.unit_id) || e;
                let e = self.states.on_removed(unit.unit_type, unit.unit_id) || e;
                let a = self.portals.on_removed(unit.unit_type, unit.unit_id);
                let b = self.log.on_removed(unit.unit_type, unit.unit_id);
                let c = self.npcs.on_removed(unit.unit_type, unit.unit_id);
                if unit.unit_type == npc_services::UNIT_MONSTER {
                    self.npc_messages.remove(&unit.unit_id);
                    if self.greeted_npc == Some(unit.unit_id) {
                        self.greeted_npc = None;
                    }
                }
                let d = unit.unit_type == npc_services::UNIT_MONSTER && self.hire.open == Some(unit.unit_id) && self.hire.close();
                // town: the NPC mode item slot of a removed NPC closes (no 0x30: the unit is gone).
                let d = (unit.unit_type == npc_services::UNIT_MONSTER && self.item_slot.drop_npc(Some(unit.unit_id))) || d;
                if unit.unit_type == npc_services::UNIT_MONSTER
                    && self.hire_offers.as_ref().and_then(hire_offer_scope::Scope::owner)
                        .is_some_and(|owner| owner.npc == unit.unit_id)
                {
                    self.retire_hire_offers();
                }
                if a || b || c || d || e {
                    self.bump();
                }
            }
            // For 0x62, unit type 1 closes the NPC menu regardless of GUID. Types 2, 4 and 6
            // close active panels, assumed to include the NPC menu. Types 0, 3 and 5 do nothing.
            ServerMessage::InteractionTarget(m) if npc_services::NpcServices::ends_interaction(m.unit_type) => {
                self.npcs.on_interaction_end();
                self.retire_hire_offers();
                self.greeted_npc = None;
                if self.hire.close() {
                    self.bump();
                }
            }
            ServerMessage::GameExitSuccessful(_) | ServerMessage::SystemError(_) => {
                if self.retain_native(0, native::show_zone) {
                    effects.push(Effect::ClearHirelingSpeeds);
                }
            }
            ServerMessage::PlayerLeft(m) => self.on_player_left(m.unit_id, facts.world.player_id),
            ServerMessage::UnloadComplete(_) => {
                self.retire_visible_player_facts(facts.world.player_id);
                let (status_changed, speeds_cleared) = self.reset_monster_status(true);
                if status_changed {
                    self.bump();
                }
                if speeds_cleared {
                    effects.push(Effect::ClearHirelingSpeeds);
                }
            }
            ServerMessage::LoadAct(_) => {
                let (_, speeds_cleared) = self.reset_monster_status(false);
                if speeds_cleared {
                    effects.push(Effect::ClearHirelingSpeeds);
                }
                self.retire_visible_player_facts(facts.world.player_id);
                self.units.reset_act();
                self.states.reset_act();
                #[cfg(feature = "world")]
                self.backlight.reset_act(&mut self.states.overlays);
                self.portals.reset_act();
                self.npcs.reset_act();
                self.item_slot.drop_npc(None);
                self.retire_hire_offers();
                self.npc_messages.clear();
                self.greeted_npc = None;
                self.log.reset_act();
                self.hire.close();
                self.bump();
            }
            _ => {}
        }
        if changed {
            self.bump();
        }
        self.npc_rows.hide = self.hire.open.is_some();
        effects
    }

    fn on_party_area(&mut self, player: u32, area: u16, facts: &Facts<'_>) {
        if facts.world.party.member(player).is_some() {
            self.units.set_party_area(player, area);
        }
    }

    /// play.rs clientwire HOOK before `ClientWorld::apply`. Retire points on a roster identity or party
    /// change, and check for a 0x37 identify request while the bought item is still absent.
    pub fn before_world(&mut self, world: &ClientWorld, event: &WorldEvent) {
        use d2_items::items::{ItemAction, ItemFlags};
        if let WorldEvent::Monster(d2_gs::monsters::MonsterPacket::Removed { unit }) = event
            && unit.unit_type == npc_services::UNIT_MONSTER && native::caps() & d2_gs::d2r::CAP_WARLOCK != 0
        {
            self.warlock.remember_removed(&world.monsters, unit.id);
        }
        if let WorldEvent::Roster(packet) = event {
            let local = world.party.local();
            let party = match packet {
                // A local leave/rejoin starts a new recipient roster even if its party ID is reused.
                RosterPacket::Join(m) if local == Some(m.player) => {
                    self.units.reset_party_map();
                    None
                }
                RosterPacket::Left { player } if local == Some(*player) => {
                    self.units.reset_party_map();
                    None
                }
                RosterPacket::Join(m) => {
                    self.units.clear_party_player(m.player);
                    Some((m.player, m.party))
                }
                RosterPacket::Update(m) => Some((m.player, m.party)),
                RosterPacket::PartyAssign { player, party } => Some((*player, *party)),
                _ => None,
            };
            if let Some((player, party)) = party
                && world.party.member(player).is_some_and(|member| member.party != party)
            {
                if local == Some(player) {
                    self.units.reset_party_map();
                } else {
                    self.units.clear_party_player(player);
                }
            }
        }
        let WorldEvent::Item(p) = event else { return };
        let local = match (p.opcode, p.action) {
            (0x9C, ItemAction::PutInContainer) => true,
            (0x9D, ItemAction::Equip) => p.owner.is_some_and(|o| o.unit_type == 0 && Some(o.unit_id) == world.player_id),
            _ => false,
        };
        let flags = p.item.flags.unwrap_or(ItemFlags(0));
        let bought = flags.has(ItemFlags::TARGET) && !flags.has(ItemFlags::IDENTIFIED);
        if local && bought && world.items.get(p.item_id).is_none() && self.identify_asked.insert(p.item_id) {
            self.outgoing.push(d2_gs::d2gs_messages::ClientMessage::GambleIdentify(
                d2_gs::d2gs_messages::c2s::GambleIdentify { item_id: p.item_id },
            ));
        }
    }

    /// One 0xA7..=0xAA frame (`state_cues`).
    fn on_state_frame(&mut self, frame: &[u8], facts: &Facts<'_>)
        -> (Vec<Effect>, Option<d2_gs::unit_states::StateMessage>)
    {
        let remote = &self.units.remote_players;
        let rows = state_cues::StateRows::installed();
        let (changed, corpse, color, strict) = self.states.on_frame_with_corpse(
            frame, facts, |id| remote.contains_key(&id), rows, state_cues::sounds_enabled(),
        );
        if changed {
            self.bump();
        }
        let mut effects: Vec<Effect> = corpse.into_iter().chain(color).collect();
        if let Some(ref msg) = strict {
            let (kind, unit_id) = msg.unit();
            if kind == 1
                && let Some(unit) = facts.world.monsters.get(ServerUnitId(unit_id))
            {
                let prev = unit.state_flags.unwrap_or(0);
                let flags = fold_state_flags(prev, msg, invis_state_on());
                if flags != prev {
                    effects.push(Effect::MonsterStates { id: ServerUnitId(unit_id), spawn: unit.spawn, flags });
                }
                use d2_gs::unit_states::StateMessage as M;
                let mount = matches!(msg, M::All { .. })
                    || matches!(msg, M::On { state, .. } | M::Set { state, .. } | M::Off { state, .. }
                        if [crate::monsters::STATE_ATTACHED, crate::monsters::STATE_SOURCEUNIT].contains(state));
                if mount {
                    effects.push(Effect::MonsterMountState(msg.clone()));
                }
                let speed_state = match msg {
                    M::All { .. } => true,
                    M::Set { state, stats, .. } => {
                        stats.iter().any(|s| s.stat == 68)
                            || facts.world.monsters.has_speed_state(ServerUnitId(unit_id), *state)
                    }
                    M::On { state, .. } | M::Off { state, .. } => {
                        facts.world.monsters.has_speed_state(ServerUnitId(unit_id), *state)
                    }
                };
                if speed_state {
                    effects.push(Effect::MonsterSpeedState(msg.clone()));
                }
            }
        }
        (effects, strict)
    }

    /// The session drains state sounds and received Walk notices after each frame.
    pub fn take_sounds(&mut self) -> Vec<String> {
        let mut sounds = std::mem::take(&mut self.states.sounds);
        self.walk.drain_into(&mut sounds);
        sounds
    }

    /// The state overlay cues of every unit, oldest first, resolved through overlay.txt (`state_overlays`; drawn by the
    /// world host's owner, barb). Without overlay.txt nothing is handed over.
    /// The 0x11 overlays to play once, oldest first, resolved through overlay.txt (drawn by the overlay host's
    /// owner, barb). Without overlay.txt nothing is handed over.
    pub fn take_unit_overlays(&mut self) -> Vec<unit_overlays::UnitOverlayCue> {
        let pending = std::mem::take(&mut self.unit_overlays.pending);
        let Some(rows) = state_overlays::OverlayRows::installed() else { return Vec::new() };
        let mut missing = Vec::new();
        let out = unit_overlays::resolve(pending, rows, &mut missing);
        for id in missing {
            if self.unit_overlay_misses.insert(id) {
                eprintln!("clientwire: 0x11 overlay {id} has no overlay.txt row (not drawn)");
            }
        }
        out
    }

    pub fn take_state_overlays(&mut self) -> Vec<state_overlays::StateOverlayCue> {
        self.states.overlays_off = !state_overlays::enabled();
        let cues = std::mem::take(&mut self.states.overlays);
        let Some(rows) = state_overlays::OverlayRows::installed() else { return Vec::new() };
        let mut unresolved = std::collections::BTreeSet::new();
        let out = cues.iter().map(|c| rows.resolve(c, &mut unresolved)).collect();
        for name in unresolved {
            if self.overlay_misses.insert(name.clone()) {
                eprintln!("clientwire: state overlay {name:?} is not in overlay.txt (not drawn)");
            }
        }
        out
    }

    fn bump(&mut self) {
        self.revision += 1;
    }

    /// Mark wire view dirty after appending a local HUD notice line.
    pub fn bump_for_notice(&mut self) {
        self.bump();
    }

    /// play.rs clientwire HOOK: one event of the session loop with its frame bytes. Applies the HUD effects and
    /// returns the session end when the server ended the game (0x06, 0xB4).
    pub fn session_step(
        &mut self,
        world: &mut ClientWorld,
        event: &WorldEvent,
        raw: &[u8],
        now_ms: u64,
    ) -> Option<unit_facts::SessionEnd> {
        let effects = self.on_world(event, raw, &Facts { world, now_ms });
        let end = self.apply_world_effects(world, effects);
        self.walk.receive(event, raw, end.is_some());
        end
    }

    #[cfg(test)]
    pub(crate) fn session_step_native(
        &mut self,
        world: &mut ClientWorld,
        event: &WorldEvent,
        raw: &[u8],
        now_ms: u64,
        caps: u32,
    ) -> Option<unit_facts::SessionEnd> {
        let effects = self.on_world_inner(
            event,
            raw,
            &Facts { world, now_ms },
            Some(native::checked_caps(caps)),
            #[cfg(feature = "world")]
            None,
        );
        let end = self.apply_world_effects(world, effects);
        self.walk.receive(event, raw, end.is_some());
        end
    }

    #[cfg(feature = "world")]
    pub fn play_step(
        &mut self,
        world: &mut ClientWorld,
        event: &WorldEvent,
        raw: &[u8],
        now_ms: u64,
        movement: &crate::play::movement::MovementLane,
    ) -> Option<unit_facts::SessionEnd> {
        if let Some(probe) = &mut self.quickness_peer {
            probe.reconcile(world.player_id, &movement.players, now_ms);
        }
        let cleanup_from = self.quickness_peer.as_ref().filter(|_| !matches!(event, WorldEvent::UnitState(_)))
            .map(|_| self.states.overlays.len());
        self.warcry_recipients.observe_lifecycle(event, world, movement);
        self.sigil_hits.begin(event, world, movement, self.states.sounds.len());
        let effects = self.on_world_inner(
            event,
            raw,
            &Facts { world, now_ms },
            crate::ruleset::d2r().then(native::caps),
            Some(movement),
        );
        if let (Some(probe), Some(start)) = (&mut self.quickness_peer, cleanup_from) {
            probe.cleanup(&self.states.overlays[start..], now_ms);
        }
        let end = self.apply_world_effects(world, effects);
        self.walk.receive(event, raw, end.is_some() || movement.ended);
        if end.is_some() || movement.ended {
            self.quickness_peer = None;
            self.warcry_recipients.close();
        }
        end
    }

    pub fn mark_poison_corpse(&mut self, id: ServerUnitId, spawn: u32) {
        self.poison_corpses.insert((id, spawn));
    }

    fn apply_world_effects(&mut self, world: &mut ClientWorld, effects: Vec<Effect>) -> Option<unit_facts::SessionEnd> {
        let mut end = None;
        for effect in effects {
            match effect {
                Effect::SessionEnd(e) => end = Some(e),
                Effect::ItemNoEquip { item_id, owner, off } => {
                    world.items.apply_no_equip(item_id, owner, off);
                }
                Effect::ItemTooltipBroken { item_id, owner, broken } => {
                    world.items.apply_tooltip_broken(item_id, owner, broken);
                }
                Effect::MonsterKind { unit_id, name_seed, umods, champion } => {
                    world.monsters.apply_kind(ServerUnitId(unit_id), name_seed, umods, champion);
                }
                Effect::MonsterCorpse { id, spawn, mut presentation } => {
                    if presentation.no_select && self.poison_corpses.remove(&(id, spawn)) {
                        presentation.hidden = true;
                    }
                    world.monsters.apply_corpse_presentation(id, spawn, presentation);
                }
                Effect::MonsterColor { id, spawn, shift, frozen, shattered, faded } => {
                    world.monsters.apply_color_shift(id, spawn, shift, frozen, shattered, faded);
                }
                Effect::MonsterStates { id, spawn, flags } => {
                    world.monsters.apply_state_flags(id, spawn, flags);
                }
                Effect::MonsterMountState(msg) => world.monsters.apply_mount_state(&msg),
                Effect::MonsterSpeedState(msg) => world.monsters.apply_speed_state(&msg),
                Effect::HirelingBaseSpeeds { id, spawn, speeds } => {
                    world.monsters.apply_hireling_base_speeds(id, spawn, speeds);
                }
                Effect::ClearHirelingSpeeds => world.monsters.clear_hireling_speeds(),
                Effect::ClearInventory { unit_type, unit_id } => world.items.clear_unit_inventory(unit_type, unit_id),
            }
        }
        end
    }

    /// A session of a game with these join flags (`set_game`).
    pub fn for_game(difficulty: u8, expansion: bool) -> Self {
        let mut wire = Self::default();
        wire.set_game(difficulty, expansion);
        wire
    }

    /// `for_game` plus the arena flags, from the join's 0x01 (`Session::flags`).
    pub fn for_flags(flags: &d2_gs::d2gs::GameFlags) -> Self {
        let mut wire = Self::for_game(flags.difficulty, flags.expansion);
        wire.set_arena_flags(flags.flags);
        wire
    }

    /// The normal window binds hire offers through the accepted town interaction.
    /// The raw protocol console has no town menu handshake and keeps its diagnostic route.
    pub fn for_window(flags: &d2_gs::d2gs::GameFlags) -> Self {
        Self {
            walk: crate::play::realm_clone::Walk::for_window(),
            #[cfg(feature = "world")]
            quickness_peer: quickness_peer::Probe::from_env(),
            hire_offers: Some(hire_offer_scope::Scope::default()), window_npc_writes: true, ..Self::for_flags(flags)
        }
    }

    /// Select a greeting using the act's time of day from the latest 0x53 (default index 2).
    /// `single` indicates one file without a `Group Size` group. `D2R_GREETING_SELECT=0`
    /// uses the fixed rows from `greeting_sound_for_class`.
    pub fn greeting_row(&mut self, class: u16, mode: u8, single: impl Fn(&str) -> bool) -> Option<&'static str> {
        if std::env::var("D2R_GREETING_SELECT").is_ok_and(|v| v.trim() == "0") {
            return greeting::greeting_sound_for_class(class, mode);
        }
        let cycle = self.quests.environment.map_or(2, |e| e.cycle_index);
        self.greeting_picks.pick(class, mode, cycle, single)
    }

    pub fn window_greeting(&mut self, menu: &d2_gs::npc_menu::OpenMenu, cursor_item: bool) -> Option<greeting::Greeting> {
        let has_type = |kind| menu.info.rows().iter().any(|&(menu, _)| menu == kind);
        self.record_npc_greeting(greeting::Interaction {
            class: menu.class,
            cursor_item,
            message_type0: has_type(0),
            message_type1: has_type(1),
            same_npc: false,
        })
    }

    fn record_npc_greeting(&mut self, at: greeting::Interaction) -> Option<greeting::Greeting> {
        let step = self.greetings.on_interaction(at);
        if let Some(g) = step.greeting {
            let serial = self.greeting.map_or(1, |(n, _)| n + 1);
            self.greeting = Some((serial, g));
            self.bump();
        }
        if let Some(monstats) = step.send {
            self.outgoing.push(d2_gs::d2gs_messages::ClientMessage::PlayNpcMessage(
                d2_gs::d2gs_messages::c2s::PlayNpcMessage { monstats },
            ));
        }
        step.greeting
    }

    fn hire_owner(world: &ClientWorld, menu: &d2_gs::npc_menu::NpcMenuSession) -> Option<hire_offer_scope::Owner> {
        let open = menu.open()?;
        let unit = world.monsters.get(d2_gs::monsters::ServerUnitId(open.npc))?;
        (unit.alive() && unit.class.class.0 == open.class && hire_list::HIRE_NPC_CLASSES.contains(&open.class))
            .then_some(hire_offer_scope::Owner { npc: open.npc, spawn: unit.spawn, opened: menu.opens() })
    }

    pub fn request_hire_offers(&mut self, world: &ClientWorld, menu: &d2_gs::npc_menu::NpcMenuSession) {
        let (Some(owner), Some(player), Some(scope)) = (Self::hire_owner(world, menu), world.player_id, &mut self.hire_offers)
        else { return };
        if scope.accept(owner) {
            self.npcs.clear_hire_list();
            self.hire.close();
            self.outgoing.push(Self::hire_list_request(owner.npc, player));
            self.bump();
        }
    }

    fn hire_list_request(npc: u32, player: u32) -> d2_gs::d2gs_messages::ClientMessage {
        use d2_gs::d2gs_messages::{ClientMessage, c2s::NpcTrade};
        ClientMessage::NpcTrade(NpcTrade { action: hire_list::LIST_REQUEST, npc_id: npc, item_id: player })
    }

    /// Closing the Hire panel reopens the NPC dialog. Classic requests its offers
    /// again on that path. An outstanding request for this same dialog covers it.
    fn close_hire_panel(&mut self, player: Option<u32>) -> Option<d2_gs::d2gs_messages::ClientMessage> {
        let npc = self.hire.open.take()?;
        self.hire.confirming = None;
        self.bump();
        let scope = self.hire_offers.as_mut()?;
        let player = player?;
        if !scope.queue_refresh(npc) {
            return None;
        }
        self.npcs.clear_hire_list();
        Some(Self::hire_list_request(npc, player))
    }

    pub fn on_hire_message_written(&mut self, message: &d2_gs::d2gs_messages::ClientMessage) {
        use d2_gs::d2gs_messages::ClientMessage;
        let Some(scope) = &mut self.hire_offers else { return };
        let changed = match message {
            ClientMessage::NpcTrade(request) if request.action == hire_list::LIST_REQUEST =>
                scope.request_written(request.npc_id),
            ClientMessage::Hire(hire) if scope.hire_written(hire.npc_id) => {
                self.npcs.clear_hire_list();
                true
            }
            _ => false,
        };
        if changed {
            self.bump();
        }
    }

    pub fn observe_hire_menu(&mut self, world: &ClientWorld, menu: &d2_gs::npc_menu::NpcMenuSession) {
        if let Some(owner) = self.hire_offers.as_ref().and_then(hire_offer_scope::Scope::owner)
            && Self::hire_owner(world, menu) != Some(owner)
        {
            self.retire_hire_offers();
        }
    }

    fn observe_hire_opcode(&mut self, opcode: u8) {
        if let Some(scope) = &mut self.hire_offers {
            scope.observe_opcode(opcode);
        }
    }

    fn retire_hire_offers(&mut self) {
        if self.hire_offers.as_mut().is_some_and(hire_offer_scope::Scope::retire) {
            self.npcs.clear_hire_list();
            self.hire.close();
            self.npc_rows.hide = false;
            self.bump();
        }
    }

    fn hire_npc(&self) -> Option<u32> {
        match &self.hire_offers {
            Some(scope) => scope.owner().map(|owner| owner.npc),
            None => self.npcs.interacting,
        }
    }

    fn hire_request_serial(&self) -> Option<u64> {
        self.hire_offers.as_ref().and_then(hire_offer_scope::Scope::request)
    }

    fn current_hire_list(&self) -> &[npc_services::HireOffer] {
        if self.hire_offers.is_none() || self.hire_request_serial().is_some() {
            self.npcs.hire_list()
        } else {
            &[]
        }
    }

    /// Whether the current hire NPC answered `0x38(3)` with at least one `0x4E` offer.
    pub fn has_hire_offers(&self) -> bool {
        !self.current_hire_list().is_empty()
    }

    pub fn accept_window_npc(&mut self, world: &ClientWorld, npc: u32) {
        self.npcs.on_interaction(npc);
        if self.hire_offers.is_some() {
            return;
        }
        let class = crate::npc_menu_view::class_of(&world.monsters)(npc);
        if class.is_some_and(|c| hire_list::HIRE_NPC_CLASSES.contains(&c)) {
            let player = world.player_id.unwrap_or(u32::MAX);
            self.outgoing.push(d2_gs::d2gs_messages::ClientMessage::NpcTrade(
                d2_gs::d2gs_messages::c2s::NpcTrade {
                    action: hire_list::LIST_REQUEST,
                    npc_id: npc,
                    item_id: player,
                },
            ));
        }
    }

    /// NET.client-wiring.c2s.44: the session could not write the item slot's accept or cancel. Nothing reached the
    /// server, so the slot returns to `before` (the placed staff and its offer; no Waiting, no Select cue).
    pub fn item_slot_unsent(&mut self, before: item_slot::ItemSlot) {
        self.item_slot = before;
        self.bump();
    }

    /// town: a reward row (Imbue / Add Sockets / Personalize) opens the item slot window in its NPC mode
    /// (`item_slot::ItemSlot::open_npc`). False when the window is busy with another dialog.
    pub fn open_item_service(&mut self, npc: u32, entry: d2_gs::npc_menu::MenuEntry) -> bool {
        self.item_slot.expansion = self.npcs.game.is_some_and(|g| g.expansion);
        let opened = self.item_slot.open_npc(npc, entry, self.now_ms);
        if opened {
            self.bump();
        }
        opened
    }

    pub fn retire_window_npc(&mut self, npc: u32) {
        // town: an NPC interaction that ends elsewhere also closes its item service window (the 0x30 is the
        // caller's; the slot's own close was already handed over through `ItemSlot::take_npc_close`).
        if self.item_slot.drop_npc(Some(npc)) {
            self.bump();
        }
        if self.npcs.interacting == Some(npc) {
            self.npcs.on_interaction_end();
            self.greeted_npc = None;
            if self.hire.close() {
                self.bump();
            }
        }
    }

    /// The game's difficulty and Expansion flag from the join flags (`Session::flags`); the hire offer values need
    /// them (play.rs / console clientwire HOOK).
    pub fn set_game(&mut self, difficulty: u8, expansion: bool) {
        self.npcs.game = Some(hire_list::HireGame { difficulty, expansion });
    }

    /// A nonzero 0x20 life update moves a dead remote player to TownNeutral and makes them attackable.
    pub fn take_life_restored(&mut self) -> Vec<u32> {
        std::mem::take(&mut self.units.life_restored)
    }

    /// S2C 0x47 / 0x48: the units (type, GUID) whose equipped items to re-check now, oldest first, each once. The
    /// rule is `equip_recheck::recheck` (presentation only; the server's stats stay authoritative). Empty with
    /// `D2R_CLIENT_EQUIP_RECHECK=0`.
    pub fn take_equip_rechecks(&mut self) -> Vec<(u8, u32)> {
        std::mem::take(&mut self.units.equip_rechecks)
    }

    /// The item's broken flag after its last S2C 0x7D (`equip_recheck::repair_break`), None before any. It overrides
    /// the broken bit of the item's 0x9C / 0x9D flags for tooltips, the equipment draw and the Character sheet. The
    /// same 0x7D queues an equip recheck of the owner (`take_equip_rechecks`).
    pub fn item_broken(&self, item: u32) -> Option<bool> {
        self.units.broken_items.get(&item).copied()
    }

    /// The party members the 1.14d automap marks (`automap_party`): same party, not in view (`in_view`: a player
    /// unit the client draws), roster area in the local level's act, at the last 0x90 position. `local_level`: the
    /// local player's level. Empty with `D2R_CLIENT_AUTOMAP_PARTY=0`. clientui owns the automap draw.
    pub fn automap_party(
        &self,
        world: &crate::world::ClientWorld,
        local_level: u32,
        options: automap_party::Options,
        in_view: impl Fn(u32) -> bool,
    ) -> Vec<automap_party::PartyMarker> {
        if !automap_party::enabled() {
            return Vec::new();
        }
        let local = world.party.local();
        let all = world.party.members();
        let local_party = all.iter().find(|m| Some(m.player) == local).map(|m| m.party);
        let members = all.iter().filter(|m| Some(m.player) != local).map(|m| automap_party::Member {
            player: m.player,
            name: &m.name,
            party: (m.party != automap_party::NO_PARTY).then_some(m.party),
        });
        automap_party::markers(local_party, local_level, members, in_view, &self.units.party_areas, &self.units.party_positions, options)
    }

    /// Connect the current roster snapshot to the explicit, ordered party position facts.
    pub fn confirmed_automap_view(
        &self,
        world: Option<crate::world_feed::WorldIdentity>,
        level: Option<u16>,
        roster: Option<&crate::party_feed::PartyView>,
    ) -> Option<automap_party::ConfirmedView> {
        if !automap_party::enabled() {
            return None;
        }
        automap_party::confirmed_view(world?, level?, roster?, &self.units.party_areas, &self.units.party_positions)
    }

    /// The units to draw see-through now (`see_through`): ghostly champions and units holding the Fade state. Empty
    /// with `D2R_CLIENT_SEE_THROUGH=0`. equip owns the translucent draw.
    pub fn see_through(&self, world: &crate::world::ClientWorld) -> Vec<((u8, u32), see_through::SeeThrough)> {
        if !see_through::enabled() {
            return Vec::new();
        }
        let states = see_through::see_through_states(state_cues::StateRows::installed());
        see_through::all(&self.states.units, ghostly_monsters(world), &states)
    }

    /// One unit's see-through reason (`see_through` for one unit).
    pub fn unit_see_through(&self, world: &crate::world::ClientWorld, unit_type: u8, unit_id: u32) -> Option<see_through::SeeThrough> {
        if !see_through::enabled() {
            return None;
        }
        let states = see_through::see_through_states(state_cues::StateRows::installed());
        let ghostly = unit_type == 1 && ghostly_monsters(world).any(|id| id == unit_id);
        see_through::of_unit(unit_type, self.states.units.get(&(unit_type, unit_id)), ghostly, &states)
    }

    /// Arena flags from the join's 0x01 (`kill_count` uses bit 1 for an arena level).
    pub fn set_arena_flags(&mut self, flags: u32) {
        self.arena_flags = flags;
    }

    /// The 0x65 scores the 1.14d client draws: None outside an arena level (`kill_count`).
    pub fn arena_scores(&self, world: &crate::world::ClientWorld) -> Option<kill_count::ArenaScores> {
        kill_count::arena_scores(self.arena_flags, &self.units.kill_counts, world.player_id, |id| world.party.member(id).is_some())
    }


    /// True once the server has confirmed the trade window open (`0x77 0x06` and `0x78`) and our
    /// grid accepts `0x18` / `0x19` commands (`crate::trade_actions`).
    pub fn trade_page_open(&self) -> bool {
        self.trade.grid_open()
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// The window's view; the same `Arc` until the state changes.
    /// [`Self::publish`] with the trade page's item grids from the live items (`trade_items`).
    pub fn publish_with_items(&mut self, items: &mut crate::live_items::LiveItems) -> Arc<WireView> {
        // Publish confirmed trade-grid items whenever the trade page is shown so server item
        // updates arriving around 0x77 0x06 / 0x78 are never hidden.
        let open = self.trade.page_shown();
        let grids = self.trade_items.publish(open, items);
        let same = match (&grids, &self.trade_items_shown) {
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        };
        if !same {
            self.trade_items_shown = grids;
            self.revision += 1;
        }
        self.publish()
    }

    /// Join the confirmed state recipients to the current graphical session's identities.
    pub fn refresh_meditation_owners(&mut self, world: &ClientWorld) {
        let visible = self.states.confirmed_meditation(world);
        if self.meditation_visible != visible {
            self.meditation_visible = visible;
            self.bump();
        }
        let auras = self.states.confirmed_auras(world);
        if self.auras_visible != auras {
            self.auras_visible = auras;
            self.bump();
        }
    }

    pub fn publish(&mut self) -> Arc<WireView> {
        // A capability can disappear without another world frame. Retire it before the cache check.
        self.retain_native(native::caps(), native::show_zone);
        self.publish_current()
    }

    fn publish_current(&mut self) -> Arc<WireView> {
        if let Some(view) = self.view.as_ref().filter(|_| self.view_revision == self.revision) {
            return Arc::clone(view);
        }
        let view = Arc::new(WireView {
            native: self.native.clone(),
            revision: self.revision,
            lines: self.log.lines().to_vec(),
            last_whisper_from: self.log.last_whisper_from().map(str::to_owned),
            overhead: self.log.overhead(),
            portals: self.portals.views(),
            trade: self.trade.view(),
            npc_alerts: self.npcs.alerts(),
            hire_list: self.current_hire_list().to_vec(),
            hire: hire_list::HireState { request: self.hire_request_serial(), ..self.hire.clone() },
            environment: self.quests.environment,
            cinematic: self.quests.cinematic,
            quest_event: self.quests.last_event,
            session_end: self.units.session_end.clone(),
            trade_items: self.trade_items_shown.clone(),
            remote_players: self.units.remote_players.iter().map(|(&id, &s)| (id, s)).collect(),
            unit_states: self.states.units.iter().map(|(&k, v)| (k, v.iter().copied().collect())).collect(),
            confirmed_meditation: self.meditation_visible.clone(),
            confirmed_auras: self.auras_visible.clone(),
            precache_monsters: self.units.precached.iter().copied().collect(),
            cof_loads: self.units.cof_loads,
            greeting: self.greeting,
            quest_scroll: self.quest_scroll.view.clone(),
            item_slot: self.item_slot.view.clone(),
        });
        self.view = Some(Arc::clone(&view));
        self.view_revision = self.revision;
        view
    }
}

/// Monsters whose 0xAC set the ghostly bit (`see_through`).
fn ghostly_monsters(world: &crate::world::ClientWorld) -> impl Iterator<Item = u32> + '_ {
    world.monsters.units().filter(|m| m.instance.ghostly()).map(|m| m.id.0)
}

/// Whether `STATE_INVIS` is forwarded in the monster state flags
/// (`D2R_UNIT_INVIS`, default on).
pub(crate) fn invis_state_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("D2R_UNIT_INVIS").map_or(true, |v| v.trim() != "0"))
}

/// The `invis` state (states.txt row 146).
pub(crate) const STATE_INVIS: u16 = 146;

/// The monster state-flag bit of a server state: `STATE_FREEZE` 1 -> bit 0, `STATE_COLD` 11 -> bit 1, `STATE_POISON` 2
/// -> bit 2, and pf `STATE_INVIS` 146 -> bit 3 when `invis` is on (d2r-render
/// `map_external_units::EXT_STATE_INVIS`, read by the slice-1 unit caster admission). None for other states.
pub(crate) fn state_flag_bit(state: u16, invis: bool) -> Option<u8> {
    match state {
        1 => Some(1 << 0),
        11 => Some(1 << 1),
        2 => Some(1 << 2),
        STATE_INVIS if invis => Some(1 << 3),
        _ => None,
    }
}

/// The monster state flags after one confirmed state message (0xA7 on, 0xA8 set, 0xA9 off, 0xAA all).
pub(crate) fn fold_state_flags(prev: u8, msg: &d2_gs::unit_states::StateMessage, invis: bool) -> u8 {
    use d2_gs::unit_states::StateMessage;
    let set = |flags: u8, state: u16, active: bool| match state_flag_bit(state, invis) {
        Some(bit) if active => flags | bit,
        Some(bit) => flags & !bit,
        None => flags,
    };
    match msg {
        StateMessage::On { state, .. } | StateMessage::Set { state, .. } => set(prev, *state, true),
        StateMessage::Off { state, .. } => set(prev, *state, false),
        StateMessage::All { states, .. } => states.iter().fold(0, |f, (state, _)| set(f, *state, true)),
    }
}

#[cfg(test)]
mod invis_tests {
    use super::*;
    use d2_gs::unit_states::StateMessage;

    #[test]
    fn invis_state_flag() {
        let on = |state| StateMessage::On { unit_type: 1, unit_id: 7, state };
        let off = |state| StateMessage::Off { unit_type: 1, unit_id: 7, state };
        // The bits are unchanged.
        assert_eq!(fold_state_flags(0, &on(1), true), 1);
        assert_eq!(fold_state_flags(0, &on(11), true), 2);
        assert_eq!(fold_state_flags(0, &on(2), true), 4);
        assert_eq!(fold_state_flags(7, &on(159), true), 7);
        // STATE_INVIS sets and clears bit 3; with the switch off it is not forwarded.
        assert_eq!(fold_state_flags(2, &on(STATE_INVIS), true), 2 | 8);
        assert_eq!(fold_state_flags(2, &StateMessage::Set { unit_type: 1, unit_id: 7, state: STATE_INVIS, stats: vec![] }, true), 2 | 8);
        assert_eq!(fold_state_flags(2 | 8, &off(STATE_INVIS), true), 2);
        assert_eq!(fold_state_flags(2, &on(STATE_INVIS), false), 2);
        // 0xAA replaces the whole set.
        assert_eq!(fold_state_flags(1 | 8, &StateMessage::All { unit_type: 1, unit_id: 7, states: vec![(11, None), (STATE_INVIS, None)] }, true), 2 | 8);
        assert_eq!(fold_state_flags(1 | 8, &StateMessage::All { unit_type: 1, unit_id: 7, states: vec![] }, true), 0);
        // The renderer reads the same bit.
        #[cfg(feature = "world")]
        assert_eq!(state_flag_bit(STATE_INVIS, true), Some(d2r_render::map_external_units::EXT_STATE_INVIS));
    }
}
