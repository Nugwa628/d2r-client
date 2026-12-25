//! panels: the Quest Log's "Play Quest Dialogue" replay, presenter side (window thread).
//!
//! - Offered (the `Speech` button shows) when the selected quest's confirmed page names a speech key
//!   (`progress::Page::speech`, the classic speech slot) and the installed `vo.json` has a text for it.
//! - A click starts the replay: the subtitle scrolls in `quest_speech_panel` (installed `questlogspeechpanelhd.json`,
//!   the classic per-line rate) and the voice plays once on the network thread
//!   (`item_sounds::quest_voice`). The description is hidden while it plays (`QuestLogView::hide_description`).
//! - Nothing is sent to the server: the classic replay is a client feature that reads only the confirmed quest
//!   record (0x28 / 0x52 through `super::quest`).
//! - The replay ends when the text has scrolled out (`DialogueFinished`); the voice then plays out by itself.
//! - HYPOTHESIS (connected client policy, not checked in the game): closing the log, choosing another quest or tab,
//!   or a new replay stops the replay and its voice; the NPC Speech option's `Text Only` plays no voice; the text is
//!   always drawn (it is the log's own box, not a subtitle).
//! - Text language: enUS like the other installed strings (`npc_menu_view::talk::TEXT_LANGUAGE`).

use std::collections::HashMap;
use std::sync::OnceLock;
use std::time::Instant;

use d2r_ui::quest_log_panel::progress::QuestProgress;
use d2r_ui::quest_log_panel::{LogQuest, QuestLogLayout, QuestLogPanel};
use d2r_ui::quest_speech_panel::{self, QuestSpeech, QuestSpeechLayout};
use d2r_ui::ui::Ui;

use crate::item_sounds::quest_voice::{self, QuestVoice};
use crate::npc_menu_view::talk::TEXT_LANGUAGE;

const VO_STRINGS: &str = "data/local/lng/strings/vo.json";

/// `vo.json` raw texts (with their leading rate) by key, in [`TEXT_LANGUAGE`]; read once from the active game files.
fn raw_lines() -> Option<&'static HashMap<String, String>> {
    static LINES: OnceLock<Option<HashMap<String, String>>> = OnceLock::new();
    let files = d2r_assets::gamefiles::active()?;
    LINES
        .get_or_init(|| match files.read(VO_STRINGS).map_err(|e| e.to_string()).and_then(|b| parse_raw(&b)) {
            Ok(m) => Some(m),
            Err(e) => {
                eprintln!("d2r-client quest dialogue: {VO_STRINGS} not read ({e}); no replay is offered");
                None
            }
        })
        .as_ref()
}

/// `vo.json` bytes -> key -> raw text in [`TEXT_LANGUAGE`] (a key with two different texts keeps none).
pub(super) fn parse_raw(bytes: &[u8]) -> Result<HashMap<String, String>, String> {
    let text = String::from_utf8_lossy(bytes);
    let v: serde_json::Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| e.to_string())?;
    let mut out: HashMap<String, Option<String>> = HashMap::new();
    for e in v.as_array().ok_or("not an array")? {
        let (Some(key), Some(raw)) = (e.get("Key").and_then(|k| k.as_str()), e.get(TEXT_LANGUAGE).and_then(|k| k.as_str())) else { continue };
        out.entry(key.to_owned()).and_modify(|old| if old.as_deref() != Some(raw) { *old = None }).or_insert_with(|| Some(raw.to_owned()));
    }
    Ok(out.into_iter().filter_map(|(k, v)| Some((k, v?))).collect())
}

fn npc_speech_audio() -> bool {
    use d2r_ui::options::store::{self, audio};
    store::global().and_then(|s| s.read().ok().map(|s| audio::npc_speech(&s).audio())).unwrap_or(true)
}

struct Playing {
    quest: LogQuest,
    speech: QuestSpeech,
    started: Instant,
    /// test / dump clock: a fixed elapsed time instead of the wall clock
    fixed_ms: Option<u64>,
}

/// The replay state (window thread).
#[derive(Default)]
pub struct QuestDialogue {
    layout: Option<Result<QuestSpeechLayout, ()>>,
    playing: Option<Playing>,
    /// what the log showed last frame (open, tab, selection)
    shown: Option<(usize, Option<LogQuest>)>,
    /// test / dump texts instead of the installed `vo.json`
    texts: Option<HashMap<String, String>>,
}

