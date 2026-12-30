//! Client bridge adapting live gameplay [`Snapshot`], [`Tables`], and open side-panel state
//! into [`d2r_ui::legacy_panels`], drawing classic `800x600` side panels into [`DrawList`] and
//! translating [`LegacyPanelsHit`] back into existing client [`Action`]s and local UI events.

use std::sync::OnceLock;

use d2_gs::party_roster::{PartyState, RelationKind};
use d2r_ui::assets::Files;
use d2r_ui::character_panel::Attribute;
use d2r_ui::draw::{DrawList, Rect};
use d2r_ui::inventory::{Location, WeaponSet};
use d2r_ui::legacy_assets::{LegacyUiAssets, LegacyUiSpace};
use d2r_ui::legacy_panels::{
    draw_legacy_panels, LegacyCarriedItem, LegacyCharacterFrame, LegacyContainerItem,
    LegacyCubeFrame, LegacyGoldModalFrame, LegacyGridItem, LegacyHoveredItem, LegacyInventoryFrame,
    LegacyInventoryItem, LegacyItemQuality, LegacyLeftPanel, LegacyMercItem, LegacyMercenaryFrame,
    LegacyPanelInput, LegacyPanelKind, LegacyPanelsFrame, LegacyPanelsHit, LegacyPartyFrame,
    LegacyPartyRow, LegacyQuestLogFrame, LegacyQuestSlot, LegacyRightPanel, LegacySkillTreeFrame,
    LegacyStashFrame, LegacyTradeFrame, LegacyVendorFrame, LegacyWaypointRow, LegacyWaypointsFrame,
};
use d2r_ui::quest_log_panel::{LogQuest, QuestFlag, QuestRecord};
use d2r_ui::skill_tree_panel::{SkillHover, SkillTreeTable};
use d2r_ui::ui::Input;
use d2r_ui::waypoints_panel::{self as wp, WaypointMenuMessage, WaypointState};

use crate::npc_menu_view::talk::TEXT_LANGUAGE;
use crate::wire::commands::WireCommand;
use crate::wire::player_trade::TradeButton;

use super::model;
use super::tables::Tables;
use super::{Action, HoverQuality, ItemView, Snapshot, VendorMode};

/// Which classic side panels and local UI tabs are currently active in the window.
#[derive(Clone, Debug, Default)]
pub struct LegacyPanelOpenState {
    pub character_open: bool,
    pub inventory_open: bool,
    pub skill_tree_open: bool,
    pub quest_log_open: bool,
    pub waypoints_open: bool,
    pub stash_open: bool,
    pub cube_open: bool,
    pub vendor_open: bool,
    pub trade_open: bool,
    pub mercenary_open: bool,
    pub party_open: bool,
    pub sheet_tips: super::sheet_tips::SheetTips,

    pub skill_tree_tab: u8,
    pub quest_tab: usize,
    pub selected_quest: Option<u8>,
    pub quest_short_desc: String,
    pub quest_long_desc: String,
    pub quest_speech_available: bool,

    pub waypoint_tab: usize,
    pub stash_tab: usize,
    pub stash_page_label: String,
    pub stash_show_page_nav: bool,
    pub vendor_tab: usize,

    pub gold_modal_open: bool,
    pub gold_modal_title: String,
    pub gold_modal_amount: u32,
    pub gold_modal_max: Option<u32>,
}

/// Local window/presenter UI transitions returned alongside server [`Action`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyUiEvent {
    ClosePanel(LegacyPanelKind),
    OpenDropGoldModal,
    OpenStashDepositModal,
    OpenStashGoldModal,
    OpenTradeGoldModal,
    GoldModalConfirm(u32),
    GoldModalCancel,
    SelectSkillTreeTab(u8),
    SelectQuestTab(usize),
    SelectQuest(u8),
    PlayQuestSpeech,
    SelectWaypointTab(usize),
    SelectStashTab(usize),
    StashPageDelta(i8),
    SelectVendorTab(usize),
    VendorBuyMode,
    VendorSellMode,
    InventoryClick {
        location: Location,
        item_id: Option<u32>,
        secondary: bool,
        shift: bool,
        ctrl: bool,
    },
    StashCellClick {
        column: u8,
        row: u8,
        item_id: Option<u32>,
        secondary: bool,
        shift: bool,
        ctrl: bool,
    },
    CubeCellClick {
        column: u8,
        row: u8,
        item_id: Option<u32>,
        secondary: bool,
    },
    TradeOfferClick {
        column: u8,
        row: u8,
        item_id: Option<u32>,
    },
}

/// Per-frame result returned by [`LegacyPanelsBridge::draw`] for the window event loop.
#[derive(Clone, Debug, Default)]
pub struct LegacyPanelsBridgeOutput {
    /// Confirmed gameplay requests ready to push to the network action queue.
    pub actions: Vec<Action>,
    /// Local UI state transitions for the window's existing presenters.
    pub ui_events: Vec<LegacyUiEvent>,
    /// Swapchain occlusion rectangles covering drawn borders, panels, portrait, and modals.
    pub covered: Vec<Rect>,
    /// Hovered item inside an open classic side panel (for classic item tooltip rendering).
    pub hovered_item: Option<LegacyHoveredItem>,
    /// Hovered skill tree node (for classic skill tooltip rendering).
    pub hovered_skill: Option<SkillHover>,
    /// Raw engine hits preserved for diagnostics and tests.
    pub hits: Vec<LegacyPanelsHit>,
}

