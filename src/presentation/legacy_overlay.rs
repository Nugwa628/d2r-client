//! Client bridge adapting live `d2r-client` Pause/Options menus, NPC dialogs &
//! scrolling speech, Monster target hover, Item/Skill/Ground tooltips, You Died
//! and Gold modals, and the top-left Message Log into [`d2r_ui::legacy_overlay`],
//! plus [`LegacyUiCoordinator`] uniting [`LegacyHudBridge`], [`LegacyPanelsBridge`],
//! and [`LegacyOverlayBridge`] for one-call orchestration from `window.rs`.

use std::time::Instant;

use d2_gs::npc_menu::talk::TalkRow;
use d2_gs::npc_menu::MenuEntry;
use d2r_ui::belt_panel::BeltState;
use d2r_ui::draw::Rect;
use d2r_ui::ground_labels::GroundLabel;
use d2r_ui::hud::{DurabilityBand, DurabilityPart};
use d2r_ui::item_tooltip::Line;
use d2r_ui::legacy_assets::{ClassicFontId, ClassicTextColor, LegacyUiRect, LegacyUiSpace};
use d2r_ui::legacy_overlay::{
    draw_legacy_overlay, tint_to_classic_color, LegacyDropGoldFrame, LegacyGroundLabelInput,
    LegacyMenuOverlay, LegacyMessageLine, LegacyMessageLogFrame, LegacyMonsterBarFrame,
    LegacyNpcDialogFrame, LegacyNpcDialogRow, LegacyNpcSpeechFrame, LegacyOptionControl,
    LegacyOptionRow, LegacyOptionsFrame, LegacyOverlayFrame, LegacyOverlayHit, LegacyOverlayInput,
    LegacyPauseAction, LegacyPauseMenuFrame, LegacyPauseMenuItem, LegacyTooltipFrame,
    LegacyTooltipLine, LegacyTooltipPlacement, LegacyTooltipRarity, LegacyYouDiedFrame,
    STANDARD_PAUSE_ITEMS,
};
use d2r_ui::legacy_panels::LegacyHoveredItem;
use d2r_ui::options::store::{self as opt_store, display as disp_opts};
use d2r_ui::overlay::Screen;
use d2r_ui::playtest_hud::{Choice, HudEvents, LowerHud, PickResult, Side, SkillSelect};
use d2r_ui::skill_tree_panel::SkillHover;
use d2r_ui::ui::Ui;
use serde_json::Value;

use crate::ground_pick::GroundKey;
use crate::npc_menu_view::NpcMenuView;
use crate::ui::cursor::HandCursor;
use crate::wire::chat_view::MessageLine;

use super::belt_input::BeltIntent;
use super::legacy_hud::{self, LegacyHudBridge, LegacyHudFrameContext};
use super::legacy_panels::{LegacyPanelOpenState, LegacyPanelsBridge, LegacyUiEvent};
use super::model;
use super::skill_desc::TipKind;
use super::tables::Tables;
use super::{Action, HoverQuality, ItemView, Snapshot, TargetView};

/// Classic Options overlay row IDs wired directly to `d2r_options::Store`.
const OPT_SOUND_VOL: u32 = 1;
const OPT_MUSIC_VOL: u32 = 2;
const OPT_LEGACY_ACTIVE: u32 = 3;
const OPT_LEGACY_RES: u32 = 4;
const OPT_LEGACY_SHADOWS: u32 = 5;
const OPT_LEGACY_GAMMA: u32 = 6;
const OPT_LEGACY_CONTRAST: u32 = 7;

/// Classic NPC speech upward auto-scroll speed (classic pixels per second).
const LEGACY_SPEECH_SCROLL_PX_PER_SEC: f32 = 26.0;

/// Semantic NPC dialog row binding passed by the host presenter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyNpcDialogAction {
    Entry(MenuEntry),
    Respec,
    Talk(TalkRow),
    Cancel,
}

/// One resolved NPC dialog row ready for [`LegacyOverlayBridge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LegacyNpcDialogItem {
    pub label: String,
    pub enabled: bool,
    pub action: LegacyNpcDialogAction,
}

/// Borrowed NPC dialog menu payload from `NpcMenuPresenter` / `Snapshot::npc_menu`.
#[derive(Clone, Debug)]
pub struct LegacyNpcDialogInput<'a> {
    pub view: &'a NpcMenuView,
    pub title: Option<&'a str>,
    pub rows: &'a [LegacyNpcDialogItem],
    /// Optional NPC name anchor in output swapchain pixels (`npc_name_anchor`).
    pub anchor_screen: Option<[f32; 2]>,
}

/// Borrowed NPC scrolling speech payload (Talk line or quest speech).
#[derive(Clone, Copy, Debug)]
pub struct LegacyNpcSpeechInput<'a> {
    /// Stable line key `(opened, serial)` used to reset scroll position on new lines.
    pub key: (u32, u32),
    pub speaker: Option<&'a str>,
    pub text: &'a str,
}

/// Translated NPC dialog / speech interaction returned to `window.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyNpcHit {
    Row {
        index: usize,
        action: LegacyNpcDialogAction,
    },
    SpeechDismiss,
    SpeechFinished,
}

/// Navigation action returned from the Classic Options overlay footer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LegacyOptionsNav {
    PreviousMenu,
    ReturnToGame,
}

/// Maps a 1.14d message-log color index (`0..=12`) to a classic [`ClassicTextColor`].
#[inline]
pub const fn message_color_to_classic(color: u8) -> ClassicTextColor {
    match color {
        1 => ClassicTextColor::Red,
        2 => ClassicTextColor::Green,
        3 => ClassicTextColor::Blue,
        4 => ClassicTextColor::Gold,
        5 => ClassicTextColor::Grey,
        6 => ClassicTextColor::Black,
        7 => ClassicTextColor::Tan,
        8 => ClassicTextColor::Orange,
        9 => ClassicTextColor::Yellow,
        10 => ClassicTextColor::DarkGreen,
        11 => ClassicTextColor::Purple,
        _ => ClassicTextColor::White,
    }
}

