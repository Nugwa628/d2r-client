//! The town NPC menu, presenter side: shows the original interaction choices of the NPC the server started
//! ([`super::Snapshot::npc_menu`], `crate::npc_menu_view` from `d2_gs::npc_menu`) and turns a click into a
//! [`super::Action`] request for the game state owner. It decides no menu, store or availability.
//!
//! Rules:
//! - Open state comes only from the snapshot: the owner publishes the menu while its `NpcMenuSession` holds the open
//!   interaction (server 0x27). A local cancel (Esc, Clear Screen) asks for [`super::Action::NpcMenuCancel`] once per
//!   open ([`crate::npc_menu_view::NpcMenuView::opened`]) and hides the menu until the next open or until the
//!   snapshot drops it.
//! - Rows follow the NPC's class entries in `npc_menu::NPC_MENUS`, in table order. A
//!   click on an available row (Trade, Trade/Repair, Gamble: `NpcMenuRow::available`) asks for
//!   [`super::Action::NpcMenuChoose`] once per open; the owner sends the store open (client 0x38) and the shop opens
//!   from the store it confirms ([`super::vendor_of`], `super::vendor`). Unavailable rows are drawn and send nothing.
//! - Row text: the installed string whose numeric `id` is the row's classic string id, read from [`MENU_STRINGS`]
//!   (`enUS`). HYPOTHESIS: D2R keeps the classic ids in its strings `id` field (as `vo.json` does for its lines) and
//!   the menu rows live in these two files. A row whose text is not found is logged once and not drawn; a menu with
//!   no drawn row draws nothing and a click goes through to the world.
//! - Append Cancel after the table rows (`ui.json` ID 4142, 0x102E, `lowercasecancel`). It is always enabled and
//!   cancels locally like Esc and Clear Screen. If its text is missing, log once and omit the row.
//! - Town rows (`crate::wire::npc_rows` module note): Akara's respec row ([`NpcMenuView::respec_at`]) opens the
//!   respec confirm dialog in place of the menu: the title "Reset Stat/Skill Points" in the title colour, then "ok"
//!   and "cancel". OK asks for [`super::Action::NpcRespec`] once per open; cancel and Esc go back to the menu with
//!   the dialog's hover sound; a click outside ends the interaction as for the menu. Cain's row shows its price
//!   ([`NpcMenuView::identify_cost`], installed `NPCIdentify2`).
//! - Talk (`crate::npc_menu_view::talk`, `d2_gs::npc_menu::talk`): while the
//!   owner's view has a Talk submenu, its rows are drawn instead of the menu rows (classic: the menu is destroyed and
//!   the submenu built; Back builds the menu again). A click on an available row (Introduction, Gossip, Back) asks for
//!   [`super::Action::NpcTalkChoose`]. The one-choice guard resets on every Talk change (`TalkView::changes`), so a
//!   choice after Talk or Back is allowed in the same server open. Quest topic rows have no menu text and are not
//!   drawn (unavailable). While a line is said, the installed localized subtitle is shown in the installed speech
//!   panel (`scrollspeechpanelhd.json`, see below); a click on the panel outside its scroll bar, or a free click
//!   outside the subtitle panel ([`NpcMenuPresenter::dismiss_talk_speech`]), ends the line
//!   ([`super::Action::NpcTalkDone`], once per line) and returns to the Talk submenu. With audio only or missing text,
//!   the voice owns completion. Esc and Clear Screen still cancel the interaction.
//! - Quest speech (type-0 lines before the menu, [`NpcMenuPresenter::draw_quest`]): clicking (inside or outside the
//!   subtitle panel, [`NpcMenuPresenter::advance_quest`]) or pressing Esc / Clear Screen
//!   ([`NpcMenuPresenter::skip_quest_by_key`]) puts the shown line away and advances to any remaining line. After the
//!   last line, dismissing NPC intro or quest speech keeps the interaction open so the NPC menu shows next whenever
//!   the NPC has menu rows (cancelling via `0x30` only when the NPC has no menu rows). Natural scroll end
//!   ([`NpcMenuPresenter::complete_quest_scroll`]) also brings the menu back after the last line for NPCs with menu rows.
//! - Layout (`d2r_ui::npc_dialog_panel`)
//!   - The menu and the Talk rows use the installed `npcdialogpanelhd.json` `NpcDialogPanel` (SOURCE): tooltip
//!     nine-tile border on black 0.70, padding 32 / 24, rows white (`$FontColorWhite`) at `$StyleNPCDialogueSize`,
//!     the hovered available row blue (`$FontColorBlue`) with `cursor_pass`.
//!   - The title is the NPC's localized class name when the owner gives it, drawn with the layout's gold
//!     `TextTemplate` (HYPOTHESIS).
//!   - [`dialog_anchor`] centres the menu over the NPC and keeps it inside the output. The bottom sits
//!     [`MENU_LIFT`] layout units above the NPC's name anchor. This fixed lift approximates a gap that varies
//!     with the NPC and camera perspective. Exact placement remains unresolved. Without an anchor, the menu's
//!     bottom centre falls back to the middle of the output.
//!   - A said line uses the installed `ScrollSpeechPanel` (SOURCE): 800 x 345 at the top centre, Formal text 700
//!     wide, with the scroll bar.
//!   - The text starts 80 units in (`scrollStartOffset`, HYPOTHESIS) and auto-scrolls at `$ScrollSpeechSpeed` until
//!     the last line leaves the view top (`DialogMessage:ScrollingTextEnd`), returning to the NPC menu (or Talk
//!     submenu) unless the user scrolls manually with the wheel or scroll bar.
//!   - Without an installed layout nothing is drawn (logged once), and a said line ends at once.
//! - A press inside the box belongs to the menu (`Ui::consumed`); the drop gold dialog blocks it (shared dialog
//!   HYPOTHESIS, as for the shop). A click outside the box leaves the menu open (classic walk-away cancel UNRESOLVED).
//! - World click path ([`talk_target`]): an unconsumed left press over no drawn panel, with nothing carried and no
//!   menu open, goes through the shared world pick (`crate::stash_pick::pick_world`) over the host's drawn candidates
//!   ([`super::WorldPicks`]); a monster whose exact instance key is an identified town NPC
//!   ([`super::Snapshot::town_npcs`], collide `crate::npc_pick`) asks for [`super::Action::InteractNpc`] with that
//!   key, and the owner re-checks it (`npc_pick::interact_target`) before the 0x13. Other monsters and object picks
//!   belong to their owners (grassref, monster) and send nothing here. No world view draws bounds yet, so the
//!   snapshot carries no candidates and nothing is picked (no fallback box).

use std::collections::{HashMap, HashSet};

use d2r_ui::draw::Rect;
use d2r_ui::ground_labels::{self, GroundLabel, LabelLook};
use d2r_ui::item_tooltip::Tint;
use d2r_ui::npc_dialog_panel::{self as panel, DialogLayout, DialogRow, DialogState, SpeechLayout};
use d2r_ui::ui::Ui;

use super::npc_quest_text::{QuestLine, QuestTextFrame};
use d2_gs::npc_menu::MenuEntry;
use d2_gs::npc_menu::talk::{BACK_STRING, GOSSIP_STRING, INTRODUCTION_STRING};

use crate::item_sounds::npc_talk::shown_subtitle;
use crate::monster_view::ActorKey;
use crate::npc_menu_view::NpcMenuView;
use crate::npc_menu_view::talk::{TalkRowView, TalkView};
use crate::npc_pick::TownNpcList;
use crate::stash_pick::{pick_world, WorldPick};
use crate::world_pointer::PointerSnapshot;
use crate::wire::npc_rows::{
    revive_text, CONFIRM_CANCEL_TEXT_ID, CONFIRM_OK_TEXT_ID, IDENTIFY_COST_TEXT_ID, RESPEC_TEXT_ID,
};
use crate::wire::strings::{self, ClassicStrings};

use super::{Action, WorldPicks};

/// The installed string files the row texts are read from (module note, HYPOTHESIS).
pub(super) const MENU_STRINGS: [&str; 2] = ["data/local/lng/strings/ui.json", "data/local/lng/strings/npcs.json"];
/// The main menu's trailing Cancel row (module note; installed `ui.json` `lowercasecancel`).
pub(super) const MENU_CANCEL_STRING: u16 = 0x102E;
/// Installed string tables searched for `0x27` kind-2 quest topic titles.
const TOPIC_STRINGS: [&str; 3] = [
    "data/local/lng/strings/quests.json",
    "data/local/lng/strings/ui.json",
    "data/local/lng/strings/npcs.json",
];
/// The Talk submenu row strings (classic ids; installed `ui.json` `Intro`, `NPCGossipMenu`, `Back`).
const TALK_STRINGS: [u16; 3] = [INTRODUCTION_STRING, GOSSIP_STRING, BACK_STRING];
/// The town rows outside the menu table: Akara's respec row with its confirm dialog, Cain's priced Identify Items.
const TOWN_STRINGS: [u16; 4] = [RESPEC_TEXT_ID, CONFIRM_OK_TEXT_ID, CONFIRM_CANCEL_TEXT_ID, IDENTIFY_COST_TEXT_ID];
/// Scroll state name of the speech panel.
const SPEECH_WIDGET: &str = "npc_menu/speech";
/// Scroll state name of the quest speech (c2s.31.shown-text-hook).
const QUEST_SPEECH_WIDGET: &str = "npc_menu/quest_speech";
/// AUTHORED fallback placement of the dialog box (module note): its bottom centre, as fractions of the output.
const DIALOG_ANCHOR: [f32; 2] = [0.5, 0.5];
/// Layout units between the NPC's name anchor and the box bottom (module note: HYPOTHESIS fitted to retail).
pub const MENU_LIFT: f32 = 120.;

/// The drawn name anchor (output pixels) of server unit `npc` among the frame's name anchors.
pub fn npc_name_anchor(anchors: &[(u64, [f32; 2])], npc: u32) -> Option<[f32; 2]> {
    anchors.iter().find_map(|&(supplier, a)| {
        (super::world_view::actor_of_supplier(supplier).is_some_and(|k| k.id.0 == npc) && a.iter().all(|v| v.is_finite())).then_some(a)
    })
}

/// The dialog's bottom centre (output pixels, module note): [`MENU_LIFT`] above the NPC's name anchor, else the
/// fallback at the middle of an output of `size`; `scale` is output pixels per layout unit.
pub fn dialog_anchor(name_anchor: Option<[f32; 2]>, size: [f32; 2], scale: f32) -> [f32; 2] {
    match name_anchor {
        Some([x, y]) => [x, y - MENU_LIFT * scale],
        None => [size[0] * DIALOG_ANCHOR[0], size[1] * DIALOG_ANCHOR[1]],
    }
}

/// The installed layouts, read once on the first draw (module note); None: not installed (logged once).
#[derive(Default)]
struct Layouts {
    dialog: Option<DialogLayout>,
    speech: Option<SpeechLayout>,
}

/// The window's NPC menu state (module note).
#[derive(Default)]
pub struct NpcMenuPresenter {
    /// classic string id -> installed enUS text of the menu rows found in [`MENU_STRINGS`].
    texts: HashMap<u16, String>,
    /// Classic string id -> installed enUS label for `0x27` kind-2 quest topics.
    topic_texts: HashMap<u16, String>,
    /// The open shown this frame; None: hidden.
    shown: Option<u32>,
    /// The server open the user cancelled locally; None once the snapshot drops the menu.
    dismissed: Option<u32>,
    /// `(opened, close_deferrals)` observed when
    /// cancelling locally, so a subsequent increment of `close_deferrals` restores the menu cleanly.
    dismissed_deferrals: Option<(u32, u32)>,
    /// The server open a choice was asked for (one request per open).
    chosen: Option<u32>,
    blocked: bool,
    /// The drawn box of the last frame (hit test of the world click path).
    drawn: Option<Rect>,
    /// String ids already logged as missing.
    logged: HashSet<u16>,
    /// The Talk state (server open, `TalkView::changes`) of the last frame; a change allows the next choice.
    talk_seen: Option<(u32, u32)>,
    /// The said line already ended locally (one `NpcTalkDone` per line).
    ended: Option<(u32, u32)>,
    /// Said lines already logged as having no installed subtitle.
    logged_lines: HashSet<&'static str>,
    /// The installed layouts (None until the first draw).
    layouts: Option<Layouts>,
    /// The dialog's hover (its sound plays on a change).
    hover: DialogState,
    /// The said line shown last frame (a new one starts at the panel's start scroll).
    speech_seen: Option<(u32, u32)>,
    /// The quest line drawn last frame, the one the user clicked away and
    /// the one whose 0x31 request was handed to the game state owner.
    quest_seen: Option<QuestLine>,
    quest_published: Option<QuestLine>,
    /// The displayed quest line survives its 0x31 acknowledgement. Keep dismissed lines for this interaction
    /// and offered lines from the previous frame (`QuestLine::offered`).
    quest_current: Option<QuestLine>,
    quest_finished: Vec<QuestLine>,
    quest_lines: Vec<(QuestLine, bool)>,
    /// ui (ZIP 47d bug B): the quest line whose voice was requested (`quest_voice`).
    quest_voiced: Option<QuestLine>,
    /// This frame's requests (and those of the keys since the last frame) for the game state owner.
    requests: Vec<Action>,
    /// The NPC's drawn name anchor of this frame (output pixels); None: the fallback placement.
    npc_anchor: Option<[f32; 2]>,
    /// The server open whose respec confirm dialog replaces the menu (module note).
    confirm: Option<u32>,
    /// True once the current respec confirm dialog has been drawn at least once (Enter confirms only after draw).
    confirm_drawn: bool,
    /// The confirm dialog went back to the menu without a frame (Esc): its sound plays on the next draw.
    confirm_back_sound: bool,
}

/// Classic string id -> enUS text of the menu rows in one installed strings table (`[{"id", "Key", "enUS"}, ...]`).
/// Ids outside the menu table are not kept.
pub(super) fn menu_texts(json: &[u8]) -> Result<HashMap<u16, String>, String> {
    let wanted: HashSet<u16> =
        MenuEntry::ALL.iter().map(|e| e.string_id()).chain(TALK_STRINGS).chain(TOWN_STRINGS).chain([MENU_CANCEL_STRING]).collect();
    let text = String::from_utf8_lossy(json);
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let rows = v.as_array().ok_or("strings table is not an array")?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let id = u16::try_from(r.get("id")?.as_u64()?).ok().filter(|id| wanted.contains(id))?;
            Some((id, r.get("enUS")?.as_str()?.replace('\n', " ")))
        })
        .collect())
}