/// Cached classic item catalog and waypoint table bridge for rendering classic side panels.
#[derive(Default)]
pub struct LegacyPanelsBridge {
    waypoint_destinations: Option<wp::Destinations>,
    waypoint_names: Option<wp::WaypointNames>,
    waypoint_tables_loaded: bool,
    empty_skill_tree: SkillTreeTable,
}

impl LegacyPanelsBridge {
    /// Creates a new bridge instance.
    pub fn new() -> Self {
        Self::default()
    }

    fn ensure_waypoint_tables(&mut self, files: &dyn Files) {
        if self.waypoint_tables_loaded {
            return;
        }
        self.waypoint_tables_loaded = true;
        self.waypoint_destinations = wp::Destinations::load(|p| files.read(p)).ok();
        self.waypoint_names = wp::WaypointNames::load(|p| files.read(p), wp::DEFAULT_LANGUAGE).ok();
    }

    /// Convenience wrapper accepting raw swapchain [`Input`] plus modifier state.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_from_ui_input(
        &mut self,
        list: &mut DrawList,
        space: &LegacyUiSpace,
        assets: &LegacyUiAssets,
        files: &dyn Files,
        snapshot: &Snapshot,
        tables: &Tables,
        open: &LegacyPanelOpenState,
        ui_input: &Input,
        secondary_clicked: bool,
        shift: bool,
        ctrl: bool,
        blocked: bool,
    ) -> LegacyPanelsBridgeOutput {
        let input = LegacyPanelInput::from_ui_input(
            space,
            ui_input,
            secondary_clicked,
            shift,
            ctrl,
            blocked,
        );
        self.draw(list, space, assets, files, snapshot, tables, open, &input)
    }

    /// Renders all open classic side panels into `list` and maps hits to client [`Action`]s
    /// and [`LegacyUiEvent`]s.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(
        &mut self,
        list: &mut DrawList,
        space: &LegacyUiSpace,
        assets: &LegacyUiAssets,
        files: &dyn Files,
        snapshot: &Snapshot,
        tables: &Tables,
        open: &LegacyPanelOpenState,
        input: &LegacyPanelInput,
    ) -> LegacyPanelsBridgeOutput {
        let any_panel_open = open.character_open
            || open.inventory_open
            || open.skill_tree_open
            || open.quest_log_open
            || open.waypoints_open
            || open.stash_open
            || open.cube_open
            || open.vendor_open
            || open.trade_open
            || open.mercenary_open
            || open.party_open
            || open.gold_modal_open;
        if !any_panel_open && snapshot.hireling.is_none() && snapshot.cursor_item.is_none() {
            return LegacyPanelsBridgeOutput::default();
        }

        let expansion = snapshot.expansion.unwrap_or(true);

        // Pre-resolve only the collections referenced by currently open panels.
        let skill_pair = if open.character_open {
            let left_skill_name = snapshot.hud.left_skill.map(|id| tables.skill_name(id));
            let right_skill_name = snapshot.hud.right_skill.map(|id| tables.skill_name(id));
            (left_skill_name, right_skill_name)
        } else {
            (None, None)
        };

        // Inventory items & classic invfiles (only when Inventory panel is open)
        let inv_views: &[ItemView] = if open.inventory_open {
            snapshot.inventory.as_deref().map_or(&[], |v| v.items.as_slice())
        } else {
            &[]
        };
        let inv_invfiles: Vec<Option<String>> =
            inv_views.iter().map(classic_item_invfile).collect();
        let inv_items: Vec<LegacyInventoryItem<'_>> = inv_views
            .iter()
            .zip(inv_invfiles.iter())
            .map(|(iv, stem)| LegacyInventoryItem {
                item: to_legacy_grid_item(iv, stem.as_deref()),
                location: iv.location,
            })
            .collect();

        // Carried server cursor item
        let carried_invfile = snapshot
            .cursor_item
            .as_ref()
            .and_then(|c| c.art.as_deref().and_then(invfile_from_art_path));
        let carried_item = snapshot.cursor_item.as_ref().map(|c| LegacyCarriedItem {
            id: c.id,
            label: c.label.as_str(),
            size: c.size.unwrap_or([1, 1]),
            invfile: carried_invfile.as_deref(),
            ethereal: c.ethereal,
        });

        // Stash items (only when Stash panel is open)
        let stash_views: &[ItemView] = if open.stash_open {
            snapshot.stash.as_deref().map_or(&[], |s| s.items.as_slice())
        } else {
            &[]
        };
        let stash_invfiles: Vec<Option<String>> =
            stash_views.iter().map(classic_item_invfile).collect();
        let stash_items: Vec<LegacyContainerItem<'_>> =
            to_container_items(stash_views, &stash_invfiles);

        // Cube items (only when Cube panel is open)
        let cube_views: &[ItemView] = if open.cube_open {
            snapshot.cube.as_deref().map_or(&[], |c| c.items.as_slice())
        } else {
            &[]
        };
        let cube_invfiles: Vec<Option<String>> =
            cube_views.iter().map(classic_item_invfile).collect();
        let cube_items: Vec<LegacyContainerItem<'_>> =
            to_container_items(cube_views, &cube_invfiles);

        // Vendor store items filtered to active tab (only when Vendor panel is open)
        let vendor_views: Vec<&ItemView> = if open.vendor_open {
            snapshot
                .vendor
                .as_deref()
                .map(|v| {
                    v.items
                        .iter()
                        .filter(|s| usize::from(s.tab) == open.vendor_tab || v.mode == VendorMode::Gamble)
                        .map(|s| &s.item)
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let vendor_invfiles: Vec<Option<String>> = vendor_views
            .iter()
            .map(|iv| classic_item_invfile(iv))
            .collect();
        let vendor_items: Vec<LegacyContainerItem<'_>> = vendor_views
            .iter()
            .zip(vendor_invfiles.iter())
            .filter_map(|(iv, stem)| {
                let Location::Bag { column, row } = iv.location else {
                    return None;
                };
                Some(LegacyContainerItem {
                    item: to_legacy_grid_item(iv, stem.as_deref()),
                    column,
                    row,
                })
            })
            .collect();

        // Trade items (only when Trade panel is open)
        let trade_view = if open.trade_open {
            snapshot.wire.as_deref().and_then(|w| w.trade.as_ref())
        } else {
            None
        };
        let trade_items_view = if open.trade_open {
            snapshot
                .wire
                .as_deref()
                .and_then(|w| w.trade_items.as_deref())
        } else {
            None
        };
        let their_views: &[ItemView] = trade_items_view.map_or(&[], |t| t.theirs.as_slice());
        let our_views: &[ItemView] = trade_items_view.map_or(&[], |t| t.ours.as_slice());
        let their_invfiles: Vec<Option<String>> =
            their_views.iter().map(classic_item_invfile).collect();
        let our_invfiles: Vec<Option<String>> =
            our_views.iter().map(classic_item_invfile).collect();
        let their_items = to_container_items(their_views, &their_invfiles);
        let our_items = to_container_items(our_views, &our_invfiles);

        // Mercenary equipment (only resolve equipment invfiles when Mercenary panel is open;
        // top-left portrait uses name/icon/level/life/poisoned only).
        let merc_view = snapshot.hireling.as_deref();
        let merc_views: &[ItemView] = if open.mercenary_open {
            merc_view.map_or(&[], |m| m.equipment.as_slice())
        } else {
            &[]
        };
        let merc_invfiles: Vec<Option<String>> =
            merc_views.iter().map(classic_item_invfile).collect();
        let merc_items: Vec<LegacyMercItem<'_>> = merc_views
            .iter()
            .zip(merc_invfiles.iter())
            .filter_map(|(iv, stem)| {
                let Location::Equipment(loc) = iv.location else {
                    return None;
                };
                Some(LegacyMercItem {
                    body_loc: loc,
                    item: to_legacy_grid_item(iv, stem.as_deref()),
                })
            })
            .collect();
        let merc_frame_base = merc_view.map(|m| LegacyMercenaryFrame {
            name: m.name.as_deref().unwrap_or("Mercenary"),
            portrait_icon: m.class_icon.as_deref(),
            level: m.level,
            experience: m.experience,
            next_level_xp: m.level_bounds.map(|[_, next]| next),
            life: m.life,
            life_percent: m.life_percent,
            poisoned: m.poisoned,
            strength: m.strength,
            dexterity: m.dexterity,
            damage: m.damage.first().copied(),
            defense: m.defense,
            resistances: m.resistances,
            equipment: &merc_items,
        });

        // Quest slots for the active act tab (only when Quest Log panel is open)
        let quest_slots = if open.quest_log_open {
            let quest_record = snapshot
                .quests
                .as_deref()
                .and_then(|q| q.record.as_ref())
                .and_then(|r| QuestRecord::from_bytes(&r.bytes));
            build_quest_slots(open.quest_tab, quest_record.as_ref())
        } else {
            Vec::new()
        };

        // Waypoint rows for the active act tab (only when Waypoints panel is open)
        let mut wp_rows_owned: Vec<(u8, u16, String, WaypointState, bool)> = Vec::new();
        if open.waypoints_open {
            self.ensure_waypoint_tables(files);
            if let (Some(wp_view), Some(dests)) = (snapshot.waypoint.as_deref(), &self.waypoint_destinations) {
                let states = wp::states_from_menu(
                    dests,
                    &WaypointMenuMessage {
                        unit_id: wp_view.object,
                        history: wp_view.history,
                    },
                    wp_view.current_level,
                );
                for dest in dests.act(open.waypoint_tab) {
                    let state = states
                        .get(usize::from(dest.waypoint))
                        .copied()
                        .unwrap_or(WaypointState::Locked);
                    let name = self
                        .waypoint_names
                        .as_ref()
                        .and_then(|n| n.name(dest))
                        .unwrap_or(dest.name_key.as_str())
                        .to_owned();
                    wp_rows_owned.push((dest.waypoint, dest.level_id, name, state, false));
                }
            }
        }
        let wp_rows: Vec<LegacyWaypointRow<'_>> = wp_rows_owned
            .iter()
            .map(|(w, lvl, name, state, tz)| LegacyWaypointRow {
                waypoint: *w,
                level_id: *lvl,
                name: name.as_str(),
                state: *state,
                terrorized: *tz,
            })
            .collect();

        // Party rows (only when Party panel is open)
        let party_view = if open.party_open {
            snapshot.party.as_deref()
        } else {
            None
        };
        let party_hardcore = party_view.and_then(|p| p.hardcore).unwrap_or(false);
        let party_rows: Vec<LegacyPartyRow<'_>> = party_view
            .map(|pv| {
                pv.members
                    .iter()
                    .map(|m| {
                        let hostile_any =
                            m.hostile() == Some(true) || m.hostile_to_you() == Some(true);
                        let (invite_label, can_invite) = match m.state {
                            Some(PartyState::CanInvite) => (Some("Invite"), !hostile_any),
                            Some(PartyState::InvitedBy) => (Some("Accept"), !hostile_any),
                            Some(PartyState::Invited) => (Some("Cancel"), !hostile_any),
                            _ => (None, false),
                        };
                        LegacyPartyRow {
                            name: m.name.as_str(),
                            class_name: tables.class_name(m.class).unwrap_or("Hero"),
                            level: Some(u32::from(m.level)),
                            area: m.area.and_then(|id| tables.level_name(id)).unwrap_or(""),
                            is_local: false,
                            in_party: pv.local_party.is_some() && m.party == pv.local_party,
                            invite_label,
                            can_invite_or_accept: can_invite,
                            loot_allowed: m.loot() == Some(true),
                            hardcore: party_hardcore,
                            hostile: m.hostile() == Some(true),
                            squelched: m.squelch() == Some(true),
                        }
                    })
                    .collect()
            })
            .unwrap_or_default();

        // Select active left panel (priority: Cube > Trade > Vendor > Stash > Waypoints > Merc > Party > Quest > Character)
        let stash_tabs: &[&str] = if snapshot.shared_negotiated {
            &["Personal", "Shared I", "Shared II", "Shared III"]
        } else {
            &["Personal"]
        };
        let gold_max_str = if open.stash_open {
            snapshot
                .stash
                .as_deref()
                .and_then(|s| s.max_deposit.or(s.max_withdraw))
                .map(|m| format!("Max Gold: {}", d2r_ui::character_panel::grouped_thousands(m)))
                .unwrap_or_default()
        } else {
            String::new()
        };

        let left = if open.cube_open && snapshot.cube.is_some() {
            let cv = snapshot.cube.as_deref().unwrap();
            Some(LegacyLeftPanel::Cube(LegacyCubeFrame {
                items: &cube_items,
                transmute_ready: cv.transmute_ready,
            }))
        } else if open.trade_open && trade_view.is_some() {
            let tv = trade_view.unwrap();
            Some(LegacyLeftPanel::Trade(LegacyTradeFrame {
                partner_name: tv.partner_name.as_deref().unwrap_or("Partner"),
                local_name: snapshot.hud.character_name.as_str(),
                partner_gold: tv.partner_gold.unwrap_or(0),
                local_gold: tv.gold_amount.unwrap_or(0),
                partner_accepted: tv.partner_accepted,
                local_accepted: tv.local_accepted,
                accept_locked: tv.item_desc_pending,
                their_items: &their_items,
                our_items: &our_items,
            }))
        } else if open.vendor_open && snapshot.vendor.is_some() {
            let vv = snapshot.vendor.as_deref().unwrap();
            Some(LegacyLeftPanel::Vendor(LegacyVendorFrame {
                mode: vv.mode,
                active_tab: open.vendor_tab.min(3),
                available_tabs: vv.available.unwrap_or([true; 4]),
                tab_labels: ["Armor", "Weapons", "Weapons", "Misc"],
                gold_bank: vv.gold_bank,
                items: &vendor_items,
                refresh_enabled: vv.notice.is_none() && snapshot.cursor_item.is_none(),
            }))
        } else if open.stash_open && snapshot.stash.is_some() {
            let sv = snapshot.stash.as_deref().unwrap();
            Some(LegacyLeftPanel::Stash(LegacyStashFrame {
                expansion,
                grid_size: sv.size,
                tab_labels: stash_tabs,
                active_tab: open.stash_tab,
                show_page_nav: open.stash_show_page_nav,
                page_label: open.stash_page_label.as_str(),
                gold_bank: sv.gold_bank,
                gold_max_label: gold_max_str.as_str(),
                items: &stash_items,
            }))
        } else if open.waypoints_open && snapshot.waypoint.is_some() {
            Some(LegacyLeftPanel::Waypoints(LegacyWaypointsFrame {
                expansion,
                active_tab: open.waypoint_tab,
                title: "Waypoints",
                rows: &wp_rows,
            }))
        } else if open.mercenary_open && merc_frame_base.is_some() {
            Some(LegacyLeftPanel::Mercenary(merc_frame_base.clone().unwrap()))
        } else if open.party_open {
            Some(LegacyLeftPanel::Party(LegacyPartyFrame {
                local_name: snapshot.hud.character_name.as_str(),
                in_party: party_view.and_then(|p| p.local_party).is_some(),
                rows: &party_rows,
            }))
        } else if open.quest_log_open {
            Some(LegacyLeftPanel::QuestLog(LegacyQuestLogFrame {
                expansion,
                active_tab: open.quest_tab,
                selected_quest: open.selected_quest,
                quests: &quest_slots,
                short_description: open.quest_short_desc.as_str(),
                long_description: open.quest_long_desc.as_str(),
                speech_available: open.quest_speech_available,
            }))
        } else if open.character_open {
            let mut sheet = model::character_sheet(snapshot, tables, &skill_pair);
            sheet.tooltips = open.sheet_tips.view();
            let can_spend =
                Attribute::ALL.map(|a| snapshot.stat_point_offers[usize::from(a.stat_id())].is_some());
            Some(LegacyLeftPanel::Character(LegacyCharacterFrame {
                sheet,
                can_spend,
            }))
        } else {
            None
        };

        // Select active right panel (Inventory vs Skill Tree)
        let right = if open.inventory_open {
            let bag_size = snapshot
                .inventory
                .as_deref()
                .map_or(model::DEFAULT_BAG, |v| v.size);
            Some(LegacyRightPanel::Inventory(LegacyInventoryFrame {
                expansion,
                bag_size,
                items: &inv_items,
                gold: snapshot.gold,
                weapon_set: snapshot.weapon_set,
                carried: carried_item.clone(),
            }))
        } else if open.skill_tree_open {
            if let Some(st) = model::skill_tree_state(snapshot, tables) {
                let table = tables.skill_tree().unwrap_or(&self.empty_skill_tree);
                let labels = class_tree_tab_labels(snapshot.hud.class.unwrap_or(3));
                Some(LegacyRightPanel::SkillTree(LegacySkillTreeFrame {
                    active_tab: open.skill_tree_tab.min(2),
                    tab_labels: labels,
                    table,
                    state: st,
                }))
            } else {
                None
            }
        } else {
            None
        };

        // Optional Drop / Stash / Trade Gold modal
        let amount_text = if open.gold_modal_open {
            open.gold_modal_amount.to_string()
        } else {
            String::new()
        };
        let gold_modal = open.gold_modal_open.then(|| LegacyGoldModalFrame {
            title: if open.gold_modal_title.is_empty() {
                "Drop Gold"
            } else {
                open.gold_modal_title.as_str()
            },
            amount_text: amount_text.as_str(),
            confirm_enabled: open.gold_modal_amount > 0
                && open
                    .gold_modal_max
                    .is_none_or(|max| open.gold_modal_amount <= max),
        });

        let panels_frame = LegacyPanelsFrame {
            left,
            right,
            hireling_portrait: merc_frame_base,
            gold_modal,
            carried: carried_item,
        };

        let engine_out = draw_legacy_panels(list, space, assets, files, &panels_frame, input);

        // Translate hits back to client Actions + LegacyUiEvents
        let mut actions = Vec::new();
        let mut ui_events = Vec::new();
        for &hit in &engine_out.hits {
            translate_hit(hit, snapshot, open, &mut actions, &mut ui_events);
        }

        LegacyPanelsBridgeOutput {
            actions,
            ui_events,
            covered: engine_out.covered,
            hovered_item: engine_out.hovered_item,
            hovered_skill: engine_out.hovered_skill,
            hits: engine_out.hits,
        }
    }
}

fn translate_hit(
    hit: LegacyPanelsHit,
    snapshot: &Snapshot,
    open: &LegacyPanelOpenState,
    actions: &mut Vec<Action>,
    ui_events: &mut Vec<LegacyUiEvent>,
) {
    match hit {
        LegacyPanelsHit::Close(kind) => {
            ui_events.push(LegacyUiEvent::ClosePanel(kind));
            match kind {
                LegacyPanelKind::Stash => {
                    if let Some(s) = snapshot.stash.as_deref() {
                        actions.push(Action::CloseStash { opened: s.opened });
                    }
                }
                LegacyPanelKind::Cube => {
                    if let Some(c) = snapshot.cube.as_deref() {
                        actions.push(Action::CloseCube { opened: c.opened });
                    }
                }
                LegacyPanelKind::Vendor => {
                    if let Some(v) = snapshot.vendor.as_deref() {
                        actions.push(Action::CloseVendor {
                            npc: v.npc,
                            opened: v.opened,
                        });
                    }
                }
                LegacyPanelKind::Waypoints => {
                    if let Some(w) = snapshot.waypoint.as_deref() {
                        actions.push(Action::WaypointClose {
                            object: w.object,
                            opened: w.opened,
                        });
                    }
                }
                LegacyPanelKind::Trade => {
                    actions.push(Action::Wire(WireCommand::Trade(TradeButton::Close)));
                }
                _ => {}
            }
        }
        LegacyPanelsHit::StatSpend { attr, shift, ctrl } => {
            let slot = usize::from(attr.stat_id());
            if let Some(offer) = snapshot.stat_point_offers.get(slot).copied().flatten() {
                if ctrl {
                    actions.push(Action::SpendAllStatPoints { offer });
                } else if shift {
                    actions.push(Action::SpendStatPoints { offer, count: 5 });
                } else {
                    actions.push(Action::SpendStatPoint(offer));
                }
            }
        }
        LegacyPanelsHit::InventoryCell {
            column,
            row,
            item_id,
            secondary,
            shift,
            ctrl,
        } => {
            let loc = Location::Bag { column, row };
            if secondary {
                if let Some(id) = item_id {
                    let usable = snapshot
                        .inventory
                        .as_deref()
                        .and_then(|inv| inv.items.iter().find(|i| i.id == id))
                        .is_some_and(|i| i.usable);
                    if usable && snapshot.cursor_item.is_none() {
                        actions.push(Action::UseItem(id));
                        return;
                    }
                }
            } else if shift && snapshot.cursor_item.is_none() {
                if let Some(id) = item_id {
                    actions.push(Action::StoredToBelt(id));
                    return;
                }
            } else if let Some(cursor) = snapshot.cursor_item.as_ref() {
                actions.push(Action::PlaceCursorItem {
                    item_id: cursor.id,
                    to: loc,
                });
                return;
            }
            ui_events.push(LegacyUiEvent::InventoryClick {
                location: loc,
                item_id,
                secondary,
                shift,
                ctrl,
            });
        }
        LegacyPanelsHit::EquipmentSlot {
            body_loc,
            item_id,
            secondary,
        } => {
            let loc = Location::Equipment(body_loc);
            if !secondary {
                if let Some(cursor) = snapshot.cursor_item.as_ref() {
                    actions.push(Action::PlaceCursorItem {
                        item_id: cursor.id,
                        to: loc,
                    });
                    return;
                }
                if let Some(id) = item_id {
                    actions.push(Action::PickEquipmentItem {
                        item_id: id,
                        body_loc,
                    });
                    return;
                }
            }
            ui_events.push(LegacyUiEvent::InventoryClick {
                location: loc,
                item_id,
                secondary,
                shift: false,
                ctrl: false,
            });
        }
        LegacyPanelsHit::WeaponSwap => {
            let next = match snapshot.weapon_set {
                Some(WeaponSet::Two) => WeaponSet::One,
                _ => WeaponSet::Two,
            };
            actions.push(Action::SelectWeaponSet(next));
        }
        LegacyPanelsHit::DropGold => {
            if open.trade_open {
                ui_events.push(LegacyUiEvent::OpenTradeGoldModal);
            } else if open.stash_open {
                ui_events.push(LegacyUiEvent::OpenStashDepositModal);
            } else {
                ui_events.push(LegacyUiEvent::OpenDropGoldModal);
            }
        }
        LegacyPanelsHit::SkillTreeTab(tab) => {
            ui_events.push(LegacyUiEvent::SelectSkillTreeTab(tab));
        }
        LegacyPanelsHit::SkillTreeNode { skill_id } => {
            actions.push(Action::AddSkillPoint(skill_id));
        }
        LegacyPanelsHit::QuestTab(tab) => {
            ui_events.push(LegacyUiEvent::SelectQuestTab(tab));
        }
        LegacyPanelsHit::QuestSelect(idx) => {
            ui_events.push(LegacyUiEvent::SelectQuest(idx));
        }
        LegacyPanelsHit::QuestSpeech => {
            ui_events.push(LegacyUiEvent::PlayQuestSpeech);
        }
        LegacyPanelsHit::WaypointTab(tab) => {
            ui_events.push(LegacyUiEvent::SelectWaypointTab(tab));
        }
        LegacyPanelsHit::WaypointSelect { level_id, .. } => {
            if let Some(w) = snapshot.waypoint.as_deref() {
                actions.push(w.travel_action(level_id));
            }
        }
        LegacyPanelsHit::StashTab(tab) => {
            ui_events.push(LegacyUiEvent::SelectStashTab(tab));
        }
        LegacyPanelsHit::StashPagePrev => {
            ui_events.push(LegacyUiEvent::StashPageDelta(-1));
        }
        LegacyPanelsHit::StashPageNext => {
            ui_events.push(LegacyUiEvent::StashPageDelta(1));
        }
        LegacyPanelsHit::StashCell {
            column,
            row,
            item_id,
            secondary,
            shift,
            ctrl,
        } => {
            if let (Some(stash), Some(cursor)) =
                (snapshot.stash.as_deref(), snapshot.cursor_item.as_ref())
            {
                actions.push(Action::PlaceCursorInStash {
                    opened: stash.opened,
                    item_id: cursor.id,
                    column,
                    row,
                });
            } else {
                ui_events.push(LegacyUiEvent::StashCellClick {
                    column,
                    row,
                    item_id,
                    secondary,
                    shift,
                    ctrl,
                });
            }
        }
        LegacyPanelsHit::StashGoldWithdraw => {
            ui_events.push(LegacyUiEvent::OpenStashGoldModal);
        }
        LegacyPanelsHit::CubeCell {
            column,
            row,
            item_id,
            secondary,
        } => {
            if let Some(cursor) = snapshot.cursor_item.as_ref() {
                actions.push(Action::PlaceCursorInCube {
                    item_id: cursor.id,
                    column,
                    row,
                });
            } else {
                ui_events.push(LegacyUiEvent::CubeCellClick {
                    column,
                    row,
                    item_id,
                    secondary,
                });
            }
        }
        LegacyPanelsHit::CubeTransmute => {
            actions.push(Action::CubeTransmute);
        }
        LegacyPanelsHit::VendorTab(tab) => {
            ui_events.push(LegacyUiEvent::SelectVendorTab(tab));
        }
        LegacyPanelsHit::VendorCell {
            tab,
            item_id,
            secondary,
            shift,
            ..
        } => {
            if let Some(v) = snapshot.vendor.as_deref() {
                if let Some(cursor) = snapshot.cursor_item.as_ref() {
                    if let Some(offer) = v.trade_offer.as_ref() {
                        if let Some((_, spawn)) = offer.cursor.filter(|(id, _)| *id == cursor.id) {
                            actions.push(Action::VendorSellCursor {
                                actor: offer.actor,
                                opened: v.opened,
                                item_id: cursor.id,
                                spawn,
                            });
                        }
                    }
                } else if secondary {
                    if let Some(id) = item_id {
                        actions.push(Action::VendorBuy {
                            npc: v.npc,
                            opened: v.opened,
                            item_id: id,
                            tab,
                            shift,
                            shown: None,
                            asked: false,
                        });
                    }
                }
            }
        }
        LegacyPanelsHit::VendorBuyMode => {
            ui_events.push(LegacyUiEvent::VendorBuyMode);
        }
        LegacyPanelsHit::VendorSellMode => {
            ui_events.push(LegacyUiEvent::VendorSellMode);
        }
        LegacyPanelsHit::VendorRepair => {
            if let Some(v) = snapshot.vendor.as_deref() {
                actions.push(Action::VendorRepair { npc: v.npc });
            }
        }
        LegacyPanelsHit::VendorRepairAll => {
            if let Some(v) = snapshot.vendor.as_deref() {
                if let Some(offer) = v.trade_offer.as_ref() {
                    actions.push(Action::VendorRepairAll {
                        actor: offer.actor,
                        opened: v.opened,
                    });
                }
            }
        }
        LegacyPanelsHit::VendorRefresh => {
            if let Some(v) = snapshot.vendor.as_deref() {
                actions.push(Action::VendorRefresh { npc: v.npc });
            }
        }
        LegacyPanelsHit::TradeOfferCell {
            column,
            row,
            item_id,
        } => {
            ui_events.push(LegacyUiEvent::TradeOfferClick {
                column,
                row,
                item_id,
            });
        }
        LegacyPanelsHit::TradeAccept => {
            if let Some(tv) = snapshot.wire.as_deref().and_then(|w| w.trade.as_ref()) {
                if !tv.item_desc_pending {
                    let btn = match tv.window_state {
                        3 | 5 => Some(TradeButton::Accept),
                        7 if tv.local_accepted => Some(TradeButton::Unaccept),
                        _ => None,
                    };
                    if let Some(b) = btn {
                        actions.push(Action::Wire(WireCommand::Trade(b)));
                    }
                }
            }
        }
        LegacyPanelsHit::TradeGoldClick => {
            ui_events.push(LegacyUiEvent::OpenTradeGoldModal);
        }
        LegacyPanelsHit::MercEquipmentSlot { body_loc, item_id } => {
            actions.push(Action::Wire(WireCommand::MercSlot { body_loc, item_id }));
        }
        LegacyPanelsHit::PartyLeave => {
            actions.push(Action::PartyLeave);
        }
        LegacyPanelsHit::PartyInvite { member } => {
            if let Some(m) = snapshot.party.as_deref().and_then(|p| p.members.get(member)) {
                if m.hostile() != Some(true) && m.hostile_to_you() != Some(true) {
                    match m.state {
                        Some(PartyState::CanInvite) => {
                            actions.push(Action::PartyInvite { player: m.player });
                        }
                        Some(PartyState::InvitedBy) => {
                            actions.push(Action::PartyAccept { player: m.player });
                        }
                        Some(PartyState::Invited) => {
                            actions.push(Action::PartyCancel { player: m.player });
                        }
                        _ => {}
                    }
                }
            }
        }
        LegacyPanelsHit::PartyLoot { member } => {
            if let Some(pv) = snapshot.party.as_deref() {
                if pv.hardcore == Some(true) {
                    if let Some(m) = pv.members.get(member) {
                        if let Some(cur) = m.loot() {
                            actions.push(Action::PartyLoot {
                                player: m.player,
                                allow: !cur,
                            });
                        }
                    }
                }
            }
        }
        LegacyPanelsHit::PartyHostile { member } => {
            if let Some(m) = snapshot.party.as_deref().and_then(|p| p.members.get(member)) {
                if let Some(cur) = m.hostile() {
                    actions.push(Action::Wire(WireCommand::Relation {
                        kind: RelationKind::Hostile,
                        player: m.player,
                        on: !cur,
                    }));
                }
            }
        }
        LegacyPanelsHit::PartySquelch { member } => {
            if let Some(m) = snapshot.party.as_deref().and_then(|p| p.members.get(member)) {
                if let Some(cur) = m.squelch() {
                    actions.push(Action::Wire(WireCommand::Relation {
                        kind: RelationKind::Squelch,
                        player: m.player,
                        on: !cur,
                    }));
                }
            }
        }
        LegacyPanelsHit::GoldModalConfirm => {
            ui_events.push(LegacyUiEvent::GoldModalConfirm(open.gold_modal_amount));
        }
        LegacyPanelsHit::GoldModalCancel => {
            ui_events.push(LegacyUiEvent::GoldModalCancel);
        }
        LegacyPanelsHit::GoldModalSpinUp | LegacyPanelsHit::GoldModalSpinDown => {}
    }
}

fn to_container_items<'a>(
    views: &'a [ItemView],
    invfiles: &'a [Option<String>],
) -> Vec<LegacyContainerItem<'a>> {
    views
        .iter()
        .zip(invfiles.iter())
        .filter_map(|(iv, stem)| {
            let Location::Bag { column, row } = iv.location else {
                return None;
            };
            Some(LegacyContainerItem {
                item: to_legacy_grid_item(iv, stem.as_deref()),
                column,
                row,
            })
        })
        .collect()
}