/// Maps client [`HoverQuality`] + ethereal/socketed flags to [`LegacyTooltipRarity`].
#[inline]
pub const fn hover_quality_to_rarity(
    quality: Option<HoverQuality>,
    ethereal: bool,
    socketed: bool,
) -> LegacyTooltipRarity {
    match quality {
        Some(HoverQuality::Magic) => LegacyTooltipRarity::Magic,
        Some(HoverQuality::Rare) => LegacyTooltipRarity::Rare,
        Some(HoverQuality::Set) => LegacyTooltipRarity::Set,
        Some(HoverQuality::Unique) => LegacyTooltipRarity::Unique,
        Some(HoverQuality::Crafted) => LegacyTooltipRarity::Crafted,
        _ if ethereal || socketed => LegacyTooltipRarity::EtherealOrSocketed,
        _ => LegacyTooltipRarity::Normal,
    }
}

/// Packs a [`GroundKey`] `(id, spawn)` losslessly into a `u64` tag for engine hit-testing.
#[inline]
pub const fn pack_ground_key(key: GroundKey) -> u64 {
    ((key.id as u64) << 32) | (key.spawn as u64)
}

/// Unpacks a `u64` ground label hit tag back into a [`GroundKey`].
#[inline]
pub const fn unpack_ground_key(packed: u64) -> GroundKey {
    GroundKey {
        id: (packed >> 32) as u32,
        spawn: (packed & 0xFFFF_FFFF) as u32,
    }
}

/// Converts pre-built HD `item_tooltip::Line` slices into classic [`LegacyTooltipLine`]s.
pub fn tooltip_lines_from_hd(lines: &[Line<'_>]) -> Vec<LegacyTooltipLine> {
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let color = tint_to_classic_color(line.tint);
        for part in line.text.split('\n').rev() {
            out.push(LegacyTooltipLine::new(part, color));
        }
    }
    out
}

/// Builds concise classic tooltip lines directly from an [`ItemView`] when no pre-built HD
/// tooltip line list was supplied.
pub fn item_view_to_tooltip_lines(item: &ItemView) -> Vec<LegacyTooltipLine> {
    let rarity = if item.hover.rune == Some(true) {
        LegacyTooltipRarity::Rune
    } else if item.hover.runeword == Some(true) {
        LegacyTooltipRarity::Unique
    } else {
        hover_quality_to_rarity(
            item.hover.quality,
            item.hover.ethereal == Some(true),
            item.hover.socketed == Some(true),
        )
    };
    let title_color = if item.hover.broken == Some(true) {
        ClassicTextColor::Red
    } else {
        rarity.color()
    };
    let mut lines = vec![LegacyTooltipLine::new(item.label.as_str(), title_color)];
    if let Some(base) = item
        .hover
        .base_name
        .as_deref()
        .filter(|b| !b.is_empty() && *b != item.label)
    {
        lines.push(LegacyTooltipLine::new(base, rarity.color()));
    }
    if item.hover.identified == Some(false) {
        lines.push(LegacyTooltipLine::new("Unidentified", ClassicTextColor::Red));
    }
    let socket_count = match item.hover.sockets {
        super::HoverField::Value(s) if s.total > 0 => Some(s.total),
        _ => None,
    };
    if item.hover.ethereal == Some(true) && item.hover.socketed == Some(true) {
        let label = match socket_count {
            Some(n) => format!("Ethereal (Cannot be Repaired), Socketed ({n})"),
            None => "Ethereal (Cannot be Repaired), Socketed".to_owned(),
        };
        lines.push(LegacyTooltipLine::new(label, ClassicTextColor::Blue));
    } else if item.hover.ethereal == Some(true) {
        lines.push(LegacyTooltipLine::new(
            "Ethereal (Cannot be Repaired)",
            ClassicTextColor::Blue,
        ));
    } else if item.hover.socketed == Some(true) {
        let label = match socket_count {
            Some(n) => format!("Socketed ({n})"),
            None => "Socketed".to_owned(),
        };
        lines.push(LegacyTooltipLine::new(label, ClassicTextColor::Blue));
    }
    lines
}

/// Converts screen-space [`GroundLabel<GroundKey>`] items into classic [`LegacyGroundLabelInput`]s.
pub fn ground_labels_to_legacy<'a>(
    space: &LegacyUiSpace,
    labels: &'a [GroundLabel<GroundKey>],
) -> Vec<LegacyGroundLabelInput<'a>> {
    labels
        .iter()
        .map(|lbl| {
            let anchor_screen = [lbl.bounds.x + lbl.bounds.w * 0.5, lbl.bounds.y];
            let anchor_legacy = space.point_to_legacy_clamped(anchor_screen);
            LegacyGroundLabelInput {
                key: pack_ground_key(lbl.key),
                text: lbl.text.as_str(),
                color: tint_to_classic_color(lbl.tint),
                anchor_legacy,
            }
        })
        .collect()
}

/// Converts a swapchain rectangle into a classic [`LegacyUiRect`] through `space`.
#[inline]
pub fn screen_rect_to_legacy(space: &LegacyUiSpace, rect: Rect) -> LegacyUiRect {
    let p0 = space.point_to_legacy_clamped([rect.x, rect.y]);
    let p1 = space.point_to_legacy_clamped([rect.right(), rect.bottom()]);
    LegacyUiRect::new(p0[0], p0[1], (p1[0] - p0[0]).max(1.0), (p1[1] - p0[1]).max(1.0))
}

/// Transient classic overlay state owned by the window (Pause/Options keyboard focus
/// and NPC scrolling speech offset).
pub struct LegacyOverlayBridge {
    /// Focused row in the Classic Pause Menu (`2` = Return to Game).
    pub pause_focus: usize,
    /// Focused row in the Classic Options Overlay.
    pub options_focus: usize,
    /// Upward pixel offset for the active NPC scrolling speech box.
    pub npc_speech_scroll_px: f32,
    npc_speech_key: Option<(u32, u32)>,
}

impl Default for LegacyOverlayBridge {
    fn default() -> Self {
        Self {
            pause_focus: 2,
            options_focus: 0,
            npc_speech_scroll_px: 0.0,
            npc_speech_key: None,
        }
    }
}