/// Load all numeric classic string ids -> enUS text from one D2R string JSON
/// table so `0x27` kind-2 quest topic rows resolve cleanly without hardcoded English strings.
fn all_string_texts(json: &[u8]) -> Result<HashMap<u16, String>, String> {
    let text = String::from_utf8_lossy(json);
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let rows = v.as_array().ok_or("strings table is not an array")?;
    Ok(rows
        .iter()
        .filter_map(|r| {
            let id = u16::try_from(r.get("id")?.as_u64()?).ok().filter(|&id| id > 0)?;
            let label = r.get("enUS")?.as_str()?.replace('\n', " ");
            (!label.trim().is_empty()).then_some((id, label))
        })
        .collect())
}

/// The identified town NPC under `cursor` among the host's drawn candidates (module note); None: nothing, an object,
/// or a monster that is not an identified town NPC (its owner's path).
pub fn talk_target(picks: &WorldPicks, town_npcs: &TownNpcList, cursor: [f32; 2]) -> Option<ActorKey> {
    match pick_world(picks.monsters.iter().copied(), picks.objects.iter().copied(), cursor)? {
        WorldPick::Monster(key) if town_npcs.get(key).is_some() => Some(key),
        WorldPick::Monster(_) | WorldPick::Object(_) => None,
    }
}

fn hovered_town_npc<'a>(
    pointer: &PointerSnapshot, picks: &WorldPicks, town: &'a TownNpcList, cursor: [f32; 2], covered: &[Rect],
) -> Option<&'a crate::npc_pick::TownNpc> {
    if town.npcs.is_empty() || covered.iter().any(|rect| rect.contains(cursor)) {
        return None;
    }
    let monsters = picks.monsters.iter().copied().filter(|pick| {
        pointer.units.iter().any(|unit| unit.key == pick.key && unit.hoverable)
    }).map(|pick| d2r_ui::monster_target::PickCandidate { selectable: true, ..pick });
    let WorldPick::Monster(key) = pick_world(monsters, picks.objects.iter().copied(), cursor)? else {
        return None;
    };
    town.get(key)
}

// The renderer raises the pivot by monstats2 `pixHeight` to get the bottom centre of the name box.
// A zero-size anchor lets `place` centre the label's bottom edge on that point.
fn hover_name_anchor(anchors: &[(u64, [f32; 2])], key: ActorKey) -> Option<Rect> {
    anchors.iter().find_map(|&(supplier, [x, y])| {
        (super::world_view::actor_of_supplier(supplier) == Some(key) && x.is_finite() && y.is_finite())
            .then(|| Rect::new(x, y, 0., 0.))
    })
}

// Posed cursor hits can replace the pick rect with a 1px box. Without a name anchor (no `pixHeight`) the name
// stays on the exact frame's body rect, including when equipment outside it won the pick.
fn hover_actor_bounds(drawn: &[(u64, [f32; 4])], key: ActorKey) -> Option<Rect> {
    drawn.iter().find_map(|&(supplier, r)| {
        (super::world_view::actor_of_supplier(supplier) == Some(key)
            && r.iter().all(|v| v.is_finite()) && r[2] > 0. && r[3] > 0.)
            .then(|| Rect::new(r[0], r[1], r[2], r[3]))
    })
}

/// True for a live town NPC pick, including when its localization is unavailable. The caller
/// then suppresses the hostile target bar. Paint the name under the HUD with the world label look.
pub fn draw_town_hover(
    u: &mut Ui<'_>, pointer: &PointerSnapshot, picks: &WorldPicks, town: &TownNpcList,
    cursor: [f32; 2], covered: &[Rect], drawn: &[(u64, [f32; 4])], anchors: &[(u64, [f32; 2])], under: usize,
    #[cfg(feature = "world")] observe: impl FnOnce(&crate::npc_pick::TownNpc),
) -> bool {
    let Some(npc) = hovered_town_npc(pointer, picks, town, cursor, covered) else { return false };
    #[cfg(feature = "world")]
    observe(npc);
    let bounds = hover_name_anchor(anchors, npc.key).or_else(|| hover_actor_bounds(drawn, npc.key));
    if let (Some(text), Some(bounds)) = (&npc.title, bounds) {
        let look = LabelLook::from_assets(u.assets);
        let label = GroundLabel { key: npc.key, text: text.clone(), tint: Tint::Default, bounds, depth: 0. };
        let shown = [&label];
        let placed = ground_labels::layout(u, &look, &shown);
        ground_labels::paint(u, &look, &shown, &placed, None, under);
    }
    true
}

/// The hoverable pet (`PointerUnit::pet`) under `cursor`, picked like
/// the target bar's hover (`frame_target`): a pet the hands do not allow is not hoverable and does not win.
fn hovered_pet<'a>(pointer: &'a PointerSnapshot, picks: &WorldPicks, cursor: [f32; 2], covered: &[Rect]) -> Option<&'a crate::world_pointer::PointerUnit> {
    let monsters = picks.monsters.iter().filter_map(|c| {
        pointer.units.iter().find(|u| u.key == c.key).map(|u| d2r_ui::monster_target::PickCandidate { selectable: u.hoverable, ..*c })
    });
    if covered.iter().any(|r| r.contains(cursor)) {
        return None;
    }
    let WorldPick::Monster(key) = pick_world(monsters, picks.objects.iter().copied(), cursor)? else { return None };
    pointer.units.iter().find(|u| u.key == key && u.pet && u.hoverable)
}

/// A hovered pet shows a name box above it. Return true to suppress the monster bar. Use the local hireling's
/// confirmed name when available and the unit title otherwise. The server omits other players' hireling names.
pub fn draw_pet_hover(
    u: &mut Ui<'_>, pointer: &PointerSnapshot, picks: &WorldPicks, cursor: [f32; 2], covered: &[Rect],
    drawn: &[(u64, [f32; 4])], anchors: &[(u64, [f32; 2])], under: usize, hireling: Option<&super::HirelingView>,
) -> bool {
    let Some(pet) = hovered_pet(pointer, picks, cursor, covered) else { return false };
    let own = hireling.filter(|h| h.unit == pet.key.id.0).and_then(|h| h.name.clone());
    let text = own.or_else(|| pet.title.as_ref().map(|t| t.name.clone())).filter(|t| !t.is_empty());
    let bounds = hover_name_anchor(anchors, pet.key).or_else(|| hover_actor_bounds(drawn, pet.key));
    if let (Some(text), Some(bounds)) = (text, bounds) {
        let look = LabelLook::from_assets(u.assets);
        let label = GroundLabel { key: pet.key, text, tint: Tint::Default, bounds, depth: 0. };
        let shown = [&label];
        let placed = ground_labels::layout(u, &look, &shown);
        ground_labels::paint(u, &look, &shown, &placed, None, under);
    }
    true
}

impl NpcMenuPresenter {
    /// Reads the row texts from the installed strings (module note); a file that cannot be read is logged.
    pub fn load(read: impl Fn(&str) -> Result<Vec<u8>, String>) -> Self {
        let mut texts = HashMap::new();
        for rel in MENU_STRINGS {
            match read(rel).and_then(|b| menu_texts(&b)) {
                Ok(t) => {
                    for (id, s) in t {
                        texts.entry(id).or_insert(s);
                    }
                }
                Err(e) => eprintln!("d2r-client presentation: NPC menu strings {rel} not read: {e}"),
            }
        }
        let mut topic_texts = HashMap::new();
        if crate::npc_menu_view::talk::npc_quest_topics_on() {
            for rel in TOPIC_STRINGS {
                if let Ok(b) = read(rel)
                    && let Ok(rows) = all_string_texts(&b)
                {
                    for (id, s) in rows {
                        topic_texts.entry(id).or_insert(s);
                    }
                }
            }
        }
        Self { texts, topic_texts, ..Self::default() }
    }

    pub fn is_open(&self) -> bool {
        self.shown.is_some()
    }

    /// True while the Talk submenu is open for the currently displayed interaction.
    pub fn is_talk_open(&self, view: Option<&NpcMenuView>) -> bool {
        view.is_some_and(|v| self.shown == Some(v.opened) && v.talk.is_some())
    }

    /// True while an NPC Talk subtitle is actively shown (drives continuous smooth auto-scroll).
    pub fn is_speaking(&self, view: Option<&NpcMenuView>) -> bool {
        view.is_some_and(|v| {
            self.shown == Some(v.opened)
                && v.talk
                    .as_ref()
                    .and_then(|t| t.speech.as_ref())
                    .is_some_and(|s| shown_subtitle(s.text.as_deref(), s.mode).is_some())
        })
    }

    /// Drop cached dialog/speech layouts so live Large Font Mode flips reload them next frame.
    pub fn reload_layouts(&mut self) {
        self.layouts = None;
    }

    /// Follows the snapshot (module note).
    pub fn follow(&mut self, view: Option<&NpcMenuView>) {
        let opened = view.map(|v| v.opened);
        if opened.is_none() {
            self.dismissed = None;
            self.dismissed_deferrals = None;
            self.chosen = None;
        } else if let Some(v) = view
            && self.dismissed == Some(v.opened)
            && self.dismissed_deferrals.is_some_and(|(o, d)| o == v.opened && v.close_deferrals != d)
        {
            // Owner reported a deferred/failed C->S 0x30 close write: restore the still-open server menu.
            self.dismissed = None;
            self.dismissed_deferrals = None;
        }
        self.shown = opened.filter(|o| Some(*o) != self.dismissed);
        if self.confirm.is_some() && (self.confirm != self.shown || view.is_some_and(|v| v.talk.is_some() || v.respec_at.is_none())) {
            self.confirm = None;
            self.confirm_drawn = false;
        }
        if self.quest_finished.first().is_some_and(|l| Some(l.opened) != opened) {
            self.quest_finished.clear();
        }
        if self.quest_current.is_some_and(|l| Some(l.opened) != self.shown) {
            self.quest_current = None;
            self.quest_lines.clear();
        }
        if self.shown.is_none() {
            self.quest_voice_stop();
            self.drawn = None;
            self.hover = DialogState::default();
        }
        // Talk keeps the server open: every Talk change (submenu, line, end, Back) allows the next choice.
        let talk = view.and_then(|v| v.talk.as_ref().map(|t| (v.opened, t.changes)));
        if talk != self.talk_seen {
            self.talk_seen = talk;
            self.chosen = None;
            self.hover = DialogState::default();
        }
    }

    pub fn block_input(&mut self, blocked: bool) {
        self.blocked = blocked;
    }

    /// Draw the offered type-0 quest line on the ordinary NPC speech panel before the menu.
    /// ui: `lines` are the offer's type-0 rows (`QuestLine::offered`). The held line stays until it is put
    /// away; then the next row not yet confirmed and not put away in this open follows (`npc_quest_text` note). A
    /// click on the text (not its scroll bar) advances like a free world click ([`Self::advance_quest`]). None:
    /// nothing drawn.
    pub fn draw_quest(&mut self, u: &mut Ui<'_>, lines: &[(QuestLine, bool)], view: Option<&NpcMenuView>) -> Option<QuestTextFrame> {
        self.quest_lines = lines.to_vec();
        let line = self.current_quest()?;
        if self.blocked || self.shown != Some(line.opened) || self.dismissed == Some(line.opened) {
            return None;
        }
        self.quest_current = Some(line);
        let text = crate::npc_menu_view::talk::quest_caption(line.text)?;
        self.load_layouts(u);
        let layout = self.layouts.as_ref()?.speech.as_ref()?;
        let start = u.top.quads.len();
        let drawn = panel::draw_speech(u, layout, QUEST_SPEECH_WIDGET, text, self.quest_seen != Some(line));
        self.quest_seen = Some(line);
        self.quest_voice(line);
        self.drawn = Some(drawn.rect);
        let frame = QuestTextFrame { line, quads: start..u.top.quads.len() };
        if u.input.pressed && drawn.rect.contains(u.input.cursor) {
            u.consumed = true;
            if !drawn.over_bar && !self.advance_quest(view) && !self.is_open() {
                return None;
            }
        } else if drawn.finished && !self.complete_quest_scroll(view) {
            return None;
        }
        Some(frame)
    }

    /// ui (ZIP 47d bug B: Warriv's and Akara's quest speech showed its text with no voice): a newly shown
    /// type-0 quest text starts its installed voice once, through the Quest Log replay voice
    /// (`item_sounds::quest_voice`: the string id's `vo.json` row -> `metadata-audio-vo.json` stem -> the one HD
    /// sounds.txt row, the NPC Talk rule). The same text of the same open (a fresh 0x27 serial) does not restart it.
    /// Closing the speech box stops the voice. Text Only is assumed to suppress speech, as in Talk.
    fn quest_voice(&mut self, line: QuestLine) {
        if self.quest_voiced.is_some_and(|v| same_text(&v, &line)) {
            return;
        }
        self.quest_voiced = Some(line);
        if !crate::item_sounds::npc_talk::npc_speech_audio() {
            return;
        }
        let stem = crate::npc_menu_view::talk::installed().and_then(|t| t.line_by_id(line.text)).and_then(|l| l.voice.clone());
        match stem {
            Some(stem) => crate::item_sounds::quest_voice::request(
                crate::item_sounds::quest_voice::QuestVoice::Start { key: format!("npc quest text {}", line.text), stem }),
            None => eprintln!("npc quest text {}: no unique installed voice, silent", line.text),
        }
    }

    /// ui: the shown quest text was put away or the interaction cancelled: its voice stops (module note).
    fn quest_voice_stop(&mut self) {
        if self.quest_voiced.take().is_some() {
            crate::item_sounds::quest_voice::request(crate::item_sounds::quest_voice::QuestVoice::Stop);
        }
    }

    /// ui: the held quest line if it is still offered and not put away, else the first offered row that
    /// is neither confirmed nor put away in this open.
    fn current_quest(&self) -> Option<QuestLine> {
        // A 0x31 reply can trigger a new 0x27 offer that
        // may no longer list the shown text. The shown line stays until it is put away, and a put-away text is not
        // shown again in this open, whatever the offer serial (`same_text`).
        let open = |l: &QuestLine| !self.quest_finished.iter().any(|f| same_text(f, l));
        self.quest_current
            .filter(|c| open(c))
            .or_else(|| self.quest_lines.iter().find(|(l, answered)| !answered && open(l)).map(|(l, _)| *l))
    }

    #[cfg(test)]
    pub(super) fn current_quest_for_test(&mut self, lines: &[(QuestLine, bool)]) -> Option<QuestLine> {
        self.quest_lines = lines.to_vec();
        let line = self.current_quest();
        self.quest_current = line;
        line
    }

    /// Whether dismissing the last type-0 speech line should reopen the NPC menu instead of closing the interaction.
    /// Always reopens the NPC talk menu after speech whenever the NPC has menu rows.
    fn reopen_menu_after_speech(&self, view: Option<&NpcMenuView>) -> bool {
        let Some(v) = view else { return false };
        (!v.rows.is_empty() || v.respec_at.is_some()) && !self.quest_finished.is_empty()
    }