impl QuestDialogue {
    /// The confirmed speech key of the selected quest's page, if the installed text exists.
    pub fn offered(&self, progress: Option<&QuestProgress<'_>>, selected: Option<LogQuest>) -> Option<&'static str> {
        let key = progress?.page(selected?.record)?.speech?;
        let texts = self.texts.as_ref().or_else(|| raw_lines())?;
        texts.contains_key(key).then_some(key)
    }

    /// Follow the log's open state, tab and selection (module HYPOTHESIS: a change stops the replay).
    pub fn follow(&mut self, log: &QuestLogPanel) {
        let now = log.is_open().then(|| (log.tab(), log.selected()));
        if now != self.shown {
            self.shown = now;
            if now.is_none_or(|(_, q)| self.playing.as_ref().is_some_and(|p| Some(p.quest) != q)) {
                self.stop();
            }
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// Start the replay of `key` for `quest` (a new click restarts it).
    pub fn play(&mut self, quest: LogQuest, key: &str) {
        let Some(raw) = self.texts.as_ref().or_else(|| raw_lines()).and_then(|t| t.get(key)) else { return };
        let speech = QuestSpeech::new(key, raw);
        eprintln!("d2r-client quest dialogue: {key} rate {} ({} chars)", speech.rate, speech.text.len());
        self.playing = Some(Playing { quest, speech, started: Instant::now(), fixed_ms: None });
        if npc_speech_audio() {
            match crate::npc_menu_view::talk::installed().and_then(|t| t.line(key)).and_then(|l| l.voice.clone()) {
                Some(stem) => quest_voice::request(QuestVoice::Start { key: key.to_owned(), stem }),
                None => {
                    eprintln!("d2r-client quest dialogue: {key}: no unique installed voice file: no voice");
                    quest_voice::request(QuestVoice::Stop);
                }
            }
        } else {
            quest_voice::request(QuestVoice::Stop);
        }
    }

    pub fn stop(&mut self) {
        if self.playing.take().is_some() {
            quest_voice::request(QuestVoice::Stop);
        }
    }

    /// Draw the playing replay over the open quest log (after the log's own draw).
    pub fn draw(&mut self, u: &mut Ui<'_>, log: &QuestLogPanel, log_layout: &QuestLogLayout) {
        if !log.is_open() || self.playing.is_none() {
            return;
        }
        let layout = self.layout.get_or_insert_with(|| {
            QuestSpeechLayout::load(u.assets).map_err(|e| eprintln!("d2r-client quest dialogue: layout not read: {e}"))
        });
        let Ok(layout) = layout.as_ref() else { return self.stop() };
        let Some(p) = self.playing.as_mut() else { return };
        let ms = p.fixed_ms.unwrap_or_else(|| p.started.elapsed().as_millis() as u64);
        let (origin, scale) = QuestLogPanel::placement(u, log_layout);
        let prev_mode = u.mode;
        if prev_mode.is_classic() {
            u.mode = d2r_ui::assets::UiMode::Hd;
        }
        let drawn = quest_speech_panel::draw(u, layout, origin, scale, &mut p.speech, ms);
        u.mode = prev_mode;
        if drawn.finished && p.fixed_ms.is_none() {
            eprintln!("d2r-client quest dialogue: {} finished after {ms} ms ({})", p.speech.key, layout.finished_message);
            self.playing = None;
        }
    }

    /// Dump / test: texts instead of the installed `vo.json`, and a fixed clock for the next replay.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn preview(&mut self, texts: HashMap<String, String>) {
        self.texts = Some(texts);
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn freeze_at(&mut self, ms: u64) {
        if let Some(p) = self.playing.as_mut() {
            p.fixed_ms = Some(ms);
        }
    }
}

/// The stash's extra tabs from the server capabilities (`crate::server_caps`, HOST POLICY): none on 1.14d.
/// Advanced stash pictures resolve through the installed item catalog (`items.json` art).
pub fn stash_caps() -> d2r_ui::stash_tabs::StashCaps {
    stash_caps_for(d2r_ui::assets::UiMode::Hd)
}

pub fn stash_caps_for(mode: d2r_ui::assets::UiMode) -> d2r_ui::stash_tabs::StashCaps {
    use d2r_ui::stash_tabs::{AdvancedCount, StashCaps};
    let caps = crate::server_caps::caps();
    StashCaps {
        shared_pages: caps.shared_stash_pages,
        advanced: caps.advanced_stash.map(|counts| {
            counts.into_iter().map(|(code, count)| AdvancedCount { icon: item_icon_for(&code, mode), code, count }).collect()
        }),
        shared_gold: caps.shared_stash_gold,
        cube: caps.advanced_cube,
    }
}

// Only the confirmed bank uses these display entries. Never add empty slots
// to SharedBank.materials, which also supplies withdrawal addresses.
pub fn bank_slots(assets: &d2r_ui::assets::Assets) -> &'static [d2r_ui::stash_tabs::AdvancedCount] {
    bank_slots_for(assets, d2r_ui::assets::UiMode::Hd)
}

pub fn bank_slots_for(
    assets: &d2r_ui::assets::Assets,
    mode: d2r_ui::assets::UiMode,
) -> &'static [d2r_ui::stash_tabs::AdvancedCount] {
    use d2r_ui::inventory_layout::{Variant, merged};
    use d2r_ui::stash_tabs::{AdvancedCount, StashTabsLayout};
    static HD_SLOTS: OnceLock<Vec<AdvancedCount>> = OnceLock::new();
    static CLASSIC_SLOTS: OnceLock<Vec<AdvancedCount>> = OnceLock::new();
    let cache = if mode.is_classic() { &CLASSIC_SLOTS } else { &HD_SLOTS };
    cache.get_or_init(|| {
        let tree = merged(assets, d2r_ui::stash_panel::layout_file_for(Variant::Expansion, mode), 0);
        let Ok(mut layout) = StashTabsLayout::from_tree(&tree, assets.profile_for(mode)) else { return Vec::new() };
        layout.normalize_codes(|code| bank_item(code).is_some());
        layout
            .all_slots()
            .map(|slot| AdvancedCount {
                icon: item_icon_for(&slot.code, mode),
                code: slot.code.clone(),
                count: 0,
            })
            .collect()
    })
}

#[cfg(test)]
fn bank_counts(
    slots: &[d2r_ui::stash_tabs::AdvancedCount],
    bank: &super::SharedBank,
) -> Vec<d2r_ui::stash_tabs::AdvancedCount> {
    bank_counts_for(slots, bank, d2r_ui::assets::UiMode::Hd)
}

fn bank_counts_for(
    slots: &[d2r_ui::stash_tabs::AdvancedCount],
    bank: &super::SharedBank,
    mode: d2r_ui::assets::UiMode,
) -> Vec<d2r_ui::stash_tabs::AdvancedCount> {
    use d2r_ui::stash_tabs::AdvancedCount;
    // Keep the original sparse projection if the expansion layout is unavailable.
    if slots.is_empty() {
        return bank.materials.iter().map(|(code, _, count)| AdvancedCount {
            icon: item_icon_for(code, mode), code: code.clone(), count: *count,
        }).collect();
    }
    let mut entries = slots.to_vec();
    for entry in &mut entries {
        if let Some((_, _, count)) = bank
            .materials
            .iter()
            .find(|(code, ..)| code.trim().eq_ignore_ascii_case(entry.code.trim()))
        {
            entry.count = *count;
        }
    }
    entries
}

pub fn bank_caps(bank: &super::SharedBank, assets: &d2r_ui::assets::Assets) -> d2r_ui::stash_tabs::StashCaps {
    bank_caps_for(bank, assets, d2r_ui::assets::UiMode::Hd)
}

pub fn bank_caps_for(
    bank: &super::SharedBank,
    assets: &d2r_ui::assets::Assets,
    mode: d2r_ui::assets::UiMode,
) -> d2r_ui::stash_tabs::StashCaps {
    d2r_ui::stash_tabs::StashCaps {
        shared_pages: u8::try_from(bank.pages.len()).unwrap_or(u8::MAX),
        advanced: bank.advanced_enabled.then(|| bank_counts_for(bank_slots_for(assets, mode), bank, mode)),
        // draw_confirmed reads the visible page's own gold.
        shared_gold: None,
        cube: bank.cube,
    }
}

/// The layout sprite of an item code's installed inventory picture (the item catalog's art path).
pub(super) fn item_icon(code: &str) -> Option<String> {
    item_icon_for(code, d2r_ui::assets::UiMode::Hd)
}

pub fn item_icon_for(code: &str, mode: d2r_ui::assets::UiMode) -> Option<String> {
    let entry = bank_item(code)?;
    super::model::item_icon_for(mode, entry.base_icon.hd.path(), entry.base_icon.classic.path()).map(str::to_owned)
}

pub fn bank_slot_label(code: &str, assets: &d2r_ui::assets::Assets) -> Option<String> {
    if let Some(entry) = bank_item(code) {
        if let Some(name) = entry.display_name.as_deref().filter(|s| !s.is_empty()) {
            return Some(name.to_owned());
        }
        if let Some(name) = assets.strings.get(&entry.name_key).filter(|s| !s.is_empty()) {
            return Some(name.clone());
        }
        if !entry.row_name.is_empty() {
            return Some(entry.row_name.clone());
        }
    }
    assets.strings.get(code.trim()).filter(|s| !s.is_empty()).cloned()
}

pub fn bank_item_size(code: &str) -> Option<[u8; 2]> {
    let (width, height) = bank_item(code)?.inv_size?;
    Some([width, height])
}

fn bank_item(code: &str) -> Option<&'static d2r_assets::item_catalog::ItemEntry> {
    static CATALOG: OnceLock<Option<d2r_assets::item_catalog::ItemCatalog>> = OnceLock::new();
    let _ = d2r_assets::gamefiles::active()?;
    let catalog = CATALOG.get_or_init(|| d2r_assets::item_catalog::ItemCatalog::from_active(TEXT_LANGUAGE)).as_ref()?;
    catalog.resolve(&d2r_assets::item_catalog::ItemCode::new(code)?)
}