/// Borrowed frame inputs for [`LegacyOverlayBridge::draw`].
pub struct LegacyOverlayBridgeContext<'a> {
    pub space: LegacyUiSpace,
    pub snapshot: &'a Snapshot,
    pub screen: Screen,
    pub options_store: Option<&'a opt_store::Shared>,
    pub pause_items: Option<&'a [LegacyPauseMenuItem<'a>]>,
    pub hovered_monster: Option<&'a TargetView>,
    pub monster_immunities_line: Option<&'a str>,
    pub npc_dialog: Option<&'a LegacyNpcDialogInput<'a>>,
    pub npc_speech: Option<LegacyNpcSpeechInput<'a>>,
    pub ground_labels: &'a [GroundLabel<GroundKey>],
    pub tooltip_lines: &'a [LegacyTooltipLine],
    pub tooltip_anchor_legacy: Option<LegacyUiRect>,
    pub tooltip_placement: LegacyTooltipPlacement,
    pub message_log_expanded: bool,
    pub top_right_info: &'a [&'a str],
    pub you_died: Option<LegacyYouDiedFrame<'a>>,
    pub drop_gold: Option<LegacyDropGoldFrame<'a>>,
    pub key_up: bool,
    pub key_down: bool,
    pub key_enter: bool,
    pub key_escape: bool,
    pub time_sec: f64,
    pub pointer_blocked: bool,
}

/// Translated per-frame overlay outputs returned by [`LegacyOverlayBridge::draw`].
#[derive(Clone, Debug, Default)]
pub struct LegacyOverlayBridgeResult {
    pub actions: Vec<Action>,
    pub pause_hit: Option<LegacyPauseAction>,
    pub options_nav: Option<LegacyOptionsNav>,
    pub npc_hit: Option<LegacyNpcHit>,
    pub ground_label_clicked: Option<GroundKey>,
    pub you_died_continue: bool,
    pub gold_modal_hit: Option<LegacyOverlayHit>,
    pub covered: Vec<Rect>,
    pub raw_hits: Vec<LegacyOverlayHit>,
}

impl LegacyOverlayBridge {
    pub fn new() -> Self {
        Self::default()
    }

    /// Resets transient menu focus and speech scroll state (e.g. on disconnect or pause close).
    pub fn reset_transient(&mut self) {
        self.pause_focus = 2;
        self.options_focus = 0;
        self.npc_speech_scroll_px = 0.0;
        self.npc_speech_key = None;
    }