    /// A mouse click (inside or outside the subtitle panel) dismisses the held type-0 speech line (the click is
    /// consumed). Returns true when the next frame will show another line. After the last line, keeps the
    /// interaction open so the NPC talk menu appears next (cancelling via client 0x30 only if the NPC has no rows).
    pub fn advance_quest(&mut self, view: Option<&NpcMenuView>) -> bool {
        match self.put_away_quest(true) {
            Some(true) => true,
            Some(false) => {
                if self.reopen_menu_after_speech(view) {
                    self.drawn = None;
                } else {
                    self.cancel(view);
                }
                false
            }
            None => false,
        }
    }

    /// Esc or Clear Screen while a type-0 speech line is shown: puts the line away and advances to any remaining line.
    /// After the last line, keeps the interaction open so the NPC talk menu appears next (cancelling via client 0x30
    /// only if the NPC has no menu rows). Returns true when the key was taken (a line was shown); the caller then
    /// closes nothing else.
    pub fn skip_quest_by_key(&mut self, view: Option<&NpcMenuView>) -> bool {
        if !self.quest_shown() {
            return false;
        }
        if self.put_away_quest(true) == Some(false) {
            if self.reopen_menu_after_speech(view) {
                self.drawn = None;
            } else {
                self.cancel(view);
            }
        }
        true
    }

    /// Natural end of the automatic scroll (`DialogMessage:ScrollingTextEnd`, classic `TEXT_UpdateScrollingText`
    /// calling `NPCMENU_OnScrollComplete(reason 0, dismissed 0)`): advances to the next unhandled type-0 line, or
    /// returns control to the NPC menu after the last line (cancelling only when the NPC has no menu rows).
    ///
    /// Returns true while the interaction remains open (so the caller waits one redraw before drawing the clean NPC
    /// menu instead of overlapping it with this frame's speech border); returns false when the interaction closed.
    pub fn complete_quest_scroll(&mut self, view: Option<&NpcMenuView>) -> bool {
        if !self.quest_shown() {
            return false;
        }
        match self.put_away_quest(false) {
            Some(true) => {
                // Another unhandled quest line follows on the next frame; stop the finished line's voice first.
                self.quest_voice_stop();
                true
            }
            Some(false) => {
                if view.is_none_or(|v| v.rows.is_empty() && v.respec_at.is_none()) {
                    self.cancel(view);
                    false
                } else {
                    self.drawn = None;
                    true
                }
            }
            None => false,
        }
    }

    /// Puts the held quest line away (optionally stopping its voice). Some(true): another line follows;
    /// Some(false): it was the last; None: no line was held.
    fn put_away_quest(&mut self, stop_voice: bool) -> Option<bool> {
        let line = self.quest_current.take()?;
        if stop_voice {
            self.quest_voice_stop();
        }
        if !self.quest_finished.contains(&line) {
            self.quest_finished.push(line);
        }
        Some(self.current_quest().is_some())
    }

    /// ui: whether a quest line is held on screen (the window routes a free world click to it).
    pub fn quest_shown(&self) -> bool {
        self.quest_current.is_some_and(|l| self.shown == Some(l.opened) && !self.blocked)
    }

    /// Whether the drawn quest line may still hand its 0x31 request over (once per line, while it is shown).
    pub fn may_publish_quest(&self, line: QuestLine) -> bool {
        !self.blocked && self.shown == Some(line.opened) && self.dismissed != Some(line.opened)
            && !self.quest_finished.iter().any(|f| same_text(f, &line)) && self.quest_published != Some(line)
    }

    pub fn quest_published(&mut self, line: QuestLine) {
        self.quest_published = Some(line);
    }

    /// Esc / Clear Screen: one cancel request per server open (nothing while a modal blocks it).
    pub fn cancel(&mut self, view: Option<&NpcMenuView>) {
        let Some(v) = view.filter(|v| self.shown == Some(v.opened) && !self.blocked) else { return };
        self.quest_voice_stop();
        self.requests.push(Action::NpcMenuCancel { npc: v.npc, opened: v.opened });
        self.dismissed = Some(v.opened);
        self.dismissed_deferrals = Some((v.opened, v.close_deferrals));
        self.shown = None;
        self.drawn = None;
        if crate::world_pointer::physical_press_trace_enabled() {
            use std::io::Write;
            let _ = writeln!(std::io::stderr().lock(),
                "move: npc menu local-cancel npc={} opened={}", v.npc, v.opened);
        }
    }

    /// The world click path asks the owner to start the interaction (client 0x13 after its re-check).
    pub fn interact(&mut self, npc: ActorKey) {
        self.requests.push(Action::InteractNpc { npc });
    }

    /// The drawn box contains `cursor` (the world click path skips it).
    pub fn covers(&self, cursor: [f32; 2]) -> bool {
        self.drawn.is_some_and(|b| b.contains(cursor))
    }

    /// The drawn rows: the entry and its installed text, in table order; rows without a text are logged once. None:
    /// Akara's respec row ([`NpcMenuView::respec_at`]).
    fn rows<'a>(&mut self, view: &'a NpcMenuView) -> Vec<(Option<&'a crate::npc_menu_view::NpcMenuRow>, String)> {
        let mut out = Vec::new();
        for (i, row) in view.rows.iter().enumerate() {
            if view.respec_at == Some(i) {
                self.push_respec(&mut out);
            }
            if row.entry == MenuEntry::IdentifyItems
                && let Some(cost) = view.identify_cost
                && let Some(template) = self.text(IDENTIFY_COST_TEXT_ID)
            {
                out.push((Some(row), strings::format(&template, &[&cost.to_string()])));
                continue;
            }
            if row.entry == MenuEntry::ResurrectMerc
                && let Some(label) = view.revive_quote.and_then(|quote| revive_text(quote, ClassicStrings::installed()))
            {
                out.push((Some(row), label));
                continue;
            }
            match self.texts.get(&row.string_id) {
                Some(t) => out.push((Some(row), t.clone())),
                None => {
                    if self.logged.insert(row.string_id) {
                        eprintln!("d2r-client presentation: NPC menu row {:?} (string id {}) has no installed text; not drawn", row.entry, row.string_id);
                    }
                }
            }
        }
        if view.respec_at.is_some_and(|i| i >= view.rows.len()) {
            self.push_respec(&mut out);
        }
        out
    }

    fn push_respec<'a>(&mut self, out: &mut Vec<(Option<&'a crate::npc_menu_view::NpcMenuRow>, String)>) {
        if let Some(text) = self.text(RESPEC_TEXT_ID) {
            out.push((None, text));
        }
    }

    /// The installed text of a town string id; a missing one is logged once.
    fn text(&mut self, id: u16) -> Option<String> {
        let text = self.texts.get(&id).cloned();
        if text.is_none() && self.logged.insert(id) {
            eprintln!("d2r-client presentation: NPC menu string id {id} has no installed text; not drawn");
        }
        text
    }

    /// The NPC's drawn name anchor of this frame ([`npc_name_anchor`]), which places the dialog (module note).
    pub fn set_npc_anchor(&mut self, anchor: Option<[f32; 2]>) {
        self.npc_anchor = anchor;
    }

    /// Draws the open menu; returns the available row the user clicked this frame.
    pub fn draw(&mut self, u: &mut Ui<'_>, view: Option<&NpcMenuView>) -> Option<MenuEntry> {
        let v = view.filter(|v| self.shown == Some(v.opened))?;
        if v.revive_waiting {
            let text = ClassicStrings::installed().key("TransactionResults1")?;
            self.dialog(u, v, &[DialogRow { text, enabled: false }]);
            return None;
        }
        if let Some(talk) = &v.talk {
            self.draw_talk(u, v, talk);
            return None;
        }
        if self.confirm == Some(v.opened) {
            self.draw_confirm(u, v);
            return None;
        }
        if std::mem::take(&mut self.confirm_back_sound) {
            self.back_sound(u);
        }
        let rows = self.rows(v);
        if rows.is_empty() {
            self.drawn = None;
            return None;
        }
        let cancel = self.texts.get(&MENU_CANCEL_STRING).cloned();
        if cancel.is_none() && self.logged.insert(MENU_CANCEL_STRING) {
            eprintln!("d2r-client presentation: NPC menu Cancel row (string id {MENU_CANCEL_STRING}) has no installed text; not drawn");
        }
        let mut list: Vec<DialogRow<'_>> =
            rows.iter().map(|(r, t)| DialogRow { text: t.as_str(), enabled: r.is_none_or(|r| r.available) }).collect();
        list.extend(cancel.as_deref().map(|text| DialogRow { text, enabled: true }));
        let index = self.dialog(u, v, &list)?;
        if index == rows.len() {
            self.cancel(Some(v));
            return None;
        }
        if self.chosen == Some(v.opened) {
            return None;
        }
        match rows.get(index)? {
            (Some(row), _) => row.available.then_some(row.entry),
            (None, _) => {
                self.open_confirm(v);
                None
            }
        }
    }

    /// Akara's respec confirmation replaces the menu.
    fn open_confirm(&mut self, v: &NpcMenuView) {
        if v.respec_at.is_some() && v.talk.is_none() && !self.blocked {
            self.confirm = Some(v.opened);
            self.confirm_drawn = false;
            self.hover = DialogState::default();
        }
    }

    /// True while Akara's respec confirmation dialog is actively replacing the menu for `view`.
    pub fn is_confirming(&self, view: Option<&NpcMenuView>) -> bool {
        self.confirm.is_some()
            && self.confirm == view.map(|v| v.opened)
            && self.confirm == self.shown
            && !self.blocked
            && view.is_some_and(|v| v.respec_at.is_some() && v.talk.is_none())
    }

    /// Enter / Escape handling for Akara's respec confirmation dialog. Escape always wins and returns to the
    /// main menu without closing the NPC interaction; Enter confirms once the dialog has been drawn.
    /// Returns true when the dialog consumed the key.
    pub fn confirm_key(&mut self, view: Option<&NpcMenuView>, enter: bool, escape: bool) -> bool {
        let Some(v) = view.filter(|_| self.is_confirming(view)) else {
            return false;
        };
        if escape {
            return self.back_from_confirm(Some(v));
        }
        if enter {
            if self.confirm_drawn {
                self.confirm_respec(v);
            }
            return true;
        }
        false
    }

    /// The respec confirm dialog: title 11168 "Reset Stat/Skill Points", then "ok" and "cancel" (module note).
    fn draw_confirm(&mut self, u: &mut Ui<'_>, v: &NpcMenuView) {
        let (Some(title), Some(ok), Some(cancel)) = (self.text(RESPEC_TEXT_ID), self.text(CONFIRM_OK_TEXT_ID), self.text(CONFIRM_CANCEL_TEXT_ID)) else {
            self.confirm = None;
            self.confirm_drawn = false;
            return;
        };
        let rows = [DialogRow { text: ok.as_str(), enabled: true }, DialogRow { text: cancel.as_str(), enabled: true }];
        self.load_layouts(u);
        let Some(l) = self.layouts.as_ref().and_then(|l| l.dialog.as_ref()) else {
            self.drawn = None;
            return;
        };
        let anchor = dialog_anchor(self.npc_anchor, [u.w, u.h], u.scale);
        let drawn = panel::draw_dialog(u, l, &mut self.hover, anchor, Some(title.as_str()), &rows, !self.blocked);
        self.drawn = drawn.map(|d| d.rect);
        self.confirm_drawn = drawn.is_some();
        let Some(d) = drawn.filter(|d| u.input.pressed && d.rect.contains(u.input.cursor)) else { return };
        u.consumed = true;
        match d.hovered.filter(|_| !self.blocked) {
            Some(0) => self.confirm_respec(v),
            Some(_) => {
                self.confirm = None;
                self.confirm_drawn = false;
                self.hover = DialogState::default();
                self.back_sound(u);
            }
            None => {}
        }
    }

    /// OK: the owner ends the interaction (client 0x30) and asks for the respec (client 0x38 action 0).
    fn confirm_respec(&mut self, v: &NpcMenuView) {
        self.confirm = None;
        self.confirm_drawn = false;
        if self.chosen == Some(v.opened) {
            return;
        }
        self.chosen = Some(v.opened);
        self.requests.push(Action::NpcRespec { npc: v.npc, opened: v.opened, talk_changes: v.talk_changes });
        self.quest_voice_stop();
        self.dismissed = Some(v.opened);
        self.dismissed_deferrals = Some((v.opened, v.close_deferrals));
        self.shown = None;
        self.drawn = None;
    }

    /// Esc returns from the respec confirmation to the menu.
    /// False when no confirm dialog is open.
    pub fn back_from_confirm(&mut self, view: Option<&NpcMenuView>) -> bool {
        if self.confirm.is_none() || self.confirm != view.map(|v| v.opened) || self.confirm != self.shown {
            return false;
        }
        self.confirm = None;
        self.confirm_drawn = false;
        self.confirm_back_sound = true;
        self.hover = DialogState::default();
        true
    }

    /// The confirm dialog's way back plays the hover sound of the layout (`cursor_pass`).
    fn back_sound(&self, u: &mut Ui<'_>) {
        if let Some(s) = self.layouts.as_ref().and_then(|l| l.dialog.as_ref()).and_then(|l| l.hover_sound.clone()) {
            u.sounds.push(s);
        }
    }

    /// Reads the installed layouts once (module note).
    fn load_layouts(&mut self, u: &Ui<'_>) {
        if self.layouts.is_some() {
            return;
        }
        let log = |what: &str, e: String| eprintln!("d2r-client presentation: NPC {what} layout not read ({e}); not drawn");
        self.layouts = Some(Layouts {
            dialog: DialogLayout::load(u.assets).map_err(|e| log("dialog", e)).ok(),
            speech: SpeechLayout::load(u.assets).map_err(|e| log("speech", e)).ok(),
        });
    }

    /// Draws the dialog with the title and `rows` (module note). Returns the hovered available row when the user
    /// pressed it this frame; a press inside the box is consumed even when a modal blocks the choice.
    fn dialog(&mut self, u: &mut Ui<'_>, v: &NpcMenuView, rows: &[DialogRow<'_>]) -> Option<usize> {
        self.load_layouts(u);
        let Some(l) = self.layouts.as_ref().and_then(|l| l.dialog.as_ref()) else {
            self.drawn = None;
            return None;
        };
        let anchor = dialog_anchor(self.npc_anchor, [u.w, u.h], u.scale);
        let drawn = panel::draw_dialog(u, l, &mut self.hover, anchor, v.title.as_deref(), rows, !self.blocked);
        self.drawn = drawn.map(|d| d.rect);
        let d = drawn?;
        if !u.input.pressed || !d.rect.contains(u.input.cursor) {
            return None;
        }
        u.consumed = true;
        if self.blocked {
            return None;
        }
        d.hovered
    }

    /// A clicked available row: one choice request per server open (module note).
    pub fn choose(&mut self, entry: MenuEntry, view: Option<&NpcMenuView>) {
        let Some(v) = view.filter(|v| self.shown == Some(v.opened) && self.chosen != Some(v.opened)) else { return };
        self.quest_voice_stop();
        if entry == MenuEntry::ResurrectMerc {
            if !self.blocked && v.talk.is_none()
                && let Some(ticket) = v.revive_ticket.filter(|_| !v.revive_waiting)
            {
                self.requests.push(Action::NpcRevive { npc: v.npc, opened: v.opened, talk_changes: v.talk_changes, ticket });
            }
            return;
        }
        if entry == MenuEntry::IdentifyItems && crate::wire::npc_rows::cain_identify_visibility_on() {
            // Retail keeps Cain's menu open and interactive (Talk / Cancel) after clicking Identify Items;
            // the Identify Items row itself disappears as soon as the server confirms all items identified.
            self.requests.push(Action::NpcMenuChoose {
                npc: v.npc, opened: v.opened, talk_changes: v.talk_changes, entry,
            });
            return;
        }
        self.chosen = Some(v.opened);
        self.requests.push(Action::NpcMenuChoose {
            npc: v.npc, opened: v.opened, talk_changes: v.talk_changes, entry,
        });
    }

    pub fn take_requests(&mut self) -> Vec<Action> {
        std::mem::take(&mut self.requests)
    }

    /// ui: only the queued cancels (client 0x30), so the window writes them before the frame's walk.
    pub fn take_cancels(&mut self) -> Vec<Action> {
        let (cancels, rest) = std::mem::take(&mut self.requests).into_iter().partition(|a| matches!(a, Action::NpcMenuCancel { .. }));
        self.requests = rest;
        cancels
    }

    /// The drawn Talk rows with their installed text; rows without one are logged once.
    fn talk_rows(&mut self, talk: &TalkView) -> Vec<(TalkRowView, String)> {
        let mut out = Vec::new();
        for row in &talk.rows {
            let found = self
                .texts
                .get(&row.string_id)
                .or_else(|| self.topic_texts.get(&row.string_id));
            match found {
                Some(t) => out.push((*row, t.clone())),
                None => {
                    if self.logged.insert(row.string_id) {
                        eprintln!("d2r-client presentation: Talk row {:?} (string id {}) has no menu text; not drawn", row.row, row.string_id);
                    }
                }
            }
        }
        out
    }

    /// The open Talk submenu or the said line's subtitle (module note).
    fn draw_talk(&mut self, u: &mut Ui<'_>, v: &NpcMenuView, talk: &TalkView) {
        if let Some(speech) = &talk.speech {
            self.load_layouts(u);
            let line = (v.opened, talk.changes);
            let fresh = self.speech_seen != Some(line);
            self.speech_seen = Some(line);
            let Some(text) = shown_subtitle(speech.text.as_deref(), speech.mode) else {
                if speech.text.is_none() && self.logged_lines.insert(speech.key) {
                    eprintln!("d2r-client presentation: the line {} has no installed subtitle; its voice owns completion", speech.key);
                }
                self.drawn = None;
                return;
            };
            let Some(l) = self.layouts.as_ref().and_then(|l| l.speech.as_ref()) else {
                // no installed speech panel (logged once at load): the line cannot be shown and ends at once
                self.drawn = None;
                self.end_line(v);
                return;
            };
            let drawn = panel::draw_speech(u, l, SPEECH_WIDGET, text, fresh);
            self.drawn = Some(drawn.rect);
            if u.input.pressed && drawn.rect.contains(u.input.cursor) {
                u.consumed = true;
                if !self.blocked && !drawn.over_bar {
                    self.end_line(v);
                }
            } else if drawn.finished && !self.blocked {
                self.end_line(v);
            }
            return;
        }
        self.speech_seen = None;
        let rows = self.talk_rows(talk);
        if rows.is_empty() {
            self.drawn = None;
            return;
        }
        let list: Vec<DialogRow<'_>> = rows.iter().map(|(r, t)| DialogRow { text: t.as_str(), enabled: r.available }).collect();
        if let Some((row, _)) = self.dialog(u, v, &list).and_then(|i| rows.get(i)) {
            self.choose_talk(*row, v);
        }
    }

    /// A clicked Talk row: one request per Talk state (module note); unavailable rows and a modal send nothing.
    fn choose_talk(&mut self, row: TalkRowView, v: &NpcMenuView) {
        if !row.available || self.blocked || self.chosen == Some(v.opened) || v.talk.as_ref().is_none_or(|t| t.speech.is_some()) {
            return;
        }
        self.chosen = Some(v.opened);
        self.requests.push(Action::NpcTalkChoose {
            npc: v.npc, opened: v.opened, talk_changes: v.talk_changes, row: row.row,
        });
    }

    /// A free click outside an active Talk subtitle ends the line (`NpcTalkDone`, once per line) and returns
    /// to the Talk submenu without cancelling the NPC interaction. Returns true when a shown subtitle took the click.
    pub fn dismiss_talk_speech(&mut self, view: Option<&NpcMenuView>) -> bool {
        if self.blocked || !self.is_speaking(view) {
            return false;
        }
        let Some(v) = view else { return false };
        self.end_line(v);
        self.drawn = None;
        true
    }

    /// The said line ends: one `NpcTalkDone` per line.
    fn end_line(&mut self, v: &NpcMenuView) {
        let Some(talk) = v.talk.as_ref().filter(|t| t.speech.is_some()) else { return };
        let line = (v.opened, talk.changes);
        if self.ended != Some(line) {
            self.ended = Some(line);
            self.requests.push(Action::NpcTalkDone {
                npc: v.npc, opened: v.opened, talk_changes: v.talk_changes,
            });
        }
    }

    /// Screen centres of visible NPC menu / Talk rows or speech box.
    pub fn row_centres(&mut self, u: &Ui<'_>, view: Option<&NpcMenuView>) -> Vec<(String, [f32; 2])> {
        let Some(v) = view.filter(|v| self.shown == Some(v.opened)) else { return Vec::new() };
        let Some(b) = self.drawn else { return Vec::new() };
        if let Some(talk) = &v.talk {
            if talk.speech.is_some() {
                return vec![("npc:speech".into(), [b.x + b.w * 0.5, b.y + b.h * 0.5])];
            }
            let rows = self.talk_rows(talk);
            let Some(l) = self.layouts.as_ref().and_then(|l| l.dialog.as_ref()) else { return Vec::new() };
            let line_h = u.line_h(&l.list);
            let gap = u.px(l.entry_gap);
            let pad_top = u.px(l.padding[1]);
            let first_row_top = b.y + pad_top + if v.title.is_some() { line_h + gap } else { 0. };
            let cx = b.x + b.w * 0.5;
            return rows
                .iter()
                .enumerate()
                .map(|(i, (r, _))| {
                    let key = match r.row {
                        d2_gs::npc_menu::talk::TalkRow::Introduction => "npc:intro".to_string(),
                        d2_gs::npc_menu::talk::TalkRow::Gossip => "npc:gossip".to_string(),
                        d2_gs::npc_menu::talk::TalkRow::Topic(id) => format!("npc:topic:{id}"),
                        d2_gs::npc_menu::talk::TalkRow::Back => "npc:back".to_string(),
                    };
                    (key, [cx, first_row_top + i as f32 * (line_h + gap) + line_h * 0.5])
                })
                .collect();
        }
        if self.confirm == Some(v.opened) {
            let Some(l) = self.layouts.as_ref().and_then(|l| l.dialog.as_ref()) else { return Vec::new() };
            let line_h = u.line_h(&l.list);
            let gap = u.px(l.entry_gap);
            let pad_top = u.px(l.padding[1]);
            // Respec confirm always draws a title ("Reset Stat/Skill Points") above "ok" and "cancel".
            let first_row_top = b.y + pad_top + line_h + gap;
            let cx = b.x + b.w * 0.5;
            return vec![
                ("npc:confirm_ok".to_string(), [cx, first_row_top + line_h * 0.5]),
                ("npc:confirm_cancel".to_string(), [cx, first_row_top + (line_h + gap) + line_h * 0.5]),
            ];
        }
        let rows = self.rows(v);
        let Some(l) = self.layouts.as_ref().and_then(|l| l.dialog.as_ref()) else { return Vec::new() };
        let line_h = u.line_h(&l.list);
        let gap = u.px(l.entry_gap);
        let pad_top = u.px(l.padding[1]);
        let first_row_top = b.y + pad_top + if v.title.is_some() { line_h + gap } else { 0. };
        let cx = b.x + b.w * 0.5;
        rows.iter()
            .enumerate()
            .map(|(i, (r, _))| {
                let at = [cx, first_row_top + i as f32 * (line_h + gap) + line_h * 0.5];
                let Some(r) = r else { return ("npc:respec".to_string(), at) };
                let key = match r.entry {
                    MenuEntry::Talk => "npc:talk".to_string(),
                    MenuEntry::Trade => "npc:trade".to_string(),
                    MenuEntry::TradeRepair => "npc:trade_repair".to_string(),
                    MenuEntry::Gamble => "npc:gamble".to_string(),
                    MenuEntry::Hire => "npc:hire".to_string(),
                    MenuEntry::IdentifyItems => "npc:identify".to_string(),
                    MenuEntry::ResurrectMerc => "npc:revive".to_string(),
                    other => format!("npc:row:{other:?}"),
                };
                (key, at)
            })
            .collect()
    }
}