fn to_legacy_grid_item<'a>(iv: &'a ItemView, invfile: Option<&'a str>) -> LegacyGridItem<'a> {
    let quality = match iv.hover.quality {
        Some(HoverQuality::Magic) => LegacyItemQuality::Magic,
        Some(HoverQuality::Rare) => LegacyItemQuality::Rare,
        Some(HoverQuality::Unique) => LegacyItemQuality::Unique,
        Some(HoverQuality::Set) => LegacyItemQuality::Set,
        Some(HoverQuality::Crafted) => LegacyItemQuality::Crafted,
        _ => LegacyItemQuality::Normal,
    };
    let quantity = match iv.hover.quantity {
        super::HoverField::Value(c) if c.current > 0 => u32::try_from(c.current).ok(),
        _ => None,
    };
    LegacyGridItem {
        id: iv.id,
        label: iv.label.as_str(),
        size: iv.size,
        invfile,
        quality,
        ethereal: iv.hover.ethereal == Some(true),
        unusable: iv.hover.broken == Some(true),
        socketed: iv.hover.socketed == Some(true),
        quantity,
    }
}

/// The Legacy 2D panels' DC6 stem of an item.
pub fn classic_item_invfile(iv: &ItemView) -> Option<String> {
    if let Some(code) = iv.hover.base_code.as_deref() {
        if let Some(path) = catalog_classic_invfile(code) {
            return Some(path);
        }
    }
    iv.art.as_deref().and_then(invfile_from_art_path)
}