    /// Adapts live client state into [`d2r_ui::legacy_overlay`], draws all active classic
    /// overlays into `ui.list`, applies Classic Options edits directly to `options_store`,
    /// and translates hits back into client actions and structured hits.
    pub fn draw(
        &mut self,
        ui: &mut Ui<'_>,
        ctx: &LegacyOverlayBridgeContext<'_>,
    ) -> LegacyOverlayBridgeResult {
        let mut input = LegacyOverlayInput::from_ui_input(
            &ctx.space,
            &ui.input,
            ctx.time_sec,
            ctx.pointer_blocked || ui.pointer_blocked(),
        );
        input.key_up = ctx.key_up;
        input.key_down = ctx.key_down;
        input.key_enter = ctx.key_enter;
        input.key_escape = ctx.key_escape;

        // 1. Message log lines from confirmed `WireView`
        let wire_lines: &[MessageLine] = ctx
            .snapshot
            .wire
            .as_deref()
            .map_or(&[], |w| w.lines.as_slice());
        let classic_messages: Vec<LegacyMessageLine> = wire_lines
            .iter()
            .map(|l| LegacyMessageLine::new(l.text.as_str(), message_color_to_classic(l.color)))
            .collect();
        let message_log = (!classic_messages.is_empty()).then_some(LegacyMessageLogFrame {
            lines: &classic_messages,
            expanded: ctx.message_log_expanded,
            max_collapsed_lines: 6,
        });

        // 2. Ground item labels
        let classic_ground_labels = ground_labels_to_legacy(&ctx.space, ctx.ground_labels);

        // 3. Monster target health bar
        let monster_bar = ctx.hovered_monster.and_then(|tv| {
            let target = model::monster_target_with_additional(Some(tv), ctx.monster_immunities_line)?;
            Some(LegacyMonsterBarFrame {
                target,
                immunity_mask: tv.immunity_mask(ctx.snapshot.difficulty),
            })
        });

        // 4. NPC speech (auto-scrolling) or NPC dialog menu
        let npc_speech = ctx.npc_speech.map(|sp| {
            if self.npc_speech_key != Some(sp.key) {
                self.npc_speech_key = Some(sp.key);
                self.npc_speech_scroll_px = 0.0;
            } else {
                if input.wheel != 0 {
                    self.npc_speech_scroll_px =
                        (self.npc_speech_scroll_px - input.wheel as f32 * 14.0).max(0.0);
                } else if input.dt > 0.0 {
                    self.npc_speech_scroll_px += LEGACY_SPEECH_SCROLL_PX_PER_SEC * input.dt;
                }
            }
            LegacyNpcSpeechFrame {
                speaker: sp.speaker,
                text: sp.text,
                scroll_px: self.npc_speech_scroll_px,
            }
        });
        if ctx.npc_speech.is_none() {
            self.npc_speech_key = None;
            self.npc_speech_scroll_px = 0.0;
        }

        let npc_rows: Vec<LegacyNpcDialogRow<'_>> = ctx
            .npc_dialog
            .map(|d| {
                d.rows
                    .iter()
                    .map(|r| LegacyNpcDialogRow {
                        text: r.label.as_str(),
                        enabled: r.enabled,
                    })
                    .collect()
            })
            .unwrap_or_default();
        let npc_dialog = ctx.npc_dialog.map(|d| LegacyNpcDialogFrame {
            title: d.title,
            rows: &npc_rows,
            anchor_legacy: d
                .anchor_screen
                .map(|p| ctx.space.point_to_legacy_clamped(p)),
        });

        // 5. Tooltip
        let tooltip = (!ctx.tooltip_lines.is_empty()).then(|| {
            let anchor_legacy = ctx.tooltip_anchor_legacy.unwrap_or_else(|| {
                let p = ctx.space.point_to_legacy_clamped(ui.input.cursor);
                LegacyUiRect::new(p[0], p[1], 1.0, 1.0)
            });
            LegacyTooltipFrame {
                lines: ctx.tooltip_lines,
                anchor_legacy,
                placement: ctx.tooltip_placement,
                use_9slice_border: false,
                font: ClassicFontId::Font16,
            }
        });

        // 6. Classic Pause / Options overlay
        let (opt_sound, opt_music, opt_legacy_on, opt_res_label, opt_shadows_label, opt_gamma, opt_contrast) =
            read_classic_option_values(ctx.options_store);
        let option_rows = [
            LegacyOptionRow {
                id: OPT_SOUND_VOL,
                label: "Sound Volume",
                control: LegacyOptionControl::Slider { value: opt_sound },
                enabled: true,
            },
            LegacyOptionRow {
                id: OPT_MUSIC_VOL,
                label: "Music Volume",
                control: LegacyOptionControl::Slider { value: opt_music },
                enabled: true,
            },
            LegacyOptionRow {
                id: OPT_LEGACY_ACTIVE,
                label: "Graphics Mode",
                control: LegacyOptionControl::Toggle {
                    value_label: if opt_legacy_on { "CLASSIC" } else { "RESURRECTED" },
                },
                enabled: true,
            },
            LegacyOptionRow {
                id: OPT_LEGACY_RES,
                label: "Resolution",
                control: LegacyOptionControl::Toggle {
                    value_label: opt_res_label,
                },
                enabled: true,
            },
            LegacyOptionRow {
                id: OPT_LEGACY_SHADOWS,
                label: "Blended Shadows",
                control: LegacyOptionControl::Toggle {
                    value_label: opt_shadows_label,
                },
                enabled: true,
            },
            LegacyOptionRow {
                id: OPT_LEGACY_GAMMA,
                label: "Gamma",
                control: LegacyOptionControl::Slider { value: opt_gamma },
                enabled: true,
            },
            LegacyOptionRow {
                id: OPT_LEGACY_CONTRAST,
                label: "Contrast",
                control: LegacyOptionControl::Slider {
                    value: opt_contrast,
                },
                enabled: true,
            },
        ];

        let menu = match ctx.screen {
            Screen::Pause => Some(LegacyMenuOverlay::Pause(LegacyPauseMenuFrame {
                items: ctx.pause_items.unwrap_or(&STANDARD_PAUSE_ITEMS),
                focus: self.pause_focus,
                darken_backdrop: true,
            })),
            Screen::Options => Some(LegacyMenuOverlay::Options(LegacyOptionsFrame {
                title: "OPTIONS",
                rows: &option_rows,
                focus: self.options_focus,
                darken_backdrop: true,
            })),
            Screen::Closed | Screen::Bestiary => None,
        };

        let frame = LegacyOverlayFrame {
            message_log,
            top_right_info: ctx.top_right_info,
            ground_labels: &classic_ground_labels,
            monster_bar,
            npc_dialog,
            npc_speech,
            tooltip,
            drop_gold: ctx.drop_gold,
            you_died: ctx.you_died,
            menu,
        };

        let files = ui.assets.files();
        let engine_out =
            draw_legacy_overlay(&mut ui.list, &ctx.space, ui.assets.legacy(), files, &frame, &input);

        // Persist updated menu focus.
        if let Some(focus) = engine_out.menu_focus {
            match ctx.screen {
                Screen::Pause => self.pause_focus = focus,
                Screen::Options => self.options_focus = focus,
                Screen::Closed | Screen::Bestiary => {}
            }
        }

        let mut res = LegacyOverlayBridgeResult {
            covered: engine_out.covered,
            raw_hits: engine_out.hits.clone(),
            ..Default::default()
        };

        if engine_out.npc_speech_finished {
            res.npc_hit = Some(LegacyNpcHit::SpeechFinished);
            if let Some(view) = ctx.snapshot.npc_menu.as_deref() {
                res.actions.push(Action::NpcTalkDone {
                    npc: view.npc,
                    opened: view.opened,
                    talk_changes: view.talk_changes,
                });
            }
        }

        for hit in &engine_out.hits {
            ui.consumed = true;
            match *hit {
                LegacyOverlayHit::PauseItem { action, .. } => {
                    res.pause_hit = Some(action);
                }
                LegacyOverlayHit::OptionSlider { id, value, .. } => {
                    apply_classic_option_slider(ctx.options_store, id, value);
                }
                LegacyOverlayHit::OptionToggle { id, .. } => {
                    apply_classic_option_toggle(ctx.options_store, id);
                }
                LegacyOverlayHit::OptionsPreviousMenu => {
                    res.options_nav = Some(LegacyOptionsNav::PreviousMenu);
                }
                LegacyOverlayHit::OptionsReturnToGame => {
                    res.options_nav = Some(LegacyOptionsNav::ReturnToGame);
                }
                LegacyOverlayHit::NpcDialogRow { index } => {
                    if let Some(dialog) = ctx.npc_dialog
                        && let Some(item) = dialog.rows.get(index)
                    {
                        res.npc_hit = Some(LegacyNpcHit::Row {
                            index,
                            action: item.action,
                        });
                        match item.action {
                            LegacyNpcDialogAction::Entry(entry) => {
                                res.actions.push(Action::NpcMenuChoose {
                                    npc: dialog.view.npc,
                                    opened: dialog.view.opened,
                                    talk_changes: dialog.view.talk_changes,
                                    entry,
                                });
                            }
                            LegacyNpcDialogAction::Respec => {
                                res.actions.push(Action::NpcRespec {
                                    npc: dialog.view.npc,
                                    opened: dialog.view.opened,
                                    talk_changes: dialog.view.talk_changes,
                                });
                            }
                            LegacyNpcDialogAction::Talk(row) => {
                                res.actions.push(Action::NpcTalkChoose {
                                    npc: dialog.view.npc,
                                    opened: dialog.view.opened,
                                    talk_changes: dialog.view.talk_changes,
                                    row,
                                });
                            }
                            LegacyNpcDialogAction::Cancel => {
                                res.actions.push(Action::NpcMenuCancel {
                                    npc: dialog.view.npc,
                                    opened: dialog.view.opened,
                                });
                            }
                        }
                    }
                }
                LegacyOverlayHit::NpcSpeechDismiss => {
                    res.npc_hit = Some(LegacyNpcHit::SpeechDismiss);
                    if let Some(view) = ctx.snapshot.npc_menu.as_deref() {
                        res.actions.push(Action::NpcTalkDone {
                            npc: view.npc,
                            opened: view.opened,
                            talk_changes: view.talk_changes,
                        });
                    }
                }
                LegacyOverlayHit::GroundLabel { key, .. } => {
                    let gkey = unpack_ground_key(key);
                    res.ground_label_clicked = Some(gkey);
                    res.actions.push(Action::PickUpGroundItem {
                        item_id: gkey.id,
                        spawn: gkey.spawn,
                        to_cursor: false,
                    });
                }
                LegacyOverlayHit::YouDiedContinue => {
                    res.you_died_continue = true;
                }
                LegacyOverlayHit::GoldModalConfirm
                | LegacyOverlayHit::GoldModalCancel
                | LegacyOverlayHit::GoldModalSpinUp
                | LegacyOverlayHit::GoldModalSpinDown => {
                    res.gold_modal_hit = Some(*hit);
                }
            }
        }

        res
    }
}