/// The same quest text of the same NPC open (the 0x27 offer serial left out).
fn same_text(a: &QuestLine, b: &QuestLine) -> bool {
    a.actor == b.actor && a.opened == b.opened && a.text == b.text
}

#[cfg(test)]
mod tests {
    //! AUTHORED views, strings and candidates (no game data): the requests the menu hands to the game state owner.
    use super::*;
    use crate::npc_menu_view::NpcMenuRow;
    use crate::npc_pick::TownNpc;
    use crate::stash_pick::ObjectKey;
    use d2r_ui::monster_target::PickCandidate;
    use d2_gs::monsters::ServerUnitId;

    #[test]
    fn town_hover_uses_current_drawn_actor_and_keeps_hostile_status() {
        use crate::presentation::{TargetRank, TargetView};
        use crate::world_pointer::{frame_target, PointerUnit};

        let key = |id, spawn| ActorKey { id: ServerUnitId(id), spawn };
        let npc = key(200, 1);
        let hostile = key(201, 1);
        let recycled = key(200, 2);
        let cursor = [102., 115.];
        let posed_hit = Rect::new(cursor[0], cursor[1], 1., 1.);
        let candidate = |key, depth| PickCandidate { key, rect: posed_hit, depth, selectable: true };
        let unit = |key, name: &str| PointerUnit {
            key, depth: 0., hoverable: true, corpse: false, allied_pet: false, owned_pet_assignment: None, pet: false, interact: key == npc,
            title: Some(TargetView { name: name.into(), life: 0.5, rank: TargetRank::Normal, corpse: false, descriptor: None, immunity_masks: [0; 3] }),
        };
        let mut pointer = PointerSnapshot {
            units: vec![unit(npc, "Akara"), unit(hostile, "Hostile"), unit(recycled, "Replacement")],
            ..Default::default()
        };
        let mut town = TownNpcList { npcs: vec![TownNpc {
            key: npc, guid: 200, class: 148, title: Some("Akara".into()),
            menu: d2_gs::npc_menu::menu_of(148).unwrap(),
        }] };
        let mut picks = WorldPicks { monsters: vec![candidate(npc, 1.)], objects: Vec::new() };
        let hover = |pointer: &PointerSnapshot, picks: &WorldPicks, covered: &[Rect], town: &TownNpcList| {
            hovered_town_npc(pointer, picks, town, cursor, covered).map(|npc| npc.key)
        };
        let status = |pointer: &PointerSnapshot, picks: &WorldPicks| {
            frame_target(Some(pointer), Some(picks), Some(cursor), &[], None).map(|target| target.name)
        };

        assert_eq!(status(&pointer, &picks).as_deref(), Some("Akara"), "the old bar accepts a confirmed NPC");
        assert_eq!(hover(&pointer, &picks, &[], &town), Some(npc));
        let drawn = [(1u64 << 32 | 200, [88., 66., 24., 70.])];
        assert_eq!(hover_actor_bounds(&drawn, npc), Some(Rect::new(88., 66., 24., 70.)));
        let second_pose = [(1u64 << 32 | 200, [82., 61., 28., 77.])];
        assert_eq!(hover_actor_bounds(&second_pose, npc), Some(Rect::new(82., 61., 28., 77.)));
        assert_eq!(hover_actor_bounds(&drawn, recycled), None);
        assert_eq!(hover_actor_bounds(&[(drawn[0].0, [0., f32::NAN, 1., 1.])], npc), None);
        // The classic name anchor wins over the body rect; the label's bottom edge sits on it, centred.
        let anchors = [(1u64 << 32 | 200, [100., 40.])];
        assert_eq!(hover_name_anchor(&anchors, npc), Some(Rect::new(100., 40., 0., 0.)));
        assert_eq!(hover_name_anchor(&anchors, recycled), None);
        assert_eq!(hover_name_anchor(&[(anchors[0].0, [f32::NAN, 40.])], npc), None);
        let label = d2r_ui::item_tooltip::place(Rect::new(100., 40., 0., 0.), 60., 1, 16., [4., 2., 4., 2.], 1920., 1080.);
        assert_eq!((label.x + label.w * 0.5, label.y + label.h), (100., 40.));
        assert_eq!(hover(&pointer, &picks, &[posed_hit], &town), None);

        town.npcs[0].title = None;
        assert_eq!(hover(&pointer, &picks, &[], &town), Some(npc), "missing localization still suppresses the bar");

        picks.monsters.push(candidate(hostile, 2.));
        assert_eq!(hover(&pointer, &picks, &[], &town), None);
        assert_eq!(status(&pointer, &picks).as_deref(), Some("Hostile"));
        pointer.units[1].hoverable = false;
        assert_eq!(hover(&pointer, &picks, &[], &town), Some(npc));
        picks.monsters.pop();
        picks.objects.push(PickCandidate {
            key: ObjectKey { guid: 9, generation: 1 }, rect: posed_hit, depth: 1., selectable: true,
        });
        assert_eq!(hover(&pointer, &picks, &[], &town), None, "an object drawn last at equal depth wins");
        assert_eq!(status(&pointer, &picks), None);
        picks.objects.clear();

        pointer.units.remove(0);
        assert_eq!(hover(&pointer, &picks, &[], &town), None);
        assert_eq!(status(&pointer, &picks), None, "a stale drawn generation clears the bar");
        picks.monsters[0].key = recycled;
        assert_eq!(hover(&pointer, &picks, &[], &town), None);
        assert_eq!(status(&pointer, &picks).as_deref(), Some("Replacement"));
    }

    fn gheed(opened: u32) -> NpcMenuView {
        // The classic table rows of class 147 (`npc_menu::NPC_MENUS`): Talk, Trade, Gamble.
        let row = |entry: MenuEntry, available| NpcMenuRow { entry, string_id: entry.string_id(), available };
        NpcMenuView {
            npc: 200,
            class: 147,
            title: None,
            talk: None,
            revive_ticket: None,
            revive_quote: None,
            revive_waiting: false,
            opened,
            talk_changes: 0,
            rows: vec![row(MenuEntry::Talk, false), row(MenuEntry::Trade, true), row(MenuEntry::Gamble, true)],
            close_deferrals: 0,
            respec_at: None,
            identify_cost: None,
        }
    }