/// Pre-warms quest dialogue VO strings and the panel item catalog once game files are active.
pub(crate) fn prewarm() {
    let _ = raw_lines();
    let _ = bank_item("");
}

#[cfg(test)]
mod dump;
pub mod live; // the headless live check (`D2R_PANELS_SCRIPT`)

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bank_counts_keep_empty_icons_and_overlay_only_confirmed_slots() {
        use d2r_ui::stash_tabs::AdvancedCount;
        let slots = [
            AdvancedCount { code: "a".into(), icon: Some("first".into()), count: 0 },
            AdvancedCount { code: "b".into(), icon: Some("second".into()), count: 0 },
            AdvancedCount { code: "c".into(), icon: None, count: 0 },
        ];
        let mut bank = super::super::SharedBank {
            pending: true,
            materials: vec![("c".into(), 5, 1), ("b".into(), 2, 99), ("other".into(), 9, 3)],
            ..Default::default()
        };
        let mut expected = slots.clone();
        expected[1].count = 99;
        expected[2].count = 1;
        assert_eq!(bank_counts(&slots, &bank), expected);
        bank.pending = false;
        bank.materials.clear();
        assert_eq!(bank_counts(&slots, &bank), slots);
    }

    #[test]
    fn bank_counts_match_codes_case_insensitively() {
        use d2r_ui::stash_tabs::AdvancedCount;
        let slots = [
            AdvancedCount { code: "A0+".into(), icon: Some("first".into()), count: 0 },
            AdvancedCount { code: "!@B".into(), icon: Some("second".into()), count: 0 },
            AdvancedCount { code: "r01 ".into(), icon: None, count: 0 },
        ];
        let bank = super::super::SharedBank {
            materials: vec![
                ("a0+".into(), 10, 7),
                ("!@b".into(), 11, 3),
                ("R01".into(), 12, 99),
            ],
            ..Default::default()
        };
        let counts = bank_counts(&slots, &bank);
        assert_eq!(counts[0].count, 7);
        assert_eq!(counts[1].count, 3);
        assert_eq!(counts[2].count, 99);
        assert_eq!(counts[0].icon.as_deref(), Some("first"));
        assert_eq!(counts[1].icon.as_deref(), Some("second"));
    }

    #[test]
    fn bank_caps_gates_advanced_tabs_on_advanced_enabled() {
        let assets = d2r_ui::assets::Assets::synthetic(Default::default(), Vec::new(), HashMap::new());
        let mut bank = super::super::SharedBank { pages: vec![Default::default(); 5], ..Default::default() };
        assert!(bank_caps(&bank, &assets).advanced.is_some());
        bank.advanced_enabled = false;
        let caps = bank_caps(&bank, &assets);
        assert_eq!(caps.shared_pages, 5);
        assert!(caps.advanced.is_none());
    }

    #[test]
    fn raw_texts_keep_the_rate_and_drop_conflicts() {
        let json = br#"[{"id":1,"Key":"A","enUS":"43Hello"},{"id":2,"Key":"B","enUS":"x"},{"id":3,"Key":"B","enUS":"y"},{"id":4,"Key":"C","deDE":"z"}]"#;
        let m = parse_raw(json).unwrap();
        assert_eq!(m.get("A").map(String::as_str), Some("43Hello"));
        assert!(!m.contains_key("B") && !m.contains_key("C"));
    }

    #[test]
    fn a_selection_change_or_close_stops_the_replay() {
        let mut d = QuestDialogue::default();
        d.preview(HashMap::from([("K".to_owned(), "50Text".to_owned())]));
        let q = LogQuest::from_log_index(2).unwrap();
        let mut log = QuestLogPanel::default();
        log.set_open(true);
        d.follow(&log);
        d.play(q, "K");
        assert!(d.is_playing());
        d.follow(&log); // the same state keeps it
        assert!(d.is_playing());
        log.set_open(false);
        d.follow(&log);
        assert!(!d.is_playing());
        d.play(q, "missing");
        assert!(!d.is_playing());
    }
}