fn read_classic_option_values(
    store: Option<&opt_store::Shared>,
) -> (f32, f32, bool, &'static str, &'static str, f32, f32) {
    let Some(shared) = store else {
        return (1.0, 1.0, true, "800x600", "ON", 0.5, 1.0);
    };
    let Ok(s) = shared.read() else {
        return (1.0, 1.0, true, "800x600", "ON", 0.5, 1.0);
    };
    let sound = (s.get_i64(opt_store::ids::SOUND).clamp(0, 100) as f32) / 100.0;
    let music = (s.get_i64(opt_store::ids::MUSIC).clamp(0, 100) as f32) / 100.0;
    let legacy_on = s.get_bool(disp_opts::ids::LEGACY_ACTIVE);
    let res_label = match s.get(disp_opts::ids::LEGACY_RESOLUTION).as_str() {
        Some("640x480") => "640x480",
        _ => "800x600",
    };
    let shadows_label = if s.get_bool(disp_opts::ids::LEGACY_BLENDED_SHADOWS) {
        "ON"
    } else {
        "OFF"
    };
    let gamma_raw = s.get_i64(disp_opts::ids::LEGACY_GAMMA).clamp(
        disp_opts::LEGACY_GAMMA_MIN,
        disp_opts::LEGACY_GAMMA_MAX,
    );
    let gamma = (gamma_raw - disp_opts::LEGACY_GAMMA_MIN) as f32
        / (disp_opts::LEGACY_GAMMA_MAX - disp_opts::LEGACY_GAMMA_MIN).max(1) as f32;
    let contrast_raw = s.get_i64(disp_opts::ids::LEGACY_CONTRAST).clamp(
        disp_opts::LEGACY_CONTRAST_MIN,
        disp_opts::LEGACY_CONTRAST_MAX,
    );
    let contrast = (contrast_raw - disp_opts::LEGACY_CONTRAST_MIN) as f32
        / (disp_opts::LEGACY_CONTRAST_MAX - disp_opts::LEGACY_CONTRAST_MIN).max(1) as f32;
    (sound, music, legacy_on, res_label, shadows_label, gamma, contrast)
}

fn apply_classic_option_slider(store: Option<&opt_store::Shared>, id: u32, value: f32) {
    let Some(shared) = store else {
        return;
    };
    let Ok(mut s) = shared.write() else {
        return;
    };
    let frac = value.clamp(0.0, 1.0);
    match id {
        OPT_SOUND_VOL => {
            let v = (frac * 100.0).round() as i64;
            s.set(opt_store::ids::SOUND, Value::from(v.clamp(0, 100)));
        }
        OPT_MUSIC_VOL => {
            let v = (frac * 100.0).round() as i64;
            s.set(opt_store::ids::MUSIC, Value::from(v.clamp(0, 100)));
        }
        OPT_LEGACY_GAMMA => {
            let span = (disp_opts::LEGACY_GAMMA_MAX - disp_opts::LEGACY_GAMMA_MIN) as f32;
            let v = disp_opts::LEGACY_GAMMA_MIN + (frac * span).round() as i64;
            s.set(
                disp_opts::ids::LEGACY_GAMMA,
                Value::from(v.clamp(disp_opts::LEGACY_GAMMA_MIN, disp_opts::LEGACY_GAMMA_MAX)),
            );
        }
        OPT_LEGACY_CONTRAST => {
            let span = (disp_opts::LEGACY_CONTRAST_MAX - disp_opts::LEGACY_CONTRAST_MIN) as f32;
            let v = disp_opts::LEGACY_CONTRAST_MIN + (frac * span).round() as i64;
            s.set(
                disp_opts::ids::LEGACY_CONTRAST,
                Value::from(
                    v.clamp(disp_opts::LEGACY_CONTRAST_MIN, disp_opts::LEGACY_CONTRAST_MAX),
                ),
            );
        }
        _ => {}
    }
}

fn apply_classic_option_toggle(store: Option<&opt_store::Shared>, id: u32) {
    let Some(shared) = store else {
        return;
    };
    let Ok(mut s) = shared.write() else {
        return;
    };
    match id {
        OPT_LEGACY_ACTIVE => {
            let _ = disp_opts::toggle_legacy_mode(&mut s, true);
        }
        OPT_LEGACY_RES => {
            let next = match s.get(disp_opts::ids::LEGACY_RESOLUTION).as_str() {
                Some("640x480") => "800x600",
                _ => "640x480",
            };
            s.set(disp_opts::ids::LEGACY_RESOLUTION, Value::from(next));
        }
        OPT_LEGACY_SHADOWS => {
            let next = !s.get_bool(disp_opts::ids::LEGACY_BLENDED_SHADOWS);
            s.set(disp_opts::ids::LEGACY_BLENDED_SHADOWS, Value::Bool(next));
        }
        _ => {}
    }
}

// ============================================================================
// Unified LegacyUiCoordinator (Side Panels -> Bottom HUD -> Overlays -> Cursor)
// ============================================================================

/// Unified owner combining [`LegacyHudBridge`], [`LegacyPanelsBridge`], and
/// [`LegacyOverlayBridge`] so `window.rs` can render and step the entire classic
/// Legacy 2D UI in a single call whenever `legacy_active == true`.
#[derive(Default)]
pub struct LegacyUiCoordinator {
    pub hud: LegacyHudBridge,
    pub panels: LegacyPanelsBridge,
    pub overlay: LegacyOverlayBridge,
}