    #[test]
    fn a_cancel_asks_once_per_open_and_a_new_open_shows_again() {
        let mut p = NpcMenuPresenter::default();
        let v = gheed(1);
        p.follow(Some(&v));
        assert!(p.is_open());
        p.cancel(Some(&v));
        p.cancel(Some(&v));
        assert_eq!(p.take_requests(), vec![Action::NpcMenuCancel { npc: 200, opened: 1 }]);
        p.follow(Some(&v));
        assert!(!p.is_open(), "cancelled until the next open");
        p.follow(Some(&gheed(2)));
        assert!(p.is_open());
        p.block_input(true);
        p.cancel(Some(&gheed(2)));
        assert!(p.is_open() && p.take_requests().is_empty(), "the modal keeps it");
        p.follow(None);
        assert!(!p.is_open());
    }

    #[test]
    fn the_cancel_is_taken_apart_for_the_walk_frame() {
        let mut p = NpcMenuPresenter::default();
        let v = gheed(5);
        p.follow(Some(&v));
        p.choose(MenuEntry::Gamble, Some(&v));
        p.cancel(Some(&v));
        assert_eq!(p.take_cancels(), vec![Action::NpcMenuCancel { npc: 200, opened: 5 }]);
        assert_eq!(p.take_requests(), vec![Action::NpcMenuChoose { npc: 200, opened: 5, talk_changes: 0, entry: MenuEntry::Gamble }]);
        assert!(p.take_cancels().is_empty());
    }

    #[test]
    fn a_shown_quest_line_survives_a_new_offer_until_put_away() {
        use crate::monster_view::ActorKey;
        let view = akara(7);
        let actor = ActorKey { id: ServerUnitId(view.npc), spawn: 1 };
        let line = |offer, text| QuestLine { actor, opened: view.opened, offer, text };
        let mut p = NpcMenuPresenter::default();
        p.follow(Some(&view));
        assert!(!p.advance_quest(Some(&view)), "a skip without speech does nothing");
        assert!(p.is_open() && p.take_requests().is_empty());
        assert_eq!(p.current_quest_for_test(&[(line(1, 64), false), (line(1, 12), false)]), Some(line(1, 64)));
        // The server answers the 0x31 with offer 2, which no longer lists 64: 64 stays until a click.
        assert_eq!(p.current_quest_for_test(&[(line(2, 12), false)]), Some(line(1, 64)));
        assert!(p.advance_quest(Some(&view)), "another unhandled line follows");
        assert!(p.is_open() && p.take_requests().is_empty());
        assert_eq!(p.current_quest_for_test(&[(line(2, 64), false), (line(2, 12), false)]), Some(line(2, 12)), "64 is put away");
        // Skipping the final line reopens Akara's menu (she has menu rows); a bare NPC with no rows closes once.
        assert!(!p.advance_quest(Some(&view)));
        p.follow(Some(&view));
        assert!(p.is_open() && !p.quest_shown());
        assert!(!p.advance_quest(Some(&view)));
        assert!(p.take_requests().is_empty());
        let bare = NpcMenuView { rows: Vec::new(), respec_at: None, ..akara(8) };
        let bare_line = |offer, text| QuestLine { actor, opened: bare.opened, offer, text };
        p.follow(Some(&bare));
        assert_eq!(p.current_quest_for_test(&[(bare_line(1, 64), false)]), Some(bare_line(1, 64)));
        assert!(!p.advance_quest(Some(&bare)));
        p.follow(Some(&bare));
        assert!(!p.is_open() && !p.quest_shown());
        assert_eq!(p.take_requests(), [Action::NpcMenuCancel { npc: bare.npc, opened: bare.opened }]);
        p.follow(Some(&akara(9)));
        assert!(p.is_open());
    }

    /// Retail D2R type-0 speech dismissal rule:
    /// - Quest speech (e.g. Akara's Den of Evil 64, alone or paired with her intro 11/12): Esc / Clear Screen
    ///   and clicks advance through earlier lines, then close the interaction (0x30) after the last line without
    ///   reopening the NPC menu.
    /// - First-meeting NPC introduction speech (e.g. Warriv 0/1, Kashya 24/25): Esc / Clear Screen and clicks
    ///   (including clicks outside the subtitle window) reopen the NPC menu afterwards without sending 0x30.
    #[test]
    fn key_and_click_dismiss_close_after_quest_speech_and_reopen_after_npc_intro() {
        use crate::monster_view::ActorKey;
        let talk_only = |class: u16, npc: u32, opened: u32| NpcMenuView {
            npc,
            class,
            rows: vec![NpcMenuRow { entry: MenuEntry::Talk, string_id: MenuEntry::Talk.string_id(), available: true }],
            respec_at: None,
            ..gheed(opened)
        };

        // 1. Akara initial quest speech (Sorceress pair [12, 64] and non-Sorceress pair [64, 11]):
        //    Esc advances line 1 -> line 2, then reopens the NPC talk menu.
        for (opened, pair) in [(7, [12u16, 64]), (8, [64, 11])] {
            let view = akara(opened);
            let actor = ActorKey { id: ServerUnitId(view.npc), spawn: 1 };
            let line = |offer, text| QuestLine { actor, opened: view.opened, offer, text };
            let mut p = NpcMenuPresenter::default();
            p.follow(Some(&view));
            assert!(!p.skip_quest_by_key(Some(&view)), "no speech: key not taken");
            assert_eq!(p.current_quest_for_test(&[(line(1, pair[0]), false), (line(1, pair[1]), false)]), Some(line(1, pair[0])));
            assert!(p.skip_quest_by_key(Some(&view)), "first line put away");
            assert!(p.is_open() && p.take_requests().is_empty() && p.take_cancels().is_empty());
            assert_eq!(p.current_quest_for_test(&[(line(2, pair[0]), false), (line(2, pair[1]), false)]), Some(line(2, pair[1])));
            assert!(p.skip_quest_by_key(Some(&view)), "last line reopens talk menu");
            p.follow(Some(&view));
            assert!(p.is_open() && !p.quest_shown(), "Akara speech must reopen talk menu");
            assert!(p.take_requests().is_empty() && p.take_cancels().is_empty());
        }

        // 2. Akara quest speech (Den of Evil 64 / Den reward 76): outside click & Esc both reopen talk menu.
        for (opened, text, by_key) in [(9, 64u16, true), (10, 64, false), (11, 76, true), (12, 76, false)] {
            let view = akara(opened);
            let actor = ActorKey { id: ServerUnitId(view.npc), spawn: 1 };
            let only = QuestLine { actor, opened: view.opened, offer: 1, text };
            let mut p = NpcMenuPresenter::default();
            p.follow(Some(&view));
            assert_eq!(p.current_quest_for_test(&[(only, false)]), Some(only));
            if by_key {
                assert!(p.skip_quest_by_key(Some(&view)));
            } else {
                assert!(!p.advance_quest(Some(&view)));
            }
            p.follow(Some(&view));
            assert!(p.is_open() && !p.quest_shown(), "quest text {text} (by_key={by_key}) must reopen menu");
            assert!(p.take_requests().is_empty() && p.take_cancels().is_empty());
        }

        // 3. Warriv (155: 0/1) & Kashya (150: 24/25) first-meeting intros:
        //    Esc AND outside-subtitle click both reopen the NPC talk menu without sending 0x30.
        for (i, &(class, npc, text, by_key)) in [
            (155u16, 210u32, 0u16, true),   // Warriv default intro + Esc
            (155, 210, 0, false),           // Warriv default intro + outside click
            (155, 210, 1, true),            // Warriv Paladin intro + Esc
            (155, 210, 1, false),           // Warriv Paladin intro + outside click
            (150, 211, 24, true),           // Kashya default intro + Esc
            (150, 211, 24, false),          // Kashya default intro + outside click
            (150, 211, 25, true),           // Kashya Amazon intro + Esc
            (150, 211, 25, false),          // Kashya Amazon intro + outside click
        ].iter().enumerate() {
            let view = talk_only(class, npc, 20 + i as u32);
            let actor = ActorKey { id: ServerUnitId(view.npc), spawn: 1 };
            let intro = QuestLine { actor, opened: view.opened, offer: 1, text };
            let mut p = NpcMenuPresenter::default();
            p.follow(Some(&view));
            p.drawn = Some(Rect::new(560., 40., 800., 345.));
            assert_eq!(p.current_quest_for_test(&[(intro, false)]), Some(intro));
            if by_key {
                assert!(p.skip_quest_by_key(Some(&view)), "Esc taken by intro speech");
            } else {
                assert!(!p.advance_quest(Some(&view)), "outside click puts away last intro line");
            }
            p.follow(Some(&view));
            assert!(p.is_open() && !p.quest_shown(), "class {class} text {text} (by_key={by_key}) must reopen menu");
            assert!(p.drawn.is_none(), "stale speech panel rect cleared before menu draws");
            assert!(p.take_requests().is_empty() && p.take_cancels().is_empty(), "no 0x30 on intro menu reopen");
            assert_eq!(p.current_quest_for_test(&[(QuestLine { offer: 2, ..intro }, true)]), None);
            // A subsequent Esc with no speech shown cancels the reopened menu normally.
            assert!(!p.skip_quest_by_key(Some(&view)));
            p.cancel(Some(&view));
            assert_eq!(p.take_requests(), [Action::NpcMenuCancel { npc: view.npc, opened: view.opened }]);
        }

        // 4. An NPC with no menu rows closes cleanly even after an intro line.
        let bare = NpcMenuView { rows: Vec::new(), respec_at: None, ..talk_only(150, 211, 40) };
        let actor = ActorKey { id: ServerUnitId(bare.npc), spawn: 1 };
        let only = QuestLine { actor, opened: bare.opened, offer: 1, text: 24 };
        let mut p = NpcMenuPresenter::default();
        p.follow(Some(&bare));
        assert_eq!(p.current_quest_for_test(&[(only, false)]), Some(only));
        assert!(p.skip_quest_by_key(Some(&bare)));
        assert_eq!(p.take_requests(), [Action::NpcMenuCancel { npc: bare.npc, opened: bare.opened }]);
        p.follow(Some(&bare));
        assert!(!p.is_open());
    }

    #[test]
    fn a_choice_is_sent_once_per_open() {
        let mut p = NpcMenuPresenter::default();
        let v = gheed(3);
        p.follow(Some(&v));
        p.choose(MenuEntry::Gamble, Some(&v));
        p.choose(MenuEntry::Trade, Some(&v));
        assert_eq!(p.take_requests(), vec![Action::NpcMenuChoose { npc: 200, opened: 3, talk_changes: 0, entry: MenuEntry::Gamble }]);
        p.follow(None);
        let v = gheed(4);
        p.follow(Some(&v));
        p.choose(MenuEntry::Trade, Some(&v));
        assert_eq!(p.take_requests(), vec![Action::NpcMenuChoose { npc: 200, opened: 4, talk_changes: 0, entry: MenuEntry::Trade }]);
    }

    #[test]
    fn row_texts_keep_only_menu_ids_by_their_numeric_id() {
        // 0x0D44 = 3396 (Trade), 0x0D46 = 3398 (Gamble); 5 is no menu id; the BOM is skipped.
        let json = "\u{feff}[{\"id\":3396,\"Key\":\"a\",\"enUS\":\"Trade\"},{\"id\":3398,\"Key\":\"b\",\"enUS\":\"Gam\\nble\"},{\"id\":5,\"Key\":\"c\",\"enUS\":\"x\"},{\"Key\":\"d\",\"enUS\":\"y\"}]";
        let t = menu_texts(json.as_bytes()).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!((t[&0x0D44].as_str(), t[&0x0D46].as_str()), ("Trade", "Gam ble"));
        assert!(menu_texts(b"{}").is_err());
        let p = NpcMenuPresenter::load(|rel| if rel == MENU_STRINGS[0] { Ok(json.as_bytes().to_vec()) } else { Err("absent".into()) });
        assert_eq!(p.texts.len(), 2, "one file read, the other logged");
    }

    #[test]
    fn the_world_click_talks_only_to_a_drawn_talkable_monster() {
        let key = |id| ActorKey { id: ServerUnitId(id), spawn: 1 };
        let monster = |id, x| PickCandidate { key: key(id), rect: Rect::new(x, 0., 10., 10.), depth: 1., selectable: true };
        let object = PickCandidate { key: ObjectKey { guid: 9, generation: 1 }, rect: Rect::new(40., 0., 10., 10.), depth: 1., selectable: true };
        let picks = WorldPicks { monsters: vec![monster(200, 0.), monster(201, 20.)], objects: vec![object] };
        let menu = d2_gs::npc_menu::menu_of(147).unwrap();
        let town = TownNpcList { npcs: vec![TownNpc { key: key(200), guid: 200, class: 147, title: None, menu }] };
        assert_eq!(talk_target(&picks, &town, [5., 5.]), Some(key(200)));
        assert_eq!(talk_target(&picks, &town, [25., 5.]), None, "not an identified town NPC: its owner's path");
        assert_eq!(talk_target(&picks, &town, [45., 5.]), None, "an object: its owner's");
        assert_eq!(talk_target(&picks, &town, [70., 5.]), None, "nothing drawn there");
        assert_eq!(talk_target(&WorldPicks::default(), &town, [5., 5.]), None, "no candidates: nothing is picked");
        let stale = TownNpcList { npcs: vec![TownNpc { key: ActorKey { id: ServerUnitId(200), spawn: 2 }, guid: 200, class: 147, title: None, menu }] };
        assert_eq!(talk_target(&picks, &stale, [5., 5.]), None, "another spawn of the GUID is another instance");
    }