fn catalog_classic_invfile(code: &str) -> Option<String> {
    static CATALOG: OnceLock<Option<d2r_assets::item_catalog::ItemCatalog>> = OnceLock::new();
    let catalog = CATALOG
        .get_or_init(|| d2r_assets::item_catalog::ItemCatalog::from_active(TEXT_LANGUAGE))
        .as_ref()?;
    let entry = catalog.resolve(&d2r_assets::item_catalog::ItemCode::new(code)?)?;
    entry.base_icon.classic.path().map(str::to_owned)
}

fn invfile_from_art_path(art: &str) -> Option<String> {
    let norm = art.trim().replace('\\', "/");
    let fname = norm.rsplit('/').next()?;
    let stem = fname
        .trim_end_matches(".sprite")
        .trim_end_matches(".dc6")
        .trim();
    (!stem.is_empty()).then(|| stem.to_ascii_lowercase())
}

fn build_quest_slots(active_tab: usize, record: Option<&QuestRecord>) -> Vec<LegacyQuestSlot<'static>> {
    // Canonical quest slots per act: Act 1..3 & 5 have 6 quests; Act 4 has 3 quests.
    let (first_log, count, act): (u8, u8, u8) = match active_tab {
        0 => (0, 6, 1),
        1 => (6, 6, 2),
        2 => (12, 6, 3),
        3 => (18, 3, 4),
        4 => (21, 6, 5),
        _ => return Vec::new(),
    };
    let mut out = Vec::with_capacity(usize::from(count));
    for slot in 0..count {
        let log_index = first_log + slot;
        let completed = LogQuest::from_log_index(log_index)
            .and_then(|q| record?.flag(q.record, QuestFlag::RewardGranted))
            .unwrap_or(false);
        out.push(LegacyQuestSlot {
            log_index,
            act,
            icon_number: slot + 1,
            slot,
            title: "",
            frame: if completed { 24 } else { 0 },
            completed,
        });
    }
    out
}