/// Complete borrowed frame state passed from `window.rs` into [`LegacyUiCoordinator::draw_frame`].
pub struct LegacyUiFrameContext<'a> {
    pub space: LegacyUiSpace,
    pub snapshot: &'a Snapshot,
    pub tables: &'a Tables,
    pub lower: &'a LowerHud<'a>,
    pub belt_state: &'a BeltState<'a>,
    pub belt_pinned: bool,
    pub skill_select: &'a SkillSelect,
    pub skill_choices: &'a [Choice<'a>],
    pub skill_selected: Option<(u16, Option<u32>)>,
    pub durability_parts: &'a [(DurabilityPart, DurabilityBand)],
    pub top_right_info: &'a [&'a str],
    pub multiplayer: bool,
    pub open_panels: &'a LegacyPanelOpenState,
    pub screen: Screen,
    pub options_store: Option<&'a opt_store::Shared>,
    pub pause_items: Option<&'a [LegacyPauseMenuItem<'a>]>,
    pub hovered_monster: Option<&'a TargetView>,
    pub monster_immunities_line: Option<&'a str>,
    pub npc_dialog: Option<&'a LegacyNpcDialogInput<'a>>,
    pub npc_speech: Option<LegacyNpcSpeechInput<'a>>,
    pub ground_labels: &'a [GroundLabel<GroundKey>],
    /// Optional pre-built HD tooltip lines (e.g. from `build_item_tooltip_lines`).
    pub tooltip_lines: &'a [Line<'a>],
    /// Optional swapchain anchor rect for `tooltip_lines`.
    pub tooltip_anchor_screen: Option<Rect>,
    pub message_log_expanded: bool,
    pub you_died: Option<LegacyYouDiedFrame<'a>>,
    pub drop_gold: Option<LegacyDropGoldFrame<'a>>,
    pub cursor: &'a HandCursor,
    pub now: Instant,
    pub secondary_pressed: bool,
    pub shift_held: bool,
    pub ctrl_held: bool,
    pub key_up: bool,
    pub key_down: bool,
    pub key_enter: bool,
    pub key_escape: bool,
    pub time_sec: f64,
}

/// Unified per-frame outputs returned by [`LegacyUiCoordinator::draw_frame`] to `window.rs`.
#[derive(Clone, Debug, Default)]
pub struct LegacyUiFrameResult {
    pub actions: Vec<Action>,
    pub hud_events: HudEvents,
    pub ui_events: Vec<LegacyUiEvent>,
    pub belt_intent: Option<BeltIntent>,
    pub pick: PickResult,
    pub pause_hit: Option<LegacyPauseAction>,
    pub options_nav: Option<LegacyOptionsNav>,
    pub npc_hit: Option<LegacyNpcHit>,
    pub ground_label_clicked: Option<GroundKey>,
    pub you_died_continue: bool,
    pub gold_modal_hit: Option<LegacyOverlayHit>,
    pub toggle_message_log: bool,
    pub over_hud: bool,
    pub belt_open: bool,
    pub covered: Vec<Rect>,
    pub overlay_hits: Vec<LegacyOverlayHit>,
    pub hovered_item: Option<LegacyHoveredItem>,
    pub hovered_skill: Option<SkillHover>,
}

impl LegacyUiCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    /// Clears transient hover/menu/speech state when leaving Legacy mode or disconnecting.
    pub fn reset_transient(&mut self) {
        self.hud.reset_transient();
        self.overlay.reset_transient();
    }

    /// Orchestrates one complete Authentic Classic Legacy 2D UI frame in canonical Z-order:
    /// Side Panels -> Bottom HUD -> Monster Bar / NPC Dialog / Tooltips / Modals / Pause Menu ->
    /// Classic Gauntlet / Special / Carried-Item Cursor.
    pub fn draw_frame(
        &mut self,
        ui: &mut Ui<'_>,
        ctx: &LegacyUiFrameContext<'_>,
    ) -> LegacyUiFrameResult {
        if let Some(world) = ctx.snapshot.world_identity {
            ui.assets
                .set_legacy_act(world.act.saturating_add(1).clamp(1, 5));
        }

        let overlay_modal_active = ctx.screen != Screen::Closed
            || ctx.you_died.is_some()
            || ctx.drop_gold.is_some()
            || ctx.npc_dialog.is_some()
            || ctx.npc_speech.is_some();

        // 1. Classic Side Panels (`800borderframe.dc6` + all 11 side panels)
        let mut effective_open = ctx.open_panels.clone();
        if ctx.drop_gold.is_some() {
            // Avoid double-drawing the Drop Gold modal when owned by the overlay layer.
            effective_open.gold_modal_open = false;
        }
        let files = ui.assets.files();
        let panels_out = self.panels.draw_from_ui_input(
            &mut ui.list,
            &ctx.space,
            ui.assets.legacy(),
            files,
            ctx.snapshot,
            ctx.tables,
            &effective_open,
            &ui.input,
            ctx.secondary_pressed,
            ctx.shift_held,
            ctx.ctrl_held,
            overlay_modal_active,
        );
        if !panels_out.hits.is_empty() {
            ui.consumed = true;
        }

        // 2. Classic Bottom HUD, Globes, Skill Speedbar, Belt & Mini-Panel
        let hud_ctx = LegacyHudFrameContext {
            space: ctx.space,
            snapshot: ctx.snapshot,
            lower: ctx.lower,
            belt_state: ctx.belt_state,
            belt_pinned: ctx.belt_pinned,
            skill_select: ctx.skill_select,
            skill_choices: ctx.skill_choices,
            skill_selected: ctx.skill_selected,
            durability_parts: ctx.durability_parts,
            top_right_lines: ctx.top_right_info.len(),
            multiplayer: ctx.multiplayer,
            secondary_pressed: ctx.secondary_pressed,
            shift_held: ctx.shift_held,
            pointer_blocked: overlay_modal_active,
            covered_panels: &panels_out.covered,
            time_sec: ctx.time_sec,
        };
        let hud_out = legacy_hud::draw_and_step(&mut self.hud, ui, &hud_ctx);

        // 3. Resolve classic tooltip lines (explicit caller lines, else hovered panel item or skill)
        let (resolved_tip_lines, resolved_tip_anchor, tip_placement) =
            resolve_classic_tooltip(ctx, &panels_out, &hud_out);

        // 4. Classic Overlays (Message Log, Ground Labels, Monster Bar, NPC Dialog/Speech,
        //    Tooltips, Gold / You Died Modals, Pause / Options Menu)
        let overlay_ctx = LegacyOverlayBridgeContext {
            space: ctx.space,
            snapshot: ctx.snapshot,
            screen: ctx.screen,
            options_store: ctx.options_store,
            pause_items: ctx.pause_items,
            hovered_monster: ctx.hovered_monster,
            monster_immunities_line: ctx.monster_immunities_line,
            npc_dialog: ctx.npc_dialog,
            npc_speech: ctx.npc_speech,
            ground_labels: ctx.ground_labels,
            tooltip_lines: &resolved_tip_lines,
            tooltip_anchor_legacy: resolved_tip_anchor,
            tooltip_placement: tip_placement,
            message_log_expanded: ctx.message_log_expanded,
            top_right_info: ctx.top_right_info,
            you_died: ctx.you_died,
            drop_gold: ctx.drop_gold,
            key_up: ctx.key_up,
            key_down: ctx.key_down,
            key_enter: ctx.key_enter,
            key_escape: ctx.key_escape,
            time_sec: ctx.time_sec,
            pointer_blocked: false,
        };
        let overlay_out = self.overlay.draw(ui, &overlay_ctx);

        // 5. Classic Cursor on `ui.top` (`protate`/`ohand`/`orotate`/`ppress`, `buysell`, carried item)
        if ctx.screen != Screen::Bestiary {
            let _ = legacy_hud::draw_cursor(
                &self.hud,
                ui,
                &ctx.space,
                ctx.cursor,
                ctx.now,
                ctx.snapshot.cursor_item.as_ref(),
            );
        }

        let mut actions = panels_out.actions;
        actions.extend(overlay_out.actions);

        let mut covered = panels_out.covered;
        covered.extend(overlay_out.covered);

        LegacyUiFrameResult {
            actions,
            hud_events: hud_out.hud_events,
            ui_events: panels_out.ui_events,
            belt_intent: hud_out.belt_intent,
            pick: hud_out.pick,
            pause_hit: overlay_out.pause_hit,
            options_nav: overlay_out.options_nav,
            npc_hit: overlay_out.npc_hit,
            ground_label_clicked: overlay_out.ground_label_clicked,
            you_died_continue: overlay_out.you_died_continue,
            gold_modal_hit: overlay_out.gold_modal_hit,
            toggle_message_log: hud_out.toggle_message_log,
            over_hud: hud_out.over_hud,
            belt_open: hud_out.belt_open,
            covered,
            overlay_hits: overlay_out.raw_hits,
            hovered_item: panels_out.hovered_item,
            hovered_skill: panels_out.hovered_skill,
        }
    }
}