    #[test]
    fn talk_rows_choose_once_per_talk_state_and_each_line_ends_once() {
        use crate::npc_menu_view::talk::{SpeechView, TalkView};
        use d2_gs::npc_menu::talk::{SpeechKind, TalkRow};
        let row = |row: TalkRow| TalkRowView { row, string_id: row.string_id(), available: row.available() };
        let rows = vec![row(TalkRow::Introduction), row(TalkRow::Gossip), row(TalkRow::Topic(64)), row(TalkRow::Back)];
        let with_talk = |changes: u32, speech: Option<SpeechView>| NpcMenuView {
            talk: Some(TalkView { rows: rows.clone(), speech, changes }),
            talk_changes: changes,
            ..gheed(5)
        };
        let mut p = NpcMenuPresenter::default();
        // the Talk row of the menu, then the submenu allows one more choice
        let menu = gheed(5);
        p.follow(Some(&menu));
        p.choose(MenuEntry::Talk, Some(&menu));
        let submenu = with_talk(1, None);
        p.follow(Some(&submenu));
        p.choose_talk(row(TalkRow::Topic(64)), &submenu);
        p.choose_talk(row(TalkRow::Gossip), &submenu);
        p.choose_talk(row(TalkRow::Back), &submenu);
        assert_eq!(
            p.take_requests(),
            vec![Action::NpcMenuChoose { npc: 200, opened: 5, talk_changes: 0, entry: MenuEntry::Talk }, Action::NpcTalkChoose { npc: 200, opened: 5, talk_changes: 1, row: TalkRow::Gossip }]
        );
        // the line: no choice, one end
        let line = SpeechView { mode: Default::default(), kind: SpeechKind::Gossip, string: 13, key: "AkaraGossip1", text: Some("x".into()), voice: None };
        let said = with_talk(2, Some(line.clone()));
        p.follow(Some(&said));
        p.choose_talk(row(TalkRow::Back), &said);
        p.end_line(&said);
        p.end_line(&said);
        assert_eq!(p.take_requests(), vec![Action::NpcTalkDone { npc: 200, opened: 5, talk_changes: 2 }]);
        // the same line again is a new Talk state and ends again
        let again = with_talk(4, Some(line));
        p.follow(Some(&with_talk(3, None)));
        p.follow(Some(&again));
        p.end_line(&again);
        assert_eq!(p.take_requests(), vec![Action::NpcTalkDone { npc: 200, opened: 5, talk_changes: 4 }]);
        // Back closes the submenu: the menu allows a store choice in the same open
        p.follow(Some(&with_talk(5, None)));
        p.choose_talk(row(TalkRow::Back), &with_talk(5, None));
        let main_again = NpcMenuView { talk_changes: 6, ..gheed(5) };
        p.follow(Some(&main_again));
        p.choose(MenuEntry::Trade, Some(&main_again));
        assert_eq!(
            p.take_requests(),
            vec![Action::NpcTalkChoose { npc: 200, opened: 5, talk_changes: 5, row: TalkRow::Back }, Action::NpcMenuChoose { npc: 200, opened: 5, talk_changes: 6, entry: MenuEntry::Trade }]
        );
        // a modal blocks the rows
        p.follow(Some(&with_talk(6, None)));
        p.block_input(true);
        p.choose_talk(row(TalkRow::Gossip), &with_talk(6, None));
        assert!(p.take_requests().is_empty());
    }

    #[test]
    fn drawn_npc_menu_retires_queued_talk_and_quest_text_when_its_spawn_is_lost() {
        use crate::npc_pick::{TownNpcMenu, TownNpcViews};
        use crate::world::ClientWorld;
        use crate::world_pointer::{HeldInteraction, NpcPress, ordinary_target};
        use d2_gs::area_state::TownLevels;
        use d2_gs::d2gs::{Position, WorldEvent, decode_world};
        use d2_gs::monsters::{Life128, MonsterAssign, MonsterClassId, MonsterPacket, mode};
        use d2_gs::npc_menu::talk::TalkRow;
        use d2_gs::npc_menu::{NpcInfo, NpcMenuSession, UNIT_MONSTER};
        use std::sync::Arc;
        use std::time::Instant;

        let decode = |bytes: &[u8]| {
            let (event, consumed) = decode_world(bytes).unwrap().unwrap();
            assert_eq!(consumed, bytes.len());
            event
        };
        let guid = ServerUnitId(7);
        let assign = WorldEvent::Monster(MonsterPacket::Assign(MonsterAssign {
            id: guid,
            class: MonsterClassId(148),
            position: Position { x: 5000, y: 5100 },
            life: Life128(128),
            bits: vec![mode::NEUTRAL],
        }));
        let town = decode(&[0x07, 10, 0, 7, 0, 1]);
        let load = WorldEvent::ActLoaded { act: 0, area: 1, seed: 1 };
        let remove = decode(&[0x0a, UNIT_MONSTER, 7, 0, 0, 0]);
        let leave_town = decode(&[0x07, 12, 0, 7, 0, 2]);
        let reply = |message| {
            let mut messages = [(0, 0); 8];
            messages[0] = (2, message);
            match decode(&NpcInfo { unit_type: UNIT_MONSTER, guid: guid.0, count: 1, messages }.encode()) {
                WorldEvent::NpcInfo(info) => info,
                event => panic!("expected NPC info, got {event:?}"),
            }
        };

        for (reason, loss) in [
            ("removed", &remove),
            ("reassigned without removal", &assign),
            ("left confirmed town", &leave_town),
            ("act load", &load),
        ] {
            let mut world = ClientWorld::new("Sage");
            let levels = b"Name\tId\nAct 1 - Town\t1\nAct 1 - Wilderness 1\t2\n";
            let acts = b"act\ttown\n0\tAct 1 - Town\n";
            world.towns = Some(Arc::new(TownLevels::from_tables(acts, levels).unwrap()));
            for event in [&load, &town, &assign] {
                world.apply(event);
            }
            let mut views = TownNpcViews::default();
            let live = views.publish(&world);
            let key = live.npcs[0].key;
            let frame = WorldPicks {
                monsters: vec![PickCandidate { key, rect: Rect::new(0., 0., 10., 10.), depth: 1., selectable: true }],
                objects: Vec::new(),
            };
            let cursor = Some([5., 5.]);
            let Some(WorldPick::Monster(target)) = ordinary_target(&frame, &live, cursor) else {
                panic!("the drawn NPC must win the ordinary press");
            };
            let mut presenter = NpcMenuPresenter::default();
            presenter.interact(target);
            let [Action::InteractNpc { npc }]: [Action; 1] = presenter.take_requests().try_into().unwrap() else {
                panic!("the presenter must queue one NPC interaction");
            };
            let mut press = NpcPress::default();
            let mut bound = TownNpcMenu::default();
            let mut menu = NpcMenuSession::new();
            menu.enable_talk(true);
            let free = HeldInteraction::default();
            let busy = HeldInteraction { menu: true, ..free };
            let mut sent = Vec::new();
            press.send(&world, npc, free, Instant::now(), |cmd| cmd.write(&mut sent)).unwrap();
            assert_eq!(sent, [0x13, 1, 0, 0, 0, 7, 0, 0, 0]);
            assert!(bound.on_info(&mut press, &mut world, &menu, &reply(64), free));
            assert!(menu.open().is_none() && world.quest_texts.offer().is_none());
            sent.clear();
            let committed = bound.flush_init(&mut world, &mut menu, free, |npc| {
                d2_gs::npc_menu::NpcCommand::Init { npc }.write(&mut sent)?;
                Ok(true)
            }).unwrap();
            assert_eq!(committed, Some(guid.0));
            assert_eq!(sent, [0x2f, 1, 0, 0, 0, 7, 0, 0, 0]);
            assert_eq!(world.quest_texts.offer().unwrap().texts[0].string_id, 64);

            let first_offer = world.quest_texts.offer().unwrap().offer;
            assert!(world.quest_texts.confirm(guid.0, first_offer, 64).is_ok());
            menu.talk(guid.0).unwrap();
            let queued = Action::NpcTalkChoose {
                npc: guid.0, opened: menu.opens(), talk_changes: menu.talk_changes(), row: TalkRow::Gossip,
            };
            assert!(queued.matches_npc_interaction(&menu));
            assert!(!bound.on_info(&mut press, &mut world, &menu, &reply(76), busy));
            assert_eq!(world.quest_texts.offer().unwrap().texts[0].string_id, 76);
            assert!(queued.matches_npc_interaction(&menu), "a live follow-up keeps the Talk interaction");

            world.apply(loss);
            assert_eq!(bound.revalidate(&mut world, &mut menu), Some(guid.0), "{reason}");
            assert_eq!(bound.revalidate(&mut world, &mut menu), None, "ends once");
            assert!(menu.open().is_none() && menu.talk_open().is_none(), "{reason}");
            assert!(!queued.matches_npc_interaction(&menu), "{reason}");
            assert!(world.quest_texts.offer().is_none(), "{reason}");
            assert_eq!(ordinary_target(&frame, &views.publish(&world), cursor), None, "{reason}");

            if reason != "reassigned without removal" {
                if reason == "left confirmed town" {
                    world.apply(&decode(&[0x08, 12, 0, 7, 0, 2]));
                }
                world.apply(&town);
                world.apply(&assign);
            }
            let new_live = views.publish(&world);
            assert_ne!(new_live.npcs[0].key, key);
            assert_eq!(ordinary_target(&frame, &new_live, cursor), None, "even after re-entry");
            assert!(!bound.on_info(&mut press, &mut world, &menu, &reply(76), free));
            assert!(menu.open().is_none() && world.quest_texts.offer().is_none(), "late same-GUID reply after {reason}");

            let mut new_frame = frame;
            new_frame.monsters[0].key = new_live.npcs[0].key;
            let Some(WorldPick::Monster(new_target)) = ordinary_target(&new_frame, &new_live, cursor) else {
                panic!("the newly drawn spawn must be pickable");
            };
            sent.clear();
            press.send(&world, new_target, free, Instant::now(), |cmd| cmd.write(&mut sent)).unwrap();
            assert_eq!(sent, [0x13, 1, 0, 0, 0, 7, 0, 0, 0]);
            assert!(bound.on_info(&mut press, &mut world, &menu, &reply(64), free));
            assert!(menu.open().is_none());
            assert_eq!(bound.flush_init(&mut world, &mut menu, free, |npc| {
                assert_eq!(npc, guid.0);
                Ok(true)
            }).unwrap(), Some(guid.0));
            assert!(menu.open().is_some(), "fresh press on the new spawn");
            assert!(!queued.matches_npc_interaction(&menu), "the older Talk action stays stale");
        }
    }

    #[test]
    fn a_reopened_npc_rejects_queued_talk_actions_from_its_prior_interaction() {
        use crate::npc_menu_view::talk;
        use d2_gs::npc_menu::talk::{TalkFacts, TalkRow};
        use d2_gs::npc_menu::{NpcInfo, NpcMenuSession, UNIT_MONSTER};

        let npc = NpcInfo { unit_type: UNIT_MONSTER, guid: 200, count: 0, messages: [(0, 0); 8] };
        let mut session = NpcMenuSession::new();
        session.enable_talk(true);
        let mut presenter = NpcMenuPresenter::default();
        let open = |s: &mut NpcMenuSession| s.on_npc_info(&npc, |_| Some(147)).unwrap();
        let view = |s: &NpcMenuSession| NpcMenuView {
            talk_changes: s.talk_changes(),
            talk: talk::build(s, None, Default::default()),
            ..gheed(s.opens())
        };
        let action = |p: &mut NpcMenuPresenter| {
            let [action]: [Action; 1] = p.take_requests().try_into().unwrap();
            action
        };
        let intro = TalkRowView { row: TalkRow::Introduction, string_id: TalkRow::Introduction.string_id(), available: true };
        let facts = TalkFacts { player_class: 1, quest_done: &|_| None };

        // Reopen before any Talk transition, so the open number alone must reject the old main row.
        open(&mut session);
        let before_talk = view(&session);
        presenter.follow(Some(&before_talk));
        presenter.choose(MenuEntry::Talk, Some(&before_talk));
        let old_main = action(&mut presenter);
        assert!(old_main.matches_npc_interaction(&session));
        assert!(session.cancel().is_some());

        open(&mut session);
        let first = view(&session);
        assert_eq!(first.talk_changes, before_talk.talk_changes);
        assert!(!old_main.matches_npc_interaction(&session));
        presenter.follow(Some(&first));
        presenter.choose(MenuEntry::Talk, Some(&first));
        let old_open = action(&mut presenter);
        assert!(old_open.matches_npc_interaction(&session));
        session.talk(npc.guid).unwrap();

        let rows = view(&session);
        presenter.follow(Some(&rows));
        presenter.choose_talk(intro, &rows);
        let old_row = action(&mut presenter);
        assert!(old_row.matches_npc_interaction(&session));
        assert!(!old_open.matches_npc_interaction(&session));
        let first_speech = session.talk_choose(npc.guid, intro.row, 7, &facts).unwrap().unwrap();

        let speaking = view(&session);
        presenter.follow(Some(&speaking));
        presenter.end_line(&speaking);
        let old_done = action(&mut presenter);
        presenter.cancel(Some(&speaking));
        let old_cancel = action(&mut presenter);
        assert!(old_done.matches_npc_interaction(&session));
        assert!(old_cancel.matches_npc_interaction(&session));
        assert!(session.cancel().is_some());
        assert!(!old_cancel.matches_npc_interaction(&session));

        open(&mut session);
        let reopened = view(&session);
        assert_eq!(reopened.npc, first.npc);
        assert_ne!(reopened.opened, first.opened);
        assert!(!old_open.matches_npc_interaction(&session));
        assert!(!old_cancel.matches_npc_interaction(&session));
        presenter.follow(Some(&reopened));
        presenter.choose(MenuEntry::Talk, Some(&reopened));
        assert!(action(&mut presenter).matches_npc_interaction(&session));
        session.talk(npc.guid).unwrap();

        let rows = view(&session);
        assert!(!old_row.matches_npc_interaction(&session));
        presenter.follow(Some(&rows));
        presenter.choose_talk(intro, &rows);
        let current_row = action(&mut presenter);
        assert!(current_row.matches_npc_interaction(&session));
        let second_speech = session.talk_choose(npc.guid, intro.row, 7, &facts).unwrap().unwrap();
        assert_eq!(second_speech.line, first_speech.line);
        assert!(!old_done.matches_npc_interaction(&session));

        let speaking = view(&session);
        presenter.follow(Some(&speaking));
        presenter.end_line(&speaking);
        let current_done = action(&mut presenter);
        assert!(current_done.matches_npc_interaction(&session));
        assert!(session.speech_done(npc.guid));
        assert!(!current_row.matches_npc_interaction(&session), "the same submenu has a new revision");

        session.talk_choose(npc.guid, intro.row, 7, &facts).unwrap().unwrap();
        assert!(!current_done.matches_npc_interaction(&session), "the next line in the same open is independent");
        let speaking = view(&session);
        presenter.follow(Some(&speaking));
        presenter.end_line(&speaking);
        assert!(action(&mut presenter).matches_npc_interaction(&session));
    }

    #[test]
    fn talk_strings_are_kept() {
        // the subtitle wrap is the installed speech panel's (d2r-ui `npc_dialog_panel` tests)
        let json = "[{\"id\":3399,\"Key\":\"Intro\",\"enUS\":\"introduction\"},{\"id\":3395,\"Key\":\"NPCGossipMenu\",\"enUS\":\"gossip\"},{\"id\":3400,\"Key\":\"Back\",\"enUS\":\"cancel\"}]";
        let t = menu_texts(json.as_bytes()).unwrap();
        assert_eq!((t[&0x0D47].as_str(), t[&0x0D43].as_str(), t[&0x0D48].as_str()), ("introduction", "gossip", "cancel"));
    }