fn class_tree_tab_labels(class_id: u8) -> [&'static str; 3] {
    match class_id {
        0 => ["Javelin &\nSpear", "Passive &\nMagic", "Bow &\nCrossbow"],
        1 => ["Cold\nSpells", "Lightning\nSpells", "Fire\nSpells"],
        2 => ["Summoning\nSpells", "Poison &\nBone", "Curses"],
        3 => ["Defensive\nAuras", "Offensive\nAuras", "Combat\nSkills"],
        4 => ["Warcries", "Combat\nMasteries", "Combat\nSkills"],
        5 => ["Elemental", "Shape\nShifting", "Summoning"],
        6 => ["Martial\nArts", "Shadow\nDisciplines", "Traps"],
        7 => ["Chaos", "Eldritch", "Demon"],
        _ => ["Tree 1", "Tree 2", "Tree 3"],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct PanicOnReadFiles(Cell<usize>);
    impl Files for PanicOnReadFiles {
        fn read(&self, rel: &str) -> Result<Vec<u8>, String> {
            self.0.set(self.0.get() + 1);
            Err(format!("unexpected read {rel}"))
        }
    }

    #[test]
    fn closed_panels_fast_path_emits_zero_quads_and_reads_zero_files() {
        let mut bridge = LegacyPanelsBridge::new();
        let mut list = DrawList::new();
        let space = LegacyUiSpace::from_sizes(
            (800, 600),
            (1920, 1080),
            d2r_ui::legacy_assets::LegacyAspectMode::Pillarbox4x3,
        );
        let assets = LegacyUiAssets::new();
        let files = PanicOnReadFiles(Cell::new(0));
        let snapshot = Snapshot::default();
        let tables = Tables::default();
        let open = LegacyPanelOpenState::default();
        let input = LegacyPanelInput::default();

        let out = bridge.draw(&mut list, &space, &assets, &files, &snapshot, &tables, &open, &input);
        assert!(list.quads.is_empty());
        assert!(out.covered.is_empty());
        assert!(out.actions.is_empty());
        assert!(out.hits.is_empty());
        assert_eq!(files.0.get(), 0);
    }
}