fn resolve_classic_tooltip(
    ctx: &LegacyUiFrameContext<'_>,
    panels_out: &super::legacy_panels::LegacyPanelsBridgeOutput,
    hud_out: &legacy_hud::LegacyHudStepResult,
) -> (Vec<LegacyTooltipLine>, Option<LegacyUiRect>, LegacyTooltipPlacement) {
    if !ctx.tooltip_lines.is_empty() {
        let anchor = ctx
            .tooltip_anchor_screen
            .map(|r| screen_rect_to_legacy(&ctx.space, r));
        return (
            tooltip_lines_from_hd(ctx.tooltip_lines),
            anchor,
            LegacyTooltipPlacement::AboveAnchor,
        );
    }

    // Hovered item inside an open classic side panel (when nothing is carried).
    if ctx.snapshot.cursor_item.is_none()
        && let Some(hovered) = panels_out.hovered_item
        && let Some(item) = find_snapshot_item(ctx.snapshot, hovered.item_id)
    {
        return (
            item_view_to_tooltip_lines(item),
            Some(screen_rect_to_legacy(&ctx.space, hovered.anchor_screen)),
            LegacyTooltipPlacement::AboveAnchor,
        );
    }

    // Hovered Skill Tree node tooltip.
    if let Some(skill_hover) = panels_out.hovered_skill
        && let Some(inputs) = ctx
            .snapshot
            .skills
            .as_deref()
            .and_then(|s| s.desc_inputs.as_ref())
        && let Some(desc_lines) = ctx
            .tables
            .skill_desc
            .lines(inputs, skill_hover.skill_id, TipKind::Tree)
    {
        let lines = desc_lines
            .into_iter()
            .map(|l| LegacyTooltipLine::from_tint(l.text, l.tint))
            .collect();
        return (
            lines,
            Some(screen_rect_to_legacy(&ctx.space, skill_hover.icon)),
            LegacyTooltipPlacement::BelowAnchor,
        );
    }

    // Hovered Skill Speedbar tile or Left/Right HUD skill button tooltip.
    let hovered_skill = hud_out
        .pick
        .hovered
        .zip(hud_out.pick.hovered_tile)
        .map(|((id, _), anchor)| (id, anchor))
        .or_else(|| {
            hud_out.hud_events.skill_hover.and_then(|(side, anchor)| {
                let id = match side {
                    Side::Left => ctx.snapshot.hud.left_skill?,
                    Side::Right => ctx.snapshot.hud.right_skill?,
                };
                Some((id, anchor))
            })
        });
    if let Some((skill_id, anchor_screen)) = hovered_skill
        && let Some(inputs) = ctx
            .snapshot
            .skills
            .as_deref()
            .and_then(|s| s.desc_inputs.as_ref())
        && let Some(desc_lines) = ctx
            .tables
            .skill_desc
            .lines(inputs, skill_id, TipKind::Bar)
    {
        let lines = desc_lines
            .into_iter()
            .map(|l| LegacyTooltipLine::from_tint(l.text, l.tint))
            .collect();
        return (
            lines,
            Some(screen_rect_to_legacy(&ctx.space, anchor_screen)),
            LegacyTooltipPlacement::AboveAnchor,
        );
    }

    (Vec::new(), None, LegacyTooltipPlacement::AboveAnchor)
}