    #[test]
    fn the_menu_cancel_string_is_kept() {
        // installed ui.json: id 4142 `lowercasecancel` "cancel" (module note)
        let json = "[{\"id\":4142,\"Key\":\"lowercasecancel\",\"enUS\":\"cancel\"},{\"id\":4141,\"Key\":\"x\",\"enUS\":\"y\"}]";
        let t = menu_texts(json.as_bytes()).unwrap();
        assert_eq!(MENU_CANCEL_STRING, 4142);
        assert_eq!((t.len(), t[&MENU_CANCEL_STRING].as_str()), (1, "cancel"));
    }

    #[test]
    fn deferred_c2s_30_close_restores_menu_and_speaking_state_tracks_subtitle() {
        use crate::npc_menu_view::talk::{SpeechView, TalkView};
        use d2_gs::npc_menu::talk::SpeechKind;

        let mut p = NpcMenuPresenter::default();
        let mut v = gheed(4);
        p.follow(Some(&v));
        assert!(p.is_open());
        assert!(!p.is_speaking(Some(&v)));
        assert!(!p.is_talk_open(Some(&v)));

        // Cancel locally -> hidden while waiting for owner's C->S 0x30 commit.
        p.cancel(Some(&v));
        assert!(!p.is_open());
        assert_eq!(p.take_requests(), [Action::NpcMenuCancel { npc: 200, opened: 4 }]);
        // Same snapshot without deferral increment keeps it hidden.
        p.follow(Some(&v));
        assert!(!p.is_open());

        // Owner reports C->S 0x30 failed/deferred (`close_deferrals` bumped): presenter restores the menu!
        v.close_deferrals = 1;
        p.follow(Some(&v));
        assert!(p.is_open(), "deferred/failed 0x30 must restore local menu cleanly");

        // Speech subtitle active -> is_speaking returns true (triggers 60Hz smooth scroll redraws).
        v.talk = Some(TalkView {
            rows: Vec::new(),
            speech: Some(SpeechView {
                mode: crate::item_sounds::npc_talk::NpcSpeech::AudioAndText,
                kind: SpeechKind::Introduction,
                string: 11,
                key: "AkaraIntroGossip1",
                text: Some("I am Akara...".into()),
                voice: None,
            }),
            changes: 1,
        });
        assert!(p.is_talk_open(Some(&v)));
        assert!(p.is_speaking(Some(&v)));
    }

    fn town_presenter() -> NpcMenuPresenter {
        let json = "[{\"id\":3381,\"enUS\":\"talk\"},{\"id\":3396,\"enUS\":\"trade\"},{\"id\":11168,\"enUS\":\"Reset Stat/Skill Points\"},\
            {\"id\":4020,\"enUS\":\"Identify Items\"},{\"id\":4021,\"enUS\":\"Identify Items: %d\"},{\"id\":3401,\"enUS\":\"ok\"},\
            {\"id\":3400,\"enUS\":\"cancel\"}]";
        NpcMenuPresenter::load(|rel| if rel == MENU_STRINGS[0] { Ok(json.as_bytes().to_vec()) } else { Err("absent".into()) })
    }

    fn akara(opened: u32) -> NpcMenuView {
        let row = |entry: MenuEntry, available| NpcMenuRow { entry, string_id: entry.string_id(), available };
        NpcMenuView { class: 148, rows: vec![row(MenuEntry::Talk, true), row(MenuEntry::Trade, true)], respec_at: Some(2), ..gheed(opened) }
    }

    #[test]
    fn respec_row_and_cain_price_are_drawn_in_their_slots() {
        let mut p = town_presenter();
        let texts = |p: &mut NpcMenuPresenter, v: &NpcMenuView| {
            p.rows(v).into_iter().map(|(r, t)| (r.map(|r| r.entry), t)).collect::<Vec<_>>()
        };
        assert_eq!(texts(&mut p, &akara(1)), [
            (Some(MenuEntry::Talk), "talk".to_string()),
            (Some(MenuEntry::Trade), "trade".to_string()),
            (None, "Reset Stat/Skill Points".to_string()),
        ]);
        let first = NpcMenuView { respec_at: Some(1), ..akara(1) };
        assert_eq!(texts(&mut p, &first)[1].0, None);
        assert_eq!(texts(&mut p, &NpcMenuView { respec_at: None, ..akara(1) }).len(), 2);
        let row = |entry: MenuEntry| NpcMenuRow { entry, string_id: entry.string_id(), available: true };
        let cain = NpcMenuView { class: 0x109, rows: vec![row(MenuEntry::Talk), row(MenuEntry::IdentifyItems)], identify_cost: Some(300), ..gheed(1) };
        assert_eq!(texts(&mut p, &cain)[1], (Some(MenuEntry::IdentifyItems), "Identify Items: 300".to_string()));
        assert_eq!(texts(&mut p, &NpcMenuView { identify_cost: None, ..cain })[1].1, "Identify Items");
    }

    #[test]
    fn respec_confirm_goes_back_on_esc_and_asks_once_on_ok() {
        let mut p = town_presenter();
        let v = akara(4);
        p.follow(Some(&v));
        p.open_confirm(&v);
        assert_eq!(p.confirm, Some(4));
        // Esc: back to the menu, with the dialog's sound on the next draw; the interaction stays.
        assert!(p.back_from_confirm(Some(&v)));
        assert!(p.confirm.is_none() && p.confirm_back_sound && p.is_open());
        assert!(!p.back_from_confirm(Some(&v)), "no dialog: Esc cancels the menu as before");
        assert!(p.take_requests().is_empty());
        // OK: one respec request, the menu is put away until the owner's close.
        p.open_confirm(&v);
        p.confirm_respec(&v);
        p.confirm_respec(&v);
        assert_eq!(p.take_requests(), [Action::NpcRespec { npc: v.npc, opened: 4, talk_changes: 0 }]);
        assert!(!p.is_open());
        // A deferred close restores the menu; a new open or a menu without the row drops a stale dialog.
        p.follow(Some(&NpcMenuView { close_deferrals: 1, ..akara(4) }));
        assert!(p.is_open());
        let next = akara(5);
        p.follow(Some(&next));
        p.open_confirm(&next);
        p.follow(Some(&NpcMenuView { respec_at: None, ..akara(5) }));
        assert_eq!(p.confirm, None);
        p.open_confirm(&next);
        p.follow(Some(&akara(6)));
        assert_eq!(p.confirm, None);
        // Not offered or blocked: no dialog.
        p.open_confirm(&NpcMenuView { respec_at: None, ..akara(6) });
        assert_eq!(p.confirm, None);
        p.block_input(true);
        p.open_confirm(&akara(6));
        assert_eq!(p.confirm, None);
    }

    #[test]
    fn respec_confirm_key_handles_enter_after_draw_and_escape_priority() {
        let mut p = town_presenter();
        let v = akara(9);
        p.follow(Some(&v));
        assert!(!p.is_confirming(Some(&v)));
        assert!(!p.confirm_key(Some(&v), true, false), "not confirming: Enter is not consumed");

        // Opening confirm sets confirm_drawn=false: Enter is consumed without firing respec until drawn.
        p.open_confirm(&v);
        assert!(p.is_confirming(Some(&v)));
        assert!(p.confirm_key(Some(&v), true, false));
        assert!(p.is_confirming(Some(&v)) && p.take_requests().is_empty(), "undrawn confirm must ignore Enter");

        // Escape wins over Enter and returns to the menu with back_sound, without closing the NPC.
        p.confirm_drawn = true;
        assert!(p.confirm_key(Some(&v), true, true));
        assert!(!p.is_confirming(Some(&v)) && p.confirm_back_sound && p.is_open());
        assert!(p.take_requests().is_empty());

        // Enter after draw confirms respec once and hides the menu.
        p.open_confirm(&v);
        p.confirm_drawn = true;
        assert!(p.confirm_key(Some(&v), true, false));
        assert!(!p.is_confirming(Some(&v)) && !p.is_open());
        assert_eq!(p.take_requests(), [Action::NpcRespec { npc: v.npc, opened: 9, talk_changes: 0 }]);
    }

    #[test]
    #[ignore = "requires installed game strings, menus and fonts (D2R_GAME_FILES)"]
    fn installed_reward_menu_presses_choose_once_per_open() {
        use d2r_ui::assets::{Assets, Files, GameReader};
        use d2r_ui::draw::Tex;
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, Ui, UiState};
        use MenuEntry::{AddSockets, Gamble, Imbue, Personalize, Talk, Trade, TradeRepair};