fn find_snapshot_item(snapshot: &Snapshot, item_id: u32) -> Option<&ItemView> {
    if let Some(inv) = snapshot.inventory.as_deref()
        && let Some(i) = inv.items.iter().find(|i| i.id == item_id)
    {
        return Some(i);
    }
    if let Some(stash) = snapshot.stash.as_deref()
        && let Some(i) = stash.items.iter().find(|i| i.id == item_id)
    {
        return Some(i);
    }
    if let Some(cube) = snapshot.cube.as_deref()
        && let Some(i) = cube.items.iter().find(|i| i.id == item_id)
    {
        return Some(i);
    }
    if let Some(vendor) = snapshot.vendor.as_deref()
        && let Some(s) = vendor.items.iter().find(|s| s.item.id == item_id)
    {
        return Some(&s.item);
    }
    if let Some(merc) = snapshot.hireling.as_deref()
        && let Some(i) = merc.equipment.iter().find(|i| i.id == item_id)
    {
        return Some(i);
    }
    if let Some(ti) = snapshot
        .wire
        .as_deref()
        .and_then(|w| w.trade_items.as_deref())
        && let Some(i) = ti
            .theirs
            .iter()
            .chain(ti.ours.iter())
            .find(|i| i.id == item_id)
    {
        return Some(i);
    }
    None
}

/// Builds classic NPC dialog rows from a live [`NpcMenuView`] using installed string tables.
pub fn build_legacy_npc_dialog_rows(view: &NpcMenuView) -> Vec<LegacyNpcDialogItem> {
    let strings = crate::wire::strings::ClassicStrings::installed();
    if let Some(talk) = &view.talk {
        return talk
            .rows
            .iter()
            .map(|r| {
                let label = strings
                    .get(r.string_id)
                    .map(|s| s.replace('\n', " "))
                    .unwrap_or_else(|| match r.row {
                        TalkRow::Introduction => "Introduction".to_owned(),
                        TalkRow::Gossip => "Gossip".to_owned(),
                        TalkRow::Back => "Back".to_owned(),
                        TalkRow::Topic(_) => "Quest".to_owned(),
                    });
                LegacyNpcDialogItem {
                    label,
                    enabled: r.available,
                    action: LegacyNpcDialogAction::Talk(r.row),
                }
            })
            .collect();
    }

    let mut out = Vec::with_capacity(view.rows.len() + 2);
    for (idx, row) in view.rows.iter().enumerate() {
        if view.respec_at == Some(idx) {
            let label = strings
                .get(crate::wire::npc_rows::RESPEC_TEXT_ID)
                .map(|s| s.replace('\n', " "))
                .unwrap_or_else(|| "Reset Stat/Skill Points".to_owned());
            out.push(LegacyNpcDialogItem {
                label,
                enabled: true,
                action: LegacyNpcDialogAction::Respec,
            });
        }
        let mut label = strings
            .get(row.string_id)
            .map(|s| s.replace('\n', " "))
            .unwrap_or_else(|| format!("{:?}", row.entry));
        if row.entry == MenuEntry::IdentifyItems
            && let Some(cost) = view.identify_cost
            && let Some(tpl) = strings.get(crate::wire::npc_rows::IDENTIFY_COST_TEXT_ID)
        {
            label = tpl.replace("%d", &cost.to_string()).replace('\n', " ");
        }
        out.push(LegacyNpcDialogItem {
            label,
            enabled: row.available,
            action: LegacyNpcDialogAction::Entry(row.entry),
        });
    }
    if view.respec_at == Some(view.rows.len()) {
        let label = strings
            .get(crate::wire::npc_rows::RESPEC_TEXT_ID)
            .map(|s| s.replace('\n', " "))
            .unwrap_or_else(|| "Reset Stat/Skill Points".to_owned());
        out.push(LegacyNpcDialogItem {
            label,
            enabled: true,
            action: LegacyNpcDialogAction::Respec,
        });
    }
    let cancel_label = strings
        .get(super::npc_menu::MENU_CANCEL_STRING)
        .map(|s| s.replace('\n', " "))
        .unwrap_or_else(|| "Cancel".to_owned());
    out.push(LegacyNpcDialogItem {
        label: cancel_label,
        enabled: true,
        action: LegacyNpcDialogAction::Cancel,
    });
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ground_key_pack_unpack_roundtrip() {
        let key = GroundKey {
            id: 0x1234_5678,
            spawn: 0xDEAD_BEEF,
        };
        assert_eq!(unpack_ground_key(pack_ground_key(key)), key);
    }

    #[test]
    fn rarity_and_message_color_mappings_match_classic_palette() {
        assert_eq!(
            hover_quality_to_rarity(Some(HoverQuality::Unique), false, false),
            LegacyTooltipRarity::Unique
        );
        assert_eq!(
            hover_quality_to_rarity(Some(HoverQuality::Normal), true, false),
            LegacyTooltipRarity::EtherealOrSocketed
        );
        assert_eq!(message_color_to_classic(1), ClassicTextColor::Red);
        assert_eq!(message_color_to_classic(4), ClassicTextColor::Gold);
        assert_eq!(message_color_to_classic(8), ClassicTextColor::Orange);
    }

    #[test]
    fn legacy_coordinator_initializes_and_resets_with_cursor_mode_switch() {
        let mut coord = LegacyUiCoordinator::new();
        assert!(!coord.hud.mini_panel_open);
        assert!(!coord.hud.belt_hover_open);
        assert_eq!(coord.overlay.pause_focus, 2);
        assert_eq!(coord.overlay.options_focus, 0);

        coord.hud.belt_hover_open = true;
        coord.overlay.pause_focus = 0;
        coord.overlay.options_focus = 4;
        coord.overlay.npc_speech_scroll_px = 42.0;

        let mut cursor = HandCursor::default();
        assert!(!cursor.is_legacy_mode());
        cursor.set_legacy_mode(true);
        assert!(cursor.is_legacy_mode());

        coord.reset_transient();
        cursor.set_legacy_mode(false);
        assert!(!cursor.is_legacy_mode());
        assert!(!coord.hud.belt_hover_open);
        assert_eq!(coord.overlay.pause_focus, 2);
        assert_eq!(coord.overlay.options_focus, 0);
        assert_eq!(coord.overlay.npc_speech_scroll_px, 0.0);
    }
}