        d2r_assets::gamefiles::require();
        let reader = GameReader::new().unwrap();
        let mut menu = NpcMenuPresenter::load(|path| reader.read(path));
        let mut assets = Assets::load(Box::new(reader)).unwrap();
        let mut opened = 0;
        for large in [false, true] {
            assets.set_large_font(large);
            assert_eq!(assets.large_font(), large);
            menu.reload_layouts();
            let mut fonts = Fonts::new(&assets).unwrap();
            let mut state = UiState::default();
            for (class, title, entry, entries) in [
                (154, "Charsi", Imbue, vec![Talk, TradeRepair, Imbue]),
                (511, "Larzuk", AddSockets, vec![Talk, TradeRepair, AddSockets]),
                (512, "Anya", Personalize, vec![Talk, Trade, Gamble, Personalize]),
            ] {
                opened += 1;
                let rows = entries.into_iter().map(|e| NpcMenuRow {
                    entry: e, string_id: e.string_id(), available: true,
                }).collect();
                let mut v = NpcMenuView {
                    npc: 1000 + opened, class, title: Some(title.into()), rows,
                    talk_changes: 7, ..gheed(opened)
                };
                menu.follow(Some(&v));
                menu.set_npc_anchor(Some([960., 740.]));
                assert!(!menu.texts[&entry.string_id()].trim().is_empty());
                let idle = Input { cursor: [-1., -1.], ..Default::default() };
                let mut ui = Ui::new(&assets, &mut fonts, &idle, &mut state, 1920, 1080);
                assert_eq!(menu.draw(&mut ui, Some(&v)), None);
                let centres = menu.row_centres(&ui, Some(&v));
                assert_eq!(centres.len(), v.rows.len());
                let (tag, cursor) = centres.last().unwrap();
                assert_eq!(tag, &format!("npc:row:{entry:?}"));
                let cursor = *cursor;
                let half = ui.line_h(&menu.layouts.as_ref().unwrap().dialog.as_ref().unwrap().list) * 0.5;
                let (list, _, _) = ui.finish();
                assert!(list.quads.iter().any(|q| {
                    let [_, y, _, h] = q.dst;
                    matches!(q.tex, Tex::Glyphs) && q.tint[3] > 0. && (y + h * 0.5 - cursor[1]).abs() < half
                }), "missing {entry:?} glyphs, large={large}");

                for (available, blocked, expected) in [
                    (false, false, None), (true, true, None),
                    (true, false, Some(entry)), (true, false, None),
                ] {
                    v.rows.last_mut().unwrap().available = available;
                    menu.block_input(blocked);
                    for down in [true, false] {
                        let input = Input { cursor, down, pressed: down, released: !down, ..Default::default() };
                        let mut ui = Ui::new(&assets, &mut fonts, &input, &mut state, 1920, 1080);
                        let picked = menu.draw(&mut ui, Some(&v));
                        assert_eq!(picked, if down { expected } else { None }, "{entry:?}, large={large}");
                        if down {
                            assert!(ui.consumed);
                        }
                        let _ = ui.finish();
                        if let Some(choice) = picked {
                            menu.choose(choice, Some(&v));
                        }
                    }
                    let actions: Vec<_> = expected.into_iter().map(|entry| Action::NpcMenuChoose {
                        npc: v.npc, opened, talk_changes: v.talk_changes, entry,
                    }).collect();
                    assert_eq!(menu.take_requests(), actions);
                    assert!(menu.take_cancels().is_empty());
                }
                menu.follow(None);
            }
        }
    }

    #[test]
    fn installed_town_row_texts() {
        use d2r_ui::assets::{Files, GameReader};
        let reader = GameReader::new().expect("the installed game files");
        let p = NpcMenuPresenter::load(|rel| reader.read(rel));
        let text = |id: u16| p.texts.get(&id).map(String::as_str);
        assert_eq!(text(MenuEntry::GoEast.string_id()), Some("go east"));
        assert_eq!(text(MenuEntry::GoWest.string_id()), Some("go west"));
        assert_eq!(text(MenuEntry::SailEast.string_id()), Some("sail east"));
        assert_eq!(text(MenuEntry::SailWest.string_id()), Some("sail west"));
        assert_eq!(text(MenuEntry::TravelToHarrogath.string_id()), Some("travel to harrogath"));
        assert_eq!(text(RESPEC_TEXT_ID), Some("Reset Stat/Skill Points"));
        assert_eq!(text(CONFIRM_OK_TEXT_ID), Some("ok"));
        assert_eq!(text(CONFIRM_CANCEL_TEXT_ID), Some("cancel"));
        assert_eq!(text(IDENTIFY_COST_TEXT_ID), Some("Identify Items: %d"));
        assert_eq!(text(MenuEntry::IdentifyItems.string_id()), Some("Identify Items"));
        assert_eq!(text(MENU_CANCEL_STRING), Some("cancel"));
    }

    /// Classic `TEXT_UpdateScrollingText` -> `NPCMENU_OnScrollComplete(reason 0, dismissed 0)`:
    /// natural scroll end advances through multi-line type-0 intro speech and returns control to the
    /// NPC menu after the last line, closing only when the NPC has no menu rows.
    #[test]
    fn natural_quest_scroll_end_returns_to_npc_menu_and_advances_multi_line() {
        use crate::monster_view::ActorKey;
        let view = akara(11);
        let actor = ActorKey { id: ServerUnitId(view.npc), spawn: 1 };
        let line = |offer, text| QuestLine { actor, opened: view.opened, offer, text };
        let mut p = NpcMenuPresenter::default();
        p.follow(Some(&view));
        assert!(!p.complete_quest_scroll(Some(&view)), "no speech held: nothing to complete");

        // Two unhandled intro lines: natural end of line 1 advances to line 2 without closing.
        assert_eq!(p.current_quest_for_test(&[(line(1, 64), false), (line(1, 12), false)]), Some(line(1, 64)));
        assert!(p.complete_quest_scroll(Some(&view)));
        assert!(p.is_open() && !p.quest_shown());
        assert!(p.take_requests().is_empty() && p.take_cancels().is_empty());

        // Next frame picks up line 2; its natural end returns to the NPC menu with no 0x30 cancel.
        assert_eq!(p.current_quest_for_test(&[(line(2, 64), false), (line(2, 12), false)]), Some(line(2, 12)));
        assert!(p.complete_quest_scroll(Some(&view)));
        p.follow(Some(&view));
        assert!(p.is_open() && !p.quest_shown(), "NPC menu must remain open after natural scroll end");
        assert!(p.take_requests().is_empty() && p.take_cancels().is_empty(), "natural scroll end must not send 0x30");
        assert_eq!(p.current_quest_for_test(&[(line(3, 64), true), (line(3, 12), true)]), None);

        // An NPC with no menu rows still closes cleanly at the natural end of its last line.
        let bare = NpcMenuView { rows: Vec::new(), respec_at: None, ..akara(12) };
        let mut p = NpcMenuPresenter::default();
        p.follow(Some(&bare));
        let only = QuestLine { actor, opened: bare.opened, offer: 1, text: 64 };
        assert_eq!(p.current_quest_for_test(&[(only, false)]), Some(only));
        assert!(!p.complete_quest_scroll(Some(&bare)));
        assert_eq!(p.take_requests(), [Action::NpcMenuCancel { npc: bare.npc, opened: bare.opened }]);
        p.follow(Some(&bare));
        assert!(!p.is_open());
    }

    #[test]
    fn installed_intro_scroll_natural_end_returns_to_menu_and_talk_submenu() {
        use crate::npc_menu_view::talk::{SpeechView, TalkView};
        use d2_gs::npc_menu::talk::{SpeechKind, TalkRow};
        use d2r_ui::assets::{Assets, Files, GameReader};
        use d2r_ui::text::Fonts;
        use d2r_ui::ui::{Input, Ui, UiState};

        d2r_assets::gamefiles::require();
        let reader = GameReader::new().expect("the installed game files");
        let mut p = NpcMenuPresenter::load(|rel| reader.read(rel));
        let assets = Assets::load(Box::new(reader)).unwrap();
        let mut fonts = Fonts::new(&assets).unwrap();
        let mut state = UiState::default();

        // 1. Type-0 intro quest speech (`A1Q1InitAkara`, id 64): scrolls to natural end -> NPC menu returns.
        let view = akara(20);
        let actor = ActorKey { id: ServerUnitId(view.npc), spawn: 1 };
        let line = QuestLine { actor, opened: view.opened, offer: 1, text: 64 };
        let offered = [(line, false)];
        p.follow(Some(&view));

        let input0 = Input::default();
        let mut ui = Ui::new(&assets, &mut fonts, &input0, &mut state, 1920, 1080);
        let first = p.draw_quest(&mut ui, &offered, Some(&view));
        drop(ui);
        assert!(first.is_some() && p.quest_shown(), "intro scroll starts open on frame 0");

        let mid_input = Input { dt: 0.5, ..Default::default() };
        let mut ui = Ui::new(&assets, &mut fonts, &mid_input, &mut state, 1920, 1080);
        let mid = p.draw_quest(&mut ui, &offered, Some(&view));
        drop(ui);
        assert!(mid.is_some() && p.quest_shown(), "intro scroll stays active mid-scroll");

        // Advance past the full text run-out so the scroll finishes naturally.
        let end_input = Input { dt: 60.0, ..Default::default() };
        let mut ui = Ui::new(&assets, &mut fonts, &end_input, &mut state, 1920, 1080);
        let finishing = p.draw_quest(&mut ui, &offered, Some(&view));
        drop(ui);
        assert!(finishing.is_some(), "finish frame requests one clean redraw before showing the menu");
        assert!(p.is_open() && !p.quest_shown(), "natural end clears the held intro scroll and keeps menu open");
        assert!(p.take_requests().is_empty() && p.take_cancels().is_empty(), "natural end sends no 0x30");

        // Next frame: draw_quest yields None and the NPC menu draws cleanly with its rows.
        let mut ui = Ui::new(&assets, &mut fonts, &input0, &mut state, 1920, 1080);
        assert!(p.draw_quest(&mut ui, &offered, Some(&view)).is_none());
        let _ = p.draw(&mut ui, Some(&view));
        let centres = p.row_centres(&ui, Some(&view));
        drop(ui);
        assert!(!centres.is_empty(), "NPC menu rows must be drawn once the intro scroll finishes");

        // 2. Manual click dismiss on Akara quest speech keeps the interaction open and reopens her menu next frame.
        let view2 = akara(21);
        let line2 = QuestLine { actor, opened: view2.opened, offer: 1, text: 64 };
        let offered2 = [(line2, false)];
        p.follow(Some(&view2));
        let mut ui = Ui::new(&assets, &mut fonts, &input0, &mut state, 1920, 1080);
        assert!(p.draw_quest(&mut ui, &offered2, Some(&view2)).is_some());
        let panel_rect = p.drawn.expect("drawn speech panel rect");
        drop(ui);
        let click_input = Input { cursor: [panel_rect.x + 100., panel_rect.y + 100.], pressed: true, down: true, ..Default::default() };
        let mut ui = Ui::new(&assets, &mut fonts, &click_input, &mut state, 1920, 1080);
        assert!(p.draw_quest(&mut ui, &offered2, Some(&view2)).is_some());
        assert!(ui.consumed);
        drop(ui);
        assert!(p.is_open() && !p.quest_shown());
        assert!(p.take_requests().is_empty());
        let mut ui = Ui::new(&assets, &mut fonts, &input0, &mut state, 1920, 1080);
        assert!(p.draw_quest(&mut ui, &offered2, Some(&view2)).is_none());
        let _ = p.draw(&mut ui, Some(&view2));
        let centres = p.row_centres(&ui, Some(&view2));
        drop(ui);
        assert!(!centres.is_empty(), "Akara menu rows must draw after dismissing her quest speech");

        // 2b. Click inside Kashya's intro speech (24) keeps the interaction open and draws her menu on the next frame.
        let kashya = NpcMenuView {
            class: 150,
            rows: vec![NpcMenuRow { entry: MenuEntry::Talk, string_id: MenuEntry::Talk.string_id(), available: true }],
            respec_at: None,
            ..akara(23)
        };
        let kashya_line = QuestLine { actor, opened: kashya.opened, offer: 1, text: 24 };
        let kashya_offered = [(kashya_line, false)];
        p.follow(Some(&kashya));
        let mut ui = Ui::new(&assets, &mut fonts, &input0, &mut state, 1920, 1080);
        assert!(p.draw_quest(&mut ui, &kashya_offered, Some(&kashya)).is_some());
        let kashya_rect = p.drawn.expect("drawn kashya speech panel rect");
        drop(ui);
        let kashya_click = Input { cursor: [kashya_rect.x + 100., kashya_rect.y + 100.], pressed: true, down: true, ..Default::default() };
        let mut ui = Ui::new(&assets, &mut fonts, &kashya_click, &mut state, 1920, 1080);
        assert!(p.draw_quest(&mut ui, &kashya_offered, Some(&kashya)).is_some(), "click frame defers menu draw to next frame");
        assert!(ui.consumed);
        drop(ui);
        assert!(p.is_open() && !p.quest_shown() && p.take_requests().is_empty());
        let mut ui = Ui::new(&assets, &mut fonts, &input0, &mut state, 1920, 1080);
        assert!(p.draw_quest(&mut ui, &kashya_offered, Some(&kashya)).is_none());
        let _ = p.draw(&mut ui, Some(&kashya));
        let centres = p.row_centres(&ui, Some(&kashya));
        drop(ui);
        assert!(!centres.is_empty(), "Kashya menu rows must draw after dismissing her intro speech");

        // 3. Talk submenu speech (Introduction / Gossip): natural scroll end sends NpcTalkDone once.
        let talk_view = NpcMenuView {
            talk: Some(TalkView {
                rows: vec![
                    TalkRowView { row: TalkRow::Introduction, string_id: TalkRow::Introduction.string_id(), available: true },
                    TalkRowView { row: TalkRow::Back, string_id: TalkRow::Back.string_id(), available: true },
                ],
                speech: Some(SpeechView {
                    mode: crate::item_sounds::npc_talk::NpcSpeech::AudioAndText,
                    kind: SpeechKind::Introduction,
                    string: 11,
                    key: "AkaraIntroGossip1",
                    text: Some("Greetings, stranger. Welcome to our camp.".into()),
                    voice: None,
                }),
                changes: 2,
            }),
            talk_changes: 2,
            ..akara(22)
        };
        p.follow(Some(&talk_view));
        let mut ui = Ui::new(&assets, &mut fonts, &input0, &mut state, 1920, 1080);
        let _ = p.draw(&mut ui, Some(&talk_view));
        drop(ui);
        assert!(p.take_requests().is_empty(), "fresh talk scroll must not end on frame 0");
        let mut ui = Ui::new(&assets, &mut fonts, &end_input, &mut state, 1920, 1080);
        let _ = p.draw(&mut ui, Some(&talk_view));
        drop(ui);
        assert_eq!(
            p.take_requests(),
            [Action::NpcTalkDone { npc: talk_view.npc, opened: talk_view.opened, talk_changes: 2 }],
            "natural scroll end of a Talk speech must return to the Talk submenu via NpcTalkDone"
        );
    }

    #[test]
    fn dismissing_intro_or_quest_speech_always_reopens_npc_menu() {
        use crate::monster_view::ActorKey;
        let view = akara(31);
        let actor = ActorKey { id: ServerUnitId(view.npc), spawn: 1 };
        let line = |offer, text| QuestLine { actor, opened: view.opened, offer, text };

        // Click dismissal (`advance_quest`) on multi-line quest speech advances, then reopens NPC menu.
        let mut p = NpcMenuPresenter::default();
        p.follow(Some(&view));
        assert_eq!(p.current_quest_for_test(&[(line(1, 64), false), (line(1, 12), false)]), Some(line(1, 64)));
        assert!(p.advance_quest(Some(&view)), "first line advances to second");
        assert!(p.is_open() && p.take_requests().is_empty());
        assert_eq!(p.current_quest_for_test(&[(line(2, 64), false), (line(2, 12), false)]), Some(line(2, 12)));
        assert!(!p.advance_quest(Some(&view)), "last line finishes speech");
        assert!(p.is_open() && !p.quest_shown(), "menu stays open after click dismissal");
        assert!(p.take_requests().is_empty() && p.take_cancels().is_empty());

        // Esc / Clear Screen (`skip_quest_by_key`) also reopens the NPC menu for NPCs with rows.
        let view_esc = akara(32);
        let esc_line = QuestLine { actor, opened: view_esc.opened, offer: 1, text: 64 };
        let mut p = NpcMenuPresenter::default();
        p.follow(Some(&view_esc));
        assert_eq!(p.current_quest_for_test(&[(esc_line, false)]), Some(esc_line));
        assert!(p.skip_quest_by_key(Some(&view_esc)));
        assert!(p.is_open() && !p.quest_shown(), "menu stays open after Esc dismissal");
        assert!(p.take_requests().is_empty() && p.take_cancels().is_empty());

        // An NPC with zero menu rows closes cleanly via NpcMenuCancel on dismissal.
        let bare = NpcMenuView { rows: Vec::new(), respec_at: None, ..akara(33) };
        let bare_line = QuestLine { actor, opened: bare.opened, offer: 1, text: 64 };
        let mut p = NpcMenuPresenter::default();
        p.follow(Some(&bare));
        assert_eq!(p.current_quest_for_test(&[(bare_line, false)]), Some(bare_line));
        assert!(!p.advance_quest(Some(&bare)));
        assert!(!p.is_open());
        assert_eq!(p.take_requests(), [Action::NpcMenuCancel { npc: bare.npc, opened: bare.opened }]);
    }

    #[test]
    fn outside_click_on_talk_subtitle_returns_to_talk_submenu_without_cancelling() {
        use crate::item_sounds::npc_talk::NpcSpeech;
        use crate::npc_menu_view::talk::{SpeechView, TalkView};
        use d2_gs::npc_menu::talk::{SpeechKind, TalkRow};

        let talk_rows = vec![
            TalkRowView { row: TalkRow::Introduction, string_id: TalkRow::Introduction.string_id(), available: true },
            TalkRowView { row: TalkRow::Gossip, string_id: TalkRow::Gossip.string_id(), available: true },
            TalkRowView { row: TalkRow::Back, string_id: TalkRow::Back.string_id(), available: true },
        ];
        let speech_view = |changes: u32, mode: NpcSpeech, text: Option<&str>| NpcMenuView {
            class: 150,
            talk: Some(TalkView {
                rows: talk_rows.clone(),
                speech: Some(SpeechView {
                    mode,
                    kind: SpeechKind::Introduction,
                    string: 24,
                    key: "KashyaIntro",
                    text: text.map(str::to_owned),
                    voice: None,
                }),
                changes,
            }),
            talk_changes: changes,
            ..gheed(41)
        };

        let mut p = NpcMenuPresenter::default();
        // Not speaking (Talk submenu rows only): outside click is not a subtitle dismiss.
        let rows_only = NpcMenuView {
            class: 150,
            talk: Some(TalkView { rows: talk_rows.clone(), speech: None, changes: 1 }),
            talk_changes: 1,
            ..gheed(41)
        };
        p.follow(Some(&rows_only));
        assert!(!p.dismiss_talk_speech(Some(&rows_only)));
        assert!(p.take_requests().is_empty());

        // Audio-only mode draws no subtitle: outside click is not eaten by a hidden subtitle.
        let audio_only = speech_view(2, NpcSpeech::AudioOnly, Some("Kashya intro"));
        p.follow(Some(&audio_only));
        assert!(!p.is_speaking(Some(&audio_only)));
        assert!(!p.dismiss_talk_speech(Some(&audio_only)));
        assert!(p.take_requests().is_empty());

        // Active subtitle: modal blocks dismissal; unblocked outside click sends NpcTalkDone once
        // and keeps the NPC interaction open for the Talk submenu.
        let speaking = speech_view(3, NpcSpeech::AudioAndText, Some("Kashya intro"));
        p.follow(Some(&speaking));
        p.drawn = Some(Rect::new(560., 25., 400., 172.5));
        p.block_input(true);
        assert!(!p.dismiss_talk_speech(Some(&speaking)));
        assert!(p.take_requests().is_empty());
        p.block_input(false);
        assert!(p.dismiss_talk_speech(Some(&speaking)));
        assert!(p.is_open(), "outside subtitle click must keep the NPC interaction open");
        assert!(p.drawn.is_none(), "subtitle rect cleared before Talk submenu redraw");
        assert_eq!(
            p.take_requests(),
            [Action::NpcTalkDone { npc: speaking.npc, opened: speaking.opened, talk_changes: 3 }]
        );
        assert!(p.take_cancels().is_empty());
        // Repeated click on the same line sends no duplicate NpcTalkDone.
        assert!(p.dismiss_talk_speech(Some(&speaking)));
        assert!(p.take_requests().is_empty());
        // A later line in the same open dismisses cleanly again.
        let gossip = speech_view(5, NpcSpeech::TextOnly, Some("Kashya gossip"));
        p.follow(Some(&gossip));
        assert!(p.dismiss_talk_speech(Some(&gossip)));
        assert_eq!(
            p.take_requests(),
            [Action::NpcTalkDone { npc: gossip.npc, opened: gossip.opened, talk_changes: 5 }]
        );
    }
}
